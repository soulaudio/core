//! The event log + aggregate (filled in Task 3).
use soul_audio_catalog::TrackRef;

/// One recorded play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayEvent {
    pub track: TrackRef,
    pub started_at: u64,
    pub ms_played: u32,
    pub flags: PlayFlags,
    pub audio_key: Option<u64>,
}

/// 1-byte bitflags on a play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PlayFlags(pub u8);

/// Per-track aggregate projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TrackStat {
    pub play_count: u32,
    pub skip_count: u32,
    pub first_played: u64,
    pub last_played: u64,
    pub total_ms: u64,
}

/// The event log + in-memory aggregate index.
#[derive(Clone, Debug, Default)]
pub struct History;
