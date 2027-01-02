//! Font registry: `@font-face` families, CSS font matching, system families,
//! generic-family aliases, cascade fallback, interned font instances and line
//! metrics.

use std::{
	any::{Any, TypeId},
	borrow::Cow,
	collections::hash_map::Entry,
	fs,
	hash::{Hash, Hasher},
	ops::Deref,
	path::{Path, PathBuf},
	sync::{Arc, OnceLock},
};

use harfrust::{ShaperData, ShaperInstance, Tag, Variation};
use skrifa::{
	FontRef, MetadataProvider,
	attribute::Style,
	instance::{LocationRef, NormalizedCoord, Size},
	raw::{
		FileRef, TableProvider,
		tables::{cmap::PlatformId, fvar::Fvar},
	},
	string::StringId,
};
use smallvec::SmallVec;
use stencil_css::{FontLengthMetrics, values::Ligatures};
use stencil_hash::HashMap;
#[cfg(portable)]
use stencil_hash::HashSet;
use stencil_math::Rect;
#[cfg(portable)]
use stencil_thread::Wake;

use crate::{
	backend::{self, FaceHandle, SizedHandle},
	hidden::HiddenText,
	registrations::{FontRegistrations, Registration},
	shape::{ShapeCache, Shaping, latin},
};

/// Index of a loaded face in [`FontSystem::faces`].
pub type FaceId = u32;

/// Weight axis tag.
pub const WGHT: Tag = Tag::new(b"wght");
/// Width axis tag.
const WDTH: Tag = Tag::new(b"wdth");
/// Optical size axis tag.
const OPSZ: Tag = Tag::new(b"opsz");
const ITAL: Tag = Tag::new(b"ital");
const SLNT: Tag = Tag::new(b"slnt");

type InstanceKey = (FaceId, u32, SmallVec<[(Tag, u32); 3]>);

/// Internal family name of the system UI font.
pub const SYSTEM_UI: &str = "\u{0}system-ui";
/// Internal family name of the system monospace font.
pub const SYSTEM_MONO: &str = "\u{0}ui-monospace";
/// Family Chrome on macOS resolves the generic `monospace` to.
const MONOSPACE: &str = "Menlo";
/// Family Chrome on macOS resolves the generic `cursive` to.
const CURSIVE: &str = "Apple Chancery";

/// A TrueType font of one empty `.notdef` glyph half an em wide, with an
/// ascent of 0.8 em and a descent of 0.2 em, and no character map: what
/// text lays out with when no font resolves or is installed
/// ([`FontSystem::first_face`]). Its `head`, `hhea`, `hmtx` and `maxp`
/// tables, in tag order, follow the table directory.
static BLANK_FONT: [u8; 180] = blank_font();

/// Builds [`BLANK_FONT`].
const fn blank_font() -> [u8; 180] {
	const fn put(font: &mut [u8; 180], at: usize, bytes: &[u8]) {
		let mut i = 0;
		while i < bytes.len() {
			font[at + i] = bytes[i];
			i += 1;
		}
	}
	/// The sum of the big-endian `u32`s of `len` bytes from a 4-aligned
	/// `at`, zero-padded to a multiple of 4.
	const fn checksum(font: &[u8; 180], at: usize, len: usize) -> u32 {
		let mut sum = 0u32;
		let mut i = 0;
		while i < len {
			sum = sum.wrapping_add((font[at + i] as u32) << (24 - 8 * (i % 4)));
			i += 1;
		}
		sum
	}
	const UPEM: u16 = 1000;
	const ADVANCE: u16 = UPEM / 2;
	const ASCENT: i16 = 800;
	const DESCENT: i16 = -200;
	// Tag, offset (4-aligned, the padding zero) and length of each table.
	const TABLES: [(&[u8; 4], u32, u32); 4] =
		[(b"head", 76, 54), (b"hhea", 132, 36), (b"hmtx", 168, 4), (b"maxp", 172, 6)];
	let mut font = [0; 180];
	// Offset table: TrueType outlines, 4 tables (search range 4 × 16,
	// entry selector log2 4, range shift 0).
	put(&mut font, 0, &0x0001_0000u32.to_be_bytes());
	put(&mut font, 4, &4u16.to_be_bytes());
	put(&mut font, 6, &64u16.to_be_bytes());
	put(&mut font, 8, &2u16.to_be_bytes());
	// head 1.0, revision 1.0, its magic number, the em, fonts drawn
	// left to right (hint 2), short loca offsets, no glyph data.
	let head = TABLES[0].1 as usize;
	put(&mut font, head, &0x0001_0000u32.to_be_bytes());
	put(&mut font, head + 4, &0x0001_0000u32.to_be_bytes());
	put(&mut font, head + 12, &0x5f0f_3cf5u32.to_be_bytes());
	put(&mut font, head + 18, &UPEM.to_be_bytes());
	put(&mut font, head + 48, &2i16.to_be_bytes());
	// hhea 1.0: ascent, descent, the widest advance, a vertical caret
	// (rise 1, run 0) and one horizontal metric.
	let hhea = TABLES[1].1 as usize;
	put(&mut font, hhea, &0x0001_0000u32.to_be_bytes());
	put(&mut font, hhea + 4, &ASCENT.to_be_bytes());
	put(&mut font, hhea + 6, &DESCENT.to_be_bytes());
	put(&mut font, hhea + 10, &ADVANCE.to_be_bytes());
	put(&mut font, hhea + 18, &1i16.to_be_bytes());
	put(&mut font, hhea + 34, &1u16.to_be_bytes());
	// hmtx: `.notdef`'s advance and left side bearing 0.
	put(&mut font, TABLES[2].1 as usize, &ADVANCE.to_be_bytes());
	// maxp 0.5 (no TrueType instructions): one glyph.
	let maxp = TABLES[3].1 as usize;
	put(&mut font, maxp, &0x0000_5000u32.to_be_bytes());
	put(&mut font, maxp + 4, &1u16.to_be_bytes());
	let mut table = 0;
	while table < TABLES.len() {
		let (tag, offset, len) = TABLES[table];
		let record = 12 + 16 * table;
		put(&mut font, record, tag);
		let sum = checksum(&font, offset as usize, len as usize);
		put(&mut font, record + 4, &sum.to_be_bytes());
		put(&mut font, record + 8, &offset.to_be_bytes());
		put(&mut font, record + 12, &len.to_be_bytes());
		table += 1;
	}
	let adjustment = 0xb1b0_afbau32.wrapping_sub(checksum(&font, 0, 180));
	put(&mut font, head + 8, &adjustment.to_be_bytes());
	font
}

/// Errors from registering fonts.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	/// The font file could not be read.
	#[error("{}", stencil_i18n::tr!("error.cannot_read_font", path = .path.display().to_string(), source = source.to_string()))]
	Io {
		/// File that failed.
		path:   PathBuf,
		/// Underlying I/O error.
		source: std::io::Error,
	},
	/// The data is not a font harfrust/skrifa can parse.
	#[error("{}", stencil_i18n::tr!("error.cannot_parse_font_for_family", family = family.as_str(), message = message.as_str()))]
	Parse {
		/// Family the font was registered for.
		family:  String,
		/// Parser message.
		message: String,
	},
}

/// One entry of a CSS `font-family` list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Family {
	/// A named family: registered `@font-face`, CSS generic/alias, or an
	/// installed family.
	Named(String),
	/// `-apple-system` / `system-ui`: the platform's system UI font.
	SystemUi,
	/// `ui-monospace` / `monospace`: the platform's system monospaced font.
	Monospace,
	/// `cursive`: Apple Chancery on macOS, like Chrome.
	Cursive,
}

impl Family {
	/// The entry CSS `font-family` name `name` stands for: the generic it
	/// names (`system-ui`, `-apple-system`, `ui-sans-serif`, `ui-monospace`,
	/// `cursive` …), else the named family, normalized. Renderers matching
	/// families themselves (SVG figures) resolve names as the text stack does.
	pub fn from_name(name: &str) -> Self {
		let key = normalize_family(name);
		generic_family(&key).unwrap_or(Self::Named(key))
	}
}

/// CSS `line-height`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LineHeight {
	/// `normal`: ascent + descent + line gap of the font.
	#[default]
	Normal,
	/// Unitless multiple of the font size.
	Number(f32),
	/// Absolute length in CSS px.
	Px(f32),
}

/// CSS `text-transform`: case mapping applied to the rendered text (after
/// white-space processing), never to the source text. Caret and selection
/// offsets keep addressing the source text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextTransform {
	/// `none`.
	#[default]
	None,
	/// `uppercase`: full Unicode uppercase mapping (`ß` → `SS`).
	Uppercase,
	/// `lowercase`: full Unicode lowercase mapping.
	Lowercase,
	/// `capitalize`: titlecases the first letter of every word.
	Capitalize,
}

/// CSS `font-kerning`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kerning {
	/// Use the shaper's default kerning.
	#[default]
	Auto,
	/// Enable kerning.
	Normal,
	/// Disable pair kerning, leaving script positioning and substitutions
	/// intact.
	None,
}

/// Computed text style of an inline run.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
	/// `font-family` list in priority order.
	pub families:               Vec<Family>,
	/// `font-size` in CSS px.
	pub size:                   f32,
	/// `font-weight` (1–1000).
	pub weight:                 f32,
	/// `font-style: italic`.
	pub italic:                 bool,
	/// CSS `font-stretch`, as a percentage of normal width.
	pub width:                  f32,
	/// CSS oblique angle in degrees, positive when slanting right.
	pub oblique:                Option<f32>,
	/// Explicit OpenType coordinates, in cascade order.
	pub variations:             Option<Arc<[([u8; 4], f32)]>>,
	/// `font-optical-sizing: none`.
	pub disable_optical_sizing: bool,
	/// How many of the leading `families` never synthesize italic: an
	/// italic run takes such a family's italic face when it has one, else
	/// its upright face as it is, never slanted. The families after them
	/// (and the system's fallback faces) slant their upright face as CSS
	/// does. Each glyph decides by the family its face came from.
	/// [`Self::NEVER_SLANTED`] covers the fallback faces too.
	pub unsynthesized:          usize,
	/// `letter-spacing` in CSS px, added after every grapheme cluster.
	pub letter_spacing:         f32,
	/// `word-spacing` in CSS px, added after every word-separator character.
	pub word_spacing:           f32,
	/// `font-variant-numeric: tabular-nums`.
	pub tabular_nums:           bool,
	/// Optional OpenType substitutions controlled by `font-variant-ligatures`.
	pub ligatures:              Ligatures,
	/// Pair kerning for this run.
	pub kerning:                Kerning,
	/// `font-variant-caps: small-caps`.
	pub small_caps:             bool,
	/// `line-height`.
	pub line_height:            LineHeight,
	/// `text-transform`.
	pub transform:              TextTransform,
	/// `-stencil-hidden-text`.
	pub hidden:                 HiddenText,
	/// The run's own `white-space` keeps it on one line (`nowrap`, `pre`, or
	/// `text-wrap: nowrap`) inside a paragraph that wraps: no soft wrap
	/// opportunity between two of its characters, nor at the edge between it
	/// and another such run (a `<code>` command moves whole to the next
	/// line). The paragraph's own `white-space` still collapses its spaces.
	pub nowrap:                 bool,
	/// `font-variant-emoji`: the presentation emoji characters take unless a
	/// variation selector in the text picks one.
	pub emoji:                  EmojiVariant,
}

/// CSS `font-variant-emoji` (css-fonts-4 §6.13): how emoji characters
/// present when the text gives no variation selector. VS15 / VS16 (and an
/// emoji modifier) in the text always win.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EmojiVariant {
	/// `normal`: each character's Unicode default (`Emoji_Presentation`).
	#[default]
	Normal,
	/// `text`: monochrome text glyphs in `color`, as if VS15 followed every
	/// emoji character: fallback prefers a face without color glyphs.
	Text,
	/// `emoji`: color glyphs, as if VS16 followed every emoji character
	/// outside ASCII (digits, `#` and `*` stay text).
	Emoji,
	/// `unicode`: the Unicode default presentation, as `normal` here.
	Unicode,
}

impl TextStyle {
	/// The [`Self::unsynthesized`] of text that never synthesizes italic,
	/// whichever face a glyph comes from (CSS `font-synthesis-style: none`).
	pub const NEVER_SLANTED: usize = usize::MAX;

	fn oblique_angle(&self) -> Option<f32> {
		self.oblique.filter(|&angle| angle != 0.0)
	}

	fn slanted(&self) -> bool {
		self.italic || self.oblique_angle().is_some()
	}

	/// Whether a fallback face without an italic slants for this text.
	fn slants_fallback(&self) -> bool {
		self.slanted() && self.unsynthesized != Self::NEVER_SLANTED
	}

	fn variations(&self) -> &[([u8; 4], f32)] {
		self.variations.as_deref().unwrap_or_default()
	}
}

impl Default for TextStyle {
	fn default() -> Self {
		Self::with_families(vec![Family::SystemUi])
	}
}

impl TextStyle {
	/// Initial text settings with an already resolved family list.
	pub const fn with_families(families: Vec<Family>) -> Self {
		Self {
			families,
			size: 16.0,
			weight: 400.0,
			italic: false,
			width: 100.0,
			oblique: None,
			variations: None,
			disable_optical_sizing: false,
			unsynthesized: 0,
			letter_spacing: 0.0,
			word_spacing: 0.0,
			tabular_nums: false,
			ligatures: Ligatures::from_bits(0),
			kerning: Kerning::Auto,
			small_caps: false,
			line_height: LineHeight::Normal,
			transform: TextTransform::None,
			hidden: HiddenText::Normal,
			nowrap: false,
			emoji: EmojiVariant::Normal,
		}
	}
}

/// Vertical metrics of the primary font of a style, in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FontMetrics {
	/// Ascent above the baseline, rounded to whole device px like Blink
	/// ([`FontSystem::set_device_scale`]).
	pub ascent:              f32,
	/// Descent below the baseline (positive), rounded to whole device px
	/// like Blink.
	pub descent:             f32,
	/// Line gap, rounded to whole device px like Blink.
	pub line_gap:            f32,
	/// Ascent, descent and line gap as the font gives them, unrounded: the
	/// line height terminals size their rows by,
	/// where `line-height: normal` adds the rounded three.
	pub extent:              f32,
	/// Height of lowercase letters.
	pub x_height:            f32,
	/// Height of capital letters.
	pub cap_height:          f32,
	/// Distance of the underline's top below the baseline.
	pub underline_offset:    f32,
	/// Underline stroke thickness.
	pub underline_thickness: f32,
	/// Distance from the baseline up to the center of the strikeout.
	pub strikeout_position:  f32,
	/// Stroke thickness of the strikeout.
	pub strikeout_thickness: f32,
}

impl FontMetrics {
	/// Line-box height for a CSS `line-height` at font `size`.
	pub fn line_height(&self, line_height: LineHeight, size: f32) -> f32 {
		match line_height {
			LineHeight::Normal => self.ascent + self.descent + self.line_gap,
			LineHeight::Number(n) => n * size,
			LineHeight::Px(px) => px,
		}
	}
}

/// The sfnt bytes of a face (compiled in, file contents, or tables copied
/// from CoreText), shared without copying with other font consumers.
#[derive(Clone)]
pub struct FaceData(Arc<dyn AsRef<[u8]> + Send + Sync>);

impl FaceData {
	/// A shared handle to the bytes.
	pub fn shared(&self) -> Arc<dyn AsRef<[u8]> + Send + Sync> {
		Arc::clone(&self.0)
	}
}

impl Deref for FaceData {
	type Target = [u8];

	fn deref(&self) -> &[u8] {
		(*self.0).as_ref()
	}
}

impl From<&'static [u8]> for FaceData {
	fn from(data: &'static [u8]) -> Self {
		Self(Arc::new(data))
	}
}

impl From<Vec<u8>> for FaceData {
	fn from(data: Vec<u8>) -> Self {
		Self(Arc::new(data))
	}
}

impl From<Cow<'static, [u8]>> for FaceData {
	fn from(data: Cow<'static, [u8]>) -> Self {
		match data {
			Cow::Borrowed(data) => data.into(),
			Cow::Owned(data) => data.into(),
		}
	}
}

