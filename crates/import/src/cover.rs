//! Per-album cover-art choice (desktop-only; the `.soulidx` baker never
//! looks at art — it just stores whatever bytes the importer hands it).
//!
//! The candidates are chosen from the walk alone ([`choose_cover`]: the
//! representative track's `has_art` flag and the walked side files with their
//! sizes), so a scan never opens a file or lists a folder for them; the bytes
//! are read only by [`load_first`] (`scan`/`export`), first readable wins.
//!
//! Ported from `soul-player-ng`'s `art` module, with one deliberate deviation
//! for the desktop importer's per-*album* call site (rather than per-*track*):
//! "largest file wins" rather than "smallest wins" (we want the best-looking
//! cover, not the smallest front scan).
//!
//! Resolution order: an embedded picture on a representative track of the
//! album, else the best sidecar image in the album's own folder, else the
//! largest `Front*` scan in an album-local `Scans/` subfolder (the
//! EAC/dBpoweramp full-scan convention, matched case-insensitively), else —
//! when the representative track sits in a disc folder below the album root
//! (`Box/CD1/`) — the same two checks in that track's own folder (per-disc
//! rips often keep `folder.jpg` there), else the best sidecar image in the
//! album folder's immediate parent — but only when that parent is still
//! inside the scanned library root; tracks sitting directly in the library
//! root must never cause a read outside it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use soul_audio_tags::side::{self, Tiebreak};
use soul_audio_tags::{PictureKind, read_owned, read_picture_bytes};

/// Sidecar stems the pre-v9 `legacy` oracle still ranks by (lower-cased,
/// exact match only). Live discovery no longer ranks locally — it delegates
/// stem priority to [`side::best_cover`]'s canonical list, which also
/// matches `"albumart"` (this list doesn't), so this stays test-only.
#[cfg(test)]
const COVER_STEMS: &[&str] = &["cover", "folder", "front", "album", "artwork"];
/// Image extensions we accept as cover art (lower-cased comparison). Still
/// used live, as the narrower extension set the baker has always accepted —
/// `side`'s own image-extension set is broader (adds
/// `tif`/`tiff`/`jxl`/`avif`/`heic`), which isn't this crate's call to widen.
const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// One cover candidate of an album; bytes are read only by
/// [`load_covers`](crate::load_covers).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CoverChoice {
    /// The embedded front picture (else the first picture) of this track.
    Embedded(PathBuf),
    /// This image file.
    File(PathBuf),
}

/// The walked side files by folder: `dir -> [(name, size)]` in walk (sorted)
/// order, plus each folder's `Scans/` subfolder (matched case-insensitively;
/// the first by path when several differ only in case), so a lookup never
/// scans every folder.
#[derive(Debug, Default)]
pub(crate) struct DirFiles {
    files: HashMap<PathBuf, Vec<(String, u64)>>,
    scans: HashMap<PathBuf, PathBuf>,
}

impl DirFiles {
    /// Record one file `name` of `size` bytes in `dir`.
    pub(crate) fn push(&mut self, dir: &Path, name: &str, size: u64) {
        if !self.files.contains_key(dir) {
            self.note_dir(dir);
        }
        self.files
            .entry(dir.to_path_buf())
            .or_default()
            .push((name.to_owned(), size));
    }

    fn note_dir(&mut self, dir: &Path) {
        if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name())
            && name.eq_ignore_ascii_case("scans")
        {
            self.scans
                .entry(parent.to_path_buf())
                .and_modify(|s| {
                    if dir < s.as_path() {
                        *s = dir.to_path_buf();
                    }
                })
                .or_insert_with(|| dir.to_path_buf());
        }
    }
}

impl FromIterator<(PathBuf, Vec<(String, u64)>)> for DirFiles {
    fn from_iter<I: IntoIterator<Item = (PathBuf, Vec<(String, u64)>)>>(iter: I) -> Self {
        let mut out = Self::default();
        for (dir, files) in iter {
            out.note_dir(&dir);
            out.files.entry(dir).or_default().extend(files);
        }
        out
    }
}

