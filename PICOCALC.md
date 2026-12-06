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

<<<<<<< HEAD
=======
*(Note: If you encounter a missing library error for `librtlsdr.so.0` when using an older binary build, create a symlink to `librtlsdr.so.2`:)*

```sh
sudo ln -sf /usr/lib/arm-linux-gnueabihf/librtlsdr.so.2 /usr/lib/arm-linux-gnueabihf/librtlsdr.so.0
sudo ldconfig
```

>>>>>>> 1dba96f42262cfc73689f4652f8a1223ca3ab1aa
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
<<<<<<< HEAD
   sudo usermod -aG plugdev $USER
=======
   sudo usermod -aG plugdev \$USER
>>>>>>> 1dba96f42262cfc73689f4652f8a1223ca3ab1aa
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

<<<<<<< HEAD
## 5. Troubleshooting

- **`Segmentation fault` right after `Found ... tuner`:** the binary was built without the 64-bit
  `time_t` workaround that Ubuntu 24.04 on 32-bit ARM needs. Use the binary from the GitHub
  Releases page, or build your own with `scripts/build-armv7.sh` (see below). The old
  `librtlsdr.so.0` symlink is not needed and does not help.
- **`Sample source is not available`:** see the USB permissions and DVB-T driver steps above.

---

## 6. Building Your Own Binary

Do not compile on the device itself. Build on a PC with podman or docker and ARM emulation:

```sh
git clone https://github.com/NixPokeFun/RetroSDR.git
cd RetroSDR
scripts/build-armv7.sh
scp dist/retrosdr-armv7-linux-gnueabihf lyra@<ip-of-picocalc>:~/retrosdr/
```

On Fedora, install the emulation first with `sudo dnf install qemu-user-static` and
`sudo systemctl restart systemd-binfmt`. The script builds inside an Ubuntu 24.04 container, so the
binary matches the libraries on the PicoCalc. It checks that the result links against
`librtlsdr.so.2` and `libasound.so.2` and writes `dist/SHA256SUMS`.

---

## 7. Performance & Memory Tips for PicoCalc

- **Keep FFT size at `2048`:** Larger FFT sizes (`8192` or `16384`) use more CPU and RAM on the Cortex-A7 cores.
- **Sample rate:** Press `B` to cycle the sample rate. Lower rates need less CPU, and the default 1.024M is a good starting point. Go higher only if the UI and audio stay smooth.
=======
## 5. Performance & Memory Tips for PicoCalc

- **Keep FFT size at `2048`:** Larger FFT sizes (`8192` or `16384`) use more CPU and RAM on the Cortex-A7 cores.
>>>>>>> 1dba96f42262cfc73689f4652f8a1223ca3ab1aa
- **Target FPS:** If the UI feels sluggish or audio stutters, lower the frame rate to `15`–`20` FPS using the `-` key.
- **Optional Swap File:** Since the Luckfox Lyra has ~118 MB of RAM, adding a small swap file prevents out-of-memory kills when running alongside other services:
  ```sh
  sudo fallocate -l 256M /swapfile
  sudo chmod 600 /swapfile
  sudo mkswap /swapfile
  sudo swapon /swapfile
  ```
- **IQ Recordings:** Raw IQ files grow at ~2 MB/s. Make sure you have enough free space on your SD card/eMMC before pressing `R`.
