# Genre Normalization - Design

**Status:** approved design, pending implementation plan
**Scope:** soul-audio-core only (`soul-audio-import`). No `.soulidx` format change. No -ng UI change.
**Part of:** the indexing/scanning improvements program. This is Spec 1 of 2; Spec 2 (the shared multi-value pipeline covering multi-genre membership and multi-artist routing) is previewed at the end and specified separately.

## Goal

During indexing, collapse genre spelling, punctuation, and case variants to a single canonical genre entity with a clean display name, so the Genres page shows each genre once ("Hip-Hop", not "Hip-Hop" + "Hip Hop" + "hiphop"). Deterministic rules plus a small hand-curated alias table. No fuzzy / edit-distance matching.

## Guiding principle (non-negotiable)

**We normalize for display, grouping, and dedup only. We never rewrite the user's on-disk `GENRE` tag.** The strongest signal from audiophile communities (Roon forums, Hydrogenaudio, Steve Hoffman, r/audiophile) is that users resent players that override their tags. soul-player only ever touches its own index (`.soulidx`), which is rebaked from the files on every scan, so the user's files are untouched by construction. This spec keeps that guarantee.

## Non-goals

- **No multi-genre membership.** A track tagged `Rock; Pop` appearing under both Rock and Pop requires a new per-track id-list section in the format. That machinery is shared with multi-artist and is built once in Spec 2. This spec keeps one genre id per track.
- **No fuzzy matching.** Edit-distance / token-similarity auto-merge (e.g. Electronic vs Electronica) is deliberately excluded; it produces wrong merges. Only deterministic rules + an explicit alias table.
- **No tag write-back.** See the guiding principle.
- **No genre hierarchy / rollup facet.** A coarse "primary genre" rollup (e.g. the Discogs top-15) is a possible future facet, out of scope here.

## Background: current state (verified)

- Genre identity is exact-string dedup. `Interner::genre` (`crates/soul-audio-import/src/lib.rs:314-322`) keys a `HashMap<String, u32>` on the raw string and stores that same string as the display name in `genres[id]`. So "Rock" and "rock" become two distinct genre entities.
- The only pre-processing is in `extract_raw` (`crates/soul-audio-import/src/lib.rs:585-592`): `tags.genre` is trimmed, and blank/absent collapses to the literal bucket `"Unknown Genre"`.
- Sort order (collation) case-folds and strips articles, but only for ORDERING, never for identity (`crates/soul-audio-index/src/collation.rs`). Two spellings sort adjacently but remain separate entities.
- The baked format stores one `GenreId` per track; `genre_count` and the `GENRES` section are rebaked each scan. Nothing here changes the format: fewer, cleaner genre entities flow through the identical layout.
- The -ng app derives its Genres page by folding the flat track list on the genre string (`app/src/views/genres.rs`). Because core will now emit already-deduped clean strings, the duplicate tiles disappear with no UI change.

## Architecture

All changes are core-side and land in a new focused module `crates/soul-audio-import/src/genre_norm.rs`. The one structural idea: **separate the matching key (drives dedup) from the display form (shown to the user)**. Today they are the same string; this module introduces the split, and `Interner::genre` is rewired to use it.

### Module interface (`genre_norm.rs`)

```rust
/// A resolved genre: the `key` drives dedup (identity), `display` is shown in the UI.
pub struct GenreName {
    pub key: String,
    pub display: String,
}

/// Build the canonical matching key for a single raw genre string.
/// Returns None for blank/whitespace-only input.
/// Pure, deterministic, allocation-light (reuses one scratch String internally is fine).
pub fn matching_key(raw: &str) -> Option<String>;

/// Resolve a single raw genre string to its (key, display).
/// - key   = matching_key(alias_display) if the key is aliased, else matching_key(raw)
/// - display = the curated alias display if aliased, else the trimmed original (user's casing)
/// Returns None for blank/whitespace-only input.
pub fn canonicalize(raw: &str) -> Option<GenreName>;
```

### The matching-key algorithm (precise, applied in order)

Operates on a single genre string (no splitting - splitting is Spec 2).

1. Trim leading/trailing whitespace. If empty, return `None`.
2. Unicode-lowercase (`str::to_lowercase`).
3. Fold diacritics: NFD-decompose, drop combining marks (Unicode category Mn), recompose. `reggaetón` -> `reggaeton`, `nümetal` -> `numetal`. (Dependency: `unicode-normalization`; `soul-audio-import` is `std`, so this is acceptable. A minimal hand-rolled Latin-1 fold is an allowed alternative if we want zero new deps - decide at plan time.)
4. Remove apostrophes and quote marks: `'` `'` `` ` `` `´` `"` -> removed. `rock 'n' roll` -> `rock n roll`.
5. Remove periods: `e.d.m.` -> `edm`.
6. Replace any run of `[whitespace, '-', '_']` with a single space. `Hip-Hop` -> `hip hop`, `post_rock` -> `post rock`.
7. Replace `&` with ` and ` (spaced).
8. Collapse repeated spaces to one; trim. Return `Some(key)`.

