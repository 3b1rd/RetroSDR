//! RetroSDR: a modular terminal SDR receiver for RTL-SDR dongles.
//!
//! The crate is organised as a stack of small layers so that each part can be
//! used and tested on its own:
//!
//! - [`core`](crate::core): the [`SampleSource`] and [`Radio`] abstractions and persistent
//!   configuration.
//! - [`hardware`](crate::hardware): device discovery and sample sources (live receivers, currently
//!   the RTL-SDR, or a recorded IQ file).
//! - [`dsp`](crate::dsp): spectrum analysis (FFT), filtering, demodulation and the audio chain.
//! - [`audio`](crate::audio): audio output through the default sound device.
//! - [`recording`](crate::recording): raw IQ capture to disk.
//! - [`scanner`](crate::scanner): a frequency-scanning state machine.
//! - [`engine`](crate::engine): the capture thread and the DSP thread that run the signal path.
//! - [`cli`](crate::cli): command-line options and the choice of a device at start-up.
//! - [`app`](crate::app): the terminal user interface that ties everything together.

pub mod app;
pub mod audio;
pub mod cli;
pub mod core;
pub mod dsp;
pub mod engine;
pub mod hardware;
pub mod recording;
pub mod scanner;

pub use core::{Radio, SampleError, SampleSource};
pub use dsp::{SpectrumAnalyzer, SpectrumError};
pub use hardware::{DeviceInfo, DeviceKind, IqFileSource, RtlSdrSource, list_devices};
