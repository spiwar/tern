//! Backdrops and filter passes.

use stencil_color::filter as matrix;

use super::*;

/// The source of a seed whose slot is not known yet: larger than any quad, as
/// the atlas around a slot is, so no pipeline is chosen for an exact copy.
const UNPLACED: Rect = Rect::new(-1e9, -1e9, 2e9, 2e9);

/// What a layer reads its backdrop for ([`Canvas::plan_backdrop`]).
pub(super) enum Read {
	/// Its backdrop filters' result, composited under its content (and its
	/// sense request).
	Composite,
	/// The same, for glass seeding its raster (this many texels per local px)
	/// with that result ([`Canvas::plan_seed`]): only the punch lands in the
	/// parent.
	Seed(f32),
	/// Vibrant ink ([`Layer::vibrancy`]): the region kept for the ink's
	/// `fmode::VIBRANT` pass (its parameters' index in `bufs.fparams` and the
	/// pass, whose `aux` becomes the result's atlas). Nothing composites.
	/// `late` when the ink's raster is drawn among the parent's segments.
	Vibrant { params: usize, pass: Op, late: bool },
}

/// A backdrop read planned: its result key and where the result lies.
pub(super) struct Planned {
	pub(super) key:        u64,
	/// Parent device px of the result's texel 0.
	pub(super) tex_origin: Vec2,
	/// The atlas holding the result (`Tex::Backdrop`).
	atlas:                 u64,
	/// Its slot there; `None` until the parent's batch is packed.
	slot:                  Option<[u32; 2]>,
}

/// Glass's raster seed ([`Canvas::plan_seed`]): its filtered backdrop drawn
/// as the first thing in its raster, in the layer's local px.
pub(super) struct Seed {
	/// The draw, its transform and clip to be set by the raster's surface.
	pub(super) comp:     Comp,
	/// The backdrop atlas it samples.
	pub(super) tex:      Tex,
	/// The backdrop's result key: the seed's item hash.
	pub(super) key:      u64,
	/// Whether every filter in the seed backdrop's chain was compiled.
	pub(super) complete: bool,
	/// Set while the result waits in the parent's batch, whose flush places
	/// the draw ([`Canvas::place_seed`]).
	late:                Option<SeedSpace>,
}

/// Texels past a slot's margin that stay filled behind everything a blur
/// reads for the region itself: the guard ([`SLOT_GUARD`]) is one texel of
/// the blur's deepest level wider than its taps reach, and three texels
/// where nothing is downsampled.
const GUARD_SLACK: u32 = 2;

/// Whether a backdrop of `parent` filtered by `filters` is opaque wherever its
/// composite samples it, up to `reach` texels past its region
/// ([`sampled_past`]): every texel read is, and no filter reads past the
/// `margin` texels (and the guard) the extraction fills or past what a glass
/// pass drew, its slot.
fn opaque_backdrop(
	parent: &Surf,
	filters: &[Filter],
	margin: u32,
	reach: Option<[u32; 2]>,
) -> bool {
	let Some(reach) = reach.map(|[x, y]| x.max(y)) else {
		return false;
	};
	if parent.through || !parent.opaque_pixels {
		return false;
	}
	let (mut glass, mut read) = (false, 0.0);
	for f in filters {
		match f {
			Filter::Glass(_) | Filter::Blur(_) if glass => return false,
			Filter::Glass(g) => {
				glass = true;
				read += g.margin();
			},
			Filter::Blur(r) => read += 3.0 * r.max(0.0),
			Filter::Saturate(_) | Filter::Brightness(_) => {},
			_ => return false,
		}
	}
	let read = (read * parent.scale).ceil() as u32;
	read.saturating_add(reach) <= margin + GUARD_SLACK && (!glass || reach <= margin)
}

/// How far past its region (texels per axis) a backdrop's result is sampled
/// when composited under `m`: its quad's 1.5 px and a bilinear tap. `pitch`
/// is the size of the px drawn, in the parent's: 1 on its own grid, more in a
/// raster coarser than it. `None` when `m` is not upright.
fn sampled_past(m: &Mat4, pitch: f32) -> Option<[u32; 2]> {
	let (sx, sy, ..) = upright(m)?;
	Some([sx, sy].map(|s| (1.5 * s * pitch + 0.5).ceil() as u32))
}

