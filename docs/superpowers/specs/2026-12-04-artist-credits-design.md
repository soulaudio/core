# Artist Credits and the Artist Page - Design (Spec 2)

**Status:** approved design, pending implementation plan
**Scope:** soul-audio-core (format, scan/extract, catalog) + soul-player-ng (artist page, Artists browser)
**Relationship:** this is Spec 2 of the indexing-improvements program. It builds the shared multi-value `.soulidx` section previewed in `2026-12-03-genre-normalization-design.md` and is grounded in `2026-12-03-multi-artist-research-notes.md` plus two 2026-12-04 research passes (streaming-service artist pages; self-hosted/audiophile players). Multi-genre membership rides the same format section and is specified alongside here.

## Goal

Model multiple artists per track and per album as first-class linked entities with roles, so that:
- a track credited "A feat. B" shows both A and B as navigable artists;
- a single artist has a profile page with a proper **Discography** (Albums / Singles & EPs / Compilations) and a separate **Appears On** section;
- a multi-artist / collaboration album appears as a first-class album in **every** credited artist's Discography;
- the Artists browser can be filtered to album-artists-only (hide sideman/guest/composer clutter).

## Guiding principles (non-negotiable - our differentiator)

1. **Never rewrite the user's on-disk tags.** We read and display them; the `.soulidx` index is rebaked from the files each scan. This is soul-player's existing posture and precisely where Roon loses serious collectors.
2. **Local tags always win for identity and grouping.** Any future enrichment (bios, images) is display-only and overridable; it never overrides the grouping derived from the user's tags.

These two are the consistent, loudest audiophile demand across every forum surveyed.

## Non-goals

- **No tag write-back**, no "auto-correct" of tags (principle 1).
- **No stable artist uid in v1.** Artist identity stays the display-name string (see Identity, below). A durable artist uid is a possible later hardening, out of scope here.
- **No external metadata fetch** (MusicBrainz enrichment remains the separate future plan; MBIDs already in tags are used only for disambiguation/album identity).
- **No "With [Artist]" clustering in the first shippable set** - deferred to Phase C.

## The one model (from the research)

Streaming services (Spotify's Music Metadata Style Guide is the explicit rulebook) and audiophile players (Roon's staff-stated rule) converge on the same model:

- **Artists are linked entities with a role, credited at two levels:** product/release (album) level and track level.
- **The master rule:** a release is in artist X's **Discography** iff X is a **product-level main** artist; if X is credited only at **track level** (featured/performer, excluding composer/production), the release is in X's **Appears On**. The same release routinely sits in A's Discography and B's Appears On simultaneously - that is correct.
- **Collaboration albums** carry multiple product-level mains and appear as first-class albums in every credited artist's Discography.
- **Store a display-credit string AND an ordered list of credit tuples**; navigation uses the entities, display reassembles the string. Never derive identity from the string.

The canonical data shape is MusicBrainz's "artist credit"; Funkwhale's spec is the cleanest engineering translation: an ordered list of `(artist, as-credited name, join phrase)` per album and per track.

## Current state (verified; may shift - re-check at implementation time)

- Core is single-artist throughout: `TrackRec.artist: ArtistId` (one), `AlbumRec.album_artist: ArtistId` (one). Artist entities are interned from both track-artist and album-artist tags into one table (`crates/soul-audio-import/src/lib.rs`, `Interner::artist`). Artists already carry a sort-name slot.
- The tag sink keeps only the FIRST `ARTIST` value and discards the rest (`crates/soul-audio-tags/src/owned.rs`, first-value-wins), even though Vorbis/FLAC and ID3v2.4 carry multiple.
- -ng identifies an artist by its display-name string end-to-end (routing `open_artist: Option<String>`, grouping key, artwork `ArtworkTarget::Artist(name)`); no stable id. `app/src/views/track_row.rs` renders the whole artist string as one cell. A crude "appears on" already happens unlabeled (an artist's lone track on someone else's album shows in their discography).
- Artist **sort-names are already fully on main**: `tags` reads `ARTISTSORT`/`ALBUMARTISTSORT` (Vorbis/ID3 `TSOP`/MP4 `soar`), the index emits an `artist_sorts` StrRef table (`build/emit.rs`, `sort_of()`), and the ArtistAlbumTrack order is keyed on the sort-name. (An old `feat/artist-sort-names` branch was its 3-week-old, 143-commits-behind original version; it was superseded by main and has been deleted. There is NO sequencing gate from it.)

## Data model

### Artist credit (core)

Introduce a credit list, used for both albums and tracks:

