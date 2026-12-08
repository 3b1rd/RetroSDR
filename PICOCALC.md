# Running RetroSDR on ClockworkPi PicoCalc (Luckfox Lyra)

This guide covers running the prebuilt `armv7` binary of **RetroSDR** on the **ClockworkPi PicoCalc** powered by the **Luckfox Lyra** module (Ubuntu 24.04 LTS `armv7l`).

## Hardware & OS Notes

- **Architecture:** `armv7l` (`armv7-unknown-linux-gnueabihf`)
- **Display:** 320×320 terminal screen (RetroSDR automatically adapts its layout, wraps status lines, and hides optional rows to fit)
- **Audio:** Onboard PWM sound card (`picocalc-snd-pwm`)
- **Memory:** ~118 MB total RAM — running the prebuilt binary is strongly recommended instead of compiling on the device.

---

## 1. Install Runtime Dependencies

Update the package index and install the RTL-SDR runtime library, udev rules, and ALSA support:

```sh
sudo apt update
sudo apt install -y librtlsdr2 rtl-sdr libasound2t64 alsa-utils
```

---

## 2. Configure Default Audio Output (`picocalc-snd-pwm`)

Verify that the PicoCalc onboard PWM audio device is recognized:

```sh
aplay -l
```

You should see `card 0: picocalcsndpwm [picocalc-snd-pwm]`. To make sure ALSA routes RetroSDR's audio output directly to this card by default, create `/etc/asound.conf`:

```sh
sudo tee /etc/asound.conf > /dev/null << 'ASND'
pcm.!default {
    type plug
    slave.pcm "hw:0,0"
}
ctl.!default {
    type hw
    card 0
}
ASND
```

You can adjust the playback volume using `alsamixer` or by editing `volume` in `settings.toml` (default is `0.15`).

---

## 3. USB Permissions & DVB-T Kernel Driver

Plug your RTL-SDR dongle into the PicoCalc USB port and check that it is detected:

```sh
lsusb
```

1. **Allow non-root USB access:** Add your user (`lyra`) to the `plugdev` group and reload udev rules:
   ```sh
   sudo usermod -aG plugdev $USER
   sudo udevadm control --reload-rules && sudo udevadm trigger
   ```
   *(Replug the dongle or log out and back in for group changes to take effect.)*

2. **Prevent kernel DVB-T driver conflict:** If RetroSDR reports `Sample source is not available` or `usb_claim_interface error -6`, blacklist the default TV tuner kernel module:
   ```sh
   echo "blacklist dvb_usb_rtl28xxu" | sudo tee /etc/modprobe.d/blacklist-rtlsdr.conf
   sudo modprobe -r dvb_usb_rtl28xxu 2>/dev/null || true
   ```

---

## 4. Download and Run RetroSDR

Download the `retrosdr-armv7-linux-gnueabihf` binary from the **GitHub Releases** page (or transfer it from your PC via `scp`), place it in a dedicated directory, and make it executable:

```sh
mkdir -p ~/retrosdr && cd ~/retrosdr
# Transfer or download retrosdr-armv7-linux-gnueabihf into this folder
chmod +x retrosdr-armv7-linux-gnueabihf
./retrosdr-armv7-linux-gnueabihf
```

*(Note: `settings.toml`, `presets.toml`, and recorded `.iq` files are saved in the current working directory.)*

---

## 5. Troubleshooting

- **`Segmentation fault` right after `Found ... tuner`:** the binary was built without the 64-bit
  `time_t` workaround that Ubuntu 24.04 on 32-bit ARM needs. Use the binary from the GitHub
  Releases page, or build your own with `scripts/build-armv7.sh` (see below). The old
  `librtlsdr.so.0` symlink is not needed and does not help.
- **`Sample source is not available`:** see the USB permissions and DVB-T driver steps above.

---

## 6. Building Your Own Binary

Do not compile on the device itself. Build on a PC with `scripts/build-armv7.sh`. The script
compiles inside an Ubuntu 24.04 container that pretends to be a 32-bit ARM machine, so the binary
matches the libraries on the PicoCalc. You do **not** need to install Rust on your PC: the script
installs its own copy inside the container.

### What you need on the PC

- `podman` or `docker`. If both are installed, `podman` is used. To force one, set
  `CONTAINER_RUNTIME=docker` or `CONTAINER_RUNTIME=podman` in front of the command.
