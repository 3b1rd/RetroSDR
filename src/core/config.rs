//! Persistent settings and tuning presets.
//!
//! Both files are plain TOML and are read from and written to the current working directory.
//! A missing file is created with defaults on first use.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// A saved tuning: a named frequency plus the demodulation mode to use with it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    /// Display name shown in the preset menu.
    pub name: String,
    /// Centre frequency in hertz.
    pub frequency: u32,
    /// Demodulation mode label, such as `"AM"` or `"WFM"`.
    pub mode: String,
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
    /// `true` for manual tuner gain, `false` for automatic gain control.
    pub gain_manual: bool,
    /// Manual tuner gain in tenths of a decibel (the unit used by librtlsdr, so 496 is 49.6 dB).
    pub gain: i32,
    /// Audio output volume in the range `0.0..=1.0`.
    pub volume: f32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            frequency: 100_000_000,
            mode: "AM".into(),
            fft_size: 2048,
            target_fps: 30,
            gain_manual: false,
            gain: 0,
            volume: 0.15,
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
pub fn load_presets() -> Result<Vec<Preset>> {
    let path = Path::new("presets.toml");

    if !path.exists() {
        save_presets(&[])?;
        return Ok(Vec::new());
    }

    let content = fs::read_to_string(path).context("Cannot read presets.toml")?;
    let file: PresetFile = toml::from_str(&content).context("Invalid presets.toml")?;

    Ok(file.presets)
}

/// Writes `presets` to `presets.toml`, replacing any existing file.
pub fn save_presets(presets: &[Preset]) -> Result<()> {
    let file = PresetFile {
        presets: presets.to_vec(),
    };

    let content = toml::to_string_pretty(&file)?;
    fs::write("presets.toml", content).context("Cannot write presets.toml")?;

    Ok(())
}
