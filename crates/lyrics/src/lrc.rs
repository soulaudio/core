//! LRC parsing: simple `[mm:ss.xx]` line stamps, Enhanced-LRC `<mm:ss.xx>` word
//! stamps, `[ti:]/[ar:]/[al:]/[offset:]` metadata, and multiple stamps per line.
//! `parse_lrc_timestamp` is the SEALED timestamp parser (see architecture-tests).

use crate::model::{LyricLine, LyricWord, Lyrics, LyricsKind, LyricsMeta};
use crate::plain::parse_plain;

/// Parse LRC text into a timed-line [`Lyrics`].
///
/// Each source line may start with one or more `[..]` tags. A tag is a line
/// timestamp (`[mm:ss.xx]`), a metadata tag (`[ti:]/[ar:]/[al:]/[by:]/[offset:]/
/// [length:]`), or malformed. Several leading timestamps expand to one line each,
/// sharing the remaining text. The line body may carry Enhanced-LRC `<mm:ss.xx>`
/// word stamps. When no line carries a timestamp, degrades to plain lyrics.
pub fn parse_lrc(text: &str) -> Lyrics {
    let mut meta = LyricsMeta::default();
    let mut offset_ms: i32 = 0;
    let mut lines: Vec<LyricLine> = Vec::new();
    let mut any_word_synced = false;

    for raw_line in text.lines() {
        let mut rest = raw_line;
        let mut times: Vec<u32> = Vec::new();

        // Collect the leading `[..]` tags: timestamps, metadata, or malformed.
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(close) = stripped.find(']') else {
                break;
            };
            let inside = &stripped[..close];
            let after = &stripped[close + 1..];

            if let Some(ms) = parse_lrc_timestamp(inside) {
                times.push(ms);
                rest = after;
                continue;
            }

            if let Some((key, value)) = inside.split_once(':') {
                match key {
                    "ti" => meta.title = Some(value.to_owned()),
                    "ar" => meta.artist = Some(value.to_owned()),
                    "al" => meta.album = Some(value.to_owned()),
                    "offset" => {
                        if let Ok(v) = value.trim().parse::<i32>() {
                            offset_ms = v;
                        }
                    }
                    // Recognized tags we do not store, but still not a line.
                    "by" | "length" | "re" | "ve" | "au" => {}
                    // Unknown tag: stop collecting, keep the rest as body.
                    _ => break,
                }
                rest = after;
                continue;
            }

            // A bracket that is neither a timestamp nor a `key:value` tag: stop.
            break;
        }

        let (line_text, words) = parse_word_stamps(rest);
        if words.is_some() {
            any_word_synced = true;
        }

        if times.is_empty() {
            // No leading line time. A word-stamped line takes its time from the
            // first word; a bare untimed line is dropped (plain fallback handles
            // the all-untimed case).
            if let Some(first_ms) = words.as_ref().and_then(|w| w.first()).map(|w| w.time_ms) {
                lines.push(LyricLine {
                    time_ms: Some(first_ms),
                    text: line_text,
                    words,
                });
            }
        } else {
            for &t in &times {
                lines.push(LyricLine {
                    time_ms: Some(t),
                    text: line_text.clone(),
                    words: words.clone(),
                });
            }
        }
    }

    if lines.is_empty() {
        return parse_plain(text);
    }

    // Stable sort keeps the source order of equal timestamps.
    lines.sort_by_key(|l| l.time_ms);

    let kind = if any_word_synced {
        LyricsKind::WordSynced
    } else {
        LyricsKind::LineSynced
    };
    Lyrics {
        lines,
        kind,
        offset_ms,
        meta,
    }
}

/// Parse a single LRC time field (`mm:ss`, `m:ss`, `mm:ss.xx`, or `mm:ss.xxx`)
/// into milliseconds. Returns `None` on any non-numeric field. This is the only
/// place LRC time strings are parsed into numbers (see architecture-tests).
fn parse_lrc_timestamp(s: &str) -> Option<u32> {
    // Local digit parse: non-empty, ASCII-digits only (no sign, no whitespace).
    let digits = |t: &str| -> Option<u32> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            t.parse::<u32>().ok()
        }
    };

    let s = s.trim();
    let (mm, rest) = s.split_once(':')?;
    let (ss, frac) = match rest.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };

    let minutes = digits(mm)?;
    let seconds = digits(ss)?;
    let mut ms = minutes
        .checked_mul(60)?
        .checked_add(seconds)?
        .checked_mul(1000)?;

    if let Some(frac) = frac {
        let value = digits(frac)?;
        let frac_ms = match frac.len() {
            1 => value.checked_mul(100)?, // tenths of a second
            2 => value.checked_mul(10)?,  // hundredths (centiseconds)
            3 => value,                   // milliseconds
            _ => return None,
        };
        ms = ms.checked_add(frac_ms)?;
    }

    Some(ms)
}

