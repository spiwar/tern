//! Immutable curves retained until their effective device scale is known.
//! Only geometry is prepared on the CPU; winding and coverage run on the GPU.
//!
//! The renderer accepts shared stencil-path outlines and keeps its geometry
//! private.

use std::{
	collections::hash_map,
	hash::Hasher,
	ops::Range,
	sync::{
		Arc, OnceLock,
		atomic::{AtomicU64, Ordering},
	},
};

use parking_lot::Mutex;
use stencil_hash::{HashMap, HashSet};
use stencil_math::{Affine2, DRect, DVec2, Mat2, Size, Vec2};
use stencil_path::{FillRule, Path, StrokeStyle};
use tiny_skia::{PathSegment, Stroke};

use crate::{
	Rect,
	damage::Feed,
	gpu::{self, BufferDesc, BufferUses},
	limits::{MAX_BIN_EDGES, MAX_BIN_SPLITS},
};

/// How to sample the boundary of one path draw or clip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Edges {
	/// Antialias the boundary using partial pixel coverage.
	#[default]
	Smooth,
	/// Use a hard winding test without antialiasing.
	Crisp,
}

/// An outline style prepared once for repeated strokes, including trimmed
/// versions of the path.
#[derive(Clone, Debug)]
pub struct PreparedStroke {
	stroke:     Arc<Stroke>,
	key:        u64,
	style_hash: u64,
}

impl PreparedStroke {
	/// Returns a conservative local-space bound of applying this stroke to
	/// `path`.
	pub fn bounds(&self, path: &Path) -> Rect {
		let s = &self.stroke;
		if !self.is_visible() {
			return Rect::default();
		}
		let cap = if s.line_cap == tiny_skia::LineCap::Square {
			std::f32::consts::SQRT_2
		} else {
			1.0
		};
		let join = match s.line_join {
			tiny_skia::LineJoin::Miter | tiny_skia::LineJoin::MiterClip => s.miter_limit,
			_ => 1.0,
		};
		path.bounds().outset(s.width * 0.5 * cap.max(join))
	}

	/// Returns the identity of this interned style, for comparing recorded
	/// strokes.
	pub const fn key(&self) -> u64 {
		self.key
	}

	pub(crate) fn is_visible(&self) -> bool {
		let width = self.stroke.width;
		width > 0.0 && width.is_finite()
	}

	pub(crate) const fn style_hash(&self) -> u64 {
		self.style_hash
	}
}

#[derive(Debug, Default)]
struct RenderPath {
	source:   OnceLock<Source>,
	prepared: Mutex<Vec<Prepared>>,
	styles:   Mutex<Vec<(StrokeStyle, PreparedStroke)>>,
}

#[derive(Debug)]
struct Source {
	outline: Option<tiny_skia::Path>,
	hash:    u64,
}

#[derive(Debug)]
struct Prepared {
	scale:  f32,
	stroke: Option<Arc<Stroke>>,
	edges:  Arc<[[Vec2; 2]]>,
}

fn render_path(path: &Path) -> &RenderPath {
	path.slot(RenderPath::default)
}

impl Source {
	fn new(path: &Path) -> Self {
		let outline = path.skia_outline();
		let mut hash = stencil_hash::hasher();
		for segment in outline.iter().flat_map(tiny_skia::Path::segments) {
			match segment {
				PathSegment::MoveTo(p) => {
					hash.write_u8(0);
					[p.x, p.y].feed(&mut hash);
				},
				PathSegment::LineTo(p) => {
					hash.write_u8(1);
					[p.x, p.y].feed(&mut hash);
				},
				PathSegment::QuadTo(a, b) => {
					hash.write_u8(2);
					[a.x, a.y, b.x, b.y].feed(&mut hash);
				},
				PathSegment::CubicTo(a, b, c) => {
					hash.write_u8(3);
					[a.x, a.y, b.x, b.y, c.x, c.y].feed(&mut hash);
				},
				PathSegment::Close => hash.write_u8(4),
			}
		}
		Self { outline, hash: hash.finish() }
	}
}

impl RenderPath {
	fn source(&self, path: &Path) -> &Source {
		self.source.get_or_init(|| Source::new(path))
	}

	fn edges(&self, path: &Path, scale: f32, stroke: Option<&PreparedStroke>) -> Arc<[[Vec2; 2]]> {
		// Round upward to quarter octaves: zoom reuse never sacrifices the
		// requested tolerance. Bound caches on long-lived, animated paths.
		let scale = 2.0_f32.powf((scale.max(1e-6).log2() * 4.0).ceil() / 4.0);
		let stroke = stroke.map(|s| &s.stroke);
		let mut cache = self.prepared.lock();
		if let Some(i) = cache
			.iter()
			.position(|p| p.scale == scale && p.stroke.as_ref() == stroke)
		{
			cache[i..].rotate_left(1);
			return cache.last().expect("promoted entry").edges.clone();
		}
		let edges = match &self.source(path).outline {
			Some(path) => prepare_edges(path, scale, stroke.map(Arc::as_ref)),
			None => Arc::from([]),
		};
		if cache.len() == 4 {
			cache.remove(0);
		}
		cache.push(Prepared { scale, stroke: stroke.cloned(), edges: edges.clone() });
		edges
	}
}

/// Interns a local stroke style so subsequent recordings can reuse its
/// prepared representation, even on a trimmed version of `path`.
pub fn prepare_stroke(path: &Path, stroke: &StrokeStyle) -> PreparedStroke {
	static NEXT: AtomicU64 = AtomicU64::new(1);
	let mut styles = render_path(path).styles.lock();
	if let Some(i) = styles.iter().position(|(s, _)| s == stroke) {
		styles[i..].rotate_left(1);
		return styles.last().expect("promoted entry").1.clone();
	}
	let mut hasher = stencil_hash::hasher();
	hasher.write_u32(stroke.width.to_bits());
	hasher.write_u32(stroke.miter_limit.to_bits());
	hasher.write_u8(stroke.cap as u8);
	hasher.write_u8(stroke.join as u8);
	match &stroke.dash {
		Some((intervals, offset)) => {
			hasher.write_u8(1);
			hasher.write_usize(intervals.len());
			for &v in intervals.iter() {
				hasher.write_u32(v.to_bits());
			}
			hasher.write_u32(offset.to_bits());
		},
		None => hasher.write_u8(0),
	}
	let style_hash = hasher.finish().max(1);
	let prepared = PreparedStroke {
		key: NEXT.fetch_add(1, Ordering::Relaxed),
		stroke: Arc::new(stroke.skia_stroke()),
		style_hash,
	};
	if styles.len() == 16 {
		styles.remove(0);
	}
	styles.push((stroke.clone(), prepared.clone()));
	prepared
}

pub fn path_hash(path: &Path) -> u64 {
	render_path(path).source(path).hash
}

/// Subpixel phases per axis of rasterized path atlas entries, `0.25` device px
/// apart.
pub const PATH_SUBPIXELS: u32 = 4;

/// Maximum pending path-atlas rasterizations queued per frame per canvas.
const MAX_PENDING_PATH_ATLAS: usize = 64;
/// Maximum unique visible path shapes tracked across two frames per canvas.
const MAX_SEEN_PATH_SHAPES: usize = 1024;

/// Shape identity (outline, stroke, fill rule, linear transform, scale) shared
/// across subpixel phases of a rasterized path.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PathShapeKey {
	curves: u64,
	stroke: u64,
	rule:   u8,
	linear: [u32; 4],
	scale:  u32,
}

/// Key for a rasterized monochrome path stored in the glyph atlas, including
/// its quantized device-pixel phase (`0..PATH_SUBPIXELS`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PathAtlasKey {
	shape: PathShapeKey,
	phase: [u8; 2],
}

impl PathAtlasKey {
	pub(crate) const fn shape(self) -> PathShapeKey {
		self.shape
	}
}

pub fn path_shape_key(
	path: &Path,
	rule: FillRule,
	stroke: Option<&PreparedStroke>,
	linear: Mat2,
	scale: f32,
) -> PathShapeKey {
	let canonical = |v: f32| (if v == 0.0 { 0.0 } else { v }).to_bits();
	PathShapeKey {
		curves: path_hash(path),
		stroke: stroke.map_or(0, PreparedStroke::style_hash),
		rule:   u8::from(stroke.is_none() && rule == FillRule::EvenOdd),
		linear: linear.to_cols_array().map(canonical),
		scale:  scale.to_bits(),
	}
}

pub const fn path_atlas_key(shape: PathShapeKey, phase: [u8; 2]) -> PathAtlasKey {
	PathAtlasKey { shape, phase }
}

/// Quantizes `transform.translation` (relative to `origin` at `scale`) into an
/// integer device-pixel offset and a subpixel phase in `0..PATH_SUBPIXELS`.
/// Returns `None` unless the translation lies exactly on the phase grid:
/// coverage counts discrete samples, so even the smallest shift of an edge
/// next to one would change the path when it promotes.
pub fn quantize_path_translation(
	translation: Vec2,
	origin: Vec2,
	scale: f32,
) -> Option<([i32; 2], [u8; 2])> {
	// In f64: f32 products round translations just off the grid onto it.
	let steps = |t: f32, o: f32| {
		let steps = (f64::from(t) - f64::from(o)) * f64::from(scale) * f64::from(PATH_SUBPIXELS);
		(steps.fract() == 0.0 && steps.abs() <= 4e7).then_some(steps as i32)
	};
	let x = steps(translation.x, origin.x)?;
	let y = steps(translation.y, origin.y)?;
	let n = PATH_SUBPIXELS as i32;
	Some(([x.div_euclid(n), y.div_euclid(n)], [x.rem_euclid(n) as u8, y.rem_euclid(n) as u8]))
}

#[derive(Debug)]
pub struct PathAtlasRequest {
	pub key:    PathAtlasKey,
	pub path:   Path,
	pub rule:   FillRule,
	pub stroke: Option<PreparedStroke>,
	pub linear: Mat2,
	pub scale:  f32,
	pub phase:  [u8; 2],
}

/// Per-canvas admission queue for small smooth paths entering the mono glyph
/// atlas. Only visibly drawn paths whose [`PathShapeKey`] repeats unchanged
/// across frames are queued for rasterization; offscreen and continuously
/// animating paths never occupy atlas slots.
#[derive(Debug, Default)]
pub struct PathAtlasQueue {
	seen_prev:  HashSet<PathShapeKey>,
	seen_curr:  HashSet<PathShapeKey>,
	seen_frame: u64,
	pending:    HashMap<PathAtlasKey, PathAtlasRequest>,
}

impl PathAtlasQueue {
	/// Advances the two-frame visibility window on a new frame (only after
	/// this canvas recorded visible paths) and drains queued promotions.
	pub(crate) fn begin_prepass(
		&mut self,
		frame: u64,
	) -> impl Iterator<Item = PathAtlasRequest> + '_ {
		if !self.seen_curr.is_empty() && self.seen_frame != frame {
			std::mem::swap(&mut self.seen_prev, &mut self.seen_curr);
			self.seen_curr.clear();
		}
		self.pending.drain().map(|(_, req)| req)
	}

	/// Records a visibly drawn cold path and queues rasterization once the
	/// same shape was already drawn visibly in an earlier frame.
	#[expect(clippy::too_many_arguments, reason = "a path draw's fields")]
	pub(crate) fn note_visible_miss(
		&mut self,
		key: PathAtlasKey,
		path: &Path,
		rule: FillRule,
		stroke: Option<&PreparedStroke>,
		linear: Mat2,
		scale: f32,
		phase: [u8; 2],
		frame: u64,
	) {
		let shape = key.shape();
		if self.seen_prev.contains(&shape) && self.pending.len() < MAX_PENDING_PATH_ATLAS {
			self.pending.entry(key).or_insert_with(|| PathAtlasRequest {
				key,
				path: path.clone(),
				rule,
				stroke: stroke.cloned(),
				linear,
				scale,
				phase,
			});
		}
		self.mark_seen(shape, frame);
	}

	/// Keeps a visibly drawn shape admitted across subpixel phase changes.
	pub(crate) fn mark_seen(&mut self, shape: PathShapeKey, frame: u64) {
		if self.seen_curr.len() < MAX_SEEN_PATH_SHAPES {
			self.seen_curr.insert(shape);
			self.seen_frame = frame;
		}
	}
}

pub struct RasterizedPath {
	pub ox:   i32,
	pub oy:   i32,
	pub w:    u32,
	pub h:    u32,
	pub data: Vec<u8>,
}

pub enum PathRaster {
	/// Covers nothing for certain: its draw can be dropped.
	Empty,
	Raster(RasterizedPath),
	/// Left to GPU path coverage.
	Skip,
}

