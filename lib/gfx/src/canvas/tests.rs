use stencil_math::{Mat4, Size, Vec2, Vec3};

use super::*;
use crate::{GlyphImage, GlyphKey, GlyphSource, Layer, Paint, Radii, Renderer, test_gpu};

struct NoGlyphs;

impl GlyphSource for NoGlyphs {
	fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
		None
	}
}

fn fill(scene: &mut Scene, rect: Rect, color: Rgba) {
	scene.fill(rect, Radii::ZERO, &Paint::Solid(color));
}

#[test]
fn repeat_ink_changes_what_an_immutable_pane_actually_composites() {
	let ink = Arc::new(crate::RepeatDrawing::new(Size::new(4.0, 4.0), |scene, at| {
		fill(scene, Rect::from_origin_size(at, Size::new(4.0, 4.0)), Rgba::WHITE);
	}));
	let pane = |id, version, with_ink| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		if with_ink {
			scene.repeatable(Vec2::ONE, &ink);
		}
		// Foreground above the icon keeps this an independently composed pane.
		fill(&mut scene, Rect::new(6.0, 6.0, 2.0, 2.0), Rgba::WHITE);
		Arc::new(Fragment { id, version, size: Size::new(8.0, 8.0), origin: Vec2::ZERO, scene })
	};
	let a = pane(FragmentId::next(), 1, true);
	let b = pane(FragmentId::next(), 1, false);
	let mut root = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	root.fragment(Rect::new(0.0, 0.0, 8.0, 8.0), &a);
	root.fragment(Rect::new(8.0, 0.0, 8.0, 8.0), &b);
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let draw =
		|r: &mut Renderer| r.render_offscreen(&gpu, &root, &mut NoGlyphs, 16, 8, 1.0, Rgba::BLACK);
	draw(&mut renderer);
	assert!(renderer.fragments.get(a.id).unwrap().draws.is_empty());
	renderer.publish_fragment(&pane(b.id, 2, true));
	draw(&mut renderer);
	let left = renderer.fragments.get(a.id).unwrap();
	let [id] = left.draws[..] else {
		panic!("unchanged pane must now composite the shared icon")
	};
	assert_eq!(renderer.fragments.get(b.id).unwrap().draws, [id]);
	let icon_frame = renderer.fragments.get(id).unwrap().planned;
	draw(&mut renderer);
	assert_eq!(
		renderer.fragments.get(id).unwrap().planned,
		icon_frame,
		"warm frame reused the raster"
	);
	renderer.publish_fragment(&pane(b.id, 3, false));
	draw(&mut renderer);
	assert!(
		renderer.fragments.get(a.id).unwrap().draws.is_empty(),
		"the sole placement drew inline again"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn graph_tiles_a_disjoint_input_and_keeps_source_alpha_available() {
	use stencil_math::Affine2;

	use crate::{
		Filter, FilterColorSpace, FilterComposite, FilterGraph, FilterInput, FilterNode, FilterOp,
	};

	let region = Rect::new(-512.0, 0.0, 576.0, 8.0);
	let tile = Rect::new(-512.0, 0.0, 4.0, 8.0);
	let output = Rect::new(0.0, 0.0, 16.0, 8.0);
	let node = |op, region| FilterNode {
		op,
		region,
		space: FilterColorSpace::Srgb,
		transform: Affine2::IDENTITY,
	};
	let nodes = vec![
		node(FilterOp::Copy { input: FilterInput::SourceGraphic }, tile),
		node(FilterOp::Tile { input: FilterInput::Node(0) }, output),
		node(
			FilterOp::Composite {
				input:    FilterInput::Node(1),
				input2:   FilterInput::SourceAlpha,
				operator: FilterComposite::Out,
			},
			output,
		),
	];
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(region);
	layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
		region,
		nodes,
		FilterInput::Node(2),
	))));
	scene.push_layer(layer);
	fill(&mut scene, Rect::new(-512.0, 0.0, 2.0, 8.0), Rgba::new(1.0, 0.0, 0.0, 1.0));
	fill(&mut scene, Rect::new(4.0, 0.0, 2.0, 8.0), Rgba::WHITE);
	scene.pop_layer();

	let gpu = test_gpu::device().unwrap();
	let image =
		Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut NoGlyphs, 24, 8, 1.0, Rgba::BLACK);
	let row = &image.pixels[3 * 24..4 * 24];
	assert_eq!(row[0].0, [255, 0, 0, 255]);
	assert_eq!(row[2].0, [0, 0, 0, 255]);
	assert_eq!(row[4].0, [0, 0, 0, 255]);
	assert_eq!(row[8].0, [255, 0, 0, 255]);
	assert_eq!(row[16].0, [0, 0, 0, 255]);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn rotated_backdrop_graph_flood_respects_its_local_subregion() {
	use std::f32::consts::FRAC_PI_4;

	use stencil_math::Affine2;

	use crate::{Filter, FilterColorSpace, FilterGraph, FilterInput, FilterNode, FilterOp};

	let shape = Rect::new(-24.0, -24.0, 48.0, 48.0);
	let mut pane = Layer::new(shape);
	pane.transform =
		Mat4::from_translation(Vec3::new(48.0, 48.0, 0.0)) * Mat4::from_rotation_z(FRAC_PI_4);
	pane.backdrop_shape = Some((shape, Radii::ZERO));
	pane.backdrop.push(Filter::Graph(Arc::new(FilterGraph::new(
		shape,
		vec![FilterNode {
			op:        FilterOp::Flood { color: Rgba::new(1.0, 0.0, 0.0, 1.0) },
			region:    Rect::new(-8.0, -8.0, 16.0, 16.0),
			transform: Affine2::IDENTITY,
			space:     FilterColorSpace::Srgb,
		}],
		FilterInput::Node(0),
	))));
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_layer(pane);
	fill(&mut scene, shape, Rgba::TRANSPARENT);
	scene.pop_layer();

	let gpu = test_gpu::device().unwrap();
	let image = Renderer::new(&gpu).render_to_image(
		&gpu,
		&scene,
		&mut NoGlyphs,
		96,
		96,
		1.0,
		Rgba::TRANSPARENT,
	);
	// Along the right tip of the diamond, and below it in an AABB corner
	// still well inside the backdrop pane.
	assert_eq!(image.pixels[48 * 96 + 57].0, [255, 0, 0, 255]);
	assert_eq!(image.pixels[57 * 96 + 57].0, [0, 0, 0, 0]);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn graph_reads_new_retained_fragment_pixels_in_the_same_recording() {
	use stencil_math::Affine2;

	use crate::{Filter, FilterColorSpace, FilterGraph, FilterInput, FilterNode, FilterOp};

	let region = Rect::new(0.0, 0.0, 8.0, 8.0);
	let id = FragmentId::next();
	let fragment = |version, color| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		fill(&mut scene, region, color);
		Arc::new(Fragment { id, version, size: region.size(), origin: Vec2::ZERO, scene })
	};
	let old = fragment(1, Rgba::BLACK);
	let replacement = fragment(2, Rgba::WHITE);
	let mut layer = Layer::new(region);
	layer.filters.push(Filter::Graph(Arc::new(FilterGraph::new(
		region,
		vec![FilterNode {
			op: FilterOp::Content { fragment: old, rect: region },
			region,
			transform: Affine2::IDENTITY,
			space: FilterColorSpace::Srgb,
		}],
		FilterInput::Node(0),
	))));
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_layer(layer);
	scene.pop_layer();

	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let pixel = |renderer: &mut Renderer| {
		renderer
			.render_to_image(&gpu, &scene, &mut NoGlyphs, 8, 8, 1.0, Rgba::TRANSPARENT)
			.pixels[4 * 8 + 4]
			.0
	};
	assert_eq!(pixel(&mut renderer), [0, 0, 0, 255]);
	renderer.publish_fragment(&replacement);
	assert_eq!(pixel(&mut renderer), [255, 255, 255, 255]);
}

/// A fragment's content: a rounded card, a stripe running past its
/// right edge (clipped) and a translucent overlap.
fn content(scene: &mut Scene) {
	scene.fill(
		Rect::new(2.0, 3.0, 30.0, 20.0),
		Radii::all(6.0),
		&Paint::Solid(Rgba::new(0.2, 0.4, 0.9, 1.0)),
	);
	fill(scene, Rect::new(20.0, 10.0, 40.0, 6.0), Rgba::new(0.9, 0.1, 0.1, 1.0));
	fill(scene, Rect::new(5.0, 5.0, 12.0, 12.0), Rgba::new(0.1, 0.8, 0.2, 0.5));
}

fn fragment(version: u64, id: FragmentId) -> Arc<Fragment> {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	content(&mut scene);
	if version > 1 {
		fill(&mut scene, Rect::new(0.0, 24.0, 8.0, 6.0), Rgba::WHITE);
	}
	Arc::new(Fragment { id, version, size: Size::new(40.0, 30.0), origin: Vec2::ZERO, scene })
}

fn frame(renderer: &mut Renderer, gpu: &Gpu, scene: &Scene) -> crate::FrameTimings {
	renderer.render_offscreen(gpu, scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	renderer.frame_timings()
}

/// A pane under rounded clips draws the same pixels split into a plain copy
/// and clipped strips as in one clipped quad, at whole and fractional places
/// and scales, with soft and hard edges.
#[test]
fn a_rounded_pane_split_around_its_corners_draws_the_same_pixels() {
	use crate::plan::WHOLE_RASTERS;

	let gpu = test_gpu::device().unwrap();
	let mut pane = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut pane, Rect::new(0.0, 0.0, 400.0, 420.0), Rgba::new(0.07, 0.09, 0.12, 0.8));
	for i in 0..42 {
		let (x, y) = (7.3 * i as f32, 10.0 * i as f32);
		fill(&mut pane, Rect::new(x, y, 93.5, 6.4), Rgba::new(0.9, 0.02 * i as f32, 0.3, 0.7));
	}
	let id = FragmentId::next();
	let pane = Arc::new(Fragment {
		id,
		version: 1,
		size: Size::new(400.0, 420.0),
		origin: Vec2::ZERO,
		scene: pane,
	});
	let radii = Radii {
		tl:       Vec2::splat(14.0),
		tr:       Vec2::ZERO,
		br:       Vec2::splat(9.5),
		bl:       Vec2::splat(22.0),
		exponent: 2.0,
	};
	let places = [(1.0, 24.0), (1.5, 24.0), (1.5, 21.7), (2.0, 24.25), (1.25, 24.0)];
	for (scale, at) in places {
		let px = (460.0 * scale) as usize;
		for (clips, antialias) in [(1, true), (2, true), (1, false), (2, false)] {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			fill(&mut scene, Rect::new(0.0, 0.0, 460.0, 300.0), Rgba::new(0.4, 0.2, 0.1, 1.0));
			let place = Rect::new(at, at, 400.0, 420.0);
			let mut edges = vec![place];
			if clips == 2 {
				let outer = Rect::new(at - 6.0, at + 11.5, 380.0, 460.0);
				scene.push_clip(outer, Radii::all(31.0));
				edges.push(outer);
			}
			scene.push_clip(place, radii);
			scene.fragment(place, &pane);
			for _ in 0..clips {
				scene.pop_clip();
			}
			let image = |whole: bool| {
				WHOLE_RASTERS.set(whole);
				let mut renderer = Renderer::new(&gpu);
				renderer.set_options(&gpu, &RenderOptions { antialias, msaa: 1, ..Default::default() });
				renderer.publish_fragment(&pane);
				let side = px as u32;
				let image = renderer.render_to_image(
					&gpu,
					&scene,
					&mut NoGlyphs,
					side,
					side,
					scale,
					Rgba::BLACK,
				);
				let draws = renderer.frame_timings().draws;
				WHOLE_RASTERS.set(false);
				(image.pixels, draws)
			};
			let ((split, more), (whole, fewer)) = (image(false), image(true));
			assert!(more > fewer, "the pane was split at {at} x{scale}: {more} draws, {fewer} whole");
			// A hard edge through a pixel's center falls to either side of it,
			// as each quad's interpolation rounds.
			let split_by_edge = |i: usize| {
				let (x, y) = ((i % px) as f32 + 0.5, (i / px) as f32 + 0.5);
				let through = |edge: f32, center: f32| (edge * scale - center).abs() < 0.01;
				!antialias
					&& edges.iter().any(|r| {
						through(r.x, x)
							|| through(r.right(), x)
							|| through(r.y, y)
							|| through(r.bottom(), y)
					})
			};
			// Texture coordinates interpolated over another quad round apart.
			let off = split
				.iter()
				.zip(&whole)
				.enumerate()
				.filter(|&(i, (a, b))| {
					a.0.iter().zip(b.0).any(|(a, b)| a.abs_diff(b) > 1) && !split_by_edge(i)
				})
				.count();
			assert_eq!(off, 0, "at {at} x{scale} under {clips} clips, antialias {antialias}");
		}
	}
}

/// Eight 128 px tiles in a row, each with a fill and a ring (alternating
/// pipelines, so every shape is a draw of its own): a change in one tile
/// issues only that tile's two draws.
#[test]
fn partial_redraws_issue_only_the_draws_their_damage_reaches() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let tiles = |hot: Rgba| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		for i in 0..8 {
			let x = i as f32 * 128.0 + 32.0;
			fill(&mut scene, Rect::new(x, 32.0, 24.0, 24.0), if i == 3 { hot } else { Rgba::WHITE });
			scene.ring(
				Rect::new(x + 40.0, 32.0, 24.0, 24.0),
				Radii::ZERO,
				2.0,
				&Paint::Solid(Rgba::WHITE),
			);
		}
		scene
	};
	let mut frame = |scene: &Scene| {
		renderer.render_offscreen(&gpu, scene, &mut NoGlyphs, 1024, 128, 1.0, Rgba::BLACK);
		renderer.frame_timings()
	};
	let t = frame(&tiles(Rgba::WHITE));
	assert_eq!((t.passes, t.draws), (2, 16), "a full redraw issues every shape");
	let t = frame(&tiles(Rgba::new(1.0, 0.0, 0.0, 1.0)));
	assert_eq!((t.passes, t.draws), (2, 2), "the damaged tile issues its own two shapes");
}

/// Sixteen 128 px tiles with a square each: half of them changing is
/// redrawn alone, three quarters redraw the frame whole, the squares
/// that did not change included.
#[cfg_attr(not(target_os = "macos"), test)]
fn damage_of_most_of_a_frame_redraws_all_of_it() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let tiles = |hot: usize| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		for i in 0..16 {
			let (x, y) = ((i % 4) as f32 * 128.0 + 32.0, (i / 4) as f32 * 128.0 + 32.0);
			let color = if i < hot {
				Rgba::new(1.0, 0.0, 0.0, 1.0)
			} else {
				Rgba::WHITE
			};
			fill(&mut scene, Rect::new(x, y, 24.0, 24.0), color);
		}
		scene
	};
	let shown = |renderer: &mut Renderer, scene: &Scene| {
		renderer.render_offscreen(&gpu, scene, &mut NoGlyphs, 512, 512, 1.0, Rgba::BLACK);
		renderer.offscreen_texels(&gpu)
	};
	shown(&mut renderer, &tiles(0));
	shown(&mut renderer, &tiles(8));
	assert_eq!(renderer.root.damage.redraw, Some(vec![[0, 0, 512, 256]]), "half the frame");
	shown(&mut renderer, &tiles(0));
	let whole = shown(&mut renderer, &tiles(12));
	assert_eq!(renderer.root.damage.redraw, Some(vec![[0, 0, 512, 512]]), "three quarters of it");
	assert_eq!(whole, shown(&mut Renderer::new(&gpu), &tiles(12)), "as a first frame draws it");
}

