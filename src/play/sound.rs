//! The decoded sound, read at the pace OpenRecord asks for it.
//!
//! The two computers do not count seconds alike, so the sound is read a
//! little faster or slower, by 0.3 % at most, to stay with the pictures.

use std::collections::VecDeque;

/// What OpenRecord is given: 48 kHz, left and right.
pub const RATE: u32 = 48_000;
const SECOND: f64 = 1_000_000.0;
/// The most kept.
const MAX_SECONDS: usize = 3;
/// Times this close are the same moment: they are rounded to microseconds.
const SAME_US: f64 = 2_000.0;
const MAX_CORRECTION: f64 = 0.003;
/// Off by more than this for [`PATIENCE`] blocks, the sound jumps.
const JUMP_US: f64 = 60_000.0;
const PATIENCE: u32 = 10;
/// Off by less, it is left alone.
const CLOSE_US: f64 = 2_000.0;
/// How much of what is off one more block tells.
const SMOOTHING: f64 = 0.05;

#[derive(Debug, Default)]
pub struct Sound {
    /// Left and right, from [`Self::start_us`] on.
    samples: VecDeque<[f32; 2]>,
    start_us: f64,
    rate: f64,
    /// The moment of the program read next.
    position_us: Option<f64>,
    /// How far from where it should be, smoothed.
    away_us: f64,
    far: u32,
    /// How much of the first blocks may be asked for at once.
    early_us: f64,
    /// Blocks with nothing in them, or not whole.
    pub holes: u64,
}

impl Sound {
    /// Add decoded `samples`, `channels` interleaved, that start at `pts_us`.
    pub fn push(&mut self, pts_us: i64, rate: u32, channels: u8, samples: &[f32]) {
        let (rate, pts) = (f64::from(rate.max(1)), pts_us as f64);
        if (self.rate - rate).abs() > f64::EPSILON {
            self.samples.clear();
            self.rate = rate;
        }
        let expected = self.end_us();
        let gap = pts - expected;
        let far = gap.abs() > MAX_SECONDS as f64 * SECOND;
        if self.samples.is_empty() || far {
            self.samples.clear();
            self.start_us = pts;
        } else if gap > SAME_US {
            let missing = (gap * rate / SECOND) as usize;
            self.samples.extend(std::iter::repeat_n([0.0; 2], missing));
        } else if gap < -SAME_US {
            let again = (-gap * rate / SECOND) as usize;
            self.samples
                .truncate(self.samples.len().saturating_sub(again));
        }
        let frames = samples.chunks_exact(usize::from(channels.max(1)));
        self.samples.extend(frames.map(stereo));
        let most = MAX_SECONDS * rate as usize;
        self.let_go(self.samples.len().saturating_sub(most));
    }

    fn end_us(&self) -> f64 {
        self.start_us + self.samples.len() as f64 * SECOND / self.rate.max(1.0)
    }

    fn let_go(&mut self, count: usize) {
        self.samples.drain(..count);
        self.start_us += count as f64 * SECOND / self.rate.max(1.0);
    }

    /// Start anew: the next block is read where it should be.
    pub fn restart(&mut self) {
        self.position_us = None;
        self.samples.clear();
    }

    /// The next `frames` at 48 kHz, when `wanted_us` is the moment of the
    /// program that will be heard first. `early_us` counts for the first block
    /// only: OpenRecord asks for that much at once when it starts.
    pub fn read(&mut self, wanted_us: i64, early_us: i64, frames: usize) -> Vec<f32> {
        let wanted = wanted_us as f64;
        let position = match self.position_us {
            Some(position) => position,
            None => {
                (self.away_us, self.far, self.early_us) = (0.0, 0, early_us as f64);
                wanted - early_us as f64
            }
        };
        let step = SECOND / f64::from(RATE);
        let position = self.steer(position, wanted);
        let faster = if self.away_us.abs() < CLOSE_US {
            1.0
        } else {
            1.0 + (self.away_us / SECOND * 0.5).clamp(-MAX_CORRECTION, MAX_CORRECTION)
        };
        let mut out = Vec::with_capacity(frames * 2);
        let mut whole = true;
        for n in 0..frames {
            let at = (position + n as f64 * step * faster - self.start_us) * self.rate / SECOND;
            let sample = self.sample(at);
            whole &= sample.is_some();
            out.extend_from_slice(&sample.unwrap_or_default());
        }
        let next = position + frames as f64 * step * faster;
        self.position_us = Some(next);
        self.holes += u64::from(!whole);
        let read = ((next - self.start_us) * self.rate / SECOND) as i64 - 2;
        let read = usize::try_from(read).unwrap_or(0);
        self.let_go(read.min(self.samples.len()));
        out
    }

    /// Learn how far `position` is, and jump when it is too far for long.
    fn steer(&mut self, position: f64, wanted: f64) -> f64 {
        let away = wanted - position;
        // While the first blocks are asked for at once, each is closer to
        // where it should be by its own length.
        if away >= 0.0 && away <= self.early_us + SAME_US && self.far == 0 && self.away_us == 0.0 {
            if away < CLOSE_US {
                self.away_us = f64::MIN_POSITIVE;
            }
            return position;
        }
        self.away_us += (away - self.away_us) * SMOOTHING;
        if away.abs() <= JUMP_US {
            self.far = 0;
            return position;
        }
        self.far += 1;
        if self.far < PATIENCE {
            return position;
        }
        (self.far, self.away_us) = (0, f64::MIN_POSITIVE);
        wanted
    }

