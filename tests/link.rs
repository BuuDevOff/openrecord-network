//! OpenRecord Link between two ends on this computer: pairing, a bad network,
//! and a connection that breaks.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use or_network::book::{Role, SharedBook};
use or_network::link::receiver::{LinkReceiver, Which};
use or_network::link::sender::LinkSender;
use or_network::link::Link;
use or_network::transport::{Incoming, Outgoing, Sink, Stage, Track};
use support::network::{Network, Weather};
use support::{filling, free_port, layout, link, packet, sending, wait_for, Recorder, HERE};

struct Two {
    sends: (Arc<Link>, SharedBook),
    receives: (Arc<Link>, SharedBook),
    port: u16,
    sender: LinkSender,
}

impl Two {
    fn new() -> Self {
        let (sends, receives) = (link(), link());
        let port = free_port();
        let sender = LinkSender::open(&sends.0, &sending(port));
        assert_eq!(sender.status().port, Some(port));
        Self {
            sends,
            receives,
            port,
            sender,
        }
    }

    fn receiver(&self, port: u16) -> (LinkReceiver, Arc<Recorder>) {
        let sink = Arc::new(Recorder::default());
        let which = Which::Address(format!("{HERE}:{port}"));
        let own = Arc::clone(&sink) as Arc<dyn Sink>;
        (LinkReceiver::open(&self.receives.0, which, HERE, own), sink)
    }

    fn code(&self) -> String {
        self.sender.status().code.expect("a code")
    }

    /// Paired, through a network as bad as `weather`.
    fn paired(&self, weather: Weather) -> (Network, LinkReceiver, Arc<Recorder>) {
        let network = Network::to(self.port, weather);
        let (receiver, sink) = self.receiver(network.port);
        receiver.set_code(&self.code());
        wait_for("the connection", || {
            receiver.status().stage == Stage::Connected
        });
        (network, receiver, sink)
    }

    /// Send `seconds` of a program at its own pace, 60 pictures and 50 sounds
    /// a second, a keyframe every second.
    fn play(&self, seconds: u64, size: usize) {
        let start = Instant::now();
        for n in 0..seconds * 60 {
            let at = Duration::from_micros(n * 16_667);
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            let pts = at.as_micros() as i64;
            let big = if n % 60 == 0 { size * 8 } else { size };
            let picture = packet(Track::Video, n, pts, n % 60 == 0, big);
            self.sender.packet(picture);
            if n % 6 < 5 {
                let sound = packet(Track::Audio(0), n, pts, true, 340);
                self.sender.packet(sound);
            }
        }
    }
}

#[test]
fn only_the_right_code_lets_a_computer_in_and_then_none_is_needed() {
    let two = Two::new();
    let (receiver, sink) = two.receiver(two.port);
    wait_for("the question", || {
        receiver.status().stage == Stage::NeedsCode
    });
    let code = two.code();
    let wrong = if code == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    receiver.set_code(wrong);
    wait_for("the refusal", || {
        receiver.status().stage == Stage::WrongCode
    });
    assert!(two.receives.1.known(Role::Sends).is_empty());
    assert!(two.sends.1.known(Role::Receives).is_empty());
    two.sender.start(layout());
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        sink.layouts.lock().unwrap().is_empty(),
        "nothing before the code"
    );

    receiver.set_code(&or_network::link::pairing::spaced(&code));
    wait_for("the program", || !sink.layouts.lock().unwrap().is_empty());
    assert_eq!(receiver.status().from, "Gaming");
    assert_eq!(two.sender.status().code, None, "used once");
    assert_eq!(two.sender.status().watchers.len(), 1);

    // Without a code from now on.
    drop(receiver);
    let (receiver, _) = two.receiver(two.port);
    wait_for("the second time", || {
        receiver.status().stage == Stage::Connected
    });

    // Forgotten by the one that sends, it needs one again.
    two.sends.1.forget_all();
    two.sender.let_go();
    wait_for("the question", || {
        receiver.status().stage == Stage::NeedsCode
    });
}

#[test]
fn a_wrong_code_is_not_tried_for_ever_and_the_code_changes() {
    let two = Two::new();
    let first = two.code();
    let (receiver, _) = two.receiver(two.port);
    for n in 0..5 {
        let guess = format!(
            "{:08}",
            (first.parse::<u32>().unwrap() + n + 1) % 100_000_000
        );
        receiver.set_code(&guess);
        // The stage goes through others before it is wrong again.
        std::thread::sleep(Duration::from_millis(300));
        wait_for("the refusal", || {
            receiver.status().stage == Stage::WrongCode
        });
    }
    assert_ne!(two.code(), first);
    receiver.set_code(&first);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(receiver.status().stage, Stage::WrongCode);
}

#[test]
fn a_computer_that_takes_no_new_one_says_so() {
    let two = Two::new();
    let (_receiver, _) = {
        let (receiver, sink) = two.receiver(two.port);
        receiver.set_code(&two.code());
        wait_for("the first", || receiver.status().stage == Stage::Connected);
        (receiver, sink)
    };
    let other = link();
    let which = Which::Address(format!("{HERE}:{}", two.port));
    let sink = Arc::new(Recorder::default());
    let third = LinkReceiver::open(&other.0, which, HERE, sink);
    wait_for("the refusal", || {
        third.status().stage == Stage::PairingClosed
    });
    two.sender.new_code();
    third.set_code(&two.code());
    wait_for("the third computer", || {
        third.status().stage == Stage::Connected
    });
    assert_eq!(two.sender.status().watchers.len(), 2);
}

