use crate::core::{SampleError, SampleSource};
use num_complex::Complex32;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// Reads IQ samples from a raw file of interleaved unsigned 8-bit I/Q pairs.
///
/// This is the format written by the `rtl_sdr` tool and by
/// [`IqRecorder`](crate::recording::IqRecorder). Raw files carry no header, so the sample
/// rate has to be supplied by the caller. Each byte is mapped to `[-1.0, 1.0]`.
pub struct IqFileSource {
    reader: BufReader<File>,
    sample_rate: u32,
    // An I byte left over when a read ended in the middle of an I/Q pair.
    pending_i: Option<u8>,
}

impl IqFileSource {
    /// Opens `path` for reading. `sample_rate` is the rate the file was recorded at, in hertz.
    pub fn open(path: impl AsRef<Path>, sample_rate: u32) -> Result<Self, SampleError> {
        if sample_rate == 0 {
            return Err(SampleError::Other(
                "Sample rate must be greater than zero".into(),
            ));
        }

        let file = File::open(path).map_err(|e| SampleError::Other(e.to_string()))?;

        Ok(Self {
            reader: BufReader::new(file),
            sample_rate,
            pending_i: None,
        })
    }
}

impl SampleSource for IqFileSource {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn read_samples(&mut self, buffer: &mut [Complex32]) -> Result<usize, SampleError> {
        if buffer.is_empty() {
            return Ok(0);
        }

        let mut bytes = vec![0u8; buffer.len() * 2];
        let mut count = 0;

        if let Some(value) = self.pending_i.take() {
            bytes[0] = value;
            count = 1;
        }

        while count < bytes.len() {
            match self.reader.read(&mut bytes[count..]) {
                Ok(0) => break,
                Ok(n) => count += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(SampleError::Other(e.to_string())),
            }
        }

        // A short read can end between the I and Q bytes of a sample. Hold the I byte back and
        // complete the pair on the next call.
        if count % 2 != 0 {
            self.pending_i = Some(bytes[count - 1]);
            count -= 1;
        }

        let samples = count / 2;

        for (index, sample) in buffer.iter_mut().take(samples).enumerate() {
            // Unsigned 8-bit samples are centred on 127.5.
            let i = (bytes[index * 2] as f32 - 127.5) / 127.5;
            let q = (bytes[index * 2 + 1] as f32 - 127.5) / 127.5;

            *sample = Complex32::new(i, q);
        }

        Ok(samples)
    }
}