/// Rasterizes `path` (optionally stroked) into an A8 mask with a 1-texel
/// transparent border on all four sides, shifted by quantized subpixel `phase`
/// (`0..PATH_SUBPIXELS`) in device px.
///
/// Evaluates the exact same [`Tiles`] bin structure, reference windings, and
/// 4×4 `edge_crossing_det` supersampling as GPU `path_cov`, so pixel coverage
/// does not change when a path promotes into the mono glyph atlas.
pub fn rasterize_path_mask(
	path: &Path,
	rule: FillRule,
	stroke: Option<&PreparedStroke>,
	linear: Mat2,
	scale: f32,
	phase: [u8; 2],
	max_dim: u32,
) -> PathRaster {
	if !scale.is_finite() || scale <= 0.0 || !linear.is_finite() || linear.determinant() == 0.0 {
		return PathRaster::Skip;
	}
	if let Some(s) = stroke
		&& !s.is_visible()
	{
		return PathRaster::Empty;
	}
	let eff_scale = scale * stretch(Affine2::from_mat2(linear));
	if !eff_scale.is_finite() || eff_scale <= 0.0 {
		return PathRaster::Skip;
	}
	let edges = render_path(path).edges(path, eff_scale, stroke);
	if edges.is_empty() {
		return PathRaster::Empty;
	}
	let mut tiles = Tiles::default();
	let Some(extent) = tiles.local(&edges, linear, scale) else {
		return PathRaster::Empty;
	};
	let off = DVec2::new(
		f64::from(phase[0]) / f64::from(PATH_SUBPIXELS),
		f64::from(phase[1]) / f64::from(PATH_SUBPIXELS),
	);
	let scale64 = f64::from(scale);
	let mut min_x = f64::INFINITY;
	let mut min_y = f64::INFINITY;
	let mut max_x = f64::NEG_INFINITY;
	let mut max_y = f64::NEG_INFINITY;
	for &[a, b] in &tiles.edges {
		let ta = a * scale64 + off;
		let tb = b * scale64 + off;
		min_x = min_x.min(ta.x).min(tb.x);
		min_y = min_y.min(ta.y).min(tb.y);
		max_x = max_x.max(ta.x).max(tb.x);
		max_y = max_y.max(ta.y).max(tb.y);
	}
	let max_dim = max_dim.min(128);
	// However thin, a path can straddle a sample and cover it, but at such
	// extents rounding decides whether it does.
	let extents = 1e-4..=f64::from(max_dim);
	if !extents.contains(&(max_x - min_x))
		|| !extents.contains(&(max_y - min_y))
		|| min_x.abs() > 1e7
		|| min_y.abs() > 1e7
	{
		return PathRaster::Skip;
	}
	let ox = min_x.floor() as i32;
	let oy = min_y.floor() as i32;
	let cw = (max_x.ceil() as i32 - ox) as u32;
	let ch = (max_y.ceil() as i32 - oy) as u32;
	if cw > max_dim || ch > max_dim {
		return PathRaster::Skip;
	}
	let t = off / scale64;
	let inv_scale = 1.0 / scale;
	let target_bounds = Rect::new(
		ox as f32 * inv_scale,
		oy as f32 * inv_scale,
		cw as f32 * inv_scale,
		ch as f32 * inv_scale,
	);
	let (origin, width, height) = lattice(extent, target_bounds, t, scale);
	tiles.bin(origin, width, height, scale);
	let corner = grid_corner(origin, t);

	let w = cw + 2;
	let h = ch + 2;
	let mut data = vec![0u8; (w * h) as usize];
	let evenodd = stroke.is_none() && rule == FillRule::EvenOdd;
	for py in 0..ch {
		let y = ((oy + py as i32) as f32 + 0.5) * inv_scale;
		let row = ((py + 1) * w + 1) as usize;
		for px in 0..cw {
			let x = ((ox + px as i32) as f32 + 0.5) * inv_scale;
			let cov = tiles.sample_cov(corner, Vec2::new(x, y), scale, evenodd);
			data[row + px as usize] = (cov * 255.0 + 0.5) as u8;
		}
	}
	PathRaster::Raster(RasterizedPath { ox, oy, w, h, data })
}

fn prepare_edges(path: &tiny_skia::Path, scale: f32, stroke: Option<&Stroke>) -> Arc<[[Vec2; 2]]> {
	let outline;
	let dashed;
	let path = if let Some(stroke) = stroke {
		let source = if let Some(dash) = &stroke.dash {
			dashed = path.dash(dash, scale);
			let Some(dashed) = &dashed else {
				return Arc::from([]);
			};
			dashed
		} else {
			path
		};
		outline = source.stroke(stroke, scale);
		let Some(outline) = &outline else {
			return Arc::from([]);
		};
		outline
	} else {
		path
	};
	flatten(path, 0.125 / scale).into()
}

#[cfg(test)]
pub fn path_edges(path: &Path, scale: f32, stroke: Option<&PreparedStroke>) -> Arc<[[Vec2; 2]]> {
	render_path(path).edges(path, scale, stroke)
}

/// Conservative maximum stretch, including shear and reflection.
pub fn stretch(transform: Affine2) -> f32 {
	let m = transform.matrix2;
	let a = m.x_axis.length_squared();
	let b = m.y_axis.length_squared();
	let c = m.x_axis.dot(m.y_axis);
	((a + b + ((a - b).powi(2) + 4.0 * c * c).sqrt()) * 0.5).sqrt()
}

fn edge(out: &mut Vec<[Vec2; 2]>, a: Vec2, b: Vec2) {
	if a != b {
		out.push([a, b]);
	}
}

fn cubic(out: &mut Vec<[Vec2; 2]>, p: [Vec2; 4], tolerance: f32, depth: u32) {
	// Control polygon deviation from the chord parameterization also catches
	// collinear curves that turn back, unlike distance-to-infinite-line tests.
	let e1 = p[1] - p[0].lerp(p[3], 1.0 / 3.0);
	let e2 = p[2] - p[0].lerp(p[3], 2.0 / 3.0);
	if depth == 32 || e1.length_squared().max(e2.length_squared()) <= tolerance * tolerance {
		edge(out, p[0], p[3]);
		return;
	}
	let a = p[0].lerp(p[1], 0.5);
	let b = p[1].lerp(p[2], 0.5);
	let c = p[2].lerp(p[3], 0.5);
	let d = a.lerp(b, 0.5);
	let e = b.lerp(c, 0.5);
	let f = d.lerp(e, 0.5);
	cubic(out, [p[0], a, d, f], tolerance, depth + 1);
	cubic(out, [f, e, c, p[3]], tolerance, depth + 1);
}

fn flatten(path: &tiny_skia::Path, tolerance: f32) -> Vec<[Vec2; 2]> {
	let mut edges = Vec::new();
	let mut first = Vec2::ZERO;
	let mut at = Vec2::ZERO;
	let mut open = false;
	let point = |p: tiny_skia::Point| Vec2::new(p.x, p.y);
	for segment in path.segments() {
		match segment {
			PathSegment::MoveTo(p) => {
				if open {
					edge(&mut edges, at, first);
				}
				first = point(p);
				at = first;
				open = true;
			},
			PathSegment::LineTo(p) => {
				let p = point(p);
				edge(&mut edges, at, p);
				at = p;
			},
			PathSegment::QuadTo(a, b) => {
				let a = point(a);
				let b = point(b);
				cubic(&mut edges, [at, at.lerp(a, 2.0 / 3.0), b.lerp(a, 2.0 / 3.0), b], tolerance, 0);
				at = b;
			},
			PathSegment::CubicTo(a, b, c) => {
				let c = point(c);
				cubic(&mut edges, [at, point(a), point(b), c], tolerance, 0);
				at = c;
			},
			PathSegment::Close => {
				edge(&mut edges, at, first);
				at = first;
				open = false;
			},
		}
	}
	if open {
		edge(&mut edges, at, first);
	}
	edges
}

/// A tile-local edge index plus reference winding. The shader traces a finite
/// ray from the reference to the fragment, never a ray across the whole path.
/// A grid bin holding more than [`MAX_BIN_EDGES`] edges is split into a finer
/// grid of sub-bins, and a sub-bin still over the cap again, up to
/// [`MAX_BIN_SPLITS`] levels (see [`Tiles::split`]), so no bin's list exceeds
/// the cap. Bins are built relative to the transform's translation, so that
/// a moved path can reuse them (see [`TileCache`]).
#[derive(Debug, Default)]
pub struct Tiles {
	/// Target bounds of what the bins draw.
	#[cfg(test)]
	pub bounds:     Rect,
	/// Target corner of the grid.
	#[cfg(test)]
	pub corner:     Vec2,
	pub size:       f32,
	pub width:      usize,
	pub height:     usize,
	/// Bins in use: the `width * height` grid row by row, then the sub-bins
	/// of each split bin, row by row.
	pub count:      usize,
	/// Edges under the transform's linear part: relative to its translation.
	pub edges:      Vec<[DVec2; 2]>,
	pub tile_edges: Vec<[Vec2; 2]>,
	/// Indices into `tile_edges` by bin; lists past `count` are scratch kept
	/// for their allocations.
	pub bins:       Vec<Vec<u32>>,
	/// Bin-local reference point and its winding, by bin.
	pub references: Vec<[f32; 3]>,
	/// Subdivision factor (0: not split) and first sub-bin, by bin.
	pub splits:     Vec<[u32; 2]>,
	rows:           Vec<Vec<usize>>,
	crossings:      Vec<(f64, i32)>,
	/// Candidate sub-bin lists (indices into `edges`) of the bin being split.
	parts:          Vec<Vec<u32>>,
	/// Indices into `edges` of the bin being split.
	parent:         Vec<u32>,
	/// Bins over the cap waiting to split, last first.
	crowded:        Vec<Crowded>,
	/// Indices into `edges` of the `crowded` bins, each one's range after
	/// those of the bins queued before it.
	crowded_edges:  Vec<u32>,
	/// References of the sub-bins of the bin being split.
	anchors:        Vec<Anchor>,
	/// Squared distance and source index for an overfull sample cell.
	ranked:         Vec<(f64, u32)>,
	/// Candidates of two neighboring sub-bins, each once (indices into
	/// `edges`).
	near:           Vec<u32>,
	/// By index into `edges`: listed in `near` already. All false between
	/// uses.
	listed:         Vec<bool>,
}

/// A sub-bin's reference while its bin splits ([`Tiles::split`]).
#[derive(Clone, Copy, Debug)]
struct Anchor {
	/// The reference point.
	at:      DVec2,
	/// Winding change from the split bin's reference to it.
	crossed: i32,
	/// Farther from every edge than the shader's f32 test can mistake.
	clear:   bool,
}

/// A bin over [`MAX_BIN_EDGES`] waiting for [`Tiles::split`].
#[derive(Debug)]
struct Crowded {
	/// Index of its record.
	bin:    usize,
	/// Top-left corner.
	origin: DVec2,
	/// Side length.
	size:   f32,
	/// Splits above it, 0 for a grid bin.
	depth:  u32,
	/// Its range of `crowded_edges`.
	edges:  Range<usize>,
}