#[test]
fn a_public_address_is_not_asked() {
    let receives = link();
    for (typed, stage) in [("8.8.8.8", Stage::NotLocal), ("nowhere", Stage::BadAddress)] {
        let sink = Arc::new(Recorder::default());
        let which = Which::Address(typed.into());
        let receiver = LinkReceiver::open(&receives.0, which, HERE, sink);
        wait_for("the reason", || receiver.status().stage == stage);
    }
}

/// Every packet once, as it was sent.
fn whole(sink: &Recorder, track: Track, expected: usize) {
    let packets = sink.packets.lock().unwrap();
    let mut all: Vec<_> = packets.iter().filter(|p| p.packet.track == track).collect();
    all.sort_by_key(|one| one.seq);
    assert_eq!(all.len(), expected);
    for (n, one) in all.iter().enumerate() {
        assert_eq!(one.seq, n as u64);
        let seed = (one.packet.pts_us as u64).div_ceil(16_667);
        assert!(one.packet.data == filling(seed, one.packet.data.len()));
    }
}

#[test]
fn a_network_that_loses_and_delays_loses_no_packet() {
    let two = Two::new();
    let weather = Weather {
        lost: 30,
        delay: Duration::from_millis(3),
        jitter: Duration::from_millis(4),
    };
    let (network, receiver, sink) = two.paired(weather);
    two.sender.start(layout());
    // 60 pictures of 30 kB: 14 Mb/s.
    two.play(5, 30_000);
    wait_for("the pictures", || sink.count(Track::Video) == 300);
    wait_for("the sound", || sink.count(Track::Audio(0)) == 250);
    whole(&sink, Track::Video, 300);
    assert!(network.lost() > 50, "{} lost", network.lost());
    wait_for("the figures", || receiver.status().lost > 0);
    let status = receiver.status();
    assert!(status.kbps > 5_000, "{status:?}");
    assert!((6.0..40.0).contains(&status.rtt_ms), "{status:?}");
    let skipped = two.sender.status().watchers[0].skipped;
    assert_eq!(skipped, 0, "nothing is left out at this rate");
    // Both ends are in this program, so on the same clock.
    let offset = sink.offset.lock().unwrap().unwrap();
    assert!(offset.abs() < 5_000, "{offset} us");
    let mut ways: Vec<i64> = {
        let packets = sink.packets.lock().unwrap();
        packets.iter().map(|one| one.at_us - one.sent_us).collect()
    };
    ways.sort_unstable();
    let at = |part: usize| ways[ways.len() * part / 1_000 - 1] / 100;
    eprintln!(
        "3 % lost, 3 to 7 ms each way: median {} x 0.1 ms, 99 % {} x 0.1 ms, longest {} x 0.1 ms",
        at(500),
        at(990),
        at(1_000)
    );
}

#[test]
fn a_cut_is_mended_and_the_last_keyframe_comes_first() {
    let two = Two::new();
    let (network, receiver, sink) = two.paired(Weather::default());
    two.sender.start(layout());
    two.play(1, 5_000);
    wait_for("the first second", || sink.count(Track::Video) == 60);
    network.cut(true);
    wait_for("the end", || receiver.status().stage != Stage::Connected);
    assert_eq!(*sink.ends.lock().unwrap(), 1);
    sink.packets.lock().unwrap().clear();
    // A keyframe and ten pictures nobody receives.
    for n in 0..11 {
        let one = packet(Track::Video, n, n as i64 * 16_667, n == 0, 5_000);
        two.sender.packet(one);
    }
    network.cut(false);
    wait_for("the connection", || {
        receiver.status().stage == Stage::Connected
    });
    assert_eq!(receiver.status().connections, 2);
    wait_for("the pictures kept", || sink.count(Track::Video) == 11);
    let packets = sink.packets.lock().unwrap();
    let first = packets.iter().min_by_key(|one| one.seq).unwrap();
    assert!(first.packet.keyframe && packets.iter().all(|one| one.replayed));
}

#[test]
fn a_sender_that_starts_again_is_found_again() {
    let mut two = Two::new();
    let (receiver, sink) = two.receiver(two.port);
    receiver.set_code(&two.code());
    wait_for("the connection", || {
        receiver.status().stage == Stage::Connected
    });
    let again = sending(two.port);
    // The port is free once the first one is gone.
    let old = std::mem::replace(
        &mut two.sender,
        LinkSender::open(&two.sends.0, &sending(free_port())),
    );
    drop(old);
    wait_for("the end", || receiver.status().stage != Stage::Connected);
    wait_for("the port", || {
        two.sender = LinkSender::open(&two.sends.0, &again);
        two.sender.status().port == Some(again.port)
    });
    two.sender.start(layout());
    wait_for("the program", || !sink.layouts.lock().unwrap().is_empty());
}

#[test]
fn a_network_too_slow_leaves_out_pictures_and_goes_on() {
    let two = Two::new();
    let weather = Weather {
        lost: 250,
        delay: Duration::from_millis(20),
        jitter: Duration::ZERO,
    };
    let (_network, receiver, sink) = two.paired(weather);
    two.sender.start(layout());
    // 96 Mb/s through a network that loses a quarter.
    two.play(4, 200_000);
    let skipped = two.sender.status().watchers.first().map(|one| one.skipped);
    assert!(skipped.is_none_or(|skipped| skipped > 0), "{skipped:?}");
    let before = sink.count(Track::Audio(0));
    two.play(2, 500);
    wait_for("the sound after it", || {
        sink.count(Track::Audio(0)) > before + 50
    });
    assert_eq!(receiver.status().stage, Stage::Connected);
}
