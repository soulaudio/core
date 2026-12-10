//! The on-disk custom-cover store: user-uploaded artwork for an ARTIST or an ALBUM that
//! overrides derived/generated art. Direct PORT of the app's `app/src/covers.rs` `CoverStore`
//! (see `git -C D:/dev/soulaudio/ng-mainmerge show origin/main:app/src/covers.rs`), minus its
//! legacy-adoption layer, and BYTE-FOR-BYTE compatible with its on-disk filename scheme.
//!
//! Adaptation from the app source: the app is single-source, so its `AlbumIdentity` enum keys an
//! album cover by its bare `.soulidx` v9 album uid, with a pre-uid path-identity fallback for an
//! ephemeral source and a (now-retired) title-keyed fallback for pre-v9 data. Core is
//! **multi-source**: a bare `album_uid` is not unique across sources, so [`AlbumKey::Uid`] keys
//! an album by the COMPOUND `(source_uid, album_uid)` pair instead of the app's bare uid;
//! [`AlbumKey::Path`] keeps the app's pre-uid path-identity fallback (same `albumid-<fnv1a64>`
//! stem) for an ephemeral source. Core never produces the app's legacy `album-<slug>` title stem
//! -- a truly-legacy title file is re-linked app-side (not here). An artist stays keyed by its
//! name, slugified, exactly as the app.
//!
//! The identity-move half of the app's re-attach machinery is exposed as
//! [`CustomStore::rekey_album`]/[`rekey_artist`](CustomStore::rekey_artist) (an
//! in-dir rename, the core equivalent of the app's `rekey_album_cover`) and
//! [`copy_album`](CustomStore::copy_album)/[`copy_artist`](CustomStore::copy_artist)
//! (a crash-safe copy, the app's `copy_album_cover`) -- both NEVER overwriting an
//! occupied destination. Both also NORMALIZE the destination's extension to lowercase
//! (via `accepted_ext`, not the source's raw extension), so an in-place app cover named
//! e.g. `cover.JPG` is given a `.jpg` destination on rekey/copy.
//!
//! Still deferred (YAGNI for Phase 1, once the legacy-adoption rewire lands in
//! core): the app's `adopt_identity_covers`, `LegacyCoverAdoption`, the
//! `legacy-albumid`/`legacy-title-keyed` backup dirs and their `adopted.tsv`
//! ledgers, and `reattach_by_path` (the identity-reset re-attach machinery,
//! itself downstream of the fallback/legacy layer). None of that applies without
//! the pre-uid/pre-identity data it exists to migrate.
//!
//! Layout:
//! ```text
//! <root>/
//!   artist-<slug>.<ext>                            (a custom artist avatar)
//!   albumuid-<source_uid:016x>-<album_uid:08x>.<ext>  (a custom album cover, keyed by uid pair)
//!   albumid-<fnv1a64(path_key):016x>.<ext>          (a custom album cover, keyed by path identity)
//! ```
//!
//! The file STEM is the identity, so a cover survives a library rescan (which re-mints volatile
//! track ids but not the stable album uid). There is no index: [`CustomStore::open`] loads the
//! store by SCANNING `<root>` for `<stem>.<ext>` files whose extension is a [`COVER_EXTS`] member
//! (newest mtime wins a duplicate stem), so an existing app-written cover is recognized IN PLACE
//! with zero migration. The scan ignores a stray legacy `index.tsv` and any subdirectory (incl.
//! the app's `legacy-*` backup dirs) -- it never recurses. Every mutation (`set_*`/`clear_*`)
//! writes/deletes the file directly; the file on disk IS the persistence, so a `clear` or a
//! crash-interrupted `set` is correctly reflected on the next `open` too.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::request::AlbumKey;

/// Accepted custom-cover image extensions, lowercased and without the dot.
pub const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// Maximum accepted custom-cover source file size: 16 MiB.
pub const COVER_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// A stray legacy index.tsv, skipped by the directory scan (core no longer reads or writes it).
const INDEX_FILE: &str = "index.tsv";