/// Squared distance from `p` to the segment `e`.
fn seg_dist_sq(p: DVec2, e: [DVec2; 2]) -> f64 {
	let a = e[0];
	let ab = e[1] - a;
	let t = ((p - a).dot(ab) / ab.length_squared().max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
	(p - (a + t * ab)).length_squared()
}

/// Winding change from `from` to `to` across `list` (indices into `edges`),
/// by the half-open rules of the shader's `edge_crossing`: chained segments
/// count every crossing once.
fn trace(edges: &[[DVec2; 2]], list: &[u32], from: DVec2, to: DVec2) -> i32 {
	let ray = to - from;
	let mut winding = 0;
	for &i in list {
		let e = edges[i as usize];
		let a = e[0] - from;
		let b = e[1] - from;
		let na = ray.perp_dot(a);
		let nb = ray.perp_dot(b);
		if (na <= 0.0 && nb > 0.0) || (nb <= 0.0 && na > 0.0) {
			let t = a.perp_dot(b - a) / (nb - na);
			if t > 0.0 && t <= 1.0 {
				winding += if nb > na { -1 } else { 1 };
			}
		}
	}
	winding
}

/// Clip before narrowing to f32: subtracting huge unbounded endpoints in a
/// fragment loses the small cross products that determine local winding.
fn tile_edge(e: [DVec2; 2], origin: DVec2, size: f64, pad: f64) -> Option<[Vec2; 2]> {
	let (ea, eb) = (e[0], e[1]);
	let delta = eb - ea;
	let mut lo = 0.0_f64;
	let mut hi = 1.0_f64;
	for axis in 0..2 {
		let min = origin[axis] - pad;
		let max = origin[axis] + size + pad;
		if delta[axis] == 0.0 {
			if ea[axis] < min || ea[axis] > max {
				return None;
			}
		} else {
			let a = (min - ea[axis]) / delta[axis];
			let b = (max - ea[axis]) / delta[axis];
			lo = lo.max(a.min(b));
			hi = hi.min(a.max(b));
			if lo > hi {
				return None;
			}
		}
	}
	Some([
		Vec2::new(
			(delta[0].mul_add(lo, ea[0]) - origin.x) as f32,
			(delta[1].mul_add(lo, ea[1]) - origin.y) as f32,
		),
		Vec2::new(
			(delta[0].mul_add(hi, ea[0]) - origin.x) as f32,
			(delta[1].mul_add(hi, ea[1]) - origin.y) as f32,
		),
	])
}

/// Side of a grid bin in device px.
const TILE_PX: f32 = 32.0;

/// Where bins with padded local `extent` land under translation `t`: on the
/// target, clipped to `visible` (empty: nothing visible). Intersects in f64
/// before narrowing: a far-offscreen edge must not erase a viewport-sized
/// span through cancellation.
fn place(extent: DRect, t: DVec2, visible: Rect) -> Rect {
	let lo = (t + extent.origin()).max(visible.origin().as_dvec2());
	let hi = (t + extent.max()).min(visible.max().as_dvec2());
	Rect::from_origin_size(lo.as_vec2(), Size::from((hi - lo).as_vec2()))
}

/// The tiles of an outline's own grid that `bounds` (its target bounds
/// under translation `t`) meets: the corner of the first relative to the
/// translation, and their columns and rows. The grid starts at the corner
/// of the outline's padded local `extent`, wherever the translation puts
/// it, so the same tiles hold the same edges however the outline is moved,
/// and its bins are reused at any translation. The shader's grid corner
/// ([`grid_corner`]) is that corner as an `f32`: what it draws lies within half
/// an `f32` step of the bins, far inside the device px each bin's edges
/// reach past it.
fn lattice(extent: DRect, bounds: Rect, t: DVec2, scale: f32) -> (DVec2, usize, usize) {
	let size = f64::from(TILE_PX / scale);
	// The first tile and the tile count between two offsets from the grid's
	// corner.
	let span = |from: f64, to: f64| {
		let first = (from / size).floor().max(0.0);
		let end = (to / size).ceil().max(first + 1.0);
		(first, (end - first) as usize)
	};
	let origin = extent.origin();
	let left = t.x + origin.x;
	let top = t.y + origin.y;
	let (x, width) = span(f64::from(bounds.x) - left, f64::from(bounds.right()) - left);
	let (y, height) = span(f64::from(bounds.y) - top, f64::from(bounds.bottom()) - top);
	(origin + DVec2::new(x, y) * size, width, height)
}

/// The target corner the shader reads for a grid whose corner relative to
/// translation `t` is `origin`.
fn grid_corner(origin: DVec2, t: DVec2) -> Vec2 {
	(t + origin).as_vec2()
}

impl Tiles {
	#[cfg(test)]
	pub fn new(edges: &[[Vec2; 2]], transform: Affine2, visible: Rect, scale: f32) -> Option<Self> {
		let mut tiles = Self::default();
		let extent = tiles.local(edges, transform.matrix2, scale)?;
		let t = transform.translation.as_dvec2();
		let bounds = place(extent, t, visible);
		if bounds.is_empty() {
			return None;
		}
		let (origin, width, height) = lattice(extent, bounds, t, scale);
		tiles.bin(origin, width, height, scale);
		tiles.bounds = bounds;
		tiles.corner = grid_corner(origin, t);
		Some(tiles)
	}

	/// Bins the edges [`Self::local`] filled last into the `width` by
	/// `height` grid with corner `origin` relative to the translation (what
	/// [`lattice`] returns for the target bounds). Reuses renderer-owned
	/// scratch, including each bin's edge allocation, across differently sized
	/// paths and successive frames. The bins are a function of the edges,
	/// `origin`, `width`, `height` and `scale`, never of the translation
	/// itself.
	fn bin(&mut self, origin: DVec2, width: usize, height: usize, scale: f32) {
		self.tile_edges.clear();
		self.references.clear();
		let transformed = &self.edges;
		let pad = 1.0 / f64::from(scale);
		let size = TILE_PX / scale;
		if self.bins.len() < width * height {
			self.bins.resize_with(width * height, Vec::new);
		}
		if self.rows.len() < height {
			self.rows.resize_with(height, Vec::new);
		}
		let bins = &mut self.bins[..width * height];
		let rows = &mut self.rows[..height];
		for bin in bins.iter_mut() {
			bin.clear();
		}
		for row in rows.iter_mut() {
			row.clear();
		}
		let size64 = f64::from(size);
		let (bx, by) = (origin.x, origin.y);
		for (i, e) in transformed.iter().enumerate() {
			let (ya, yb) = (e[0].y, e[1].y);
			let lo = ya.min(yb);
			let hi = ya.max(yb);
			let y0 = (((lo - pad - by) / size64).floor() as isize).max(0) as usize;
			let y1 = (((hi + pad - by) / size64).floor() as isize).min(height as isize - 1);
			if y1 < y0 as isize {
				continue;
			}
			for y in y0..=y1 as usize {
				rows[y].push(i);
				let origin_y = by + y as f64 * size64;
				let top = origin_y - pad;
				let bottom = top + size64 + 2.0 * pad;
				let (a, b) = if ya == yb {
					(e[0].x, e[1].x)
				} else {
					let t0 = ((top - ya) / (yb - ya)).clamp(0.0, 1.0);
					let t1 = ((bottom - ya) / (yb - ya)).clamp(0.0, 1.0);
					((e[1].x - e[0].x).mul_add(t0, e[0].x), (e[1].x - e[0].x).mul_add(t1, e[0].x))
				};
				let x0 = (((a.min(b) - pad - bx) / size64).floor() as isize).max(0) as usize;
				let x1 = (((a.max(b) + pad - bx) / size64).floor() as isize).min(width as isize - 1);
				if x1 >= x0 as isize {
					for x in x0..=x1 as usize {
						bins[y * width + x].push(i as u32);
					}
				}
			}
		}
		let references = &mut self.references;
		let crossings = &mut self.crossings;
		for (y, row) in rows.iter().enumerate() {
			let origin_y = by + y as f64 * size64;
			let mut local_y = 0.618034 * size;
			let mut ry = origin_y + f64::from(local_y);
			// References use the same tile-local f32 position as the shader.
			while row
				.iter()
				.any(|&i| transformed[i][0].y == ry || transformed[i][1].y == ry)
			{
				local_y = local_y.next_up();
				ry = origin_y + f64::from(local_y);
			}
			crossings.clear();
			for &i in row {
				let e = transformed[i];
				let (ya, yb) = (e[0].y, e[1].y);
				if (ya <= ry && ry < yb) || (yb <= ry && ry < ya) {
					let x = (e[1].x - e[0].x).mul_add((ry - ya) / (yb - ya), e[0].x);
					crossings.push((x, if yb > ya { 1 } else { -1 }));
				}
			}
			crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
			let mut winding = 0i32;
			let mut cursor = 0;
			for x in 0..width {
				let origin_x = bx + x as f64 * size64;
				let mut local_x = 0.381966 * size;
				let mut rx = origin_x + f64::from(local_x);
				// One sweep supplies all reference windings in this row.
				while cursor < crossings.len() && crossings[cursor].0 <= rx {
					if crossings[cursor].0 == rx {
						local_x = local_x.next_up();
						rx = origin_x + f64::from(local_x);
					}
					winding -= crossings[cursor].1;
					cursor += 1;
				}
				references.push([local_x, local_y, winding as f32]);
			}
		}
		self.size = size;
		self.width = width;
		self.height = height;
		self.count = width * height;
		self.splits.clear();
		self.splits.resize(self.count, [0, 0]);
		self.crowded.clear();
		self.crowded_edges.clear();
		// Only leaves need clipped geometry. A split bin passes source
		// indices to its children without uploading an unused copy.
		for (i, bin) in bins.iter_mut().enumerate() {
			if bin.is_empty() {
				continue;
			}
			let corner = origin + DVec2::new((i % width) as f64, (i / width) as f64) * size64;
			if bin.len() > MAX_BIN_EDGES as usize {
				let start = self.crowded_edges.len();
				self.crowded_edges.append(bin);
				self.crowded.push(Crowded {
					bin:    i,
					origin: corner,
					size:   self.size,
					depth:  0,
					edges:  start..self.crowded_edges.len(),
				});
				continue;
			}
			let mut kept = 0;
			for j in 0..bin.len() {
				let source = transformed[bin[j] as usize];
				if let Some(edge) = tile_edge(source, corner, size64, pad) {
					bin[kept] = self.tile_edges.len() as u32;
					self.tile_edges.push(edge);
					kept += 1;
				}
			}
			bin.truncate(kept);
		}
		while let Some(crowded) = self.crowded.pop() {
			self.split(crowded, pad);
		}
	}

	/// Fills `edges` with `source` under `linear` and returns their bounds
	/// padded by a device px; `None` when there are none or some are not
	/// finite.
	fn local(&mut self, source: &[[Vec2; 2]], linear: Mat2, scale: f32) -> Option<DRect> {
		self.edges.clear();
		let mut min = DVec2::splat(f64::INFINITY);
		let mut max = DVec2::splat(f64::NEG_INFINITY);
		let m = linear.to_cols_array().map(f64::from);
		let point = |x: f32, y: f32| {
			DVec2::new(
				m[0] * f64::from(x) + m[2] * f64::from(y),
				m[1] * f64::from(x) + m[3] * f64::from(y),
			)
		};
		for e in source {
			let a = point(e[0].x, e[0].y);
			let b = point(e[1].x, e[1].y);
			if !a.is_finite() || !b.is_finite() {
				return None;
			}
			min = min.min(a).min(b);
			max = max.max(a).max(b);
			self.edges.push([a, b]);
		}
		if self.edges.is_empty() {
			return None;
		}
		let pad = 1.0 / f64::from(scale);
		Some(DRect::from_corners(min - DVec2::splat(pad), max + DVec2::splat(pad)))
	}

	/// Appends the bins in use to `out` as the data rows `path_cov` reads,
	/// and returns the row of the block its edge lists start at. Two header
	/// rows: `[0, 0, bin size, columns]`, `[rows, 0, 0, 0]` ([`head`] fills
	/// in where the grid lands and how it fills); two record rows per bin;
	/// the tile-local edges; then the edge lists, four indices per row (an
	/// unused tail is zero). A bin's records are `[edge list, count,
	/// reference.xy]`, `[winding, 0, 0, 0]`, or for a bin split into `k`x`k`
	/// sub-bins (whose records follow the grid's, and may split again),
	/// `[first sub-bin record, 0, 0, 0]`, `[0, k, 0, 0]`. Interior bins carry
	/// only a winding number, and no list holds more than [`MAX_BIN_EDGES`]
	/// edges. Rows are named by their index in `out` ([`relocate`] moves a
	/// block).
	fn encode(&self, out: &mut Vec<[f32; 4]>) -> usize {
		let base = out.len();
		out.push([0.0, 0.0, self.size, self.width as f32]);
		out.push([self.height as f32, 0.0, 0.0, 0.0]);
		let records = out.len();
		out.resize(records + self.count * 2, [0.0; 4]);
		let edge_base = out.len() as u32;
		out.extend_from_slice(bytemuck::cast_slice::<[Vec2; 2], [f32; 4]>(&self.tile_edges));
		let lists = out.len() - base;
		let bins = self.bins[..self.count].iter().zip(&self.references);
		for (i, (bin, reference)) in bins.enumerate() {
			let [factor, first] = self.splits[i];
			if factor > 0 {
				out[records + 2 * i] =
					[f32::from_bits((records + 2 * first as usize) as u32), 0.0, 0.0, 0.0];
				out[records + 2 * i + 1] = [0.0, factor as f32, 0.0, 0.0];
				continue;
			}
			let indices = out.len();
			// Four indices per row; endpoints are clipped and tile-relative.
			for chunk in bin.chunks(4) {
				let mut row = [0.0; 4];
				for (dst, &src) in row.iter_mut().zip(chunk) {
					*dst = f32::from_bits(edge_base + src);
				}
				out.push(row);
			}
			out[records + 2 * i] =
				[f32::from_bits(indices as u32), bin.len() as f32, reference[0], reference[1]];
			out[records + 2 * i + 1] = [reference[2], 0.0, 0.0, 0.0];
		}
		lists
	}

	/// Splits `crowded` into the coarsest grid of 2x2, 4x4 or 8x8 sub-bins
	/// holding at most [`MAX_BIN_EDGES`] edges each, appended after the bins
	/// in use. Each sub-bin's reference winding is the parent's plus the
	/// crossings on the way from the parent's reference: counted from the
	/// reference of the sub-bin before or above it across the candidates of
	/// the two (all a segment inside them can cross) when both references
	/// lie clear of every edge, else across every edge of the parent. Either
	/// way it is the winding at the reference. On the last split the shader
	/// looks up each sample separately, so only the grid, not every cell,
	/// needs to reach a pixel past the bin. A cell still over the cap
	/// keeps the [`MAX_BIN_EDGES`] edges nearest its reference point.
	fn split(&mut self, crowded: Crowded, pad: f64) {
		let cap = MAX_BIN_EDGES as usize;
		let Crowded { bin, origin, size: parent_size, depth, edges } = crowded;
		// The last queued range is the tail: every bin queued after this one
		// has split and released its range.
		self.parent.clear();
		self
			.parent
			.extend_from_slice(&self.crowded_edges[edges.clone()]);
		self.crowded_edges.truncate(edges.start);
		if self.parts.len() < 64 {
			self.parts.resize_with(64, Vec::new);
		}
		let [rx, ry, winding] = self.references[bin];
		let from = origin + DVec2::new(f64::from(rx), f64::from(ry));
		let samples = depth + 1 == MAX_BIN_SPLITS;
		// Only a 4 px bin reaches the last split. Keep its full 1 px
		// sampling border (including projected clips) around the grid,
		// with just enough overlap between cells for f32 rounding at seams.
		let border = if samples { parent_size * 0.25 } else { 0.0 };
		let origin = origin - DVec2::splat(f64::from(border));
		let pad = if samples { pad / 1024.0 } else { pad };
		let mut factor = 1;
		let mut size = parent_size + 2.0 * border;
		'refine: while factor < 8 {
			factor *= 2;
			size *= 0.5;
			let sub = f64::from(size);
			let cell = |v: f64| ((v / sub).floor().max(0.0) as usize).min(factor - 1);
			let parts = &mut self.parts[..factor * factor];
			for part in parts.iter_mut() {
				part.clear();
			}
			for &i in &self.parent {
				let e = self.edges[i as usize];
				let lo = e[0].min(e[1]) - DVec2::splat(pad) - origin;
				let hi = e[0].max(e[1]) + DVec2::splat(pad) - origin;
				let (x0, x1) = (cell(lo.x), cell(hi.x));
				let (y0, y1) = (cell(lo.y), cell(hi.y));
				for y in y0..=y1 {
					for x in x0..=x1 {
						let corner = origin + DVec2::new(x as f64, y as f64) * sub;
						if tile_edge(e, corner, sub, pad).is_some() {
							let part = &mut parts[y * factor + x];
							part.push(i);
							if factor < 8 && part.len() > cap {
								continue 'refine;
							}
						}
					}
				}
			}
			break;
		}
		let first = self.count;
		self.count += factor * factor;
		if self.bins.len() < self.count {
			self.bins.resize_with(self.count, Vec::new);
		}
		self.references.resize(self.count, [0.0; 3]);
		self.splits.resize(self.count, [0, 0]);
		self.splits[bin] = [factor as u32, first as u32];
		let sub = f64::from(size);
		let corner_of =
			|j: usize| origin + DVec2::new((j % factor) as f64, (j / factor) as f64) * sub;
		if self.listed.len() < self.edges.len() {
			self.listed.resize(self.edges.len(), false);
		}
		// References first, while every sub-bin's candidates are whole.
		self.anchors.clear();
		for j in 0..factor * factor {
			let corner = corner_of(j);
			let at = |local: Vec2| corner + local.as_dvec2();
			// Keep the reference off every edge, where the shader's f32 test
			// could put it on the other side. Only the sub-bin's candidates
			// come that near: every other edge stays `pad` away from it.
			let mut local = Vec2::new(0.381966 * size, 0.618034 * size);
			let mut clear = false;
			for _ in 0..16 {
				let point = at(local);
				clear = self.parts[j]
					.iter()
					.all(|&i| seg_dist_sq(point, self.edges[i as usize]) > sub * sub * 1e-8);
				if clear {
					break;
				}
				local.x += 0.01 * size;
			}
			let to = at(local);
			let mut link = None;
			if clear {
				if j % factor > 0 && self.anchors[j - 1].clear {
					link = Some(j - 1);
				} else if j >= factor && self.anchors[j - factor].clear {
					link = Some(j - factor);
				}
			}
			let crossed = match link {
				Some(k) => {
					self.near.clear();
					self.near.extend_from_slice(&self.parts[k]);
					for &i in &self.parts[k] {
						self.listed[i as usize] = true;
					}
					let listed = &self.listed;
					self.near.extend(
						self.parts[j]
							.iter()
							.copied()
							.filter(|&i| !listed[i as usize]),
					);
					for &i in &self.parts[k] {
						self.listed[i as usize] = false;
					}
					let neighbor = self.anchors[k];
					neighbor.crossed + trace(&self.edges, &self.near, neighbor.at, to)
				},
				None => trace(&self.edges, &self.parent, from, to),
			};
			self.anchors.push(Anchor { at: to, crossed, clear });
			self.references[first + j] = [local.x, local.y, winding + crossed as f32];
		}
		for j in 0..factor * factor {
			let corner = corner_of(j);
			let list = &mut self.bins[first + j];
			list.clear();
			let part = &mut self.parts[j];
			if part.len() > cap {
				if !samples {
					let start = self.crowded_edges.len();
					self.crowded_edges.append(part);
					self.crowded.push(Crowded {
						bin: first + j,
						origin: corner,
						size,
						depth: depth + 1,
						edges: start..self.crowded_edges.len(),
					});
					continue;
				}
				// Only edges near the reference cross its rays to the
				// sub-bin's samples.
				let reference = self.anchors[j].at;
				self.ranked.clear();
				self.ranked.extend(
					part
						.iter()
						.map(|&i| (seg_dist_sq(reference, self.edges[i as usize]), i)),
				);
				let (nearest, ..) = self
					.ranked
					.select_nth_unstable_by(cap, |a, b| a.0.total_cmp(&b.0));
				part.clear();
				part.extend(nearest.iter().map(|&(_, i)| i));
			}
			for &i in part.iter() {
				if let Some(edge) = tile_edge(self.edges[i as usize], corner, sub, pad) {
					list.push(self.tile_edges.len() as u32);
					self.tile_edges.push(edge);
				}
			}
		}
	}

	/// Evaluates 4×4 antialiased coverage at `p` using the exact same bin
	/// traversal, reference winding, and `edge_crossing_det` math as GPU
	/// `path_cov` (`shaders/common.wgsl`).
	fn sample_cov(&self, corner: Vec2, p: Vec2, scale: f32, evenodd: bool) -> f32 {
		let rel = p - corner;
		let cell = (rel / self.size).floor();
		if cell.x < 0.0
			|| cell.y < 0.0
			|| cell.x as usize >= self.width
			|| cell.y as usize >= self.height
		{
			return 0.0;
		}
		let mut bin = cell.y as usize * self.width + cell.x as usize;
		let mut local = rel - cell * self.size;
		let mut size = self.size;
		let radius = 0.5 / scale;
		for depth in 0..MAX_BIN_SPLITS {
			let [factor, first] = self.splits[bin];
			if factor == 0 {
				break;
			}
			if depth + 1 == MAX_BIN_SPLITS {
				return self.sample_split_cov(first, factor, size, local, radius, evenodd);
			}
			size /= factor as f32;
			let sub = (local / size)
				.floor()
				.clamp(Vec2::ZERO, Vec2::splat(factor as f32 - 1.0));
			bin = first as usize + sub.y as usize * factor as usize + sub.x as usize;
			local -= sub * size;
		}
		let reference = self.references[bin];
		let initial = reference[2] as i32;
		let list = &self.bins[bin];
		let count = list.len().min(MAX_BIN_EDGES as usize);
		if count == 0 {
			return path_inside_cov(initial, evenodd);
		}
		let r = Vec2::new(reference[0], reference[1]);
		let ray = local - r;
		let mut winding = initial;
		let mut distance2 = 1e30_f32;
		for &idx in &list[..count] {
			let e = self.tile_edges[idx as usize];
			let delta = e[1] - e[0];
			let t = ((local - e[0]).dot(delta) / delta.dot(delta).max(1e-30)).clamp(0.0, 1.0);
			let d = local - (e[0] + delta * t);
			distance2 = distance2.min(d.dot(d));
			winding += edge_crossing_cpu(e[0] - r, e[1] - r, ray);
		}
		if distance2 > 2.0 * radius * radius {
			return path_inside_cov(winding, evenodd);
		}
		let offsets = [-0.75 * radius, -0.25 * radius, 0.25 * radius, 0.75 * radius];
		let bound_r = 0.76 * radius;
		let mut coverage = 0.0_f32;
		for &oy in &offsets {
			let mut w = [initial; 4];
			for &idx in &list[..count] {
				let e = self.tile_edges[idx as usize];
				let a = e[0] - r;
				let b = e[1] - r;
				let na0 = ray.perp_dot(a);
				let nb0 = ray.perp_dot(b);
				let ma = bound_r * (a.x.abs() + a.y.abs()) + 1e-5;
				let mb = bound_r * (b.x.abs() + b.y.abs()) + 1e-5;
				if (na0 > ma && nb0 > mb) || (na0 < -ma && nb0 < -mb) {
					continue;
				}
				let det = a.perp_dot(b - a);
				if na0 < -ma && nb0 > mb && det > 0.0 && det <= (nb0 - mb) - (na0 + ma) {
					for wi in &mut w {
						*wi -= 1;
					}
					continue;
				}
				if na0 > ma && nb0 < -mb && det < 0.0 && det >= (nb0 + mb) - (na0 - ma) {
					for wi in &mut w {
						*wi += 1;
					}
					continue;
				}
				for (col, &ox) in offsets.iter().enumerate() {
					w[col] += edge_crossing_det_cpu(a, b, det, local + Vec2::new(ox, oy) - r);
				}
			}
			for wi in w {
				coverage += path_inside_cov(wi, evenodd);
			}
		}
		coverage / 16.0
	}

	fn sample_split_cov(
		&self,
		first: u32,
		split: u32,
		size: f32,
		local: Vec2,
		radius: f32,
		evenodd: bool,
	) -> f32 {
		let cell_size = size * 1.5 / split as f32;
		let center = local + Vec2::splat(size * 0.25);
		let mut coverage = 0.0_f32;
		for i in 0..16u32 {
			let offset =
				(Vec2::new((i % 4) as f32, (i / 4) as f32) * 0.5 - Vec2::splat(0.75)) * radius;
			let point = center + offset;
			let cell = (point / cell_size)
				.floor()
				.clamp(Vec2::ZERO, Vec2::splat(split as f32 - 1.0));
			let bin = first as usize + cell.y as usize * split as usize + cell.x as usize;
			let reference = self.references[bin];
			let r = Vec2::new(reference[0], reference[1]);
			let mut winding = reference[2] as i32;
			let sample_local = point - cell * cell_size;
			let ray = sample_local - r;
			let list = &self.bins[bin];
			for &idx in &list[..list.len().min(MAX_BIN_EDGES as usize)] {
				let e = self.tile_edges[idx as usize];
				winding += edge_crossing_cpu(e[0] - r, e[1] - r, ray);
			}
			coverage += path_inside_cov(winding, evenodd);
		}
		coverage / 16.0
	}

	/// The bin holding `p` and `p` relative to that bin's corner, found as
	/// `path_cov` finds them.
	#[cfg(test)]
	fn leaf(&self, p: Vec2) -> (usize, Vec2) {
		let rel = p - self.corner;
		let cell = (rel / self.size).floor();
		let mut bin = cell.y as usize * self.width + cell.x as usize;
		let mut local = rel - cell * self.size;
		let mut size = self.size;
		for depth in 0..MAX_BIN_SPLITS {
			let [factor, first] = self.splits[bin];
			if factor == 0 {
				break;
			}
			if depth + 1 == MAX_BIN_SPLITS {
				local += Vec2::splat(size * 0.25);
				size *= 1.5;
			}
			size /= factor as f32;
			let sub = (local / size)
				.floor()
				.clamp(Vec2::ZERO, Vec2::splat(factor as f32 - 1.0));
			bin = first as usize + sub.y as usize * factor as usize + sub.x as usize;
			local -= sub * size;
		}
		(bin, local)
	}
}

