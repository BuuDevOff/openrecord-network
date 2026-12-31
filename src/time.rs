//! One clock for the whole program, in microseconds.

use std::sync::OnceLock;
use std::time::Instant;

/// Microseconds since the program started. Never goes back.
pub fn now_us() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    i64::try_from(start.elapsed().as_micros()).unwrap_or(i64::MAX)
}
