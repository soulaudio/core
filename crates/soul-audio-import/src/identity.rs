//! Reconciliation: which vanished track (or old ghost) became which newly seen
//! path. Rules, in order, each a one-to-one assignment: (a) the move journal
//! (exact old → new), (b) audio key + duration ±1 ms, (c) MusicBrainz recording
//! id + duration ±1 ms, (d) same folder + same stem with another extension
//! and a duration within [`FORMAT_CHANGE_TOLERANCE_MS`] (both durations known:
//! a re-encode pads by tens of ms, an unrelated file with the same stem — or an
//! unreadable one, duration 0 — must not inherit the uid). Rule (d) never pairs
//! two paths with the same extension: not a ghost with a new file at its old
//! path, not a file whose audio was replaced in place.
//!
//! Every rule pairs like with like: an **image** (an audio file cut into
//! virtual tracks by a cue sheet) only with an image, a whole-file track only
//! with a whole-file track. A matched image hands its segment uids on (the
//! importer carries them by start sample, then cue TRACK); virtual tracks
//! themselves are matched only by [`reconcile_segments`] (audio key).
//!
//! The result is a pure function of the inputs **in their given order** (the
//! importer passes them sorted by path): no `HashMap` iteration order leaks
//! into it. Within one rule, candidates share a key (same audio key, same
//! MBID, same folder + stem) and — for (b)/(c) — durations within 1 ms; when a
//! key has several candidates (duplicate audio: a compilation track also on
//! its album, a re-rip next to the original), every compatible pair is ranked
//! by [`Affinity`] and assigned greedily best-first, so two identical files
//! never swap uids nor merge into one:
//!
//! 1. same folder (the parents are equal),
//! 2. same file name,
//! 3. more shared trailing parent components (`Artist/Album` moved under a new
//!    root keeps matching `…/Artist/Album`),
//! 4. more shared leading parent components (a renamed leaf folder),
//! 5. fewer tree steps between the two parents (`up + down`),
//! 6. a track that vanished in this scan over an older ghost,
//! 7. then the lower gone index, then the lower arrival index.
//!
//! A key with more than [`SCORED_PAIRS_MAX`] candidate pairs (more than ~128
//! copies of one recording vanished *and* arrived, e.g. digital silence), and
//! every key once [`SCORED_TOTAL_MAX`] pairs have been scored in this
//! reconciliation, is matched in linear time instead: each arrival in order
//! takes the best still-free candidate from hash lookups by exact path, then
//! same folder, then same file name, then any, preferring vanished tracks
//! over ghosts, then the lower index. Rule (d) is always scored: its keys
//! (folder + stem) hold one file per extension, so its buckets stay tiny.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::hash::Hash;
use std::path::{Path, PathBuf};

/// Why a vanished track was matched to a new path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MatchRule {
    /// The organizer's move journal named the exact `old → new`.
    Journal,
    /// Same audio key, duration within 1 ms.
    AudioKey,
    /// Same MusicBrainz recording id, duration within 1 ms.
    Mbid,
    /// Same folder and stem, another extension, duration within
    /// [`FORMAT_CHANGE_TOLERANCE_MS`] (re-encode).
    FormatChange,
    /// A virtual track: same image audio key and cue TRACK (its start sample
    /// was edited, so its own key changed).
    CueTrack,
}

/// A track that is no longer at its path (`ghost == false`: vanished in this
/// scan) or an older ghost.
pub(crate) struct Gone<'a> {
    pub(crate) path: &'a Path,
    pub(crate) audio_key: u64,
    pub(crate) duration_ms: u32,
    pub(crate) mbid: &'a str,
    pub(crate) ghost: bool,
    /// For a ghost: when it was first found missing (0 for a live track).
    pub(crate) missing_since_s: u32,
    /// An image file (its tracks are segments), not a whole-file track.
    pub(crate) image: bool,
    /// A virtual track: its image's audio key and cue TRACK (the
    /// [`MatchRule::CueTrack`] key of [`reconcile_segments`]).
    pub(crate) segment: Option<(u64, u8)>,
}

