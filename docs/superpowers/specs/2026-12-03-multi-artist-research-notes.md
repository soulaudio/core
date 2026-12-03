# Multi-artist tagging / routing - research notes (for Spec 2)

Reference notes captured while designing the indexing improvements program. Spec 2 (the shared multi-value pipeline) will turn these into a design. Not a spec itself.

## Core recommendation (the shape to build)

Every serious player converges on one pattern: **store two things per credit - a raw display string and a parsed navigable artist list.** Resolve navigation from the list; render the string for humans.

1. Read native multi-value tags first; split strings only as a fallback.
2. Group albums by `ALBUM` + `ALBUMARTIST`, never by track `ARTIST`.
3. Derive "Appears On" (album-artist differs), do not require a role tag.
4. `feat.` is a two-field problem: look in BOTH artist and title.
5. Keep a primary-vs-featured distinction, sourced from album-artist (primary) vs the remainder of the credit (guests).

## Separators - safe vs opt-in

Golden rule: prefer the file's native multi-value representation; only string-split when forced.
- Vorbis (FLAC/Ogg): multiple separate `ARTIST=` fields is the official Xiph standard. Never split.
- ID3v2.4: NUL-separated (0x00) multi-value text frames (incl. TPE1). Structural, safe.
- ID3v2.3: no multi-value; legacy convention is `/` (dangerous).
- MP4 (`©ART`/`aART`): treat as effectively single-value on read (iTunes/foobar2000/Mp3tag read only the first).

Split-by-default (all SPACE-PADDED, which is itself the AC/DC defense):
- `;` (semicolon) - de-facto cross-tool convention (foobar2000, MusicBee, Picard).
- ` / ` (space-slash-space) - space padding protects `AC/DC`; MusicBrainz split-release join.
- ` feat. `, ` ft. `, ` feat `, ` ft ` - featured-artist joins.

