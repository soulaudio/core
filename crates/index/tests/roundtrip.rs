//! The `.soulidx` v9 contract: bake → read back with the no-alloc reader.
#![cfg(feature = "build")]

use soul_audio_catalog::{
    BrowseAxis, Catalog, CatalogError, FLAG_HAS_EMBEDDED_ART, NO_FOLDER, PackedDate, StrRef,
};
use soul_audio_core::SliceSource;
use soul_audio_index::build::{
    AlbumMeta, BakeError, CatalogInput, FolderInput, PlaylistInput, TrackInput, write_index,
};
use soul_audio_index::layout::{literal_row, tag};
use soul_audio_index::{IndexReader, names};

fn t(title: &str, album: u32, folder: u32, disc: u16, track: u16, file: &str) -> TrackInput {
    TrackInput {
        title: title.into(),
        album,
        folder,
        disc_no: disc,
        track_no: track,
        duration_ms: 1000 * u32::from(track),
        sample_rate: 44_100,
        bits_per_sample: 16,
        channels: 2,
        file_name: file.into(),
        ..Default::default()
    }
}

fn folder(path: &str, parent: u32) -> FolderInput {
    FolderInput {
        path: path.into(),
        parent,
    }
}

fn album(title: &str, aa: u32, year: u16, folder: u32, discs: u16) -> AlbumMeta {
    AlbumMeta {
        title: title.into(),
        album_artist: aa,
        original_date: PackedDate::from_year(year),
        release_date: PackedDate::from_year(year),
        folder,
        disc_count: discs,
        ..Default::default()
    }
}

/// Two artists, three albums; input order is deliberately NOT ArtistAlbumTrack.
/// Expected record order: Re: Zero, Intro (ABBA · Box), Aria, Variatio 1, Odd
/// (Bach · Goldberg 1981), Zeta (Bach · Later 1990).
fn fixture() -> CatalogInput {
    CatalogInput {
        tracks: vec![
            t("Zeta", 2, 5, 1, 1, "01 - Zeta.flac"),
            t("Aria", 0, 2, 1, 1, "01 - Aria.flac"),
            t("Variatio 1", 0, 2, 1, 2, "02 - Variatio 1.flac"),
            t("Intro", 1, 4, 2, 1, "2-01 - Intro.flac"),
            t("Re: Zero", 1, 4, 1, 1, "1-01 - Re_ Zero.flac"),
            t("Odd", 0, 2, 1, 3, "track three.flac"),
        ],
        artists: vec!["Bach".into(), "ABBA".into()],
        genres: vec!["Classical".into()],
        albums: vec![
            album("Goldberg", 0, 1981, 2, 1),
            album("Box", 1, 1975, 4, 2),
            album("Later", 0, 1990, 5, 1),
        ],
        folders: vec![
            folder("", NO_FOLDER),
            folder("Bach", 0),
            folder("Bach/Goldberg", 1),
            folder("ABBA", 0),
            folder("ABBA/Box", 3),
            folder("Bach/Later", 1),
        ],
        playlists: vec![PlaylistInput {
            name: "Favourites".into(),
            tracks: vec![1, 0],
        }],
        ..Default::default()
    }
}

fn bake(input: &CatalogInput) -> IndexReader<SliceSource<'static>> {
    let b: &'static [u8] = Box::leak(write_index(input).unwrap().into_boxed_slice());
    IndexReader::new(SliceSource::new(b))
}

fn s(rdr: &impl Catalog, r: StrRef) -> String {
    let mut b = vec![0u8; usize::from(r.len)];
    let n = rdr.resolve_str(r, &mut b).unwrap();
    String::from_utf8(b[..n].to_vec()).unwrap()
}

fn title(rdr: &impl Catalog, id: u32) -> String {
    s(rdr, rdr.track(id).unwrap().title)
}

fn id_of(rdr: &impl Catalog, want: &str) -> u32 {
    (0..rdr.track_count())
        .find(|&i| title(rdr, i) == want)
        .unwrap()
}

