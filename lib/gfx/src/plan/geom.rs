//! Geometry, scale and texel helpers plus fragment layout queries.

use std::cell::Cell;

use super::*;
use crate::scene::drawn_exponent;

pub(super) const fn radii4(r: &Radii) -> ([f32; 4], [f32; 4]) {
	([r.tl.x, r.tl.y, r.tr.x, r.tr.y], [r.br.x, r.br.y, r.bl.x, r.bl.y])
}

pub(super) fn paint_tile(tile: Option<Tile>, origin: Vec2) -> Rect {
	tile.map_or_else(
		|| Rect::from_origin_size(origin, Size::ZERO),
		|t| Rect::from_origin_size(origin + t.origin, t.size.max(Size::new(1e-3, 1e-3))),
	)
}

pub(super) fn tile_covers_plane(tile: Option<Tile>) -> bool {
	tile.is_none_or(|t| t.repeat == [true; 2] && t.spacing.cmple(Vec2::ZERO).all())
}

pub(super) fn paint_tile_meta(tile: Option<Tile>) -> [f32; 4] {
	tile.map_or([1.0, 1.0, 0.0, 0.0], |t| {
		[flag(t.repeat[0]), flag(t.repeat[1]), t.spacing[0].max(0.0), t.spacing[1].max(0.0)]
	})
}

pub(super) const fn flag(b: bool) -> f32 {
	if b { 1.0 } else { 0.0 }
}

/// The rounded rect covering `a ∩ b` (both clamped rounded rects in one
/// space). Each corner keeps the radius of whichever input owns that corner
/// point (the larger when both do); corners formed by one input's edge
/// crossing the other's are square. Exact when one shape nests in the other
/// (e.g. a `clip-path: inset(... round r)` inside its own border box).
pub(super) fn intersect_rounded(a: (Rect, Radii), b: (Rect, Radii)) -> (Rect, Radii) {
	const EPS: f32 = 0.01;
	let (ra, rb) = (a.0, b.0);
	let rect = ra.intersect(&rb);
	// Square corners stay square: clamping and merging radii that are all
	// `+0.0` yields `+0.0` again.
	let square = |r: &Radii| {
		[r.tl, r.tr, r.br, r.bl]
			.iter()
			.all(|v| v.x.to_bits() == 0 && v.y.to_bits() == 0)
	};
	if rect.is_empty() || (square(&a.1) && square(&b.1)) {
		return (rect, Radii::ZERO);
	}
	let (qa, qb) = (a.1.clamped(&ra), b.1.clamped(&rb));
	let owns = |r: &Rect, x: f32, y: f32| {
		let ex = (x - r.x).abs() < EPS || (x - r.right()).abs() < EPS;
		let ey = (y - r.y).abs() < EPS || (y - r.bottom()).abs() < EPS;
		ex && ey
	};
	// One exponent serves every corner: the larger of the inputs that keep
	// a rounded corner (in practice both share the page's corner shape).
	let exponent = Cell::new(2.0_f32);
	let corner = |x: f32, y: f32, ca: Vec2, cb: Vec2| {
		let mut out = Vec2::ZERO;
		for (r, c, n) in [(&ra, ca, qa.exponent), (&rb, cb, qb.exponent)] {
			if owns(r, x, y) {
				out = out.max(c);
				if c.x > 0.0 && c.y > 0.0 {
					exponent.set(exponent.get().max(drawn_exponent(n)));
				}
			}
		}
		out
	};
	let radii = Radii {
		tl:       corner(rect.x, rect.y, qa.tl, qb.tl),
		tr:       corner(rect.right(), rect.y, qa.tr, qb.tr),
		br:       corner(rect.right(), rect.bottom(), qa.br, qb.br),
		bl:       corner(rect.x, rect.bottom(), qa.bl, qb.bl),
		exponent: 2.0,
	};
	(rect, radii.with_exponent(exponent.get()).clamped(&rect))
}

/// `color` under a group opacity of `alpha`.
pub(super) fn faded(color: PremulRgba, alpha: f32) -> PremulRgba {
	PremulRgba(color.0.map(|c| c * alpha))
}

/// A primitive of `k` with no paint, clip or extra data.
pub(super) fn prim(k: u32) -> Prim {
	Prim { kind: k, paint: NONE, clip: NONE, extra: NONE, ..Prim::default() }
}

