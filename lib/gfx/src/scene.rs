//! Display list: the drawing vocabulary the page's CSS needs, recorded in
//! logical (CSS) px and replayed by [`Renderer`](crate::Renderer).

use std::{
	fmt,
	ops::Range,
	sync::{
		Arc, OnceLock, Weak,
		atomic::{AtomicU64, Ordering},
	},
};

use parking_lot::Mutex;
#[cfg(windows)]
use stencil_color::Rgb8;
use stencil_color::{Rgba, Rgba8};
use stencil_hash::HashSet;
use stencil_math::Affine2;

use crate::{
	DeferredRaster, Edges, FillRule, Gradient, Insets, Path, PreparedStroke, Rect, Size,
	StrokeStyle, Vec2, limits::MAX_SHAPES, prepare_stroke,
};

/// Per-corner elliptical radii `[rx, ry]`, CSS `border-radius` order, and
/// the corners' superellipse exponent.
///
/// Exponent 2 draws elliptical (circular) corners. A larger exponent `n`
/// draws each corner as the superellipse `|x/rx|^n + |y/ry|^n = 1` filling
/// the same `rx`×`ry` corner box: squarer, the curve meeting the straight
/// edges with curvature rising from zero. Every rounded path (fills,
/// borders, box shadows, outlines, clips, layer and backdrop shapes, images)
/// draws it; rendering clamps it to 2..=8 and draws a nonfinite one round
/// ([`Self::drawn_exponent`]). One exponent serves all four corners.
/// [`Self::continuous`] turns CSS radii into Apple's continuous corners.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Radii {
	/// Top-left corner.
	pub tl:       Vec2,
	/// Top-right corner.
	pub tr:       Vec2,
	/// Bottom-right corner.
	pub br:       Vec2,
	/// Bottom-left corner.
	pub bl:       Vec2,
	/// Corner superellipse exponent; 2 is round.
	pub exponent: f32,
}

impl Default for Radii {
	fn default() -> Self {
		Self::ZERO
	}
}

/// How far into a 45° line from the corner a superellipse corner of
/// exponent `n` reaches, as a fraction of its radius: the point
/// `u = v = 2^(-1/n)` of `u^n + v^n = 1` lies `1 - 2^(-1/n)` radii from
/// each edge (`1 - √½ ≈ 0.293` for a circle).
fn apex_depth(n: f32) -> f32 {
	1.0 - (-1.0 / n).exp2()
}

/// `apex_depth(2)`: a circular corner's 45° point, in radii from each edge.
const CIRCLE_APEX: f32 = 1.0 - std::f32::consts::FRAC_1_SQRT_2;

/// How far along each edge Apple's continuous corner of radius `r` starts
/// to curve, in `r`: iOS's three-Bézier corner leaves the straight edge
/// 1.528665 r from the corner.
const CONTINUOUS_SPREAD: f32 = 1.528_665;

/// Shader-ready exponent: 2..=8, nonfinite as 2 (`Shape` and `Radii` alike).
pub const fn drawn_exponent(n: f32) -> f32 {
	if n.is_finite() {
		n.clamp(2.0, 8.0)
	} else {
		2.0
	}
}

/// The radius scale `s` at which a superellipse corner of exponent `n`
/// passes through the 45° point of a circular corner of radius 1:
/// `s · apex_depth(n) = apex_depth(2)`. 1 for circles, growing with `n`
/// (≈1.53 at 3.26, ≈3.53 at 8).
fn apex_scale(n: f32) -> f32 {
	let n = drawn_exponent(n);
	if n <= 2.0 {
		1.0
	} else {
		CIRCLE_APEX / apex_depth(n)
	}
}

/// The inverse of [`apex_scale`]: the exponent whose corner, `s` times a
/// circular corner's radius, keeps that circle's 45° point:
/// `n = -1 / log2(1 - apex_depth(2) / s)`. 2 for `s <= 1`.
fn apex_exponent(s: f32) -> f32 {
	if s.is_nan() || s <= 1.0 {
		return 2.0;
	}
	-1.0 / (1.0 - CIRCLE_APEX / s).log2()
}

impl Radii {
	/// Square corners.
	pub const ZERO: Self = Self {
		tl:       Vec2::ZERO,
		tr:       Vec2::ZERO,
		br:       Vec2::ZERO,
		bl:       Vec2::ZERO,
		exponent: 2.0,
	};

	/// The same circular radius on every corner.
	pub const fn all(r: f32) -> Self {
		Self {
			tl:       Vec2::splat(r),
			tr:       Vec2::splat(r),
			br:       Vec2::splat(r),
			bl:       Vec2::splat(r),
			exponent: 2.0,
		}
	}

	/// These radii with superellipse exponent `n` (2 is round).
	#[must_use]
	pub const fn with_exponent(mut self, n: f32) -> Self {
		self.exponent = n;
		self
	}

	/// The exponent the corners draw with: [`Self::exponent`] clamped to
	/// 2..=8, nonfinite as 2.
	pub const fn drawn_exponent(&self) -> f32 {
		drawn_exponent(self.exponent)
	}

	/// The radius scale that keeps these corners' 45° points where circular
	/// corners of the same radii put theirs (1 for round corners). Offsets
	/// ([`Self::inset`], [`Self::spread`]) scale their distances by it, so
	/// an inset corner's 45° point lies the inset's width inside the outer
	/// one's, as a circle's does: a border keeps its width around the curve.
	pub fn apex_scale(&self) -> f32 {
		apex_scale(self.exponent)
	}

	/// Round radii through the same 45° points: what geometry that traces
	/// corners as elliptical arcs ([`crate::BoxBridge`]) follows. A
	/// continuous corner strays at most ≈2.3% of its round radius from it.
	#[must_use]
	pub fn round_equivalent(&self) -> Self {
		let s = self.apex_scale();
		Self {
			tl:       self.tl / s,
			tr:       self.tr / s,
			br:       self.br / s,
			bl:       self.bl / s,
			exponent: 2.0,
		}
	}

	/// Apple's continuous corners for these radii on a box of `size`; the
	/// radii are expected CSS-clamped to it ([`Self::clamped`]).
	///
	/// A continuous corner of radius `r` passes through the 45° point of a
	/// circular corner of radius `r`, but leaves each straight edge
	/// 1.528665 r from the corner instead of at `r`, so its curvature rises
	/// from zero instead of jumping to `1/r` (the "kink" a circular corner
	/// shows on a large radius). We draw it as one superellipse of radius
	/// `R = s·r` whose exponent puts its 45° point on the circle's:
	/// `R·(1 - 2^(-1/n)) = r·(1 - √½)`, i.e. `n = -1 / log2(1 - (1 - √½)/s)`;
	/// at `s = 1.528665`, `n ≈ 3.26`.
	///
	/// `R` may not pass half the box: adjacent corners would overlap, and a
	/// pill would lose its straight run. So `s` shrinks to fit,
	/// `s = min(1.528665, (w/2)/rx, (h/2)/ry)`, and the exponent from the
	/// same equation falls toward 2 with it, keeping the 45° point: a radius
	/// that reaches half the box (a capsule) gets `s = 1, n = 2`, so a
	/// capsule stays a capsule. The shaders take one exponent per box, so
	/// all corners take the smallest of theirs and each is rescaled by
	/// [`Self::apex_scale`] of it: every corner keeps its own 45° point, and
	/// the smaller exponent never pushes a radius past its limit. Square
	/// corners stay square.
	#[must_use]
	pub fn continuous(&self, size: Size) -> Self {
		let half = Vec2::new(size.w.max(0.0), size.h.max(0.0)) * 0.5;
		let rounded = |c: Vec2| c.x > 0.0 && c.y > 0.0;
		let n = [self.tl, self.tr, self.br, self.bl]
			.into_iter()
			.filter(|&c| rounded(c))
			.map(|c| apex_exponent(CONTINUOUS_SPREAD.min(half.x / c.x).min(half.y / c.y)))
			.fold(f32::INFINITY, f32::min);
		if !n.is_finite() {
			return self.with_exponent(2.0);
		}
		let s = apex_scale(n);
		let scale = |c: Vec2| if rounded(c) { c * s } else { c };
		Self {
			tl:       scale(self.tl),
			tr:       scale(self.tr),
			br:       scale(self.br),
			bl:       scale(self.bl),
			exponent: n,
		}
	}

	/// True when every corner is square.
	pub fn is_zero(&self) -> bool {
		[self.tl, self.tr, self.br, self.bl]
			.iter()
			.all(|c| c.x <= 0.0 || c.y <= 0.0)
	}

	/// Radii scaled down per CSS Backgrounds 3 §5.5 so adjacent corners never
	/// overlap on `rect`; negative components become zero.
	pub fn clamped(&self, rect: &Rect) -> Self {
		let c = |v: Vec2| v.max(Vec2::ZERO);
		let (tl, tr, br, bl) = (c(self.tl), c(self.tr), c(self.br), c(self.bl));
		let w = rect.w.max(0.0);
		let h = rect.h.max(0.0);
		let mut f = 1.0_f32;
		for (sum, len) in [(tl.x + tr.x, w), (bl.x + br.x, w), (tl.y + bl.y, h), (tr.y + br.y, h)] {
			if sum > len && sum > 0.0 {
				f = f.min(len / sum);
			}
		}
		let s = |v: Vec2| v * f;
		Self {
			tl:       s(tl),
			tr:       s(tr),
			br:       s(br),
			bl:       s(bl),
			exponent: self.exponent,
		}
	}

	/// Radii of the shape inset by per-side widths `[t, r, b, l]` (inner
	/// border edge), clamped at zero. Superellipse corners shrink by the
	/// widths times [`Self::apex_scale`].
	pub fn inset(&self, widths: Insets) -> Self {
		let k = self.apex_scale();
		let Insets { top: t, right: r, bottom: b, left: l } = widths;
		let (t, r, b, l) = (t * k, r * k, b * k, l * k);
		Self {
			tl:       (self.tl - Vec2::new(l, t)).max(Vec2::ZERO),
			tr:       (self.tr - Vec2::new(r, t)).max(Vec2::ZERO),
			br:       (self.br - Vec2::new(r, b)).max(Vec2::ZERO),
			bl:       (self.bl - Vec2::new(l, b)).max(Vec2::ZERO),
			exponent: self.exponent,
		}
	}

	/// Radii of a shadow shape spread by `s` px (CSS Backgrounds 3 §7.1.1):
	/// growing keeps sharp corners sharp, shrinking subtracts. Superellipse
	/// corners move by `s` times [`Self::apex_scale`].
	pub fn spread(&self, s: f32) -> Self {
		self.spread_edges(Insets::splat(s))
	}

	/// Spreads each edge independently, preserving sharp outer corners.
	pub fn spread_edges(&self, edges: Insets) -> Self {
		let k = self.apex_scale();
		let adj = |r: f32, delta: f32| {
			let s = delta * k;
			if s >= 0.0 {
				if r >= s || s == 0.0 {
					r + s
				} else {
					let q = r / s - 1.0;
					(r + s * (1.0 + q * q * q)).max(0.0)
				}
			} else {
				(r + s).max(0.0)
			}
		};
		let c = |v: Vec2, x, y| Vec2::new(adj(v.x, x), adj(v.y, y));
		Self {
			tl:       c(self.tl, edges.left, edges.top),
			tr:       c(self.tr, edges.right, edges.top),
			br:       c(self.br, edges.right, edges.bottom),
			bl:       c(self.bl, edges.left, edges.bottom),
			exponent: self.exponent,
		}
	}
}

/// A gradient color stop at `offset` (0..1 along the gradient line/ray).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Stop {
	/// Position along the gradient, usually `0..=1`.
	pub offset: f32,
	/// Stop color (straight alpha; interpolation happens premultiplied).
	pub color:  Rgba,
}

/// Background tiling for gradient and procedural paints (`background-size`,
/// `background-position`, per-axis repetition and `space` gaps).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Tile {
	/// Tile grid origin, relative to the primitive (see [`Paint`]).
	pub origin:  Vec2,
	/// Tile size in logical px.
	pub size:    Size,
	/// Whether each axis repeats; false clips paint outside its one tile.
	pub repeat:  [bool; 2],
	/// Transparent gap after each repeated tile, in logical px.
	pub spacing: Vec2,
}

/// Non-default texture coordinates for an image command.
#[derive(Clone, Copy, Debug)]
pub enum ImageMapping {
	Tile(Tile),
	/// Normalized UVs over a hard-edged patch of a larger image.
	Patch(Rect),
}

/// An analytic rounded rectangle with gradient-normalized implicit distance.
///
/// Exponent 2 uses elliptical corners; larger exponents produce squircle
/// corners. Rendering clamps to 2..=8;
/// nonfinite exponents use 2.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Shape {
	/// Geometry in the current coordinate space.
	pub rect:     Rect,
	/// Per-corner elliptical radii (their own exponent is ignored).
	pub radii:    Radii,
	/// Corner superellipse exponent, clamped to 2..=8.
	pub exponent: f32,
}

/// Retained analytic geometry, smoothly unioned in recording order.
///
/// A smooth union evaluates every shape at every pixel, so a set draws,
/// clips and bounds with its first 64 valid shapes only; later ones are
/// ignored.
///
/// A [`stroked`](Self::stroked) set is the union's outline: wherever the
/// set fills, clips, shapes a layer or refracts, it covers a band along the
/// contour instead of the interior, just inside it or just outside it
/// ([`StrokeAlign`]), so the outline follows every neck and fillet the
/// smooth union forms.
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeSet {
	/// Retained shapes; empty and nonfinite rectangles, and every shape
	/// after the first 64 valid ones, are ignored.
	pub shapes:     Arc<[Shape]>,
	/// Smooth-min blend width in local px; zero is an ordinary union.
	pub smoothness: f32,
	/// Width in local px of the band kept along the contour; `None` keeps
	/// the interior. A width that is not positive keeps nothing.
	pub stroke:     Option<f32>,
	/// The side of the contour the [`Self::stroke`] band lies on.
	pub align:      StrokeAlign,
}

/// The side of a [`ShapeSet`]'s contour its outline band lies on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StrokeAlign {
	/// Just inside the contour: the band stays within the union.
	#[default]
	Inside,
	/// Just outside the contour: the band hugs the union from outside,
	/// following its necks and fillets, and the set's bounds grow by its
	/// width.
	Outside,
}

impl ShapeSet {
	/// Least smoothness, in local px, of the union where two shapes'
	/// contours cross at an angle; `SHAPE_MIN_BLEND` in `shape_math.wgsl`
	/// mirrors it. Below it the union still rounds that crease, more the
	/// wider the angle (from none where the contours meet tangent, so a
	/// shape unioned with itself stays exact, to all of it from ~20°), so a
	/// hard union of two shapes a pixel apart in height or offset shows no
	/// stepped notch. Contours facing each other across a gap or a neck keep
	/// the smoothness given. [`Self::bounds`] counts the bulge it may add.
	pub const MIN_BLEND: f32 = 2.0;

	/// Retains shapes without copying their shared storage.
	pub fn new(shapes: impl Into<Arc<[Shape]>>, smoothness: f32) -> Self {
		Self { shapes: shapes.into(), smoothness, stroke: None, align: StrokeAlign::Inside }
	}

	/// The set as its outline: the band `width` local px wide just inside
	/// or just outside the contour.
	///
	/// # Example
	///
	/// ```ignore
	/// // A 1.5px ring inside two merging capsules, a 1px line around them.
	/// scene.fill_shape(&ShapeSet::new(capsules, 12.0).stroked(1.5, StrokeAlign::Inside), &paint);
	/// scene.fill_shape(&ShapeSet::new(capsules, 12.0).stroked(1.0, StrokeAlign::Outside), &edge);
	/// ```
	#[must_use]
	pub const fn stroked(mut self, width: f32, align: StrokeAlign) -> Self {
		self.stroke = Some(width);
		self.align = align;
		self
	}

