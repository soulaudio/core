//! Side-file attribution and per-file header facts.
//!
//! A side file (scan, booklet, rip log, cue sheet, lyrics) belongs to its
//! nearest ancestor **album root** — the folder `album_root` gives the album's
//! tracks — so files in scan folders and disc folders travel with the album.
//! Classification by name is `soul_audio_tags::side` (shared with the
//! organizer); the content facts (image size, PDF pages, log/lyrics subtype)
//! come from one bounded header read, cached by stamp in the metadata cache.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use soul_audio_catalog::{ImageFormat, InfoKind, SideDetail, SideKind};
use soul_audio_tags::side;

/// Content-derived facts of a side file, cached by stamp.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SideMeta {
    /// `(ImageFormat code, width, height)`.
    pub image: Option<(u8, u16, u16)>,
    /// PDF page count, `0` = unknown.
    pub pages: u32,
    /// Info subtype refined from the header (EAC/XLD log, cue saved as `.txt`).
    pub info: Option<InfoKind>,
    /// `LYRICS_SYNCED` / `LYRICS_WORD_SYNC` bits of a text file.
    pub lyrics_flags: u8,
}

/// The album a side file belongs to and that album's root: its nearest
/// ancestor album root below the scan `root` (the scan root itself never
/// counts). `None` when a folder on the way holds audio that is not one of
/// the album's disc folders (another, unindexed album), or when that root
/// holds more than one album (`roots[r] == None`: shared by several albums).
pub(crate) fn attribute(
    side_path: &Path,
    root: &Path,
    roots: &HashMap<PathBuf, Option<u32>>,
    disc_dirs: &HashMap<PathBuf, PathBuf>,
    audio_dirs: &HashSet<PathBuf>,
) -> Option<(u32, PathBuf)> {
    let mut dir = side_path.parent()?;
    loop {
        if !dir.starts_with(root) {
            return None; // the side file is outside the scan root
        }
        // Look for an album root FIRST, INCLUDING the scan root itself: when an album's tracks
        // sit directly in the scan root (`roots[root] == Some(a)`, the single-album-as-source
        // layout), the root IS album `a`'s root and its scans/booklet/cue/lrc side files belong
        // to `a` -- matching `choose_cover`, which already treats the root as an album dir. A
        // `None` entry (the root shared by several albums) still returns None.
        if let Some(entry) = roots.get(dir) {
            return entry.map(|a| (a, dir.to_path_buf()));
        }
        if dir == root {
            return None; // reached the scan root and it is not any single album's root
        }
        if audio_dirs.contains(dir) && !disc_dirs.contains_key(dir) {
            return None; // another (unindexed) album's folder
        }
        dir = dir.parent()?;
    }
}

/// Whether `kind` has content facts worth a header read.
pub(crate) fn has_header(kind: SideKind) -> bool {
    !matches!(kind, SideKind::Other)
}

/// Read the header facts for `kind` (one open, bounded reads). `None` when
/// the file cannot be opened (not cached: retried next scan).
pub(crate) fn read_meta(path: &Path, kind: SideKind, info: Option<InfoKind>) -> Option<SideMeta> {
    let mut meta = SideMeta {
        info,
        ..SideMeta::default()
    };
    let file = std::fs::File::open(path).ok()?;
    match kind {
        SideKind::Image => {
            let mut src = embedded_io_adapters::std::FromStd::new(file);
            meta.image = soul_audio_tags::media_info::image_info(&mut src)
                .map(|i| (i.format as u8, i.width, i.height));
        }
        SideKind::Pdf => {
            let len = file.metadata().map_or(0, |m| m.len());
            let mut src = embedded_io_adapters::std::FromStd::new(file);
            let mut scratch = vec![0u8; 64 * 1024];
            meta.pages = soul_audio_tags::media_info::pdf_page_count(&mut src, len, &mut scratch);
        }
        SideKind::Info | SideKind::Lyrics => {
            use std::io::Read as _;
            let mut head = Vec::with_capacity(side::HEADER_CAP);
            let _ = file.take(side::HEADER_CAP as u64).read_to_end(&mut head);
            meta.info = info.map(|k| side::refine_info(k, &head));
            meta.lyrics_flags = side::lyrics_flags(&head);
        }
        SideKind::Other => {}
    }
    Some(meta)
}

/// The row detail from the classification + cached facts. `paired` is the
/// lyrics' track (an index into the catalog's tracks).
pub(crate) fn detail(kind: SideKind, meta: &SideMeta, paired: Option<u32>) -> SideDetail {
    match kind {
        SideKind::Image => match meta.image {
            Some((f, w, h)) => SideDetail::Image {
                format: ImageFormat::from_u8(f),
                width: w,
                height: h,
            },
            None => SideDetail::Image {
                format: None,
                width: 0,
                height: 0,
            },
        },
        SideKind::Pdf => SideDetail::Pdf { pages: meta.pages },
        SideKind::Info => SideDetail::Info(meta.info.unwrap_or(InfoKind::Txt)),
        SideKind::Lyrics => SideDetail::Lyrics {
            track: paired,
            flags: meta.lyrics_flags,
        },
        SideKind::Other => SideDetail::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn attribution_rules() {
        let root = p("/m");
        let roots: HashMap<PathBuf, Option<u32>> = [
            (p("/m/A"), Some(0)),
            (p("/m/Box"), Some(1)),
            (p("/m/Loose"), None),
            (p("/m"), Some(2)), // tracks directly under the scan root
        ]
        .into();
        let disc_dirs: HashMap<PathBuf, PathBuf> = [(p("/m/Box/Disc CD 01"), p("/m/Box"))].into();
        let audio_dirs: HashSet<PathBuf> = [
            p("/m/A"),
            p("/m/Box/Disc CD 01"),
            p("/m/Loose"),
            p("/m/A/Bonus"),
            p("/m"),
        ]
        .into();
        let at = |s: &str| attribute(Path::new(s), &root, &roots, &disc_dirs, &audio_dirs);
        assert_eq!(at("/m/A/cover.jpg"), Some((0, p("/m/A"))));
        assert_eq!(at("/m/A/Scans/300dpi/back.jpg"), Some((0, p("/m/A"))));
        assert_eq!(at("/m/Box/Disc CD 01/x.log"), Some((1, p("/m/Box"))));
        assert_eq!(at("/m/Box/Disc CD 01/Scans/x.jpg"), Some((1, p("/m/Box"))));
        assert_eq!(
            at("/m/A/Bonus/x.txt"),
            None,
            "audio folder that is not a disc folder"
        );
        assert_eq!(at("/m/Loose/shared.jpg"), None, "shared root");
        // The scan root CAN be an album root: when tracks sit directly in it (roots[/m]=Some(2)),
        // a cover and a scans-subfolder image at the root belong to that single album.
        assert_eq!(
            at("/m/folder.jpg"),
            Some((2, p("/m"))),
            "a single-album-at-root source attributes its root-level side files to that album"
        );
        assert_eq!(
            at("/m/Scans/front.jpg"),
            Some((2, p("/m"))),
            "a scans subfolder directly under a single-album root belongs to that album"
        );
        // A non-audio subfolder under the single-album root belongs to that album, exactly as a
        // non-audio subfolder under a NON-root album root (e.g. /m/A/Extra) belongs to /m/A.
        assert_eq!(at("/m/Other/x.jpg"), Some((2, p("/m"))));
        assert_eq!(at("/elsewhere/x.jpg"), None);
    }
}
