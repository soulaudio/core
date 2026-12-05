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
//! sources). The durable identity of a track is [`TrackRef`] —
//! `(source_uid, uid)` — see [`MultiCatalog::persistent_ref`] /
//! [`MultiCatalog::resolve_persistent`]. A bare uid is ambiguous across
//! sources, so [`Catalog::id_for_uid`] on an aggregate is always `None`; so is
//! a `source_uid` shared by several members (a copied root), which then never
//! resolves. Ghosts and journal entries name their source through
//! [`MultiCatalog::ghost_ref`] / [`MultiCatalog::journal_source`].
//!
//! # Locators: first source wins
//!
//! A locator key is relative to a source root, and the aggregate does not know
//! the roots. [`Catalog::resolve_locator`] / [`Catalog::resolve_locator_at`]
//! therefore try the members in source order and return the **first** match:
//! when the same relative path exists under two roots, the lower source wins.
//! A caller that knows the root resolves in that source only with
//! [`MultiCatalog::resolve_locator_in`].
//!
//! # Browse order
//!
//! With one member the aggregate order **is** the member's order (re-packed on
//! the fly, nothing materialized). With `k > 1` each axis is materialized once
//! by a k-way merge of the members' pre-sorted streams. Heads compare by
//! **integer global entity ranks** — every artist sort name, album title,
//! folder path and genre name is collated once and ranked over
//! `(key, source, local)`, exactly the rank the baker would assign in the
//! union — packed with `(disc, track)` into one `u64`, as the baker does.
//! Ties break by
//! source; within one source the member's frozen stream order stands. The
//! merged order therefore equals baking the union.
//!
//! The Title axis needs no ranks: each member's titles are read once into
//! owned buffers, the 16-byte prefixes of their collation keys (the baker's
//! `prefix16`) are computed on worker threads, and the merge compares
//! prefixes, refining by full keys only where prefixes tie. Ranks are built
//! on the first rank-axis materialization (a failed build is cached).
#![forbid(unsafe_code)]
#![deny(unconditional_recursion)]

use std::sync::Mutex;

use soul_audio_catalog::{
    AlbumId, AlbumRec, ArtistCreditRec, ArtistId, AudioKey, BrowseAxis, Catalog, CatalogError,
    CatalogInvalidate, DiscRec, FolderId, FolderRec, GenreId, GhostRec, JournalRec, LoudnessRec,
    Mbid, NO_FOLDER, PlaylistId, Segment, SideDetail, SideFileRec, StrRef, TrackId, TrackRec, Uid,
};
use soul_audio_index::collation::key_into;

/// A track's durable `(source_uid, uid)` (shared with playlists).
pub use soul_audio_catalog::TrackRef;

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

/// The former name of [`TrackRef`] (a track's `(source_uid, uid)`): the
/// aggregate's persistent refs ([`MultiCatalog::persistent_ref`],
/// [`MultiCatalog::resolve_persistent`]) are the shared
/// [`soul_audio_catalog::TrackRef`] that playlists store too. Kept as an
/// alias so existing callers (incl. struct literals) still compile.
#[deprecated(note = "use soul_audio_catalog::TrackRef (re-exported here as TrackRef)")]
pub type PersistentRef = TrackRef;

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
    /// Built on the first rank-axis materialization; a failure is kept too
    /// (re-reading every entity name per call would not heal it).
    ranks: Option<Result<Ranks, CatalogError>>,
}

type Member = Box<dyn CatalogInvalidate + Send>;

