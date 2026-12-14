//! Cue images without a cue parser: the [`Segmenter`] hook, segment tables
//! and how they are cached, virtual tracks, segment-uid carrying, and the
//! cue-image side rows (spec §4.1). Reconciliation of virtual tracks is
//! `identity::reconcile_segments`; the scan wires it up.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use soul_audio_catalog::{SideDetail, SideKind};
use soul_audio_index::build::CatalogInput;

use crate::walk::Walked;
use crate::{FileStamp, RawTrack, ScanCache, TrackIdentity, keys};

/// One virtual track of an image file, as a [`Segmenter`] reports it (cue
/// sheet TRACK + INDEX 01 positions, Phase 0c). Sample positions are per
/// channel at the image's sample rate.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SegmentSpec {
    pub start_sample: u64,
    /// `0` = to the end of the file.
    pub end_sample: u64,
    /// The cue sheet's TRACK number.
    pub cue_track: u8,
    pub title: String,
    /// The track's artist; `None` = the image's.
    pub performer: Option<String>,
    /// The cue sheet's disc `TITLE`; `None` = keep the image's own album.
    pub album: Option<String>,
    /// The cue sheet's disc `PERFORMER`; `None` = keep the image's own album artist.
    pub album_artist: Option<String>,
    /// `soul_audio_catalog::SEGMENT_*` bits.
    pub flags: u8,
    /// The cue sheet file (absolute); `None` for an embedded CUESHEET. A
    /// walked side file named here becomes a cue-image side row.
    pub cue: Option<PathBuf>,
}

/// Cuts an audio file into virtual tracks: `cut` returns `Some(table)` to
/// make the file an **image** (it is then never a whole-file track), `None`
/// to leave it a whole-file track. A table that is empty, or not ordered and
/// disjoint (sorted by start sample, cue TRACK numbers strictly rising, each
/// segment ending at or before the next starts, only the last running to the
/// end of the file, positions below 2^40), counts as `None`.
///
/// `cut` runs during the scan for a file read in that scan, a file whose
/// cached table's cue sheet changed or vanished, and every file in or below a
/// folder (up to, not including, the scan root) holding a new or changed
/// `.cue` — so a cue in the album root covers its disc folders. A cue file
/// elsewhere (named by a cue's `FILE` line from another folder) re-triggers
/// only through its own stamp once it is in a table (Phase 0c may widen
/// this). Otherwise the cached table is reused. `id` names the segmenter and
/// its version: when it differs from the one the cached tables were made
/// with, every file is segmented again (so a cache built with
/// [`Segmenter::NONE`] is re-cut once a real parser arrives).
#[derive(Clone, Copy)]
pub struct Segmenter<'a> {
    pub id: &'a str,
    pub cut: &'a (dyn Fn(&Path, &RawTrack) -> Option<Vec<SegmentSpec>> + Sync),
}

impl Segmenter<'static> {
    /// The default ([`scan_incremental`](crate::scan_incremental)): no file is an image.
    pub const NONE: Segmenter<'static> = Segmenter {
        id: "",
        cut: &no_segments,
    };
}

fn no_segments(_: &Path, _: &RawTrack) -> Option<Vec<SegmentSpec>> {
    None
}

/// A segment table entry as cached in the [`Metadata`]: the spec and the
/// stamp its cue sheet had when it was parsed (`None`: no cue file, or not
/// walked).
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct CachedSegment {
    pub(crate) spec: SegmentSpec,
    pub(crate) cue_stamp: Option<FileStamp>,
}

/// The identity of one virtual track of an image ([`TrackIdentity::segments`]).
/// Its audio key is derived (`keys::segment_key(image key, start_sample)`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SegmentIdentity {
    pub uid: u32,
    pub start_sample: u64,
    pub cue_track: u8,
    pub duration_ms: u32,
    /// Ghost snapshot.
    pub title: String,
    pub artist: String,
}

/// A segment of an image that vanished (with its image) or was dropped
/// from its image's table.
pub(crate) struct SegGone<'a> {
    /// The image's (last) path.
    pub(crate) path: &'a Path,
    pub(crate) image: &'a TrackIdentity,
    pub(crate) seg: &'a SegmentIdentity,
}

impl SegGone<'_> {
    pub(crate) fn key(&self) -> u64 {
        keys::segment_key(self.image.audio_key, self.seg.start_sample)
    }
}

fn is_cue_sheet(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue"))
}

