//! The document walk: drawing a node, reconciling its children into its
//! slot, and dropping what left.

use super::*;

/// Slot children owned by placement, in their current DOM order: the
/// elements that draw a node (the walk's `data-id`), and the elements a
/// kind places itself (a rail's steps, a view's chunks, a strip's rows).
/// A decoration (`.sf-deco`, or one projected before a child or leading the
/// slot), a generated pseudo-element, a text node, a [`Ghost`] or a
/// transition's held box draws none, so placement neither moves nor
/// detaches it; a drawn block the work fold closes still draws its node and
/// stays placed.
fn placed_children(
	ui: &stencil_ui::Document,
	slot: NodeId,
) -> impl Iterator<Item = NodeId> + Clone {
	ui.children(slot).iter().copied().filter(move |&c| {
		let node = ui.node(c);
		node.pseudo.is_none()
			&& !matches!(node.kind, NodeKind::Text(_))
			&& (ui.attr(c, "data-id").is_some()
				|| !(ui.has_class(c, "sf-deco")
					|| ui.has_class(c, "sf-ghost")
					|| ui.is_exiting(c)
					|| ui.projected_owner(c).is_some()))
	})
}

/// Seats decorations `decos` leading `host`'s children: the projected
/// prefix ([`stencil_ui::Document::set_projected_item_prefix`]) of the
/// first child that is neither one of them nor another child's decoration,
/// so whatever is inserted before that child (placement's sibling insertion
/// addresses the whole group) lands before them, and the next seat moves
/// them on to it. While `host` holds nothing else they lead alone,
/// unprojected. Unchanged, it touches nothing; true when it moved them.
pub(crate) fn lead(ui: &mut stencil_ui::Document, host: NodeId, decos: &[NodeId]) -> bool {
	if decos.is_empty() {
		return false;
	}
	let owner = ui.children(host).iter().copied().find(|&c| {
		ui.node(c).pseudo.is_none()
			&& !decos.contains(&c)
			&& ui.projected_owner(c).is_none()
			&& !ui.is_exiting(c)
	});
	if let Some(owner) = owner {
		// What another seat projected before the same child stays, after
		// these.
		let mut prefix: Vec<NodeId> = decos.to_vec();
		prefix.extend(
			ui.projected_prefix(owner)
				.iter()
				.copied()
				.filter(|d| !decos.contains(d)),
		);
		let kids = ui.children(host);
		let seated = ui.projected_prefix(owner) == prefix.as_slice()
			&& kids
				.iter()
				.position(|&k| k == owner)
				.is_some_and(|at| at >= prefix.len() && kids[at - prefix.len()..at] == *prefix);
		if !seated {
			ui.set_projected_item_prefix(host, owner, &prefix);
		}
		return !seated;
	}
	let kids = ui.children(host);
	if kids.len() >= decos.len() && kids[..decos.len()] == *decos {
		return false;
	}
	for &deco in decos.iter().rev() {
		let first = ui.children(host).first().copied().filter(|&f| f != deco);
		ui.insert_before(host, deco, first);
	}
	true
}

