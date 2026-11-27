//! Resolving a playlist's durable entries against a live catalog into the
//! view-model both heads render from.
//!
//! A [`PlaylistEntry`]'s [`TrackLocator`](crate::TrackLocator) is durable, but a
//! catalog's internal track ids are not (a rescan renumbers them), so a playlist
//! must be *resolved* against the current catalog before it is shown or played:
//! which entries still point at a present track, the ordered list of those
//! available ids (the "play all" / click-to-play context), and the total duration.
//!
//! [`ResolvedPlaylist::resolve`] does this by STREAMING the catalog once, holding
//! only the playlist's own locator keys. Memory is O(playlist), never O(catalog),
//! and nothing from the stream is retained past the single pass, so the same
//! `no_std` + `alloc` code runs on the desktop and on a RAM-limited DAP streaming
//! its SD-card `.soulidx` straight through. [`resolve_locator_ids`] is the same lean
//! streaming match for a bare batch of locators (no view-model), e.g. a playlist's
//! cover tracks.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::locator::TrackLocator;
use crate::model::PlaylistEntry;
use crate::track_ref::{HexU64, TrackRef};

/// A playlist's entries resolved against a catalog: the view-model the desktop
/// detail page and the DAP both render from, meant to be computed **once** per
/// (playlist, catalog) change and then indexed, never rebuilt per frame.
///
/// - `resolved[i]` is entry `i`'s current id, or `None` when it is unavailable
///   (moved / deleted / offline) and must render greyed from its snapshot.
/// - `play_ids` is the available context in playlist order — what "Play all"
///   enqueues and what a row's click-to-play resumes into — with the unavailable
///   entries skipped. A track repeated in the playlist appears once per occurrence.
/// - `play_index_of[i]` maps entry `i` to its slot in `play_ids` (`None` when the
///   entry is unavailable), so a row knows where in the context it plays.
/// - `total_secs` sums each entry's **live** duration where it resolves, falling
///   back to the entry snapshot's captured duration otherwise, so the header total
///   stays stable even while some tracks are unavailable.
/// - `matched_by[i]` / `ambiguous[i]` say how entry `i` resolved, so a head can
///   heal entries that resolved by a fallback ([`Self::healable`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResolvedPlaylist {
    /// Per-entry current id, `None` = unavailable. Same length/order as the entries.
    pub resolved: Vec<Option<u32>>,
    /// The available track ids, in playlist order (the play/enqueue context).
    pub play_ids: Vec<u32>,
    /// Entry index -> its slot in [`play_ids`](Self::play_ids), `None` if unavailable.
    pub play_index_of: Vec<Option<usize>>,
    /// Total duration in seconds (live where resolved, else the snapshot's).
    pub total_secs: f64,
    /// Per entry, the rule that resolved it ([`ResolvedBy::Snapshot`] = it did
    /// not resolve). Same length/order as the entries.
    pub matched_by: Vec<ResolvedBy>,
    /// Per entry, whether its fallback match was not unique (more than one
    /// catalog track had its audio key / MBID; the first in stream order is
    /// used). Never set for a ref or locator match.
    pub ambiguous: Vec<bool>,
}

/// Which rule resolved a playlist entry, in [`ResolvedPlaylist::resolve_with`]'s
/// order. A head heals an entry resolved by a fallback (rewrites its
/// `track_ref`, `audio_key` and `locator` from the matched track) when the
/// match is unique: see [`ResolvedPlaylist::healable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedBy {
    /// The entry's [`TrackRef`] (no catalog stream).
    Ref,
    /// The locator key (same path).
    Locator,
    /// The audio key, with the live duration within 1 s of the snapshot's.
    AudioKey,
    /// The MusicBrainz recording id (case-insensitive), with the live
    /// duration within 1 s of the snapshot's.
    Mbid,
    /// The entry's [`TrackRef`] names a uid that its (loaded) source knows
    /// as a ghost: the file is missing. No fallback is tried (a copy with the
    /// same audio is a different track), and the entry renders as missing
    /// (distinct from an offline source) from its snapshot.
    Missing,
    /// Nothing matched: the entry is unavailable and renders from its snapshot.
    Snapshot,
}