/// A path seen for the first time.
pub(crate) struct Arrived<'a> {
    pub(crate) path: &'a Path,
    pub(crate) audio_key: u64,
    pub(crate) duration_ms: u32,
    pub(crate) mbid: &'a str,
    /// An image file (see [`Gone::image`]).
    pub(crate) image: bool,
    /// See [`Gone::segment`].
    pub(crate) segment: Option<(u64, u8)>,
}

/// `arrived[arrived]` is `gone[gone]`, by `rule`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Matched {
    pub(crate) arrived: usize,
    pub(crate) gone: usize,
    pub(crate) rule: MatchRule,
}

/// Candidate pairs per key above which the linear fallback replaces the
/// ranked assignment (which sorts every pair of the key).
pub(crate) const SCORED_PAIRS_MAX: usize = 1 << 14;

/// Pairs scored across all keys of one reconciliation before every further
/// audio-key / MBID bucket takes the linear fallback (bounds the sort).
pub(crate) const SCORED_TOTAL_MAX: usize = 1 << 20;

/// How far a re-encode's duration may drift from the original (lossy
/// encoders pad: MP3 +42 ms measured; Ogg/Opus/M4A exact).
pub const FORMAT_CHANGE_TOLERANCE_MS: u32 = 1000;

/// Whether two durations (both known) are the same recording within `tol`.
fn close(a: u32, b: u32, tol: u32) -> bool {
    a != 0 && b != 0 && a.abs_diff(b) <= tol
}

/// Whether two paths carry different extensions (case-insensitive).
fn other_extension(a: &Path, b: &Path) -> bool {
    let ext = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_lowercase());
    ext(a) != ext(b)
}

/// `(old, new)` path pairs.
pub(crate) type PathPairs = Vec<(PathBuf, PathBuf)>;

/// The journal as `(origin, final)` pairs, read **sequentially** like the
/// renames it logs: `a→b`, `b→c` moves what was at `a` to `c`. `known` says
/// whether a path held a gone track in the prior state; an entry whose source
/// is neither known nor produced by an earlier entry is skipped on its own
/// (reported) without touching the others. A chain that ends where it began
/// (`x→y`, `y→x`) is a no-op and reported. Returns `(pairs in entry order,
/// ignored)`. Linear.
pub(crate) fn resolve_journal(
    j: &[(PathBuf, PathBuf)],
    known: impl Fn(&Path) -> bool,
) -> (PathPairs, PathPairs) {
    // path → what currently sits there: `Some((origin, entry))` or vacated.
    let mut holder: HashMap<&Path, Option<(&Path, usize)>> = HashMap::new();
    let mut ignored = Vec::new();
    for (i, (old, new)) in j.iter().enumerate() {
        let origin = match holder.get(old.as_path()) {
            Some(h) => h.map(|(o, _)| o),
            None => known(old).then_some(old.as_path()),
        };
        let Some(origin) = origin else {
            ignored.push((old.clone(), new.clone()));
            continue;
        };
        holder.insert(old.as_path(), None);
        holder.insert(new.as_path(), Some((origin, i)));
    }
    let mut pairs: Vec<(usize, &Path, &Path)> = Vec::new();
    let mut noops: Vec<&Path> = Vec::new();
    for (&at, h) in &holder {
        match *h {
            Some((o, i)) if o != at => pairs.push((i, o, at)),
            Some((o, _)) => noops.push(o),
            None => {}
        }
    }
    pairs.sort_by_key(|&(i, ..)| i);
    noops.sort();
    ignored.extend(
        noops
            .into_iter()
            .map(|p| (p.to_path_buf(), p.to_path_buf())),
    );
    (
        pairs
            .into_iter()
            .map(|(_, o, n)| (o.to_path_buf(), n.to_path_buf()))
            .collect(),
        ignored,
    )
}

/// How alike two locations are; higher is closer (see the module doc).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Affinity {
    same_folder: bool,
    same_name: bool,
    shared_suffix: usize,
    shared_prefix: usize,
    steps: Reverse<usize>,
    vanished_now: bool,
}

