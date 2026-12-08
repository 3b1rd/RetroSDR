//! Streaming resampler for audio.

/// Converts a stream from one sample rate to another with cubic (Catmull-Rom) interpolation.
///
/// The input must already be band-limited to below half of the output rate, otherwise the
/// frequencies above it alias. The conversion ratio can be nudged slightly while running
/// ([`set_adjust`](Self::set_adjust)), which is how the audio queue level is kept steady.
pub struct Resampler {
    // Input samples per output sample at the nominal ratio.
    step: f64,
    adjust: f64,
    // Position of the next output in `buffer`, in input samples.
    position: f64,
    buffer: Vec<f32>,
}

impl Resampler {
    /// Creates a resampler from `input_rate` to `output_rate`, both in hertz.
    pub fn new(input_rate: f64, output_rate: f64) -> Self {
        Self {
            step: input_rate / output_rate,
            adjust: 0.0,
            position: 1.0,
            buffer: vec![0.0],
        }
    }

    /// Clears the interpolation memory.
    pub fn reset(&mut self) {
        self.position = 1.0;
        self.buffer.clear();
        self.buffer.push(0.0);
    }

    /// Changes the step by the fraction `adjust`, limited to +/-2 %. A positive value consumes
    /// the input faster and so produces fewer output samples.
    pub fn set_adjust(&mut self, adjust: f64) {
        self.adjust = adjust.clamp(-0.02, 0.02);
    }

    /// Resamples `input` and appends the result to `output`.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        self.buffer.extend_from_slice(input);
        let step = self.step * (1.0 + self.adjust);

        // An output at position p needs the samples at floor(p) - 1 ..= floor(p) + 2.
        while (self.position as usize) + 2 < self.buffer.len() {
            let index = self.position as usize;
            let t = (self.position - index as f64) as f32;

            let p0 = self.buffer[index - 1];
            let p1 = self.buffer[index];
            let p2 = self.buffer[index + 1];
            let p3 = self.buffer[index + 2];

            let value = p1
                + 0.5
                    * t
                    * (p2 - p0
                        + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                            + t * (3.0 * (p1 - p2) + p3 - p0)));

            output.push(value);
            self.position += step;
        }

        // Drop the samples that can no longer be needed, keeping one before the position.
        let consumed = ((self.position as usize).saturating_sub(1)).min(self.buffer.len());
        self.buffer.drain(..consumed);
        self.position -= consumed as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_count_follows_the_rate_ratio() {
        let mut resampler = Resampler::new(51_200.0, 48_000.0);
        let input = vec![0.0f32; 51_200];
        let mut output = Vec::new();
        resampler.process(&input, &mut output);

        assert!((output.len() as i64 - 48_000).abs() <= 2, "{}", output.len());
    }

    #[test]
    fn a_tone_keeps_its_frequency() {
        let input_rate = 64_000.0f32;
        let output_rate = 48_000.0f32;
        let frequency = 1_000.0f32;
        let input: Vec<f32> = (0..64_000)
            .map(|n| (2.0 * std::f32::consts::PI * frequency * n as f32 / input_rate).sin())
            .collect();

        let mut resampler = Resampler::new(input_rate as f64, output_rate as f64);
        let mut output = Vec::new();
        for chunk in input.chunks(333) {
            resampler.process(chunk, &mut output);
        }

        // Zero crossings: one per half period, i.e. 2 * 1000 per second.
        let crossings = output
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        assert!((crossings as i64 - 1_000).abs() <= 2, "{crossings}");
        let peak = output[100..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((peak - 1.0).abs() < 0.01);
    }

    #[test]
    fn block_size_does_not_matter() {
        let input: Vec<f32> = (0..5_000).map(|n| (n as f32 * 0.03).sin()).collect();

        let mut whole = Resampler::new(51_200.0, 48_000.0);
        let mut expected = Vec::new();
        whole.process(&input, &mut expected);

        let mut split = Resampler::new(51_200.0, 48_000.0);
        let mut actual = Vec::new();
        for chunk in input.chunks(41) {
            split.process(chunk, &mut actual);
        }

        assert_eq!(expected.len(), actual.len());
        for (a, b) in expected.iter().zip(&actual) {
            assert!((a - b).abs() < 1e-5);
        }
    }
}
