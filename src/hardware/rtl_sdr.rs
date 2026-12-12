//! Minimal FFI binding to `librtlsdr`, exposed as a [`SampleSource`].
//!
//! The library is linked by its exact file name, `librtlsdr.so.2`, so building and running
//! currently requires Linux with librtlsdr 2.x installed.

use super::device::{DeviceInfo, DeviceKind};
use crate::core::{Radio, SampleError, SampleSource};
use num_complex::Complex32;
use std::ffi::{CStr, c_char, c_int};
use std::ptr;

/// Opaque handle for `rtlsdr_dev_t`. It is only ever used behind a raw pointer.
#[repr(C)]
struct RtlSdrDev {
    _private: [u8; 0],
}

// `+verbatim` makes the linker use the file name exactly as written instead of adding the
// usual `lib` prefix and `.so` suffix.
#[link(name = "librtlsdr.so.2", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn rtlsdr_get_device_count() -> u32;
    fn rtlsdr_get_device_name(index: u32) -> *const c_char;
    fn rtlsdr_get_device_usb_strings(
        index: u32,
        manufact: *mut c_char,
        product: *mut c_char,
        serial: *mut c_char,
    ) -> c_int;
    fn rtlsdr_open(dev: *mut *mut RtlSdrDev, index: u32) -> c_int;
    fn rtlsdr_close(dev: *mut RtlSdrDev) -> c_int;
    fn rtlsdr_set_center_freq(dev: *mut RtlSdrDev, freq: u32) -> c_int;
    fn rtlsdr_set_sample_rate(dev: *mut RtlSdrDev, rate: u32) -> c_int;
    fn rtlsdr_set_freq_correction(dev: *mut RtlSdrDev, ppm: c_int) -> c_int;
    fn rtlsdr_set_tuner_gain_mode(dev: *mut RtlSdrDev, manual: c_int) -> c_int;
    fn rtlsdr_get_tuner_gains(dev: *mut RtlSdrDev, gains: *mut c_int) -> c_int;
    fn rtlsdr_set_tuner_gain(dev: *mut RtlSdrDev, gain: c_int) -> c_int;
    fn rtlsdr_reset_buffer(dev: *mut RtlSdrDev) -> c_int;
    fn rtlsdr_read_sync(
        dev: *mut RtlSdrDev,
        buffer: *mut u8,
        length: c_int,
        n_read: *mut c_int,
    ) -> c_int;
}

/// A live RTL-SDR dongle.
///
/// The device handle is closed when the value is dropped. The value can be moved to another
/// thread, but it must only be used from one thread at a time. Tuner gains are expressed in tenths of
/// a decibel, the unit used by librtlsdr.
pub struct RtlSdrSource {
    device: *mut RtlSdrDev,
    sample_rate: u32,
    center_frequency: u32,
    // Frequency correction in parts per million, as last applied.
    ppm: i32,
}

// SAFETY: the raw device pointer is the only reason the type is not `Send` automatically.
// librtlsdr handles are not tied to the thread that opened them, and every method needs
// `&self` or `&mut self`, so moving the whole value to another thread leaves a single user.
unsafe impl Send for RtlSdrSource {}

impl RtlSdrSource {
    /// Returns the number of RTL-SDR devices currently attached.
    pub fn device_count() -> u32 {
        // SAFETY: the function has no preconditions.
        unsafe { rtlsdr_get_device_count() }
    }

