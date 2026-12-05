//! The terminal user interface: input handling, the main processing loop and rendering.
//!
//! The application is single-threaded. Every pass of the main loop handles at most one key
//! press, reads one block of samples from the radio, feeds the audio output, updates the
//! spectrum and waterfall, and redraws the screen at the target frame rate.
//!
//! Input is modal. While a text prompt (frequency, gain or preset name) is open, the loop only
//! redraws and polls the keyboard, so sampling, audio and recording pause until it closes.

use crate::audio::AudioOutput;
use crate::core::SampleSource;
use crate::core::config::{
    AppSettings, Preset, load_presets, load_settings, save_presets, save_settings,
};
use crate::dsp::{DemodMode, Demodulator, SpectrumAnalyzer};
use crate::hardware::RtlSdrSource;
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
    io::{self, Stdout},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Default FFT size, used when the saved value is not a supported size.
const FFT_SIZE: usize = 2048;
/// Number of spectrum lines kept as waterfall history.
const WATERFALL_ROWS: usize = 256;
/// Fallback centre frequency in hertz, used when the saved frequency is zero.
const INITIAL_FREQUENCY: u32 = 100_000_000;
/// IQ sample rate requested from the RTL-SDR, in samples per second. Currently fixed.
const SAMPLE_RATE: u32 = 1_024_000;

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
    settings.volume = settings.volume.clamp(0.0, 1.0);

    let mut source = RtlSdrSource::open(0, settings.frequency, SAMPLE_RATE)?;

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

    // State of the modal prompts (frequency, gain and preset name) and of the scanner.
    let mut editing_frequency = false;
    let mut frequency_input = String::new();
    let mut message = String::new();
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
    let mut preset_name_target: Option<usize> = None;

    // Each pass persists any changed settings, then runs whichever input mode is active.
    loop {
        sync_settings(
            &mut settings,
            &source,
            demod_mode,
            fft_size,
            target_fps,
            gain_manual,
            current_gain,
        )?;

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
                source.center_frequency(),
                source.sample_rate(),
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
                recorder.is_some(),
                true,
                &preset_name_input,
            )?;

            if event::poll(Duration::from_millis(50))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        match key.code {
                            KeyCode::Esc => {
                                editing_preset_name = false;
                                preset_name_input.clear();
                                preset_name_target = None;
                                message.clear();
                            }
                            KeyCode::Backspace => {
                                preset_name_input.pop();
                            }
                            KeyCode::Char(c)
                                if !c.is_control() && preset_name_input.chars().count() < 32 =>
                            {
                                preset_name_input.push(c);
                            }
                            KeyCode::Enter => {
                                let name = preset_name_input.trim().to_string();

                                if name.is_empty() {
                                    message = "Name cannot be empty".into();
                                } else {
                                    if let Some(index) = preset_name_target {
                                        if let Some(preset) = presets.get_mut(index) {
                                            preset.name = name;
                                        }
                                    } else {
                                        presets.push(Preset {
                                            name,
                                            frequency: source.center_frequency(),
                                            mode: mode_label(demod_mode).to_string(),
                                        });
                                        preset_selected = presets.len() - 1;
                                    }

                                    match save_presets(&presets) {
                                        Ok(()) => {
                                            message = "Preset saved".into();
                                            editing_preset_name = false;
                                            preset_name_input.clear();
                                            preset_name_target = None;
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
                source.center_frequency(),
                source.sample_rate(),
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
                recorder.is_some(),
                editing_preset_name,
                &preset_name_input,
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
                source.center_frequency(),
                source.sample_rate(),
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
                recorder.is_some(),
                editing_preset_name,
                &preset_name_input,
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

        // Normal mode: poll the keyboard only briefly so that sampling is not held up.
        if event::poll(Duration::from_millis(1))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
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
                            let preset = Preset {
                                name: format!("Preset {}", presets.len() + 1),
                                frequency: source.center_frequency(),
                                mode: mode_label(demod_mode).to_string(),
                            };
                            presets.push(preset);
                            preset_selected = presets.len() - 1;

                            match save_presets(&presets) {
                                Ok(()) => message = "Preset saved".into(),
                                Err(error) => message = error.to_string(),
                            }
                        }
                        KeyCode::Char('n') | KeyCode::Char('N') if show_presets => {
                            preset_name_input.clear();
                            preset_name_target = None;
                            editing_preset_name = true;
                            message.clear();
                        }
                        KeyCode::Char('e') | KeyCode::Char('E') if show_presets => {
                            if let Some(preset) = presets.get(preset_selected) {
                                preset_name_input = preset.name.clone();
                                preset_name_target = Some(preset_selected);
                                editing_preset_name = true;
                                message.clear();
                            }
                        }
                        KeyCode::Char('d') | KeyCode::Char('D') if show_presets => {
                            if preset_selected < presets.len() {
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
                                if let Some(mode) = parse_mode(&preset.mode) {
                                    match source.set_center_frequency(preset.frequency) {
                                        Ok(()) => {
                                            demod_mode = mode;
                                            demodulator.set_mode(mode);
                                            spectrum.fill(-100.0);
                                            waterfall.clear();
                                            show_presets = false;
                                            message.clear();
                                        }
                                        Err(error) => message = error.to_string(),
                                    }
                                } else {
                                    message = format!("Unknown mode: {}", preset.mode);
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
                        // S: save the current frequency and mode as a new preset.
                        KeyCode::Char('s') | KeyCode::Char('S') if !show_presets => {
                            let preset = Preset {
                                name: format!("Preset {}", presets.len() + 1),
                                frequency: source.center_frequency(),
                                mode: mode_label(demod_mode).to_string(),
                            };
                            presets.push(preset);
                            match save_presets(&presets) {
                                Ok(()) => message = "Preset saved".into(),
                                Err(error) => message = error.to_string(),
                            }
                        }
                        // R: start or stop recording raw IQ samples to `recording-<unix time>.iq`.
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
                                let filename = format!("recording-{stamp}.iq");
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

        // Blocks until the radio delivers a full block, which also paces the loop.
        let count = source.read_samples(&mut samples)?;

        if count == 0 {
            continue;
        }

        // Scan mode: one frequency is measured per display frame.
        if scanner.is_some() {
            if scan_discard_block {
                scan_discard_block = false;
                continue;
            }

            // Keep the scan synchronized with the UI frame rate.
            if Instant::now() < next_frame {
                continue;
            }

            if count != fft_size {
                continue;
            }

            spectrum = analyzer.process(&samples[..count])?;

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
                source.center_frequency(),
                source.sample_rate(),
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
                recorder.is_some(),
                editing_preset_name,
                &preset_name_input,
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

        // Record the raw samples as received, before any demodulation.
        if let Some(active) = recorder.as_mut() {
            active.write_samples(&samples[..count])?;
        }

        // Demodulate, low-pass filter, then resample for the audio device.
        let demodulated = demodulator.process(&samples[..count]);
        let input_rate = source.sample_rate() as u64;
        let output_rate = audio.sample_rate() as u64;

        for value in demodulated {
            // Simple anti-alias low-pass filter for the first audio version.
            audio_filter += 0.03 * (value - audio_filter);
            // Nearest-sample resampling: emit one output sample each time the accumulated phase
            // reaches the input rate.
            resample_phase += output_rate;
            if resample_phase >= input_rate {
                resample_phase -= input_rate;
                audio_samples.push(audio_filter * 2.0);
            }
        }

        audio.send_samples(&audio_samples);
        audio_samples.clear();

        // Update the spectrum and waterfall only from complete blocks.
        if count == fft_size {
            spectrum = analyzer.process(&samples)?;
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
            source.center_frequency(),
            source.sample_rate(),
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
            recorder.is_some(),
            editing_preset_name,
            &preset_name_input,
        )?;
    }

    // Persist the final state and finish any recording in progress.
    sync_settings(
        &mut settings,
        &source,
        demod_mode,
        fft_size,
        target_fps,
        gain_manual,
        current_gain,
    )?;

    if let Some(active) = recorder.take() {
        active.finish()?;
    }

    Ok(())
}

/// Copies the live state into `settings` and saves `settings.toml`, but only when something
/// changed, so the file is not rewritten on every pass of the main loop.
fn sync_settings(
    settings: &mut AppSettings,
    source: &RtlSdrSource,
    mode: DemodMode,
    fft_size: usize,
    target_fps: u32,
    gain_manual: bool,
    gain: i32,
) -> Result<()> {
    let changed = settings.frequency != source.center_frequency()
        || settings.mode != mode_label(mode)
        || settings.fft_size != fft_size
        || settings.target_fps != target_fps
        || settings.gain_manual != gain_manual
        || (gain_manual && settings.gain != gain);

    if changed {
        settings.frequency = source.center_frequency();
        settings.mode = mode_label(mode).to_string();
        settings.fft_size = fft_size;
        settings.target_fps = target_fps;
        settings.gain_manual = gain_manual;
        if gain_manual {
            settings.gain = gain;
        }
        save_settings(settings)?;
    }

    Ok(())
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
    recording: bool,
    editing_preset_name: bool,
    preset_name_input: &str,
) -> Result<()> {
    let now = Instant::now();
    // Frame limiter.
    if now < *next_frame {
        return Ok(());
    }

    *next_frame = now + Duration::from_secs_f64(1.0 / target_fps as f64);
    let fps = fps_counter.tick();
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

        let editing_mode = editing || gain_editing;
        let scan_setup = editing && message.starts_with("SCAN ");
        // The status area grows to make room for prompts and on narrow terminals.
        let status_height = if scan_setup {
            3
        } else if editing_mode || width < 56 {
            2
        } else {
            1
        };
        // The axis and key hint rows are hidden on very small terminals.
        let axis_height = if height >= 12 { 1 } else { 0 };

        // Key hints for the current input mode.
        let footer_items: Vec<&str> = if editing {
            vec!["ENTER:SET", "ESC:CANCEL"]
        } else if gain_editing {
            vec!["LEFT/RIGHT:GAIN", "ENTER:SET", "A:AUTO", "ESC:CANCEL"]
        } else if editing_preset_name {
            vec!["ENTER:SAVE", "ESC:CANCEL"]
        } else if show_presets {
            vec![
                "N:NEW",
                "S:SAVE",
                "E:EDIT",
                "D:DEL",
                "ENTER:LOAD",
                "ESC:CLOSE",
            ]
        } else {
            vec![
                "F:FREQ",
                "G:GAIN",
                "M:MODE",
                "V:SCAN",
                "P:PRESETS",
                "S:SAVE",
                "R:REC",
                "Q:QUIT",
            ]
        };

        // Pack whole footer hints into at most two rows.
        let mut footer_rows = vec![String::new(), String::new()];
        let mut footer_row = 0usize;

        for item in footer_items {
            if item.chars().count() > width as usize {
                continue;
            }

            let candidate = if footer_rows[footer_row].is_empty() {
                item.to_string()
            } else {
                format!("{} {}", footer_rows[footer_row], item)
            };

            if candidate.chars().count() <= width as usize {
                footer_rows[footer_row] = candidate;
            } else if footer_row == 0 {
                footer_row = 1;
                footer_rows[footer_row] = item.to_string();
            }
        }

        footer_rows.retain(|line| !line.is_empty());

        let footer_height = if height >= 8 {
            footer_rows.len() as u16
        } else {
            0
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

        let gain_short = if gain_label == "AUTO" {
            "AUTO".to_string()
        } else {
            gain_label.replace(" dB", "dB")
        };

        let mode_text = mode_label(demod_mode);

        // The status text is built as two lines. Items that do not fit on the first line move
        // to the second; items that fit on neither are left out.
        let mut first_line = vec![
            Span::styled(
                "RSDR ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("F:{}", compact_frequency(frequency)),
                Style::default().fg(Color::White),
            ),
        ];

        let mut second_line: Vec<Span> = Vec::new();

        if recording {
            let rec = Span::styled(
                "REC",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            );
            if width < 50 {
                second_line.push(rec);
            } else {
                first_line.push(Span::raw(" "));
                first_line.push(rec);
            }
        }

        if editing {
            if scan_setup {
                second_line.push(Span::styled(
                    message,
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                second_line.push(Span::styled("F>", Style::default().fg(Color::Yellow)));
                second_line.push(Span::styled(
                    format!("{}Hz", format_frequency_input(input)),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ));
                second_line.push(Span::styled(
                    " ENTER=SET ESC=CANCEL",
                    Style::default().fg(Color::DarkGray),
                ));
            }
        } else if gain_editing {
            second_line.push(Span::styled("G>", Style::default().fg(Color::Yellow)));
            second_line.push(Span::styled(
                gain_preview,
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
            second_line.push(Span::styled(
                " </> ENTER=AUTO ESC",
                Style::default().fg(Color::DarkGray),
            ));
        } else {
            let parameters = [
                format!("G:{}", gain_short),
                format!("M:{}", mode_text),
                format!("FPS:{}", target_fps),
                format!("FFT:{}", fft_size),
            ];

            let mut first_width = 5 + compact_frequency(frequency).chars().count();
            let mut second_width = if recording && width < 50 {
                3usize
            } else {
                0usize
            };

            for parameter in parameters {
                let item_width = parameter.chars().count() + 1;

                if first_width + item_width <= width as usize {
                    first_line.push(Span::raw(" "));
                    first_line.push(Span::styled(parameter, Style::default().fg(Color::White)));
                    first_width += item_width;
                } else if second_width + item_width - 1 <= width as usize {
                    if !second_line.is_empty() {
                        second_line.push(Span::raw(" "));
                    }
                    second_line.push(Span::styled(parameter, Style::default().fg(Color::Gray)));
                    second_width += item_width;
                }
            }
        }

        let mut status_lines = vec![Line::from(first_line)];

        if !second_line.is_empty() {
            status_lines.push(Line::from(second_line));
        } else if status_height >= 2 {
            status_lines.push(Line::from(""));
        }

        if scan_setup {
            let input_line = Line::from(vec![
                Span::styled("> ", Style::default().fg(Color::Yellow)),
                Span::styled(
                    format!("{}_", format_frequency_input(input)),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            ]);
            status_lines.push(input_line);
        } else if editing_mode && !message.is_empty() {
            let message_line = Line::from(Span::styled(message, Style::default().fg(Color::Red)));

            if status_lines.len() < status_height as usize {
                status_lines.push(message_line);
            } else if status_lines.len() > 1 {
                status_lines[1] = message_line;
            }
        }

        frame.render_widget(Paragraph::new(status_lines), areas[0]);

        let spectrum_widget = Sparkline::default()
            .block(Block::default().borders(Borders::ALL).title(" SPEC "))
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
                        " PRESETS N:NEW E:EDIT D:DEL "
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