/// Puts `els` under `slot` in order, moving only what is out of place;
/// any other placed child of `slot` ([`placed_children`]) is detached, what
/// placement does not own stays where it is, and an insertion before a child
/// lands before its projected
/// decorations ([`lead`]).
/// Elements move as by [`stencil_ui::Document::lift`]: one placed again by
/// the next update, here or under another slot, keeps its motion.
pub fn place(ui: &mut stencil_ui::Document, slot: NodeId, els: &[NodeId]) {
	let kids = ui.children(slot);
	if kids == els {
		return;
	}
	let items = placed_children(ui, slot);
	if items.clone().eq(els.iter().copied()) {
		return;
	}
	let mut cur: Vec<NodeId> = items.collect();
	// A long child list asks by set rather than scanning `els` per child.
	let wanted: Option<HashSet<NodeId>> =
		(els.len() > LINEAR_LOOKUP).then(|| els.iter().copied().collect());
	let keeps = |c: &NodeId| {
		wanted
			.as_ref()
			.map_or_else(|| els.contains(c), |w| w.contains(c))
	};
	for stale in cur.iter().copied().filter(|c| !keeps(c)) {
		ui.lift(stale);
	}
	cur.retain(keeps);
	for (i, &el) in els.iter().enumerate() {
		if i == cur.len() {
			// A fresh slot, or a retained list growing at the end: none
			// of the remaining children can already be in the slot.
			for &tail in &els[i..] {
				if ui.parent(tail).is_some() {
					ui.lift(tail);
				}
				ui.append(slot, tail);
			}
			break;
		}
		if cur[i] == el {
			continue;
		}
		ui.lift(el);
		ui.insert_before(slot, el, cur.get(i).copied());
		if let Some(at) = cur.iter().position(|&c| c == el) {
			cur.remove(at);
		}
		cur.insert(i, el);
	}
}

/// Repairs a slot only when its drawn children are not already in DOM order.
pub(super) fn place_mounted(
	ui: &mut stencil_ui::Document,
	st: &State,
	slot: NodeId,
	kids: &[String],
) {
	let ported = &st.walk.ported;
	let els = kids
		.iter()
		.filter(|id| ported.is_empty() || !ported.contains_key(id.as_str()))
		.map(|id| st.nodes[id].el);
	let current = ui.children(slot);
	let in_place = if current.len() == kids.len() {
		current.iter().copied().eq(els.clone())
	} else {
		placed_children(ui, slot).eq(els.clone())
	};
	if !in_place {
		let els = els.collect::<Vec<_>>();
		place(ui, slot, &els);
	}
}

fn same_children(kids: &[String], ids: &[Arc<str>]) -> bool {
	kids.len() == ids.len() && kids.iter().zip(ids).all(|(a, b)| **a == **b)
}

/// Reconciles `node`'s children into `slot`.
pub(super) fn reconcile(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, slot: NodeId) {
	let ids = node.children();
	if same_children(&m.kids, ids) {
		m.kids.retain(|id| sync_node(cx, id).is_some());
		place_mounted(cx.ui, cx.st, slot, &m.kids);
		return;
	}
	release_missing(cx, node, &m.kids, ids);
	cx.place_children_into(slot, ids, &mut m.kids);
}

/// A streamed edit usually keeps all the children or appends to them.
/// Kinds placing their own children (messages, cards, tools) reconcile
/// on every edit below them, not just when the child list changes.
fn release_missing<S: AsRef<str>>(cx: &mut Cx<'_>, node: &Node, old: &[String], ids: &[S]) {
	let prefix = old
		.iter()
		.zip(ids)
		.take_while(|&(a, b)| a.as_str() == b.as_ref())
		.count();
	let old = &old[prefix..];
	let live: Option<HashSet<&str>> =
		(old.len().min(ids.len()) > LINEAR_LOOKUP).then(|| ids.iter().map(AsRef::as_ref).collect());
	for id in old {
		let kept = live.as_ref().map_or_else(
			|| ids.iter().any(|kid| kid.as_ref() == id.as_str()),
			|live| live.contains(id.as_str()),
		);
		if !kept {
			release(cx.ui, cx.st, cx.surface.doc(), id, node.id());
		}
	}
}

/// Scan short lists directly; use a set for repeated lookups in longer ones.
const LINEAR_LOOKUP: usize = 16;

impl Mounted {
	/// A fresh record for `node`'s element `el`.
	pub(super) fn new(node: &Node, el: NodeId, born: EpochId) -> Self {
		Self {
			kind: node.kind(),
			tag: kinds::tag(node),
			children: kinds::children(node),
			el,
			slot: None,
			born,
			version: None,
			subtree: None,
			kids: Vec::new(),
			fit: None,
			caret: None,
			size: Size::from([0.0; 2]),
			sight: None,
			items: None,
			layout: 0,
			region_rev: [0; 2],
			handlers: false,
			drags: false,
			swipes: false,
			drawn: 0,
			folded_stub: false,
			lead: Vec::new(),
			state: None,
		}
	}
}

