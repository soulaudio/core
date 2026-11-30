//! Randomized uid-level oracle: for many small random multi-source libraries
//! (colliding names, case variants, articles, unknown dates, empty sources),
//! every merged axis equals the union bake, compared track by track by uid.
//! Also: the Title axis never builds entity ranks, and a failed rank build is
//! cached rather than retried.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use soul_audio_catalog::{
    AlbumId, AlbumRec, ArtistId, BrowseAxis, Catalog, CatalogError, CatalogInvalidate, FolderId,
    FolderRec, GenreId, Invalidate, NO_FOLDER, PackedDate, PlaylistId, StrRef, TrackId, TrackRec,
};
use soul_audio_core::SliceSource;
use soul_audio_index::IndexReader;
use soul_audio_index::build::{AlbumMeta, CatalogInput, FolderInput, TrackInput, write_index};
use soul_audio_multicatalog::MultiCatalog;

const AXES: [BrowseAxis; 5] = [
    BrowseAxis::Title,
    BrowseAxis::ArtistAlbumTrack,
    BrowseAxis::Album,
    BrowseAxis::Folder,
    BrowseAxis::Genre,
];

fn bake(i: &CatalogInput) -> Box<dyn CatalogInvalidate + Send> {
    let b: &'static [u8] = Vec::leak(write_index(i).unwrap());
    Box::new(IndexReader::new(SliceSource::new(b)))
}

struct Rng(u64);
impl Rng {
    fn n(&mut self, m: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % m
    }
}

const NAMES: [&str; 6] = ["The Beatles", "beatles", "Abba", "ABBA", "Zed", "a"];
const TITLES: [&str; 5] = ["Song", "song", "The Song", "Intro", "intro"];

fn mkin(r: &mut Rng, src: u32, empty: bool) -> CatalogInput {
    if empty {
        return CatalogInput {
            source_uid: 1000 + src as u64,
            ..Default::default()
        };
    }
    let na = 1 + r.n(3) as u32;
    let nal = 1 + r.n(4) as u32;
    let nf = 1 + r.n(3) as u32;
    let ng = 1 + r.n(3) as u32;
    let mut paths: Vec<&str> = vec!["x", "X", "y", "a/b", "z"];
    let mut folders = vec![];
    for _ in 0..nf {
        let p = paths.remove(r.n(paths.len() as u64) as usize);
        folders.push(FolderInput {
            path: p.into(),
            parent: NO_FOLDER,
        });
    }
    let albums = (0..nal)
        .map(|_| AlbumMeta {
            title: TITLES[r.n(5) as usize].into(),
            album_artist: r.n(na as u64) as u32,
            original_date: if r.n(3) == 0 {
                PackedDate::UNKNOWN
            } else {
                PackedDate::from_year(2000 + r.n(2) as u16)
            },
            folder: r.n(nf as u64) as u32,
            disc_count: 2,
            ..Default::default()
        })
        .collect();
    let nt = 1 + r.n(12) as u32;
    let tracks = (0..nt)
        .map(|i| {
            let uid = src * 1000 + i + 1;
            TrackInput {
                title: TITLES[r.n(5) as usize].into(),
                artist: r.n(na as u64) as u32,
                album: r.n(nal as u64) as u32,
                genre: r.n(ng as u64) as u32,
                folder: r.n(nf as u64) as u32,
                disc_no: 1 + r.n(2) as u16,
                track_no: 1 + r.n(2) as u16,
                file_name: format!("{uid}.flac"),
                uid,
                duration_ms: 1000,
                sample_rate: 44100,
                channels: 2,
                ..Default::default()
            }
        })
        .collect();
    CatalogInput {
        tracks,
        artists: (0..na).map(|_| NAMES[r.n(6) as usize].into()).collect(),
        genres: (0..ng).map(|_| NAMES[r.n(6) as usize].into()).collect(),
        albums,
        folders,
        source_uid: 1000 + src as u64,
        ..Default::default()
    }
}

