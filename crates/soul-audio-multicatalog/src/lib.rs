//! `MultiCatalog` — compose `N` member [`Catalog`]s into one aggregate
//! `Catalog`.
//!
//! This is the desktop's "library = union of sources" (committed architecture
//! §2.6): the desktop aggregates `{ local dirs… } ∪ { remote servers… }`; the
//! DAP is the `N = 1` case and never links this crate. It is a **std adapter**
//! (it allocates the merged order on the desktop side) — the shared `no_std`
//! core is untouched.
//!
//! # Compound ids
//!
//! Every id the aggregate hands out packs its owning **source** into the high
//! bits of the `u32`: 4 bits source (≤ [`MAX_SOURCES`]), 28 bits payload (see
//! [`try_pack`]/[`unpack`]). This applies to **every** id (`TrackId`/`AlbumId`/
//! `ArtistId`/`FolderId`/`PlaylistId`) **and** to the `off` of every [`StrRef`]
//! in a returned record. The aggregate routes each read by unpacking the source
//! and delegating to `members[source]` with the local id/offset.
//!
//! Local ids and string-heap offsets must fit in 28 bits (`< 2^28`,
//! [`MAX_LOCAL_ID`]). Packing is **checked**: a value that does not fit is a
//! [`CatalogError::Overflow`] (or `None` from an `Option` accessor), never a
//! silently masked id that would name another record.
//!
//! # Persistent references
//!
//! A packed id is positional (it changes on a re-bake and with the selected
//! sources). The durable identity of a track is [`PersistentRef`] —
//! `(source_uid, uid)` — see [`MultiCatalog::persistent_ref`] /
//! [`MultiCatalog::resolve_persistent`]. A bare uid is ambiguous across
//! sources, so [`Catalog::id_for_uid`] on an aggregate is always `None`.
//!
//! # Browse order
//!
//! With one member the aggregate order **is** the member's order (re-packed on
//! the fly, nothing materialized). With `k > 1` each axis is materialized once
//! by a k-way merge of the members' pre-sorted streams. Heads compare by
//! **integer global entity ranks** — every artist sort name, album title,
//! folder path and genre name is collated once and ranked over
//! `(key, source, local)`, exactly the rank the baker would assign in the
//! union — packed with `(disc, track)` into one `u64`, as the baker does. Only
//! the Title axis compares collation keys (one per track). Ties break by
//! source; within one source the member's frozen stream order stands. The
//! merged order therefore equals baking the union.
#![forbid(unsafe_code)]
#![deny(unconditional_recursion)]

use std::sync::Mutex;

use soul_audio_catalog::{
    AlbumId, AlbumRec, ArtistId, AudioKey, BrowseAxis, Catalog, CatalogError, DiscRec, FolderId,
    FolderRec, GenreId, GhostRec, JournalRec, LoudnessRec, Mbid, NO_FOLDER, PlaylistId, Segment,
    SideDetail, SideFileRec, StrRef, TrackId, TrackRec, Uid,
};
use soul_audio_index::collation::key_into;

/// Bits of a packed id reserved for the source index.
pub const SOURCE_BITS: u32 = 4;
/// Bits of a packed id reserved for the local id / string-heap offset.
pub const PAYLOAD_BITS: u32 = 32 - SOURCE_BITS; // 28
/// Mask selecting the local-payload bits of a packed id.
pub const PAYLOAD_MASK: u32 = (1 << PAYLOAD_BITS) - 1; // 0x0FFF_FFFF
/// Maximum number of member sources a `MultiCatalog` can address (`2^SOURCE_BITS`).
pub const MAX_SOURCES: usize = 1 << SOURCE_BITS; // 16
/// Largest local id / string offset that round-trips through [`try_pack`]
/// (`2^PAYLOAD_BITS - 1`). Real single-source libraries stay far below this.
pub const MAX_LOCAL_ID: u32 = PAYLOAD_MASK;

/// Number of pre-sorted browse axes (`BrowseAxis` variants). Keep in sync with
/// [`axis_index`].
const AXIS_COUNT: usize = 5;