#[test]
fn draws_reach_only_rects_their_bounds_touch() {
	let g = Globals {
		origin:   Vec2::new(10.0, 0.0),
		size:     Size::new(256.0, 256.0),
		scale:    2.0,
		edge:     1.0,
		viewport: Vec2::ZERO,
	};
	let draw = |bounds| Draw { pipe: Pipe::Fill, tex: Tex::Dummy, range: 0..1, bounds };
	let d = draw(Rect::new(10.0, 0.0, 8.0, 8.0));
	assert!(reaches(&d, &g, [0, 0, 4, 4]));
	assert!(reaches(&d, &g, [17, 0, 8, 8]), "within the pad");
	assert!(!reaches(&d, &g, [19, 0, 8, 8]));
	assert!(reaches(&draw(Rect::new(f32::NAN, 0.0, 1.0, 1.0)), &g, [100, 100, 4, 4]));
}

#[test]
fn window_frames_that_draw_nothing_keep_the_frame_version() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut scene, Rect::new(4.0, 4.0, 20.0, 20.0), Rgba::WHITE);
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!(t.passes, 2, "the root pass and the copy");
	let first = renderer.frame_version;
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!(
		(renderer.frame_version, t.passes, t.draws),
		(first, 1, 0),
		"unchanged: the copy alone"
	);
	let image = renderer.render_to_texture(&gpu, &scene, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK);
	renderer.remove_image(image);
	frame(&mut renderer, &gpu, &scene);
	assert_eq!(renderer.frame_version, first, "a side render leaves the window's pixels");
	fill(&mut scene, Rect::new(30.0, 30.0, 10.0, 10.0), Rgba::WHITE);
	frame(&mut renderer, &gpu, &scene);
	assert!(renderer.frame_version > first);
}

#[test]
fn side_renders_leave_the_root_canvas_alone() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut scene, Rect::new(4.0, 4.0, 20.0, 20.0), Rgba::WHITE);
	assert!(frame(&mut renderer, &gpu, &scene).full_redraw, "the first frame draws in full");
	assert!(!frame(&mut renderer, &gpu, &scene).full_redraw);
	let image = renderer.render_to_texture(&gpu, &scene, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK);
	renderer.remove_image(image);
	let t = frame(&mut renderer, &gpu, &scene);
	assert!(!t.full_redraw, "a side render of another size keeps the window's frame");
	assert_eq!(t.created, 0, "and its target");
	assert_eq!((t.side_renders, t.side_created), (1, 1), "the side render made its own target");
	let image = renderer.render_to_texture(&gpu, &scene, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK);
	renderer.remove_image(image);
	let t = frame(&mut renderer, &gpu, &scene);
	assert!(!t.full_redraw);
	assert_eq!((t.side_renders, t.side_created), (1, 0), "a repeated size reuses its target");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn fragments_draw_like_their_inline_layer() {
	let gpu = test_gpu::device().unwrap();
	let rect = Rect::new(10.0, 12.0, 40.0, 30.0);
	let backdrop = |scene: &mut Scene| {
		fill(scene, Rect::new(0.0, 0.0, 64.0, 64.0), Rgba::new(0.3, 0.3, 0.3, 1.0));
	};
	let mut referenced = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	backdrop(&mut referenced);
	referenced.fragment(rect, &fragment(1, FragmentId::next()));
	let mut inline = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	backdrop(&mut inline);
	let local = Rect::new(0.0, 0.0, 40.0, 30.0);
	let mut layer = Layer::new(local);
	layer.transform = Mat4::from_translation(rect.origin().extend(0.0));
	inline.push_layer(layer);
	inline.push_clip(local, Radii::ZERO);
	content(&mut inline);
	inline.pop_clip();
	inline.pop_layer();
	let draw = |scene: &Scene| {
		Renderer::new(&gpu).render_to_image(&gpu, scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK)
	};
	let (a, b) = (draw(&referenced), draw(&inline));
	for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
		let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
		assert!(off <= Some(1), "pixel {} {}: {p:?} vs {q:?}", i % 64, i / 64);
	}
}

/// Four dirty fragment canvases never rendered, each with enough
/// commands to cost more than the handoff ([`CMD_MS`], [`HANDOFF_MS`]),
/// plan on the planning threads and draw like their content inlined.
#[cfg(native)]
#[test]
fn dirty_fragment_canvases_plan_on_the_planners_like_inline_content() {
	let gpu = Gpu::new().unwrap();
	let size = Size::new(40.0, 30.0);
	let dots = |scene: &mut Scene, o: Vec2| {
		for i in 0..1024 {
			let (x, y) = ((i % 40) as f32, ((i / 40) % 30) as f32);
			let color = Rgba::new(x / 40.0, y / 30.0, 0.5, 0.8);
			fill(scene, Rect::from_origin_size(o + Vec2::new(x, y), Size::new(1.0, 1.0)), color);
		}
	};
	let at = |i: usize| {
		Rect::from_origin_size(
			Vec2::new(4.0 + 46.0 * (i % 2) as f32, 4.0 + 34.0 * (i / 2) as f32),
			size,
		)
	};
	let mut referenced = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut inline = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	for i in 0..4 {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		dots(&mut scene, Vec2::ZERO);
		let frag =
			Arc::new(Fragment { id: FragmentId::next(), version: 1, size, origin: Vec2::ZERO, scene });
		referenced.fragment(at(i), &frag);
		let r = at(i);
		inline.push_clip(r, Radii::ZERO);
		dots(&mut inline, r.origin());
		inline.pop_clip();
	}
	let (rendered, _) =
		Renderer::new(&gpu).plan_frame(&gpu, &referenced, &mut NoGlyphs, 96, 72, 1.0, Rgba::BLACK);
	assert!(!rendered.closed.is_empty(), "the canvases planned in planning jobs");
	let mut renderer = Renderer::new(&gpu);
	let a = renderer.render_to_image(&gpu, &referenced, &mut NoGlyphs, 96, 72, 1.0, Rgba::BLACK);
	assert_eq!(renderer.frame_timings().canvases, 4);
	let b =
		Renderer::new(&gpu).render_to_image(&gpu, &inline, &mut NoGlyphs, 96, 72, 1.0, Rgba::BLACK);
	for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
		let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
		assert!(off <= Some(1), "pixel {} {}: {p:?} vs {q:?}", i % 96, i / 96);
	}
}

/// Cheap fragment canvases, over two dependency levels, render in turn
/// on the caller's thread into one recorder, which stays open for the
/// root canvas.
#[test]
fn serial_fragment_canvases_share_one_recorder() {
	let gpu = Gpu::new().unwrap();
	let mut outer = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	content(&mut outer);
	outer.fragment(Rect::new(0.0, 0.0, 20.0, 15.0), &fragment(1, FragmentId::next()));
	let outer = Arc::new(Fragment {
		id:      FragmentId::next(),
		version: 1,
		size:    Size::new(40.0, 30.0),
		origin:  Vec2::ZERO,
		scene:   outer,
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(0.0, 0.0, 40.0, 30.0), &fragment(1, FragmentId::next()));
	scene.fragment(Rect::new(20.0, 30.0, 40.0, 30.0), &outer);
	let mut renderer = Renderer::new(&gpu);
	let (rendered, _) = renderer.plan_frame(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert_eq!(rendered.planned.len(), 3, "both levels rendered");
	assert!(rendered.closed.is_empty(), "nothing set aside before the root canvas");
	assert!(rendered.open.is_some(), "the root canvas records into their recorder");
}

/// The views kept current level by level while a frame's canvases
/// render are those listed afresh once they did, in a first frame and
/// in one that replans only the canvases that changed.
#[test]
fn views_kept_while_rendering_match_a_fresh_listing() {
	let gpu = Gpu::new().unwrap();
	let ids = [FragmentId::next(), FragmentId::next(), FragmentId::next()];
	let scene_of = |version: u64| {
		let mut outer = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		content(&mut outer);
		outer.fragment(Rect::new(0.0, 0.0, 20.0, 15.0), &fragment(version, ids[0]));
		let outer = Arc::new(Fragment {
			id: ids[1],
			version,
			size: Size::new(40.0, 30.0),
			origin: Vec2::ZERO,
			scene: outer,
		});
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(0.0, 0.0, 40.0, 30.0), &fragment(1, ids[2]));
		scene.fragment(Rect::new(20.0, 30.0, 40.0, 30.0), &outer);
		scene
	};
	let mut renderer = Renderer::new(&gpu);
	let same = |renderer: &Renderer, kept: &FragViews| {
		let fresh = renderer.fragments.views();
		let expected: HashMap<FragmentId, Arc<Published>> = renderer
			.fragments
			.map
			.iter()
			.filter_map(|(id, f)| Some((*id, Arc::clone(f.published.as_ref()?))))
			.collect();
		assert_eq!(kept.len(), expected.len());
		assert_eq!(fresh.len(), expected.len());
		for (id, published) in &expected {
			let held = kept.shared(*id).is_some_and(|p| Arc::ptr_eq(p, published));
			assert!(held, "{id:?} publishes what was kept for it");
			let persisted = fresh.shared(*id).is_some_and(|p| Arc::ptr_eq(p, published));
			assert!(persisted, "{id:?} persisted in Fragments::views");
		}
	};
	let (rendered, kept) =
		renderer.plan_frame(&gpu, &scene_of(1), &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert_eq!(rendered.planned.len(), 3);
	same(&renderer, &kept);
	drop((rendered, kept));
	renderer.render_offscreen(&gpu, &scene_of(1), &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	let (rendered, kept) =
		renderer.plan_frame(&gpu, &scene_of(2), &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert!(!rendered.planned.is_empty() && rendered.planned.len() < 3);
	same(&renderer, &kept);
}

/// A schedule filled into the last frame's allocations holds its own
/// frame's facts alone, and one taken back keeps no recording alive.
#[test]
fn schedules_reuse_allocations_without_leaking_frames() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let bounds = Rect::new(0.0, 0.0, 64.0, 64.0);
	let inner = fragment(1, FragmentId::next());
	let mut outer = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	content(&mut outer);
	outer.fragment(Rect::new(0.0, 0.0, 20.0, 15.0), &inner);
	let outer = Arc::new(Fragment {
		id:      FragmentId::next(),
		version: 1,
		size:    Size::new(40.0, 30.0),
		origin:  Vec2::ZERO,
		scene:   outer,
	});
	let mut nested = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	nested.fragment(Rect::new(0.0, 0.0, 40.0, 30.0), &outer);
	let first =
		renderer
			.fragments
			.schedule(&renderer.sh, &gpu.device, &nested, bounds, 1.0, Compose::Canvas);
	assert_eq!(first.order, [inner.id, outer.id]);
	assert_eq!(first.levels.iter().filter(|l| !l.is_empty()).count(), 2);
	let held = Arc::strong_count(&inner);
	renderer.fragments.recycle(first);
	assert_eq!(Arc::strong_count(&inner), held - 1, "taken back, it holds no recording");
	let lone = fragment(1, FragmentId::next());
	let mut flat = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	flat.fragment(Rect::new(0.0, 0.0, 40.0, 30.0), &lone);
	let second =
		renderer
			.fragments
			.schedule(&renderer.sh, &gpu.device, &flat, bounds, 1.0, Compose::Canvas);
	assert_eq!(second.order, [lone.id]);
	assert_eq!(second.levels.concat(), [lone.id], "no level keeps the last frame's canvases");
	assert!(second.latest.keys().eq([&lone.id]));
	assert!(second.waits.is_empty());
}

/// A freshly assembled root and a leaf publication keep the same graph.
/// The version-only change checks one canvas and reaches its parent by
/// the reverse edge; unrelated fragments are not checked.
#[test]
fn window_schedule_checks_only_the_published_leaf_and_matches_a_full_walk() {
	let gpu = Gpu::new().unwrap();
	let mut delta = Renderer::new(&gpu);
	let mut full = Renderer::new(&gpu);
	let leaf = fragment(1, FragmentId::next());
	let sibling = fragment(1, FragmentId::next());
	let parent = recording(Size::new(48.0, 36.0), |s| {
		s.fragment(Rect::new(2.0, 2.0, 40.0, 30.0), &leaf);
		// Drawing above its child makes the parent composite it.
		fill(s, Rect::new(0.0, 0.0, 4.0, 4.0), Rgba::WHITE);
	});
	let root = |y| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(4.0, y, 48.0, 36.0), &parent);
		scene.fragment(Rect::new(18.0, 34.0, 40.0, 30.0), &sibling);
		scene
	};
	let compare = |delta: &mut Renderer, full: &mut Renderer, y, planned| {
		full.fragments.scheduling.graph.versions_known = false;
		let a = frame(delta, &gpu, &root(y));
		let b = frame(full, &gpu, &root(y));
		assert_eq!((a.canvases, a.draws, a.passes), (b.canvases, b.draws, b.passes));
		assert_eq!(a.canvases, planned);
		assert_eq!(delta.offscreen_texels(&gpu), full.offscreen_texels(&gpu));
	};
	compare(&mut delta, &mut full, 4.0, 3);
	assert_eq!(delta.fragments.scheduling.graph.walks, 1);
	compare(&mut delta, &mut full, 4.0, 0);
	assert_eq!(delta.fragments.scheduling.graph.checked, 0);

	let next = fragment(2, leaf.id);
	delta.publish_fragment(&next);
	full.publish_fragment(&next);
	compare(&mut delta, &mut full, 4.0, 2);
	assert_eq!(delta.fragments.scheduling.graph.walks, 1);
	assert_eq!(delta.fragments.scheduling.graph.checked, 1);

	// A placement change really does walk visibility again.
	compare(&mut delta, &mut full, 6.0, 0);
	let graph = &delta.fragments.scheduling.graph;
	assert_eq!(graph.walks, 2);
	assert_eq!(graph.discoveries, 1, "a move does not rediscover the recordings");
}

/// A side render after window frames draws what a fresh renderer draws.
/// The present pass of those frames drew the leaf as a piece, so the
/// canvas of the recording that only places it planned in none of them,
/// while the leaf redrew there (a newer version published through the
/// kept recording, as the UI publishes a barrier's): the side render
/// plans that canvas again, though nothing it draws plans in it.
#[cfg_attr(not(target_os = "macos"), test)]
fn side_renders_draw_what_window_frames_changed_under_them() {
	let gpu = test_gpu::device().unwrap();
	let id = FragmentId::next();
	let outer = recording(Size::new(48.0, 36.0), |s| {
		s.fragment(Rect::new(4.0, 2.0, 40.0, 30.0), &fragment(1, id));
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(8.0, 8.0, 48.0, 36.0), &outer);
	let side = |renderer: &mut Renderer| {
		renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK)
	};
	let mut renderer = Renderer::new(&gpu);
	side(&mut renderer);
	let planned = renderer.fragments.get(outer.id).unwrap().planned;
	renderer.publish_fragment(&fragment(2, id));
	for _ in 0..2 {
		renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	}
	let leaf = renderer.fragments.get(id).unwrap().version;
	assert_eq!(leaf, 2, "the window frames drew the new leaf");
	let wrapper = renderer.fragments.get(outer.id).unwrap().planned;
	assert_eq!(wrapper, planned, "as a piece, under no canvas of the wrapper");
	let after = side(&mut renderer);
	let mut fresh = Renderer::new(&gpu);
	fresh.publish_fragment(&fragment(2, id));
	let expected = side(&mut fresh);
	for (i, (p, q)) in after.pixels.iter().zip(&expected.pixels).enumerate() {
		assert_eq!(p.0, q.0, "pixel {} {}", i % 64, i / 64);
	}
}

/// A canvas whose references zoom keeps its raster through a small
/// growth (it spares a raster every frame of the motion), so the frame
/// the zoom stops on shows it magnified, coarse. That frame asks for
/// another ([`Renderer::settling`]), which draws it at the exact scale
/// though nothing changed, and the frame after rests.
#[test]
fn a_raster_held_through_a_zoom_settles_on_the_next_frame() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let leaf = fragment(1, id);
	// Drawn at `k` times its size: its reference wants `k` texels per px.
	let scene_at = |k: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(4.0, 4.0, 40.0 * k, 30.0 * k), &leaf);
		scene
	};
	let raster = |renderer: &Renderer| renderer.fragments.get(id).unwrap().scale;
	frame(&mut renderer, &gpu, &scene_at(0.5));
	assert_eq!(raster(&renderer), 0.5);
	assert!(!renderer.settling(), "a first raster is exact");
	let zoomed = scene_at(0.53);
	frame(&mut renderer, &gpu, &zoomed);
	assert_eq!(raster(&renderer), 0.5, "held through the zoom");
	assert!(renderer.settling(), "the frame the zoom stopped on asks for another");
	let t = frame(&mut renderer, &gpu, &zoomed);
	assert!((raster(&renderer) - 0.53).abs() < 1e-4, "drawn at the exact scale");
	assert_eq!(t.canvases, 1, "the held canvas drew again, nothing else changed");
	assert!(!renderer.settling());
	assert_eq!(frame(&mut renderer, &gpu, &zoomed).canvases, 0, "then it rests");
}

