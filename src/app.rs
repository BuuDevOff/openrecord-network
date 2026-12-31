//! The conversation with OpenRecord: it answers each question at once, from
//! what the other threads have ready.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use openrecord_plugin_kit::protocol::{settings::Setting, Call, Outcome};
use openrecord_plugin_kit::sdk::{Draw, Event, Packet, PluginSession, SdkError, SoundWanted};

use crate::book::{Book, Kept, Role, Sending, SharedBook};
use crate::card::{draw, Card, Figures};
use crate::decode::{nv12, Decoding, Picture};
use crate::link::discovery::Running;
use crate::link::identity::Identity;
use crate::link::pairing::spaced;
use crate::link::receiver::{LinkReceiver, Which};
use crate::link::sender::LinkSender;
use crate::link::{lan, Link};
use crate::play::{Player, RATE};
use crate::settings::{self, Wanted, FORGET, NEW_CODE};
use crate::texts::{self, Language};
use crate::time::now_us;
use crate::transport::{Incoming, IncomingStatus, Layout, MediaPacket, Outgoing, Track};

/// The same as in `plugin.json`: OpenRecord checks.
pub const PLUGIN_ID: &str = "studio.openrecord.network";
pub const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What is stored, by key.
const BOOK: &str = "book";
const IDENTITY: &str = "identity";

const SECOND: i64 = 1_000_000;
/// A source nobody asked for this long is not used: nothing listens for it.
const UNUSED: i64 = 2 * SECOND;
/// A source is new for each letter typed in its settings: it connects once
/// it stays.
const SETTLED: i64 = 700_000;
/// The size of a card before the size of the program is known.
const CARD: (u32, u32) = (1920, 1080);

/// One source of a scene.
struct Source {
    wanted: Wanted,
    since: i64,
    asked: i64,
    shown: Shown,
    /// The figures over the picture, and when they were read.
    figures: Option<(Figures, i64)>,
}

/// What a source showed last: nothing is drawn again until it changes.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Nothing,
    Card(Box<Card>),
    Picture { reception: u64, revision: u64 },
}

impl Source {
    fn new(wanted: Wanted, now: i64) -> Self {
        Self {
            wanted,
            since: now,
            asked: now,
            shown: Shown::Nothing,
            figures: None,
        }
    }
}

type Key = (Which, String);

/// One connection to another computer, shared by the sources that show it.
struct Reception {
    /// Never the same twice.
    number: u64,
    // Before the player, which it feeds.
    incoming: LinkReceiver,
    player: Player,
}

/// What OpenRecord hears of the plugin: there is one sound for all of it.
struct Heard {
    key: Key,
    latency_ms: u32,
    code: String,
}

pub struct App<R, W> {
    session: PluginSession<R, W>,
    decoding: Arc<dyn Decoding>,
    folder: PathBuf,
    language: Language,
    book: SharedBook,
    link: Option<Arc<Link>>,
    sender: Option<(LinkSender, Sending)>,
    /// The program that is sent, while there is one.
    program: Option<Layout>,
    sources: BTreeMap<u32, Source>,
    receptions: BTreeMap<Key, Reception>,
    last_reception: u64,
    heard: Option<Heard>,
    sound_asked: i64,
    browser: Option<(String, Running)>,
    offered: Vec<Setting>,
    /// The code the user was told by a notification.
    told: Option<String>,
    rgba: Vec<u8>,
}

impl<R: Read, W: Write> App<R, W> {
    /// `folder` is where the plugin runs: its data folder.
    pub fn new(session: PluginSession<R, W>, decoding: Arc<dyn Decoding>, folder: PathBuf) -> Self {
        let kept = session.load(&folder, BOOK);
        Self {
            session,
            decoding,
            folder,
            language: Language::of_the_system(),
            book: kept.map_or_else(|| Book::new(Kept::default()), |text| Book::read(&text)),
            link: None,
            sender: None,
            program: None,
            sources: BTreeMap::new(),
            receptions: BTreeMap::new(),
            last_reception: 0,
            heard: None,
            sound_asked: i64::MIN / 2,
            browser: None,
            offered: Vec::new(),
            told: None,
            rgba: Vec::new(),
        }
    }

    /// Write the cards in `language` rather than in the one of the system.
    #[must_use]
    pub fn in_language(mut self, language: Language) -> Self {
        self.language = language;
        self
    }

