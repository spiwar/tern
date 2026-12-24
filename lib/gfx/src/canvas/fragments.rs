//! Fragment canvases: per-fragment planning state, level scheduling and the
//! planning threads that render them in parallel.

use super::*;
use crate::{Size, Vec2, timing::GpuTimer};

mod levels;
#[cfg(native)]
mod planners;
mod repeats;

#[cfg(native)]
pub use planners::*;

/// A fragment's canvas and what it was last planned for.
#[derive(Debug)]
pub struct FragCanvas {
	pub(crate) canvas:      Canvas,
	/// Version of the recording last planned.
	pub(super) version:     u64,
	/// An unchanged public version can switch between inline and shared ink.
	pub(super) realization: u64,
	/// Logical size of the recording last planned.
	pub(super) size:        Size,
	/// Texels per local px of the canvas target.
	pub(super) scale:       f32,
	/// Raster scale the references wanted at the last plan (settle tracking).
	pub(super) ideal:       f32,
	/// Size of the canvas target, device px: its window of the full raster.
	pub(super) px:          [u32; 2],
	/// Where the window lies in the full raster and the texture size it
	/// asks for ([`window_of`]).
	pub(super) window:      Window,
	/// Hash of the image contents the recording draws and of the values of
	/// its layers' slots ([`Self::deps`]).
	pub(super) deps:        u64,
	/// Image and slot epochs at which `deps` was last checked.
	pub(super) dep_epochs:  [u64; 2],
	/// The slots of the layers of the recording `images` was listed for (its
	/// own, not nested ones).
	pub(super) slots:       Vec<crate::SlotId>,
	/// The recording [`Self::deps`] last listed the images of, and
	/// those images (each once, nested recordings' included).
	pub(super) images:      Option<(Weak<Fragment>, Vec<ImageId>)>,
	/// The external render nodes that recording draws (nested recordings'
	/// included): their versions count as its images' contents do.
	#[cfg(feature = "custom-gpu")]
	pub(super) nodes:       Vec<Weak<dyn crate::RenderNode>>,
	/// Every glyph of the last plan found atlas room (else the next frame
	/// plans it again to draw them).
	pub(super) complete:    bool,
	/// Bumped by every plan that changed the canvas's pixels: keys the
	/// minified copies parents cache.
	pub(super) generation:  u64,
	/// When last used by a side render or before it became hidden.
	pub(super) shown:       Instant,
	/// The last window frame drew it ([`Fragments::end_frame`]).
	pub(super) on_screen:   bool,
	/// Last frame that planned it.
	pub(super) planned:     u64,
	/// What parents read of its last plan (`None` before the first).
	pub(super) published:   Option<Arc<Published>>,
	/// What this frame plans it for ([`Fragments::schedule`]).
	pub(super) next:        Option<View>,
	/// Its recording draws deferred rasters or render nodes: it plans on
	/// the caller's thread ([`Canvas::prepare_recording`]).
	pub(super) uploads:     bool,
	/// Commands of the recording it plans this frame.
	pub(super) cmds:        usize,
	/// Last full-plan and replay render times, respectively (ms). A cheap
	/// patch must not overwrite the estimate for the next new recording.
	#[cfg(native)]
	pub(super) cost:        [Option<f64>; 2],
	/// Commands in the recording from which the full-plan time was measured.
	#[cfg(native)]
	pub(super) measured:    usize,
	/// Its last plan left the fragments its recording references out: the
	/// present pass draws them over it ([`Schedule::hoists`]). A frame that
	/// wants it the other way plans it again.
	pub(super) hoists:      bool,
	/// The image half of [`Self::deps`] when last scheduled to plan.
	pub(super) content:     u64,
	/// The image half of [`Self::deps`] as last computed.
	pub(super) images_hash: u64,
	/// This frame it is scheduled for the recording, view and image contents
	/// it last planned: only canvases it composites or its slots changed,
	/// so it may replay that plan ([`Canvas::replay_plan`]).
	pub(super) same:        bool,
	/// The fragments its window draws, as last scheduled.
	pub(super) draws:       Vec<FragmentId>,
	/// What each fragment its last plan drew showed then ([`Shown`]): one
	/// that shows something else since needs it planned again, whichever
	/// frame it changed in ([`Self::composites_stale`]).
	pub(super) composited:  Vec<(FragmentId, Option<Shown>)>,
}

/// What a frame plans of the fragments its scene draws
/// ([`Fragments::schedule`]). [`Fragments::recycle`] takes it back once the
/// frame rendered, so the next one fills the same allocations.
#[derive(Debug, Default)]
pub struct Schedule {
	/// The newest recording of every fragment drawn.
	pub(super) latest:  HashMap<FragmentId, Arc<Fragment>>,
	/// Canvases to plan per dependency level: each canvas in a level after
	/// every canvas it draws that plans too. Levels past the frame's last
	/// are empty (kept for their allocations).
	pub(super) levels:  Vec<Vec<FragmentId>>,
	/// Every canvas to plan, children first: the submission order (less
	/// the canvases [`Fragments::settle`] drops).
	pub(super) order:   Vec<FragmentId>,
	/// Canvases scheduled only because canvases they draw plan, with those
	/// canvases (a range of `waiting`): each plans only when one of them
	/// then shows something it did not draw ([`Fragments::settle`]).
	pub(super) waits:   HashMap<FragmentId, Range<usize>>,
	/// The canvases `waits` names, one run per waiting canvas.
	pub(super) waiting: Vec<FragmentId>,
	/// The final pass composites the scene's top-level fragments
	/// ([`Compose::hoists`], and the scene allowed it): `pieces` in paint
	/// order over the frame's own canvas, which plans without them.
	pub(super) direct:  bool,
	/// The canvases the present pass draws when `direct`.
	pub(super) pieces:  Vec<Piece>,
	/// The fragments among them whose recordings reference others drawn as
	/// pieces of their own: their canvases plan without those (with no
	/// fragment views at all, as every reference of theirs is hoisted).
	pub(super) hoists:  Vec<FragmentId>,
}

impl Schedule {
	/// Queues the atlas misses of every scheduled recording's scene in
	/// placement order, so the first miss walks them all. It doesn't touch
	/// pages or change atlas placement.
	pub(crate) fn queue_rasters(&self, atlas: &mut Atlas) {
		for id in &self.order {
			if let Some(recording) = self.latest.get(id) {
				atlas.queue_scene(&recording.scene);
			}
		}
	}

	/// Takes back the per-frame plan lists without discarding the graph.
	pub(super) fn clear_plans(&mut self) {
		for level in &mut self.levels {
			level.clear();
		}
		self.order.clear();
		self.waits.clear();
		self.waiting.clear();
	}

	/// Discards the graph of a side render or an invalidated window.
	pub(super) fn clear_graph(&mut self) {
		self.latest.clear();
		self.clear_composition();
	}

	pub(super) fn clear_composition(&mut self) {
		self.direct = false;
		self.pieces.clear();
		self.hoists.clear();
	}

	/// The canvases the present pass draws over the frame's own, in paint
	/// order, when it composites the scene's top-level fragments; `None`
	/// when the frame's own canvas composites them.
	pub(crate) fn pieces(&self) -> Option<&[Piece]> {
		self.direct.then_some(&self.pieces[..])
	}
}

/// Working memory of [`Fragments::schedule`]. The full visibility walk uses
/// the first group; the stable window fast path consumes `graph` and `spare`.
#[derive(Debug, Default)]
pub(super) struct Scheduling {
	/// Every fragment the scene reaches, children before their parents.
	pub(super) all:           Vec<FragmentId>,
	/// The fragments being walked ([`post_order`]).
	pub(super) stack:         Vec<FragmentId>,
	/// The fragments walked ([`post_order`]).
	pub(super) visited:       HashSet<FragmentId>,
	/// The scale each fragment's references want and what they show of it.
	pub(super) wanted:        HashMap<FragmentId, (f32, Seen)>,
	/// Ideal scale, raster scale, window and extent of every fragment that
	/// shows.
	pub(super) views:         HashMap<FragmentId, RasterView>,
	/// The fragments each one's window draws: a range of `kid_ids`.
	pub(super) kids:          HashMap<FragmentId, Range<usize>>,
	/// The fragments `kids` names, one run per parent.
	pub(super) kid_ids:       Vec<FragmentId>,
	/// Deduplicates a single parent's `kid_ids` run while walking its
	/// references.
	pub(super) kid_seen:      HashSet<FragmentId>,
	/// The fragments whose references were walked.
	pub(super) done:          HashSet<FragmentId>,
	/// The dependency level of every canvas that plans.
	pub(super) level_of:      HashMap<FragmentId, usize>,
	/// The images listed for a recording so far ([`FragCanvas::deps`]).
	pub(super) image_set:     HashSet<ImageId>,
	/// The slots listed for a recording so far ([`FragCanvas::deps`]).
	pub(super) slot_set:      HashSet<crate::SlotId>,
	/// The clips open around the commands [`Hoisting::walk`] is at.
	pub(super) clips:         Vec<Option<[i32; 4]>>,
	/// The last frame's schedule, with its window's graph still attached.
	pub(super) spare:         Schedule,
	pub(super) graph:         WindowGraph,
	/// Whether the next recycle is taking back a side render's schedule.
	pub(super) side:          bool,
	/// (Command count, ms) of the last independent root hash and root
	/// hash+plan, respectively. A hash-only root is much cheaper.
	#[cfg(native)]
	pub(super) root_cost:     [Option<(usize, f64)>; 2],
	/// Estimated render costs of the current level's read-only canvases.
	#[cfg(native)]
	pub(super) offload_costs: Vec<f64>,
}

