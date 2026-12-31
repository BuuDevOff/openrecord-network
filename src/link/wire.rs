//! What crosses the connection.
//!
//! - One bidirectional stream, opened by the receiver, carries [`Control`]
//!   messages: a 4-byte little-endian length, then that much JSON.
//! - Each packet has a unidirectional stream: a [`Header`] of 40 bytes, then
//!   the packet up to the end of the stream.

use bytes::Bytes;
use openrecord_plugin_kit::protocol::media::{StreamAudio, StreamVideo, MAX_PACKET_BYTES};
use serde::{Deserialize, Serialize};

use crate::transport::{Arrived, MediaPacket, Track};

pub const HEADER_BYTES: usize = 40;
/// The longest stream of a packet.
pub const MAX_STREAM: usize = HEADER_BYTES + MAX_PACKET_BYTES as usize;
const MAX_CONTROL: usize = 64 * 1024;
const VERSION: u8 = 1;
const KEYFRAME: u8 = 1;
const REPLAYED: u8 = 2;
/// Thirty years of microseconds: a time past it is not one, and sums of the
/// others never overflow.
const MAX_TIME: i64 = 1_000_000_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
pub enum Control {
    /// The receiver's first word: its name, and whether it knows the sender.
    Hello {
        name: String,
        known: bool,
    },
    /// The sender knows it: the program follows.
    Welcome {
        name: String,
    },
    /// They have to pair, and the sender takes a new computer now.
    PairNow {},
    /// They have to pair, and it does not.
    PairingClosed {},
    /// A message of SPAKE2.
    Exchange {
        message: Vec<u8>,
    },
    /// The proof that the key is the same.
    Proof {
        proof: Vec<u8>,
    },
    WrongCode {},
    /// A program starts.
    Start {
        epoch: u32,
        video: StreamVideo,
        audio: Vec<StreamAudio>,
    },
    End {},
    /// `at` is the receiver's clock, sent back as it is.
    Ping {
        at: i64,
    },
    Pong {
        at: i64,
        here: i64,
        lost: u64,
    },
}

/// What broke a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken;

impl From<quinn::ReadExactError> for Broken {
    fn from(_: quinn::ReadExactError) -> Self {
        Self
    }
}

impl From<quinn::WriteError> for Broken {
    fn from(_: quinn::WriteError) -> Self {
        Self
    }
}

impl From<quinn::ConnectionError> for Broken {
    fn from(_: quinn::ConnectionError) -> Self {
        Self
    }
}

pub async fn write_control(to: &mut quinn::SendStream, message: &Control) -> Result<(), Broken> {
    let body = serde_json::to_vec(message).map_err(|_| Broken)?;
    let length = u32::try_from(body.len()).map_err(|_| Broken)?;
    if body.len() > MAX_CONTROL {
        return Err(Broken);
    }
    to.write_all(&length.to_le_bytes()).await?;
    to.write_all(&body).await?;
    Ok(())
}

pub async fn read_control(from: &mut quinn::RecvStream) -> Result<Control, Broken> {
    let mut length = [0; 4];
    from.read_exact(&mut length).await?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_CONTROL {
        return Err(Broken);
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|_| Broken)
}

/// What goes before a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub track: Track,
    pub keyframe: bool,
    pub replayed: bool,
    /// Which start of the program it belongs to.
    pub epoch: u32,
    pub seq: u64,
    pub pts_us: i64,
    pub dts_us: i64,
    pub sent_us: i64,
}

impl Header {
    pub fn write(&self) -> [u8; HEADER_BYTES] {
        let mut out = [0; HEADER_BYTES];
        let (kind, track) = match self.track {
            Track::Video => (0, 0),
            Track::Audio(track) => (1, track),
        };
        let flags = u8::from(self.keyframe) * KEYFRAME + u8::from(self.replayed) * REPLAYED;
        out[..4].copy_from_slice(&[VERSION, kind, track, flags]);
        out[4..8].copy_from_slice(&self.epoch.to_le_bytes());
        out[8..16].copy_from_slice(&self.seq.to_le_bytes());
        out[16..24].copy_from_slice(&self.pts_us.to_le_bytes());
        out[24..32].copy_from_slice(&self.dts_us.to_le_bytes());
        out[32..].copy_from_slice(&self.sent_us.to_le_bytes());
        out
    }

    pub fn read(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.first_chunk::<HEADER_BYTES>()?;
        let eight = |at: usize| bytes[at..].first_chunk::<8>().copied();
        let time = |at| {
            eight(at)
                .map(i64::from_le_bytes)
                .filter(|time| (-MAX_TIME..=MAX_TIME).contains(time))
        };
        let track = match (bytes[0], bytes[1]) {
            (VERSION, 0) => Track::Video,
            (VERSION, 1) => Track::Audio(bytes[2]),
            _ => return None,
        };
        Some(Self {
            track,
            keyframe: bytes[3] & KEYFRAME != 0,
            replayed: bytes[3] & REPLAYED != 0,
            epoch: u32::from_le_bytes(*bytes[4..].first_chunk()?),
            seq: eight(8).map(u64::from_le_bytes).filter(|s| *s < 1 << 62)?,
            pts_us: time(16)?,
            dts_us: time(24)?,
            sent_us: time(32)?,
        })
    }
}

/// The packet of a whole stream that came at `at_us`, and its epoch.
pub fn read_packet(stream: Vec<u8>, at_us: i64) -> Option<(u32, Arrived)> {
    let header = Header::read(&stream)?;
    let data = Bytes::from(stream).slice(HEADER_BYTES..);
    let packet = MediaPacket {
        track: header.track,
        pts_us: header.pts_us,
        dts_us: header.dts_us,
        keyframe: header.keyframe,
        data,
    };
    let arrived = Arrived {
        packet,
        seq: header.seq,
        at_us,
        sent_us: header.sent_us,
        replayed: header.replayed,
    };
    (!arrived.packet.data.is_empty()).then_some((header.epoch, arrived))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: Header = Header {
        track: Track::Audio(2),
        keyframe: true,
        replayed: false,
        epoch: 7,
        seq: 1 << 40,
        pts_us: -21_333,
        dts_us: 5,
        sent_us: 99,
    };

    #[test]
    fn a_header_comes_back_as_it_was() {
        for header in [
            HEADER,
            Header {
                track: Track::Video,
                keyframe: false,
                replayed: true,
                ..HEADER
            },
        ] {
            assert_eq!(Header::read(&header.write()), Some(header));
        }
    }

    #[test]
    fn what_is_not_a_packet_is_refused() {
        let good = HEADER.write();
        assert_eq!(Header::read(&good[..39]), None);
        assert_eq!(read_packet(good.to_vec(), 0), None, "nothing in it");
        for (at, value) in [
            (0, 2),
            (1, 9),
            (15, 0xff),
            (23, 0x7f),
            (31, 0x7f),
            (39, 0x80),
        ] {
            let mut bad = good;
            bad[at] = value;
            assert_eq!(Header::read(&bad), None, "byte {at}");
        }
    }
}
