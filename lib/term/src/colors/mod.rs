//! kitty's color model: the 256-color table, the theme's dynamic colors, the
//! program's overrides of both, and the escape codes that read and write them.
//!
//! [`Theme`] is the configured state — what kitty's `color0`–`color255`,
//! `foreground`, `background`, `cursor`, … settings hold. [`Palette`] is the
//! live state: it starts from a [`Theme`] and changes when the program sends a
//! color escape code. The renderer resolves cell colors through
//! [`Palette::rgb`]; the escape-code parsers call the `osc_*` methods, which
//! return the reply payload the caller frames and writes back to the child.
//! The color stack is saved and restored as a whole.
//!
//! Nothing here draws or does I/O.

use stencil_color::{
	Rgb8,
	kitty::{self, Lab, serialize_8, serialize_16},
};

use crate::cell::Color;

/// Number of entries in the ANSI 256-color table.
const PALETTE_LEN: usize = 256;

/// How many transparent background colors OSC 21 can address. kitty has eight
/// slots; the config file fills at most seven of them.
const TRANSPARENT_SLOTS: usize = 8;

/// The OSC 21 key prefix for the transparent background colors.
const TRANSPARENT_PREFIX: &str = "transparent_background_color";

/// Maximum number of entries in the color stack.
const MAX_STACK_DEPTH: usize = 10;

/// A background color that is drawn with reduced opacity (kitty's
/// `transparent_background_colors`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransparentColor {
	/// The background color the rule matches.
	pub color:   Rgb8,
	/// Opacity in `0..=1`; a negative value means "use the
	/// `background_opacity` setting instead".
	pub opacity: f32,
}

/// The concrete colors a renderer draws one cell with, after reverse video,
/// hidden text, selection and the theme's defaults have been applied.
///
/// DIM (SGR 2) and bold are *not* applied here: kitty dims with an opacity and
/// renders bold with a heavier font, both of which only the renderer knows
/// (`dim_opacity`, the bold font). See [`crate::Screen::resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedColors {
	/// Text color.
	pub fg:        Rgb8,
	/// Cell background.
	pub bg:        Rgb8,
	/// Underline/decoration color (SGR 58/59 follow the text color).
	pub underline: Rgb8,
}

/// The configured colors: the 256-color table, the dynamic colors and the
/// prompt-mark colors, as read from the configuration. [`Theme::default`] is
/// kitty's default configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
	/// The 256 ANSI colors. Entries 16–255 are the fixed 6×6×6 cube and gray
	/// ramp (`palette_generate fixed`, kitty's default).
	pub palette: [Rgb8; PALETTE_LEN],
	/// Default foreground text color.
	pub foreground: Rgb8,
	/// Default background color.
	pub background: Rgb8,
	/// Cursor color; `None` means reverse video (kitty's `cursor none`).
	pub cursor: Option<Rgb8>,
	/// Color of the text under the cursor; `None` means the cell's own
	/// background (kitty's `cursor_text_color background`).
	pub cursor_text: Option<Rgb8>,
	/// Selection foreground; `None` means reverse video.
	pub selection_foreground: Option<Rgb8>,
	/// Selection background; `None` means reverse video.
	pub selection_background: Option<Rgb8>,
	/// Visual bell color; `None` falls back to the selection background.
	pub visual_bell: Option<Rgb8>,
	/// Background colors drawn with reduced opacity, slot 0 first (OSC 21
	/// keys `transparent_background_color1` … `transparent_background_color8`).
	pub transparent_background_colors: [Option<TransparentColor>; TRANSPARENT_SLOTS],
	/// Foreground colors of prompt marks 1–3 (OSC 133 shell integration).
	pub mark_foregrounds: [Rgb8; 3],
	/// Background colors of prompt marks 1–3.
	pub mark_backgrounds: [Rgb8; 3],
}

impl Default for Theme {
	fn default() -> Self {
		Self {
			palette: default_palette(),
			foreground: Rgb8::new(0xdd, 0xdd, 0xdd),
			background: Rgb8::BLACK,
			cursor: Some(Rgb8::new(0xcc, 0xcc, 0xcc)),
			cursor_text: Some(Rgb8::new(0x11, 0x11, 0x11)),
			selection_foreground: Some(Rgb8::BLACK),
			selection_background: Some(Rgb8::new(0xff, 0xfa, 0xcd)),
			visual_bell: None,
			transparent_background_colors: [None; TRANSPARENT_SLOTS],
			mark_foregrounds: [Rgb8::BLACK; 3],
			mark_backgrounds: [
				Rgb8::new(0x98, 0xd3, 0xcb),
				Rgb8::new(0xf2, 0xdc, 0xd3),
				Rgb8::new(0xf2, 0x74, 0xbc),
			],
		}
	}
}

/// The default 256-color table: kitty's sixteen base colors, then the 6×6×6
/// cube and the 24-step gray ramp that `palette_generate fixed` fills in.
const fn default_palette() -> [Rgb8; PALETTE_LEN] {
	/// kitty's `color0`–`color15` defaults.
	const BASE: [Rgb8; 16] = [
		Rgb8::new(0x00, 0x00, 0x00),
		Rgb8::new(0xcc, 0x04, 0x03),
		Rgb8::new(0x19, 0xcb, 0x00),
		Rgb8::new(0xce, 0xcb, 0x00),
		Rgb8::new(0x0d, 0x73, 0xcc),
		Rgb8::new(0xcb, 0x1e, 0xd1),
		Rgb8::new(0x0d, 0xcd, 0xcd),
		Rgb8::new(0xdd, 0xdd, 0xdd),
		Rgb8::new(0x76, 0x76, 0x76),
		Rgb8::new(0xf2, 0x20, 0x1f),
		Rgb8::new(0x23, 0xfd, 0x00),
		Rgb8::new(0xff, 0xfd, 0x00),
		Rgb8::new(0x1a, 0x8f, 0xff),
		Rgb8::new(0xfd, 0x28, 0xff),
		Rgb8::new(0x14, 0xff, 0xff),
		Rgb8::new(0xff, 0xff, 0xff),
	];
	let mut palette = [Rgb8::BLACK; PALETTE_LEN];
	let mut index = 0;
	while index < BASE.len() {
		palette[index] = BASE[index];
		index += 1;
	}
	let fixed = fixed_cube_and_ramp();
	index = 0;
	while index < fixed.len() {
		palette[16 + index] = fixed[index];
		index += 1;
	}
	palette
}

/// The fixed `palette_generate fixed` entries 16–255: the 6×6×6 color cube
/// over the levels `00 5f 87 af d7 ff`, then the 24-step gray ramp `8 + 10i`.
const fn fixed_cube_and_ramp() -> [Rgb8; PALETTE_LEN - 16] {
	/// Channel values of the color cube.
	const LEVELS: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
	let mut entries = [Rgb8::BLACK; PALETTE_LEN - 16];
	let mut index = 0;
	let mut red = 0;
	while red < 6 {
		let mut green = 0;
		while green < 6 {
			let mut blue = 0;
			while blue < 6 {
				entries[index] = Rgb8::new(LEVELS[red], LEVELS[green], LEVELS[blue]);
				index += 1;
				blue += 1;
			}
			green += 1;
		}
		red += 1;
	}
	let mut step: u8 = 0;
	while step < 24 {
		let value = 8 + step * 10;
		entries[index] = Rgb8([value; 3]);
		index += 1;
		step += 1;
	}
	entries
}