/// CPU mirror of `edge_crossing` in `shaders/common.wgsl`.
#[inline]
fn edge_crossing_cpu(a: Vec2, b: Vec2, ray: Vec2) -> i32 {
	let na = ray.perp_dot(a);
	let nb = ray.perp_dot(b);
	if (na <= 0.0 && nb > 0.0) || (nb <= 0.0 && na > 0.0) {
		let t = a.perp_dot(b - a) / (nb - na);
		if t > 0.0 && t <= 1.0 {
			return if nb > na { -1 } else { 1 };
		}
	}
	0
}

/// CPU mirror of `edge_crossing_det` in `shaders/common.wgsl`.
#[inline]
fn edge_crossing_det_cpu(a: Vec2, b: Vec2, det: f32, ray: Vec2) -> i32 {
	let na = ray.perp_dot(a);
	let nb = ray.perp_dot(b);
	if (na <= 0.0 && nb > 0.0) || (nb <= 0.0 && na > 0.0) {
		let d = nb - na;
		if (d > 0.0 && det > 0.0 && det <= d) || (d < 0.0 && det < 0.0 && det >= d) {
			return if nb > na { -1 } else { 1 };
		}
	}
	0
}

/// CPU mirror of `path_inside` in `shaders/common.wgsl`.
#[inline]
const fn path_inside_cov(winding: i32, evenodd: bool) -> f32 {
	if evenodd {
		(winding.unsigned_abs() % 2) as f32
	} else if winding != 0 {
		1.0
	} else {
		0.0
	}
}

/// Path placements a canvas keeps rows for at most.
const CACHED_GRIDS: usize = 4096;
/// Bytes of cached rows past which no new placement is cached.
const CACHED_BYTES: usize = 8 << 20;
/// Plans a placement stays cached unused while the cache is within
/// [`KEEP_GRIDS`] and [`KEEP_BYTES`]: an animation cycling through a few
/// transforms (a breathing pet) finds its rows again; past them only the
/// latest plans' that fit stay ([`TileCache::horizon`]).
const KEEP_PLANS: u64 = 256;
/// Placements (and outlines) past which those drawn longest ago go.
const KEEP_GRIDS: usize = 3072;
/// Bytes of cached rows past which those drawn longest ago go.
const KEEP_BYTES: usize = 2 << 20;
const _: () = assert!(KEEP_GRIDS < CACHED_GRIDS && KEEP_BYTES < CACHED_BYTES);
/// Plans between two sweeps for what [`KEEP_PLANS`] plans left unused,
/// while the cache is within [`KEEP_GRIDS`] and [`KEEP_BYTES`].
const SWEEP_PLANS: u64 = 16;
/// Evicted row buffers kept for their allocations.
const SPARE_GRIDS: usize = 32;
/// Largest evicted row buffer kept for its allocation.
const SPARE_BYTES: usize = 64 << 10;
/// Strokes a cache tells apart at a time ([`Strokes::token`]).
const STROKES: usize = 64;

/// Moves the row indices of a block [`Tiles::encode`] wrote (`bins` bins,
/// edge lists from row `lists`) from a block starting at data row `from` to
/// one starting at `to`. Each index occupies a full u32 lane of the row.
fn relocate(rows: &mut [[f32; 4]], bins: usize, lists: usize, from: usize, to: usize) {
	let moved = |index: f32| f32::from_bits((index.to_bits() as usize - from + to) as u32);
	let (records, _) = rows[2..2 + 2 * bins].as_chunks_mut::<2>();
	for [record, _] in records {
		record[0] = moved(record[0]);
	}
	// A list row's unused tail is zero; no row index of a block is.
	for index in rows[lists..].as_flattened_mut() {
		if index.to_bits() != 0 {
			*index = moved(*index);
		}
	}
}

/// Completes the header rows of a block [`Tiles::encode`] wrote: the grid's
/// target `corner` and how its winding fills.
fn head(rows: &mut [[f32; 4]], corner: Vec2, rule: FillRule, antialias: bool) {
	let flag = |on: bool| f32::from(u8::from(on));
	rows[0][0] = corner.x;
	rows[0][1] = corner.y;
	rows[1][1] = flag(rule == FillRule::EvenOdd);
	rows[1][2] = flag(antialias);
}

/// Rows of the paths a canvas drew lately (see [`TileCache::begin`]): a
/// path drawn again costs two lookups and one copy of its rows. An outline
/// is known by its path's curves (compared, so an equal path built again
/// is the same outline), its stroke (by value), the linear part of the
/// transform and the scale: all its flattened edges and their bounds depend
/// on. A placement adds which tiles of the outline's own grid are drawn
/// ([`lattice`]): their corner relative to the translation and their
/// columns and rows, all a fresh [`Tiles::bin`] depends on besides, so
/// reused rows are exactly the ones it would encode; nothing else can
/// invalidate an entry. The grid moves with the translation, so a path
/// drawn again anywhere (the same icon down a list, a shape moved by a
/// fraction of a px every frame) is the same placement while the support
/// rect shows the same tiles of it; a path scrolled across the rect's edge
/// prepares again once per tile that comes into view. Entries unused for
/// [`KEEP_PLANS`] plans
/// go, and past [`KEEP_GRIDS`] or [`KEEP_BYTES`] those drawn longest ago
/// ([`TileCache::horizon`]); placements past [`CACHED_GRIDS`] or
/// [`CACHED_BYTES`] are binned straight into the data, uncached.
#[derive(Debug, Default)]
pub struct TileCache {
	/// Scratch preparing the paths that miss.
	tiles:   Tiles,
	/// Strokes drawn lately.
	strokes: Strokes,
	/// The outlines drawn, by what they depend on.
	shapes:  HashMap<Shape, Outline>,
	/// Rows of the placements drawn.
	cached:  HashMap<Placed, Cached>,
	/// Evicted row buffers kept for their allocations.
	spare:   Vec<Vec<[f32; 4]>>,
	/// Bytes the cached placements hold.
	bytes:   usize,
	/// Plans begun.
	frame:   u64,
	/// Outline ids handed out, each once.
	issued:  u64,
}

#[derive(Debug, Default)]
struct Strokes {
	known:  Vec<Stroked>,
	issued: u64,
}

