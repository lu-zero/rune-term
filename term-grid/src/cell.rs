//! GPU cell layouts. Straight sRGB plus alpha. The shader premultiplies.
//! Layouts from Sugarloaf, Copyright (c) 2022-present Raphael Amorim.
//! MIT licensed; see `THIRD-PARTY-NOTICES.md`.

use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CellBg {
    pub rgba: [u8; 4],
}

impl CellBg {
    pub const TRANSPARENT: Self = Self { rgba: [0, 0, 0, 0] };
}

/// Bearings are `Sint32x2`, the grid position is `Uint32x2`, and the atlas
/// id is `Uint32`. Those are formats Rune's Metal backend draws.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CellText {
    pub glyph_pos: [u32; 2],
    pub glyph_size: [u32; 2],
    pub bearings: [i32; 2],
    pub grid_pos: [u32; 2],
    pub color: [u8; 4],
    pub atlas: u32,
    pub bools: u32,
    pub page: u32,
}

impl CellText {
    pub const ATLAS_GRAYSCALE: u32 = 0;
    pub const ATLAS_COLOR: u32 = 1;
}

/// 160 bytes. The scalar block starts at offset 144.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GridUniforms {
    pub projection: [f32; 16],
    pub grid_padding: [f32; 4],
    pub cursor_color: [f32; 4],
    pub cursor_bg_color: [f32; 4],
    pub cell_size: [f32; 2],
    pub grid_size: [u32; 2],
    pub cursor_pos: [u32; 2],
    pub _pad_cursor: [u32; 2],
    pub min_contrast: f32,
    pub flags: u32,
    pub padding_extend: u32,
    pub input_colorspace: u32,
}

impl GridUniforms {
    pub const FLAG_DISPLAY_P3: u32 = 1 << 0;
    pub const FLAG_LINEAR_BLENDING: u32 = 1 << 1;
}

const _: () = {
    assert!(std::mem::size_of::<CellBg>() == 4);
    assert!(std::mem::size_of::<CellText>() == 48);
    assert!(std::mem::size_of::<GridUniforms>() == 160);
    assert!(std::mem::size_of::<GridUniforms>().is_multiple_of(16));
    assert!(CellText::ATLAS_GRAYSCALE == 0);
    assert!(CellText::ATLAS_COLOR == 1);
    assert!(GridUniforms::FLAG_DISPLAY_P3 == 1);
};

#[derive(Clone, Debug, PartialEq, Eq)]
/// One cell of terminal content.
pub struct CellSample {
    /// Codepoint to draw.
    pub ch: char,
    /// The full grapheme cluster when it spans more than one codepoint, as
    /// with flags and ZWJ emoji. `ch` is its first codepoint.
    pub cluster: Option<Box<str>>,
    /// Cell width: 0, 1 or 2.
    pub width: u8,
    /// Straight sRGB foreground.
    pub fg: [u8; 4],
    /// Straight sRGB background; alpha 0 means default.
    pub bg: [u8; 4],
    /// Whether to draw an underline.
    pub underline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// Cursor placement and colors.
pub struct CursorSample {
    /// Cursor column.
    pub col: u32,
    /// Cursor row.
    pub row: u32,
    /// Whether the cursor is drawn.
    pub visible: bool,
    /// Straight sRGB cursor ink.
    pub color: [f32; 4],
    /// Straight sRGB cursor background.
    pub bg: [f32; 4],
}

/// Supplies terminal cells to the grid pass.
pub trait GridSource {
    /// Grid width in cells.
    fn columns(&self) -> usize;
    /// Grid height in cells.
    fn lines(&self) -> usize;
    /// Whether a row changed since the last reset.
    fn row_dirty(&self, line: usize) -> bool;
    /// The cell to draw at a position.
    fn cell(&self, line: usize, col: usize) -> CellSample;
    /// Cursor placement and colors.
    fn cursor(&self) -> CursorSample;
    /// Clear the dirty flags after an upload.
    fn reset_dirty(&mut self);
}
