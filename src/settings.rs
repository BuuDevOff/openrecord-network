//! What the user can set on each source that shows the plugin.

use std::collections::BTreeMap;

use openrecord_plugin_kit::protocol::settings::{Choice, Label, Setting, MAX_OPTIONS};
use openrecord_plugin_kit::protocol::OfferedAction;

use crate::book::Sending;
use crate::link::lan::Interface;
use crate::link::receiver::Which;
use crate::link::DEFAULT_PORT;
use crate::texts::label;

/// The delay of the buffer, in milliseconds.
pub const LATENCY: (u32, u32, u32) = (40, 2_000, 100);

const ID: &str = "id:";

/// The settings of one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// It shows how the sending goes, rather than what is received.
    pub sends: bool,
    pub which: Which,
    pub code: String,
    pub latency_ms: u32,
    pub interface: String,
    /// Its sound is the plugin's.
    pub sound: bool,
    /// The figures of the reception are drawn on the picture.
    pub figures: bool,
    pub name: String,
    pub port: u16,
}

impl Wanted {
    /// Read what OpenRecord hands over: a value for each setting offered.
    pub fn read(values: &BTreeMap<String, String>) -> Self {
        let value = |key: &str| values.get(key).map_or("", String::as_str);
        let number = |key: &str| value(key).parse::<f64>().ok().filter(|n| n.is_finite());
        let (least, most, usual) = LATENCY;
        let latency = number("latency").map_or(usual, |ms| ms.round() as u32);
        let port = number("port").filter(|port| (1024.0..=65_535.0).contains(port));
        let which = match value("from") {
            "address" => Which::Address(value("address").trim().to_owned()),
            other => match other.strip_prefix(ID) {
                Some(id) => Which::Id(id.to_owned()),
                None => Which::Any,
            },
        };
        Self {
            sends: value("role") == "send",
            which,
            code: value("code").to_owned(),
            latency_ms: latency.clamp(least, most),
            interface: value("interface").to_owned(),
            sound: value("sound") != "false",
            figures: value("figures") == "true",
            name: value("name").trim().to_owned(),
            port: port.map_or(DEFAULT_PORT, |port| port as u16),
        }
    }

    pub fn sending(&self) -> Sending {
        Sending {
            name: self.name.clone(),
            port: self.port,
            interface: self.interface.clone(),
        }
    }
}

fn option(value: &str, label: Label) -> Choice {
    Choice {
        value: value.to_owned(),
        label,
    }
}

fn only(key: &str, value: &str) -> Option<(String, String)> {
    Some((key.to_owned(), value.to_owned()))
}

/// What the plugin offers, with the computers and the interfaces there are.
/// `computers` are an identifier and a name each.
pub fn offered(computers: &[(String, String)], interfaces: &[Interface]) -> Vec<Setting> {
    let mut from = vec![
        option("any", label("The one found", "Celui trouvé")),
        option("address", label("By its address", "Par son adresse")),
    ];
    let computers = computers.iter().take(MAX_OPTIONS - from.len());
    from.extend(computers.map(|(id, name)| option(&format!("{ID}{id}"), label(name, name))));
    let mut networks = vec![option("", label("All", "Tous"))];
    networks.extend(interfaces.iter().take(MAX_OPTIONS - 1).map(|one| {
        let name: String = one.name.chars().take(40).collect();
        let name = format!("{name} ({})", one.address);
        option(&one.name, label(&name, &name))
    }));
    let choice = |key: &str, label, options: Vec<Choice>, default: &str| Setting::Choice {
        key: key.to_owned(),
        label,
        options,
        default: default.to_owned(),
    };
    let text = |key: &str, label, max_chars, only_when| Setting::Text {
        key: key.to_owned(),
        label,
        default: String::new(),
        max_chars,
        only_when,
    };
    let toggle = |key: &str, label, default| Setting::Toggle {
        key: key.to_owned(),
        label,
        default,
    };
    let number = |key: &str, label, (min, max, default), step, only_when| Setting::Number {
        key: key.to_owned(),
        label,
        min: f64::from(min),
        max: f64::from(max),
        step,
        default: f64::from(default),
        only_when,
    };
    let roles = vec![
        option(
            "receive",
            label(
                "The other computer's program",
                "Le programme de l'autre ordinateur",
            ),
        ),
        option(
            "send",
            label("How this computer sends", "L'envoi de cet ordinateur"),
        ),
    ];
    vec![
        choice("role", label("Shows", "Affiche"), roles, "receive"),
        choice("from", label("Computer", "Ordinateur"), from, "any"),
        text(
            "address",
            label("Address", "Adresse"),
            32,
            only("from", "address"),
        ),
        text(
            "code",
            label("Code of the other computer", "Code de l'autre ordinateur"),
            16,
            only("role", "receive"),
        ),
        number(
            "latency",
            label("Delay (ms)", "Délai (ms)"),
            LATENCY,
            10.0,
            only("role", "receive"),
        ),
        choice("interface", label("Network", "Réseau"), networks, ""),
        toggle(
            "sound",
            label(
                "Its sound is the plugin's",
                "Son audio est celui de l'extension",
            ),
            true,
        ),
        toggle(
            "figures",
            label("Figures on the picture", "Chiffres sur l'image"),
            false,
        ),
        text(
            "name",
            label("Name of this computer", "Nom de cet ordinateur"),
            32,
            only("role", "send"),
        ),
        number(
            "port",
            label("Port (UDP)", "Port (UDP)"),
            (1_024, 65_535, DEFAULT_PORT.into()),
            1.0,
            only("role", "send"),
        ),
    ]
}

