//! The terminal user interface: input handling, the main processing loop and rendering.
//!
//! The application is single-threaded. Every pass of the main loop handles at most one key
//! press, reads one block of samples from the radio (or from a recording during playback), feeds
//! the audio output, updates the spectrum and waterfall, and redraws the screen at the target
//! frame rate.
//!
//! Input is modal. While a prompt (frequency, gain, ppm or preset name) is open, the loop only
//! redraws and polls the keyboard, so sampling, audio and recording pause until it closes.

use crate::audio::AudioOutput;
use crate::core::{SampleError, SampleSource};
use crate::core::config::{
    AppSettings, Preset, is_reserved_name, load_presets, load_settings, save_presets, save_settings,
};
use crate::dsp::{DemodMode, Demodulator, SpectrumAnalyzer};
use crate::hardware::{IqFileSource, RtlSdrSource};
use crate::recording::IqRecorder;
use crate::scanner::{ScanConfig, Scanner};
use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use num_complex::Complex32;
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Sparkline},
};
use std::{
    collections::VecDeque,
    fs,
    io::{self, Stdout},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Default FFT size, used when the saved value is not a supported size.
const FFT_SIZE: usize = 2048;
/// Longest name that can be typed for a preset.
const PRESET_NAME_LIMIT: usize = 32;
/// Longest name that can be typed for a recording.
const RECORDING_NAME_LIMIT: usize = 48;
/// Number of spectrum lines kept as waterfall history.
const WATERFALL_ROWS: usize = 256;
/// Fallback centre frequency in hertz, used when the saved frequency is zero.
const INITIAL_FREQUENCY: u32 = 100_000_000;
/// Default IQ sample rate in samples per second.
const SAMPLE_RATE: u32 = 1_024_000;
/// Sample rates offered by the `B` key, in samples per second. All of them are within the
/// ranges the RTL2832U accepts.
const SAMPLE_RATES: [u32; 5] = [250_000, 1_024_000, 1_200_000, 2_048_000, 2_400_000];
/// How long a status message stays visible.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);
/// The status area wraps onto at most this many lines (fewer on short terminals).
const MAX_STATUS_LINES: usize = 5;
/// `settings.toml` is written at most this often while settings keep changing.
const SETTINGS_SAVE_INTERVAL: Duration = Duration::from_secs(1);
/// When the squelch is switched on, its threshold is set this far above the current level.
const SQUELCH_MARGIN_DB: f32 = 6.0;
/// Range of the squelch threshold in dBFS.
const SQUELCH_MIN_DB: f32 = -110.0;
const SQUELCH_MAX_DB: f32 = 0.0;
/// If playback falls this far behind real time (for example while a prompt was open), it resumes
/// from the current position instead of racing through the backlog.
const PLAYBACK_MAX_LAG: Duration = Duration::from_millis(250);

/// The terminal type used for all drawing.
type AppTerminal = Terminal<CrosstermBackend<Stdout>>;

/// Runs the application until the user quits.
///
/// Loads the saved settings, opens the first RTL-SDR device and the default audio output, and
/// switches the terminal to the alternate screen before running the UI loop. The terminal is
/// restored when the loop ends, whether it succeeded or failed.
pub fn run() -> Result<()> {
    let mut settings = load_settings()?;

    // Sanitise the loaded values so a hand-edited settings file cannot put the application into
    // an invalid state.
    if !matches!(settings.fft_size, 2048 | 4096 | 8192 | 16384) {
        settings.fft_size = FFT_SIZE;
    }
    if settings.frequency == 0 {
        settings.frequency = INITIAL_FREQUENCY;
    }
    settings.target_fps = settings.target_fps.clamp(5, 120);
    if !SAMPLE_RATES.contains(&settings.sample_rate) {
        settings.sample_rate = SAMPLE_RATE;
    }
    settings.ppm = settings.ppm.clamp(-999, 999);
    if !settings.volume.is_finite() {
        settings.volume = AppSettings::default().volume;
    }
    settings.volume = settings.volume.clamp(0.0, 1.0);
    if !settings.squelch_level.is_finite() {
        settings.squelch_level = AppSettings::default().squelch_level;
    }
    settings.squelch_level = settings.squelch_level.clamp(SQUELCH_MIN_DB, SQUELCH_MAX_DB);

    let mut source = RtlSdrSource::open(0, settings.frequency, settings.sample_rate)?;

    // Apply the saved frequency correction. librtlsdr retunes the device as part of this call.
    if settings.ppm != 0 {
        source.set_freq_correction(settings.ppm)?;
    }

    // Re-apply the saved manual gain, or fall back to automatic gain if this tuner does not
    // support that value.
    if settings.gain_manual {
        let supported = source.supported_gains()?;
        if supported.contains(&settings.gain) {
            source.set_manual_gain(settings.gain)?;
        } else {
            settings.gain_manual = false;
        }
    }

    let analyzer = SpectrumAnalyzer::new(settings.fft_size)?;
    let audio = AudioOutput::new()?;
    audio.set_volume(settings.volume);

    // Raw mode delivers key presses immediately; the alternate screen leaves the user's
    // terminal contents untouched.
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Restore the terminal before returning, even if the UI loop failed, and then pass on its
    // result.
    let result = run_ui(&mut terminal, source, analyzer, audio, settings);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

/// A recording that is being played back instead of the live radio.
struct Playback {
    source: IqFileSource,
    /// Frequency shown on screen, in hertz. Recordings carry no header, so it comes from the file
    /// name or, failing that, from the radio's current tuning.
    frequency: u32,
    /// Sample rate of the recording in samples per second.
    sample_rate: u32,
    total_samples: u64,
    played: u64,
    // Real-time pacing: `anchor_samples` samples had been played at `anchor_time`.
    anchor_time: Instant,
    anchor_samples: u64,
}

/// One entry in the list of recordings.
struct RecordingFile {
    path: PathBuf,
    /// Centre frequency in hertz, if the file name records it.
    frequency: Option<u32>,
    /// Sample rate in samples per second, if the file name records it.
    sample_rate: Option<u32>,
    samples: u64,
    /// Text shown in the list.
    label: String,
}

/// The open list of recordings and the selected entry.
struct FileMenu {
    files: Vec<RecordingFile>,
    selected: usize,
    /// Entry that `D` was pressed on once. A second press on the same entry deletes the file.
    confirm_delete: Option<usize>,
}

/// What the name prompt is renaming, as an index into the preset list or the recording list.
enum NameTarget {
    Preset(usize),
    Recording(usize),
}

/// Values shown in the status line that are not part of the signal display itself.
struct Readout {
    volume: f32,
    /// Squelch threshold in dBFS, or `None` while the squelch is off.
    squelch_db: Option<f32>,
    /// Current level of the channel in dBFS. Only measured while the squelch is on.
    signal_db: f32,
    /// Whether the status line, frequency axis and key hints are hidden so that the spectrum
    /// and the waterfall can use the whole screen.
    expanded: bool,
}

/// The parts of the live state that are saved in `settings.toml`, besides what the radio itself
/// reports.
struct LiveState {
    mode: DemodMode,
    fft_size: usize,
    target_fps: u32,
    gain_manual: bool,
    gain: i32,
    volume: f32,
    squelch: bool,
    squelch_level: f32,
}

/// Tracks when `settings.toml` was last written, so that quick successive changes (a held key, a
/// running scan) end up in one write.
struct SettingsSync {
    dirty: bool,
    last_saved: Instant,
}

/// Measures the achieved frame rate over windows of one second.
struct FpsCounter {
    last_update: Instant,
    frames: u32,
    fps: u32,
}

impl FpsCounter {
    fn new() -> Self {
        Self {
            last_update: Instant::now(),
            frames: 0,
            fps: 0,
        }
    }

    /// Counts one rendered frame and returns the most recently measured rate in frames per second.
    fn tick(&mut self) -> u32 {
        self.frames += 1;

        let elapsed = self.last_update.elapsed();
        if elapsed >= Duration::from_secs(1) {
            self.fps = (self.frames as f64 / elapsed.as_secs_f64()).round() as u32;
            self.frames = 0;
            self.last_update = Instant::now();
        }

        self.fps
    }
}

/// The main loop: handles input, reads and processes samples and redraws the screen until the
/// user quits.
fn run_ui(
    terminal: &mut AppTerminal,
    mut source: RtlSdrSource,
    mut analyzer: SpectrumAnalyzer,
    audio: AudioOutput,
    mut settings: AppSettings,
) -> Result<()> {
    // Signal processing and display state.
    let mut fft_size = settings.fft_size;
    let mut samples = vec![Complex32::new(0.0, 0.0); fft_size];
    let mut waterfall: VecDeque<Vec<f32>> = VecDeque::new();
    let mut spectrum = vec![-100.0; fft_size];
    let mut demod_mode = parse_mode(&settings.mode).unwrap_or(DemodMode::Am);
    let mut demodulator = Demodulator::new(demod_mode, source.sample_rate());
    let mut resample_phase = 0_u64;
    let mut audio_filter = 0.0_f32;
    let mut audio_samples = Vec::with_capacity(256);
    let mut fps_counter = FpsCounter::new();
    let mut target_fps = settings.target_fps;
    let mut next_frame = Instant::now();

    // State of the modal prompts (frequency, gain, ppm and preset name) and of the scanner.
    let mut editing_frequency = false;
    let mut frequency_input = String::new();
    let mut editing_ppm = false;
    let mut ppm_input = String::new();
    // The current status message, the last value seen and when it appeared (see the expiry
    // logic in the main loop).
    let mut message = String::new();
    let mut last_message = String::new();
    let mut message_changed = Instant::now();
    // 0: not setting up a scan, 1: waiting for the start frequency, 2: waiting for the end
    // frequency. The frequency prompt is reused for both.
    let mut scan_setup_stage = 0u8;
    let mut scan_start_hz: Option<u32> = None;
    let mut editing_gain = false;
    let mut gain_values = source.supported_gains()?;
    let mut gain_index = gain_values
        .iter()
        .position(|gain| *gain == settings.gain)
        .unwrap_or(gain_values.len() / 2);
    let mut gain_manual = settings.gain_manual;
    let mut current_gain = if gain_manual { settings.gain } else { 0i32 };

    let mut recorder: Option<IqRecorder> = None;
    // Volume and squelch. The squelch measures the level of the channel around the centre
    // frequency and mutes the audio below the threshold, with a short hold time.
    let mut volume = settings.volume;
    let mut squelch_enabled = settings.squelch;
    let mut squelch_level = settings.squelch_level;
    let mut signal_level = -120.0f32;
    let mut squelch_hold = 0u32;
    let mut squelch_gate = if squelch_enabled { 0.0f32 } else { 1.0f32 };
    // Space hides the status line, axis and key hints and gives their rows to the plots.
    let mut expanded = false;
    let mut settings_sync = SettingsSync {
        dirty: false,
        last_saved: Instant::now(),
    };
    // Playback of a recorded IQ file instead of the live radio, and the list used to pick one.
    let mut playback: Option<Playback> = None;
    let mut was_playing = false;
    let mut file_menu: Option<FileMenu> = None;
    let mut scanner: Option<Scanner> = None;
    // Set after every retune. The next block may still contain samples taken before the tuner
    // settled, so it is discarded.
    let mut scan_discard_block = false;

    // Preset list and the state of its menu.
    let mut presets = load_presets()?;
    let mut preset_selected = 0usize;
    let mut show_presets = false;
    let mut editing_preset_name = false;
    let mut preset_name_input = String::new();
    let mut name_target: Option<NameTarget> = None;

    // Each pass persists any changed settings, then runs whichever input mode is active.
    loop {
        let live = LiveState {
            mode: demod_mode,
            fft_size,
            target_fps,
            gain_manual,
            gain: current_gain,
            volume,
            squelch: squelch_enabled,
            squelch_level,
        };
        sync_settings(&mut settings, &source, &live, &mut settings_sync, false)?;

        // What the display and the signal path currently show: the recording during playback,
        // otherwise the radio.
        let playing = playback.is_some();
        let view_frequency = playback
            .as_ref()
            .map_or(source.center_frequency(), |play| play.frequency);
        let view_rate = playback
            .as_ref()
            .map_or(source.sample_rate(), |play| play.sample_rate);

        // Switching between the radio and a recording starts the signal path from a clean state.
        if playing != was_playing {
            was_playing = playing;
            demodulator = Demodulator::new(demod_mode, view_rate);
            audio_filter = 0.0;
            resample_phase = 0;
            spectrum.fill(-100.0);
            waterfall.clear();

            if !playing {
                // The radio was not read during playback, so drop what piled up meanwhile.
                source.flush_buffer();
            }
        }

        // Status indicator: playback position, or recording.
        let activity = match (&playback, recorder.is_some()) {
            (Some(play), _) => format!(
                "PLAY {}/{}",
                format_duration(play.played / u64::from(play.sample_rate)),
                format_duration(play.total_samples / u64::from(play.sample_rate)),
            ),
            (None, true) => "REC".to_string(),
            (None, false) => String::new(),
        };

        let readout = Readout {
            volume,
            squelch_db: squelch_enabled.then_some(squelch_level),
            signal_db: signal_level,
            expanded,
        };

        // Prompt: preset name. Sampling is paused while it is open.
        if editing_preset_name {
            let gain_label = if gain_manual {
                format!("{:.1} dB", current_gain as f32 / 10.0)
            } else {
                "AUTO".to_string()
            };

            draw_ui(
                terminal,
                &spectrum,
                &waterfall,
                view_frequency,
                view_rate,
                fft_size,
                false,
                "",
                &message,
                &gain_label,
                false,
                "",
                demod_mode,
                &mut fps_counter,
                target_fps,
                &mut next_frame,
                &presets,
                preset_selected,
                show_presets,
                &activity,
                true,
                &preset_name_input,
                source.freq_correction(),
                false,
                file_menu.as_ref(),
                &readout,
            )?;

            let name_limit = match name_target {
                Some(NameTarget::Recording(_)) => RECORDING_NAME_LIMIT,
                _ => PRESET_NAME_LIMIT,
            };

            if event::poll(Duration::from_millis(50))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        match key.code {
                            KeyCode::Esc => {
                                editing_preset_name = false;
                                preset_name_input.clear();
                                name_target = None;
                                message.clear();
                            }
                            KeyCode::Backspace => {
                                preset_name_input.pop();
                            }
                            KeyCode::Char(c)
                                if !c.is_control()
                                    && preset_name_input.chars().count() < name_limit =>
                            {
                                preset_name_input.push(c);
                            }
                            KeyCode::Enter => {
                                let name = preset_name_input.trim().to_string();

                                if name.is_empty() {
                                    message = "Name cannot be empty".into();
                                } else if let Some(NameTarget::Recording(index)) = name_target {
                                    let renamed = file_menu
                                        .as_ref()
                                        .and_then(|menu| menu.files.get(index))
                                        .map(|file| rename_recording(&file.path, &name));

                                    match renamed {
                                        Some(Err(error)) => message = error,
                                        Some(Ok(())) => {
                                            if let Some(menu) = file_menu.as_mut() {
                                                menu.files = list_recordings();
                                                menu.selected = menu
                                                    .selected
                                                    .min(menu.files.len().saturating_sub(1));
                                                menu.confirm_delete = None;
                                            }
                                            message = "Recording renamed".into();
                                            editing_preset_name = false;
                                            preset_name_input.clear();
                                            name_target = None;
                                        }
                                        None => {
                                            editing_preset_name = false;
                                            preset_name_input.clear();
                                            name_target = None;
                                        }
                                    }
                                } else if is_reserved_name(&name) {
                                    message = "\"Default\" is a reserved name".into();
                                } else {
                                    if let Some(NameTarget::Preset(index)) = name_target {
                                        if let Some(preset) = presets.get_mut(index) {
                                            preset.name = name;
                                        }
                                    }

                                    match save_presets(&presets) {
                                        Ok(()) => {
                                            message = "Preset saved".into();
                                            editing_preset_name = false;
                                            preset_name_input.clear();
                                            name_target = None;
                                        }
                                        Err(error) => {
                                            message = error.to_string();
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            continue;
        }

        // Prompt: manual gain. Left/Right choose a value, Enter applies it and A selects automatic
        // gain.
        if editing_gain {
            let gain_preview = gain_values
                .get(gain_index)
                .map(|g| format!("{:.1} dB", *g as f32 / 10.0))
                .unwrap_or_else(|| "N/A".into());

            let gain_label = if gain_manual {
                format!("{:.1} dB", current_gain as f32 / 10.0)
            } else {
                "AUTO".into()
            };
            draw_ui(
                terminal,
                &spectrum,
                &waterfall,
                view_frequency,
                view_rate,
                fft_size,
                false,
                "",
                &message,
                &gain_label,
                true,
                &gain_preview,
                demod_mode,
                &mut fps_counter,
                target_fps,
                &mut next_frame,
                &presets,
                preset_selected,
                show_presets,
                &activity,
                editing_preset_name,
                &preset_name_input,
                source.freq_correction(),
                false,
                None,
                &readout,
            )?;

            if event::poll(Duration::from_millis(50))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        match key.code {
                            KeyCode::Esc => {
                                editing_gain = false;
                                message.clear();
                            }
                            KeyCode::Left => {
                                gain_index = gain_index.saturating_sub(1);
                            }
                            KeyCode::Right => {
                                if gain_index + 1 < gain_values.len() {
                                    gain_index += 1;
                                }
                            }
                            KeyCode::Enter => {
                                if let Some(&gain) = gain_values.get(gain_index) {
                                    match source.set_manual_gain(gain) {
                                        Ok(()) => {
                                            current_gain = gain;
                                            gain_manual = true;
                                            editing_gain = false;
                                            message.clear();
                                        }
                                        Err(error) => message = error.to_string(),
                                    }
                                }
                            }
                            KeyCode::Char('a') | KeyCode::Char('A') => {
                                match source.set_auto_gain() {
                                    Ok(()) => {
                                        gain_manual = false;
                                        editing_gain = false;
                                        message.clear();
                                    }
                                    Err(error) => message = error.to_string(),
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            continue;
        }

        // Prompt: frequency in hertz. Also used to enter the scan start and end frequencies.
        if editing_frequency {
            let gain_label = if gain_manual {
                format!("{:.1} dB", current_gain as f32 / 10.0)
            } else {
                "AUTO".to_string()
            };
            draw_ui(
                terminal,
                &spectrum,
                &waterfall,
                view_frequency,
                view_rate,
                fft_size,
                true,
                &frequency_input,
                &message,
                &gain_label,
                false,
                "",
                demod_mode,
                &mut fps_counter,
                target_fps,
                &mut next_frame,
                &presets,
                preset_selected,
                show_presets,
                &activity,
                editing_preset_name,
                &preset_name_input,
                source.freq_correction(),
                false,
                None,
                &readout,
            )?;

            if event::poll(Duration::from_millis(50))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        match key.code {
                            KeyCode::Esc => {
                                editing_frequency = false;
                                frequency_input.clear();
                                scan_setup_stage = 0;
                                scan_start_hz = None;
                                message.clear();
                            }

                            KeyCode::Backspace => {
                                frequency_input.pop();
                            }

                            KeyCode::Char(c)
                                if c.is_ascii_digit() && frequency_input.len() < 10 =>
                            {
                                frequency_input.push(c);
                            }

                            KeyCode::Enter => match frequency_input.parse::<u32>() {
                                Ok(frequency) if frequency > 0 => {
                                    if scan_setup_stage == 1 {
                                        scan_start_hz = Some(frequency);
                                        scan_setup_stage = 2;
                                        frequency_input.clear();
                                        message = "SCAN END FREQUENCY (Hz)".into();
                                    } else if scan_setup_stage == 2 {
                                        let start_hz = scan_start_hz.unwrap_or(0);

                                        if frequency <= start_hz {
                                            message = "END MUST BE ABOVE START".into();
                                        } else {
                                            let config = ScanConfig {
                                                start_hz,
                                                end_hz: frequency,
                                                // Fixed for now: 100 kHz steps, -45 dB threshold.
                                                step_hz: 100_000,
                                                threshold_db: -45.0,
                                            };

                                            match Scanner::new(config) {
                                                Ok(mut new_scanner) => {
                                                    match source.set_center_frequency(start_hz) {
                                                        Ok(()) => {
                                                            new_scanner.start();
                                                            scanner = Some(new_scanner);
                                                            scan_discard_block = true;
                                                            scan_setup_stage = 0;
                                                            scan_start_hz = None;
                                                            editing_frequency = false;
                                                            frequency_input.clear();
                                                            spectrum.fill(-100.0);
                                                            waterfall.clear();
                                                            message = format!(
                                                                "SCAN {:.2}-{:.2} MHz",
                                                                start_hz as f64 / 1_000_000.0,
                                                                frequency as f64 / 1_000_000.0
                                                            );
                                                        }
                                                        Err(error) => {
                                                            message = error.to_string();
                                                        }
                                                    }
                                                }
                                                Err(error) => message = error,
                                            }
                                        }
                                    } else {
                                        match source.set_center_frequency(frequency) {
                                            Ok(()) => {
                                                editing_frequency = false;
                                                frequency_input.clear();
                                                message.clear();
                                                spectrum.fill(-100.0);
                                                waterfall.clear();
                                            }
                                            Err(error) => message = error.to_string(),
                                        }
                                    }
                                }
                                _ => {
                                    message = "ENTER A VALID FREQUENCY IN HZ".into();
                                }
                            },

                            _ => {}
                        }
                    }
                }
            }

            continue;
        }

        // Prompt: frequency correction in ppm. Accepts digits and a leading minus sign.
        if editing_ppm {
            let gain_label = if gain_manual {
                format!("{:.1} dB", current_gain as f32 / 10.0)
            } else {
                "AUTO".to_string()
            };
            draw_ui(
                terminal,
                &spectrum,
                &waterfall,
                view_frequency,
                view_rate,
                fft_size,
                false,
                &ppm_input,
                &message,
                &gain_label,
                false,
                "",
                demod_mode,
                &mut fps_counter,
                target_fps,
                &mut next_frame,
                &presets,
                preset_selected,
                show_presets,
                &activity,
                editing_preset_name,
                &preset_name_input,
                source.freq_correction(),
                true,
                None,
                &readout,
            )?;

            if event::poll(Duration::from_millis(50))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        match key.code {
                            KeyCode::Esc => {
                                editing_ppm = false;
                                ppm_input.clear();
                                message.clear();
                            }
                            KeyCode::Backspace => {
                                ppm_input.pop();
                            }
                            KeyCode::Char('-') if ppm_input.is_empty() => {
                                ppm_input.push('-');
                            }
                            KeyCode::Char(c) if c.is_ascii_digit() && ppm_input.len() < 4 => {
                                ppm_input.push(c);
                            }
                            KeyCode::Enter => match ppm_input.parse::<i32>() {
                                Ok(value) if (-999..=999).contains(&value) => {
                                    match source.set_freq_correction(value) {
                                        Ok(()) => {
                                            editing_ppm = false;
                                            ppm_input.clear();
                                            message.clear();
                                        }
                                        Err(error) => message = error.to_string(),
                                    }
                                }
                                _ => message = "ENTER PPM FROM -999 TO 999".into(),
                            },
                            _ => {}
                        }
                    }
                }
            }

            continue;
        }

        // Show a message for a few seconds and then clear it. Messages are left alone while a
        // scan runs, because the scanner keeps replacing its progress message.
        if message != last_message {
            last_message = message.clone();
            message_changed = Instant::now();
        } else if !message.is_empty()
            && scanner.is_none()
            && message_changed.elapsed() > MESSAGE_TIMEOUT
        {
            message.clear();
            last_message.clear();
        }

        // Normal mode: only check whether a key is waiting. Waiting here would cap the sample
        // throughput, and the read below already paces the loop (it blocks on the radio and
        // sleeps during playback).
        if event::poll(Duration::ZERO)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        // Recording list keys. While the list is open it takes all input.
                        KeyCode::Esc if file_menu.is_some() => {
                            file_menu = None;
                        }
                        KeyCode::Up if file_menu.is_some() => {
                            if let Some(menu) = file_menu.as_mut() {
                                menu.selected = menu.selected.saturating_sub(1);
                                menu.confirm_delete = None;
                            }
                        }
                        KeyCode::Down if file_menu.is_some() => {
                            if let Some(menu) = file_menu.as_mut() {
                                if !menu.files.is_empty() {
                                    menu.selected = (menu.selected + 1).min(menu.files.len() - 1);
                                }
                                menu.confirm_delete = None;
                            }
                        }
                        KeyCode::Enter if file_menu.is_some() => {
                            let chosen = file_menu
                                .as_ref()
                                .and_then(|menu| menu.files.get(menu.selected))
                                .map(|file| {
                                    (
                                        file.path.clone(),
                                        file.frequency,
                                        file.sample_rate,
                                        file.samples,
                                    )
                                });

                            if recorder.is_some() {
                                message = "Stop recording first".into();
                                file_menu = None;
                            } else if let Some((path, file_frequency, file_rate, total_samples)) =
                                chosen
                            {
                                // Files without the details in their name are assumed to use the
                                // default rate and the radio's current frequency.
                                let rate = file_rate.unwrap_or(SAMPLE_RATE);
                                let frequency =
                                    file_frequency.unwrap_or(source.center_frequency());

                                match IqFileSource::open(&path, rate) {
                                    Ok(opened) => {
                                        // A scan would retune the radio, which playback ignores.
                                        scanner = None;
                                        scan_discard_block = false;

                                        playback = Some(Playback {
                                            source: opened,
                                            frequency,
                                            sample_rate: rate,
                                            total_samples,
                                            played: 0,
                                            anchor_time: Instant::now(),
                                            anchor_samples: 0,
                                        });
                                        file_menu = None;
                                        message.clear();
                                        // Let the top of the loop reset the signal path first.
                                        continue;
                                    }
                                    Err(error) => message = error.to_string(),
                                }
                            }
                        }
                        // E: rename the selected recording. Its frequency and sample rate stay in the
                        // file name, because playback needs them.
                        KeyCode::Char('e') | KeyCode::Char('E') | KeyCode::Char('d') | KeyCode::Char('D')
                            if file_menu.is_some() && recorder.is_some() =>
                        {
                            // The file being recorded is in the list, so it must stay as it is.
                            message = "Stop recording first".into();
                        }
                        KeyCode::Char('e') | KeyCode::Char('E') if file_menu.is_some() => {
                            let selected = file_menu.as_ref().and_then(|menu| {
                                menu.files
                                    .get(menu.selected)
                                    .map(|file| (menu.selected, recording_file_name(&file.path)))
                            });

                            if let Some((index, name)) = selected {
                                preset_name_input = recording_title(&name).to_string();
                                name_target = Some(NameTarget::Recording(index));
                                editing_preset_name = true;
                                message.clear();
                            }
                        }
                        // D: delete the selected recording. A recording cannot be recovered, so the
                        // key has to be pressed twice on the same entry.
                        KeyCode::Char('d') | KeyCode::Char('D') if file_menu.is_some() => {
                            if let Some(menu) = file_menu.as_mut() {
                                if let Some(file) = menu.files.get(menu.selected) {
                                    if menu.confirm_delete == Some(menu.selected) {
                                        match fs::remove_file(&file.path) {
                                            Ok(()) => message = "Recording deleted".into(),
                                            Err(error) => message = error.to_string(),
                                        }

                                        menu.files = list_recordings();
                                        menu.selected =
                                            menu.selected.min(menu.files.len().saturating_sub(1));
                                        menu.confirm_delete = None;
                                    } else {
                                        menu.confirm_delete = Some(menu.selected);
                                        message = "Press D again to delete".into();
                                    }
                                }
                            }
                        }
                        // Anything else is ignored while the list is open.
                        _ if file_menu.is_some() => {}
                        // The radio is not used during playback, so its controls are disabled.
                        KeyCode::Char(
                            'f' | 'F' | 'g' | 'G' | 'b' | 'B' | 'c' | 'C' | 'v' | 'V' | 'r' | 'R'
                            | 'p' | 'P' | 's' | 'S',
                        ) if playback.is_some() => {
                            message = "Stop playback first (L)".into();
                        }
                        // L: open the list of recordings, or stop playback and go back to the
                        // radio.
                        KeyCode::Char('l') | KeyCode::Char('L') if !show_presets => {
                            if playback.is_some() {
                                playback = None;
                                message = "Playback stopped".into();
                                continue;
                            }

                            file_menu = Some(FileMenu {
                                files: list_recordings(),
                                selected: 0,
                                confirm_delete: None,
                            });
                            message.clear();
                        }
                        // Preset menu keys. They apply only while the menu is open.
                        KeyCode::Esc if show_presets => {
                            show_presets = false;
                            message.clear();
                        }
                        KeyCode::Up if show_presets => {
                            preset_selected = preset_selected.saturating_sub(1);
                        }
                        KeyCode::Down if show_presets => {
                            if !presets.is_empty() {
                                preset_selected = (preset_selected + 1).min(presets.len() - 1);
                            }
                        }
                        KeyCode::Char('s') | KeyCode::Char('S') if show_presets => {
                            presets.push(capture_preset(
                                next_preset_name(&presets),
                                &source,
                                demod_mode,
                                fft_size,
                                target_fps,
                                gain_manual,
                                current_gain,
                            ));
                            preset_selected = presets.len() - 1;

                            match save_presets(&presets) {
                                Ok(()) => message = "Preset saved".into(),
                                Err(error) => message = error.to_string(),
                            }
                        }
                        KeyCode::Char('e') | KeyCode::Char('E') if show_presets => {
                            if let Some(preset) = presets.get(preset_selected) {
                                if preset.builtin {
                                    message = "Default cannot be renamed".into();
                                } else {
                                    preset_name_input = preset.name.clone();
                                    name_target = Some(NameTarget::Preset(preset_selected));
                                    editing_preset_name = true;
                                    message.clear();
                                }
                            }
                        }
                        KeyCode::Char('d') | KeyCode::Char('D') if show_presets => {
                            if presets.get(preset_selected).is_some_and(|preset| preset.builtin) {
                                message = "Default cannot be deleted".into();
                            } else if preset_selected < presets.len() {
                                presets.remove(preset_selected);

                                if presets.is_empty() {
                                    preset_selected = 0;
                                } else {
                                    preset_selected = preset_selected.min(presets.len() - 1);
                                }

                                match save_presets(&presets) {
                                    Ok(()) => message = "Preset deleted".into(),
                                    Err(error) => message = error.to_string(),
                                }
                            }
                        }
                        KeyCode::Enter if show_presets => {
                            if let Some(preset) = presets.get(preset_selected).cloned() {
                                gain_values = source.supported_gains()?;
                                let previous_rate = source.sample_rate();

                                match resolve_preset(&preset, &gain_values) {
                                    Err(error) => message = error,
                                    Ok(plan)
                                        if recorder.is_some()
                                            && plan.sample_rate != previous_rate =>
                                    {
                                        message = "Stop recording first".into();
                                    }
                                    Ok(plan) => match tune_radio(&mut source, &preset, &plan) {
                                        Err(error) => message = error.to_string(),
                                        Ok(()) => {
                                            // A running scan would retune the radio again on its
                                            // next step, undoing the preset.
                                            scanner = None;
                                            scan_discard_block = false;

                                            demod_mode = plan.mode;
                                            demodulator =
                                                Demodulator::new(plan.mode, source.sample_rate());
                                            audio_filter = 0.0;
                                            resample_phase = 0;
                                            if plan.sample_rate != previous_rate {
                                                // librtlsdr may print to stderr on a rate change.
                                                terminal.clear()?;
                                            }

                                            gain_manual = plan.gain_manual;
                                            if plan.gain_manual {
                                                current_gain = plan.gain;
                                                if let Some(index) = gain_values
                                                    .iter()
                                                    .position(|gain| *gain == plan.gain)
                                                {
                                                    gain_index = index;
                                                }
                                            }

                                            target_fps = plan.target_fps;
                                            next_frame = Instant::now();

                                            if plan.fft_size != fft_size {
                                                fft_size = plan.fft_size;
                                                analyzer = SpectrumAnalyzer::new(fft_size)?;
                                                samples = vec![Complex32::new(0.0, 0.0); fft_size];
                                            }
                                            spectrum = vec![-100.0; fft_size];
                                            waterfall.clear();

                                            show_presets = false;
                                            message = if plan.gain_unsupported {
                                                "Gain not supported, using AUTO".into()
                                            } else {
                                                String::new()
                                            };
                                        }
                                    },
                                }
                            }
                        }
                        // V: start entering a scan range, or stop a running scan.
                        KeyCode::Char('v') | KeyCode::Char('V') => {
                            if scanner.is_some() {
                                let found =
                                    scanner.as_ref().map(|scan| scan.found().len()).unwrap_or(0);

                                scanner = None;
                                scan_discard_block = false;
                                message = format!("SCAN STOPPED: {found} hits");
                            } else {
                                scan_setup_stage = 1;
                                scan_start_hz = None;
                                frequency_input.clear();
                                editing_frequency = true;
                                message = "SCAN START FREQUENCY (Hz)".into();
                            }
                        }
                        // N: switch the squelch on or off. Switching it on sets the threshold a few
                        // dB above the current level, so tune to an empty channel first.
                        KeyCode::Char('n') | KeyCode::Char('N') if !show_presets => {
                            squelch_enabled = !squelch_enabled;

                            if squelch_enabled {
                                signal_level = channel_level(&spectrum, view_rate, demod_mode);
                                squelch_level = (signal_level + SQUELCH_MARGIN_DB)
                                    .clamp(SQUELCH_MIN_DB, SQUELCH_MAX_DB);
                                squelch_hold = 0;
                                squelch_gate = 0.0;
                                message = format!("Squelch {squelch_level:.0} dB");
                            } else {
                                message = "Squelch off".into();
                            }
                        }
                        // Left and right: squelch threshold in 1 dB steps.
                        KeyCode::Left if squelch_enabled => {
                            squelch_level = (squelch_level - 1.0).max(SQUELCH_MIN_DB);
                        }
                        KeyCode::Right if squelch_enabled => {
                            squelch_level = (squelch_level + 1.0).min(SQUELCH_MAX_DB);
                        }
                        // Up and down: volume in steps of 5 %.
                        KeyCode::Up => {
                            volume = (((volume * 20.0).round() + 1.0) / 20.0).min(1.0);
                            audio.set_volume(volume);
                        }
                        KeyCode::Down => {
                            volume = (((volume * 20.0).round() - 1.0) / 20.0).max(0.0);
                            audio.set_volume(volume);
                        }
                        // Q or Esc: quit. While the preset menu is open, Esc closes it instead.
                        KeyCode::Char('q') | KeyCode::Esc if !show_presets => break,
                        // P: open the preset menu.
                        KeyCode::Char('p') | KeyCode::Char('P') => {
                            if !presets.is_empty() {
                                preset_selected = preset_selected.min(presets.len() - 1);
                            } else {
                                preset_selected = 0;
                            }
                            show_presets = true;
                        }
                        // S: save the complete current setup as a new preset.
                        KeyCode::Char('s') | KeyCode::Char('S') if !show_presets => {
                            presets.push(capture_preset(
                                next_preset_name(&presets),
                                &source,
                                demod_mode,
                                fft_size,
                                target_fps,
                                gain_manual,
                                current_gain,
                            ));
                            match save_presets(&presets) {
                                Ok(()) => message = "Preset saved".into(),
                                Err(error) => message = error.to_string(),
                            }
                        }
                        // R: start or stop recording raw IQ samples, see `recording_filename`.
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            if let Some(active) = recorder.take() {
                                let count = active.samples_written();
                                match active.finish() {
                                    Ok(()) => message = format!("Recording saved: {count} samples"),
                                    Err(error) => message = error.to_string(),
                                }
                            } else {
                                let stamp = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs();
                                let filename = recording_filename(
                                    stamp,
                                    source.center_frequency(),
                                    source.sample_rate(),
                                );
                                match IqRecorder::create(&filename) {
                                    Ok(new_recorder) => {
                                        recorder = Some(new_recorder);
                                        message = format!("REC: {filename}");
                                    }
                                    Err(error) => message = error.to_string(),
                                }
                            }
                        }
                        // F: enter a frequency.
                        KeyCode::Char('f') | KeyCode::Char('F') => {
                            editing_frequency = true;
                            frequency_input.clear();
                            message.clear();
                            continue;
                        }
                        // G: choose the tuner gain.
                        KeyCode::Char('g') | KeyCode::Char('G') => {
                            gain_values = source.supported_gains()?;
                            if !gain_values.is_empty() {
                                gain_index = gain_values.len() / 2;
                                editing_gain = true;
                                message.clear();
                            } else {
                                message = "No gain values available".into();
                            }
                            continue;
                        }
                        // + and -: change the target frame rate by 5 FPS (range 5 to 120).
                        KeyCode::Char('+') | KeyCode::Char('=') => {
                            target_fps = (target_fps + 5).min(120);
                            next_frame = Instant::now();
                        }
                        KeyCode::Char('-') | KeyCode::Char('_') => {
                            target_fps = target_fps.saturating_sub(5).max(5);
                            next_frame = Instant::now();
                        }
                        // C: enter the frequency correction in ppm.
                        KeyCode::Char('c') | KeyCode::Char('C') => {
                            editing_ppm = true;
                            ppm_input.clear();
                            message.clear();
                            continue;
                        }
                        // B: cycle through the supported sample rates.
                        KeyCode::Char('b') | KeyCode::Char('B') => {
                            if recorder.is_some() {
                                // A recording has no header, so its sample rate must not change.
                                message = "Stop recording first".into();
                            } else {
                                let next = next_sample_rate(source.sample_rate());

                                match source.set_sample_rate(next) {
                                    Ok(()) => {
                                        demodulator = Demodulator::new(demod_mode, next);
                                        audio_filter = 0.0;
                                        resample_phase = 0;
                                        spectrum.fill(-100.0);
                                        waterfall.clear();
                                        if scanner.is_some() {
                                            scan_discard_block = true;
                                        }
                                        // librtlsdr may print the exact rate to stderr, which
                                        // would be left on screen. Repaint everything.
                                        terminal.clear()?;
                                        message = format!("Rate {}", format_sample_rate(next));
                                    }
                                    Err(error) => message = error.to_string(),
                                }
                            }
                        }
                        // X: cycle through the supported FFT sizes.
                        KeyCode::Char('x') | KeyCode::Char('X') => {
                            fft_size = match fft_size {
                                2048 => 4096,
                                4096 => 8192,
                                8192 => 16384,
                                _ => 2048,
                            };

                            analyzer = SpectrumAnalyzer::new(fft_size)?;
                            samples = vec![Complex32::new(0.0, 0.0); fft_size];
                            spectrum = vec![-100.0; fft_size];
                            waterfall.clear();
                            message.clear();
                        }
                        // Space: hide or show the status line, axis and key hints. The spectrum and
                        // the waterfall grow into the freed rows.
                        KeyCode::Char(' ') if !show_presets => {
                            expanded = !expanded;
                        }
                        // M: cycle through the demodulation modes.
                        KeyCode::Char('m') | KeyCode::Char('M') => {
                            demod_mode = match demod_mode {
                                DemodMode::Am => DemodMode::Nfm,
                                DemodMode::Nfm => DemodMode::Wfm,
                                DemodMode::Wfm => DemodMode::Cw,
                                DemodMode::Cw => DemodMode::Usb,
                                DemodMode::Usb => DemodMode::Lsb,
                                DemodMode::Lsb => DemodMode::Dsb,
                                DemodMode::Dsb => DemodMode::Raw,
                                DemodMode::Raw => DemodMode::Am,
                            };
                            demodulator.set_mode(demod_mode);
                            message.clear();
                        }
                        _ => {}
                    }
                }
            }
        }

        // Playback reads the recording at real-time speed. The radio read blocks until a full
        // block has arrived, which paces the loop.
        let count = if let Some(play) = playback.as_mut() {
            let due = play.anchor_time
                + Duration::from_secs_f64(
                    (play.played - play.anchor_samples) as f64 / f64::from(play.sample_rate),
                );
            let now = Instant::now();

            if due > now {
                thread::sleep(due - now);
            } else if now - due > PLAYBACK_MAX_LAG {
                // The loop was held up, for example by a prompt. Carry on from here.
                play.anchor_time = now;
                play.anchor_samples = play.played;
            }

            let read = play.source.read_samples(&mut samples)?;
            play.played += read as u64;
            read
        } else {
            source.read_samples(&mut samples)?
        };

        if count == 0 {
            // An empty read at the end of a recording means playback is over.
            if playback.is_some() {
                playback = None;
                message = "Playback finished".into();
            }
            continue;
        }

        let scanning = scanner.is_some();

        // After a retune the next block may still hold samples from the previous frequency.
        if scanning && scan_discard_block {
            scan_discard_block = false;
            continue;
        }

        // Record the raw samples as received, before any demodulation. Recording is skipped
        // during a scan, because the frequency keeps changing.
        if !scanning {
            if let Some(active) = recorder.as_mut() {
                active.write_samples(&samples[..count])?;
            }
        }

        // Spectrum of this block, computed once and used for the display and for the squelch.
        // During a scan it is only needed here while the squelch is on, because a scan
        // otherwise analyses one block per frame.
        let mut block_spectrum: Option<Vec<f32>> = None;
        if count == fft_size && (!scanning || squelch_enabled) {
            block_spectrum = Some(analyzer.process(&samples)?);
        }

        // Squelch: the audio is muted unless the channel level reaches the threshold. The gate
        // stays open for a short hold time after the level drops, so pauses in speech do not
        // chop up the audio.
        if squelch_enabled {
            if let Some(block) = block_spectrum.as_deref() {
                signal_level = channel_level(block, view_rate, demod_mode);
                let hold_blocks = ((u64::from(view_rate) * 3 / 10) / fft_size as u64).max(1) as u32;

                if signal_level >= squelch_level {
                    squelch_hold = hold_blocks;
                } else {
                    squelch_hold = squelch_hold.saturating_sub(1);
                }
            }
        }
        let squelch_open = !squelch_enabled || squelch_hold > 0;

        // Demodulate, low-pass filter, then resample for the audio device. This also runs
        // during a scan, so each frequency is heard in the selected mode while the scanner
        // dwells on it.
        let demodulated = demodulator.process(&samples[..count]);
        let input_rate = u64::from(view_rate);
        let output_rate = audio.sample_rate() as u64;

        for value in demodulated {
            // Simple anti-alias low-pass filter for the first audio version.
            audio_filter += 0.03 * (value - audio_filter);
            // Nearest-sample resampling: emit one output sample each time the accumulated phase
            // reaches the input rate.
            resample_phase += output_rate;
            if resample_phase >= input_rate {
                resample_phase -= input_rate;
                // Fade the squelch gate over a couple of milliseconds. Switching it abruptly
                // would click.
                let gate_target = if squelch_open { 1.0 } else { 0.0 };
                squelch_gate += 0.01 * (gate_target - squelch_gate);
                audio_samples.push(audio_filter * 2.0 * squelch_gate);
            }
        }

        audio.send_samples(&audio_samples);
        audio_samples.clear();

        // Scan mode: one frequency is measured per display frame.
        if scanning {
            // Keep the scan synchronized with the UI frame rate.
            if Instant::now() < next_frame {
                continue;
            }

            if count != fft_size {
                continue;
            }

            spectrum = match block_spectrum.take() {
                Some(block) => block,
                None => analyzer.process(&samples[..count])?,
            };

            // Each measured frequency becomes a new waterfall row.
            waterfall.push_back(spectrum.clone());

            if waterfall.len() > WATERFALL_ROWS {
                waterfall.pop_front();
            }

            // Measure only the central 80 % of the spectrum; the outer bins are affected by the
            // receiver's band-edge roll-off.
            let edge = fft_size / 10;
            let width = fft_size.saturating_sub(edge * 2);

            let level_db = spectrum
                .iter()
                .skip(edge)
                .take(width)
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);

            if let Some(active) = scanner.as_mut() {
                active.report_signal(level_db);
            }

            // Draw before retuning so the displayed frequency matches
            // the spectrum currently shown.
            let gain_label = if gain_manual {
                format!("{:.1} dB", current_gain as f32 / 10.0)
            } else {
                "AUTO".to_string()
            };

            draw_ui(
                terminal,
                &spectrum,
                &waterfall,
                view_frequency,
                view_rate,
                fft_size,
                false,
                "",
                &message,
                &gain_label,
                false,
                "",
                demod_mode,
                &mut fps_counter,
                target_fps,
                &mut next_frame,
                &presets,
                preset_selected,
                show_presets,
                &activity,
                editing_preset_name,
                &preset_name_input,
                source.freq_correction(),
                false,
                file_menu.as_ref(),
                &readout,
            )?;

            let next_frequency = if let Some(active) = scanner.as_mut() {
                active.advance()
            } else {
                None
            };

            if let Some(frequency) = next_frequency {
                match source.set_center_frequency(frequency) {
                    Ok(()) => {
                        scan_discard_block = true;
                        // Start the new frequency from a clean state, so the last sample of the
                        // previous one does not produce a click, and so the squelch decides
                        // afresh.
                        demodulator.reset();
                        squelch_hold = 0;
                        message = format!("SCAN {:.2} MHz", frequency as f64 / 1_000_000.0);
                    }
                    Err(error) => {
                        scanner = None;
                        scan_discard_block = false;
                        message = error.to_string();
                    }
                }
            } else {
                let found = scanner.as_ref().map(|scan| scan.found().len()).unwrap_or(0);

                scanner = None;
                scan_discard_block = false;
                message = format!("SCAN DONE: {found} hits");
            }

            continue;
        }

        // Update the spectrum and waterfall only from complete blocks.
        if let Some(block) = block_spectrum.take() {
            spectrum = block;
            waterfall.push_back(spectrum.clone());

            if waterfall.len() > WATERFALL_ROWS {
                waterfall.pop_front();
            }
        }

        let gain_label = if gain_manual {
            format!("{:.1} dB", current_gain as f32 / 10.0)
        } else {
            "AUTO".to_string()
        };
        draw_ui(
            terminal,
            &spectrum,
            &waterfall,
            view_frequency,
            view_rate,
            fft_size,
            false,
            "",
            &message,
            &gain_label,
            false,
            "",
            demod_mode,
            &mut fps_counter,
            target_fps,
            &mut next_frame,
            &presets,
            preset_selected,
            show_presets,
            &activity,
            editing_preset_name,
            &preset_name_input,
            source.freq_correction(),
            false,
            file_menu.as_ref(),
            &readout,
        )?;
    }

    // Persist the final state and finish any recording in progress.
    let live = LiveState {
        mode: demod_mode,
        fft_size,
        target_fps,
        gain_manual,
        gain: current_gain,
        volume,
        squelch: squelch_enabled,
        squelch_level,
    };
    sync_settings(&mut settings, &source, &live, &mut settings_sync, true)?;

    if let Some(active) = recorder.take() {
        active.finish()?;
    }

    Ok(())
}