fn union(ms: &[CatalogInput]) -> CatalogInput {
    let mut u = CatalogInput::default();
    for m in ms {
        let (ab, alb, fb, gb) = (
            u.artists.len() as u32,
            u.albums.len() as u32,
            u.folders.len() as u32,
            u.genres.len() as u32,
        );
        for t in &m.tracks {
            let mut t = t.clone();
            t.artist += ab;
            t.album += alb;
            t.folder += fb;
            t.genre += gb;
            u.tracks.push(t);
        }
        u.artists.extend(m.artists.iter().cloned());
        u.genres.extend(m.genres.iter().cloned());
        for a in &m.albums {
            let mut a = a.clone();
            a.album_artist += ab;
            a.folder += fb;
            u.albums.push(a);
        }
        for f in &m.folders {
            u.folders.push(f.clone());
        }
    }
    u
}

fn run(fold_suffix: bool) {
    let (mut fails, mut cases, mut bakeerr) = (0, 0, 0);
    for seed in 1..600u64 {
        let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let k = 2 + r.n(3) as u32;
        let empty_at = if r.n(4) == 0 {
            Some(r.n(k as u64) as u32)
        } else {
            None
        };
        let ms: Vec<CatalogInput> = (0..k)
            .map(|s| mkin(&mut r, s, Some(s) == empty_at))
            .collect();
        let mut u = union(&ms);
        if fold_suffix {
            // make union folder paths unique so locator duplicates can't reject the bake
            let n = u.folders.len();
            for i in 0..n {
                let p = u.folders[i].path.clone();
                u.folders[i].path = format!("{p}\u{1}{i}");
            }
        }
        let ub = match write_index(&u) {
            Ok(b) => b,
            Err(e) => {
                bakeerr += 1;
                if bakeerr < 2 {
                    eprintln!("union bake err {e:?}");
                }
                continue;
            }
        };
        let ub: &'static [u8] = Vec::leak(ub);
        let uc = IndexReader::new(SliceSource::new(ub));
        let multi = MultiCatalog::new(ms.iter().map(bake).collect());
        cases += 1;
        for ax in AXES {
            if fold_suffix && ax == BrowseAxis::Folder {
                continue;
            }
            let want: Vec<u32> = (0..uc.order_len(ax))
                .map(|i| uc.track_uid(uc.order(ax, i).unwrap()).unwrap())
                .collect();
            let got: Vec<u32> = (0..multi.order_len(ax))
                .map(|i| multi.track_uid(multi.order(ax, i).unwrap()).unwrap())
                .collect();
            if want != got {
                fails += 1;
                if fails < 4 {
                    eprintln!("seed {seed} k {k} {ax:?}\n want {want:?}\n got  {got:?}");
                }
            }
        }
    }
    eprintln!("suffix={fold_suffix} cases {cases} fails {fails} bakeerr {bakeerr}");
    assert_eq!(fails, 0);
}

#[test]
fn merge_equals_union_by_uid() {
    run(false);
}

#[test]
fn merge_equals_union_by_uid_suffixed_folders() {
    run(true);
}

/// A member whose artist names cannot be read (so entity ranks cannot be
/// built); counts how often the aggregate asks.
struct NoArtists {
    inner: IndexReader<SliceSource<'static>>,
    asked: Arc<AtomicU32>,
}

