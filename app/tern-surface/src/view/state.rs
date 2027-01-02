//! [`State`]'s queries and the local changes kinds and handlers record
//! between syncs.

use std::{collections::hash_map::Entry, ops::Deref};

use super::*;

/// Mounted nodes by id, with sparse indexes for the kinds consulted by
/// keyboard routing. Only shared access dereferences to the underlying map:
/// structural changes must update the indexes too.
#[derive(Default)]
pub struct Nodes {
	all:     HashMap<String, Mounted>,
	by_kind: HashMap<Kind, HashSet<String>>,
}

impl Deref for Nodes {
	type Target = HashMap<String, Mounted>;

	fn deref(&self) -> &Self::Target {
		&self.all
	}
}

/// A detached node keeps both keys so drawing or fitting it in place
/// doesn't copy its id on every pass.
pub(crate) struct MountKey {
	id:      String,
	indexed: Option<String>,
}

impl From<String> for MountKey {
	fn from(id: String) -> Self {
		Self { id, indexed: None }
	}
}

impl Nodes {
	fn indexed(kind: Kind) -> bool {
		matches!(
			kind,
			Kind::Picker
				| Kind::Overlay
				| Kind::Prefs
				| Kind::Doc
				| Kind::Checklist
				| Kind::Editor
				| Kind::Input
		)
	}

	/// Drawn ids and mounts for a keyboard or layer query.
	pub(crate) fn entries_of_kind(&self, kind: Kind) -> impl Iterator<Item = (&String, &Mounted)> {
		debug_assert!(Self::indexed(kind));
		self
			.by_kind
			.get(&kind)
			.into_iter()
			.flatten()
			.map(|id| (id, &self.all[id]))
	}

	/// Drawn mounts for a keyboard or layer query.
	pub(crate) fn of_kind(&self, kind: Kind) -> impl Iterator<Item = &Mounted> {
		self.entries_of_kind(kind).map(|(_, m)| m)
	}

	/// Updates a mounted node in place. A kind change detaches it first.
	pub(crate) fn get_mut(&mut self, id: &str) -> Option<&mut Mounted> {
		self.all.get_mut(id)
	}

	/// Visits mounted state without changing the nodes' identities.
	pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut Mounted> {
		self.all.values_mut()
	}

	/// Mounts or replaces a node, including a detached node changing kind.
	pub(crate) fn insert(&mut self, key: impl Into<MountKey>, m: Mounted) {
		let MountKey { id, mut indexed } = key.into();
		let entry = self.all.entry(id);
		if let Entry::Occupied(old) = &entry
			&& Self::indexed(old.get().kind)
		{
			indexed = self
				.by_kind
				.get_mut(&old.get().kind)
				.unwrap()
				.take(old.key());
		}
		if Self::indexed(m.kind) {
			self
				.by_kind
				.entry(m.kind)
				.or_default()
				.insert(indexed.unwrap_or_else(|| entry.key().clone()));
		}
		entry.insert_entry(m);
	}

	/// Detaches a node for drawing, fitting or removal.
	pub(crate) fn remove_entry(&mut self, id: &str) -> Option<(MountKey, Mounted)> {
		let (id, m) = self.all.remove_entry(id)?;
		let indexed = if Self::indexed(m.kind) {
			self.by_kind.get_mut(&m.kind).unwrap().take(&id)
		} else {
			None
		};
		Some((MountKey { id, indexed }, m))
	}

	/// Unmounts a node from both the id and kind lookups.
	pub(crate) fn remove(&mut self, id: &str) -> Option<Mounted> {
		self.remove_entry(id).map(|(_, m)| m)
	}
}

impl Drop for State {
	/// Leaves the finished highlights of the code and diff blocks still
	/// drawn in the app-wide [`kinds::code::Memo`], so a view showing them
	/// again (the session reopened, the pane back) paints them at once.
	fn drop(&mut self) {
		for m in self
			.nodes
			.values_mut()
			.chain(self.walk.orphans.values_mut())
		{
			kinds::keep_highlight(m);
		}
	}
}

impl State {
	/// `px` window px as the CSS px of a region's styles, which its zoom
	/// multiplies back.
	pub fn css(&self, px: f32) -> f32 {
		px / self.zoom
	}

