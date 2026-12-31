//! Plays a received program: puts it in order, decodes it a little before it
//! is due, and keeps the sound and the picture together.

mod clock;
mod jitter;
mod sound;

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::book::lock;
use crate::decode::{AudioDecoder, Decoding, Picture, Problem, Samples, VideoDecoder};
use crate::time::now_us;
use crate::transport::{Arrived, Layout, Sink, Track};
use clock::Playout;
use jitter::{Next, Queue};
use sound::Sound;
pub use sound::RATE;

const MS: i64 = 1_000;
/// OpenRecord plays a block of sound this long after it asks for it
/// (ADR-0342): the pictures wait as long, while the sound is used.
const SOUND_LEAD_US: i64 = 80 * MS;
/// The sound is not used any more when nothing was asked for this long.
const SOUND_UNUSED_US: i64 = 1_000 * MS;
/// Asked for again after this long, it starts with several blocks at once.
const SOUND_PAUSED_US: i64 = 200 * MS;
/// How long before it is due a picture is decoded.
const PICTURE_LEAD_US: i64 = 35 * MS;
/// The same for the sound.
const DECODED_AHEAD_US: i64 = 40 * MS;
/// Decoded pictures that wait: 8 of 1920 x 1080 are 25 MB.
const MAX_PICTURES: usize = 8;
const MAX_SPARE: usize = 3;
const MAX_SENT: usize = 256;

/// The numbers of a reception.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Figures {
    /// From the moment the plugin of the other computer was handed a picture
    /// to the moment this one gave it to OpenRecord.
    pub latency_ms: Option<u32>,
    /// Pictures never decoded, because one before them did not come.
    pub skipped: u64,
    /// Pictures decoded after they were due.
    pub late: u64,
    /// Blocks of sound with a hole.
    pub holes: u64,
}

#[derive(Default)]
struct State {
    stopped: bool,
    /// Moves when a program starts or ends.
    generation: u64,
    layout: Option<Layout>,
    clock: Playout,
    video: Queue,
    audio: Queue,
    pictures: VecDeque<Picture>,
    shown: Option<Arc<Picture>>,
    /// Moves when `shown` does.
    revision: u64,
    spare: Vec<Vec<u8>>,
    sound: Sound,
    sound_asked: Option<i64>,
    buffer_us: i64,
    /// The other clock minus this one.
    offset_us: Option<i64>,
    /// When the other computer was handed a picture, by its time.
    sent: VecDeque<(i64, i64)>,
    figures: Figures,
    no_video: Option<Problem>,
    no_audio: Option<Problem>,
}

impl State {
    fn hears(&self, now: i64) -> bool {
        self.sound_asked
            .is_some_and(|asked| now - asked < SOUND_UNUSED_US)
    }

    /// What is added to the shortest way.
    fn delay(&self, now: i64) -> i64 {
        self.buffer_us + if self.hears(now) { SOUND_LEAD_US } else { 0 }
    }

    fn due(&self, pts_us: i64, now: i64) -> i64 {
        self.clock.due(pts_us).unwrap_or(i64::MAX / 2) + self.delay(now)
    }

    /// Move on to the newest picture due at `now`.
    fn show(&mut self, now: i64) {
        let mut newest = None;
        while let Some(next) = self.pictures.front() {
            if self.due(next.pts_us, now) > now {
                break;
            }
            let passed = newest.replace(self.pictures.pop_front());
            self.reuse(passed.flatten());
        }
        let Some(picture) = newest.flatten() else {
            return;
        };
        if let Some(offset) = self.offset_us {
            let sent = self.sent.iter().find(|(pts, _)| *pts == picture.pts_us);
            if let Some((_, sent)) = sent {
                let took = (now - (sent - offset)).max(0) / MS;
                self.figures.latency_ms = u32::try_from(took).ok();
            }
        }
        self.sent.retain(|(pts, _)| *pts > picture.pts_us);
        let before = self.shown.replace(Arc::new(picture));
        self.reuse(before.and_then(Arc::into_inner));
        self.revision += 1;
    }

    fn reuse(&mut self, picture: Option<Picture>) {
        if let Some(picture) = picture.filter(|_| self.spare.len() < MAX_SPARE) {
            self.spare.push(picture.nv12);
        }
    }

    fn clear(&mut self) {
        self.generation += 1;
        self.clock = Playout::default();
        self.video = Queue::default();
        self.audio = Queue::default();
        self.pictures.clear();
        self.sent.clear();
        self.sound.restart();
        self.no_video = None;
        self.no_audio = None;
        self.figures.latency_ms = None;
        if self.shown.take().is_some() {
            self.revision += 1;
        }
    }

