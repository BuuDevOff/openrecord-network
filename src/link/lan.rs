//! Which addresses are of the local network, and the interfaces.

use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};

use super::DEFAULT_PORT;

/// Whether `address` is of the local network or of this computer. Everything
/// else is refused, in both directions.
pub fn is_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(|v4| is_local(v4.into())),
    }
}

/// Read what the user typed: `192.168.1.20` or `192.168.1.20:47810`.
pub fn read_address(text: &str) -> Option<SocketAddrV4> {
    let text = text.trim();
    let with_port = text.parse::<SocketAddrV4>().ok();
    let found = with_port.or_else(|| {
        let ip = text.parse::<Ipv4Addr>().ok()?;
        Some(SocketAddrV4::new(ip, DEFAULT_PORT))
    })?;
    (found.port() != 0 && !found.ip().is_unspecified()).then_some(found)
}

/// One network interface of this computer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Interface {
    pub name: String,
    pub address: Ipv4Addr,
}

/// The interfaces that have an address of the local network.
pub fn interfaces() -> Vec<Interface> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    let mut found: Vec<Interface> = all
        .into_iter()
        .filter_map(|one| match one.ip() {
            IpAddr::V4(address) if !address.is_loopback() && is_local(address.into()) => {
                Some(Interface {
                    name: one.name,
                    address,
                })
            }
            _ => None,
        })
        .collect();
    found.sort();
    found.dedup_by(|a, b| a.name == b.name);
    found
}

/// The address to bind for the interface `name`: any when none is chosen,
/// `None` when it is not there any more. An address of the local network
/// stands for itself.
pub fn address_of(name: &str) -> Option<Ipv4Addr> {
    if name.is_empty() {
        return Some(Ipv4Addr::UNSPECIFIED);
    }
    if let Ok(address) = name.parse::<Ipv4Addr>() {
        return is_local(address.into()).then_some(address);
    }
    let mut all = interfaces().into_iter();
    all.find(|one| one.name == name).map(|one| one.address)
}

/// The name of this computer, short enough for a label.
pub fn computer_name() -> String {
    let named = ["COMPUTERNAME", "HOSTNAME"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .unwrap_or_default();
    let name = clean_name(&named);
    if name.is_empty() {
        "OpenRecord".to_owned()
    } else {
        name
    }
}

/// `name` without what a label or a notification may not hold.
pub fn clean_name(name: &str) -> String {
    let kept = name.chars().filter(|c| !c.is_control());
    let short: String = kept.take(32).collect();
    short.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addresses_are_refused() {
        for local in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "192.168.1.4",
            "169.254.7.7",
        ] {
            assert!(is_local(local.parse().unwrap()), "{local}");
        }
        for public in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "2606:4700::1",
            "::1",
        ] {
            assert!(!is_local(public.parse().unwrap()), "{public}");
        }
        assert!(is_local("::ffff:192.168.0.2".parse().unwrap()));
    }

    #[test]
    fn an_address_is_read_with_or_without_its_port() {
        let read = |text| read_address(text).map(|a| a.to_string());
        assert_eq!(
            read(" 192.168.1.20 ").as_deref(),
            Some("192.168.1.20:47810")
        );
        assert_eq!(read("10.0.0.2:5000").as_deref(), Some("10.0.0.2:5000"));
        for bad in [
            "",
            "192.168.1",
            "pc",
            "10.0.0.2:0",
            "0.0.0.0",
            "10.0.0.2:99999",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_name_fits_a_label() {
        assert_eq!(clean_name(" a\nb\u{7} "), "ab");
        assert_eq!(clean_name(&"x".repeat(99)).len(), 32);
        assert!(!computer_name().is_empty());
    }
}