/// Copies the live state into `settings` and saves `settings.toml` when something changed.
///
/// Writes happen at most once per `SETTINGS_SAVE_INTERVAL`, so the file is not rewritten on every
/// pass of the main loop or on every step of a scan. `force` writes pending changes immediately.
fn sync_settings(
    settings: &mut AppSettings,
    source: &RtlSdrSource,
    live: &LiveState,
    sync: &mut SettingsSync,
    force: bool,
) -> Result<()> {
    let changed = settings.frequency != source.center_frequency()
        || settings.mode != mode_label(live.mode)
        || settings.fft_size != live.fft_size
        || settings.target_fps != live.target_fps
        || settings.sample_rate != source.sample_rate()
        || settings.ppm != source.freq_correction()
        || settings.gain_manual != live.gain_manual
        || (live.gain_manual && settings.gain != live.gain)
        || settings.volume != live.volume
        || settings.squelch != live.squelch
        || settings.squelch_level != live.squelch_level;

    if changed {
        settings.frequency = source.center_frequency();
        settings.mode = mode_label(live.mode).to_string();
        settings.fft_size = live.fft_size;
        settings.target_fps = live.target_fps;
        settings.sample_rate = source.sample_rate();
        settings.ppm = source.freq_correction();
        settings.gain_manual = live.gain_manual;
        if live.gain_manual {
            settings.gain = live.gain;
        }
        settings.volume = live.volume;
        settings.squelch = live.squelch;
        settings.squelch_level = live.squelch_level;
        sync.dirty = true;
    }

    if sync.dirty && (force || sync.last_saved.elapsed() >= SETTINGS_SAVE_INTERVAL) {
        save_settings(settings)?;
        sync.dirty = false;
        sync.last_saved = Instant::now();
    }

    Ok(())
}

