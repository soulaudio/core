# Spec 3 — Genre canonicalization + localization, Roon-style credits, artist entity IDs

Date: 2026-12-05. Follows the shipped multi-artist/genre program (Phases A/B/C, PRs
#537/#539/#540/#541/#542/#543). Driven by a real-library audit of E:/audio-library (5,683
tracks) that surfaced: a 75-genre mess (junk `Genre_071`, foreign dupes `ポップ`/`サウンドトラック`,
soundtrack sprawl), artist name-variant splits (Kumi Tanioka vs 谷岡久美), and a too-blunt
binary album-artists-only toggle. Three independent sub-projects, built in order.

Grounded in three web-research passes (genre taxonomies + i18n; artist entity identity across
Picard/Roon/Plex/Navidrome/Jellyfin/beets; Roon's credits/roles model + MusicBrainz).

---

## Sub-project 1 — Genres: canonicalize + localize (PRIORITY 1)

### Problem
B6 (multi-genre membership) surfaced the full tag genre spread: 75 distinct genres on the real
library, including junk (`Genre_071`, `Genre_042`, `Miscellaneous`, `Music`), foreign-language
duplicates (`ポップ`=Pop, `サウンドトラック`=Soundtrack, `Bandes originales de films`, `Divers`,
`Alternatif et Indé`, `Alternative en Indie`, `인디`), a broken split (`& Country`), and
soundtrack sprawl (`Films`, `Games`, `Film`, `Game`, `Score`, `Soundtrack`, `Film Soundtracks`,
`Game Soundtrack`, `Video Game Music`, `Anime Soundtrack`). Genres also always display in English.

### Licensing (settled by research)
Reusable in an Apache-2.0 product: **ID3v1 genre list** (public domain, already in the tag
stack), **MusicBrainz genre names + aliases** (CC0 core data, locale-tagged — the best seed for
both foreign-alias matching AND localization), and **Discogs genres/styles from the data dump**
(CC0). Do NOT embed: MusicBrainz genre *tags/associations* (CC-BY-NC-SA), Apple/Spotify/RYM
taxonomies (proprietary), the Deezer corpus (no code license). MusicBrainz genre aliases are in
the DB dump, not the JSON API — extract once offline to seed hand-authored tables; no runtime
dependency.

### Architecture (three layers; matches Apple Music's "stable id, localized name")
`raw tag string -> canonical KEY -> localized display string`
1. **Canonical key set** — small, curated, lowercase-ASCII stable keys (`rock`, `soundtrack`,
   `drum-and-bass`) + sentinels `__unknown__`, `__various__`. Already effectively present as
   `matching_key(canonical_display)` in core.
2. **Raw -> key matching** — the existing `matching_key` normalization (NFKC, casefold, drop
   punctuation, &->and) + an EXPANDED alias table adding: foreign-language variants (seeded from
   CC0 MB aliases), soundtrack-sprawl collapse, junk -> `__unknown__`, `Divers`/foreign-various ->
   `__various__`.
3. **Key -> localized display** — per-locale translation table in -ng's i18n (`genre.*`
   namespace, en/de/es/zh/cs/ja), hand-authored, seeded from CC0 MB aliases. Falls back to the
   English canonical, then to a title-cased key.

### Core changes (`soul-audio-import/genre_norm.rs`)
- Expand `ALIASES` with: soundtrack sprawl merges; a FOREIGN-alias section (katakana/French/
  Korean/Dutch terms -> canonical English); junk patterns -> drop. Keep the "only SAFE merges"
  discipline for ambiguous cases; soundtrack sprawl + obvious foreign translations are safe.
- Add junk detection: `Genre_\d+`, bare `Miscellaneous`/`Music`/`Other` -> `None` (Unknown bucket).
- NO `.soulidx` format change (rebaked each scan; `NORM_REV` bump so persisted bakes refresh).
- Keep the canonical ENGLISH display as the stored value; the KEY is `matching_key(display)`.

### -ng changes
- A `genre.<slug>` i18n namespace: slug = a stable key derived from the canonical English name
  (e.g. `Soundtrack`->`soundtrack`, `Hip-Hop`->`hipHop`, `Drum & Bass`->`drumAndBass`).
- `localize_genre(canonical_english: &str) -> String`: resolve slug -> `t!("genre.<slug>")` for
  the current locale; fall back to the input. Applied at every genre display site (genre tiles,
  genre hero, any genre label). Genre GROUPING still keys on the canonical English name (stable),
  so localization is pure presentation (no regroup, no rescan).
- A name->slug resolver: a small hand-authored map (canonical English -> slug) OR a deterministic
  slugify; prefer an explicit map so only curated genres localize and new tag genres pass through.

