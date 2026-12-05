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

*(Note: If you encounter a missing library error for `librtlsdr.so.0` when using an older binary build, create a symlink to `librtlsdr.so.2`:)*

```sh
sudo ln -sf /usr/lib/arm-linux-gnueabihf/librtlsdr.so.2 /usr/lib/arm-linux-gnueabihf/librtlsdr.so.0
sudo ldconfig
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
   sudo usermod -aG plugdev \$USER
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

## 5. Performance & Memory Tips for PicoCalc

- **Keep FFT size at `2048`:** Larger FFT sizes (`8192` or `16384`) use more CPU and RAM on the Cortex-A7 cores.
- **Target FPS:** If the UI feels sluggish or audio stutters, lower the frame rate to `15`–`20` FPS using the `-` key.
- **Optional Swap File:** Since the Luckfox Lyra has ~118 MB of RAM, adding a small swap file prevents out-of-memory kills when running alongside other services:
  ```sh
  sudo fallocate -l 256M /swapfile
  sudo chmod 600 /swapfile
  sudo mkswap /swapfile
  sudo swapon /swapfile
  ```
- **IQ Recordings:** Raw IQ files grow at ~2 MB/s. Make sure you have enough free space on your SD card/eMMC before pressing `R`.