impl From<Arc<dyn AsRef<[u8]> + Send + Sync>> for FaceData {
	fn from(data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Self {
		Self(data)
	}
}

/// A face's harfrust shaping tables, read when it first shapes text.
#[derive(Default)]
pub struct LazyShaperData(OnceLock<ShaperData>);

impl LazyShaperData {
	/// A shaper builder for `font`, the face these tables are of.
	pub fn shaper<'a>(&'a self, font: &harfrust::FontRef<'a>) -> harfrust::ShaperBuilder<'a> {
		self.0.get_or_init(|| ShaperData::new(font)).shaper(font)
	}
}

/// A loaded font face: bytes for shaping plus the backend's handle for raster.
pub struct Face {
	/// sfnt bytes.
	pub data:        FaceData,
	/// Face index inside a collection.
	pub index:       u32,
	/// harfrust caches for this face, built when it first shapes text.
	pub shaper:      LazyShaperData,
	/// Design units per em.
	pub upem:        f32,
	/// CSS weight range this face serves (`@font-face` `font-weight`).
	weight:          (f32, f32),
	/// Whether the face is italic.
	pub italic:      bool,
	/// `wght` axis range.
	wght:            Option<(f32, f32)>,
	/// Intrinsic OpenType width class, in CSS percent.
	width:           f32,
	/// `wdth` axis range in CSS percent.
	wdth:            Option<(f32, f32)>,
	/// `opsz` axis minimum, default and maximum.
	opsz:            Option<(f32, f32, f32)>,
	/// Slant and italic axis ranges, if supplied by the face.
	slnt:            Option<(f32, f32)>,
	ital:            Option<(f32, f32)>,
	/// Apple private system font (`.SFNS…`), whose weights follow CoreText's
	/// mapping.
	apple_ui:        bool,
	/// Draws color glyphs.
	pub color:       bool,
	/// Platform backend state of the face.
	pub platform:    FaceHandle,
	pub(crate) svg:  backend::color::SvgDocs,
	/// Whether every printable ASCII character has a glyph.
	printable_ascii: Option<bool>,
	/// Codepoint → glyph (0 = missing) cache.
	cmap:            HashMap<u32, u16>,
}

impl Face {
	/// Parses `data` into a face.
	pub(crate) fn new(
		data: FaceData,
		index: u32,
		weight: Option<(f32, f32)>,
		italic: bool,
		apple_ui: bool,
		color: Option<bool>,
		platform: FaceHandle,
	) -> Result<Self, String> {
		let (upem, wght, wdth, opsz, slnt, ital, os2_weight, width, has_color) = {
			let font = skrifa::FontRef::from_index(&data, index).map_err(|e| e.to_string())?;
			let upem = f32::from(font.head().map_or(1000, |head| head.units_per_em()));
			let axes = font.axes();
			let range = |tag| {
				axes
					.get_by_tag(tag)
					.and_then(|axis| normalize_axis_bounds(axis.min_value(), axis.max_value()))
			};
			let has_color = has_color_tables(&font);
			let width_class = font.os2().map_or(5, |os2| os2.us_width_class());
			let width = width_percent(width_class);
			(
				upem.max(1.0),
				range(WGHT),
				font.fvar().ok().and_then(width_axis_range),
				axes.get_by_tag(OPSZ).and_then(|axis| {
					let (lo, hi) = normalize_axis_bounds(axis.min_value(), axis.max_value())?;
					let default = if axis.default_value().is_finite() {
						axis.default_value().clamp(lo, hi)
					} else {
						lo
					};
					Some((lo, default, hi))
				}),
				range(SLNT),
				range(ITAL),
				font.attributes().weight.value(),
				width,
				has_color,
			)
		};
		Ok(Self {
			data,
			index,
			shaper: LazyShaperData::default(),
			upem,
			weight: weight.or(wght).unwrap_or((os2_weight, os2_weight)),
			italic,
			wght,
			width,
			wdth,
			opsz,
			slnt,
			ital,
			apple_ui,
			color: color.unwrap_or(has_color),
			platform,
			svg: backend::color::SvgDocs::default(),
			printable_ascii: None,
			cmap: HashMap::default(),
		})
	}

	/// The `wght` axis position text of CSS `weight` draws at; `None` for a
	/// face without that axis.
	pub fn wght_at(&self, weight: f32) -> Option<f32> {
		let (lo, hi) = self.wght?;
		let position = if self.apple_ui {
			apple_wght(weight)
		} else if let Some((lo, hi)) = normalize_axis_bounds(self.weight.0, self.weight.1) {
			weight.clamp(lo, hi)
		} else {
			weight
		};
		Some(position.clamp(lo, hi))
	}

	/// Glyph for `ch`, 0 when the face lacks it.
	pub fn glyph(&mut self, ch: char) -> u16 {
		if let Some(&glyph) = self.cmap.get(&(ch as u32)) {
			return glyph;
		}
		let glyph = skrifa::FontRef::from_index(&self.data, self.index)
			.ok()
			.and_then(|font| font.charmap().map(ch))
			.map_or_default(|glyph| glyph.to_u32() as u16);
		self.cmap.insert(ch as u32, glyph);
		glyph
	}
}

/// Whether `font` carries color glyphs (sbix, COLR, CBDT or SVG tables).
pub fn has_color_tables(font: &skrifa::FontRef) -> bool {
	[b"sbix", b"COLR", b"CBDT", b"SVG "]
		.iter()
		.any(|tag| font.table_data(Tag::new(tag)).is_some())
}

/// Presentation of a grapheme cluster (UTS #51 §4): emoji (color glyphs) or
/// text (outlines).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Presentation {
	/// Monochrome text glyphs.
	Text,
	/// Color emoji glyphs.
	Emoji,
}

impl Presentation {
	/// Presentation of the grapheme `cluster` and whether text must refuse
	/// color glyphs: the first variation selector decides (VS15 text, VS16
	/// emoji, including VS16 inside ZWJ and keycap sequences), as does an
	/// emoji modifier; otherwise `variant` (`font-variant-emoji`) for an
	/// emoji character, else the base character's `Emoji_Presentation`
	/// default. Text refuses color glyphs when VS15 or `text` asked for it.
	pub(crate) fn of(cluster: &str, variant: EmojiVariant) -> (Self, bool) {
		let mut chars = cluster.chars();
		let Some(base) = chars.next() else {
			return (Self::Text, false);
		};
		let mut after_joiner = false;
		let mut joined_emoji = false;
		for ch in chars {
			match ch {
				'\u{FE0E}' => return (Self::Text, true),
				'\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}' => return (Self::Emoji, false),
				'\u{20E3}' if matches!(base, '#' | '*' | '0'..='9') => return (Self::Emoji, false),
				_ => {},
			}
			joined_emoji |= after_joiner && emoji_capable(ch);
			after_joiner = ch == '\u{200D}';
		}
		match variant {
			EmojiVariant::Text if emoji_capable(base) => (Self::Text, true),
			EmojiVariant::Emoji if emoji_capable(base) && !base.is_ascii() => (Self::Emoji, false),
			_ if emoji_presentation(base) || (joined_emoji && emoji_capable(base)) => {
				(Self::Emoji, false)
			},
			_ => (Self::Text, false),
		}
	}
}

/// Whether `ch` may present as emoji (UTS #51 `Emoji`), by the blocks that
/// hold every such character: the keycap bases, `©`, `®`, the arrows,
/// technical, geometric, miscellaneous symbols and dingbats, and the emoji
/// planes. A superset of the property inside those blocks: a character no
/// color face maps keeps its text face in fallback.
pub const fn emoji_capable(ch: char) -> bool {
	matches!(
		ch as u32,
		0x23 | 0x2A
			| 0x30..=0x39
			| 0xA9
			| 0xAE
			| 0x203C
			| 0x2049
			| 0x2122
			| 0x2139
			| 0x2194..=0x21AA
			| 0x231A..=0x23FF
			| 0x24C2
			| 0x25AA..=0x25FE
			| 0x2600..=0x27BF
			| 0x2934..=0x2935
			| 0x2B05..=0x2B55
			| 0x3030
			| 0x303D
			| 0x3297
			| 0x3299
			| 0x1F000..=0x1FAFF
	) || emoji_presentation(ch)
}

/// Whether `ch` defaults to emoji presentation: the Unicode 17
/// `Emoji_Presentation` property. Text-default emoji (✓, ★, ☀, ❤, ©, the
/// keycap bases) need VS16 to present as emoji.
pub const fn emoji_presentation(ch: char) -> bool {
	matches!(
		ch as u32,
		0x231A..=0x231B
			| 0x23E9..=0x23EC
			| 0x23F0
			| 0x23F3
			| 0x25FD..=0x25FE
			| 0x2614..=0x2615
			| 0x2648..=0x2653
			| 0x267F
			| 0x2693
			| 0x26A1
			| 0x26AA..=0x26AB
			| 0x26BD..=0x26BE
			| 0x26C4..=0x26C5
			| 0x26CE
			| 0x26D4
			| 0x26EA
			| 0x26F2..=0x26F3
			| 0x26F5
			| 0x26FA
			| 0x26FD
			| 0x2705
			| 0x270A..=0x270B
			| 0x2728
			| 0x274C
			| 0x274E
			| 0x2753..=0x2755
			| 0x2757
			| 0x2795..=0x2797
			| 0x27B0
			| 0x27BF
			| 0x2B1B..=0x2B1C
			| 0x2B50
			| 0x2B55
			| 0x1_F004
			| 0x1_F0CF
			| 0x1_F18E
			| 0x1_F191..=0x1_F19A
			| 0x1_F1E6..=0x1_F1FF
			| 0x1_F201
			| 0x1_F21A
			| 0x1_F22F
			| 0x1_F232..=0x1_F236
			| 0x1_F238..=0x1_F23A
			| 0x1_F250..=0x1_F251
			| 0x1_F300..=0x1_F320
			| 0x1_F32D..=0x1_F335
			| 0x1_F337..=0x1_F37C
			| 0x1_F37E..=0x1_F393
			| 0x1_F3A0..=0x1_F3CA
			| 0x1_F3CF..=0x1_F3D3
			| 0x1_F3E0..=0x1_F3F0
			| 0x1_F3F4
			| 0x1_F3F8..=0x1_F43E
			| 0x1_F440
			| 0x1_F442..=0x1_F4FC
			| 0x1_F4FF..=0x1_F53D
			| 0x1_F54B..=0x1_F54E
			| 0x1_F550..=0x1_F567
			| 0x1_F57A
			| 0x1_F595..=0x1_F596
			| 0x1_F5A4
			| 0x1_F5FB..=0x1_F64F
			| 0x1_F680..=0x1_F6C5
			| 0x1_F6CC
			| 0x1_F6D0..=0x1_F6D2
			| 0x1_F6D5..=0x1_F6D8
			| 0x1_F6DC..=0x1_F6DF
			| 0x1_F6EB..=0x1_F6EC
			| 0x1_F6F4..=0x1_F6FC
			| 0x1_F7E0..=0x1_F7EB
			| 0x1_F7F0
			| 0x1_F90C..=0x1_F93A
			| 0x1_F93C..=0x1_F945
			| 0x1_F947..=0x1_F9FF
			| 0x1_FA70..=0x1_FA7C
			| 0x1_FA80..=0x1_FA8A
			| 0x1_FA8E..=0x1_FAC6
			| 0x1_FAC8
			| 0x1_FACD..=0x1_FADC
			| 0x1_FADF..=0x1_FAEA
			| 0x1_FAEF..=0x1_FAF8
	)
}

/// Han ideographs and the CJK symbols, punctuation, Bopomofo and full-width
/// forms Chinese, Japanese and Korean fonts share, whose glyphs differ by
/// locale (kana and Hangul are not among them): fallback for them goes by
/// the user's locale.
#[cfg_attr(coretext, expect(dead_code, reason = "CoreText's cascade reads the locale itself"))]
pub const fn cjk_shared(ch: char) -> bool {
	matches!(
		ch as u32,
		0x2E80..=0x2FDF
			| 0x3000..=0x303F
			| 0x3100..=0x312F
			| 0x3190..=0x31EF
			| 0x3200..=0x4DBF
			| 0x4E00..=0x9FFF
			| 0xF900..=0xFAFF
			| 0xFE30..=0xFE4F
			| 0xFF00..=0xFF65
			| 0xFFE0..=0xFFEF
			| 0x2_0000..=0x3_FFFF
	)
}

/// Private Use Area characters (BMP and planes 15–16): icon fonts' glyphs,
/// Nerd Fonts' among them.
const fn private_use(ch: char) -> bool {
	matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

/// Default-ignorable format characters a face need not map for a cluster to
/// render: shaping hides them (variation selectors, joiners, tags).
const fn ignorable(ch: char) -> bool {
	matches!(
		ch,
		'\u{200B}'..='\u{200F}'
			| '\u{2060}'..='\u{206F}'
			| '\u{FE00}'..='\u{FE0F}'
			| '\u{FEFF}'
			| '\u{E0000}'..='\u{E0FFF}'
	)
}

/// A face at a variation position, optionally with synthetic italic.
pub struct FontInstance {
	/// Face this instance draws from.
	pub face:       FaceId,
	/// User-space variation settings, including explicit OpenType axes.
	#[cfg_attr(
		all(portable, not(test)),
		expect(dead_code, reason = "the portable backend reads `coords`; only tests read it there")
	)]
	pub variations: SmallVec<[(Tag, f32); 3]>,
	/// harfrust instance (normalized coordinates, feature variations).
	pub shaper:     ShaperInstance,
	/// Normalized coordinates for skrifa metrics.
	pub coords:     Vec<NormalizedCoord>,
	/// Horizontal shear in y-up coordinates applied at raster time.
	pub skew:       f32,
}

/// A font instance at a device pixel size, the unit of rasterization.
pub struct SizedFont {
	/// Font instance id.
	pub font:     u32,
	/// Size in device px.
	pub px:       f32,
	/// Platform backend state at `px`.
	pub platform: SizedHandle,
}

/// Resolution of one system family per (rounded weight, italic, width):
/// face and synthetic italic, or `None` for a miss, with the
/// [`backend::installed_generation`] it was made at. Both are redone once the
/// installed fonts change: a font installed while the app runs resolves
/// without a restart, and a match made without it (DirectWrite matches
/// against its previous snapshot while it rebuilds one) picks it.
type WeightCache = HashMap<(u16, bool, u32), (Option<(FaceId, bool)>, u64)>;

/// A family entry matched to a face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resolved {
	/// The face.
	pub face:      FaceId,
	/// Whether its italic is synthesized.
	pub synthetic: bool,
	/// The CSS weight its instances draw at: the style's, unless the entry
	/// is a face name whose style words name a weight ([`named_weight`]).
	pub weight:    f32,
}

/// A family list resolved at one weight and slant ([`FontSystem::chain`]).
struct Chain {
	/// The `font-family` list.
	families:      Vec<Family>,
	/// The weight's bits.
	weight:        u32,
	/// Whether a slanted face is requested.
	italic:        bool,
	width:         u32,
	/// [`TextStyle::unsynthesized`].
	unsynthesized: usize,
	/// What it resolves to ([`FontSystem::resolve_chain`]).
	resolved:      SmallVec<[Resolved; 4]>,
}

/// Resolved chains [`FontSystem::chain`] keeps before it starts over (a
/// `font-weight` animation resolves one per weight it passes).
const MAX_CHAINS: usize = 1024;

/// A `font-size` animation visits many distinct fractional sizes. Limit
/// derived metrics and backend advances, not the ids retained glyphs use.
pub const MAX_SIZES: usize = 1024;

/// Derived data keyed by (font instance, size bits). The current generation
/// rotates at half the budget; hits in the previous generation move forward.
pub struct SizeCache<T> {
	generations: [HashMap<(u32, u32), T>; 2],
	current:     usize,
}

impl<T> Default for SizeCache<T> {
	fn default() -> Self {
		Self { generations: Default::default(), current: 0 }
	}
}

impl<T> SizeCache<T> {
	/// Find or promote a value, creating it only on a miss. An unavailable
	/// value is not admitted and does not rotate the generations.
	pub(super) fn get_or_insert_with(
		&mut self,
		key: (u32, u32),
		create: impl FnOnce() -> Option<T>,
	) -> Option<&mut T> {
		let [first, second] = &mut self.generations;
		let (current, previous) = if self.current == 0 {
			(first, second)
		} else {
			(second, first)
		};
		let full = current.len() >= MAX_SIZES / 2;
		match current.entry(key) {
			Entry::Occupied(entry) => Some(entry.into_mut()),
			Entry::Vacant(entry) => {
				let value = previous.remove(&key).or_else(create)?;
				if full {
					// Switch maps instead of moving them, so a current hit
					// needs only one lookup even at the rotation boundary.
					previous.clear();
					self.current ^= 1;
					Some(previous.entry(key).or_insert(value))
				} else {
					Some(entry.insert(value))
				}
			},
		}
	}

	fn clear(&mut self) {
		for generation in &mut self.generations {
			generation.clear();
		}
		self.current = 0;
	}

	#[cfg(test)]
	pub(super) fn len(&self) -> usize {
		self.generations.iter().map(HashMap::len).sum()
	}

	#[cfg(test)]
	pub(super) fn contains_key(&self, key: (u32, u32)) -> bool {
		self
			.generations
			.iter()
			.any(|generation| generation.contains_key(&key))
	}
}

/// What a face name (`JetBrains Mono Light Italic`) reads as: the family its
/// leading words name and the weight and slant its trailing style words
/// name.
#[derive(Clone, Debug)]
struct FaceName {
	/// The registered family's key ([`normalize_family`]), or the installed
	/// family as typed.
	family:     Arc<str>,
	/// Whether `family` is a registered (`@font-face`) family.
	registered: bool,
	/// The weight the style words name (`Light`: 300); `None` when they
	/// only name a slant.
	weight:     Option<f32>,
	/// The style words name an italic or oblique face.
	italic:     bool,
}

