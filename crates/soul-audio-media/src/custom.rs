//! The on-disk custom-cover store: user-uploaded artwork for an ARTIST or an ALBUM that
//! overrides derived/generated art. Direct PORT of the app's `app/src/covers.rs` `CoverStore`
//! (see `git -C D:/dev/soulaudio/ng-mainmerge show origin/main:app/src/covers.rs`), minus its
//! legacy-adoption layer.
//!
//! Adaptation from the app source: the app is single-source, so it keys an album cover by its
//! bare `.soulidx` v9 album uid (plus a pre-uid path-identity fallback for an ephemeral source,
//! and a title-keyed fallback for pre-v9 data -- its `AlbumIdentity` enum). Core is
//! **multi-source**: a bare `album_uid` is not unique across sources, so an album here is keyed
//! by the COMPOUND `(source_uid, album_uid)` pair, taken directly as two params (no identity
//! enum, no path/title fallback -- those only existed to support pre-uid/pre-identity data,
//! which core has none of). An artist stays keyed by its name, slugified, exactly as the app.
//!
//! Deferred (YAGNI for Phase 1, a Phase-2 follow-up once the legacy-adoption rewire lands in
//! core): the app's `AlbumIdentity` path/title fallbacks, `adopt_identity_covers`,
//! `LegacyCoverAdoption`, the `legacy-albumid`/`legacy-title-keyed` backup dirs and their
//! `adopted.tsv` ledgers, and `rekey_album_cover`/`copy_album_cover`/`reattach_by_path` (the
//! identity-reset re-attach machinery, itself downstream of the fallback/legacy layer). None of
//! that applies without the pre-uid/pre-identity data it exists to migrate.
//!
//! Layout:
//! ```text
//! <root>/
//!   artist-<slug>.<ext>                       (a custom artist avatar)
//!   album-<source_uid:016x>-<album_uid:08x>.<ext>  (a custom album cover, keyed by uid pair)
//!   index.tsv                                 (stem<TAB>ext, the persisted entry list)
//! ```
//!
//! The file STEM is the identity, so a cover survives a library rescan (which re-mints volatile
//! track ids but not the stable album uid). `index.tsv` is this store's persistence mechanism:
//! [`CustomStore::open`] loads it (tolerating a malformed line -- one with no tab -- by skipping
//! it) and every mutation (`set_*`/`clear_*`) rewrites it from the in-memory entry map, so a
//! `clear` is reflected on the next `open` too (unlike the app's append-only ledger, which never
//! needed removal semantics).
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::request::AlbumKey;

/// Accepted custom-cover image extensions, lowercased and without the dot.
pub const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// Maximum accepted custom-cover source file size: 16 MiB.
pub const COVER_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The persisted entry list: `stem<TAB>ext` per line, one per stored cover. The source of truth
/// for [`CustomStore::open`] (not a directory scan): a line names a stem whose file is
/// `<root>/<stem>.<ext>`.
const INDEX_FILE: &str = "index.tsv";

/// The extension of an in-flight copy. A copy is written as `<name>.partial` and renamed into
/// place only when complete, so the destination never exists truncated; a leftover from a crash
/// mid-copy is orphaned (never referenced by `index.tsv`, since that is rewritten only after a
/// successful copy) and is swept on the next [`CustomStore::open`].
const PARTIAL_EXT: &str = "partial";

/// The on-disk custom-art store rooted at a caller-supplied directory (the app's config dir,
/// passed in via `MediaConfig` rather than resolved here -- see the module doc).
pub struct CustomStore {
    root: PathBuf,
    /// Every stored cover's stem mapped to its full file path (with extension), loaded from
    /// `index.tsv` and kept in sync with it on every mutation.
    known: HashMap<String, PathBuf>,
}