    /// Lists the attached RTL-SDR devices with their names and serial numbers.
    ///
    /// The serial number is read over USB and can be missing, for example when another program
    /// is using the device at that moment.
    pub fn list() -> Vec<DeviceInfo> {
        (0..Self::device_count())
            .map(|index| {
                // SAFETY: the function accepts any index. It returns null or a pointer to a
                // NUL-terminated string that stays valid for the life of the library.
                let name_ptr = unsafe { rtlsdr_get_device_name(index) };
                let mut name = String::new();

                if !name_ptr.is_null() {
                    // SAFETY: `name_ptr` is non-null and NUL-terminated, see above.
                    let text = unsafe { CStr::from_ptr(name_ptr) };
                    name = text.to_string_lossy().trim().to_string();
                }

                if name.is_empty() {
                    name = "RTL-SDR".to_string();
                }

                // The documented size of each buffer is 256 bytes. They start zeroed, so they
                // are always NUL-terminated.
                let mut manufacturer = [0 as c_char; 256];
                let mut product = [0 as c_char; 256];
                let mut serial = [0 as c_char; 256];

                // SAFETY: each pointer refers to a writable buffer of 256 bytes.
                let result = unsafe {
                    rtlsdr_get_device_usb_strings(
                        index,
                        manufacturer.as_mut_ptr(),
                        product.as_mut_ptr(),
                        serial.as_mut_ptr(),
                    )
                };

                let serial = if result == 0 {
                    // SAFETY: the buffer is zero-initialised and the call wrote at most 256
                    // bytes, so a NUL terminator is present.
                    let text = unsafe { CStr::from_ptr(serial.as_ptr()) }
                        .to_string_lossy()
                        .trim()
                        .to_string();
                    (!text.is_empty()).then_some(text)
                } else {
                    None
                };

                DeviceInfo {
                    kind: DeviceKind::RtlSdr,
                    index,
                    name,
                    serial,
                }
            })
            .collect()
    }

    /// Opens the device at `index`, tunes it to `center_frequency` hertz and sets the sample rate
    /// to `sample_rate` samples per second. The tuner starts in automatic gain mode.
    ///
    /// Returns [`SampleError::Unavailable`] if no device exists at `index`.
    pub fn open(index: u32, center_frequency: u32, sample_rate: u32) -> Result<Self, SampleError> {
        if sample_rate == 0 || center_frequency == 0 {
            return Err(SampleError::Other(
                "Frequency and sample rate must be greater than zero".into(),
            ));
        }

        if index >= Self::device_count() {
            return Err(SampleError::Unavailable);
        }

        let mut device = ptr::null_mut();

        // SAFETY: `device` is a valid out-pointer; on success librtlsdr stores a handle in it.
        let result = unsafe { rtlsdr_open(&mut device, index) };

        if result != 0 || device.is_null() {
            return Err(SampleError::Other(format!(
                "Could not open RTL-SDR device: error {result}"
            )));
        }

        // SAFETY: `device` is a valid, open handle. All four calls run and the first non-zero
        // return code, if any, is reported. Gain mode 0 selects automatic gain.
        let setup_result = unsafe {
            [
                rtlsdr_set_center_freq(device, center_frequency),
                rtlsdr_set_sample_rate(device, sample_rate),
                rtlsdr_set_tuner_gain_mode(device, 0),
                rtlsdr_reset_buffer(device),
            ]
            .into_iter()
            .find(|&code| code != 0)
            .unwrap_or(0)
        };

        if setup_result != 0 {
            // SAFETY: `device` is open and is not used again after this call.
            unsafe {
                rtlsdr_close(device);
            }

            return Err(SampleError::Other(format!(
                "RTL-SDR configuration failed: error {setup_result}"
            )));
        }

        Ok(Self {
            device,
            sample_rate,
            center_frequency,
            ppm: 0,
        })
    }

    /// Returns the frequency the device was last tuned to, in hertz.
    pub fn center_frequency(&self) -> u32 {
        self.center_frequency
    }

    /// Discards the samples buffered by the device and the driver.
    ///
    /// Useful after the device was not read for a while, so the next read starts with fresh data.
    pub fn flush_buffer(&mut self) {
        // SAFETY: `self.device` is an open handle. Flushing is best-effort, so the return code is
        // ignored.
        unsafe {
            rtlsdr_reset_buffer(self.device);
        }
    }

    /// Returns the frequency correction last applied, in parts per million.
    pub fn freq_correction(&self) -> i32 {
        self.ppm
    }