/// Family lookup key: lowercase without spaces, hyphens or underscores, so
/// `Fira Code Nerd Font` finds the installed `FiraCode Nerd Font` and
/// PostScript names match too.
pub fn family_key(name: &str) -> String {
	name
		.trim()
		.trim_matches(['"', '\''])
		.chars()
		.filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
		.flat_map(char::to_lowercase)
		.collect()
}

/// A font family a font picker offers ([`FontSystem::families`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FamilyInfo {
	/// The family's name as the platform lists it (or as it was registered):
	/// what a family list names it by.
	pub name:         String,
	/// Localized display name for the active locale when it differs from
	/// [`Self::name`].
	pub display_name: Option<String>,
	/// Whether its faces are fixed-pitch, fit for a terminal grid and code.
	pub mono:         bool,
	/// Whether it draws pictures, not letters (Webdings, Zapf Dingbats,
	/// emoji): its name drawn in it reads as nothing.
	pub symbol:       bool,
	/// Whether the app registered it ([`FontSystem::add_face_data`]) rather
	/// than the system having it installed.
	pub registered:   bool,
}

impl FamilyInfo {
	/// The name shown to users: the localized display name when present, else
	/// the canonical [`Self::name`].
	pub fn display_name(&self) -> &str {
		self.display_name.as_deref().unwrap_or(&self.name)
	}
}

/// Normalizes a BCP 47 / POSIX locale tag for ASCII case-insensitive matching.
#[cfg(any(not(coretext), test))]
fn normalize_locale_tag(tag: &str) -> String {
	tag.trim().replace('_', "-").to_ascii_lowercase()
}

/// Chooses the best localized family name from `(locale_tag, name)` entries for
/// `locale`, returning `None` for English, when no suitable translation exists,
/// or when it matches `canonical` after [`family_key`] normalization.
///
/// Simplified and Traditional Chinese candidates are kept strictly disjoint so
/// a `zh-Hans` UI never picks a `zh-TW` font name and vice versa. Serbian,
/// Cyrillic unless its tag says Latin, takes a name in the other script last.
#[cfg(any(not(coretext), test))]
pub fn pick_localized_name<'a>(
	entries: impl IntoIterator<Item = (&'a str, &'a str)>,
	canonical: &str,
	locale: &stencil_i18n::Locale,
) -> Option<String> {
	if locale.language() == "en" {
		return None;
	}
	let exact = normalize_locale_tag(locale.tag());
	let canonical_key = family_key(canonical);
	let mut best: Option<(usize, &str)> = None;

	if locale.language() == "zh" {
		let is_hant = matches!(locale.script(), Some("Hant"))
			|| (locale.script().is_none() && matches!(locale.region(), Some("TW" | "HK" | "MO")));
		let defaults: &[&str] = if is_hant && matches!(locale.region(), Some("HK" | "MO")) {
			&["zh-hk", "zh-mo", "zh-hant-hk", "zh-hant-mo", "zh-hant", "zh-tw", "zh-hant-tw"]
		} else if is_hant {
			&["zh-tw", "zh-hant-tw", "zh-hant", "zh-hk", "zh-hant-hk", "zh-mo", "zh-hant-mo"]
		} else if locale.region() == Some("SG") {
			&["zh-sg", "zh-hans-sg", "zh-hans", "zh-cn", "zh-hans-cn"]
		} else {
			&["zh-cn", "zh-hans-cn", "zh-hans", "zh-sg", "zh-hans-sg"]
		};
		let mut candidates = Vec::with_capacity(defaults.len() + 1);
		candidates.push(exact.as_str());
		for &tag in defaults {
			if !candidates.contains(&tag) {
				candidates.push(tag);
			}
		}
		for (tag, name) in entries {
			if name.trim().is_empty() {
				continue;
			}
			let norm = normalize_locale_tag(tag);
			let Some(rank) = candidates.iter().position(|&c| c == norm) else {
				continue;
			};
			if best.is_none_or(|(prev, _)| rank < prev) {
				best = Some((rank, name));
			}
		}
	} else {
		let primary = locale.language().to_ascii_lowercase();
		let mut parents = Vec::with_capacity(2);
		if let (Some(script), Some(_)) = (locale.script(), locale.region()) {
			parents.push(normalize_locale_tag(&format!("{primary}-{script}")));
		}
		if primary != exact {
			parents.push(primary.clone());
		}
		let latin = locale.script() == Some("Latn");
		for (tag, name) in entries {
			if name.trim().is_empty() {
				continue;
			}
			let norm = normalize_locale_tag(tag);
			let rank = if norm == exact {
				0
			} else if let Some(pos) = parents.iter().position(|p| p == &norm) {
				1 + pos
			} else if norm.split('-').next() == Some(primary.as_str()) {
				100 + usize::from(norm.split('-').any(|part| part == "latn") != latin)
			} else {
				continue;
			};
			if best.is_none_or(|(prev, _)| rank < prev) {
				best = Some((rank, name));
			}
		}
	}

	let (_, matched) = best?;
	(family_key(matched) != canonical_key).then(|| matched.to_owned())
}

/// Whether `font` is fixed-pitch: its `post` table says so, or `i`, `M` and
/// `W` (narrow, wide and widest in any proportional face) advance alike.
fn fixed_pitch(font: &skrifa::FontRef) -> bool {
	if font.post().is_ok_and(|post| post.is_fixed_pitch() != 0) {
		return true;
	}
	let charmap = font.charmap();
	let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
	let advance = |ch| metrics.advance_width(charmap.map(ch)?);
	let i = advance('i');
	i.is_some() && i == advance('M') && i == advance('W')
}

/// Whether `font` draws pictures, not letters: its `OS/2` family class is
/// Symbolic, or its `cmap` is a Windows symbol one (Webdings, Wingdings).
pub fn symbolic(font: &skrifa::FontRef) -> bool {
	const SYMBOLIC_CLASS: i16 = 12;
	font
		.os2()
		.is_ok_and(|os2| os2.s_family_class() >> 8 == SYMBOLIC_CLASS)
		|| font.cmap().is_ok_and(|cmap| {
			cmap
				.encoding_records()
				.iter()
				.any(|r| r.platform_id() == PlatformId::Windows && r.encoding_id() == 0)
		})
}

/// Told of each character no registered or installed face draws as text
/// ([`FontSystem::on_missing`]), once per character.
#[cfg(portable)]
pub type MissingHook = Box<dyn FnMut(char) + Send>;

/// Load state of the private-use fallback face
/// ([`FontSystem::add_private_use_fallback`]).
enum Symbols {
	/// None registered: the platform's cascade answers private-use
	/// characters too.
	Unregistered,
	/// Registered; no private-use character has needed it yet.
	Unloaded(FaceData, u32),
	/// Loaded as this face.
	Face(FaceId),
	/// Its bytes do not parse.
	Broken,
}

/// Registry of faces plus every cache of the text stack (matching, fallback,
/// instances, metrics, shaping).
pub struct FontSystem {
	/// Loaded faces.
	pub(crate) faces:         Vec<Face>,
	/// Registered `@font-face` families by lowercase name.
	families:                 HashMap<String, SmallVec<[FaceId; 4]>>,
	/// System family lookups: name → (weight, italic) → face and synthetic
	/// italic.
	system:                   HashMap<String, WeightCache>,
	/// Face names that name no family ([`FontSystem::face_name`]) → how they
	/// read (`None` for a miss), with the [`backend::installed_generation`]
	/// that reading was made at.
	face_names:               HashMap<String, (Option<FaceName>, u64)>,
	/// Installed faces the DirectWrite or portable backend loaded (CoreText
	/// keeps them itself).
	#[cfg(not(coretext))]
	pub(crate) installed:     backend::Installed,
	/// System faces by PostScript name.
	#[cfg_attr(not(coretext), expect(dead_code, reason = "no system faces without CoreText"))]
	pub(crate) by_postscript: HashMap<String, FaceId>,
	/// Generic/system family → registered family (lowercase) used when the
	/// platform has no such font.
	aliases:                  HashMap<Family, String>,
	/// Resolved family chains by hash of their [`Chain`] key, collisions
	/// told apart by comparing it: valid while the registered families,
	/// aliases and installed fonts stand (cleared when one changes).
	chains:                   HashMap<u64, SmallVec<[Chain; 1]>>,
	/// The [`backend::installed_generation`] `chains` were resolved at.
	chains_generation:        u64,
	/// Explicitly registered family faces in registration order.
	registered_faces:         Vec<FaceId>,
	/// Registered fallback by (base character, primary face, presentation,
	/// weight).
	registered_fallbacks:     HashMap<(char, FaceId, Presentation, u16), Option<FaceId>>,
	/// Cascade fallback: (codepoint, primary face, presentation, weight) →
	/// face.
	fallbacks:                HashMap<(u32, FaceId, Presentation, u16), Option<FaceId>>,
	/// The [`Self::fallback_revision`] `fallbacks` was last populated at.
	fallback_rev:             u64,
	/// Registrations that changed what the cascade answers, and device
	/// scale changes ([`FontSystem::cascade_generation`]).
	cascade:                  u64,
	/// Device px per CSS px vertical metrics round in
	/// ([`FontSystem::set_device_scale`]).
	device_scale:             f32,
	/// The private-use fallback face, loaded on first use.
	symbols:                  Symbols,
	/// The host's face for emoji-presentation clusters, ahead of the family
	/// list.
	emoji:                    Option<FaceId>,
	/// Faces registered for the cascade alone
	/// ([`FontSystem::add_fallback_data`]), in registration order.
	#[cfg(portable)]
	pub(crate) cascade_faces: Vec<FaceId>,
	/// Told of characters no face draws ([`FontSystem::on_missing`]).
	#[cfg(portable)]
	missing:                  Option<MissingHook>,
	/// The characters `missing` was told of.
	#[cfg(portable)]
	told:                     HashSet<char>,
	/// Interned font instances.
	pub(crate) fonts:         Vec<FontInstance>,
	/// Face, synthetic italic and ordered design coordinates → instance id.
	font_ids:                 HashMap<InstanceKey, u32>,
	/// Interned sized fonts.
	pub(crate) sized:         Vec<SizedFont>,
	/// (instance, px bits) → sized id.
	sized_ids:                HashMap<(u32, u32), u32>,
	/// (instance, size bits) → metrics.
	metrics:                  SizeCache<FontMetrics>,
	/// Unrounded metrics in ems, keyed by instance.
	raw_metrics:              HashMap<u32, FontMetrics>,
	/// Font-relative ratios, keyed by instance.
	length_metrics:           HashMap<u32, FontLengthMetrics>,
	/// The upright zero advance in ems, looked up only for vertical `ch`.
	upright_zero:             HashMap<u32, f32>,
	/// (instance, glyph) → its ink in ems ([`FontSystem::ink`]).
	pub(crate) inks:          HashMap<(u32, u16), Option<Rect>>,
	/// (instance, glyph) → its ink row by row ([`FontSystem::ink_across`]).
	pub(crate) ink_rows:      HashMap<(u32, u16), crate::raster::InkRows>,
	/// Shaping results and reusable buffers.
	pub(crate) shaping:       ShapeCache,
	/// Buffer a paragraph's glyphs are placed in before it takes its copy.
	pub(crate) placed:        Vec<crate::layout::PlacedGlyph>,
	/// The registration calls that succeeded, in order
	/// ([`FontSystem::registrations`]).
	pub(crate) registrations: Vec<Registration>,
	/// Host values keyed by type, valid as long as their registrations stand.
	derived:                  HashMap<TypeId, Box<dyn Any + Send + Sync>>,
	/// Recently used outline bytes, including failed CoreText table reads.
	#[cfg(coretext)]
	outline_faces:            SmallVec<[(FaceId, Option<FaceData>); 4]>,
}

impl Default for FontSystem {
	fn default() -> Self {
		Self::new()
	}
}

impl FontSystem {
	/// An empty registry; system fonts are loaded on demand.
	pub fn new() -> Self {
		Self {
			faces: Vec::new(),
			families: HashMap::default(),
			system: HashMap::default(),
			face_names: HashMap::default(),
			by_postscript: HashMap::default(),
			#[cfg(not(coretext))]
			installed: backend::Installed::new(),
			aliases: HashMap::default(),
			chains: HashMap::default(),
			chains_generation: 0,
			registered_faces: Vec::new(),
			registered_fallbacks: HashMap::default(),
			fallbacks: HashMap::default(),
			fallback_rev: stencil_i18n::revision(),
			cascade: 0,
			device_scale: 1.0,
			symbols: Symbols::Unregistered,
			emoji: None,
			#[cfg(portable)]
			cascade_faces: Vec::new(),
			#[cfg(portable)]
			missing: None,
			#[cfg(portable)]
			told: HashSet::default(),
			fonts: Vec::new(),
			font_ids: HashMap::default(),
			sized: Vec::new(),
			sized_ids: HashMap::default(),
			metrics: SizeCache::default(),
			raw_metrics: HashMap::default(),
			length_metrics: HashMap::default(),
			upright_zero: HashMap::default(),
			inks: HashMap::default(),
			ink_rows: HashMap::default(),
			shaping: ShapeCache::default(),
			placed: Vec::new(),
			registrations: Vec::new(),
			derived: HashMap::default(),
			#[cfg(coretext)]
			outline_faces: SmallVec::new(),
		}
	}

	/// Registers an `@font-face`: `family` served by the font at `path` for
	/// CSS weights `weight` (e.g. `(100., 900.)` for a variable face) and style.
	pub fn add_face(
		&mut self,
		family: &str,
		path: &Path,
		weight: (f32, f32),
		italic: bool,
	) -> Result<(), Error> {
		let _span = tracing::debug_span!("font_load", path = %path.display()).entered();
		let data = fs::read(path).map_err(|source| Error::Io { path: path.to_owned(), source })?;
		self.add_face_data(family, data, weight, italic)
	}

	/// Registers each readable OpenType face under `dir` in path order,
	/// returning the number registered.
	pub fn load_dir(&mut self, dir: &Path) -> usize {
		let mut paths = Vec::new();
		collect_font_files(dir, &mut paths);
		paths.sort_unstable();
		let mut count = 0;
		for path in paths {
			let Ok(bytes) = fs::read(&path) else {
				continue;
			};
			let data = FaceData::from(bytes);
			let Ok(file) = FileRef::new(&data) else {
				continue;
			};
			for (index, font) in file.fonts().enumerate() {
				let Ok(font) = font else {
					continue;
				};
				let Some(family) =
					font_name(&font, [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME])
				else {
					continue;
				};
				let attributes = font.attributes();
				let weight = font.axes().get_by_tag(WGHT).map_or_else(
					|| (attributes.weight.value(), attributes.weight.value()),
					|axis| (axis.min_value(), axis.max_value()),
				);
				let italic = !matches!(attributes.style, Style::Normal);
				let index = index as u32;
				if self
					.add_indexed_face(&family, data.clone(), index, weight, italic)
					.is_ok()
				{
					if family == "Symbols Nerd Font" {
						self.set_private_use_fallback(data.clone(), index);
					}
					count += 1;
				}
			}
		}
		count
	}

	/// Registers an `@font-face` from font file bytes: `family` served for CSS
	/// weights `weight` (e.g. `(100., 900.)` for a variable face) and style.
	/// `'static` bytes (`include_bytes!`) are borrowed and shared bytes
	/// ([`FaceData`]) shared, not copied.
	pub fn add_face_data(
		&mut self,
		family: &str,
		data: impl Into<FaceData>,
		weight: (f32, f32),
		italic: bool,
	) -> Result<(), Error> {
		self.add_indexed_face(family, data.into(), 0, weight, italic)
	}

	/// Registers one face of an SFNT file or collection so registration replay
	/// preserves its index.
	pub(crate) fn add_indexed_face(
		&mut self,
		family: &str,
		data: FaceData,
		index: u32,
		weight: (f32, f32),
		italic: bool,
	) -> Result<(), Error> {
		let _span = tracing::debug_span!("font_register", bytes = data.len()).entered();
		let weight = (weight.0.min(weight.1), weight.0.max(weight.1));
		let face =
			Face::new(data.clone(), index, Some(weight), italic, false, None, Default::default())
				.map_err(|message| Error::Parse { family: family.to_owned(), message })?;
		let id = self.push_face(face);
		self.registered_faces.push(id);
		self.registered_fallbacks.clear();
		self
			.families
			.entry(normalize_family(family))
			.or_default()
			.push(id);
		self.registrations.push(Registration::Face {
			family: family.to_owned(),
			data,
			index,
			weight,
			italic,
		});
		self.derived.clear();
		// A previously missing family (or a better match for a known one)
		// can change the primary face of text and font-relative lengths.
		self.face_names.clear();
		self.chains.clear();
		self.cascade += 1;
		Ok(())
	}

