//! FIR filter design and streaming decimators.
//!
//! All filters are stateful and block-size independent: feeding a stream in one piece or in
//! many small pieces gives the same output.

use num_complex::Complex32;
use std::f64::consts::PI;

/// Stopband attenuation used by every filter designed here, in decibels.
const STOPBAND_DB: f64 = 60.0;

/// Zeroth-order modified Bessel function of the first kind, needed by the Kaiser window.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let quarter = x * x / 4.0;

    for k in 1..64 {
        term *= quarter / (k as f64 * k as f64);
        sum += term;

        if term < sum * 1e-12 {
            break;
        }
    }

    sum
}

/// Designs a linear-phase low-pass filter with a Kaiser window.
///
/// `pass` is the highest frequency that must pass and `stop` the lowest frequency that must be
/// rejected, both in hertz at a sample rate of `sample_rate`. The number of taps follows from the
/// width of the transition band and is always odd. The DC gain is exactly 1.
pub fn design_lowpass(pass: f32, stop: f32, sample_rate: f32) -> Vec<f32> {
    let sample_rate = sample_rate as f64;
    // Keep the edges inside the valid range, so a bad combination cannot produce a bogus filter.
    let nyquist = sample_rate / 2.0;
    let stop = (stop as f64).clamp(2.0, nyquist * 0.999);
    let pass = (pass as f64).clamp(1.0, stop * 0.95);

    let transition = (stop - pass) / sample_rate;
    let length = (((STOPBAND_DB - 7.95) / (14.36 * transition)).ceil() as usize + 1)
        .clamp(7, 2047)
        | 1;

    let beta = 0.1102 * (STOPBAND_DB - 8.7);
    let cutoff = (pass + stop) / 2.0 / sample_rate;
    let middle = (length - 1) as f64 / 2.0;
    let denominator = bessel_i0(beta);

    let mut taps: Vec<f64> = (0..length)
        .map(|index| {
            let offset = index as f64 - middle;
            let sinc = if offset == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * PI * cutoff * offset).sin() / (PI * offset)
            };
            let ratio = offset / middle;
            let window = bessel_i0(beta * (1.0 - ratio * ratio).max(0.0).sqrt()) / denominator;

            sinc * window
        })
        .collect();

    let sum: f64 = taps.iter().sum();
    taps.iter_mut().for_each(|tap| *tap /= sum);
    taps.into_iter().map(|tap| tap as f32).collect()
}

/// Splits a decimation factor into stages that are cheap to filter.
///
/// The stages multiply up to `factor`. Small stages keep each filter short, and the work of the
/// first stage, which runs at the full input rate, stays low. A factor of 1 gives no stages.
pub fn stage_factors(factor: usize) -> Vec<usize> {
    let mut remaining = factor.max(1);
    let mut stages = Vec::new();

    while remaining > 1 {
        // The largest divisor up to 10, or the whole remainder when it has none (a prime).
        let stage = (2..=10)
            .rev()
            .find(|candidate| remaining % candidate == 0)
            .unwrap_or(remaining);

        stages.push(stage);
        remaining /= stage;
    }

    stages
}

/// A FIR low-pass filter followed by decimation, for complex samples.
pub struct FirDecimator {
    taps: Vec<f32>,
    factor: usize,
    // The last `taps.len() - 1` input samples of the previous block.
    history: Vec<Complex32>,
    // Index, in `history` followed by the next block, of the newest sample of the next output.
    next: usize,
    work: Vec<Complex32>,
}

impl FirDecimator {
    /// Creates a decimator that keeps every `factor`-th output of the filter `taps`.
    pub fn new(taps: Vec<f32>, factor: usize) -> Self {
        let length = taps.len().max(1);

        Self {
            history: vec![Complex32::new(0.0, 0.0); length - 1],
            next: length - 1,
            taps,
            factor: factor.max(1),
            work: Vec::new(),
        }
    }

    /// Clears the filter memory.
    pub fn reset(&mut self) {
        self.history.fill(Complex32::new(0.0, 0.0));
        self.next = self.taps.len().max(1) - 1;
    }

