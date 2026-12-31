//! A real program made by the tests: H.264 and AAC from the encoders of
//! Windows. Each picture has its number written in squares, and every second
//! starts with a flash and a beep.

use std::mem::ManuallyDrop;

use bytes::Bytes;
use openrecord_plugin_kit::protocol::media::{to_hex, StreamAudio, StreamVideo};
use or_network::transport::{Layout, MediaPacket, Track};
use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

pub const FPS: u32 = 60;
const RATE: usize = 48_000;
/// Pictures of a second that flash, and as long a beep.
pub const FLASH: usize = 6;
const BITS: usize = 12;

pub struct Program {
    pub layout: Layout,
    /// In the order they are sent, each at its decoding time.
    pub packets: Vec<MediaPacket>,
}

fn encoder(id: &GUID, input: &IMFMediaType, output: &IMFMediaType) -> IMFTransform {
    unsafe {
        let made: IMFTransform = CoCreateInstance(id, None, CLSCTX_INPROC_SERVER).unwrap();
        made.SetOutputType(0, output, 0).unwrap();
        made.SetInputType(0, input, 0).unwrap();
        made.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .unwrap();
        made.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .unwrap();
        made
    }
}

fn sample(data: &[u8], units: i64, long: i64) -> IMFSample {
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len() as u32).unwrap();
        let mut to = std::ptr::null_mut();
        buffer.Lock(&mut to, None, None).unwrap();
        std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
        buffer.Unlock().unwrap();
        buffer.SetCurrentLength(data.len() as u32).unwrap();
        let sample = MFCreateSample().unwrap();
        sample.AddBuffer(&buffer).unwrap();
        sample.SetSampleTime(units).unwrap();
        sample.SetSampleDuration(long).unwrap();
        sample
    }
}

/// What the encoder has ready: time in units of 100 ns, keyframe, bytes.
fn ready(encoder: &IMFTransform, out: &mut Vec<(i64, bool, Vec<u8>)>) {
    loop {
        unsafe {
            let size = encoder.GetOutputStreamInfo(0).unwrap().cbSize.max(1 << 20);
            let own = MFCreateSample().unwrap();
            own.AddBuffer(&MFCreateMemoryBuffer(size).unwrap()).unwrap();
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(Some(own)),
                ..Default::default()
            }];
            let mut status = 0;
            let done = encoder.ProcessOutput(0, &mut buffers, &mut status);
            let [buffer] = buffers;
            drop(ManuallyDrop::into_inner(buffer.pEvents));
            let sample = ManuallyDrop::into_inner(buffer.pSample).unwrap();
            if let Err(error) = done {
                assert_eq!(error.code(), MF_E_TRANSFORM_NEED_MORE_INPUT);
                return;
            }
            let buffer = sample.ConvertToContiguousBuffer().unwrap();
            let (mut from, mut size) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut from, None, Some(&mut size)).unwrap();
            let bytes = std::slice::from_raw_parts(from, size as usize).to_vec();
            buffer.Unlock().unwrap();
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 1;
            out.push((sample.GetSampleTime().unwrap(), key, bytes));
        }
    }
}

fn encode(
    encoder: &IMFTransform,
    inputs: impl Iterator<Item = IMFSample>,
) -> Vec<(i64, bool, Vec<u8>)> {
    let mut out = Vec::new();
    for input in inputs {
        unsafe {
            while encoder.ProcessInput(0, &input, 0).is_err() {
                ready(encoder, &mut out);
            }
        }
        ready(encoder, &mut out);
    }
    unsafe {
        encoder
            .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
            .unwrap();
    }
    ready(encoder, &mut out);
    out
}

fn kind(major: &GUID, sub: &GUID) -> IMFMediaType {
    unsafe {
        let kind = MFCreateMediaType().unwrap();
        kind.SetGUID(&MF_MT_MAJOR_TYPE, major).unwrap();
        kind.SetGUID(&MF_MT_SUBTYPE, sub).unwrap();
        kind
    }
}

/// Picture `n` in NV12: its number in squares over a moving gradient, white
/// while it flashes.
fn drawn(n: usize, width: usize, height: usize) -> Vec<u8> {
    let side = width / BITS;
    let mut out = vec![0; width * height * 3 / 2];
    let (light, colour) = out.split_at_mut(width * height);
    for (y, row) in light.chunks_exact_mut(width).enumerate() {
        for (x, one) in row.iter_mut().enumerate() {
            *one = if y < side {
                if n >> (x / side).min(BITS - 1) & 1 == 1 {
                    235
                } else {
                    16
                }
            } else if n % FPS as usize >= FLASH {
                60 + ((x + y + n * 4) / 8 % 100) as u8
            } else {
                235
            };
        }
    }
    let grey = n % FPS as usize >= FLASH;
    for (y, row) in colour.chunks_exact_mut(width).enumerate() {
        for (x, two) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let (u, v) = (100 + x * 60 / width, 110 + y * 80 / height);
            let plain = y * 2 < side || !grey;
            *two = if plain { [128; 2] } else { [u as u8, v as u8] };
        }
    }
    out
}

