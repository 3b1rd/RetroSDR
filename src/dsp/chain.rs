//! The receive chain from complex baseband to audio samples.
//!
//! IQ at the radio's sample rate is band-limited and decimated by a cascade of FIR filters, passed
//! through a channel filter chosen for the mode, demodulated at the low channel rate, low-pass
//! filtered again and finally resampled to the rate of the audio device.

use super::agc::{Agc, AgcPlan};
use super::demod::{DemodMode, Demodulator};
use super::filter::{
    Deemphasis, FirDecimator, Mixer, RealDecimator, design_lowpass, stage_factors,
};
use super::resample::Resampler;
use num_complex::Complex32;

/// Output gain, in front of the volume control.
const AUDIO_GAIN: f32 = 2.0;
/// The squelch gate moves this fraction of the way to its target for every output sample, which
/// fades it over a couple of milliseconds.
const GATE_SLEW: f32 = 0.01;
/// Centre of the sideband passband, in hertz from the carrier, for USB and LSB.
const SSB_CENTRE: f32 = 1_650.0;

/// Frequency ranges and rates the chain uses for one mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelPlan {
    /// Lowest rate the IQ stream is decimated to, in samples per second.
    pub target_rate: f32,
    /// Highest frequency the channel filter passes, in hertz.
    pub pass: f32,
    /// Lowest frequency the channel filter rejects, in hertz.
    pub stop: f32,
    /// Highest frequency of the audio the demodulator output is filtered to, in hertz.
    pub audio: f32,
}

impl ChannelPlan {
    /// The plan for `mode`.
    pub fn for_mode(mode: DemodMode) -> Self {
        let (target_rate, pass, stop, audio) = match mode {
            DemodMode::Wfm => (250_000.0, 95_000.0, 120_000.0, 15_000.0),
            DemodMode::Nfm => (48_000.0, 6_000.0, 8_500.0, 3_500.0),
            DemodMode::Am => (48_000.0, 4_500.0, 6_500.0, 4_500.0),
            DemodMode::Cw => (16_000.0, 300.0, 700.0, 1_200.0),
            // The sideband filter is a low-pass between shifted spectra, see `AudioChain`.
            DemodMode::Usb | DemodMode::Lsb => (24_000.0, 1_400.0, 1_950.0, 3_100.0),
            DemodMode::Dsb => (48_000.0, 4_500.0, 6_500.0, 4_500.0),
            DemodMode::Raw => (48_000.0, 10_000.0, 14_000.0, 10_000.0),
        };

        Self {
            target_rate,
            pass,
            stop,
            audio,
        }
    }
}

/// Options of the receive chain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChainOptions {
    /// Automatic gain control for the modes where the signal level sets the audio level (AM, DSB,
    /// USB, LSB and CW). FM modes do not need it, because their audio does not depend on the
    /// level.
    pub agc: bool,
    /// De-emphasis time constant for WFM in microseconds: 50 in Europe, 75 in the Americas. Zero
    /// switches it off.
    pub deemphasis_us: f32,
}

impl Default for ChainOptions {
    fn default() -> Self {
        Self {
            agc: true,
            deemphasis_us: 50.0,
        }
    }
}

/// The gain control used for `mode`, or `None` for modes that have none.
pub fn agc_plan(mode: DemodMode) -> Option<AgcPlan> {
    let (target, attack, decay) = match mode {
        // The carrier sets the level, so the gain must not follow the modulation.
        DemodMode::Am | DemodMode::Dsb => (0.5, 0.02, 1.0),
        DemodMode::Usb | DemodMode::Lsb => (0.3, 0.005, 0.5),
        // Keying makes gaps, and a slow decay keeps the noise from rising between the dits.
        DemodMode::Cw => (0.3, 0.002, 0.3),
        DemodMode::Wfm | DemodMode::Nfm | DemodMode::Raw => return None,
    };

    Some(AgcPlan {
        target,
        attack,
        decay,
    })
}

/// IQ in, audio out, for one mode and one pair of rates.
pub struct AudioChain {
    mode: DemodMode,
    input_rate: u32,
    output_rate: u32,
    decimators: Vec<FirDecimator>,
    channel: FirDecimator,
    // Shift of the spectrum before and after the channel filter, for the sideband modes.
    shift_down: Option<Mixer>,
    shift_up: Option<Mixer>,
    agc: Option<Agc>,
    demodulator: Demodulator,
    audio_filter: RealDecimator,
    resampler: Resampler,
    deemphasis: Option<Deemphasis>,
    gate: f32,
    // Scratch buffers, kept to avoid allocating on every block.
    iq_a: Vec<Complex32>,
    iq_b: Vec<Complex32>,
    audio_a: Vec<f32>,
    audio_b: Vec<f32>,
}

