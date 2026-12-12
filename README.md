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

> **Status: pre-release (`v0.1.0-pre5`).** It works end to end, but interfaces may still change.
> See [Known limitations](#known-limitations).

## Features

- Compact, responsive layout for tiny screens, driven by single-key commands
- Live spectrum and ASCII waterfall, with FFT sizes of 2048, 4096, 8192 or 16384 points
- Selectable sample rate (250 kS/s to 2.4 MS/s) and PPM frequency correction
- Demodulation modes: AM, NFM, WFM, CW, USB, LSB, DSB and RAW (I component), with a channel
  filter for each mode, sideband rejection for USB and LSB, AGC for the amplitude modes and
  de-emphasis for WFM
- A separate capture thread and DSP thread, so drawing the screen never makes the radio drop
  samples or the audio stutter
- Audio output through the default sound device
- Manual or automatic tuner gain
- Volume control and a simple squelch
- Direct frequency entry in hertz
- Presets that capture the whole setup (frequency, mode, gain, FFT size and frame rate), plus a
  built-in `Default` preset that restores the factory settings
- Band scanner that steps through a range and counts signals above a threshold, with audio in
  the selected mode while it scans
- Raw IQ recording to disk, and playback of recordings through the same demodulator and audio
  path
- Settings are restored on the next start
- With several SDR devices attached, the program asks which one to use at start-up and
  remembers the choice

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
git clone https://github.com/3b1rd/RetroSDR.git
cd RetroSDR
cargo run --release
```

`settings.toml`, `presets.toml` and recordings are created in the **current working directory**,
so start the program from a directory you are happy to have them in.

### Choosing a device

With one device attached, the program starts straight away. With several, it lists them and asks
for a number before the interface opens:

```text
Several SDR devices found:
  1) RTL-SDR: Generic RTL2832U OEM (serial 00000001)
  2) RTL-SDR: Generic RTL2832U OEM (serial 00000002)
Select a device [1] (q to quit):
```

Enter a number, or press Enter to take the default: the device used last time, or the first one.
`q` quits. The choice is remembered in `settings.toml` by serial number, so give two identical
dongles different serial numbers (`rtl_eeprom -s`) if you want them told apart.

| Option | Effect |
| --- | --- |
| `-l`, `--list` | Print the attached devices and exit |
| `-d N`, `--device N` | Use device number `N` from the list, without asking |
| `-h`, `--help` | Show the options |

When there is no terminal to ask on (a script or a service), the program does not wait for an
answer: it uses the remembered device, or the first one.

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
cargo run --example audio_test
```

## Keys

| Key | Action |
| --- | --- |
| `F` | Enter a frequency in hertz (digits only, `Enter` to apply, `Esc` to cancel) |
| `G` | Choose the tuner gain: `Left`/`Right` to select, `Enter` to apply, `A` for automatic gain |
| `M` | Cycle the mode: AM, NFM, WFM, CW, USB, LSB, DSB, RAW |
| `X` | Cycle the FFT size |
| `Space` | Hide or show the status line, frequency axis and key hints; the spectrum and waterfall grow into the freed rows |
| `B` | Cycle the sample rate: 250k, 1.024M, 1.2M, 2.048M, 2.4M (not while recording) |
| `C` | Enter the frequency correction in ppm, from -999 to 999 |
| `+` / `-` | Raise or lower the target frame rate by 5 FPS (5 to 120) |
| `Up` / `Down` | Raise or lower the volume by 5 % |
| `N` | Switch the squelch on or off; `Left` / `Right` change its threshold by 1 dB |
| `V` | Start a scan (asks for a start and an end frequency in hertz), audio keeps playing in the current mode; press again to stop |
| `R` | Start or stop recording raw IQ |
| `L` | Open the list of recordings to play back; press again during playback to stop |
| `S` | Save the whole current setup as a new preset |
| `P` | Open the preset menu |
| `Q` / `Esc` | Quit |