/// Distance from `p` to segment `ab`.
pub(super) fn seg_dist(p: Vec2, a: Vec2, b: Vec2) -> f32 {
	let ab = b - a;
	let ap = p - a;
	let l2 = ab.length_squared();
	let t = if l2 > 0.0 {
		(ap.dot(ab) / l2).clamp(0.0, 1.0)
	} else {
		0.0
	};
	let d = ap - ab * t;
	d.length()
}

/// Stroke tiles covering `area`, each with the polyline segments (indices of
/// their first point in `pts`) within `pad` of it: a grid of [`STROKE_TILE`]
/// tiles (coarser over huge areas) whose tiles holding more than
/// [`MAX_TILE_SEGMENTS`] segments are halved while at least `min_tile`
/// remains. A tile that small still over the cap keeps the segments nearest
/// its center.
pub(super) fn stroke_tiles(
	pts: &[Vec2],
	area: Rect,
	pad: f32,
	min_tile: f32,
) -> Vec<(Rect, Vec<u32>)> {
	let cap = MAX_TILE_SEGMENTS as usize;
	let mut tile = STROKE_TILE;
	for _ in 0..24 {
		if (area.w / tile).ceil() * (area.h / tile).ceil() <= 16384.0 {
			break;
		}
		tile *= 2.0;
	}
	let nx = ((area.w / tile).ceil() as usize).max(1);
	let ny = ((area.h / tile).ceil() as usize).max(1);
	let mut lists: Vec<Vec<u32>> = vec![Vec::new(); nx * ny];
	let reach = pad + tile * std::f32::consts::FRAC_1_SQRT_2;
	for (s, &[a, b]) in pts.array_windows().enumerate() {
		let sb = Rect::from_corners(a, b).outset(pad);
		let fx0 = ((sb.x - area.x) / tile).floor();
		let fx1 = ((sb.right() - area.x) / tile).floor();
		let fy0 = ((sb.y - area.y) / tile).floor();
		let fy1 = ((sb.bottom() - area.y) / tile).floor();
		if fx1 < 0.0 || fy1 < 0.0 || fx0 >= nx as f32 || fy0 >= ny as f32 {
			continue;
		}
		let (tx0, tx1) = (fx0.max(0.0) as usize, (fx1 as usize).min(nx - 1));
		let (ty0, ty1) = (fy0.max(0.0) as usize, (fy1 as usize).min(ny - 1));
		for ty in ty0..=ty1 {
			for tx in tx0..=tx1 {
				let c = area.origin() + Vec2::new(tx as f32 + 0.5, ty as f32 + 0.5) * tile;
				if seg_dist(c, a, b) <= reach {
					lists[ty * nx + tx].push(s as u32);
				}
			}
		}
	}
	let dist = |c: Vec2, s: u32| seg_dist(c, pts[s as usize], pts[s as usize + 1]);
	let mut tiles = Vec::new();
	let mut pending = Vec::new();
	for (i, list) in lists.into_iter().enumerate() {
		if list.is_empty() {
			continue;
		}
		let corner = area.origin() + Vec2::new((i % nx) as f32, (i / nx) as f32) * tile;
		pending.push((corner, tile, list));
		while let Some((corner, size, mut list)) = pending.pop() {
			let rect = Rect::from_origin_size(corner, Size::new(size, size)).intersect(&area);
			if rect.is_empty() {
				continue;
			}
			let half = size * 0.5;
			let center = corner + Vec2::splat(half);
			if list.len() > cap && half >= min_tile {
				let reach = pad + half * std::f32::consts::FRAC_1_SQRT_2;
				for q in 0..4 {
					let at = corner + Vec2::new((q % 2) as f32, (q / 2) as f32) * half;
					let c = at + Vec2::splat(half * 0.5);
					let part: Vec<u32> = list
						.iter()
						.copied()
						.filter(|&s| dist(c, s) <= reach)
						.collect();
					if !part.is_empty() {
						pending.push((at, half, part));
					}
				}
				continue;
			}
			if list.len() > cap {
				list.sort_by(|&a, &b| dist(center, a).total_cmp(&dist(center, b)));
				list.truncate(cap);
			}
			tiles.push((rect, list));
		}
	}
	tiles
}

