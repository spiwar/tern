//! Transient surfaces keep their DOM parent, inherited style and lifetime.
//! Their paint roots are visited separately, in presentation order, after the
//! page.
use std::rc::Rc;

use smallvec::SmallVec;

use crate::{
	Document, Event, EventKind, LocalPx, NodeId, PxRect, WindowPx,
	gfx::{Rect, Vec2},
	placement::{Overflow, Side},
};

/// Visual order, back to front. Menus opened in a modal remain above its card.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LayerTier {
	/// A card standing over the active content (e.g. a summoned pane).
	StageOverlay,
	/// An inspector or settings sheet.
	Sheet,
	/// A dialog, its card and scrim.
	Modal,
	/// A floating picker, completion or other non-menu popup.
	Popover,
	/// A menu, including its submenus.
	Menu,
	/// Passive feedback: tooltips and transient notices do not own Escape.
	Tooltip,
}

/// Which commands or targets behind a layer become unavailable.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum InputTrap {
	/// Only the layer's ordinary handlers consume input.
	#[default]
	None,
	/// Stage commands stand down; window chrome and non-stage shortcuts remain
	/// available.
	OverStage,
	/// Pointer, native, focus, assistive and keyboard targets stay in the modal
	/// band.
	Modal,
}

/// The source of a cancelable [`EventKind::Dismiss`] on a layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DismissReason {
	/// Escape, Back or another explicit request to close the surface.
	Request,
	/// Input started outside the layer's light-dismiss boundary and invoker.
	Light,
}

/// Local shortcuts run before the window keymap; some nonmodal surfaces own
/// Android Back while allowing the window's other shortcuts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyScope {
	/// Unhandled shortcuts may reach the window.
	#[default]
	Window,
	/// This surface owns local keyboard navigation (including Back).
	Local,
	/// The surface handles Back but leaves other window shortcuts available.
	Back,
	/// A passive notice over the stage (a stack of needs-you cards): never
	/// the Escape or Back target; its controls take keys as page content.
	Passive,
}

/// Anchor in viewport coordinates, or a box followed by identity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Anchor {
	/// A fixed viewport position.
	Point(Vec2),
	/// The live border box of an element.
	Node(NodeId),
	/// A fixed window rectangle (what [`Document::rect`] measures).
	Rect(PxRect<WindowPx>),
	/// A sub-rectangle projected through a node's live scroll and transforms.
	Local {
		/// The box that defines the local coordinate space.
		node:   NodeId,
		/// Position in the anchor's laid-out border box.
		rect:   PxRect<LocalPx>,
		/// Offset in the positioned box's CSS px, applied after projection.
		offset: Vec2,
	},
	/// A viewport point expressed as fractions of its width and height.
	Viewport(Vec2),
}

/// Positions a box relative to its anchor at the end of layout, before paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorPlacement {
	/// The reference box or point.
	pub anchor: Anchor,
	/// The first side to try before flipping.
	pub prefer: Side,
	/// The space between the anchor and the positioned box.
	pub gap:    f32,
	/// The space to keep from the viewport edges.
	pub margin: f32,
}

/// How a floating box fits the room alongside its anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorSizing {
	/// Clamp height to the room on the chosen side.
	Fit,
	/// Keep the intrinsic box size; flip and clamp its origin.
	Fixed(Overflow),
	/// Like `Fixed`, but align the panel's horizontal center to the anchor
	/// center.
	Centered(Overflow),
	/// Center like `Centered` but fit the height as a scrollable surface.
	CenterFit,
	/// Fit within the intersection of this container's box and the viewport.
	Within(NodeId),
	/// Keep the CSS inline position, width and top inset; extend the box
	/// down to the top edge of the named surface.
	EndAt(NodeId),
	/// At least the invoker's width. Scroll when there is `min_room` available;
	/// otherwise keep the whole box on screen (including any submenus).
	Menu {
		/// Minimum available height before switching to an unclipped menu.
		min_room: f32,
	},
	/// Stand on another surface's top edge, if the panel will fit.
	Joined {
		/// Surface the panel joins.
		edge:     NodeId,
		/// Control supplying its inline reference.
		control:  Option<NodeId>,
		/// Surface limiting the panel's height.
		ceiling:  Option<NodeId>,
		/// Match the joined edge's width rather than using intrinsic width.
		stretch:  bool,
		/// Minimum height to accept the joined placement.
		min_room: f32,
	},
}

