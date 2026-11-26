//! The move journal: anyone who moves files (our organizer, or a third party)
//! records `old → new` here; the next scan applies it first — exact, so it
//! beats every heuristic — and reports what it could not apply. File:
//! `<root>/.soulidx/moves.journal`, UTF-8 lines `old<TAB>new<LF>`, root-relative,
//! `/`-separated. A missing journal reads as empty, so scanning a read-only
//! library never writes.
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
//! lines; their old paths are no longer known, so they are reported as ignored
//! and otherwise harmless. [`truncate`] removes only the lines the scan saw:
//! entries appended meanwhile survive.

use std::io::{Seek as _, Write as _};
use std::path::{Component, Path, PathBuf};

/// The journal file name inside the index directory.
pub const FILE: &str = "moves.journal";

/// The journal's path under `root`.
#[must_use]
pub fn path(root: &Path) -> PathBuf {
    root.join(crate::INDEX_DIR).join(FILE)
}

fn valid(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains(['\t', '\n', '\r', '\\'])
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Append `moves` (root-relative, `/`-separated) and `fsync`. Nothing is
/// written if any path is invalid.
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
    let p = path(root);
    std::fs::create_dir_all(p.parent().expect("journal has a parent"))?;
    let mut f = std::fs::OpenOptions::new()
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
    f.sync_all()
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
}

fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |p, c| p.join(c))
}

/// Pending moves as absolute paths, plus the [`Mark`] of what was read.
/// Torn and malformed lines are skipped.
pub(crate) fn read(root: &Path) -> (Vec<(PathBuf, PathBuf)>, Mark) {
    let Ok(bytes) = std::fs::read(path(root)) else {
        return (Vec::new(), Mark::default());
    };
    let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let moves = bytes[..whole]
        .split(|&b| b == b'\n')
        .filter_map(|l| std::str::from_utf8(l).ok()?.split_once('\t'))
        .filter(|(o, n)| valid(o) && valid(n))
        .map(|(o, n)| (join(root, o), join(root, n)))
        .collect();
    (
        moves,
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
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(rest)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &p)?;
    }
    Ok(true)
}