impl Strokes {
	/// The token by stroke value, so equal strokes built independently share
	/// their geometry. Evicting a stroke never recycles its token.
	fn token(&mut self, stroke: Option<&PreparedStroke>, frame: u64) -> u64 {
		let Some(stroke) = stroke else {
			return 0;
		};
		if let Some(known) = self
			.known
			.iter_mut()
			.find(|s| s.stroke.stroke == stroke.stroke)
		{
			known.used = frame;
			return known.token;
		}
		self.issued += 1;
		let fresh = Stroked { stroke: stroke.clone(), token: self.issued, used: frame };
		if self.known.len() < STROKES {
			self.known.push(fresh);
		} else if let Some(oldest) = self.known.iter_mut().min_by_key(|s| s.used) {
			*oldest = fresh;
		}
		self.issued
	}

	/// A lookup during promotion must not enroll a stroke the canvas never drew.
	fn known(&self, stroke: Option<&PreparedStroke>) -> Option<u64> {
		match stroke {
			None => Some(0),
			Some(stroke) => self
				.known
				.iter()
				.find(|s| s.stroke.stroke == stroke.stroke)
				.map(|s| s.token),
		}
	}
}

/// A stroke drawn lately and the token its outlines are keyed by.
#[derive(Debug)]
struct Stroked {
	stroke: PreparedStroke,
	token:  u64,
	/// Plan that last drew with it.
	used:   u64,
}

/// What an outline's flattened edges and their bounds depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Shape {
	/// Hash of the path's curves; the outline holds the path, which every
	/// hit compares.
	curves: u64,
	/// Token of the stroke ([`Strokes::token`]), 0 for a fill.
	stroke: u64,
	/// Bits of the transform's linear part.
	linear: [u32; 4],
	/// Bits of the device scale.
	scale:  u32,
}

/// A path filled or stroked under one linear part at one scale.
#[derive(Debug)]
struct Outline {
	/// Names it in [`Placed`].
	id:     u64,
	/// The path whose curves these are (the last one drawn, of equal ones).
	path:   Path,
	/// Its flattened edges ([`RenderPath::edges`]).
	edges:  Arc<[[Vec2; 2]]>,
	/// Bounds of the edges under the linear part padded by a device px,
	/// relative to the translation; `None` when there are none or some are
	/// not finite.
	padded: Option<DRect>,
	/// Plan that last drew it.
	used:   u64,
}

impl Outline {
	/// Flattens `path` (stroked with `stroke`) for `transform`'s linear part
	/// at `scale`, leaving the edges under that part in `tiles`; `None`
	/// when the linear part is not finite and invertible.
	fn new(
		tiles: &mut Tiles,
		issued: &mut u64,
		path: &Path,
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		scale: f32,
	) -> Option<Self> {
		let stretch = stretch(transform);
		if !stretch.is_finite()
			|| stretch <= 0.0
			|| !transform.is_finite()
			|| transform.matrix2.determinant() == 0.0
		{
			return None;
		}
		let edges = render_path(path).edges(path, scale * stretch, stroke);
		let padded = tiles.local(&edges, transform.matrix2, scale);
		*issued += 1;
		Some(Self { id: *issued, path: path.clone(), edges, padded, used: 0 })
	}
}

/// Where an outline's grid lands relative to the translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Placed {
	/// The outline's id.
	outline: u64,
	/// Bits of the grid corner relative to the translation.
	origin:  [u64; 2],
	width:   usize,
	height:  usize,
}

/// A cached placement's rows ([`Tiles::encode`]; [`head`] completes a copy).
#[derive(Debug)]
struct Cached {
	/// Plan that last drew it.
	used:  u64,
	/// Data row the block's row indices take it to start at.
	at:    usize,
	/// Its bins.
	bins:  usize,
	/// Row of the block its edge lists start at.
	lists: usize,
	rows:  Vec<[f32; 4]>,
}

impl Cached {
	/// Rebase these exact indices for a frame copy or a persistent upload.
	fn move_to(&mut self, base: usize) {
		if self.at != base {
			relocate(&mut self.rows, self.bins, self.lists, self.at, base);
			self.at = base;
		}
	}

	/// Bytes it holds allocated, its map entry included.
	const fn bytes(&self) -> usize {
		size_of::<[f32; 4]>() * self.rows.capacity() + size_of::<(Placed, Self)>()
	}
}

impl TileCache {
	/// Starts a plan: forgets the outlines and placements not drawn in the
	/// last [`KEEP_PLANS`] plans (looked for every [`SWEEP_PLANS`] plans),
	/// or past the budget those drawn longest ago ([`Self::horizon`]).
	pub fn begin(&mut self) {
		self.frame += 1;
		let frame = self.frame;
		let over = self.cached.len() > KEEP_GRIDS
			|| self.shapes.len() > KEEP_GRIDS
			|| self.bytes > KEEP_BYTES;
		if !over && !frame.is_multiple_of(SWEEP_PLANS) {
			return;
		}
		let horizon = if over { self.horizon() } else { KEEP_PLANS };
		for (_, cached) in self.cached.extract_if(|_, c| frame - c.used > horizon) {
			self.bytes -= cached.bytes();
			if self.spare.len() < SPARE_GRIDS && cached.bytes() <= SPARE_BYTES {
				self.spare.push(cached.rows);
			}
		}
		self.shapes.retain(|_, s| frame - s.used <= horizon);
	}

	/// How many plans back entries stay once the cache is past its budget:
	/// as far as the placements and outlines drawn since fit three quarters
	/// of [`KEEP_GRIDS`] and [`KEEP_BYTES`] (so the next plans' fit too), at
	/// least the last two plans.
	fn horizon(&self) -> u64 {
		// By plans since last drawn: placements, their bytes, outlines.
		let mut drawn = [[0_usize; 3]; KEEP_PLANS as usize + 1];
		let since = |used: u64| (self.frame - used).min(KEEP_PLANS) as usize;
		for cached in self.cached.values() {
			let plan = &mut drawn[since(cached.used)];
			plan[0] += 1;
			plan[1] += cached.bytes();
		}
		for outline in self.shapes.values() {
			drawn[since(outline.used)][2] += 1;
		}
		let budget = [KEEP_GRIDS / 4 * 3, KEEP_BYTES / 4 * 3, KEEP_GRIDS / 4 * 3];
		let mut kept = [0_usize; 3];
		for (age, plan) in drawn.iter().enumerate() {
			for (sum, n) in kept.iter_mut().zip(plan) {
				*sum += n;
			}
			if age > 2 && kept.iter().zip(&budget).any(|(sum, most)| sum > most) {
				return age as u64 - 1;
			}
		}
		KEEP_PLANS
	}

	/// The exact, uncropped rows already drawn inline that can be promoted to
	/// a renderer-wide block. No speculative binning of invisible, cropped,
	/// or over-budget paths in the serial prepass.
	fn full_grid(
		&mut self,
		path: &Path,
		stroke: Option<&PreparedStroke>,
		key: Shape,
		scale: f32,
	) -> Option<(DRect, usize, usize, &mut Cached)> {
		let stroke = self.strokes.known(stroke)?;
		let outline = self.shapes.get(&Shape { stroke, ..key })?;
		if outline.path != *path
			&& render_path(&outline.path).source(&outline.path).outline
				!= render_path(path).source(path).outline
		{
			return None;
		}
		let extent = outline.padded?;
		let step = f64::from(TILE_PX / scale);
		let width = (extent.size().w / step).ceil().max(1.0) as usize;
		let height = (extent.size().h / step).ceil().max(1.0) as usize;
		if width.saturating_mul(height) > STORE_GRID_BINS {
			return None;
		}
		let grid = Placed {
			outline: outline.id,
			origin: extent.origin().to_array().map(f64::to_bits),
			width,
			height,
		};
		Some((extent, width, height, self.cached.get_mut(&grid)?))
	}

	/// Appends to `data` the rows `path_cov` reads for `path`, stroked with
	/// `stroke` or filled by `rule`, under `transform` at `scale` texels per
	/// px, exactly as a fresh [`Tiles::bin`] gives them ([`Tiles::encode`],
	/// [`head`]), and returns the target bounds of its bins and its first
	/// row. `None`, with nothing appended, when nothing shows within
	/// `visible` or the transform is not finite and invertible. A draw
	/// landing like an earlier one copies that one's rows.
	pub fn append(
		&mut self,
		path: &Path,
		(rule, edges): (FillRule, Edges),
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		visible: Rect,
		scale: f32,
		data: &mut Vec<[f32; 4]>,
	) -> Option<(Rect, u32)> {
		if !transform.translation.is_finite() {
			return None;
		}
		let frame = self.frame;
		let source = render_path(path).source(path);
		let key = Shape {
			curves: source.hash,
			stroke: self.strokes.token(stroke, frame),
			linear: transform.matrix2.to_cols_array().map(f32::to_bits),
			scale:  scale.to_bits(),
		};
		// Whether `tiles.edges` holds this outline's edges under `linear`.
		let mut local = false;
		let outline = match self.shapes.entry(key) {
			hash_map::Entry::Occupied(slot) => {
				let known = slot.into_mut();
				if known.path != *path {
					if render_path(&known.path).source(&known.path).outline == source.outline {
						// Equal curves built again: its next draws compare by
						// outline identity.
						known.path = path.clone();
					} else {
						// Another path under the same hash takes the slot.
						*known = Outline::new(
							&mut self.tiles,
							&mut self.issued,
							path,
							stroke,
							transform,
							scale,
						)?;
						local = true;
					}
				}
				known.used = frame;
				known
			},
			hash_map::Entry::Vacant(slot) => {
				let fresh =
					Outline::new(&mut self.tiles, &mut self.issued, path, stroke, transform, scale)?;
				local = true;
				let known = slot.insert(fresh);
				known.used = frame;
				known
			},
		};
		let extent = outline.padded?;
		let t = transform.translation.as_dvec2();
		let bounds = place(extent, t, visible);
		if bounds.is_empty() {
			return None;
		}
		let (origin, width, height) = lattice(extent, bounds, t, scale);
		let placed =
			Placed { outline: outline.id, origin: origin.to_array().map(f64::to_bits), width, height };
		let base = data.len();
		let full = self.cached.len() >= CACHED_GRIDS || self.bytes >= CACHED_BYTES;
		match self.cached.entry(placed) {
			hash_map::Entry::Occupied(slot) => {
				let cached = slot.into_mut();
				cached.used = frame;
				cached.move_to(base);
				data.extend_from_slice(&cached.rows);
			},
			hash_map::Entry::Vacant(slot) => {
				if !local {
					// Some: the same edges gave `extent` before.
					self.tiles.local(&outline.edges, transform.matrix2, scale);
				}
				self.tiles.bin(origin, width, height, scale);
				let lists = self.tiles.encode(data);
				if !full {
					let mut rows = self.spare.pop().unwrap_or_default();
					rows.clear();
					rows.extend_from_slice(&data[base..]);
					let cached = Cached { used: frame, at: base, bins: self.tiles.count, lists, rows };
					self.bytes += cached.bytes();
					slot.insert(cached);
				}
			},
		}
		head(&mut data[base..], grid_corner(origin, t), rule, edges == Edges::Smooth);
		Some((bounds, base as u32))
	}
}

/// Persistent GPU rows are bounded independently of frame-data buffers.
const STORE_BYTES: u64 = 4 << 20;
const STORE_GRID_BINS: usize = 64;
const STORE_BLOCK_ROWS: usize = 2048;
const STORE_CURVES: usize = 1024;
const STORE_SHAPES: usize = 8192;

/// Storage arrays the fragment stage of a primitive pipeline reads with the
/// store bound: the primitives, the composites, the frame's data rows and
/// the store's rows.
const STORE_FRAGMENT_ARRAYS: u32 = 4;

#[derive(Debug)]
pub struct PathStore {
	/// The rows, allocated lazily on the first promoted path on a device that
	/// binds them ([`Self::supported`]). While `None`, `make_main_bind` binds
	/// the frame's `data` storage buffer in its place (never read while no
	/// header names a stored row), avoiding a 4 MiB GPU allocation at startup
	/// for windows that draw no retained vector paths.
	buffer:  Option<gpu::Buffer>,
	/// Whether the device supports keeping rows and allocation has not failed.
	keeps:   bool,
	epoch:   u64,
	/// Next free row. Row zero is reserved to distinguish inline headers.
	next:    usize,
	full:    bool,
	frame:   u64,
	strokes: Strokes,
	shapes:  HashMap<Shape, (Path, Stored)>,
}

impl PathStore {
	/// Whether `device` binds the store's rows: its fragment stages read
	/// them beside the three per-frame arrays. Where they read only those
	/// (some OpenGL ES 3.1 devices), the primitive pipelines' first group
	/// ends before the rows, their shaders read every path from the frame's
	/// data (`path_inline.wgsl`), and no store keeps any.
	pub(crate) fn supported(device: &gpu::Device) -> bool {
		device.caps().fragment_storage >= STORE_FRAGMENT_ARRAYS
	}

	pub(crate) fn new(device: &gpu::Device) -> Self {
		Self {
			buffer:  None,
			keeps:   Self::supported(device),
			epoch:   0,
			next:    1,
			full:    false,
			frame:   0,
			strokes: Strokes::default(),
			shapes:  HashMap::default(),
		}
	}

	/// Allocates the persistent row buffer, or `None` if the GPU had no room.
	fn allocate(device: &gpu::Device) -> Option<gpu::Buffer> {
		let desc = BufferDesc {
			label: "stencil persistent path rows",
			size:  STORE_BYTES,
			uses:  BufferUses::STORAGE,
		};
		let rows = device.buffer(&desc, None);
		(!rows.is_void()).then_some(rows)
	}

