//! Per-request byte retrieval: resolve ONE [`MediaRequest`] to the raw encoded
//! bytes (or generated pixels, or [`Produced::Failed`]) the decode pool will
//! turn into RGBA. This is the single catalog-aware resolver the design spec's
//! "Per-request retrieval" table describes; all path/side/album resolution
//! goes through [`soul_audio_library::Library`], never ad-hoc catalog access.
//!
//! Ports the app's `app/src/media/mod.rs` `produce*` orchestration and the
//! backend's `soul-player-backend/src/art.rs` cover resolution
//! (`cover_bytes`/`external_cover`/`embedded_cover`/`mime_from_ext`, the
//! `COVER_STEMS`/`COVER_EXTS`/`ART_SUBDIRS`/`MAX_ART_BYTES` constants), adapted
//! to resolve via `Library` instead of the app's `PlayerHandle`:
//! - the external-cover directory scan gathers `(name, size)` candidates and
//!   defers the name-priority + tiebreak to the shared
//!   [`soul_audio_tags::side::best_cover`] (Task 2), with
//!   [`Tiebreak::Smallest`](soul_audio_tags::side::Tiebreak::Smallest) — the
//!   display path wants the smallest matching file (a front scan, not a large
//!   insert), unlike the import baker's `Largest`;
//! - embedded art is read with the tags crate directly (no `soul-audio-import`
//!   dependency), mirroring that crate's private `embedded_cover`;
//! - the non-local (remote) arms call [`RemoteMediaSource`] (Task 11);
//! - `Generated` renders a PNG via [`crate::generated::render_png`] (Task 10);
//! - `Custom` reads the custom-art store (Task 13);
//! - `ArtistAvatar { cover_id, seed }` resolves the representative cover
//!   track's art, else the generated fallback for `seed` — it carries no
//!   artist name, so it never consults the custom-art store. The spec's
//!   custom-first rung for an artist is reached by the CALLER issuing a
//!   separate `Custom(MediaEntity::Artist(name))` request first; that
//!   ordering is a caller-orchestration concern, not handled inside this arm.
//!
//! Consumed by the decode worker pool / `MediaStore` facade (`store.rs`, Task 15).

use std::path::{Path, PathBuf};

use soul_audio_catalog::{Catalog, SideFileRec, SideKind};
use soul_audio_tags::side::{Tiebreak, best_cover};

use crate::decode::Produced;
use crate::remote::{EncodedImage, RemoteMediaSource};
use crate::request::{ArtSource, DisplaySize, MediaEntity, MediaRequest};

/// Never load an external image / scan larger than this (40 MiB), matching the
/// backend's `art::MAX_ART_BYTES`. Distinct from the custom store's 16 MiB cap
/// and from `decode::MAX_DECODE_BYTES`.
const MAX_ART_BYTES: u64 = 40 * 1024 * 1024;
/// Image extensions accepted as a cover file (lower-cased), from
/// `art::COVER_EXTS`.
const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp"];
/// Sibling subdirectories that commonly hold scans/art (lower-cased), from
/// `art::ART_SUBDIRS`.
const ART_SUBDIRS: &[&str] = &["scans", "scan", "artwork", "art", "covers", "cover"];

/// A [`retrieve`] result plus WHERE the image came from. `source` is meaningful
/// whenever `produced` is not `Failed`; on `Failed` it carries the inert
/// `ArtSource::Generated` default (store.rs never reads it for a failure).
pub(crate) struct Resolved {
    pub produced: Produced,
    /// Read by store.rs's `schedule` to tag the completion.
    pub source: ArtSource,
}

/// Pair a `Produced` with its resolved source.
fn resolved(produced: Produced, source: ArtSource) -> Resolved {
    Resolved { produced, source }
}

/// Pair `produced` with `source`, but collapse to the `Generated` sentinel
/// when the wrapped call produced nothing (keeps `Resolved`'s invariant: a
/// `Failed` result carries no real source). Use this instead of `resolved`
/// whenever `source` is a non-`Generated` attribution for a call that MAY
/// return `Produced::Failed` (remote fetches, local scans).
fn tag(produced: Produced, source: ArtSource) -> Resolved {
    if matches!(produced, Produced::Failed) {
        resolved(produced, ArtSource::Generated)
    } else {
        resolved(produced, source)
    }
}

