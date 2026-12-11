//! Readings of the system clock. A clock before the Unix epoch reads as zero, so no caller
//! has to handle a clock error.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn read_unix_duration() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Whole seconds since the Unix epoch.
pub fn read_unix_seconds() -> u64 {
    read_unix_duration().as_secs()
}

/// Whole milliseconds since the Unix epoch. A value too large for the type reads as the
/// largest value instead of wrapping around.
pub fn read_unix_millis() -> u64 {
    read_unix_duration().as_millis().min(u64::MAX as u128) as u64
}

/// A name part that two processes, or two calls a nanosecond apart, do not share. It holds
/// the process id and the nanoseconds since the Unix epoch, joined by a hyphen.
pub fn make_unique_suffix() -> String {
    format!("{}-{}", std::process::id(), read_unix_duration().as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_and_millis_read_the_same_clock_in_their_own_units() {
        let seconds = read_unix_seconds();
        let millis = read_unix_millis();
        let later = read_unix_seconds();
        assert!(seconds > 0);
        assert!(millis / 1000 >= seconds);
        assert!(millis / 1000 <= later);
    }

    #[test]
    fn unique_suffix_holds_the_process_id_and_a_nanosecond_count() {
        let suffix = make_unique_suffix();
        let (process, nanos) = suffix.split_once('-').unwrap();
        assert_eq!(process, std::process::id().to_string());
        let nanos: u128 = nanos.parse().unwrap();
        assert!(nanos / 1_000_000_000 >= u128::from(read_unix_seconds()) - 1);
    }
}
