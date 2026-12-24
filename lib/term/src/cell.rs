//! Grid cells and their colors and attributes.

use std::{
	cell::{Cell as Slot, UnsafeCell},
	fmt,
	num::NonZeroU32,
	ops::Range,
	sync::atomic::{AtomicU32, Ordering},
};

use stencil_color::Rgb8;

use crate::{prompt_bar::RowBar, surface::SurfaceId, width::simple_width};

/// A foreground or background color as the program asked for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
	/// The theme's default foreground or background.
	#[default]
	Default,
	/// An entry of the 256-color palette (0–15 are the themeable base colors).
	Indexed(u8),
	/// A 24-bit color.
	Rgb(Rgb8),
}

/// Text attributes set by SGR, as a small bit set. Underlines are not flags:
/// see [`Underline`].
///
/// `INVERSE` is kept as a flag: the renderer swaps foreground and background
/// (it alone knows the theme's default colors).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Attrs(u8);

impl Attrs {
	/// SGR 5 (kitty draws blinking text only while the cursor blinks).
	pub const BLINK: Self = Self(1 << 3);
	/// SGR 1.
	pub const BOLD: Self = Self(1);
	/// SGR 2.
	pub const DIM: Self = Self(1 << 1);
	/// No attributes.
	pub const EMPTY: Self = Self(0);
	/// SGR 8: drawn in the background color.
	pub const HIDDEN: Self = Self(1 << 6);
	/// SGR 7: swap foreground and background.
	pub const INVERSE: Self = Self(1 << 5);
	/// SGR 3.
	pub const ITALIC: Self = Self(1 << 2);
	/// SGR 9.
	pub const STRIKE: Self = Self(1 << 4);

	/// Whether every flag of `other` is set.
	#[must_use]
	pub const fn contains(self, other: Self) -> bool {
		self.0 & other.0 == other.0
	}

	/// Sets the flags of `other`.
	pub const fn insert(&mut self, other: Self) {
		self.0 |= other.0;
	}

	/// Clears the flags of `other`.
	pub const fn remove(&mut self, other: Self) {
		self.0 &= !other.0;
	}

	/// Whether no flag is set.
	#[must_use]
	pub const fn is_empty(self) -> bool {
		self.0 == 0
	}

	/// The raw flag bits (snapshots).
	pub(crate) const fn bits(self) -> u8 {
		self.0
	}

	/// Flags from [`Attrs::bits`].
	pub(crate) const fn from_bits(bits: u8) -> Self {
		Self(bits)
	}
}

/// Underline style (SGR `4:n`, `21`, `24`), the "decoration".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Underline {
	/// No underline.
	#[default]
	None,
	/// `4`, `4:1`.
	Straight,
	/// `21`, `4:2`.
	Double,
	/// `4:3`.
	Curly,
	/// `4:4`.
	Dotted,
	/// `4:5`.
	Dashed,
}

/// What part of a (possibly wide) character a cell holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Width {
	/// A one-column character (or a blank).
	#[default]
	Narrow,
	/// The first column of a two-column character.
	Wide,
	/// The second column of a two-column character; holds no text.
	Spacer,
}

/// The pen: colors and attributes that printed and erased cells take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pen {
	/// Foreground color.
	pub fg:              Color,
	/// Background color.
	pub bg:              Color,
	/// Underline color (SGR 58/59); `Default` follows the foreground.
	pub underline_color: Color,
	/// Attributes.
	pub attrs:           Attrs,
	/// Underline style.
	pub underline:       Underline,
}

/// A block of oversized text placed by the OSC 66 text sizing protocol
/// (a multicell character).
///
/// It is `scale` rows tall and `width * scale` columns wide, every cell of it
/// holding a copy of this description with `x`/`y` giving the cell's distance
/// from the block's top-left cell — which alone holds the text, the other
/// cells of the block being textless.
///
/// The values are packed into four bytes to keep [`Cell`] small; the
/// bit widths are fixed, so a block is at
/// most 7 rows tall and `7 * 7` cells wide.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Multicell(NonZeroU32);

/// Columns the block described by `bits` spans.
const MC_CELLS: u32 = 0b111;
/// Rows the block spans.
const MC_SCALE: u32 = 0b111 << 3;
/// Columns from the block's origin.
const MC_X: u32 = 0b11_1111 << 6;
/// Rows from the block's origin.
const MC_Y: u32 = 0b111 << 12;
/// Numerator of the fractional scale.
const MC_SUBSCALE_N: u32 = 0b1111 << 15;
/// Denominator of the fractional scale.
const MC_SUBSCALE_D: u32 = 0b1111 << 19;
/// Vertical alignment of fractionally scaled text.
const MC_VALIGN: u32 = 0b11 << 23;
/// Horizontal alignment of fractionally scaled text.
const MC_HALIGN: u32 = 0b11 << 25;
/// Whether the width came from measuring the text instead of the `w` key.
const MC_NATURAL: u32 = 1 << 27;

impl Multicell {
	/// The packed description (snapshots).
	pub(crate) const fn bits(self) -> u32 {
		self.0.get()
	}

	/// A description from [`Multicell::bits`]; `None` for zero.
	pub(crate) const fn from_bits(bits: u32) -> Option<Self> {
		match NonZeroU32::new(bits) {
			Some(bits) => Some(Self(bits)),
			None => None,
		}
	}

	/// A block with its origin at the cell it is stored in.
	///
	/// `width` is clamped to 1–7, `scale` to 1–7, the fractional scale to
	/// 0–15 and the alignments to 0–2, exactly as kitty clamps the OSC 66
	/// metadata. `None` when `width` is zero (nothing to place).
	#[must_use]
	pub const fn new(
		width: u8,
		scale: u8,
		subscale_n: u8,
		subscale_d: u8,
		valign: u8,
		halign: u8,
		natural_width: bool,
	) -> Option<Self> {
		if width == 0 {
			return None;
		}
		let scale = if scale == 0 { 1 } else { scale };
		let bits = pack(width, MC_CELLS, 7)
			| pack(scale, MC_SCALE, 7)
			| pack(subscale_n, MC_SUBSCALE_N, 15)
			| pack(subscale_d, MC_SUBSCALE_D, 15)
			| pack(valign, MC_VALIGN, 3)
			| pack(halign, MC_HALIGN, 3)
			| (if natural_width { MC_NATURAL } else { 0 });
		match NonZeroU32::new(bits) {
			Some(bits) => Some(Self(bits)),
			None => None,
		}
	}

	/// The same block seen from the cell `x` columns and `y` rows below and
	/// right of its origin.
	#[must_use]
	pub const fn offset(self, x: u8, y: u8) -> Self {
		let beyond = self.0.get() & !(MC_X | MC_Y);
		Self(nonzero(beyond | pack(x, MC_X, 48) | pack(y, MC_Y, 7)))
	}

	/// Cells the block spans horizontally.
	#[must_use]
	pub const fn cells_wide(self) -> u8 {
		let bits = self.0.get();
		let width = bits & MC_CELLS;
		let scale = (bits & MC_SCALE) >> 3;
		(width * scale) as u8
	}

	/// Rows the block spans.
	#[must_use]
	pub const fn cells_high(self) -> u8 {
		((self.0.get() & MC_SCALE) >> 3) as u8
	}

	/// The `w` key: columns the text is rendered in before scaling.
	#[must_use]
	pub const fn width(self) -> u8 {
		(self.0.get() & MC_CELLS) as u8
	}

	/// The `s` key: the integer scale.
	#[must_use]
	pub const fn scale(self) -> u8 {
		((self.0.get() & MC_SCALE) >> 3) as u8
	}

	/// Columns between this cell and the block's origin.
	#[must_use]
	pub const fn x(self) -> u8 {
		((self.0.get() & MC_X) >> 6) as u8
	}

	/// Rows between this cell and the block's origin.
	#[must_use]
	pub const fn y(self) -> u8 {
		((self.0.get() & MC_Y) >> 12) as u8
	}

	/// The `n`/`d` keys: the fractional scale numerator and denominator.
	#[must_use]
	pub const fn subscale(self) -> (u8, u8) {
		let bits = self.0.get();
		(((bits & MC_SUBSCALE_N) >> 15) as u8, ((bits & MC_SUBSCALE_D) >> 19) as u8)
	}

	/// The `v` key: 0 top, 1 bottom, 2 centered.
	#[must_use]
	pub const fn valign(self) -> u8 {
		((self.0.get() & MC_VALIGN) >> 23) as u8
	}

	/// The `h` key: 0 left, 1 right, 2 centered.
	#[must_use]
	pub const fn halign(self) -> u8 {
		((self.0.get() & MC_HALIGN) >> 25) as u8
	}

	/// Whether the width was measured from the text (the `w` key was absent).
	#[must_use]
	pub const fn natural_width(self) -> bool {
		self.0.get() & MC_NATURAL != 0
	}

	/// Whether this cell is the block's top-left cell, the one holding the
	/// text.
	#[must_use]
	pub const fn is_origin(self) -> bool {
		self.0.get() & (MC_X | MC_Y) == 0
	}
}

impl std::fmt::Debug for Multicell {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Multicell")
			.field("width", &self.width())
			.field("scale", &self.scale())
			.field("x", &self.x())
			.field("y", &self.y())
			.field("subscale", &self.subscale())
			.field("valign", &self.valign())
			.field("halign", &self.halign())
			.field("natural_width", &self.natural_width())
			.finish()
	}
}

/// `value` clamped to `max` and shifted into the bit field `mask`.
const fn pack(value: u8, mask: u32, max: u8) -> u32 {
	let value = if value > max { max } else { value };
	(value as u32) << mask.trailing_zeros()
}

/// `bits` as a `NonZeroU32`; a block always has a width, so `bits` is never
/// zero.
const fn nonzero(bits: u32) -> NonZeroU32 {
	match NonZeroU32::new(bits) {
		Some(bits) => bits,
		None => panic!("a multicell always encodes its width"),
	}
}

impl Underline {
	/// The style's three-bit code (cells and snapshots).
	pub(crate) const fn code(self) -> u8 {
		match self {
			Self::None => 0,
			Self::Straight => 1,
			Self::Double => 2,
			Self::Curly => 3,
			Self::Dotted => 4,
			Self::Dashed => 5,
		}
	}

	/// The style [`Underline::code`] gave; `None` for an unknown code.
	pub(crate) const fn from_code(code: u8) -> Option<Self> {
		Some(match code {
			0 => Self::None,
			1 => Self::Straight,
			2 => Self::Double,
			3 => Self::Curly,
			4 => Self::Dotted,
			5 => Self::Dashed,
			_ => return None,
		})
	}
}

/// Color kind in bits 24–25 of a packed color word; the payload is the low
/// 24 bits (palette index or `0xRRGGBB`).
const COLOR_INDEXED: u32 = 1 << 24;
/// See [`COLOR_INDEXED`].
const COLOR_RGB: u32 = 2 << 24;
/// The color part of a style word (kind and payload).
const COLOR_MASK: u32 = (1 << 26) - 1;
/// Where the spare top bits of a style word start.
const SPARE_SHIFT: u32 = 26;

/// `color` as a packed word: 0 for the default color.
const fn color_bits(color: Color) -> u32 {
	match color {
		Color::Default => 0,
		Color::Indexed(index) => COLOR_INDEXED | index as u32,
		Color::Rgb(Rgb8([r, g, b])) => COLOR_RGB | (r as u32) << 16 | (g as u32) << 8 | b as u32,
	}
}

/// The color [`color_bits`] packed (the spare bits are ignored).
const fn color_from(bits: u32) -> Color {
	match bits & COLOR_MASK & !0xff_ffff {
		COLOR_INDEXED => Color::Indexed(bits as u8),
		COLOR_RGB => Color::Rgb(Rgb8([(bits >> 16) as u8, (bits >> 8) as u8, bits as u8])),
		_ => Color::Default,
	}
}

/// A [`Pen`] packed into three words, the form cells carry: comparing two is
/// comparing integers, and the default pen is all zeros.
///
/// Each word holds a color (`fg`, `bg`, underline color) in its low 26 bits;
/// the attributes' low six flags live in the top bits of `fg`, the seventh
/// and the underline style in the top bits of `bg`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(crate) struct Style {
	/// Foreground color and attribute flags 0–5.
	fg: u32,
	/// Background color, attribute flag 6 and the underline style.
	bg: u32,
	/// Underline color.
	ul: u32,
}

impl Style {
	/// The default pen.
	pub(crate) const DEFAULT: Self = Self { fg: 0, bg: 0, ul: 0 };

	/// `pen`, packed.
	pub(crate) const fn new(pen: &Pen) -> Self {
		let attrs = pen.attrs.bits() as u32;
		Self {
			fg: color_bits(pen.fg) | (attrs & 0x3f) << SPARE_SHIFT,
			bg: color_bits(pen.bg)
				| (attrs >> 6 & 1) << SPARE_SHIFT
				| (pen.underline.code() as u32) << (SPARE_SHIFT + 1),
			ul: color_bits(pen.underline_color),
		}
	}

	/// Sets or clears attribute flags without unpacking the colors.
	pub(crate) const fn set_attrs(&mut self, flags: Attrs, on: bool) {
		let low = (flags.bits() as u32 & 0x3f) << SPARE_SHIFT;
		let high = (flags.bits() as u32 >> 6 & 1) << SPARE_SHIFT;
		if on {
			self.fg |= low;
			self.bg |= high;
		} else {
			self.fg &= !low;
			self.bg &= !high;
		}
	}

	/// Replaces only the underline style in the background word.
	pub(crate) const fn set_underline(&mut self, underline: Underline) {
		const SHIFT: u32 = SPARE_SHIFT + 1;
		self.bg = self.bg & !(0b111 << SHIFT) | (underline.code() as u32) << SHIFT;
	}

	/// Replaces the foreground color, keeping its attribute flags.
	pub(crate) const fn set_fg(&mut self, color: Color) {
		self.fg = self.fg & !COLOR_MASK | color_bits(color);
	}

	/// Replaces the background color, keeping its flags and underline style.
	pub(crate) const fn set_bg(&mut self, color: Color) {
		self.bg = self.bg & !COLOR_MASK | color_bits(color);
	}

	/// Replaces the underline color.
	pub(crate) const fn set_underline_color(&mut self, color: Color) {
		self.ul = color_bits(color);
	}

	/// The default pen with background `bg` (an erased cell's).
	pub(crate) const fn with_bg(bg: Color) -> Self {
		Self { fg: 0, bg: color_bits(bg), ul: 0 }
	}

