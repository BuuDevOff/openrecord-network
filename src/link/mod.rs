//! OpenRecord Link: the program of one OpenRecord on another, over QUIC.
//!
//! It is not NDI and does not speak to NDI devices.
//!
//! - The computer that sends listens on UDP; the one that receives connects.
//! - Each has a certificate of its own ([`identity`]). They know each other
//!   by its SHA-256, exchanged once under a short code ([`pairing`]).
//! - A control stream carries what the program is made of. Each packet has a
//!   QUIC stream of its own ([`wire`]), so that one which is late does not
//!   hold back the sound.
//! - [`lan`] keeps all of it on the local network, [`discovery`] finds the
//!   other computers.

pub mod discovery;
pub mod identity;
pub mod lan;
mod pace;
pub mod pairing;
pub mod receiver;
pub mod sender;
pub mod wire;

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use quinn::{Endpoint, EndpointConfig, IdleTimeout, TokioRuntime, TransportConfig, VarInt};
use tokio::runtime::Runtime;

use crate::book::SharedBook;
use discovery::Discovery;
use identity::Identity;

/// The port listened on unless the user chooses another.
pub const DEFAULT_PORT: u16 = 47_810;

/// A connection that says nothing for this long is lost.
const SILENCE: Duration = Duration::from_secs(3);
const KEEP_ALIVE: Duration = Duration::from_millis(700);
/// The most that waits in a connection, on each side.
const WINDOW: u32 = 16 * 1024 * 1024;
const STREAMS: u32 = 256;
const SOCKET_BUFFER: usize = 2 * 1024 * 1024;

/// What sending and receiving share. The tasks hold it, and never the thread
/// they run on.
pub struct Common {
    pub identity: Identity,
    pub book: SharedBook,
    pub discovery: Discovery,
}

/// [`Common`], and the one thread of the network.
pub struct Link {
    runtime: Runtime,
    common: Arc<Common>,
}

impl Deref for Link {
    type Target = Common;

    fn deref(&self) -> &Common {
        &self.common
    }
}

impl Link {
    pub fn new(identity: Identity, book: SharedBook) -> io::Result<Arc<Self>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("or-link")
            .enable_all()
            .build()?;
        let discovery = Discovery::new(runtime.handle().clone(), identity.id());
        Ok(Arc::new(Self {
            runtime,
            common: Arc::new(Common {
                identity,
                book,
                discovery,
            }),
        }))
    }
}

/// A QUIC endpoint on `address`, or on any port when `port` is taken.
fn endpoint(
    address: Ipv4Addr,
    port: u16,
    server: Option<quinn::ServerConfig>,
) -> io::Result<Endpoint> {
    let bound = UdpSocket::bind(SocketAddrV4::new(address, port))
        .or_else(|_| UdpSocket::bind(SocketAddrV4::new(address, 0)))?;
    let options = socket2::SockRef::from(&bound);
    // A system that gives less still works.
    let _ = options.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = options.set_send_buffer_size(SOCKET_BUFFER);
    let runtime = Arc::new(TokioRuntime);
    Endpoint::new(EndpointConfig::default(), server, bound, runtime)
}

fn transport() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config
        .max_idle_timeout(IdleTimeout::try_from(SILENCE).ok())
        .keep_alive_interval(Some(KEEP_ALIVE))
        // A local network answers in a few milliseconds, not in 333.
        .initial_rtt(Duration::from_millis(20))
        .max_concurrent_uni_streams(VarInt::from_u32(STREAMS))
        .max_concurrent_bidi_streams(VarInt::from_u32(1))
        .stream_receive_window(VarInt::from_u32(WINDOW))
        .receive_window(VarInt::from_u32(WINDOW))
        // What was handed to QUIC cannot be taken back: keep it short.
        .send_window(2 * 1024 * 1024)
        .congestion_controller_factory(Arc::new(pace::Floor::default()))
        .datagram_receive_buffer_size(None);
    Arc::new(config)
}

/// The IPv4 address of a peer, when it is one of the local network.
fn local_peer(address: SocketAddr) -> bool {
    lan::is_local(address.ip())
}
