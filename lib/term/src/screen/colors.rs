//! Color escape codes on the screen: OSC palette/dynamic colors, the color
//! stack, the color-scheme reports and the renderer's color resolution.

use stencil_color::Rgb8;

use super::Screen;
use crate::{
	cell::{Attrs, Pen},
	colors::{ResolvedColors, Role, Theme},
	events::Event,
	parser::Osc,
};

impl Screen {
	/// OSC 4, 10-19, 21, 104, 110-119, 30001, 30101 (`code` already split off
	/// `osc.data`).
	///
	/// Queries reply into the screen's reply buffer, framed with the
	/// terminator the query used (BEL stays BEL, ST stays ST). A change raises
	/// [`Event::ColorsChanged`] and, if the effective color scheme flipped,
	/// notifies the program when mode 2031 is on.
	pub(super) fn osc_colors(&mut self, code: u32, osc: &Osc<'_>) {
		let spec = osc_payload(osc);
		let dark = self.palette.is_dark();
		let replies = match code {
			4 | 104 => self.palette.osc_color_table(code, &spec),
			10..=19 | 110..=119 => self.palette.osc_dynamic_color(code, &spec),
			21 => self.palette.osc_color(&spec).into_iter().collect(),
			30001 => {
				self.palette.push_colors(0);
				Vec::new()
			},
			30101 => {
				self.palette.pop_colors(0);
				Vec::new()
			},
			_ => Vec::new(),
		};
		for reply in &replies {
			self.write_osc_reply(reply, osc.bell);
		}
		self.colors_changed(dark);
	}

	/// Frames one OSC reply payload (`OSC 4` … content, without the code) with
	/// the same terminator the query used.
	fn write_osc_reply(&mut self, payload: &str, bell: bool) {
		self.replies.extend_from_slice(b"\x1b]");
		self.replies.extend_from_slice(payload.as_bytes());
		if bell {
			self.replies.push(b'\x07');
		} else {
			self.replies.extend_from_slice(b"\x1b\\");
		}
	}

	/// Takes the palette's dirty flag and, if anything changed, raises
	/// [`Event::ColorsChanged`] and reports a flipped color scheme to the
	/// program (mode 2031). `dark` is the scheme before the change.
	fn colors_changed(&mut self, dark: bool) {
		if !self.palette.take_dirty() {
			return;
		}
		if self.palette.is_dark() != dark {
			self.notify_color_scheme();
		}
		self.prompt_bar_theme();
		self.events.push(Event::ColorsChanged);
	}

	/// XTPUSHCOLORS (`CSI [n] # P`).
	pub(super) fn push_colors(&mut self, index: u32) {
		let dark = self.palette.is_dark();
		self.palette.push_colors(index);
		self.colors_changed(dark);
	}

	/// XTPOPCOLORS (`CSI [n] # Q`).
	pub(super) fn pop_colors(&mut self, index: u32) {
		let dark = self.palette.is_dark();
		self.palette.pop_colors(index);
		self.colors_changed(dark);
	}