impl Catalog for NoArtists {
    fn track_count(&self) -> u32 {
        self.inner.track_count()
    }
    fn album_count(&self) -> u32 {
        self.inner.album_count()
    }
    fn artist_count(&self) -> u32 {
        self.inner.artist_count()
    }
    fn genre_count(&self) -> u32 {
        self.inner.genre_count()
    }
    fn track(&self, id: TrackId) -> Result<TrackRec, CatalogError> {
        self.inner.track(id)
    }
    fn album(&self, id: AlbumId) -> Result<AlbumRec, CatalogError> {
        self.inner.album(id)
    }
    fn artist_name(&self, _: ArtistId, _: &mut [u8]) -> Result<usize, CatalogError> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        Err(CatalogError::Corrupt)
    }
    fn genre_name(&self, id: GenreId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.inner.genre_name(id, buf)
    }
    fn resolve_str(&self, s: StrRef, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.inner.resolve_str(s, buf)
    }
    fn order_len(&self, axis: BrowseAxis) -> u32 {
        self.inner.order_len(axis)
    }
    fn order(&self, axis: BrowseAxis, i: u32) -> Result<TrackId, CatalogError> {
        self.inner.order(axis, i)
    }
    fn album_track(&self, album: AlbumId, i: u32) -> Result<TrackId, CatalogError> {
        self.inner.album_track(album, i)
    }
    fn album_track_count(&self, album: AlbumId) -> u32 {
        self.inner.album_track_count(album)
    }
    fn folder_count(&self) -> u32 {
        self.inner.folder_count()
    }
    fn folder(&self, id: FolderId) -> Result<FolderRec, CatalogError> {
        self.inner.folder(id)
    }
    fn folder_path(&self, id: FolderId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.inner.folder_path(id, buf)
    }
    fn file_name(&self, id: TrackId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        self.inner.file_name(id, buf)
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

// `NoArtists` wraps an `IndexReader<SliceSource>` with nothing of its own
// cached — a no-op keeps it usable as a `MultiCatalog` member (same pattern
// as `impl Invalidate for SliceSource`).
impl Invalidate for NoArtists {
    fn invalidate_all(&mut self) {}
    fn invalidate_range(&mut self, _lo: u64, _hi: u64) {}
}

#[test]
fn title_needs_no_ranks_and_a_failed_rank_build_is_cached() {
    let mut r = Rng(9);
    let (a, b) = (mkin(&mut r, 0, false), mkin(&mut r, 1, false));
    let asked = Arc::new(AtomicU32::new(0));
    let leak = |i: &CatalogInput| -> &'static [u8] { Vec::leak(write_index(i).unwrap()) };
    let multi = MultiCatalog::new(vec![
        Box::new(NoArtists {
            inner: IndexReader::new(SliceSource::new(leak(&a))),
            asked: asked.clone(),
        }),
        bake(&b),
    ]);
    assert!(multi.order(BrowseAxis::Title, 0).is_ok());
    assert_eq!(asked.load(Ordering::Relaxed), 0, "Title builds no ranks");
    assert_eq!(
        multi.order(BrowseAxis::Album, 0),
        Err(CatalogError::Corrupt)
    );
    let after_first = asked.load(Ordering::Relaxed);
    assert!(after_first > 0);
    assert_eq!(
        multi.order(BrowseAxis::Folder, 0),
        Err(CatalogError::Corrupt)
    );
    assert_eq!(
        multi.order(BrowseAxis::Album, 1),
        Err(CatalogError::Corrupt)
    );
    assert_eq!(
        asked.load(Ordering::Relaxed),
        after_first,
        "the failed build is cached, not retried"
    );
}

/// Titles sharing far more than the 16-byte key prefix (and exact
/// duplicates) across sources: the Title merge must refine ties by the full
/// key, exactly as the union bake orders them.
#[test]
fn title_merge_refines_long_shared_prefixes() {
    let mut r = Rng(31);
    let mk = |r: &mut Rng, src: u32| {
        let mut m = mkin(r, src, false);
        for t in &mut m.tracks {
            t.title = format!(
                "Symphony No. 5 in C minor, Op. 67: {}",
                ["I", "ii", "II", "iii", "Finale", "finale"][r.n(6) as usize]
            );
        }
        m
    };
    for _ in 0..50 {
        let ms: Vec<CatalogInput> = (0..3).map(|s| mk(&mut r, s)).collect();
        let u: &'static [u8] = Vec::leak(write_index(&union(&ms)).unwrap());
        let uc = IndexReader::new(SliceSource::new(u));
        let multi = MultiCatalog::new(ms.iter().map(bake).collect());
        let ax = BrowseAxis::Title;
        let want: Vec<u32> = (0..uc.order_len(ax))
            .map(|i| uc.track_uid(uc.order(ax, i).unwrap()).unwrap())
            .collect();
        let got: Vec<u32> = (0..multi.order_len(ax))
            .map(|i| multi.track_uid(multi.order(ax, i).unwrap()).unwrap())
            .collect();
        assert_eq!(got, want);
    }
}