/// Rank every entity of every member over `(collation key, source, local)`.
fn global_ranks(
    members: &[Member],
    count: impl Fn(&dyn Catalog) -> u32,
    name: impl Fn(&dyn Catalog, u32) -> Result<String, CatalogError>,
) -> Result<Vec<Vec<u32>>, CatalogError> {
    let mut all: Vec<(Vec<u8>, u32, u32)> = Vec::new();
    let mut lower = String::new();
    for (s, m) in members.iter().enumerate() {
        for l in 0..count((**m).as_catalog()) {
            let mut k = Vec::new();
            key_into(&name((**m).as_catalog(), l)?, &mut k, &mut lower);
            all.push((k, s as u32, l));
        }
    }
    all.sort_unstable();
    let mut out: Vec<Vec<u32>> = members
        .iter()
        .map(|m| vec![0; count((**m).as_catalog()) as usize])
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

/// Re-pack one artist credit's source-local ids/refs into the aggregate space.
fn rp_credit(s: u32, mut r: ArtistCreditRec) -> Result<ArtistCreditRec, CatalogError> {
    r.artist = try_pack(s, r.artist)?;
    r.credited_name = rp(s, r.credited_name)?;
    r.join_phrase = rp(s, r.join_phrase)?;
    Ok(r)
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
    pub fn persistent_ref(&self, id: TrackId) -> Option<TrackRef> {
        let (s, l) = unpack(id);
        let m = self.member(s).ok()?;
        let source_uid = m.source_uid();
        if source_uid == 0 {
            return None;
        }
        Some(TrackRef {
            source_uid,
            uid: m.track_uid(l)?,
        })
    }

    /// The current compound id of `r`, or `None` when its source is not a
    /// member, the uid is not a live track there (unknown, or a ghost), or
    /// **several** members share `r.source_uid` (a copied library root): an
    /// ambiguous source never resolves, so a ref can never land on another
    /// member's track.
    #[must_use]
    pub fn resolve_persistent(&self, r: TrackRef) -> Option<TrackId> {
        if r.source_uid == 0 {
            return None;
        }
        let mut owners =
            (0..self.members.len()).filter(|&s| self.members[s].source_uid() == r.source_uid);
        let s = owners.next()?;
        if owners.next().is_some() {
            return None;
        }
        try_pack(s as u32, self.members[s].id_for_uid(r.uid)?).ok()
    }

    /// The durable identity of ghost `i` (in [`Catalog::ghost`] numbering):
    /// its source's `source_uid` and its uid. `None` when `i` is out of range,
    /// the ghost cannot be read, the source is ephemeral (`source_uid == 0`)
    /// or the ghost has no uid.
    #[must_use]
    pub fn ghost_ref(&self, i: u32) -> Option<TrackRef> {
        let (_, local, m) = self.route_seq(i, |m| m.ghost_count()).ok()?;
        let source_uid = m.source_uid();
        let uid = m.ghost(local).ok()?.uid;
        (source_uid != 0 && uid != 0).then_some(TrackRef { source_uid, uid })
    }

    /// The `source_uid` of the source whose journal holds entry `i` (in
    /// [`Catalog::journal_entry`] numbering): its locators are relative to
    /// that source's root. `None` when `i` is out of range or the source is
    /// ephemeral (`source_uid == 0`).
    #[must_use]
    pub fn journal_source(&self, i: u32) -> Option<u64> {
        let (_, _, m) = self.route_seq(i, |m| m.journal_len()).ok()?;
        Some(m.source_uid()).filter(|&u| u != 0)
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

    /// Resolve an album uid to a compound [`AlbumId`] in ONE source — the album
    /// analog of [`resolve_locator_in`](Self::resolve_locator_in). The member
    /// linear-scans its album uids ([`Catalog::album_id_for_uid`]); the local
    /// id is packed with `source`. `None` when `source` is unknown or no album
    /// in it carries `album_uid`. The aggregate [`Catalog::album_id_for_uid`]
    /// is always `None` (a bare uid is ambiguous across sources) — a caller
    /// that knows the source (via its `source_uid`) resolves through here.
    #[must_use]
    pub fn album_id_for_uid_in(&self, source: u32, album_uid: Uid) -> Option<AlbumId> {
        let local = self.member(source).ok()?.album_id_for_uid(album_uid)?;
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
    fn member(&self, s: u32) -> Result<&dyn Catalog, CatalogError> {
        self.members
            .get(s as usize)
            .map(|b| (**b).as_catalog())
            .ok_or(CatalogError::OutOfRange)
    }

    /// Route sequence index `i` (ghosts, journal: concatenated in source
    /// order) to `(source, local index, member)`.
    fn route_seq(
        &self,
        mut i: u32,
        count: impl Fn(&dyn Catalog) -> u32,
    ) -> Result<(u32, u32, &dyn Catalog), CatalogError> {
        for (s, m) in self.members.iter().enumerate() {
            let n = count((**m).as_catalog());
            if i < n {
                return Ok((s as u32, i, (**m).as_catalog()));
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

    /// Materialize the merged Title order (k > 1). Titles are read serially
    /// per member into owned buffers (members are `!Sync`); the 16-byte
    /// prefixes of their collation keys are computed on worker threads over
    /// that owned data; the k-way merge compares prefixes and computes full
    /// keys only for heads whose prefixes tie. No entity ranks are needed.
    fn materialize_title(&self) -> Result<Vec<u32>, CatalogError> {
        let streams: Vec<TitleStream> = self
            .members
            .iter()
            .map(|m| TitleStream::read((**m).as_catalog()))
            .collect::<Result<_, _>>()?;
        let total: usize = streams.iter().map(|t| t.locals.len()).sum();
        let mut prefixes: Vec<Vec<u128>> =
            streams.iter().map(|t| vec![0; t.locals.len()]).collect();
        let chunk = total.div_ceil(workers()).max(1);
        std::thread::scope(|sc| {
            let mut jobs = Vec::new();
            for (st, pre) in streams.iter().zip(prefixes.iter_mut()) {
                for (c, part) in pre.chunks_mut(chunk).enumerate() {
                    jobs.push(sc.spawn(move || -> Result<(), CatalogError> {
                        let (mut key, mut lower) = (Vec::new(), String::new());
                        for (j, slot) in part.iter_mut().enumerate() {
                            key_into(st.title(c * chunk + j)?, &mut key, &mut lower);
                            *slot = prefix16(&key);
                        }
                        Ok(())
                    }));
                }
            }
            jobs.into_iter()
                .try_for_each(|h| h.join().expect("title key worker panicked"))
        })?;

        let k = streams.len();
        let mut out = Vec::with_capacity(total);
        let mut cur = vec![0usize; k];
        let (mut ka, mut kb, mut lower) = (Vec::new(), Vec::new(), String::new());
        loop {
            let mut best: Option<usize> = None;
            for s in 0..k {
                if cur[s] >= prefixes[s].len() {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some(b) => {
                        let (ps, pb) = (prefixes[s][cur[s]], prefixes[b][cur[b]]);
                        if ps != pb {
                            ps < pb
                        } else {
                            // Equal prefixes: refine by the full keys.
                            key_into(streams[s].title(cur[s])?, &mut ka, &mut lower);
                            key_into(streams[b].title(cur[b])?, &mut kb, &mut lower);
                            ka < kb
                        }
                    }
                };
                if better {
                    best = Some(s);
                }
            }
            let Some(s) = best else { break };
            out.push(try_pack(s as u32, streams[s].locals[cur[s]])?);
            cur[s] += 1;
        }
        Ok(out)
    }

    /// Materialize the merged order for a rank `axis` (k > 1) as compound ids: a
    /// k-way merge of the members' streams. `k ≤ 16`, so the minimum is a
    /// linear scan over the heads (no heap), and per-source key buffers are
    /// reused (no allocation per track).
    fn materialize(&self, axis: BrowseAxis, r: &Ranks) -> Result<Vec<u32>, CatalogError> {
        let k = self.members.len();
        let mut out = Vec::with_capacity(self.order_len(axis) as usize);
        let mut cursor = vec![0u32; k];
        // `(int key, local)` of each source's head; `None` = stream exhausted.
        let mut heads: Vec<Option<(u64, u32)>> = vec![None; k];
        let mut advance = |s: usize,
                           heads: &mut [Option<(u64, u32)>]|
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
                BrowseAxis::Title => unreachable!("Title is merged by materialize_title"),
                BrowseAxis::ArtistAlbumTrack => pack_key(rank_of(&r.album_aat, s, t.album)?, d, n),
                BrowseAxis::Album => pack_key(rank_of(&r.album, s, t.album)?, d, n),
                BrowseAxis::Folder => pack_key(rank_of(&r.folder, s, t.folder)?, d, n),
                BrowseAxis::Genre => u64::from(rank_of(&r.genre, s, t.genre)?) << 32,
            };
            heads[s] = Some((int, local));
            Ok(())
        };
        for s in 0..k {
            advance(s, &mut heads)?;
        }
        // The minimum head by (int key, source); ties keep the lower source.
        while let Some((s, (_, local))) = heads
            .iter()
            .enumerate()
            .filter_map(|(s, h)| h.map(|h| (s, h)))
            .min_by_key(|&(s, (int, _))| (int, s))
        {
            out.push(try_pack(s as u32, local)?);
            advance(s, &mut heads)?;
        }
        Ok(out)
    }
}

/// One member's Title stream, read into owned memory: the stream's track
/// ids and their titles (concatenated UTF-8, `ends[i]` = end of title `i`).
struct TitleStream {
    locals: Vec<u32>,
    text: Vec<u8>,
    ends: Vec<usize>,
}

impl TitleStream {
    fn read(m: &dyn Catalog) -> Result<Self, CatalogError> {
        let n = m.order_len(BrowseAxis::Title) as usize;
        let mut st = TitleStream {
            locals: Vec::with_capacity(n),
            text: Vec::with_capacity(n * 32),
            ends: Vec::with_capacity(n),
        };
        for i in 0..n as u32 {
            let local = m.order(BrowseAxis::Title, i)?;
            let t = m.track(local)?;
            let at = st.text.len();
            st.text.resize(at + usize::from(t.title.len), 0);
            let len = m.resolve_str(t.title, &mut st.text[at..])?;
            st.text.truncate(at + len);
            st.locals.push(local);
            st.ends.push(st.text.len());
        }
        Ok(st)
    }

    fn title(&self, i: usize) -> Result<&str, CatalogError> {
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        std::str::from_utf8(&self.text[start..self.ends[i]]).map_err(|_| CatalogError::Corrupt)
    }
}

/// First 16 bytes of a collation key, zero-padded, big-endian (the baker's
/// prefix): ordering by it agrees with ordering by the full key wherever the
/// prefixes differ; equal prefixes are refined by the full keys.
fn prefix16(key: &[u8]) -> u128 {
    let mut b = [0u8; 16];
    let n = key.len().min(16);
    b[..n].copy_from_slice(&key[..n]);
    u128::from_be_bytes(b)
}

/// Worker threads for the Title key pass.
fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 8))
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

    fn artist_entity_key(&self, id: ArtistId, buf: &mut [u8]) -> Result<usize, CatalogError> {
        // Buffer-based (the member resolves the string from its own heap), so no
        // cross-source `StrRef` re-pack is needed - just route to the owning member.
        let (s, local) = unpack(id);
        self.member(s)?.artist_entity_key(local, buf)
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
            let order = if axis == BrowseAxis::Title {
                self.materialize_title()?
            } else {
                let r = ranks
                    .get_or_insert_with(|| self.build_ranks())
                    .as_ref()
                    .map_err(|e| *e)?;
                self.materialize(axis, r)?
            };
            orders[ax] = Some(order);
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

    /// Always `None`: a bare album uid is ambiguous across sources. Use
    /// [`MultiCatalog::album_id_for_uid_in`] with the known source.
    fn album_id_for_uid(&self, _uid: Uid) -> Option<AlbumId> {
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

    fn track_artist_count(&self, id: TrackId) -> u32 {
        let (s, local) = unpack(id);
        self.member(s).map_or(0, |m| m.track_artist_count(local))
    }
    fn track_artist(&self, id: TrackId, i: u32) -> Result<ArtistCreditRec, CatalogError> {
        let (s, local) = unpack(id);
        rp_credit(s, self.member(s)?.track_artist(local, i)?)
    }
    fn album_artist_count(&self, id: AlbumId) -> u32 {
        let (s, local) = unpack(id);
        self.member(s).map_or(0, |m| m.album_artist_count(local))
    }
    fn album_artist(&self, id: AlbumId, i: u32) -> Result<ArtistCreditRec, CatalogError> {
        let (s, local) = unpack(id);
        rp_credit(s, self.member(s)?.album_artist(local, i)?)
    }
    fn track_genre_count(&self, id: TrackId) -> u32 {
        let (s, local) = unpack(id);
        self.member(s).map_or(0, |m| m.track_genre_count(local))
    }
    fn track_genre(&self, id: TrackId, i: u32) -> Result<GenreId, CatalogError> {
        let (s, local) = unpack(id);
        try_pack(s, self.member(s)?.track_genre(local, i)?)
    }
    fn album_is_compilation(&self, id: AlbumId) -> bool {
        let (s, local) = unpack(id);
        self.member(s).is_ok_and(|m| m.album_is_compilation(local))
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

impl soul_audio_catalog::Invalidate for MultiCatalog {
    fn invalidate_all(&mut self) {
        for m in &mut self.members {
            m.invalidate_all();
        }
        self.clear_memo();
    }
    fn invalidate_range(&mut self, lo: u64, hi: u64) {
        for m in &mut self.members {
            m.invalidate_range(lo, hi);
        }
        self.clear_memo();
    }
}

impl MultiCatalog {
    /// Drop the lazily-built merge state so the next read rebuilds it over the
    /// (now invalidated) members.
    fn clear_memo(&mut self) {
        // `invalidate_all`/`invalidate_range` take `&mut self`, so `get_mut`
        // reaches the `Cache` directly, with no lock needed.
        let c = self.cache.get_mut().unwrap_or_else(|e| e.into_inner());
        const NONE_ORDER: Option<Vec<u32>> = None;
        c.orders = [NONE_ORDER; AXIS_COUNT];
        c.ranks = None;
    }
}

#[cfg(test)]
mod invalidate_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use embedded_io::{ErrorType, Read, Seek, SeekFrom};
    use soul_audio_catalog::{Catalog, Invalidate};
    use soul_audio_index::IndexReader;
    use soul_audio_index::build::{AlbumMeta, CatalogInput, FolderInput, TrackInput, write_index};
    use soul_audio_repository::CachedSource;

    // Serves `a` while the shared flag is false, `b` once flipped true.
    // IMPORTANT: the flag is `Arc<AtomicBool>` (Send + Sync), NOT `Rc<Cell<bool>>`.
    // `Member = Box<dyn CatalogInvalidate + Send>` requires the source to be
    // `Send`; `Rc` is `!Send`, and even `Arc<Cell<bool>>` is `!Send` (`Cell: !Sync`).
    // Only `Arc<AtomicBool>` keeps `SwitchSource: Send` so it coerces into `Member`.
    struct SwitchSource {
        a: Vec<u8>,
        b: Vec<u8>,
        on_b: Arc<AtomicBool>,
        pos: u64,
    }
    impl SwitchSource {
        fn new(a: Vec<u8>, b: Vec<u8>, on_b: Arc<AtomicBool>) -> Self {
            Self { a, b, on_b, pos: 0 }
        }
        fn buf(&self) -> &[u8] {
            if self.on_b.load(Ordering::SeqCst) {
                &self.b
            } else {
                &self.a
            }
        }
    }
    impl ErrorType for SwitchSource {
        type Error = core::convert::Infallible;
    }
    impl Read for SwitchSource {
        fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
            let buf = self.buf();
            let n = (buf.len() as u64)
                .saturating_sub(self.pos)
                .min(out.len() as u64) as usize;
            out[..n].copy_from_slice(&buf[self.pos as usize..self.pos as usize + n]);
            self.pos += n as u64;
            Ok(n)
        }
    }
    impl Seek for SwitchSource {
        fn seek(&mut self, from: SeekFrom) -> Result<u64, Self::Error> {
            let len = self.buf().len() as u64;
            self.pos = match from {
                SeekFrom::Start(o) => o,
                SeekFrom::End(o) => (len as i64 + o) as u64,
                SeekFrom::Current(o) => (self.pos as i64 + o) as u64,
            };
            Ok(self.pos)
        }
    }

    /// A minimal one-track `.soulidx`: `title` is the track's title (and is
    /// baked into `file_name` too). Every other entity (1 artist, 1 genre, 1
    /// album, 2 folders) is fixed, so two bakes that only vary `title` (kept
    /// the same byte length across calls — see [`member`]) produce
    /// byte-identical section layouts, differing only in the heap bytes the
    /// title occupies. That matters because `IndexReader::new` parses the
    /// header/section table once, eagerly, from whichever buffer is live at
    /// construction time (always `a`, here) and never re-parses it — so a
    /// *count* (`track_count`, `order_len`, …) can never change post-flip,
    /// invalidated or not. Equal-length titles over an otherwise-identical
    /// shape keep every byte range `self.sec`/`self.h` recorded for `a` valid
    /// for `b` too, so the *content* a live read serves is the only — and a
    /// genuinely cache-sensitive — observable.
    fn minimal_input(title: &str) -> CatalogInput {
        CatalogInput {
            tracks: vec![TrackInput {
                title: title.into(),
                folder: 1,
                disc_no: 1,
                track_no: 1,
                file_name: format!("{title}.flac"),
                uid: 1,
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
            ..Default::default()
        }
    }

    /// A member whose single track is titled `title_a` while the shared flag
    /// is false, `title_b` (same byte length as `title_a` — see
    /// [`minimal_input`]) once flipped true. Returns the boxed member and the
    /// shared flip flag; flip the backing buffer with
    /// `flag.store(true, Ordering::SeqCst)`.
    fn member(
        title_a: &str,
        title_b: &str,
    ) -> (Box<dyn CatalogInvalidate + Send>, Arc<AtomicBool>) {
        assert_eq!(
            title_a.len(),
            title_b.len(),
            "fixture titles must share a byte length so both bakes share one section layout"
        );
        let a = write_index(&minimal_input(title_a)).unwrap();
        let b = write_index(&minimal_input(title_b)).unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let src = SwitchSource::new(a, b, flag.clone());
        (
            Box::new(IndexReader::new(CachedSource::<_, 4>::new(src))),
            flag,
        )
    }

    /// Resolve track `id`'s title into an owned `String` (through whatever
    /// caching the catalog — and, for a `MultiCatalog`, its member — does).
    fn title_of(cat: &dyn Catalog, id: u32) -> String {
        let rec = cat.track(id).unwrap();
        let mut buf = [0u8; 32];
        let n = cat.resolve_str(rec.title, &mut buf).unwrap();
        String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    #[test]
    fn invalidate_fans_out_to_member_caches() {
        // single member; prime the cache on A ("aaaaa"), flip to B ("zzzzz"),
        // still cached ⇒ "aaaaa"; invalidate ⇒ "zzzzz".
        let (m, flag) = member("aaaaa", "zzzzz");
        let mut multi = MultiCatalog::new(vec![m]);

        assert_eq!(title_of(&multi, pack(0, 0)), "aaaaa");
        flag.store(true, Ordering::SeqCst);
        assert_eq!(
            title_of(&multi, pack(0, 0)),
            "aaaaa",
            "the member's block cache must still serve the pre-flip read"
        );
        multi.invalidate_all();
        assert_eq!(
            title_of(&multi, pack(0, 0)),
            "zzzzz",
            "invalidate_all must fan out to the member's cache"
        );
    }

    #[test]
    fn invalidate_clears_the_merge_memo() {
        // Two members (k > 1): `order()` materializes and memoizes a merged
        // Title order the first time it's read. Build the memo while member 0
        // sorts first ("aaaaa" < "mmmmm"), flip both members' content so the
        // *un-memoized* order would put member 1 first ("mmmmm" < "zzzzz"),
        // then confirm `invalidate_all` clears the memo too: without that,
        // the stale materialized `Vec` would keep answering with the
        // pre-flip order even though both members' own caches were fanned
        // out and cleared.
        let (m0, flag0) = member("aaaaa", "zzzzz");
        let (m1, flag1) = member("mmmmm", "mmmmm");
        let mut multi = MultiCatalog::new(vec![m0, m1]);

        assert_eq!(multi.order(BrowseAxis::Title, 0).unwrap(), pack(0, 0));
        assert_eq!(multi.order(BrowseAxis::Title, 1).unwrap(), pack(1, 0));
        assert_eq!(
            multi.cached_axes(),
            1,
            "the Title order must be memoized by now"
        );

        flag0.store(true, Ordering::SeqCst);
        flag1.store(true, Ordering::SeqCst);

        // Stale: the memoized order keeps answering with the pre-flip order.
        assert_eq!(multi.order(BrowseAxis::Title, 0).unwrap(), pack(0, 0));

        multi.invalidate_all();
        assert_eq!(
            multi.order(BrowseAxis::Title, 0).unwrap(),
            pack(1, 0),
            "invalidate_all must clear the merge memo so it rebuilds over fresh member reads"
        );
        assert_eq!(multi.order(BrowseAxis::Title, 1).unwrap(), pack(0, 0));
    }
}