/// Whether `node` lies in the dock, at any depth.
fn in_dock(doc: &Document, node: &Node) -> bool {
	let mut up = node.parent();
	while let Some(id) = up {
		if id == "dock" {
			return true;
		}
		up = doc.get(id).and_then(|n| n.parent());
	}
	false
}

/// Draws node `id` (see the module docs) and returns its element.
pub(super) fn sync_node(cx: &mut Cx<'_>, id: &str) -> Option<NodeId> {
	let Some(node) = cx.doc().get(id) else {
		tracing::debug!(id = id, "unknown surface node");
		drop_node(cx.ui, cx.st, cx.surface.doc(), id);
		return None;
	};
	// Moved here from a parent that let go of it earlier in this sync.
	if !cx.st.walk.orphans.is_empty()
		&& let Some(m) = cx.st.walk.orphans.remove(id)
	{
		cx.st.nodes.insert(id.to_owned(), m);
	}
	let kind = node.kind();
	let subtree = cx.doc().subtree_epoch(node);
	let drawn = cx.st.walk.pass;
	if !cx.st.look.force
		&& let Some(m) = cx.st.nodes.get_mut(id)
		&& m.kind == kind
		&& !m.folded_stub
		&& m.subtree == Some(subtree)
	{
		m.drawn = drawn;
		return Some(m.el);
	}
	let (key, existing) = match cx.st.nodes.remove_entry(id) {
		Some((key, m)) => (key, Some(m)),
		None => (id.to_owned().into(), None),
	};
	let born = cx.doc().birth_epoch(node);
	let (tag, children) = (kinds::tag(node), kinds::children(node));
	let (mut m, first) = match existing {
		Some(mut m) if m.folded_stub && m.born == born && m.tag == tag => {
			// A folded block's stub hydrates in place: its element stays, so
			// `main`'s order and the fold's placement never glitch, and the
			// kind draws for the first time.
			m.folded_stub = false;
			m.children = children;
			cx.ui.add_class(m.el, &format!("sf-{}", kind.as_str()));
			(m, true)
		},
		Some(m)
			if !m.folded_stub
				&& m.kind == kind
				&& m.tag == tag
				&& m.children == children
				&& !kinds::device_stale(&m, cx.env.phone) =>
		{
			(m, false)
		},
		old => {
			if let Some(old) = old {
				// The old mount cannot draw this node: discard its element
				// and state before drawing the replacement.
				drop_mounted(cx.ui, cx.st, cx.surface.doc(), id, old);
			}
			let el = cx.ui.create(tag);
			cx.ui.add_class(el, "sf");
			cx.ui.add_class(el, &format!("sf-{}", kind.as_str()));
			cx.ui.set_attr(el, "data-id", id.to_owned());
			// Drawn again while its last element is still leaving: that exit
			// ends now, the new element in its room. A new dock child is
			// revealed once laid out, and what it or a new element deeper in
			// the dock pushes up glides ([`Flip`]); out of sight it is simply
			// there.
			let took = revive(cx.ui, cx.st, id);
			if cx.st.sync.drawn.is_some()
				&& !took
				&& !cx.st.out_of_sight()
				&& !cx.st.settled_on_return(cx.doc().birth_epoch(node))
				&& in_dock(cx.doc(), node)
			{
				cx.st.dock_motion.arrivals.push(el);
				if cx.st.dock_motion.flip.is_none() {
					arm_flip(cx.ui, cx.st, None);
				}
			}
			(Mounted::new(node, el, born), true)
		},
	};
	let epoch = cx.doc().node_epoch(node);
	let props = first || m.version != Some(epoch) || cx.st.look.force;
	if props {
		common(cx, node, &mut m);
	}
	let pass = Pass { first };
	match children {
		Children::Slot => {
			if props {
				kinds::render(cx, node, &mut m, pass);
			}
			let slot = m.slot.unwrap_or(m.el);
			reconcile(cx, node, &mut m, slot);
			// The kind's leading decorations go before whichever child came
			// first.
			lead(cx.ui, slot, &m.lead);
			if matches!(kind, Kind::Col | Kind::Row) {
				let void = shows_nothing(cx.ui, cx.st, node, m.el, &m.kids);
				cx.ui.toggle_class(m.el, "sf-void", void);
			}
		},
		Children::Own => {
			// A tool draws its children in model order and can reuse the same
			// id list; other kinds choose which children to draw as they render.
			let old = if kind == Kind::Tool && same_children(&m.kids, node.children()) {
				Vec::new()
			} else {
				std::mem::take(&mut m.kids)
			};
			kinds::render(cx, node, &mut m, pass);
			release_missing(cx, node, &old, &m.kids);
		},
		Children::None => {
			if props {
				kinds::render(cx, node, &mut m, pass);
			}
		},
	}
	crate::drag::kids(cx, node, &m);
	if props {
		// After the kind drew: it may keep the card to a part it built.
		let host = kinds::card_host(&m);
		cx.st.chrome.hover.host(host, id, node.card().is_some());
	}
	if let Some(when) = m.fit {
		cx.st.fitter(id, when);
		if props || children != Children::None {
			cx.st.fit.due.push(id.to_owned());
		}
	} else {
		// The kind no longer fits (a list that stopped virtualizing).
		cx.st.fit.fitters.remove(id);
	}
	m.born = born;
	m.version = Some(epoch);
	m.subtree = Some(subtree);
	m.drawn = drawn;
	let el = m.el;
	cx.st.nodes.insert(key, m);
	Some(el)
}