    pub fn run(&mut self) -> Result<(), SdkError> {
        if self.session.holds("hotkeys") {
            self.session.offer_actions(settings::actions())?;
        }
        self.offer()?;
        loop {
            match self.session.next_event()? {
                Event::Tick(_) => self.tick()?,
                Event::Draw(asked) => self.draw(asked)?,
                Event::PictureSettings { picture, settings } => {
                    self.set(picture, Wanted::read(&settings));
                }
                Event::PictureEnd(picture) => {
                    self.sources.remove(&picture);
                }
                Event::MakeSound(wanted) => self.sound(wanted)?,
                Event::StreamStart { video, audio } => self.start(Layout { video, audio })?,
                Event::Packet(packet) => self.packet(packet),
                Event::StreamEnd => {
                    self.program = None;
                    if let Some((sender, _)) = &self.sender {
                        sender.end();
                    }
                }
                Event::Action(action) => self.act(&action)?,
                Event::Shutdown | Event::Closed => return Ok(()),
                _ => {}
            }
        }
    }

    /// Take what the user set for `picture`, again and again while they do.
    fn set(&mut self, picture: u32, wanted: Wanted) {
        let mut source = Source::new(wanted, now_us());
        if let Some(before) = self.sources.get(&picture) {
            let same_way = key_of(&before.wanted) == key_of(&source.wanted);
            let same_place = before.wanted.sending() == source.wanted.sending();
            if same_way && same_place && before.wanted.sends == source.wanted.sends {
                source.since = before.since;
            }
        }
        self.sources.insert(picture, source);
    }

    /// The part that is on the network, started when it is first needed.
    fn link(&mut self) -> Result<Option<Arc<Link>>, SdkError> {
        if self.link.is_none() {
            let kept = self.session.load(&self.folder, IDENTITY);
            let known = kept.and_then(|text| serde_json::from_str::<Identity>(&text).ok());
            let identity = match known {
                Some(identity) => identity,
                None => {
                    let Ok(made) = Identity::make() else {
                        return Ok(None);
                    };
                    if let Ok(value) = serde_json::to_string(&made) {
                        self.store(IDENTITY, value)?;
                    }
                    made
                }
            };
            self.link = Link::new(identity, Arc::clone(&self.book)).ok();
        }
        Ok(self.link.clone())
    }

    fn store(&mut self, key: &str, value: String) -> Result<Outcome, SdkError> {
        let key = key.to_owned();
        self.session.request(Call::Store { key, value })
    }

    /// Offer the settings, when they changed.
    fn offer(&mut self) -> Result<(), SdkError> {
        let mut computers: BTreeMap<String, String> = BTreeMap::new();
        for known in self.book.known(Role::Sends) {
            computers.insert(crate::link::identity::id_of(&known.fingerprint), known.name);
        }
        if let Some(link) = &self.link {
            for found in link.discovery.found().borrow().iter() {
                computers.insert(found.id.clone(), found.name.clone());
            }
        }
        let computers: Vec<_> = computers.into_iter().collect();
        let settings = settings::offered(&computers, &lan::interfaces());
        if settings != self.offered {
            // Refused when it is too soon: the next tick offers it again.
            if self.session.offer_settings(settings.clone())? == Outcome::Done {
                self.offered = settings;
            }
        }
        Ok(())
    }

    /// Once a second: let go of what is not used, and tell what changed.
    fn tick(&mut self) -> Result<(), SdkError> {
        let now = now_us();
        let used = |source: &&Source| now - source.asked < UNUSED;
        let mut keys: Vec<Key> = Vec::new();
        for source in self.sources.values().filter(used) {
            if !source.wanted.sends {
                keys.push(key_of(&source.wanted));
            }
        }
        if now - self.sound_asked < UNUSED {
            keys.extend(self.heard.as_ref().map(|heard| heard.key.clone()));
        }
        self.receptions.retain(|key, _| keys.contains(key));
        let shows_sending = self.sources.values().filter(used).any(|s| s.wanted.sends);
        if self.program.is_none() && !shows_sending {
            self.sender = None;
            self.told = None;
        }
        self.browse(&keys);
        self.tell_code()?;
        if let Some(book) = self.book.to_store() {
            self.store(BOOK, book)?;
        }
        self.offer()
    }

