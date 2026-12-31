//! OpenRecord Link alone, between two computers, without OpenRecord: one sends
//! packets made up at the pace of a program, the other finds it by discovery
//! and counts them.
//!
//! ```sh
//! cargo run --release --example link -- send
//! cargo run --release --example link -- receive 12345678
//! ```
//!
//! An address after the code is used in place of the discovery.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use openrecord_plugin_kit::protocol::media::{StreamAudio, StreamVideo};
use or_network::book::{Book, Kept, Sending};
use or_network::link::identity::Identity;
use or_network::link::receiver::{LinkReceiver, Which};
use or_network::link::sender::LinkSender;
use or_network::link::Link;
use or_network::transport::{Arrived, Incoming, Layout, MediaPacket, Outgoing, Sink, Track};

/// 60 pictures a second of this many bytes: 20 Mb/s.
const PICTURE: usize = 41_000;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let identity = Identity::make().expect("an identity");
    let link = Link::new(identity, Book::new(Kept::default())).expect("a link");
    match args[..] {
        ["send"] => send(&link),
        ["receive", code] => receive(&link, code, Which::Any),
        ["receive", code, address] => receive(&link, code, Which::Address(address.to_owned())),
        _ => eprintln!("send, or receive <code> [address]"),
    }
}

fn send(link: &Arc<Link>) {
    let sender = LinkSender::open(link, &Sending::default());
    let status = sender.status();
    println!(
        "port {:?}, code {}",
        status.port,
        status.code.unwrap_or_default()
    );
    sender.start(Layout {
        video: StreamVideo {
            codec: "h264".into(),
            width: 1920,
            height: 1080,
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
    });
    let (picture, sound) = (Bytes::from(vec![7; PICTURE]), Bytes::from(vec![7; 340]));
    let start = Instant::now();
    let mut n = 0_u64;
    loop {
        let at = Duration::from_micros(n * 16_667);
        std::thread::sleep(at.saturating_sub(start.elapsed()));
        for (track, data) in [(Track::Video, &picture), (Track::Audio(0), &sound)] {
            sender.packet(MediaPacket {
                track,
                pts_us: at.as_micros() as i64,
                dts_us: at.as_micros() as i64,
                keyframe: n.is_multiple_of(120) || track != Track::Video,
                data: data.clone(),
            });
        }
        if n.is_multiple_of(120) {
            for one in sender.status().watchers {
                println!("{one:?}");
            }
        }
        n += 1;
    }
}

#[derive(Default)]
struct Count {
    offset: Option<i64>,
    /// How long each packet was on its way, in microseconds.
    ways: Vec<i64>,
    next: u64,
    disordered: u64,
}

#[derive(Default)]
struct Counter(Mutex<Count>);

impl Sink for Counter {
    fn start(&self, _: Layout) {
        println!("the program starts");
    }

    fn packet(&self, packet: Arrived) {
        let mut count = self.0.lock().expect("the count");
        if packet.packet.track != Track::Video || packet.replayed {
            return;
        }
        count.disordered += u64::from(packet.seq < count.next);
        count.next = count.next.max(packet.seq + 1);
        if let Some(offset) = count.offset {
            count.ways.push(packet.at_us - (packet.sent_us - offset));
        }
    }

    fn end(&self) {
        println!("the program ends");
    }

    fn clock_offset(&self, offset_us: i64) {
        self.0.lock().expect("the count").offset = Some(offset_us);
    }
}

fn receive(link: &Arc<Link>, code: &str, which: Which) {
    let browsing = link.discovery.browse(std::net::Ipv4Addr::UNSPECIFIED);
    let counter = Arc::new(Counter::default());
    let sink = Arc::clone(&counter) as Arc<dyn Sink>;
    let receiver = LinkReceiver::open(link, which, "", sink);
    receiver.set_code(code);
    for _ in 0..12 {
        std::thread::sleep(Duration::from_secs(1));
        println!("{:?}", link.discovery.found().borrow().as_slice());
        println!("{:?}", receiver.status());
        let mut count = counter.0.lock().expect("the count");
        let mut ways = std::mem::take(&mut count.ways);
        ways.sort_unstable();
        if let (Some(middle), Some(longest)) = (ways.get(ways.len() / 2), ways.last()) {
            let disordered = count.disordered;
            println!(
                "{} pictures, on their way {middle} us in the middle, {longest} at most, {disordered} out of order",
                ways.len()
            );
        }
    }
    drop(browsing);
}