#[test]
fn artist_and_genre_credit_lists_round_trip() {
    use soul_audio_catalog::ArtistRole;
    use soul_audio_index::build::CreditInput;

    let credit = |artist: u32, name: &str, join: &str, role: ArtistRole| CreditInput {
        artist,
        credited_name: name.into(),
        join_phrase: join.into(),
        role: role as u8,
    };

    let mut input = fixture();
    // Artists: 0 Bach, 1 ABBA; add 2 Guest for a feature.
    input.artists.push("Guest".into());
    // Genres: 0 Classical; add 1 Baroque.
    input.genres.push("Baroque".into());

    // Track input-index 0 is "Zeta" (primary artist 0 = Bach). Credit it
    // "Bach feat. Guest"; give it two genres (Classical + Baroque).
    input.track_credits = vec![Vec::new(); input.tracks.len()];
    input.track_credits[0] = vec![
        credit(0, "Bach", " feat. ", ArtistRole::Main),
        credit(2, "Guest", "", ArtistRole::Featured),
    ];
    input.track_genres = vec![Vec::new(); input.tracks.len()];
    input.track_genres[0] = vec![0, 1];
    // Album input-index 0 ("Goldberg") is a collaboration of Bach & ABBA.
    input.album_credits = vec![Vec::new(); input.albums.len()];
    input.album_credits[0] = vec![
        credit(0, "Bach", " & ", ArtistRole::Main),
        credit(1, "ABBA", "", ArtistRole::Main),
    ];

    let rdr = bake(&input);

    // "Zeta": two artist credits, in order, with roles + join phrases.
    let zeta = id_of(&rdr, "Zeta");
    assert_eq!(rdr.track_artist_count(zeta), 2);
    let c0 = rdr.track_artist(zeta, 0).unwrap();
    assert_eq!(c0.artist, 0);
    assert_eq!(c0.role, ArtistRole::Main);
    assert_eq!(s(&rdr, c0.credited_name), "Bach");
    assert_eq!(s(&rdr, c0.join_phrase), " feat. ");
    let c1 = rdr.track_artist(zeta, 1).unwrap();
    assert_eq!(c1.artist, 2);
    assert_eq!(c1.role, ArtistRole::Featured);
    assert_eq!(s(&rdr, c1.credited_name), "Guest");
    assert_eq!(s(&rdr, c1.join_phrase), "");
    assert!(rdr.track_artist(zeta, 2).is_err());

    // "Zeta": two genre memberships.
    assert_eq!(rdr.track_genre_count(zeta), 2);
    assert_eq!(rdr.track_genre(zeta, 0).unwrap(), 0);
    assert_eq!(rdr.track_genre(zeta, 1).unwrap(), 1);
    assert!(rdr.track_genre(zeta, 2).is_err());

    // Album 0 (input index, AlbumId is not permuted): two album-artists.
    assert_eq!(rdr.album_artist_count(0), 2);
    assert_eq!(rdr.album_artist(0, 0).unwrap().artist, 0);
    assert_eq!(rdr.album_artist(0, 1).unwrap().artist, 1);
    assert!(rdr.album_artist(0, 2).is_err());

    // Fallback: "Aria" has no stored credit list -> count 1, the primary artist
    // synthesized as a single Main credit with no join phrase.
    let aria = id_of(&rdr, "Aria");
    assert_eq!(rdr.track_artist_count(aria), 1);
    let p = rdr.track_artist(aria, 0).unwrap();
    assert_eq!(p.role, ArtistRole::Main);
    assert_eq!(p.artist, rdr.track(aria).unwrap().artist);
    assert_eq!(s(&rdr, p.join_phrase), "");
    assert!(rdr.track_artist(aria, 1).is_err());
    // Genre fallback: the single primary genre.
    assert_eq!(rdr.track_genre_count(aria), 1);
    assert_eq!(
        rdr.track_genre(aria, 0).unwrap(),
        rdr.track(aria).unwrap().genre
    );
    // The single-value row fields are unchanged.
    assert_eq!(rdr.track(zeta).unwrap().artist, 0);
}

#[test]
fn album_compilation_flag_round_trips() {
    let mut input = fixture();
    input.album_compilation = vec![false; input.albums.len()];
    input.album_compilation[0] = true;
    let rdr = bake(&input);
    assert!(rdr.album_is_compilation(0), "album 0 is a compilation");
    for a in 1..input.albums.len() as u32 {
        assert!(
            !rdr.album_is_compilation(a),
            "album {a} is not a compilation"
        );
    }
}

#[test]
fn absent_album_flags_section_reads_false() {
    // No album flagged -> the ALBUM_FLAGS section is omitted -> every album false.
    let input = fixture();
    let rdr = bake(&input);
    for a in 0..input.albums.len() as u32 {
        assert!(!rdr.album_is_compilation(a));
    }
}

