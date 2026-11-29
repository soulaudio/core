//! v9 surface of `MultiCatalog`: checked packing, the k = 1 fast path,
//! persistent references, and routing of every v9 `Catalog` accessor.

use soul_audio_catalog::{
    AlbumId, AlbumRec, ArtistId, BrowseAxis, Catalog, CatalogError, CatalogInvalidate, FolderId,
    FolderRec, GenreId, GhostRec, Invalidate, JournalRec, LYRICS_SYNCED, LoudnessRec, NO_FOLDER,
    PlaylistId, SEGMENT_HTOA, SideDetail, SideFileRec, SideKind, SideRole, StrRef, TrackId,
    TrackRec,
};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{
    AlbumMeta, CatalogInput, FolderInput, GhostInput, SegmentInput, SideFileInput, TrackInput,
    write_index,
};
#[allow(deprecated)]
use soul_audio_multicatalog::PersistentRef;
use soul_audio_multicatalog::{MAX_LOCAL_ID, MultiCatalog, TrackRef, pack, try_pack, unpack};

fn bake(input: &CatalogInput) -> IndexReader<SliceSource<'static>> {
    let b: &'static [u8] = Box::leak(write_index(input).unwrap().into_boxed_slice());
    IndexReader::new(SliceSource::new(b))
}

fn member(source_uid: u64, title: &str, uid: u32) -> Box<dyn CatalogInvalidate + Send> {
    let input = CatalogInput {
        tracks: vec![TrackInput {
            title: title.into(),
            folder: 1,
            disc_no: 1,
            track_no: 1,
            file_name: format!("01 - {title}.flac"),
            uid,
            ..Default::default()
        }],
        artists: vec!["A".into()],
        genres: vec!["G".into()],
        albums: vec![AlbumMeta {
            title: "X".into(),
            folder: 1,
            disc_count: 1,
            ..Default::default()
        }],
        folders: vec![
            FolderInput::default(),
            FolderInput {
                path: "X".into(),
                parent: 0,
            },
        ],
        ghosts: vec![GhostInput {
            uid: uid + 100,
            name: "gone.flac".into(),
            folder: 1,
            ..Default::default()
        }],
        source_uid,
        ..Default::default()
    };
    Box::new(bake(&input))
}

#[test]
fn packing_is_checked() {
    assert_eq!(try_pack(1, MAX_LOCAL_ID).map(unpack), Ok((1, MAX_LOCAL_ID)));
    assert_eq!(try_pack(1, MAX_LOCAL_ID + 1), Err(CatalogError::Overflow));
    assert_eq!(try_pack(16, 0), Err(CatalogError::Overflow));
    assert!(std::panic::catch_unwind(|| pack(0, MAX_LOCAL_ID + 1)).is_err());
}

#[test]
fn a_single_source_is_never_materialized() {
    let multi = MultiCatalog::new(vec![member(7, "Solo", 1)]);
    assert_eq!(multi.order(BrowseAxis::Title, 0), Ok(pack(0, 0)));
    assert_eq!(multi.order(BrowseAxis::ArtistAlbumTrack, 0), Ok(pack(0, 0)));
    assert_eq!(multi.cached_axes(), 0);
    assert_eq!(multi.source_uid(), 7);
}

#[test]
fn persistent_refs_round_trip_across_sources() {
    let multi = MultiCatalog::new(vec![member(7, "One", 5), member(9, "Two", 5)]);
    let id = pack(1, 0);
    let r = multi.persistent_ref(id).unwrap();
    assert_eq!(
        r,
        TrackRef {
            source_uid: 9,
            uid: 5
        }
    );
    assert_eq!(multi.resolve_persistent(r), Some(id));
    assert_eq!(
        multi.resolve_persistent(TrackRef {
            source_uid: 8,
            uid: 5
        }),
        None
    );
    assert_eq!(
        multi.id_for_uid(5),
        None,
        "a bare uid is ambiguous across sources"
    );
    assert_eq!(multi.source_uid(), 0);
}

#[test]
fn ghosts_and_journal_route_with_packed_refs() {
    let multi = MultiCatalog::new(vec![member(7, "One", 5), member(9, "Two", 6)]);
    assert_eq!(multi.ghost_count(), 2);
    let g = multi.ghost(1).unwrap();
    assert_eq!(
        (g.uid, unpack(g.folder).0, unpack(g.name.off).0),
        (106, 1, 1)
    );
    let mut b = [0u8; 32];
    let n = multi.resolve_str(g.name, &mut b).unwrap();
    assert_eq!(&b[..n], b"gone.flac");
    assert_eq!(multi.ghost(2), Err(CatalogError::OutOfRange));
}

