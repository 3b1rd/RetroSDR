//! Digital signal processing: spectrum analysis, filtering, demodulation and the audio chain.

pub mod agc;
pub mod chain;
pub mod demod;
pub mod fft;
pub mod filter;
pub mod level;
pub mod resample;

pub use agc::{Agc, AgcPlan};
pub use chain::{AudioChain, ChainOptions, ChannelPlan, agc_plan};
pub use demod::{DemodMode, Demodulator};
pub use fft::{SpectrumAnalyzer, SpectrumError};
pub use level::channel_level;
pub use resample::Resampler;