/// Slugify `name` for use in a cover file stem: lowercase, every non-ascii-alphanumeric char
/// becomes `-`, consecutive `-` collapse, and leading/trailing `-` are trimmed. Two names that
/// slugify the same share a stem (an accepted collision risk, as in the app).
fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// The file stem an artist's avatar is stored under.
fn artist_stem(name: &str) -> String {
    format!("artist-{}", slug(name))
}

/// The file stem an album's cover is stored under.
///
/// NOTE (provisional): the `Uid` prefix and the `Path` encoding are finalized to
/// the app's on-disk scheme (`albumuid-…` / `albumid-<fnv1a64>`) in Task 6. This
/// task only reshapes the key TYPE; the bytes-on-disk scheme change is Task 6.
fn album_stem(key: &AlbumKey) -> String {
    match key {
        AlbumKey::Uid {
            source_uid,
            album_uid,
        } => format!("album-{source_uid:016x}-{album_uid:08x}"),
        AlbumKey::Path(k) => format!("albumpath-{}", slug(k)),
    }
}

/// Copy `src` to `dst` crash-safely: into `<dst>.partial` first, then renamed over `dst`, so
/// `dst` only ever exists complete. The partial file is removed on failure.
fn copy_into_place(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut partial = dst.as_os_str().to_owned();
    partial.push(".");
    partial.push(PARTIAL_EXT);
    let partial = PathBuf::from(partial);
    let res = fs::copy(src, &partial).and_then(|_| fs::rename(&partial, dst));
    if res.is_err() {
        let _ = fs::remove_file(&partial);
    }
    res
}

/// Remove every file in `dir` whose stem is exactly `stem` (best-effort; ignores I/O errors).
/// Clearing a cover removes every extension it was ever saved under.
fn remove_by_stem(dir: &Path, stem: &str) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_stem().and_then(|s| s.to_str()) == Some(stem) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Remove every file in `dir` whose stem is `stem`, except `keep` (the cover just written).
/// Best-effort, like [`remove_by_stem`].
fn remove_by_stem_except(dir: &Path, stem: &str, keep: &Path) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path != keep && path.is_file() && path.file_stem().and_then(|s| s.to_str()) == Some(stem)
        {
            let _ = fs::remove_file(&path);
        }
    }
}

/// The persisted `(stem, ext)` pairs in [`INDEX_FILE`], resolved to full paths under `root`.
/// A malformed line (no tab) is skipped; empty/unreadable yields an empty map (nothing has a
/// custom cover yet).
fn load_index(root: &Path) -> HashMap<String, PathBuf> {
    fs::read_to_string(root.join(INDEX_FILE))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(stem, ext)| (stem.to_string(), root.join(format!("{stem}.{ext}"))))
        .collect()
}

/// Rewrite [`INDEX_FILE`] from `known` in full (not an append): this is what gives `clear_*`
/// correct removal semantics, unlike the app's append-only ledger (which never needed to drop a
/// line). Crash-safe like [`copy_into_place`]: written to `<INDEX_FILE>.partial` first, then
/// renamed over `index.tsv`, so a crash mid-write never truncates the previous file. Best-effort;
/// a failed write/rename just leaves the previous `index.tsv` in place, and `known` (kept correct
/// in memory) still drives this process's own lookups.
fn write_index(root: &Path, known: &HashMap<String, PathBuf>) {
    let mut out = String::new();
    for (stem, path) in known {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            out.push_str(stem);
            out.push('\t');
            out.push_str(ext);
            out.push('\n');
        }
    }
    let dst = root.join(INDEX_FILE);
    let mut partial = dst.as_os_str().to_owned();
    partial.push(".");
    partial.push(PARTIAL_EXT);
    let partial = PathBuf::from(partial);
    let res = fs::write(&partial, out).and_then(|_| fs::rename(&partial, &dst));
    if res.is_err() {
        let _ = fs::remove_file(&partial);
    }
}