- ARM emulation, so the PC can run the ARM container. Docker Desktop has it built in. Otherwise
  install it:
  - Debian and Ubuntu: `sudo apt install -y podman qemu-user-static binfmt-support`
  - Fedora: `sudo dnf install qemu-user-static`, then `sudo systemctl restart systemd-binfmt`
- Several GB of free disk space and an internet connection, because the container downloads
  Ubuntu packages, Rust and the crates RetroSDR depends on.

On a 32-bit ARM machine no emulation is needed. If the emulator is missing, the script warns
about it at the start, instead of failing later with a confusing `exec format error`.

### Running it

```sh
git clone https://github.com/3b1rd/RetroSDR.git
cd RetroSDR
scripts/build-armv7.sh
```

The first run takes a long time, often 10 minutes or more, because everything is compiled under
emulation. Later runs are much faster: the Rust toolchain, the downloaded crates and the compiled
dependencies are kept in three container volumes (`retrosdr-cargo`, `retrosdr-rustup` and
`retrosdr-target`). To start from scratch, remove them with `podman volume rm retrosdr-cargo
retrosdr-rustup retrosdr-target` (or `docker volume rm ...`).

### What the script does

1. Picks `podman` or `docker` and checks that ARM emulation is registered.
2. Starts an `ubuntu:24.04` container for `linux/arm/v7` and mounts the repository into it.
3. Installs the build tools, `librtlsdr2` and the ALSA headers with `apt`, and installs Rust with
   `rustup` (minimal profile) on the first run.
4. Copies the sources to a temporary directory inside the container, so your repository, and its
   `Cargo.lock` in particular, are not changed.
5. Applies a workaround for a crash that Ubuntu 24.04 causes on 32-bit ARM. That system uses a
   64-bit `time_t`, but the Rust `libc` crate assumes a 32-bit one, so the `alsa` crate gives
   libasound a buffer that is too small and the program crashes with a segmentation fault as soon
   as audio starts. The script builds with the 64-bit layout and builds `alsa` from a patched
   temporary copy. The patch is checked, and the script stops with an error if a new `alsa`
   version no longer matches it.
6. Runs `cargo build --release`.
7. Checks that the binary is linked against `librtlsdr.so.2` and `libasound.so.2`, and stops if
   not.
8. Copies the result to `dist/` and prints the libraries it needs and the highest glibc version it
   requires.

### The result

The script creates two files in the `dist/` folder of the repository:

- `retrosdr-armv7-linux-gnueabihf`, the binary
- `SHA256SUMS`, its checksum, which you can compare with `sha256sum` on the PicoCalc (and put in
  the release notes)

Copy the binary to the PicoCalc:

```sh
scp dist/retrosdr-armv7-linux-gnueabihf lyra@<ip-of-picocalc>:~/retrosdr/
```

Then follow section 4 to run it.

### If it fails

- **`error: neither podman nor docker was found`:** install one of them, see above.
- **`exec format error` or a warning about `qemu-arm`:** the ARM emulation is missing or not
  active. Install it as described above. On Fedora, do not forget to restart `systemd-binfmt`.
- **A download error:** check the internet connection and run the script again. The downloaded
  parts that are already cached are not fetched twice.
- **`Permission denied` on `dist/` after using Docker:** the script fixes the owner of `dist/` at
  the end. If it was interrupted before that, run `sudo chown -R $USER: dist`.
- **`error: the alsa ... source no longer matches the expected patch`:** a newer version of the
  `alsa` crate changed the code the script patches. The workaround in the script has to be
  updated.

---

## 7. Performance & Memory Tips for PicoCalc

- **Keep FFT size at `2048`:** Larger FFT sizes (`8192` or `16384`) use more CPU and RAM on the Cortex-A7 cores.
- **Sample rate:** Press `B` to cycle the sample rate. Lower rates need less CPU, and the default 1.024M is a good starting point. Go higher only if the UI and audio stay smooth.
- **Target FPS:** If the UI feels sluggish or audio stutters, lower the frame rate to `15`–`20` FPS using the `-` key.
- **Optional Swap File:** Since the Luckfox Lyra has ~118 MB of RAM, adding a small swap file prevents out-of-memory kills when running alongside other services:
  ```sh
  sudo fallocate -l 256M /swapfile
  sudo chmod 600 /swapfile
  sudo mkswap /swapfile
  sudo swapon /swapfile
  ```
- **IQ Recordings:** Raw IQ files grow at ~2 MB/s. Make sure you have enough free space on your SD card/eMMC before pressing `R`.
