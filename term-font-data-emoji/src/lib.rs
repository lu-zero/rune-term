//! zstd-compressed Noto Emoji, instanced to static weight 400 and subset to
//! its mapped codepoints. Used when the host has no emoji face: every emoji
//! up to Unicode 15 renders, and the regional indicators, ZWJ and keycap
//! sequences still shape. `LICENSE-OFL.txt` is the notice.

/// zstd frame; decode once with `term_font::data::decompress`.
pub const ZSTD: &[u8] = include_bytes!("../data/EmojiFallback.ttf.zst");