    /// What the decoding thread does next.
    fn step(&mut self, now: i64) -> Step {
        self.show(now);
        let hears = self.hears(now);
        let buffer = self.buffer_us;
        let clock = &self.clock;
        let due = |arrived: &Arrived| {
            let due = clock.due(arrived.packet.dts_us);
            due.unwrap_or(i64::MAX / 2) + buffer
        };
        // The sound is given to OpenRecord as early as the pictures are
        // held back for it: the two cancel out.
        let sound = self.audio.next(now, |one| due(one) - DECODED_AHEAD_US);
        let mut until = match sound {
            Next::Decode(one) => return Step::Sound(one, hears),
            Next::Skip(_) => return Step::Again,
            Next::Wait(until) => until,
        };
        if self.pictures.len() >= MAX_PICTURES {
            let first = self.pictures.front().map(|one| one.pts_us);
            until = earliest(until, first.map(|pts| self.due(pts, now)));
            return Step::Wait(until);
        }
        let held_back = if hears { SOUND_LEAD_US } else { 0 };
        let lead = held_back - PICTURE_LEAD_US;
        match self.video.next(now, |one| due(one) + lead) {
            Next::Decode(one) => {
                if self.sent.len() >= MAX_SENT {
                    self.sent.pop_front();
                }
                self.sent.push_back((one.packet.pts_us, one.sent_us));
                Step::Picture(one, std::mem::take(&mut self.spare))
            }
            Next::Skip(left_out) => {
                self.figures.skipped += left_out;
                if left_out > 0 {
                    Step::NewDecoder
                } else {
                    Step::Again
                }
            }
            Next::Wait(at) => Step::Wait(earliest(until, at)),
        }
    }
}

fn earliest(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (one, None) | (None, one) => one,
    }
}

enum Step {
    /// A packet of sound, and whether somebody hears it.
    Sound(Box<Arrived>, bool),
    Picture(Box<Arrived>, Vec<Vec<u8>>),
    NewDecoder,
    Again,
    Wait(Option<i64>),
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    decoding: Arc<dyn Decoding>,
}

impl Shared {
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.wake.notify_one();
    }
}

/// Plays what its [`Sink`] is given until dropped.
pub struct Player {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// Where the network puts the packets of a [`Player`].
struct Entrance(Arc<Shared>);

impl Player {
    pub fn new(decoding: Arc<dyn Decoding>, buffer_ms: u32) -> std::io::Result<Self> {
        let state = State {
            buffer_us: i64::from(buffer_ms) * MS,
            ..State::default()
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            wake: Condvar::new(),
            decoding,
        });
        let own = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("or-decode".to_owned())
            .spawn(move || decode(&own))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub fn sink(&self) -> Arc<dyn Sink> {
        Arc::new(Entrance(Arc::clone(&self.shared)))
    }

    pub fn set_buffer(&self, buffer_ms: u32) {
        let buffer_us = i64::from(buffer_ms) * MS;
        if lock(&self.shared.state).buffer_us != buffer_us {
            self.shared.change(|state| state.buffer_us = buffer_us);
        }
    }

    /// The picture due now, and a number that moves when it does.
    pub fn picture(&self) -> (u64, Option<Arc<Picture>>) {
        let mut state = lock(&self.shared.state);
        let waited = state.pictures.len();
        state.show(now_us());
        let shown = (state.revision, state.shown.clone());
        let room = waited >= MAX_PICTURES && state.pictures.len() < MAX_PICTURES;
        drop(state);
        if room {
            self.shared.wake.notify_one();
        }
        shown
    }

    /// The next `ms` of sound, 48 kHz left and right; nothing while there is
    /// no program.
    pub fn sound(&self, ms: u32) -> Vec<f32> {
        let now = now_us();
        let mut state = lock(&self.shared.state);
        let state = &mut *state;
        let before = state.sound_asked.replace(now);
        let paused = before.is_none_or(|before| now - before > SOUND_PAUSED_US);
        if paused {
            state.sound.restart();
            self.shared.wake.notify_one();
        }
        let heard = state.layout.as_ref().is_some_and(|l| !l.audio.is_empty());
        let moment = state.clock.moment(now).filter(|_| heard);
        let Some(moment) = moment else {
            return Vec::new();
        };
        let early = if paused { SOUND_LEAD_US } else { 0 };
        let frames = (RATE * ms / 1_000) as usize;
        let read = state.sound.read(moment - state.buffer_us, early, frames);
        state.figures.holes = state.sound.holes;
        read
    }

    pub fn figures(&self) -> Figures {
        lock(&self.shared.state).figures.clone()
    }

    /// The size of the program, while there is one.
    pub fn layout(&self) -> Option<Layout> {
        lock(&self.shared.state).layout.clone()
    }