/// Final, untransformed box and its reference. Observers may style the join
/// (transform origin, bridge neck) without measuring or positioning the box.
#[derive(Clone, Copy, PartialEq)]
pub struct AnchorGeometry {
	/// Positioned box in viewport coordinates.
	pub bounds:      Rect,
	/// Anchor box in viewport coordinates.
	pub reference:   Rect,
	/// Side used after fitting.
	pub side:        Side,
	/// Whether it stands on the requested joined edge; for
	/// [`AnchorSizing::EndAt`], whether any of its foot lies over that surface.
	pub joined:      bool,
	/// Whether the box's height was constrained below its natural height to
	/// fit its room: the content is clipped, so a scrolling surface can
	/// scroll it.
	pub constrained: bool,
	/// Effective zoom of the positioned box.
	pub zoom:        f32,
}
pub(crate) struct Observer {
	pub callback: fn(&mut Document, NodeId, AnchorGeometry),
	pub last:     Option<AnchorGeometry>,
}

#[derive(Clone, Copy)]
pub(crate) struct Entry {
	pub root:  NodeId,
	pub owner: Option<NodeId>,
	order:     u64,
	tier:      LayerTier,
	trap:      InputTrap,
	scope:     KeyScope,
	active:    bool,
	// A new presentation takes focus immediately, before its first layout.
	// Subsequent layouts suspend input while the surface has no rendered box.
	rendered:  bool,
	accessory: Option<NodeId>,
	return_to: Option<NodeId>,
	pub light: Option<(NodeId, Option<NodeId>)>,
}

impl Entry {
	fn takes_input(&self) -> bool {
		self.active && self.rendered
	}
}

#[derive(Default)]
pub(crate) struct Layers {
	next:        u64,
	pub entries: SmallVec<[Entry; 4]>,
	pub anchors: SmallVec<[(NodeId, AnchorPlacement, AnchorSizing); 4]>,
}

impl Document {
	/// Promote a connected node without reparenting it. Equal tiers preserve
	/// open order. Presenting the same configuration twice is idempotent (safe
	/// during view sync).
	pub fn show_top_layer(&mut self, root: NodeId, tier: LayerTier, trap: InputTrap) {
		self.present(root, None, tier, trap);
	}

	/// An embedded document (a TSP pane) has its own presentation boundary:
	/// order at the front of `owner`, clipped by its box. It cannot cover
	/// other panes or window chrome, nor seize the whole window's keyboard.
	pub fn show_scoped_layer(&mut self, root: NodeId, owner: NodeId, tier: LayerTier) {
		if !self.contains(root) || !self.ancestors(root).any(|p| p == owner) {
			return;
		}
		self.present(root, Some(owner), tier, InputTrap::None);
	}

	fn present(&mut self, root: NodeId, owner: Option<NodeId>, tier: LayerTier, trap: InputTrap) {
		if !self.contains(root) || root == self.root() || !self.is_attached(root) {
			return;
		}
		self.remove_attr(root, "hidden");
		let mut entry = Entry {
			root,
			owner,
			order: self.layers.next + 1,
			tier,
			trap,
			active: true,
			rendered: self.rendered(root) || self.needs_flush(),
			accessory: None,
			scope: if trap == InputTrap::Modal {
				KeyScope::Local
			} else {
				KeyScope::Window
			},
			return_to: (trap == InputTrap::Modal).then(|| self.focused()).flatten(),
			light: None,
		};
		if let Some(i) = self.layers.entries.iter().position(|e| e.root == root) {
			let old = self.layers.entries[i];
			if old.active && old.owner == owner && old.tier == tier && old.trap == trap {
				return;
			}
			if old.active {
				entry.accessory = old.accessory;
				if old.trap == InputTrap::Modal {
					self.a11y.invalidate_all();
				}
				entry.return_to = old.return_to;
				entry.light = old.light;
			}
			self.layers.entries.remove(i);
			self.release_layer_owner(old.owner);
		}
		if let Some(owner) = owner {
			self.nodes[owner].layer_flags |= 4;
		}
		self.layers.next = entry.order;
		self.layers.entries.push(entry);
		self.sort_layers();
		self.nodes[root].layer_flags |= 1;
		self.layer_changed(root);
		if trap == InputTrap::Modal && self.focused().is_some_and(|f| !self.layer_allows(f)) {
			self.blur();
		}
	}

	/// Release input ownership now but keep the node's paint tier through its
	/// exit. The owner makes the leaving box inert, then removes or hides it.
	pub fn retire_top_layer(&mut self, root: NodeId) {
		let Some(entry) = self
			.layers
			.entries
			.iter_mut()
			.find(|e| e.root == root && e.active)
		else {
			return;
		};
		let old = *entry;
		entry.active = false;
		entry.light = None;
		if old.trap == InputTrap::Modal {
			self.sort_layers();
			self.a11y.invalidate_all();
		}
		self.layer_changed(root);
		self.restore_layer_focus(old);
	}