/// Local-space bounds of the parent rect `r` under the inverse of `m`
/// (a 2D homography on the z = 0 plane); `None` when it crosses the horizon.
pub(super) fn inverse_bounds(m: &Mat4, r: &Rect) -> Option<Rect> {
	// Most layers only move or scale along the axes: two corners decide.
	if let Some((sx, sy, tx, ty)) = axis_aligned(m) {
		if (sx * sy).abs() < 1e-12 {
			return None;
		}
		let (x0, x1) = ((r.x - tx) / sx, (r.right() - tx) / sx);
		let (y0, y1) = ((r.y - ty) / sy, (r.bottom() - ty) / sy);
		return Some(Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()));
	}
	let h = Mat3::from_cols(
		Vec3::new(m.x_axis.x, m.x_axis.y, m.x_axis.w),
		Vec3::new(m.y_axis.x, m.y_axis.y, m.y_axis.w),
		Vec3::new(m.w_axis.x, m.w_axis.y, m.w_axis.w),
	);
	if h.determinant().abs() < 1e-12 {
		return None;
	}
	let inv = h.inverse();
	let mut out: Option<Rect> = None;
	for c in r.corners() {
		let p = inv * c.extend(1.0);
		if p.z <= 1e-6 {
			return None;
		}
		let q = Rect::from_origin_size(p.truncate() / p.z, Size::ZERO);
		out = Some(out.map_or(q, |o| o.union(&q)));
	}
	out
}

/// Minified layers are box-filtered down until at most this many texels
/// cover a parent pixel.
pub(super) const MAX_DENSITY: f32 = 1.45;

/// Texels per local px at the actual effective transform scale. Explicit
/// density may request supersampling but must not blur retained vectors at
/// high zoom, unless the layer holds it ([`Layer::raster_hold`]). Only the
/// device's real texture limit reduces quality.
pub(super) fn layer_scale(
	layer: &Layer,
	transform: &Mat4,
	parent: f32,
	device: f32,
	area: &Rect,
	max: f32,
) -> f32 {
	let fit = (max / area.w.max(1e-3)).min(max / area.h.max(1e-3));
	let requested = layer.raster_scale.filter(|s| s.is_finite() && *s > 0.0);
	if let Some(density) = requested
		&& layer.raster_hold
	{
		return density.min(fit);
	}
	// A rotating layer nominally at 1:1 keeps its parent's density.
	let stretch = raster_stretch(transform, area);
	let stretch = if (stretch - 1.0).abs() < 1e-4 {
		1.0
	} else {
		stretch
	};
	let ideal = (parent * stretch).max(device / 64.0);
	requested.unwrap_or(ideal).max(ideal).min(fit)
}

/// `m` with its translation nudged (by under half a parent texel) so the
/// layer's texel grid lands on the parent's, when the layer is axis-aligned
/// and resampled 1:1 (Chrome's raster translation for composited layers).
pub(super) fn snap_transform(m: &Mat4, origin: Vec2, scale: f32, parent: &Surf) -> Mat4 {
	snap_axes(m, origin, scale, parent, [true, true])
}

/// [`snap_transform`] along y alone, for a raster on a grid its producer
/// chose that a value slot moves: wherever the slot's translation puts it,
/// its rows land on the parent's, so its glyph baselines sit on whole
/// pixels, as a browser snaps them under a translation; x keeps its
/// subpixel position. At the translation the producer recorded, the raster
/// lands on its grid already.
pub(super) fn snap_rows(m: &Mat4, origin: Vec2, scale: f32, parent: &Surf) -> Mat4 {
	snap_axes(m, origin, scale, parent, [false, true])
}

fn snap_axes(m: &Mat4, origin: Vec2, scale: f32, parent: &Surf, [x, y]: [bool; 2]) -> Mat4 {
	let Some((sx, sy, tx, ty)) = axis_aligned(m) else {
		return *m;
	};
	let ratio = |k: f32| (k * parent.scale / scale - 1.0).abs() < 1e-3;
	if !ratio(sx) || !ratio(sy) {
		return *m;
	}
	let nudge = |snap: bool, p: f32| {
		if snap {
			(p.round() - p) / parent.scale
		} else {
			0.0
		}
	};
	let px = (origin[0] * sx + tx - parent.origin[0]) * parent.scale;
	let py = (origin[1] * sy + ty - parent.origin[1]) * parent.scale;
	Mat4::from_translation(Vec3::new(nudge(x, px), nudge(y, py), 0.0)) * *m
}

