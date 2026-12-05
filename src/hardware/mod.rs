//! Sample sources: a live RTL-SDR device ([`RtlSdrSource`]) or a recorded IQ file
//! ([`IqFileSource`]).

pub mod iq_file;
pub mod rtl_sdr;

pub use iq_file::IqFileSource;
pub use rtl_sdr::RtlSdrSource;
