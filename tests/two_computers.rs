//! Two of the plugin, each with an OpenRecord made by the test at the other
//! end of its pipes: one is given a real program, the other shows it and is
//! heard. The network between them loses, delays and stops.
#![cfg(windows)]

mod support;

use std::collections::BTreeMap;
use std::io::{pipe, PipeWriter};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use openrecord_plugin_kit::protocol::media::{read_payload, samples_from_bytes};
use openrecord_plugin_kit::protocol::{
    read_frame, write_frame, write_frame_with, Call, HostMessage, Outcome, PluginMessage,
};
use openrecord_plugin_kit::sdk::{PluginSession, STORE_FOLDER};
use or_network::app::{App, PLUGIN_ID, PLUGIN_VERSION};
use or_network::book::Kept;
use or_network::decode::System;
use or_network::texts::Language;
use or_network::time::now_us;
use or_network::transport::{MediaPacket, Track};
use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use resvg::usvg::{Options, Tree};
use support::network::{Network, Weather};
use support::streams::{number, program, Program, FPS};
use support::{free_port, HERE, PATIENCE};

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;

/// An OpenRecord that asks what the test tells it to.
struct Host {
    output: PipeWriter,
    messages: Receiver<(PluginMessage, Vec<u8>)>,
    folder: PathBuf,
    notified: Vec<String>,
    seq: u64,
    threads: Vec<JoinHandle<()>>,
    /// The most a packet was given to the plugin after its time.
    late: Duration,
}

impl Host {
    fn new(name: &str) -> Self {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join(STORE_FOLDER)).unwrap();
        Self::again(folder)
    }

    /// The plugin started in a folder that is there.
    fn again(folder: PathBuf) -> Self {
        let (plugin_in, mut output) = pipe().unwrap();
        let (mut input, plugin_out) = pipe().unwrap();
        let own = folder.clone();
        let plugin = std::thread::spawn(move || {
            let session =
                PluginSession::connect(plugin_in, plugin_out, PLUGIN_ID, PLUGIN_VERSION).unwrap();
            let _ = App::new(session, Arc::new(System), own)
                .in_language(Language::English)
                .run();
        });
        let (send, messages) = channel();
        let reader = std::thread::spawn(move || {
            while let Ok(Some(message)) = read_frame::<_, PluginMessage>(&mut input) {
                let bytes = match &message {
                    PluginMessage::VideoFrame { bytes, .. }
                    | PluginMessage::SoundBlock { bytes, .. } => *bytes,
                    _ => 0,
                };
                let payload = read_payload(&mut input, bytes).unwrap();
                if send.send((message, payload)).is_err() {
                    return;
                }
            }
        });
        let granted = [
            "stream-output",
            "video-source",
            "audio-source",
            "notify",
            "hotkeys",
            "storage",
        ];
        write_frame(
            &mut output,
            &HostMessage::Hello {
                protocol: 1,
                host_api: "0.1.4".into(),
                plugin_id: PLUGIN_ID.into(),
                granted: granted.map(str::to_owned).to_vec(),
            },
        )
        .unwrap();
        Self {
            output,
            messages,
            folder,
            notified: Vec::new(),
            seq: 0,
            threads: vec![plugin, reader],
            late: Duration::ZERO,
        }
    }

    fn say(&mut self, message: &HostMessage) {
        write_frame(&mut self.output, message).unwrap();
    }

    fn tick(&mut self) {
        self.seq += 1;
        let seq = self.seq;
        self.say(&HostMessage::Ping { seq });
    }

    /// The next answer to a question, doing what is asked meanwhile.
    fn next(&mut self) -> (PluginMessage, Vec<u8>) {
        loop {
            let (message, payload) = self.messages.recv_timeout(PATIENCE).expect("an answer");
            let PluginMessage::Request { id, call } = message else {
                if matches!(message, PluginMessage::Welcome { .. }) {
                    continue;
                }
                return (message, payload);
            };
            assert!(call.is_well_formed(), "{call:?}");
            match call {
                Call::Store { key, value } => {
                    std::fs::write(self.folder.join(STORE_FOLDER).join(key), value).unwrap();
                }
                Call::Notify { text } => self.notified.push(text),
                _ => {}
            }
            let outcome = Outcome::Done;
            self.say(&HostMessage::Reply { id, outcome });
        }
    }

    fn settings(&mut self, picture: u32, values: &[(&str, String)]) {
        let own = |(key, value): &(&str, String)| ((*key).to_owned(), value.clone());
        let settings: BTreeMap<_, _> = values.iter().map(own).collect();
        self.say(&HostMessage::PictureSettings { picture, settings });
    }

    fn ask_picture(&mut self, picture: u32) {
        self.seq += 1;
        self.say(&HostMessage::DrawFrame {
            seq: self.seq,
            time_us: now_us() as u64,
            picture: Some(picture),
        });
    }

    fn ask_sound(&mut self) {
        self.seq += 1;
        self.say(&HostMessage::MakeSound {
            seq: self.seq,
            ms: 20,
        });
    }

    fn stop(mut self) -> PathBuf {
        self.say(&HostMessage::Shutdown {});
        while !matches!(self.next().0, PluginMessage::Goodbye {}) {}
        drop(self.output);
        for thread in self.threads {
            thread.join().unwrap();
        }
        self.folder
    }
}