/// A new code, to let in another computer.
pub const NEW_CODE: &str = "new-code";
/// Forget every computer paired.
pub const FORGET: &str = "forget";

pub fn actions() -> Vec<OfferedAction> {
    let action = |id: &str, label| OfferedAction {
        id: id.to_owned(),
        label,
    };
    vec![
        action(NEW_CODE, label("New code", "Nouveau code")),
        action(
            FORGET,
            label(
                "Forget the paired computers",
                "Oublier les ordinateurs associés",
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use openrecord_plugin_kit::protocol::settings::may_be_offered;
    use openrecord_plugin_kit::protocol::Call;

    use super::*;

    fn values(all: &[(&str, &str)]) -> BTreeMap<String, String> {
        let own = |(key, value): &(&str, &str)| (key.to_string(), value.to_string());
        all.iter().map(own).collect()
    }

    #[test]
    fn openrecord_takes_what_is_offered_however_many_computers_there_are() {
        assert!(may_be_offered(&offered(&[], &[])));
        let long = |n: usize| (format!("{n:016x}"), "x".repeat(32));
        let computers: Vec<_> = (0..60).map(long).collect();
        let interfaces: Vec<_> = (0..60)
            .map(|n| Interface {
                name: format!("{n} {}", "é".repeat(90)),
                address: [192, 168, 100, 200].into(),
            })
            .collect();
        assert!(may_be_offered(&offered(&computers, &interfaces)));
        let actions = actions();
        assert!(Call::OfferActions { actions }.is_well_formed());
    }

    #[test]
    fn values_are_read_within_their_limits() {
        let none = Wanted::read(&BTreeMap::new());
        assert_eq!((none.latency_ms, none.port), (100, DEFAULT_PORT));
        assert!(!none.sends && none.sound && none.which == Which::Any);
        let some = Wanted::read(&values(&[
            ("role", "send"),
            ("from", "id:0011223344556677"),
            ("latency", "9000"),
            ("port", "80"),
            ("sound", "false"),
        ]));
        assert_eq!((some.latency_ms, some.port), (2_000, DEFAULT_PORT));
        assert_eq!(some.which, Which::Id("0011223344556677".into()));
        assert!(some.sends && !some.sound);
        let bad = Wanted::read(&values(&[("latency", "NaN"), ("port", "5000.0")]));
        assert_eq!((bad.latency_ms, bad.port), (100, 5_000));
        let typed = values(&[("from", "address"), ("address", " 10.0.0.2 ")]);
        assert_eq!(
            Wanted::read(&typed).which,
            Which::Address("10.0.0.2".into())
        );
    }
}
