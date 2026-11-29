//! The retry schedule for a reading-copy build (reading copy lifecycle): pure, no IO. Same
//! schedule as mail delivery: six attempts, one minute to six hours between them.

use std::time::Duration;

/// Attempts after which a still-failing build ends Failed.
pub const MAX_ATTEMPTS: i32 = 6;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// Waits after failed attempt 1, 2, 3, 4 and 5.
const BACKOFF: [u64; 5] = [MINUTE, 5 * MINUTE, 30 * MINUTE, 2 * HOUR, 6 * HOUR];

/// The wait before the next attempt after `attempts_done` (1-based, counting the failed one);
/// `None` when the attempts are used up.
#[must_use]
pub fn wait_after(attempts_done: i32) -> Option<Duration> {
    if attempts_done >= MAX_ATTEMPTS {
        return None;
    }
    let index = usize::try_from(attempts_done.max(1) - 1).ok()?;
    BACKOFF
        .get(index)
        .map(|seconds| Duration::from_secs(*seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_table() {
        let minutes = |n: u64| Some(Duration::from_secs(n * 60));
        assert_eq!(wait_after(0), minutes(1));
        assert_eq!(wait_after(1), minutes(1));
        assert_eq!(wait_after(2), minutes(5));
        assert_eq!(wait_after(3), minutes(30));
        assert_eq!(wait_after(4), minutes(120));
        assert_eq!(wait_after(5), minutes(360));
        assert_eq!(wait_after(6), None);
        assert_eq!(wait_after(99), None);
    }
}
