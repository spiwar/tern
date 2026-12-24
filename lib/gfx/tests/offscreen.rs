//! Headless renders checked pixel by pixel.

use std::sync::Arc;

#[cfg(windows)]
use stencil_color::Rgb8;
use stencil_color::{Rgba, Rgba8};
use stencil_gfx::{
	AtlasGeometry, BlendMode, FillRule, Filter, Fragment, FragmentId, Glass, GlyphFormat,
	GlyphImage, GlyphInstance, GlyphKey, GlyphSource, Gpu, Gradient, GradientGeometry, Image,
	ImageData, ImageFormat, ImageId, ImageRegion, Layer, LineCap, Mask, Paint, PathBuilder, Radii,
	Rect, RenderOptions, Renderer, Sampling, Scene, Shadow, Shape, ShapeSet, Stop, StrokeStyle,
	Vibrancy, VibrancyLevel,
};
use stencil_math::{Mat4, Vec2, Vec3};

use super::test_gpu;

/// Every key rasterizes to an opaque 3x3 block whose top sits 3 px above the
/// baseline.
struct Blocks;

impl GlyphSource for Blocks {
	fn rasterize(&mut self, _key: GlyphKey) -> Option<GlyphImage> {
		Some(GlyphImage {
			width:  3,
			height: 3,
			left:   0,
			top:    3,
			data:   vec![255; 9],
			format: GlyphFormat::Mask,
		})
	}
}

#[cfg(target_os = "macos")]
#[test]
fn metal_uploads_precede_recorders_even_when_recorded_in_reverse() {
	use stencil_gfx::gpu::{Format, TextureCopy, TextureDesc, TextureWrite, Uses};

	let gpu = Gpu::new().expect("GPU device");
	if gpu.info.backend != "Metal" {
		return;
	}
	let device = &gpu.device;
	let size = [2, 1];
	let texture = |label| {
		device.texture(&TextureDesc::new(label, Format::Rgba8, size, Uses::COPY_SRC | Uses::COPY_DST))
	};
	let src = texture("upload source");
	let first_dst = texture("first recorder destination");
	let last_dst = texture("last recorder destination");
	let write = TextureWrite { at: [0, 0], size, layer: 0, mip: 0, stride: 8 };
	device.write_texture(&src, &write, &[255; 8]);
	device.submit([], None);

	device.write_texture(&src, &write, &[16, 32, 64, 255, 16, 32, 64, 255]);
	let record = |dst| {
		let mut commands = device.commands();
		commands.copy(&TextureCopy {
			src: &src,
			src_at: [0, 0],
			dst,
			dst_at: [0, 0],
			size,
			layers: 1,
			dst_layer: 0,
		});
		commands
	};
	// A planner can finish recording a buffer before another that will run
	// first.
	let last = record(&last_dst);
	let first = record(&first_dst);
	// Only the second texel is overwritten, after both buffers already exist.
	device.write_texture(&src, &TextureWrite { at: [1, 0], size: [1, 1], stride: 4, ..write }, &[
		64, 32, 16, 255,
	]);
	device.submit([first, last], None);

	let expected = [16, 32, 64, 255, 64, 32, 16, 255];
	assert_eq!(
		device.read_texture(&first_dst, [0, 0, 2, 1]),
		expected,
		"the first recorder must see even the write queued before the other recorder was made"
	);
	assert_eq!(
		device.read_texture(&last_dst, [0, 0, 2, 1]),
		expected,
		"the last recorder must not replay the early write over the late one"
	);
}

#[test]
fn background_capture_transfers_premultiplied_pixels_but_not_across_devices() {
	use stencil_thread::{Builder, Qos};

	let gpu = Gpu::new().expect("GPU device");
	let geometry = AtlasGeometry { page: 16, mono_pages: 1, color_pages: 1 };
	let mut receiver = Renderer::with_atlas_geometry(&gpu, geometry);
	let producer = gpu.clone();
	let [local, foreign_device, foreign_renderer] = Builder::new("capture-test", Qos::Background)
		.spawn(move || {
			let lane = producer.background();
			let mut worker = Renderer::with_atlas_geometry(&lane, geometry);
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			scene.fill(Rect::new(0.0, 0.0, 4.0, 8.0), Radii::ZERO, &Paint::Solid(RED.with_alpha(0.5)));
			std::array::from_fn(|_| {
				let image = worker
					.prepare_image(&lane, &scene, &mut Blocks, [8, 8], 1.0, Rgba::TRANSPARENT)
					.expect("captured tile");
				lane.device.finish_background();
				image
			})
		})
		.unwrap()
		.join()
		.unwrap();
	let lease = receiver
		.adopt_image(&gpu, local)
		.expect("same logical device");
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.image(Rect::new(0.0, 0.0, 8.0, 8.0), Radii::ZERO, lease.id(), 1.0, Sampling::Nearest);
	let pixels = receiver
		.render_to_premul_rgba(&gpu, &scene, &mut Blocks, [8, 8], 1.0, Rgba::TRANSPARENT)
		.unwrap();
	let [r, g, b, a] = pixels[4 * 8 + 2].0;
	assert!((127..=128).contains(&a) && [r, g, b] == [a, 0, 0], "{r} {g} {b} {a}");
	assert_eq!(pixels[4 * 8 + 6].0, [0; 4]);

	let other = Gpu::new().expect("second logical device");
	let mut foreign = Renderer::with_atlas_geometry(&other, geometry);
	assert!(foreign.adopt_image(&other, foreign_device).is_none());
	// Passing the sender's GPU must not bypass the receiving renderer's
	// identity.
	assert!(foreign.adopt_image(&gpu, foreign_renderer).is_none());
}

#[cfg_attr(not(target_os = "macos"), test)]
fn mixed_atlas_text_preserves_color_glyphs_and_paint_opacity() {
	struct Mixed;
	impl GlyphSource for Mixed {
		fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
			let color = key.0 != 0;
			Some(GlyphImage {
				width:  1,
				height: 1,
				left:   0,
				top:    1,
				data:   if color {
					vec![0, 128, 0, 128]
				} else {
					vec![255]
				},
				format: if color {
					GlyphFormat::Color
				} else {
					GlyphFormat::Mask
				},
			})
		}
	}
	let gpu = test_gpu::device().expect("GPU device");
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.glyphs(
		&[GlyphInstance { key: GlyphKey(0), x: 1.0, y: 2.0 }, GlyphInstance {
			key: GlyphKey(1),
			x:   3.0,
			y:   2.0,
		}],
		&Paint::Solid(RED.with_alpha(0.5)),
	);
	let image =
		Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut Mixed, 5, 3, 1.0, Rgba::TRANSPARENT);
	// Half of 255 lies between two levels: GPUs round it either way.
	let Rgba8([r, g, b, a]) = image.pixel(1, 1);
	assert_eq!([r, g, b], [255, 0, 0]);
	assert!((127..=128).contains(&a), "alpha {a}");
	assert_eq!(image.pixel(3, 1), Rgba8([0, 255, 0, 64]));
	assert_eq!(image.pixel(2, 1), Rgba8([0; 4]));
}

/// Every key rasterizes to an 8x8 grayscale block with every third texel
/// empty, so covered and empty pixels share each 2x2 quad.
struct Holed;

impl GlyphSource for Holed {
	fn rasterize(&mut self, _key: GlyphKey) -> Option<GlyphImage> {
		let data = (0..64_u8)
			.map(|i| {
				if (i % 8 + i / 8) % 3 == 0 {
					0
				} else {
					40 + 3 * i
				}
			})
			.collect();
		Some(GlyphImage { width: 8, height: 8, left: 0, top: 8, data, format: GlyphFormat::Mask })
	}
}

/// WARP dropped covered pixels of gradient glyphs and paths, and filled the
/// corners of gradient rounded boxes.
#[test]
fn gradient_ink_covers_exactly_what_solid_ink_does() {
	use stencil_math::Affine2;

	let gpu = test_gpu::device().expect("GPU device");
	let gradient = Paint::Gradient(Gradient::new(
		GradientGeometry::Linear { start: Vec2::ZERO, end: Vec2::new(40.0, 0.0) },
		[Stop { offset: 0.0, color: Rgba::BLACK }, Stop { offset: 1.0, color: Rgba::BLACK }],
	));
	let mut path = PathBuilder::new();
	path.move_to((3.0, 3.0).into());
	path.line_to((37.0, 14.0).into());
	path.line_to((8.0, 29.0).into());
	path.close();
	let path = path.finish().unwrap();
	let glyphs = [2.0, 11.0, 20.0].map(|x| GlyphInstance { key: GlyphKey(0), x, y: 14.0 });
	for shape in ["glyphs", "rounded box", "path"] {
		let alphas = |paint: &Paint| -> Vec<u8> {
			let mut scene = Scene::new(Rgba8::TRANSPARENT);
			match shape {
				"glyphs" => scene.glyphs(&glyphs, paint),
				"path" => scene.fill_path(&path, FillRule::NonZero, Affine2::IDENTITY, paint),
				_ => scene.fill(Rect::new(3.3, 2.6, 32.0, 26.0), Radii::all(11.0), paint),
			}
			Renderer::new(&gpu)
				.render_to_premul_rgba(&gpu, &scene, &mut Holed, [40, 32], 1.0, Rgba::TRANSPARENT)
				.expect("RGBA readback")
				.into_iter()
				.map(|pixel| pixel.0[3])
				.collect()
		};
		let (solid, inked) = (alphas(&Paint::Solid(Rgba::BLACK)), alphas(&gradient));
		let wrong = solid
			.iter()
			.zip(&inked)
			.filter(|&(s, g)| s.abs_diff(*g) > 2)
			.count();
		assert_eq!(wrong, 0, "pixels of the {shape} whose coverage the gradient changed");
	}
}

/// WARP filled the inside of borders under a path clip and drew all their
/// sides in the first one's color.
#[test]
fn a_path_clip_around_a_border_changes_none_of_it() {
	use stencil_gfx::LineStyle;
	use stencil_math::{Affine2, Insets};

	let gpu = test_gpu::device().expect("GPU device");
	let mut path = PathBuilder::new();
	path.move_to((0.5, 0.5).into());
	path.line_to((55.5, 0.7).into());
	path.line_to((55.4, 39.5).into());
	path.line_to((0.4, 39.4).into());
	path.close();
	let path = path.finish().unwrap();
	let uniform = [Rgba::BLACK; 4];
	let sides = [Rgba::BLACK, Rgba::WHITE, Rgba::from(Rgba8([255, 0, 0, 255])), Rgba::BLACK];
	for (name, colors, style) in [
		("solid", uniform, LineStyle::Solid),
		("dashed", uniform, LineStyle::Dashed),
		("dotted", uniform, LineStyle::Dotted),
		("solid, a color per side", sides, LineStyle::Solid),
		("dashed, a color per side", sides, LineStyle::Dashed),
	] {
		let draw = |clipped: bool| {
			let mut scene = Scene::new(Rgba8::TRANSPARENT);
			if clipped {
				scene.push_path_clip(&path, FillRule::NonZero, Affine2::IDENTITY);
			}
			let rect = Rect::new(4.3, 4.6, 46.0, 30.0);
			scene.border(rect, Radii::all(11.0), Insets::splat(4.0), colors, [style; 4]);
			if clipped {
				scene.pop_clip();
			}
			Renderer::new(&gpu)
				.render_to_premul_rgba(&gpu, &scene, &mut Holed, [56, 40], 1.0, Rgba::TRANSPARENT)
				.expect("RGBA readback")
		};
		let wrong = draw(false)
			.iter()
			.zip(&draw(true))
			.filter(|(free, clipped)| free.0.iter().zip(clipped.0).any(|(a, b)| a.abs_diff(b) > 2))
			.count();
		assert_eq!(wrong, 0, "pixels of the {name} border the clip changed");
	}
}

/// Marks the key of a [`Stripes`] subpixel variant.
#[cfg(windows)]
const SUBPIXEL: u64 = 1 << 63;

/// Every key rasterizes to one quarter-covered grayscale pixel, its top 1 px
/// above the baseline; its subpixel variant (Windows) to a `ClearType` pixel
/// whose red, green and blue stripes are wholly, half and not covered.
struct Stripes;

impl GlyphSource for Stripes {
	#[cfg_attr(not(windows), expect(unused_variables, reason = "only Windows has variants"))]
	fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
		let pixel = |data, format| GlyphImage { width: 1, height: 1, left: 0, top: 1, data, format };
		#[cfg(windows)]
		if key.0 & SUBPIXEL != 0 {
			return Some(pixel(vec![255, 128, 0, 0], GlyphFormat::Lcd));
		}
		Some(pixel(vec![64], GlyphFormat::Mask))
	}

	#[cfg(windows)]
	fn subpixel(&mut self, key: GlyphKey, _ink: Rgb8) -> Option<GlyphKey> {
		Some(GlyphKey(key.0 | SUBPIXEL))
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn subpixel_variants_draw_only_on_opaque_text_and_grayscale_elsewhere() {
	let gpu = test_gpu::device().expect("GPU device");
	let draw = |paint: &Paint, clear: Rgba| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.glyphs(&[GlyphInstance { key: GlyphKey(0), x: 1.0, y: 2.0 }], paint);
		let pixels = Renderer::new(&gpu)
			.render_to_premul_rgba(&gpu, &scene, &mut Stripes, [3, 2], 1.0, clear)
			.expect("RGBA readback");
		pixels[3 + 1].0
	};
	let near = |got: [u8; 4], want: [u8; 4]| {
		assert!(got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1), "{got:?} is not {want:?}");
	};
	let black = Paint::Solid(Rgba::BLACK);
	// The same black through the primitive pipeline (a gradient paint) keeps
	// the grayscale raster.
	let gradient = Paint::Gradient(Gradient::new(
		GradientGeometry::Linear { start: Vec2::new(0.0, 0.0), end: Vec2::new(3.0, 0.0) },
		[Stop { offset: 0.0, color: Rgba::BLACK }, Stop { offset: 1.0, color: Rgba::BLACK }],
	));
	near(draw(&gradient, Rgba::WHITE), [191, 191, 191, 255]);
	// On a transparent target the glyph keeps its grayscale raster.
	near(draw(&black, Rgba::TRANSPARENT), [0, 0, 0, 64]);
	// A retained pane may start transparent and paint its backing before its
	// text; a faded placement of that same pane must use grayscale instead.
	let pane = Rect::new(0.0, 0.0, 12.0, 12.0);
	let fragment = {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(pane, Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.glyphs(&[GlyphInstance { key: GlyphKey(0), x: 5.0, y: 6.0 }], &black);
		Arc::new(Fragment {
			id: FragmentId::next(),
			version: 1,
			size: pane.size(),
			origin: Vec2::ZERO,
			scene,
		})
	};
	let mut renderer = Renderer::new(&gpu);
	for opacity in [1.0, 0.5, 1.0] {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		if opacity < 1.0 {
			let mut layer = Layer::new(pane);
			layer.opacity = opacity;
			scene.push_layer(layer);
		}
		scene.fragment(pane, &fragment);
		if opacity < 1.0 {
			scene.pop_layer();
		}
		let pixels = renderer
			.render_to_premul_rgba(&gpu, &scene, &mut Stripes, [12, 12], 1.0, Rgba::WHITE)
			.expect("RGBA readback");
		let want = if opacity < 1.0 {
			[223, 223, 223, 255]
		} else if cfg!(windows) {
			[0, 127, 255, 255]
		} else {
			[191, 191, 191, 255]
		};
		near(pixels[12 * 5 + 5].0, want);
	}
	if cfg!(windows) {
		// Each channel of white darkens by its own stripe's coverage.
		near(draw(&black, Rgba::WHITE), [0, 127, 255, 255]);
		// Half-transparent white ink over black lights each channel by half
		// its stripe.
		near(draw(&Paint::Solid(Rgba::WHITE.with_alpha(0.5)), Rgba::BLACK), [128, 64, 0, 255]);
		// In one run, two overlapping half-covered green stripes compose to
		// 3/4 coverage, not the sum of their coverages.
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		let glyph = GlyphInstance { key: GlyphKey(0), x: 1.0, y: 1.0 };
		scene.glyphs(&[glyph; 2], &Paint::Solid(Rgba::WHITE));
		let pixels = renderer
			.render_to_premul_rgba(&gpu, &scene, &mut Stripes, [3, 2], 1.0, Rgba::BLACK)
			.expect("RGBA readback");
		near(pixels[1].0, [255, 192, 0, 255]);
	} else {
		near(draw(&black, Rgba::WHITE), [191, 191, 191, 255]);
	}
}

fn render(scene: &Scene, w: u32, h: u32, clear: Rgba) -> Image {
	let gpu = test_gpu::device().expect("GPU device");
	Renderer::new(&gpu).render_to_image(&gpu, scene, &mut Blocks, w, h, 1.0, clear)
}

test_gpu::batch!(shared_device_pixel_regressions:
	mixed_atlas_text_preserves_color_glyphs_and_paint_opacity,
	subpixel_variants_draw_only_on_opaque_text_and_grayscale_elsewhere,
	vector_layer_density_keeps_glyph_source_metrics,
	small_path_keeps_its_hole_with_crisp_and_smooth_edges,
	retained_path_preserves_fractional_clip_coverage,
	ordinary_draws_and_composites_keep_ancestor_path_clips,
	fixed_blends_preserve_coverage_and_local_paths,
	layer_clips_blur_output_without_clipping_its_input,
	shadow_coverage_keeps_tint_and_offset_at_each_blur_scale,
	cached_glyphs_and_fills_follow_changing_rounded_clips,
	pixel_aligned_layers_preserve_opacity_without_clamped_edge_fringes,
	long_edges_keep_winding_when_zoomed_far_beyond_the_viewport,
	retained_curves_keep_fill_rules_clips_and_overlap_seams_at_zoom,
	zoomed_layer_rasterizes_retained_curve_at_final_scale,
	reflected_nonuniform_path_transform_preserves_local_gradient_and_stroke,
	opaque_rect_covers_exactly_its_pixels,
	outer_shadow_darkens_outside_but_not_inside_the_box,
	outline_strips_match_full_quads_at_edges_and_seams,
	inset_hairline_shadow_draws_one_pixel_inside,
	neutral_filters_keep_group_coverage_under_a_fractional_clip,
	half_opacity_layer_halves_alpha,
	glyphs_land_at_pen_origin_minus_bearing,
	glyph_runs_keep_clips_and_damage_when_visible_glyphs_change,
	cached_layer_after_filter_chains_keeps_every_pass_target,
	a_nested_backdrop_keeps_the_parent_filters_scratch_alive,
	backdrop_filter_sees_through_transform_only_layers,
	translucent_backdrop_replaces_the_unfiltered_content_under_it,
	atlas_eviction_never_shows_stale_glyphs,
	glyphs_without_room_draw_from_the_next_frame,
	zoom_animations_never_leave_text_missing,
	scaled_layer_rasterized_at_its_screen_scale_matches_a_direct_render,
	perspective_magnified_layer_rasterized_at_its_screen_scale_matches_a_direct_render,
	minified_layer_is_box_filtered_not_aliased,
	axis_aligned_layers_snap_to_device_pixels,
	raster_offset_aligns_texels_with_the_screen_pixel_grid,
	backdrop_over_a_changed_clear_color_matches_a_fresh_render,
	changing_layer_shadows_after_texture_reuse_matches_fresh_renders,
	partial_redraw_of_moving_content_matches_full_renders,
	content_far_down_a_layer_draws_like_content_at_its_top,
	msaa_smooths_hard_edges_with_its_samples,
	msaa_with_anti_aliasing_matches_single_sample_edges,
	css_blend_modes_composite_against_all_backdrop_alphas,
	a_nested_backdrop_filter_sees_the_blended_surface,
	msaa_partial_redraws_and_backdrops_match_full_msaa_renders,
	blank_layers_can_still_erase_or_generate_pixels,
	nearest_sampling_magnifies_texels_into_exact_blocks,
	mildly_minified_images_sample_the_original_level,
	minified_images_keep_isolated_mips_and_flat_images_stay_editable,
	aligned_quads_match_analytic_coverage_at_fractional_device_scale,
	updating_an_image_region_redraws_exactly_its_texels,
	an_updated_image_inside_a_cached_layer_matches_a_fresh_render,
	a_removed_image_inside_a_cached_layer_matches_a_fresh_render,
	image_updates_clip_to_the_image_and_the_rows_given,
	partial_redraw_keeps_transformed_composites_that_reach_into_the_damage,
	comp_homogeneous_scaled_matrix_matches_identity,
	comp_fractional_square_clip_preserves_aa,
	comp_single_shape_set_tiny_radii_scaled_stays_elliptical,
	comp_eccentric_rounded_clip_keeps_outer_coverage_ramp,
	comp_linear_mask_large_coordinates_preserves_alpha,
	a_repeating_mask_steps_where_it_did_unclipped,
	pixel_aligned_layers_look_alike_without_antialiasing,
	shadow_simple_eccentric_corner_matches_clipped_shadow,
	backdrop_glass_then_blur_keeps_punch_over_opaque_parent,
	backdrop_glass_magnified_scale_keeps_outer_coverage,
	seeded_glass_warm_cache_after_ancestor_clip_change_matches_fresh,
	ink_holding_ink_matches_fresh_renders_when_its_raster_is_kept,
	magnified_backdrops_remove_what_lies_under_their_whole_edge,
	glass_seeding_a_coarse_raster_fills_its_outer_texels,
	a_vastly_minified_backdrop_keeps_its_antialiased_edge,
	msaa_backdrops_read_alike_clipped_and_unclipped,
);