/// The exact root frame parameters under which the visibility graph holds.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct GraphFrame {
	pub(super) bounds:  [u32; 4],
	pub(super) scale:   u32,
	pub(super) compose: Compose,
}

/// Ideal scale, raster scale, window and extent of a showing fragment.
pub(super) type RasterView = (f32, f32, Window, [u32; 2]);

/// One showing fragment in the visibility graph. Its edges are already
/// clipped to its window and cut in the full walk's order.
#[derive(Debug)]
pub(super) struct GraphNode {
	pub(super) order:   usize,
	pub(super) view:    RasterView,
	pub(super) hoists:  bool,
	pub(super) kids:    Vec<FragmentId>,
	pub(super) parents: Vec<FragmentId>,
}

/// The reference as recorded, before publications and repeat lowering.
/// Its allocation can expire while the selected recording is still in use.
#[derive(Debug)]
pub(super) struct RootRef {
	id:     FragmentId,
	size:   Size,
	source: Weak<Fragment>,
}

impl RootRef {
	fn new(f: &Arc<Fragment>) -> Self {
		Self { id: f.id, size: f.size, source: Arc::downgrade(f) }
	}
}

/// The visibility of the last window scene and the invalidation inputs
/// that can change it. A version-only publication changes one recording;
/// its waiting ancestors are reached by reverse edges, not by walking
/// the recordings or checking the other visible canvases.
#[derive(Debug, Default)]
pub(super) struct WindowGraph {
	pub(super) versions_known:     bool,
	pub(super) frame:              Option<GraphFrame>,
	pub(super) root_stamp:         u64,
	pub(super) root_layout:        u64,
	pub(super) root_refs:          Vec<RootRef>,
	/// Ids met more than once by discovery and whether their effective arcs
	/// differed. Also marks parents at the depth limit as ambiguous: their
	/// outgoing references were never candidates for version selection.
	pub(super) repeated:           HashMap<FragmentId, bool>,
	pub(super) nodes:              HashMap<FragmentId, GraphNode>,
	/// Membership of the last window plan, even if a side render replaces
	/// `nodes` before the window's draw reaches the present pass.
	pub(super) visible:            HashSet<FragmentId>,
	/// Slot values read by reference visibility, as opposed to pixels alone.
	pub(super) geometry:           HashMap<crate::SlotId, u64>,
	pub(super) epochs:             [u64; 2],
	pub(super) image_users:        HashSet<FragmentId>,
	pub(super) slot_users:         HashSet<FragmentId>,
	#[cfg(feature = "custom-gpu")]
	pub(super) node_users:         HashSet<FragmentId>,
	pub(super) publications:       HashSet<FragmentId>,
	pub(super) retry:              HashSet<FragmentId>,
	/// Reused queues for a delta visit, and whether each queued canvas has
	/// a reason of its own or was only reached by a dependency edge.
	pub(super) check:              HashSet<FragmentId>,
	pub(super) dirty:              HashMap<FragmentId, bool>,
	pub(super) queue:              Vec<FragmentId>,
	pub(super) last_window:        Option<Instant>,
	pub(super) membership_changed: bool,
	#[cfg(test)]
	pub(super) discoveries:        usize,
	#[cfg(test)]
	pub(super) walks:              usize,
	#[cfg(test)]
	pub(super) checked:            usize,
}

/// What the window schedule can keep. Visibility can move (for example
/// during a scroll) while the same recordings still form the same graph.
pub(super) enum ReuseGraph {
	Neither,
	Versions,
	Visibility,
}

impl WindowGraph {
	pub(super) fn remember_root(&mut self, scene: &Scene, inputs: GraphFrame, stable: bool) {
		self.frame = stable.then_some(inputs);
		self.root_stamp = scene.stamp();
		self.root_layout = root_layout(scene);
		if !self.versions_known {
			self.root_refs.clear();
			self.root_refs.extend(scene.fragments().map(RootRef::new));
			self.versions_known = true;
		}
	}

	pub(super) fn read_slots(&mut self, scene: &Scene, slots: &crate::slots::Slots) {
		for &id in scene.slots_to_last_fragment() {
			self.geometry.entry(id).or_insert_with(|| slots.hash(id));
		}
	}

	/// Compares only the root's reference inputs and changed recordings.
	/// Placement changes rewalk visibility, not version/dependency order.
	/// Changed topology or ambiguous version selection starts over.
	pub(super) fn reuse(
		&mut self,
		scene: &Scene,
		inputs: GraphFrame,
		sh: &Shared,
		newest: &HashMap<FragmentId, Arc<Fragment>>,
		repeats: Option<&repeats::RepeatPlan>,
		out: &mut Schedule,
	) -> ReuseGraph {
		if !self.versions_known {
			return ReuseGraph::Neither;
		}
		let stamp = scene.stamp();
		let epochs = [sh.image_epoch, sh.slots.epoch()];
		let visible = self.frame == Some(inputs)
			&& (stamp == self.root_stamp || root_layout(scene) == self.root_layout)
			&& (self.epochs[1] == epochs[1]
				|| self
					.geometry
					.iter()
					.all(|(&id, &hash)| sh.slots.hash(id) == hash));
		self.check.clear();
		self.check.extend(self.retry.drain());
		if self.epochs[0] != epochs[0] {
			self.check.extend(&self.image_users);
		}
		if self.epochs[1] != epochs[1] {
			self.check.extend(&self.slot_users);
		}
		self.epochs = epochs;
		#[cfg(feature = "custom-gpu")]
		self.check.extend(&self.node_users);

		let mut changes = Changes {
			newest,
			repeats,
			latest: &mut out.latest,
			repeated: &self.repeated,
			check: &mut self.check,
			visible,
		};
		if stamp != self.root_stamp {
			let mut roots = scene.fragments();
			for known in &mut self.root_refs {
				let Some(current) = roots.next() else {
					return ReuseGraph::Neither;
				};
				if same_recording(&known.source, current) {
					continue;
				}
				if !changes.reference(known.id, known.size, current, 0) {
					return ReuseGraph::Neither;
				}
				*known = RootRef::new(current);
			}
			if roots.next().is_some() {
				return ReuseGraph::Neither;
			}
			self.root_stamp = stamp;
		}
		for id in self.publications.drain() {
			let Some(old) = changes.latest.get(&id) else {
				continue;
			};
			let raw = &newest[&id];
			if raw.version > old.version && !changes.replace(raw, 0) {
				return ReuseGraph::Neither;
			}
		}
		if changes.visible {
			ReuseGraph::Visibility
		} else {
			ReuseGraph::Versions
		}
	}

	pub(super) fn dependents(&mut self, id: FragmentId, canvas: &FragCanvas) {
		let has_images = canvas
			.images
			.as_ref()
			.is_some_and(|(_, ids)| !ids.is_empty());
		if has_images {
			self.image_users.insert(id);
		} else {
			self.image_users.remove(&id);
		}
		if canvas.slots.is_empty() {
			self.slot_users.remove(&id);
		} else {
			self.slot_users.insert(id);
		}
		#[cfg(feature = "custom-gpu")]
		if canvas.nodes.is_empty() {
			self.node_users.remove(&id);
		} else {
			self.node_users.insert(id);
		}
	}
}

/// In a flat root, the number of ordinary commands in each run is irrelevant
/// once the first reference is on the same side of the hoisting threshold.
/// Layered roots also depend on layer geometry and filter source coverage.
fn root_layout(scene: &Scene) -> u64 {
	use std::hash::Hasher;

	use crate::damage::Feed;

	let mut h = stencil_hash::hasher();
	let Some(first) = scene.fragment_commands().next() else {
		return h.finish();
	};
	let hoist = (first as usize) < HOIST_PREFIX;
	hoist.feed(&mut h);
	let mut read = scene.reader();
	let mut from = 0;
	for &at in scene.structure() {
		if hoist {
			(at == from).feed(&mut h);
		}
		from = at + 1;
		match read(at as usize) {
			(_, Cmd::Fragment { rect, .. }) => {
				h.write_u8(0);
				rect.feed(&mut h);
			},
			(_, Cmd::PushClip(rect, radii)) => {
				h.write_u8(1);
				rect.feed(&mut h);
				radii.is_zero().feed(&mut h);
			},
			(_, Cmd::PushPathClip { .. }) => h.write_u8(2),
			(_, Cmd::PopClip) => h.write_u8(3),
			_ => {
				h.write_u8(4);
				h.write_u64(crate::plan::fragment_layout(scene));
				for at in scene.fragment_commands() {
					if let (owner, Cmd::PushLayer(layer)) = scene.command(at as usize) {
						let layer = owner.data.layer(*layer);
						if let Some((shape, _)) = layer.backdrop_coverage() {
							layer.vibrancy.is_some().feed(&mut h);
							layer.clipped_backdrop_bounds(shape).feed(&mut h);
						}
					}
				}
				return h.finish();
			},
		}
	}
	if hoist {
		(scene.command_count() == from as usize).feed(&mut h);
	}
	h.finish()
}

/// Patch the selected recordings along changed edges only. A parent can be
/// recorded again with new versions of its children without moving any of
/// them. An ambiguous winner or a different edge order requires discovery.
struct Changes<'a> {
	newest:   &'a HashMap<FragmentId, Arc<Fragment>>,
	repeats:  Option<&'a repeats::RepeatPlan>,
	latest:   &'a mut HashMap<FragmentId, Arc<Fragment>>,
	repeated: &'a HashMap<FragmentId, bool>,
	check:    &'a mut HashSet<FragmentId>,
	visible:  bool,
}