/// Whether a col or row `node`, drawn as `el`, drawing `kids` shows
/// nothing, so takes no room, gaps of its parent included (`.sf-void`):
/// every child void, hidden or shown outside `el` ([`port`]). An empty one
/// that grows is a spacer and shows.
fn shows_nothing(
	ui: &stencil_ui::Document,
	st: &State,
	node: &Node,
	el: NodeId,
	kids: &[String],
) -> bool {
	let spacer = kids.is_empty() && Props(node.props()).num("grow").is_some_and(|g| g > 0.0);
	!spacer
		&& kids.iter().all(|kid| {
			let gone = st
				.walk
				.ported
				.get(kid.as_str())
				.is_some_and(|&host| !ui.inclusive_ancestors(host).any(|a| a == el));
			gone
				|| st
					.nodes
					.get(kid)
					.is_none_or(|k| ui.has_class(k.el, "sf-void") || ui.has_class(k.el, "sf-hidden"))
		})
}

/// Shows drawn node `id`'s element in `host` (last, as it moves in), out of
/// its parent's slot: the parent leaves it there ([`reconcile`]) and takes
/// no room when it holds nothing else ([`shows_nothing`]), while the node
/// draws on where it is. [`unport`] puts it back.
pub(super) fn port(cx: &mut Cx<'_>, id: &str, host: NodeId) {
	let Some(el) = cx.st.nodes.get(id).map(|m| m.el) else {
		return;
	};
	if cx.st.walk.ported.contains_key(id) && cx.ui.parent(el) == Some(host) {
		return;
	}
	cx.st.walk.ported.insert(id.to_owned(), host);
	cx.ui.lift(el);
	cx.ui.append(host, el);
	revoid_parent(cx, id);
}

/// Puts node `id`, shown elsewhere ([`port`]), back in its parent's slot.
/// One gone meanwhile took its element with it ([`drop_node`]).
pub(super) fn unport(cx: &mut Cx<'_>, id: &str) {
	if cx.st.walk.ported.remove(id).is_none() {
		return;
	}
	let Some(parent) = cx.doc().get(id).and_then(Node::parent) else {
		return;
	};
	let Some(m) = cx.st.nodes.get(parent) else {
		return;
	};
	let slot = m.slot.unwrap_or(m.el);
	let ported = &cx.st.walk.ported;
	let els: Vec<NodeId> = m
		.kids
		.iter()
		.filter(|k| !ported.contains_key(k.as_str()))
		.filter_map(|k| cx.st.nodes.get(k).map(|k| k.el))
		.collect();
	place(cx.ui, slot, &els);
	revoid_parent(cx, id);
}