In the preset menu: `Up`/`Down` select, `Enter` loads, `S` saves the current setup under a default
name, `E` renames, `D` deletes and `Esc` closes the menu.

A preset stores the frequency, mode, gain (manual value or automatic), FFT size, target frame
rate and sample rate. Loading one applies all of them, and also stops a running scan. The volume
and the ppm correction are not part of a preset: they describe your setup and dongle, not a
station. Loading a preset with a different sample rate is not possible while recording.

The first entry, **Default**, is built in. It always holds the factory settings (100 MHz, AM,
automatic gain, 2048-point FFT, 30 FPS, 1.024 MS/s), so you can load it to recover from a preset that did not
work out. It cannot be renamed or deleted, it is not written to `presets.toml`, and the name
`Default` cannot be used for your own presets.

While a prompt (frequency, gain, ppm or preset name) is open, the spectrum is not updated, but
audio and recording carry on in the background.

The status area at the top wraps onto as many lines as the items need (up to five, fewer on short
terminals), and the key hints at the bottom wrap onto up to three rows.

Press `Space` to hide the status line, the frequency axis and the key hints, so the spectrum and the
waterfall use the whole screen. Press it again to bring them back. Status messages still appear in
the title of the spectrum box, and prompts and menus show the full layout while they are open.

### Squelch

The squelch mutes the audio while the channel is quiet. It looks at the level of the spectrum
around the tuned frequency: the width of that channel depends on the mode (WFM ±100 kHz, NFM
±8 kHz, AM and RAW ±6 kHz, USB, LSB and DSB ±3 kHz, CW ±1 kHz). The few bins right at the centre
are ignored, because RTL-SDR dongles show a constant spike there. The level is the average over
the channel, so one strong neighbour or a narrow spur does not open it.

