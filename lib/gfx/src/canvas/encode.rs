//! Uploading the plan's streams and encoding its passes.

use stencil_color::PremulRgba;

use super::*;
use crate::{Vec2, sense::SenseTarget};

impl Canvas {
	/// Puts this plan's instances, data and uniforms where its passes read
	/// them: written straight into the canvas's streams (grown as needed),
	/// which the passes recorded next bind. Every recorder that bound them
	/// for an earlier plan was submitted by now. Returns whether every
	/// stream was written; a failed upload must not be encoded.
	pub(crate) fn upload(&mut self, sh: &Shared) -> bool {
		self.upload_plan(sh, false)
	}

	/// Uploads a fragment's plan only when it encodes work. A replay can
	/// keep the existing streams, or replace only the stream with patched
	/// composites. `None` means upload failed; otherwise the result says
	/// whether to open a recorder (a window shift needs one even without
	/// streams).
	pub(super) fn upload_fragment(&mut self, sh: &Shared, replayed: bool) -> Option<bool> {
		let unchanged = replayed && !self.replay.patched;
		if self.encodes_nothing() {
			// A later replay must not reuse bytes from before this plan.
			self.stream.held &= unchanged;
			return Some(self.frame.shift.is_some());
		}
		let held = replayed && self.stream.held;
		if held
			&& unchanged
			&& let Some(d) = &mut self.stream.frame_data
		{
			d.follow_atlas(&self.device, sh);
			self.stream.uploaded = sh.frame;
			return Some(true);
		}
		let comps_only = held && self.stream.frame_data.is_some();
		self.upload_plan(sh, comps_only).then_some(true)
	}

	/// Writes the needed streams and assigns the plan's sense target.
	fn upload_plan(&mut self, sh: &Shared, comps_only: bool) -> bool {
		self.stage(sh, comps_only);
		self.stream.uploaded = sh.frame;
		// Two texels per sense request, read back once the plan's passes ran.
		let senses = u32::try_from(self.bufs.senses.len()).unwrap_or(u32::MAX / 2);
		self.targets.sense = (senses > 0).then(|| self.sense_row(sh, 2 * senses));
		self.stream.held
	}

	fn sense_row(&mut self, sh: &Shared, width: u32) -> SenseTarget {
		let mut vacant = None;
		for slot in &mut self.stream.sense_rows {
			if let Some(row) = slot {
				// The batch holds the row until its asynchronous read is done.
				if SenseTarget::get_mut(row).is_none() {
					continue;
				}
				if row.w >= width {
					return SenseTarget::clone(row);
				}
			}
			vacant = Some(slot);
		}
		let row = SenseTarget::new(create_sense_target(&self.device, &sh.dummy, width));
		// A stalled reader must not grow the cache; let this row go after
		// readback if all cached rows are still in flight.
		if let Some(slot) = vacant
			&& !row.texture.is_void()
		{
			*slot = Some(SenseTarget::clone(&row));
		}
		row
	}

	/// The sense row this plan's passes write and its requests
	/// ([`crate::sense`]), for the reader once they are submitted. Call
	/// after [`Self::encode`]; `None` when the plan senses nothing or was not
	/// uploaded (its requests then deliver nothing when the next plan
	/// starts).
	pub(crate) fn take_senses(&mut self) -> Option<crate::sense::SenseBatch> {
		let target = self.targets.sense.take()?;
		let tickets = std::mem::take(&mut self.bufs.senses);
		Some(crate::sense::SenseBatch { target, tickets })
	}

	/// Invalidates retained pixels and rasters predicted by an unencoded plan.
	pub(crate) fn abandon_plan(&mut self, frame: u64) {
		self.bufs.senses.clear();
		self.targets.sense = None;
		self.stream.held = false;
		self
			.stream
			.frame_data
			.take_if(|data| data.buf.raws.iter().any(gpu::Stream::is_void));
		self.drop_rasters(frame);
		self.drop_shadows();
	}