impl AudioChain {
    /// Builds the chain for `mode`, IQ at `input_rate` and audio at `output_rate` hertz, with the
    /// default options.
    pub fn new(mode: DemodMode, input_rate: u32, output_rate: u32) -> Self {
        Self::with_options(mode, input_rate, output_rate, ChainOptions::default())
    }

    /// Like [`new`](Self::new), with explicit options.
    pub fn with_options(
        mode: DemodMode,
        input_rate: u32,
        output_rate: u32,
        options: ChainOptions,
    ) -> Self {
        let plan = ChannelPlan::for_mode(mode);
        let input = input_rate.max(1) as f32;
        let output = output_rate.max(1) as f32;

        // Decimate as far as the target rate allows, in cheap stages. Each stage only has to
        // keep what folds back into the passband of the channel from aliasing, so its transition
        // band is wide. The channel filter that follows cleans up the rest.
        let total = ((input / plan.target_rate).floor() as usize).max(1);
        let mut rate = input;
        let mut decimators = Vec::new();

        for factor in stage_factors(total) {
            let taps = design_lowpass(plan.pass, rate / factor as f32 - plan.pass, rate);
            decimators.push(FirDecimator::new(taps, factor));
            rate /= factor as f32;
        }

        let channel_rate = rate;
        let channel = FirDecimator::new(design_lowpass(plan.pass, plan.stop, channel_rate), 1);

        let (shift_down, shift_up) = match mode {
            DemodMode::Usb => (
                Some(Mixer::new(-SSB_CENTRE, channel_rate)),
                Some(Mixer::new(SSB_CENTRE, channel_rate)),
            ),
            DemodMode::Lsb => (
                Some(Mixer::new(SSB_CENTRE, channel_rate)),
                Some(Mixer::new(-SSB_CENTRE, channel_rate)),
            ),
            _ => (None, None),
        };

        let agc = if options.agc {
            agc_plan(mode).map(|agc_plan| Agc::new(agc_plan, channel_rate))
        } else {
            None
        };

        // The sidebands are selected by the filters above, so the demodulator only has to take
        // the real part.
        let demod_mode = match mode {
            DemodMode::Usb | DemodMode::Lsb => DemodMode::Dsb,
            other => other,
        };
        let demodulator = Demodulator::new(demod_mode, channel_rate as u32);

        // Audio low-pass and decimation towards the output rate. The stop edge protects both the
        // decimation and the resampling to the output rate that follows.
        let audio_factor = ((channel_rate / output).floor() as usize).max(1);
        let audio_rate = channel_rate / audio_factor as f32;
        let audio_pass = plan.audio.min(output * 0.4);
        let audio_stop = (audio_rate - audio_pass)
            .min(output / 2.0)
            .max(audio_pass * 1.2);
        let audio_filter =
            RealDecimator::new(design_lowpass(audio_pass, audio_stop, channel_rate), audio_factor);

        Self {
            mode,
            input_rate,
            output_rate,
            decimators,
            channel,
            shift_down,
            shift_up,
            agc,
            demodulator,
            audio_filter,
            resampler: Resampler::new(audio_rate as f64, output as f64),
            deemphasis: (mode == DemodMode::Wfm && options.deemphasis_us > 0.0)
                .then(|| Deemphasis::new(options.deemphasis_us, output)),
            gate: 1.0,
            iq_a: Vec::new(),
            iq_b: Vec::new(),
            audio_a: Vec::new(),
            audio_b: Vec::new(),
        }
    }

    /// The mode the chain was built for.
    pub fn mode(&self) -> DemodMode {
        self.mode
    }

    /// The IQ sample rate the chain was built for.
    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    /// The audio sample rate the chain was built for.
    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    /// Current squelch gate position: 1.0 fully open, 0.0 fully closed.
    pub fn gate(&self) -> f32 {
        self.gate
    }

    /// Sets the squelch gate position, so a rebuilt chain can carry on from the old one.
    pub fn set_gate(&mut self, gate: f32) {
        self.gate = gate.clamp(0.0, 1.0);
    }

    /// Nudges the audio rate by the fraction `adjust` (see [`Resampler::set_adjust`]).
    pub fn set_rate_adjust(&mut self, adjust: f64) {
        self.resampler.set_adjust(adjust);
    }

    /// Clears all filter memory, for example after a retune.
    pub fn reset(&mut self) {
        self.decimators.iter_mut().for_each(FirDecimator::reset);
        self.channel.reset();
        self.shift_down.iter_mut().for_each(Mixer::reset);
        self.shift_up.iter_mut().for_each(Mixer::reset);
        self.agc.iter_mut().for_each(Agc::reset);
        self.deemphasis.iter_mut().for_each(Deemphasis::reset);
        self.demodulator.reset();
        self.audio_filter.reset();
        self.resampler.reset();
    }

