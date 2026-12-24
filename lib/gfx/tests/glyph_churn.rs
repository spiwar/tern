//! Glyph pixels survive font-key churn, atlas eviction and retained layers.

use std::sync::Arc;

use stencil_color::{Rgba, Rgba8};
use stencil_gfx::{
	AtlasGeometry, Fragment, FragmentId, GlyphFormat, GlyphImage, GlyphInstance, GlyphKey,
	GlyphSource, Image, Layer, Paint, Rect, Renderer, Scene,
};
use stencil_math::{Mat4, Size, Vec3};

use super::test_gpu;

struct Glyphs;

const INKLESS: GlyphKey = GlyphKey(u64::MAX);

fn key(font: u32, glyph: u32) -> GlyphKey {
	GlyphKey((u64::from(font) << 32) | (u64::from(glyph) << 8) | u64::from(font & 3))
}

const fn metrics(key: GlyphKey) -> (u32, u32, i32, i32, bool) {
	let font = (key.0 >> 32) as u32;
	let glyph = ((key.0 >> 8) & 0xffff) as u32;
	let width = 5 + glyph % 4;
	let height = 5 + font % 4;
	(
		width,
		height,
		(glyph % 5) as i32 - 2,
		(height + (font >> 2) % 3) as i32,
		!glyph.is_multiple_of(2),
	)
}

const fn ink(key: GlyphKey, x: u32, y: u32) -> bool {
	(x * 3 + y * 5 + (key.0 >> 32) as u32 + ((key.0 >> 8) & 0xffff) as u32) % 7 < 3
}

impl GlyphSource for Glyphs {
	fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
		if key == INKLESS {
			return None;
		}
		let (width, height, left, top, color) = metrics(key);
		let mut data = Vec::new();
		for y in 0..height {
			for x in 0..width {
				let alpha = if ink(key, x, y) { 255 } else { 0 };
				if color {
					data.extend_from_slice(&[0, 0, 0, alpha]);
				} else {
					data.push(alpha);
				}
			}
		}
		let format = if color {
			GlyphFormat::Color
		} else {
			GlyphFormat::Mask
		};
		Some(GlyphImage { width, height, left, top, data, format })
	}
}

/// The first glyph of each format replaces only its own 1×1 binding.
/// Releasing even a single page must let the same keys draw again.
#[cfg_attr(not(target_os = "macos"), test)]
fn glyph_pages_follow_ink_and_regrow_after_release() {
	let gpu = test_gpu::device().expect("GPU device");
	let geometry = AtlasGeometry { page: 16, mono_pages: 2, color_pages: 2 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	let page = u64::from(geometry.page).pow(2);
	let draw = |renderer: &mut Renderer, glyphs: &[GlyphInstance]| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.glyphs(glyphs, &Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0)));
		renderer.render_to_image(&gpu, &scene, &mut Glyphs, 20, 8, 1.0, Rgba::WHITE)
	};
	// Both bitmaps have ink at their top left. Only the A8 one takes the paint.
	let glyphs = [GlyphInstance { key: key(0, 0), x: 4.0, y: 6.0 }, GlyphInstance {
		key: key(0, 1),
		x:   12.0,
		y:   6.0,
	}];
	assert_eq!(renderer.memory(0).glyphs, 1 + 4);
	let empty = draw(&mut renderer, &[GlyphInstance { key: INKLESS, x: 4.0, y: 6.0 }]);
	assert_eq!(empty.pixel(2, 1), Rgba8([255; 4]));
	assert_eq!(renderer.memory(0).glyphs, 1 + 4);

	let mono = draw(&mut renderer, &glyphs[..1]);
	assert_eq!(mono.pixel(2, 1), Rgba8([255, 0, 0, 255]));
	assert_eq!(mono.pixel(11, 1), Rgba8([255; 4]));
	assert_eq!(renderer.memory(0).glyphs, page + 4);

	let mixed = draw(&mut renderer, &glyphs);
	assert_eq!(mixed.pixel(2, 1), Rgba8([255, 0, 0, 255]));
	assert_eq!(mixed.pixel(11, 1), Rgba8([0, 0, 0, 255]));
	assert_eq!(renderer.memory(0).glyphs, page * 5);

	renderer.release_unseen(&gpu);
	assert_eq!(renderer.memory(0).glyphs, 1 + 4);
	let color = draw(&mut renderer, &glyphs[1..]);
	assert_eq!(color.pixel(2, 1), Rgba8([255; 4]));
	assert_eq!(color.pixel(11, 1), Rgba8([0, 0, 0, 255]));
	assert_eq!(renderer.memory(0).glyphs, 1 + page * 4);
	assert_eq!(draw(&mut renderer, &glyphs).pixels, mixed.pixels);
	assert_eq!(renderer.memory(0).glyphs, page * 5);
}

