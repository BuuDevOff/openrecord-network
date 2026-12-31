//! The computer that sends: it listens, lets in the computers it knows, and
//! gives each the program at the pace its network follows.

use std::collections::{BTreeMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tokio::sync::{mpsc, Notify, Semaphore};

use super::discovery::Running;
use super::pairing::{session_secret, Door, Ends, Exchange};
use super::wire::{read_control, write_control, Broken, Control, Header};
use super::{identity, lan, Common, Link};
use crate::book::{lock, Known, Role, Sending};
use crate::time::now_us;
use crate::transport::{Layout, MediaPacket, Outgoing, OutgoingStatus, Track, Watcher};

/// Computers that may receive at once.
pub const MAX_WATCHERS: usize = 4;
/// Connections in their first messages at once.
const MAX_ARRIVING: usize = 8;
/// How long the first messages may take.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// A picture that waited this long to leave is late: what waits is left out
/// up to the next keyframe.
const MAX_WAIT: Duration = Duration::from_millis(500);
/// The most that waits for one computer, and that is kept for who joins.
const MAX_WAITING: usize = 16 * 1024 * 1024;
const MAX_SOUNDS: usize = 64;
const RATE_EVERY: Duration = Duration::from_secs(1);

/// A packet on its way to every computer.
struct Outbound {
    header: Header,
    packet: MediaPacket,
}

struct Waiting {
    outbound: Arc<Outbound>,
    since: Instant,
    replayed: bool,
}

#[derive(Default)]
struct Queues {
    video: VecDeque<Waiting>,
    video_bytes: usize,
    audio: VecDeque<Waiting>,
    /// Pictures are left out until the next keyframe.
    skipping: bool,
    skipped: u64,
}

impl Queues {
    fn push(&mut self, outbound: &Arc<Outbound>, replayed: bool, now: Instant) {
        let waiting = Waiting {
            outbound: Arc::clone(outbound),
            since: now,
            replayed,
        };
        if outbound.header.track != Track::Video {
            if self.audio.len() >= MAX_SOUNDS {
                self.audio.pop_front();
            }
            self.audio.push_back(waiting);
            return;
        }
        let size = outbound.packet.data.len();
        let old = self
            .video
            .front()
            .is_some_and(|first| now.duration_since(first.since) > MAX_WAIT);
        if old || self.video_bytes + size > MAX_WAITING {
            self.skipped += self.video.len() as u64;
            self.video.clear();
            self.video_bytes = 0;
            self.skipping = true;
        }
        if self.skipping && !outbound.packet.keyframe {
            self.skipped += 1;
            return;
        }
        self.skipping = false;
        self.video_bytes += size;
        self.video.push_back(waiting);
    }

    fn pop(&mut self, sound: bool) -> Option<Waiting> {
        if sound {
            return self.audio.pop_front();
        }
        let next = self.video.pop_front()?;
        self.video_bytes -= next.outbound.packet.data.len();
        Some(next)
    }
}

/// One computer that receives.
struct Lane {
    name: String,
    address: SocketAddr,
    connection: Connection,
    queues: Mutex<Queues>,
    video: Notify,
    audio: Notify,
    control: mpsc::Sender<Control>,
    /// Bytes since the last count, when that was, and the rate then.
    rate: Mutex<(u64, Instant, u32)>,
}

impl Lane {
    fn push(&self, outbound: &Arc<Outbound>, replayed: bool, now: Instant) {
        lock(&self.queues).push(outbound, replayed, now);
        match outbound.header.track {
            Track::Video => self.video.notify_one(),
            Track::Audio(_) => self.audio.notify_one(),
        }
    }

    /// Tell it `message`. One that does not read what it is told is let go.
    fn tell(&self, message: Control) {
        if self.control.try_send(message).is_err() {
            self.connection.close(1_u32.into(), b"");
        }
    }

    fn count(&self, bytes: usize) {
        lock(&self.rate).0 += bytes as u64;
    }

    fn watcher(&self) -> Watcher {
        let mut rate = lock(&self.rate);
        let passed = rate.1.elapsed();
        if passed >= RATE_EVERY {
            rate.2 = kbps(rate.0, passed);
            (rate.0, rate.1) = (0, Instant::now());
        }
        Watcher {
            name: self.name.clone(),
            address: self.address.ip().to_string(),
            kbps: rate.2,
            rtt_ms: self.connection.rtt().as_secs_f32() * 1_000.0,
            lost: self.connection.stats().path.lost_packets,
            skipped: lock(&self.queues).skipped,
        }
    }
}

pub(super) fn kbps(bytes: u64, over: Duration) -> u32 {
    let kilobits = bytes as f64 * 8.0 / 1_000.0;
    (kilobits / over.as_secs_f64().max(0.001)) as u32
}

/// The program, and who takes it.
#[derive(Default)]
struct Hub {
    layout: Option<Layout>,
    epoch: u32,
    seq: BTreeMap<Track, u64>,
    /// The pictures since the last keyframe, for who joins.
    group: Vec<Arc<Outbound>>,
    group_bytes: usize,
    lanes: Vec<Arc<Lane>>,
}

impl Hub {
    fn opening(&self) -> Option<Control> {
        let layout = self.layout.clone()?;
        Some(Control::Start {
            epoch: self.epoch,
            video: layout.video,
            audio: layout.audio,
        })
    }

    fn clear(&mut self) {
        self.seq.clear();
        self.group.clear();
        self.group_bytes = 0;
    }

    fn start(&mut self, layout: Layout) {
        self.clear();
        self.epoch = self.epoch.wrapping_add(1);
        self.layout = Some(layout);
        for lane in &self.lanes {
            let mut queues = lock(&lane.queues);
            *queues = Queues {
                skipped: queues.skipped,
                ..Queues::default()
            };
            drop(queues);
            lane.tell(self.opening().unwrap_or(Control::End {}));
        }
    }

    fn end(&mut self) {
        self.clear();
        self.layout = None;
        self.lanes
            .iter()
            .for_each(|lane| lane.tell(Control::End {}));
    }

    fn packet(&mut self, packet: MediaPacket) {
        if self.layout.is_none() {
            return;
        }
        let seq = self.seq.entry(packet.track).or_default();
        let header = Header {
            track: packet.track,
            keyframe: packet.keyframe,
            replayed: false,
            epoch: self.epoch,
            seq: *seq,
            pts_us: packet.pts_us,
            dts_us: packet.dts_us,
            sent_us: now_us(),
        };
        *seq += 1;
        let outbound = Arc::new(Outbound { header, packet });
        let now = Instant::now();
        for lane in &self.lanes {
            lane.push(&outbound, false, now);
        }
        self.keep(outbound);
    }

    fn keep(&mut self, outbound: Arc<Outbound>) {
        if outbound.header.track != Track::Video {
            return;
        }
        let size = outbound.packet.data.len();
        if outbound.packet.keyframe {
            self.group.clear();
            self.group_bytes = 0;
        } else if self.group.is_empty() {
            return;
        }
        if self.group_bytes + size > MAX_WAITING / 2 {
            // Too much to give at once: who joins waits for a keyframe.
            self.group.clear();
            self.group_bytes = 0;
            return;
        }
        self.group_bytes += size;
        self.group.push(outbound);
    }

    /// Let `lane` in, with what it needs to show a picture at once.
    fn join(&mut self, lane: &Arc<Lane>) -> bool {
        self.lanes
            .retain(|one| one.connection.close_reason().is_none());
        if self.lanes.len() >= MAX_WATCHERS {
            return false;
        }
        if let Some(opening) = self.opening() {
            lane.tell(opening);
        }
        lock(&lane.queues).skipping = self.group.is_empty();
        let now = Instant::now();
        for outbound in &self.group {
            lane.push(outbound, true, now);
        }
        self.lanes.push(Arc::clone(lane));
        true
    }
}

struct Shared {
    link: Arc<Common>,
    name: String,
    hub: Mutex<Hub>,
    door: Mutex<Door>,
    /// One computer pairs at a time: a guess waits for the one before.
    pairing: Semaphore,
}

/// Listens until dropped.
pub struct LinkSender {
    shared: Arc<Shared>,
    endpoint: Result<Endpoint, String>,
    _said: Option<Running>,
}

impl LinkSender {
    pub fn open(link: &Arc<Link>, settings: &Sending) -> Self {
        Self::open_on(link, settings, lan::address_of(&settings.interface))
    }

    /// The same on `address`, or nowhere without one.
    pub fn open_on(link: &Arc<Link>, settings: &Sending, address: Option<Ipv4Addr>) -> Self {
        let name = lan::clean_name(&settings.name);
        let shared = Arc::new(Shared {
            link: Arc::clone(&link.common),
            name: if name.is_empty() {
                lan::computer_name()
            } else {
                name
            },
            hub: Mutex::default(),
            door: Mutex::default(),
            pairing: Semaphore::new(1),
        });
        if link.book.known(Role::Receives).is_empty() {
            lock(&shared.door).open();
        }
        let endpoint = listen(link, address, settings.port);
        let mut said = None;
        if let (Ok(endpoint), Some(address)) = (&endpoint, address) {
            link.runtime
                .spawn(accept(Arc::clone(&shared), endpoint.clone()));
            if let Ok(at) = endpoint.local_addr() {
                let discovery = &link.discovery;
                said = discovery.advertise(address, at.port(), &shared.name);
            }
        }
        Self {
            shared,
            endpoint,
            _said: said,
        }
    }

    /// Take a new computer, with a new code.
    pub fn new_code(&self) {
        lock(&self.shared.door).open();
    }

    /// Let go of every computer. The book is the caller's to clear.
    pub fn let_go(&self) {
        for lane in lock(&self.shared.hub).lanes.drain(..) {
            lane.connection.close(0_u32.into(), b"");
        }
        self.new_code();
    }
}

fn listen(link: &Link, address: Option<Ipv4Addr>, port: u16) -> Result<Endpoint, String> {
    let address = address.ok_or("no-interface")?;
    let config = link.identity.server().map_err(|e| e.to_string())?;
    let _inside = link.runtime.enter();
    super::endpoint(address, port, Some(config)).map_err(|e| e.to_string())
}

impl Outgoing for LinkSender {
    fn start(&self, layout: Layout) {
        lock(&self.shared.hub).start(layout);
    }

    fn packet(&self, packet: MediaPacket) {
        lock(&self.shared.hub).packet(packet);
    }

    fn end(&self) {
        lock(&self.shared.hub).end();
    }

    fn status(&self) -> OutgoingStatus {
        let hub = lock(&self.shared.hub);
        let open = |lane: &&Arc<Lane>| lane.connection.close_reason().is_none();
        let watchers = hub.lanes.iter().filter(open).map(|lane| lane.watcher());
        let address = self
            .endpoint
            .as_ref()
            .ok()
            .and_then(|e| e.local_addr().ok());
        OutgoingStatus {
            port: address.map(|at| at.port()),
            problem: self.endpoint.as_ref().err().cloned(),
            code: lock(&self.shared.door).code().map(str::to_owned),
            on_air: hub.layout.is_some(),
            watchers: watchers.collect(),
        }
    }
}

impl Drop for LinkSender {
    fn drop(&mut self) {
        if let Ok(endpoint) = &self.endpoint {
            endpoint.close(0_u32.into(), b"");
        }
    }
}

async fn accept(shared: Arc<Shared>, endpoint: Endpoint) {
    let arriving = Arc::new(Semaphore::new(MAX_ARRIVING));
    while let Some(incoming) = endpoint.accept().await {
        // Nothing is answered to an address that is not of the network.
        if !super::local_peer(incoming.remote_address()) {
            incoming.ignore();
            continue;
        }
        let Ok(place) = Arc::clone(&arriving).try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let entered = async {
                let connection = incoming.await?;
                let entered = enter(&shared, &connection).await;
                if entered.is_err() {
                    // Time for the last message to arrive.
                    let _ = tokio::time::timeout(Duration::from_secs(1), connection.closed()).await;
                    connection.close(1_u32.into(), b"");
                }
                entered.map(|(name, to, from)| (connection, name, to, from))
            };
            let entered = tokio::time::timeout(HANDSHAKE, entered).await;
            drop(place);
            if let Ok(Ok((connection, name, to, from))) = entered {
                serve(&shared, connection, name, to, from).await;
            }
        });
    }
}