/// A pane drawn zoomed in rasters at the scale it shows at, so its text
/// stays crisp, up to twice the device scale; one drawn barely smaller
/// keeps the device raster.
#[test]
fn a_magnified_fragment_rasters_at_the_scale_it_shows_up_to_twice_the_device() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let leaf = fragment(1, id);
	let scene_at = |k: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(4.0, 4.0, 40.0 * k, 30.0 * k), &leaf);
		scene
	};
	let raster = |renderer: &Renderer| renderer.fragments.get(id).unwrap().scale;
	frame(&mut renderer, &gpu, &scene_at(0.9));
	assert_eq!(raster(&renderer), 1.0, "a mild shrink keeps the device raster");
	let mut fresh = Renderer::new(&gpu);
	frame(&mut fresh, &gpu, &scene_at(1.4));
	assert!((raster(&fresh) - 1.4).abs() < 1e-4, "zoomed in: {}", raster(&fresh));
	let mut far = Renderer::new(&gpu);
	frame(&mut far, &gpu, &scene_at(3.0));
	assert_eq!(raster(&far), 2.0, "no more than twice the device scale");
}

/// A recording of `size` drawing what `record` records.
fn recording(size: Size, record: impl FnOnce(&mut Scene)) -> Arc<Fragment> {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	record(&mut scene);
	Arc::new(Fragment { id: FragmentId::next(), version: 1, size, origin: Vec2::ZERO, scene })
}

/// The pieces of `scene` in a 100 x 100 px frame at `scale` and the
/// fragments that hoist, when the present pass can composite it.
fn hoisted(scene: &Scene, scale: f32) -> Option<(Vec<Piece>, Vec<FragmentId>)> {
	let mut latest = HashMap::default();
	latest_versions(scene, 0, &HashMap::default(), None, &mut latest, &mut Default::default());
	let (mut stack, mut clips, mut pieces, mut hoists) =
		(Vec::new(), Vec::new(), Vec::new(), Vec::new());
	let mut hoisting = Hoisting {
		latest: &latest,
		scale,
		stack: &mut stack,
		clips: &mut clips,
		pieces: &mut pieces,
		hoists: &mut hoists,
	};
	hoisting
		.walk(scene, None, [0; 2], [0, 0, 100, 100])
		.then_some((pieces, hoists))
}

/// The present pass composites a scene's references once nothing but
/// plain clips and references follows the first: a fragment that only
/// places others dissolves into them, one that draws under them keeps a
/// canvas without them, each clipped to the boxes and clips around it.
#[test]
fn references_with_nothing_painted_over_them_are_hoisted() {
	let leaf = recording(Size::new(20.0, 10.0), content);
	let placer = recording(Size::new(30.0, 30.0), |s| {
		s.push_clip(Rect::new(0.0, 0.0, 30.0, 25.0), Radii::ZERO);
		s.fragment(Rect::new(2.0, 3.0, 20.0, 10.0), &leaf);
		s.fragment(Rect::new(15.0, 20.0, 20.0, 10.0), &leaf);
		s.pop_clip();
	});
	let framed = recording(Size::new(40.0, 20.0), |s| {
		fill(s, Rect::new(0.0, 0.0, 40.0, 20.0), Rgba::WHITE);
		s.fragment(Rect::new(4.0, 4.0, 20.0, 10.0), &leaf);
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut scene, Rect::new(0.0, 0.0, 100.0, 100.0), Rgba::BLACK);
	scene.fragment(Rect::new(10.0, 10.0, 30.0, 30.0), &placer);
	scene.fragment(Rect::new(50.0, 60.0, 40.0, 20.0), &framed);
	let (pieces, hoists) = hoisted(&scene, 1.0).expect("references last");
	let piece = |id, at, clip| Piece { id, at, clip };
	assert_eq!(pieces, [
		piece(leaf.id, [12, 13], [10, 10, 40, 35]),
		piece(leaf.id, [25, 30], [10, 10, 40, 35]),
		piece(framed.id, [50, 60], [0, 0, 100, 100]),
		piece(leaf.id, [54, 64], [50, 60, 90, 80]),
	]);
	assert_eq!(hoists, [framed.id], "the placer has no canvas, the framed one keeps its fill");
	let (doubled, _) = hoisted(&scene, 2.0).expect("whole px at any whole scale");
	assert_eq!(doubled[1], piece(leaf.id, [50, 60], [20, 20, 80, 70]));
}

/// What is painted after a reference may cover it, a rounded clip or a
/// layer cannot be a scissor, and a scaled or half-px reference is no
/// copy of texels: such a scene's own canvas composites its fragments,
/// and such a fragment stays one piece.
#[test]
fn references_that_need_compositing_are_not_hoisted() {
	let leaf = recording(Size::new(20.0, 10.0), content);
	let reference = |s: &mut Scene| s.fragment(Rect::new(2.0, 3.0, 20.0, 10.0), &leaf);
	let refused = |record: &dyn Fn(&mut Scene)| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		record(&mut scene);
		hoisted(&scene, 1.0).is_none()
	};
	assert!(refused(&|s| fill(s, Rect::new(0.0, 0.0, 5.0, 5.0), Rgba::WHITE)), "no reference");
	assert!(refused(&|s| {
		reference(s);
		fill(s, Rect::new(0.0, 0.0, 5.0, 5.0), Rgba::WHITE);
	}));
	assert!(refused(&|s| {
		s.push_clip(Rect::new(0.0, 0.0, 50.0, 50.0), Radii::all(4.0));
		reference(s);
		s.pop_clip();
	}));
	assert!(refused(&|s| s.fragment(Rect::new(2.5, 3.0, 20.0, 10.0), &leaf)), "half a px");
	assert!(refused(&|s| s.fragment(Rect::new(2.0, 3.0, 10.0, 5.0), &leaf)), "scaled");
	assert!(refused(&|s| {
		s.push_layer(Layer::new(Rect::new(0.0, 0.0, 50.0, 50.0)));
		reference(s);
		s.pop_layer();
	}));
	// Inside another fragment the same recordings are one piece each.
	let covered = recording(Size::new(30.0, 30.0), |s| {
		reference(s);
		fill(s, Rect::new(0.0, 0.0, 5.0, 5.0), Rgba::WHITE);
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(10.0, 10.0, 30.0, 30.0), &covered);
	let (pieces, hoists) = hoisted(&scene, 1.0).expect("the scene itself only references");
	assert_eq!(pieces, [Piece { id: covered.id, at: [10, 10], clip: [0, 0, 100, 100] }]);
	assert!(hoists.is_empty());
}

/// A layer faded out altogether after the references covers none of
/// them, whatever it holds: they stay hoisted, the ones after it too. One
/// that shows at all, or that a value slot may fade in as it composites,
/// leaves them to the scene's canvas.
#[test]
fn a_faded_out_layer_after_the_references_leaves_them_hoisted() {
	let leaf = recording(Size::new(20.0, 10.0), content);
	let layer = |opacity: f32| {
		let mut layer = Layer::new(Rect::new(0.0, 0.0, 50.0, 50.0));
		layer.opacity = opacity;
		layer
	};
	let scene_of = |layer: Layer| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(2.0, 3.0, 20.0, 10.0), &leaf);
		scene.push_layer(layer);
		fill(&mut scene, Rect::new(0.0, 0.0, 50.0, 50.0), Rgba::WHITE);
		scene.push_layer(Layer::new(Rect::new(0.0, 0.0, 5.0, 5.0)));
		scene.pop_layer();
		scene.pop_layer();
		scene.fragment(Rect::new(30.0, 30.0, 20.0, 10.0), &leaf);
		scene
	};
	let (pieces, _) = hoisted(&scene_of(layer(0.0)), 1.0).expect("nothing shows over them");
	assert_eq!(pieces.iter().map(|p| p.at).collect::<Vec<_>>(), [[2, 3], [30, 30]]);
	assert!(hoisted(&scene_of(layer(0.5)), 1.0).is_none(), "a layer that shows");
	let mut slotted = layer(0.0);
	slotted.slot = Some(crate::SlotId::next());
	assert!(hoisted(&scene_of(slotted), 1.0).is_none(), "a slot may fade it in");
}

/// A window frame whose copy draws the scene's fragment canvases itself
/// shows what the root canvas compositing them shows, with a canvas and
/// passes fewer.
#[test]
fn fragments_drawn_by_the_copy_match_the_root_canvas_compositing_them() {
	let gpu = Gpu::new().unwrap();
	let leaf = recording(Size::new(40.0, 30.0), content);
	let small = recording(Size::new(20.0, 10.0), |s| {
		fill(s, Rect::new(0.0, 0.0, 20.0, 10.0), Rgba::new(0.9, 0.6, 0.1, 0.7));
	});
	// Only places others, the second past its right and bottom edges.
	let placer = recording(Size::new(60.0, 50.0), |s| {
		s.push_clip(Rect::new(0.0, 0.0, 60.0, 50.0), Radii::ZERO);
		s.fragment(Rect::new(4.0, 4.0, 40.0, 30.0), &leaf);
		s.fragment(Rect::new(30.0, 26.0, 40.0, 30.0), &leaf);
		s.pop_clip();
	});
	// Draws under the one it references.
	let framed = recording(Size::new(30.0, 20.0), |s| {
		fill(s, Rect::new(0.0, 0.0, 30.0, 20.0), Rgba::new(0.2, 0.7, 0.3, 0.6));
		s.fragment(Rect::new(6.0, 5.0, 20.0, 10.0), &small);
	});
	let scene_of = |sealed: bool| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		fill(&mut scene, Rect::new(0.0, 0.0, 96.0, 80.0), Rgba::new(0.1, 0.1, 0.3, 1.0));
		scene.fragment(Rect::new(8.0, 6.0, 60.0, 50.0), &placer);
		scene.fragment(Rect::new(60.0, 56.0, 30.0, 20.0), &framed);
		// Something painted after the references leaves them to the root
		// canvas, and paints nothing.
		if sealed {
			fill(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0), Rgba::TRANSPARENT);
		}
		scene
	};
	let (w, h) = (96, 80);
	let shown = |scene: &Scene| {
		let mut renderer = Renderer::new(&gpu);
		renderer.render_offscreen(&gpu, scene, &mut NoGlyphs, w, h, 1.0, Rgba::BLACK);
		let t = renderer.frame_timings();
		// Shown again unchanged, as any later frame.
		renderer.render_offscreen(&gpu, scene, &mut NoGlyphs, w, h, 1.0, Rgba::BLACK);
		assert_eq!(renderer.frame_timings().canvases, 0, "nothing replans");
		(renderer.offscreen_texels(&gpu), t)
	};
	let (direct, t) = shown(&scene_of(false));
	let (composited, u) = shown(&scene_of(true));
	assert_eq!((t.canvases, u.canvases), (3, 4), "the placer needs no canvas");
	assert!(t.passes < u.passes, "{} passes against {}", t.passes, u.passes);
	assert_eq!(direct.len(), (w * h * 4) as usize);
	let off = direct
		.iter()
		.zip(&composited)
		.map(|(a, b)| a.abs_diff(*b))
		.max();
	assert!(off <= Some(1), "texels differ by {off:?}");
}

/// A window whose scene only places fragments leaves its own canvas
/// blank: the copy clears the drawable to the window's color instead of
/// copying that canvas, and shows what the root canvas compositing the
/// fragments shows.
#[cfg_attr(not(target_os = "macos"), test)]
fn a_blank_root_canvas_shows_as_the_windows_color_under_its_pieces() {
	let gpu = test_gpu::device().unwrap();
	let leaf = recording(Size::new(40.0, 30.0), content);
	let scene_of = |sealed: bool| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(8.0, 6.0, 40.0, 30.0), &leaf);
		// Painted after the reference, which the root canvas then
		// composites, and painting nothing.
		if sealed {
			fill(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0), Rgba::TRANSPARENT);
		}
		scene
	};
	// Translucent: premultiplied in the drawable.
	let clear = Rgba::new(1.0, 0.0, 0.2, 0.2);
	let shown = |scene: &Scene| {
		let mut renderer = Renderer::new(&gpu);
		renderer.render_offscreen(&gpu, scene, &mut NoGlyphs, 64, 48, 1.0, clear);
		(renderer.offscreen_texels(&gpu), renderer.root.blank())
	};
	let (direct, blank) = shown(&scene_of(false));
	let (composited, drawn) = shown(&scene_of(true));
	assert!(blank && !drawn, "only the scene that places alone leaves its canvas blank");
	assert_eq!(direct[..4], [10, 0, 51, 51], "the window's color, BGRA");
	let off = direct
		.iter()
		.zip(&composited)
		.map(|(a, b)| a.abs_diff(*b))
		.max();
	assert!(direct.len() == 64 * 48 * 4 && off <= Some(1), "texels differ by {off:?}");
}

