//! Filesystem-safe path segment sanitization.
//!
//! Produces a single path segment that is safe on the strictest common
//! denominator (Windows / NTFS, and the DAP's FAT card), so one destination
//! layout works unchanged across every body. Each Windows-illegal character
//! (`< > : " / \ | ? *`) and every ASCII control character (`0x00`–`0x1F`) is
//! replaced with `_`; surrounding spaces and *trailing* dots (which Windows
//! silently strips) are removed, while leading dots are kept (so a title like
//! "...And Justice for All" survives); a reserved device name (`CON`, `COM1`,
//! …) gets a `_` appended so it can never name a real device; and an empty
//! result becomes `_`. All other Unicode is preserved verbatim.

pub(crate) use soul_audio_index::names::{sanitize_file_name, sanitize_segment};

/// Windows-illegal filename characters, replaced with `_` when sanitizing a
/// source file's extension. The segment/file-name sanitizers themselves live in
/// `soul_audio_index::names`; the extension is sanitized here because it is the
/// one destination path component taken from the source file name rather than a
/// template.
const ILLEGAL: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Sanitize a file **extension** taken from a source file name, returning
/// `None` when nothing usable is left (so the caller appends no `.` at all).
///
/// The extension is the one part of a destination path that does **not** come
/// from a template, so it is the one part the segment sanitizers never saw: it
/// is whatever the source file happened to be called. A name that is perfectly
/// legal on Linux — `track.a:b`, `track.a\x01b`, or `track.` (whose extension
/// is the empty string) — would otherwise be appended verbatim and produce a
/// destination component that NTFS or the DAP's FAT card cannot hold, which
/// breaks this module's whole promise of one layout that works on every body.
///
/// `track.` is the sharper case: appending an empty extension leaves a trailing
/// dot, which Windows silently strips — so the planned path and the path that
/// actually appears on disk differ, and a collision the planner thought it had
/// resolved can reappear. The segment sanitizers already trim trailing dots for
/// exactly this reason; this keeps the append from putting one back.
///
/// Legitimate extensions (`flac`, `mp3`, `M4A`) pass through untouched, case
/// preserved.
pub(crate) fn sanitize_extension(ext: &str) -> Option<String> {
    let replaced: String = ext
        .chars()
        .map(|c| {
            if ILLEGAL.contains(&c) || matches!(c, '\u{0}'..='\u{1f}') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced
        .trim_start_matches(' ')
        .trim_end_matches([' ', '.']);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{sanitize_file_name, sanitize_segment};

    #[test]
    fn file_names_keep_their_extension() {
        assert_eq!(sanitize_file_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(sanitize_file_name("con.txt"), "con_.txt");
        assert_eq!(sanitize_file_name("Lpt1"), "Lpt1_");
        assert_eq!(sanitize_file_name("notes. "), "notes");
        assert_eq!(sanitize_file_name(""), "_");
    }

    #[test]
    fn replaces_path_separator() {
        assert_eq!(sanitize_segment("AC/DC"), "AC_DC");
    }

    #[test]
    fn replaces_each_windows_illegal_char() {
        assert_eq!(sanitize_segment("a:b*c?"), "a_b_c_");
    }

    #[test]
    fn appends_underscore_to_reserved_device_name() {
        assert_eq!(sanitize_segment("CON"), "CON_");
    }

    #[test]
    fn reserved_name_check_is_case_insensitive() {
        assert_eq!(sanitize_segment("con"), "con_");
    }

    #[test]
    fn com_and_lpt_ports_are_reserved() {
        assert_eq!(sanitize_segment("COM1"), "COM1_");
        assert_eq!(sanitize_segment("lpt9"), "lpt9_");
        // not reserved: no digit / out-of-range / extra digits.
        assert_eq!(sanitize_segment("COM"), "COM");
        assert_eq!(sanitize_segment("COM0"), "COM0");
        assert_eq!(sanitize_segment("COM10"), "COM10");
    }

    #[test]
    fn trims_trailing_dots_and_spaces() {
        assert_eq!(sanitize_segment("  trail. "), "trail");
    }

    #[test]
    fn empty_becomes_underscore() {
        assert_eq!(sanitize_segment(""), "_");
    }

    #[test]
    fn preserves_other_unicode() {
        assert_eq!(sanitize_segment("Café"), "Café");
    }

    #[test]
    fn replaces_ascii_control_char() {
        assert_eq!(sanitize_segment("a\u{07}b"), "a_b");
    }

    #[test]
    fn leading_dots_are_preserved() {
        // Windows strips only *trailing* dots; a leading-dot title such as
        // Metallica's "...And Justice for All" must survive.
        assert_eq!(
            sanitize_segment("...And Justice for All"),
            "...And Justice for All"
        );
    }

    #[test]
    fn fullwidth_cjk_and_trailing_dot_titles() {
        assert_eq!(sanitize_segment("Re：Zero"), "Re：Zero");
        assert_eq!(sanitize_segment("夜に駆ける?"), "夜に駆ける_");
        assert_eq!(sanitize_segment("Vol. 2."), "Vol. 2");
        assert_eq!(sanitize_segment("*"), "_");
    }
}