/// What a head's catalog says about an entry's [`TrackRef`]
/// ([`ResolvedPlaylist::resolve_with`]'s `by_ref`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RefHit {
    /// A live track: its current `(id, duration_secs)`.
    Live(u32, Option<f64>),
    /// The source is loaded and the uid is one of its ghosts: missing
    /// ([`ResolvedBy::Missing`], no fallback).
    Missing,
    /// The source is not loaded, or its `source_uid` changed (identity
    /// reset), or the uid is unknown to it: try the fallbacks.
    Unknown,
}

/// One catalog track as streamed to [`ResolvedPlaylist::resolve_with`]: what
/// the fallback rules match on. An `audio_key` of `None`/`Some(0)` and an
/// empty `mbid` never match.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogTrack<S> {
    /// [`TrackLocator::key`](crate::TrackLocator::key) of the track's locator.
    pub locator_key: S,
    /// The catalog's (per-bake) track id.
    pub id: u32,
    /// Tag duration in seconds (`None` = unknown).
    pub duration_secs: Option<f64>,
    /// The track's audio key (`None` or `0` = none).
    pub audio_key: Option<u64>,
    /// MusicBrainz recording id, as text (any case).
    pub mbid: Option<S>,
}

/// One entry's fallback candidate: the first match `(id, duration)` in stream
/// order, and whether another track matched too.
#[derive(Clone, Copy, Default)]
struct Candidate {
    first: Option<(u32, Option<f64>)>,
    ambiguous: bool,
}

impl Candidate {
    fn offer(&mut self, id: u32, dur: Option<f64>) {
        match self.first {
            None => self.first = Some((id, dur)),
            Some((first, _)) if first != id => self.ambiguous = true,
            Some(_) => {}
        }
    }
}

/// Whether a live duration agrees with the snapshot's whole seconds (±1 s).
/// Unknown on either side (live `None`, snapshot `0`) does not block a match.
fn duration_agrees(live: Option<f64>, snapshot_secs: u32) -> bool {
    match live {
        Some(d) if snapshot_secs > 0 => (d - f64::from(snapshot_secs)).abs() <= 1.0,
        _ => true,
    }
}

/// The text length of a MusicBrainz id (a hyphenated UUID).
const MBID_LEN: usize = 36;

/// `m` lower-cased into `buf` (no allocation per streamed track); `None` for
/// an empty id or one longer than an MBID (the wanted ids are MBIDs, so it
/// could not match one).
fn mbid_key<'b>(m: &str, buf: &'b mut [u8; MBID_LEN]) -> Option<&'b str> {
    let n = m.len();
    if n == 0 || n > MBID_LEN {
        return None;
    }
    let out = &mut buf[..n];
    out.copy_from_slice(m.as_bytes());
    out.make_ascii_lowercase();
    // ASCII lower-casing keeps valid UTF-8 valid.
    core::str::from_utf8(out).ok()
}

/// An entry's current `(id, live duration)`, `None` = unresolved.
type Hit = (Option<u32>, Option<f64>);

impl ResolvedPlaylist {
    /// Resolve `entries` by streaming the catalog ONCE. `tracks` yields every catalog
    /// track's `(locator_key, id, duration_secs)`, where `locator_key` is
    /// [`TrackLocator::key`](crate::TrackLocator::key) for the track's current locator
    /// and `duration_secs` its tag length (`None` if unknown).
    ///
    /// Memory is **O(playlist)**, not O(catalog): only the playlist's own locator
    /// keys are held (so a RAM-limited DAP can stream a huge SD-card index straight
    /// through), and nothing from the stream is retained past the pass, which stops
    /// early once every entry has resolved.
    ///
    /// Locator only: every entry reports [`ResolvedBy::Locator`] or
    /// [`ResolvedBy::Snapshot`]. See [`Self::resolve_with`] for the v9 order.
    #[must_use]
    pub fn resolve<K, I>(entries: &[PlaylistEntry], tracks: I) -> Self
    where
        K: AsRef<str>,
        I: IntoIterator<Item = (K, u32, Option<f64>)>,
    {
        let n = entries.len();
        // Each wanted locator key -> the entry indices that want it (a track can sit
        // in a playlist more than once). This is the ONLY O(playlist) allocation;
        // the catalog itself is never collected.
        let mut wanted: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, e) in entries.iter().enumerate() {
            wanted.entry(e.locator.key()).or_default().push(i);
        }