/// The first page starts with its top rows alone and grows in place, before
/// any other page is added: glyphs placed while it was short, and a
/// retained canvas drawing them, keep their pixels.
#[cfg_attr(not(target_os = "macos"), test)]
fn a_short_first_page_grows_in_place() {
	let gpu = test_gpu::device().expect("GPU device");
	let geometry = AtlasGeometry { page: 512, mono_pages: 2, color_pages: 1 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	let run = |glyphs: &[GlyphInstance]| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.glyphs(glyphs, &Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0)));
		scene
	};
	let first: Vec<_> = (0..4)
		.map(|glyph| GlyphInstance { key: key(0, glyph), x: (4 + glyph * 10) as f32, y: 8.0 })
		.collect();
	let area = Rect::new(0.0, 0.0, 48.0, 12.0);
	let kept = Arc::new(Fragment {
		id:      FragmentId::next(),
		version: 1,
		size:    Size::new(48.0, 12.0),
		origin:  stencil_math::Vec2::ZERO,
		scene:   run(&first),
	});
	let mut shown = Scene::new(Rgba8::TRANSPARENT);
	shown.fragment(area, &kept);
	let mut draw = |scene: &Scene| {
		let image = renderer.render_to_image(&gpu, scene, &mut Glyphs, 48, 12, 1.0, Rgba::WHITE);
		(image.pixels, renderer.memory(0).glyphs)
	};
	let whole = 512 * 512;
	let (before, bytes) = draw(&shown);
	// Direct3D 11 starts with whole pages.
	let short = gpu.api() != stencil_gfx::gpu::Api::Direct3D11;
	let initial = if short { whole / 2 } else { whole };
	assert_eq!(bytes, initial + initial * 4, "half a page of each format");
	// A8 glyphs of new fonts until the page, then a second one, is needed.
	let mut sizes = vec![bytes];
	for batch in 0..16 {
		let glyphs: Vec<_> = (0..400)
			.map(|i| GlyphInstance { key: key(1 + batch * 400 + i, 0), x: 4.0, y: 8.0 })
			.collect();
		let (_, bytes) = draw(&run(&glyphs));
		if sizes.last() != Some(&bytes) {
			sizes.push(bytes);
			assert_eq!(draw(&shown).0, before, "retained, after growing to {bytes} bytes");
			assert_eq!(draw(&run(&first)).0, before, "drawn again");
		}
	}
	let color = initial * 4;
	let grown = [initial + color, whole + color, 2 * whole + color];
	assert_eq!(sizes, grown[usize::from(!short)..]);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn cached_and_redrawn_glyphs_survive_font_and_atlas_churn() {
	let gpu = test_gpu::device().expect("Metal device");
	// More pages than live glyphs per sheet keeps page pinning from exhausting
	// this frame's budget; successive font sizes still evict pages many times.
	// A layer cache hit must remain independent of the overwritten atlas slots.
	let geometry = AtlasGeometry { page: 16, mono_pages: 8, color_pages: 8 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	for frame in 0..96_u32 {
		let width = if frame % 2 == 0 { 128 } else { 160 };
		// Revisit the original font after eviction, and alternate the cached
		// row's bounds to force its retained pixels to be regenerated too.
		let font = if frame % 17 == 16 { 0 } else { frame + 1 };
		let cached_width = if (frame / 16) % 2 == 0 { 112 } else { 120 };
		let shift = (frame % 3) * 2;
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		for (row, face, extent, dx) in [(0, 0, cached_width, 0), (1, font, width, shift)] {
			let mut layer = Layer::new(Rect::new(0.0, (row * 24) as f32, extent as f32, 24.0));
			layer.transform = Mat4::from_translation(Vec3::new(dx as f32, 0.0, 0.0));
			scene.push_layer(layer);
			let glyphs: Vec<_> = (0..6)
				.map(|glyph| GlyphInstance {
					key: key(face, glyph),
					x:   (8 + glyph * 16) as f32,
					y:   (16 + row * 24) as f32,
				})
				.collect();
			scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
			scene.pop_layer();
		}
		let image = renderer.render_to_image(&gpu, &scene, &mut Glyphs, width, 56, 1.0, Rgba::WHITE);
		for (row, face, dx) in [(0, 0, 0), (1, font, shift)] {
			assert_row(&image, frame, row, face, dx);
		}
	}
}

/// A run identical to last frame's reuses last frame's atlas slots only
/// while they still hold its glyphs (a run planned before it may evict the
/// page they were on), and keeps them from eviction by runs planned after.
#[cfg_attr(not(target_os = "macos"), test)]
fn reused_glyph_runs_follow_their_evicted_glyphs() {
	let gpu = test_gpu::device().expect("Metal device");
	// Two small pages per sheet: each frame's new font fills them, so the
	// page the unchanged run used last frame keeps being evicted under it.
	let geometry = AtlasGeometry { page: 24, mono_pages: 2, color_pages: 2 };
	let row = |scene: &mut Scene, row: u32, face: u32| {
		let glyphs: Vec<_> = (0..6)
			.map(|glyph| GlyphInstance {
				key: key(face, glyph),
				x:   (8 + glyph * 16) as f32,
				y:   (16 + row * 24) as f32,
			})
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
	};
	for churn_first in [true, false] {
		let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
		for frame in 0..48_u32 {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			if churn_first {
				row(&mut scene, 1, frame + 1);
			}
			row(&mut scene, 0, 0);
			if !churn_first {
				row(&mut scene, 1, frame + 1);
			}
			let image = renderer.render_to_image(&gpu, &scene, &mut Glyphs, 112, 56, 1.0, Rgba::WHITE);
			assert_row(&image, frame, 0, 0, 0);
			assert_row(&image, frame, 1, frame + 1, 0);
		}
	}
}

/// Records the keys handed to a batch rasterization so callers can check the
/// job order and that per-glyph rasterization was bypassed.
#[derive(Default)]
struct Batched {
	keys:    Vec<GlyphKey>,
	singles: usize,
}

impl GlyphSource for Batched {
	fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
		self.singles += 1;
		Glyphs.rasterize(key)
	}

	fn supports_parallel_rasterization(&self) -> bool {
		true
	}

	fn rasterize_batch(&mut self, jobs: &mut [(GlyphKey, Option<GlyphImage>)]) {
		assert!(self.keys.is_empty(), "batch rasterization ran twice");
		self.keys.extend(jobs.iter().map(|(key, _)| *key));
		for (key, image) in jobs.iter_mut().rev() {
			*image = Glyphs.rasterize(*key);
		}
	}
}