Note: `/` and `,` are intentionally NOT normalized or split here. They are left verbatim in the key (so "Funk / Soul" stays one entity), and the split-sensitive handling of `/` belongs to Spec 2.

### The alias table

A hand-authored `const` table in `genre_norm.rs`. We author it ourselves (the normalization *patterns* are uncopyrightable facts; the open-source references we studied are MIT-licensed beets and GPL/CC-BY-NC-SA MusicBrainz, so we take inspiration, not data). This gives zero runtime and zero licensing dependency, consistent with the project's MusicBrainz-enrichment licensing stance.

Representation: for each canonical display, the set of EXTRA variant keys that the matching-key rules do not already unify. (Variants that already reduce to `matching_key(display)` need not be listed; they fold in automatically.)

```rust
// (canonical display, &[extra variant keys that fold into it])
static ALIASES: &[(&str, &[&str])] = &[
    ("Hip-Hop",            &["hiphop"]),                                  // key "hip hop"
    ("R&B",                &["rnb", "r n b", "rhythm and blues"]),         // key "r and b"
    ("Drum & Bass",        &["dnb", "d n b", "drum n bass", "drumnbass"]), // key "drum and bass"
    ("Rock & Roll",        &["rock n roll", "rocknroll"]),                 // key "rock and roll"
    ("Synth-pop",          &["synthpop"]),
    ("Alternative Rock",   &["alt rock", "altrock"]),
    ("Progressive Rock",   &["prog rock"]),
    ("Post-Rock",          &["postrock"]),
    ("Post-Punk",          &["postpunk"]),
    ("Pop Punk",           &["poppunk"]),
    ("Trip-Hop",           &["triphop"]),
    ("Lo-Fi",              &["lofi"]),
    ("Nu Metal",           &["numetal"]),
    ("Metalcore",          &["metal core"]),
    ("Death Metal",        &["deathmetal"]),
    ("Black Metal",        &["blackmetal"]),
    ("Heavy Metal",        &["heavymetal"]),
    ("Hard Rock",          &["hardrock"]),
    ("Classic Rock",       &["classicrock"]),
    ("Folk Rock",          &["folkrock"]),
    ("Indie Rock",         &["indierock"]),
    ("Indie Pop",          &["indiepop"]),
    ("Math Rock",          &["mathrock"]),
    ("Ska Punk",           &["skapunk"]),
    ("New Wave",           &["newwave"]),
    ("Darkwave",           &["dark wave"]),
    ("Shoegaze",           &["shoe gaze"]),
    ("J-Pop",              &["jpop"]),
    ("K-Pop",              &["kpop"]),
    ("Psytrance",          &["psy trance"]),
    ("Downtempo",          &["down tempo"]),
    ("Drumfunk",           &["drum funk"]),
    ("Singer-Songwriter",  &["singersongwriter"]),
    ("A Cappella",         &["acappella", "a capella", "acapella"]),
    ("Reggaeton",          &[]),   // display-casing only (diacritic fold covers "Reggaetón")
    ("Soundtrack",         &["ost", "original soundtrack", "original score"]),
    ("World",              &["world music", "worldmusic"]),
    ("EDM",                &[]),   // abbreviation: force uppercase display
    ("IDM",                &[]),
    ("EBM",                &[]),
];
```

At module init (a `once_cell`/`LazyLock` map, or a build-time perfect-hash), flatten `ALIASES` into `variant_key -> canonical_display`, inserting for each entry both every listed extra variant key AND `matching_key(display)` itself. A debug-assert / unit test guarantees the flattened map is collision-free (no variant key maps to two displays).

### Display rules

- Aliased genre: use the curated display verbatim (abbreviations stay uppercase: EDM, IDM, EBM; proper casing like "Hip-Hop").
- Non-aliased genre: use the trimmed original string, preserving the user's casing. When several casings share one key, the display is the first one seen, exactly as the existing interner already resolves it; this change does not alter bake determinism relative to today.
- Because `canonicalize` returns the alias display regardless of which variant/casing was the input, an aliased genre's display is independent of scan order (deterministic).

### Interner integration

Rewire `Interner::genre` (`crates/soul-audio-import/src/lib.rs:314-322`) to dedup on the matching key and store the chosen display:

```rust
fn genre(&mut self, raw: &str) -> u32 {
    // extract_raw guarantees non-blank here (blank already became "Unknown Genre"),
    // but canonicalize is defensive and returns None on blank.
    let GenreName { key, display } = match genre_norm::canonicalize(raw) {
        Some(g) => g,
        None => GenreName { key: "unknown genre".into(), display: "Unknown Genre".into() },
    };
    if let Some(&id) = self.genre_ids.get(&key) {
        return id;
    }
    let id = self.genres.len() as u32;
    self.genres.push(display);
    self.genre_ids.insert(key, id);
    id
}
```

`extract_raw` (lines 585-592) is unchanged in behavior: it still trims and substitutes `"Unknown Genre"` for blank, then passes the string to `interner.genre(...)`. (A literal file tag `genre = "Unknown Genre"` folds into the same bucket, which is correct.)

