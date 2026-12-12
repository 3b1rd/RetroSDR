//! Persistent settings and tuning presets.
//!
//! Both files are plain TOML and are read from and written to the current working directory.
//! A missing file is created with defaults on first use.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Name of the built-in preset that restores the factory defaults.
pub const DEFAULT_PRESET_NAME: &str = "Default";

/// A saved receiver configuration: tuning, demodulation mode, gain and display settings.
///
/// Fields that are missing from `presets.toml`, for example in files written by older versions,
/// fall back to the application defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    /// Display name shown in the preset menu.
    pub name: String,
    /// Centre frequency in hertz.
    pub frequency: u32,
    /// Demodulation mode label, such as `"AM"` or `"WFM"`.
    pub mode: String,
    /// FFT length used for the spectrum display.
    #[serde(default = "default_fft_size")]
    pub fft_size: usize,
    /// Target redraw rate of the terminal UI in frames per second.
    #[serde(default = "default_target_fps")]
    pub target_fps: u32,
    /// IQ sample rate in samples per second.
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    /// `true` for manual tuner gain, `false` for automatic gain control.
    #[serde(default)]
    pub gain_manual: bool,
    /// Manual tuner gain in tenths of a decibel. Ignored while `gain_manual` is `false`.
    #[serde(default)]
    pub gain: i32,
    /// `true` for the built-in Default preset. It is never written to `presets.toml`.
    #[serde(skip)]
    pub builtin: bool,
}

impl Preset {
    /// The built-in preset holding the factory defaults of [`AppSettings`].
    ///
    /// It can be loaded to recover from a preset that turned out badly, and it cannot be
    /// renamed or deleted.
    pub fn builtin_default() -> Self {
        let defaults = AppSettings::default();

        Self {
            name: DEFAULT_PRESET_NAME.to_string(),
            frequency: defaults.frequency,
            mode: defaults.mode,
            fft_size: defaults.fft_size,
            target_fps: defaults.target_fps,
            sample_rate: defaults.sample_rate,
            gain_manual: defaults.gain_manual,
            gain: defaults.gain,
            builtin: true,
        }
    }
}

/// Returns `true` if `name` is reserved for the built-in Default preset (ignoring case).
pub fn is_reserved_name(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(DEFAULT_PRESET_NAME)
}

fn default_fft_size() -> usize {
    AppSettings::default().fft_size
}

fn default_target_fps() -> u32 {
    AppSettings::default().target_fps
}

fn default_sample_rate() -> u32 {
    AppSettings::default().sample_rate
}

/// On-disk layout of `presets.toml`.
#[derive(Debug, Serialize, Deserialize, Default)]
struct PresetFile {
    #[serde(default)]
    presets: Vec<Preset>,
}

/// User-adjustable state that is restored on the next start.
///
/// Fields missing from `settings.toml` fall back to their defaults, so older settings files keep
/// working when new options are added.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Centre frequency in hertz.
    pub frequency: u32,
    /// Demodulation mode label, such as `"AM"` or `"WFM"`.
    pub mode: String,
    /// FFT length used for the spectrum display. Must be a power of two.
    pub fft_size: usize,
    /// Target redraw rate of the terminal UI in frames per second.
    pub target_fps: u32,
    /// IQ sample rate in samples per second.
    pub sample_rate: u32,
    /// Frequency correction in parts per million, to compensate for the dongle's crystal error.
    pub ppm: i32,
    /// `true` for manual tuner gain, `false` for automatic gain control.
    pub gain_manual: bool,
    /// Manual tuner gain in tenths of a decibel (the unit used by librtlsdr, so 496 is 49.6 dB).
    pub gain: i32,
    /// Audio output volume in the range `0.0..=1.0`.
    pub volume: f32,
    /// `true` while the squelch is switched on.
    pub squelch: bool,
    /// Squelch threshold in dBFS: the audio is muted while the channel level is below it.
    pub squelch_level: f32,
    /// `true` to level the audio of AM, DSB, USB, LSB and CW with automatic gain control.
    pub agc: bool,
    /// WFM de-emphasis time constant in microseconds: 50 (Europe and most of the world) or 75
    /// (the Americas). Zero switches it off.
    pub deemphasis_us: u32,
    /// Key of the device used last, such as `rtlsdr:00000001`. It becomes the default answer
    /// when several devices are attached. Empty if the device has no serial number.
    pub device: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            frequency: 100_000_000,
            mode: "AM".into(),
            fft_size: 2048,
            target_fps: 30,
            sample_rate: 1_024_000,
            ppm: 0,
            gain_manual: false,
            gain: 0,
            volume: 0.15,
            squelch: false,
            squelch_level: -65.0,
            agc: true,
            deemphasis_us: 50,
            device: String::new(),
        }
    }
}

