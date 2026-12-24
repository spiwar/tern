use super::*;
use crate::{
	DeferredRaster, FilterColorSpace, FilterComposite, FilterGraph, FilterInput, FilterNode,
	FilterOp, GlyphSource, Gpu, Renderer, deferred_id, test_gpu,
};

struct NoGlyphs;

impl GlyphSource for NoGlyphs {
	fn rasterize(&mut self, _: crate::GlyphKey) -> Option<crate::GlyphImage> {
		None
	}
}

fn graph_node(region: Rect, op: FilterOp) -> FilterNode {
	FilterNode { region, transform: Affine2::IDENTITY, space: FilterColorSpace::Srgb, op }
}

#[test]
fn graph_reuses_targets_after_their_last_reader_but_retains_its_output() {
	let gpu = Gpu::new().unwrap();
	let renderer = Renderer::new(&gpu);
	let sh = &renderer.sh;
	let scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let frags = FragViews::default();
	let cx = Cx { device: &gpu.device, scene: &scene, scale: 1.0, frags: &frags, me: None };
	let region = Rect::new(0.0, 0.0, 8.0, 8.0);
	let graph = FilterGraph::new(
		region,
		vec![
			graph_node(region, FilterOp::Flood { color: Rgba::WHITE }),
			graph_node(region, FilterOp::Copy { input: FilterInput::SourceGraphic }),
			graph_node(region, FilterOp::Copy { input: FilterInput::Node(1) }),
			graph_node(region, FilterOp::Copy { input: FilterInput::Node(2) }),
			graph_node(region, FilterOp::Composite {
				input:    FilterInput::Node(0),
				input2:   FilterInput::Node(3),
				operator: FilterComposite::In,
			}),
		],
		FilterInput::Node(4),
	);
	let space = DispSpace::identity(region, Vec2::ZERO);
	for release in [true, false] {
		let mut canvas = Canvas::new(&gpu.device);
		let input = Tex::Pool(canvas.acquire(sh, &gpu.device, 8, 8));
		let mut ops = Vec::new();
		let output =
			canvas.plan_filter_graph(&cx, sh, &graph, input, [8, 8], &space, 1.0, &mut ops, release);
		let [
			Op::Graph { target: held, .. },
			Op::Graph { target: a, .. },
			Op::Graph { target: b, .. },
			Op::Graph { target: reused, .. },
			Op::Graph { target: end, src, aux, .. },
		] = ops.as_slice()
		else {
			panic!("expected the five live graph passes");
		};
		assert_ne!(held, a);
		assert_ne!(held, b);
		assert_ne!(a, b);
		assert_eq!(reused, a, "the spent target is reusable even in a buffered stream");
		assert_eq!((src, aux), (held, reused), "both branches survive until the binary pass");
		assert_eq!(*end, output);
		assert_ne!(end, src);
		assert_ne!(end, aux);
		let next = Tex::Pool(canvas.acquire(sh, &gpu.device, 8, 8));
		assert_ne!(next, output);
		assert_eq!([*held, *a, *b].contains(&next), release);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn graph_morphology_uses_scaled_and_rotated_primitive_axes() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let region = Rect::new(0.0, 0.0, 22.0, 22.0);
	let render = |renderer: &mut Renderer, transform, radius, operator, shape| {
		let mut layer = Layer::new(region);
		layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
			region,
			vec![FilterNode {
				transform,
				..graph_node(region, FilterOp::Morphology {
					input: FilterInput::SourceGraphic,
					radius,
					operator,
				})
			}],
			FilterInput::Node(0),
		))));
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer);
		scene.fill(shape, Radii::ZERO, &Paint::Solid(Rgba::new(0.4, 0.4, 0.4, 1.0)));
		scene.pop_layer();
		renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 22, 22, 1.0, Rgba::TRANSPARENT)
	};
	let dilate = crate::FilterMorphology::Dilate;
	let erode = crate::FilterMorphology::Erode;
	let scale = Affine2::from_scale(Vec2::new(1.5, 2.0));
	let block = Rect::new(9.0, 9.0, 3.0, 3.0);
	let scaled = render(&mut renderer, scale, Vec2::new(f32::MAX, 1.0), dilate, block);
	assert_eq!(scaled.pixel(0, 7).0, [102, 102, 102, 255]);
	assert_eq!(scaled.pixel(21, 13).0, [102, 102, 102, 255]);
	assert_eq!(scaled.pixel(10, 6).0, [0; 4]);
	assert_eq!(
		render(&mut renderer, scale, Vec2::new(f32::MAX, 1.0), erode, region)
			.pixel(10, 10)
			.0,
		[0; 4]
	);

	let rotation = Affine2::from_translation(Vec2::splat(10.5))
		* Affine2::from_angle(std::f32::consts::FRAC_PI_4);
	let rotated = render(&mut renderer, rotation, Vec2::new(6.0, 1.0), dilate, block);
	let [r, g, b, a] = rotated.pixel(14, 14).0;
	assert!((95..=109).contains(&r) && r == g && g == b && a > 225);
	assert_eq!(rotated.pixel(14, 6).0, [0; 4]);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn graph_blur_wider_than_its_taps_matches_the_gaussian() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	// Large enough that the oblique blur's intermediate stays in the plane,
	// and not a multiple of the downsampling.
	let size = 250;
	let region = Rect::new(0.0, 0.0, size as f32, size as f32);
	let square = 109..141;
	let mut render = |transform: Affine2, sigma: Vec2| {
		let blur = FilterOp::GaussianBlur { input: FilterInput::SourceGraphic, sigma };
		let mut layer = Layer::new(region);
		layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
			region,
			vec![FilterNode { transform, ..graph_node(region, blur) }],
			FilterInput::Node(0),
		))));
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer);
		scene.fill(Rect::new(109.0, 109.0, 32.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.pop_layer();
		renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, size, size, 1.0, Rgba::TRANSPARENT)
	};
	// The square's discrete Gaussian profile along one axis at pixel `x`.
	let profile = |sigma: f32, x: i32| {
		if sigma == 0.0 {
			return f32::from(u8::from(square.contains(&x)));
		}
		let r = (3.0 * sigma).ceil() as i32;
		let weight = |i: i32| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp();
		let inside: f32 = (-r..=r)
			.filter(|i| square.contains(&(x + i)))
			.map(weight)
			.sum();
		inside / (-r..=r).map(weight).sum::<f32>()
	};
	let diagonal = Affine2::from_angle(std::f32::consts::FRAC_PI_4);
	// One pass per axis; half resolution; a quarter across but full down;
	// half resolution both ways for oblique axes, which leave an isotropic
	// Gaussian as it is.
	for (transform, sigma) in [
		(Affine2::IDENTITY, Vec2::splat(10.0)),
		(Affine2::IDENTITY, Vec2::splat(24.0)),
		(Affine2::IDENTITY, Vec2::new(60.0, 0.0)),
		(diagonal, Vec2::splat(30.0)),
	] {
		let image = render(transform, sigma);
		let worst = (0..size)
			.flat_map(|y| (0..size).map(move |x| (x, y)))
			.map(|(x, y)| {
				let want = profile(sigma.x, x as i32) * profile(sigma.y, y as i32) * 255.0;
				(f32::from(image.pixel(x, y).0[3]) - want).abs()
			})
			.fold(0.0, f32::max);
		assert!(worst <= 2.0, "σ {sigma:?}: alpha off by {worst} of 255");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn graph_blur_preserves_transparent_edges_and_working_space() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let region = Rect::new(0.0, 0.0, 16.0, 7.0);
	let mut render = |space, op| {
		let mut layer = Layer::new(region);
		layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
			region,
			vec![FilterNode { space, ..graph_node(region, op) }],
			FilterInput::Node(0),
		))));
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer);
		scene.fill(Rect::new(0.0, 0.0, 4.0, 7.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
		scene.fill(Rect::new(4.0, 0.0, 4.0, 7.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.pop_layer();
		renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 16, 7, 1.0, Rgba::TRANSPARENT)
	};
	let blur = |input| FilterOp::GaussianBlur { input, sigma: Vec2::X };
	// At σ = 1 the three taps on the white side carry 30.05% of the mass.
	// At the left edge that same mass must be transparent.
	for (space, expected) in [(FilterColorSpace::Srgb, 77), (FilterColorSpace::LinearRgb, 149)] {
		let image = render(space, blur(FilterInput::SourceGraphic));
		let [r, g, b, a] = image.pixel(3, 3).0;
		assert!(r.abs_diff(expected) <= 1 && g == r && b == r && a == 255, "{space:?}: {r}");
		assert!(image.pixel(0, 3).0[3].abs_diff(178) <= 1);
	}
	let alpha = render(FilterColorSpace::LinearRgb, blur(FilterInput::SourceAlpha));
	assert_eq!(alpha.pixel(4, 3).0, [0, 0, 0, 255]);

	let shadow = |sigma, dx| FilterOp::DropShadow {
		input: FilterInput::SourceGraphic,
		sigma,
		offset: Vec2::new(dx, 0.0),
		color: Rgba::new(0.0, 1.0, 0.0, 1.0),
	};
	// An integer offset reads the blurred texel directly; a fractional one
	// interpolates it with its neighbor, including for a zero-radius blur.
	for (sigma, dx, expected) in
		[(Vec2::ONE, 5.0, 178), (Vec2::ONE, 5.5, 209), (Vec2::ZERO, 4.5, 128)]
	{
		let image = render(FilterColorSpace::LinearRgb, shadow(sigma, dx));
		assert_eq!(image.pixel(7, 3).0, [255; 4]);
		let [r, g, b, a] = image.pixel(12, 3).0;
		assert_eq!([r, g, b], [0, 255, 0]);
		assert!(a.abs_diff(expected) <= 1, "σ {sigma:?}, dx {dx}: {a}");
	}

	// Fused upsampling must clamp to the coarse texture only *inside*
	// the unshifted filter region, even with a nonzero blur tail.
	let sigma = Vec2::new(20.0, 0.0);
	let wide = render(FilterColorSpace::LinearRgb, FilterOp::GaussianBlur {
		input: FilterInput::SourceAlpha,
		sigma,
	});
	let shifted = render(FilterColorSpace::LinearRgb, shadow(sigma, 5.0));
	assert_eq!(shifted.pixel(12, 3).0[3], wide.pixel(7, 3).0[3]);
	let outside = render(FilterColorSpace::LinearRgb, shadow(sigma, -4.0));
	assert_eq!(outside.pixel(12, 3).0, [0; 4]);
}

#[test]
fn graph_blur_passes_stay_within_their_taps() {
	let gpu = Gpu::new().unwrap();
	let renderer = Renderer::new(&gpu);
	let sh = &renderer.sh;
	let scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let frags = FragViews::default();
	let cx = Cx { device: &gpu.device, scene: &scene, scale: 1.0, frags: &frags, me: None };
	let region = Rect::new(0.0, 0.0, 512.0, 512.0);
	let space = DispSpace::identity(region, Vec2::ZERO);
	let diagonal = Affine2::from_angle(std::f32::consts::FRAC_PI_4);
	for (transform, sigma) in [
		(Affine2::IDENTITY, Vec2::splat(1e6)),
		(Affine2::IDENTITY, Vec2::new(3000.0, 0.0)),
		(diagonal, Vec2::new(500.0, 1.0)),
	] {
		let blur = FilterOp::GaussianBlur { input: FilterInput::SourceGraphic, sigma };
		let graph = FilterGraph::new(
			region,
			vec![FilterNode { transform, ..graph_node(region, blur) }],
			FilterInput::Node(0),
		);
		let mut canvas = Canvas::new(&gpu.device);
		let input = Tex::Pool(canvas.acquire(sh, &gpu.device, 512, 512));
		let mut ops = Vec::new();
		canvas.plan_filter_graph(&cx, sh, &graph, input, [512, 512], &space, 1.0, &mut ops, true);
		let taps: Vec<i32> = ops
			.iter()
			.filter_map(|op| match op {
				Op::Graph { params, .. } => {
					Some(canvas.bufs.fparams[(u64::from(*params) / SLOT) as usize].n)
				},
				_ => None,
			})
			.collect();
		assert!(taps.iter().any(|&n| n > 0), "σ {sigma:?}: no blur pass");
		assert!(taps.iter().all(|&n| n <= MAX_TAPS as i32), "σ {sigma:?}: {taps:?} taps per side");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn graph_backdrop_reads_source_alpha_outside_its_visible_shape() {
	let gpu = test_gpu::device().unwrap();
	let region = Rect::new(0.0, 0.0, 16.0, 8.0);
	let shape = Rect::new(8.0, 0.0, 8.0, 8.0);
	let mut layer = Layer::new(shape);
	layer.backdrop_shape = Some((shape, Radii::ZERO));
	layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
		region,
		Vec::new(),
		FilterInput::Transparent,
	))));
	layer.backdrop.push(Filter::Graph(Arc::new(FilterGraph::new(
		region,
		vec![graph_node(shape, FilterOp::Offset {
			input:  FilterInput::SourceAlpha,
			offset: Vec2::new(8.0, 0.0),
		})],
		FilterInput::Node(0),
	))));
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 4.0, 8.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0)),
	);
	scene.push_layer(layer);
	scene.pop_layer();

	let image = Renderer::new(&gpu).render_to_image(
		&gpu,
		&scene,
		&mut NoGlyphs,
		16,
		8,
		1.0,
		Rgba::TRANSPARENT,
	);
	let pixel = |x: usize| image.pixels[4 * 16 + x].0;
	assert_eq!(pixel(2), [255, 0, 0, 255], "the backdrop source remains unchanged");
	assert_eq!(pixel(10), [0, 0, 0, 255], "the graph reads and shifts only its alpha");
	assert_eq!(pixel(14), [0, 0, 0, 0]);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn nested_graph_content_tracks_in_place_image_updates() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let image = renderer.upload_image(&gpu, &crate::ImageData {
		width:  1,
		height: 1,
		format: crate::ImageFormat::Rgba8Premul,
		bytes:  vec![255, 0, 0, 255],
	});
	let region = Rect::new(0.0, 0.0, 8.0, 8.0);
	let filter = |op| {
		let mut layer = Layer::new(region);
		layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
			region,
			vec![graph_node(region, op)],
			FilterInput::Node(0),
		))));
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer);
		scene.pop_layer();
		scene
	};
	let content = |scene| FilterOp::Content {
		fragment: Arc::new(Fragment {
			id: FragmentId::next(),
			version: 1,
			size: region.size(),
			origin: Vec2::ZERO,
			scene,
		}),
		rect:     region,
	};
	let inner = filter(FilterOp::Image { image, rect: region });
	let outer = filter(content(inner));
	let scene = filter(content(outer));
	assert!(scene.own_image_dependencies().next().is_none());
	assert!(scene.image_dependencies().eq([image]));

	let pixel = |renderer: &mut Renderer| {
		renderer
			.render_to_image(&gpu, &scene, &mut NoGlyphs, 8, 8, 1.0, Rgba::TRANSPARENT)
			.pixels[4 * 8 + 4]
			.0
	};
	assert_eq!(pixel(&mut renderer), [255, 0, 0, 255]);
	renderer.update_image(
		&gpu,
		image,
		crate::ImageRegion { x: 0, y: 0, width: 1, height: 1 },
		&[0, 255, 0, 255],
		4,
	);
	assert_eq!(pixel(&mut renderer), [0, 255, 0, 255]);
}