        let matched = match_catalog(&wanted, n, tracks);
        let matched_by = matched
            .iter()
            .map(|(id, _)| {
                if id.is_some() {
                    ResolvedBy::Locator
                } else {
                    ResolvedBy::Snapshot
                }
            })
            .collect();
        Self::build(entries, &matched, matched_by, vec![false; n])
    }

    /// Resolve `entries` by their v9 identity first, then the fallbacks, in
    /// this order (the first rule that matches wins and is reported in
    /// [`matched_by`](Self::matched_by)):
    ///
    /// 1. **ref**: `by_ref(track_ref)` for every entry with a [`TrackRef`]. A
    ///    head answers it from the catalog of that `source_uid` (its
    ///    `Catalog::id_for_uid`, or `MultiCatalog::resolve_persistent`):
    ///    [`RefHit::Live`] resolves; [`RefHit::Missing`] (a ghost of a loaded
    ///    source) ends there as [`ResolvedBy::Missing`]; [`RefHit::Unknown`]
    ///    (source not loaded, stale `source_uid`) falls through.
    /// 2. **locator** key, 3. **audio key**, 4. **MBID** (case-insensitive,
    ///    at most 36 bytes); 3 and 4 only with the live duration within 1 s
    ///    of the snapshot's (unknown on either side does not block): matched against
    ///    `tracks`, which is streamed **once, and only if** some entry is left
    ///    after step 1 (a fully healed playlist never touches the catalog),
    ///    holding only those entries' keys (O(playlist) memory, as
    ///    [`resolve`](Self::resolve)). The stream stops early once every
    ///    leftover has matched by locator.
    /// 5. **snapshot**: unavailable; the row renders from its snapshot.
    ///
    /// An audio key / MBID shared by several catalog tracks resolves to the
    /// first in stream order and is flagged in [`ambiguous`](Self::ambiguous)
    /// (so it is not [`healable`](Self::healable)).
    #[must_use]
    pub fn resolve_with<S, I, F>(entries: &[PlaylistEntry], mut by_ref: F, tracks: I) -> Self
    where
        S: AsRef<str>,
        I: IntoIterator<Item = CatalogTrack<S>>,
        F: FnMut(TrackRef) -> RefHit,
    {
        let n = entries.len();
        let mut matched: Vec<Hit> = vec![(None, None); n];
        let mut matched_by = vec![ResolvedBy::Snapshot; n];
        let mut ambiguous = vec![false; n];

        // 1. By ref; every other entry is a leftover for the stream.
        let mut by_key: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut by_audio: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        let mut by_mbid: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut leftovers = 0usize;
        for (i, e) in entries.iter().enumerate() {
            match e.track_ref.map(&mut by_ref) {
                Some(RefHit::Live(id, dur)) => {
                    matched[i] = (Some(id), dur);
                    matched_by[i] = ResolvedBy::Ref;
                    continue;
                }
                Some(RefHit::Missing) => {
                    matched_by[i] = ResolvedBy::Missing;
                    continue;
                }
                Some(RefHit::Unknown) | None => {}
            }
            leftovers += 1;
            by_key.entry(e.locator.key()).or_default().push(i);
            if let Some(HexU64(k)) = e.audio_key
                && k != 0
            {
                by_audio.entry(k).or_default().push(i);
            }
            if let Some(m) = e.mbid.as_deref()
                && !m.is_empty()
            {
                by_mbid.entry(m.to_ascii_lowercase()).or_default().push(i);
            }
        }
        if leftovers == 0 {
            return Self::build(entries, &matched, matched_by, ambiguous);
        }

        // 2-4. One pass over the catalog, collecting every fallback candidate.
        let mut loc: Vec<Option<(u32, Option<f64>)>> = vec![None; n];
        let mut audio = vec![Candidate::default(); n];
        let mut mbid = vec![Candidate::default(); n];
        let mut loc_missing = leftovers;
        let mut mbid_buf = [0u8; MBID_LEN];
        for t in tracks {
            if let Some(idxs) = by_key.get(t.locator_key.as_ref()) {
                for &i in idxs {
                    if loc[i].is_none() {
                        loc[i] = Some((t.id, t.duration_secs));
                        loc_missing -= 1;
                    }
                }
            }
            if let Some(k) = t.audio_key
                && k != 0
                && let Some(idxs) = by_audio.get(&k)
            {
                for &i in idxs {
                    if duration_agrees(t.duration_secs, entries[i].snapshot.duration_secs) {
                        audio[i].offer(t.id, t.duration_secs);
                    }
                }
            }
            if !by_mbid.is_empty()
                && let Some(m) = t.mbid.as_ref()
                && let Some(lower) = mbid_key(m.as_ref(), &mut mbid_buf)
                && let Some(idxs) = by_mbid.get(lower)
            {
                for &i in idxs {
                    if duration_agrees(t.duration_secs, entries[i].snapshot.duration_secs) {
                        mbid[i].offer(t.id, t.duration_secs);
                    }
                }
            }
            if loc_missing == 0 {
                break; // every leftover has its best fallback: the path
            }
        }
        for i in 0..n {
            if matches!(matched_by[i], ResolvedBy::Ref | ResolvedBy::Missing) {
                continue;
            }
            let (hit, rule, amb) = if let Some(hit) = loc[i] {
                (Some(hit), ResolvedBy::Locator, false)
            } else if let Some(hit) = audio[i].first {
                (Some(hit), ResolvedBy::AudioKey, audio[i].ambiguous)
            } else if let Some(hit) = mbid[i].first {
                (Some(hit), ResolvedBy::Mbid, mbid[i].ambiguous)
            } else {
                (None, ResolvedBy::Snapshot, false)
            };
            if let Some((id, dur)) = hit {
                matched[i] = (Some(id), dur);
            }
            matched_by[i] = rule;
            ambiguous[i] = amb;
        }
        Self::build(entries, &matched, matched_by, ambiguous)
    }

    /// The view-model from per-entry matches (shared by both resolvers).
    fn build(
        entries: &[PlaylistEntry],
        matched: &[Hit],
        matched_by: Vec<ResolvedBy>,
        ambiguous: Vec<bool>,
    ) -> Self {
        let n = entries.len();
        let mut resolved: Vec<Option<u32>> = Vec::with_capacity(n);
        let mut play_ids = Vec::new();
        let mut play_index_of = Vec::with_capacity(n);
        let mut total_secs = 0.0_f64;
        for (e, &(id, dur)) in entries.iter().zip(matched) {
            resolved.push(id);
            match id {
                Some(id) => {
                    play_index_of.push(Some(play_ids.len()));
                    play_ids.push(id);
                    // Live duration where the catalog gave one, else the entry's
                    // captured snapshot duration (stable for a resolved-but-unmeasured
                    // track).
                    total_secs += dur.unwrap_or_else(|| f64::from(e.snapshot.duration_secs));
                }
                None => {
                    play_index_of.push(None);
                    total_secs += f64::from(e.snapshot.duration_secs);
                }
            }
        }

        Self {
            resolved,
            play_ids,
            play_index_of,
            total_secs,
            matched_by,
            ambiguous,
        }
    }

    /// The number of entries whose track currently resolves (the playable count).
    #[must_use]
    pub fn available_count(&self) -> usize {
        self.play_ids.len()
    }

    /// Whether entry `i` currently resolves to a playable track.
    #[must_use]
    pub fn is_available(&self, i: usize) -> bool {
        self.play_index_of.get(i).copied().flatten().is_some()
    }

    /// Whether entry `i` resolved by a fallback rule (locator, audio key,
    /// MBID) with a unique match, i.e. a head should heal it: rewrite its
    /// `track_ref`, `audio_key` and `locator` from the matched track so the
    /// next resolution goes by ref. `false` for a ref match, a miss, an
    /// ambiguous match, or an out-of-range `i`.
    #[must_use]
    pub fn healable(&self, i: usize) -> bool {
        matches!(
            self.matched_by.get(i),
            Some(ResolvedBy::Locator | ResolvedBy::AudioKey | ResolvedBy::Mbid)
        ) && self.ambiguous.get(i) == Some(&false)
    }
}

