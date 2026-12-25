//! Packets arrive too early, too late, in the wrong order or not at all. The buffer
//! holds them back just long enough that most of them are there when they are needed.
//!
//! The time it waits follows the network. The clock of the sender is never exactly as
//! fast as ours; that shows as a slow change of the delay, and [`JitterBuffer::excess`]
//! says when the sound must become a little shorter or longer.

use std::collections::{BTreeMap, VecDeque};

use crate::codec;
use crate::{PACKET, RATE};

/// The last 5 seconds say how the network is.
const MEMORY: usize = 250;
/// In milliseconds. A packet is needed up to 10 ms before the loudspeaker is done with
/// the last one, and our task is not always in time.
const MARGIN: i64 = 20;
const MOST: i64 = 300;
/// At least this long while we know only a few packets.
const FIRST: i64 = 60;
const FEW: usize = 50;
/// So many packets in a row that are later than [`MOST`] mean a new way through the
/// network, not a disturbance.
const NEW_WAY: u32 = 25;
/// So many packets are replaced before we take it for a pause.
const GUESSES: u32 = 4;

struct Packet {
    timestamp: i64,
    payload: Vec<u8>,
}

/// What to play next.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Packet(Vec<u8>),
    /// So many samples are missing. The packet after them, if it is there, may have a
    /// rough copy.
    Lost(usize, Option<Vec<u8>>),
    /// So many samples in which the sender had nothing to say.
    Pause(usize),
    /// Nothing at all, until packets come.
    Nothing,
}

#[derive(Default)]
pub struct JitterBuffer {
    /// By sequence number, which here does not start again at 0.
    packets: BTreeMap<i64, Packet>,
    /// Sequence number and time stamp of the newest packet.
    newest: Option<(i64, i64)>,
    /// Sequence number of the last packet that was played and the time stamp that comes
    /// next; `None` while waiting for packets.
    next: Option<(i64, i64)>,
    /// How long the last packets were on their way, in milliseconds. The clocks are not
    /// set to each other, so only differences mean something.
    ways: VecDeque<i64>,
    very_late: u32,
    guesses: u32,
    /// Average of what is too much in the buffer, in 1/16 milliseconds.
    excess: i64,
    /// Packets that came after their time.
    pub late: u32,
}

/// The number near `newest` that ends with these bits.
fn unwrap(short: u32, bits: u32, newest: i64) -> i64 {
    let shift = 32 - bits;
    let step = (short.wrapping_sub(newest as u32) << shift) as i32 >> shift;
    newest + i64::from(step)
}

fn milliseconds(timestamp: i64) -> i64 {
    timestamp * 1000 / i64::from(RATE)
}

impl JitterBuffer {
    /// A packet arrived. `sequence` and `timestamp` are those of RTP, `now` is any clock
    /// in milliseconds.
    pub fn push(&mut self, sequence: u16, timestamp: u32, payload: Vec<u8>, now: i64) {
        if codec::duration(&payload).is_none() {
            return;
        }
        let (last, last_time) = self
            .newest
            .unwrap_or((sequence.into(), i64::from(timestamp)));
        let sequence = unwrap(sequence.into(), 16, last);
        let timestamp = unwrap(timestamp, 32, last_time);
        if sequence >= last {
            self.newest = Some((sequence, timestamp));
        }

        let way = now - milliseconds(timestamp);
        let late = self.fastest().is_some_and(|fastest| way > fastest + MOST);
        self.very_late = if late { self.very_late + 1 } else { 0 };
        if self.very_late >= NEW_WAY {
            self.ways.clear();
            self.very_late = 0;
        }
        self.ways.push_back(way);
        if self.ways.len() > MEMORY {
            self.ways.pop_front();
        }

        match self.next {
            Some((played, next)) if sequence <= played || timestamp < next => self.late += 1,
            _ => {
                self.packets.insert(sequence, Packet { timestamp, payload });
            }
        }
    }

    fn fastest(&self) -> Option<i64> {
        self.ways.iter().min().copied()
    }

    /// How long a packet is held back that came as fast as possible, in milliseconds.
    pub fn delay(&self) -> i64 {
        let mut ways: Vec<i64> = self.ways.iter().copied().collect();
        let Some(fastest) = self.fastest() else {
            return FIRST;
        };
        // One in 50 may come too late. Waiting for all of them would mean a longer delay
        // for 5 seconds after every single disturbance.
        let most = (ways.len() - 1) * 49 / 50;
        let slow = *ways.select_nth_unstable(most).1;
        let least = if ways.len() < FEW { FIRST } else { MARGIN };
        (slow - fastest + MARGIN).clamp(least, MOST)
    }

    /// When a sample with this time stamp is to be played.
    fn due(&self, timestamp: i64) -> i64 {
        self.fastest().unwrap_or(0) + milliseconds(timestamp) + self.delay()
    }

    /// To be called when the last sound is used up.
    pub fn pull(&mut self, now: i64) -> Next {
        let (played, next) = match self.next {
            Some(next) => next,
            None => match self.start(now) {
                Some(next) => next,
                None => return Next::Nothing,
            },
        };
        self.excess += now - self.due(next) - self.excess / 16;
        let Some(entry) = self.packets.first_entry() else {
            self.guesses += 1;
            if self.guesses > GUESSES {
                self.next = None;
                return Next::Nothing;
            }
            self.next = Some((played, next + PACKET as i64));
            return Next::Lost(PACKET, None);
        };
        self.guesses = 0;
        let (sequence, timestamp) = (*entry.key(), entry.get().timestamp);
        let missing = timestamp - next;
        if missing <= 0 {
            let packet = entry.remove();
            let length = codec::duration(&packet.payload).unwrap_or(PACKET);
            self.next = Some((sequence, timestamp + length as i64));
            return Next::Packet(packet.payload);
        }
        let length = missing.min(PACKET as i64);
        self.next = Some((played, next + length));
        if sequence == played + 1 {
            return Next::Pause(length as usize);
        }
        let copy = (missing == length).then(|| entry.get().payload.clone());
        Next::Lost(length as usize, copy)
    }

