//! `Library::album_id_for`: resolve `(source_uid, album_uid)` to a compound
//! `AlbumId`, per-source, surviving a re-bake that renumbers album ids.

use std::path::PathBuf;

use soul_audio_index::build::{AlbumMeta, CatalogInput, FolderInput, TrackInput, write_index};
use soul_audio_library::{IndexBlob, Library};
use soul_audio_multicatalog::unpack;

/// Bake a one-source `.soulidx` with the given `source_uid` and one album per
/// entry in `album_uids` (each with one track). The baked `AlbumId` of album
/// `i` is `i`, and its stored uid is `album_uids[i]` (`0` = no uid).
fn source_blob(source_uid: u64, album_uids: &[u32]) -> IndexBlob {
    let tracks = album_uids
        .iter()
        .enumerate()
        .map(|(i, _)| TrackInput {
            title: format!("T{i}"),
            album: i as u32,
            folder: 1,
            disc_no: 1,
            track_no: 1,
            file_name: format!("{i:02} - T{i}.flac"),
            uid: i as u32 + 1,
            ..Default::default()
        })
        .collect();
    let albums = album_uids
        .iter()
        .map(|&uid| AlbumMeta {
            title: format!("Album {uid}"),
            folder: 1,
            disc_count: 1,
            uid,
            ..Default::default()
        })
        .collect();
    let input = CatalogInput {
        tracks,
        artists: vec!["Artist".into()],
        genres: vec!["Genre".into()],
        albums,
        folders: vec![
            FolderInput::default(),
            FolderInput {
                path: "Artist".into(),
                parent: 0,
            },
        ],
        source_uid,
        ..Default::default()
    };
    write_index(&input).unwrap().into()
}

#[test]
fn album_uid_resolves_to_album_id() {
    const U0: u64 = 0xA1A1_0000_0000_0001;
    const U1: u64 = 0xB2B2_0000_0000_0002;

    // Source 0 albums carry uids 101,102,103; source 1 carries 201,202. Both
    // sources also carry a *shared* uid value 500 (on different local albums)
    // to prove resolution is per-source, never a cross-source collision.
    let blob0 = source_blob(U0, &[101, 500, 102, 103]);
    let blob1 = source_blob(U1, &[201, 500, 202]);
    let roots = vec![PathBuf::from("/music/a"), PathBuf::from("/music/b")];
    let lib = Library::from_source_bytes(&roots, vec![blob0, blob1]);

    // Round-trip: every known (source_uid, album_uid) resolves to the AlbumId
    // whose stored uid matches, in the right source.
    let check = |source_uid: u64, album_uid: u32, expect_source: u32| {
        let id = lib
            .album_id_for(source_uid, album_uid)
            .unwrap_or_else(|| panic!("uid {album_uid} of source {source_uid:#x} must resolve"));
        assert_eq!(
            unpack(id).0,
            expect_source,
            "resolved into the wrong source"
        );
        let got = lib.read(|repo| repo.albums().uid(id));
        assert_eq!(
            got,
            Some(album_uid),
            "resolved AlbumId's uid must round-trip"
        );
    };
    check(U0, 101, 0);
    check(U0, 102, 0);
    check(U0, 103, 0);
    check(U1, 201, 1);
    check(U1, 202, 1);

    // The shared uid 500 resolves per-source: source 0's 500 and source 1's 500
    // are different compound AlbumIds, each in its own source.
    let a = lib.album_id_for(U0, 500).expect("source 0 has uid 500");
    let b = lib.album_id_for(U1, 500).expect("source 1 has uid 500");
    assert_eq!(unpack(a).0, 0);
    assert_eq!(unpack(b).0, 1);
    assert_ne!(a, b, "the same uid in two sources is two distinct AlbumIds");

    // Misses: unknown uid in a known source, unknown source, NO_UID, and a uid
    // that belongs to the *other* source only.
    assert_eq!(lib.album_id_for(U0, 999), None, "unknown uid");
    assert_eq!(lib.album_id_for(0xDEAD_BEEF, 101), None, "unknown source");
    assert_eq!(lib.album_id_for(U0, 0), None, "NO_UID");
    assert_eq!(lib.album_id_for(0, 101), None, "source_uid 0");
    assert_eq!(
        lib.album_id_for(U0, 201),
        None,
        "201 is source 1's uid, not source 0's"
    );
}
