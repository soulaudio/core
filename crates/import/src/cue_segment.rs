//! External `.cue` sidecar discovery and the production cue [`Segmenter`]
//! ([`cue_segmenter`]), plus the pure `CueFile` → segment table conversion
//! ([`file_to_segments`]) it bakes from. Gaps-appended: each track runs to
//! the next track's `INDEX 01`, the last to the end of the file. The first
//! segment always starts at sample 0, folding any leading / hidden (HTOA)
//! audio before track 1's `INDEX 01` into track 1 rather than dropping it
//! (flagged [`SEGMENT_HTOA`]).

use std::path::{Path, PathBuf};

use soul_audio_catalog::SEGMENT_HTOA;
use soul_audio_playlist::cue::{self, CueFile};
use soul_audio_tags::EmbeddedCueTrack;

use crate::RawTrack;
use crate::segments::{SegmentSpec, Segmenter};

/// A production segmenter: a single-file album named by a sibling `.cue`
/// becomes virtual tracks. Multi-FILE cues (one file per track) and anything
/// unparseable stay whole-file tracks. Lacking a sidecar, a FLAC-embedded
/// CUESHEET (binary block and/or `CUESHEET` Vorbis comment) is tried instead
/// — the sidecar always wins when one names the file.
#[must_use]
pub fn cue_segmenter() -> Segmenter<'static> {
    Segmenter {
        id: "cue/1",
        cut: &cut_cue_image,
    }
}

fn cut_cue_image(path: &Path, raw: &RawTrack) -> Option<Vec<SegmentSpec>> {
    // Sidecar wins. If a sidecar names this file, honor its verdict (even if
    // it's a multi-FILE cue = not an image = None). Only try embedded when NO
    // sidecar names it.
    if let Some((sheet, cue_path)) = find_sidecar_cue(path) {
        // A single-image cue has exactly one FILE; a multi-FILE cue is per-track, not an image.
        if sheet.files.len() != 1 {
            return None;
        }
        return file_to_segments(
            &sheet.files[0],
            raw.sample_rate(),
            Some(cue_path),
            sheet.title.as_deref(),
            sheet.performer.as_deref(),
        );
    }
    embedded_segments(raw)
}

/// A sidecar-less file's segments from its own FLAC-embedded cue: offsets
/// from the binary CUESHEET metadata block, titles from the `CUESHEET`
/// Vorbis comment (the full-text cue) when present, else `Track NN`. Reads
/// `raw.embedded_cue()`/`raw.cuesheet()` — threaded through from the scan's
/// one tag read (`extract_raw`) — rather than re-opening the file: a
/// sidecar-less file is the common case (every file on a cold import), so a
/// second file open + tag parse here would double per-file scan cost.
fn embedded_segments(raw: &RawTrack) -> Option<Vec<SegmentSpec>> {
    let tracks = raw.embedded_cue()?;
    if tracks.is_empty() {
        return None;
    }
    // If the embedded Vorbis CUESHEET *text* tag is present, it carries titles
    // AND offsets -> parse it like a sidecar (single-file) for richer metadata.
    if let Some(text) = raw.cuesheet()
        && let Ok(sheet) = cue::parse(text)
        && sheet.files.len() == 1
        && let Some(segs) = file_to_segments(
            &sheet.files[0],
            raw.sample_rate(),
            None,
            sheet.title.as_deref(),
            sheet.performer.as_deref(),
        )
    {
        return Some(segs);
    }
    // Otherwise build from the binary block's sample offsets, titled "Track NN".
    segments_from_embedded_tracks(tracks)
}

/// Build a segment table directly from the binary CUESHEET block's per-track
/// sample offsets (already samples; no CD-frame conversion). Gaps-appended,
/// first segment at 0 (HTOA fold), last to EOF; titles "Track NN"; cue: None.
fn segments_from_embedded_tracks(tracks: &[EmbeddedCueTrack]) -> Option<Vec<SegmentSpec>> {
    // Tracks come in file order from the binary block; assumed ascending by
    // start_sample (the block's own invariant).
    let n = tracks.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let t = &tracks[i];
        let start_sample = if i == 0 { 0 } else { t.start_sample };
        let end_sample = if i + 1 < n {
            tracks[i + 1].start_sample
        } else {
            0
        };
        let flags = if i == 0 && t.start_sample > 0 {
            SEGMENT_HTOA
        } else {
            0
        };
        out.push(SegmentSpec {
            start_sample,
            end_sample,
            cue_track: t.number,
            title: format!("Track {:02}", t.number),
            performer: None,
            album: None,
            album_artist: None,
            flags,
            cue: None,
        });
    }
    crate::segments::valid_segments(out)
}

