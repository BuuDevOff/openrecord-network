//! The plugin in OpenRecord's own plugin host, twice: packaged, signed,
//! installed and run as a process with the limits a user's has. One is given a
//! program, the other shows it and is heard.
#![cfg(windows)]

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use openrecord_application::ports::encoding::{EncodedPacket, PacketFraming, VideoCodec};
use openrecord_application::ports::plugin_host::PluginHostPort;
use openrecord_application::ports::plugin_pictures::{PluginPicture, PluginPictures, PluginView};
use openrecord_application::ports::plugin_sounds::PluginSounds;
use openrecord_domain::plugin::PluginId;
use openrecord_media_core::{Timestamp, VideoFrame};
use openrecord_plugins::host::{HostConfig, PackageHost};
use openrecord_plugins::manifest::Target;
use openrecord_plugins::pack::pack;
use openrecord_plugins::runtime::PluginRuntime;
use openrecord_plugins::signature::SigningKey;
use openrecord_plugins::trust::{Publisher, TrustStore};
use or_network::book::Kept;
use or_network::transport::Track;
use support::streams::{number, program, Program};
use support::{free_port, sending, HERE};

const PATIENCE: Duration = Duration::from_secs(60);

/// One computer.
struct Computer {
    runtime: PluginRuntime,
    id: PluginId,
    data: PathBuf,
    start: Instant,
}

impl Computer {
    fn new(root: &Path, name: &str) -> Self {
        let root = root.join(name);
        std::fs::create_dir_all(&root).unwrap();
        let key = SigningKey::from_seed(&[7; 32]);
        let program = PathBuf::from(env!("CARGO_BIN_EXE_or-network"));
        let programs = [(Target::current().unwrap(), program)];
        let description = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
        let package = pack(&description, &programs, &root.join("package"), &key).unwrap();
        let publisher = Publisher {
            name: "The test".into(),
            key: key.public_key(),
            id_prefix: None,
        };
        let trust = TrustStore::new(None, vec![publisher]).unwrap();
        let config = HostConfig::new(root.join("data"), trust)
            .with_launcher(Arc::new(openrecord_platform::SystemPluginLauncher));
        let host = PackageHost::open(config).unwrap();
        let review = host.review(&package).unwrap();
        let id = review.manifest.id.clone();
        let asked = review.manifest.capabilities.clone();
        host.install(review, &asked).unwrap();
        Self {
            data: host.data_folder(&id),
            runtime: PluginRuntime::new(Arc::new(host), Arc::default()),
            id,
            start: Instant::now(),
        }
    }

    fn turn_on(&self) {
        self.runtime.set_enabled(&self.id, true).unwrap();
        let deadline = Instant::now() + PATIENCE;
        while self.runtime.settings(&self.id).is_empty() {
            let status = &self.runtime.installed().unwrap()[0].status;
            assert!(Instant::now() < deadline, "no setting offered: {status:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Give it the whole program, at its pace.
    fn stream(&self, program: &Program) {
        let media = self.runtime.host().media(&self.id);
        let layout = &program.layout;
        media
            .start_stream(layout.video.clone(), layout.audio.clone())
            .unwrap();
        let start = Instant::now();
        for packet in &program.packets {
            let at = Duration::from_micros(u64::try_from(packet.dts_us).unwrap_or(0));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            let time = |us: i64| Timestamp::from_nanos(us * 1_000);
            let is_video = packet.track == Track::Video;
            let one = EncodedPacket {
                video_codec: is_video.then_some(VideoCodec::H264),
                framing: if is_video {
                    PacketFraming::AnnexB
                } else {
                    PacketFraming::Raw
                },
                data: packet.data.to_vec().into(),
                pts: time(packet.pts_us),
                dts: time(packet.dts_us),
                is_keyframe: packet.keyframe,
            };
            media.send_packet(one, (!is_video).then_some(0)).unwrap();
        }
        media.end_stream();
    }
}

#[test]
fn two_of_the_plugin_in_the_real_host_show_and_play_the_program() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("in-openrecord");
    let _ = std::fs::remove_dir_all(&root);
    let made = program(10, 1280, 720, 6_000);
    let port = free_port();
    let [sends, receives] = ["sends", "receives"].map(|name| Computer::new(&root, name));
    // They know each other already: the code is in `two_computers.rs`.
    support::acquaint(&sends.data, &receives.data, sending(port));
    sends.turn_on();
    receives.turn_on();

    let settings = [
        ("role", "receive".to_owned()),
        ("from", "address".to_owned()),
        ("address", format!("{HERE}:{port}")),
        ("interface", HERE.to_owned()),
    ];
    let view = PluginView {
        plugin: receives.id.clone(),
        settings: settings.map(|(key, value)| (key.to_owned(), value)).into(),
        place: None,
    };
    let (mut numbers, mut loud, mut last) = (Vec::new(), 0, None);
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| sends.stream(&made));
        let mut asked = std::collections::VecDeque::new();
        let (started, mut played) = (Instant::now(), 0);
        while !sending.is_finished() {
            receives.runtime.want(&view, receives.start.elapsed());
            if let (
                revision,
                PluginPicture::Frame(VideoFrame::Cpu {
                    data,
                    width,
                    height,
                    ..
                }),
            ) = receives.runtime.shown(&view)
            {
                if last.replace(revision) != Some(revision) && (width, height) == (1280, 720) {
                    numbers.push(number(&data, 1280, 720).0);
                }
            }
            // One block of sound is played every 20 ms, four are asked ahead.
            let due = started.elapsed() >= Duration::from_millis(played * 20);
            while asked.len() < 4 {
                let Ok(number) = receives.runtime.ask(&receives.id, 20) else {
                    break;
                };
                asked.push_back(number);
            }
            if let (Some(first), true) = (asked.front().copied(), due) {
                if let Ok(Some(block)) = receives.runtime.take(&receives.id, first) {
                    asked.pop_front();
                    played += 1;
                    loud += usize::from(block.samples.iter().any(|s| s.abs() > 0.1));
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let status = |one: &Computer| one.runtime.installed().unwrap()[0].status;
    eprintln!(
        "{} pictures, {loud} blocks of beep, {:?}, {:?}",
        numbers.len(),
        status(&sends),
        status(&receives)
    );
    if let (
        _,
        PluginPicture::Frame(VideoFrame::Cpu {
            data,
            width,
            height,
            ..
        }),
    ) = receives.runtime.shown(&view)
    {
        let mut shown = resvg::tiny_skia::Pixmap::new(width, height).unwrap();
        shown.data_mut().copy_from_slice(&data);
        shown.save_png(root.with_extension("png")).unwrap();
    }
    assert!(numbers.iter().max() > Some(&400), "{:?}", numbers.last());
    assert!(numbers.len() > 200, "{} pictures", numbers.len());
    assert!(loud > 10, "{loud} blocks of beep");
    sends.runtime.shut_down();
    receives.runtime.shut_down();
    let kept = std::fs::read_to_string(sends.data.join("store").join("book")).unwrap();
    assert_eq!(serde_json::from_str::<Kept>(&kept).unwrap().known.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}