/// The best file in `dir` whose lower-cased `(stem, ext)` pass `ok`, chosen
/// by [`side::best_cover`]'s canonical stem-priority rule: the highest
/// cover-stem priority wins outright; on a priority tie, [`Tiebreak::Largest`]
/// decides by size (the best-looking cover, not the smallest front scan),
/// then the name that sorts first upper-cased. Sizes are the walk's stamps,
/// which follow symlinks: a symlinked image is sized by its target. Hidden
/// `.`-prefixed names never qualify.
fn best(files: &DirFiles, dir: &Path, ok: impl Fn(&str, &str) -> bool) -> Option<PathBuf> {
    let candidates: Vec<(&str, u64)> = files
        .files
        .get(dir)?
        .iter()
        .filter_map(|(name, size)| {
            if name.starts_with('.') {
                return None; // macOS `._*` AppleDouble sidecars
            }
            let lower = name.to_ascii_lowercase();
            let (stem, ext) = lower.rsplit_once('.')?;
            ok(stem, ext).then_some((name.as_str(), *size))
        })
        .collect();
    let i = side::best_cover(&candidates, Tiebreak::Largest)?;
    Some(dir.join(candidates[i].0))
}

/// The best cover-named image directly inside `dir`, by [`side::best_cover`]'s
/// canonical stem list — which also recognizes `"albumart"`, not part of this
/// baker's pre-v9 stem set (see `legacy::best_in_dir`).
fn cover_named(files: &DirFiles, dir: &Path) -> Option<PathBuf> {
    best(files, dir, |_, e| COVER_EXTS.contains(&e))
}

/// The largest `Front*` image inside `dir`'s `Scans/` subfolder. Only
/// `front`-stemmed files qualify, so booklet/back/disc scans are never
/// mistaken for the cover.
fn scans_front(files: &DirFiles, dir: &Path) -> Option<PathBuf> {
    let scans = files.scans.get(dir)?;
    best(files, scans, |s, e| {
        s.starts_with("front") && COVER_EXTS.contains(&e)
    })
}

/// An album's cover candidates, best first, one per rule level that has a
/// winner: the embedded picture of `rep_track` (any one track of the album)
/// when it has one, then, in order:
/// 1. the best cover-named image in the album root `album_dir`;
/// 2. the largest `Front*` scan in the album root's `Scans/` folder;
/// 3. when the track sits in a disc folder below the album root (`Box/CD1/`):
///    the best cover-named image in that disc folder, then its `Scans/Front*`;
/// 4. the best cover-named image in the album root's immediate parent — only
///    while that parent is still inside `root`.
///
/// The cover is the first candidate whose bytes can be read ([`load_first`]),
/// so an unreadable embedded picture or a vanished file falls through to the
/// next level, as the scan-time discovery did.
pub(crate) fn choose_cover(
    album_dir: &Path,
    rep_track: &Path,
    rep_has_art: bool,
    root: &Path,
    files: &DirFiles,
) -> Vec<CoverChoice> {
    let track_dir = rep_track.parent().unwrap_or(album_dir);
    let disc = track_dir != album_dir;
    let parent = album_dir.parent().filter(|p| p.starts_with(root));
    let embedded = rep_has_art.then(|| CoverChoice::Embedded(rep_track.to_path_buf()));
    let files = [
        cover_named(files, album_dir),
        scans_front(files, album_dir),
        disc.then(|| cover_named(files, track_dir)).flatten(),
        disc.then(|| scans_front(files, track_dir)).flatten(),
        parent.and_then(|p| cover_named(files, p)),
    ];
    embedded
        .into_iter()
        .chain(files.into_iter().flatten().map(CoverChoice::File))
        .collect()
}

/// The bytes of the first candidate that yields them (`None` when none does).
pub(crate) fn load_first(candidates: &[CoverChoice]) -> Option<Vec<u8>> {
    candidates.iter().find_map(load_cover)
}

/// Read the bytes of a chosen cover. `None` when the read fails — cover art is
/// best-effort and never fails the surrounding scan.
pub(crate) fn load_cover(c: &CoverChoice) -> Option<Vec<u8>> {
    match c {
        CoverChoice::Embedded(track) => embedded_cover(track),
        CoverChoice::File(p) => std::fs::read(p).ok(),
    }
}

