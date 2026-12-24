//! Liquid glass planning ([`Filter::Glass`], `shaders/glass.wgsl`): a
//! batch's atlas blurred once at low resolution, then one scissored draw
//! per region reading the sharp atlas and that blur through the region's
//! own plane mapping, shape and size.

use super::*;
use crate::Glass;

/// A backdrop region's geometry, as the glass over it needs it.
#[derive(Clone, Copy, Debug)]
pub(super) struct GlassShape {
	/// Data row of its shape (local px, the interior).
	pub(super) row:    u32,
	/// Its largest corner radius, local px.
	pub(super) radius: f32,
	/// Its short side, local px.
	pub(super) short:  f32,
}

/// One region of a glass batch ([`Canvas::glass`]).
pub(super) struct GlassSlot {
	/// The region's plane mapping, its texel 0 at the atlas's.
	pub(super) space:   DispSpace,
	/// Its texels in the atlas, `[x, y, w, h]`.
	pub(super) rect:    [u32; 4],
	/// The texels the composite can sample ([`BackdropJob::sampled`]), all a
	/// glass pass that comes last draws.
	pub(super) scissor: [u32; 4],
	pub(super) shape:   GlassShape,
}

impl Canvas {
	/// Pushes the geometry glass over `layer` reads: the layer's shape
	/// set, else `shape` rounded by `radii` (local px).
	pub(super) fn glass_shape(&mut self, layer: &Layer, shape: Rect, radii: Radii) -> GlassShape {
		let corner = |rect: &Rect, radii: &Radii| {
			let r = radii.clamped(rect);
			[r.tl, r.tr, r.br, r.bl]
				.into_iter()
				.map(|c| c.x.min(c.y))
				.fold(0.0_f32, f32::max)
		};
		match &layer.shape {
			Some(set) => {
				let interior = ShapeSet { stroke: None, ..set.clone() };
				let radius = set
					.drawn()
					.map(|s| corner(&s.rect, &s.radii))
					.fold(0.0_f32, f32::max);
				let bounds = set.bounds();
				GlassShape {
					row: self.push_shape(&interior, Vec2::ZERO),
					radius,
					short: bounds.w.min(bounds.h),
				}
			},
			None => GlassShape {
				row:    self.push_rrect_shape(shape, radii.clamped(&shape)),
				radius: corner(&shape, &radii),
				short:  shape.w.min(shape.h),
			},
		}
	}

	/// Plans `glass` over every slot of `src` (an atlas of extent `ext`,
	/// `scale` device px per logical px): the atlas's wide blur at low
	/// resolution, then the glass pass drawing each slot. With `release`,
	/// the blur returns to the pool once read.
	pub(super) fn glass(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		glass: &Glass,
		slots: &[GlassSlot],
		scale: f32,
		ops: &mut Vec<Op>,
		release: bool,
		tight: bool,
	) -> Tex {
		let (wide, _, factor) =
			self.blur_low(sh, device, src, ext, glass.sigma() * scale, true, ops, release);
		let target = Tex::Pool(self.acquire(sh, device, ext[0], ext[1]));
		let draws = slots
			.iter()
			.map(|slot| {
				let face = glass.face(slot.shape.short);
				let mut light = face.light;
				light[1] = Glass::band(slot.shape.radius);
				let [x, y, w, h] = slot.rect;
				let mut p = FParams::new(fmode::CUSTOM);
				p.row = slot.shape.row;
				slot.space.write(&mut p, scale, ext);
				p.v[0] = face.tone;
				p.v[1] = face.tint;
				p.v[2] = light;
				p.v[3] = [x as f32, y as f32, (x + w) as f32, (y + h) as f32];
				p.v[4] = [factor, face.cap, 0.0, 0.0];
				(self.push_fparams(p), if tight { slot.scissor } else { slot.rect })
			})
			.collect();
		ops.push(Op::Glass { target, extent: ext, src, aux: wide, slots: draws });
		if release && wide != src {
			self.release(wide);
		}
		target
	}
}
