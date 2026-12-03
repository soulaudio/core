//! Build `Lyrics` from embedded tag payloads: a text block (Vorbis `LYRICS` /
//! ID3 `USLT` / MP4 `©lyr`, which may itself be LRC), or ID3 `SYLT` timed pairs.

use crate::lrc::parse_lrc;
use crate::model::{LyricLine, Lyrics, LyricsKind, LyricsMeta};

/// Build [`Lyrics`] from an embedded text block (Vorbis `LYRICS` / ID3 `USLT` /
/// MP4 `©lyr`). The block may itself be LRC, so it is parsed with [`parse_lrc`],
/// degrading to plain lyrics when it carries no timestamps.
pub fn from_embedded_text(text: &str) -> Lyrics {
    parse_lrc(text)
}

/// Build line-synced [`Lyrics`] from ID3 `SYLT` `(time_ms, text)` pairs. The
/// pairs are sorted by time; an empty input yields `Plain` lyrics.
pub fn from_sylt_pairs(mut pairs: Vec<(u32, String)>) -> Lyrics {
    pairs.sort_by_key(|(t, _)| *t);
    let lines = pairs
        .into_iter()
        .map(|(t, text)| LyricLine {
            time_ms: Some(t),
            text,
            words: None,
        })
        .collect::<Vec<_>>();
    let kind = if lines.is_empty() {
        LyricsKind::Plain
    } else {
        LyricsKind::LineSynced
    };
    Lyrics {
        lines,
        kind,
        offset_ms: 0,
        meta: LyricsMeta::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_lrc_text_parses_as_synced() {
        let l = from_embedded_text("[00:01.00]Hi\n[00:02.00]Bye\n");
        assert_eq!(l.kind, LyricsKind::LineSynced);
        assert_eq!(l.lines.len(), 2);
    }

    #[test]
    fn embedded_plain_text_is_plain() {
        let l = from_embedded_text("no stamps here\nsecond line\n");
        assert_eq!(l.kind, LyricsKind::Plain);
        assert_eq!(l.lines.len(), 2);
    }

    #[test]
    fn sylt_pairs_become_line_synced_sorted() {
        let l = from_sylt_pairs(vec![(2000, "b".into()), (1000, "a".into())]);
        assert_eq!(l.kind, LyricsKind::LineSynced);
        assert_eq!(
            l.lines[0],
            LyricLine {
                time_ms: Some(1000),
                text: "a".into(),
                words: None
            }
        );
        assert_eq!(l.lines[1].time_ms, Some(2000));
    }
}