const RED: Rgba = Rgba::new(1.0, 0.0, 0.0, 1.0);

#[cfg_attr(not(target_os = "macos"), test)]
fn vector_layer_density_keeps_glyph_source_metrics() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 20.0, 20.0));
	layer.transform = Mat4::from_scale(Vec3::new(4.0, 4.0, 1.0));
	layer.raster_scale = Some(2.0);
	scene.push_layer(layer);
	scene.glyphs(&[GlyphInstance { key: GlyphKey(0), x: 8.0, y: 12.0 }], &Paint::Solid(RED));
	scene.pop_layer();
	let image = render(&scene, 80, 80, Rgba::WHITE);
	assert_eq!(
		image.pixel(36, 43),
		Rgba8([255, 0, 0, 255]),
		"atlas metrics use the glyph producer's density"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn small_path_keeps_its_hole_with_crisp_and_smooth_edges() {
	use stencil_gfx::Edges;
	use stencil_math::Affine2;

	let mut builder = PathBuilder::new();
	builder.push_rect(2.0, 2.0, 12.0, 12.0, 0.0, 0.0);
	builder.push_rect(5.25, 5.25, 5.5, 5.5, 0.0, 0.0);
	let outline = builder.finish().unwrap();
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	for (x, edges) in [(0.0, Edges::Crisp), (16.0, Edges::Smooth)] {
		let transform = Affine2::from_translation(Vec2::new(x, 0.0));
		scene.fill_path_edges(&outline, FillRule::EvenOdd, transform, &Paint::Solid(RED), edges);
	}
	let image = render(&scene, 32, 16, Rgba::WHITE);
	let green = |x| image.pixel(x, 8).0[1];
	for x in [0, 16] {
		assert_eq!([green(x), green(x + 3), green(x + 8), green(x + 12)], [255, 0, 255, 0]);
	}
	assert_eq!(green(5), 255);
	assert!((1..255).contains(&green(21)));
}

/// Compare a glyph row and a curved, multiply perforated path with their
/// analytic masks. Leave the curves' AA fringe to the backend.
#[test]
fn glyphs_and_curved_paths_match_coverage_reference() {
	use stencil_gfx::Edges;
	use stencil_math::Affine2;

	const WIDTH: u32 = 96;
	const HEIGHT: u32 = 52;
	const GLYPH: [[u8; 5]; 7] = [
		[255, 255, 255, 255, 255],
		[255, 0, 0, 0, 0],
		[255, 0, 0, 0, 0],
		[255, 255, 255, 192, 0],
		[255, 0, 0, 0, 0],
		[255, 0, 0, 0, 0],
		[255, 255, 255, 255, 255],
	];

	struct Letter;
	impl GlyphSource for Letter {
		fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
			Some(GlyphImage {
				width:  5,
				height: 7,
				left:   0,
				top:    7,
				data:   GLYPH.into_iter().flatten().collect(),
				format: GlyphFormat::Mask,
			})
		}
	}

	let gpu = test_gpu::device().expect("GPU device");
	let ink = Paint::Solid(Rgba::BLACK);
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.glyphs(&[GlyphInstance { key: GlyphKey(0), x: 4.0, y: 10.0 }], &ink);
	let mut path = PathBuilder::new();
	path.push_rect(2.0, 2.0, 36.0, 32.0, 0.0, 0.0);
	let holes = [(11.25_f32, 11.25_f32), (28.5, 11.25), (11.25, 24.5), (28.5, 24.5)];
	let radius = 5.25_f32;
	for (x, y) in holes {
		path.push_circle(x, y, radius);
	}
	let path = path.finish().expect("perforated path");
	let copies = [(4.0, Edges::Crisp), (52.0, Edges::Smooth)];
	for (x, edges) in copies {
		scene.fill_path_edges(
			&path,
			FillRule::EvenOdd,
			Affine2::from_translation(Vec2::new(x, 14.0)),
			&ink,
			edges,
		);
	}
	let pixels = Renderer::new(&gpu)
		.render_to_premul_rgba(&gpu, &scene, &mut Letter, [WIDTH, HEIGHT], 1.0, Rgba::TRANSPARENT)
		.expect("RGBA readback");
	let alpha = |x, y| pixels[(y * WIDTH + x) as usize].0[3];
	for y in 0..14 {
		for x in 0..WIDTH {
			let covered = (4..9).contains(&x) && (3..10).contains(&y);
			let expected = if covered {
				GLYPH[(y - 3) as usize][(x - 4) as usize]
			} else {
				0
			};
			assert!(
				alpha(x, y).abs_diff(expected) <= 3,
				"glyph at ({x}, {y}): alpha {} vs {expected}",
				alpha(x, y)
			);
		}
	}
	for (offset, _) in copies {
		for y in 0..38 {
			for x in 0..42 {
				let px = x as f32 + 0.5;
				let py = y as f32 + 0.5;
				let outside = [2.0 - px, px - 38.0, 2.0 - py, py - 34.0]
					.into_iter()
					.fold(f32::NEG_INFINITY, f32::max);
				let cutout = holes
					.into_iter()
					.map(|(cx, cy)| radius - (px - cx).hypot(py - cy))
					.fold(f32::NEG_INFINITY, f32::max);
				let distance = outside.max(cutout);
				if distance.abs() > 0.7 {
					let expected = if distance < 0.0 { 255 } else { 0 };
					let actual = alpha(x + offset as u32, y + 14);
					assert!(
						actual.abs_diff(expected) <= 8,
						"path at ({x}, {y}) + {offset}: alpha {actual} vs {expected}"
					);
				}
			}
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn retained_path_preserves_fractional_clip_coverage() {
	let clip = Rect::new(10.75, 0.0, 10.0, 32.0);
	let bounds = Rect::new(0.0, 0.0, 32.0, 32.0);
	let path = PathBuilder::from_rect(Rect::new(0.0, 0.0, 32.0, 32.0)).unwrap();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_clip(clip, Radii::ZERO);
	scene.fill_path(&path, FillRule::NonZero, stencil_math::Affine2::IDENTITY, &Paint::Solid(RED));
	scene.pop_clip();
	let actual = render(&scene, 32, 32, Rgba::WHITE);
	let mut reference = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	reference.push_clip(clip, Radii::ZERO);
	reference.fill(bounds, Radii::ZERO, &Paint::Solid(RED));
	reference.pop_clip();
	let expected = render(&reference, 32, 32, Rgba::WHITE);
	assert_eq!(
		actual.pixel(10, 16),
		expected.pixel(10, 16),
		"clip fringe must shade outside geometric bounds"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn ordinary_draws_and_composites_keep_ancestor_path_clips() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let mut builder = PathBuilder::new();
	builder.push_circle(16.0, 16.0, 12.0);
	let circle = builder.finish().unwrap();
	let bounds = Rect::new(0.0, 0.0, 32.0, 32.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_path_clip(&circle, FillRule::NonZero, stencil_math::Affine2::IDENTITY);
	scene.push_clip(Rect::new(0.0, 0.0, 24.0, 32.0), Radii::ZERO);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(RED));
	scene.glyphs(
		&[GlyphInstance { key: GlyphKey(0), x: 5.0, y: 8.0 }],
		&Paint::Solid(Rgba::new(0.0, 1.0, 0.0, 1.0)),
	);
	let mut layer = Layer::new(bounds);
	layer.opacity = 0.5;
	scene.push_layer(layer);
	scene.fill(
		Rect::new(12.0, 0.0, 20.0, 32.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(0.0, 0.0, 1.0, 1.0)),
	);
	scene.pop_layer();
	scene.pop_clip();
	scene.pop_clip();
	scene.fill(
		Rect::new(0.0, 28.0, 4.0, 4.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(0.0, 1.0, 0.0, 1.0)),
	);
	let image = renderer.render_to_image(&gpu, &scene, &mut Blocks, 32, 32, 1.0, Rgba::WHITE);
	assert_eq!(image.pixel(8, 16), Rgba8([255, 0, 0, 255]));
	let center = image.pixel(16, 16).0;
	assert!((127..=128).contains(&center[0]) && (127..=128).contains(&center[2]));
	assert_eq!([center[1], center[3]], [0, 255]);
	for (x, y) in [(5, 5), (23, 5), (28, 16)] {
		assert_eq!(image.pixel(x, y), Rgba8([255; 4]), "clip at ({x}, {y})");
	}
	assert_eq!(image.pixel(1, 30), Rgba8([0, 255, 0, 255]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn fixed_blends_preserve_coverage_and_local_paths() {
	use stencil_gfx::LayerOutputClip;

	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let rect = Rect::new(0.0, 0.0, 32.0, 32.0);
	let mut circle = PathBuilder::new();
	circle.push_circle(16.0, 16.0, 12.0);
	let circle = circle.finish().unwrap();
	for (mode, alpha) in
		[(BlendMode::Xor, 128u8), (BlendMode::Plus, 191), (BlendMode::DestinationOut, 96)]
	{
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(rect, Radii::ZERO, &Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 0.5)));
		scene.push_clip(rect, Radii::all(8.0));
		let mut layer = Layer::new(rect);
		layer.blend = mode;
		if mode == BlendMode::DestinationOut {
			layer.output_clip = Some(LayerOutputClip::Path(circle.clone(), FillRule::NonZero));
		}
		scene.push_layer(layer);
		scene.fill(rect, Radii::ZERO, &Paint::Solid(Rgba::new(0.0, 0.0, 1.0, 0.25)));
		scene.pop_layer();
		scene.pop_clip();
		let image =
			renderer.render_to_image(&gpu, &scene, &mut Blocks, 32, 32, 1.0, Rgba::TRANSPARENT);
		let center = image.pixel(16, 16).0;
		assert!(center[3].abs_diff(alpha) <= 1, "{mode:?}: {center:?}");
		if mode == BlendMode::Xor {
			assert!(center[2].abs_diff(64) <= 2, "half the blue source survives XOR: {center:?}");
		}
		assert_eq!(image.pixel(0, 0), Rgba8([255, 0, 0, 128]));
		if mode == BlendMode::DestinationOut {
			assert_eq!(image.pixel(5, 5), image.pixel(0, 0), "outside the circle, inside its bounds");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn layer_clips_blur_output_without_clipping_its_input() {
	use stencil_gfx::LayerOutputClip;

	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let extent = Rect::new(0.0, 0.0, 64.0, 48.0);
	let right = Rect::new(32.0, 0.0, 32.0, 48.0);
	for clip in [
		LayerOutputClip::Rounded(right, Radii::ZERO),
		LayerOutputClip::Path(PathBuilder::from_rect(right).unwrap(), FillRule::NonZero),
	] {
		let mut layer = Layer::new(extent);
		layer.output_clip = Some(clip);
		layer.filters.push(Filter::Blur(6.0));
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer);
		// The source lies entirely outside the clip. Its blur must cross in,
		// but every output sample outside the clip must be cut away.
		scene.fill(Rect::new(16.0, 8.0, 15.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
		scene.pop_layer();
		let image = renderer.render_to_image(&gpu, &scene, &mut Blocks, 64, 48, 1.0, Rgba::WHITE);
		assert_eq!(image.pixel(28, 24), Rgba8([255; 4]));
		assert!(image.pixel(33, 24).0[0] < 235, "blur from outside the clip is missing");
	}
}

/// A shadow is tinted coverage behind the unfiltered foreground, even
/// when its offset is fractional or it samples a lower-resolution blur.
#[cfg_attr(not(target_os = "macos"), test)]
fn shadow_coverage_keeps_tint_and_offset_at_each_blur_scale() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let rect = Rect::new(8.0, 16.0, 32.0, 32.0);
	for (sigma, offset) in [(0.0, 40.5), (0.32, 40.0), (2.0, 40.0), (2.0, 40.5), (6.0, 40.0)] {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		let mut layer = Layer::new(rect);
		layer.filters = vec![
			Filter::DropShadow {
				offset: Vec2::new(offset, 0.0),
				sigma,
				color: Rgba::new(0.0, 0.0, 1.0, 0.5),
			},
			Filter::Brightness(0.5),
		];
		scene.push_layer(layer);
		scene.fill(rect, Radii::ZERO, &Paint::Solid(RED));
		scene.pop_layer();
		let image = renderer.render_to_image(&gpu, &scene, &mut Blocks, 96, 64, 1.0, Rgba::BLACK);
		let [r, g, b, _] = image.pixel(24, 32).0;
		assert!(r.abs_diff(128) <= 1 && g == 0 && b == 0, "source at σ={sigma}");
		let blue = |x| image.pixel(x, 32).0[2];
		assert!(blue(64).abs_diff(64) <= 3, "tint at σ={sigma}: {}", blue(64));
		if offset == 40.5 {
			assert!(blue(48).abs_diff(32) <= 2, "subpixel edge at σ={sigma}: {}", blue(48));
		} else {
			assert!(blue(47) < blue(48), "edge at σ={sigma}");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn cached_glyphs_and_fills_follow_changing_rounded_clips() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	// Insert and remove an earlier instance, then change only its clip
	// allocation. A reused run must use this plan's prim range and clip
	// data rows, even when its own glyphs and rounded clip didn't change.
	for (radius, prefix, clipped_prefix) in [
		(0.0, true, false),
		(16.0, false, false),
		(16.0, true, false),
		(16.0, true, true),
		(0.0, false, false),
	] {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		if prefix {
			if clipped_prefix {
				scene.push_clip(Rect::new(0.0, 0.0, 2.0, 2.0), Radii::ZERO);
			}
			scene.fill(Rect::new(0.0, 0.0, 4.0, 4.0), Radii::ZERO, &Paint::Solid(RED));
			if clipped_prefix {
				scene.pop_clip();
			}
		}
		scene.push_clip(Rect::new(4.0, 4.0, 32.0, 32.0), Radii::all(radius));
		scene.glyphs(
			&[GlyphInstance { key: GlyphKey(0), x: 6.0, y: 9.0 }, GlyphInstance {
				key: GlyphKey(0),
				x:   20.0,
				y:   23.0,
			}],
			&Paint::Solid(RED),
		);
		scene.fill(
			Rect::new(28.0, 8.0, 4.0, 4.0),
			Radii::ZERO,
			&Paint::Solid(Rgba::new(0.0, 1.0, 0.0, 1.0)),
		);
		scene.pop_clip();
		let image =
			renderer.render_to_image(&gpu, &scene, &mut Blocks, 40, 40, 1.0, Rgba::TRANSPARENT);
		assert_eq!(image.pixel(1, 1).0[3], if prefix { 255 } else { 0 });
		assert_eq!(image.pixel(3, 3).0[3], if prefix && !clipped_prefix { 255 } else { 0 });
		assert_eq!(image.pixel(20, 20), Rgba8([255, 0, 0, 255]));
		assert_eq!(image.pixel(29, 10), Rgba8([0, 255, 0, 255]));
		if radius == 0.0 {
			assert_eq!(image.pixel(6, 6), Rgba8([255, 0, 0, 255]));
			assert_eq!(image.pixel(31, 8), Rgba8([0, 255, 0, 255]));
		} else {
			assert_eq!(image.pixel(6, 6), Rgba8([0; 4]));
			let edge = image.pixel(31, 8).0[3];
			assert!(edge > 0 && edge < 255, "rounded clip fringe: {edge}");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn pixel_aligned_layers_preserve_opacity_without_clamped_edge_fringes() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_clip(Rect::new(0.0, 0.0, 16.0, 12.0), Radii::ZERO);
	let rect = Rect::new(2.0, 2.0, 4.0, 4.0);
	let mut layer = Layer::new(rect);
	layer.transform = Mat4::from_translation(Vec3::new(3.0, 1.0, 0.0));
	layer.opacity = 0.5;
	scene.push_layer(layer);
	scene.fill(rect, Radii::ZERO, &Paint::Solid(RED.with_alpha(0.5)));
	scene.pop_layer();
	scene.pop_clip();
	for _ in 0..2 {
		let image =
			renderer.render_to_image(&gpu, &scene, &mut Blocks, 16, 12, 1.0, Rgba::TRANSPARENT);
		for (x, y) in [(5, 3), (8, 3), (5, 6), (8, 6)] {
			assert_eq!(image.pixel(x, y), Rgba8([255, 0, 0, 64]), "inside ({x}, {y})");
		}
		for (x, y) in [(4, 4), (9, 4), (6, 2), (6, 7)] {
			assert_eq!(image.pixel(x, y), Rgba8([0; 4]), "outside ({x}, {y})");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn long_edges_keep_winding_when_zoomed_far_beyond_the_viewport() {
	let mut builder = PathBuilder::new();
	builder.move_to(Vec2::splat(-128.0));
	builder.line_to(Vec2::splat(128.0));
	builder.line_to(Vec2::new(128.0, -128.0));
	builder.close();
	let path = builder.finish().unwrap();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill_path(
		&path,
		FillRule::NonZero,
		stencil_math::Affine2::from_scale(stencil_math::Vec2::splat(1_048_576.0)),
		&Paint::Solid(RED),
	);
	let image = render(&scene, 64, 64, Rgba::WHITE);
	assert_eq!(image.pixel(28, 4), Rgba8([255, 0, 0, 255]));
	assert_eq!(image.pixel(4, 28), Rgba8([255, 255, 255, 255]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn retained_curves_keep_fill_rules_clips_and_overlap_seams_at_zoom() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let mut builder = PathBuilder::new();
	builder.push_circle(32.0, 32.0, 28.0);
	builder.push_circle(32.0, 32.0, 10.0);
	let path = builder.finish().unwrap();
	let clip = PathBuilder::from_circle(Vec2::splat(32.0), 25.0).unwrap();
	for zoom in [1.0, 8.0] {
		let transform = stencil_math::Affine2::from_scale(stencil_math::Vec2::splat(zoom));
		let size = (64.0 * zoom) as u32;
		for rule in [FillRule::NonZero, FillRule::EvenOdd] {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			scene.push_clip(Rect::new(0.0, 0.0, size as f32, 48.0 * zoom), Radii::ZERO);
			scene.push_path_clip(&clip, FillRule::NonZero, transform);
			scene.fill_path(&path, rule, transform, &Paint::Solid(RED));
			scene.pop_clip();
			scene.pop_clip();
			scene.fill(
				Rect::new(0.0, 60.0 * zoom, 4.0 * zoom, 4.0 * zoom),
				Radii::ZERO,
				&Paint::Solid(RED),
			);
			assert_eq!(scene.image_dependencies().count(), 0);
			let image =
				renderer.render_to_image(&gpu, &scene, &mut Blocks, size, size, 1.0, Rgba::WHITE);
			let at = |x: f32, y: f32| image.pixel((x * zoom) as u32, (y * zoom) as u32);
			assert_eq!(at(32.0, 12.0), Rgba8([255, 0, 0, 255]));
			assert_eq!(at(32.0, 6.0), Rgba8([255, 255, 255, 255]), "curved clip");
			assert_eq!(at(32.0, 50.0), Rgba8([255, 255, 255, 255]), "rect clip");
			assert_eq!(at(1.0, 61.0), Rgba8([255, 0, 0, 255]), "balanced clip stack");
			if rule == FillRule::NonZero {
				assert_eq!(at(32.0, 32.0), Rgba8([255, 0, 0, 255]));
				assert_eq!(
					at(32.0, 22.0),
					Rgba8([255, 0, 0, 255]),
					"no false seam at overlapping contour"
				);
			} else {
				assert_eq!(at(32.0, 32.0), Rgba8([255, 255, 255, 255]));
			}
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn zoomed_layer_rasterizes_retained_curve_at_final_scale() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let mut b = PathBuilder::new();
	b.push_circle(4.0, 4.0, 3.0);
	let path = b.finish().unwrap();
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 8.0, 8.0));
	layer.transform = Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
	// Old callers' density hints must not impose the old 4x quality ceiling.
	layer.raster_scale = Some(2.0);
	scene.push_layer(layer);
	scene.fill_path(&path, FillRule::NonZero, stencil_math::Affine2::IDENTITY, &Paint::Solid(RED));
	scene.pop_layer();
	let image = renderer.render_to_image(&gpu, &scene, &mut Blocks, 128, 128, 1.0, Rgba::WHITE);
	assert_eq!(image.pixel(64, 15), Rgba8([255, 255, 255, 255]));
	assert_eq!(
		image.pixel(64, 17),
		Rgba8([255, 0, 0, 255]),
		"curve edge is not a magnified low-resolution texture"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn reflected_nonuniform_path_transform_preserves_local_gradient_and_stroke() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let path = PathBuilder::from_rect(Rect::new(10.0, 10.0, 20.0, 20.0)).unwrap();
	let transform = stencil_math::Affine2::from_scale_angle_translation(
		stencil_math::Vec2::new(-2.0, 1.0),
		0.0,
		stencil_math::Vec2::new(80.0, 0.0),
	);
	let paint = Paint::Gradient(Gradient::new(
		GradientGeometry::Linear { start: Vec2::new(10.0, 0.0), end: Vec2::new(30.0, 0.0) },
		[Stop { offset: 0.0, color: Rgba::BLACK }, Stop { offset: 1.0, color: Rgba::WHITE }],
	));
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill_path(&path, FillRule::NonZero, transform, &paint);
	let mut builder = PathBuilder::new();
	builder.move_to(Vec2::new(10.0, 40.0));
	builder.line_to(Vec2::new(30.0, 40.0));
	let line = builder.finish().unwrap();
	scene.stroke_path(
		&line,
		&StrokeStyle {
			width: 4.0,
			cap: LineCap::Square,
			dash: Some((Arc::from([4.0, 4.0]), 0.0)),
			..StrokeStyle::default()
		},
		transform,
		&Paint::Solid(RED),
	);
	let image = renderer.render_to_image(&gpu, &scene, &mut Blocks, 80, 48, 1.0, Rgba::WHITE);
	assert!(image.pixel(25, 20).0[0] > 200, "local gradient's white end reflects");
	assert!(
		image.pixel(55, 20).0[0] < 50,
		"gradient origin is user-space, not bounding-box-relative"
	);
	assert_eq!(image.pixel(62, 40), Rgba8([255, 0, 0, 255]), "square cap transforms with stroke");
	assert_eq!(
		image.pixel(62, 43),
		Rgba8([255, 255, 255, 255]),
		"stroke width keeps nonuniform transform"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn opaque_rect_covers_exactly_its_pixels() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(2.0, 2.0, 10.0, 10.0), Radii::ZERO, &Paint::Solid(RED));
	let img = render(&scene, 20, 20, Rgba::WHITE);
	assert_eq!(img.pixel(2, 2), Rgba8([255, 0, 0, 255]));
	assert_eq!(img.pixel(11, 11), Rgba8([255, 0, 0, 255]));
	assert_eq!(img.pixel(12, 5), Rgba8([255, 255, 255, 255]));
	assert_eq!(img.pixel(1, 5), Rgba8([255, 255, 255, 255]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn outer_shadow_darkens_outside_but_not_inside_the_box() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let shadow = Shadow {
		offset: Vec2::new(0.0, 0.0),
		blur:   8.0,
		spread: 0.0,
		color:  Rgba::BLACK,
		inset:  false,
	};
	scene.shadow(Rect::new(20.0, 20.0, 20.0, 20.0), Radii::all(4.0), &shadow);
	let img = render(&scene, 60, 60, Rgba::WHITE);
	assert_eq!(img.pixel(30, 30), Rgba8([255, 255, 255, 255]), "box interior stays clear");
	let edge = img.pixel(18, 30).0[0];
	assert!(edge < 200, "just outside the edge is shaded, got {edge}");
	let far = img.pixel(2, 30).0[0];
	assert!(far > edge && far > 245, "shadow fades with distance, got {far}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn outline_strips_match_full_quads_at_edges_and_seams() {
	use stencil_gfx::LineStyle;

	let (w, h, scale) = (224, 160, 2.0);
	let draw = |s: &mut Scene| {
		let rect = Rect::new(9.25, 10.5, 84.5, 54.75);
		let radii = Radii {
			tl:       Vec2::new(18.0, 8.0),
			tr:       Vec2::new(5.0, 12.0),
			br:       Vec2::new(16.0, 6.0),
			bl:       Vec2::new(2.0, 15.0),
			exponent: 2.0,
		};
		let shadow = Shadow {
			offset: Vec2::new(5.5, -3.25),
			blur:   6.0,
			spread: 1.5,
			color:  Rgba::BLACK.with_alpha(0.65),
			inset:  false,
		};
		s.shadow(rect, radii, &shadow);
		s.shadow(rect, radii, &Shadow { blur: 0.0, spread: 4.0, inset: true, ..shadow });
		s.border(
			rect,
			radii,
			stencil_math::Insets::new(1.5, 3.0, 0.75, 5.0),
			[RED.with_alpha(0.6); 4],
			[LineStyle::Solid, LineStyle::Dashed, LineStyle::Solid, LineStyle::Dotted],
		);
		s.ring(rect.outset(-7.0), Radii::all(9.0), 1.25, &Paint::Solid(RED.with_alpha(0.5)));
	};
	let scene = |tiled| {
		let mut s = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		s.push_clip(Rect::new(-1.5, -3.25, 115.0, 85.0), Radii::all(40.0));
		if tiled {
			// Only 16x16 device pixels visible per draw, so the planner
			// keeps one full quad. Compare away from these extra clip edges.
			for y in (0..h).step_by(16) {
				for x in (0..w).step_by(16) {
					s.push_clip(Rect::new(x as f32 / scale, y as f32 / scale, 8.0, 8.0), Radii::ZERO);
					draw(&mut s);
					s.pop_clip();
				}
			}
		} else {
			draw(&mut s);
		}
		s.pop_clip();
		s
	};
	let gpu = test_gpu::device().expect("GPU device");
	let (outline, reference) = (scene(false), scene(true));
	let mut renderer = renderer_with(&gpu, true, 4);
	let mut render = |s| renderer.render_to_image(&gpu, s, &mut Blocks, w, h, scale, Rgba::WHITE);
	let (actual, expected) = (render(&outline), render(&reference));
	for y in (0..h).step_by(16) {
		for x in (0..w).step_by(16) {
			let patch = Rect::new(x as f32 + 2.0, y as f32 + 2.0, 12.0, 12.0);
			let diff = max_diff_in(&actual, &expected, patch);
			assert!(diff <= 1, "tile ({x},{y}): max channel difference {diff}");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn inset_hairline_shadow_draws_one_pixel_inside() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let shadow =
		Shadow { offset: Vec2::new(0.0, 0.0), blur: 0.0, spread: 1.0, color: RED, inset: true };
	scene.shadow(Rect::new(4.0, 4.0, 12.0, 12.0), Radii::ZERO, &shadow);
	let img = render(&scene, 20, 20, Rgba::WHITE);
	assert_eq!(img.pixel(4, 10), Rgba8([255, 0, 0, 255]));
	assert_eq!(img.pixel(5, 10), Rgba8([255, 255, 255, 255]));
	assert_eq!(img.pixel(3, 10), Rgba8([255, 255, 255, 255]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn neutral_filters_keep_group_coverage_under_a_fractional_clip() {
	let rect = Rect::new(0.0, 0.0, 32.0, 24.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_clip(Rect::new(4.25, 0.0, 20.0, 24.0), Radii::ZERO);
	scene.push_layer(Layer { filters: vec![Filter::Opacity(1.0)], ..Layer::new(rect) });
	for color in [Rgba::WHITE, RED] {
		scene.fill(rect, Radii::ZERO, &Paint::Solid(color));
	}
	scene.pop_layer();
	scene.pop_clip();
	let image = render(&scene, 32, 24, Rgba::BLACK);
	// White underneath red may not leak through the group's fractional edge.
	let Rgba8([r, g, b, _]) = image.pixel(4, 10);
	assert!(r > 0 && r < 255);
	assert_eq!((g, b), (0, 0));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn half_opacity_layer_halves_alpha() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 16.0, 16.0));
	layer.opacity = 0.5;
	scene.push_layer(layer);
	scene.fill(Rect::new(0.0, 0.0, 16.0, 16.0), Radii::ZERO, &Paint::Solid(RED));
	scene.pop_layer();
	let img = render(&scene, 16, 16, Rgba::TRANSPARENT);
	let Rgba8([r, g, b, a]) = img.pixel(8, 8);
	assert!((127..=129).contains(&a), "alpha {a}");
	assert!(r >= 250 && g == 0 && b == 0, "straight color {r} {g} {b}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn glyphs_land_at_pen_origin_minus_bearing() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.glyphs(&[GlyphInstance { key: GlyphKey(7), x: 5.0, y: 10.0 }], &Paint::Solid(Rgba::BLACK));
	let img = render(&scene, 20, 20, Rgba::WHITE);
	assert_eq!(img.pixel(5, 7), Rgba8([0, 0, 0, 255]));
	assert_eq!(img.pixel(7, 9), Rgba8([0, 0, 0, 255]));
	assert_eq!(img.pixel(8, 8), Rgba8([255, 255, 255, 255]));
	assert_eq!(img.pixel(6, 10), Rgba8([255, 255, 255, 255]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn glyph_runs_keep_clips_and_damage_when_visible_glyphs_change() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let scene = |x: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_clip(Rect::new(4.0, 0.0, 8.0, 16.0), Radii::ZERO);
		scene.glyphs(
			&[
				GlyphInstance { key: GlyphKey(1), x: -20.0, y: 8.0 },
				GlyphInstance { key: GlyphKey(1), x, y: 8.0 },
				GlyphInstance { key: GlyphKey(1), x: 40.0, y: 8.0 },
			],
			&Paint::Solid(Rgba::BLACK),
		);
		scene.pop_clip();
		// This run must not inherit the preceding run's clip.
		scene.glyphs(&[GlyphInstance { key: GlyphKey(1), x: 16.0, y: 8.0 }], &Paint::Solid(RED));
		scene
	};
	for x in [3.0, 10.0, 30.0, 5.0] {
		let scene = scene(x);
		let draw =
			|r: &mut Renderer| r.render_to_image(&gpu, &scene, &mut Blocks, 24, 16, 1.0, Rgba::WHITE);
		let actual = draw(&mut renderer);
		assert_eq!(actual, draw(&mut Renderer::new(&gpu)));
		assert_eq!(actual.pixel(3, 6), Rgba8([255, 255, 255, 255]));
		assert_eq!(actual.pixel(12, 6), Rgba8([255, 255, 255, 255]));
		assert_eq!(actual.pixel(17, 6), Rgba8([255, 0, 0, 255]));
		let ink_x = match x as i32 {
			3 => Some(4),
			10 => Some(11),
			5 => Some(6),
			_ => None,
		};
		if let Some(x) = ink_x {
			assert_eq!(actual.pixel(x, 6), Rgba8([0, 0, 0, 255]));
		}
	}
}

/// Frame shape of the agent canvas: a backdrop-filtered sibling, a filtered
/// and transformed layer with a filtered child, then a cached layer. Filter
/// chains free their intermediate targets mid-frame; a cached layer must not
/// take one of those slots while planned passes still reference it.
fn layered_scene() -> Scene {
	let blue = Rgba::new(0.0, 0.0, 1.0, 1.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 30.0, 30.0), Radii::ZERO, &Paint::Solid(blue));
	let glass_rect = Rect::new(0.0, 0.0, 30.0, 30.0);
	let mut glass = Layer::new(glass_rect);
	glass.backdrop = vec![Filter::Blur(2.0), Filter::Saturate(1.5)];
	glass.backdrop_shape = Some((glass_rect, Radii::all(4.0)));
	scene.push_layer(glass);
	scene.fill(glass_rect, Radii::all(4.0), &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 0.2)));
	scene.pop_layer();

	let mut sheet = Layer::new(Rect::new(0.0, 0.0, 30.0, 30.0));
	sheet.transform = Mat4::from_translation(Vec3::new(40.0, 0.0, 0.0));
	sheet.filters = vec![Filter::Blur(0.5), Filter::Saturate(1.0)];
	scene.push_layer(sheet);
	scene.fill(Rect::new(0.0, 0.0, 30.0, 30.0), Radii::ZERO, &Paint::Solid(RED));
	let mut child = Layer::new(Rect::new(5.0, 5.0, 20.0, 20.0));
	child.filters = vec![Filter::Brightness(1.0)];
	child.opacity = 0.5;
	scene.push_layer(child);
	scene.fill(Rect::new(5.0, 5.0, 20.0, 20.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.pop_layer();
	scene.pop_layer();

	let cached = Layer::new(Rect::new(80.0, 0.0, 30.0, 30.0));
	scene.push_layer(cached);
	scene.fill(Rect::new(80.0, 0.0, 30.0, 30.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	scene.pop_layer();
	scene
}

#[cfg_attr(not(target_os = "macos"), test)]
fn cached_layer_after_filter_chains_keeps_every_pass_target() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let scene = layered_scene();
	// The second frame hits the layer cache.
	for frame in 0..2 {
		let img = renderer.render_to_image(&gpu, &scene, &mut Blocks, 120, 30, 1.0, Rgba::WHITE);
		let Rgba8([r, g, b, _]) = img.pixel(15, 15);
		assert!(b > 200 && r < 120 && g < 120, "frame {frame}: glass over blue, got {r} {g} {b}");
		assert_eq!(img.pixel(42, 2), Rgba8([255, 0, 0, 255]), "frame {frame}: transformed sheet");
		let Rgba8([r, g, b, _]) = img.pixel(55, 15);
		assert!(
			r == 255 && (120..=135).contains(&g) && g == b,
			"frame {frame}: child at 50%, got {r} {g} {b}"
		);
		assert_eq!(img.pixel(95, 15), Rgba8([0, 0, 0, 255]), "frame {frame}: cached layer");
	}
}

/// An inline child's passes are planned with the parent's operations
/// set aside. Its backdrop reuses the same size class as the parent's
/// queued filters, but cannot take their textures out of the pool.
#[cfg_attr(not(target_os = "macos"), test)]
fn a_nested_backdrop_keeps_the_parent_filters_scratch_alive() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	let patch = Rect::new(12.0, 12.0, 32.0, 32.0);
	for _ in 0..3 {
		let mut layer = Layer::new(patch);
		layer.filters = vec![Filter::Blur(1.0)];
		scene.push_layer(layer);
	}
	scene.fill(patch, Radii::ZERO, &Paint::Solid(RED));
	for _ in 0..3 {
		scene.pop_layer();
	}

	scene.fill(Rect::new(96.0, 0.0, 2.0, 80.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	let mut camera = Layer::new(Rect::new(0.0, 0.0, 160.0, 80.0));
	camera.transform = Mat4::from_scale(Vec3::new(0.98, 0.98, 1.0));
	scene.push_layer(camera);
	let lens = Rect::new(84.0, 12.0, 32.0, 32.0);
	let mut glass = Layer::new(lens);
	glass.backdrop = vec![Filter::Blur(2.0)];
	glass.backdrop_shape = Some((lens, Radii::ZERO));
	scene.push_layer(glass);
	scene.fill(lens, Radii::ZERO, &Paint::Solid(Rgba::TRANSPARENT));
	scene.pop_layer();
	scene.pop_layer();

	let image = render(&scene, 160, 80, Rgba::WHITE);
	assert_eq!(image.pixel(28, 28), Rgba8([255, 0, 0, 255]));
	assert_eq!(image.pixel(96, 6), Rgba8([0, 0, 0, 255]));
	let under = image.pixel(96, 28).0[0];
	assert!((80..220).contains(&under), "the nested lens blurs the line: {under}");
}

/// A 2 px black line under a fully transparent layer that blurs its
/// backdrop, the line inside `depth` nested transform-only layers.
fn see_through_scene(depth: usize) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 200.0, 200.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::from_u32(0xeeeeee)),
	);
	for _ in 0..depth {
		let mut camera = Layer::new(Rect::new(0.0, 0.0, 200.0, 200.0));
		camera.transform = Mat4::from_translation(Vec3::new(2.0, 1.0, 0.0))
			* Mat4::from_scale(Vec3::new(0.98, 0.98, 1.0));
		scene.push_layer(camera);
	}
	scene.fill(Rect::new(95.0, 0.0, 2.0, 200.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	let shape = Rect::new(50.0, 50.0, 100.0, 100.0);
	let mut glass = Layer::new(shape);
	glass.backdrop = vec![Filter::Blur(14.0)];
	glass.backdrop_shape = Some((shape, Radii::ZERO));
	scene.push_layer(glass);
	scene.fill(shape, Radii::ZERO, &Paint::Solid(Rgba::TRANSPARENT));
	scene.pop_layer();
	for _ in 0..depth {
		scene.pop_layer();
	}
	scene
}

#[cfg_attr(not(target_os = "macos"), test)]
fn backdrop_filter_sees_through_transform_only_layers() {
	for depth in 0..3 {
		let img = render(&see_through_scene(depth), 200, 200, Rgba::WHITE);
		// The line's column under the glass is blurred away over the light page…
		let x = (0..200).min_by_key(|&x| img.pixel(x, 20).0[0]).unwrap();
		assert!(img.pixel(x, 20).0[0] < 40, "depth {depth}: line visible above the glass");
		let under = img.pixel(x, 100).0[0];
		assert!(under > 200, "depth {depth}: backdrop not blurred over the page ({under})");
	}
}

/// The filtered backdrop replaces the content under its shape: over a
/// transparent canvas (a see-through window) a line under a blurring glass
/// shows only blurred, never crisp through the translucent blur. With the
/// glass at half opacity, half of the unfiltered line shows.
#[cfg_attr(not(target_os = "macos"), test)]
fn translucent_backdrop_replaces_the_unfiltered_content_under_it() {
	let scene = |opacity: f32| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(95.0, 0.0, 2.0, 200.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
		let shape = Rect::new(50.0, 50.0, 100.0, 100.0);
		let mut glass = Layer::new(shape);
		glass.opacity = opacity;
		glass.backdrop = vec![Filter::Blur(14.0)];
		glass.backdrop_shape = Some((shape, Radii::ZERO));
		scene.push_layer(glass);
		scene.fill(shape, Radii::ZERO, &Paint::Solid(Rgba::TRANSPARENT));
		scene.pop_layer();
		scene
	};
	let img = render(&scene(1.0), 200, 200, Rgba::TRANSPARENT);
	assert_eq!(img.pixel(95, 20).0[3], 255, "the line above the glass");
	let under = img.pixel(95, 100).0[3];
	assert!(under > 0 && under < 80, "only the blurred line under the glass, got alpha {under}");
	let half = render(&scene(0.5), 200, 200, Rgba::TRANSPARENT)
		.pixel(95, 100)
		.0[3];
	assert!(
		(115..=170).contains(&half),
		"half the line under a half-opaque glass, got alpha {half}"
	);
}

/// Glyph `k` is a 6x6 A8 bitmap with a pattern unique to `k + .0` (the
/// offset models a font system with its own key space).
struct Patterns(u64);

fn pattern(k: u64, x: u32, y: u32) -> bool {
	(u64::from(x) + u64::from(y) * 6 + k * 7) % 5 < 2
}

impl GlyphSource for Patterns {
	fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage> {
		let data = (0..36)
			.map(|i| {
				if pattern(key.0 + self.0, i % 6, i / 6) {
					255
				} else {
					0
				}
			})
			.collect();
		Some(GlyphImage { width: 6, height: 6, left: 0, top: 6, data, format: GlyphFormat::Mask })
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn atlas_eviction_never_shows_stale_glyphs() {
	let gpu = test_gpu::device().expect("Metal device");
	// Two 16² pages hold four 6x6 glyphs each (1 texel gutters).
	let geometry = AtlasGeometry { page: 16, mono_pages: 2, color_pages: 1 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	let frames: [&[u64]; 6] =
		[&[0, 1, 2, 3], &[4, 5, 6, 7], &[8, 9, 10, 11], &[0, 1, 2, 3], &[0, 1, 2, 3, 4, 5, 6, 7], &[
			11, 3, 8, 2, 9, 1, 10, 0,
		]];
	for (f, keys) in frames.iter().enumerate() {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let glyphs: Vec<GlyphInstance> = keys
			.iter()
			.enumerate()
			.map(|(i, &k)| GlyphInstance { key: GlyphKey(k), x: 2.0 + i as f32 * 8.0, y: 8.0 })
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
		let img = renderer.render_to_image(&gpu, &scene, &mut Patterns(0), 70, 10, 1.0, Rgba::WHITE);
		assert_glyphs(&img, keys, 0, &format!("frame {f}"));
	}
}

/// Glyph instances drawing `key` at slot `slot` (x = 2 + 8·slot) of the row
/// whose glyph tops are at `top`, in lookup order.
fn slotted(row: &[(u64, u32)], top: u32) -> Vec<GlyphInstance> {
	row.iter()
		.map(|&(key, slot)| GlyphInstance {
			key: GlyphKey(key),
			x:   2.0 + slot as f32 * 8.0,
			y:   (top + 6) as f32,
		})
		.collect()
}

/// Asserts `keys[i]` sits at slot `i` of the row whose glyph tops are at
/// `top`.
fn assert_row_at(img: &Image, keys: &[u64], top: u32, what: &str) {
	for (i, &k) in keys.iter().enumerate() {
		for y in 0..6 {
			for x in 0..6 {
				let want = if pattern(k, x, y) { 0 } else { 255 };
				let got = img.pixel(2 + i as u32 * 8 + x, top + y).0[0];
				assert_eq!(got, want, "{what}: glyph {k} texel ({x}, {y})");
			}
		}
	}
}

/// A glyph that finds no room in the atlas, because the frame's glyphs are
/// scattered over every page so that none can be evicted, draws from the
/// next frame on: at the root (in the middle of its run, where the run's
/// bounds do not change when it appears) and in a cached layer raster.
#[cfg_attr(not(target_os = "macos"), test)]
fn glyphs_without_room_draw_from_the_next_frame() {
	let gpu = test_gpu::device().expect("Metal device");
	// Three 16² pages of four 6x6 glyphs each (1 texel gutters).
	let geometry = AtlasGeometry { page: 16, mono_pages: 3, color_pages: 1 };
	for layered in [false, true] {
		let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
		// Glyph 0 on page 0, 4 on page 1 and 8 on page 2, each page full.
		let warmup: [&[(u64, u32)]; 3] = [
			&[(0, 0), (1, 1), (2, 2), (3, 3)],
			&[(0, 0), (4, 1), (5, 2), (6, 3), (7, 4)],
			&[(0, 0), (4, 1), (8, 2), (9, 3), (10, 4), (11, 5)],
		];
		for (f, row) in warmup.iter().enumerate() {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			scene.glyphs(&slotted(row, 2), &Paint::Solid(Rgba::BLACK));
			renderer.render_to_image(&gpu, &scene, &mut Patterns(0), 70, 10, 1.0, Rgba::WHITE);
			assert!(!renderer.missing_glyphs(), "warmup frame {f}: every glyph has room");
		}
		// 0, 4 and 8 pin every page before 12, drawn second, needs room.
		let row = [(0, 0), (4, 2), (8, 3), (12, 1)];
		for f in 0..4 {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			if layered {
				let mut layer = Layer::new(Rect::new(0.0, 0.0, 70.0, 10.0));
				layer.transform = Mat4::from_translation(Vec3::new(1.0, 0.0, 0.0));
				scene.push_layer(layer);
				let mut glyphs = slotted(&row, 2);
				for glyph in &mut glyphs {
					glyph.x -= 1.0;
				}
				scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
				scene.pop_layer();
			} else {
				scene.glyphs(&slotted(&row, 2), &Paint::Solid(Rgba::BLACK));
			}
			let img =
				renderer.render_to_image(&gpu, &scene, &mut Patterns(0), 70, 10, 1.0, Rgba::WHITE);
			let what = format!("layered {layered}, frame {f}");
			assert_eq!(renderer.missing_glyphs(), f == 0, "{what}: asks for another frame");
			if f > 0 {
				assert_row_at(&img, &[0, 12, 4, 8], 2, &what);
			}
		}
	}
}

/// A hovered block zooming in rasterizes its text at a new size every frame
/// (new glyph keys, in a composited layer like the block's), while the rest
/// of the window's text keeps gaining glyphs (output arriving). Once the zoom
/// settles, its cached raster and the other text draw every glyph.
#[cfg_attr(not(target_os = "macos"), test)]
fn zoom_animations_never_leave_text_missing() {
	let gpu = test_gpu::device().expect("Metal device");
	// Twelve 6x6 glyph slots: enough for any one frame's glyphs, packed.
	let geometry = AtlasGeometry { page: 16, mono_pages: 3, color_pages: 1 };
	let mut renderer = Renderer::with_atlas_geometry(&gpu, geometry);
	let settled = 40;
	for f in 0..settled + 6 {
		// The window's text: one more glyph every five frames, up to seven.
		let text: Vec<u64> = (0..(1 + f / 5).min(7)).collect();
		// The block's text at this frame's zoom step.
		let step = f.min(settled) + 1;
		let zoomed: Vec<u64> = (0..3).map(|i| step * 100 + i).collect();
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let row: Vec<(u64, u32)> = text.iter().zip(0..).map(|(&k, slot)| (k, slot)).collect();
		scene.glyphs(&slotted(&row, 2), &Paint::Solid(Rgba::BLACK));
		let mut layer = Layer::new(Rect::new(0.0, 10.0, 70.0, 10.0));
		layer.transform = Mat4::from_translation(Vec3::new(1.0, 0.0, 0.0));
		scene.push_layer(layer);
		let row: Vec<(u64, u32)> = zoomed.iter().zip(0..).map(|(&k, slot)| (k, slot)).collect();
		let mut glyphs = slotted(&row, 12);
		for glyph in &mut glyphs {
			glyph.x -= 1.0;
		}
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
		scene.pop_layer();
		let img = renderer.render_to_image(&gpu, &scene, &mut Patterns(0), 70, 22, 1.0, Rgba::WHITE);
		if f > settled {
			let what = format!("frame {f}");
			assert_row_at(&img, &text, 2, &what);
			assert_row_at(&img, &zoomed, 12, &what);
		}
	}
}

/// Asserts glyph `k + offset` sits at slot `i` of a row starting at x = 2.
fn assert_glyphs(img: &Image, keys: &[u64], offset: u64, what: &str) {
	for (i, &k) in keys.iter().enumerate() {
		for y in 0..6 {
			for x in 0..6 {
				let want = if pattern(k + offset, x, y) { 0 } else { 255 };
				let got = img.pixel(2 + i as u32 * 8 + x, 2 + y).0[0];
				assert_eq!(got, want, "{what}: glyph {k} texel ({x}, {y})");
			}
		}
	}
}

#[test]
fn reset_caches_starts_a_new_key_space() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let keys = [0, 1, 2];
	let scene_for = |shade: Rgba| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let glyphs: Vec<GlyphInstance> = keys
			.iter()
			.enumerate()
			.map(|(i, &k)| GlyphInstance { key: GlyphKey(k), x: 2.0 + i as f32 * 8.0, y: 8.0 })
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::BLACK));
		let cached = Layer::new(Rect::new(30.0, 0.0, 10.0, 10.0));
		scene.push_layer(cached);
		scene.fill(Rect::new(30.0, 0.0, 10.0, 10.0), Radii::ZERO, &Paint::Solid(shade));
		scene.pop_layer();
		scene
	};
	let img =
		renderer.render_to_image(&gpu, &scene_for(RED), &mut Patterns(0), 40, 10, 1.0, Rgba::WHITE);
	assert_glyphs(&img, &keys, 0, "first document");
	assert_eq!(img.pixel(35, 5), Rgba8([255, 0, 0, 255]));
	// A new document: its font system reuses keys 0..3 for other glyphs and
	// its node ids reuse cache key 1.
	renderer.reset_caches();
	let blue = Rgba::new(0.0, 0.0, 1.0, 1.0);
	let img = renderer.render_to_image(
		&gpu,
		&scene_for(blue),
		&mut Patterns(100),
		40,
		10,
		1.0,
		Rgba::WHITE,
	);
	assert_glyphs(&img, &keys, 100, "second document");
	assert_eq!(img.pixel(35, 5), Rgba8([0, 0, 255, 255]));
}

/// Vertical black bars `bar` wide every `period` px across `rect`.
fn bars(scene: &mut Scene, rect: Rect, period: f32, bar: f32) {
	let n = (rect.w / period).ceil() as u32;
	for i in 0..n {
		let x = rect.x + i as f32 * period;
		scene.fill(Rect::new(x, rect.y, bar, rect.h), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	}
}

/// Largest red-channel difference between two images over `x0..x1, y0..y1`.
fn max_diff(a: &Image, b: &Image, x0: u32, x1: u32, y0: u32, y1: u32) -> u8 {
	let mut worst = 0;
	for y in y0..y1 {
		for x in x0..x1 {
			worst = worst.max(a.pixel(x, y).0[0].abs_diff(b.pixel(x, y).0[0]));
		}
	}
	worst
}

#[cfg_attr(not(target_os = "macos"), test)]
fn scaled_layer_rasterized_at_its_screen_scale_matches_a_direct_render() {
	// scale(0.5) with a matching raster scale: 1 px bars on screen stay crisp.
	let mut layered = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 64.0, 16.0));
	layer.transform =
		Mat4::from_translation(Vec3::new(8.0, 2.0, 0.0)) * Mat4::from_scale(Vec3::new(0.5, 0.5, 1.0));
	layer.raster_scale = Some(0.5);
	layered.push_layer(layer);
	bars(&mut layered, Rect::new(0.0, 0.0, 64.0, 16.0), 4.0, 2.0);
	layered.pop_layer();
	let mut direct = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	bars(&mut direct, Rect::new(8.0, 2.0, 32.0, 8.0), 2.0, 1.0);
	let a = render(&layered, 48, 12, Rgba::WHITE);
	let b = render(&direct, 48, 12, Rgba::WHITE);
	assert!(max_diff(&a, &b, 0, 48, 0, 12) <= 2, "scaled layer differs from direct render");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn perspective_magnified_layer_rasterized_at_its_screen_scale_matches_a_direct_render() {
	// perspective(1000px) translateZ(500px) doubles everything.
	let mut p = Mat4::IDENTITY;
	p.z_axis.w = -1.0 / 1000.0;
	let m = p * Mat4::from_translation(Vec3::new(0.0, 0.0, 500.0));
	let bounds = Rect::new(0.0, 0.0, 24.0, 8.0);
	let mut layered = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(bounds);
	layer.transform = m;
	layer.raster_scale = Some(stencil_gfx::transform_scale(&m, &bounds));
	layered.push_layer(layer);
	bars(&mut layered, bounds, 2.0, 1.0);
	layered.pop_layer();
	let mut direct = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	bars(&mut direct, Rect::new(0.0, 0.0, 48.0, 16.0), 4.0, 2.0);
	let a = render(&layered, 48, 16, Rgba::WHITE);
	let b = render(&direct, 48, 16, Rgba::WHITE);
	assert!(max_diff(&a, &b, 0, 48, 0, 16) <= 2, "magnified layer differs from direct render");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn minified_layer_is_box_filtered_not_aliased() {
	// A 1-in-4 bar pattern shrunk 4x from a full-resolution raster averages to
	// 25% ink; point-sampling bilinear taps would land between bars (white).
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 128.0, 32.0));
	layer.transform = Mat4::from_scale(Vec3::new(0.25, 0.25, 1.0));
	scene.push_layer(layer);
	bars(&mut scene, Rect::new(0.0, 0.0, 128.0, 32.0), 4.0, 1.0);
	scene.pop_layer();
	let img = render(&scene, 32, 8, Rgba::WHITE);
	for y in 1..7 {
		for x in 1..31 {
			let v = img.pixel(x, y).0[0];
			assert!((185..=197).contains(&v), "pixel ({x}, {y}) = {v}, want ~191");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn axis_aligned_layers_snap_to_device_pixels() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 4.0, 4.0));
	layer.transform = Mat4::from_translation(Vec3::new(10.3, 2.6, 0.0));
	scene.push_layer(layer);
	scene.fill(Rect::new(0.0, 0.0, 4.0, 4.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	scene.pop_layer();
	let img = render(&scene, 20, 10, Rgba::WHITE);
	for y in 0..10 {
		for x in 0..20 {
			let inside = (10..14).contains(&x) && (3..7).contains(&y);
			let want = if inside {
				Rgba8([0, 0, 0, 255])
			} else {
				Rgba8([255, 255, 255, 255])
			};
			assert_eq!(img.pixel(x, y), want, "pixel ({x}, {y})");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn raster_offset_aligns_texels_with_the_screen_pixel_grid() {
	// Screen translation (10.3, 2.6) at scale 1: the producer passes the
	// fractional part as the raster offset and snaps its content to the
	// shifted grid (x = n - 0.3, y = n - 0.6), which lands on whole pixels.
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(-1.0, -1.0, 6.0, 6.0));
	layer.transform = Mat4::from_translation(Vec3::new(10.3, 2.6, 0.0));
	layer.raster_offset = Some(Vec2::new(0.3, 0.6));
	scene.push_layer(layer);
	scene.fill(Rect::new(-0.3, 0.4, 4.0, 4.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	scene.pop_layer();
	let img = render(&scene, 20, 10, Rgba::WHITE);
	for y in 0..10 {
		for x in 0..20 {
			let inside = (10..14).contains(&x) && (3..7).contains(&y);
			let want = if inside {
				Rgba8([0, 0, 0, 255])
			} else {
				Rgba8([255, 255, 255, 255])
			};
			assert_eq!(img.pixel(x, y), want, "pixel ({x}, {y})");
		}
	}
}

/// A white page with a colored block under a blurred glass pane and another
/// block elsewhere.
fn glass_scene(under: Rgba, elsewhere_x: f32) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 200.0, 60.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.fill(Rect::new(20.0, 20.0, 20.0, 20.0), Radii::ZERO, &Paint::Solid(under));
	scene.fill(Rect::new(elsewhere_x, 20.0, 10.0, 10.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	let pane = Rect::new(10.0, 10.0, 40.0, 40.0);
	let mut glass = Layer::new(pane);
	glass.backdrop = vec![Filter::Blur(3.0), Filter::Saturate(1.5)];
	glass.backdrop_shape = Some((pane, Radii::all(6.0)));
	scene.push_layer(glass);
	scene.fill(pane, Radii::all(6.0), &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 0.25)));
	scene.pop_layer();
	scene
}

#[test]
fn damage_reuses_backdrops_away_from_changes_and_recomputes_under_them() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let red = Rgba::new(1.0, 0.0, 0.0, 1.0);
	let blue = Rgba::new(0.0, 0.0, 1.0, 1.0);
	let mut frame = |scene: &Scene| {
		let img = renderer.render_to_image(&gpu, scene, &mut Blocks, 200, 60, 1.0, Rgba::WHITE);
		(img, renderer.frame_timings().passes)
	};
	let fresh = |scene: &Scene| {
		Renderer::new(&gpu).render_to_image(&gpu, scene, &mut Blocks, 200, 60, 1.0, Rgba::WHITE)
	};
	let first = glass_scene(red, 120.0);
	let (first_img, full_passes) = frame(&first);
	// Unchanged: nothing is redrawn.
	let (img, idle_passes) = frame(&first);
	assert_eq!(img, first_img);
	assert_eq!(idle_passes, 0, "an unchanged frame draws nothing");
	// A change away from the pane: redrawn, the backdrop result reused.
	let moved = glass_scene(red, 150.0);
	let (img, moved_passes) = frame(&moved);
	assert_eq!(img, fresh(&moved), "partial redraw matches a full render");
	// A change under the pane: the backdrop is recomputed.
	let recolored = glass_scene(blue, 150.0);
	let (img, recolored_passes) = frame(&recolored);
	assert_eq!(img, fresh(&recolored), "the pane shows the new backdrop");
	assert!(
		moved_passes < recolored_passes,
		"reused backdrop: {moved_passes} passes, recomputed: {recolored_passes} (full: \
		 {full_passes})"
	);
}

/// A backdrop chain ending in a blur is kept at the blur's resolution and
/// interpolated by the composite; one more filter after it needs the full
/// size. Both must show the same pixels, the first from less memory.
#[test]
fn a_backdrop_kept_at_blur_resolution_matches_the_full_size_one() {
	let gpu = test_gpu::device().expect("GPU device");
	let draw = |scene: &Scene| {
		let mut renderer = Renderer::new(&gpu);
		let image = renderer.render_to_image(&gpu, scene, &mut Blocks, 240, 160, 1.0, Rgba::WHITE);
		(image, renderer.memory(0).scratch.backdrops)
	};
	let saturate = Filter::ColorMatrix([
		[1.6, -0.5, -0.1, 0.0, 0.0],
		[-0.2, 1.3, -0.1, 0.0, 0.0],
		[-0.2, -0.5, 1.7, 0.0, 0.0],
		[0.0, 0.0, 0.0, 1.0, 0.0],
	]);
	// Changes no 8-bit value, but is no identity to skip.
	let barely = Filter::ColorMatrix([
		[1.0, 0.0, 0.0, 0.0, 1e-5],
		[0.0, 1.0, 0.0, 0.0, 0.0],
		[0.0, 0.0, 1.0, 0.0, 0.0],
		[0.0, 0.0, 0.0, 1.0, 0.0],
	]);
	let whole = [Rect::new(20.0, 20.0, 200.0, 120.0)];
	let fractional = [Rect::new(20.3, 21.7, 133.3, 91.9)];
	let several = [
		Rect::new(4.0, 10.0, 70.0, 130.0),
		Rect::new(85.5, 10.0, 70.0, 60.0),
		Rect::new(165.0, 30.0, 70.0, 100.0),
	];
	for (name, panes) in [("whole", &whole[..]), ("fractional", &fractional), ("several", &several)]
	{
		for chain in [vec![Filter::Blur(12.0)], vec![saturate.clone(), Filter::Blur(20.0)]] {
			let scene = |chain: &[Filter]| {
				let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
				for i in 0..24_u8 {
					let hue = |k: u8| f32::from(i.wrapping_mul(k) % 11) / 10.0;
					let color = Rgba::new(hue(3), hue(5), hue(7), 1.0);
					let bar = Rect::new(f32::from(i) * 10.0, 0.0, 10.0, 160.0);
					scene.fill(bar, Radii::ZERO, &Paint::Solid(color));
				}
				for &pane in panes {
					let mut layer = Layer::new(pane);
					layer.backdrop = chain.to_vec();
					layer.backdrop_shape = Some((pane, Radii::all(9.0)));
					scene.push_layer(layer);
					scene.pop_layer();
				}
				scene
			};
			let full: Vec<_> = chain.iter().cloned().chain([barely.clone()]).collect();
			let (kept, kept_bytes) = draw(&scene(&chain));
			let (reference, full_bytes) = draw(&scene(&full));
			let (unfiltered, _) = draw(&scene(&[]));
			assert!(max_diff(&unfiltered, &reference, 0, 240, 0, 160) > 40, "{name}: nothing blurred");
			let diff = max_diff(&kept, &reference, 0, 240, 0, 160);
			assert!(diff <= 1, "{name}, {} filters: differ by {diff}", chain.len());
			assert!(
				0 < kept_bytes && kept_bytes < full_bytes,
				"{name}, {} filters: keeps {kept_bytes} of {full_bytes} bytes",
				chain.len()
			);
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn backdrop_over_a_changed_clear_color_matches_a_fresh_render() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	// The pane blurs the bare clear color, a block aside; the scene stays the
	// same while the clear color keeps its red and alpha but turns blue.
	let pane = Rect::new(10.0, 10.0, 40.0, 40.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(20.0, 20.0, 10.0, 10.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	let mut glass = Layer::new(pane);
	glass.backdrop = vec![Filter::Blur(3.0)];
	glass.backdrop_shape = Some((pane, Radii::all(6.0)));
	scene.push_layer(glass);
	scene.fill(pane, Radii::all(6.0), &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 0.25)));
	scene.pop_layer();
	for clear in [Rgba::new(0.0, 1.0, 0.0, 1.0), Rgba::new(0.0, 0.0, 1.0, 1.0)] {
		let retained = renderer.render_to_image(&gpu, &scene, &mut Blocks, 200, 60, 1.0, clear);
		assert_eq!(retained, render(&scene, 200, 60, clear), "clear {clear:?}");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn changing_layer_shadows_after_texture_reuse_matches_fresh_renders() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	// Each equal-width pair changes the shadow direction without changing
	// its margin or any child primitive. The old raster must not survive
	// in the persistent frame just because its child's damage hash matches.
	// Width changes cross pool buckets, then return to previously used sizes.
	for (step, width) in [180.0, 180.0, 109.0, 109.0, 244.0, 244.0, 180.0, 180.0]
		.into_iter()
		.enumerate()
	{
		let pane = Rect::new(40.0, 40.0, width, 120.0);
		let mut layer = Layer::new(pane);
		layer.filters = vec![Filter::DropShadow {
			offset: Vec2::new(if step % 2 == 0 { 12.0 } else { -12.0 }, 0.0),
			sigma:  3.0,
			color:  Rgba::BLACK,
		}];
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer);
		scene.fill(pane, Radii::all(12.0), &Paint::Solid(RED));
		scene.shadow(pane, Radii::all(12.0), &Shadow {
			offset: Vec2::new(0.0, 1.0),
			blur:   0.0,
			spread: 1.0,
			color:  Rgba::WHITE,
			inset:  true,
		});
		scene.pop_layer();
		let expected =
			Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut Blocks, 384, 224, 1.0, Rgba::WHITE);
		for repeat in 0..2 {
			let actual =
				renderer.render_to_image(&gpu, &scene, &mut Blocks, 384, 224, 1.0, Rgba::WHITE);
			let difference = max_diff_in(&actual, &expected, Rect::new(0.0, 0.0, 384.0, 224.0));
			assert_eq!(difference, 0, "step {step}, repeat {repeat}: stale shadow or raster extent");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn partial_redraw_of_moving_content_matches_full_renders() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	for x in [66.0, 89.5, 113.0] {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 300.0, 200.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		// A translucent layer overlapping the mover: partial redraw must blend
		// it exactly once over fresh pixels.
		let mut veil = Layer::new(Rect::new(100.0, 50.0, 150.0, 100.0));
		veil.opacity = 0.5;
		scene.push_layer(veil);
		scene.fill(Rect::new(100.0, 50.0, 150.0, 100.0), Radii::all(8.0), &Paint::Solid(RED));
		scene.pop_layer();
		scene.fill(Rect::new(x, 80.0, 30.0, 30.0), Radii::all(15.0), &Paint::Solid(Rgba::BLACK));
		let draw = |r: &mut Renderer| {
			r.render_to_image(&gpu, &scene, &mut Blocks, 300, 200, 1.0, Rgba::WHITE)
		};
		assert_eq!(draw(&mut renderer), draw(&mut Renderer::new(&gpu)), "x {x}");
	}
}

/// How the layers of [`scrolled_scene`] group what they hold.
#[derive(Clone, Copy, PartialEq)]
enum Groups {
	/// Each fades draws that overlap, as one: it needs a raster of its own.
	Rastered,
	/// Each only moves and clips its draws, or fades a single one: the
	/// renderer draws them straight into the layer around it.
	Folded,
}

/// A scrolled pane (a layer) holding two identical cards (layers, each with
/// a nested layer) and text, its content moved up by `scroll` px.
fn scrolled_scene(scroll: f32, groups: Groups) -> Scene {
	let rastered = groups == Groups::Rastered;
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 220.0, 160.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let area = Rect::new(10.0, 10.0, 200.0, 140.0);
	let mut pane = Layer::new(area);
	if rastered {
		pane.opacity = 0.9;
	}
	scene.push_layer(pane);
	if rastered {
		// Under the cards.
		scene.fill(area, Radii::ZERO, &Paint::Solid(Rgba::new(0.0, 0.0, 1.0, 1.0)));
	}
	for top in [20.0, 80.0] {
		let y = top - scroll;
		let mut card = Layer::new(Rect::new(20.0, y, 120.0, 50.0));
		card.clip = Some((Rect::new(20.0, y, 120.0, 50.0), Radii::all(10.0)));
		if rastered {
			card.opacity = 0.9;
		}
		scene.push_layer(card);
		scene.fill(Rect::new(20.0, y, 120.0, 50.0), Radii::all(10.0), &Paint::Solid(RED));
		let mut badge = Layer::new(Rect::new(30.0, y + 10.0, 30.0, 30.0));
		badge.opacity = 0.5;
		scene.push_layer(badge);
		scene.fill(
			Rect::new(30.0, y + 10.0, 30.0, 30.0),
			Radii::all(15.0),
			&Paint::Solid(Rgba::BLACK),
		);
		if rastered {
			// Over the first draw.
			scene.fill(Rect::new(38.0, y + 18.0, 14.0, 14.0), Radii::all(7.0), &Paint::Solid(RED));
		}
		scene.pop_layer();
		let glyphs: Vec<GlyphInstance> = (0..5)
			.map(|i| GlyphInstance { key: GlyphKey(i), x: 70.0 + i as f32 * 6.0, y: y + 30.0 })
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::WHITE));
		scene.pop_layer();
	}
	scene.pop_layer();
	scene
}

#[test]
fn scrolled_layers_reuse_their_rasters_and_match_fresh_renders() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	// (scroll, passes): the pane is redrawn whenever its content moves; the
	// cards keep their rasters across whole-pixel moves (the twin card
	// shares its raster even in the first frame, and the badge's, nested in
	// it, is drawn once), also after a frame that reused the pane's raster
	// without visiting them, and are rasterized again when a fractional
	// move puts them on another texel phase.
	let steps = [(0.0, 4), (7.0, 2), (7.0, 0), (19.0, 2), (19.5, 4), (31.5, 2)];
	let draw = |r: &mut Renderer, scene: &Scene| {
		r.render_to_image(&gpu, scene, &mut Blocks, 220, 160, 1.0, Rgba::WHITE)
	};
	for (scroll, passes) in steps {
		let scene = scrolled_scene(scroll, Groups::Rastered);
		let img = draw(&mut renderer, &scene);
		// A kept raster was drawn where its card stood then: edge coverage
		// rounds by position on software rasterizers (llvmpipe), a level
		// off a fresh render's at most.
		let fresh = draw(&mut Renderer::new(&gpu), &scene);
		let off = max_diff_in(&img, &fresh, Rect::new(0.0, 0.0, 220.0, 160.0));
		assert!(off <= 1, "scroll {scroll}: {off} levels off a fresh render");
		assert_eq!(renderer.frame_timings().passes, passes, "scroll {scroll}");
	}
	// Seven px and a 64th on: the cards' rasters are within a phase step
	// (a 16th of a texel) of where they belong and stay; only the pane is
	// redrawn, with the cards a 64th of a px off a fresh render's.
	let scene = scrolled_scene(38.515_625, Groups::Rastered);
	let img = draw(&mut renderer, &scene);
	assert_eq!(renderer.frame_timings().passes, 2, "a phase step apart");
	let fresh = draw(&mut Renderer::new(&gpu), &scene);
	let off = max_diff_in(&img, &fresh, Rect::new(0.0, 0.0, 220.0, 160.0));
	assert!(off <= 32, "edges {off} levels off a fresh render");
}

#[test]
fn scrolled_layers_drawn_into_their_parent_match_fresh_renders() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	// (scroll, passes): no layer has a raster, so the frame's own pass
	// redraws what moved, and nothing runs when nothing did.
	let steps = [(0.0, 1), (7.0, 1), (7.0, 0), (19.5, 1)];
	for (scroll, passes) in steps {
		let scene = scrolled_scene(scroll, Groups::Folded);
		let draw = |r: &mut Renderer| {
			r.render_to_image(&gpu, &scene, &mut Blocks, 220, 160, 1.0, Rgba::WHITE)
		};
		assert_eq!(draw(&mut renderer), draw(&mut Renderer::new(&gpu)), "scroll {scroll}");
		assert_eq!(renderer.frame_timings().passes, passes, "scroll {scroll}");
	}
}

/// A list scrolled by `scroll` px that holds only the rows that show (a
/// layer whose bounds follow the scroll while its transform moves them back
/// in place): more draws than a layer makes without a raster of its own,
/// and other content at every scroll. `offset` is the layer's raster
/// translation ([`Layer::raster_offset`]).
fn list_scene(scroll: f32, offset: Option<Vec2>) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 220.0, 160.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut list = Layer::new(Rect::new(10.0, 10.0 + scroll, 200.0, 140.0));
	list.transform = Mat4::from_translation(Vec3::new(0.0, -scroll, 0.0));
	list.raster_offset = offset;
	scene.push_layer(list);
	let first = (scroll / 20.0).floor() as i32;
	for row in first..first + 8 {
		let y = 10.0 + row as f32 * 20.0;
		let shade = 0.2 + 0.15 * row.rem_euclid(5) as f32;
		let card = Rect::new(10.0, y, 200.0, 18.0);
		scene.fill(card, Radii::all(4.0), &Paint::Solid(Rgba::new(shade, 0.3, 0.6, 1.0)));
		let glyphs: Vec<GlyphInstance> = (0..5)
			.map(|i| GlyphInstance { key: GlyphKey(i), x: 20.0 + i as f32 * 6.0, y: y + 13.0 })
			.collect();
		scene.glyphs(&glyphs, &Paint::Solid(Rgba::WHITE));
	}
	scene.pop_layer();
	scene
}

#[test]
fn layers_drawn_anew_plan_after_plan_draw_into_their_parent_until_they_rest() {
	let gpu = Gpu::new().expect("Metal device");
	// (scroll, passes): the list gets a raster when first drawn; scrolled
	// again and again it is drawn straight into the frame, a pass fewer;
	// at rest it gets a raster again, which a frame that changes nothing
	// keeps; and a single scroll is drawn into a new raster, as a layer
	// that changes now and then always was, the next one into the frame.
	let steps = [(0.0, 2), (7.0, 1), (19.5, 1), (19.5, 2), (19.5, 0), (31.25, 2), (40.0, 1)];
	// At a whole and at a fractional device scale: the list's edges and
	// rows lie where its raster puts them either way.
	for scale in [1.0, 2.625] {
		let (w, h) = ((220.0 * scale) as u32, (160.0 * scale) as u32);
		let mut renderer = Renderer::new(&gpu);
		for (scroll, passes) in steps {
			let scene = list_scene(scroll, None);
			let draw = |r: &mut Renderer| {
				r.render_to_image(&gpu, &scene, &mut Blocks, w, h, scale, Rgba::WHITE)
			};
			let (img, fresh) = (draw(&mut renderer), draw(&mut Renderer::new(&gpu)));
			let off = max_diff_in(&img, &fresh, Rect::new(0.0, 0.0, w as f32, h as f32));
			assert!(off <= 1, "scale {scale}, scroll {scroll}: {off} levels off a fresh render");
			assert_eq!(renderer.frame_timings().passes, passes, "scale {scale}, scroll {scroll}");
		}
	}
}

#[test]
fn layers_off_their_parents_texels_keep_their_rasters() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	// (scroll, passes): rastered half a texel off the frame's grid, the list
	// is resampled as it composites, which its content drawn in place would
	// not be: it keeps a raster however often it changes. Scrolled half a
	// px, the same raster translation puts its texels on the frame's.
	let steps = [(0.0, 2), (7.0, 2), (19.0, 2), (30.5, 1)];
	for (scroll, passes) in steps {
		let scene = list_scene(scroll, Some(Vec2::new(0.0, 0.5)));
		let draw = |r: &mut Renderer| {
			r.render_to_image(&gpu, &scene, &mut Blocks, 220, 160, 1.0, Rgba::WHITE)
		};
		let (img, fresh) = (draw(&mut renderer), draw(&mut Renderer::new(&gpu)));
		let off = max_diff_in(&img, &fresh, Rect::new(0.0, 0.0, 220.0, 160.0));
		assert!(off <= 1, "scroll {scroll}: {off} levels off a fresh render");
		assert_eq!(renderer.frame_timings().passes, passes, "scroll {scroll}");
	}
}

/// A tall layer whose content lies `far` px down its own space (a long
/// thread recorded as one fragment, shown at its end), moved into view by its
/// transform: an icon with holes, a rounded border, a stroke and patterned
/// glyphs painted with a gradient in the layer's space, and a clipped
/// half-transparent nested layer filled with one relative to its rect.
fn far_scene(far: f32) -> Scene {
	let gradient = |start: Vec2, end: Vec2| {
		Paint::Gradient(Gradient::new(GradientGeometry::Linear { start, end }, [
			Stop { offset: 0.0, color: RED },
			Stop { offset: 1.0, color: Rgba::new(0.0, 0.0, 1.0, 1.0) },
		]))
	};
	let across = gradient(Vec2::new(0.0, far), Vec2::new(64.0, far + 64.0));
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, far, 64.0, 64.0));
	layer.transform = Mat4::from_translation(Vec3::new(0.0, -far, 0.0));
	layer.raster_scale = Some(3.0);
	layer.raster_offset = Some(Vec2::splat(0.0));
	scene.push_layer(layer);
	let mut icon = PathBuilder::new();
	icon.push_rect(4.0, 4.0, 18.0, 22.0, 0.0, 0.0);
	icon.push_rect(8.5, 8.5, 9.0, 13.0, 0.0, 0.0);
	icon.push_circle(13.0, 15.0, 2.75);
	let icon = icon.finish().unwrap();
	let at = stencil_math::Affine2::from_translation(stencil_math::Vec2::new(0.0, far));
	scene.fill_path(&icon, FillRule::EvenOdd, at, &Paint::Solid(Rgba::BLACK));
	scene.border(
		Rect::new(28.5, far + 4.5, 30.0, 20.0),
		Radii::all(7.0),
		stencil_math::Insets::splat(1.5),
		[Rgba::BLACK; 4],
		[stencil_gfx::LineStyle::Solid; 4],
	);
	let line = [
		stencil_gfx::Vec2::new(4.0, far + 34.0),
		stencil_gfx::Vec2::new(30.0, far + 40.5),
		stencil_gfx::Vec2::new(58.0, far + 31.0),
	];
	scene.stroke(&line, 2.5, &across, None, true);
	let glyphs: Vec<GlyphInstance> = (0..8)
		.map(|i| GlyphInstance { key: GlyphKey(i), x: 4.0 + i as f32 * 7.0, y: far + 52.0 })
		.collect();
	scene.glyphs(&glyphs, &across);
	let mut badge = Layer::new(Rect::new(40.0, far + 40.0, 20.0, 20.0));
	badge.opacity = 0.5;
	scene.push_layer(badge);
	scene.push_clip(Rect::new(40.0, far + 40.0, 20.0, 20.0), Radii::all(10.0));
	let rect = Rect::new(36.0, far + 36.0, 28.0, 28.0);
	scene.fill(rect, Radii::ZERO, &gradient(Vec2::ZERO, Vec2::new(28.0, 28.0)));
	scene.pop_clip();
	scene.pop_layer();
	scene.pop_layer();
	scene
}

#[cfg_attr(not(target_os = "macos"), test)]
fn content_far_down_a_layer_draws_like_content_at_its_top() {
	let gpu = test_gpu::device().expect("Metal device");
	let frame = |far: f32| {
		let mut renderer = Renderer::new(&gpu);
		let scene = far_scene(far);
		renderer.render_to_image(&gpu, &scene, &mut Patterns(0), 192, 192, 3.0, Rgba::WHITE)
	};
	let near = frame(0.0);
	let whole = Rect::new(0.0, 0.0, 192.0, 192.0);
	for far in [4_097.0, 131_075.0, 460_000.0, 1_048_579.0, 4_000_003.0] {
		let diff = max_diff_in(&frame(far), &near, whole);
		assert!(diff <= 1, "{far} px down differs by {diff}");
	}
}

/// A renderer drawing with `antialias` and `msaa` samples.
fn renderer_with(gpu: &Gpu, antialias: bool, msaa: u32) -> Renderer {
	let mut renderer = Renderer::new(gpu);
	renderer.set_options(gpu, &RenderOptions { antialias, msaa, ..RenderOptions::default() });
	renderer
}

/// A red disc of radius 20 centered in a 60 px square on white.
fn disc() -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(10.3, 10.3, 40.0, 40.0), Radii::all(20.0), &Paint::Solid(RED));
	scene
}

/// The green channel of every pixel strictly between white and red.
fn partial_greens(img: &Image) -> Vec<u8> {
	(0..img.height)
		.flat_map(|y| (0..img.width).map(move |x| (x, y)))
		.map(|(x, y)| img.pixel(x, y).0[1])
		.filter(|&g| g != 0 && g != 255)
		.collect()
}

#[cfg_attr(not(target_os = "macos"), test)]
fn msaa_smooths_hard_edges_with_its_samples() {
	let gpu = test_gpu::device().expect("Metal device");
	let hard = renderer_with(&gpu, false, 1).render_to_image(
		&gpu,
		&disc(),
		&mut Blocks,
		60,
		60,
		1.0,
		Rgba::WHITE,
	);
	assert!(partial_greens(&hard).is_empty(), "anti-aliasing off draws hard edges");
	let mut renderer = renderer_with(&gpu, false, 4);
	assert_eq!(renderer.samples(), 4, "every backend offers 4x MSAA");
	let img = renderer.render_to_image(&gpu, &disc(), &mut Blocks, 60, 60, 1.0, Rgba::WHITE);
	let greens = partial_greens(&img);
	assert!(greens.len() > 40, "the rim is smoothed: {} partial pixels", greens.len());
	// 4 samples: coverage in quarters (up to rounding).
	for g in greens {
		let quarters = f32::from(g) / 255.0 * 4.0;
		assert!((quarters - quarters.round()).abs() < 0.05, "coverage {g} is not a sample count");
	}
	assert_eq!(img.pixel(30, 30), Rgba8([255, 0, 0, 255]));
	assert_eq!(img.pixel(2, 2), Rgba8([255, 255, 255, 255]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn msaa_with_anti_aliasing_matches_single_sample_edges() {
	let gpu = test_gpu::device().expect("Metal device");
	let one = renderer_with(&gpu, true, 1).render_to_image(
		&gpu,
		&disc(),
		&mut Blocks,
		60,
		60,
		1.0,
		Rgba::WHITE,
	);
	let four = renderer_with(&gpu, true, 4).render_to_image(
		&gpu,
		&disc(),
		&mut Blocks,
		60,
		60,
		1.0,
		Rgba::WHITE,
	);
	let worst = max_diff_in(&one, &four, Rect::new(0.0, 0.0, 60.0, 60.0));
	assert!(worst <= 24, "per-sample ramps keep a one-pixel edge: max difference {worst}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn css_blend_modes_composite_against_all_backdrop_alphas() {
	use BlendMode as B;
	// Straight RGB values of B(Cb, Cs) for rgb(25%,50%,75%) behind
	// rgb(75%,25%,0%). Plus-lighter adds the premultiplied terms directly.
	let modes = [
		(B::Normal, [0.75, 0.25, 0.0]),
		(B::Multiply, [0.1875, 0.125, 0.0]),
		(B::Screen, [0.8125, 0.625, 0.75]),
		(B::Overlay, [0.375, 0.25, 0.5]),
		(B::Darken, [0.25, 0.25, 0.0]),
		(B::Lighten, [0.75, 0.5, 0.75]),
		(B::ColorDodge, [1.0, 2.0 / 3.0, 0.75]),
		(B::ColorBurn, [0.0, 0.0, 0.0]),
		(B::HardLight, [0.625, 0.25, 0.0]),
		(B::SoftLight, [0.375, 0.375, 0.5625]),
		(B::Difference, [0.5, 0.25, 0.75]),
		(B::Exclusion, [0.625, 0.5, 0.75]),
		(B::Hue, [0.7041667, 0.3708333, 0.2041667]),
		(B::Saturation, [0.14875, 0.52375, 0.89875]),
		(B::Color, [0.83, 0.33, 0.08]),
		(B::Luminosity, [0.17, 0.42, 0.67]),
		(B::Plus, [0.0; 3]),
	];
	let rgb = [0.75_f32, 0.25, 0.0];
	let bg = [0.25_f32, 0.5, 0.75];
	let cases = [(1.0_f32, 1.0_f32), (0.6, 0.4), (0.6, 0.0), (0.0, 0.4)];
	let size = [cases.len() as u32 * 12, modes.len() as u32 * 12];
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	for (row, &(mode, _)) in modes.iter().enumerate() {
		let area = Rect::new(0.0, row as f32 * 12.0, size[0] as f32, 12.0);
		let cell = |i| Rect::new(i as f32 * 12.0, area.y, 12.0, 12.0);
		for (i, &(_, ad)) in cases.iter().enumerate() {
			scene.fill(cell(i), Radii::ZERO, &Paint::Solid(Rgba::new(bg[0], bg[1], bg[2], ad)));
		}
		let mut layer = Layer::new(area);
		layer.blend = mode;
		scene.push_layer(layer);
		for (i, &(a, _)) in cases.iter().enumerate() {
			scene.fill(cell(i), Radii::ZERO, &Paint::Solid(Rgba::new(rgb[0], rgb[1], rgb[2], a)));
		}
		scene.pop_layer();
	}
	let image = render(&scene, size[0], size[1], Rgba::TRANSPARENT);
	for (row, &(mode, blend)) in modes.iter().enumerate() {
		for (i, &(a, ad)) in cases.iter().enumerate() {
			let alpha = if mode == B::Plus {
				(a + ad).min(1.0)
			} else {
				a + ad * (1.0 - a)
			};
			let expected: [u8; 4] = std::array::from_fn(|c| {
				let value = if c == 3 {
					alpha
				} else if mode == B::Plus {
					(rgb[c] * a + bg[c] * ad).min(1.0) / alpha
				} else {
					(rgb[c] * a * (1.0 - ad) + bg[c] * ad * (1.0 - a) + blend[c] * a * ad) / alpha
				};
				(value * 255.0).round() as u8
			});
			let actual = image.pixel(i as u32 * 12 + 6, row as u32 * 12 + 6).0;
			assert!(
				actual
					.into_iter()
					.zip(expected)
					.all(|(a, b)| a.abs_diff(b) <= 3),
				"{mode:?} at (source, backdrop) alpha ({a}, {ad}): {actual:?} != {expected:?}",
			);
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn a_nested_backdrop_filter_sees_the_blended_surface() {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let bounds = Rect::new(0.0, 0.0, 40.0, 20.0);
	let mut group = Layer::new(bounds);
	group.transform = Mat4::from_translation(Vec3::new(8.0, 6.0, 0.0));
	scene.push_layer(group);
	scene.fill(
		Rect::new(4.0, 0.0, 12.0, 20.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(0.0, 1.0, 0.0, 1.0)),
	);
	let bounds = Rect::new(5.0, 0.0, 30.0, 20.0);
	let mut multiply = Layer::new(bounds);
	multiply.blend = BlendMode::Multiply;
	scene.push_layer(multiply);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::new(0.0, 0.0, 1.0, 1.0)));
	scene.pop_layer();

	let bounds = Rect::new(16.0, 4.0, 16.0, 14.0);
	let mut glass = Layer::new(bounds);
	glass.backdrop_shape = Some((bounds, Radii::ZERO));
	glass.backdrop = vec![Filter::Brightness(0.5)];
	scene.push_layer(glass);
	scene.pop_layer();
	scene.pop_layer();
	let gpu = test_gpu::device().expect("GPU device");
	for samples in [1, 4] {
		let image = renderer_with(&gpu, true, samples).render_to_image(
			&gpu,
			&scene,
			&mut Blocks,
			60,
			32,
			1.0,
			RED,
		);
		assert_eq!(image.pixel(20, 16).0, [0, 0, 0, 255], "multiplies the group's green");
		assert_eq!(image.pixel(30, 8).0, [0, 0, 255, 255], "does not multiply the page's red");
		let [r, g, b, a] = image.pixel(30, 16).0;
		assert!(r == 0 && g == 0 && b.abs_diff(128) <= 2 && a == 255, "filtered blue: {:?}", [
			r, g, b, a
		]);
	}
}

#[test]
fn a_retained_fragment_updates_the_backdrop_under_a_blend() {
	let gpu = Gpu::new().expect("GPU device");
	let mut renderer = renderer_with(&gpu, true, 4);
	let paint = Rect::new(70.0, 8.0, 48.0, 32.0);
	let id = FragmentId::next();
	for (version, color, expected) in [(1, RED, [0, 0, 0, 255]), (2, Rgba::WHITE, [0, 0, 255, 255])]
	{
		let mut source = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		source.fill(
			Rect::from_origin_size(Vec2::ZERO, paint.size()),
			Radii::ZERO,
			&Paint::Solid(color),
		);
		let fragment =
			Arc::new(Fragment { id, version, size: paint.size(), origin: Vec2::ZERO, scene: source });
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fragment(paint, &fragment);
		let mut layer = Layer::new(Rect::new(32.0, 0.0, 120.0, 48.0));
		layer.blend = BlendMode::Multiply;
		let bounds = layer.bounds;
		scene.push_layer(layer);
		scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::new(0.0, 0.0, 1.0, 1.0)));
		scene.pop_layer();

		let image =
			renderer.render_to_image(&gpu, &scene, &mut Blocks, 320, 96, 1.0, Rgba::TRANSPARENT);
		if version != 1 {
			assert!(!renderer.frame_timings().full_redraw, "the fragment change stays local");
		}
		assert_eq!(image.pixel(104, 24).0, expected);
		assert_eq!(image.pixel(55, 24).0, [0, 0, 255, 255]);
		assert_eq!(image.pixel(173, 24).0, [0; 4]);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn msaa_partial_redraws_and_backdrops_match_full_msaa_renders() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = renderer_with(&gpu, true, 4);
	for step in [0, 1, 4] {
		let x = 10.0 + step as f32 * 23.5;
		let mut scene = glass_scene(RED, 120.0 + step as f32 * 7.0);
		let mut veil = Layer::new(Rect::new(100.0, 10.0, 80.0, 40.0));
		veil.opacity = 0.5;
		scene.push_layer(veil);
		scene.fill(Rect::new(100.0, 10.0, 80.0, 40.0), Radii::all(8.0), &Paint::Solid(RED));
		scene.pop_layer();
		scene.fill(Rect::new(x, 30.0, 20.0, 20.0), Radii::all(10.0), &Paint::Solid(Rgba::BLACK));
		let img = renderer.render_to_image(&gpu, &scene, &mut Blocks, 200, 60, 1.0, Rgba::WHITE);
		let full = renderer_with(&gpu, true, 4).render_to_image(
			&gpu,
			&scene,
			&mut Blocks,
			200,
			60,
			1.0,
			Rgba::WHITE,
		);
		assert_eq!(img, full, "step {step}");
	}
}

/// A striped, colorful page with frosted panes `panes` (indices into four
/// fixed spots, two of them close together and one at the page edge), inside
/// a transform-only layer when `through` (backdrops then read through it).
/// `tint` colors the block under the first spot.
fn frosted_scene(panes: &[usize], through: bool, tint: Rgba) -> Scene {
	const SPOTS: [Rect; 4] = [
		Rect::new(20.0, 20.0, 60.0, 40.0),
		Rect::new(84.0, 24.0, 50.0, 60.0),
		Rect::new(150.0, 70.0, 70.0, 45.0),
		Rect::new(0.0, 90.0, 40.0, 30.0),
	];
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 240.0, 120.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	if through {
		let mut camera = Layer::new(Rect::new(-20.0, -20.0, 280.0, 160.0));
		camera.transform = Mat4::from_translation(Vec3::new(3.0, -2.0, 0.0));
		scene.push_layer(camera);
	}
	bars(&mut scene, Rect::new(0.0, 0.0, 240.0, 120.0), 9.0, 3.0);
	let colors =
		[tint, Rgba::from_u32(0x2fbf71), Rgba::from_u32(0x3b6cff), Rgba::from_u32(0xffb020)];
	for (spot, color) in SPOTS.iter().zip(colors) {
		scene.fill(spot.translate(10.0, 8.0).intersect(spot), Radii::all(4.0), &Paint::Solid(color));
	}
	for &i in panes {
		let pane = SPOTS[i];
		let mut glass = Layer::new(pane);
		glass.backdrop = vec![Filter::Blur(9.0), Filter::Saturate(1.6)];
		glass.backdrop_shape = Some((pane, Radii::all(8.0)));
		scene.push_layer(glass);
		scene.fill(pane, Radii::all(8.0), &Paint::Solid(Rgba::new(1.0, 1.0, 1.0, 0.2)));
		scene.pop_layer();
	}
	if through {
		scene.pop_layer();
	}
	scene
}

/// Largest channel difference between two images over `r` (device px).
fn max_diff_in(a: &Image, b: &Image, r: Rect) -> u8 {
	let mut worst = 0;
	for y in r.y as u32..r.bottom() as u32 {
		for x in r.x as u32..r.right() as u32 {
			let (p, q) = (a.pixel(x, y), b.pixel(x, y));
			for (p, q) in p.0.into_iter().zip(q.0) {
				worst = worst.max(p.abs_diff(q));
			}
		}
	}
	worst
}

#[test]
fn batched_backdrops_match_each_backdrop_rendered_alone() {
	let gpu = Gpu::new().expect("Metal device");
	let (w, h, scale) = (480, 240, 2.0);
	let frame = |scene: &Scene| {
		let mut renderer = Renderer::new(&gpu);
		let img = renderer.render_to_image(&gpu, scene, &mut Blocks, w, h, scale, Rgba::WHITE);
		(img, renderer.frame_timings())
	};
	let red = Rgba::new(1.0, 0.0, 0.0, 1.0);
	for through in [false, true] {
		let (all, timings) = frame(&frosted_scene(&[0, 1, 2, 3], through, red));
		assert_eq!(timings.backdrops, 4, "through {through}");
		let base = frame(&frosted_scene(&[], through, red)).1.passes;
		for i in 0..4 {
			let (alone, alone_timings) = frame(&frosted_scene(&[i], through, red));
			// Each pane adds its own raster, but the four share the filtering.
			let (one, four) = (alone_timings.passes - base, timings.passes - base);
			assert!(four < 2 * one, "through {through}: {four} passes for four panes, {one} for one");
			// Compare the pane (and a pixel around it) in device px.
			let spot = [
				Rect::new(20.0, 20.0, 60.0, 40.0),
				Rect::new(84.0, 24.0, 50.0, 60.0),
				Rect::new(150.0, 70.0, 70.0, 45.0),
				Rect::new(0.0, 90.0, 40.0, 30.0),
			][i];
			let shift = if through {
				Vec2::new(3.0, -2.0)
			} else {
				Vec2::ZERO
			};
			let r = spot.translate(shift.x, shift.y).outset(1.0);
			let r = Rect::from_origin_size(r.origin() * scale, r.size() * scale)
				.intersect(&Rect::new(0.0, 0.0, w as f32, h as f32));
			let d = max_diff_in(&all, &alone, r);
			assert!(d <= 1, "through {through}, pane {i}: batched differs by {d}");
		}
	}
}

#[test]
fn backdrop_only_panes_do_not_rasterize_a_transparent_foreground() {
	let gpu = Gpu::new().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let mut reference = Renderer::new(&gpu);
	let frame = |r: &mut Renderer, scene: &Scene| {
		r.render_to_image(&gpu, scene, &mut Blocks, 250, 160, 1.0, Rgba::TRANSPARENT)
	};
	for (color, ink, passes, backdrops) in [
		(Rgba::WHITE, Rgba::TRANSPARENT, 3, 19),
		(Rgba::WHITE, RED, 2, 0),
		(Rgba::WHITE, Rgba::TRANSPARENT, 1, 0),
		(Rgba::WHITE, Rgba::TRANSPARENT, 0, 0),
		(RED, Rgba::TRANSPARENT, 3, 19),
	] {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 250.0, 160.0), Radii::ZERO, &Paint::Solid(color));
		let mut expected = scene.clone();
		for i in 0..19 {
			let (x, y) = ((i % 5) as f32 * 50.0, (i / 5) as f32 * 40.0);
			// Different widths prevent the foreground rasters from sharing
			// a cache entry solely because their content moved.
			let rect = Rect::new(x + 5.0, y + 5.0, 20.0 + i as f32, 24.0);
			let mut pane = Layer::new(rect);
			pane.backdrop = vec![Filter::Brightness(0.0)];
			pane.backdrop_shape = Some((rect, Radii::ZERO));
			let foreground = if i == 0 { ink } else { Rgba::TRANSPARENT };
			scene.push_layer(pane);
			scene.fill(rect, Radii::ZERO, &Paint::Solid(foreground));
			scene.pop_layer();
			let shown = if foreground == Rgba::TRANSPARENT {
				Rgba::BLACK
			} else {
				foreground
			};
			expected.fill(rect, Radii::ZERO, &Paint::Solid(shown));
		}
		assert_eq!(frame(&mut renderer, &scene), frame(&mut reference, &expected));
		let timings = renderer.frame_timings();
		assert_eq!(timings.backdrops, backdrops);
		// A new backdrop batch needs one extraction/filter pass between two
		// root passes. A foreground change redraws only its old or new ink.
		assert_eq!(timings.passes, passes);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn blank_layers_can_still_erase_or_generate_pixels() {
	let rect = Rect::new(4.0, 4.0, 8.0, 8.0);
	let mut layer = Layer::new(rect);
	layer.blend = BlendMode::DestinationIn;
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.push_layer(layer);
	scene.pop_layer();
	let erased = render(&scene, 16, 16, Rgba::WHITE);
	assert_eq!(erased.pixel(8, 8), Rgba8([0; 4]));
	assert_eq!(erased.pixel(0, 0), Rgba8([255; 4]));

	let mut layer = Layer::new(rect);
	layer.filters = vec![Filter::ColorMatrix([[0.0, 0.0, 0.0, 0.0, 1.0], [0.0; 5], [0.0; 5], [
		0.0, 0.0, 0.0, 0.0, 1.0,
	]])];
	scene.clear(stencil_color::Rgba8::TRANSPARENT);
	scene.push_layer(layer);
	scene.pop_layer();
	let tinted = render(&scene, 16, 16, Rgba::WHITE);
	assert_eq!(tinted.pixel(8, 8), Rgba8([255, 0, 0, 255]));
	assert_eq!(tinted.pixel(0, 0), Rgba8([255; 4]));
}

#[test]
fn a_change_under_one_backdrop_recomputes_only_that_backdrop() {
	let gpu = Gpu::new().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let (red, blue) = (Rgba::new(1.0, 0.0, 0.0, 1.0), Rgba::new(0.0, 0.0, 1.0, 1.0));
	for through in [false, true] {
		let mut frame = |scene: &Scene| {
			let img = renderer.render_to_image(&gpu, scene, &mut Blocks, 480, 240, 2.0, Rgba::WHITE);
			(img, renderer.frame_timings())
		};
		let fresh = |scene: &Scene| {
			Renderer::new(&gpu).render_to_image(&gpu, scene, &mut Blocks, 480, 240, 2.0, Rgba::WHITE)
		};
		let panes = [0, 1, 2];
		let first = frosted_scene(&panes, through, red);
		let (_, timings) = frame(&first);
		assert_eq!(timings.backdrops, 3, "through {through}: first frame computes every pane");
		let (_, timings) = frame(&first);
		assert_eq!(timings.backdrops, 0, "through {through}: unchanged frame reuses them");
		let recolored = frosted_scene(&panes, through, blue);
		let (img, timings) = frame(&recolored);
		assert_eq!(timings.backdrops, 1, "through {through}: only the pane over the change");
		assert_eq!(img, fresh(&recolored), "through {through}: matches a full render");
	}
}

/// A 2×2 image: red, green over blue, white.
fn quad_image(gpu: &Gpu, renderer: &mut Renderer) -> ImageId {
	let texels: [[u8; 4]; 4] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255; 4]];
	renderer.upload_image(gpu, &ImageData {
		width:  2,
		height: 2,
		format: ImageFormat::Rgba8Premul,
		bytes:  texels.concat(),
	})
}

fn magnified(image: ImageId, sampling: Sampling) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.image(Rect::new(0.0, 0.0, 20.0, 20.0), Radii::ZERO, image, 1.0, sampling);
	scene
}

#[cfg_attr(not(target_os = "macos"), test)]
fn nearest_sampling_magnifies_texels_into_exact_blocks() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let image = quad_image(&gpu, &mut renderer);
	let img = renderer.render_to_image(
		&gpu,
		&magnified(image, Sampling::Nearest),
		&mut Blocks,
		20,
		20,
		1.0,
		Rgba::BLACK,
	);
	let expected = |x: u32, y: u32| match (x < 10, y < 10) {
		(true, true) => Rgba8([255, 0, 0, 255]),
		(false, true) => Rgba8([0, 255, 0, 255]),
		(true, false) => Rgba8([0, 0, 255, 255]),
		(false, false) => Rgba8([255, 255, 255, 255]),
	};
	for y in 0..20 {
		for x in 0..20 {
			assert_eq!(img.pixel(x, y), expected(x, y), "({x}, {y})");
		}
	}
	// Linear filtering blends across the same texel boundary.
	let smooth = renderer.render_to_image(
		&gpu,
		&magnified(image, Sampling::Linear),
		&mut Blocks,
		20,
		20,
		1.0,
		Rgba::BLACK,
	);
	let Rgba8([r, g, _, _]) = smooth.pixel(9, 4);
	assert!(r < 255 && g > 0, "linear mixes red and green at the seam: {r} {g}");
	// Switching sampling repaints: the reused renderer matches a fresh one.
	let again = renderer.render_to_image(
		&gpu,
		&magnified(image, Sampling::Nearest),
		&mut Blocks,
		20,
		20,
		1.0,
		Rgba::BLACK,
	);
	assert_eq!(again, img);
}

/// A square opaque image whose columns are white where `white` says so.
fn striped(side: u32, white: fn(u32) -> bool) -> ImageData {
	let bytes = (0..side * side)
		.flat_map(|i| {
			let v = if white(i % side) { 255 } else { 0 };
			[v, v, v, 255]
		})
		.collect();
	ImageData { width: side, height: side, format: ImageFormat::Rgba8Premul, bytes }
}

#[cfg_attr(not(target_os = "macos"), test)]
fn mildly_minified_images_sample_the_original_level() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	// One-texel stripes are flat gray in the half-size level. Below 2x
	// minification they still show.
	let image = renderer.upload_mipmapped_image(&gpu, &striped(8, |x| x % 2 == 1));
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.image(Rect::new(0.0, 0.0, 5.0, 5.0), Radii::ZERO, image, 1.0, Sampling::HighQuality);
	let drawn = renderer.render_to_image(&gpu, &scene, &mut Blocks, 5, 5, 1.0, Rgba::BLACK);
	let row = [0, 1, 2, 3, 4].map(|x| drawn.pixel(x, 2).0[0]);
	let contrast = row.iter().max().unwrap() - row.iter().min().unwrap();
	assert!(contrast > 100, "{row:?}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn minified_images_keep_isolated_mips_and_flat_images_stay_editable() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let data = striped(12, |x| x % 4 == 0);
	let image = renderer.upload_mipmapped_image(&gpu, &data);
	let editable = renderer.upload_image(&gpu, &data);
	let green = renderer.upload_mipmapped_image(&gpu, &ImageData {
		width:  12,
		height: 12,
		format: ImageFormat::Rgba8Premul,
		bytes:  [0, 255, 0, 255].repeat(12 * 12),
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	for (x, id, sampling) in [
		(0.0, image, Sampling::HighQuality),
		(3.0, green, Sampling::HighQuality),
		(6.0, editable, Sampling::Nearest),
	] {
		scene.image(Rect::new(x, 0.0, 3.0, 3.0), Radii::ZERO, id, 1.0, sampling);
	}
	let draw = |renderer: &mut Renderer| {
		renderer.render_to_image(&gpu, &scene, &mut Blocks, 9, 3, 1.0, Rgba::BLACK)
	};
	let before = draw(&mut renderer);
	for x in 0..3 {
		assert!((62..=66).contains(&before.pixel(x, 1).0[0]));
		assert_eq!(before.pixel(x + 3, 1), Rgba8([0, 255, 0, 255]));
		assert_eq!(before.pixel(x + 6, 1), Rgba8([0, 0, 0, 255]));
	}
	renderer.update_image(
		&gpu,
		editable,
		ImageRegion { x: 0, y: 0, width: 4, height: 12 },
		&[255; 4 * 4 * 12],
		16,
	);
	let after = draw(&mut renderer);
	assert_eq!(after.pixel(0, 1), before.pixel(0, 1));
	assert_eq!(after.pixel(1, 1), before.pixel(1, 1));
	assert_eq!(after.pixel(6, 1), Rgba8([255; 4]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn aligned_quads_match_analytic_coverage_at_fractional_device_scale() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let id = quad_image(&gpu, &mut renderer);
	let rect = Rect::new(-4.0, 8.0, 40.0, 32.0);
	let surround = PathBuilder::from_rect(rect.outset(4.0)).unwrap();
	let mut draw = |path_clip| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		// The surrounding path covers every pixel of both draws, but needs
		// the general shader. The coincident square clip alone does not.
		if path_clip {
			scene.push_path_clip(&surround, FillRule::NonZero, stencil_math::Affine2::IDENTITY);
		}
		scene.push_clip(rect, Radii::ZERO);
		scene.fill(rect, Radii::ZERO, &Paint::Solid(RED.with_alpha(0.4)));
		scene.image(rect, Radii::ZERO, id, 0.7, Sampling::Linear);
		scene.pop_clip();
		if path_clip {
			scene.pop_clip();
		}
		renderer.render_to_image(&gpu, &scene, &mut Blocks, 64, 64, 1.25, Rgba::BLACK)
	};
	// The general shader's analytic coverage is exact only up to f32: at
	// scale 1.25 the centers half a device px inside an edge sit at logical
	// positions f32 cannot hold (8.4 on the top row), so a strict IEEE
	// rasterizer (lavapipe) covers them 1 - 5e-7. The image's 0.7 opacity
	// puts channels on 8-bit rounding boundaries, where that flips a level;
	// coverage the aligned path got wrong would cost far more.
	let (aligned, general) = (draw(false), draw(true));
	let diff = max_diff_in(&aligned, &general, Rect::new(0.0, 0.0, 64.0, 64.0));
	assert!(diff <= 1, "max channel difference {diff}");
}

/// Size of the images the update tests rewrite.
const IMG: [u32; 2] = [16, 12];

/// The texel every update test image starts with.
const RED8: [u8; 4] = [255, 0, 0, 255];

/// Texel `(x, y)` of an update, relative to its region: opaque, distinct
/// per position.
const fn texel(x: u32, y: u32) -> [u8; 4] {
	[(x * 20 + 10) as u8, (y * 30 + 5) as u8, 200, 255]
}

/// `region`'s texels as rows `stride` bytes apart, padded with bytes no
/// texel has.
fn rows(region: ImageRegion, stride: usize) -> Vec<u8> {
	let mut bytes = vec![0x7f; stride * region.height as usize];
	for y in 0..region.height {
		for x in 0..region.width {
			let at = y as usize * stride + x as usize * 4;
			bytes[at..at + 4].copy_from_slice(&texel(x, y));
		}
	}
	bytes
}

/// Writes `region`'s texels into `model`, an [`IMG`]-sized image.
fn patched(model: &mut [[u8; 4]], region: ImageRegion) {
	for y in region.y..region.y + region.height {
		for x in region.x..region.x + region.width {
			model[(y * IMG[0] + x) as usize] = texel(x - region.x, y - region.y);
		}
	}
}

/// Uploads `model`, an [`IMG`]-sized image.
fn upload(gpu: &Gpu, renderer: &mut Renderer, model: &[[u8; 4]]) -> ImageId {
	renderer.upload_image(gpu, &ImageData {
		width:  IMG[0],
		height: IMG[1],
		format: ImageFormat::Rgba8Premul,
		bytes:  model.concat(),
	})
}

/// `image` drawn texel for pixel over an [`IMG`]-sized frame, inside a
/// half-transparent layer (a cached raster) when `layered`.
fn one_to_one(image: ImageId, layered: bool) -> Scene {
	let rect = Rect::new(0.0, 0.0, IMG[0] as f32, IMG[1] as f32);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	if layered {
		let mut layer = Layer::new(rect);
		layer.opacity = 0.5;
		scene.push_layer(layer);
	}
	scene.image(rect, Radii::ZERO, image, 1.0, Sampling::Nearest);
	if layered {
		scene.pop_layer();
	}
	scene
}

/// Renders `scene` into an [`IMG`]-sized frame over black.
fn render_image(gpu: &Gpu, renderer: &mut Renderer, scene: &Scene) -> Image {
	renderer.render_to_image(gpu, scene, &mut Blocks, IMG[0], IMG[1], 1.0, Rgba::BLACK)
}

/// Asserts `img` shows `model` pixel for pixel.
fn assert_shows(img: &Image, model: &[[u8; 4]], what: &str) {
	for y in 0..img.height {
		for x in 0..img.width {
			let want = Rgba8(model[(y * img.width + x) as usize]);
			assert_eq!(img.pixel(x, y), want, "{what}: ({x}, {y})");
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn updating_an_image_region_redraws_exactly_its_texels() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let mut model = vec![RED8; (IMG[0] * IMG[1]) as usize];
	let image = upload(&gpu, &mut renderer, &model);
	let scene = one_to_one(image, false);
	assert_shows(&render_image(&gpu, &mut renderer, &scene), &model, "uploaded");
	// Rows padded past the region; the same scene draws the new texels.
	let region = ImageRegion { x: 3, y: 2, width: 5, height: 4 };
	let stride = (region.width as usize + 3) * 4;
	renderer.update_image(&gpu, image, region, &rows(region, stride), stride);
	patched(&mut model, region);
	assert_shows(&render_image(&gpu, &mut renderer, &scene), &model, "updated");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn an_updated_image_inside_a_cached_layer_matches_a_fresh_render() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let mut model = vec![RED8; (IMG[0] * IMG[1]) as usize];
	let image = upload(&gpu, &mut renderer, &model);
	let scene = one_to_one(image, true);
	render_image(&gpu, &mut renderer, &scene);
	let before = render_image(&gpu, &mut renderer, &scene);
	let region = ImageRegion { x: 0, y: 4, width: 9, height: 5 };
	let stride = region.width as usize * 4;
	renderer.update_image(&gpu, image, region, &rows(region, stride), stride);
	patched(&mut model, region);
	let after = render_image(&gpu, &mut renderer, &scene);
	assert_ne!(after, before, "the layer's raster is redrawn");
	let mut fresh = Renderer::new(&gpu);
	let image = upload(&gpu, &mut fresh, &model);
	assert_eq!(after, render_image(&gpu, &mut fresh, &one_to_one(image, true)));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn a_removed_image_inside_a_cached_layer_matches_a_fresh_render() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let model = vec![RED8; (IMG[0] * IMG[1]) as usize];
	let image = upload(&gpu, &mut renderer, &model);
	let scene = one_to_one(image, true);
	render_image(&gpu, &mut renderer, &scene);
	let before = render_image(&gpu, &mut renderer, &scene);
	renderer.remove_image(image);
	let after = render_image(&gpu, &mut renderer, &scene);
	assert_ne!(after, before, "the layer's raster is redrawn");
	// The same scene on a renderer that never had the image.
	let mut fresh = Renderer::new(&gpu);
	assert_eq!(after, render_image(&gpu, &mut fresh, &scene));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn image_updates_clip_to_the_image_and_the_rows_given() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	let mut model = vec![RED8; (IMG[0] * IMG[1]) as usize];
	let image = upload(&gpu, &mut renderer, &model);
	let scene = one_to_one(image, false);
	render_image(&gpu, &mut renderer, &scene);
	// Past the bottom-right corner: the 4 × 3 texels inside.
	let region = ImageRegion { x: 12, y: 9, width: 8, height: 8 };
	renderer.update_image(&gpu, image, region, &rows(region, 32), 32);
	patched(&mut model, ImageRegion { x: 12, y: 9, width: 4, height: 3 });
	// Pixels a byte short of a third row: the two full rows.
	let region = ImageRegion { x: 0, y: 0, width: 2, height: 5 };
	let mut pixels = rows(region, 8);
	pixels.truncate(3 * 8 - 1);
	renderer.update_image(&gpu, image, region, &pixels, 8);
	patched(&mut model, ImageRegion { height: 2, ..region });
	// Right of the image, and a stride shorter than a row: nothing.
	let region = ImageRegion { x: IMG[0], y: 0, width: 4, height: 4 };
	renderer.update_image(&gpu, image, region, &rows(region, 16), 16);
	let region = ImageRegion { x: 4, y: 4, width: 4, height: 2 };
	renderer.update_image(&gpu, image, region, &rows(region, 16), 8);
	assert_shows(&render_image(&gpu, &mut renderer, &scene), &model, "clipped");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn partial_redraw_keeps_transformed_composites_that_reach_into_the_damage() {
	let gpu = test_gpu::device().expect("Metal device");
	let mut renderer = Renderer::new(&gpu);
	for (step, blue) in [0.0, 1.0].into_iter().enumerate() {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 384.0, 128.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		// A rotated layer across the first tile edge (x = 128): its composite
		// reaches into the tile the change below damages.
		let card = Rect::new(96.0, 40.0, 48.0, 48.0);
		let mut layer = Layer::new(card);
		layer.transform = Mat4::from_translation(Vec3::new(120.0, 64.0, 0.0))
			* Mat4::from_rotation_z(0.5)
			* Mat4::from_translation(Vec3::new(-120.0, -64.0, 0.0));
		scene.push_layer(layer);
		scene.fill(card, Radii::all(6.0), &Paint::Solid(RED));
		scene.pop_layer();
		let swatch = Rgba::new(0.0, 0.0, blue, 1.0);
		scene.fill(Rect::new(200.0, 50.0, 20.0, 20.0), Radii::ZERO, &Paint::Solid(swatch));
		let img = renderer.render_to_image(&gpu, &scene, &mut Blocks, 384, 128, 1.0, Rgba::WHITE);
		assert_eq!(img, render(&scene, 384, 128, Rgba::WHITE), "step {step}");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn comp_homogeneous_scaled_matrix_matches_identity() {
	let make = |scale_w: f32| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 16.0, 16.0), Radii::ZERO, &Paint::Solid(RED));
		scene.fill(
			Rect::new(16.0, 0.0, 16.0, 16.0),
			Radii::ZERO,
			&Paint::Solid(Rgba::new(0.0, 0.0, 1.0, 1.0)),
		);
		let mut layer = Layer::new(Rect::new(0.0, 0.0, 32.0, 16.0));
		layer.transform = Mat4::IDENTITY * scale_w;
		layer.backdrop = vec![Filter::Brightness(1.0)];
		layer.backdrop_shape = Some((Rect::new(0.0, 0.0, 32.0, 16.0), Radii::ZERO));
		scene.push_layer(layer);
		scene.pop_layer();
		scene
	};
	assert_eq!(render(&make(2.0), 32, 16, Rgba::WHITE), render(&make(1.0), 32, 16, Rgba::WHITE));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn comp_fractional_square_clip_preserves_aa() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 32.0, 16.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut outer = Layer::new(Rect::new(0.0, 0.0, 32.0, 16.0));
	outer.clip = Some((Rect::new(10.25, 0.0, 20.0, 16.0), Radii::ZERO));
	scene.push_layer(outer);
	let mut inner = Layer::new(Rect::new(0.0, 0.0, 40.0, 16.0));
	inner.transform = Mat4::from_translation(Vec3::new(10.625, 0.0, 0.0))
		* Mat4::from_scale(Vec3::new(0.25, 1.0, 1.0));
	inner.backdrop = vec![Filter::Brightness(0.0)];
	inner.backdrop_shape = Some((Rect::new(0.0, 0.0, 40.0, 16.0), Radii::ZERO));
	scene.push_layer(inner);
	scene.pop_layer();
	scene.pop_layer();
	let img = render(&scene, 32, 16, Rgba::WHITE);
	// At pixel center x=10.5: shape coverage = 0.375, clip coverage = 0.75 =>
	// 0.28125. Over white, dark brightness(0) leaves RGB ~ 255 * (1 - 0.28125) =
	// 183 (not 159).
	let px = img.pixels[8 * 32 + 10].0;
	assert!((176..=190).contains(&px[0]), "expected ~183, got {px:?}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn comp_single_shape_set_tiny_radii_scaled_stays_elliptical() {
	let make = |as_shape_set: bool| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 32.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		let mut layer = Layer::new(Rect::new(0.0, 0.0, 1.0, 1.0));
		layer.transform = Mat4::from_scale(Vec3::new(4000.0, 4000.0, 1.0));
		let r = Radii {
			tl:       Vec2::new(0.0015, 0.00075),
			tr:       Vec2::new(0.0015, 0.00075),
			br:       Vec2::new(0.0015, 0.00075),
			bl:       Vec2::new(0.0015, 0.00075),
			exponent: 2.0,
		};
		if as_shape_set {
			layer.shape = Some(ShapeSet::new(
				vec![Shape { rect: Rect::new(0.0, 0.0, 1.0, 1.0), radii: r, exponent: 2.0 }],
				0.0,
			));
		} else {
			layer.clip = Some((Rect::new(0.0, 0.0, 1.0, 1.0), r));
		}
		layer.backdrop = vec![Filter::Brightness(0.0)];
		scene.push_layer(layer);
		scene.pop_layer();
		scene
	};
	let with_set = render(&make(true), 32, 32, Rgba::WHITE);
	// At pixel (1, 1) (center 1.5, 1.5): inside a 6x3 ellipse corner
	// (d = (4.5, 1.5), sd = -0.43 px -> dark), whereas a 6x6 circle corner
	// would be outside (sd = +0.36 px -> bright).
	let px = with_set.pixels[32 + 1].0;
	assert!(px[0] < 80, "elliptical corner must stay inside at (1, 1), got {px:?}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn comp_eccentric_rounded_clip_keeps_outer_coverage_ramp() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 2016.0, 16.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut outer = Layer::new(Rect::new(0.0, 0.0, 2016.0, 16.0));
	outer.clip = Some((Rect::new(0.0, 0.0, 2000.0, 10.0), Radii {
		tl:       Vec2::new(1000.0, 2.0),
		tr:       Vec2::new(1000.0, 2.0),
		br:       Vec2::new(1000.0, 2.0),
		bl:       Vec2::new(1000.0, 2.0),
		exponent: 2.0,
	}));
	scene.push_layer(outer);
	let inner = Layer::new(Rect::new(0.0, 0.0, 2016.0, 16.0));
	scene.push_layer(inner);
	scene.fill(Rect::new(0.0, 0.0, 2016.0, 16.0), Radii::ZERO, &Paint::Solid(RED));
	scene.pop_layer();
	scene.pop_layer();
	let img = render(&scene, 2016, 16, Rgba::WHITE);
	let px = img.pixels[2016 + 2001].0;
	assert!(
		px[1] < 245 && px[2] < 245,
		"outer eccentric clip ramp must not be clipped at x=2001: {px:?}"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn comp_linear_mask_large_coordinates_preserves_alpha() {
	let a = (1u32 << 25) as f32;
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 4.0, 4.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 4.0, 4.0));
	layer.mask = Some(Mask::Linear {
		start:     Vec2::new(a, a),
		end:       Vec2::new(a + 4.0, a - 4.0),
		stops:     vec![(0.0, 0.0), (1.0, 1.0)],
		repeating: false,
	});
	scene.push_layer(layer);
	scene.fill(Rect::new(0.0, 0.0, 4.0, 4.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	scene.pop_layer();
	let img = render(&scene, 4, 4, Rgba::WHITE);
	// At pixel center (1.5, 0.5): mask alpha = 0.25 -> RGB ~ 191 (not 0.125 ->
	// 223).
	let px = img.pixels[1].0;
	assert!((180..=202).contains(&px[0]), "expected ~191 at alpha 0.25, got {px:?}");
}

/// A repeating mask starts over within one pixel: clipping the layer must not
/// move that step.
#[cfg_attr(not(target_os = "macos"), test)]
fn a_repeating_mask_steps_where_it_did_unclipped() {
	let gpu = test_gpu::device().expect("GPU device");
	let draw = |clip: Option<Rect>, len: f32| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		if let Some(clip) = clip {
			scene.push_clip(clip, Radii::ZERO);
		}
		let bounds = Rect::new(6.0, 4.0 / 3.0, 12.0, 32.0);
		let mut layer = Layer::new(bounds);
		layer.mask = Some(Mask::Linear {
			start:     Vec2::ZERO,
			end:       Vec2::new(0.0, len),
			stops:     vec![(0.0, 1.0), (1.0, 0.0)],
			repeating: true,
		});
		scene.push_layer(layer);
		scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::BLACK));
		scene.pop_layer();
		if clip.is_some() {
			scene.pop_clip();
		}
		Renderer::new(&gpu).render_to_image(&gpu, &scene, &mut Blocks, 60, 102, 3.0, Rgba::WHITE)
	};
	for len in [4.5, 5.5, 7.5, 9.5] {
		let whole = draw(None, len);
		for top in [7_u16, 11, 16, 23, 31] {
			let clipped = draw(Some(Rect::new(7.0, f32::from(top) / 3.0, 9.0, 20.0)), len);
			for y in usize::from(top)..usize::from(top) + 60 {
				let at = y * 60 + 30;
				let (a, b) = (whole.pixels[at].0[0], clipped.pixels[at].0[0]);
				assert!(a.abs_diff(b) <= 2, "period {len}, clip {top}, row {y}: {b} against {a}");
			}
		}
	}
}

/// Edges on the pixel grid have no partly covered pixels, so a clipped,
/// moved layer looks the same with anti-aliasing off.
#[cfg_attr(not(target_os = "macos"), test)]
fn pixel_aligned_layers_look_alike_without_antialiasing() {
	let gpu = test_gpu::device().expect("GPU device");
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.push_clip(Rect::new(5.0, 6.0, 20.0, 17.0), Radii::ZERO);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 24.0, 24.0));
	layer.transform = Mat4::from_translation(Vec3::new(3.0, 2.0, 0.0));
	layer.opacity = 0.5;
	scene.push_layer(layer);
	scene.fill(Rect::new(0.0, 0.0, 12.0, 24.0), Radii::ZERO, &Paint::Solid(RED));
	scene.fill(Rect::new(12.0, 0.0, 12.0, 24.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
	scene.pop_layer();
	scene.pop_clip();
	let draw = |antialias| {
		renderer_with(&gpu, antialias, 1)
			.render_to_image(&gpu, &scene, &mut Blocks, 32, 32, 1.0, Rgba::WHITE)
			.pixels
	};
	assert_eq!(draw(false), draw(true));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn shadow_simple_eccentric_corner_matches_clipped_shadow() {
	let radii = Radii {
		tl:       Vec2::new(100.0, 1.0),
		tr:       Vec2::ZERO,
		br:       Vec2::ZERO,
		bl:       Vec2::ZERO,
		exponent: 2.0,
	};
	let shadow = Shadow {
		offset: Vec2::ZERO,
		blur:   0.5, // sigma = 0.25
		spread: 0.0,
		color:  Rgba::BLACK,
		inset:  false,
	};
	let make = |clip: bool| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 220.0, 40.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		if clip {
			scene.push_clip(Rect::new(0.0, 0.0, 220.0, 40.0), Radii::all(1.0));
		}
		scene.shadow(Rect::new(10.0, 10.0, 200.0, 20.0), radii, &shadow);
		if clip {
			scene.pop_clip();
		}
		scene
	};
	assert_eq!(
		render(&make(false), 220, 40, Rgba::WHITE),
		render(&make(true), 220, 40, Rgba::WHITE)
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn backdrop_glass_then_blur_keeps_punch_over_opaque_parent() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 64.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 200.0, 200.0));
	layer.transform = Mat4::from_scale(Vec3::new(0.1, 0.1, 1.0));
	layer.backdrop = vec![Filter::Glass(Glass::new(1.0, false)), Filter::Blur(16.0)];
	layer.backdrop_shape = Some((Rect::new(0.0, 0.0, 200.0, 200.0), Radii::ZERO));
	scene.push_layer(layer);
	scene.pop_layer();
	let gpu = test_gpu::device().expect("GPU device");
	let mut renderer = Renderer::new(&gpu);
	let pixels = renderer
		.render_to_premul_rgba(&gpu, &scene, &mut Blocks, [64, 64], 1.0, Rgba::WHITE)
		.unwrap();
	// The 20x20 glass result blurred by sigma=16 samples transparent atlas
	// padding; punch must keep the destination translucent instead of blending
	// unfiltered white back in.
	let center = pixels[10 * 64 + 10].0;
	assert!(center[3] < 250, "expected translucent result when punch is kept, got {center:?}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn backdrop_glass_magnified_scale_keeps_outer_coverage() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 80.0, 32.0), Radii::ZERO, &Paint::Solid(RED));
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 2.0, 32.0));
	layer.transform = Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0))
		* Mat4::from_scale(Vec3::new(16.0, 1.0, 1.0));
	layer.backdrop = vec![Filter::Glass(Glass::new(0.8, true))];
	layer.backdrop_shape = Some((Rect::new(0.0, 0.0, 2.0, 32.0), Radii::ZERO));
	scene.push_layer(layer);
	scene.pop_layer();
	let img = render(&scene, 80, 32, RED);
	// Right edge is at 10 + 2*16 = 42; 3.5 px past it (x=45) is only 0.219 local
	// px out so the backdrop composite still blends glass over RED there.
	let inside = img.pixels[16 * 80 + 40].0;
	let outside_edge = img.pixels[16 * 80 + 45].0;
	assert_ne!(inside, [255, 0, 0, 255], "glass should affect interior: {inside:?}");
	assert_ne!(
		outside_edge,
		[255, 0, 0, 255],
		"glass scissor must shade outer AA fringe: {outside_edge:?}"
	);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn seeded_glass_warm_cache_after_ancestor_clip_change_matches_fresh() {
	let make = |clip_w: f32, elsewhere: Rgba| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 128.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
		scene.fill(Rect::new(110.0, 0.0, 10.0, 64.0), Radii::ZERO, &Paint::Solid(elsewhere));
		// Bright stripe just past clip_w=48 that a wider cached seeded raster
		// could leak.
		scene.fill(Rect::new(50.0, 0.0, 20.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.push_clip(Rect::new(0.0, 0.0, clip_w, 64.0), Radii::ZERO);
		let mut glass = Layer::new(Rect::new(0.0, 0.0, 80.0, 64.0));
		glass.backdrop = vec![Filter::Glass(Glass::new(0.5, true))];
		glass.backdrop_shape = Some((Rect::new(0.0, 0.0, 80.0, 64.0), Radii::ZERO));
		scene.push_layer(glass);
		let mut ink = Layer::new(Rect::new(0.0, 0.0, 80.0, 64.0));
		ink.vibrancy = Some(Vibrancy { level: VibrancyLevel::Primary, dark: true });
		scene.push_layer(ink);
		scene.fill(Rect::new(36.0, 16.0, 12.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.pop_layer();
		// Blurs the glass's raster, up to its edges.
		let within = Rect::new(20.0, 16.0, 40.0, 32.0);
		let mut blur = Layer::new(within);
		blur.backdrop = vec![Filter::Blur(4.0)];
		blur.backdrop_shape = Some((within, Radii::ZERO));
		scene.push_layer(blur);
		scene.pop_layer();
		scene.pop_layer();
		scene.pop_clip();
		scene
	};
	let gpu = test_gpu::device().expect("GPU device");
	let draw = |renderer: &mut Renderer, clip_w, elsewhere| {
		let scene = make(clip_w, elsewhere);
		renderer.render_to_image(&gpu, &scene, &mut Blocks, 128, 64, 1.0, Rgba::BLACK)
	};
	let mut warm = Renderer::new(&gpu);
	// The second plan finds the glass as the first did, and keeps its raster.
	draw(&mut warm, 80.0, RED);
	draw(&mut warm, 80.0, Rgba::WHITE);
	let after_warm = draw(&mut warm, 48.0, Rgba::WHITE);
	let after_fresh = draw(&mut Renderer::new(&gpu), 48.0, Rgba::WHITE);
	assert_eq!(after_warm, after_fresh);
}

/// Ink whose raster starts with its own backdrop reads that raster only once
/// it is drawn, also in the frame that first keeps it.
#[cfg_attr(not(target_os = "macos"), test)]
fn ink_holding_ink_matches_fresh_renders_when_its_raster_is_kept() {
	let bounds = Rect::new(16.0, 8.0, 96.0, 48.0);
	let make = |over: Rgba, groups: u8| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		let page = Paint::Solid(Rgba::new(0.3, 0.32, 0.4, 1.0));
		scene.fill(Rect::new(0.0, 0.0, 128.0, 256.0), Radii::ZERO, &page);
		// Each takes a target of the ink's size, so the ink's raster cannot
		// land in the one that holds its pixels from the frame before.
		for i in 0..groups {
			let at = bounds + Vec2::new(0.0, 64.0 * f32::from(i + 1));
			let mut group = Layer::new(at);
			group.filters = vec![Filter::Blur(2.0)];
			scene.push_layer(group);
			scene.fill(at, Radii::ZERO, &Paint::Solid(RED));
			scene.pop_layer();
		}
		let mut outer = Layer::new(bounds);
		outer.backdrop = vec![Filter::Brightness(0.3)];
		outer.backdrop_shape = Some((bounds, Radii::all(12.0)));
		outer.vibrancy = Some(Vibrancy { level: VibrancyLevel::Primary, dark: true });
		scene.push_layer(outer);
		let mut ink = Layer::new(bounds);
		ink.vibrancy = Some(Vibrancy { level: VibrancyLevel::Primary, dark: true });
		scene.push_layer(ink);
		scene.fill(Rect::new(40.0, 20.0, 48.0, 20.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.pop_layer();
		scene.pop_layer();
		scene.fill(Rect::new(48.0, 24.0, 8.0, 8.0), Radii::ZERO, &Paint::Solid(over));
		scene
	};
	let gpu = test_gpu::device().expect("GPU device");
	let draw = |renderer: &mut Renderer, (over, groups)| {
		let scene = make(over, groups);
		renderer.render_to_image(&gpu, &scene, &mut Blocks, 128, 256, 1.0, Rgba::WHITE)
	};
	let mut kept = Renderer::new(&gpu);
	for (step, look) in [(RED, 0), (Rgba::BLACK, 3), (RED, 3), (Rgba::WHITE, 1)]
		.into_iter()
		.enumerate()
	{
		let (a, b) = (draw(&mut kept, look), draw(&mut Renderer::new(&gpu), look));
		assert_eq!(max_diff_in(&a, &b, Rect::new(0.0, 0.0, 128.0, 64.0)), 0, "step {step}");
	}
}

/// Glass reading a margin narrower than its magnified edge ramp leaves the
/// ramp's outer pixels transparent: the content under them is still removed.
#[cfg_attr(not(target_os = "macos"), test)]
fn magnified_backdrops_remove_what_lies_under_their_whole_edge() {
	let gpu = test_gpu::device().expect("GPU device");
	let faint = Glass { amount: 0.002, ..Glass::new(0.8, true) };
	for filter in [Filter::Glass(faint), Filter::Brightness(0.5)] {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 80.0, 32.0), Radii::ZERO, &Paint::Solid(RED));
		let shape = Rect::new(0.0, 0.0, 2.0, 32.0);
		let mut layer = Layer::new(shape);
		layer.transform = Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0))
			* Mat4::from_scale(Vec3::new(16.0, 1.0, 1.0));
		layer.backdrop = vec![filter.clone()];
		layer.backdrop_shape = Some((shape, Radii::ZERO));
		scene.push_layer(layer);
		scene.pop_layer();
		let pixels = Renderer::new(&gpu)
			.render_to_premul_rgba(&gpu, &scene, &mut Blocks, [80, 32], 1.0, RED)
			.unwrap();
		// The right edge is at x = 42; at 47.5 the shape still covers 16%.
		let px = pixels[16 * 80 + 47].0;
		assert!(px[3] < 230, "{filter:?} kept the unfiltered backdrop at its edge: {px:?}");
	}
}

/// Glass seeding a raster coarser than its parent is read as far past its
/// shape as that raster's texels reach.
#[cfg_attr(not(target_os = "macos"), test)]
fn glass_seeding_a_coarse_raster_fills_its_outer_texels() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	let bounds = Rect::new(0.0, 0.0, 128.0, 64.0);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let mut glass = Layer::new(bounds);
	glass.raster_scale = Some(1.0 / 16.0);
	glass.raster_hold = true;
	glass.backdrop = vec![Filter::Glass(Glass::new(0.8, true))];
	glass.backdrop_shape = Some((Rect::new(14.0, 0.0, 100.0, 64.0), Radii::ZERO));
	scene.push_layer(glass);
	let mut ink = Layer::new(bounds);
	ink.vibrancy = Some(Vibrancy { level: VibrancyLevel::Primary, dark: true });
	scene.push_layer(ink);
	scene.fill(Rect::new(60.0, 16.0, 12.0, 32.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.pop_layer();
	scene.pop_layer();
	let img = render(&scene, 128, 64, Rgba::WHITE);
	// The raster's first texel, centered at x = 8, is covered by an eighth.
	let px = img.pixels[32 * 128 + 8].0;
	assert!(px[0] < 250, "the raster's outer texel holds no glass: {px:?}");
}

/// Minified far below a pixel, an edge still covers the pixels it crosses in
/// part.
#[cfg_attr(not(target_os = "macos"), test)]
fn a_vastly_minified_backdrop_keeps_its_antialiased_edge() {
	let mut scene = Scene::new(Rgba8::TRANSPARENT);
	scene.fill(Rect::new(0.0, 0.0, 64.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	let shape = Rect::new(10.25e7, 0.0, 40.0e7, 64.0e7);
	let mut layer = Layer::new(shape);
	layer.transform = Mat4::from_scale(Vec3::new(1e-7, 1e-7, 1.0));
	layer.backdrop = vec![Filter::Brightness(0.0)];
	layer.backdrop_shape = Some((shape, Radii::ZERO));
	scene.push_layer(layer);
	scene.pop_layer();
	let px = render(&scene, 64, 64, Rgba::WHITE).pixels[32 * 64 + 10].0;
	assert!((60..=68).contains(&px[0]), "three quarters covered: {px:?}");
}

/// With MSAA a backdrop is read per sample whether or not a clip cuts it.
#[cfg_attr(not(target_os = "macos"), test)]
fn msaa_backdrops_read_alike_clipped_and_unclipped() {
	let gpu = test_gpu::device().expect("GPU device");
	let draw = |clipped: bool| {
		let mut scene = Scene::new(Rgba8::TRANSPARENT);
		scene.fill(Rect::new(0.0, 0.0, 32.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::BLACK));
		scene.fill(Rect::new(32.0, 0.0, 32.0, 64.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		if clipped {
			scene.push_clip(Rect::new(0.0, 0.0, 64.0, 40.0), Radii::ZERO);
		}
		let shape = Rect::new(8.0, 8.0, 48.0, 48.0);
		let mut layer = Layer::new(shape);
		layer.backdrop = vec![Filter::Brightness(0.5)];
		layer.backdrop_shape = Some((shape, Radii::ZERO));
		scene.push_layer(layer);
		scene.pop_layer();
		if clipped {
			scene.pop_clip();
		}
		renderer_with(&gpu, true, 4)
			.render_to_image(&gpu, &scene, &mut Blocks, 64, 64, 1.0, Rgba::WHITE)
			.pixels
	};
	let (whole, clipped) = (draw(false), draw(true));
	for x in 12..52 {
		let at = 24 * 64 + x;
		let (a, b) = (whole[at].0[0], clipped[at].0[0]);
		assert!(a.abs_diff(b) <= 1, "column {x}: {a} against {b} clipped");
	}
}
