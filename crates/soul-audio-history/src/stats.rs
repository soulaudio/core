//! Statistics queries (filled in Tasks 4 and 5).

use alloc::vec::Vec;

use crate::History;
use crate::model::PlayEvent;

/// A half-open time window over `started_at` (Unix seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeWindow {
    pub from: u64,
    pub to: u64,
}

/// Listening totals in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Totals {
    pub plays: u32,
    pub listened_ms: u64,
    pub distinct_tracks: u32,
}

/// Days-since-1970 to (year, month, day). Howard Hinnant's civil-from-days
/// algorithm: pure integer math, no_std, leap-correct for all years.
fn civil_from_days(z: i64) -> (i64, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8; // [1, 12]
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The (month, day) of a Unix-seconds timestamp (UTC).
fn month_day(started_at: u64) -> (u8, u8) {
    let (_, m, d) = civil_from_days((started_at / 86_400) as i64);
    (m, d)
}

/// A year-agnostic ordinal for a (month, day), non-leap basis. Feb 29 folds
/// onto the Feb 28/Mar 1 boundary, which is immaterial for a time-capsule.
fn day_of_year(month: u8, day: u8) -> u16 {
    const CUM: [u16; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    CUM[(month.clamp(1, 12) - 1) as usize] + u16::from(day)
}

/// Circular distance on a 365-day ring.
fn circular_distance(a: u16, b: u16) -> u16 {
    let d = (i32::from(a) - i32::from(b)).unsigned_abs() as u16 % 365;
    d.min(365 - d)
}

impl History {
    /// The most recently played tracks, newest-first, with runs of the same
    /// track collapsed to one entry (A, A, B becomes A, B). At most `limit`.
    #[must_use]
    pub fn recently_played(&self, limit: usize) -> Vec<&PlayEvent> {
        let mut out = Vec::new();
        let mut last = None;
        for ev in self.events().iter().rev() {
            if last == Some(ev.track) {
                continue;
            }
            last = Some(ev.track);
            out.push(ev);
            if out.len() == limit {
                break;
            }
        }
        out
    }

    /// The Time Capsule query: events whose (month, day) is within
    /// `window_days` of the given date, across all years, newest-first. The
    /// caller derives (month, day) from today and picks which prior year(s) to
    /// show. Events with an unknown timestamp (`started_at == 0`) never match.
    #[must_use]
    pub fn played_around(&self, month: u8, day: u8, window_days: u8) -> Vec<&PlayEvent> {
        let target = day_of_year(month, day);
        let mut out: Vec<&PlayEvent> = self
            .events()
            .iter()
            .filter(|e| e.started_at != 0)
            .filter(|e| {
                let (m, d) = month_day(e.started_at);
                circular_distance(day_of_year(m, d), target) <= u16::from(window_days)
            })
            .collect();
        out.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::{History, PlayEvent, PlayFlags, TrackRef};
    use alloc::vec;

    fn tref(uid: u32) -> TrackRef {
        TrackRef { source_uid: 1, uid }
    }
    fn play(uid: u32, at: u64, ms: u32, flags: u8) -> PlayEvent {
        PlayEvent {
            track: tref(uid),
            started_at: at,
            ms_played: ms,
            flags: PlayFlags(flags),
            audio_key: None,
        }
    }
    // 2021-06-15 12:00:00 UTC = 1_623_758_400.
    const JUN15_2021: u64 = 1_623_758_400;
    const DAY: u64 = 86_400;

    #[test]
    fn recently_played_is_newest_first_with_consecutive_dupes_collapsed() {
        let h = History::from_events(vec![
            play(1, 100, 1000, 0),
            play(2, 200, 1000, 0),
            play(2, 300, 1000, 0), // consecutive dup of track 2
            play(3, 400, 1000, 0),
            play(1, 500, 1000, 0), // non-consecutive repeat of track 1: kept
        ]);
        let got: alloc::vec::Vec<u32> = h.recently_played(10).iter().map(|e| e.track.uid).collect();
        assert_eq!(got, vec![1, 3, 2, 1]);
        // Respects the limit.
        let got2: alloc::vec::Vec<u32> = h.recently_played(2).iter().map(|e| e.track.uid).collect();
        assert_eq!(got2, vec![1, 3]);
    }

    #[test]
    fn played_around_selects_the_same_calendar_day_across_years() {
        let h = History::from_events(vec![
            play(1, JUN15_2021, 1000, 0),             // on the day
            play(2, JUN15_2021 + 2 * DAY, 1000, 0),   // +2 days: inside a 3-day window
            play(3, JUN15_2021 + 10 * DAY, 1000, 0),  // +10 days: outside
            play(4, JUN15_2021 - 365 * DAY, 1000, 0), // ~a year earlier, same date-ish
        ]);
        let got: alloc::vec::Vec<u32> = h
            .played_around(6, 15, 3)
            .iter()
            .map(|e| e.track.uid)
            .collect();
        // Newest-first; tracks 1 and 2 are within +/-3 days of Jun 15.
        assert!(got.contains(&1));
        assert!(got.contains(&2));
        assert!(!got.contains(&3));
        // Events with started_at == 0 (unknown) are never matched.
        let h2 = History::from_events(vec![play(9, 0, 1000, 0)]);
        assert!(h2.played_around(1, 1, 5).is_empty());
    }
}