### ID3v1 numeric genre decode (small bonus, in scope)

Legacy files may store a bare numeric genre or a parenthesized code (`17`, `(17)` -> "Rock"), per the ID3v1 0-79 standard plus the Winamp 80-191 extensions (the canonical 0-191 table is a free de-facto spec, no license concern). At plan time, first verify whether the underlying tag library (`soul-audio-tags` / lofty-style reader) already decodes these. If it does, this item is a no-op and is dropped. If it does not, add a small `const` 0-191 table and decode a leading `(N)` or bare-`N` genre string in `extract_raw` BEFORE normalization. This is self-contained and purely genre-normalization.

## Data flow

file genre tag -> `extract_raw` (trim, blank -> "Unknown Genre", optional ID3v1 numeric decode) -> `Interner::genre(raw)` -> `genre_norm::canonicalize`: matching key -> alias map -> (identity key, display) -> dedup on identity key, store display -> baked into the `GENRES` section unchanged -> `IndexReader::genre_name` returns the display -> -ng folds by display (already unique).

## Error handling / edge cases

- Blank / whitespace-only / absent genre -> "Unknown Genre" bucket (unchanged).
- Non-ASCII genres (e.g. "Música Popular") -> lowercased + diacritic-folded for the key; display keeps the original casing since it is not aliased. Correct and untouched.
- The `u16` genre-id cap in the track row (65 535 genres) is only relieved by this change (normalization reduces entity count); no new risk.
- Alias table collision -> caught by a unit test at build/test time, not at runtime.

## Testing (TDD)

Pure-function tests on `genre_norm` (the bulk of the value):

- **Merges (same key):** `Hip-Hop` / `Hip Hop` / `hiphop` / `HIP HOP` -> key equal, display "Hip-Hop". `Rock & Roll` / `Rock and Roll` / `rock n roll` / `Rock 'n' Roll` -> "Rock & Roll". `DnB` / `Drum & Bass` / `drum and bass` / `drum n bass` -> "Drum & Bass". `R&B` / `RnB` / `Rhythm and Blues` -> "R&B". `reggaetón` / `Reggaeton` -> "Reggaeton". `edm` / `E.D.M.` -> "EDM".
- **DO-NOT-merge guardrail (different keys, locked in):** Electronic vs Electronica vs Electro; Rap vs Hip-Hop; Metal vs Heavy Metal; Soul vs R&B; Afrobeat vs Afrobeats; Dub vs Dubstep; Trance vs Psytrance; Techno vs Tech House; House vs Deep House; Punk vs Post-Punk vs Pop Punk vs Hardcore; Indie vs Indie Rock vs Indie Pop; Folk vs Folk Rock; Classical vs Classic Rock; Alternative vs Alternative Rock. Each asserts the keys differ, so a future bad alias that collapses them fails the test.
- **Blank / casing:** `""`, `"   "` -> None; non-aliased `"Vaporwave"` -> display preserves input casing.
- **Table integrity:** flattened alias map is collision-free; every canonical display's own key maps to itself.

Interner + bake tests:

- Feed a variant-heavy `RawTrack` stream through `build_catalog` and assert the baked `genre_count` and the set of genre display names match expectation (e.g. 3 variant spellings of hip-hop -> 1 genre "Hip-Hop").
- A scan -> bake -> read round-trip (import or soul-audio-library) over a small fixture / synth set with variant genres: read back `genre_name`s and assert dedup + display.

-ng: existing genre tests (`app/src/views/genres.rs`, `app/src/tests.rs`) must stay green unchanged. Optionally add one asserting `group_genres` over already-deduped core input yields the expected single bucket.

## Rollout / compatibility

`.soulidx` v9 is unchanged. Genres are rebaked every scan, so the normalization takes effect on the next scan with no migration. The no-change fast path (prior baked bytes reused when nothing changed) is unaffected: the first scan after this ships will differ (genre set changed) and rebake once, then stabilize.

## Spec 2 preview (separate spec, not this one)

Spec 2 is the shared "multi-value" pipeline. One new optional per-track id-list section in `.soulidx` powers both:

- **Multi-genre membership:** a track under multiple genres. Read native multi-value genre fields first; when splitting a single string, split on `;` primarily (space-padded ` / ` is safe-ish, bare `/`, `,`, `&` are not - real genre names contain them).
- **Multi-artist + "Appears On" routing:** read native multi-value `ARTIST`/`ARTISTS` and ID3v2.4 NUL-lists first; split single strings only on ` feat. ` / ` ft. ` / ` featuring ` and `;` (never `&` or bare `/` - protects "AC/DC", "Simon & Garfunkel"). Keep a verbatim display-credit string plus a navigable ordered artist list (position 0 = primary, remainder after the join = featured). Derive an artist's "Appears On" section as albums where they are a track credit but not the album-artist (Roon/Navidrome model); group albums strictly by album-artist, never track-artist. Various-Artists / `TCMP` compilation handling folds in here.

The detailed multi-artist research (sources, separator safety table, `feat.` detection rules, player comparisons) is captured in the companion notes file dated the same day for when Spec 2 is designed.