	/// Adds the font files under `dir` (recursively) to the installed fonts the
	/// platform's font directories provide: their families resolve by name
	/// and cascade fallback searches them. Portable backend only; CoreText
	/// and DirectWrite enumerate installed fonts themselves.
	#[cfg(portable)]
	pub fn add_font_dir(&mut self, dir: &Path) {
		self.installed.add_dir(dir);
		self.system.clear();
		self.face_names.clear();
		self.chains.clear();
		self.fallbacks.clear();
		self.cascade += 1;
	}

	/// Sets the face for emoji-presentation graphemes, even when their style
	/// names another emoji font. Text presentation stays in the normal cascade.
	///
	/// # Errors
	/// [`Error::Parse`] if the font data cannot be read.
	pub fn set_emoji_face(&mut self, name: &str, data: impl Into<FaceData>) -> Result<(), Error> {
		let data = data.into();
		let face = self.add_cascade_face(name, &data, 0)?;
		if self.emoji.replace(face).is_some() {
			self
				.registrations
				.retain(|registration| !matches!(registration, Registration::Emoji { .. }));
		}
		self
			.registrations
			.push(Registration::Emoji { name: name.to_owned(), data });
		Ok(())
	}

	fn add_cascade_face(
		&mut self,
		name: &str,
		data: &FaceData,
		index: u32,
	) -> Result<FaceId, Error> {
		let _span = tracing::debug_span!("font_register", bytes = data.len()).entered();
		let face = Face::new(data.clone(), index, None, false, false, None, FaceHandle::default())
			.map_err(|message| Error::Parse { family: name.to_owned(), message })?;
		self.derived.clear();
		self.cascade += 1;
		Ok(self.push_face(face))
	}

	/// Registers face `index` of a font file (0 unless it is a collection) no
	/// family names, for the cascade alone: a character no family of a run
	/// maps tries these faces in registration order, then the installed
	/// fonts. `@font-face` families ([`Self::add_face`]) never join the
	/// cascade: they draw only runs whose family list names them or aliases
	/// to them, as in Chrome. For hosts without installed fonts (the web).
	/// `name` labels a parse error.
	///
	/// Text laid out before keeps the faces it took until its owner lays it
	/// out again ([`Self::cascade_generation`]).
	#[cfg(portable)]
	pub fn add_fallback_data(
		&mut self,
		name: &str,
		data: impl Into<FaceData>,
		index: u32,
	) -> Result<(), Error> {
		let data = data.into();
		let id = self.add_cascade_face(name, &data, index)?;
		self.cascade_faces.push(id);
		self
			.registrations
			.push(Registration::Fallback { name: name.to_owned(), data, index });
		self.fallbacks.clear();
		Ok(())
	}

	/// Registers face 0 of a font file as the face private-use characters
	/// (U+E000–U+F8FF, planes 15 and 16) take when no family of their style
	/// maps them, ahead of the platform's cascade, on every backend: their
	/// codepoints mean nothing across fonts, so the cascade would draw
	/// whatever an installed font happens to put there (constructed-script
	/// letters, Last Resort boxes). Apps showing icon-font text register an
	/// icon font here (e.g. Nerd Fonts' symbols). The bytes are kept as
	/// they are and parsed on the first private-use character that needs
	/// them; bytes that do not parse are reported then and leave those
	/// characters to the cascade. A later call replaces the face.
	///
	/// Text laid out before keeps the faces it took until its owner lays it
	/// out again ([`Self::cascade_generation`], which moves only when the
	/// cascade answered a character before: registered ahead of any text,
	/// nothing has to shape again).
	pub fn add_private_use_fallback(&mut self, data: impl Into<FaceData>) {
		self.set_private_use_fallback(data.into(), 0);
	}

	/// Registers a private-use fallback at its collection index for replay.
	pub(crate) fn set_private_use_fallback(&mut self, data: FaceData, index: u32) {
		self.symbols = Symbols::Unloaded(data.clone(), index);
		self
			.registrations
			.retain(|registration| !matches!(registration, Registration::PrivateUse { .. }));
		self
			.registrations
			.push(Registration::PrivateUse { data, index });
		self.derived.clear();
		if !self.fallbacks.is_empty() {
			self.fallbacks.clear();
			self.cascade += 1;
		}
	}

	/// Counts changes to face selection, fallback and miss handling. A new
	/// named face or alias can change the primary font even without a
	/// missing glyph, so both shaping and CSS font lengths depend on this.
	/// A new [`Self::set_device_scale`] counts too: the metrics and line
	/// struts of text laid out before differ. So does a new language, which
	/// Han fallback may follow, and a deferred fallback search settling
	/// (`defer_fallback`). The counters only grow, so their sum moves
	/// whenever one does.
	pub fn cascade_generation(&self) -> u64 {
		self.cascade + self.fallback_revision()
	}

	/// Counts what changes the cascade's answers from outside: languages and
	/// settled deferred searches.
	fn fallback_revision(&self) -> u64 {
		let revision = stencil_i18n::revision();
		#[cfg(portable)]
		let revision = revision + self.installed.settled();
		revision
	}

	/// Has a worker find and read installed fallback faces. Searching for
	/// coverage and reading a selected font can both block on a cold disk.
	/// Text draws with the best face known meanwhile (`.notdef` with none).
	/// Once an answer is ready, [`Self::cascade_generation`] moves and `wake`
	/// wakes the owner to lay out again. One-shot registries, such as a
	/// headless session's, leave this off and wait for the fonts. A later
	/// call replaces the wake.
	#[cfg(portable)]
	pub fn defer_fallback(&mut self, wake: Wake) {
		self.installed.defer(wake);
	}

	/// Lays text out for a display of `scale` device px per CSS px (1 by
	/// default), as Blink does under zoom-for-DSF: font ascent, descent and
	/// line gap round to whole device px ([`FontMetrics`]) and line struts
	/// floor their half-leading to whole device px, so a baseline lands
	/// where Chrome puts it on that display. At 1 nothing changes. A new
	/// scale moves [`Self::cascade_generation`], so text laid out before
	/// lays out again.
	pub fn set_device_scale(&mut self, scale: f32) {
		if self.device_scale != scale {
			self.device_scale = scale;
			self.metrics.clear();
			self.cascade += 1;
		}
	}

	/// Device px per CSS px text lays out for ([`Self::set_device_scale`]).
	pub const fn device_scale(&self) -> f32 {
		self.device_scale
	}

	/// Has `hook` told of each character the cascade finds no face to draw
	/// as text, the first time it looks: hosts without installed fonts (a
	/// browser tab) fetch faces for them and register them with
	/// [`Self::add_fallback_data`]. Control, format and private-use
	/// characters, and emoji, which the registered color face draws, are
	/// never told. Text shaped before shapes again
	/// ([`Self::cascade_generation`]), so the characters it missed are told
	/// too.
	#[cfg(portable)]
	pub fn on_missing(&mut self, hook: impl FnMut(char) + Send + 'static) {
		self.missing = Some(Box::new(hook));
		self.fallbacks.clear();
		self.cascade += 1;
	}

	/// Appends `face` to the registry.
	pub(crate) fn push_face(&mut self, face: Face) -> FaceId {
		let id = self.faces.len() as FaceId;
		self.faces.push(face);
		id
	}

	/// Resolves the generic/system `family` (`system-ui`, `monospace`,
	/// `sans-serif`, …) to the registered family `to` when the platform has no
	/// font for it, e.g. on the web where no system fonts exist.
	pub fn alias(&mut self, family: Family, to: &str) {
		let family = match family {
			Family::Named(name) => Family::from_name(&name),
			generic => generic,
		};
		let target = normalize_family(to);
		if self.aliases.get(&family) == Some(&target) {
			return;
		}
		self.aliases.insert(family.clone(), target);
		self.chains.clear();
		self
			.registrations
			.push(Registration::Alias { family, to: to.to_owned() });
		self.derived.clear();
		self.cascade += 1;
	}

	/// Counts changes to the installed fonts: [`Self::families`] lists anew
	/// once it moves.
	pub fn installed_generation(&self) -> u64 {
		backend::installed_generation()
	}

	/// Every family a family list can name, sorted by name: the registered
	/// `@font-face` families, then the installed ones no registered one
	/// shadows ([`family_key`]), each once. Platform faces' names starting
	/// with `.` (hidden system faces) are left out.
	///
	/// The installed ones are listed once per change to the installed fonts
	/// ([`backend::installed_generation`]); the first listing asks the
	/// platform's font service about every installed face.
	pub fn families(&self) -> Vec<FamilyInfo> {
		let _span = tracing::debug_span!("font_families").entered();
		let mut at = HashMap::<String, usize>::default();
		let mut families: Vec<FamilyInfo> = Vec::new();
		for registration in &self.registrations {
			let Registration::Face { family, data, index, .. } = registration else {
				continue;
			};
			let font = FontRef::from_index(data, *index).ok();
			let mono = font.as_ref().is_some_and(fixed_pitch);
			let key = family_key(family);
			if let Some(&i) = at.get(&key) {
				families[i].mono |= mono;
				continue;
			}
			at.insert(key, families.len());
			families.push(FamilyInfo {
				name: family.clone(),
				display_name: None,
				mono,
				symbol: font.as_ref().is_some_and(symbolic),
				registered: true,
			});
		}
		for family in backend::installed_families(self).iter() {
			if let Entry::Vacant(slot) = at.entry(family_key(&family.name)) {
				slot.insert(families.len());
				families.push(family.clone());
			}
		}
		families.sort_by_cached_key(|family| family.display_name().to_lowercase());
		families
	}

	/// The faces and aliases registered so far, for renderers that rebuild
	/// this registry elsewhere (a worker thread laying out diagram or model
	/// text). Copies the registration list once; the bytes are shared.
	pub fn registrations(&self) -> FontRegistrations {
		FontRegistrations(Arc::from(self.registrations.as_slice()))
	}

	/// Shares one derived value per type until a registration changes the
	/// snapshot used to build it.
	pub fn derived<T: Any + Clone + Send + Sync>(
		&mut self,
		build: impl FnOnce(&FontRegistrations) -> T,
	) -> T {
		let key = TypeId::of::<T>();
		if let Some(value) = self.derived.get(&key) {
			return value.downcast_ref::<T>().unwrap().clone();
		}
		let value = build(&self.registrations());
		self.derived.insert(key, Box::new(value.clone()));
		value
	}

	/// Metrics of the primary font of `style` at `style.size`.
	pub fn metrics(&mut self, style: &TextStyle) -> FontMetrics {
		let font = self.primary_font(style);
		self.font_metrics(font, style.size)
	}

	/// The face layout draws `ch` with in `style`, with its id: the designated
	/// emoji face for emoji it maps ([`Self::set_emoji_face`]), else the first
	/// family that maps it, else the private-use fallback
	/// ([`Self::add_private_use_fallback`]) for a private-use character,
	/// else the platform's fallback cascade from the
	/// primary face (as for a grapheme cluster of that one character).
	/// `None` when no face maps `ch`.
	pub fn face_for_char(&mut self, style: &TextStyle, ch: char) -> Option<(FaceId, &Face)> {
		let mut chain = Vec::new();
		self.resolve_chain(style, &mut chain);
		let mut utf8 = [0; char::MAX_LEN_UTF8];
		let id = self
			.face_for_cluster(&chain, ch.encode_utf8(&mut utf8), style, false)
			.face;
		let face = &mut self.faces[id as usize];
		(face.glyph(ch) != 0).then_some((id, &*face))
	}

	/// [`Self::face_for_char`] for consumers that draw glyphs from the face's
	/// own tables. On macOS a face whose glyphs CoreText alone can draw
	/// (`PingFang`'s `hvgl` outlines on recent macOS) gives way to the first
	/// face of CoreText's cascade list that maps `ch` with outlines or glyph
	/// images, such as Hiragino Sans for Chinese. `None` when no such face
	/// maps `ch`.
	pub fn drawable_face_for_char(
		&mut self,
		style: &TextStyle,
		ch: char,
	) -> Option<(FaceId, &Face)> {
		let (id, _) = self.face_for_char(style, ch)?;
		#[cfg(coretext)]
		let id = {
			let face = &mut self.faces[id as usize];
			if face.platform.has_glyph_tables(&face.data, face.index) {
				id
			} else {
				let mut chain = Vec::new();
				self.resolve_chain(style, &mut chain);
				backend::drawable_fallback(self, chain[0].face, ch, whole_weight(chain[0].weight))?
			}
		};
		Some((id, &self.faces[id as usize]))
	}

	/// Shares face `id`'s font bytes with outline consumers, including the full
	/// tables of a CoreText system face.
	pub fn outline_data(&mut self, id: FaceId) -> Option<FaceData> {
		#[cfg(not(coretext))]
		return Some(self.faces.get(id as usize)?.data.clone());

		#[cfg(coretext)]
		{
			if let Some(at) = self.outline_faces.iter().position(|(face, _)| *face == id) {
				self.outline_faces[at..].rotate_left(1);
			} else {
				let face = self.faces.get_mut(id as usize)?;
				let outline = FontRef::from_index(&face.data, face.index).is_ok_and(|font| {
					[b"glyf", b"CFF ", b"CFF2"]
						.iter()
						.any(|tag| font.table_data(Tag::new(tag)).is_some())
				});
				let data = if outline || face.data.starts_with(b"ttcf") {
					Some(face.data.clone())
				} else {
					face.platform.outlines(&face.data).map(FaceData::from)
				};
				if self.outline_faces.len() == self.outline_faces.inline_size() {
					self.outline_faces.remove(0);
				}
				self.outline_faces.push((id, data));
			}
			self.outline_faces.last().and_then(|(_, data)| data.clone())
		}
	}

	/// The family name (the face's `name` table: typographic family, else
	/// family) of the face the first resolvable family of `style` resolves
	/// to, its CSS primary font; `None` when none resolves (its text would
	/// fall back to the system UI font).
	pub fn resolved_family(&mut self, style: &TextStyle) -> Option<String> {
		let found = (0..style.families.len()).find_map(|at| self.resolve_at(style, at))?;
		let face = &self.faces[found.face as usize];
		let font = skrifa::FontRef::from_index(&face.data, face.index).ok()?;
		font_name(&font, [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME])
	}

	/// The face [`Self::resolved_family`] finds, named as its family and
	/// then its style unless that is regular: `JetBrains Mono Light Italic`,
	/// `SF Mono`. A static face's style is its `name` table's (typographic
	/// subfamily, else subfamily); a variable face's is the weight it draws
	/// at (`Light`, `Bold`), then `Italic` for an italic face, as its `name`
	/// table names only its default instance. `None` when no family of
	/// `style` resolves.
	pub fn resolved_face(&mut self, style: &TextStyle) -> Option<String> {
		let found = (0..style.families.len()).find_map(|at| self.resolve_at(style, at))?;
		let face = &self.faces[found.face as usize];
		let font = skrifa::FontRef::from_index(&face.data, face.index).ok()?;
		let family = font_name(&font, [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME])?;
		let named = if face.wght.is_some() {
			let word = weight_name(found.weight.clamp(face.weight.0, face.weight.1));
			Some(match (word, face.italic) {
				("", true) => "Italic".to_owned(),
				(word, true) => format!("{word} Italic"),
				(word, false) => word.to_owned(),
			})
		} else {
			font_name(&font, [StringId::TYPOGRAPHIC_SUBFAMILY_NAME, StringId::SUBFAMILY_NAME])
		};
		let words = named.as_deref().map_or_default(str::trim);
		if words.is_empty() || words.eq_ignore_ascii_case("regular") {
			Some(family)
		} else {
			Some(format!("{family} {words}"))
		}
	}

	/// Metrics of font instance `font` at `size` CSS px, snapping native
	/// line metrics to device pixels while keeping the raw extent.
	pub(crate) fn font_metrics(&mut self, font: u32, size: f32) -> FontMetrics {
		let key = (font, size.to_bits());
		if let Some(metrics) = self.metrics.get_or_insert_with(key, || None) {
			return *metrics;
		}
		let mut metrics = self.unrounded_metrics(font, size);
		let scale = self.device_scale;
		let device_px = |v: f32| (v * scale).round() / scale;
		metrics.ascent = device_px(metrics.ascent);
		metrics.descent = device_px(metrics.descent);
		metrics.line_gap = device_px(metrics.line_gap);
		*self
			.metrics
			.get_or_insert_with(key, || Some(metrics))
			.unwrap()
	}

	/// Unrounded metrics of the style's primary font.
	pub fn primary_unrounded_metrics(&mut self, style: &TextStyle) -> FontMetrics {
		let id = self.primary_font(style);
		self.unrounded_metrics(id, style.size)
	}

	/// Font-relative length metrics from the primary face, without glyph
	/// fallback.
	pub fn length_metrics(&mut self, style: &TextStyle) -> FontLengthMetrics {
		let id = self.primary_font(style);
		self.instance_length_metrics(id, style)
	}