/// Every file's segment table (`None`: a whole-file track), reusing the
/// cached one unless the file was read in this scan, the cached tables were
/// made by another segmenter, its cue sheet's stamp changed (or it
/// vanished), or a folder from its own up to the scan root (exclusive) has a
/// new or changed `.cue` (see [`Segmenter`]).
pub(crate) fn segment_tables(
    current: &[(PathBuf, FileStamp)],
    raw: &[RawTrack],
    from_cache: &[bool],
    walked: &Walked,
    root: &Path,
    prior: &ScanCache,
    segmenter: Segmenter<'_>,
) -> Vec<Option<Vec<CachedSegment>>> {
    let same_segmenter = prior.metadata.segmenter == segmenter.id;
    let pmeta = &prior.metadata.entries;
    let side_stamp: HashMap<&Path, FileStamp> =
        walked.side.iter().map(|(p, s)| (p.as_path(), *s)).collect();
    let cue_dirs: HashSet<&Path> = walked
        .side
        .iter()
        .filter(|(p, s)| {
            is_cue_sheet(p) && prior.metadata.sides.get(p).is_none_or(|(old, _)| old != s)
        })
        .filter_map(|(p, _)| p.parent())
        .collect();
    let stamp_of_cue = |c: &SegmentSpec| c.cue.as_deref().and_then(|q| side_stamp.get(q).copied());
    current
        .iter()
        .enumerate()
        .map(|(i, (p, _))| {
            let cached = pmeta
                .get(p)
                .filter(|_| from_cache[i] && same_segmenter)
                .map(|e| &e.segments);
            let stale = cached.is_some_and(|c| {
                c.iter()
                    .any(|s| s.spec.cue.is_some() && stamp_of_cue(&s.spec) != s.cue_stamp)
            });
            let in_cue_dir = p
                .ancestors()
                .skip(1)
                .take_while(|d| *d != root)
                .any(|d| cue_dirs.contains(d));
            if cached.is_none() || stale || in_cue_dir {
                let table = valid_segments((segmenter.cut)(p, &raw[i])?)?;
                Some(
                    table
                        .into_iter()
                        .map(|spec| CachedSegment {
                            cue_stamp: stamp_of_cue(&spec),
                            spec,
                        })
                        .collect(),
                )
            } else {
                cached.filter(|c| !c.is_empty()).cloned()
            }
        })
        .collect()
}

/// The table sorted by start sample if it is non-empty, ordered and
/// disjoint (the baker's rules, see [`Segmenter`]); else `None`.
pub(crate) fn valid_segments(mut v: Vec<SegmentSpec>) -> Option<Vec<SegmentSpec>> {
    const LIMIT: u64 = soul_audio_index::layout::SEGMENT_SAMPLE_LIMIT;
    v.sort_by_key(|s| s.start_sample);
    let own = |s: &SegmentSpec| {
        s.start_sample < LIMIT
            && s.end_sample < LIMIT
            && (s.end_sample == 0 || s.end_sample > s.start_sample)
    };
    let ordered = v.windows(2).all(|p| {
        p[0].end_sample != 0
            && p[0].end_sample <= p[1].start_sample
            && p[0].cue_track < p[1].cue_track
    });
    (!v.is_empty() && v.iter().all(own) && ordered).then_some(v)
}