impl Canvas {
	/// Plans `layer` reading what lies under `shape` (local px, mapped by
	/// `m` into `parent`), for `purpose`. `None` where nothing is read: the
	/// shape misses the parent, or only a sense request (or none) is left.
	pub(super) fn plan_backdrop(
		&mut self,
		cx: &Cx<'_>,
		sh: &Shared,
		parent: &mut Surf,
		layer: &Layer,
		m: &Mat4,
		shape: Rect,
		radii: Radii,
		opacity: f32,
		purpose: Read,
	) -> Option<Planned> {
		let scale = parent.scale;
		if shape.is_empty() {
			return None;
		}
		let late = matches!(purpose, Read::Vibrant { late: true, .. });
		let (seed, mut ink, density) = match purpose {
			Read::Composite => (false, None, scale),
			Read::Seed(density) => (true, None, density),
			Read::Vibrant { params, pass, .. } => (false, Some((params, pass)), scale),
		};
		let vibrant = ink.is_some();
		// Sensing still uses the unfiltered shape. A clip that covers nothing
		// must not schedule replace/punch passes, even with no foreground raster.
		let sense = layer.sense.as_ref().filter(|_| cfg!(native));
		let sense_only =
			!vibrant && (layer.backdrop.is_empty() || layer.clipped_backdrop_bounds(shape).is_empty());
		if sense_only && sense.is_none() {
			return None;
		}
		let filters = if sense_only {
			&[][..]
		} else {
			layer.backdrop.as_slice()
		};
		let m = *m;
		let mut bb: Option<Rect> = None;
		for c in shape.corners() {
			let h = m * c.extend(0.0).extend(1.0);
			if h.w <= 1e-6 {
				return None;
			}
			let p = Rect::from_origin_size(h.project().truncate(), Size::ZERO);
			bb = Some(bb.map_or(p, |b| b.union(&p)));
		}
		let bb = bb?;
		if !bb.outset(1.0).intersects(&parent.visible()) {
			return None;
		}
		let stretch = transform_scale(&m, &shape);
		let graph = filters.iter().any(|f| matches!(f, Filter::Graph(_)));
		let working = if graph {
			let local = inverse_bounds(&m, &parent.visible()).map_or(shape, |v| v.intersect(&shape));
			let read = filters_working_region(filters, local, (scale * stretch).recip());
			project_bounds(&m, &read).map_or(bb, |r| bb.union(&r))
		} else {
			bb
		};
		let to_texels = |pb: Rect| {
			[
				((pb.x - parent.origin[0]) * scale).floor().max(0.0),
				((pb.y - parent.origin[1]) * scale).floor().max(0.0),
				((pb.right() - parent.origin[0]) * scale)
					.ceil()
					.min(parent.extent[0] as f32),
				((pb.bottom() - parent.origin[1]) * scale)
					.ceil()
					.min(parent.extent[1] as f32),
			]
		};
		let [rx0, ry0, rx1, ry1] = to_texels(working.intersect(&parent.bounds));
		if rx1 <= rx0 || ry1 <= ry0 {
			return None;
		}
		let (rw, rh) = ((rx1 - rx0) as u32, (ry1 - ry0) as u32);
		let margin = (filter_margin(filters) * scale * stretch)
			.ceil()
			.clamp(0.0, 2048.0) as u32;
		let (align, guard) = slot_spacing(filters, scale);
		let fit = sh.max_dim.saturating_sub(2 * guard).max(1);
		let tw = (rw + 2 * margin).min(fit);
		let th = (rh + 2 * margin).min(fit);
		let tex_origin = [rx0 - margin as f32, ry0 - margin as f32];
		// The region actually read, in the parent's logical px.
		let read = Rect::new(
			parent.origin[0] + rx0 / scale,
			parent.origin[1] + ry0 / scale,
			rw as f32 / scale,
			rh as f32 / scale,
		);
		// Everything the result depends on: the filter chain, the request,
		// where it lands, and every item drawn so far under the region in each
		// surface the backdrop sees (up to its backdrop root).
		let (root, maps) = self.chain_maps();
		let mut h = stencil_hash::hasher();
		filters_hash(filters, &sh.images).feed(&mut h);
		for (fragment, _) in filters.iter().flat_map(Filter::contents) {
			if cx.me != Some(fragment.id) {
				cx.frags.get(fragment.id).map(|p| p.generation).feed(&mut h);
			}
		}
		if let Some(s) = sense {
			(s.id, s.revision).feed(&mut h);
			sh.sense_under.feed(&mut h);
		}
		// A kept read and a sensed one are different results.
		vibrant.feed(&mut h);
		(shape, radii).feed(&mut h);
		layer.shape.feed(&mut h);
		(m, layer.clip).feed(&mut h);
		(parent.origin, parent.scale).feed(&mut h);
		// What a glass pass draws of its slot: the punch samples it on the
		// parent's grid, a seed on its raster's.
		let drawn = sampled_past(&m, (scale / density).max(1.0));
		drawn.map(|r| r.map(u64::from)).feed(&mut h);
		[rx0, ry0, rx1, ry1].feed(&mut h);
		parent.clear.0.feed(&mut h);
		let mut root_read = None;
		for (i, map) in (root..self.surfaces.chain.len()).zip(&maps) {
			let s = self.surfaces.chain[i];
			(s.to_parent, ((s.origin, s.anchor), s.scale)).feed(&mut h);
			let region = inverse_bounds(map, &read);
			if i == 0 {
				root_read = Some(region.unwrap_or(Rect::new(-1e9, -1e9, 2e9, 2e9)));
			}
			for (b, item) in self.surfaces.items.get(i).map_or_default(Vec::as_slice) {
				if region.is_none_or(|r| r.intersects(b)) {
					h.write_u64(*item);
				}
			}
		}
		let key = h.finish();
		let frame = sh.frame;
		let opaque = [tw, th] == [rw + 2 * margin, rh + 2 * margin]
			&& opaque_backdrop(parent, filters, margin, sampled_past(&m, 1.0));
		let space = DispSpace::from_transform(&m, shape, parent.origin, Vec2::from(tex_origin));
		let reused = self
			.caches
			.backdrops
			.get_mut(&key)
			.filter(|e| e.created < frame && e.complete)
			.map(|e| {
				e.used = frame;
				(e.atlas, e.origin)
			});
		let job = if let Some((atlas, origin)) = reused {
			if let Some(a) = self.caches.backdrop_atlases.get_mut(&atlas) {
				a.used = frame;
			}
			(atlas, Some(origin))
		} else {
			// A kept result needs no new reading in the first place. On a
			// miss, postpone only the statistics, never the visible filters.
			let sense = sense.filter(|s| !sh.window_senses || s.sink.samples(s.id));
			if sense_only && sense.is_none() {
				return None;
			}
			let cell =
				[(tw + 2 * guard).div_ceil(align) * align, (th + 2 * guard).div_ceil(align) * align];
			let area = u64::from(cell[0]) * u64::from(cell[1]);
			let shares = !filters.iter().any(|f| {
				matches!(f, Filter::Displacement { .. } | Filter::Custom { .. } | Filter::Graph(_))
			}) && cell[0].max(cell[1]) <= sh.max_dim / 2;
			let sig = shares.then(|| mix(hash_of(filters), u64::from(vibrant)));
			let sense_region =
				sense.map_or([0; 4], |_| to_texels(bb.intersect(&parent.bounds)).map(|p| p as u32));
			// Something drawn since the batch began shows through this region:
			// its passes must run later than the batch's.
			if parent
				.batch
				.as_ref()
				.is_some_and(|b| self.batch_conflicts(b, parent, &read))
			{
				self.flush_backdrops(cx, sh, parent);
			}
			let draws = self.see_through_draws(parent, root, &maps);
			let glass = filters
				.iter()
				.any(|f| matches!(f, Filter::Glass(_)))
				.then(|| self.glass_shape(layer, shape, radii));
			if parent.batch.is_none() {
				parent.segs.push(Seg::Ops(Vec::new()));
				parent.batch = Some(BackdropBatch {
					seg:    parent.segs.len() - 1,
					mark:   self
						.surfaces
						.items
						.get(parent.depth)
						.map_or_default(Vec::len),
					late:   Vec::new(),
					groups: Vec::new(),
				});
			}
			let batch = parent.batch.as_mut()?;
			let at = if let Some(at) = batch
				.groups
				.iter()
				.position(|g| sig.is_some() && g.sig == sig && g.area + area <= ATLAS_BUDGET)
			{
				at
			} else {
				let atlas = self.caches.next_atlas;
				self.caches.next_atlas += 1;
				batch.groups.push(BackdropGroup {
					sig,
					filters: filters.to_vec(),
					atlas,
					keep: vibrant,
					align,
					guard,
					area: 0,
					jobs: Vec::new(),
				});
				batch.groups.len() - 1
			};
			let group = &mut batch.groups[at];
			group.area += area;
			group.jobs.push(BackdropJob {
				key,
				region: [rx0 as u32, ry0 as u32, rw, rh],
				margin,
				ext: [tw, th],
				tex_origin: Vec2::from(tex_origin),
				// The punch and composite pushed below.
				comps: {
					let at = self.bufs.comps.len();
					let pushed = if sense_only || vibrant {
						0
					} else {
						usize::from(!opaque) + usize::from(!seed)
					};
					at..at + pushed
				},
				seed: None,
				draws,
				space,
				glass,
				reach: drawn,
				sense: sense.map(Ticket::new),
				sense_region,
				vibrant: ink.take(),
			});
			// Reading the persistent frame needs it redrawn there first.
			if let Some(r) = root_read {
				self.damage.root_reads.push(r);
			}
			(group.atlas, None)
		};
		let planned = Planned { key, tex_origin: Vec2::from(tex_origin), atlas: job.0, slot: job.1 };
		if sense_only {
			return None;
		}
		if vibrant {
			// A result kept from an earlier frame: the ink's pass can run as
			// soon as the ink's raster is drawn.
			if let (Some((params, mut pass)), Some(origin)) = (ink, job.1) {
				if let Op::Filter { aux, .. } = &mut pass {
					*aux = Tex::Backdrop(job.0);
				}
				self.place_vibrant(params, origin, planned.tex_origin, margin, [rw, rh]);
				if late {
					parent.segs.push(Seg::Ops(vec![pass]));
				} else {
					self.bufs.ops.push(pass);
				}
			}
			return Some(planned);
		}
		let out = Tex::Backdrop(job.0);
		// The layer's clip (CSS `clip-path`) clips the filtered backdrop too;
		// the filter itself (lens map placement) still spans the full shape.
		let (shape, radii) = match layer.clip {
			Some(clip) => intersect_rounded((shape, radii), clip),
			None => (shape, radii.clamped(&shape)),
		};
		let (mut sr0, sr1) = radii4(&radii);
		let mut coverage = shape;
		if let Some(set) = &layer.shape {
			let index = self.push_shape(set, Vec2::splat(0.0));
			let local_clip = if let Some((r, radii)) = layer.clip {
				let radii = radii.clamped(&r);
				let (a, b) = radii4(&radii);
				self.push_data(&[r.to_array(), a, b, [
					0.0,
					row_bits(NONE),
					0.0,
					radii.drawn_exponent(),
				]])
			} else {
				NONE
			};
			coverage.w = -1.0;
			sr0 = [row_bits(index), row_bits(local_clip), 0.0, 0.0];
		} else if layer.output_clip.is_some() || !radii.is_zero() && radii.drawn_exponent() > 2.0 {
			// Output clips are sampled alongside the backdrop's shape via
			// the shape record's local-clip slot.
			coverage.w = -1.0;
			sr0 = [row_bits(self.push_rrect_shape(shape, radii)), row_bits(NONE), 0.0, 0.0];
		}
		if let Some(clip) = &layer.output_clip {
			let local_scale = scale * transform_scale(&m, &shape);
			sr0[1] = row_bits(self.composite_output_clip(
				clip,
				Vec2::ZERO,
				shape.outset(1.5 / local_scale),
				local_scale,
				sr0[1].to_bits(),
			));
		}
		let (mask_kind, mask_geo, mask_base, mask_n) =
			self.push_mask(layer.mask.as_ref(), layer.bounds.origin());
		// A result computed this frame gets its slot once its batch is packed.
		let (src, ext) = job.1.map_or((Rect::ZERO, Vec2::ZERO), |origin| {
			self.backdrop_src(job.0, origin, Vec2::from(tex_origin))
		});
		let comp = Comp {
			m,
			quad: shape.outset(1.5 / scale),
			src,
			shape: coverage,
			sr0,
			sr1,
			mask: mask_geo,
			params: [opacity, 1.0, parent.packed_clip(), mask_kind],
			extra: [ext.x, ext.y, mask_base, mask_n],
		};
		parent.pending = None;
		// The filtered backdrop replaces the parent's pixels under the shape
		// rather than lying over them: where it is translucent (a see-through
		// window's page), the unfiltered content must not show through it.
		// The punch clears what the composite leaves of them (see mode 3 in
		// `composite.wgsl`); over an opaque result it clears nothing.
		if !opaque {
			let punch = Comp { params: [opacity, 3.0, parent.packed_clip(), mask_kind], ..comp };
			self.push_comp(parent, punch, Pipe::Comp(BlendMode::DestinationOut), out);
		}
		// Seeding glass draws the result into its own raster instead.
		if !seed {
			self.push_comp(parent, comp, Pipe::Comp(BlendMode::Normal), out);
		}
		if job.1.is_none()
			&& let Some(batch) = parent.batch.as_mut()
			&& let Some(bounds) = parent.pending
		{
			batch.late.push(bounds);
		}
		let mut how = composite_params(layer, &sh.images);
		// If any filter in this backdrop chain is still compiling in phase-2
		// background warming, give the backdrop's parent item a frame-unique
		// hash so tile damage redraws this region once the shader lands.
		let pending = sh.pipes.warming()
			&& filters.iter().any(|f| {
				let state = match f {
					Filter::Glass(_) => sh.pipes.glass_state(cx.device),
					Filter::Graph(_) => sh.pipes.graph_state(cx.device),
					Filter::Custom { kind, .. } => sh.pipes.filter_state(cx.device, *kind),
					_ => return false,
				};
				state == EffectState::Pending
			});
		if pending {
			how = mix(how, frame);
		}
		self.finish_item(sh, parent, mix(key, how));
		Some(planned)
	}