/// Resolve `req` to the encoded bytes (or generated pixels, or `Failed`) a
/// decode worker will turn into RGBA, tagged with WHERE those bytes came from.
/// `want` carries the display px/scale stamped onto an `Encoded` result;
/// `max_px` bounds a generated render and the size requested from a remote
/// host. Pure w.r.t. the catalog (reads only through `lib`); the only side
/// effects are best-effort local `std::fs` reads of a track / cover / scan
/// file.
pub(crate) fn retrieve(
    req: &MediaRequest,
    want: DisplaySize,
    max_px: u32,
    lib: &soul_audio_library::Library,
    remote: &dyn RemoteMediaSource,
    custom: &crate::custom::CustomStore,
) -> Resolved {
    match req {
        // Deterministic generated cover: a pure in-core PNG synthesis (Task 10).
        MediaRequest::Generated(seed) => {
            resolved(encoded_png(*seed, max_px, want), ArtSource::Generated)
        }

        // A track's own cover: embedded front picture, else external file.
        MediaRequest::TrackCover(track) => track_cover(lib, *track, want),

        // A local album resolves via its representative track (as TrackCover);
        // a non-local (remote) album is served by the remote host.
        MediaRequest::AlbumCover {
            source_uid,
            album_uid,
        } => match lib.album_id_for(*source_uid, *album_uid) {
            Some(album) => match lib.read(|repo| repo.albums().track(album, 0)) {
                Ok(rep) => track_cover(lib, rep, want),
                Err(_) => resolved(Produced::Failed, ArtSource::Generated),
            },
            None => tag(
                remote_encoded(remote.fetch_cover(*source_uid, *album_uid, max_px), want),
                ArtSource::Remote,
            ),
        },

        // The representative cover track's art, else the generated fallback for
        // the carried seed. (The custom-store-first rung of the spec table is
        // reached through a `Custom(Artist(..))` request, which carries the
        // artist name this variant does not — see the task report.)
        MediaRequest::ArtistAvatar { cover_id, seed } => {
            let found = track_cover(lib, *cover_id, want);
            match found.produced {
                Produced::Failed => match seed {
                    Some(s) => resolved(encoded_png(*s, max_px, want), ArtSource::Generated),
                    None => resolved(Produced::Failed, ArtSource::Generated),
                },
                _ => found,
            }
        }

        // A local album's index-th scan image (local fs read), else the remote
        // host's side image.
        MediaRequest::Scan {
            source_uid,
            album_uid,
            index,
        } => match lib.album_id_for(*source_uid, *album_uid) {
            Some(album) => tag(scan_local(lib, album, *index, want), ArtSource::External),
            None => tag(
                remote_encoded(remote.fetch_side(*source_uid, *album_uid, *index), want),
                ArtSource::Remote,
            ),
        },

        // A user-set override, read from the custom-art store by entity slug.
        MediaRequest::Custom(entity) => {
            let path = match entity {
                MediaEntity::Album(key) => custom.album_path(key),
                MediaEntity::Artist(name) => custom.artist_path(name),
            };
            match path.and_then(|p| read_art_file(&p)) {
                Some((bytes, mime)) => resolved(encoded(bytes, mime, want), ArtSource::Custom),
                None => resolved(Produced::Failed, ArtSource::Generated),
            }
        }
    }
}

/// Build an `Encoded` result, stamping the display px/scale.
fn encoded(bytes: Vec<u8>, mime: String, want: DisplaySize) -> Produced {
    Produced::Encoded {
        bytes,
        mime,
        px: want.px,
        scale: want.scale,
    }
}

/// Render the generated cover for `seed` at `max_px` as a PNG `Encoded` result.
fn encoded_png(seed: u64, max_px: u32, want: DisplaySize) -> Produced {
    encoded(
        crate::generated::render_png(seed, max_px),
        "image/png".to_string(),
        want,
    )
}

/// Wrap a remote fetch result, refusing an oversize buffer up front (the host
/// also caps, but do not rely on the decoder's own limit).
fn remote_encoded(img: Option<EncodedImage>, want: DisplaySize) -> Produced {
    match img {
        Some(img) if img.bytes.len() as u64 <= crate::decode::MAX_DECODE_BYTES => {
            encoded(img.bytes, img.mime, want)
        }
        _ => Produced::Failed,
    }
}

/// A track's displayed cover as a [`Resolved`]: embedded front picture
/// (`Embedded`), else an external cover file (`External`), else `Failed`.
fn track_cover(lib: &soul_audio_library::Library, track: u32, want: DisplaySize) -> Resolved {
    let Some(track_path) = lib.path_of(track) else {
        return resolved(Produced::Failed, ArtSource::Generated);
    };
    // Embedded front picture, else an external cover in the track's OWN folder.
    if let Some((bytes, mime, source)) = cover_bytes(&track_path) {
        return resolved(encoded(bytes, mime, want), source);
    }
    // Disc-subfolder fallback: a track in `Box/CD1/` with no art of its own may have the
    // album's cover at the ALBUM ROOT (`Box/cover.jpg`), one level up. Search the album root
    // when it differs from the track's own folder.
    if let Some(album_root) = lib.track_album_root(track)
        && Some(album_root.as_path()) != track_path.parent()
        && let Some(p) = external_cover_in(&album_root)
        && let Some((bytes, mime)) = read_art_file(&p)
    {
        return resolved(encoded(bytes, mime, want), ArtSource::External);
    }
    resolved(Produced::Failed, ArtSource::Generated)
}

