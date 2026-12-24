//! `-stencil-vibrancy: none | primary | secondary | tertiary` (inherited,
//! initial `none`): text and icon ink that takes its color from the glass
//! under it, like Apple's backdrop-aware `vibrantColorMatrix` for labels on
//! Liquid Glass.
//!
//! Under glass, meaning an element with a `backdrop-filter` (the element
//! itself or an ancestor), an element whose vibrancy is not `none` paints its
//! text and its inline SVG as one layer ([`gfx::Layer::vibrancy`]). That layer
//! keeps only the ink's alpha: glyph and icon coverage times the alpha of the
//! ink's color. Each pixel's color is the processed backdrop under it, plus a
//! bias per channel, clamped. The processed backdrop is the glass's filtered
//! backdrop under its fill, plus whatever the glass painted before the ink.
//!
//! | `-stencil-vibrancy` | light | dark |
//! | --- | --- | --- |
//! | `primary` | −1.0 | +0.95 |
//! | `secondary` | −0.55 | +0.55 |
//! | `tertiary` | −0.3 | +0.3 |
//!
//! In the light appearance, primary ink is black wherever it is opaque: its
//! layer is painted black ([`gfx::Filter::BLACK_INK`]) and reads nothing. A
//! translucent ink (Apple's label color is black at 85%) lets a trace of the
//! backdrop's hue through. The lighter tiers keep more of the backdrop: a dark
//! or mid gray tinted by what lies under the glass. In the dark appearance,
//! ink lifts toward white. The appearance is the glass's. It is dark when the
//! glass's used `color-scheme` is dark or when the glass matches
//! `:-stencil-backdrop-dark` (a sensing glass, `-stencil-backdrop-sense:
//! auto`); otherwise it is light. A flip of `:-stencil-backdrop-dark` repaints
//! the vibrant ink under that glass even when no rule tests it.
//!
//! ```css
//! .bar { backdrop-filter: blur(5px) saturate(1.2); -stencil-backdrop-sense: auto; }
//! .bar { color: rgb(0 0 0 / 85%); -stencil-vibrancy: primary; }
//! .bar .count { -stencil-vibrancy: secondary; }
//! .bar .badge { -stencil-vibrancy: none; color: var(--accent); }
//! ```
//!
//! Vibrant ink keeps only its color's alpha. Colored ink (an accent, a status)
//! sets `-stencil-vibrancy: none`. The element holding the inline content (the
//! block, not a span inside it) decides for all of that content. Inline
//! elements follow it, so a colored span sits in a block that is not vibrant.
//! Color glyphs (emoji) paint in duotone ([`duotone`]): their luminance
//! becomes ink coverage, so an emoji keeps its tones in the glass's ink
//! instead of turning into a silhouette.
//!
//! # Fallback
//!
//! The element paints its text and icons in its own `color`, as with `none`,
//! when:
//! - no element from it up through its ancestors has a `backdrop-filter`, so
//!   nothing is glass (a hidden glass paints no backdrop and does not count);
//! - it sits on a fill rather than on the glass: the element itself or one
//!   between it and the glass paints a background color at least half opaque or
//!   any background image or gradient (a selected segment's thumb, a filled
//!   button, an opaque chip). The glass's own fill is part of the material and
//!   does not count, nor does a background clipped to the text;
//! - Reduce Transparency is on (glass falls back to opaque materials) or
//!   Increase Contrast is on;
//! - its layer lies outside what the renderer can read (it misses the target it
//!   composites into).
//!
//! The renderer reads the backdrop with render passes alone, so vibrancy
//! works on every backend: Metal, Direct3D 11, Vulkan, OpenGL and WebGPU. In
//! the browser, a sensing glass never matches `:-stencil-backdrop-dark` (no
//! sense is read back there), so it keeps its `color-scheme`'s appearance.
//!
//! # Limits
//!
//! The glass's raster starts with its filtered backdrop only when the glass
//! moves and scales without rotating, skewing, flipping or projecting, and
//! has no `filter` of its own. Otherwise the ink reads only what the glass
//! paints itself (its fill and content), without the backdrop. Under glass
//! with an opacity below 1 over a translucent window, the face it then shows
//! differs slightly from the plain glass's.

use crate::{
	ComputedStyle, Document, ElementState, NodeId,
	css::{Image, Keyword, Property, Scheme, Value},
	gfx,
};

/// The vibrant ink element `node` (styled `style`) paints its text and
/// icons in, or `None` for its own `color`.
pub fn of(doc: &Document, node: NodeId, style: &ComputedStyle) -> Option<gfx::Vibrancy> {
	let level = match style.keyword(Property::StencilVibrancy)? {
		Keyword::Primary => gfx::VibrancyLevel::Primary,
		Keyword::Secondary => gfx::VibrancyLevel::Secondary,
		Keyword::Tertiary => gfx::VibrancyLevel::Tertiary,
		_ => return None,
	};
	if doc.reduces_transparency() || doc.increased_contrast {
		return None;
	}
	// The nearest glass, unless the ink sits on a fill of its own first.
	let mut glass = None;
	for a in doc.inclusive_ancestors(node) {
		let style = &doc.node(a).style.computed;
		if is_glass(style) {
			glass = Some(a);
			break;
		}
		if fills(style) {
			return None;
		}
	}
	let glass = doc.node(glass?);
	let dark = glass.style.computed.scheme() == Scheme::Dark
		|| glass.element_state.contains(ElementState::BACKDROP_DARK);
	Some(gfx::Vibrancy { level, dark })
}