	/// The regions' text line height in their CSS px (`--sf-lh`):
	/// [`SANS_LINE`] in sans regions, else the terminal's line. Rows,
	/// strides and `{"lines":N}` extents of region text count in it; mono
	/// kinds (code, diff, editor, json) keep [`Self::line`].
	pub fn line_css(&self) -> f32 {
		if self.sans {
			SANS_LINE
		} else {
			self.css(self.line)
		}
	}

	/// [`Self::line_css`] in window px: what estimates and measured
	/// heights of region text count lines in.
	pub fn text_line(&self) -> f32 {
		if self.sans {
			SANS_LINE * self.zoom
		} else {
			self.line
		}
	}

	/// The terminal's font size, cell and face advance (px) the DOM was
	/// drawn with ([`Env::advance`]).
	pub(crate) fn grid(&self) -> (f32, Size, f32) {
		let (font, _, w, h, advance) = self.look.metrics;
		#[expect(clippy::cast_precision_loss, reason = "px in 1/100, far below 2^24")]
		let px = |v: u32| v as f32 / 100.0;
		(px(font), Size::new(px(w), px(h)), px(advance))
	}

	/// The index in `main`'s children of the top-level block holding node
	/// `id`; `None` when `id` is not in `main`.
	pub(super) fn block_index(doc: &Document, id: &str) -> Option<usize> {
		let mut block = doc.get(id)?;
		while block.parent() != Some("main") {
			block = doc.get(block.parent()?)?;
		}
		doc.get("main")?
			.children()
			.iter()
			.position(|kid| **kid == *block.id())
	}

	/// Where `main`'s top-level block holding node `id` sits, drawn or not:
	/// its `(top, height)` in `main`'s px (from its border box) by the
	/// units' laid-out, else estimated, extents, a block joining a unit
	/// ([`Blocks`]) at its unit's. `None` when `id` is not in `main` or
	/// `main`'s items are not taken yet.
	pub(super) fn estimate(
		&self,
		ui: &stencil_ui::Document,
		doc: &Document,
		id: &str,
	) -> Option<(f32, f32)> {
		let main = self.regions[0];
		let unit = self.transcript.blocks.unit(Self::block_index(doc, id)?)?;
		if unit >= ui.items_len(main) {
			return None;
		}
		let e = ui.item_extent(main, unit);
		let top = ui.node(main).layout().border.top + ui.item_top(main, unit);
		Some((top, (e.px - e.after).max(0.0)))
	}

	/// Whether a sync with `surface`, `env` and their `look`
	/// ([`View::sync`]) has nothing to draw: what the last one drew from
	/// holds, and nothing local (a toggle, an action, an unfolding
	/// composer) waits. Refits, windows to pick again and overlays
	/// following their anchors are [`View::fit`]'s.
	pub(super) fn idle(
		&self,
		surface: &Surface,
		env: &Env<'_>,
		look: (u32, u32, u32, u32, u32),
	) -> bool {
		!self.dirty
			&& !(self.editing.waiting && !self.host.offline)
			&& !self.look.force
			&& !self.transcript.blocks.regroup
			&& self.pointer.acts.is_empty()
			&& self.composer.fold.unfold_end.is_none()
			&& self.look.metrics == look
			&& self.look.split_diffs == env.split_diffs
			&& self.look.tab_width == env.tab_width
			&& (self.look.fold_work, self.look.expand_thoughts) == env.transcript_folds(surface)
			&& self.look.fold_finished == env.fold_finished
			&& self.look.wrap_code == env.wrap_code
			&& self.look.markdown == env.markdown_composer
			&& self.look.chat == env.chat
			&& self.look.chat_width == env.chat_width
			&& self.look.times == env.times
			&& self.look.intro == env.intro
			&& self.look.compact == env.compact
			&& self.look.run_code == env.run_code
			&& self.look.native_output == env.native_output
			&& self.sf == surface.id()
			&& self.sync.role.as_deref() == surface.role()
			&& self.sans == (surface.font() == SurfaceFont::Sans)
			&& self.sync.app.as_deref() == env.surfaces.app()
			&& self.sync.sheets_version == surface.sheets_version()
			&& self.resources.blob_version == env.surfaces.blob_version()
			&& self.resources.images_version == env.images_version
			&& !kinds::md::needs_pace(self, surface.doc(), env.now)
			&& self
				.clocks
				.rails
				.values()
				.all(|&t| !self.out_of_sight() && env.now < t)
			&& (!self.out_of_sight()
				|| self
					.clocks
					.rates
					.values()
					.all(|(_, rate, _, settled)| *settled && !rate.moving(env.now)))
			&& self.look.thought_lines == env.thought_lines
			&& self
				.sync
				.drawn
				.as_ref()
				.is_some_and(|d| d.holds(surface, env))
	}