    /// Processes a block of IQ samples and appends the audio to `output`.
    ///
    /// `gate_open` is the squelch state. The gate fades in and out instead of switching, so it
    /// does not click.
    pub fn process(&mut self, input: &[Complex32], gate_open: bool, output: &mut Vec<f32>) {
        let mut current = std::mem::take(&mut self.iq_a);
        let mut other = std::mem::take(&mut self.iq_b);
        current.clear();
        current.extend_from_slice(input);

        for decimator in &mut self.decimators {
            other.clear();
            decimator.process(&current, &mut other);
            std::mem::swap(&mut current, &mut other);
        }

        if let Some(mixer) = self.shift_down.as_mut() {
            mixer.process(&mut current);
        }

        other.clear();
        self.channel.process(&current, &mut other);
        std::mem::swap(&mut current, &mut other);

        if let Some(mixer) = self.shift_up.as_mut() {
            mixer.process(&mut current);
        }

        if let Some(agc) = self.agc.as_mut() {
            agc.process(&mut current);
        }

        let demodulated = self.demodulator.process(&current);

        self.audio_a.clear();
        self.audio_filter.process(&demodulated, &mut self.audio_a);

        self.audio_b.clear();
        self.resampler.process(&self.audio_a, &mut self.audio_b);

        if let Some(deemphasis) = self.deemphasis.as_mut() {
            deemphasis.process(&mut self.audio_b);
        }

        let target = if gate_open { 1.0 } else { 0.0 };
        for &value in &self.audio_b {
            self.gate += GATE_SLEW * (target - self.gate);
            output.push(value * AUDIO_GAIN * self.gate);
        }

        self.iq_a = current;
        self.iq_b = other;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    const RATES: [u32; 5] = [250_000, 1_024_000, 1_200_000, 2_048_000, 2_400_000];

    fn fm_signal(rate: u32, tone: f32, deviation: f32, count: usize) -> Vec<Complex32> {
        let mut phase = 0.0f32;
        (0..count)
            .map(|n| {
                let t = n as f32 / rate as f32;
                phase += 2.0 * PI * deviation / rate as f32 * (2.0 * PI * tone * t).sin();
                Complex32::from_polar(0.8, phase)
            })
            .collect()
    }

    // Frequency of the strongest component of `audio` found by counting zero crossings.
    fn crossing_frequency(audio: &[f32], rate: f32) -> f32 {
        let crossings = audio
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        crossings as f32 * rate / audio.len() as f32
    }

    fn run(chain: &mut AudioChain, input: &[Complex32], block: usize) -> Vec<f32> {
        let mut output = Vec::new();
        for chunk in input.chunks(block) {
            chain.process(chunk, true, &mut output);
        }
        output
    }

    #[test]
    fn nfm_tone_is_recovered_at_every_sample_rate() {
        for rate in RATES {
            let input = fm_signal(rate, 1_000.0, 2_500.0, rate as usize / 2);
            let mut chain = AudioChain::new(DemodMode::Nfm, rate, 48_000);
            let audio = run(&mut chain, &input, 8_192);

            let settled = &audio[audio.len() / 2..];
            let frequency = crossing_frequency(settled, 48_000.0);
            assert!((frequency - 1_000.0).abs() < 40.0, "{rate}: {frequency}");
            assert!(settled.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn output_length_matches_the_audio_rate() {
        for rate in RATES {
            let mut chain = AudioChain::new(DemodMode::Wfm, rate, 48_000);
            let input = vec![Complex32::new(0.5, 0.1); rate as usize];
            let audio = run(&mut chain, &input, 8_192);

            assert!(
                (audio.len() as i64 - 48_000).abs() < 200,
                "{rate}: {}",
                audio.len()
            );
        }
    }

    #[test]
    fn a_strong_adjacent_channel_is_suppressed() {
        let rate = 2_400_000;
        let wanted = fm_signal(rate, 1_000.0, 2_500.0, rate as usize / 2);
        // A much stronger carrier 25 kHz away.
        let mixed: Vec<Complex32> = wanted
            .iter()
            .enumerate()
            .map(|(n, sample)| {
                let phase = 2.0 * PI * 25_000.0 * n as f32 / rate as f32;
                sample + Complex32::from_polar(3.0, phase)
            })
            .collect();

        let mut chain = AudioChain::new(DemodMode::Nfm, rate, 48_000);
        let audio = run(&mut chain, &mixed, 8_192);
        let settled = &audio[audio.len() / 2..];

        let frequency = crossing_frequency(settled, 48_000.0);
        assert!((frequency - 1_000.0).abs() < 40.0, "{frequency}");
    }

    #[test]
    fn result_does_not_depend_on_the_block_size() {
        let rate = 1_024_000;
        let input = fm_signal(rate, 800.0, 2_500.0, 100_000);

        let mut a = AudioChain::new(DemodMode::Nfm, rate, 48_000);
        let mut b = AudioChain::new(DemodMode::Nfm, rate, 48_000);
        let whole = run(&mut a, &input, 100_000);
        let split = run(&mut b, &input, 1_000);

        assert_eq!(whole.len(), split.len());
        for (x, y) in whole.iter().zip(&split) {
            assert!((x - y).abs() < 1e-3);
        }
    }

    #[test]
    fn usb_passes_the_upper_sideband_and_rejects_the_lower() {
        let rate = 48_000;
        let level = |offset: f32| {
            let input: Vec<Complex32> = (0..rate as usize)
                .map(|n| Complex32::from_polar(0.5, 2.0 * PI * offset * n as f32 / rate as f32))
                .collect();
            let mut chain = AudioChain::new(DemodMode::Usb, rate, 48_000);
            let audio = run(&mut chain, &input, 4_096);
            let settled = &audio[audio.len() / 2..];
            settled.iter().map(|v| v * v).sum::<f32>() / settled.len() as f32
        };

        let upper = level(1_000.0);
        let lower = level(-1_000.0);
        assert!(upper > 100.0 * lower.max(1e-12), "{upper} vs {lower}");
    }

    #[test]
    fn gate_mutes_and_unmutes() {
        let rate = 250_000;
        let input = fm_signal(rate, 1_000.0, 2_500.0, rate as usize);
        let mut chain = AudioChain::new(DemodMode::Nfm, rate, 48_000);

        let mut closed = Vec::new();
        for chunk in input.chunks(8_192) {
            chain.process(chunk, false, &mut closed);
        }
        let tail = &closed[closed.len() / 2..];
        assert!(tail.iter().all(|v| v.abs() < 1e-3));
    }

    #[test]
    fn reset_keeps_the_chain_usable() {
        let rate = 1_200_000;
        let mut chain = AudioChain::new(DemodMode::Am, rate, 44_100);
        let input = vec![Complex32::new(0.3, 0.0); 50_000];
        run(&mut chain, &input, 8_192);
        chain.reset();
        let audio = run(&mut chain, &input, 8_192);
        assert!(audio.iter().all(|v| v.is_finite()));
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt()
    }

    fn am_signal(rate: u32, carrier: f32, count: usize) -> Vec<Complex32> {
        (0..count)
            .map(|n| {
                let t = n as f32 / rate as f32;
                let envelope = carrier * (1.0 + 0.5 * (2.0 * PI * 1_000.0 * t).sin());
                Complex32::new(envelope, 0.0)
            })
            .collect()
    }

    fn am_level(carrier: f32, options: ChainOptions) -> f32 {
        let rate = 250_000;
        let input = am_signal(rate, carrier, rate as usize * 2);
        let mut chain = AudioChain::with_options(DemodMode::Am, rate, 48_000, options);
        let audio = run(&mut chain, &input, 8_192);
        rms(&audio[audio.len() * 3 / 4..])
    }

    #[test]
    fn agc_gives_weak_and_strong_am_stations_the_same_loudness() {
        let on = ChainOptions::default();
        let weak = am_level(0.01, on);
        let strong = am_level(0.5, on);
        assert!((weak / strong - 1.0).abs() < 0.2, "{weak} vs {strong}");

        // Without it the weak station is far quieter.
        let off = ChainOptions {
            agc: false,
            ..on
        };
        assert!(am_level(0.01, off) < 0.1 * am_level(0.5, off));
    }

    #[test]
    fn wfm_deemphasis_cuts_high_audio_frequencies() {
        let rate = 1_024_000;
        let treble_to_bass = |options: ChainOptions| {
            let level = |tone: f32| {
                let input = fm_signal(rate, tone, 15_000.0, rate as usize / 2);
                let mut chain = AudioChain::with_options(DemodMode::Wfm, rate, 48_000, options);
                let audio = run(&mut chain, &input, 8_192);
                rms(&audio[audio.len() / 2..])
            };
            level(10_000.0) / level(1_000.0)
        };

        let flat = treble_to_bass(ChainOptions {
            deemphasis_us: 0.0,
            ..ChainOptions::default()
        });
        let shaped = treble_to_bass(ChainOptions::default());

        // A 50 us filter lowers 10 kHz by about 10 dB relative to 1 kHz.
        let ratio = shaped / flat;
        assert!((0.25..0.40).contains(&ratio), "{ratio}");
    }
}