	/// The pen this packs.
	pub(crate) const fn pen(self) -> Pen {
		let attrs = (self.fg >> SPARE_SHIFT) | (self.bg >> SPARE_SHIFT & 1) << 6;
		Pen {
			fg:              color_from(self.fg),
			bg:              color_from(self.bg),
			underline_color: color_from(self.ul),
			attrs:           Attrs::from_bits(attrs as u8),
			underline:       match Underline::from_code((self.bg >> (SPARE_SHIFT + 1) & 0b111) as u8) {
				Some(underline) => underline,
				None => Underline::None,
			},
		}
	}

	/// Encodes this packed [`Style`] directly into the wire pen representation
	/// (`attrs`, `underline`, `fg`, `bg`, `ul`), returning the byte count
	/// (`5..=14`).
	#[inline(always)]
	pub(crate) fn encode_wire(self, buf: &mut [u8; 14]) -> usize {
		buf[0] = ((self.fg >> SPARE_SHIFT) | (self.bg >> SPARE_SHIFT & 1) << 6) as u8;
		buf[1] = ((self.bg >> (SPARE_SHIFT + 1)) & 0b111) as u8;
		let mut n = 2;
		for bits in [self.fg, self.bg, self.ul] {
			match bits & (COLOR_MASK & !0xff_ffff) {
				0 => {
					buf[n] = 0;
					n += 1;
				},
				COLOR_INDEXED => {
					buf[n] = 1;
					buf[n + 1] = bits as u8;
					n += 2;
				},
				_ => {
					buf[n] = 2;
					buf[n + 1] = (bits >> 16) as u8;
					buf[n + 2] = (bits >> 8) as u8;
					buf[n + 3] = bits as u8;
					n += 4;
				},
			}
		}
		n
	}
}

/// What part of a (possibly wide) character a cell holds, as cell bits.
const WIDTH_SHIFT: u32 = 21;
/// The mark group's bits.
const MARK_SHIFT: u32 = 23;
/// The character's bits.
const CHAR_MASK: u32 = (1 << WIDTH_SHIFT) - 1;
/// The width's bits.
const WIDTH_MASK: u32 = 0b11 << WIDTH_SHIFT;
/// The mark's bits.
const MARK_MASK: u32 = 0b11 << MARK_SHIFT;

/// The otherwise unused width role stores a display space with HT provenance.
/// Its character field is outside Unicode: a length at the head, or the
/// distance back to that head. Both fit even across custom stops on a u16 grid.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputTab {
	Head(u16),
	Tail(u16),
}

impl OutputTab {
	pub(crate) const fn code(self) -> u32 {
		match self {
			Self::Head(len) => 0x110000 | len as u32,
			Self::Tail(back) => 0x120000 | back as u32,
		}
	}

	pub(crate) const fn decode(code: u32) -> Option<Self> {
		match code {
			0x110001..=0x11ffff => Some(Self::Head(code as u16)),
			0x120001..=0x12ffff => Some(Self::Tail(code as u16)),
			_ => None,
		}
	}

	/// The cells of the tab under `col`, found with at most two cell reads.
	pub(crate) fn span(cells: &[Cell], col: usize) -> Option<Range<usize>> {
		let (start, len) = match cells.get(col)?.output_tab()? {
			Self::Head(len) => (col, len),
			Self::Tail(back) => {
				let start = col - usize::from(back);
				let Self::Head(len) = cells[start].output_tab()? else {
					return None;
				};
				(start, len)
			},
		};
		Some(start..start + usize::from(len))
	}
}

/// One grid cell: 24 bytes of plain data, all zeros for a default blank, so
/// rows are filled, cleared, compared and moved as memory.
///
/// The character, its width role and its mark group share one word; the pen
/// is a packed [`Style`]. A grapheme cluster's continuation characters
/// (combining marks, joiners, variation selectors) live in the owning
/// [`Line`], which the cell indexes ([`Line::extra`]): the cell alone does
/// not know them, so moving a cell to another row goes through
/// [`Line::push_cell`] or [`Line::set_extra`].
#[derive(Clone, Copy, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C, align(8))]
pub struct Cell {
	/// Character (21 bits), width role (2: [`Width`] or [`OutputTab`]) and
	/// mark group (2). The character is `'\0'` for a cell nothing was printed
	/// into (erased or never written), which reads as a space but, like kitty,
	/// is not text: trailing blanks are trimmed on copy and reflow, printed
	/// spaces are kept.
	bits:  u32,
	/// Colors and attributes.
	style: Style,
	/// OSC 8 hyperlink id (see `Screen::hyperlink`); 0 when none. The pool
	/// holds at most `u16::MAX` links.
	link:  u16,
	/// 1-based index of the cluster's continuation text in the owning line's
	/// extras; 0 when the cell holds a single character.
	extra: u16,
	/// The OSC 66 block this cell belongs to ([`Multicell`] bits; 0 for
	/// ordinary text).
	block: u32,
}

impl std::fmt::Debug for Cell {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Cell")
			.field("ch", &self.ch())
			.field("width", &self.width())
			.field("pen", &self.pen())
			.field("link", &self.link)
			.field("mark", &self.mark())
			.field("extra", &self.extra)
			.field("multicell", &self.multicell())
			.finish()
	}
}

impl Cell {
	/// The default blank: nothing printed, default colors.
	pub(crate) const BLANK: Self =
		Self { bits: 0, style: Style::DEFAULT, link: 0, extra: 0, block: 0 };

	/// An erased cell with background `bg` (xterm's background color erase).
	pub(crate) const fn blank(bg: Color) -> Self {
		Self { style: Style::with_bg(bg), ..Self::BLANK }
	}

	/// An erased cell in `style`.
	pub(crate) const fn erased(style: Style) -> Self {
		Self { style, ..Self::BLANK }
	}

	/// A narrow cell holding `ch` in `style`, linking to `link`.
	pub(crate) const fn text(ch: char, style: Style, link: u32) -> Self {
		Self { bits: ch as u32, style, link: link as u16, extra: 0, block: 0 }
	}

	/// The character (`'\0'` when nothing was printed).
	pub(crate) const fn ch(self) -> char {
		match char::from_u32(self.bits & CHAR_MASK) {
			Some(ch) => ch,
			None => ' ', // an output tab's head or continuation
		}
	}

	pub(crate) const fn output_tab(self) -> Option<OutputTab> {
		if self.bits & WIDTH_MASK == WIDTH_MASK {
			OutputTab::decode(self.bits & CHAR_MASK)
		} else {
			None
		}
	}

	pub(crate) const fn set_output_tab(&mut self, tab: OutputTab) {
		self.bits = self.bits & MARK_MASK | WIDTH_MASK | tab.code();
	}

	/// Replaces the character, keeping the rest.
	pub(crate) const fn set_ch(&mut self, ch: char) {
		self.bits = (self.bits & !CHAR_MASK) | ch as u32;
	}

	/// The wide-character role.
	pub(crate) const fn width(self) -> Width {
		match (self.bits & WIDTH_MASK) >> WIDTH_SHIFT {
			1 => Width::Wide,
			2 => Width::Spacer,
			_ => Width::Narrow,
		}
	}

	/// Sets the wide-character role.
	pub(crate) const fn set_width(&mut self, width: Width) {
		let code = match width {
			Width::Narrow => 0,
			Width::Wide => 1,
			Width::Spacer => 2,
		};
		self.bits = (self.bits & !WIDTH_MASK) | code << WIDTH_SHIFT;
	}

	/// User mark group, 0 = unmarked, 1..=3 set by
	/// `Screen::set_marker`. Not part of [`Self::is_blank`]: kitty masks the
	/// mark bits out of its cell comparisons.
	pub(crate) const fn mark(self) -> u8 {
		((self.bits & MARK_MASK) >> MARK_SHIFT) as u8
	}

	/// Sets the mark group (0–3).
	pub(crate) const fn set_mark(&mut self, mark: u8) {
		self.bits = (self.bits & !MARK_MASK) | ((mark as u32 & 0b11) << MARK_SHIFT);
	}

	/// The packed pen.
	pub(crate) const fn style(self) -> Style {
		self.style
	}

	/// The packed pen, for SGR applied to an existing cell.
	pub(crate) const fn style_mut(&mut self) -> &mut Style {
		&mut self.style
	}

	/// Colors and attributes.
	pub(crate) const fn pen(self) -> Pen {
		self.style.pen()
	}

	/// Sets the colors and attributes.
	#[cfg(test)]
	pub(crate) const fn set_pen(&mut self, pen: &Pen) {
		self.style = Style::new(pen);
	}

	/// OSC 8 hyperlink id; 0 when none.
	pub(crate) const fn link(self) -> u32 {
		self.link as u32
	}

	/// Sets the hyperlink id (the pool keeps ids below `u16::MAX`).
	pub(crate) const fn set_link(&mut self, link: u32) {
		self.link = link as u16;
	}

	/// The OSC 66 block this cell belongs to.
	pub(crate) const fn multicell(self) -> Option<Multicell> {
		Multicell::from_bits(self.block)
	}

	/// Sets the OSC 66 block.
	pub(crate) const fn set_multicell(&mut self, block: Option<Multicell>) {
		self.block = match block {
			Some(block) => block.bits(),
			None => 0,
		};
	}

	/// Whether the cell's cluster has continuation characters in its line.
	pub(crate) const fn has_extra(self) -> bool {
		self.extra != 0
	}

	/// Forgets the cluster's continuation characters (the line's copy is
	/// reclaimed later).
	pub(crate) const fn drop_extra(&mut self) {
		self.extra = 0;
	}

	/// Whether nothing was printed into the cell (any background).
	///
	/// The cells of an OSC 66 block are not blank even when they hold no
	/// character: the block's text lives in its top-left cell and the rest
	/// belong to it, so trimming them would destroy the block.
	pub(crate) const fn is_blank(self) -> bool {
		self.bits & CHAR_MASK == 0 && self.block == 0
	}

	/// Whether the cell is an untouched default blank (whatever its width
	/// role and mark).
	pub(crate) fn is_default_blank(self) -> bool {
		self.bits & CHAR_MASK == 0
			&& self.extra == 0
			&& self.style == Style::DEFAULT
			&& self.link == 0
			&& self.block == 0
	}

	/// Whether the cell stores as plain text: narrow, a single character,
	/// not part of a block.
	pub(crate) const fn is_plain(self) -> bool {
		self.bits & WIDTH_MASK == 0 && self.extra == 0 && self.block == 0
	}

	/// Clears the character and block membership, keeping the colors,
	/// attributes, link and mark.
	pub(crate) const fn clear_text(&mut self) {
		self.clear_char();
		self.block = 0;
	}

	/// Clears the character (and its continuation text and wide role),
	/// keeping everything else, block membership included.
	pub(crate) const fn clear_char(&mut self) {
		self.bits &= MARK_MASK;
		self.extra = 0;
	}

	/// Whether a character wider than one cell or an OSC 66 block owns the
	/// cell, so writing a narrow character over it takes kitty's clearing
	/// rules.
	pub(crate) const fn is_occupied(self) -> bool {
		self.bits & WIDTH_MASK != 0 || self.block != 0
	}
}

/// Writes the printable ASCII `bytes` into `cells` as narrow characters in
/// `style` linking to `link`, stopping before the first cell a wide character
/// or block owns ([`Cell::is_occupied`]); returns how many were written. The
/// printing fast path: one 24-byte store per character.
pub(crate) fn fill_ascii(cells: &mut [Cell], bytes: &[u8], style: Style, link: u32) -> usize {
	// The cells as three words each, so a cell is checked and written in
	// registers: the character only changes the low byte of `bits`.
	let words: &mut [[u64; 3]] = bytemuck::cast_slice_mut(cells);
	let template: [u64; 3] = bytemuck::cast(Cell::text('\0', style, link));
	let occupied: [u64; 3] =
		bytemuck::cast(Cell { bits: WIDTH_MASK, block: u32::MAX, ..Cell::BLANK });
	let byte_one: [u64; 3] = bytemuck::cast(Cell { bits: 1, ..Cell::BLANK });
	for (written, (cell, &byte)) in words.iter_mut().zip(bytes).enumerate() {
		if (cell[0] & occupied[0]) | (cell[2] & occupied[2]) != 0 {
			return written;
		}
		*cell = [template[0] | (byte_one[0] * u64::from(byte)), template[1], template[2]];
	}
	words.len().min(bytes.len())
}

/// Writes the printable ASCII `bytes` over the first `bytes.len()` of `cells`
/// as narrow characters in `style` linking to `link`, whatever the cells
/// held: the caller has applied kitty's clearing rules where they matter.
/// No destination loads: the second and third words are the same in every cell.
pub(crate) fn overwrite_ascii(cells: &mut [Cell], bytes: &[u8], style: Style, link: u32) {
	let words: &mut [[u64; 3]] = bytemuck::cast_slice_mut(&mut cells[..bytes.len()]);
	let template: [u64; 3] = bytemuck::cast(Cell::text('\0', style, link));
	#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
	let (words, bytes) = if bytes.len() >= 8 {
		use std::arch::aarch64::*;

		let (groups, tail) = words.as_chunks_mut::<8>();
		let (input, rest) = bytes.as_chunks::<8>();
		// Two 24-byte cells are three contiguous vectors; only byte 0 of
		// the first and byte 8 of the second change. Copy those lanes from
		// the input, leaving the pen/link vectors in registers.
		// SAFETY: NEON is enabled. Each output group holds 8 cells (192 bytes);
		// each input group holds the eight bytes loaded.
		unsafe {
			let [x, y, z] = template.map(|word| vdup_n_u64(word));
			let a = vreinterpretq_u8_u64(vcombine_u64(x, y));
			let b = vreinterpretq_u8_u64(vcombine_u64(z, x));
			let end = vreinterpretq_u8_u64(vcombine_u64(y, z));
			for (group, src) in groups.iter_mut().zip(input) {
				let src = vld1_u8(src.as_ptr());
				let out = group.as_mut_ptr().cast::<u8>();
				vst1q_u8(out, vcopyq_lane_u8::<0, 0>(a, src));
				vst1q_u8(out.add(16), vcopyq_lane_u8::<8, 1>(b, src));
				vst1q_u8(out.add(32), end);
				vst1q_u8(out.add(48), vcopyq_lane_u8::<0, 2>(a, src));
				vst1q_u8(out.add(64), vcopyq_lane_u8::<8, 3>(b, src));
				vst1q_u8(out.add(80), end);
				vst1q_u8(out.add(96), vcopyq_lane_u8::<0, 4>(a, src));
				vst1q_u8(out.add(112), vcopyq_lane_u8::<8, 5>(b, src));
				vst1q_u8(out.add(128), end);
				vst1q_u8(out.add(144), vcopyq_lane_u8::<0, 6>(a, src));
				vst1q_u8(out.add(160), vcopyq_lane_u8::<8, 7>(b, src));
				vst1q_u8(out.add(176), end);
			}
		}
		(tail, rest)
	} else {
		(words, bytes)
	};
	let byte_one: [u64; 3] = bytemuck::cast(Cell { bits: 1, ..Cell::BLANK });
	for (cell, &byte) in words.iter_mut().zip(bytes) {
		*cell = [template[0] | (byte_one[0] * u64::from(byte)), template[1], template[2]];
	}
}