impl Changes<'_> {
	fn reference(
		&mut self,
		id: FragmentId,
		size: Size,
		current: &Arc<Fragment>,
		depth: usize,
	) -> bool {
		if current.id != id || depth >= MAX_DEPTH {
			return false;
		}
		// Visibility uses the original size even under a publication.
		self.visible &= same_size(size, current.size);
		let raw = self
			.newest
			.get(&id)
			.filter(|p| p.version > current.version)
			.unwrap_or(current);
		let Some(old) = self.latest.get(&id) else {
			return false;
		};
		if self.repeated.contains_key(&id) && raw.version != old.version {
			// A publication overrides all earlier references, whereas one
			// changed edge alone cannot decide a repeated id's winner.
			if self
				.newest
				.get(&id)
				.is_none_or(|p| p.version != raw.version)
				|| raw.version < old.version
			{
				return false;
			}
		}
		self.replace(raw, depth)
	}

	fn replace(&mut self, raw: &Arc<Fragment>, depth: usize) -> bool {
		let id = raw.id;
		let new = self.repeats.and_then(|r| r.pane(raw)).unwrap_or(raw);
		let old = self
			.latest
			.get_mut(&id)
			.expect("edge has a selected recording");
		if old.version == new.version && old.scene.realization() == new.scene.realization() {
			return true;
		}
		if self.repeated.get(&id) == Some(&true) {
			return false;
		}
		let old = std::mem::replace(old, Arc::clone(new));
		self.check.insert(id);
		self.visible = self.visible && same_fragment_layout(&old, new);
		let mut children = new.scene.fragments();
		for prev in old.scene.fragments() {
			let Some(child) = children.next() else {
				return false;
			};
			if !Arc::ptr_eq(prev, child) && !self.reference(prev.id, prev.size, child, depth + 1) {
				return false;
			}
		}
		children.next().is_none()
	}
}

fn same_size(a: Size, b: Size) -> bool {
	a.w.to_bits() == b.w.to_bits() && a.h.to_bits() == b.h.to_bits()
}

/// Visibility reads structural commands only. Hoisting also distinguishes
/// an empty run of ordinary ink from a nonempty one, and has a prefix limit;
/// neither needs the exact number of glyph runs a recorder emitted.
fn same_fragment_layout(old: &Fragment, new: &Fragment) -> bool {
	if !same_size(old.size, new.size) {
		return false;
	}
	let (a, b) = (&old.scene, &new.scene);
	let (x, y) = (a.fragment_commands().next(), b.fragment_commands().next());
	let (Some(x), Some(y)) = (x, y) else {
		return x == y;
	};
	let hoist = (x as usize) < HOIST_PREFIX;
	if hoist != ((y as usize) < HOIST_PREFIX) {
		return false;
	}
	let (left, right) = if hoist {
		(a.structure(), b.structure())
	} else {
		(a.structure_to_last_fragment(), b.structure_to_last_fragment())
	};
	if left.len() != right.len() {
		return false;
	}
	let (mut read_a, mut read_b) = (a.reader(), b.reader());
	let (mut from_a, mut from_b) = (0, 0);
	for (&i, &j) in left.iter().zip(right) {
		if hoist && (i == from_a) != (j == from_b) {
			return false;
		}
		from_a = i + 1;
		from_b = j + 1;
		let equal = match (read_a(i as usize), read_b(j as usize)) {
			((_, Cmd::Fragment { rect: r, .. }), (_, Cmd::Fragment { rect: s, .. })) => r == s,
			((a, Cmd::PushLayer(x)), (b, Cmd::PushLayer(y))) => a.data.layer(*x) == b.data.layer(*y),
			((_, Cmd::PushClip(r, x)), (_, Cmd::PushClip(s, y))) => {
				r == s && x.is_zero() == y.is_zero()
			},
			((_, Cmd::PopLayer), (_, Cmd::PopLayer))
			| ((_, Cmd::PopClip), (_, Cmd::PopClip))
			| ((_, Cmd::PushPathClip { .. }), (_, Cmd::PushPathClip { .. })) => true,
			_ => false,
		};
		if !equal {
			return false;
		}
	}
	!hoist || (a.command_count() == from_a as usize) == (b.command_count() == from_b as usize)
}

/// The canvases being scheduled, plus the frame inputs their plans consume.
pub(super) struct SchedulingWork<'a> {
	pub(super) sh:     &'a Shared,
	pub(super) device: &'a gpu::Device,
	pub(super) map:    &'a mut HashMap<FragmentId, Box<FragCanvas>>,
	pub(super) born:   &'a mut u64,
	pub(super) scale:  f32,
	pub(super) now:    Option<Instant>,
}

impl Scheduling {
	/// Checks only the invalidated canvases and reaches their waiting
	/// ancestors by reverse edges. Sorting the affected subset in the
	/// original postorder preserves both planning levels and paint order.
	pub(super) fn plan_graph(
		&mut self,
		work: &mut SchedulingWork<'_>,
		out: &mut Schedule,
		full: bool,
	) {
		let Self { graph, level_of, image_set, slot_set, side, all, .. } = self;
		graph.dirty.clear();
		graph.queue.clear();
		#[cfg(test)]
		{
			graph.checked = 0;
		}
		// On a full walk `all` supplies the original construction order.
		// A delta checks only the invalidated set.
		let mut check = std::mem::take(&mut graph.check);
		let all_to_check = if full { &all[..] } else { &[] };
		for id in all_to_check.iter().copied().chain(check.drain()) {
			let Some(node) = graph.nodes.get(&id) else {
				continue;
			};
			#[cfg(test)]
			{
				graph.checked += 1;
			}
			let (ideal, raster, window, px) = node.view;
			let hoists = node.hoists;
			// What it draws changed in frames it did not plan in: its last
			// plan shows that out of date, though nothing it draws plans now.
			let map = &*work.map;
			let stale = map
				.get(&id)
				.is_some_and(|f| f.composites_stale(&node.kids, map));
			let frag = &out.latest[&id];
			let f = work.map.entry(id).or_insert_with(|| {
				*work.born += 1;
				let now = *work.now.get_or_insert_with(Instant::now);
				Box::new(FragCanvas::new(work.device, *work.born, now))
			});
			if *side {
				f.shown = *work.now.get_or_insert_with(Instant::now);
			}
			f.ideal = ideal;
			let deps = f.deps(frag, work.sh, image_set, slot_set);
			graph.dependents(id, f);
			let placed = !f.canvas.damage.full_redraw
				&& f.hoists == hoists
				&& f.version == frag.version
				&& f.realization == frag.scene.realization()
				&& f.size == frag.size
				&& f.scale == raster
				&& f.px == px
				&& f.window.at == window.at
				&& cfg_select! {
					windows => f.window.lcd == window.lcd,
					_ => true,
				}
				&& f.complete;
			#[cfg(windows)]
			if f.window.lcd != window.lcd {
				f.canvas.damage.full_redraw = true;
			}
			let own = !placed || f.deps != deps || stale;
			if own {
				// Only its slots or what it composites changed: it may replay
				// its last plan.
				f.same = placed && f.content == f.images_hash;
				f.content = f.images_hash;
				f.deps = deps;
				graph.dirty.insert(id, true);
				graph.queue.push(id);
			}
		}
		graph.check = check;

		let WindowGraph { nodes, dirty, queue, .. } = graph;
		let mut i = 0;
		while let Some(&id) = queue.get(i) {
			for &parent in &nodes[&id].parents {
				if let std::collections::hash_map::Entry::Vacant(entry) = dirty.entry(parent) {
					entry.insert(false);
					queue.push(parent);
				}
			}
			i += 1;
		}
		if full {
			queue.clear();
			queue.extend(all.iter().filter(|id| dirty.contains_key(*id)));
		} else {
			queue.sort_unstable_by_key(|id| nodes[id].order);
		}

		level_of.clear();
		for &id in queue.iter() {
			let node = &nodes[&id];
			let (_, raster, window, px) = node.view;
			let f = work
				.map
				.get_mut(&id)
				.expect("a showing fragment has a canvas");
			let frag = &out.latest[&id];
			let below = node
				.kids
				.iter()
				.filter_map(|k| level_of.get(k))
				.max()
				.copied();
			if !dirty[&id] {
				debug_assert!(below.is_some(), "a waiting canvas has a scheduled child");
				// Nothing of its own changed: only what it composites.
				f.same = !f.canvas.damage.full_redraw && f.complete;
				let first = out.waiting.len();
				out.waiting
					.extend(node.kids.iter().filter(|k| level_of.contains_key(*k)));
				out.waits.insert(id, first..out.waiting.len());
			}
			f.draws.clear();
			f.draws.extend_from_slice(&node.kids);
			f.version = frag.version;
			f.realization = frag.scene.realization();
			f.size = frag.size;
			f.scale = raster;
			f.px = px;
			f.window = window;
			f.hoists = node.hoists;
			f.cmds = frag.scene.command_count();
			f.next = Some(View {
				px,
				scale: raster,
				device: work.scale,
				clear: Rgba::TRANSPARENT,
				clip: Some(Rect::from_origin_size(Vec2::ZERO, frag.size)),
				window: Some(window),
				drawable: None,
			});
			let level = below.map_or_default(|l| l + 1);
			level_of.insert(id, level);
			if out.levels.len() <= level {
				out.levels.resize_with(level + 1, Vec::new);
			}
			out.levels[level].push(id);
			out.order.push(id);
		}
	}
}

