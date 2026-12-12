use crate::core::{SampleError, SampleSource};

/// A live receiver that can be tuned and configured while it streams samples.
///
/// This is everything the engine needs from a device besides the samples themselves, which
/// come from the [`SampleSource`] supertrait. Each supported device type (currently the
/// RTL-SDR) implements it, and the rest of the program only ever sees a `Box<dyn Radio>`.
///
/// A radio is moved to the capture thread, hence the `Send` bound. Gains are expressed in
/// tenths of a decibel, the unit used by librtlsdr.
pub trait Radio: SampleSource + Send {
    /// Returns the frequency the device was last tuned to, in hertz.
    fn center_frequency(&self) -> u32;

    /// Returns the frequency correction last applied, in parts per million.
    fn freq_correction(&self) -> i32;

    /// Discards the samples buffered by the device and the driver.
    fn flush_buffer(&mut self);

    /// Retunes the device to `frequency` hertz.
    fn set_center_frequency(&mut self, frequency: u32) -> Result<(), SampleError>;

    /// Changes the sample rate to `sample_rate` samples per second.
    fn set_sample_rate(&mut self, sample_rate: u32) -> Result<(), SampleError>;

    /// Applies a frequency correction of `ppm` parts per million.
    fn set_freq_correction(&mut self, ppm: i32) -> Result<(), SampleError>;

    /// Returns the gain values the device supports, in tenths of a decibel.
    fn supported_gains(&self) -> Result<Vec<i32>, SampleError>;

    /// Switches to manual gain and applies `gain`, in tenths of a decibel.
    fn set_manual_gain(&mut self, gain: i32) -> Result<(), SampleError>;

    /// Switches back to automatic gain control.
    fn set_auto_gain(&mut self) -> Result<(), SampleError>;
}