/// Captures the complete current receiver setup as a preset called `name`.
fn capture_preset(
    name: String,
    source: &RtlSdrSource,
    mode: DemodMode,
    fft_size: usize,
    target_fps: u32,
    gain_manual: bool,
    gain: i32,
) -> Preset {
    Preset {
        name,
        frequency: source.center_frequency(),
        mode: mode_label(mode).to_string(),
        fft_size,
        target_fps,
        sample_rate: source.sample_rate(),
        gain_manual,
        gain,
        builtin: false,
    }
}

/// Returns the lowest `Preset N` name that no existing preset uses.
fn next_preset_name(presets: &[Preset]) -> String {
    (1u32..)
        .map(|number| format!("Preset {number}"))
        .find(|name| !presets.iter().any(|preset| preset.name == *name))
        .unwrap_or_default()
}

/// A preset reduced to values that are safe to apply to the running receiver.
struct ResolvedPreset {
    mode: DemodMode,
    fft_size: usize,
    target_fps: u32,
    sample_rate: u32,
    gain_manual: bool,
    gain: i32,
    /// The preset asked for a manual gain that this tuner does not offer, so automatic gain is
    /// used instead.
    gain_unsupported: bool,
}

/// Validates `preset` against what this build and tuner support.
///
/// Unknown modes and a zero frequency are rejected. An unsupported FFT size or sample rate is
/// replaced by the default, the frame rate is clamped to 5..=120 and an unsupported manual gain
/// falls back to automatic gain, so a hand-edited preset cannot put the application into an
/// invalid state.
fn resolve_preset(preset: &Preset, supported_gains: &[i32]) -> Result<ResolvedPreset, String> {
    let mode = parse_mode(&preset.mode).ok_or_else(|| format!("Unknown mode: {}", preset.mode))?;

    if preset.frequency == 0 {
        return Err("Preset has no frequency".into());
    }

    let fft_size = if matches!(preset.fft_size, 2048 | 4096 | 8192 | 16384) {
        preset.fft_size
    } else {
        FFT_SIZE
    };
    let sample_rate = if SAMPLE_RATES.contains(&preset.sample_rate) {
        preset.sample_rate
    } else {
        SAMPLE_RATE
    };
    let gain_unsupported = preset.gain_manual && !supported_gains.contains(&preset.gain);

    Ok(ResolvedPreset {
        mode,
        fft_size,
        target_fps: preset.target_fps.clamp(5, 120),
        sample_rate,
        gain_manual: preset.gain_manual && !gain_unsupported,
        gain: preset.gain,
        gain_unsupported,
    })
}