	/// The rows, for the last entry of the primitive pipelines' first group;
	/// `None` before the first path is promoted or on a device whose group has
	/// no such entry ([`Self::supported`]).
	pub(crate) fn binding(&self) -> Option<gpu::Bind<'_>> {
		self
			.buffer
			.as_ref()
			.map(|buffer| gpu::Bind::buffer(buffer, 0, buffer.size()))
	}

	/// Whether paths can be kept: the device binds the rows and allocation has
	/// not failed. Without it every path is encoded with the frame that draws
	/// it.
	const fn keeps(&self) -> bool {
		self.keeps
	}

	/// An emitted header lives exactly as long as its frame data bind.
	/// Replay either keeps that bind or rejects another store generation.
	pub(crate) const fn epoch(&self) -> u64 {
		self.epoch
	}

	/// Start a fresh store only between frames. An old command buffer or
	/// retained plan can still read its former buffer: no row is overwritten.
	pub(crate) fn begin_frame(&mut self, device: &gpu::Device) {
		if std::mem::take(&mut self.full) {
			// Without room for a new store the old rows stay, and what does
			// not fit them is encoded with its frame until a later one finds
			// room.
			if let Some(buffer) = Self::allocate(device) {
				self.buffer = Some(buffer);
				self.keeps = true;
				self.shapes.clear();
				self.next = 1;
				self.epoch = self.epoch.wrapping_add(1);
			}
		}
		self.frame += 1;
	}

	fn keep(
		&mut self,
		device: &gpu::Device,
		cache: &mut TileCache,
		path: &Path,
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		scale: f32,
	) -> Option<Stored> {
		if !self.keeps() || (self.shapes.is_empty() && cache.cached.is_empty()) {
			return None;
		}
		let source = render_path(path).source(path);
		if source.outline.as_ref()?.verbs().len() > STORE_CURVES {
			return None;
		}
		let key = Shape {
			curves: source.hash,
			stroke: self.strokes.token(stroke, self.frame),
			linear: transform.matrix2.to_cols_array().map(f32::to_bits),
			scale:  scale.to_bits(),
		};
		if let Some((known, stored)) = self.shapes.get(&key)
			&& (known == path || render_path(known).source(known).outline == source.outline)
		{
			return Some(*stored);
		}
		if self.full {
			return None;
		}
		let (extent, width, height, cached) = cache.full_grid(path, stroke, key, scale)?;
		if cached.rows.len() > STORE_BLOCK_ROWS {
			return None;
		}
		let end = self.next + cached.rows.len();
		if self.shapes.len() >= STORE_SHAPES || end * size_of::<[f32; 4]>() > STORE_BYTES as usize {
			self.full = true;
			return None;
		}
		if self.buffer.is_none() {
			let Some(rows) = Self::allocate(device) else {
				self.keeps = false;
				return None;
			};
			self.buffer = Some(rows);
			self.epoch = self.epoch.wrapping_add(1);
		}
		let at = self.next;
		let buffer = self.buffer.as_ref()?;
		cached.move_to(at);
		device.write_buffer(
			buffer,
			(at * size_of::<[f32; 4]>()) as u64,
			bytemuck::cast_slice(&cached.rows),
		);
		self.next = end;
		let stored = Stored { extent, step: TILE_PX / scale, width, height, at };
		self.shapes.insert(key, (path.clone(), stored));
		Some(stored)
	}
}

#[derive(Clone, Copy, Debug)]
struct Stored {
	extent: DRect,
	step:   f32,
	width:  usize,
	height: usize,
	at:     usize,
}

impl Stored {
	fn append(
		self,
		(rule, edges): (FillRule, Edges),
		transform: Affine2,
		visible: Rect,
		scale: f32,
		data: &mut Vec<[f32; 4]>,
	) -> Option<(Rect, u32)> {
		if !transform.translation.is_finite() {
			return None;
		}
		let t = transform.translation.as_dvec2();
		let bounds = place(self.extent, t, visible);
		if bounds.is_empty() {
			return None;
		}
		let (origin, width, height) = lattice(self.extent, bounds, t, scale);
		// Rebased cropped grids can round their reference points differently.
		// Keep the original inline path unless the old encoder uses this
		// exact grid, including the origin it sends the shader.
		if origin != self.extent.origin() || width != self.width || height != self.height {
			return None;
		}
		let base = data.len();
		data.push([0.0, 0.0, self.step, width as f32]);
		data.push([height as f32, 0.0, 0.0, f32::from_bits(self.at as u32)]);
		head(&mut data[base..], grid_corner(origin, t), rule, edges == Edges::Smooth);
		Some((bounds, base as u32))
	}
}

/// Uses the retained path and style identities for a memo entry; the
/// renderer-wide cache uses curve and stroke equality across recordings.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
struct MemoKey {
	path:   u64,
	stroke: Option<u64>,
	linear: [u32; 4],
	scale:  u32,
}

impl MemoKey {
	fn new(path: &Path, stroke: Option<&PreparedStroke>, t: Affine2, scale: f32) -> Self {
		Self {
			path:   path.id(),
			stroke: stroke.map(PreparedStroke::key),
			linear: t.matrix2.to_cols_array().map(f32::to_bits),
			scale:  scale.to_bits(),
		}
	}
}

/// A draw whose rows are not in the store, including a nested raster at
/// another scale. The next prepass can promote the exact inline grid.
#[derive(Debug)]
struct Request {
	path:      Path,
	stroke:    Option<PreparedStroke>,
	transform: Affine2,
	scale:     f32,
}

/// What the store answered for a path ([`PathStore::keep`]).
#[derive(Debug)]
struct Resolved {
	stored: Option<Stored>,
	/// Prepass that resolved it, or a later one whose plan drew it.
	used:   u64,
}

/// The stored rows of the paths one recording draws. A plan can draw a
/// recording's paths under transforms the recording does not hold (a layer
/// turned by its value slot), each a new entry, so past [`STORE_SHAPES`]
/// those the last plan left undrawn go.
#[derive(Debug, Default)]
pub struct PathMemo {
	recording: Option<(u64, u32, u64)>,
	shapes:    HashMap<MemoKey, Resolved>,
	pending:   HashMap<MemoKey, Request>,
	/// Prepasses run.
	pass:      u64,
}

impl PathMemo {
	pub(crate) fn prepare(
		&mut self,
		store: &mut PathStore,
		device: &gpu::Device,
		cache: &mut TileCache,
		scene: &crate::Scene,
		scale: f32,
	) {
		use crate::scene::Cmd;

		if !store.keeps() {
			return;
		}
		let key = (scene.stamp(), scale.to_bits(), store.epoch());
		let last = self.pass;
		self.pass += 1;
		let used = self.pass;
		if self.recording != Some(key) {
			self.shapes.clear();
			if self.recording.is_none_or(|(stamp, ..)| stamp != key.0) {
				self.pending.clear();
			}
			self.recording = Some(key);
			for (scene, cmd) in scene.path_commands() {
				if self.shapes.len() >= STORE_SHAPES {
					break;
				}
				let (path, stroke, transform) = match cmd {
					Cmd::FillPath { path, .. } | Cmd::PushPathClip { path, .. } => {
						let (path, transform) = scene.data.path(*path);
						(path, None, *transform)
					},
					Cmd::StrokePath { path, stroke, .. } => {
						let (path, transform) = scene.data.path(*path);
						(path, Some(scene.data.stroke(*stroke)), *transform)
					},
					_ => unreachable!("only path commands are indexed"),
				};
				self
					.shapes
					.entry(MemoKey::new(path, stroke, transform, scale))
					.or_insert_with(|| Resolved {
						stored: store.keep(device, cache, path, stroke, transform, scale),
						used,
					});
			}
			// A cold path has no inline rows yet. Its first actual draw queues
			// one promotion attempt (including at a nested raster's scale).
			self.shapes.retain(|_, known| known.stored.is_some());
		} else if self.shapes.len() >= STORE_SHAPES {
			self.shapes.retain(|_, known| known.used == last);
		}
		for (key, request) in self.pending.drain() {
			self.shapes.entry(key).or_insert_with(|| Resolved {
				stored: store.keep(
					device,
					cache,
					&request.path,
					request.stroke.as_ref(),
					request.transform,
					request.scale,
				),
				used,
			});
		}
		// Lazy allocation on the first promoted path bumps `store.epoch()`.
		// Keep `self.recording` aligned so the next frame does not re-scan.
		self.recording = Some((scene.stamp(), scale.to_bits(), store.epoch()));
	}

	pub(crate) fn append(
		&mut self,
		path: &Path,
		coverage: (FillRule, Edges),
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		visible: Rect,
		scale: f32,
		data: &mut Vec<[f32; 4]>,
	) -> Option<(Rect, u32)> {
		self.recording?;
		let key = MemoKey::new(path, stroke, transform, scale);
		if let Some(known) = self.shapes.get_mut(&key) {
			known.used = self.pass;
			known
				.stored
				.and_then(|stored| stored.append(coverage, transform, visible, scale, data))
		} else {
			if self.pending.len() < STORE_SHAPES {
				self.pending.entry(key).or_insert_with(|| Request {
					path: path.clone(),
					stroke: stroke.cloned(),
					transform,
					scale,
				});
			}
			None
		}
	}
}

#[cfg(test)]
mod tests {
	use stencil_path::{LineCap, PathBuilder, Seg};

	use super::*;

	#[test]
	fn shared_outline_prepares_once_across_two_scenes() {
		let outline = PathBuilder::from_circle(Vec2::splat(18.0), 9.0).unwrap();
		let paint = crate::Paint::Solid(stencil_color::Rgba::WHITE);
		let transform = Affine2::IDENTITY;
		let mut smooth = crate::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		smooth.fill_path(&outline, FillRule::NonZero, transform, &paint);
		let mut crisp = crate::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		crisp.fill_path_edges(&outline, FillRule::NonZero, transform, &paint, Edges::Crisp);

		let draw = |scene: &crate::Scene| {
			let (owner, cmd) = scene.path_commands().next().unwrap();
			let crate::scene::Cmd::FillPath { path, rule, edges, .. } = *cmd else {
				panic!("expected a fill");
			};
			let (path, transform) = owner.data.path(path);
			let mut cache = TileCache::default();
			let mut rows = Vec::new();
			let (_, at) = cache
				.append(path, (rule, edges), None, *transform, VISIBLE, 1.0, &mut rows)
				.unwrap();
			let prepared = cache.shapes.into_values().next().unwrap().edges;
			(prepared, rows[at as usize + 1][2])
		};
		let (smooth, aa) = draw(&smooth);
		let (crisp, hard) = draw(&crisp);
		assert!(Arc::ptr_eq(&smooth, &crisp), "independent scenes share the prepared geometry");
		assert_eq!((aa, hard), (1.0, 0.0), "edge sampling belongs to each draw");
	}

	#[test]
	fn promoted_path_rows_match_inline_rows_at_the_upload_offset() {
		let mut builder = PathBuilder::new();
		builder.push_circle(12.0, 14.0, 10.0);
		let path = builder.finish().unwrap();
		let visible = Rect::new(0.0, 0.0, 96.0, 96.0);
		let transform = Affine2::from_translation(Vec2::splat(4.0));
		let edges = path_edges(&path, 2.0, None);
		let tiles = Tiles::new(&edges, transform, visible, 2.0).unwrap();
		let mut scratch = Vec::new();
		const OFFSET: usize = 41;
		let lists = tiles.encode(&mut scratch);
		relocate(&mut scratch, tiles.count, lists, 0, OFFSET);
		let mut inline = vec![[0.0; 4]; OFFSET];
		tiles.encode(&mut inline);
		assert_eq!(scratch, inline[OFFSET..], "same bin and edge indices at the same rows");
		// Moving a cached block to an odd row beyond the consecutive f32
		// integers and back must not change any edge or bin it names.
		let distant = (1 << 24) + 1;
		relocate(&mut scratch, tiles.count, lists, OFFSET, distant);
		relocate(&mut scratch, tiles.count, lists, distant, OFFSET);
		assert_eq!(scratch, inline[OFFSET..]);
	}

	#[test]
	fn renderer_path_store_shares_shapes_and_emits_only_two_draw_rows() {
		let gpu = crate::Gpu::new().unwrap();
		let mut store = PathStore::new(&gpu.device);
		if !store.keeps() {
			return;
		}
		assert!(store.binding().is_none(), "no 4 MiB GPU buffer allocated before first path");
		let circle = || {
			let mut builder = PathBuilder::new();
			builder.push_circle(12.0, 14.0, 10.0);
			builder.finish().unwrap()
		};
		let path = circle();
		let mut cache = TileCache::default();
		let keep = |store: &mut PathStore, cache: &mut TileCache, path: &Path, transform| {
			store.keep(&gpu.device, cache, path, None, transform, 2.0)
		};
		assert!(keep(&mut store, &mut cache, &path, Affine2::IDENTITY).is_none());
		assert!(store.binding().is_none(), "cold path must not allocate the store buffer");
		drawn(&mut cache, &path, None, Affine2::IDENTITY, 2.0, 0);
		let first = keep(&mut store, &mut cache, &path, Affine2::IDENTITY).unwrap();
		assert!(store.binding().is_some(), "first promoted path allocates the store buffer");
		assert_eq!(store.epoch(), 1, "lazy allocation bumps the bind epoch");
		let used = store.next;
		let move_by = Affine2::from_translation(Vec2::splat(4.0));
		let second = keep(&mut store, &mut TileCache::default(), &circle(), move_by).unwrap();
		assert_eq!((first.at, store.next), (second.at, used), "no upload on the second canvas");
		let visible = Rect::new(0.0, 0.0, 96.0, 96.0);
		let mut data = Vec::new();
		let placement = second
			.append((FillRule::EvenOdd, Edges::Smooth), move_by, visible, 2.0, &mut data)
			.unwrap();
		assert_eq!((placement.1, data.len()), (0, 2));
		assert_eq!(data[1], [second.height as f32, 1.0, 1.0, f32::from_bits(first.at as u32)]);
		data.clear();
		assert!(
			second
				.append(
					(FillRule::EvenOdd, Edges::Smooth),
					move_by,
					Rect::new(25.0, 25.0, 3.0, 3.0),
					2.0,
					&mut data,
				)
				.is_none(),
			"cropped grids retain the exact inline binning"
		);
		assert!(data.is_empty());

		let before = store.epoch();
		store.full = true;
		store.begin_frame(&gpu.device);
		assert_eq!(
			(store.epoch(), store.next),
			(before + 1, 1),
			"rotation starts a distinct generation"
		);
	}

