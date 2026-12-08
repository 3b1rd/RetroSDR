use num_complex::Complex32;
use std::f32::consts::PI;

/// Demodulation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemodMode {
    /// Amplitude modulation, detected with an envelope detector.
    Am,
    /// Narrow-band FM with 2.5 kHz nominal deviation.
    Nfm,
    /// Wide-band FM with 75 kHz nominal deviation (broadcast FM).
    Wfm,
    /// Continuous wave: a carrier on the tuned frequency is heard as a 700 Hz tone.
    Cw,
    /// Upper sideband (simplified; see `Demodulator::demod_ssb`).
    Usb,
    /// Lower sideband (simplified; see `Demodulator::demod_ssb`).
    Lsb,
    /// Double sideband: the in-phase (I) component.
    Dsb,
    /// The in-phase (I) component, passed through without DC removal.
    Raw,
}

/// Turns complex baseband samples into a mono demodulated signal.
///
/// Processing happens at the input sample rate: the demodulator does not filter or decimate.
/// The caller is responsible for band-limiting and resampling the result for audio output, which
/// [`AudioChain`](crate::dsp::AudioChain) does. Used on its own, the sideband modes are the
/// simplified versions described on [`DemodMode`]; the chain selects the sideband itself.
/// The demodulator is stateful, so feed it consecutive blocks of one continuous stream.
pub struct Demodulator {
    mode: DemodMode,
    sample_rate: f32,
    // Last input sample, used by the FM discriminator.
    previous_sample: Option<Complex32>,
    // DC blocker pole, chosen so the corner frequency is about 20 Hz at any sample rate.
    dc_pole: f32,
    // DC blocker state: previous input and output values.
    previous_input: f32,
    previous_output: f32,
    // Phase of the beat-frequency oscillator in radians, kept in [0, 2*pi).
    bfo_phase: f32,
}

impl Demodulator {
    /// Creates a demodulator for a stream sampled at `sample_rate` hertz.
    pub fn new(mode: DemodMode, sample_rate: u32) -> Self {
        Self {
            mode,
            sample_rate: sample_rate as f32,
            previous_sample: None,
            dc_pole: (1.0 - 2.0 * PI * 20.0 / sample_rate.max(1) as f32).clamp(0.9, 0.99999),
            previous_input: 0.0,
            previous_output: 0.0,
            bfo_phase: 0.0,
        }
    }

    /// Returns the current mode.
    pub fn mode(&self) -> DemodMode {
        self.mode
    }

    /// Switches to `mode` and clears all internal state, so nothing carries over from the
    /// previous mode.
    pub fn set_mode(&mut self, mode: DemodMode) {
        self.mode = mode;
        self.reset();
    }

    /// Clears all internal state (FM history, DC blocker and oscillator phase).
    pub fn reset(&mut self) {
        self.previous_sample = None;
        self.previous_input = 0.0;
        self.previous_output = 0.0;
        self.bfo_phase = 0.0;
    }

    /// Demodulates `samples` and returns exactly one output value per input sample.
    pub fn process(&mut self, samples: &[Complex32]) -> Vec<f32> {
        let mut output = Vec::with_capacity(samples.len());

        for &sample in samples {
            let value = match self.mode {
                DemodMode::Am => self.demod_am(sample),
                DemodMode::Nfm => self.demod_fm(sample, 2_500.0),
                DemodMode::Wfm => self.demod_fm(sample, 75_000.0),
                DemodMode::Cw => self.demod_cw(sample),
                DemodMode::Usb => self.demod_ssb(sample, 1_000.0),
                DemodMode::Lsb => self.demod_ssb(sample, -1_000.0),
                DemodMode::Dsb => sample.re,
                DemodMode::Raw => sample.re,
            };

            // Raw output is passed through as-is; every other mode is DC-blocked.
            if self.mode == DemodMode::Raw {
                output.push(value);
            } else {
                output.push(self.remove_dc(value));
            }
        }

        output
    }

    /// Envelope detector: the magnitude of the complex sample.
    fn demod_am(&self, sample: Complex32) -> f32 {
        sample.norm()
    }

    /// Quadrature FM discriminator.
    ///
    /// `deviation` is the nominal peak frequency deviation in hertz; it maps to an output of
    /// +/-1.0 and the result is clamped to that range. The first sample after a reset has no
    /// predecessor and yields 0.0.
    fn demod_fm(&mut self, sample: Complex32, deviation: f32) -> f32 {
        let Some(previous) = self.previous_sample else {
            self.previous_sample = Some(sample);
            return 0.0;
        };

        self.previous_sample = Some(sample);

        // The argument of conj(previous) * sample is the phase advance between consecutive
        // samples, i.e. the instantaneous frequency in radians per sample.
        let product = previous.conj() * sample;
        let phase_delta = product.im.atan2(product.re);
        let scale = self.sample_rate / (2.0 * PI * deviation);

        (phase_delta * scale).clamp(-1.0, 1.0)
    }