fn name(rdr: &impl Catalog, id: u32) -> String {
    let mut b = [0u8; 512];
    let n = rdr.file_name(id, &mut b).unwrap();
    String::from_utf8(b[..n].to_vec()).unwrap()
}

fn path(rdr: &impl Catalog, f: u32) -> String {
    let mut b = [0u8; 512];
    let n = rdr.folder_path(f, &mut b).unwrap();
    String::from_utf8(b[..n].to_vec()).unwrap()
}

#[test]
fn records_are_baked_in_artist_album_track_order() {
    let rdr = bake(&fixture());
    let titles: Vec<String> = (0..rdr.track_count()).map(|i| title(&rdr, i)).collect();
    assert_eq!(
        titles,
        ["Re: Zero", "Intro", "Aria", "Variatio 1", "Odd", "Zeta"]
    );
    for i in 0..6 {
        assert_eq!(rdr.order(BrowseAxis::ArtistAlbumTrack, i), Ok(i));
    }
    let boxed = rdr.album(1).unwrap();
    assert_eq!(
        (boxed.first_track, boxed.track_count, boxed.disc_count),
        (0, 2, 2)
    );
    let goldberg = rdr.album(0).unwrap();
    assert_eq!((goldberg.first_track, goldberg.track_count), (2, 3));
    assert_eq!(rdr.album_track(0, 2), Ok(4));
    assert_eq!(rdr.album_track_count(2), 1);
    assert_eq!(rdr.album_track(0, 3), Err(CatalogError::OutOfRange));
    assert_eq!(rdr.id_width(), 2);
}

#[test]
fn every_track_field_round_trips() {
    let mut input = fixture();
    input.tracks[3].flags = FLAG_HAS_EMBEDDED_ART;
    let rdr = bake(&input);
    let r = rdr.track(id_of(&rdr, "Intro")).unwrap();
    assert_eq!(
        (
            r.album,
            r.artist,
            r.genre,
            r.folder,
            r.disc_no,
            r.track_no,
            r.duration_ms
        ),
        (1, 0, 0, 4, 2, 1, 1000)
    );
    assert_eq!(
        (r.sample_rate, r.bits_per_sample, r.channels),
        (44_100, 16, 2)
    );
    assert_eq!(names::ext_of(r.codec), Some("flac"));
    assert_eq!(r.flags, FLAG_HAS_EMBEDDED_ART);
    assert_eq!(rdr.track(6), Err(CatalogError::OutOfRange));
}

#[test]
fn file_names_are_templated_with_a_literal_fallback() {
    let input = fixture();
    let rdr = bake(&input);
    for tr in &input.tracks {
        assert_eq!(name(&rdr, id_of(&rdr, &tr.title)), tr.file_name);
    }
    // Only "track three.flac" is stored literally.
    assert_eq!(
        rdr.section_len(tag::LITERAL_NAMES),
        Some(literal_row(2) as u32)
    );
    let id = id_of(&rdr, "Intro");
    assert_eq!(
        rdr.file_name(id, &mut [0u8; 8]),
        Err(CatalogError::Truncated)
    );
}

#[test]
fn folders_store_leaves_and_rebuild_paths() {
    let rdr = bake(&fixture());
    let f = rdr.folder(2).unwrap();
    assert_eq!(
        (s(&rdr, f.name).as_str(), f.parent, f.track_count),
        ("Goldberg", 1, 3)
    );
    assert_eq!(rdr.folder(0).unwrap().parent, NO_FOLDER);
    assert_eq!(path(&rdr, 2), "Bach/Goldberg");
    assert_eq!(path(&rdr, 0), "");
    assert_eq!(
        rdr.folder_path(2, &mut [0u8; 5]),
        Err(CatalogError::Truncated)
    );
}

#[test]
fn locators_resolve_by_normalized_path() {
    let mut input = fixture();
    input.tracks.push(t("Root", 0, 0, 1, 9, "RootSong.flac"));
    let rdr = bake(&input);
    assert_eq!(
        rdr.resolve_locator("bach/goldberg/01 - aria.flac"),
        Some(id_of(&rdr, "Aria"))
    );
    assert_eq!(
        rdr.resolve_locator("bach/goldberg/track three.flac"),
        Some(id_of(&rdr, "Odd"))
    );
    assert_eq!(
        rdr.resolve_locator("abba/box/2-01 - intro.flac"),
        Some(id_of(&rdr, "Intro"))
    );
    assert_eq!(
        rdr.resolve_locator("rootsong.flac"),
        Some(id_of(&rdr, "Root"))
    );
    assert_eq!(rdr.resolve_locator("bach/goldberg/missing.flac"), None);
    assert_eq!(rdr.resolve_locator("nope/01 - aria.flac"), None);
}