	/// Demote a layer; modal focus returns to its opener unless already moved
	/// elsewhere.
	pub fn hide_top_layer(&mut self, root: NodeId) {
		let Some(i) = self.layers.entries.iter().position(|e| e.root == root) else {
			return;
		};
		let entry = self.layers.entries.remove(i);
		self.release_layer_owner(entry.owner);
		self.nodes[root].layer_flags &= !1;
		if entry.active && entry.trap == InputTrap::Modal {
			self.sort_layers();
			self.a11y.invalidate_all();
		}
		self.layer_changed(root);
		if entry.active {
			self.restore_layer_focus(entry);
		}
	}

	fn restore_layer_focus(&mut self, entry: Entry) {
		if self
			.focused()
			.is_none_or(|f| self.inclusive_ancestors(f).any(|p| p == entry.root))
		{
			if let Some(opener) = entry
				.return_to
				.filter(|&n| self.contains(n) && self.is_attached(n) && self.layer_allows(n))
			{
				self.focus(opener);
			} else if entry.trap == InputTrap::Modal {
				self.blur();
				// A modal under it (a dialog that opened this one) takes the
				// keys back: its first stop, as Tab would give it.
				if self.modal_root().is_some() {
					self.tab_focus(true);
				}
			}
		}
	}

	/// An open window-modal surface starts a new presentation band: an old
	/// menu cannot intercept its keys or cover it, but a menu it opens can.
	/// Otherwise tiers win regardless of the order the surfaces were opened.
	fn sort_layers(&mut self) {
		let mut modals: SmallVec<[u64; 4]> = self
			.layers
			.entries
			.iter()
			.filter(|e| e.owner.is_none() && e.takes_input() && e.trap == InputTrap::Modal)
			.map(|e| e.order)
			.collect();
		modals.sort_unstable();
		self.layers.entries.sort_unstable_by_key(|e| {
			let band =
				if e.owner.is_none() && (e.tier >= LayerTier::Modal || e.trap == InputTrap::Modal) {
					modals
						.iter()
						.rev()
						.copied()
						.find(|&n| n <= e.order)
						.unwrap_or_default()
				} else {
					0
				};
			(e.owner.is_none(), band, e.tier, e.order)
		});
	}

	/// CSS can hide a presented surface or its owner without dismissing it.
	/// Publish the same visibility for hit testing, keyboard routing and the
	/// modal bands, including when a subtree comes back.
	pub(crate) fn sync_layer_visibility(&mut self) {
		let mut modal_changed = false;
		for i in 0..self.layers.entries.len() {
			let root = self.layers.entries[i].root;
			let rendered = self.rendered(root);
			let entry = &mut self.layers.entries[i];
			if entry.rendered != rendered {
				entry.rendered = rendered;
				modal_changed |= entry.active && entry.trap == InputTrap::Modal;
			}
		}
		if modal_changed {
			self.sort_layers();
			self.paint.layers_changed();
			self.a11y.invalidate_all();
		}
	}

	fn layer_changed(&mut self, root: NodeId) {
		self.paint.layers_changed();
		self.mark_paint(root);
		// In the ordinary nonmodal case a tooltip/menu doesn't change what
		// siblings expose; their normal incremental damage is sufficient.
		if self.modal_root().is_some() {
			self.a11y.invalidate_all();
		}
	}

	pub(crate) fn layer_root(&self, n: NodeId) -> bool {
		self.nodes[n].layer_flags & 1 != 0
	}

	fn release_layer_owner(&mut self, owner: Option<NodeId>) {
		if let Some(o) = owner
			&& self.contains(o)
			&& !self.layers.entries.iter().any(|e| e.owner == Some(o))
		{
			self.nodes[o].layer_flags &= !4;
		}
	}

	pub(crate) fn layer_owner(&self, n: NodeId) -> Option<NodeId> {
		if !self.layer_root(n) {
			return None;
		}
		self
			.layers
			.entries
			.iter()
			.find(|e| e.root == n)
			.and_then(|e| e.owner)
	}

	pub(crate) fn owns_layers(&self, n: NodeId) -> bool {
		self.nodes[n].layer_flags & 4 != 0
	}

	/// Inclusive visual ancestry for compositing effects, stopping at the
	/// presented surface. Selectors, inherited values and teardown use DOM
	/// ancestry.
	pub(crate) fn paint_ancestors(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
		std::iter::successors(Some(node), |&n| {
			if self.layer_root(n) {
				self.layer_owner(n)
			} else {
				self.parent(n)
			}
		})
	}

