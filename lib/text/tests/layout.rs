//! Layout, shaping, fallback and raster checks against the app's fonts.

use std::path::Path;

use stencil_color::Rgb8;
use stencil_css::{Property, parse_value, values::Ligatures};
use stencil_math::{Affine2, Rect, Vec2};
use stencil_path::{PathBuilder, Seg};
use stencil_text::{
	Align, BoxAlign, Direction, EllipsisAt, Family, Fit, FitLines, FitMode, FontSmoothing,
	FontSystem, GlyphMask, InlineItem, Kerning, LineHeight, OverEdge, OverflowWrap, Paragraph,
	ParagraphStyle, PlacedGlyph, TextBoxTrim, TextSnap, TextStyle, TextTransform, UnderEdge,
	WhiteSpace, Wrap, layout, layout_shaped, relayout_shaped, shape,
};

const FONTS: &str = "tests/fixtures";

const LOREM: &str = "Agents draft documents, diagrams and reviews on a shared canvas while you \
                     steer them with comments, approvals and quick edits from the sidebar.";

fn fonts() -> FontSystem {
	let mut fonts = FontSystem::new();
	let dir = Path::new(FONTS);
	fonts
		.add_face("Geist", &dir.join("GeistVariable.ttf"), (100.0, 900.0), false)
		.unwrap();
	fonts
		.add_face(
			"Ioskeley Mono Term",
			&dir.join("IoskeleyMonoTerm-Regular.ttf"),
			(400.0, 400.0),
			false,
		)
		.unwrap();
	fonts
		.add_face(
			"Ioskeley Mono Term",
			&dir.join("IoskeleyMonoTerm-Medium.ttf"),
			(500.0, 600.0),
			false,
		)
		.unwrap();
	fonts
		.add_face("Excalifont", &dir.join("Excalifont-Regular.ttf"), (400.0, 400.0), false)
		.unwrap();
	fonts
}

fn sans(size: f32) -> TextStyle {
	TextStyle {
		families: vec![
			Family::Named("Geist".into()),
			Family::Named("-apple-system".into()),
			Family::SystemUi,
		],
		size,
		weight: 400.0,
		line_height: LineHeight::Number(1.5),
		..TextStyle::default()
	}
}

fn mono(size: f32) -> TextStyle {
	TextStyle {
		families: vec![Family::Named("Ioskeley Mono Term".into()), Family::Monospace],
		..sans(size)
	}
}

fn text(text: &str, style: &TextStyle) -> Vec<InlineItem> {
	vec![InlineItem::Text { text: text.into(), style: style.clone(), span: 7 }]
}

fn widest(paragraph: &Paragraph) -> f32 {
	paragraph
		.lines
		.iter()
		.map(|line| line.width)
		.fold(0.0, f32::max)
}

fn assert_outline_scales(fonts: &mut FontSystem, face: u32, glyph: u16) {
	let [small, large] = [(0.24, 100.0), (24.0, 1.0)].map(|(size, scale)| {
		let mut outline = PathBuilder::default();
		fonts.outline_glyph(face, glyph, size, Affine2::from_scale(Vec2::splat(scale)), &mut outline);
		outline.segs
	});
	assert!(!large.is_empty());
	assert_eq!(small.len(), large.len());
	let points = |segment| match segment {
		Seg::Move(p) | Seg::Line(p) => [p, Vec2::ZERO, Vec2::ZERO],
		Seg::Quad(a, b) => [a, b, Vec2::ZERO],
		Seg::Cubic(a, b, c) => [a, b, c],
		Seg::Close => [Vec2::ZERO; 3],
	};
	for (small, large) in small.into_iter().zip(large) {
		assert_eq!(std::mem::discriminant(&small), std::mem::discriminant(&large));
		for (small, large) in points(small).into_iter().zip(points(large)) {
			assert!((small - large).length() < 1e-4, "{small:?} != {large:?}");
		}
	}
}

