//! Stable, catalog-independent track identity for playlist entries (.soulidx
//! v9): a [`TrackRef`] names a track by its library's random `source_uid` and
//! the track's per-library `uid`, both of which survive rescans, moves and
//! re-aggregation (unlike a catalog's internal track id). [`HexU64`] carries a
//! track's audio key.
//!
//! Both serialize as **strings** (`"<16 hex>:<uid>"` and `"<16 hex>"`): TOML
//! integers are `i64`, and a random `source_uid` or an audio key (bit 63 set
//! for a FLAC MD5 key) routinely exceeds `i64::MAX`.

use core::fmt;
use core::str::FromStr;

/// A track's stable identity: `(source_uid, uid)`. `source_uid` is the random
/// id of the library (root) the track lives in; `uid` is the track's uid
/// within it (minted once, never reused). Text form: `"<16 hex>:<uid>"`,
/// e.g. `"00abcdef01234567:42"`.
// unify with multicatalog::PersistentRef at merge
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackRef {
    pub source_uid: u64,
    pub uid: u32,
}

/// A `u64` written as exactly 16 lower-case hex digits (e.g. an audio key),
/// so it survives formats whose integers are `i64` (TOML).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct HexU64(pub u64);

/// Why a [`TrackRef`] / [`HexU64`] string did not parse.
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
fn parse_hex16(s: &str) -> Result<u64, ParseRefError> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseRefError::Hex);
    }
    u64::from_str_radix(s, 16).map_err(|_| ParseRefError::Hex)
}

impl fmt::Display for HexU64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl FromStr for HexU64 {
    type Err = ParseRefError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_hex16(s).map(HexU64)
    }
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

/// `Serialize`/`Deserialize` through the text form (a string in every format).
#[cfg(feature = "serde")]
macro_rules! serde_as_str {
    ($ty:ty, $what:literal) => {
        impl serde::Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }

        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl serde::de::Visitor<'_> for V {
                    type Value = $ty;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($what)
                    }
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<$ty, E> {
                        v.parse().map_err(E::custom)
                    }
                }
                d.deserialize_str(V)
            }
        }
    };
}

/// Lenient field reader for [`PlaylistEntry`](crate::PlaylistEntry)'s
/// `track_ref` / `audio_key`: a well-formed string parses (strictly, via
/// `FromStr`); anything else (a malformed string, a number, a table, a list,
/// null) reads as `None` instead of failing the whole playlist. Such an
/// entry still resolves by locator / audio key / MBID and is then healed.
/// Needs a self-describing format (TOML, JSON), like the rest of the
/// playlist's optional fields.
#[cfg(feature = "serde")]
pub(crate) fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: FromStr,
{
    use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};

    struct V<T>(core::marker::PhantomData<T>);
    impl<'de, T: FromStr> Visitor<'de> for V<T> {
        type Value = Option<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any value (only a well-formed string is kept)")
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.parse().ok())
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            while a.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(V(core::marker::PhantomData))
}

#[cfg(feature = "serde")]
serde_as_str!(TrackRef, "a track ref string \"<16 hex>:<uid>\"");
#[cfg(feature = "serde")]
serde_as_str!(HexU64, "a 16-digit hex string");

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    #[test]
    fn track_ref_displays_as_16_hex_colon_uid_and_parses_back() {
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
    fn track_ref_round_trips_the_extremes() {
        for r in [
            TrackRef {
                source_uid: u64::MAX,
                uid: u32::MAX,
            },
            TrackRef {
                source_uid: 0,
                uid: 1,
            },
            TrackRef {
                source_uid: 1 << 63,
                uid: 7,
            },
        ] {
            assert_eq!(r.to_string().parse::<TrackRef>(), Ok(r), "{r}");
        }
        assert_eq!(
            TrackRef {
                source_uid: u64::MAX,
                uid: u32::MAX
            }
            .to_string(),
            "ffffffffffffffff:4294967295"
        );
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

    #[test]
    fn hex_u64_displays_as_16_hex_and_round_trips() {
        assert_eq!(
            HexU64(0x8000_0000_0000_0001).to_string(),
            "8000000000000001"
        );
        assert_eq!(HexU64(1).to_string(), "0000000000000001");
        for v in [0, 1, i64::MAX as u64, (i64::MAX as u64) + 1, u64::MAX] {
            assert_eq!(HexU64(v).to_string().parse::<HexU64>(), Ok(HexU64(v)));
        }
        for bad in [
            "",
            "123",
            "0x00000000000001",
            "ffffffffffffffff0",
            "fffffffffffffffz",
        ] {
            assert!(bad.parse::<HexU64>().is_err(), "{bad:?} must not parse");
        }
    }

    // TOML integers are i64, so a random `source_uid` / audio key above
    // i64::MAX could not be stored as a number: both serialize as strings.
    #[cfg(feature = "serde")]
    #[test]
    fn track_ref_and_hex_u64_serialize_as_strings_and_round_trip_u64_max() {
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct Wrap {
            r: TrackRef,
            k: HexU64,
        }
        let w = Wrap {
            r: TrackRef {
                source_uid: u64::MAX,
                uid: u32::MAX,
            },
            k: HexU64(u64::MAX),
        };
        let json = serde_json::to_string(&w).unwrap();
        assert_eq!(
            json,
            r#"{"r":"ffffffffffffffff:4294967295","k":"ffffffffffffffff"}"#
        );
        assert_eq!(serde_json::from_str::<Wrap>(&json).unwrap(), w);
        // A number (what an i64-only format would hold) or garbage is an
        // error, never a silent zero.
        assert!(serde_json::from_str::<Wrap>(r#"{"r":5,"k":"0000000000000001"}"#).is_err());
        assert!(serde_json::from_str::<Wrap>(r#"{"r":"zz:1","k":"0000000000000001"}"#).is_err());
    }
}