/// Remove any leftover `<name>.partial` file in `dir` (a crash mid-copy; never referenced by
/// `index.tsv`, since that is only rewritten after a successful copy). Best-effort.
fn sweep_partials(dir: &Path) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == PARTIAL_EXT) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// `src`'s lowercased extension, iff it is one of [`COVER_EXTS`].
fn accepted_ext(src: &Path) -> Option<String> {
    let ext = src.extension()?.to_str()?.to_lowercase();
    COVER_EXTS.contains(&ext.as_str()).then_some(ext)
}

impl CustomStore {
    /// Open the store rooted at `root` (created if missing): load `index.tsv`'s entries and
    /// sweep any orphaned `.partial` leftover from a crashed copy. Best-effort and never panics;
    /// a missing/unreadable `root` just yields an empty store.
    pub fn open(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        sweep_partials(&root);
        let known = load_index(&root);
        Self { root, known }
    }

    /// Validate `src` (an accepted image extension, lowercased, a real file at most
    /// [`COVER_MAX_BYTES`]) and copy it into the store as `<stem>.<ext>` (crash-safely). Only
    /// once the new file is in place is any other `<stem>.*` removed, so a failed copy never
    /// costs the previous cover. Returns `true` iff applied; never panics. Shared by
    /// [`set_artist`](Self::set_artist)/[`set_album`](Self::set_album).
    fn set_cover(&mut self, stem: String, src: &Path) -> bool {
        let Some(ext) = accepted_ext(src) else {
            return false;
        };
        let Ok(metadata) = fs::metadata(src) else {
            return false;
        };
        if !metadata.is_file() || metadata.len() > COVER_MAX_BYTES {
            return false;
        }
        if fs::create_dir_all(&self.root).is_err() {
            return false;
        }
        let dst = self.root.join(format!("{stem}.{ext}"));
        if copy_into_place(src, &dst).is_err() {
            return false;
        }
        remove_by_stem_except(&self.root, &stem, &dst);
        self.known.insert(stem, dst);
        write_index(&self.root, &self.known);
        true
    }

    /// Set artist `name`'s custom avatar from the image file `src`. Returns `true` iff applied.
    pub fn set_artist(&mut self, name: &str, src: &Path) -> bool {
        self.set_cover(artist_stem(name), src)
    }

    /// Set the album identified by `key`'s custom cover from the image file
    /// `src`. Returns `true` iff applied.
    pub fn set_album(&mut self, key: &AlbumKey, src: &Path) -> bool {
        self.set_cover(album_stem(key), src)
    }

    /// The absolute path to the stored cover for `stem`, if one was recorded. A single map
    /// lookup with no filesystem stat (the `known` map is maintained authoritatively by every
    /// mutation), matching the app's `cover_path`.
    fn cover_path(&self, stem: &str) -> Option<PathBuf> {
        self.known.get(stem).cloned()
    }

    /// Artist `name`'s custom avatar path, or `None` if unset.
    pub fn artist_path(&self, name: &str) -> Option<PathBuf> {
        self.cover_path(&artist_stem(name))
    }

    /// The album identified by `key`'s custom cover path, or `None` if unset.
    pub fn album_path(&self, key: &AlbumKey) -> Option<PathBuf> {
        self.cover_path(&album_stem(key))
    }

    /// Delete the stored cover for `stem` (best-effort) and forget it.
    fn clear_cover(&mut self, stem: &str) {
        remove_by_stem(&self.root, stem);
        if self.known.remove(stem).is_some() {
            write_index(&self.root, &self.known);
        }
    }

    /// Clear artist `name`'s custom avatar.
    pub fn clear_artist(&mut self, name: &str) {
        self.clear_cover(&artist_stem(name));
    }

