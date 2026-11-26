//! The library walk, gated by folder mtimes: a folder that held no audio last
//! time and whose mtime is unchanged is not listed again — its cached entries
//! are reused (artwork-only `Scans/`, `Artwork/` and parent folders on a warm
//! rescan). Folders with audio are always listed, so every audio file is
//! `stat`ed on every scan.
//!
//! A folder's mtime changes when an entry is added, removed or renamed in it,
//! not when a file inside it is rewritten in place: a reused folder keeps the
//! cached stamps of its files until something is added, removed or renamed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::{FileStamp, ScanPhase, ScanProgress, Skips, is_supported, stamp_of};

/// Last-resort recursion guard against a pathological tree.
const MAX_DEPTH: usize = 64;

/// One directory as last listed.
#[derive(Clone, Debug, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DirListing {
    /// The folder's mtime when listed; 0 = never reuse this listing.
    mtime_ns: u128,
    /// It held a file with an audio extension (always re-listed then).
    had_audio: bool,
    /// `(name, is_dir, stamp)`, sorted by name.
    entries: Vec<(String, bool, FileStamp)>,
}

/// What a walk found: the audio files to import and the side files, each with
/// its stamp (from the directory listing, no extra `stat`), plus every folder
/// that holds a file with an audio extension (imported or not).
#[derive(Debug, Default)]
pub(crate) struct Walked {
    pub(crate) audio: Vec<(PathBuf, FileStamp)>,
    /// Non-audio files, minus hidden entries and OS junk (`Thumbs.db`, …).
    pub(crate) side: Vec<(PathBuf, FileStamp)>,
    pub(crate) audio_dirs: HashSet<PathBuf>,
    /// Importable audio files whose metadata could not be read.
    pub(crate) unreadable: HashSet<PathBuf>,
}

/// The walk's state: the prior listings, the listings to keep, the result.
pub(crate) struct WalkCtx<'a> {
    pub(crate) prior: &'a HashMap<PathBuf, DirListing>,
    pub(crate) next: HashMap<PathBuf, DirListing>,
    pub(crate) out: Walked,
    pub(crate) skips: Skips,
    pub(crate) visited: HashSet<PathBuf>,
    /// `read_dir` calls.
    pub(crate) dirs_listed: usize,
}

impl<'a> WalkCtx<'a> {
    pub(crate) fn new(prior: &'a HashMap<PathBuf, DirListing>) -> Self {
        Self {
            prior,
            next: HashMap::new(),
            out: Walked::default(),
            skips: Skips::default(),
            visited: HashSet::new(),
            dirs_listed: 0,
        }
    }
}

/// The mtime of `path` by a `stat` (0 when it cannot be read).
pub(crate) fn mtime_of(path: &Path) -> u128 {
    std::fs::metadata(path).map_or(0, |m| stamp_of(&m).mtime_ns)
}

/// One listed entry: its name (lossy when not UTF-8), whether it is a
/// directory, and its stamp.
struct Entry {
    name: std::ffi::OsString,
    is_dir: bool,
    stamp: FileStamp,
}

/// List `dir`, sorted by name. Returns the entries and whether the listing
/// may be cached (no non-UTF-8 name, no entry whose metadata failed).
/// Importable audio files whose metadata fails are recorded as unreadable.
fn list(dir: &Path, out: &mut Walked) -> std::io::Result<(Vec<Entry>, bool, bool)> {
    let mut entries = Vec::new();
    let mut cacheable = true;
    let mut had_audio = false;
    for e in std::fs::read_dir(dir)?.filter_map(Result::ok) {
        let name = e.file_name();
        let path = dir.join(&name);
        let utf8 = name.to_str();
        if utf8.is_none() {
            cacheable = false; // a non-UTF-8 name: never cache this listing
        }
        // The listing's metadata, except through a symlink (followed).
        let meta = match e.file_type() {
            Ok(t) if t.is_symlink() => std::fs::metadata(&path),
            _ => e.metadata(),
        };
        let Ok(meta) = meta else {
            cacheable = false;
            if !is_hidden(&name) && is_supported(&path) {
                out.unreadable.insert(path);
            }
            continue;
        };
        if !meta.is_dir()
            && utf8.is_some_and(|n| !n.starts_with('.') && soul_audio_tags::side::is_audio_name(n))
        {
            had_audio = true;
        }
        entries.push(Entry {
            name,
            is_dir: meta.is_dir(),
            stamp: stamp_of(&meta),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((entries, cacheable, had_audio))
}

fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with('.'))
}

/// Recursively collect files under `dir` (whose own mtime, by a `stat`, is
/// `mtime_ns`), sorted for deterministic ids.
/// Robust like the desktop service scan: symlink cycles terminate (canonical
/// visited-set), an unreadable subdir is skipped with a warning, and only the
/// root's own failure propagates. One [`Discovering`](ScanPhase::Discovering)
/// event per walked folder.
pub(crate) fn walk(
    dir: &Path,
    mtime_ns: u128,
    cx: &mut WalkCtx<'_>,
    depth: usize,
    progress: &mut dyn FnMut(ScanProgress),
) -> std::io::Result<()> {
    if depth >= MAX_DEPTH || !cx.visited.insert(std::fs::canonicalize(dir)?) {
        return Ok(());
    }
    let reuse = cx
        .prior
        .get(dir)
        .filter(|p| mtime_ns != 0 && p.mtime_ns == mtime_ns && !p.had_audio);
    let (entries, listing) = match reuse {
        Some(p) => {
            let entries = p
                .entries
                .iter()
                .map(|(n, d, s)| Entry {
                    name: n.into(),
                    is_dir: *d,
                    stamp: *s,
                })
                .collect();
            (entries, p.clone())
        }
        None => {
            cx.dirs_listed += 1;
            let (entries, cacheable, had_audio) = list(dir, &mut cx.out)?;
            let listing = DirListing {
                mtime_ns: if cacheable { mtime_ns } else { 0 },
                had_audio,
                entries: entries
                    .iter()
                    .filter_map(|e| Some((e.name.to_str()?.to_owned(), e.is_dir, e.stamp)))
                    .collect(),
            };
            (entries, listing)
        }
    };
    for e in &entries {
        if is_hidden(&e.name) {
            continue;
        }
        let path = dir.join(&e.name);
        if e.is_dir {
            // `stat`ed, never taken from the listing: a reused listing is
            // stale, and on Windows even a fresh one is (NTFS updates a
            // folder's entry in its parent lazily).
            if let Err(err) = walk(&path, mtime_of(&path), cx, depth + 1, progress) {
                eprintln!("import: skipping unreadable dir {path:?}: {err}");
            }
            continue;
        }
        let name = e.name.to_str().unwrap_or("");
        if is_supported(&path) {
            cx.out.audio.push((path, e.stamp));
        } else if soul_audio_tags::side::is_audio_name(name) {
            // Not imported — tell the caller why, so the app can say so rather
            // than leaving the user to wonder where their files went.
            cx.skips.record(&path);
        } else if !soul_audio_tags::side::is_junk(name) {
            cx.out.side.push((path, e.stamp));
        }
    }
    if listing.had_audio {
        cx.out.audio_dirs.insert(dir.to_path_buf());
    }
    cx.next.insert(dir.to_path_buf(), listing);
    // One event per walked folder: the audio files found so far (the total
    // is not known until the walk ends).
    progress(ScanProgress {
        phase: ScanPhase::Discovering,
        done: cx.out.audio.len(),
        total: cx.out.audio.len(),
    });
    Ok(())
}