/// Find a `.cue` in `audio`'s folder whose single FILE resolves to `audio`
/// (exact name, else same basename/different extension). As a last resort,
/// when the folder holds exactly one `.cue` AND `audio` is the folder's only
/// audio file, accept that cue (handles a cue renamed independently of its
/// image, without mis-segmenting an unrelated audio file sharing the folder).
fn find_sidecar_cue(audio: &Path) -> Option<(cue::CueSheet, PathBuf)> {
    let dir = audio.parent()?;
    let audio_name = audio.file_name()?.to_string_lossy().to_ascii_lowercase();
    let audio_stem = audio.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let mut cues: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue")))
        .collect();
    cues.sort();
    // First: a cue naming this file (by full name or by stem).
    for cue_path in &cues {
        let Ok(bytes) = std::fs::read(cue_path) else {
            continue;
        };
        let Ok(sheet) = cue::parse(&crate::cue_decode::decode_cue_bytes(&bytes)) else {
            continue;
        };
        let names_this = sheet.files.iter().any(|f| {
            let n = f.name.to_ascii_lowercase();
            n == audio_name
                || Path::new(&n)
                    .file_stem()
                    .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == audio_stem)
        });
        if names_this {
            return Some((sheet, cue_path.clone()));
        }
    }
    // Last resort: exactly one cue in the folder AND this audio file is the
    // folder's only audio file, accept it (handles renamed images). When
    // other audio files also live in the folder, a name/stem miss means the
    // cue genuinely belongs to a different file (or none), so don't guess.
    if let [only] = cues.as_slice() {
        let is_sole_audio_file = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(soul_audio_tags::side::is_audio_name)
            })
            .count()
            == 1;
        if is_sole_audio_file {
            let bytes = std::fs::read(only).ok()?;
            let sheet = cue::parse(&crate::cue_decode::decode_cue_bytes(&bytes)).ok()?;
            return Some((sheet, only.clone()));
        }
    }
    None
}

