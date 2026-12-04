//! Warping sound before it leaves the device, against locating a recording by the sounds in
//! its background.
//!
//! A passing aircraft, often too faint to hear, leaves a tone in a recording whose pitch falls
//! as it flies by. How quickly and how far it falls depends on where the microphone was, and
//! public flight-tracking data says where every aircraft was, so matching the two can place a
//! recording within about a hundred metres. That needs the pitch curve to be the real one.
//!
//! Here, sound is played back at a speed that drifts at random: slowly, over seconds, by up to
//! a few percent, with smaller, quicker wobbles on top. Every tone in the background, aircraft
//! included, comes out bent by a curve that is different every time. Voices stay clear: the
//! pitch wanders by at most a semitone, slowly.
//!
//! Measured on speech over an aircraft tone (see the tests), fitting a flyover to a warped
//! voice message misjudges when the aircraft was closest by most of a second and how spread out
//! its pass was by about a fifth, on average; the fainter the aircraft, the worse the fit. A
//! good fit is still found now and then.
//!
//! It is done as a delay that varies: the sound at time `t` is the sound the microphone heard
//! at `t - d(t)`, with `d(t)` kept between zero and a ceiling. Sound is never taken from the
//! future, so it works on live sound as it arrives, at the cost of that ceiling in delay.
//!
//! What it can't do: a steady hum in the same recording, such as a fridge or mains electricity,
//! comes out bent along the same curve, and someone who finds one could measure the curve from
//! it and partly undo the warping. It makes the attack less precise; it doesn't make it
//! impossible. Not recording near aircraft is the only certainty.

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use crate::random::{self, RandomError};

/// How strongly, and with how much delay, sound is warped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    /// The most the sound is ever held back, in seconds: the delay it adds.
    pub max_delay: f64,
    /// The slow drift's largest change of speed, as a fraction: 0.03 is 3 percent.
    pub slow_speed: f64,
    /// The shortest and longest a slow drift lasts before turning, in seconds.
    pub slow_span: (f64, f64),
    /// The quick wobble's largest change of speed, as a fraction.
    pub fast_speed: f64,
    /// The shortest and longest a quick wobble lasts, in seconds.
    pub fast_span: (f64, f64),
}

/// For calls: a fifth of a second of delay at most, a tenth on average.
pub const LIVE: Profile =
    Profile { max_delay: 0.2, slow_speed: 0.025, slow_span: (2.0, 6.0), fast_speed: 0.008, fast_span: (0.08, 0.25) };

/// For recordings that are sent once made: nobody waits for them, so the drift can be longer
/// and stronger.
pub const RECORDING: Profile =
    Profile { max_delay: 4.0, slow_speed: 0.06, slow_span: (5.0, 20.0), fast_speed: 0.01, fast_span: (0.08, 0.25) };

/// For the sound of a video: the picture isn't delayed, so the sound may only drift a little
/// either side of it, or lips and words come apart.
pub const VIDEO: Profile =
    Profile { max_delay: 0.12, slow_speed: 0.02, slow_span: (1.5, 4.0), fast_speed: 0.008, fast_span: (0.08, 0.25) };

/// The steepest point of `3u² - 2u³` on `0..=1`, the curve each stretch of drift follows.
const SMOOTHSTEP_PEAK: f64 = 1.5;

/// One part of the delay: it moves smoothly from one random value to the next, each move
/// taking a random time, never changing speed by more than allowed.
struct Drift {
    range: f64,
    speed: f64,
    span: (f64, f64),
    start: f64,
    length: f64,
    from: f64,
    to: f64,
}

impl Drift {
    /// Starts with no delay, so sound starts at once rather than after a silence.
    fn new(range: f64, speed: f64, span: (f64, f64), rng: &mut StdRng) -> Self {
        let mut drift = Self { range: range.max(0.0), speed, span, start: 0.0, length: 1.0, from: 0.0, to: 0.0 };
        drift.next_leg(0.0, rng);
        drift
    }

    fn next_leg(&mut self, start: f64, rng: &mut StdRng) {
        let (shortest, longest) = self.span;
        self.start = start;
        self.length = if longest > shortest { rng.random_range(shortest..longest) } else { shortest.max(0.01) };
        self.from = self.to;
        // The furthest it may move in this time without the speed changing by more than allowed.
        let step = self.speed * self.length / SMOOTHSTEP_PEAK;
        let low = (self.from - step).max(0.0);
        let high = (self.from + step).min(self.range);
        self.to = if high > low { rng.random_range(low..=high) } else { low };
    }