/// Pack `(source, local)` into a compound id (source in the high
/// [`SOURCE_BITS`], `local` in the low [`PAYLOAD_BITS`]), or
/// [`CatalogError::Overflow`] when either does not fit.
pub fn try_pack(source: u32, local: u32) -> Result<u32, CatalogError> {
    if local > MAX_LOCAL_ID || source as usize >= MAX_SOURCES {
        return Err(CatalogError::Overflow);
    }
    Ok((source << PAYLOAD_BITS) | local)
}

/// [`try_pack`] for callers constructing ids (and tests).
///
/// # Panics
///
/// Panics when `source >= MAX_SOURCES` or `local > MAX_LOCAL_ID` — it never
/// masks. Every re-pack inside the aggregate uses [`try_pack`].
#[must_use]
pub fn pack(source: u32, local: u32) -> u32 {
    try_pack(source, local).expect("id or offset does not fit the packed 28-bit payload")
}

/// Split a compound id back into `(source, local)` — the inverse of
/// [`try_pack`].
#[must_use]
pub fn unpack(id: u32) -> (u32, u32) {
    (id >> PAYLOAD_BITS, id & PAYLOAD_MASK)
}

/// A persistent, bake-independent reference to a track in an aggregate: the
/// owning source's [`Catalog::source_uid`] and the track's
/// [`Catalog::track_uid`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PersistentRef {
    pub source_uid: u64,
    pub uid: u32,
}

fn axis_index(a: BrowseAxis) -> usize {
    match a {
        BrowseAxis::Title => 0,
        BrowseAxis::ArtistAlbumTrack => 1,
        BrowseAxis::Album => 2,
        BrowseAxis::Folder => 3,
        BrowseAxis::Genre => 4,
    }
}

/// Global entity ranks, `[source][local] → rank` over `(collation key, source,
/// local)` — the ranks the baker would assign baking the union (whose entity
/// ids run source by source).
struct Ranks {
    album: Vec<Vec<u32>>,
    folder: Vec<Vec<u32>>,
    genre: Vec<Vec<u32>>,
    /// Albums in ArtistAlbumTrack order: (album-artist sort rank, original
    /// date (unknown last), album title rank).
    album_aat: Vec<Vec<u32>>,
}

/// Lazily built merge state, guarded by one mutex.
struct Cache {
    orders: [Option<Vec<u32>>; AXIS_COUNT],
    ranks: Option<Ranks>,
}

type Member = Box<dyn Catalog + Send>;

/// Rank every entity of every member over `(collation key, source, local)`.
fn global_ranks(
    members: &[Member],
    count: impl Fn(&dyn Catalog) -> u32,
    name: impl Fn(&dyn Catalog, u32) -> Result<String, CatalogError>,
) -> Result<Vec<Vec<u32>>, CatalogError> {
    let mut all: Vec<(Vec<u8>, u32, u32)> = Vec::new();
    let mut lower = String::new();
    for (s, m) in members.iter().enumerate() {
        for l in 0..count(&**m) {
            let mut k = Vec::new();
            key_into(&name(&**m, l)?, &mut k, &mut lower);
            all.push((k, s as u32, l));
        }
    }
    all.sort_unstable();
    let mut out: Vec<Vec<u32>> = members
        .iter()
        .map(|m| vec![0; count(&**m) as usize])
        .collect();
    for (r, (_, s, l)) in all.into_iter().enumerate() {
        out[s as usize][l as usize] = r as u32;
    }
    Ok(out)
}

/// `(rank, disc, track_no)` as one order-preserving `u64` (the baker's key).
fn pack_key(rank: u32, disc: u16, track_no: u16) -> u64 {
    (u64::from(rank) << 32) | (u64::from(disc) << 16) | u64::from(track_no)
}

fn rank_of(ranks: &[Vec<u32>], s: usize, local: u32) -> Result<u32, CatalogError> {
    ranks[s]
        .get(local as usize)
        .copied()
        .ok_or(CatalogError::Corrupt)
}

fn rp(s: u32, r: StrRef) -> Result<StrRef, CatalogError> {
    Ok(StrRef {
        off: try_pack(s, r.off)?,
        len: r.len,
    })
}