	/// Frontmost open interactive surface (tooltips are never Escape targets).
	pub fn top_layer(&self) -> Option<NodeId> {
		self
			.layers
			.entries
			.iter()
			.rev()
			.find(|e| {
				e.takes_input()
					&& e.tier != LayerTier::Tooltip
					&& e.scope != KeyScope::Passive
					&& self.is_attached(e.root)
					&& e.owner.is_none_or(|o| self.contains(o) && self.rendered(o))
			})
			.map(|e| e.root)
	}

	/// Override the return target recorded on presentation. `None` leaves
	/// the previous focus alone (an exiting modal still releases its own).
	pub fn set_layer_return_focus(&mut self, root: NodeId, opener: Option<NodeId>) {
		if let Some(e) = self
			.layers
			.entries
			.iter_mut()
			.find(|e| e.root == root && e.active)
		{
			e.return_to = opener;
		}
	}

	/// Set the window-command policy independently from the pointer/focus trap.
	pub fn set_layer_key_scope(&mut self, root: NodeId, scope: KeyScope) {
		if let Some(e) = self.layers.entries.iter_mut().find(|e| e.root == root) {
			e.scope = scope;
		}
	}

	/// Chrome physically outside a modal but part of its interaction scope
	/// (e.g. a dock's switcher). Its visual order and logical parent do not
	/// change.
	pub fn set_layer_accessory(&mut self, root: NodeId, accessory: Option<NodeId>) {
		if let Some(e) = self
			.layers
			.entries
			.iter_mut()
			.find(|e| e.root == root && e.active)
			&& e.accessory != accessory
		{
			e.accessory = accessory;
			if e.trap == InputTrap::Modal {
				self.a11y.invalidate_all();
			}
		}
	}

	/// Whether `n` is the root of an active layer that owns keyboard
	/// navigation (a focus boundary for Tab).
	pub(crate) fn layer_scopes_keys(&self, n: NodeId) -> bool {
		self.layer_root(n)
			&& self
				.layers
				.entries
				.iter()
				.any(|e| e.root == n && e.takes_input() && e.scope == KeyScope::Local)
	}

	/// Whether `target` lies in the accessory chrome of an active layer.
	pub(crate) fn in_layer_accessory(&self, target: NodeId) -> bool {
		self.layers.entries.iter().any(|e| {
			e.takes_input()
				&& e
					.accessory
					.is_some_and(|a| self.inclusive_ancestors(target).any(|p| p == a))
		})
	}

	pub(crate) fn key_boundary(&self, n: NodeId) -> bool {
		self.layer_root(n)
			|| self
				.layers
				.entries
				.iter()
				.any(|e| e.takes_input() && e.accessory == Some(n))
	}

	/// Does any active surface own the window's keys before its keymap?
	pub fn layer_owns_keys(&self) -> bool {
		self
			.layers
			.entries
			.iter()
			.any(|e| e.takes_input() && e.scope == KeyScope::Local && self.is_attached(e.root))
	}

	/// Does an active surface handle Back through its own keyboard navigation?
	pub fn layer_owns_back(&self) -> bool {
		self.layers.entries.iter().any(|e| {
			e.takes_input()
				&& matches!(e.scope, KeyScope::Local | KeyScope::Back)
				&& self.is_attached(e.root)
		})
	}

	/// Strongest active input trap. Stage commands consult this independently of
	/// focus.
	pub fn input_trap(&self) -> InputTrap {
		self
			.layers
			.entries
			.iter()
			.filter(|e| e.takes_input() && self.is_attached(e.root))
			.map(|e| e.trap)
			.max()
			.unwrap_or_default()
	}

	fn modal_index(&self) -> Option<usize> {
		self
			.layers
			.entries
			.iter()
			.rposition(|e| e.takes_input() && e.trap == InputTrap::Modal && self.is_attached(e.root))
	}

	/// Root of the frontmost blocking surface.
	pub fn modal_root(&self) -> Option<NodeId> {
		self.modal_index().map(|i| self.layers.entries[i].root)
	}

	/// Input may enter the current modal and surfaces painted above it, never
	/// the page behind.
	pub fn layer_allows(&self, target: NodeId) -> bool {
		self.modal_index().is_none_or(|i| {
			self.inclusive_ancestors(target).any(|p| {
				self.layers.entries[i..]
					.iter()
					.any(|e| e.takes_input() && (e.root == p || e.accessory == Some(p)))
			})
		})
	}

	pub(crate) fn layer_exposes_branch(&self, node: NodeId) -> bool {
		self.modal_index().is_none_or(|i| {
			self.layer_allows(node)
				|| self.layers.entries[i..]
					.iter()
					.filter(|e| e.takes_input())
					.any(|e| {
						self.ancestors(e.root).any(|a| a == node)
							|| e
								.accessory
								.is_some_and(|p| self.contains(p) && self.ancestors(p).any(|a| a == node))
					})
		})
	}