/// What a parent's plan reads of a fragment canvas besides its target's
/// texels ([`Published`]): equal before and after a plan, the plan showed
/// nothing new. The generation stands for the pixels and per-tile hashes:
/// a plan that redraws nothing keeps both (tiles of another count damage
/// the whole frame), and a recreated target redraws in full.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(super) struct Shown {
	pub(super) generation: u64,
	pub(super) size:       Size,
	pub(super) scale:      f32,
	pub(super) at:         [u32; 2],
	pub(super) px:         [u32; 2],
}

impl Shown {
	/// What `f` shows parents now (`None` before its first plan).
	pub(super) fn of(f: &FragCanvas) -> Option<Self> {
		f.published.as_deref().map(Self::published)
	}

	/// The published properties a change of which invalidates parents.
	pub(super) const fn published(p: &Published) -> Self {
		Self {
			generation: p.generation,
			size:       p.size,
			scale:      p.scale,
			at:         p.at,
			px:         p.px,
		}
	}
}

/// The fragment canvases a frame planned, recorded and waiting for
/// submission ([`Fragments::render`], then [`Self::submit`]).
#[derive(Debug, Default)]
pub struct Rendered {
	/// How to open a serial recorder after the last one was cut.
	pub(super) encoding:          Encoding,
	/// The pass starting the frame's GPU timer lap, submitted before every
	/// other recorder ([`GpuTimer::start_pass`]).
	pub(crate) lead:              Option<gpu::Commands>,
	/// Recorders in submission order (children first): each level's worker
	/// recorders after the caller's recorder for the levels below.
	pub(crate) closed:            Vec<gpu::Commands>,
	/// The recorder the canvases rendered on the caller's thread since the
	/// last of `closed` recorded into: left open for the frame's own canvas
	/// ([`Self::take_commands`]), submitted last.
	pub(crate) open:              Option<gpu::Commands>,
	/// What every fragment canvas publishes now that these rendered
	/// ([`Self::take_views`]; `None` when none did).
	pub(super) views:             Option<FragViews>,
	/// The canvases the present pass draws over the frame's own, which
	/// planned without them ([`Schedule::pieces`]); `None` when that canvas
	/// composites every fragment itself.
	pub(crate) pieces:            Option<Vec<Piece>>,
	/// The fragments rendered, children before their parents.
	pub(crate) planned:           Vec<FragmentId>,
	/// Of those, the ones that replayed their last plan
	/// ([`Canvas::replay_plan`]).
	pub(crate) replayed:          u32,
	/// Targets created by the fragment canvases.
	pub(crate) created:           u32,
	/// Backdrop results recomputed by the fragment canvases.
	pub(crate) backdrops:         u32,
	/// Render passes they began.
	pub(crate) passes:            u32,
	/// Of those, [`FrameTimings::filter_passes`](crate::FrameTimings::filter_passes).
	pub(crate) filter_passes:     u32,
	/// Of those, [`FrameTimings::backdrop_passes`](crate::FrameTimings::backdrop_passes).
	pub(crate) backdrop_passes:   u32,
	/// Instanced draws they issued.
	pub(crate) draws:             u32,
	/// A canvas could not write all of its frame streams.
	pub(crate) upload_failed:     bool,
	/// At least one fragment canvas skipped a shader still compiling in
	/// phase 2 this frame.
	#[cfg(native)]
	pub(crate) skipped_pipelines: bool,
	/// The sense rows these canvases and the frame's own wrote, read back
	/// once [`Self::submit`] submitted them ([`crate::sense`]).
	pub(crate) senses:            Vec<crate::sense::SenseBatch>,
}

/// Independent work on the caller's root canvas: its command count,
/// whether this includes planning, and the work itself. Taken once.
pub type CallerWork<'a> = Option<(usize, bool, &'a mut dyn FnMut(&Shared))>;

/// Where the serial recorders of a frame encode their passes.
#[derive(Clone, Copy, Debug, Default)]
pub enum Encoding {
	/// Encode as the canvas records.
	#[default]
	Here,
	/// Record owned calls for the window courier to encode.
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	Ahead,
}

impl Encoding {
	/// Starts an immediate recorder or one the courier will replay.
	pub(crate) fn commands(self, device: &gpu::Device) -> gpu::Commands {
		match self {
			Self::Here => device.commands(),
			#[cfg(any(target_os = "macos", target_os = "ios"))]
			Self::Ahead => device.recorded_commands(),
		}
	}
}

impl Rendered {
	/// What every fragment canvas publishes after [`Fragments::render`], for
	/// the frame's own canvas to composite; `None` when the frame rendered
	/// none (their views are then as before it) or it was taken.
	pub(crate) const fn take_views(&mut self) -> Option<FragViews> {
		self.views.take()
	}

	/// Records the frame's GPU timer start pass, submitted before all its
	/// other recorders ([`GpuTimer::start_pass`]).
	pub(crate) fn start_timing(&mut self, timer: &GpuTimer, device: &gpu::Device) {
		self.lead = timer.start_pass(device, self.encoding);
	}

	/// Submits `commands`, the frame's last recorder (their open one
	/// continued with the frame's own canvas, else that canvas's alone),
	/// after these canvases', then presents `present`, the drawable its last
	/// pass drew the frame into, with that submission. Runs on any thread.
	pub(crate) fn submit(
		self,
		device: &gpu::Device,
		commands: gpu::Commands,
		present: Option<gpu::Drawable>,
	) {
		let Self { lead, closed, open, senses, .. } = self;
		let _span = tracing::trace_span!("submit_passes", present = present.is_some()).entered();
		device.submit(lead.into_iter().chain(closed).chain(open).chain([commands]), present);
		#[cfg(native)]
		if !senses.is_empty() {
			crate::sense::read_back(device, senses);
		}
		#[cfg(wasm)]
		drop(senses);
	}

	/// The recorder the frame's own canvas records into after the fragment
	/// canvases: their open one ([`Self::open`]), else a new one.
	/// [`Self::submit`] submits it.
	pub(crate) fn take_commands(&mut self, device: &gpu::Device) -> gpu::Commands {
		self
			.open
			.take()
			.unwrap_or_else(|| self.encoding.commands(device))
	}

	/// Sets the open recorder, if any, aside as the next in submission: a
	/// level's worker recorders must follow it.
	#[cfg(native)]
	pub(super) fn cut(&mut self) {
		self.closed.extend(self.open.take());
	}
}

/// What [`Canvas::encode`] recorded: render passes begun and instanced draw
/// calls issued, and whether the canvas replayed its last plan
/// ([`Canvas::replay_plan`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct Recorded {
	pub(crate) passes:          u32,
	pub(crate) filter_passes:   u32,
	pub(crate) backdrop_passes: u32,
	pub(crate) draws:           u32,
	pub(crate) replayed:        bool,
	pub(crate) upload_failed:   bool,
}

/// The smallest rect (`[x, y, w, h]`) holding all of `rects`; `None` for
/// none.
pub(super) fn bounds(rects: &[[u32; 4]]) -> Option<[u32; 4]> {
	let (first, rest) = rects.split_first()?;
	let mut lo = [first[0], first[1]];
	let mut hi = [first[0] + first[2], first[1] + first[3]];
	for r in rest {
		lo = [lo[0].min(r[0]), lo[1].min(r[1])];
		hi = [hi[0].max(r[0] + r[2]), hi[1].max(r[1] + r[3])];
	}
	Some([lo[0], lo[1], hi[0] - lo[0], hi[1] - lo[1]])
}

/// Device px a draw's bounds are widened by before [`reaches`] tests them:
/// float rounding of the quad's corners.
pub(super) const REACH_PAD: f32 = 2.0;

/// Whether `draw` can change a pixel of `rect` (`[x, y, w, h]`, device px) in a
/// pass mapped by `g`. Non-finite bounds always reach.
pub(super) fn reaches(draw: &Draw, g: &Globals, rect: [u32; 4]) -> bool {
	bounds_reach(&draw.bounds, g.origin, g.scale, rect)
}

/// Whether the planner could measure `bounds`. Unknown ones reach everything.
pub fn measured(bounds: &Rect) -> bool {
	[bounds.x, bounds.y, bounds.w, bounds.h]
		.iter()
		.all(|v| v.is_finite())
}

/// Whether what lies within `b` (logical px of a surface whose texel 0 is at
/// `origin`, `scale` texels per px) can change a pixel of `rect`, as
/// [`reaches`] tells for a draw with those bounds.
pub fn bounds_reach(b: &Rect, origin: crate::Vec2, scale: f32, rect: [u32; 4]) -> bool {
	if !measured(b) {
		return true;
	}
	let (ox, oy) = (origin.x, origin.y);
	let x0 = (b.x - ox) * scale - REACH_PAD;
	let y0 = (b.y - oy) * scale - REACH_PAD;
	let x1 = (b.right() - ox) * scale + REACH_PAD;
	let y1 = (b.bottom() - oy) * scale + REACH_PAD;
	let [rx, ry, rw, rh] = rect.map(|v| v as f32);
	!(x1 <= rx || y1 <= ry || x0 >= rx + rw || y0 >= ry + rh)
}

/// A canvas a planning worker rendered: its recorder and what it recorded
/// (the render passes it began and draws it issued).
#[cfg(native)]
pub(super) type Encoded = (Option<gpu::Commands>, Recorded);

