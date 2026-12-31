//! What the tests share: a bad network, streams made by the tests, and a sink
//! that keeps what it is given.
#![allow(dead_code)]

pub mod network;
#[cfg(windows)]
pub mod streams;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use openrecord_plugin_kit::protocol::media::{StreamAudio, StreamVideo};
use openrecord_plugin_kit::sdk::STORE_FOLDER;
use or_network::book::{Book, Kept, Known, Role, Sending, SharedBook};
use or_network::link::identity::Identity;
use or_network::link::Link;
use or_network::transport::{Arrived, Layout, MediaPacket, Sink, Track};

pub const PATIENCE: Duration = Duration::from_secs(20);
/// Everything here stays on this computer.
pub const HERE: &str = "127.0.0.1";

pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "{what} never came");
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn link() -> (Arc<Link>, SharedBook) {
    let book = Book::new(Kept::default());
    let link = Link::new(Identity::make().unwrap(), Arc::clone(&book)).unwrap();
    (link, book)
}

pub fn sending(port: u16) -> Sending {
    Sending {
        name: "Gaming".into(),
        port,
        interface: HERE.into(),
    }
}

/// A port that is free now.
pub fn free_port() -> u16 {
    let socket = std::net::UdpSocket::bind((HERE, 0)).unwrap();
    socket.local_addr().unwrap().port()
}

pub fn layout() -> Layout {
    Layout {
        video: StreamVideo {
            codec: "h264".into(),
            width: 1280,
            height: 720,
            fps_num: 60,
            fps_den: 1,
            framing: "annex-b".into(),
            config: String::new(),
        },
        audio: vec![StreamAudio {
            codec: "aac".into(),
            sample_rate: 48_000,
            channels: 2,
            config: "1190".into(),
        }],
    }
}

/// Bytes only `seed` gives, so that a packet can be told from the others.
pub fn filling(seed: u64, size: usize) -> Bytes {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    std::iter::repeat_with(next).take(size).collect()
}

pub fn packet(track: Track, n: u64, pts_us: i64, keyframe: bool, size: usize) -> MediaPacket {
    MediaPacket {
        track,
        pts_us,
        dts_us: pts_us,
        keyframe,
        data: filling(n, size),
    }
}

/// Keeps what it is given.
#[derive(Default)]
pub struct Recorder {
    pub layouts: Mutex<Vec<Layout>>,
    pub packets: Mutex<Vec<Arrived>>,
    pub ends: Mutex<u32>,
    pub offset: Mutex<Option<i64>>,
}

impl Recorder {
    pub fn count(&self, track: Track) -> usize {
        let packets = self.packets.lock().unwrap();
        packets.iter().filter(|p| p.packet.track == track).count()
    }
}

impl Sink for Recorder {
    fn start(&self, layout: Layout) {
        self.layouts.lock().unwrap().push(layout);
    }

    fn packet(&self, packet: Arrived) {
        self.packets.lock().unwrap().push(packet);
    }

    fn end(&self) {
        *self.ends.lock().unwrap() += 1;
    }

    fn clock_offset(&self, offset_us: i64) {
        *self.offset.lock().unwrap() = Some(offset_us);
    }
}

/// Store in two data folders that they know each other, and how the first
/// sends.
pub fn acquaint(sends: &Path, receives: &Path, sending: Sending) {
    let [sender, receiver] = [(); 2].map(|()| Identity::make().unwrap());
    let kept = |of: &Identity, role, sending| Kept {
        known: vec![Known {
            fingerprint: of.fingerprint(),
            name: "The other".into(),
            role,
            address: None,
        }],
        sending,
    };
    let receiving = Sending {
        interface: HERE.into(),
        ..Sending::default()
    };
    for (folder, own, kept) in [
        (sends, &sender, kept(&receiver, Role::Receives, sending)),
        (receives, &receiver, kept(&sender, Role::Sends, receiving)),
    ] {
        let store = folder.join(STORE_FOLDER);
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("book"), serde_json::to_string(&kept).unwrap()).unwrap();
        std::fs::write(store.join("identity"), serde_json::to_string(own).unwrap()).unwrap();
    }
}