/// The `index`-th IMAGE side file of `album` (skipping cue/log/nfo/lyrics/
/// other non-image sides) — the ONE shared definition of "the Nth scanned
/// image", so [`scan_local`] (which serves these bytes) and the
/// `MediaStore::stamp_for` disk-cache key (which must key off the exact same
/// side) can never drift onto different files. A disk stamp keyed off a
/// sibling non-image side would otherwise survive an in-place replacement of
/// the actual served image and keep serving a stale cached thumbnail forever
/// (see the Task 15 review). `None` if `album` has fewer than `index + 1`
/// image sides.
pub(crate) fn nth_image_side<C: Catalog>(cat: &C, album: u32, index: u32) -> Option<SideFileRec> {
    let mut images_seen = 0u32;
    for i in 0..cat.side_file_count(album) {
        let Ok(side) = cat.side_file(album, i) else {
            continue;
        };
        if side.kind != SideKind::Image {
            continue;
        }
        if images_seen == index {
            return Some(side);
        }
        images_seen += 1;
    }
    None
}

/// A local album's `index`-th scan IMAGE: resolve the side file's root-relative
/// name against the ALBUM ROOT (via [`Library::album_root_path`]), then read the
/// file. `None` / out-of-range / a read failure -> `Failed` (a local source has
/// no remote to fall back to).
fn scan_local(
    lib: &soul_audio_library::Library,
    album: u32,
    index: u32,
    want: DisplaySize,
) -> Produced {
    // One locked read: the index-th IMAGE side file's resolved relative name via the shared
    // `nth_image_side` helper. `album_root_path` re-locks, so it must run AFTER this closure
    // releases the catalog lock (the mutex is not reentrant).
    let resolved = lib.read(|repo| -> Option<String> {
        let side = nth_image_side(repo.catalog(), album, index)?;
        let mut buf = [0u8; 1024];
        let n = repo.catalog().resolve_str(side.name, &mut buf).ok()?;
        Some(core::str::from_utf8(&buf[..n]).ok()?.to_string())
    });
    let Some(name) = resolved else {
        return Produced::Failed;
    };
    // `name` is '/'-separated relative to the ALBUM ROOT (the importer's album_root, which for a
    // disc-subfolder album is the PARENT of the track's `CD1/` folder), so it must join onto the
    // album root, not a track's own (possibly-deeper) folder. Re-split into native components.
    let Some(mut scan_path) = lib.album_root_path(album) else {
        return Produced::Failed;
    };
    for comp in name.split('/') {
        scan_path.push(comp);
    }
    match read_art_file(&scan_path) {
        Some((bytes, mime)) => encoded(bytes, mime, want),
        None => Produced::Failed,
    }
}

/// A track's cover bytes AND which source won: embedded front picture
/// (`Embedded`) if present, else an external cover file (`External`). Ports
/// `art::cover_bytes`.
fn cover_bytes(track_path: &Path) -> Option<(Vec<u8>, String, ArtSource)> {
    if let Some((bytes, mime)) = embedded_cover(track_path) {
        return Some((bytes, mime, ArtSource::Embedded));
    }
    let p = external_cover_in(track_path.parent()?)?;
    let (bytes, mime) = read_art_file(&p)?;
    Some((bytes, mime, ArtSource::External))
}

/// The track's embedded front-cover (or first picture) via `soul-audio-tags`,
/// read straight from the file (no `soul-audio-import` dependency). Mirrors
/// import's private `cover::embedded_cover`.
fn embedded_cover(track_path: &Path) -> Option<(Vec<u8>, String)> {
    use soul_audio_tags::{MimeType, PictureKind, read_owned, read_picture_bytes};

    let file = std::fs::File::open(track_path).ok()?;
    let mut src = embedded_io_adapters::std::FromStd::new(file);
    let (tags, _facts) = read_owned(&mut src).ok()?;
    let pic = tags
        .pictures
        .iter()
        .find(|p| matches!(p.usage, PictureKind::FrontCover))
        .or_else(|| tags.pictures.first())?;
    if u64::from(pic.data_len) > MAX_ART_BYTES {
        return None;
    }
    let mut src2 = embedded_io_adapters::std::FromStd::new(std::fs::File::open(track_path).ok()?);
    let bytes = read_picture_bytes(&mut src2, pic).ok()?;
    let mime = match pic.mime {
        MimeType::Png => "image/png",
        _ => "image/jpeg",
    }
    .to_string();
    Some((bytes, mime))
}