#[test]
fn fragment_tile_bounds_survive_pixel_updates_but_not_placement_changes() {
	let mut cache = FragmentTiles::default();
	let src = Rect::new(32.0, 64.0, 256.0, 320.0);
	let fallback = Rect::new(0.0, 0.0, 480.0, 480.0);
	let first: Vec<_> = cache
		.items(1, &Mat4::IDENTITY, src.origin(), src, fallback, (1.0, 1.0, 2), &[1; 6])
		.collect();
	let changed = [1, 1, 2, 1, 1, 1];
	let second: Vec<_> = cache
		.items(2, &Mat4::IDENTITY, src.origin(), src, fallback, (1.0, 1.0, 2), &changed)
		.collect();
	assert_eq!(cache.projected, 6, "changing hashes does not project any tile again");
	assert_eq!(second[2], (first[2].0, first[2].1, 2));
	let moved = Mat4::from_translation(Vec3::new(8.0, 0.0, 0.0));
	let placed: Vec<_> = cache
		.items(3, &moved, src.origin(), src, fallback, (1.0, 1.0, 2), &changed)
		.collect();
	assert_eq!(cache.projected, 12);
	assert_eq!(placed[2], (first[2].0, first[2].1.translate(8.0, 0.0), 2));
}

#[test]
fn held_layers_keep_their_density_under_magnification() {
	let area = Rect::new(0.0, 0.0, 256.0, 256.0);
	let mut layer = Layer::new(area);
	layer.transform = Mat4::from_scale(stencil_math::Vec3::new(1.5, 1.5, 1.0));
	layer.raster_scale = Some(2.0);
	assert_eq!(
		layer_scale(&layer, &layer.transform, 2.0, 2.0, &area, 16384.0),
		3.0,
		"magnification raises it"
	);
	layer.raster_hold = true;
	assert_eq!(
		layer_scale(&layer, &layer.transform, 2.0, 2.0, &area, 16384.0),
		2.0,
		"a held layer upsamples"
	);
	layer.raster_scale = Some(1e6);
	assert!(
		layer_scale(&layer, &layer.transform, 2.0, 2.0, &area, 16384.0) <= 64.0,
		"still within the texture"
	);
}