/// A reference to a fragment whose canvas drew nothing costs the canvas
/// around it no draw and no pixel; the fragment is composited once it
/// draws, and no longer when it is emptied again.
#[test]
fn fragments_that_drew_nothing_are_not_composited() {
	let gpu = Gpu::new().unwrap();
	let id = FragmentId::next();
	// Empty but for version 2, which holds a square.
	let hollow = |version: u64| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		if version == 2 {
			fill(&mut scene, Rect::new(4.0, 4.0, 16.0, 16.0), Rgba::WHITE);
		}
		Arc::new(Fragment { id, version, size: Size::new(40.0, 30.0), origin: Vec2::ZERO, scene })
	};
	let scene_of = |version: Option<u64>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		fill(&mut scene, Rect::new(0.0, 0.0, 64.0, 64.0), Rgba::new(0.1, 0.1, 0.3, 1.0));
		if let Some(version) = version {
			scene.fragment(Rect::new(8.0, 6.0, 40.0, 30.0), &hollow(version));
		}
		// Painted after the reference: the root canvas composites it.
		scene.ring(Rect::new(2.0, 2.0, 60.0, 60.0), Radii::ZERO, 1.0, &Paint::Solid(Rgba::WHITE));
		scene
	};
	let shown = |renderer: &mut Renderer, version: Option<u64>| {
		let scene = scene_of(version);
		renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
		(renderer.offscreen_texels(&gpu), renderer.frame_timings().draws)
	};
	let (bare, draws) = shown(&mut Renderer::new(&gpu), None);
	let mut renderer = Renderer::new(&gpu);
	let (empty, empty_draws) = shown(&mut renderer, Some(1));
	assert_eq!(empty, bare, "an empty fragment changes no pixels");
	assert_eq!(empty_draws, draws, "an empty fragment adds no draw");
	let (square, _) = shown(&mut renderer, Some(2));
	assert_ne!(square, bare, "a fragment that draws is composited");
	assert_eq!(shown(&mut renderer, Some(3)).0, bare, "and was emptied");
}

/// The window's frame version follows what the copy draws besides the
/// root canvas: the same pieces keep it (the frame needs no present), a
/// piece whose canvas redrew or that moved advances it.
#[test]
fn pieces_drawn_by_the_copy_advance_the_frame_version() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let scene_of = |version: u64, x: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(x, 4.0, 40.0, 30.0), &fragment(version, id));
		scene
	};
	let mut frame = |scene: &Scene| {
		renderer.render_offscreen(&gpu, scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
		renderer.frame_version
	};
	let first = frame(&scene_of(1, 4.0));
	assert_eq!(frame(&scene_of(1, 4.0)), first, "the same pieces");
	let redrawn = frame(&scene_of(2, 4.0));
	assert!(redrawn > first, "a piece's canvas redrew");
	assert!(frame(&scene_of(2, 8.0)) > redrawn, "a piece moved");
}

/// Fragment passes handed to the courier for submission draw what passes
/// submitted on the caller's thread do, and a side render that follows
/// waits for them: it composites the canvases they drew without planning
/// them again.
#[cfg(native)]
#[test]
fn passes_submitted_ahead_draw_like_passes_submitted_here() {
	let gpu = Gpu::new().unwrap();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(0.0, 0.0, 40.0, 30.0), &fragment(1, FragmentId::next()));
	scene.fragment(Rect::new(20.0, 30.0, 40.0, 30.0), &fragment(2, FragmentId::next()));
	let mut renderer = Renderer::new(&gpu);
	renderer.render_offscreen(
		&gpu,
		&Scene::new(stencil_color::Rgba8::TRANSPARENT),
		&mut NoGlyphs,
		64,
		64,
		1.0,
		Rgba::BLACK,
	);
	let (mut rendered, _) =
		renderer.plan_frame(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert_eq!(rendered.planned.len(), 2);
	let commands = rendered.take_commands(&gpu.device);
	renderer
		.fragments
		.submit_ahead(&gpu.device, rendered, commands);
	assert!(renderer.fragments.ahead.is_some(), "the courier has them");
	let ahead = renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert!(renderer.fragments.ahead.is_none(), "the side render waited for them");
	assert_eq!(renderer.frame_timings().canvases, 0, "it planned no canvas again");
	let here =
		Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	for (i, (p, q)) in ahead.pixels.iter().zip(&here.pixels).enumerate() {
		assert_eq!(p.0, q.0, "pixel {} {}", i % 64, i / 64);
	}
}

/// A window frame the courier is still showing ends before the next
/// render plans: the books kept between frames do not wait for it, a
/// side render does, lets its canvases end their frame and draws what a
/// renderer that submitted on its own thread draws.
#[cfg(native)]
#[test]
fn a_frame_shown_ahead_ends_before_the_next_render() {
	let gpu = Gpu::new().unwrap();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(0.0, 0.0, 40.0, 30.0), &fragment(1, FragmentId::next()));
	scene.fragment(Rect::new(20.0, 30.0, 40.0, 30.0), &fragment(2, FragmentId::next()));
	let mut renderer = Renderer::new(&gpu);
	renderer.render_offscreen(
		&gpu,
		&Scene::new(stencil_color::Rgba8::TRANSPARENT),
		&mut NoGlyphs,
		64,
		64,
		1.0,
		Rgba::BLACK,
	);
	let (mut rendered, _) =
		renderer.plan_frame(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	let commands = rendered.take_commands(&gpu.device);
	renderer
		.fragments
		.submit_ahead(&gpu.device, rendered, commands);
	// As `Renderer::present` leaves a frame it handed the courier whole.
	renderer.ending = true;
	renderer.publish_fragment(&fragment(3, FragmentId::next()));
	assert!(renderer.ending, "publishing a fragment plans nothing");
	let ahead = renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert!(!renderer.ending, "the side render had the frame end");
	assert!(renderer.fragments.ahead.is_none(), "once the courier was done with it");
	let here =
		Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	for (i, (p, q)) in ahead.pixels.iter().zip(&here.pixels).enumerate() {
		assert_eq!(p.0, q.0, "pixel {} {}", i % 64, i / 64);
	}
}

/// A window's renderer past its setup (Linux Vulkan, Windows) leaves a
/// capture's submission to the courier, where a submit that sits in the
/// driver holds nobody up: while the courier is still on it, trimming
/// leaves it there and the renderer says it is submitting, so a window
/// draws nothing rather than wait. Whatever plans next lands it, ends its
/// canvases' frame and draws the pixels a capture submitted on the caller's
/// thread holds.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn a_capture_goes_to_the_courier_and_holds_nobody_up() {
	use crate::renderer::Held;

	/// Keeps the courier busy until the test lets go of the sender (also
	/// when an assertion unwinds, so a failure cannot hang the courier's
	/// join).
	struct Hold(flume::Receiver<()>);
	impl Cargo for Hold {
		type Out = ();

		fn run(self) {
			let _ = self.0.recv();
		}
	}

	let gpu = Gpu::new().unwrap();
	if cfg!(target_os = "linux") && gpu.api() != crate::gpu::Api::Vulkan {
		// OpenGL submits on its own worker thread already.
		return;
	}
	let blank = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut source = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut source, Rect::new(4.0, 2.0, 12.0, 8.0), Rgba::WHITE);
	let shows = |renderer: &mut Renderer, image: crate::ImageId| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.image(
			Rect::new(0.0, 0.0, 32.0, 16.0),
			Radii::ZERO,
			image,
			1.0,
			crate::Sampling::Nearest,
		);
		renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK)
	};
	let mut here = Renderer::new(&gpu);
	let image = here.render_to_texture(&gpu, &source, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK);
	assert_eq!(here.held, None, "a renderer setting up submits it on its own thread");
	let expected = shows(&mut here, image);
	assert_ne!(expected.pixels[5 * 32 + 8].0, expected.pixels[0].0, "the capture holds the fill");

	let mut renderer = Renderer::new(&gpu);
	// A frame submitted on this thread ends the setup.
	renderer.render_offscreen(&gpu, &blank, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK);
	// Declared after the renderer: dropped first, before it joins the courier.
	let (gate, held_up) = flume::bounded::<()>(0);
	assert!(renderer.fragments.courier.send(Flight::new(Hold(held_up))));
	let image = renderer.render_to_texture(&gpu, &source, &mut NoGlyphs, 32, 16, 1.0, Rgba::BLACK);
	assert_eq!(renderer.held, Some(Held::Side([32, 16])), "the courier submits it");
	assert!(renderer.submitting());
	assert_eq!(renderer.trim_fragments(), None);
	assert!(renderer.submitting(), "trimming left it to the courier instead of running it here");
	drop(gate);
	let shown = shows(&mut renderer, image);
	assert_eq!(renderer.held, None, "the next render landed it and ended its frame");
	assert!(!renderer.submitting());
	for (i, (p, q)) in shown.pixels.iter().zip(&expected.pixels).enumerate() {
		assert_eq!(p.0, q.0, "pixel {} {}", i % 32, i / 32);
	}
}

/// A flight's cargo runs once, whoever gets to it: taken back by the
/// caller, the courier leaves it; flown by the courier, the caller
/// collects what it yielded once, and nothing when it panicked there.
/// Waiting for one (a surface for the frame on its way to it) runs it
/// when nobody has and leaves what it yielded to collect.
#[cfg(native)]
#[test]
fn a_flight_runs_its_cargo_once() {
	use std::sync::atomic::{AtomicU32, Ordering};

	struct Count(Arc<AtomicU32>);
	impl Cargo for Count {
		type Out = u32;

		fn run(self) -> u32 {
			self.0.fetch_add(1, Ordering::Relaxed) + 1
		}
	}
	struct Boom;
	impl Cargo for Boom {
		type Out = ();

		fn run(self) {
			panic!("the cargo fails");
		}
	}
	let runs = Arc::new(std::sync::atomic::AtomicU32::new(0));
	let reclaimed = Flight::new(Count(Arc::clone(&runs)));
	assert_eq!(reclaimed.land(), Some(1));
	reclaimed.fly();
	assert_eq!(reclaimed.land(), None, "collected once");
	let flown = Flight::new(Count(Arc::clone(&runs)));
	let mut courier = Courier::default();
	assert!(courier.send(flown.clone()));
	assert_eq!(flown.land(), Some(2));
	drop(courier);
	assert_eq!(runs.load(Ordering::Relaxed), 2);
	let waited = Flight::new(Count(Arc::clone(&runs)));
	waited.wait();
	waited.wait();
	assert_eq!(waited.land(), Some(3), "run once, by the first wait, and still to collect");
	let failed = Flight::new(Boom);
	failed.fly();
	assert_eq!(failed.land(), None, "a panic on the courier is not the caller's");
}

/// A lone canvas, too little work to share, or no worker keep a level on
/// the caller's thread.
#[cfg(native)]
#[test]
fn offload_keeps_cheap_or_lone_canvases_on_the_caller() {
	assert!(offload(&[], 4, HANDOFF_MS).is_empty());
	assert!(offload(&[50.0], 4, HANDOFF_MS).is_empty());
	assert!(offload(&[HANDOFF_MS / 2.0; 3], 4, HANDOFF_MS).is_empty());
	assert!(offload(&[5.0, 0.01, 0.01], 4, HANDOFF_MS).is_empty(), "too little caller work");
	assert!(offload(&[0.01, 5.0], 4, HANDOFF_MS).is_empty(), "remote too small");
	assert!(offload(&[0.15, 0.15], 4, 0.3).is_empty(), "recent slow handoff");
	assert!(offload(&[5.0, 5.0], 0, HANDOFF_MS).is_empty(), "no worker");
	assert!(offload(&[f64::NAN, 5.0], 4, HANDOFF_MS).is_empty(), "unknown cost");
}

/// Workers take batches in reader order, with enough work left over to
/// overlap on the caller. A level of small canvases can pay as a whole.
#[cfg(native)]
#[test]
fn offload_spreads_costly_canvases_over_the_workers() {
	assert_eq!(offload(&[1.0, 1.0], 4, HANDOFF_MS).as_slice(), &[1]);
	// Idle workers each take a canvas; the caller keeps the last (no batch
	// above half of what remains).
	assert_eq!(offload(&[1.0, 2.0, 1.0, 1.0], 4, HANDOFF_MS).as_slice(), &[1, 2, 3]);
	assert_eq!(offload(&[2.0, 1.0, 1.0, 1.0], 1, HANDOFF_MS).as_slice(), &[1]);
	assert_eq!(offload(&[HANDOFF_MS / 2.0; 9], 2, HANDOFF_MS).as_slice(), &[3, 6]);
}

/// A separable 7-tap box blur confined to an area (`v4`, relative to the
/// layer's bounds; `params[2]` in local px for the planner): a stand-in
/// for an area-confined spatial filter reading its input in place.
const BAND_BLUR: &str = "
fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
let at = spatial_src_at();
let local = spatial_local(pos.xy).xy - fp.v[3].xy;
let area = fp.v[4];
if any(local < area.xy) || any(local > area.xy + area.zw) {
	return textureLoad(src, q + vec2i(at), 0);
}
let axis = select(vec2f(0.0, 1.0), vec2f(1.0, 0.0), fp.n == 0);
var sum = vec4f(0.0);
for (var i = -3; i <= 3; i++) {
	sum += spatial_sample_at(pos.xy + axis * f32(i), at);
}
return sum / 7.0;
}
";

/// The kind of [`BAND_BLUR`].
fn band_blur() -> crate::FilterKind {
	fn margin(_: &[[f32; 4]]) -> f32 {
		3.0
	}
	fn area(p: &[[f32; 4]]) -> Option<Rect> {
		p.get(2).map(|r| Rect::new(r[0], r[1], r[2], r[3]))
	}
	crate::register_filter(crate::FilterDesc {
		label: "canvas test band blur",
		wgsl: BAND_BLUR.into(),
		margin,
		passes: 2,
		spatial: Some(crate::Spatial { area: Some(area), ..crate::Spatial::default() }),
	})
}

/// A fragment layer blurring a band at its bottom (a scroll edge) filters
/// the band straight from the fragment's canvas: no pass copies the
/// band out first, and it draws like the same blur over inline content.
#[cfg_attr(not(target_os = "macos"), test)]
fn edge_bands_blur_straight_from_the_canvas() {
	let gpu = test_gpu::device().unwrap();
	// A strip ending at the canvas edge, then one with sharp content
	// below it. Only the 3px sampling margin extends past the strip.
	check_blur_band(&gpu, 18.0, 21);
	check_blur_band(&gpu, 5.0, 11);
}