	/// Project a positioned sub-rectangle of a laid-out node into the window,
	/// using the same geometry as hit testing; does not force layout.
	pub fn map_box_rect(&self, node: NodeId, rect: PxRect<LocalPx>) -> PxRect<WindowPx> {
		rect.project(&crate::paint::geometry::to_viewport(self, node))
	}

	/// Follow an anchor; replacing the specification needs no synchronous
	/// measurement.
	pub fn set_layer_anchor(&mut self, node: NodeId, spec: Option<AnchorPlacement>) {
		self.set_layer_anchor_sizing(node, spec, AnchorSizing::Fit);
	}

	/// Notify a node-owned observer when layout places its anchor differently.
	pub fn observe_layer_anchor(
		&mut self,
		node: NodeId,
		callback: fn(&mut Document, NodeId, AnchorGeometry),
	) {
		if self
			.state::<Observer>(node)
			.is_some_and(|o| std::ptr::fn_addr_eq(o.callback, callback))
		{
			return;
		}
		self.set_state(node, Observer { callback, last: None });
	}

	/// Configure natural-size versus scrollable placement (for context menus and
	/// submenus).
	pub fn set_layer_anchor_sizing(
		&mut self,
		node: NodeId,
		spec: Option<AnchorPlacement>,
		sizing: AnchorSizing,
	) {
		if !self.contains(node) || node == self.root() {
			return;
		}
		let found = self.layers.anchors.iter().position(|e| e.0 == node);
		if self.nodes[node].layer_flags & 8 == 0
			&& match (found, spec) {
				(Some(i), Some(s)) => self.layers.anchors[i] == (node, s, sizing),
				(None, None) => true,
				_ => false,
			} {
			return;
		}
		if let Some(s) = spec {
			let finite = |p: Vec2| p.x.is_finite() && p.y.is_finite();
			let rect = |r: Rect| finite(r.origin()) && r.w.is_finite() && r.h.is_finite();
			if !s.gap.is_finite()
				|| !s.margin.is_finite()
				|| s.margin < 0.0
				|| !match s.anchor {
					Anchor::Node(_) => true,
					Anchor::Point(p) | Anchor::Viewport(p) => finite(p),
					Anchor::Rect(r) => rect(r.raw()),
					Anchor::Local { rect: r, offset, .. } => rect(r.raw()) && finite(offset),
				} {
				return;
			}
			if references(s.anchor, sizing)
				.into_iter()
				.flatten()
				.any(|r| self.inclusive_ancestors(r).any(|p| p == node))
			{
				return;
			}
		}
		if self.nodes[node].layer_flags & 8 != 0 {
			self.nodes[node].layer_flags &= !8;
			self.remove_attr(node, "hidden");
		}
		if spec.is_some() {
			self.nodes[node].layer_flags |= 2;
		} else {
			self.nodes[node].layer_flags &= !2;
		}
		match (found, spec) {
			(Some(i), Some(s)) => self.layers.anchors[i] = (node, s, sizing),
			(None, Some(s)) => self.layers.anchors.push((node, s, sizing)),
			(Some(i), None) => {
				self.layers.anchors.remove(i);
			},
			(None, None) => return,
		}
		self.mark_layout(node);
	}

	pub(crate) fn has_layer_anchor(&self, n: NodeId) -> bool {
		self.nodes[n].layer_flags & 2 != 0
	}

	/// Enable document-driven outside dismissal, except on the optional toggling
	/// control.
	pub fn set_layer_light_dismiss(&mut self, node: NodeId, invoker: Option<NodeId>) {
		self.set_layer_light_boundary(node, node, invoker);
	}

	/// A press on a presented scrim is outside its card, while the card and
	/// the optional toggling control hold the popup open.
	pub fn set_layer_light_boundary(
		&mut self,
		root: NodeId,
		inside: NodeId,
		invoker: Option<NodeId>,
	) {
		if let Some(e) = self.layers.entries.iter_mut().find(|e| e.root == root) {
			e.light = Some((inside, invoker));
		}
	}

	/// Stop dismissing this layer on outside input, without changing its
	/// response to Escape.
	pub fn clear_layer_light_dismiss(&mut self, root: NodeId) {
		if let Some(e) = self.layers.entries.iter_mut().find(|e| e.root == root) {
			e.light = None;
		}
	}