/// An original image filling `[0, w] x [0, h]` user units.
#[derive(Debug)]
struct TestImage {
	id:       u64,
	size:     [u32; 2],
	pixels:   Vec<stencil_color::PremulRgba8>,
	sampling: Sampling,
}

impl TestImage {
	/// Opaque texels whose channels change at every texel, so a misplaced or
	/// missing texel at a seam shows.
	fn source([w, h]: [u32; 2], sampling: Sampling) -> Arc<dyn DeferredRaster> {
		let pixels = (0..h)
			.flat_map(|y| {
				(0..w).map(move |x| {
					let n = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) >> 7;
					stencil_color::PremulRgba8([
						(x * 255 / w) as u8,
						(n & 0xff) as u8,
						((x + y) * 7 % 256) as u8,
						255,
					])
				})
			})
			.collect();
		Arc::new(Self { id: deferred_id(), size: [w, h], pixels, sampling })
	}
}

impl DeferredRaster for TestImage {
	fn id(&self) -> u64 {
		self.id
	}

	fn bounds(&self) -> Rect {
		Rect::new(0.0, 0.0, self.size[0] as f32, self.size[1] as f32)
	}

	fn image(&self) -> Option<crate::DeferredImage<'_>> {
		Some(crate::DeferredImage {
			size:     self.size,
			pixels:   &self.pixels,
			sampling: self.sampling,
		})
	}
}

#[test]
fn oversize_images_upload_intrinsic_tiles_once_and_retire_with_source() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	// Exercise tiling without requiring a huge viewport or allocation.
	crate::renderer::shared_mut(&mut renderer.sh).max_dim = 16;
	let source = TestImage::source([40, 40], Sampling::HighQuality);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.deferred(&source, Affine2::IDENTITY);
	let mut glyphs = NoGlyphs;
	renderer.plan_frame(&gpu, &scene, &mut glyphs, 32, 32, 1.0, Rgba::TRANSPARENT);
	let uploaded = renderer.sh.images.len();
	assert!(uploaded > 1, "an image past the size limit is tiled, not downscaled");
	assert!(
		renderer
			.sh
			.images
			.values()
			.all(|image| image.size[0] <= 16 && image.size[1] <= 16)
	);
	let handles: Vec<_> = renderer.sh.images.keys().copied().collect();
	renderer.plan_frame(&gpu, &scene, &mut glyphs, 32, 32, 1.0, Rgba::TRANSPARENT);
	renderer.plan_frame(&gpu, &scene, &mut glyphs, 64, 64, 2.0, Rgba::TRANSPARENT);
	assert_eq!(renderer.sh.images.len(), uploaded);
	assert!(
		handles.iter().all(|id| renderer.sh.images.contains_key(id)),
		"other views and scales reuse the intrinsic tiles"
	);
	scene.clear(stencil_color::Rgba8::TRANSPARENT);
	drop(source);
	renderer.plan_frame(&gpu, &scene, &mut glyphs, 32, 32, 1.0, Rgba::TRANSPARENT);
	assert!(renderer.sh.deferred_rasters.is_empty());
	assert!(renderer.sh.images.is_empty(), "dead retained sources release GPU images");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn oversize_image_tiles_draw_like_one_texture() {
	const SIDE: u32 = 128;
	let gpu = test_gpu::device().unwrap();
	let render = |renderer: &mut Renderer, source: &Arc<dyn DeferredRaster>, transform| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.deferred(source, transform);
		renderer
			.render_to_premul_rgba(&gpu, &scene, &mut NoGlyphs, [SIDE; 2], 1.0, Rgba::TRANSPARENT)
			.unwrap()
	};
	let seam = Vec2::splat(120.0);
	let views = [
		("1:1", Affine2::from_translation(Vec2::splat(-60.0))),
		(
			"magnified and turned",
			Affine2::from_translation(Vec2::splat(64.0))
				* Affine2::from_scale_angle_translation(Vec2::splat(2.5), 0.3, Vec2::ZERO)
				* Affine2::from_translation(-seam),
		),
		(
			"minified",
			// Device pixel centers land on texels `2.5 i - 6.75`: a quarter
			// texel from the nearest edge, where no GPU's rounding reaches.
			Affine2::from_translation(Vec2::splat(3.2)) * Affine2::from_scale(Vec2::splat(0.4)),
		),
	];
	for sampling in [Sampling::HighQuality, Sampling::Linear, Sampling::Nearest] {
		// Even sides keep the first mip levels' texels aligned across seams.
		let source = TestImage::source([300, 300], sampling);
		let mut one = Renderer::new(&gpu);
		assert!(one.sh.max_dim >= 300);
		let mut tiled = Renderer::new(&gpu);
		crate::renderer::shared_mut(&mut tiled.sh).max_dim = SIDE;
		for (view, transform) in views {
			let expected = render(&mut one, &source, transform);
			let actual = render(&mut tiled, &source, transform);
			assert!(tiled.sh.images.len() > 1, "{sampling:?} {view}: drawn from several tiles");
			// Texel coordinates measured from a tile's origin round differently
			// from the whole image's, which can flip a nearest texel or move a
			// bilinear weight at a sample exactly between texels. How many
			// flip depends on the GPU, so the views keep nearest samples off
			// texel edges. A seam would differ along a whole row or column of
			// the view.
			let differing = expected
				.iter()
				.zip(&actual)
				.filter(|(a, b)| a.0.into_iter().zip(b.0).any(|(a, b)| a.abs_diff(b) > 1))
				.count();
			assert!(differing <= 8, "{sampling:?} {view}: {differing} pixels differ from one texture");
		}
	}
}