type Entered = (String, SendStream, RecvStream);

/// The first messages: who it is, and the code if they never met.
async fn enter(shared: &Shared, connection: &Connection) -> Result<Entered, Broken> {
    let peer = identity::peer(connection).ok_or(Broken)?;
    let (mut to, mut from) = connection.accept_bi().await?;
    // The control stream goes before the sound and the pictures.
    let _ = to.set_priority(2);
    let Control::Hello { name, known } = read_control(&mut from).await? else {
        return Err(Broken);
    };
    let name = lan::clean_name(&name);
    let book = &shared.link.book;
    if !(known && book.knows(&peer, Role::Receives)) {
        pair(shared, connection, &peer, &mut to, &mut from).await?;
    }
    let address = match connection.remote_address() {
        SocketAddr::V4(at) => Some(SocketAddrV4::new(*at.ip(), 0)),
        SocketAddr::V6(_) => None,
    };
    book.remember(Known {
        fingerprint: peer,
        name: name.clone(),
        role: Role::Receives,
        address,
    });
    let welcome = Control::Welcome {
        name: shared.name.clone(),
    };
    write_control(&mut to, &welcome).await?;
    Ok((name, to, from))
}

async fn pair(
    shared: &Shared,
    connection: &Connection,
    peer: &str,
    to: &mut SendStream,
    from: &mut RecvStream,
) -> Result<(), Broken> {
    let _alone = shared.pairing.acquire().await.map_err(|_| Broken)?;
    if lock(&shared.door).code().is_none() {
        write_control(to, &Control::PairingClosed {}).await?;
        return Err(Broken);
    }
    write_control(to, &Control::PairNow {}).await?;
    let Control::Exchange { message } = read_control(from).await? else {
        return Err(Broken);
    };
    // From here on it is a try, whatever becomes of it.
    let code = lock(&shared.door).one_try().ok_or(Broken)?;
    let own = shared.link.identity.fingerprint();
    let ends = Ends {
        receiver: peer,
        sender: &own,
    };
    let secret = session_secret(connection).ok_or(Broken)?;
    let (exchange, answer) = Exchange::sender(&code, ends, secret);
    let agreed = exchange.finish(&message).ok_or(Broken)?;
    write_control(to, &Control::Exchange { message: answer }).await?;
    let Control::Proof { proof } = read_control(from).await? else {
        return Err(Broken);
    };
    if !agreed.receiver_proved(&proof) {
        write_control(to, &Control::WrongCode {}).await?;
        return Err(Broken);
    }
    lock(&shared.door).close();
    let proof = agreed.sender_proof();
    write_control(to, &Control::Proof { proof }).await
}