/// The number written in a picture, and whether it flashes.
pub fn number(rgba: &[u8], width: usize, height: usize) -> (usize, bool) {
    let side = width / BITS;
    let at = |x: usize, y: usize| rgba[(y * width + x) * 4 + 1] > 128;
    let bits = (0..BITS).filter(|bit| at(bit * side + side / 2, side / 2));
    let n = bits.map(|bit| 1 << bit).sum();
    let below = height - side;
    let flashes = (0..16).all(|k| at(k * width / 16 + 3, side + 8 + k * (below - 16) / 16));
    (n, flashes)
}

/// The sound of sample `n`: a beep of 1 kHz with each flash.
fn beep(n: usize) -> f32 {
    let long = RATE * FLASH / FPS as usize;
    if n % RATE >= long {
        return 0.0;
    }
    (n as f32 * std::f32::consts::TAU * 1_000.0 / RATE as f32).sin() * 0.5
}

pub fn program(seconds: usize, width: u32, height: u32, kbps: u32) -> Program {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
        let pair = |a: u32, b: u32| u64::from(a) << 32 | u64::from(b);
        let input = kind(&MFMediaType_Video, &MFVideoFormat_NV12);
        let output = kind(&MFMediaType_Video, &MFVideoFormat_H264);
        for one in [&input, &output] {
            one.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))
                .unwrap();
            one.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1)).unwrap();
            one.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))
                .unwrap();
            one.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .unwrap();
        }
        output.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1_000).unwrap();
        output
            .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)
            .unwrap();
        output.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, FPS).unwrap();
        let video = encoder(&CLSID_MSH264EncoderMFT, &input, &output);
        let long = 10_000_000 / i64::from(FPS);
        let frames = seconds * FPS as usize;
        let pictures = (0..frames).map(|n| {
            let drawn = drawn(n, width as usize, height as usize);
            sample(&drawn, n as i64 * 10_000_000 / i64::from(FPS), long)
        });
        let pictures = encode(&video, pictures);
        assert_eq!(pictures.len(), frames);
        assert!(pictures.iter().filter(|one| one.1).count() >= seconds);

        let input = kind(&MFMediaType_Audio, &MFAudioFormat_PCM);
        let output = kind(&MFMediaType_Audio, &MFAudioFormat_AAC);
        for one in [&input, &output] {
            one.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).unwrap();
            one.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)
                .unwrap();
            one.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).unwrap();
        }
        output
            .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)
            .unwrap();
        let audio = encoder(&AACMFTEncoder, &input, &output);
        let time = |n: usize| (n * 1_024) as i64 * 10_000_000 / RATE as i64;
        let blocks = (0..seconds * RATE / 1_024).map(|block| {
            let samples = (block * 1_024..(block + 1) * 1_024).flat_map(|n| {
                let one = (beep(n) * 32_767.0) as i16;
                [one, one]
            });
            let bytes: Vec<u8> = samples.flat_map(i16::to_le_bytes).collect();
            sample(&bytes, time(block), time(1))
        });
        let sounds = encode(&audio, blocks);

        let packet = |track| {
            move |(units, keyframe, data): (i64, bool, Vec<u8>)| MediaPacket {
                track,
                pts_us: units / 10,
                dts_us: units / 10,
                keyframe,
                data: Bytes::from(data),
            }
        };
        let mut packets: Vec<_> = pictures.into_iter().map(packet(Track::Video)).collect();
        packets.extend(sounds.into_iter().map(packet(Track::Audio(0))));
        packets.sort_by_key(|one| one.dts_us);
        let _ = video.cast::<windows::core::IUnknown>();
        Program {
            layout: Layout {
                video: StreamVideo {
                    codec: "h264".into(),
                    width,
                    height,
                    fps_num: FPS,
                    fps_den: 1,
                    framing: "annex-b".into(),
                    config: String::new(),
                },
                audio: vec![StreamAudio {
                    codec: "aac".into(),
                    sample_rate: RATE as u32,
                    channels: 2,
                    config: to_hex(&[0x11, 0x90]),
                }],
            },
            packets,
        }
    }
}