	fn instance_length_metrics(&mut self, id: u32, style: &TextStyle) -> FontLengthMetrics {
		let raw = self.raw_metrics(id);
		let instance = &self.fonts[id as usize];
		let face = &self.faces[instance.face as usize];
		let mut metrics = *self.length_metrics.entry(id).or_insert_with(|| {
			let Ok(font) = FontRef::from_index(&face.data, face.index) else {
				return FontLengthMetrics::default();
			};
			let glyphs = font.glyph_metrics(Size::unscaled(), LocationRef::new(&instance.coords));
			let charmap = font.charmap();
			let advance = |ch| {
				glyphs
					.advance_width(charmap.map(ch)?)
					.map(|v| v / face.upem)
			};
			FontLengthMetrics {
				x_height:          Some(raw.x_height),
				zero_advance:      advance('0'),
				cap_height:        Some(raw.cap_height),
				ascent:            Some(raw.ascent),
				water_advance:     advance('水'),
				line_height:       Some(raw.extent),
				uses_optical_size: false,
			}
		});
		metrics.uses_optical_size = !style.disable_optical_sizing
			&& face.opsz.is_some()
			&& !style.variations().iter().any(|(tag, _)| tag == b"opsz");
		metrics
	}

	/// Font-relative metrics for an upright inline axis. CSS uses the vertical
	/// advance of the primary face's `0`, or one em when unavailable.
	pub fn upright_length_metrics(&mut self, style: &TextStyle) -> FontLengthMetrics {
		let id = self.primary_font(style);
		let mut metrics = self.instance_length_metrics(id, style);
		let instance = &self.fonts[id as usize];
		let face = &self.faces[instance.face as usize];
		metrics.zero_advance = Some(*self.upright_zero.entry(id).or_insert_with(|| {
			let advance = || {
				let font = FontRef::from_index(&face.data, face.index).ok()?;
				let zero = font.charmap().map('0')?;
				let advance = f32::from(font.vmtx().ok()?.advance(zero)?);
				let delta = font
					.vvar()
					.ok()
					.and_then(|table| table.advance_height_delta(zero, &instance.coords).ok())
					.map_or(0.0, |delta| delta.to_f64() as f32);
				Some((advance + delta) / face.upem)
			};
			advance().unwrap_or(1.0)
		}));
		metrics
	}

	/// Shapes the terminal's `0` in horizontal text, using the same fallback
	/// and OpenType substitutions as a normal inline run. No spacing is added.
	pub fn terminal_zero_advance(&mut self, style: &TextStyle) -> f32 {
		let chain = SmallVec::<[Resolved; 4]>::from_slice(self.chain(style));
		let matched = self.face_for_cluster(&chain, "0", style, false);
		let instance = self.instance(matched, style);
		let mut glyphs = Vec::new();
		self.shape(instance, style.size, Shaping::new(style), "0", &mut glyphs);
		glyphs.iter().map(|glyph| glyph.advance).sum()
	}

	/// Unrounded font-table metrics of the exact instance returned by shaping.
	pub fn unrounded_metrics(&mut self, id: u32, size: f32) -> FontMetrics {
		if size.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
			return FontMetrics::default();
		}
		let m = self.raw_metrics(id);
		FontMetrics {
			ascent:              m.ascent * size,
			descent:             m.descent * size,
			line_gap:            m.line_gap * size,
			extent:              m.extent * size,
			x_height:            m.x_height * size,
			cap_height:          m.cap_height * size,
			underline_offset:    m.underline_offset * size,
			underline_thickness: m.underline_thickness * size,
			strikeout_position:  m.strikeout_position * size,
			strikeout_thickness: m.strikeout_thickness * size,
		}
	}

	fn raw_metrics(&mut self, id: u32) -> FontMetrics {
		*self.raw_metrics.entry(id).or_insert_with(|| {
			let instance = &self.fonts[id as usize];
			let face = &self.faces[instance.face as usize];
			let Ok(font) = FontRef::from_index(&face.data, face.index) else {
				return FontMetrics {
					ascent: 0.8,
					descent: 0.2,
					extent: 1.0,
					x_height: 0.5,
					cap_height: 0.8,
					underline_offset: 1.0 / 12.0,
					underline_thickness: 1.0 / 16.0,
					strikeout_position: 0.25,
					strikeout_thickness: 1.0 / 16.0,
					..FontMetrics::default()
				};
			};
			let location = LocationRef::new(&instance.coords);
			let m = font.metrics(Size::unscaled(), location);
			let em = |v| v / face.upem;
			let x_height = m
				.x_height
				.filter(|&h| h > 0.0)
				.or_else(|| {
					let x = font.charmap().map('x')?;
					font
						.glyph_metrics(Size::unscaled(), location)
						.bounds(x)
						.map(|bounds| bounds.y_max)
				})
				.map_or(0.5, em);
			let thickness = |t, fallback| if t > 0.0 { em(t) } else { fallback };
			let underline_thickness = m
				.underline
				.map_or(1.0 / 16.0, |line| thickness(line.thickness, 1.0 / 16.0));
			let strikeout_thickness = m
				.strikeout
				.map_or(underline_thickness, |line| thickness(line.thickness, underline_thickness));
			FontMetrics {
				ascent: em(m.ascent),
				descent: em(-m.descent),
				line_gap: em(m.leading),
				extent: em(m.ascent - m.descent + m.leading),
				x_height,
				cap_height: em(m.cap_height.filter(|&h| h > 0.0).unwrap_or(m.ascent)),
				// `post` and OS/2 give the top edge in y-up coordinates.
				underline_offset: m.underline.map_or(1.0 / 12.0, |line| em(-line.offset)),
				underline_thickness,
				strikeout_position: m.strikeout.map_or(x_height * 0.5, |line| em(line.offset)),
				strikeout_thickness,
			}
		})
	}

	/// Instance of the first family of `style` that resolves to a face (CSS
	/// primary font).
	pub(crate) fn primary_font(&mut self, style: &TextStyle) -> u32 {
		let found = self.chain(style)[0];
		self.instance(found, style)
	}

	/// Whether the primary instance wins every cluster of this Latin run.
	/// Selectors, combining marks, controls and color faces always go through
	/// normal matching, including keycaps and explicit emoji presentation.
	pub(crate) fn covers_latin(&mut self, font: u32, text: &str) -> bool {
		let face = &mut self.faces[self.fonts[font as usize].face as usize];
		if face.color
			|| !*face.printable_ascii.get_or_insert_with(|| {
				FontRef::from_index(&face.data, face.index).is_ok_and(|font| {
					let cmap = font.charmap();
					(' '..='~').all(|c| cmap.map(c).is_some_and(|id| id.to_u32() as u16 != 0))
				})
			}) {
			return false;
		}
		text
			.chars()
			.all(|c| latin(c) && (c.is_ascii() || face.glyph(c) != 0))
	}

	/// What `style` draws with when none of its families resolves: the
	/// system UI font, then the first loaded face ([`Self::first_face`]).
	fn last_resort(&mut self, style: &TextStyle) -> Resolved {
		if let Some(found) =
			self.resolve(&Family::SystemUi, style.weight, style.slanted(), style.width)
		{
			return Resolved { synthetic: found.synthetic && style.slants_fallback(), ..found };
		}
		let face = self.first_face();
		Resolved {
			face,
			synthetic: style.slants_fallback() && !self.faces[face as usize].italic,
			weight: style.weight,
		}
	}

	/// The first loaded face. With none loaded, an installed face drawing
	/// Latin where the system UI font needs an alias (DirectWrite's and the
	/// portable backend's `latin`), else, with no font installed either,
	/// the [`BLANK_FONT`]: text lays out in blank `.notdef` glyphs and
	/// [`Self::face_for_char`] finds no face, rather than failing.
	fn first_face(&mut self) -> FaceId {
		if !self.faces.is_empty() {
			return 0;
		}
		#[cfg(not(coretext))]
		if let Some(id) = backend::latin(self) {
			return id;
		}
		tracing::warn!("no font resolves or is installed; text draws blank");
		self.push_blank_face()
	}

	/// Loads the [`BLANK_FONT`] as a face.
	fn push_blank_face(&mut self) -> FaceId {
		let face = Face::new(
			FaceData::from(&BLANK_FONT[..]),
			0,
			None,
			false,
			false,
			Some(false),
			FaceHandle::default(),
		)
		.expect("the blank font parses");
		self.push_face(face)
	}

	/// Resolves every family of `style` into `chain` (unresolvable entries
	/// skipped); never empty.
	pub(crate) fn resolve_chain(&mut self, style: &TextStyle, chain: &mut Vec<Resolved>) {
		chain.clear();
		chain.extend_from_slice(self.chain(style));
	}

	/// [`Self::resolve_chain`] of `style`, memoized in [`Self::chains`]:
	/// every family resolved in order, duplicates dropped, else the
	/// [`Self::last_resort`]. Its first entry is the CSS primary font.
	fn chain(&mut self, style: &TextStyle) -> &[Resolved] {
		let generation = backend::installed_generation();
		if self.chains_generation != generation || self.chains.len() >= MAX_CHAINS {
			self.chains.clear();
			self.chains_generation = generation;
		}
		let weight = style.weight.to_bits();
		// Width only belongs in the chain key when it can select another
		// face. The original style still supplies the instance's `wdth`.
		let width = if style.width != 100.0
			&& (self.aliases.contains_key(&Family::SystemUi)
				|| style.families.iter().any(|family| match family {
					Family::SystemUi => false,
					Family::Monospace | Family::Cursive if !cfg!(coretext) => {
						self.aliases.contains_key(family)
					},
					_ => true,
				})) {
			style.width.to_bits()
		} else {
			100.0f32.to_bits()
		};
		let italic = style.slanted();
		let hash = {
			let mut hasher = stencil_hash::hasher();
			style.families.hash(&mut hasher);
			weight.hash(&mut hasher);
			width.hash(&mut hasher);
			italic.hash(&mut hasher);
			style.unsynthesized.hash(&mut hasher);
			hasher.finish()
		};
		let same = |c: &Chain| {
			c.weight == weight
				&& c.width == width
				&& c.italic == italic
				&& c.unsynthesized == style.unsynthesized
				&& c.families == style.families
		};
		let cached = self
			.chains
			.get(&hash)
			.and_then(|entries| entries.iter().position(same));
		let index = if let Some(index) = cached {
			index
		} else {
			let mut resolved: SmallVec<[Resolved; 4]> = SmallVec::new();
			for at in 0..style.families.len() {
				if let Some(found) = self.resolve_at(style, at)
					&& !resolved.contains(&found)
				{
					resolved.push(found);
				}
			}
			if resolved.is_empty() {
				resolved.push(self.last_resort(style));
			}
			let entries = self.chains.entry(hash).or_default();
			entries.push(Chain {
				families: style.families.clone(),
				weight,
				width,
				italic,
				unsynthesized: style.unsynthesized,
				resolved,
			});
			entries.len() - 1
		};
		&self.chains[&hash][index].resolved
	}

	/// Face for the grapheme `cluster`: the host's designated emoji face for
	/// emoji it maps, otherwise the first family in `chain` that maps
	/// its base character in the cluster's [`Presentation`] (color glyphs for
	/// emoji, outlines when VS15 asks for text) and every other character it
	/// needs; else the private-use fallback for a private-use base
	/// character, or the backend's cascade from the primary face for that
	/// presentation, when it suits the cluster better than the chain (a VS16
	/// heart takes the emoji font over a text font in the chain); else the
	/// best chain face; else the primary face (`.notdef`). A cascade face is
	/// picked for, and draws at, the weight the primary face draws at.
	pub(crate) fn face_for_cluster(
		&mut self,
		chain: &[Resolved],
		cluster: &str,
		style: &TextStyle,
		registered_fallback: bool,
	) -> Resolved {
		let Some(ch) = cluster.chars().next() else {
			return chain[0];
		};
		let presentation = Presentation::of(cluster, style.emoji);
		let emoji = |fonts: &mut Self| {
			let face = fonts.emoji?;
			(fonts.faces[face as usize].glyph(ch) != 0).then_some(Resolved {
				face,
				synthetic: false,
				weight: chain[0].weight,
			})
		};
		if presentation.0 == Presentation::Emoji
			&& let Some(found) = emoji(self)
		{
			return found;
		}
		let slants = style.slants_fallback();
		let found = self.match_cluster(chain, ch, cluster, presentation, slants, registered_fallback);
		// A text-default pictograph may still land on a color font (e.g. a
		// named Apple Color Emoji, or no installed monochrome alternative).
		if self.faces[found.face as usize].color
			&& !ch.is_ascii()
			&& emoji_capable(ch)
			&& let Some(found) = emoji(self)
		{
			return found;
		}
		found
	}

	fn match_cluster(
		&mut self,
		chain: &[Resolved],
		ch: char,
		cluster: &str,
		(presentation, strict): (Presentation, bool),
		slants: bool,
		registered_fallback: bool,
	) -> Resolved {
		let primary = chain[0];
		let weight = whole_weight(primary.weight);
		let mut best: Option<(Resolved, u8)> = None;
		for &found in chain {
			let Some(score) = self.suitability(found.face, cluster, presentation, strict) else {
				continue;
			};
			if score == 3 {
				return found;
			}
			if best.is_none_or(|(_, top)| score > top) {
				best = Some((found, score));
			}
		}
		// A chain face in the right presentation keeps the cluster even when
		// it lacks a combining character; the cascade is for presentation and
		// missing base characters.
		if let Some((found, score)) = best
			&& score >= 2
		{
			return found;
		}
		if registered_fallback
			&& !private_use(ch)
			&& let Some(face) = self.registered_fallback(primary.face, ch, presentation, weight)
			&& self.suitability(face, cluster, presentation, strict) > best.map(|(_, score)| score)
		{
			let synthetic = slants && !self.faces[face as usize].italic;
			return Resolved { face, synthetic, weight: primary.weight };
		}
		if let Some(face) = self.fallback(primary.face, ch, presentation, weight)
			&& self.suitability(face, cluster, presentation, strict) > best.map(|(_, score)| score)
		{
			let synthetic = slants && !self.faces[face as usize].italic;
			return Resolved { face, synthetic, weight: primary.weight };
		}
		best.map_or(primary, |(found, _)| found)
	}

	fn registered_fallback(
		&mut self,
		primary: FaceId,
		ch: char,
		presentation: Presentation,
		weight: u16,
	) -> Option<FaceId> {
		let key = (ch, primary, presentation, weight);
		if let Some(found) = self.registered_fallbacks.get(&key) {
			return *found;
		}
		let base = &self.faces[primary as usize];
		let (width, italic, weight) = (base.width, base.italic, f32::from(weight));
		let color = presentation == Presentation::Emoji;
		let mut best = None;
		for &id in &self.registered_faces {
			if id == primary {
				continue;
			}
			let face = &mut self.faces[id as usize];
			let score = (
				face.color != color,
				face.width != width,
				face.italic != italic,
				(weight - weight.clamp(face.weight.0, face.weight.1)).abs(),
			);
			if best.is_some_and(|(previous, _)| previous <= score) || face.glyph(ch) == 0 {
				continue;
			}
			best = Some((score, id));
			if score == (false, false, false, 0.0) {
				break;
			}
		}
		let found = best.map(|(_, face)| face);
		self.registered_fallbacks.insert(key, found);
		found
	}

	/// How well `face` suits `cluster` in `presentation`: none when it lacks
	/// the base character, else 2 when its glyphs suit that presentation
	/// (color for emoji, outlines for `strict` text, any for other text)
	/// plus 1 when it maps every other character that is not
	/// default-ignorable.
	fn suitability(
		&mut self,
		face: FaceId,
		cluster: &str,
		presentation: Presentation,
		strict: bool,
	) -> Option<u8> {
		let face = &mut self.faces[face as usize];
		let mut chars = cluster.chars();
		if face.glyph(chars.next()?) == 0 {
			return None;
		}
		// Emoji needs color glyphs. Text refuses them only when VS15 or
		// `font-variant-emoji: text` asks: a named color font keeps its letters
		// and text-default symbols, as in CSS family matching.
		let matches = match presentation {
			Presentation::Emoji => face.color,
			Presentation::Text => !face.color || !strict,
		};
		let covers = chars
			.filter(|&ch| !ignorable(ch))
			.all(|ch| face.glyph(ch) != 0);
		Some(u8::from(matches) * 2 + u8::from(covers))
	}

	/// Fallback face for `ch` in `presentation` after `primary` in text of
	/// CSS `weight`, cached: the private-use fallback for a private-use
	/// character it maps, else the backend's cascade. The primary face alone
	/// does not tell the weight: a variable one draws them all.
	fn fallback(
		&mut self,
		primary: FaceId,
		ch: char,
		presentation: Presentation,
		weight: u16,
	) -> Option<FaceId> {
		let rev = self.fallback_revision();
		if self.fallback_rev != rev {
			self.fallbacks.clear();
			self.fallback_rev = rev;
		}
		let key = (ch as u32, primary, presentation, weight);
		if let Some(found) = self.fallbacks.get(&key) {
			return *found;
		}
		let found = self
			.symbols_for(ch)
			.or_else(|| backend::fallback(self, primary, ch, presentation, weight));
		#[cfg(portable)]
		if found.is_none() && !self.installed.waits_for(ch, presentation, weight) {
			self.tell_missing(ch, presentation);
		}
		self.fallbacks.insert(key, found);
		found
	}

	/// Tells the [`Self::on_missing`] hook of `ch`, which no face draws in
	/// `presentation`, unless it was told already or need not be.
	#[cfg(portable)]
	fn tell_missing(&mut self, ch: char, presentation: Presentation) {
		let Some(hook) = &mut self.missing else {
			return;
		};
		if presentation == Presentation::Text
			&& !ch.is_control()
			&& !ignorable(ch)
			&& !private_use(ch)
			&& self.told.insert(ch)
		{
			hook(ch);
		}
	}

	/// The private-use fallback face ([`Self::add_private_use_fallback`])
	/// when `ch` is a private-use character it maps; loads the face on first
	/// use. `None` when no app registered one.
	fn symbols_for(&mut self, ch: char) -> Option<FaceId> {
		if !private_use(ch) {
			return None;
		}
		let id = match &self.symbols {
			Symbols::Face(id) => *id,
			Symbols::Unregistered | Symbols::Broken => return None,
			Symbols::Unloaded(data, index) => {
				let face = Face::new(
					data.clone(),
					*index,
					None,
					false,
					false,
					Some(false),
					FaceHandle::default(),
				);
				let face = match face {
					Ok(face) => face,
					Err(error) => {
						tracing::warn!(%error, "cannot parse the private-use fallback font");
						self.symbols = Symbols::Broken;
						return None;
					},
				};
				let id = self.push_face(face);
				self.symbols = Symbols::Face(id);
				id
			},
		};
		(self.faces[id as usize].glyph(ch) != 0).then_some(id)
	}

	/// [`Self::resolve`] for family `at` of `style`, at its weight and
	/// style; a family among the [`TextStyle::unsynthesized`] never
	/// synthesizes italic (its upright face draws as it is).
	fn resolve_at(&mut self, style: &TextStyle, at: usize) -> Option<Resolved> {
		let family = style.families.get(at)?;
		let found = self.resolve(family, style.weight, style.slanted(), style.width)?;
		Some(Resolved { synthetic: found.synthetic && at >= style.unsynthesized, ..found })
	}

	/// Resolves one family entry to a face, whether italic must be
	/// synthesized and the weight it draws at: registered families, then
	/// system fonts, then aliases, then a face name's family
	/// ([`Self::face_name`]).
	fn resolve(
		&mut self,
		family: &Family,
		weight: f32,
		italic: bool,
		width: f32,
	) -> Option<Resolved> {
		let at_weight = |(face, synthetic): (FaceId, bool)| Resolved { face, synthetic, weight };
		let found = match family {
			Family::SystemUi => self.system(SYSTEM_UI, weight, italic, width),
			Family::Monospace => self.system(SYSTEM_MONO, weight, italic, width),
			// The macOS family of the generic; elsewhere aliases decide.
			Family::Cursive if cfg!(coretext) => self.system(CURSIVE, weight, italic, width),
			Family::Cursive => None,
			Family::Named(name) => {
				let key = normalize_family(name);
				if let Some(ids) = self.families.get(&key) {
					return self
						.match_registered(ids, weight, italic, width)
						.map(at_weight);
				}
				if let Some(generic) = generic_family(&key) {
					return self.resolve(&generic, weight, italic, width);
				}
				let generic = match key.as_str() {
					// Chrome's default fixed-width family on macOS. Named families
					// such as "SF Mono" or "Menlo" are real installed families and
					// resolve by name below, like in Chrome's family walk.
					"monospace" => Some(MONOSPACE),
					"sans-serif" => Some("Helvetica"),
					"serif" | "ui-serif" => Some("Times"),
					"fantasy" => Some("Papyrus"),
					_ => None,
				};
				let found = match generic {
					// The generics name macOS families; elsewhere aliases decide
					// (an installed "Helvetica" must not become `sans-serif`).
					Some(system) if cfg!(coretext) => self.system(system, weight, italic, width),
					Some(_) => None,
					None => self.system(name.trim().trim_matches(['"', '\'']), weight, italic, width),
				};
				return found
					.or_else(|| self.aliased(&Family::Named(key), weight, italic, width))
					.map(at_weight)
					.or_else(|| self.face_name(name, weight, italic, width));
			},
		};
		found
			.or_else(|| self.aliased(family, weight, italic, width))
			.map(at_weight)
	}

	/// Face name `name` (`JetBrainsMono Nerd Font Mono Light`, `Fira Code
	/// SemiBold`, `Iosevka-BoldItalic`: a family, then style words), which
	/// names no family itself: CSS matching in the family its leading words
	/// name (the longest that is registered or installed) at the weight its
	/// style words make of `weight` ([`named_weight`]), italic when they or
	/// `italic` say so. Kitty, fontconfig and CoreText take such names for
	/// the face; the family's other faces stay in reach, so a Light face
	/// name's bold text is Bold and its italic text Light Italic.
	fn face_name(&mut self, name: &str, weight: f32, italic: bool, width: f32) -> Option<Resolved> {
		let installed = backend::installed_generation();
		let read = match self.face_names.get(name) {
			Some((read, at)) if *at == installed => read.clone()?,
			_ => {
				let read = self.read_face_name(name);
				self
					.face_names
					.insert(name.to_owned(), (read.clone(), installed));
				read?
			},
		};
		let weight = read
			.weight
			.map_or(weight, |named| named_weight(named, weight));
		let italic = italic || read.italic;
		let found = if read.registered {
			let ids = self.families.get(&*read.family)?;
			self.match_registered(ids, weight, italic, width)
		} else {
			self.system(&read.family, weight, italic, width)
		}?;
		Some(Resolved { face: found.0, synthetic: found.1, weight })
	}

	/// How `name` reads as a face name ([`face_name_readings`]): the first
	/// reading whose family is registered or installed.
	fn read_face_name(&mut self, name: &str) -> Option<FaceName> {
		for (family, weight, italic) in face_name_readings(name) {
			let key = normalize_family(family);
			let (family, registered) = if self.families.contains_key(&key) {
				(key, true)
			} else if self
				.system(family, weight.unwrap_or(400.0), italic, 100.0)
				.is_some()
			{
				(family.to_owned(), false)
			} else {
				continue;
			};
			return Some(FaceName { family: family.into(), registered, weight, italic });
		}
		None
	}

	/// The registered family `family` is aliased to, matched at `weight`/style.
	fn aliased(
		&self,
		family: &Family,
		weight: f32,
		italic: bool,
		width: f32,
	) -> Option<(FaceId, bool)> {
		let ids = self.families.get(self.aliases.get(family)?)?;
		self.match_registered(ids, weight, italic, width)
	}

	/// CSS font matching among the faces of one registered family.
	fn match_registered(
		&self,
		ids: &[FaceId],
		weight: f32,
		italic: bool,
		width: f32,
	) -> Option<(FaceId, bool)> {
		let score = |id: FaceId| {
			let face = &self.faces[id as usize];
			let (lo, hi) = face.wdth.unwrap_or((face.width, face.width));
			(
				width_distance((lo, hi), width),
				face.italic != italic,
				weight_distance(face.weight, weight),
			)
		};
		let id = *ids.iter().min_by(|&&a, &&b| {
			score(a)
				.partial_cmp(&score(b))
				.unwrap_or(std::cmp::Ordering::Equal)
		})?;
		Some((id, italic && !self.faces[id as usize].italic))
	}

	/// Installed or system family `name` (or an internal system key) via the
	/// backend, cached.
	fn system(
		&mut self,
		name: &str,
		weight: f32,
		italic: bool,
		width: f32,
	) -> Option<(FaceId, bool)> {
		// These backend lookups cannot distinguish widths. A registered
		// alias, if used, is matched separately at the requested width.
		let width = if name == SYSTEM_UI || (!cfg!(coretext) && name == SYSTEM_MONO) {
			100.0
		} else {
			width
		};
		let key = (whole_weight(weight), italic, width.to_bits());
		let installed = backend::installed_generation();
		if let Some(&(found, at)) = self.system.get(name).and_then(|entries| entries.get(&key))
			&& at == installed
		{
			return found;
		}
		let found = backend::system(self, name, weight, italic, width);
		if found.is_none() {
			tracing::debug!(family = name, weight, italic, "font family did not match");
		} else {
			tracing::debug!(family = name, weight, italic, face = ?found, "font family matched");
		}
		self
			.system
			.entry(name.to_owned())
			.or_default()
			.insert(key, (found, installed));
		found
	}

	/// Interns the matched face at the style's design coordinates.
	pub(crate) fn instance(&mut self, matched: Resolved, style: &TextStyle) -> u32 {
		let Resolved { face, weight, synthetic } = matched;
		let f = &self.faces[face as usize];
		let wght = f.wght_at(weight);
		let wdth = f.wdth.map(|(lo, hi)| style.width.clamp(lo, hi));
		// Even when disabled, pin the default so a platform scaler cannot
		// infer optical size from the requested raster size.
		let opsz = f.opsz.map(|(lo, default, hi)| {
			if style.disable_optical_sizing {
				default
			} else {
				style.size.clamp(lo, hi)
			}
		});
		let mut variations: SmallVec<[(Tag, f32); 3]> = SmallVec::new();
		variations.extend(wght.map(|w| (WGHT, w)));
		variations.extend(wdth.map(|w| (WDTH, w)));
		variations.extend(opsz.map(|o| (OPSZ, o)));
		let mut skew = if synthetic {
			style
				.oblique_angle()
				.map_or(backend::SKEW, |angle| angle.clamp(-89.0, 89.0).to_radians().tan())
		} else {
			0.0
		};
		let slant = if style.italic {
			f.ital
				.map(|(lo, hi)| (ITAL, 1.0f32.clamp(lo, hi)))
				.or_else(|| f.slnt.map(|(lo, hi)| (SLNT, (-14.0f32).clamp(lo, hi))))
		} else {
			style
				.oblique_angle()
				.zip(f.slnt)
				.map(|(angle, (lo, hi))| (SLNT, (-angle).clamp(lo, hi)))
		};
		if let Some(slant) = slant {
			variations.push(slant);
			skew = 0.0;
		}
		if !style.variations().is_empty()
			&& let Ok(font) = FontRef::from_index(&f.data, f.index)
		{
			let axes = font.axes();
			for &(tag, value) in style.variations() {
				let tag = Tag::new(&tag);
				// Apple's private system font follows CoreText's weight mapping.
				if f.apple_ui && tag == WGHT {
					continue;
				}
				let Some(axis) = axes.get_by_tag(tag) else {
					continue;
				};
				let Some((lo, hi)) = normalize_axis_bounds(axis.min_value(), axis.max_value()) else {
					continue;
				};
				let value = value.clamp(lo, hi);
				if let Some((_, current)) = variations.iter_mut().find(|(axis, _)| *axis == tag) {
					*current = value;
				} else {
					variations.push((tag, value));
				}
				if matches!(tag, ITAL | SLNT) {
					skew = 0.0;
				}
			}
		}
		variations.sort_unstable_by_key(|(tag, _)| *tag);
		let key = (
			face,
			skew.to_bits(),
			variations
				.iter()
				.map(|&(tag, value)| (tag, value.to_bits()))
				.collect(),
		);
		if let Some(&id) = self.font_ids.get(&key) {
			return id;
		}
		let shaper = harfrust::FontRef::from_index(&f.data, f.index)
			.map(|font| {
				ShaperInstance::from_variations(
					&font,
					variations
						.iter()
						.map(|&(tag, value)| Variation { tag, value }),
				)
			})
			.inspect_err(|error| {
				tracing::warn!(id = face, error = %error, "font shaping instance unavailable");
			})
			.unwrap_or_default();
		let coords = skrifa::FontRef::from_index(&f.data, f.index)
			.map(|font| {
				font
					.axes()
					.location(variations.iter().copied())
					.coords()
					.to_vec()
			})
			.inspect_err(|error| {
				tracing::warn!(id = face, error = %error, "font variation coordinates unavailable");
			})
			.unwrap_or_default();
		let id = self.fonts.len() as u32;
		self
			.fonts
			.push(FontInstance { face, variations, shaper, coords, skew });
		self.font_ids.insert(key, id);
		id
	}

	/// Interns font instance `font` at `px` device pixels.
	pub(crate) fn sized_font(&mut self, font: u32, px: f32) -> u32 {
		*self
			.sized_ids
			.entry((font, px.to_bits()))
			.or_insert_with(|| {
				self
					.sized
					.push(SizedFont { font, px, platform: Default::default() });
				(self.sized.len() - 1) as u32
			})
	}
}

