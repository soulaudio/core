//! The move journal: anyone who moves files (our organizer, or a third party)
//! records `old → new` here; the next scan applies it first — exact, so it
//! beats every heuristic — and reports what it could not apply. File:
//! `<root>/.soulidx/moves.journal`, UTF-8 lines `old<TAB>new<LF>`, root-relative,
//! `/`-separated, in the **on-disk case** (entries are matched exactly, never
//! case-folded). A missing journal reads as empty, so scanning a read-only
//! library never writes.
//!
//! **Sequential semantics.** Entries are an operation log, applied in file
//! order like the renames they describe: `a→b` then `b→c` moves what was at
//! `a` to `c`. A swap must therefore go through a free temp path
//! (`x→t`, `y→x`, `t→y`); the naive pair `x→y`, `y→x` reads as "x moves to y,
//! then that file moves back to x" — a no-op that is dropped and reported in
//! `ScanOutcome::journal_ignored` (the audio keys then sort the swap out). An
//! entry whose source is not a track the prior identity knows at that point
//! (already applied by an earlier scan, never indexed) is skipped and
//! reported without disturbing the other entries, so a stale line left by a
//! crash before [`truncate`] never hides a later move of the same file. The
//! paths a journal names are re-read by the scan even when their size and
//! mtime did not change (a same-size swap by rename keeps both stamps).
//!
//! **Locking.** [`record`] and [`truncate`] hold an exclusive lock on the
//! sidecar `moves.journal.lock` (`File::lock`) for their whole run, and the
//! scan's read holds it shared, so concurrent recorders never interleave and a
//! truncate never drops a line appended meanwhile. Third-party writers must
//! take the same lock (exclusive) around every append.
//!
//! **Crash safety.** [`record`] appends whole lines and `fsync`s. A line is
//! valid only once its `LF` is on disk: a torn last line (power loss mid-write)
//! is ignored when reading and cut off before the next append, so it can never
//! fuse with a later entry. Malformed lines are skipped, never fatal.
//!
//! **Truncation contract (for the head).** A scan only *reads* the journal and
//! returns a [`Mark`] in `ScanOutcome::journal_mark`. The head must (1) persist
//! the new `Identity` atomically, then (2) call [`truncate`] with that mark.
//! Truncating first would lose the moves if the identity write then failed.
//! If the process dies between (1) and (2) the next scan re-reads the same
//! lines: those whose source was already applied are reported as ignored and
//! cannot affect later entries (see above). [`truncate`] removes only the
//! lines the scan saw.

use crate::identity::PathPairs;
use std::fs::{File, OpenOptions};
use std::io::{Seek as _, Write as _};
use std::path::{Component, Path, PathBuf};

/// The journal file name inside the index directory.
pub const FILE: &str = "moves.journal";
/// The lock file next to the journal (take it exclusively to append).
pub const LOCK_FILE: &str = "moves.journal.lock";

/// The journal's path under `root`.
#[must_use]
pub fn path(root: &Path) -> PathBuf {
    root.join(crate::INDEX_DIR).join(FILE)
}

fn lock_path(root: &Path) -> PathBuf {
    root.join(crate::INDEX_DIR).join(LOCK_FILE)
}

fn valid(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains(['\t', '\n', '\r', '\\', ':'])
        && rel
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Flush a directory entry (create / rename) to disk where the OS allows it.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// The lock file, locked. `create` makes it (writers); readers skip locking
/// when it does not exist (nothing was ever recorded, nothing to race).
fn lock(root: &Path, exclusive: bool, create: bool) -> std::io::Result<Option<File>> {
    let p = lock_path(root);
    let f = if create {
        std::fs::create_dir_all(p.parent().expect("lock has a parent"))?;
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&p)?
    } else {
        match OpenOptions::new().write(true).open(&p) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            // A read-only library: read without the lock.
            Err(_) => return Ok(None),
        }
    };
    if exclusive {
        f.lock()?;
    } else {
        f.lock_shared()?;
    }
    Ok(Some(f))
}

