//! Optional v9 sections: present only when used, exact round trip.
#![cfg(feature = "build")]

use soul_audio_catalog::{
    AudioKey, Catalog, CatalogError, FLAG_HAS_INFERRED, GhostReason, ImageFormat, InfoKind,
    LYRICS_SYNCED, LoudnessRec, Mbid, NO_FOLDER, SideDetail, SideKind, SideRole, StrRef,
};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{
    AlbumMeta, BakeError, CatalogInput, FolderInput, GhostInput, SideFileInput, TrackInput,
    write_index,
};
use soul_audio_index::layout::tag;

const MB: &str = "0b1e5b0a-1111-4222-8333-444455556666";

fn base() -> CatalogInput {
    let tr = |title: &str, album: u32, n: u16, uid: u32| TrackInput {
        title: title.into(),
        album,
        folder: 1,
        disc_no: 1,
        track_no: n,
        file_name: format!("{n:02} - {title}.flac"),
        uid,
        ..Default::default()
    };
    CatalogInput {
        tracks: vec![tr("B", 1, 1, 30), tr("A", 0, 1, 10), tr("C", 0, 2, 20)],
        artists: vec!["X".into()],
        genres: vec!["G".into()],
        albums: vec![
            AlbumMeta {
                title: "One".into(),
                folder: 1,
                disc_count: 1,
                ..Default::default()
            },
            AlbumMeta {
                title: "Two".into(),
                folder: 1,
                disc_count: 1,
                ..Default::default()
            },
        ],
        folders: vec![
            FolderInput::default(),
            FolderInput {
                path: "X".into(),
                parent: 0,
            },
        ],
        ..Default::default()
    }
}

fn bake(i: &CatalogInput) -> IndexReader<SliceSource<'static>> {
    IndexReader::new(SliceSource::new(Box::leak(
        write_index(i).unwrap().into_boxed_slice(),
    )))
}

fn s(r: &impl Catalog, x: StrRef) -> String {
    let mut b = vec![0u8; usize::from(x.len)];
    r.resolve_str(x, &mut b).unwrap();
    String::from_utf8(b).unwrap()
}

/// An artist's entity key, or `None` when the accessor reports no key (len 0).
fn ek(r: &impl Catalog, id: u32) -> Option<String> {
    let mut b = [0u8; 128];
    let n = r.artist_entity_key(id, &mut b).unwrap();
    (n > 0).then(|| String::from_utf8(b[..n].to_vec()).unwrap())
}

#[test]
fn artist_entity_keys_round_trip_and_are_optional() {
    // Present: the dense per-artist key section round-trips by artist id.
    let mut i = base();
    i.artists = vec!["The Beatles".into(), "C418".into()];
    i.artist_entity_keys = vec!["name:beatles".into(), format!("mbid:{MB}")];
    let r = bake(&i);
    assert!(
        r.section_len(tag::ARTIST_ENTITY_KEYS).is_some(),
        "the section is present when keys are baked"
    );
    assert_eq!(ek(&r, 0).as_deref(), Some("name:beatles"));
    assert_eq!(ek(&r, 1), Some(format!("mbid:{MB}")));

    // Absent: no keys -> no section, and the accessor reports none (len 0) so a
    // consumer falls back to grouping by the artist name.
    let mut j = base();
    j.artist_entity_keys.clear();
    let r2 = bake(&j);
    assert_eq!(r2.section_len(tag::ARTIST_ENTITY_KEYS), None);
    assert_eq!(ek(&r2, 0), None);
}