/// [`axis_aligned`] for a transform that neither flips nor collapses an axis.
pub(super) fn upright(m: &Mat4) -> Option<(f32, f32, f32, f32)> {
	axis_aligned(m).filter(|&(sx, sy, ..)| sx > 0.0 && sy > 0.0)
}

/// Whether a layer's texel grid (`scale` texels per px, a texel starting at
/// local `origin`) lies on `parent`'s once the translation `shift` places it
/// there, within a step of [`PHASES`], as a cached raster is reused: its
/// raster then composites texel for texel, so its content drawn straight
/// into `parent` shows the same pixels.
pub(super) fn on_texels(origin: Vec2, shift: Vec2, scale: f32, parent: &Surf) -> bool {
	(0..2).all(|axis| {
		// Summed first: a far origin and the shift that brings it near
		// cancel without rounding.
		let texel = (origin[axis] + shift[axis] - parent.origin[axis]) * scale;
		(texel - texel.round()).abs() * PHASES <= 1.0
	})
}

/// An identity step at the density of the surface being filtered. It still
/// establishes a backdrop root even when it needs no filter pass.
pub(super) fn identity_filter(filter: &Filter, scale: f32) -> bool {
	match filter {
		Filter::Saturate(v) | Filter::Brightness(v) | Filter::Opacity(v) => *v == 1.0,
		Filter::Blur(s) => *s * scale < 0.2,
		Filter::Glass(glass) => glass.is_identity(),
		_ => false,
	}
}

/// How much a raster of `scale` texels per local px is halved before it
/// composites through `m` (local px of `src` → parent px) into a surface of
/// `parent` texels per px: a power of two bringing its density to at most
/// [`MAX_DENSITY`] times what [`raster_stretch`] asks for there, so a tilted
/// layer keeps its supersample.
pub(super) fn minify_factor(scale: f32, parent: f32, m: &Mat4, src: &Rect) -> f32 {
	let density = scale / (parent * raster_stretch(m, src));
	let mut f = 1.0_f32;
	while density.is_finite() && density / f > MAX_DENSITY && f < 65536.0 {
		f *= 2.0;
	}
	f
}

/// Texel rect `[x0, y0, w, h]` covering `area` on the grid with edges at
/// local `(n - offset) / scale`, at most `max` texels wide and high.
pub(super) fn texel_rect(area: &Rect, scale: f32, offset: Vec2, max: f32) -> [i64; 4] {
	let x0 = (area.x * scale + offset[0]).floor();
	let y0 = (area.y * scale + offset[1]).floor();
	let x1 = (area.right() * scale + offset[0]).ceil().min(x0 + max);
	let y1 = (area.bottom() * scale + offset[1]).ceil().min(y0 + max);
	[x0 as i64, y0 as i64, ((x1 - x0) as i64).max(1), ((y1 - y0) as i64).max(1)]
}

/// Coordinate span a layer surface plans in: its raster's origin is moved
/// back by whole multiples of this ([`rebase`]).
pub(super) const REBASE: f32 = 4096.0;

/// The whole multiples of [`REBASE`] toward zero of a layer raster's local
/// `origin`, which its surface plans relative to. The GPU then sees
/// coordinates within [`REBASE`] px of the raster however far down its
/// layer's space it lies: f32 keeps 1/32 px there at 2¹⁹ px, too coarse for
/// coverage, pixel centers and atlas lookups. Zero for rasters near their
/// space's origin, which plan as recorded.
pub(super) fn rebase(origin: Vec2) -> Vec2 {
	origin.map(|v| {
		let base = (v / REBASE).trunc() * REBASE;
		if base.is_finite() { base } else { 0.0 }
	})
}

/// Texels a cached raster extends past what is visible (per side).
pub(super) const CACHE_MARGIN: i64 = 256;
/// Cached raster edges snap to multiples of this many texels.
pub(super) const CACHE_ALIGN: i64 = 128;

/// `need` grown by [`CACHE_MARGIN`] on grid-aligned edges, within `full`
/// (the layer's whole content) and at most `max` texels per side.
pub(super) fn expand(need: [i64; 4], full: [i64; 4], max: f32) -> [i64; 4] {
	let max = max as i64;
	let axis = |n0: i64, nw: i64, f0: i64, fw: i64| {
		let lo = ((n0 - CACHE_MARGIN).div_euclid(CACHE_ALIGN) * CACHE_ALIGN)
			.max(f0)
			.min(n0);
		let hi = ((n0 + nw + CACHE_MARGIN + CACHE_ALIGN - 1).div_euclid(CACHE_ALIGN) * CACHE_ALIGN)
			.min(f0 + fw)
			.max(n0 + nw);
		if hi - lo > max {
			(n0, nw)
		} else {
			(lo, hi - lo)
		}
	};
	let (x, w) = axis(need[0], need[2], full[0], full[2]);
	let (y, h) = axis(need[1], need[3], full[1], full[3]);
	[x, y, w, h]
}

