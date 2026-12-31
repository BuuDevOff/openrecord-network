//! Media Foundation decoders, in software: nothing of the graphics card is
//! taken from the program that records or streams.

#![allow(unsafe_code)]
#![warn(clippy::undocumented_unsafe_blocks)]

use std::collections::BTreeMap;
use std::mem::ManuallyDrop;

use openrecord_plugin_kit::protocol::media::{StreamAudio, StreamVideo};
use windows::core::{Error, Result as Answer, GUID};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFSample, IMFTransform, MFAudioFormat_AAC, MFAudioFormat_Float,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFMediaType_Video,
    MFNominalRange_0_255, MFShutdown, MFStartup, MFTEnumEx, MFVideoArea, MFVideoFormat_AV1,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoTransferMatrix_BT601,
    MFSTARTUP_LITE, MFT_CATEGORY_AUDIO_DECODER, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_MT_USER_DATA,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoDecrementMTAUsage, CoIncrementMTAUsage, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    COINIT_MULTITHREADED, CO_MTA_USAGE_COOKIE,
};

use super::{
    annex_b, from_hex, nv12, parameter_sets, AudioDecoder, Picture, Problem, Samples, VideoDecoder,
};

/// Media Foundation counts in units of 100 ns.
const UNITS: i64 = 10;

fn broken(what: &str) -> impl Fn(Error) -> Problem + '_ {
    move |error| Problem::Broken(format!("{what}: {error}"))
}

/// Media Foundation and COM, started for one decoder.
struct Started {
    cookie: CO_MTA_USAGE_COOKIE,
}

impl Started {
    fn new() -> Answer<Self> {
        // SAFETY: each start is balanced in `drop`, the second one also when
        // it is the last that fails. The decoding thread is this program's
        // own, so the apartment it joins is nobody else's.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let cookie = CoIncrementMTAUsage().inspect_err(|_| CoUninitialize())?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                let _ = CoDecrementMTAUsage(cookie);
                CoUninitialize();
                return Err(error);
            }
            Ok(Self { cookie })
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: balances `new`, on the same thread: a decoder is not `Send`.
        unsafe {
            let _ = MFShutdown();
            let _ = CoDecrementMTAUsage(self.cookie);
            CoUninitialize();
        }
    }
}

/// The best software decoder of the system from `input`.
fn find(category: GUID, major: GUID, input: GUID) -> Answer<Option<IMFTransform>> {
    let kind = MFT_REGISTER_TYPE_INFO {
        guidMajorType: major,
        guidSubtype: input,
    };
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut found: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: `kind` lives for the call. The array given back has `count`
    // elements, each taken once, and is then freed as documented.
    unsafe {
        MFTEnumEx(
            category,
            flags,
            Some(&raw const kind),
            None,
            &raw mut found,
            &raw mut count,
        )?;
        let mut all = Vec::new();
        for n in 0..count as usize {
            all.extend(found.add(n).read());
        }
        CoTaskMemFree(Some(found.cast_const().cast()));
        let mut open = all.iter().filter_map(|one| one.ActivateObject().ok());
        Ok(open.next())
    }
}

/// A transform that takes packets and gives samples.
struct Transform {
    transform: IMFTransform,
    provides_samples: bool,
    output_size: u32,
    // Last: released after the transform.
    _started: Started,
}

/// What a transform said.
enum Output {
    Sample(IMFSample),
    /// The type of what comes out changed: choose it again.
    Changed,
    Empty,
}

