use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;
use thiserror::Error;

/// Errors returned by [`SpectrumAnalyzer`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SpectrumError {
    /// The requested FFT size is not a power of two, or is smaller than 4.
    #[error("FFT size must be a power of two and >= 4, got {0}")]
    InvalidFftSize(usize),

    /// The input slice length does not match the analyzer's FFT size.
    #[error("Expected {expected} samples, got {actual}")]
    WrongSampleCount { expected: usize, actual: usize },
}

/// Converts blocks of IQ samples into a power spectrum in dBFS.
///
/// The FFT plan and window are computed once in [`SpectrumAnalyzer::new`], so one analyzer
/// should be reused for every block of the same size.
pub struct SpectrumAnalyzer {
    fft: Arc<dyn Fft<f32>>,
    size: usize,
    window: Vec<f32>,
    // Sum of the window coefficients; dividing by it makes a full-scale tone read 0 dBFS.
    window_sum: f32,
}

impl SpectrumAnalyzer {
    /// Creates an analyzer for blocks of exactly `size` samples.
    ///
    /// `size` must be a power of two and at least 4.
    pub fn new(size: usize) -> Result<Self, SpectrumError> {
        if size < 4 || !size.is_power_of_two() {
            return Err(SpectrumError::InvalidFftSize(size));
        }

        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(size);

        // Hann window to reduce spectral leakage.
        let window: Vec<f32> = (0..size)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (size - 1) as f32).cos())
            .collect();

        let window_sum = window.iter().sum();

        Ok(Self {
            fft,
            size,
            window,
            window_sum,
        })
    }

    /// Returns the magnitude spectrum of `samples` in dBFS, one value per FFT bin.
    ///
    /// The output is ordered from the lowest to the highest frequency, so the centre frequency
    /// (DC) is at index `size / 2`. Fails if `samples.len()` differs from the FFT size.
    pub fn process(&self, samples: &[Complex32]) -> Result<Vec<f32>, SpectrumError> {
        if samples.len() != self.size {
            return Err(SpectrumError::WrongSampleCount {
                expected: self.size,
                actual: samples.len(),
            });
        }

        let mut buffer: Vec<Complex32> = samples
            .iter()
            .zip(self.window.iter())
            .map(|(sample, window)| sample * *window)
            .collect();

        self.fft.process(&mut buffer);

        // Rotate the bins (an "FFT shift") so negative frequencies come first and DC lands in the
        // middle of the output.
        let half = self.size / 2;

        let spectrum = (0..self.size)
            .map(|i| {
                let index = (i + half) % self.size;
                let magnitude = buffer[index].norm() / self.window_sum;

                // The floor avoids log10(0) for empty bins; 1e-12 corresponds to -240 dBFS.
                20.0 * magnitude.max(1e-12).log10()
            })
            .collect();

        Ok(spectrum)
    }
}