	/// How far the set reaches past its shapes' contour: an outside band's
	/// width, else zero.
	pub const fn outset(&self) -> f32 {
		match (self.stroke, self.align) {
			(Some(width), StrokeAlign::Outside) if width.is_finite() => width.max(0.0),
			_ => 0.0,
		}
	}

	/// The shapes that draw: the first [`MAX_SHAPES`] valid ones, none for
	/// an outline without width.
	pub(crate) fn drawn(&self) -> impl Iterator<Item = &Shape> {
		let band = self.stroke.is_none_or(|w| w > 0.0);
		self
			.shapes
			.iter()
			.filter(move |s| band && s.valid())
			.take(MAX_SHAPES as usize)
	}

	/// Conservative local bounds, including every smooth-min bulge and an
	/// outside band.
	pub fn bounds(&self) -> Rect {
		let mut bounds: Option<Rect> = None;
		let mut count = 0;
		for shape in self.drawn() {
			bounds = Some(bounds.map_or(shape.rect, |b| b.union(&shape.rect)));
			count += 1;
		}
		let smoothness = if self.smoothness.is_finite() {
			self.smoothness.max(Self::MIN_BLEND)
		} else {
			Self::MIN_BLEND
		};
		bounds.map_or_default(|b| b.outset(smoothness * 0.25 * (count - 1) as f32 + self.outset()))
	}
}

impl Shape {
	pub(crate) fn valid(&self) -> bool {
		!self.rect.is_empty()
			&& [self.rect.x, self.rect.y, self.rect.w, self.rect.h]
				.iter()
				.all(|v| v.is_finite())
	}
}

/// A vertex in a paint-local triangle mesh.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MeshVertex {
	/// Position relative to the primitive origin.
	pub position: Vec2,
	/// Straight-alpha vertex color.
	pub color:    Rgba,
}

/// Premultiplied barycentric color interpolation. Invalid triangles are
/// skipped.
///
/// Each pixel tests only the triangles whose antialiased edges reach it, at
/// most 64: where more meet within half a device px, the ones reaching
/// deepest count. Coverage past half a device px beyond the vertices' bounds
/// (the fringe of a needle-sharp corner) is dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
	/// Shared vertex storage.
	pub vertices:  Arc<[MeshVertex]>,
	/// Vertex indices, in draw order; first covering interior wins.
	/// Adjacent edge antialiasing is combined to avoid mesh seams.
	pub triangles: Arc<[[u32; 3]]>,
	/// Optional repetition grid; geometry is relative to each tile.
	pub tile:      Option<Tile>,
}

/// How a primitive's covered pixels are colored.
///
/// Gradient geometry is in logical px relative to the primitive's rect
/// top-left (for `fill`, `ring`, `mask`); for `glyphs` and `stroke`, which have
/// no rect, it is in the current coordinate space.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
	/// One color.
	Solid(Rgba),
	/// A linear, radial or conic gradient.
	Gradient(Gradient),
	/// Vertex-colored triangles.
	Mesh(Mesh),
	/// A registered paint kind ([`crate::register_paint`]): its encoder
	/// ([`crate::PaintDesc::encode`]) writes its record from `data`, else
	/// its shader reads `data` (four floats per row, the last row
	/// zero-padded).
	Custom {
		/// The kind's shader.
		kind:   crate::PaintKind,
		/// What its encoder or shader reads.
		data:   Arc<[f32]>,
		/// Optional repetition grid; geometry is then relative to each
		/// tile (kinds without an encoder draw untiled).
		tile:   Option<Tile>,
		/// Translation of the paint's geometry, logical px.
		offset: Vec2,
	},
}

impl From<Rgba> for Paint {
	fn from(c: Rgba) -> Self {
		Self::Solid(c)
	}
}

impl Paint {
	/// Moves the paint's geometry by `(dx, dy)`.
	pub fn translate(&mut self, dx: f32, dy: f32) {
		let d = Vec2::new(dx, dy);
		match self {
			Self::Solid(_) => {},
			Self::Gradient(g) => g.translate(dx, dy),
			Self::Mesh(g) => {
				for v in Arc::make_mut(&mut g.vertices) {
					v.position += d;
				}
			},
			Self::Custom { offset, .. } => {
				*offset += d;
			},
		}
	}

	/// Expresses CSS text paint in the local coordinates of a glyph rotated
	/// clockwise. `shift` locates the original paint relative to its pen.
	pub fn clockwise_local(&self, shift: Vec2) -> Self {
		let mut paint = self.clone();
		let mut map = Affine2::from_cols(-Vec2::Y, Vec2::X, Vec2::new(shift.y, -shift.x));
		let mut tile_axes = |tile: &mut Tile| {
			tile.origin = map.transform_point2(tile.origin + Vec2::X * tile.size.w);
			map.translation = Vec2::Y * tile.size.w;
			tile.size = Size::new(tile.size.h, tile.size.w);
			tile.repeat.swap(0, 1);
			tile.spacing = Vec2::new(tile.spacing.y, tile.spacing.x);
		};
		match &mut paint {
			Self::Solid(_) => {},
			Self::Gradient(gradient) => {
				if let Some(tile) = &mut gradient.tile {
					tile_axes(tile);
				}
				gradient.pre_transform(map);
			},
			Self::Mesh(mesh) => {
				if let Some(tile) = &mut mesh.tile {
					tile_axes(tile);
				}
				for vertex in Arc::make_mut(&mut mesh.vertices) {
					vertex.position = map.transform_point2(vertex.position);
				}
			},
			Self::Custom { tile, offset, .. } => {
				if let Some(tile) = tile {
					tile_axes(tile);
				}
				*offset = map.transform_point2(*offset);
			},
		}
		paint
	}

	/// Tiles the paint's geometry with `tile` when the paint supports tiling.
	pub const fn set_tile(&mut self, tile: Tile) {
		match self {
			Self::Solid(_) => {},
			Self::Gradient(g) => g.tile = Some(tile),
			Self::Mesh(g) => g.tile = Some(tile),
			Self::Custom { tile: t, .. } => *t = Some(tile),
		}
	}
}

/// A CSS `box-shadow` entry.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Shadow {
	/// Offset `[x, y]` in logical px.
	pub offset: Vec2,
	/// CSS blur radius; the Gaussian sigma is `blur / 2`.
	pub blur:   f32,
	/// Spread distance (negative shrinks the shadow shape).
	pub spread: f32,
	/// Shadow color.
	pub color:  Rgba,
	/// Inset shadow (drawn inside the box) instead of an outer drop.
	pub inset:  bool,
}

/// Opaque handle to a rasterized glyph, interpreted by the [`GlyphSource`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey(pub u64);

/// What a glyph bitmap's texels hold, and so which atlas array stores it.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum GlyphFormat {
	/// A8 coverage, one byte a texel (the A8 array).
	#[default]
	Mask,
	/// A color (emoji) bitmap in premultiplied RGBA (the RGBA array).
	Color,
	/// Subpixel (`ClearType`) coverage: the coverage of the pixel's red,
	/// green and blue stripes, alpha unused (the RGBA array). Only the
	/// images of the keys [`GlyphSource::subpixel`] names, which the renderer
	/// draws where each stripe can blend on its own.
	#[cfg(windows)]
	Lcd,
}

impl GlyphFormat {
	/// Whether its texels are RGBA (the RGBA array) rather than A8.
	pub const fn rgba(self) -> bool {
		!matches!(self, Self::Mask)
	}

	/// Whether it holds subpixel coverage (`Lcd`, Windows only).
	pub const fn subpixel(self) -> bool {
		cfg_select! {
			windows => matches!(self, Self::Lcd),
			_ => false,
		}
	}
}

/// A glyph bitmap in device px.
#[derive(Clone, Debug, Default)]
pub struct GlyphImage {
	/// Bitmap width in device px.
	pub width:  u32,
	/// Bitmap height in device px.
	pub height: u32,
	/// Horizontal bearing: bitmap left minus pen x, device px.
	pub left:   i32,
	/// Vertical bearing: distance from the baseline up to the bitmap top, device
	/// px.
	pub top:    i32,
	/// Texel rows as `format` says: `width` bytes each for A8 coverage,
	/// `4 * width` for RGBA.
	pub data:   Vec<u8>,
	/// What the texels hold.
	pub format: GlyphFormat,
}

/// A glyph the renderer draws on the GPU into its atlas slot instead of
/// uploading a bitmap ([`GlyphSource::scene`]): stencil-text's OpenType SVG
/// color glyphs, whose documents only svg-gfx can lower.
#[derive(Debug)]
pub struct GlyphScene {
	/// Slot width in device px.
	pub width:  u32,
	/// Slot height in device px.
	pub height: u32,
	/// Horizontal bearing: slot left minus pen x, device px.
	pub left:   i32,
	/// Vertical bearing: distance from the baseline up to the slot top,
	/// device px.
	pub top:    i32,
	/// What the slot shows: device px with the slot's top-left at the
	/// origin, drawn at scale 1 over transparency. Its own glyph runs are
	/// not drawn.
	pub scene:  Scene,
	/// True for the color atlas (premultiplied RGBA); false keeps only the
	/// scene's alpha as A8 coverage, as a color glyph's shadow wants.
	pub color:  bool,
}

/// Lazily rasterizes glyphs for the atlas on first use.
///
/// The atlas caches bitmaps by [`GlyphKey`] for the renderer's lifetime, so a
/// key must always name the same bitmap; switching to a source with its own
/// key space requires
/// [`Renderer::reset_caches`](crate::Renderer::reset_caches).
pub trait GlyphSource {
	/// Bitmap for `key`, or `None` for glyphs with no ink (spaces).
	fn rasterize(&mut self, key: GlyphKey) -> Option<GlyphImage>;

	/// The scene the GPU draws `key` from, for a glyph that has one; asked
	/// before [`rasterize`](Self::rasterize) on every atlas miss, so `None`
	/// (the default) leaves the glyph to the bitmap path.
	fn scene(&mut self, _key: GlyphKey) -> Option<GlyphScene> {
		None
	}

	/// Whether [`rasterize_batch`](Self::rasterize_batch) generally costs less
	/// than rasterizing many keys one by one.
	fn supports_parallel_rasterization(&self) -> bool {
		false
	}

	/// Fills each result with the same bitmap as [`rasterize`](Self::rasterize)
	/// without reordering jobs.
	fn rasterize_batch(&mut self, jobs: &mut [(GlyphKey, Option<GlyphImage>)]) {
		for (key, image) in jobs {
			*image = self.rasterize(*key);
		}
	}

	/// The subpixel (`ClearType`) variant of grayscale glyph `key` for text in
	/// `ink`: the key of a [`GlyphFormat::Lcd`] image the renderer draws
	/// instead where each of a pixel's color stripes can blend on its own
	/// (an opaque backing, on the display's pixel grid), keeping `key`
	/// elsewhere. `None` (the default) draws `key` everywhere.
	#[cfg(windows)]
	fn subpixel(&mut self, _key: GlyphKey, _ink: Rgb8) -> Option<GlyphKey> {
		None
	}
}

/// A recorded glyph run as the atlas prepass places it
/// ([`Scene::glyph_runs`]).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct RunGlyphs<'a> {
	/// Its placement key: its glyph keys and their count, folded.
	pub hash:   u64,
	/// Its glyphs.
	pub glyphs: &'a [GlyphInstance],
	/// Its solid ink when it draws without effects: the ink its glyphs'
	/// subpixel variants are for (`GlyphSource::subpixel`).
	#[cfg(windows)]
	pub ink:    Option<Rgb8>,
}

/// A positioned glyph.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GlyphInstance {
	/// Which glyph bitmap to draw.
	pub key: GlyphKey,
	/// Pen x in logical px, already aligned to the device pixel grid.
	pub x:   f32,
	/// Baseline y in logical px, already aligned to the device pixel grid.
	pub y:   f32,
}

/// Optional per-glyph animation, applied around the glyph ink center.
/// Blur is sigma in post-scale local px; missing entries use identity.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GlyphEffect {
	/// Ink translation in local px.
	pub offset:  Vec2,
	/// Scale about the ink center; negative components mirror the bitmap.
	pub scale:   Vec2,
	/// Alpha multiplier, clamped to 0..=1.
	pub opacity: f32,
	/// Gaussian sigma in post-scale local px.
	pub blur:    f32,
}

impl GlyphEffect {
	/// Expresses this physical effect in a glyph's clockwise-turned axes.
	pub fn clockwise_local(self) -> Self {
		Self {
			offset: Vec2::new(self.offset.y, -self.offset.x),
			scale: Vec2::new(self.scale.y, self.scale.x),
			..self
		}
	}
}

impl Default for GlyphEffect {
	fn default() -> Self {
		Self { offset: Vec2::ZERO, scale: Vec2::ONE, opacity: 1.0, blur: 0.0 }
	}
}

/// Retains a renderer image until the last lease and scene reference are
/// dropped.
#[derive(Clone, Debug)]
pub struct ImageLease(pub(crate) Arc<ImageRetirement>);

impl ImageLease {
	/// The retained image handle.
	pub fn id(&self) -> ImageId {
		self.0.image
	}
}

#[derive(Debug)]
pub struct ImageRetirement {
	pub image: ImageId,
	pub queue: Weak<Mutex<Vec<ImageId>>>,
}

impl Drop for ImageRetirement {
	fn drop(&mut self) {
		if let Some(queue) = self.queue.upgrade() {
			queue.lock().push(self.image);
		}
	}
}

/// Handle to an image uploaded with
/// [`Renderer::upload_image`](crate::Renderer::upload_image).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageId(pub(crate) u64);

pub use stencil_color::sampling::Sampling;

/// Dash pattern for [`Scene::stroke`], with alternating lengths and a starting
/// offset.
#[derive(Clone, Debug, PartialEq)]
pub struct Dash {
	/// Alternating on/off lengths in logical px; odd lengths repeat twice.
	pub pattern: Vec<f32>,
	/// Distance into the pattern at the start of the line.
	pub offset:  f32,
}

/// A filter step for [`Layer::filters`] / [`Layer::backdrop`] (CSS
/// `filter` / `backdrop-filter`), applied in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
	/// An ordered filter graph with independently addressable primitive results.
	Graph(Arc<crate::FilterGraph>),
	/// Four rows on straight sRGB RGBA; fifth column is bias.
	ColorMatrix([[f32; 5]; 4]),
	/// Converts premultiplied sRGB luminance to alpha for luminance masks.
	/// Unlike a straight-alpha color matrix, preserves source opacity.
	LuminanceToAlpha,
	/// Gaussian blur with this sigma in logical px (CSS `blur(r)` has sigma
	/// `r`).
	Blur(f32),
	/// CSS `saturate()` matrix in sRGB.
	Saturate(f32),
	/// CSS `brightness()` (linear slope in sRGB).
	Brightness(f32),
	/// CSS `opacity()`.
	Opacity(f32),
	/// CSS `drop-shadow()` of the layer's alpha.
	DropShadow {
		/// Offset in logical px.
		offset: Vec2,
		/// Gaussian sigma in logical px.
		sigma:  f32,
		/// Shadow color.
		color:  Rgba,
	},
	/// A registered filter pass ([`crate::register_filter`]): its shader's
	/// passes in turn over the filter's input.
	Custom {
		/// The registered pass.
		kind:   crate::FilterKind,
		/// What its shader reads (`fp.v[0..]`), at most
		/// [`crate::MAX_FILTER_PARAMS`]; a spatial kind's first
		/// [`crate::MAX_SPATIAL_PARAMS`] (see [`crate::Spatial`]).
		params: smallvec::SmallVec<[[f32; 4]; 4]>,
		/// The image its shader reads as `aux`; `None`: the filter's input.
		/// A removed image skips the filter.
		aux:    Option<ImageId>,
		/// Local geometry its shader reads at data row `fp.row`
		/// (`shape_sample` in a spatial kind's module).
		shape:  Option<ShapeSet>,
	},
	/// Liquid glass over the backdrop ([`crate::Glass`], CSS
	/// `backdrop-filter: glass()`): a backdrop filter only, shaped by the
	/// layer; among a layer's own filters it changes nothing.
	Glass(crate::Glass),
	/// Three `feDisplacementMap`s (one scale per R, G, B output channel) using
	/// the map's R/G as x/y offsets, combined with screen blend.
	Displacement {
		/// Displacement map stretched over the backdrop shape (or layer bounds).
		map:      ImageId,
		/// Displacement scale per output channel, logical px.
		scale:    [f32; 3],
		/// Blur sigma applied to the source before displacing.
		pre_blur: f32,
	},
}

