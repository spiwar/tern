//! `main`'s blocks as engine virtual items, grouped in units ([`Blocks`]):
//! reconciling the regions, estimating unmounted blocks' extents and
//! mounting the window (see the module docs).

use stencil_ui::ItemSelection;

use super::*;

/// Draws region `id` (`main`, `dock` or `layer`) into its element; true
/// when the DOM changed.
///
/// `main` keeps its [`Blocks`] in step with the document rather than
/// walking every block: it mounts the blocks the engine wants
/// ([`mount_main`]), a streaming frame restamps the blocks stamped since the
/// last, and the work fold and thought chains are found again only when
/// what they read of a block ([`decor_sig`]) changed, marked again when
/// that or the blocks mounted changed. The units the fold groups the
/// blocks into follow it before the window mounts ([`regroup`]). After a
/// `reflow` (width, spacing or look) the blocks never laid out are
/// estimated again.
pub(super) fn sync_region(cx: &mut Cx<'_>, id: &str, el: NodeId, reflow: bool) -> bool {
	let doc = cx.doc();
	let Some(node) = doc.get(id) else {
		if let Some(m) = cx.st.nodes.remove(id) {
			for kid in m.kids {
				release(cx.ui, cx.st, cx.surface.doc(), &kid, id);
			}
		}
		if id == "main" {
			for head in std::mem::take(&mut cx.st.transcript.folds).into_values() {
				head.remove(cx.ui, cx.st);
			}
			cx.st.transcript.fold_index = fold::Index::default();
			cx.st.transcript.fold_arriving.clear();
			cx.st.transcript.fold_scan = fold::Scan::default();
			cx.st.transcript.fold_stats = fold::Stats::default();
			cx.st.transcript.fold_touched.clear();
			cx.st.transcript.rail_lens.clear();
			cx.st.transcript.rail_seats.clear();
			cx.st.transcript.rail_tail.clear();
			cx.st.transcript.thoughts.clear();
			for (_, (cold, _)) in cx.st.transcript.blocks.cold_els.drain() {
				cx.ui.remove(cold);
			}
			cx.st.transcript.blocks = Blocks::new();
			cx.st.transcript.fill = Filling::default();
			cx.ui.remove_class(el, "sf-filling");
			cx.ui.clear_items(el);
		}
		return true;
	};
	let (key, mut m) = cx
		.st
		.nodes
		.remove_entry(id)
		.unwrap_or_else(|| (id.to_owned().into(), Mounted::new(node, el, doc.birth_epoch(node))));
	let force = cx.st.look.force;
	let epoch = doc.node_epoch(node);
	let subtree = doc.subtree_epoch(node);
	let stale = force || m.subtree != Some(subtree);
	if m.version != Some(epoch) || force {
		// The region keeps its element even if the program replaced its root.
		m.kind = node.kind();
		let p = Props(node.props());
		set_attr_opt(cx.ui, el, "data-role", p.str("role"));
	}
	if id != "main" {
		reconcile(cx, node, &mut m, el);
		m.version = Some(epoch);
		m.subtree = Some(subtree);
		cx.st.nodes.insert(key, m);
		return true;
	}
	// Another paging (a chunk loaded or evicted, paging begun or over)
	// takes the cold chunks and the units anew.
	let paging = cx.surface.paged().map(|p| p.revision);
	if cx.st.transcript.blocks.paging != paging {
		if paging.is_some() && cx.st.transcript.blocks.paging.is_none() {
			let view = Rc::downgrade(cx.rc);
			stencil_termview::PagedCopy::bind(cx.ui, el, move |ui| {
				view.upgrade().is_some_and(|view| {
					let st = view.borrow();
					!selected_cold(ui, el, &st.transcript.blocks.cold).is_empty()
				})
			});
		} else if paging.is_none() {
			cx.ui.take_state::<stencil_termview::PagedCopy>(el);
		}
		cx.st.transcript.blocks.paging = paging;
		cx.st.transcript.blocks.regroup = true;
	}
	let b = &cx.st.transcript.blocks;
	let mut decor = b.dirty_from.is_some();
	// A window-only update can use the existing item model and estimates.
	let fresh = (reflow || force || b.version != Some(epoch) || b.subtree != Some(subtree))
		&& blocks(cx, node, reflow, &mut decor);
	// Find the work fold's runs before the window mounts, so a block of a
	// folded step takes no room, mounting as a lightweight stub or joining
	// the unit before it.
	if decor {
		thoughts::sync_tail(cx, node);
		fold::rescan(cx, node);
	}
	let regrouped = (fresh || cx.st.transcript.blocks.regroup) && regroup(cx, node, fresh);
	if reflow || fresh {
		rewrap(cx, node);
	}
	estimate_unfolded(cx);
	// A new child list or new units leave the engine's window as of the old
	// ones: the units mounted, followed to where they are now, stay until
	// the next layout says what it wants.
	let wanted = if fresh || regrouped {
		cx.ui.mounted_items(el)
	} else {
		cx.ui.wanted_items(el)
	};
	let unfolded = std::mem::take(&mut cx.st.transcript.blocks.unfolded);
	let mut changed = Vec::new();
	// A reflow can update estimates without changing the last layout's
	// window, held items or copied selection yet.
	let mount =
		!reflow || stale || fresh || regrouped || decor || unfolded || cx.ui.items_pending(el);
	let mut mounted = mount && mount_main(cx, node, &mut m, wanted, &mut changed);
	if decor || mounted || force {
		mark_transcript(cx, &m.kids);
	}
	m.version = Some(epoch);
	m.subtree = Some(subtree);
	cx.st.nodes.insert(key, m);
	// Blocks mounted, unmounted or drawn anew take the marks again; the
	// runs and chains are found again only when what they read changed.
	if decor || mounted || unfolded || force {
		fold::sync(cx, el, &changed, unfolded);
		thoughts::sync(cx, node, decor);
		estimate_unfolded(cx);
	}
	// Seating the runs can change their units (a line leaving at once): the
	// items and the window follow in this sync.
	if cx.st.transcript.blocks.regroup
		&& regroup(cx, node, false)
		&& let Some((key, mut m)) = cx.st.nodes.remove_entry(id)
	{
		changed.clear();
		let wanted = cx.ui.mounted_items(el);
		let again = mount_main(cx, node, &mut m, wanted, &mut changed);
		if again {
			mark_transcript(cx, &m.kids);
		}
		cx.st.nodes.insert(key, m);
		if again {
			fold::sync(cx, el, &changed, false);
			thoughts::sync(cx, node, false);
		}
		mounted |= again;
	}
	stale || mounted || unfolded
}

/// A toast has an empty element in the virtual window, but no place in the
/// transcript. Pair the two usage rows across any number of such notices.
fn mark_transcript(cx: &mut Cx<'_>, kids: &[String]) {
	let doc = cx.doc();
	let mut reply = None;
	for id in kids {
		let Some(node) = doc.get(id) else { continue };
		if node.kind() == Kind::Toast || Props(node.props()).flag("hidden") {
			continue;
		}
		let el = cx.st.nodes[id].el;
		let metrics = node.kind() == Kind::Col
			&& doc
				.children(node)
				.next()
				.is_some_and(|row| row.role() == Some("omp.usage.turn"));
		if let Some(answer) = reply.take() {
			cx.ui.toggle_class(answer, "sf-with-metrics", metrics);
			cx.ui.toggle_class(el, "sf-under-reply", metrics);
		} else if metrics {
			cx.ui.remove_class(el, "sf-under-reply");
		}
		if node.role() == Some("omp.assistant") && doc.children(node).any(fold::footer) {
			reply = Some(el);
		}
	}
	if let Some(answer) = reply {
		cx.ui.remove_class(answer, "sf-with-metrics");
	}
}

impl Blocks {
	/// Updates `main`'s block `id`'s folded status in `region`'s virtual
	/// item model (as its unit's first block) and in the units: a folded
	/// block mounts as a stub when it starts a unit and not at all when it
	/// joins one ([`regroup`]). Ids that are not `main`'s blocks are left
	/// alone.
	pub(crate) fn fold_block(
		&mut self,
		ui: &mut stencil_ui::Document,
		region: NodeId,
		id: &str,
		folded: bool,
	) {
		let Some((id, &key)) = self.keys.get_key_value(id) else {
			return;
		};
		ui.set_item_boxless(region, key, folded);
		let changed = if folded {
			self.folded.insert(Arc::clone(id))
		} else {
			let unfolded = self.folded.remove(&**id);
			if unfolded {
				self.unfolded = true;
				self.wraps.mark_unfolded(id);
			}
			unfolded
		};
		self.regroup |= changed && !self.decorated.contains(&**id);
	}

	/// Records whether the work fold seats decorations before `main`'s
	/// block `id` (a run's head, pictures and held steps, a step's line;
	/// closing ones too): a folded block with them starts a unit, one
	/// without joins the unit before it ([`regroup`]).
	pub(crate) fn decorate(&mut self, id: &str, on: bool) {
		let changed = if on {
			self
				.keys
				.get_key_value(id)
				.is_some_and(|(id, _)| self.decorated.insert(Arc::clone(id)))
		} else {
			self.decorated.remove(id)
		};
		self.regroup |= changed && self.folded.contains(id);
	}

	/// The engine item of the unit holding block `index` (`main`'s cold
	/// chunks are items between the units, [`Cold`]), by the child list
	/// the units were taken for: a block joining a unit resolves to it.
	/// `None` past that list, or while [`mount_main`] has the units out.
	pub(super) fn unit(&self, index: usize) -> Option<usize> {
		if index >= self.grouped {
			return None;
		}
		let unit = self
			.units
			.partition_point(|&first| first <= index)
			.checked_sub(1)?;
		Some(item_of(&self.cold, unit))
	}

	/// How many engine items `main` holds: its units and its cold chunks.
	pub(super) const fn items_len(&self) -> usize {
		self.units.len() + self.cold.len()
	}

	/// Takes `main`'s cold chunks anew from `paged` (none without paging)
	/// over the units: each before the first unit of the next chunk loaded,
	/// else after the last of the chunk loaded before it (the archive's
	/// chunks lead `main`). A chunk cold before keeps its item key. True
	/// when they changed.
	fn take_cold(&mut self, paged: Option<&PagedMain>, line: f32) -> bool {
		let Some(paged) = paged.filter(|p| p.chunks.len() > p.loaded.len()) else {
			let changed = !self.cold.is_empty();
			self.cold.clear();
			return changed;
		};
		// Block `id`'s index among `main`'s children, as last taken.
		let sigs = &self.sigs;
		let index = |id: &String| sigs.get(id.as_str()).map(|&(i, _)| i);
		let blocks = |chunk: u32| paged.chunk_blocks.get(chunk as usize).into_iter().flatten();
		let prev = std::mem::take(&mut self.cold);
		let mut old = prev.iter().peekable();
		let mut cold = Vec::with_capacity(paged.chunks.len() - paged.loaded.len());
		for meta in &paged.chunks {
			let chunk = meta.index;
			if paged.is_loaded(chunk) {
				continue;
			}
			let units = &self.units;
			let next = paged
				.loaded
				.range(chunk.saturating_add(1)..)
				.find_map(|&at| blocks(at).find_map(index));
			let at = match next {
				Some(first) => units.partition_point(|&u| u < first),
				None => paged
					.loaded
					.range(..chunk)
					.rev()
					.find_map(|&at| blocks(at).rev().find_map(index))
					.map_or(0, |last| units.partition_point(|&u| u <= last)),
			};
			while old.next_if(|c| c.chunk < chunk).is_some() {}
			let key = old.next_if(|c| c.chunk == chunk).map_or_else(
				|| {
					self.next_key += 1;
					self.next_key
				},
				|c| c.key,
			);
			let height = meta.estimated_height_px.max(line);
			cold.push(Cold { chunk, at, item: at + cold.len(), key, height });
		}
		let changed = cold != prev;
		self.cold = cold;
		changed
	}
}

/// What one of `main`'s engine items is ([`slot`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
	/// A unit of blocks, by its index in [`Blocks::units`].
	Unit(usize),
	/// A cold chunk, by its index in [`Blocks::cold`].
	Cold(usize),
}

