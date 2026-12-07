# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0-pre3] - 2026-12-07

### Added

- Playback of recorded IQ files (`L`). A list of the `.iq` and `.cu8` files in the current
  directory opens, and the selected file is played at real-time speed through the same spectrum,
  waterfall, demodulator and audio path as the live radio. The mode, FFT size and frame rate can
  be changed during playback. The status line shows the position
- Recordings made with `R` now carry the centre frequency and sample rate in their file name
  (`recording-<time>-<frequency>Hz-<rate>sps.iq`), which playback uses. Older files are played at
  1.024 MS/s
- Volume control with `Up` and `Down`, in steps of 5 %, saved in the settings. The volume is
  shown in the status line
- A simple squelch (`N`). It measures the level of the channel around the tuned frequency, mutes
  the audio below an adjustable threshold (`Left` and `Right`) and holds the gate open briefly
  so pauses in speech do not chop the audio. The threshold is set automatically when the
  squelch is switched on. It also works during scans and playback, and the status line shows the
  threshold and the current level
- Hiding of the interface with `Space`. The status line, the frequency axis and the key hints are
  hidden, and the spectrum and the waterfall grow into the freed rows. `Space` brings them back.
  Prompts and menus always show the full layout while they are open
- The list of recordings can now rename (`E`) and delete (`D`) files, like the preset menu. A
  rename keeps the frequency, sample rate and extension in the file name, so playback still works.
  Deleting asks for a second press of `D` on the same entry. The list shows the name of each
  recording

### Changed

- The key hints at the bottom now list `X:FFT`, which was missing
- The preset menu no longer has `N` (new named preset). `S` saves a new preset and `E` renames it
- The status area now wraps onto up to five lines (fewer on short terminals) instead of two, so
  more items fit on narrow terminals. The key hints at the bottom wrap onto up to three rows
- `settings.toml` is written at most once per second, and when the program exits. Before, it was
  rewritten on every change, which meant on every step of a scan, and every step of a held key
  now that the volume is saved too

### Fixed

- The status line could cut off the last character of an item. Its first line was counted two
  characters too short, the second line forgot the space before an item when it already held
  something, and the REC indicator was not counted on wider terminals. Placement of items now
  uses one function with exact limits, covered by tests
- The main loop waited up to 1 ms for a key press on every pass, which capped the sample
  throughput at roughly 2 MS/s. It now only checks for a waiting key, because the read already
  paces the loop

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

[Unreleased]: https://github.com/NixPokeFun/RetroSDR/compare/v0.1.0-pre3...HEAD
[0.1.0-pre3]: https://github.com/NixPokeFun/RetroSDR/compare/v0.1.0-pre2...v0.1.0-pre3
[0.1.0-pre2]: https://github.com/NixPokeFun/RetroSDR/compare/v0.1.0-pre1...v0.1.0-pre2
[0.1.0-pre1]: https://github.com/NixPokeFun/RetroSDR/releases/tag/v0.1.0-pre1