/// Give the program to one computer until the connection ends.
async fn serve(
    shared: &Shared,
    connection: Connection,
    name: String,
    to: SendStream,
    from: RecvStream,
) {
    let (control, messages) = mpsc::channel(64);
    let lane = Arc::new(Lane {
        name,
        address: connection.remote_address(),
        connection: connection.clone(),
        queues: Mutex::default(),
        video: Notify::new(),
        audio: Notify::new(),
        control,
        rate: Mutex::new((0, Instant::now(), 0)),
    });
    if lock(&shared.hub).join(&lane) {
        tokio::select! {
            _ = talk(to, messages) => {}
            _ = answer(from, &lane) => {}
            _ = give(&lane, true) => {}
            _ = give(&lane, false) => {}
            _ = connection.closed() => {}
        }
    }
    connection.close(0_u32.into(), b"");
    let mut hub = lock(&shared.hub);
    hub.lanes.retain(|one| !Arc::ptr_eq(one, &lane));
}

async fn talk(mut to: SendStream, mut messages: mpsc::Receiver<Control>) -> Result<(), Broken> {
    while let Some(message) = messages.recv().await {
        write_control(&mut to, &message).await?;
    }
    Ok(())
}

async fn answer(mut from: RecvStream, lane: &Lane) -> Result<(), Broken> {
    loop {
        if let Control::Ping { at } = read_control(&mut from).await? {
            lane.tell(Control::Pong {
                at,
                here: now_us(),
                lost: lane.connection.stats().path.lost_packets,
            });
        }
    }
}

