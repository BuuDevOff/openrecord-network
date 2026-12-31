//! The computer that receives: it finds the other one, connects, and connects
//! again by itself for as long as somebody watches.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::discovery::Found;
use super::pairing::{read_code, session_secret, Ends, Exchange, MAX_WRONG};
use super::sender::kbps;
use super::wire::{read_control, read_packet, write_control, Broken, Control, MAX_STREAM};
use super::{identity, lan, Common, Link};
use crate::book::{lock, Known, Role};
use crate::time::now_us;
use crate::transport::{Arrived, Incoming, IncomingStatus, Layout, Sink, Stage};

const HANDSHAKE: Duration = Duration::from_secs(10);
/// The waits between two tries: the last one is repeated.
const RETRIES_MS: [u64; 5] = [200, 500, 1_000, 2_000, 4_000];
const PING_EVERY: Duration = Duration::from_millis(500);
/// Pings whose fastest answer gives the difference of the two clocks.
const PINGS: usize = 16;
/// Packets kept for a program whose start was not told yet.
const MAX_EARLY: usize = 256;

/// Which computer to receive from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Which {
    /// The one it knows, or the only one there is.
    Any,
    /// By the start of its fingerprint.
    Id(String),
    /// As the user typed it.
    Address(String),
}

#[derive(Default)]
struct Code {
    typed: Option<String>,
    /// Times it was tried without success. A code is not tried for ever: who
    /// pretends to be the other computer would have a guess each time.
    tries: u32,
    wrong: bool,
}

struct Shared {
    link: Arc<Common>,
    which: Which,
    address: Option<Ipv4Addr>,
    sink: Arc<dyn Sink>,
    status: Mutex<IncomingStatus>,
    code: Mutex<Code>,
    /// Moves when a new code was typed.
    typed: watch::Sender<()>,
}

/// Receives until dropped.
pub struct LinkReceiver {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl LinkReceiver {
    pub fn open(link: &Arc<Link>, which: Which, interface: &str, sink: Arc<dyn Sink>) -> Self {
        let address = lan::address_of(interface);
        let shared = Arc::new(Shared {
            link: Arc::clone(&link.common),
            which,
            address,
            sink,
            status: Mutex::default(),
            code: Mutex::default(),
            typed: watch::Sender::new(()),
        });
        let task = link.runtime.spawn(run(Arc::clone(&shared)));
        Self { shared, task }
    }
}

impl Incoming for LinkReceiver {
    fn status(&self) -> IncomingStatus {
        lock(&self.shared.status).clone()
    }

    fn set_code(&self, code: &str) {
        let typed = read_code(code);
        let mut current = lock(&self.shared.code);
        if current.typed != typed {
            *current = Code {
                typed,
                ..Code::default()
            };
            drop(current);
            self.shared.typed.send_replace(());
        }
    }
}

impl Drop for LinkReceiver {
    fn drop(&mut self) {
        // Its endpoint and its connection go with it.
        self.task.abort();
    }
}

impl Shared {
    fn stage(&self, stage: Stage) {
        lock(&self.status).stage = stage;
    }

    /// Where to connect now, or why nowhere.
    fn target(&self, found: &[Found]) -> Result<(SocketAddrV4, Option<String>), Stage> {
        let known = self.link.book.known(Role::Sends);
        match &self.which {
            Which::Address(text) => {
                let address = lan::read_address(text).ok_or(Stage::BadAddress)?;
                if !lan::is_local((*address.ip()).into()) {
                    return Err(Stage::NotLocal);
                }
                Ok((address, None))
            }
            Which::Id(id) => {
                let seen = found.iter().find(|one| one.id == *id);
                let before = known.iter().find(|one| one.fingerprint.starts_with(id));
                let address = seen
                    .map(|one| one.address)
                    .or_else(|| before.and_then(|one| one.address));
                let address = address.ok_or(Stage::Looking)?;
                Ok((address, Some(id.clone())))
            }
            Which::Any => {
                let is_known =
                    |one: &&Found| known.iter().any(|k| k.fingerprint.starts_with(&one.id));
                let chosen = found.iter().find(is_known).or(match found {
                    [only] => Some(only),
                    _ => None,
                });
                match (chosen, known.last().and_then(|one| one.address)) {
                    (Some(one), _) => Ok((one.address, Some(one.id.clone()))),
                    (None, _) if found.len() > 1 => Err(Stage::Several),
                    // Known, but the network carries no discovery.
                    (None, Some(address)) => Ok((address, None)),
                    (None, None) => Err(Stage::Looking),
                }
            }
        }
    }
}

/// Aborts a task with the future that started it.
struct Owned<T>(JoinHandle<T>);

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run(shared: Arc<Shared>) {
    let mut found = shared.link.discovery.found();
    let mut typed = shared.typed.subscribe();
    let endpoint = shared.address.and_then(|address| {
        let mut endpoint = super::endpoint(address, 0, None).ok()?;
        endpoint.set_default_client_config(shared.link.identity.client().ok()?);
        Some(endpoint)
    });
    let Some(endpoint) = endpoint else {
        shared.stage(Stage::NoInterface);
        return;
    };
    let mut tries = 0;
    loop {
        let now = found.borrow_and_update().clone();
        typed.mark_unchanged();
        let stage = match shared.target(&now) {
            Err(stage) => stage,
            Ok((address, id)) => {
                if lock(&shared.status).stage != Stage::Retrying {
                    shared.stage(Stage::Connecting);
                }
                let started = Instant::now();
                let ended = once(&shared, &endpoint, address, id).await;
                if started.elapsed() > Duration::from_secs(5) {
                    tries = 0;
                }
                ended
            }
        };
        let again = matches!(stage, Stage::Retrying | Stage::PairingClosed);
        shared.stage(stage);
        let wait = RETRIES_MS[tries.min(RETRIES_MS.len() - 1)];
        tries += 1;
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(wait)), if again => {}
            _ = found.changed() => tries = 0,
            _ = typed.changed() => tries = 0,
        }
    }
}