    /// Filters `input` and appends the decimated result to `output`.
    pub fn process(&mut self, input: &[Complex32], output: &mut Vec<Complex32>) {
        let length = self.taps.len();
        if length == 0 {
            return;
        }

        self.work.clear();
        self.work.extend_from_slice(&self.history);
        self.work.extend_from_slice(input);

        let mut position = self.next;

        while position < self.work.len() {
            let window = &self.work[position + 1 - length..=position];
            let mut re = 0.0f32;
            let mut im = 0.0f32;

            for (tap, sample) in self.taps.iter().zip(window.iter().rev()) {
                re += tap * sample.re;
                im += tap * sample.im;
            }

            output.push(Complex32::new(re, im));
            position += self.factor;
        }

        let keep_from = self.work.len() - (length - 1);
        self.history.clear();
        self.history.extend_from_slice(&self.work[keep_from..]);
        self.next = position - keep_from;
    }
}

/// A FIR low-pass filter followed by decimation, for real samples.
pub struct RealDecimator {
    taps: Vec<f32>,
    factor: usize,
    history: Vec<f32>,
    next: usize,
    work: Vec<f32>,
}

impl RealDecimator {
    /// Creates a decimator that keeps every `factor`-th output of the filter `taps`.
    pub fn new(taps: Vec<f32>, factor: usize) -> Self {
        let length = taps.len().max(1);

        Self {
            history: vec![0.0; length - 1],
            next: length - 1,
            taps,
            factor: factor.max(1),
            work: Vec::new(),
        }
    }

    /// Clears the filter memory.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.next = self.taps.len().max(1) - 1;
    }

    /// Filters `input` and appends the decimated result to `output`.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let length = self.taps.len();
        if length == 0 {
            return;
        }

        self.work.clear();
        self.work.extend_from_slice(&self.history);
        self.work.extend_from_slice(input);

        let mut position = self.next;

        while position < self.work.len() {
            let window = &self.work[position + 1 - length..=position];
            let sum: f32 = self
                .taps
                .iter()
                .zip(window.iter().rev())
                .map(|(tap, sample)| tap * sample)
                .sum();

            output.push(sum);
            position += self.factor;
        }

        let keep_from = self.work.len() - (length - 1);
        self.history.clear();
        self.history.extend_from_slice(&self.work[keep_from..]);
        self.next = position - keep_from;
    }
}

/// A complex oscillator that shifts the spectrum of a stream by a fixed frequency.
pub struct Mixer {
    // Phase advance per sample in radians.
    step: f64,
    phase: f64,
}

impl Mixer {
    /// Creates a mixer that shifts the spectrum up by `frequency` hertz (down if negative) at
    /// `sample_rate`.
    pub fn new(frequency: f32, sample_rate: f32) -> Self {
        Self {
            step: 2.0 * PI * frequency as f64 / sample_rate as f64,
            phase: 0.0,
        }
    }

    /// Resets the oscillator phase.
    pub fn reset(&mut self) {
        self.phase = 0.0;
    }

    /// Mixes `samples` in place. The phase carries over between calls.
    pub fn process(&mut self, samples: &mut [Complex32]) {
        for sample in samples {
            let oscillator = Complex32::new(self.phase.cos() as f32, self.phase.sin() as f32);
            *sample *= oscillator;

            self.phase += self.step;
            // Wrapping keeps the phase small, so it keeps its precision.
            if self.phase > PI {
                self.phase -= 2.0 * PI;
            } else if self.phase < -PI {
                self.phase += 2.0 * PI;
            }
        }
    }
}

/// A first-order low-pass filter that undoes the pre-emphasis of FM broadcasts.
///
/// Transmitters boost the high frequencies of the audio before modulation, to lift them above
/// the noise of the receiver. The receiver has to cut them again, or the audio sounds harsh and
/// thin. The time constant is 50 microseconds in Europe and most of the world, and 75
/// microseconds in the Americas and South Korea.
pub struct Deemphasis {
    alpha: f32,
    state: f32,
}

impl Deemphasis {
    /// Creates the filter for audio at `sample_rate` hertz and a time constant in microseconds.
    pub fn new(time_constant_us: f32, sample_rate: f32) -> Self {
        let tau = (time_constant_us.max(1.0) * 1e-6) as f64;
        let alpha = 1.0 - (-1.0 / (sample_rate.max(1.0) as f64 * tau)).exp();

        Self {
            alpha: alpha as f32,
            state: 0.0,
        }
    }

    /// Clears the filter memory.
    pub fn reset(&mut self) {
        self.state = 0.0;
    }

    /// Filters `samples` in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            self.state += self.alpha * (*sample - self.state);