/// Ink coverage of the lightest parts of a color glyph in the light
/// appearance (the darkest in the dark one), so a white emoji keeps its shape.
const DUOTONE_FLOOR: f32 = 0.2;

/// The layer a run of color glyphs (emoji) paints through inside vibrant ink
/// `ink`, on its texel grid: it turns their colors into ink coverage by
/// luminance, darker parts drawing more ink in the light appearance and
/// lighter parts in the dark one, so the ink shows the emoji's own tones.
pub(super) fn duotone(ink: &gfx::Layer) -> gfx::Layer {
	// Straight RGB to the coverage each tone draws; luminance-to-alpha then
	// weighs it by the glyph's alpha.
	let (gain, bias) = if ink.vibrancy.is_some_and(|v| v.dark) {
		(1.0 - DUOTONE_FLOOR, DUOTONE_FLOOR)
	} else {
		(DUOTONE_FLOOR - 1.0, 1.0)
	};
	let row = |channel: usize| {
		let mut row = [0.0, 0.0, 0.0, 0.0, bias];
		row[channel] = gain;
		row
	};
	let mut layer = gfx::Layer::new(ink.bounds);
	layer.raster_scale = ink.raster_scale;
	layer.raster_offset = ink.raster_offset;
	layer.raster_hold = ink.raster_hold;
	layer.filters = vec![
		gfx::Filter::ColorMatrix([row(0), row(1), row(2), [0.0, 0.0, 0.0, 1.0, 0.0]]),
		gfx::Filter::LuminanceToAlpha,
	];
	layer
}

/// Whether `style` makes its element glass: a visible backdrop filter.
fn is_glass(style: &ComputedStyle) -> bool {
	!super::convert::filter_list(style, Property::BackdropFilter).is_empty()
		&& !super::convert::hidden(style)
}

/// Whether `style` paints a fill that ink on it sits on instead of the
/// glass: a solid background color at least half opaque, or any background
/// image (a gradient, a URL) not clipped to the text.
fn fills(style: &ComputedStyle) -> bool {
	if super::background::clips_to_text(style) {
		return false;
	}
	let image = match style.get(Property::BackgroundImage) {
		Value::Images(list) => list.iter().any(|i| *i != Image::None),
		_ => false,
	};
	image || style.color(Property::BackgroundColor).a() >= 0.5
}

