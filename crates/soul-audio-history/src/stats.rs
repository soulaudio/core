//! Statistics queries (filled in Tasks 4 and 5).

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