impl Filter {
	/// Ink drawn black, its coverage kept: what [`Layer::vibrancy`] draws
	/// where it [is black](Vibrancy::is_black).
	pub const BLACK_INK: Self =
		Self::ColorMatrix([[0.0; 5], [0.0; 5], [0.0; 5], [0.0, 0.0, 0.0, 1.0, 0.0]]);

	/// Local region outside which this filter preserves its input, if bounded.
	pub fn area(&self) -> Option<Rect> {
		match self {
			Self::Custom { kind, params, .. } => kind.area(params),
			_ => None,
		}
	}

	/// Uploaded images the filter samples besides its input.
	pub(crate) fn images(&self) -> impl Iterator<Item = ImageId> + '_ {
		let direct = match self {
			Self::Displacement { map, .. } => Some(*map),
			Self::Custom { aux, .. } => *aux,
			_ => None,
		};
		let graph = match self {
			Self::Graph(graph) => Some(&**graph),
			_ => None,
		};
		direct
			.into_iter()
			.chain(graph.into_iter().flat_map(crate::FilterGraph::images))
	}

	pub(crate) fn contents(&self) -> impl Iterator<Item = (&Arc<Fragment>, Rect)> + '_ {
		let graph = match self {
			Self::Graph(graph) => Some(&**graph),
			_ => None,
		};
		graph.into_iter().flat_map(crate::FilterGraph::contents)
	}
}

/// Border / outline side style: solid, or dashes / round dots laid out along
/// the rounded perimeter with a whole number of periods per side.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineStyle {
	/// Continuous stroke.
	#[default]
	Solid,
	/// Dashes about three widths long (at least 2 px) with equal gaps.
	Dashed,
	/// Round dots of the side's width in diameter.
	Dotted,
}

/// `mix-blend-mode` and Porter–Duff operators for compositing layers.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BlendMode {
	// CSS modes, in the order used by shaders/blend.wgsl.
	/// Source-over.
	#[default]
	Normal     = 0,
	/// Multiply source and backdrop channels.
	Multiply   = 1,
	/// Multiply the complements and invert.
	Screen     = 2,
	/// Multiply or screen according to the backdrop.
	Overlay    = 3,
	/// Use the darker channel.
	Darken     = 4,
	/// Use the lighter channel.
	Lighten    = 5,
	/// Brighten the backdrop using the source.
	ColorDodge = 6,
	/// Darken the backdrop using the source.
	ColorBurn  = 7,
	/// Multiply or screen according to the source.
	HardLight  = 8,
	/// Lighten or darken the backdrop with a softer curve.
	SoftLight  = 9,
	/// Use the absolute difference.
	Difference = 10,
	/// A softer difference.
	Exclusion  = 11,
	/// Use source hue with backdrop saturation and luminosity.
	Hue        = 12,
	/// Use source saturation with backdrop hue and luminosity.
	Saturation = 13,
	/// Use source hue and saturation with backdrop luminosity.
	Color      = 14,
	/// Use source luminosity with backdrop hue and saturation.
	Luminosity = 15,
	/// `plus-lighter`: adds the layer to the parent (`Cs + Cd`, clamped).
	/// Over a [`Self::DestinationOut`] knockout of the same coverage it
	/// replaces the parent's pixels instead of blending over them.
	Plus       = 16,
	/// Canvas `destination-out`: removes the parent where the layer has alpha.
	DestinationOut,
	/// Multiplies the parent by this layer's alpha over its entire bounds.
	DestinationIn,
	/// Keeps only the layer's portion outside the parent over its entire bounds.
	SourceOut  = 19,
	/// Keeps the non-overlapping portions of the parent and layer.
	Xor        = 20,
}

impl BlendMode {
	/// A transparent source still clears its destination over the layer's
	/// bounds.
	pub(crate) const fn clears_transparent(self) -> bool {
		matches!(self, Self::DestinationIn | Self::SourceOut)
	}

	/// This operation needs the backdrop as shader input.
	pub(crate) const fn needs_destination(self) -> bool {
		!matches!(
			self,
			Self::Normal
				| Self::Screen
				| Self::Exclusion
				| Self::Plus
				| Self::DestinationIn
				| Self::DestinationOut
				| Self::Xor
		)
	}
}

/// Backdrop-aware ink, Apple's `vibrantColorMatrix`.
///
/// The layer's content
/// keeps only its alpha (glyph and icon coverage times the ink's alpha), and
/// its color comes from what lies under it, `clamp(backdrop + bias)` per
/// channel on unpremultiplied values. The bias darkens toward black in a
/// light appearance (primary −1, keeping a trace of the backdrop's hue only
/// through a translucent ink) and lightens toward white in a dark one.
///
/// The backdrop is what a backdrop filter of the layer would read (the
/// parent's pixels so far, composed through see-through layers up to the
/// backdrop root). Inside a layer with a backdrop filter (the glass) that
/// root's raster starts with its own filtered backdrop, so the ink reads the
/// processed face the glass shows rather than the glass's fill alone.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Vibrancy {
	/// How strongly the ink departs from the backdrop.
	pub level: VibrancyLevel,
	/// The dark appearance: the ink lightens toward white.
	pub dark:  bool,
}

/// [`Vibrancy`] tiers (`-stencil-vibrancy: primary | secondary | tertiary`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VibrancyLevel {
	/// Labels: near black (light) or near white (dark).
	Primary,
	/// Secondary labels and symbols.
	Secondary,
	/// Tertiary labels, placeholders.
	Tertiary,
}

impl Vibrancy {
	/// The bias added to every color channel of the backdrop: light −1.0,
	/// −0.55, −0.3; dark +0.95, +0.55, +0.3 (primary, secondary, tertiary).
	pub const fn bias(self) -> f32 {
		match (self.level, self.dark) {
			(VibrancyLevel::Primary, false) => -1.0,
			(VibrancyLevel::Secondary, false) => -0.55,
			(VibrancyLevel::Tertiary, false) => -0.3,
			(VibrancyLevel::Primary, true) => 0.95,
			(VibrancyLevel::Secondary, true) => 0.55,
			(VibrancyLevel::Tertiary, true) => 0.3,
		}
	}

	/// Whether the ink is black whatever lies under it (its [`Self::bias`]
	/// takes white to black): [`Filter::BLACK_INK`] then draws the same
	/// without reading the backdrop.
	pub const fn is_black(self) -> bool {
		self.bias() <= -1.0
	}
}

/// Gradient alpha mask for a layer (`mask-image: *-gradient(...)`), geometry
/// relative to the layer bounds' top-left.
#[derive(Clone, Debug, PartialEq)]
pub enum Mask {
	/// Linear alpha ramp.
	Linear {
		/// Offset-0 point.
		start:     Vec2,
		/// Offset-1 point.
		end:       Vec2,
		/// `(offset, alpha)` stops in ascending order.
		stops:     Vec<(f32, f32)>,
		/// Repeat the stop range along the line.
		repeating: bool,
	},
	/// Elliptical alpha ramp.
	Radial {
		/// Ellipse center.
		center:    Vec2,
		/// Ellipse radii.
		radius:    Vec2,
		/// `(offset, alpha)` stops in ascending order.
		stops:     Vec<(f32, f32)>,
		/// Repeat the stop range outward as concentric rings.
		repeating: bool,
	},
	/// Alpha swept clockwise around a center.
	Conic {
		/// Sweep center.
		center:    Vec2,
		/// Direction of offset 0, in radians clockwise from up.
		angle:     f32,
		/// `(offset, alpha)` stops in ascending order; offset 1 is a full turn.
		stops:     Vec<(f32, f32)>,
		/// Repeat the stop range around the turn.
		repeating: bool,
	},
}

/// Where backdrop effects inside a compositing group can read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackdropScope {
	/// Derive the backdrop root from the group's compositing effects.
	#[default]
	Auto,
	/// Begin at the group's own transparent surface.
	Isolate,
	/// Let effects read through the group to its parent's backdrop.
	Inherit,
}

/// Coverage applied after a layer's filters, in layer-local coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum LayerOutputClip {
	/// Analytic rounded rectangle.
	Rounded(Rect, Radii),
	/// A filled retained vector path.
	Path(Path, FillRule),
}

/// An offscreen compositing group (CSS stacking context with effects).
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
	/// Content bounds in the layer's local px; content outside is dropped.
	pub bounds:         Rect,
	/// Local px to parent px, may include perspective.
	pub transform:      stencil_math::Mat4,
	/// Group opacity.
	pub opacity:        f32,
	/// Rounded clip on the content (local px), applied before filters.
	pub clip:           Option<(Rect, Radii)>,
	/// Coverage applied to the composited foreground and backdrop.
	pub output_clip:    Option<LayerOutputClip>,
	/// Shared analytic clip for content and filtered backdrop, in local px.
	pub shape:          Option<ShapeSet>,
	/// Filters applied to the rendered content, in order.
	pub filters:        Vec<Filter>,
	/// Backdrop filters applied to the parent content under `backdrop_shape`.
	pub backdrop:       Vec<Filter>,
	/// Shape (local px) the filtered backdrop is clipped to.
	pub backdrop_shape: Option<(Rect, Radii)>,
	/// Gradient alpha mask.
	pub mask:           Option<Mask>,
	/// Where effects inside this group can read their backdrops.
	pub backdrop_scope: BackdropScope,
	/// Blend mode into the parent.
	pub blend:          BlendMode,
	/// Texels per local px of the layer's raster (device scale times the
	/// layer's screen-space scale, see [`raster_scale`](crate::raster_scale)).
	/// `None` follows the parent scale multiplied by the transform's maximum
	/// stretch. An explicit value can increase that density, not reduce it;
	/// the device texture limit still applies. Glyph bitmaps and bearings use
	/// this explicit producer density, or inherit the enclosing producer's
	/// density when absent. They retain their logical size even when vector
	/// content raises the render target's density.
	pub raster_scale:   Option<f32>,
	/// Raster translation: the layer's texel grid is shifted so local `x`
	/// maps to texel `x·scale + offset` (fractions of a texel, Chrome's
	/// `raster_translation`). With the screen translation's fractional device
	/// px here and a 1:1 raster scale, texels land exactly on device pixels.
	/// `None`: grid at local 0, and a 1:1 axis-aligned layer is nudged onto
	/// the parent's pixel grid at composite time instead.
	pub raster_offset:  Option<Vec2>,
	/// Raster at exactly `raster_scale` even where the transform magnifies
	/// past it, upsampling the raster to composite. For transient motion
	/// that settles at an exact scale (a canvas held through a zoom-in
	/// gesture keeps its cached rasters instead of re-rasterizing each
	/// frame); without it an explicit density is only ever raised.
	pub raster_hold:    bool,
	/// The value slot whose values replace opacity and transform when
	/// compositing ([`crate::SlotId`]).
	pub slot:           Option<crate::SlotId>,
	/// Sense the backdrop: statistics of what lies under the layer, read
	/// where a backdrop filter would read it (its `backdrop_shape`'s bounds,
	/// else its `shape`'s, else its bounds) and delivered to the request's
	/// sink a frame or two later ([`crate::Sense`]). Sensed again only when
	/// that backdrop changes. Needs no backdrop filter.
	pub sense:          Option<crate::Sense>,
	/// Composite the content as backdrop-aware ink ([`Vibrancy`]) instead of
	/// in its own colors. Read over the layer's bounds; where nothing can be
	/// read (the bounds miss the parent), the content composites as it is.
	pub vibrancy:       Option<Vibrancy>,
}

impl Layer {
	/// A plain layer over `bounds` with identity transform and no effects.
	pub const fn new(bounds: Rect) -> Self {
		Self {
			bounds,
			transform: stencil_math::Mat4::IDENTITY,
			opacity: 1.0,
			clip: None,
			output_clip: None,
			shape: None,
			filters: Vec::new(),
			backdrop: Vec::new(),
			backdrop_shape: None,
			mask: None,
			backdrop_scope: BackdropScope::Auto,
			blend: BlendMode::Normal,
			raster_scale: None,
			raster_offset: None,
			raster_hold: false,
			slot: None,
			sense: None,
			vibrancy: None,
		}
	}

	/// Uses exactly the producer's grid (up to the target texture limit).
	/// A glyph's baked density and phase must not be renegotiated while
	/// planning the layer that contains it.
	pub const fn set_raster_grid(&mut self, density: f32, offset: Vec2) {
		self.raster_scale = Some(density);
		self.raster_offset = Some(offset);
		self.raster_hold = true;
	}

	pub(crate) fn filter_contents(&self) -> impl Iterator<Item = (&Arc<Fragment>, Rect)> + '_ {
		self
			.filters
			.iter()
			.chain(&self.backdrop)
			.flat_map(Filter::contents)
	}

	/// Local bounds and corner radii of the backdrop this layer reads.
	pub(crate) fn backdrop_coverage(&self) -> Option<(Rect, Radii)> {
		if !self.reads_backdrop() {
			return None;
		}
		self
			.shape
			.as_ref()
			.map(|s| (s.bounds(), Radii::ZERO))
			.or(self.backdrop_shape)
			.or_else(|| {
				self
					.backdrop
					.is_empty()
					.then_some((self.bounds, Radii::ZERO))
			})
	}

	/// Conservative local bounds for the clipped backdrop composite, without
	/// shrinking the unfiltered source region sampled by its effects.
	pub(crate) fn clipped_backdrop_bounds(&self, shape: Rect) -> Rect {
		let bounds = self
			.clip
			.as_ref()
			.map_or(shape, |(rect, _)| shape.intersect(rect));
		match &self.output_clip {
			Some(LayerOutputClip::Rounded(rect, _)) => bounds.intersect(rect),
			Some(LayerOutputClip::Path(path, _)) => bounds.intersect(&path.bounds()),
			None => bounds,
		}
	}

	/// Whether the layer reads what lies under it: a backdrop filter, vibrant
	/// ink, or a backdrop sense where senses are read back (off the web).
	pub(crate) const fn reads_backdrop(&self) -> bool {
		!self.backdrop.is_empty() || self.vibrancy.is_some() || (cfg!(native) && self.sense.is_some())
	}
}

/// Identity of a [`Fragment`]: the renderer keeps one canvas per id.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FragmentId(u64);

impl FragmentId {
	/// A process-unique id (global `AtomicU64`, never 0).
	pub fn next() -> Self {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		Self(NEXT.fetch_add(1, Ordering::Relaxed))
	}

	/// The raw id, for hashing and diagnostics.
	pub(crate) const fn get(self) -> u64 {
		self.0
	}
}

mod repeats;
pub use repeats::RepeatDrawing;

/// A display list recorded on its own, drawn by the renderer into a retained
/// canvas and composited wherever a scene references it (`Scene::fragment`).
#[derive(Debug)]
pub struct Fragment {
	/// The canvas identity this recording belongs to.
	pub id:      FragmentId,
	/// Bumped by the recorder whenever `scene` or `size` changes; equal
	/// versions of one id promise identical content.
	pub version: u64,
	/// Logical size; the recording is clipped to `[0, 0, size[0], size[1]]`.
	pub size:    Size,
	/// Where the recording's top-left lies in the space of what it records
	/// (a retained element's border box): negative where that content
	/// paints above or left of it (overflowing children, shadows). Drawing
	/// the fragment at `place + origin` puts the content at `place`.
	pub origin:  Vec2,
	/// The recording, in fragment-local logical px (origin = top-left).
	pub scene:   Scene,
}