/// CSS `weight` as face lookups are cached by.
const fn whole_weight(weight: f32) -> u16 {
	weight.round().clamp(0.0, 1000.0) as u16
}

/// Lowercase family name without surrounding quotes/whitespace.
fn normalize_family(name: &str) -> String {
	name.trim().trim_matches(['"', '\'']).trim().to_lowercase()
}

/// The first of `ids` in `font`'s `name` table, in English or else its
/// first language.
pub fn font_name(font: &skrifa::FontRef, ids: [StringId; 2]) -> Option<String> {
	ids.into_iter()
		.find_map(|id| font.localized_strings(id).english_or_first())
		.map(|name| name.to_string())
}

/// Collects font paths without following directory symlinks, so the caller can
/// sort them once.
fn collect_font_files(dir: &Path, paths: &mut Vec<PathBuf>) {
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
			collect_font_files(&path, paths);
		} else if path
			.extension()
			.and_then(|ext| ext.to_str())
			.is_some_and(|ext| {
				["otf", "ttf", "otc", "ttc"]
					.iter()
					.any(|kind| ext.eq_ignore_ascii_case(kind))
			}) {
			paths.push(path);
		}
	}
}

/// CSS weights of the weight words face names end in, in [`family_key`]
/// form (`Semi Bold`, `semi-bold` and `SemiBold` are all `semibold`).
const WEIGHT_WORDS: [(&str, f32); 17] = [
	("thin", 100.0),
	("hairline", 100.0),
	("extralight", 200.0),
	("ultralight", 200.0),
	("light", 300.0),
	("regular", 400.0),
	("normal", 400.0),
	("book", 400.0),
	("roman", 400.0),
	("medium", 500.0),
	("semibold", 600.0),
	("demibold", 600.0),
	("bold", 700.0),
	("extrabold", 800.0),
	("ultrabold", 800.0),
	("black", 900.0),
	("heavy", 900.0),
];

/// The usual name of the weight nearest CSS `weight` (`Light`, `Bold`), empty
/// for normal (400).
fn weight_name(weight: f32) -> &'static str {
	const NAMES: [&str; 9] =
		["Thin", "ExtraLight", "Light", "", "Medium", "SemiBold", "Bold", "ExtraBold", "Black"];
	let at = (weight / 100.0).round().clamp(1.0, 9.0) as usize - 1;
	NAMES[at]
}

/// The weight (`None`: unnamed) and slant style words name, given in
/// [`family_key`] form: a weight word, `italic` or `oblique`, or a weight
/// word then one of those (`lightitalic`); `None` when they are no style.
fn face_style(key: &str) -> Option<(Option<f32>, bool)> {
	let (weight, italic) = match key
		.strip_suffix("italic")
		.or_else(|| key.strip_suffix("oblique"))
	{
		Some(rest) => (rest, true),
		None => (key, false),
	};
	if weight.is_empty() {
		return italic.then_some((None, true));
	}
	WEIGHT_WORDS
		.iter()
		.find(|(word, _)| *word == weight)
		.map(|&(_, value)| (Some(value), italic))
}

/// The readings of `name` as a face name: a family (as typed), then style
/// words ([`face_style`]) after a space, hyphen or underscore, with the
/// weight and slant they name; the longest family first, so
/// `X Mono Light` reads as family `X Mono` and not `X`.
fn face_name_readings(name: &str) -> impl Iterator<Item = (&str, Option<f32>, bool)> {
	let name = name.trim().trim_matches(['"', '\'']).trim();
	let separator = |c: char| c.is_whitespace() || matches!(c, '-' | '_');
	let mut starts: SmallVec<[usize; 8]> = SmallVec::new();
	let mut after_separator = false;
	for (at, c) in name.char_indices() {
		if separator(c) {
			after_separator = true;
		} else {
			if after_separator && at > 0 {
				starts.push(at);
			}
			after_separator = false;
		}
	}
	starts.into_iter().rev().filter_map(move |at| {
		let family = name[..at].trim_end_matches(separator);
		let (weight, italic) = face_style(&family_key(&name[at..]))?;
		(!family.is_empty()).then_some((family, weight, italic))
	})
}

/// The CSS weight text asked for at `requested` draws at in a face name's
/// family whose style words name weight `named`: the named face stands for
/// normal (400) text and other weights keep their distance from it, but
/// bold text never draws lighter than the bold asked for, so a Light face
/// name's bold is Bold (300 heavier would be `SemiBold`).
fn named_weight(named: f32, requested: f32) -> f32 {
	let shifted = (named + requested - 400.0).clamp(1.0, 1000.0);
	if requested >= 600.0 {
		shifted.max(requested)
	} else {
		shifted
	}
}