/// A member whose string offsets exceed the 28-bit payload: reads must fail
/// loudly, never return a masked (wrong-source) ref.
struct Huge;
impl Catalog for Huge {
    fn track_count(&self) -> u32 {
        1
    }
    fn album_count(&self) -> u32 {
        0
    }
    fn artist_count(&self) -> u32 {
        0
    }
    fn genre_count(&self) -> u32 {
        0
    }
    fn track(&self, id: TrackId) -> Result<TrackRec, CatalogError> {
        Ok(TrackRec {
            id,
            title: StrRef {
                off: 1 << 28,
                len: 1,
            },
            ..Default::default()
        })
    }
    fn album(&self, _: AlbumId) -> Result<AlbumRec, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn artist_name(&self, _: ArtistId, _: &mut [u8]) -> Result<usize, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn genre_name(&self, _: GenreId, _: &mut [u8]) -> Result<usize, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn resolve_str(&self, _: StrRef, _: &mut [u8]) -> Result<usize, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn order_len(&self, _: BrowseAxis) -> u32 {
        1
    }
    fn order(&self, _: BrowseAxis, i: u32) -> Result<TrackId, CatalogError> {
        Ok(i)
    }
    fn album_track(&self, _: AlbumId, _: u32) -> Result<TrackId, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn album_track_count(&self, _: AlbumId) -> u32 {
        0
    }
    fn folder_count(&self) -> u32 {
        0
    }
    fn folder(&self, _: FolderId) -> Result<FolderRec, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn folder_path(&self, _: FolderId, _: &mut [u8]) -> Result<usize, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn file_name(&self, _: TrackId, _: &mut [u8]) -> Result<usize, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn playlist_count(&self) -> u32 {
        0
    }
    fn playlist_name(&self, _: PlaylistId, _: &mut [u8]) -> Result<usize, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
    fn playlist_len(&self, _: PlaylistId) -> u32 {
        0
    }
    fn playlist_track(&self, _: PlaylistId, _: u32) -> Result<TrackId, CatalogError> {
        Err(CatalogError::OutOfRange)
    }
}

// `Huge` has nothing cached — a no-op keeps it usable as a `MultiCatalog`
// member (same pattern as `impl Invalidate for SliceSource`).
impl Invalidate for Huge {
    fn invalidate_all(&mut self) {}
    fn invalidate_range(&mut self, _lo: u64, _hi: u64) {}
}

#[test]
fn oversized_offsets_error_instead_of_masking() {
    let multi = MultiCatalog::new(vec![Box::new(Huge)]);
    assert_eq!(multi.track(0), Err(CatalogError::Overflow));
}

// --- Every v9 accessor routes through the aggregate -------------------------

const MB_A: &str = "0b1e5b0a-1111-4222-8333-444455556666";
const MB_B: &str = "9f1e5b0a-1111-4222-8333-444455556666";

