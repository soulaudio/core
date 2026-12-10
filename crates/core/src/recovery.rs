//! Output-recovery **policy**: the retry backoff a host uses to re-attempt
//! [`Deck::recover_output`](crate::deck::Deck::recover_output) after the output
//! device is lost (unplugged, or its rate changed under an exclusive stream).
//!
//! The deck owns the recovery *mechanism*
//! ([`recover_output`](crate::deck::Deck::recover_output) /
//! [`is_recovering`](crate::deck::Deck::is_recovering)) but no wall clock: it is
//! `no_std`, no-alloc and sync. So the *cadence* lives here as a pure function
//! the caller (the player pump, which does own the clock) drives. `no_std`-safe:
//! [`Duration`](core::time::Duration) is in `core`, and nothing here allocates,
//! blocks or reads a clock.

use core::time::Duration;

/// The first retry delay after the output device is lost: 250 ms. Short enough
/// that a quick re-plug or default-device switch recovers almost at once,
/// without hammering a driver that is still settling.
pub const BACKOFF_START: Duration = Duration::from_millis(250);

/// The ceiling the backoff doubles up to: 4 s. A device that stays gone is
/// retried at most this often, so a permanently-removed device costs almost
/// nothing while a transient loss still recovers fast.
const BACKOFF_CAP: Duration = Duration::from_secs(4);

/// The next delay in the recovery backoff: `current` doubled, capped at
/// [`BACKOFF_CAP`] (4 s). Start from [`BACKOFF_START`] and feed each result back
/// in for as long as [`Deck::is_recovering`](crate::deck::Deck::is_recovering).
///
/// The doubling is saturating, so an absurdly large `current` can never overflow
/// (it just lands on the cap).
#[must_use]
pub fn next_backoff(current: Duration) -> Duration {
    let doubled = current.saturating_mul(2);
    if doubled > BACKOFF_CAP {
        BACKOFF_CAP
    } else {
        doubled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_250ms_and_caps_at_4s() {
        let mut d = BACKOFF_START;
        assert_eq!(d, Duration::from_millis(250));
        d = next_backoff(d);
        assert_eq!(d, Duration::from_millis(500));
        d = next_backoff(d);
        assert_eq!(d, Duration::from_secs(1));
        d = next_backoff(d);
        assert_eq!(d, Duration::from_secs(2));
        d = next_backoff(d);
        assert_eq!(d, Duration::from_secs(4));
        // Caps, and stays capped no matter how many more times it is applied.
        for _ in 0..10 {
            d = next_backoff(d);
            assert_eq!(d, Duration::from_secs(4));
        }
    }

    #[test]
    fn next_backoff_saturates_from_a_huge_current() {
        // No overflow: a nonsense input still lands on the cap, never panics.
        assert_eq!(next_backoff(Duration::MAX), BACKOFF_CAP);
    }
}