	/// Plans glass `layer` (a backdrop filter, no filter, vibrant ink
	/// inside), its raster drawn at `scale` texels per local px, for its
	/// raster to start with its filtered backdrop: the backdrop's punch lands
	/// in `parent` and the result joins the parent's batch, for the raster to
	/// draw it ([`Seed`], placed by [`Self::place_seed`]) where the parent's
	/// composite would have lain under it. The raster's passes run after the
	/// batch's, so glasses that do not overlap share one. Over an opaque parent,
	/// or a translucent one at full opacity, the pixels are the same; the ink
	/// inside reads that face as its backdrop. `None` (nothing planned) when
	/// `m` rotates, skews, flips or projects, or the shape misses the parent:
	/// the layer then plans as any other.
	pub(super) fn plan_seed(
		&mut self,
		cx: &Cx<'_>,
		sh: &Shared,
		parent: &mut Surf,
		layer: &Layer,
		m: &Mat4,
		(shape, radii): (Rect, Radii),
		opacity: f32,
		scale: f32,
	) -> Option<Seed> {
		let (sx, sy, tx, ty) = upright(m)?;
		let planned =
			self.plan_backdrop(cx, sh, parent, layer, m, shape, radii, opacity, Read::Seed(scale))?;
		let tex = Tex::Backdrop(planned.atlas);
		let space = SeedSpace {
			scale: Vec2::new(sx, sy) * parent.scale,
			shift: (Vec2::new(tx, ty) - parent.origin) * parent.scale,
		};
		let (src, texel) = planned.slot.map_or((UNPLACED, Vec2::ZERO), |slot| {
			let (src, texel) = self.backdrop_src(planned.atlas, slot, planned.tex_origin);
			(space.local(src), texel)
		});
		// The layer's clip and shape clip the raster's surface already.
		let radii = radii.clamped(&shape);
		let (mut sr0, sr1) = radii4(&radii);
		let mut coverage = shape;
		if layer.shape.is_some() {
			coverage = Rect::ZERO;
			sr0 = [0.0; 4];
		} else if !radii.is_zero() && radii.drawn_exponent() > 2.0 {
			coverage.w = -1.0;
			sr0 = [row_bits(self.push_rrect_shape(shape, radii)), row_bits(NONE), 0.0, 0.0];
		}
		let (mask_kind, mask_geo, mask_base, mask_n) = self.push_mask(None, Vec2::ZERO);
		let comp = Comp {
			m: Mat4::IDENTITY,
			quad: shape.outset(1.5 / scale),
			src,
			shape: coverage,
			sr0,
			sr1,
			mask: mask_geo,
			params: [1.0, 0.0, row_bits(NONE), mask_kind],
			extra: [texel.x, texel.y, mask_base, mask_n],
		};
		let late = planned.slot.is_none().then_some(space);
		// Whether the batch's filters are compiled is known once it runs: only a
		// kept result is sure to be whole.
		Some(Seed { comp, tex, key: planned.key, complete: late.is_none(), late })
	}