impl Transform {
    fn begin(&mut self) -> Answer<()> {
        // SAFETY: a read of stream 0, then notifications without parameters.
        unsafe {
            self.read_output_info()?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
    }

    fn read_output_info(&mut self) -> Answer<()> {
        // SAFETY: a read of what stream 0 needs.
        let info = unsafe { self.transform.GetOutputStreamInfo(0) }?;
        let provides = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32;
        self.provides_samples = info.dwFlags & provides != 0;
        self.output_size = info.cbSize;
        Ok(())
    }

    /// Take as output the first type offered whose format is `format`.
    fn choose(&mut self, format: GUID) -> Answer<Option<IMFMediaType>> {
        for index in 0..64 {
            // SAFETY: reads of the types offered; one is set back unchanged.
            unsafe {
                let Ok(offered) = self.transform.GetOutputAvailableType(0, index) else {
                    return Ok(None);
                };
                if offered.GetGUID(&MF_MT_SUBTYPE).ok() == Some(format) {
                    self.transform.SetOutputType(0, &offered, 0)?;
                    self.read_output_info()?;
                    return Ok(Some(offered));
                }
            }
        }
        Ok(None)
    }

    /// Whether it took `data`; it does not while it holds something to give.
    fn put(&self, data: &[u8], units: i64) -> Answer<bool> {
        let size = u32::try_from(data.len()).map_err(|_| Error::from(MF_E_NOTACCEPTING))?;
        // SAFETY: `Lock` gives a pointer to at least the `size` bytes the
        // buffer was made with, valid until `Unlock`.
        unsafe {
            let buffer = MFCreateMemoryBuffer(size)?;
            let mut to = std::ptr::null_mut();
            buffer.Lock(&raw mut to, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(units)?;
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => Ok(true),
                Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(error) => Err(error),
            }
        }
    }

    fn get(&self) -> Answer<Output> {
        let own = if self.provides_samples {
            None
        } else {
            // SAFETY: objects made here.
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(sample)
            }
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            pSample: ManuallyDrop::new(own),
            ..Default::default()
        }];
        let mut status = 0;
        // SAFETY: one buffer for stream 0, valid for the call.
        let done = unsafe {
            self.transform
                .ProcessOutput(0, &mut buffers, &raw mut status)
        };
        let [buffer] = buffers;
        drop(ManuallyDrop::into_inner(buffer.pEvents));
        let sample = ManuallyDrop::into_inner(buffer.pSample);
        match done {
            Ok(()) => Ok(sample.map_or(Output::Empty, Output::Sample)),
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::Empty),
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::Changed),
            Err(error) => Err(error),
        }
    }
}

/// Look at the bytes of `sample`.
fn with_bytes<T>(sample: &IMFSample, look: impl FnOnce(&[u8]) -> T) -> Answer<T> {
    // SAFETY: `Lock` gives a pointer to `size` bytes that stay until
    // `Unlock`; `look` cannot keep them.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut from, mut size) = (std::ptr::null_mut(), 0);
        buffer.Lock(&raw mut from, None, Some(&raw mut size))?;
        let bytes = if from.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(from, size as usize)
        };
        let seen = look(bytes);
        buffer.Unlock()?;
        Ok(seen)
    }
}

const fn pair(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

/// How the pictures lie in what comes out.
#[derive(Debug, Clone, Copy, Default)]
struct Form {
    stride: usize,
    rows: usize,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    bt601: bool,
    full: bool,
}

struct MfVideo {
    transform: Transform,
    codec: String,
    /// Parameter sets, put before the first packet.
    sets: Vec<u8>,
    prefixed: bool,
    form: Form,
    size: (usize, usize),
    /// The times given in, by what the transform was told.
    times: BTreeMap<i64, i64>,
    first_us: Option<i64>,
    unit: Vec<u8>,
}

pub fn video(video: &StreamVideo) -> Result<Box<dyn VideoDecoder>, Problem> {
    let input = match video.codec.as_str() {
        "h264" => MFVideoFormat_H264,
        "hevc" => MFVideoFormat_HEVC,
        "av1" => MFVideoFormat_AV1,
        _ => return Err(Problem::Missing(video.codec.clone())),
    };
    let missing = || Problem::Missing(video.codec.clone());
    let started = Started::new().map_err(|_| missing())?;
    let transform = find(MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video, input)
        .map_err(|_| missing())?
        .ok_or_else(missing)?;
    let form = || -> Answer<()> {
        // SAFETY: attributes of objects held here, then the input type.
        unsafe {
            if let Ok(attributes) = transform.GetAttributes() {
                // Pictures come out as soon as they can be shown.
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &input)?;
            kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(video.width, video.height))?;
            kind.SetUINT64(&MF_MT_FRAME_RATE, pair(video.fps_num, video.fps_den.max(1)))?;
            transform.SetInputType(0, &kind, 0)
        }
    };
    form().map_err(|_| missing())?;
    let config = from_hex(&video.config).unwrap_or_default();
    let sets = match video.codec.as_str() {
        "av1" => config.get(4..).map(<[u8]>::to_vec),
        codec => parameter_sets(codec, &config),
    };
    let mut decoder = MfVideo {
        transform: Transform {
            transform,
            provides_samples: false,
            output_size: 0,
            _started: started,
        },
        codec: video.codec.clone(),
        sets: sets.unwrap_or_default(),
        prefixed: video.framing == "length-prefixed-4",
        form: Form::default(),
        size: (video.width as usize, video.height as usize),
        times: BTreeMap::new(),
        first_us: None,
        unit: Vec::new(),
    };
    decoder.choose()?;
    let begun = decoder.transform.begin();
    begun.map_err(broken("start the decoder"))?;
    Ok(Box::new(decoder))
}