    /// The sample at `at`, between those there are (Catmull-Rom).
    fn sample(&self, at: f64) -> Option<[f32; 2]> {
        if at < 0.0 {
            return None;
        }
        let whole = at as usize;
        let part = (at - whole as f64) as f32;
        let one = *self.samples.get(whole)?;
        if part < 1e-4 {
            return Some(one);
        }
        let two = *self.samples.get(whole + 1)?;
        let before = whole.checked_sub(1).and_then(|n| self.samples.get(n));
        let zero = before.copied().unwrap_or(one);
        let three = self.samples.get(whole + 2).copied().unwrap_or(two);
        Some(std::array::from_fn(|side| {
            let (a, b, c, d) = (zero[side], one[side], two[side], three[side]);
            let slope = c - a;
            let square = 2.0 * a - 5.0 * b + 4.0 * c - d;
            let cube = 3.0 * (b - c) + d - a;
            b + 0.5 * part * (slope + part * (square + part * cube))
        }))
    }
}

/// The left and the right of one moment. The centre and the back of a 5.1
/// sound go to both sides, 3 dB down.
fn stereo(frame: &[f32]) -> [f32; 2] {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let mixed = match *frame {
        [one] => [one, one],
        [left, right] | [left, right, _] => [left, right],
        [left, right, centre, _, back_left, back_right] => [
            left + HALF * (centre + back_left),
            right + HALF * (centre + back_right),
        ],
        [left, right, ..] => [left, right],
        [] => [0.0; 2],
    };
    mixed.map(|one| {
        if one.is_finite() {
            one.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 960;

    /// A tone of 440 Hz at `rate`, from `first` on.
    fn tone(rate: u32, first: usize, count: usize) -> Vec<f32> {
        let turn = std::f32::consts::TAU * 440.0 / rate as f32;
        let one = |n: usize| ((n as f32) * turn).sin() * 0.5;
        (first..first + count).flat_map(|n| [one(n); 2]).collect()
    }

    fn time(rate: u32, first: usize) -> i64 {
        first as i64 * 1_000_000 / i64::from(rate)
    }

    #[test]
    fn the_first_blocks_asked_at_once_follow_each_other() {
        let mut sound = Sound::default();
        for n in 0..20 {
            sound.push(time(RATE, n * 1024), RATE, 2, &tone(RATE, n * 1024, 1024));
        }
        // Five blocks at once, then one every 20 ms: 80 ms ahead.
        let mut heard = Vec::new();
        for _ in 0..5 {
            heard.extend(sound.read(80_000, 80_000, BLOCK));
        }
        for n in 1..=5 {
            heard.extend(sound.read(80_000 + n * 20_000, 80_000, BLOCK));
        }
        assert_eq!(sound.holes, 0);
        let same = tone(RATE, 0, BLOCK * 10);
        let off = heard.iter().zip(&same).map(|(a, b)| (a - b).abs());
        assert!(off.fold(0.0, f32::max) < 1e-3);
    }

    #[test]
    fn another_rate_is_heard_at_the_same_pitch() {
        let mut sound = Sound::default();
        for n in 0..43 {
            sound.push(
                time(44_100, n * 1024),
                44_100,
                2,
                &tone(44_100, n * 1024, 1024),
            );
        }
        let mut heard = Vec::new();
        for n in 0..40 {
            heard.extend(sound.read(n * 20_000, 0, BLOCK));
        }
        let same = tone(RATE, 0, BLOCK * 40);
        let off = heard.iter().zip(&same).map(|(a, b)| (a - b).abs());
        assert!(off.fold(0.0, f32::max) < 5e-3);
    }

    #[test]
    fn a_clock_that_drifts_is_followed_without_a_hole() {
        let mut sound = Sound::default();
        let mut pushed = 0;
        // The other computer is 200 ppm slow, for five minutes.
        for block in 0..15_000_i64 {
            let wanted = block * 20_000 - block * 4;
            while time(RATE, pushed) < wanted + 60_000 {
                sound.push(time(RATE, pushed), RATE, 2, &[0.1; 2048]);
                pushed += 1024;
            }
            sound.read(wanted, 0, BLOCK);
        }
        assert_eq!(sound.holes, 0);
        let away = 15_000.0 * 19_996.0 - sound.position_us.unwrap();
        assert!(away.abs() < 5_000.0, "{away} us away");
    }

    #[test]
    fn a_hole_is_silent_and_what_follows_is_on_time() {
        let mut sound = Sound::default();
        sound.push(0, RATE, 1, &[0.5; 960]);
        sound.push(40_000, RATE, 1, &[0.5; 960]);
        let read: Vec<f32> = (0..3)
            .flat_map(|n| sound.read(n * 20_000, 0, BLOCK))
            .collect();
        let part = |n: usize| &read[n * BLOCK * 2 + 8..(n + 1) * BLOCK * 2 - 8];
        assert!(part(0).iter().all(|s| (s - 0.5).abs() < 1e-6));
        assert!(part(1).iter().all(|s| *s == 0.0));
        assert!(part(2).iter().all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn far_away_for_long_it_jumps() {
        let mut sound = Sound::default();
        for n in 0..100 {
            sound.push(n * 20_000, RATE, 1, &[0.5; 960]);
        }
        sound.read(0, 0, BLOCK);
        for n in 1..=12 {
            sound.read(500_000 + n * 20_000, 0, BLOCK);
        }
        let away = sound.position_us.unwrap() - 760_000.0;
        assert!(away.abs() < 1_000.0, "{away}");
    }

    #[test]
    fn five_point_one_is_folded_and_nothing_is_not_a_number() {
        assert_eq!(stereo(&[0.1, 0.2, 0.0, 0.9, 0.0, 0.0]), [0.1, 0.2]);
        assert_eq!(stereo(&[f32::NAN, 7.0]), [0.0, 1.0]);
        assert_eq!(stereo(&[0.3]), [0.3; 2]);
    }
}