/// A fragment layer's blurred band as `Canvas::band_raster` left it.
pub(super) struct BandRaster {
	/// The filtered pixels.
	pub(super) tex:   Tex,
	/// The canvas-local rect they hold (the band and the blur's reach).
	pub(super) read:  Rect,
	/// Its cache entry.
	pub(super) key:   u64,
	/// What it shows: the canvas tiles it was filtered from (hashed).
	pub(super) shows: u64,
}

/// Where a layer's raster lies when planned under a surface whose visible
/// rect is `visible` at `parent` texels per logical px ([`layer_geom`]).
pub(super) struct LayerGeom {
	pub(super) opacity:            f32,
	pub(super) clears_transparent: bool,
	/// Filter margin, local px.
	pub(super) margin:             f32,
	/// Union of the layer's filters' output targets (local px,
	/// [`crate::Spatial::target`]).
	pub(super) filter_target:      Option<Rect>,
	/// Visible ink bounds in layer px after the final graph and any following
	/// filters.
	pub(super) graph_output:       Option<Rect>,
	/// Texels per local px.
	pub(super) scale:              f32,
	/// Producer-chosen raster translation, wrapped into one texel.
	pub(super) offset:             Option<Vec2>,
	/// Phase of the texel grid: `offset`, else the one it inherits.
	pub(super) phase:              Vec2,
	/// Texel rect of what the parent can see.
	pub(super) need:               [i64; 4],
	/// Texel rect of the layer's whole content.
	pub(super) full:               [i64; 4],
}

impl LayerGeom {
	/// Phase of the texel grid: texel edges sit at local `(n - f) / scale`.
	pub(super) const fn phase(&self) -> Vec2 {
		self.phase
	}

	/// Local px of the top-left of texel rect `r`.
	pub(super) fn origin_of(&self, r: [i64; 4]) -> Vec2 {
		(Vec2::new(r[0] as f32, r[1] as f32) - self.phase()) / self.scale
	}
}

/// The raster geometry of `layer` under a surface whose visible rect is
/// `visible` at `parent` texels per logical px, `to_parent` mapping the
/// layer's px into the surface's (`device` the frame's device scale, `max`
/// the texture size limit); `None` when the layer cannot show: transparent
/// (unless it erases its destination) or entirely outside `visible`.
/// Without a producer-chosen grid it rasters at phase `inherit`.
pub(super) fn layer_geom(
	layer: &Layer,
	to_parent: &Mat4,
	visible: &Rect,
	(parent, inherit): (f32, Vec2),
	device: f32,
	max: f32,
) -> Option<LayerGeom> {
	layer_geometry(
		layer,
		to_parent,
		(layer.opacity, &layer.transform),
		visible,
		(parent, inherit),
		device,
		max,
	)
}

