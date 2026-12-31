//! When a moment of the program is due on this computer.
//!
//! The clocks of two computers drift, and the network adds a delay that
//! changes. The smallest delay seen lately stands for the way itself; what is
//! over it is what the buffer absorbs.

use std::collections::{BTreeMap, VecDeque};

use crate::transport::{Arrived, Track};

const SECOND: i64 = 1_000_000;
/// Seconds the smallest delay is looked for in: two clocks 100 ppm apart
/// drift by a millisecond meanwhile.
const WINDOW: usize = 10;
/// How fast the program moves towards where it should be: 1 ms a second is
/// neither seen nor heard.
const SLEW_US_PER_S: i64 = 1_000;
/// Past this the program jumps instead.
const JUMP_US: i64 = 40_000;
/// While it settles, it goes there at once.
const SETTLING_US: i64 = SECOND;

/// The extremes of one second.
#[derive(Debug, Clone, Copy)]
struct Second {
    number: i64,
    /// The smallest arrival minus decoding time.
    delay: i64,
    /// The largest decoding time minus showing time.
    ahead: i64,
}

/// Maps the program's time to this computer's.
#[derive(Debug, Default)]
pub struct Playout {
    seconds: BTreeMap<Track, VecDeque<Second>>,
    base: Option<i64>,
    first_us: i64,
    moved_us: i64,
}

impl Playout {
    /// Learn from a packet. One that was kept for who joins says nothing.
    pub fn learn(&mut self, arrived: &Arrived) {
        if arrived.replayed {
            return;
        }
        let packet = &arrived.packet;
        let delay = arrived.at_us - packet.dts_us;
        let ahead = packet.dts_us - packet.pts_us;
        let number = arrived.at_us.div_euclid(SECOND);
        let seconds = self.seconds.entry(packet.track).or_default();
        match seconds.back_mut() {
            Some(last) if last.number >= number => {
                last.delay = last.delay.min(delay);
                last.ahead = last.ahead.max(ahead);
            }
            _ => seconds.push_back(Second {
                number,
                delay,
                ahead,
            }),
        }
        while seconds.len() > WINDOW {
            seconds.pop_front();
        }
        self.settle(arrived.at_us);
    }

    /// Where the slowest track is: the others wait for it, so that the sound
    /// and the picture stay together.
    fn wanted(&self) -> Option<i64> {
        let of_track = |seconds: &VecDeque<Second>| {
            let delay = seconds.iter().map(|one| one.delay).min()?;
            Some(delay + seconds.iter().map(|one| one.ahead).max()?)
        };
        self.seconds.values().filter_map(of_track).max()
    }

    fn settle(&mut self, now: i64) {
        let Some(wanted) = self.wanted() else {
            return;
        };
        let Some(base) = self.base else {
            (self.base, self.first_us, self.moved_us) = (Some(wanted), now, now);
            return;
        };
        let away = wanted - base;
        if now - self.first_us < SETTLING_US || away.abs() > JUMP_US {
            (self.base, self.moved_us) = (Some(wanted), now);
            return;
        }
        let most = (now - self.moved_us).clamp(0, SECOND) * SLEW_US_PER_S / SECOND;
        if most > 0 {
            (self.base, self.moved_us) = (Some(base + away.clamp(-most, most)), now);
        }
    }

    /// When `pts_us` of the program would be shown without a buffer.
    pub fn due(&self, pts_us: i64) -> Option<i64> {
        self.base.map(|base| pts_us + base)
    }

    /// The moment of the program that is due at `now_us`, without a buffer.
    pub fn moment(&self, now_us: i64) -> Option<i64> {
        self.base.map(|base| now_us - base)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::transport::MediaPacket;

    pub fn arrived(track: Track, seq: u64, pts_us: i64, at_us: i64) -> Arrived {
        Arrived {
            packet: MediaPacket {
                track,
                pts_us,
                dts_us: pts_us,
                keyframe: true,
                data: Bytes::from_static(b"x"),
            },
            seq,
            at_us,
            sent_us: at_us,
            replayed: false,
        }
    }

    #[test]
    fn jitter_does_not_move_the_program_and_the_slowest_track_leads() {
        let mut clock = Playout::default();
        for n in 0..600_i64 {
            let pts = n * 16_667;
            // Pictures take 5 ms and up to 9 more, the sound 2.
            let jitter = (n * 7 % 10) * 1_000;
            clock.learn(&arrived(
                Track::Video,
                n as u64,
                pts,
                pts + 1_005_000 + jitter,
            ));
            clock.learn(&arrived(Track::Audio(0), n as u64, pts, pts + 1_002_000));
        }
        assert_eq!(clock.due(0), Some(1_005_000));
        assert_eq!(clock.moment(1_005_000), Some(0));
    }

    #[test]
    fn a_clock_that_drifts_is_followed_little_by_little() {
        let mut clock = Playout::default();
        let mut last = None;
        // The other clock is 100 ppm slow: 60 ms in ten minutes.
        for n in 0..36_000_i64 {
            let pts = n * 16_667;
            let at = pts + pts / 10_000;
            clock.learn(&arrived(Track::Video, n as u64, pts, at));
            let due = clock.due(0).unwrap();
            if let Some(last) = last.replace(due) {
                assert!(due - last < 100, "{} us at once", due - last);
            }
        }
        let behind = 600_012_000 / 10_000 - clock.due(0).unwrap();
        assert!((0..2_500).contains(&behind), "{behind} us behind");
    }

    #[test]
    fn pictures_in_another_order_wait_for_the_ones_they_need() {
        let mut clock = Playout::default();
        // Decoded at 0, 10, 20, 30 and shown at 20, 50, 30, 40 ms.
        for (seq, (dts, pts)) in [(0, 20), (10, 50), (20, 30), (30, 40)]
            .into_iter()
            .enumerate()
        {
            let mut one = arrived(Track::Video, seq as u64, pts * 1_000, dts * 1_000);
            one.packet.dts_us = dts * 1_000;
            clock.learn(&one);
        }
        // The third comes at 20 and is shown at 30: 10 ms earlier than its
        // own time is as early as it goes.
        assert_eq!(clock.due(30_000), Some(20_000));
    }

    #[test]
    fn a_long_change_of_the_way_is_a_jump() {
        let mut clock = Playout::default();
        clock.learn(&arrived(Track::Video, 0, 0, 0));
        for n in 200..400_i64 {
            let pts = n * 100_000;
            clock.learn(&arrived(Track::Video, n as u64, pts, pts + 300_000));
        }
        assert_eq!(clock.due(0), Some(300_000));
    }
}
