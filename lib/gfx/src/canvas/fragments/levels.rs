//! Scheduling, rendering and retiring fragment canvases level by level.

use super::*;

impl Fragments {
	/// The canvas of fragment `id`, if it has one.
	#[cfg(test)]
	pub(crate) fn get(&self, id: FragmentId) -> Option<&FragCanvas> {
		self.map.get(&id).map(Box::as_ref)
	}

	/// The canvas of fragment `id`, if it has one, to change.
	#[cfg(test)]
	pub(crate) fn get_mut(&mut self, id: FragmentId) -> Option<&mut FragCanvas> {
		self.map.get_mut(&id).map(Box::as_mut)
	}

	/// What fragment `id`'s canvas publishes now, if it has a target.
	pub(crate) fn published(&self, id: FragmentId) -> Option<&Arc<Published>> {
		self.map.get(&id)?.published.as_ref()
	}

	/// Bumped whenever a frame renders canvases: what a canvas published
	/// before may since have been drawn over or replaced.
	pub(crate) const fn epoch(&self) -> u64 {
		self.epoch
	}

	/// Whether the last frame's schedule kept a canvas at a raster scale its
	/// references no longer want: the scale it held while they zoomed
	/// ([`crate::raster_scale`]), which a frame scheduled the same settles at
	/// the exact one.
	pub(crate) const fn settling(&self) -> bool {
		self.settling
	}

	/// What every fragment canvas published so far.
	pub(crate) fn views(&self) -> FragViews {
		self.views.clone()
	}

	/// Every fragment canvas.
	pub(crate) fn canvases_mut(&mut self) -> impl Iterator<Item = &mut Canvas> {
		// Renderer-wide cache and raster changes can dirty every canvas.
		self.scheduling.graph.frame = None;
		self.map.values_mut().map(|f| &mut f.canvas)
	}