fn affinity(g: &Gone<'_>, a: &Arrived<'_>) -> Affinity {
    let (gp, ap) = (
        g.path.parent().unwrap_or(Path::new("")),
        a.path.parent().unwrap_or(Path::new("")),
    );
    let prefix = gp
        .components()
        .zip(ap.components())
        .take_while(|(x, y)| x == y)
        .count();
    let suffix = gp
        .components()
        .rev()
        .zip(ap.components().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (gl, al) = (gp.components().count(), ap.components().count());
    Affinity {
        same_folder: gp == ap,
        same_name: g.path.file_name() == a.path.file_name(),
        shared_suffix: suffix,
        shared_prefix: prefix,
        steps: Reverse((gl - prefix) + (al - prefix)),
        vanished_now: !g.ghost,
    }
}

struct State {
    g_used: Vec<bool>,
    a_used: Vec<bool>,
    out: Vec<Matched>,
    /// Pairs scored so far (against [`SCORED_TOTAL_MAX`]).
    scored: usize,
}

impl State {
    fn take(&mut self, g: usize, a: usize, rule: MatchRule, found: &mut Vec<Matched>) {
        self.g_used[g] = true;
        self.a_used[a] = true;
        found.push(Matched {
            arrived: a,
            gone: g,
            rule,
        });
    }
}

/// What a candidate pair must satisfy beyond sharing the rule's key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// Durations within 1 ms (audio key, MBID).
    Duration,
    /// Both durations known and within [`FORMAT_CHANGE_TOLERANCE_MS`], other
    /// extensions.
    FormatChange,
    /// Nothing: the key pins the recording (virtual tracks).
    Any,
}