fn rp_side(s: u32, mut r: SideFileRec) -> Result<SideFileRec, CatalogError> {
    r.album = try_pack(s, r.album)?;
    r.name = rp(s, r.name)?;
    r.detail = match r.detail {
        SideDetail::Lyrics { track, flags } => SideDetail::Lyrics {
            track: track.map(|t| try_pack(s, t)).transpose()?,
            flags,
        },
        SideDetail::CueImage { first_track, count } => {
            // The virtual tracks are `count` consecutive ids: the last must fit too.
            let last = first_track
                .checked_add(u32::from(count).saturating_sub(1))
                .ok_or(CatalogError::Overflow)?;
            try_pack(s, last)?;
            SideDetail::CueImage {
                first_track: try_pack(s, first_track)?,
                count,
            }
        }
        d => d,
    };
    Ok(r)
}

/// An aggregate [`Catalog`] over `N` member catalogs (the *selected* sources —
/// selection is the caller's concern). See the crate docs for the compound-id
/// and merge model.
pub struct MultiCatalog {
    // `+ Send` (not `Sync`): the desktop shares one aggregate across threads
    // (`Arc<Library>` over the actor + event-pump threads) by wrapping it in a
    // `Mutex`, which only needs `Send`. It can't be `Sync` — the member readers
    // use `RefCell` interior mutability (the no_std/no-alloc reader is
    // single-threaded on the DAP) — so the desktop serializes access behind its
    // own lock. The DAP never links this crate, so the bound costs it nothing.
    members: Vec<Member>,
    /// Lazily materialized merged order per axis (compound ids) and the entity
    /// ranks the merge compares. A `Mutex` (not a `RefCell`) so the cache stays
    /// sound under the desktop's shared lock; each is built at most once.
    cache: Mutex<Cache>,
}

impl MultiCatalog {
    /// Compose `members` (the selected sources) into one aggregate catalog.
    ///
    /// # Panics
    ///
    /// Panics if `members.len() > MAX_SOURCES` — only [`MAX_SOURCES`] sources
    /// fit in the [`SOURCE_BITS`] of a compound id.
    #[must_use]
    pub fn new(members: Vec<Member>) -> Self {
        assert!(
            members.len() <= MAX_SOURCES,
            "MultiCatalog addresses at most {MAX_SOURCES} sources (SOURCE_BITS={SOURCE_BITS}), got {}",
            members.len()
        );
        const NONE_ORDER: Option<Vec<u32>> = None;
        Self {
            members,
            cache: Mutex::new(Cache {
                orders: [NONE_ORDER; AXIS_COUNT],
                ranks: None,
            }),
        }
    }

    /// The durable reference of track `id`: `None` when its source has no
    /// stable identity (`source_uid == 0`) or mints no uids.
    #[must_use]
    pub fn persistent_ref(&self, id: TrackId) -> Option<PersistentRef> {
        let (s, l) = unpack(id);
        let m = self.member(s).ok()?;
        let source_uid = m.source_uid();
        if source_uid == 0 {
            return None;
        }
        Some(PersistentRef {
            source_uid,
            uid: m.track_uid(l)?,
        })
    }

    /// The current compound id of `r`, or `None` when its source is not a
    /// member or the uid is unknown there.
    #[must_use]
    pub fn resolve_persistent(&self, r: PersistentRef) -> Option<TrackId> {
        if r.source_uid == 0 {
            return None;
        }
        let s = self
            .members
            .iter()
            .position(|m| m.source_uid() == r.source_uid)?;
        try_pack(s as u32, self.members[s].id_for_uid(r.uid)?).ok()
    }

    /// [`Catalog::resolve_locator_at`] in one source only — for a caller that
    /// knows which source root `key` is relative to (the same relative path
    /// may exist under several roots; the trait method takes the first).
    #[must_use]
    pub fn resolve_locator_in(
        &self,
        source: u32,
        key: &str,
        segment: Option<u8>,
    ) -> Option<TrackId> {
        let local = self.member(source).ok()?.resolve_locator_at(key, segment)?;
        try_pack(source, local).ok()
    }

    /// Number of materialized axes (diagnostics/tests).
    #[doc(hidden)]
    #[must_use]
    pub fn cached_axes(&self) -> usize {
        let c = self.cache.lock().expect("order-cache mutex poisoned");
        c.orders.iter().filter(|o| o.is_some()).count()
    }