    fn at(&mut self, t: f64, rng: &mut StdRng) -> f64 {
        while t >= self.start + self.length {
            let next = self.start + self.length;
            self.next_leg(next, rng);
        }
        let u = ((t - self.start) / self.length).clamp(0.0, 1.0);
        let eased = u * u * (3.0 - 2.0 * u);
        self.from + (self.to - self.from) * eased
    }
}

/// Warps mono 16-bit sound as it arrives, optionally converting its sample rate too.
pub struct Warper {
    rng: StdRng,
    slow: Drift,
    fast: Drift,
    /// Input samples a second.
    input_rate: f64,
    /// Output samples a second.
    output_rate: f64,
    /// Input not yet used up. `held[0]` is input sample number `held_from`.
    held: Vec<f32>,
    held_from: u64,
    /// Input samples received in all.
    received: u64,
    /// The next output sample's number.
    made: u64,
}

impl Warper {
    /// A warper with a fresh random drift, from `input_rate` to `output_rate` samples a second.
    pub fn new(profile: Profile, input_rate: u32, output_rate: u32) -> Result<Self, RandomError> {
        Ok(Self::seeded(profile, input_rate, output_rate, random::array::<32>()?))
    }

    fn seeded(profile: Profile, input_rate: u32, output_rate: u32, seed: [u8; 32]) -> Self {
        let mut rng = StdRng::from_seed(seed);
        // The quick wobble's share of the delay: as much as its speed allows in its longest leg.
        let fast_range = (profile.fast_speed * profile.fast_span.1 / SMOOTHSTEP_PEAK).min(profile.max_delay / 2.0);
        let slow_range = (profile.max_delay - fast_range).max(0.0);
        let slow = Drift::new(slow_range, profile.slow_speed, profile.slow_span, &mut rng);
        let fast = Drift::new(fast_range, profile.fast_speed, profile.fast_span, &mut rng);
        Self {
            rng,
            slow,
            fast,
            input_rate: f64::from(input_rate.max(1)),
            output_rate: f64::from(output_rate.max(1)),
            held: Vec::new(),
            held_from: 0,
            received: 0,
            made: 0,
        }
    }

    /// Takes in `input` and returns all the warped sound that can be made from what has
    /// arrived so far.
    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        self.held.extend(input.iter().map(|&s| f32::from(s)));
        self.received = self.received.saturating_add(input.len() as u64);
        self.produce(false)
    }

    /// Returns the rest of the warped sound, once no more will arrive.
    pub fn finish(&mut self) -> Vec<i16> {
        self.produce(true)
    }

    /// Where in the input, counted in input samples, output sample `n` is taken from.
    fn source_of(&mut self, n: u64) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let t = n as f64 / self.output_rate;
        let delay = self.slow.at(t, &mut self.rng) + self.fast.at(t, &mut self.rng);
        (t - delay) * self.input_rate
    }

    fn sample(&self, index: i64) -> f32 {
        if index < 0 {
            return 0.0;
        }
        let Some(offset) = u64::try_from(index).ok().and_then(|i| i.checked_sub(self.held_from)) else {
            return 0.0;
        };
        usize::try_from(offset).ok().and_then(|i| self.held.get(i).copied()).unwrap_or(0.0)
    }

    fn produce(&mut self, ending: bool) -> Vec<i16> {
        let mut out = Vec::new();
        #[allow(clippy::cast_precision_loss)]
        let received = self.received as f64;
        loop {
            let position = self.source_of(self.made);
            // Four samples around the position are needed, the last two after it; at the end
            // the missing ones are silence.
            let enough = if ending { position < received } else { position + 2.0 < received };
            if !enough {
                break;
            }
            let base = position.floor();
            let fraction = (position - base) as f32;
            #[allow(clippy::cast_possible_truncation)]
            let i = base as i64;
            let p0 = self.sample(i.saturating_sub(1));
            let p1 = self.sample(i);
            let p2 = self.sample(i.saturating_add(1));
            let p3 = self.sample(i.saturating_add(2));
            out.push(to_i16(catmull_rom(p0, p1, p2, p3, fraction)));
            self.made = self.made.saturating_add(1);
            self.forget_before(i.saturating_sub(1));
        }
        out
    }

    /// Lets go of input that no later output can need: positions only ever move forward.
    fn forget_before(&mut self, index: i64) {
        let Ok(index) = u64::try_from(index) else { return };
        let Some(unused) = index.checked_sub(self.held_from).and_then(|n| usize::try_from(n).ok()) else { return };
        // Shifting the buffer for every sample would be slow; it is trimmed in larger steps.
        if unused >= 4096 && unused <= self.held.len() {
            self.held.drain(..unused);
            self.held_from = index;
        }
    }
}