/// What [`Line::write_text`] wrote.
pub(crate) struct Filled {
	/// The bytes of text written; 0 when nothing was.
	pub(crate) bytes:    usize,
	/// The column after the last cell written.
	pub(crate) end:      usize,
	/// The last character written.
	pub(crate) last:     char,
	/// The column the last character was written in.
	pub(crate) last_col: usize,
}

/// Writes the leading simple characters ([`simple_width`]) of the valid UTF-8
/// `bytes` into `cells` from `col` on, in `style` linking to `link`: a narrow
/// cell each, or a wide cell and its spacer. Stops at the first character
/// that is not simple or does not fit, and before writing over a cell a wide
/// character holds or (for a wide character) whose clearing would reach the
/// cell after it, which kitty's per-character rules settle; no OSC 66 block
/// may be in the way.
///
/// `blank` says every cell from `col` on is [`Cell::BLANK`] (a row output
/// scrolled in): then nothing needs checking, and every character but ASCII
/// writes its cell and a spacer after it, which the next character
/// overwrites when the one before was narrow, with no branch on its width.
fn fill_text(
	cells: &mut [Cell],
	mut col: usize,
	bytes: &[u8],
	style: Style,
	link: u32,
	blank: bool,
) -> Filled {
	// The cells as three words each, written from templates held in
	// registers, as `fill_ascii` does: a character changes only the bits of
	// the first word that `bits` takes.
	let words: &mut [[u64; 3]] = bytemuck::cast_slice_mut(cells);
	let narrow: [u64; 3] = bytemuck::cast(Cell::text('\0', style, link));
	let bits_one: [u64; 3] = bytemuck::cast(Cell { bits: 1, ..Cell::BLANK });
	let occupied: [u64; 3] =
		bytemuck::cast(Cell { bits: WIDTH_MASK, block: u32::MAX, ..Cell::BLANK });
	let text = |bits: u32| [narrow[0] | (bits_one[0] * u64::from(bits)), narrow[1], narrow[2]];
	let spacer = text(2 << WIDTH_SHIFT);
	let is_occupied = |cell: &[u64; 3]| (cell[0] & occupied[0]) | (cell[2] & occupied[2]) != 0;
	let mut filled = Filled { bytes: 0, end: col, last: '\0', last_col: col };
	let mut at = 0;
	if blank {
		let start = col;
		// Where the next run of wide characters may be tried: past the
		// bytes of the last one that turned out to be something else.
		let mut wide_retry = 0;
		while let Some(rest) = bytes.get(at..).filter(|rest| !rest.is_empty()) {
			// Four bytes to decode from, zeros past the end of a short tail.
			let word = rest.first_chunk::<4>().copied().unwrap_or_else(|| {
				let mut word = [0; 4];
				word[..rest.len()].copy_from_slice(rest);
				word
			});
			if word[0] >> 4 == 0xe && at >= wide_retry {
				let cells = words.get_mut(col..).unwrap_or_default();
				match fill_wide_run(cells, &bytes[at..], text, spacer) {
					Some((last, count)) => {
						filled.last = last;
						filled.last_col = col + 2 * (count - 1);
						col += 2 * count;
						at += 3 * count;
						continue;
					},
					None => wide_retry = at + 3 * xutf::WIDE_RUN,
				}
			}
			// A cell and the one after it for a spacer; in the last column,
			// room for a narrow character only.
			let (cell, next) = match words.get_mut(col..) {
				Some([cell, next, ..]) => (cell, Some(next)),
				Some([cell]) => (cell, None),
				_ => break,
			};
			if word[0] < 0x80 {
				// Printable ASCII: one narrow cell, no table and no spacer.
				*cell = text(u32::from(word[0]));
				filled.last = char::from(word[0]);
				filled.last_col = col;
				col += 1;
				at += 1;
				continue;
			}
			// Three bytes (most of the BMP: CJK, kana, Hangul) take a branch
			// the predictor runs ahead with, so the next character's load
			// need not wait for this one's length to be computed.
			let (c, len) = if word[0] >> 4 == 0xe {
				let cp = u32::from(word[0] & 0x0f) << 12
					| u32::from(word[1] & 0x3f) << 6
					| u32::from(word[2] & 0x3f);
				(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER), 3)
			} else {
				decode_word(word)
			};
			let width = simple_width(c);
			match (width, next) {
				(0, _) | (2, None) => break,
				(_, Some(next)) => {
					*cell = text(c as u32 | u32::from(width >> 1) << WIDTH_SHIFT);
					*next = spacer;
				},
				(_, None) => *cell = text(c as u32),
			}
			filled.last = c;
			filled.last_col = col;
			col += usize::from(width);
			at += len;
		}
		if col > start
			&& let Some(cell) = words.get_mut(col)
		{
			// The spacer after a narrow last character.
			*cell = bytemuck::cast(Cell::BLANK);
		}
		// What stopped the run (a character that is not simple, the row's
		// end) stops the checking loop below as well, which would read the
		// cells a blank row may have left stale.
		filled.bytes = at;
		filled.end = col;
		return filled;
	}
	while let Some(&lead) = bytes.get(at) {
		if lead < 0x80 {
			// Printable ASCII: simple and one cell.
			let Some(cell) = words.get_mut(col).filter(|cell| !is_occupied(cell)) else {
				break;
			};
			*cell = text(u32::from(lead));
			filled.last_col = col;
			col += 1;
			at += 1;
			filled.last = char::from(lead);
			continue;
		}
		let (c, len) = decode_utf8(bytes, at);
		match simple_width(c) {
			1 => {
				let Some(cell) = words.get_mut(col).filter(|cell| !is_occupied(cell)) else {
					break;
				};
				*cell = text(c as u32);
				filled.last_col = col;
				col += 1;
			},
			2 => {
				let Some([cell, next, after @ ..]) = words.get_mut(col..) else {
					break;
				};
				if is_occupied(cell) || is_occupied(next) || after.first().is_some_and(is_occupied) {
					break;
				}
				*cell = text(c as u32 | 1 << WIDTH_SHIFT);
				*next = spacer;
				filled.last_col = col;
				col += 2;
			},
			_ => break,
		}
		at += len;
		filled.last = c;
	}
	filled.bytes = at;
	filled.end = col;
	filled
}

/// Writes the simple two-cell characters leading the valid UTF-8 `bytes`
/// ([`xutf::wide_run`]) into blank `cells`, as many as fit, a cell and its
/// spacer each; `text` makes a cell of the given bits. Returns the last
/// character written and how many were, or `None` when the bytes do not
/// start with one or no cell pair is left.
fn fill_wide_run(
	cells: &mut [[u64; 3]],
	bytes: &[u8],
	text: impl Fn(u32) -> [u64; 3],
	spacer: [u64; 3],
) -> Option<(char, usize)> {
	let (pairs, _) = cells.as_chunks_mut::<2>();
	if pairs.is_empty() {
		return None;
	}
	let mut points = [0; xutf::WIDE_RUN];
	let count = xutf::wide_run(bytes, &mut points).min(pairs.len());
	if count == 0 {
		return None;
	}
	let points = &points[..count];
	let last = char::from_u32(u32::from(points[count - 1]))?;
	for (pair, &point) in pairs.iter_mut().zip(points) {
		*pair = [text(u32::from(point) | 1 << WIDTH_SHIFT), spacer];
	}
	Some((last, count))
}

/// The character starting the valid UTF-8 in `word` (which may go on past it)
/// and its length, without a branch on the length.
#[inline(always)]
fn decode_word(word: [u8; 4]) -> (char, usize) {
	let bits = u32::from_be_bytes(word);
	let ones = word[0].leading_ones();
	let len = ones + u32::from(ones == 0);
	// All four bytes as if they made one character, then the bytes past the
	// character shifted out: the lead byte keeps 7, 5, 4 or 3 bits.
	let all = (bits >> 24 & 0x7f >> ones) << 18
		| (bits >> 16 & 0x3f) << 12
		| (bits >> 8 & 0x3f) << 6
		| bits & 0x3f;
	let cp = all >> (6 * (4 - len));
	(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER), len as usize)
}

/// The character starting at `at` in the valid UTF-8 `bytes`, not ASCII, and
/// its length.
#[inline(always)]
fn decode_utf8(bytes: &[u8], at: usize) -> (char, usize) {
	let lead = u32::from(bytes[at]);
	let cont = |i: usize| u32::from(bytes[at + i] & 0x3f);
	let (cp, len) = if lead < 0xe0 {
		((lead & 0x1f) << 6 | cont(1), 2)
	} else if lead < 0xf0 {
		((lead & 0x0f) << 12 | cont(1) << 6 | cont(2), 3)
	} else {
		((lead & 0x07) << 18 | cont(1) << 12 | cont(2) << 6 | cont(3), 4)
	};
	(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER), len)
}

/// How many of `cells` lead with the first one's pen, hyperlink, mark and
/// plainness ([`Cell::is_plain`]): one segment of a packed line
/// (`screen/pack.rs`). Compares whole words.
pub(crate) fn segment_len(cells: &[Cell]) -> usize {
	let words: &[[u64; 3]] = bytemuck::cast_slice(cells);
	let Some(first) = words.first() else {
		return 0;
	};
	// Everything but the character and its width; the link alone of the last
	// word.
	let shape: [u64; 3] = bytemuck::cast(Cell { bits: CHAR_MASK | WIDTH_MASK, ..Cell::BLANK });
	let link: [u64; 3] = bytemuck::cast(Cell { link: u16::MAX, ..Cell::BLANK });
	let complex: [u64; 3] =
		bytemuck::cast(Cell { bits: WIDTH_MASK, extra: u16::MAX, block: u32::MAX, ..Cell::BLANK });
	let plain = |w: &[u64; 3]| (w[0] & complex[0]) | (w[2] & complex[2]) == 0;
	let key = |w: &[u64; 3]| (w[0] & !shape[0], w[1], w[2] & link[2], plain(w));
	let first = key(first);
	words
		.iter()
		.position(|w| key(w) != first)
		.unwrap_or(words.len())
}