/// What engine item `item` of `main` is, among the cold chunks `cold`
/// ([`Cold::item`]) and the units around them.
fn slot(cold: &[Cold], item: usize) -> Slot {
	let k = cold.partition_point(|c| c.item < item);
	match cold.get(k) {
		Some(c) if c.item == item => Slot::Cold(k),
		_ => Slot::Unit(item - k),
	}
}

/// The engine item of unit `unit`, past the cold chunks `cold` before it.
fn item_of(cold: &[Cold], unit: usize) -> usize {
	unit + cold.partition_point(|c| c.at <= unit)
}

/// Selection endpoints and all intervening items must remain available for
/// Copy.
fn selected_items(ui: &stencil_ui::Document, main: NodeId) -> Option<Range<usize>> {
	ui.selected_item_range(main)
}

/// Cold items within the selection, without walking the rest of the archive.
fn selected_cold<'a>(ui: &stencil_ui::Document, main: NodeId, cold: &'a [Cold]) -> &'a [Cold] {
	let Some(range) = selected_items(ui, main) else {
		return &[];
	};
	let first = cold.partition_point(|c| c.item < range.start);
	let end = cold.partition_point(|c| c.item < range.end);
	&cold[first..end]
}

impl Reading {
	fn neighbors(doc: &Document, ids: &[Arc<str>], index: usize) -> [Option<u64>; 2] {
		[index.wrapping_sub(1), index + 1].map(|i| {
			let node = doc.get(ids.get(i)?)?;
			Some(stencil_hash::hash((node.kind(), copy_text(doc, node))))
		})
	}

	/// Markdown estimates offscreen paragraphs. Their heights need not
	/// agree across mounts, even at the same width. Remember the paragraph
	/// and line inside it just before the old view goes.
	pub fn paragraph(&self, ui: &stencil_ui::Document) -> Option<stencil_termview::ItemAnchor> {
		const SELECTOR: &str = ".sf-md > .md";
		if !ui.contains(self.element) {
			return None;
		}
		let chunks = ui.query_all_in(self.element, SELECTOR).ok()?;
		let at = chunks.partition_point(|&el| ui.offset_in(el, self.element)[1] <= self.offset);
		let i = at.checked_sub(1)?;
		let offset = self.offset - ui.offset_in(chunks[i], self.element)[1];
		(offset < ui.box_size(chunks[i]).h).then_some(stencil_termview::ItemAnchor {
			selector: SELECTOR,
			index: i,
			offset,
		})
	}
}

impl View {
	/// Remember the mounted item at the viewport's top before the document
	/// goes away. Read its text only on a change of item or content.
	pub fn reading_at(
		&self,
		ui: &stencil_ui::Document,
		surface: &Surface,
		top: f32,
		previous: Option<Box<Reading>>,
	) -> Option<Box<Reading>> {
		let main = self.main_region();
		let origin = ui.offset_in(main, ui.parent(main)?)[1] + ui.node(main).layout().border.top;
		let item = ui.item_at(main, top - origin)?;
		let element = ui.item_element(main, item)?;
		let id = ui.attr(element, "data-id")?.text()?;
		let offset = top - origin - ui.item_top(main, item);
		let doc = surface.doc();
		let node = doc.get(&id)?;
		let epoch = doc.subtree_epoch(node);
		if let Some(mut reading) = previous.filter(|r| r.id == id && r.epoch == epoch) {
			reading.offset = offset;
			reading.element = element;
			return Some(reading);
		}
		let index = self.st.borrow().transcript.blocks.sigs.get(id.as_ref())?.0;
		Some(Box::new(Reading {
			id: id.into_owned(),
			epoch,
			element,
			index,
			kind: node.kind(),
			text: copy_text(doc, node),
			neighbors: Reading::neighbors(doc, doc.get("main")?.children(), index),
			offset,
		}))
	}

	/// An id can be a position. Of nearby matches, take only the one its
	/// neighbors identify most clearly. An unresolved tie falls back to
	/// the distance from the end.
	pub fn block_item(&self, surface: &Surface, reading: &Reading) -> Option<(usize, f32)> {
		let st = self.st.borrow();
		let blocks = &st.transcript.blocks;
		let doc = surface.doc();
		let ids = doc.get("main")?.children();
		let at = blocks
			.sigs
			.get(reading.id.as_str())
			.map_or(reading.index, |&(i, _)| i);
		let mut best = None;
		let mut score = None;
		for i in at.saturating_sub(32)..ids.len().min(at + 33) {
			let Some(node) = doc.get(&ids[i]) else {
				continue;
			};
			if node.kind() != reading.kind || copy_text(doc, node) != reading.text {
				continue;
			}
			let matches = Reading::neighbors(doc, ids, i)
				.into_iter()
				.zip(reading.neighbors)
				.filter(|(a, b)| a == b)
				.count();
			if Some(matches) > score {
				score = Some(matches);
				best = Some(i);
			} else if Some(matches) == score {
				best = None;
			}
		}
		Some((blocks.unit(best?)?, reading.offset))
	}

	/// Keeps a navigation target loaded until the host clears it with `None`.
	pub fn pin_chunk(&mut self, chunk: Option<u32>) {
		self.st.borrow_mut().transcript.blocks.pin = chunk;
	}

	/// The chunks of `surface`'s paged `main` ([`Surface::paged`]) not
	/// loaded whose stand-in items lie in or within a viewport's height of
	/// `main`'s visible part, nearest first: what a host loads next
	/// ([`Surface::splice_chunk`]). Empty without paging, while `main` is
	/// out of sight or its items are not in step with this view.
	pub fn needed_chunks(&self, ui: &stencil_ui::Document, surface: &Surface) -> Vec<u32> {
		let Some(paged) = surface.paged() else {
			return Vec::new();
		};
		let st = self.st.borrow();
		let Some((top, bottom)) = main_view(ui, &st) else {
			return Vec::new();
		};
		let main = st.regions[0];
		let reach = bottom - top;
		let (lo, hi) = (top - reach, bottom + reach);
		let cold = &st.transcript.blocks.cold;
		let border = ui.node(main).layout().border.top;
		let Some(first) = ui.item_at(main, lo - border) else {
			return Vec::new();
		};
		let last = ui.item_at(main, hi - border).unwrap_or(first);
		let start = cold.partition_point(|c| c.item < first);
		let mut near: Vec<(f32, u32)> = cold[start..]
			.iter()
			.take_while(|c| c.item <= last)
			.filter(|c| !paged.is_loaded(c.chunk))
			.filter_map(|c| {
				let (from, to) = item_span(ui, main, c.item, c.item);
				(from < hi && to > lo).then(|| (gap(from, to, top, bottom), c.chunk))
			})
			.collect();
		near.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));
		// One drag can cross many pages. Request them together so Copy
		// doesn't need another round trip per missing page.
		let selected = selected_cold(ui, main, cold);
		let mut needed = Vec::with_capacity(near.len() + selected.len());
		needed.extend(near.into_iter().map(|(_, chunk)| chunk));
		for gap in selected {
			if !paged.is_loaded(gap.chunk)
				&& (gap.item < first || gap.item > last || !needed.contains(&gap.chunk))
			{
				needed.push(gap.chunk);
			}
		}
		needed
	}

	/// The loaded chunks of `surface`'s paged `main` lying more than 2.5
	/// viewport heights outside `main`'s visible part, farthest first, each
	/// with the height (px) its items take as laid out, for a host to evict
	/// ([`Surface::evict_chunk`]) and stand in exactly. The chunks in sight
	/// (else the nearest on either side) and one loaded chunk on each side
	/// of them always stay, so scrolling a little never churns. Empty
	/// without paging, while `main` is out of sight or its items are not in
	/// step with this view.
	pub fn evictable_chunks(&self, ui: &stencil_ui::Document, surface: &Surface) -> Vec<(u32, f32)> {
		let Some(paged) = surface.paged() else {
			return Vec::new();
		};
		let st = self.st.borrow();
		let Some((top, bottom)) = main_view(ui, &st) else {
			return Vec::new();
		};
		let main = st.regions[0];
		let b = &st.transcript.blocks;
		let held = ui.held_items(main);
		let selected = selected_items(ui, main);
		let doc = surface.doc();
		let focused_item = |id: &str| {
			std::iter::successors(doc.get(id), |n| n.parent().and_then(|id| doc.get(id)))
				.find(|n| n.parent() == Some("main"))
				.and_then(|node| b.sigs.get(node.id()))
				.and_then(|&(i, _)| b.unit(i))
		};
		let focus = [
			doc.focus().and_then(focused_item),
			st.editing.focus.as_deref().and_then(focused_item),
			ui.focused().and_then(|el| ui.item_index(main, el)),
		];
		let index = |id: &String| b.sigs.get(id.as_str()).map(|&(i, _)| i);
		// Each loaded chunk's span in `main`, in order.
		let spans: Vec<_> = paged
			.loaded
			.iter()
			.filter_map(|&chunk| {
				let ids = paged.chunk_blocks.get(chunk as usize)?;
				let first = b.unit(ids.iter().find_map(index)?)?;
				let last = b.unit(ids.iter().rev().find_map(index)?)?;
				let (from, to) = item_span(ui, main, first, last);
				let pinned = b.pin == Some(chunk)
					|| selected
						.as_ref()
						.is_some_and(|s| s.start <= last && s.end > first)
					|| held
						.iter()
						.chain(focus.iter().flatten())
						.any(|i| (first..=last).contains(i));
				Some((chunk, from, to, pinned))
			})
			.collect();
		let shown = |s: &(u32, f32, f32, bool)| s.2 > top && s.1 < bottom;
		let (keep_from, keep_to) = if let Some(first) = spans.iter().position(shown) {
			let last = spans.iter().rposition(shown).unwrap_or(first);
			(first.saturating_sub(1), last + 1)
		} else {
			let below = spans.partition_point(|s| s.2 <= top);
			(below.saturating_sub(1), below)
		};
		let margin = 2.5 * (bottom - top);
		let mut far: Vec<(f32, u32, f32)> = spans
			.iter()
			.enumerate()
			.filter(|&(i, s)| !s.3 && (i < keep_from || i > keep_to))
			.filter_map(|(_, &(chunk, from, to, _))| {
				let gap = gap(from, to, top, bottom);
				(gap > margin).then_some((gap, chunk, to - from))
			})
			.collect();
		far.sort_by(|x, y| y.0.total_cmp(&x.0));
		far.into_iter().map(|(_, chunk, px)| (chunk, px)).collect()
	}

	/// The heights (px, the gap after included) `main`'s blocks took as last
	/// laid out, by block id: a unit's at its first block, the blocks
	/// joining it none. Blocks never laid out are left out, for a frozen
	/// archive to estimate. Empty while `main`'s items are not in step with
	/// this view.
	pub fn block_heights(
		&self,
		ui: &stencil_ui::Document,
	) -> std::collections::HashMap<String, f32> {
		let st = self.st.borrow();
		let main = st.regions[0];
		let b = &st.transcript.blocks;
		let mut heights = std::collections::HashMap::new();
		if ui.items_len(main) != b.items_len() || b.sigs.len() != b.grouped {
			return heights;
		}
		let mut ids: Vec<Option<&Arc<str>>> = vec![None; b.grouped];
		for (id, &(i, _)) in &b.sigs {
			if let Some(at) = ids.get_mut(i) {
				*at = Some(id);
			}
		}
		for (u, &start) in b.units.iter().enumerate() {
			let e = ui.item_extent(main, item_of(&b.cold, u));
			if e.epoch == 0 {
				continue;
			}
			let end = b.units.get(u + 1).copied().unwrap_or(b.grouped);
			for (i, id) in ids[start..end].iter().enumerate() {
				if let Some(id) = id {
					heights.insert(id.to_string(), if i == 0 { e.px } else { 0.0 });
				}
			}
		}
		heights
	}
}