/// Hand one packet of the program to the plugin.
fn hand(host: &mut Host, packet: &MediaPacket) {
    let message = HostMessage::Packet {
        audio_track: match packet.track {
            Track::Video => None,
            Track::Audio(track) => Some(track),
        },
        pts_us: packet.pts_us,
        dts_us: packet.dts_us,
        keyframe: packet.keyframe,
        bytes: packet.data.len() as u32,
    };
    write_frame_with(&mut host.output, &message, &packet.data).unwrap();
}

/// Hands `program` to `host` at its own pace, ticking once a second, and
/// gives when it started, on the clock of [`now_us`].
fn play(mut host: Host, program: Program) -> (JoinHandle<Host>, i64) {
    let (say, started) = channel();
    let sending = std::thread::spawn(move || {
        let start = Instant::now();
        say.send(now_us()).unwrap();
        let mut ticked = 0;
        for packet in &program.packets {
            let at = Duration::from_micros(u64::try_from(packet.dts_us).unwrap_or(0));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            if start.elapsed().as_secs() > ticked {
                ticked += 1;
                host.tick();
                while !matches!(host.next().0, PluginMessage::Pong { .. }) {}
            }
            host.late = host.late.max(start.elapsed().saturating_sub(at));
            hand(&mut host, packet);
        }
        host.say(&HostMessage::StreamEnd {});
        host
    });
    // Its own start: on a busy computer a thread can take long to have one.
    (sending, started.recv().unwrap())
}

/// What the receiving OpenRecord saw and heard.
#[derive(Default)]
struct Seen {
    /// The last picture of any size.
    last: Option<(u32, u32, Vec<u8>)>,
    /// When each picture was given, and its number.
    pictures: Vec<(i64, usize)>,
    flashes: Vec<i64>,
    /// When a beep started to be heard.
    beeps: Vec<i64>,
    longest_answer: Duration,
    /// How long each new picture took to come, once asked for.
    answers: Vec<i64>,
    asked: u64,
}

fn pixmap(width: u32, height: u32, rgba: &[u8]) -> Pixmap {
    let mut pixmap = Pixmap::new(width, height).unwrap();
    pixmap.data_mut().copy_from_slice(rgba);
    pixmap
}

impl Seen {
    /// Keep the last picture as a file, to look at.
    fn save(&self, name: &str) {
        let Some((width, height, rgba)) = &self.last else {
            return;
        };
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let pixmap = pixmap(*width, *height, rgba);
        pixmap.save_png(folder.join(format!("{name}.png"))).unwrap();
    }
}