/// Applies the preset's sample rate, frequency and gain setting to the radio.
fn tune_radio(
    source: &mut RtlSdrSource,
    preset: &Preset,
    resolved: &ResolvedPreset,
) -> Result<(), SampleError> {
    if resolved.sample_rate != source.sample_rate() {
        source.set_sample_rate(resolved.sample_rate)?;
    }

    source.set_center_frequency(preset.frequency)?;

    if resolved.gain_manual {
        source.set_manual_gain(resolved.gain)
    } else {
        source.set_auto_gain()
    }
}

/// Distributes items over lines of `width` columns, with one space between neighbours.
///
/// `widths` holds the width of each item. The result lists, for each line, the indices of the
/// items on it. Items wider than a line are skipped. Once `max_lines` lines are full, the
/// remaining items are dropped.
fn pack_lines(widths: &[usize], width: usize, max_lines: usize) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
    // Columns used on the last line.
    let mut used = 0usize;

    for (index, item_width) in widths.iter().copied().enumerate() {
        if item_width == 0 || item_width > width {
            continue;
        }

        let current_is_empty = lines.last().is_none_or(|line| line.is_empty());
        let needed = if current_is_empty {
            item_width
        } else {
            used + 1 + item_width
        };

        if needed <= width {
            if let Some(line) = lines.last_mut() {
                line.push(index);
            }
            used = needed;
        } else if lines.len() < max_lines {
            lines.push(vec![index]);
            used = item_width;
        } else {
            break;
        }
    }

    lines.retain(|line| !line.is_empty());
    lines
}

