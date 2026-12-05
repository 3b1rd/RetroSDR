use num_complex::Complex32;
use retrosdr::{SpectrumAnalyzer, SpectrumError};

#[test]
fn fft_returns_expected_number_of_bins() {
    let analyzer = SpectrumAnalyzer::new(2048).unwrap();
    let samples = vec![Complex32::new(1.0, 0.0); 2048];

    let spectrum = analyzer.process(&samples).unwrap();

    assert_eq!(spectrum.len(), 2048);
}

#[test]
fn fft_output_contains_finite_values() {
    let analyzer = SpectrumAnalyzer::new(2048).unwrap();
    let samples = vec![Complex32::new(0.5, 0.0); 2048];

    let spectrum = analyzer.process(&samples).unwrap();

    assert!(spectrum.iter().all(|v| v.is_finite()));
}

#[test]
fn dc_signal_has_zero_dbfs_peak() {
    let analyzer = SpectrumAnalyzer::new(2048).unwrap();
    let samples = vec![Complex32::new(1.0, 0.0); 2048];

    let spectrum = analyzer.process(&samples).unwrap();

    // After the FFT shift the DC bin sits at index size / 2.
    assert!(spectrum[1024].abs() < 0.01);
}

#[test]
fn rejects_invalid_fft_size() {
    assert_eq!(
        SpectrumAnalyzer::new(1000).err(),
        Some(SpectrumError::InvalidFftSize(1000))
    );
}

#[test]
fn rejects_wrong_sample_count() {
    let analyzer = SpectrumAnalyzer::new(2048).unwrap();
    let samples = vec![Complex32::new(1.0, 0.0); 100];

    assert!(matches!(
        analyzer.process(&samples),
        Err(SpectrumError::WrongSampleCount {
            expected: 2048,
            actual: 100
        })
    ));
}