fn draws(tex: Tex) -> Vec<Draw> {
	vec![Draw { pipe: Pipe::Prim, tex, range: 0..1, bounds: Rect::new(0.0, 0.0, 4.0, 4.0) }]
}

/// `(clear, draw count)` of each pass `ops` holds into `target`.
fn passes(ops: &[Op], target: Tex) -> Vec<(bool, usize)> {
	ops.iter()
		.filter_map(|op| match op {
			Op::Pass { target: t, clear, draws, .. } if *t == target => {
				Some((clear.is_some(), draws.len()))
			},
			_ => None,
		})
		.collect()
}

#[test]
fn surfaces_emit_no_pass_that_neither_clears_nor_draws() {
	let target = Tex::Pool(0);
	let mut ops = Vec::new();
	let segs = vec![
		Seg::Draws(draws(Tex::Pool(2))),
		Seg::Draws(Vec::new()),
		Seg::Ops(vec![Op::Copy { src: Tex::Pool(1), dst: Tex::Pool(2), extent: [4, 4] }]),
		Seg::Draws(Vec::new()),
		Seg::Draws(draws(Tex::Dummy)),
	];
	emit_segs(&mut ops, target, [4, 4], 0, PremulRgba([0.0; 4]), segs);
	assert_eq!(passes(&ops, target), [(true, 1), (false, 1)]);
	assert_eq!(ops.len(), 3, "the copy between them stays");
}

/// Work between a surface's draws that neither touches its target nor
/// overwrites what its open pass drew runs before that pass, which the
/// draws after it join.
#[test]
fn work_between_draws_runs_before_the_open_pass() {
	let target = Tex::Pool(0);
	let copy = |dst| Op::Copy { src: Tex::Pool(1), dst, extent: [4, 4] };
	let mut ops = Vec::new();
	let segs = vec![
		Seg::Draws(draws(Tex::Pool(2))),
		Seg::Ops(vec![copy(Tex::Pool(3))]),
		Seg::Draws(draws(Tex::Pool(3))),
		Seg::Ops(vec![copy(Tex::Pool(2))]),
		Seg::Draws(draws(Tex::Dummy)),
	];
	emit_segs(&mut ops, target, [4, 4], 0, PremulRgba([0.0; 4]), segs);
	assert!(matches!(&ops[0], Op::Copy { dst: Tex::Pool(3), .. }));
	assert_eq!(passes(&ops, target), [(true, 2), (false, 1)]);
	assert!(
		matches!(&ops[2], Op::Copy { dst: Tex::Pool(2), .. }),
		"the copy overwriting what the pass drew stays after it"
	);
}

#[test]
fn surfaces_keep_every_needed_clear() {
	let target = Tex::Pool(0);
	let filter = |src| Op::Filter {
		target: Tex::Pool(3),
		extent: [4, 4],
		params: 0,
		src,
		aux: Tex::Dummy,
		kind: None,
	};
	// Backdrop work reading the target first: the clear runs before it.
	let mut ops = Vec::new();
	let segs = vec![Seg::Ops(vec![filter(target)]), Seg::Draws(draws(Tex::Dummy))];
	emit_segs(&mut ops, target, [4, 4], 0, PremulRgba([0.0; 4]), segs);
	assert!(matches!(&ops[0], Op::Pass { clear: Some(_), draws, .. } if draws.is_empty()));
	assert_eq!(passes(&ops, target), [(true, 0), (false, 1)]);
	// Work not touching the target: the clear rides on the first draw.
	let mut ops = Vec::new();
	let segs = vec![Seg::Ops(vec![filter(Tex::Pool(1))]), Seg::Draws(draws(Tex::Dummy))];
	emit_segs(&mut ops, target, [4, 4], 0, PremulRgba([0.0; 4]), segs);
	assert!(matches!(&ops[0], Op::Filter { .. }));
	assert_eq!(passes(&ops, target), [(true, 1)]);
	// Nothing drawn: the (recycled, stale) target is still cleared.
	let mut ops = Vec::new();
	emit_segs(&mut ops, target, [4, 4], 0, PremulRgba([0.0; 4]), vec![Seg::Draws(Vec::new())]);
	assert_eq!(passes(&ops, target), [(true, 0)]);
	let mut ops = Vec::new();
	emit_segs(&mut ops, target, [4, 4], 0, PremulRgba([0.0; 4]), vec![Seg::Ops(vec![filter(
		Tex::Pool(1),
	)])]);
	assert_eq!(passes(&ops, target), [(true, 0)]);
	assert!(matches!(&ops[1], Op::Pass { .. }), "after the work that does not read it");
}

#[test]
fn rounded_intersection_keeps_the_owning_corner_radii() {
	let border = (Rect::new(0.0, 0.0, 400.0, 58.0), Radii::all(29.0));
	// `clip-path: inset(0 91px round 29px)` inside a 29px-rounded pill.
	let clip = (Rect::new(91.0, 0.0, 218.0, 58.0), Radii::all(29.0));
	assert_eq!(intersect_rounded(border, clip), clip);
	// Nested square clip: corners formed by crossing edges are square.
	let square = (Rect::new(100.0, -10.0, 50.0, 100.0), Radii::ZERO);
	let (rect, radii) = intersect_rounded(border, square);
	assert_eq!(rect, Rect::new(100.0, 0.0, 50.0, 58.0));
	assert_eq!(radii, Radii::ZERO);
	// Coincident corners take the larger radius.
	let (_, radii) = intersect_rounded(border, (border.0, Radii::all(10.0)));
	assert_eq!(radii, Radii::all(29.0));
}

