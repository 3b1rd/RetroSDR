//! Digital signal processing: spectrum analysis and demodulation.

pub mod demod;
pub mod fft;

pub use demod::{DemodMode, Demodulator};
pub use fft::{SpectrumAnalyzer, SpectrumError};
