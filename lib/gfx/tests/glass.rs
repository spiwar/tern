//! Pixel regressions for liquid glass ([`Glass`]): the measured tone of its
//! face, regions batched into one atlas keeping their own shapes (with
//! vibrant ink inside too), the lens along the edge reading inward, and
//! unformed glass changing nothing.

use stencil_color::Rgba;
use stencil_gfx::*;

use super::test_gpu;

struct NoGlyphs;
impl GlyphSource for NoGlyphs {
	fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
		None
	}
}

/// A capsule over `rect`.
fn capsule(rect: Rect) -> ShapeSet {
	let radius = rect.w.min(rect.h) * 0.5;
	ShapeSet::new(vec![Shape { rect, radii: Radii::all(radius), exponent: 2.0 }], 0.0)
}

/// `glass` over each of `rects` (capsules), on `backdrop`.
fn scene(backdrop: impl FnOnce(&mut Scene), glass: Glass, rects: &[Rect]) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	backdrop(&mut scene);
	for &rect in rects {
		let mut layer = Layer::new(rect);
		layer.shape = Some(capsule(rect));
		layer.backdrop = vec![Filter::Glass(glass)];
		scene.push_layer(layer);
		scene.pop_layer();
	}
	scene
}

fn draw(scene: &Scene, width: u32, height: u32) -> Image {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	renderer.render_to_image(&gpu, scene, &mut NoGlyphs, width, height, 1.0, Rgba::TRANSPARENT)
}

fn flat(color: Rgba) -> impl FnOnce(&mut Scene) {
	move |scene: &mut Scene| {
		scene.fill(Rect::new(0.0, 0.0, 400.0, 120.0), Radii::ZERO, &Paint::Solid(color));
	}
}

fn near(actual: u8, expected: f32) {
	assert!((f32::from(actual) - expected).abs() <= 3.0, "{actual} != {expected}");
}

/// Regular glass tones a flat backdrop as iOS's measured in-app glass does:
/// light 132.5 + 0.502 x, dark 31.72 + 254.40 x - 101.01 x² (x = input / 255)
/// up to small dark glass's cap of .6 (153).
#[cfg_attr(not(target_os = "macos"), test)]
fn regular_glass_tones_flat_backdrops_as_measured() {
	let rect = Rect::new(40.0, 30.0, 80.0, 48.0);
	for (dark, black, white) in [(false, 132.5, 255.0), (true, 31.72, 153.0)] {
		let glass = Glass::new(0.5, dark);
		let over_black = draw(&scene(flat(Rgba::BLACK), glass, &[rect]), 160, 110);
		let over_white = draw(&scene(flat(Rgba::WHITE), glass, &[rect]), 160, 110);
		near(over_black.pixel(80, 54).0[0], black);
		near(over_white.pixel(80, 54).0[0], white);
		assert_eq!(over_black.pixel(10, 10).0[0], 0, "outside the glass is the backdrop");
	}
}

/// Glass regions far apart share one atlas and its blur, each toned from
/// its own backdrop through its own shape.
#[cfg_attr(not(target_os = "macos"), test)]
fn batched_glass_keeps_each_region() {
	let rects = [Rect::new(60.0, 36.0, 80.0, 48.0), Rect::new(260.0, 36.0, 80.0, 48.0)];
	let image = draw(&scene(halves, Glass::new(0.5, true), &rects), 400, 120);
	near(image.pixel(100, 60).0[0], 31.72);
	near(image.pixel(300, 60).0[0], 153.0);
	assert_eq!(image.pixel(150, 60).0[0], 0, "between them the backdrop is untouched");
}