#[test]
fn crowded_stroke_tiles_split_and_keep_every_nearby_segment() {
	let cap = MAX_TILE_SEGMENTS as usize;
	// A zigzag of 500 steep segments, 0.2 px apart: about 58 of them
	// reach a 6 px tile, the smallest a 48 px tile halves to.
	let pts: Vec<crate::Vec2> = (0..501)
		.map(|i| crate::Vec2::new(10.0 + i as f32 * 0.2, if i % 2 == 0 { 10.0 } else { 90.0 }))
		.collect();
	let (area, pad) = (Rect::new(0.0, 0.0, 120.0, 100.0), 1.5);
	let tiles = stroke_tiles(&pts, area, pad, STROKE_MIN_TILE);
	assert!(tiles.iter().all(|(_, list)| list.len() <= cap));
	assert!(tiles.iter().any(|(t, _)| t.w == 6.0), "split down to the minimum");
	for y in 0..200 {
		for x in 0..240 {
			let p = crate::Vec2::new(x as f32 * 0.5 + 0.25, y as f32 * 0.5 + 0.25);
			let near: Vec<u32> = (0..pts.len() as u32 - 1)
				.filter(|&s| seg_dist(p, pts[s as usize], pts[s as usize + 1]) <= pad)
				.collect();
			let tile = tiles
				.iter()
				.find(|(t, _)| (t.x..t.right()).contains(&p[0]) && (t.y..t.bottom()).contains(&p[1]));
			match tile {
				Some((_, list)) => {
					assert!(near.iter().all(|s| list.contains(s)), "segments near {p:?}");
				},
				None => assert!(near.is_empty(), "no tile at {p:?}"),
			}
		}
	}
}

#[test]
fn stroke_tiles_past_the_minimum_keep_the_nearest_segments() {
	let cap = MAX_TILE_SEGMENTS as usize;
	// 500 segments scribbled inside a 2 px square around (50, 50).
	let pts: Vec<crate::Vec2> = (0..501)
		.map(|i| {
			let t = i as f32 * 2.399;
			crate::Vec2::new(50.0 + t.cos(), 50.0 + (t * 1.7).sin())
		})
		.collect();
	let tiles = stroke_tiles(&pts, Rect::new(0.0, 0.0, 100.0, 100.0), 1.5, STROKE_MIN_TILE);
	assert!(
		tiles
			.iter()
			.all(|(t, list)| list.len() <= cap && t.w >= STROKE_MIN_TILE)
	);
	let (tile, list) = tiles
		.iter()
		.find(|(t, _)| (t.x..t.right()).contains(&50.5) && (t.y..t.bottom()).contains(&50.5))
		.unwrap();
	assert_eq!(list.len(), cap);
	let center = tile.center();
	let dist = |s: u32| seg_dist(center, pts[s as usize], pts[s as usize + 1]);
	let farthest_kept = list.iter().map(|&s| dist(s)).fold(0.0, f32::max);
	assert!(
		(0..500)
			.filter(|s| !list.contains(s))
			.all(|s| dist(s) >= farthest_kept),
		"the dropped segments are the farthest"
	);
}

/// How many passes `scene` plans into targets other than the frame's,
/// and the instances it draws.
fn planned(scene: &Scene) -> (usize, Vec<Prim>) {
	planned_at_scale(scene, 1.0)
}

fn planned_at_scale(scene: &Scene, scale: f32) -> (usize, Vec<Prim>) {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mut glyphs = NoGlyphs;
	renderer.plan_frame(&gpu, scene, &mut glyphs, 64, 64, scale, Rgba::TRANSPARENT);
	let rasters = renderer
		.root
		.bufs
		.ops
		.iter()
		.filter(|op| matches!(op, Op::Pass { target, .. } if *target != Tex::Frame))
		.count();
	(rasters, renderer.root.bufs.prims.clone())
}

#[test]
fn identity_filter_layers_fold_at_their_raster_density() {
	let rasters = |filters: Vec<Filter>, scale| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let rect = Rect::new(2.0, 2.0, 10.0, 10.0);
		scene.push_layer(Layer { filters, ..Layer::new(rect) });
		scene.fill(rect, Radii::ZERO, &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 1.0)));
		scene.pop_layer();
		planned_at_scale(&scene, scale).0
	};
	assert_eq!(
		rasters(
			vec![
				Filter::Opacity(1.0),
				Filter::Saturate(1.0),
				Filter::Brightness(1.0),
				Filter::Blur(0.0),
				Filter::Blur(0.1),
			],
			1.0
		),
		0
	);
	assert!(rasters(vec![Filter::Blur(0.1)], 2.0) > 0);
	assert!(rasters(vec![Filter::Brightness(1.0), Filter::Opacity(0.99)], 1.0) > 0);
}

#[test]
fn a_fading_layer_over_draws_that_cannot_overlap_needs_no_raster() {
	let white = Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 1.0));
	let group = |rects: &[Rect]| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let mut layer = Layer::new(Rect::new(0.0, 0.0, 40.0, 40.0));
		layer.opacity = 0.5;
		layer.transform = Mat4::from_translation(Vec3::new(8.0, 4.0, 0.0));
		scene.push_layer(layer);
		for rect in rects {
			scene.fill(*rect, Radii::ZERO, &white);
		}
		scene.pop_layer();
		scene
	};
	let (a, b) = (Rect::new(2.0, 2.0, 10.0, 10.0), Rect::new(20.0, 2.0, 10.0, 10.0));
	// Fills apart: drawn in place, moved and faded.
	let (rasters, prims) = planned(&group(&[a, b]));
	assert_eq!(rasters, 0);
	assert_eq!(prims.len(), 2);
	assert_eq!(prims[0].rect, Rect::new(10.0, 6.0, 10.0, 10.0));
	assert_eq!(prims[1].color, PremulRgba([0.5; 4]));
	// Fills that overlap fade as one: the group keeps its raster.
	let (rasters, prims) = planned(&group(&[a, a.translate(4.0, 4.0)]));
	assert_eq!(rasters, 1);
	assert_eq!(prims[0].color, PremulRgba([1.0; 4]));
}

/// A rounded-rect clip level over `rect` with data index `data`, half a
/// px of antialiasing reach.
fn level(rect: Rect, radius: f32, data: u32) -> ClipEntry {
	let radii = Radii::all(radius);
	ClipEntry::rounded((rect, radii), data, 0, 0.5, true)
}

#[test]
fn a_run_asks_its_clips_once_unless_it_crosses_the_edge_it_keeps() {
	// The middle level's corners reach 20.5 px in; the top one is square.
	let clips = [
		level(Rect::new(0.0, 0.0, 200.0, 100.0), 0.0, 4),
		level(Rect::new(10.0, 10.0, 100.0, 50.0), 20.0, 8),
		level(Rect::new(12.0, 12.0, 96.0, 46.0), 0.0, 12),
	];
	let inside = [Rect::new(40.0, 32.0, 8.0, 6.0), Rect::new(70.0, 31.0, 8.0, 6.0)];
	// Within the middle level's corner reach; past the top level's edge.
	let (corner, outside) = (Rect::new(20.0, 20.0, 8.0, 12.0), Rect::new(104.0, 30.0, 8.0, 12.0));
	let alone = |quad: &Rect| clip_index(&clips, kept_clips(&clips, &Span::of(quad)).0);
	assert_eq!(inside.map(|quad| alone(&quad)), [NONE, NONE]);
	assert_eq!([alone(&corner), alone(&outside)], [8, 12]);
	// A run inside every interior: no clip, for all of its quads at once.
	let run = Span::of(&inside[0]).with(&inside[1]);
	assert_eq!(kept_clips(&clips, &run), (0, true));
	// A run crossing an edge: each quad is asked, from the level crossed.
	for (crossing, from) in [(corner, 2), (outside, 3)] {
		let run = run.with(&crossing);
		assert_eq!(kept_clips(&clips, &run), (from, false));
		for quad in [inside[0], inside[1], crossing] {
			let kept = kept_clips(&clips[..from], &Span::of(&quad)).0;
			assert_eq!(clip_index(&clips[..from], kept), alone(&quad), "{quad:?}");
		}
	}
	// Under a path clip every quad keeps it.
	let [outer, middle, top] = clips;
	let curved = [outer, middle, top, ClipEntry::curved(Rect::new(0.0, 0.0, 50.0, 50.0), 16, 0)];
	assert_eq!(kept_clips(&curved, &run), (4, true));
	assert!(!clips_pathless(&curved, 4) && clips_pathless(&curved, 3));
}