    /// Applies a frequency correction of `ppm` parts per million.
    ///
    /// The sign follows the librtlsdr convention, the same as the `-p` option of the `rtl_*`
    /// command-line tools. librtlsdr retunes the device as part of this call, and the sample
    /// buffer is flushed afterwards.
    pub fn set_freq_correction(&mut self, ppm: i32) -> Result<(), SampleError> {
        // SAFETY: `self.device` is an open handle.
        let result = unsafe { rtlsdr_set_freq_correction(self.device, ppm) };

        // librtlsdr returns -2 when the value is already set, which is not an error.
        if result != 0 && result != -2 {
            return Err(SampleError::Other(format!(
                "Could not set frequency correction: error {result}"
            )));
        }

        self.ppm = ppm;

        // SAFETY: `self.device` is an open handle. Flushing stale samples is best-effort, so the
        // return code is ignored.
        unsafe {
            rtlsdr_reset_buffer(self.device);
        }

        Ok(())
    }

    /// Changes the sample rate to `sample_rate` samples per second.
    ///
    /// The RTL2832U accepts 225,001 to 300,000 and 900,001 to 3,200,000 samples per second. The
    /// sample buffer is flushed afterwards. Note that librtlsdr may print the exact rate it
    /// selected to stderr.
    pub fn set_sample_rate(&mut self, sample_rate: u32) -> Result<(), SampleError> {
        if sample_rate == 0 {
            return Err(SampleError::Other(
                "Sample rate must be greater than zero".into(),
            ));
        }

        // SAFETY: `self.device` is an open handle.
        let result = unsafe { rtlsdr_set_sample_rate(self.device, sample_rate) };

        if result != 0 {
            return Err(SampleError::Other(format!(
                "Could not set sample rate: error {result}"
            )));
        }

        self.sample_rate = sample_rate;

        // SAFETY: `self.device` is an open handle. Flushing stale samples is best-effort, so the
        // return code is ignored.
        unsafe {
            rtlsdr_reset_buffer(self.device);
        }

        Ok(())
    }

    /// Returns the gain values supported by the tuner, in tenths of a decibel.
    pub fn supported_gains(&self) -> Result<Vec<i32>, SampleError> {
        // SAFETY: `self.device` is open. A null output pointer asks only for the number of gains.
        let count = unsafe { rtlsdr_get_tuner_gains(self.device, ptr::null_mut()) };

        if count <= 0 {
            return Err(SampleError::Other(
                "Could not retrieve supported tuner gains".into(),
            ));
        }

        let mut gains = vec![0; count as usize];
        // SAFETY: `gains` has room for `count` values, as reported by the previous call.
        let actual = unsafe { rtlsdr_get_tuner_gains(self.device, gains.as_mut_ptr()) };

        if actual < 0 {
            return Err(SampleError::Other(
                "Could not retrieve supported tuner gains".into(),
            ));
        }

        gains.truncate(actual as usize);
        Ok(gains)
    }

    /// Switches to manual gain and applies `gain`, in tenths of a decibel.
    ///
    /// `gain` must be one of the values returned by [`supported_gains`](Self::supported_gains).
    pub fn set_manual_gain(&mut self, gain: i32) -> Result<(), SampleError> {
        let supported = self.supported_gains()?;

        if !supported.contains(&gain) {
            return Err(SampleError::Other(format!(
                "Unsupported gain: {} dB",
                gain as f32 / 10.0
            )));
        }

        // SAFETY: `self.device` is an open handle.
        let mode_result = unsafe { rtlsdr_set_tuner_gain_mode(self.device, 1) };

        if mode_result != 0 {
            return Err(SampleError::Other(format!(
                "Could not enable manual gain: error {mode_result}"
            )));
        }

        // SAFETY: `self.device` is an open handle.
        let result = unsafe { rtlsdr_set_tuner_gain(self.device, gain) };

        if result != 0 {
            return Err(SampleError::Other(format!(
                "Could not set tuner gain: error {result}"
            )));
        }

        Ok(())
    }

    /// Switches the tuner back to automatic gain control.
    pub fn set_auto_gain(&mut self) -> Result<(), SampleError> {
        // SAFETY: `self.device` is an open handle.
        let result = unsafe { rtlsdr_set_tuner_gain_mode(self.device, 0) };

        if result != 0 {
            return Err(SampleError::Other(format!(
                "Could not enable automatic gain: error {result}"
            )));
        }

        Ok(())
    }