	/// Has the flush of `parent`'s batch point composite `at`, the draw of
	/// `seed` in its raster, at the result it still waits for.
	pub(super) fn place_seed(parent: &mut Surf, seed: &Seed, at: usize) {
		if let Some(space) = seed.late
			&& let Some(batch) = parent.batch.as_mut()
			&& let Some(job) = batch
				.groups
				.iter_mut()
				.flat_map(|g| &mut g.jobs)
				.find(|j| j.key == seed.key)
		{
			job.seed = Some((at, space));
		}
	}

	/// Points vibrant ink's pass parameters `params` (index in
	/// `bufs.fparams`) at its backdrop: a result whose texel 0 (parent device
	/// px `tex_origin`) lies at texel `slot` of its atlas, its region `size`
	/// texels inside a `margin`.
	fn place_vibrant(
		&mut self,
		params: usize,
		slot: [u32; 2],
		tex_origin: Vec2,
		margin: u32,
		size: [u32; 2],
	) {
		if let Some(p) = self.bufs.fparams.get_mut(params) {
			let lo = [slot[0] + margin, slot[1] + margin];
			let hi = [lo[0] + size[0].max(1) - 1, lo[1] + size[1].max(1) - 1];
			p.v[2] = [slot[0] as f32 - tex_origin.x, slot[1] as f32 - tex_origin.y, 0.0, 0.0];
			p.v[3] = [lo[0] as f32, lo[1] as f32, hi[0] as f32, hi[1] as f32];
		}
	}

	/// Composite `src` rect and texel scale (`Comp::src`, `Comp::extra.xy`)
	/// sampling the backdrop result at texel `origin` of `atlas`, whose texel
	/// 0 sits at parent device px `tex_origin`.
	pub(super) fn backdrop_src(
		&self,
		atlas: u64,
		origin: [u32; 2],
		tex_origin: Vec2,
	) -> (Rect, Vec2) {
		let (ext, factor) = self
			.caches
			.backdrop_atlases
			.get(&atlas)
			.map_or(([1, 1], 1.0), |a| (a.ext, a.factor));
		let dims = self.dims_of(Tex::Backdrop(atlas));
		let (w, h) = (ext[0] as f32, ext[1] as f32);
		(
			Rect::new(tex_origin[0] - origin[0] as f32, tex_origin[1] - origin[1] as f32, w, h),
			Vec2::new(w / (factor * dims[0] as f32), h / (factor * dims[1] as f32)),
		)
	}

	/// Whether a backdrop reading `read` (the parent's logical px) must not
	/// join `batch`: something drawn since the batch began, whose pixels its
	/// source would miss, overlaps the region.
	pub(super) fn batch_conflicts(&self, batch: &BackdropBatch, parent: &Surf, read: &Rect) -> bool {
		let read = read.outset(1.0 / parent.scale);
		if parent.through {
			// A replay only lacks textures produced after the batch's passes.
			// A surface with a blend also needs the exact preceding pixels.
			if batch.late.iter().any(|b| b.intersects(&read)) {
				return true;
			}
			if !parent.blended {
				return false;
			}
		}
		self
			.surfaces
			.items
			.get(parent.depth)
			.and_then(|items| items.get(batch.mark..))
			.is_some_and(|items| items.iter().any(|(b, _)| b.intersects(&read)))
	}