#[test]
fn a_known_fragment_scene_is_walked_once_per_parameters_and_slot_values() {
	let fragment = |scene: Scene| {
		Arc::new(Fragment {
			id: FragmentId::next(),
			version: 1,
			size: crate::Size::new(100.0, 100.0),
			origin: crate::Vec2::ZERO,
			scene,
		})
	};
	let whole = Rect::new(0.0, 0.0, 100.0, 100.0);
	let leaf = fragment(Scene::new(stencil_color::Rgba8::TRANSPARENT));
	let slot = SlotId::next();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(whole, &leaf);
	scene.push_layer(Layer { slot: Some(slot), ..Layer::new(whole) });
	scene.fragment(Rect::new(10.0, 10.0, 50.0, 50.0), &leaf);
	scene.pop_layer();
	let inner = fragment(scene);
	let mut outer = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	outer.fragment(whole, &inner);
	let refs = |recording: RefScene<'_>, bounds: Rect, base: f32, slots: &Slots| {
		let mut out = Vec::new();
		fragment_refs(recording, bounds, base, 2.0, 8192.0, slots, &mut |f| {
			out.push((f.id, f.scale, f.visible));
		});
		out
	};
	let mut slots = Slots::default();
	let walks = WALKS.get();
	// A selected recording need not have been visited through a parent.
	let first = refs(RefScene::Fragment(&inner), whole, 2.0, &slots);
	assert_eq!(first.len(), 2);
	assert_eq!(first[0], (leaf.id, 2.0, whole));
	assert_eq!(WALKS.get(), walks + 1);
	assert_eq!(refs(RefScene::Fragment(&inner), whole, 2.0, &slots), first);
	assert_eq!(WALKS.get(), walks + 1, "reported again without a walk");
	// Other bounds, another scale and a new slot value each walk again.
	let left = Rect::new(0.0, 0.0, 30.0, 100.0);
	let narrowed = refs(RefScene::Fragment(&inner), left, 2.0, &slots);
	assert_eq!(narrowed[0], (leaf.id, 2.0, left));
	assert_eq!(narrowed[1], first[1], "the layer's surface holds the reference whole");
	let denser = refs(RefScene::Fragment(&inner), left, 4.0, &slots);
	assert_eq!(denser[0], (leaf.id, 4.0, left));
	slots.set(slot, crate::SlotValue { opacity: Some(0.0), transform: None });
	assert_eq!(
		refs(RefScene::Fragment(&inner), left, 4.0, &slots),
		[(leaf.id, 4.0, left)],
		"layer gone"
	);
	assert_eq!(WALKS.get(), walks + 4);
	assert_eq!(refs(RefScene::Root(&outer), whole, 2.0, &slots), [(inner.id, 2.0, whole)]);
	assert_eq!(refs(RefScene::Root(&outer), whole, 2.0, &slots), [(inner.id, 2.0, whole)]);
	assert_eq!(WALKS.get(), walks + 5);
}

#[test]
fn cached_graph_refs_keep_each_source_recordings_size() {
	use crate::{FilterGraph, FilterInput, FilterOp};

	let id = FragmentId::next();
	let source = |version, length| {
		Arc::new(Fragment {
			id,
			version,
			size: Size::new(length, length),
			origin: Vec2::ZERO,
			scene: Scene::new(stencil_color::Rgba8::TRANSPARENT),
		})
	};
	let region = Rect::new(0.0, 0.0, 64.0, 64.0);
	let mut layer = Layer::new(region);
	for fragment in [source(1, 32.0), source(2, 64.0)] {
		layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
			region,
			vec![graph_node(region, FilterOp::Content { fragment, rect: region })],
			FilterInput::Node(0),
		))));
	}
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_layer(layer);
	scene.pop_layer();
	let slots = Slots::default();
	let refs = || {
		let mut out = Vec::new();
		fragment_refs(RefScene::Root(&scene), region, 1.0, 1.0, 8192.0, &slots, &mut |f| {
			out.push((f.id, f.size, f.scale));
		});
		out
	};
	let expected = [(id, Size::new(32.0, 32.0), 2.0), (id, region.size(), 1.0)];
	assert_eq!(refs(), expected);
	assert_eq!(refs(), expected);
}

#[test]
fn emit_segs_hoists_independent_ops_before_open_pass() {
	let extent = [64, 64];
	let clear = PremulRgba([0.0; 4]);
	let draw =
		|tex, range| Draw { pipe: Pipe::Solid, tex, range, bounds: Rect::new(0.0, 0.0, 10.0, 10.0) };
	let copy = |src, dst| Op::Copy { src, dst, extent };
	let mut out = vec![copy(Tex::Pool(9), Tex::Pool(10))];
	emit_segs(&mut out, Tex::Frame, extent, 0, clear, vec![
		Seg::Draws(Vec::new()),
		Seg::Draws(vec![draw(Tex::Pool(0), 0..1)]),
		Seg::Ops(vec![copy(Tex::Pool(1), Tex::Pool(2))]),
		Seg::Ops(vec![copy(Tex::Pool(3), Tex::Pool(4))]),
		Seg::Draws(vec![draw(Tex::Dummy, 1..2)]),
	]);
	assert_eq!(out.len(), 4);
	assert!(matches!(out[0], Op::Copy { src: Tex::Pool(9), dst: Tex::Pool(10), .. }));
	assert!(matches!(out[1], Op::Copy { src: Tex::Pool(1), dst: Tex::Pool(2), .. }));
	assert!(matches!(out[2], Op::Copy { src: Tex::Pool(3), dst: Tex::Pool(4), .. }));
	match &out[3] {
		Op::Pass { target, clear: pass_clear, draws, .. } => {
			assert_eq!(*target, Tex::Frame);
			assert_eq!(*pass_clear, Some(clear));
			assert_eq!(draws.len(), 2);
			assert_eq!(draws[0].range, 0..1);
			assert_eq!(draws[1].range, 1..2);
		},
		other => panic!("expected hoisted pass last, got {other:?}"),
	}
}