/// The part `[top, bottom]` (px from `main`'s border box) of `main` in
/// sight, while it shows some and its items are in step with the view.
fn main_view(ui: &stencil_ui::Document, st: &State) -> Option<(f32, f32)> {
	let main = st.regions[0];
	if ui.items_len(main) != st.transcript.blocks.items_len() {
		return None;
	}
	let [top, bottom] = ui.visible_part(main)?;
	(bottom > top).then_some((top, bottom))
}

/// Where `main`'s items `first..=last` lie (px from its border box): from
/// the first's top to the last's end, its gap included.
fn item_span(ui: &stencil_ui::Document, main: NodeId, first: usize, last: usize) -> (f32, f32) {
	let border = ui.node(main).layout().border.top;
	let from = border + ui.item_top(main, first);
	let to = border + ui.item_top(main, last) + ui.item_extent(main, last).px;
	(from, to)
}

/// How far `from..to` lies outside `top..bottom` (0 overlapping).
fn gap(from: f32, to: f32, top: f32, bottom: f32) -> f32 {
	if to <= top {
		top - to
	} else if from >= bottom {
		from - bottom
	} else {
		0.0
	}
}

/// Mounts cold chunk `cold`'s placeholder: an empty `.sf-cold-chunk` its
/// height tall, drawing nothing of the chunk. Kept while it stays mounted.
fn mount_cold(cx: &mut Cx<'_>, cold: &Cold) -> NodeId {
	let px = cx.st.css(cold.height);
	let els = &mut cx.st.transcript.blocks.cold_els;
	if let Some((el, at)) = els.get_mut(&cold.chunk)
		&& cx.ui.contains(*el)
	{
		if (*at - px).abs() > f32::EPSILON {
			*at = px;
			cx.ui
				.set_style(*el, InlineStyle::new().with(Property::MinHeight, px));
		}
		return *el;
	}
	let el = cx.ui.create(Tag::Div);
	cx.ui.add_class(el, "sf-cold-chunk");
	cx.ui.set_attr(el, "aria-hidden", "true");
	cx.ui.set_attr(el, "data-chunk", cold.chunk.to_string());
	cx.ui
		.set_style(el, InlineStyle::new().with(Property::MinHeight, px));
	els.insert(cold.chunk, (el, px));
	el
}

impl State {
	/// A conversation takes over an already visible pane. Neither a
	/// previous reveal nor a dock glide belongs to the new reading position.
	pub(super) fn replay(&mut self, ui: &mut stencil_ui::Document, epoch: EpochId) {
		self.host.settle(ui.now, epoch);
		let fill = &mut self.transcript.fill;
		fill.replacing = true;
		if let Some(fade) = fill.fade.take() {
			ui.anim_cancel(fade);
		}
		if std::mem::take(&mut fill.hidden) {
			ui.remove_class(self.regions[0], "sf-filling");
		}
		self.dock_motion.arrivals.clear();
		self.dock_motion.gone.borrow_mut().clear();
		self.dock_motion.cancel_flip(ui);
	}

	/// Has `main`'s block `id` stand in, until laid out, as the work fold
	/// ([`crate::fold`]) shows it: `folded`, without a box (`.sf-folded`),
	/// so a run folded away takes no room before its blocks mount
	/// ([`stencil_ui::Document::set_item_boxless`]).
	pub(crate) fn fold_block(&mut self, ui: &mut stencil_ui::Document, id: &str, folded: bool) {
		self
			.transcript
			.blocks
			.fold_block(ui, self.regions[0], id, folded);
	}
}

/// Whether `main`'s block `block` is a prompt (chat part `prompt`), which
/// [`View::marks`] reports.
pub(super) fn is_prompt(block: &Node) -> bool {
	part::chat(block) == Some(part::Chat::Prompt)
}

/// A fold depends on the entire work block: its call intent, receipts,
/// rail bodies, counters and previews can all change without a new child in
/// `main`. The hot exception is ordinary reply prose: the projection reads
/// whether it streams and its role, but never the words being appended.
pub(super) fn decor_sig(doc: &Document, block: &Node) -> u64 {
	if !matches!(block.kind(), Kind::Col | Kind::Message) || !part::reply_shaped(block) {
		return doc.subtree_epoch(block).stamp();
	}
	let mut h = stencil_hash::hasher();
	doc.node_epoch(block).hash(&mut h);
	for kid in doc.children(block) {
		if kid.kind() == Kind::Md && !is_thought(kid) && !fold::gallery(kid) {
			kid.role().hash(&mut h);
			thoughts::aside(kid).hash(&mut h);
			Props(kid.props()).flag("stream").hash(&mut h);
		} else {
			doc.subtree_epoch(kid).hash(&mut h);
		}
	}
	h.finish()
}

/// Restamps one changed block in `main`, refreshes its [`decor_sig`] and
/// updates prompt membership.
#[expect(clippy::too_many_arguments, reason = "shared restamp helper for tail and full scans")]
fn restamp_block(
	ui: &mut stencil_ui::Document,
	main: NodeId,
	doc: &Document,
	b: &mut Blocks,
	i: usize,
	id: &Arc<str>,
	block: &Node,
	cols: usize,
	line: f32,
	dirty: &mut Option<usize>,
) {
	let (Some(&key), Some((_, old_sig))) = (b.keys.get(id), b.sigs.get_mut(id)) else {
		// Covered by `fresh`: every listed block has both.
		return;
	};
	let folded = b.folded.contains(&**id);
	let wraps = &mut b.wraps;
	ui.restamp_item(main, key, doc.subtree_epoch(block).stamp(), || {
		if folded {
			ESTIMATE_LINES * line
		} else {
			wraps.rows(doc, id, cols).max(ESTIMATE_LINES) * line
		}
	});
	let sig = decor_sig(doc, block);
	if *old_sig != sig {
		*old_sig = sig;
		*dirty = Some(dirty.map_or(i, |old| old.min(i)));
	}
	let prompt = is_prompt(block);
	b.prompts.restamped(i, prompt);
}

/// Brings `main`'s blocks ([`Blocks`]) up to date with the document and
/// the engine's items of them that stay ([`regroup`] takes a new child
/// list's); true when its child list was taken anew. A block keeps its
/// laid-out extent by key whatever moves around it; one not laid out yet
/// stands in by its content rows ([`Wraps`]), counted again when its
/// content changes or a `rebuild` (a reflow) rewraps it. Only a unit's
/// first block is an item: the others' restamps and estimates go nowhere.
/// Updates the child list as needed and recalculates [`decor_sig`] only
/// where stamps are new or cannot be compared. Sets `decor` when the fold
/// has not yet read a child-list or signature change.
pub(super) fn blocks(cx: &mut Cx<'_>, node: &Node, rebuild: bool, decor: &mut bool) -> bool {
	let main = cx.st.regions[0];
	let width = cx.ui.node(main).layout().width;
	let cols = cx.cols(width);
	let doc = cx.doc();
	let ids = node.children();
	let force = cx.st.look.force;
	let line = cx.st.text_line();
	let b = &mut cx.st.transcript.blocks;
	b.wraps.tail.tail_appended = false;
	if rebuild {
		// Exact measurements depend on the pixel width, even when the
		// number of columns the estimates wrap at stays the same.
		cx.ui.constrain_items(main, width, line);
	}
	// A document read anew (a restored snapshot, a remote reconnect) can
	// list other blocks under the same sequence: its revisions are no
	// baseline for the ones taken, so every block is read again.
	let epoch = doc.node_epoch(node);
	let main_subtree = doc.subtree_epoch(node);
	let reset = force || epoch.baseline(b.version).is_none();
	// Keys and signatures cover exactly the child list taken; anything less
	// (a pass that never finished) takes the list anew rather than reading
	// rows that are not there.
	let fresh =
		reset || b.version != Some(epoch) || b.keys.len() != ids.len() || b.sigs.len() != ids.len();
	// Safe baseline epoch at the end of the previous sync: no child of `main`
	// had a subtree stamp past `floor` when we last reconciled.
	let floor = b
		.wraps
		.tail
		.doc_epoch
		.filter(|e| {
			e.baseline(Some(main_subtree)).is_some()
				&& b.subtree.is_none_or(|s| !s.newer_than(Some(*e)))
		})
		.or(b.subtree);
	let mut dirty = b.dirty_from;
	let mut replay = false;
	if fresh {
		// O(1) tail-append fast path: when `main` gained exactly one brand-new
		// child at the end and every document stamp since `floor` is accounted
		// for (bare `add`, or one `dock`/previous-tail edit followed by `add`),
		// skip all O(M) child scans and map retains.
		let tail_append = (|| {
			if reset
				|| b.keys.len() != b.wraps.tail.child_count
				|| b.sigs.len() != b.wraps.tail.child_count
			{
				return None;
			}
			let prev_len = b.wraps.tail.child_count;
			if prev_len == 0 || ids.len() != prev_len + 1 {
				return None;
			}
			let prev_tail_id = b.wraps.tail.tail_id.as_ref()?;
			if ids[prev_len - 1] != *prev_tail_id {
				return None;
			}
			let new_id = &ids[prev_len];
			if b.keys.contains_key(new_id) {
				return None;
			}
			let new_block = doc.get(new_id)?;
			let new_born = doc.birth_epoch(new_block);
			if doc.subtree_epoch(new_block) != new_born {
				return None;
			}
			if new_born.next() != Some(epoch) || epoch != main_subtree {
				return None;
			}
			let floor = floor?;
			let s1 = floor.next()?;
			if s1 == new_born {
				return Some((new_id, new_block, None));
			}
			let s2 = s1.next()?;
			if s2 == new_born {
				if doc.get("dock").is_some_and(|d| {
					d.parent() == Some(doc.root().id())
						&& d.parent() != Some(node.id())
						&& d.id() != node.id()
						&& doc.subtree_epoch(d) == s1
				}) {
					return Some((new_id, new_block, None));
				}
				if let Some(prev_tail) = doc.get(prev_tail_id)
					&& doc.subtree_epoch(prev_tail) == s1
				{
					return Some((new_id, new_block, Some((Arc::clone(prev_tail_id), prev_tail))));
				}
			}
			None
		})();
		if let Some((new_id, new_block, prev_edit)) = tail_append {
			let prev_len = ids.len() - 1;
			b.next_key += 1;
			b.keys.insert(Arc::clone(new_id), b.next_key);
			// `prev_len > 0` blocks were reused, so this is never a `replay`.
			b.conversation = cx.surface.chat() && opening(doc).is_none();
			if let Some((prev_id, prev_block)) = prev_edit {
				restamp_block(
					cx.ui,
					main,
					doc,
					b,
					prev_len - 1,
					&prev_id,
					prev_block,
					cols,
					line,
					&mut dirty,
				);
			}
			let sig = decor_sig(doc, new_block);
			b.sigs.insert(Arc::clone(new_id), (prev_len, sig));
			dirty = Some(dirty.map_or(prev_len, |old| old.min(prev_len)));
			b.prompts.append(prev_len, is_prompt(new_block));
			b.version = Some(epoch);
			b.wraps.tail.tail_appended = true;
			#[cfg(test)]
			{
				b.wraps.tail.tail_appends += 1;
			}
		} else {
			let previous = b.keys.len();
			let mut reused = 0usize;
			b.keys.reserve(ids.len().saturating_sub(previous));
			for id in ids {
				if b.keys.contains_key(id) {
					reused += 1;
				} else {
					b.next_key += 1;
					b.keys.insert(Arc::clone(id), b.next_key);
				}
			}
			// A session switch renews every block id, even when returning to
			// Main. These are existing messages, not a burst of new replies.
			let conversation = cx.surface.chat() && opening(doc).is_none();
			replay = b.conversation && conversation && reused == 0;
			b.conversation = conversation;
			if reset {
				dirty = Some(0);
			} else if ids.len() < b.sigs.len() {
				// A removed tail differs just past the last remaining child.
				dirty = Some(dirty.map_or(ids.len(), |old| old.min(ids.len())));
			}
			b.prompts.reset(ids.len());
			let seen = b.subtree;
			for (i, id) in ids.iter().enumerate() {
				let block = doc.get(id);
				let restamped = block.is_some_and(|n| doc.subtree_epoch(n).newer_than(seen));
				let changed = if let Some((index, sig)) = b.sigs.get_mut(id) {
					let next = if reset || restamped {
						block.map_or_default(|n| decor_sig(doc, n))
					} else {
						*sig
					};
					let changed = *index != i || *sig != next;
					*index = i;
					*sig = next;
					changed
				} else {
					let sig = block.map_or_default(|n| decor_sig(doc, n));
					b.sigs.insert(Arc::clone(id), (i, sig));
					true
				};
				if changed {
					dirty = Some(dirty.map_or(i, |old| old.min(i)));
				}
				if block.is_some_and(is_prompt) {
					b.prompts.push(i);
				}
			}
			// Only prune maps when old blocks were actually removed or on a full
			// reset; append-only transcript growth skips all O(M) retain scans.
			if reused < previous || reset {
				let live: HashSet<&str> = ids.iter().map(Arc::as_ref).collect();
				b.keys.retain(|id, _| live.contains(&**id));
				b.sigs.retain(|id, _| live.contains(&**id));
				b.wraps.retain(|id| live.contains(id));
				b.listed.retain(|id| live.contains(&**id));
				b.folded.retain(|id| live.contains(&**id));
				b.decorated.retain(|id| live.contains(&**id));
			}
			b.version = Some(epoch);
			#[cfg(test)]
			{
				b.wraps.tail.full_scans += 1;
			}
		}
	} else if b.subtree != Some(main_subtree) {
		// O(1) tail-update fast path: when every stamp since `floor` is
		// accounted for by the tail block alone (or one `dock` update then the
		// tail block), no earlier block in `main` can have changed.
		let tail_only = (|| {
			let floor = floor?;
			let tail_id = ids.last()?;
			let tail = doc.get(tail_id)?;
			if doc.subtree_epoch(tail) != main_subtree {
				return None;
			}
			let s1 = floor.next()?;
			let only = s1 == main_subtree
				|| (doc.get("dock").is_some_and(|d| {
					d.parent() == Some(doc.root().id())
						&& d.parent() != Some(node.id())
						&& d.id() != node.id()
						&& doc.subtree_epoch(d) == s1
				}) && s1.next() == Some(main_subtree));
			only.then_some((ids.len() - 1, tail_id, tail))
		})();
		if let Some((i, id, block)) = tail_only {
			restamp_block(cx.ui, main, doc, b, i, id, block, cols, line, &mut dirty);
			#[cfg(test)]
			{
				b.wraps.tail.tail_updates += 1;
			}
		} else {
			// Same instance, same child list: the blocks stamped past the last
			// call are the ones that changed since.
			let seen = b.subtree;
			for (i, id) in ids.iter().enumerate() {
				let Some(block) = doc
					.get(id)
					.filter(|n| doc.subtree_epoch(n).newer_than(seen))
				else {
					continue;
				};
				restamp_block(cx.ui, main, doc, b, i, id, block, cols, line, &mut dirty);
			}
			#[cfg(test)]
			{
				b.wraps.tail.full_scans += 1;
			}
		}
	}
	b.subtree = Some(main_subtree);
	b.dirty_from = dirty;
	b.wraps.tail.doc_epoch = Some(doc.epoch());
	b.wraps.tail.child_count = ids.len();
	b.wraps.tail.tail_id = ids.last().cloned();
	*decor = dirty.is_some();
	if replay {
		cx.st.replay(cx.ui, doc.epoch());
	}
	fresh
}