/// A virtual track's length: its sample range at the image's rate (to the
/// image's end for `end_sample == 0`); `0` when the rate is unknown.
pub(crate) fn segment_duration_ms(spec: &SegmentSpec, image: &RawTrack) -> u32 {
    let rate = u64::from(image.sample_rate);
    if rate == 0 {
        return 0;
    }
    let ms = if spec.end_sample != 0 {
        (spec.end_sample - spec.start_sample).saturating_mul(1000) / rate
    } else {
        u64::from(image.duration_ms).saturating_sub(spec.start_sample.saturating_mul(1000) / rate)
    };
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// The track row of one segment of `image`: the image's tags with the
/// segment's title, performer (else the image's artist), cue TRACK as track
/// number, length and virtual audio key. The image's recording MBID names
/// the whole file, so a virtual track has none.
pub(crate) fn virtual_track(image: &RawTrack, spec: &SegmentSpec) -> RawTrack {
    let mut v = image.clone();
    // The cue sheet is authoritative for the fields it supplies, so clear their
    // path-inference provenance: the folder-refinement pass in `build_catalog`
    // must not overwrite a cue title/track with the image's own path inference.
    v.title = spec.title.clone();
    v.provenance.clear(crate::infer::FieldMask::TITLE);
    if let Some(p) = &spec.performer {
        v.artist_name = p.clone();
        v.artist_sort = None;
        v.provenance.clear(crate::infer::FieldMask::ARTIST);
        // Re-derive the track credit from the segment performer: the cloned
        // image credit is the whole file's, not this cue track's.
        v.track_credits = crate::artist_credit::credits_from(Some(p), &[]);
    }
    if let Some(a) = &spec.album {
        v.album_name = a.clone();
        v.provenance.clear(crate::infer::FieldMask::ALBUM);
    }
    if let Some(aa) = &spec.album_artist {
        v.album_artist_name = aa.clone();
        v.album_artist_sort = None;
        v.provenance.clear(crate::infer::FieldMask::ALBUM_ARTIST);
    }
    v.track_no = u16::from(spec.cue_track);
    v.provenance.clear(crate::infer::FieldMask::TRACK);
    v.duration_ms = segment_duration_ms(spec, image);
    v.audio_key = keys::segment_key(image.audio_key, spec.start_sample);
    v.mbid = String::new();
    v
}

/// Segment uids carried from an image's old table to its new one: equal
/// start sample first, then equal cue TRACK, one-to-one, in table order.
/// `out[new] = Some(old index)`.
pub(crate) fn carry_segments(new: &[CachedSegment], old: &[SegmentIdentity]) -> Vec<Option<usize>> {
    let mut out = vec![None; new.len()];
    let mut used = vec![false; old.len()];
    let rules: [fn(&SegmentSpec, &SegmentIdentity) -> bool; 2] = [
        |n, o| n.start_sample == o.start_sample,
        |n, o| n.cue_track == o.cue_track,
    ];
    for rule in rules {
        for (n, slot) in new.iter().zip(out.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            if let Some(k) = (0..old.len()).find(|&k| !used[k] && rule(&n.spec, &old[k])) {
                used[k] = true;
                *slot = Some(k);
            }
        }
    }
    out
}

/// Point each virtual track at its cue sheet's side row (`cues[track]`) and
/// make that row a cue-image row naming them. Skipped — the tracks keep no
/// cue, the row its classification — when the cue is not a side row of the
/// tracks' album, drives more than 255 tracks, or its tracks would not be
/// consecutive in TrackId order (another track of the album sorts between
/// them: within an album TrackIds follow disc, track number, input order).
pub(crate) fn link_cues(input: &mut CatalogInput, side_paths: &[PathBuf], cues: &[Option<&Path>]) {
    let row_of: HashMap<&Path, usize> = side_paths
        .iter()
        .enumerate()
        .map(|(k, p)| (p.as_path(), k))
        .collect();
    let mut drives: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (t, cue) in cues.iter().enumerate() {
        if let Some(&row) = cue.and_then(|c| row_of.get(c)) {
            drives.entry(row).or_default().push(t);
        }
    }
    if drives.is_empty() {
        return;
    }
    let albums: HashSet<u32> = drives
        .values()
        .flat_map(|m| m.iter().map(|&t| input.tracks[t].album))
        .collect();
    let mut by_album: HashMap<u32, Vec<usize>> = HashMap::new();
    for (k, t) in input.tracks.iter().enumerate() {
        if albums.contains(&t.album) {
            by_album.entry(t.album).or_default().push(k);
        }
    }
    for v in by_album.values_mut() {
        v.sort_by_key(|&k| (input.tracks[k].disc_no, input.tracks[k].track_no, k));
    }
    for (row, members) in drives {
        let album = input.tracks[members[0]].album;
        let same_album = input.side_files[row].album == album
            && members.iter().all(|&m| input.tracks[m].album == album);
        let Ok(count) = u8::try_from(members.len()) else {
            continue;
        };
        if !same_album {
            continue;
        }
        let set: HashSet<usize> = members.iter().copied().collect();
        let order = &by_album[&album];
        let pos: Vec<usize> = (0..order.len())
            .filter(|&p| set.contains(&order[p]))
            .collect();
        if pos[pos.len() - 1] - pos[0] + 1 != pos.len() {
            continue;
        }
        let sf = &mut input.side_files[row];
        sf.kind = SideKind::Info;
        sf.detail = SideDetail::CueImage {
            first_track: order[pos[0]] as u32,
            count,
        };
        for &m in &members {
            if let Some(s) = &mut input.tracks[m].segment {
                s.cue_side = Some(row as u32);
            }
        }
    }
}