/// Read the track's embedded front-cover picture, falling back to the first
/// picture of any kind when none is explicitly tagged as the front cover.
fn embedded_cover(track_path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(track_path).ok()?;
    let mut src = embedded_io_adapters::std::FromStd::new(file);
    let (tags, _facts) = read_owned(&mut src).ok()?;
    let pic = tags
        .pictures
        .iter()
        .find(|p| matches!(p.usage, PictureKind::FrontCover))
        .or_else(|| tags.pictures.first())?;
    let mut src2 = embedded_io_adapters::std::FromStd::new(std::fs::File::open(track_path).ok()?);
    read_picture_bytes(&mut src2, pic).ok()
}

/// The pre-v9 cover discovery (folder listings and file reads at scan time),
/// kept verbatim as the oracle of the differential cover tests.
#[cfg(test)]
pub(crate) mod legacy {
    use std::path::{Path, PathBuf};

    use super::{COVER_EXTS, COVER_STEMS, embedded_cover};

    /// Resolve one cover for an album: the embedded front-cover picture of
    /// `a_track_path` (any one track belonging to the album) if present, else the
    /// first sidecar found, in order:
    /// 1. the best cover-named image in the album root `album_dir`;
    /// 2. the largest `Front*` scan in the album root's `Scans/` folder;
    /// 3. when the track sits in a disc folder below the album root (`Box/CD1/`):
    ///    the best cover-named image in that disc (track) folder, then its
    ///    `Scans/Front*`;
    /// 4. the best cover-named image in the album root's immediate parent — only
    ///    while that parent is still inside `root`.
    ///
    /// `None` when nothing yields one, or a read fails — cover art is best-effort
    /// and never fails the surrounding scan.
    pub(crate) fn find_album_cover(
        album_dir: &Path,
        a_track_path: &Path,
        root: &Path,
    ) -> Option<Vec<u8>> {
        let track_dir = a_track_path.parent().unwrap_or(album_dir);
        embedded_cover(a_track_path).or_else(|| sidecar_cover(album_dir, track_dir, root))
    }

    /// Best sidecar image for an album folder: its own directory first, then an
    /// album-local `Scans/Front*` scan, then the same two checks in `track_dir`
    /// (the representative track's folder) when it differs from `album_dir` (a
    /// `CD1/` disc folder under the album root), then (only if those yield
    /// nothing) the album folder's immediate parent — but only when the parent is
    /// still inside `root`. An album folder sitting directly at `root` (or outside
    /// it) never falls back to a read above the library.
    fn sidecar_cover(album_dir: &Path, track_dir: &Path, root: &Path) -> Option<Vec<u8>> {
        best_in_dir(album_dir)
            .or_else(|| scans_front_cover(album_dir))
            .or_else(|| {
                if track_dir == album_dir {
                    return None;
                }
                best_in_dir(track_dir).or_else(|| scans_front_cover(track_dir))
            })
            .or_else(|| {
                let parent = album_dir.parent()?;
                if parent.starts_with(root) {
                    best_in_dir(parent)
                } else {
                    None
                }
            })
    }

