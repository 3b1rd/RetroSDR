//! Level measurement of the tuned channel, used by the squelch.

use super::DemodMode;

/// Average level, in dBFS, of the spectrum bins that make up the channel around the centre.
///
/// The width of the channel depends on the mode. The bins right at the centre are left out,
/// because RTL-SDR dongles show a constant spike there (the DC offset) that would keep the
/// squelch open. Averaging, rather than taking the peak, also keeps single narrow spurs from
/// opening it.
pub fn channel_level(spectrum: &[f32], sample_rate: u32, mode: DemodMode) -> f32 {
    const SILENCE: f32 = -120.0;

    let size = spectrum.len();
    if size < 16 {
        return SILENCE;
    }

    let half_width_hz = match mode {
        DemodMode::Wfm => 100_000.0,
        DemodMode::Nfm => 8_000.0,
        DemodMode::Am | DemodMode::Raw => 6_000.0,
        DemodMode::Usb | DemodMode::Lsb | DemodMode::Dsb => 3_000.0,
        DemodMode::Cw => 1_000.0,
    };

    let centre = size / 2;
    let bin_width = sample_rate as f32 / size as f32;
    let half_bins = ((half_width_hz / bin_width).ceil() as usize).clamp(3, centre - 1);

    let first = centre - half_bins;
    let last = (centre + half_bins).min(size - 1);

    let mut sum = 0.0f32;
    let mut count = 0usize;

    for (index, value) in spectrum.iter().enumerate().take(last + 1).skip(first) {
        // Skip the centre bin and its two neighbours.
        if index.abs_diff(centre) <= 1 {
            continue;
        }

        sum += *value;
        count += 1;
    }

    if count == 0 {
        SILENCE
    } else {
        sum / count as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_level_ignores_the_centre_spike() {
        let mut spectrum = vec![-80.0f32; 2048];
        // A strong DC spike, as RTL-SDR dongles show at the centre.
        spectrum[1024] = -10.0;
        spectrum[1025] = -30.0;

        let level = channel_level(&spectrum, 1_024_000, DemodMode::Nfm);
        assert!((level + 80.0).abs() < 0.01, "level was {level}");
    }

    #[test]
    fn channel_level_rises_with_a_signal_in_the_channel() {
        let quiet = vec![-80.0f32; 2048];
        let mut busy = quiet.clone();
        for value in &mut busy[1034..1054] {
            *value = -40.0;
        }

        let quiet_level = channel_level(&quiet, 1_024_000, DemodMode::Nfm);
        let busy_level = channel_level(&busy, 1_024_000, DemodMode::Nfm);

        assert!(busy_level > quiet_level + 5.0);
    }

    #[test]
    fn channel_level_ignores_signals_outside_the_channel() {
        let mut spectrum = vec![-80.0f32; 2048];
        // 400 bins * 500 Hz = 200 kHz away, far outside a narrow-band FM channel.
        for value in &mut spectrum[1424..1444] {
            *value = -20.0;
        }

        let level = channel_level(&spectrum, 1_024_000, DemodMode::Nfm);
        assert!((level + 80.0).abs() < 0.01, "level was {level}");
    }

    #[test]
    fn channel_level_of_a_tiny_spectrum_is_silence() {
        assert_eq!(channel_level(&[0.0; 4], 1_024_000, DemodMode::Am), -120.0);
    }
}