impl MfVideo {
    /// Take NV12, and learn how it lies.
    fn choose(&mut self) -> Result<(), Problem> {
        let chosen = self.transform.choose(MFVideoFormat_NV12);
        let kind = chosen
            .map_err(broken("choose the pictures"))?
            // Ten bits a colour, for example.
            .ok_or_else(|| Problem::Missing(format!("{} 8-bit", self.codec)))?;
        // SAFETY: reads of the type. The aperture is a plain structure, read
        // into one of its own size.
        let (size, stride, matrix, range, area) = unsafe {
            let mut area = MFVideoArea::default();
            let bytes = std::slice::from_raw_parts_mut(
                (&raw mut area).cast::<u8>(),
                std::mem::size_of::<MFVideoArea>(),
            );
            let there = kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None);
            (
                kind.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0),
                kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(0) as usize,
                kind.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0),
                kind.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0),
                there.ok().map(|()| area),
            )
        };
        let (width, rows) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
        let whole = (0, 0, self.size.0.min(width), self.size.1.min(rows));
        let (left, top, wide, high) = area.map_or(whole, |area| {
            let at = |offset: i16| usize::try_from(offset).unwrap_or(0) & !1;
            let long = |side: i32| usize::try_from(side).unwrap_or(0);
            (
                at(area.OffsetX.value),
                at(area.OffsetY.value),
                long(area.Area.cx),
                long(area.Area.cy),
            )
        });
        self.form = Form {
            stride: if (width..1 << 16).contains(&stride) {
                stride
            } else {
                width
            },
            rows,
            left,
            top,
            width: wide,
            height: high,
            bt601: matrix == MFVideoTransferMatrix_BT601.0 as u32,
            full: range == MFNominalRange_0_255.0 as u32,
        };
        Ok(())
    }

    fn collect(&mut self, spare: &mut Vec<Vec<u8>>, out: &mut Vec<Picture>) -> Result<(), Problem> {
        loop {
            match self.transform.get().map_err(broken("read a picture"))? {
                Output::Empty => return Ok(()),
                Output::Changed => self.choose()?,
                Output::Sample(sample) => {
                    let picture = self.picture(&sample, spare.pop().unwrap_or_default())?;
                    out.extend(picture);
                }
            }
        }
    }

    fn picture(
        &mut self,
        sample: &IMFSample,
        mut nv12: Vec<u8>,
    ) -> Result<Option<Picture>, Problem> {
        // SAFETY: a read of a sample held here.
        let units = unsafe { sample.GetSampleTime() }.unwrap_or(0);
        // The transform may round what it was given: take the nearest.
        let before = self.times.range(..=units).next_back();
        let after = self.times.range(units..).next();
        let near = before.into_iter().chain(after);
        let Some((&given, &pts_us)) = near.min_by_key(|(at, _)| at.abs_diff(units)) else {
            return Ok(None);
        };
        self.times = self.times.split_off(&(given + 1));
        let form = self.form;
        nv12.clear();
        let whole = with_bytes(sample, |bytes| copy(&form, bytes, &mut nv12));
        if !whole.map_err(broken("read a picture"))? {
            return Err(Problem::Broken("a picture of another size".to_owned()));
        }
        Ok(Some(Picture {
            pts_us,
            width: form.width as u32,
            height: form.height as u32,
            nv12,
            bt601: form.bt601,
            full: form.full,
        }))
    }
}

/// Copy the part to show out of `bytes`, without its margins.
fn copy(form: &Form, bytes: &[u8], out: &mut Vec<u8>) -> bool {
    let wide = form.width.next_multiple_of(2);
    let lines = form.height.div_ceil(2);
    out.reserve_exact(nv12::bytes(form.width as u32, form.height as u32));
    let light = (form.top..form.top + form.height).map(|row| (row, form.width));
    let colour = form.rows + form.top / 2;
    let colour = (colour..colour + lines).map(|row| (row, wide));
    for (row, width) in light.chain(colour) {
        let start = row * form.stride + form.left;
        let Some(line) = bytes.get(start..start + width) else {
            return false;
        };
        out.extend_from_slice(line);
    }
    form.width > 0 && form.height > 0
}