/// Appends the UTF-8 characters of the leading plain segment of `cells`
/// (all consecutive plain cells sharing the first cell's style, hyperlink
/// and mark) to `out`, returning `(cell_count, byte_len)`.
///
/// The caller guarantees `cells` is non-empty and `cells[0].is_plain()`.
pub(crate) fn push_plain_segment(cells: &[Cell], out: &mut Vec<u8>) -> (usize, usize) {
	let words: &[[u64; 3]] = bytemuck::cast_slice(cells);
	let first = words[0];
	let low_mask: [u64; 3] = bytemuck::cast(Cell { bits: 0x7f, ..Cell::BLANK });
	let char_mask: [u64; 3] = bytemuck::cast(Cell { bits: CHAR_MASK, ..Cell::BLANK });
	let plain_mask = !char_mask[0];
	let plain_key = first[0] & plain_mask;
	let k1 = first[1];
	let k2 = first[2];
	let start_len = out.len();
	let mut i = 0;

	if first[0] & (char_mask[0] & !low_mask[0]) == 0 {
		let ascii_mask = !low_mask[0];
		let ascii_key = first[0] & ascii_mask;
		out.reserve(words.len());
		let dst = out.as_mut_ptr().wrapping_add(start_len);
		// Cell 0 already matches; emit it immediately and check cell 1 before
		// paying NEON vector setup on 1-cell styled segments.
		// SAFETY: `out` has reserved at least `words.len() >= 1` bytes.
		unsafe {
			*dst = cells[0].bits as u8;
		}
		i = 1;
		#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
		if words.len() >= 5
			&& (words[1][0] & ascii_mask) == ascii_key
			&& words[1][1] == k1
			&& words[1][2] == k2
		{
			// SAFETY: NEON is enabled; `words` has `words.len()` cells of 3
			// `u64`s each and `out` has reserved at least `words.len()` bytes
			// past `start_len`.
			unsafe {
				use std::arch::aarch64::*;

				let ptr = words.as_ptr().cast::<u64>();
				// Two 24-byte cells span three contiguous 128-bit vectors:
				//   a = [c0.w0, c0.w1], b = [c0.w2, c1.w0], c = [c1.w1, c1.w2].
				// Process 8 cells (192 bytes) per iteration with a single
				// horizontal check and a single 8-byte store via `vtbl` byte
				// extraction, then fall through to a 4-cell step.
				let vk0 = vcombine_u64(vdup_n_u64(ascii_key), vdup_n_u64(k1));
				let vk1 = vcombine_u64(vdup_n_u64(k2), vdup_n_u64(ascii_key));
				let vk2 = vcombine_u64(vdup_n_u64(k1), vdup_n_u64(k2));
				let vm0 = vcombine_u64(vdup_n_u64(ascii_mask), vdup_n_u64(u64::MAX));
				let vm1 = vcombine_u64(vdup_n_u64(u64::MAX), vdup_n_u64(ascii_mask));

				while i + 8 <= words.len() {
					let p = ptr.add(i * 3);
					let a0 = vld1q_u64(p);
					let b0 = vld1q_u64(p.add(2));
					let c0 = vld1q_u64(p.add(4));
					let a1 = vld1q_u64(p.add(6));
					let b1 = vld1q_u64(p.add(8));
					let c1 = vld1q_u64(p.add(10));
					let a2 = vld1q_u64(p.add(12));
					let b2 = vld1q_u64(p.add(14));
					let c2 = vld1q_u64(p.add(16));
					let a3 = vld1q_u64(p.add(18));
					let b3 = vld1q_u64(p.add(20));
					let c3 = vld1q_u64(p.add(22));

					// Reduce pairs with bit-select/xor before masking.
					let d0 = vorrq_u64(
						vandq_u64(veorq_u64(a0, vk0), vm0),
						vorrq_u64(vandq_u64(veorq_u64(b0, vk1), vm1), veorq_u64(c0, vk2)),
					);
					let d1 = vorrq_u64(
						vandq_u64(veorq_u64(a1, vk0), vm0),
						vorrq_u64(vandq_u64(veorq_u64(b1, vk1), vm1), veorq_u64(c1, vk2)),
					);
					let d2 = vorrq_u64(
						vandq_u64(veorq_u64(a2, vk0), vm0),
						vorrq_u64(vandq_u64(veorq_u64(b2, vk1), vm1), veorq_u64(c2, vk2)),
					);
					let d3 = vorrq_u64(
						vandq_u64(veorq_u64(a3, vk0), vm0),
						vorrq_u64(vandq_u64(veorq_u64(b3, vk1), vm1), veorq_u64(c3, vk2)),
					);
					let diff = vorrq_u64(vorrq_u64(d0, d1), vorrq_u64(d2, d3));
					let collapsed = vorr_u64(vget_low_u64(diff), vget_high_u64(diff));
					if vget_lane_u64::<0>(collapsed) != 0 {
						break;
					}
					let w01 = vcombine_u64(vget_low_u64(a0), vget_high_u64(b0));
					let w23 = vcombine_u64(vget_low_u64(a1), vget_high_u64(b1));
					let w45 = vcombine_u64(vget_low_u64(a2), vget_high_u64(b2));
					let w67 = vcombine_u64(vget_low_u64(a3), vget_high_u64(b3));
					let u32_lo = vuzp1q_u32(vreinterpretq_u32_u64(w01), vreinterpretq_u32_u64(w23));
					let u32_hi = vuzp1q_u32(vreinterpretq_u32_u64(w45), vreinterpretq_u32_u64(w67));
					let u16s = vuzp1q_u16(vreinterpretq_u16_u32(u32_lo), vreinterpretq_u16_u32(u32_hi));
					let bytes = vmovn_u16(u16s);
					vst1_u8(dst.add(i), bytes);
					i += 8;
				}
				while i + 4 <= words.len() {
					let p = ptr.add(i * 3);
					let a0 = vld1q_u64(p);
					let b0 = vld1q_u64(p.add(2));
					let c0 = vld1q_u64(p.add(4));
					let a1 = vld1q_u64(p.add(6));
					let b1 = vld1q_u64(p.add(8));
					let c1 = vld1q_u64(p.add(10));
					let d0 = vorrq_u64(
						vandq_u64(veorq_u64(a0, vk0), vm0),
						vorrq_u64(vandq_u64(veorq_u64(b0, vk1), vm1), veorq_u64(c0, vk2)),
					);
					let d1 = vorrq_u64(
						vandq_u64(veorq_u64(a1, vk0), vm0),
						vorrq_u64(vandq_u64(veorq_u64(b1, vk1), vm1), veorq_u64(c1, vk2)),
					);
					let diff = vorrq_u64(d0, d1);
					let collapsed = vorr_u64(vget_low_u64(diff), vget_high_u64(diff));
					if vget_lane_u64::<0>(collapsed) != 0 {
						break;
					}
					let w01 = vcombine_u64(vget_low_u64(a0), vget_high_u64(b0));
					let w23 = vcombine_u64(vget_low_u64(a1), vget_high_u64(b1));
					let u32s = vuzp1q_u32(vreinterpretq_u32_u64(w01), vreinterpretq_u32_u64(w23));
					let u16s = vmovn_u32(u32s);
					let bytes = vmovn_u16(vcombine_u16(u16s, u16s));
					let packed = vget_lane_u32::<0>(vreinterpret_u32_u8(bytes));
					dst.add(i).cast::<u32>().write_unaligned(packed);
					i += 4;
				}
			}
		}

		while i < words.len() {
			let w = words[i];
			if ((w[0] ^ ascii_key) & ascii_mask) | (w[1] ^ k1) | (w[2] ^ k2) != 0 {
				break;
			}
			// SAFETY: `out` has reserved `words.len()` bytes past `start_len`
			// and `i < words.len()`.
			unsafe {
				*dst.add(i) = cells[i].bits as u8;
			}
			i += 1;
		}
		// SAFETY: every byte in `start_len..start_len + i` was written above.
		unsafe {
			out.set_len(start_len + i);
		}
		if i == words.len()
			|| ((words[i][0] ^ plain_key) & plain_mask) | (words[i][1] ^ k1) | (words[i][2] ^ k2) != 0
		{
			return (i, i);
		}
	}

	let rem = words.len() - i;
	out.reserve(rem * 4);
	let mut cur = out.len();
	let base = out.as_mut_ptr();
	// SAFETY: `out` has reserved at least `rem * 4` bytes past `cur`, and each
	// cell emits at most 4 UTF-8 bytes.
	unsafe {
		while i < words.len() {
			let w = words[i];
			if (w[0] & plain_mask) != plain_key || w[1] != k1 || w[2] != k2 {
				break;
			}
			let cp = cells[i].bits & CHAR_MASK;
			if cp < 0x80 {
				*base.add(cur) = cp as u8;
				cur += 1;
			} else if cp < 0x800 {
				*base.add(cur) = 0xc0 | (cp >> 6) as u8;
				*base.add(cur + 1) = 0x80 | (cp & 0x3f) as u8;
				cur += 2;
			} else if cp < 0x10000 {
				*base.add(cur) = 0xe0 | (cp >> 12) as u8;
				*base.add(cur + 1) = 0x80 | ((cp >> 6) & 0x3f) as u8;
				*base.add(cur + 2) = 0x80 | (cp & 0x3f) as u8;
				cur += 3;
			} else {
				*base.add(cur) = 0xf0 | (cp >> 18) as u8;
				*base.add(cur + 1) = 0x80 | ((cp >> 12) & 0x3f) as u8;
				*base.add(cur + 2) = 0x80 | ((cp >> 6) & 0x3f) as u8;
				*base.add(cur + 3) = 0x80 | (cp & 0x3f) as u8;
				cur += 4;
			}
			i += 1;
		}
		out.set_len(cur);
	}
	(i, cur - start_len)
}

/// Whether `cells` begins with a plain `(Wide, Spacer)` pair sharing style,
/// hyperlink and mark (no combining marks, multicell block, or non-zero spacer
/// character).
pub(crate) fn is_wide_pair(cells: &[Cell]) -> bool {
	let [wide, _, ..] = cells else {
		return false;
	};
	let words: &[[u64; 3]] = bytemuck::cast_slice(&cells[..2]);
	let char_width: [u64; 3] = bytemuck::cast(Cell { bits: CHAR_MASK | WIDTH_MASK, ..Cell::BLANK });
	let spacer_bits: [u64; 3] = bytemuck::cast(Cell { bits: 2 << WIDTH_SHIFT, ..Cell::BLANK });
	let complex: [u64; 3] = bytemuck::cast(Cell { extra: u16::MAX, block: u32::MAX, ..Cell::BLANK });
	wide.width() == Width::Wide
		&& (words[0][2] & complex[2]) == 0
		&& words[1][0] == ((words[0][0] & !char_width[0]) | spacer_bits[0])
		&& words[1][1] == words[0][1]
		&& words[1][2] == words[0][2]
}

/// Appends the UTF-8 characters of the leading run of plain `(Wide, Spacer)`
/// pairs sharing the first pair's style, hyperlink and mark to `out`, returning
/// `(cell_count, byte_len)`.
///
/// The caller guarantees [`is_wide_pair`] holds for `cells`.
pub(crate) fn push_wide_segment(cells: &[Cell], out: &mut Vec<u8>) -> (usize, usize) {
	let words: &[[u64; 3]] = bytemuck::cast_slice(cells);
	let first = words[0];
	let char_mask: [u64; 3] = bytemuck::cast(Cell { bits: CHAR_MASK, ..Cell::BLANK });
	let char_width: [u64; 3] = bytemuck::cast(Cell { bits: CHAR_MASK | WIDTH_MASK, ..Cell::BLANK });
	let spacer_bits: [u64; 3] = bytemuck::cast(Cell { bits: 2 << WIDTH_SHIFT, ..Cell::BLANK });
	let wide_mask = !char_mask[0];
	let wide_key = first[0] & wide_mask;
	let spacer_w0 = (first[0] & !char_width[0]) | spacer_bits[0];
	let k1 = first[1];
	let k2 = first[2];
	let start_len = out.len();
	let max_pairs = words.len() / 2;
	out.reserve(max_pairs * 4);
	let mut cur = start_len;
	let base = out.as_mut_ptr();
	let mut i = 0;
	// SAFETY: `out` has reserved `max_pairs * 4` bytes past `start_len`, and
	// each wide pair emits at most 4 UTF-8 bytes; every stored cell holds a
	// valid Unicode scalar value (`0..0xd800` or `0xe000..=0x10ffff`).
	unsafe {
		while i + 1 < words.len() {
			let w = words[i];
			let s = words[i + 1];
			if (w[0] & wide_mask) != wide_key
				|| w[1] != k1
				|| w[2] != k2
				|| s[0] != spacer_w0
				|| s[1] != k1
				|| s[2] != k2
			{
				break;
			}
			let cp = cells[i].bits & CHAR_MASK;
			if (0x800..0x10000).contains(&cp) {
				*base.add(cur) = 0xe0 | (cp >> 12) as u8;
				*base.add(cur + 1) = 0x80 | ((cp >> 6) & 0x3f) as u8;
				*base.add(cur + 2) = 0x80 | (cp & 0x3f) as u8;
				cur += 3;
			} else if cp >= 0x10000 {
				*base.add(cur) = 0xf0 | (cp >> 18) as u8;
				*base.add(cur + 1) = 0x80 | ((cp >> 12) & 0x3f) as u8;
				*base.add(cur + 2) = 0x80 | ((cp >> 6) & 0x3f) as u8;
				*base.add(cur + 3) = 0x80 | (cp & 0x3f) as u8;
				cur += 4;
			} else if cp >= 0x80 {
				*base.add(cur) = 0xc0 | (cp >> 6) as u8;
				*base.add(cur + 1) = 0x80 | (cp & 0x3f) as u8;
				cur += 2;
			} else {
				*base.add(cur) = cp as u8;
				cur += 1;
			}
			i += 2;
		}
		out.set_len(cur);
	}
	(i, cur - start_len)
}

/// The continuation text of a row's clusters ([`Line::extra`]) shares a
/// buffer, so clusters cost no allocation each and the last grows in place.
#[derive(Clone, Debug)]
struct Extras {
	/// The texts, including overwritten ones and base bytes between spans
	/// from a [`Line::write_clusters`] run.
	text:  String,
	/// Each text's byte range in `text`; cells index this (1-based).
	spans: Vec<(u32, u32)>,
	/// The column of the cell the newest text was given to
	/// ([`Line::push_extra`]); `usize::MAX` when unknown.
	owner: usize,
}

impl Default for Extras {
	fn default() -> Self {
		Self { text: String::new(), spans: Vec::new(), owner: usize::MAX }
	}
}

impl Extras {
	/// Text `index` (0-based).
	fn get(&self, index: usize) -> Option<&str> {
		let &(start, end) = self.spans.get(index)?;
		self.text.get(start as usize..end as usize)
	}

	/// Adds `text`, followed by `c` when given, as the newest text.
	fn push(&mut self, text: &str, c: Option<char>) {
		let start = self.text.len();
		self.text.push_str(text);
		if let Some(c) = c {
			self.text.push(c);
		}
		self.spans.push((start as u32, self.text.len() as u32));
	}

	/// Adds a copy of the text in byte range `span` (none: empty) followed by
	/// `more` as the newest text.
	fn push_from(&mut self, span: Option<(u32, u32)>, more: &str) {
		let start = self.text.len();
		if let Some((from, to)) = span {
			self.text.extend_from_within(from as usize..to as usize);
		}
		self.text.push_str(more);
		self.spans.push((start as u32, self.text.len() as u32));
	}

	/// Appends `more` to the newest text, which ends the buffer.
	fn extend_last(&mut self, more: &str) {
		self.text.push_str(more);
		if let Some(span) = self.spans.last_mut() {
			span.1 = self.text.len() as u32;
		}
	}

	/// Forgets every text, keeping the buffers.
	fn clear(&mut self) {
		self.text.clear();
		self.spans.clear();
		self.owner = usize::MAX;
	}

	/// Whether there are no texts.
	const fn is_empty(&self) -> bool {
		self.spans.is_empty()
	}
}

/// Shell-integration role of a row (OSC 133).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Prompt {
	/// No mark.
	#[default]
	None,
	/// The row starts a prompt (`OSC 133;A`).
	Start,
	/// The row starts a secondary (continuation) prompt (`OSC 133;A;k=s`).
	Secondary,
	/// The row starts command output (`OSC 133;C`).
	Output,
}

/// Next per-row content stamp allocated lazily on draw (0 means dirty).
static NEXT_LINE_STAMP: AtomicU32 = AtomicU32::new(1);

/// Returns a fresh non-zero line stamp.
fn next_line_stamp() -> u32 {
	loop {
		let next = NEXT_LINE_STAMP.fetch_add(1, Ordering::Relaxed);
		if next != 0 {
			return next;
		}
	}
}

/// Bit mask for the cell length inside [`Line::len`]; all ones means the full
/// buffer.
const LINE_LEN_MASK: u32 = (1 << 31) - 1;
/// Flag bit in [`Line::len`]: some cell of the row may carry a non-zero
/// hyperlink id.
const LINE_HAS_LINKS: u32 = 1 << 31;

/// One grid row.
pub struct Line {
	/// The row's cells (as many as the grid had columns when last touched),
	/// the first [`Line::len`] of them; any after those are left over from a
	/// [`Line::truncate`] and kept only so the buffer is cheap to reuse.
	/// Behind an `UnsafeCell` so a read through a shared borrow can blank
	/// the stale cells first ([`Line::buffer`]).
	cells:       UnsafeCell<Vec<Cell>>,
	/// Cells `stale.0..stale.1` outside the row's written window
	/// ([`Line::window`]) read as [`Cell::BLANK`] but still hold what the row
	/// had before [`Line::reset`] or [`Line::from_buffer`] blanked it without
	/// rewriting them, so a row output scrolls through between two reads is
	/// written once, not twice. The first read of the row's cells
	/// ([`Line::cells`]) blanks the visible ones; writes grow the window over
	/// them instead, blanking only the stale cells a window grown past a gap
	/// would take in ([`Line::settle`]). Empty when every cell holds what it
	/// reads as.
	stale:       Slot<(u16, u16)>,
	/// Low 31 bits: how many of `cells` the row has (`LINE_LEN_MASK` for all
	/// of them). Top bit ([`LINE_HAS_LINKS`]): whether a cell may carry a
	/// hyperlink id.
	len:         u32,
	/// Every cell from this index on reads as [`Cell::BLANK`]: a bound the
	/// writes that know what they write keep ([`Line::set`],
	/// [`Line::write_ascii`]), and that any other mutable access gives up
	/// ([`Line::cells_mut`]), so [`Line::content_len`] need not read a row's
	/// blank end.
	blank_from:  u32,
	/// Per-row content stamp: 0 means dirty since last draw; stamped lazily
	/// on read so unchanged rows skip `Screen::line_runs`.
	stamp:       Slot<u32>,
	/// Every cell before this index reads as [`Cell::BLANK`]: the lower bound
	/// the same writes keep, 0 once any other mutable access gives it up, so
	/// [`Line::reset`] need not rewrite a row's blank start (text a linefeed
	/// left mid-row).
	blank_to:    u16,
	/// Continuation text of the row's clusters, indexed by [`Cell`]s (1-based).
	/// Overwritten cells leave their entry behind; [`Line::set_extra`]
	/// compacts once those outnumber the row's cells.
	extras:      Option<Box<Extras>>,
	/// Whether the text continues on the next row (autowrap, not a newline).
	pub wrapped: bool,
	/// Shell-integration mark.
	pub prompt:  Prompt,
	/// The TSP surface this row anchors: its block is drawn in the row's
	/// place, and the row never joins, splits or holds text.
	pub surface: Option<SurfaceId>,
	/// The shell prompt bar drawn above the row ([`crate::prompt_bar`]): the
	/// prompt's information line, laid out by the terminal in a block of its
	/// own. The row keeps its text (the prompt's input line).
	pub bar:     Option<RowBar>,
}