	/// Decides which canvases of the fragments `scene` draws where they can
	/// show (within `bounds`, the logical rect the scene's target covers,
	/// outside transparent layers; nested ones included) plan this frame,
	/// and orders them by dependency. Only references that can show count
	/// toward a canvas's raster scale and keep it alive ([`Self::end_frame`]).
	/// Each canvas rasters only the window of its fragment the references
	/// show, with a margin ([`window_of`]; what a reference shows is its
	/// clips' bounds, and a canvas's own references show only what lies in
	/// its window). A canvas plans when its recording (version, size),
	/// raster scale, window or drawn image contents changed, its last plan
	/// missed glyphs or its caches were dropped; it then redraws only its
	/// damaged tiles (and a moved window only what it did not hold). A
	/// canvas whose only reason is that fragments it draws plan is
	/// scheduled too, but plans only when one of them then shows something
	/// new ([`Self::settle`]). When one frame references several versions
	/// of an id, the newest plans and every reference shows it. `scale` is
	/// the frame's device scale, which caps every canvas's raster scale.
	///
	/// With [`Compose::Present`], a scene whose top-level fragments the
	/// present pass can draw itself ([`Hoisting`]) schedules them as its
	/// [`Schedule::pieces`]: the fragments that only place others get no
	/// canvas, those that draw under the ones they reference plan without
	/// them, and so does the frame's own canvas. It falls back to the
	/// frame's canvas compositing them when a piece would not raster at the
	/// frame's scale or a canvas that hoists is referenced elsewhere too.
	///
	/// Window frames keep their recording and visibility graph. A stable
	/// graph only checks invalidated canvases and follows their parent
	/// edges; placement changes recompute visibility, topology changes
	/// rediscover recordings, and side renders always do both.
	pub(crate) fn schedule(
		&mut self,
		sh: &Shared,
		device: &gpu::Device,
		scene: &Scene,
		bounds: Rect,
		scale: f32,
		compose: Compose,
	) -> Schedule {
		// Planning writes glyphs, images and the canvases' streams, which the
		// passes of the frame before must not see.
		#[cfg(native)]
		debug_assert!(self.ahead.is_none(), "a frame plans once the last one's passes are submitted");
		let Self { map, born, newest, repeats, scheduling, settling, .. } = self;
		let mut out = std::mem::take(&mut scheduling.spare);
		out.clear_plans();
		let inputs = GraphFrame {
			bounds: [bounds.x, bounds.y, bounds.w, bounds.h].map(f32::to_bits),
			scale: scale.to_bits(),
			compose,
		};
		scheduling.side = compose == Compose::Canvas;
		let mut work = SchedulingWork { sh, device, map, born, scale, now: None };
		let reuse = if scheduling.side {
			ReuseGraph::Neither
		} else {
			scheduling
				.graph
				.reuse(scene, inputs, sh, newest, repeats.active(), &mut out)
		};
		let discover = matches!(reuse, ReuseGraph::Neither);
		let prepared = repeats.finish(discover, &mut out, &mut scheduling.graph);
		if matches!(reuse, ReuseGraph::Visibility) {
			// The graph holds only while every raster is the exact one.
			*settling = false;
			scheduling.plan_graph(&mut work, &mut out, false);
			return out;
		}

		out.clear_composition();
		let Scheduling {
			all,
			stack,
			visited,
			wanted,
			views,
			kids,
			kid_ids,
			kid_seen,
			done,
			clips,
			graph,
			..
		} = scheduling;
		graph.frame = None;
		#[cfg(test)]
		{
			graph.walks += 1;
		}
		if discover {
			graph.versions_known = false;
			graph.root_refs.clear();
			graph.publications.clear();
			#[cfg(test)]
			{
				graph.discoveries += 1;
			}
			if !prepared {
				graph.repeated.clear();
				out.latest.clear();
				latest_versions(
					scene,
					0,
					newest,
					repeats.active(),
					&mut out.latest,
					&mut graph.repeated,
				);
			}
			all.clear();
			stack.clear();
			visited.clear();
			post_order(scene, &out.latest, stack, visited, all);
		}
		let Schedule { latest, direct, pieces, hoists, .. } = &mut out;
		let _span = tracing::trace_span!("schedule_fragments", fragments = latest.len()).entered();
		// Raster scales, parents first: a fragment's references draw at its
		// own canvas's scale.
		let max = sh.max_dim as f32;
		let want = |wanted: &mut HashMap<FragmentId, (f32, Seen)>,
		            f: crate::plan::VisibleFragment| {
			let (w, seen) = wanted.entry(f.id).or_default();
			*w = w.max(f.scale);
			seen.add(f.visible, f.size);
			#[cfg(windows)]
			{
				seen.resampled |= !f.lcd;
			}
		};
		// Whether the present pass draws the scene's top-level fragments: its
		// commands from the first reference on then only clip and reference.
		if compose.hoists() && bounds.x == 0.0 && bounds.y == 0.0 {
			let frame_px = [bounds.w, bounds.h].map(|v| (v * scale).round() as i32);
			stack.clear();
			clips.clear();
			let mut hoisting = Hoisting {
				latest: &*latest,
				scale,
				stack: &mut *stack,
				clips: &mut *clips,
				pieces: &mut *pieces,
				hoists: &mut *hoists,
			};
			*direct = hoisting.walk(scene, None, [0; 2], [0, 0, frame_px[0], frame_px[1]]);
		}
		let mut stable;
		loop {
			stable = true;
			let composed = *direct;
			wanted.clear();
			if composed {
				// A piece is a reference drawn 1:1 showing what its clip leaves.
				for piece in pieces.iter() {
					let Some(frag) = latest.get(&piece.id) else {
						continue;
					};
					let [x0, y0, x1, y1] = piece.clip;
					let visible = Rect::new(
						(x0 - piece.at[0]) as f32 / scale,
						(y0 - piece.at[1]) as f32 / scale,
						(x1 - x0) as f32 / scale,
						(y1 - y0) as f32 / scale,
					);
					want(wanted, crate::plan::VisibleFragment {
						id: frag.id,
						size: frag.size,
						scale,
						visible,
						#[cfg(windows)]
						lcd: true,
					});
				}
			} else {
				crate::plan::fragment_refs(
					crate::plan::RefScene::Root(scene),
					bounds,
					scale,
					scale,
					max,
					&sh.slots,
					&mut |f| want(wanted, f),
				);
			}
			views.clear();
			kids.clear();
			kid_ids.clear();
			done.clear();
			// A canvas that hoists is referenced elsewhere too: that reference
			// needs it whole.
			let mut clash = false;
			for &id in all.iter().rev() {
				done.insert(id);
				let frag = &latest[&id];
				let (s, seen) = wanted.get(&id).copied().unwrap_or_default();
				let prev = work.map.get(&id);
				let prior = prev.map(|p| (p.ideal, p.scale));
				let Some((ideal, raster, full)) = raster_of(prior, s, scale, frag.size, max) else {
					continue;
				};
				if prior.is_some_and(|(old_ideal, _)| old_ideal != ideal) {
					// Motion may have kept a coarser raster. Even if no inputs
					// change next frame, that frame settles at the exact scale,
					// which the renderer asks for ([`Self::settling`]).
					stable &= raster_of(Some((ideal, raster)), s, scale, frag.size, max)
						.is_some_and(|(_, next, _)| next == raster);
				}
				// Only what shows of its full raster, the last window while it
				// holds that (same scale, a target to keep).
				let last = prev
					.filter(|p| p.scale == raster && p.published.is_some())
					.map(|p| (p.window, p.px));
				let (window, px) = window_of(last, seen, raster, full);
				views.insert(id, (ideal, raster, window, px));
				let first = kid_ids.len();
				// Every reference of a canvas that hoists is a piece of its own.
				if frag.scene.fragment_commands().len() == 0 || (composed && hoists.contains(&id)) {
					kids.insert(id, first..first);
					continue;
				}
				// Its references show only what lies in its window.
				let local = Rect::new(
					window.at[0] as f32 / raster,
					window.at[1] as f32 / raster,
					px[0] as f32 / raster,
					px[1] as f32 / raster,
				);
				kid_seen.clear();
				crate::plan::fragment_refs(
					crate::plan::RefScene::Fragment(frag),
					local,
					raster,
					scale,
					max,
					&sh.slots,
					&mut |f| {
						if done.contains(&f.id) {
							return;
						}
						clash |= composed && hoists.contains(&f.id);
						#[cfg(windows)]
						let f = crate::plan::VisibleFragment { lcd: f.lcd && window.lcd, ..f };
						want(wanted, f);
						if kid_seen.insert(f.id) {
							kid_ids.push(f.id);
						}
					},
				);
				kids.insert(id, first..kid_ids.len());
			}
			// The present pass copies texels: every piece rasters at the
			// frame's scale, or the frame's own canvas composites as ever.
			let scaled = |p: &Piece| views.get(&p.id).is_some_and(|v| v.1 != scale);
			if composed && (clash || pieces.iter().any(scaled)) {
				*direct = false;
				pieces.clear();
				hoists.clear();
				continue;
			}
			break;
		}
		graph.nodes.retain(|id, _| views.contains_key(id));
		graph.geometry.clear();
		graph.image_users.clear();
		graph.slot_users.clear();
		#[cfg(feature = "custom-gpu")]
		graph.node_users.clear();
		graph.check.clear();
		graph.retry.clear();
		*settling = !stable;
		if !scheduling.side {
			graph.membership_changed = true;
			graph.visible.clear();
			graph.visible.extend(views.keys());
			graph.remember_root(scene, inputs, stable);
			graph.read_slots(scene, &sh.slots);
		}
		graph.epochs = [sh.image_epoch, sh.slots.epoch()];
		for (order, &id) in all.iter().enumerate() {
			let Some(&view) = views.get(&id) else {
				continue;
			};
			let hoists = *direct && hoists.contains(&id);
			let node = graph.nodes.entry(id).or_insert_with(|| GraphNode {
				order,
				view,
				hoists,
				kids: Vec::new(),
				parents: Vec::new(),
			});
			node.order = order;
			node.view = view;
			node.hoists = hoists;
			node.parents.clear();
			node.kids.clear();
			if let Some(run) = kids.get(&id) {
				node.kids.extend(
					kid_ids[run.clone()]
						.iter()
						.filter(|k| views.contains_key(*k)),
				);
			}
			if !scheduling.side {
				graph.read_slots(&latest[&id].scene, &sh.slots);
			}
		}
		for (&parent, run) in kids.iter() {
			for child in &kid_ids[run.clone()] {
				if let Some(node) = graph.nodes.get_mut(child) {
					node.parents.push(parent);
				}
			}
		}
		scheduling.plan_graph(&mut work, &mut out, true);
		out
	}