/// Show source 1 and hear the plugin for `seconds`, as OpenRecord does.
fn watch(host: &mut Host, seconds: u64, mut at_second: impl FnMut(u64)) -> Seen {
    let mut seen = Seen::default();
    let start = Instant::now();
    let (mut frame, mut block, mut second) = (0_u64, 0_u64, 0_u64);
    let mut silent = true;
    // The first blocks are asked for at once, then one for each played.
    let mut plays = now_us();
    for _ in 0..4 {
        host.ask_sound();
    }
    let mut owed = 4;
    while start.elapsed() < Duration::from_secs(seconds) {
        let next_frame = Duration::from_micros(frame * 16_667);
        let next_block = Duration::from_millis(block * 20);
        let next = next_frame.min(next_block);
        std::thread::sleep(next.saturating_sub(start.elapsed()));
        let asked = Instant::now();
        if next_block <= next_frame {
            block += 1;
            host.ask_sound();
            owed += 1;
        } else {
            frame += 1;
            host.ask_picture(1);
            owed += 1;
        }
        if start.elapsed().as_secs() > second {
            second += 1;
            at_second(second);
            host.tick();
            owed += 1;
        }
        while owed > 0 {
            owed -= 1;
            let (answer, payload) = host.next();
            match answer {
                PluginMessage::VideoFrame { width, height, .. } => {
                    let at = now_us();
                    let size = (width as usize, height as usize);
                    seen.last = Some((width, height, payload.clone()));
                    seen.answers.push(asked.elapsed().as_micros() as i64);
                    if size != (WIDTH, HEIGHT) {
                        continue;
                    }
                    let (n, flashes) = number(&payload, WIDTH, HEIGHT);
                    if payload[..64].iter().all(|b| *b == payload[0]) || n > 0 {
                        seen.pictures.push((at, n));
                    }
                    if flashes && n % FPS as usize == 0 {
                        seen.flashes.push(at);
                    }
                }
                PluginMessage::SoundBlock { .. } => {
                    let samples = samples_from_bytes(&payload);
                    let loud = samples.iter().position(|s| s.abs() > 0.1);
                    if let (Some(first), true) = (loud, silent) {
                        seen.beeps.push(plays + (first / 2) as i64 * 1_000 / 48);
                    }
                    silent = loud.is_none();
                    plays += 20_000;
                }
                _ => {}
            }
        }
        seen.asked = frame;
        seen.longest_answer = seen.longest_answer.max(asked.elapsed());
    }
    seen
}

fn receive_from(port: u16, code: &str) -> Vec<(&'static str, String)> {
    vec![
        ("role", "receive".into()),
        ("from", "address".into()),
        ("address", format!("{HERE}:{port}")),
        ("interface", HERE.into()),
        ("code", code.into()),
        ("latency", "100".into()),
    ]
}

/// A computer that is live with `program`, and its code. How it sends is
/// stored before it starts: nothing listens outside of this computer.
fn on_air(name: &str, port: u16, program: &Program) -> (Host, String) {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join(STORE_FOLDER)).unwrap();
    let sending = support::sending(port);
    let kept = Kept {
        sending,
        ..Kept::default()
    };
    let kept = serde_json::to_string(&kept).unwrap();
    std::fs::write(folder.join(STORE_FOLDER).join("book"), kept).unwrap();
    let mut host = Host::again(folder);
    host.say(&HostMessage::StreamStart {
        video: program.layout.video.clone(),
        audio: program.layout.audio.clone(),
    });
    let deadline = Instant::now() + PATIENCE;
    while host.notified.is_empty() {
        assert!(Instant::now() < deadline, "no code was told");
        host.tick();
        while !matches!(host.next().0, PluginMessage::Pong { .. }) {}
    }
    let figures = |text: &String| -> String { text.chars().filter(char::is_ascii_digit).collect() };
    let code = host.notified.first().map(figures).unwrap();
    assert_eq!(code.len(), 8);
    (host, code)
}

fn median(mut all: Vec<i64>) -> i64 {
    all.sort_unstable();
    all[all.len() / 2]
}

/// Whether this computer left the test the time to play its two OpenRecords. If
/// not, how fast the plugin is cannot be told, and nothing is said about it.
fn kept_pace(sender: &Host, seen: &Seen) -> bool {
    let kept = sender.late < Duration::from_millis(60) && seen.asked >= 655;
    if !kept {
        eprintln!(
            "TOO BUSY A COMPUTER: packets up to {:?} late, {} pictures asked. The times are not checked.",
            sender.late, seen.asked
        );
    }
    kept
}

/// How far the beeps are from the flashes, in the middle.
fn apart(seen: &Seen) -> i64 {
    let nearest = |flash: &i64| {
        let away = seen.beeps.iter().map(|beep| beep - flash);
        away.min_by_key(|away| away.abs())
    };
    median(seen.flashes.iter().filter_map(nearest).collect())
}