/// Lays out styled status items on up to `max_lines` lines of `width` columns, see `pack_lines`.
fn wrap_status(items: Vec<(String, Style)>, width: usize, max_lines: usize) -> Vec<Line<'static>> {
    let widths: Vec<usize> = items
        .iter()
        .map(|(text, _)| text.chars().count())
        .collect();
    let layout = pack_lines(&widths, width, max_lines);

    // Each item is handed out exactly once, in order.
    let mut items: Vec<Option<(String, Style)>> = items.into_iter().map(Some).collect();

    layout
        .into_iter()
        .map(|line| {
            let mut spans: Vec<Span<'static>> = Vec::new();

            for index in line {
                if let Some((text, style)) = items[index].take() {
                    if !spans.is_empty() {
                        spans.push(Span::raw(" "));
                    }
                    spans.push(Span::styled(text, style));
                }
            }

            Line::from(spans)
        })
        .collect()
}

/// Average level, in dBFS, of the spectrum bins that make up the channel around the centre.
///
/// The width of the channel depends on the mode. The bins right at the centre are left out,
/// because RTL-SDR dongles show a constant spike there (the DC offset) that would keep the
/// squelch open. Averaging, rather than taking the peak, also keeps single narrow spurs from
/// opening it.
fn channel_level(spectrum: &[f32], sample_rate: u32, mode: DemodMode) -> f32 {
    const SILENCE: f32 = -120.0;

    let size = spectrum.len();
    if size < 16 {
        return SILENCE;
    }

    let half_width_hz = match mode {
        DemodMode::Wfm => 100_000.0,
        DemodMode::Nfm => 8_000.0,
        DemodMode::Am | DemodMode::Raw => 6_000.0,
        DemodMode::Usb | DemodMode::Lsb | DemodMode::Dsb => 3_000.0,
        DemodMode::Cw => 1_000.0,
    };

    let centre = size / 2;
    let bin_width = sample_rate as f32 / size as f32;
    let half_bins = ((half_width_hz / bin_width).ceil() as usize).clamp(3, centre - 1);

    let first = centre - half_bins;
    let last = (centre + half_bins).min(size - 1);

    let mut sum = 0.0f32;
    let mut count = 0usize;

    for (index, value) in spectrum.iter().enumerate().take(last + 1).skip(first) {
        // Skip the centre bin and its two neighbours.
        if index.abs_diff(centre) <= 1 {
            continue;
        }

        sum += *value;
        count += 1;
    }

    if count == 0 {
        SILENCE
    } else {
        sum / count as f32
    }
}