#[test]
fn track_provenance_round_trips_and_is_optional() {
    // Record (ArtistAlbumTrack) order: album One (A, C) then Two (B), so the
    // baked TrackIds are 0 = "A" (tracks[1]), 1 = "C" (tracks[2]), 2 = "B"
    // (tracks[0]), the same mapping the uid test relies on.
    let mut i = base();
    // "A": TITLE | ALBUM inferred from the path; FLAG_HAS_INFERRED set alongside.
    i.tracks[1].provenance = 0b0000_0101;
    i.tracks[1].flags |= FLAG_HAS_INFERRED;
    // "B": DISC inferred.
    i.tracks[0].provenance = 0b0100_0000;
    i.tracks[0].flags |= FLAG_HAS_INFERRED;
    // "C" (tracks[2]) keeps provenance 0 and no inferred flag.
    let r = bake(&i);
    assert!(
        r.section_len(tag::TRACK_PROVENANCE).is_some(),
        "the section is present when any track has a non-zero mask"
    );
    assert_eq!(r.track(0).unwrap().provenance, 0b0000_0101);
    assert_eq!(r.track(1).unwrap().provenance, 0);
    assert_eq!(r.track(2).unwrap().provenance, 0b0100_0000);
    // FLAG_HAS_INFERRED rides the flags byte and is independent of the mask: set
    // on the two inferred tracks, clear on the third.
    assert_ne!(r.track(0).unwrap().flags & FLAG_HAS_INFERRED, 0);
    assert_ne!(r.track(2).unwrap().flags & FLAG_HAS_INFERRED, 0);
    assert_eq!(r.track(1).unwrap().flags & FLAG_HAS_INFERRED, 0);

    // Absent: an all-zero-provenance catalog omits the section entirely, yet
    // every track still reads back a provenance of 0.
    let r2 = bake(&base());
    assert_eq!(r2.section_len(tag::TRACK_PROVENANCE), None);
    for id in 0..r2.track_count() {
        assert_eq!(r2.track(id).unwrap().provenance, 0, "track {id}");
    }
}

#[test]
fn track_confidence_round_trips_and_is_optional() {
    // Record (ArtistAlbumTrack) order: album One (A, C) then Two (B), so the
    // baked TrackIds are 0 = "A" (tracks[1]), 1 = "C" (tracks[2]), 2 = "B"
    // (tracks[0]), the same mapping the provenance test relies on.
    let mut i = base();
    // "A": TITLE High (0b11 at bits 0-1) and ALBUM Med (0b10 at bits 4-5)
    // confidence, packed 2 bits per field over the same field bits as the
    // provenance mask.
    i.tracks[1].confidence = 0b0000_0000_0010_0011;
    i.tracks[1].provenance = 0b0000_0101;
    // "B": DISC High (0b11 at bits 12-13).
    i.tracks[0].confidence = 0b0011_0000_0000_0000;
    i.tracks[0].provenance = 0b0100_0000;
    // "C" (tracks[2]) keeps confidence 0.
    let r = bake(&i);
    assert!(
        r.section_len(tag::TRACK_CONFIDENCE).is_some(),
        "the section is present when any track has a non-zero mask"
    );
    assert_eq!(r.track(0).unwrap().confidence, 0b0000_0000_0010_0011);
    assert_eq!(r.track(1).unwrap().confidence, 0);
    assert_eq!(r.track(2).unwrap().confidence, 0b0011_0000_0000_0000);
    // Confidence is independent of provenance in the bytes, but the two sections
    // pair up: both are present here and read back per track.
    assert!(r.section_len(tag::TRACK_PROVENANCE).is_some());

    // Absent: an all-zero-confidence catalog omits the section entirely, yet
    // every track still reads back a confidence of 0.
    let r2 = bake(&base());
    assert_eq!(r2.section_len(tag::TRACK_CONFIDENCE), None);
    for id in 0..r2.track_count() {
        assert_eq!(r2.track(id).unwrap().confidence, 0, "track {id}");
    }
}

#[test]
fn track_composer_and_comment_round_trip_and_are_optional() {
    // Record (ArtistAlbumTrack) order: album One (A, C) then Two (B), so baked
    // TrackIds are 0 = "A" (tracks[1]), 1 = "C" (tracks[2]), 2 = "B" (tracks[0]).
    let mut i = base();
    i.tracks[1].composer = "John Coltrane; Lee Morgan".into(); // -> TrackId 0
    i.tracks[0].comment = "Ripped from vinyl, 2019".into(); // -> TrackId 2
    let r = bake(&i);
    assert!(r.section_len(tag::TRACK_COMPOSER).is_some());
    assert!(r.section_len(tag::TRACK_COMMENT).is_some());
    assert_eq!(
        s(&r, r.track(0).unwrap().composer),
        "John Coltrane; Lee Morgan"
    );
    assert_eq!(s(&r, r.track(1).unwrap().composer), "");
    assert_eq!(s(&r, r.track(2).unwrap().composer), "");
    assert_eq!(s(&r, r.track(0).unwrap().comment), "");
    assert_eq!(
        s(&r, r.track(2).unwrap().comment),
        "Ripped from vinyl, 2019"
    );

    // Absent: a catalog with no composer / comment omits both sections, yet every
    // track reads back an empty StrRef (len 0).
    let r2 = bake(&base());
    assert_eq!(r2.section_len(tag::TRACK_COMPOSER), None);
    assert_eq!(r2.section_len(tag::TRACK_COMMENT), None);
    for id in 0..r2.track_count() {
        assert_eq!(r2.track(id).unwrap().composer.len, 0, "composer {id}");
        assert_eq!(r2.track(id).unwrap().comment.len, 0, "comment {id}");
    }
}