/// A source with every v9 feature: uids, audio keys, album uids, MBIDs,
/// loudness, a disc subtitle, side files (image, lyrics paired with a track,
/// cue-image driving virtual tracks), ghosts (in a folder and folderless) and a
/// journal. Both sources share the same shape — hence the same local ids — but
/// differ in every value (`tag`, `base`), so a mis-routed or default answer is
/// visible.
fn rich(source_uid: u64, tag: &str, base: u32) -> CatalogInput {
    let reg = |n: u16| TrackInput {
        title: format!("{tag} Song {n}"),
        album: 0,
        folder: 1,
        disc_no: 1,
        track_no: n,
        file_name: format!("{n:02} - {tag} Song {n}.flac"),
        uid: base + u32::from(n),
        audio_key: u64::from(base) * 1000 + u64::from(n),
        mbid: if n == 1 { MB_A.into() } else { MB_B.into() },
        disc_subtitle: format!("{tag} disc"),
        loudness: (n == 1).then_some(LoudnessRec {
            integrated_lufs: -(base as f32) / 10.0,
            lra: 5.0,
            true_peak_dbtp: -1.0,
            plr: 9.0,
            dr: 11.0,
        }),
        ..Default::default()
    };
    let seg = |n: u8, start: u64, end: u64| TrackInput {
        title: format!("{tag} Part {n}"),
        album: 1,
        folder: 2,
        disc_no: 1,
        track_no: u16::from(n),
        file_name: format!("{tag} Image.flac"),
        uid: base + 10 + u32::from(n),
        segment: Some(SegmentInput {
            start_sample: start,
            end_sample: end,
            cue_track: n,
            cue_side: Some(2),
            flags: if n == 1 { SEGMENT_HTOA } else { 0 },
        }),
        ..Default::default()
    };
    CatalogInput {
        tracks: vec![reg(1), reg(2), seg(1, 0, 44_100), seg(2, 44_100, 0)],
        artists: vec![format!("{tag} Artist")],
        artist_sorts: vec![format!("Artist, {tag}")],
        genres: vec![format!("{tag} Genre")],
        albums: vec![
            AlbumMeta {
                title: format!("{tag} Regular"),
                folder: 1,
                disc_count: 1,
                mb_album_id: MB_A.into(),
                uid: base + 50,
                ..Default::default()
            },
            AlbumMeta {
                title: format!("{tag} Image"),
                folder: 2,
                disc_count: 1,
                mb_album_id: MB_B.into(),
                uid: base + 51,
                ..Default::default()
            },
        ],
        folders: vec![
            FolderInput::default(),
            FolderInput {
                path: format!("{tag}-reg"),
                parent: 0,
            },
            FolderInput {
                path: format!("{tag}-img"),
                parent: 0,
            },
        ],
        side_files: vec![
            SideFileInput {
                album: 0,
                name: format!("{tag} front.jpg"),
                kind: SideKind::Image,
                role: SideRole::Front,
                size: u64::from(base),
                detail: SideDetail::Image {
                    format: None,
                    width: 500,
                    height: 500,
                },
                ..Default::default()
            },
            SideFileInput {
                album: 0,
                name: format!("01 - {tag} Song 1.lrc"),
                kind: SideKind::Lyrics,
                detail: SideDetail::Lyrics {
                    track: Some(0),
                    flags: LYRICS_SYNCED,
                },
                ..Default::default()
            },
            SideFileInput {
                album: 1,
                name: format!("{tag} Image.cue"),
                kind: SideKind::Info,
                detail: SideDetail::CueImage {
                    first_track: 2,
                    count: 2,
                },
                ..Default::default()
            },
        ],
        ghosts: vec![
            GhostInput {
                uid: base + 90,
                name: format!("{tag} lost.flac"),
                folder: 1,
                title: format!("{tag} Lost"),
                ..Default::default()
            },
            GhostInput {
                uid: base + 91,
                name: format!("{tag}-gone/x.flac"),
                ..Default::default()
            },
        ],
        journal: vec![
            (format!("{tag}/old1.flac"), format!("{tag}/new1.flac")),
            (format!("{tag}/old2.flac"), format!("{tag}/new2.flac")),
        ],
        source_uid,
        ..Default::default()
    }
}

fn rp(s: u32, r: StrRef) -> StrRef {
    StrRef {
        off: pack(s, r.off),
        len: r.len,
    }
}

fn rp_side(s: u32, mut r: SideFileRec) -> SideFileRec {
    r.album = pack(s, r.album);
    r.name = rp(s, r.name);
    r.detail = match r.detail {
        SideDetail::Lyrics { track, flags } => SideDetail::Lyrics {
            track: track.map(|t| pack(s, t)),
            flags,
        },
        SideDetail::CueImage { first_track, count } => SideDetail::CueImage {
            first_track: pack(s, first_track),
            count,
        },
        d => d,
    };
    r
}

fn rp_ghost(s: u32, mut g: GhostRec) -> GhostRec {
    if g.folder != NO_FOLDER {
        g.folder = pack(s, g.folder);
    }
    g.name = rp(s, g.name);
    g.title = rp(s, g.title);
    g.artist = rp(s, g.artist);
    g.album = rp(s, g.album);
    g
}

fn rp_journal(s: u32, j: JournalRec) -> JournalRec {
    JournalRec {
        old: rp(s, j.old),
        new: rp(s, j.new),
    }
}

fn text(f: impl Fn(&mut [u8]) -> Result<usize, CatalogError>) -> Result<String, CatalogError> {
    let mut b = [0u8; 256];
    let n = f(&mut b)?;
    Ok(String::from_utf8_lossy(&b[..n]).into_owned())
}