/// File name for a new recording. The centre frequency and sample rate go into the name because
/// the raw file has no header, and playback needs them.
fn recording_filename(stamp: u64, frequency: u32, sample_rate: u32) -> String {
    format!("recording-{stamp}-{frequency}Hz-{sample_rate}sps.iq")
}

/// Extracts the centre frequency (`...Hz`) and sample rate (`...sps`) from a recording's file
/// name.
///
/// Parts are separated by `-` or `_`. Details that are missing, as in older recordings, are
/// `None`.
fn parse_recording_name(name: &str) -> (Option<u32>, Option<u32>) {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let mut frequency = None;
    let mut sample_rate = None;

    for part in stem.split(['-', '_']) {
        if let Some(digits) = part.strip_suffix("Hz") {
            frequency = digits.parse::<u32>().ok().filter(|value| *value > 0);
        } else if let Some(digits) = part.strip_suffix("sps") {
            sample_rate = digits.parse::<u32>().ok().filter(|value| *value > 0);
        }
    }

    (frequency, sample_rate)
}

/// Whether `part` looks like the frequency (`...Hz`) or sample rate (`...sps`) of a recording
/// name.
fn is_recording_detail(part: &str) -> bool {
    part.strip_suffix("Hz")
        .or_else(|| part.strip_suffix("sps"))
        .is_some_and(|digits| digits.parse::<u32>().is_ok_and(|value| value > 0))
}

/// The part of a recording's file name that can be renamed: the name without its extension and
/// without the trailing frequency and sample rate.
fn recording_title(name: &str) -> &str {
    let mut title = name.rsplit_once('.').map_or(name, |(stem, _)| stem);

    while let Some((head, last)) = title.rsplit_once(['-', '_']) {
        if !is_recording_detail(last) {
            break;
        }
        title = head;
    }

    title
}

/// Builds the file name of a renamed recording: the new title, followed by the frequency and
/// sample rate found in the old name and by the old extension.
fn renamed_recording_name(old_name: &str, title: &str) -> String {
    let (frequency, sample_rate) = parse_recording_name(old_name);
    let mut name = title.to_string();

    if let Some(frequency) = frequency {
        name.push_str(&format!("-{frequency}Hz"));
    }
    if let Some(sample_rate) = sample_rate {
        name.push_str(&format!("-{sample_rate}sps"));
    }
    if let Some((_, extension)) = old_name.rsplit_once('.') {
        name.push('.');
        name.push_str(extension);
    }

    name
}

/// The file name of `path` as text.
fn recording_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Renames a recording to `title`, keeping the details that playback reads from the name.
/// Refuses to overwrite another file.
fn rename_recording(path: &Path, title: &str) -> Result<(), String> {
    if title.contains(['/', '\\']) {
        return Err("Name cannot contain / or \\".into());
    }

    let new_path = path.with_file_name(renamed_recording_name(&recording_file_name(path), title));

    if new_path == path {
        return Ok(());
    }
    if new_path.exists() {
        return Err("A file with this name exists".into());
    }

    fs::rename(path, &new_path).map_err(|error| error.to_string())
}

/// Formats a duration in seconds as `m:ss`, or `h:mm:ss` from one hour on.
fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let secs = seconds % 60;

    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Lists the `.iq` and `.cu8` files in the current directory, newest first.
fn list_recordings() -> Vec<RecordingFile> {
    let Ok(entries) = fs::read_dir(".") else {
        return Vec::new();
    };

    let mut found: Vec<(SystemTime, RecordingFile)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let is_recording = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("iq") || extension.eq_ignore_ascii_case("cu8")
            });
        let Ok(metadata) = entry.metadata() else {
            continue;
        };

        if !is_recording || !metadata.is_file() {
            continue;
        }

        let name = entry.file_name().to_string_lossy().into_owned();
        let (frequency, sample_rate) = parse_recording_name(&name);
        // Each sample is one I byte and one Q byte.
        let samples = metadata.len() / 2;
        let rate = sample_rate.unwrap_or(SAMPLE_RATE);
        let duration = format_duration(samples / u64::from(rate));

        let label = match frequency {
            Some(hertz) => format!(
                "{} {} {} {}",
                recording_title(&name),
                compact_frequency(hertz),
                format_sample_rate(rate),
                duration
            ),
            None => format!("{name} {duration}"),
        };

        found.push((
            metadata.modified().unwrap_or(UNIX_EPOCH),
            RecordingFile {
                path,
                frequency,
                sample_rate,
                samples,
                label,
            },
        ));
    }

    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, file)| file).collect()
}

/// Returns the sample rate that follows `current` in [`SAMPLE_RATES`], wrapping around. A rate
/// that is not in the list is followed by the first one.
fn next_sample_rate(current: u32) -> u32 {
    SAMPLE_RATES
        .iter()
        .position(|rate| *rate == current)
        .map(|index| SAMPLE_RATES[(index + 1) % SAMPLE_RATES.len()])
        .unwrap_or(SAMPLE_RATES[0])
}

/// Formats a sample rate compactly, for example `250k` or `1.024M`.
fn format_sample_rate(rate: u32) -> String {
    if rate >= 1_000_000 {
        let text = format!("{:.3}", rate as f64 / 1_000_000.0);
        format!("{}M", text.trim_end_matches('0').trim_end_matches('.'))
    } else {
        format!("{}k", rate / 1000)
    }
}

/// Short label for a mode, as shown on screen and stored in `settings.toml` and
/// `presets.toml`. The inverse of `parse_mode`.
fn mode_label(mode: DemodMode) -> &'static str {
    match mode {
        DemodMode::Am => "AM",
        DemodMode::Nfm => "NFM",
        DemodMode::Wfm => "WFM",
        DemodMode::Cw => "CW",
        DemodMode::Usb => "USB",
        DemodMode::Lsb => "LSB",
        DemodMode::Dsb => "DSB",
        DemodMode::Raw => "RAW",
    }
}

/// Parses a mode label, ignoring case. Returns `None` for an unknown label.
fn parse_mode(value: &str) -> Option<DemodMode> {
    match value.to_ascii_uppercase().as_str() {
        "AM" => Some(DemodMode::Am),
        "NFM" => Some(DemodMode::Nfm),
        "WFM" => Some(DemodMode::Wfm),
        "CW" => Some(DemodMode::Cw),
        "USB" => Some(DemodMode::Usb),
        "LSB" => Some(DemodMode::Lsb),
        "DSB" => Some(DemodMode::Dsb),
        "RAW" => Some(DemodMode::Raw),
        _ => None,
    }
}