/// `sync_items` estimates new units and `restamp_item` handles edits.
/// Re-estimate retained units only when the wrapping inputs change, after
/// the fold has grouped them: a block folded into another unit has no
/// extent of its own and needn't have its text read until it opens.
fn rewrap(cx: &mut Cx<'_>, node: &Node) {
	let main = cx.st.regions[0];
	let cols = cx.cols(cx.ui.node(main).layout().width);
	let line = cx.st.text_line();
	let doc = cx.doc();
	let b = &mut cx.st.transcript.blocks;
	let inputs = (cols, line);
	if b.estimated.replace(inputs).is_none_or(|old| old == inputs) {
		return;
	}
	let ids = node.children();
	for &i in &b.units {
		let id = &ids[i];
		if b.folded.contains(&**id) {
			continue;
		}
		let px = b.wraps.rows(doc, id, cols).max(ESTIMATE_LINES) * line;
		cx.ui.set_item_estimate(main, b.keys[id], px);
	}
}

/// Restores real content-row estimates for blocks that were skipped while
/// folded (`boxless`) and have since unfolded.
fn estimate_unfolded(cx: &mut Cx<'_>) {
	if cx.st.transcript.blocks.wraps.deferred.is_empty() {
		return;
	}
	let main = cx.st.regions[0];
	let cols = cx.cols(cx.ui.node(main).layout().width);
	let line = cx.st.text_line();
	let doc = cx.doc();
	let b = &mut cx.st.transcript.blocks;
	let deferred = std::mem::take(&mut b.wraps.deferred);
	for id in deferred {
		if b.folded.contains(&*id) {
			continue;
		}
		let Some(&key) = b.keys.get(&id) else {
			continue;
		};
		let px = b.wraps.rows(doc, &id, cols).max(ESTIMATE_LINES) * line;
		cx.ui.set_item_estimate(main, key, px);
	}
}

/// Groups `main`'s blocks into units anew ([`Blocks`]) as the work fold
/// shows them: a block starts a unit unless it is folded with no
/// decoration before it, when it joins the unit before it (the first
/// block always starts one). Hands the engine the units as `main`'s items
/// when they moved or the child list is `fresh` (taken anew, its keys
/// with it): each keyed, stamped and estimated as its first block, and
/// standing in without a box while that one is folded. A unit whose first
/// block stays keeps its measured extent by key. True when the items
/// changed.
pub(super) fn regroup(cx: &mut Cx<'_>, node: &Node, fresh: bool) -> bool {
	let main = cx.st.regions[0];
	let ids = node.children();
	let line = cx.st.text_line();
	let b = &mut cx.st.transcript.blocks;
	let had_regroup = std::mem::take(&mut b.regroup);
	let tail_appended = std::mem::take(&mut b.wraps.tail.tail_appended);
	let incremental_append = fresh
		&& tail_appended
		&& !had_regroup
		&& b.grouped + 1 == ids.len()
		&& b.cold.is_empty()
		&& cx.surface.paged().is_none();
	let mut added_unit = None;
	if incremental_append {
		let tail = ids.len() - 1;
		let tail_id = &ids[tail];
		let starts_unit =
			tail == 0 || !b.folded.contains(&**tail_id) || b.decorated.contains(&**tail_id);
		if starts_unit {
			b.units.push(tail);
			added_unit = Some(tail);
		}
		b.grouped = ids.len();
		#[cfg(test)]
		{
			b.wraps.tail.inc_regroups += 1;
		}
		// If the appended block joined the previous unit and the engine already
		// holds all existing units, nothing in the item list moved.
		if !starts_unit && cx.ui.items_len(main) == b.units.len() {
			return false;
		}
	} else {
		let mut moved = b.grouped != ids.len();
		let mut n = 0;
		for (i, id) in ids.iter().enumerate() {
			if i > 0 && b.folded.contains(&**id) && !b.decorated.contains(&**id) {
				continue;
			}
			if b.units.get(n) != Some(&i) {
				moved = true;
				b.units.truncate(n);
				b.units.push(i);
			}
			n += 1;
		}
		moved |= b.units.len() != n;
		b.units.truncate(n);
		b.grouped = ids.len();
		let prev_cold: Vec<(u32, u64)> = if b.cold.is_empty() {
			Vec::new()
		} else {
			b.cold.iter().map(|c| (c.chunk, c.key)).collect()
		};
		moved |= b.take_cold(cx.surface.paged(), line);
		if !(moved || fresh) {
			return false;
		}
		#[cfg(test)]
		{
			b.wraps.tail.full_regroups += 1;
		}
		if let Some(paged) = cx.surface.paged() {
			for (chunk, old_key) in prev_cold {
				if paged.is_loaded(chunk)
					&& let Some(first_unit) = paged
						.chunk_blocks
						.get(chunk as usize)
						.into_iter()
						.flatten()
						.find_map(|id| b.sigs.get(id.as_str()).map(|&(i, _)| i))
						.and_then(|i| {
							let u = b
								.units
								.partition_point(|&first| first <= i)
								.checked_sub(1)?;
							b.keys.get(&ids[b.units[u]]).copied()
						}) {
					cx.ui.remap_anchor_key(main, old_key, first_unit);
				}
			}
		}
	}
	let width = cx.ui.node(main).layout().width;
	let cols = cx.cols(width);
	let doc = cx.doc();
	let b = &mut cx.st.transcript.blocks;
	// Item stamps carry the document instance: a block of a document read
	// anew at the same sequence is never taken for the one measured. A cold
	// chunk's is its height, which an eviction measured anew.
	let stamp = |id: &str| doc.get(id).map_or_default(|n| doc.subtree_epoch(n).stamp());
	let (keys, units, folded, wraps, cold) = (&b.keys, &b.units, &b.folded, &mut b.wraps, &b.cold);
	let changed = cx.ui.sync_items(
		main,
		ItemSelection::Stored,
		(0..units.len() + cold.len()).map(|item| match slot(cold, item) {
			Slot::Unit(u) => (keys[&ids[units[u]]], stamp(&ids[units[u]])),
			Slot::Cold(k) => (cold[k].key, u64::from(cold[k].height.to_bits())),
		}),
		|item, _| match slot(cold, item) {
			Slot::Unit(u) => {
				let id = &ids[units[u]];
				if folded.contains(&**id) {
					ESTIMATE_LINES * line
				} else {
					wraps.rows(doc, id, cols).max(ESTIMATE_LINES) * line
				}
			},
			Slot::Cold(k) => cold[k].height,
		},
	);
	// A unit new to the engine takes its first block's fold; one whose
	// first block folded while it joined another has it to catch up on.
	if let Some(tail) = added_unit {
		let id = &ids[tail];
		cx.ui
			.set_item_boxless(main, keys[id], folded.contains(&**id));
	} else {
		for &i in units {
			let id = &ids[i];
			cx.ui
				.set_item_boxless(main, keys[id], folded.contains(&**id));
		}
	}
	changed
}

/// Tracks `main`'s last reconciled child list and tail block so streaming
/// updates to the tail reply and single-block appends skip application-level
/// block/group rescans (`sync_items` still reconciles the keyed item list on
/// appends).
#[derive(Default)]
struct TailTrack {
	/// Document epoch (`doc.epoch()`) at the end of the last [`blocks`] sync:
	/// no child of `main` had a stamp past this when the previous sync ended.
	doc_epoch:     Option<EpochId>,
	/// Child count of `main` at the last [`blocks`] sync.
	child_count:   usize,
	/// Last child's block id at the last [`blocks`] sync.
	tail_id:       Option<Arc<str>>,
	/// Set by [`blocks`] when the just-finished `fresh` sync was a single
	/// tail append; consumed by [`regroup`] to append the tail unit without
	/// rescanning earlier groups.
	tail_appended: bool,
	#[cfg(test)]
	tail_updates:  usize,
	#[cfg(test)]
	tail_appends:  usize,
	#[cfg(test)]
	full_scans:    usize,
	#[cfg(test)]
	inc_regroups:  usize,
	#[cfg(test)]
	full_regroups: usize,
}

/// Blocks' content as their wrapped-height estimates count it, by block id:
/// a reflow estimates the blocks never laid out at its new width from
/// these, reading a block's content again only once its `subtree` stamp
/// moved.
#[derive(Default)]
pub struct Wraps {
	blocks:   HashMap<Arc<str>, Derived<Wrap>>,
	/// Per-child caches for large composite blocks (`children.len() > 16` or
	/// `subtree_content() > 64`), so editing one child re-walks only that
	/// child instead of every sibling.
	children: HashMap<Arc<str>, HashMap<Arc<str>, Derived<Wrap>>>,
	/// Blocks unfolded since the last estimate refresh (skipped while folded).
	deferred: Vec<Arc<str>>,
	/// Tail-update and tail-append tracking for [`blocks`] and [`regroup`].
	tail:     TailTrack,
}