            // Avoid denormal numbers when the audio falls silent.
            if self.state.abs() < 1e-20 {
                self.state = 0.0;
            }

            *sample = self.state;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frequency: f32, rate: f32, count: usize) -> Vec<Complex32> {
        (0..count)
            .map(|n| {
                let phase = 2.0 * std::f32::consts::PI * frequency * n as f32 / rate;
                Complex32::from_polar(1.0, phase)
            })
            .collect()
    }

    fn power(samples: &[Complex32]) -> f32 {
        samples.iter().map(|s| s.norm_sqr()).sum::<f32>() / samples.len() as f32
    }

    #[test]
    fn lowpass_has_unity_dc_gain_and_odd_length() {
        let taps = design_lowpass(5_000.0, 8_000.0, 48_000.0);

        assert_eq!(taps.len() % 2, 1);
        assert!((taps.iter().sum::<f32>() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn stage_factors_multiply_back() {
        for factor in [1, 2, 4, 9, 20, 21, 25, 42, 50, 97] {
            let product: usize = stage_factors(factor).iter().product();
            assert_eq!(product, factor);
        }
        assert!(stage_factors(1).is_empty());
    }

    #[test]
    fn decimator_passes_in_band_and_rejects_out_of_band() {
        let rate = 480_000.0;
        let taps = design_lowpass(5_000.0, 40_000.0, rate);

        let mut pass = FirDecimator::new(taps.clone(), 8);
        let mut stop = FirDecimator::new(taps, 8);
        let mut passed = Vec::new();
        let mut stopped = Vec::new();

        pass.process(&tone(2_000.0, rate, 48_000), &mut passed);
        stop.process(&tone(100_000.0, rate, 48_000), &mut stopped);

        assert!((power(&passed[200..]) - 1.0).abs() < 0.02);
        assert!(power(&stopped[200..]) < 1e-5);
    }

    #[test]
    fn decimator_is_independent_of_block_size() {
        let taps = design_lowpass(3_000.0, 9_000.0, 96_000.0);
        let input = tone(1_500.0, 96_000.0, 5_000);

        let mut whole = FirDecimator::new(taps.clone(), 6);
        let mut expected = Vec::new();
        whole.process(&input, &mut expected);

        let mut split = FirDecimator::new(taps, 6);
        let mut actual = Vec::new();
        for chunk in input.chunks(37) {
            split.process(chunk, &mut actual);
        }

        assert_eq!(expected.len(), actual.len());
        for (a, b) in expected.iter().zip(&actual) {
            assert!((a - b).norm() < 1e-5);
        }
    }

    #[test]
    fn real_decimator_is_independent_of_block_size() {
        let taps = design_lowpass(3_000.0, 9_000.0, 96_000.0);
        let input: Vec<f32> = (0..4_000).map(|n| (n as f32 * 0.05).sin()).collect();

        let mut whole = RealDecimator::new(taps.clone(), 4);
        let mut expected = Vec::new();
        whole.process(&input, &mut expected);

        let mut split = RealDecimator::new(taps, 4);
        let mut actual = Vec::new();
        for chunk in input.chunks(53) {
            split.process(chunk, &mut actual);
        }

        assert_eq!(expected.len(), actual.len());
        for (a, b) in expected.iter().zip(&actual) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn mixer_shifts_a_tone() {
        let rate = 48_000.0;
        let mut samples = tone(1_000.0, rate, 4_800);
        Mixer::new(-1_000.0, rate).process(&mut samples);

        // A tone shifted onto DC is constant.
        assert!(samples.iter().all(|s| (s - samples[0]).norm() < 1e-3));
    }

    #[test]
    fn deemphasis_keeps_low_frequencies_and_cuts_high_ones() {
        let rate = 48_000.0;
        let gain = |frequency: f32| {
            let mut filter = Deemphasis::new(50.0, rate);
            let mut samples: Vec<f32> = (0..48_000)
                .map(|n| (2.0 * std::f32::consts::PI * frequency * n as f32 / rate).sin())
                .collect();
            filter.process(&mut samples);
            samples[24_000..].iter().fold(0.0f32, |m, v| m.max(v.abs()))
        };

        // The corner of a 50 us filter is at 3.18 kHz, where the gain is -3 dB.
        assert!(gain(100.0) > 0.99);
        assert!((gain(3_183.0) - 0.707).abs() < 0.03);
        assert!(gain(12_000.0) < 0.3);
    }
}
