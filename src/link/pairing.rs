//! The short code: how two computers that never met trust each other.
//!
//! SPAKE2 (the `spake2` crate) turns the code into a strong key that someone
//! listening, or standing between the two, learns nothing about: each try is
//! one guess. Its two names are the fingerprints of the two certificates, and
//! what each side sends to prove the key covers a secret of this very TLS
//! session, so a key agreed through a third computer proves nothing.

use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use spake2::{Ed25519Group, Identity, Password, Spake2};

/// Figures in a code.
pub const CODE_DIGITS: usize = 8;
/// Wrong codes before it changes.
pub const MAX_WRONG: u32 = 5;

const LABEL: &[u8] = b"openrecord-link/1 pairing";
const FROM_RECEIVER: &[u8] = b"openrecord-link/1 receiver";
const FROM_SENDER: &[u8] = b"openrecord-link/1 sender";

/// The figures of what the user typed, if there are as many as in a code.
pub fn read_code(typed: &str) -> Option<String> {
    let figures: String = typed.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    let whole = figures.len() == CODE_DIGITS && figures.bytes().all(|b| b.is_ascii_digit());
    whole.then_some(figures)
}

/// `12345678` as `1234 5678`.
pub fn spaced(code: &str) -> String {
    let (start, end) = code.split_at(code.len().min(4));
    format!("{start} {end}")
}

/// A code, or nothing when the system gives no random bytes.
pub fn new_code() -> Option<String> {
    let random = SystemRandom::new();
    let limit = 10_u32.pow(CODE_DIGITS as u32);
    // The part of the 32 bits that holds every code as often.
    let fair = u32::MAX - u32::MAX % limit;
    loop {
        let mut bytes = [0; 4];
        random.fill(&mut bytes).ok()?;
        let number = u32::from_le_bytes(bytes);
        if number < fair {
            return Some(format!("{:0width$}", number % limit, width = CODE_DIGITS));
        }
    }
}

/// The two ends of a pairing, by fingerprint.
#[derive(Clone, Copy)]
pub struct Ends<'a> {
    pub receiver: &'a str,
    pub sender: &'a str,
}

/// One side of an exchange, once its first message is made.
pub struct Exchange {
    state: Spake2<Ed25519Group>,
    session: [u8; 32],
}

/// The key both sides have when the code was the same.
pub struct Agreed {
    key: hmac::Key,
    session: [u8; 32],
}

/// The secret of this TLS session that both ends can work out.
pub fn session_secret(connection: &quinn::Connection) -> Option<[u8; 32]> {
    let mut secret = [0; 32];
    connection
        .export_keying_material(&mut secret, LABEL, &[])
        .ok()?;
    Some(secret)
}

impl Exchange {
    pub fn receiver(code: &str, ends: Ends<'_>, session: [u8; 32]) -> (Self, Vec<u8>) {
        let (state, message) = Spake2::<Ed25519Group>::start_a(
            &Password::new(code),
            &Identity::new(ends.receiver.as_bytes()),
            &Identity::new(ends.sender.as_bytes()),
        );
        (Self { state, session }, message)
    }

    pub fn sender(code: &str, ends: Ends<'_>, session: [u8; 32]) -> (Self, Vec<u8>) {
        let (state, message) = Spake2::<Ed25519Group>::start_b(
            &Password::new(code),
            &Identity::new(ends.receiver.as_bytes()),
            &Identity::new(ends.sender.as_bytes()),
        );
        (Self { state, session }, message)
    }

    pub fn finish(self, message: &[u8]) -> Option<Agreed> {
        let shared = self.state.finish(message).ok()?;
        Some(Agreed {
            key: hmac::Key::new(hmac::HMAC_SHA256, &shared),
            session: self.session,
        })
    }
}

impl Agreed {
    fn proof(&self, side: &[u8]) -> Vec<u8> {
        let covered = [side, &self.session].concat();
        hmac::sign(&self.key, &covered).as_ref().to_vec()
    }