impl Wraps {
	/// The rows block `id`'s content takes wrapped at `cols` columns,
	/// roughly: the text, terminal lines and diff lines of its subtree. 0
	/// for a block not in `doc`.
	pub(crate) fn rows(&mut self, doc: &Document, id: &Arc<str>, cols: usize) -> f32 {
		let Some(block) = doc.get(id) else {
			return 0.0;
		};
		let epoch = doc.subtree_epoch(block);
		let prior = if let Some(cache) = self.blocks.get_mut(&**id) {
			if let Some(wrap) = cache.get(epoch) {
				return wrap.rows(cols);
			}
			let mut taken = None;
			cache.update(epoch, |old| {
				taken = old;
				Wrap::empty()
			});
			taken
		} else {
			None
		};
		let wrap = self.compute(doc, id, block, prior);
		let rows = wrap.rows(cols);
		if let Some(cache) = self.blocks.get_mut(&**id) {
			cache.set(epoch, wrap);
		} else {
			let mut cache = Derived::default();
			cache.set(epoch, wrap);
			self.blocks.insert(Arc::clone(id), cache);
		}
		rows
	}

	/// Cached mount cost for block `id` at its current subtree epoch, if any.
	fn cost(&self, doc: &Document, id: &str) -> Option<usize> {
		let block = doc.get(id)?;
		self
			.blocks
			.get(id)?
			.get(doc.subtree_epoch(block))
			.map(|wrap| wrap.cost)
	}

	/// Marks `id` as needing its real estimate after unfolding from a folded
	/// (boxless) state.
	fn mark_unfolded(&mut self, id: &Arc<str>) {
		self.deferred.push(Arc::clone(id));
	}

	fn compute(&mut self, doc: &Document, id: &Arc<str>, block: &Node, prior: Option<Wrap>) -> Wrap {
		let kids = block.children();
		// Use per-child caches for large composite blocks, or for any
		// multi-child block updated live (e.g., a streaming reply beside a
		// thought section) so unchanged siblings aren't re-walked per token.
		let composite = !kids.is_empty()
			&& (kids.len() > 16
				|| block.subtree_content() > 64
				|| (prior.is_some() && block.subtree_content() > 1)
				|| self.children.contains_key(&**id));
		if !composite {
			self.children.remove(&**id);
			return Wrap::update(prior, doc, block);
		}
		let child_cache = self.children.entry(Arc::clone(id)).or_default();
		let mut acc = Wrap::own(block);
		for child_id in kids {
			let Some(child) = doc.get(child_id) else {
				continue;
			};
			if child.subtree_content() == 0 {
				continue;
			}
			let child_epoch = doc.subtree_epoch(child);
			let child_wrap = if let Some(entry) = child_cache.get_mut(&**child_id) {
				entry.update(child_epoch, |old| Wrap::update(old, doc, child))
			} else {
				child_cache
					.entry(Arc::clone(child_id))
					.or_default()
					.update(child_epoch, |old| Wrap::update(old, doc, child))
			};
			acc.add(child_wrap);
		}
		if child_cache.len() > kids.len() {
			let live: HashSet<&str> = kids.iter().map(Arc::as_ref).collect();
			child_cache.retain(|cid, _| live.contains(&**cid));
		}
		acc.compute_cost();
		acc
	}

	/// Forgets the blocks `keep` turns down.
	pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
		self.blocks.retain(|id, _| keep(id));
		self.children.retain(|id, _| self.blocks.contains_key(id));
		self.deferred.retain(|id| keep(id));
	}
}

/// The rows `node`'s content takes wrapped at `cols` columns, roughly
/// ([`Wraps::rows`] uncached): a nested child's height estimate.
pub fn content_rows(doc: &Document, node: &Node, cols: usize) -> f32 {
	Wrap::of(doc, node).rows(cols)
}

/// Cached completed-line prefix for a single string `text` subtree, so
/// streaming appends only measure newly appended lines instead of recounting
/// Unicode display width from byte 0 on every token.
struct TextTail {
	/// Byte offset right after the last `\n` (always `>= 1`).
	line_start:  usize,
	/// [`Wrap::fixed`] from completed lines `s[..line_start]`.
	fixed:       usize,
	/// [`Wrap::total`] from completed lines `s[..line_start]`.
	total:       usize,
	/// Prefix length of [`Wrap::wide`] belonging to `s[..line_start]`.
	wide_len:    usize,
	/// Hash of `s.as_bytes()[..line_start]` to detect non-append edits.
	prefix_hash: u64,
}

/// One block's content counted for [`Wraps`]: the lines that wrap kept by
/// width, the rest as rows.
struct Wrap {
	/// Rows at any width an estimate wraps at (at least [`ESTIMATE_COLS`]):
	/// the lines no wider, terminal lines and diff hunk heads.
	fixed: usize,
	/// Total display cells across all lines, kept so `Wrap` is strictly
	/// additive across children when deriving `cost`.
	total: usize,
	/// Mount credits, counted along with the estimate, independent of wrapping.
	cost:  usize,
	/// The cells of each line wider than [`ESTIMATE_COLS`].
	wide:  Vec<u32>,
	/// Completed-line checkpoint when this `Wrap` measures a single multi-line
	/// string `text` subtree.
	tail:  Option<Box<TextTail>>,
}

impl Wrap {
	const fn empty() -> Self {
		Self { fixed: 0, total: 0, cost: 1, wide: Vec::new(), tail: None }
	}

	/// Counts `block`'s subtree ([`content_lines`]).
	fn of(doc: &Document, block: &Node) -> Self {
		let mut wrap = Self::empty();
		content_lines(doc, block, |cells, filled| wrap.push_line(cells, filled));
		wrap.compute_cost();
		wrap
	}

	/// Updates a cached `Wrap` for `block`, measuring only the newly appended
	/// tail when `block`'s entire content is a single growing `text` string.
	fn update(prior: Option<Self>, doc: &Document, block: &Node) -> Self {
		if let Some(s) = single_text(doc, block) {
			return match prior {
				Some(old) => Self::update_text(old, s),
				None => Self::from_text(s, Vec::new()),
			};
		}
		Self::of(doc, block)
	}

	/// Counts a single string `text` prop from scratch, retaining a
	/// [`TextTail`] checkpoint after its last newline when multi-line.
	fn from_text(s: &str, mut wide: Vec<u32>) -> Self {
		wide.clear();
		let mut wrap = Self { fixed: 0, total: 0, cost: 1, wide, tail: None };
		let line_start = s.rfind('\n').map_or(0, |i| i + 1);
		if line_start > 0 {
			for piece in s[..line_start - 1].split('\n') {
				wrap.push_line(line_width(piece), true);
			}
			let tail = TextTail {
				line_start,
				fixed: wrap.fixed,
				total: wrap.total,
				wide_len: wrap.wide.len(),
				prefix_hash: bytes_hash(&s.as_bytes()[..line_start]),
			};
			wrap.push_line(line_width(&s[line_start..]), false);
			wrap.tail = Some(Box::new(tail));
		} else {
			wrap.push_line(line_width(s), false);
		}
		wrap.compute_cost();
		wrap
	}

	/// Incrementally updates `old` for a grown `text` string `s`, falling back
	/// to [`Self::from_text`] when the prefix before the last cached newline
	/// changed.
	fn update_text(mut old: Self, s: &str) -> Self {
		let Some(mut tail) = old.tail.take() else {
			return Self::from_text(s, old.wide);
		};
		let bytes = s.as_bytes();
		if bytes.len() < tail.line_start
			|| bytes.get(tail.line_start - 1) != Some(&b'\n')
			|| bytes_hash(&bytes[..tail.line_start]) != tail.prefix_hash
		{
			return Self::from_text(s, old.wide);
		}
		old.fixed = tail.fixed;
		old.total = tail.total;
		old.wide.truncate(tail.wide_len);
		let rest = &s[tail.line_start..];
		if let Some(rel) = rest.rfind('\n') {
			let new_line_start = tail.line_start + rel + 1;
			for piece in rest[..rel].split('\n') {
				old.push_line(line_width(piece), true);
			}
			tail.line_start = new_line_start;
			tail.fixed = old.fixed;
			tail.total = old.total;
			tail.wide_len = old.wide.len();
			tail.prefix_hash = bytes_hash(&bytes[..new_line_start]);
			old.push_line(line_width(&s[new_line_start..]), false);
		} else {
			old.push_line(line_width(rest), false);
		}
		old.tail = Some(tail);
		old.compute_cost();
		old
	}

	/// Counts only `node`'s own content props without recursing into children.
	fn own(node: &Node) -> Self {
		let mut wrap = Self::empty();
		{
			let mut lines = Lines { col: 0, line: |cells, filled| wrap.push_line(cells, filled) };
			node_content_lines(node, &mut lines);
		}
		wrap.compute_cost();
		wrap
	}

	fn push_line(&mut self, cells: usize, filled: bool) {
		self.total += cells;
		if cells > ESTIMATE_COLS {
			self.wide.push(u32::try_from(cells).unwrap_or(u32::MAX));
		} else if cells > 0 || filled {
			self.fixed += 1;
		}
	}

	fn add(&mut self, other: &Self) {
		self.fixed += other.fixed;
		self.total += other.total;
		self.wide.extend_from_slice(&other.wide);
	}

	fn compute_cost(&mut self) {
		// Short rows and long wrapped prose both cost work to draw. Reuse
		// this scan rather than reading a reply again on every window shift.
		self.cost = (self.fixed + self.wide.len())
			.div_ceil(16)
			.max(self.total.div_ceil(1024))
			.max(1);
	}

	/// The rows it takes wrapped at `cols` columns.
	#[expect(clippy::cast_precision_loss, reason = "a row count")]
	fn rows(&self, cols: usize) -> f32 {
		debug_assert!(cols >= ESTIMATE_COLS, "estimates wrap at {ESTIMATE_COLS} columns or more");
		let wrapped: usize = self
			.wide
			.iter()
			.map(|&cells| (cells as usize).div_ceil(cols))
			.sum();
		(self.fixed + wrapped) as f32
	}
}

/// Feeds `node`'s own content props (`text`, `lines`, `hunks`) into `lines`,
/// returning whether `node` carried any of those props.
fn node_content_lines<F: FnMut(usize, bool)>(node: &Node, lines: &mut Lines<F>) -> bool {
	let has_text = node.has_text();
	let has_lines = node.has_lines();
	let has_hunks = node.has_hunks();
	if !(has_text || has_lines || has_hunks) {
		return false;
	}
	if has_text {
		match node.prop("text") {
			Some(Value::String(s)) => lines.text(s),
			Some(Value::Array(spans)) => {
				for span in spans {
					let text = match span {
						Value::String(s) => s.as_str(),
						Value::Object(o) => o.get("t").and_then(Value::as_str).unwrap_or_default(),
						_ => "",
					};
					lines.push(text);
				}
				lines.end();
			},
			_ => {},
		}
	}
	if has_lines && let Some(Value::Array(rows)) = node.prop("lines") {
		for _ in rows {
			(lines.line)(0, true);
		}
	}
	if has_hunks && let Some(Value::Array(hunks)) = node.prop("hunks") {
		// A diff's lines wrap: one row each at least.
		for hunk in hunks {
			(lines.line)(0, true);
			for diff_line in hunk
				.get("lines")
				.and_then(Value::as_array)
				.into_iter()
				.flatten()
			{
				let cells = diff_line.as_str().map_or_default(line_width);
				(lines.line)(cells, true);
			}
		}
	}
	true
}

/// Returns the sole string `text` prop of `block`'s subtree when its entire
/// content comes from that one prop (no `lines`, `hunks`, span arrays, or
/// other content-bearing nodes).
fn single_text<'a>(doc: &'a Document, block: &'a Node) -> Option<&'a str> {
	if block.subtree_content() != 1 {
		return None;
	}
	let mut node = block;
	loop {
		if node.has_text() || node.has_lines() || node.has_hunks() {
			if node.has_lines() || node.has_hunks() {
				return None;
			}
			return match node.prop("text") {
				Some(Value::String(s)) => Some(s.as_str()),
				_ => None,
			};
		}
		node = doc.children(node).find(|c| c.subtree_content() > 0)?;
	}
}