    /// Borrow member `s`, or `OutOfRange` if the source index is unknown.
    fn member(&self, s: u32) -> Result<&(dyn Catalog + Send), CatalogError> {
        self.members
            .get(s as usize)
            .map(|b| &**b)
            .ok_or(CatalogError::OutOfRange)
    }

    /// Route sequence index `i` (ghosts, journal: concatenated in source
    /// order) to `(source, local index, member)`.
    fn route_seq(
        &self,
        mut i: u32,
        count: impl Fn(&dyn Catalog) -> u32,
    ) -> Result<(u32, u32, &(dyn Catalog + Send)), CatalogError> {
        for (s, m) in self.members.iter().enumerate() {
            let n = count(&**m);
            if i < n {
                return Ok((s as u32, i, &**m));
            }
            i -= n;
        }
        Err(CatalogError::OutOfRange)
    }

    fn build_ranks(&self) -> Result<Ranks, CatalogError> {
        let ms = &self.members;
        let artist = global_ranks(
            ms,
            |m| m.artist_count(),
            |m, l| resolve_name(|b| m.artist_sort_name(l, b)),
        )?;
        let album = global_ranks(
            ms,
            |m| m.album_count(),
            |m, l| resolve_ref(m, m.album(l)?.title),
        )?;
        let folder = global_ranks(
            ms,
            |m| m.folder_count(),
            |m, l| resolve_name(|b| m.folder_path(l, b)),
        )?;
        let genre = global_ranks(
            ms,
            |m| m.genre_count(),
            |m, l| resolve_name(|b| m.genre_name(l, b)),
        )?;
        // Albums in ArtistAlbumTrack order, as the baker sorts them; album
        // ranks are distinct, so the order is total.
        let mut all: Vec<((u32, u32, u32), u32, u32)> = Vec::new();
        for (s, m) in ms.iter().enumerate() {
            for l in 0..m.album_count() {
                let a = m.album(l)?;
                all.push((
                    (
                        rank_of(&artist, s, a.album_artist)?,
                        a.original_date.sort_key(),
                        album[s][l as usize],
                    ),
                    s as u32,
                    l,
                ));
            }
        }
        all.sort_unstable();
        let mut album_aat: Vec<Vec<u32>> = album.iter().map(|v| vec![0; v.len()]).collect();
        for (r, (_, s, l)) in all.into_iter().enumerate() {
            album_aat[s as usize][l as usize] = r as u32;
        }
        Ok(Ranks {
            album,
            folder,
            genre,
            album_aat,
        })
    }

    /// Materialize the merged order for `axis` (k > 1) as compound ids: a
    /// k-way merge of the members' streams. `k ≤ 16`, so the minimum is a
    /// linear scan over the heads (no heap), and per-source key buffers are
    /// reused (no allocation per track).
    fn materialize(&self, axis: BrowseAxis, r: &Ranks) -> Result<Vec<u32>, CatalogError> {
        let k = self.members.len();
        let mut out = Vec::with_capacity(self.order_len(axis) as usize);
        let mut cursor = vec![0u32; k];
        // `(int key, local)` of each source's head; `None` = stream exhausted.
        let mut heads: Vec<Option<(u64, u32)>> = vec![None; k];
        let mut keys: Vec<Vec<u8>> = vec![Vec::new(); k];
        let (mut lower, mut text) = (String::new(), Vec::new());
        let title = axis == BrowseAxis::Title;

        let mut advance = |s: usize,
                           heads: &mut [Option<(u64, u32)>],
                           keys: &mut [Vec<u8>]|
         -> Result<(), CatalogError> {
            let m = &*self.members[s];
            if cursor[s] >= m.order_len(axis) {
                heads[s] = None;
                return Ok(());
            }
            let local = m.order(axis, cursor[s])?;
            cursor[s] += 1;
            let t = m.track(local)?;
            let (d, n) = (t.disc_no, t.track_no);
            let int = match axis {
                BrowseAxis::Title => {
                    text.resize(usize::from(t.title.len), 0);
                    let len = m.resolve_str(t.title, &mut text)?;
                    let name =
                        std::str::from_utf8(&text[..len]).map_err(|_| CatalogError::Corrupt)?;
                    key_into(name, &mut keys[s], &mut lower);
                    0
                }
                BrowseAxis::ArtistAlbumTrack => pack_key(rank_of(&r.album_aat, s, t.album)?, d, n),
                BrowseAxis::Album => pack_key(rank_of(&r.album, s, t.album)?, d, n),
                BrowseAxis::Folder => pack_key(rank_of(&r.folder, s, t.folder)?, d, n),
                BrowseAxis::Genre => u64::from(rank_of(&r.genre, s, t.genre)?) << 32,
            };
            heads[s] = Some((int, local));
            Ok(())
        };
        for s in 0..k {
            advance(s, &mut heads, &mut keys)?;
        }
        loop {
            // The minimum head by (int key, title key, source).
            let mut best: Option<usize> = None;
            for s in 0..k {
                let Some((int, _)) = heads[s] else { continue };
                let better = match best {
                    None => true,
                    Some(b) => {
                        let (bint, _) = heads[b].expect("best is live");
                        if title { keys[s] < keys[b] } else { int < bint }
                    }
                };
                if better {
                    best = Some(s);
                }
            }
            let Some(s) = best else { break };
            let (_, local) = heads[s].expect("best is live");
            out.push(try_pack(s as u32, local)?);
            advance(s, &mut heads, &mut keys)?;
        }
        Ok(out)
    }
}