	/// The serial prepass of every canvas `schedule` plans
	/// ([`Canvas::prepare_recording`]: a recording planned again unchanged
	/// reuses its last prepass). Returns whether any scheduled fragment can
	/// mutate shared resources while planning. For such a frame, freeze all
	/// content hashes before that first writer; otherwise each canvas hashes
	/// on its planning thread and a canvas that settles away never hashes.
	pub(crate) fn prepare(
		&mut self,
		sh: &mut Shared,
		gpu: &Gpu,
		glyphs: &mut GlyphPass<'_>,
		schedule: &Schedule,
	) -> bool {
		let mut writers = false;
		for id in &schedule.order {
			if let (Some(f), Some(recording)) = (self.map.get_mut(id), schedule.latest.get(id)) {
				f.canvas.prepare_paths(sh, gpu, &recording.scene, f.scale);
				f.uploads = f.canvas.prepare_recording(sh, gpu, recording, glyphs);
				writers |= f.uploads;
			}
		}
		if writers {
			for id in &schedule.order {
				if let (Some(f), Some(recording)) = (self.map.get_mut(id), schedule.latest.get(id)) {
					f.canvas.prepare_hashes(sh, &recording.scene, Some(f.deps));
				}
			}
		}
		writers
	}

	/// The canvases of `level` (of `schedule`) that plan, once the levels
	/// below it rendered: a canvas scheduled only because canvases it draws
	/// plan ([`Schedule::waits`]) plans only when one of them now shows
	/// something its last plan did not draw ([`Shown`]: pixels, size, raster
	/// scale, window; one dropped mid-frame counts as new), whichever frame
	/// that plan was. The others keep their last plan and drop the view
	/// scheduled for them. Each canvas that plans notes what it draws
	/// ([`FragCanvas::composited`]). Called by [`Self::render`] before each
	/// level.
	pub(crate) fn settle(
		&mut self,
		schedule: &Schedule,
		level: &[FragmentId],
	) -> (SmallVec<[FragmentId; 16]>, SmallVec<[FragmentId; 16]>) {
		let (mut readers, mut writers) = (SmallVec::new(), SmallVec::new());
		for &id in level {
			if let Some(run) = schedule.waits.get(&id)
				&& self
					.map
					.get(&id)
					.is_some_and(|f| !f.composites_stale(&schedule.waiting[run.clone()], &self.map))
			{
				tracing::trace!(?id, "fragment canvas kept: what it draws shows nothing new");
				if let Some(f) = self.map.get_mut(&id) {
					f.next = None;
				}
				continue;
			}
			let Some(f) = self.map.get_mut(&id) else {
				continue;
			};
			f.composited.clear();
			f.composited.extend(
				f.draws
					.iter()
					.map(|&kid| (kid, self.views.get(kid).map(Shown::published))),
			);
			if f.uploads {
				&mut writers
			} else {
				&mut readers
			}
			.push(id);
		}
		(readers, writers)
	}