	/// A rotating layer replans its unchanged recording under a new linear
	/// part every frame.
	#[test]
	fn animated_paths_do_not_pile_up_in_the_memo_of_an_unchanged_recording() {
		use crate::{Fragment, FragmentId, Layer, SlotId, SlotValue};

		struct NoGlyphs;
		impl crate::GlyphSource for NoGlyphs {
			fn rasterize(&mut self, _: crate::GlyphKey) -> Option<crate::GlyphImage> {
				None
			}
		}

		const LAYERS: usize = 8;
		const DRAWS: usize = 32;
		let paint = crate::Paint::Solid(stencil_color::Rgba::WHITE);
		let whole = Rect::new(0.0, 0.0, 256.0, 256.0);
		let slot = SlotId::next();
		let mut scene = crate::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let still = PathBuilder::from_circle(Vec2::splat(16.0), 9.0).unwrap();
		scene.fill_path_edges(&still, FillRule::NonZero, Affine2::IDENTITY, &paint, Edges::Crisp);
		for _ in 0..LAYERS {
			scene.push_layer(Layer { slot: Some(slot), ..Layer::new(whole) });
			for _ in 0..DRAWS {
				let wide = PathBuilder::from_circle(Vec2::splat(128.0), 100.0).unwrap();
				scene.fill_path(&wide, FillRule::NonZero, Affine2::IDENTITY, &paint);
			}
			scene.pop_layer();
		}
		let pane = Arc::new(Fragment {
			id: FragmentId::next(),
			version: 1,
			size: whole.size(),
			origin: Vec2::ZERO,
			scene,
		});
		let mut root = crate::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		root.fragment(whole, &pane);

		let gpu = crate::Gpu::new().unwrap();
		if !PathStore::supported(&gpu.device) {
			return;
		}
		let mut renderer = crate::Renderer::new(&gpu);
		let still = MemoKey::new(&still, None, Affine2::IDENTITY, 1.0);
		let mut most = 0;
		for plan in 0..3 * STORE_SHAPES / (2 * LAYERS * DRAWS) {
			let turn = stencil_math::Mat4::from_rotation_z(0.1 + plan as f32 * 1e-3);
			renderer.set_slot(slot, SlotValue { opacity: None, transform: Some(turn) });
			let black = stencil_color::Rgba::BLACK;
			renderer.render_offscreen(&gpu, &root, &mut NoGlyphs, 256, 256, 1.0, black);
			let memo = &renderer
				.fragments
				.get(pane.id)
				.unwrap()
				.canvas
				.caches
				.path_memo;
			assert!(memo.pending.len() >= LAYERS * DRAWS, "every turned path is new to the memo");
			if plan > 0 {
				let kept = memo.shapes.get(&still).and_then(|known| known.stored);
				assert!(kept.is_some(), "the still path stays in the store at plan {plan}");
			}
			most = most.max(memo.shapes.len());
		}
		assert!(most <= STORE_SHAPES + LAYERS * DRAWS, "{most} entries for one recording");
	}

