//! A frequency scanner implemented as a small state machine.
//!
//! The scanner does not touch any hardware. The caller tunes the receiver, measures the signal
//! level at [`Scanner::current_frequency`], reports it with [`Scanner::report_signal`] and then
//! calls [`Scanner::advance`] to obtain the next frequency to tune to.

#[derive(Debug, Clone, PartialEq)]
/// Parameters of a scan. All frequencies are in hertz.
pub struct ScanConfig {
    /// First frequency to measure.
    pub start_hz: u32,
    /// Last frequency to measure (inclusive); must be above `start_hz`.
    pub end_hz: u32,
    /// Distance between two measured frequencies; must be non-zero.
    pub step_hz: u32,
    /// Level in dB at or above which a frequency is recorded as a hit.
    pub threshold_db: f32,
}

#[derive(Debug, Clone, PartialEq)]
/// Lifecycle of a [`Scanner`].
pub enum ScanState {
    /// Created but not started.
    Ready,
    /// Actively stepping through the range.
    Running,
    /// Temporarily halted; [`Scanner::resume`] continues from the current frequency.
    Paused,
    /// The range was exhausted or the scan was stopped.
    Finished,
}

#[derive(Debug, Clone)]
/// Steps through a frequency range and collects the frequencies where a signal was reported.
pub struct Scanner {
    config: ScanConfig,
    current_hz: u32,
    state: ScanState,
    found: Vec<u32>,
}

impl ScanConfig {
    /// Checks that the range, step and threshold are usable.
    pub fn validate(&self) -> Result<(), String> {
        if self.start_hz == 0 {
            return Err("Start frequency must be greater than zero".into());
        }

        if self.end_hz <= self.start_hz {
            return Err("End frequency must be greater than start frequency".into());
        }

        if self.step_hz == 0 {
            return Err("Step must be greater than zero".into());
        }

        if !self.threshold_db.is_finite() {
            return Err("Threshold must be finite".into());
        }

        Ok(())
    }
}

impl Scanner {
    /// Creates a scanner positioned at `config.start_hz`, or returns why `config` is invalid.
    pub fn new(config: ScanConfig) -> Result<Self, String> {
        config.validate()?;

        let current_hz = config.start_hz;

        Ok(Self {
            config,
            current_hz,
            state: ScanState::Ready,
            found: Vec::new(),
        })
    }

    /// Starts the scan. From `Ready` or `Finished` it restarts at the beginning and clears any
    /// previous hits. Calling it while paused or running keeps the current position.
    pub fn start(&mut self) {
        if self.state == ScanState::Ready || self.state == ScanState::Finished {
            self.current_hz = self.config.start_hz;
            self.found.clear();
        }

        self.state = ScanState::Running;
    }

    /// Pauses a running scan. Has no effect in any other state.
    pub fn pause(&mut self) {
        if self.state == ScanState::Running {
            self.state = ScanState::Paused;
        }
    }

    /// Resumes a paused scan. Has no effect in any other state.
    pub fn resume(&mut self) {
        if self.state == ScanState::Paused {
            self.state = ScanState::Running;
        }
    }

    /// Ends the scan. The hits collected so far remain available.
    pub fn stop(&mut self) {
        self.state = ScanState::Finished;
    }

    /// Moves to the next frequency and returns it.
    ///
    /// Returns `None` if the scan is not running, or if the end of the range was passed, in which
    /// case the state becomes `Finished`.
    pub fn advance(&mut self) -> Option<u32> {
        if self.state != ScanState::Running {
            return None;
        }

        let next = self.current_hz.saturating_add(self.config.step_hz);

        if next > self.config.end_hz {
            self.state = ScanState::Finished;
            return None;
        }

        self.current_hz = next;
        Some(self.current_hz)
    }

    /// Reports the signal level measured at the current frequency.
    ///
    /// Levels at or above the threshold are recorded as hits. Reports are ignored unless the scan
    /// is running, and non-finite levels are always ignored. A frequency is recorded only once
    /// even if it is reported repeatedly.
    pub fn report_signal(&mut self, level_db: f32) {
        if self.state != ScanState::Running || !level_db.is_finite() {
            return;
        }

        if level_db >= self.config.threshold_db && self.found.last() != Some(&self.current_hz) {
            self.found.push(self.current_hz);
        }
    }

    /// Frequency currently being measured, in hertz.
    pub fn current_frequency(&self) -> u32 {
        self.current_hz
    }

    /// Current state of the scan.
    pub fn state(&self) -> &ScanState {
        &self.state
    }

    /// Frequencies, in hertz, where a signal at or above the threshold was reported.
    pub fn found(&self) -> &[u32] {
        &self.found
    }

    /// The configuration this scanner was created with.
    pub fn config(&self) -> &ScanConfig {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> ScanConfig {
        ScanConfig {
            start_hz: 100_000_000,
            end_hz: 101_000_000,
            step_hz: 100_000,
            threshold_db: -45.0,
        }
    }

    #[test]
    fn scanner_moves_by_step() {
        let mut scanner = Scanner::new(test_config()).unwrap();
        scanner.start();

        assert_eq!(scanner.current_frequency(), 100_000_000);
        assert_eq!(scanner.advance(), Some(100_100_000));
        assert_eq!(scanner.advance(), Some(100_200_000));
    }

    #[test]
    fn scanner_finishes_at_end() {
        let mut scanner = Scanner::new(test_config()).unwrap();
        scanner.start();

        while scanner.advance().is_some() {}

        assert_eq!(*scanner.state(), ScanState::Finished);
    }

    #[test]
    fn scanner_detects_signal_above_threshold() {
        let mut scanner = Scanner::new(test_config()).unwrap();
        scanner.start();

        scanner.report_signal(-30.0);
        scanner.report_signal(-60.0);

        assert_eq!(scanner.found(), &[100_000_000]);
    }

    #[test]
    fn scanner_pause_and_resume() {
        let mut scanner = Scanner::new(test_config()).unwrap();
        scanner.start();
        scanner.pause();

        assert_eq!(scanner.advance(), None);

        scanner.resume();

        assert_eq!(scanner.advance(), Some(100_100_000));
    }

    #[test]
    fn scanner_rejects_invalid_step() {
        let mut config = test_config();
        config.step_hz = 0;

        assert!(Scanner::new(config).is_err());
    }
}