/// How entries 16–255 of the color table are filled in (`palette_generate`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaletteGenerate {
	/// The fixed 6×6×6 cube and gray ramp of historic terminals (kitty's
	/// default).
	#[default]
	Fixed,
	/// Generate the entries from the base colors in CIE LAB. Worse
	/// readability in light themes, but closer to the fixed encoding.
	Legacy,
	/// Like [`Self::Legacy`], but keeps the semantic meaning of the colors in
	/// light themes by not inverting the interpolation endpoints.
	Semantic,
}

impl Theme {
	/// Replace entries 16–255 according to `mode`, as kitty's `palette_generate`
	/// option does. Entries 0–15, the background and the foreground are the
	/// inputs and are left alone.
	pub fn generate_palette(&mut self, mode: PaletteGenerate) {
		if mode == PaletteGenerate::Fixed {
			self.palette[16..].copy_from_slice(&fixed_cube_and_ramp());
			return;
		}
		let semantic = mode == PaletteGenerate::Semantic;
		let entries =
			generate_palette_entries(&self.palette, self.background, self.foreground, semantic);
		self.palette[16..].copy_from_slice(&entries);
	}
}

/// Generate table entries 16–255 from the base colors: kitty's
/// `palette_generate legacy` (and `semantic`) algorithm.
///
/// `base` supplies the interpolation endpoints 1–6, `background` and
/// `foreground` are the endpoints 0 and 7. The whole computation happens in
/// kitty's CIE LAB approximation ([`Lab`]); `semantic`
/// suppresses the endpoint swap that a light theme otherwise gets, which is
/// the only difference between kitty's `legacy` and `semantic`.
#[must_use]
pub fn generate_palette_entries(
	base: &[Rgb8; PALETTE_LEN],
	background: Rgb8,
	foreground: Rgb8,
	semantic: bool,
) -> [Rgb8; PALETTE_LEN - 16] {
	let mut endpoints = [Lab::default(); 8];
	endpoints[0] = Lab::from(background);
	endpoints[7] = Lab::from(foreground);
	for (index, color) in endpoints.iter_mut().enumerate().take(7).skip(1) {
		*color = Lab::from(base[index]);
	}
	// A light theme (foreground lighter than the background) gets the two
	// endpoints swapped unless semantic generation was asked for, so the cube
	// stays usable on a light background.
	if endpoints[7].lightness() < endpoints[0].lightness() && !semantic {
		endpoints.swap(0, 7);
	}
	let mut entries = [Rgb8::BLACK; PALETTE_LEN - 16];
	for (index, entry) in entries.iter_mut().enumerate() {
		let lab = if index < 216 {
			let (r, g, b) = (index / 36, (index % 36) / 6, index % 6);
			let tr = r as f32 / 5.0;
			let tg = g as f32 / 5.0;
			let tb = b as f32 / 5.0;
			let c0 = endpoints[0].lerp(endpoints[1], tr);
			let c1 = endpoints[2].lerp(endpoints[3], tr);
			let c2 = endpoints[4].lerp(endpoints[5], tr);
			let c3 = endpoints[6].lerp(endpoints[7], tr);
			let c4 = c0.lerp(c1, tg);
			let c5 = c2.lerp(c3, tg);
			c4.lerp(c5, tb)
		} else {
			let step = (index - 216 + 1) as f32 / 25.0;
			endpoints[0].lerp(endpoints[7], step)
		};
		*entry = lab.to_rgb8();
	}
	entries
}

/// What a [`Color::Default`] placeholder stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
	/// Text: the default foreground.
	Foreground,
	/// Cell background: the default background.
	Background,
	/// Underline/decoration color (SGR 58/59): the default foreground. For a
	/// cell whose foreground is not the default one, use [`Palette::underline`].
	Underline,
}

/// One of the seven dynamic colors. The order is the order the color stack
/// saves them in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
	/// Default foreground.
	Foreground,
	/// Default background.
	Background,
	/// Cursor color.
	Cursor,
	/// Color of the text under the cursor.
	CursorText,
	/// Selection foreground.
	SelectionForeground,
	/// Selection background.
	SelectionBackground,
	/// Visual bell color.
	VisualBell,
}

impl Which {
	/// The slot in a saved state.
	const fn index(self) -> usize {
		self as usize
	}

	/// The dynamic color an OSC 10–19 code names, reset codes included.
	/// OSC 13–16 and 18 are pointer/Textronic colors, which kitty ignores.
	const fn from_osc(code: u32) -> Option<Self> {
		match code {
			10 | 110 => Some(Self::Foreground),
			11 | 111 => Some(Self::Background),
			12 | 112 => Some(Self::Cursor),
			17 | 117 => Some(Self::SelectionBackground),
			19 | 119 => Some(Self::SelectionForeground),
			_ => None,
		}
	}

	/// The dynamic color an OSC 21 key names.
	fn from_name(name: &str) -> Option<Self> {
		match name {
			"foreground" => Some(Self::Foreground),
			"background" => Some(Self::Background),
			"cursor" => Some(Self::Cursor),
			"cursor_text" => Some(Self::CursorText),
			"selection_foreground" => Some(Self::SelectionForeground),
			"selection_background" => Some(Self::SelectionBackground),
			"visual_bell" => Some(Self::VisualBell),
			_ => None,
		}
	}

	/// Whether the color may be "dynamic": a program can set it to `None`, and
	/// the default value may be `None` too. The two base colors cannot.
	const fn nullable(self) -> bool {
		!matches!(self, Self::Foreground | Self::Background)
	}
}

/// A program's override of one dynamic color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Dyn {
	/// Not overridden: the configured color applies.
	#[default]
	NotSet,
	/// Set to "dynamic" (`None`): reverse video, or the cell background under
	/// the cursor.
	Special,
	/// An explicit color.
	Rgb(Rgb8),
}

/// Everything a program can change about the terminal's colors: the overridden
/// dynamic colors, the live 256-color table and the transparent-color
/// overrides. This is what the color stack pushes and pops.
#[derive(Clone, Copy, Debug, PartialEq)]
struct State {
	/// One [`Dyn`] per [`Which`].
	dynamic:     [Dyn; 7],
	/// The live 256-color table.
	table:       [Rgb8; PALETTE_LEN],
	/// Indexed colors set by the program, even when equal to the old theme.
	overridden:  [u64; PALETTE_LEN / u64::BITS as usize],
	/// Transparent background overrides, per slot.
	transparent: [Option<TransparentColor>; TRANSPARENT_SLOTS],
}

