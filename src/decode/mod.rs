//! Decoding, with what the system gives.
//!
//! Windows has decoders for H.264 and AAC, and takes others from its Store
//! for HEVC and AV1. Elsewhere there is none this plugin may use yet, and it
//! says so instead of connecting.

pub mod nv12;
#[cfg(windows)]
mod windows;

use openrecord_plugin_kit::protocol::media::{StreamAudio, StreamVideo};

pub use nv12::Picture;

/// Why something is not decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// This system has no decoder for the codec named.
    Missing(String),
    /// The stream is broken here: decoding starts anew at a keyframe.
    Broken(String),
}

pub trait VideoDecoder {
    /// Decode `data`, shown at `pts_us`, and add what comes out to `out`.
    /// `spare` holds buffers to use again.
    fn feed(
        &mut self,
        data: &[u8],
        pts_us: i64,
        spare: &mut Vec<Vec<u8>>,
        out: &mut Vec<Picture>,
    ) -> Result<(), Problem>;
}

/// Decoded sound.
#[derive(Debug, Clone, PartialEq)]
pub struct Samples {
    pub pts_us: i64,
    pub rate: u32,
    pub channels: u8,
    pub samples: Vec<f32>,
}

pub trait AudioDecoder {
    fn feed(&mut self, data: &[u8], pts_us: i64, out: &mut Vec<Samples>) -> Result<(), Problem>;
}

/// Opens decoders.
pub trait Decoding: Send + Sync {
    /// Whether this system decodes anything at all.
    fn available(&self) -> bool;
    fn video(&self, video: &StreamVideo) -> Result<Box<dyn VideoDecoder>, Problem>;
    fn audio(&self, audio: &StreamAudio) -> Result<Box<dyn AudioDecoder>, Problem>;
}

/// The decoders of this system.
#[derive(Debug, Default, Clone, Copy)]
pub struct System;

#[cfg(windows)]
impl Decoding for System {
    fn available(&self) -> bool {
        true
    }

    fn video(&self, video: &StreamVideo) -> Result<Box<dyn VideoDecoder>, Problem> {
        windows::video(video)
    }

    fn audio(&self, audio: &StreamAudio) -> Result<Box<dyn AudioDecoder>, Problem> {
        windows::audio(audio)
    }
}

#[cfg(not(windows))]
impl Decoding for System {
    fn available(&self) -> bool {
        false
    }

    fn video(&self, video: &StreamVideo) -> Result<Box<dyn VideoDecoder>, Problem> {
        Err(Problem::Missing(video.codec.clone()))
    }

    fn audio(&self, audio: &StreamAudio) -> Result<Box<dyn AudioDecoder>, Problem> {
        Err(Problem::Missing(audio.codec.clone()))
    }
}

/// The bytes of a configuration written in hex.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text
        .chars()
        .map(|c| c.to_digit(16).and_then(|d| u8::try_from(d).ok()))
        .collect();
    let digits = digits.filter(|digits| digits.len().is_multiple_of(2))?;
    let pairs = digits.as_chunks::<2>().0.iter();
    Some(pairs.map(|[high, low]| high << 4 | low).collect())
}

/// Reads a record from its start.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn two(&mut self) -> Option<usize> {
        let two = self.take(2)?;
        Some(usize::from(two[0]) << 8 | usize::from(two[1]))
    }

    fn sets(&mut self, count: usize, out: &mut Vec<u8>) -> Option<()> {
        for _ in 0..count {
            let length = self.two()?;
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(self.take(length)?);
        }
        Some(())
    }
}

/// The parameter sets of an `avcC` or `hvcC` record, behind start codes.
pub fn parameter_sets(codec: &str, record: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut record = Reader(record);
    if codec == "hevc" {
        let arrays = record.take(23)?[22];
        for _ in 0..arrays {
            record.take(1)?;
            let count = record.two()?;
            record.sets(count, &mut out)?;
        }
    } else {
        let count = record.take(6)?[5] & 0x1f;
        record.sets(count.into(), &mut out)?;
        let count = record.take(1)?[0];
        record.sets(count.into(), &mut out)?;
    }
    (!out.is_empty()).then_some(out)
}

/// Units behind their 4-byte lengths, put behind start codes.
pub fn annex_b(data: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut rest = data;
    while !rest.is_empty() {
        let (length, after) = rest.split_first_chunk::<4>()?;
        let (unit, after) = after.split_at_checked(u32::from_be_bytes(*length) as usize)?;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
        rest = after;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_lengths_become_start_codes() {
        let record = [1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 2, 0x67, 9, 1, 0, 1, 0x68];
        let sets = [0, 0, 0, 1, 0x67, 9, 0, 0, 0, 1, 0x68];
        assert_eq!(parameter_sets("h264", &record).as_deref(), Some(&sets[..]));
        assert_eq!(parameter_sets("h264", &record[..12]), None);
        let mut hevc = vec![0; 22];
        hevc.extend_from_slice(&[2, 0x20, 0, 1, 0, 1, 7, 0x21, 0, 1, 0, 2, 8, 9]);
        let sets = [0, 0, 0, 1, 7, 0, 0, 0, 1, 8, 9];
        assert_eq!(parameter_sets("hevc", &hevc).as_deref(), Some(&sets[..]));
        assert_eq!(parameter_sets("hevc", &hevc[..30]), None);

        let mut out = Vec::new();
        assert_eq!(
            annex_b(&[0, 0, 0, 1, 5, 0, 0, 0, 2, 6, 7], &mut out),
            Some(())
        );
        assert_eq!(out, [0, 0, 0, 1, 5, 0, 0, 0, 1, 6, 7]);
        assert_eq!(annex_b(&[0, 0, 0, 9, 5], &mut out), None);
        assert_eq!(from_hex("0aFf"), Some(vec![0x0a, 0xff]));
        assert_eq!((from_hex("0"), from_hex("zz")), (None, None));
    }
}