/// Cubic interpolation through four neighbouring samples.
fn catmull_rom(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * (2.0 * p1 + (p2 - p0) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2 + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t3)
}

fn to_i16(value: f32) -> i16 {
    #[allow(clippy::cast_possible_truncation)]
    let clamped = value.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    clamped
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss
    )]

    use super::*;

    const RATE: u32 = 48_000;

    fn tone(freq: impl Fn(f64) -> f64, seconds: f64) -> Vec<i16> {
        let count = (seconds * f64::from(RATE)) as usize;
        let mut phase = 0.0f64;
        (0..count)
            .map(|n| {
                let t = n as f64 / f64::from(RATE);
                phase += 2.0 * std::f64::consts::PI * freq(t) / f64::from(RATE);
                (phase.sin() * 8000.0) as i16
            })
            .collect()
    }

    /// The frequency of a pure tone in each window, from where it crosses zero going up.
    fn frequencies(samples: &[i16], window: usize) -> Vec<f64> {
        samples
            .chunks(window)
            .filter(|c| c.len() == window)
            .map(|chunk| {
                let ups: Vec<f64> = chunk
                    .windows(2)
                    .enumerate()
                    .filter(|(_, w)| w[0] < 0 && w[1] >= 0)
                    .map(|(i, w)| i as f64 + f64::from(-w[0]) / f64::from(w[1] - w[0]))
                    .collect();
                if ups.len() < 2 {
                    return 0.0;
                }
                (ups.len() - 1) as f64 * f64::from(RATE) / (ups[ups.len() - 1] - ups[0])
            })
            .collect()
    }

    fn run(profile: Profile, input: &[i16], piece: usize) -> Vec<i16> {
        run_seeded(profile, input, piece, random::array().unwrap())
    }

    fn run_seeded(profile: Profile, input: &[i16], piece: usize, seed: [u8; 32]) -> Vec<i16> {
        let mut warper = Warper::seeded(profile, RATE, RATE, seed);
        let mut out = Vec::new();
        for chunk in input.chunks(piece) {
            out.extend(warper.process(chunk));
        }
        out.extend(warper.finish());
        out
    }

    #[test]
    fn a_steady_tone_comes_out_bent_but_close() {
        let input = tone(|_| 200.0, 40.0);
        let out = run(RECORDING, &input, 960);
        let freqs: Vec<f64> = frequencies(&out, 4800).into_iter().skip(1).take(370).collect();
        let (low, high) = freqs.iter().fold((f64::MAX, 0.0f64), |(l, h), &f| (l.min(f), h.max(f)));
        // Never more than the profile allows (plus the measuring's own error)...
        assert!(low > 200.0 * (1.0 - 0.075) && high < 200.0 * (1.0 + 0.075), "{low} {high}");
        // ...but it does move: by at least half a percent somewhere.
        assert!(high - low > 1.0, "{low} {high}");
    }

    /// The flyover curve `f0 + df·tanh(-(t - tc)/tau)` that best fits `points`: `tc` is when
    /// the aircraft was closest and `tau` grows with how far away it passed. Searched over a
    /// grid; `f0` and `df` by least squares at each point of it.
    fn fit_flyover(points: &[(f64, f64)]) -> (f64, f64) {
        let mut best = (f64::MAX, 0.0, 0.0);
        for i in 0..=400 {
            let tc = 20.0 + i as f64 * 0.05;
            for j in 0..=160 {
                let tau = 2.0 + j as f64 * 0.05;
                let xs: Vec<f64> = points.iter().map(|(t, _)| (-(t - tc) / tau).tanh()).collect();
                let n = points.len() as f64;
                let (sx, sy) = (xs.iter().sum::<f64>(), points.iter().map(|p| p.1).sum::<f64>());
                let sxx = xs.iter().map(|x| x * x).sum::<f64>();
                let sxy = xs.iter().zip(points).map(|(x, p)| x * p.1).sum::<f64>();
                let df = (n * sxy - sx * sy) / (n * sxx - sx * sx);
                let f0 = (sy - df * sx) / n;
                let error: f64 = xs.iter().zip(points).map(|(x, p)| (f0 + df * x - p.1).powi(2)).sum();
                if error < best.0 {
                    best = (error, tc, tau);
                }
            }
        }
        (best.1, best.2)
    }

    #[test]
    fn a_flyover_is_placed_wrongly() {
        // An aircraft tone falling from about 110 to 84 Hz as it passes, closest at 30 s. The
        // attack fits a flyover curve to the measured pitch: when it was closest and how
        // spread out the fall is say where the microphone was relative to the flight path.
        let curve = |t: f64| 97.0 + 13.0 * (-(t - 30.0) / 4.0).tanh();
        let input = tone(curve, 60.0);
        let window = 12_000;
        let track = |out: &[i16]| -> Vec<(f64, f64)> {
            frequencies(out, window)
                .into_iter()
                .enumerate()
                .skip(1)
                .map(|(i, f)| ((i as f64 + 0.5) * window as f64 / f64::from(RATE), f))
                .filter(|(t, f)| *t < 58.0 && *f > 60.0)
                .collect()
        };
        // Unwarped, the fit finds the flight exactly: the measuring is not what is tested.
        let still =
            Profile { max_delay: 0.0, slow_speed: 0.0, slow_span: (1.0, 1.0), fast_speed: 0.0, fast_span: (1.0, 1.0) };
        let (tc, tau) = fit_flyover(&track(&run_seeded(still, &input, 480, [0; 32])));
        assert!((tc - 30.0).abs() <= 0.1 && (tau - 4.0).abs() <= 0.1, "unwarped: {tc} {tau}");
        // Warped, it places the flight wrongly, by a different amount each time.
        let (mut timing, mut spread) = (0.0, 0.0);
        let seeds = 12u8;
        for seed in 1..=seeds {
            let (tc, tau) = fit_flyover(&track(&run_seeded(RECORDING, &input, 480, [seed; 32])));
            timing += (tc - 30.0).abs();
            spread += (tau - 4.0).abs() / 4.0;
        }
        let (timing, spread) = (timing / f64::from(seeds), spread / f64::from(seeds));
        println!("closest approach off by {timing:.2} s, spread off by {:.0}% on average", spread * 100.0);
        assert!(timing > 0.5, "{timing}");
        assert!(spread > 0.15, "{spread}");
    }

    #[test]
    fn delay_never_passes_the_ceiling_and_length_is_kept() {
        for profile in [LIVE, RECORDING, VIDEO] {
            // A click every second: where it comes out says how much it was delayed.
            let mut input = vec![0i16; RATE as usize * 30];
            for second in 1..25 {
                input[second * RATE as usize] = 20_000;
            }
            let out = run(profile, &input, 333);
            assert!(out.len() >= input.len(), "nothing is lost at the end");
            let limit = (profile.max_delay * f64::from(RATE)) as usize + 4;
            for second in 1..25 {
                let at = second * RATE as usize;
                let end = (at + limit).min(out.len());
                let peak = (at..end).max_by_key(|&i| out[i].unsigned_abs()).unwrap();
                assert!(
                    out[peak].unsigned_abs() > 5_000,
                    "{profile:?}: the click at {second} s arrived within the delay"
                );
            }
        }
    }

    #[test]
    fn converts_the_sample_rate() {
        let input = tone(|_| 440.0, 5.0);
        let mut warper = Warper::new(VIDEO, 44_100, RATE).unwrap();
        let mut resampled: Vec<i16> = input.chunks(441).flat_map(|c| warper.process(c)).collect();
        resampled.extend(warper.finish());
        // Samples made 48,000 a second but declared as 44,100 stand for a lower tone.
        let expected = 440.0 * 44_100.0 / f64::from(RATE);
        let freqs = frequencies(&resampled, 4800);
        let average = freqs.iter().skip(2).take(30).sum::<f64>() / 30.0;
        assert!((average - expected).abs() < expected * 0.02, "{average} vs {expected}");
    }

    #[test]
    fn two_warpers_bend_differently() {
        let input = tone(|_| 300.0, 20.0);
        let a = frequencies(&run_seeded(RECORDING, &input, 960, [1; 32]), 9600);
        let b = frequencies(&run_seeded(RECORDING, &input, 960, [2; 32]), 9600);
        assert!(a.iter().zip(&b).any(|(x, y)| (x - y).abs() > 0.5));
    }
}