#[test]
fn a_program_crosses_a_bad_network_with_its_sound_together() {
    let made = program(12, WIDTH as u32, HEIGHT as u32, 6_000);
    let port = free_port();
    let (sender, code) = on_air("sends", port, &made);
    let weather = Weather {
        lost: 20,
        delay: Duration::from_millis(2),
        jitter: Duration::from_millis(3),
    };
    let network = Network::to(port, weather);
    let mut receiver = Host::new("receives");
    receiver.settings(1, &receive_from(network.port, &code));
    let (sending, started) = play(sender, made);
    let seen = watch(&mut receiver, 11, |_| {});
    let sender = sending.join().unwrap();

    seen.save("receives");

    eprintln!(
        "{} pictures of {} asked, each in {} us, first {:?}",
        seen.pictures.len(),
        seen.asked,
        median(seen.answers.clone()),
        seen.pictures.first().map(|(at, n)| (at - started, n))
    );

    // Once it settled, every picture is there, in order, and on time.
    let settled: Vec<_> = seen
        .pictures
        .iter()
        .filter(|(at, _)| at - started > 4_000_000)
        .collect();
    assert!(settled.windows(2).all(|two| two[0].1 < two[1].1));
    if kept_pace(&sender, &seen) {
        assert!(settled.len() > 350, "{} pictures", settled.len());
        let missing = settled
            .windows(2)
            .filter(|two| two[1].1 - two[0].1 > 2)
            .count();
        assert!(missing <= 5, "{missing} holes");
        let delay = median(
            settled
                .iter()
                .map(|(at, n)| at - started - *n as i64 * 16_667)
                .collect(),
        );
        let apart = apart(&seen);
        eprintln!(
            "2 % lost, 2 to 5 ms each way, buffer 100 ms: {} us from the packet to the picture, sound {apart} us after it, longest answer {:?}",
            delay, seen.longest_answer
        );
        // The buffer, and the lead OpenRecord takes for the sound.
        assert!((180_000..230_000).contains(&delay), "{delay} us");
        assert!(apart.abs() < 30_000, "{apart} us apart");
        assert!(seen.beeps.len() >= 6, "{:?}", seen.beeps);
    }

    // Paired for good: both start again and no code is typed.
    let folders = [sender.stop(), receiver.stop()];
    for folder in &folders {
        let kept = std::fs::read_to_string(folder.join(STORE_FOLDER).join("book")).unwrap();
        assert!(kept.contains("fingerprint"), "{kept}");
    }
}

#[test]
fn a_cut_freezes_the_picture_and_it_comes_back_by_itself() {
    let made = program(12, WIDTH as u32, HEIGHT as u32, 6_000);
    let port = free_port();
    let (sender, code) = on_air("sends-cut", port, &made);
    let network = Network::to(port, Weather::default());
    let mut receiver = Host::new("receives-cut");
    receiver.settings(1, &receive_from(network.port, &code));
    let (sending, started) = play(sender, made);
    let seen = watch(&mut receiver, 11, |second| match second {
        3 => network.cut(true),
        5 => network.cut(false),
        _ => {}
    });
    seen.save("receives-cut");
    let sender = sending.join().unwrap();
    let kept_pace = kept_pace(&sender, &seen);
    sender.stop();
    receiver.stop();
    let at = |from: i64, to: i64| {
        let during = |at: i64| (from..to).contains(&((at - started) / 1_000_000));
        seen.pictures
            .iter()
            .filter(|(when, _)| during(*when))
            .count()
    };
    let each: Vec<usize> = (0..11).map(|second| at(second, second + 1)).collect();
    eprintln!("cut from 3 to 5 s, pictures in each second: {each:?}");
    assert!(at(5, 11) > 0, "nothing after the cut");
    if !kept_pace {
        return;
    }
    assert!(at(2, 3) > 40, "{}", at(2, 3));
    assert!(at(9, 11) > 100, "{} after the cut", at(9, 11));
    let before = seen
        .pictures
        .iter()
        .map(|(at, n)| (at - started, *n as i64));
    let before = before.filter(|(at, _)| (2_000_000..3_000_000).contains(at));
    let delay = median(before.map(|(at, n)| at - n * 16_667).collect());
    eprintln!("nothing lost, buffer 100 ms: {delay} us from the packet to the picture");
    let back = seen
        .pictures
        .iter()
        .find(|(when, _)| when - started > 5_000_000);
    let back = back.unwrap().0 - started - 5_000_000;
    eprintln!(
        "cut for 2 s: pictures again {} ms after it ended",
        back / 1_000
    );
}

/// The next picture given to `host`, asked for as source `picture`.
fn picture_of(host: &mut Host, picture: u32) -> Pixmap {
    host.ask_picture(picture);
    loop {
        if let (PluginMessage::VideoFrame { width, height, .. }, rgba) = host.next() {
            return pixmap(width, height, &rgba);
        }
    }
}