    /// The largest `Front*` image inside an album-local `Scans/` subfolder (matched
    /// case-insensitively, so `Scans`/`scans`/`SCANS` all count). This honors the
    /// full-scan rip convention where the cover lives at `<album>/Scans/Front.jpg`
    /// or `Front-01.jpg`. Only `front`-stemmed files qualify, so booklet/back/disc
    /// scans in the same folder are never mistaken for the cover. A `Scans/` folder
    /// is always album-local, so the parent is never consulted here.
    fn scans_front_cover(album_dir: &Path) -> Option<Vec<u8>> {
        let scans = std::fs::read_dir(album_dir).ok()?.flatten().find_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?;
            (p.is_dir() && name.eq_ignore_ascii_case("scans")).then_some(p)
        })?;
        best_in_dir_matching(&scans, |stem, ext| {
            stem.starts_with("front") && COVER_EXTS.contains(&ext)
        })
    }

    /// The largest cover-named image directly inside `dir`, read to bytes.
    /// `None` if the directory can't be read or holds no recognized sidecar.
    fn best_in_dir(dir: &Path) -> Option<Vec<u8>> {
        best_in_dir_matching(dir, |stem, ext| {
            COVER_STEMS.contains(&stem) && COVER_EXTS.contains(&ext)
        })
    }

    /// The largest image directly inside `dir` whose lower-cased `(stem, ext)` pass
    /// `matches`, read to bytes. `None` if the directory can't be read or nothing
    /// matches. Hidden `.`-prefixed entries (macOS `._*` AppleDouble sidecars) and
    /// subdirectories are skipped.
    fn best_in_dir_matching(dir: &Path, matches: impl Fn(&str, &str) -> bool) -> Option<Vec<u8>> {
        let rd = std::fs::read_dir(dir).ok()?;
        // (size, upper-cased name, name): a size tie breaks to the name that sorts
        // first upper-cased (ASCII), then by bytes — the same rule as `best`, so
        // the choice never depends on the order the filesystem lists entries in.
        // `read_dir` order differs across platforms (Windows vs. Linux), which
        // otherwise made two equal-sized sidecars a coin flip and this parity
        // reference disagree with `best` on one OS but not the other.
        let mut best: Option<(u64, String, String, PathBuf)> = None;
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.') {
                continue; // macOS `._*` AppleDouble sidecars
            }
            let lower = name.to_ascii_lowercase();
            let Some((stem, ext)) = lower.rsplit_once('.') else {
                continue;
            };
            if !matches(stem, ext) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let upper = name.to_ascii_uppercase();
            let wins = best.as_ref().is_none_or(|(b, bu, bn, _)| {
                size > *b || (size == *b && (&upper, &name) < (bu, bn))
            });
            if wins {
                best = Some((size, upper, name, p));
            }
        }
        best.and_then(|(_, _, _, p)| std::fs::read(p).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(entries: &[(&str, &[(&str, u64)])]) -> DirFiles {
        entries
            .iter()
            .map(|(d, fs)| {
                (
                    PathBuf::from(d),
                    fs.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect(),
                )
            })
            .collect()
    }
    fn file(p: &str) -> Option<CoverChoice> {
        Some(CoverChoice::File(PathBuf::from(p)))
    }
    fn choose(
        album: &str,
        track: &str,
        art: bool,
        root: &str,
        f: &DirFiles,
    ) -> Option<CoverChoice> {
        choose_cover(Path::new(album), Path::new(track), art, Path::new(root), f)
            .into_iter()
            .next()
    }

    #[test]
    fn embedded_wins() {
        let f = files(&[("r/A", &[("cover.jpg", 9)])]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", true, "r", &f),
            Some(CoverChoice::Embedded(PathBuf::from("r/A/1.flac")))
        );
    }

    #[test]
    fn own_folder_beats_parent_and_largest_wins() {
        let f = files(&[
            ("r", &[("folder.jpg", 10)]),
            (
                "r/A",
                &[("front.jpg", 100), ("cover.jpg", 500), ("artwork.png", 50)],
            ),
        ]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/cover.jpg")
        );
    }

    #[test]
    fn parent_fallback_stays_inside_the_root() {
        let f = files(&[("b", &[("folder.jpg", 11)]), ("b/L/Disc 1", &[])]);
        assert_eq!(
            choose("b/L/Disc 1", "b/L/Disc 1/1.flac", false, "b/L", &f),
            None
        );
        let f = files(&[("p", &[("folder.jpg", 7)])]);
        assert_eq!(
            choose("p/Disc 1", "p/Disc 1/1.flac", false, "p", &f),
            file("p/folder.jpg")
        );
        // An album at the root itself never reads above it.
        let f = files(&[("base", &[("folder.jpg", 3)])]);
        assert_eq!(
            choose("base/Lib", "base/Lib/1.flac", false, "base/Lib", &f),
            None
        );
    }

    #[test]
    fn scans_front_rules() {
        let f = files(&[
            ("r/A", &[]),
            (
                "r/A/Scans",
                &[
                    ("Front-01.jpg", 100),
                    ("Front-02.jpg", 800),
                    ("Back.jpg", 9999),
                ],
            ),
        ]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/Scans/Front-02.jpg")
        );
        let f = files(&[
            ("r/A", &[("cover.jpg", 8)]),
            ("r/A/Scans", &[("Front.jpg", 9999)]),
        ]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/cover.jpg")
        );
        let f = files(&[("r/A", &[]), ("r/A/scans", &[("front.jpeg", 13)])]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/scans/front.jpeg")
        );
        let f = files(&[
            ("r/A", &[]),
            ("r/A/Scans", &[("Booklet-01.jpg", 9), ("Back.jpg", 9)]),
        ]);
        assert_eq!(choose("r/A", "r/A/1.flac", false, "r", &f), None);
        // An album-local scan beats the parent's cover.
        let f = files(&[
            ("r", &[("folder.jpg", 50)]),
            ("r/D/Scans", &[("Front.png", 20)]),
        ]);
        assert_eq!(
            choose("r/D", "r/D/1.flac", false, "r", &f),
            file("r/D/Scans/Front.png")
        );
    }

    #[test]
    fn disc_folder_beats_parent_but_not_album_root() {
        let f = files(&[
            ("r", &[("cover.jpg", 99)]),
            ("r/Box", &[]),
            ("r/Box/CD1", &[("folder.jpg", 4)]),
        ]);
        assert_eq!(
            choose("r/Box", "r/Box/CD1/1.flac", false, "r", &f),
            file("r/Box/CD1/folder.jpg")
        );
        let f = files(&[
            ("r/Box", &[("cover.png", 2)]),
            ("r/Box/CD1", &[("folder.jpg", 4)]),
        ]);
        assert_eq!(
            choose("r/Box", "r/Box/CD1/1.flac", false, "r", &f),
            file("r/Box/cover.png")
        );
        // The disc folder's own `Scans/Front*` also beats the parent.
        let f = files(&[
            ("r", &[("cover.jpg", 99)]),
            ("r/Box/CD1/Scans", &[("Front.jpg", 5)]),
        ]);
        assert_eq!(
            choose("r/Box", "r/Box/CD1/1.flac", false, "r", &f),
            file("r/Box/CD1/Scans/Front.jpg")
        );
    }

    #[test]
    fn junk_and_unrecognised_names_are_ignored() {
        let f = files(&[(
            "r/A",
            &[("notes.txt", 2), ("back.jpg", 9999), ("._cover.jpg", 9999)],
        )]);
        assert_eq!(choose("r/A", "r/A/1.flac", false, "r", &f), None);
    }

    #[test]
    fn ties_go_to_the_first_name_ignoring_case() {
        let f = files(&[("r/A", &[("cover.jpg", 7), ("folder.jpg", 7)])]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/cover.jpg")
        );
        let f = files(&[("r/A", &[("Folder.jpg", 7), ("cover.jpg", 7)])]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/cover.jpg")
        );
        // Upper-cased, as NTFS orders a listing: `A` (0x41) sorts before `_` (0x5F).
        let f = files(&[
            ("r/A", &[]),
            ("r/A/Scans", &[("Front_1.jpg", 7), ("FrontA.jpg", 7)]),
        ]);
        assert_eq!(
            choose("r/A", "r/A/1.flac", false, "r", &f),
            file("r/A/Scans/FrontA.jpg")
        );
    }

    #[test]
    fn candidates_follow_the_rule_order_one_per_level() {
        let f = files(&[
            ("r", &[("folder.jpg", 1)]),
            ("r/Box", &[("cover.jpg", 2), ("front.png", 9)]),
            ("r/Box/Scans", &[("Front.jpg", 3)]),
            ("r/Box/CD1", &[("folder.jpg", 4)]),
            ("r/Box/CD1/Scans", &[("Front.jpg", 5), ("Back.jpg", 99)]),
        ]);
        let all = choose_cover(
            Path::new("r/Box"),
            Path::new("r/Box/CD1/1.flac"),
            true,
            Path::new("r"),
            &f,
        );
        assert_eq!(
            all,
            [
                CoverChoice::Embedded(PathBuf::from("r/Box/CD1/1.flac")),
                // The baker tiers by cover-stem priority (via `side::best_cover`),
                // unified with the display path: `cover.jpg` (stem rank 0) beats
                // `front.png` (stem rank 2) regardless of size (2 vs 9).
                CoverChoice::File(PathBuf::from("r/Box/cover.jpg")),
                CoverChoice::File(PathBuf::from("r/Box/Scans/Front.jpg")),
                CoverChoice::File(PathBuf::from("r/Box/CD1/folder.jpg")),
                CoverChoice::File(PathBuf::from("r/Box/CD1/Scans/Front.jpg")),
                CoverChoice::File(PathBuf::from("r/folder.jpg")),
            ]
        );
        let f = files(&[("r/A", &[("notes.txt", 1)])]);
        assert!(
            choose_cover(
                Path::new("r/A"),
                Path::new("r/A/1.flac"),
                false,
                Path::new("r"),
                &f
            )
            .is_empty()
        );
    }
}