impl State {
	/// An unmodified copy of `theme`.
	const fn from_theme(theme: &Theme) -> Self {
		Self {
			dynamic:     [Dyn::NotSet; 7],
			table:       theme.palette,
			overridden:  [0; PALETTE_LEN / u64::BITS as usize],
			transparent: [None; TRANSPARENT_SLOTS],
		}
	}

	const fn set_indexed(&mut self, index: u8, color: Option<Rgb8>, theme: &Theme) {
		let i = index as usize;
		let bits = &mut self.overridden[i / u64::BITS as usize];
		let bit = 1 << (i % u64::BITS as usize);
		self.table[i] = if let Some(color) = color {
			*bits |= bit;
			color
		} else {
			*bits &= !bit;
			theme.palette[i]
		};
	}

	fn rebase(&mut self, theme: &Theme) {
		for (i, (live, &default)) in self.table.iter_mut().zip(&theme.palette).enumerate() {
			if self.overridden[i / u64::BITS as usize] & (1 << (i % u64::BITS as usize)) == 0 {
				*live = default;
			}
		}
	}
}

impl Default for State {
	fn default() -> Self {
		Self {
			dynamic:     [Dyn::NotSet; 7],
			table:       [Rgb8::BLACK; PALETTE_LEN],
			overridden:  [u64::MAX; PALETTE_LEN / u64::BITS as usize],
			transparent: [None; TRANSPARENT_SLOTS],
		}
	}
}

/// The live colors of one terminal: a [`Theme`] plus the changes a program has
/// made with color escape codes, plus the color stack.
#[derive(Clone, Debug)]
pub struct Palette {
	/// The configured colors.
	theme:              Theme,
	/// The program's changes.
	state:              State,
	/// Opacity used by transparent colors that ask for the `background_opacity`
	/// setting.
	background_opacity: f32,
	/// Saved states, oldest first.
	stack:              Vec<State>,
	/// How many slots of `stack` are in use.
	depth:              usize,
	/// Whether an escape code changed a color since the last
	/// [`Palette::take_dirty`].
	dirty:              bool,
}

impl Default for Palette {
	fn default() -> Self {
		Self::new(Theme::default())
	}
}

impl Palette {
	/// A palette with no program overrides, using `theme`.
	#[must_use]
	pub const fn new(theme: Theme) -> Self {
		Self {
			state: State::from_theme(&theme),
			theme,
			background_opacity: 1.0,
			stack: Vec::new(),
			depth: 0,
			dirty: false,
		}
	}

	/// Whether an escape code has changed a color since the last call, and
	/// clears the flag. The embedder repaints when this is true.
	pub const fn take_dirty(&mut self) -> bool {
		let dirty = self.dirty;
		self.dirty = false;
		dirty
	}

	/// The configured colors this palette was built from.
	#[must_use]
	pub const fn theme(&self) -> &Theme {
		&self.theme
	}

	/// Replace the configured colors, dropping every program override. A
	/// configuration reload resets the overridden colors and re-reads the
	/// color table; the color stack is left in place.
	pub const fn set_theme(&mut self, theme: Theme) {
		self.state = State::from_theme(&theme);
		self.theme = theme;
		self.dirty = true;
	}

	/// Change the viewer's base colors without erasing colors set by the
	/// program.
	pub(super) fn rebase_theme(&mut self, theme: Theme) {
		self.state.rebase(&theme);
		for state in &mut self.stack {
			state.rebase(&theme);
		}
		self.theme = theme;
		self.dirty = true;
	}

	/// Reset the palette to the configured colors and empty the color stack
	/// (used for a full terminal reset).
	pub fn reset(&mut self) {
		self.state = State::from_theme(&self.theme);
		self.stack.clear();
		self.depth = 0;
		self.dirty = true;
	}

	/// Resolve a cell color to a concrete value.
	///
	/// `Color::Default` resolves through `role`, an indexed color is looked up
	/// in the live table and a 24-bit color is returned unchanged.
	#[must_use]
	pub const fn rgb(&self, color: Color, role: Role) -> Rgb8 {
		match color {
			Color::Default => match role {
				Role::Foreground | Role::Underline => self.default_fg(),
				Role::Background => self.default_bg(),
			},
			Color::Indexed(index) => self.palette(index),
			Color::Rgb(color) => color,
		}
	}

	/// Resolve an underline/decoration color for a cell whose foreground is
	/// `cell_fg`: SGR 59 makes an unset underline color follow the text color.
	#[must_use]
	pub const fn underline(&self, color: Color, cell_fg: Rgb8) -> Rgb8 {
		match color {
			Color::Default => cell_fg,
			other => self.rgb(other, Role::Foreground),
		}
	}

	/// The live color of palette entry `index`.
	#[must_use]
	pub const fn palette(&self, index: u8) -> Rgb8 {
		self.state.table[index as usize]
	}

	/// The whole live 256-color table.
	#[must_use]
	pub const fn palette_table(&self) -> &[Rgb8; PALETTE_LEN] {
		&self.state.table
	}

	/// The default foreground text color.
	#[must_use]
	pub const fn default_fg(&self) -> Rgb8 {
		match self.state.dynamic[Which::Foreground.index()] {
			Dyn::Rgb(color) => color,
			_ => self.theme.foreground,
		}
	}

	/// The default background color.
	#[must_use]
	pub const fn default_bg(&self) -> Rgb8 {
		match self.state.dynamic[Which::Background.index()] {
			Dyn::Rgb(color) => color,
			_ => self.theme.background,
		}
	}

	/// The cursor color; `None` means reverse video.
	#[must_use]
	pub const fn cursor(&self) -> Option<Rgb8> {
		self.dynamic(Which::Cursor)
	}

	/// The color of the text under the cursor; `None` means the cell's own
	/// background.
	#[must_use]
	pub const fn cursor_text(&self) -> Option<Rgb8> {
		self.dynamic(Which::CursorText)
	}

	/// The selection foreground; `None` means reverse video.
	#[must_use]
	pub const fn selection_foreground(&self) -> Option<Rgb8> {
		self.dynamic(Which::SelectionForeground)
	}

	/// The selection background; `None` means reverse video.
	#[must_use]
	pub const fn selection_background(&self) -> Option<Rgb8> {
		self.dynamic(Which::SelectionBackground)
	}

	/// The visual bell color; `None` falls back to the selection background.
	#[must_use]
	pub const fn visual_bell(&self) -> Option<Rgb8> {
		self.dynamic(Which::VisualBell)
	}

	/// Whether the default background is dark, which the embedder reports for
	/// `CSI ? 996 n` and mode 2031.
	#[must_use]
	pub fn is_dark(&self) -> bool {
		kitty::is_dark(self.default_bg())
	}

	/// The foreground color of prompt mark `mark` (0–2 for marks 1–3).
	#[must_use]
	pub const fn mark_foreground(&self, mark: usize) -> Rgb8 {
		// `usize::min` is not const-callable, and there are three marks.
		self.theme.mark_foregrounds[if mark > 2 { 2 } else { mark }]
	}