/// Send the sound, or the pictures, each packet on a stream of its own.
async fn give(lane: &Lane, sound: bool) -> Result<(), Broken> {
    let wake = if sound { &lane.audio } else { &lane.video };
    loop {
        let next = lock(&lane.queues).pop(sound);
        let Some(waiting) = next else {
            wake.notified().await;
            continue;
        };
        let header = Header {
            replayed: waiting.replayed,
            ..waiting.outbound.header
        };
        let data = waiting.outbound.packet.data.clone();
        let size = data.len();
        let mut stream = lane.connection.open_uni().await?;
        let _ = stream.set_priority(i32::from(sound));
        stream.write_all(&header.write()).await?;
        stream.write_chunk(data).await?;
        let _ = stream.finish();
        lane.count(size);
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    fn outbound(track: Track, seq: u64, keyframe: bool, size: usize) -> Arc<Outbound> {
        let packet = MediaPacket {
            track,
            pts_us: 0,
            dts_us: 0,
            keyframe,
            data: Bytes::from(vec![0; size]),
        };
        let header = Header {
            track,
            keyframe,
            replayed: false,
            epoch: 0,
            seq,
            pts_us: 0,
            dts_us: 0,
            sent_us: 0,
        };
        Arc::new(Outbound { header, packet })
    }

    fn left(queues: &mut Queues) -> Vec<u64> {
        std::iter::from_fn(|| queues.pop(false))
            .map(|one| one.outbound.header.seq)
            .collect()
    }

    #[test]
    fn a_network_too_slow_skips_to_the_next_keyframe_and_keeps_the_sound() {
        let mut queues = Queues::default();
        let start = Instant::now();
        queues.push(&outbound(Track::Audio(0), 0, true, 10), false, start);
        for seq in 0..5 {
            queues.push(&outbound(Track::Video, seq, seq == 0, 10), false, start);
        }
        let late = start + MAX_WAIT + Duration::from_millis(1);
        queues.push(&outbound(Track::Video, 5, false, 10), false, late);
        queues.push(&outbound(Track::Video, 6, true, 10), false, late);
        queues.push(&outbound(Track::Video, 7, false, 10), false, late);
        assert_eq!(queues.skipped, 6);
        assert_eq!(left(&mut queues), [6, 7]);
        assert_eq!(queues.video_bytes, 0);
        assert!(queues.pop(true).is_some());
    }

    #[test]
    fn what_waits_is_bounded() {
        let mut queues = Queues::default();
        let now = Instant::now();
        for seq in 0..10 {
            let one = outbound(Track::Video, seq, true, MAX_WAITING / 4);
            queues.push(&one, false, now);
            assert!(queues.video_bytes <= MAX_WAITING);
        }
        for seq in 0..1_000 {
            queues.push(&outbound(Track::Audio(0), seq, true, 1), false, now);
        }
        assert_eq!(queues.audio.len(), MAX_SOUNDS);
    }
}