/// Fails if any `Catalog` accessor is left at its trait default for
/// `MultiCatalog`: every answer must equal the owning member's (re-packed),
/// and every accessor must be non-default for at least one id.
#[test]
fn every_v9_accessor_routes_to_the_owning_member() {
    let inputs = [rich(7, "a", 100), rich(9, "b", 200)];
    let members: Vec<_> = inputs.iter().map(bake).collect();
    let multi = MultiCatalog::new(inputs.iter().map(|i| Box::new(bake(i)) as _).collect());

    let mut seen = std::collections::BTreeSet::new();
    let mut hit = |name: &'static str, non_default: bool| {
        if non_default {
            seen.insert(name);
        }
    };

    for (s, m) in members.iter().enumerate() {
        let s = s as u32;
        for t in 0..m.track_count() {
            let id = pack(s, t);
            assert_eq!(multi.track_uid(id), m.track_uid(t), "track_uid {s}/{t}");
            hit("track_uid", m.track_uid(t).is_some());
            assert_eq!(multi.audio_key(id), m.audio_key(t), "audio_key {s}/{t}");
            hit("audio_key", m.audio_key(t).is_some());
            assert_eq!(multi.mbid(id), m.mbid(t), "mbid {s}/{t}");
            hit("mbid", m.mbid(t).is_some());
            assert_eq!(multi.loudness(id), m.loudness(t), "loudness {s}/{t}");
            hit("loudness", m.loudness(t).is_some());
            assert_eq!(multi.segment(id), m.segment(t), "segment {s}/{t}");
            hit("segment", m.segment(t).is_some());
            assert_eq!(multi.is_segmented(id), m.is_segmented(t));
            hit("is_segmented", m.is_segmented(t));
            assert_eq!(
                multi.lyrics_for(id),
                m.lyrics_for(t).map(|r| rp_side(s, r)),
                "lyrics_for {s}/{t}"
            );
            hit("lyrics_for", m.lyrics_for(t).is_some());
            let name = text(|b| m.file_name(t, b)).unwrap();
            assert_eq!(text(|b| multi.file_name(id, b)).unwrap(), name);
            hit("file_name", true);
            // Locators: the folder paths differ per source, so each resolves
            // in its own member only.
            let rec = m.track(t).unwrap();
            let path = text(|b| m.folder_path(rec.folder, b)).unwrap();
            assert_eq!(
                text(|b| multi.folder_path(pack(s, rec.folder), b)).unwrap(),
                path
            );
            hit("folder_path", true);
            let key = format!("{path}/{name}").to_lowercase();
            let cue = m.segment(t).map(|sg| sg.cue_track);
            let want = m.resolve_locator_at(&key, cue).map(|l| pack(s, l));
            assert_eq!(want, Some(id), "fixture: every track has a locator");
            assert_eq!(multi.resolve_locator_at(&key, cue), want);
            hit("resolve_locator_at", cue.is_some());
            assert_eq!(
                multi.resolve_locator(&key),
                m.resolve_locator(&key).map(|l| pack(s, l))
            );
            hit("resolve_locator", m.resolve_locator(&key).is_some());
            assert_eq!(multi.id_for_uid(m.track_uid(t).unwrap()), None);
        }
        for a in 0..m.album_count() {
            let id = pack(s, a);
            assert_eq!(multi.album_uid(id), m.album_uid(a), "album_uid {s}/{a}");
            hit("album_uid", m.album_uid(a).is_some());
            assert_eq!(multi.album_mbid(id), m.album_mbid(a));
            hit("album_mbid", m.album_mbid(a).is_some());
            let disc = m.disc(a, 1).unwrap();
            let mut want = disc;
            want.album = pack(s, want.album);
            want.subtitle = rp(s, want.subtitle);
            assert_eq!(multi.disc(id, 1), Ok(want));
            hit("disc", disc.subtitle.len > 0);
            assert_eq!(multi.side_file_count(id), m.side_file_count(a));
            hit("side_file_count", m.side_file_count(a) > 0);
            for i in 0..m.side_file_count(a) {
                let f = m.side_file(a, i).unwrap();
                assert_eq!(multi.side_file(id, i), Ok(rp_side(s, f)));
                hit("side_file", true);
                hit(
                    "side_file:cue_image",
                    matches!(f.detail, SideDetail::CueImage { .. }),
                );
            }
            assert_eq!(
                multi.side_file(id, m.side_file_count(a)),
                Err(CatalogError::OutOfRange)
            );
        }
        let ar = text(|b| m.artist_sort_name(0, b)).unwrap();
        assert_eq!(text(|b| multi.artist_sort_name(pack(s, 0), b)).unwrap(), ar);
        let g = text(|b| m.genre_name(0, b)).unwrap();
        assert_eq!(text(|b| multi.genre_name(pack(s, 0), b)).unwrap(), g);
    }

    // Ghosts and journal: concatenated in source order, refs re-packed.
    let (mut gi, mut ji) = (0u32, 0u32);
    for (s, m) in members.iter().enumerate() {
        let s = s as u32;
        for i in 0..m.ghost_count() {
            let g = m.ghost(i).unwrap();
            assert_eq!(multi.ghost(gi), Ok(rp_ghost(s, g)), "ghost {gi}");
            assert_eq!(
                text(|b| multi.resolve_str(multi.ghost(gi).unwrap().name, b)).unwrap(),
                text(|b| m.resolve_str(g.name, b)).unwrap()
            );
            hit("ghost", true);
            hit("ghost:folderless", g.folder == NO_FOLDER);
            gi += 1;
        }
        for i in 0..m.journal_len() {
            let j = m.journal_entry(i).unwrap();
            assert_eq!(multi.journal_entry(ji), Ok(rp_journal(s, j)));
            assert_eq!(
                text(|b| multi.resolve_str(multi.journal_entry(ji).unwrap().new, b)).unwrap(),
                text(|b| m.resolve_str(j.new, b)).unwrap()
            );
            hit("journal_entry", true);
            ji += 1;
        }
    }
    assert_eq!(multi.ghost_count(), gi);
    hit("ghost_count", gi > 0);
    assert_eq!(multi.journal_len(), ji);
    hit("journal_len", ji > 0);
    assert_eq!(multi.ghost(gi), Err(CatalogError::OutOfRange));
    assert_eq!(multi.journal_entry(ji), Err(CatalogError::OutOfRange));

    // Persistent refs cover what `id_for_uid` cannot on an aggregate.
    for (s, m) in members.iter().enumerate() {
        for t in 0..m.track_count() {
            let id = pack(s as u32, t);
            let r = multi.persistent_ref(id).unwrap();
            assert_eq!(
                (r.source_uid, Some(r.uid)),
                (m.source_uid(), m.track_uid(t))
            );
            assert_eq!(multi.resolve_persistent(r), Some(id));
        }
    }
    assert_eq!(multi.source_uid(), 0, "an aggregate has no single source");
    let solo = MultiCatalog::new(vec![Box::new(bake(&inputs[1]))]);
    assert_eq!(solo.source_uid(), 9);
    hit("source_uid", solo.source_uid() != 0);
    assert_eq!(
        solo.id_for_uid(members[1].track_uid(0).unwrap()),
        None,
        "id_for_uid stays None (use resolve_persistent)"
    );

    let want = [
        "album_mbid",
        "album_uid",
        "audio_key",
        "disc",
        "file_name",
        "folder_path",
        "ghost",
        "ghost:folderless",
        "ghost_count",
        "is_segmented",
        "journal_entry",
        "journal_len",
        "loudness",
        "lyrics_for",
        "mbid",
        "resolve_locator",
        "resolve_locator_at",
        "segment",
        "side_file",
        "side_file:cue_image",
        "side_file_count",
        "source_uid",
        "track_uid",
    ];
    for w in want {
        assert!(
            seen.contains(w),
            "fixture never exercised {w} non-trivially"
        );
    }
}