impl Clone for Line {
	fn clone(&self) -> Self {
		Self {
			cells:      UnsafeCell::new(self.buffer().clone()),
			stale:      Slot::default(),
			len:        self.len,
			blank_from: self.blank_from,
			stamp:      Slot::new(self.stamp.get()),
			blank_to:   self.blank_to,
			extras:     self.extras.clone(),
			wrapped:    self.wrapped,
			prompt:     self.prompt,
			surface:    self.surface,
			bar:        self.bar.clone(),
		}
	}
}

impl fmt::Debug for Line {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Line")
			.field("cells", self.buffer())
			.field("len", &self.len)
			.field("blank_from", &self.blank_from)
			.field("blank_to", &self.blank_to)
			.field("extras", &self.extras)
			.field("wrapped", &self.wrapped)
			.field("prompt", &self.prompt)
			.field("surface", &self.surface)
			.field("bar", &self.bar)
			.finish()
	}
}

impl PartialEq for Line {
	/// Rows are equal when they read the same: extras compare by text, not
	/// by where the row keeps them.
	fn eq(&self, other: &Self) -> bool {
		self.wrapped == other.wrapped
			&& self.prompt == other.prompt
			&& self.surface == other.surface
			&& self.bar == other.bar
			&& self.cells().len() == other.cells().len()
			&& self.cells().iter().zip(other.cells()).all(|(a, b)| {
				let (extra_a, extra_b) = (self.extra_of(*a), other.extra_of(*b));
				Cell { extra: 0, ..*a } == Cell { extra: 0, ..*b } && extra_a == extra_b
			})
	}
}

impl Eq for Line {}

impl Default for Line {
	fn default() -> Self {
		Self {
			cells:      UnsafeCell::default(),
			stale:      Slot::default(),
			len:        LINE_LEN_MASK,
			blank_from: 0,
			stamp:      Slot::new(0),
			blank_to:   u16::MAX,
			extras:     None,
			wrapped:    false,
			prompt:     Prompt::None,
			surface:    None,
			bar:        None,
		}
	}
}

impl Line {
	/// A blank row of `cols` cells with background `bg`.
	pub(crate) fn blank(cols: usize, bg: Color) -> Self {
		let cell = Cell::blank(bg);
		if cell == Cell::BLANK {
			// All zeros: one zeroed allocation, not a store per cell.
			return Self { cells: UnsafeCell::new(bytemuck::zeroed_vec(cols)), ..Self::default() };
		}
		Self {
			cells: UnsafeCell::new(vec![cell; cols]),
			blank_from: u32::try_from(cols).unwrap_or(u32::MAX),
			blank_to: 0,
			..Self::default()
		}
	}

	/// A row of `cells` (holding no continuation text).
	pub(crate) fn from_cells(cells: Vec<Cell>) -> Self {
		let has_links = cells.iter().any(|cell| cell.link() != 0);
		let len = LINE_LEN_MASK | if has_links { LINE_HAS_LINKS } else { 0 };
		Self {
			len,
			blank_from: u32::try_from(cells.len()).unwrap_or(u32::MAX),
			blank_to: 0,
			cells: UnsafeCell::new(cells),
			..Self::default()
		}
	}

	/// A row of `cells` whose first `dirty` may not be [`Cell::BLANK`]
	/// (a buffer [`Line::into_buffer`] gave up), lazily blanked via
	/// [`Line::stale`] so streaming writes overwrite it without a prior zero
	/// fill.
	pub(crate) fn from_buffer(mut cells: Vec<Cell>, dirty: usize) -> Self {
		let dirty = dirty.min(cells.len());
		let stale = match u16::try_from(dirty) {
			Ok(to) if to > 0 => Slot::new((0, to)),
			_ => {
				if dirty > 0 {
					bytemuck::fill_zeroes(&mut cells[..dirty]);
				}
				Slot::default()
			},
		};
		Self { cells: UnsafeCell::new(cells), stale, ..Self::default() }
	}

	/// The row's cell buffer, every one of its cells (whatever the row's
	/// length), and how many of them may not be [`Cell::BLANK`].
	pub(crate) fn into_buffer(self) -> (Vec<Cell>, usize) {
		let stale_end = usize::from(self.stale.get().1);
		let blank_from = self.blank_from();
		let cells = self.cells.into_inner();
		let dirty = blank_from.min(cells.len()).max(stale_end);
		(cells, dirty)
	}

	/// Whether any cell of the row may carry a non-zero hyperlink id.
	pub(crate) const fn has_links(&self) -> bool {
		self.len & LINE_HAS_LINKS != 0
	}

	/// Records whether the row may carry any non-zero hyperlink id.
	pub(crate) const fn set_has_links(&mut self, has_links: bool) {
		if has_links {
			self.len |= LINE_HAS_LINKS;
		} else {
			self.len &= !LINE_HAS_LINKS;
		}
	}

	/// Sets the row's length bound while preserving [`LINE_HAS_LINKS`].
	fn set_len(&mut self, len: usize) {
		let clamped = u32::try_from(len).map_or(LINE_LEN_MASK, |v| v.min(LINE_LEN_MASK));
		self.len = (self.len & LINE_HAS_LINKS) | clamped;
	}

	/// The cells written since the row was last blank, as its blank bounds
	/// have them: every one holds what it reads as. Empty when none were.
	fn window(&self) -> Range<usize> {
		usize::from(self.blank_to)..self.blank_from()
	}

	/// Upper bound of written cells (`usize::MAX` when unknown).
	const fn blank_from(&self) -> usize {
		if self.blank_from == u32::MAX {
			usize::MAX
		} else {
			self.blank_from as usize
		}
	}

	/// Sets `blank_from` to `col`, clamping past `u32::MAX` to unknown.
	fn set_blank_from(&mut self, col: usize) {
		self.blank_from = u32::try_from(col).unwrap_or(u32::MAX);
	}

	/// Extends `blank_from` to at least `col` when known.
	fn grow_blank_from(&mut self, col: usize) {
		if self.blank_from != u32::MAX {
			self.set_blank_from(self.blank_from().max(col));
		}
	}

	/// Copies the display cells only: not the shell prompt, bar or surface
	/// handle. Reuse the destination row's allocation on streamed updates.
	pub(crate) fn mirror_cells(&mut self, source: &Self) {
		let stamp = source.stamp();
		if self.stamp.get() == stamp && self.wrapped == source.wrapped {
			return;
		}
		let cells = self.cells.get_mut();
		cells.clear();
		cells.extend_from_slice(source.cells());
		self.len = LINE_LEN_MASK | (source.len & LINE_HAS_LINKS);
		self.stale.set((0, 0));
		self.blank_to = source.blank_to;
		self.blank_from = source.blank_from;
		self.extras.clone_from(&source.extras);
		self.wrapped = source.wrapped;
		self.stamp.set(stamp);
	}

	/// Per-row content stamp: stable while unchanged, fresh after any write.
	pub(crate) fn stamp(&self) -> u32 {
		let g = self.stamp.get();
		if g != 0 {
			return g;
		}
		let next = next_line_stamp();
		self.stamp.set(next);
		next
	}

	/// Marks this row dirty so the next draw assigns a fresh stamp.
	pub(crate) fn invalidate(&self) {
		self.stamp.set(0);
	}

	/// The stale span ([`Line::stale`]).
	fn stale_span(&self) -> Range<usize> {
		let (from, to) = self.stale.get();
		usize::from(from)..usize::from(to)
	}

	/// Whether cell `col` is stale: in the stale span, outside the window.
	fn is_stale(&self, col: usize) -> bool {
		self.stale_span().contains(&col) && !self.window().contains(&col)
	}

	/// Blanks the cells of `range` that are stale, `range` lying outside the
	/// window.
	fn blank_stale(cells: &mut [Cell], stale: Range<usize>, range: Range<usize>) {
		let range = range.start.max(stale.start)..range.end.min(stale.end);
		if !range.is_empty() {
			// `Cell::BLANK` is all zeros.
			bytemuck::fill_zeroes(&mut cells[range]);
		}
	}

	/// Blanks every stale cell of `cells`, those of `stale` outside
	/// `window`.
	fn blank_all_stale(cells: &mut [Cell], stale: Range<usize>, window: Range<usize>) {
		if window.is_empty() {
			Self::blank_stale(cells, stale.clone(), stale);
		} else {
			Self::blank_stale(cells, stale.clone(), stale.start..window.start);
			Self::blank_stale(cells, stale.clone(), window.end..stale.end);
		}
	}

	/// Blanks the stale cells in `range` (`range` lying outside `window`)
	/// directly through the cell buffer's raw pointer so no `&mut [Cell]`
	/// overlaps cells already borrowed from `window` or `0..width`.
	///
	/// # Safety
	/// No reference to any cell in `stale ∩ range` may be alive, and no
	/// `&Vec<Cell>` to `self.cells` may be alive.
	unsafe fn blank_stale_raw(&self, stale: Range<usize>, range: Range<usize>) {
		// SAFETY: caller guarantees no `&Vec<Cell>` is alive; we borrow the
		// `Vec` header only long enough to read its heap pointer and length.
		let (ptr, len) = unsafe {
			let cells = &mut *self.cells.get();
			(cells.as_mut_ptr(), cells.len())
		};
		let start = range.start.max(stale.start).min(len);
		let end = range.end.min(stale.end).min(len);
		if start < end {
			// SAFETY: `start..end` is in bounds of the allocation, disjoint
			// from every live `&[Cell]` borrow (outside `window` and inside
			// `stale`), and `Cell::BLANK` is all zeros.
			let slice = unsafe { std::slice::from_raw_parts_mut(ptr.add(start), end - start) };
			bytemuck::fill_zeroes(slice);
		}
	}

	/// Blanks every stale cell in `stale` outside `window` without creating a
	/// mutable reference over non-stale cells.
	///
	/// # Safety
	/// No reference to any cell in `stale \ window` may be alive, and no
	/// `&Vec<Cell>` to `self.cells` may be alive.
	unsafe fn blank_all_stale_raw(&self, stale: Range<usize>, window: Range<usize>) {
		if window.is_empty() {
			// SAFETY: forwarded from caller.
			unsafe { self.blank_stale_raw(stale.clone(), stale) };
		} else {
			// SAFETY: forwarded from caller (`stale.start..window.start` and
			// `window.end..stale.end` are both outside `window`).
			unsafe {
				let end = stale.end;
				self.blank_stale_raw(stale.clone(), stale.start..window.start);
				self.blank_stale_raw(stale, window.end..end);
			}
		}
	}

	/// The cell buffer with every cell holding what it reads as: the stale
	/// ones ([`Line::stale`]) are blanked first.
	fn buffer(&self) -> &Vec<Cell> {
		let stale = self.stale_span();
		if !stale.is_empty() {
			// SAFETY: `Line` is not `Sync`. No `&Vec<Cell>` is alive because
			// only `buffer()` creates one, and it clears `stale` first. Every
			// live `&[Cell]` came from `packed_parts()` (inside `window`,
			// disjoint from `stale \ window`) or `cells()` (which already
			// settled `0..width` and advanced `stale.start >= width`, disjoint
			// from `stale`).
			unsafe { self.blank_all_stale_raw(stale, self.window()) };
			self.stale.set((0, 0));
		}
		// SAFETY: `stale` is now empty, so no subsequent `&self` call mutates
		// `self.cells`; `&mut self` cannot run while this shared borrow lives.
		unsafe { &*self.cells.get() }
	}

	/// Blanks the stale cells ([`Line::stale`]), for a change that reads,
	/// moves or rebounds cells without settling them.
	fn unstale(&mut self) {
		let stale = self.stale_span();
		if !stale.is_empty() {
			let window = self.window();
			Self::blank_all_stale(self.cells.get_mut(), stale, window);
			self.stale.set((0, 0));
		}
	}

	/// Settles the stale cells ([`Line::stale`]) for a change to `from..to`
	/// that will take it into the window: the stale cells between the window
	/// and it, which the grown window takes in, are blanked, and so are its
	/// own when the change reads them (`read`) rather than overwrites them.
	#[inline(always)]
	fn settle(&mut self, from: usize, to: usize, read: bool) {
		let (s_from, s_to) = self.stale.get();
		if s_from >= s_to || from >= to {
			return;
		}
		let bf = self.blank_from();
		let bt = usize::from(self.blank_to);
		if !read && (bt >= bf || (from <= bf && to >= bt)) {
			return;
		}
		if bt <= from && to <= bf {
			return;
		}
		self.settle_slow(usize::from(s_from)..usize::from(s_to), bt..bf, from, to, read);
	}

	/// Cold out-of-line path for [`Self::settle`] when stale cells outside
	/// `window` must be blanked before a read or non-contiguous write.
	#[cold]
	#[inline(never)]
	fn settle_slow(
		&mut self,
		stale: Range<usize>,
		window: Range<usize>,
		from: usize,
		to: usize,
		read: bool,
	) {
		let cells = self.cells.get_mut();
		if window.is_empty() {
			if read {
				Self::blank_stale(cells, stale, from..to);
			}
			return;
		}
		// The gap on either side, then the change's own cells outside the
		// window.
		Self::blank_stale(cells, stale.clone(), to..window.start);
		Self::blank_stale(cells, stale.clone(), window.end..from);
		if read {
			Self::blank_stale(cells, stale.clone(), from..to.min(window.start));
			Self::blank_stale(cells, stale, from.max(window.end)..to);
		}
	}

	/// Whether the whole range is in a known default-blank part of the row.
	pub(crate) fn known_blank(&self, from: usize, to: usize) -> bool {
		from >= self.blank_from() || to <= usize::from(self.blank_to)
	}

