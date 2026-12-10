//! Plain (untimed) lyrics: one `LyricLine { time_ms: None }` per non-empty source line.

use crate::model::{LyricLine, Lyrics, LyricsKind, LyricsMeta};

/// Parse plain (untimed) lyric text into a [`Lyrics`] with one `Plain` line per
/// non-empty source line. Trailing whitespace is trimmed and blank lines dropped.
pub fn parse_plain(text: &str) -> Lyrics {
    let lines = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .map(|l| LyricLine {
            time_ms: None,
            text: l.to_owned(),
            words: None,
        })
        .collect();
    Lyrics {
        lines,
        kind: LyricsKind::Plain,
        offset_ms: 0,
        meta: LyricsMeta::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_keeps_order_and_drops_blank_lines() {
        let l = parse_plain("a\n\n b \nc\n");
        assert_eq!(l.kind, LyricsKind::Plain);
        assert_eq!(
            l.lines.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(),
            ["a", " b", "c"]
        );
        assert!(l.lines.iter().all(|x| x.time_ms.is_none()));
    }
}
