# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0-pre5] - 2026-12-12

### Added

- Device selection at start-up. With several SDR devices attached, the program lists them and
  asks for a number before the interface opens. An empty answer takes the device used last time
  (remembered by serial number in the new `device` setting), or the first one; `q` quits
- `--list` prints the attached devices, `--device N` picks one without asking and `--help` shows
  the options. Without a terminal to ask on, the remembered or the first device is used
- A `Radio` trait (`core::Radio`) for everything the engine needs from a live receiver, and
  `hardware::list_devices` and `DeviceInfo` for finding them. Supporting another receiver now
  means implementing `Radio` and teaching `list_devices` about it

### Changed

- `Engine::start` takes a `Box<dyn Radio>` instead of an `RtlSdrSource`. `RtlSdrSource`
  implements `Radio`, and its own methods are unchanged
- The clearer error `No supported SDR device found` replaces `Sample source is not available`
  when nothing is attached

### Fixed

- With several RTL-SDR dongles attached, the first one was always used and the others could not
  be selected

## [0.1.0-pre4] - 2026-12-08

### Added

- A new audio chain (`dsp::AudioChain`). The IQ stream is decimated by a cascade of FIR filters
  to a rate that fits the mode, passed through a channel filter for that mode, demodulated at the
  low rate and resampled to the sound device with a cubic interpolating resampler. Before, the
  demodulator ran on every sample at the full sample rate, without any channel filter, and the
  audio was thinned by taking every N-th sample (which aliased). NFM at 2.4 MS/s needs far less
  CPU
- USB and LSB now reject the opposite sideband
- A capture thread and a DSP thread (`engine::Engine`). The capture thread only reads the radio,
  and the DSP thread records, demodulates, runs the squelch, computes the spectrum and feeds the
  audio. Drawing the screen or a slow terminal can no longer make the radio drop samples or the
  audio stutter. Blocks are dropped, not the radio stalled, if the DSP thread falls behind
- The audio resampling ratio is adjusted slightly to keep the audio queue steady when the clock of
  the sound card differs from the clock of the radio
- WFM de-emphasis. The time constant is 50 microseconds by default and can be set to 75 (the
  Americas) or switched off with `deemphasis_us` in `settings.toml`
- Automatic gain control (AGC) for AM, DSB, USB, LSB and CW, so weak and strong stations come out
  at the same loudness. FM modes do not need it. It can be switched off with `agc = false` in
  `settings.toml`

### Changed

- Audio and recording now continue while a prompt is open, instead of pausing. Only the display
  waits
- The waterfall gets a new row for every displayed frame, so it scrolls at the target frame rate.
  Before, it got one row for every block of samples, so its speed depended on the sample rate and
  the FFT size
- The squelch hold time is now measured in time (0.3 s) instead of in blocks
- The DC blocker in the demodulator now has a corner frequency of about 20 Hz at any sample
  rate. Before, its corner moved with the sample rate it ran at
- `RtlSdrSource` can now be moved to another thread (`Send`)

### Fixed

- The DC blocker in the demodulator could end up in denormal numbers after a loud signal, which
  made it very slow on many CPUs. Tiny values are now flushed to zero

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

[Unreleased]: https://github.com/3b1rd/RetroSDR/compare/v0.1.0-pre5...HEAD
[0.1.0-pre5]: https://github.com/3b1rd/RetroSDR/compare/v0.1.0-pre4...v0.1.0-pre5
[0.1.0-pre4]: https://github.com/3b1rd/RetroSDR/compare/v0.1.0-pre3...v0.1.0-pre4
[0.1.0-pre3]: https://github.com/3b1rd/RetroSDR/compare/v0.1.0-pre2...v0.1.0-pre3
[0.1.0-pre2]: https://github.com/3b1rd/RetroSDR/compare/v0.1.0-pre1...v0.1.0-pre2
[0.1.0-pre1]: https://github.com/3b1rd/RetroSDR/releases/tag/v0.1.0-pre1