#[test]
fn browse_orders_are_collation_sorted_with_input_tie_breaks() {
    let mut input = fixture();
    // "aria" ties "Aria" on the case-folded collation key: the input index breaks it.
    input.tracks.push(t("aria", 2, 5, 1, 2, "02 - aria.flac"));
    let rdr = bake(&input);
    let axis = |a| -> Vec<String> {
        (0..rdr.order_len(a))
            .map(|i| title(&rdr, rdr.order(a, i).unwrap()))
            .collect()
    };
    assert_eq!(
        axis(BrowseAxis::Title),
        [
            "Aria",
            "aria",
            "Intro",
            "Odd",
            "Re: Zero",
            "Variatio 1",
            "Zeta"
        ]
    );
    assert_eq!(
        axis(BrowseAxis::Album),
        [
            "Re: Zero",
            "Intro",
            "Aria",
            "Variatio 1",
            "Odd",
            "Zeta",
            "aria"
        ]
    );
    assert_eq!(
        axis(BrowseAxis::Folder),
        [
            "Re: Zero",
            "Intro",
            "Aria",
            "Variatio 1",
            "Odd",
            "Zeta",
            "aria"
        ]
    );
    assert_eq!(axis(BrowseAxis::Genre), axis(BrowseAxis::ArtistAlbumTrack));
}

#[test]
fn discs_carry_their_subtitles() {
    let mut input = fixture();
    input.tracks[3].disc_subtitle = "Liyue".into();
    let rdr = bake(&input);
    assert_eq!(rdr.disc(1, 1).unwrap().subtitle.len, 0);
    let d2 = rdr.disc(1, 2).unwrap();
    assert_eq!(
        (d2.album, d2.disc_no, s(&rdr, d2.subtitle).as_str()),
        (1, 2, "Liyue")
    );
    assert_eq!(rdr.disc(1, 3), Err(CatalogError::OutOfRange));
    assert_eq!(rdr.disc(1, 0), Err(CatalogError::OutOfRange));
}

#[test]
fn sort_names_key_the_artist_order_and_fall_back_to_display() {
    let mut input = fixture();
    input.artists = vec!["Zed".into(), "Alpha".into()];
    input.artist_sorts = vec!["Aardvark".into(), String::new()];
    let rdr = bake(&input);
    assert_eq!(
        title(&rdr, 0),
        "Aria",
        "Zed files under Aardvark, before Alpha"
    );
    let mut b = [0u8; 32];
    let n = rdr.artist_sort_name(1, &mut b).unwrap();
    assert_eq!(&b[..n], b"Alpha");
}

#[test]
fn playlists_point_at_the_new_track_ids() {
    let rdr = bake(&fixture());
    assert_eq!(rdr.playlist_count(), 1);
    assert_eq!(rdr.playlist_len(0), 2);
    assert_eq!(rdr.playlist_track(0, 0), Ok(id_of(&rdr, "Aria")));
    assert_eq!(rdr.playlist_track(0, 1), Ok(id_of(&rdr, "Zeta")));
    let mut b = [0u8; 32];
    let n = rdr.playlist_name(0, &mut b).unwrap();
    assert_eq!(&b[..n], b"Favourites");
}

#[test]
fn exotic_rates_and_depths() {
    let mut input = fixture();
    input.tracks[1].sample_rate = 37_800;
    input.tracks[2].bits_per_sample = 18;
    let rdr = bake(&input);
    assert_eq!(rdr.track(id_of(&rdr, "Aria")).unwrap().sample_rate, 37_800);
    assert_eq!(
        rdr.track(id_of(&rdr, "Variatio 1"))
            .unwrap()
            .bits_per_sample,
        0
    );
    assert!(rdr.section_len(tag::RATES).is_some());
}

