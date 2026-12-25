//! A whole call on the PC: computer voices, a room, a network that loses packets, and
//! clocks that do not agree.

use p4m_sound::codec::{self, Decoder};
use p4m_sound::{Listener, Options, PACKET, STEP, Stats, Talker, VOICE_STEP, level, speech};

/// Numbers that look random and are the same every time.
struct Random(u32);

impl Random {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
}

/// What the microphone hears of the loudspeaker: late, quieter, and from many walls.
fn echo(loudspeaker: &[i16], delay_ms: usize, loudness_db: f32) -> Vec<f32> {
    let mut random = Random(4711);
    let mut paths = vec![(delay_ms * 48, 1.0f32)];
    for _ in 0..60 {
        let later = random.next() * 60.0;
        let sign = if random.next() < 0.5 { -1.0 } else { 1.0 };
        let loud = sign * 0.4 * (-later / 15.0).exp();
        paths.push((delay_ms * 48 + (later * 48.0) as usize, loud));
    }
    let gain = 10f32.powf(loudness_db / 20.0);
    (0..loudspeaker.len())
        .map(|i| {
            let path = |&(late, loud): &(usize, f32)| {
                i.checked_sub(late)
                    .map_or(0.0, |i| f32::from(loudspeaker[i]) * loud)
            };
            gain * paths.iter().map(path).sum::<f32>()
        })
        .collect()
}

/// The sound as a clock hears it that is faster by so many millionths.
fn drift(sound: &[f32], millionths: f32) -> Vec<f32> {
    (0..sound.len())
        .map_while(|i| {
            let ahead = i as f64 * f64::from(millionths) * 1e-6;
            let at = i + ahead as usize;
            let part = ahead.fract() as f32;
            Some(sound.get(at)? * (1.0 - part) + sound.get(at + 1)? * part)
        })
        .collect()
}

fn mix(a: &[f32], b: &[f32]) -> Vec<i16> {
    let mut random = Random(99);
    a.iter()
        .zip(b)
        // With the noise of the microphone, about -67 dB.
        .map(|(a, b)| (a + b + (random.next() - 0.5) * 50.0) as i16)
        .collect()
}

/// What the others hear, at 16 kHz.
fn talk(options: Options, microphone: &[i16], loudspeaker: &[i16]) -> Vec<i16> {
    let mut talker = Talker::new(options);
    let mut out = Vec::new();
    for (m, l) in microphone
        .as_chunks::<STEP>()
        .0
        .iter()
        .zip(loudspeaker.as_chunks::<STEP>().0)
    {
        out.extend_from_slice(talker.hear(m, l));
    }
    out
}

/// The far voice twice, so that the canceller had time to learn, and the second half.
fn far() -> (Vec<i16>, usize) {
    let mut far = speech::samples(speech::FAR);
    far.extend_from_within(..);
    let half = far.len() / 2;
    (far, half)
}

fn without_echo_canceller() -> Options {
    Options {
        cancel_echo: false,
        ..Options::default()
    }
}

#[test]
fn the_echo_disappears() {
    let (far, half) = far();
    let nobody = vec![0.0; far.len()];
    for (delay, clock) in [(20, 0.0), (60, 0.0), (150, 0.0), (60, 50.0), (60, -50.0)] {
        let echo = drift(&echo(&far, delay, -10.0), clock);
        let microphone = mix(&echo, &nobody);
        let raw = talk(without_echo_canceller(), &microphone, &far);
        let clean = talk(Options::default(), &microphone, &far);
        let half = half / 3;
        let (raw, clean) = (level(&raw[half..]), level(&clean[half..]));
        println!("delay {delay} ms, clock {clock}: {raw:.1} dB, then {clean:.1} dB");
        assert!(raw > -40.0);
        assert!(clean < raw - 25.0, "{delay} ms, {clock}: {raw}, {clean}");
    }
}