/// Repaints the vibrant ink under `glass`, whose `:-stencil-backdrop-dark`
/// just flipped: its appearance follows the flag whether or not a rule
/// tests it.
pub fn appearance_changed(doc: &mut Document, glass: NodeId) {
	let mut stack = vec![glass];
	let mut vibrant = Vec::new();
	while let Some(id) = stack.pop() {
		let n = doc.node(id);
		if n.is_text() {
			continue;
		}
		if n
			.style
			.computed
			.keyword(Property::StencilVibrancy)
			.is_some_and(|k| k != Keyword::None)
		{
			vibrant.push(id);
		}
		stack.extend(n.children.iter().copied());
	}
	for id in vibrant {
		doc.mark_repaint(id);
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgba;

	use crate::{Document, Tag, gfx};

	/// Glass over a red page, its text black (at 85% in the light) and
	/// vibrant (primary).
	const PAGE: &str = "body{margin:0;background:#f00}
		.glass{position:absolute;left:0;top:0;width:240px;height:80px;
			backdrop-filter:blur(2px);background:rgb(255 255 255/22%);
			color:rgb(0 0 0/85%);-stencil-vibrancy:primary;
			font-size:64px;line-height:80px;font-weight:900}
		.dark{color-scheme:dark;color:#000}";

	/// The glass's pixels (inside its box, off its edges), the glass dark
	/// or light, showing `text` (emoji in Twemoji).
	fn glass(gpu: &gfx::Gpu, dark: bool, text: &str) -> Vec<[u8; 3]> {
		let mut renderer = gfx::Renderer::new(gpu);
		let mut doc = Document::new();
		let twemoji = std::fs::read("../text/tests/fixtures/web/Twemoji.ttf").unwrap();
		doc.fonts.set_emoji_face("Twemoji", twemoji).unwrap();
		let errors = doc.add_sheet("t.css", PAGE);
		assert!(errors.is_empty(), "{errors:?}");
		doc.set_viewport(240.0, 80.0, 1.0);
		let glass = doc.create(Tag::Div);
		doc.add_class(glass, "glass");
		if dark {
			doc.add_class(glass, "dark");
		}
		let body = doc.body();
		doc.append(body, glass);
		doc.append_text(glass, text);
		doc.update(0.0);
		doc.scene(gpu, &mut renderer);
		let (scene, glyphs) = doc.last_frame();
		let image = renderer.render_to_image(gpu, scene, glyphs, 240, 80, 1.0, Rgba::WHITE);
		let mut pixels = Vec::new();
		for y in 8..72 {
			for x in 8..232 {
				let [r, g, b, _] = image.pixel(x, y).0;
				pixels.push([r, g, b]);
			}
		}
		pixels
	}

	/// A label on an opaque chip inside the glass sits on the chip, not the
	/// glass: it keeps its own color (no vibrant pass), while the vibrant
	/// label beside it on the glass resolves.
	#[test]
	fn ink_on_an_opaque_fill_keeps_its_color() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"t.css",
			".glass{backdrop-filter:blur(2px);-stencil-vibrancy:primary}
			.chip{background:#fff}
			.tint{background:rgb(255 255 255/30%)}
			.ramp{background:linear-gradient(#fff,#eee)}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let glass = doc.create(Tag::Div);
		doc.add_class(glass, "glass");
		let body = doc.body();
		doc.append(body, glass);
		let el = |doc: &mut Document, parent, class: &str| {
			let n = doc.create(Tag::Div);
			doc.add_class(n, class);
			doc.append(parent, n);
			n
		};
		let bare = el(&mut doc, glass, "label");
		let chip = el(&mut doc, glass, "chip");
		let on_chip = el(&mut doc, chip, "label");
		let tint = el(&mut doc, glass, "tint");
		let on_tint = el(&mut doc, tint, "label");
		let ramp = el(&mut doc, glass, "ramp");
		doc.update(0.0);
		let of = |n| super::of(&doc, n, &doc.node(n).style.computed);
		assert!(of(bare).is_some(), "on the glass");
		assert!(of(glass).is_some(), "the glass's own fill is the material");
		assert_eq!(of(on_chip), None, "on an opaque chip");
		assert_eq!(of(chip), None, "the chip's own text sits on it");
		assert!(of(on_tint).is_some(), "a faint tint is still glass");
		assert_eq!(of(ramp), None, "on a gradient");
	}

	/// The glass's face: its most common pixel (most of it shows no ink).
	fn face(pixels: &[[u8; 3]]) -> [u8; 3] {
		let mut counts = stencil_hash::HashMap::default();
		for p in pixels {
			*counts.entry(*p).or_insert(0_u32) += 1;
		}
		counts
			.into_iter()
			.max_by_key(|&(_, n)| n)
			.map(|(p, _)| p)
			.unwrap()
	}

	fn luminance([r, g, b]: [u8; 3]) -> u32 {
		2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b)
	}

	/// Vibrant ink over glass above red: in the light appearance darker than
	/// the face with a red cast (the backdrop shows through the 85% ink); in
	/// the dark one near white, though the ink's own color is black.
	#[test]
	fn vibrant_text_takes_its_color_from_the_glass() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let light = glass(&gpu, false, "MMMM");
		let face = face(&light);
		assert!(face[0] > 200 && face[1] < 120, "a red face: {face:?}");
		let ink = light.iter().copied().min_by_key(|&p| luminance(p)).unwrap();
		assert!(luminance(ink) * 4 < luminance(face), "ink {ink:?} darker than the face {face:?}");
		assert!(ink[0] >= ink[1] + 12 && ink[0] >= ink[2] + 12, "ink {ink:?} keeps a red cast");
		let dark = glass(&gpu, true, "MMMM");
		let ink = dark.iter().copied().max_by_key(|&p| luminance(p)).unwrap();
		assert!(ink.iter().all(|&c| c >= 240), "ink {ink:?} near white over the red glass");
	}

	/// An emoji in vibrant text paints in duotone: in the glass's ink, not
	/// its own colors, and in its tones, not as a silhouette. Over the light
	/// glass, Twemoji's yellow grin shows no yellow, and its face (light)
	/// draws less ink than its eyes and mouth (dark).
	#[test]
	fn color_glyphs_paint_in_duotone() {
		let Ok(gpu) = gfx::Gpu::new() else {
			eprintln!("no GPU; skipping");
			return;
		};
		let pixels = glass(&gpu, false, "😀");
		let face = face(&pixels);
		assert!(
			pixels
				.iter()
				.all(|&[_, g, b]| g <= face[1] + 8 && b <= face[2] + 8),
			"no pixel off the glass's hue (face {face:?})"
		);
		// Luminance in percent of the face's: the eyes and mouth land near
		// a third, the face near two thirds; a silhouette all near a sixth.
		let (dark, mid) = pixels.iter().fold((0, 0), |(dark, mid), &p| {
			let l = luminance(p) * 100 / luminance(face);
			(dark + u32::from(l < 45), mid + u32::from((55..85).contains(&l)))
		});
		assert!(dark > 0, "the eyes and mouth draw dark ink");
		assert!(mid > 2 * dark, "the face draws a lighter tone: {mid} mid, {dark} dark");
	}
}