    /// The place to begin, once the first packet has waited long enough.
    fn start(&mut self, now: i64) -> Option<(i64, i64)> {
        // After a longer gap in the network, all that was held up comes at once.
        while self.packets.len() > 1 {
            let entry = self.packets.first_entry()?;
            let timestamp = entry.get().timestamp;
            if now <= self.due(timestamp) + 40 {
                break;
            }
            self.packets.pop_first();
            self.late += 1;
        }
        let (&sequence, packet) = self.packets.first_key_value()?;
        if now < self.due(packet.timestamp) {
            return None;
        }
        self.guesses = 0;
        self.excess = 0;
        self.next = Some((sequence - 1, packet.timestamp));
        self.next
    }

    /// By how many milliseconds the sound is behind its time, or before it when
    /// negative: the average, so that one late call does not matter.
    pub fn excess(&self) -> i64 {
        self.excess / 16
    }

    /// The sound was made longer by so many samples, or shorter when negative.
    pub fn stretched(&mut self, samples: i64) {
        self.excess += 16 * milliseconds(samples);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 20 ms of Opus with a number in it.
    fn packet(number: u8) -> Vec<u8> {
        vec![9 << 3, number]
    }

    /// Sends packets with these delays (`None` is lost) and collects what comes out in
    /// each 20 ms.
    fn play(ways: &[Option<i64>], first: (u16, u32), pulls: i64) -> (Vec<Next>, JitterBuffer) {
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for now in 0..pulls * 20 {
            for (i, way) in ways.iter().enumerate() {
                if way.is_some_and(|way| i as i64 * 20 + way == now) {
                    let sequence = first.0.wrapping_add(i as u16);
                    let timestamp = first.1.wrapping_add(i as u32 * PACKET as u32);
                    buffer.push(sequence, timestamp, packet(i as u8), now);
                }
            }
            if now % 20 == 5 {
                out.push(buffer.pull(now));
            }
        }
        out.retain(|next| *next != Next::Nothing);
        (out, buffer)
    }

    fn numbers(out: &[Next]) -> Vec<Option<u8>> {
        let number = |next: &Next| match next {
            Next::Packet(packet) => Some(packet[1]),
            _ => None,
        };
        out.iter().map(number).collect()
    }

    #[test]
    fn order_and_numbers_that_start_again() {
        let ways = [30, 71, 32, 30, 30, 30].map(Some);
        let (out, buffer) = play(&ways, (65_534, u32::MAX - 1000), 20);
        // The second packet comes after the third, but the first one has waited too.
        assert_eq!(buffer.late, 0, "{out:?}");
        let expected: Vec<_> = (0..6).map(Some).collect();
        assert_eq!(numbers(&out)[..6], expected);
    }

    #[test]
    fn a_lost_packet_is_replaced_with_help_of_the_next_one() {
        let (out, _) = play(&[Some(30), Some(30), None, Some(30)], (7, 0), 20);
        assert_eq!(out[2], Next::Lost(PACKET, Some(packet(3))), "{out:?}");
        assert_eq!(out[3], Next::Packet(packet(3)));
        // After the end it guesses for a while and then gives up.
        assert_eq!(out.len(), 4 + GUESSES as usize);
    }

    #[test]
    fn a_pause_of_the_sender_is_not_a_loss() {
        let mut buffer = JitterBuffer::default();
        buffer.push(1, 0, packet(1), 0);
        buffer.push(2, 3 * PACKET as u32, packet(2), 60);
        assert_eq!(buffer.pull(59), Next::Nothing);
        assert_eq!(buffer.pull(60), Next::Packet(packet(1)));
        assert_eq!(buffer.pull(80), Next::Pause(PACKET));
        assert_eq!(buffer.pull(100), Next::Pause(PACKET));
        assert_eq!(buffer.pull(120), Next::Packet(packet(2)));
    }

    #[test]
    fn the_delay_follows_the_network() {
        let quiet: Vec<_> = (0..200).map(|_| Some(30)).collect();
        let (_, buffer) = play(&quiet, (0, 0), 200);
        assert_eq!(buffer.delay(), MARGIN);
        let restless: Vec<_> = (0..200).map(|i| Some(30 + i * 37 % 60)).collect();
        let (_, buffer) = play(&restless, (0, 0), 210);
        assert!((70..=80).contains(&buffer.delay()), "{}", buffer.delay());
    }

    #[test]
    fn a_new_way_through_the_network_is_accepted() {
        let ways: Vec<_> = (0..200)
            .map(|i| Some(if i < 60 { 30 } else { 1030 }))
            .collect();
        let (out, buffer) = play(&ways, (0, 0), 260);
        assert_eq!(buffer.delay(), MARGIN);
        let end = numbers(&out);
        let end = &end[end.len() - 50..end.len() - GUESSES as usize];
        assert!(end.iter().all(Option::is_some), "{end:?}");
    }

    #[test]
    fn what_is_not_opus_is_ignored() {
        let mut buffer = JitterBuffer::default();
        buffer.push(1, 0, Vec::new(), 0);
        buffer.push(2, 0, vec![0xFF, 0], 0);
        assert!(buffer.packets.is_empty());
    }
}