/// Draws one frame: status line, spectrum, frequency axis, waterfall, preset menu and key
/// hints.
///
/// Callers may call this on every pass of the main loop: it returns immediately unless the
/// next frame is due according to `next_frame` and `target_fps`. The view state is passed in
/// explicitly, which accounts for the long parameter list.
#[allow(clippy::too_many_arguments)]
fn draw_ui(
    terminal: &mut AppTerminal,
    spectrum: &[f32],
    waterfall: &VecDeque<Vec<f32>>,
    frequency: u32,
    sample_rate: u32,
    fft_size: usize,
    editing: bool,
    input: &str,
    message: &str,
    gain_label: &str,
    gain_editing: bool,
    gain_preview: &str,
    demod_mode: DemodMode,
    fps_counter: &mut FpsCounter,
    target_fps: u32,
    next_frame: &mut Instant,
    presets: &[Preset],
    preset_selected: usize,
    show_presets: bool,
    activity: &str,
    editing_preset_name: bool,
    preset_name_input: &str,
    ppm: i32,
    ppm_editing: bool,
    file_menu: Option<&FileMenu>,
    readout: &Readout,
) -> Result<()> {
    let now = Instant::now();
    // Frame limiter.
    if now < *next_frame {
        return Ok(());
    }

    *next_frame = now + Duration::from_secs_f64(1.0 / target_fps as f64);
    fps_counter.tick();
    // Map -100..0 dBFS onto the 0..100 range expected by the sparkline.
    let levels: Vec<u64> = spectrum
        .iter()
        .map(|value| ((*value + 100.0).clamp(0.0, 100.0)) as u64)
        .collect();

    let low_frequency = frequency.saturating_sub(sample_rate / 2);
    let high_frequency = frequency.saturating_add(sample_rate / 2);

    terminal.draw(|frame| {
        let width = frame.area().width;
        let height = frame.area().height;

        let editing_mode = editing || gain_editing || ppm_editing;
        let playing = activity.starts_with("PLAY");
        let scan_setup = editing && message.starts_with("SCAN ");
        // The expanded view only applies to the plain view. Prompts and menus need the status
        // area and the key hints.
        let hidden = readout.expanded
            && !editing_mode
            && !editing_preset_name
            && !show_presets
            && file_menu.is_none();

        // The axis and key hint rows are hidden on very small terminals.
        let axis_height = if height >= 12 && !hidden { 1 } else { 0 };

        // Key hints for the current input mode.
        let footer_items: Vec<&str> = if editing || ppm_editing {
            vec!["ENTER:SET", "ESC:CANCEL"]
        } else if gain_editing {
            vec!["LEFT/RIGHT:GAIN", "ENTER:SET", "A:AUTO", "ESC:CANCEL"]
        } else if editing_preset_name {
            vec!["ENTER:SAVE", "ESC:CANCEL"]
        } else if file_menu.is_some() {
            vec!["E:EDIT", "D:DEL", "ENTER:PLAY", "ESC:CLOSE"]
        } else if show_presets {
            vec![
                "S:SAVE",
                "E:EDIT",
                "D:DEL",
                "ENTER:LOAD",
                "ESC:CLOSE",
            ]
        } else {
            let mut items = vec![
                "F:FREQ",
                "G:GAIN",
                "M:MODE",
                "V:SCAN",
                "P:PRESETS",
                "S:SAVE",
                "R:REC",
                if playing { "L:STOP" } else { "L:LOAD" },
                "C:PPM",
                "B:RATE",
                "N:SQL",
                "UP/DN:VOL",
                "Q:QUIT",
            ];

            // X sits in the middle of the list.
            items.insert(items.len() / 2, "X:FFT");

            // The threshold keys only do something while the squelch is on.
            if readout.squelch_db.is_some() {
                items.insert(items.len() - 1, "</>:SQL");
            }

            items
        };

        // Pack whole footer hints into as few rows as possible, at most three.
        let footer_widths: Vec<usize> = footer_items
            .iter()
            .map(|item| item.chars().count())
            .collect();
        let max_footer_rows = if height >= 16 { 3 } else { 2 };
        let footer_rows: Vec<String> = pack_lines(&footer_widths, width as usize, max_footer_rows)
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|index| footer_items[index])
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();

        let footer_height = if height >= 8 && !hidden {
            footer_rows.len() as u16
        } else {
            0
        };

        // Status area. It wraps onto up to `MAX_STATUS_LINES` lines (fewer on short terminals),
        // so nothing has to be left out on narrow screens.
        let max_status_lines = ((height as usize) / 3).clamp(1, MAX_STATUS_LINES);

        let gain_short = if gain_label == "AUTO" {
            "AUTO".to_string()
        } else {
            gain_label.replace(" dB", "dB")
        };
        let mode_text = mode_label(demod_mode);

        let mut header: Vec<(String, Style)> = vec![
            (
                "RSDR".to_string(),
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            (
                format!("F:{}", compact_frequency(frequency)),
                Style::default().fg(Color::White),
            ),
        ];

        // The activity indicator is green for playback and red for recording.
        if !activity.is_empty() {
            let color = if playing { Color::Green } else { Color::Red };
            header.push((
                activity.to_string(),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
        }

        let prompt_style = Style::default().fg(Color::Yellow);
        let input_style = Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD);
        let hint_style = Style::default().fg(Color::DarkGray);

        let mut status_lines: Vec<Line> = Vec::new();

        if editing_mode {
            // A prompt keeps the header on one line and shows itself below it.
            status_lines.extend(wrap_status(header, width as usize, 1));

            if editing {
                if scan_setup {
                    status_lines.push(Line::from(Span::styled(
                        message,
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    )));
                    status_lines.push(Line::from(vec![
                        Span::styled("> ", prompt_style),
                        Span::styled(format!("{}_", format_frequency_input(input)), input_style),
                    ]));
                } else {
                    status_lines.push(Line::from(vec![
                        Span::styled("F>", prompt_style),
                        Span::styled(format!("{}Hz", format_frequency_input(input)), input_style),
                        Span::styled(" ENTER=SET ESC=CANCEL", hint_style),
                    ]));
                }
            } else if ppm_editing {
                status_lines.push(Line::from(vec![
                    Span::styled("PPM>", prompt_style),
                    Span::styled(format!("{input}_"), input_style),
                    Span::styled(" ENTER=SET ESC", hint_style),
                ]));
            } else {
                status_lines.push(Line::from(vec![
                    Span::styled("G>", prompt_style),
                    Span::styled(gain_preview, input_style),
                    Span::styled(" </> ENTER=AUTO ESC", hint_style),
                ]));
            }

            // An error message from the prompt goes on its own line.
            if !scan_setup && !message.is_empty() {
                status_lines.push(Line::from(Span::styled(
                    message,
                    Style::default().fg(Color::Red),
                )));
            }
        } else {
            let white = Style::default().fg(Color::White);
            let mut items = header;

            items.push((format!("G:{gain_short}"), white));
            items.push((format!("M:{mode_text}"), white));
            items.push((format!("VOL:{}", (readout.volume * 100.0).round() as i32), white));

            // While the squelch is on, show its threshold and the level it is comparing against.
            // The level is green while the squelch is open.
            if let Some(threshold) = readout.squelch_db {
                let open = readout.signal_db >= threshold;
                let level_color = if open { Color::Green } else { Color::DarkGray };

                items.push((format!("SQL:{threshold:.0}"), white));
                items.push((
                    format!("SIG:{:.0}", readout.signal_db),
                    Style::default().fg(level_color),
                ));
            }

            items.push((format!("FPS:{target_fps}"), white));
            items.push((format!("FFT:{fft_size}"), white));
            items.push((format!("SR:{}", format_sample_rate(sample_rate)), white));
            items.push((format!("PPM:{ppm}"), white));

            status_lines = wrap_status(items, width as usize, max_status_lines);
        }

        let status_height = if hidden {
            0
        } else {
            (status_lines.len() as u16).max(1)
        };

        // Vertical layout: status, spectrum, frequency axis, waterfall and key hints.
        let areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(status_height),
                Constraint::Min(1),
                Constraint::Length(axis_height),
                Constraint::Min(1),
                Constraint::Length(footer_height),
            ])
            .split(frame.area());

        if status_height > 0 {
            frame.render_widget(Paragraph::new(status_lines), areas[0]);
        }

        // Status messages are shown in the title of the spectrum box. While a prompt is open they
        // appear in the status area instead.
        let spectrum_title = if message.is_empty() || editing_mode {
            " SPEC ".to_string()
        } else {
            format!(" {message} ")
        };

        let spectrum_widget = Sparkline::default()
            .block(Block::default().borders(Borders::ALL).title(spectrum_title))
            .data(&levels)
            .max(100)
            .style(Style::default().fg(Color::Green));

        frame.render_widget(spectrum_widget, areas[1]);

        if axis_height > 0 {
            render_frequency_axis(
                frame,
                areas[2],
                &compact_frequency(low_frequency),
                &compact_frequency(frequency),
                &compact_frequency(high_frequency),
            );
        }

        let waterfall_width = areas[3].width.saturating_sub(2) as usize;

        // Newest line first, so the waterfall scrolls downwards.
        let waterfall_text = waterfall
            .iter()
            .rev()
            .map(|line| make_waterfall_line(line, waterfall_width))
            .collect::<Vec<_>>()
            .join("\n");

        let waterfall_widget = Paragraph::new(waterfall_text)
            .style(Style::default().fg(Color::Green))
            .block(Block::default().borders(Borders::ALL).title(" WF "));

        frame.render_widget(waterfall_widget, areas[3]);

        // The recording list replaces the waterfall while it is open.
        if let Some(menu) = file_menu {
            // Keep the selected entry in view on small terminals.
            let rows = (areas[3].height.saturating_sub(2) as usize).max(1);
            let first = (menu.selected + 1).saturating_sub(rows);

            let menu_lines: Vec<Line> = if editing_preset_name {
                vec![
                    Line::from(Span::styled(
                        format!("NAME> {}_", preset_name_input),
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "ENTER: SAVE   ESC: CANCEL",
                        Style::default().fg(Color::Gray),
                    )),
                ]
            } else if menu.files.is_empty() {
                vec![Line::from("No .iq files in this folder")]
            } else {
                menu.files
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(rows)
                    .map(|(index, file)| {
                        let marker = if index == menu.selected { "> " } else { "  " };
                        let style = if index == menu.selected {
                            Style::default().fg(Color::Black).bg(Color::Green)
                        } else {
                            Style::default().fg(Color::White)
                        };
                        Line::from(Span::styled(format!("{marker}{}", file.label), style))
                    })
                    .collect()
            };

            frame.render_widget(Clear, areas[3]);
            frame.render_widget(
                Paragraph::new(menu_lines).block(Block::default().borders(Borders::ALL).title(
                    if editing_preset_name {
                        " RECORDING NAME "
                    } else {
                        " LOAD IQ E:EDIT D:DEL "
                    },
                )),
                areas[3],
            );
        }

        // The preset menu replaces the waterfall while it is open.
        if show_presets {
            let menu_lines: Vec<Line> = if editing_preset_name {
                vec![
                    Line::from(Span::styled(
                        format!("NAME> {}_", preset_name_input),
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "ENTER: SAVE   ESC: CANCEL",
                        Style::default().fg(Color::Gray),
                    )),
                ]
            } else if presets.is_empty() {
                vec![Line::from("No presets - press S to save")]
            } else {
                presets
                    .iter()
                    .enumerate()
                    .map(|(index, preset)| {
                        let marker = if index == preset_selected { "> " } else { "  " };
                        let label = format!(
                            "{}{} {} {}",
                            marker,
                            preset.name,
                            compact_frequency(preset.frequency),
                            preset.mode.to_uppercase()
                        );
                        let style = if index == preset_selected {
                            Style::default().fg(Color::Black).bg(Color::Green)
                        } else {
                            Style::default().fg(Color::White)
                        };
                        Line::from(Span::styled(label, style))
                    })
                    .collect()
            };

            frame.render_widget(Clear, areas[3]);
            frame.render_widget(
                Paragraph::new(menu_lines).block(Block::default().borders(Borders::ALL).title(
                    if editing_preset_name {
                        " PRESET NAME "
                    } else {
                        " PRESETS E:EDIT D:DEL "
                    },
                )),
                areas[3],
            );
        }

        if footer_height > 0 {
            let footer_lines: Vec<Line> = footer_rows
                .iter()
                .map(|line| Line::from(line.clone()))
                .collect();

            let footer = Paragraph::new(footer_lines)
                .style(Style::default().fg(Color::Black).bg(Color::Green));

            frame.render_widget(footer, areas[4]);
        }
    })?;

    Ok(())
}

/// Draws the lowest, centre and highest frequency labels below the spectrum.
fn render_frequency_axis(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    left: &str,
    center: &str,
    right: &str,
) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(33),
            Constraint::Percentage(34),
            Constraint::Percentage(33),
        ])
        .split(area);

    let style = Style::default().fg(Color::DarkGray);

    frame.render_widget(Paragraph::new(left).style(style), columns[0]);

    frame.render_widget(
        Paragraph::new(center)
            .style(style)
            .alignment(ratatui::layout::Alignment::Center),
        columns[1],
    );

    frame.render_widget(
        Paragraph::new(right)
            .style(style)
            .alignment(ratatui::layout::Alignment::Right),
        columns[2],
    );
}

/// Formats a frequency in hertz as megahertz with one decimal, for example `100.0M`.
fn compact_frequency(frequency: u32) -> String {
    format!("{:.1}M", frequency as f64 / 1_000_000.0)
}

