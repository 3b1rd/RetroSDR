//! Discovery of the attached receivers, whatever their type.

use super::rtl_sdr::RtlSdrSource;
use crate::core::{Radio, SampleError};

/// The kinds of receiver the program can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    /// An RTL2832U based dongle, driven through librtlsdr.
    RtlSdr,
}

impl DeviceKind {
    /// A short, stable identifier used in `settings.toml`.
    pub fn id(self) -> &'static str {
        match self {
            DeviceKind::RtlSdr => "rtlsdr",
        }
    }

    /// The name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::RtlSdr => "RTL-SDR",
        }
    }
}

/// A receiver that was found on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The driver that handles the device.
    pub kind: DeviceKind,
    /// The position of the device in its driver's own list, used to open it.
    pub index: u32,
    /// The model name reported by the driver.
    pub name: String,
    /// The serial number, if the device reports one.
    pub serial: Option<String>,
}

impl DeviceInfo {
    /// A stable identifier for remembering the choice between runs, such as
    /// `rtlsdr:00000001`. It is `None` when the device has no serial number, because the
    /// index alone can change whenever devices are plugged in or out.
    pub fn key(&self) -> Option<String> {
        self.serial
            .as_ref()
            .map(|serial| format!("{}:{}", self.kind.id(), serial))
    }

    /// One line describing the device, for the selection menu.
    pub fn label(&self) -> String {
        match &self.serial {
            Some(serial) => format!("{}: {} (serial {})", self.kind.label(), self.name, serial),
            None => format!("{}: {}", self.kind.label(), self.name),
        }
    }

    /// Opens the device, tunes it to `center_frequency` hertz and sets the sample rate.
    pub fn open(
        &self,
        center_frequency: u32,
        sample_rate: u32,
    ) -> Result<Box<dyn Radio>, SampleError> {
        match self.kind {
            DeviceKind::RtlSdr => {
                let radio = RtlSdrSource::open(self.index, center_frequency, sample_rate)?;
                let radio: Box<dyn Radio> = Box::new(radio);
                Ok(radio)
            }
        }
    }
}

/// Lists every receiver of every supported type that is currently attached.
pub fn list_devices() -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    devices.extend(RtlSdrSource::list());
    devices
}