/// Display width of a single line (no `\n`): printable ASCII (`0x20..=0x7E`)
/// is 1 cell per byte and skips UTF-8 decoding and UAX #29 segmentation.
fn line_width(piece: &str) -> usize {
	if piece.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
		piece.len()
	} else {
		stencil_textbuf::segment::width(piece)
	}
}

fn bytes_hash(bytes: &[u8]) -> u64 {
	let mut h = stencil_hash::hasher();
	h.write(bytes);
	h.finish()
}

/// Walks the lines of `block`'s subtree as wrapped-height estimates count
/// them: its texts split at newlines, terminal lines (a row each) and diff
/// lines. `line` takes each line's cells (a wide character, CJK or emoji,
/// takes two) and whether it takes a row even when empty: every line but a
/// text's last.
fn content_lines(doc: &Document, block: &Node, line: impl FnMut(usize, bool)) {
	if block.subtree_content() == 0 {
		return;
	}
	let mut lines = Lines { col: 0, line };
	let mut stack = vec![block];
	while let Some(node) = stack.pop() {
		let own = u32::from(node_content_lines(node, &mut lines));
		if node.subtree_content() > own {
			stack.extend(doc.children(node).filter(|c| c.subtree_content() > 0));
		}
	}
}

/// Splits texts into lines for `line` ([`content_lines`]), the open line
/// carried across the runs of one text.
struct Lines<F> {
	/// Cells on the open line.
	col:  usize,
	/// Takes each line ended: its cells and whether it takes a row even
	/// when empty.
	line: F,
}

impl<F: FnMut(usize, bool)> Lines<F> {
	/// Adds `s` to the open line, ending a line at each newline.
	fn push(&mut self, s: &str) {
		for (i, piece) in s.split('\n').enumerate() {
			if i > 0 {
				(self.line)(self.col, true);
				self.col = 0;
			}
			self.col += line_width(piece);
		}
	}

	/// Ends the open line, which takes no row when empty.
	fn end(&mut self) {
		(self.line)(self.col, false);
		self.col = 0;
	}

	/// The lines of one text.
	fn text(&mut self, s: &str) {
		self.push(s);
		self.end();
	}
}

/// Mounts `main`'s units `wanted` (the engine's window, clamped to the
/// units) as its children in order, each by its first block (the blocks
/// joining it are never mounted), releasing the blocks leaving and
/// drawing the ones staying (a block stamped since is patched), and tells
/// the engine ([`stencil_ui::Document::set_mounted_items_held`]). Beyond the
/// window it mounts the units the engine holds
/// ([`stencil_ui::Document::held_items`]: a pinned unit, and in a copied
/// container those holding the selection's ends), so a selection spanning
/// the transcript keeps only its ends mounted; the text of the units
/// between comes from the surface document, all their blocks'
/// ([`stencil_ui::Document::set_item_text`]). True when the blocks mounted
/// changed. `changed` collects mounts, releases, hydrations and blocks
/// whose decorations may have moved relative to them.
pub(super) fn mount_main(
	cx: &mut Cx<'_>,
	node: &Node,
	m: &mut Mounted,
	wanted: Range<usize>,
	changed: &mut Vec<String>,
) -> bool {
	// Taken out while blocks mount, which needs the whole context.
	let units = std::mem::take(&mut cx.st.transcript.blocks.units);
	let cold = std::mem::take(&mut cx.st.transcript.blocks.cold);
	let mounted = mount_units(cx, node, m, wanted, changed, &units, &cold);
	cx.st.transcript.blocks.units = units;
	cx.st.transcript.blocks.cold = cold;
	mounted
}

/// [`mount_main`] over `units`, the first block index of each, and the
/// cold chunks `cold` between them: engine item indices count both
/// ([`slot`]). A cold chunk mounts as its placeholder ([`mount_cold`]),
/// never as blocks.
fn mount_units(
	cx: &mut Cx<'_>,
	node: &Node,
	m: &mut Mounted,
	wanted: Range<usize>,
	changed: &mut Vec<String>,
	units: &[usize],
	cold: &[Cold],
) -> bool {
	let main = cx.st.regions[0];
	let ids = node.children();
	let items = units.len() + cold.len();
	// Item `u`'s first block, the one it mounts; `None` for a cold chunk.
	let at = |u: usize| match slot(cold, u) {
		Slot::Unit(unit) => Some(&ids[units[unit]]),
		Slot::Cold(_) => None,
	};
	let wanted = wanted.start.min(items)..wanted.end.min(items);
	let wanted = paced(cx, wanted, ids, units, cold);
	// The items the engine keeps mounted outside the window, ascending.
	let mut held = cx.ui.held_items(main);
	held.retain(|u| *u < items && !wanted.contains(u));
	// Their place among the children: before the window when they precede
	// it, after it when they follow.
	let ordered = || {
		held
			.iter()
			.copied()
			.filter(|&u| u < wanted.start)
			.chain(wanted.clone())
			.chain(held.iter().copied().filter(|&u| u >= wanted.end))
	};
	let ordered_len = held.len() + (wanted.end - wanted.start);
	// The blocks mounted, in order: a cold chunk's placeholder is none.
	let ordered_blocks = || ordered().filter_map(at);
	let same = m.kids.len() == ordered_blocks().count()
		&& m
			.kids
			.iter()
			.zip(ordered_blocks())
			.all(|(a, id)| a.as_str() == &**id);
	if !same {
		let mut prev_kids = std::mem::take(&mut cx.st.transcript.blocks.prev_kids);
		std::mem::swap(&mut prev_kids, &mut m.kids);
		let live: Option<HashSet<&str>> =
			(ordered_len > 16).then(|| ordered_blocks().map(|id| &**id).collect());
		#[expect(clippy::iter_with_drain, reason = "the emptied list is kept as `prev_kids`")]
		for old in prev_kids.drain(..) {
			let kept = live.as_ref().map_or_else(
				|| ordered_blocks().any(|id| &**id == old.as_str()),
				|live| live.contains(old.as_str()),
			);
			if !kept {
				release(cx.ui, cx.st, cx.surface.doc(), &old, node.id());
				changed.push(old);
			}
		}
		cx.st.transcript.blocks.prev_kids = prev_kids;
	}
	let mut order = std::mem::take(&mut cx.st.transcript.blocks.next);
	order.clear();
	order.reserve(ordered_len);
	// What `order` mounts, by unit index: held units before the window, the
	// window as far as it mounts, held units after it.
	let mut mounted = std::mem::take(&mut cx.st.transcript.blocks.mounted);
	mounted.clear();
	let mut held_pairs = std::mem::take(&mut cx.st.transcript.blocks.held);
	held_pairs.clear();
	let mut hydrated = false;
	let mut mount = |u: usize| {
		let id = match slot(cold, u) {
			Slot::Unit(unit) => &ids[units[unit]],
			Slot::Cold(k) => return Some(mount_cold(cx, &cold[k])),
		};
		let (el, was_stub) = mount_block(cx, id)?;
		if was_stub {
			hydrated = true;
			changed.push(id.to_string());
		}
		Some(el)
	};
	for u in held.iter().copied().filter(|&u| u < wanted.start) {
		if let Some(el) = mount(u) {
			order.push(el);
			held_pairs.push((u, el));
			if !same {
				mounted.push(u);
			}
		}
	}
	let first = order.len();
	for u in wanted.clone() {
		let Some(el) = mount(u) else {
			break;
		};
		order.push(el);
		if !same {
			mounted.push(u);
		}
	}
	let len = order.len() - first;
	for u in held.iter().copied().filter(|&u| u >= wanted.end) {
		if let Some(el) = mount(u) {
			order.push(el);
			held_pairs.push((u, el));
			if !same {
				mounted.push(u);
			}
		}
	}
	if !same {
		m.kids.clear();
		m.kids.reserve(mounted.len());
		for id in mounted.iter().filter_map(|&u| at(u)) {
			m.kids.push(id.to_string());
			if !cx.st.transcript.blocks.listed.contains(id) {
				cx.st.transcript.blocks.listed.insert(Arc::clone(id));
			}
		}
	}
	let range = wanted.start..wanted.start + len;
	// The selected units the app keeps unmounted: copying takes their text
	// from the surface document instead of mounting every unit between a
	// selection's ends.
	let doc = cx.doc();
	for item in cx.ui.missing_item_texts(main) {
		let u = match slot(cold, item) {
			Slot::Unit(u) => u,
			// A jumped selection loads the gap in `needed_chunks`. The
			// placeholder has no text; its replacement gets real item keys.
			Slot::Cold(_) => {
				cx.ui.exclude_item_from_copy(main, item);
				continue;
			},
		};
		let Some(&start) = units.get(u) else {
			continue;
		};
		let end = units.get(u + 1).copied().unwrap_or(ids.len());
		// An md block copies its source in the DOM ([`kinds::md`]): its text
		// is set apart by a blank line like it. The blocks of a unit join
		// as their items would, the unit set apart when either end is.
		let mut blocks = ids[start..end].iter().filter_map(|id| doc.get(id));
		let Some(lead) = blocks.next() else {
			continue;
		};
		let mut text = copy_text(doc, lead);
		let spaced = lead.kind() == Kind::Md;
		let mut last = spaced;
		for block in blocks {
			let md = block.kind() == Kind::Md;
			text.push_str(if last || md { "\n\n" } else { "\n" });
			text.push_str(&copy_text(doc, block));
			last = md;
		}
		cx.ui
			.set_item_text(main, item, Rc::from(text), spaced || last);
	}
	if order == cx.st.transcript.blocks.order && cx.ui.mounted_items(main) == range {
		cx.st.transcript.blocks.next = order;
		cx.st.transcript.blocks.mounted = mounted;
		cx.st.transcript.blocks.held = held_pairs;
		return hydrated;
	}
	let prev = &cx.st.transcript.blocks.order;
	if order != *prev {
		let live: Option<HashSet<NodeId>> =
			(order.len() > 16).then(|| order.iter().copied().collect());
		let mut kept = prev
			.iter()
			.copied()
			.filter(|el| {
				live
					.as_ref()
					.map_or_else(|| order.contains(el), |live| live.contains(el))
			})
			.peekable();
		let mut inserted = false;
		let mut kids = m.kids.iter();
		for &el in &order {
			let same = kept.next_if(|&old| old == el).is_some();
			// `place` inserts before the next block, after any decorations
			// preceding it. That block must reseat them too. A cold chunk's
			// placeholder is no block: nothing seats before it.
			let id = (!cx.ui.has_class(el, "sf-cold-chunk"))
				.then(|| kids.next())
				.flatten();
			if let Some(id) = id
				&& (!same || inserted)
			{
				changed.push(id.clone());
			}
			inserted = !same;
		}
	}
	// The placeholders of cold chunks leaving the window go: one mounts
	// again as it comes back.
	cx.st.transcript.blocks.cold_els.retain(|_, (el, _)| {
		let keep = order.contains(el);
		if !keep {
			cx.ui.remove(*el);
		}
		keep
	});
	place(cx.ui, main, &order);
	cx.ui
		.set_mounted_items_held(main, range.start, &order[first..first + len], &held_pairs);
	cx.st.transcript.blocks.next = std::mem::replace(&mut cx.st.transcript.blocks.order, order);
	cx.st.transcript.blocks.mounted = mounted;
	cx.st.transcript.blocks.held = held_pairs;
	true
}