    /// Retunes the device to `frequency` hertz.
    ///
    /// The sample buffer is flushed afterwards, so the next read contains only samples taken at
    /// the new frequency.
    pub fn set_center_frequency(&mut self, frequency: u32) -> Result<(), SampleError> {
        if frequency == 0 {
            return Err(SampleError::Other(
                "Frequency must be greater than zero".into(),
            ));
        }

        // SAFETY: `self.device` is an open handle.
        let result = unsafe { rtlsdr_set_center_freq(self.device, frequency) };

        if result != 0 {
            return Err(SampleError::Other(format!(
                "Could not set frequency: error {result}"
            )));
        }

        self.center_frequency = frequency;

        // SAFETY: `self.device` is an open handle. Flushing stale samples is best-effort, so the
        // return code is ignored.
        unsafe {
            rtlsdr_reset_buffer(self.device);
        }

        Ok(())
    }
}

impl SampleSource for RtlSdrSource {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Performs a blocking read of up to `buffer.len()` samples.
    fn read_samples(&mut self, buffer: &mut [Complex32]) -> Result<usize, SampleError> {
        if buffer.is_empty() {
            return Ok(0);
        }

        let byte_count = buffer.len() * 2;
        let mut bytes = vec![0u8; byte_count];
        let mut bytes_read: c_int = 0;

        // SAFETY: `bytes` provides `byte_count` writable bytes and `bytes_read` is a valid
        // out-pointer for the number of bytes actually transferred.
        let result = unsafe {
            rtlsdr_read_sync(
                self.device,
                bytes.as_mut_ptr(),
                byte_count as c_int,
                &mut bytes_read,
            )
        };

        if result != 0 {
            return Err(SampleError::Other(format!(
                "RTL-SDR read failed: error {result}"
            )));
        }

        if bytes_read < 0 {
            return Err(SampleError::Other(
                "RTL-SDR returned an invalid byte count".into(),
            ));
        }

        let samples = (bytes_read as usize / 2).min(buffer.len());

        for (index, sample) in buffer.iter_mut().take(samples).enumerate() {
            // Unsigned 8-bit samples are centred on 127.5.
            let i = (bytes[index * 2] as f32 - 127.5) / 127.5;
            let q = (bytes[index * 2 + 1] as f32 - 127.5) / 127.5;

            *sample = Complex32::new(i, q);
        }

        Ok(samples)
    }
}

// Each method forwards to the inherent method of the same name. Inherent methods take
// precedence in a path like `RtlSdrSource::method`, so this does not recurse.
impl Radio for RtlSdrSource {
    fn center_frequency(&self) -> u32 {
        RtlSdrSource::center_frequency(self)
    }

    fn freq_correction(&self) -> i32 {
        RtlSdrSource::freq_correction(self)
    }

    fn flush_buffer(&mut self) {
        RtlSdrSource::flush_buffer(self)
    }

    fn set_center_frequency(&mut self, frequency: u32) -> Result<(), SampleError> {
        RtlSdrSource::set_center_frequency(self, frequency)
    }

    fn set_sample_rate(&mut self, sample_rate: u32) -> Result<(), SampleError> {
        RtlSdrSource::set_sample_rate(self, sample_rate)
    }

    fn set_freq_correction(&mut self, ppm: i32) -> Result<(), SampleError> {
        RtlSdrSource::set_freq_correction(self, ppm)
    }

    fn supported_gains(&self) -> Result<Vec<i32>, SampleError> {
        RtlSdrSource::supported_gains(self)
    }

    fn set_manual_gain(&mut self, gain: i32) -> Result<(), SampleError> {
        RtlSdrSource::set_manual_gain(self, gain)
    }

    fn set_auto_gain(&mut self) -> Result<(), SampleError> {
        RtlSdrSource::set_auto_gain(self)
    }
}

impl Drop for RtlSdrSource {
    fn drop(&mut self) {
        if !self.device.is_null() {
            // SAFETY: the handle is open and is never used again after being dropped.
            unsafe {
                rtlsdr_close(self.device);
            }
        }
    }
}