	pub(crate) fn light_target(&self, target: Option<NodeId>) -> Option<NodeId> {
		let mut node = self.top_layer()?;
		let (inside, invoker) = loop {
			if let Some(light) = self.layers.entries.iter().find(|e| e.root == node)?.light {
				break light;
			}
			// A layer presented inside another (a submenu in its menu)
			// answers through the one holding it.
			node = self.ancestors(node).find(|&p| self.layer_root(p))?;
		};
		(!target.is_some_and(|t| {
			self
				.inclusive_ancestors(t)
				.any(|p| p == inside || Some(p) == invoker)
		}))
		.then_some(node)
	}

	pub(crate) fn layer_freed(&mut self, node: NodeId) {
		self.hide_top_layer(node);
		if self.owns_layers(node) {
			while let Some(root) = self
				.layers
				.entries
				.iter()
				.find(|e| e.owner == Some(node))
				.map(|e| e.root)
			{
				self.hide_top_layer(root);
			}
		}
		self.layers.anchors.retain(|e| e.0 != node);
		// The positioned box can have a different owner. Request its normal close
		// path and hide it immediately so the stale anchor cannot receive a hit.
		for i in (0..self.layers.anchors.len()).rev() {
			let (_, spec, sizing) = self.layers.anchors[i];
			if spec.anchor != Anchor::Node(node)
				&& !matches!(spec.anchor,Anchor::Local { node:n,.. } if n == node)
				&& !matches!(sizing, AnchorSizing::Joined { edge,control,ceiling,.. } if edge == node || control == Some(node) || ceiling == Some(node))
				&& sizing != AnchorSizing::Within(node)
				&& sizing != AnchorSizing::EndAt(node)
			{
				continue;
			}
			self.orphan_anchor(i);
		}
	}
}

impl Document {
	fn orphan_anchor(&mut self, i: usize) {
		let (node, ..) = self.layers.anchors.remove(i);
		if !self.contains(node) {
			return;
		}
		self.nodes[node].layer_flags &= !2;
		let root = self
			.inclusive_ancestors(node)
			.find(|&n| self.layer_root(n))
			.unwrap_or(node);
		if self.layer_owner(root).is_some() && node != root {
			// A producer may recycle its rendered caret/row, while its logical
			// overlay remains open. Suspend this box until its owner rebinds.
			self.nodes[node].layer_flags |= 8;
			self.set_attr(node, "hidden", true);
			return;
		}
		self.set_attr(root, "hidden", true);
		self.hide_top_layer(root);
		crate::input::dispatch::queue(self, EventKind::Dismiss, root);
	}

	/// A transient lift/reparent within a transaction keeps its anchor.
	/// At publication a lost reference closes through the ordinary owner path.
	pub(crate) fn prepare_layer_anchors(&mut self) {
		for i in (0..self.layers.anchors.len()).rev() {
			let (_, s, z) = self.layers.anchors[i];
			if references(s.anchor, z)
				.into_iter()
				.flatten()
				.any(|r| !self.is_attached(r))
			{
				self.orphan_anchor(i);
			}
		}
		// Nested surfaces can register in either order (a retained owner may
		// retarget later). Lay out dependencies first; cyclic anchors have no
		// solution and close instead of drifting once per frame.
		let mut first = 0;
		while first + 1 < self.layers.anchors.len() {
			let ready = (first..self.layers.anchors.len()).find(|&i| {
				let (node, s, z) = self.layers.anchors[i];
				let dependencies = references(s.anchor, z);
				self.layers.anchors[first..].iter().all(|&(other, ..)| {
					other == node
						|| (!self.ancestors(node).any(|p| p == other)
							&& dependencies
								.into_iter()
								.flatten()
								.all(|r| !self.inclusive_ancestors(r).any(|p| p == other)))
				})
			});
			if let Some(i) = ready {
				self.layers.anchors[first..=i].rotate_right(1);
				first += 1;
			} else {
				self.orphan_anchor(first);
			}
		}
	}
}