#[test]
fn emit_segs_flushes_open_pass_on_touch_and_overwrite() {
	let extent = [64, 64];
	let clear = PremulRgba([1.0, 0.0, 0.0, 1.0]);
	let draw =
		|tex, range| Draw { pipe: Pipe::Solid, tex, range, bounds: Rect::new(0.0, 0.0, 10.0, 10.0) };
	// Op touching `target` flushes the open pass and leaves the next pass
	// uncleared.
	let mut out = Vec::new();
	emit_segs(&mut out, Tex::Frame, extent, 0, clear, vec![
		Seg::Draws(vec![draw(Tex::Dummy, 0..1)]),
		Seg::Ops(vec![Op::Copy { src: Tex::Frame, dst: Tex::Pool(1), extent }]),
		Seg::Draws(vec![draw(Tex::Dummy, 1..2)]),
	]);
	assert_eq!(out.len(), 3);
	assert!(matches!(&out[0], Op::Pass { clear: Some(_), draws, .. } if draws.len() == 1));
	assert!(matches!(out[1], Op::Copy { src: Tex::Frame, dst: Tex::Pool(1), .. }));
	assert!(matches!(&out[2], Op::Pass { clear: None, draws, .. } if draws.len() == 1));

	// Op overwriting a texture read by the open pass also flushes it before
	// the op.
	let mut out = Vec::new();
	emit_segs(&mut out, Tex::Frame, extent, 0, clear, vec![
		Seg::Draws(vec![draw(Tex::Pool(0), 0..1)]),
		Seg::Ops(vec![Op::Copy { src: Tex::Pool(2), dst: Tex::Pool(0), extent }]),
		Seg::Draws(vec![draw(Tex::Pool(0), 1..2)]),
	]);
	assert_eq!(out.len(), 3);
	assert!(matches!(&out[0], Op::Pass { clear: Some(_), draws, .. } if draws.len() == 1));
	assert!(matches!(out[1], Op::Copy { src: Tex::Pool(2), dst: Tex::Pool(0), .. }));
	assert!(matches!(&out[2], Op::Pass { clear: None, draws, .. } if draws.len() == 1));
}

/// When a backdrop batch runs several groups (e.g. multiple glass/blur
/// surfaces with different filter chains), retargeting a group's final pass
/// directly into its backdrop atlas must free its unused pool slot for the
/// next group instead of leaking a busy slot per group.
#[test]
fn retargeted_backdrop_group_reuses_its_unused_output_slot() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let make = |bg: Rgba| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 200.0, 200.0), Radii::ZERO, &Paint::Solid(bg));
		// Two layers with distinct filter chains (same blur radius and margin,
		// different saturation) force two separate BackdropGroups of identical
		// bucket extent in one flush_backdrops batch.
		for (i, sat) in [(0, 1.1_f32), (1, 1.3_f32)] {
			let r = Rect::new(10.0 + i as f32 * 70.0, 10.0, 50.0, 50.0);
			let mut layer = Layer::new(r);
			layer.backdrop = vec![Filter::Blur(4.0), Filter::Saturate(sat)];
			layer.backdrop_shape = Some((r, Radii::ZERO));
			scene.push_layer(layer);
			scene.fill(r, Radii::ZERO, &Paint::Solid(Rgba::new(0.0, 0.0, 0.0, 0.2)));
			scene.pop_layer();
		}
		scene
	};
	renderer.render_offscreen(&gpu, &make(Rgba::WHITE), &mut NoGlyphs, 200, 200, 1.0, Rgba::BLACK);
	let img = renderer.offscreen_texels(&gpu);
	assert_eq!(img.len(), 200 * 200 * 4);
	let cold_created = renderer.frame_timings().created;
	// 1 frame target + 1 MSAA shadow + 2 cached layer rasters + 2 backdrop
	// atlases + 2 reusable ping-pong scratch targets = 8 (without releasing
	// intermediates across groups and stealing the retargeted output slot,
	// each group allocates its own scratch chain + a redundant atlas target).
	assert!(cold_created <= 8, "retargeted backdrop groups leaked targets: {cold_created}");
	renderer.render_offscreen(
		&gpu,
		&make(Rgba::new(0.8, 0.2, 0.2, 1.0)),
		&mut NoGlyphs,
		200,
		200,
		1.0,
		Rgba::BLACK,
	);
	let img2 = renderer.offscreen_texels(&gpu);
	assert_ne!(img, img2);
	// Frame 2 replaces both cached backdrop atlases while Frame 1's atlases
	// stay live until `end_frame` frees them; from Frame 3 on, the pool holds
	// the full steady-state working set and creates zero targets.
	renderer.render_offscreen(
		&gpu,
		&make(Rgba::new(0.2, 0.8, 0.2, 1.0)),
		&mut NoGlyphs,
		200,
		200,
		1.0,
		Rgba::BLACK,
	);
	let img3 = renderer.offscreen_texels(&gpu);
	assert_ne!(img2, img3);
	assert_eq!(renderer.frame_timings().created, 0, "cold created {cold_created}");
}

#[test]
fn emit_segs_places_clear_pass_before_target_touch_or_at_end() {
	let extent = [32, 32];
	let clear = PremulRgba([0.5; 4]);
	// Op touching `target` before any draws triggers an empty clear pass
	// first.
	let mut out = Vec::new();
	emit_segs(&mut out, Tex::Frame, extent, 0, clear, vec![Seg::Ops(vec![Op::Copy {
		src: Tex::Frame,
		dst: Tex::Pool(0),
		extent,
	}])]);
	assert_eq!(out.len(), 2);
	assert!(matches!(&out[0], Op::Pass { clear: Some(_), draws, .. } if draws.is_empty()));
	assert!(matches!(out[1], Op::Copy { src: Tex::Frame, dst: Tex::Pool(0), .. }));

	// No draws and only independent ops: clear pass goes at the end.
	let mut out = Vec::new();
	emit_segs(&mut out, Tex::Frame, extent, 0, clear, vec![Seg::Ops(vec![Op::Copy {
		src: Tex::Pool(1),
		dst: Tex::Pool(2),
		extent,
	}])]);
	assert_eq!(out.len(), 2);
	assert!(matches!(out[0], Op::Copy { src: Tex::Pool(1), dst: Tex::Pool(2), .. }));
	assert!(matches!(&out[1], Op::Pass { clear: Some(_), draws, .. } if draws.is_empty()));
}

#[test]
fn replay_record_slots_preaggregates_pinned_slots() {
	let mut slots = Slots::default();
	let all_sited = SlotId::next();
	let partial = SlotId::next();
	let unsited = SlotId::next();
	slots.set(all_sited, crate::SlotValue { opacity: Some(0.5), transform: None });
	slots.set(partial, crate::SlotValue { opacity: Some(0.25), transform: None });
	slots.set(unsited, crate::SlotValue { opacity: Some(0.75), transform: None });

	let make_site = |slot| SlotSite {
		slot,
		cmd: 0,
		comp: 0,
		transform: Mat4::IDENTITY,
		opacity: 0.5,
		placed: 0,
		clip: 0,
		key: None,
		items: 0..0,
		hashes: 0..0,
	};

	let mut replay = Replay::default();
	replay.reset();
	replay.sites.push(make_site(all_sited));
	replay.sites.push(make_site(all_sited));
	replay.sites.push(make_site(partial));
	replay.record_slots(
		[all_sited, all_sited, partial, partial, unsited, unsited, unsited].into_iter(),
		&slots,
	);
	assert_eq!(replay.slots.len(), 2);
	assert!(!replay.slots.iter().any(|&(s, _)| s == all_sited));
	assert!(replay.slots.contains(&(partial, slots.hash(partial))));
	assert!(replay.slots.contains(&(unsited, slots.hash(unsited))));

	replay.reset();
	replay.record_slots(std::iter::empty(), &slots);
	assert!(replay.slots.is_empty());
}

