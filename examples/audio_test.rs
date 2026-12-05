//! Plays a 440 Hz test tone for about five seconds on the default audio device.
//!
//! Run with `cargo run --example audio_test` to check that audio output works without
//! needing an RTL-SDR dongle.

use retrosdr::audio::AudioOutput;
use std::{thread, time::Duration};

fn main() -> anyhow::Result<()> {
    let audio = AudioOutput::new()?;
    audio.set_volume(0.15);

    println!("Device: {}", audio.device_name());
    println!("Sample rate: {} Hz", audio.sample_rate());
    println!("Channels: {}", audio.channels());

    let rate = audio.sample_rate() as f32;
    let mut phase = 0.0_f32;
    let step = 2.0 * std::f32::consts::PI * 440.0 / rate;

    for _ in 0..500 {
        let mut block = Vec::with_capacity(480);

        for _ in 0..480 {
            block.push(0.3 * phase.sin());
            phase += step;
            if phase >= 2.0 * std::f32::consts::PI {
                phase -= 2.0 * std::f32::consts::PI;
            }
        }

        audio.send_samples(&block);
        thread::sleep(Duration::from_millis(10));
    }

    Ok(())
}