#[test]
fn long_strings_use_the_escape_and_huge_ones_fail() {
    let mut input = fixture();
    input.tracks[1].title = "é".repeat(150); // 300 bytes
    let rdr = bake(&input);
    assert_eq!(title(&rdr, 2), "é".repeat(150));
    input.tracks[1].title = "x".repeat(70_000);
    assert!(matches!(
        write_index(&input),
        Err(BakeError::StringTooLong { len: 70_000 })
    ));
}

/// The 5-byte StrRef stores lengths 0..=254 inline; 255 is the escape (a u16
/// length prefix in the heap). Boundaries on both sides, through the baker and
/// the reader, for a per-track string and a shared (deduplicated) one.
#[test]
fn str_ref_escape_boundaries() {
    use soul_audio_index::layout::{DirEntry, Header, track_row};
    for len in [254usize, 255, 256, 65_535] {
        let mut input = fixture();
        input.tracks[1].title = "a".repeat(len); // "Aria": TrackId 2 by AAT order
        input.artists[0] = "b".repeat(len);
        let bytes = write_index(&input).unwrap();
        let rdr = IndexReader::new(SliceSource::new(&bytes[..]));
        let t = rdr.track(2).unwrap();
        assert_eq!(usize::from(t.title.len), len);
        assert_eq!(s(&rdr, t.title), "a".repeat(len));
        let mut b = vec![0u8; len];
        assert_eq!(rdr.artist_name(0, &mut b), Ok(len));
        assert!(b.iter().all(|&c| c == b'b'));
        // On disk: the row's length byte is the length, or 255 = escape.
        let h = Header::decode(bytes[..64].try_into().unwrap()).unwrap();
        let tracks = (0..h.dir_count as usize)
            .map(|i| DirEntry::decode(&bytes[64 + 12 * i..]))
            .find(|e| e.tag == tag::TRACKS)
            .unwrap();
        let len_byte = bytes[tracks.off as usize + 2 * track_row(2) + 4];
        assert_eq!(
            len_byte,
            if len < 255 { len as u8 } else { 255 },
            "len {len}"
        );
    }
    let mut input = fixture();
    input.tracks[1].title = "a".repeat(65_536);
    assert!(matches!(
        write_index(&input),
        Err(BakeError::StringTooLong { len: 65_536 })
    ));
    let mut input = fixture();
    input.artists[0] = "b".repeat(65_536);
    assert!(matches!(
        write_index(&input),
        Err(BakeError::StringTooLong { len: 65_536 })
    ));
}

#[test]
fn ids_widen_to_three_bytes_past_65535_entities() {
    let mut input = CatalogInput {
        artists: vec!["A".into()],
        genres: vec!["G".into()],
        folders: vec![folder("", NO_FOLDER)],
        ..Default::default()
    };
    for a in 0..70_000u32 {
        input
            .albums
            .push(album(&format!("Album {a}"), 0, 2000, 0, 1));
        input
            .tracks
            .push(t(&format!("T{a}"), a, 0, 1, 1, &format!("01 - T{a}.flac")));
    }
    let rdr = bake(&input);
    assert_eq!(rdr.id_width(), 3);
    let last = rdr.track(69_999).unwrap();
    assert_eq!((last.album, last.folder), (69_999, 0));
    assert_eq!(rdr.folder(0).unwrap().parent, NO_FOLDER);
    assert_eq!(name(&rdr, 69_999), "01 - T69999.flac");
}

#[test]
fn bad_input_fails_the_bake_loudly() {
    let mut dangling = fixture();
    dangling.tracks[0].album = 9;
    assert!(matches!(
        write_index(&dangling),
        Err(BakeError::BadRef {
            what: "track.album",
            index: 0,
            value: 9
        })
    ));
    let mut disc = fixture();
    disc.tracks[0].disc_no = 300;
    assert!(matches!(
        write_index(&disc),
        Err(BakeError::FieldOverflow {
            what: "track.disc_no",
            ..
        })
    ));
}