/// One connection, from its start to its end. Gives what to show after it.
async fn once(
    shared: &Arc<Shared>,
    endpoint: &Endpoint,
    address: SocketAddrV4,
    id: Option<String>,
) -> Stage {
    let Ok(connecting) = endpoint.connect(address.into(), identity::NAME) else {
        return Stage::Retrying;
    };
    let Ok(connection) = connecting.await else {
        return Stage::Retrying;
    };
    let entering = enter(shared, &connection, address, id.as_deref());
    let entered = match tokio::time::timeout(HANDSHAKE, entering).await {
        Ok(entered) => entered,
        Err(_) => Err(Stage::Retrying),
    };
    let (to, from) = match entered {
        Ok(streams) => streams,
        Err(stage) => {
            connection.close(0_u32.into(), b"");
            return stage;
        }
    };
    {
        let mut status = lock(&shared.status);
        status.stage = Stage::Connected;
        status.connections += 1;
    }
    let (epochs, told) = watch::channel(None);
    let packets = Owned(tokio::spawn(receive(
        Arc::clone(shared),
        connection.clone(),
        told,
    )));
    tokio::select! {
        _ = listen(shared, from, &epochs) => {}
        _ = ping(to) => {}
        _ = connection.closed() => {}
    }
    drop(packets);
    connection.close(0_u32.into(), b"");
    shared.sink.end();
    lock(&shared.status).kbps = 0;
    Stage::Retrying
}

type Streams = (SendStream, RecvStream);

async fn enter(
    shared: &Shared,
    connection: &Connection,
    address: SocketAddrV4,
    id: Option<&str>,
) -> Result<Streams, Stage> {
    let broken = |_| Stage::Retrying;
    let peer = identity::peer(connection).ok_or(Stage::Retrying)?;
    if id.is_some_and(|id| !peer.starts_with(id)) {
        // Another computer has that address now.
        return Err(Stage::Retrying);
    }
    let book = &shared.link.book;
    let known = book.knows(&peer, Role::Sends);
    let opened = connection.open_bi().await;
    let (mut to, mut from) = opened.map_err(|_| Stage::Retrying)?;
    let hello = Control::Hello {
        name: lan::computer_name(),
        known,
    };
    write_control(&mut to, &hello).await.map_err(broken)?;
    let mut answer = read_control(&mut from).await.map_err(broken)?;
    if answer == (Control::PairNow {}) {
        pair(shared, connection, &peer, &mut to, &mut from).await?;
        answer = read_control(&mut from).await.map_err(broken)?;
    } else if !known && answer != (Control::PairingClosed {}) {
        // It cannot be let in without having proved the code.
        return Err(Stage::Retrying);
    }
    let name = match answer {
        Control::Welcome { name } => lan::clean_name(&name),
        Control::PairingClosed {} => return Err(Stage::PairingClosed),
        _ => return Err(Stage::Retrying),
    };
    lock(&shared.status).from.clone_from(&name);
    book.remember(Known {
        fingerprint: peer,
        name,
        role: Role::Sends,
        address: Some(address),
    });
    Ok((to, from))
}

