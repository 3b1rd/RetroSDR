//! RetroSDR: a modular terminal SDR receiver for RTL-SDR dongles.
//!
//! The crate is organised as a stack of small layers so that each part can be
//! used and tested on its own:
//!
//! - [`core`](crate::core): the [`SampleSource`] abstraction and persistent configuration.
//! - [`hardware`](crate::hardware): sample sources (live RTL-SDR device or recorded IQ file).
//! - [`dsp`](crate::dsp): spectrum analysis (FFT) and demodulation.
//! - [`audio`](crate::audio): audio output through the default sound device.
//! - [`recording`](crate::recording): raw IQ capture to disk.
//! - [`scanner`](crate::scanner): a frequency-scanning state machine.
//! - [`app`](crate::app): the terminal user interface that ties everything together.

pub mod app;
pub mod audio;
pub mod core;
pub mod dsp;
pub mod hardware;
pub mod recording;
pub mod scanner;

pub use core::{SampleError, SampleSource};
pub use dsp::{SpectrumAnalyzer, SpectrumError};
pub use hardware::{IqFileSource, RtlSdrSource};