	/// The row's length as a cell count bound: `usize::MAX` for all of the
	/// buffer.
	const fn len_bound(&self) -> usize {
		let len = self.len & LINE_LEN_MASK;
		if len == LINE_LEN_MASK {
			usize::MAX
		} else {
			len as usize
		}
	}

	/// How many cells the row has, read without blanking any.
	fn width(&self) -> usize {
		// SAFETY: as in `Line::buffer`: no mutable borrow of the buffer is
		// alive, and this shared one ends here.
		let len = unsafe { (*self.cells.get()).len() };
		self.len_bound().min(len)
	}

	/// Bytes the row's cell buffer takes on the heap, its spare capacity
	/// included.
	pub(crate) fn heap_bytes(&self) -> usize {
		// SAFETY: as in `Line::buffer`: no mutable borrow of the buffer is
		// alive, and this shared one ends here.
		let capacity = unsafe { (*self.cells.get()).capacity() };
		capacity * size_of::<Cell>()
	}

	/// Decomposes the row into `(leading_blanks, window_cells, trailing_blanks)`
	/// without settling stale cells outside `window()`. Every cell in
	/// `0..leading_blanks` and after `window_cells` reads as [`Cell::BLANK`].
	pub(crate) fn packed_parts(&self) -> (usize, &[Cell], usize) {
		let width = self.width();
		let end = self.blank_from().min(width);
		let start = usize::from(self.blank_to).min(end);
		if start >= end {
			return (width, &[], 0);
		}
		// SAFETY: `Line` is not `Sync`, `start..end` lies inside `self.window()`
		// and `0..width <= vec.len()`, and no `&self` call writes to cells
		// inside `self.window()`. Creating the slice from `as_ptr()` avoids
		// borrowing stale cells outside `start..end`.
		let cells = unsafe {
			let ptr = (*self.cells.get()).as_ptr();
			std::slice::from_raw_parts(ptr.add(start), end - start)
		};
		(start, cells, width - end)
	}

	/// The row's cells, settling only stale cells within the visible length
	/// so a truncated tail stays unblanked for buffer reuse.
	pub(crate) fn cells(&self) -> &[Cell] {
		let width = self.width();
		let stale = self.stale_span();
		if !stale.is_empty() && stale.start < width {
			let visible = stale.start..stale.end.min(width);
			let window = self.window();
			if window.is_empty() || visible.start < window.start || visible.end > window.end {
				// SAFETY: `Line` is not `Sync`. No `&Vec<Cell>` is alive while
				// `stale` is non-empty. Any live `&[Cell]` from `packed_parts()`
				// lies inside `window`, disjoint from `visible \ window`; any
				// earlier `cells()` call already advanced `stale.start >= width`.
				unsafe { self.blank_all_stale_raw(visible, window) };
			}
			if stale.end > width {
				// `stale.end` comes from `u16`, so `width < stale.end <= u16::MAX`.
				self.stale.set((width as u16, stale.end as u16));
			} else {
				self.stale.set((0, 0));
			}
		}
		// SAFETY: `0..width` is in bounds of `self.cells` and contains no stale
		// cells (`stale.start >= width` or `stale` is empty), so no subsequent
		// `&self` call writes to `0..width` while this slice lives.
		unsafe {
			let ptr = (*self.cells.get()).as_ptr();
			std::slice::from_raw_parts(ptr, width)
		}
	}

	/// Cell `col` as it reads, leaving the row's stale cells
	/// ([`Line::stale`]) as they are: what the printing paths look at, a cell
	/// or two of rows output may scroll through unread. `None` past the row's
	/// end.
	pub(crate) fn get_cell(&self, col: usize) -> Option<Cell> {
		let width = self.width();
		if col >= width {
			return None;
		}
		if self.is_stale(col) {
			return Some(Cell::BLANK);
		}
		// SAFETY: `col < width <= vec.len()` and `col` is not stale, so it holds
		// its settled value and no `&self` call writes to it.
		Some(unsafe { *(*self.cells.get()).as_ptr().add(col) })
	}

	/// [`Line::get_cell`] within the row.
	///
	/// # Panics
	///
	/// When `col` is past the row's end.
	pub(crate) fn cell(&self, col: usize) -> Cell {
		let width = self.width();
		self
			.get_cell(col)
			.unwrap_or_else(|| panic!("column {col} past a row of {width}"))
	}

	/// Whether something was printed into one of the row's cells
	/// ([`Cell::is_blank`]), reading none of its blank end.
	pub(crate) fn has_text(&self) -> bool {
		let cells = self.cells();
		cells[..self.blank_from().min(cells.len())]
			.iter()
			.any(|c| !c.is_blank())
	}

	/// The row's cells for changing in any way; the row forgets where its
	/// blank end starts.
	pub(crate) fn cells_mut(&mut self) -> &mut Vec<Cell> {
		self.invalidate();
		self.own_len();
		self.set_has_links(true);
		self.blank_from = u32::MAX;
		self.blank_to = 0;
		self.cells.get_mut()
	}

	/// Notes cells from `col` on may have been written.
	fn touched(&mut self, col: usize) {
		// Columns fit 16 bits; a larger one only lowers the bound to 0.
		self.blank_to = self.blank_to.min(u16::try_from(col).unwrap_or(0));
	}

	/// Drops the cells past the row's length and blanks the stale ones, for
	/// changes to it.
	fn own_len(&mut self) {
		let len = self.len_bound();
		if len != usize::MAX {
			let new_len = {
				let cells = self.cells.get_mut();
				cells.truncate(len);
				cells.len()
			};
			let (from, to) = self.stale.get();
			let to = usize::from(to).min(new_len);
			if usize::from(from) < to {
				self.stale.set((from, to as u16));
			} else {
				self.stale.set((0, 0));
			}
			self.set_len(usize::MAX);
			if self.blank_from != u32::MAX {
				self.set_blank_from(self.blank_from().min(new_len));
			}
		}
		self.unstale();
	}

	/// Writes `cell` at `col`.
	pub(crate) fn set(&mut self, col: usize, cell: Cell) {
		self.dissolve_output_tab(col);
		self.invalidate();
		self.settle(col, col + 1, false);
		self.cells.get_mut()[col] = cell;
		if cell.link() != 0 {
			self.set_has_links(true);
		}
		self.written(col, cell);
	}

	/// Overwrites cells `from..to` with the erased cell `blank`. A default
	/// blank rewrites only the cells before the row's blank end, and moves the
	/// blank end back to `from` when the erase reaches it, so erasing a row
	/// that was erased since its last write rewrites nothing.
	pub(crate) fn erase(&mut self, from: usize, to: usize, blank: Cell) {
		self.invalidate();
		if blank != Cell::BLANK {
			if from >= to {
				return;
			}
			self.settle(from, to, false);
			self.cells.get_mut()[from..to].fill(blank);
			if blank.link() != 0 {
				self.set_has_links(true);
			}
			self.grow_blank_from(to);
			self.touched(from);
			return;
		}
		// Stale cells read as blanks already; blanking them again does no harm.
		let blank_from = self.blank_from();
		let cells = self.cells.get_mut();
		let dirty = blank_from.min(cells.len());
		if from < to.min(dirty) {
			// `Cell::BLANK` is all zeros.
			bytemuck::fill_zeroes(&mut cells[from..to.min(dirty)]);
		}
		if to >= dirty {
			let end = dirty.min(from);
			if end <= usize::from(self.blank_to) {
				// No written window remains. Its old start must not expose
				// stale cells in the gap before the next write.
				self.blank_from = 0;
				self.blank_to = u16::MAX;
			} else {
				self.set_blank_from(end);
			}
		}
	}

	/// Notes `cell` was written at `col`.
	fn written(&mut self, col: usize, cell: Cell) {
		if cell != Cell::BLANK {
			self.grow_blank_from(col + 1);
			self.touched(col);
		}
	}

	/// [`overwrite_ascii`] at `col`.
	pub(crate) fn write_ascii(&mut self, col: usize, bytes: &[u8], style: Style, link: u32) {
		self.invalidate();
		if bytes.is_empty() {
			return;
		}
		self.settle(col, col + bytes.len(), false);
		overwrite_ascii(&mut self.cells.get_mut()[col..], bytes, style, link);
		if link != 0 {
			self.set_has_links(true);
		}
		self.grow_blank_from(col + bytes.len());
		self.touched(col);
	}

	/// Writes copies of a narrow, non-blank text cell into `from..to`. Its
	/// old contents do not need settling: REP overwrites them whole.
	pub(crate) fn repeat_cell(&mut self, from: usize, to: usize, cell: Cell) {
		self.invalidate();
		if from >= to {
			return;
		}
		self.settle(from, to, false);
		let cells = &mut self.cells.get_mut()[from..to];
		if cells.len() < 32 {
			cells.fill(cell);
		} else {
			// Two 24-byte cells tile three vector stores. The setup pays
			// for long REP runs, not for a short tab.
			let (pairs, tail) = cells.as_chunks_mut::<2>();
			#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
			{
				use std::arch::aarch64::*;

				let src = std::ptr::from_ref(&cell).cast::<u8>();
				// SAFETY: NEON is enabled. The loads cover bytes 0..16 and
				// 8..24 of the cell, and each destination pair is 48 bytes.
				unsafe {
					let first = vld1q_u8(src);
					let last = vld1q_u8(src.add(8));
					let middle = vextq_u8::<8>(last, first);
					let pattern = uint8x16x3_t(first, middle, last);
					for pair in pairs {
						vst1q_u8_x3(pair.as_mut_ptr().cast(), pattern);
					}
				}
			}
			#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
			pairs.fill([cell; 2]);
			tail.fill(cell);
		}
		if cell.link() != 0 {
			self.set_has_links(true);
		}
		self.grow_blank_from(to);
		self.touched(from);
	}

	/// Place a literal output HT only over erased cells. Cursor motion over
	/// existing text (including printed spaces or another tab) doesn't own it.
	pub(crate) fn write_output_tab(&mut self, from: usize, to: usize) -> bool {
		let blank = self.known_blank(from, to);
		self.settle(from, to, true);
		let cells = &mut self.cells.get_mut()[from..to];
		if !blank && !cells.iter().all(|c| c.is_blank() && c.is_plain()) {
			return false;
		}
		let len = cells.len() as u16;
		cells[0].set_output_tab(OutputTab::Head(len));
		for (i, cell) in cells[1..].iter_mut().enumerate() {
			cell.set_output_tab(OutputTab::Tail((i + 1) as u16));
		}
		self.invalidate();
		self.grow_blank_from(to);
		self.touched(from);
		true
	}

	/// A write into any part of an HT leaves ordinary spaces in the parts it
	/// didn't replace. Do this before editing so separately shifted fragments
	/// cannot later become a tab again.
	pub(crate) fn dissolve_output_tab(&mut self, col: usize) {
		if self.get_cell(col).is_some_and(|c| c.output_tab().is_some())
			&& let Some(span) = OutputTab::span(self.cells(), col)
		{
			for cell in &mut self.cells.get_mut()[span] {
				cell.bits = cell.bits & MARK_MASK | u32::from(' ');
			}
			self.invalidate();
		}
	}

	/// Keep whole tabs when moving or overwriting a range; only tabs cut by
	/// its boundaries need to be dissolved.
	pub(crate) fn split_output_tab(&mut self, boundary: usize) {
		if matches!(self.get_cell(boundary).and_then(Cell::output_tab), Some(OutputTab::Tail(_))) {
			self.dissolve_output_tab(boundary);
		}
	}

	/// What a tab does to the cells it moves over, `from..to`: when every
	/// one holds nothing or a space, each becomes a space (keeping its pen,
	/// link, width role and mark); otherwise none changes.
	pub(crate) fn space_out(&mut self, from: usize, to: usize) {
		if self.known_blank(from, to) {
			self.repeat_cell(from, to, Cell::text(' ', Style::DEFAULT, 0));
			return;
		}
		self.settle(from, to, true);
		let cells = &mut self.cells.get_mut()[from..to];
		if !cells
			.iter()
			.all(|cell| matches!(cell.bits & CHAR_MASK, 0 | 0x20))
		{
			return;
		}
		for cell in cells {
			cell.bits = cell.bits & !CHAR_MASK | 0x20;
		}
		self.invalidate();
		self.grow_blank_from(to);
		self.touched(from);
	}

	/// Writes a row of simple bases with width-neutral marks. Each cell gets
	/// its own continuation span, but the spans refer into a single copy of
	/// the input; the intervening base bytes are skipped on read. The last
	/// span still ends the buffer, so a mark arriving later extends it in
	/// place. Unmarked runs belong to the simple-text writer.
	pub(crate) fn write_clusters(
		&mut self,
		start: usize,
		cols: usize,
		text: &str,
		mut cell: Cell,
		mut width: usize,
	) -> Option<Filled> {
		let mut base = cell.ch();
		let mut len = base.len_utf8();
		let mut marks = crate::width::neutral_marks(base, &text[len..]);
		if marks == 0 {
			return None;
		}
		let blank = start >= self.blank_from();
		if !blank {
			self.settle(start, cols, true);
		}
		self.make_room_for_extra();
		let extras = self.extras.get_or_insert_default();
		let cells = &mut self.cells.get_mut()[..cols];
		let offset = extras.text.len();
		let mut spacer = cell;
		spacer.set_ch('\0');
		spacer.set_width(Width::Spacer);
		let mut filled = Filled { bytes: 0, end: start, last: base, last_col: start };
		loop {
			let col = filled.end;
			if col + width > cols || extras.spans.len() >= usize::from(u16::MAX) {
				break;
			}
			// A wide write clears the second cell and possibly the one after
			// it. Leave that, and any occupied destination, to the scalar path.
			if !blank
				&& (cells[col].is_occupied()
					|| width == 2
						&& (cells[col + 1].is_occupied()
							|| cells.get(col + 2).is_some_and(|next| next.is_occupied())))
			{
				break;
			}
			let from = filled.bytes + len;
			filled.bytes = from + marks;
			extras
				.spans
				.push(((offset + from) as u32, (offset + filled.bytes) as u32));
			cell.extra = extras.spans.len() as u16;
			cell.set_ch(base);
			cell.set_width(if width == 2 {
				Width::Wide
			} else {
				Width::Narrow
			});
			cells[col] = cell;
			if width == 2 {
				cells[col + 1] = spacer;
			}
			filled.last = base;
			filled.last_col = col;
			filled.end = col + width;
			if filled.end == cols {
				break;
			}
			let mut chars = text[filled.bytes..].chars();
			let Some(next) = chars.next() else { break };
			width = if matches!(next, ' '..='~') {
				1
			} else {
				usize::from(simple_width(next))
			};
			if width == 0 {
				break;
			}
			base = next;
			len = next.len_utf8();
			marks = crate::width::neutral_marks(base, chars.as_str());
			if marks == 0 {
				break;
			}
		}
		if filled.bytes == 0 {
			return None;
		}
		extras.text.push_str(&text[..filled.bytes]);
		extras.owner = filled.last_col;
		self.invalidate();
		self.settle(start, filled.end, false);
		if cell.link() != 0 {
			self.set_has_links(true);
		}
		self.grow_blank_from(filled.end);
		self.touched(start);
		Some(filled)
	}