/// The canvases of the fragments frames draw, by [`FragmentId`]. Canvases a
/// window frame did not draw stay, unplanned, within their [`Retention`]
/// ([`Self::end_frame`], [`Self::trim`]).
#[derive(Debug, Default)]
pub struct Fragments {
	/// Stable allocations: handing a canvas to a planner or rehashing this
	/// table moves only the pointer, not all of its retained plan state.
	pub(super) map:        HashMap<FragmentId, Box<FragCanvas>>,
	/// Persistent published views of every fragment canvas, kept in sync with
	/// [`Self::map`].
	pub(super) views:      FragViews,
	/// Canvases created so far: seeds each new canvas's generations, so a
	/// canvas made again for an id never repeats a generation of the one
	/// dropped before it (parents key their copies by id and generation).
	pub(super) born:       u64,
	/// Recordings published newer than the references scenes may still hold
	/// ([`Self::publish`]): the newest version of their id is drawn.
	pub(super) newest:     HashMap<FragmentId, Arc<Fragment>>,
	/// Late-bound drawings in the last frame's reachable recordings.
	pub(super) repeats:    repeats::RepeatPlan,
	/// Scratch of [`Self::end_frame`]: the canvases the frame did not draw.
	pub(super) hidden:     Vec<Hidden>,
	/// What of those stays ([`Self::set_options`]).
	pub(super) retain:     Retention,
	/// Threads planning the canvases a parallel level hands over.
	#[cfg(native)]
	pub(super) planners:   Planners,
	/// [`Self::schedule`]'s working memory.
	pub(super) scheduling: Scheduling,
	/// Frames that rendered canvases so far ([`Self::epoch`]).
	pub(super) epoch:      u64,
	/// The last frame kept a canvas at a raster scale its references no
	/// longer want ([`Self::settling`]).
	pub(super) settling:   bool,
	/// The thread submitting frames off the caller's
	/// ([`Self::submit_ahead`], [`Self::show_ahead`]).
	#[cfg(native)]
	pub(super) courier:    Courier,
	/// A window frame was submitted on the caller's thread
	/// ([`Self::end_setup`]): the next ones may go through the courier.
	#[cfg(native)]
	pub(super) past_setup: bool,
	/// A frame's passes the courier is submitting ([`Self::submit_ahead`]),
	/// until [`Self::land`].
	#[cfg(native)]
	pub(super) ahead:      Option<Arc<Flight<Outgoing>>>,
}

/// The budget of the canvases the last window frame did not draw
/// ([`retained`]): [`RenderOptions::fragment_retain_bytes`] and
/// [`RenderOptions::fragment_retain_age`].
#[derive(Copy, Clone, Debug)]
pub(super) struct Retention {
	/// Most resident texel bytes ([`Canvas::resident_bytes`]) they keep.
	pub(super) bytes: u64,
	/// Longest one stays undrawn.
	pub(super) age:   Duration,
}

impl Retention {
	/// The budget `options` set.
	pub(super) const fn of(options: &RenderOptions) -> Self {
		Self { bytes: options.fragment_retain_bytes, age: options.fragment_retain_age }
	}

	/// The bytes the hidden canvases keep while the drawn ones hold `shown`:
	/// [`Self::bytes`], or a screenful when that is more. A fixed budget
	/// smaller than one screen of a large window drops the panes of the tab
	/// just switched away from at once (even a single pane's canvas), and
	/// switching back recreates and redraws every one of them in full.
	pub(super) const fn budget(&self, shown: u64) -> u64 {
		if shown > self.bytes {
			shown
		} else {
			self.bytes
		}
	}
}

impl Default for Retention {
	/// [`RenderOptions::default`]'s budget.
	fn default() -> Self {
		Self::of(&RenderOptions::default())
	}
}

/// A fragment canvas the last window frame did not draw ([`retained`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Hidden {
	/// The fragment the canvas draws.
	pub(super) id:    FragmentId,
	/// When a frame last drew it.
	pub(super) shown: Instant,
	/// Its resident texel bytes ([`Canvas::resident_bytes`]).
	pub(super) bytes: u64,
}

/// Orders `hidden` most recently drawn first and returns how many of them
/// are kept at `now`: the longest such prefix holding at most `budget`
/// bytes and no canvas undrawn for more than `max_age`. The rest, the least
/// recently drawn, are dropped.
pub(super) fn retained(
	now: Instant,
	budget: u64,
	max_age: Duration,
	hidden: &mut [Hidden],
) -> usize {
	hidden.sort_unstable_by(|a, b| b.shown.cmp(&a.shown).then(b.id.get().cmp(&a.id.get())));
	let mut bytes = 0u64;
	hidden
		.iter()
		.position(|h| {
			bytes = bytes.saturating_add(h.bytes);
			bytes > budget || now.saturating_duration_since(h.shown) > max_age
		})
		.unwrap_or(hidden.len())
}

/// Records in `latest` the newest recording of every fragment `scene`
/// references, nested ones included (up to [`MAX_DEPTH`] levels).
/// A version [`Fragments::publish`]ed for a referenced id stands for every
/// older one.
pub(super) fn latest_versions(
	scene: &Scene,
	depth: usize,
	published: &HashMap<FragmentId, Arc<Fragment>>,
	realizations: Option<&repeats::RepeatPlan>,
	latest: &mut HashMap<FragmentId, Arc<Fragment>>,
	repeated: &mut HashMap<FragmentId, bool>,
) {
	if depth >= MAX_DEPTH {
		return;
	}
	for fragment in scene.fragments() {
		let fragment = published
			.get(&fragment.id)
			.filter(|newer| newer.version > fragment.version)
			.unwrap_or(fragment);
		let fragment = realizations
			.and_then(|r| r.pane(fragment))
			.unwrap_or(fragment);
		if let Some(f) = latest.get(&fragment.id) {
			*repeated.entry(fragment.id).or_default() |= !Arc::ptr_eq(f, fragment);
			if f.version >= fragment.version {
				continue;
			}
		}
		latest.insert(fragment.id, Arc::clone(fragment));
		if fragment.scene.fragment_commands().len() == 0 {
			continue;
		}
		if depth + 1 == MAX_DEPTH {
			repeated.insert(fragment.id, true);
		} else {
			latest_versions(&fragment.scene, depth + 1, published, realizations, latest, repeated);
		}
	}
}

/// Appends to `order` every fragment reachable from `scene` through the
/// `latest` recordings, children before their parents. References to a
/// fragment being walked (itself or an ancestor) are cut.
pub(super) fn post_order(
	scene: &Scene,
	latest: &HashMap<FragmentId, Arc<Fragment>>,
	stack: &mut Vec<FragmentId>,
	seen: &mut HashSet<FragmentId>,
	order: &mut Vec<FragmentId>,
) {
	if stack.len() >= MAX_DEPTH {
		return;
	}
	for fragment in scene.fragments() {
		let id = fragment.id;
		if stack.contains(&id) {
			continue;
		}
		let Some(frag) = latest.get(&id) else {
			continue;
		};
		if !seen.insert(id) {
			continue;
		}
		if frag.scene.fragment_commands().len() != 0 {
			stack.push(id);
			post_order(&frag.scene, latest, stack, seen, order);
			stack.pop();
		}
		order.push(id);
	}
}

/// Commands of a recording [`Hoisting::walk`] reads looking for its first
/// fragment reference.
pub(super) const HOIST_PREFIX: usize = 64;

/// The device px `v` logical px lies at when that is a whole one at `scale`
/// (within a thousandth), which a 1:1 copy of texels needs.
pub(super) fn whole_px(v: f32, scale: f32) -> Option<i32> {
	let px = v * scale;
	let whole = px.round();
	((px - whole).abs() <= 1e-3 && whole.abs() < 1e7).then_some(whole as i32)
}