impl VideoDecoder for MfVideo {
    fn feed(
        &mut self,
        data: &[u8],
        pts_us: i64,
        spare: &mut Vec<Vec<u8>>,
        out: &mut Vec<Picture>,
    ) -> Result<(), Problem> {
        self.unit.clear();
        self.unit.append(&mut self.sets);
        if self.prefixed {
            annex_b(data, &mut self.unit)
                .ok_or_else(|| Problem::Broken("a packet cut short".to_owned()))?;
        } else {
            self.unit.extend_from_slice(data);
        }
        // The transform counts from its first packet.
        let units = (pts_us - *self.first_us.get_or_insert(pts_us)) * UNITS;
        self.times.insert(units, pts_us);
        let put = broken("decode");
        if !self.transform.put(&self.unit, units).map_err(&put)? {
            self.collect(spare, out)?;
            if !self.transform.put(&self.unit, units).map_err(&put)? {
                return Err(Problem::Broken("the decoder takes nothing".to_owned()));
            }
        }
        self.collect(spare, out)
    }
}

pub fn audio(audio: &StreamAudio) -> Result<Box<dyn AudioDecoder>, Problem> {
    match audio.codec.as_str() {
        "aac" => Ok(Box::new(MfAac::open(audio)?)),
        "opus" if audio.channels <= 2 => {
            let channels = if audio.channels == 1 {
                opus2::Channels::Mono
            } else {
                opus2::Channels::Stereo
            };
            let decoder = opus2::Decoder::new(48_000, channels)
                .map_err(|_| Problem::Missing("opus".to_owned()))?;
            Ok(Box::new(Opus {
                decoder,
                channels: audio.channels.max(1),
            }))
        }
        other => Err(Problem::Missing(other.to_owned())),
    }
}

struct Opus {
    decoder: opus2::Decoder,
    channels: u8,
}

impl AudioDecoder for Opus {
    fn feed(&mut self, data: &[u8], pts_us: i64, out: &mut Vec<Samples>) -> Result<(), Problem> {
        // 120 ms, the longest packet there is.
        let mut samples = vec![0.0; 5_760 * usize::from(self.channels)];
        let frames = self
            .decoder
            .decode_float(data, &mut samples, false)
            .map_err(|error| Problem::Broken(error.to_string()))?;
        samples.truncate(frames * usize::from(self.channels));
        out.push(Samples {
            pts_us,
            rate: 48_000,
            channels: self.channels,
            samples,
        });
        Ok(())
    }
}

struct MfAac {
    transform: Transform,
    rate: u32,
    channels: u8,
    first_us: Option<i64>,
}

