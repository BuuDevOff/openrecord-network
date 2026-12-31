//! What the plugin remembers: the computers it knows and how it sends.

use std::net::SocketAddrV4;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::link::DEFAULT_PORT;

const MAX_KNOWN: usize = 32;

/// What another computer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Sends,
    Receives,
}

/// A computer paired with this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub fingerprint: String,
    pub name: String,
    pub role: Role,
    /// Where it was last, for a network that carries no discovery.
    #[serde(default)]
    pub address: Option<SocketAddrV4>,
}

/// How this computer sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sending {
    /// Empty for the name of the computer.
    pub name: String,
    pub port: u16,
    /// Empty for all of them.
    pub interface: String,
}

impl Default for Sending {
    fn default() -> Self {
        Self {
            name: String::new(),
            port: DEFAULT_PORT,
            interface: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    pub known: Vec<Known>,
    pub sending: Sending,
}

#[derive(Debug, Default)]
struct State {
    kept: Kept,
    changed: bool,
}

/// [`Kept`], shared by the threads, and whether it is still to be stored.
#[derive(Debug, Default)]
pub struct Book(Mutex<State>);

pub type SharedBook = Arc<Book>;

/// The lock, also after a thread that held it failed: what these locks hold
/// is whole at every moment.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Book {
    pub fn new(kept: Kept) -> SharedBook {
        let changed = false;
        Arc::new(Self(Mutex::new(State { kept, changed })))
    }

    pub fn read(text: &str) -> SharedBook {
        Self::new(serde_json::from_str(text).unwrap_or_default())
    }

    fn change(&self, change: impl FnOnce(&mut Kept)) {
        let mut state = lock(&self.0);
        let before = state.kept.clone();
        change(&mut state.kept);
        state.changed |= state.kept != before;
    }

    /// What to store, once after each change.
    pub fn to_store(&self) -> Option<String> {
        let mut state = lock(&self.0);
        if !std::mem::take(&mut state.changed) {
            return None;
        }
        serde_json::to_string(&state.kept).ok()
    }

    pub fn sending(&self) -> Sending {
        lock(&self.0).kept.sending.clone()
    }

    pub fn set_sending(&self, sending: Sending) {
        self.change(|kept| kept.sending = sending);
    }

    pub fn known(&self, role: Role) -> Vec<Known> {
        let state = lock(&self.0);
        let of_role = state.kept.known.iter().filter(|one| one.role == role);
        of_role.cloned().collect()
    }

    pub fn knows(&self, fingerprint: &str, role: Role) -> bool {
        let state = lock(&self.0);
        let mut known = state.kept.known.iter();
        known.any(|one| one.role == role && one.fingerprint == fingerprint)
    }

    /// Remember `one`, in place of what was known of it.
    pub fn remember(&self, one: Known) {
        self.change(|kept| {
            let same =
                |other: &Known| other.role == one.role && other.fingerprint == one.fingerprint;
            match kept.known.iter_mut().find(|other| same(other)) {
                Some(known) => *known = one,
                None => {
                    if kept.known.len() >= MAX_KNOWN {
                        kept.known.remove(0);
                    }
                    kept.known.push(one);
                }
            }
        });
    }

    pub fn forget_all(&self) {
        self.change(|kept| kept.known.clear());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_known_is_stored_once_and_comes_back() {
        let book = Book::read("not json");
        assert_eq!(book.to_store(), None);
        let one = Known {
            fingerprint: "ab".into(),
            name: "Gaming".into(),
            role: Role::Sends,
            address: Some("10.0.0.2:47810".parse().unwrap()),
        };
        book.remember(one.clone());
        book.remember(one.clone());
        let stored = book.to_store().unwrap();
        assert_eq!(book.to_store(), None);
        let again = Book::read(&stored);
        assert_eq!(again.known(Role::Sends), [one]);
        assert!(
            !again.knows("ab", Role::Receives),
            "a role is not the other"
        );
        again.forget_all();
        assert!(!again.knows("ab", Role::Sends));
        assert!(again.to_store().is_some());
    }
}