/// One rule: bucket by key, then assign within each bucket.
fn pair<K: Hash + Eq>(
    gone: &[Gone<'_>],
    arrived: &[Arrived<'_>],
    st: &mut State,
    rule: MatchRule,
    gkey: impl Fn(&Gone<'_>) -> Option<K>,
    akey: impl Fn(&Arrived<'_>) -> Option<K>,
    fit: Fit,
) {
    // Buckets in first-gone order (deterministic); arrivals join only buckets
    // that have a gone candidate.
    let mut by: HashMap<(K, bool), usize> = HashMap::new();
    let mut buckets: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    for (i, g) in gone.iter().enumerate() {
        if st.g_used[i] {
            continue;
        }
        if let Some(k) = gkey(g) {
            let b = *by.entry((k, g.image)).or_insert_with(|| {
                buckets.push((Vec::new(), Vec::new()));
                buckets.len() - 1
            });
            buckets[b].0.push(i);
        }
    }
    for (i, a) in arrived.iter().enumerate() {
        if st.a_used[i] {
            continue;
        }
        if let Some(&b) = akey(a).and_then(|k| by.get(&(k, a.image))) {
            buckets[b].1.push(i);
        }
    }
    // Audio rules: duration within 1 ms (0 = 0 allowed: the key already
    // matched). Format change: both known, within the tolerance, and another
    // extension.
    let fits = |g: usize, a: usize| {
        let (g, a) = (&gone[g], &arrived[a]);
        match fit {
            Fit::FormatChange => {
                close(g.duration_ms, a.duration_ms, FORMAT_CHANGE_TOLERANCE_MS)
                    && other_extension(g.path, a.path)
            }
            Fit::Duration => g.duration_ms.abs_diff(a.duration_ms) <= 1,
            Fit::Any => true,
        }
    };
    let mut found = Vec::new();
    for (gs, arr) in &buckets {
        if arr.is_empty() {
            continue;
        }
        let n = gs.len().saturating_mul(arr.len());
        if fit != Fit::Duration || (n <= SCORED_PAIRS_MAX && st.scored + n <= SCORED_TOTAL_MAX) {
            st.scored += n;
            let mut cands: Vec<(Affinity, usize, usize)> = gs
                .iter()
                .flat_map(|&g| arr.iter().map(move |&a| (g, a)))
                .filter(|&(g, a)| fits(g, a))
                .map(|(g, a)| (affinity(&gone[g], &arrived[a]), g, a))
                .collect();
            cands.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
            for (_, g, a) in cands {
                if !st.g_used[g] && !st.a_used[a] {
                    st.take(g, a, rule, &mut found);
                }
            }
        } else {
            linear(gone, arrived, gs, arr, st, rule, &mut found);
        }
    }
    found.sort_by_key(|m| m.arrived);
    st.out.extend(found);
}

/// The best still-free candidate at the front of any of `keys`' queues.
fn front<K: Hash + Eq>(
    map: &mut HashMap<K, VecDeque<usize>>,
    keys: impl Iterator<Item = K>,
    used: &[bool],
    gone: &[Gone<'_>],
) -> Option<usize> {
    let mut best: Option<usize> = None;
    for k in keys {
        let Some(q) = map.get_mut(&k) else { continue };
        while q.front().is_some_and(|&g| used[g]) {
            q.pop_front();
        }
        if let Some(&g) = q.front()
            && best.is_none_or(|b| (gone[g].ghost, g) < (gone[b].ghost, b))
        {
            best = Some(g);
        }
    }
    best
}

/// The linear fallback for a huge bucket (see the module doc). Durations are
/// part of every lookup key (the arrival probes `d - 1`, `d`, `d + 1`), and
/// each queue entry is popped at most once, so this is O(n) lookups. Only the
/// audio-key and MBID rules (duration ±1 ms) use it.
fn linear(
    gone: &[Gone<'_>],
    arrived: &[Arrived<'_>],
    gs: &[usize],
    arr: &[usize],
    st: &mut State,
    rule: MatchRule,
    found: &mut Vec<Matched>,
) {
    let mut order = gs.to_vec();
    order.sort_by_key(|&g| (gone[g].ghost, g));
    let mut exact: HashMap<(&Path, u32), VecDeque<usize>> = HashMap::new();
    let mut folder: HashMap<(Option<&Path>, u32), VecDeque<usize>> = HashMap::new();
    let mut name: HashMap<(Option<&OsStr>, u32), VecDeque<usize>> = HashMap::new();
    let mut any: HashMap<u32, VecDeque<usize>> = HashMap::new();
    for &g in &order {
        let (p, d) = (gone[g].path, gone[g].duration_ms);
        exact.entry((p, d)).or_default().push_back(g);
        folder.entry((p.parent(), d)).or_default().push_back(g);
        name.entry((p.file_name(), d)).or_default().push_back(g);
        any.entry(d).or_default().push_back(g);
    }
    for &a in arr {
        let (p, d) = (arrived[a].path, arrived[a].duration_ms);
        let mut ds = vec![d.saturating_sub(1), d, d.saturating_add(1)];
        ds.dedup();
        let used = &st.g_used;
        let pick = front(&mut exact, ds.iter().map(|&d| (p, d)), used, gone)
            .or_else(|| front(&mut folder, ds.iter().map(|&d| (p.parent(), d)), used, gone))
            .or_else(|| {
                front(
                    &mut name,
                    ds.iter().map(|&d| (p.file_name(), d)),
                    used,
                    gone,
                )
            })
            .or_else(|| front(&mut any, ds.iter().copied(), used, gone));
        if let Some(g) = pick {
            st.take(g, a, rule, found);
        }
    }
}

/// One-to-one assignment of `arrived` paths to `gone` tracks, rule by rule
/// (journal matches in journal order, then each rule's matches by arrival).
#[cfg(test)]
pub(crate) fn reconcile(
    gone: &[Gone<'_>],
    arrived: &[Arrived<'_>],
    journal: &[(PathBuf, PathBuf)],
) -> Vec<Matched> {
    reconcile_counted(gone, arrived, journal).0
}

/// [`reconcile`], plus the number of pairs it scored.
#[cfg(test)]
pub(crate) fn reconcile_counted(
    gone: &[Gone<'_>],
    arrived: &[Arrived<'_>],
    journal: &[(PathBuf, PathBuf)],
) -> (Vec<Matched>, usize) {
    let (m, scored, _) = reconcile_report(gone, arrived, journal);
    (m, scored)
}

/// [`reconcile_counted`], plus the journal entries (chains resolved) that
/// could not be applied.
pub(crate) fn reconcile_report(
    gone: &[Gone<'_>],
    arrived: &[Arrived<'_>],
    journal: &[(PathBuf, PathBuf)],
) -> (Vec<Matched>, usize, PathPairs) {
    let mut st = State {
        g_used: vec![false; gone.len()],
        a_used: vec![false; arrived.len()],
        out: Vec::new(),
        scored: 0,
    };
    // Which identity a journal's old path names when several share it: a
    // live track (vanished in this scan) over any ghost; among ghosts the
    // most recently ghosted, a keyless one (a relink-displaced uid, whose
    // audio belongs to another uid) only as a last resort; then the later one.
    let rank = |i: usize| {
        let g = &gone[i];
        let keyless = g.audio_key == 0 && g.duration_ms == 0 && g.mbid.is_empty();
        (
            g.ghost,
            g.ghost && keyless,
            std::cmp::Reverse(g.missing_since_s),
            std::cmp::Reverse(i),
        )
    };
    let mut by_old: HashMap<&Path, usize> = HashMap::new();
    for (i, g) in gone.iter().enumerate() {
        by_old
            .entry(g.path)
            .and_modify(|b| {
                if rank(i) < rank(*b) {
                    *b = i;
                }
            })
            .or_insert(i);
    }
    let by_new: HashMap<&Path, usize> = arrived
        .iter()
        .enumerate()
        .map(|(i, a)| (a.path, i))
        .collect();
    let mut found = Vec::new();
    let (pairs, mut ignored) = resolve_journal(journal, |p| by_old.contains_key(p));
    for (old, new) in pairs {
        match (by_old.get(old.as_path()), by_new.get(new.as_path())) {
            (Some(&g), Some(&a))
                if !st.g_used[g] && !st.a_used[a] && gone[g].image == arrived[a].image =>
            {
                st.take(g, a, MatchRule::Journal, &mut found);
            }
            _ => ignored.push((old, new)),
        }
    }
    st.out.append(&mut found);
    let key = |k: u64| (k != 0).then_some(k);
    pair(
        gone,
        arrived,
        &mut st,
        MatchRule::AudioKey,
        |g| key(g.audio_key),
        |a| key(a.audio_key),
        Fit::Duration,
    );
    let mb = |s: &str| Some(s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    pair(
        gone,
        arrived,
        &mut st,
        MatchRule::Mbid,
        |g| mb(g.mbid),
        |a| mb(a.mbid),
        Fit::Duration,
    );
    let stem = |p: &Path| {
        Some((
            p.parent()?.to_path_buf(),
            p.file_stem()?.to_string_lossy().to_lowercase(),
        ))
    };
    pair(
        gone,
        arrived,
        &mut st,
        MatchRule::FormatChange,
        |g| stem(g.path),
        |a| stem(a.path),
        Fit::FormatChange,
    );
    (st.out, st.scored, ignored)
}

/// Virtual tracks (segments of images) that vanished or are ghosts × those
/// seen for the first time, by (a) audio key — a virtual key derives from its
/// image's key and start sample, so it pins the cut by itself and durations
/// are not compared (an edited end moves the duration, not the identity) —
/// then (b) image key + cue TRACK ([`Gone::segment`], [`MatchRule::CueTrack`]:
/// an edited start). No journal (it is file-level), no MBID, no format change
/// (every segment of an image shares its path).
pub(crate) fn reconcile_segments(gone: &[Gone<'_>], arrived: &[Arrived<'_>]) -> Vec<Matched> {
    let mut st = State {
        g_used: vec![false; gone.len()],
        a_used: vec![false; arrived.len()],
        out: Vec::new(),
        scored: 0,
    };
    let key = |k: u64| (k != 0).then_some(k);
    pair(
        gone,
        arrived,
        &mut st,
        MatchRule::AudioKey,
        |g| key(g.audio_key),
        |a| key(a.audio_key),
        Fit::Any,
    );
    let seg = |s: Option<(u64, u8)>| s.filter(|s| s.0 != 0);
    pair(
        gone,
        arrived,
        &mut st,
        MatchRule::CueTrack,
        |g| seg(g.segment),
        |a| seg(a.segment),
        Fit::Any,
    );
    st.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn g(p: &'static str, key: u64, dur: u32, mbid: &'static str, ghost: bool) -> Gone<'static> {
        Gone {
            path: Path::new(p),
            audio_key: key,
            duration_ms: dur,
            mbid,
            ghost,
            missing_since_s: 0,
            image: false,
            segment: None,
        }
    }
    fn a(p: &'static str, key: u64, dur: u32, mbid: &'static str) -> Arrived<'static> {
        Arrived {
            path: Path::new(p),
            audio_key: key,
            duration_ms: dur,
            mbid,
            image: false,
            segment: None,
        }
    }
    fn pairs(m: &[Matched]) -> Vec<(usize, usize, MatchRule)> {
        m.iter().map(|m| (m.arrived, m.gone, m.rule)).collect()
    }

    #[test]
    fn audio_key_needs_a_matching_duration() {
        let gone = [g("r/A/1.flac", 7, 1000, "", false)];
        assert_eq!(
            pairs(&reconcile(&gone, &[a("r/B/1.flac", 7, 1001, "")], &[])),
            [(0, 0, MatchRule::AudioKey)]
        );
        assert!(reconcile(&gone, &[a("r/B/1.flac", 7, 1500, "")], &[]).is_empty());
        assert!(
            reconcile(
                &[g("r/A/1.flac", 0, 1000, "", false)],
                &[a("r/B/1.flac", 0, 1000, "")],
                &[]
            )
            .is_empty(),
            "0 = no key"
        );
    }

    #[test]
    fn duplicate_audio_pairs_by_name_then_by_folder() {
        let gone = [
            g("r/A/x.flac", 7, 1000, "", false),
            g("r/A/y.flac", 7, 1000, "", false),
        ];
        let arrived = [a("r/B/y.flac", 7, 1000, ""), a("r/B/x.flac", 7, 1000, "")];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &[])),
            [(0, 1, MatchRule::AudioKey), (1, 0, MatchRule::AudioKey)]
        );
    }

    #[test]
    fn the_journal_wins_and_chains_collapse() {
        let gone = [
            g("r/A/x.flac", 7, 1000, "", false),
            g("r/A/y.flac", 7, 1000, "", false),
        ];
        let arrived = [a("r/C/1.flac", 7, 1000, ""), a("r/C/2.flac", 7, 1000, "")];
        let j = [
            (PathBuf::from("r/A/x.flac"), PathBuf::from("r/B/tmp.flac")),
            (PathBuf::from("r/B/tmp.flac"), PathBuf::from("r/C/2.flac")),
            (PathBuf::from("r/A/y.flac"), PathBuf::from("r/C/1.flac")),
        ];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &j)),
            [(1, 0, MatchRule::Journal), (0, 1, MatchRule::Journal)]
        );
    }

    #[test]
    fn mbid_then_format_change() {
        let gone = [
            g("r/A/1.mp3", 1, 1000, "abc", false),
            g("r/A/02 - Two.flac", 2, 2000, "", false),
        ];
        let arrived = [
            a("r/Z/one.flac", 9, 1000, "ABC"),
            a("r/A/02 - Two.ogg", 8, 1990, ""),
        ];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &[])),
            [(0, 0, MatchRule::Mbid), (1, 1, MatchRule::FormatChange)]
        );
    }

    #[test]
    fn a_track_lost_in_this_scan_beats_an_old_ghost() {
        let gone = [
            g("r/Old/1.flac", 7, 1000, "", true),
            g("r/A/1.flac", 7, 1000, "", false),
        ];
        assert_eq!(
            pairs(&reconcile(&gone, &[a("r/B/1.flac", 7, 1000, "")], &[])),
            [(0, 1, MatchRule::AudioKey)]
        );
    }

    #[test]
    fn same_folder_beats_same_name() {
        // Two copies of one recording: `A/x` renamed in place to `A/x2`, `C/x`
        // moved to `D/x`. The rename stays in its folder; the move keeps its name.
        let gone = [
            g("r/A/x.flac", 7, 1000, "", false),
            g("r/C/x.flac", 7, 1000, "", false),
        ];
        let arrived = [a("r/A/x2.flac", 7, 1000, ""), a("r/D/x.flac", 7, 1000, "")];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &[])),
            [(0, 0, MatchRule::AudioKey), (1, 1, MatchRule::AudioKey)]
        );
    }

    #[test]
    fn a_tree_move_pairs_by_the_shared_folder_suffix_not_input_order() {
        // `Album/t` → `Z/Album/t` and `Comp/t` → `A/Comp/t`: the sorted order of
        // the new paths flips, but each copy follows its own folder name.
        let gone = [
            g("r/Album/t.flac", 7, 1000, "", false),
            g("r/Comp/t.flac", 7, 1000, "", false),
        ];
        let arrived = [
            a("r/A/Comp/t.flac", 7, 1000, ""),
            a("r/Z/Album/t.flac", 7, 1000, ""),
        ];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &[])),
            [(0, 1, MatchRule::AudioKey), (1, 0, MatchRule::AudioKey)]
        );
    }

    #[test]
    fn the_best_pair_wins_even_when_a_worse_candidate_comes_first() {
        // Arrival 0 has no name/folder affinity; arrival 1 is `A/x` by name.
        // A per-arrival greedy pass would hand `A/x` to arrival 0.
        let gone = [
            g("r/A/x.flac", 7, 1000, "", false),
            g("r/A/y.flac", 7, 1000, "", false),
        ];
        let arrived = [a("r/B/q.flac", 7, 1000, ""), a("r/B/x.flac", 7, 1000, "")];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &[])),
            [(0, 1, MatchRule::AudioKey), (1, 0, MatchRule::AudioKey)]
        );
    }

    #[test]
    fn a_ghost_reappearing_at_its_own_path_is_relinked_first() {
        let gone = [
            g("r/A/1.flac", 7, 1000, "", false),
            g("r/B/1.flac", 7, 1000, "", true),
        ];
        let arrived = [a("r/B/1.flac", 7, 1000, "")];
        assert_eq!(
            pairs(&reconcile(&gone, &arrived, &[])),
            [(0, 1, MatchRule::AudioKey)]
        );
    }

    #[test]
    fn a_format_change_needs_a_close_nonzero_duration_and_another_extension() {
        let fc = |gp: &'static str, gd: u32, ghost: bool, ap: &'static str, ad: u32| {
            pairs(&reconcile(
                &[g(gp, 1, gd, "", ghost)],
                &[a(ap, 2, ad, "")],
                &[],
            ))
        };
        // A re-encode: lossy encoders pad by tens of ms.
        assert_eq!(
            fc("r/A/01.flac", 200_000, false, "r/A/01.mp3", 200_042),
            [(0, 0, MatchRule::FormatChange)]
        );
        assert_eq!(
            fc("r/A/01.flac", 200_000, false, "r/A/01.ogg", 199_000),
            [(0, 0, MatchRule::FormatChange)]
        );
        // An unrelated file that happens to share the stem.
        assert!(fc("r/A/01.flac", 200_000, false, "r/A/01.mp3", 31_000).is_empty());
        assert!(fc("r/A/01.flac", 200_000, false, "r/A/01.mp3", 198_999).is_empty());
        // Unreadable (duration 0) on either side proves nothing.
        assert!(fc("r/A/01.flac", 0, false, "r/A/01.mp3", 0).is_empty());
        assert!(fc("r/A/01.flac", 200_000, false, "r/A/01.mp3", 0).is_empty());
        // Same extension is not a format change — not for a ghost, not for a
        // file whose audio was replaced in place.
        assert!(fc("r/A/01.flac", 200_000, true, "r/A/01.flac", 200_000).is_empty());
        assert!(fc("r/A/01.flac", 200_000, false, "r/A/01.FLAC", 200_000).is_empty());
        // A ghost re-encoded to another format still relinks.
        assert_eq!(
            fc("r/A/01.flac", 200_000, true, "r/A/01.opus", 200_006),
            [(0, 0, MatchRule::FormatChange)]
        );
    }

    #[test]
    fn scored_pairs_stay_under_a_global_budget() {
        // 150 keys × 120 copies on each side: every bucket (14,400 pairs) is
        // under the per-key limit, but scoring them all would sort 2.16 M pairs.
        let mut fx = Fx {
            gone: Vec::new(),
            arrived: Vec::new(),
        };
        for k in 0..150u64 {
            for i in 0..120 {
                fx.gone.push((
                    PathBuf::from(format!("r/O{k}/{i}.flac")),
                    k + 1,
                    1000,
                    false,
                ));
                fx.arrived
                    .push((PathBuf::from(format!("r/N{k}/{i}.flac")), k + 1, 1000));
            }
        }
        let (m, scored) = fx.run_counted();
        assert!(scored <= SCORED_TOTAL_MAX, "{scored} pairs scored");
        assert_eq!(m.len(), fx.gone.len());
        assert_one_to_one(&m, fx.gone.len(), fx.arrived.len());
        for x in &m {
            assert_eq!(
                fx.gone[x.gone].0.file_name(),
                fx.arrived[x.arrived].0.file_name()
            );
        }
    }

    /// Owned fixtures for the large cases (`Gone`/`Arrived` borrow).
    struct Fx {
        gone: Vec<(PathBuf, u64, u32, bool)>,
        arrived: Vec<(PathBuf, u64, u32)>,
    }
    impl Fx {
        fn run(&self) -> Vec<Matched> {
            self.run_counted().0
        }
        fn run_counted(&self) -> (Vec<Matched>, usize) {
            let gone: Vec<Gone<'_>> = self
                .gone
                .iter()
                .map(|(p, k, d, gh)| Gone {
                    path: p,
                    audio_key: *k,
                    duration_ms: *d,
                    mbid: "",
                    ghost: *gh,
                    missing_since_s: 0,
                    image: false,
                    segment: None,
                })
                .collect();
            let arrived: Vec<Arrived<'_>> = self
                .arrived
                .iter()
                .map(|(p, k, d)| Arrived {
                    path: p,
                    audio_key: *k,
                    duration_ms: *d,
                    mbid: "",
                    image: false,
                    segment: None,
                })
                .collect();
            reconcile_counted(&gone, &arrived, &[])
        }
    }

    fn assert_one_to_one(m: &[Matched], n_gone: usize, n_arrived: usize) {
        let mut g = vec![false; n_gone];
        let mut a = vec![false; n_arrived];
        for x in m {
            assert!(
                !std::mem::replace(&mut g[x.gone], true),
                "gone {} twice",
                x.gone
            );
            assert!(
                !std::mem::replace(&mut a[x.arrived], true),
                "arrived {} twice",
                x.arrived
            );
        }
    }

    #[test]
    fn a_huge_bucket_of_identical_audio_stays_one_to_one_and_name_aware() {
        // 3,000 copies of one recording (digital silence, say) in 30 folders,
        // every folder renamed: the bucket is far beyond the scored limit, yet
        // each file keeps its own name and the result is one-to-one.
        let n = 3_000;
        let fx = Fx {
            gone: (0..n)
                .map(|i| {
                    (
                        PathBuf::from(format!("r/F{}/{i}.flac", i % 30)),
                        7,
                        1000,
                        false,
                    )
                })
                .collect(),
            arrived: (0..n)
                .rev()
                .map(|i| (PathBuf::from(format!("r/G{}/{i}.flac", i % 30)), 7, 1000))
                .collect(),
        };
        let m = fx.run();
        assert_eq!(m.len(), n);
        assert_one_to_one(&m, n, n);
        for x in &m {
            assert_eq!(
                fx.gone[x.gone].0.file_name(),
                fx.arrived[x.arrived].0.file_name()
            );
        }
        assert_eq!(fx.run(), m, "deterministic");
    }

    #[test]
    fn reconciling_10k_moves_is_not_quadratic() {
        // 10k unique tracks moved to new folders + 10k copies of one recording
        // renamed: a quadratic pass (2·10⁸ path comparisons) would take minutes
        // in a debug build; the bucketed passes take milliseconds.
        let n = 10_000u32;
        let mut fx = Fx {
            gone: Vec::new(),
            arrived: Vec::new(),
        };
        for i in 0..n {
            let (k, d) = (u64::from(i) + 1, 1000 + i);
            fx.gone.push((
                PathBuf::from(format!("r/Old{}/{i}.flac", i % 100)),
                k,
                d,
                false,
            ));
            fx.arrived
                .push((PathBuf::from(format!("r/New{}/{i}.flac", i % 97)), k, d + 1));
            fx.gone.push((
                PathBuf::from(format!("r/S/{i}.flac")),
                1 << 40,
                5000,
                i % 2 == 0,
            ));
            fx.arrived
                .push((PathBuf::from(format!("r/S/{i}-x.flac")), 1 << 40, 5000));
        }
        let t = std::time::Instant::now();
        let m = fx.run();
        let el = t.elapsed();
        assert_eq!(m.len(), 2 * n as usize);
        assert_one_to_one(&m, fx.gone.len(), fx.arrived.len());
        for x in &m {
            let (gk, ak) = (fx.gone[x.gone].1, fx.arrived[x.arrived].1);
            assert_eq!(gk, ak);
        }
        assert!(
            el < std::time::Duration::from_secs(3),
            "20k reconcile took {el:?}"
        );
    }
}