/// Groups the digits of `input` in threes separated by dots, so `100000000` is shown as
/// `100.000.000`.
fn format_frequency_input(input: &str) -> String {
    let mut result = String::new();

    for (index, character) in input.chars().enumerate() {
        if index > 0 && (input.len() - index) % 3 == 0 {
            result.push('.');
        }
        result.push(character);
    }

    result
}

/// Renders one spectrum as a line of `width` ASCII characters.
///
/// The bins are averaged per column and mapped onto a ten-step ramp that runs from a blank
/// (-90 dB or lower) to `@` (-9 dB or higher).
fn make_waterfall_line(spectrum: &[f32], width: usize) -> String {
    const LEVELS: &[u8] = b" .:-=+*#%@";

    if spectrum.is_empty() || width == 0 {
        return String::new();
    }

    (0..width)
        .map(|x| {
            let start = x * spectrum.len() / width;
            let end = ((x + 1) * spectrum.len() / width)
                .max(start + 1)
                .min(spectrum.len());

            let value = spectrum[start..end].iter().sum::<f32>() / (end - start) as f32;

            let level = ((value + 90.0) / 9.0).clamp(0.0, 9.0) as usize;
            LEVELS[level] as char
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAINS: [i32; 3] = [0, 100, 496];

    #[test]
    fn default_preset_restores_factory_settings() {
        let resolved = resolve_preset(&Preset::builtin_default(), &GAINS).unwrap();

        assert_eq!(resolved.mode, DemodMode::Am);
        assert_eq!(resolved.fft_size, 2048);
        assert_eq!(resolved.target_fps, 30);
        assert_eq!(resolved.sample_rate, 1_024_000);
        assert!(!resolved.gain_manual);
        assert!(!resolved.gain_unsupported);
    }

    #[test]
    fn unsupported_sample_rate_falls_back_to_default() {
        let preset = Preset {
            sample_rate: 123_456,
            ..Preset::builtin_default()
        };
        let resolved = resolve_preset(&preset, &GAINS).unwrap();

        assert_eq!(resolved.sample_rate, SAMPLE_RATE);

        let fast = Preset {
            sample_rate: 2_400_000,
            ..Preset::builtin_default()
        };
        assert_eq!(resolve_preset(&fast, &GAINS).unwrap().sample_rate, 2_400_000);
    }

    #[test]
    fn default_sample_rate_is_offered_by_the_rate_key() {
        assert!(SAMPLE_RATES.contains(&SAMPLE_RATE));
    }

    /// Text of a rendered status line.
    fn line_text(line: &Line) -> String {
        line.spans.iter().map(|span| span.content.as_ref()).collect()
    }

    #[test]
    fn items_fill_a_line_exactly_but_not_beyond() {
        // 4 + 1 + 4 columns fit in 9, but not in 8.
        assert_eq!(pack_lines(&[4, 4], 9, 3), vec![vec![0, 1]]);
        assert_eq!(pack_lines(&[4, 4], 8, 3), vec![vec![0], vec![1]]);
    }

    #[test]
    fn the_space_between_items_counts_on_every_line() {
        // The second line is 5 + 1 + 5 = 11 wide, one too many for 10 columns.
        assert_eq!(
            pack_lines(&[10, 5, 5], 10, 3),
            vec![vec![0], vec![1], vec![2]]
        );
        assert_eq!(pack_lines(&[10, 5, 4], 10, 3), vec![vec![0], vec![1, 2]]);
    }

    #[test]
    fn packing_stops_at_the_line_limit_and_skips_oversized_items() {
        assert_eq!(pack_lines(&[5, 5, 5, 5], 5, 2), vec![vec![0], vec![1]]);
        assert_eq!(pack_lines(&[3, 50, 3], 10, 2), vec![vec![0, 2]]);
        assert!(pack_lines(&[], 10, 2).is_empty());
    }

    #[test]
    fn status_items_wrap_onto_as_many_lines_as_needed() {
        let style = Style::default();
        let items = ["AAAA", "BBBB", "CCCC", "DDDD", "EEEE"]
            .iter()
            .map(|text| (text.to_string(), style))
            .collect::<Vec<_>>();

        let lines = wrap_status(items, 9, 5);
        let text: Vec<String> = lines.iter().map(line_text).collect();

        assert_eq!(text, vec!["AAAA BBBB", "CCCC DDDD", "EEEE"]);
    }

    #[test]
    fn the_status_area_never_exceeds_its_line_limit() {
        let style = Style::default();
        let items = (0..20)
            .map(|index| (format!("ITEM{index}"), style))
            .collect::<Vec<_>>();

        assert_eq!(wrap_status(items, 12, 4).len(), 4);
    }

    #[test]
    fn channel_level_ignores_the_centre_spike() {
        let mut spectrum = vec![-80.0f32; 2048];
        // A strong DC spike, as RTL-SDR dongles show at the centre.
        spectrum[1024] = -10.0;
        spectrum[1025] = -30.0;

        let level = channel_level(&spectrum, 1_024_000, DemodMode::Nfm);
        assert!((level + 80.0).abs() < 0.01, "level was {level}");
    }

    #[test]
    fn channel_level_rises_with_a_signal_in_the_channel() {
        let quiet = vec![-80.0f32; 2048];
        let mut busy = quiet.clone();
        for value in &mut busy[1034..1054] {
            *value = -40.0;
        }

        let quiet_level = channel_level(&quiet, 1_024_000, DemodMode::Nfm);
        let busy_level = channel_level(&busy, 1_024_000, DemodMode::Nfm);

        assert!(busy_level > quiet_level + 5.0);
    }

    #[test]
    fn channel_level_ignores_signals_outside_the_channel() {
        let mut spectrum = vec![-80.0f32; 2048];
        // 400 bins * 500 Hz = 200 kHz away, far outside a narrow-band FM channel.
        for value in &mut spectrum[1424..1444] {
            *value = -20.0;
        }

        let level = channel_level(&spectrum, 1_024_000, DemodMode::Nfm);
        assert!((level + 80.0).abs() < 0.01, "level was {level}");
    }

    #[test]
    fn channel_level_of_a_tiny_spectrum_is_silence() {
        assert_eq!(channel_level(&[0.0; 4], 1_024_000, DemodMode::Am), -120.0);
    }

    #[test]
    fn recording_names_round_trip() {
        let name = recording_filename(1_796_489_500, 100_300_000, 1_024_000);

        assert_eq!(name, "recording-1796489500-100300000Hz-1024000sps.iq");
        assert_eq!(
            parse_recording_name(&name),
            (Some(100_300_000), Some(1_024_000))
        );
    }

    #[test]
    fn older_recordings_have_no_details_in_their_name() {
        assert_eq!(parse_recording_name("recording-1796489500.iq"), (None, None));
        assert_eq!(parse_recording_name("capture.cu8"), (None, None));
    }

    #[test]
    fn recording_details_can_use_underscores_and_any_extension() {
        assert_eq!(
            parse_recording_name("fm_98300000Hz_250000sps.cu8"),
            (Some(98_300_000), Some(250_000))
        );
    }

    #[test]
    fn recording_title_drops_the_details_and_the_extension() {
        assert_eq!(
            recording_title("recording-1796489500-100300000Hz-1024000sps.iq"),
            "recording-1796489500"
        );
        assert_eq!(recording_title("fm_98300000Hz_250000sps.cu8"), "fm");
        assert_eq!(recording_title("capture.cu8"), "capture");
        assert_eq!(recording_title("my-night-1.iq"), "my-night-1");
    }

    #[test]
    fn renaming_keeps_the_details_and_the_extension() {
        let old = "recording-1796489500-100300000Hz-1024000sps.iq";

        assert_eq!(
            renamed_recording_name(old, "airport"),
            "airport-100300000Hz-1024000sps.iq"
        );
        assert_eq!(renamed_recording_name("capture.cu8", "night"), "night.cu8");
        // The renamed file is still read the same way.
        assert_eq!(
            parse_recording_name(&renamed_recording_name(old, "airport")),
            (Some(100_300_000), Some(1_024_000))
        );
    }

    #[test]
    fn durations_are_formatted_as_minutes_and_hours() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(3725), "1:02:05");
    }

    #[test]
    fn sample_rates_cycle_and_wrap() {
        assert_eq!(next_sample_rate(250_000), 1_024_000);
        assert_eq!(next_sample_rate(2_400_000), 250_000);
        // An unknown rate restarts the cycle.
        assert_eq!(next_sample_rate(999), SAMPLE_RATES[0]);
    }

    #[test]
    fn sample_rates_are_formatted_compactly() {
        assert_eq!(format_sample_rate(250_000), "250k");
        assert_eq!(format_sample_rate(1_024_000), "1.024M");
        assert_eq!(format_sample_rate(1_200_000), "1.2M");
        assert_eq!(format_sample_rate(2_000_000), "2M");
    }

    #[test]
    fn supported_manual_gain_is_kept() {
        let preset = Preset {
            gain_manual: true,
            gain: 496,
            ..Preset::builtin_default()
        };
        let resolved = resolve_preset(&preset, &GAINS).unwrap();

        assert!(resolved.gain_manual);
        assert_eq!(resolved.gain, 496);
        assert!(!resolved.gain_unsupported);
    }

    #[test]
    fn unsupported_manual_gain_falls_back_to_auto() {
        let preset = Preset {
            gain_manual: true,
            gain: 123,
            ..Preset::builtin_default()
        };
        let resolved = resolve_preset(&preset, &GAINS).unwrap();

        assert!(!resolved.gain_manual);
        assert!(resolved.gain_unsupported);
    }

    #[test]
    fn invalid_values_are_sanitised() {
        let preset = Preset {
            fft_size: 1000,
            target_fps: 500,
            ..Preset::builtin_default()
        };
        let resolved = resolve_preset(&preset, &GAINS).unwrap();

        assert_eq!(resolved.fft_size, FFT_SIZE);
        assert_eq!(resolved.target_fps, 120);
    }

    #[test]
    fn unknown_mode_and_zero_frequency_are_rejected() {
        let bad_mode = Preset {
            mode: "XYZ".into(),
            ..Preset::builtin_default()
        };
        let no_frequency = Preset {
            frequency: 0,
            ..Preset::builtin_default()
        };

        assert!(resolve_preset(&bad_mode, &GAINS).is_err());
        assert!(resolve_preset(&no_frequency, &GAINS).is_err());
    }

    #[test]
    fn next_preset_name_reuses_the_first_free_number() {
        let named = |name: &str| Preset {
            name: name.into(),
            builtin: false,
            ..Preset::builtin_default()
        };
        let presets = vec![
            Preset::builtin_default(),
            named("Preset 1"),
            named("Preset 3"),
        ];

        assert_eq!(next_preset_name(&presets), "Preset 2");
    }
}
