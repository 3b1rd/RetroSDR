use num_complex::Complex32;
use thiserror::Error;

/// Errors reported by a [`SampleSource`].
#[derive(Debug, Error)]
pub enum SampleError {
    /// The requested device or stream does not exist (for example, no RTL-SDR is plugged in).
    #[error("Sample source is not available")]
    Unavailable,

    /// Any other failure, carrying a human-readable description.
    #[error("Sample source error: {0}")]
    Other(String),
}

/// A producer of complex baseband (IQ) samples.
///
/// Samples are normalised to the range `[-1.0, 1.0]` on both the I and Q axes.
pub trait SampleSource {
    /// Sample rate of the stream in samples per second.
    fn sample_rate(&self) -> u32;

    /// Fills `buffer` from the start and returns the number of samples written.
    ///
    /// The returned count may be smaller than `buffer.len()`. `Ok(0)` means that no samples
    /// were available, for example at the end of a recorded file.
    fn read_samples(&mut self, buffer: &mut [Complex32]) -> Result<usize, SampleError>;
}
