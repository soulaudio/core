//! A deterministic synthetic library for the benches and budgets (spec §5):
//! the distribution of the v8 assessment (~12.5 tracks/album, 12% multi-disc
//! albums in `CD{n}` folders, 10% CJK, 60% MusicBrainz-tagged, 50% with
//! loudness), with organizer-style paths `Artist/Album (Year) [FMT]/NN -
//! Title.flac` rendered by [`names::render`] so the file-name templates apply
//! as on a real library (every 50th name is a literal exception). `full` adds
//! the v9 identity and side data: track/album uids, audio keys, ~2.7 side files
//! per album and 1% ghosts. Not a public API.

use std::collections::HashMap;
use std::prelude::rust_2024::*;
use std::{format, vec};

use soul_audio_catalog::{
    GhostReason, ImageFormat, InfoKind, LoudnessRec, NO_FOLDER, PackedDate, SideDetail, SideKind,
    SideRole,
};

use super::{AlbumMeta, CatalogInput, FolderInput, GhostInput, SideFileInput, TrackInput};
use crate::names::{self, NameTemplate};

/// splitmix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn chance(&mut self, p: f64) -> bool {
        self.unit() <= p
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }
}

const WORDS: &[&str] = &[
    "love",
    "night",
    "light",
    "dream",
    "fire",
    "heart",
    "rain",
    "summer",
    "winter",
    "blue",
    "dark",
    "golden",
    "silver",
    "river",
    "ocean",
    "sky",
    "star",
    "moon",
    "sun",
    "shadow",
    "ghost",
    "angel",
    "city",
    "road",
    "home",
    "time",
    "world",
    "life",
    "soul",
    "wild",
    "free",
    "lost",
    "broken",
    "eternal",
    "electric",
    "midnight",
    "morning",
    "evening",
    "forever",
    "never",
    "always",
    "song",
    "dance",
    "symphony",
    "concerto",
    "sonata",
    "prelude",
    "nocturne",
    "fugue",
    "variations",
    "requiem",
    "overture",
    "suite",
    "allegro",
    "adagio",
    "andante",
    "presto",
    "minor",
    "major",
    "garden",
    "mountain",
    "valley",
    "forest",
    "desert",
    "island",
    "kingdom",
    "empire",
    "machine",
    "paradise",
    "echoes",
    "whispers",
    "memories",
    "stranger",
    "hollow",
    "crimson",
    "velvet",
    "neon",
    "glass",
    "stone",
    "iron",
    "paper",
    "wind",
    "thunder",
    "storm",
    "tears",
    "smile",
    "kiss",
    "goodbye",
    "hello",
    "tonight",
    "yesterday",
    "tomorrow",
    "running",
    "falling",
    "rising",
    "burning",
    "waiting",
    "dancing",
    "the",
    "of",
    "in",
    "my",
    "your",
    "a",
    "and",
    "to",
    "for",
];
const GENRES_BASE: &[&str] = &[
    "Rock",
    "Pop",
    "Jazz",
    "Classical",
    "Electronic",
    "Hip-Hop",
    "Metal",
    "Folk",
    "Blues",
    "Soundtrack",
    "Ambient",
    "Indie",
    "Soul",
    "R&B",
    "Country",
    "Reggae",
    "Punk",
    "J-Pop",
    "Game",
    "Anime",
    "Techno",
    "House",
    "Trance",
    "Drum & Bass",
    "Post-Rock",
    "Shoegaze",
];
const FMT_TAGS: &[&str] = &[
    "[FLAC 24-96]",
    "[FLAC 16-44]",
    "[FLAC 24-192]",
    "[FLAC 24-48]",
    "[MP3 320]",
    "",
    "[WEB FLAC]",
];
const SUFFIX: &[&str] = &[
    " (Remastered 2011)",
    " (Deluxe Edition)",
    " (Live)",
    " - Remastered",
    " (Radio Edit)",
    " (Acoustic Version)",
];