/// How well `heard` can be made from `original` by one factor, in dB, best of all
/// delays up to 20 ms.
fn likeness(original: &[i16], heard: &[i16]) -> f32 {
    let one = |late: usize| {
        let pairs = || original.iter().zip(&heard[late..]);
        let sum =
            |f: fn(f32, f32) -> f32| -> f32 { pairs().map(|(&a, &b)| f(a.into(), b.into())).sum() };
        let (both, a, b) = (sum(|a, b| a * b), sum(|a, _| a * a), sum(|_, b| b * b));
        let like = both * both / (a * b).max(1.0);
        10.0 * (like / (1.0 - like).max(1e-6)).log10()
    };
    (0..2 * VOICE_STEP).map(one).fold(f32::MIN, f32::max)
}

#[test]
fn both_can_speak_at_once() {
    let (far, half) = far();
    // The near voice only in the second half.
    let near = speech::samples(speech::NEAR);
    let mut voice = vec![0.0; far.len()];
    for (to, &sample) in voice[half..].iter_mut().zip(&near) {
        *to = f32::from(sample) * 0.5;
    }
    let silence = vec![0; far.len()];
    let microphone = mix(&echo(&far, 60, -10.0), &voice);
    let alone = mix(&vec![0.0; far.len()], &voice);

    let part = half / 3..(half + near.len()) / 3;
    let wanted = talk(Options::default(), &alone, &silence)[part.clone()].to_vec();
    let raw = talk(without_echo_canceller(), &microphone, &far)[part.clone()].to_vec();
    let clean = talk(Options::default(), &microphone, &far)[part].to_vec();
    let (before, after) = (likeness(&wanted, &raw), likeness(&wanted, &clean));
    println!("near voice over the rest: {before:.1} dB, then {after:.1} dB");
    println!("level {:.1}, then {:.1}", level(&wanted), level(&clean));
    assert!(after > before + 5.0, "{before}, {after}");
    assert!((level(&wanted) - level(&clean)).abs() < 6.0);
}

struct Network {
    /// Percent of the packets.
    lost: f32,
    /// Milliseconds.
    jitter: f32,
    /// By how many millionths the sender's clock is faster than ours.
    clock: f64,
}

/// Plays a sound of `seconds` over a network.
fn listen(network: Network, seconds: usize) -> (Vec<i16>, Stats) {
    let mut random = Random(1);
    let speech: Vec<_> = speech::packets(speech::FAR).collect();
    let mut arrivals: Vec<(i64, usize)> = (0..seconds * 50)
        .map(|i| {
            let sent = i as f64 * 20.0 / (1.0 + network.clock * 1e-6);
            let way = 30.0 + random.next() * network.jitter;
            ((sent + f64::from(way)) as i64, i)
        })
        .collect();
    arrivals.retain(|_| random.next() * 100.0 >= network.lost);
    arrivals.sort();
    let mut arrivals = arrivals.into_iter().peekable();

    let mut listener = Listener::default();
    let mut out = Vec::new();
    for now in (0..seconds as i64 * 1000).step_by(10) {
        while let Some((_, i)) = arrivals.next_if(|(at, _)| *at <= now) {
            let packet = speech[i % speech.len()].to_vec();
            // Both numbers start again in the middle.
            let sequence = 65_000u16.wrapping_add(i as u16);
            let timestamp = (u32::MAX - 100_000).wrapping_add((i * PACKET) as u32);
            listener.push(sequence, timestamp, packet, now);
        }
        let mut step = [0; STEP];
        listener.step(&mut step, now);
        out.extend(step);
    }
    (out, listener.stats())
}

#[test]
fn a_good_network_changes_nothing() {
    let network = Network {
        lost: 0.0,
        jitter: 0.0,
        clock: 0.0,
    };
    let (out, stats) = listen(network, 15);
    println!("{stats:?}");
    assert_eq!((stats.lost, stats.late), (0, 0));
    let original = speech::samples(speech::FAR);
    let start = out.iter().position(|&s| s.abs() > 50).unwrap();
    let begins = original.iter().position(|&s| s.abs() > 50).unwrap();
    assert!(start - begins < 48 * 120, "{} ms", (start - begins) / 48);
    if stats.shorter + stats.longer == 0 {
        assert_eq!(
            out[start..start + 48_000],
            original[begins..begins + 48_000]
        );
    }
}