/// Find an external cover-image file under `dir`: scan `dir` itself and any
/// `ART_SUBDIRS` sibling, gather `(name, size)` candidates, and defer the
/// name-priority + tiebreak to the shared [`best_cover`] with
/// [`Tiebreak::Smallest`] (front scans beat large inserts for a fast thumb).
/// Ports `art::external_cover`, replacing its inline stem ranking.
fn external_cover_in(dir: &Path) -> Option<PathBuf> {
    let mut search_dirs = vec![dir.to_path_buf()];
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| ART_SUBDIRS.contains(&n.to_ascii_lowercase().as_str()))
            {
                search_dirs.push(p);
            }
        }
    }

    // Gather candidates: (leaf name, size) for `best_cover`, with the full path
    // kept in a parallel vec to map the winning index back.
    let mut names: Vec<String> = Vec::new();
    let mut sizes: Vec<u64> = Vec::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    for d in &search_dirs {
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue; // AppleDouble / hidden junk
            }
            let Some((_, ext)) = name.rsplit_once('.') else {
                continue;
            };
            if !COVER_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
            if size > MAX_ART_BYTES {
                continue;
            }
            names.push(name.to_string());
            sizes.push(size);
            paths.push(p);
        }
    }

    let candidates: Vec<(&str, u64)> = names
        .iter()
        .zip(&sizes)
        .map(|(n, &s)| (n.as_str(), s))
        .collect();
    let idx = best_cover(&candidates, Tiebreak::Smallest)?;
    paths.into_iter().nth(idx)
}

/// Read an on-disk art file, capped at [`MAX_ART_BYTES`], returning its bytes
/// and an ext-derived mime. Ports `art::read_external` + `art::mime_from_ext`.
fn read_art_file(path: &Path) -> Option<(Vec<u8>, String)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_ART_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some((bytes, mime_from_ext(path).to_string()))
}

