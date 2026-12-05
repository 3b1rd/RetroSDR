use anyhow::{Context, Result};
use num_complex::Complex32;
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

/// Writes IQ samples to disk as interleaved unsigned 8-bit I/Q pairs.
///
/// This is the same raw format that the `rtl_sdr` tool produces and that
/// [`IqFileSource`](crate::hardware::IqFileSource) reads. The file has no header, so the
/// sample rate and centre frequency are not stored in it.
pub struct IqRecorder {
    // Buffered so that many small writes do not each hit the disk.
    writer: BufWriter<File>,
    samples_written: u64,
}

impl IqRecorder {
    /// Creates (or truncates) the file at `path` and prepares it for writing.
    pub fn create(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::create(path).context("Cannot create IQ recording")?;

        Ok(Self {
            writer: BufWriter::with_capacity(256 * 1024, file),
            samples_written: 0,
        })
    }

    /// Appends `samples` to the file.
    ///
    /// Values outside `[-1.0, 1.0]` are clamped, then quantised to 8 bits.
    pub fn write_samples(&mut self, samples: &[Complex32]) -> Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);

        for sample in samples {
            let i = ((sample.re.clamp(-1.0, 1.0) * 127.5) + 127.5)
                .round()
                .clamp(0.0, 255.0) as u8;
            let q = ((sample.im.clamp(-1.0, 1.0) * 127.5) + 127.5)
                .round()
                .clamp(0.0, 255.0) as u8;

            bytes.push(i);
            bytes.push(q);
        }

        self.writer
            .write_all(&bytes)
            .context("Cannot write IQ samples")?;

        self.samples_written += samples.len() as u64;
        Ok(())
    }

    /// Returns the number of IQ samples (not bytes) written so far.
    pub fn samples_written(&self) -> u64 {
        self.samples_written
    }

    /// Flushes buffered data and closes the file.
    ///
    /// Call this when recording stops so that write errors are reported. Dropping the recorder
    /// also flushes, but silently ignores any error.
    pub fn finish(mut self) -> Result<()> {
        self.writer.flush().context("Cannot finish IQ recording")
    }
}
