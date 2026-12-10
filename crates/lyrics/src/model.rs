//! The parsed-lyrics model: an ordered list of lines, each optionally timed, with
//! optional word timing for Enhanced-LRC. Plain lyrics are lines with `time_ms: None`.

/// What timing a `Lyrics` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricsKind {
    /// No timestamps (a `.txt`, or an untimed `.lrc`/embedded block).
    Plain,
    /// Line-level timestamps (`[mm:ss.xx]`).
    LineSynced,
    /// Word-level timestamps (`<mm:ss.xx>`, Enhanced-LRC / A2).
    WordSynced,
}

/// A single lyric line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    /// Start time in milliseconds, or `None` for a plain/untimed line.
    pub time_ms: Option<u32>,
    /// The line's display text (for Enhanced-LRC, the word texts concatenated).
    pub text: String,
    /// Word timing for Enhanced-LRC lines; `None` otherwise.
    pub words: Option<Vec<LyricWord>>,
}

/// A word with its start time (Enhanced-LRC).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricWord {
    /// Start time of this word in milliseconds.
    pub time_ms: u32,
    /// The word's text (the span up to the next word stamp).
    pub text: String,
}

/// LRC metadata tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LyricsMeta {
    /// The `[ti:]` title tag, if present.
    pub title: Option<String>,
    /// The `[ar:]` artist tag, if present.
    pub artist: Option<String>,
    /// The `[al:]` album tag, if present.
    pub album: Option<String>,
}

/// A parsed set of lyrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lyrics {
    /// Lines sorted by `time_ms` (ties stable); plain lyrics keep source order.
    pub lines: Vec<LyricLine>,
    /// Whether these lyrics are plain, line-synced, or word-synced.
    pub kind: LyricsKind,
    /// The `[offset:+/-ms]` tag (milliseconds). Consumers apply it to `time_ms`;
    /// the stored line times stay raw so parsing is inspectable/testable.
    pub offset_ms: i32,
    /// The parsed LRC metadata tags (`[ti:]/[ar:]/[al:]`).
    pub meta: LyricsMeta,
}

impl Lyrics {
    /// Whether the lyrics carry timestamps (line- or word-synced, not plain).
    pub fn is_synced(&self) -> bool {
        matches!(self.kind, LyricsKind::LineSynced | LyricsKind::WordSynced)
    }

    /// The index of the active line at `pos_ms`: the last line whose `time_ms`
    /// is at or before `pos_ms`. `None` before the first timestamp or when plain.
    pub fn active_index(&self, pos_ms: u32) -> Option<usize> {
        if !self.is_synced() {
            return None;
        }
        let mut active = None;
        for (i, line) in self.lines.iter().enumerate() {
            match line.time_ms {
                Some(t) if t <= pos_ms => active = Some(i),
                Some(_) => break,
                None => {}
            }
        }
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synced(times: &[u32]) -> Lyrics {
        Lyrics {
            lines: times
                .iter()
                .map(|&t| LyricLine {
                    time_ms: Some(t),
                    text: format!("line {t}"),
                    words: None,
                })
                .collect(),
            kind: LyricsKind::LineSynced,
            offset_ms: 0,
            meta: LyricsMeta::default(),
        }
    }

    #[test]
    fn active_index_picks_the_last_line_at_or_before_pos() {
        let l = synced(&[0, 1000, 2000]);
        assert_eq!(l.active_index(0), Some(0));
        assert_eq!(l.active_index(999), Some(0));
        assert_eq!(l.active_index(1000), Some(1));
        assert_eq!(l.active_index(2500), Some(2));
    }

    #[test]
    fn active_index_is_none_before_first_stamp_and_when_plain() {
        let mut l = synced(&[500, 1000]);
        assert_eq!(l.active_index(0), None, "before the first stamp");
        l.kind = LyricsKind::Plain;
        assert_eq!(
            l.active_index(2000),
            None,
            "plain lyrics have no active line"
        );
    }
}