	/// The background color of prompt mark `mark` (0–2 for marks 1–3).
	#[must_use]
	pub const fn mark_background(&self, mark: usize) -> Rgb8 {
		self.theme.mark_backgrounds[if mark > 2 { 2 } else { mark }]
	}

	/// The transparent background rule for slot `index` (0–7), with its
	/// opacity already resolved against [`Palette::background_opacity`].
	#[must_use]
	pub fn transparent_background(&self, index: usize) -> Option<(Rgb8, f32)> {
		let rule = self
			.state
			.transparent
			.get(index)
			.copied()
			.flatten()
			.or_else(|| {
				self
					.theme
					.transparent_background_colors
					.get(index)
					.copied()
					.flatten()
			})?;
		let opacity = if rule.opacity < 0.0 {
			self.background_opacity
		} else {
			rule.opacity
		};
		Some((rule.color, opacity))
	}

	/// The opacity used for transparent colors that do not set their own.
	#[must_use]
	pub const fn background_opacity(&self) -> f32 {
		self.background_opacity
	}

	/// Set the opacity used for transparent colors that do not set their own.
	pub const fn set_background_opacity(&mut self, opacity: f32) {
		self.background_opacity = opacity;
	}

	/// Handle OSC 4 (query or set palette entries given as `idx;spec` pairs)
	/// and OSC 104 (reset the whole palette, or just the listed indices).
	///
	/// `spec` is the payload after the code. Returns one reply payload per
	/// query, ready to be framed as `OSC <payload> ST`; a set produces nothing.
	pub fn osc_color_table(&mut self, code: u32, spec: &str) -> Vec<String> {
		let mut replies = Vec::new();
		match code {
			4 => {
				// Fast path for the common single `index;spec` pair without
				// allocating a `Vec<&str>`.
				if let Some((index, value)) = spec.split_once(';')
					&& !value.contains(';')
				{
					if let Ok(index) = index.trim().parse::<u8>() {
						if value == "?" {
							replies.push(format!("4;{index};{}", serialize_16(self.palette(index))));
						} else if let Some(color) = kitty::parse(value) {
							self.state.set_indexed(index, Some(color), &self.theme);
							self.dirty = true;
						}
					}
					return replies;
				}
				let parts: Vec<&str> = spec.split(';').collect();
				if !parts.len().is_multiple_of(2) {
					return replies;
				}
				for &[index, value] in parts.as_chunks::<2>().0 {
					let Ok(index) = index.trim().parse::<u8>() else {
						continue;
					};
					if value == "?" {
						replies.push(format!("4;{index};{}", serialize_16(self.palette(index))));
					} else if let Some(color) = kitty::parse(value) {
						self.state.set_indexed(index, Some(color), &self.theme);
						self.dirty = true;
					}
				}
			},
			104 => {
				self.dirty = true;
				if spec.trim().is_empty() {
					self.state.table = self.theme.palette;
					self.state.overridden.fill(0);
				} else {
					for part in spec.split(';') {
						if let Ok(index) = part.trim().parse::<u8>() {
							self.state.set_indexed(index, None, &self.theme);
						}
					}
				}
			},
			_ => {},
		}
		replies
	}

	/// Handle OSC 10/11/12/17/19 and their reset forms 110/111/112/117/119.
	///
	/// `spec` is the payload after the code; each `;`-separated value applies
	/// to the next dynamic color, a value of `?` queries it and an empty or
	/// unparseable value resets it to the configured color. Returns one reply
	/// payload per query, ready to be framed as `OSC <payload> ST`.
	pub fn osc_dynamic_color(&mut self, code: u32, spec: &str) -> Vec<String> {
		let mut replies = Vec::new();
		for (offset, value) in spec.split(';').enumerate() {
			// kitty advances the code for every field, so one escape can set
			// several colors.
			let code = code + offset as u32;
			if let Some(which) = Which::from_osc(code) {
				let slot = which.index();
				if value != "?" {
					self.dirty = true;
				}
				if value == "?" {
					let color = self.dynamic(which).unwrap_or(Rgb8::BLACK);
					replies.push(format!("{code};{}", serialize_16(color)));
				} else if code >= 100 || value.is_empty() {
					self.state.dynamic[slot] = Dyn::NotSet;
				} else if let Some(color) = kitty::parse(value) {
					self.state.dynamic[slot] = Dyn::Rgb(color);
				} else {
					// kitty resets the color when it cannot parse the value.
					self.state.dynamic[slot] = Dyn::NotSet;
				}
			}
		}
		replies
	}

	/// Handle OSC 21, kitty's own color protocol: `key=value` records separated
	/// by `;`.
	///
	/// A record without `=` resets the key, an empty value sets it to
	/// "dynamic", `?` queries it, and an unknown key is echoed back with `?`.
	/// Returns the reply payload (`21;key=value;…`) when any record was a
	/// query, ready to be framed as `OSC <payload> ST`.
	pub fn osc_color(&mut self, spec: &str) -> Option<String> {
		// Only printable ASCII is accepted, because it is echoed back.
		let spec: String = spec
			.chars()
			.filter(|c| c.is_ascii_graphic() || *c == ' ')
			.collect();
		let mut responses: Vec<(String, String)> = Vec::new();
		for record in spec.split(';') {
			self.osc_color_record(record, &mut responses);
		}
		if responses.is_empty() {
			return None;
		}
		let mut reply = String::from("21");
		for (key, value) in &responses {
			reply.push(';');
			reply.push_str(key);
			reply.push('=');
			reply.push_str(value);
		}
		Some(reply)
	}

	/// Push the current colors onto the stack: OSC 30001, `CSI # P` or
	/// `CSI <index> # P`.
	///
	/// `index` 0 addresses the LIFO stack, 1–10 a slot directly. Returns
	/// whether anything was pushed; like kitty, an index above 10 is ignored.
	pub fn push_colors(&mut self, index: u32) -> bool {
		let Ok(index) = usize::try_from(index) else {
			return false;
		};
		if index > MAX_STACK_DEPTH {
			return false;
		}
		let saved = self.state;
		if index == 0 {
			if self.depth >= self.stack.len() {
				if self.stack.len() >= MAX_STACK_DEPTH {
					// Full: drop the oldest entry and push onto the top.
					self.stack.remove(0);
					self.stack.push(saved);
				} else {
					self.stack.push(saved);
					self.depth += 1;
				}
			} else {
				self.stack[self.depth] = saved;
				self.depth += 1;
			}
			self.dirty = true;
			return true;
		}
		let slot = index - 1;
		if self.stack.len() <= slot {
			self.stack.resize(slot + 1, State::default());
		}
		self.stack[slot] = saved;
		self.dirty = true;
		true
	}