    /// Look for the other computers while a source or the sound needs one.
    fn browse(&mut self, keys: &[Key]) {
        let Some((_, interface)) = keys.first() else {
            self.browser = None;
            return;
        };
        if self.browser.as_ref().is_some_and(|(on, _)| on == interface) {
            return;
        }
        self.browser = None;
        let found = lan::address_of(interface).zip(self.link.as_ref());
        let running = found.and_then(|(address, link)| link.discovery.browse(address));
        self.browser = running.map(|running| (interface.clone(), running));
    }

    /// Notify the code once: the user may have no source that shows it.
    fn tell_code(&mut self) -> Result<(), SdkError> {
        let Some((sender, _)) = self.sender.as_ref().filter(|_| self.program.is_some()) else {
            return Ok(());
        };
        let status = sender.status();
        let text = match (status.port, &status.code) {
            (None, _) => self.language.of(
                "OR Network cannot listen on the network chosen.".to_owned(),
                "OR Network ne peut pas écouter sur le réseau choisi.".to_owned(),
            ),
            (_, Some(code)) => self.language.of(
                format!(
                    "OR Network: type the code {} on the other computer.",
                    spaced(code)
                ),
                format!(
                    "OR Network : tapez le code {} sur l'autre ordinateur.",
                    spaced(code)
                ),
            ),
            (_, None) => return Ok(()),
        };
        if self.told.as_ref() == Some(&text) {
            return Ok(());
        }
        self.told = Some(text.clone());
        self.session.request(Call::Notify { text })?;
        Ok(())
    }

    /// Listen as `sending` says, with the program when there is one.
    fn send_as(&mut self, sending: Sending) -> Result<(), SdkError> {
        if self.sender.as_ref().is_some_and(|(_, now)| *now == sending) {
            return Ok(());
        }
        let Some(link) = self.link()? else {
            return Ok(());
        };
        // The port is let go before it is taken again.
        self.sender = None;
        let sender = LinkSender::open(&link, &sending);
        if let Some(program) = &self.program {
            sender.start(program.clone());
        }
        self.sender = Some((sender, sending));
        Ok(())
    }

    fn start(&mut self, program: Layout) -> Result<(), SdkError> {
        self.program = Some(program.clone());
        self.send_as(self.book.sending())?;
        if let Some((sender, _)) = &self.sender {
            sender.start(program);
        }
        self.tell_code()
    }

    fn packet(&mut self, packet: Packet) {
        let Some((sender, _)) = &self.sender else {
            return;
        };
        sender.packet(MediaPacket {
            track: packet.audio_track.map_or(Track::Video, Track::Audio),
            pts_us: packet.pts_us,
            dts_us: packet.dts_us,
            // Decoding sound can start anywhere.
            keyframe: packet.keyframe || packet.audio_track.is_some(),
            data: Bytes::from(packet.data),
        });
    }

