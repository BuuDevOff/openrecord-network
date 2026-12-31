//! The packets of one track, put back in order until they are due.

use std::collections::BTreeMap;

use crate::transport::Arrived;

/// The most kept for one track.
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_PACKETS: usize = 1_024;

/// What to do with a track now.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Decode it.
    Decode(Box<Arrived>),
    /// This many are left out, and the decoder starts anew from the next one.
    Skip(u64),
    /// Nothing before this time; `None` until a packet comes.
    Wait(Option<i64>),
}

#[derive(Debug, Default)]
pub struct Queue {
    packets: BTreeMap<u64, Arrived>,
    bytes: usize,
    /// The one to decode next, once decoding started.
    next: Option<u64>,
}

impl Queue {
    pub fn push(&mut self, arrived: Arrived) {
        if self.next.is_some_and(|next| arrived.seq < next) {
            return;
        }
        self.bytes += arrived.packet.data.len();
        if let Some(twice) = self.packets.insert(arrived.seq, arrived) {
            self.bytes -= twice.packet.data.len();
        }
        if self.bytes > MAX_BYTES || self.packets.len() > MAX_PACKETS {
            self.drop_to_last_keyframe();
        }
    }

    fn drop_to_last_keyframe(&mut self) {
        let last = self.packets.values().rfind(|one| one.packet.keyframe);
        let from = last.map_or(u64::MAX, |one| one.seq);
        while let Some(first) = self.packets.first_entry().filter(|one| *one.key() < from) {
            self.bytes -= first.remove().packet.data.len();
        }
    }

    /// Decode nothing more before a keyframe.
    pub fn restart(&mut self) {
        self.next = None;
    }

    fn take(&mut self, seq: u64) -> Option<Arrived> {
        let taken = self.packets.remove(&seq)?;
        self.bytes -= taken.packet.data.len();
        self.next = Some(seq + 1);
        Some(taken)
    }

    /// The next step at `now`, when `decode_at` gives the time a packet is to
    /// be decoded. One that is missing is waited for until a later keyframe
    /// is due: QUIC sends it again, and the pictures after it need it.
    pub fn next(&mut self, now: i64, decode_at: impl Fn(&Arrived) -> i64) -> Next {
        if let Some(there) = self.next.and_then(|next| self.packets.get(&next)) {
            let at = decode_at(there);
            if at > now {
                return Next::Wait(Some(at));
            }
            let seq = there.seq;
            return self
                .take(seq)
                .map_or(Next::Wait(None), |one| Next::Decode(Box::new(one)));
        }
        let Some(key) = self.packets.values().find(|one| one.packet.keyframe) else {
            return Next::Wait(None);
        };
        let at = decode_at(key);
        if at > now {
            return Next::Wait(Some(at));
        }
        let seq = key.seq;
        let left_out = self.next.map_or(0, |next| seq - next);
        while let Some(first) = self.packets.first_entry().filter(|one| *one.key() < seq) {
            self.bytes -= first.remove().packet.data.len();
        }
        self.next = Some(seq);
        Next::Skip(left_out)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.packets.len()
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::super::clock::tests::arrived;
    use super::*;
    use crate::transport::Track;

    fn packet(seq: u64, keyframe: bool) -> Arrived {
        let mut one = arrived(Track::Video, seq, seq as i64 * 10, 0);
        one.packet.keyframe = keyframe;
        one
    }

    /// What is decoded up to `now`, and how many were left out.
    fn decoded(queue: &mut Queue, now: i64) -> (Vec<u64>, u64) {
        let (mut all, mut left_out) = (Vec::new(), 0);
        loop {
            match queue.next(now, |one| one.packet.pts_us) {
                Next::Decode(one) => all.push(one.seq),
                Next::Skip(some) => left_out += some,
                Next::Wait(_) => return (all, left_out),
            }
        }
    }

    #[test]
    fn packets_are_put_in_order_and_wait_for_their_time() {
        let mut queue = Queue::default();
        for seq in [0, 2, 1, 3] {
            queue.push(packet(seq, seq == 0));
        }
        assert_eq!(decoded(&mut queue, 25), (vec![0, 1, 2], 0));
        assert_eq!(
            queue.next(25, |one| one.packet.pts_us),
            Next::Wait(Some(30))
        );
        assert_eq!(decoded(&mut queue, 30), (vec![3], 0));
        queue.push(packet(1, false));
        assert_eq!(queue.len(), 0, "one already decoded is not kept");
    }

    #[test]
    fn a_late_packet_is_waited_for() {
        let mut queue = Queue::default();
        for seq in [0, 2, 3] {
            queue.push(packet(seq, seq == 0));
        }
        assert_eq!(decoded(&mut queue, 1_000), (vec![0], 0));
        queue.push(packet(1, false));
        assert_eq!(decoded(&mut queue, 1_000), (vec![1, 2, 3], 0));
    }

    #[test]
    fn a_lost_packet_ends_at_the_next_keyframe() {
        let mut queue = Queue::default();
        for seq in [0, 2, 3, 5, 6] {
            queue.push(packet(seq, seq % 5 == 0));
        }
        assert_eq!(decoded(&mut queue, 40), (vec![0], 0), "not due yet");
        assert_eq!(decoded(&mut queue, 60), (vec![5, 6], 4));
        assert_eq!((queue.len(), queue.bytes), (0, 0));
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let mut queue = Queue::default();
        for seq in 0..40 {
            let mut one = packet(seq, seq % 4 == 0);
            one.packet.data = Bytes::from(vec![0; 2 * 1024 * 1024]);
            queue.push(one);
            assert!(queue.bytes <= MAX_BYTES);
        }
        assert_eq!(decoded(&mut queue, i64::MAX).0.last(), Some(&39));
    }
}
