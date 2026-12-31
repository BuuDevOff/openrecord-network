//! Finds the computers that send, by DNS-SD over multicast DNS. What it says
//! is a hint: who a computer is, its certificate proves.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::runtime::Handle;
use tokio::sync::watch;

use super::lan;

const SERVICE: &str = "_openrecordlink._udp.local.";
const MAX_FOUND: usize = 24;

/// A computer that sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// The start of its fingerprint, as it says.
    pub id: String,
    pub address: SocketAddrV4,
}

pub struct Discovery {
    handle: Handle,
    own: String,
    found: watch::Sender<Vec<Found>>,
}

impl Discovery {
    pub fn new(handle: Handle, own: String) -> Self {
        Self {
            handle,
            own,
            found: watch::Sender::new(Vec::new()),
        }
    }

    pub fn found(&self) -> watch::Receiver<Vec<Found>> {
        self.found.subscribe()
    }

    /// Look for the others, on the interface at `address` or on all, until
    /// what this returns is dropped.
    pub fn browse(&self, address: Ipv4Addr) -> Option<Running> {
        let daemon = daemon_on(address)?;
        let events = daemon.browse(SERVICE).ok()?;
        let (found, own) = (self.found.clone(), self.own.clone());
        self.handle.spawn(async move {
            let mut all = BTreeMap::new();
            while let Ok(event) = events.recv_async().await {
                match event {
                    ServiceEvent::ServiceResolved(service) => {
                        let Some(one) = read(&service).filter(|one| one.id != own) else {
                            continue;
                        };
                        if all.len() < MAX_FOUND || all.contains_key(&service.fullname) {
                            all.insert(service.fullname.clone(), one);
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, name) => {
                        all.remove(&name);
                    }
                    _ => continue,
                }
                let now: Vec<Found> = all.values().cloned().collect();
                found.send_if_modified(|before| {
                    let changed = *before != now;
                    *before = now;
                    changed
                });
            }
            found.send_replace(Vec::new());
        });
        Some(Running {
            daemon,
            service: None,
        })
    }

    /// Say that this computer sends, until what this returns is dropped.
    pub fn advertise(&self, address: Ipv4Addr, port: u16, name: &str) -> Option<Running> {
        let daemon = daemon_on(address)?;
        let host = format!("or-{}.local.", self.own);
        let facts = [("v", "1"), ("id", self.own.as_str()), ("name", name)];
        let service = if address.is_unspecified() {
            ServiceInfo::new(SERVICE, &self.own, &host, "", port, &facts[..])
                .ok()?
                .enable_addr_auto()
        } else {
            let ip = IpAddr::V4(address);
            ServiceInfo::new(SERVICE, &self.own, &host, ip, port, &facts[..]).ok()?
        };
        let full = service.get_fullname().to_owned();
        daemon.register(service).ok()?;
        Some(Running {
            daemon,
            service: Some(full),
        })
    }
}

/// Discovery in one direction. Stops when dropped.
pub struct Running {
    daemon: ServiceDaemon,
    service: Option<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(said) = self
            .service
            .take()
            .and_then(|s| self.daemon.unregister(&s).ok())
        {
            // Long enough to tell the others that it is gone.
            let _ = said.recv_timeout(Duration::from_millis(100));
        }
        let _ = self.daemon.shutdown();
    }
}

/// On this computer alone there is nobody to find.
fn daemon_on(address: Ipv4Addr) -> Option<ServiceDaemon> {
    if address.is_loopback() {
        return None;
    }
    let daemon = ServiceDaemon::new().ok()?;
    if address.is_unspecified() {
        let _ = daemon.disable_interface(IfKind::IPv6);
    } else {
        daemon.disable_interface(IfKind::All).ok()?;
        daemon.enable_interface(IfKind::Addr(address.into())).ok()?;
    }
    Some(daemon)
}

fn read(service: &mdns_sd::ResolvedService) -> Option<Found> {
    let fact = |key| service.txt_properties.get_property_val_str(key);
    let id = fact("id")?;
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut addresses: Vec<Ipv4Addr> = service
        .addresses
        .iter()
        .filter_map(|one| match one.to_ip_addr() {
            IpAddr::V4(v4) if lan::is_local(v4.into()) => Some(v4),
            _ => None,
        })
        .collect();
    // This computer's own address last: another one may say it by mistake.
    addresses.sort_by_key(|one| (one.is_loopback(), one.is_link_local(), *one));
    let name = lan::clean_name(fact("name").unwrap_or_default());
    Some(Found {
        name: if name.is_empty() { id.to_owned() } else { name },
        id: id.to_owned(),
        address: SocketAddrV4::new(*addresses.first()?, service.port),
    })
}
