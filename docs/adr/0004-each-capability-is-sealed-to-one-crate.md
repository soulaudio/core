# ADR 0004: Each capability is sealed to one sanctioned crate

- **Status:** Accepted
- **Date:** 2026-12-07
- **Deciders:** project maintainer
- **Enforced by:** `raw_reader_construction_is_sealed_to_the_sanctioned_crates` (`crates/architecture-tests/tests/sealed_reader.rs`); `image_decode_is_sealed_to_the_media_crates` and `cover_selection_ranking_is_sealed_to_soul_audio_tags_and_its_callers` (`crates/architecture-tests/tests/sealed_media.rs`); `lrc_and_sylt_parsing_is_sealed_to_soul_audio_lyrics` (`crates/architecture-tests/tests/sealed_lyrics.rs`).

## Context

Several capabilities must have exactly one implementation so the whole workspace
shares one behaviour and one set of invariants. ARCHITECTURE.md §2.13 names the
two consumer entry points (catalog **data** through `Library` / `Repository`,
visual **media** through `MediaStore`); the same "one sanctioned implementation"
logic applies to the low-level primitives those facades are built on.

The threat is a symbol-level bypass that the dependency-edge tests (ADR 0001,
ADR 0002) cannot see: a crate that legitimately depends on, say,
`soul-audio-repository` could still call a re-exported `IndexReader::new`
directly, or a crate could reach for `image::load_from_memory` or an LRC parser
of its own. Dependency direction is right, but the capability leaked.

## Decision

Three capabilities are **sealed** to their sanctioned crate(s), enforced by
source-walking tests over production code (test code is stripped first):

1. **Raw `.soulidx` reader construction** (`IndexReader::new` / `CachedSource::
   new`) is sealed to the repository / library / index crates. This closes the
   re-export escape hatch the dependency-edge tests cannot catch.
2. **Image decoding** (`image::load_from_memory` / `image::ImageReader`,
   `jxl::api::JxlDecoder`) is sealed to `soul-audio-media` / `soul-audio-artbake`,
   and **cover-selection ranking** (`COVER_STEMS`) to `soul-audio-tags` and its
   two sanctioned callers. This is the media half of ARCHITECTURE.md §2.13.
3. **LRC / SYLT lyric timestamp parsing** is sealed to `soul-audio-lyrics`.

## Consequences

**Positive**

- One decoder, one reader seam, one lyrics parser, one cover-ranking rule: the
  whole workspace shares the behaviour and its invariants, and a second
  implementation is a loud test failure naming this ADR.
- Catches the symbol-level bypass that pure dependency-graph tests miss.

**Negative and trade-offs**

- The seals are name-based source walks: a brand-new way to decode an image or
  read the index would need adding to the sealed set. Review remains the backstop
  for a newly-invented primitive; the tests guard the known ones and their
  allowlists.

## Alternatives considered

- **Dependency-edge tests only.** Rejected: they permit a sealed symbol to be
  reached through a legitimate dependency's re-export; the source-walk closes
  that gap.
- **One giant "god" crate per capability with `pub(crate)` everything.**
  Rejected: the crates are split by tier and reuse; sealing by test keeps the
  split while still guaranteeing one caller surface.