fn cap(w: &str) -> String {
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn words(r: &mut Rng, lo: u64, hi: u64) -> String {
    let n = r.range(lo, hi);
    (0..n)
        .map(|_| cap(WORDS[r.below(WORDS.len() as u64) as usize]))
        .collect::<Vec<_>>()
        .join(" ")
}

fn cjk(r: &mut Rng, lo: u64, hi: u64) -> String {
    let n = r.range(lo, hi);
    (0..n)
        .map(|_| {
            let cp = if r.chance(0.5) {
                0x4E00 + r.below(0x51A5) as u32
            } else {
                0x3041 + r.below(0x55) as u32
            };
            char::from_u32(cp).unwrap_or('?')
        })
        .collect()
}

fn uuid(r: &mut Rng) -> String {
    let a = r.next();
    let b = r.next();
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        a as u16,
        (b >> 48) as u16,
        b & 0xFFFF_FFFF_FFFF
    )
}

/// Interned artists with organizer-style sort names (`The X` → `X, The`).
#[derive(Default)]
struct Artists {
    names: Vec<String>,
    sorts: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Artists {
    fn intern(&mut self, name: String) -> u32 {
        if let Some(&i) = self.ids.get(&name) {
            return i;
        }
        let i = self.names.len() as u32;
        self.sorts.push(match name.strip_prefix("The ") {
            Some(rest) => format!("{rest}, The"),
            None => name.clone(),
        });
        self.names.push(name.clone());
        self.ids.insert(name, i);
        i
    }
}

/// An album side file `full` adds: `(name, kind, role, detail)`.
type SideSpec = (&'static str, SideKind, SideRole, SideDetail);

/// One album side file (`full` only).
fn side(r: &mut Rng, album: u32, spec: SideSpec) -> SideFileInput {
    let (name, kind, role, detail) = spec;
    SideFileInput {
        album,
        name: name.into(),
        kind,
        role,
        disc: 0,
        size: r.range(2_000, 4_000_000),
        mtime_s: 1_500_000_000 + r.below(250_000_000) as u32,
        content_key: r.next() | 1,
        detail,
    }
}

/// The album side files `full` adds, with their probability (~2.7 per album).
fn side_specs() -> [(f64, SideSpec); 5] {
    let jpeg = |w, h| SideDetail::Image {
        format: Some(ImageFormat::Jpeg),
        width: w,
        height: h,
    };
    [
        (
            1.0,
            (
                "cover.jpg",
                SideKind::Image,
                SideRole::Front,
                jpeg(600, 600),
            ),
        ),
        (
            0.7,
            (
                "Album.log",
                SideKind::Info,
                SideRole::Other,
                SideDetail::Info(InfoKind::EacLog),
            ),
        ),
        (
            0.5,
            (
                "Album.cue",
                SideKind::Info,
                SideRole::Other,
                SideDetail::Info(InfoKind::Cue),
            ),
        ),
        (
            0.3,
            (
                "Scans/Back.jpg",
                SideKind::Image,
                SideRole::Back,
                jpeg(1200, 1200),
            ),
        ),
        (
            0.2,
            (
                "booklet.pdf",
                SideKind::Pdf,
                SideRole::Booklet,
                SideDetail::Pdf { pages: 12 },
            ),
        ),
    ]
}

/// A realistic synthetic library of exactly `n` tracks (see the module docs),
/// fully determined by `seed`.
#[must_use]
pub fn synth(n: u32, seed: u64, full: bool) -> CatalogInput {
    let mut r = Rng(seed);
    let mut artists = Artists::default();
    let n_album_artists = (n / 50).max(1);
    let aa_names: Vec<String> = (0..n_album_artists)
        .map(|i| {
            let name = if r.chance(0.10) {
                cjk(&mut r, 2, 6)
            } else if r.chance(0.3) {
                format!("The {}", words(&mut r, 1, 2))
            } else {
                words(&mut r, 1, 3)
            };
            format!("{name}{}", if i % 997 == 0 { " Orchestra" } else { "" })
        })
        .collect();
    let genres: Vec<String> = (0..150)
        .map(|g| {
            let base = GENRES_BASE[g % GENRES_BASE.len()];
            if g < GENRES_BASE.len() {
                base.into()
            } else {
                format!("{} {base}", cap(WORDS[g % WORDS.len()]))
            }
        })
        .collect();
    let loud = LoudnessRec {
        integrated_lufs: -9.5,
        lra: 6.1,
        true_peak_dbtp: -0.3,
        plr: 9.2,
        dr: 8.0,
    };
    let specs = side_specs();

    let mut folders = vec![FolderInput {
        path: String::new(),
        parent: NO_FOLDER,
    }];
    let mut artist_folder: HashMap<u32, u32> = HashMap::new();
    let mut albums = Vec::new();
    let mut side_files = Vec::new();
    let mut tracks: Vec<TrackInput> = Vec::with_capacity(n as usize);
    'albums: while (tracks.len() as u32) < n {
        // Zipf-ish album-artist pick.
        let u = r.unit();
        let ai = ((u * u) * f64::from(n_album_artists)) as usize % aa_names.len();
        let aa = artists.intern(aa_names[ai].clone());
        let af = *artist_folder.entry(aa).or_insert_with(|| {
            folders.push(FolderInput {
                path: names::sanitize_segment(&aa_names[ai]),
                parent: 0,
            });
            (folders.len() - 1) as u32
        });
        let cjk_album = r.chance(0.10);
        let mut title = if cjk_album {
            cjk(&mut r, 3, 12)
        } else {
            words(&mut r, 1, 5)
        };
        if r.chance(0.12) {
            title.push_str(SUFFIX[r.below(2) as usize]);
        }
        let year = r.range(1960, 2025) as u16;
        let fmt = FMT_TAGS[r.below(FMT_TAGS.len() as u64) as usize];
        let leaf = names::sanitize_segment(&format!(
            "{title} ({year}){}{fmt}",
            if fmt.is_empty() { "" } else { " " }
        ));
        let fpath = format!("{}/{leaf}", folders[af as usize].path);
        folders.push(FolderInput {
            path: fpath.clone(),
            parent: af,
        });
        let album_folder = (folders.len() - 1) as u32;
        let discs = if r.chance(0.12) {
            r.range(2, 4) as u16
        } else {
            1
        };
        let tagged = r.chance(0.6);
        let genre = (r.below(40) * r.below(4) % 150) as u32;
        let bits = if fmt.contains("24-") { 24 } else { 16 };
        let album = albums.len() as u32;
        albums.push(AlbumMeta {
            title: title.clone(),
            album_artist: aa,
            original_date: PackedDate::from_year(year),
            release_date: PackedDate::from_year(
                year + if r.chance(0.2) {
                    r.range(1, 30) as u16
                } else {
                    0
                },
            ),
            folder: album_folder,
            disc_count: discs,
            mb_album_id: if tagged { uuid(&mut r) } else { String::new() },
            uid: if full { album + 1 } else { 0 },
        });
        if full {
            for (p, spec) in specs {
                if r.chance(p) {
                    side_files.push(side(&mut r, album, spec));
                }
            }
        }
        let subtitled = discs > 1 && r.chance(0.2);
        for d in 1..=discs {
            if tracks.len() as u32 == n {
                break 'albums;
            }
            let folder = if discs > 1 {
                folders.push(FolderInput {
                    path: format!("{fpath}/CD{d}"),
                    parent: album_folder,
                });
                (folders.len() - 1) as u32
            } else {
                album_folder
            };
            let ntr = r.range(8, 17) as u16;
            let sub = if subtitled {
                words(&mut r, 1, 3)
            } else {
                String::new()
            };
            for t in 1..=ntr {
                if tracks.len() as u32 == n {
                    break 'albums;
                }
                let mut tt = if cjk_album && r.chance(0.8) {
                    cjk(&mut r, 3, 14)
                } else {
                    words(&mut r, 1, 7)
                };
                let artist = if r.chance(0.12) {
                    let feat = &aa_names[r.below(aa_names.len() as u64) as usize];
                    tt.push_str(&format!(" (feat. {feat})"));
                    artists.intern(format!("{} feat. {feat}", aa_names[ai]))
                } else {
                    aa
                };
                if r.chance(0.05) {
                    tt.push_str(SUFFIX[r.below(SUFFIX.len() as u64) as usize]);
                }
                let i = tracks.len() as u32;
                let file_name = if i % 50 == 49 {
                    format!("{t:02}_{}.flac", names::sanitize_segment(&tt))
                } else {
                    names::render(NameTemplate::NnDashTitle, d, discs, t, &tt, "flac")
                        .unwrap_or_else(|| format!("{t:02}.flac"))
                };
                tracks.push(TrackInput {
                    file_name,
                    title: tt,
                    artist,
                    album,
                    genre,
                    folder,
                    track_no: t,
                    disc_no: d,
                    duration_ms: r.range(60_000, 600_000) as u32,
                    sample_rate: [44_100u32, 48_000, 88_200, 96_000, 192_000][r.below(5) as usize],
                    bits_per_sample: bits,
                    channels: 2,
                    mbid: if tagged { uuid(&mut r) } else { String::new() },
                    disc_subtitle: sub.clone(),
                    loudness: r.chance(0.5).then_some(loud),
                    uid: if full { i + 1 } else { 0 },
                    audio_key: if full { (r.next() & !(1 << 63)) | 1 } else { 0 },
                    ..Default::default()
                });
            }
        }
    }

    let ghosts = if full {
        (0..n / 100)
            .map(|k| GhostInput {
                uid: n + 1 + k,
                audio_key: (r.next() & !(1 << 63)) | 1,
                folder: NO_FOLDER,
                name: format!("Gone/{k:06}.flac"),
                last_seen_s: 1_700_000_000,
                reason: GhostReason::Missing,
                title: words(&mut r, 1, 5),
                artist: aa_names[r.below(aa_names.len() as u64) as usize].clone(),
                album: words(&mut r, 1, 4),
            })
            .collect()
    } else {
        Vec::new()
    };

    CatalogInput {
        tracks,
        artists: artists.names,
        artist_sorts: artists.sorts,
        genres,
        albums,
        folders,
        source_uid: if full { seed | 1 } else { 0 },
        side_files,
        ghosts,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::{NameTemplate, choose_template};
    use std::collections::HashSet;

    #[test]
    fn is_deterministic_and_has_exactly_n_tracks() {
        let a = synth(3_000, 9, true);
        let b = synth(3_000, 9, true);
        assert_eq!(a.tracks.len(), 3_000);
        let names = |c: &CatalogInput| {
            c.tracks
                .iter()
                .map(|t| t.file_name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&a), names(&b));
        assert_ne!(names(&a), names(&synth(3_000, 10, true)));
    }

    #[test]
    fn file_names_follow_the_templates_except_one_in_fifty() {
        let c = synth(20_000, 1, false);
        let mut literal = 0;
        for t in &c.tracks {
            let discs = c.albums[t.album as usize].disc_count;
            let (tpl, _) = choose_template(&t.file_name, t.disc_no, discs, t.track_no, &t.title);
            if tpl == NameTemplate::Literal {
                literal += 1;
            }
        }
        let pct = literal as f64 * 100.0 / c.tracks.len() as f64;
        assert!((1.5..=2.5).contains(&pct), "literal names {pct:.2}%");
    }

    #[test]
    fn the_distribution_matches_the_assessment() {
        let c = synth(50_000, 3, false);
        let per_album = c.tracks.len() as f64 / c.albums.len() as f64;
        assert!(
            (11.0..=16.0).contains(&per_album),
            "{per_album} tracks/album"
        );
        let multi =
            c.albums.iter().filter(|a| a.disc_count > 1).count() as f64 / c.albums.len() as f64;
        assert!((0.08..=0.16).contains(&multi), "{multi} multi-disc");
        let cd = c
            .folders
            .iter()
            .filter(|f| f.path.rsplit('/').next().unwrap().starts_with("CD"))
            .count();
        assert!(cd > 0, "multi-disc albums have CD{{n}} folders");
        let tagged =
            c.tracks.iter().filter(|t| !t.mbid.is_empty()).count() as f64 / c.tracks.len() as f64;
        assert!((0.5..=0.7).contains(&tagged), "{tagged} MB-tagged");
        let loud =
            c.tracks.iter().filter(|t| t.loudness.is_some()).count() as f64 / c.tracks.len() as f64;
        assert!((0.45..=0.55).contains(&loud), "{loud} with loudness");
        let cjk = c
            .albums
            .iter()
            .filter(|a| a.title.chars().any(|ch| ch as u32 >= 0x3041))
            .count() as f64
            / c.albums.len() as f64;
        assert!((0.06..=0.14).contains(&cjk), "{cjk} CJK albums");
        assert!(c.tracks.iter().all(|t| t.uid == 0 && t.audio_key == 0));
        assert!(c.side_files.is_empty() && c.ghosts.is_empty());
    }

    #[test]
    fn full_adds_identity_side_files_and_ghosts() {
        let c = synth(20_000, 5, true);
        let uids: HashSet<u32> = c.tracks.iter().map(|t| t.uid).collect();
        assert_eq!(uids.len(), c.tracks.len());
        assert!(!uids.contains(&0));
        assert!(
            c.tracks
                .iter()
                .all(|t| t.audio_key != 0 && t.audio_key >> 63 == 0)
        );
        let per_album = c.side_files.len() as f64 / c.albums.len() as f64;
        assert!(
            (2.4..=3.0).contains(&per_album),
            "{per_album} side files/album"
        );
        assert_eq!(c.ghosts.len(), 200);
        let ghost_uids: HashSet<u32> = c.ghosts.iter().map(|g| g.uid).collect();
        assert!(ghost_uids.is_disjoint(&uids));
    }

    #[test]
    fn bakes_and_reads_back() {
        use soul_audio_catalog::Catalog;
        for full in [false, true] {
            let c = synth(5_000, 11, full);
            let bytes = crate::build::write_index(&c).unwrap();
            let r = crate::IndexReader::new(soul_audio_core::SliceSource::new(&bytes));
            assert_eq!(r.track_count(), 5_000);
            assert_eq!(r.album_count() as usize, c.albums.len());
        }
    }
}

#[cfg(test)]
mod frozen {
    use super::synth;

    /// FNV-1a over what the cold-screen model reads (titles, artist names,
    /// album titles, AAT inputs) of the reader bench's data.
    fn fingerprint(n: u32, seed: u64) -> u64 {
        let c = synth(n, seed, false);
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut eat = |b: &[u8]| {
            for &x in b {
                h = (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        for t in &c.tracks {
            eat(t.title.as_bytes());
            eat(c.artists[t.artist as usize].as_bytes());
            eat(&[
                t.album as u8,
                (t.album >> 8) as u8,
                t.disc_no as u8,
                t.track_no as u8,
            ]);
        }
        for a in &c.albums {
            eat(a.title.as_bytes());
        }
        h
    }

    /// The reader bench gates the cold screen against v8 numbers recorded
    /// on `synth(1M, 7, false)` (`V8_COLD_SCREEN_*` in `benches/reader.rs`).
    /// If the generator changes, those numbers must be re-recorded with the
    /// v8 baker (see the task-15 report, "Follow-up 1").
    #[test]
    fn the_v8_baseline_data_is_frozen() {
        assert_eq!(
            fingerprint(20_000, 7),
            12_595_667_374_135_415_594,
            "re-record the v8 cold-screen baseline"
        );
    }
}