/// Marks node `id`'s parent `.sf-void` again ([`shows_nothing`]) once `id`
/// left its slot or came back: a col or row, never a region.
fn revoid_parent(cx: &mut Cx<'_>, id: &str) {
	let doc = cx.doc();
	let Some(parent) = doc.get(id).and_then(Node::parent).and_then(|p| doc.get(p)) else {
		return;
	};
	let Some(m) = cx.st.nodes.get(parent.id()) else {
		return;
	};
	if !matches!(m.kind, Kind::Col | Kind::Row) || cx.st.regions.contains(&m.el) {
		return;
	}
	let el = m.el;
	let void = shows_nothing(cx.ui, cx.st, parent, el, &m.kids);
	cx.ui.toggle_class(el, "sf-void", void);
}

/// Lets go of drawn node `id`, which its parent `from` no longer draws.
/// Gone from the document, or still `from`'s child there (a window or a
/// rebuild leaving it out), it is dropped ([`drop_node`]). Moved to another
/// parent, it keeps its element, and so its state and motion: untouched
/// when that parent already drew it in this sync, else lifted out and kept
/// in [`Walk::orphans`] for that parent ([`sweep_orphans`] drops it if
/// none draws it).
pub fn release(
	ui: &mut stencil_ui::Document,
	st: &mut State,
	doc: &Document,
	id: &str,
	from: &str,
) {
	let moved = doc.get(id).is_some_and(|node| node.parent() != Some(from));
	if !moved {
		drop_node(ui, st, doc, id);
		return;
	}
	if st.nodes.get(id).is_none_or(|m| m.drawn == st.walk.pass) {
		return;
	}
	let Some(m) = st.nodes.remove(id) else {
		return;
	};
	if ui.contains(m.el) {
		ui.lift(m.el);
	}
	st.walk.orphans.insert(id.to_owned(), m);
}

/// Drops the orphans no parent drew in this sync ([`release`]).
pub(super) fn sweep_orphans(cx: &mut Cx<'_>) {
	// Dropping an orphan can orphan the descendants moved out of it.
	while !cx.st.walk.orphans.is_empty() {
		for (id, m) in std::mem::take(&mut cx.st.walk.orphans) {
			drop_mounted(cx.ui, cx.st, cx.surface.doc(), &id, m);
		}
	}
}

/// Removes node `id`'s element and every drawn descendant's record; a
/// descendant moved elsewhere is let go of instead ([`release`]). A dock
/// element that declares an exit (`--sf-exit`, see [`Ghost`]) stays as a
/// ghost until it is over, its descendants' elements with it. Descendants'
/// elements inside a removed element go with its one removal.
pub(super) fn drop_node(ui: &mut stencil_ui::Document, st: &mut State, doc: &Document, id: &str) {
	if let Some(m) = st.nodes.remove(id) {
		drop_mounted(ui, st, doc, id, m);
	}
}