impl MfAac {
    fn open(audio: &StreamAudio) -> Result<Self, Problem> {
        let missing = || Problem::Missing("aac".to_owned());
        let started = Started::new().map_err(|_| missing())?;
        let transform = find(
            MFT_CATEGORY_AUDIO_DECODER,
            MFMediaType_Audio,
            MFAudioFormat_AAC,
        )
        .map_err(|_| missing())?
        .ok_or_else(missing)?;
        // The end of HEAACWAVEINFO (raw packets, no profile told), then the
        // AudioSpecificConfig.
        let mut user = vec![0; 12];
        user[2] = 0xfe;
        user.extend(from_hex(&audio.config).ok_or_else(missing)?);
        let form = || -> Answer<()> {
            // SAFETY: attributes of an object made here, then the input type.
            unsafe {
                let kind = MFCreateMediaType()?;
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                kind.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, audio.sample_rate)?;
                kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, audio.channels.into())?;
                kind.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                kind.SetBlob(&MF_MT_USER_DATA, &user)?;
                transform.SetInputType(0, &kind, 0)
            }
        };
        form().map_err(|_| missing())?;
        let mut decoder = Self {
            transform: Transform {
                transform,
                provides_samples: false,
                output_size: 0,
                _started: started,
            },
            rate: audio.sample_rate,
            channels: audio.channels,
            first_us: None,
        };
        decoder.choose()?;
        let begun = decoder.transform.begin();
        begun.map_err(broken("start the decoder"))?;
        Ok(decoder)
    }

    fn choose(&mut self) -> Result<(), Problem> {
        let chosen = self.transform.choose(MFAudioFormat_Float);
        let kind = chosen
            .map_err(broken("choose the sound"))?
            .ok_or_else(|| Problem::Missing("aac".to_owned()))?;
        // SAFETY: reads of the type.
        unsafe {
            if let Ok(rate) = kind.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) {
                self.rate = rate;
            }
            let channels = kind.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok();
            if let Some(channels) = channels.and_then(|c| u8::try_from(c).ok()) {
                self.channels = channels;
            }
        }
        Ok(())
    }

    fn collect(&mut self, first: i64, out: &mut Vec<Samples>) -> Result<(), Problem> {
        loop {
            match self.transform.get().map_err(broken("read the sound"))? {
                Output::Empty => return Ok(()),
                Output::Changed => self.choose()?,
                Output::Sample(sample) => {
                    // SAFETY: a read of a sample held here.
                    let units = unsafe { sample.GetSampleTime() }.unwrap_or(0);
                    let samples = with_bytes(&sample, |bytes| {
                        let samples = bytes.as_chunks::<4>().0.iter();
                        samples.map(|one| f32::from_le_bytes(*one)).collect()
                    });
                    out.push(Samples {
                        pts_us: first + units / UNITS,
                        rate: self.rate,
                        channels: self.channels,
                        samples: samples.map_err(broken("read the sound"))?,
                    });
                }
            }
        }
    }
}

impl AudioDecoder for MfAac {
    fn feed(&mut self, data: &[u8], pts_us: i64, out: &mut Vec<Samples>) -> Result<(), Problem> {
        let first = *self.first_us.get_or_insert(pts_us);
        let units = (pts_us - first) * UNITS;
        let put = broken("decode the sound");
        if !self.transform.put(data, units).map_err(&put)? {
            self.collect(first, out)?;
            if !self.transform.put(data, units).map_err(&put)? {
                return Err(Problem::Broken("the decoder takes nothing".to_owned()));
            }
        }
        self.collect(first, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(codec: &str) -> StreamVideo {
        StreamVideo {
            codec: codec.into(),
            width: 1920,
            height: 1080,
            fps_num: 60,
            fps_den: 1,
            framing: "annex-b".into(),
            config: String::new(),
        }
    }

    #[test]
    fn a_decoder_opens_or_is_named_as_missing() {
        for codec in ["h264", "hevc", "av1", "vp9"] {
            let opened = video(&stream(codec)).map(|_| ());
            eprintln!("{codec}: {opened:?}");
            match codec {
                "h264" => assert_eq!(opened, Ok(())),
                "vp9" => assert_eq!(opened, Err(Problem::Missing("vp9".into()))),
                _ => assert!(!matches!(opened, Err(Problem::Broken(_)))),
            }
        }
    }

    #[test]
    fn opus_and_nonsense_do_not_break_the_decoders() {
        let track = |codec: &str| StreamAudio {
            codec: codec.into(),
            sample_rate: 48_000,
            channels: 2,
            config: "1190".into(),
        };
        let mut encoder =
            opus2::Encoder::new(48_000, opus2::Channels::Stereo, opus2::Application::Audio)
                .unwrap();
        let packet = encoder.encode_vec_float(&[0.25; 1_920], 4_000).unwrap();
        let mut out = Vec::new();
        let mut opus = audio(&track("opus")).unwrap();
        opus.feed(&packet, 7, &mut out).unwrap();
        assert_eq!((out[0].pts_us, out[0].samples.len()), (7, 1_920));
        let mut aac = audio(&track("aac")).unwrap();
        for seed in 0..50_u8 {
            // Refused or not, it ends.
            let _ = aac.feed(&[seed; 300], i64::from(seed) * 21_333, &mut out);
            let _ = opus.feed(&[seed; 300], 0, &mut out);
        }
        let mut h264 = video(&stream("h264")).unwrap();
        let mut pictures = Vec::new();
        for seed in 0..50_u8 {
            let mut unit = vec![0, 0, 0, 1, 0x65];
            unit.extend([seed; 300]);
            let _ = h264.feed(
                &unit,
                i64::from(seed) * 16_667,
                &mut Vec::new(),
                &mut pictures,
            );
        }
    }
}
