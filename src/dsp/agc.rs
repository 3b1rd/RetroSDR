//! Automatic gain control for the receive chain.

use num_complex::Complex32;

/// The gain is never raised by more than this factor (60 dB), so an empty channel is not
/// amplified without limit.
const MAX_GAIN: f32 = 1000.0;

/// Time constants and target level of the gain control for one mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgcPlan {
    /// Amplitude the signal is brought to. Full scale is 1.0.
    pub target: f32,
    /// How fast the gain is lowered when the signal gets louder, in seconds.
    pub attack: f32,
    /// How fast the gain is raised when the signal gets weaker, in seconds.
    pub decay: f32,
}

/// Gain control on the complex baseband signal.
///
/// It follows the envelope of the signal with a fast attack and a slow decay and scales the
/// signal so that the envelope stays at the target level. Because it works on the channel after
/// filtering, strong neighbours do not move the gain. Weak and strong stations then come out at
/// the same loudness, and the volume setting does not need to chase them.
pub struct Agc {
    plan: AgcPlan,
    attack: f32,
    decay: f32,
    envelope: f32,
    primed: bool,
}

/// Smoothing coefficient of a one-pole filter with the time constant `seconds`.
fn coefficient(seconds: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (seconds.max(1e-6) * sample_rate.max(1.0))).exp()
}

impl Agc {
    /// Creates a gain control for a stream at `sample_rate` hertz.
    pub fn new(plan: AgcPlan, sample_rate: f32) -> Self {
        Self {
            plan,
            attack: coefficient(plan.attack, sample_rate),
            decay: coefficient(plan.decay, sample_rate),
            envelope: 0.0,
            primed: false,
        }
    }

    /// Forgets the level of the signal. The next sample sets the gain again.
    pub fn reset(&mut self) {
        self.envelope = 0.0;
        self.primed = false;
    }

    /// Applies the gain control to `samples` in place.
    pub fn process(&mut self, samples: &mut [Complex32]) {
        for sample in samples {
            let magnitude = sample.norm();

            if self.primed {
                let coefficient = if magnitude > self.envelope {
                    self.attack
                } else {
                    self.decay
                };
                self.envelope += coefficient * (magnitude - self.envelope);
            } else {
                // Start from the first sample, instead of climbing up from zero.
                self.envelope = magnitude;
                self.primed = true;
            }

            // A decaying envelope would end up in denormal numbers, which are slow.
            if self.envelope < 1e-20 {
                self.envelope = 0.0;
            }

            let gain = (self.plan.target / self.envelope.max(1e-9)).min(MAX_GAIN);
            *sample *= gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: AgcPlan = AgcPlan {
        target: 0.5,
        attack: 0.005,
        decay: 0.2,
    };

    fn carrier(amplitude: f32, count: usize) -> Vec<Complex32> {
        vec![Complex32::new(amplitude, 0.0); count]
    }

    #[test]
    fn weak_and_strong_signals_end_up_at_the_target() {
        for amplitude in [0.002, 0.05, 0.9] {
            let mut agc = Agc::new(PLAN, 48_000.0);
            let mut samples = carrier(amplitude, 48_000);
            agc.process(&mut samples);

            let level = samples.last().unwrap().norm();
            assert!((level - 0.5).abs() < 0.01, "{amplitude}: {level}");
        }
    }

    #[test]
    fn gain_comes_down_quickly_after_a_loud_burst() {
        let mut agc = Agc::new(PLAN, 48_000.0);
        let mut quiet = carrier(0.05, 48_000);
        agc.process(&mut quiet);

        let mut loud = carrier(0.5, 2_400);
        agc.process(&mut loud);

        // 50 ms later, ten attack time constants, the burst is back near the target.
        assert!(loud.last().unwrap().norm() < 0.6);
    }

    #[test]
    fn gain_is_limited_on_an_empty_channel() {
        let mut agc = Agc::new(PLAN, 48_000.0);
        let mut samples = carrier(1e-6, 4_800);
        agc.process(&mut samples);

        assert!(samples.last().unwrap().norm() <= 1e-6 * MAX_GAIN * 1.01);
    }

    #[test]
    fn silence_does_not_produce_invalid_numbers() {
        let mut agc = Agc::new(PLAN, 48_000.0);
        let mut samples = carrier(0.0, 100_000);
        agc.process(&mut samples);

        assert!(samples.iter().all(|s| s.re.is_finite() && s.im.is_finite()));
    }
}
