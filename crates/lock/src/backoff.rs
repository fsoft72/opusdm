//! Wrong-password back-off: the first failures cost nothing, then the wait
//! doubles up to a cap.

use std::time::Duration;

/// Failures allowed before the first wait.
pub const FREE_FAILURES: u32 = 3;
/// The first wait, after `FREE_FAILURES` + 1 failures.
pub const FIRST_DELAY: Duration = Duration::from_secs(5);
/// The longest wait.
pub const MAX_DELAY: Duration = Duration::from_secs(60);

/// Counts consecutive wrong passwords and says how long to wait.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// A back-off with no failure counted.
    pub fn new() -> Backoff {
        Backoff::default()
    }

    /// Count one wrong password. Returns the wait before the next try, `None`
    /// while the failure is still free.
    pub fn on_failure(&mut self) -> Option<Duration> {
        self.failures = self.failures.saturating_add(1);
        if self.failures <= FREE_FAILURES { return None; }
        // 5 s doubled once per failure past the 4th; 2^4 * 5 s > 60 s, so a
        // shift of 4 already hits the cap and no shift can overflow.
        let doublings = (self.failures - FREE_FAILURES - 1).min(4);
        Some((FIRST_DELAY * (1u32 << doublings)).min(MAX_DELAY))
    }

    /// A right password: forget the failures.
    pub fn on_success(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_starts_after_three_failures() {
        let mut b = Backoff::new();
        assert_eq!(b.on_failure(), None);
        assert_eq!(b.on_failure(), None);
        assert_eq!(b.on_failure(), None);
        let secs: Vec<u64> = (0..7).map(|_| b.on_failure().map(|d| d.as_secs()).unwrap_or(0)).collect();
        assert_eq!(secs, vec![5, 10, 20, 40, 60, 60, 60]);
        b.on_success();
        assert_eq!(b.on_failure(), None);
        assert_eq!(b.on_failure(), None);
        assert_eq!(b.on_failure(), None);
        assert_eq!(b.on_failure(), Some(Duration::from_secs(5)));
    }

    #[test]
    fn many_failures_stay_capped() {
        let mut b = Backoff::new();
        for _ in 0..1000 {
            b.on_failure();
        }
        assert_eq!(b.on_failure(), Some(MAX_DELAY));
    }
}
