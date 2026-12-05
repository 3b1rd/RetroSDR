# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/).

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

[0.1.0-pre1]: https://github.com/NixPokeFun/RetroSDR/releases/tag/v0.1.0-pre1