#[test]
fn a_prior_version_index_reads_as_empty_and_an_empty_current_is_current() {
    // Any prior version is read as a stale (empty) catalog, not an empty
    // library: v11 is now rejected exactly like v8/v9/v10, which forces a re-bake
    // of an index that predates the per-track composer / comment sections.
    for prior in [8u8, 9, 10, 11] {
        let mut b = vec![0u8; 128];
        b[..4].copy_from_slice(b"SIDX");
        b[4] = prior;
        let rdr = IndexReader::new(SliceSource::new(&b));
        assert_eq!(
            (rdr.format_version(), rdr.is_current(), rdr.track_count()),
            (Some(u16::from(prior)), false, 0),
            "v{prior} must read as stale"
        );
    }
    let empty = write_index(&CatalogInput::default()).unwrap();
    let e = IndexReader::new(SliceSource::new(&empty));
    assert_eq!(
        (e.format_version(), e.is_current(), e.track_count()),
        (Some(12), true, 0)
    );
    let none = IndexReader::new(SliceSource::new(b"nope"));
    assert_eq!(none.format_version(), None);
}

mod art {
    use image::{GrayImage, ImageEncoder, Luma};
    use soul_audio_artbake::ArtBlobReader;
    use soul_audio_catalog::{ArtStore, Catalog, NO_FOLDER, PackedDate};
    use soul_audio_core::SliceSource;
    use soul_audio_index::IndexReader;
    use soul_audio_index::build::{
        ART_H, ART_W, AlbumMeta, CatalogInput, FolderInput, TrackInput, bake_art,
        write_index_with_art,
    };

    /// A tiny gray PNG, generated in-test — same pattern as
    /// `soul-audio-artbake/tests/roundtrip.rs`'s `png_of`.
    fn png_of(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        let img = GrayImage::from_fn(w, h, |x, y| Luma([f(x, y)]));
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::L8)
            .unwrap();
        out
    }

    /// End-to-end: `bake_art` encodes the covered album's cover into `art.blob`
    /// and assigns it a non-zero `art_id`; `write_index_with_art` threads that
    /// id into the album row (a track reaches it through its album); the
    /// uncovered album stays `art_id == 0`; and the id resolves back through
    /// `ArtBlobReader` to the encoded bitmap.
    #[test]
    fn bakes_cover_art_into_blob_and_assigns_art_id() {
        let cover_png = png_of(32, 32, |x, y| (((x + y) * 7) % 256) as u8);
        let track = |title: &str, album: u32, file: &str| TrackInput {
            title: title.into(),
            album,
            track_no: 1,
            disc_no: 1,
            duration_ms: 1000,
            sample_rate: 44_100,
            channels: 2,
            file_name: file.into(),
            ..Default::default()
        };
        let album = |title: &str, year: u16| AlbumMeta {
            title: title.into(),
            original_date: PackedDate::from_year(year),
            release_date: PackedDate::from_year(year),
            disc_count: 1,
            ..Default::default()
        };
        let input = CatalogInput {
            tracks: vec![
                track("Covered Track", 0, "a.flac"),
                track("Uncovered Track", 1, "b.flac"),
            ],
            artists: vec!["Artist".into()],
            genres: vec!["G".into()],
            albums: vec![album("Covered Album", 2020), album("Uncovered Album", 2021)],
            folders: vec![FolderInput {
                path: "".into(),
                parent: NO_FOLDER,
            }],
            covers: vec![Some(cover_png.clone()), None],
            ..Default::default()
        };

        let (art_blob, album_art_id) = bake_art(&input, ART_W, ART_H);
        let bytes = write_index_with_art(&input, &album_art_id).unwrap();
        let rdr = IndexReader::new(SliceSource::new(&bytes));

        // Covered album (2020 sorts first): non-zero art_id, reached from its track.
        let album0 = rdr.album(0).expect("album 0");
        assert_ne!(album0.art_id, 0, "covered album gets a non-zero art_id");
        let track0 = rdr.track(0).expect("track 0");
        assert_eq!(
            rdr.album(track0.album).unwrap().art_id,
            album0.art_id,
            "a track's art is its album's"
        );

        // Uncovered album (and so its track) stays art_id == 0.
        let album1 = rdr.album(1).expect("album 1");
        assert_eq!(album1.art_id, 0, "uncovered album has art_id 0");
        let track1 = rdr.track(1).expect("track 1");
        assert_eq!(rdr.album(track1.album).unwrap().art_id, 0);

        // The id resolves back through the blob to the encoded bitmap.
        let art_rdr = ArtBlobReader::new(SliceSource::new(&art_blob));
        let want_len = soul_audio_artbake::row_bytes(ART_W) * ART_H as usize;
        let mut buf = vec![0u8; want_len];
        let n = art_rdr
            .art(album0.art_id, &mut buf)
            .expect("art_id resolves in art.blob");
        assert_eq!(n, want_len);
        assert_eq!(
            &buf[..n],
            soul_audio_artbake::build::encode_cover(&cover_png, ART_W, ART_H)
                .unwrap()
                .as_slice(),
            "resolved bytes match the encoder's output exactly, not just its length"
        );
    }
}