#[test]
fn locators_route_to_one_source() {
    let multi = MultiCatalog::new(vec![
        Box::new(bake(&rich(7, "a", 100))),
        Box::new(bake(&rich(9, "b", 200))),
    ]);
    let key = "b-img/b image.flac";
    let id = multi.resolve_locator_at(key, Some(2)).unwrap();
    assert_eq!(unpack(id).0, 1);
    assert_eq!(multi.resolve_locator_in(1, key, Some(2)), Some(id));
    assert_eq!(multi.resolve_locator_in(0, key, Some(2)), None);
    assert_eq!(multi.resolve_locator_in(5, key, Some(2)), None);
    assert_eq!(
        multi.resolve_locator(key),
        None,
        "an image is no whole-file track"
    );
}

// --- Follow-up 1: ambiguous / stale refs, ghost + journal identity ---------

#[test]
fn a_duplicate_source_uid_never_resolves_to_another_members_track() {
    let multi = MultiCatalog::new(vec![member(42, "One", 5), member(42, "Two", 5)]);
    let r = multi.persistent_ref(pack(1, 0)).unwrap();
    assert_eq!(
        r,
        TrackRef {
            source_uid: 42,
            uid: 5
        }
    );
    assert_eq!(multi.resolve_persistent(r), None, "ambiguous source_uid");
    // One member with that source_uid among others still resolves.
    let multi = MultiCatalog::new(vec![member(41, "One", 5), member(42, "Two", 5)]);
    assert_eq!(multi.resolve_persistent(r), Some(pack(1, 0)));
}