    fn proves(&self, side: &[u8], proof: &[u8]) -> bool {
        let covered = [side, &self.session].concat();
        hmac::verify(&self.key, &covered, proof).is_ok()
    }

    pub fn receiver_proof(&self) -> Vec<u8> {
        self.proof(FROM_RECEIVER)
    }

    pub fn sender_proof(&self) -> Vec<u8> {
        self.proof(FROM_SENDER)
    }

    pub fn receiver_proved(&self, proof: &[u8]) -> bool {
        self.proves(FROM_RECEIVER, proof)
    }

    pub fn sender_proved(&self, proof: &[u8]) -> bool {
        self.proves(FROM_SENDER, proof)
    }
}

/// The code a sender takes, and how often a wrong one was tried.
#[derive(Debug, Default)]
pub struct Door {
    code: Option<String>,
    wrong: u32,
}

impl Door {
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// Take a new computer, with a new code.
    pub fn open(&mut self) {
        *self = Self {
            code: new_code(),
            wrong: 0,
        };
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// The code for one try. It counts as wrong until [`Self::close`]: who
    /// leaves in the middle learned as much as who fails.
    pub fn one_try(&mut self) -> Option<String> {
        let code = self.code.clone()?;
        self.wrong += 1;
        if self.wrong >= MAX_WRONG {
            self.open();
        }
        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDS: Ends<'_> = Ends {
        receiver: "aa",
        sender: "bb",
    };

    fn run(codes: [&str; 2], ends: [Ends<'_>; 2], sessions: [[u8; 32]; 2]) -> [bool; 2] {
        let (a, from_a) = Exchange::receiver(codes[0], ends[0], sessions[0]);
        let (b, from_b) = Exchange::sender(codes[1], ends[1], sessions[1]);
        let (a, b) = (a.finish(&from_b).unwrap(), b.finish(&from_a).unwrap());
        // A side's own proof sent back to it proves nothing.
        assert!(!a.sender_proved(&a.receiver_proof()));
        [
            b.receiver_proved(&a.receiver_proof()),
            a.sender_proved(&b.sender_proof()),
        ]
    }

    #[test]
    fn only_the_same_code_between_the_same_two_in_the_same_session_pairs() {
        let code = ["12345678"; 2];
        assert_eq!(run(code, [ENDS; 2], [[1; 32]; 2]), [true; 2]);
        assert_eq!(
            run(["12345678", "12345679"], [ENDS; 2], [[1; 32]; 2]),
            [false; 2]
        );
        let other = Ends {
            sender: "cc",
            ..ENDS
        };
        assert_eq!(run(code, [ENDS, other], [[1; 32]; 2]), [false; 2]);
        assert_eq!(run(code, [ENDS; 2], [[1; 32], [2; 32]]), [false; 2]);
    }

    #[test]
    fn a_message_that_is_not_one_is_refused() {
        for bad in [&[][..], &[0x42; 3], &[0xff; 33]] {
            let (a, _) = Exchange::receiver("12345678", ENDS, [0; 32]);
            assert!(a.finish(bad).is_none());
        }
    }

    #[test]
    fn a_code_is_eight_figures_however_it_is_typed() {
        assert_eq!(read_code("1234 5678").as_deref(), Some("12345678"));
        assert_eq!(read_code("1234-5678").as_deref(), Some("12345678"));
        for bad in ["", "1234567", "123456789", "1234567a", "١٢٣٤٥٦٧٨"] {
            assert_eq!(read_code(bad), None, "{bad}");
        }
        let made = new_code().unwrap();
        assert_eq!(read_code(&spaced(&made)), Some(made));
    }

    #[test]
    fn the_code_changes_after_five_tries() {
        let mut door = Door::default();
        assert_eq!(door.one_try(), None);
        door.open();
        let first = door.code().unwrap().to_owned();
        for _ in 0..MAX_WRONG {
            assert_eq!(door.one_try().as_deref(), Some(first.as_str()));
        }
        assert_ne!(door.code(), Some(first.as_str()));
        door.close();
        assert_eq!(door.one_try(), None);
    }
}
