//! The signal engine: a capture thread and a DSP thread behind one handle.
//!
//! The capture thread owns the radio (or a recording during playback). It does nothing but read
//! blocks of samples and hand them on, so a slow screen or a busy DSP stage cannot make the
//! radio lose samples. If the DSP thread falls behind, whole blocks are dropped and counted
//! instead of stalling the radio.
//!
//! The DSP thread records the raw samples, runs the audio chain, drives the squelch and computes
//! the spectrum. The user interface only receives finished spectra ([`Frame`]) and events, and
//! sends commands.
//!
//! Every change that makes earlier samples obsolete (a retune, a new sample rate, starting or
//! stopping playback) starts a new *epoch*. Blocks and frames carry the epoch they belong to, so
//! the DSP thread restarts its chain and the interface ignores frames from before the change.

use crate::audio::{AudioSink, QUEUE_CAPACITY};
use crate::core::{SampleError, SampleSource};
use crate::dsp::{AudioChain, ChainOptions, DemodMode, SpectrumAnalyzer, channel_level};
use crate::hardware::{IqFileSource, RtlSdrSource};
use crate::recording::IqRecorder;
use anyhow::{Result, anyhow};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded, unbounded};
use num_complex::Complex32;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Samples per block handed from the capture thread to the DSP thread.
const BLOCK_SAMPLES: usize = 8192;
/// Blocks that can wait for the DSP thread: about 100 ms at 2.4 MS/s.
const BLOCK_QUEUE: usize = 32;
/// Spectra that can wait for the interface.
const FRAME_QUEUE: usize = 2;
/// If playback falls this far behind real time, it resumes from the current position instead of
/// racing through the backlog.
const PLAYBACK_MAX_LAG: Duration = Duration::from_millis(250);
/// The audio queue level the DSP thread steers towards, in samples.
const AUDIO_TARGET_FILL: f64 = 2048.0;
/// How long the squelch stays open after the level drops below the threshold.
const SQUELCH_HOLD_SECONDS: f64 = 0.3;
/// Level reported while nothing has been measured, in dBFS.
const SILENCE_DB: f32 = -120.0;

/// The initial setup of the DSP thread.
#[derive(Debug, Clone, Copy)]
pub struct EngineConfig {
    pub mode: DemodMode,
    pub fft_size: usize,
    /// Squelch threshold in dBFS, or `None` while the squelch is off.
    pub squelch_db: Option<f32>,
    /// AGC and de-emphasis of the audio chain.
    pub options: ChainOptions,
}

/// One spectrum, ready to display.
pub struct Frame {
    epoch: u32,
    /// Power spectrum in dBFS, one value per bin, lowest frequency first.
    pub spectrum: Vec<f32>,
    /// Level of the channel in dBFS. Only measured while the squelch is on.
    pub signal_db: f32,
}

/// Things the engine reports besides spectra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// Reading samples failed and the capture thread has stopped.
    Fatal(String),
    /// A recording being played back has reached its end. The radio is active again.
    PlaybackFinished,
    /// Writing the IQ recording failed and the recording has been stopped.
    RecordingFailed(String),
}

#[derive(Default)]
struct Shared {
    epoch: AtomicU32,
    played: AtomicU64,
    dropped: AtomicU64,
}

struct Block {
    epoch: u32,
    sample_rate: u32,
    samples: Vec<Complex32>,
}

enum RadioOp {
    SetCenterFrequency(u32),
    SetSampleRate(u32),
    SetFreqCorrection(i32),
    SetManualGain(i32),
    SetAutoGain,
    SupportedGains,
}

enum Reply {
    Done,
    Gains(Vec<i32>),
}

enum CaptureCommand {
    Radio(RadioOp, Sender<Result<Reply, SampleError>>),
    StartPlayback(IqFileSource),
    StopPlayback,
    Shutdown,
}

