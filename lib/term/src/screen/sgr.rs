//! SGR: select graphic rendition, applied to the pen.

use stencil_color::Rgb8;

use crate::{
	cell::{Attrs, Color, Style, Underline},
	parser::Params,
};

/// Clamps a parameter to a color channel or palette index.
fn byte(value: u32) -> u8 {
	u8::try_from(value).unwrap_or(u8::MAX)
}

/// Changes only the channel named by an SGR extended-color selector.
fn set_color(style: &mut Style, selector: u32, color: Color) {
	match selector {
		38 => style.set_fg(color),
		48 => style.set_bg(color),
		58 => style.set_underline_color(color),
		_ => unreachable!("not an SGR color selector"),
	}
}

fn rgb(r: u32, g: u32, b: u32) -> Color {
	Color::Rgb(Rgb8::new(byte(r), byte(g), byte(b)))
}

/// Parses an extended color (`38`/`48`/`58`) whose selector is `first`:
/// either colon subparameters in `first` or the following semicolon
/// parameters.
fn extended_color<'a>(first: &[u32], rest: &mut impl Iterator<Item = &'a [u32]>) -> Option<Color> {
	if first.len() > 1 {
		return match first[1..] {
			[5, index, ..] => Some(Color::Indexed(byte(index))),
			[2, _, r, g, b, ..] | [2, r, g, b] => Some(rgb(r, g, b)),
			_ => None,
		};
	}
	match rest.next()?.first()? {
		5 => Some(Color::Indexed(byte(*rest.next()?.first()?))),
		2 => {
			let mut channel = || rest.next().and_then(|p| p.first().copied()).map(byte);
			Some(Color::Rgb(Rgb8::new(channel()?, channel()?, channel()?)))
		},
		_ => None,
	}
}

/// Applies a single scalar SGR code directly to `style`.
#[inline(always)]
pub(super) const fn apply_sgr_scalar(style: &mut Style, n: u32) {
	match n {
		0 => *style = Style::DEFAULT,
		1 => style.set_attrs(Attrs::BOLD, true),
		2 => style.set_attrs(Attrs::DIM, true),
		3 => style.set_attrs(Attrs::ITALIC, true),
		4 => style.set_underline(Underline::Straight),
		5 => style.set_attrs(Attrs::BLINK, true),
		7 => style.set_attrs(Attrs::INVERSE, true),
		8 => style.set_attrs(Attrs::HIDDEN, true),
		9 => style.set_attrs(Attrs::STRIKE, true),
		21 => style.set_underline(Underline::Double),
		22 => {
			style.set_attrs(Attrs::BOLD, false);
			style.set_attrs(Attrs::DIM, false);
		},
		23 => style.set_attrs(Attrs::ITALIC, false),
		24 => style.set_underline(Underline::None),
		25 => style.set_attrs(Attrs::BLINK, false),
		27 => style.set_attrs(Attrs::INVERSE, false),
		28 => style.set_attrs(Attrs::HIDDEN, false),
		29 => style.set_attrs(Attrs::STRIKE, false),
		30..=37 => style.set_fg(Color::Indexed((n - 30) as u8)),
		39 => style.set_fg(Color::Default),
		40..=47 => style.set_bg(Color::Indexed((n - 40) as u8)),
		49 => style.set_bg(Color::Default),
		59 => style.set_underline_color(Color::Default),
		90..=97 => style.set_fg(Color::Indexed((n - 90 + 8) as u8)),
		100..=107 => style.set_bg(Color::Indexed((n - 100 + 8) as u8)),
		221 => style.set_attrs(Attrs::BOLD, false),
		222 => style.set_attrs(Attrs::DIM, false),
		_ => {},
	}
}

/// Applies SGR to the cursor's packed style.
#[inline]
pub(super) fn apply_sgr(style: &mut Style, params: &Params) {
	if let Some(values) = params.scalars() {
		if values.is_empty() {
			*style = Style::DEFAULT;
			return;
		}
		// Fast slice loop for purely semicolon-separated SGR lists (handles
		// compound sequences like `1;38;2;r;g;b;48;2;r;g;b` and
		// `22;23;24;39;49` without slice-ref iterator wrappers).
		let mut i = 0;
		while i < values.len() {
			let n = values[i];
			if matches!(n, 38 | 48 | 58) {
				if let Some(&kind) = values.get(i + 1) {
					match kind {
						5 => {
							if let Some(&idx) = values.get(i + 2) {
								set_color(style, n, Color::Indexed(byte(idx)));
								i += 3;
								continue;
							}
							return;
						},
						2 => {
							if i + 4 < values.len() {
								set_color(style, n, rgb(values[i + 2], values[i + 3], values[i + 4]));
								i += 5;
								continue;
							}
							return;
						},
						_ => {
							i += 2;
							continue;
						},
					}
				}
				return;
			}
			apply_sgr_scalar(style, n);
			i += 1;
		}
	} else {
		apply_sgr_groups(style, params.iter());
	}
}

