//! Audio output through the default sound device.
//!
//! Producers push mono samples into a bounded queue without blocking. A real-time callback
//! drains the queue, applies the volume and writes the result to every output channel.

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample, Stream, StreamConfig};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

/// Capacity of the audio queue in samples: about 170 ms of audio at 48 kHz. Larger adds latency,
/// smaller risks dropouts.
pub const QUEUE_CAPACITY: usize = 8192;

/// A cloneable handle that feeds an [`AudioOutput`] from another thread.
///
/// The output itself holds the audio stream, which cannot move between threads, so the signal
/// thread gets one of these instead.
#[derive(Clone)]
pub struct AudioSink {
    sender: Sender<f32>,
    sample_rate: u32,
}

impl AudioSink {
    /// Creates a sink that is not connected to a sound device, together with the receiving end
    /// of its queue. Useful for tests and for processing audio without playing it.
    pub fn detached(sample_rate: u32) -> (Self, Receiver<f32>) {
        let (sender, receiver) = bounded::<f32>(QUEUE_CAPACITY);
        (
            Self {
                sender,
                sample_rate,
            },
            receiver,
        )
    }

    /// Queues mono `samples` for playback. This never blocks; samples that do not fit are
    /// dropped.
    pub fn send_samples(&self, samples: &[f32]) {
        for &sample in samples {
            let _ = self.sender.try_send(sample.clamp(-1.0, 1.0));
        }
    }

    /// Number of samples waiting in the queue.
    pub fn queued(&self) -> usize {
        self.sender.len()
    }

    /// Sample rate of the output stream in hertz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

/// Plays mono audio on the system's default output device.
///
/// Playback stops when the value is dropped.
pub struct AudioOutput {
    // Held only to keep the stream alive.
    _stream: Stream,
    // Feeds the audio callback. Bounded so a stalled device cannot cause unbounded memory use.
    sender: Sender<f32>,
    // Volume in thousandths (0..=1000), shared with the audio thread without locking.
    volume: Arc<AtomicU32>,
    sample_rate: u32,
    channels: u16,
    device_name: String,
}

impl AudioOutput {
    /// Opens the default output device using its default configuration and starts playback.
    ///
    /// Supported sample formats are `f32`, `i16` and `u16`. The initial volume is 0.15.
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();

        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("No default audio output device"))?;

        let device_name = device.name().unwrap_or_else(|_| "Unknown".into());

        let supported = device
            .default_output_config()
            .context("Cannot get default audio configuration")?;

        let sample_rate = supported.sample_rate().0;
        let channels = supported.channels();
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let (sender, receiver) = bounded::<f32>(QUEUE_CAPACITY);
        // 150 thousandths, i.e. a volume of 0.15.
        let volume = Arc::new(AtomicU32::new(150));

        let stream = match sample_format {
            SampleFormat::F32 => {
                build_stream::<f32, _>(&device, &config, receiver, volume.clone(), |v| v)?
            }
            SampleFormat::I16 => {
                build_stream::<i16, _>(&device, &config, receiver, volume.clone(), |v| {
                    (v * i16::MAX as f32) as i16
                })?
            }
            SampleFormat::U16 => {
                build_stream::<u16, _>(&device, &config, receiver, volume.clone(), |v| {
                    ((v.clamp(-1.0, 1.0) + 1.0) * 0.5 * u16::MAX as f32) as u16
                })?
            }
            other => return Err(anyhow!("Unsupported audio format: {other:?}")),
        };

        stream.play().context("Cannot start audio stream")?;

        Ok(Self {
            _stream: stream,
            sender,
            volume,
            sample_rate,
            channels,
            device_name,
        })
    }

    /// Queues mono `samples` for playback at [`sample_rate`](Self::sample_rate).
    ///
    /// This never blocks. If the queue is full, the excess samples are dropped.
    pub fn send_samples(&self, samples: &[f32]) {
        for &sample in samples {
            // A full queue means the device is not keeping up; dropping is preferable to blocking.
            let _ = self.sender.try_send(sample.clamp(-1.0, 1.0));
        }
    }

    /// Returns a handle that queues samples into this output from another thread.
    pub fn sink(&self) -> AudioSink {
        AudioSink {
            sender: self.sender.clone(),
            sample_rate: self.sample_rate,
        }
    }

    /// Sets the output volume. `volume` is clamped to `0.0..=1.0`.
    pub fn set_volume(&self, volume: f32) {
        let value = (volume.clamp(0.0, 1.0) * 1000.0) as u32;
        self.volume.store(value, Ordering::Relaxed);
    }

    /// Name of the output device, as reported by the audio host.
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Sample rate of the output stream in hertz. Input to
    /// [`send_samples`](Self::send_samples) must be generated for this rate.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Number of output channels. The mono signal is copied to all of them.
    pub fn channels(&self) -> u16 {
        self.channels
    }
}

/// Builds an output stream for sample type `T`, converting from `f32` with `convert`.
fn build_stream<T, F>(
    device: &cpal::Device,
    config: &StreamConfig,
    receiver: Receiver<f32>,
    volume: Arc<AtomicU32>,
    convert: F,
) -> Result<Stream>
where
    T: SizedSample,
    F: Fn(f32) -> T + Send + 'static,
{
    let channels = config.channels as usize;

    let stream = device.build_output_stream(
        config,
        // Runs on the audio thread: it must not block or allocate.
        move |data: &mut [T], _| {
            let volume = volume.load(Ordering::Relaxed) as f32 / 1000.0;

            for frame in data.chunks_mut(channels) {
                // An empty queue (underrun) is rendered as silence.
                let value = receiver.try_recv().unwrap_or(0.0) * volume;
                let sample = convert(value.clamp(-1.0, 1.0));

                for output in frame {
                    *output = sample;
                }
            }
        },
        |error| eprintln!("Audio stream error: {error}"),
        None,
    )?;

    Ok(stream)
}