fn drawn(svg: &str) -> Pixmap {
    let mut options = Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = Tree::from_str(svg, &options).unwrap();
    let size = tree.size();
    let mut pixmap = Pixmap::new(size.width() as u32, size.height() as u32).unwrap();
    resvg::render(&tree, Transform::default(), &mut pixmap.as_mut());
    pixmap
}

/// Makes the pictures of `listing/` from what two plugins show.
#[test]
#[ignore = "writes in the repository"]
fn pictures_of_the_listing() {
    // The name of this computer is nobody's business.
    std::env::set_var("COMPUTERNAME", "Streaming PC");
    let made = program(9, WIDTH as u32, HEIGHT as u32, 12_000);
    let port = free_port();
    let (sender, code) = on_air("listing-sends", port, &made);
    let mut receiver = Host::new("listing-receives");
    let mut settings = receive_from(port, &code);
    settings.push(("figures", "true".into()));
    receiver.settings(1, &settings);
    let (sending, _) = play(sender, made);
    let seen = watch(&mut receiver, 6, |_| {});
    let (width, height, rgba) = seen.last.unwrap();
    let receiving = pixmap(width, height, &rgba);
    let mut sender = sending.join().unwrap();
    receiver.stop();
    // The program ended meanwhile: the card is asked for in another one.
    let made = program(8, WIDTH as u32, HEIGHT as u32, 12_000);
    let mut receiver =
        Host::again(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("listing-receives"));
    receiver.settings(1, &receive_from(port, ""));
    let own = [
        ("role", "send".to_owned()),
        ("interface", HERE.to_owned()),
        ("port", port.to_string()),
        ("name", "Gaming".to_owned()),
    ];
    sender.settings(1, &own);
    sender.say(&HostMessage::StreamStart {
        video: made.layout.video.clone(),
        audio: made.layout.audio.clone(),
    });
    let watching = std::thread::spawn(move || {
        watch(&mut receiver, 6, |_| {});
        receiver.stop();
    });
    let (sender, card) = play_and_look(sender, made);
    sender.stop();
    watching.join().unwrap();

    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("listing");
    card.save_png(folder.join("sending.png")).unwrap();
    receiving.save_png(folder.join("receiving.png")).unwrap();
    let logo = std::fs::read_to_string(folder.join("logo.svg")).unwrap();
    drawn(&logo).save_png(folder.join("logo.png")).unwrap();
    let mut banner = drawn(BANNER);
    for (shown, left) in [(&card, 60.0), (&receiving, 840.0)] {
        let scale = 700.0 / shown.width() as f32;
        let place = Transform::from_row(scale, 0.0, 0.0, scale, left, 330.0);
        let paint = PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..PixmapPaint::default()
        };
        banner.draw_pixmap(0, 0, shown.as_ref(), &paint, place, None);
    }
    banner.save_png(folder.join("banner.png")).unwrap();
}

const BANNER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="900">
<rect width="1600" height="900" fill="#0c0a14"/>
<g font-family="Segoe UI" fill="#f5f3ff">
<text x="60" y="150" font-size="84" font-weight="700">OR Network</text>
<text x="60" y="214" font-size="34" fill="#a1a1aa">The program of one computer on another, over your local network</text>
<text x="60" y="800" font-size="32">The computer that sends</text>
<text x="840" y="800" font-size="32">The one that receives (a test picture)</text></g>
<g fill="none" stroke="#7c3aed" stroke-width="3"><rect x="57" y="327" width="706" height="400" rx="4"/><rect x="837" y="327" width="706" height="400" rx="4"/></g>
<path d="M778 526h40M804 512l14 14-14 14" fill="none" stroke="#a78bfa" stroke-width="6" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;

/// Play `program`, and look at source 1 of `host` near its end.
fn play_and_look(mut host: Host, program: Program) -> (Host, Pixmap) {
    let start = Instant::now();
    let mut card = None;
    let mut ticked = 0;
    for packet in &program.packets {
        let at = Duration::from_micros(u64::try_from(packet.dts_us).unwrap_or(0));
        std::thread::sleep(at.saturating_sub(start.elapsed()));
        if start.elapsed().as_secs() > ticked {
            ticked += 1;
            host.tick();
            while !matches!(host.next().0, PluginMessage::Pong { .. }) {}
            if ticked == 5 {
                // The rate is counted from one look to the next.
                picture_of(&mut host, 1);
            }
        }
        if ticked == 6 && card.is_none() {
            card = Some(picture_of(&mut host, 1));
        }
        hand(&mut host, packet);
    }
    host.say(&HostMessage::StreamEnd {});
    (host, card.unwrap())
}