/// Along the edge the glass shows the backdrop from further in: a stripe
/// 0.55 of the band inside a capsule's end shows at the rim, where without
/// the lens the black under the rim would.
#[cfg_attr(not(target_os = "macos"), test)]
fn lens_shows_the_backdrop_from_further_in() {
	// Height 40: corner radius 20, band 12, the stripe at depth 6.6.
	let rect = Rect::new(40.0, 40.0, 120.0, 40.0);
	let stripe = |scene: &mut Scene| {
		flat(Rgba::BLACK)(scene);
		scene.fill(Rect::new(45.6, 0.0, 2.0, 120.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	};
	let image = draw(&scene(stripe, Glass::new(0.0, false), &[rect]), 200, 120);
	let rim = image.pixel(43, 60).0[0];
	let inside = image.pixel(52, 60).0[0];
	assert!(rim > inside.saturating_add(30), "rim {rim} shows the stripe; inside {inside}");
}

/// Black on the left, white on the right of a 400 × 120 page.
fn halves(scene: &mut Scene) {
	scene.fill(Rect::new(0.0, 0.0, 200.0, 120.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	scene.fill(Rect::new(200.0, 0.0, 200.0, 120.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
}

/// Dark glass over each of `rects` on [`halves`], a bar of ink in each drawn
/// through the layer `ink` makes of its bounds.
fn inked(rects: &[Rect], ink: impl Fn(Rect) -> Layer) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	halves(&mut scene);
	for &rect in rects {
		let mut layer = Layer::new(rect);
		layer.shape = Some(capsule(rect));
		layer.backdrop = vec![Filter::Glass(Glass::new(0.5, true))];
		scene.push_layer(layer);
		let bar = Rect::new(rect.x + 24.0, rect.y + 20.0, rect.w - 48.0, 8.0);
		scene.push_layer(ink(bar));
		scene.fill(bar, Radii::all(2.5), &Paint::Solid(Rgba::new(0.0, 0.4, 0.9, 0.85)));
		scene.pop_layer();
		scene.pop_layer();
	}
	scene
}

fn vibrant(level: VibrancyLevel, dark: bool) -> impl Fn(Rect) -> Layer {
	move |bounds| {
		let mut layer = Layer::new(bounds);
		layer.vibrancy = Some(Vibrancy { level, dark });
		layer
	}
}

/// Glasses holding vibrant ink blur their backdrops together when they lie
/// apart, and draw what each draws alone.
#[cfg_attr(not(target_os = "macos"), test)]
fn glasses_with_vibrant_ink_share_a_blur() {
	let gpu = test_gpu::device().unwrap();
	let render = |rects: &[Rect]| {
		let mut renderer = Renderer::new(&gpu);
		let scene = inked(rects, vibrant(VibrancyLevel::Secondary, true));
		let image =
			renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 400, 120, 1.0, Rgba::TRANSPARENT);
		(image, renderer.frame_timings().passes)
	};
	let [left, right] = [Rect::new(60.0, 36.0, 80.0, 48.0), Rect::new(260.0, 36.0, 80.0, 48.0)];
	let (both, passes) = render(&[left, right]);
	let (only_left, alone) = render(&[left]);
	let (only_right, _) = render(&[right]);
	for y in 0..120 {
		for x in 0..400 {
			let alone = if x < 200 { &only_left } else { &only_right };
			let (a, b) = (both.pixel(x, y).0, alone.pixel(x, y).0);
			assert!(a.iter().zip(b).all(|(&a, b)| a.abs_diff(b) <= 1), "{x},{y}: {a:?} != {b:?}");
		}
	}
	assert!(alone > 0 && 2 * passes < 3 * alone, "{passes} passes for two, {alone} for one");
}

/// Glass holding vibrant ink over such glass shows the glass below, not the
/// page both lie on.
#[cfg_attr(not(target_os = "macos"), test)]
fn vibrant_glass_over_glass_shows_the_glass_below() {
	let below = Rect::new(20.0, 10.0, 160.0, 100.0);
	let above = Rect::new(60.0, 36.0, 80.0, 48.0);
	let ink = vibrant(VibrancyLevel::Primary, true);
	let page = draw(&inked(&[above], &ink), 400, 120).pixel(100, 76).0[0];
	let glass = draw(&inked(&[below, above], &ink), 400, 120)
		.pixel(100, 76)
		.0[0];
	assert!(glass > page + 10, "{glass} over glass, {page} over the black page");
}

/// Light primary ink is black on any backdrop: painting it black without
/// reading the backdrop draws the same.
#[cfg_attr(not(target_os = "macos"), test)]
fn black_ink_draws_what_reading_the_backdrop_does() {
	let rects = [Rect::new(60.0, 36.0, 80.0, 48.0), Rect::new(260.0, 36.0, 80.0, 48.0)];
	let light = Vibrancy { level: VibrancyLevel::Primary, dark: false };
	assert!(light.is_black());
	let read = draw(&inked(&rects, vibrant(light.level, light.dark)), 400, 120);
	let painted = |bounds| {
		let mut layer = Layer::new(bounds);
		layer.filters = vec![Filter::BLACK_INK];
		layer
	};
	let painted = draw(&inked(&rects, painted), 400, 120);
	for (i, (a, b)) in read.pixels.iter().zip(&painted.pixels).enumerate() {
		let same = a.0.iter().zip(b.0).all(|(&a, b)| a.abs_diff(b) <= 1);
		assert!(same, "pixel {} {}: {a:?} != {b:?}", i % 400, i / 400);
	}
}

/// Unformed glass leaves the backdrop as it is.
#[cfg_attr(not(target_os = "macos"), test)]
fn unformed_glass_changes_nothing() {
	let glass = Glass { amount: 0.0, ..Glass::new(0.5, false) };
	let image =
		draw(&scene(flat(Rgba::BLACK), glass, &[Rect::new(40.0, 30.0, 80.0, 48.0)]), 160, 110);
	assert_eq!(image.pixel(80, 54).0, [0, 0, 0, 255]);
}

test_gpu::batch!(shared_device_regressions:
	regular_glass_tones_flat_backdrops_as_measured,
	batched_glass_keeps_each_region,
	lens_shows_the_backdrop_from_further_in,
	glasses_with_vibrant_ink_share_a_blur,
	vibrant_glass_over_glass_shows_the_glass_below,
	black_ink_draws_what_reading_the_backdrop_does,
	unformed_glass_changes_nothing,
);