/// Mounts or draws block `id` of `main` ([`sync_node`]), a unit's first.
/// A block mounted before scrolls back rather than arriving: `.sf-back`
/// skips its arrival animations, which would fade in every block a scroll
/// remounts. So does one already present when the pane returned, even if
/// the transcript's layout budget delayed its mount, and one arriving under
/// a sheet, whose held animations would keep it at its invisible first
/// frame until the sheet goes. The second result reports whether an
/// existing stub was hydrated.
fn mount_block(cx: &mut Cx<'_>, id: &Arc<str>) -> Option<(NodeId, bool)> {
	// A folded block starting a unit (the decorations of its run seat
	// before it) mounts as a lightweight stub (its whole tree is hidden
	// anyway) or keeps the stub it has; `sync_node` hydrates it in place
	// when the fold opens.
	if cx.st.transcript.blocks.folded.contains(&**id) {
		let node = cx.doc().get(id)?;
		let born = cx.doc().birth_epoch(node);
		if let Some(m) = cx.st.nodes.get_mut(&**id) {
			if m.born == born {
				m.drawn = cx.st.walk.pass;
				return Some((m.el, false));
			}
			// A delete and add can reuse the wire id between draws. Its
			// previous element and children are not this block's stub.
			drop_node(cx.ui, cx.st, cx.surface.doc(), id);
		}
		if cx.st.walk.orphans.contains_key(&**id) {
			return sync_node(cx, id).map(|el| (el, false));
		}
		let el = cx.ui.create(kinds::tag(node));
		cx.ui.add_class(el, "sf");
		cx.ui.add_class(el, "sf-work");
		cx.ui.add_class(el, "sf-folded");
		cx.ui.set_attr(el, "data-id", id.to_string());
		let mut m = Mounted::new(node, el, born);
		m.folded_stub = true;
		m.drawn = cx.st.walk.pass;
		cx.st.nodes.insert(id.to_string(), m);
		return Some((el, false));
	}
	let prior = cx.st.nodes.get(&**id);
	let was_stub = prior.is_some_and(|m| m.folded_stub);
	let blocks = &cx.st.transcript.blocks;
	let back = prior.is_none()
		&& (cx.st.out_of_sight()
			|| cx.st.transcript.covered
			|| cx.st.host.hibernated
			|| cx.surface.paged().is_some()
			|| blocks.listed.contains(id)
			|| cx
				.doc()
				.get(id)
				.is_some_and(|node| cx.st.settled_on_return(cx.doc().birth_epoch(node))));
	let el = sync_node(cx, id)?;
	if back {
		cx.ui.add_class(el, "sf-back");
	}
	Some((el, was_stub))
}

/// Visible burst in small-block credits, shared across fit and host rounds.
/// A screenful of short messages shows immediately without treating a
/// multi-page reply as a single short message.
const VISIBLE_MOUNT: usize = 12;

/// Mounts the units (first block indices `units`) the clip shows at once,
/// then grows the window over the remaining frame budget. A first or
/// returning fill hides its region only until the visible units are in;
/// the lookahead follows over the next frames. A unit costs what its first
/// block does, the only one it mounts, and a folded one nothing: it mounts
/// as a stub, so a long folded transcript fills in one layout.
fn paced(
	cx: &mut Cx<'_>,
	wanted: Range<usize>,
	ids: &[Arc<str>],
	units: &[usize],
	cold: &[Cold],
) -> Range<usize> {
	if !cx.st.transcript.paced(cx.env.visible) {
		return wanted;
	}
	let main = cx.st.regions[0];
	let mounted = cx.ui.mounted_items(main);
	let now = cx.ui.frame_count();
	if !mounted.is_empty() && !cx.st.transcript.fill.hidden {
		cx.st.transcript.fill.held = Some(now);
	}
	let held = mounted.start.max(wanted.start)..mounted.end.min(wanted.end);
	let blocks = &cx.st.transcript.blocks;
	let doc = cx.doc();
	let cost = |u: usize| {
		// A cold chunk mounts as an empty placeholder: free.
		let Slot::Unit(unit) = slot(cold, u) else {
			return 0;
		};
		let id = &ids[units[unit]];
		if held.contains(&u) || blocks.folded.contains(&**id) {
			0
		} else {
			blocks.wraps.cost(doc, id).unwrap_or(1)
		}
	};
	let charge = |range: Range<usize>| range.map(cost).sum::<usize>();
	let charged = charge(wanted.clone());
	if charged == 0 {
		return wanted;
	}
	let visible = cx.ui.visible_items(main);
	let visible = visible.start.max(wanted.start)..visible.end.min(wanted.end);
	let from_bottom =
		visible.is_empty() || (wanted.end - visible.end) <= (visible.start - wanted.start);
	let fill = &mut cx.st.transcript.fill;
	// A resize can leave the view past the content's end until the pane
	// scrolls, a round later: the blocks that let go come back as they were,
	// neither hidden nor waiting for credits.
	let lost =
		mounted.is_empty() && !cx.st.transcript.back && fill.held.is_some_and(|at| at + 1 >= now);
	let frame = Some(now);
	if fill.frame != frame {
		fill.frame = frame;
		fill.left = FILL_BLOCKS;
		fill.visible = VISIBLE_MOUNT;
	}
	// Only a reader looking at the pane needs a screenful immediately.
	let visible_cost = if cx.env.visible {
		charge(visible.clone())
	} else {
		0
	};
	let immediate = cx.env.visible
		&& !visible.is_empty()
		&& (fill.replacing || lost || visible_cost <= fill.visible);
	if lost {
		// With nothing in the clip yet, the block at its edge.
		fill.left = fill.left.max(FILL_BLOCKS);
	}
	if !fill.hidden
		&& !fill.replacing
		&& !lost
		&& !immediate
		&& (mounted.is_empty() || (cx.st.transcript.back && held.is_empty()))
		&& charged > FILL_BLOCKS
	{
		tracing::debug!(sf = cx.st.sf, blocks = wanted.len(), "paced fill started");
		cx.ui.add_class(main, "sf-filling");
		fill.hidden = true;
	}
	if charged <= fill.left {
		fill.left -= charged;
		fill.visible = fill.visible.saturating_sub(charged);
		return wanted;
	}
	let mut window = if immediate {
		fill.left = fill.left.saturating_sub(visible_cost);
		fill.visible = fill.visible.saturating_sub(visible_cost);
		fill.hidden = false;
		cx.ui.remove_class(main, "sf-filling");
		let joined = !held.is_empty() && held.start <= visible.end && visible.start <= held.end;
		let window = if joined {
			held.start.min(visible.start)..held.end.max(visible.end)
		} else {
			visible.clone()
		};
		if mounted.is_empty() || cx.st.transcript.back {
			return window;
		}
		window
	} else if !held.is_empty()
		&& (visible.is_empty() || (held.start < visible.end && visible.start < held.end))
	{
		held.clone()
	} else {
		// On a jump, begin at the edge the reader will see, never at the
		// far end of the lookahead.
		let edge = if visible.is_empty() {
			&wanted
		} else {
			&visible
		};
		let at = if from_bottom { edge.end } else { edge.start };
		at..at
	};
	while window != wanted {
		let up = if !visible.is_empty() && window.start > visible.start {
			true
		} else if !visible.is_empty() && window.end < visible.end {
			false
		} else {
			window.end == wanted.end || (from_bottom && window.start > wanted.start)
		};
		let index = if up { window.start - 1 } else { window.end };
		let cost = cost(index);
		// A block larger than the whole allowance gets a frame of its own.
		// Folded stubs can still join the window on zero credits.
		let spend = cost.min(FILL_BLOCKS);
		if spend > fill.left {
			break;
		}
		fill.left -= spend;
		fill.visible = fill.visible.saturating_sub(cost);
		if up {
			window.start = index;
		} else {
			window.end += 1;
		}
	}
	window
}

/// Ends the paced first fill ([`Filling`]) once the visible blocks are in and
/// this frame mounted none for it (the measurements of the last it mounted
/// may widen the window): `main` fades in (at once when a hidden sync
/// completed it). The off-screen lookahead may still be filling.
pub(super) fn end_fill(cx: &mut Cx<'_>) {
	let main = cx.st.regions[0];
	let fill = &mut cx.st.transcript.fill;
	fill.replacing = false;
	if !fill.hidden {
		return;
	}
	let mounting =
		cx.env.visible && fill.frame == Some(cx.ui.frame_count()) && fill.left < FILL_BLOCKS;
	if mounting {
		return;
	}
	// Reveal as soon as the visible blocks are mounted, not when the whole
	// off-screen lookahead is: the pane shows its content first.
	let visible = cx.ui.visible_items(main);
	let mounted = cx.ui.mounted_items(main);
	let visible_ready =
		visible.is_empty() || (mounted.start <= visible.start && mounted.end >= visible.end);
	if !visible_ready {
		return;
	}
	fill.hidden = false;
	tracing::debug!(sf = cx.st.sf, blocks = cx.ui.mounted_items(main).len(), "paced fill ended");
	cx.ui.remove_class(main, "sf-filling");
	if !cx.env.visible {
		return;
	}
	fill.fade = Some(cx.ui.animate(
		main,
		vec![
			Keyframe::new().set(Property::Opacity, 0.0_f32),
			Keyframe::new().set(Property::Opacity, 1.0_f32),
		],
		timing(FILL_FADE_MS, stencil_kit::motion::OUT, Fill::None),
	));
}

#[cfg(test)]
mod tests {
	use super::*;

	fn reference_wrap(s: &str) -> Wrap {
		let mut wrap = Wrap::empty();
		let mut lines = Lines { col: 0, line: |cells, filled| wrap.push_line(cells, filled) };
		lines.text(s);
		wrap.compute_cost();
		wrap
	}

	fn assert_same_wrap(actual: &Wrap, expected: &Wrap, label: &str) {
		assert_eq!(actual.fixed, expected.fixed, "{label}: fixed");
		assert_eq!(actual.total, expected.total, "{label}: total");
		assert_eq!(actual.cost, expected.cost, "{label}: cost");
		assert_eq!(actual.wide, expected.wide, "{label}: wide");
	}

	#[test]
	fn incremental_text_wrap_matches_full_scan_across_streaming_and_edits() {
		let long = "a".repeat(ESTIMATE_COLS + 25);
		let wide_cjk = "漢".repeat(ESTIMATE_COLS);
		let steps = [
			String::new(),
			String::from("hello"),
			String::from("hello\n"),
			String::from("hello\n\n"),
			format!("hello\n\n{long}"),
			format!("hello\n\n{long} extra"),
			format!("hello\n\n{long} extra\n{wide_cjk}"),
			format!("hello\n\n{long} extra\n{wide_cjk}👨\u{200d}👩\u{200d}👧\nend\tcol"),
			// Non-append prefix edit falls back cleanly.
			format!("CHANGED\n{long}\nshort"),
			String::from("single line"),
		];
		let mut current = Wrap::from_text(&steps[0], Vec::new());
		assert_same_wrap(&current, &reference_wrap(&steps[0]), "step 0");
		for (i, s) in steps.iter().enumerate().skip(1) {
			current = Wrap::update_text(current, s);
			assert_same_wrap(&current, &reference_wrap(s), &format!("step {i}"));
		}
	}

	struct Transcript {
		ui:     stencil_ui::Document,
		view:   View,
		screen: stencil_term::Screen,
		seq:    u64,
	}