	/// Pop colors from the stack: OSC 30101, `CSI # Q` or `CSI <index> # Q`.
	/// Returns whether a saved state was restored. Popping by index leaves the
	/// LIFO depth alone, as in kitty.
	pub fn pop_colors(&mut self, index: u32) -> bool {
		let Ok(index) = usize::try_from(index) else {
			return false;
		};
		if index == 0 {
			if self.depth == 0 {
				return false;
			}
			self.depth -= 1;
			self.state = self.stack[self.depth];
			self.dirty = true;
			return true;
		}
		let slot = index - 1;
		if slot < self.stack.len() {
			self.state = self.stack[slot];
			self.dirty = true;
			true
		} else {
			false
		}
	}

	/// The number of entries on the color stack.
	#[must_use]
	pub fn stack_depth(&self) -> u32 {
		u32::try_from(self.depth).unwrap_or(u32::MAX)
	}

	/// The `CSI # R` reply payload: the top slot and the number of entries,
	/// ready to be framed as `CSI <payload>`.
	#[must_use]
	pub fn report_colors(&self) -> String {
		format!("{};{}#Q", self.depth.saturating_sub(1), self.depth)
	}

	/// The effective value of a dynamic color; `None` means "dynamic".
	const fn dynamic(&self, which: Which) -> Option<Rgb8> {
		match self.state.dynamic[which.index()] {
			Dyn::Special => None,
			Dyn::Rgb(color) => Some(color),
			Dyn::NotSet => match which {
				Which::Foreground => Some(self.theme.foreground),
				Which::Background => Some(self.theme.background),
				Which::Cursor => self.theme.cursor,
				Which::CursorText => self.theme.cursor_text,
				Which::SelectionForeground => self.theme.selection_foreground,
				Which::SelectionBackground => self.theme.selection_background,
				Which::VisualBell => self.theme.visual_bell,
			},
		}
	}

	/// Apply one `key=value` record of an OSC 21 payload.
	fn osc_color_record(&mut self, record: &str, responses: &mut Vec<(String, String)>) {
		let (key, separated, value) = match record.split_once('=') {
			Some((key, value)) => (key, true, value),
			None => (record, false, ""),
		};
		if let Some(slot) = key.strip_prefix(TRANSPARENT_PREFIX) {
			match slot.parse::<usize>() {
				Ok(index) => self.transparent_color_record(index, key, separated, value, responses),
				// An index that is not a number is just an unknown key.
				Err(_) if separated && value == "?" => respond(responses, key, "?"),
				Err(_) => {},
			}
			return;
		}
		let which = Which::from_name(key);
		let index = key.trim().parse::<u8>().ok();
		if !separated {
			// Reset to the configured value.
			if let Some(which) = which {
				self.state.dynamic[which.index()] = Dyn::NotSet;
				self.dirty = true;
			} else if let Some(index) = index {
				self.state.set_indexed(index, None, &self.theme);
				self.dirty = true;
			}
			return;
		}
		if value == "?" {
			let answer = if let Some(which) = which {
				self.dynamic(which).map_or_default(serialize_8)
			} else if let Some(index) = index {
				serialize_8(self.palette(index))
			} else {
				String::from("?")
			};
			respond(responses, key, &answer);
			return;
		}
		// An `@` suffix carries an alpha value, which OSC 21 ignores.
		let color_spec = value.split('@').next().unwrap_or(value);
		if value.is_empty() {
			if let Some(which) = which
				&& which.nullable()
			{
				self.state.dynamic[which.index()] = Dyn::Special;
				self.dirty = true;
			} else if let Some(index) = index {
				self.state.set_indexed(index, None, &self.theme);
				self.dirty = true;
			}
			return;
		}
		if let Some(which) = which
			&& let Some(color) = kitty::parse(color_spec)
		{
			self.state.dynamic[which.index()] = Dyn::Rgb(color);
			self.dirty = true;
		} else if let Some(index) = index
			&& let Some(color) = kitty::parse(color_spec)
		{
			self.state.set_indexed(index, Some(color), &self.theme);
			self.dirty = true;
		}
	}

	/// Apply one `transparent_background_color<n>` record of an OSC 21 payload.
	fn transparent_color_record(
		&mut self,
		index: usize,
		key: &str,
		separated: bool,
		value: &str,
		responses: &mut Vec<(String, String)>,
	) {
		let slot = index
			.checked_sub(1)
			.filter(|slot| *slot < TRANSPARENT_SLOTS);
		if !separated {
			if let Some(slot) = slot {
				self.state.transparent[slot] = None;
				self.dirty = true;
			}
			return;
		}
		if value == "?" {
			let answer = match (slot, slot.and_then(|slot| self.transparent_background(slot))) {
				(Some(_), Some((color, opacity))) => {
					format!("{}@{:.4}", serialize_8(color), opacity.clamp(0.0, 1.0))
				},
				(Some(_), None) => String::new(),
				(None, _) => String::from("?"),
			};
			respond(responses, key, &answer);
			return;
		}
		let Some(slot) = slot else { return };
		let (color_spec, opacity) = match value.split_once('@') {
			Some((color, opacity)) => (color, opacity.parse::<f32>().unwrap_or(-1.0)),
			None => (value, -1.0),
		};
		if let Some(color) = kitty::parse(color_spec) {
			let opacity = if opacity.is_nan() {
				-1.0
			} else {
				opacity.clamp(-1.0, 1.0)
			};
			self.state.transparent[slot] = Some(TransparentColor { color, opacity });
			self.dirty = true;
		}
	}
}