    /// Clear the album identified by `key`'s custom cover.
    pub fn clear_album(&mut self, key: &AlbumKey) {
        self.clear_cover(&album_stem(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small but valid cover source: a real file with a `COVER_EXTS` extension, well under
    /// [`COVER_MAX_BYTES`].
    fn write_src(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, b"not a real image, just bytes under the cap").unwrap();
        path
    }

    #[test]
    fn set_album_then_path_resolves_to_an_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());

        assert!(
            store
                .album_path(&AlbumKey::Uid {
                    source_uid: 1,
                    album_uid: 5
                })
                .is_none(),
            "nothing set yet"
        );
        let src = write_src(src_dir.path(), "src.jpg");
        assert!(
            store.set_album(
                &AlbumKey::Uid {
                    source_uid: 1,
                    album_uid: 5
                },
                &src
            ),
            "a valid jpg applies"
        );

        let path = store
            .album_path(&AlbumKey::Uid {
                source_uid: 1,
                album_uid: 5,
            })
            .expect("album cover path resolves");
        assert!(path.exists(), "the stored file exists under the store root");
        assert!(path.starts_with(root.path()));
    }

    #[test]
    fn clear_album_removes_it() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());
        let src = write_src(src_dir.path(), "src.jpg");
        assert!(store.set_album(
            &AlbumKey::Uid {
                source_uid: 1,
                album_uid: 5
            },
            &src
        ));

        store.clear_album(&AlbumKey::Uid {
            source_uid: 1,
            album_uid: 5,
        });

        assert!(
            store
                .album_path(&AlbumKey::Uid {
                    source_uid: 1,
                    album_uid: 5
                })
                .is_none(),
            "cleared"
        );
    }

    #[test]
    fn a_set_album_cover_survives_a_reload() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        {
            let mut store = CustomStore::open(root.path().to_path_buf());
            let src = write_src(src_dir.path(), "src.jpg");
            assert!(store.set_album(
                &AlbumKey::Uid {
                    source_uid: 1,
                    album_uid: 5
                },
                &src
            ));
        } // store dropped

        let reloaded = CustomStore::open(root.path().to_path_buf());
        let path = reloaded
            .album_path(&AlbumKey::Uid {
                source_uid: 1,
                album_uid: 5,
            })
            .expect("index.tsv was persisted and reloaded");
        assert!(path.exists());
    }

    #[test]
    fn two_sources_same_album_uid_do_not_collide() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());
        let a = write_src(src_dir.path(), "a.jpg");
        let b = write_src(src_dir.path(), "b.png");

        assert!(store.set_album(
            &AlbumKey::Uid {
                source_uid: 1,
                album_uid: 5
            },
            &a
        ));
        assert!(store.set_album(
            &AlbumKey::Uid {
                source_uid: 2,
                album_uid: 5
            },
            &b
        ));

        let path_a = store
            .album_path(&AlbumKey::Uid {
                source_uid: 1,
                album_uid: 5,
            })
            .expect("source 1's album 5");
        let path_b = store
            .album_path(&AlbumKey::Uid {
                source_uid: 2,
                album_uid: 5,
            })
            .expect("source 2's album 5");
        assert_ne!(
            path_a, path_b,
            "distinct sources' same album uid don't collide"
        );
        assert!(path_a.exists());
        assert!(path_b.exists());
    }

    #[test]
    fn set_artist_then_path_resolves_and_clear_removes_it() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());

        assert!(store.artist_path("Broke For Free").is_none());
        let src = write_src(src_dir.path(), "avatar.png");
        assert!(store.set_artist("Broke For Free", &src));

        let path = store
            .artist_path("Broke For Free")
            .expect("artist cover path resolves");
        assert!(path.exists());

        store.clear_artist("Broke For Free");
        assert!(store.artist_path("Broke For Free").is_none());
        assert!(!path.exists(), "the file is deleted too");
    }

    #[test]
    fn rejects_a_non_image_extension_and_leaves_no_cover() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());
        let src = write_src(src_dir.path(), "notes.txt");

        assert!(
            !store.set_album(
                &AlbumKey::Uid {
                    source_uid: 1,
                    album_uid: 5
                },
                &src
            ),
            "wrong extension is refused"
        );
        assert!(
            store
                .album_path(&AlbumKey::Uid {
                    source_uid: 1,
                    album_uid: 5
                })
                .is_none()
        );
    }
}