/// Append `moves` (root-relative, `/`-separated, on-disk case) and `fsync`.
/// Nothing is written if any path is invalid; an empty `moves` is a no-op.
///
/// # Errors
/// An invalid path (`InvalidInput`) or an I/O failure.
pub fn record(root: &Path, moves: &[(&str, &str)]) -> std::io::Result<()> {
    if let Some(bad) = moves.iter().flat_map(|(o, n)| [*o, *n]).find(|r| !valid(r)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("bad journal path {bad:?}"),
        ));
    }
    if moves.is_empty() {
        return Ok(());
    }
    let _guard = lock(root, true, true)?;
    let p = path(root);
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true) // not `append`: Windows refuses `set_len` on append handles
        .open(&p)?;
    // Cut a torn tail so the new lines start on a line boundary.
    let bytes = std::fs::read(&p)?;
    let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    if whole < bytes.len() {
        f.set_len(whole as u64)?;
    }
    f.seek(std::io::SeekFrom::Start(whole as u64))?;
    let mut buf = String::new();
    for (o, n) in moves {
        buf.push_str(o);
        buf.push('\t');
        buf.push_str(n);
        buf.push('\n');
    }
    f.write_all(buf.as_bytes())?;
    f.sync_all()?;
    sync_dir(p.parent().expect("journal has a parent"));
    Ok(())
}

/// Which journal lines a scan saw (the bytes themselves, so [`truncate`] can
/// verify them and leave later appends alone).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    seen: Vec<u8>,
}

impl Mark {
    /// Whether the scan saw no journal lines (nothing to truncate).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
    /// How many lines the scan saw.
    #[must_use]
    pub fn lines(&self) -> usize {
        self.seen.iter().filter(|&&b| b == b'\n').count()
    }
}

fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |p, c| p.join(c))
}

/// Pending moves as absolute paths, plus the [`Mark`] of what was read.
/// A torn last line is skipped silently; complete but unusable lines come back
/// as raw `(old, new)` / `(text, "")` pairs so the scan can report them.
pub(crate) fn read(root: &Path) -> (PathPairs, PathPairs, Mark) {
    let _guard = lock(root, false, false).ok().flatten();
    let Ok(bytes) = std::fs::read(path(root)) else {
        return (Vec::new(), Vec::new(), Mark::default());
    };
    let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let (mut moves, mut bad) = (Vec::new(), Vec::new());
    for line in bytes[..whole]
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
    {
        let text = String::from_utf8_lossy(line);
        match text.split_once('\t') {
            Some((o, n)) if valid(o) && valid(n) => moves.push((join(root, o), join(root, n))),
            Some((o, n)) => bad.push((PathBuf::from(o), PathBuf::from(n))),
            None => bad.push((PathBuf::from(&*text), PathBuf::new())),
        }
    }
    (
        moves,
        bad,
        Mark {
            seen: bytes[..whole].to_vec(),
        },
    )
}

/// Drop the lines `mark` saw, keeping anything appended since. Call it only
/// after the identity the scan produced is persisted (see the module doc).
/// Returns `Ok(false)` when the journal no longer starts with those lines
/// (someone else rewrote it): it is then left untouched.
///
/// # Errors
/// An I/O failure; the journal is then unchanged.
pub fn truncate(root: &Path, mark: &Mark) -> std::io::Result<bool> {
    if mark.seen.is_empty() {
        return Ok(true);
    }
    let p = path(root);
    if !p.exists() {
        return Ok(true);
    }
    let _guard = lock(root, true, true)?;
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e),
    };
    let Some(rest) = bytes.strip_prefix(mark.seen.as_slice()) else {
        return Ok(false);
    };
    if rest.is_empty() {
        std::fs::remove_file(&p)?;
    } else {
        let tmp = p.with_extension("journal.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(rest)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &p)?;
    }
    sync_dir(p.parent().expect("journal has a parent"));
    Ok(true)
}