/// Applies SGR parameter groups (each `;`-separated group with its `:`
/// sub-parameters) directly to the packed style; an empty list resets it.
pub(super) fn apply_sgr_groups<'a>(
	style: &mut Style,
	mut groups: impl ExactSizeIterator<Item = &'a [u32]>,
) {
	if groups.len() == 0 {
		*style = Style::DEFAULT;
		return;
	}
	while let Some(param) = groups.next() {
		match param[0] {
			0 => *style = Style::DEFAULT,
			1 => style.set_attrs(Attrs::BOLD, true),
			2 => style.set_attrs(Attrs::DIM, true),
			3 => style.set_attrs(Attrs::ITALIC, true),
			4 => style.set_underline(match param.get(1).copied().unwrap_or(1) {
				0 => Underline::None,
				1 => Underline::Straight,
				2 => Underline::Double,
				3 => Underline::Curly,
				4 => Underline::Dotted,
				_ => Underline::Dashed,
			}),
			5 => style.set_attrs(Attrs::BLINK, true),
			7 => style.set_attrs(Attrs::INVERSE, true),
			8 => style.set_attrs(Attrs::HIDDEN, true),
			9 => style.set_attrs(Attrs::STRIKE, true),
			21 => style.set_underline(Underline::Double),
			22 => {
				style.set_attrs(Attrs::BOLD, false);
				style.set_attrs(Attrs::DIM, false);
			},
			23 => style.set_attrs(Attrs::ITALIC, false),
			24 => style.set_underline(Underline::None),
			25 => style.set_attrs(Attrs::BLINK, false),
			27 => style.set_attrs(Attrs::INVERSE, false),
			28 => style.set_attrs(Attrs::HIDDEN, false),
			29 => style.set_attrs(Attrs::STRIKE, false),
			n @ 30..=37 => style.set_fg(Color::Indexed((n - 30) as u8)),
			selector @ (38 | 48 | 58) => {
				if let Some(color) = extended_color(param, &mut groups) {
					set_color(style, selector, color);
				}
			},
			39 => style.set_fg(Color::Default),
			n @ 40..=47 => style.set_bg(Color::Indexed((n - 40) as u8)),
			49 => style.set_bg(Color::Default),
			59 => style.set_underline_color(Color::Default),
			n @ 90..=97 => style.set_fg(Color::Indexed((n - 90 + 8) as u8)),
			n @ 100..=107 => style.set_bg(Color::Indexed((n - 100 + 8) as u8)),
			221 => style.set_attrs(Attrs::BOLD, false),
			222 => style.set_attrs(Attrs::DIM, false),
			_ => {},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{cell::Pen, screen::Screen};

	#[test]
	fn grouped_colors_preserve_packed_attributes() {
		let mut s = Screen::new(10, 2);
		s.feed(b"\x1b[1;2;3;5;7;8;9;4:3;38:5:300;48;2;1;256;3;58:2::4:5:6m");
		let mut pen = Pen {
			attrs:           Attrs::from_bits(0x7f),
			underline:       Underline::Curly,
			fg:              Color::Indexed(255),
			bg:              Color::Rgb(Rgb8::new(1, 255, 3)),
			underline_color: Color::Rgb(Rgb8::new(4, 5, 6)),
		};
		assert_eq!(s.cursor.style.pen(), pen);

		// Truncated and unknown color forms leave the color alone. A
		// semicolon selector consumes its group, but not the next SGR code.
		s.feed(b"\x1b[48;2;1m\x1b[58:2:1m\x1b[38;99;22m");
		pen.attrs.remove(Attrs::BOLD);
		pen.attrs.remove(Attrs::DIM);
		assert_eq!(s.cursor.style.pen(), pen);

		s.feed(b"\x1b[38:2:7:8:9;48:5:10;4:999;59m");
		pen.fg = Color::Rgb(Rgb8::new(7, 8, 9));
		pen.bg = Color::Indexed(10);
		pen.underline = Underline::Dashed;
		pen.underline_color = Color::Default;
		assert_eq!(s.cursor.style.pen(), pen);

		s.feed(b"\x1b[23;24;25;27;28;29;39;49m");
		assert_eq!(s.cursor.style, Style::DEFAULT);
		s.feed(b"\x1b[91;107;21m");
		assert_eq!(s.cursor.style.pen(), Pen {
			fg: Color::Indexed(9),
			bg: Color::Indexed(15),
			underline: Underline::Double,
			..Pen::default()
		});
		s.feed(b"\x1b[m");
		assert_eq!(s.cursor.style, Style::DEFAULT);
	}
}