#[test]
fn skrifa_outlines_keep_font_precision_when_magnified() {
	let mut fonts = fonts();
	let paragraph = layout(&mut fonts, &text("e", &sans(24.0)), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	assert_outline_scales(&mut fonts, run.font, run.glyphs[0].glyph);
}

#[cfg(all(coretext, target_os = "macos"))]
#[test]
fn installed_chinese_fallback_streams_glyph_outlines() {
	let mut fonts = fonts();
	let default = TextStyle { size: 32.0, ..TextStyle::default() };
	let pingfang =
		TextStyle { families: vec![Family::Named("PingFang SC".into())], ..default.clone() };
	for (style, family) in [(&default, None), (&pingfang, Some("PingFang"))] {
		// The default CJK fallback follows the locale. Also exercise PingFang
		// explicitly when it is installed so the test covers hvgl on recent
		// macOS.
		if let Some(family) = family
			&& !fonts
				.resolved_family(style)
				.is_some_and(|name| name.starts_with(family))
		{
			continue;
		}
		if fonts.face_for_char(style, '中').is_none() {
			continue;
		}
		let paragraph = layout(&mut fonts, &text("中", style), None, &ParagraphStyle::default());
		let run = &paragraph.lines[0].runs[0];
		let glyph = &run.glyphs[0];
		assert_ne!(glyph.glyph, 0);
		let mut outline = PathBuilder::default();
		fonts.outline_glyph(run.font, glyph.glyph, run.size, Affine2::IDENTITY, &mut outline);
		let [min, max] = outline.bounds().expect("scalable Chinese glyph outline");
		assert!(min.x < max.x && min.y < 0.0 && min.y < max.y, "{min:?}..{max:?}");
		assert!(min.y >= -run.size && max.y <= run.size, "{min:?}..{max:?}");

		let origin = Affine2::from_translation(Vec2::new(glyph.x, glyph.y));
		outline.transform(&origin);
		let mut whole_run = PathBuilder::default();
		fonts.append_glyph_outlines(run, Affine2::IDENTITY, &mut whole_run);
		assert_eq!(whole_run.segs, outline.segs);
		assert_outline_scales(&mut fonts, run.font, glyph.glyph);
	}
}

#[cfg(all(coretext, target_os = "macos"))]
#[test]
fn latin_outline_matches_font_data() {
	use skrifa::{
		FontRef, GlyphId, MetadataProvider,
		instance::{LocationRef, Size},
	};

	let mut fonts = fonts();
	let style = mono(32.0);
	let paragraph = layout(&mut fonts, &text("H", &style), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	let glyph = run.glyphs[0].glyph;
	let (_, face) = fonts.face_for_char(&style, 'H').unwrap();
	let em = face.upem;
	let font = FontRef::from_index(&face.data, face.index).unwrap();
	let expected = font
		.glyph_metrics(Size::unscaled(), LocationRef::default())
		.bounds(GlyphId::from(glyph))
		.unwrap();
	let mut outline = PathBuilder::default();
	fonts.outline_glyph(run.font, glyph, em, Affine2::IDENTITY, &mut outline);
	let [min, max] = outline.bounds().expect("Latin outline");
	assert!(
		(min - Vec2::new(expected.x_min, -expected.y_max))
			.abs()
			.max_element()
			< 0.01
	);
	assert!(
		(max - Vec2::new(expected.x_max, -expected.y_min))
			.abs()
			.max_element()
			< 0.01
	);
}

#[test]
fn canvas_width_matches_geist_advances() {
	let mut fonts = fonts();
	let paragraph =
		layout(&mut fonts, &text("Canvas", &sans(14.0)), None, &ParagraphStyle::default());
	assert_eq!(paragraph.lines.len(), 1);
	let width = paragraph.lines[0].width;
	assert!((40.0..56.0).contains(&width), "width {width}");
	assert!(paragraph.max_content >= width && paragraph.max_content - width < 1.0 / 64.0);
	let metrics = fonts.metrics(&sans(14.0));
	assert_eq!(metrics.ascent, metrics.ascent.round());
	assert_eq!(paragraph.lines[0].height, 21.0);
}

#[test]
fn long_paragraph_wraps_within_width() {
	let mut fonts = fonts();
	let paragraph =
		layout(&mut fonts, &text(LOREM, &sans(14.0)), Some(200.0), &ParagraphStyle::default());
	assert!(paragraph.lines.len() >= 3, "{} lines", paragraph.lines.len());
	for line in &paragraph.lines {
		assert!(line.width <= 200.0, "line width {}", line.width);
		let right = line
			.runs
			.iter()
			.map(|run| run.x + run.width)
			.fold(0.0, f32::max);
		assert!(right <= 200.0 + 1e-3, "run edge {right}");
	}
	for [a, b] in paragraph.lines.array_windows() {
		assert_eq!(b.y, a.y + a.height);
	}
	assert!(paragraph.min_content < 200.0 && paragraph.min_content > 0.0);
}

#[test]
fn ellipsis_truncates_to_fit() {
	let mut fonts = fonts();
	let para = ParagraphStyle {
		white_space: WhiteSpace::NoWrap,
		ellipsis: true,
		..ParagraphStyle::default()
	};
	let paragraph = layout(&mut fonts, &text(LOREM, &sans(14.0)), Some(120.0), &para);
	assert_eq!(paragraph.lines.len(), 1);
	let line = &paragraph.lines[0];
	assert!(line.width <= 120.0 + 1e-3, "width {}", line.width);
	let last = line.runs.last().unwrap();
	assert!(last.text_range.is_empty() && !last.glyphs.is_empty(), "ellipsis run missing");
	assert!(last.x + last.width <= 120.0 + 1e-3);
}

/// The text a line of `items[0]` shows, the ellipsis as `…`, in visual
/// order.
fn shown(source: &str, paragraph: &Paragraph) -> String {
	let line = &paragraph.lines[0];
	let mut runs: Vec<_> = line.runs.iter().collect();
	runs.sort_by(|a, b| a.x.total_cmp(&b.x));
	runs
		.iter()
		.map(|run| {
			if run.text_range.is_empty() {
				"\u{2026}"
			} else {
				&source[run.text_range.clone()]
			}
		})
		.collect()
}

/// `text` one line long, cut at `at` to fit `width`.
fn cut(fonts: &mut FontSystem, text_: &str, width: f32, at: EllipsisAt) -> Paragraph {
	let para = ParagraphStyle {
		white_space: WhiteSpace::NoWrap,
		ellipsis: true,
		ellipsis_at: at,
		..ParagraphStyle::default()
	};
	layout(fonts, &text(text_, &sans(14.0)), Some(width), &para)
}

#[test]
fn middle_ellipsis_keeps_both_ends_within_the_width() {
	let mut fonts = fonts();
	let name = "quarterly-report-final-draft-reviewed-v12.pdf";
	let paragraph = cut(&mut fonts, name, 160.0, EllipsisAt::Middle);
	assert_eq!(paragraph.lines.len(), 1);
	let line = &paragraph.lines[0];
	assert!(line.width <= 160.0 + 1e-3, "width {}", line.width);
	let seen = shown(name, &paragraph);
	let (head, tail) = seen
		.split_once('\u{2026}')
		.expect("an ellipsis in the middle");
	assert!(name.starts_with(head) && !head.is_empty(), "{seen}");
	assert!(
		name.ends_with(tail)
			&& std::path::Path::new(tail)
				.extension()
				.is_some_and(|e| e.eq_ignore_ascii_case("pdf")),
		"{seen}"
	);
	// Runs do not overlap and stay in order: the tail follows the ellipsis.
	let mut runs: Vec<_> = line.runs.iter().collect();
	runs.sort_by(|a, b| a.x.total_cmp(&b.x));
	for [a, b] in runs.array_windows() {
		assert!(a.x + a.width <= b.x + 1e-3, "{} + {} > {}", a.x, a.width, b.x);
	}
	// Caret stops skip what was cut and sit where the glyphs are.
	let tail_run = runs.last().unwrap();
	assert!((tail_run.glyphs[0].x - tail_run.x).abs() < 1e-3);
	// Text that fits is left whole.
	let whole = cut(&mut fonts, "notes.md", 160.0, EllipsisAt::Middle);
	assert_eq!(shown("notes.md", &whole), "notes.md");
}

#[test]
fn path_ellipsis_cuts_whole_segments_and_keeps_the_leaf() {
	let mut fonts = fonts();
	let path = "/Users/can/Projects/stencil/crates/tern/src/view/routes/users.ts";
	let paragraph = cut(&mut fonts, path, 200.0, EllipsisAt::Path);
	let line = &paragraph.lines[0];
	assert!(line.width <= 200.0 + 1e-3, "width {}", line.width);
	let seen = shown(path, &paragraph);
	let (head, tail) = seen.split_once('\u{2026}').expect("an ellipsis");
	assert!(tail.ends_with("/users.ts"), "the leaf stays whole: {seen}");
	assert!(tail.starts_with('/'), "the tail starts at a separator: {seen}");
	assert!(head.is_empty() || head.ends_with('/'), "the head ends after one: {seen}");
	assert!(path.starts_with(head) && path.ends_with(tail), "{seen}");
	// Windows separators cut the same way.
	let windows = r"C:\Users\can\Projects\stencil\crates\tern\src\view\users.ts";
	let shown_windows = shown(windows, &cut(&mut fonts, windows, 160.0, EllipsisAt::Path));
	assert!(shown_windows.ends_with(r"\users.ts"), "{shown_windows}");
	// A leaf too wide for the line cuts in the middle of it instead.
	let long = "src/an-extraordinarily-long-generated-file-name-from-a-build-step.rs";
	let shown_long = shown(long, &cut(&mut fonts, long, 120.0, EllipsisAt::Path));
	assert!(
		shown_long.contains('\u{2026}')
			&& std::path::Path::new(&shown_long)
				.extension()
				.is_some_and(|e| e.eq_ignore_ascii_case("rs")),
		"{shown_long}"
	);
	// The end cut is still the default.
	let end = cut(&mut fonts, path, 200.0, EllipsisAt::End);
	assert!(shown(path, &end).ends_with('\u{2026}'));
}

/// Under every `overflow-wrap` and wrapping `white-space`, min-content
/// never exceeds max-content, max-content lays out without a soft wrap,
/// and at min-content no line overflows unless a word may not break.
#[test]
fn intrinsic_widths_keep_min_content_within_max_content_under_any_overflow_wrap() {
	let mut fonts = fonts();
	let texts = [
		LOREM,
		"see folded_work_blocks_mount_as_stubs",
		"ab\tcdefgh\tij   klm",
		"\tlead\ttab",
		"two\nlines of text",
		"  spaced   out  ",
		"x",
	];
	for style in [sans(13.0), mono(13.0)] {
		for overflow_wrap in [OverflowWrap::Normal, OverflowWrap::BreakWord, OverflowWrap::Anywhere] {
			for white_space in [WhiteSpace::Normal, WhiteSpace::PreWrap] {
				let para = ParagraphStyle { overflow_wrap, white_space, ..ParagraphStyle::default() };
				for source in texts {
					let items = text(source, &style);
					let free = layout(&mut fonts, &items, None, &para);
					let (min, max) = (free.min_content, free.max_content);
					let case = format!("{overflow_wrap:?} {white_space:?} {source:?}");
					assert!(min <= max, "{case}: min-content {min} > max-content {max}");
					let at_max = layout(&mut fonts, &items, Some(max), &para);
					assert_eq!(at_max.lines.len(), free.lines.len(), "{case}: max-content wrapped");
					if overflow_wrap != OverflowWrap::Normal || white_space == WhiteSpace::Normal {
						let at_min = layout(&mut fonts, &items, Some(min), &para);
						assert!(
							widest(&at_min) <= min + 0.01,
							"{case}: a line {} overflows min-content {min}",
							widest(&at_min)
						);
					}
				}
			}
		}
	}
}

#[test]
fn break_word_keeps_min_content_whole_but_breaks_a_word_too_long_for_its_line() {
	let mut fonts = fonts();
	let style = mono(13.0);
	let identifier = "folded_work_blocks_mount_as_stubs";
	let word = layout(&mut fonts, &text(identifier, &style), None, &ParagraphStyle::default()).width;
	let items = text(&format!("see {identifier}"), &style);
	let break_word =
		ParagraphStyle { overflow_wrap: OverflowWrap::BreakWord, ..ParagraphStyle::default() };
	let min = layout(&mut fonts, &items, Some(0.0), &break_word).min_content;
	assert!(min >= word - 0.5, "min-content keeps the identifier whole: {min} < {word}");
	let narrow = layout(&mut fonts, &items, Some(word * 0.5), &break_word);
	assert!(widest(&narrow) <= word * 0.5 + 0.5, "it breaks inside to fit: {}", widest(&narrow));
	let anywhere =
		ParagraphStyle { overflow_wrap: OverflowWrap::Anywhere, ..ParagraphStyle::default() };
	let min = layout(&mut fonts, &items, Some(0.0), &anywhere).min_content;
	assert!(min < word * 0.5, "anywhere drops min-content below the word: {min}");
}

#[test]
fn balance_splits_a_long_token_under_overflow_wrap_anywhere() {
	let mut fonts = fonts();
	// A host key fingerprint: one unbreakable token.
	let fingerprint = "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8";
	let style = mono(13.0);
	let greedy =
		ParagraphStyle { overflow_wrap: OverflowWrap::Anywhere, ..ParagraphStyle::default() };
	let balanced = ParagraphStyle { wrap: Wrap::Balance, ..greedy.clone() };
	let items = text(fingerprint, &style);
	let full = layout(&mut fonts, &items, None, &greedy).width;
	// A little wider than half the token: greedy fills the first line and
	// leaves a short second one.
	let width = (full * 0.6).ceil();
	let greedy = layout(&mut fonts, &items, Some(width), &greedy);
	let balanced = layout(&mut fonts, &items, Some(width), &balanced);
	assert_eq!(greedy.lines.len(), 2);
	assert_eq!(balanced.lines.len(), 2, "balance keeps the line count");
	let spread = |p: &Paragraph| (p.lines[0].width - p.lines[1].width).abs();
	assert!(spread(&greedy) > full * 0.15, "greedy is uneven: {}", spread(&greedy));
	// Monospace halves differ by at most one cell.
	assert!(spread(&balanced) <= full / fingerprint.len() as f32 + 1e-3, "{}", spread(&balanced));
}

#[test]
fn a_zero_font_size_takes_no_room_and_paints_nothing() {
	let mut fonts = fonts();
	let zero = TextStyle { line_height: LineHeight::Normal, ..sans(0.0) };
	let paragraph = layout(&mut fonts, &text("Projects", &zero), None, &ParagraphStyle::default());
	assert_eq!(paragraph.width, 0.0, "no advances");
	assert_eq!(paragraph.max_content, 0.0);
	assert_eq!(paragraph.height, 0.0, "line-height: normal of a 0px font is 0");
	assert!(
		paragraph
			.lines
			.iter()
			.flat_map(|line| &line.runs)
			.all(|run| run.glyphs.is_empty())
	);
	// A fixed line height still holds its line.
	let tall = TextStyle { line_height: LineHeight::Px(20.0), ..zero.clone() };
	let paragraph = layout(&mut fonts, &text("Projects", &tall), None, &ParagraphStyle::default());
	assert_eq!((paragraph.width, paragraph.height), (0.0, 20.0));
	// Beside visible text it adds nothing.
	let items =
		[InlineItem::Text { text: "Files".into(), style: sans(14.0), span: 0 }, InlineItem::Text {
			text:  " and more".into(),
			style: zero,
			span:  1,
		}];
	let mixed = layout(&mut fonts, &items, None, &ParagraphStyle::default());
	let alone = layout(&mut fonts, &items[..1], None, &ParagraphStyle::default());
	assert_eq!(mixed.width, alone.width);
}

#[test]
fn a_nowrap_run_moves_whole_to_the_next_line() {
	let mut fonts = fonts();
	let code = TextStyle { nowrap: true, ..sans(14.0) };
	let items = [
		InlineItem::Text { text: "Run ".into(), style: sans(14.0), span: 0 },
		InlineItem::Text { text: "tern remote serve".into(), style: code, span: 1 },
		InlineItem::Text { text: " on the host.".into(), style: sans(14.0), span: 2 },
	];
	let command = layout(&mut fonts, &items[1..2], None, &ParagraphStyle::default()).width;
	let run = layout(&mut fonts, &items[..1], None, &ParagraphStyle::default()).width;
	// Room for "Run tern" but not the whole command after "Run ".
	let width = run + command * 0.6;
	let paragraph = layout(&mut fonts, &items, Some(width), &ParagraphStyle::default());
	assert_eq!(lines_of(&paragraph, 1).len(), 1, "the command stays on one line");
	assert_eq!(lines_of(&paragraph, 0), [0], "it leaves \"Run\" behind");
	assert_eq!(lines_of(&paragraph, 1), [1], "and starts the next line");
	let min = layout(&mut fonts, &items, Some(0.0), &ParagraphStyle::default()).min_content;
	assert!(min >= command - 0.5, "min-content keeps the command whole: {min} < {command}");
	// `overflow-wrap: anywhere` does not split it either.
	let anywhere =
		ParagraphStyle { overflow_wrap: OverflowWrap::Anywhere, ..ParagraphStyle::default() };
	let narrow = layout(&mut fonts, &items, Some(command * 0.5), &anywhere);
	assert_eq!(lines_of(&narrow, 1).len(), 1, "anywhere leaves nowrap text whole");
	// Without `nowrap` the command breaks at its spaces.
	let plain = [items[0].clone(), InlineItem::Text {
		text:  "tern remote serve".into(),
		style: sans(14.0),
		span:  1,
	}];
	let wrapped = layout(&mut fonts, &plain, Some(width), &ParagraphStyle::default());
	assert_eq!(lines_of(&wrapped, 1), [0, 1]);
}

#[test]
fn balance_keeps_line_count_and_narrows() {
	let mut fonts = fonts();
	let heading =
		"Agents draft documents, diagrams and reviews on a shared canvas while you steer them.";
	let greedy =
		layout(&mut fonts, &text(heading, &sans(16.0)), Some(420.0), &ParagraphStyle::default());
	let para = ParagraphStyle { wrap: Wrap::Balance, ..ParagraphStyle::default() };
	let balanced = layout(&mut fonts, &text(heading, &sans(16.0)), Some(420.0), &para);
	assert_eq!(greedy.lines.len(), 2);
	assert_eq!(balanced.lines.len(), 2);
	assert!(widest(&balanced) < widest(&greedy), "{} vs {}", widest(&balanced), widest(&greedy));
	let spread = |p: &Paragraph| (p.lines[0].width - p.lines[1].width).abs();
	assert!(
		spread(&balanced) < spread(&greedy) * 0.5,
		"{} vs {}",
		spread(&balanced),
		spread(&greedy)
	);
}

#[test]
fn tabular_nums_equalize_digits() {
	let mut fonts = fonts();
	let style = TextStyle { tabular_nums: true, ..sans(14.0) };
	let ones = layout(&mut fonts, &text("1111", &style), None, &ParagraphStyle::default());
	let eights = layout(&mut fonts, &text("8888", &style), None, &ParagraphStyle::default());
	assert!((ones.width - eights.width).abs() < 1e-3, "{} vs {}", ones.width, eights.width);
}

#[cfg(any(coretext, dwrite))]
#[test]
fn missing_glyph_falls_back_through_the_platform_cascade() {
	let mut fonts = fonts();
	let paragraph =
		layout(&mut fonts, &text("\u{270E}K", &mono(13.0)), None, &ParagraphStyle::default());
	let runs = &paragraph.lines[0].runs;
	assert_eq!(runs.len(), 2, "{runs:?}");
	assert_ne!(runs[0].font, runs[1].font);
	assert!(
		runs
			.iter()
			.all(|run| run.glyphs.iter().all(|glyph| glyph.glyph != 0))
	);
}

/// Nerd Fonts icons (powerline, Font Awesome, Material Design) in text whose
/// families lack them draw from the registered private-use fallback (Symbols
/// Nerd Font), never from whatever installed font the platform's cascade
/// finds, in the code font too; a listed family that maps them (Ioskeley
/// Mono's powerline glyphs) keeps them.
#[test]
fn private_use_icons_take_the_registered_fallback_unless_a_family_maps_them() {
	let mut fonts = fonts();
	let symbols = std::fs::read(Path::new(FONTS).join("SymbolsNerdFont-Regular.ttf")).unwrap();
	fonts.add_private_use_fallback(symbols.clone());
	let ioskeley = std::fs::read(Path::new(FONTS).join("IoskeleyMonoTerm-Regular.ttf")).unwrap();
	for icon in ['\u{E0A0}', '\u{F121}', '\u{F084E}', '\u{F04C5}'] {
		let (_, face) = fonts
			.face_for_char(&sans(13.0), icon)
			.expect("a face maps the icon");
		assert!(*face.data == *symbols, "{icon:?} in the interface font");
	}
	for icon in ['\u{F121}', '\u{F084E}', '\u{F04C5}'] {
		let (_, face) = fonts
			.face_for_char(&mono(13.0), icon)
			.expect("a face maps the icon");
		assert!(*face.data == *symbols, "{icon:?} in the code font");
	}
	let (_, face) = fonts
		.face_for_char(&mono(13.0), '\u{E0A0}')
		.expect("a face maps the powerline branch");
	assert!(*face.data == *ioskeley, "the powerline branch in Ioskeley Mono");
}

#[cfg(any(coretext, dwrite))]
#[test]
fn variation_selectors_pick_emoji_or_text_faces_through_the_platform_cascade() {
	let mut fonts = fonts();
	// `None`: whichever face the platform's cascade has (a text one where an
	// installed font maps 😀, else the color emoji font), never `.notdef`.
	for (string, color) in [
		("\u{2764}\u{FE0F}", Some(true)),
		("\u{2764}", Some(false)),
		("\u{2764}\u{FE0E}", Some(false)),
		("\u{1F310}", Some(true)),
		("\u{1F310}\u{FE0E}", Some(false)),
		("\u{1F600}\u{FE0E}", None),
		("1\u{FE0F}\u{20E3}", Some(true)),
		("\u{A9}\u{FE0F}", Some(true)),
		("\u{263A}\u{FE0F}", Some(true)),
		("\u{263A}", Some(false)),
		("\u{1F469}\u{200D}\u{2764}\u{FE0F}\u{200D}\u{1F468}", Some(true)),
	] {
		let paragraph =
			layout(&mut fonts, &text(string, &sans(14.0)), None, &ParagraphStyle::default());
		let runs = &paragraph.lines[0].runs;
		assert_eq!(runs.len(), 1, "{string:?}: {runs:?}");
		let run = &runs[0];
		assert!(run.glyphs.iter().all(|glyph| glyph.glyph != 0), "{string:?}: {run:?}");
		let glyphs =
			paragraph.run_glyphs(&mut fonts, run, GlyphMask::Antialiased, TextSnap::None, 2.0);
		let (key, _) = glyphs.key(&run.glyphs[0], 0.0);
		let bitmap = fonts.rasterize(key).expect("raster");
		if let Some(color) = color {
			assert_eq!(bitmap.color, color, "{string:?}: {run:?}");
		}
	}
}

/// `font-variant-emoji` picks the presentation of emoji characters the text
/// gives no variation selector: `text` draws ⚡ in a face without color
/// glyphs (a monochrome glyph in the text color), `emoji` draws ☀ in color;
/// VS15 / VS16 in the text still win.
#[cfg(any(coretext, dwrite))]
#[test]
fn font_variant_emoji_picks_the_presentation_unless_a_selector_does() {
	use stencil_text::EmojiVariant;

	let mut fonts = fonts();
	for (string, variant, color) in [
		("\u{26A1}", EmojiVariant::Normal, true),
		("\u{26A1}", EmojiVariant::Text, false),
		("\u{26A1}", EmojiVariant::Unicode, true),
		("\u{26A1}\u{FE0F}", EmojiVariant::Text, true),
		("\u{2600}", EmojiVariant::Normal, false),
		("\u{2600}", EmojiVariant::Emoji, true),
		("\u{2600}\u{FE0E}", EmojiVariant::Emoji, false),
	] {
		let style = TextStyle { emoji: variant, ..sans(14.0) };
		let paragraph = layout(&mut fonts, &text(string, &style), None, &ParagraphStyle::default());
		let run = &paragraph.lines[0].runs[0];
		assert!(run.glyphs.iter().all(|glyph| glyph.glyph != 0), "{string:?} {variant:?}: {run:?}");
		let glyphs =
			paragraph.run_glyphs(&mut fonts, run, GlyphMask::Antialiased, TextSnap::None, 2.0);
		let (key, _) = glyphs.key(&run.glyphs[0], 0.0);
		let bitmap = fonts.rasterize(key).expect("raster");
		assert_eq!(bitmap.color, color, "{string:?} {variant:?}");
	}
	// Letters and digits never turn into emoji.
	let style = TextStyle { emoji: EmojiVariant::Emoji, ..sans(14.0) };
	let plain = layout(&mut fonts, &text("a1", &style), None, &ParagraphStyle::default());
	let default = layout(&mut fonts, &text("a1", &sans(14.0)), None, &ParagraphStyle::default());
	assert_eq!(plain.lines[0].runs[0].font, default.lines[0].runs[0].font);
}

#[test]
fn hit_and_caret_agree() {
	let mut fonts = fonts();
	let paragraph =
		layout(&mut fonts, &text(LOREM, &sans(14.0)), Some(200.0), &ParagraphStyle::default());
	let (x, y, height) = paragraph.caret(7, 10);
	assert!(height > 0.0);
	assert_eq!(paragraph.hit(x + 0.1, y + height * 0.5), (7, 10));
	let second = &paragraph.lines[1];
	let (span, offset) = paragraph.hit(0.0, second.y + 1.0);
	assert_eq!(span, 7);
	assert_eq!(paragraph.caret(7, offset).1, second.y);
}

#[test]
fn caret_after_hard_break_starts_the_next_line() {
	let mut fonts = fonts();
	let para = ParagraphStyle { white_space: WhiteSpace::PreWrap, ..ParagraphStyle::default() };
	// An editor's text ending in a newline, its caret element after it.
	let paragraph = layout(&mut fonts, &[run("asdas\n", 1), run("x", 2)], None, &para);
	assert_eq!(paragraph.lines.len(), 2);
	assert_eq!(paragraph.caret(1, 6), (0.0, paragraph.lines[1].y, paragraph.lines[1].height));
	// Nothing after the break: its own line, not the first line's start.
	let alone = layout(&mut fonts, &[run("a\nasdas\n", 1)], None, &para);
	let (x, y, _) = alone.caret(1, 8);
	assert_eq!(y, alone.lines[1].y);
	assert!(x > 0.0, "x {x}");
}

/// A span ending in the space a soft wrap drops, or holding nothing but
/// it, still has a caret and a highlight there: up to its line's last
/// glyph, so selecting through it never loses the line.
#[test]
fn ranges_into_a_space_dropped_at_a_soft_wrap_reach_the_line_end() {
	let mut fonts = fonts();
	let para = ParagraphStyle::default();
	let line = layout(&mut fonts, &[run("from the chat (oost and", 1)], None, &para).width;
	let items = [run("from the chat (", 1), run("oost", 2), run(" and ", 3), run("sweatsuite", 4)];
	let wrapped = layout(&mut fonts, &items, Some(line + 1.0), &para);
	assert_eq!(wrapped.lines.len(), 2);
	let end = wrapped.caret(3, " and ".len());
	assert_eq!(end.1, wrapped.lines[0].y, "the caret stays on the first line");
	assert!((end.0 - line).abs() < 0.5, "at its end: {} vs {line}", end.0);
	let rects = wrapped.selection_rects((3, 0), (3, " and ".len()));
	let [r] = rects[..] else {
		panic!("one rect on the first line: {rects:?}")
	};
	assert_eq!(r.y, wrapped.lines[0].y);
	assert!((r.x + r.w - line).abs() < 0.5, "to the line end: {rects:?}");
	// A span of only the dropped space: the range through it covers the
	// text before it.
	let word = layout(&mut fonts, &[run("from", 1)], None, &para).width;
	let items = [run("from", 1), run(" ", 2), run("sweatsuite", 3)];
	let wrapped = layout(&mut fonts, &items, Some(word + 1.0), &para);
	assert_eq!(wrapped.lines.len(), 2);
	let rects = wrapped.selection_rects((1, 0), (2, 1));
	let [r] = rects[..] else {
		panic!("one rect over `from`: {rects:?}")
	};
	assert!(r.x.abs() < 0.5 && (r.w - word).abs() < 0.5, "{rects:?} vs {word}");
}

#[test]
fn rasterizes_capital_a() {
	let mut fonts = fonts();
	let paragraph = layout(&mut fonts, &text("A", &sans(14.0)), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	let glyph = &run.glyphs[0];
	let (key, origin) = paragraph
		.run_glyphs(&mut fonts, run, GlyphMask::Antialiased, TextSnap::None, 2.0)
		.key(glyph, 10.3);
	assert_eq!(origin, 10.0);
	let bitmap = fonts.rasterize(key).expect("raster");
	assert!(!bitmap.color);
	assert!(bitmap.width > 0 && bitmap.height > 0);
	assert_eq!(bitmap.data.len(), (bitmap.width * bitmap.height) as usize);
	assert!(bitmap.data.iter().any(|&coverage| coverage > 200));
	assert!(bitmap.top > 15 && bitmap.top < 24, "top {}", bitmap.top);
}

/// Pens a quarter pixel apart take different subpixel rasters; snapped to
/// whole pixels they round to the nearest one and share a single raster.
#[test]
fn pixel_snapped_pens_share_one_raster() {
	let mut fonts = fonts();
	let paragraph = layout(&mut fonts, &text("A", &sans(14.0)), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	let glyph = &run.glyphs[0];
	let mut key = |snap, x| {
		paragraph
			.run_glyphs(&mut fonts, run, GlyphMask::Antialiased, snap, 1.0)
			.key(glyph, x)
	};
	let (low, low_at) = key(TextSnap::None, 10.3);
	let (high, high_at) = key(TextSnap::None, 10.6);
	assert_eq!((low_at, high_at), (10.0, 10.0));
	assert_ne!(low, high, "subpixel pens rasterize per quarter pixel");
	let (low, low_at) = key(TextSnap::Pixel, 10.3);
	let (high, high_at) = key(TextSnap::Pixel, 10.6);
	assert_eq!((low_at, high_at), (10.0, 11.0), "pens round to the nearest pixel");
	assert_eq!(low, high, "snapped pens share one raster");
	assert_eq!(low.bin(), 0);
}

#[test]
fn smoothing_masks_rasterize_separately() {
	let mut fonts = fonts();
	let paragraph = layout(&mut fonts, &text("H", &sans(11.0)), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	let glyph = &run.glyphs[0];
	let mut raster = |mask| {
		let (key, _) = paragraph
			.run_glyphs(&mut fonts, run, mask, TextSnap::None, 1.0)
			.key(glyph, 0.0);
		(key, fonts.rasterize(key).expect("raster"))
	};
	let ink = |data: &[u8]| data.iter().map(|&c| u32::from(c)).sum::<u32>();
	let (aa_key, aa) = raster(GlyphMask::Antialiased);
	let none = GlyphMask::new(FontSmoothing::None, Rgb8::BLACK);
	if none == GlyphMask::new(FontSmoothing::Auto, Rgb8::BLACK) {
		// The portable backend ignores `-webkit-font-smoothing` like Chrome
		// off macOS, but pre-blends for the text luminance like it on Linux:
		// light text on dark gains coverage.
		let white = GlyphMask::new(FontSmoothing::Auto, Rgb8::WHITE);
		assert_ne!(none, white, "the pre-blend depends on the text luminance");
		let (white_key, light) = raster(white);
		assert_ne!(white_key, aa_key);
		assert!(ink(&light.data) > ink(&aa.data), "the light-text pre-blend thickens stems");
		return;
	}
	let (aliased_key, aliased) = raster(none);
	assert_ne!(aa_key, aliased_key);
	assert!(aliased.data.iter().all(|&c| c == 0 || c == 255), "aliased coverage is 1-bit");
	let black = GlyphMask::new(FontSmoothing::Auto, Rgb8::BLACK);
	let white = GlyphMask::new(FontSmoothing::Auto, Rgb8::WHITE);
	if let GlyphMask::Smoothed(_) = black {
		assert_ne!(black, white, "the pre-blend depends on the text luminance");
		let (black_key, smoothed) = raster(black);
		assert_ne!(black_key, aa_key);
		assert!(ink(&smoothed.data) > ink(&aa.data), "smoothing dilates stems");
		// Thickening dilates more the stronger it is,
		// whatever the text color.
		let thicken = |strength| GlyphMask::new(FontSmoothing::Thicken(strength), Rgb8::WHITE);
		assert_eq!(thicken(120), GlyphMask::Thickened(120));
		let (light_key, light) = raster(thicken(0));
		let (strong_key, strong) = raster(thicken(255));
		assert_ne!(light_key, strong_key);
		assert!(ink(&light.data) > ink(&aa.data), "thickening dilates stems");
		assert!(ink(&strong.data) > ink(&light.data), "a stronger thickening dilates more");
	}
}

/// Small faces without TrueType instructions need vertical grid fitting:
/// the flat tops and bottoms of `H`, `E` and `T` (cap height, baseline) land
/// on whole device rows rather than fading out at fractional heights.
#[cfg(any(portable, dwrite))]
#[test]
fn light_hinting_lands_flat_edges_on_whole_rows() {
	let mut fonts = fonts();
	let mut check = |style: TextStyle| {
		let size = style.size;
		let paragraph = layout(&mut fonts, &text("HET", &style), None, &ParagraphStyle::default());
		let run = &paragraph.lines[0].runs[0];
		let glyphs =
			paragraph.run_glyphs(&mut fonts, run, GlyphMask::Antialiased, TextSnap::None, 1.0);
		let keys: Vec<_> = run.glyphs.iter().map(|g| glyphs.key(g, 0.0).0).collect();
		for key in keys {
			let bitmap = fonts.rasterize(key).expect("raster");
			let rows: Vec<u32> = bitmap
				.data
				.chunks_exact(bitmap.width as usize)
				.map(|row| row.iter().map(|&c| u32::from(c)).sum())
				.collect();
			let n = rows.len();
			assert!(10 * rows[0] >= 9 * rows[1], "{size}px: faded top row in {rows:?}");
			assert!(10 * rows[n - 1] >= 9 * rows[n - 2], "{size}px: faded bottom row in {rows:?}");
		}
	};
	for size in [11.0, 12.0, 13.0, 16.25, 19.5] {
		check(mono(size));
		check(sans(size));
	}
	#[cfg(portable)]
	check(mono(26.0));
}

/// Cascade-only faces (the web build's fallbacks) draw what a run's families
/// lack, in registration order, emoji from the color one whatever its place;
/// the families keep what they map, and a family the run does not name never
/// draws for it (as in Chrome, the cascade never walks `@font-face`s).
#[cfg(portable)]
#[test]
fn fallback_faces_draw_what_the_families_lack() {
	let mut fonts = fonts();
	let dir = Path::new(FONTS).join("web");
	for name in ["Inter-Fallback.ttf", "DejaVuSans-Fallback.ttf", "Twemoji.ttf"] {
		fonts
			.add_fallback_data(name, std::fs::read(dir.join(name)).unwrap(), 0)
			.unwrap();
	}
	// Faces 0 Geist, 1 and 2 Ioskeley Mono, 3 Excalifont, then the fallbacks.
	let (ioskeley, inter, dejavu, twemoji) = (1, 4, 5, 6);
	let mut face = |style: &TextStyle, ch| fonts.face_for_char(style, ch).map(|(id, _)| id);
	let (sans, mono) = (sans(13.0), mono(13.0));
	assert_eq!(face(&sans, 'a'), Some(0));
	assert_eq!(face(&sans, '█'), Some(dejavu), "a fallback face, not the code font");
	assert_eq!(face(&mono, '█'), Some(ioskeley), "the code font keeps its own");
	assert_eq!(face(&sans, '⌘'), Some(inter));
	assert_eq!(face(&sans, '✻'), Some(dejavu), "Inter lacks it");
	assert_eq!(face(&sans, '✨'), Some(twemoji), "emoji presentation takes the color face");
}

/// The missing-character hook hears of a character no face draws once,
/// though other styles and a registration since look it up again; emoji,
/// controls and unmapped private-use characters never.
#[cfg(portable)]
#[test]
fn a_character_no_face_draws_is_told_once() {
	use std::sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	};
	let mut fonts = fonts();
	let (count, last) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
	let (counted, seen) = (Arc::clone(&count), Arc::clone(&last));
	fonts.on_missing(move |ch| {
		counted.fetch_add(1, Ordering::Relaxed);
		seen.store(ch.into(), Ordering::Relaxed);
	});
	let unassigned = '\u{378}';
	for style in [sans(13.0), mono(13.0), sans(20.0)] {
		assert!(fonts.face_for_char(&style, unassigned).is_none());
	}
	let dejavu = std::fs::read(Path::new(FONTS).join("web/DejaVuSans-Fallback.ttf")).unwrap();
	let before = fonts.cascade_generation();
	fonts.add_fallback_data("DejaVu Sans", dejavu, 0).unwrap();
	assert_ne!(fonts.cascade_generation(), before, "laid-out text shapes again");
	assert!(fonts.face_for_char(&sans(13.0), unassigned).is_none());
	for ch in ['\u{1}', '\u{10FFFD}', '\u{1FAEF}'] {
		fonts.face_for_char(&sans(13.0), ch);
	}
	assert_eq!(count.load(Ordering::Relaxed), 1);
	assert_eq!(last.load(Ordering::Relaxed), u32::from(unassigned));
}

/// Vietnamese `đ` and `Đ` draw their crossbar in the bundled code font, in
/// both weights: some row of each carries at least a pixel more ink than the
/// same row of `d` or `D` (Ioskeley Mono draws the crossbar itself).
#[test]
fn stroked_d_draws_its_crossbar() {
	let mut fonts = fonts();
	for weight in [400.0, 500.0] {
		let style = TextStyle { weight, ..mono(15.0) };
		for pair in ["d\u{111}", "D\u{110}"] {
			let paragraph = layout(&mut fonts, &text(pair, &style), None, &ParagraphStyle::default());
			let run = &paragraph.lines[0].runs[0];
			assert_eq!(run.glyphs.len(), 2, "{pair}: one run of the code font");
			let glyphs =
				paragraph.run_glyphs(&mut fonts, run, GlyphMask::Antialiased, TextSnap::None, 1.0);
			// Ink per row, keyed by the row's height above the baseline.
			let mut rows = run.glyphs.iter().map(|glyph| {
				let bitmap = fonts.rasterize(glyphs.key(glyph, 0.0).0).expect("raster");
				let mut ink = std::collections::BTreeMap::new();
				for (y, row) in bitmap.data.chunks_exact(bitmap.width as usize).enumerate() {
					let sum: i64 = row.iter().map(|&c| i64::from(c)).sum();
					ink.insert(bitmap.top - y as i32, sum);
				}
				ink
			});
			let (plain, stroked) = (rows.next().unwrap(), rows.next().unwrap());
			let gain = stroked
				.iter()
				.map(|(y, ink)| ink - plain.get(y).copied().unwrap_or(0))
				.max()
				.unwrap_or(0);
			assert!(gain >= 255, "{pair} at {weight}: no crossbar ({gain})");
		}
	}
}

fn run(text: &str, span: u32) -> InlineItem {
	InlineItem::Text { text: text.into(), style: sans(14.0), span }
}

const fn edge(width: f32, start: bool, span: u32) -> InlineItem {
	InlineItem::Edge { width, start, span }
}

/// Lines holding any fragment of `span`.
fn lines_of(paragraph: &Paragraph, span: u32) -> Vec<usize> {
	let mut lines: Vec<usize> = paragraph
		.span_rects(span)
		.iter()
		.map(|r| {
			let mid = r.y + r.h * 0.5;
			paragraph
				.lines
				.iter()
				.position(|l| mid >= l.y && mid <= l.y + l.height)
				.unwrap()
		})
		.collect();
	lines.dedup();
	lines
}

#[test]
fn overflow_wrap_breaks_a_word_of_two_chips_between_them() {
	// `groups`/`each_matching` as code spans: one word (no break after `/`),
	// too wide for the line. It breaks between the chips, not inside the
	// second, which fits a line of its own.
	let mut fonts = fonts();
	let chip = |text: &str, span: u32| {
		[edge(5.0, true, span), run(text, span + 1), edge(5.0, false, span + 2)]
	};
	let second =
		layout(&mut fonts, &chip("HasAnchors::each_matching", 0), None, &ParagraphStyle::default())
			.max_content;
	let items: Vec<InlineItem> = chip("HasArgs::groups", 1)
		.into_iter()
		.chain([run("/", 4)])
		.chain(chip("HasAnchors::each_matching", 5))
		.chain([run(" + cheapest-first", 8)])
		.collect();
	let break_word =
		ParagraphStyle { overflow_wrap: OverflowWrap::BreakWord, ..ParagraphStyle::default() };
	let paragraph = layout(&mut fonts, &items, Some(second + 20.0), &break_word);
	assert_eq!(lines_of(&paragraph, 4), [0], "the slash ends the first line");
	assert_eq!(lines_of(&paragraph, 6), [1], "the second chip stays whole");
}

#[test]
fn end_edge_overflow_moves_the_whole_chip() {
	let mut fonts = fonts();
	let plain = [run("Everything outside lives in ", 0), run("session.ts", 2), run(".", 4)];
	let width = layout(&mut fonts, &plain, None, &ParagraphStyle::default()).max_content;
	let items = [
		run("Everything outside lives in ", 0),
		edge(5.0, true, 1),
		run("session.ts", 2),
		edge(5.0, false, 3),
		run(".", 4),
	];
	// Text and start edge fit; the end edge does not.
	let paragraph = layout(&mut fonts, &items, Some(width + 7.0), &ParagraphStyle::default());
	assert_eq!(paragraph.lines.len(), 2);
	for span in 1..=4 {
		assert_eq!(lines_of(&paragraph, span), [1], "span {span}");
	}
	assert!(paragraph.lines[0].width <= width + 7.0);
}

#[test]
fn break_after_comma_goes_before_the_start_edge() {
	let mut fonts = fonts();
	let items = [
		edge(5.0, true, 1),
		run("issueSession", 2),
		edge(5.0, false, 3),
		run(", ", 4),
		edge(5.0, true, 5),
		run("requireSession", 6),
		edge(5.0, false, 7),
	];
	let full = layout(&mut fonts, &items, None, &ParagraphStyle::default()).max_content;
	let paragraph = layout(&mut fonts, &items, Some(full - 20.0), &ParagraphStyle::default());
	assert_eq!(paragraph.lines.len(), 2);
	for (span, line) in [(1, 0), (2, 0), (3, 0), (5, 1), (6, 1), (7, 1)] {
		assert_eq!(lines_of(&paragraph, span), [line], "span {span}");
	}
}

#[test]
fn min_content_includes_glued_edges() {
	let mut fonts = fonts();
	let bare =
		layout(&mut fonts, &[run("login.controller.ts", 2)], None, &ParagraphStyle::default());
	let items = [edge(6.0, true, 1), run("login.controller.ts", 2), edge(6.0, false, 3)];
	let chip = layout(&mut fonts, &items, None, &ParagraphStyle::default());
	assert!(
		(chip.min_content - (bare.min_content + 12.0)).abs() <= 1.0 / 64.0,
		"{}",
		chip.min_content
	);
	assert_eq!(chip.min_content, chip.max_content);
	let narrow = layout(&mut fonts, &items, Some(chip.min_content), &ParagraphStyle::default());
	assert_eq!(narrow.lines.len(), 1);
	let anywhere =
		ParagraphStyle { overflow_wrap: OverflowWrap::Anywhere, ..ParagraphStyle::default() };
	let broken = layout(&mut fonts, &items, None, &anywhere);
	assert!(broken.min_content > 6.0 && broken.min_content < bare.min_content);
}

#[test]
fn resized_boxes_lay_out_as_shaped_afresh() {
	let mut fonts = fonts();
	let chip = |width: f32, height: f32, baseline: f32| InlineItem::Box {
		width,
		height,
		baseline,
		align: BoxAlign::Baseline,
		span: 1,
	};
	let para = ParagraphStyle::default();
	let mut items = vec![run("Open ", 0), chip(40.0, 12.0, 10.0), run(" to read the file", 2)];
	let mut shaped = shape(&mut fonts, &items, &para);
	items[1] = chip(90.0, 30.0, 24.0);
	shaped.resize_boxes(&items);
	for width in [None, Some(120.0), Some(0.0)] {
		assert_eq!(
			layout_shaped(&mut fonts, &shaped, &items, width, &para),
			layout(&mut fonts, &items, width, &para),
			"at {width:?}"
		);
	}
}

/// A box resized step by step (as a window is dragged) relays its text out
/// from the layout before: what it keeps or copies of it must be what a
/// fresh layout at each width gives, under every setting that reads the
/// width.
#[test]
fn relaid_out_paragraphs_match_fresh_layouts() {
	let mut fonts = fonts();
	let bold = TextStyle { weight: 700.0, ..sans(14.0) };
	let items = vec![
		run("Agents draft documents, diagrams and ", 0),
		edge(6.0, true, 1),
		InlineItem::Text { text: "reviews on a shared".into(), style: bold, span: 2 },
		edge(6.0, false, 3),
		run(" canvas while you steer them with comments, ", 4),
		InlineItem::Box {
			width:    28.0,
			height:   12.0,
			baseline: 10.0,
			align:    BoxAlign::Baseline,
			span:     5,
		},
		run(" approvals and supercalifragilisticexpialidocious quick\nedits from the ", 6),
		InlineItem::Text {
			text:  "sidebar, then more words to wrap.".into(),
			style: mono(13.0),
			span:  7,
		},
	];
	let base = ParagraphStyle::default();
	let styles = [
		base.clone(),
		ParagraphStyle { white_space: WhiteSpace::PreWrap, ..base.clone() },
		ParagraphStyle { overflow_wrap: OverflowWrap::Anywhere, ..base.clone() },
		ParagraphStyle { wrap: Wrap::Balance, ..base.clone() },
		ParagraphStyle { line_clamp: Some(3), ellipsis: true, ..base.clone() },
		ParagraphStyle {
			trim: TextBoxTrim { start: Some(OverEdge::Cap), end: Some(UnderEdge::Alphabetic) },
			..base.clone()
		},
		ParagraphStyle { align: stencil_text::Align::Center, ..base },
	];
	// Widths growing and shrinking by uneven steps, through ones too narrow
	// for a word and wide enough for every line, unbounded and min-content.
	let mut widths: Vec<Option<f32>> = (0..90).map(|i| Some(20.0 + i as f32 * 7.25)).collect();
	widths.extend((0..90).rev().map(|i| Some(23.5 + i as f32 * 6.5)));
	widths.extend([None, Some(0.0), Some(310.0), None, Some(311.0), Some(309.0)]);
	for para in &styles {
		let shaped = shape(&mut fonts, &items, para);
		let mut previous = layout_shaped(&mut fonts, &shaped, &items, widths[0], para);
		for &width in &widths[1..] {
			let fresh = layout_shaped(&mut fonts, &shaped, &items, width, para);
			let relaid = relayout_shaped(&mut fonts, &shaped, &items, width, para, &previous)
				.unwrap_or_else(|| previous.clone());
			assert_eq!(relaid, fresh, "{para:?} at {width:?}");
			previous = relaid;
		}
	}
}

#[test]
fn space_before_end_edge_hangs_at_line_end() {
	let mut fonts = fonts();
	let plain = [run("word ", 0), run("link", 2)];
	let width = layout(&mut fonts, &plain, None, &ParagraphStyle::default()).max_content;
	let items = [
		run("word ", 0),
		edge(4.0, true, 1),
		run("link ", 2),
		edge(4.0, false, 3),
		run("next more words", 4),
	];
	let paragraph = layout(&mut fonts, &items, Some(width + 8.5), &ParagraphStyle::default());
	assert_eq!(lines_of(&paragraph, 3), [0]);
	assert_eq!(lines_of(&paragraph, 4)[0], 1);
	let line = &paragraph.lines[0];
	assert!((line.width - (width + 8.0)).abs() < 1.0 / 32.0, "{} vs {}", line.width, width + 8.0);
}

#[cfg(coretext)]
#[test]
fn a_character_the_first_families_lack_walks_the_family_list_to_menlo() {
	let mut fonts = fonts();
	// `.kbd`: `"Ioskeley Mono Term", ui-monospace, "SF Mono", SFMono-Regular,
	// Menlo, monospace` at 500. Neither Ioskeley Mono nor SF Mono has U+270E
	// (✎), Menlo does; Chrome takes it from Menlo instead of the system
	// cascade.
	let kbd = TextStyle {
		families: vec![
			Family::Named("Ioskeley Mono Term".into()),
			Family::Monospace,
			Family::Named("SF Mono".into()),
			Family::Named("SFMono-Regular".into()),
			Family::Named("Menlo".into()),
			Family::Named("monospace".into()),
		],
		weight: 500.0,
		..mono(11.0)
	};
	let menlo = TextStyle {
		families: vec![Family::Named("Menlo".into())],
		variations: kbd.variations.clone(),
		..kbd
	};
	let para = ParagraphStyle::default();
	let picked = layout(&mut fonts, &text("\u{270e}", &kbd), None, &para);
	let expected = layout(&mut fonts, &text("\u{270e}", &menlo), None, &para);
	let (run, want) = (&picked.lines[0].runs[0], &expected.lines[0].runs[0]);
	assert_eq!(run.font, want.font);
	assert_eq!(run.glyphs[0].glyph, want.glyphs[0].glyph);
	// Menlo's 1233/2048 em advance.
	assert!((run.width - 11.0 * 1233.0 / 2048.0).abs() < 0.01, "{}", run.width);
	// The generic `monospace` alone resolves to Menlo too.
	let generic = TextStyle { families: vec![Family::Named("monospace".into())], ..kbd };
	let generic = layout(&mut fonts, &text("\u{270e}", &generic), None, &para);
	assert_eq!(generic.lines[0].runs[0].font, want.font);
}

#[test]
fn font_kerning_changes_latin_pair_advances_in_a_warm_shape_cache() {
	let mut fonts = fonts();
	let para = ParagraphStyle::default();
	let mut width = |kerning| {
		let style = TextStyle { kerning, ..sans(48.0) };
		layout(&mut fonts, &text("AVA", &style), None, &para).lines[0].width
	};
	// Geist has negative pair adjustments for AV and VA.
	let auto = width(Kerning::Auto);
	assert!(width(Kerning::None) > auto);
	assert_eq!(width(Kerning::Normal), auto);
}

#[test]
fn a_span_boundary_in_a_kerned_word_preserves_wrap_and_caret_positions() {
	let mut fonts = fonts();
	let style = sans(14.0);
	let para = ParagraphStyle::default();
	let value = "end result and more focused.";
	let whole = layout(&mut fonts, &text(value, &style), None, &para);
	let width = whole.lines[0].width + 0.02;
	for split in ["end resul".len(), "end result".len()] {
		let mut items = text(&value[..split], &style);
		items.push(InlineItem::Text { text: value[split..].into(), style: style.clone(), span: 8 });
		let divided = layout(&mut fonts, &items, Some(width), &para);
		assert_eq!(divided.lines.len(), 1);
		assert_eq!(divided.lines[0].width, whole.lines[0].width);
		for offset in 0..=value.len() {
			let (span, local) = if offset < split {
				(7, offset)
			} else {
				(8, offset - split)
			};
			assert_eq!(divided.caret(span, local), whole.caret(7, offset));
		}
	}
}

#[test]
fn tracking_suppresses_contextual_ligatures_unless_explicit() {
	let mut fonts = fonts();
	let para = ParagraphStyle::default();
	let normal = Ligatures::default();
	let contextual = parse_value(Property::FontVariantLigatures, "contextual")
		.unwrap()
		.ligatures();
	let common = parse_value(Property::FontVariantLigatures, "common-ligatures")
		.unwrap()
		.ligatures();
	let mut glyphs = |s: &str, letter_spacing, ligatures| -> Vec<u16> {
		let style = TextStyle { letter_spacing, ligatures, ..mono(13.0) };
		let p = layout(&mut fonts, &text(s, &style), None, &para);
		p.lines[0]
			.runs
			.iter()
			.flat_map(|r| r.glyphs.iter().map(|g| g.glyph))
			.collect()
	};
	let unjoined = [glyphs("=", 0.0, normal)[0]; 3];
	let joined = glyphs("===", 0.0, normal);
	// Ioskeley Mono draws `===` as a contextual (`calt`) ligature.
	assert_ne!(joined, unjoined);
	assert_eq!(glyphs("===", -0.065, normal), unjoined);
	assert_eq!(glyphs("===", -0.065, common), unjoined);
	assert_eq!(glyphs("===", -0.065, contextual), joined);
}

#[test]
fn word_spacing_widens_each_word_separator() {
	let mut fonts = fonts();
	let para = ParagraphStyle::default();
	let width = |fonts: &mut FontSystem, s: &str, spacing: f32| {
		let style = TextStyle { word_spacing: spacing, ..mono(13.0) };
		layout(fonts, &text(s, &style), None, &para).lines[0].width
	};
	let plain = width(&mut fonts, "a b\u{A0}c", 0.0);
	assert!((width(&mut fonts, "a b\u{A0}c", 5.0) - plain - 10.0).abs() < 1e-3);
	assert_eq!(width(&mut fonts, "abc", 5.0), width(&mut fonts, "abc", 0.0));
	// Wrapping measures the spacing: fits without it, wraps with it.
	let fit = width(&mut fonts, "aa bb cc", 0.0) + 5.0;
	let style = |spacing| TextStyle { word_spacing: spacing, ..mono(13.0) };
	let lines = |fonts: &mut FontSystem, spacing| {
		let p = layout(fonts, &text("aa bb cc", &style(spacing)), Some(fit), &para);
		p.lines.len()
	};
	assert_eq!(lines(&mut fonts, 0.0), 1);
	assert_eq!(lines(&mut fonts, 20.0), 2);
}

/// Chrome 148's lines for `text` in Geist at `width` (`-webkit` page styles).
fn line_texts(
	fonts: &mut FontSystem,
	text: &str,
	style: TextStyle,
	width: f32,
	wrap: Wrap,
) -> Vec<String> {
	let para = ParagraphStyle { wrap, ..ParagraphStyle::default() };
	let items = [InlineItem::Text { text: text.into(), style, span: 0 }];
	let paragraph = layout(fonts, &items, Some(width), &para);
	paragraph
		.lines
		.iter()
		.map(|line| {
			let (first, last) = (line.runs.first().unwrap(), line.runs.last().unwrap());
			text[first.text_range.start..last.text_range.end]
				.trim_end()
				.to_owned()
		})
		.collect()
}

const CORRECTIONS: &str = "Corrections from review: key the bucket by user id once authenticated; \
                           show a live countdown in the lockout message; bucket TTL 90 s; answer \
                           whether /token/refresh shares the login bucket.";

/// `.u.follow`: 17px, 500, letter-spacing -.012em, line-height 1.4.
fn follow() -> TextStyle {
	TextStyle {
		families: vec![Family::Named("Geist".into())],
		weight: 500.0,
		letter_spacing: -0.012 * 17.0,
		line_height: LineHeight::Number(1.4),
		..sans(17.0)
	}
}

#[test]
fn balance_matches_chrome_break_points() {
	let mut fonts = fonts();
	assert_eq!(line_texts(&mut fonts, CORRECTIONS, follow(), 658.0, Wrap::Balance), [
		"Corrections from review: key the bucket by user id once authenticated;",
		"show a live countdown in the lockout message; bucket TTL",
		"90 s; answer whether /token/refresh shares the login bucket.",
	]);
	assert_eq!(line_texts(&mut fonts, CORRECTIONS, follow(), 300.0, Wrap::Balance), [
		"Corrections from review: key the",
		"bucket by user id once authenticated;",
		"show a live countdown in the",
		"lockout message; bucket TTL 90",
		"s; answer whether /token/refresh",
		"shares the login bucket.",
	]);
	// `.u`: 23px, 550, letter-spacing -.022em, line-height 1.28.
	let heading = TextStyle {
		weight: 550.0,
		letter_spacing: -0.022 * 23.0,
		line_height: LineHeight::Number(1.28),
		..follow()
	};
	let heading = TextStyle { size: 23.0, ..heading };
	assert_eq!(line_texts(&mut fonts, CORRECTIONS, heading, 480.0, Wrap::Balance), [
		"Corrections from review: key the bucket",
		"by user id once authenticated; show a",
		"live countdown in the lockout message;",
		"bucket TTL 90 s; answer whether",
		"/token/refresh shares the login bucket.",
	]);
}

#[test]
fn a_narrow_box_never_breaks_inside_a_double_hyphen() {
	let mut fonts = fonts();
	let source = "transition: opacity var(--ease-out) var(--dur-fast)";
	for width in [20.0, 40.0, 60.0, 80.0, 120.0] {
		let lines = line_texts(&mut fonts, source, mono(12.0), width, Wrap::Normal);
		for [a, b] in lines.array_windows() {
			assert!(!(a.ends_with('-') && b.starts_with('-')), "{width}: {lines:?}");
			assert!(!b.starts_with('-'), "no line starts with a hyphen: {width}: {lines:?}");
		}
	}
}

#[test]
fn break_opportunities_follow_blink() {
	let mut fonts = fonts();
	// Blink breaks after every space run (before `/token`) but never after `/`.
	assert_eq!(line_texts(&mut fonts, CORRECTIONS, follow(), 400.0, Wrap::Normal), [
		"Corrections from review: key the bucket by user id",
		"once authenticated; show a live countdown in the",
		"lockout message; bucket TTL 90 s; answer whether",
		"/token/refresh shares the login bucket.",
	]);
}

#[cfg(coretext)]
#[test]
fn intrinsic_widths_match_chrome_layout_units() {
	// Chrome 148 max-content widths: CoreText advances in 16.16 (truncated),
	// GPOS at that scale, the sum ceiled to 1/64 px.
	let mut fonts = fonts();
	let cases = [
		("key schema · MK", mono(10.5), 94.5),
		("Approved", TextStyle { weight: 600.0, letter_spacing: 0.26, ..sans(13.0) }, 62.078125),
		("Approved", TextStyle { weight: 600.0, ..sans(13.0) }, 60.0),
		("Review", TextStyle { weight: 500.0, letter_spacing: -0.042, ..sans(14.0) }, 47.234375),
		("Workspace settings", TextStyle { weight: 500.0, ..sans(13.0) }, 120.28125),
	];
	let para = ParagraphStyle { white_space: WhiteSpace::NoWrap, ..ParagraphStyle::default() };
	for (text, style, chrome) in cases {
		let paragraph =
			layout(&mut fonts, &[InlineItem::Text { text: text.into(), style, span: 0 }], None, &para);
		assert_eq!(paragraph.max_content, chrome, "{text}");
	}
}

/// Glyph ids and x positions of every line.
fn glyphs(paragraph: &Paragraph) -> Vec<(u16, f32)> {
	paragraph
		.lines
		.iter()
		.flat_map(|line| &line.runs)
		.flat_map(|run| &run.glyphs)
		.map(|g| (g.glyph, g.x))
		.collect()
}

#[test]
fn text_transform_shapes_mapped_text_but_keeps_source_offsets() {
	let mut fonts = fonts();
	let para = ParagraphStyle::default();
	let cases = [
		(TextTransform::Uppercase, "Chapter  1 of straße", "CHAPTER 1 OF STRASSE"),
		(TextTransform::Lowercase, "Chapter ONE", "chapter one"),
		(TextTransform::Capitalize, "don't stop-me now 3d éclair", "Don't Stop-Me Now 3d Éclair"),
	];
	for (transform, source, rendered) in cases {
		let style = TextStyle { transform, ..sans(13.0) };
		let transformed = layout(&mut fonts, &text(source, &style), None, &para);
		let reference = layout(&mut fonts, &text(rendered, &sans(13.0)), None, &para);
		assert_eq!(glyphs(&transformed), glyphs(&reference), "{transform:?} {source:?}");
		// Runs and carets address the source text.
		let run = &transformed.lines[0].runs[0];
		assert_eq!(run.text_range, 0..source.len(), "{transform:?}");
		let space = source.find(' ').unwrap();
		let (x, ..) = transformed.caret(7, space);
		let (reference_x, ..) = reference.caret(7, rendered.find(' ').unwrap());
		assert!((x - reference_x).abs() < 0.01, "{transform:?}: {x} vs {reference_x}");
	}
}

#[test]
fn collapsed_spaces_across_spans_keep_each_spans_source_bytes() {
	let mut fonts = fonts();
	let para = ParagraphStyle::default();
	let spans = [run("café ", 1), run(" \t à  b ", 2), run("é", 3), run("\t    x", 4)];
	let paragraph = layout(&mut fonts, &spans, None, &para);
	let plain = layout(&mut fonts, &[run("café à b é x", 1)], None, &para);
	assert_eq!(glyphs(&paragraph), glyphs(&plain));
	for (span, byte) in [(2, 3), (2, 7), (3, 0), (4, 5)] {
		let (x, y, h) = paragraph.caret(span, byte);
		assert_eq!(paragraph.hit(x + 0.1, y + 0.5 * h), (span, byte));
	}
}

#[test]
fn mandatory_breaks_survive_runs_of_latin_pairs() {
	let mut fonts = fonts();
	let source = "one two\u{2028}three four\u{85}five";
	let items = [run(source, 1)];
	let paragraph = layout(&mut fonts, &items, None, &ParagraphStyle::default());
	assert_eq!(paragraph.lines.len(), 3);
	for (index, word) in ["one", "three", "five"].into_iter().enumerate() {
		let byte = source.find(word).unwrap() + 1;
		assert_eq!(paragraph.caret(1, byte).1, paragraph.lines[index].y);
	}
}

/// `font` (an sfnt) with an `SVG ` table holding `docs`, each covering the
/// glyph ranges listed with it.
#[cfg(not(coretext))]
fn with_svg_table(font: &[u8], docs: &[(&[(u16, u16)], String)]) -> Vec<u8> {
	// Document list: count, records sorted by glyph, then the documents.
	let mut records: Vec<(u16, u16, usize)> = docs
		.iter()
		.enumerate()
		.flat_map(|(doc, (ranges, _))| ranges.iter().map(move |&(start, end)| (start, end, doc)))
		.collect();
	records.sort_unstable();
	let mut offsets = Vec::new();
	let mut offset = 2 + 12 * records.len();
	for (_, svg) in docs {
		offsets.push(offset);
		offset += svg.len();
	}
	let mut table = vec![0, 0, 0, 0, 0, 10, 0, 0, 0, 0];
	table.extend_from_slice(&(records.len() as u16).to_be_bytes());
	for (start, end, doc) in records {
		table.extend_from_slice(&start.to_be_bytes());
		table.extend_from_slice(&end.to_be_bytes());
		table.extend_from_slice(&(offsets[doc] as u32).to_be_bytes());
		table.extend_from_slice(&(docs[doc].1.len() as u32).to_be_bytes());
	}
	for (_, svg) in docs {
		table.extend_from_slice(svg.as_bytes());
	}
	with_table(font, *b"SVG ", &table)
}

/// `font` (an sfnt) with `table` added as `tag`: a new table directory (tags
/// sorted) in front of the whole old file, the table appended.
#[cfg(not(coretext))]
fn with_table(font: &[u8], tag: [u8; 4], table: &[u8]) -> Vec<u8> {
	let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
	let header = 12 + 16 * (count + 1);
	let mut entries: Vec<[u8; 16]> = (0..count)
		.map(|i| {
			let mut entry: [u8; 16] = font[12 + 16 * i..][..16].try_into().unwrap();
			let old = u32::from_be_bytes(entry[8..12].try_into().unwrap());
			entry[8..12].copy_from_slice(&(old + header as u32).to_be_bytes());
			entry
		})
		.collect();
	let mut entry = [0; 16];
	entry[..4].copy_from_slice(&tag);
	entry[8..12].copy_from_slice(&((header + font.len()).next_multiple_of(4) as u32).to_be_bytes());
	entry[12..].copy_from_slice(&(table.len() as u32).to_be_bytes());
	entries.push(entry);
	entries.sort_unstable_by_key(|entry| <[u8; 4]>::try_from(&entry[..4]).unwrap());
	let mut out = font[..12].to_vec();
	out[4..6].copy_from_slice(&(count as u16 + 1).to_be_bytes());
	out.extend(entries.iter().flatten());
	out.extend_from_slice(font);
	out.resize(out.len().next_multiple_of(4), 0);
	out.extend_from_slice(table);
	out
}

/// Units per em of `font` (an sfnt), from its `head` table.
#[cfg(not(coretext))]
fn units_per_em(font: &[u8]) -> u16 {
	let head = (0..usize::from(u16::from_be_bytes([font[4], font[5]])))
		.map(|i| &font[12 + 16 * i..][..16])
		.find(|entry| &entry[..4] == b"head")
		.map(|entry| u32::from_be_bytes(entry[8..12].try_into().unwrap()) as usize)
		.unwrap();
	u16::from_be_bytes([font[head + 18], font[head + 19]])
}

/// Rasterizes the first glyph `ch` lays out to in `family` at 50 px.
#[cfg(not(coretext))]
fn raster_50(
	fonts: &mut FontSystem,
	family: &str,
	ch: &str,
	italic: bool,
) -> stencil_text::GlyphBitmap {
	let style = TextStyle { families: vec![Family::Named(family.into())], italic, ..sans(50.0) };
	let paragraph = layout(fonts, &text(ch, &style), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	let glyphs = paragraph.run_glyphs(fonts, run, GlyphMask::Antialiased, TextSnap::None, 1.0);
	let (key, _) = glyphs.key(&run.glyphs[0], 0.0);
	fonts.rasterize(key).expect("raster")
}

#[cfg(not(coretext))]
fn assert_color_raster_placement_50(
	fonts: &mut FontSystem,
	family: &str,
	expected: &stencil_text::GlyphBitmap,
) {
	let style = TextStyle { families: vec![Family::Named(family.into())], ..sans(50.0) };
	let paragraph = layout(fonts, &text("A", &style), None, &ParagraphStyle::default());
	let run = &paragraph.lines[0].runs[0];
	let gid = run.glyphs[0].glyph;
	assert!(fonts.vector_color_layers(run.font, gid, 50.0).is_none());
	let placement = fonts.vector_color_bounds(run.font, gid, 50.0).unwrap();
	let [x, y] = placement.origin;
	let [width, height] = placement.size;
	// The paint destination includes the transparent canvas margin. Only
	// the subsequent draw can know which pixels the crop will keep.
	assert!(x < expected.left && y < -expected.top);
	assert!(x + width as i32 > expected.left + expected.width as i32);
	assert!(y + height as i32 > -expected.top + expected.height as i32);
	assert_eq!(fonts.vector_color_bitmap(run.font, gid, 50.0).as_ref(), Some(expected));
}

/// Mean color of the opaque ones of premultiplied RGBA `pixels` (over 50),
/// rounded to a multiple of 16.
#[cfg(not(coretext))]
fn mean_opaque<'a>(pixels: impl Iterator<Item = &'a [u8; 4]>) -> [u32; 3] {
	let solid: Vec<_> = pixels.filter(|p| p[3] == 255).collect();
	assert!(solid.len() > 50, "{} opaque px", solid.len());
	let mean = |c: usize| solid.iter().map(|p| u32::from(p[c])).sum::<u32>() / solid.len() as u32;
	[0, 1, 2].map(|c| (mean(c) + 8) / 16 * 16)
}

/// The box of the pixels with alpha in `pixels` (premultiplied RGBA, `width`
/// px per row) relative to `pen`: left, top (up from the baseline), width,
/// height, as a [`stencil_text::GlyphBitmap`] places its pixels.
#[cfg(all(not(coretext), feature = "gfx"))]
fn ink_box(pixels: &[[u8; 4]], width: usize, pen: [i32; 2]) -> (i32, i32, u32, u32) {
	let inked = pixels
		.iter()
		.enumerate()
		.filter(|(_, p)| p[3] != 0)
		.map(|(i, _)| ((i % width) as i32, (i / width) as i32));
	let (x0, y0, x1, y1) = inked.fold((i32::MAX, i32::MAX, i32::MIN, i32::MIN), |b, (x, y)| {
		(b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))
	});
	assert!(x0 < x1, "no ink");
	(x0 - pen[0], pen[1] - y0, (x1 - x0) as u32, (y1 - y0) as u32)
}

/// OpenType SVG glyphs draw in color on the GPU on the portable backend:
/// one document shared by two glyphs renders only each glyph's `glyph{id}`
/// element, its `viewBox` mapped onto the em square; a single-glyph document
/// without one draws whole in font units, y down from the baseline;
/// synthetic italic shears it and the subpixel bin shifts it; a shadow
/// takes its alpha in the shadow's color; glyphs without a document keep
/// their outline. Rasterized on the CPU an SVG glyph is its outline, as
/// Chrome draws it; its ink is measured on its drawing, and SVG text gets
/// it as a vector document.
#[cfg(all(not(coretext), feature = "gfx"))]
#[test]
fn opentype_svg_glyphs_draw_in_color_on_the_gpu() {
	use stencil_color::Rgba;
	use stencil_gfx as gfx;

	let Ok(gpu) = gfx::Gpu::new() else {
		return;
	};
	let mut renderer = gfx::Renderer::new(&gpu);
	let mut fonts = fonts();
	let plain = std::fs::read(Path::new(FONTS).join("Excalifont-Regular.ttf")).unwrap();
	let gid = |fonts: &mut FontSystem, family: &str, ch: &str, italic: bool| {
		let style = TextStyle { families: vec![Family::Named(family.into())], italic, ..sans(50.0) };
		let paragraph = layout(fonts, &text(ch, &style), None, &ParagraphStyle::default());
		let run = &paragraph.lines[0].runs[0];
		(run.font, run.glyphs[0].glyph)
	};
	let [a, b, c] = ["A", "B", "C"].map(|ch| gid(&mut fonts, "Excalifont", ch, false).1);
	let upem = units_per_em(&plain);
	let shared = format!(
		r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 100 100 100">
		<g id="glyph{a}"><rect x="10" y="20" width="50" height="80" fill="#e01010"/></g>
		<g id="glyph{b}" transform="translate(20 0)"><circle cx="20" cy="50" r="20" fill="#1030e0"/></g></svg>"##
	);
	let alone = format!(
		r##"<svg xmlns="http://www.w3.org/2000/svg" id="glyph{c}"><rect x="0" y="-{half}" width="{half}" height="{tall}" fill="#10a010"/></svg>"##,
		half = upem / 2,
		tall = upem * 3 / 4,
	);
	let font = with_svg_table(&plain, &[(&[(a, a), (b, b)], shared), (&[(c, c)], alone)]);
	fonts
		.add_face_data("SVG Test", font, (400.0, 400.0), false)
		.unwrap();
	// The glyph alone at 50 px, its pen `x` device px right of (40, 80), in
	// a 120 px square over transparency.
	let mut draw = |fonts: &mut FontSystem, ch: &str, italic: bool, x: f32, shadow: bool| {
		let (font, glyph) = gid(fonts, "SVG Test", ch, italic);
		let glyphs = fonts.run_glyphs(font, 50.0, GlyphMask::Antialiased, TextSnap::None);
		let (key, origin) = glyphs.key_for(glyph, x);
		let (key, paint) = if shadow {
			(key.alpha_only(), Rgba::new(0.0, 0.0, 1.0, 1.0))
		} else {
			(key, Rgba::BLACK)
		};
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let instance =
			gfx::GlyphInstance { key: gfx::GlyphKey(key.0), x: 40.0 + origin, y: 80.0 };
		scene.glyphs(&[instance], &gfx::Paint::Solid(paint));
		let pixels = renderer
			.render_to_premul_rgba(&gpu, &scene, fonts, [120, 120], 1.0, Rgba::TRANSPARENT)
			.expect("the frame renders");
		pixels.into_iter().map(|p| p.0).collect::<Vec<_>>()
	};
	let place = |pixels: &[[u8; 4]]| ink_box(pixels, 120, [40, 80]);
	let dominant = |pixels: &[[u8; 4]]| mean_opaque(pixels.iter());
	// 50 px per em: the rect spans x 5..30 px and the baseline up to 40 px.
	let rect = draw(&mut fonts, "A", false, 0.0, false);
	assert_eq!(place(&rect), (5, 40, 25, 40));
	assert_eq!(dominant(&rect), [224, 16, 16]);
	// The circle of the same document, alone: x 10..30, 15..35 px up.
	let circle = draw(&mut fonts, "B", false, 0.0, false);
	assert_eq!(place(&circle), (10, 35, 20, 20));
	assert_eq!(dominant(&circle), [16, 48, 224]);
	// Font units without a viewBox: half an em above to a quarter below.
	let whole = draw(&mut fonts, "C", false, 0.0, false);
	assert_eq!(place(&whole), (0, 25, 25, 38));
	assert_eq!(dominant(&whole), [16, 160, 16]);
	// Synthetic italic shears the top 40 px right by a quarter of that.
	let slanted = draw(&mut fonts, "A", true, 0.0, false);
	let (left, top, width, height) = place(&slanted);
	assert_eq!((left, top, height), (5, 40, 40), "{:?}", place(&slanted));
	assert!((35..=36).contains(&width), "{width}");
	// Half a pixel right: the edge columns half covered.
	let shifted = draw(&mut fonts, "A", false, 0.5, false);
	assert_eq!(place(&shifted), (5, 40, 26, 40));
	let row = 80 - 20;
	for x in [45, 70] {
		let alpha = shifted[row * 120 + x][3];
		assert!((120..=136).contains(&alpha), "column {x}: {alpha}");
	}
	// A shadow: the rect's coverage in the shadow's blue.
	let shadow = draw(&mut fonts, "A", false, 0.0, true);
	assert_eq!(place(&shadow), (5, 40, 25, 40));
	assert_eq!(dominant(&shadow), [0, 0, 256]);
	let outline = draw(&mut fonts, "D", false, 0.0, false);
	assert!(outline.iter().any(|p| p[3] != 0), "the outline draws");
	assert!(outline.iter().all(|p| p[..3] == [0; 3]), "in the black text color");

	// Rasterized on the CPU, the glyph is its outline.
	let (font, rect_glyph) = gid(&mut fonts, "SVG Test", "A", false);
	assert!(!raster_50(&mut fonts, "SVG Test", "A", false).color);
	assert!(fonts.vector_color_bitmap(font, rect_glyph, 50.0).is_none());
	// Its ink is its drawing's outlines: the rect spans 0.1..0.6 em across
	// and 0.8 em up to the baseline, in whole 64th-of-an-em rows (its top
	// row, 51.2 px up, is partly inked); the circle (0.4, -0.5) r 0.2 em
	// follows its curve row by row, not its box.
	let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
	let ink = fonts.ink(font, rect_glyph).unwrap();
	assert!(
		near(ink.x, 0.1) && near(ink.y, -52.0 / 64.0) && near(ink.w, 0.5) && near(ink.h, 52.0 / 64.0),
		"{ink:?}"
	);
	let (left, right) = fonts.ink_across(font, rect_glyph, -0.5, -0.4).unwrap();
	assert!(near(left, 0.1) && near(right, 0.6), "{left}..{right}");
	assert_eq!(fonts.ink_across(font, rect_glyph, 0.1, 0.2), None);
	let (_, circle_glyph) = gid(&mut fonts, "SVG Test", "B", false);
	let within_a_row = |a: f32, b: f32| (a - b).abs() < 1.0 / 64.0;
	let (left, right) = fonts.ink_across(font, circle_glyph, -0.5, -0.45).unwrap();
	assert!(within_a_row(left, 0.2) && within_a_row(right, 0.6), "{left}..{right}");
	// The row just below the circle's top holds a short chord (0.33..0.47
	// em), where the circle's box spans 0.2..0.6.
	let (left, right) = fonts.ink_across(font, circle_glyph, -0.7, -0.69).unwrap();
	assert!(left > 0.3 && right < 0.5, "{left}..{right}");
	assert_eq!(fonts.ink_across(font, circle_glyph, -0.25, -0.2), None);
	// SVG text draws it as a document of its own, padded by a 64th of an em.
	let (tree, extent) = fonts.vector_color_svg(font, rect_glyph, 50.0).unwrap();
	let pad = 50.0 / 64.0;
	let expected =
		stencil_math::Rect::new(5.0 - pad, -40.0 - pad, 25.0 + 2.0 * pad, 40.0 + 2.0 * pad);
	assert!(
		[extent.x - expected.x, extent.y - expected.y, extent.w - expected.w, extent.h - expected.h]
			.iter()
			.all(|d| d.abs() < 1e-3),
		"{extent:?}"
	);
	assert_eq!(tree.size, extent.size());
	let (outline_font, outline_glyph) = gid(&mut fonts, "SVG Test", "D", false);
	assert!(
		fonts
			.vector_color_svg(outline_font, outline_glyph, 50.0)
			.is_none()
	);
}

/// A COLR version 1 gradient maps through the glyph's transform once: glyph A
/// filled with a linear gradient from red at its ink's left edge to blue at
/// its right (the points' x doubled, halved again by the paint's brush
/// transform) turns from red to blue across the raster, rather than
/// shrinking to its end color around the origin.
#[cfg(not(coretext))]
#[test]
fn colr_gradients_span_the_glyph() {
	let mut fonts = fonts();
	let plain = std::fs::read(Path::new(FONTS).join("Excalifont-Regular.ttf")).unwrap();
	let style = TextStyle { families: vec![Family::Named("Excalifont".into())], ..sans(50.0) };
	let paragraph = layout(&mut fonts, &text("A", &style), None, &ParagraphStyle::default());
	let a = paragraph.lines[0].runs[0].glyphs[0].glyph;
	let ink = raster_50(&mut fonts, "Excalifont", "A", false);
	// Ink edges in font units at 50 px per em.
	let units = f32::from(units_per_em(&plain)) / 50.0;
	let x0 = (ink.left as f32 * units) as i16;
	let x1 = ((ink.left + ink.width as i32) as f32 * units) as i16;
	let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
	// Header (version 1, no version 0 records), the base glyph list 34
	// bytes in.
	let mut colr = 1u16.to_be_bytes().to_vec();
	colr.extend_from_slice(&[0; 12]);
	colr.extend_from_slice(&34u32.to_be_bytes());
	colr.extend_from_slice(&[0; 16]);
	// One base glyph, its paint after the record.
	colr.extend_from_slice(&1u32.to_be_bytes());
	colr.extend_from_slice(&a.to_be_bytes());
	colr.extend_from_slice(&10u32.to_be_bytes());
	let paint = colr.len();
	// PaintGlyph(A) of the PaintTransform after it.
	colr.extend_from_slice(&[10, 0, 0, 6]);
	colr.extend_from_slice(&a.to_be_bytes());
	// PaintTransform halving x: the gradient 31 bytes on, the affine 7.
	colr.extend_from_slice(&[12, 0, 0, 31, 0, 0, 7]);
	for v in [0.5, 0.0, 0.0, 1.0, 0.0, 0.0] {
		colr.extend_from_slice(&fixed(v));
	}
	// PaintLinearGradient from (2 x0, 0) to (2 x1, 0), rotation point
	// straight above the start; its color line 16 bytes on.
	colr.extend_from_slice(&[4, 0, 0, 16]);
	for v in [2 * x0, 0, 2 * x1, 0, 2 * x0, 1000] {
		colr.extend_from_slice(&v.to_be_bytes());
	}
	// Color line (pad): opaque palette 0 at 0, palette 1 at 1.
	colr.extend_from_slice(&[0, 0, 2, 0, 0, 0, 0, 0x40, 0, 0x40, 0, 0, 1, 0x40, 0]);
	// CPAL version 0: one palette, red and blue (BGRA) 14 bytes in.
	let cpal = [0, 0, 0, 2, 0, 1, 0, 2, 0, 0, 0, 14, 0, 0, 0, 0, 255, 255, 255, 0, 0, 255];
	let font = with_table(&with_table(&plain, *b"COLR", &colr), *b"CPAL", &cpal);
	fonts
		.add_face_data("COLR Test", font, (400.0, 400.0), false)
		.unwrap();
	let glyph = raster_50(&mut fonts, "COLR Test", "A", false);
	assert!(glyph.color);
	assert_eq!((glyph.left, glyph.top, glyph.height), (ink.left, ink.top, ink.height), "{glyph:?}");
	let half = |right: bool| {
		mean_opaque(
			glyph
				.data
				.as_chunks::<4>()
				.0
				.iter()
				.enumerate()
				.filter(|(i, _)| (*i as u32 % glyph.width >= glyph.width / 2) == right)
				.map(|(_, p)| p),
		)
	};
	let [r, _, b] = half(false);
	assert!(r > 2 * b, "left half {:?}", half(false));
	let [r, _, b] = half(true);
	assert!(b > 2 * r, "right half {:?}", half(true));

	// PaintComposite(Src) of the same paint on both sides. The pixels are
	// unchanged, but Src requires the full painter instead of vector fills.
	colr.splice(paint..paint, [32, 0, 0, 8, 1, 0, 0, 8]);
	let font = with_table(&with_table(&plain, *b"COLR", &colr), *b"CPAL", &cpal);
	fonts
		.add_face_data("Complex COLR Test", font, (400.0, 400.0), false)
		.unwrap();
	assert_color_raster_placement_50(&mut fonts, "Complex COLR Test", &glyph);
}

/// Preserved-space paragraph style in `direction`.
fn pre(direction: Direction) -> ParagraphStyle {
	ParagraphStyle { white_space: WhiteSpace::Pre, direction, ..ParagraphStyle::default() }
}

/// Glyph clusters of `paragraph`'s first line in visual order.
fn visual_clusters(paragraph: &Paragraph) -> Vec<u32> {
	paragraph.lines[0]
		.runs
		.iter()
		.flat_map(|run| run.glyphs.iter().map(|glyph| glyph.cluster))
		.collect()
}

#[test]
fn plain_text_stays_off_the_bidi_path() {
	let mut fonts = fonts();
	let plain = layout(&mut fonts, &text("Canvas 日本語", &sans(14.0)), None, &pre(Direction::Ltr));
	assert!(!plain.is_bidi() && !plain.is_rtl());
	let auto = layout(&mut fonts, &text("Canvas", &sans(14.0)), None, &pre(Direction::Auto));
	assert!(!auto.is_bidi());
}

#[test]
fn vertical_columns_wrap_and_hit_in_physical_space() {
	use stencil_text::{TextOrientation, WritingMode};

	let mut fonts = fonts();
	let items = text("ABC\nDEF", &sans(20.0));
	let mut para = pre(Direction::Ltr);
	para.writing_mode = WritingMode::VerticalRl;
	para.span_style.orientation = TextOrientation::Upright;
	let right = layout(&mut fonts, &items, None, &para);
	para.writing_mode = WritingMode::VerticalLr;
	let left = layout(&mut fonts, &items, None, &para);

	let boxes = |p: &Paragraph| p.selection_rects((7, 0), (7, 7));
	let r = boxes(&right);
	let l = boxes(&left);
	assert_eq!(r.len(), 2);
	assert_eq!(l.len(), 2);
	assert!(r[0].x > r[1].x && l[0].x < l[1].x);
	assert!(r[0].h > r[0].w && l[0].h > l[0].w);
	for p in [&right, &left] {
		for at in [0, 1, 2, 4, 5, 6, 7] {
			let caret = p.caret_rect(7, at, 0.0);
			assert_eq!(caret.h, 0.0);
			assert!(caret.w > 0.0);
			let center = caret.center();
			assert_eq!(p.hit(center.x, center.y), (7, at));
		}
	}

	para.white_space = WhiteSpace::Normal;
	para.overflow_wrap = OverflowWrap::Anywhere;
	let items = text("ABCDEF", &sans(20.0));
	let wrapped = layout(&mut fonts, &items, Some(l[0].h + 0.01), &para);
	assert_eq!(wrapped.lines.len(), 2);
	assert!(wrapped.max_content > wrapped.width && wrapped.min_content < wrapped.width);
}

#[test]
fn mixed_vertical_orientation_keeps_latin_advances_and_shapes_upright_text() {
	use stencil_text::{SpanStyle, TextOrientation, WritingMode};

	let mut fonts = fonts();
	let items = text("AB漢", &sans(22.0));
	let mut para = pre(Direction::Ltr);
	let horizontal = layout(&mut fonts, &items, None, &para);
	para.writing_mode = WritingMode::VerticalRl;
	let mixed = layout(&mut fonts, &items, None, &para);
	assert!(mixed.lines[0].runs.last().is_some_and(|run| run.upright));
	let latin = mixed.lines[0]
		.runs
		.iter()
		.take_while(|r| !r.upright)
		.map(|r| r.width)
		.sum::<f32>();
	let horizontal_latin = horizontal.caret(7, 2).0;
	assert!((latin - horizontal_latin).abs() < 0.02);
	para
		.span_styles
		.push((7, SpanStyle { orientation: TextOrientation::Upright, ..SpanStyle::default() }));
	let upright = layout(&mut fonts, &items, None, &para);
	assert!(upright.lines[0].runs.iter().all(|r| r.upright));
	assert!((upright.caret(7, 2).0 - latin).abs() > 0.25);
}

#[test]
fn glyph_positions_and_advances_survive_switching_direction_between_lines() {
	let mut fonts = fonts();
	let style = TextStyle { letter_spacing: 0.375, word_spacing: 1.25, ..sans(15.5) };
	let lines = ["AV 42", "אבג", "Z", "012345.89"];
	let para = pre(Direction::Ltr);
	let mixed = layout(&mut fonts, &text(&lines.join("\n"), &style), None, &para);
	assert!(mixed.is_bidi());
	assert_eq!(mixed.lines.len(), lines.len());
	let mut start = 0;
	for (line, value) in mixed.lines.iter().zip(lines) {
		let alone = layout(&mut fonts, &text(value, &style), None, &para);
		let mut runs = line.runs.clone();
		for run in &mut runs {
			run.text_range.start -= start;
			run.text_range.end -= start;
			let mut glyphs = run.glyphs.to_vec();
			for glyph in &mut glyphs {
				glyph.cluster -= start as u32;
			}
			run.glyphs = glyphs.into();
		}
		assert_eq!(runs, alone.lines[0].runs, "{value}");
		start += value.len() + 1;
	}
}

#[test]
fn rtl_paragraph_reads_right_to_left() {
	let mut fonts = fonts();
	// Hebrew alef, bet, gimel: two bytes each.
	let paragraph = layout(&mut fonts, &text("אבג", &sans(14.0)), None, &pre(Direction::Rtl));
	assert!(paragraph.is_bidi() && paragraph.is_rtl());
	assert_eq!(visual_clusters(&paragraph), [4, 2, 0]);
	let width = paragraph.lines[0].width;
	let x = |offset| paragraph.caret(7, offset).0;
	assert!((x(0) - width).abs() < 1e-3, "start {} of {width}", x(0));
	assert!(x(0) > x(2) && x(2) > x(4) && x(4) > x(6), "{:?}", [x(0), x(2), x(4), x(6)]);
	assert!(x(6).abs() < 1e-3, "end {}", x(6));
	let y = paragraph.lines[0].height * 0.5;
	assert_eq!(paragraph.hit(width - 0.5, y), (7, 0));
	assert_eq!(paragraph.hit(0.5, y), (7, 6));
	assert_eq!(paragraph.hit(x(2) + 0.5, y), (7, 2));
	assert_eq!(paragraph.hit(x(2) - 0.5, y), (7, 2));
	// Left moves forward through the text, right backward; the ends stop.
	assert_eq!(paragraph.visual_step(7, 0, false), Some((7, 2)));
	assert_eq!(paragraph.visual_step(7, 2, true), Some((7, 0)));
	assert_eq!(paragraph.visual_step(7, 6, false), None);
	assert_eq!(paragraph.visual_step(7, 0, true), None);
	assert_eq!(paragraph.line_bounds(0), Some(((7, 0), (7, 6))));
}

#[test]
fn mixed_text_reorders_only_the_right_to_left_run() {
	let mut fonts = fonts();
	// "abc " 0..4, Hebrew 4..10 (alef 4, bet 6, gimel 8), " def" 10..14.
	let paragraph =
		layout(&mut fonts, &text("abc אבג def", &sans(14.0)), None, &pre(Direction::Ltr));
	assert!(paragraph.is_bidi() && !paragraph.is_rtl());
	assert_eq!(visual_clusters(&paragraph), [0, 1, 2, 3, 8, 6, 4, 10, 11, 12, 13]);
	let x = |offset| paragraph.caret(7, offset).0;
	assert!(x(0) < x(3) && x(3) < x(8) && x(8) < x(6) && x(6) < x(4), "{:?}", [
		x(0),
		x(3),
		x(8),
		x(6),
		x(4)
	]);
	// Before alef and before the space after the Hebrew: both at its right
	// edge.
	assert!((x(4) - x(10)).abs() < 1e-3);
	assert!(x(10) < x(14));
	// Every right step moves right, passing the boundary's other offset.
	let steps: Vec<_> = [3, 8, 6, 4, 11]
		.iter()
		.map(|&from| paragraph.visual_step(7, from, true).map(|(_, at)| at))
		.collect();
	assert_eq!(steps, [Some(8), Some(6), Some(4), Some(11), Some(12)]);
	assert_eq!(paragraph.visual_step(7, 11, false), Some((7, 10)));
	assert_eq!(paragraph.visual_step(7, 10, false), Some((7, 6)));
	// "abc א" is visually split; the Hebrew word alone is one piece.
	assert_eq!(paragraph.selection_rects((7, 0), (7, 6)).len(), 2);
	let hebrew = paragraph.selection_rects((7, 10), (7, 4));
	assert_eq!(hebrew.len(), 1, "{hebrew:?}");
	assert!((hebrew[0].x + hebrew[0].w - x(4)).abs() < 1e-3);
	assert!((hebrew[0].x - x(3)).abs() > 1.0, "starts after the space");
}

#[test]
fn auto_direction_lays_arabic_out_right_to_left_around_latin() {
	let mut fonts = fonts();
	// Arabic seen, lam, alef, meem (8 bytes; lam-alef may ligate), a space,
	// then "abc" 9..12.
	let paragraph = layout(&mut fonts, &text("سلام abc", &sans(14.0)), None, &pre(Direction::Auto));
	assert!(paragraph.is_bidi() && paragraph.is_rtl());
	let x = |offset| paragraph.caret(7, offset).0;
	let width = paragraph.lines[0].width;
	assert!(x(9).abs() < 1e-3, "Latin starts at the left: {}", x(9));
	assert!(x(9) < x(12) && x(12) < x(8), "{:?}", [x(9), x(12), x(8)]);
	assert!(x(8) < x(6) && x(6) < x(4) && x(4) < x(2) && x(2) < x(0), "{:?}", [
		x(8),
		x(6),
		x(4),
		x(2),
		x(0)
	]);
	assert!((x(0) - width).abs() < 1e-3);
	let y = paragraph.lines[0].height * 0.5;
	assert_eq!(paragraph.hit(x(10) + 0.1, y), (7, 10), "inside the Latin run");
}

/// `text-fit` of `mode` over `lines`, up to `limit`.
fn fit(mode: FitMode, lines: FitLines, limit: Option<f32>) -> ParagraphStyle {
	ParagraphStyle { fit: Some(Fit { mode, lines, limit }), ..ParagraphStyle::default() }
}

/// Each line's glyph size (its first run's).
fn sizes(paragraph: &Paragraph) -> Vec<f32> {
	paragraph
		.lines
		.iter()
		.map(|line| line.runs[0].size)
		.collect()
}

/// `text-fit: shrink` scales a word too wide for the line box down until
/// it fits, keeping the breaks where they fell: consistently, every line by
/// that factor (the lines' heights with them); per line, only the line that
/// overflows. Lines that fit keep their size.
#[test]
fn shrink_fits_an_overflowing_word_without_rewrapping() {
	let mut fonts = fonts();
	let items = text("Supercalifragilistic is long", &mono(10.0));
	let plain = layout(&mut fonts, &items, Some(60.0), &ParagraphStyle::default());
	assert_eq!(plain.lines.len(), 2, "the word overflows its own line");
	let scale = 60.0 / plain.lines[0].width;
	assert!(scale < 1.0);

	let consistent =
		layout(&mut fonts, &items, Some(60.0), &fit(FitMode::Shrink, FitLines::Consistent, None));
	assert_eq!(consistent.lines.len(), 2, "breaks stay");
	assert!((consistent.lines[0].width - 60.0).abs() < 1e-3, "{}", consistent.lines[0].width);
	for size in sizes(&consistent) {
		assert!((size - 10.0 * scale).abs() < 1e-3, "{size}");
	}
	assert!((consistent.lines[1].width - plain.lines[1].width * scale).abs() < 1e-3);
	assert!(consistent.height < plain.height);

	let per_line =
		layout(&mut fonts, &items, Some(60.0), &fit(FitMode::Shrink, FitLines::PerLineAll, None));
	assert_eq!(sizes(&per_line)[1], 10.0, "a line that fits keeps its size");
	assert!((per_line.lines[0].width - 60.0).abs() < 1e-3);

	let floored = layout(
		&mut fonts,
		&items,
		Some(60.0),
		&fit(FitMode::Shrink, FitLines::Consistent, Some(0.8)),
	);
	assert!((sizes(&floored)[0] - 8.0).abs() < 1e-3, "the limit is the smallest factor");
}

/// `text-fit: grow` scales lines up to fill the line box, no further than
/// its limit; `per-line` leaves the last line as it is, and without a
/// definite width (intrinsic sizing) nothing scales.
#[test]
fn grow_fills_the_line_box_up_to_its_limit() {
	let mut fonts = fonts();
	let items = text("Canvas", &sans(14.0));
	let natural = layout(&mut fonts, &items, Some(200.0), &ParagraphStyle::default());
	let grown =
		layout(&mut fonts, &items, Some(200.0), &fit(FitMode::Grow, FitLines::Consistent, None));
	assert!((grown.lines[0].width - 200.0).abs() < 1e-3, "{}", grown.lines[0].width);
	assert!(grown.lines[0].height > natural.lines[0].height);

	let capped =
		layout(&mut fonts, &items, Some(200.0), &fit(FitMode::Grow, FitLines::Consistent, Some(1.5)));
	assert!((sizes(&capped)[0] - 21.0).abs() < 1e-3, "{:?}", sizes(&capped));

	let lines = text(LOREM, &sans(14.0));
	let per_line =
		layout(&mut fonts, &lines, Some(200.0), &fit(FitMode::Grow, FitLines::PerLine, None));
	assert!(per_line.lines.len() >= 3);
	assert_eq!(sizes(&per_line).last(), Some(&14.0), "the last line keeps its size");
	assert!((per_line.lines[0].width - 200.0).abs() < 1e-3);

	let intrinsic =
		layout(&mut fonts, &items, None, &fit(FitMode::Grow, FitLines::Consistent, None));
	assert_eq!(sizes(&intrinsic), [14.0]);
}

#[test]
fn rtl_lines_break_and_locate_logically() {
	let mut fonts = fonts();
	let para = ParagraphStyle { white_space: WhiteSpace::PreWrap, ..pre(Direction::Rtl) };
	// Hebrew 0..6, line break 6, "ab" 7..9.
	let paragraph = layout(&mut fonts, &text("אבג\nab", &sans(14.0)), None, &para);
	assert_eq!(paragraph.lines.len(), 2);
	assert_eq!(paragraph.line_bounds(0), Some(((7, 0), (7, 6))));
	assert_eq!(paragraph.line_bounds(1), Some(((7, 7), (7, 9))));
	// The end of the Hebrew line is its left edge; the next line's start is
	// before "a".
	let (end, y, _) = paragraph.caret(7, 6);
	assert!(end.abs() < 1e-3 && y == 0.0, "{end} {y}");
	let (start, y, _) = paragraph.caret(7, 7);
	assert_eq!(y, paragraph.lines[1].y);
	assert!(start < paragraph.caret(7, 9).0);
	// Going forward (left) off the first line lands on the second.
	assert_eq!(paragraph.visual_step(7, 6, false), Some((7, 7)));
}

/// `text` in `style` laid out `width` wide with `trim`.
fn trimmed(fonts: &mut FontSystem, style: &TextStyle, width: f32, trim: TextBoxTrim) -> Paragraph {
	layout(fonts, &text(LOREM, style), Some(width), &ParagraphStyle {
		trim,
		..ParagraphStyle::default()
	})
}

#[test]
fn text_box_trim_cuts_the_first_line_to_cap_height_and_the_last_to_the_baseline() {
	let mut fonts = fonts();
	let style = sans(14.0);
	let metrics = fonts.metrics(&style);
	let full = trimmed(&mut fonts, &style, 200.0, TextBoxTrim::default());
	let both = TextBoxTrim { start: Some(OverEdge::Cap), end: Some(UnderEdge::Alphabetic) };
	let cut = trimmed(&mut fonts, &style, 200.0, both);
	assert!(full.lines.len() >= 3, "{} lines", full.lines.len());
	assert_eq!(cut.lines.len(), full.lines.len());
	// The top is the first line's cap height above its baseline, the bottom
	// the last line's baseline.
	let start = full.lines[0].baseline - metrics.cap_height;
	assert_eq!(cut.lines[0].baseline, metrics.cap_height);
	assert_eq!(cut.height, cut.lines.last().unwrap().baseline);
	// Every line moves up by the start trim and keeps its whole line box,
	// carets with it.
	for (a, b) in full.lines.iter().zip(&cut.lines) {
		assert_eq!([b.y, b.height, b.baseline], [a.y - start, a.height, a.baseline - start]);
	}
	let (caret, cut_caret) = (full.caret(7, 0), cut.caret(7, 0));
	assert_eq!(cut_caret.1, caret.1 - start);
	assert_eq!(cut_caret.2, caret.2);

	// Only the start: the bottom keeps the last line's half-leading.
	let start_only = TextBoxTrim { start: Some(OverEdge::Cap), end: None };
	let top = trimmed(&mut fonts, &style, 200.0, start_only);
	assert_eq!(top.height, full.height - start);
	// Only the end, to the descent.
	let end_only = TextBoxTrim { start: None, end: Some(UnderEdge::Text) };
	let bottom = trimmed(&mut fonts, &style, 200.0, end_only);
	let last = full.lines.last().unwrap();
	assert_eq!(bottom.height, last.baseline + metrics.descent);
	assert_eq!(bottom.lines[0].baseline, full.lines[0].baseline);
	// `ex` trims to the x-height.
	let ex = TextBoxTrim { start: Some(OverEdge::Ex), end: None };
	assert_eq!(trimmed(&mut fonts, &style, 200.0, ex).lines[0].baseline, metrics.x_height);
}

#[test]
fn text_box_trim_to_text_edges_drops_the_outer_half_leading() {
	let mut fonts = fonts();
	let text_edges = TextBoxTrim { start: Some(OverEdge::Text), end: Some(UnderEdge::Text) };
	let style = sans(14.0);
	let metrics = fonts.metrics(&style);
	let content = metrics.ascent + metrics.descent;
	let full = trimmed(&mut fonts, &style, 200.0, TextBoxTrim::default());
	let cut = trimmed(&mut fonts, &style, 200.0, text_edges);
	// The lines between keep their leading; the outer halves go.
	let lines = full.lines.len() as f32;
	assert_eq!(full.height, lines * 21.0);
	assert_eq!(cut.height, (lines - 1.0) * 21.0 + content);
	assert_eq!(cut.lines[0].baseline, metrics.ascent);
	// A line box shorter than the content area grows to the edges.
	let tight = TextStyle { line_height: LineHeight::Number(0.5), ..style };
	let one = |fonts: &mut FontSystem, trim| {
		layout(fonts, &text("Canvas", &tight), None, &ParagraphStyle {
			trim,
			..ParagraphStyle::default()
		})
	};
	assert_eq!(one(&mut fonts, TextBoxTrim::default()).height, 7.0);
	let grown = one(&mut fonts, text_edges);
	assert_eq!(grown.height, content);
	assert_eq!(grown.lines[0].baseline, metrics.ascent);
}

#[test]
fn text_box_trim_cuts_to_the_root_font_not_a_taller_box() {
	let mut fonts = fonts();
	let style = sans(14.0);
	let metrics = fonts.metrics(&style);
	let mut items = text("A ", &style);
	items.push(InlineItem::Box {
		width:    10.0,
		height:   40.0,
		baseline: 40.0,
		align:    BoxAlign::Baseline,
		span:     8,
	});
	let both = TextBoxTrim { start: Some(OverEdge::Cap), end: Some(UnderEdge::Alphabetic) };
	let cut =
		layout(&mut fonts, &items, None, &ParagraphStyle { trim: both, ..ParagraphStyle::default() });
	// The box on the baseline reaches above the trimmed top.
	let close = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} != {b}");
	close(cut.height, metrics.cap_height);
	close(cut.lines[0].baseline, metrics.cap_height);
	close(cut.lines[0].boxes[0].y, metrics.cap_height - 40.0);
}

#[test]
fn trimmed_caret_boxes_follow_their_own_span_across_bidi_and_newlines() {
	let mut fonts = fonts();
	let items = [
		run("a", 0),
		InlineItem::Box {
			width:    12.0,
			height:   29.0,
			baseline: 21.0,
			align:    BoxAlign::Baseline,
			span:     1,
		},
		run("b\nc", 2),
	];
	let trim = TextBoxTrim { start: Some(OverEdge::Cap), end: Some(UnderEdge::Alphabetic) };
	for direction in [Direction::Ltr, Direction::Rtl] {
		let para = layout(&mut fonts, &items, None, &ParagraphStyle { trim, ..pre(direction) });
		let first = &para.lines[0];
		let chip = para.span_rects(1)[0];
		let left = para.span_rects(0)[0];
		let right = para.span_rects(2);
		let close = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{direction:?}: {a} != {b}");
		close(chip.y, first.boxes[0].y);
		close(chip.h, 29.0);
		close(left.y, right[0].y);
		close(left.h, right[0].h);
		assert!(left.y > chip.y);
		close(right[1].y - right[0].y, para.lines[1].baseline - first.baseline);
		assert_eq!(para.logical_stop_boxes(0).count(), 3, "no box for the line break");
		assert_eq!(para.logical_stop_boxes(1).collect::<Vec<_>>(), [(2, right[1])]);
	}
}

/// A span's box on a line is the union of its stops' boxes there, across
/// reordered runs, boxes of another height, forced breaks and letters set
/// so tight that they step back.
#[test]
fn span_boxes_unite_the_stops_of_each_run() {
	let mut fonts = fonts();
	let tight = InlineItem::Text {
		text:  "tight".into(),
		style: TextStyle { letter_spacing: -20.0, ..sans(14.0) },
		span:  3,
	};
	let items = [
		run("one שלום two", 0),
		InlineItem::Box {
			width:    12.0,
			height:   29.0,
			baseline: 21.0,
			align:    BoxAlign::Baseline,
			span:     1,
		},
		run("b\n\nשלום c", 2),
		// Of the run's own span: its box spans two heights.
		InlineItem::Box {
			width:    9.0,
			height:   31.0,
			baseline: 20.0,
			align:    BoxAlign::Baseline,
			span:     2,
		},
		tight,
		run(" and more words to wrap", 2),
	];
	let mut lines = 0;
	for direction in [Direction::Ltr, Direction::Rtl] {
		for width in [None, Some(90.0)] {
			let wrap = ParagraphStyle { white_space: WhiteSpace::PreWrap, ..pre(direction) };
			let para = layout(&mut fonts, &items, width, &wrap);
			for line in 0..para.lines.len() {
				let mut united: Vec<(u32, Rect)> = Vec::new();
				for (span, rect) in para.logical_stop_boxes(line) {
					match united.last_mut() {
						Some((last, all)) if *last == span => *all = all.union(&rect),
						_ => united.push((span, rect)),
					}
				}
				let boxes: Vec<_> = para.logical_span_boxes(line).collect();
				assert_eq!(boxes.len(), united.len(), "{direction:?} line {line}");
				for ((span, a), (other, b)) in boxes.into_iter().zip(united) {
					assert_eq!(span, other);
					let far = |a: f32, b: f32| (a - b).abs() > 1e-3;
					assert!(
						!(far(a.x, b.x) || far(a.y, b.y) || far(a.w, b.w) || far(a.h, b.h)),
						"{direction:?} line {line}: {a:?} != {b:?}"
					);
				}
				lines += 1;
			}
		}
	}
	assert!(lines > 4, "forced breaks made lines");
}

/// The bytes `paragraph`'s glyphs lie in, which hold nothing else: its runs
/// share one buffer.
fn glyph_bytes(paragraph: &Paragraph) -> std::ops::Range<usize> {
	let slices = || {
		let runs = paragraph.lines.iter().flat_map(|line| &line.runs);
		runs
			.filter(|run| !run.glyphs.is_empty())
			.map(|run| run.glyphs.as_ptr_range())
	};
	let start = slices().map(|s| s.start as usize).min().unwrap();
	let end = slices().map(|s| s.end as usize).max().unwrap();
	let held: usize = slices().map(|s| s.end as usize - s.start as usize).sum();
	assert_eq!(end - start, held, "the runs' glyphs lie apart");
	start..end
}

/// An ellipsis lies in the paragraph's glyph buffer and moves with its run,
/// aligned or reordered.
#[test]
fn ellipses_share_the_glyph_buffer_and_stand_in_their_run() {
	let mut fonts = fonts();
	for (source, direction) in [
		("some words too long to fit", Direction::Ltr),
		("some words שלום too long to fit", Direction::Ltr),
		("some words שלום too long to fit", Direction::Rtl),
	] {
		for at in [EllipsisAt::End, EllipsisAt::Middle] {
			for align in [Align::Left, Align::Center, Align::Right] {
				let para = ParagraphStyle {
					white_space: WhiteSpace::NoWrap,
					ellipsis: true,
					ellipsis_at: at,
					align,
					..pre(direction)
				};
				let cut = layout(&mut fonts, &[run(source, 0)], Some(100.5), &para);
				glyph_bytes(&cut);
				let mut runs = cut.lines[0].runs.iter();
				let mark = runs.find(|run| run.text_range.is_empty()).unwrap();
				assert_eq!(mark.glyphs.len(), 1);
				let off = mark.glyphs[0].x - mark.x;
				assert!(off.abs() < 1e-3, "{source} {direction:?} {at:?} {align:?}: off by {off}");
			}
		}
	}
}

/// Mapped offsets change in the one buffer the runs share, and only those of
/// the span.
#[test]
fn mapped_offsets_change_only_their_span_in_the_shared_buffer() {
	let mut fonts = fonts();
	let items = [run("one two three four ", 0), run("five six seven", 1)];
	let wrap = ParagraphStyle { white_space: WhiteSpace::PreWrap, ..pre(Direction::Ltr) };
	let plain = layout(&mut fonts, &items, Some(60.0), &wrap);
	assert!(plain.lines.len() > 2);
	let mut mapped = layout(&mut fonts, &items, Some(60.0), &wrap);
	let held = glyph_bytes(&mapped);
	mapped.map_offsets(0, |at| at * 3);
	assert_eq!(glyph_bytes(&mapped), held, "changed in place");
	let kept = mapped.clone();
	mapped.map_offsets(1, |at| at + 100);
	glyph_bytes(&mapped);
	for (line, (old, new)) in plain.lines.iter().zip(kept.lines.iter().zip(&mapped.lines)) {
		for (run, (old, new)) in line.runs.iter().zip(old.runs.iter().zip(&new.runs)) {
			let map = |at: usize, span| match span {
				0 => at * 3,
				_ => at + 100,
			};
			assert_eq!(new.text_range.start, map(run.text_range.start, run.span));
			for (glyph, (old, new)) in run.glyphs.iter().zip(old.glyphs.iter().zip(&new.glyphs)) {
				let cluster = map(glyph.cluster as usize, run.span) as u32;
				assert_eq!(*new, PlacedGlyph { cluster, ..*glyph });
				if run.span == 1 {
					assert_eq!(old, glyph, "a clone keeps its offsets");
				}
			}
		}
	}
}

/// Under a device scale text lays out as Blink does under zoom-for-DSF:
/// Geist 13px at `line-height: 1.3` has ascent 13.065 and descent 3.835 px.
/// At 1x they round to 13 and 4 and the -0.1 px leading floors to -1 above:
/// the baseline sits 12 px down. At 2x they round to 26 and 8 device px and
/// the half-leading floors to -1 device px: 12.5 px down, where Chrome on a
/// Retina display puts it. Going back to 1x lays out as before.
#[test]
fn line_struts_round_in_device_px() {
	let mut fonts = fonts();
	let style = TextStyle { line_height: LineHeight::Number(1.3), ..sans(13.0) };
	let items = text("Worked 12s", &style);
	let baseline = |fonts: &mut FontSystem| {
		let paragraph = layout(fonts, &items, None, &ParagraphStyle::default());
		let line = &paragraph.lines[0];
		(line.baseline - line.y, line.height)
	};
	let at_1x = baseline(&mut fonts);
	assert_eq!(at_1x, (12.0, 16.90625));
	let generation = fonts.cascade_generation();
	fonts.set_device_scale(2.0);
	assert_ne!(fonts.cascade_generation(), generation, "a new scale lays text out again");
	let metrics = fonts.metrics(&style);
	assert_eq!((metrics.ascent, metrics.descent), (13.0, 4.0));
	assert_eq!(baseline(&mut fonts), (12.5, 16.898438));
	fonts.set_device_scale(1.0);
	assert_eq!(baseline(&mut fonts), at_1x);
}

/// Metrics round to the nearest device px: Geist's 1.005 em ascent at 14.5
/// px (14.5725 px) is 15 px at 1x but 14.5 at 2x, as Chrome rounds it at
/// the zoomed 29 px size.
#[test]
fn font_metrics_round_to_device_px() {
	let mut fonts = fonts();
	let style = sans(14.5);
	assert_eq!(fonts.metrics(&style).ascent, 15.0);
	fonts.set_device_scale(2.0);
	assert_eq!(fonts.metrics(&style).ascent, 14.5);
}