    /// Why there is no picture, and no sound.
    pub fn problems(&self) -> [Option<Problem>; 2] {
        let state = lock(&self.shared.state);
        [state.no_video.clone(), state.no_audio.clone()]
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.change(|state| state.stopped = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Sink for Entrance {
    fn start(&self, layout: Layout) {
        self.0.change(|state| {
            state.clear();
            state.layout = Some(layout);
        });
    }

    fn packet(&self, arrived: Arrived) {
        self.0.change(|state| {
            if state.layout.is_none() {
                return;
            }
            state.clock.learn(&arrived);
            match arrived.packet.track {
                Track::Video => state.video.push(arrived),
                Track::Audio(0) => state.audio.push(arrived),
                // OpenRecord gives a plugin one mix.
                Track::Audio(_) => {}
            }
        });
    }

    fn end(&self) {
        self.0.change(|state| {
            state.clear();
            state.layout = None;
        });
    }

    fn clock_offset(&self, offset_us: i64) {
        lock(&self.0.state).offset_us = Some(offset_us);
    }
}

/// The decoders of one program.
#[derive(Default)]
struct Decoders {
    generation: u64,
    layout: Option<Layout>,
    video: Option<Box<dyn VideoDecoder>>,
    audio: Option<Box<dyn AudioDecoder>>,
}

/// The decoding thread. It sleeps until a packet is to be decoded.
fn decode(shared: &Shared) {
    let mut decoders = Decoders::default();
    let mut state = lock(&shared.state);
    while !state.stopped {
        if state.generation != decoders.generation {
            decoders = Decoders {
                generation: state.generation,
                layout: state.layout.clone(),
                ..Decoders::default()
            };
            continue;
        }
        let now = now_us();
        let step = state.step(now);
        state = match step {
            Step::Again => state,
            Step::NewDecoder => {
                decoders.video = None;
                state
            }
            Step::Wait(None) => wait(shared, state, None),
            Step::Wait(Some(at)) => wait(shared, state, Some(at - now)),
            Step::Sound(packet, true) => {
                drop(state);
                let done = sound(shared, &mut decoders, &packet);
                let mut state = lock(&shared.state);
                if state.generation == decoders.generation {
                    match done {
                        Ok(all) => {
                            for one in all {
                                let Samples {
                                    pts_us,
                                    rate,
                                    channels,
                                    samples,
                                } = one;
                                state.sound.push(pts_us, rate, channels, &samples);
                            }
                        }
                        Err(problem) => state.no_audio = Some(problem),
                    }
                }
                state
            }
            Step::Sound(_, false) => state,
            Step::Picture(packet, mut spare) => {
                drop(state);
                let mut out = Vec::new();
                let done = picture(shared, &mut decoders, &packet, &mut spare, &mut out);
                let mut state = lock(&shared.state);
                state.spare.append(&mut spare);
                if state.generation == decoders.generation {
                    decoded(&mut state, &mut decoders, out, done);
                }
                state
            }
        };
    }
}

fn wait<'a>(
    shared: &'a Shared,
    state: MutexGuard<'a, State>,
    micros: Option<i64>,
) -> MutexGuard<'a, State> {
    let Some(micros) = micros else {
        let woken = shared.wake.wait(state);
        return woken.unwrap_or_else(std::sync::PoisonError::into_inner);
    };
    let time = Duration::from_micros(u64::try_from(micros).unwrap_or(0).clamp(200, 60_000_000));
    let woken = shared.wake.wait_timeout(state, time);
    woken.unwrap_or_else(std::sync::PoisonError::into_inner).0
}

/// Take the pictures that came out.
fn decoded(
    state: &mut State,
    decoders: &mut Decoders,
    out: Vec<Picture>,
    done: Result<(), Problem>,
) {
    let now = now_us();
    for picture in out {
        state.figures.late += u64::from(state.due(picture.pts_us, now) < now);
        state.pictures.push_back(picture);
        state.no_video = None;
    }
    if let Err(problem) = done {
        if matches!(problem, Problem::Broken(_)) {
            decoders.video = None;
            state.video.restart();
        }
        state.no_video = Some(problem);
    }
}

fn sound(
    shared: &Shared,
    decoders: &mut Decoders,
    arrived: &Arrived,
) -> Result<Vec<Samples>, Problem> {
    let mut out = Vec::new();
    let track = decoders.layout.as_ref().and_then(|l| l.audio.first());
    let (Some(track), false) = (track, arrived.packet.data.is_empty()) else {
        return Ok(out);
    };
    let decoder = match &mut decoders.audio {
        Some(open) => open,
        none => none.insert(shared.decoding.audio(track)?),
    };
    let fed = decoder.feed(&arrived.packet.data, arrived.packet.pts_us, &mut out);
    if fed.is_err() {
        decoders.audio = None;
    }
    fed.map(|()| out)
}

fn picture(
    shared: &Shared,
    decoders: &mut Decoders,
    arrived: &Arrived,
    spare: &mut Vec<Vec<u8>>,
    out: &mut Vec<Picture>,
) -> Result<(), Problem> {
    let Some(layout) = &decoders.layout else {
        return Ok(());
    };
    let decoder = match &mut decoders.video {
        Some(open) => open,
        none => none.insert(shared.decoding.video(&layout.video)?),
    };
    decoder.feed(&arrived.packet.data, arrived.packet.pts_us, spare, out)
}