fn drop_mounted(
	ui: &mut stencil_ui::Document,
	st: &mut State,
	doc: &Document,
	id: &str,
	mut m: Mounted,
) {
	let outer = st.walk.ghosting;
	let inside = outer.is_some_and(|g| ui.contains(m.el) && ui.ancestors(m.el).any(|a| a == g));
	let exit = outer.is_none() && exits(ui, st, m.el);
	if exit {
		st.walk.ghosting = Some(m.el);
	}
	let removing = st.walk.removing;
	let removed = !inside && !exit && !st.regions.contains(&m.el) && ui.contains(m.el);
	let taken = removed && removing.is_some_and(|r| ui.ancestors(m.el).any(|a| a == r));
	if removed && !taken {
		st.walk.removing = Some(m.el);
	}
	for kid in &m.kids {
		release(ui, st, doc, kid, id);
	}
	st.walk.ghosting = outer;
	st.walk.removing = removing;
	kinds::unmount(ui, st, doc.get(id).map(|_| id), &mut m);
	st.clocks.timers.remove(id);
	st.clocks.formats.remove(id);
	if m.kind == Kind::Agent {
		st.clocks.timers.remove(&kinds::work::sub_timer(id));
	}
	st.clocks.rates.remove(id);
	st.walk.ported.remove(id);
	st.fit.fitters.remove(id);
	st.pointer.actions.remove(id);
	st.pointer.outside.remove(id);
	st.chrome.hover.forget(kinds::card_host(&m));
	crate::transition::forget(st, id);
	if inside || st.regions.contains(&m.el) || !ui.contains(m.el) {
		return;
	}
	// A keyed box of a layout transition: held until the sync tells where
	// its key went ([`crate::transition`]).
	if !exit && crate::transition::leave(ui, st, m.el) {
		return;
	}
	if taken {
		// The head and lines of a run ([`crate::fold`]) before a call of a
		// packed column are the fold's to drop: taken out, they seat again if
		// the call mounts in another element by the time it looks.
		let run =
			|&deco: &NodeId| ui.has_class(deco, "sf-work-head") || ui.has_class(deco, "sf-work-line");
		if ui.projected_prefix(m.el).iter().any(run)
			&& let Some(parent) = ui.parent(m.el)
		{
			ui.set_projected_item_prefix(parent, m.el, &[]);
		}
		return;
	}
	if exit {
		ghost(ui, st, id, m.el);
	} else if m.kids.is_empty() {
		ui.remove(m.el);
	} else {
		// A drawn subtree (a block leaving `main`'s window): gone at once,
		// its storage freed off the frame that mounts what replaces it.
		ui.discard(m.el);
	}
}

/// Sets or removes attribute `name`.
pub(super) fn set_attr_opt(
	ui: &mut stencil_ui::Document,
	el: NodeId,
	name: &str,
	value: Option<&str>,
) {
	match value {
		Some(v) => ui.set_attr(el, name, v.to_owned()),
		None => ui.remove_attr(el, name),
	}
}