/// A single batch rasterizes a fragment's glyphs and the root's together,
/// without changing the rendered pixels relative to per-glyph rasterization.
#[cfg_attr(not(target_os = "macos"), test)]
fn one_glyph_batch_spans_fragments_and_root_without_changing_pixels() {
	let gpu = test_gpu::device().expect("Metal device");
	let row = |scene: &mut Scene, glyphs: std::ops::Range<u32>, y: f32| {
		let glyphs: Vec<_> = glyphs
			.map(|glyph| key(0, glyph))
			.chain([INKLESS])
			.enumerate()
			.map(|(i, key)| GlyphInstance { key, x: 8.0 + 12.0 * i as f32, y })
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
	};
	let mut recording = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	row(&mut recording, 0..20, 16.0);
	let fragment = Arc::new(Fragment {
		id:      FragmentId::next(),
		version: 1,
		size:    Size::new(288.0, 24.0),
		origin:  stencil_math::Vec2::ZERO,
		scene:   recording,
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(0.0, 0.0, 288.0, 24.0), &fragment);
	row(&mut scene, 18..40, 42.0);
	let expected =
		Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut Glyphs, 288, 52, 1.0, Rgba::WHITE);
	let mut source = Batched::default();
	let mut renderer = Renderer::new(&gpu);
	let actual = renderer.render_to_image(&gpu, &scene, &mut source, 288, 52, 1.0, Rgba::WHITE);
	assert!(actual.pixels == expected.pixels, "batch changed the pixels");
	assert_eq!(
		source.keys,
		(0..20)
			.map(|glyph| key(0, glyph))
			.chain([INKLESS])
			.chain((20..40).map(|glyph| key(0, glyph)))
			.collect::<Vec<_>>()
	);
	let _ = renderer.render_to_image(&gpu, &scene, &mut source, 288, 52, 1.0, Rgba::WHITE);
	assert_eq!(source.singles, 0);
}

/// Asserts row `row` shows font `face`'s six glyphs, shifted `dx` px, on
/// white.
fn assert_row(image: &Image, frame: u32, row: u32, face: u32, dx: u32) {
	for glyph in 0..6 {
		let key = key(face, glyph);
		let (w, h, left, top, _) = metrics(key);
		let x0 = (8 + glyph * 16 + dx) as i32 + left;
		let y0 = (16 + row * 24) as i32 - top;
		for y in -1..=h as i32 {
			for x in -1..=w as i32 {
				let inside = x >= 0 && y >= 0 && x < w as i32 && y < h as i32;
				let shade = if inside && ink(key, x as u32, y as u32) {
					0
				} else {
					255
				};
				assert_eq!(
					image.pixel((x0 + x) as u32, (y0 + y) as u32),
					Rgba8([shade, shade, shade, 255]),
					"frame {frame}, row {row}, font {face}, glyph {glyph}, texel ({x}, {y})"
				);
			}
		}
	}
}

test_gpu::batch!(shared_device_regressions:
	glyph_pages_follow_ink_and_regrow_after_release,
	a_short_first_page_grows_in_place,
	cached_and_redrawn_glyphs_survive_font_and_atlas_churn,
	reused_glyph_runs_follow_their_evicted_glyphs,
	one_glyph_batch_spans_fragments_and_root_without_changing_pixels,
);
