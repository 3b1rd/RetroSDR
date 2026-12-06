# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/).

## [0.1.0-pre2] - 2026-12-06

### Added

- Audio now keeps playing during a scan, in the currently selected demodulation mode
- Selectable sample rate (`B`): 250k, 1.024M, 1.2M, 2.048M and 2.4M samples per second. It is
  saved in the settings and in presets, and shown in the status line
- PPM frequency correction (`C`), saved in the settings and shown in the status line
- Status messages, such as "Preset saved" or "SCAN DONE", are now visible in the title of the
  spectrum box. Before, they were only shown while a prompt was open
- Built-in `Default` preset with the factory settings. It always comes first, cannot be renamed
  or deleted, and is not written to `presets.toml`
- `PICOCALC.md`, a setup guide for the ClockworkPi PicoCalc, and a prebuilt ARMv7 binary
- `scripts/build-armv7.sh`, which builds the ARMv7 binary in an Ubuntu 24.04 container with the
  workaround described under Fixed

### Changed

- Presets now store the whole setup: frequency, mode, gain, FFT size and target frame rate.
  Presets from earlier versions still load, with defaults for the new fields
- Loading a preset stops a running scan
- New presets get the lowest unused `Preset N` name instead of one based on the list length
- Release binaries are stripped
- Removed the unused `tracing` and `tracing-subscriber` dependencies

### Fixed

- Segmentation fault on 32-bit ARM systems with a 64-bit `time_t` (Ubuntu 24.04, Debian 13 and
  newer). The `alsa` crate gave libasound a timestamp buffer that was too small, which corrupted
  the stack as soon as audio started. The build now uses a 64-bit `time_t` layout, see
  `scripts/build-armv7.sh`
- Removed an unused variable warning in the main loop

## [0.1.0-pre1] - 2026-12-05

First public pre-release.

### Added

- Compact terminal UI for small screens (cyberdecks and handhelds) with a live spectrum, an
  ASCII waterfall and a status line that adapts to the terminal size
- RTL-SDR input through librtlsdr, with manual and automatic gain
- Demodulation modes AM, NFM, WFM, CW, USB, LSB, DSB and RAW
- Audio output through the default sound device
- Frequency entry, FFT size selection and frame rate control
- Presets stored in `presets.toml` and settings stored in `settings.toml`
- Band scanner with a fixed 100 kHz step and a -45 dB threshold
- Raw IQ recording, and an `IqFileSource` for reading recordings from library code
- `audio_test` example for checking audio output

[0.1.0-pre2]: https://github.com/NixPokeFun/RetroSDR/compare/v0.1.0-pre1...v0.1.0-pre2
[0.1.0-pre1]: https://github.com/NixPokeFun/RetroSDR/releases/tag/v0.1.0-pre1