```
struct ArtistCredit {
    artist: ArtistId,      // the interned artist entity (identity = name string in v1)
    credited_name: StrRef, // "as credited" on this release/track (may differ from the entity name)
    join_phrase: StrRef,   // text that follows this artist when reassembling the display string
                           //   (" feat. ", " & ", ", ", "") - from the tag, not invented
    role: ArtistRole,      // see below
}

enum ArtistRole { Main, Featured, Performer, Remixer, Composer, Producer, With }
```

- An **album** carries an ordered `Vec<ArtistCredit>` = its product-level credit (the main artists billed for the release).
- A **track** carries an ordered `Vec<ArtistCredit>` = its track-level credit.
- The existing single `artist` / `album_artist` id in the TRACK / ALBUM row stays as the **primary** (the first `Main` credit), so the frozen Browse axes (ArtistAlbumTrack, ordering) and all existing single-artist code keep working unchanged. The full credit lists live in the new optional section.

`display_credit` (the rendered string) is NOT stored separately: it is reassembled from `credited_name + join_phrase` across the credit list, which reproduces the user's original string when the tags carried join phrases, and otherwise joins with a configurable separator. (Storing the raw string verbatim is an alternative if reassembly proves lossy; decide at implementation time.)

### The shared multi-value `.soulidx` section

Add ONE new optional section carrying all per-track and per-album variable-length lists, powering BOTH this spec and multi-genre membership:

- **TRACK_ARTISTS**: per-track `[ArtistCredit]` (CSR-style: a per-track offset+count into a flat credit array).
- **ALBUM_ARTISTS**: per-album `[ArtistCredit]`.
- **TRACK_GENRES**: per-track `[GenreId]` (multi-genre membership; from the genre spec's deferred half).

Because it is an OPTIONAL section, an older reader skips it (the `reader.rs` unknown-section skip), and the single-value row fields remain the fallback. Whether this stays within format v9 as new optional sections or bumps the format version is an implementation detail; format bumps are migration-free (rebaked each scan). The reuse fingerprint already folds `BAKE_OUTPUT_VERSION` (see the scan-reuse-fingerprint work), so bumping `NORM_REV` when this ships invalidates any persisted bake.

### Catalog / reader API

Add to the `Catalog` trait (and `IndexReader` + `MultiCatalog`):
- `track_artists(TrackId) -> impl Iterator<Item = ArtistCreditRec>` (falls back to the single `artist` when the section is absent).
- `album_artists(AlbumId) -> impl Iterator<Item = ArtistCreditRec>` (falls back to the single `album_artist`).
- `track_genres(TrackId) -> impl Iterator<Item = GenreId>` (falls back to the single `genre`).

## Tag reading (scan/extract)

1. **Read native multi-value first.** Stop discarding in `owned.rs`: collect ALL `ARTIST`/`ARTISTS`, `ALBUMARTIST`/`ALBUMARTISTS` values (Vorbis repeated fields, ID3v2.4 NUL lists, MP4 arrays where reliable). Prefer the plural `ARTISTS`/`ALBUMARTISTS` tag when present; use the singular as the display string.
2. **Split single-valued strings only** on ` feat. ` / ` ft. ` / ` featuring ` / `;` (and space-padded ` / ` as opt-in). NEVER split on `&` or bare `/` (protects "AC/DC", "Simon & Garfunkel", "Drum & Bass"). Ship a **split-exception list** (case-insensitive, longest-match-wins, word-boundary-safe) seeded with known names.
3. **`feat.` detection** uses the two-token-set rule from the research notes: strict tokens in titles, permissive in the artist field; look in BOTH the artist field and the title (iTunes puts "(feat. X)" in the title, MusicBrainz in the artist credit); case-insensitive, anchored on whitespace/brackets. A featured artist parsed out gets `role = Featured`; the primary(s) before the join get `role = Main`.
4. **Compilation flag**: read `TCMP` (ID3), `COMPILATION`/`ITUNESCOMPILATION` (Vorbis), `cpil` (MP4). Treat value 1 as a Various-Artists signal; also treat `ALBUMARTIST = "Various Artists"` as VA. Do NOT auto-guess VA from a mere featured guest - honor the user's explicit declaration.
5. Roles beyond Main/Featured (Performer/Remixer/Composer/Producer) are read where the tags provide them; absent that, a plain artist is `Performer` on a track and `Main` where it is the album-artist. Composer/Producer are excluded from Appears-On.

## Release-type classification

Classify each album into a bucket for the Discography (Spotify/Apple rule, computed locally from what we have):
- **Single**: <= 3 tracks AND total duration <= 30 min.
- **EP**: 4-6 tracks AND total duration <= 30 min.
- **Album**: 7+ tracks OR total duration > 30 min.
- **Compilation**: VA flag set, or album-artist is "Various Artists". ("Majority previously-released" is not knowable from local tags, so VA/flag is our Compilation signal.)

## The derivation (Discography vs Appears On)

Grouping is by **album-artist set + album name** (+ the existing album uid as escape hatch), never by per-track artist or per-track date - this is the universal anti-fragmentation rule.

For an artist X:
- **Discography(X)** = albums where X is in the album's product-level credit with `role in {Main, Remixer}`, bucketed by release-type (Albums / Singles & EPs / Compilations). A collab album with X among its album-artists appears here for X (and independently for each co-main).
- **Appears On(X)** = albums where X appears in some track's track-level credit as a performing role (Main/Featured/Performer/Remixer) but is NOT in the album's product-level credit. Composer-only / Producer-only credits are excluded.
- X never appears in both buckets for the same album.

## -ng UI

### Artist page (Phase B)
Top-to-bottom: header -> **Top tracks** (by play count) -> **Discography** (Albums, then Singles & EPs, then Compilations; chronological within each, alternate editions collapsed under the primary where detectable) -> **Appears On** (chronological, newest first) -> About. Each release is one clickable card; a collab album is the same album entry under each co-main.

### Multi-artist track rows
`track_row` renders the `display_credit` with each credited artist a separate link; the `track_menu` "Go to artist" offers each entity (not the whole string). Clicking a featured artist navigates to that artist's page, where the album appears under Appears On.

### Artists browser toggle
A setting (and/or header toggle) switches the Artists list between **Album-Artists only** (clean - only artists who head at least one album) and **All Artists** (includes track-level guests/performers). Default: album-artists only. This is the single most-requested artist-navigation feature in the research.

## Identity (v1 decision)

Artist identity stays the **display-name string** (our current model), not a new durable uid. Rationale: the name-string conflation the research warns about is a distributor/streaming-scale problem; a local, curated library does not hit it, and MBIDs in tags disambiguate where present. A featured artist becomes routable simply by existing as its own artist bucket (keyed by its credited name). A durable artist uid (like albums' `AlbumUidRef`) is a possible later hardening if cross-source artist merging or rename-stability becomes a need; it is explicitly out of scope for v1. (If this proves wrong, it reshapes the artist-entity interning in Phase A.)

## Phasing

- **Phase A (core):** the artist-credit model + the shared multi-value section (TRACK_ARTISTS / ALBUM_ARTISTS / TRACK_GENRES), multi-value tag reading + split + exceptions + `feat.` + compilation flag, release-type classification, and the catalog/reader/multicatalog query API. Lands after `feat/artist-sort-names`.
- **Phase B (-ng):** the artist page (Discography buckets + Appears On), multi-artist track rows with per-entity links, the display-credit rendering, and the Album-Artists-only toggle. Includes the multi-genre membership UI (a track under all its genres) since the section is already there.
- **Phase C (polish):** Roon-style "With [Artist]" appearance-clustering (deterministic, explained threshold), alternate-edition collapsing refinements, any VA-bucket UX.

## Sequencing

No external gate: sort-names are already on main (the `feat/artist-sort-names` dependency was obsolete and is gone). Phase A builds directly on current main and composes with the existing sort-name handling (sort-names order the artist list; this spec adds the credit lists; both live around `owned.rs` / the interner / the format - extend them).

1. Phase A ships one core PR (format section + scan/extract + catalog/reader/multicatalog). Then a -ng pin bump.
2. Phase B ships one -ng PR (artist page UI + multi-genre membership UI). Phase C follows.

## Testing (TDD)

- Tag reading: native multi-value (repeated Vorbis `ARTIST`, ID3v2.4 lists) collected in order; single-string split on `feat.`/`;` only; `&`/`/` NOT split; split-exception honored ("AC/DC" stays one); `feat.` parsed from both artist field and title; compilation flag read across dialects.
- Credit model: a track "A feat. B" -> ordered credits [Main A, Featured B] with join phrase; display reassembles "A feat. B".
- Derivation: a collab album (album-artists A, B) appears in Discography(A) and Discography(B); a guest C (track-level only) gets it under Appears On(C) and NOT in C's Discography; composer-only credit excluded from Appears On; album does not fragment when per-track artists differ but album-artist+album match.
- Release-type: track-count/duration thresholds; VA flag -> Compilation.
- Round-trip: scan -> bake -> read back credits + genres; single-value fallback when the section is absent.
- -ng: artist page sections populate correctly; the Album-Artists-only toggle filters; multi-artist row links navigate per entity.

## Open questions (resolve at plan time)
- Reassembled vs verbatim `display_credit` (pick reassembly unless lossy).
- Exact section layout (within v9 as optional sections vs a version bump).
- How much role taxonomy to read from tags in v1 (minimum: Main/Featured/Performer + Composer/Producer-excluded) vs defer the richer roles.