	/// Whether [`Self::encode`] records nothing for this plan: no node or
	/// noise render and only passes that change no pixel
	/// ([`Self::idle_pass`]). Such a plan reads none of its frame data, so
	/// it needs no upload.
	pub(crate) fn encodes_nothing(&self) -> bool {
		#[cfg(feature = "custom-gpu")]
		if !self.bufs.node_passes.is_empty() {
			return false;
		}
		self.bufs.turbulence_passes.is_empty()
			&& self.bufs.ops.iter().all(|op| match op {
				Op::Pass { target, clear, draws, .. } => {
					self.idle_pass(*target, clear.is_some(), draws)
				},
				Op::Blend { target, rect, .. } => self.blend_rects(*target, *rect).next().is_none(),
				_ => false,
			})
	}

	/// Whether this plan draws nothing: none of its passes has a draw, and
	/// no other operation feeds one. Its frame then shows its clear color
	/// and nothing else (whatever an earlier plan drew there is damage,
	/// which this one clears), so compositing a transparent one, or copying
	/// one over that color, changes no pixel. A partial plan that kept
	/// leaves undrawn ([`crate::plan::Leaves`]) still shows them.
	pub(crate) fn blank(&self) -> bool {
		!self.leaves.keeps()
			&& self
				.bufs
				.ops
				.iter()
				.all(|op| matches!(op, Op::Pass { draws, .. } if draws.is_empty()))
	}

	/// Whether [`Self::encode`] skips a planned pass into `target`: the
	/// target is not live, the persistent frame has no damage, or the pass
	/// has nothing to clear and nothing to draw.
	pub(super) fn idle_pass(&self, target: Tex, clear: bool, draws: &[Draw]) -> bool {
		!self.is_render_target(target)
			|| self.partial(target).is_some_and(<[_]>::is_empty)
			|| (!clear && draws.is_empty())
	}