pub(super) fn layer_geometry(
	layer: &Layer,
	to_parent: &Mat4,
	(opacity, transform): (f32, &Mat4),
	visible: &Rect,
	(parent, inherit): (f32, Vec2),
	device: f32,
	max: f32,
) -> Option<LayerGeom> {
	let opacity = if opacity.is_finite() {
		opacity.clamp(0.0, 1.0)
	} else {
		0.0
	};
	let clears_transparent = layer.blend.clears_transparent();
	let mut full = layer.bounds;
	// A mask's transparent area still erases its destination. Its own
	// content clips must not shrink the area the composite acts upon.
	if !clears_transparent {
		if let Some((r, _)) = &layer.clip {
			full = full.intersect(r);
		}
		if let Some(shape) = &layer.shape {
			full = full.intersect(&shape.bounds());
		}
	}
	let margin = filter_margin(&layer.filters);
	let mut content = full;
	let target = |filter: &Filter| match filter {
		Filter::Custom { kind, params, .. } => kind.target(params),
		Filter::Graph(graph) => Some(graph.region()),
		_ => None,
	};
	let targets = |filters: &[Filter]| {
		filters
			.iter()
			.filter_map(target)
			.filter(|r| !r.is_empty())
			.reduce(|a, b| a.union(&b))
	};
	let filter_target = targets(&layer.filters);
	let full_area = filter_target
		.map_or(full, |r| if full.is_empty() { r } else { full.union(&r) })
		.outset(margin);
	let local_visible = inverse_bounds(to_parent, visible);
	let graph_output = layer
		.filters
		.iter()
		.enumerate()
		.rev()
		.find_map(|(i, filter)| match filter {
			Filter::Graph(graph) => {
				let tail = &layer.filters[i + 1..];
				let output = if tail
					.iter()
					.any(|f| matches!(f, Filter::ColorMatrix(rows) if rows[3][4] > 0.0))
				{
					full_area
				} else {
					graph.output_region()
				};
				let output = targets(tail).map_or(output, |r| {
					if output.is_empty() {
						r
					} else {
						output.union(&r)
					}
				});
				Some(if output.is_empty() {
					output
				} else {
					output.outset(filter_margin(tail))
				})
			},
			_ => None,
		});
	let area = if let Some(output) = graph_output {
		let visible = local_visible.unwrap_or(full_area);
		let output = if clears_transparent {
			full_area
		} else {
			output
		};
		let wanted = output.intersect(&visible);
		if wanted.is_empty() {
			return None;
		}
		let one_texel = layer_scale(layer, transform, parent, device, &wanted, max).recip();
		let wanted = output.intersect(&visible.outset(one_texel));
		filters_working_region(&layer.filters, wanted, one_texel).intersect(&full_area)
	} else {
		if filter_target.is_none()
			&& let Some(v) = local_visible
		{
			content = content.intersect(&v.outset(margin));
		}
		if content.is_empty() {
			return None;
		}
		filter_target
			.map_or(content, |r| {
				if content.is_empty() {
					r
				} else {
					content.union(&r)
				}
			})
			.outset(margin)
	};
	if area.is_empty() || (opacity <= 0.0 && !clears_transparent) {
		return None;
	}
	let scale = layer_scale(layer, transform, parent, device, &area, max);
	let offset = layer
		.raster_offset
		.filter(|o| o.is_finite())
		.map(|o| o.rem_euclid(Vec2::ONE));
	let phase = offset.unwrap_or(inherit);
	// `area` lies within `full_area`, but its edges come out of f32
	// intersections (a bottom is `y + h`): rounded out, one may reach a
	// texel past the layer's own, which a cached raster of the whole layer
	// then fails to cover.
	let need = within(texel_rect(&area, scale, phase, max), texel_edges(&full_area, scale, phase));
	Some(LayerGeom {
		opacity,
		clears_transparent,
		margin,
		filter_target,
		graph_output,
		scale,
		offset,
		phase,
		need,
		full: texel_rect(&full_area, scale, phase, max),
	})
}

/// The texel edges `[left, top, right, bottom]` [`texel_rect`] rounds
/// `area` out to, each rounded on its own and unbounded.
fn texel_edges(area: &Rect, scale: f32, offset: Vec2) -> [i64; 4] {
	[
		(area.x * scale + offset[0]).floor() as i64,
		(area.y * scale + offset[1]).floor() as i64,
		(area.right() * scale + offset[0]).ceil() as i64,
		(area.bottom() * scale + offset[1]).ceil() as i64,
	]
}

/// Texel rect `r` cut to the texel edges `outer` ([`texel_edges`]), keeping
/// a texel when they do not overlap.
fn within(r: [i64; 4], outer: [i64; 4]) -> [i64; 4] {
	let x0 = r[0].max(outer[0]);
	let y0 = r[1].max(outer[1]);
	let x1 = r[0].saturating_add(r[2]).min(outer[2]);
	let y1 = r[1].saturating_add(r[3]).min(outer[3]);
	[x0, y0, x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1)]
}

/// The layer-local area in which a filter chain needs its input and
/// intermediates.
pub(super) fn filters_working_region(filters: &[Filter], mut needed: Rect, one_texel: f32) -> Rect {
	for filter in filters.iter().rev() {
		match filter {
			Filter::Graph(graph) => {
				let read = graph.working_region(needed, one_texel);
				if !read.is_empty() {
					needed = needed.union(&read);
				}
			},
			_ => needed = needed.outset(filter_margin(std::slice::from_ref(filter))),
		}
	}
	needed
}

