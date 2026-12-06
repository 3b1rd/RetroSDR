//! The terminal user interface: input handling, the main processing loop and rendering.
//!
//! The application is single-threaded. Every pass of the main loop handles at most one key
//! press, reads one block of samples from the radio, feeds the audio output, updates the
//! spectrum and waterfall, and redraws the screen at the target frame rate.
//!
//! Input is modal. While a prompt (frequency, gain, ppm or preset name) is open, the loop only
//! redraws and polls the keyboard, so sampling, audio and recording pause until it closes.

use crate::audio::AudioOutput;
use crate::core::{SampleError, SampleSource};
use crate::core::config::{
    AppSettings, Preset, is_reserved_name, load_presets, load_settings, save_presets, save_settings,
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
/// Default IQ sample rate in samples per second.
const SAMPLE_RATE: u32 = 1_024_000;
/// Sample rates offered by the `B` key, in samples per second. All of them are within the
/// ranges the RTL2832U accepts.
const SAMPLE_RATES: [u32; 5] = [250_000, 1_024_000, 1_200_000, 2_048_000, 2_400_000];
/// How long a status message stays visible.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);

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
    settings.volume = settings.volume.clamp(0.0, 1.0);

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
                source.freq_correction(),
                false,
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
                                } else if is_reserved_name(&name) {
                                    message = "\"Default\" is a reserved name".into();
                                } else {
                                    if let Some(index) = preset_name_target {
                                        if let Some(preset) = presets.get_mut(index) {
                                            preset.name = name;
                                        }
                                    } else {
                                        presets.push(capture_preset(
                                            name,
                                            &source,
                                            demod_mode,
                                            fft_size,
                                            target_fps,
                                            gain_manual,
                                            current_gain,
                                        ));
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
                source.freq_correction(),
                false,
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
                source.freq_correction(),
                false,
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
                source.center_frequency(),
                source.sample_rate(),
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
                recorder.is_some(),
                editing_preset_name,
                &preset_name_input,
                source.freq_correction(),
                true,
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
                        KeyCode::Char('n') | KeyCode::Char('N') if show_presets => {
                            preset_name_input.clear();
                            preset_name_target = None;
                            editing_preset_name = true;
                            message.clear();
                        }
                        KeyCode::Char('e') | KeyCode::Char('E') if show_presets => {
                            if let Some(preset) = presets.get(preset_selected) {
                                if preset.builtin {
                                    message = "Default cannot be renamed".into();
                                } else {
                                    preset_name_input = preset.name.clone();
                                    preset_name_target = Some(preset_selected);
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

        // Demodulate, low-pass filter, then resample for the audio device. This also runs
        // during a scan, so each frequency is heard in the selected mode while the scanner
        // dwells on it.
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

        // Scan mode: one frequency is measured per display frame.
        if scanning {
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
                source.freq_correction(),
                false,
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
                        // previous one does not produce a click.
                        demodulator.reset();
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
            source.freq_correction(),
            false,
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
        || settings.sample_rate != source.sample_rate()
        || settings.ppm != source.freq_correction()
        || settings.gain_manual != gain_manual
        || (gain_manual && settings.gain != gain);

    if changed {
        settings.frequency = source.center_frequency();
        settings.mode = mode_label(mode).to_string();
        settings.fft_size = fft_size;
        settings.target_fps = target_fps;
        settings.sample_rate = source.sample_rate();
        settings.ppm = source.freq_correction();
        settings.gain_manual = gain_manual;
        if gain_manual {
            settings.gain = gain;
        }
        save_settings(settings)?;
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
    recording: bool,
    editing_preset_name: bool,
    preset_name_input: &str,
    ppm: i32,
    ppm_editing: bool,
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
        let scan_setup = editing && message.starts_with("SCAN ");
        // The status area grows to make room for prompts and on narrow terminals.
        let status_height = if scan_setup {
            3
        } else if editing_mode || width < 64 {
            2
        } else {
            1
        };
        // The axis and key hint rows are hidden on very small terminals.
        let axis_height = if height >= 12 { 1 } else { 0 };

        // Key hints for the current input mode.
        let footer_items: Vec<&str> = if editing || ppm_editing {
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
                "C:PPM",
                "B:RATE",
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
        } else if ppm_editing {
            second_line.push(Span::styled("PPM>", Style::default().fg(Color::Yellow)));
            second_line.push(Span::styled(
                format!("{input}_"),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
            second_line.push(Span::styled(
                " ENTER=SET ESC",
                Style::default().fg(Color::DarkGray),
            ));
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
                format!("SR:{}", format_sample_rate(sample_rate)),
                format!("PPM:{}", ppm),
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