	#[test]
	fn open_contours_close_independently_and_curves_refine() {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::ZERO);
		b.quad_to(Vec2::new(5.0, 10.0), Vec2::new(10.0, 0.0));
		b.move_to(Vec2::new(20.0, 0.0));
		b.line_to(Vec2::new(25.0, 5.0));
		b.line_to(Vec2::new(30.0, 0.0));
		let p = b.finish().unwrap();
		let coarse = path_edges(&p, 1.0, None);
		let fine = path_edges(&p, 64.0, None);
		assert!(fine.len() > coarse.len());
		assert!(fine.contains(&[Vec2::new(10.0, 0.0), Vec2::new(0.0, 0.0)]));
		assert!(fine.contains(&[Vec2::new(30.0, 0.0), Vec2::new(20.0, 0.0)]));
		assert!(!fine.contains(&[Vec2::new(10.0, 0.0), Vec2::new(20.0, 0.0)]));
	}

	/// Winding at `p` from a horizontal ray to the right across every edge.
	fn exact_winding(tiles: &Tiles, p: Vec2) -> i32 {
		let mut winding = 0;
		let py = f64::from(p.y);
		for e in &tiles.edges {
			let (ya, yb) = (e[0].y, e[1].y);
			if (ya <= py && py < yb) || (yb <= py && py < ya) {
				let at = e[0].x + (py - ya) / (yb - ya) * (e[1].x - e[0].x);
				if at > f64::from(p.x) {
					winding += if yb > ya { 1 } else { -1 };
				}
			}
		}
		winding
	}

	/// Winding at `p` as `path_cov` finds it: its bin's reference winding
	/// plus the crossings of the bin's edges from the reference to `p`.
	fn bin_winding(tiles: &Tiles, p: Vec2) -> i32 {
		let cross = |a: Vec2, b: Vec2| a.perp_dot(b);
		let (cell, local) = tiles.leaf(p);
		let reference = tiles.references[cell];
		let r = Vec2::new(reference[0], reference[1]);
		let ray = local - r;
		let mut winding = reference[2] as i32;
		for &index in &tiles.bins[cell] {
			let e = tiles.tile_edges[index as usize];
			let a = e[0] - r;
			let b = e[1] - r;
			let na = cross(ray, a);
			let nb = cross(ray, b);
			if (na <= 0.0 && nb > 0.0) || (nb <= 0.0 && na > 0.0) {
				let t = cross(a, b - a) / (nb - na);
				if t > 0.0 && t <= 1.0 {
					winding += if nb > na { -1 } else { 1 };
				}
			}
		}
		winding
	}

	#[test]
	fn tile_reference_winding_matches_full_self_intersecting_contours() {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::splat(-40.0));
		b.line_to(Vec2::splat(100.0));
		b.line_to(Vec2::new(-40.0, 100.0));
		b.line_to(Vec2::new(100.0, -40.0));
		b.close();
		b.push_rect(-100.0, -100.0, 300.0, 300.0, 0.0, 0.0);
		let p = b.finish().unwrap();
		let edges = path_edges(&p, 1.0, None);
		let tiles =
			Tiles::new(&edges, Affine2::IDENTITY, Rect::new(0.0, 0.0, 96.0, 96.0), 1.0).unwrap();
		for y in 0..24 {
			for x in 0..24 {
				let p = Vec2::new(x as f32 * 4.0 + 0.3, y as f32 * 4.0 + 0.7);
				assert_eq!(bin_winding(&tiles, p), exact_winding(&tiles, p), "point {p:?}");
			}
		}
	}

	#[test]
	fn crowded_bins_split_within_the_edge_cap_and_keep_their_winding() {
		// 200 wedges meeting at (64, 64): 400 edges through one point.
		let mut b = PathBuilder::new();
		let wedges = 200;
		for i in 0..wedges {
			let angle = |k: f32| (i as f32 + k) * std::f32::consts::TAU / wedges as f32;
			b.move_to(Vec2::splat(64.0));
			let point = |k| Vec2::splat(64.0) + Vec2::new(angle(k).cos(), angle(k).sin()) * 60.0;
			b.line_to(point(0.0));
			b.line_to(point(0.5));
			b.close();
		}
		let p = b.finish().unwrap();
		let edges = path_edges(&p, 1.0, None);
		let tiles =
			Tiles::new(&edges, Affine2::IDENTITY, Rect::new(0.0, 0.0, 128.0, 128.0), 1.0).unwrap();
		let fullest = tiles.bins[..tiles.count]
			.iter()
			.map(Vec::len)
			.max()
			.unwrap();
		assert!(fullest <= MAX_BIN_EDGES as usize, "{fullest} edges in one bin");
		assert!(tiles.splits.iter().any(|s| s[0] == 8), "the center bins split to 4 px");
		let mut checked = 0;
		for y in 0..128 {
			for x in 0..128 {
				let p = Vec2::new(x as f32 + 0.3, y as f32 + 0.7);
				// Within a few px of the center, sub-bins over the cap drop
				// their farthest edges; past the bounds, the shader draws
				// nothing.
				let b = tiles.bounds;
				if p.distance(Vec2::splat(64.0)) < 10.0
					|| p.x < b.x
					|| p.y < b.y
					|| p.x >= b.right()
					|| p.y >= b.bottom()
				{
					continue;
				}
				assert_eq!(bin_winding(&tiles, p), exact_winding(&tiles, p), "point {p:?}");
				checked += 1;
			}
		}
		assert!(checked > 14000, "{checked} points");
	}

	#[test]
	fn crowded_sub_bins_split_again_and_keep_their_winding() {
		// Text a few px tall: a 0.4 px square every px, 144 edges within
		// reach of each 4 px sub-bin, few enough for each sample cell.
		let mut b = PathBuilder::new();
		for y in 0..32 {
			for x in 0..32 {
				b.push_rect(32.3 + x as f32, 32.3 + y as f32, 0.4, 0.4, 0.0, 0.0);
			}
		}
		let p = b.finish().unwrap();
		let edges = path_edges(&p, 1.0, None);
		let tiles =
			Tiles::new(&edges, Affine2::IDENTITY, Rect::new(0.0, 0.0, 128.0, 128.0), 1.0).unwrap();
		let leaves = (0..tiles.count).filter(|&i| tiles.splits[i][0] == 0);
		let fullest = leaves.map(|i| tiles.bins[i].len()).max().unwrap();
		assert!(fullest <= MAX_BIN_EDGES as usize, "{fullest} edges in one bin");
		for y in 0..66 {
			for x in 0..66 {
				let p = Vec2::new(31.56 + x as f32 * 0.5, 31.61 + y as f32 * 0.5);
				assert_eq!(bin_winding(&tiles, p), exact_winding(&tiles, p), "point {p:?}");
			}
		}
	}

	const VISIBLE: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 1000.0 };

	/// The bounds and rows a fresh binning of `edges` under `transform`
	/// appends to data holding `base` rows.
	fn fresh(
		edges: &[[Vec2; 2]],
		transform: Affine2,
		scale: f32,
		base: usize,
	) -> (Rect, Vec<[f32; 4]>) {
		let tiles = Tiles::new(edges, transform, VISIBLE, scale).unwrap();
		let mut data = vec![[0.0; 4]; base];
		tiles.encode(&mut data);
		head(&mut data[base..], tiles.corner, FillRule::NonZero, true);
		(tiles.bounds, data.split_off(base))
	}

	/// The bounds and rows `cache` appends for `path`, stroked or filled,
	/// to data holding `base` rows.
	fn drawn(
		cache: &mut TileCache,
		path: &Path,
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		scale: f32,
		base: usize,
	) -> (Rect, Vec<[f32; 4]>) {
		let mut data = vec![[0.0; 4]; base];
		let (bounds, at) = cache
			.append(
				path,
				(FillRule::NonZero, Edges::Smooth),
				stroke,
				transform,
				VISIBLE,
				scale,
				&mut data,
			)
			.unwrap();
		assert_eq!(at as usize, base);
		(bounds, data.split_off(base))
	}

	#[test]
	fn moved_paths_reuse_rows_identical_to_fresh_ones() {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::splat(-30.0));
		b.line_to(Vec2::new(60.0, 70.0));
		b.line_to(Vec2::new(-30.0, 70.0));
		b.line_to(Vec2::new(60.0, -30.0));
		b.close();
		b.push_circle(15.0, 20.0, 25.0);
		let p = b.finish().unwrap();
		let linear = Mat2::from_scale_angle(Vec2::new(1.5, 0.75), 0.3);
		let at = |x: f32, y: f32| Affine2::from_mat2_translation(linear, Vec2::new(x, y));
		let scale = 2.0;
		let edges = path_edges(&p, scale * stretch(at(0.0, 0.0)), None);
		let mut cache = TileCache::default();
		cache.begin();
		drawn(&mut cache, &p, None, at(300.25, 380.5), scale, 0);
		cache.tiles.edges.clear();
		// Moved by fractions of a px, and drawn after other rows: its indices
		// move.
		let moved = at(303.77, 368.13);
		assert_eq!(drawn(&mut cache, &p, None, moved, scale, 37), fresh(&edges, moved, scale, 37));
		assert!(cache.tiles.edges.is_empty(), "the moved path is not prepared again");
		// Across the left edge of what is visible only the tiles in view are
		// binned: another placement, kept while those are the ones in view.
		let cut = at(10.3, 380.5);
		assert_eq!(drawn(&mut cache, &p, None, cut, scale, 0), fresh(&edges, cut, scale, 0));
		assert_eq!(cache.cached.len(), 2);
		cache.tiles.edges.clear();
		let nudged = at(10.05, 380.9);
		assert_eq!(drawn(&mut cache, &p, None, nudged, scale, 0), fresh(&edges, nudged, scale, 0));
		assert!(cache.tiles.edges.is_empty(), "nor while the same tiles show");
	}

	#[test]
	fn a_path_drawn_at_several_places_is_one_placement() {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::splat(0.3));
		b.line_to(Vec2::new(12.7, 0.3));
		b.line_to(Vec2::new(6.1, 13.9));
		b.close();
		let p = b.finish().unwrap();
		let at = |x: f32, y: f32| Affine2::from_translation(Vec2::new(x, y));
		let edges = path_edges(&p, 1.0, None);
		// Grid corners whose f32 rounding differs.
		let places = [at(100.3, 40.7), at(613.1, 811.9)];
		let mut cache = TileCache::default();
		cache.begin();
		for &place in &places {
			drawn(&mut cache, &p, None, place, 1.0, 0);
		}
		assert_eq!(cache.cached.len(), 1);
		cache.begin();
		cache.tiles.edges.clear();
		for &place in &places {
			assert_eq!(drawn(&mut cache, &p, None, place, 1.0, 0), fresh(&edges, place, 1.0, 0));
		}
		assert!(cache.tiles.edges.is_empty(), "neither draw is prepared again");
	}

	fn triangle(x: f32) -> PathBuilder {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::new(x, 0.3));
		b.line_to(Vec2::new(x + 12.4, 0.3));
		b.line_to(Vec2::new(x + 5.8, 13.9));
		b.close();
		b
	}

	#[test]
	fn an_equal_path_built_again_reuses_the_rows() {
		let build = || {
			let mut b = triangle(0.3);
			b.push_circle(20.0, 20.0, 9.0);
			b.finish().unwrap()
		};
		let place = Affine2::from_translation(Vec2::new(100.3, 40.7));
		let mut cache = TileCache::default();
		cache.begin();
		drawn(&mut cache, &build(), None, place, 1.0, 0);
		cache.begin();
		cache.tiles.edges.clear();
		let again = build();
		let edges = path_edges(&again, 1.0, None);
		assert_eq!(drawn(&mut cache, &again, None, place, 1.0, 5), fresh(&edges, place, 1.0, 5));
		assert!(cache.tiles.edges.is_empty(), "the rebuilt path is not prepared again");
		// Other curves are another outline.
		let other = triangle(0.4).finish().unwrap();
		let edges = path_edges(&other, 1.0, None);
		assert_eq!(drawn(&mut cache, &other, None, place, 1.0, 0), fresh(&edges, place, 1.0, 0));
	}

	#[test]
	fn stroke_scale_and_linear_part_each_tell_outlines_apart() {
		let p = triangle(0.3).finish().unwrap();
		let at = Vec2::new(100.3, 40.7);
		let place = Affine2::from_translation(at);
		let mut cache = TileCache::default();
		cache.begin();
		drawn(&mut cache, &p, None, place, 1.0, 0);
		let wide = prepare_stroke(&p, &StrokeStyle { width: 3.0, ..StrokeStyle::default() });
		let edges = path_edges(&p, 1.0, Some(&wide));
		assert_eq!(
			drawn(&mut cache, &p, Some(&wide), place, 1.0, 0),
			fresh(&edges, place, 1.0, 0),
			"stroked"
		);
		let thin = prepare_stroke(&p, &StrokeStyle { width: 1.5, ..StrokeStyle::default() });
		let edges = path_edges(&p, 1.0, Some(&thin));
		assert_eq!(
			drawn(&mut cache, &p, Some(&thin), place, 1.0, 0),
			fresh(&edges, place, 1.0, 0),
			"another stroke"
		);
		let edges = path_edges(&p, 2.0, None);
		assert_eq!(
			drawn(&mut cache, &p, None, place, 2.0, 0),
			fresh(&edges, place, 2.0, 0),
			"another scale"
		);
		let turned = Affine2::from_angle_translation(0.4, at);
		let edges = path_edges(&p, stretch(turned), None);
		assert_eq!(
			drawn(&mut cache, &p, None, turned, 1.0, 0),
			fresh(&edges, turned, 1.0, 0),
			"another linear part"
		);
		// Each is found again as drawn first.
		cache.begin();
		cache.tiles.edges.clear();
		let edges = path_edges(&p, 1.0, Some(&wide));
		assert_eq!(drawn(&mut cache, &p, Some(&wide), place, 1.0, 9), fresh(&edges, place, 1.0, 9));
		let edges = path_edges(&p, 1.0, None);
		assert_eq!(drawn(&mut cache, &p, None, place, 1.0, 9), fresh(&edges, place, 1.0, 9));
		assert!(cache.tiles.edges.is_empty(), "neither is prepared again");
	}

	#[test]
	fn a_placement_unused_for_many_plans_is_kept_within_the_budget() {
		let p = triangle(0.3).finish().unwrap();
		let other = triangle(2.0).finish().unwrap();
		let at = |x: f32, y: f32| Affine2::from_translation(Vec2::new(x, y));
		let edges = path_edges(&p, 1.0, None);
		let place = at(100.3, 40.7);
		let mut cache = TileCache::default();
		cache.begin();
		drawn(&mut cache, &p, None, place, 1.0, 0);
		for _ in 0..100 {
			cache.begin();
			drawn(&mut cache, &other, None, at(7.0, 9.0), 1.0, 0);
		}
		cache.begin();
		cache.tiles.edges.clear();
		assert_eq!(drawn(&mut cache, &p, None, place, 1.0, 0), fresh(&edges, place, 1.0, 0));
		assert!(cache.tiles.edges.is_empty(), "the placement is not prepared again");
	}

	#[test]
	fn past_the_budget_the_placements_drawn_longest_ago_go_first() {
		let old = triangle(0.3).finish().unwrap();
		let recent = triangle(0.6).finish().unwrap();
		let many = triangle(1.0).finish().unwrap();
		let place = Affine2::from_translation(Vec2::new(100.3, 40.7));
		// Five plans pass the budget; the last three fit what is kept of it.
		let each = KEEP_GRIDS / 4 - 10;
		let mut cache = TileCache::default();
		for plan in 0..5 {
			cache.begin();
			if plan == 1 {
				drawn(&mut cache, &old, None, place, 1.0, 0);
			}
			if plan == 2 {
				drawn(&mut cache, &recent, None, place, 1.0, 0);
			}
			for i in 0..each {
				let angle = (plan * each + i) as f32 * 1e-3;
				let turn = Affine2::from_angle_translation(angle, Vec2::new(500.0, 500.0));
				drawn(&mut cache, &many, None, turn, 1.0, 0);
			}
		}
		assert!(cache.cached.len() > KEEP_GRIDS);
		cache.begin();
		cache.tiles.edges.clear();
		drawn(&mut cache, &recent, None, place, 1.0, 0);
		assert!(cache.tiles.edges.is_empty(), "drawn three plans ago: kept");
		drawn(&mut cache, &old, None, place, 1.0, 0);
		assert!(!cache.tiles.edges.is_empty(), "drawn four plans ago: prepared again");
	}

	#[test]
	fn reflected_shear_uses_maximum_stretch() {
		let t = Affine2::from_cols(Vec2::new(-3.0, 0.0), Vec2::new(4.0, 1.0), Vec2::ZERO);
		assert!(stretch(t) > 5.0);
	}

	#[test]
	fn stroke_dashes_and_caps_are_geometry_not_images() {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::ZERO);
		b.line_to(Vec2::new(20.0, 0.0));
		let p = b.finish().unwrap();
		let stroke = StrokeStyle {
			width: 2.0,
			cap: LineCap::Square,
			dash: Some((Arc::from([4.0, 4.0]), 0.0)),
			..StrokeStyle::default()
		};
		let edges = path_edges(&p, 1.0, Some(&prepare_stroke(&p, &stroke)));
		assert!(edges.iter().any(|e| e[0].x < 0.0 || e[1].x < 0.0));
		assert!(edges.len() >= 12);
		let mut scene = crate::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.stroke_path(
			&p,
			&stroke,
			Affine2::IDENTITY,
			&crate::Paint::Solid(stencil_color::Rgba::new(1.0, 1.0, 1.0, 1.0)),
		);
		assert_eq!(scene.image_dependencies().count(), 0);
	}

	#[test]
	fn a_trimmed_path_traces_contours_in_order_from_their_starts() {
		let mut b = PathBuilder::new();
		b.move_to(Vec2::ZERO);
		b.line_to(Vec2::new(10.0, 0.0));
		b.move_to(Vec2::new(0.0, 5.0));
		b.line_to(Vec2::new(10.0, 5.0));
		// A closed 10-unit square: 60 units in all.
		b.move_to(Vec2::new(20.0, 0.0));
		b.line_to(Vec2::new(30.0, 0.0));
		b.line_to(Vec2::new(30.0, 10.0));
		b.line_to(Vec2::new(20.0, 10.0));
		b.close();
		let p = b.finish().unwrap();
		let last = |fraction| *p.trimmed(fraction).unwrap().segs().last().unwrap();
		assert!(p.trimmed(0.0).is_none());
		assert_eq!(
			last(0.25),
			Seg::Line(Vec2::new(5.0, 5.0)),
			"the first contour whole, half the second"
		);
		assert!(
			matches!(last(0.9), Seg::Line(end) if end.distance(Vec2::new(20.0, 6.0)) < 1e-4),
			"partway along the closing side"
		);
		assert_eq!(last(1.0), Seg::Close, "closed once whole");

		// A straight cubic: half its length is its middle.
		let mut b = PathBuilder::new();
		b.move_to(Vec2::ZERO);
		b.cubic_to(Vec2::new(2.0, 0.0), Vec2::new(9.0, 0.0), Vec2::new(10.0, 0.0));
		let p = b.finish().unwrap();
		let trimmed = p.trimmed(0.5).unwrap();
		let Some(Seg::Cubic(.., end)) = trimmed.segs().last() else {
			panic!("expected a trimmed cubic");
		};
		assert!(end.distance(Vec2::new(5.0, 0.0)) < 0.1, "{end}");
	}

	#[test]
	fn path_atlas_mask_has_border_rule_stroke_and_reflection() {
		let mut b = PathBuilder::new();
		b.push_rect(2.0, 3.0, 10.0, 8.0, 0.0, 0.0);
		b.push_rect(4.0, 5.0, 6.0, 4.0, 0.0, 0.0);
		let nested = b.finish().unwrap();

		let PathRaster::Raster(eo) =
			rasterize_path_mask(&nested, FillRule::EvenOdd, None, Mat2::IDENTITY, 2.0, [0, 0], 128)
		else {
			panic!("expected rasterized EvenOdd path");
		};
		assert_eq!((eo.ox, eo.oy, eo.w, eo.h), (4, 6, 22, 18));
		// 1-texel transparent border on all four sides.
		for x in 0..eo.w {
			assert_eq!(eo.data[x as usize], 0);
			assert_eq!(eo.data[((eo.h - 1) * eo.w + x) as usize], 0);
		}
		for y in 0..eo.h {
			assert_eq!(eo.data[(y * eo.w) as usize], 0);
			assert_eq!(eo.data[(y * eo.w + eo.w - 1) as usize], 0);
		}
		// Center hole is empty under EvenOdd and filled under NonZero.
		let center = (eo.h / 2) * eo.w + eo.w / 2;
		assert_eq!(eo.data[center as usize], 0);
		let PathRaster::Raster(nz) =
			rasterize_path_mask(&nested, FillRule::NonZero, None, Mat2::IDENTITY, 2.0, [0, 0], 128)
		else {
			panic!("expected rasterized NonZero path");
		};
		assert_eq!(nz.data[center as usize], 255);

		// Oversized path skips cleanly.
		assert!(matches!(
			rasterize_path_mask(&nested, FillRule::NonZero, None, Mat2::IDENTITY, 20.0, [0, 0], 128),
			PathRaster::Skip
		));

		// Reflected nonuniform transform flips bounds as expected.
		let rect = PathBuilder::from_rect(Rect::new(10.0, 4.0, 6.0, 4.0)).unwrap();
		let refl = Mat2::from_cols(Vec2::new(-2.0, 0.0), Vec2::new(0.0, 1.0));
		let PathRaster::Raster(rf) =
			rasterize_path_mask(&rect, FillRule::NonZero, None, refl, 1.0, [0, 0], 128)
		else {
			panic!("expected rasterized reflected path");
		};
		assert_eq!((rf.ox, rf.oy, rf.w, rf.h), (-32, 4, 14, 6));

		let half_bar = PathBuilder::from_rect(Rect::new(4.5, 2.0, 2.0, 4.0)).unwrap();
		let ([ix, iy], phase) =
			quantize_path_translation(Vec2::new(0.5, 0.0), Vec2::ZERO, 1.0).unwrap();
		assert_eq!(([ix, iy], phase), ([0, 0], [2, 0]));
		let PathRaster::Raster(bar) =
			rasterize_path_mask(&half_bar, FillRule::NonZero, None, Mat2::IDENTITY, 1.0, phase, 128)
		else {
			panic!("expected rasterized shifted bar");
		};
		assert_eq!((bar.ox, bar.oy, bar.w, bar.h), (5, 2, 4, 6));
		assert_eq!(bar.data[(2 * bar.w + 1) as usize], 255);
		assert_eq!(bar.data[(2 * bar.w + 2) as usize], 255);

		// Stroked path uses style_hash and rasterizes outline.
		let s1 = prepare_stroke(&rect, &StrokeStyle { width: 2.0, ..StrokeStyle::default() });
		let s2 = prepare_stroke(&rect, &StrokeStyle { width: 4.0, ..StrokeStyle::default() });
		let k1 = path_atlas_key(
			path_shape_key(&rect, FillRule::NonZero, Some(&s1), Mat2::IDENTITY, 1.0),
			[0, 0],
		);
		let k2 = path_atlas_key(
			path_shape_key(&rect, FillRule::NonZero, Some(&s2), Mat2::IDENTITY, 1.0),
			[0, 0],
		);
		assert_ne!(k1, k2);
		let PathRaster::Raster(st) =
			rasterize_path_mask(&rect, FillRule::NonZero, Some(&s1), Mat2::IDENTITY, 1.0, [0, 0], 128)
		else {
			panic!("expected rasterized stroked path");
		};
		assert_eq!((st.ox, st.oy, st.w, st.h), (9, 3, 10, 8));
	}

	/// An edge at 4.1245 moved by 0.0009 px crosses the sample at 4.125, so a
	/// raster that leaves the 0.0009 out covers another sample column.
	#[test]
	fn only_translations_exactly_on_the_phase_grid_promote() {
		let quantize =
			|x: f32, scale| quantize_path_translation(Vec2::new(x, 0.0), Vec2::ZERO, scale);
		assert_eq!(quantize(3.75, 1.0), Some(([3, 0], [3, 0])));
		assert_eq!(quantize(-0.25, 1.0), Some(([-1, 0], [3, 0])));
		assert_eq!(quantize(10.0, 1.25), Some(([12, 0], [2, 0])));
		// 10.4 is no f32, so at 1.25 it lands just short of 13.
		for (x, scale) in [(0.13, 1.0), (0.0009, 1.0), (0.2499, 1.0), (10.4, 1.25)] {
			assert_eq!(quantize(x, scale), None, "{x} at {scale}");
		}
		for x in [f32::NAN, f32::INFINITY, 1e9] {
			assert_eq!(quantize(x, 1.0), None, "{x}");
		}
	}

	/// A sliver narrower than rounding can still lie over a column of samples:
	/// it must not be taken for a path that draws nothing.
	#[test]
	fn a_sliver_over_a_sample_column_is_left_to_the_gpu() {
		let sliver = PathBuilder::from_rect(Rect::new(4.12498, 2.0, 0.00005, 4.0)).unwrap();
		let bounds = sliver.bounds();
		assert!(bounds.x < 4.125 && bounds.right() > 4.125, "{bounds:?}");
		assert!(matches!(
			rasterize_path_mask(&sliver, FillRule::NonZero, None, Mat2::IDENTITY, 1.0, [0, 0], 128),
			PathRaster::Skip
		));
	}
}
