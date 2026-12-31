//! The boundary between OpenRecord and whatever carries the program.
//!
//! [`crate::link`] (OpenRecord Link) is the only backend. Another one, for
//! NDI for example, would implement [`Outgoing`] and [`Incoming`] and call a
//! [`Sink`]: nothing outside of its own module would change. There is none
//! today, and no setting pretends there is.

use bytes::Bytes;
use openrecord_plugin_kit::protocol::media::{StreamAudio, StreamVideo};

/// What a stream is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub video: StreamVideo,
    pub audio: Vec<StreamAudio>,
}

/// Which track a packet belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Track {
    Video,
    Audio(u8),
}

/// One encoded packet of the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPacket {
    pub track: Track,
    pub pts_us: i64,
    pub dts_us: i64,
    /// Whether decoding can start here.
    pub keyframe: bool,
    pub data: Bytes,
}

/// A packet that crossed the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrived {
    pub packet: MediaPacket,
    /// Its place in its track: a gap is a packet that did not come.
    pub seq: u64,
    /// When it came, on this computer's clock.
    pub at_us: i64,
    /// When the other computer was handed it, on that computer's clock.
    pub sent_us: i64,
    /// It was kept for whoever joins, and says nothing of the delay.
    pub replayed: bool,
}

/// Takes the program and sends it.
pub trait Outgoing: Send {
    fn start(&self, layout: Layout);
    fn packet(&self, packet: MediaPacket);
    fn end(&self);
    fn status(&self) -> OutgoingStatus;
}

/// Receives a program and hands it to a [`Sink`] until dropped.
pub trait Incoming: Send {
    fn status(&self) -> IncomingStatus;
    /// The code the user typed.
    fn set_code(&self, code: &str);
}

/// Where a received program goes.
pub trait Sink: Send + Sync {
    fn start(&self, layout: Layout);
    fn packet(&self, packet: Arrived);
    fn end(&self);
    /// What to take away from a time of the other computer to have ours.
    fn clock_offset(&self, offset_us: i64);
}

/// One computer that takes the program.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Watcher {
    pub name: String,
    pub address: String,
    pub kbps: u32,
    pub rtt_ms: f32,
    /// Datagrams lost on the way and sent again.
    pub lost: u64,
    /// Pictures left out because the network did not follow.
    pub skipped: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutgoingStatus {
    /// The port listened on, or why there is none.
    pub port: Option<u16>,
    pub problem: Option<String>,
    /// The code to type on the other computer, while one is accepted.
    pub code: Option<String>,
    pub on_air: bool,
    pub watchers: Vec<Watcher>,
}

/// How a reception stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Stage {
    /// No computer found yet.
    #[default]
    Looking,
    /// Several computers were found and none is known: the user chooses.
    Several,
    /// The address is not one.
    BadAddress,
    /// The address is not of the local network.
    NotLocal,
    /// The interface chosen is not there.
    NoInterface,
    Connecting,
    /// The connection broke or nobody answered; it is tried again.
    Retrying,
    /// The computers do not know each other: a code is needed.
    NeedsCode,
    WrongCode,
    /// The other computer takes no new one at the moment.
    PairingClosed,
    /// Connected.
    Connected,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IncomingStatus {
    pub stage: Stage,
    /// The name of the other computer.
    pub from: String,
    pub kbps: u32,
    pub rtt_ms: f32,
    /// Datagrams the other computer had to send again.
    pub lost: u64,
    /// How many times the connection was made.
    pub connections: u32,
}