enum DspCommand {
    SetMode(DemodMode),
    SetFftSize(usize),
    SetSquelch(Option<f32>),
    SetScanning(bool),
    StartRecording(IqRecorder),
    StopRecording(Sender<Result<u64, String>>),
}

struct Playback {
    source: IqFileSource,
    // Real-time pacing: `anchor_samples` samples had been played at `anchor_time`.
    anchor_time: Instant,
    anchor_samples: u64,
    played: u64,
}

/// Reads samples and passes them on. Runs on the capture thread.
struct Capture {
    radio: RtlSdrSource,
    commands: Receiver<CaptureCommand>,
    blocks: Sender<Block>,
    recycled: Receiver<Vec<Complex32>>,
    events: Sender<EngineEvent>,
    shared: Arc<Shared>,
    playback: Option<Playback>,
    // The block right after a retune may still hold samples from before the tuner settled.
    discard_next: bool,
}

impl Capture {
    fn start_new_epoch(&self) {
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn end_playback(&mut self) {
        if self.playback.take().is_some() {
            // The radio was not read during playback, so drop what piled up meanwhile.
            self.radio.flush_buffer();
            self.discard_next = true;
            self.start_new_epoch();
        }
    }

    fn apply(&mut self, op: RadioOp) -> Result<Reply, SampleError> {
        let retunes = matches!(
            op,
            RadioOp::SetCenterFrequency(_)
                | RadioOp::SetSampleRate(_)
                | RadioOp::SetFreqCorrection(_)
        );

        let reply = match op {
            RadioOp::SetCenterFrequency(frequency) => {
                self.radio.set_center_frequency(frequency).map(|()| Reply::Done)
            }
            RadioOp::SetSampleRate(rate) => self.radio.set_sample_rate(rate).map(|()| Reply::Done),
            RadioOp::SetFreqCorrection(ppm) => {
                self.radio.set_freq_correction(ppm).map(|()| Reply::Done)
            }
            RadioOp::SetManualGain(gain) => self.radio.set_manual_gain(gain).map(|()| Reply::Done),
            RadioOp::SetAutoGain => self.radio.set_auto_gain().map(|()| Reply::Done),
            RadioOp::SupportedGains => self.radio.supported_gains().map(Reply::Gains),
        }?;

        // During playback the radio is not part of the signal path.
        if retunes && self.playback.is_none() {
            self.discard_next = true;
            self.start_new_epoch();
        }

        Ok(reply)
    }

    /// Handles one command. Returns `false` when the thread should stop.
    fn handle(&mut self, command: CaptureCommand) -> bool {
        match command {
            CaptureCommand::Radio(op, reply) => {
                let result = self.apply(op);
                let _ = reply.send(result);
            }
            CaptureCommand::StartPlayback(source) => {
                self.shared.played.store(0, Ordering::Relaxed);
                self.playback = Some(Playback {
                    source,
                    anchor_time: Instant::now(),
                    anchor_samples: 0,
                    played: 0,
                });
                self.start_new_epoch();
            }
            CaptureCommand::StopPlayback => self.end_playback(),
            CaptureCommand::Shutdown => return false,
        }

        true
    }

    /// Waits until the next block of the recording is due, serving commands meanwhile.
    /// Returns `false` when the thread should stop.
    fn pace_playback(&mut self) -> bool {
        loop {
            let Some(play) = self.playback.as_mut() else {
                return true;
            };

            let rate = f64::from(play.source.sample_rate());
            let due = play.anchor_time
                + Duration::from_secs_f64((play.played - play.anchor_samples) as f64 / rate);
            let now = Instant::now();

            if due <= now {
                if now - due > PLAYBACK_MAX_LAG {
                    // Something held the thread up. Carry on from here.
                    play.anchor_time = now;
                    play.anchor_samples = play.played;
                }
                return true;
            }

            match self.commands.recv_timeout(due - now) {
                Ok(command) => {
                    if !self.handle(command) {
                        return false;
                    }
                }
                Err(RecvTimeoutError::Timeout) => return true,
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn run(mut self) {
        'main: loop {
            while let Ok(command) = self.commands.try_recv() {
                if !self.handle(command) {
                    break 'main;
                }
            }

            if self.playback.is_some() {
                if !self.pace_playback() {
                    break;
                }
                // A command during the wait may have ended the playback.
                if self.playback.is_none() {
                    continue;
                }
            }

            let mut samples = self.recycled.try_recv().unwrap_or_default();
            samples.resize(BLOCK_SAMPLES, Complex32::new(0.0, 0.0));

            let (result, rate) = if let Some(play) = self.playback.as_mut() {
                let result = play.source.read_samples(&mut samples);
                if let Ok(count) = &result {
                    play.played += *count as u64;
                    self.shared.played.store(play.played, Ordering::Relaxed);
                }
                (result, play.source.sample_rate())
            } else {
                let result = self.radio.read_samples(&mut samples);
                (result, self.radio.sample_rate())
            };

            match result {
                Err(error) => {
                    let _ = self.events.send(EngineEvent::Fatal(error.to_string()));
                    break;
                }
                Ok(0) => {
                    // An empty read at the end of a recording means playback is over.
                    if self.playback.is_some() {
                        self.end_playback();
                        let _ = self.events.send(EngineEvent::PlaybackFinished);
                    } else {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                Ok(count) => {
                    if self.discard_next {
                        self.discard_next = false;
                        continue;
                    }

                    samples.truncate(count);
                    let block = Block {
                        epoch: self.shared.epoch.load(Ordering::SeqCst),
                        sample_rate: rate,
                        samples,
                    };

                    match self.blocks.try_send(block) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                }
            }
        }
    }
}

/// Records, demodulates and analyses blocks. Runs on the DSP thread.
struct Dsp {
    blocks: Receiver<Block>,
    commands: Receiver<DspCommand>,
    recycle: Sender<Vec<Complex32>>,
    frames: Sender<Frame>,
    events: Sender<EngineEvent>,
    sink: AudioSink,
    mode: DemodMode,
    options: ChainOptions,
    fft_size: usize,
    analyzer: SpectrumAnalyzer,
    squelch: Option<f32>,
    scanning: bool,
    chain: Option<AudioChain>,
    epoch: u32,
    // The most recent `fft_size` samples, for the spectrum.
    tail: Vec<Complex32>,
    level: f32,
    // Samples left until the squelch closes.
    hold: u64,
    recorder: Option<IqRecorder>,
    audio: Vec<f32>,
}

impl Dsp {
    fn new(
        blocks: Receiver<Block>,
        commands: Receiver<DspCommand>,
        recycle: Sender<Vec<Complex32>>,
        frames: Sender<Frame>,
        events: Sender<EngineEvent>,
        sink: AudioSink,
        config: EngineConfig,
    ) -> Result<Self> {
        Ok(Self {
            blocks,
            commands,
            recycle,
            frames,
            events,
            sink,
            mode: config.mode,
            options: config.options,
            fft_size: config.fft_size,
            analyzer: SpectrumAnalyzer::new(config.fft_size)?,
            squelch: config.squelch_db,
            scanning: false,
            chain: None,
            epoch: u32::MAX,
            tail: Vec::new(),
            level: SILENCE_DB,
            hold: 0,
            recorder: None,
            audio: Vec::new(),
        })
    }

    fn apply(&mut self, command: DspCommand) {
        match command {
            DspCommand::SetMode(mode) => {
                // The chain is rebuilt from scratch for the next block.
                self.mode = mode;
            }
            DspCommand::SetFftSize(size) => {
                if let Ok(analyzer) = SpectrumAnalyzer::new(size) {
                    self.analyzer = analyzer;
                    self.fft_size = size;
                    self.tail.clear();
                }
            }
            DspCommand::SetSquelch(squelch) => {
                if squelch.is_some() != self.squelch.is_some() {
                    self.hold = 0;
                }
                self.squelch = squelch;
            }
            DspCommand::SetScanning(scanning) => self.scanning = scanning,
            DspCommand::StartRecording(recorder) => self.recorder = Some(recorder),
            DspCommand::StopRecording(reply) => {
                let result = match self.recorder.take() {
                    Some(recorder) => {
                        let count = recorder.samples_written();
                        recorder
                            .finish()
                            .map(|()| count)
                            .map_err(|error| error.to_string())
                    }
                    None => Ok(0),
                };
                let _ = reply.send(result);
            }
        }
    }

    fn run(mut self) {
        loop {
            while let Ok(command) = self.commands.try_recv() {
                self.apply(command);
            }

            match self.blocks.recv_timeout(Duration::from_millis(20)) {
                Ok(block) => self.process(block),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn process(&mut self, block: Block) {
        let Block {
            epoch,
            sample_rate,
            samples,
        } = block;

        if epoch != self.epoch {
            // Samples from a different tuning or rate: nothing carries over.
            self.epoch = epoch;
            self.chain = None;
            self.tail.clear();
            self.hold = 0;
            self.level = SILENCE_DB;
        }

        let rebuild = self
            .chain
            .as_ref()
            .is_none_or(|chain| chain.input_rate() != sample_rate || chain.mode() != self.mode);

        if rebuild {
            let gate = self.chain.as_ref().map(AudioChain::gate);
            let mut chain = AudioChain::with_options(
                self.mode,
                sample_rate,
                self.sink.sample_rate(),
                self.options,
            );
            if let Some(gate) = gate {
                chain.set_gate(gate);
            }
            self.chain = Some(chain);
        }

        // Record the raw samples as received, before any demodulation. Recording is skipped
        // during a scan, because the frequency keeps changing.
        let failed = match self.recorder.as_mut() {
            Some(recorder) if !self.scanning => recorder.write_samples(&samples).err(),
            _ => None,
        };
        if let Some(error) = failed {
            self.recorder = None;
            let _ = self
                .events
                .send(EngineEvent::RecordingFailed(error.to_string()));
        }

        // Keep the latest `fft_size` samples for the spectrum.
        self.tail.extend_from_slice(&samples);
        if self.tail.len() > self.fft_size {
            let excess = self.tail.len() - self.fft_size;
            self.tail.drain(..excess);
        }

        // The spectrum is only computed when somebody uses it: the interface has room for
        // another frame, or the squelch needs the level.
        let wants_frame = self.frames.len() < FRAME_QUEUE;
        let mut spectrum = None;
        if self.tail.len() == self.fft_size && (wants_frame || self.squelch.is_some()) {
            spectrum = self.analyzer.process(&self.tail).ok();
        }

        // The squelch gate stays open for a short hold time after the level drops, so pauses in
        // speech do not chop up the audio.
        if let (Some(threshold), Some(spectrum)) = (self.squelch, spectrum.as_deref()) {
            self.level = channel_level(spectrum, sample_rate, self.mode);

            if self.level >= threshold {
                self.hold = (f64::from(sample_rate) * SQUELCH_HOLD_SECONDS) as u64;
            } else {
                self.hold = self.hold.saturating_sub(samples.len() as u64);
            }
        }
        let gate_open = self.squelch.is_none() || self.hold > 0;

        if let Some(chain) = self.chain.as_mut() {
            // Steer the audio rate a little so the queue neither runs dry nor fills up when the
            // radio and the sound card clocks differ.
            let fill = self.sink.queued() as f64;
            let adjust = (fill - AUDIO_TARGET_FILL) / (QUEUE_CAPACITY as f64 / 2.0) * 0.02;
            chain.set_rate_adjust(adjust.clamp(-0.01, 0.01));

            self.audio.clear();
            chain.process(&samples, gate_open, &mut self.audio);
            self.sink.send_samples(&self.audio);
        }

        if let Some(spectrum) = spectrum {
            if self.frames.len() < FRAME_QUEUE {
                let _ = self.frames.try_send(Frame {
                    epoch,
                    spectrum,
                    signal_db: self.level,
                });
            }
        }

        let _ = self.recycle.try_send(samples);
    }
}

/// The running engine: the radio, the capture thread and the DSP thread.
///
/// The radio methods mirror those of [`RtlSdrSource`]. They run on the capture thread, so they
/// wait for the reply, which takes at most one block time plus the time the radio needs. The
/// current frequency, sample rate and ppm are cached here, so reading them is free.
pub struct Engine {
    capture_tx: Sender<CaptureCommand>,
    dsp_tx: Sender<DspCommand>,
    frames: Receiver<Frame>,
    events: Receiver<EngineEvent>,
    shared: Arc<Shared>,
    capture_thread: Option<JoinHandle<()>>,
    dsp_thread: Option<JoinHandle<()>>,
    center_frequency: u32,
    sample_rate: u32,
    ppm: i32,
    fft_size: usize,
    scanning: bool,
}

fn stopped() -> SampleError {
    SampleError::Other("The capture thread has stopped".into())
}

impl Engine {
    /// Moves `radio` to a new capture thread, starts the DSP thread and returns the handle.
    pub fn start(radio: RtlSdrSource, sink: AudioSink, config: EngineConfig) -> Result<Self> {
        let center_frequency = radio.center_frequency();
        let sample_rate = radio.sample_rate();
        let ppm = radio.freq_correction();

        let shared = Arc::new(Shared::default());
        let (capture_tx, capture_rx) = unbounded();
        let (dsp_tx, dsp_rx) = unbounded();
        let (block_tx, block_rx) = bounded(BLOCK_QUEUE);
        let (recycle_tx, recycle_rx) = bounded(BLOCK_QUEUE);
        let (frame_tx, frame_rx) = bounded(FRAME_QUEUE);
        let (event_tx, event_rx) = unbounded();

        let dsp = Dsp::new(
            block_rx,
            dsp_rx,
            recycle_tx,
            frame_tx,
            event_tx.clone(),
            sink,
            config,
        )?;

        let capture = Capture {
            radio,
            commands: capture_rx,
            blocks: block_tx,
            recycled: recycle_rx,
            events: event_tx,
            shared: shared.clone(),
            playback: None,
            discard_next: false,
        };

        let dsp_thread = thread::Builder::new()
            .name("retrosdr-dsp".into())
            .spawn(move || dsp.run())?;
        let capture_thread = thread::Builder::new()
            .name("retrosdr-capture".into())
            .spawn(move || capture.run())?;

        Ok(Self {
            capture_tx,
            dsp_tx,
            frames: frame_rx,
            events: event_rx,
            shared,
            capture_thread: Some(capture_thread),
            dsp_thread: Some(dsp_thread),
            center_frequency,
            sample_rate,
            ppm,
            fft_size: config.fft_size,
            scanning: false,
        })
    }

    fn call(&self, op: RadioOp) -> Result<Reply, SampleError> {
        let (reply_tx, reply_rx) = bounded(1);

        self.capture_tx
            .send(CaptureCommand::Radio(op, reply_tx))
            .map_err(|_| stopped())?;

        reply_rx.recv().map_err(|_| stopped())?
    }

    /// Returns the frequency the radio was last tuned to, in hertz.
    pub fn center_frequency(&self) -> u32 {
        self.center_frequency
    }

    /// Returns the sample rate of the radio in samples per second.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Returns the frequency correction last applied, in parts per million.
    pub fn freq_correction(&self) -> i32 {
        self.ppm
    }

    /// Tunes the radio to `frequency` hertz.
    pub fn set_center_frequency(&mut self, frequency: u32) -> Result<(), SampleError> {
        self.call(RadioOp::SetCenterFrequency(frequency))?;
        self.center_frequency = frequency;
        Ok(())
    }

    /// Sets the sample rate of the radio.
    pub fn set_sample_rate(&mut self, rate: u32) -> Result<(), SampleError> {
        self.call(RadioOp::SetSampleRate(rate))?;
        self.sample_rate = rate;
        Ok(())
    }

    /// Sets the frequency correction in parts per million.
    pub fn set_freq_correction(&mut self, ppm: i32) -> Result<(), SampleError> {
        self.call(RadioOp::SetFreqCorrection(ppm))?;
        self.ppm = ppm;
        Ok(())
    }

    /// Selects a manual tuner gain, in tenths of a decibel.
    pub fn set_manual_gain(&mut self, gain: i32) -> Result<(), SampleError> {
        self.call(RadioOp::SetManualGain(gain)).map(|_| ())
    }

    /// Switches the tuner to automatic gain.
    pub fn set_auto_gain(&mut self) -> Result<(), SampleError> {
        self.call(RadioOp::SetAutoGain).map(|_| ())
    }

    /// Returns the gains the tuner supports, in tenths of a decibel.
    pub fn supported_gains(&self) -> Result<Vec<i32>, SampleError> {
        match self.call(RadioOp::SupportedGains)? {
            Reply::Gains(gains) => Ok(gains),
            Reply::Done => Ok(Vec::new()),
        }
    }

    /// Sets the demodulation mode.
    pub fn set_mode(&mut self, mode: DemodMode) {
        let _ = self.dsp_tx.send(DspCommand::SetMode(mode));
    }

    /// Sets the FFT size. Frames of another size are ignored from now on.
    pub fn set_fft_size(&mut self, size: usize) {
        self.fft_size = size;
        let _ = self.dsp_tx.send(DspCommand::SetFftSize(size));
    }

    /// Sets the squelch threshold in dBFS, or switches the squelch off with `None`.
    pub fn set_squelch(&mut self, threshold: Option<f32>) {
        let _ = self.dsp_tx.send(DspCommand::SetSquelch(threshold));
    }

    /// Tells the engine whether a scan is running, which pauses recording.
    pub fn set_scanning(&mut self, scanning: bool) {
        if scanning != self.scanning {
            self.scanning = scanning;
            let _ = self.dsp_tx.send(DspCommand::SetScanning(scanning));
        }
    }

    /// Starts writing the raw samples to the file `path`.
    pub fn start_recording(&mut self, path: &str) -> Result<()> {
        let recorder = IqRecorder::create(path)?;
        self.dsp_tx
            .send(DspCommand::StartRecording(recorder))
            .map_err(|_| anyhow!("The signal thread has stopped"))
    }

    /// Finishes the recording and returns the number of samples written.
    pub fn stop_recording(&mut self) -> Result<u64, String> {
        let (reply_tx, reply_rx) = bounded(1);

        self.dsp_tx
            .send(DspCommand::StopRecording(reply_tx))
            .map_err(|_| "The signal thread has stopped".to_string())?;

        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "The signal thread did not answer".to_string())?
    }

    /// Plays `source` instead of the radio until it ends or [`stop_playback`](Self::stop_playback)
    /// is called.
    pub fn start_playback(&mut self, source: IqFileSource) {
        let _ = self.capture_tx.send(CaptureCommand::StartPlayback(source));
    }

    /// Stops playback and goes back to the radio.
    pub fn stop_playback(&mut self) {
        let _ = self.capture_tx.send(CaptureCommand::StopPlayback);
    }

    /// Number of samples of the recording played so far.
    pub fn played_samples(&self) -> u64 {
        self.shared.played.load(Ordering::Relaxed)
    }

    /// Number of blocks dropped because the DSP thread fell behind.
    pub fn dropped_blocks(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Waits up to `timeout` for a current spectrum and returns the newest one. Frames that
    /// belong to an earlier tuning, rate or FFT size are skipped.
    pub fn next_frame(&mut self, timeout: Duration) -> Option<Frame> {
        let deadline = Instant::now() + timeout;
        let mut latest = None;

        loop {
            let wait = if latest.is_some() {
                Duration::ZERO
            } else {
                deadline.saturating_duration_since(Instant::now())
            };

            match self.frames.recv_timeout(wait) {
                Ok(frame) => {
                    let current = frame.epoch == self.shared.epoch.load(Ordering::SeqCst)
                        && frame.spectrum.len() == self.fft_size;
                    if current {
                        latest = Some(frame);
                    }
                }
                Err(_) => break,
            }
        }

        latest
    }

    /// Returns the events that arrived since the last call.
    pub fn take_events(&mut self) -> Vec<EngineEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.capture_tx.send(CaptureCommand::Shutdown);

        // The capture thread ends first and closes the block queue, which ends the DSP thread.
        if let Some(handle) = self.capture_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.dsp_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn make_dsp() -> (Dsp, Receiver<Frame>, Receiver<f32>, Sender<Block>) {
        let (block_tx, block_rx) = bounded(BLOCK_QUEUE);
        let (_command_tx, command_rx) = unbounded();
        let (recycle_tx, _recycle_rx) = bounded(BLOCK_QUEUE);
        let (frame_tx, frame_rx) = bounded(FRAME_QUEUE);
        let (event_tx, _event_rx) = unbounded();
        let (sink, audio_rx) = AudioSink::detached(48_000);

        let dsp = Dsp::new(
            block_rx,
            command_rx,
            recycle_tx,
            frame_tx,
            event_tx,
            sink,
            EngineConfig {
                mode: DemodMode::Nfm,
                fft_size: 2048,
                squelch_db: None,
                options: ChainOptions::default(),
            },
        )
        .unwrap();

        (dsp, frame_rx, audio_rx, block_tx)
    }

    fn fm_block(epoch: u32, rate: u32, phase: &mut f32, count: usize) -> Block {
        let samples = (0..count)
            .map(|n| {
                let t = n as f32 / rate as f32;
                *phase += 2.0 * PI * 2_500.0 / rate as f32 * (2.0 * PI * 1_000.0 * t).sin();
                Complex32::from_polar(0.8, *phase)
            })
            .collect();

        Block {
            epoch,
            sample_rate: rate,
            samples,
        }
    }

    #[test]
    fn blocks_become_audio_and_a_frame() {
        let (mut dsp, frames, audio, _tx) = make_dsp();
        let mut phase = 0.0;

        for _ in 0..8 {
            dsp.process(fm_block(0, 1_024_000, &mut phase, BLOCK_SAMPLES));
        }

        // 8 blocks of 8192 samples at 1.024 MS/s are 64 ms, about 3000 audio samples.
        let received = audio.try_iter().count();
        assert!((2_500..3_500).contains(&received), "{received}");

        let frame = frames.try_recv().expect("a frame");
        assert_eq!(frame.spectrum.len(), 2048);
    }

    #[test]
    fn a_new_epoch_restarts_the_chain() {
        let (mut dsp, frames, _audio, _tx) = make_dsp();
        let mut phase = 0.0;

        dsp.process(fm_block(0, 1_024_000, &mut phase, BLOCK_SAMPLES));
        while frames.try_recv().is_ok() {}
        dsp.process(fm_block(1, 250_000, &mut phase, BLOCK_SAMPLES));

        let chain = dsp.chain.as_ref().expect("a chain");
        assert_eq!(chain.input_rate(), 250_000);
        assert_eq!(dsp.epoch, 1);
    }

    #[test]
    fn squelch_closes_on_a_quiet_channel() {
        let (mut dsp, _frames, audio, _tx) = make_dsp();
        dsp.squelch = Some(-20.0);

        let silence = |epoch| Block {
            epoch,
            sample_rate: 1_024_000,
            samples: vec![Complex32::new(1e-4, 0.0); BLOCK_SAMPLES],
        };

        for _ in 0..40 {
            dsp.process(silence(0));
        }

        let samples: Vec<f32> = audio.try_iter().collect();
        let tail = &samples[samples.len() / 2..];
        assert!(tail.iter().all(|v| v.abs() < 1e-3));
    }
}