/// On-disk layout of `settings.toml`.
#[derive(Debug, Serialize, Deserialize, Default)]
struct SettingsFile {
    #[serde(default)]
    settings: AppSettings,
}

/// Loads `settings.toml`, creating it with default values if it does not exist.
pub fn load_settings() -> Result<AppSettings> {
    let path = Path::new("settings.toml");

    if !path.exists() {
        let settings = AppSettings::default();
        save_settings(&settings)?;
        return Ok(settings);
    }

    let content = fs::read_to_string(path).context("Cannot read settings.toml")?;
    let file: SettingsFile = toml::from_str(&content).context("Invalid settings.toml")?;

    Ok(file.settings)
}

/// Writes `settings` to `settings.toml`, replacing any existing file.
pub fn save_settings(settings: &AppSettings) -> Result<()> {
    let file = SettingsFile {
        settings: settings.clone(),
    };

    let content = toml::to_string_pretty(&file)?;
    fs::write("settings.toml", content).context("Cannot write settings.toml")?;

    Ok(())
}

/// Loads `presets.toml`, creating an empty file if it does not exist.
///
/// The returned list always starts with the built-in Default preset, followed by the presets
/// stored in the file.
pub fn load_presets() -> Result<Vec<Preset>> {
    let path = Path::new("presets.toml");
    let mut presets = vec![Preset::builtin_default()];

    if !path.exists() {
        save_presets(&presets)?;
        return Ok(presets);
    }

    let content = fs::read_to_string(path).context("Cannot read presets.toml")?;
    let file: PresetFile = toml::from_str(&content).context("Invalid presets.toml")?;

    presets.extend(file.presets);
    Ok(presets)
}

/// Writes `presets` to `presets.toml`, replacing any existing file.
///
/// The built-in Default preset is skipped: it is always recreated on load.
pub fn save_presets(presets: &[Preset]) -> Result<()> {
    let file = PresetFile {
        presets: presets
            .iter()
            .filter(|preset| !preset.builtin)
            .cloned()
            .collect(),
    };

    let content = toml::to_string_pretty(&file)?;
    fs::write("presets.toml", content).context("Cannot write presets.toml")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_default_matches_factory_settings() {
        let preset = Preset::builtin_default();
        let defaults = AppSettings::default();

        assert!(preset.builtin);
        assert_eq!(preset.name, DEFAULT_PRESET_NAME);
        assert_eq!(preset.frequency, defaults.frequency);
        assert_eq!(preset.mode, defaults.mode);
        assert_eq!(preset.fft_size, defaults.fft_size);
        assert_eq!(preset.target_fps, defaults.target_fps);
        assert_eq!(preset.sample_rate, defaults.sample_rate);
        assert_eq!(preset.gain_manual, defaults.gain_manual);
        assert_eq!(preset.gain, defaults.gain);
    }

    #[test]
    fn old_preset_files_load_with_defaults_for_new_fields() {
        let file: PresetFile = toml::from_str(
            r#"
            [[presets]]
            name = "Old"
            frequency = 145500000
            mode = "NFM"
            "#,
        )
        .unwrap();

        let preset = &file.presets[0];
        assert_eq!(preset.frequency, 145_500_000);
        assert_eq!(preset.fft_size, AppSettings::default().fft_size);
        assert_eq!(preset.target_fps, AppSettings::default().target_fps);
        assert_eq!(preset.sample_rate, AppSettings::default().sample_rate);
        assert!(!preset.gain_manual);
        assert!(!preset.builtin);
    }

    #[test]
    fn all_preset_fields_survive_a_round_trip() {
        let original = PresetFile {
            presets: vec![Preset {
                name: "Full".into(),
                frequency: 100_300_000,
                mode: "WFM".into(),
                fft_size: 8192,
                target_fps: 45,
                sample_rate: 2_400_000,
                gain_manual: true,
                gain: 496,
                builtin: false,
            }],
        };

        let text = toml::to_string_pretty(&original).unwrap();
        let loaded: PresetFile = toml::from_str(&text).unwrap();
        let preset = &loaded.presets[0];

        assert_eq!(preset.fft_size, 8192);
        assert_eq!(preset.target_fps, 45);
        assert_eq!(preset.sample_rate, 2_400_000);
        assert!(preset.gain_manual);
        assert_eq!(preset.gain, 496);
    }

    #[test]
    fn default_name_is_reserved_regardless_of_case_and_spaces() {
        assert!(is_reserved_name("Default"));
        assert!(is_reserved_name("  default "));
        assert!(!is_reserved_name("Default 2"));
    }
}