/// Resolve a heap `StrRef` (exact length known) into an owned `String`.
fn resolve_ref(cat: &dyn Catalog, s: StrRef) -> Result<String, CatalogError> {
    let mut buf = vec![0u8; s.len as usize];
    let n = cat.resolve_str(s, &mut buf)?;
    buf.truncate(n);
    String::from_utf8(buf).map_err(|_| CatalogError::Corrupt)
}

/// Resolve a name whose length isn't known up front (artist name, folder path),
/// growing the buffer until it fits.
fn resolve_name<F: Fn(&mut [u8]) -> Result<usize, CatalogError>>(
    f: F,
) -> Result<String, CatalogError> {
    let mut buf = vec![0u8; 256];
    loop {
        match f(&mut buf) {
            Ok(n) => {
                buf.truncate(n);
                return String::from_utf8(buf).map_err(|_| CatalogError::Corrupt);
            }
            Err(CatalogError::Truncated) => {
                if buf.len() >= 1 << 20 {
                    return Err(CatalogError::Truncated);
                }
                buf.resize(buf.len() * 2, 0);
            }
            Err(e) => return Err(e),
        }
    }
}

impl Catalog for MultiCatalog {
    fn track_count(&self) -> u32 {
        self.members.iter().map(|m| m.track_count()).sum()
    }

    fn album_count(&self) -> u32 {
        self.members.iter().map(|m| m.album_count()).sum()
    }

    fn artist_count(&self) -> u32 {
        self.members.iter().map(|m| m.artist_count()).sum()
    }

    fn genre_count(&self) -> u32 {
        self.members.iter().map(|m| m.genre_count()).sum()
    }

    fn genre_name(&self, id: GenreId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (s, local) = unpack(id);
        self.member(s)?.genre_name(local, buf)
    }

    fn resolve_locator(&self, key: &str) -> Option<TrackId> {
        self.resolve_locator_at(key, None)
    }

    /// The first member that resolves `key` wins (a relative path normally
    /// exists under one source root only); a caller that knows the root uses
    /// [`MultiCatalog::resolve_locator_in`].
    fn resolve_locator_at(&self, key: &str, segment: Option<u8>) -> Option<TrackId> {
        (0..self.members.len() as u32).find_map(|s| self.resolve_locator_in(s, key, segment))
    }

    fn segment(&self, id: TrackId) -> Option<Segment> {
        // `Segment.cue` indexes the album's side files: no id to re-pack.
        let (s, local) = unpack(id);
        self.member(s).ok()?.segment(local)
    }

    fn is_segmented(&self, id: TrackId) -> bool {
        let (s, local) = unpack(id);
        self.member(s).is_ok_and(|m| m.is_segmented(local))
    }