/// Structural inputs to the window graph: reference visibility and whether
/// its final pass may draw fragments over the root. Command positions and the
/// total length capture ordinary paint between or after references.
pub fn fragment_layout(scene: &Scene) -> u64 {
	let mut h = stencil_hash::hasher();
	if scene.structure_to_last_fragment().is_empty() {
		return h.finish();
	}
	h.write_usize(scene.command_count());
	let mut read = scene.reader();
	for &at in scene.structure() {
		h.write_u32(at);
		let (scene, cmd) = read(at as usize);
		match cmd {
			Cmd::Fragment { rect, .. } => {
				h.write_u8(0);
				rect.feed(&mut h);
			},
			Cmd::PushLayer(layer) => {
				let layer = scene.data.layer(*layer);
				h.write_u8(1);
				layer.bounds.feed(&mut h);
				layer.transform.feed(&mut h);
				layer.opacity.feed(&mut h);
				layer.clip.as_ref().map(|(rect, _)| *rect).feed(&mut h);
				layer.output_clip.is_some().feed(&mut h);
				layer.shape.as_ref().map(ShapeSet::bounds).feed(&mut h);
				layer.blend.feed(&mut h);
				layer.raster_scale.feed(&mut h);
				layer.raster_offset.feed(&mut h);
				layer.raster_hold.feed(&mut h);
				layer.filters.as_slice().feed(&mut h);
				layer.backdrop_coverage().map(|(r, _)| r).feed(&mut h);
				(!layer.reads_backdrop()).feed(&mut h);
				for filter in &layer.backdrop {
					if let Filter::Graph(graph) = filter {
						graph.feed(&mut h);
					}
				}
				layer.backdrop_scope.hash(&mut h);
				layer.slot.hash(&mut h);
			},
			Cmd::PopLayer => h.write_u8(2),
			Cmd::PushClip(rect, radii) => {
				h.write_u8(3);
				rect.feed(&mut h);
				radii.is_zero().feed(&mut h);
			},
			Cmd::PushPathClip { .. } => h.write_u8(4),
			Cmd::PopClip => h.write_u8(5),
			_ => unreachable!("the scene's structure only indexes structural commands"),
		}
	}
	h.finish()
}

/// The exact recording whose fragment references a canvas can show.
pub(crate) enum RefScene<'a> {
	/// The frame's root scene.
	Root(&'a Scene),
	/// A retained fragment's selected recording.
	Fragment(&'a Arc<Fragment>),
}

/// Calls `f` with every fragment reference of `input` that can show, the
/// device scale it draws at and the visible rect around it (its clips'
/// bounds) in the fragment's local px, unclipped to the fragment (what its
/// canvas's window must hold), walking layers like planning does: the top
/// level is `bounds` (logical px) at `base` texels per logical px, layers
/// take their raster densities ([`layer_scale`]),
/// transparent layers and those outside what their parent shows are
/// skipped, and a reference counts when its rect meets the visible rect
/// around it. Layer surfaces are taken at their cached extent (a superset
/// of what planning sees), so every reference planning composites is
/// reported, with every part of it planning can composite. `device` is the
/// frame's device scale, `max` the texture size limit.
///
/// The last walk of each recording is kept per [`Analyses`], and a hit
/// does not read any reference commands.
pub(crate) fn fragment_refs(
	input: RefScene<'_>,
	bounds: Rect,
	base: f32,
	device: f32,
	max: f32,
	slots: &Slots,
	f: &mut dyn FnMut(VisibleFragment),
) {
	let (scene, recording) = match input {
		RefScene::Root(scene) => (scene, None),
		RefScene::Fragment(recording) => (&recording.scene, Some(recording)),
	};
	if scene.fragment_commands().len() == 0 {
		return;
	}
	let params = [bounds.x, bounds.y, bounds.w, bounds.h, base, device, max].map(f32::to_bits);
	if let Some(walked) =
		ANALYSED.with_borrow(|analysed| analysed.recall(scene, recording, &params, slots))
	{
		walked.refs.iter().copied().for_each(f);
		return;
	}
	let mut walked = Walked::default();
	walk_refs(
		scene,
		scene.structure_to_last_fragment(),
		bounds,
		base,
		device,
		max,
		slots,
		&mut walked,
		f,
	);
	ANALYSED.with_borrow_mut(|analysed| analysed.keep(scene, recording, params, walked));
}