	/// [`fill_text`] at `col`, the row being `cols` cells.
	pub(crate) fn write_text(
		&mut self,
		col: usize,
		cols: usize,
		bytes: &[u8],
		style: Style,
		link: u32,
	) -> Filled {
		self.invalidate();
		let blank = col >= self.blank_from();
		if !blank {
			// Writing over text reads the cells first.
			self.settle(col, cols, true);
		}
		let filled = fill_text(&mut self.cells.get_mut()[..cols], col, bytes, style, link, blank);
		if filled.end > col {
			self.settle(col, filled.end, false);
			if link != 0 {
				self.set_has_links(true);
			}
			self.grow_blank_from(filled.end);
			self.touched(col);
		}
		filled
	}

	/// [`fill_ascii`] at `col`.
	pub(crate) fn fill_ascii(&mut self, col: usize, bytes: &[u8], style: Style, link: u32) -> usize {
		self.invalidate();
		// The occupancy checks read the cells.
		self.settle(col, col + bytes.len(), true);
		let written = fill_ascii(&mut self.cells.get_mut()[col..], bytes, style, link);
		if written > 0 {
			if link != 0 {
				self.set_has_links(true);
			}
			self.grow_blank_from(col + written);
			self.touched(col);
		}
		written
	}

	/// Whether every cell before the row's blank start and from its blank end
	/// on is [`Cell::BLANK`].
	#[cfg(test)]
	pub(crate) fn blank_bounds_hold(&self) -> bool {
		let cells = self.cells();
		let start = usize::from(self.blank_to).min(cells.len());
		cells[..start]
			.iter()
			.chain(cells.iter().skip(self.blank_from()))
			.all(|cell| *cell == Cell::BLANK)
	}

	/// The continuation text of the cluster in cell `col`.
	pub(crate) fn extra(&self, col: usize) -> Option<&str> {
		self.extra_of(self.get_cell(col)?)
	}

	/// The continuation text of `cell`, a cell of this row.
	pub(crate) fn extra_of(&self, cell: Cell) -> Option<&str> {
		self
			.extras
			.as_ref()?
			.get(usize::from(cell.extra).checked_sub(1)?)
	}

	/// Sets (or with `None` or an empty string, clears) the continuation text
	/// of the cluster in cell `col`.
	pub(crate) fn set_extra(&mut self, col: usize, text: Option<&str>) {
		self.invalidate();
		self.settle(col, col + 1, true);
		let Some(text) = text.filter(|text| !text.is_empty()) else {
			self.cells.get_mut()[col].extra = 0;
			return;
		};
		self.cells.get_mut()[col].extra = 0;
		self.make_room_for_extra();
		let extras = self.extras.get_or_insert_default();
		extras.push(text, None);
		extras.owner = col;
		let cells = self.cells.get_mut();
		cells[col].extra = extras.spans.len() as u16;
		let cell = cells[col];
		self.written(col, cell);
	}

	/// Appends `more` to the continuation text of the cluster in cell `col`
	/// (which holds a character): in place when that text is the newest the
	/// row keeps and was given to this cell, as it is while a cluster is being
	/// printed. A row never holds two cells with the same text index (cells
	/// move within it, or leave it through [`Line::push_cell`]), so a cell
	/// moved away from `col` keeps its text.
	pub(crate) fn push_extra(&mut self, col: usize, more: &str) {
		self.dissolve_output_tab(col);
		self.invalidate();
		self.settle(col, col + 1, true);
		if let Some(extras) = &mut self.extras
			&& usize::from(self.cells.get_mut()[col].extra) == extras.spans.len()
			&& extras.owner == col
		{
			extras.extend_last(more);
			return;
		}
		// Compacting first keeps the cell's text (renumbered).
		self.make_room_for_extra();
		let extras = self.extras.get_or_insert_default();
		let cells = self.cells.get_mut();
		let span = usize::from(cells[col].extra)
			.checked_sub(1)
			.and_then(|index| extras.spans.get(index).copied());
		extras.push_from(span, more);
		extras.owner = col;
		cells[col].extra = extras.spans.len() as u16;
		let cell = cells[col];
		self.written(col, cell);
	}

	/// Compacts the extras before one more is added when the overwritten ones
	/// may outnumber the row's cells, or the cells could no longer index them.
	fn make_room_for_extra(&mut self) {
		let count = self
			.extras
			.as_ref()
			.map_or_default(|extras| extras.spans.len());
		if count >= self.width().max(8) || count >= usize::from(u16::MAX) {
			self.compact_extras();
		}
	}

	/// Drops the extras no cell refers to any more, renumbering the rest.
	fn compact_extras(&mut self) {
		let Some(old) = self.extras.take() else {
			return;
		};
		// Stale cells keep the indices of texts the reset dropped.
		self.unstale();
		let mut fresh = Box::new(Extras {
			text:  String::with_capacity(old.text.len()),
			spans: Vec::with_capacity(old.spans.len()),
			owner: usize::MAX,
		});
		let mut moved = vec![0u16; old.spans.len()];
		for cell in self.cells.get_mut() {
			let Some(index) = usize::from(cell.extra).checked_sub(1) else {
				continue;
			};
			let Some(text) = old.get(index) else {
				cell.extra = 0;
				continue;
			};
			if moved[index] == 0 {
				fresh.push(text, None);
				moved[index] = fresh.spans.len() as u16;
			}
			cell.extra = moved[index];
		}
		self.extras = Some(fresh);
	}

	/// Appends `cells` of `from`, taking their continuation text along.
	pub(crate) fn extend_cells(&mut self, cells: &[Cell], from: &Self) {
		self.invalidate();
		self.own_len();
		let buffer = self.cells.get_mut();
		let start = buffer.len();
		buffer.extend(cells.iter().map(|&cell| Cell { extra: 0, ..cell }));
		if from.has_links() {
			self.set_has_links(true);
		}
		// The blank bounds move as far as the outermost written cells.
		if let Some(first) = cells.iter().position(|cell| *cell != Cell::BLANK) {
			let last = cells
				.iter()
				.rposition(|cell| *cell != Cell::BLANK)
				.unwrap_or(first);
			self.written(start + first, cells[first]);
			self.written(start + last, cells[last]);
		}
		for (i, &cell) in cells.iter().enumerate() {
			if cell.extra != 0 {
				self.set_extra(start + i, from.extra_of(cell));
			}
		}
	}

	/// Appends cell `col`'s text to `out`: a space for a blank, the character
	/// and its combining marks for text, and nothing for the second cell of a
	/// wide character or for a cell of an OSC 66 block that is not its
	/// top-left one (the block's text is emitted once, by its origin).
	pub(crate) fn push_text(&self, col: usize, out: &mut String) {
		let cell = self.cell(col);
		if cell.block != 0 && !cell.multicell().is_some_and(Multicell::is_origin) {
			return;
		}
		if cell.width() == Width::Spacer {
			return;
		}
		let ch = cell.ch();
		out.push(if ch == '\0' { ' ' } else { ch });
		if let Some(extra) = self.extra_of(cell) {
			out.push_str(extra);
		}
	}

	/// Makes the cells default blanks without rewriting them. What was written
	/// goes stale ([`Line::stale`]) for later reads and writes to settle.
	/// Whole-line EL clears cells, but retains the row's shell/surface metadata.
	pub(crate) fn reset_cells(&mut self, cols: usize) {
		self.invalidate();
		let blank_from = self.blank_from();
		let cells = self.cells.get_mut();
		let len = cells.len();
		let written = usize::from(self.blank_to).min(len)..blank_from.min(len);
		let (from, to) = self.stale.get();
		let (from, to) = match (from < to, written.is_empty()) {
			(_, true) => (usize::from(from), usize::from(to)),
			(true, false) => (written.start.min(from.into()), written.end.max(to.into())),
			(false, false) => (written.start, written.end),
		};
		// The cells past the length are blank already, and those past
		// `cols` go.
		self.len = LINE_LEN_MASK;
		cells.resize(cols, Cell::BLANK);
		let to = to.min(cols);
		match (u16::try_from(from), u16::try_from(to)) {
			(Ok(from), Ok(to)) if from < to => self.stale.set((from, to)),
			_ if from < to => {
				// Wider than a span records: `Cell::BLANK` is all zeros.
				bytemuck::fill_zeroes(&mut cells[from..to]);
				self.stale.set((0, 0));
			},
			_ => self.stale.set((0, 0)),
		}
		self.blank_from = 0;
		self.blank_to = u16::MAX;
		if let Some(extras) = &mut self.extras {
			extras.clear();
		}
	}

	/// Reuses a scrolled-off row as a fresh blank row, metadata included.
	pub(crate) fn reset(&mut self, cols: usize) {
		self.reset_cells(cols);
		self.wrapped = false;
		self.prompt = Prompt::None;
		self.surface = None;
		self.bar = None;
	}

	/// The cells up to the last one that is not a default blank (whatever its
	/// mark), a spacer counting as content: what the scrollback keeps of a
	/// row, never half a wide character.
	pub(crate) fn content_len(&self) -> usize {
		let width = self.width();
		let end = self.blank_from().min(width);
		let start = usize::from(self.blank_to).min(end);
		if start >= end {
			return 0;
		}
		// SAFETY: `Line` is not `Sync`, `start..end` lies inside `self.window()`
		// and `0..width <= vec.len()`, and no `&self` call writes to cells
		// inside `self.window()`.
		let cells = unsafe {
			let ptr = (*self.cells.get()).as_ptr();
			std::slice::from_raw_parts(ptr.add(start), end - start)
		};
		let words: &[[u64; 3]] = bytemuck::cast_slice(cells);
		let ignored: [u64; 3] = bytemuck::cast(Cell { bits: WIDTH_MASK | MARK_MASK, ..Cell::BLANK });
		let spacer: [u64; 3] = bytemuck::cast(Cell { bits: 2 << WIDTH_SHIFT, ..Cell::BLANK });
		let width_bits: [u64; 3] = bytemuck::cast(Cell { bits: WIDTH_MASK, ..Cell::BLANK });
		// Fast path: in streaming output the last written cell in `window()` is
		// almost always non-blank, so check it first before setting up the loop.
		let last = words[words.len() - 1];
		if (last[0] & !ignored[0]) | last[1] | last[2] != 0 || last[0] & width_bits[0] == spacer[0] {
			return end;
		}
		let mark: [u64; 3] = bytemuck::cast(Cell { bits: MARK_MASK, ..Cell::BLANK });
		let content = |w: &[u64; 3]| {
			(w[0] & !ignored[0]) | w[1] | w[2] != 0 || w[0] & width_bits[0] == spacer[0]
		};
		// Rows end in long runs of blanks: skip them four cells at a time,
		// any set bit but a mark's sending the block to the exact test.
		let mut at = words.len() - 1;
		while at >= 4 {
			let block = &words[at - 4..at];
			let bits = block
				.iter()
				.fold(0, |bits, w| bits | (w[0] & !mark[0]) | w[1] | w[2]);
			if bits != 0 {
				break;
			}
			at -= 4;
		}
		words[..at]
			.iter()
			.rposition(content)
			.map_or_default(|last| start + last + 1)
	}

	/// Truncates to `len` cells (dropping extras nothing refers to any more
	/// when the row loses all of them), leaving stale cells past `len`
	/// unblanked until the backing buffer is reused.
	pub(crate) fn truncate(&mut self, len: usize) {
		self.invalidate();
		let len = len.min(self.width());
		self.set_len(len);
		if let Some(extras) = &self.extras
			&& !extras.is_empty()
		{
			// Ensure visible cells `0..len` are settled before checking `extra`.
			let _ = self.cells();
			let clear = self.cells.get_mut()[..len]
				.iter()
				.all(|cell| cell.extra == 0);
			if clear && let Some(extras) = &mut self.extras {
				extras.clear();
			}
		}
	}

	/// Pads the row with [`Cell::BLANK`] to `cols` cells (truncating a longer
	/// one), keeping its blank end known so [`Line::content_len`] still skips
	/// the padding: a rewrapped row taking the full width.
	pub(crate) fn pad(&mut self, cols: usize) {
		self.invalidate();
		self.own_len();
		let cells = self.cells.get_mut();
		let len = cells.len();
		cells.resize(cols, Cell::BLANK);
		self.set_blank_from(self.blank_from().min(len));
	}