	/// The part of the blend's read/write region being redrawn this frame.
	pub(super) fn blend_rects(
		&self,
		target: Tex,
		rect: [u32; 4],
	) -> impl Iterator<Item = [u32; 4]> + '_ {
		let partial = self.partial(target);
		let [x, y, w, h] = rect;
		partial
			.into_iter()
			.flatten()
			.filter_map(move |&[rx, ry, rw, rh]| {
				let lo = [rx.max(x), ry.max(y)];
				let hi = [(rx + rw).min(x + w), (ry + rh).min(y + h)];
				(hi[0] > lo[0] && hi[1] > lo[1]).then(|| [lo[0], lo[1], hi[0] - lo[0], hi[1] - lo[1]])
			})
			.chain(partial.is_none().then_some(rect))
	}

	/// Writes the plan's streams. A composite-only replay keeps capacities
	/// and offsets unchanged, so any stream without composites stays bound.
	fn stage(&mut self, sh: &Shared, comps_only: bool) {
		let _span = tracing::trace_span!("upload", prims = self.bufs.prims.len()).entered();
		self.stream.held = false;
		if self.bufs.prims.is_empty() {
			self.bufs.prims.push(Prim::default());
		}
		if self.bufs.comps.is_empty() {
			self.bufs.comps.push(Comp::default());
		}
		if self.bufs.data.is_empty() {
			self.bufs.data.push([0.0; 4]);
		}
		if self.bufs.globals.is_empty() {
			self.bufs.globals.push(Globals::default());
		}
		if self.bufs.fparams.is_empty() {
			self.bufs.fparams.push(FParams::new(fmode::COPY));
		}
		let sizes = [
			self.bufs.globals.len() as u64 * SLOT,
			size_of_val(self.bufs.fparams.as_slice()) as u64,
			size_of_val(self.bufs.comps.as_slice()) as u64,
			size_of_val(self.bufs.data.as_slice()) as u64,
			size_of_val(self.bufs.prims.as_slice()) as u64,
		];
		if !self
			.stream
			.frame_data
			.as_ref()
			.is_some_and(|d| d.buf.holds(sizes))
		{
			let caps = self
				.stream
				.frame_data
				.as_ref()
				.map_or(FIRST_CAPS, |d| d.buf.caps);
			let to = FrameBuf::grown(caps, sizes);
			if self.stream.frame_data.is_some() {
				tracing::debug!(from = ?caps, ?to, "growing the frame streams");
			}
			self.stream.frame_data = Some(FrameData::new(&self.device, sh, to));
		}
		let Some(d) = &mut self.stream.frame_data else {
			return;
		};
		d.follow_atlas(&self.device, sh);
		let fparams: &[u8] = bytemuck::cast_slice(&self.bufs.fparams);
		let comps: &[u8] = bytemuck::cast_slice(&self.bufs.comps);
		let data: &[u8] = bytemuck::cast_slice(&self.bufs.data);
		let prims: &[u8] = bytemuck::cast_slice(&self.bufs.prims);
		let globals = &self.bufs.globals;
		// Each pass's globals open a dynamic-offset slot; the rest of the slot
		// is never bound.
		let write = |view: &mut [u8], region: Region, o: usize| match region {
			Region::Globals => {
				for (i, g) in globals.iter().enumerate() {
					let o = o + i * SLOT as usize;
					view[o..o + size_of::<Globals>()].copy_from_slice(bytemuck::bytes_of(g));
				}
			},
			Region::FParams | Region::Comps | Region::Data | Region::Prims => {
				let bytes = match region {
					Region::FParams => fparams,
					Region::Comps => comps,
					Region::Data => data,
					_ => prims,
				};
				view[o..o + bytes.len()].copy_from_slice(bytes);
			},
		};
		let buf = &mut d.buf;
		if buf.split {
			let regions = if comps_only {
				&[Region::Comps][..]
			} else {
				&Region::ALL
			};
			self.stream.held = regions.iter().copied().all(|region| {
				buf.raws[region as usize].write(sizes[region as usize], |view| write(view, region, 0))
			});
			return;
		}
		// Up to the end of each stream's last region: the unused tails of the
		// regions before it ride along and are never read.
		let offsets = Region::ALL.map(|region| buf.offset(region));
		let streams = [&Region::UNIFORMS[..], &Region::ARRAYS[..]];
		for &regions in &streams[usize::from(comps_only)..] {
			let Some(&last) = regions.last() else {
				continue;
			};
			let len = offsets[last as usize] + sizes[last as usize];
			let stream = buf.stream(last);
			if !buf.raws[stream].write(len, |view| {
				for &region in regions {
					write(view, region, offsets[region as usize] as usize);
				}
			}) {
				return;
			}
		}
		self.stream.held = true;
	}

	/// Lets go of frame streams and the atlas textures they bind after
	/// [`STREAM_IDLE_FRAMES`] or under memory pressure. The next upload
	/// makes them again; the retained pixels stay valid.
	pub(crate) fn shrink_frame_data(&mut self) {
		self.stream.frame_data = None;
		self.stream.held = false;
	}

	/// The filter bindings of the frame streams: none before the first
	/// upload, when nothing was planned to read them.
	pub(crate) fn filter_bind(&self) -> Option<&gpu::Bindings> {
		self.stream.frame_data.as_ref().map(|d| &d.filter)
	}

	/// Records every planned operation. Passes into the persistent frame are
	/// limited to this plan's damage (scissored, with a clear of the damaged
	/// rects instead of the whole target, and told to the GPU as the pass's
	/// area, so a tile-based one loads and stores only the tiles under it).
	/// Returns the render passes begun and the draws issued. Draws whose
	/// bounds miss a damage rect are not issued for it.
	///
	/// Under MSAA ([`Self::plan_msaa`]) a drawing pass draws into its
	/// target's multisampled shadow (first filled from the target when it
	/// loads pixels the shadow lacks) and resolves into the target.
	pub(crate) fn encode(&self, env: Env<'_>, commands: &mut gpu::Commands) -> Recorded {
		let mut draws_issued = 0;
		let (mut filter_passes, mut backdrop_passes) = (0, 0);
		let mut passes = self.encode_shift(env, commands);
		#[cfg(feature = "custom-gpu")]
		{
			filter_passes += self.encode_nodes(env.sh, &self.device, commands);
		}
		filter_passes += self.encode_turbulence(env.sh, commands);
		let base = &env.sh.pipes.base;
		let dummy = &env.sh.dummy;
		let ops = if self.frame.drawable.is_some() {
			// This plan's last pass needs the drawable; everything else can
			// be recorded before acquisition and submitted even on a skip.
			self
				.bufs
				.ops
				.split_last()
				.map_or(&[][..], |(_, prefix)| prefix)
		} else {
			&self.bufs.ops
		};
		// What the passes that change a pixel read: such a plan was uploaded.
		let frame = self.stream.frame_data.as_ref();
		// The sense row is cleared by its first draws and kept by the later.
		let mut sensed = false;
		for (i, op) in ops.iter().enumerate() {
			let frame = match op {
				Op::Pass { target, clear, draws, .. }
					if self.idle_pass(*target, clear.is_some(), draws) =>
				{
					// The pass would change no pixel (`plan_msaa` gave it no
					// shadow).
					continue;
				},
				Op::Blend { target, rect, .. } if self.blend_rects(*target, *rect).next().is_none() => {
					continue;
				},
				Op::Copy { .. } => None,
				_ => {
					let Some(frame) = frame else {
						debug_assert!(false, "a plan that draws was uploaded");
						continue;
					};
					Some(frame)
				},
			};
			match (op, frame) {
				(Op::Pass { target, extent, globals, clear, draws }, Some(frame)) => {
					debug_assert!(
						self.is_render_target(*target),
						"planned pass renders into unresolved target {target:?}"
					);
					let partial = self.partial(*target);
					let whole = self.whole(*target, *extent);
					let load = match (whole, clear) {
						(true, Some(c)) => Load::Clear(*c),
						_ => Load::Load,
					};
					let msaa = self.targets.msaa_ops.get(i).copied().flatten();
					let raster = if msaa.is_some() {
						env.sh.pipes.passes()
					} else {
						base
					};
					let (color, resolve) = match msaa {
						Some(m) => {
							let shadow = &self.targets.shadows[m.shadow].texture;
							if m.unresolve {
								self.unresolve(env, commands, raster, shadow, *target);
								passes += 1;
							}
							(shadow, Some(self.texture_of(env, *target)))
						},
						None => (self.texture_of(env, *target), None),
					};
					let rects = partial.unwrap_or(&[]);
					let mut pass = commands.pass(&PassDesc {
						resolve,
						// All a partial redraw touches, or all a pass that keeps
						// the target's pixels draws.
						area: match (whole, load) {
							(false, _) => bounds(rects),
							(true, Load::Load) => self.drawn_area(draws, *globals, *extent),
							(true, _) => None,
						},
						..PassDesc::new("stencil pass", color, load)
					});
					passes += 1;
					let partial_clear = clear.is_some() && !whole && !rects.is_empty();
					if draws.is_empty() && !partial_clear {
						continue;
					}
					pass.viewport(Rect::new(0.0, 0.0, extent[0] as f32, extent[1] as f32));
					let mut bound = Bound::default();
					if partial_clear {
						pass.pipeline(&raster.filter);
						pass.bind(0, &frame.filter, &[self.bufs.clear_params]);
						pass.bind(1, &dummy.bind, &[]);
						pass.bind(2, &dummy.bind, &[]);
						for r in rects {
							pass.scissor(*r);
							pass.draw(0..3, 0..1);
						}
						bound.scissor = rects.last().copied();
						bound.tex = Some(Tex::Dummy);
					}
					if draws.is_empty() {
						continue;
					}
					let full = [[0, 0, extent[0], extent[1]]];
					let rects = if partial.is_some() { rects } else { &full[..] };
					pass.bind(0, &frame.main, &[*globals]);
					for r in rects {
						self.draw_list(
							env,
							raster,
							&mut pass,
							&mut bound,
							draws,
							*globals,
							*r,
							&mut draws_issued,
						);
					}
				},
				(
					Op::Blend { target, extent, globals, scratch, rect, source, mode, comp },
					Some(frame),
				) => {
					let resolved = self.texture_of(env, *target);
					for r in self.blend_rects(*target, *rect) {
						commands.copy(&TextureCopy {
							src:       resolved,
							src_at:    [r[0], r[1]],
							dst:       self.texture_of(env, *scratch),
							dst_at:    [r[0] - rect[0], r[1] - rect[1]],
							size:      [r[2], r[3]],
							layers:    1,
							dst_layer: 0,
						});
					}
					let msaa = self.targets.msaa_ops.get(i).copied().flatten();
					let (raster, color, resolve) = if let Some(m) = msaa {
						let raster = env.sh.pipes.passes();
						let shadow = &self.targets.shadows[m.shadow].texture;
						if m.unresolve {
							self.unresolve(env, commands, raster, shadow, *target);
							passes += 1;
						}
						(raster, shadow, Some(resolved))
					} else {
						(base, resolved, None)
					};
					let mut pass = commands.pass(&PassDesc {
						resolve,
						area: Some(*rect),
						..PassDesc::new("stencil blend", color, Load::Load)
					});
					passes += 1;
					pass.viewport(Rect::new(0.0, 0.0, extent[0] as f32, extent[1] as f32));
					pass.pipeline(raster.pipeline(Pipe::Comp(*mode)));
					pass.bind(0, &frame.main, &[*globals]);
					pass.bind(1, self.bind_of(env, *source), &[]);
					pass.bind(2, self.bind_of(env, *scratch), &[]);
					for r in self.blend_rects(*target, *rect) {
						pass.scissor(r);
						pass.draw(0..4, *comp..*comp + 1);
						draws_issued += 1;
					}
				},
				(
					Op::Filter { target, extent, params, src, aux, .. }
					| Op::Graph { target, extent, params, src, aux, .. },
					Some(frame),
				) => {
					if !self.is_render_target(*target) {
						debug_assert!(false, "planned filter renders into unresolved target {target:?}");
						continue;
					}
					debug_assert!(*target != *src && *target != *aux, "filter attachment feedback");
					let mut pass = self.begin_cleared(env, commands, *target, Some(*extent));
					filter_passes += 1;
					match op {
						Op::Filter { kind, .. } => {
							pass.pipeline(env.sh.pipes.filter(&self.device, *kind));
						},
						Op::Graph { scissor, .. } => {
							if scissor[2] == 0 || scissor[3] == 0 {
								// The graph result is still read as transparent.
								continue;
							}
							pass.pipeline(env.sh.pipes.graph_filter(&self.device));
							pass.scissor(*scissor);
						},
						_ => unreachable!(),
					}
					pass.bind(0, &frame.filter, &[*params]);
					pass.bind(1, self.bind_of(env, *src), &[]);
					pass.bind(2, self.bind_of(env, *aux), &[]);
					pass.draw(0..3, 0..1);
				},
				(Op::Compose { target, extent, slots }, Some(frame)) => {
					if !self.is_render_target(*target) {
						debug_assert!(false, "planned compose renders into unresolved target {target:?}");
						continue;
					}
					let mut pass = self.begin_cleared(env, commands, *target, Some(*extent));
					backdrop_passes += 1;
					let mut bound = Bound::default();
					for slot in slots {
						let r = slot.rect;
						pass.bind(0, &frame.main, &[slot.globals]);
						self.draw_list(
							env,
							base,
							&mut pass,
							&mut bound,
							&slot.draws,
							slot.globals,
							r,
							&mut draws_issued,
						);
					}
				},
				(Op::Extract { target, extent, src, slots }, Some(frame)) => {
					if !self.is_render_target(*target) {
						debug_assert!(false, "planned extract renders into unresolved target {target:?}");
						continue;
					}
					let plain = slots.iter().all(|&(p, _)| {
						self
							.bufs
							.fparams
							.get(p as usize / SLOT as usize)
							.is_some_and(|fp| {
								fp.mode == fmode::EXTRACT && fp.v[1][3] <= 1.0 && (fp.flags & 2) == 0
							})
					});
					let mut pass = if *target == Tex::Sense && std::mem::replace(&mut sensed, true) {
						let mut pass = commands.pass(&PassDesc::new(
							"stencil sense",
							self.texture_of(env, *target),
							Load::Load,
						));
						pass.viewport(Rect::new(0.0, 0.0, extent[0] as f32, extent[1] as f32));
						pass
					} else {
						self.begin_cleared(env, commands, *target, Some(*extent))
					};
					backdrop_passes += 1;
					pass.pipeline(if plain {
						&env.sh.pipes.extract_1x
					} else {
						&base.filter
					});
					pass.bind(1, self.bind_of(env, *src), &[]);
					pass.bind(2, &dummy.bind, &[]);
					for &(params, r) in slots {
						pass.scissor(r);
						pass.bind(0, &frame.filter, &[params]);
						pass.draw(0..3, 0..1);
					}
				},
				(Op::Glass { target, extent, src, aux, slots }, Some(frame)) => {
					if !self.is_render_target(*target) {
						debug_assert!(false, "planned glass renders into unresolved target {target:?}");
						continue;
					}
					debug_assert!(*target != *src && *target != *aux, "glass attachment feedback");
					let mut pass = self.begin_cleared(env, commands, *target, Some(*extent));
					backdrop_passes += 1;
					pass.pipeline(env.sh.pipes.glass(&self.device));
					pass.bind(1, self.bind_of(env, *src), &[]);
					pass.bind(2, self.bind_of(env, *aux), &[]);
					for &(params, r) in slots {
						pass.scissor(r);
						pass.bind(0, &frame.filter, &[params]);
						pass.draw(0..3, 0..1);
					}
				},
				(Op::Copy { src, dst, extent }, _) => {
					if !self.is_render_target(*src) || !self.is_render_target(*dst) {
						debug_assert!(false, "planned copy between unresolved targets {src:?} {dst:?}");
						continue;
					}
					// One texel past the extent too (transparent in `src`, which
					// was cleared), so bilinear taps at the edge never read what
					// a reused `dst` held before.
					let (s, d) = (self.target_of(env, *src), self.target_of(env, *dst));
					commands.copy(&TextureCopy {
						src:       &s.texture,
						src_at:    [0, 0],
						dst:       &d.texture,
						dst_at:    [0, 0],
						size:      [(extent[0] + 1).min(s.w).min(d.w), (extent[1] + 1).min(s.h).min(d.h)],
						layers:    1,
						dst_layer: 0,
					});
				},
				// Ops reading frame data were skipped above without it.
				(_, None) => {},
			}
		}
		Recorded {
			passes: passes + filter_passes + backdrop_passes,
			filter_passes,
			backdrop_passes,
			draws: draws_issued,
			..Recorded::default()
		}
	}

	/// Records the final pass [`Self::encode`] leaves to the drawable into
	/// `pass`, begun on the drawable (or its multisampled stand-in) with this
	/// plan's clear, drawing with `raster` (the drawable's format and sample
	/// count). It draws whole: a drawable holds nothing of earlier frames.
	/// Returns the draws issued.
	pub(crate) fn draw_final(&self, env: Env<'_>, pass: &mut gpu::Pass<'_>, raster: &Raster) -> u32 {
		let (Some(origin), Some(Op::Pass { extent: [w, h], globals, draws, .. })) =
			(self.frame.drawable, self.bufs.ops.last())
		else {
			debug_assert!(false, "only a plan for a drawable ends in one");
			return 0;
		};
		let mut issued = 0;
		// A plan with draws was uploaded.
		if let Some(frame) = self
			.stream
			.frame_data
			.as_ref()
			.filter(|_| !draws.is_empty())
		{
			pass.viewport(Rect::new(origin[0] as f32, origin[1] as f32, *w as f32, *h as f32));
			pass.bind(0, &frame.main, &[*globals]);
			let mut bound = Bound { origin, ..Default::default() };
			self.draw_list(
				env,
				raster,
				pass,
				&mut bound,
				draws,
				*globals,
				[0, 0, *w, *h],
				&mut issued,
			);
		}
		issued
	}

	/// Records this plan's [`Shift`], if any, unless the plan redraws the
	/// frame whole ([`Self::whole`]): clears the new frame target to
	/// transparent (texels past the window's extent stay so, for bilinear
	/// taps at its edge) and copies over what the old window still holds.
	/// Returns the render passes begun.
	pub(super) fn encode_shift(&self, env: Env<'_>, commands: &mut gpu::Commands) -> u32 {
		let Some(shift) = self.frame.shift else {
			return 0;
		};
		let (Some(old), Some(new)) = (self.targets.retired.get(shift.from), &self.frame.frame_target)
		else {
			return 0;
		};
		// Redrawn whole, the frame starts from its first pass's clear:
		// nothing the old window held is kept.
		let [w, h, ..] = self.frame.frame_key;
		if self.whole(Tex::Frame, [w, h]) {
			return 0;
		}
		drop(self.begin_cleared(env, commands, Tex::Frame, None));
		commands.copy(&TextureCopy {
			src:       &old.texture,
			src_at:    shift.src,
			dst:       &new.texture,
			dst_at:    shift.dst,
			size:      shift.extent,
			layers:    1,
			dst_layer: 0,
		});
		1
	}

	/// Fills the multisampled `shadow` with `target`'s pixels (every sample
	/// of a pixel its color), for a pass that draws over them.
	pub(super) fn unresolve(
		&self,
		env: Env<'_>,
		commands: &mut gpu::Commands,
		raster: &Raster,
		shadow: &gpu::Texture,
		target: Tex,
	) {
		let mut pass = commands.pass(&PassDesc::new(
			"stencil unresolve",
			shadow,
			Load::Clear(PremulRgba([0.0; 4])),
		));
		// A pass that draws over a target's pixels was uploaded.
		let Some(frame) = &self.stream.frame_data else {
			debug_assert!(false, "a plan that draws was uploaded");
			return;
		};
		pass.pipeline(&raster.filter);
		pass.bind(0, &frame.filter, &[self.targets.copy_params]);
		pass.bind(1, self.bind_of(env, target), &[]);
		pass.bind(2, &env.sh.dummy.bind, &[]);
		pass.draw(0..3, 0..1);
	}

	/// The texels of a target `extent` large that `draws` can change
	/// ([`reaches`]); `None` when unknown. Bounds the planner could not measure
	/// reach everything, and a union would drop their NaNs.
	pub(crate) fn drawn_area(
		&self,
		draws: &[Draw],
		globals: u32,
		extent: [u32; 2],
	) -> Option<[u32; 4]> {
		let g = &self.bufs.globals[globals as usize / SLOT as usize];
		if !draws.iter().all(|d| measured(&d.bounds)) {
			return None;
		}
		let all = draws.iter().map(|d| d.bounds).reduce(|a, b| a.union(&b))?;
		let extent = Vec2::new(extent[0] as f32, extent[1] as f32);
		let lo = (all.origin() - g.origin) * g.scale - Vec2::splat(REACH_PAD);
		let hi = (all.max() - g.origin) * g.scale + Vec2::splat(REACH_PAD);
		if !lo.is_finite() || !hi.is_finite() {
			return None;
		}
		let lo = lo.floor().clamp(Vec2::ZERO, extent);
		let hi = hi.ceil().clamp(Vec2::ZERO, extent);
		Some([lo.x as u32, lo.y as u32, (hi.x - lo.x) as u32, (hi.y - lo.y) as u32])
	}

	/// Records instanced draws with `raster`'s pipelines (pass globals
	/// already bound), skipping the state `bound` says `pass` already has
	/// from the draws recorded into it before (and updating it). Draws whose
	/// bounds miss `scissor` ([`reaches`]) are skipped; `draws` counts those
	/// issued.
	pub(super) fn draw_list(
		&self,
		env: Env<'_>,
		raster: &Raster,
		pass: &mut gpu::Pass<'_>,
		bound: &mut Bound,
		draws: &[Draw],
		globals: u32,
		scissor: [u32; 4],
		issued: &mut u32,
	) {
		let g = &self.bufs.globals[globals as usize / SLOT as usize];
		for d in draws {
			if !reaches(d, g, scissor) {
				continue;
			}
			let r = self.composite_scissor(d, g, scissor);
			if r[2] == 0 || r[3] == 0 {
				continue;
			}
			if bound.scissor != Some(r) {
				pass.scissor([r[0] + bound.origin[0], r[1] + bound.origin[1], r[2], r[3]]);
				bound.scissor = Some(r);
			}
			// A multi-pass pipe leaves its last pass bound, so its first binds
			// again.
			let (first, rest) = raster.passes(d.pipe);
			if bound.pipe != Some(d.pipe) || !rest.is_empty() {
				pass.pipeline(first);
				bound.pipe = Some(d.pipe);
			}
			if bound.tex != Some(d.tex) {
				pass.bind(1, self.bind_of(env, d.tex), &[]);
				bound.tex = Some(d.tex);
			}
			*issued += 1;
			pass.draw(0..4, d.range.clone());
			for pipeline in rest {
				pass.pipeline(pipeline);
				*issued += 1;
				pass.draw(0..4, d.range.clone());
			}
		}
	}

	/// Bound composites by their parent clips before fragment shading. Keep
	/// the original quad: trimming its vertices changes interpolation rounding
	/// at gradient-mask hard stops. Rounded edges still use shader coverage.
	pub(super) fn composite_scissor(&self, draw: &Draw, g: &Globals, scissor: [u32; 4]) -> [u32; 4] {
		if !draw.pipe.composites() || g.edge <= 0.0 {
			return scissor;
		}
		let end = [scissor[0] + scissor[2], scissor[1] + scissor[3]];
		let mut lo = end;
		let mut hi = [scissor[0], scissor[1]];
		// Cover the entire ramp and one extra pixel for float rounding and
		// derivative helper lanes. This is in device pixels, for any MSAA rate.
		let pad = 0.5 / g.edge + 1.0;
		for c in &self.bufs.comps[draw.range.start as usize..draw.range.end as usize] {
			let clip = c.params[2].to_bits();
			if clip == u32::MAX {
				return scissor;
			}
			let clip = clip as usize;
			if self.bufs.data[clip + 3][0] >= 0.5 {
				// ShapeSet and retained-path records are not rounded-rect bounds.
				return scissor;
			}
			let rect = self.bufs.data[clip];
			for axis in 0..2 {
				let a = ((rect[axis] - g.origin[axis]) * g.scale - pad)
					.floor()
					.clamp(scissor[axis] as f32, end[axis] as f32) as u32;
				let b = ((rect[axis] + rect[axis + 2] - g.origin[axis]) * g.scale + pad)
					.ceil()
					.clamp(scissor[axis] as f32, end[axis] as f32) as u32;
				lo[axis] = lo[axis].min(a);
				hi[axis] = hi[axis].max(b);
			}
		}
		// A batched draw needs the union of its instances' conservative bounds,
		// intersected with the caller's damage rectangle or backdrop-atlas slot.
		[lo[0], lo[1], hi[0].saturating_sub(lo[0]), hi[1].saturating_sub(lo[1])]
	}

	/// Begins a render pass clearing `target` to transparent. For drawing,
	/// `extent` sets the top-left viewport.
	pub(super) fn begin_cleared<'p>(
		&self,
		env: Env<'_>,
		commands: &'p mut gpu::Commands,
		target: Tex,
		extent: Option<[u32; 2]>,
	) -> gpu::Pass<'p> {
		let mut pass = commands.pass(&PassDesc::new(
			"stencil filter",
			self.texture_of(env, target),
			Load::Clear(PremulRgba([0.0; 4])),
		));
		if let Some([w, h]) = extent {
			pass.viewport(Rect::new(0.0, 0.0, w as f32, h as f32));
		}
		pass
	}
}