/// The generic family a normalized family name stands for.
fn generic_family(key: &str) -> Option<Family> {
	match key {
		"-apple-system" | "system-ui" | "blinkmacsystemfont" | "sf pro" | "sf pro text"
		| "sf pro display" | "ui-sans-serif" => Some(Family::SystemUi),
		"ui-monospace" => Some(Family::Monospace),
		"cursive" => Some(Family::Cursive),
		_ => None,
	}
}

/// CSS `font-weight` to the `wght` coordinate CoreText picks for Apple's
/// system fonts at the matching `NSFontWeight` (500 → 510, 600 → 590).
fn apple_wght(css: f32) -> f32 {
	const TABLE: [(f32, f64); 9] = [
		(100.0, 30.925),
		(200.0, 110.725),
		(300.0, 274.315),
		(400.0, 400.0),
		(500.0, 510.0),
		(600.0, 590.0),
		(700.0, 700.0),
		(800.0, 860.0),
		(900.0, 1000.0),
	];
	interpolate(&TABLE, css) as f32
}

/// Piecewise-linear lookup in an ascending `(x, y)` table, clamped at the ends.
pub fn interpolate(table: &[(f32, f64)], x: f32) -> f64 {
	let (first, last) = (table[0], table[table.len() - 1]);
	if x <= first.0 {
		return first.1;
	}
	if x >= last.0 {
		return last.1;
	}
	for &[(x0, y0), (x1, y1)] in table.array_windows() {
		if x <= x1 {
			let t = f64::from((x - x0) / (x1 - x0));
			return y0 + (y1 - y0) * t;
		}
	}
	last.1
}

/// A face of an installed family as CSS font matching sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceStyle {
	/// CSS weight.
	pub weight: f32,
	/// Width range, in percent of normal.
	pub width:  (f32, f32),
	/// Whether it is italic or oblique.
	pub italic: bool,
}

/// Normalizes an axis bound pair to `(lo, hi)` with `lo <= hi`, rejecting
/// non-finite bounds so downstream `f32::clamp` calls never panic.
fn normalize_axis_bounds(min: f32, max: f32) -> Option<(f32, f32)> {
	if !min.is_finite() || !max.is_finite() {
		return None;
	}
	Some((min.min(max), min.max(max)))
}

/// The design-space width interval an installed variable face can serve.
pub fn width_axis_range(fvar: Fvar<'_>) -> Option<(f32, f32)> {
	let axis = fvar
		.axes()
		.ok()?
		.iter()
		.find(|axis| axis.axis_tag() == WDTH)?;
	normalize_axis_bounds(axis.min_value().to_f64() as f32, axis.max_value().to_f64() as f32)
}

/// Converts `OS/2` width classes to CSS width percentages.
pub const fn width_percent(class: u16) -> f32 {
	match class {
		1 => 50.0,
		2 => 62.5,
		3 => 75.0,
		4 => 87.5,
		6 => 112.5,
		7 => 125.0,
		8 => 150.0,
		9 => 200.0,
		_ => 100.0,
	}
}

/// CSS Fonts 4 §5.2 matching: width, then style, then weight.
pub fn match_face<T>(
	faces: &[T],
	style: impl Fn(&T) -> FaceStyle,
	weight: f32,
	italic: bool,
	width: f32,
) -> Option<(&T, bool)> {
	let score = |face| {
		let face = style(face);
		(
			width_distance(face.width, width),
			face.italic != italic,
			weight_distance((face.weight, face.weight), weight),
		)
	};
	let face = faces.iter().min_by(|a, b| {
		score(a)
			.partial_cmp(&score(b))
			.unwrap_or(std::cmp::Ordering::Equal)
	})?;
	Some((face, italic && !style(face).italic))
}

/// CSS Fonts 4 §5.2 width preference: direction followed by distance.
fn width_distance((lo, hi): (f32, f32), width: f32) -> (bool, f32) {
	let (lo, hi) = normalize_axis_bounds(lo, hi).unwrap_or((100.0, 100.0));
	let candidate = width.clamp(lo, hi);
	(
		(width <= 100.0 && candidate > width) || (width > 100.0 && candidate < width),
		(width - candidate).abs(),
	)
}

/// CSS Fonts 4 §5.2 weight preference: (tier, distance), smaller is better.
pub fn weight_distance((lo, hi): (f32, f32), desired: f32) -> (u8, f32) {
	if (lo..=hi).contains(&desired) {
		return (0, 0.0);
	}
	if (400.0..=500.0).contains(&desired) {
		if lo > desired && lo <= 500.0 {
			(1, lo - desired)
		} else if hi < desired {
			(2, desired - hi)
		} else {
			(3, lo - desired)
		}
	} else if desired < 400.0 {
		if hi < desired {
			(1, desired - hi)
		} else {
			(2, lo - desired)
		}
	} else if lo > desired {
		(1, lo - desired)
	} else {
		(2, desired - hi)
	}
}

#[cfg(test)]
mod tests {
	use harfrust::Tag;
	use skrifa::{FontRef, MetadataProvider, instance::Size, raw::TableProvider};

	use super::{
		Family, FontSystem, MAX_SIZES, OPSZ, SLNT, SizeCache, TextStyle, WGHT, face_name_readings,
		family_key,
	};
	use crate::{InlineItem, ParagraphStyle};