Tune to an empty channel and press `N`: the threshold is set 6 dB above the level at that moment,
and the audio goes quiet. Adjust it with `Left` and `Right`. While the squelch is on, the status
line shows `SQL:` (the threshold) and `SIG:` (the current level, in dBFS), and the level turns
green when the squelch is open. After the level drops, the squelch stays open for 0.3 seconds, so
pauses in speech do not chop the audio. It also works during a scan, so you only hear the
frequencies that have a signal, and during playback.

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
squelch = false         # squelch on or off
squelch_level = -65.0   # squelch threshold in dBFS, -110 to 0
agc = true              # automatic gain control for AM, DSB, USB, LSB and CW
deemphasis_us = 50      # WFM de-emphasis in microseconds: 50, 75 or 0 (off)
```

Invalid values are replaced with safe ones at startup. Changes are written to the file at most
once per second, and again when the program exits.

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

`R` writes `recording-<unix time>-<frequency>Hz-<rate>sps.iq` to the current directory, for
example `recording-1796489500-100300000Hz-1024000sps.iq`. The file contains interleaved unsigned
8-bit I/Q pairs at the current sample rate (1,024,000 samples per second by default), the same raw
format as the `rtl_sdr` command-line tool. The file has no header, so the centre frequency and the
sample rate are stored in the name. Recordings grow quickly, at about 2 MB per second at the
default rate.

## Playback

`L` opens a list of the `.iq` and `.cu8` files in the current directory, newest first. Select one
with `Up`/`Down` and press `Enter`. The recording is played at real-time speed through the same
spectrum, waterfall, demodulator and audio path as the live radio, so you can change the mode
(`M`), the FFT size (`X`) and the frame rate (`+`/`-`) while it plays. The status line shows the
position, for example `PLAY 0:12/1:05`. Press `L` again to stop and return to the radio.
Playback also ends at the end of the file.

Like the preset menu, the list can rename and delete recordings: `E` renames the selected file and
`D` deletes it. Deleting cannot be undone, so `D` has to be pressed twice on the same entry. A
rename only changes the first part of the name. The frequency, sample rate and extension are kept,
so the recording still plays correctly, for example `recording-1796489500-100300000Hz-1024000sps.iq`
renamed to `airport` becomes `airport-100300000Hz-1024000sps.iq`. Both keys are disabled while a
recording is running. The list shows each entry as its name, frequency, sample rate and length.

The frequency and sample rate of a recording are taken from its name. Files made with `R` have
them. For other files, such as those from the `rtl_sdr` tool, add them to the name, for example
`fm-98300000Hz-1024000sps.iq` (parts are separated by `-` or `_`). Without them, the file is
played at 1.024 MS/s and shown at the radio's current frequency. A wrong sample rate changes the
speed and pitch of the audio.

The radio is not used during playback, so its controls (`F`, `G`, `B`, `C`, `V`, `R`, `P` and
`S`) are disabled until you stop. Recording and playback cannot run at the same time. There is no
seeking, pausing or looping yet.

## Signal path

The radio is read on its own thread, in blocks of 8192 samples. A second thread takes the blocks,
writes the recording, computes the spectrum and turns the samples into audio. The terminal only
draws the spectra it receives, so a slow terminal can no longer make the radio lose samples. If
the DSP thread ever falls behind, whole blocks are dropped instead of stalling the radio.

The audio chain works in these steps:

1. A cascade of FIR low-pass filters decimates the IQ stream to a rate that fits the mode
   (about 250 kS/s for WFM, 48 kS/s for NFM, AM, DSB and RAW, 24 kS/s for USB and LSB, 16 kS/s for
   CW), so most of the work happens at a low rate.
2. A channel filter with a width for the mode removes neighbouring channels. USB and LSB use a
   filter that keeps one sideband and rejects the other.
3. For AM, DSB, USB, LSB and CW, automatic gain control brings the signal to a fixed level, so
   weak and strong stations are equally loud. FM modes skip this step.
4. The demodulator runs at the low rate.
5. An audio low-pass filter and a cubic interpolating resampler convert the result to the rate of
   the sound device. The resampling ratio is adjusted slightly to keep the audio queue steady
   when the clocks of the radio and the sound card differ.
6. For WFM, a de-emphasis filter (50 microseconds, or 75 for the Americas) undoes the boost of
   the high frequencies that broadcasters apply.

## Project layout

| Module | Purpose |
| --- | --- |
| `core` | The `SampleSource` and `Radio` traits and the settings and preset files |
| `hardware` | Device discovery (`list_devices`), `RtlSdrSource` (librtlsdr over FFI) and `IqFileSource` (raw IQ files) |
| `dsp` | `SpectrumAnalyzer` (windowed FFT in dBFS), `Demodulator`, FIR decimation, `Resampler` and `AudioChain` |
| `engine` | The capture thread and the DSP thread behind one `Engine` handle |
| `audio` | Audio output built on `cpal` |
| `recording` | `IqRecorder` |
| `scanner` | A hardware-independent scan state machine |
| `cli` | Command-line options and the start-up choice of a device |
| `app` | The terminal UI and the main loop |

RetroSDR is both a library and a binary. Reading a recorded IQ file through `IqFileSource` is
available to library users but is not wired into the UI yet.

## Troubleshooting

- **`RetroSDR error: No supported SDR device found`** (or `Sample source is not available`): no
  RTL-SDR was found. `retrosdr --list` shows what the program sees. Check that it is plugged in. If it is, you may be missing permission to use the USB device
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
- Only RTL-SDR dongles are supported so far, and the device cannot be changed without
  restarting the program. Support for HackRF, SDRplay (Mirics), LimeSDR and Airspy is planned,
  and more receivers after that. The sample rate is chosen from a fixed list, and the higher rates need
  noticeably more CPU, which matters on small ARM boards.
- WFM is mono, with no stereo decoding, and the channel filters have fixed widths for each mode.
  The AGC and the de-emphasis can only be changed in `settings.toml`, not from the keyboard.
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

The tests cover the FFT, the filters, the resampler, the audio chain, the DSP thread and the
scanner and do not need hardware.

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