/// Stream the catalog once, resolving each wanted key to a track `(id, duration)`.
/// `wanted` maps a locator key to the indices wanting it (a key may be wanted by more
/// than one index); the returned vec holds one `(Option<u32>, Option<f64>)` per index
/// in `0..n`. Nothing from the stream is retained past the pass, and it stops early
/// once every index has resolved, so memory stays O(wanted), not O(catalog). Shared
/// by [`ResolvedPlaylist::resolve`] and [`resolve_locator_ids`].
fn match_catalog<K, I>(
    wanted: &BTreeMap<String, Vec<usize>>,
    n: usize,
    tracks: I,
) -> Vec<(Option<u32>, Option<f64>)>
where
    K: AsRef<str>,
    I: IntoIterator<Item = (K, u32, Option<f64>)>,
{
    let mut out = vec![(None, None); n];
    let mut remaining = n;
    for (key, id, dur) in tracks {
        if remaining == 0 {
            break; // every index already resolved; don't scan the rest
        }
        if let Some(idxs) = wanted.get(key.as_ref()) {
            for &i in idxs {
                if out[i].0.is_none() {
                    remaining -= 1;
                }
                out[i] = (Some(id), dur);
            }
        }
    }
    out
}

/// Resolve a batch of durable locators to current track ids by STREAMING the catalog
/// ONCE, holding only the wanted locator keys (O(locators) memory, not O(catalog)).
/// Returns one `Option<u32>` per input locator, in the same order (`None` = the
/// locator doesn't resolve). A locator may repeat in the input; every occurrence
/// resolves. The lean, DAP-friendly counterpart to building a full reverse map;
/// `tracks` yields each catalog track's `(locator_key, id)`.
#[must_use]
pub fn resolve_locator_ids<K, I>(locators: &[TrackLocator], tracks: I) -> Vec<Option<u32>>
where
    K: AsRef<str>,
    I: IntoIterator<Item = (K, u32)>,
{
    let mut wanted: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, loc) in locators.iter().enumerate() {
        wanted.entry(loc.key()).or_default().push(i);
    }
    let matched = match_catalog(
        &wanted,
        locators.len(),
        tracks.into_iter().map(|(k, id)| (k, id, None)),
    );
    matched.into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;

    use super::*;
    use crate::locator::TrackSnapshot;

    /// The catalog-side locator key for a local path, as a head would yield it.
    fn key(path: &str) -> String {
        TrackLocator::Local { path: path.into() }.key()
    }

    fn entry(path: &str, snap_dur: u32) -> PlaylistEntry {
        PlaylistEntry {
            locator: TrackLocator::Local { path: path.into() },
            snapshot: TrackSnapshot {
                title: path.into(),
                artist: String::new(),
                album: String::new(),
                duration_secs: snap_dur,
                track_no: None,
                disc_no: None,
            },
            mbid: None,
            track_ref: None,
            audio_key: None,
        }
    }

    #[test]
    fn resolve_builds_availability_play_context_and_total() {
        let entries = vec![entry("a", 1), entry("b", 7), entry("c", 5)];
        // Catalog stream, in catalog order (independent of the playlist), with an
        // unrelated track mixed in: a -> 10 (100s live), c -> 30 (no live duration).
        let catalog = vec![
            (key("c"), 30u32, None),
            (key("zz"), 99u32, Some(9.0)),
            (key("a"), 10u32, Some(100.0)),
        ];
        let r = ResolvedPlaylist::resolve(&entries, catalog);

        assert_eq!(r.resolved, vec![Some(10), None, Some(30)]);
        assert_eq!(r.play_ids, vec![10, 30]); // "b" (missing) skipped
        assert_eq!(r.play_index_of, vec![Some(0), None, Some(1)]);
        // 100 live (a) + 7 snapshot (b, unavailable) + 5 snapshot (c, no live dur).
        assert_eq!(r.total_secs, 112.0);
        assert_eq!(r.available_count(), 2);
        assert!(r.is_available(0));
        assert!(!r.is_available(1));
        assert!(r.is_available(2));
        assert!(!r.is_available(99));
    }

    #[test]
    fn resolve_of_empty_is_empty() {
        let r = ResolvedPlaylist::resolve(&[], Vec::<(String, u32, Option<f64>)>::new());
        assert!(r.resolved.is_empty());
        assert!(r.play_ids.is_empty());
        assert!(r.play_index_of.is_empty());
        assert_eq!(r.total_secs, 0.0);
        assert_eq!(r.available_count(), 0);
    }

    #[test]
    fn a_track_repeated_in_the_playlist_resolves_every_occurrence() {
        let entries = vec![entry("a", 1), entry("a", 1), entry("b", 2)];
        let catalog = vec![(key("a"), 10u32, Some(50.0))]; // "b" absent
        let r = ResolvedPlaylist::resolve(&entries, catalog);
        assert_eq!(r.resolved, vec![Some(10), Some(10), None]);
        assert_eq!(r.play_ids, vec![10, 10]); // both occurrences play
        assert_eq!(r.play_index_of, vec![Some(0), Some(1), None]);
        assert_eq!(r.total_secs, 50.0 + 50.0 + 2.0);
    }

    #[test]
    fn all_unavailable_totals_from_snapshots() {
        let entries = vec![entry("x", 3), entry("y", 4)];
        let r = ResolvedPlaylist::resolve(&entries, vec![(key("z"), 1u32, Some(9.0))]);
        assert_eq!(r.resolved, vec![None, None]);
        assert!(r.play_ids.is_empty());
        assert_eq!(r.total_secs, 7.0); // 3 + 4 from snapshots
    }

    #[test]
    fn resolve_locator_ids_streams_in_order_with_repeats() {
        let locs = vec![
            TrackLocator::Local { path: "a".into() },
            TrackLocator::Local {
                path: "missing".into(),
            },
            TrackLocator::Local { path: "a".into() }, // a repeat resolves too
        ];
        // Catalog stream of (key, id), in catalog order: "a" -> 10, plus an unrelated.
        let catalog = vec![(key("b"), 20u32), (key("a"), 10u32)];
        assert_eq!(
            resolve_locator_ids(&locs, catalog),
            vec![Some(10), None, Some(10)]
        );
    }

    // ---- resolve_with: ref -> locator -> audio key -> MBID -> snapshot ----

    const SRC: u64 = 0xfeed_0000_0000_0001;

    fn r(uid: u32) -> TrackRef {
        TrackRef {
            source_uid: SRC,
            uid,
        }
    }

    fn v9_entry(
        path: &str,
        snap_dur: u32,
        track_ref: Option<TrackRef>,
        audio_key: Option<u64>,
        mbid: Option<&str>,
    ) -> PlaylistEntry {
        let mut e = entry(path, snap_dur);
        e.track_ref = track_ref;
        e.audio_key = audio_key.map(HexU64);
        e.mbid = mbid.map(Into::into);
        e
    }

    fn track(
        path: &str,
        id: u32,
        dur: Option<f64>,
        audio_key: Option<u64>,
        mbid: Option<&str>,
    ) -> CatalogTrack<String> {
        CatalogTrack {
            locator_key: key(path),
            id,
            duration_secs: dur,
            audio_key,
            mbid: mbid.map(Into::into),
        }
    }

    /// A catalog by uid of `SRC`: uid `u` is track id `u + 100`, 60 s long.
    /// `ghosts` are uids of `SRC` that are ghosts (file missing); any other
    /// uid or source is unknown.
    fn by_ref_src<'a>(known: &'a [u32], ghosts: &'a [u32]) -> impl FnMut(TrackRef) -> RefHit + 'a {
        move |t: TrackRef| {
            if t.source_uid != SRC {
                RefHit::Unknown
            } else if known.contains(&t.uid) {
                RefHit::Live(t.uid + 100, Some(60.0))
            } else if ghosts.contains(&t.uid) {
                RefHit::Missing
            } else {
                RefHit::Unknown
            }
        }
    }

    const MB: &str = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";

    #[test]
    fn resolve_with_applies_the_rules_in_order_and_reports_which_matched() {
        let entries = vec![
            // Ref resolves: wins even though its locator names another track.
            v9_entry("moved-away", 1, Some(r(1)), None, None),
            // Ref of a gone uid: falls back to the locator.
            v9_entry("b", 2, Some(r(2)), Some(0xaa), None),
            // No ref, path gone: audio key, duration within 1 s of the snapshot.
            v9_entry("c-old", 200, None, Some(0xcc), Some(MB)),
            // Audio key matches but the duration is 5 s off: MBID (any case).
            v9_entry("d-old", 300, None, Some(0xdd), Some(&MB.to_uppercase())),
            // Nothing matches: rendered from its snapshot.
            v9_entry("e-old", 4, Some(r(3)), Some(0xee), None),
        ];
        let catalog = vec![
            track("moved-away", 9, Some(1.0), None, None),
            track("c-new", 30, Some(200.9), Some(0xcc), None),
            track("d-new", 40, Some(305.0), Some(0xdd), None),
            track("d-mb", 41, Some(301.0), None, Some(MB)),
            track("b", 20, Some(2.0), Some(0xaa), None),
        ];
        let res = ResolvedPlaylist::resolve_with(&entries, by_ref_src(&[1], &[]), catalog);
        assert_eq!(
            res.matched_by,
            vec![
                ResolvedBy::Ref,
                ResolvedBy::Locator,
                ResolvedBy::AudioKey,
                ResolvedBy::Mbid,
                ResolvedBy::Snapshot,
            ]
        );
        assert_eq!(
            res.resolved,
            vec![Some(101), Some(20), Some(30), Some(41), None]
        );
        assert_eq!(res.play_ids, vec![101, 20, 30, 41]);
        assert_eq!(
            res.play_index_of,
            vec![Some(0), Some(1), Some(2), Some(3), None]
        );
        assert_eq!(res.total_secs, 60.0 + 2.0 + 200.9 + 301.0 + 4.0);
        // Fallback matches are what a head heals; a ref match and a miss are not.
        assert_eq!(
            (0..5).map(|i| res.healable(i)).collect::<Vec<_>>(),
            vec![false, true, true, true, false]
        );
    }

    #[test]
    fn the_locator_beats_an_audio_key_seen_earlier_in_the_stream() {
        let entries = vec![v9_entry("a", 10, None, Some(0x1), Some(MB))];
        let catalog = vec![
            track("copy-of-a", 1, Some(10.0), Some(0x1), Some(MB)),
            track("a", 2, Some(10.0), Some(0x1), Some(MB)),
        ];
        let res = ResolvedPlaylist::resolve_with(&entries, |_| RefHit::Unknown, catalog);
        assert_eq!(res.resolved, vec![Some(2)]);
        assert_eq!(res.matched_by, vec![ResolvedBy::Locator]);
    }

    #[test]
    fn an_ambiguous_fallback_plays_the_first_match_but_is_not_healable() {
        let entries = vec![
            v9_entry("x", 10, None, Some(0x5), None),
            v9_entry("y", 10, None, None, Some(MB)),
        ];
        let catalog = vec![
            track("k1", 1, Some(10.0), Some(0x5), Some(MB)),
            track("k2", 2, Some(10.0), Some(0x5), Some(MB)),
        ];
        let res = ResolvedPlaylist::resolve_with(&entries, |_| RefHit::Unknown, catalog);
        assert_eq!(res.resolved, vec![Some(1), Some(1)]);
        assert_eq!(res.matched_by, vec![ResolvedBy::AudioKey, ResolvedBy::Mbid]);
        assert_eq!(res.ambiguous, vec![true, true]);
        assert!(!res.healable(0) && !res.healable(1));
    }

    #[test]
    fn a_zero_audio_key_or_empty_mbid_never_matches() {
        let entries = vec![v9_entry("gone", 10, None, Some(0), Some(""))];
        let catalog = vec![track("t", 1, Some(10.0), Some(0), Some(""))];
        let res = ResolvedPlaylist::resolve_with(&entries, |_| RefHit::Unknown, catalog);
        assert_eq!(res.resolved, vec![None]);
        assert_eq!(res.matched_by, vec![ResolvedBy::Snapshot]);
    }

    #[test]
    fn an_unknown_duration_does_not_block_an_audio_key_match() {
        // Live duration unknown, or a snapshot without one (0): key alone.
        let entries = vec![
            v9_entry("p", 10, None, Some(0x7), None),
            v9_entry("q", 0, None, Some(0x8), None),
        ];
        let catalog = vec![
            track("p2", 1, None, Some(0x7), None),
            track("q2", 2, Some(99.0), Some(0x8), None),
        ];
        let res = ResolvedPlaylist::resolve_with(&entries, |_| RefHit::Unknown, catalog);
        assert_eq!(res.resolved, vec![Some(1), Some(2)]);
        assert_eq!(
            res.matched_by,
            vec![ResolvedBy::AudioKey, ResolvedBy::AudioKey]
        );
    }

    #[test]
    fn when_every_entry_resolves_by_ref_the_catalog_is_never_streamed() {
        let entries = vec![
            v9_entry("a", 1, Some(r(1)), None, None),
            v9_entry("b", 1, Some(r(2)), None, None),
        ];
        let mut asked = Vec::new();
        let res = ResolvedPlaylist::resolve_with(
            &entries,
            |t| {
                asked.push(t);
                RefHit::Live(t.uid, None)
            },
            core::iter::from_fn(|| -> Option<CatalogTrack<String>> {
                panic!("the catalog must not be streamed")
            }),
        );
        assert_eq!(asked, vec![r(1), r(2)]);
        assert_eq!(res.resolved, vec![Some(1), Some(2)]);
        assert_eq!(res.matched_by, vec![ResolvedBy::Ref, ResolvedBy::Ref]);
    }

    #[test]
    fn plain_resolve_reports_locator_or_snapshot() {
        let entries = vec![entry("a", 1), entry("b", 2)];
        let res = ResolvedPlaylist::resolve(&entries, vec![(key("a"), 1u32, None)]);
        assert_eq!(
            res.matched_by,
            vec![ResolvedBy::Locator, ResolvedBy::Snapshot]
        );
        assert_eq!(res.ambiguous, vec![false, false]);
    }

    #[test]
    fn a_ref_to_a_ghost_of_a_live_source_is_missing_without_fallback() {
        // uid 5 is a ghost of the loaded source: the file is missing. Even
        // though another track (another uid) has the same audio key, the
        // entry must show as missing, not silently re-point and heal.
        let entries = vec![
            v9_entry("gone", 10, Some(r(5)), Some(0x99), Some(MB)),
            // A ref of a source that is not loaded: falls back as before.
            v9_entry(
                "here",
                10,
                Some(TrackRef {
                    source_uid: 1,
                    uid: 5,
                }),
                None,
                None,
            ),
        ];
        let catalog = vec![
            track("copy", 7, Some(10.0), Some(0x99), Some(MB)),
            track("here", 8, Some(10.0), None, None),
        ];
        let res = ResolvedPlaylist::resolve_with(&entries, by_ref_src(&[], &[5]), catalog);
        assert_eq!(
            res.matched_by,
            vec![ResolvedBy::Missing, ResolvedBy::Locator]
        );
        assert_eq!(res.resolved, vec![None, Some(8)]);
        assert_eq!(res.play_ids, vec![8]);
        assert!(!res.healable(0));
        assert!(res.healable(1));
        assert_eq!(res.total_secs, 10.0 + 10.0);
    }

    #[test]
    fn the_mbid_fallback_checks_the_duration_too() {
        let entries = vec![v9_entry("x", 300, None, None, Some(MB))];
        let catalog = vec![
            track("long-edit", 1, Some(420.0), None, Some(MB)),
            track("album", 2, Some(300.4), None, Some(&MB.to_uppercase())),
        ];
        let res = ResolvedPlaylist::resolve_with(&entries, |_| RefHit::Unknown, catalog);
        assert_eq!(res.resolved, vec![Some(2)]);
        assert_eq!(res.matched_by, vec![ResolvedBy::Mbid]);
        assert!(res.healable(0), "the other recording is no candidate");
    }

    // A malformed or wrong-typed ref / key (hand edit, older bug) must not
    // make the whole playlist unreadable: the field reads as absent and the
    // entry resolves (and heals) through its locator.
    #[cfg(feature = "serde")]
    #[test]
    fn a_playlist_with_junk_refs_loads_and_resolves_by_locator() {
        let json = r#"{"id":1,"name":"p","entries":[
            {"locator":{"kind":"local","path":"a"},"snapshot":{"title":"A","artist":"","album":"","duration_secs":10},"track_ref":"junk","audio_key":5},
            {"locator":{"kind":"local","path":"b"},"snapshot":{"title":"B","artist":"","album":"","duration_secs":10},"track_ref":{"x":[1,2]},"audio_key":"zz"},
            {"locator":{"kind":"local","path":"c"},"snapshot":{"title":"C","artist":"","album":"","duration_secs":10},"track_ref":null,"audio_key":["0000000000000001"]},
            {"locator":{"kind":"local","path":"d"},"snapshot":{"title":"D","artist":"","album":"","duration_secs":10},"track_ref":"feed000000000001:3","audio_key":"0000000000000009"}
        ]}"#;
        let p: crate::Playlist = serde_json::from_str(json).unwrap();
        for e in &p.entries[..3] {
            assert_eq!((e.track_ref, e.audio_key), (None, None), "{e:?}");
        }
        assert_eq!(p.entries[3].track_ref, Some(r(3)));
        assert_eq!(p.entries[3].audio_key, Some(HexU64(9)));
        let catalog = vec![track("a", 1, Some(10.0), None, None)];
        let res = ResolvedPlaylist::resolve_with(&p.entries[..1], |_| RefHit::Unknown, catalog);
        assert_eq!(res.matched_by, vec![ResolvedBy::Locator]);
        assert!(res.healable(0));
    }
}