/// The extension of an in-flight copy. A copy is written as `<name>.partial` and renamed into
/// place only when complete, so the destination never exists truncated; a leftover from a crash
/// mid-copy is orphaned (the directory scan skips any `.partial` file) and is swept on the next
/// [`CustomStore::open`].
const PARTIAL_EXT: &str = "partial";

/// The on-disk custom-art store rooted at a caller-supplied directory (the app's config dir,
/// passed in via `MediaConfig` rather than resolved here -- see the module doc).
pub struct CustomStore {
    root: PathBuf,
    /// Every stored cover's stem mapped to its full file path (with extension), loaded by
    /// [`load`]'s directory scan at [`CustomStore::open`] and kept in sync in memory by every
    /// mutation (the file on disk is the actual persistence, not this map).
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

/// The file stem an artist's avatar is stored under. An ASCII-alphanumeric name
/// keeps its readable `slug`, so avatars written by earlier versions are still
/// found in place. A name with NO ASCII alphanumerics (CJK, Cyrillic, Greek,
/// Arabic, or punctuation-only like `!!!`) slugs to the empty string, which
/// would collapse EVERY such artist onto one shared `artist-` file: a later
/// `set_artist` would delete the earlier artist's avatar and `artist_path`
/// would return the wrong cover. Fall back to a stable hash of the full name so
/// each keeps its own slot (two distinct names never share, for any script).
fn artist_stem(name: &str) -> String {
    let s = slug(name);
    if s.is_empty() {
        format!("artist-{:016x}", fnv1a64(name))
    } else {
        format!("artist-{s}")
    }
}

/// FNV-1a 64-bit hash of `s`, byte-identical to the app's `album_identity_key`
/// hashing so a path-identity cover written by the app is recognized in place.
/// Spec-fixed constants: offset basis `0xcbf29ce484222325`, prime `0x100000001b3`.
fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The file stem an album's cover is stored under — byte-for-byte the app's
/// scheme so existing covers are recognized IN PLACE (no re-link). A uid pair
/// is fixed-width hex (injective across sources); an ephemeral path identity is
/// the FNV-1a64 of the app-supplied key. Core no longer uses the bare `album-`
/// prefix, so it never collides with the app's legacy `album-<slug>` title files.
fn album_stem(key: &AlbumKey) -> String {
    match key {
        AlbumKey::Uid {
            source_uid,
            album_uid,
        } => format!("albumuid-{source_uid:016x}-{album_uid:08x}"),
        AlbumKey::Path(k) => format!("albumid-{:016x}", fnv1a64(k)),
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

/// Load the store by SCANNING `root` (not an index): map each `<stem>.<ext>`
/// cover file to its path. Skips a stray `index.tsv`, in-flight `*.partial`
/// copies, and — because it never recurses — the app's `legacy-*` backup subdirs
/// (directories, not files). Newest mtime wins a duplicate stem. This reads the
/// app's existing `albumuid-*` / `albumid-*` / `artist-*` files directly and
/// drops the Phase-1 `stem<TAB>ext` index (which conflicted with the app's own
/// `index.tsv` format).
fn load(root: &Path) -> HashMap<String, PathBuf> {
    use std::time::SystemTime;
    let mut known: HashMap<String, PathBuf> = HashMap::new();
    let mut best: HashMap<String, SystemTime> = HashMap::new();
    let Ok(read) = fs::read_dir(root) else {
        return known;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue; // directories (incl. legacy-* backups) are skipped
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == INDEX_FILE {
            continue; // a stray legacy index.tsv is not a cover
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext == PARTIAL_EXT {
            continue; // an in-flight copy, swept separately
        }
        if !COVER_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best.get(stem).is_none_or(|&prev| mtime >= prev) {
            best.insert(stem.to_string(), mtime);
            known.insert(stem.to_string(), path);
        }
    }
    known
}

/// Remove any leftover `<name>.partial` file in `dir` (an orphan from a crash mid-copy or
/// mid-`set_cover`; the destination it was headed for never existed, so there is nothing else
/// to reconcile). Best-effort.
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
    /// Open the store rooted at `root` (created if missing): SCAN its entries and sweep any
    /// orphaned `.partial` leftover from a crashed copy. Best-effort and never panics; a
    /// missing/unreadable `root` just yields an empty store.
    pub fn open(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        sweep_partials(&root);
        let known = load(&root);
        Self { root, known }
    }

    /// A store with NO custom art and no backing directory: `album_path` / `artist_path` always
    /// return `None`. The no-lock stand-in a non-`Custom` decode job hands to `retrieve` (which
    /// never consults the custom store for those requests), so non-custom decodes don't serialize
    /// on the shared custom mutex. See `MediaStore::schedule`.
    #[must_use]
    pub(crate) fn empty() -> Self {
        Self {
            root: PathBuf::new(),
            known: HashMap::new(),
        }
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
        self.known.remove(stem);
    }

    /// Clear artist `name`'s custom avatar.
    pub fn clear_artist(&mut self, name: &str) {
        self.clear_cover(&artist_stem(name));
    }

    /// Clear the album identified by `key`'s custom cover.
    pub fn clear_album(&mut self, key: &AlbumKey) {
        self.clear_cover(&album_stem(key));
    }

    /// In-dir RENAME of the cover stored under `old_stem` to `new_stem`. Returns
    /// `Ok(false)` if nothing is stored under `old_stem` or a cover already
    /// exists under `new_stem` (NEVER overwrites). Updates `known`.
    fn rekey(&mut self, old_stem: &str, new_stem: &str) -> std::io::Result<bool> {
        if old_stem == new_stem {
            return Ok(false);
        }
        let Some(src) = self.known.get(old_stem).cloned() else {
            return Ok(false);
        };
        if self.known.contains_key(new_stem) {
            return Ok(false);
        }
        // Lowercased via `accepted_ext` (not the raw `src.extension()`), so an
        // uppercase in-place extension (an app-written file, not one of ours)
        // never carries an uppercase extension forward through a rekey.
        let ext = accepted_ext(&src).unwrap_or_else(|| "jpg".to_string());
        let dst = self.root.join(format!("{new_stem}.{ext}"));
        if dst.exists() {
            return Ok(false);
        }
        fs::rename(&src, &dst)?;
        self.known.remove(old_stem);
        remove_by_stem(&self.root, old_stem); // sweep any other-ext leftovers of the old stem
        self.known.insert(new_stem.to_string(), dst);
        Ok(true)
    }

    /// Crash-safe COPY of the cover under `old_stem` to `new_stem` (via
    /// `<new>.partial` then rename). Returns `Ok(false)` on an absent source or
    /// an occupied destination (NEVER overwrites). Leaves the source in place.
    fn copy(&mut self, old_stem: &str, new_stem: &str) -> std::io::Result<bool> {
        if old_stem == new_stem {
            return Ok(false);
        }
        let Some(src) = self.known.get(old_stem).cloned() else {
            return Ok(false);
        };
        if self.known.contains_key(new_stem) {
            return Ok(false);
        }
        // Lowercased via `accepted_ext`, same reasoning as `rekey`.
        let ext = accepted_ext(&src).unwrap_or_else(|| "jpg".to_string());
        let dst = self.root.join(format!("{new_stem}.{ext}"));
        if dst.exists() {
            return Ok(false);
        }
        copy_into_place(&src, &dst)?;
        self.known.insert(new_stem.to_string(), dst);
        Ok(true)
    }

    /// Rename an album cover from `old` to `new` (e.g. a re-bake uid renumber).
    pub fn rekey_album(&mut self, old: &AlbumKey, new: &AlbumKey) -> std::io::Result<bool> {
        self.rekey(&album_stem(old), &album_stem(new))
    }

    /// Rename an artist cover from `old` to `new`.
    pub fn rekey_artist(&mut self, old: &str, new: &str) -> std::io::Result<bool> {
        self.rekey(&artist_stem(old), &artist_stem(new))
    }

    /// Copy an album cover from `old` to `new` (organize-Copy).
    pub fn copy_album(&mut self, old: &AlbumKey, new: &AlbumKey) -> std::io::Result<bool> {
        self.copy(&album_stem(old), &album_stem(new))
    }

    /// Copy an artist cover from `old` to `new`.
    pub fn copy_artist(&mut self, old: &str, new: &str) -> std::io::Result<bool> {
        self.copy(&artist_stem(old), &artist_stem(new))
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
    fn distinct_non_ascii_artists_do_not_share_one_avatar_slot() {
        // REGRESSION: a name with no ASCII alphanumerics slugged to "" (stem
        // "artist-"), so every CJK / Cyrillic / punctuation-only artist shared a
        // single file: setting the second DELETED the first and `artist_path`
        // returned the wrong cover. Each distinct name must keep its own slot.
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());

        let sakamoto = "坂本龍一";
        let hisaishi = "久石譲";
        assert_ne!(
            artist_stem(sakamoto),
            artist_stem(hisaishi),
            "two non-ASCII names must not collapse to the same stem"
        );
        assert_ne!(
            artist_stem(sakamoto),
            "artist-",
            "a non-ASCII name no longer degenerates to the bare `artist-` stem"
        );

        let src_a = write_src(src_dir.path(), "a.jpg");
        let src_b = write_src(src_dir.path(), "b.png");
        assert!(store.set_artist(sakamoto, &src_a));
        assert!(store.set_artist(hisaishi, &src_b));

        let pa = store
            .artist_path(sakamoto)
            .expect("first artist kept its avatar");
        let pb = store
            .artist_path(hisaishi)
            .expect("second artist has its own avatar");
        assert_ne!(pa, pb, "the two artists resolve to different files");
        assert!(pa.exists(), "setting the second did NOT delete the first");
        assert!(pb.exists());

        // Clearing one leaves the other intact.
        store.clear_artist(hisaishi);
        assert!(store.artist_path(hisaishi).is_none());
        assert!(
            store.artist_path(sakamoto).is_some_and(|p| p.exists()),
            "clearing one non-ASCII artist must not clear the other"
        );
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
            .expect("the scan finds the on-disk cover on reload");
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

    #[test]
    fn recognizes_an_app_written_cover_in_place_without_an_index() {
        let root = tempfile::tempdir().unwrap();
        // Simulate the app's on-disk layout: a uid cover and a path-identity cover
        // written directly, with NO index.tsv present.
        let uid = AlbumKey::Uid {
            source_uid: 0xABCD_0000_0000_0001,
            album_uid: 42,
        };
        let uid_stem = format!("albumuid-{:016x}-{:08x}", 0xABCD_0000_0000_0001_u64, 42_u32);
        fs::write(
            root.path().join(format!("{uid_stem}.jpg")),
            b"bytes under the cap",
        )
        .unwrap();

        let path_key = "ephemeral/Artist/Album".to_string();
        let path = AlbumKey::Path(path_key.clone());
        let path_stem = format!("albumid-{:016x}", fnv1a64(&path_key));
        fs::write(
            root.path().join(format!("{path_stem}.png")),
            b"bytes under the cap",
        )
        .unwrap();

        let store = CustomStore::open(root.path().to_path_buf());
        let uid_hit = store
            .album_path(&uid)
            .expect("uid cover recognized in place");
        assert!(uid_hit.exists());
        assert_eq!(uid_hit.file_stem().unwrap().to_str().unwrap(), uid_stem);
        let path_hit = store
            .album_path(&path)
            .expect("path-identity cover recognized in place");
        assert!(path_hit.exists());
        assert_eq!(path_hit.file_stem().unwrap().to_str().unwrap(), path_stem);
    }

    #[test]
    fn rekey_album_moves_the_cover_and_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());
        let old = AlbumKey::Uid {
            source_uid: 1,
            album_uid: 5,
        };
        let new = AlbumKey::Uid {
            source_uid: 1,
            album_uid: 9,
        };
        let src = write_src(src_dir.path(), "a.jpg");
        assert!(store.set_album(&old, &src));

        assert!(store.rekey_album(&old, &new).unwrap(), "a rename applies");
        assert!(store.album_path(&old).is_none(), "the old stem is gone");
        let moved = store.album_path(&new).expect("the new stem resolves");
        assert!(moved.exists());

        // Setting old again then rekeying onto the occupied new must NOT overwrite.
        let src2 = write_src(src_dir.path(), "b.png");
        assert!(store.set_album(&old, &src2));
        assert!(
            !store.rekey_album(&old, &new).unwrap(),
            "never overwrite an occupied new stem"
        );
        assert!(
            store.album_path(&old).is_some(),
            "the old cover is left intact"
        );
        assert!(
            store.album_path(&new).is_some(),
            "the new cover is left intact"
        );
    }

    #[test]
    fn migration_recognizes_all_app_identity_kinds_and_ignores_legacy() {
        let root = tempfile::tempdir().unwrap();

        // (1) app uid cover.
        let uid = AlbumKey::Uid {
            source_uid: 7,
            album_uid: 3,
        };
        fs::write(root.path().join(format!("{}.jpg", album_stem(&uid))), b"u").unwrap();
        // (2) app path-identity cover.
        let path = AlbumKey::Path("ephemeral/key".into());
        fs::write(root.path().join(format!("{}.png", album_stem(&path))), b"p").unwrap();
        // (3) app artist cover.
        fs::write(
            root.path().join(format!("{}.png", artist_stem("Boris"))),
            b"a",
        )
        .unwrap();
        // Residual legacy title-keyed file in the root — core must NOT surface it as
        // any queried identity (its stem is `album-<slug>`, which core never queries).
        fs::write(root.path().join("album-some-old-title.jpg"), b"legacy").unwrap();
        // A legacy backup subdir — must be ignored (the scan never recurses).
        fs::create_dir_all(root.path().join("legacy-title-keyed")).unwrap();
        fs::write(root.path().join("legacy-title-keyed/album-x.jpg"), b"inert").unwrap();
        // A stray app index.tsv — must be ignored.
        fs::write(root.path().join("index.tsv"), b"albumuid-stem\tpath_key\n").unwrap();

        let store = CustomStore::open(root.path().to_path_buf());
        assert!(
            store.album_path(&uid).is_some(),
            "uid cover recognized in place"
        );
        assert!(
            store.album_path(&path).is_some(),
            "path-identity cover recognized in place"
        );
        assert!(
            store.artist_path("Boris").is_some(),
            "artist cover recognized in place"
        );
        // The legacy title file is not returned for any live identity we query.
        assert!(
            store
                .album_path(&AlbumKey::Path("some-old-title".into()))
                .is_none(),
            "a legacy album-<slug> title file is inert, not a path identity"
        );
    }

    /// Scan tolerance: a root that ALSO has a `legacy-albumid/` subdir, a stray
    /// non-cover file, and a malformed/garbage stem file must not error or panic,
    /// and must still recognize a valid pre-placed cover alongside them.
    #[test]
    fn open_tolerates_legacy_subdir_and_stray_and_garbage_files() {
        let root = tempfile::tempdir().unwrap();

        // A legacy-albumid subdir (never recursed into).
        fs::create_dir_all(root.path().join("legacy-albumid")).unwrap();
        fs::write(
            root.path()
                .join("legacy-albumid/albumuid-deadbeefdeadbeef-00000001.jpg"),
            b"inert",
        )
        .unwrap();
        // A stray non-cover file.
        fs::write(root.path().join("notes.txt"), b"not a cover").unwrap();
        // A malformed/garbage stem file sharing the `albumuid-` prefix but not a
        // valid uid-pair stem — still just a file the scan maps by its literal
        // stem, which never collides with a real queried identity.
        fs::write(root.path().join("albumuid-garbage.jpg"), b"garbage").unwrap();

        // A valid pre-placed cover in the SAME root.
        let uid = AlbumKey::Uid {
            source_uid: 9,
            album_uid: 4,
        };
        fs::write(
            root.path().join(format!("{}.jpg", album_stem(&uid))),
            b"valid",
        )
        .unwrap();

        let store = CustomStore::open(root.path().to_path_buf());
        let hit = store
            .album_path(&uid)
            .expect("the valid cover is found despite the legacy/stray/garbage noise");
        assert!(hit.exists());
    }

    /// Permanent reference vectors for the FNV-1a64 hash, pinned to hardcoded
    /// canonical literals (not self-referential against the implementation),
    /// so a byte-exact regression is caught even if the implementation and a
    /// bad test drifted together.
    #[test]
    fn fnv1a64_matches_reference_vectors() {
        assert_eq!(fnv1a64(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64("foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn copy_album_duplicates_and_rekey_absent_is_a_noop() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let mut store = CustomStore::open(root.path().to_path_buf());
        let old = AlbumKey::Uid {
            source_uid: 2,
            album_uid: 1,
        };
        let new = AlbumKey::Uid {
            source_uid: 2,
            album_uid: 2,
        };

        assert!(
            !store.rekey_album(&old, &new).unwrap(),
            "nothing stored -> noop false"
        );

        let src = write_src(src_dir.path(), "a.jpg");
        assert!(store.set_album(&old, &src));
        assert!(store.copy_album(&old, &new).unwrap(), "copy applies");
        assert!(
            store.album_path(&old).is_some(),
            "copy leaves the source cover"
        );
        assert!(
            store.album_path(&new).is_some(),
            "copy creates the destination cover"
        );
    }

    /// Regression for the review finding on the `rekey`/`copy` extension-resolution change:
    /// both now resolve the destination extension via `accepted_ext(&src)` (force-lowercased),
    /// not the raw `src.extension()` (case-preserving). Simulates an app-written cover with an
    /// UPPERCASE extension placed directly in the store root (no `set_album`, which always
    /// lowercases at write time -- an uppercase on-disk extension only arises from an external
    /// writer like the app), then proves `rekey_album` and `copy_album` both normalize it to
    /// lowercase on their destination path. Reverting the production line back to
    /// `src.extension()` makes this test fail.
    #[test]
    fn rekey_normalizes_an_uppercase_extension_to_lowercase() {
        let root = tempfile::tempdir().unwrap();

        let rekey_old = AlbumKey::Uid {
            source_uid: 3,
            album_uid: 11,
        };
        let rekey_new = AlbumKey::Uid {
            source_uid: 3,
            album_uid: 12,
        };
        let copy_old = AlbumKey::Uid {
            source_uid: 3,
            album_uid: 21,
        };
        let copy_new = AlbumKey::Uid {
            source_uid: 3,
            album_uid: 22,
        };

        fs::write(
            root.path().join(format!("{}.JPG", album_stem(&rekey_old))),
            b"app cover",
        )
        .unwrap();
        fs::write(
            root.path().join(format!("{}.JPG", album_stem(&copy_old))),
            b"app cover",
        )
        .unwrap();

        let mut store = CustomStore::open(root.path().to_path_buf());
        let before = store
            .album_path(&rekey_old)
            .expect("the uppercase-ext cover is recognized in place");
        assert_eq!(
            before.extension().and_then(|e| e.to_str()),
            Some("JPG"),
            "sanity: the on-disk file really is uppercase before any rekey/copy"
        );

        assert!(
            store.rekey_album(&rekey_old, &rekey_new).unwrap(),
            "rekey applies"
        );
        let moved = store.album_path(&rekey_new).expect("the new stem resolves");
        assert!(
            moved.to_str().unwrap().ends_with(".jpg"),
            "rekey_album normalizes an uppercase source extension to lowercase \
             via accepted_ext, not src.extension(): {moved:?}"
        );

        assert!(
            store.copy_album(&copy_old, &copy_new).unwrap(),
            "copy applies"
        );
        let copied = store
            .album_path(&copy_new)
            .expect("the copy destination resolves");
        assert!(
            copied.to_str().unwrap().ends_with(".jpg"),
            "copy_album normalizes an uppercase source extension to lowercase \
             via accepted_ext, not src.extension(): {copied:?}"
        );
    }
}