/// One long (here 603-byte CJK) name in a folder must not abort the lookup of
/// its siblings, and resolves itself.
#[test]
fn locator_survives_a_long_name_in_the_folder() {
    let mut input = fixture();
    let long = format!("x{}.flac", "夜".repeat(199)); // 1 + 597 + 5 = 603 B
    assert_eq!(long.len(), 603);
    // Track 0 of Goldberg's folder on the Folder axis (track_no 0 sorts first).
    input.tracks.push(t("Long", 0, 2, 1, 0, &long));
    let rdr = bake(&input);
    assert_eq!(
        rdr.resolve_locator("bach/goldberg/01 - aria.flac"),
        Some(id_of(&rdr, "Aria"))
    );
    assert_eq!(
        rdr.resolve_locator(&format!("bach/goldberg/{long}")),
        Some(id_of(&rdr, "Long"))
    );
}

/// Folders whose paths differ only by case normalize equal: both resolve.
#[test]
fn locator_scans_case_variant_sibling_folders() {
    let mut input = fixture();
    input.folders.push(folder("Abc", 0)); // 6
    input.folders.push(folder("abc", 0)); // 7
    input.tracks.push(t("X", 0, 6, 1, 7, "x.flac"));
    input.tracks.push(t("Y", 0, 7, 1, 8, "y.flac"));
    let rdr = bake(&input);
    assert_eq!(rdr.resolve_locator("abc/x.flac"), Some(id_of(&rdr, "X")));
    assert_eq!(rdr.resolve_locator("abc/y.flac"), Some(id_of(&rdr, "Y")));
    assert_eq!(rdr.resolve_locator("abc/z.flac"), None);
}

/// A subtitle on a disc beyond the album's disc count has no DISCS row: the
/// bake refuses instead of dropping it.
#[test]
fn a_subtitled_disc_beyond_the_disc_count_fails_the_bake() {
    let mut input = fixture();
    input.tracks[1].disc_no = 3; // Goldberg has 1 disc
    assert!(write_index(&input).is_ok(), "no subtitle: nothing is lost");
    input.tracks[1].disc_subtitle = "Lost".into();
    assert!(matches!(
        write_index(&input),
        Err(BakeError::FieldOverflow { what, index: 1, value: 3 }) if what.starts_with("track.disc_no")
    ));
}

/// A folder path longer than any fixed buffer (here 1,256 B of nested CJK
/// leaves under `h`) must not break lookups in unrelated folders — and
/// resolves itself.
#[test]
fn locator_survives_a_very_deep_folder() {
    let mut input = CatalogInput {
        artists: vec!["A".into()],
        genres: vec!["G".into()],
        albums: vec![album("Al", 0, 2000, 0, 1)],
        folders: vec![folder("", NO_FOLDER)],
        ..Default::default()
    };
    for (n, c) in ('a'..='o').enumerate() {
        input.folders.push(folder(&c.to_string(), 0));
        let file = format!("{c}.flac");
        input
            .tracks
            .push(t(&format!("T{c}"), 0, n as u32 + 1, 1, n as u16, &file));
    }
    // 8 nested leaves of 52 CJK chars (156 B) under "h": 1 + 8 × 157 = 1,257 B.
    let leaf = "深".repeat(52);
    let (mut path, mut parent) = ("h".to_owned(), 8u32);
    for _ in 0..8 {
        path = format!("{path}/{leaf}");
        input.folders.push(folder(&path, parent));
        parent = input.folders.len() as u32 - 1;
    }
    assert!(path.len() > 1_250);
    input.tracks.push(t("Deep", 0, parent, 1, 99, "deep.flac"));
    let rdr = bake(&input);
    for c in ['i', 'j', 'k', 'a', 'o', 'h'] {
        let got = rdr.resolve_locator(&format!("{c}/{c}.flac"));
        assert_eq!(got, Some(id_of(&rdr, &format!("T{c}"))), "{c}");
    }
    assert_eq!(
        rdr.resolve_locator(&format!("{path}/deep.flac")),
        Some(id_of(&rdr, "Deep"))
    );
}