fn check_blur_band(gpu: &Gpu, height: f32, read_height: u32) {
	let rect = Rect::new(10.0, 12.0, 40.0, 30.0);
	let mut renderer = Renderer::new(gpu);
	let kind = band_blur();
	let blur = |area: Rect, bounds: Rect| {
		let r = [area.x, area.y, area.w, area.h];
		let rel = [area.x - bounds.x, area.y - bounds.y, area.w, area.h];
		crate::Filter::Custom { kind, params: vec![rel, [0.0; 4], r].into(), aux: None, shape: None }
	};
	let backdrop = |scene: &mut Scene| {
		fill(scene, Rect::new(0.0, 0.0, 64.0, 64.0), Rgba::new(0.3, 0.3, 0.3, 1.0));
	};
	let id = FragmentId::next();
	let mut referenced = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	backdrop(&mut referenced);
	let mut layer = Layer::new(rect);
	layer.filters.push(blur(
		Rect::from_origin_size(rect.origin() + Vec2::new(0.0, 12.0), Size::new(rect.w, height)),
		rect,
	));
	referenced.push_layer(layer);
	referenced.fragment(rect, &fragment(1, id));
	referenced.pop_layer();
	frame(&mut renderer, gpu, &referenced);
	let ops = &renderer.root.bufs.ops;
	let mut passes = ops.iter().filter_map(|op| match op {
		Op::Filter { extent, src, .. } => Some((*src, extent[1])),
		_ => None,
	});
	assert_eq!(passes.next(), Some((Tex::Fragment(id), read_height)));
	assert_eq!(passes.next().map(|(_, h)| h), Some(read_height));
	assert!(
		!ops.iter().any(|op| matches!(
			op,
			Op::Pass { target: Tex::Pool(_), draws, .. }
				if draws.iter().any(|d| d.tex == Tex::Fragment(id))
		)),
		"no pass copies the band out of the canvas"
	);
	let a = renderer.render_to_image(gpu, &referenced, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	let mut inline = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	backdrop(&mut inline);
	let local = Rect::new(0.0, 0.0, 40.0, 30.0);
	let mut layer = Layer::new(local);
	layer.transform = Mat4::from_translation(rect.origin().extend(0.0));
	layer
		.filters
		.push(blur(Rect::new(0.0, 12.0, 40.0, height), local));
	inline.push_layer(layer);
	inline.push_clip(local, Radii::ZERO);
	content(&mut inline);
	inline.pop_clip();
	inline.pop_layer();
	let b = renderer.render_to_image(gpu, &inline, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
		let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
		assert!(off <= Some(2), "pixel {} {}: {p:?} vs {q:?}", i % 64, i / 64);
	}
}

#[test]
fn unchanged_fragments_replan_nothing() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let rect = Rect::new(8.0, 8.0, 40.0, 30.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(rect, &fragment(1, id));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1);
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!((t.canvases, t.full_redraw), (0, false), "an unchanged version replans nothing");
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(rect, &fragment(2, id));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1, "a new version replans");
	// A reference that cannot show plans nothing and keeps the canvas.
	let mut hidden = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 64.0, 64.0));
	layer.opacity = 0.0;
	hidden.push_layer(layer);
	hidden.fragment(rect, &fragment(2, id));
	hidden.pop_layer();
	hidden.fragment(Rect::new(500.0, 8.0, 40.0, 30.0), &fragment(2, id));
	assert_eq!(frame(&mut renderer, &gpu, &hidden).canvases, 0);
	assert!(renderer.fragments.get(id).is_some(), "an unshown fragment's canvas stays warm");
	assert_eq!(frame(&mut renderer, &gpu, &hidden).canvases, 0, "and is not planned");
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!(
		(t.canvases, t.created),
		(0, 0),
		"shown again unchanged, it replans nothing and needs no target"
	);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(rect, &fragment(3, id));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1, "a new version replans");
}

/// After GPU work failed (a Mac waking from sleep, an iPhone app sent to
/// the background), [`Renderer::reset_caches`] has every canvas draw again
/// in full, an unchanged fragment's too: its pixels may never have been
/// drawn, and nothing else would replan it until its size changed.
#[test]
fn reset_caches_replans_unchanged_fragments_in_full() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(8.0, 8.0, 40.0, 30.0), &fragment(1, id));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0, "unchanged, it replans nothing");
	renderer.reset_caches();
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1, "reset, it draws again");
	let canvas = &renderer.fragments.get(id).unwrap().canvas;
	assert!(!canvas.damage.full_redraw, "in full: the redraw it owed is done");
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0, "and then rests again");
}

/// A hidden canvas ages by wall time, between frames too, and a removed
/// fragment's canvas goes at once; drawn again, it starts over.
#[test]
fn hidden_canvases_age_without_frames_and_removed_ones_go_at_once() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let (kept, removed) = (FragmentId::next(), FragmentId::next());
	let rect = Rect::new(8.0, 8.0, 40.0, 30.0);
	let mut both = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	both.fragment(rect, &fragment(1, kept));
	both.fragment(Rect::new(8.0, 40.0, 40.0, 20.0), &fragment(1, removed));
	assert_eq!(frame(&mut renderer, &gpu, &both).canvases, 2);
	renderer.remove_fragment(removed);
	assert!(renderer.fragments.get(removed).is_none(), "a removed fragment's canvas goes");
	assert!(renderer.fragments.get(kept).is_some());
	frame(&mut renderer, &gpu, &Scene::new(stencil_color::Rgba8::TRANSPARENT));
	let now = Instant::now();
	let age = RenderOptions::default().fragment_retain_age;
	let due = renderer.fragments.trim(&renderer.sh, now);
	assert!(due.is_some_and(|d| d <= age), "a hidden canvas stays for a while");
	assert!(renderer.fragments.get(kept).is_some());
	let later = now + age + Duration::from_secs(1);
	assert_eq!(renderer.fragments.trim(&renderer.sh, later), None, "none is left");
	assert!(renderer.fragments.get(kept).is_none(), "an old hidden canvas goes unframed");
	let t = frame(&mut renderer, &gpu, &both);
	assert_eq!(t.canvases, 2, "both draw anew");
}

/// The canvases of a screen switched away from (another tab's panes) stay
/// while the screen shown holds as much, however small the fixed budget:
/// switching back replans nothing and creates no target.
#[test]
fn a_screen_switched_away_from_stays_warm_within_a_screenful() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	renderer.set_options(&gpu, &RenderOptions { fragment_retain_bytes: 1, ..Default::default() });
	let (a, b) = (FragmentId::next(), FragmentId::next());
	let rect = Rect::new(8.0, 8.0, 40.0, 30.0);
	let screen = |id| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(rect, &fragment(1, id));
		scene
	};
	assert_eq!(frame(&mut renderer, &gpu, &screen(a)).canvases, 1);
	assert_eq!(frame(&mut renderer, &gpu, &screen(b)).canvases, 1);
	assert!(renderer.fragments.get(a).is_some(), "the screen switched away from stays");
	let t = frame(&mut renderer, &gpu, &screen(a));
	assert_eq!((t.canvases, t.created), (0, 0), "switched back, it is warm");
	assert!(renderer.fragments.get(b).is_some());
	frame(&mut renderer, &gpu, &Scene::new(stencil_color::Rgba8::TRANSPARENT));
	assert!(
		renderer.fragments.get(a).is_none() && renderer.fragments.get(b).is_none(),
		"with nothing shown, the fixed budget holds"
	);
}

/// Short of memory, the renderer lets go of the canvases of a screen
/// switched away from, which its budget would keep warm, and keeps those
/// of the screen shown; switching back draws it anew.
#[test]
fn short_of_memory_only_the_screen_shown_keeps_its_canvases() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let (a, b) = (FragmentId::next(), FragmentId::next());
	let rect = Rect::new(8.0, 8.0, 40.0, 30.0);
	let screen = |id| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(rect, &fragment(1, id));
		scene
	};
	frame(&mut renderer, &gpu, &screen(a));
	frame(&mut renderer, &gpu, &screen(b));
	assert!(renderer.fragments.get(a).is_some(), "kept warm while memory lasts");
	renderer.release_unseen(&gpu);
	assert!(renderer.fragments.get(a).is_none(), "the screen switched away from goes");
	assert!(renderer.fragments.get(b).is_some(), "the screen shown stays");
	assert_eq!(frame(&mut renderer, &gpu, &screen(a)).canvases, 1, "switched back, drawn anew");
}

/// A retained window and its visible fragment must release their old atlas
/// bindings even if the next rendering work is a side render. A later
/// redraw must replan the fragment's old glyph slots before replaying again.
#[test]
fn memory_pressure_releases_retained_atlas_bindings_before_side_render() {
	use crate::{AtlasGeometry, GlyphFormat, GlyphInstance, atlas::Lookup};

	struct Glyphs;
	impl GlyphSource for Glyphs {
		fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
			let (data, format) = match key.0 {
				1 => (vec![255; 16], GlyphFormat::Mask),
				2 => ([255, 0, 0, 255].repeat(16), GlyphFormat::Color),
				3 => (vec![128; 16], GlyphFormat::Mask),
				4 => ([0, 255, 0, 255].repeat(16), GlyphFormat::Color),
				_ => return None,
			};
			Some(GlyphImage { width: 4, height: 4, top: 4, data, format, ..Default::default() })
		}
	}

	let gpu = Gpu::new().unwrap();
	let geometry = AtlasGeometry { page: 16, mono_pages: 1, color_pages: 1 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	let (parent, child) = (FragmentId::next(), FragmentId::next());
	let pair = |x, y| {
		[GlyphInstance { key: GlyphKey(1), x, y }, GlyphInstance { key: GlyphKey(2), x: x + 8.0, y }]
	};
	let black = Paint::Solid(Rgba::BLACK);
	let kid = |version, color| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		fill(&mut scene, Rect::new(0.0, 0.0, 24.0, 24.0), color);
		Arc::new(Fragment {
			id: child,
			version,
			size: Size::new(24.0, 24.0),
			origin: Vec2::ZERO,
			scene,
		})
	};
	let first = kid(1, Rgba::WHITE);
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut inner, Rect::new(0.0, 0.0, 48.0, 32.0), Rgba::WHITE);
	inner.fragment(Rect::new(4.0, 4.0, 24.0, 24.0), &first);
	inner.glyphs(&pair(8.0, 12.0), &black);
	let host = Arc::new(Fragment {
		id:      parent,
		version: 1,
		size:    Size::new(48.0, 32.0),
		origin:  Vec2::ZERO,
		scene:   inner,
	});
	let draw = |renderer: &mut Renderer, newest: &Arc<Fragment>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(0.0, 0.0, 48.0, 32.0), &host);
		scene.fragment(Rect::new(32.0, 40.0, 24.0, 24.0), newest);
		scene.glyphs(&pair(34.0, 8.0), &black);
		renderer.render_offscreen(&gpu, &scene, &mut Glyphs, 64, 64, 1.0, Rgba::WHITE);
		renderer.offscreen_texels(&gpu)
	};
	let pixel = |texels: &[u8], x: usize, y: usize| {
		let at = (y * 64 + x) * 4;
		<[u8; 4]>::try_from(&texels[at..at + 4]).unwrap()
	};
	let check_glyphs = |texels: &[u8]| {
		assert_eq!(pixel(texels, 9, 9), [0, 0, 0, 255]);
		assert_eq!(pixel(texels, 17, 9), [0, 0, 255, 255]);
		assert_eq!(pixel(texels, 35, 5), [0, 0, 0, 255]);
		assert_eq!(pixel(texels, 43, 5), [0, 0, 255, 255]);
	};
	let slots = |renderer: &Renderer| {
		[GlyphKey(1), GlyphKey(2)].map(|key| {
			let Lookup::Placed(slot) = renderer.sh.atlas.lookup(key) else {
				panic!("glyph not placed");
			};
			[slot.page, slot.x, slot.y]
		})
	};

	let initial = draw(&mut renderer, &first);
	check_glyphs(&initial);
	let old_slots = slots(&renderer);
	let version = renderer.frame_version;
	let shown = renderer.fragments.get(parent).unwrap();
	let generation = shown.generation;
	let planned = shown.planned;
	for canvas in [&renderer.root, &shown.canvas] {
		let data = canvas.stream.frame_data.as_ref().expect("uploaded");
		assert!(!data.main.is_void(), "holds a real glyph texture binding");
		assert_eq!(data.atlas, renderer.sh.atlas.textures());
		assert!(canvas.frame.frame_target.is_some());
	}
	renderer.release_unseen(&gpu);
	let shown = renderer
		.fragments
		.get(parent)
		.expect("visible canvas stays");
	assert_eq!(shown.generation, generation);
	assert_eq!(shown.planned, planned);
	// The main binding in FrameData is the canvas-owned reference to the
	// actual texture allocations. Atlas::bytes alone cannot account for it.
	for canvas in [&renderer.root, &shown.canvas] {
		assert!(canvas.stream.frame_data.is_none(), "old atlas binding released");
		assert!(canvas.frame.frame_target.is_some(), "retained pixels stay");
	}

	// Put different glyphs in the old slots before reusing the window's keys.
	// This renders on a scratch canvas, not the window or its fragment.
	let mut side = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let [mono, color] = pair(16.0, 8.0);
	side.glyphs(
		&[
			GlyphInstance { key: GlyphKey(3), x: 0.0, y: 8.0 },
			GlyphInstance { key: GlyphKey(4), x: 8.0, y: 8.0 },
			mono,
			color,
		],
		&black,
	);
	let image = renderer.render_to_image(&gpu, &side, &mut Glyphs, 32, 16, 1.0, Rgba::WHITE);
	assert_eq!(image.pixel(17, 5), stencil_color::Rgba8([0, 0, 0, 255]));
	assert_eq!(image.pixel(25, 5), stencil_color::Rgba8([255, 0, 0, 255]));
	for (old, new) in old_slots.into_iter().zip(slots(&renderer)) {
		assert_ne!(old, new, "the glyph moved in the regrown atlas");
	}
	assert!(renderer.root.stream.frame_data.is_none());
	assert!(
		renderer
			.fragments
			.get(parent)
			.unwrap()
			.canvas
			.stream
			.frame_data
			.is_none()
	);

	assert_eq!(draw(&mut renderer, &first), initial, "no visible change from release");
	assert_eq!(renderer.frame_version, version);
	assert_eq!(renderer.fragments.get(parent).unwrap().planned, planned);

	// Both glyph runs are in the one damaged tile when the child changes.
	// Replaying the old UVs would now sample the filler glyphs instead.
	let changed = draw(&mut renderer, &kid(2, Rgba::new(0.0, 1.0, 0.0, 1.0)));
	check_glyphs(&changed);
	assert_eq!(pixel(&changed, 5, 5), [0, 255, 0, 255]);
	assert_eq!(renderer.frame_timings().replayed, 0, "the parent replans stale slots");
	assert!(renderer.fragments.get(parent).unwrap().planned > planned);
	let planned = renderer.fragments.get(parent).unwrap().planned;

	// The fresh plan can replay once more without redoing the glyphs.
	assert_eq!(draw(&mut renderer, &kid(3, Rgba::WHITE)), initial);
	assert_eq!(renderer.frame_timings().replayed, 1);
	assert_eq!(renderer.fragments.get(parent).unwrap().planned, planned);
}

/// A canvas trimmed while the window graph still schedules it (a host
/// trims between a frame's draw and its end, when the canvases the
/// frame made do not count as on screen yet) is planned anew, its
/// parent too when only the child changes after.
#[test]
fn canvases_trimmed_under_the_window_graph_are_scheduled_again() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let leaf = fragment(1, FragmentId::next());
	let parent = recording(Size::new(48.0, 36.0), |s| {
		s.fragment(Rect::new(2.0, 2.0, 40.0, 30.0), &leaf);
		// Drawing above its child makes the parent composite it.
		fill(s, Rect::new(0.0, 0.0, 4.0, 4.0), Rgba::WHITE);
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(4.0, 4.0, 48.0, 36.0), &parent);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 2);
	for id in [leaf.id, parent.id] {
		let canvas = renderer.fragments.map.get_mut(&id).expect("drawn");
		canvas.on_screen = false;
	}
	let age = RenderOptions::default().fragment_retain_age;
	let later = Instant::now() + age + Duration::from_secs(1);
	renderer.fragments.trim(&renderer.sh, later);
	assert!(renderer.fragments.get(parent.id).is_none(), "trimmed");
	// The leaf alone changes: the graph reaches its parent by its edge.
	renderer.publish_fragment(&fragment(2, leaf.id));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 2, "both draw anew");
}