	/// Runs `surf`'s pending backdrop batch: per group, the sources of every
	/// region packed into one atlas (composed in one pass for a see-through
	/// surface), one extraction pass with mirrored margins, the filter chain
	/// once over the atlas, the result kept as the group's backdrop atlas.
	/// The passes land in the batch's placeholder segment.
	pub(super) fn flush_backdrops(&mut self, cx: &Cx<'_>, sh: &Shared, surf: &mut Surf) {
		let device = cx.device;
		let Some(batch) = surf.batch.take() else {
			return;
		};
		let frame = sh.frame;
		let scale = surf.scale;
		let mut ops = Vec::new();
		for group in batch.groups {
			let BackdropGroup { filters, atlas, align, guard, keep, mut jobs, .. } = group;
			let start = ops.len();
			let cells: Vec<[u32; 2]> = jobs
				.iter()
				.map(|j| {
					[
						(j.ext[0] + 2 * guard).div_ceil(align) * align,
						(j.ext[1] + 2 * guard).div_ceil(align) * align,
					]
				})
				.collect();
			let (cell_at, ext) = pack(&cells, sh.max_dim);
			debug_assert!(ext[0] <= sh.max_dim && ext[1] <= sh.max_dim, "atlas {ext:?}");
			let slots: Vec<[u32; 2]> = cell_at
				.iter()
				.map(|c| [c[0] + guard, c[1] + guard])
				.collect();
			// A see-through surface's regions are composed into an atlas of
			// the same layout (each region where its slot's margin ends).
			let see_through = jobs.iter().any(|j| j.draws.is_some());
			let source = if see_through {
				let target = Tex::Pool(self.acquire(sh, device, ext[0], ext[1]));
				let mut compose = Vec::with_capacity(jobs.len());
				for (j, slot) in jobs.iter_mut().zip(&slots) {
					let at = [slot[0] + j.margin, slot[1] + j.margin];
					let origin = [
						surf.origin[0] + (j.region[0] as f32 - at[0] as f32) / scale,
						surf.origin[1] + (j.region[1] as f32 - at[1] as f32) / scale,
					];
					let size = [ext[0] as f32, ext[1] as f32];
					// Compose passes are single-sample (see `Canvas::encode`).
					let edge = sh.pixel_edge;
					let globals = self.push_globals(Globals {
						origin: Vec2::from(origin),
						size: Size::from(size),
						scale,
						edge,
						viewport: Vec2::ZERO,
					});
					compose.push(Slot {
						globals,
						rect: [at[0], at[1], j.region[2], j.region[3]],
						draws: j.draws.take().unwrap_or_default(),
					});
				}
				ops.push(Op::Compose { target, extent: ext, slots: compose });
				Some(target)
			} else {
				None
			};
			let src = source.unwrap_or(surf.target);
			// Where a job's region lies in `src`.
			let from = |j: &BackdropJob, slot: &[u32; 2]| {
				if see_through {
					[slot[0] + j.margin, slot[1] + j.margin]
				} else {
					[j.region[0], j.region[1]]
				}
			};
			// A sensing job's request reduces its region as the extraction
			// reads it, before any filter, into two texels of the plan's
			// sense row ([`crate::sense`]).
			let mut sense = Vec::new();
			for (j, slot) in jobs.iter_mut().zip(&slots) {
				let Some(ticket) = j.sense.take() else {
					continue;
				};
				let [x0, y0, x1, y1] = j.sense_region;
				if x1 <= x0 || y1 <= y0 {
					continue;
				}
				let [ax, ay] = from(j, slot);
				let at = [ax + x0.saturating_sub(j.region[0]), ay + y0.saturating_sub(j.region[1])];
				let texel = 2 * self.bufs.senses.len() as u32;
				self.bufs.senses.push(ticket);
				let mut p = FParams::new(fmode::SENSE);
				p.v[0] = [at[0] as f32, at[1] as f32, (x1 - x0) as f32, (y1 - y0) as f32];
				p.v[1] = [texel as f32, 0.0, 0.0, 0.0];
				let [r, g, b] = sh.sense_under;
				p.v[2] = [r, g, b, 1.0];
				sense.push((self.push_fparams(p), [texel, 0, 2, 1]));
			}
			if let Some(&(_, [last, ..])) = sense.last() {
				ops.push(Op::Extract { target: Tex::Sense, extent: [last + 2, 1], src, slots: sense });
			}
			if filters.is_empty() && !keep {
				if let Some(composed) = source {
					self.release(composed);
				}
				// Only sensed: nothing to filter or composite. The entries say
				// the backdrop under each region was sensed as it is.
				for j in &jobs {
					self.caches.backdrops.insert(j.key, BackdropEntry {
						atlas,
						origin: [0, 0],
						created: frame,
						used: frame,
						complete: true,
					});
				}
				continue;
			}
			// Vibrant ink reads its backdrop texel by texel, at full size.
			let last = filters.iter().rposition(|f| !identity_filter(f, scale));
			let (chain, blur) = match last.map(|i| (i, &filters[i])) {
				// Glass draws past what is shown only when it sees a blur after it.
				Some((i, Filter::Blur(s)))
					if !keep && !filters[..i].iter().any(|f| matches!(f, Filter::Glass(_))) =>
				{
					(&filters[..i], Some(*s * scale))
				},
				_ => (&filters[..], None),
			};
			let mut extract = Vec::with_capacity(jobs.len());
			for ((j, slot), (cell, size)) in jobs.iter().zip(&slots).zip(cell_at.iter().zip(&cells)) {
				let from = from(j, slot);
				let mut p = FParams::new(fmode::EXTRACT);
				p.v[0] = [from[0] as f32, from[1] as f32, j.region[2] as f32, j.region[3] as f32];
				p.v[1] = [j.margin as f32, slot[0] as f32, slot[1] as f32, 0.0];
				p.v[2] = [j.ext[0] as f32, j.ext[1] as f32, 0.0, 0.0];
				extract.push((self.push_fparams(p), [cell[0], cell[1], size[0], size[1]]));
			}
			ops.push(Op::Extract { target: Tex::Dummy, extent: ext, src, slots: extract });
			// A lone blur's extraction writes its downsampled atlas right away;
			// the full-size texture is only made for a chain that needs it.
			let folded = blur
				.filter(|_| chain.iter().all(|f| identity_filter(f, scale)))
				.and_then(|sigma| self.fold_downsample(sh, device, Tex::Dummy, ext, sigma, &mut ops));
			let (tmp, tmp_ext, folded) = if let Some((t, w, f)) = folded {
				(t, w, f as f32)
			} else {
				let full = Tex::Pool(self.acquire(sh, device, ext[0], ext[1]));
				retarget_last(&mut ops, Tex::Dummy, full);
				(full, ext, 1.0)
			};
			// Each job's plane mapping with its texel 0 at the atlas's.
			let at_slot = |j: &BackdropJob, slot: &[u32; 2]| DispSpace {
				tex_origin: j.space.tex_origin - Vec2::new(slot[0] as f32, slot[1] as f32),
				..j.space
			};
			let glass: Vec<GlassSlot> = jobs
				.iter()
				.zip(&slots)
				.filter_map(|(j, slot)| {
					let shape = j.glass?;
					let [x, y, w, h] = j.sampled();
					Some(GlassSlot {
						space: at_slot(j, slot),
						rect: [slot[0], slot[1], j.ext[0], j.ext[1]],
						scissor: [slot[0] + x, slot[1] + y, w, h],
						shape,
					})
				})
				.collect();
			// Only a group of one can hold a displacement (placed per layer).
			let space = at_slot(&jobs[0], &slots[0]);
			let missing_before = self.bufs.missing;
			// Within one backdrop batch, every group's passes land in `ops` in
			// planning order and execute as one atomic `Seg::Ops` block before
			// any later draw in `surf.segs` can read them. Releasing a filter
			// intermediate once its last reader is planned (while `surfaces.hold`
			// is 0) lets later passes and later groups in the same batch reuse
			// the same scratch textures instead of allocating a fresh chain per
			// backdrop group.
			let chained = self
				.apply_filters(cx, sh, scale, tmp, ext, chain, true, &space, &glass, &mut ops, true);
			let (out, out_ext, factor) = match blur {
				Some(sigma) => {
					let sigma = sigma / folded;
					let (low, low_ext, factor) =
						self.blur_reduced(sh, device, chained, tmp_ext, sigma, true, &mut ops, true);
					(low, low_ext, factor * folded)
				},
				None => (chained, ext, 1.0),
			};
			if chained != tmp && chained != out {
				self.release(chained);
			}
			if let Some(composed) = source {
				self.release(composed);
			}
			if out != tmp {
				self.release(tmp);
			}
			let complete = self.bufs.missing == missing_before;
			if !complete {
				surf.missing = true;
			}
			let retargeted = retarget_last(&mut ops, out, Tex::Backdrop(atlas));
			// Move only a first-use slot. Earlier users may be in an ancestor's
			// suspended pass stream, invisible here. Within this group a filter
			// graph can also reuse scratch without releasing it to the pool.
			let target = if retargeted
				&& let Tex::Pool(slot) = out
				&& !ops[start..].iter().any(|op| op_touches(op, out))
				&& let Some(t) = self.targets.pool[slot].take_if(|t| t.released < frame)
			{
				t
			} else {
				if retargeted {
					self.release(out);
				}
				self.take_target(sh, device, out_ext[0], out_ext[1])
			};
			self.caches.backdrop_atlases.insert(atlas, BackdropAtlas {
				target,
				ext,
				factor,
				used: frame,
			});
			if !retargeted {
				ops.push(Op::Copy { src: out, dst: Tex::Backdrop(atlas), extent: out_ext });
				self.release(out);
			}
			self.timings.backdrops += jobs.len() as u32;
			for (j, slot) in jobs.iter().zip(&slots) {
				self.caches.backdrops.insert(j.key, BackdropEntry {
					atlas,
					origin: *slot,
					created: frame,
					used: frame,
					complete,
				});
				let (src, texel) = self.backdrop_src(atlas, *slot, j.tex_origin);
				let seed = j.seed.map(|(at, space)| (at, space.local(src)));
				for (at, src) in j.comps.clone().map(|at| (at, src)).chain(seed) {
					let c = &mut self.bufs.comps[at];
					c.src = src;
					c.extra[0] = texel.x;
					c.extra[1] = texel.y;
				}
			}
			// Vibrant ink's passes read the results right away.
			for (j, slot) in jobs.iter_mut().zip(&slots) {
				if let Some((params, mut pass)) = j.vibrant.take() {
					if let Op::Filter { aux, .. } = &mut pass {
						*aux = Tex::Backdrop(atlas);
					}
					let size = [j.region[2], j.region[3]];
					self.place_vibrant(params, *slot, j.tex_origin, j.margin, size);
					ops.push(pass);
				}
			}
		}
		if let Some(Seg::Ops(placeholder)) = surf.segs.get_mut(batch.seg) {
			*placeholder = ops;
		}
	}