/// The part two `[x0, y0, x1, y1]` rects share (empty when an end is not
/// past its start).
pub(super) fn meet(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
	[a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

/// Lists the fragment canvases the present pass can draw itself
/// ([`Fragments::schedule`] with [`Compose::Present`]) instead of the canvas
/// of the scene referencing them compositing them into its own target.
///
/// A scene is composed this way when, from its first fragment reference on,
/// it holds nothing but references, plain clips and layers faded out
/// altogether ([`unseen`]): whatever shows of what it draws itself then lies
/// under every fragment it references, so its canvas without them followed
/// by theirs in recording order paints the same picture. Each
/// reference must draw its fragment 1:1 at a whole device px (the present
/// pass copies texels) outside any layer, under clips that are whole device
/// px rects. A referenced fragment whose recording is composed this way too
/// is hoisted in turn: its canvas (none when it draws nothing itself) is a
/// piece and its references are pieces after it, clipped to its box.
/// Recordings that are not stay one piece, composited by their own canvas.
/// Not attempted: content of the scene after a reference that happens not to
/// overlap it, rounded clips, references inside layers or drawn scaled.
pub(super) struct Hoisting<'a> {
	/// The newest recording of every fragment the frame draws.
	pub(super) latest: &'a HashMap<FragmentId, Arc<Fragment>>,
	/// Device px per logical px of the frame.
	pub(super) scale:  f32,
	/// The fragments being walked: a reference to one of them is cut, as
	/// planning cuts it.
	pub(super) stack:  &'a mut Vec<FragmentId>,
	/// The clips open around the command walked, each with everything
	/// around it (`None`: one of them is no whole device px rect).
	pub(super) clips:  &'a mut Vec<Option<[i32; 4]>>,
	/// The canvases to draw, in paint order.
	pub(super) pieces: &'a mut Vec<Piece>,
	/// The fragments among them whose references became pieces.
	pub(super) hoists: &'a mut Vec<FragmentId>,
}

impl Hoisting<'_> {
	/// Lists the pieces of `scene`, the recording of fragment `me` with the
	/// clip around its reference (`None`: the frame's scene, whose own
	/// canvas the present pass draws first anyway), with its local origin at
	/// device px `at` and its content clipped to `clip`. False, with nothing
	/// listed, when the scene is not composed this way (it references
	/// nothing, or [`Self::commands`] refuses it).
	pub(super) fn walk(
		&mut self,
		scene: &Scene,
		me: Option<(FragmentId, [i32; 4])>,
		at: [i32; 2],
		clip: [i32; 4],
	) -> bool {
		// Looked for among its first commands only: a long recording is a
		// canvas of its own, and is not read again every frame to find out.
		let Some(first) = scene
			.fragment_commands()
			.next()
			.map(|at| at as usize)
			.filter(|&at| at < HOIST_PREFIX)
		else {
			return false;
		};
		let (clips, pieces, hoists) = (self.clips.len(), self.pieces.len(), self.hoists.len());
		let composed = self.commands(scene, first, me, at, clip);
		self.clips.truncate(clips);
		if !composed {
			self.pieces.truncate(pieces);
			self.hoists.truncate(hoists);
		}
		composed
	}

	/// [`Self::walk`] of `cmds`, whose first fragment reference is at
	/// `first`; what it listed is taken back by the caller when it refuses.
	pub(super) fn commands(
		&mut self,
		scene: &Scene,
		first: usize,
		me: Option<(FragmentId, [i32; 4])>,
		at: [i32; 2],
		clip: [i32; 4],
	) -> bool {
		let scale = self.scale;
		let base = self.clips.len();
		// The rect in device px of the frame, when its edges are whole ones.
		let px = |r: &Rect| {
			Some([
				at[0] + whole_px(r.x, scale)?,
				at[1] + whole_px(r.y, scale)?,
				at[0] + whole_px(r.right(), scale)?,
				at[1] + whole_px(r.bottom(), scale)?,
			])
		};
		// What the clips open here leave of `clip`.
		let open = |clips: &[Option<[i32; 4]>]| {
			if clips.len() > base {
				clips.last().copied().flatten()
			} else {
				Some(clip)
			}
		};
		// What the scene draws itself: its canvas keeps it.
		let (mut own, mut layers) = (false, 0_usize);
		for (_, cmd) in scene.commands(0..first) {
			match cmd {
				Cmd::PushClip(rect, radii) => {
					let around = open(&self.clips[..]);
					let inner = px(rect).filter(|_| radii.is_zero());
					self.clips.push(around.zip(inner).map(|(a, b)| meet(a, b)));
				},
				// No rect: nothing is hoisted from under it.
				Cmd::PushPathClip { .. } => self.clips.push(None),
				Cmd::PopClip => {
					if self.clips.len() == base {
						return false;
					}
					self.clips.pop();
				},
				Cmd::PushLayer(_) => {
					layers += 1;
					own = true;
				},
				Cmd::PopLayer => {
					layers = layers.saturating_sub(1);
				},
				_ => own = true,
			}
		}
		if layers != 0 || open(&self.clips[..]).is_none() {
			return false;
		}
		if own && let Some((id, clip)) = me {
			self.pieces.push(Piece { id, at, clip });
			self.hoists.push(id);
		}
		let mut rest = scene.commands(first..scene.command_count());
		while let Some((owner, cmd)) = rest.next() {
			match cmd {
				// A layer faded out altogether paints over no reference. A
				// visible layer, including one referencing a filter image,
				// cannot move those fragment pixels to the present pass.
				Cmd::PushLayer(layer) if unseen(owner.data.layer(*layer)) => {
					let mut depth = 1_usize;
					for (_, inner) in rest.by_ref() {
						match inner {
							Cmd::PushLayer(_) => depth += 1,
							Cmd::PopLayer if depth == 1 => break,
							Cmd::PopLayer => depth -= 1,
							_ => {},
						}
					}
				},
				Cmd::PushClip(rect, radii) => {
					let (Some(around), Some(inner)) = (open(&self.clips[..]), px(rect)) else {
						return false;
					};
					if !radii.is_zero() {
						return false;
					}
					self.clips.push(Some(meet(around, inner)));
				},
				Cmd::PopClip => {
					if self.clips.len() == base {
						return false;
					}
					self.clips.pop();
				},
				Cmd::Fragment { rect, fragment } => {
					let Some(around) = open(&self.clips[..]) else {
						return false;
					};
					let fragment = owner.data.fragment(*fragment);
					let frag = self.latest.get(&fragment.id).unwrap_or(fragment);
					let (w, h) = (frag.size.w, frag.size.h);
					if (rect.w - w).abs() > 1e-3 || (rect.h - h).abs() > 1e-3 {
						return false;
					}
					let (Some(x), Some(y)) = (whole_px(rect.x, scale), whole_px(rect.y, scale)) else {
						return false;
					};
					let at = [at[0] + x, at[1] + y];
					// Its content is clipped to its box, as its canvas is.
					let [bw, bh] = [w, h].map(|v| (v * scale - 1e-3).ceil().clamp(0.0, 1e7) as i32);
					let inside = meet(around, [at[0], at[1], at[0] + bw, at[1] + bh]);
					if inside[2] <= inside[0] || inside[3] <= inside[1] {
						continue;
					}
					if self.stack.len() >= MAX_DEPTH || self.stack.contains(&frag.id) {
						continue;
					}
					let id = frag.id;
					let frag = Arc::clone(frag);
					self.stack.push(id);
					let hoisted = self.walk(&frag.scene, Some((id, around)), at, inside);
					self.stack.pop();
					if !hoisted {
						// A handful of blits can dissolve a whole parent canvas.
						// The present pass draws each separately, though: keep a
						// long run of one texture in its parent, where it instances.
						if self
							.pieces
							.last_chunk::<4>()
							.is_some_and(|run| run.iter().all(|p| p.id == id))
						{
							return false;
						}
						self.pieces.push(Piece { id, at, clip: around });
					}
				},
				_ => return false,
			}
		}
		true
	}
}

/// Whether `layer` shows nothing whatever it holds: its own opacity is zero
/// for good (no value slot fades it in while compositing), it filters no
/// backdrop, and transparent pixels do not change the destination.
pub(super) fn unseen(layer: &crate::Layer) -> bool {
	layer.opacity <= 0.0
		&& layer.slot.is_none()
		&& layer.backdrop.is_empty()
		&& !layer.blend.clears_transparent()
}

impl FragCanvas {
	/// Hash of the image contents, animated slots and custom nodes the
	/// recording draws. Images are listed once per recording and hashed
	/// only when their epoch changes. Custom nodes report versions directly.
	/// `image_set` and `slot_set` are scratch for a new listing.
	pub(super) fn deps(
		&mut self,
		recording: &Arc<Fragment>,
		sh: &Shared,
		image_set: &mut HashSet<ImageId>,
		slot_set: &mut HashSet<crate::SlotId>,
	) -> u64 {
		let slots = &sh.slots;
		let epochs = [sh.image_epoch, slots.epoch()];
		let same = self
			.images
			.as_ref()
			.is_some_and(|(r, _)| same_recording(r, recording));
		let has_nodes = {
			#[cfg(feature = "custom-gpu")]
			{
				!self.nodes.is_empty()
			}
			#[cfg(not(feature = "custom-gpu"))]
			{
				false
			}
		};
		let images_changed = self.dep_epochs[0] != epochs[0]
			&& self.images.as_ref().is_some_and(|(_, ids)| !ids.is_empty());
		let slots_changed = self.dep_epochs[1] != epochs[1] && !self.slots.is_empty();
		self.dep_epochs = epochs;
		if same && !images_changed && !slots_changed && !has_nodes {
			return self.deps;
		}
		if !same {
			let (listed, ids) = self.images.get_or_insert_with(|| (Weak::new(), Vec::new()));
			*listed = Arc::downgrade(recording);
			image_set.clear();
			ids.clear();
			ids.extend(
				recording
					.scene
					.image_dependencies()
					.filter(|id| image_set.insert(*id)),
			);
			slot_set.clear();
			self.slots.clear();
			self.slots.extend(
				recording
					.scene
					.own_slots()
					.filter(|id| slot_set.insert(*id)),
			);
			#[cfg(feature = "custom-gpu")]
			{
				self.nodes.clear();
				crate::node::collect(&recording.scene, &mut self.nodes);
			}
		}
		// The nodes' versions (0 without any) seed the images' hash.
		#[cfg(feature = "custom-gpu")]
		let seed = crate::node::versions(&self.nodes);
		#[cfg(not(feature = "custom-gpu"))]
		let seed = 0;
		let h = self.images.as_ref().map_or(seed, |(_, ids)| {
			ids.iter()
				.fold(seed, |h, &id| crate::damage::mix(h, crate::damage::image_hash(&sh.images, id)))
		});
		self.images_hash = h;
		self
			.slots
			.iter()
			.fold(h, |h, &id| crate::damage::mix(h, slots.hash(id)))
	}