/// Hidden canvases stay most recently drawn first while they fit the
/// byte budget and are young enough; the least recently drawn go first.
#[test]
fn hidden_canvases_keep_the_most_recently_drawn_within_budget_and_age() {
	let ids: Vec<FragmentId> = (0..4).map(|_| FragmentId::next()).collect();
	let start = Instant::now();
	let at = |s: u64| start + Duration::from_secs(s);
	let h = |i: usize, shown: u64, bytes: u64| Hidden { id: ids[i], shown: at(shown), bytes };
	let (now, long) = (at(100), Duration::from_secs(1000));
	let mut hidden = [h(0, 99, 40), h(1, 90, 40), h(2, 95, 40), h(3, 50, 40)];
	assert_eq!(retained(now, 100, long, &mut hidden), 2, "two fit 100 bytes");
	assert_eq!(
		hidden.map(|h| h.id),
		[ids[0], ids[2], ids[1], ids[3]],
		"most recently drawn first: the least recently drawn are dropped"
	);
	let mut hidden = [h(1, 90, 40), h(0, 99, 60)];
	assert_eq!(retained(now, 100, long, &mut hidden), 2, "exactly the budget stays");
	let mut hidden = [h(2, 10, 1), h(0, 99, 1), h(1, 90, 1)];
	let age = Duration::from_secs(50);
	assert_eq!(retained(now, 100, age, &mut hidden), 2, "a canvas undrawn too long goes");
	assert_eq!(hidden[2].id, ids[2]);
	let mut hidden = [h(0, 99, 200), h(1, 98, 1)];
	assert_eq!(
		retained(now, 100, long, &mut hidden),
		0,
		"one canvas beyond the budget goes with every older one"
	);
	assert_eq!(retained(now, 100, long, &mut []), 0);
}

#[test]
fn glyph_effect_changes_reuse_atlas_placement() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let sh = shared_mut(&mut renderer.sh);
	let mut canvas = Canvas::new(&gpu.device);
	let scene = |x, opacity, color| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.glyphs_effects(
			&[crate::GlyphInstance { key: crate::GlyphKey(17), x, y: 5.0 }],
			&[crate::GlyphEffect { opacity, ..Default::default() }],
			&Paint::Solid(color),
		);
		scene
	};
	canvas.prepare(sh, &gpu, &scene(1.0, 1.0, Rgba::WHITE), &mut GlyphPass::serial(&mut NoGlyphs));
	assert_eq!(sh.atlas.lookups(), 1);
	canvas.prepare(sh, &gpu, &scene(2.0, 0.5, Rgba::BLACK), &mut GlyphPass::serial(&mut NoGlyphs));
	assert_eq!(sh.atlas.lookups(), 1, "effects, position and paint do not look up glyph keys again");
}

#[test]
fn canvas_allocates_frame_data_only_on_first_upload() {
	let gpu = Gpu::new().unwrap();
	let renderer = Renderer::new(&gpu);
	let mut canvas = Canvas::new(&gpu.device);
	assert_eq!(canvas.memory().frame_data, 0);
	canvas.age_pool(&renderer.sh, POOL_FRAMES);
	assert_eq!(canvas.memory().frame_data, 0);
	assert!(canvas.upload(&renderer.sh));
	assert!(canvas.memory().frame_data > 0);
	// Idle canvases release even first-sized frame streams once idle past
	// STREAM_IDLE_FRAMES, and resident_bytes includes them until then.
	assert_eq!(canvas.resident_bytes(), canvas.memory().total());
	canvas.age_pool(&renderer.sh, STREAM_IDLE_FRAMES);
	assert_eq!(canvas.memory().frame_data, 0);
}

#[cfg(native)]
#[test]
fn flight_is_done_tracks_queued_and_landed_without_blocking() {
	struct Value(u32);
	impl Cargo for Value {
		type Out = u32;

		fn run(self) -> u32 {
			self.0
		}
	}
	let flight = Flight::new(Value(42));
	assert!(!flight.is_done());
	flight.fly();
	assert!(flight.is_done());
	assert_eq!(flight.land(), Some(42));
	assert!(flight.is_done());
}

/// A prepass of the recording the last prepass had keeps its content
/// hashes while what they read besides it (`key`) holds; new image
/// contents, another recording or a scene without identity hash again.
#[test]
fn unchanged_recordings_keep_their_hashes() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let sh = shared_mut(&mut renderer.sh);
	let mut canvas = Canvas::new(&gpu.device);
	let id = FragmentId::next();
	let recording = fragment(1, id);
	let mut prepare = |canvas: &mut Canvas, recording: &Arc<Fragment>, key| {
		canvas.prepare_recording(sh, &gpu, recording, &mut GlyphPass::serial(&mut NoGlyphs));
		canvas.prepare_hashes(sh, &recording.scene, Some(key));
	};
	prepare(&mut canvas, &recording, 7);
	let hashes = canvas.damage.hashes.cmd.clone();
	assert_eq!(hashes.len(), recording.scene.command_count());
	// A prepass that hashes again overwrites the mark.
	let mark = |canvas: &mut Canvas| canvas.damage.hashes.cmd[0] = !hashes[0];
	mark(&mut canvas);
	prepare(&mut canvas, &recording, 7);
	assert_eq!(canvas.damage.hashes.cmd[0], !hashes[0], "the same recording is not hashed again");
	prepare(&mut canvas, &recording, 8);
	assert_eq!(canvas.damage.hashes.cmd, hashes, "new image contents hash it again");
	mark(&mut canvas);
	let copy = fragment(1, id);
	prepare(&mut canvas, &copy, 8);
	assert_eq!(canvas.damage.hashes.cmd, hashes, "another recording of the same content is hashed");
	mark(&mut canvas);
	canvas.prepare(sh, &gpu, &copy.scene, &mut GlyphPass::serial(&mut NoGlyphs));
	canvas.prepare_hashes(sh, &copy.scene, None);
	assert_eq!(canvas.damage.hashes.cmd, hashes, "a scene without identity is always hashed");
}

/// An image rewritten in place replans the unchanged recording drawing
/// it, which redraws the image and shows parents new pixels.
#[test]
fn images_rewritten_in_place_damage_unchanged_recordings() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let image = renderer.upload_image(&gpu, &crate::ImageData {
		width:  2,
		height: 2,
		format: crate::ImageFormat::Rgba8Premul,
		bytes:  vec![255; 16],
	});
	let id = FragmentId::next();
	let mut content = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let at = Rect::new(4.0, 4.0, 16.0, 16.0);
	content.image(at, Radii::ZERO, image, 1.0, crate::Sampling::Nearest);
	let recording = Arc::new(Fragment {
		id,
		version: 1,
		size: Size::new(40.0, 30.0),
		origin: Vec2::ZERO,
		scene: content,
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(8.0, 8.0, 40.0, 30.0), &recording);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0, "unchanged, nothing replans");
	let generation = renderer.fragments.get(id).unwrap().generation;
	let region = crate::ImageRegion { x: 0, y: 0, width: 1, height: 1 };
	renderer.update_image(&gpu, image, region, &[0, 0, 0, 255], 4);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1, "new texels replan it");
	let f = renderer.fragments.get(id).unwrap();
	assert!(
		f.canvas
			.damage
			.redraw
			.as_ref()
			.is_some_and(|r| !r.is_empty()),
		"and redraw the image"
	);
	assert!(f.generation > generation, "which parents see");
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0, "then it rests again");
}

/// A parent scheduled only because a fragment it draws into its own
/// canvas plans keeps its last plan when that fragment then shows
/// nothing new, and plans when it does. A parent that paints nothing
/// over the fragment leaves it to the present pass in a window frame
/// ([`Hoisting`]): it draws none of it, so it never plans for it, and
/// the frame shows the fragment's new pixels all the same.
#[test]
fn parents_replan_only_when_children_show_something_new() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let (parent, child) = (FragmentId::next(), FragmentId::next());
	// Version `version` of the child, drawing what `fragment(look, ..)`
	// draws.
	let kid = |version: u64, look: u64| {
		let scene = fragment(look, child).scene.clone();
		Arc::new(Fragment {
			id: child,
			version,
			size: Size::new(40.0, 30.0),
			origin: Vec2::ZERO,
			scene,
		})
	};
	let first = kid(1, 1);
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut inner, Rect::new(0.0, 0.0, 60.0, 40.0), Rgba::new(0.2, 0.2, 0.2, 1.0));
	inner.fragment(Rect::new(2.0, 2.0, 40.0, 30.0), &first);
	// Painted over the child: only the parent's own canvas can composite
	// the two in order.
	fill(&mut inner, Rect::new(30.0, 20.0, 20.0, 15.0), Rgba::new(0.9, 0.9, 0.9, 0.5));
	let host = Arc::new(Fragment {
		id:      parent,
		version: 1,
		size:    Size::new(60.0, 40.0),
		origin:  Vec2::ZERO,
		scene:   inner,
	});
	// The window draws the parent and, below it, the child's newest
	// version (which the parent's reference shows too).
	let window = |newest: &Arc<Fragment>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(0.0, 0.0, 60.0, 40.0), &host);
		scene.fragment(Rect::new(10.0, 42.0, 40.0, 30.0), newest);
		scene
	};
	assert_eq!(frame(&mut renderer, &gpu, &window(&first)).canvases, 2);
	assert_eq!(frame(&mut renderer, &gpu, &window(&first)).canvases, 0);
	let t = frame(&mut renderer, &gpu, &window(&kid(2, 1)));
	assert_eq!(t.canvases, 1, "a new version drawing the same replans the child only");
	let kept = renderer.fragments.get(parent).unwrap();
	assert!(kept.next.is_none(), "the parent drops the view it was scheduled for");
	let planned = renderer.fragments.get(parent).unwrap().planned;
	let t = frame(&mut renderer, &gpu, &window(&kid(3, 2)));
	assert_eq!(t.canvases, 2, "a child showing something new renders its parent");
	assert_eq!(t.replayed, 1, "which replays its plan");
	assert_eq!(renderer.fragments.get(parent).unwrap().planned, planned);
	// The same parent without anything over the child.
	let mut renderer = Renderer::new(&gpu);
	let (parent, child) = (FragmentId::next(), FragmentId::next());
	let kid = |version: u64| fragment(version, child);
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut inner, Rect::new(0.0, 0.0, 60.0, 40.0), Rgba::new(0.2, 0.2, 0.2, 1.0));
	inner.fragment(Rect::new(2.0, 2.0, 40.0, 30.0), &kid(1));
	let host = Arc::new(Fragment {
		id:      parent,
		version: 1,
		size:    Size::new(60.0, 40.0),
		origin:  Vec2::ZERO,
		scene:   inner,
	});
	let window = |newest: &Arc<Fragment>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(0.0, 0.0, 60.0, 40.0), &host);
		scene.fragment(Rect::new(10.0, 42.0, 40.0, 30.0), newest);
		scene
	};
	assert_eq!(frame(&mut renderer, &gpu, &window(&kid(1))).canvases, 2);
	let shown = renderer.frame_version;
	let planned = renderer.fragments.get(parent).unwrap().planned;
	let t = frame(&mut renderer, &gpu, &window(&kid(2)));
	assert_eq!(t.canvases, 1, "the child alone: the parent's canvas holds none of it");
	assert_eq!(renderer.fragments.get(parent).unwrap().planned, planned);
	assert!(renderer.frame_version > shown, "the copy draws the child's new pixels");
}

/// A parent waiting on a child that shows new pixels replays its plan
/// (patching the items of the reference) and draws like a parent planned
/// afresh.
#[test]
fn waiting_parents_replay_their_plan_like_a_fresh_one() {
	let gpu = Gpu::new().unwrap();
	let (parent, child) = (FragmentId::next(), FragmentId::next());
	let kid = |version: u64, shade: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		content(&mut scene);
		fill(&mut scene, Rect::new(0.0, 24.0, 8.0, 6.0), Rgba::new(shade, shade, shade, 1.0));
		Arc::new(Fragment {
			id: child,
			version,
			size: Size::new(40.0, 30.0),
			origin: Vec2::ZERO,
			scene,
		})
	};
	let first = kid(1, 1.0);
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut inner, Rect::new(0.0, 0.0, 60.0, 40.0), Rgba::new(0.2, 0.2, 0.2, 1.0));
	inner.fragment(Rect::new(2.0, 2.0, 40.0, 30.0), &first);
	fill(&mut inner, Rect::new(30.0, 20.0, 20.0, 15.0), Rgba::new(0.9, 0.9, 0.9, 0.5));
	let host = Arc::new(Fragment {
		id:      parent,
		version: 1,
		size:    Size::new(60.0, 40.0),
		origin:  Vec2::ZERO,
		scene:   inner,
	});
	let window = |newest: &Arc<Fragment>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(0.0, 0.0, 60.0, 40.0), &host);
		scene.fragment(Rect::new(10.0, 42.0, 40.0, 30.0), newest);
		scene
	};
	let draw = |renderer: &mut Renderer, newest: &Arc<Fragment>| {
		renderer.render_to_image(&gpu, &window(newest), &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK)
	};
	let mut renderer = Renderer::new(&gpu);
	draw(&mut renderer, &first);
	let planned = renderer.fragments.get(parent).unwrap().planned;
	let second = kid(2, 0.0);
	let a = draw(&mut renderer, &second);
	let t = renderer.frame_timings();
	assert_eq!((t.canvases, t.replayed), (2, 1), "the child plans, its parent replays");
	assert_eq!(renderer.fragments.get(parent).unwrap().planned, planned, "without planning");
	let b = draw(&mut Renderer::new(&gpu), &second);
	for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
		let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
		assert!(off <= Some(1), "pixel {} {}: {p:?} vs {q:?}", i % 64, i / 64);
	}
}

/// A new opacity of a slotted layer the canvas composites from its cached
/// raster replays the canvas's plan (patching the composite and its
/// items), which draws like a canvas planned afresh at that opacity.
#[test]
fn slot_opacity_ticks_replay_the_plan_compositing_the_layer() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let slot = crate::SlotId::next();
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut inner, Rect::new(0.0, 0.0, 48.0, 40.0), Rgba::new(0.2, 0.2, 0.2, 1.0));
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 40.0, 30.0));
	layer.transform = Mat4::from_translation(Vec3::new(4.0, 4.0, 0.0));
	layer.slot = Some(slot);
	inner.push_layer(layer);
	content(&mut inner);
	inner.pop_layer();
	let recording = Arc::new(Fragment {
		id,
		version: 1,
		size: Size::new(48.0, 40.0),
		origin: Vec2::ZERO,
		scene: inner,
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(8.0, 8.0, 48.0, 40.0), &recording);
	let value = |opacity| crate::SlotValue { opacity: Some(opacity), transform: None };
	renderer.set_slot(slot, value(0.6));
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!((t.canvases, t.replayed), (1, 0), "the first plan rasters the layer");
	renderer.set_slot(slot, value(0.5));
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!((t.canvases, t.replayed), (1, 0), "one that rastered plans again");
	let planned = renderer.fragments.get(id).unwrap().planned;
	renderer.set_slot(slot, value(0.4));
	let t = frame(&mut renderer, &gpu, &scene);
	assert_eq!((t.canvases, t.replayed), (1, 1), "one from the cached raster replays");
	assert_eq!(renderer.fragments.get(id).unwrap().planned, planned, "without planning");
	renderer.set_slot(slot, value(0.3));
	let a = renderer.render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	assert_eq!(renderer.frame_timings().replayed, 1);
	let mut fresh = Renderer::new(&gpu);
	fresh.set_slot(slot, value(0.3));
	let b = fresh.render_to_image(&gpu, &scene, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK);
	for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
		let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
		assert!(off <= Some(1), "pixel {} {}: {p:?} vs {q:?}", i % 64, i / 64);
	}
}