	/// Only a pending effect needs another frame. An effect the GPU refused
	/// is left out without invalidating the cached raster.
	pub(super) fn skip_effect(&mut self, state: EffectState) -> bool {
		let pending = state == EffectState::Pending;
		if pending {
			self.bufs.missing += 1;
			#[cfg(native)]
			{
				self.bufs.skipped_pipelines = true;
			}
		}
		pending
	}

	/// Applies `filters` in order to `input` (extent `ext`), appending passes
	/// to `ops`. Glass draws the regions of `glass` (a backdrop atlas's; none
	/// for a layer's own filters, where it changes nothing). With `release`,
	/// intermediate targets return to the pool as soon as their last reader
	/// is planned (only valid when `ops` runs in planning order, i.e. goes
	/// straight to the global list).
	pub(super) fn apply_filters(
		&mut self,
		cx: &Cx<'_>,
		sh: &Shared,
		scale: f32,
		input: Tex,
		ext: [u32; 2],
		filters: &[Filter],
		clamp: bool,
		space: &DispSpace,
		glass: &[GlassSlot],
		ops: &mut Vec<Op>,
		release: bool,
	) -> Tex {
		let device = cx.device;
		let mut cur = input;
		for (idx, f) in filters.iter().enumerate() {
			// Identity steps cost a pass and change nothing.
			if identity_filter(f, scale) {
				continue;
			}
			let next = match f {
				Filter::Graph(graph) => {
					let state = sh.pipes.graph_state(device);
					if state != EffectState::Ready {
						self.skip_effect(state);
						continue;
					}
					self.plan_filter_graph(cx, sh, graph, cur, ext, space, scale, ops, release)
				},
				Filter::ColorMatrix(rows) => self.color_matrix(sh, device, cur, ext, *rows, ops),
				Filter::LuminanceToAlpha => {
					let mut p = FParams::new(fmode::LUMINANCE_TO_ALPHA);
					let [r, g, b] = matrix::SRGB_LUMINANCE;
					p.v[0] = [r, g, b, 0.0];
					self.filter_op(sh, device, ext, p, cur, Tex::Dummy, ops)
				},
				Filter::Blur(s) => self.blur(sh, device, cur, ext, *s * scale, clamp, ops, release),
				Filter::Glass(g) => {
					if glass.is_empty() {
						continue;
					}
					match sh.pipes.glass_state(device) {
						EffectState::Disabled => continue,
						EffectState::Pending => {
							self.skip_effect(EffectState::Pending);
							self.blur(sh, device, cur, ext, g.sigma() * scale, true, ops, release)
						},
						EffectState::Ready => {
							let tight = filters[idx + 1..]
								.iter()
								.all(|rf| identity_filter(rf, scale));
							self.glass(sh, device, cur, ext, g, glass, scale, ops, release, tight)
						},
					}
				},
				Filter::Saturate(s) => {
					self.color_matrix(sh, device, cur, ext, matrix::saturate(*s), ops)
				},
				Filter::Brightness(b) => {
					self.color_matrix(sh, device, cur, ext, matrix::brightness(*b), ops)
				},
				Filter::Opacity(o) => {
					self.color_matrix(sh, device, cur, ext, matrix::opacity(o.clamp(0.0, 1.0)), ops)
				},
				Filter::DropShadow { offset, sigma, color } => {
					self.drop_shadow(sh, device, cur, ext, *offset, *sigma, *color, scale, ops, release)
				},
				Filter::Displacement { map, scale: s, pre_blur } => {
					if !sh.images.contains_key(&map.0) {
						continue;
					}
					let src = self.blur(sh, device, cur, ext, *pre_blur * scale, clamp, ops, release);
					let out = Tex::Pool(self.acquire(sh, device, ext[0], ext[1]));
					let mut p = FParams::new(fmode::DISPLACE);
					p.v[0] = space.inv.to_cols_array();
					p.v[1] = [space.t.x, space.t.y, 0.0, 0.0];
					p.v[2] = space.fwd.to_cols_array();
					p.v[3] = space.map.to_array();
					p.v[4] = [s[0], s[1], s[2], 0.0];
					p.v[5] = [space.tex_origin[0], space.tex_origin[1], scale, 0.0];
					p.v[6] = [space.origin[0], space.origin[1], 0.0, 0.0];
					let params = self.push_fparams(p);
					ops.push(Op::Filter {
						target: out,
						extent: ext,
						params,
						src,
						aux: Tex::Image(map.0),
						kind: None,
					});
					if release && src != cur {
						self.release(src);
					}
					out
				},
				Filter::Custom { kind, params, aux, shape } => {
					let state = sh.pipes.filter_state(device, *kind);
					if state != EffectState::Ready {
						self.skip_effect(state);
						continue;
					}
					let (aux, a8) = match aux {
						Some(image) => match sh.images.get(&image.0) {
							Some(entry) => (Tex::Image(image.0), entry.a8),
							None => continue,
						},
						None => (cur, false),
					};
					let row = shape
						.as_ref()
						.map_or(NONE, |s| self.push_shape(s, Vec2::splat(0.0)));
					let pass = CustomPass {
						kind: *kind,
						params,
						row,
						flags: u32::from(clamp && kind.spatial().is_some_and(|s| s.clamp))
							| (u32::from(a8) << 1),
						space: kind.spatial().map(|_| (space, cur == input)),
					};
					self.custom_filter(sh, device, &pass, scale, cur, aux, ext, ops, release)
				},
			};
			if release && next != cur && cur != input {
				self.release(cur);
			}
			cur = next;
		}
		cur
	}