	/// Whether a node was already in the document when the view returned,
	/// even if layout had not mounted it yet.
	pub(crate) fn settled_on_return(&self, birth: EpochId) -> bool {
		!birth.newer_than(self.host.settled_through)
	}

	/// Whether a notice last changed at `epoch` came while the view was out
	/// of sight, even if layout mounts it only now.
	pub(crate) fn old_notice(&self, epoch: EpochId) -> bool {
		!self.host.visible || !epoch.newer_than(self.host.notices_through)
	}

	/// Whether a node was added as the view watched, rather than coming
	/// into reach from a document it already held.
	pub(crate) fn arrived(&self, epoch: EpochId) -> bool {
		// Nothing arrives with the screen first drawn, nor with a document
		// read anew: only after a baseline of this instance.
		let since = epoch.baseline(self.sync.since);
		since.is_some() && epoch.newer_than(since) && !self.settled_on_return(epoch)
	}

	/// Whether a [`View::fit`] now would find nothing due and change
	/// nothing: the last one left the documents as it found them
	/// ([`Settled`]), the surface's (its `reveal` and `scroll` requests
	/// too) has not changed since, nothing local waits ([`State::quiet`]),
	/// and the UI document either has not changed at all (its generation
	/// moves with every DOM, style, layout and scroll change) or changed
	/// nothing the fits read ([`State::still`]).
	pub(super) fn fit_idle(&self, ui: &stencil_ui::Document, surface: &Surface) -> bool {
		self
			.fit
			.settled
			.is_some_and(|settled| settled.doc == surface.doc().epoch() && self.ui_idle(ui, &settled))
	}

	/// The UI-document half of [`Self::fit_idle`]: an unchanged generation
	/// and placement need no further reads, else [`Self::still`] decides.
	pub(super) fn ui_idle(&self, ui: &stencil_ui::Document, settled: &Settled) -> bool {
		!ui.needs_flush()
			&& self.quiet(ui)
			&& ((settled.generation == ui.generation() && settled.placement == ui.placement_epoch())
				|| self.still(ui, settled))
	}

	/// Whether the UI document, changed since `settled` was taken, still
	/// shows this view what its fits read of it: the change was elsewhere
	/// in the window (another pane streaming, a row hovered).
	///
	/// It does not once any of these moved: style or layout work is pending
	/// (what the next flush lays out is not known yet); a region's layout
	/// revision (every box the fits measure is inside one: a node's size,
	/// the composer bar's width, a clipped node's overflow); what the host
	/// shows of a region (it scrolled or resized the view); `main`'s row
	/// gap; or what a fitter's own trigger watches ([`Mounted::fitted`]:
	/// scrolling inside the view, its rows' extents). Never on the phone,
	/// with a toast kept or a hover card drawn: their fits follow window
	/// positions, which none of the above tells.
	///
	/// The document's placement epoch is compared first: no layout pass,
	/// scroll or viewport change since `settled` moved none of the regions,
	/// what they show, or a fitter's box, sight or rows, so those reads
	/// (each [`stencil_ui::Document::visible_part`] an ancestor walk) are
	/// skipped while the last fit pass left its fitters fitted.
	pub(super) fn still(&self, ui: &stencil_ui::Document, settled: &Settled) -> bool {
		let same_placement = settled.placement == ui.placement_epoch()
			&& (self.fit.layout.is_some() || self.fit.fitters.is_empty());
		let regions = self.regions;
		!ui.needs_flush()
			&& !self.host.phone
			&& self.chrome.toasts.is_empty()
			&& (same_placement
				|| (regions.map(|el| ui.layout_revision(el)) == settled.layout
					&& regions.map(|el| fit_sight(ui, el)) == settled.sight
					&& self.fit.fitters.iter().all(|(id, when)| {
						self
							.nodes
							.get(id)
							.is_none_or(|m| m.fitted(ui, regions, *when))
					})))
			&& spacing(ui, regions[0]) == self.transcript.spacing
			&& !ui
				.children(regions[2])
				.iter()
				.any(|&c| ui.has_class(c, "sf-hovercard"))
	}