/// Record a reply for `key`, keeping the position of a key that repeats.
fn respond(responses: &mut Vec<(String, String)>, key: &str, value: &str) {
	if let Some(entry) = responses.iter_mut().find(|(existing, _)| existing == key) {
		entry.1.clear();
		entry.1.push_str(value);
	} else {
		responses.push((key.to_owned(), value.to_owned()));
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const fn rgb(value: u32) -> Rgb8 {
		Rgb8::from_u32(value)
	}

	#[test]
	fn default_palette_has_the_configured_base_cube_and_ramp() {
		let palette = Theme::default().palette;
		assert_eq!(palette[0], rgb(0x000000));
		assert_eq!(palette[1], rgb(0xcc0403));
		assert_eq!(palette[1].to_u32(), 0x00cc_0403);
		assert_eq!(palette[7], rgb(0xdddddd));
		assert_eq!(palette[8], rgb(0x767676));
		assert_eq!(palette[12], rgb(0x1a8fff));
		assert_eq!(palette[15], rgb(0xffffff));
		// Cube: 16 + 36r + 6g + b over the levels 0, 5f, 87, af, d7, ff.
		assert_eq!(palette[16], rgb(0x000000));
		assert_eq!(palette[17], rgb(0x00005f));
		assert_eq!(palette[21], rgb(0x0000ff));
		assert_eq!(palette[22], rgb(0x005f00));
		assert_eq!(palette[52], rgb(0x5f0000));
		assert_eq!(palette[196], rgb(0xff0000));
		assert_eq!(palette[231], rgb(0xffffff));
		// Gray ramp: 8 + 10i.
		assert_eq!(palette[232], rgb(0x080808));
		assert_eq!(palette[244], rgb(0x808080));
		assert_eq!(palette[255], rgb(0xeeeeee));
	}

	#[test]
	fn default_dynamic_colors_match_kitty() {
		let palette = Palette::default();
		assert_eq!(palette.default_fg(), rgb(0xdddddd));
		assert_eq!(palette.default_bg(), rgb(0x000000));
		assert_eq!(palette.cursor(), Some(rgb(0xcccccc)));
		assert_eq!(palette.cursor_text(), Some(rgb(0x111111)));
		assert_eq!(palette.selection_foreground(), Some(rgb(0x000000)));
		assert_eq!(palette.selection_background(), Some(rgb(0xfffacd)));
		assert_eq!(palette.visual_bell(), None);
		assert!(palette.is_dark());
		assert_eq!(palette.transparent_background(0), None);
		assert_eq!(palette.mark_background(0), rgb(0x98d3cb));
	}

	#[test]
	fn rgb_resolves_every_color_kind() {
		let palette = Palette::default();
		assert_eq!(palette.rgb(Color::Default, Role::Foreground), rgb(0xdddddd));
		assert_eq!(palette.rgb(Color::Default, Role::Background), rgb(0x000000));
		assert_eq!(palette.rgb(Color::Default, Role::Underline), rgb(0xdddddd));
		assert_eq!(palette.rgb(Color::Indexed(1), Role::Foreground), rgb(0xcc0403));
		assert_eq!(palette.rgb(Color::Rgb(Rgb8::new(1, 2, 3)), Role::Background), rgb(0x010203));
		// An unset underline follows the cell's own foreground, not the default.
		assert_eq!(palette.underline(Color::Default, rgb(0x112233)), rgb(0x112233));
		assert_eq!(palette.underline(Color::Indexed(1), rgb(0x112233)), rgb(0xcc0403));
	}

	#[test]
	fn osc4_queries_and_sets_palette_entries() {
		let mut palette = Palette::default();
		assert_eq!(palette.osc_color_table(4, "1;?"), ["4;1;rgb:cccc/0404/0303".to_owned()]);
		// An odd number of fields is ignored entirely.
		assert!(palette.osc_color_table(4, "1").is_empty());
		// Out-of-range and malformed indices are skipped; the valid one is set.
		assert!(
			palette
				.osc_color_table(4, "300;#123456;zz;#123456;7;#0f0")
				.is_empty()
		);
		assert_eq!(palette.palette(7), rgb(0x00ff00));
		assert_eq!(palette.osc_color_table(4, "7;?"), ["4;7;rgb:0000/ffff/0000".to_owned()]);
		// An unparseable color leaves the entry alone.
		assert!(palette.osc_color_table(4, "7;nope").is_empty());
		assert_eq!(palette.palette(7), rgb(0x00ff00));
		// An index may be padded with spaces, as Python's `int()` allows.
		assert!(palette.osc_color_table(4, " 7 ;#0f0").is_empty());
		assert_eq!(palette.palette(7), rgb(0x00ff00));
	}

	#[test]
	fn osc104_resets_all_or_some_entries() {
		let mut palette = Palette::default();
		palette.osc_color_table(4, "1;#ffffff;9;#ffffff;16;#ffffff");
		assert_eq!(palette.palette(1), rgb(0xffffff));
		assert_eq!(palette.palette(9), rgb(0xffffff));
		assert_eq!(palette.palette(16), rgb(0xffffff));
		palette.osc_color_table(104, "1;9");
		assert_eq!(palette.palette(1), rgb(0xcc0403));
		assert_eq!(palette.palette(9), rgb(0xf2201f));
		assert_eq!(palette.palette(16), rgb(0xffffff), "not listed, so unchanged");
		palette.osc_color_table(104, "");
		assert_eq!(palette.palette(16), rgb(0x000000));
		// Resetting skips indices that are not numbers.
		palette.osc_color_table(4, "1;#ffffff");
		palette.osc_color_table(104, "zz;-1;300;1");
		assert_eq!(palette.palette(1), rgb(0xcc0403));
	}

	#[test]
	fn osc10_to_19_set_query_and_reset_dynamic_colors() {
		let mut palette = Palette::default();
		assert_eq!(palette.osc_dynamic_color(10, "?"), ["10;rgb:dddd/dddd/dddd".to_owned()]);
		assert_eq!(palette.osc_dynamic_color(10, "#ff0000"), Vec::<String>::new());
		assert_eq!(palette.default_fg(), rgb(0xff0000));
		// Codes advance per field, so one escape can set several colors.
		assert_eq!(palette.osc_dynamic_color(10, "rgb:00/ff/00;?"), [
			"11;rgb:0000/0000/0000".to_owned()
		]);
		assert_eq!(palette.default_fg(), rgb(0x00ff00));
		assert_eq!(palette.default_bg(), rgb(0x000000));
		// 110 resets the default foreground, ignoring its value.
		assert!(palette.osc_dynamic_color(110, "white").is_empty());
		assert_eq!(palette.default_fg(), rgb(0xdddddd));
		// A reset code can also be queried.
		assert_eq!(palette.osc_dynamic_color(112, "?"), ["112;rgb:cccc/cccc/cccc".to_owned()]);
		// Cursor color set to reverse video and back.
		assert!(palette.osc_dynamic_color(12, "#123456").is_empty());
		assert_eq!(palette.cursor(), Some(rgb(0x123456)));
		assert!(palette.osc_dynamic_color(12, "").is_empty());
		assert_eq!(palette.cursor(), Some(rgb(0xcccccc)));
		// An unparseable value resets, as in kitty.
		assert!(palette.osc_dynamic_color(10, "#ff0000").is_empty());
		assert!(palette.osc_dynamic_color(10, "nonsense").is_empty());
		assert_eq!(palette.default_fg(), rgb(0xdddddd));
		// An empty value resets to the configured color, not to "dynamic":
		// only OSC 21 can make a color dynamic.
		assert!(palette.osc_dynamic_color(19, "").is_empty());
		assert_eq!(palette.selection_foreground(), Some(rgb(0x000000)));
		assert!(palette.osc_color("selection_foreground=").is_none());
		assert_eq!(palette.selection_foreground(), None);
		// A dynamic color replies with black, as in kitty.
		assert_eq!(palette.osc_dynamic_color(19, "?"), ["19;rgb:0000/0000/0000".to_owned()]);
		// OSC 13–16 and 18 are ignored.
		for code in [13, 14, 15, 16, 18] {
			assert!(palette.osc_dynamic_color(code, "?").is_empty());
		}
	}

	#[test]
	fn osc21_queries_known_and_unknown_keys() {
		let mut palette = Palette::default();
		assert_eq!(palette.osc_color("foreground=?"), Some("21;foreground=rgb:dd/dd/dd".to_owned()));
		assert_eq!(
			palette.osc_color("foreground=?;cursor=?"),
			Some("21;foreground=rgb:dd/dd/dd;cursor=rgb:cc/cc/cc".to_owned())
		);
		// A key with no fixed value replies with an empty value.
		assert_eq!(
			palette.osc_color("visual_bell=?;selection_background=?"),
			Some("21;visual_bell=;selection_background=rgb:ff/fa/cd".to_owned())
		);
		// Palette entries and unknown keys.
		assert_eq!(
			palette.osc_color("1=?;10=?"),
			Some("21;1=rgb:cc/04/03;10=rgb:23/fd/00".to_owned())
		);
		assert_eq!(palette.osc_color("nonsense=?"), Some("21;nonsense=?".to_owned()));
		assert_eq!(palette.osc_color("300=?"), Some("21;300=?".to_owned()));
		assert_eq!(palette.osc_color(""), None);
		// Non-printable bytes are dropped before parsing.
		assert_eq!(
			palette.osc_color("foreground=?\u{1b}"),
			Some("21;foreground=rgb:dd/dd/dd".to_owned())
		);
	}

	#[test]
	fn osc21_sets_and_resets_colors() {
		let mut palette = Palette::default();
		assert_eq!(
			palette.osc_color("foreground=red;foreground=?"),
			Some("21;foreground=rgb:ff/00/00".to_owned())
		);
		assert_eq!(palette.default_fg(), rgb(0xff0000));
		// The base colors cannot be made dynamic.
		assert!(palette.osc_color("foreground=").is_none());
		assert_eq!(palette.default_fg(), rgb(0xff0000));
		// The nullable ones can.
		assert!(palette.osc_color("cursor=").is_none());
		assert_eq!(palette.cursor(), None);
		// A record with no value resets to the configured color.
		assert!(palette.osc_color("foreground").is_none());
		assert_eq!(palette.default_fg(), rgb(0xdddddd));
		// Palette entries: set, query, reset, and the empty form resets too.
		assert!(palette.osc_color("5=#0000ff").is_none());
		assert_eq!(palette.palette(5), rgb(0x0000ff));
		assert_eq!(palette.osc_color("5=?"), Some("21;5=rgb:00/00/ff".to_owned()));
		assert!(palette.osc_color("5").is_none());
		assert_eq!(palette.palette(5), rgb(0xcb1ed1));
		assert!(palette.osc_color("5=#0000ff").is_none());
		assert!(palette.osc_color("5=").is_none());
		assert_eq!(palette.palette(5), rgb(0xcb1ed1));
		// An invalid color leaves the entry alone, and an `@alpha` is dropped.
		assert!(palette.osc_color("5=nope").is_none());
		assert_eq!(palette.palette(5), rgb(0xcb1ed1));
		assert!(palette.osc_color("5=#0000ff@0.5").is_none());
		assert_eq!(palette.palette(5), rgb(0x0000ff));
		// Unknown keys change nothing and are not echoed without a query.
		assert!(palette.osc_color("nonsense=#000000").is_none());
		// A numeric key may be padded with spaces, as Python's `int()` allows.
		assert!(palette.osc_color(" 6 =#0000ff").is_none());
		assert_eq!(palette.palette(6), rgb(0x0000ff));
	}

	#[test]
	fn osc21_transparent_background_colors() {
		let mut palette = Palette::default();
		assert_eq!(
			palette.osc_color("transparent_background_color1=?;transparent_background_color9=?"),
			Some("21;transparent_background_color1=;transparent_background_color9=?".to_owned())
		);
		assert!(
			palette
				.osc_color("transparent_background_color1=#00ff00@0.5")
				.is_none()
		);
		assert_eq!(palette.transparent_background(0), Some((rgb(0x00ff00), 0.5)));
		assert_eq!(
			palette.osc_color("transparent_background_color1=?"),
			Some("21;transparent_background_color1=rgb:00/ff/00@0.5000".to_owned())
		);
		// Without `@` the opacity setting applies; a bad opacity is negative.
		assert!(
			palette
				.osc_color("transparent_background_color2=#000080")
				.is_none()
		);
		assert_eq!(palette.transparent_background(1), Some((rgb(0x000080), 1.0)));
		assert!(
			palette
				.osc_color("transparent_background_color3=#000080@bogus")
				.is_none()
		);
		assert_eq!(palette.transparent_background(2), Some((rgb(0x000080), 1.0)));
		palette.set_background_opacity(0.25);
		assert_eq!(palette.transparent_background(2), Some((rgb(0x000080), 0.25)));
		// Only the form without a value resets: an empty value is not a color.
		assert!(
			palette
				.osc_color("transparent_background_color2=")
				.is_none()
		);
		assert_eq!(palette.transparent_background(1), Some((rgb(0x000080), 0.25)));
		assert!(palette.osc_color("transparent_background_color1").is_none());
		assert_eq!(palette.transparent_background(0), None);
		assert!(palette.osc_color("transparent_background_color2").is_none());
		assert_eq!(palette.transparent_background(1), None);
		// A key that is not a number is an unknown key; slot 8 is accepted.
		assert_eq!(
			palette.osc_color("transparent_background_colorX=?"),
			Some("21;transparent_background_colorX=?".to_owned())
		);
		assert!(
			palette
				.osc_color("transparent_background_color8=red")
				.is_none()
		);
		// No `@` in the value, so the opacity setting (0.25 above) applies.
		assert_eq!(palette.transparent_background(7), Some((rgb(0xff0000), 0.25)));
	}

	#[test]
	fn theme_transparent_colors_are_used_until_overridden() {
		let mut theme = Theme::default();
		theme.transparent_background_colors[0] =
			Some(TransparentColor { color: rgb(0x112233), opacity: -1.0 });
		let mut palette = Palette::new(theme);
		palette.set_background_opacity(0.5);
		assert_eq!(palette.transparent_background(0), Some((rgb(0x112233), 0.5)));
		assert!(
			palette
				.osc_color("transparent_background_color1=#444444@0.75")
				.is_none()
		);
		assert_eq!(palette.transparent_background(0), Some((rgb(0x444444), 0.75)));
		assert!(palette.osc_color("transparent_background_color1").is_none());
		assert_eq!(palette.transparent_background(0), Some((rgb(0x112233), 0.5)));
	}

	#[test]
	fn color_stack_pushes_pops_and_reports() {
		let mut palette = Palette::default();
		assert_eq!(palette.stack_depth(), 0);
		assert_eq!(palette.report_colors(), "0;0#Q");
		assert!(!palette.pop_colors(0), "nothing to pop");

		assert!(palette.push_colors(0), "save the pristine colors");
		assert_eq!(palette.stack_depth(), 1);
		assert_eq!(palette.report_colors(), "0;1#Q");
		assert!(palette.osc_dynamic_color(10, "#ff0000").is_empty());
		assert!(palette.osc_color("5=#0000ff").is_none());
		assert!(palette.push_colors(0), "save the red foreground");
		assert!(palette.osc_color("5=#00ff00").is_none());
		assert_eq!(palette.report_colors(), "1;2#Q");
		assert_eq!(palette.palette(5), rgb(0x00ff00));

		assert!(palette.pop_colors(0));
		assert_eq!(palette.palette(5), rgb(0x0000ff), "restored the first override");
		assert_eq!(palette.default_fg(), rgb(0xff0000));
		assert!(palette.pop_colors(0));
		assert_eq!(palette.default_fg(), rgb(0xdddddd));
		assert_eq!(palette.palette(5), rgb(0xcb1ed1), "restored the configured palette");
		assert_eq!(palette.stack_depth(), 0);
		assert!(!palette.pop_colors(0));

		// Direct slots only work once the stack has been grown, as in kitty.
		assert!(!palette.pop_colors(3));
		assert!(palette.push_colors(3));
		assert_eq!(palette.stack_depth(), 0, "a slot push does not add to the LIFO depth");
		assert!(palette.osc_color("5=#123456").is_none());
		assert_eq!(palette.palette(5), rgb(0x123456));
		assert!(palette.pop_colors(3));
		assert_eq!(palette.palette(5), rgb(0xcb1ed1), "restored the pushed state");
	}

	#[test]
	fn color_stack_drops_the_oldest_entry_when_full() {
		let mut palette = Palette::default();
		// Fill the stack with distinguishable foreground colors.
		for step in 1..=MAX_STACK_DEPTH {
			assert!(
				palette
					.osc_dynamic_color(10, &Rgb8::new(step as u8, 0, 0).to_string())
					.is_empty()
			);
			assert!(palette.push_colors(0));
		}
		assert_eq!(palette.stack_depth(), 10);
		assert_eq!(palette.report_colors(), "9;10#Q");
		// One more push drops the oldest entry and keeps the depth at the cap.
		assert!(palette.push_colors(0));
		assert_eq!(palette.stack_depth(), 10);
		for _ in 0..MAX_STACK_DEPTH {
			assert!(palette.pop_colors(0));
		}
		assert_eq!(palette.stack_depth(), 0);
		assert!(!palette.pop_colors(0));
		// An index above the cap is ignored entirely.
		assert!(!palette.push_colors(11));
		assert_eq!(palette.stack_depth(), 0);
	}

	#[test]
	fn set_theme_drops_program_overrides_and_reset_clears_the_stack() {
		let mut palette = Palette::default();
		assert!(palette.osc_dynamic_color(10, "#ff0000").is_empty());
		assert!(palette.osc_color("5=#0000ff").is_none());
		assert!(palette.push_colors(0));
		palette.set_theme(Theme::default());
		assert_eq!(palette.default_fg(), rgb(0xdddddd), "reload drops the override");
		assert_eq!(palette.palette(5), rgb(0xcb1ed1));
		assert_eq!(palette.stack_depth(), 1, "kitty keeps the stack across a reload");
		palette.reset();
		assert_eq!(palette.stack_depth(), 0);
		assert_eq!(palette.palette(5), rgb(0xcb1ed1));
	}

	#[test]
	fn is_dark_follows_the_default_background() {
		let mut palette = Palette::default();
		assert!(palette.is_dark());
		assert!(palette.osc_dynamic_color(11, "#ffffff").is_empty());
		assert!(!palette.is_dark(), "the background can be changed by the program");
	}

	#[test]
	fn set_theme_replaces_the_configured_colors() {
		let mut base = Theme::default().palette;
		base[1] = rgb(0x040506);
		let theme = Theme { foreground: rgb(0x010203), palette: base, ..Theme::default() };
		let mut palette = Palette::default();
		assert!(palette.osc_color("1=#ffffff").is_none());
		palette.set_theme(theme);
		assert_eq!(palette.default_fg(), rgb(0x010203));
		assert_eq!(palette.palette(1), rgb(0x040506), "the new table wins over the program's change");
		assert_eq!(palette.rgb(Color::Default, Role::Foreground), rgb(0x010203));
		assert_eq!(palette.theme().palette[1], rgb(0x040506));
	}

	#[test]
	fn palette_generate_fixed_reproduces_the_default_table() {
		let mut theme = Theme::default();
		let default = theme.palette;
		theme.palette[213] = rgb(0x010203);
		theme.generate_palette(PaletteGenerate::Fixed);
		assert_eq!(theme.palette, default);
	}

	#[test]
	fn palette_generate_semantic_matches_kitty() {
		// With the default colors, `palette_generate semantic` makes entry 213
		// #d87dd7 (index 213 = 16 + 5*36 + 2*6 + 5).
		let mut theme = Theme::default();
		theme.generate_palette(PaletteGenerate::Semantic);
		assert_eq!(theme.palette[213], rgb(0xd87dd7));
		// The entries are the pure function of the base colors.
		let entries =
			generate_palette_entries(&theme.palette, theme.background, theme.foreground, true);
		assert_eq!(entries[213 - 16], rgb(0xd87dd7));
		assert_eq!(&theme.palette[16..], &entries[..]);
	}

	#[test]
	fn palette_generate_legacy_only_differs_from_semantic_on_a_light_theme() {
		// A dark theme has nothing to swap: legacy and semantic agree.
		let mut legacy = Theme::default();
		let mut semantic = Theme::default();
		legacy.generate_palette(PaletteGenerate::Legacy);
		semantic.generate_palette(PaletteGenerate::Semantic);
		assert_eq!(legacy.palette, semantic.palette);
		assert_ne!(legacy.palette, Theme::default().palette, "generation is not the fixed table");
		// A light theme (foreground darker than the background) inverts the
		// endpoints for legacy only.
		let light =
			Theme { background: rgb(0xffffff), foreground: rgb(0x000000), ..Theme::default() };
		let mut legacy = light;
		let mut semantic = light;
		legacy.generate_palette(PaletteGenerate::Legacy);
		semantic.generate_palette(PaletteGenerate::Semantic);
		assert_ne!(legacy.palette[16], semantic.palette[16]);
		// The ends of the cube are the interpolation endpoints: legacy swaps
		// them into the fixed order (dark end first), semantic keeps the
		// theme's own order.
		assert_eq!(legacy.palette[16], rgb(0x000000), "legacy starts the cube at the foreground");
		assert_eq!(legacy.palette[231], rgb(0xffffff));
		assert_eq!(semantic.palette[16], rgb(0xffffff), "semantic starts the cube at the background");
		assert_eq!(semantic.palette[231], rgb(0x000000));
	}

	#[test]
	fn dirty_flag_tracks_escape_code_changes() {
		let mut palette = Palette::default();
		assert!(!palette.take_dirty(), "a fresh palette is clean");
		assert_eq!(palette.osc_color_table(4, "1;?").len(), 1);
		assert!(!palette.take_dirty(), "a query does not change anything");
		assert!(palette.osc_color_table(4, "1;#ff0000").is_empty());
		assert!(palette.take_dirty());
		assert!(!palette.take_dirty(), "the flag clears when read");
		assert!(palette.osc_dynamic_color(11, "#ffffff").is_empty());
		assert!(palette.take_dirty());
		assert!(palette.push_colors(0));
		assert!(palette.take_dirty());
		assert!(palette.pop_colors(0));
		assert!(palette.take_dirty());
		assert!(!palette.pop_colors(0), "an empty stack pops nothing");
		assert!(!palette.take_dirty());
	}
}