	/// Halves `src` (extent `ext`) with 2x2 box filtering until reduced by
	/// `target` (a power of two, see [`minify_factor`]). Returns the texture
	/// and its used extent. With `release`, inputs return to the pool once read
	/// (only when `ops` runs in planning order).
	pub(super) fn minify(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		target: f32,
		ops: &mut Vec<Op>,
		release: bool,
	) -> (Tex, [u32; 2]) {
		let mut cur = src;
		let mut cw = ext;
		for _ in 0..target.log2().round().max(0.0) as u32 {
			let nw = [cw[0].div_ceil(2), cw[1].div_ceil(2)];
			let mut p = FParams::new(fmode::RESAMPLE);
			p.v[0] = [2.0, 2.0, 0.0, 0.0];
			p.v[1] = [cw[0] as f32, cw[1] as f32, 0.0, 0.0];
			let t = self.filter_op(sh, device, nw, p, cur, Tex::Dummy, ops);
			if release {
				self.release(cur);
			}
			cur = t;
			cw = nw;
		}
		(cur, cw)
	}

	pub(super) fn filter_op(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		ext: [u32; 2],
		p: FParams,
		src: Tex,
		aux: Tex,
		ops: &mut Vec<Op>,
	) -> Tex {
		let target = Tex::Pool(self.acquire(sh, device, ext[0], ext[1]));
		let params = self.push_fparams(p);
		ops.push(Op::Filter { target, extent: ext, params, src, aux, kind: None });
		target
	}

	/// The passes of `custom` over `src` (extent `ext`, `scale` device px
	/// per logical px), each reading the one before and `aux`. With
	/// `release`, intermediate results return to the pool once read (only
	/// when `ops` runs in planning order).
	pub(super) fn custom_filter(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		custom: &CustomPass<'_>,
		scale: f32,
		src: Tex,
		aux: Tex,
		ext: [u32; 2],
		ops: &mut Vec<Op>,
		release: bool,
	) -> Tex {
		let kind = custom.kind;
		let mut p = FParams::new(fmode::CUSTOM);
		p.flags = custom.flags;
		p.row = custom.row;
		let mut src_at = Vec2::ZERO;
		if let Some((space, in_place)) = custom.space {
			space.write(&mut p, scale, ext);
			for (at, param) in [4, 7]
				.into_iter()
				.zip(custom.params.iter().take(MAX_SPATIAL_PARAMS))
			{
				p.v[at] = *param;
			}
			if in_place {
				src_at = space.src_at;
			}
		} else {
			for (v, param) in
				p.v.iter_mut()
					.zip(custom.params.iter().take(MAX_FILTER_PARAMS))
			{
				*v = *param;
			}
		}
		p.v[MAX_FILTER_PARAMS] = [ext[0] as f32, ext[1] as f32, scale, f32::from(kind.passes())];
		let mut cur = src;
		for pass in 0..kind.passes() {
			p.n = i32::from(pass);
			// Only the first pass reads the input, in place from `src_at` on.
			if custom.space.is_some() {
				let at = if pass == 0 { src_at } else { Vec2::ZERO };
				p.v[1][2] = at[0];
				p.v[1][3] = at[1];
			}
			let target = Tex::Pool(self.acquire(sh, device, ext[0], ext[1]));
			let params = self.push_fparams(p);
			ops.push(Op::Filter { target, extent: ext, params, src: cur, aux, kind: Some(kind) });
			if release && cur != src {
				self.release(cur);
			}
			cur = target;
		}
		cur
	}

	/// Applies color matrix `rows` (four rows of RGBA weights and a bias, on
	/// unpremultiplied values) to `src`: folded into the pass that produced
	/// `src` when it can take one, else a pass of its own.
	pub(super) fn color_matrix(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		rows: [[f32; 5]; 4],
		ops: &mut Vec<Op>,
	) -> Tex {
		// Fold into the pass that produced `src` when it can take a matrix.
		let folded = match ops.last() {
			Some(Op::Filter { target, params, .. }) if *target == src => {
				self.fold_matrix(std::iter::once(*params), rows)
			},
			Some(Op::Extract { target, slots, .. }) if *target == src => {
				self.fold_matrix(slots.iter().map(|s| s.0), rows)
			},
			_ => false,
		};
		if folded {
			return src;
		}
		let mut p = FParams::new(fmode::MATRIX);
		for (c, col) in p.v.iter_mut().take(5).enumerate() {
			*col = [rows[0][c], rows[1][c], rows[2][c], rows[3][c]];
		}
		self.filter_op(sh, device, ext, p, src, Tex::Dummy, ops)
	}

	/// Folds a matrix into its producer (all slots or none). A biased
	/// matrix needs a full-target pass: extraction leaves guard bands
	/// untouched. Wide kernels may occupy the matrix's rows (`v8..v12`).
	pub(super) fn fold_matrix(
		&mut self,
		params: impl Iterator<Item = u32> + Clone,
		rows: [[f32; 5]; 4],
	) -> bool {
		let slot = |p: u32| p as usize / SLOT as usize;
		let biased = rows.iter().any(|row| row[4] != 0.0);
		let foldable = params.clone().all(|p| {
			self.bufs.fparams.get(slot(p)).is_some_and(|p| {
				p.flags & 2 == 0
					&& match p.mode {
						fmode::RESAMPLE | fmode::SHADOW | fmode::DISPLACE => true,
						fmode::BLUR => p.n < 28,
						fmode::EXTRACT => !biased,
						_ => false,
					}
			})
		});
		if !foldable {
			return false;
		}
		for p in params {
			if let Some(p) = self.bufs.fparams.get_mut(slot(p)) {
				p.flags |= 2;
				for (c, col) in p.v[8..13].iter_mut().enumerate() {
					*col = [rows[0][c], rows[1][c], rows[2][c], rows[3][c]];
				}
			}
		}
		true
	}

	/// Skia-style Gaussian: halve resolution until sigma <= 4, separable
	/// blur, bilinear upsample. `sigma` is in device px.
	pub(super) fn blur(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		sigma: f32,
		clamp: bool,
		ops: &mut Vec<Op>,
		release: bool,
	) -> Tex {
		let (low, cw, factor) = self.blur_reduced(sh, device, src, ext, sigma, clamp, ops, release);
		if factor <= 1.0 {
			return low;
		}
		let mut p = FParams::new(fmode::RESAMPLE);
		p.flags = u32::from(clamp);
		p.v[0] = [1.0 / factor, 1.0 / factor, 0.0, 0.0];
		p.v[1] = [cw[0] as f32, cw[1] as f32, 0.0, 0.0];
		let up = self.filter_op(sh, device, ext, p, low, Tex::Dummy, ops);
		if release {
			self.release(low);
		}
		up
	}

	/// [`Self::blur`] of `src` without its upsample: the result, its extent
	/// and the factor it is downsampled by; `src` itself when `sigma` blurs
	/// nothing.
	pub(super) fn blur_reduced(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		sigma: f32,
		clamp: bool,
		ops: &mut Vec<Op>,
		release: bool,
	) -> (Tex, [u32; 2], f32) {
		if sigma.is_nan() || sigma < 0.2 {
			return (src, ext, 1.0);
		}
		let (from, from_ext, folded) = match self.fold_downsample(sh, device, src, ext, sigma, ops) {
			Some((t, w, f)) => (t, w, f as f32),
			None => (src, ext, 1.0),
		};
		let (low, cw, factor) =
			self.blur_low(sh, device, from, from_ext, sigma / folded, clamp, ops, release);
		if release && from != src {
			self.release(from);
		}
		(low, cw, factor * folded)
	}