### Validation
Re-run the E:/audio-library audit: expect the 75 genres to collapse substantially (soundtrack
sprawl -> ~1-2 keys, foreign dupes folded, junk dropped). Confirm localized display switches with
the settings language. Guardrail tests lock do-not-merge pairs (as today) + the new foreign/junk
mappings.

---

## Sub-project 2 — Credits: Roon-style roles/view (PRIORITY 2)

### Model (Roon/MusicBrainz credit triple)
`credit = (artist, category, role_label)`. A **4-category layer** over the existing 6 role codes:
- **MainPerformer**: Main (1), Featured (2)
- **Performer**: Performer (3) [+ optional instrument/voice label later]
- **Production**: Remixer (4), Producer (6) [+ Engineer/Mixer/Arranger later]
- **Composer**: Composer (5) [+ Lyricist/Arranger later]

### Discography placement (category drives it — Roon's rule)
For each artist, classify each album by the STRONGEST category they hold on it:
1. **Main** — album-artist (MainPerformer at album level) -> Discography (today's toggle-ON).
2. **Appears On** — a MainPerformer/Performer credit on >=1 track but not the album artist.
3. **Credits-only** — ONLY Composer/Production credits -> a new collapsible "Credits" section on
   the artist page, kept OUT of the discography (Roon keeps composer/production out of Appearances).

### Replace the binary toggle with a 3-way selector
`album_artists_only: bool` -> a `Main / Performers / All credits` category filter:
- Main = MainPerformer only (== toggle ON).
- Performers = MainPerformer + Performer.
- All credits = + Composer + Production (== toggle OFF, but structured).
Migration: ON->Main, OFF->All. Persist as an enum (replaces the bool in config).

### First slice vs deferred
FIRST: the category layer + 3-way selector + credits-only "Credits" section, using the roles we
already parse (1-6). Move `album_artists_only` config/state to a `ArtistCreditView` enum; fold into
the salted artist fingerprint. DEFERRED (needs core ingest): TMCL/TIPL/`IPLS` + Vorbis
`PERFORMER "Name (instrument)"` parsing into Performer+label, Engineer/Mixer/Arranger/Lyricist
roles, and a per-album grouped Credits panel on the ALBUM page. "With [Artist]" clustering stays
deferred (opaque even in Roon).

---

## Sub-project 3 — Artist entity IDs (PRIORITY 3, biggest)

### Layered entity key (first rule that yields a value), per artist slot
Resolve album-artist and track-artist entities SEPARATELY (feat. never forks the album entity):
1. **Embedded MBID** — `musicbrainz_albumartistid` (album slot) / `musicbrainz_artistid` (track
   slot); multi-value, paired positionally with `ARTISTS` names.
2. **Normalized sort-name key** — `normalize(ALBUMARTISTSORT|ARTISTSORT)` = NFC, casefold, trim,
   collapse ws, strip leading article. (Merges "The Beatles"/"Beatles"; merges CJK romaji/kanji
   IFF both carry a consistent Latin sort name.)
3. **NFKC-casefold name key** — of `ALBUMARTIST|ARTIST` (+ article strip).
4. **Raw display string** — last resort.
Namespace the key by the rule that fired (`mbid:`/`sort:`/`name:`) so a rescan that upgrades a
file to MBID is a tracked migration, never an accidental split.

### Identity + display
- Entity = stable key + a set of observed name aliases + a sort name. Pick the DISPLAY name by
  precedence (user locale pref later -> most-frequent form -> the MBID-supplying file), not scan
  order. Search/index on every alias + the NFKC key.
- Cross-script (romaji/kanji) with no MBID/sort: do NOT auto-merge; surface as a user-confirmed
  "possible duplicate" (optional ICU Any-Latin hint) persisted as an alias.

### Changes
- Core: read the MBID + sort tags (tag seam); emit a new OPTIONAL `.soulidx` section mapping each
  artist to its entity key + aliases (present-iff-any, like the Phase A sections, but this changes
  what "artist identity" means -> FORMAT bump + rescan). Project the entity key to the catalog API.
- -ng: `group_artists` keys on the entity key (not the display string); display-name precedence;
  alias-aware search. The genre/artist memos already exist; swap the grouping key.

### Prevalence note
~48% of real-world files carry an MBID; Picard-tagged files always do. MBID-first is excellent
when present; the sort-name + name fallback is mandatory and carries the rest.

---

## Build order + repos
1. **Genres** — core PR (genre_norm expansion + NORM_REV bump) -> -ng bump PR + -ng localization PR.
2. **Credits** — -ng PR (category layer + 3-way selector + Credits section; existing roles). Core
   ingest of extra roles + album credits panel = later.
3. **Entity IDs** — core PR (tag seam + `.soulidx` entity section + catalog API) -> -ng bump +
   grouping-by-entity PR. Biggest; real format change + rescan.

Each sub-project validates against E:/audio-library via a transient `#[ignore]` audit (reverted
after), the pattern used throughout the program.