	impl Transcript {
		fn new() -> Self {
			let mut ui = stencil_ui::Document::new();
			let host = ui.body();
			let view = View::mount(&mut ui, Hosts { main: host, dock: host, layer: host });
			let mut screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
				surfaces: true,
				..stencil_term::Config::default()
			});
			screen
				.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\",\"role\":\"omp.session\"}\x1b\\");
			Self { ui, view, screen, seq: 0 }
		}

		fn frame(&mut self, ops: serde_json::Value) {
			self.seq += 1;
			let frame = serde_json::json!({"sf":"s1", "s":self.seq, "ops":ops});
			self
				.screen
				.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
			let surfaces = self.screen.surfaces();
			let surface = surfaces.active_inline().expect("inline surface");
			let env = Env {
				surfaces,
				dark: false,
				reduce_motion: false,
				font: DESIGN_FONT,
				ui_font: DESIGN_FONT,
				cell: stencil_math::Size::new(8.0, 17.0),
				advance: 8.0,
				now: self.ui.now,
				visible: true,
				sized_headings: false,
				theme_markdown: false,
				split_diffs: false,
				plain_ask: false,
				tab_width: TAB_WIDTH,
				fold_work: false,
				fold_finished: false,
				expand_thoughts: false,
				thought_lines: 1,
				wrap_code: false,
				chat: Chat::default(),
				focused: true,
				fold_unfocused: false,
				window_focused: true,
				phone: false,
				compact: false,
				caption: Default::default(),
				place: Place::default(),
				dir: "",
				tags: Tags::default(),
				chat_width: ChatWidth::default(),
				times: crate::MessageTimes::default(),
				intro: Intro::default(),
				settings_window: false,
				native_editing: true,
				markdown_composer: false,
				plain_links: false,
				run_code: false,
				native_output: true,
				images: None,
				images_version: 0,
				attach: false,
				draft_editor: false,
				web: None,
			};
			self.view.sync(&mut self.ui, surface, &env);
			assert!(self.view.crash_why().is_none(), "{:?}", self.view.crash_why());
		}

		fn settle(&mut self) {
			let surfaces = self.screen.surfaces();
			let surface = surfaces.active_inline().expect("inline surface");
			let env = Env {
				surfaces,
				dark: false,
				reduce_motion: false,
				font: DESIGN_FONT,
				ui_font: DESIGN_FONT,
				cell: stencil_math::Size::new(8.0, 17.0),
				advance: 8.0,
				now: self.ui.now,
				visible: true,
				sized_headings: false,
				theme_markdown: false,
				split_diffs: false,
				plain_ask: false,
				tab_width: TAB_WIDTH,
				fold_work: false,
				fold_finished: false,
				expand_thoughts: false,
				thought_lines: 1,
				wrap_code: false,
				chat: Chat::default(),
				focused: true,
				fold_unfocused: false,
				window_focused: true,
				phone: false,
				compact: false,
				caption: Default::default(),
				place: Place::default(),
				dir: "",
				tags: Tags::default(),
				chat_width: ChatWidth::default(),
				times: crate::MessageTimes::default(),
				intro: Intro::default(),
				settings_window: false,
				native_editing: true,
				markdown_composer: false,
				plain_links: false,
				run_code: false,
				native_output: true,
				images: None,
				images_version: 0,
				attach: false,
				draft_editor: false,
				web: None,
			};
			for _ in 0..4 {
				self.ui.now += 16.0;
				self.view.sync(&mut self.ui, surface, &env);
				self.ui.begin_layout_batch();
				let ui = &mut self.ui;
				let view = &mut self.view;
				stencil_ui::finish_layout_with(
					&mut (ui, view),
					|(ui, _)| ui,
					|(ui, view)| {
						view.fit(ui, surface, &env);
					},
				);
			}
			assert!(self.view.crash_why().is_none(), "{:?}", self.view.crash_why());
		}

		fn stats(&self) -> (usize, usize, usize, usize, usize) {
			let st = self.view.st.borrow();
			let t = &st.transcript.blocks.wraps.tail;
			(t.tail_updates, t.tail_appends, t.full_scans, t.inc_regroups, t.full_regroups)
		}
	}

	#[test]
	fn tail_update_fast_path_syncs_only_tail_block() {
		let mut t = Transcript::new();
		t.frame(serde_json::json!([
			["add", "main", "s1", null, {"id":"main", "k":"col", "c":[
				{"id":"b0", "k":"md", "p":{"text":"prompt", "role":"omp.user"}},
				{"id":"b1", "k":"md", "p":{"text":"first reply"}},
				{"id":"b2", "k":"md", "p":{"text":"hello", "stream":true}}
			]}],
			["add", "dock", "s1", null, {"id":"dock", "k":"col", "c":[
				{"id":"d0", "k":"text", "p":{"text":"1 tok"}}
			]}]
		]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (0, 0, 1, 0, 1));

		// Pure tail token stream hits O(1) tail-update fast path.
		t.frame(serde_json::json!([["set", "b2", {"text":"hello world", "stream":true}]]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (1, 0, 1, 0, 1));

		// Dock stats update followed by tail token stream also hits O(1) fast
		// path.
		t.frame(serde_json::json!([
			["set", "d0", {"text":"2 tok"}],
			["set", "b2", {"text":"hello world!", "stream":true}]
		]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (2, 0, 1, 0, 1));

		let main = t.view.main_region();
		assert_eq!(t.ui.items_len(main), 3);
		let st = t.view.st.borrow();
		assert_eq!(st.transcript.blocks.units, vec![0, 1, 2]);
		assert_eq!(st.transcript.blocks.sigs.len(), 3);
	}

	#[test]
	fn tail_append_fast_path_appends_incrementally() {
		<stencil_effects::Effects as stencil_ui::Plugin>::register();
		let mut ui = stencil_ui::Document::new();
		<stencil_effects::Effects as stencil_ui::Plugin>::install(&mut ui);
		stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
		stencil_kit::add_sheets(&mut ui, crate::SHEETS);
		ui.set_viewport(800.0, 600.0, 1.0);
		assert!(
			ui.add_sheet("pager.css", ".pager { height: 600px; overflow-y: auto }")
				.is_empty()
		);
		let body = ui.body();
		let pager = ui.create(stencil_ui::Tag::Div);
		ui.add_class(pager, "pager");
		ui.append(body, pager);
		let mut view = View::mount(&mut ui, Hosts { main: pager, dock: body, layer: body });
		view.pace(false);
		let mut screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..stencil_term::Config::default()
		});
		screen.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\",\"role\":\"omp.session\"}\x1b\\");
		let mut t = Transcript { ui, view, screen, seq: 0 };
		t.frame(serde_json::json!([
			["add", "main", "s1", null, {"id":"main", "k":"col", "c":[
				{"id":"b0", "k":"md", "p":{"text":"hi", "role":"omp.user"}},
				{"id":"b1", "k":"md", "p":{"text":"reply", "stream":true}}
			]}]
		]));
		t.settle();
		let (_, _, fs0, _, fr0) = t.stats();

		// Bare single-block append at the tail skips the full block/group scan.
		t.frame(serde_json::json!([
			["add", "b2", "main", null, {"id":"b2", "k":"md", "p":{"text":"next", "role":"omp.user"}}]
		]));
		t.settle();
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (0, 1, fs0, 1, fr0));

		// Previous-tail edit + single-block tail append updates both the edited
		// previous tail's visible text/prompt mark and the appended block while
		// preserving a scroll anchor set on the previous tail.
		let main = t.view.main_region();
		let b2_top = t.ui.item_top(main, 2);
		t.ui.set_scroll_anchor(main, Some(b2_top + 4.0));
		t.frame(serde_json::json!([
			["set", "b2", {"text":"next edited"}],
			["add", "b3", "main", null, {"id":"b3", "k":"md", "p":{"text":"answer"}}]
		]));
		t.settle();
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (0, 2, fs0, 2, fr0));

		assert_eq!(t.ui.items_len(main), 4);
		let held = t
			.ui
			.scroll_anchor(main)
			.expect("scroll anchor on previous tail must remain set");
		assert!(
			(held - t.ui.item_top(main, 2) - 4.0).abs() < 1.0,
			"scroll anchor must track b2 across edit + tail append"
		);
		let text = t.ui.text_content(main);
		assert!(text.contains("hi"), "initial prompt visible: {text:?}");
		assert!(
			text.contains("next edited"),
			"edited previous tail must reach UI: text={text:?} mounted={:?} wanted={:?} pending={} \
			 len={} units={:?} waiting={} fit_pending={} regroup={} needs_flush={} has_box={}",
			t.ui.mounted_items(main),
			t.ui.wanted_items(main),
			t.ui.items_pending(main),
			t.ui.items_len(main),
			t.view.st.borrow().transcript.blocks.units,
			t.view.st.borrow().fit.waiting,
			t.view.st.borrow().fit.pending.is_some(),
			t.view.st.borrow().transcript.blocks.regroup,
			t.ui.needs_flush(),
			t.ui.node(main).layout().has_box,
		);
		assert!(text.contains("answer"), "appended tail must reach UI: {text:?}");

		let surface = t.screen.surfaces().active_inline().expect("inline surface");
		let marks = t.view.marks(&mut t.ui, surface).expect("prompt marks");
		let labels: Vec<&str> = marks.iter().map(|m| &*m.label).collect();
		assert_eq!(labels, vec!["hi", "next edited"]);
	}

	#[test]
	fn mid_list_edit_removal_and_insert_fall_back_cleanly() {
		let mut t = Transcript::new();
		t.frame(serde_json::json!([
			["add", "main", "s1", null, {"id":"main", "k":"col", "c":[
				{"id":"b0", "k":"md", "p":{"text":"zero"}},
				{"id":"b1", "k":"md", "p":{"text":"one"}},
				{"id":"b2", "k":"md", "p":{"text":"two"}}
			]}]
		]));
		let (tu0, ta0, fs0, ir0, fr0) = t.stats();

		// Mid-list edit (touching `b0` instead of tail `b2`) falls back to full
		// scan.
		t.frame(serde_json::json!([["set", "b0", {"text":"zero updated"}]]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (tu0, ta0, fs0 + 1, ir0, fr0));

		// Mid-list insert (before `b1`) falls back to full scan and full regroup.
		t.frame(serde_json::json!([
			["add", "b_mid", "main", "b1", {"id":"b_mid", "k":"md", "p":{"text":"middle"}}]
		]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (tu0, ta0, fs0 + 2, ir0, fr0 + 1));
		assert_eq!(t.ui.items_len(t.view.main_region()), 4);
		{
			let st = t.view.st.borrow();
			assert_eq!(st.transcript.blocks.sigs["b_mid"].0, 1);
			assert_eq!(st.transcript.blocks.sigs["b1"].0, 2);
			assert_eq!(st.transcript.blocks.sigs["b2"].0, 3);
		}

		// Removal falls back to full scan, prunes maps, and regroups cleanly.
		t.frame(serde_json::json!([["del", "b_mid"]]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (tu0, ta0, fs0 + 3, ir0, fr0 + 2));
		assert_eq!(t.ui.items_len(t.view.main_region()), 3);
		{
			let st = t.view.st.borrow();
			assert!(!st.transcript.blocks.keys.contains_key("b_mid"));
			assert!(!st.transcript.blocks.sigs.contains_key("b_mid"));
			assert_eq!(st.transcript.blocks.sigs["b1"].0, 1);
			assert_eq!(st.transcript.blocks.sigs["b2"].0, 2);
			assert_eq!(st.transcript.blocks.units, vec![0, 1, 2]);
		}

		// Streaming into the tail after fallback resumes the O(1) tail-update
		// path.
		t.frame(serde_json::json!([["set", "b2", {"text":"two streamed"}]]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (tu0 + 1, ta0, fs0 + 3, ir0, fr0 + 2));
	}

	#[test]
	fn dock_inside_main_falls_back_to_full_scan() {
		let mut t = Transcript::new();
		t.frame(serde_json::json!([
			["add", "main", "s1", null, {"id":"main", "k":"col", "c":[
				{"id":"dock", "k":"md", "p":{"text":"nested dock block"}},
				{"id":"b1", "k":"md", "p":{"text":"tail", "stream":true}}
			]}]
		]));
		let (tu0, ta0, fs0, ir0, fr0) = t.stats();

		// Editing a `"dock"` node that is a child of `main` plus updating the
		// tail must NOT take the O(1) tail-update fast path.
		t.frame(serde_json::json!([
			["set", "dock", {"text":"nested dock updated"}],
			["set", "b1", {"text":"tail updated", "stream":true}]
		]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (tu0, ta0, fs0 + 1, ir0, fr0));

		// Editing `"dock"` inside `main` plus appending a new tail block must
		// NOT take the O(1) tail-append fast path either.
		t.frame(serde_json::json!([
			["set", "dock", {"text":"nested dock updated again"}],
			["add", "b2", "main", null, {"id":"b2", "k":"md", "p":{"text":"appended"}}]
		]));
		let (tu, ta, fs, ir, fr) = t.stats();
		assert_eq!((tu, ta, fs, ir, fr), (tu0, ta0, fs0 + 2, ir0, fr0 + 1));
	}
}
