# RetroSDR

A modular software-defined radio receiver for the terminal, built for RTL-SDR dongles.
It shows a live spectrum and waterfall, demodulates the signal to audio and runs entirely in a
text-mode UI.

The interface is intentionally very compact. It is designed for the small screens of Linux
cyberdecks and handhelds such as the PicoCalc, PocketTerm35 or HackBerry Pi: the status line
wraps, optional rows are hidden and labels are shortened as the terminal gets narrower or
shorter, and every function is reachable with a single key. It runs just as well in a regular
terminal emulator on a desktop.

For setup instructions for the ClockworkPi PicoCalc, see [PICOCALC.md](PICOCALC.md).

<<<<<<< HEAD
> **Status: pre-release (`v0.1.0-pre2`).** It works end to end, but the feature set is small, the
> DSP is basic and interfaces may change. See [Known limitations](#known-limitations).
=======
> **Status: pre-release (`v0.1.0-pre1`).** It works end to end, but the feature set is small,
> the DSP is basic and interfaces may change. See [Known limitations](#known-limitations).
>>>>>>> 1dba96f42262cfc73689f4652f8a1223ca3ab1aa

## Features

- Compact, responsive layout for tiny screens, driven by single-key commands
- Live spectrum and ASCII waterfall, with FFT sizes of 2048, 4096, 8192 or 16384 points
- Selectable sample rate (250 kS/s to 2.4 MS/s) and PPM frequency correction
- Demodulation modes: AM, NFM, WFM, CW, USB, LSB, DSB and RAW (I component)
- Audio output through the default sound device
- Manual or automatic tuner gain
- Direct frequency entry in hertz
- Presets that capture the whole setup (frequency, mode, gain, FFT size and frame rate), plus a
  built-in `Default` preset that restores the factory settings
- Band scanner that steps through a range and counts signals above a threshold, with audio in
  the selected mode while it scans
- Raw IQ recording to disk
- Settings are restored on the next start

## Requirements

- An RTL-SDR dongle (RTL2832U based)
- **Linux.** The RTL-SDR library is currently linked by its exact file name,
  `librtlsdr.so.2` (see [Known limitations](#known-limitations))
- Rust 1.88 or newer (edition 2024)
- `librtlsdr` 2.x installed (the package that provides `librtlsdr.so.2`)
- ALSA development headers, needed to build the audio backend

On Debian or Ubuntu:

```sh
sudo apt install librtlsdr2 libasound2-dev
```

Package names differ between distributions. On Arch Linux the packages are `rtl-sdr` and
`alsa-lib`.

## Prebuilt binary

Each release includes `retrosdr-armv7-linux-gnueabihf`, a binary for 32-bit ARM devices running
Ubuntu 24.04 or newer, such as the PicoCalc with a Luckfox Lyra. See [PICOCALC.md](PICOCALC.md)
for installing the runtime libraries and running it. The SHA-256 checksum is given in the release
notes. On other systems, build from source.

## Build and run

```sh
git clone https://github.com/NixPokeFun/RetroSDR.git
cd RetroSDR
cargo run --release
```

`settings.toml`, `presets.toml` and recordings are created in the **current working directory**,
so start the program from a directory you are happy to have them in.

### 32-bit ARM

On 32-bit ARM systems that use a 64-bit `time_t` (Ubuntu 24.04, Debian 13 and newer), a plain
`cargo build` produces a binary that crashes with a segmentation fault as soon as audio starts.
The `alsa` crate and the Rust `libc` crate disagree about the size of a timestamp, so libasound
overflows a buffer. Use the build script instead. It builds in an Ubuntu 24.04 container with the
workaround applied and writes the binary and its checksum to `dist/`:

```sh
scripts/build-armv7.sh
```

It needs podman or docker and ARM emulation on the host (`qemu-user-static` with binfmt; Docker
Desktop includes it). The first run is slow because everything is compiled under emulation. The
script explains the workaround in detail. It leaves the repository's sources untouched.

### Audio test

To check that audio works without a dongle, play a test tone:

```sh
cargo run --bin audio_test
```

## Keys

| Key | Action |
| --- | --- |
| `F` | Enter a frequency in hertz (digits only, `Enter` to apply, `Esc` to cancel) |
| `G` | Choose the tuner gain: `Left`/`Right` to select, `Enter` to apply, `A` for automatic gain |
| `M` | Cycle the mode: AM, NFM, WFM, CW, USB, LSB, DSB, RAW |
| `X` | Cycle the FFT size |
| `B` | Cycle the sample rate: 250k, 1.024M, 1.2M, 2.048M, 2.4M (not while recording) |
| `C` | Enter the frequency correction in ppm, from -999 to 999 |
| `+` / `-` | Raise or lower the target frame rate by 5 FPS (5 to 120) |
| `V` | Start a scan (asks for a start and an end frequency in hertz), audio keeps playing in the current mode; press again to stop |
| `R` | Start or stop recording raw IQ |
| `S` | Save the whole current setup as a new preset |
| `P` | Open the preset menu |
| `Q` / `Esc` | Quit |

In the preset menu: `Up`/`Down` select, `Enter` loads, `N` creates a named preset, `S` saves the
current setup under a default name, `E` renames, `D` deletes and `Esc` closes the menu.

A preset stores the frequency, mode, gain (manual value or automatic), FFT size, target frame
rate and sample rate. Loading one applies all of them, and also stops a running scan. The volume
and the ppm correction are not part of a preset: they describe your setup and dongle, not a
station. Loading a preset with a different sample rate is not possible while recording.

The first entry, **Default**, is built in. It always holds the factory settings (100 MHz, AM,
automatic gain, 2048-point FFT, 30 FPS, 1.024 MS/s), so you can load it to recover from a preset that did not
work out. It cannot be renamed or deleted, it is not written to `presets.toml`, and the name
`Default` cannot be used for your own presets.

While the frequency, gain or preset-name prompt is open, sampling is paused, so audio stops until
the prompt closes.

Status messages such as "Preset saved" or "SCAN DONE: 3 hits" appear in the title of the spectrum
box for five seconds.

During a scan the radio hops to the next frequency once per display frame and audio keeps playing
in the selected mode, so you hear each frequency briefly. Lower the frame rate with `-` for a
longer dwell on each frequency. Recording is suspended while a scan is running.

## Configuration

`settings.toml` is created on first run and updated automatically as you change things. It can
also be edited by hand while the program is not running:

```toml
[settings]
frequency = 100000000   # centre frequency in Hz
mode = "AM"             # AM, NFM, WFM, CW, USB, LSB, DSB or RAW
fft_size = 2048         # 2048, 4096, 8192 or 16384
target_fps = 30         # 5 to 120
sample_rate = 1024000   # 250000, 1024000, 1200000, 2048000 or 2400000
ppm = 0                 # frequency correction, -999 to 999
gain_manual = false     # false = automatic gain
gain = 0                # manual gain in tenths of a dB (496 = 49.6 dB)
volume = 0.15           # 0.0 to 1.0
```

There is no key for the volume yet, so set it here. Invalid values are replaced with safe ones
at startup.

**PPM correction.** The crystal in an RTL-SDR dongle is typically off by some parts per million,
which shifts every frequency by that fraction (at 100 MHz, 1 ppm is 100 Hz). Tune to a signal with
a known frequency, press `C` and adjust the value until the peak lines up. The sign is the same
as for the `-p` option of `rtl_fm` and the other `rtl_*` tools, so a value you already know can be
reused.

`presets.toml` holds the saved presets:

```toml
[[presets]]
name = "Example"
frequency = 100000000
mode = "WFM"
fft_size = 4096
target_fps = 30
sample_rate = 1024000
gain_manual = true
gain = 496              # tenths of a dB; ignored when gain_manual is false
```

Presets written by earlier versions, which contain only `name`, `frequency` and `mode`, still
load. The missing fields take the default values (2048-point FFT, 30 FPS, 1.024 MS/s, automatic gain).

## Recordings

`R` writes `recording-<unix time>.iq` to the current directory. The file contains interleaved
unsigned 8-bit I/Q pairs at the current sample rate (1,024,000 samples per second by default),
the same raw format as the `rtl_sdr` command-line tool. There is no header, so note the centre
frequency and the sample rate yourself. Recordings grow
quickly, at about 2 MB per second.

## Project layout

| Module | Purpose |
| --- | --- |
| `core` | The `SampleSource` trait and the settings and preset files |
| `hardware` | `RtlSdrSource` (librtlsdr over FFI) and `IqFileSource` (raw IQ files) |
| `dsp` | `SpectrumAnalyzer` (windowed FFT in dBFS) and `Demodulator` |
| `audio` | Audio output built on `cpal` |
| `recording` | `IqRecorder` |
| `scanner` | A hardware-independent scan state machine |
| `app` | The terminal UI and the main loop |

RetroSDR is both a library and a binary. Reading a recorded IQ file through `IqFileSource` is
available to library users but is not wired into the UI yet.

## Troubleshooting

- **`RetroSDR error: Sample source is not available`**: no RTL-SDR was found at device index 0.
  Check that it is plugged in. If it is, you may be missing permission to use the USB device
  (install the udev rules shipped with the rtl-sdr package and replug the dongle), or the kernel
  DVB-T driver may have claimed it (blacklist `dvb_usb_rtl28xxu`).
- **`No default audio output device`**: no usable sound output was found.
- **Segmentation fault right after `Found ... tuner` on a 32-bit ARM board**: the binary was built
  without the 64-bit `time_t` workaround. Use the release binary or `scripts/build-armv7.sh`, see
  [32-bit ARM](#32-bit-arm).
- **Link error about `librtlsdr.so.2`**: install librtlsdr 2.x. Older packages that provide only
  `librtlsdr.so.0` are not supported by the current build.

## Known limitations

- Linux only. The `#[link]` attribute in `src/hardware/rtl_sdr.rs` hard-codes the file name
  `librtlsdr.so.2`.
- Only the first RTL-SDR device is used. The sample rate is chosen from a fixed list, and the
  higher rates need noticeably more CPU, which matters on small ARM boards.
- The DSP is deliberately simple: there is no channel filtering, the audio low-pass is a
  single-pole filter, resampling takes the nearest sample, WFM is mono and SSB does not reject the
  opposite sideband. Expect modest audio quality.
- Scan step (100 kHz) and detection threshold (-45 dB) are fixed. The scanner does not stop on a
  signal, so scan audio is a series of short snippets.
- Settings, presets and recordings are stored in the current working directory.
- Building for 32-bit ARM needs the workaround in `scripts/build-armv7.sh`, until the audio
  dependency handles a 64-bit `time_t` on its own.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets
cargo test
```

The tests cover the FFT, the demodulators and the scanner and do not need hardware.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this work, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

RetroSDR loads `librtlsdr` (GPL-2.0-or-later) at run time. It is not included in this repository.
If you distribute binaries of RetroSDR, check the license terms that apply to the combined work.