	/// Plans, uploads and records every canvas `schedule` plans, level by
	/// level (each level [`Self::settle`]d first): batches of read-only
	/// canvases [`offload`] picks by their cost estimates on the planning
	/// threads, while the caller's thread renders the rest, then the level's
	/// canvases that upload while planning, on the caller's thread with
	/// write access to `sh`.
	/// Every canvas the caller's thread renders records into one shared
	/// recorder ([`Rendered::open`]), set aside early only before a level's
	/// worker recorders (which must follow every level below in submission)
	/// and else left open for the frame's own canvas. When root work is
	/// independent, a level can send even its last reader away while the
	/// caller does that work, without moving a GPU pass.
	#[cfg_attr(wasm, expect(unused_variables, reason = "only native workers overlap the root"))]
	pub(crate) fn render(
		&mut self,
		sh: &mut SharedRef,
		gpu: &Gpu,
		schedule: &Schedule,
		encoding: Encoding,
		caller: &mut CallerWork<'_>,
	) -> Rendered {
		let mut out = Rendered { encoding, ..Rendered::default() };
		if schedule.order.is_empty() {
			return out;
		}
		let _span =
			tracing::trace_span!("render_fragments", canvases = schedule.order.len()).entered();
		self.epoch += 1;
		for level in &schedule.levels {
			let (readers, writers) = self.settle(schedule, level);
			if readers.is_empty() && writers.is_empty() {
				continue;
			}
			tracing::trace!(
				readers = readers.len(),
				writers = writers.len(),
				"settled fragment level"
			);
			// Snapshot the persistent views in O(1) for this level's readers;
			// drop it before republishing so `self.views` updates in place.
			let views = self.views.clone();
			#[cfg(native)]
			let offloaded =
				self.render_offloaded(sh, &gpu.device, &views, schedule, &readers, caller, &mut out);
			#[cfg(wasm)]
			let offloaded = false;
			if !offloaded {
				let mut access = Access::Read(sh);
				for &id in &readers {
					self.render_local(&mut access, &gpu.device, &views, schedule, id, &mut out);
				}
			}
			for &id in &writers {
				let mut access = Access::Write(shared_mut(sh), gpu);
				self.render_local(&mut access, &gpu.device, &views, schedule, id, &mut out);
			}
			drop(views);
			self.republish(&readers, &mut out);
			self.republish(&writers, &mut out);
		}
		out.views = Some(self.views.clone());
		out
	}

	/// Brings [`Self::views`] up to what the canvases of `level` publish after
	/// they rendered: each one's new target, or none for a canvas without one
	/// or dropped mid-frame.
	pub(in crate::canvas) fn republish(&mut self, level: &[FragmentId], out: &mut Rendered) {
		for &id in level {
			if let Some(f) = self.map.get_mut(&id) {
				out.created += f.canvas.timings.created;
				out.backdrops += f.canvas.timings.backdrops;
				#[cfg(native)]
				{
					out.skipped_pipelines |= f.canvas.bufs.skipped_pipelines;
				}
				out.senses.extend(f.canvas.take_senses());
				if let Some(published) = &f.published {
					self.views.insert(id, Arc::clone(published));
					continue;
				}
			}
			self.views.remove(id);
		}
	}

	/// [`FragCanvas::render`] of the scheduled canvas `id` on the caller's
	/// thread into `out`'s open recorder (opened when none is).
	pub(in crate::canvas) fn render_local(
		&mut self,
		sh: &mut Access<'_>,
		device: &gpu::Device,
		views: &FragViews,
		schedule: &Schedule,
		id: FragmentId,
		out: &mut Rendered,
	) {
		let (Some(recording), Some(f)) = (schedule.latest.get(&id), self.map.get_mut(&id)) else {
			return;
		};
		// A canvas that hoists composites none of the fragments it references:
		// the present pass draws them over it.
		let none = FragViews::default();
		let views = if f.hoists { &none } else { views };
		let recorded = f.render(sh, device, views, id, recording, (out.encoding, &mut out.open));
		out.passes += recorded.passes;
		out.filter_passes += recorded.filter_passes;
		out.backdrop_passes += recorded.backdrop_passes;
		out.draws += recorded.draws;
		out.replayed += u32::from(recorded.replayed);
		out.upload_failed |= recorded.upload_failed;
		out.planned.push(id);
	}