/// A recording changed in one of eight damage tiles plans its changed
/// command and, of the commands it draws as before, only those its
/// damage reaches: its tiles, redraw and pixels are those of a plan of
/// every command.
#[test]
fn rerecorded_fragments_plan_only_what_their_damage_reaches() {
	let gpu = Gpu::new().unwrap();
	let id = FragmentId::next();
	let tiles = |version: u64, hot: Rgba| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		for i in 0..8 {
			let x = i as f32 * 128.0 + 32.0;
			let color = if i == 3 { hot } else { Rgba::WHITE };
			fill(&mut scene, Rect::new(x, 32.0, 24.0, 24.0), color);
			scene.ring(
				Rect::new(x + 40.0, 32.0, 24.0, 24.0),
				Radii::ZERO,
				2.0,
				&Paint::Solid(Rgba::WHITE),
			);
		}
		Arc::new(Fragment { id, version, size: Size::new(1024.0, 128.0), origin: Vec2::ZERO, scene })
	};
	let window = |frag: &Arc<Fragment>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(Rect::new(0.0, 0.0, 1024.0, 128.0), frag);
		scene
	};
	let run = |whole: bool| {
		let mut renderer = Renderer::new(&gpu);
		let first = window(&tiles(1, Rgba::WHITE));
		renderer.render_to_image(&gpu, &first, &mut NoGlyphs, 1024, 128, 1.0, Rgba::BLACK);
		renderer.fragments.get_mut(id).unwrap().canvas.leaves.whole = whole;
		let second = window(&tiles(2, Rgba::new(1.0, 0.0, 0.0, 1.0)));
		let image =
			renderer.render_to_image(&gpu, &second, &mut NoGlyphs, 1024, 128, 1.0, Rgba::BLACK);
		let canvas = &renderer.fragments.get(id).unwrap().canvas;
		let leaves = (canvas.leaves.walked, canvas.leaves.redrawn, canvas.leaves.kept);
		(image, canvas.damage.tiles.clone(), canvas.damage.redraw.clone(), leaves)
	};
	let (a, tiles_a, redraw_a, leaves) = run(false);
	assert_eq!(leaves, (1, 1, 14), "the new square planned, its tile's ring redrawn, 14 kept");
	let (b, tiles_b, redraw_b, whole) = run(true);
	assert_eq!(whole, (16, 0, 0), "every command planned");
	assert_eq!(tiles_a, tiles_b);
	assert_eq!(redraw_a, redraw_b);
	for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
		let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
		assert!(off <= Some(1), "pixel {} {}: {p:?} vs {q:?}", i % 1024, i / 1024);
	}
}

fn ensure_frame(canvas: &mut Canvas, sh: &Shared, device: &gpu::Device, px: [u32; 2]) {
	let view = View {
		px,
		scale: 1.0,
		device: 1.0,
		clear: Rgba::TRANSPARENT,
		clip: None,
		window: None,
		drawable: None,
	};
	canvas.frame.frame_dims = view.frame_dims(sh);
	canvas.ensure_frame(sh, device, view);
}

/// Free targets move between canvases through the recycler, and only
/// between frames: a target freed mid-frame stays with its canvas, a
/// pool's long idle targets and a dropped canvas's targets then serve
/// another canvas's misses (frame targets included) without creating
/// textures.
#[test]
fn free_targets_move_between_canvases_through_the_recycler() {
	let gpu = Gpu::new().unwrap();
	let device = &gpu.device;
	let mut renderer = Renderer::new(&gpu);
	let sh = shared_mut(&mut renderer.sh);
	sh.frame = 1;
	let mut a = Canvas::new(device);
	let mut b = Canvas::new(device);
	let i = a.acquire(sh, device, 100, 70);
	a.release(Tex::Pool(i));
	assert_eq!(a.timings.created, 1);
	b.acquire(sh, device, 100, 70);
	assert_eq!(b.timings.created, 1, "a target freed mid-frame stays with its canvas");
	a.end_frame(sh, 1);
	assert_eq!(sh.recycler.len(), 0, "a target just used stays in its pool");
	let late = 1 + POOL_FRAMES;
	a.age_pool(sh, late);
	assert_eq!(a.targets.pool.iter().flatten().count(), 0, "idle long, it leaves its pool");
	assert_eq!(sh.recycler.len(), 1);
	sh.frame = late + 1;
	b.timings.created = 0;
	b.acquire(sh, device, 90, 64);
	assert_eq!(b.timings.created, 1, "a miss of another size class creates its own");
	assert_eq!(sh.recycler.len(), 1);
	b.timings.created = 0;
	b.acquire(sh, device, 90, 70);
	assert_eq!(b.timings.created, 0, "another canvas's miss of its size class takes it");
	assert_eq!(sh.recycler.len(), 0);
	let mut c = Canvas::new(device);
	ensure_frame(&mut c, sh, device, [200, 100]);
	assert_eq!(c.timings.created, 1);
	let dims = c.frame.frame_dims;
	c.recycle_into(&sh.recycler);
	assert!(c.frame.frame_target.is_none() && c.damage.full_redraw, "a recycled canvas starts over");
	ensure_frame(&mut b, sh, device, [250, 90]);
	assert_eq!(b.timings.created, 0, "a dropped canvas's frame serves another frame");
	assert_eq!(b.frame.frame_target.as_ref().map(|t| [t.w, t.h]), Some(dims));
}

/// A cache raster sampled for longer than a free pool target lives
/// returns to the pool with a fresh idle time when it is no longer
/// sampled, so the next miss reuses it instead of a new texture.
#[test]
fn a_long_lived_cache_raster_returns_to_the_pool_alive() {
	let gpu = Gpu::new().unwrap();
	let device = &gpu.device;
	let mut renderer = Renderer::new(&gpu);
	let sh = shared_mut(&mut renderer.sh);
	sh.frame = 1;
	let mut c = Canvas::new(device);
	let target = c.take_target(sh, device, 64, 64);
	c.caches.cache.insert(7, CacheEntry {
		target,
		rect: [0, 0, 64, 64],
		scale: 1.0,
		offset: Vec2::splat(0.0),
		factor: 1.0,
		ext: [64, 64],
		created: 1,
		used: 1,
		ordered: true,
		complete: true,
		items: Vec::new(),
		nested: Vec::new(),
		content: 0,
	});
	let last = 3 * POOL_FRAMES;
	for frame in 1..=last {
		if let Some(e) = c.caches.cache.get_mut(&7) {
			e.used = frame;
		}
		c.end_frame(sh, frame);
	}
	assert_eq!(c.caches.cache.len(), 1, "sampled every frame, it stays cached");
	c.end_frame(sh, last + 1);
	assert!(c.caches.cache.is_empty(), "unsampled, it returns to the pool");
	assert_eq!(c.targets.pool.iter().flatten().count(), 1, "alive, not expired at once");
	assert_eq!(sh.recycler.len(), 0);
	sh.frame = last + 2;
	c.timings.created = 0;
	c.acquire(sh, device, 64, 64);
	assert_eq!(c.timings.created, 0, "the next miss reuses it");
}

#[test]
fn changing_mask_sizes_keeps_one_llvmpipe_sampler_variant() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let sh = shared_mut(&mut renderer.sh);
	sh.avoid_pot = true;
	let mut canvas = Canvas::new(&gpu.device);
	for px in [[180, 170], [128, 128], [160, 120], [64, 63]] {
		ensure_frame(&mut canvas, sh, &gpu.device, px);
		let target = canvas.frame.frame_target.as_ref().unwrap();
		assert_eq!([target.w, target.h], canvas.frame.frame_dims);
		for (logical, storage) in px.into_iter().zip([target.w, target.h]) {
			assert!(storage >= logical && !storage.is_power_of_two());
		}
	}
	let limit = sh.max_dim;
	assert_eq!(sh.bucket([limit, limit]), [limit, limit]);
}

/// The persistent frame target is a bucket around the frame's size: a
/// small resize redraws in full but allocates nothing.
#[test]
fn small_resizes_keep_the_frame_target() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut scene, Rect::new(4.0, 4.0, 20.0, 20.0), Rgba::WHITE);
	let mut draw = |w: u32, h: u32| {
		renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, w, h, 1.0, Rgba::BLACK);
		renderer.frame_timings()
	};
	assert!(draw(60, 50).full_redraw);
	assert!(!draw(60, 50).full_redraw);
	for (w, h) in [(61, 50), (61, 51), (59, 49), (64, 64)] {
		let t = draw(w, h);
		assert!(t.full_redraw, "{w}x{h} redraws in full");
		assert_eq!(t.created, 0, "{w}x{h} keeps the target");
	}
	assert_eq!(draw(65, 64).created, 1, "beyond its bucket it takes another");
}

/// A window dragged from 1024 to 2048 px wide replaces its frame target only
/// at 1/4-octave steps: the recycler holds each replaced one for a while.
#[test]
fn a_wide_resize_replaces_the_frame_target_twice() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut scene, Rect::new(4.0, 4.0, 20.0, 20.0), Rgba::WHITE);
	let mut created = |w: u32| {
		renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, w, 1080, 1.0, Rgba::BLACK);
		renderer.frame_timings().created
	};
	assert_eq!(created(1024), 1);
	let replaced: u32 = (1088..=2048).step_by(64).map(created).sum();
	assert_eq!(replaced, 2);
}

/// A batch too big for twice the rows of a short page gets the whole page
/// at once, in one copy; what the page held before keeps its pixels.
#[test]
fn a_big_batch_grows_a_short_atlas_page_in_one_step() {
	use crate::{AtlasGeometry, GlyphFormat, GlyphInstance};

	/// 7 px squares, each key's inked in a pattern of its own.
	struct Batched;
	impl GlyphSource for Batched {
		fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
			let ink = |i: u64| if (i * 5 + key.0) % 7 < 3 { 255 } else { 0 };
			Some(GlyphImage {
				width: 7,
				height: 7,
				top: 7,
				data: (0..49).map(ink).collect(),
				format: GlyphFormat::Mask,
				..Default::default()
			})
		}

		fn supports_parallel_rasterization(&self) -> bool {
			true
		}
	}

	let gpu = Gpu::new().unwrap();
	let geometry = AtlasGeometry { page: 1024, mono_pages: 1, color_pages: 1 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	let mut draw = |keys: std::ops::Range<u64>| {
		let glyphs: Vec<_> = keys
			.map(|i| GlyphInstance { key: GlyphKey(i), x: (4 + i % 4 * 10) as f32, y: 8.0 })
			.collect();
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
		let image = renderer.render_to_image(&gpu, &scene, &mut Batched, 48, 12, 1.0, Rgba::WHITE);
		(image.pixels, renderer.memory(0).glyphs, renderer.sh.atlas.textures())
	};
	// The color atlas stays its 1x1 binding.
	let (row, empty) = (1024, 4);
	let (before, bytes, textures) = draw(0..4);
	// Direct3D 11 starts with the whole page.
	let first = if gpu.api() == crate::gpu::Api::Direct3D11 {
		row
	} else {
		256
	};
	assert_eq!(bytes, first * row + empty, "a quarter page");
	let (_, bytes, grown) = draw(4..12_004);
	assert_eq!(bytes, 1024 * row + empty, "the whole page");
	assert_eq!(grown - textures, u64::from(first < row), "replaced, and so copied, once");
	assert!(draw(0..4).0 == before, "the glyphs placed before moved");
}

/// What a fragment's references see of it, `shown` within it.
fn seen(shown: Rect, reach: Size) -> Seen {
	Seen {
		shown: Some(shown),
		reach,
		#[cfg(windows)]
		resampled: false,
	}
}

/// A window holds what shows and the margin around it on whole tiles,
/// stays while a scroll keeps within it, moves past it, and shrinks
/// back after showing the whole fragment once.
#[test]
fn windows_hold_what_shows_and_move_only_past_their_margin() {
	let t = crate::damage::TILE;
	let full = [400, 20000];
	let reach = Size::new(400.0, 600.0);
	let at = |y: f32| seen(Rect::new(0.0, y, 400.0, 600.0), reach);
	let (w, px) = window_of(None, at(5000.0), 1.0, full);
	assert_eq!((w.at, px), ([0, 4736], [400, 1152]), "what shows, a texel and the margin");
	assert_eq!(w.cap, [400, 1536], "the texture holds what the clips allow, in steps");
	assert!(px[1] <= 600 + 2 * (WINDOW_MARGIN + t) + 2);
	let kept = window_of(Some((w, px)), at(5100.0), 1.0, full);
	assert_eq!(kept, (w, px), "a scroll within the margin keeps the window");
	let (moved, mpx) = window_of(Some((w, px)), at(5300.0), 1.0, full);
	assert_eq!(moved.at[1] % t, 0, "on whole tiles");
	assert!(moved.at[1] < 5299 && moved.at[1] + mpx[1] > 5901, "holding what shows");
	assert!(mpx[1] <= moved.cap[1]);
	let (up, upx) = window_of(Some((moved, mpx)), at(4500.0), 1.0, full);
	assert!(up.at[1] < moved.at[1], "scrolling back moves the window again");
	assert_eq!(upx, mpx, "a different tile alignment keeps the larger extent");
	let short = seen(Rect::new(0.0, 0.0, 400.0, 600.0), reach);
	let (short, spx) = window_of(Some((moved, mpx)), short, 1.0, [400, 688]);
	assert_eq!(spx, [400, 688], "drawing is constrained to the shorter raster");
	assert_eq!(short.cap, moved.cap, "but it keeps the capacity for overscan");
	let whole = seen(Rect::new(0.0, 0.0, 400.0, 20000.0), Size::new(400.0, 20000.0));
	let (big, bpx) = window_of(Some((moved, mpx)), whole, 1.0, full);
	assert_eq!((big.at, bpx), ([0, 0], full), "a capture of all of it gets all of it");
	let back = window_of(Some((big, bpx)), at(5300.0), 1.0, full);
	assert_eq!(back, (moved, mpx), "and the window shrinks back once less shows");
	let (none, npx) = window_of(None, Seen::default(), 1.0, full);
	assert_eq!((none.at, npx), ([0, 0], full), "nothing recorded as shown: the whole raster");
}

/// A moved window keeps the hashes of the tiles it held in full; the
/// rest redraw. Origins off the tile grid keep nothing.
#[test]
fn moved_windows_keep_the_tiles_they_held() {
	let prev: Vec<u64> = (0..12).collect();
	let s = STALE_TILE;
	let from = [0, 0, 300, 512];
	let mut out = Vec::new();
	assert!(moved_tiles(&prev, from, [0, 128, 300, 512], &mut out));
	assert_eq!(out, [3, 4, 5, 6, 7, 8, 9, 10, 11, s, s, s], "the bottom row is new");
	assert!(moved_tiles(&prev, from, [128, 0, 172, 256], &mut out));
	assert_eq!(out, [1, 2, 4, 5], "a window within the old one keeps even edge tiles");
	assert!(moved_tiles(&prev, from, [0, 0, 400, 128], &mut out));
	assert_eq!(out, [0, 1, s, s], "a tile reaching past the old extent redraws");
	assert!(!moved_tiles(&prev, from, [0, 100, 300, 512], &mut out), "off the tile grid");
	assert!(!moved_tiles(&prev[..6], from, [0, 128, 300, 512], &mut out), "other tiles");
	assert_eq!(overlap(from, [0, 128, 300, 512]), Some(([0, 128], [0, 0], [300, 384])));
	assert_eq!(overlap(from, [0, 512, 300, 512]), None);
}