    fn track(&self, id: TrackId) -> Result<TrackRec, CatalogError> {
        let (s, local) = unpack(id);
        let mut r = self.member(s)?.track(local)?;
        r.id = try_pack(s, r.id)?;
        r.artist = try_pack(s, r.artist)?;
        r.album = try_pack(s, r.album)?;
        r.genre = try_pack(s, r.genre)?;
        r.folder = try_pack(s, r.folder)?;
        r.title = rp(s, r.title)?;
        Ok(r)
    }

    fn album(&self, id: AlbumId) -> Result<AlbumRec, CatalogError> {
        let (s, local) = unpack(id);
        let mut r = self.member(s)?.album(local)?;
        r.id = try_pack(s, r.id)?;
        r.album_artist = try_pack(s, r.album_artist)?;
        r.folder = try_pack(s, r.folder)?;
        r.title = rp(s, r.title)?;
        r.first_track = try_pack(s, r.first_track)?;
        // `art_id` is a per-source ref into that source's art.blob: re-pack it
        // with the source, but keep the 0 sentinel (no art) as 0.
        if r.art_id != 0 {
            r.art_id = try_pack(s, r.art_id)?;
        }
        Ok(r)
    }

    fn artist_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (s, local) = unpack(id);
        self.member(s)?.artist_name(local, buf)
    }

    fn artist_sort_name(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (s, local) = unpack(id);
        self.member(s)?.artist_sort_name(local, buf)
    }

    fn resolve_str(&self, s: StrRef, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (src, off) = unpack(s.off);
        self.member(src)?
            .resolve_str(StrRef { off, len: s.len }, buf)
    }

    fn order_len(&self, axis: BrowseAxis) -> u32 {
        self.members.iter().map(|m| m.order_len(axis)).sum()
    }

    fn order(&self, axis: BrowseAxis, i: u32) -> Result<TrackId, CatalogError> {
        if let [only] = self.members.as_slice() {
            // One source: its frozen order is the aggregate's.
            return try_pack(0, only.order(axis, i)?);
        }
        let ax = axis_index(axis);
        // Hold the lock across materialize: it reads the members, never this
        // cache, so there is no re-entrancy and no deadlock.
        let mut cache = self.cache.lock().expect("order-cache mutex poisoned");
        let Cache { orders, ranks } = &mut *cache;
        if orders[ax].is_none() {
            if ranks.is_none() {
                *ranks = Some(self.build_ranks()?);
            }
            let r = ranks.as_ref().expect("built above");
            orders[ax] = Some(self.materialize(axis, r)?);
        }
        orders[ax]
            .as_ref()
            .expect("materialized above")
            .get(i as usize)
            .copied()
            .ok_or(CatalogError::OutOfRange)
    }

    fn album_track(&self, album: AlbumId, i: u32) -> Result<TrackId, CatalogError> {
        let (s, local) = unpack(album);
        try_pack(s, self.member(s)?.album_track(local, i)?)
    }

    fn album_track_count(&self, album: AlbumId) -> u32 {
        let (s, local) = unpack(album);
        self.member(s).map_or(0, |m| m.album_track_count(local))
    }

    fn folder_count(&self) -> u32 {
        self.members.iter().map(|m| m.folder_count()).sum()
    }

    fn folder(&self, id: FolderId) -> Result<FolderRec, CatalogError> {
        let (s, local) = unpack(id);
        let mut r = self.member(s)?.folder(local)?;
        r.id = try_pack(s, r.id)?;
        r.name = rp(s, r.name)?;
        // Leave the "no parent" sentinel intact; only re-pack a real parent id.
        if r.parent != NO_FOLDER {
            r.parent = try_pack(s, r.parent)?;
        }
        Ok(r)
    }

    fn folder_path(&self, id: FolderId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (s, local) = unpack(id);
        self.member(s)?.folder_path(local, buf)
    }

    fn file_name(&self, id: TrackId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (s, local) = unpack(id);
        self.member(s)?.file_name(local, buf)
    }

    /// The member's when there is exactly one, else `0`: an aggregate has no
    /// single source identity (use [`MultiCatalog::persistent_ref`]).
    fn source_uid(&self) -> u64 {
        match self.members.as_slice() {
            [only] => only.source_uid(),
            _ => 0,
        }
    }

    fn track_uid(&self, id: TrackId) -> Option<Uid> {
        let (s, local) = unpack(id);
        self.member(s).ok()?.track_uid(local)
    }

    fn audio_key(&self, id: TrackId) -> Option<AudioKey> {
        let (s, local) = unpack(id);
        self.member(s).ok()?.audio_key(local)
    }

    /// Always `None`: a bare uid is ambiguous across sources. Use
    /// [`MultiCatalog::resolve_persistent`].
    fn id_for_uid(&self, _uid: Uid) -> Option<TrackId> {
        None
    }

    fn mbid(&self, id: TrackId) -> Option<Mbid> {
        let (s, local) = unpack(id);
        self.member(s).ok()?.mbid(local)
    }

    fn album_uid(&self, album: AlbumId) -> Option<Uid> {
        let (s, local) = unpack(album);
        self.member(s).ok()?.album_uid(local)
    }

    fn album_mbid(&self, album: AlbumId) -> Option<Mbid> {
        let (s, local) = unpack(album);
        self.member(s).ok()?.album_mbid(local)
    }

    fn loudness(&self, id: TrackId) -> Option<LoudnessRec> {
        let (s, local) = unpack(id);
        self.member(s).ok()?.loudness(local)
    }

    fn disc(&self, album: AlbumId, n: u16) -> Result<DiscRec, CatalogError> {
        let (s, local) = unpack(album);
        let mut d = self.member(s)?.disc(local, n)?;
        d.album = try_pack(s, d.album)?;
        d.subtitle = rp(s, d.subtitle)?;
        Ok(d)
    }

    fn side_file_count(&self, album: AlbumId) -> u32 {
        let (s, local) = unpack(album);
        self.member(s).map_or(0, |m| m.side_file_count(local))
    }

    fn side_file(&self, album: AlbumId, i: u32) -> Result<SideFileRec, CatalogError> {
        let (s, local) = unpack(album);
        rp_side(s, self.member(s)?.side_file(local, i)?)
    }

    /// `None` also when the record's ids do not fit the packed space (never
    /// a masked id).
    fn lyrics_for(&self, id: TrackId) -> Option<SideFileRec> {
        let (s, local) = unpack(id);
        rp_side(s, self.member(s).ok()?.lyrics_for(local)?).ok()
    }

    fn ghost_count(&self) -> u32 {
        self.members.iter().map(|m| m.ghost_count()).sum()
    }

    /// Ghosts of all members, in source order.
    fn ghost(&self, i: u32) -> Result<GhostRec, CatalogError> {
        let (s, local, m) = self.route_seq(i, |m| m.ghost_count())?;
        let mut g = m.ghost(local)?;
        if g.folder != NO_FOLDER {
            g.folder = try_pack(s, g.folder)?;
        }
        g.name = rp(s, g.name)?;
        g.title = rp(s, g.title)?;
        g.artist = rp(s, g.artist)?;
        g.album = rp(s, g.album)?;
        Ok(g)
    }

    fn journal_len(&self) -> u32 {
        self.members.iter().map(|m| m.journal_len()).sum()
    }

    /// Journals of all members, in source order (each oldest first).
    fn journal_entry(&self, i: u32) -> Result<JournalRec, CatalogError> {
        let (s, local, m) = self.route_seq(i, |m| m.journal_len())?;
        let j = m.journal_entry(local)?;
        Ok(JournalRec {
            old: rp(s, j.old)?,
            new: rp(s, j.new)?,
        })
    }

    fn playlist_count(&self) -> u32 {
        self.members.iter().map(|m| m.playlist_count()).sum()
    }

    fn playlist_name(&self, p: PlaylistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        let (s, local) = unpack(p);
        self.member(s)?.playlist_name(local, buf)
    }

    fn playlist_len(&self, p: PlaylistId) -> u32 {
        let (s, local) = unpack(p);
        self.member(s).map_or(0, |m| m.playlist_len(local))
    }

    fn playlist_track(&self, p: PlaylistId, i: u32) -> Result<TrackId, CatalogError> {
        let (s, local) = unpack(p);
        try_pack(s, self.member(s)?.playlist_track(local, i)?)
    }
}