	/// XTREPORTCOLORS (`CSI # R`).
	pub(super) fn report_colors(&mut self) {
		let reply = format!("\x1b[{}", self.palette.report_colors());
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// DSR `CSI ? 996 n`: reports the color scheme.
	pub(super) fn report_color_scheme(&mut self) {
		let reply = format!("\x1b[?997;{}n", self.scheme_number());
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// Whether the effective colors are dark (the default background's
	/// luminance).
	#[must_use]
	pub fn is_dark(&self) -> bool {
		self.palette.is_dark()
	}

	/// Queues a color-scheme report (`CSI ? 997 ; 1|2 n`) if the program asked
	/// for one (mode 2031). The embedder calls this when the *user's* color
	/// scheme preference changed without a background color change, e.g. a
	/// configuration reload that kept the same colors.
	pub fn notify_color_scheme_changed(&mut self) {
		self.notify_color_scheme();
	}

	/// `1` for a dark scheme, `2` for a light one.
	fn scheme_number(&self) -> u8 {
		if self.palette.is_dark() { 1 } else { 2 }
	}

	/// Queues the mode-2031 notification when the mode is on.
	fn notify_color_scheme(&mut self) {
		if !self.color_scheme_reports() {
			return;
		}
		let reply = format!("\x1b[?997;{}n", self.scheme_number());
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// Replace the configured colors (a configuration reload) and drop every
	/// program override, keeping the color stack.
	///
	/// Raises [`Event::ColorsChanged`] and notifies the program (mode 2031) if
	/// the effective scheme flipped.
	pub fn set_theme(&mut self, theme: Theme) {
		let dark = self.palette.is_dark();
		self.palette.set_theme(theme);
		self.config.theme = theme;
		self.colors_changed(dark);
	}

	/// Apply the active viewer's theme without erasing program color overrides.
	///
	/// Subscribers (mode 2031) re-query when the effective foreground or
	/// background changes, even when both viewers use the same color scheme.
	pub fn rebase_theme(&mut self, theme: Theme) {
		if self.palette.theme() == &theme {
			return;
		}
		let dark = self.palette.is_dark();
		let colors = (self.palette.default_fg(), self.palette.default_bg());
		self.palette.rebase_theme(theme);
		self.config.theme = theme;
		if self.palette.is_dark() == dark
			&& colors != (self.palette.default_fg(), self.palette.default_bg())
		{
			self.notify_color_scheme();
		}
		self.colors_changed(dark);
	}

	/// Resolve a cell's pen to concrete colors for the renderer.
	///
	/// Applies, in kitty's order: the theme's defaults (via `Palette::rgb`),
	/// SGR 7 INVERSE and DECSCNM (`?5`), hidden text (SGR 8 draws the
	/// background), and the selection colors. DIM and bold are left to the
	/// renderer (kitty dims through an alpha and uses a bold font).
	///
	/// The selection follows kitty: an unset (dynamic) selection foreground is
	/// the cell background when the selection background is dynamic too, and
	/// the cell foreground otherwise; an unset selection background is the cell
	/// foreground (a plain swap when both are dynamic). A selected cell's
	/// underline takes the selection foreground.
	#[must_use]
	pub fn resolve(&self, pen: &Pen, selected: bool) -> ResolvedColors {
		let mut fg = self.palette.rgb(pen.fg, Role::Foreground);
		let mut bg = self.palette.rgb(pen.bg, Role::Background);
		if pen.attrs.contains(Attrs::INVERSE) != self.reverse_video() {
			std::mem::swap(&mut fg, &mut bg);
		}
		let mut underline = self.palette.underline(pen.underline_color, fg);
		if selected {
			let (selection_fg, selection_bg) =
				(self.palette.selection_foreground(), self.palette.selection_background());
			underline = selection_fg.unwrap_or_else(|| if selection_bg.is_some() { fg } else { bg });
			bg = selection_bg.unwrap_or(fg);
			fg = underline;
		}
		if pen.attrs.contains(Attrs::HIDDEN) {
			fg = bg;
		}
		ResolvedColors { fg, bg, underline }
	}

	/// The colors of the block cursor drawn over `pen`, as
	/// `(cursor, cursor_text)`.
	///
	/// With a configured cursor color the text under the cursor is
	/// `cursor_text_color` or, when that is dynamic, the cell background. With
	/// a dynamic cursor color (the default is not: kitty's default cursor is
	/// `#cccccc`) the cursor is the cell's foreground and its text the cell's
	/// background, falling back to the default background/foreground pair when
	/// the cell draws foreground and background in the same color.
	///
	/// The cell colors go through the same inverse/DECSCNM swap as
	/// [`Screen::resolve`] (kitty's cursor path reads the cell colors without
	/// DECSCNM, which would leave the cursor unswapped on a reversed screen).
	#[must_use]
	pub fn cursor_colors(&self, pen: &Pen) -> (Rgb8, Rgb8) {
		let (cell_fg, cell_bg) = {
			let mut fg = self.palette.rgb(pen.fg, Role::Foreground);
			let mut bg = self.palette.rgb(pen.bg, Role::Background);
			if pen.attrs.contains(Attrs::INVERSE) != self.reverse_video() {
				std::mem::swap(&mut fg, &mut bg);
			}
			(fg, bg)
		};
		match self.palette.cursor() {
			Some(cursor) => (cursor, self.palette.cursor_text().unwrap_or(cell_bg)),
			None if cell_fg == cell_bg => (self.palette.default_bg(), self.palette.default_fg()),
			None => (cell_bg, cell_fg),
		}
	}
}

/// The payload of an OSC sequence, after the first `;` (the code separator);
/// lossily decoded, as the color protocols echo it back.
fn osc_payload<'a>(osc: &Osc<'a>) -> std::borrow::Cow<'a, str> {
	let payload = match osc.data.iter().position(|&byte| byte == b';') {
		Some(index) => &osc.data[index + 1..],
		None => &[][..],
	};
	String::from_utf8_lossy(payload)
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgb8;

	use super::Screen;
	use crate::{
		cell::{Attrs, Color, Pen},
		events::Event,
	};

	/// Feed `bytes` and return the replies they produced.
	fn feed(screen: &mut Screen, bytes: &str) -> Vec<u8> {
		screen.feed(bytes.as_bytes());
		std::mem::take(&mut screen.replies)
	}

	const DEFAULT_FG: Rgb8 = Rgb8::new(0xdd, 0xdd, 0xdd);
	const DEFAULT_BG: Rgb8 = Rgb8::BLACK;

	#[test]
	fn osc4_sets_and_queries_palette_entries() {
		let mut screen = Screen::new(4, 2);
		assert!(feed(&mut screen, "\x1b]4;1;rgb:00/ff/00\x07").is_empty(), "a set produces no reply");
		assert_eq!(screen.palette().palette(1), Rgb8::new(0x00, 0xff, 0x00));
		// A query answers with the live value, framed with the query's own
		// terminator.
		assert_eq!(feed(&mut screen, "\x1b]4;1;?\x07"), b"\x1b]4;1;rgb:0000/ffff/0000\x07");
		assert_eq!(feed(&mut screen, "\x1b]4;1;?\x1b\\"), b"\x1b]4;1;rgb:0000/ffff/0000\x1b\\");
		// One reply per queried entry, in query order.
		assert_eq!(
			feed(&mut screen, "\x1b]4;1;?;2;?\x07"),
			b"\x1b]4;1;rgb:0000/ffff/0000\x07\x1b]4;2;rgb:1919/cbcb/0000\x07"
		);
	}

	#[test]
	fn osc104_resets_the_palette() {
		let mut screen = Screen::new(4, 2);
		feed(&mut screen, "\x1b]4;1;rgb:00/ff/00\x07");
		assert!(feed(&mut screen, "\x1b]104;1\x07").is_empty());
		assert_eq!(screen.palette().palette(1), Rgb8::new(0xcc, 0x04, 0x03));
		feed(&mut screen, "\x1b]4;200;rgb:01/02/03\x07");
		feed(&mut screen, "\x1b]104\x07");
		assert_eq!(
			screen.palette().palette(200),
			Rgb8::new(0xff, 0x00, 0xd7),
			"the fixed cube entry"
		);
	}

	#[test]
	fn osc10_and_osc11_query_and_set_dynamic_colors() {
		let mut screen = Screen::new(4, 2);
		assert_eq!(feed(&mut screen, "\x1b]10;?\x07"), b"\x1b]10;rgb:dddd/dddd/dddd\x07");
		assert_eq!(feed(&mut screen, "\x1b]11;?\x07"), b"\x1b]11;rgb:0000/0000/0000\x07");
		feed(&mut screen, "\x1b]11;rgb:ff/ff/ff\x07");
		assert_eq!(feed(&mut screen, "\x1b]11;?\x07"), b"\x1b]11;rgb:ffff/ffff/ffff\x07");
		// 110 is the reset form: it drops the program's override.
		feed(&mut screen, "\x1b]110\x07");
		assert_eq!(feed(&mut screen, "\x1b]10;?\x07"), b"\x1b]10;rgb:dddd/dddd/dddd\x07");
	}

	#[test]
	fn osc21_queries_and_sets_colors_by_name() {
		let mut screen = Screen::new(4, 2);
		assert_eq!(
			feed(&mut screen, "\x1b]21;background=?\x07"),
			b"\x1b]21;background=rgb:00/00/00\x07"
		);
		assert_eq!(
			feed(&mut screen, "\x1b]21;213=?\x07"),
			b"\x1b]21;213=rgb:ff/87/ff\x07",
			"palette entries are answered with 8-bit channels"
		);
		feed(&mut screen, "\x1b]21;background=#ffffff\x07");
		assert_eq!(
			feed(&mut screen, "\x1b]21;background=?\x07"),
			b"\x1b]21;background=rgb:ff/ff/ff\x07"
		);
		// A bare key with `=` makes the color dynamic; a bare key without
		// `=` resets it to the configured value.
		feed(&mut screen, "\x1b]21;selection_background=\x07");
		assert!(screen.palette().selection_background().is_none());
		feed(&mut screen, "\x1b]21;selection_background\x07");
		assert_eq!(screen.palette().selection_background(), Some(Rgb8::new(0xff, 0xfa, 0xcd)));
	}

	#[test]
	fn color_stack_round_trips() {
		let mut screen = Screen::new(4, 2);
		assert!(feed(&mut screen, "\x1b[#P").is_empty());
		feed(&mut screen, "\x1b]4;1;rgb:00/ff/00\x07");
		assert_eq!(feed(&mut screen, "\x1b[#R"), b"\x1b[0;1#Q");
		assert_eq!(feed(&mut screen, "\x1b[#Q"), b"");
		assert_eq!(screen.palette().palette(1), Rgb8::new(0xcc, 0x04, 0x03));
		// The report names the top slot and the depth.
		assert!(feed(&mut screen, "\x1b[#P\x1b[#P").is_empty());
		assert_eq!(feed(&mut screen, "\x1b[#R"), b"\x1b[1;2#Q");
		assert_eq!(feed(&mut screen, "\x1b[#Q"), b"");
		assert_eq!(feed(&mut screen, "\x1b[#R"), b"\x1b[0;1#Q");
		assert_eq!(feed(&mut screen, "\x1b[#Q"), b"");
		// An indexed push writes a slot without touching the LIFO depth.
		assert!(feed(&mut screen, "\x1b[2#P").is_empty());
		assert_eq!(feed(&mut screen, "\x1b[#R"), b"\x1b[0;0#Q");
	}

	#[test]
	fn dsr_996_reports_the_color_scheme() {
		let mut screen = Screen::new(4, 2);
		assert_eq!(feed(&mut screen, "\x1b[?996n"), b"\x1b[?997;1n", "black is dark");
		feed(&mut screen, "\x1b]11;rgb:ff/ff/ff\x07");
		assert_eq!(feed(&mut screen, "\x1b[?996n"), b"\x1b[?997;2n", "white is light");
	}

	#[test]
	fn mode_2031_notifies_when_the_scheme_flips() {
		let mut screen = Screen::new(4, 2);
		// Without the mode nothing is reported.
		feed(&mut screen, "\x1b]11;rgb:ff/ff/ff\x07");
		assert!(feed(&mut screen, "\x1b]11;rgb:00/00/00\x07").is_empty());
		feed(&mut screen, "\x1b[?2031h");
		// A background change that flips the scheme is announced.
		assert_eq!(feed(&mut screen, "\x1b]11;rgb:ff/ff/ff\x07"), b"\x1b[?997;2n");
		assert_eq!(feed(&mut screen, "\x1b]11;rgb:00/00/00\x07"), b"\x1b[?997;1n");
		// One that keeps the scheme dark is not.
		assert!(feed(&mut screen, "\x1b]11;rgb:10/10/10\x07").is_empty());
		// The embedder can announce a preference change without a color change.
		screen.notify_color_scheme_changed();
		assert_eq!(std::mem::take(&mut screen.replies), b"\x1b[?997;1n");
		feed(&mut screen, "\x1b[?2031l");
		screen.notify_color_scheme_changed();
		assert!(screen.replies.is_empty(), "the mode is off again");
	}

	#[test]
	fn rebase_theme_keeps_program_colors_and_reports_changed_defaults() {
		let mut screen = Screen::new(4, 2);
		let mut dark = *screen.palette().theme();
		let original = dark.palette[1];
		// Explicitly pin red to its original default and change the foreground.
		let set = format!("\x1b]4;1;{original}\x07\x1b]10;#123456\x07\x1b[#P");
		feed(&mut screen, &set);
		feed(&mut screen, "\x1b[?2031h");
		dark.palette[1] = Rgb8::new(1, 2, 3);
		dark.palette[2] = Rgb8::new(4, 5, 6);
		dark.background = Rgb8::new(0x15, 0x18, 0x20);
		screen.rebase_theme(dark);
		assert_eq!(
			feed(&mut screen, "\x1b]10;?\x07\x1b]11;?\x07").as_slice(),
			b"\x1b[?997;1n\x1b]10;rgb:1212/3434/5656\x07\x1b]11;rgb:1515/1818/2020\x07",
		);
		assert_eq!(screen.palette().palette(1), original);
		assert_eq!(screen.palette().palette(2), dark.palette[2]);
		feed(&mut screen, "\x1b]104;1\x07");
		assert_eq!(screen.palette().palette(1), dark.palette[1]);
		feed(&mut screen, "\x1b[#Q");
		assert_eq!(screen.palette().palette(1), original);
		assert_eq!(screen.palette().palette(2), dark.palette[2]);
	}

	#[test]
	fn a_color_change_raises_the_colors_changed_event() {
		let mut screen = Screen::new(4, 2);
		assert!(screen.take_events().is_empty());
		feed(&mut screen, "\x1b]4;1;?\x07");
		assert!(screen.take_events().is_empty(), "a query changes nothing");
		feed(&mut screen, "\x1b]4;1;rgb:00/ff/00\x07");
		assert_eq!(screen.take_events(), vec![Event::ColorsChanged]);
		feed(&mut screen, "\x1b[#P\x1b[#Q");
		assert_eq!(screen.take_events(), vec![Event::ColorsChanged, Event::ColorsChanged]);
		let mut theme = *screen.palette().theme();
		theme.foreground = Rgb8::new(1, 2, 3);
		screen.set_theme(theme);
		assert_eq!(screen.take_events(), vec![Event::ColorsChanged]);
	}

	#[test]
	fn resolve_applies_inverse_reverse_video_and_hidden() {
		let mut screen = Screen::new(4, 2);
		let pen = Pen { fg: Color::Indexed(1), bg: Color::Rgb(Rgb8::new(1, 2, 3)), ..Pen::default() };
		let colors = screen.resolve(&pen, false);
		assert_eq!(colors.fg, Rgb8::new(0xcc, 0x04, 0x03));
		assert_eq!(colors.bg, Rgb8::new(1, 2, 3));
		assert_eq!(colors.underline, colors.fg, "an unset underline follows the text");
		// SGR 7 swaps the cell's own colors.
		let inverse = Pen { attrs: Attrs::INVERSE, ..Pen::default() };
		let colors = screen.resolve(&inverse, false);
		assert_eq!(colors.fg, DEFAULT_BG);
		assert_eq!(colors.bg, DEFAULT_FG);
		// DECSCNM swaps every cell; together with SGR 7 it cancels out.
		feed(&mut screen, "\x1b[?5h");
		let colors = screen.resolve(&Pen::default(), false);
		assert_eq!(colors.fg, DEFAULT_BG);
		assert_eq!(colors.bg, DEFAULT_FG);
		let colors = screen.resolve(&inverse, false);
		assert_eq!(colors.fg, DEFAULT_FG);
		assert_eq!(colors.bg, DEFAULT_BG);
		feed(&mut screen, "\x1b[?5l");
		// SGR 8 draws the text in the background color.
		let hidden = Pen { attrs: Attrs::HIDDEN, ..Pen::default() };
		assert_eq!(screen.resolve(&hidden, false).fg, DEFAULT_BG);
		// An explicit underline color is used as is.
		let underlined = Pen { underline_color: Color::Indexed(2), ..Pen::default() };
		assert_eq!(screen.resolve(&underlined, false).underline, Rgb8::new(0x19, 0xcb, 0x00));
	}

	#[test]
	fn resolve_applies_the_selection_colors() {
		let mut screen = Screen::new(4, 2);
		let colors = screen.resolve(&Pen::default(), true);
		assert_eq!(colors.fg, Rgb8::BLACK, "the configured selection foreground");
		assert_eq!(colors.bg, Rgb8::new(0xff, 0xfa, 0xcd));
		assert_eq!(colors.underline, Rgb8::BLACK);
		// Dynamic selection colors: the cell colors are swapped in.
		feed(&mut screen, "\x1b]21;selection_foreground=;selection_background=\x07");
		let colors = screen.resolve(&Pen::default(), true);
		assert_eq!(colors.fg, DEFAULT_BG);
		assert_eq!(colors.bg, DEFAULT_FG);
		// Only the background dynamic: the configured foreground is restored.
		feed(&mut screen, "\x1b]21;selection_foreground\x07");
		let colors = screen.resolve(&Pen::default(), true);
		assert_eq!(colors.fg, Rgb8::BLACK);
		assert_eq!(colors.bg, DEFAULT_FG, "a dynamic selection background is the cell foreground");
	}

	#[test]
	fn cursor_colors_follow_the_cursor_settings() {
		let mut screen = Screen::new(4, 2);
		let (cursor, text) = screen.cursor_colors(&Pen::default());
		assert_eq!(cursor, Rgb8::new(0xcc, 0xcc, 0xcc));
		assert_eq!(text, Rgb8::new(0x11, 0x11, 0x11));
		// A dynamic cursor swaps the cell's colors.
		feed(&mut screen, "\x1b]21;cursor=\x07");
		let (cursor, text) = screen.cursor_colors(&Pen::default());
		assert_eq!(cursor, DEFAULT_BG);
		assert_eq!(text, DEFAULT_FG);
		// A dynamic cursor text color takes the cell background.
		feed(&mut screen, "\x1b]21;cursor=#ff0000;cursor_text=\x07");
		let (cursor, text) = screen.cursor_colors(&Pen::default());
		assert_eq!(cursor, Rgb8::new(0xff, 0x00, 0x00));
		assert_eq!(text, DEFAULT_BG);
		// A cell that paints both colors the same falls back to the defaults.
		feed(&mut screen, "\x1b]21;cursor=\x07");
		let same = Pen {
			fg: Color::Rgb(Rgb8::new(1, 2, 3)),
			bg: Color::Rgb(Rgb8::new(1, 2, 3)),
			..Pen::default()
		};
		assert_eq!(screen.cursor_colors(&same), (DEFAULT_BG, DEFAULT_FG));
	}
}