	/// A canvas never planned, the `born`-th made: its generations start at
	/// `born << 32`, apart from every earlier canvas's.
	pub(super) fn new(device: &gpu::Device, born: u64, now: Instant) -> Self {
		Self {
			canvas: Canvas::new(device),
			version: 0,
			realization: 0,
			size: Size::from([0.0; 2]),
			scale: 0.0,
			ideal: 0.0,
			px: [0; 2],
			window: Window {
				at:                  [0; 2],
				cap:                 [0; 2],
				#[cfg(windows)]
				lcd:                 false,
			},
			deps: 0,
			dep_epochs: [0; 2],
			slots: Vec::new(),
			images: None,
			#[cfg(feature = "custom-gpu")]
			nodes: Vec::new(),
			complete: true,
			generation: born << 32,
			shown: now,
			on_screen: false,
			planned: 0,
			published: None,
			next: None,
			uploads: false,
			cmds: 0,
			#[cfg(native)]
			cost: [None; 2],
			#[cfg(native)]
			measured: 0,
			hoists: false,
			content: 0,
			images_hash: 0,
			same: false,
			draws: Vec::new(),
			composited: Vec::new(),
		}
	}

	/// Whether one of `kids` (fragments its window draws) shows parents
	/// something else than when this canvas's last plan drew it, or that plan
	/// drew none of it: the canvas then shows it out of date, whatever frame
	/// it changed in, one this canvas did not plan in included (a side render
	/// after window frames whose present pass drew it as a piece, or the
	/// reverse).
	pub(super) fn composites_stale(
		&self,
		kids: &[FragmentId],
		map: &HashMap<FragmentId, Box<Self>>,
	) -> bool {
		// Fast path: `composited` is usually recorded in the same order as
		// `kids`.
		if self.composited.len() == kids.len()
			&& self
				.composited
				.iter()
				.zip(kids)
				.all(|((id, _), kid)| id == kid)
		{
			return self
				.composited
				.iter()
				.any(|&(kid, then)| map.get(&kid).and_then(|f| Shown::of(f)) != then);
		}
		kids.iter().any(|kid| {
			let now = map.get(kid).and_then(|f| Shown::of(f));
			self
				.composited
				.iter()
				.find(|(id, _)| id == kid)
				.is_none_or(|&(_, then)| then != now)
		})
	}

	/// Estimated render time in ms. Use the measured full plan for recordings
	/// of the same size, not the cold command rate. For a different size,
	/// scale only the command-dependent part of the measurement; keep any
	/// fixed cost above the cold rate (uploading or opening a recorder).
	#[cfg(native)]
	pub(super) fn estimate(&self) -> f64 {
		if self.same
			&& !self.canvas.damage.full_redraw
			&& let Some(ms) = self.cost[1]
		{
			return ms;
		}
		work_ms(self.cost[0].map(|ms| (self.measured, ms)), self.cmds)
	}

	/// Plans this canvas for its scheduled view, uploads and records it into
	/// `commands`, and publishes the result for parents. The upload is
	/// skipped when the plan encodes nothing. Returns what it recorded and,
	/// on native, saves the time for the scheduler's next estimate.
	pub(super) fn render(
		&mut self,
		sh: &mut Access<'_>,
		device: &gpu::Device,
		frags: &FragViews,
		id: FragmentId,
		recording: &Fragment,
		(encoder, commands): (Encoding, &mut Option<gpu::Commands>),
	) -> Recorded {
		#[cfg(native)]
		let start = web_time::Instant::now();
		let _span = tracing::trace_span!("fragment_canvas", commands = self.cmds).entered();
		let view = self.next.take().unwrap_or_else(|| View {
			px:       self.px,
			scale:    self.scale,
			device:   self.scale,
			clear:    Rgba::TRANSPARENT,
			clip:     Some(Rect::from_origin_size(Vec2::ZERO, self.size)),
			window:   Some(self.window),
			drawable: None,
		});
		let canvas = &mut self.canvas;
		// Only what it composites or its slots changed: patching the last
		// plan is all a new one would change.
		let replayed = self.same && canvas.replay_plan(sh, device, frags, &recording.scene, view);
		if !replayed {
			canvas.prepare_hashes(sh, &recording.scene, Some(self.deps));
			canvas.plan(sh, device, frags, Some(id), &recording.scene, view);
			self.planned = sh.frame;
		}
		let Some(encode) = canvas.upload_fragment(sh, replayed) else {
			canvas.abandon_plan(sh.frame);
			self.planned = sh.frame;
			self.complete = false;
			self.published = None;
			return Recorded { upload_failed: true, ..Recorded::default() };
		};
		self.complete = canvas.bufs.missing == 0;
		// A moved window's new target is new pixels too, whatever it redraws.
		let changed = canvas.damage.redraw.as_ref().is_none_or(|r| !r.is_empty())
			|| canvas.frame.shift.is_some();
		if changed {
			self.generation += 1;
		}
		// Replay keeps the target, geometry and draw list. With no damaged
		// tiles it can keep the published bindings and hashes verbatim.
		if changed || !replayed {
			self.published = canvas.frame.frame_target.as_ref().map(|t| {
				#[cfg_attr(
					wasm,
					expect(
						clippy::arc_with_non_send_sync,
						reason = "wasm GPU handles are not Send; the browser runs one thread"
					)
				)]
				Arc::new(Published {
					size:       self.size,
					scale:      self.scale,
					at:         self.window.at,
					px:         self.px,
					dims:       [t.w, t.h],
					generation: self.generation,
					tiles:      canvas.damage.tiles.clone(),
					bind:       t.bind.clone(),
					blank:      canvas.blank(),
				})
			});
		}
		let mut recorded = if encode {
			let commands = commands.get_or_insert_with(|| encoder.commands(device));
			canvas.encode(Env { sh, frags }, commands)
		} else {
			Recorded::default()
		};
		recorded.replayed = replayed;
		#[cfg(native)]
		{
			self.cost[usize::from(replayed)] = Some(ms_since(start));
			if !replayed {
				self.measured = self.cmds;
			}
		}
		recorded
	}

	/// [`Self::render`] into a recorder of its own. Returns the recorder and
	/// what it recorded.
	#[cfg(native)]
	pub(super) fn render_alone(
		&mut self,
		sh: &mut Access<'_>,
		device: &gpu::Device,
		frags: &FragViews,
		id: FragmentId,
		recording: &Fragment,
		encoding: Encoding,
	) -> Encoded {
		let mut commands = None;
		let recorded = self.render(sh, device, frags, id, recording, (encoding, &mut commands));
		(commands, recorded)
	}
}

/// Milliseconds since `start`.
#[cfg(native)]
pub(super) fn ms_since(start: web_time::Instant) -> f64 {
	start.elapsed().as_secs_f64() * 1000.0
}

/// Estimated work for `commands`, from a measured recording of the same
/// kind when available. Model at most the cold command rate as variable;
/// the rest of the measurement is the fixed cost of processing the canvas.
#[cfg(native)]
fn work_ms(last: Option<(usize, f64)>, commands: usize) -> f64 {
	match last {
		Some((n, ms)) if n == commands => ms,
		Some((n, ms)) => {
			let per_cmd = (ms / n.max(1) as f64).min(CMD_MS);
			(ms + (commands as f64 - n as f64) * per_cmd).max(0.0)
		},
		None => commands as f64 * CMD_MS,
	}
}

/// Exclusive ends of the contiguous batches to send to `workers`, leaving
/// a final batch for the caller. Balance the estimated render costs (ms),
/// not the number of canvases: several can be worth sending as a batch even
/// when no individual canvas would pay for the handoff. Empty when the
/// caller could not hide the longest worker batch, or a worker batch
/// would not pay for the estimated wake latency `wake` with margin.
#[cfg(native)]
pub(super) fn offload(costs: &[f64], workers: usize, wake: f64) -> SmallVec<[usize; 4]> {
	let mut cuts = SmallVec::new();
	if costs.len() < 2 || workers == 0 {
		return cuts;
	}
	let total: f64 = costs.iter().sum();
	let minimum = wake * 1.25;
	if !total.is_finite() || total < 2.0 * minimum {
		return cuts;
	}
	let batches = ((total / minimum) as usize)
		.min(workers.saturating_add(1))
		.min(costs.len());
	let mut at = 0;
	let mut remaining = total;
	let slack = total * f64::EPSILON;
	for left in (1..batches).rev() {
		// Discount the late start when dividing the work. Keep enough work
		// remaining for the caller without prematurely starving idle workers.
		let target = ((remaining - wake) / (left + 1) as f64).max(minimum);
		let limit = (remaining - minimum).min(remaining * 0.5) + slack;
		let mut load = costs[at];
		if load > limit {
			break;
		}
		at += 1;
		while at < costs.len() - 1
			&& load + costs[at] <= limit
			&& (load < minimum || (load < target && costs[at] < 2.0 * (target - load)))
		{
			load += costs[at];
			at += 1;
		}
		if load < minimum || at == costs.len() {
			break;
		}
		cuts.push(at);
		remaining -= load;
	}
	cuts
}

/// Planning threads a level can hand canvases to ([`Planners`]): one less
/// than the available parallelism (the caller's thread renders too), at
/// most `max` ([`RenderOptions::planner_lanes`]) and at least one. The
/// parallelism is read once: the query is a syscall (cgroup files on
/// Linux), and the planners it sizes do not grow either.
#[cfg(native)]
pub(super) fn lanes(max: usize) -> usize {
	static PARALLELISM: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
		std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
	});
	PARALLELISM.saturating_sub(1).clamp(1, max.max(1))
}

/// The fraction of the device scale from which a fragment canvas stays at
/// device scale: a small transform (a phone's card shrunk beside its drawer)
/// samples the full-size raster, slightly minified, instead of rasterizing
/// every pane and its glyphs again at a new scale on the way in and out.
pub(super) const NEAR_DEVICE: f32 = 0.8;