	/// The repository's test fonts.
	fn font_dir() -> &'static std::path::Path {
		std::path::Path::new("tests/fixtures")
	}

	#[test]
	fn size_cache_promotes_mutable_values_and_keeps_them_on_failed_insertion() {
		let mut cache = SizeCache::default();
		for i in 0..MAX_SIZES {
			*cache.get_or_insert_with((0, i as u32), || Some(0)).unwrap() = i + 1;
		}
		let before = cache.len();
		assert!(cache.get_or_insert_with((1, 0), || None).is_none());
		assert_eq!(cache.len(), before);
		// Promotion from the previous generation while the current one is
		// full must preserve the mutated value through the rotation.
		let hot = cache
			.get_or_insert_with((0, 0), || panic!("lost cached size"))
			.unwrap();
		assert_eq!(*hot, 1);
		*hot = 42;
		assert_eq!(
			cache
				.get_or_insert_with((0, 0), || panic!("lost promoted size"))
				.copied(),
			Some(42)
		);
		assert!(cache.len() <= MAX_SIZES);
	}

	fn metrics_font() -> (FontSystem, u32) {
		let mut fonts = FontSystem::new();
		fonts
			.add_face("Metrics test", &font_dir().join("GeistVariable.ttf"), (100.0, 900.0), false)
			.unwrap();
		let style = TextStyle {
			families: vec![Family::Named("Metrics test".to_owned())],
			..TextStyle::default()
		};
		let font = fonts.primary_font(&style);
		(fonts, font)
	}

	#[test]
	fn hot_metrics_survive_font_size_animation() {
		let (mut fonts, font) = metrics_font();
		let hot = 15.125_f32;
		let cold = 17.5_f32;
		let expected = fonts.font_metrics(font, hot);
		fonts.font_metrics(font, cold);
		for i in 0..MAX_SIZES * 3 {
			fonts.font_metrics(font, 20.0 + i as f32 / 32.0);
			assert!(fonts.metrics.len() <= MAX_SIZES);
			if i % 32 == 0 {
				assert!(fonts.metrics.contains_key((font, hot.to_bits())));
				assert_eq!(fonts.font_metrics(font, hot), expected);
			}
		}
		assert!(!fonts.metrics.contains_key((font, cold.to_bits())));
	}

	#[test]
	fn device_scale_invalidates_both_metric_generations() {
		let (mut fonts, font) = metrics_font();
		let ascent = fonts.unrounded_metrics(font, 1.0).ascent;
		let old_size = 10.375 / ascent;
		let new_size = 11.375 / ascent;
		assert_eq!(fonts.font_metrics(font, old_size).ascent, 10.0);
		for i in 0..MAX_SIZES / 2 {
			fonts.font_metrics(font, 40.0 + i as f32 / 32.0);
		}
		assert_eq!(fonts.font_metrics(font, new_size).ascent, 11.0);
		fonts.set_device_scale(2.0);
		assert_eq!(fonts.font_metrics(font, old_size).ascent, 10.5);
		assert_eq!(fonts.font_metrics(font, new_size).ascent, 11.5);
	}

	#[test]
	fn face_names_read_as_their_family_then_style_words() {
		fn read(name: &str) -> Vec<(&str, Option<f32>, bool)> {
			face_name_readings(name).collect()
		}
		assert_eq!(read("JetBrainsMono Nerd Font Mono Light"), [(
			"JetBrainsMono Nerd Font Mono",
			Some(300.0),
			false
		)]);
		// The longest family first: `X Bold` may be a family of its own.
		assert_eq!(read("X Bold Italic"), [("X Bold", None, true), ("X", Some(700.0), true)]);
		assert_eq!(read("\"Fira Code Semi-Bold\""), [
			("Fira Code Semi", Some(700.0), false),
			("Fira Code", Some(600.0), false)
		]);
		assert_eq!(read("JetBrainsMonoNFM-LightItalic"), [("JetBrainsMonoNFM", Some(300.0), true)]);
		// No style words: no face name.
		assert!(read("JetBrainsMono Nerd Font Mono").is_empty());
		assert!(read("Light").is_empty());
	}

	#[test]
	fn face_names_pick_their_face_and_keep_the_family_s_others_in_reach() {
		let mut fonts = FontSystem::new();
		// Faces 0–4 one family's, at the weights and slants they register
		// for; face 5 a family whose name reads as one of its face names;
		// face 6 a variable family.
		for (family, file, weight, italic) in [
			("Test Mono", "IoskeleyMonoTerm-Regular.ttf", (300.0, 300.0), false),
			("Test Mono", "IoskeleyMonoTerm-Regular.ttf", (400.0, 400.0), false),
			("Test Mono", "IoskeleyMonoTerm-Medium.ttf", (700.0, 700.0), false),
			("Test Mono", "IoskeleyMonoTerm-Regular.ttf", (300.0, 300.0), true),
			("Test Mono", "IoskeleyMonoTerm-Regular.ttf", (400.0, 400.0), true),
			("Test Mono Black", "Excalifont-Regular.ttf", (400.0, 400.0), false),
			("Test Sans", "GeistVariable.ttf", (100.0, 900.0), false),
		] {
			fonts
				.add_face(family, &font_dir().join(file), weight, italic)
				.unwrap();
		}
		let mut face = |name: &str, weight: f32, italic: bool| {
			let families = vec![Family::Named(name.to_owned())];
			let style = TextStyle { families, weight, italic, ..TextStyle::default() };
			fonts
				.resolve_at(&style, 0)
				.map(|found| (found.face, found.weight))
		};
		// A family name as before.
		assert_eq!(face("Test Mono", 400.0, false), Some((1, 400.0)));
		assert_eq!(face("Test Mono", 700.0, false), Some((2, 700.0)));
		assert_eq!(face("Test Mono", 400.0, true), Some((4, 400.0)));
		// A Light face name: Light text, Bold bold text, Light Italic
		// italic text.
		assert_eq!(face("Test Mono Light", 400.0, false), Some((0, 300.0)));
		assert_eq!(face("Test Mono Light", 700.0, false), Some((2, 700.0)));
		assert_eq!(face("Test Mono Light", 400.0, true), Some((3, 300.0)));
		// A Bold face name's bold text asks for heavier still.
		assert_eq!(face("Test Mono Bold", 400.0, false), Some((2, 700.0)));
		assert_eq!(face("Test Mono Bold", 700.0, false), Some((2, 1000.0)));
		// Style words name the slant too, in any case and spelling.
		assert_eq!(face("test mono LIGHT italic", 400.0, false), Some((3, 300.0)));
		assert_eq!(face("Test Mono-LightItalic", 400.0, false), Some((3, 300.0)));
		assert_eq!(face("Test Mono Italic", 400.0, false), Some((4, 400.0)));
		// A family by that name wins over reading it as a face name.
		assert_eq!(face("Test Mono Black", 400.0, false), Some((5, 400.0)));
		// Neither a family nor a face name: unresolved, as before.
		assert_eq!(face("Test Mono Lite", 400.0, false), None);
		assert_eq!(face("No Such Mono Light", 400.0, false), None);
		// A variable face draws at the weight the face name names.
		let style = TextStyle {
			families: vec![Family::Named("Test Sans Light".to_owned())],
			..TextStyle::default()
		};
		let font = fonts.primary_font(&style);
		assert_eq!(fonts.fonts[font as usize].variations.as_slice(), [(WGHT, 300.0)]);
	}

	// Geist supplies the outlines and variation tables. Replace its one
	// design axis so the tests can inspect the requested coordinates without
	// relying on an installed font or adding another binary fixture.
	fn font_with_axis(tag: &[u8; 4], bounds: [i32; 3]) -> FontSystem {
		let mut data = include_bytes!("../tests/fixtures/GeistVariable.ttf").to_vec();
		let axis = {
			let font = FontRef::from_index(&data, 0).unwrap();
			let table = font.table_data(Tag::new(b"fvar")).unwrap().as_bytes();
			let offset = usize::from(u16::from_be_bytes([table[4], table[5]]));
			table.as_ptr() as usize - data.as_ptr() as usize + offset
		};
		assert_eq!(&data[axis..axis + 4], b"wght");
		data[axis..axis + 4].copy_from_slice(tag);
		let fixed = data[axis + 4..axis + 16].as_chunks_mut::<4>().0;
		for (fixed, value) in fixed.iter_mut().zip(bounds) {
			*fixed = (value << 16).to_be_bytes();
		}
		let mut fonts = FontSystem::new();
		fonts
			.add_face_data("SVG test face", data, (400.0, 400.0), false)
			.unwrap();
		fonts
	}

	#[test]
	fn optical_size_uses_user_units_unless_disabled_or_overridden() {
		let mut fonts = font_with_axis(b"opsz", [8, 14, 32]);
		let mut style = TextStyle {
			families: vec![Family::Named("SVG test face".to_owned())],
			..TextStyle::default()
		};
		for (size, disabled, explicit, expected) in [
			(24.0, false, None, Some(24.0)),
			(80.0, false, None, Some(32.0)),
			(24.0, false, Some(20.0), Some(20.0)),
			(24.0, true, None, Some(14.0)),
			(24.0, false, Some(14.0), Some(14.0)),
			(24.0, true, Some(20.0), Some(20.0)),
			(24.0, false, Some(24.0), Some(24.0)),
		] {
			style.size = size;
			style.disable_optical_sizing = disabled;
			style.variations = explicit.map(|value| [(*b"opsz", value)].into());
			let id = fonts.primary_font(&style);
			let font = &fonts.fonts[id as usize];
			let actual = font
				.variations
				.iter()
				.find(|(tag, _)| *tag == OPSZ)
				.map(|&(_, value)| value);
			assert_eq!(actual, expected);
			if expected.is_none_or(|value| value == 14.0) {
				assert!(font.coords.iter().all(|&coord| coord == Default::default()));
			}
			assert_eq!(
				fonts.length_metrics(&style).uses_optical_size,
				!disabled && explicit.is_none()
			);
		}
	}

	#[test]
	fn x_height_uses_the_x_outline_when_os2_cannot_supply_it() {
		let mut data = include_bytes!("../tests/fixtures/GeistVariable.ttf").to_vec();
		let weight = 750.0;
		let (os2, em_ratio) = {
			let font = FontRef::from_index(&data, 0).unwrap();
			let os2 = font.table_data(Tag::new(b"OS/2")).unwrap().as_bytes();
			let offset = os2.as_ptr() as usize - data.as_ptr() as usize;
			let location = font.axes().location([(WGHT, weight)]);
			let x = font.charmap().map('x').unwrap();
			let bounds = font
				.glyph_metrics(Size::unscaled(), location.coords())
				.bounds(x)
				.unwrap();
			(offset, bounds.y_max / f32::from(font.head().unwrap().units_per_em()))
		};
		// OS/2 version 1 predates sxHeight. Leave the outlines and their
		// variation coordinates untouched.
		data[os2..os2 + 2].copy_from_slice(&1u16.to_be_bytes());
		let mut fonts = FontSystem::new();
		fonts
			.add_face_data("SVG test face", data, (100.0, 900.0), false)
			.unwrap();
		let style = TextStyle {
			families: vec![Family::Named("SVG test face".to_owned())],
			weight,
			size: 24.0,
			..TextStyle::default()
		};
		let baseline = fonts.primary_unrounded_metrics(&style);
		let length = fonts.length_metrics(&style);
		assert!((baseline.x_height - em_ratio * style.size).abs() < 1e-5);
		assert_eq!(length.x_height, Some(em_ratio));
		assert_eq!(length.cap_height, length.ascent);
		assert_eq!(baseline.cap_height, baseline.ascent);
	}

	#[test]
	fn oblique_clamps_negative_slant_and_does_not_synthesize_on_top() {
		let mut fonts = font_with_axis(b"slnt", [-10, 0, 0]);
		let mut style = TextStyle {
			families: vec![Family::Named("SVG test face".to_owned())],
			..TextStyle::default()
		};
		for (italic, angle, explicit, expected) in [
			(false, Some(14.0), None, -10.0),
			(true, None, None, -10.0),
			(false, Some(6.0), None, -6.0),
			(false, Some(6.0), Some(-2.0), -2.0),
		] {
			style.italic = italic;
			style.oblique = angle;
			style.variations = explicit.map(|value| [(*b"slnt", value)].into());
			let id = fonts.primary_font(&style);
			let font = &fonts.fonts[id as usize];
			assert_eq!(font.variations.as_slice(), [(SLNT, expected)]);
			assert_eq!(font.skew, 0.0);
		}
	}

	#[test]
	fn zero_degree_oblique_uses_the_upright_face_but_honors_slnt_override() {
		let mut fonts = font_with_axis(b"slnt", [-10, 0, 0]);
		let data = fonts.faces[0].data.clone();
		fonts
			.add_face_data("SVG test face", data, (400.0, 400.0), true)
			.unwrap();
		let mut style = TextStyle::with_families(vec![Family::Named("SVG test face".into())]);
		let upright = fonts.primary_font(&style);
		for angle in [0.0, -0.0] {
			style.oblique = Some(angle);
			assert_eq!(fonts.primary_font(&style), upright);
		}
		style.variations = Some([(*b"slnt", -6.0)].into());
		let slanted = fonts.primary_font(&style);
		let instance = &fonts.fonts[slanted as usize];
		assert_eq!(instance.face, fonts.fonts[upright as usize].face);
		assert_eq!(instance.variations.as_slice(), [(SLNT, -6.0)]);
	}

	#[cfg(coretext)]
	#[test]
	fn system_ui_width_changes_do_not_evict_face_chains() {
		let mut fonts = FontSystem::new();
		let mut style = TextStyle::default();
		let face = fonts.chain(&style)[0].face;
		for step in 0..=super::MAX_CHAINS {
			style.width = 75.0 + step as f32 / 64.0;
			assert_eq!(fonts.chain(&style)[0].face, face);
		}
		assert_eq!(fonts.chains.len(), 1);
		assert_eq!(fonts.system[super::SYSTEM_UI].len(), 1);
	}

	#[cfg(not(coretext))]
	#[test]
	fn system_ui_registered_alias_still_matches_requested_width() {
		let mut fonts = font_with_axis(b"wdth", [110, 120, 130]);
		fonts
			.add_face_data(
				"SVG test face",
				include_bytes!("../tests/fixtures/GeistVariable.ttf").as_slice(),
				(400.0, 400.0),
				false,
			)
			.unwrap();
		fonts.alias(Family::SystemUi, "SVG test face");
		let mut style = TextStyle::default();
		assert_eq!(fonts.chain(&style)[0].face, 1);
		style.width = 120.0;
		let wide = fonts.primary_font(&style);
		assert_eq!(fonts.fonts[wide as usize].face, 0);
		assert_eq!(fonts.fonts[wide as usize].variations.as_slice(), [(super::WDTH, 120.0)]);
	}

	#[test]
	fn variable_width_range_beats_nominally_closer_static_width() {
		use super::{FaceStyle, match_face, width_axis_range};

		let fonts = font_with_axis(b"wdth", [50, 100, 150]);
		let font = FontRef::from_index(&fonts.faces[0].data, 0).unwrap();
		let range = width_axis_range(font.fvar().unwrap()).unwrap();
		let styles = [FaceStyle { weight: 400.0, width: (87.5, 87.5), italic: false }, FaceStyle {
			weight: 400.0,
			width:  range,
			italic: false,
		}];
		for width in [65.0, 90.0, 140.0] {
			let (chosen, _) = match_face(&styles, |style| *style, 400.0, false, width).unwrap();
			assert_eq!(chosen, &styles[1]);
		}
	}

	#[test]
	fn width_axis_uses_stretch_until_explicitly_overridden() {
		let mut fonts = font_with_axis(b"wdth", [50, 100, 150]);
		let mut style = TextStyle {
			families: vec![Family::Named("SVG test face".into())],
			width: 75.0,
			..TextStyle::default()
		};
		let compressed = fonts.primary_font(&style);
		style.variations = Some([(*b"wdth", 200.0)].into());
		let expanded = fonts.primary_font(&style);
		assert_eq!(fonts.fonts[compressed as usize].variations[0].1, 75.0);
		assert_eq!(fonts.fonts[expanded as usize].variations[0].1, 150.0);
	}

	#[test]
	fn explicit_weight_overrides_css_except_on_apple_private_faces() {
		let mut fonts = font_with_axis(b"wght", [100, 400, 900]);
		let style = TextStyle {
			families: vec![Family::Named("SVG test face".into())],
			weight: 600.0,
			variations: Some([(*b"wght", 800.0)].into()),
			..TextStyle::default()
		};
		let explicit = fonts.primary_font(&style);
		fonts.faces[0].apple_ui = true;
		let apple = fonts.primary_font(&style);
		assert_eq!(fonts.fonts[explicit as usize].variations.as_slice(), [(WGHT, 800.0)]);
		assert_eq!(fonts.fonts[apple as usize].variations.as_slice(), [(WGHT, 590.0)]);
	}

	#[test]
	fn underline_offset_is_the_table_position() {
		let data = include_bytes!("../tests/fixtures/GeistVariable.ttf");
		let font = FontRef::from_index(data, 0).unwrap();
		let top = -font
			.metrics(Size::unscaled(), skrifa::instance::LocationRef::default())
			.underline
			.unwrap()
			.offset;
		let upem = f32::from(font.head().unwrap().units_per_em());
		let mut fonts = FontSystem::new();
		fonts
			.add_face_data("Underline test", data.as_slice(), (100.0, 900.0), false)
			.unwrap();
		let style = TextStyle {
			families: vec![Family::Named("Underline test".into())],
			size: 24.0,
			..TextStyle::default()
		};
		let raw = fonts.primary_unrounded_metrics(&style);
		assert_eq!(raw.underline_offset, top / upem * style.size);
		assert_eq!(fonts.metrics(&style).underline_offset, raw.underline_offset);
	}

	#[test]
	fn synthetic_oblique_keeps_authored_angle_in_the_instance() {
		let mut fonts = font_with_axis(b"wght", [100, 400, 900]);
		let mut style = TextStyle {
			families: vec![Family::Named("SVG test face".to_owned())],
			oblique: Some(5.0),
			..TextStyle::default()
		};
		let right = fonts.primary_font(&style);
		style.oblique = Some(-5.0);
		let left = fonts.primary_font(&style);
		assert!(fonts.fonts[right as usize].skew > 0.0);
		assert!(fonts.fonts[left as usize].skew < 0.0);
	}

	#[test]
	fn resolved_chains_follow_registrations_and_aliases() {
		let mut fonts = FontSystem::new();
		let mono = font_dir().join("IoskeleyMonoTerm-Regular.ttf");
		fonts
			.add_face("Test Mono", &mono, (400.0, 400.0), false)
			.unwrap();
		let style = TextStyle {
			families: vec![
				Family::Named("Qqq Late Family".to_owned()),
				Family::Named("Test Mono".to_owned()),
			],
			..TextStyle::default()
		};
		let mut chain = Vec::new();
		fonts.resolve_chain(&style, &mut chain);
		assert_eq!(chain.iter().map(|r| r.face).collect::<Vec<_>>(), [0]);
		// A family registered after the chain was resolved joins it.
		let geist = font_dir().join("GeistVariable.ttf");
		fonts
			.add_face("Qqq Late Family", &geist, (100.0, 900.0), false)
			.unwrap();
		fonts.resolve_chain(&style, &mut chain);
		assert_eq!(chain.iter().map(|r| r.face).collect::<Vec<_>>(), [1, 0]);
		// So does an alias added after.
		let aliased = TextStyle {
			families: vec![Family::Named("Qqq Alias Family".to_owned())],
			..TextStyle::default()
		};
		fonts.resolve_chain(&aliased, &mut chain);
		assert_ne!(chain[0].face, 1, "unresolved: the last resort");
		fonts.alias(Family::Named("Qqq Alias Family".to_owned()), "Qqq Late Family");
		fonts.resolve_chain(&aliased, &mut chain);
		assert_eq!(chain.iter().map(|r| r.face).collect::<Vec<_>>(), [1]);
	}

	#[test]
	fn family_key_ignores_case_spacing_and_separators() {
		let key = family_key("JetBrainsMono Nerd Font");
		assert_eq!(family_key("JetBrains Mono Nerd Font"), key);
		assert_eq!(family_key("\"jetbrains-mono_nerd font\""), key);
		assert_eq!(family_key("JetBrainsMonoNerdFont"), key);
		assert_ne!(family_key("JetBrains Mono NL Nerd Font"), key);
		assert_eq!(family_key("ÉCOLE Mono"), family_key("école mono"));
	}

	#[test]
	fn unsynthesized_families_decide_italic_per_glyph() {
		let dir = std::path::Path::new("tests/fixtures");
		let mut fonts = FontSystem::new();
		// Face 0 upright only; face 1 Geist standing in for a real italic
		// face; face 2 the grid's upright-only family.
		for (family, file, weight, italic) in [
			("Excalifont", "Excalifont-Regular.ttf", (400.0, 400.0), false),
			("Slanted", "GeistVariable.ttf", (100.0, 900.0), true),
			("Ioskeley Mono Term", "IoskeleyMonoTerm-Regular.ttf", (400.0, 400.0), false),
		] {
			fonts
				.add_face(family, &dir.join(file), weight, italic)
				.unwrap();
		}
		// `a` in Excalifont, `§` only in Slanted, the powerline arrow only
		// in Ioskeley Mono.
		let mut drawn = |unsynthesized: usize| {
			let style = TextStyle {
				families: ["Excalifont", "Slanted", "Ioskeley Mono Term"]
					.map(|name| Family::Named(name.to_owned()))
					.to_vec(),
				italic: true,
				unsynthesized,
				..TextStyle::default()
			};
			let item = InlineItem::Text { text: "a§\u{e0b0}".to_owned(), style, span: 0 };
			let para = crate::layout(&mut fonts, &[item], None, &ParagraphStyle::default());
			para.lines[0]
				.runs
				.iter()
				.map(|run| {
					let font = &fonts.fonts[run.font as usize];
					(font.face, font.skew != 0.0)
				})
				.collect::<Vec<_>>()
		};
		// The two leading families draw their own faces unslanted (the
		// later one its real italic); the grid's family after them slants
		// its fallback glyph.
		assert_eq!(drawn(2), [(0, false), (1, false), (2, true)]);
		// Every family synthesizing: the upright-only one slants too.
		assert_eq!(drawn(0), [(0, true), (1, false), (2, true)]);
		// None synthesizing: the real italic still draws.
		assert_eq!(drawn(TextStyle::NEVER_SLANTED), [(0, false), (1, false), (2, false)]);
	}

	/// A glyph from a face no family names (the cascade's) slants for italic
	/// text, as its families do, until the text never synthesizes italic.
	#[cfg(portable)]
	#[test]
	fn never_slanted_text_keeps_fallback_glyphs_upright() {
		let dir = std::path::Path::new("tests/fixtures");
		let mut fonts = FontSystem::new();
		fonts
			.add_face("Excalifont", &dir.join("Excalifont-Regular.ttf"), (400.0, 400.0), false)
			.unwrap();
		let geist = std::fs::read(dir.join("GeistVariable.ttf")).unwrap();
		fonts.add_fallback_data("Geist", geist, 0).unwrap();
		// `§` only in the fallback face.
		let mut drawn = |unsynthesized: usize| {
			let style = TextStyle {
				families: vec![Family::Named("Excalifont".to_owned())],
				italic: true,
				unsynthesized,
				..TextStyle::default()
			};
			let item = InlineItem::Text { text: "a§".to_owned(), style, span: 0 };
			let para = crate::layout(&mut fonts, &[item], None, &ParagraphStyle::default());
			para.lines[0]
				.runs
				.iter()
				.map(|run| {
					let font = &fonts.fonts[run.font as usize];
					(font.face, font.skew != 0.0)
				})
				.collect::<Vec<_>>()
		};
		assert_eq!(drawn(1), [(0, false), (1, true)]);
		assert_eq!(drawn(TextStyle::NEVER_SLANTED), [(0, false), (1, false)]);
	}

	/// The blank font text draws with when no font resolves or is installed
	/// loads as a face (the last resort expects it to) with its em box, 0.8
	/// em up and 0.2 em down, a half-em `.notdef` and no character mapped,
	/// and text in it lays out a line an em high.
	#[test]
	fn the_blank_last_resort_font_lays_out_a_line() {
		use skrifa::{GlyphId, instance::LocationRef};

		let mut fonts = FontSystem::new();
		let blank = fonts.push_blank_face();
		let face = &mut fonts.faces[blank as usize];
		assert!((face.upem - 1000.0).abs() < f32::EPSILON);
		assert_eq!(face.glyph('a'), 0);
		let font = FontRef::new(&super::BLANK_FONT).unwrap();
		let advance = font
			.glyph_metrics(Size::unscaled(), LocationRef::default())
			.advance_width(GlyphId::NOTDEF);
		assert_eq!(advance, Some(500.0));

		fonts
			.add_face_data("Blank", &super::BLANK_FONT[..], (400.0, 400.0), false)
			.unwrap();
		let style = TextStyle {
			families: vec![Family::Named("Blank".to_owned())],
			size: 20.0,
			..TextStyle::default()
		};
		let metrics = fonts.primary_unrounded_metrics(&style);
		assert!((metrics.ascent - 16.0).abs() < 1e-3, "{metrics:?}");
		assert!((metrics.descent - 4.0).abs() < 1e-3, "{metrics:?}");
		// An unassigned code point: no face maps it, so the blank face's
		// `.notdef` draws it wherever no host font claims every one.
		let item = InlineItem::Text { text: "\u{378}".to_owned(), style, span: 0 };
		let para = crate::layout(&mut fonts, &[item], None, &ParagraphStyle::default());
		assert_eq!(para.lines.len(), 1);
		assert!(para.height >= 20.0 - 1e-3, "{}", para.height);
	}

	#[test]
	fn a_language_switch_shapes_laid_out_text_again() {
		let fonts = super::FontSystem::new();
		let before = fonts.cascade_generation();
		stencil_i18n::set_locale(stencil_i18n::Locale::parse("ja").unwrap());
		let after = fonts.cascade_generation();
		stencil_i18n::set_locale(stencil_i18n::Locale::EN);
		assert_ne!(after, before);
	}

	#[test]
	fn pick_localized_name_respects_locale_and_keeps_zh_scripts_separate() {
		use stencil_i18n::Locale;

		let yahei = [("zh-CN", "微软雅黑"), ("zh-TW", "微軟雅黑"), ("en-US", "Microsoft YaHei")];
		assert_eq!(
			super::pick_localized_name(yahei, "Microsoft YaHei", &Locale::EN),
			None,
			"English keeps canonical name"
		);
		assert_eq!(
			super::pick_localized_name(yahei, "Microsoft YaHei", &Locale::parse("zh-Hans").unwrap())
				.as_deref(),
			Some("微软雅黑")
		);
		assert_eq!(
			super::pick_localized_name(yahei, "Microsoft YaHei", &Locale::parse("zh-Hant").unwrap())
				.as_deref(),
			Some("微軟雅黑")
		);
		let hk = [("zh-TW", "繁中TW"), ("zh-HK", "繁中HK"), ("zh-CN", "简中CN")];
		assert_eq!(
			super::pick_localized_name(hk, "Test", &Locale::parse("zh-HK").unwrap()).as_deref(),
			Some("繁中HK")
		);
		// Simplified and Traditional must never cross-match.
		assert_eq!(
			super::pick_localized_name(
				[("zh-TW", "微軟雅黑")],
				"Microsoft YaHei",
				&Locale::parse("zh-Hans").unwrap()
			),
			None
		);
		assert_eq!(
			super::pick_localized_name(
				[("zh-CN", "微软雅黑")],
				"Microsoft YaHei",
				&Locale::parse("zh-Hant").unwrap()
			),
			None
		);
		assert_eq!(
			super::pick_localized_name(
				[("ja-JP", "メイリオ")],
				"Meiryo",
				&Locale::parse("ja").unwrap()
			)
			.as_deref(),
			Some("メイリオ")
		);
		assert_eq!(
			super::pick_localized_name(
				[("ko-KR", "맑은 고딕")],
				"Malgun Gothic",
				&Locale::parse("ko").unwrap()
			)
			.as_deref(),
			Some("맑은 고딕")
		);
		let serbian = [("sr-Latn-CS", "Slova"), ("sr-Cyrl-CS", "Слова")];
		assert_eq!(
			super::pick_localized_name(serbian, "Letters", &Locale::parse("sr").unwrap()).as_deref(),
			Some("Слова")
		);
		// Deduplicate when localized name equals canonical name.
		assert_eq!(
			super::pick_localized_name(
				[("zh-CN", "Geist")],
				"Geist",
				&Locale::parse("zh-Hans").unwrap()
			),
			None
		);
	}
}