	/// Pads or truncates to exactly `cols` cells, neither splitting a wide
	/// character nor leaving a fragment of an OSC 66 block behind.
	pub(crate) fn fit(&mut self, cols: usize) {
		self.split_output_tab(cols);
		self.invalidate();
		self.own_len();
		let cells = self.cells.get_mut();
		cells.resize(cols, Cell::BLANK);
		if let Some(last) = cells.last_mut()
			&& last.width() == Width::Wide
		{
			*last = Cell::BLANK;
		}
		let mut col = 0;
		while col < cells.len() {
			let Some(multicell) = cells[col].multicell() else {
				col += 1;
				continue;
			};
			// Cells of the block to the left of `col` start at the origin's
			// column; the block keeps its columns only if all of them
			// survived the resize.
			let Some(start) = col.checked_sub(usize::from(multicell.x())) else {
				col += 1;
				continue;
			};
			let end = start + usize::from(multicell.cells_wide());
			if end > cells.len() {
				for cell in &mut cells[start..] {
					if cell.block != 0 {
						*cell = Cell::BLANK;
					}
				}
			}
			col = end.max(col + 1);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fit_drops_a_split_wide_character() {
		let mut line = Line::blank(3, Color::Default);
		line.cells.get_mut()[1].set_ch('中');
		line.cells.get_mut()[1].set_width(Width::Wide);
		line.cells.get_mut()[2].set_width(Width::Spacer);
		line.fit(2);
		assert_eq!(line.cells().len(), 2);
		assert_eq!(line.cells()[1], Cell::BLANK);
	}

	#[test]
	fn ascii_overwrite_matches_whole_cells_at_every_tail_length() {
		const TEXT: &[u8; 19] = b"abCD0123 efGH4567!?";
		let pen = Pen {
			bg: Color::Indexed(21),
			fg: Color::Rgb(Rgb8([1, 2, 3])),
			attrs: Attrs::BOLD,
			..Pen::default()
		};
		let style = Style::new(&pen);
		let old = Cell::text('中', Style::DEFAULT, 1);
		for len in 0..=TEXT.len() {
			let mut cells = [old; TEXT.len() + 2];
			overwrite_ascii(&mut cells[1..], &TEXT[..len], style, 60_000);
			assert_eq!(cells[0], old);
			for (cell, &byte) in cells[1..=len].iter().zip(TEXT) {
				assert_eq!(*cell, Cell::text(char::from(byte), style, 60_000));
			}
			assert!(cells[len + 1..].iter().all(|&cell| cell == old));
		}
	}

	#[test]
	fn styles_round_trip_every_pen_field() {
		let pens = [
			Pen::default(),
			Pen {
				fg:              Color::Rgb(Rgb8([1, 2, 3])),
				bg:              Color::Indexed(200),
				underline_color: Color::Rgb(Rgb8([255, 254, 253])),
				attrs:           Attrs::from_bits(0x7f),
				underline:       Underline::Dashed,
			},
			Pen {
				fg:              Color::Indexed(0),
				bg:              Color::Rgb(Rgb8([0, 0, 0])),
				underline_color: Color::Default,
				attrs:           Attrs::HIDDEN,
				underline:       Underline::Curly,
			},
		];
		for pen in pens {
			assert_eq!(Style::new(&pen).pen(), pen);
		}
		assert_eq!(Style::new(&Pen::default()), Style::DEFAULT);
		// Distinct pens never pack alike.
		assert_ne!(Style::new(&pens[1]), Style::new(&pens[2]));
	}

	#[test]
	fn cell_fields_are_independent() {
		let block = Multicell::new(2, 1, 0, 0, 0, 0, false);
		let mut cell = Cell::text('\u{10ffff}', Style::with_bg(Color::Indexed(3)), 65_534);
		cell.set_width(Width::Spacer);
		cell.set_mark(3);
		cell.set_multicell(block);
		assert_eq!(cell.ch(), '\u{10ffff}');
		assert_eq!(cell.width(), Width::Spacer);
		assert_eq!(cell.mark(), 3);
		assert_eq!(cell.link(), 65_534);
		assert_eq!(cell.multicell(), block);
		assert_eq!(cell.pen().bg, Color::Indexed(3));
		cell.clear_text();
		assert_eq!(
			(cell.ch(), cell.width(), cell.mark(), cell.multicell()),
			('\0', Width::Narrow, 3, None)
		);
		assert_eq!(std::mem::size_of::<Cell>(), 24);
	}

	#[test]
	fn extras_follow_cells_and_compact() {
		let mut line = Line::blank(4, Color::Default);
		line.cells.get_mut()[0].set_ch('e');
		line.set_extra(0, Some("\u{301}"));
		// Overwriting a cell many times leaves no more garbage than the row
		// has cells.
		for _ in 0..100 {
			line.set_extra(1, Some("\u{302}"));
		}
		assert!(
			line
				.extras
				.as_ref()
				.is_some_and(|extras| extras.spans.len() <= 8)
		);
		assert_eq!(line.extra(0), Some("\u{301}"));
		assert_eq!(line.extra(1), Some("\u{302}"));
		// A cell moved within its row keeps its text; one appended to another
		// row takes it along.
		let cells = line.cells.get_mut();
		cells[3] = cells[0];
		assert_eq!(line.extra(3), Some("\u{301}"));
		let mut other = Line::from_cells(vec![Cell::BLANK]);
		other.extend_cells(&line.cells()[3..4], &line);
		let mut text = String::new();
		other.push_text(1, &mut text);
		assert_eq!(text, "e\u{301}");
		assert_eq!(other.extra(0), None);
	}

	#[test]
	fn appending_to_a_cluster_survives_compaction() {
		let mut line = Line::blank(4, Color::Default);
		for cell in line.cells.get_mut() {
			cell.set_ch('e');
		}
		line.set_extra(0, Some("\u{301}"));
		// Overwritten texts pile up until the next one compacts them.
		for _ in 0..10 {
			line.set_extra(1, Some("\u{302}"));
		}
		line.push_extra(0, "\u{303}");
		line.push_extra(0, "\u{304}");
		line.push_extra(1, "\u{305}");
		line.push_extra(2, "\u{306}");
		// A cell moved within the row (insert and delete characters rotate
		// cells) keeps its text when another cell grows in its old column.
		line.cells.get_mut().swap(2, 3);
		line.cells.get_mut()[2] = Cell::text('f', Style::DEFAULT, 0);
		line.push_extra(2, "\u{307}");
		line.push_extra(3, "\u{308}");
		assert_eq!(line.extra(0), Some("\u{301}\u{303}\u{304}"));
		assert_eq!(line.extra(1), Some("\u{302}\u{305}"));
		assert_eq!(line.extra(2), Some("\u{307}"));
		assert_eq!(line.extra(3), Some("\u{306}\u{308}"));
		assert!(
			line
				.extras
				.as_ref()
				.is_some_and(|extras| extras.spans.len() <= 8)
		);
		assert_eq!(std::mem::size_of::<Line>(), 72);
	}

	#[test]
	fn multicell_packs_its_metadata_into_four_bytes() {
		let block = Multicell::new(3, 2, 1, 2, 1, 2, true).expect("a block");
		assert_eq!(
			(block.width(), block.scale(), block.cells_wide(), block.cells_high()),
			(3, 2, 6, 2)
		);
		assert_eq!(block.subscale(), (1, 2));
		assert_eq!((block.valign(), block.halign(), block.natural_width()), (1, 2, true));
		assert!(block.is_origin());
		let offset = block.offset(4, 1);
		assert_eq!((offset.x(), offset.y(), offset.is_origin()), (4, 1, false));
		assert_eq!(offset.cells_wide(), 6);
		assert_eq!(std::mem::size_of::<Option<Multicell>>(), 4);
	}

	#[test]
	fn multicell_clamps_like_kitty() {
		let block = Multicell::new(9, 9, 99, 99, 9, 9, false).expect("a block");
		assert_eq!((block.width(), block.scale()), (7, 7));
		assert_eq!(block.cells_wide(), 49);
		assert_eq!(block.subscale(), (15, 15));
		assert_eq!((block.valign(), block.halign()), (3, 3));
		assert!(!block.natural_width());
		// A zero width has nothing to place, and scale 0 becomes 1.
		assert!(Multicell::new(0, 1, 0, 0, 0, 0, false).is_none());
		assert_eq!(Multicell::new(1, 0, 0, 0, 0, 0, false).map(Multicell::scale), Some(1));
	}

	#[test]
	fn fit_drops_a_truncated_block_but_keeps_a_whole_one() {
		let block = Multicell::new(2, 1, 0, 0, 0, 0, true).expect("a block");
		let mut line = Line::blank(4, Color::Default);
		for (col, cell) in line.cells.get_mut().iter_mut().enumerate().take(2) {
			cell.set_multicell(Some(block.offset(col as u8, 0)));
		}
		line.cells.get_mut()[0].set_ch('X');
		let mut intact = line.clone();
		intact.fit(4);
		assert!(intact.cells()[0].multicell().is_some());
		assert_eq!(intact.cells()[0].ch(), 'X');
		line.fit(1);
		assert_eq!(line.cells().len(), 1);
		assert_eq!(line.cells()[0], Cell::BLANK);
	}

	#[test]
	fn block_cells_are_not_blank_and_emit_their_text_once() {
		let block = Multicell::new(2, 1, 0, 0, 0, 0, true).expect("a block");
		let mut line = Line::blank(2, Color::Default);
		line.cells.get_mut()[0].set_multicell(Some(block));
		line.cells.get_mut()[0].set_ch('X');
		line.set_extra(0, Some("Y"));
		line.cells.get_mut()[1].set_multicell(Some(block.offset(1, 0)));
		assert!(!line.cells()[0].is_blank());
		assert!(!line.cells()[1].is_blank());
		assert!(!line.cells()[1].is_default_blank());
		let mut out = String::new();
		line.push_text(0, &mut out);
		line.push_text(1, &mut out);
		assert_eq!(out, "XY");
	}

	#[test]
	fn recycled_buffer_lazily_settles_stale_cells_across_truncate_and_reads() {
		let style = Style::new(&Pen { fg: Color::Indexed(3), ..Pen::default() });
		let mut first = Line::blank(12, Color::Default);
		first.write_ascii(0, b"ABCDEFGHIJKL", style, 7);
		let (buf, dirty) = first.into_buffer();
		assert_eq!(dirty, 12);

		// Reusing the buffer starts blank without clearing the backing cells,
		// and writing mid-row keeps leading/trailing stale cells invisible.
		let mut reused = Line::from_buffer(buf, dirty);
		assert_eq!(reused.content_len(), 0);
		assert_eq!(reused.get_cell(0), Some(Cell::BLANK));
		assert!(!reused.has_links());
		reused.write_ascii(4, b"xy", style, 0);
		assert_eq!(reused.content_len(), 6);
		assert_eq!(reused.get_cell(3), Some(Cell::BLANK));
		assert_eq!(reused.get_cell(4).map(Cell::ch), Some('x'));
		assert_eq!(reused.get_cell(6), Some(Cell::BLANK));
		let (leading, mid, trailing) = reused.packed_parts();
		assert_eq!((leading, mid.len(), trailing), (4, 2, 6));

		// Truncating preserves the full dirty span for later buffer reuse
		// while exposing only the truncated visible prefix.
		reused.truncate(6);
		assert_eq!(reused.get_cell(6), None);
		assert_eq!(reused.cells().len(), 6);
		assert!(reused.cells()[..4].iter().all(|c| *c == Cell::BLANK));
		assert_eq!(reused.cells()[4].ch(), 'x');
		assert_eq!(reused.cells()[5].ch(), 'y');
		let (_, next_dirty) = reused.into_buffer();
		assert_eq!(next_dirty, 12);

		// Cloning settles the stale tail, leaving only the written prefix dirty.
		let mut second = Line::from_buffer(vec![Cell::text('Z', style, 0); 12], 12);
		second.write_ascii(4, b"xy", style, 0);
		second.truncate(6);
		let cloned = second.clone();
		assert_eq!(cloned, second);
		let (_, settled_dirty) = second.into_buffer();
		assert_eq!(settled_dirty, 6);
	}

	#[test]
	fn push_plain_and_wide_segments_match_cell_boundaries() {
		let s1 = Style::new(&Pen { fg: Color::Indexed(2), ..Pen::default() });
		let s2 = Style::new(&Pen { bg: Color::Indexed(5), ..Pen::default() });
		// Test lengths 1..=20 so the 1-cell fast exit, 4-cell NEON chunks and
		// scalar tail are all exercised.
		for len in 1..=20 {
			let mut cells: Vec<Cell> = (0..len)
				.map(|i| Cell::text(char::from(b'a' + (i % 26) as u8), s1, 1))
				.collect();
			cells.push(Cell::text('Z', s2, 1));
			let mut out = Vec::new();
			let (count, bytes) = push_plain_segment(&cells, &mut out);
			assert_eq!((count, bytes), (len, len));
			assert_eq!(out.len(), len);
			for (i, &b) in out.iter().enumerate() {
				assert_eq!(b, b'a' + (i % 26) as u8);
			}
		}
		// Mixed ASCII + non-ASCII plain cells stay in one segment.
		let mixed = [
			Cell::text('c', s1, 0),
			Cell::text('a', s1, 0),
			Cell::text('f', s1, 0),
			Cell::text('é', s1, 0),
			Cell::text('!', s1, 0),
			Cell::text('x', s2, 0),
		];
		let mut out = Vec::new();
		let (count, bytes) = push_plain_segment(&mixed, &mut out);
		assert_eq!((count, bytes), (5, "café!".len()));
		assert_eq!(out, b"caf\xc3\xa9!");

		// Plain (Wide, Spacer) pairs encode as UTF-8 and stop at style or spacer
		// mismatches.
		let wide_pair = |ch: char, style: Style| {
			let mut w = Cell::text(ch, style, 2);
			w.set_width(Width::Wide);
			let mut sp = Cell::text('\0', style, 2);
			sp.set_width(Width::Spacer);
			[w, sp]
		};
		let mut wide_cells = Vec::new();
		wide_cells.extend(wide_pair('漢', s1));
		wide_cells.extend(wide_pair('🦀', s1));
		wide_cells.extend(wide_pair('字', s2));
		assert!(is_wide_pair(&wide_cells));
		let mut wout = Vec::new();
		let (wcount, wbytes) = push_wide_segment(&wide_cells, &mut wout);
		assert_eq!((wcount, wbytes), (4, "漢🦀".len()));
		assert_eq!(wout, "漢🦀".as_bytes());
		// A spacer with a different style must not match as a plain wide pair.
		let mut mismatched = wide_pair('漢', s1);
		mismatched[1].set_pen(&s2.pen());
		assert!(!is_wide_pair(&mismatched));
	}

	#[test]
	fn shared_row_reads_compose_without_invalidating_borrowed_slices() {
		let style = Style::new(&Pen { fg: Color::Indexed(3), ..Pen::default() });
		// Order 1: borrow `packed_parts()`, then settle visible prefix via
		// `cells()`, then settle truncated tail via `clone()`/`Debug` while
		// holding both earlier slices live.
		let mut line = Line::from_buffer(vec![Cell::text('Z', style, 0); 16], 16);
		line.write_ascii(4, b"hi", style, 0);
		line.truncate(10);
		let (leading, win, trailing) = line.packed_parts();
		assert_eq!((leading, win.len(), trailing), (4, 2, 4));
		let all = line.cells();
		let cloned = line.clone();
		let debug = format!("{line:?}");
		assert!(!debug.is_empty());
		assert_eq!(win[0].ch(), 'h');
		assert_eq!(win[1].ch(), 'i');
		assert_eq!(all.len(), 10);
		assert!(all[..4].iter().all(|c| *c == Cell::BLANK));
		assert_eq!(all[4].ch(), 'h');
		assert_eq!(all[5].ch(), 'i');
		assert!(all[6..10].iter().all(|c| *c == Cell::BLANK));
		assert_eq!(cloned.cells(), all);
		assert_eq!(line.content_len(), 6);
		assert_eq!(line.get_cell(4).map(Cell::ch), Some('h'));

		// Order 2: borrow `packed_parts()`, then call `clone()` directly while
		// `win` is live, then call `cells()`.
		let mut second = Line::from_buffer(vec![Cell::text('Q', style, 0); 16], 16);
		second.write_ascii(3, b"ab", style, 0);
		second.truncate(9);
		let (_, win2, _) = second.packed_parts();
		let cloned2 = second.clone();
		let all2 = second.cells();
		assert_eq!(win2[0].ch(), 'a');
		assert_eq!(win2[1].ch(), 'b');
		assert_eq!(all2[3].ch(), 'a');
		assert_eq!(all2[4].ch(), 'b');
		assert_eq!(cloned2.cells(), all2);
	}
}