#[test]
fn absent_features_cost_no_sections() {
    let mut i = base();
    for t in &mut i.tracks {
        t.uid = 0;
    }
    let r = bake(&i);
    for t in [
        tag::UIDS,
        tag::UID_INDEX,
        tag::AUDIO_KEYS,
        tag::ALBUM_UIDS,
        tag::TRACK_MBIDS,
        tag::ALBUM_MBIDS,
        tag::LOUDNESS,
        tag::SIDE_FILES,
        tag::GHOSTS,
        tag::JOURNAL,
        tag::TRACK_PROVENANCE,
        tag::TRACK_CONFIDENCE,
        tag::TRACK_COMPOSER,
        tag::TRACK_COMMENT,
    ] {
        assert_eq!(r.section_len(t), None, "tag {t:#06x}");
    }
    assert_eq!(r.track_uid(0), None);
    assert_eq!(r.id_for_uid(10), None);
    // No ALBUM_UIDS section: the album-uid reverse lookup is a miss too.
    assert_eq!(r.album_id_for_uid(10), None);
}

#[test]
fn uids_and_audio_keys_round_trip_and_index() {
    let mut i = base();
    i.tracks[0].audio_key = 0x8000_0000_0000_0007;
    i.albums[1].uid = 99;
    let r = bake(&i);
    // Record order: album One (A, C) then Two (B).
    assert_eq!(
        (r.track_uid(0), r.track_uid(1), r.track_uid(2)),
        (Some(10), Some(20), Some(30))
    );
    for uid in [10, 20, 30] {
        assert_eq!(r.track_uid(r.id_for_uid(uid).unwrap()), Some(uid));
    }
    assert_eq!(r.id_for_uid(15), None);
    assert_eq!(r.audio_key(2), Some(AudioKey(0x8000_0000_0000_0007)));
    assert_eq!(r.audio_key(0), None);
    assert_eq!((r.album_uid(0), r.album_uid(1)), (None, Some(99)));
    // The album-uid reverse lookup (linear scan of ALBUM_UIDS): uid 99 -> album
    // 1; NO_UID and unknown uids are misses (album 0 stores 0, never matched).
    assert_eq!(r.album_id_for_uid(99), Some(1));
    assert_eq!(r.album_id_for_uid(0), None);
    assert_eq!(r.album_id_for_uid(1234), None);
    let mut dup = base();
    dup.tracks[1].uid = 30;
    assert!(matches!(
        write_index(&dup),
        Err(BakeError::DuplicateUid { uid: 30 })
    ));
}

#[test]
fn mbids_and_loudness_are_sparse() {
    let mut i = base();
    i.tracks[1].mbid = MB.into();
    i.tracks[2].mbid = "not an mbid".into();
    i.albums[0].mb_album_id = MB.to_uppercase();
    i.tracks[0].loudness = Some(LoudnessRec {
        integrated_lufs: -9.51,
        lra: 6.1,
        true_peak_dbtp: -0.3,
        plr: 9.2,
        dr: 8.0,
    });
    let r = bake(&i);
    assert_eq!(r.mbid(0), Mbid::parse(MB));
    assert_eq!(r.mbid(1), None, "unparseable text is dropped");
    assert_eq!(r.album_mbid(0), Mbid::parse(MB));
    assert_eq!(r.album_mbid(1), None);
    let l = r.loudness(2).unwrap();
    assert!((l.integrated_lufs + 9.51).abs() < 0.006 && (l.dr - 8.0).abs() < 0.006);
    assert_eq!(r.loudness(0), None);
    assert_ne!(
        r.track(2).unwrap().flags & soul_audio_catalog::FLAG_HAS_LOUDNESS,
        0
    );
}