#[test]
fn rects_union_computes_tight_bounding_box() {
	assert_eq!(rects_union(&[]), None);
	assert_eq!(rects_union(&[[10, 20, 30, 40]]), Some([10, 20, 30, 40]));
	assert_eq!(
		rects_union(&[[10, 50, 20, 10], [5, 10, 15, 20], [40, 25, 10, 50]]),
		Some([5, 10, 45, 65]),
	);
}

/// A composite must name even an odd row beyond f32's consecutive integers.
#[test]
fn composite_clip_link_is_exact_above_24_bits() {
	let row = (1 << 24) + 1;
	let clips = [level(Rect::ZERO, 0.0, row)];
	assert_eq!(row_bits(clip_index(&clips, 1)).to_bits(), row);
}

test_gpu::batch!(shared_device_regressions:
	graph_morphology_uses_scaled_and_rotated_primitive_axes,
	graph_blur_wider_than_its_taps_matches_the_gaussian,
	graph_blur_preserves_transparent_edges_and_working_space,
	graph_backdrop_reads_source_alpha_outside_its_visible_shape,
	nested_graph_content_tracks_in_place_image_updates,
	oversize_image_tiles_draw_like_one_texture,
);

/// What shows of a layer far wider than a texture keeps its last texel: the
/// layer's own right edge is rounded on its own, not from an f32 width.
#[test]
fn a_huge_layer_keeps_the_texel_at_its_far_edge() {
	let mut layer = Layer::new(Rect::new(-16_777_216.0, 0.0, 16_777_220.0, 10.0));
	layer.raster_offset = Some(Vec2::new(0.25, 0.0));
	let visible = Rect::new(-10.0, 0.0, 20.0, 10.0);
	let geom = geom::layer_geom(&layer, &Mat4::IDENTITY, &visible, (1.0, Vec2::ZERO), 1.0, 8192.0)
		.expect("the layer shows");
	assert_eq!(geom.need[0] + geom.need[2], 5, "the texel holding x = 4 + 0.25");
}

/// A draw with unknown bounds may touch any pixel, and so may the draw it is
/// merged into, whichever came first: a pass loading its target covers all of
/// it.
#[test]
fn a_draw_merged_with_an_unmeasured_one_reaches_everything() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let canvas = &mut renderer.root;
	canvas.bufs.globals = vec![Globals {
		origin:   Vec2::ZERO,
		size:     Size::new(256.0, 256.0),
		scale:    1.0,
		edge:     1.0,
		viewport: Vec2::ZERO,
	}];
	let known = Rect::new(0.0, 0.0, 4.0, 4.0);
	let unknown = Rect::new(f32::NAN, 0.0, 1.0, 1.0);
	for bounds in [[unknown, known], [known, unknown]] {
		let mut draws = Vec::new();
		for (i, bounds) in (0..).zip(bounds) {
			append_draw(&mut draws, Pipe::Fill, Tex::Dummy, i..i + 1, bounds);
		}
		assert_eq!(draws.len(), 1, "compatible draws merge");
		assert_eq!(canvas.drawn_area(&draws, 0, [256, 256]), None, "{bounds:?}");
	}
}

/// A backdrop magnified far past any texture still draws within its slot, and
/// all of its region.
#[test]
fn a_vastly_magnified_backdrop_stays_within_its_slot() {
	let gpu = Gpu::new().unwrap();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 64.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
	for filter in [Filter::Brightness(0.5), Filter::Glass(crate::Glass::new(0.8, true))] {
		let mut layer = Layer::new(unit);
		layer.transform = Mat4::from_scale(Vec3::new(1e10, 1e10, 1.0));
		layer.backdrop = vec![filter];
		layer.backdrop_shape = Some((unit, Radii::ZERO));
		scene.push_layer(layer);
		scene.pop_layer();
	}
	let mut renderer = Renderer::new(&gpu);
	renderer.plan_frame(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::TRANSPARENT);
	let drawn: Vec<_> = renderer
		.root
		.bufs
		.ops
		.iter()
		.filter_map(|op| match op {
			Op::Glass { extent, slots, .. } => Some((*extent, slots[0].1)),
			_ => None,
		})
		.collect();
	let [([ew, eh], [x, y, w, h])] = drawn[..] else {
		panic!("one glass pass: {drawn:?}");
	};
	assert!(w >= 64 && h >= 64 && x + w <= ew && y + h <= eh, "{drawn:?}");
}

/// A blur whose margins alone overflow the largest texture gets a slot cut to
/// what fits, narrower than its margin.
#[test]
fn a_backdrop_blur_wider_than_a_texture_plans() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	crate::renderer::shared_mut(&mut renderer.sh).max_dim = 4096;
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let bounds = Rect::new(0.0, 0.0, 64.0, 64.0);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut layer = Layer::new(bounds);
	layer.backdrop = vec![Filter::Blur(1400.0)];
	layer.backdrop_shape = Some((bounds, Radii::ZERO));
	scene.push_layer(layer);
	scene.pop_layer();
	renderer.plan_frame(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::TRANSPARENT);
	assert!(
		renderer
			.root
			.bufs
			.ops
			.iter()
			.any(|op| matches!(op, Op::Extract { .. }))
	);
}

/// Glass seeding its raster keeps that raster once a plan repeats it. Under a
/// clip that moves every plan none repeats, so only the ink's is kept.
#[test]
fn seeded_rasters_are_kept_only_once_they_repeat() {
	let gpu = Gpu::new().unwrap();
	let kept = |clips: [f32; 4]| {
		let mut renderer = Renderer::new(&gpu);
		clips.map(|clip| {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			let bounds = Rect::new(0.0, 0.0, 80.0, 64.0);
			scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::WHITE));
			scene.push_clip(Rect::new(0.0, 0.0, clip, 64.0), Radii::ZERO);
			let mut glass = Layer::new(bounds);
			glass.backdrop = vec![Filter::Glass(crate::Glass::new(0.5, true))];
			glass.backdrop_shape = Some((bounds, Radii::ZERO));
			scene.push_layer(glass);
			let mut ink = Layer::new(bounds);
			ink.vibrancy = Some(Vibrancy { level: crate::VibrancyLevel::Primary, dark: true });
			scene.push_layer(ink);
			scene.fill(Rect::new(8.0, 16.0, 12.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
			scene.pop_layer();
			scene.pop_layer();
			scene.pop_clip();
			// Outside the glass: the scene changes, what the glass reads does not.
			let elsewhere = Rgba::new(clip / 80.0, renderer.sh.frame as f32 / 100.0, 0.0, 1.0);
			scene.fill(Rect::new(110.0, 0.0, 8.0, 64.0), Radii::ZERO, &Paint::Solid(elsewhere));
			renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, 128, 64, 1.0, Rgba::BLACK);
			renderer
				.root
				.bufs
				.ops
				.iter()
				.filter(|op| matches!(op, Op::Pass { target: Tex::Cache(_), .. }))
				.count()
		})
	};
	assert_eq!(kept([72.0; 4]), [1, 1, 0, 0], "the ink, then the glass, then both reused");
	assert_eq!(kept([72.0, 70.0, 68.0, 66.0]), [1, 0, 0, 0], "the ink alone");
}