/// A cover file's mime from its extension (ports `art::mime_from_ext`): png /
/// webp / bmp named explicitly, everything else treated as jpeg.
fn mime_from_ext(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;

    use soul_audio_catalog::{SideDetail, SideKind, SideRole};
    use soul_audio_index::build::{
        AlbumMeta, CatalogInput, FolderInput, SideFileInput, TrackInput, write_index,
    };
    use soul_audio_library::{IndexBlob, Library};

    use super::*;
    use crate::custom::CustomStore;
    use crate::remote::EncodedImage;
    use crate::request::{AlbumKey, ArtSource, DisplaySize, MediaEntity, MediaRequest};

    const SRC: u64 = 0xABCD_0000_0000_0001;
    const UID_A: u32 = 42;
    const UID_B: u32 = 77;

    fn want() -> DisplaySize {
        DisplaySize {
            px: 256.0,
            scale: 1.0,
        }
    }

    /// A deterministic `RemoteMediaSource` double whose two arms each return a
    /// preset (or nothing).
    struct Remote {
        cover: Option<EncodedImage>,
        side: Option<EncodedImage>,
    }
    impl Remote {
        fn empty() -> Self {
            Self {
                cover: None,
                side: None,
            }
        }
    }
    impl RemoteMediaSource for Remote {
        fn fetch_cover(&self, _s: u64, _a: u32, _px: u32) -> Option<EncodedImage> {
            self.cover.clone()
        }
        fn fetch_side(&self, _s: u64, _a: u32, _i: u32) -> Option<EncodedImage> {
            self.side.clone()
        }
    }

    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]));
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    fn jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([40, 80, 120]));
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        buf.into_inner()
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// A minimal, untagged WAV (RIFF/WAVE, `fmt ` + `data`, 44.1kHz/16-bit
    /// stereo): just enough bytes for the importer's WAV reader to extract
    /// stream facts and an audio key, no TITLE/ALBUM/ARTIST tags at all.
    fn wav_untagged(seconds: u64) -> Vec<u8> {
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let sample_rate: u32 = 44_100;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * u32::from(block_align);
        let mut fmt_body = Vec::new();
        fmt_body.extend_from_slice(&1u16.to_le_bytes()); // PCM
        fmt_body.extend_from_slice(&channels.to_le_bytes());
        fmt_body.extend_from_slice(&sample_rate.to_le_bytes());
        fmt_body.extend_from_slice(&byte_rate.to_le_bytes());
        fmt_body.extend_from_slice(&block_align.to_le_bytes());
        fmt_body.extend_from_slice(&bits_per_sample.to_le_bytes());
        let mut fmt_chunk = b"fmt ".to_vec();
        fmt_chunk.extend_from_slice(&(fmt_body.len() as u32).to_le_bytes());
        fmt_chunk.extend_from_slice(&fmt_body);

        let frames = sample_rate as u64 * seconds;
        let data_body = vec![0u8; (frames * u64::from(block_align)) as usize];
        let mut data_chunk = b"data".to_vec();
        data_chunk.extend_from_slice(&(data_body.len() as u32).to_le_bytes());
        data_chunk.extend_from_slice(&data_body);

        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(&fmt_chunk);
        body.extend_from_slice(&data_chunk);

        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(&body);
        v
    }

    /// Bytes decode as some raster image.
    fn is_decodable(bytes: &[u8]) -> bool {
        image::load_from_memory(bytes).is_ok()
    }

    /// Build a real one-source `Library` over `root` with two albums:
    /// - Album A (uid 42): a junk `.flac` (no embedded art) + an external
    ///   `cover.png` + a `Scans/Front.jpg` registered as an image side file.
    /// - Album B (uid 77): a real `.opus` carrying an embedded front cover.
    ///
    /// The returned `Library` resolves `path_of`/`album_id_for`/`side_file`
    /// against the files actually written under `root`.
    fn build_library(root: &Path) -> Library {
        // Real files on disk.
        let dir_a = root.join("Artist").join("Album A");
        let dir_b = root.join("Artist").join("Album B");
        write(&dir_a.join("01 - A.flac"), b"not a real flac, just bytes");
        write(&dir_a.join("cover.png"), &png_bytes(2, 2));
        let scan = jpeg_bytes(3, 3);
        write(&dir_a.join("Scans").join("Front.jpg"), &scan);
        let opus = include_bytes!("../../soul-audio-tags/testdata/opus-cover.opus");
        write(&dir_b.join("01 - B.opus"), opus);

        let folders = vec![
            FolderInput::default(),
            FolderInput {
                path: "Artist".into(),
                parent: 0,
            },
            FolderInput {
                path: "Artist/Album A".into(),
                parent: 1,
            },
            FolderInput {
                path: "Artist/Album B".into(),
                parent: 1,
            },
        ];
        let albums = vec![
            AlbumMeta {
                title: "Album A".into(),
                folder: 2,
                disc_count: 1,
                uid: UID_A,
                ..Default::default()
            },
            AlbumMeta {
                title: "Album B".into(),
                folder: 3,
                disc_count: 1,
                uid: UID_B,
                ..Default::default()
            },
        ];
        let tracks = vec![
            TrackInput {
                title: "A".into(),
                album: 0,
                folder: 2,
                disc_no: 1,
                track_no: 1,
                file_name: "01 - A.flac".into(),
                uid: 1,
                ..Default::default()
            },
            TrackInput {
                title: "B".into(),
                album: 1,
                folder: 3,
                disc_no: 1,
                track_no: 1,
                file_name: "01 - B.opus".into(),
                uid: 2,
                ..Default::default()
            },
        ];
        let side_files = vec![SideFileInput {
            album: 0,
            name: "Scans/Front.jpg".into(),
            kind: SideKind::Image,
            role: SideRole::Front,
            disc: 0,
            size: scan.len() as u64,
            mtime_s: 0,
            content_key: 1,
            detail: SideDetail::Image {
                format: Some(soul_audio_catalog::ImageFormat::Jpeg),
                width: 3,
                height: 3,
            },
        }];
        let input = CatalogInput {
            tracks,
            artists: vec!["Artist".into()],
            genres: vec!["Genre".into()],
            albums,
            folders,
            side_files,
            source_uid: SRC,
            ..Default::default()
        };
        let blob: IndexBlob = write_index(&input).unwrap().into();
        Library::from_source_bytes(&[root.to_path_buf()], vec![blob])
    }

    fn track_id(lib: &Library, album_uid: u32) -> u32 {
        let album = lib.album_id_for(SRC, album_uid).unwrap();
        lib.read(|repo| repo.albums().track(album, 0)).unwrap()
    }

    #[test]
    fn generated_request_renders_a_decodable_png() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        let got = retrieve(
            &MediaRequest::Generated(0xDEAD_BEEF),
            want(),
            128,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(got.source, ArtSource::Generated);
        match got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert_eq!(mime, "image/png");
                assert!(!bytes.is_empty());
                assert!(is_decodable(&bytes), "generated PNG must decode");
            }
            _ => panic!("Generated must produce Encoded PNG bytes"),
        }
    }

    #[test]
    fn album_cover_resolves_the_external_file() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        let got = retrieve(
            &MediaRequest::AlbumCover {
                source_uid: SRC,
                album_uid: UID_A,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(got.source, ArtSource::External);
        match got.produced {
            Produced::Encoded { bytes, .. } => {
                assert!(is_decodable(&bytes), "external cover must decode");
                assert_eq!(
                    bytes,
                    std::fs::read(tmp.path().join("Artist/Album A/cover.png")).unwrap()
                );
            }
            _ => panic!("local album with an external cover must resolve it"),
        }
    }

    #[test]
    fn track_cover_resolves_the_external_file_when_no_embedded_art() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();
        let id = track_id(&lib, UID_A);

        let got = retrieve(
            &MediaRequest::TrackCover(id),
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(got.source, ArtSource::External);
        match got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert_eq!(mime, "image/png");
                assert!(is_decodable(&bytes));
            }
            _ => panic!("a no-embed track must fall back to the external cover"),
        }
    }

    #[test]
    fn track_cover_resolves_embedded_art() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();
        let id = track_id(&lib, UID_B);

        let got = retrieve(
            &MediaRequest::TrackCover(id),
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(got.source, ArtSource::Embedded);
        match got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert!(!bytes.is_empty(), "embedded picture bytes must be present");
                assert!(
                    mime == "image/jpeg" || mime == "image/png",
                    "unexpected embedded mime {mime}"
                );
                // A real picture: either JPEG or PNG magic.
                let jpeg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
                let png = bytes.starts_with(&[0x89, b'P', b'N', b'G']);
                assert!(jpeg || png, "embedded bytes must carry an image signature");
            }
            _ => panic!("the embedded-art track must resolve to its picture"),
        }
    }

    #[test]
    fn scan_returns_the_indexed_scan_image() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        let got = retrieve(
            &MediaRequest::Scan {
                source_uid: SRC,
                album_uid: UID_A,
                index: 0,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(got.source, ArtSource::External);
        match got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert_eq!(mime, "image/jpeg");
                assert_eq!(
                    bytes,
                    std::fs::read(tmp.path().join("Artist/Album A/Scans/Front.jpg")).unwrap()
                );
            }
            _ => panic!("Scan index 0 must return the Scans/ image bytes"),
        }
    }

    /// A one-source library with a MULTI-DISC album: the track lives in a `CD1/` subfolder, but
    /// the album ROOT is `Box/` (the disc folder's parent) and the scan sits at `Box/Scans/`.
    /// The side-file name is stored relative to the album root (`Scans/back.jpg`), so resolving a
    /// scan against the TRACK's parent dir (`Box/CD1/`) looks in the wrong place.
    fn build_disc_library(root: &Path) -> Library {
        let disc_dir = root.join("Artist").join("Box").join("CD1");
        write(&disc_dir.join("01 - Intro.flac"), b"not a real flac");
        let scan = jpeg_bytes(4, 4);
        write(
            &root
                .join("Artist")
                .join("Box")
                .join("Scans")
                .join("back.jpg"),
            &scan,
        );
        // The album's external cover sits at the ALBUM ROOT (`Box/cover.png`), above the track's
        // disc folder; the junk `.flac` carries no embedded art, so cover resolution must reach up.
        write(
            &root.join("Artist").join("Box").join("cover.png"),
            &png_bytes(2, 2),
        );
        let folders = vec![
            FolderInput::default(),
            FolderInput {
                path: "Artist".into(),
                parent: 0,
            },
            FolderInput {
                path: "Artist/Box".into(), // 2: the ALBUM ROOT
                parent: 1,
            },
            FolderInput {
                path: "Artist/Box/CD1".into(), // 3: the track's disc subfolder
                parent: 2,
            },
        ];
        let albums = vec![AlbumMeta {
            title: "Box".into(),
            folder: 2, // the album root, NOT the disc folder
            disc_count: 1,
            uid: 55,
            ..Default::default()
        }];
        let tracks = vec![TrackInput {
            title: "Intro".into(),
            album: 0,
            folder: 3, // the track lives in the disc subfolder
            disc_no: 1,
            track_no: 1,
            file_name: "01 - Intro.flac".into(),
            uid: 1,
            ..Default::default()
        }];
        let side_files = vec![SideFileInput {
            album: 0,
            name: "Scans/back.jpg".into(), // relative to the ALBUM ROOT (Box/), not the disc folder
            kind: SideKind::Image,
            role: SideRole::Back,
            disc: 0,
            size: scan.len() as u64,
            mtime_s: 0,
            content_key: 1,
            detail: SideDetail::Image {
                format: Some(soul_audio_catalog::ImageFormat::Jpeg),
                width: 4,
                height: 4,
            },
        }];
        let input = CatalogInput {
            tracks,
            artists: vec!["Artist".into()],
            genres: vec!["Genre".into()],
            albums,
            folders,
            side_files,
            source_uid: SRC,
            ..Default::default()
        };
        let blob: IndexBlob = write_index(&input).unwrap().into();
        Library::from_source_bytes(&[root.to_path_buf()], vec![blob])
    }

    #[test]
    fn scan_resolves_against_the_album_root_not_the_track_disc_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_disc_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        let got = retrieve(
            &MediaRequest::Scan {
                source_uid: SRC,
                album_uid: 55,
                index: 0,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        match got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert_eq!(mime, "image/jpeg");
                assert_eq!(
                    bytes,
                    std::fs::read(tmp.path().join("Artist/Box/Scans/back.jpg")).unwrap(),
                    "a disc-subfolder album's scan resolves against the album root (Box/Scans), \
                     not the track's disc folder (Box/CD1/Scans)"
                );
            }
            _ => panic!("disc-album scan must resolve the Box/Scans/ image bytes"),
        }
    }

    #[test]
    fn album_cover_falls_back_to_the_album_root_for_a_disc_subfolder_album() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_disc_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        // The track (in Box/CD1/) has no embedded art and no cover in its own folder; the only
        // cover is at the album root (Box/cover.png), which the external search must reach.
        let got = retrieve(
            &MediaRequest::AlbumCover {
                source_uid: SRC,
                album_uid: 55,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(
            got.source,
            ArtSource::External,
            "found the album-root cover"
        );
        match got.produced {
            Produced::Encoded { bytes, .. } => assert_eq!(
                bytes,
                std::fs::read(tmp.path().join("Artist/Box/cover.png")).unwrap(),
                "a disc-subfolder album's cover resolves against the album root (Box/cover.png)"
            ),
            _ => panic!("disc-album cover must resolve the Box/cover.png bytes"),
        }
    }

    #[test]
    fn unknown_or_missing_requests_fail() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        // Unknown album uid, with a remote that has nothing.
        let got = retrieve(
            &MediaRequest::AlbumCover {
                source_uid: SRC,
                album_uid: 999,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert!(matches!(got.produced, Produced::Failed));
        assert_eq!(
            got.source,
            ArtSource::Generated,
            "a Failed AlbumCover must not leak the Remote attribution"
        );
        let got = retrieve(
            &MediaRequest::Scan {
                source_uid: SRC,
                album_uid: 999,
                index: 0,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert!(matches!(got.produced, Produced::Failed));
        assert_eq!(
            got.source,
            ArtSource::Generated,
            "a Failed remote Scan must not leak the Remote attribution"
        );
        // A track id that resolves to no path.
        assert!(matches!(
            retrieve(
                &MediaRequest::TrackCover(99_999),
                want(),
                256,
                &lib,
                &remote,
                &custom
            )
            .produced,
            Produced::Failed
        ));
        // Scan index past the album's scan count.
        let got = retrieve(
            &MediaRequest::Scan {
                source_uid: SRC,
                album_uid: UID_A,
                index: 9,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert!(matches!(got.produced, Produced::Failed));
        assert_eq!(
            got.source,
            ArtSource::Generated,
            "a Failed local Scan must not leak the External attribution"
        );
        // A custom entity with nothing set.
        assert!(matches!(
            retrieve(
                &MediaRequest::Custom(MediaEntity::Artist("Nobody".into())),
                want(),
                256,
                &lib,
                &remote,
                &custom
            )
            .produced,
            Produced::Failed
        ));
    }

    #[test]
    fn remote_arms_resolve_when_the_album_is_not_local() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote {
            cover: Some(EncodedImage {
                bytes: png_bytes(4, 4),
                mime: "image/png".into(),
            }),
            side: Some(EncodedImage {
                bytes: jpeg_bytes(4, 4),
                mime: "image/jpeg".into(),
            }),
        };

        let cover_got = retrieve(
            &MediaRequest::AlbumCover {
                source_uid: SRC,
                album_uid: 999,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(cover_got.source, ArtSource::Remote);
        match cover_got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert_eq!(mime, "image/png");
                assert_eq!(bytes, remote.cover.as_ref().unwrap().bytes);
            }
            _ => panic!("a non-local album must fall through to the remote cover"),
        }
        let side_got = retrieve(
            &MediaRequest::Scan {
                source_uid: SRC,
                album_uid: 999,
                index: 2,
            },
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(side_got.source, ArtSource::Remote);
        match side_got.produced {
            Produced::Encoded { bytes, mime, .. } => {
                assert_eq!(mime, "image/jpeg");
                assert_eq!(bytes, remote.side.as_ref().unwrap().bytes);
            }
            _ => panic!("a non-local scan must fall through to the remote side"),
        }
    }

    #[test]
    fn custom_override_returns_the_stored_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let mut custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        // A valid custom source file.
        let src = tmp.path().join("picked.png");
        std::fs::write(&src, png_bytes(5, 5)).unwrap();
        assert!(custom.set_album(
            &AlbumKey::Uid {
                source_uid: SRC,
                album_uid: UID_A
            },
            &src
        ));

        let got = retrieve(
            &MediaRequest::Custom(MediaEntity::Album(AlbumKey::Uid {
                source_uid: SRC,
                album_uid: UID_A,
            })),
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(got.source, ArtSource::Custom);
        match got.produced {
            Produced::Encoded { bytes, .. } => {
                assert!(is_decodable(&bytes));
                assert_eq!(bytes, std::fs::read(&src).unwrap());
            }
            _ => panic!("a set custom album cover must resolve to its stored bytes"),
        }
    }

    #[test]
    fn retrieve_reports_the_art_source_per_arm() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = build_library(tmp.path());
        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();

        // Generated -> Generated.
        assert_eq!(
            retrieve(
                &MediaRequest::Generated(1),
                want(),
                128,
                &lib,
                &remote,
                &custom
            )
            .source,
            ArtSource::Generated
        );
        // Album A's track has no embedded art -> external cover.png -> External.
        let ext_id = track_id(&lib, UID_A);
        assert_eq!(
            retrieve(
                &MediaRequest::TrackCover(ext_id),
                want(),
                256,
                &lib,
                &remote,
                &custom
            )
            .source,
            ArtSource::External
        );
        // Album B's track carries an embedded picture -> Embedded.
        let emb_id = track_id(&lib, UID_B);
        assert_eq!(
            retrieve(
                &MediaRequest::TrackCover(emb_id),
                want(),
                256,
                &lib,
                &remote,
                &custom
            )
            .source,
            ArtSource::Embedded
        );
    }

    /// Headless confirmation for a user report of "no cover" on a cue-image
    /// album with an external `front.png`: scan a REAL single-file cue image
    /// (via [`Library::scan_many_incremental`], which wires
    /// `soul_audio_import::cue_segmenter()` so the image actually becomes
    /// virtual tracks, not a whole-file track), then resolve `TrackCover` for
    /// one of its virtual track ids through the same display path the app
    /// uses. Static analysis says this should resolve via `external_cover`
    /// scanning the track's own folder; this test proves it rather than
    /// asserting it.
    #[test]
    fn track_cover_resolves_the_external_file_for_a_virtual_cue_track() {
        let tmp = tempfile::tempdir().unwrap();
        let album_dir = tmp.path().join("Album");
        let wav_path = album_dir.join("Album.wav");
        write(&wav_path, &wav_untagged(3));
        write(
            &album_dir.join("Album.cue"),
            b"FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
        );
        write(&album_dir.join("front.png"), &png_bytes(4, 4));

        let build = soul_audio_library::Library::scan_many_incremental(
            &[tmp.path().to_path_buf()],
            &[], // no prior ScanCache per root => a cold scan
            1,
            &AtomicUsize::new(1),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let lib = build.library;

        // Find a virtual track id: every segment of the image shares the
        // image's own path, so any id whose path is the WAV is a virtual
        // track (a cue image is never ALSO a whole-file track).
        let track_id = (0..64u32)
            .find(|&id| lib.path_of(id).as_deref() == Some(wav_path.as_path()))
            .expect("the cue image must have produced at least one virtual track");

        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();
        let got = retrieve(
            &MediaRequest::TrackCover(track_id),
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        match got.produced {
            Produced::Encoded { bytes, .. } => {
                assert_eq!(got.source, ArtSource::External);
                assert!(is_decodable(&bytes), "external cover must decode");
                assert_eq!(bytes, std::fs::read(album_dir.join("front.png")).unwrap());
            }
            Produced::Failed => panic!(
                "cover resolution FAILED for a virtual cue track: track_cover -> cover_bytes \
                 -> external_cover did not find Album/front.png beside the virtual track's \
                 own path ({wav_path:?}) -- this IS the reported bug, not a GUI-launch artifact"
            ),
            Produced::Rgba { .. } => {
                panic!(
                    "unexpected Rgba variant for a local external cover (TrackCover never generates pixels)"
                )
            }
        }
    }

    /// PROBE: the app's dev-launch (`SOUL_PLAYER_FOLDER=<album>`) scans the
    /// ALBUM FOLDER ITSELF as the root, so the image, its cue, and `front.png`
    /// sit directly IN the scan root (no parent folder). Isolates whether a
    /// scan-root-is-album-root layout loses the external cover.
    #[test]
    fn track_cover_resolves_external_when_scan_root_is_the_album_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let album_dir = tmp.path().join("Album");
        let wav_path = album_dir.join("Album.wav");
        write(&wav_path, &wav_untagged(3));
        write(
            &album_dir.join("Album.cue"),
            b"FILE \"Album.wav\" WAVE\n\
              TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
              TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 00:01:00\n\
              TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 00:02:00\n",
        );
        write(&album_dir.join("front.png"), &png_bytes(4, 4));

        // Scan root == the album folder itself (what the app's dev harness does).
        let build = soul_audio_library::Library::scan_many_incremental(
            std::slice::from_ref(&album_dir),
            &[],
            1,
            &AtomicUsize::new(1),
            &mut |_| {},
            &HashMap::new(),
        )
        .unwrap();
        let lib = build.library;

        let track_id = (0..64u32)
            .find(|&id| lib.path_of(id).as_deref() == Some(wav_path.as_path()))
            .expect("the cue image must have produced at least one virtual track");

        let custom = CustomStore::open(tmp.path().join("custom"));
        let remote = Remote::empty();
        let got = retrieve(
            &MediaRequest::TrackCover(track_id),
            want(),
            256,
            &lib,
            &remote,
            &custom,
        );
        assert_eq!(
            got.source,
            ArtSource::External,
            "front.png beside the image must resolve even when the album folder is the scan root"
        );
    }
}