	/// [`Rendered::submit`] on the courier thread, for a frame whose last
	/// pass waits (for a drawable): the caller goes on while the passes are
	/// submitted, in the order handed over. [`Self::land`] must come before
	/// anything that has to follow them in submission (another submission,
	/// a write to a texture, a buffer or a canvas's streams). Submits here
	/// when the courier cannot start, during setup ([`Self::end_setup`])
	/// and always on wasm32.
	#[cfg_attr(
		wasm,
		expect(
			clippy::needless_pass_by_ref_mut,
			clippy::unused_self,
			reason = "wasm submits in place, with no courier"
		)
	)]
	pub(crate) fn submit_ahead(
		&mut self,
		device: &gpu::Device,
		rendered: Rendered,
		commands: gpu::Commands,
	) {
		#[cfg(native)]
		{
			self.land();
			if !self.past_setup {
				rendered.submit(device, commands, None);
				return;
			}
			self.send_ahead(Outgoing { device: device.clone(), rendered, commands, show: None });
		}
		#[cfg(wasm)]
		rendered.submit(device, commands, None);
	}

	/// [`Self::submit_ahead`] for a window frame whose last pass, the copy
	/// into `drawable`, `commands` holds too: the courier presents it with
	/// the submission, so neither that nor a present that waits on the GPU
	/// (Android's does, for the frame before) holds the caller.
	/// [`Self::land`] returns once it is presented, and so does
	/// [`Showing::wait`], for the surface. `None` when it was submitted and
	/// presented here instead: the courier cannot start, or a window is
	/// setting up ([`Self::end_setup`]).
	#[cfg(native)]
	pub(crate) fn show_ahead(
		&mut self,
		device: &gpu::Device,
		rendered: Rendered,
		commands: gpu::Commands,
		drawable: gpu::Drawable,
	) -> Option<Showing> {
		self.land();
		if !self.past_setup {
			rendered.submit(device, commands, Some(drawable));
			return None;
		}
		self.send_ahead(Outgoing { device: device.clone(), rendered, commands, show: Some(drawable) })
	}

	/// Hands `cargo`, a frame to submit, to the courier; `None` when the
	/// courier cannot start and it ran here.
	#[cfg(native)]
	pub(in crate::canvas) fn send_ahead(&mut self, cargo: Outgoing) -> Option<Showing> {
		let flight = Flight::new(cargo);
		let fly = Arc::clone(&flight);
		let sent = self.courier.send(fly);
		self.ahead = Some(Arc::clone(&flight));
		if !sent {
			self.land();
			return None;
		}
		Some(Showing(flight))
	}

	/// Whether a window frame was submitted on the caller's thread
	/// ([`Self::end_setup`]): the courier takes the next ones.
	#[cfg(native)]
	pub(crate) const fn past_setup(&self) -> bool {
		self.past_setup
	}

	/// Whether [`Self::submit_ahead`] left its passes with the courier, for
	/// [`Self::land`] to collect: false once landed, and when they were
	/// submitted here instead (a window setting up, or no courier thread).
	#[cfg(any(windows, target_os = "linux"))]
	pub(crate) const fn handed_off(&self) -> bool {
		self.ahead.is_some()
	}

	/// Whether the courier is still on what [`Self::submit_ahead`] or
	/// [`Self::show_ahead`] handed it, which [`Self::land`] would wait for.
	/// Never blocks.
	#[cfg(any(windows, target_os = "linux"))]
	pub(crate) fn in_flight(&self) -> bool {
		self.ahead.as_ref().is_some_and(|flight| !flight.is_done())
	}

	/// Returns once the passes [`Self::submit_ahead`] handed to the courier
	/// are submitted, and the frame [`Self::show_ahead`] handed it
	/// presented (running them here when it has not started them). Nothing
	/// to wait for is free.
	#[cfg_attr(
		wasm,
		expect(
			clippy::needless_pass_by_ref_mut,
			clippy::unused_self,
			clippy::missing_const_for_fn,
			reason = "wasm has no courier to wait on"
		)
	)]
	pub(crate) fn land(&mut self) {
		#[cfg(native)]
		{
			let Some(flight) = self.ahead.take() else {
				return;
			};
			let _span = tracing::trace_span!("land").entered();
			if flight.land().is_none() {
				tracing::error!("submitting a frame's passes panicked; they are dropped");
			}
		}
	}

	/// Lets the frames that follow use the courier thread
	/// ([`Self::submit_ahead`], [`Self::show_ahead`]): called once a window
	/// frame was submitted on the caller's thread. A renderer's first frames
	/// are a window's setup, whose faults the window collects as it goes
	/// ([`crate::ErrorScope`]), so they stay on it.
	#[cfg_attr(
		wasm,
		expect(
			clippy::needless_pass_by_ref_mut,
			clippy::unused_self,
			reason = "wasm has no courier to hand frames to"
		)
	)]
	pub(crate) const fn end_setup(&mut self) {
		#[cfg(native)]
		{
			self.past_setup = true;
		}
	}

	/// Takes back the frame's schedule once its canvases rendered. A window
	/// retains the recording and visibility graph; side renders release theirs.
	pub(crate) fn recycle(&mut self, mut schedule: Schedule) {
		let Scheduling { graph, side, spare, .. } = &mut self.scheduling;
		if *side {
			schedule.clear_graph();
		} else {
			for &id in &schedule.order {
				match self.map.get(&id) {
					Some(f) if f.canvas.damage.full_redraw || !f.complete => {
						graph.retry.insert(id);
					},
					// A panicked planning job dropped the canvas and its old
					// raster/window state. Rebuild from what is left.
					None => graph.frame = None,
					_ => {},
				}
			}
		}
		schedule.clear_plans();
		*spare = schedule;
	}

	/// Performs the root's independent work on the caller (once), remembering
	/// the actual cost rather than charging the cold command rate every frame.
	#[cfg_attr(wasm, expect(clippy::unused_self, reason = "only native schedules this work"))]
	pub(crate) fn finish_root(&mut self, sh: &Shared, caller: &mut CallerWork<'_>) {
		let Some((commands, plan, run)) = caller.take() else {
			return;
		};
		#[cfg(wasm)]
		let _ = (commands, plan);
		#[cfg(native)]
		let start = Instant::now();
		run(sh);
		#[cfg(native)]
		{
			self.scheduling.root_cost[usize::from(plan)] = Some((commands, ms_since(start)));
		}
	}

	/// Renders the level's readers in parallel when their estimated work
	/// pays for the handoff. `false` leaves all readers for the caller.
	#[cfg(native)]
	pub(in crate::canvas) fn render_offloaded(
		&mut self,
		sh: &Arc<Shared>,
		device: &gpu::Device,
		views: &FragViews,
		schedule: &Schedule,
		readers: &[FragmentId],
		caller: &mut CallerWork<'_>,
		out: &mut Rendered,
	) -> bool {
		let Self { map, planners, scheduling, .. } = self;
		if readers.is_empty() || planners.lanes == 0 || !device.caps().parallel_recording {
			return false;
		}
		// Only measured independent root work counts toward the caller's
		// tail. Don't manufacture work by prehashing an unsettled level.
		let caller_ms = caller
			.as_ref()
			.and_then(|(n, plan, _)| {
				let prior = scheduling.root_cost[usize::from(*plan)]?;
				Some(work_ms(Some(prior), *n))
			})
			.unwrap_or_default();
		let wake = planners.wake_ms(sh.frame);
		if readers.len() == 1 && caller_ms < wake {
			return false;
		}
		scheduling.offload_costs.clear();
		scheduling.offload_costs.extend(
			readers
				.iter()
				.map(|id| map.get(id).map_or_default(|f| f.estimate())),
		);
		if caller_ms > 0.0 {
			scheduling.offload_costs.push(caller_ms);
		}
		let cuts = offload(&scheduling.offload_costs, planners.lanes, wake);
		tracing::trace!(
			estimated_ms = scheduling.offload_costs.iter().sum::<f64>(),
			caller_ms,
			wake_ms = wake,
			jobs = cuts.len(),
			"fragment handoff estimate"
		);
		!cuts.is_empty()
			&& self.render_parallel(sh, device, views, schedule, (readers, &cuts), caller, out)
	}

	/// Renders the prefix of this level up to `cuts` on the planning
	/// threads while the caller records the tail. The worker recorders
	/// submit in reader order, between the previous levels and that tail.
	/// A panicking worker canvas is dropped and planned anew next frame.
	#[cfg(native)]
	pub(in crate::canvas) fn render_parallel(
		&mut self,
		sh: &Arc<Shared>,
		device: &gpu::Device,
		views: &FragViews,
		schedule: &Schedule,
		(readers, cuts): (&[FragmentId], &[usize]),
		caller: &mut CallerWork<'_>,
		out: &mut Rendered,
	) -> bool {
		let Some(batch) = self.planners.start() else {
			return false;
		};
		let planners = &mut self.planners;
		let mut start = 0;
		for (slot, &end) in cuts.iter().enumerate() {
			let mut tasks = planners.spare.pop().unwrap_or_default();
			tasks.reserve(end - start);
			for &id in &readers[start..end] {
				let Some(recording) = schedule.latest.get(&id) else {
					continue;
				};
				let Some(frag) = self.map.remove(&id) else {
					continue;
				};
				tasks.push(Task { id, frag, recording: Arc::clone(recording), encoded: None });
			}
			start = end;
			if tasks.is_empty() {
				planners.spare.push(tasks);
				continue;
			}
			planners.queued.push(Job {
				slot,
				tasks,
				sh: Arc::clone(sh),
				views: views.clone(),
				device: device.clone(),
				encoding: out.encoding,
			});
		}
		// Popped from the back: the lowest slots start first.
		let jobs = planners.queued.len();
		if jobs == 0 {
			return false;
		}
		planners.queued.reverse();
		out.cut();
		let sent = Instant::now();
		batch.send(&mut planners.queued, planners.lanes);
		tracing::trace!(
			remote = start,
			caller = readers.len() - start,
			jobs,
			"fragment level in parallel"
		);
		self.finish_root(sh, caller);
		let first = out.planned.len();
		let mut access = Access::Read(sh);
		for &id in &readers[start..] {
			self.render_local(&mut access, device, views, schedule, id, out);
		}
		let local = out.planned.len() - first;
		let delay = batch.collect(&mut self.planners.done, sent, out.encoding);
		self.planners.observed(sh.frame, delay);
		let Planners { done, spare, .. } = &mut self.planners;
		done.sort_unstable_by_key(|batch| batch.slot);
		for Done { mut tasks, .. } in done.drain(..) {
			#[expect(clippy::iter_with_drain, reason = "the emptied batch goes back to `spare`")]
			for Task { id, frag, encoded, .. } in tasks.drain(..) {
				let Some((commands, recorded)) = encoded else {
					tracing::error!(?id, "planning a fragment canvas panicked; it is dropped");
					continue;
				};
				self.map.insert(id, frag);
				out.closed.extend(commands);
				out.passes += recorded.passes;
				out.filter_passes += recorded.filter_passes;
				out.backdrop_passes += recorded.backdrop_passes;
				out.draws += recorded.draws;
				out.replayed += u32::from(recorded.replayed);
				out.upload_failed |= recorded.upload_failed;
				out.planned.push(id);
			}
			spare.push(tasks);
		}
		out.planned[first..].rotate_left(local);
		true
	}

	/// Ends `frame` for the canvases planned in it and ages the free pool
	/// targets of the others. With `evict` (a window frame), the canvases no
	/// reference of the frame drew stay unplanned, their targets and caches
	/// kept for when they show again (their multisampled shadows dropped:
	/// the next plan loads from the target), but only within the budget of
	/// [`Self::trim`].
	pub(crate) fn end_frame(&mut self, sh: &Shared, frame: u64, evict: bool) {
		// Ending a frame frees its targets for the next plan, which a
		// submission still to come could yet draw into.
		#[cfg(native)]
		debug_assert!(self.ahead.is_none(), "a frame ends once its passes are submitted");
		let graph = &mut self.scheduling.graph;
		let now = evict.then(Instant::now);
		let previous = now.and_then(|now| graph.last_window.replace(now));
		let changed = evict && std::mem::take(&mut graph.membership_changed);
		for (&id, f) in &mut self.map {
			if f.planned == frame {
				f.canvas.end_frame(sh, frame);
			} else {
				f.canvas.age_pool(sh, frame);
			}
			if changed {
				let visible = graph.visible.contains(&id);
				if f.on_screen
					&& !visible
					&& let Some(last) = previous
				{
					f.shown = f.shown.max(last);
				}
				f.on_screen = visible;
			}
			if evict && !f.on_screen {
				f.canvas.drop_shadows();
			}
		}
		if let Some(now) = now {
			self.trim(sh, now);
		}
	}

	/// Takes the cache policy of `options`: the budget of the canvases a
	/// window frame did not draw, and the planning threads' count until
	/// they start. Called with every frame's options, so it only copies.
	#[cfg_attr(
		wasm,
		expect(clippy::missing_const_for_fn, reason = "native also sets the planning threads")
	)]
	pub(crate) fn set_options(&mut self, options: &RenderOptions) {
		self.retain = Retention::of(options);
		#[cfg(native)]
		self.planners.set_max(options.planner_lanes);
	}

	/// Between frames, drops the canvases the last window frame did not draw
	/// beyond the most recently drawn within their [`Retention`] at `now`
	/// ([`retained`]), their targets handed to the renderer-wide recycler.
	/// The byte budget is at least what the drawn canvases hold
	/// ([`Retention::budget`]), so the screen switched away from (another
	/// tab's panes) stays warm for switching back. Returns how long until the
	/// oldest left outlives the age (`None`: none is left).
	pub(crate) fn trim(&mut self, sh: &Shared, now: Instant) -> Option<Duration> {
		let shown = self.gather_hidden();
		let keep = retained(now, self.retain.budget(shown), self.retain.age, &mut self.hidden[..]);
		self.drop_hidden(sh, keep, now);
		let oldest = self.hidden[..keep].last()?;
		Some(
			self
				.retain
				.age
				.saturating_sub(now.saturating_duration_since(oldest.shown)),
		)
	}

	/// Between frames, drops every canvas the last window frame did not
	/// draw, whatever its [`Retention`]: the system is short of memory. A
	/// canvas dropped is made again when a frame draws its fragment.
	pub(crate) fn release_hidden(&mut self, sh: &Shared, now: Instant) {
		self.gather_hidden();
		self.drop_hidden(sh, 0, now);
	}

	/// Lists in `hidden` the canvases the last window frame did not draw;
	/// returns the resident bytes of those it drew.
	fn gather_hidden(&mut self) -> u64 {
		let Self { map, hidden, .. } = self;
		hidden.clear();
		let mut shown = 0u64;
		for (&id, f) in map.iter() {
			let bytes = f.canvas.resident_bytes();
			if f.on_screen {
				shown += bytes;
			} else {
				hidden.push(Hidden { id, shown: f.shown, bytes });
			}
		}
		shown
	}

	/// Drops the canvases of `hidden` past its first `keep`, their targets
	/// handed to the renderer-wide recycler.
	fn drop_hidden(&mut self, sh: &Shared, keep: usize, now: Instant) {
		let Self { map, views, hidden, scheduling, .. } = self;
		for h in &hidden[keep..] {
			if let Some(mut f) = map.remove(&h.id) {
				views.remove(h.id);
				// The window graph schedules its nodes' canvases by their
				// edges without looking each up again (a host may trim before
				// the frame that made one ends): it starts over without it.
				if scheduling.graph.nodes.contains_key(&h.id) {
					scheduling.graph.frame = None;
				}
				tracing::debug!(
					id = ?h.id,
					bytes = h.bytes,
					hidden_s = now.saturating_duration_since(h.shown).as_secs_f64(),
					"fragment canvas dropped"
				);
				f.canvas.recycle_into(&sh.recycler);
			}
		}
	}

	/// Draws `fragment` for its id wherever a scene references an older
	/// version, until a newer one is published or the id is removed: a
	/// parent's recording kept while the fragment recorded alone shows it.
	pub(crate) fn publish(&mut self, fragment: &Arc<Fragment>) {
		let newer = self
			.newest
			.get(&fragment.id)
			.is_none_or(|known| known.version < fragment.version);
		if newer {
			let old = self.newest.insert(fragment.id, Arc::clone(fragment));
			let selected = self
				.scheduling
				.spare
				.latest
				.get(&fragment.id)
				.map(Arc::as_ref);
			self
				.repeats
				.published(fragment.id, old.as_deref(), Some(fragment), selected);
			self.scheduling.graph.publications.insert(fragment.id);
		}
	}

	/// What the canvases hold, those the last window frame drew and the
	/// others, and each canvas, most first.
	pub(crate) fn memory(&self) -> (CanvasMemory, CanvasMemory, Vec<FragmentMemory>) {
		let (mut shown, mut hidden) = (CanvasMemory::default(), CanvasMemory::default());
		let mut each: Vec<FragmentMemory> = self
			.map
			.iter()
			.map(|(&id, f)| {
				let bytes = f.canvas.memory();
				if f.on_screen { &mut shown } else { &mut hidden }.add(&bytes);
				FragmentMemory { id, px: f.px, scale: f.scale, on_screen: f.on_screen, bytes }
			})
			.collect();
		each.sort_unstable_by(|a, b| {
			b.bytes
				.total()
				.cmp(&a.bytes.total())
				.then(a.id.get().cmp(&b.id.get()))
		});
		(shown, hidden, each)
	}

	/// Between frames, drops fragment `id`'s canvas, its targets handed to
	/// the renderer-wide recycler, and its published recording.
	pub(crate) fn remove(&mut self, sh: &Shared, id: FragmentId) {
		let Scheduling { graph, spare, .. } = &mut self.scheduling;
		graph.publications.remove(&id);
		let old = self.newest.remove(&id);
		self.repeats.published(id, old.as_deref(), None, None);
		if old.is_some() && spare.latest.contains_key(&id) {
			// Discard the published recording and any recordings it alone
			// reached now, rather than pinning them until another window frame.
			spare.clear_graph();
			graph.root_refs.clear();
			graph.versions_known = false;
		}
		if graph.nodes.contains_key(&id) {
			graph.frame = None;
		}
		if let Some(mut f) = self.map.remove(&id) {
			self.views.remove(id);
			tracing::debug!(?id, bytes = f.canvas.resident_bytes(), "fragment canvas removed");
			f.canvas.recycle_into(&sh.recycler);
		}
	}
}