// Equal versions of a fragment id promise identical content.
impl PartialEq for Fragment {
	fn eq(&self, other: &Self) -> bool {
		self.id == other.id && self.version == other.version
	}
}

/// Inline when solid, otherwise a shared immutable paint in the recording.
#[derive(Clone, Copy, Debug)]
pub enum PaintRef {
	Solid(Rgba),
	Complex(u32),
}

impl PaintRef {
	#[inline]
	pub(crate) fn with<T>(self, scene: &Scene, f: impl FnOnce(&Paint) -> T) -> T {
		match self {
			Self::Solid(c) => f(&Paint::Solid(c)),
			Self::Complex(id) => f(scene.data.paint(id)),
		}
	}
}

/// Ordinary boxes need only one radius (and their exponent). Preserve even
/// signed zero and NaN payloads when deciding whether all eight components
/// can share a value.
#[derive(Clone, Copy, Debug)]
pub enum Corners {
	All(f32, f32),
	Full(u32),
}

impl Corners {
	#[inline]
	pub(crate) fn get(self, scene: &Scene) -> Radii {
		match self {
			Self::All(r, exponent) => Radii::all(r).with_exponent(exponent),
			Self::Full(id) => *scene.data.corners(id),
		}
	}
}

/// A `Range<usize>` without the iterator state/API, so it can be `Copy`.
#[derive(Clone, Copy, Debug)]
pub struct Span {
	start: usize,
	end:   usize,
}

impl Span {
	pub(crate) const fn range(self) -> Range<usize> {
		self.start..self.end
	}

	/// Imports just this slice and addresses it in the new arena.
	fn copy_to<T: Copy>(&mut self, src: &[T], dst: &mut Vec<T>) {
		let start = dst.len();
		dst.extend_from_slice(&src[self.range()]);
		*self = Self { start, end: dst.len() };
	}

	const fn shift(&mut self, by: usize) {
		self.start += by;
		self.end += by;
	}
}

/// The hot command stream owns no resources. In particular appending it is a
/// slice copy, and clearing it never dispatches on the recorded variants.
#[derive(Clone, Copy, Debug)]
pub enum Cmd {
	PushLayer(u32),
	PopLayer,
	PushClip(Rect, Radii),
	PopClip,
	FillPath {
		path:  u32,
		rule:  FillRule,
		edges: Edges,
		paint: PaintRef,
	},
	StrokePath {
		path:   u32,
		stroke: u32,
		edges:  Edges,
		paint:  PaintRef,
	},
	PushPathClip {
		path:  u32,
		rule:  FillRule,
		edges: Edges,
	},
	FillShape {
		shape: u32,
		paint: PaintRef,
	},
	GlyphsEffects {
		range:   Span,
		effects: Span,
		paint:   PaintRef,
	},
	Fill {
		rect:  Rect,
		radii: Corners,
		paint: PaintRef,
	},
	Border {
		rect:  Rect,
		radii: Radii,
		style: u32,
	},
	Ring {
		rect:  Rect,
		radii: Corners,
		width: f32,
		paint: PaintRef,
	},
	Shadow {
		rect:   Rect,
		radii:  Radii,
		shadow: u32,
	},
	Glyphs {
		range: Span,
		paint: PaintRef,
	},
	Deferred {
		source:    u32,
		transform: Affine2,
	},
	Image {
		rect:     Rect,
		radii:    Corners,
		image:    ImageId,
		opacity:  f32,
		sampling: Sampling,
		mapping:  Option<u32>,
	},
	Mask {
		rect:  Rect,
		mask:  ImageId,
		paint: PaintRef,
	},
	#[cfg(feature = "custom-gpu")]
	Node {
		rect:  Rect,
		radii: Radii,
		node:  u32,
	},
	Stroke {
		points:     Span,
		width:      f32,
		paint:      PaintRef,
		dash:       Option<u32>,
		round_caps: bool,
	},
	Fragment {
		rect:     Rect,
		fragment: u32,
	},
}

const _: () = assert!(std::mem::size_of::<Cmd>() <= 64);

/// A read-only view of a scene command, with retained payloads resolved.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum RecordedCommand<'a> {
	/// Intersects drawing with a rounded rectangular clip.
	PushClip(Rect, Radii),
	/// Removes the most recently pushed clip.
	PopClip,
	/// Begins an offscreen layer or other compositing group.
	PushLayer(&'a Layer),
	/// Composites the most recently pushed layer.
	PopLayer,
	/// Fills a path in local paint coordinates.
	FillPath {
		/// The outline in its local coordinates.
		path:      &'a Path,
		/// How overlapping contours determine the interior.
		rule:      FillRule,
		/// How to sample the fill boundary.
		edges:     Edges,
		/// Placement of the path in the scene.
		transform: Affine2,
		/// The local fill paint.
		paint:     &'a Paint,
	},
	/// Draws a prepared stroke along a path.
	StrokePath {
		/// The centerline in its local coordinates.
		path:      &'a Path,
		/// The stroke whose local width and joins define the outline.
		stroke:    &'a PreparedStroke,
		/// How to sample the stroke boundary.
		edges:     Edges,
		/// Placement of the path and its stroke in the scene.
		transform: Affine2,
		/// The local stroke paint.
		paint:     &'a Paint,
	},
	/// Draws pixels evaluated at the final device scale.
	Deferred {
		/// The immutable source of the pixels.
		source:    &'a Arc<dyn DeferredRaster>,
		/// Placement of the source in the scene.
		transform: Affine2,
	},
	/// A command whose payload is not available through this inspection API.
	Other,
}

impl AsMut<Self> for Scene {
	fn as_mut(&mut self) -> &mut Self {
		self
	}
}