#[test]
fn a_bad_network_is_bearable() {
    let network = Network {
        lost: 5.0,
        jitter: 60.0,
        clock: 0.0,
    };
    let (out, stats) = listen(network, 60);
    println!("{stats:?}");
    // 5 % are lost anyway.
    assert!(stats.lost < 3000 * 9 / 100, "{stats:?}");
    assert!(stats.late < 100, "{stats:?}");
    assert!((60..=100).contains(&stats.delay), "{stats:?}");
    let original = level(&speech::samples(speech::FAR));
    assert!((level(&out) - original).abs() < 1.5);
}

#[test]
fn clocks_do_not_have_to_agree() {
    // Ten minutes with ten times what clocks usually are off: 300 ms in the end.
    for clock in [500.0, -500.0] {
        let network = Network {
            lost: 0.0,
            jitter: 10.0,
            clock,
        };
        let (_, stats) = listen(network, 600);
        println!("{clock}: {stats:?}");
        assert!(stats.lost + stats.late <= 5, "{stats:?}");
        let (more, less) = if clock > 0.0 {
            (stats.shorter, stats.longer)
        } else {
            (stats.longer, stats.shorter)
        };
        assert!((25..=200).contains(&(more - less)), "{stats:?}");
        assert!(less < 40, "{stats:?}");
    }
}

/// Our own packets, and the copy in the next one when one gets lost.
#[test]
fn what_we_send_can_be_understood() {
    let near = speech::samples(speech::NEAR);
    let silence = [0; STEP];
    for bits_per_second in [16_000, 24_000, 32_000] {
        let options = Options {
            bits_per_second,
            ..Options::default()
        };
        let mut talker = Talker::new(options);
        let packets: Vec<_> = near
            .as_chunks::<STEP>()
            .0
            .iter()
            .filter_map(|step| talker.step(step, &silence))
            .collect();
        assert_eq!(packets.len(), near.len() / PACKET);
        assert!(packets.iter().all(|p| codec::duration(p) == Some(PACKET)));
        let bytes: usize = packets.iter().map(Vec::len).sum();
        let rate = bytes * 8 * 50 / packets.len();
        println!("{bits_per_second}: {rate} bit/s");
        assert!((bits_per_second as usize / 2..bits_per_second as usize * 6 / 5).contains(&rate));

        let (mut all, mut decoder) = (Vec::new(), Decoder::default());
        packets.iter().for_each(|p| decoder.decode(p, &mut all));
        assert!((level(&all) - level(&near)).abs() < 2.0);

        // Every tenth is lost: compare the copy with a guess.
        let mut error = [0.0f32; 2];
        for (copy, error) in error.iter_mut().enumerate() {
            let (mut out, mut decoder) = (Vec::new(), Decoder::default());
            for (i, packet) in packets.iter().enumerate() {
                match (i % 10 == 9, packets.get(i + 1)) {
                    (true, Some(next)) if copy == 1 => decoder.recover(next, PACKET, &mut out),
                    (true, _) => decoder.conceal(PACKET, &mut out),
                    _ => decoder.decode(packet, &mut out),
                }
            }
            assert_eq!(out.len(), all.len());
            *error = out
                .iter()
                .zip(&all)
                .map(|(&a, &b)| (f32::from(a) - f32::from(b)).powi(2))
                .sum();
        }
        println!(
            "{bits_per_second}: error guessed {:e}, with copy {:e}",
            error[0], error[1]
        );
        if bits_per_second >= 24_000 {
            assert!(error[1] < error[0], "{error:?}");
        }
    }
}
