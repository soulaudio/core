//! The library walk: every folder is listed on every scan, and each file's
//! stamp comes from its listing (no extra `stat`). A warm rescan stays cheap
//! because what follows the walk is gated by those stamps (tag reads, side-file
//! header reads) and the cover choice is made from the walk itself.
//!
//! Folder-mtime gating (reusing an unchanged artwork folder's listing) was
//! tried and dropped: it measured slower on a warm walk (+21% on the real
//! library) and served stale stamps after an in-place rewrite, which does not
//! change a folder's mtime on NTFS.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{FileStamp, ScanPhase, ScanProgress, Skips, is_supported, stamp_of};

/// Last-resort recursion guard against a pathological tree.
const MAX_DEPTH: usize = 64;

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

/// The walk's state and result.
#[derive(Default)]
pub(crate) struct WalkCtx {
    pub(crate) out: Walked,
    pub(crate) skips: Skips,
    pub(crate) visited: HashSet<PathBuf>,
    /// `read_dir` calls.
    pub(crate) dirs_listed: usize,
}

/// Skip dotfiles / dot-dirs (macOS `._*` AppleDouble sidecars, `.DS_Store`, …).
fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'))
}

/// Recursively collect files under `dir`, sorted for deterministic ids.
/// Robust like the desktop service scan: symlink cycles terminate (canonical
/// visited-set), an unreadable subdir is skipped with a warning, and only the
/// root's own failure propagates. One [`Discovering`](ScanPhase::Discovering)
/// event per listed folder.
pub(crate) fn walk(
    dir: &Path,
    cx: &mut WalkCtx,
    depth: usize,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ScanProgress),
) -> std::io::Result<()> {
    // A cancelled scan stops descending immediately. The resulting partial walk
    // is safe: the caller discards the whole scan on its post-walk cancel check,
    // so nothing partial is ever diffed into a commit.
    if cancel.load(Ordering::Relaxed)
        || depth >= MAX_DEPTH
        || !cx.visited.insert(std::fs::canonicalize(dir)?)
    {
        return Ok(());
    }
    let listing = std::fs::read_dir(dir)?;
    cx.dirs_listed += 1;
    let mut entries: Vec<std::fs::DirEntry> = listing.filter_map(Result::ok).collect();
    entries.sort_by_cached_key(std::fs::DirEntry::path);
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let path = entry.path();
        if is_hidden(&path) {
            continue;
        }
        // The listing's metadata, except through a symlink (followed: a
        // symlinked file is stamped, and sized, by its target).
        let meta = match entry.file_type() {
            Ok(t) if t.is_symlink() => std::fs::metadata(&path),
            _ => entry.metadata(),
        };
        let meta = match meta {
            Ok(m) => m,
            Err(_) => {
                if is_supported(&path) {
                    cx.out.unreadable.insert(path);
                }
                continue;
            }
        };
        if meta.is_dir() {
            if let Err(e) = walk(&path, cx, depth + 1, cancel, progress) {
                eprintln!("import: skipping unreadable dir {path:?}: {e}");
            }
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if soul_audio_tags::side::is_audio_name(name) {
            cx.out.audio_dirs.insert(dir.to_path_buf());
        }
        if is_supported(&path) {
            cx.out.audio.push((path, stamp_of(&meta)));
        } else if soul_audio_tags::side::is_audio_name(name) {
            // Not imported — tell the caller why, so the app can say so rather
            // than leaving the user to wonder where their files went.
            cx.skips.record(&path);
        } else if !soul_audio_tags::side::is_junk(name) {
            cx.out.side.push((path, stamp_of(&meta)));
        }
    }
    // One event per listed folder: the audio files found so far (the total
    // is not known until the walk ends).
    progress(ScanProgress {
        phase: ScanPhase::Discovering,
        done: cx.out.audio.len(),
        total: cx.out.audio.len(),
    });
    Ok(())
}