#[test]
fn ghosts_and_journal_entries_name_their_source() {
    let multi = MultiCatalog::new(vec![
        Box::new(bake(&rich(7, "a", 100))),
        Box::new(bake(&rich(9, "b", 200))),
    ]);
    let refs: Vec<_> = (0..multi.ghost_count())
        .map(|i| multi.ghost_ref(i))
        .collect();
    let pr = |source_uid, uid| Some(TrackRef { source_uid, uid });
    assert_eq!(refs, [pr(7, 190), pr(7, 191), pr(9, 290), pr(9, 291)]);
    assert_eq!(multi.ghost_ref(multi.ghost_count()), None);
    let srcs: Vec<_> = (0..multi.journal_len())
        .map(|i| multi.journal_source(i))
        .collect();
    assert_eq!(srcs, [Some(7), Some(7), Some(9), Some(9)]);
    assert_eq!(multi.journal_source(multi.journal_len()), None);

    // An ephemeral source (source_uid 0) has no durable identity.
    let eph = MultiCatalog::new(vec![Box::new(bake(&rich(0, "a", 100)))]);
    assert_eq!(eph.ghost_ref(0), None);
    assert_eq!(eph.journal_source(0), None);
}

#[test]
fn stale_refs_resolve_to_none() {
    let (a, b) = (rich(7, "a", 100), rich(9, "b", 200));
    let multi = MultiCatalog::new(vec![Box::new(bake(&a)), Box::new(bake(&b))]);
    // A ghosted uid is no live track.
    let ghost = multi.ghost_ref(0).unwrap();
    assert_eq!(multi.resolve_persistent(ghost), None);
    // A ref into a source that is no longer selected.
    let r = multi.persistent_ref(pack(0, 0)).unwrap();
    assert_eq!(multi.resolve_persistent(r), Some(pack(0, 0)));
    let without_a = MultiCatalog::new(vec![Box::new(bake(&b))]);
    assert_eq!(without_a.resolve_persistent(r), None);
}

#[test]
fn the_same_relative_path_in_two_sources_resolves_first_wins() {
    let mk = |s: u64, title: &str| CatalogInput {
        tracks: vec![TrackInput {
            title: title.into(),
            file_name: "01.flac".into(),
            uid: 1,
            folder: 0,
            disc_no: 1,
            track_no: 1,
            ..Default::default()
        }],
        artists: vec!["A".into()],
        genres: vec!["G".into()],
        albums: vec![AlbumMeta {
            title: "X".into(),
            disc_count: 1,
            ..Default::default()
        }],
        folders: vec![FolderInput {
            path: "Artist/Album".into(),
            parent: NO_FOLDER,
        }],
        source_uid: s,
        ..Default::default()
    };
    let multi = MultiCatalog::new(vec![
        Box::new(bake(&mk(1, "one"))),
        Box::new(bake(&mk(2, "two"))),
    ]);
    let key = "artist/album/01.flac";
    assert_eq!(multi.resolve_locator(key), Some(pack(0, 0)), "first wins");
    assert_eq!(multi.resolve_locator_at(key, None), Some(pack(0, 0)));
    assert_eq!(multi.resolve_locator_in(1, key, None), Some(pack(1, 0)));
}

#[test]
#[allow(deprecated)]
fn persistent_ref_is_the_catalog_track_ref() {
    let r: soul_audio_catalog::TrackRef = PersistentRef {
        source_uid: u64::MAX,
        uid: 7,
    };
    assert_eq!(r.to_string(), "ffffffffffffffff:7");
    assert_eq!("ffffffffffffffff:7".parse(), Ok(r));
}