	/// [`Self::blur_reduced`] without folding
	/// its halvings into the extraction that wrote `src` (so `src` stays
	/// whole for other readers): halve resolution until sigma <= 4, then
	/// the separable blur. Returns the result, its extent and the factor
	/// it is downsampled by; `src` itself when `sigma` blurs nothing. With
	/// `release`, intermediates return to the pool (never `src`).
	pub(super) fn blur_low(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		sigma: f32,
		clamp: bool,
		ops: &mut Vec<Op>,
		release: bool,
	) -> (Tex, [u32; 2], f32) {
		if sigma.is_nan() || sigma < 0.2 {
			return (src, ext, 1.0);
		}
		let flags = u32::from(clamp);
		let mut cur = src;
		let mut cw = ext;
		let mut s = sigma;
		let mut factor = 1.0_f32;
		while s > 4.0 && cw[0] > 4 && cw[1] > 4 {
			let nw = [cw[0].div_ceil(2), cw[1].div_ceil(2)];
			let mut p = FParams::new(fmode::RESAMPLE);
			p.flags = flags;
			p.v[0] = [2.0, 2.0, 0.0, 0.0];
			p.v[1] = [cw[0] as f32, cw[1] as f32, 0.0, 0.0];
			let t = self.filter_op(sh, device, nw, p, cur, Tex::Dummy, ops);
			if release && cur != src {
				self.release(cur);
			}
			cur = t;
			cw = nw;
			s *= 0.5;
			factor *= 2.0;
		}
		let r = ((3.0 * s).ceil() as usize).clamp(1, MAX_TAPS as usize);
		let mut weights = [0.0_f32; MAX_TAPS as usize + 1];
		let mut sum = 0.0;
		for (i, w) in weights.iter_mut().enumerate().take(r + 1) {
			let x = i as f32;
			*w = (-(x * x) / (2.0 * s * s)).exp();
			sum += if i == 0 { *w } else { 2.0 * *w };
		}
		// Precompute each bilinear address once for both axes. With an odd
		// radius, split the center weight between the two innermost taps.
		let mut p = FParams::new(fmode::BLUR);
		p.n = r as i32;
		p.flags = flags;
		p.v[0] = [1.0, 0.0, cw[0] as f32, cw[1] as f32];
		for i in (0..=r).rev().step_by(2) {
			let inner = match i {
				0 => 0.0,
				1 => weights[0] * 0.5,
				_ => weights[i - 1],
			};
			let w = inner + weights[i];
			let row = &mut p.v[1 + i / 4];
			let k = i & 2;
			row[k] = i as f32 - inner / w;
			row[k + 1] = w / sum;
		}
		let t1 = self.filter_op(sh, device, cw, p, cur, Tex::Dummy, ops);
		if release && cur != src {
			self.release(cur);
		}
		// A 3×3 kernel fits in four bilinear reads in a single pass.
		if r == 1 {
			return (t1, cw, factor);
		}
		p.v[0].swap(0, 1);
		let t2 = self.filter_op(sh, device, cw, p, t1, Tex::Dummy, ops);
		if release {
			self.release(t1);
		}
		(t2, cw, factor)
	}

	/// Moves [`Self::blur`]'s halvings of `src` (extent `ext`, for `sigma`)
	/// into the extraction pass that writes it, when that pass is the last
	/// planned op: the extraction then writes the downsampled atlas (each
	/// texel the mean of its block, which the halvings compute level by
	/// level; slots and the atlas extent are multiples of the block, see
	/// [`slot_spacing`]). Returns the new texture, its extent and the factor.
	pub(super) fn fold_downsample(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		sigma: f32,
		ops: &mut [Op],
	) -> Option<(Tex, [u32; 2], u32)> {
		let Some(Op::Extract { target, extent, slots, .. }) = ops.last() else {
			return None;
		};
		if *target != src || *extent != ext {
			return None;
		}
		let (mut s, mut cw, mut f) = (sigma, ext, 1_u32);
		while s > 4.0 && cw[0] > 4 && cw[1] > 4 {
			cw = [cw[0].div_ceil(2), cw[1].div_ceil(2)];
			s *= 0.5;
			f *= 2;
		}
		let slot = |p: u32| p as usize / SLOT as usize;
		let exact = ext[0].is_multiple_of(f)
			&& ext[1].is_multiple_of(f)
			&& slots.iter().all(|&(p, r)| {
				r.iter().all(|v| v.is_multiple_of(f))
					&& self
						.bufs
						.fparams
						.get(slot(p))
						.is_some_and(|p| p.v[1][3] <= 1.0)
			});
		if f == 1 || !exact {
			return None;
		}
		let out = Tex::Pool(self.acquire(sh, device, cw[0], cw[1]));
		let Some(Op::Extract { target, extent, slots, .. }) = ops.last_mut() else {
			return None;
		};
		*target = out;
		*extent = cw;
		for (p, r) in slots.iter_mut() {
			*r = r.map(|v| v / f);
			if let Some(p) = self.bufs.fparams.get_mut(slot(*p)) {
				p.v[1][3] = f as f32;
			}
		}
		self.release(src);
		Some((out, cw, f))
	}

	/// CSS `drop-shadow()`: blurred, tinted, offset alpha under the source.
	pub(super) fn drop_shadow(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		src: Tex,
		ext: [u32; 2],
		offset: Vec2,
		sigma: f32,
		color: Rgba,
		scale: f32,
		ops: &mut Vec<Op>,
		release: bool,
	) -> Tex {
		// Tint is linear in coverage: blur the source alpha and tint once,
		// when compositing. Keep `src` alive for the foreground.
		let (blurred, size, factor) =
			self.blur_low(sh, device, src, ext, sigma * scale, false, ops, release);
		let offset = offset * scale;
		let tint = color.clamp().premultiply().0;
		// At an integral offset the last Gaussian pass can render directly
		// under the foreground. Leave v6/v7 free for the offset and tint.
		if blurred != src
			&& factor == 1.0
			&& offset.x.fract() == 0.0
			&& offset.y.fract() == 0.0
			&& let Some(Op::Filter { params, aux, .. }) = ops.last_mut()
			&& let Some(p) = self.bufs.fparams.get_mut(*params as usize / SLOT as usize)
			&& p.n < 20
		{
			*aux = src;
			p.flags |= 4;
			p.v[6] = [offset.x, offset.y, 0.0, 0.0];
			p.v[7] = tint;
			return blurred;
		}
		// Fractional offsets need interpolation after the blur. Sample
		// directly from the coarse raster instead of upsampling it first.
		let mut p = FParams::new(fmode::SHADOW);
		p.v[0] = [offset.x, offset.y, factor.recip(), 0.0];
		p.v[1] = tint;
		p.v[2] = [size[0] as f32, size[1] as f32, 0.0, 0.0];
		let out = self.filter_op(sh, device, ext, p, src, blurred, ops);
		if release && blurred != src {
			self.release(blurred);
		}
		out
	}
}