    /// CW: mixes with a 700 Hz oscillator so a carrier is audible as a tone.
    fn demod_cw(&mut self, sample: Complex32) -> f32 {
        self.mix_to_audio(sample, 700.0)
    }

    /// Simplified SSB: shifts the spectrum by `offset` hertz and keeps the real part.
    ///
    /// There is no sideband filter, so the opposite sideband is not rejected.
    fn demod_ssb(&mut self, sample: Complex32, offset: f32) -> f32 {
        self.mix_to_audio(sample, offset)
    }

    /// Mixes `sample` with a complex oscillator at `frequency` hertz and returns the real part.
    ///
    /// The oscillator phase is carried across calls so the output is continuous.
    fn mix_to_audio(&mut self, sample: Complex32, frequency: f32) -> f32 {
        let oscillator = Complex32::from_polar(1.0, -self.bfo_phase);
        let mixed = sample * oscillator;

        self.bfo_phase += 2.0 * PI * frequency / self.sample_rate;
        // Wrap the phase so it stays small and keeps its floating-point precision.
        self.bfo_phase = self.bfo_phase.rem_euclid(2.0 * PI);

        mixed.re
    }

    /// First-order DC blocker: `y[n] = x[n] - x[n-1] + pole * y[n-1]`.
    ///
    /// The pole is derived from the sample rate, so the corner frequency is about 20 Hz whatever
    /// the rate. Tiny outputs are flushed to zero: after a loud signal the state decays towards
    /// zero and would otherwise end up in denormal numbers, which are very slow on many CPUs.
    fn remove_dc(&mut self, input: f32) -> f32 {
        let mut output = input - self.previous_input + self.dc_pole * self.previous_output;
        if output.abs() < 1e-20 {
            output = 0.0;
        }
        self.previous_input = input;
        self.previous_output = output;
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_modes_return_expected_length() {
        let modes = [
            DemodMode::Am,
            DemodMode::Nfm,
            DemodMode::Wfm,
            DemodMode::Cw,
            DemodMode::Usb,
            DemodMode::Lsb,
            DemodMode::Dsb,
            DemodMode::Raw,
        ];

        for mode in modes {
            let mut demod = Demodulator::new(mode, 1_024_000);
            let samples = vec![Complex32::new(0.5, 0.25); 128];
            assert_eq!(demod.process(&samples).len(), samples.len());
        }
    }

    #[test]
    fn mode_change_resets_demodulator() {
        let mut demod = Demodulator::new(DemodMode::Am, 1_024_000);
        demod.process(&[Complex32::new(1.0, 0.0)]);

        demod.set_mode(DemodMode::Usb);

        assert_eq!(demod.mode(), DemodMode::Usb);
        assert!(demod.previous_sample.is_none());
        assert_eq!(demod.bfo_phase, 0.0);
    }

    #[test]
    fn am_silence_produces_zero() {
        let mut demod = Demodulator::new(DemodMode::Am, 1_024_000);
        let samples = vec![Complex32::new(0.0, 0.0); 64];
        let output = demod.process(&samples);

        assert!(output.iter().all(|sample| sample.abs() < 1e-6));
    }

    #[test]
    fn cw_produces_finite_samples() {
        let mut demod = Demodulator::new(DemodMode::Cw, 1_024_000);
        let samples = vec![Complex32::new(1.0, 0.0); 256];
        let output = demod.process(&samples);

        assert!(output.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn ssb_modes_produce_finite_samples() {
        for mode in [DemodMode::Usb, DemodMode::Lsb] {
            let mut demod = Demodulator::new(mode, 1_024_000);
            let samples = vec![Complex32::new(0.5, 0.25); 256];
            let output = demod.process(&samples);

            assert!(output.iter().all(|sample| sample.is_finite()));
        }
    }

    #[test]
    fn dc_blocker_removes_an_offset_and_does_not_hit_denormals() {
        let mut demod = Demodulator::new(DemodMode::Dsb, 48_000);
        let samples = vec![Complex32::new(0.5, 0.0); 48_000];
        let output = demod.process(&samples);
        assert!(output[47_999].abs() < 0.01);

        // Silence after a signal decays to exactly zero instead of lingering as denormals.
        let silence = vec![Complex32::new(0.0, 0.0); 2_000_000];
        let tail = demod.process(&silence);
        assert!(tail.iter().all(|v| *v == 0.0 || v.is_normal()));
        assert_eq!(*tail.last().unwrap(), 0.0);
    }
}