/// Convert one cue `FILE`'s audio tracks into a segment table at
/// `sample_rate`, gaps-appended (each track runs to the next track's `INDEX
/// 01`, the last to EOF). The first segment always starts at sample 0 so any
/// leading / hidden (HTOA) audio before track 1's `INDEX 01` is folded into
/// track 1, never dropped (and flagged [`SEGMENT_HTOA`]). Returns `None`
/// when the file has no playable audio tracks or the resulting table is
/// invalid (caller then keeps the file as one whole-file track).
pub(crate) fn file_to_segments(
    file: &CueFile,
    sample_rate: u32,
    cue: Option<PathBuf>,
    album: Option<&str>,
    album_artist: Option<&str>,
) -> Option<Vec<SegmentSpec>> {
    let ranges = file.ranges(sample_rate, None);
    if ranges.is_empty() {
        return None;
    }
    let n = ranges.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let r = &ranges[i];
        let track = &file.tracks[r.track];
        let start_sample = if i == 0 { 0 } else { r.start_frame };
        let end_sample = if i + 1 < n {
            ranges[i + 1].start_frame
        } else {
            0
        };
        let flags = if i == 0 && r.start_frame > 0 {
            SEGMENT_HTOA
        } else {
            0
        };
        let title = track
            .title
            .clone()
            .unwrap_or_else(|| format!("Track {:02}", track.number));
        out.push(SegmentSpec {
            start_sample,
            end_sample,
            cue_track: u8::try_from(track.number).ok()?, // >255 -> bail to whole-file
            title,
            performer: track.performer.clone(),
            album: album.map(str::to_owned),
            album_artist: album_artist.map(str::to_owned),
            flags,
            cue: cue.clone(),
        });
    }
    // Reject a table a malformed sheet could produce (non-ascending starts
    // give a zero-length middle range; duplicate TRACK numbers; etc.) so the
    // file falls back to one whole-file track instead of baking a broken
    // index.
    crate::segments::valid_segments(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_audio_playlist::cue;

    fn sheet(text: &str) -> cue::CueSheet {
        cue::parse(text).unwrap()
    }

    #[test]
    fn three_tracks_gaps_appended_at_44k() {
        // 2:00 and 4:00 boundaries; 44100*120 = 5_292_000, *240 = 10_584_000
        let s = sheet(
            "FILE \"a.flac\" WAVE\n\
            TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
            TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n\
            TRACK 03 AUDIO\n  TITLE \"Three\"\n  INDEX 01 04:00:00\n",
        );
        let segs = file_to_segments(&s.files[0], 44_100, None, None, None).unwrap();
        assert_eq!(segs.len(), 3);
        assert_eq!((segs[0].start_sample, segs[0].end_sample), (0, 5_292_000));
        assert_eq!(
            (segs[1].start_sample, segs[1].end_sample),
            (5_292_000, 10_584_000)
        );
        assert_eq!((segs[2].start_sample, segs[2].end_sample), (10_584_000, 0)); // 0 = to EOF
        assert_eq!(segs[0].cue_track, 1);
        assert_eq!(segs[0].title, "One");
    }

    #[test]
    fn htoa_folds_into_track_one_and_sets_flag() {
        let s = sheet(
            "FILE \"a.flac\" WAVE\n\
            TRACK 01 AUDIO\n  INDEX 00 00:00:00\n  INDEX 01 00:02:00\n\
            TRACK 02 AUDIO\n  INDEX 01 02:00:00\n", // t1 starts at 2s of audio
        );
        let segs = file_to_segments(&s.files[0], 44_100, None, None, None).unwrap();
        assert_eq!(
            segs[0].start_sample, 0,
            "leading HTOA audio folded into track 1, never dropped"
        );
        assert_eq!(
            segs[0].flags & soul_audio_catalog::SEGMENT_HTOA,
            soul_audio_catalog::SEGMENT_HTOA
        );
    }

    #[test]
    fn missing_title_becomes_track_nn() {
        let s = sheet("FILE \"a.flac\" WAVE\nTRACK 01 AUDIO\n  INDEX 01 00:00:00\n");
        let segs = file_to_segments(&s.files[0], 44_100, None, None, None).unwrap();
        assert_eq!(segs[0].title, "Track 01");
    }

    #[test]
    fn no_audio_tracks_returns_none() {
        let s = sheet("FILE \"a.bin\" BINARY\nTRACK 01 MODE1/2352\n  INDEX 01 00:00:00\n");
        assert!(file_to_segments(&s.files[0], 44_100, None, None, None).is_none());
    }

    #[test]
    fn boundary_math_at_48k_is_exact() {
        // 48000/75 = 640 samples/frame; 01:00:00 = 60s*75 = 4500 frames -> 2_880_000 samples
        let s = sheet(
            "FILE \"a.flac\" WAVE\n\
            TRACK 01 AUDIO\n  INDEX 01 00:00:00\n\
            TRACK 02 AUDIO\n  INDEX 01 01:00:00\n",
        );
        let segs = file_to_segments(&s.files[0], 48_000, None, None, None).unwrap();
        assert_eq!(segs[0].end_sample, 2_880_000);
    }

    #[test]
    fn disc_album_and_album_artist_are_set_on_every_segment() {
        let s = sheet(
            "FILE \"a.flac\" WAVE\n\
            TRACK 01 AUDIO\n  TITLE \"One\"\n  INDEX 01 00:00:00\n\
            TRACK 02 AUDIO\n  TITLE \"Two\"\n  INDEX 01 02:00:00\n",
        );
        let segs = file_to_segments(
            &s.files[0],
            44_100,
            None,
            Some("The Album"),
            Some("The Artist"),
        )
        .unwrap();
        assert!(
            segs.iter()
                .all(|seg| seg.album.as_deref() == Some("The Album")),
            "every segment carries the cue sheet's disc album"
        );
        assert!(
            segs.iter()
                .all(|seg| seg.album_artist.as_deref() == Some("The Artist")),
            "every segment carries the cue sheet's disc album artist"
        );
    }

    #[test]
    fn no_disc_album_leaves_segments_without_one() {
        let s = sheet("FILE \"a.flac\" WAVE\nTRACK 01 AUDIO\n  INDEX 01 00:00:00\n");
        let segs = file_to_segments(&s.files[0], 44_100, None, None, None).unwrap();
        assert_eq!(segs[0].album, None);
        assert_eq!(segs[0].album_artist, None);
    }
}