#[test]
fn side_files_attach_to_albums_and_lyrics_to_tracks() {
    let mut i = base();
    let side = |album: u32, name: &str, kind, role, detail| SideFileInput {
        album,
        name: name.into(),
        kind,
        role,
        size: 1 << 33,
        mtime_s: 1_700_000_000,
        detail,
        ..Default::default()
    };
    i.side_files = vec![
        side(
            1,
            "cover.jpg",
            SideKind::Image,
            SideRole::Front,
            SideDetail::Image {
                format: Some(ImageFormat::Jpeg),
                width: 600,
                height: 600,
            },
        ),
        side(
            0,
            "Scans/Back.jpg",
            SideKind::Image,
            SideRole::Back,
            SideDetail::Image {
                format: Some(ImageFormat::Jpeg),
                width: 1200,
                height: 1190,
            },
        ),
        side(
            0,
            "01 - A.lrc",
            SideKind::Lyrics,
            SideRole::Other,
            SideDetail::Lyrics {
                track: Some(1),
                flags: LYRICS_SYNCED,
            },
        ),
        side(
            0,
            "Album.log",
            SideKind::Info,
            SideRole::Other,
            SideDetail::Info(InfoKind::EacLog),
        ),
        side(
            0,
            "booklet.pdf",
            SideKind::Pdf,
            SideRole::Booklet,
            SideDetail::Pdf { pages: 12 },
        ),
    ];
    let r = bake(&i);
    assert_eq!((r.side_file_count(0), r.side_file_count(1)), (4, 1));
    assert_eq!(r.album(0).unwrap().side_count, 4);
    let back = r.side_file(0, 0).unwrap();
    assert_eq!(
        (
            s(&r, back.name).as_str(),
            back.role,
            back.size,
            back.mtime_s
        ),
        ("Scans/Back.jpg", SideRole::Back, 1 << 33, 1_700_000_000)
    );
    assert_eq!(
        back.detail,
        SideDetail::Image {
            format: Some(ImageFormat::Jpeg),
            width: 1200,
            height: 1190
        }
    );
    // Lyrics: input track 1 ("A") is TrackId 0.
    let lrc = r.lyrics_for(0).unwrap();
    assert_eq!(
        (s(&r, lrc.name).as_str(), lrc.detail),
        (
            "01 - A.lrc",
            SideDetail::Lyrics {
                track: Some(0),
                flags: LYRICS_SYNCED
            }
        )
    );
    assert_eq!(r.lyrics_for(1), None);
    assert_eq!(
        r.side_file(0, 2).unwrap().detail,
        SideDetail::Info(InfoKind::EacLog)
    );
    assert_eq!(
        r.side_file(0, 3).unwrap().detail,
        SideDetail::Pdf { pages: 12 }
    );
    assert_eq!(r.side_file(1, 0).unwrap().album, 1);
    assert_eq!(r.side_file(0, 4), Err(CatalogError::OutOfRange));
}

#[test]
fn ghosts_and_the_journal() {
    let mut i = base();
    i.ghosts = vec![
        GhostInput {
            uid: 7,
            audio_key: 5,
            folder: 1,
            name: "gone.flac".into(),
            last_seen_s: 42,
            title: "Gone".into(),
            ..Default::default()
        },
        GhostInput {
            uid: 8,
            name: "Old/Dir/x.flac".into(),
            reason: GhostReason::Unreadable,
            ..Default::default()
        },
    ];
    i.journal = (0..1100)
        .map(|k| (format!("a/{k}.flac"), format!("b/{k}.flac")))
        .collect();
    let r = bake(&i);
    assert_eq!(r.track_count(), 3, "ghosts are not tracks");
    assert_eq!(r.ghost_count(), 2);
    let g = r.ghost(0).unwrap();
    assert_eq!(
        (g.uid, g.audio_key, g.folder, g.last_seen_s, g.reason),
        (7, AudioKey(5), 1, 42, GhostReason::Missing)
    );
    assert_eq!(
        (s(&r, g.name).as_str(), s(&r, g.title).as_str()),
        ("gone.flac", "Gone")
    );
    let g = r.ghost(1).unwrap();
    assert_eq!(
        (g.folder, g.reason, s(&r, g.name).as_str()),
        (NO_FOLDER, GhostReason::Unreadable, "Old/Dir/x.flac")
    );
    assert_eq!(r.journal_len(), 1024, "only the last 1024 moves are kept");
    let first = r.journal_entry(0).unwrap();
    assert_eq!(
        (s(&r, first.old).as_str(), s(&r, first.new).as_str()),
        ("a/76.flac", "b/76.flac")
    );
}