/// Applies the common props to `m.el`.
fn common(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let p = Props(node.props());
	let el = m.el;
	let ui = &mut *cx.ui;
	let role = p.str("role");
	let plain = cx.env.plain_ask;
	set_attr_opt(
		ui,
		el,
		"data-role",
		if plain {
			role.and_then(crate::ask_deck::plain_role)
		} else {
			role
		},
	);
	// A fleet part's state, for sheets (`omp-fleet.css`): a receipt's or
	// addressee's `status`, a thread step's `state`.
	// Other kinds keep these attributes their own.
	if p.str("role").is_some_and(|r| {
		r.starts_with("omp.fleet.") || r.starts_with("omp.agent.") || r == "omp.composer.to"
	}) {
		set_attr_opt(ui, el, "data-status", p.str("status"));
		set_attr_opt(ui, el, "data-state", p.str("state"));
	}
	set_attr_opt(ui, el, "data-composer-part", part::composer(node));
	// The floating composer: its controls' tooltips clear it (kit tooltip
	// placement).
	set_attr_opt(
		ui,
		el,
		"data-tip-clear",
		(part::composer(node) == Some("composer")).then_some("bar"),
	);
	// Its part and slots decide which texts in it say what it says (`.sf-said`)
	// too; those draw again only for their own props.
	let chat = part::chat(node).map(part::Chat::name);
	let doc = cx.surface.doc();
	if chat.is_some() || ui.attr(el, "data-chat-part").is_some() {
		for text in doc.children(node) {
			if text.kind() == Kind::Text
				&& let Some(drawn) = cx.st.nodes.get(text.id())
			{
				ui.toggle_class(drawn.el, "sf-said", crate::select::said(doc, text));
			}
		}
	}
	set_attr_opt(ui, el, "data-chat-part", chat);
	ui.toggle_class(el, "sf-said", crate::select::said(doc, node));
	// A thought still streaming: Expand thoughts leaves its head
	// (omp-transcript.css).
	set_attr_opt(ui, el, "data-live", (is_thought(node) && part::live(node)).then_some("true"));
	set_attr_opt(ui, el, "data-tone", p.tone());
	set_attr_opt(ui, el, "data-mark", p.str("mark"));
	// Like an `href` span: ⌘-click opens it, and sheets can tell URLs from
	// paths (`[data-href^="http"]`).
	set_attr_opt(ui, el, "data-href", p.str("href"));
	// An open hover card stands in for the tooltip ([`crate::hovercard`]).
	// A button without a `title` shows its label and keycaps.
	let own = (node.kind() == Kind::Button)
		.then(|| kinds::button::node_tooltip(node))
		.flatten();
	let title = if plain && role == Some(crate::ask_deck::CARD) {
		None
	} else if cx.st.chrome.hover.silences(el) {
		Some("")
	} else {
		own.as_deref().or_else(|| p.str("title"))
	};
	set_attr_opt(ui, el, "title", title);
	set_attr_opt(ui, el, "aria-label", p.str("aria"));
	ui.toggle_class(
		el,
		"sf-hidden",
		p.flag("hidden") || plain && role.is_some_and(crate::ask_deck::plain_hidden),
	);
	let container = crate::transition::note(cx.st, node);
	ui.toggle_class(el, "sf-transition", container);
	let mut style = InlineStyle::new();
	if let Some(g) = p.num("grow") {
		style = style.with(Property::FlexGrow, g);
	}
	if let Some(s) = p.num("shrink") {
		style = style.with(Property::FlexShrink, s);
	}
	match p.get("basis") {
		Some(Value::String(s)) if s == "content" => {
			style = style
				.with(Property::FlexBasis, Keyword::Auto)
				.with(Property::FlexShrink, 0.0);
		},
		basis => {
			if let Some(e) = basis.and_then(Extent::parse) {
				style = e.bound(style, Property::FlexBasis);
			}
		},
	}
	for (prop, props) in [
		("min", [Property::MinWidth, Property::MinHeight]),
		("max", [Property::MaxWidth, Property::MaxHeight]),
	] {
		let Some(bounds) = p.obj(prop) else { continue };
		for (axis, property) in ["w", "h"].into_iter().zip(props) {
			// A status segment's `min.w` is how far its strip's fit lets it
			// truncate (the last one standing goes below it), not a floor.
			if node.kind() == Kind::Seg && prop == "min" && axis == "w" {
				continue;
			}
			if let Some(e) = bounds.get(axis).and_then(Extent::parse) {
				style = e.bound(style, property);
			}
		}
	}
	let clips = p
		.obj("max")
		.and_then(|max| max.get("h"))
		.and_then(Extent::parse)
		.is_some();
	ui.toggle_class(el, "sf-clip", clips);
	if clips {
		cx.st.fit.clips.insert(node.id().to_owned());
	} else if cx.st.fit.clips.remove(node.id()) {
		cx.ui.remove_class(el, "sf-clipped");
	}
	let style = crate::flow::skippable(cx, node, style);
	// omp draws an attachment chip in its own palette ([`crate::attach`]).
	let style = crate::attach::tint(cx.doc(), node, style);
	// A block the work fold is closing keeps the room its closing reads.
	let style = if cx.ui.is_exiting(el) {
		fold::keep_room(cx.ui, el, style)
	} else {
		style
	};
	let style = if p.str("role") == Some("omp.composer.context") {
		crate::tray::keep_ride(cx.ui, el, style)
	} else {
		style
	};
	// Inline style is common-prop territory; kinds style children instead.
	cx.ui.set_style(el, style);
	common_actions(cx, node, m);
	crate::drag::props(cx, node, m);
	crate::swipe::props(cx, node, m);
}
