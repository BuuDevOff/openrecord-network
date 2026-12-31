//! A network between two sockets of this computer that loses datagrams, holds
//! them back and stops.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How bad it is, each way.
#[derive(Debug, Clone, Copy, Default)]
pub struct Weather {
    /// Datagrams lost of 1,000.
    pub lost: u64,
    pub delay: Duration,
    /// Up to this much more, at random: datagrams pass each other.
    pub jitter: Duration,
}

type Held = BinaryHeap<Reverse<(Instant, u64, bool, Vec<u8>)>>;

#[derive(Default)]
struct Shared {
    stopped: AtomicBool,
    cut: AtomicBool,
    lost: AtomicU64,
    held: Mutex<Held>,
    wake: Condvar,
    client: Mutex<Option<SocketAddr>>,
}

pub struct Network {
    pub port: u16,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Network {
    /// Carries what comes to `port` to `server` and back.
    pub fn to(server: u16, weather: Weather) -> Self {
        let front = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let back = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        back.connect(("127.0.0.1", server)).unwrap();
        let port = front.local_addr().unwrap().port();
        let shared = Arc::new(Shared::default());
        let mut threads = Vec::new();
        for up in [true, false] {
            let from = if up { &front } else { &back }.try_clone().unwrap();
            from.set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let shared = Arc::clone(&shared);
            threads.push(std::thread::spawn(move || {
                take(&from, up, weather, &shared)
            }));
        }
        let own = Arc::clone(&shared);
        threads.push(std::thread::spawn(move || give(&front, &back, &own)));
        Self {
            port,
            shared,
            threads,
        }
    }

    /// Nothing passes any more, or it does again.
    pub fn cut(&self, cut: bool) {
        self.shared.cut.store(cut, Ordering::SeqCst);
    }

    pub fn lost(&self) -> u64 {
        self.shared.lost.load(Ordering::SeqCst)
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn take(from: &UdpSocket, up: bool, weather: Weather, shared: &Shared) {
    let mut bytes = [0; 65_536];
    let mut random = if up {
        0x1234_5678_9abc_def1_u64
    } else {
        0xfedc_ba98_7654_3211
    };
    let mut next = 0;
    while !shared.stopped.load(Ordering::SeqCst) {
        let Ok((size, address)) = from.recv_from(&mut bytes) else {
            continue;
        };
        if up {
            *shared.client.lock().unwrap() = Some(address);
        }
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        if shared.cut.load(Ordering::SeqCst) || random % 1_000 < weather.lost {
            shared.lost.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        let more = weather.jitter.as_micros() as u64;
        let more = Duration::from_micros((random >> 20) % (more + 1));
        next += 1;
        let one = (
            Instant::now() + weather.delay + more,
            next,
            up,
            bytes[..size].to_vec(),
        );
        shared.held.lock().unwrap().push(Reverse(one));
        shared.wake.notify_one();
    }
}

fn give(front: &UdpSocket, back: &UdpSocket, shared: &Shared) {
    let mut held = shared.held.lock().unwrap();
    while !shared.stopped.load(Ordering::SeqCst) {
        let now = Instant::now();
        let due = held.peek().map(|Reverse(one)| one.0);
        match due {
            Some(due) if due <= now => {
                let Some(Reverse((_, _, up, bytes))) = held.pop() else {
                    continue;
                };
                if up {
                    let _ = back.send(&bytes);
                } else if let Some(client) = *shared.client.lock().unwrap() {
                    let _ = front.send_to(&bytes, client);
                }
            }
            due => {
                let wait = due.map_or(Duration::from_millis(50), |due| due - now);
                held = shared.wake.wait_timeout(held, wait).unwrap().0;
            }
        }
    }
}