    fn act(&mut self, action: &str) -> Result<(), SdkError> {
        match action {
            NEW_CODE => {
                if let Some((sender, _)) = &self.sender {
                    sender.new_code();
                    self.told = None;
                    return self.tell_code();
                }
                let text = self.language.of(
                    "OR Network shows a code while this computer sends.",
                    "OR Network affiche un code pendant que cet ordinateur envoie.",
                );
                let text = text.to_owned();
                self.session.request(Call::Notify { text })?;
            }
            FORGET => {
                self.book.forget_all();
                self.receptions.clear();
                if let Some((sender, _)) = &self.sender {
                    sender.let_go();
                }
                let text = self.language.of(
                    "OR Network forgot the paired computers.",
                    "OR Network a oublié les ordinateurs associés.",
                );
                let text = text.to_owned();
                self.session.request(Call::Notify { text })?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The reception of `key`, made if there is none.
    fn receive(&mut self, key: &Key, latency_ms: u32, code: &str) -> Result<bool, SdkError> {
        if !self.receptions.contains_key(key) {
            let Some(link) = self.link()? else {
                return Ok(false);
            };
            let Ok(player) = Player::new(Arc::clone(&self.decoding), latency_ms) else {
                return Ok(false);
            };
            let incoming = LinkReceiver::open(&link, key.0.clone(), &key.1, player.sink());
            self.last_reception += 1;
            let reception = Reception {
                number: self.last_reception,
                incoming,
                player,
            };
            self.receptions.insert(key.clone(), reception);
            self.browse(std::slice::from_ref(key));
        }
        if let Some(reception) = self.receptions.get(key) {
            reception.player.set_buffer(latency_ms);
            if !code.is_empty() {
                reception.incoming.set_code(code);
            }
        }
        Ok(true)
    }

    fn sound(&mut self, asked: SoundWanted) -> Result<(), SdkError> {
        self.sound_asked = now_us();
        let mut takes = self.sources.values().filter(|source| {
            let settled = self.sound_asked - source.since >= SETTLED;
            settled && source.wanted.sound && !source.wanted.sends
        });
        if let Some(source) = takes.next() {
            self.heard = Some(Heard {
                key: key_of(&source.wanted),
                latency_ms: source.wanted.latency_ms,
                code: source.wanted.code.clone(),
            });
        }
        let mut samples = Vec::new();
        if let Some(heard) = self.heard.take().filter(|_| self.decoding.available()) {
            if self.receive(&heard.key, heard.latency_ms, &heard.code)? {
                let reception = self.receptions.get(&heard.key);
                samples = reception.map_or_else(Vec::new, |one| one.player.sound(asked.ms));
            }
            self.heard = Some(heard);
        }
        self.session.sound(asked, RATE, 2, &samples)
    }

    fn draw(&mut self, asked: Draw) -> Result<(), SdkError> {
        let now = now_us();
        let picture = asked.picture;
        let none = || Source::new(Wanted::read(&BTreeMap::new()), now);
        let source = self.sources.entry(picture).or_insert_with(none);
        source.asked = now;
        let settled = now - source.since >= SETTLED;
        let wanted = source.wanted.clone();
        if wanted.sends {
            if settled {
                self.book.set_sending(wanted.sending());
                self.send_as(wanted.sending())?;
            }
            let card = self.sending_card();
            return self.show_card(asked, card);
        }
        if !self.decoding.available() {
            let card = words(texts::no_decoder(self.language), CARD);
            return self.show_card(asked, card);
        }
        let key = key_of(&wanted);
        let there = self.receptions.contains_key(&key);
        if !(there || settled) || !self.receive(&key, wanted.latency_ms, &wanted.code)? {
            return self.session.no_frame(asked);
        }
        let Some(reception) = self.receptions.get(&key) else {
            return self.session.no_frame(asked);
        };
        if let (revision, Some(shown)) = reception.player.picture() {
            let now_shown = Shown::Picture {
                reception: reception.number,
                revision,
            };
            return self.show_picture(asked, &key, now_shown, &shown);
        }
        let card = receiving_card(reception, self.language);
        self.show_card(asked, card)
    }

    fn show_picture(
        &mut self,
        asked: Draw,
        key: &Key,
        shown: Shown,
        picture: &Picture,
    ) -> Result<(), SdkError> {
        let source = self.sources.get_mut(&asked.picture);
        let (Some(source), Some(reception)) = (source, self.receptions.get(key)) else {
            return self.session.no_frame(asked);
        };
        if source.shown == shown {
            return self.session.no_frame(asked);
        }
        nv12::to_rgba(picture, &mut self.rgba);
        if source.wanted.figures {
            let now = now_us();
            let height = picture.height;
            let old = source.figures.as_ref();
            if old.is_none_or(|(one, read)| now - read >= SECOND || !one.fits(height)) {
                let text = figures_line(reception, self.language);
                let same = old.is_some_and(|(one, _)| one.is(&text, height));
                match &mut source.figures {
                    Some((_, read)) if same => *read = now,
                    all => *all = Figures::new(text, height).map(|one| (one, now)),
                }
            }
            if let Some((figures, _)) = &source.figures {
                figures.over(&mut self.rgba, picture.width);
            }
        }
        source.shown = shown;
        self.session
            .frame(asked, picture.width, picture.height, &self.rgba)
    }

    fn show_card(&mut self, asked: Draw, card: Card) -> Result<(), SdkError> {
        let Some(source) = self.sources.get_mut(&asked.picture) else {
            return self.session.no_frame(asked);
        };
        if matches!(&source.shown, Shown::Card(shown) if **shown == card) {
            return self.session.no_frame(asked);
        }
        let Some(rgba) = draw(&card) else {
            return self.session.no_frame(asked);
        };
        let (width, height) = (card.width, card.height);
        source.shown = Shown::Card(Box::new(card));
        self.session.frame(asked, width, height, &rgba)
    }

    /// How this computer sends: the code, then who receives.
    fn sending_card(&self) -> Card {
        let l = self.language;
        let status = self.sender.as_ref().map(|(sender, _)| sender.status());
        let status = status.unwrap_or_default();
        let mut lines = Vec::new();
        if status.problem.is_some() {
            let text = l.of(
                "It cannot listen on the network chosen.",
                "Impossible d'écouter sur le réseau choisi.",
            );
            lines.push(text.to_owned());
        }
        if status.code.is_some() {
            let text = l.of(
                "Type this code in the OR Network source of the other computer. Keep this card off the air.",
                "Tapez ce code dans la source OR Network de l'autre ordinateur. Ne montrez pas cette carte à l'antenne.",
            );
            lines.push(text.to_owned());
        }
        if !status.on_air {
            let text = l.of(
                "The program is sent once you go live with the OR Network channel on.",
                "Le programme part quand vous lancez le stream avec le canal OR Network.",
            );
            lines.push(text.to_owned());
        }
        for one in &status.watchers {
            let (lost, left_out) = l.of(("lost", "left out"), ("perdus", "sautées"));
            lines.push(format!(
                "{} ({}): {}, {:.1} ms, {} {lost}, {} {left_out}",
                one.name,
                one.address,
                rate(one.kbps, l),
                one.rtt_ms,
                one.lost,
                one.skipped,
            ));
        }
        if let Some(port) = status.port {
            let on = self.sender.as_ref().map(|(_, on)| on.interface.as_str());
            let own: Vec<String> = match on.and_then(lan::address_of) {
                Some(one) if !one.is_unspecified() => vec![format!("{one}:{port}")],
                _ => {
                    let all = lan::interfaces().into_iter().take(3);
                    all.map(|one| format!("{}:{port}", one.address)).collect()
                }
            };
            lines.push(own.join(" · "));
        }
        let title = match (status.on_air, status.watchers.len()) {
            (_, 0) => l.of("No computer receives", "Aucun ordinateur ne reçoit"),
            (false, _) => l.of("Ready to send", "Prêt à envoyer"),
            (true, _) => l.of("Sending", "Envoi en cours"),
        };
        Card {
            width: CARD.0,
            height: CARD.1,
            title: title.to_owned(),
            large: status.code.as_deref().map(spaced),
            lines,
        }
    }
}

fn key_of(wanted: &Wanted) -> Key {
    (wanted.which.clone(), wanted.interface.clone())
}

fn words((title, detail): (String, String), (width, height): (u32, u32)) -> Card {
    Card {
        width,
        height,
        title,
        large: None,
        lines: vec![detail],
    }
}

/// Why there is no picture yet.
fn receiving_card(reception: &Reception, l: Language) -> Card {
    let layout = reception.player.layout();
    let size = layout.map(|layout| (layout.video.width, layout.video.height));
    let fits = |size: &(u32, u32)| {
        openrecord_plugin_kit::protocol::media::picture_bytes(size.0, size.1).is_some()
    };
    let size = size.filter(fits).unwrap_or(CARD);
    if let [Some(problem), _] = reception.player.problems() {
        return words(texts::problem(&problem, l), size);
    }
    let status = reception.incoming.status();
    words(texts::stage(&status.stage, &status.from, l), size)
}

fn rate(kbps: u32, l: Language) -> String {
    let unit = l.of("Mb/s", "Mbit/s");
    format!("{:.1} {unit}", f64::from(kbps) / 1_000.0)
}

/// The figures of a reception, on one line.
fn figures_line(reception: &Reception, l: Language) -> String {
    let status: IncomingStatus = reception.incoming.status();
    let figures = reception.player.figures();
    let latency = figures
        .latency_ms
        .map_or("-".to_owned(), |ms| ms.to_string());
    let (lost, left_out) = l.of(("lost", "left out"), ("perdus", "sautées"));
    let mut line = format!(
        "{latency} ms · {} · {} {lost} · {} {left_out}",
        rate(status.kbps, l),
        status.lost,
        figures.skipped,
    );
    if let [_, Some(_)] = reception.player.problems() {
        line += l.of(" · no sound", " · pas de son");
    }
    line
}
