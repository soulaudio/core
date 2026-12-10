//! Side-file model: what a non-audio file next to an album is. Stored as `u8`
//! codes in `.soulidx` (stable: never renumber, only append).

macro_rules! u8_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $n:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        #[repr(u8)]
        pub enum $name { $($(#[$vm])* $v = $n),+ }
        impl $name {
            /// Decode a stored code; `None` for an unknown code.
            pub const fn from_u8(v: u8) -> Option<Self> {
                match v { $($n => Some($name::$v),)+ _ => None }
            }
        }
    };
}

u8_enum!(
    /// Coarse kind, from the file extension.
    SideKind { Image = 1, Pdf = 2, Info = 3, Lyrics = 4, Other = 5 }
);
u8_enum!(
    /// What an image/PDF shows (Cover Art Archive vocabulary).
    SideRole {
        Front = 1, Back = 2, Booklet = 3, Medium = 4, Tray = 5, Obi = 6, Spine = 7,
        /// Inlay / liner / insert.
        Liner = 8, Sticker = 9, Poster = 10, Matrix = 11, Box = 12, Other = 13,
    }
);
u8_enum!(
    /// Subtype of an [`SideKind::Info`] file.
    InfoKind {
        Txt = 1, Nfo = 2, EacLog = 3, XldLog = 4,
        /// A `.log` that is neither EAC nor XLD.
        Log = 5,
        /// A `.cue` kept as a rip record (cue-info): the album's tracks are
        /// separate files.
        Cue = 6,
        /// `.m3u` / `.m3u8`.
        Playlist = 7,
        /// `.accurip` / `.sfv` / `.md5` / `.ffp`.
        Checksum = 8,
        /// A `.cue` that drives virtual tracks (cue-image): its album plays
        /// from one image file cut into segments. Stored on the side row with
        /// the first virtual track and the count ([`crate::SideDetail::CueImage`]).
        CueImage = 9,
    }
);

/// Lyrics flag: the text has line timestamps (`[mm:ss`).
pub const LYRICS_SYNCED: u8 = 0x01;
/// Lyrics flag: the text has word timestamps (`<mm:ss`).
pub const LYRICS_WORD_SYNC: u8 = 0x02;

u8_enum!(
    /// Image container of a side file (from its header, not its extension).
    ImageFormat { Jpeg = 1, Png = 2, Webp = 3, Gif = 4, Bmp = 5, Tiff = 6, Jxl = 7, Avif = 8, Heic = 9 }
);
