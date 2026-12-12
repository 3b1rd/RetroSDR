//! Sample sources: live receivers (currently the RTL-SDR, [`RtlSdrSource`]) found through
//! [`list_devices`], or a recorded IQ file ([`IqFileSource`]).

pub mod device;
pub mod iq_file;
pub mod rtl_sdr;

pub use device::{DeviceInfo, DeviceKind, list_devices};
pub use iq_file::IqFileSource;
pub use rtl_sdr::RtlSdrSource;