	/// Whether nothing local waits for a fit: queued fits, arrivals, folds,
	/// a glide, a pin, a find match, the bar's own due fit, a paced fill to
	/// end ([`Filling`]). Windows that still want items and overlays fitted
	/// on every pass always fit.
	pub(super) fn quiet(&self, ui: &stencil_ui::Document) -> bool {
		!self.transcript.fill.hidden
			&& self.refit.is_empty()
			&& self.fit.due.is_empty()
			&& self.dock_motion.arrivals.is_empty()
			&& self.composer.fold.due.is_empty()
			&& self.walk.orphans.is_empty()
			&& self.dock_motion.flip.is_none()
			&& !self.chrome.transitions.pending()
			&& !self
				.chrome
				.work_review
				.as_ref()
				.is_some_and(|review| review.fit_due(ui))
			&& self.scrolling.pin.is_none()
			&& self.scrolling.unfold.is_none()
			&& self.scrolling.hit.is_none()
			&& self.scrolling.scrolled.is_some()
			&& !self.composer.bar.due()
			&& !ui.items_pending(self.regions[0])
			&& self.fit.tracked.iter().all(|&c| !ui.items_pending(c))
			&& self
				.fit
				.fitters
				.values()
				.all(|when| !when.always && when.items.is_none_or(|c| !ui.items_pending(c)))
	}

	/// Registers `container`, an engine virtual container a kind mounts
	/// items into ([`stencil_ui::Document::wanted_items`]), for
	/// [`View::window_pending`]. Idempotent; removed elements are dropped at
	/// the next sync.
	pub(crate) fn track_items(&mut self, container: NodeId) {
		self.fit.tracked.insert(container);
	}

	/// Registers node `id`'s fit to run `when` ([`FitWhen`]).
	pub(crate) fn fitter(&mut self, id: &str, when: FitWhen) {
		match self.fit.fitters.get_mut(id) {
			Some(old) if *old == when => {},
			Some(old) => {
				*old = when;
				self.fit.layout = None;
				self.fit.placement = None;
			},
			None => {
				self.fit.fitters.insert(id.to_owned(), when);
				self.fit.layout = None;
				self.fit.placement = None;
			},
		}
	}
}

impl State {
	/// Node `id`'s own click action (`actions.click`), which a kind's
	/// default click gives way to.
	pub fn click_act(&self, id: &str) -> Option<&str> {
		self.pointer.actions.get(id)?.click.as_deref()
	}

	/// Whether node `id`'s own menu (`actions.menu`) has an entry, at any
	/// depth, whose action is named `name` (what comes before a `=`).
	pub(crate) fn menu_lists(&self, id: &str, name: &str) -> bool {
		fn lists(items: &[MenuItem], name: &str) -> bool {
			items.iter().any(|i| {
				let own = i.act.split_once('=').map_or(i.act.as_str(), |(n, _)| n);
				own == name || lists(&i.items, name)
			})
		}
		self
			.pointer
			.actions
			.get(id)
			.is_some_and(|a| lists(&a.menu, name))
	}

	/// Queues the `change` of control `id`, which the user just flipped, for
	/// the next sync ([`kinds::el::changed`]).
	pub(crate) fn flipped(&mut self, id: &str) {
		self.pointer.acts.push(Act {
			id:   id.to_owned(),
			item: None,
			what: Do::Flip,
			mods: Modifiers::default(),
		});
		self.dirty = true;
	}

	/// Queues copying thought `id`'s text for the next sync, which has the
	/// document ([`crate::thoughts::copy_button`]).
	pub(crate) fn copy_thought(&mut self, id: &str) {
		self.pointer.acts.push(Act {
			id:   id.to_owned(),
			item: None,
			what: Do::CopyThought,
			mods: Modifiers::default(),
		});
		self.dirty = true;
	}

	/// Queues TSP event `value` with this surface's `sf`.
	pub fn event(&mut self, mut value: Value) {
		if let Some(obj) = value.as_object_mut() {
			obj.insert("sf".into(), Value::String(self.sf.clone()));
		}
		self.out.push(Output::Event(value));
	}