fn references(anchor: Anchor, sizing: AnchorSizing) -> [Option<NodeId>; 4] {
	let node = match anchor {
		Anchor::Node(n) | Anchor::Local { node: n, .. } => Some(n),
		_ => None,
	};
	match sizing {
		AnchorSizing::Within(n) | AnchorSizing::EndAt(n) => [node, Some(n), None, None],
		AnchorSizing::Joined { edge, control, ceiling, .. } => [node, Some(edge), control, ceiling],
		_ => [node, None, None, None],
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::Tag;

	#[test]
	fn hidden_modal_releases_input_until_it_is_rendered_again() {
		let mut doc = Document::new();
		doc.set_viewport(320.0, 200.0, 1.0);
		let page = doc.create(Tag::Button);
		doc.set_style(page, "position:fixed;inset:0;width:100px;height:80px");
		doc.append(doc.body(), page);
		let owner = doc.create(Tag::Div);
		doc.append(doc.body(), owner);
		let modal = doc.create(Tag::Div);
		doc.set_style(modal, "position:fixed;left:120px;top:0;width:80px;height:60px");
		doc.append(owner, modal);
		doc.show_top_layer(modal, LayerTier::Modal, InputTrap::Modal);
		assert!(!doc.layer_allows(page), "focus is trapped even before the first layout");
		doc.update(0.0);
		assert_eq!(doc.hit_test(20.0, 20.0), Some(modal));

		for node in [modal, owner] {
			doc.set_attr(node, "hidden", true);
			doc.update(1.0);
			assert_eq!(doc.hit_test(20.0, 20.0), Some(page));
			assert_eq!(doc.top_layer(), None);
			assert_eq!(doc.input_trap(), InputTrap::None);
			assert!(!doc.layer_owns_keys() && !doc.layer_owns_back());
			doc.remove_attr(node, "hidden");
			doc.update(2.0);
			assert_eq!(doc.hit_test(20.0, 20.0), Some(modal));
			assert!(doc.layer_owns_keys());
		}
	}

	#[test]
	fn top_layer_anchor_escapes_clip_flips_after_resize_and_closes_when_anchor_goes() {
		let mut doc = Document::new();
		doc.set_viewport(320.0, 200.0, 1.0);
		let body = doc.body();
		doc.set_style(body, "margin:0");
		let owner = doc.create(Tag::Div);
		doc.set_style(
			owner,
			"position:absolute;left:40px;bottom:40px;width:40px;height:20px;overflow:hidden;z-index:\
			 -1",
		);
		doc.append(body, owner);
		let button = doc.create(Tag::Button);
		doc.set_style(button, "display:block;width:40px;height:20px;padding:0;border:0");
		doc.append(owner, button);
		let panel = doc.create(Tag::Div);
		doc.set_style(panel, "width:80px;height:60px;background:red;z-index:-999");
		doc.append(owner, panel);
		doc.show_top_layer(panel, LayerTier::Popover, InputTrap::None);
		doc.set_layer_anchor(
			panel,
			Some(AnchorPlacement {
				anchor: Anchor::Node(button),
				prefer: Side::Below,
				gap:    4.0,
				margin: 8.0,
			}),
		);
		doc.update(0.0);
		assert_eq!(doc.rect_now(panel).raw(), Rect::new(40.0, 76.0, 80.0, 60.0));
		assert_eq!(doc.hit_test(110.0, 82.0), Some(panel));
		doc.set_style(
			owner,
			"position:absolute;left:40px;top:20px;width:40px;height:20px;overflow:hidden;z-index:-1",
		);
		doc.set_viewport(100.0, 180.0, 1.0);
		doc.update(1.0);
		assert_eq!(doc.rect_now(panel).raw(), Rect::new(12.0, 44.0, 80.0, 60.0));
		assert_eq!(doc.parent(panel), Some(owner));
		doc.remove(button);
		doc.update(2.0);
		assert_eq!(doc.top_layer(), None);
		assert_ne!(doc.hit_test(50.0, 55.0), Some(panel));
	}

	/// A hover-revealed control scaled away while its menu shows (the files
	/// header's ⋯ once the pointer moves into the menu) leaves the menu where
	/// it hung, not on the point the control shrank to; it still follows
	/// where the control is laid out.
	#[test]
	fn an_anchor_scaled_to_nothing_keeps_its_overlay_where_it_is_laid_out() {
		let mut doc = Document::new();
		doc.set_viewport(320.0, 200.0, 1.0);
		let body = doc.body();
		doc.set_style(body, "margin:0");
		let button = doc.create(Tag::Button);
		let at = |left: u32, scale: u32| {
			format!(
				"position:absolute;left:{left}px;top:20px;width:26px;height:26px;padding:0;border:0;\
				 scale:{scale}"
			)
		};
		doc.set_style(button, at(40, 1));
		doc.append(body, button);
		let panel = doc.create(Tag::Div);
		doc.set_style(panel, "width:80px;height:60px");
		doc.append(body, panel);
		doc.show_top_layer(panel, LayerTier::Popover, InputTrap::None);
		doc.set_layer_anchor(
			panel,
			Some(AnchorPlacement {
				anchor: Anchor::Node(button),
				prefer: Side::Below,
				gap:    4.0,
				margin: 8.0,
			}),
		);
		doc.update(0.0);
		let hung = Rect::new(40.0, 50.0, 80.0, 60.0);
		assert_eq!(doc.rect_now(panel).raw(), hung);
		doc.set_style(button, at(40, 0));
		doc.update(1.0);
		assert_eq!(doc.rect_now(panel).raw(), hung, "the menu stays where it hung");
		doc.set_style(button, at(60, 0));
		doc.update(2.0);
		assert_eq!(doc.rect_now(panel).raw(), Rect::new(60.0, 50.0, 80.0, 60.0));
	}

	#[test]
	fn top_layer_embedded_scope_escapes_its_owner_clip_but_not_the_pane() {
		let mut doc = Document::new();
		doc.set_viewport(320.0, 200.0, 1.0);
		let body = doc.body();
		doc.set_style(body, "margin:0");
		let pane = doc.create(Tag::Div);
		doc.set_style(pane, "position:absolute;left:40px;top:20px;width:100px;height:100px");
		doc.append(body, pane);
		let owner = doc.create(Tag::Div);
		doc.set_style(owner, "position:relative;width:20px;height:20px;overflow:hidden");
		doc.append(pane, owner);
		let card = doc.create(Tag::Div);
		doc.set_style(
			card,
			"position:absolute;left:10px;top:10px;width:140px;height:60px;background:red;z-index:-1",
		);
		doc.append(owner, card);
		doc.show_scoped_layer(card, pane, LayerTier::Popover);
		doc.update(0.0);
		assert_eq!(doc.hit_test(100.0, 60.0), Some(card));
		assert_ne!(doc.hit_test(155.0, 60.0), Some(card));
	}

	#[test]
	fn top_layer_tier_then_open_order_controls_overlapping_hits() {
		let mut doc = Document::new();
		doc.set_viewport(220.0, 180.0, 1.0);
		let mut box_at = |tier| {
			let n = doc.create(Tag::Div);
			doc.set_style(
				n,
				"position:fixed;left:40px;top:40px;width:100px;height:100px;background:red",
			);
			doc.append(doc.body(), n);
			doc.show_top_layer(n, tier, InputTrap::None);
			n
		};
		let first = box_at(LayerTier::Menu);
		let second = box_at(LayerTier::Menu);
		let sheet = box_at(LayerTier::Sheet);
		doc.update(0.0);
		assert_eq!(doc.hit_test(60.0, 60.0), Some(second));
		doc.remove(second);
		assert_eq!(doc.hit_test(60.0, 60.0), Some(first));
		doc.remove(first);
		assert_eq!(doc.hit_test(60.0, 60.0), Some(sheet));
	}
}

type DismissHook = Rc<dyn Fn(&mut Document, DismissReason)>;

// Keep the listener installed when an owner releases its hook. Reusing the
// node must not stack listeners, or prevent the default when no hook remains.
struct Dismiss(Option<DismissHook>);

impl Document {
	/// Handle any dismissal instead of the default hide. Re-registering on a
	/// retained node replaces the closure, not the listener.
	pub fn on_layer_dismiss(&mut self, node: NodeId, callback: impl Fn(&mut Document) + 'static) {
		self.on_layer_dismiss_with_reason(node, move |doc, _| callback(doc));
	}

	/// Like [`Self::on_layer_dismiss`], distinguishing input outside the
	/// surface from Escape. Both registrations occupy the same owner slot.
	pub fn on_layer_dismiss_with_reason(
		&mut self,
		node: NodeId,
		callback: impl Fn(&mut Document, DismissReason) + 'static,
	) {
		if self.state::<Dismiss>(node).is_none() {
			self.on(node, EventKind::Dismiss, move |doc, ev| {
				if ev.target == node
					&& let Some(f) = doc.state::<Dismiss>(node).and_then(|d| d.0.clone())
				{
					ev.prevent();
					f(doc, ev.dismiss_reason);
				}
			});
		}
		self.set_state(node, Dismiss(Some(Rc::new(callback))));
	}

	/// Release this node's dismissal hook and restore the default hide.
	pub fn clear_layer_dismiss(&mut self, node: NodeId) {
		if let Some(hook) = self.state_mut::<Dismiss>(node) {
			hook.0 = None;
		}
	}

	/// Deliver a cancelable `dismiss` event to the frontmost layer. Without an
	/// owner handling it the default closes the surface without destroying its
	/// logical subtree.
	pub fn dismiss_top_layer(&mut self) -> bool {
		let Some(root) = self.top_layer() else {
			return false;
		};
		self.dismiss_layer(root, DismissReason::Request);
		true
	}

	pub(crate) fn dismiss_layer(&mut self, root: NodeId, reason: DismissReason) {
		let mut event = Event::new(EventKind::Dismiss, root);
		event.dismiss_reason = reason;
		crate::input::dispatch::dispatch(self, &mut event);
		if !event.is_prevented() && self.contains(root) && self.layer_root(root) {
			self.hide_top_layer(root);
			self.set_attr(root, "hidden", true);
		}
	}
}