#[test]
fn bad_optional_inputs_are_bake_errors() {
    let refused = |what: &str, edit: &dyn Fn(&mut CatalogInput)| {
        let mut i = base();
        edit(&mut i);
        let e = write_index(&i).expect_err(what);
        assert!(
            matches!(
                e,
                BakeError::BadRef { .. } | BakeError::FieldOverflow { .. }
            ),
            "{what}: {e}"
        );
        assert!(e.to_string().contains(what), "{what}: {e}");
    };
    let side = |album: u32| SideFileInput {
        album,
        name: "x.jpg".into(),
        kind: SideKind::Image,
        ..Default::default()
    };
    refused("side.album", &|i| i.side_files = vec![side(2)]);
    refused("side.size", &|i| {
        i.side_files = vec![SideFileInput {
            size: 1 << 40,
            ..side(0)
        }]
    });
    refused("side.lyrics_track", &|i| {
        i.side_files = vec![SideFileInput {
            kind: SideKind::Lyrics,
            detail: SideDetail::Lyrics {
                track: Some(3),
                flags: 0,
            },
            ..side(0)
        }]
    });
    refused("side.detail", &|i| {
        i.side_files = vec![SideFileInput {
            detail: SideDetail::Pdf { pages: 1 },
            ..side(0)
        }]
    });
    refused("ghost.folder", &|i| {
        i.ghosts = vec![GhostInput {
            folder: 2,
            ..Default::default()
        }]
    });
    refused("track.uid", &|i| i.tracks[2].uid = 0);
    refused("ghost.uid", &|i| i.ghosts = vec![GhostInput::default()]);
    refused("album.uid", &|i| {
        i.albums[0].uid = 4;
        i.albums[1].uid = 4;
    });
    let dup = |edit: &dyn Fn(&mut CatalogInput)| {
        let mut i = base();
        edit(&mut i);
        write_index(&i).err().map(|e| e.to_string())
    };
    let one_namespace = Some("uid 20 is used by two tracks".to_owned());
    assert_eq!(
        dup(&|i| i.ghosts = vec![GhostInput {
            uid: 20,
            ..Default::default()
        }]),
        one_namespace,
        "ghost vs live"
    );
    let twice = vec![
        GhostInput {
            uid: 7,
            ..Default::default()
        },
        GhostInput {
            uid: 7,
            ..Default::default()
        },
    ];
    assert_eq!(
        dup(&|i| i.ghosts = twice.clone()),
        Some("uid 7 is used by two tracks".to_owned()),
        "two ghosts"
    );
    let mut ok = base();
    ok.ghosts = vec![GhostInput {
        uid: 7,
        ..Default::default()
    }];
    ok.albums[0].uid = 20; // album uids are their own namespace
    write_index(&ok).unwrap();
    assert_eq!(
        BakeError::DuplicateUid { uid: 4 }.to_string(),
        "uid 4 is used by two tracks"
    );
}

#[test]
fn side_rows_decode_by_kind() {
    let mut i = base();
    i.side_files = vec![
        // Detail-less rows of each kind read back with an empty detail.
        SideFileInput {
            album: 0,
            name: "a.png".into(),
            kind: SideKind::Image,
            role: SideRole::Obi,
            ..Default::default()
        },
        SideFileInput {
            album: 0,
            name: "b.lrc".into(),
            kind: SideKind::Lyrics,
            ..Default::default()
        },
        SideFileInput {
            album: 0,
            name: "c.txt".into(),
            kind: SideKind::Info,
            ..Default::default()
        },
        SideFileInput {
            album: 0,
            name: "d.bin".into(),
            disc: 2,
            content_key: 9,
            ..Default::default()
        },
    ];
    let r = bake(&i);
    let got: Vec<_> = (0..4).map(|k| r.side_file(0, k).unwrap()).collect();
    assert_eq!(
        (got[0].role, got[0].detail),
        (
            SideRole::Obi,
            SideDetail::Image {
                format: None,
                width: 0,
                height: 0
            }
        )
    );
    assert_eq!(
        got[1].detail,
        SideDetail::Lyrics {
            track: None,
            flags: 0
        }
    );
    assert_eq!(got[2].detail, SideDetail::None);
    assert_eq!(
        (got[3].kind, got[3].role, got[3].disc, got[3].content_key),
        (SideKind::Other, SideRole::Other, 2, 9)
    );
    assert_eq!(
        r.lyrics_for(0),
        None,
        "an unpaired lyrics file belongs to no track"
    );
}
