//! [`TrackRef`]: a track's stable, bake-independent identity
//! `(source_uid, uid)` (.soulidx v9), shared by every consumer that persists
//! one: playlists (`soul-audio-playlist`), the aggregate's
//! `MultiCatalog::persistent_ref` / `resolve_persistent`, and the heads.
//!
//! Text form `"<16 hex>:<uid>"` (e.g. `"00abcdef01234567:42"`), which is also
//! its serde form (under the `serde` feature): TOML integers are `i64`, and a
//! random `source_uid` routinely exceeds `i64::MAX`. No allocation anywhere:
//! serializing formats into a stack buffer.

use core::fmt;
use core::str::FromStr;

/// A track's stable identity: `(source_uid, uid)`. `source_uid` is the random
/// id of the library (root) the track lives in ([`Catalog::source_uid`]);
/// `uid` is the track's uid within it ([`Catalog::track_uid`]: minted once,
/// never reused). Unlike a [`TrackId`] it survives rescans, moves and
/// re-aggregation. Text form: `"<16 hex>:<uid>"`.
///
/// [`Catalog::source_uid`]: crate::Catalog::source_uid
/// [`Catalog::track_uid`]: crate::Catalog::track_uid
/// [`TrackId`]: crate::TrackId
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackRef {
    pub source_uid: u64,
    pub uid: u32,
}

/// The longest text form: 16 hex digits + `:` + 10 decimal digits.
pub const TRACK_REF_MAX_LEN: usize = 27;

/// Why a [`TrackRef`] (or a 16-hex-digit value) string did not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseRefError {
    /// Not `<16 hex>` (exactly 16 hex digits, nothing else).
    Hex,
    /// The `:` separating the source from the uid is missing (or repeated).
    Separator,
    /// The uid is not a plain decimal `u32`.
    Uid,
}

impl fmt::Display for ParseRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParseRefError::Hex => "expected exactly 16 hex digits",
            ParseRefError::Separator => "expected \"<16 hex>:<uid>\"",
            ParseRefError::Uid => "the uid is not a decimal u32",
        })
    }
}

impl core::error::Error for ParseRefError {}

/// Exactly 16 hex digits (either case) -> `u64`.
///
/// # Errors
/// [`ParseRefError::Hex`] for anything else (signs, spaces, other lengths).
pub fn parse_hex16(s: &str) -> Result<u64, ParseRefError> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseRefError::Hex);
    }
    u64::from_str_radix(s, 16).map_err(|_| ParseRefError::Hex)
}

impl fmt::Display for TrackRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}:{}", self.source_uid, self.uid)
    }
}

impl FromStr for TrackRef {
    type Err = ParseRefError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (src, uid) = s.split_once(':').ok_or(ParseRefError::Separator)?;
        if uid.contains(':') {
            return Err(ParseRefError::Separator);
        }
        let source_uid = parse_hex16(src)?;
        // Digits only: `u32::from_str` would also take a leading `+`.
        if uid.is_empty() || !uid.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ParseRefError::Uid);
        }
        let uid = uid.parse().map_err(|_| ParseRefError::Uid)?;
        Ok(TrackRef { source_uid, uid })
    }
}

/// A fixed stack buffer `fmt::Write` target (no allocation).
#[cfg(any(feature = "serde", test))]
struct StackStr {
    buf: [u8; TRACK_REF_MAX_LEN],
    len: usize,
}

#[cfg(any(feature = "serde", test))]
impl fmt::Write for StackStr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
        self.buf
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[cfg(any(feature = "serde", test))]
impl TrackRef {
    /// Format the text form into `out` (no allocation) and return it.
    fn write_into(self, out: &mut StackStr) -> &str {
        use fmt::Write as _;
        // Cannot fail: the longest form is exactly TRACK_REF_MAX_LEN bytes.
        let _ = write!(out, "{self}");
        // Only ASCII was written.
        core::str::from_utf8(&out.buf[..out.len]).unwrap_or("")
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for TrackRef {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut out = StackStr {
            buf: [0; TRACK_REF_MAX_LEN],
            len: 0,
        };
        s.serialize_str(self.write_into(&mut out))
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for TrackRef {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = TrackRef;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a track ref string \"<16 hex>:<uid>\"")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<TrackRef, E> {
                v.parse().map_err(E::custom)
            }
        }
        d.deserialize_str(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_as_16_hex_colon_uid_and_parses_back() {
        let r = TrackRef {
            source_uid: 0x00ab_cdef_0123_4567,
            uid: 42,
        };
        assert_eq!(r.to_string(), "00abcdef01234567:42");
        assert_eq!("00abcdef01234567:42".parse::<TrackRef>(), Ok(r));
        // Upper-case hex reads too; the canonical form is lower-case.
        assert_eq!("00ABCDEF01234567:42".parse::<TrackRef>(), Ok(r));
    }

    #[test]
    fn round_trips_the_extremes_and_fits_the_stack_buffer() {
        for r in [
            TrackRef {
                source_uid: u64::MAX,
                uid: u32::MAX,
            },
            TrackRef {
                source_uid: 0,
                uid: 0,
            },
            TrackRef {
                source_uid: 1 << 63,
                uid: 7,
            },
        ] {
            assert_eq!(r.to_string().parse::<TrackRef>(), Ok(r), "{r}");
            let mut out = StackStr {
                buf: [0; TRACK_REF_MAX_LEN],
                len: 0,
            };
            assert_eq!(r.write_into(&mut out), r.to_string());
        }
        let max = TrackRef {
            source_uid: u64::MAX,
            uid: u32::MAX,
        }
        .to_string();
        assert_eq!(max, "ffffffffffffffff:4294967295");
        assert_eq!(max.len(), TRACK_REF_MAX_LEN);
    }

    #[test]
    fn malformed_track_refs_are_rejected() {
        for bad in [
            "",
            ":",
            "00abcdef01234567",
            "00abcdef01234567:",
            ":42",
            "00abcdef0123456:42",   // 15 digits
            "00abcdef012345670:42", // 17 digits
            "00abcdef0123456g:42",
            "+0abcdef01234567:42",
            "00abcdef01234567:-1",
            "00abcdef01234567:+1",
            "00abcdef01234567:4294967296", // > u32::MAX
            "00abcdef01234567:4:2",
            " 00abcdef01234567:42",
        ] {
            assert!(bad.parse::<TrackRef>().is_err(), "{bad:?} must not parse");
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serializes_as_a_string_and_round_trips_u64_max() {
        let r = TrackRef {
            source_uid: u64::MAX,
            uid: u32::MAX,
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(json, r#""ffffffffffffffff:4294967295""#);
        assert_eq!(serde_json::from_str::<TrackRef>(&json).unwrap(), r);
        assert!(serde_json::from_str::<TrackRef>("5").is_err());
        assert!(serde_json::from_str::<TrackRef>(r#""zz:1""#).is_err());
    }
}