/// The payload arrays have identical ownership/relocation rules. Keep their
/// origin, capacity reservation and both append paths together: a new arena
/// cannot accidentally keep data from a previous recording after `clear`.
macro_rules! arenas {
	($( $(#[$attr:meta])* $field:ident : $ty:ty ),+ $(,)?) => {
		#[derive(Clone, Default, Debug)]
		struct Buffers { $( $(#[$attr])* $field: Vec<$ty>, )+ }

		// Most small retained chunks have only inline boxes and glyphs. Don't
		// put a dozen empty Vec headers into each of them.
		#[derive(Clone, Default)]
		pub struct Arenas(Option<Box<Buffers>>);

		impl fmt::Debug for Arenas {
			fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
				match self.0.as_deref() {
					Some(b) => fmt::Debug::fmt(b, f),
					None => fmt::Debug::fmt(&Buffers::default(), f),
				}
			}
		}

		#[derive(Default, PartialEq)]
		struct Bases { $( $(#[$attr])* $field: usize, )+ }

		/// Rebases handles after a move, or imports just one command's payloads.
		trait Remap {
			$( $(#[$attr])* #[doc = concat!("Maps a `", stringify!($field), "` arena handle.")]
			fn $field(&mut self, id: u32) -> u32; )+
			/// Maps a slice of glyph instances.
			fn glyphs(&mut self, span: &mut Span);
			/// Maps a slice of glyph effects.
			fn effects(&mut self, span: &mut Span);
			/// Maps a slice of stroke vertices.
			fn points(&mut self, span: &mut Span);
		}

		impl Remap for (&Bases, [usize; 3]) {
			$( $(#[$attr])* fn $field(&mut self, id: u32) -> u32 {
				arena_index(id as usize + self.0.$field)
			} )+
			fn glyphs(&mut self, span: &mut Span) { span.shift(self.1[0]); }
			fn effects(&mut self, span: &mut Span) { span.shift(self.1[1]); }
			fn points(&mut self, span: &mut Span) { span.shift(self.1[2]); }
		}

		impl Remap for (&Scene, &mut Scene) {
			$( $(#[$attr])* fn $field(&mut self, id: u32) -> u32 {
				store(&mut self.1.data.write().$field, self.0.data.$field(id).clone())
			} )+
			fn glyphs(&mut self, span: &mut Span) {
				span.copy_to(&self.0.glyphs, &mut self.1.glyphs);
			}
			fn effects(&mut self, span: &mut Span) {
				span.copy_to(&self.0.glyph_effects, &mut self.1.glyph_effects);
			}
			fn points(&mut self, span: &mut Span) {
				span.copy_to(&self.0.points, &mut self.1.points);
			}
		}

		impl Arenas {
			#[inline]
			fn write(&mut self) -> &mut Buffers { self.0.get_or_insert_with(Box::default) }

			fn bases(&self) -> Bases {
				self.0.as_ref().map_or_else(Bases::default, |b| Bases {
					$( $(#[$attr])* $field: b.$field.len(), )+
				})
			}
			fn clear(&mut self) {
				if let Some(b) = self.0.as_mut() { $( $(#[$attr])* b.$field.clear(); )+ }
			}
			fn reserve_like(&mut self, other: &Self) {
				if let Some(src) = other.0.as_ref() {
					let dst = self.write();
					$( $(#[$attr])* dst.$field.reserve_exact(src.$field.len()); )+
				}
			}
			fn reserve_append(&mut self, other: &Self) {
				if let Some(src) = other.0.as_ref() {
					let dst = self.write();
					$( $(#[$attr])* dst.$field.reserve(src.$field.len()); )+
				}
			}
			fn append(&mut self, other: &mut Self) {
				if let Some(src) = other.0.as_mut() {
					let dst = self.write();
					$( $(#[$attr])* dst.$field.append(&mut src.$field); )+
				}
			}
			$( $(#[$attr])* #[inline] pub(crate) fn $field(&self, id: u32) -> &$ty {
				&self.0.as_ref().expect("command references an arena").$field[id as usize]
			} )+
		}
	};
}

arenas! {
	paint: Arc<Paint>,
	corners: Radii,
	layer: Arc<Layer>,
	path: (crate::Path, stencil_math::Affine2),
	stroke: PreparedStroke,
	shape: ShapeSet,
	border: (Insets, [Rgba; 4], [LineStyle; 4]),
	shadow: Shadow,
	deferred: Arc<dyn DeferredRaster>,
	image_mapping: ImageMapping,
	fragment: Arc<Fragment>,
	dash: Arc<Dash>,
	#[cfg(feature = "custom-gpu")]
	node: crate::node::NodeRef,
}

#[inline]
fn arena_index(len: usize) -> u32 {
	u32::try_from(len).expect("scene arena exceeds u32")
}

#[inline]
fn store<T>(arena: &mut Vec<T>, value: T) -> u32 {
	let id = arena_index(arena.len());
	arena.push(value);
	id
}

/// A fragment draw or a layer with graph fragment inputs, among the scene's own
/// image uses.
#[derive(Copy, Clone, Debug)]
struct Ref {
	/// Index of the command.
	cmd:    u32,
	/// How many of the scene's own image uses were recorded before it.
	images: u32,
	/// Number of own layer slots before this reference.
	slots:  u32,
}

/// What a scene draws itself and through the fragments it references,
/// nested ones included. A scene in an `Arc<Fragment>` never changes, so a
/// scene referencing it reads this instead of walking it.
#[derive(Clone, Debug)]
struct Reach {
	/// Every image sampled, once each, in order of first use.
	images: Box<[ImageId]>,
	/// Whether a render node is drawn.
	#[cfg(feature = "custom-gpu")]
	nodes:  bool,
}

/// Names what a scene has recorded: 0 until asked for and again after every
/// mutation, process-unique in between.
#[derive(Debug, Default)]
struct Stamp(AtomicU64);

impl Stamp {
	/// The name, given on first ask.
	fn get(&self) -> u64 {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		let named = self.0.load(Ordering::Relaxed);
		if named != 0 {
			return named;
		}
		let fresh = NEXT.fetch_add(1, Ordering::Relaxed);
		match self
			.0
			.compare_exchange(0, fresh, Ordering::Relaxed, Ordering::Relaxed)
		{
			Ok(_) => fresh,
			Err(named) => named,
		}
	}

	/// Drops the name: what it stood for changes.
	fn forget(&mut self) {
		*self.0.get_mut() = 0;
	}
}

impl Clone for Stamp {
	/// A copy records the same content, so it keeps the name.
	fn clone(&self) -> Self {
		Self(AtomicU64::new(self.0.load(Ordering::Relaxed)))
	}
}

/// Unshared layer allocations recovered from an earlier recording.
#[derive(Default)]
struct SpareLayers(Vec<Arc<Layer>>);

impl Clone for SpareLayers {
	/// Scratch belongs to the recorder, not to a snapshot of its content.
	fn clone(&self) -> Self {
		Self::default()
	}
}

/// One spliced run. Its commands, including all their payload handles, are
/// in `owner`'s physical buffers; even a splice of a splice needs no recursion.
#[derive(Clone)]
struct Piece {
	/// First logical command after this piece.
	end:    usize,
	/// Number of locally recorded commands preceding it.
	before: usize,
	/// Physical command range in the owner.
	range:  Range<usize>,
	/// Keeps both commands and their payloads alive.
	owner:  Arc<Scene>,
}

/// A display list in logical px, replayed by the renderer in order.
///
/// Beside the commands it indexes what the renderer asks of every new
/// recording (the images it samples, the fragments it references and the
/// layers and clips around them, its layers' slots, its render nodes) as
/// they are recorded, so none of those
/// questions walks the commands. The buffers other modules read are written
/// only by the methods here, which keeps those indexes and the content's
/// stamp true.
///
/// Every recording names its ground: it is begun with [`Scene::new`] or
/// [`Scene::clear`]; there is no default scene.
#[derive(Clone)]
pub struct Scene {
	/// Locally recorded commands. Consumers address the logical stream instead.
	cmds:                     Vec<Cmd>,
	/// Shared command ranges interleaved with `cmds`, in logical order.
	pieces:                   Vec<Piece>,
	/// Drawings inserted at logical command boundaries when the frame's
	/// placement counts are known. Not part of either physical command buffer.
	repeats:                  Vec<repeats::Placement>,
	/// Includes referenced fragment scenes; the ordinary path need not walk
	/// them.
	has_repeats:              bool,
	/// This is the chosen (inline/shared) realization of a retained recording.
	realized:                 bool,
	pub(crate) data:          Arenas,
	/// Commands containing an arena index or a glyph/effect/point slice.
	fixups:                   Vec<u32>,
	pub(crate) glyphs:        Vec<GlyphInstance>,
	pub(crate) points:        Vec<Vec2>,
	pub(crate) glyph_effects: Vec<GlyphEffect>,
	pub(crate) leases:        Vec<ImageLease>,
	/// Commands with fragment references, in recording order.
	refs:                     Vec<Ref>,
	/// Indices of the commands that open or close a layer or a clip or
	/// reference a fragment, in recording order
	/// ([`Self::structure_to_last_fragment`]).
	structure:                Vec<u32>,
	/// Path fills, strokes and clips, in command order for the serial prepass.
	paths:                    Vec<u32>,
	/// Physical command and key fold of each locally recorded glyph run.
	glyph_runs:               Vec<(usize, u64)>,
	/// This scene itself needs write access while planning a deferred raster.
	deferred_rasters:         bool,
	/// Images the scene's own draws and layer filters sample: one entry per
	/// use, in recording order.
	images:                   Vec<ImageId>,
	/// Slots of the scene's own layers, in recording order.
	slots:                    Vec<crate::SlotId>,
	/// Indices of the [`Cmd::Node`] commands, in recording order.
	#[cfg(feature = "custom-gpu")]
	nodes:                    Vec<u32>,
	/// [`Self::reach`], listed on first use. `images`, `refs` and `nodes`
	/// decide it, so recording into one of them or clearing forgets it.
	reach:                    OnceLock<Reach>,
	/// [`Self::stamp`], forgotten whenever what is recorded changes.
	stamp:                    Stamp,
	/// Static hashes from retained chunks. Direct recording leaves this empty.
	pub(crate) cached_hashes: crate::damage::ChunkHashes,
	/// Storage for layers in the next recording, with no live payloads.
	spare_layers:             SpareLayers,
	/// [`Self::ground`].
	ground:                   Rgba8,
}

impl fmt::Debug for Scene {
	/// What is recorded. The indexes and caches derived from it are left
	/// out, so equal recordings print alike.
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if !self.pieces.is_empty() {
			// Inspection prints the same logical commands and arena handles
			// regardless of where a list happened to split.
			let mut flat = Self::new(self.ground);
			for (owner, &cmd) in self.commands(0..self.command_count()) {
				let mut cmd = cmd;
				cmd.remap(&mut (owner, &mut flat));
				flat.cmds.push(cmd);
			}
			flat.leases.clone_from(&self.leases);
			return fmt::Debug::fmt(&flat, f);
		}
		f.debug_struct("Scene")
			.field("cmds", &self.cmds)
			.field("data", &self.data)
			.field("glyphs", &self.glyphs)
			.field("points", &self.points)
			.field("glyph_effects", &self.glyph_effects)
			.field("leases", &self.leases)
			.finish_non_exhaustive()
	}
}

/// `acc` with `value` folded in using fast integer mixing.
#[inline]
fn fold(acc: u64, value: u64) -> u64 {
	crate::damage::mix(acc, value)
}

/// `acc` with the keys of `glyphs` folded in, in order: a run extended
/// ([`Scene::extend_glyphs`]) folds on from where it stood.
#[inline]
fn run_keys(acc: u64, glyphs: &[GlyphInstance]) -> u64 {
	glyphs.iter().fold(acc, |acc, g| fold(acc, g.key.0))
}

impl Cmd {
	/// The sparse relocation table omits common boxes with no arena handles.
	const fn needs_fixup(&self) -> bool {
		!matches!(
			self,
			Self::PopLayer
				| Self::PushClip(..)
				| Self::PopClip
				| Self::Fill { radii: Corners::All(..), paint: PaintRef::Solid(_), .. }
				| Self::Ring { radii: Corners::All(..), paint: PaintRef::Solid(_), .. }
				| Self::Image { radii: Corners::All(..), mapping: None, .. }
				| Self::Mask { paint: PaintRef::Solid(_), .. }
		)
	}

	/// Imports or relocates every out-of-line handle carried by this command.
	fn remap(&mut self, remap: &mut impl Remap) {
		macro_rules! id {
			($id:expr, $field:ident) => {
				*$id = remap.$field(*$id)
			};
		}
		/// Maps only out-of-line paints.
		fn paint(r: &mut impl Remap, p: &mut PaintRef) {
			if let PaintRef::Complex(id) = p {
				*id = r.paint(*id);
			}
		}
		/// Maps only out-of-line radii.
		fn corners(r: &mut impl Remap, c: &mut Corners) {
			if let Corners::Full(id) = c {
				*id = r.corners(*id);
			}
		}
		match self {
			Self::PushLayer(i) => id!(i, layer),
			Self::PopLayer | Self::PushClip(..) | Self::PopClip => {},
			Self::FillPath { path, paint: p, .. } => {
				id!(path, path);
				paint(remap, p);
			},
			Self::StrokePath { path, stroke, paint: p, .. } => {
				id!(path, path);
				id!(stroke, stroke);
				paint(remap, p);
			},
			Self::PushPathClip { path, .. } => id!(path, path),
			Self::FillShape { shape, paint: p } => {
				id!(shape, shape);
				paint(remap, p);
			},
			Self::Glyphs { range, paint: p } => {
				remap.glyphs(range);
				paint(remap, p);
			},
			Self::GlyphsEffects { range, effects, paint: p } => {
				remap.glyphs(range);
				remap.effects(effects);
				paint(remap, p);
			},
			Self::Fill { radii, paint: p, .. } | Self::Ring { radii, paint: p, .. } => {
				corners(remap, radii);
				paint(remap, p);
			},
			Self::Border { style, .. } => id!(style, border),
			Self::Shadow { shadow, .. } => id!(shadow, shadow),
			Self::Deferred { source, .. } => id!(source, deferred),
			Self::Image { radii, mapping, .. } => {
				corners(remap, radii);
				if let Some(mapping) = mapping {
					id!(mapping, image_mapping);
				}
			},
			Self::Mask { paint: p, .. } => paint(remap, p),
			#[cfg(feature = "custom-gpu")]
			Self::Node { node, .. } => id!(node, node),
			Self::Stroke { points, paint: p, dash, .. } => {
				remap.points(points);
				if let Some(d) = dash {
					id!(d, dash);
				}
				paint(remap, p);
			},
			Self::Fragment { fragment, .. } => id!(fragment, fragment),
		}
	}
}

/// Moves the buffer itself when it fits as the destination and leaves at
/// least as much reusable capacity behind as the source had.
fn append_owned<T>(dst: &mut Vec<T>, src: &mut Vec<T>) {
	if !src.is_empty() && dst.is_empty() && dst.capacity() >= src.capacity() {
		std::mem::swap(dst, src);
	} else {
		dst.append(src);
	}
}

impl Scene {
	/// An empty scene declaring `ground`: the color the scene itself paints
	/// over the host's clear behind backdrop roots. A sub-recording or a
	/// scene the host clears itself passes [`Rgba8::TRANSPARENT`], leaving
	/// the clear showing. This is metadata for sensing, not a fill command.
	pub fn new(ground: Rgba8) -> Self {
		Self {
			cmds: Vec::new(),
			pieces: Vec::new(),
			repeats: Vec::new(),
			has_repeats: false,
			realized: false,
			data: Arenas::default(),
			fixups: Vec::new(),
			glyphs: Vec::new(),
			points: Vec::new(),
			glyph_effects: Vec::new(),
			leases: Vec::new(),
			refs: Vec::new(),
			structure: Vec::new(),
			paths: Vec::new(),
			glyph_runs: Vec::new(),
			deferred_rasters: false,
			images: Vec::new(),
			slots: Vec::new(),
			#[cfg(feature = "custom-gpu")]
			nodes: Vec::new(),
			reach: OnceLock::new(),
			stamp: Stamp::default(),
			cached_hashes: crate::damage::ChunkHashes::default(),
			spare_layers: SpareLayers::default(),
			ground,
		}
	}

	/// Removes every command, keeping allocations, and begins a recording
	/// over `ground` (as [`Self::new`]).
	pub fn clear(&mut self, ground: Rgba8) {
		self.cmds.clear();
		self.pieces.clear();
		self.repeats.clear();
		self.has_repeats = false;
		self.realized = false;
		if let Some(data) = self.data.0.as_deref_mut() {
			// Keep no more allocations than this recording needed.
			let spare = &mut self.spare_layers.0;
			let missing = data.layer.len().saturating_sub(spare.len());
			spare.extend(
				data
					.layer
					.drain(..)
					.filter_map(|mut layer| {
						// Drop filters, shapes and sinks now, not when reused.
						*Arc::get_mut(&mut layer)? = Layer::new(Rect::default());
						Some(layer)
					})
					.take(missing),
			);
		}
		self.data.clear();
		self.fixups.clear();
		self.glyphs.clear();
		self.points.clear();
		self.glyph_effects.clear();
		self.leases.clear();
		self.refs.clear();
		self.structure.clear();
		self.paths.clear();
		self.glyph_runs.clear();
		self.deferred_rasters = false;
		self.images.clear();
		self.slots.clear();
		#[cfg(feature = "custom-gpu")]
		self.nodes.clear();
		self.reach = OnceLock::new();
		self.stamp.forget();
		self.cached_hashes.clear();
		self.ground = ground;
	}

	/// The frame's declared ground, transparent for a sub-recording.
	pub const fn ground(&self) -> Rgba8 {
		self.ground
	}

	/// Empty recording with room for the same content, when a painter cannot
	/// reclaim the last recording's buffers because another thread holds it.
	pub fn empty_like(&self) -> Self {
		let mut scene = Self::new(self.ground);
		scene.cmds.reserve_exact(self.cmds.len());
		scene.fixups.reserve_exact(self.fixups.len());
		scene.glyphs.reserve_exact(self.glyphs.len());
		scene.points.reserve_exact(self.points.len());
		scene.glyph_effects.reserve_exact(self.glyph_effects.len());
		scene.leases.reserve_exact(self.leases.len());
		scene.repeats.reserve_exact(self.repeats.len());
		scene.refs.reserve_exact(self.refs.len());
		scene.structure.reserve_exact(self.structure.len());
		scene.paths.reserve_exact(self.paths.len());
		scene.glyph_runs.reserve_exact(self.glyph_runs.len());
		scene.images.reserve_exact(self.images.len());
		scene.slots.reserve_exact(self.slots.len());
		#[cfg(feature = "custom-gpu")]
		scene.nodes.reserve_exact(self.nodes.len());
		scene.data.reserve_like(&self.data);
		scene.pieces.reserve_exact(self.pieces.len());
		scene
	}

	/// Returns the number of ordinary commands including shared ranges.
	/// [`Self::repeatable`] placements become commands only in the renderer's
	/// realization of the completed frame.
	pub fn command_count(&self) -> usize {
		self.cmds.len() + self.pieces.last().map_or(0, |p| p.end - p.before)
	}

	/// Maps a logical range onto contiguous physical command buffers. `None`
	/// denotes our own buffer; a retained owner is already a physical leaf.
	fn runs(&self, range: Range<usize>) -> impl Iterator<Item = (Option<&Arc<Self>>, Range<usize>)> {
		let mut at = range.start;
		let mut i = self.pieces.partition_point(|p| p.end <= at);
		std::iter::from_fn(move || {
			if at >= range.end {
				return None;
			}
			let piece = self.pieces.get(i);
			if let Some(p) = piece {
				let start = p.end - p.range.len();
				if at >= start {
					let from = p.range.start + (at - start);
					let end = range.end.min(p.end);
					let len = end - at;
					at = end;
					i += 1;
					return Some((Some(&p.owner), from..from + len));
				}
			}
			let preceding = if i == 0 {
				0
			} else {
				let p = &self.pieces[i - 1];
				p.end - p.before
			};
			let from = at - preceding;
			at = piece.map_or(range.end, |p| range.end.min(p.end - p.range.len()));
			Some((None, from..at - preceding))
		})
	}

	/// Contiguous command ranges with the scene that owns their payloads.
	pub(crate) fn segments(
		&self,
		range: Range<usize>,
	) -> impl Iterator<Item = (&Self, Range<usize>)> {
		self
			.runs(range)
			.map(move |(owner, r)| (owner.map_or(self, Arc::as_ref), r))
	}

	/// The commands in a logical range, with their payload owners.
	pub(crate) fn commands(&self, range: Range<usize>) -> impl Iterator<Item = (&Self, &Cmd)> {
		self
			.segments(range)
			.flat_map(|(s, r)| s.cmds[r].iter().map(move |cmd| (s, cmd)))
	}

	/// Command at a logical index (from a scene index or a checked cursor).
	pub(crate) fn command(&self, at: usize) -> (&Self, &Cmd) {
		self
			.commands(at..at + 1)
			.next()
			.expect("a recorded command")
	}

	/// Borrows the payload of the command at `index` without exposing its
	/// internal storage.
	///
	/// # Panics
	/// Panics if `index` is not less than [`Self::command_count`].
	pub fn inspect_command<T>(
		&self,
		index: usize,
		inspect: impl FnOnce(RecordedCommand<'_>) -> T,
	) -> T {
		let (scene, command) = self.command(index);
		match *command {
			Cmd::PushClip(rect, radii) => inspect(RecordedCommand::PushClip(rect, radii)),
			Cmd::PopClip => inspect(RecordedCommand::PopClip),
			Cmd::PushLayer(layer) => inspect(RecordedCommand::PushLayer(scene.data.layer(layer))),
			Cmd::PopLayer => inspect(RecordedCommand::PopLayer),
			Cmd::FillPath { path, rule, edges, paint } => {
				let (path, transform) = scene.data.path(path);
				paint.with(scene, |paint| {
					inspect(RecordedCommand::FillPath {
						path,
						rule,
						edges,
						transform: *transform,
						paint,
					})
				})
			},
			Cmd::StrokePath { path, stroke, edges, paint } => {
				let (path, transform) = scene.data.path(path);
				let stroke = scene.data.stroke(stroke);
				paint.with(scene, |paint| {
					inspect(RecordedCommand::StrokePath {
						path,
						stroke,
						edges,
						transform: *transform,
						paint,
					})
				})
			},
			Cmd::Deferred { source, transform } => {
				inspect(RecordedCommand::Deferred { source: scene.data.deferred(source), transform })
			},
			_ => inspect(RecordedCommand::Other),
		}
	}

	/// Reads a walk with jumps (e.g. skipping a cached layer). Sequential
	/// reads index a slice; crossing a piece boundary advances the piece
	/// cursor linearly before falling back to binary search on jumps.
	pub(crate) fn reader<'a>(&'a self) -> impl FnMut(usize) -> (&'a Self, &'a Cmd) {
		let mut start = 0;
		let mut owner = self;
		let mut cmds = &self.cmds[..self.pieces.first().map_or(self.cmds.len(), |p| p.before)];
		let mut piece_idx = 0usize;
		move |at: usize| {
			if at.wrapping_sub(start) >= cmds.len() {
				if let Some(p) = self.pieces.get(piece_idx) {
					let p_start = p.end - p.range.len();
					if at >= p_start && at < p.end {
						owner = &p.owner;
						cmds = &p.owner.cmds[p.range.clone()];
						start = p_start;
						piece_idx += 1;
						return (owner, &cmds[at - start]);
					}
					if at < p_start {
						let prev_end = if piece_idx == 0 {
							0
						} else {
							self.pieces[piece_idx - 1].end
						};
						if at >= prev_end {
							let preceding = if piece_idx == 0 {
								0
							} else {
								let prev = &self.pieces[piece_idx - 1];
								prev.end - prev.before
							};
							owner = self;
							cmds = &self.cmds[prev_end - preceding..p_start - preceding];
							start = prev_end;
							return (owner, &cmds[at - start]);
						}
					}
				} else if !self.pieces.is_empty() {
					let prev = &self.pieces[self.pieces.len() - 1];
					if at >= prev.end {
						owner = self;
						cmds = &self.cmds[prev.before..];
						start = prev.end;
						return (owner, &cmds[at - start]);
					}
				}
				let i = self.pieces.partition_point(|p| p.end <= at);
				if let Some(p) = self.pieces.get(i) {
					let p_start = p.end - p.range.len();
					if at >= p_start {
						owner = &p.owner;
						cmds = &p.owner.cmds[p.range.clone()];
						start = p_start;
						piece_idx = i + 1;
						return (owner, &cmds[at - start]);
					}
					let prev_end = if i == 0 { 0 } else { self.pieces[i - 1].end };
					let preceding = if i == 0 {
						0
					} else {
						let prev = &self.pieces[i - 1];
						prev.end - prev.before
					};
					owner = self;
					cmds = &self.cmds[prev_end - preceding..p_start - preceding];
					start = prev_end;
					piece_idx = i;
					return (owner, &cmds[at - start]);
				}
				let prev = &self.pieces[self.pieces.len() - 1];
				owner = self;
				cmds = &self.cmds[prev.before..];
				start = prev.end;
				piece_idx = self.pieces.len();
			}
			(owner, &cmds[at - start])
		}
	}

	/// Random-access lookahead at a command that may be past the end.
	pub(crate) fn get_command(&self, at: usize) -> Option<(&Self, &Cmd)> {
		(at < self.command_count()).then(|| self.command(at))
	}

	/// Physical command storage. Index only with ranges returned by `segments`.
	pub(crate) fn local_commands(&self) -> &[Cmd] {
		&self.cmds
	}

	/// Room for everything `other` holds, so appending it copies once
	/// instead of growing each buffer under the copy.
	fn reserve_for(&mut self, other: &Self) {
		self.cmds.reserve(other.cmds.len());
		self.fixups.reserve(other.fixups.len());
		self.glyphs.reserve(other.glyphs.len());
		self.points.reserve(other.points.len());
		self.glyph_effects.reserve(other.glyph_effects.len());
		self.leases.reserve(other.leases.len());
		self.refs.reserve(other.refs.len());
		self.structure.reserve(other.structure.len());
		self.paths.reserve(other.paths.len());
		self.glyph_runs.reserve(other.glyph_runs.len());
		self.images.reserve(other.images.len());
		self.slots.reserve(other.slots.len());
		#[cfg(feature = "custom-gpu")]
		self.nodes.reserve(other.nodes.len());
		self.data.reserve_append(&other.data);
		self.pieces.reserve(other.pieces.len());
	}

	/// Splices a retained chunk without copying its commands or payloads.
	///
	/// Layer and clip commands continue the destination's stack, just as if
	/// the commands had been recorded directly into it.
	pub fn append_cached(&mut self, other: &Arc<Self>) {
		if self.leases.is_empty() {
			self.leases.extend_from_slice(&other.leases);
		} else {
			for lease in &other.leases {
				self.retain_image(lease);
			}
		}
		if other.is_empty() {
			return;
		}
		if !other.cmds.is_empty() {
			other.cached_hashes.prepare(other);
		}
		let base = self.append_indexes(other);
		self.repeats.reserve(other.repeats.len());
		self
			.repeats
			.extend(other.repeats.iter().cloned().map(|p| p.shifted(base)));
		self.pieces.reserve(other.pieces.len() + 1);
		let mut end = self.command_count();
		for (owner, range) in other.runs(0..other.command_count()) {
			end += range.len();
			self.pieces.push(Piece {
				end,
				before: self.cmds.len(),
				range,
				owner: Arc::clone(owner.unwrap_or(other)),
			});
		}
	}

	/// Moves `other`'s commands and payloads here, in recording order, leaving
	/// `other` empty while keeping its allocations for reuse.
	///
	/// Moves the arena entries instead of cloning their ownership handles.
	pub fn append(&mut self, other: &mut Self) {
		self.reserve_for(other);
		for lease in other.leases.drain(..) {
			if !self.leases.iter().any(|l| Arc::ptr_eq(&l.0, &lease.0)) {
				self.leases.push(lease);
			}
		}
		let start = self.cmds.len();
		let bases = self.data.bases();
		let offsets = [self.glyphs.len(), self.glyph_effects.len(), self.points.len()];
		let logical = self.command_count();
		let base = self.append_indexes(other);
		self
			.repeats
			.extend(other.repeats.drain(..).map(|p| p.shifted(base)));
		self.pieces.extend(other.pieces.drain(..).map(|mut p| {
			p.end += logical;
			p.before += start;
			p
		}));
		self.glyph_runs.extend(
			other
				.glyph_runs
				.iter()
				.map(|&(at, keys)| (start + at, keys)),
		);
		self.cached_hashes.clear();
		append_owned(&mut self.glyphs, &mut other.glyphs);
		append_owned(&mut self.glyph_effects, &mut other.glyph_effects);
		append_owned(&mut self.points, &mut other.points);
		self.data.append(&mut other.data);
		append_owned(&mut self.cmds, &mut other.cmds);
		self.append_fixups(start, &other.fixups, &bases, offsets);
		other.clear(other.ground);
	}

	fn append_fixups(&mut self, start: usize, fixups: &[u32], bases: &Bases, offsets: [usize; 3]) {
		if fixups.is_empty() {
			return;
		}
		let shift = offsets != [0; 3] || *bases != Bases::default();
		if start == 0 && !shift {
			self.fixups.extend_from_slice(fixups);
			return;
		}
		self.fixups.extend(fixups.iter().map(|&at| {
			let i = start + at as usize;
			if shift {
				self.cmds[i].remap(&mut (bases, offsets));
			}
			arena_index(i)
		}));
	}

	/// Appends the indexes of the logical stream. Physical payload handles and
	/// glyph-run indexes belong to their segment; none of those are rebased
	/// here.
	fn append_indexes(&mut self, other: &Self) -> Ref {
		let cmd = arena_index(self.command_count());
		let images = self.images.len() as u32;
		let slots = self.slots.len() as u32;
		let base = Ref { cmd, images, slots };
		if other.is_empty() {
			return base;
		}
		if cmd == 0 && images == 0 && slots == 0 {
			self.refs.extend_from_slice(&other.refs);
		} else {
			self.refs.reserve(other.refs.len());
			self.refs.extend(other.refs.iter().map(|r| Ref {
				cmd:    cmd + r.cmd,
				images: images + r.images,
				slots:  slots + r.slots,
			}));
		}
		self.has_repeats |= other.has_repeats;
		let append_indices = |out: &mut Vec<u32>, src: &[u32]| {
			if cmd == 0 {
				out.extend_from_slice(src);
			} else {
				out.reserve(src.len());
				out.extend(src.iter().map(|&at| cmd + at));
			}
		};
		append_indices(&mut self.structure, &other.structure);
		append_indices(&mut self.paths, &other.paths);
		self.deferred_rasters |= other.deferred_rasters;
		self.images.extend_from_slice(&other.images);
		self.slots.extend_from_slice(&other.slots);
		let changed_reach = !other.images.is_empty() || !other.refs.is_empty();
		#[cfg(feature = "custom-gpu")]
		let changed_reach = {
			append_indices(&mut self.nodes, &other.nodes);
			changed_reach || !other.nodes.is_empty()
		};
		if changed_reach {
			self.reach = OnceLock::new();
		}
		self.stamp.forget();
		base
	}

	/// True when nothing has been recorded.
	pub const fn is_empty(&self) -> bool {
		self.cmds.is_empty() && self.pieces.is_empty() && self.repeats.is_empty()
	}

	/// Appends `cmd`. Every command enters here, where the content's stamp
	/// is forgotten and a structural command is indexed.
	#[inline]
	fn push(&mut self, cmd: Cmd) {
		if cmd.needs_fixup() {
			self.fixups.push(arena_index(self.cmds.len()));
		}
		self.stamp.forget();
		// One dispatch settles every index the command joins, so recording
		// reads its discriminant once instead of once per index.
		self.cached_hashes.clear();
		let at = self.command_count() as u32;
		match &cmd {
			Cmd::PushLayer(_)
			| Cmd::PopLayer
			| Cmd::PushClip(..)
			| Cmd::PopClip
			| Cmd::Fragment { .. } => self.structure.push(at),
			Cmd::PushPathClip { .. } => {
				self.structure.push(at);
				self.paths.push(at);
			},
			Cmd::FillPath { .. } | Cmd::StrokePath { .. } => self.paths.push(at),
			Cmd::Glyphs { range, .. } | Cmd::GlyphsEffects { range, .. } => {
				let keys = run_keys(0, &self.glyphs[range.range()]);
				self.glyph_runs.push((self.cmds.len(), keys));
			},
			Cmd::Deferred { .. } => self.deferred_rasters = true,
			_ => {},
		}
		self.cmds.push(cmd);
	}

	/// Path commands in logical order and the physical owners of their paths.
	pub(crate) fn path_commands(&self) -> impl Iterator<Item = (&Self, &Cmd)> {
		self.paths.iter().map(|&at| self.command(at as usize))
	}

	/// The ordered glyph-key fold already computed when recording this command.
	pub(crate) fn local_glyph_keys(&self, cmd: usize) -> u64 {
		let i = self.glyph_runs.partition_point(|&(at, _)| at < cmd);
		self.glyph_runs[i].1
	}

	/// Each physically indexed glyph run in logical order.
	pub(crate) fn glyph_runs(&self) -> impl Iterator<Item = RunGlyphs<'_>> {
		self.segments(0..self.command_count()).flat_map(|(s, r)| {
			let runs = &s.glyph_runs;
			let lo = if r.start == 0 {
				0
			} else {
				runs.partition_point(|&(at, _)| at < r.start)
			};
			let hi = if r.end == s.cmds.len() {
				runs.len()
			} else {
				lo + runs[lo..].partition_point(|&(at, _)| at < r.end)
			};
			runs[lo..hi].iter().map(move |&(at, keys)| {
				let cmd = &s.cmds[at];
				let (Cmd::Glyphs { range, .. } | Cmd::GlyphsEffects { range, .. }) = cmd else {
					unreachable!("only glyph commands are indexed")
				};
				let glyphs = &s.glyphs[range.range()];
				RunGlyphs {
					hash: fold(keys, glyphs.len() as u64),
					glyphs,
					#[cfg(windows)]
					ink: match cmd {
						Cmd::Glyphs { paint: PaintRef::Solid(c), .. } => Some(c.to_rgba8().rgb()),
						_ => None,
					},
				}
			})
		})
	}

	/// Whether the scene's own commands may upload while planning.
	pub(crate) const fn needs_gpu_writes(&self) -> bool {
		#[cfg(feature = "custom-gpu")]
		if !self.nodes.is_empty() {
			return true;
		}
		self.deferred_rasters
	}

	/// Notes that a recorded draw or layer filter samples `image`.
	#[inline]
	fn sample(&mut self, image: ImageId) {
		self.images.push(image);
		self.reach = OnceLock::new();
	}

	/// A name for what is recorded, process-unique and kept until the next
	/// mutation: equal stamps promise equal commands, glyphs, points and
	/// glyph effects. [`SceneHashes`](crate::damage::SceneHashes) keeps
	/// what it derived from the scene alone under it.
	pub(crate) fn stamp(&self) -> u64 {
		self.stamp.get()
	}

	/// Images actually sampled by recorded draws and layer filters, in
	/// recording order, referenced fragments' included at the point of
	/// reference: each image a fragment reaches (through nested fragments
	/// too) once. The scene's own handles can repeat. Iteration reads the
	/// scene's image uses and references, never its other commands, and a
	/// referenced fragment lists what it reaches once, when first asked.
	/// Immutable deferred sources own their renderer-local uploads; they
	/// have no externally mutable image revision to track here.
	pub fn image_dependencies(&self) -> impl Iterator<Item = ImageId> + '_ {
		let tail = self.refs.last().map_or_default(|r| r.images as usize);
		let mut from = 0;
		self
			.refs
			.iter()
			.flat_map(move |&r| {
				let own = &self.images[from..r.images as usize];
				from = r.images as usize;
				own.iter().chain(
					self
						.referenced(r)
						.flat_map(|f| f.scene.reach().images.iter()),
				)
			})
			.chain(&self.images[tail..])
			.copied()
	}

	/// [`Self::image_dependencies`] without entering referenced fragments:
	/// for recorders that track each fragment's own images separately.
	pub fn own_image_dependencies(&self) -> impl Iterator<Item = ImageId> + '_ {
		self.images.iter().copied()
	}

	/// What the scene draws itself and through its references, listed on
	/// first use and kept until the scene next records an image use, a
	/// reference or a node, or is cleared.
	fn reach(&self) -> &Reach {
		self.reach.get_or_init(|| {
			let mut seen = HashSet::default();
			Reach {
				images: self
					.image_dependencies()
					.filter(|id| seen.insert(*id))
					.collect(),
				#[cfg(feature = "custom-gpu")]
				nodes: !self.nodes.is_empty() || self.fragments().any(|f| f.scene.reach().nodes),
			}
		})
	}

	/// The fragment reference `r` draws.
	fn referenced(&self, r: Ref) -> impl Iterator<Item = &Arc<Fragment>> {
		let (draw, layer) = match self.command(r.cmd as usize) {
			(owner, Cmd::Fragment { fragment, .. }) => (Some(owner.data.fragment(*fragment)), None),
			(owner, Cmd::PushLayer(layer)) => (None, Some(owner.data.layer(*layer).as_ref())),
			_ => (None, None),
		};
		draw.into_iter().chain(
			layer
				.into_iter()
				.flat_map(Layer::filter_contents)
				.map(|(f, _)| f),
		)
	}

	/// Every layer in recording order with its nesting depth (0 = top level),
	/// for inspection tools. Referenced fragments are separate recordings in
	/// their own space and are not entered.
	pub fn layers(&self) -> impl Iterator<Item = (usize, &Layer)> {
		let mut depth = 0_usize;
		self
			.commands(0..self.command_count())
			.filter_map(move |(owner, cmd)| match cmd {
				Cmd::PushLayer(layer) => {
					depth += 1;
					Some((depth - 1, owner.data.layer(*layer).as_ref()))
				},
				Cmd::PopLayer => {
					depth = depth.saturating_sub(1);
					None
				},
				_ => None,
			})
	}

	/// The slots of this scene's own layers, not entering referenced fragments.
	pub fn own_slots(&self) -> impl Iterator<Item = crate::SlotId> + '_ {
		self.slots.iter().copied()
	}

	/// Own layer slots preceding this scene's last fragment reference.
	pub(crate) fn slots_to_last_fragment(&self) -> &[crate::SlotId] {
		&self.slots[..self.refs.last().map_or(0, |r| r.slots as usize)]
	}

	#[inline]
	fn paint(&mut self, paint: &Paint) -> PaintRef {
		match paint {
			Paint::Solid(c) => PaintRef::Solid(*c),
			_ => PaintRef::Complex(store(&mut self.data.write().paint, Arc::new(paint.clone()))),
		}
	}

	#[inline]
	fn corners(&mut self, r: Radii) -> Corners {
		let v = r.tl.x.to_bits();
		if [r.tl.y, r.tr.x, r.tr.y, r.br.x, r.br.y, r.bl.x, r.bl.y]
			.into_iter()
			.all(|c| c.to_bits() == v)
		{
			Corners::All(r.tl.x, r.exponent)
		} else {
			Corners::Full(store(&mut self.data.write().corners, r))
		}
	}

	/// Starts an offscreen group; commands until [`Self::pop_layer`] are in its
	/// local px.
	#[inline]
	pub fn push_layer(&mut self, mut layer: Layer) {
		// Record only whole valid graphs. Neither passes nor dependencies from a
		// malformed graph (even an unused primitive) can affect this layer.
		let valid = |filter: &Filter| !matches!(filter, Filter::Graph(graph) if !graph.valid());
		layer.filters.retain(valid);
		layer.backdrop.retain(valid);
		for filter in layer.filters.iter().chain(&layer.backdrop) {
			for image in filter.images() {
				self.sample(image);
			}
		}
		self.slots.extend(layer.slot);
		if layer.filter_contents().next().is_some() {
			self.has_repeats |= layer.filter_contents().any(|(f, _)| f.scene.has_repeats);
			self.record_ref();
		}
		let layer = if let Some(mut slot) = self.spare_layers.0.pop() {
			*Arc::get_mut(&mut slot).expect("spare layers are unshared") = layer;
			slot
		} else {
			Arc::new(layer)
		};
		let layer = store(&mut self.data.write().layer, layer);
		self.push(Cmd::PushLayer(layer));
	}

	/// Starts a mask source covering `bounds`, combined with the already
	/// painted content using `blend`. Use [`BlendMode::DestinationIn`] to
	/// retain only the destination covered by the mask. Optionally convert
	/// the rendered source's luminance to alpha before compositing.
	pub fn push_mask(&mut self, bounds: Rect, blend: BlendMode, luminance: bool) {
		let mut layer = Layer::new(bounds);
		layer.blend = blend;
		if luminance {
			layer.filters.push(Filter::LuminanceToAlpha);
		}
		self.push_layer(layer);
	}

	/// Ends the innermost group.
	#[inline]
	pub fn pop_layer(&mut self) {
		self.push(Cmd::PopLayer);
	}

	/// Intersects the clip with a rounded rect (per-fragment, anti-aliased).
	#[inline]
	pub fn push_clip(&mut self, rect: Rect, radii: Radii) {
		self.push(Cmd::PushClip(rect, radii));
	}

	/// Restores the clip before the matching [`Self::push_clip`].
	#[inline]
	pub fn pop_clip(&mut self) {
		self.push(Cmd::PopClip);
	}

	/// Draws `fragment`'s local `[0, 0, size]` mapped onto `rect` (current
	/// space: transforms, clips and layers around it apply as for any draw).
	#[inline]
	pub fn fragment(&mut self, rect: Rect, fragment: &Arc<Fragment>) {
		self.has_repeats |= fragment.scene.has_repeats;
		self.record_ref();
		let fragment = store(&mut self.data.write().fragment, Arc::clone(fragment));
		self.push(Cmd::Fragment { rect, fragment });
	}

	fn record_ref(&mut self) {
		self.refs.push(Ref {
			cmd:    self.command_count() as u32,
			images: self.images.len() as u32,
			slots:  self.slots.len() as u32,
		});
		self.reach = OnceLock::new();
	}

	/// Command indices of the fragment references, in recording order.
	pub(crate) fn fragment_commands(&self) -> impl ExactSizeIterator<Item = u32> + '_ {
		self.refs.iter().map(|r| r.cmd)
	}

	/// The fragments this scene references (not those nested in them), in
	/// recording order, without walking commands that don't reference them.
	pub(crate) fn fragments(&self) -> impl Iterator<Item = &Arc<Fragment>> {
		self.refs.iter().flat_map(|&r| self.referenced(r))
	}

	/// All structural commands, including the suffix after the last
	/// fragment, which can prevent present-pass composition.
	pub(crate) fn structure(&self) -> &[u32] {
		&self.structure
	}

	/// Indices of the commands that open or close a layer or a clip
	/// (`PushLayer`, `PopLayer`, `PushClip`, `PushPathClip`, `PopClip`) or
	/// reference a fragment, in recording order up to and including the last
	/// fragment reference: all a walk for fragment references reads, whatever
	/// else the scene draws (empty without a reference).
	pub(crate) fn structure_to_last_fragment(&self) -> &[u32] {
		match self.refs.last() {
			Some(last) => {
				let end = self.structure.partition_point(|&at| at <= last.cmd);
				&self.structure[..end]
			},
			None => &[],
		}
	}

	/// Appends every render node the scene draws, a referenced fragment's at
	/// the point of reference ([`crate::node::collect`]). Reads the node and
	/// reference indexes only, and enters only the fragments that reach a
	/// node.
	#[cfg(feature = "custom-gpu")]
	pub(crate) fn collect_nodes(&self, out: &mut Vec<Weak<dyn crate::RenderNode>>) {
		let own = |at: u32, out: &mut Vec<Weak<dyn crate::RenderNode>>| {
			if let (owner, Cmd::Node { node, .. }) = self.command(at as usize) {
				out.push(Arc::downgrade(&owner.data.node(*node).0));
			}
		};
		let mut nodes = self.nodes.iter().peekable();
		for &r in &self.refs {
			while let Some(&at) = nodes.next_if(|&&at| at < r.cmd) {
				own(at, out);
			}
			for fragment in self.referenced(r).filter(|f| f.scene.reach().nodes) {
				fragment.scene.collect_nodes(out);
			}
		}
		for &at in nodes {
			own(at, out);
		}
	}

	/// Keeps an image alive for all recorded draws until this scene is cleared.
	pub fn retain_image(&mut self, lease: &ImageLease) {
		if !self.leases.iter().any(|l| Arc::ptr_eq(&l.0, &lease.0)) {
			self.leases.push(lease.clone());
		}
	}

	/// Fills retained curves. Paint coordinates are local path user coordinates,
	/// not offsets from the path's bounding box. Open contours close implicitly.
	#[inline]
	pub fn fill_path(&mut self, path: &Path, rule: FillRule, transform: Affine2, paint: &Paint) {
		self.fill_path_edges(path, rule, transform, paint, Edges::Smooth);
	}

	/// Fills retained curves in local paint coordinates using the given edge
	/// sampling.
	pub fn fill_path_edges(
		&mut self,
		path: &Path,
		rule: FillRule,
		transform: Affine2,
		paint: &Paint,
		edges: Edges,
	) {
		let path = store(&mut self.data.write().path, (path.clone(), transform));
		let paint = self.paint(paint);
		self.push(Cmd::FillPath { path, rule, edges, paint });
	}

	/// Strokes retained curves with local-space caps, joins, miter and dashes,
	/// then transforms the outline (including nonuniform scale and reflection).
	#[inline]
	pub fn stroke_path(
		&mut self,
		path: &Path,
		stroke: &StrokeStyle,
		transform: Affine2,
		paint: &Paint,
	) {
		if stroke.width <= 0.0 || !stroke.width.is_finite() {
			return;
		}
		let stroke = prepare_stroke(path, stroke);
		self.stroke_prepared(path, &stroke, transform, paint);
	}

	/// Strokes `path` with a reusable prepared style, including after trimming
	/// the path.
	#[inline]
	pub fn stroke_prepared(
		&mut self,
		path: &Path,
		stroke: &PreparedStroke,
		transform: Affine2,
		paint: &Paint,
	) {
		self.stroke_prepared_edges(path, stroke, transform, paint, Edges::Smooth);
	}

	/// Strokes `path` with a reusable prepared style using the given edge
	/// sampling.
	pub fn stroke_prepared_edges(
		&mut self,
		path: &Path,
		stroke: &PreparedStroke,
		transform: Affine2,
		paint: &Paint,
		edges: Edges,
	) {
		if !stroke.is_visible() {
			return;
		}
		let path = store(&mut self.data.write().path, (path.clone(), transform));
		let stroke = store(&mut self.data.write().stroke, stroke.clone());
		let paint = self.paint(paint);
		self.push(Cmd::StrokePath { path, stroke, edges, paint });
	}

	/// Intersects the clip with retained curves, balanced by [`Self::pop_clip`].
	#[inline]
	pub fn push_path_clip(&mut self, path: &Path, rule: FillRule, transform: Affine2) {
		self.push_path_clip_edges(path, rule, transform, Edges::Smooth);
	}

	/// Intersects the clip with retained curves using the given edge sampling.
	pub fn push_path_clip_edges(
		&mut self,
		path: &Path,
		rule: FillRule,
		transform: Affine2,
		edges: Edges,
	) {
		let path = store(&mut self.data.write().path, (path.clone(), transform));
		self.push(Cmd::PushPathClip { path, rule, edges });
	}

	/// Fills a retained smooth-union analytic shape.
	#[inline]
	pub fn fill_shape(&mut self, shape: &ShapeSet, paint: &Paint) {
		let shape = store(&mut self.data.write().shape, shape.clone());
		let paint = self.paint(paint);
		self.push(Cmd::FillShape { shape, paint });
	}

	/// Draws glyphs with optional per-glyph effects without changing static
	/// glyph instances.
	#[inline]
	pub fn glyphs_effects(
		&mut self,
		glyphs: &[GlyphInstance],
		effects: &[GlyphEffect],
		paint: &Paint,
	) {
		if effects.is_empty() {
			self.glyphs(glyphs, paint);
			return;
		}
		let start = self.glyphs.len();
		let effect_start = self.glyph_effects.len();
		self.glyphs.extend_from_slice(glyphs);
		self
			.glyph_effects
			.extend_from_slice(&effects[..effects.len().min(glyphs.len())]);
		let paint = self.paint(paint);
		self.push(Cmd::GlyphsEffects {
			range: Span { start, end: self.glyphs.len() },
			effects: Span { start: effect_start, end: self.glyph_effects.len() },
			paint,
		});
	}

	/// Fills a rounded rect.
	#[inline]
	pub fn fill(&mut self, rect: Rect, radii: Radii, paint: &Paint) {
		let radii = self.corners(radii);
		let paint = self.paint(paint);
		self.push(Cmd::Fill { rect, radii, paint });
	}

	/// CSS border: per-side widths, colors and styles `[t, r, b, l]`, corners
	/// split along the diagonal.
	#[inline]
	pub fn border(
		&mut self,
		rect: Rect,
		radii: Radii,
		widths: Insets,
		colors: [Rgba; 4],
		styles: [LineStyle; 4],
	) {
		let style = store(&mut self.data.write().border, (widths, colors, styles));
		self.push(Cmd::Border { rect, radii, style });
	}

	/// A uniform-width rim just inside `rect` filled with `paint` (gradient
	/// borders).
	#[inline]
	pub fn ring(&mut self, rect: Rect, radii: Radii, width: f32, paint: &Paint) {
		let radii = self.corners(radii);
		let paint = self.paint(paint);
		self.push(Cmd::Ring { rect, radii, width, paint });
	}

	/// A box shadow of the box `rect`/`radii`: the border box for outer
	/// shadows, the padding box for inset shadows.
	#[inline]
	pub fn shadow(&mut self, rect: Rect, radii: Radii, shadow: &Shadow) {
		let shadow = store(&mut self.data.write().shadow, *shadow);
		self.push(Cmd::Shadow { rect, radii, shadow });
	}

	/// A glyph run painted with `paint` (solid, or a gradient for
	/// `background-clip:text`).
	#[inline]
	pub fn glyphs(&mut self, glyphs: &[GlyphInstance], paint: &Paint) {
		let start = self.glyphs.len();
		self.glyphs.extend_from_slice(glyphs);
		let paint = self.paint(paint);
		self.push(Cmd::Glyphs { range: Span { start, end: self.glyphs.len() }, paint });
	}

	/// [`Self::glyphs`], joined to the last command when that is a glyph run
	/// painted with `paint`: one draw paints both, in the same order. The
	/// caller decides which runs to join (adjacent runs of one text line,
	/// say), since a joined run is damaged and culled as one.
	#[inline]
	pub fn extend_glyphs(&mut self, glyphs: &[GlyphInstance], paint: &Paint) {
		if self
			.repeats
			.last()
			.is_some_and(|p| p.at.cmd as usize == self.command_count())
		{
			self.glyphs(glyphs, paint);
			return;
		}
		let matches = |data: &Arenas, p: PaintRef| match (p, paint) {
			(PaintRef::Solid(a), Paint::Solid(b)) => a == *b,
			(PaintRef::Complex(id), b) => data.paint(id).as_ref() == b,
			_ => false,
		};
		if let Some(piece) = self.pieces.last_mut()
			&& piece.before == self.cmds.len()
		{
			// Joining across a splice changes only the last command. Detach
			// that run, not the chunk, so both versions remain independently
			// usable.
			let last = piece.range.end - 1;
			let cmd = piece.owner.cmds[last];
			if let Cmd::Glyphs { paint: p, .. } = cmd
				&& matches(&piece.owner.data, p)
			{
				let owner = Arc::clone(&piece.owner);
				piece.range.end -= 1;
				piece.end -= 1;
				if piece.range.is_empty() {
					self.pieces.pop();
				}
				let mut cmd = cmd;
				cmd.remap(&mut (owner.as_ref(), &mut *self));
				self.push(cmd);
			} else {
				self.glyphs(glyphs, paint);
				return;
			}
		}
		if let Some(Cmd::Glyphs { range, paint: p }) = self.cmds.last_mut()
			&& range.end == self.glyphs.len()
			&& matches(&self.data, *p)
		{
			self.glyphs.extend_from_slice(glyphs);
			range.end = self.glyphs.len();
			let (_, keys) = self.glyph_runs.last_mut().expect("glyph command indexed");
			*keys = run_keys(*keys, glyphs);
			self.cached_hashes.clear();
			self.stamp.forget();
			return;
		}
		self.glyphs(glyphs, paint);
	}

	/// Records a pixel source for evaluation at the final device scale.
	#[inline]
	pub fn deferred(&mut self, source: &Arc<dyn DeferredRaster>, transform: Affine2) {
		let source = store(&mut self.data.write().deferred, Arc::clone(source));
		self.push(Cmd::Deferred { source, transform });
	}

	/// An uploaded image stretched over `rect`, clipped to `radii`, its
	/// texels read with `sampling`.
	#[inline]
	pub fn image(
		&mut self,
		rect: Rect,
		radii: Radii,
		image: ImageId,
		opacity: f32,
		sampling: Sampling,
	) {
		self.sample(image);
		let radii = self.corners(radii);
		self.push(Cmd::Image { rect, radii, image, opacity, sampling, mapping: None });
	}

	/// Fills `rect` with an uploaded image at `tile`'s grid origin in scene
	/// coordinates, leaving nonrepeating exteriors and spacing transparent.
	pub fn tiled_image(
		&mut self,
		rect: Rect,
		radii: Radii,
		image: ImageId,
		mut tile: Tile,
		sampling: Sampling,
	) {
		if rect.is_empty() || tile.size.is_empty() {
			return;
		}
		self.sample(image);
		let radii = self.corners(radii);
		let phase = |origin: f32, edge: f32, len: f32, gap: f32, repeat: bool| {
			let d = f64::from(origin) - f64::from(edge);
			if repeat {
				d.rem_euclid(f64::from(len) + f64::from(gap)) as f32
			} else {
				d as f32
			}
		};
		tile.origin = Vec2::new(
			phase(tile.origin.x, rect.x, tile.size.w, tile.spacing.x, tile.repeat[0]),
			phase(tile.origin.y, rect.y, tile.size.h, tile.spacing.y, tile.repeat[1]),
		);
		let mapping = store(&mut self.data.write().image_mapping, ImageMapping::Tile(tile));
		self.push(Cmd::Image { rect, radii, image, opacity: 1.0, sampling, mapping: Some(mapping) });
	}

	/// Draws a rectangular piece of a continuous image, mapping normalized
	/// texture coordinates `uv` over `rect`. Adjacent patches meet without
	/// independently antialiasing their shared edges.
	pub fn image_patch(&mut self, rect: Rect, image: ImageId, uv: Rect, sampling: Sampling) {
		self.sample(image);
		let mapping = store(&mut self.data.write().image_mapping, ImageMapping::Patch(uv));
		self.push(Cmd::Image {
			rect,
			radii: Corners::All(0.0, 2.0),
			image,
			opacity: 1.0,
			sampling,
			mapping: Some(mapping),
		});
	}

	/// `node`'s render over `rect`, clipped to `radii`, composited like an
	/// image. The renderer renders it at the rect's device size and keeps
	/// the render while the node's version and that size hold. Apps with
	/// their own GPU work (3D views, video) call it.
	#[cfg(feature = "custom-gpu")]
	#[inline]
	pub fn node(&mut self, rect: Rect, radii: Radii, node: &Arc<dyn crate::RenderNode>) {
		self.nodes.push(self.command_count() as u32);
		self.reach = OnceLock::new();
		let node = store(&mut self.data.write().node, crate::node::NodeRef(Arc::clone(node)));
		self.push(Cmd::Node { rect, radii, node });
	}

	/// Coverage from an A8 image stretched over `rect`, times `paint`.
	#[inline]
	pub fn mask(&mut self, rect: Rect, mask: ImageId, paint: &Paint) {
		self.sample(mask);
		let paint = self.paint(paint);
		self.push(Cmd::Mask { rect, mask, paint });
	}

	/// An anti-aliased polyline with round joins, optional dashes and round
	/// caps.
	#[inline]
	pub fn stroke(
		&mut self,
		points: &[Vec2],
		width: f32,
		paint: &Paint,
		dash: Option<Dash>,
		round_caps: bool,
	) {
		let start = self.points.len();
		self.points.extend_from_slice(points);
		let paint = self.paint(paint);
		let dash = dash.map(|d| store(&mut self.data.write().dash, Arc::new(d)));
		self.push(Cmd::Stroke {
			points: Span { start, end: self.points.len() },
			width,
			paint,
			dash,
			round_caps,
		});
	}
}

#[cfg(test)]
mod shape_tests {
	use super::*;

	#[test]
	fn empty_and_nonfinite_geometry_cannot_expand_a_layer() {
		let invalid = Shape {
			rect:     Rect::new(f32::NAN, 0.0, 5.0, 5.0),
			radii:    Radii::ZERO,
			exponent: 2.0,
		};
		assert!(ShapeSet::new(vec![invalid], 12.0).bounds().is_empty());
		assert!(ShapeSet::new(Vec::<Shape>::new(), 12.0).bounds().is_empty());
		let valid = Shape { rect: Rect::new(10.0, 20.0, 5.0, 6.0), ..invalid };
		assert_eq!(ShapeSet::new(vec![invalid, valid], f32::INFINITY).bounds(), valid.rect);
	}

	#[test]
	fn smooth_union_bounds_include_accumulated_bulge() {
		let shape =
			Shape { rect: Rect::new(0.0, 0.0, 10.0, 10.0), radii: Radii::ZERO, exponent: 2.0 };
		let set = ShapeSet::new(vec![shape; 16], 8.0);
		// Each fold can lower signed distance by at most k/4.
		let mut distance = 0.0_f32;
		for _ in 1..16 {
			let h = (0.5 + 0.5 * -distance / 8.0).clamp(0.0, 1.0);
			distance = distance * h - 8.0 * h * (1.0 - h);
		}
		let bounds = set.bounds();
		assert!(bounds.x <= distance && bounds.right() >= 10.0 - distance);
		// Below the least blend, a crossing may still bulge by its quarter.
		assert_eq!(
			ShapeSet::new(vec![shape; 16], 0.0).bounds(),
			shape.rect.outset(ShapeSet::MIN_BLEND * 0.25 * 15.0)
		);
	}
}

#[cfg(test)]
mod index_tests {
	use super::*;

	/// Every image use found by walking `scene`'s commands and, at each
	/// reference, the fragment's: what the indexes must agree with.
	fn walked(scene: &Scene, out: &mut Vec<ImageId>) {
		for (scene, cmd) in scene.commands(0..scene.command_count()) {
			match cmd {
				Cmd::Image { image, .. } => out.push(*image),
				Cmd::Mask { mask, .. } => out.push(*mask),
				Cmd::PushLayer(layer) => {
					let layer = scene.data.layer(*layer);
					for filter in layer.filters.iter().chain(&layer.backdrop) {
						out.extend(filter.images());
					}
					for (fragment, _) in layer.filter_contents() {
						walked(&fragment.scene, out);
					}
				},
				Cmd::Fragment { fragment, .. } => walked(&scene.data.fragment(*fragment).scene, out),
				_ => {},
			}
		}
	}

	/// `ids` without repeats, in order of first appearance.
	fn once(ids: impl IntoIterator<Item = ImageId>) -> Vec<ImageId> {
		let mut out = Vec::new();
		for id in ids {
			if !out.contains(&id) {
				out.push(id);
			}
		}
		out
	}

	/// Asserts that `scene` lists the images a walk of its commands finds,
	/// which are `expect`.
	fn assert_listed(scene: &Scene, expect: &[u64]) {
		let mut walk = Vec::new();
		walked(scene, &mut walk);
		let listed = once(scene.image_dependencies());
		assert_eq!(listed, once(walk));
		assert_eq!(listed, expect.iter().map(|&id| ImageId(id)).collect::<Vec<_>>());
	}

	const fn at() -> Rect {
		Rect::new(0.0, 0.0, 8.0, 8.0)
	}

	fn image(scene: &mut Scene, id: u64) {
		scene.image(at(), Radii::ZERO, ImageId(id), 1.0, Sampling::Linear);
	}

	fn fragment(scene: Scene) -> Arc<Fragment> {
		Arc::new(Fragment {
			id: FragmentId::next(),
			version: 1,
			size: Size::new(8.0, 8.0),
			origin: Vec2::ZERO,
			scene,
		})
	}

	const fn displaced(map: u64) -> Filter {
		Filter::Displacement { map: ImageId(map), scale: [1.0; 3], pre_blur: 0.0 }
	}

	#[test]
	fn append_rebases_payloads_and_indexes_in_recording_order() {
		let paint = Paint::Solid(Rgba::BLACK);
		let glyph = GlyphInstance { key: GlyphKey(1), x: 0.0, y: 1.0 };
		let effect = GlyphEffect::default();
		let lease = ImageLease(Arc::new(ImageRetirement { image: ImageId(4), queue: Weak::new() }));
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut scene, 4);
		scene.retain_image(&lease);
		scene.glyphs_effects(&[glyph], &[effect], &paint);
		scene.stroke(&[Vec2::ZERO, Vec2::ONE], 1.0, &paint, None, false);
		scene.push_clip(at(), Radii::ZERO);
		// Both indexes were already observed before appending.
		let stamp = scene.stamp();
		assert_eq!(&*scene.reach().images, [ImageId(4)]);

		let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut inner, 2);
		let inner = fragment(inner);
		let slot = crate::SlotId::next();
		let emit = |scene: &mut Scene| {
			let mut layer = Layer::new(at());
			layer.slot = Some(slot);
			layer.filters.push(displaced(3));
			scene.push_layer(layer);
			scene.retain_image(&lease);
			scene.glyphs(&[glyph], &paint);
			scene.glyphs_effects(&[glyph], &[effect], &paint);
			scene.stroke(&[Vec2::splat(2.0), Vec2::splat(3.0)], 1.0, &paint, None, false);
			scene.fragment(at(), &inner);
			image(scene, 5);
			scene.pop_layer();
		};
		let mut chunk = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		emit(&mut chunk);
		let mut direct = scene.clone();
		let mut moved = scene.clone();
		emit(&mut direct);
		let shared = Arc::new(chunk.clone());
		scene.append_cached(&shared);
		let capacity = chunk.cmds.capacity();
		let layer = match &chunk.cmds[0] {
			Cmd::PushLayer(layer) => Arc::as_ptr(chunk.data.layer(*layer)),
			_ => unreachable!(),
		};
		let start = moved.cmds.len();
		moved.append(&mut chunk);
		assert!(chunk.is_empty());
		assert_eq!(chunk.cmds.capacity(), capacity);
		assert!(
			matches!(&moved.cmds[start], Cmd::PushLayer(l) if Arc::as_ptr(moved.data.layer(*l)) == layer)
		);
		assert!(
			matches!(scene.command(start), (s, Cmd::PushLayer(l)) if Arc::as_ptr(s.data.layer(*l)) == layer)
		);
		assert_eq!(format!("{moved:?}"), format!("{direct:?}"));
		assert_eq!(moved.reach().images, direct.reach().images);
		assert!(moved.glyph_runs().eq(direct.glyph_runs()));
		assert!(scene.glyph_runs().eq(direct.glyph_runs()));
		assert_eq!(format!("{scene:?}"), format!("{direct:?}"));
		assert_ne!(scene.stamp(), stamp);
		assert_eq!(&*scene.reach().images, [ImageId(4), ImageId(3), ImageId(2), ImageId(5)]);
		assert_eq!(scene.structure_to_last_fragment(), direct.structure_to_last_fragment());
		assert_eq!(scene.own_slots().collect::<Vec<_>>(), [slot]);
		assert_eq!(scene.leases.len(), 1);
	}

	/// Re-recording the producer must not overwrite a cached append's layer.
	#[test]
	fn a_cached_layer_survives_reuse_of_its_recording() {
		let mut chunk = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		chunk.push_layer(Layer::new(at()));
		chunk.pop_layer();
		let mut consumer = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let mut chunk = Arc::new(chunk);
		consumer.append_cached(&chunk);

		let chunk = Arc::make_mut(&mut chunk);
		chunk.clear(stencil_color::Rgba8::TRANSPARENT);
		let next = Rect::new(0.0, 0.0, 10.0, 12.0);
		chunk.push_layer(Layer::new(next));
		chunk.pop_layer();
		assert_eq!(consumer.layers().next().unwrap().1.bounds, at());
		assert_eq!(chunk.layers().next().unwrap().1.bounds, next);
	}

	#[test]
	fn image_dependencies_follow_references_in_recording_order() {
		let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut inner, 1);
		let mut glass = Layer::new(at());
		glass.filters.push(displaced(5));
		glass.backdrop.push(displaced(6));
		inner.push_layer(glass);
		image(&mut inner, 2);
		inner.pop_layer();
		image(&mut inner, 1);
		let inner = fragment(inner);
		// Reaches images only through its reference.
		let mut middle = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		middle.fragment(at(), &inner);
		let middle = fragment(middle);
		let mut outer = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut outer, 4);
		outer.fragment(at(), &middle);
		outer.mask(at(), ImageId(2), &Paint::Solid(Rgba::BLACK));
		outer.fragment(at(), &inner);
		image(&mut outer, 4);
		image(&mut outer, 3);
		assert_listed(&outer, &[4, 1, 5, 6, 2, 3]);
		assert_eq!(outer.own_image_dependencies().collect::<Vec<_>>(), [
			ImageId(4),
			ImageId(2),
			ImageId(4),
			ImageId(3)
		]);
		assert_eq!(middle.scene.own_image_dependencies().count(), 0);
		// Recorded after the images were listed.
		let mut late = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut late, 9);
		outer.fragment(at(), &fragment(late));
		assert_listed(&outer, &[4, 1, 5, 6, 2, 3, 9]);
		outer.clear(stencil_color::Rgba8::TRANSPARENT);
		assert_eq!(outer.image_dependencies().count(), 0);
		image(&mut outer, 7);
		outer.fragment(at(), &inner);
		assert_listed(&outer, &[7, 1, 5, 6, 2]);
	}

	/// The recorder records into the buffers of a recording the renderer
	/// let go of, which listed what it reached while it was referenced.
	#[test]
	fn a_recording_reused_as_buffers_lists_what_it_now_draws() {
		let referencing = |fragment: &Arc<Fragment>| {
			let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			scene.fragment(at(), fragment);
			scene
		};
		let mut first = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut first, 1);
		let first = fragment(first);
		assert_listed(&referencing(&first), &[1]);
		let mut scene = Arc::try_unwrap(first).unwrap().scene;
		image(&mut scene, 2);
		let grown = fragment(scene);
		assert_listed(&referencing(&grown), &[1, 2]);
		let mut scene = Arc::try_unwrap(grown).unwrap().scene;
		scene.clear(stencil_color::Rgba8::TRANSPARENT);
		image(&mut scene, 3);
		assert_listed(&referencing(&fragment(scene)), &[3]);
	}

	#[test]
	fn structure_lists_layers_clips_and_references_to_the_last_reference() {
		let structural = |scene: &Scene| {
			let end = scene
				.commands(0..scene.command_count())
				.enumerate()
				.filter_map(|(i, (_, cmd))| matches!(cmd, Cmd::Fragment { .. }).then_some(i + 1))
				.last()
				.unwrap_or(0);
			scene
				.commands(0..end)
				.enumerate()
				.filter_map(|(at, (_, cmd))| {
					matches!(
						cmd,
						Cmd::PushLayer(_)
							| Cmd::PopLayer
							| Cmd::PushClip(..)
							| Cmd::PushPathClip { .. }
							| Cmd::PopClip
							| Cmd::Fragment { .. }
					)
					.then_some(at as u32)
				})
				.collect::<Vec<_>>()
		};
		let leaf = fragment(Scene::new(stencil_color::Rgba8::TRANSPARENT));
		let path = crate::PathBuilder::from_rect(at()).unwrap();
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		image(&mut scene, 1);
		scene.push_clip(at(), Radii::ZERO);
		scene.push_layer(Layer::new(at()));
		image(&mut scene, 2);
		scene.fragment(at(), &leaf);
		scene.pop_layer();
		scene.push_path_clip(&path, crate::FillRule::NonZero, stencil_math::Affine2::IDENTITY);
		assert_eq!(scene.structure_to_last_fragment(), [1, 2, 4]);
		scene.fragment(at(), &leaf);
		scene.pop_clip();
		scene.pop_clip();
		image(&mut scene, 3);
		assert_eq!(scene.structure_to_last_fragment(), [1, 2, 4, 5, 6, 7]);
		assert_eq!(scene.structure_to_last_fragment(), structural(&scene));
		// A copy lists the same; cleared, the buffers list what is recorded next.
		assert_eq!(scene.clone().structure_to_last_fragment(), structural(&scene));
		scene.clear(stencil_color::Rgba8::TRANSPARENT);
		assert!(scene.structure_to_last_fragment().is_empty());
		scene.push_clip(at(), Radii::ZERO);
		assert!(scene.structure_to_last_fragment().is_empty(), "no reference yet");
		scene.fragment(at(), &leaf);
		assert_eq!(scene.structure_to_last_fragment(), [0, 1]);
	}

	#[test]
	fn own_slots_are_the_scenes_layers_slots_until_cleared() {
		let (a, b) = (crate::SlotId::next(), crate::SlotId::next());
		let layer = |slot| {
			let mut layer = Layer::new(at());
			layer.slot = slot;
			layer
		};
		let mut inner = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		inner.push_layer(layer(Some(b)));
		inner.pop_layer();
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		scene.push_layer(layer(Some(a)));
		scene.push_layer(layer(None));
		scene.fragment(at(), &fragment(inner));
		scene.pop_layer();
		scene.pop_layer();
		scene.push_layer(layer(Some(a)));
		assert_eq!(scene.own_slots().collect::<Vec<_>>(), [a, a]);
		assert_eq!(scene.slots_to_last_fragment(), [a]);
		scene.clear(stencil_color::Rgba8::TRANSPARENT);
		assert_eq!(scene.own_slots().count(), 0);
	}
}

#[cfg(test)]
mod radii_tests {
	use super::*;

	/// The 45° point's distance from each edge, in px.
	fn apex(radius: f32, n: f32) -> f32 {
		radius * apex_depth(n)
	}

	#[test]
	fn continuous_keeps_the_circular_apex_and_spreads_the_curve() {
		let r = 10.0;
		let c = Radii::all(r).continuous(Size::new(200.0, 100.0));
		assert!((c.exponent - 3.2588).abs() < 1e-3, "{}", c.exponent);
		assert!((c.tl.x - r * CONTINUOUS_SPREAD).abs() < 1e-3, "{:?}", c.tl);
		assert!((apex(c.tl.x, c.exponent) - apex(r, 2.0)).abs() < 1e-4);
		// A border's inner edge is the continuous corner of the inner radius.
		let inner = c.inset(Insets::new(2.0, 2.0, 2.0, 2.0));
		let expect = Radii::all(r - 2.0).continuous(Size::new(196.0, 96.0));
		assert!((inner.tl.x - expect.tl.x).abs() < 1e-3, "{inner:?} {expect:?}");
		// Square corners stay square; only the rounded ones spread.
		let mixed = Radii { tl: Vec2::ZERO, ..Radii::all(r) }.continuous(Size::new(200.0, 100.0));
		assert_eq!(mixed.tl, Vec2::ZERO);
		assert!((mixed.br.x - c.br.x).abs() < 1e-6);
	}

	#[test]
	fn continuous_eases_to_a_capsule_at_half_the_box() {
		let size = Size::new(120.0, 40.0);
		let capsule = Radii::all(20.0).continuous(size);
		assert_eq!(capsule.exponent, 2.0);
		assert_eq!(capsule.tl, Vec2::splat(20.0));
		// Between, the radius stops at half the box and the exponent falls
		// toward 2, still through the circle's 45° point.
		let near = Radii::all(16.0).continuous(size);
		assert!(near.exponent > 2.0 && near.exponent < 3.2588, "{}", near.exponent);
		assert!(near.tl.x <= 20.0 + 1e-4, "{:?}", near.tl);
		assert!((apex(near.tl.x, near.exponent) - apex(16.0, 2.0)).abs() < 1e-4);
		// A smaller corner shares the box's exponent and keeps its own apex.
		let mut mixed = Radii::all(16.0);
		mixed.br = Vec2::splat(4.0);
		let mixed = mixed.continuous(size);
		assert_eq!(mixed.exponent, near.exponent);
		assert!((apex(mixed.br.x, mixed.exponent) - apex(4.0, 2.0)).abs() < 1e-4);
	}
}