/// Split a line body into its concatenated text and optional Enhanced-LRC words.
/// Each `<mm:ss.xx>` begins a word whose text runs to the next `<` or the end.
/// Returns `(body, None)` when the body carries no valid word stamp.
fn parse_word_stamps(body: &str) -> (String, Option<Vec<LyricWord>>) {
    if !body.contains('<') {
        return (body.to_owned(), None);
    }

    let mut words: Vec<LyricWord> = Vec::new();
    let mut text = String::new();
    let mut rest = body;

    // Any text before the first word stamp is kept in the concatenation.
    if let Some(idx) = rest.find('<') {
        text.push_str(&rest[..idx]);
        rest = &rest[idx..];
    }

    while let Some(stripped) = rest.strip_prefix('<') {
        let Some(close) = stripped.find('>') else {
            break;
        };
        let inside = &stripped[..close];
        let after = &stripped[close + 1..];
        let (word_text, next) = match after.find('<') {
            Some(i) => (&after[..i], &after[i..]),
            None => (after, ""),
        };

        if let Some(ms) = parse_lrc_timestamp(inside) {
            words.push(LyricWord {
                time_ms: ms,
                text: word_text.to_owned(),
            });
            text.push_str(word_text);
        } else {
            // Malformed word stamp: keep the trailing text, skip the stamp.
            text.push_str(word_text);
        }
        rest = next;
    }

    if words.is_empty() {
        (body.to_owned(), None)
    } else {
        (text, Some(words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_line_stamps_and_sorts() {
        let l = parse_lrc("[00:12.50]Second\n[00:05.00]First\n");
        assert_eq!(l.kind, LyricsKind::LineSynced);
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.lines[0].time_ms, Some(5000));
        assert_eq!(l.lines[0].text, "First");
        assert_eq!(l.lines[1].time_ms, Some(12500));
    }

    #[test]
    fn expands_multiple_stamps_on_one_line() {
        let l = parse_lrc("[00:01.00][00:03.00]Chorus\n");
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.lines[0].time_ms, Some(1000));
        assert_eq!(l.lines[1].time_ms, Some(3000));
        assert_eq!(l.lines[1].text, "Chorus");
    }

    #[test]
    fn parses_metadata_and_offset() {
        let l = parse_lrc("[ti:Song]\n[ar:Artist]\n[offset:-200]\n[00:01.00]Hi\n");
        assert_eq!(l.meta.title.as_deref(), Some("Song"));
        assert_eq!(l.meta.artist.as_deref(), Some("Artist"));
        assert_eq!(l.offset_ms, -200);
        assert_eq!(l.lines.len(), 1);
    }

    #[test]
    fn parses_enhanced_word_stamps() {
        let l = parse_lrc("[00:01.00]<00:01.00>Hel<00:01.50>lo\n");
        assert_eq!(l.kind, LyricsKind::WordSynced);
        let words = l.lines[0].words.as_ref().expect("word timing");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].time_ms, 1000);
        assert_eq!(words[0].text, "Hel");
        assert_eq!(words[1].time_ms, 1500);
        assert_eq!(
            l.lines[0].text, "Hello",
            "plain text concatenates the words"
        );
    }

    #[test]
    fn accepts_mm_ss_without_fraction() {
        let l = parse_lrc("[01:02]Line\n");
        assert_eq!(l.lines[0].time_ms, Some(62000));
    }

    #[test]
    fn malformed_stamps_are_skipped_not_panicked() {
        let l = parse_lrc("[xx:yy]bad\nplain line no stamp\n[00:01.00]good\n");
        assert_eq!(l.lines.len(), 1, "only the well-formed timed line is kept");
        assert_eq!(l.lines[0].text, "good");
    }

    #[test]
    fn no_timestamps_degrades_to_plain() {
        let l = parse_lrc("just\ntext\n");
        assert_eq!(l.kind, LyricsKind::Plain);
        assert_eq!(l.lines.len(), 2);
        assert!(l.lines.iter().all(|x| x.time_ms.is_none()));
    }
}
