//! English and French, for the cards and the notifications. OpenRecord does
//! not say which language it shows, so the one of the system is taken.

use openrecord_plugin_kit::protocol::settings::Label;

use crate::decode::Problem;
use crate::transport::Stage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    French,
}

impl Language {
    pub fn of_the_system() -> Self {
        match sys_locale::get_locale() {
            Some(locale) if locale.starts_with("fr") => Self::French,
            _ => Self::English,
        }
    }

    pub fn of<T>(self, english: T, french: T) -> T {
        match self {
            Self::English => english,
            Self::French => french,
        }
    }
}

/// A label in both languages.
pub fn label(english: &str, french: &str) -> Label {
    Label::from([
        ("en".to_owned(), english.to_owned()),
        ("fr".to_owned(), french.to_owned()),
    ])
}

/// What a source says while there is no picture: a title and what to do.
pub fn stage(stage: &Stage, from: &str, l: Language) -> (String, String) {
    let (title, detail) = match stage {
        Stage::Looking => l.of(
            (
                "Looking for the other computer",
                "Start the stream there with the OR Network channel on, or type its address in the settings of this source.",
            ),
            (
                "Recherche de l'autre ordinateur",
                "Lancez-y le stream avec le canal OR Network, ou tapez son adresse dans les réglages de cette source.",
            ),
        ),
        Stage::Several => l.of(
            (
                "Several computers send",
                "Choose one in the settings of this source.",
            ),
            (
                "Plusieurs ordinateurs envoient",
                "Choisissez-en un dans les réglages de cette source.",
            ),
        ),
        Stage::BadAddress => l.of(
            (
                "This is not an address",
                "Type it as 192.168.1.20, or 192.168.1.20:47810 with its port.",
            ),
            (
                "Ce n'est pas une adresse",
                "Tapez-la sous la forme 192.168.1.20, ou 192.168.1.20:47810 avec son port.",
            ),
        ),
        Stage::NotLocal => l.of(
            (
                "This address is not on the local network",
                "OR Network only connects to private addresses.",
            ),
            (
                "Cette adresse n'est pas sur le réseau local",
                "OR Network ne se connecte qu'à des adresses privées.",
            ),
        ),
        Stage::NoInterface => l.of(
            (
                "The network chosen is not there",
                "Choose another one in the settings of this source.",
            ),
            (
                "Le réseau choisi est absent",
                "Choisissez-en un autre dans les réglages de cette source.",
            ),
        ),
        Stage::Connecting => l.of(("Connecting", ""), ("Connexion", "")),
        Stage::Retrying => l.of(
            (
                "The other computer does not answer",
                "It is tried again by itself. Check that it sends, and that its firewall lets OR Network in.",
            ),
            (
                "L'autre ordinateur ne répond pas",
                "Nouvel essai automatique. Vérifiez qu'il envoie et que son pare-feu laisse passer OR Network.",
            ),
        ),
        Stage::NeedsCode => l.of(
            (
                "Type the code of the other computer",
                "It shows 8 figures when it starts to send. Type them in the settings of this source.",
            ),
            (
                "Tapez le code de l'autre ordinateur",
                "Il affiche 8 chiffres quand il commence à envoyer. Tapez-les dans les réglages de cette source.",
            ),
        ),
        Stage::WrongCode => l.of(
            (
                "The code is not the right one",
                "Type the one the other computer shows now.",
            ),
            (
                "Le code n'est pas le bon",
                "Tapez celui que l'autre ordinateur affiche maintenant.",
            ),
        ),
        Stage::PairingClosed => l.of(
            (
                "The other computer does not know this one",
                "Use its action \u{201c}New code\u{201d}, then type the code here.",
            ),
            (
                "L'autre ordinateur ne connaît pas celui-ci",
                "Utilisez son action « Nouveau code », puis tapez le code ici.",
            ),
        ),
        Stage::Connected => {
            let title = l.of("Connected to", "Connecté à");
            let detail = l.of("The program did not start yet.", "Le programme n'a pas encore commencé.");
            return (format!("{title} {from}"), detail.to_owned());
        }
    };
    (title.to_owned(), detail.to_owned())
}

/// Why a stream that arrives is not shown.
pub fn problem(problem: &Problem, l: Language) -> (String, String) {
    match problem {
        Problem::Missing(codec) => {
            let title = l.of(
                "Windows cannot decode this stream",
                "Windows ne sait pas décoder ce stream",
            );
            let detail = match codec.as_str() {
                "hevc" | "av1" => l.of(
                    "Install its video extension from the Microsoft Store, or send in H.264.",
                    "Installez son extension vidéo depuis le Microsoft Store, ou envoyez en H.264.",
                ),
                _ => l.of("Send in H.264, 8 bits.", "Envoyez en H.264, 8 bits."),
            };
            (
                format!("{title} ({})", codec.to_uppercase()),
                detail.to_owned(),
            )
        }
        Problem::Broken(_) => {
            let title = l.of("The stream is damaged", "Le stream est abîmé");
            let detail = l.of(
                "It starts again at the next keyframe.",
                "Il reprend à la prochaine image clé.",
            );
            (title.to_owned(), detail.to_owned())
        }
    }
}

pub fn no_decoder(l: Language) -> (String, String) {
    let (title, detail) = l.of(
        (
            "Receiving works on Windows only",
            "This system can send its program, and has no decoder OR Network may use.",
        ),
        (
            "La réception ne marche que sous Windows",
            "Ce système peut envoyer son programme, et n'a pas de décodeur utilisable par OR Network.",
        ),
    );
    (title.to_owned(), detail.to_owned())
}