Opt-in only (shatter real band names): bare `/` (AC/DC), `&` / ` and ` (Simon & Garfunkel, Earth, Wind & Fire, Hootie & the Blowfish), `,` (Tyler, the Creator). Avoid `\` (Mp3tag internal visual marker, not written to file).

Ship a whitelist/exceptions mechanism for opt-in separators. Best public reference: Navidrome `Scanner.ArtistSplitExceptions` (case-insensitive, longest-match-wins, word-boundary-safe). Navidrome default split list to copy: `[" / ", " feat. ", " feat ", " ft. ", " ft ", "; "]`.

## feat. detection - rules + where to look

Look in BOTH artist and title. The two dominant ecosystems store it in opposite places:
- Apple/iTunes mandates `feat.` in the TITLE, lowercase, in parens: `Title (feat. X)`.
- MusicBrainz mandates `feat.` in the ARTIST CREDIT, never the title.

Use TWO token sets chosen by field (a real filed-and-fixed beets bug - "Live and Let Go" was wrongly flagged because "and" matched a title):
- Strict (titles): `feat`, `feat.`, `ft`, `ft.`, `featuring`.
- Permissive (artist field only): strict set + `with`, `vs`, `and`, `con`, `&`.

Rules: case-insensitive; anchor on whitespace/brackets (lookarounds, never substring - so `feat` != inside "feature"); handle both bare `X feat. Y` and bracketed `(feat. Y)`/`[feat. Y]`; be idempotent; treat `with`/`&` as low-confidence (gate behind a known-artist allowlist). Reference regexes: beets two-mode `feat_tokens` (beets/plugins.py), Mp3tag DetlevD normalizer `(?i)(\s)f(?:ea)?t(?:(?:\.?|\s)|uring)(?=\s)`.

For a PLAYER (not a tagger): parse the featured artist into the navigable list, keep the original string for display, do NOT rewrite files.

## "Appears On" - derive from album-artist, not a role tag

An album appears under an artist's Appears On / Appearances when that artist is a track/performer credit on an album whose album-artist (primary) is someone else (or Various Artists). Main discography = albums where they are the album-artist.
- Roon (staff-sourced, gold standard): Main = album-level Primary Artist; Appearances = performance credit where not primary (composer/production credits do NOT count); clusters "With [Group]" sub-sections.
- Navidrome: `Subsonic.ArtistParticipations`. Symfonium / MusicBee: same album-artist-vs-track-artist derivation.
- Plex is the cautionary counter-example: indexes only album-artist, no "appears on"; users dislike it.

## Store primary vs featured? Yes

Primary = album-artist / head of the artist credit. Featured/guest = the remainder (after the `feat.`/`&` join, or track-artists differing from the album-artist). Cleanest model is MusicBrainz's artist credit: an ordered list of `(artist_entity, credited_name, join_phrase)` tuples; position 0 is primary; the join phrase marks where guests begin. MB emits a joined `ARTIST` plus a multi-value `ARTISTS`. Players that model it: Roon (Primary vs Performer), MusicBee (Artist/Performer/Guest/Remixer roles), Lidarr (`{Album Guests}`).

## Display-credit vs navigable-list - the core idiom

Store the raw credit string for display; store the parsed/multi-value list for navigation. Decoupled.
- Symfonium "Artist tag as display artist": display has zero effect on how multiple artists are handled, user just sees their original delimiters.
- Navidrome: shows singular `ARTIST` verbatim when present but navigates by the plural list; else joins with ` • ` (`Scanner.ArtistJoiner`).
- MusicBee "Display" artist value; foobar2000 `%artist%` joins vs `%<artist>%` iterates; MusicBrainz Artist entity (stable MBID) vs "as credited" name.

Implementation: `display_credit: String` (verbatim or join of credited-names + join-phrases) + `artists: Vec<ArtistRef>` (ids for routing).

## Various Artists / compilations

- VA bucket: when track artists differ across an album, set `ALBUMARTIST = "Various Artists"` while each track keeps its real `ARTIST`, so the album groups as one.
- Compilation flag = grouping signal (value `1`): MP4 `cpil`, ID3 `TCMP`, Vorbis `COMPILATION`/`ITUNESCOMPILATION`, ASF `WM/IsCompilation`. Means "Various Artists album", NOT merely "tracks have different artists" (a one-`feat.` duet should not be flagged).
- Group on `ALBUM` + `ALBUMARTIST` (="Various Artists"); `compilation=1` as additional signal. Kodi nuance: a present album-artist can suppress the flag, so group primarily on album-artist.
- Split releases != compilations: two headliners sharing one release of new material = collaboration, credited `Artist 1 / Artist 2`, kept as real album-artists.
- Offer an "include compilation artists" option so the VA bucket does not fully hide the real performers.

## -ng-specific implications (from the current-state map)

- Today an artist is identified purely by display-name string end-to-end (routing `open_artist: Option<String>`, grouping key, artwork `ArtworkTarget::Artist(name)`). No stable artist id. A featured artist becomes routable simply by existing as its own `group_artists` bucket - so multi-artist indexing that surfaces every track-artist (primary + featured) as its own entity is enough; a new stable artist id is NOT required for v1.
- `TrackView.artist` is a single `Option<Arc<str>>`; `track_row` renders it as one cell. Multi-artist needs a plural field + per-artist chips/links.
- The app already groups by track-artist (not album-artist) and builds discography from an artist's own tracks, so a crude unlabeled "appears on" already happens - Spec 2 formalizes and labels it (Albums vs Appears On) and fixes album grouping to album-artist.
- Core already stores album-artist distinctly from track-artist, and artists carry a sort-name slot. No reverse artist->tracks table exists; grouping is implicit via the frozen ORDERS axes.

## Key sources

Standards: xiph.org/vorbis/doc/v-comment.html ; id3.org/id3v2.4.0-frames ; picard-docs id3 compatibility.
MusicBrainz model: musicbrainz.org/doc/Artist_Credit ; /doc/Style/Artist_Credits ; picard-docs tags_basic.
feat. parsing: beets/plugins.py ; beets ftintitle plugin ; beets issue 5441 ; Apple Music Style Guide.
Player routing: navidrome.org/docs/usage/library/tagging ; /configuration/custom-tags ; Roon artist-page thread 29980 ; Lidarr naming guide ; Symfonium "display artist as is" 5407.
VA/compilations: picard-docs tag_mapping ; docs.mp3tag.de/mapping ; musicbrainz.org/doc/Release_Group/Type.