async fn pair(
    shared: &Shared,
    connection: &Connection,
    peer: &str,
    to: &mut SendStream,
    from: &mut RecvStream,
) -> Result<(), Stage> {
    let broken = |_| Stage::Retrying;
    let code = {
        let mut code = lock(&shared.code);
        if code.wrong || code.tries >= MAX_WRONG {
            return Err(Stage::WrongCode);
        }
        let typed = code.typed.clone().ok_or(Stage::NeedsCode)?;
        code.tries += 1;
        typed
    };
    let own = shared.link.identity.fingerprint();
    let ends = Ends {
        receiver: &own,
        sender: peer,
    };
    let secret = session_secret(connection).ok_or(Stage::Retrying)?;
    let (exchange, message) = Exchange::receiver(&code, ends, secret);
    let message = Control::Exchange { message };
    write_control(to, &message).await.map_err(broken)?;
    let Control::Exchange { message } = read_control(from).await.map_err(broken)? else {
        return Err(Stage::Retrying);
    };
    let agreed = exchange.finish(&message).ok_or(Stage::WrongCode)?;
    let proof = agreed.receiver_proof();
    write_control(to, &Control::Proof { proof })
        .await
        .map_err(broken)?;
    let answer = read_control(from).await.map_err(broken)?;
    let proved = matches!(&answer, Control::Proof { proof } if agreed.sender_proved(proof));
    let mut code = lock(&shared.code);
    if proved {
        code.tries = 0;
        return Ok(());
    }
    code.wrong = true;
    Err(Stage::WrongCode)
}

/// Read what the sender tells: the starts and ends of the program, and the
/// answers that give its clock.
async fn listen(
    shared: &Shared,
    mut from: RecvStream,
    epochs: &watch::Sender<Option<u32>>,
) -> Result<(), Broken> {
    let mut pings: Vec<(i64, i64)> = Vec::new();
    loop {
        match read_control(&mut from).await? {
            Control::Start {
                epoch,
                video,
                audio,
            } => {
                shared.sink.start(Layout { video, audio });
                epochs.send_replace(Some(epoch));
            }
            Control::End {} => {
                epochs.send_replace(None);
                shared.sink.end();
            }
            Control::Pong { at, here, lost } => {
                let now = now_us();
                let there_and_back = now.saturating_sub(at).max(0);
                let middle = at.saturating_add(there_and_back / 2);
                if pings.len() >= PINGS {
                    pings.remove(0);
                }
                pings.push((there_and_back, here.saturating_sub(middle)));
                if let Some((fastest, offset)) = pings.iter().min() {
                    shared.sink.clock_offset(*offset);
                    let mut status = lock(&shared.status);
                    status.lost = lost;
                    status.rtt_ms = *fastest as f32 / 1_000.0;
                }
            }
            _ => return Err(Broken),
        }
    }
}

async fn ping(mut to: SendStream) -> Result<(), Broken> {
    let mut every = tokio::time::interval(PING_EVERY);
    loop {
        every.tick().await;
        write_control(&mut to, &Control::Ping { at: now_us() }).await?;
    }
}

/// Take the packets, each from its stream, and hand over those of the program
/// that runs.
async fn receive(
    shared: Arc<Shared>,
    connection: Connection,
    mut epochs: watch::Receiver<Option<u32>>,
) {
    let mut reading = tokio::task::JoinSet::new();
    let mut early: Vec<(u32, Arrived)> = Vec::new();
    let mut current = None;
    let (mut bytes, mut since) = (0_u64, Instant::now());
    loop {
        tokio::select! {
            // A start is seen before the packets that follow it.
            biased;
            changed = epochs.changed() => {
                if changed.is_err() {
                    return;
                }
                current = *epochs.borrow_and_update();
                for (epoch, packet) in std::mem::take(&mut early) {
                    if Some(epoch) == current {
                        shared.sink.packet(packet);
                    }
                }
            }
            Some(done) = reading.join_next(), if !reading.is_empty() => {
                let Ok(Some((epoch, packet))) = done else {
                    continue;
                };
                let packet: Arrived = packet;
                bytes += packet.packet.data.len() as u64;
                if Some(epoch) == current {
                    shared.sink.packet(packet);
                } else if early.len() < MAX_EARLY {
                    early.push((epoch, packet));
                }
            }
            stream = connection.accept_uni() => {
                let Ok(mut stream) = stream else {
                    return;
                };
                reading.spawn(async move {
                    let whole = stream.read_to_end(MAX_STREAM).await.ok()?;
                    read_packet(whole, now_us())
                });
            }
        }
        let passed = since.elapsed();
        if passed >= Duration::from_secs(1) {
            lock(&shared.status).kbps = kbps(bytes, passed);
            (bytes, since) = (0, Instant::now());
        }
    }
}
