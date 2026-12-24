//! Leaf primitives: clips, paths, shapes, paints, borders and shadows.

use super::*;
use crate::{
	AlphaInterpolation, Edges, FillRule, Gradient, GradientColorSpace, GradientGeometry, Path,
	PreparedStroke, renderer::HARD_EDGE,
};

#[cfg(test)]
thread_local! {
	/// Turns [`Canvas::push_raster`]'s split off, for tests to compare with.
	pub static WHOLE_RASTERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Device px [`Canvas::push_raster`] must copy at least for its extra draws
/// to pay.
const MIN_BLIT_CORE: f32 = 65536.0;

/// Changes a glyph item's damage identity when its opaque backing changes.
pub(super) fn lcd_hash(hash: u64, surf: &Surf, cmd: &Cmd) -> u64 {
	cfg_select! {
		windows => {
			if matches!(cmd, Cmd::Glyphs { .. })
				&& let Some(rect) = surf.lcd_opaque
			{
				return mix(hash, hash_of(&rect));
			}
		},
		_ => {
			let _ = (surf, cmd);
		},
	}
	hash
}

impl Canvas {
	/// Plans top-level leaf command `at` of a fragment canvas's root surface
	/// and records its item ([`Leaves`]), or defers it when the last plan
	/// drew it alike.
	pub(super) fn top_leaf(
		&mut self,
		leaf: (&Scene, &Cmd),
		sh: &Shared,
		surf: &mut Surf,
		at: usize,
	) {
		let hash = self.damage.hashes.cmd[at];
		// The same ink can switch to or from LCD when its background changes.
		let hash = lcd_hash(hash, surf, leaf.1);
		let key = mix(hash, surf.clip_hash());
		if self.leaves.on
			&& let Some(&item) = self.leaves.prev.get(&key)
		{
			self.defer(surf, at, key, item);
			return;
		}
		self.leaves.walked += 1;
		let first = self.surfaces.items[0].len();
		let missing = self.bufs.missing;
		self.plan_leaf(leaf, sh, surf, at);
		self.finish_item(sh, surf, hash);
		// A run missing glyphs has an item of this frame's: planned again.
		if self.bufs.missing == missing {
			let item = self.surfaces.items[0].get(first).copied();
			self.leaves.cur.insert(key, item);
		}
	}

	/// Defers top-level leaf `at` (key `key`), which the last plan drew with
	/// `item` ([`Leaves`]): the item stands in the damage, and the leaf's
	/// draws, once planned, join the root surface's segments here.
	pub(super) fn defer(&mut self, surf: &mut Surf, at: usize, key: u64, item: Option<(Rect, u64)>) {
		self.leaves.cur.insert(key, item);
		// It drew nothing: nothing to plan.
		let Some((bounds, hash)) = item else {
			return;
		};
		self.surfaces.items[0].push((bounds, hash));
		let leaves = &mut self.leaves;
		// Nothing was drawn since the last deferral: its segment serves.
		let shared = leaves.fresh.is_some_and(|i| {
			i + 1 == surf.segs.len() && matches!(&surf.segs[i], Seg::Draws(d) if d.is_empty())
		});
		let seg = match leaves.deferred.last() {
			Some(last) if shared => last.seg,
			_ => {
				if !matches!(surf.segs.last(), Some(Seg::Draws(_))) {
					surf.segs.push(Seg::Draws(Vec::new()));
				}
				let seg = surf.segs.len() - 1;
				// What is planned from here on draws after the deferred draws.
				surf.segs.push(Seg::Draws(Vec::new()));
				leaves.fresh = Some(surf.segs.len() - 1);
				seg
			},
		};
		// A clip level's data row names it within the plan: the depth and the
		// top's row name the stack.
		let stack = |clips: &[ClipEntry]| clips.last().map(|c| (clips.len(), c.data));
		let same = leaves
			.clips_used
			.checked_sub(1)
			.is_some_and(|last| stack(&leaves.clips[last][..]) == stack(&surf.clips[..]));
		if !same {
			if leaves.clips_used == leaves.clips.len() {
				leaves.clips.push(Vec::new());
			}
			let kept = &mut leaves.clips[leaves.clips_used];
			kept.clear();
			kept.extend(surf.clips.iter().cloned());
			leaves.clips_used += 1;
		}
		let clips = leaves.clips_used - 1;
		leaves.deferred.push(Deferred {
			at,
			key,
			bounds,
			seg,
			clips,
			#[cfg(windows)]
			lcd_opaque: surf.lcd_opaque,
		});
	}

	/// Keeps a conservative opaque interior. Source-over leaves cannot make
	/// it translucent; layers that can replace the backdrop clear the proof.
	#[cfg(windows)]
	pub(super) fn track_lcd_background(&self, surf: &mut Surf, scene: &Scene, cmd: &Cmd) {
		let Cmd::Fill { rect, radii, paint: crate::scene::PaintRef::Solid(color) } = cmd else {
			return;
		};
		if surf.alpha != 1.0 || color.a() < 1.0 || rect.is_empty() {
			return;
		}
		let rect = *rect + surf.offset;
		let radii = radii.get(scene).clamped(&rect);
		let radius = [radii.tl, radii.tr, radii.br, radii.bl]
			.into_iter()
			.fold(0.0_f32, |m, c| m.max(c.max_element()));
		let pad = if radii.is_zero() && surf.pixel_aligned(rect) {
			0.0
		} else {
			self.clip_pad(surf)
		};
		let mut opaque = rect.outset(-radius - pad).intersect(&surf.bounds);
		for clip in &surf.clips {
			let Some(inner) = clip.inner.filter(|r| r.lo.cmplt(r.hi).all()) else {
				return;
			};
			opaque = opaque.intersect(&Rect::from_corners(inner.lo, inner.hi));
		}
		if !opaque.is_empty()
			&& surf
				.lcd_opaque
				.is_none_or(|old| opaque.w * opaque.h > old.w * old.h)
		{
			surf.lcd_opaque = Some(opaque);
		}
	}

	/// Plans leaf command `at`: one that only draws on `surf`.
	pub(super) fn plan_leaf(
		&mut self,
		(scene, cmd): (&Scene, &Cmd),
		sh: &Shared,
		surf: &mut Surf,
		at: usize,
	) {
		let scale = surf.scale;
		let offset = surf.offset;
		let moved = |r: &Rect| *r + offset;
		let placed = |t: &Affine2| Affine2 { translation: t.translation + offset, ..*t };
		match cmd {
			Cmd::FillPath { path, rule, edges, paint } => {
				let (path, transform) = scene.data.path(*path);
				paint.with(scene, |p| {
					self.path_prim(sh, surf, path, (*rule, *edges), None, placed(transform), p);
				});
			},
			Cmd::StrokePath { path, stroke, edges, paint } => {
				let (path, transform) = scene.data.path(*path);
				let stroke = scene.data.stroke(*stroke);
				paint.with(scene, |p| {
					self.path_prim(
						sh,
						surf,
						path,
						(FillRule::NonZero, *edges),
						Some(stroke),
						placed(transform),
						p,
					);
				});
			},
			Cmd::FillShape { shape, paint } => {
				paint.with(scene, |p| self.shape_prim(sh, scale, surf, scene.data.shape(*shape), p));
			},
			Cmd::GlyphsEffects { range, effects, paint } => {
				paint.with(scene, |p| {
					self.glyph_run(
						scene,
						sh,
						surf,
						range.range(),
						Some(effects.range()),
						p,
						self.damage.hashes.cmd[at],
					);
				});
			},
			Cmd::Fill { rect, radii, paint } => {
				paint.with(scene, |p| {
					self.rrect(sh, scale, surf, moved(rect), radii.get(scene), p, Insets::ZERO);
				});
			},
			Cmd::Border { rect, radii, style } => {
				let (widths, colors, styles) = *scene.data.border(*style);
				self.border(scale, surf, moved(rect), *radii, widths, colors, styles);
			},
			Cmd::Ring { rect, radii, width, paint } => {
				if *width > 0.0 {
					paint.with(scene, |p| {
						self.rrect(
							sh,
							scale,
							surf,
							moved(rect),
							radii.get(scene),
							p,
							Insets::splat(*width),
						);
					});
				}
			},
			Cmd::Shadow { rect, radii, shadow } => {
				self.shadow(scale, surf, moved(rect), *radii, scene.data.shadow(*shadow));
			},
			Cmd::Glyphs { range, paint } => {
				paint.with(scene, |p| {
					self.glyph_run(scene, sh, surf, range.range(), None, p, self.damage.hashes.cmd[at]);
				});
			},
			Cmd::Image { rect, radii, image, opacity, sampling, mapping } => {
				self.image(
					sh,
					scale,
					surf,
					moved(rect),
					radii.get(scene),
					image.0,
					*opacity,
					*sampling,
					mapping.map(|id| *scene.data.image_mapping(id)),
				);
			},
			Cmd::Mask { rect, mask, paint } => {
				paint.with(scene, |p| self.mask_prim(sh, scale, surf, moved(rect), mask.0, p));
			},
			Cmd::Stroke { points, width, paint, dash, round_caps } => {
				let pts = &scene.points[points.range()];
				let pts: Cow<'_, [Vec2]> = if surf.offset == Vec2::splat(0.0) {
					Cow::Borrowed(pts)
				} else {
					pts.iter().map(|p| *p + offset).collect()
				};
				let dash = dash.map(|d| scene.data.dash(d).as_ref());
				paint.with(scene, |p| self.stroke(sh, scale, surf, &pts, *width, p, dash, *round_caps));
			},
			_ => debug_assert!(false, "command {at} draws beyond its surface"),
		}
	}

	/// Records what the current command drew (if anything) as one item of
	/// `surf`: its bounds and `hash` combined with the active clip chain. A
	/// glyph run missing glyphs gets a hash of its own this frame, so the
	/// next frame, drawing them, redraws its pixels.
	pub(super) fn finish_item(&mut self, sh: &Shared, surf: &mut Surf, hash: u64) {
		let missing = std::mem::take(&mut surf.missing);
		let Some(bounds) = surf.pending.take() else {
			return;
		};
		let hash = if missing { mix(hash, sh.frame) } else { hash };
		if let Some(items) = self.surfaces.items.get_mut(surf.depth) {
			items.push((bounds, mix(hash, surf.clip_hash())));
		}
	}

	pub(super) fn push_data(&mut self, rows: &[[f32; 4]]) -> u32 {
		let at = self.bufs.data.len() as u32;
		self.bufs.data.extend_from_slice(rows);
		at
	}

	/// Rounded-rect clips need neither retained-path coverage nor `ShapeSet`s.
	/// Links only point backward, as in the shader's clip walk.
	pub(super) fn pathless_clip(&self, clip: u32) -> bool {
		self.clips_fit(clip, 0.0)
	}

	/// Clip records are rounded boxes (0), shape sets (1) or paths (2).
	fn clips_fit(&self, mut clip: u32, max_kind: f32) -> bool {
		while clip != NONE {
			let record = self.bufs.data[clip as usize + 3];
			if record[0] > max_kind {
				return false;
			}
			let parent = record[1].to_bits();
			if parent >= clip {
				break;
			}
			clip = parent;
		}
		true
	}

	/// The narrowest pipeline that shades primitive `kind` with `paint`
	/// under the clips it keeps (`pathless`: all rounded rects,
	/// [`clips_pathless`]): [`Pipe::Prim`] for a retained path or under a
	/// path or `ShapeSet` clip.
	pub(super) fn prim_pipe(&self, kind: u32, pathless: bool, paint: u32) -> Pipe {
		if let Some(kind) = self.custom_paint(paint) {
			return Pipe::Paint(kind);
		}
		if kind == kind::PATH && pathless && self.compact {
			if paint == NONE {
				Pipe::SolidPath
			} else {
				Pipe::PaintedPath
			}
		} else if kind != kind::PATH && pathless {
			match kind {
				kind::RRECT if paint == NONE => Pipe::Rect,
				kind::SHADOW => Pipe::Shadow,
				_ => Pipe::PrimPathless,
			}
		} else {
			Pipe::Prim
		}
	}

	/// The registered kind of the paint record at data index `paint`
	/// ([`Self::push_paint`]); `None` for a built-in paint or none.
	pub(super) fn custom_paint(&self, paint: u32) -> Option<PaintKind> {
		if paint == NONE {
			return None;
		}
		let header = self.bufs.data[paint as usize];
		if header[0] != CUSTOM_PAINT {
			return None;
		}
		PaintKind::from_id(header[1] as u16)
	}

	/// The narrowest pipeline that composites `comp` on `surf` as `pipe`
	/// would. A square clip on the pixel grid becomes an edge of the quad, so
	/// the fragment stage neither reads nor evaluates it.
	fn narrow_comp(&self, surf: &Surf, pipe: Pipe, comp: &mut Comp) -> Pipe {
		let narrow = match (pipe, comp.params[1]) {
			(Pipe::Comp(BlendMode::Normal), 0.0) => self.narrow_layer(surf, comp),
			(Pipe::Comp(BlendMode::Normal), 1.0) => self
				.narrow_backdrop(surf, comp)
				.then_some(Pipe::CompBackdrop),
			(Pipe::Comp(BlendMode::DestinationOut), 3.0) => self
				.narrow_backdrop(surf, comp)
				.then_some(Pipe::CompBackdropPunch),
			_ => None,
		};
		narrow.unwrap_or_else(|| self.comp_pipe(pipe, comp))
	}

	/// [`Self::narrow_comp`] for a layer or image over its parent. `None`
	/// leaves `comp` as it was.
	fn narrow_layer(&self, surf: &Surf, comp: &mut Comp) -> Option<Pipe> {
		if !self.whole_pixels(surf) {
			return None;
		}
		// No mask, a linear one, or a linearly sampled image.
		let mask = comp.params[3];
		if (matches!(mask, 0.0 | 1.0) || mask == -1.0 && comp.quad.contains_rect(&comp.src))
			&& let Some(quad) = self.aligned_quad(surf, comp)
			// Trimming vertices changes interpolation rounding, which a hard
			// stop turns into a visible step.
			&& (mask != 1.0 || quad == comp.quad || !self.mask_has_hard_stop(comp))
		{
			comp.quad = quad;
			comp.params[2] = row_bits(NONE);
			return Some(if mask == 1.0 {
				Pipe::CompLinearMask
			} else {
				Pipe::CompBlit
			});
		}
		if mask != 0.0 {
			return None;
		}
		let (sx, sy, tx, ty) = upright(&comp.m)?;
		let clip = comp.params[2].to_bits();
		let bounds = project_bounds(&comp.m, &comp.quad)?;
		// A square shape past the source's edge ramp covers all of it.
		let bare = comp.shape.w == 0.0
			|| comp.shape.w > 0.0
				&& comp.sr0 == [0.0; 4]
				&& comp.sr1 == [0.0; 4]
				&& comp
					.shape
					.contains_rect(&comp.src.outset(2.0 / (surf.scale * sx.min(sy))));
		if !bare && !self.lone_rrect(comp) {
			return None;
		}
		let (rounded, trimmed) = self.trim_to_clips(surf, clip, bounds)?;
		// The pipeline evaluates one rounded rect.
		if !bare && rounded != NONE {
			return None;
		}
		if trimmed != bounds {
			comp.quad =
				Rect::new((trimmed.x - tx) / sx, (trimmed.y - ty) / sy, trimmed.w / sx, trimmed.h / sy);
		}
		comp.params[2] = row_bits(rounded);
		Some(if bare && rounded == NONE {
			Pipe::CompEdgeBlit
		} else {
			Pipe::CompRRect
		})
	}

	/// Whether [`Pipe::CompBackdrop`] and its punch draw the backdrop
	/// composite `comp`, its square clips then trimmed into its quad. Not
	/// under MSAA, where the general path reads the backdrop at each sample.
	fn narrow_backdrop(&self, surf: &Surf, comp: &mut Comp) -> bool {
		if !self.whole_pixels(surf) || comp.params[3] != 0.0 || !self.lone_rrect(comp) {
			return false;
		}
		let Some((sx, sy, tx, ty)) = upright(&comp.m) else {
			return false;
		};
		let clip = comp.params[2].to_bits();
		if clip == NONE {
			return true;
		}
		let Some((NONE, trimmed)) = project_bounds(&comp.m, &comp.quad)
			.and_then(|bounds| self.trim_to_clips(surf, clip, bounds))
		else {
			return false;
		};
		comp.quad =
			Rect::new((trimmed.x - tx) / sx, (trimmed.y - ty) / sy, trimmed.w / sx, trimmed.h / sy);
		comp.params[2] = row_bits(NONE);
		true
	}

	/// The pipeline of a composite [`Self::narrow_comp`] cannot narrow: a
	/// pathless one where its shape and clips are rounded rects.
	fn comp_pipe(&self, pipe: Pipe, comp: &Comp) -> Pipe {
		let Pipe::Comp(mode) = pipe else { return pipe };
		if (mode != BlendMode::Normal && !self.compact)
			|| !self.pathless_clip(comp.params[2].to_bits())
		{
			return pipe;
		}
		if mode == BlendMode::Normal && comp.shape.w >= 0.0 {
			return Pipe::CompPathless;
		}
		// A backdrop and its punch can have a local ShapeSet. Its local
		// clip is a separate chain and can itself include a retained path.
		if self.compact
			&& !mode.needs_destination()
			&& (comp.shape.w >= 0.0
				|| matches!(mode, BlendMode::Normal | BlendMode::DestinationOut)
					&& self.pathless_clip(comp.sr0[1].to_bits()))
		{
			return Pipe::CompactComp(mode);
		}
		pipe
	}

	/// Whether a pixel of `surf` lying inside an edge is covered in full: one
	/// sample a pixel, and a coverage ramp a pixel wide or, with
	/// anti-aliasing off, a step. MSAA stays on the general path.
	fn whole_pixels(&self, surf: &Surf) -> bool {
		let edge = self.bufs.globals[surf.globals as usize / SLOT as usize].edge;
		edge == 1.0 || (surf.single_sample && edge == HARD_EDGE)
	}

	/// At pixel-aligned edges every covered pixel center lies at least half a
	/// pixel inside a containing square clip, beyond its coverage ramp.
	pub(super) fn square_clips_contain(&self, mut clip: u32, bounds: Rect) -> bool {
		while clip != NONE {
			let at = clip as usize;
			let record = self.bufs.data[at + 3];
			if record[0] > 0.5
				|| self.bufs.data[at + 1] != [0.0; 4]
				|| self.bufs.data[at + 2] != [0.0; 4]
				|| !Rect::from(self.bufs.data[at]).contains_rect(&bounds)
			{
				return false;
			}
			let parent = record[1].to_bits();
			if parent >= clip {
				break;
			}
			clip = parent;
		}
		true
	}

	/// The part of `c`'s source (local px) its square clips leave, for a
	/// composite that only moves it and whose every edge lands on the pixel
	/// grid: no pixel of it is partly covered.
	fn aligned_quad(&self, surf: &Surf, c: &Comp) -> Option<Rect> {
		let shift = c.m.w_axis.truncate().truncate();
		if c.m != Mat4::from_translation(shift.extend(0.0)) {
			return None;
		}
		let visible = c.quad.intersect(&c.src);
		if c.shape.w < 0.0
			|| c.shape.w > 0.0
				&& (c.sr0 != [0.0; 4] || c.sr1 != [0.0; 4] || !c.shape.contains_rect(&visible))
		{
			return None;
		}
		let bounds = visible + shift;
		if visible.is_empty() || !surf.near_pixel_aligned(bounds) {
			return None;
		}
		let (NONE, trimmed) = self.trim_to_clips(surf, c.params[2].to_bits(), bounds)? else {
			return None;
		};
		Some(if trimmed == bounds {
			visible
		} else {
			trimmed - shift
		})
	}

	/// Whether `c`'s own shape is one rounded rect: its box, or a shape
	/// record of a single member without a local clip.
	fn lone_rrect(&self, c: &Comp) -> bool {
		c.shape.w > 0.0
			|| c.shape.w < 0.0
				&& c.sr0[1].to_bits() == NONE
				&& self.bufs.data[c.sr0[0].to_bits() as usize] == [1.0, 0.0, 0.0, 0.0]
	}

	/// `bounds` (parent px) within the square clips of the chain `clip`, and
	/// the chain's one rounded clip, if any (`NONE`). `None` when a square
	/// clip's edge partly covers pixels, a second clip is rounded, the chain
	/// holds other shapes, or nothing is left.
	fn trim_to_clips(&self, surf: &Surf, mut clip: u32, bounds: Rect) -> Option<(u32, Rect)> {
		let mut rounded = NONE;
		let mut trimmed = bounds;
		let aligned = surf.near_pixel_aligned(bounds);
		while clip != NONE {
			let [rect, r0, r1, record] = [0, 1, 2, 3].map(|row| self.bufs.data[clip as usize + row]);
			if record[0] > 0.5 {
				return None;
			}
			let rect = Rect::from(rect);
			if r0 == [0.0; 4] && r1 == [0.0; 4] {
				if surf.near_pixel_aligned(rect) {
					trimmed = trimmed.intersect(&rect);
				} else {
					// Its ramp must miss every pixel center drawn.
					let reach = if aligned { 0.0 } else { self.clip_pad(surf) };
					if !rect.outset(-reach).contains_rect(&trimmed) {
						return None;
					}
				}
			} else if rounded == NONE {
				rounded = clip;
			} else {
				return None;
			}
			let parent = record[1].to_bits();
			if parent >= clip {
				break;
			}
			clip = parent;
		}
		(!trimmed.is_empty()).then_some((rounded, trimmed))
	}

	/// Whether `c`'s mask steps: two neighboring stops share an offset, or it
	/// repeats and starts over.
	fn mask_has_hard_stop(&self, c: &Comp) -> bool {
		let start = c.extra[2] as usize;
		let stops = &self.bufs.data[start..start + c.extra[3] as usize];
		stops
			.first()
			.is_some_and(|[_, _, repeating, _]| *repeating > 0.5)
			|| stops.windows(2).any(|pair| pair[1][0] <= pair[0][0])
	}

	/// Antialiasing reach of a clip edge on `surf`, in logical px: a pixel
	/// plus the edge ramp (what [`ClipEntry::rounded`] insets a level's
	/// interior by).
	pub(super) fn clip_pad(&self, surf: &Surf) -> f32 {
		(1.0
			+ self.bufs.globals[surf.globals as usize / SLOT as usize]
				.edge
				.recip())
			/ surf.scale
	}

	pub(super) fn push_prim(&mut self, surf: &mut Surf, p: Prim, tex: Tex) {
		self.push_prim_quads(surf, p, tex, &[]);
	}

	/// Emits one draw, optionally restricted to disjoint strips of the original
	/// quad.
	pub(super) fn push_prim_quads(
		&mut self,
		surf: &mut Surf,
		mut p: Prim,
		tex: Tex,
		quads: &[Rect],
	) {
		if surf.alpha < 1.0 {
			// A folded layer's opacity (`Self::folded` admits only what
			// scales with these): an image's own, else the solid color.
			if p.kind & kind::BITS == kind::IMAGE {
				p.p0[0] *= surf.alpha;
			} else {
				p.color = faded(p.color, surf.alpha);
			}
		}
		let (kept, _) = kept_clips(&surf.clips, &Span::of(&p.quad));
		p.clip = clip_index(&surf.clips, kept);
		let pipe = match p.kind & kind::BITS {
			kind::RRECT if p.paint == NONE && p.p0 == [0.0; 4] => Some(Pipe::Solid),
			kind::IMAGE if p.p0[1] == 0.0 && p.p0[2] != 1.0 && p.p0[3] == 0.0 => Some(Pipe::Image),
			_ => None,
		};
		let pipe = if let Some(pipe) = pipe
			&& surf.single_sample
			&& p.r0 == [0.0; 4]
			&& p.r1 == [0.0; 4]
			&& surf.pixel_aligned(p.rect)
			&& self.square_clips_contain(p.clip, p.rect)
		{
			// No fringe or clip coverage. The rasterizer supplies the exact edge.
			p.quad = p.rect;
			pipe
		} else {
			let pathless = clips_pathless(&surf.clips, kept);
			let pipe = self.prim_pipe(p.kind & kind::BITS, pathless, p.paint);
			if p.kind & kind::BITS == kind::RRECT && p.p0 == [0.0; 4] {
				match pipe {
					Pipe::Rect => Pipe::Fill,
					Pipe::PrimPathless if self.compact => Pipe::PaintedFill(None),
					Pipe::Paint(kind) if self.compact && pathless => Pipe::PaintedFill(Some(kind)),
					Pipe::Prim if self.compact && p.paint == NONE && self.clips_fit(p.clip, 1.0) => {
						Pipe::ShapeFill
					},
					_ => pipe,
				}
			} else if pipe == Pipe::Shadow {
				if p.p0[0] * surf.scale < 0.1 {
					Pipe::ShadowSharp
				} else if p.clip == NONE && p.p0[1] <= 0.5 {
					Pipe::ShadowSimple
				} else {
					pipe
				}
			} else {
				pipe
			}
		};
		let quad = p.quad;
		surf.touch(quad);
		let start = self.bufs.prim_count as u32;
		if quads.is_empty() {
			self.bufs.push_instance(p);
		} else {
			let extra = (self.bufs.prim_count + quads.len()).saturating_sub(self.bufs.prims.len());
			self.bufs.prims.reserve(extra);
			for &quad in quads {
				self.bufs.push_instance(Prim { quad, ..p });
			}
		}
		surf.add_draw(pipe, tex, start..self.bufs.prim_count as u32, quad);
	}

	pub(super) fn push_comp(&mut self, surf: &mut Surf, mut comp: Comp, pipe: Pipe, tex: Tex) {
		// Every composite's first parameter is its opacity.
		comp.params[0] *= surf.alpha;
		let pipe = self.narrow_comp(surf, pipe, &mut comp);
		surf.opaque_pixels &= !pipe.lowers_alpha();
		let bounds = project_bounds(&comp.m, &comp.quad).unwrap_or(surf.bounds);
		surf.touch(bounds);
		let idx = self.bufs.comps.len() as u32;
		self.bufs.comps.push(comp);
		surf.add_draw(pipe, tex, idx..idx + 1, bounds);
	}

	/// [`Self::push_comp`] for a raster under rounded clips: the pixels no
	/// clip edge or corner reaches are copied by [`Pipe::CompBlit`], and only
	/// the strips around them shade the clip chain. A pane's composite covers
	/// most of the window; walking its rounded clip in every pixel took half
	/// a frame's GPU time on a Mali-G52.
	pub(super) fn push_raster(&mut self, surf: &mut Surf, comp: Comp, tex: Tex) {
		let Some(core) = self.blit_core(surf, &comp) else {
			self.push_comp(surf, comp, Pipe::Comp(BlendMode::Normal), tex);
			return;
		};
		let outer = comp.quad;
		let strips = [
			Rect::new(outer.x, outer.y, outer.w, core.y - outer.y),
			Rect::new(outer.x, core.bottom(), outer.w, outer.bottom() - core.bottom()),
			Rect::new(outer.x, core.y, core.x - outer.x, core.h),
			Rect::new(core.right(), core.y, outer.right() - core.right(), core.h),
		];
		for quad in strips {
			if quad.w > 0.0 && quad.h > 0.0 {
				self.push_comp(surf, Comp { quad, ..comp }, Pipe::Comp(BlendMode::Normal), tex);
			}
		}
		let mut copy = Comp { quad: core, ..comp };
		copy.params[0] *= surf.alpha;
		let bounds = project_bounds(&copy.m, &core).unwrap_or(surf.bounds);
		surf.touch(bounds);
		let idx = self.bufs.comps.len() as u32;
		self.bufs.comps.push(copy);
		surf.add_draw(Pipe::CompBlit, tex, idx..idx + 1, bounds);
	}

	/// The part of `c`'s source (its local px, on `surf`'s pixel grid) that
	/// every clip and source edge covers fully, for an unmasked, untransformed
	/// raster [`Self::narrow_comp`] cannot copy whole. `None` where splitting it
	/// off would not pay.
	fn blit_core(&self, surf: &Surf, c: &Comp) -> Option<Rect> {
		#[cfg(test)]
		if WHOLE_RASTERS.get() {
			return None;
		}
		if c.params[1] != 0.0
			|| c.params[3] != 0.0
			|| c.shape != Rect::ZERO
			|| !self.whole_pixels(surf)
		{
			return None;
		}
		let shift = c.m.w_axis.truncate().truncate();
		if c.m != Mat4::from_translation(shift.extend(0.0)) || !c.quad.contains_rect(&c.src) {
			return None;
		}
		if self.aligned_quad(surf, c).is_some() {
			return None;
		}
		let bounds = c.src + shift;
		let (mut lo, mut hi) = (bounds.origin(), bounds.max());
		let mut clip = c.params[2].to_bits();
		while clip != NONE {
			let at = clip as usize;
			let record = self.bufs.data[at + 3];
			if record[0] > 0.5 {
				return None;
			}
			// Between its corners' rows a rounded rect is its box.
			let rect = Rect::from(self.bufs.data[at]);
			let ([_, tl, _, tr], [_, br, _, bl]) = (self.bufs.data[at + 1], self.bufs.data[at + 2]);
			lo = lo.max(rect.origin() + Vec2::new(0.0, tl.max(tr)));
			hi = hi.min(rect.max() - Vec2::new(0.0, br.max(bl)));
			let parent = record[1].to_bits();
			if parent >= clip {
				break;
			}
			clip = parent;
		}
		// Whole pixels inside every edge: their centers lie past its ramp,
		// also where rounding put a grid line a hair to either side.
		let slack = Vec2::splat(1e-3);
		let lo = ((lo - surf.origin) * surf.scale - slack).ceil();
		let hi = ((hi - surf.origin) * surf.scale + slack).floor();
		let size = hi - lo;
		let whole = Vec2::from(c.src.size()) * surf.scale;
		if !(size.x >= 1.0 && size.y >= 1.0)
			|| size.x * size.y < MIN_BLIT_CORE.max(0.5 * whole.x * whole.y)
		{
			return None;
		}
		let lo = lo / surf.scale + surf.origin - shift;
		let hi = hi / surf.scale + surf.origin - shift;
		Some(Rect::new(lo.x, lo.y, hi.x - lo.x, hi.y - lo.y))
	}

	/// Pushes `rect`/`radii` intersected with the current clip. A nested clip
	/// keeps the rounded corners it shares with its ancestors (an
	/// `overflow: hidden` box filling a rounded card stays rounded).
	pub(super) fn push_clip(&mut self, surf: &mut Surf, rect: Rect, radii: Radii) {
		let (rect, radii) = match surf.clips.last() {
			Some(top) => intersect_rounded((top.rect, top.radii), (rect, radii)),
			None => (rect, radii.clamped(&rect)),
		};
		let (a, b) = radii4(&radii);
		let data = self.push_data(&[rect.to_array(), a, b, [
			0.0,
			surf.packed_clip(),
			0.0,
			radii.drawn_exponent(),
		]]);
		let hash = mix(surf.clip_hash(), hash_of(&(rect, radii)));
		let pathless = clips_pathless(&surf.clips, surf.clips.len());
		let pad = self.clip_pad(surf);
		surf
			.clips
			.push(ClipEntry::rounded((rect, radii), data, hash, pad, pathless));
	}

	/// Appends the header of a stored path, or the inline grid and its edges
	/// for a placement that cannot use the store. Returns the target bounds
	/// of its bins and its first row; `None` when nothing shows.
	pub(super) fn push_path(
		&mut self,
		surf: &Surf,
		path: &Path,
		coverage: (FillRule, Edges),
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
	) -> Option<(Rect, u32)> {
		let visible = surf.visible();
		if visible.is_empty() {
			return None;
		}
		let support = visible.outset(1.0 / surf.scale).intersect(&surf.bounds);
		self.push_path_in(path, coverage, stroke, transform, support, surf.scale)
	}

	fn push_path_in(
		&mut self,
		path: &Path,
		coverage: (FillRule, Edges),
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		support: Rect,
		scale: f32,
	) -> Option<(Rect, u32)> {
		self
			.caches
			.path_memo
			.append(path, coverage, stroke, transform, support, scale, &mut self.bufs.data)
			.or_else(|| {
				self.caches.path_tiles.append(
					path,
					coverage,
					stroke,
					transform,
					support,
					scale,
					&mut self.bufs.data,
				)
			})
	}

	pub(super) fn path_prim(
		&mut self,
		sh: &Shared,
		surf: &mut Surf,
		path: &Path,
		coverage: (FillRule, Edges),
		stroke: Option<&PreparedStroke>,
		transform: Affine2,
		paint: &Paint,
	) {
		// Path paints are evaluated in the path's own space.
		let (paint, color) = self.push_paint(sh, surf, paint, Vec2::ZERO, surf.scale);
		if paint == NONE && color.0[3] <= 0.0 {
			return;
		}
		let Some((bounds, base)) = self.push_path(surf, path, coverage, stroke, transform) else {
			return;
		};
		let inverse = transform.inverse();
		let mut p = prim(kind::PATH);
		p.quad = bounds;
		p.paint = paint;
		p.color = color;
		p.extra = base;
		p.p0 = inverse.matrix2.to_cols_array();
		p.p1 = [inverse.translation.x, inverse.translation.y, 0.0, 0.0];
		self.push_prim(surf, p, Tex::Dummy);
	}

	/// A clip sampled in composite-local space, not in the destination
	/// surface's coordinates (which may be perspective transformed).
	pub(super) fn composite_output_clip(
		&mut self,
		clip: &crate::LayerOutputClip,
		base: Vec2,
		support: Rect,
		scale: f32,
		parent: u32,
	) -> u32 {
		let parent = row_bits(parent);
		let empty = [Rect::ZERO.to_array(), [0.0; 4], [0.0; 4], [2.0, parent, row_bits(NONE), 0.0]];
		let rows = match clip {
			crate::LayerOutputClip::Rounded(rect, radii) => {
				let rect = *rect - base;
				if rect.is_empty() {
					empty
				} else {
					let radii = radii.clamped(&rect);
					let (x, y) = radii4(&radii);
					[rect.to_array(), x, y, [0.0, parent, 0.0, radii.drawn_exponent()]]
				}
			},
			crate::LayerOutputClip::Path(path, rule) => {
				let transform = Affine2::from_translation(-base);
				self
					.push_path_in(path, (*rule, Edges::Smooth), None, transform, support, scale)
					.map_or(empty, |(rect, i)| {
						[rect.to_array(), [0.0; 4], [0.0; 4], [2.0, parent, row_bits(i), 0.0]]
					})
			},
		};
		self.push_data(&rows)
	}

	pub(super) fn path_clip(
		&mut self,
		surf: &mut Surf,
		path: &Path,
		coverage: (FillRule, Edges),
		transform: Affine2,
		hash: u64,
	) {
		let (rect, path_data) = self
			.push_path(surf, path, coverage, None, transform)
			.unwrap_or_else(|| (Rect::default(), NONE));
		let data = self.push_data(&[rect.to_array(), [0.0; 4], [0.0; 4], [
			2.0,
			surf.packed_clip(),
			row_bits(path_data),
			0.0,
		]]);
		let hash = mix(surf.clip_hash(), hash);
		surf.clips.push(ClipEntry::curved(rect, data, hash));
	}

	/// Pushes the shapes of `shape` moved by `shift` into the current
	/// surface's px.
	pub(super) fn push_shape(&mut self, shape: &ShapeSet, shift: Vec2) -> u32 {
		let smoothness = if shape.smoothness.is_finite() {
			shape.smoothness.max(0.0)
		} else {
			0.0
		};
		// A nonzero third field is an outline's width, negative for a band
		// outside the contour; `drawn` yields no shape for one that is not
		// positive.
		let stroke = shape.stroke.map_or(0.0, |w| {
			let w = w.clamp(0.0, 1.0e9);
			match shape.align {
				StrokeAlign::Inside => w,
				StrokeAlign::Outside => -w,
			}
		});
		let base = self.push_data(&[[0.0, smoothness, stroke, 0.0]]);
		let mut count = 0;
		for s in shape.drawn() {
			self.push_shape_row(s.rect + shift, s.radii, s.exponent);
			count += 1;
		}
		self.bufs.data[base as usize][0] = count as f32;
		base
	}

	/// Pushes the record of a one-shape, unblended set of `rect`/`radii`
	/// (their own exponent): what [`Self::push_shape`] writes for it.
	pub(super) fn push_rrect_shape(&mut self, rect: Rect, radii: Radii) -> u32 {
		let base = self.push_data(&[[1.0, 0.0, 0.0, 0.0]]);
		self.push_shape_row(rect, radii, radii.exponent);
		base
	}

	/// One shape's rows of a shape record.
	fn push_shape_row(&mut self, rect: Rect, radii: Radii, exponent: f32) {
		let (r0, r1) = radii4(&radii.clamped(&rect));
		let exponent = crate::scene::drawn_exponent(exponent);
		self.push_data(&[rect.to_array(), r0, r1, [exponent, 0.0, 0.0, 0.0]]);
	}

	pub(super) fn push_shape_clip(&mut self, surf: &mut Surf, shape: &ShapeSet) {
		let shape_index = self.push_shape(shape, surf.offset);
		let rect = (shape.bounds() + surf.offset).intersect(&surf.visible());
		let data = self.push_data(&[rect.to_array(), [0.0; 4], [0.0; 4], [
			1.0,
			surf.packed_clip(),
			row_bits(shape_index),
			0.0,
		]]);
		let hash = mix(surf.clip_hash(), hash_of(shape));
		surf.clips.push(ClipEntry::curved(rect, data, hash));
	}

	pub(super) fn shape_prim(
		&mut self,
		sh: &Shared,
		scale: f32,
		surf: &mut Surf,
		shape: &ShapeSet,
		paint: &Paint,
	) {
		let rect = shape.bounds();
		if rect.is_empty() {
			return;
		}
		let rect = rect + surf.offset;
		let quad = rect.outset(1.0 / scale);
		if !quad.intersects(&surf.visible()) {
			return;
		}
		let (paint, color) = self.push_paint(sh, surf, paint, rect.origin(), surf.scale);
		if paint == NONE && color.0[3] <= 0.0 {
			return;
		}
		let mut p = prim(kind::SHAPE);
		p.rect = rect;
		p.quad = quad;
		p.extra = self.push_shape(shape, surf.offset);
		p.paint = paint;
		p.color = color;
		self.push_prim(surf, p, Tex::Dummy);
	}

	/// Data index and solid color for a paint drawn at `scale` device px per
	/// logical px, with geometry placed relative to the primitive's `origin`.
	pub(super) fn push_paint(
		&mut self,
		sh: &Shared,
		surf: &mut Surf,
		paint: &Paint,
		origin: Vec2,
		scale: f32,
	) -> (u32, PremulRgba) {
		match paint {
			Paint::Solid(c) => (NONE, c.clamp().premultiply()),
			Paint::Gradient(gradient) => self.push_gradient(gradient, origin),
			Paint::Mesh(mesh) => {
				let base = self.push_data(&[
					[3.0, 0.0, 0.0, flag(mesh.tile.is_some())],
					paint_tile(mesh.tile, origin).to_array(),
					paint_tile_meta(mesh.tile),
				]);
				let Some((count, bins)) = bins::push_mesh(&mut self.bufs.data, mesh, scale) else {
					self.bufs.data.truncate(base as usize);
					return (NONE, PremulRgba::default());
				};
				self.bufs.data[base as usize][1] = count as f32;
				self.bufs.data[base as usize][2] = bins as f32;
				(base, PremulRgba::default())
			},
			Paint::Custom { kind, data, tile, offset } => {
				let state = sh.pipes.paint_state(*kind);
				if state != EffectState::Ready {
					surf.missing |= self.skip_effect(state);
					return (NONE, PremulRgba::default());
				}
				let at = [origin[0] + offset[0], origin[1] + offset[1]];
				let header = [CUSTOM_PAINT, f32::from(kind.id()), at[0], at[1]];
				let base = self.push_data(&[header]);
				let Some(encode) = kind.encode() else {
					let (rows, rest) = data.as_chunks::<4>();
					self.bufs.data.extend_from_slice(rows);
					if !rest.is_empty() {
						let mut last = [0.0; 4];
						last[..rest.len()].copy_from_slice(rest);
						self.bufs.data.push(last);
					}
					return (base, PremulRgba::default());
				};
				let mut record =
					PaintRecord::new(&mut self.bufs.data, data, origin, *tile, *offset, scale);
				match encode(&mut record) {
					PaintFill::Record => (base, PremulRgba::default()),
					PaintFill::Solid(color) => {
						self.bufs.data.truncate(base as usize);
						(NONE, color.clamp().premultiply())
					},
					PaintFill::Nothing => {
						self.bufs.data.truncate(base as usize);
						(NONE, PremulRgba::default())
					},
				}
			},
		}
	}

	fn push_gradient(&mut self, g: &Gradient, origin: Vec2) -> (u32, PremulRgba) {
		let mut transform = g.transform;
		if g.tile.is_none() {
			transform.translation += origin;
		}
		if !transform.is_finite() {
			return (NONE, PremulRgba::default());
		}
		// Keep the CSS/native fast path: bake a pure translation into geometry
		// and store no transform rows. Keep focal circles in their original
		// coordinates so a large translation cannot erase their separation.
		let bake_shift = transform.matrix2 == Mat2::IDENTITY
			&& (transform.translation == Vec2::ZERO
				|| !matches!(g.geometry, GradientGeometry::Focal { .. }));
		let (shift, inverse) = if bake_shift {
			(transform.translation, None)
		} else {
			let inverse = transform.inverse();
			if !inverse.is_finite() {
				return (NONE, PremulRgba::default());
			}
			(Vec2::ZERO, Some(inverse))
		};
		let stops = g.stops();
		match stops {
			[] => return (NONE, PremulRgba::default()),
			[only]
				if !matches!(g.geometry, GradientGeometry::Focal { .. })
					&& tile_covers_plane(g.tile) =>
			{
				return (NONE, only.color.clamp().premultiply());
			},
			_ => {},
		}
		if stops.iter().all(|s| s.color.a() <= 0.0) {
			return (NONE, PremulRgba::default());
		}
		let (kind, geometry, focus) = match g.geometry {
			GradientGeometry::Linear { start, end } => {
				(0.0, [start.x + shift.x, start.y + shift.y, end.x + shift.x, end.y + shift.y], None)
			},
			GradientGeometry::Elliptical { center, radius } => {
				(1.0, [center.x + shift.x, center.y + shift.y, radius.x, radius.y], None)
			},
			GradientGeometry::Conic { center, angle } => {
				(2.0, [center.x + shift.x, center.y + shift.y, angle, 0.0], None)
			},
			GradientGeometry::Focal { center, radius, focus, focus_radius } => (
				4.0,
				[center.x + shift.x, center.y + shift.y, radius, 0.0],
				Some([focus.x + shift.x, focus.y + shift.y, focus_radius, 0.0]),
			),
		};
		let straight = g.alpha == AlphaInterpolation::Straight;
		let linear = g.color_space == GradientColorSpace::LinearSrgb;
		let flags = u8::from(g.tile.is_some())
			| (u8::from(inverse.is_some()) << 1)
			| (u8::from(straight) << 2)
			| (u8::from(linear) << 3)
			| (u8::from(g.later_hard_stops) << 4);
		let base = self.push_data(&[
			[kind, stops.len() as f32, f32::from(g.spread as u8), f32::from(flags)],
			geometry,
		]);
		if let Some(tile) = g.tile {
			self.push_data(&[paint_tile(Some(tile), origin).to_array(), paint_tile_meta(Some(tile))]);
		}
		if let Some(inv) = inverse {
			self.push_data(&[[inv.matrix2.x_axis.x, inv.matrix2.y_axis.x, inv.translation.x, 0.0], [
				inv.matrix2.x_axis.y,
				inv.matrix2.y_axis.y,
				inv.translation.y,
				0.0,
			]]);
		}
		if let Some(focus) = focus {
			self.bufs.data.push(focus);
		}
		let mut previous = f32::NEG_INFINITY;
		for stop in stops {
			previous = if stop.offset.is_finite() {
				stop.offset.max(previous)
			} else {
				previous.max(0.0)
			};
			let mut color = stop.color.clamp();
			if linear {
				for channel in &mut color.0[..3] {
					*channel = stencil_color::srgb_to_linear(*channel);
				}
			}
			let color = if straight {
				color.0
			} else {
				color.premultiply().0
			};
			self.push_data(&[[previous, 0.0, 0.0, 0.0], color]);
		}
		(base, PremulRgba::default())
	}

	/// Subtracts a fully covered part of `inner` from `quad`. In either the
	/// horizontal or the vertical straight band of a rounded rect the shader's
	/// ellipse branch cannot run: distance there is just distance to the box.
	/// Keep the wider saving, measured in the part the surface can see.
	pub(super) fn outline_strips(
		quad: Rect,
		inner: Rect,
		radii: Radii,
		visible: Rect,
		pad: f32,
		scale: f32,
	) -> Option<[Rect; 4]> {
		let view = quad.intersect(&visible);
		let min_area = (32.0 / scale) * (32.0 / scale);
		if view.w * view.h < min_area || inner.is_empty() {
			return None;
		}

		// Also guard the shader's subtraction of large coordinates (e.g.
		// a long scrolled layer) when its f32 precision exceeds a pixel.
		let magnitude = (inner.x.abs() + inner.w)
			.max(inner.y.abs() + inner.h)
			.max(quad.x.abs() + quad.w)
			.max(quad.y.abs() + quad.h);
		let pad = pad.max(8.0 * f32::EPSILON * magnitude);
		let (l, r) = (inner.x + pad, inner.right() - pad);
		let (t, b) = (inner.y + pad, inner.bottom() - pad);
		let area = |l: f32, t: f32, r: f32, b: f32| {
			(r.min(view.right()) - l.max(view.x)).max(0.0)
				* (b.min(view.bottom()) - t.max(view.y)).max(0.0)
		};
		let (xl, xr) = (l + radii.tl[0].max(radii.bl[0]), r - radii.tr[0].max(radii.br[0]));
		let (yt, yb) = (t + radii.tl[1].max(radii.tr[1]), b - radii.bl[1].max(radii.br[1]));
		let horizontal = area(l, yt, r, yb);
		let vertical = area(xl, t, xr, b);
		// An extra three instances should buy at least a 32x32 device-pixel
		// patch and a material fraction of the visible quad.
		if horizontal.max(vertical) < min_area.max(view.w * view.h * 0.125) {
			return None;
		}
		let (l, t, r, b) = if horizontal >= vertical {
			(l, yt, r, yb)
		} else {
			(xl, t, xr, b)
		};
		let (l, t) = (l.max(quad.x), t.max(quad.y));
		let (r, b) = (r.min(quad.right()), b.min(quad.bottom()));
		// Snap inner seams to the exact f32 values vertex positions reconstruct,
		// keeping them inside the cutout (already inset by `pad`).
		let h0 = t - quad.y;
		let t = quad.y + h0;
		let w1 = l - quad.x;
		let l = quad.x + w1;
		let h1 = b - t;
		let b = t + h1;
		if l >= r || t >= b {
			return None;
		}
		let mut w2 = quad.right() - r;
		if r + w2 < quad.right() {
			w2 = w2.next_up();
		}
		let mut h3 = quad.bottom() - b;
		if b + h3 < quad.bottom() {
			h3 = h3.next_up();
		}
		let strips = [
			Rect::from_origin_size(quad.origin(), Size::new(quad.w, h0)),
			Rect::new(quad.x, t, w1, h1),
			Rect::new(r, t, w2, h1),
			Rect::new(quad.x, b, quad.w, h3),
		];
		// Verify interior seams match bit-for-bit (zero crack, zero doubled seam)
		// and outer edges reach quad without shrinking.
		(strips[0].bottom() == t
			&& strips[1].right() == l
			&& strips[1].bottom() == b
			&& strips[2].right() >= quad.right()
			&& strips[3].bottom() >= quad.bottom())
		.then_some(strips)
	}

	/// Only the raster quads change; the instances share the full outline's
	/// shading coordinates, clip, damage bounds, and draw range.
	pub(super) fn push_outline(
		&mut self,
		surf: &mut Surf,
		p: Prim,
		quad: Rect,
		inner: Rect,
		radii: Radii,
	) {
		let pad = self.clip_pad(surf);
		let visible = surf.visible().outset(pad);
		let Some(mut strips) = Self::outline_strips(quad, inner, radii, visible, pad, surf.scale)
		else {
			return self.push_prim(surf, p, Tex::Dummy);
		};
		let mut n = 0;
		for i in 0..strips.len() {
			if !strips[i].is_empty() {
				strips.swap(n, i);
				n += 1;
			}
		}
		if n == 0 {
			// A spread/offset shadow's entire quad can fall in the hole.
			// Keep the command's original damage item even without a draw.
			surf.touch(quad);
		} else {
			self.push_prim_quads(surf, p, Tex::Dummy, &strips[..n]);
		}
	}

	pub(super) fn push_border(
		&mut self,
		surf: &mut Surf,
		p: Prim,
		quad: Rect,
		rect: Rect,
		radii: Radii,
	) {
		let [t, r, b, l] = p.p0;
		// Match shade_rrect's inner rect, including subtraction order.
		let inner = Rect::from_origin_size(
			rect.origin() + Vec2::new(l, t),
			Size::new(rect.w - r - l, rect.h - t - b),
		);
		self.push_outline(surf, p, quad, inner, radii.inset(Insets::from(p.p0)));
	}

	/// Fill (`widths` zero) or uniform ring.
	pub(super) fn rrect(
		&mut self,
		sh: &Shared,
		scale: f32,
		surf: &mut Surf,
		rect: Rect,
		radii: Radii,
		paint: &Paint,
		widths: Insets,
	) {
		let quad = rect.outset(1.0 / scale);
		if rect.is_empty() || !quad.intersects(&surf.visible()) {
			return;
		}
		let (paint_idx, color) = self.push_paint(sh, surf, paint, rect.origin(), surf.scale);
		if paint_idx == NONE && color.0[3] <= 0.0 {
			return;
		}
		let radii = radii.clamped(&rect);
		let (r0, r1) = radii4(&radii);
		let mut p = prim(kind::corners(kind::RRECT, radii.drawn_exponent()));
		p.quad = quad;
		p.rect = rect;
		p.r0 = r0;
		p.r1 = r1;
		p.p0 = widths.to_array();
		p.color = color;
		p.paint = paint_idx;
		// Registered paint WGSL receives the entire Prim, including quad.
		if widths.to_array() == [0.0; 4] || self.custom_paint(paint_idx).is_some() {
			self.push_prim(surf, p, Tex::Dummy);
		} else {
			self.push_border(surf, p, quad, rect, radii);
		}
	}

	pub(super) fn border(
		&mut self,
		scale: f32,
		surf: &mut Surf,
		rect: Rect,
		radii: Radii,
		widths: Insets,
		colors: [Rgba; 4],
		styles: [LineStyle; 4],
	) {
		let clean = |w: f32| if w.is_finite() { w.max(0.0) } else { 0.0 };
		let widths = Insets::new(
			clean(widths.top),
			clean(widths.right),
			clean(widths.bottom),
			clean(widths.left),
		);
		let quad = rect.outset(1.0 / scale);
		if rect.is_empty()
			|| (widths.top <= 0.0 && widths.right <= 0.0 && widths.bottom <= 0.0 && widths.left <= 0.0)
			|| !quad.intersects(&surf.visible())
		{
			return;
		}
		let extra = self.push_data(&colors.map(|c| faded(c.clamp().premultiply(), surf.alpha).0));
		let radii = radii.clamped(&rect);
		let (r0, r1) = radii4(&radii);
		let mut p = prim(kind::corners(kind::RRECT, radii.drawn_exponent()));
		p.quad = quad;
		p.rect = rect;
		p.r0 = r0;
		p.r1 = r1;
		p.p0 = widths.into();
		p.p1 = styles.map(|s| s as u8 as f32);
		p.color = colors[0].clamp().premultiply();
		p.extra = extra;
		self.push_border(surf, p, quad, rect, radii);
	}

	pub(super) fn shadow(
		&mut self,
		scale: f32,
		surf: &mut Surf,
		rect: Rect,
		radii: Radii,
		s: &Shadow,
	) {
		if rect.is_empty() || s.color.a() <= 0.0 {
			return;
		}
		let sigma = s.blur.max(0.0) * 0.5;
		let box_radii = radii.clamped(&rect);
		let moved = rect + s.offset;
		let (shape, shape_radii, quad) = if s.inset {
			(moved.outset(-s.spread), box_radii.spread(-s.spread), rect.outset(1.0 / scale))
		} else {
			let shape = moved.outset(s.spread);
			if shape.is_empty() {
				return;
			}
			(shape, box_radii.spread(s.spread), shape.outset(3.0 * sigma + 1.0 / scale))
		};
		if !quad.intersects(&surf.visible()) {
			return;
		}
		let shape = Rect { w: shape.w.max(0.0), h: shape.h.max(0.0), ..shape };
		let shape_radii = shape_radii.clamped(&shape);
		let (s0, s1) = radii4(&shape_radii);
		let (b0, b1) = radii4(&box_radii);
		let extra = self.push_data(&[b0, b1]);
		let mut p = prim(kind::corners(kind::SHADOW, shape_radii.drawn_exponent()));
		p.quad = quad;
		p.rect = shape;
		p.r0 = s0;
		p.r1 = s1;
		p.p0 = [sigma, flag(s.inset), box_radii.drawn_exponent(), 0.0];
		p.p1 = rect.to_array();
		p.color = s.color.clamp().premultiply();
		p.extra = extra;
		if !s.inset {
			// The unshifted box masks out the shadow, even with blur.
			self.push_outline(surf, p, quad, rect, box_radii);
		} else if sigma == 0.0 {
			// Here the translated/spread shape cuts the hole. A blurred
			// inset never quite reaches full coverage (truncated Gaussian).
			self.push_outline(surf, p, quad, shape, shape_radii);
		} else {
			self.push_prim(surf, p, Tex::Dummy);
		}
	}
}