	/// Queues a refit of every drawn node in `kids` and below: previews
	/// inside a disclosure follow its open state, and output a tail clamp
	/// moved repicks its painted window. Takes the parent's kids, since a
	/// parent being rendered or fitted is out of `nodes`.
	pub fn refit_below(&mut self, kids: &[String]) {
		let mut stack = kids.to_vec();
		while let Some(kid) = stack.pop() {
			if let Some(m) = self.nodes.get(&kid) {
				stack.extend(m.kids.iter().cloned());
				if m.fit.is_some() {
					self.refit.push(kid);
				}
			}
		}
	}

	/// Renders node `id` again on the next sync with its props unchanged: a
	/// local choice its kind draws (a block's Native/Raw) that the document
	/// does not know about.
	pub fn redraw(&mut self, id: &str) {
		let mut at = Some(id.to_owned());
		while let Some(id) = at {
			if let Some(m) = self.nodes.get_mut(&id) {
				m.subtree = None;
			}
			at = self
				.nodes
				.iter()
				.find(|(_, m)| m.kids.contains(&id))
				.map(|(parent, _)| parent.clone());
		}
		self.dirty = true;
	}

	/// The user flips disclosure `id` ([`Self::flip`]): what follows its end
	/// lets go of it for one that opens ([`Self::folded`]).
	pub fn toggle(&mut self, ui: &mut stencil_ui::Document, id: &str) -> bool {
		if !self.flip(ui, id) {
			return false;
		}
		let open = self.nodes.get(id).and_then(kinds::collapsed) == Some(false);
		self.folded(ui, id, open);
		true
	}

	/// Flips the local collapse state of disclosure `id` (card, section,
	/// tool, agent; the `toggle` action, a head click or a preview button in
	/// it): updates the DOM, tells the program and asks for a refit. False
	/// when `id` is not a disclosure, so nothing flipped.
	pub(crate) fn flip(&mut self, ui: &mut stencil_ui::Document, id: &str) -> bool {
		let Some(m) = self.nodes.get_mut(id) else {
			return false;
		};
		let flipped = match m.kind {
			Kind::Tool => kinds::tool::toggle(ui, m),
			Kind::Agent | Kind::Checklist => kinds::work::toggle(ui, m),
			_ => kinds::layout::toggle(ui, m),
		};
		let Some(toggle) = flipped else {
			return false;
		};
		let hydrate_tool = m.kind == Kind::Tool && !toggle.collapsed && m.kids.is_empty();
		let kids = m.kids.clone();
		let mut ev = json!({ "ev": "toggle", "id": id, "collapsed": toggle.collapsed });
		if toggle.key.parent.is_some() {
			ev["key"] = Value::String(toggle.key.value.to_string());
		}
		self.local.collapsed.insert(toggle.key, toggle.collapsed);
		self.refit_below(&kids);
		self.event(ev);
		self.refit.push(id.to_owned());
		if hydrate_tool {
			self.redraw(id);
		} else {
			self.dirty = true;
		}
		if self.transcript.thoughts.contains_key(id) {
			thoughts::follow(ui, self, id, toggle.collapsed);
		}
		true
	}
}

impl State {
	/// Asks the host to read file `path`, whole or its first `limit` bytes
	/// ([`Output::ReadFile`]); the text comes back under the id this
	/// returns ([`Self::take_read`]).
	pub fn read_file(&mut self, path: &str, limit: Option<u64>) -> ReadId {
		let id = ReadId::next();
		self
			.out
			.push(Output::ReadFile { id, path: path.to_owned(), limit });
		id
	}

	/// Asks the host what `path` is ([`Output::StatFile`]); the answer comes
	/// back under the id this returns ([`View::file_stat`]).
	pub(crate) fn stat_file(&mut self, path: &str) -> ReadId {
		let id = ReadId::next();
		self
			.out
			.push(Output::StatFile { id, path: path.to_owned() });
		id
	}

	/// The text read `id` brought ([`View::file_read`]), or why the file
	/// could not be read; `None` until it arrives. Taking it forgets it.
	pub fn take_read(&mut self, id: ReadId) -> Option<Result<String, String>> {
		self.resources.reads.remove(&id)
	}
}