/// A fragment far taller than the frame rasters only a window around
/// what shows: scrolled within its window it plans nothing; scrolled
/// out of it, its window moves keeping the tiles it still holds (no full
/// redraw, and the second move allocates nothing), unless those are
/// few: then it redraws whole and copies none over; and it draws like
/// its content inlined throughout.
#[test]
fn tall_fragments_raster_only_a_window_around_what_shows() {
	let gpu = Gpu::new().unwrap();
	let size = Size::new(40.0, 4000.0);
	let stripes = |scene: &mut Scene, o: Vec2| {
		for i in 0..400 {
			let k = i as f32;
			let color = Rgba::new((k % 7.0) / 7.0, (k % 5.0) / 5.0, (k % 3.0) / 3.0, 1.0);
			fill(
				scene,
				Rect::from_origin_size(o + Vec2::new(0.0, k * 10.0), Size::new(size.w, 10.0)),
				color,
			);
		}
	};
	let id = FragmentId::next();
	let mut recording = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	stripes(&mut recording, Vec2::ZERO);
	let frag = Arc::new(Fragment { id, version: 1, size, origin: Vec2::ZERO, scene: recording });
	let rect = |y: f32| Rect::from_origin_size(Vec2::new(10.0, -y), size);
	let referenced = |y: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(rect(y), &frag);
		scene
	};
	let check = |renderer: &mut Renderer, y: f32| {
		let mut inline = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		inline.push_clip(rect(y), Radii::ZERO);
		stripes(&mut inline, Vec2::new(10.0, -y));
		inline.pop_clip();
		let draw = |r: &mut Renderer, s: &Scene| {
			r.render_to_image(&gpu, s, &mut NoGlyphs, 64, 64, 1.0, Rgba::BLACK)
		};
		let a = draw(renderer, &referenced(y));
		let b = draw(&mut Renderer::new(&gpu), &inline);
		for (i, (p, q)) in a.pixels.iter().zip(&b.pixels).enumerate() {
			let off = p.0.iter().zip(q.0).map(|(x, y)| x.abs_diff(y)).max();
			assert!(off <= Some(1), "scrolled {y}, pixel {} {}: {p:?} vs {q:?}", i % 64, i / 64);
		}
	};
	let mut renderer = Renderer::new(&gpu);
	assert_eq!(frame(&mut renderer, &gpu, &referenced(1000.0)).canvases, 1);
	let f = renderer.fragments.get(id).unwrap();
	let (window, px) = (f.window, f.px);
	assert!(px[1] <= 64 + 2 * (WINDOW_MARGIN + crate::damage::TILE) + 2, "{px:?}");
	let texture = f.canvas.frame.frame_target.as_ref().map_or_default(|t| t.h);
	assert!(texture <= window.cap[1].next_multiple_of(64), "the target holds the window");
	assert!(texture < 2048, "not the fragment's 4000 px");
	check(&mut renderer, 1000.0);
	let t = frame(&mut renderer, &gpu, &referenced(1100.0));
	assert_eq!(t.canvases, 0, "scrolled within the margin it plans nothing");
	assert_eq!(renderer.fragments.get(id).unwrap().window, window);
	check(&mut renderer, 1100.0);
	// Out of the window twice (the second move into the other target of its
	// pair), then far enough to keep only one tile.
	for (y, created, kept) in
		[(1400.0, None, true), (1750.0, Some(0), true), (2320.0, Some(0), false)]
	{
		let t = frame(&mut renderer, &gpu, &referenced(y));
		assert_eq!(t.canvases, 1, "scrolled to {y}, out of the window, the window moves");
		if let Some(created) = created {
			assert_eq!(t.created, created, "into the other target of its pair");
		}
		let f = renderer.fragments.get(id).unwrap();
		assert_ne!(f.window.at, window.at);
		let area = |r: &[u32; 4]| u64::from(r[2]) * u64::from(r[3]);
		let redrawn = f
			.canvas
			.damage
			.redraw
			.as_ref()
			.map(|r| r.iter().map(area).sum::<u64>());
		let whole = u64::from(f.px[0]) * u64::from(f.px[1]);
		if kept {
			assert!(redrawn.is_some_and(|a| a < whole), "only what it did not hold: {redrawn:?}");
		} else {
			assert_eq!(redrawn, Some(whole), "most of it: all of it");
			assert_eq!(t.passes, 2, "its own pass and the copy: nothing is copied over first");
		}
		check(&mut renderer, y);
	}
}
/// A slot's value replans the canvases drawing a layer that names it, with
/// no new recording; the same value again, or none, replans nothing.
#[test]
fn slot_values_replan_canvases_without_new_versions() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let id = FragmentId::next();
	let slot = crate::SlotId::next();
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 40.0, 30.0));
	layer.slot = Some(slot);
	inner.push_layer(layer);
	content(&mut inner);
	inner.pop_layer();
	let recording = Arc::new(Fragment {
		id,
		version: 1,
		size: Size::new(40.0, 30.0),
		origin: Vec2::ZERO,
		scene: inner,
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(8.0, 8.0, 40.0, 30.0), &recording);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0, "unchanged");
	let value = |opacity| crate::SlotValue { opacity: Some(opacity), transform: None };
	renderer.set_slot(slot, value(0.5));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1, "a new slot value replans it");
	assert_eq!(renderer.fragments.get(id).unwrap().version, 1, "the recording is the same");
	renderer.set_slot(slot, value(0.5));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0, "the same value again");
	renderer.remove_slot(slot);
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1, "a removed slot replans it");
}

/// The root recording has no slots of its own, but a nested recording's
/// slotted layer controls whether a grandchild needs a published canvas.
#[test]
fn nested_fragment_slots_invalidate_window_visibility() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let slot = crate::SlotId::next();
	let leaf = fragment(1, FragmentId::next());
	let rect = Rect::new(0.0, 0.0, 40.0, 30.0);
	let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	inner.push_layer(Layer { slot: Some(slot), opacity: 0.0, ..Layer::new(rect) });
	inner.fragment(rect, &leaf);
	inner.pop_layer();
	let parent = Arc::new(Fragment {
		id:      FragmentId::next(),
		version: 1,
		size:    Size::new(40.0, 30.0),
		origin:  Vec2::ZERO,
		scene:   inner,
	});
	let mut root = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	root.fragment(rect, &parent);
	frame(&mut renderer, &gpu, &root);
	assert!(renderer.fragments.views().get(leaf.id).is_none());
	renderer.set_slot(slot, crate::SlotValue { opacity: Some(1.0), transform: None });
	frame(&mut renderer, &gpu, &root);
	assert!(renderer.fragments.views().get(leaf.id).is_some());
}

/// A slotted layer of the root scene damages only the tiles its old and new
/// composite touch.
#[test]
fn slotted_root_layer_damages_only_its_tiles() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let slot = crate::SlotId::next();
	let bounds = Rect::new(300.0, 300.0, 40.0, 40.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	fill(&mut scene, Rect::new(0.0, 0.0, 512.0, 512.0), Rgba::new(0.9, 0.9, 0.9, 1.0));
	let mut layer = Layer::new(bounds);
	layer.slot = Some(slot);
	scene.push_layer(layer);
	fill(&mut scene, bounds, Rgba::new(0.1, 0.2, 0.8, 1.0));
	scene.pop_layer();
	let draw = |renderer: &mut Renderer| {
		renderer.render_offscreen(&gpu, &scene, &mut NoGlyphs, 512, 512, 1.0, Rgba::BLACK);
		renderer.frame_timings()
	};
	draw(&mut renderer);
	// Device rects `[x, y, w, h]` of the redraw, within `[x0, y0, x1, y1]`.
	let within = |renderer: &Renderer, [x0, y0, x1, y1]: [u32; 4]| {
		let rects = renderer
			.root
			.damage
			.redraw
			.as_ref()
			.expect("a partial redraw");
		!rects.is_empty()
			&& rects
				.iter()
				.all(|r| r[0] >= x0 && r[1] >= y0 && r[0] + r[2] <= x1 && r[1] + r[3] <= y1)
	};
	renderer.set_slot(slot, crate::SlotValue { opacity: Some(0.4), transform: None });
	let t = draw(&mut renderer);
	assert!(!t.full_redraw);
	assert!(within(&renderer, [256, 256, 384, 384]), "{:?}", renderer.root.damage.redraw);
	let shift = Mat4::from_translation(Vec3::new(40.0, 0.0, 0.0));
	renderer.set_slot(slot, crate::SlotValue { opacity: Some(0.4), transform: Some(shift) });
	let t = draw(&mut renderer);
	assert!(!t.full_redraw);
	assert!(within(&renderer, [256, 256, 512, 384]), "{:?}", renderer.root.damage.redraw);
}

/// Persistent [`Fragments::views`] stays identical to `map`'s published
/// entries across initial publish, steady-state reuse, update/overwrite,
/// snapshot copy-on-write, explicit removal and `trim` eviction.
#[test]
fn persistent_views_track_publish_update_overwrite_and_eviction() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	assert!(FragViews::default().0.is_none());
	let assert_synced = |renderer: &Renderer| {
		let views = renderer.fragments.views();
		let expected: HashMap<FragmentId, Arc<Published>> = renderer
			.fragments
			.map
			.iter()
			.filter_map(|(id, f)| Some((*id, Arc::clone(f.published.as_ref()?))))
			.collect();
		assert_eq!(views.len(), expected.len());
		for (id, published) in &expected {
			assert!(
				views.shared(*id).is_some_and(|v| Arc::ptr_eq(v, published)),
				"{id:?} published view matches map"
			);
		}
	};

	let (a, b, c) = (FragmentId::next(), FragmentId::next(), FragmentId::next());
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fragment(Rect::new(0.0, 0.0, 20.0, 15.0), &fragment(1, a));
	scene.fragment(Rect::new(20.0, 0.0, 20.0, 15.0), &fragment(1, b));
	scene.fragment(Rect::new(0.0, 20.0, 20.0, 15.0), &fragment(1, c));

	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 3);
	assert_synced(&renderer);

	// Steady-state frame with no replans reuses the exact same backing map.
	let before = renderer.fragments.views();
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 0);
	let after = renderer.fragments.views();
	assert!(before.same_backing(&after), "no HashMap rebuild on unchanged frame");
	let a_v1 = Arc::clone(after.shared(a).unwrap());
	let b_v1 = Arc::clone(after.shared(b).unwrap());
	drop((before, after));

	// Update/overwrite one fragment; others keep their Arc<Published>.
	renderer.publish_fragment(&fragment(2, a));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1);
	assert_synced(&renderer);
	let after_v2 = renderer.fragments.views();
	assert!(!Arc::ptr_eq(&a_v1, after_v2.shared(a).unwrap()));
	assert!(Arc::ptr_eq(&b_v1, after_v2.shared(b).unwrap()));

	// Holding an earlier snapshot forces copy-on-write without mutating it.
	renderer.publish_fragment(&fragment(3, a));
	assert_eq!(frame(&mut renderer, &gpu, &scene).canvases, 1);
	assert_synced(&renderer);
	let after_v3 = renderer.fragments.views();
	assert!(!after_v2.same_backing(&after_v3));
	assert!(!Arc::ptr_eq(after_v2.shared(a).unwrap(), after_v3.shared(a).unwrap()));
	drop((after_v2, after_v3));

	// Explicit removal drops the entry from views too.
	renderer.fragments.remove(&renderer.sh, b);
	assert!(renderer.fragments.views().get(b).is_none());
	assert_synced(&renderer);

	// Eviction via trim drops the evicted entry from views too.
	renderer.fragments.map.get_mut(&a).unwrap().on_screen = true;
	renderer.fragments.map.get_mut(&c).unwrap().on_screen = false;
	let later =
		Instant::now() + RenderOptions::default().fragment_retain_age + Duration::from_secs(1);
	renderer.fragments.trim(&renderer.sh, later);
	assert!(renderer.fragments.views().get(c).is_none());
	assert_eq!(renderer.fragments.views().len(), 1);
	assert_synced(&renderer);
}

/// [`Canvas::shadow_for`] and its size index preserve reuse priority
/// (same target > free > non-frame > allocate) and rebuild cleanly after
/// idle eviction in [`Canvas::end_frame`].
#[test]
fn shadow_index_preserves_reuse_priority_and_eviction() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let canvas = &mut renderer.root;
	let sh = &renderer.sh;
	let p0 = canvas.acquire(sh, &gpu.device, 64, 64);
	let p1 = canvas.acquire(sh, &gpu.device, 64, 64);
	let dims = canvas.dims_of(Tex::Pool(p0));
	canvas.frame.frame_dims = dims;

	// Frame gets shadow 0; Pool(p0) of the same size must not evict Frame.
	let s_frame = canvas.shadow_for(1, &gpu.device, Tex::Frame, 4);
	assert_eq!(s_frame, 0);
	canvas.targets.shadows[s_frame].holds = Some(Tex::Frame);

	let s_p0 = canvas.shadow_for(1, &gpu.device, Tex::Pool(p0), 4);
	assert_eq!(s_p0, 1);
	canvas.targets.shadows[s_p0].holds = Some(Tex::Pool(p0));

	// Pool(p1) of the same size reuses Pool(p0)'s shadow (never Frame's).
	let s_p1 = canvas.shadow_for(1, &gpu.device, Tex::Pool(p1), 4);
	assert_eq!(s_p1, 1);
	canvas.targets.shadows[s_p1].holds = Some(Tex::Pool(p1));

	// Frame still matches its own shadow first.
	assert_eq!(canvas.shadow_for(1, &gpu.device, Tex::Frame, 4), 0);

	// Touch only shadow 1 at frame 2, then evict shadow 0 in end_frame.
	assert_eq!(canvas.shadow_for(2, &gpu.device, Tex::Pool(p1), 4), 1);
	canvas.targets.pool[p0].as_mut().unwrap().used = 2;
	canvas.targets.pool[p1].as_mut().unwrap().used = 2;
	canvas.end_frame(sh, 1 + POOL_FRAMES);
	assert_eq!(canvas.targets.shadows.len(), 1);
	assert_eq!(
		canvas
			.targets
			.shadow_index
			.get(&dims)
			.map(SmallVec::as_slice),
		Some(&[0][..])
	);
	assert_eq!(canvas.shadow_for(1 + POOL_FRAMES, &gpu.device, Tex::Pool(p1), 4), 0);
}

test_gpu::batch!(shared_device_regressions:
	graph_tiles_a_disjoint_input_and_keeps_source_alpha_available,
	rotated_backdrop_graph_flood_respects_its_local_subregion,
	graph_reads_new_retained_fragment_pixels_in_the_same_recording,
	damage_of_most_of_a_frame_redraws_all_of_it,
	fragments_draw_like_their_inline_layer,
	side_renders_draw_what_window_frames_changed_under_them,
	a_blank_root_canvas_shows_as_the_windows_color_under_its_pieces,
	edge_bands_blur_straight_from_the_canvas,
);