/// How many times the device scale a magnified fragment canvas rasters at
/// most: a pane drawn zoomed in (a plane of cards the user zooms into)
/// keeps its glyphs crisp up to twice its size, past which its raster is
/// magnified. Only the window that shows is rastered ([`window_of`]), so a
/// zoomed-in pane costs the texels the screen shows of it.
pub(super) const MAX_MAGNIFY: f32 = 2.0;

/// Raster scale and full raster size (the target holds a window of it,
/// [`window_of`]) of a fragment canvas whose references want
/// `wanted` texels per local px this frame, at most [`MAX_MAGNIFY`] times
/// the frame's `device` scale, and device scale from [`NEAR_DEVICE`] up to
/// it. While the wanted scale moves the canvas keeps its raster through a
/// mild shrink or a smaller growth (else 1/8-octave steps), like layers the
/// UI holds in motion ([`crate::raster_scale`]); once it rests it gets the
/// exact scale. `None` when the fragment has no area or no reference shows
/// it.
pub(super) fn raster_of(
	prev: Option<(f32, f32)>,
	wanted: f32,
	device: f32,
	size: stencil_math::Size,
	max: f32,
) -> Option<(f32, f32, [u32; 2])> {
	let (w, h) = (size.w, size.h);
	if !(wanted.is_finite() && wanted > 0.0 && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
	{
		return None;
	}
	let ideal = wanted.min(device * MAX_MAGNIFY);
	let ideal = if (device * NEAR_DEVICE..=device).contains(&ideal) {
		device
	} else {
		ideal
	};
	let near = |a: f32, b: f32| (a - b).abs() <= b * 1e-4;
	let prev = prev.filter(|&(_, raster)| raster > 0.0);
	let settled = prev.is_none_or(|(before, _)| near(before, ideal));
	let scale = crate::raster_scale(ideal, device, prev.map(|(_, raster)| raster), settled);
	let fit = (max / w).min(max / h);
	let scale = scale.min(device * MAX_MAGNIFY).min(fit);
	let px = [
		((w * scale).ceil() as u32).clamp(1, max as u32),
		((h * scale).ceil() as u32).clamp(1, max as u32),
	];
	Some((ideal, scale, px))
}

/// Texels a fragment canvas's window reaches past what shows of it on each
/// side ([`window_of`]): a reference scrolled by less keeps the window and
/// plans nothing.
pub(super) const WINDOW_MARGIN: u32 = 2 * crate::damage::TILE;

/// A hash no damage tile shows: the tiles a moved window must redraw get it
/// ([`moved_tiles`]).
pub(super) const STALE_TILE: u64 = u64::MAX;

/// What a frame's references show of a fragment ([`Fragments::schedule`]),
/// local px.
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct Seen {
	/// Union of what each shows: the visible rect around it (its clips'
	/// bounds) within the fragment.
	pub(super) shown:     Option<Rect>,
	/// Size of the largest visible rect around one, unclipped: what the
	/// clips could show of the fragment scrolled under them.
	pub(super) reach:     Size,
	/// One or more references resample or filter this raster.
	#[cfg(windows)]
	pub(super) resampled: bool,
}

impl Seen {
	/// Adds a reference to a fragment of `size` whose visible rect, mapped
	/// into the fragment, is `visible`.
	pub(super) fn add(&mut self, visible: Rect, size: stencil_math::Size) {
		self.reach = self.reach.max(visible.size());
		let shown = visible.intersect(&Rect::from_origin_size(Vec2::ZERO, size));
		if !shown.is_empty() {
			self.shown = Some(self.shown.map_or(shown, |s| s.union(&shown)));
		}
	}
}

/// The window of a fragment canvas rastering `full` texels at `scale`
/// texels per local px, whose references show `seen`, with its extent: on
/// each axis what shows (and a texel around it, for anti-aliased clip
/// edges) grown by [`WINDOW_MARGIN`] onto whole damage tiles, within the
/// raster. `prev`, the window last planned at this scale with its extent,
/// keeps its origin while it holds what shows, and carries its extent
/// along when it moves. Extent and texture capacity can stay one overscan
/// step above what the references currently need, so small changes don't
/// toggle sizes, but a much larger window (e.g. a capture of the whole
/// fragment) shrinks again. Only the extent is clipped to the raster after
/// a small shrink; unused texture space needn't be drawn.
pub(super) fn window_of(
	prev: Option<(Window, [u32; 2])>,
	seen: Seen,
	scale: f32,
	full: [u32; 2],
) -> (Window, [u32; 2]) {
	let t = crate::damage::TILE;
	let (mut at, mut px, mut cap) = ([0; 2], [0; 2], [0; 2]);
	for axis in 0..2 {
		let f = full[axis].max(1);
		let (lo, hi) = match seen.shown {
			Some(r) if axis == 0 => (r.x, r.right()),
			Some(r) => (r.y, r.bottom()),
			None => (0.0, f32::INFINITY),
		};
		// Float to int casts saturate (NaN to 0).
		let n0 = ((lo * scale).floor() as u32).saturating_sub(1).min(f - 1);
		let n1 = ((hi * scale).ceil() as u32)
			.saturating_add(1)
			.clamp(n0 + 1, f);
		let a = n0.saturating_sub(WINDOW_MARGIN) / t * t;
		let b = n1
			.saturating_add(WINDOW_MARGIN)
			.div_ceil(t)
			.saturating_mul(t)
			.min(f);
		let step = 2 * WINDOW_MARGIN;
		let reach = ((seen.reach.to_array()[axis] * scale).ceil() as u32).saturating_add(2);
		let wanted = reach
			.saturating_add(2 * (WINDOW_MARGIN + t))
			.div_ceil(step)
			.saturating_mul(step);
		// Compare before clipping the capacity to the current raster:
		// content can temporarily end inside a window without affecting
		// the space the same references will need when it grows again.
		let limit = wanted.max(b - a).saturating_add(step);
		let last = prev.filter(|(_, e)| e[axis] <= limit);
		let kept = last
			.map(|(w, e)| (w.at[axis], w.at[axis].saturating_add(e[axis])))
			.filter(|&(a, b)| a <= n0 && n1 <= b && b <= f);
		let (a, b) = kept.unwrap_or_else(|| {
			let extent = last.map_or(0, |(_, e)| e[axis]).min(f);
			let end = a
				.saturating_add(extent)
				.div_ceil(t)
				.saturating_mul(t)
				.min(f);
			let b = b.max(end);
			// At the end of the raster, keep the extent by extending
			// left instead of right. The origin remains tile-aligned.
			(a.min(b.saturating_sub(extent) / t * t), b)
		});
		at[axis] = a;
		px[axis] = b - a;
		let prior_cap = prev.map_or(0, |(w, _)| w.cap[axis]);
		cap[axis] = wanted.min(f).max(b - a);
		if prior_cap <= limit {
			cap[axis] = cap[axis].max(prior_cap);
		}
	}
	(
		Window {
			at,
			cap,
			#[cfg(windows)]
			lcd: !seen.resampled,
		},
		px,
	)
}

/// Fills `out` with the starting hashes for window `to` (`[x, y, w, h]`
/// texels of its full raster). A tile held entirely by `from` keeps its
/// old hash from `prev`; others get [`STALE_TILE`], so damage redraws them.
/// Returns false without writing when the origins are not a whole number
/// of tiles apart or `prev` does not match `from`'s tile count.
pub(super) fn moved_tiles(prev: &[u64], from: [u32; 4], to: [u32; 4], out: &mut Vec<u64>) -> bool {
	let t = crate::damage::TILE;
	let [fx, fy, fw, fh] = from;
	let [tx, ty, tw, th] = to;
	if !fx.abs_diff(tx).is_multiple_of(t) || !fy.abs_diff(ty).is_multiple_of(t) {
		return false;
	}
	let fnx = fw.div_ceil(t) as usize;
	if prev.len() != fnx * fh.div_ceil(t) as usize {
		return false;
	}
	let (nx, ny) = (tw.div_ceil(t), th.div_ceil(t));
	out.clear();
	out.reserve(nx as usize * ny as usize);
	for j in 0..ny {
		let y0 = ty + j * t;
		let y1 = (y0 + t).min(ty + th);
		for i in 0..nx {
			let x0 = tx + i * t;
			let x1 = (x0 + t).min(tx + tw);
			let held = x0 >= fx && y0 >= fy && x1 <= fx + fw && y1 <= fy + fh;
			out.push(if held {
				prev[((y0 - fy) / t) as usize * fnx + ((x0 - fx) / t) as usize]
			} else {
				STALE_TILE
			});
		}
	}
	true
}

/// The texels windows `a` and `b` (`[x, y, w, h]` of one full raster)
/// share: where they start in `a`, in `b`, and their extent; `None` when
/// they share none.
pub(super) fn overlap(a: [u32; 4], b: [u32; 4]) -> Option<([u32; 2], [u32; 2], [u32; 2])> {
	let x0 = a[0].max(b[0]);
	let y0 = a[1].max(b[1]);
	let x1 = (a[0] + a[2]).min(b[0] + b[2]);
	let y1 = (a[1] + a[3]).min(b[1] + b[3]);
	(x1 > x0 && y1 > y0)
		.then(|| ([x0 - a[0], y0 - a[1]], [x0 - b[0], y0 - b[1]], [x1 - x0, y1 - y0]))
}
