//! Components and children: what `ui!` markup mounts.

use std::{
	any::{Any, TypeId, type_name},
	borrow::Cow,
	collections::VecDeque,
	hash::Hash,
	marker::PhantomData,
	rc::Rc,
	sync::Once,
};

use smallvec::SmallVec;

use crate::{Document, NodeId};

/// What a mounted component hands back. `slot` is where markup children of the
/// component tag go.
pub trait Handle {
	/// The component's outermost node (receives `class`, `style` and `on:*` from
	/// markup).
	fn root(&self) -> NodeId;

	/// Where markup children are mounted (defaults to the root).
	fn slot(&self) -> NodeId {
		self.root()
	}
}

impl Handle for NodeId {
	fn root(&self) -> NodeId {
		*self
	}
}

/// A retained component independent of the window's application type.
///
/// Inputs flow down through [`Self::patch`], which keeps what the view
/// needs in [`Self::State`]; the view itself is [`Self::render`], a function
/// of that state and of the context it reads with [`Document::use_context`].
/// The runtime renders right after mount and patch, and once per stable
/// phase (before style) after a consumed action, an
/// [`Document::update_component`], an [`Document::invalidate`] or a change to
/// a context it read. Neither patch nor action needs to mirror state into
/// the DOM.
pub trait RetainedComponent: 'static {
	/// Borrowed domain inputs, never held past a mount or patch.
	type Props<'a>;
	/// Owned state, released by its root's lifetime.
	type State: 'static;
	/// Events a descendant can send by [`Document::emit`].
	type Action: 'static;
	/// Optional isolated paint recording.
	const RETENTION: crate::Retention = crate::Retention::NONE;
	/// The CSS host identity and primary stylesheet registered once per
	/// document.
	const SHEET: Option<(&'static str, &'static crate::Sheet)> = None;
	/// Additional stylesheets for the same host, in cascade order after
	/// [`Self::SHEET`]. Each keeps its own name and hot-reload source.
	const SKINS: &'static [crate::Sheet] = &[];
	/// Creates the component's root under `parent` and initializes its state.
	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State);
	/// Destination for markup children supplied by the caller.
	fn slot(_doc: &Document, root: NodeId, _state: &Self::State) -> NodeId {
		root
	}
	/// Takes fresh inputs from the parent. Keep what [`Self::render`] reads
	/// in state; the render that follows patches the DOM.
	fn patch(doc: &mut Document, root: NodeId, state: &mut Self::State, props: Self::Props<'_>);
	/// Patches the retained subtree from state. Runs synchronously after
	/// mount and patch, else at most once per stable phase.
	fn render(_doc: &mut Document, _root: NodeId, _state: &mut Self::State) {}
	/// Handles a bubbling typed action by updating state. Returning true
	/// consumes it and schedules a render; false continues up the tree.
	fn action(
		_doc: &mut Document,
		_root: NodeId,
		_state: &mut Self::State,
		_action: &Self::Action,
	) -> bool {
		false
	}
}

struct Mounted<C: RetainedComponent>(Option<Box<C::State>>);
type Receiver<A> = fn(&mut Document, NodeId, &A) -> bool;
struct Receivers<A>(SmallVec<[Receiver<A>; 1]>);
/// The type-erased renders of the components attached to one root.
struct Renderers(SmallVec<[Renderer; 1]>);

struct Renderer {
	kind:  TypeId,
	run:   fn(&mut Document, NodeId),
	dirty: bool,
}
/// An action receiver of `Act` registered via [`Document::on_action`].
struct DocumentIngress<Act>(Deliver, PhantomData<Act>);
type Deliver = fn(&mut Document, NodeId, Box<dyn Any>);
struct DocumentReceiver<Act: 'static>(Rc<dyn Fn(&mut Document, &Act) -> bool>);

/// Rounds of renders one stable phase runs before deferring to a later
/// frame: a render invalidating another component settles in the next round.
const RENDER_ROUNDS: usize = 8;

/// Components waiting to render and actions waiting for delivery.
#[derive(Default)]
pub(crate) struct Scheduler {
	/// Roots invalidated since their last render.
	dirty:          stencil_hash::HashSet<NodeId>,
	/// Whether [`Document::render_components`] has work (const-readable).
	pub(crate) due: bool,
	/// Component reading a context. Multiple components can share a host.
	active:         Option<(NodeId, TypeId)>,
	/// A render pass is on the stack: a nested flush defers to it.
	running:        bool,
	/// Actions no component receiver consumed, for [`Document::on_action`].
	outbox:         VecDeque<(NodeId, Box<dyn Any>, Deliver)>,
}

impl Scheduler {
	pub(crate) fn forget(&mut self, node: NodeId) {
		if !self.dirty.is_empty() {
			self.dirty.remove(&node);
		}
	}
}

impl Document {
	/// Mounts a component with its state and action receiver on the returned
	/// root, rendering it at once.
	pub fn mount_component<C: RetainedComponent>(
		&mut self,
		parent: NodeId,
		props: C::Props<'_>,
	) -> NodeId {
		let (root, state) = C::mount(self, parent, props);
		self.attach_component::<C>(root, state);
		root
	}

	/// Installs component state on an existing, independently skinned host
	/// and renders it.
	pub fn attach_component<C: RetainedComponent>(&mut self, root: NodeId, state: C::State) {
		if !self.contains(root) {
			return;
		}
		let first = self.state::<Mounted<C>>(root).is_none();
		self.set_state(root, Mounted::<C>(Some(Box::new(state))));
		if !first {
			self.render_now::<C>(root);
			return;
		}
		let render =
			Renderer { kind: TypeId::of::<C>(), run: Self::render_now::<C>, dirty: false };
		if let Some(renderers) = self.state_mut::<Renderers>(root) {
			renderers.0.push(render);
		} else {
			self.set_state(root, Renderers(smallvec::smallvec![render]));
		}
		self.attach_parts::<C>(root);
		self.render_now::<C>(root);
	}

	fn attach_parts<C: RetainedComponent>(&mut self, root: NodeId) {
		if let Some((name, sheet)) = C::SHEET {
			self.attach_component_sheets(root, name, std::iter::once(sheet).chain(C::SKINS));
		}
		if C::RETENTION != crate::Retention::NONE {
			self.set_retention(root, C::RETENTION);
		}
		if std::any::TypeId::of::<C::Action>() == std::any::TypeId::of::<std::convert::Infallible>() {
			return;
		}
		let receiver: Receiver<C::Action> = |doc, node, action| {
			let consumed = doc
				.with_state::<C, _>(node, |doc, state| C::action(doc, node, state, action))
				.unwrap_or(false);
			if consumed {
				doc.schedule_render_for(node, Some(TypeId::of::<C>()));
			}
			consumed
		};
		if let Some(receivers) = self.state_mut::<Receivers<C::Action>>(root) {
			receivers.0.push(receiver);
		} else {
			self.set_state(root, Receivers::<C::Action>(smallvec::smallvec![receiver]));
		}
	}

	/// Changes a component's state with disjoint borrows of it and the
	/// document, then schedules its render (from a timer, a channel or a
	/// handler). An unmounted component receives nothing.
	pub fn update_component<C: RetainedComponent, R>(
		&mut self,
		root: NodeId,
		f: impl FnOnce(&mut Document, &mut C::State) -> R,
	) -> Option<R> {
		let result = self.with_state::<C, R>(root, f)?;
		self.schedule_render_for(root, Some(TypeId::of::<C>()));
		Some(result)
	}

	/// The live state of the component `C` mounted at `root`
	/// ([`Self::mount_component`]), read-only. A caller reads a component's
	/// own typed handle from it (no DOM scan); mutate it with
	/// [`Self::update_component`].
	pub fn component_state<C: RetainedComponent>(&self, root: NodeId) -> Option<&C::State> {
		self
			.state::<Mounted<C>>(root)
			.and_then(|mounted| mounted.0.as_deref())
	}

	/// Schedules the render of the nearest component at or above `node` for
	/// the next stable phase.
	pub fn invalidate(&mut self, node: NodeId) {
		if let Some(root) = self.component_root(node) {
			self.schedule_render_for(root, None);
		}
	}

	fn component_root(&self, node: NodeId) -> Option<NodeId> {
		if !self.contains(node) {
			return None;
		}
		self
			.inclusive_ancestors(node)
			.find(|&n| self.state::<Renderers>(n).is_some())
	}

	pub(crate) fn schedule_render_for(&mut self, root: NodeId, kind: Option<TypeId>) {
		let Some(renderers) = self.state_mut::<Renderers>(root) else {
			return;
		};
		for renderer in &mut renderers.0 {
			if kind.is_none_or(|id| id == renderer.kind) {
				renderer.dirty = true;
			}
		}
		let scheduler = &mut self.states.components;
		if scheduler.dirty.insert(root) && !scheduler.due {
			scheduler.due = true;
			let now = self.now;
			self.wake_at(now);
		}
	}

	/// A synchronous patch absorbs only this component's pending render,
	/// not those of any other components attached to the same host.
	fn render_now<C: RetainedComponent>(&mut self, root: NodeId) {
		let kind = TypeId::of::<C>();
		if self
			.state::<Mounted<C>>(root)
			.is_some_and(|m| m.0.is_none())
		{
			self.schedule_render_for(root, Some(kind));
			return;
		}
		if let Some(renderers) = self.state_mut::<Renderers>(root)
			&& let Some(renderer) = renderers.0.iter_mut().find(|r| r.kind == kind)
			&& std::mem::take(&mut renderer.dirty)
			&& !renderers.0.iter().any(|r| r.dirty)
		{
			self.states.components.forget(root);
		}
		self.with_state::<C, _>(root, |doc, state| C::render(doc, root, state));
	}

	/// Renders invalidated components, ancestors first, without advancing
	/// time or running style, layout or timers. A host that needs the effects
	/// of a context change before layout can run this phase explicitly.
	/// [`Self::update`] runs it before style. A render that invalidates another
	/// component settles in a later round; a cycle yields to the next frame.
	pub fn render_components(&mut self) {
		if !self.states.components.due || self.states.components.running {
			return;
		}
		self.states.components.running = true;
		for _ in 0..RENDER_ROUNDS {
			if self.states.components.dirty.is_empty() {
				break;
			}
			let mut order: SmallVec<[(usize, NodeId); 16]> = SmallVec::new();
			for &root in &self.states.components.dirty {
				if self.contains(root) {
					order.push((self.inclusive_ancestors(root).count(), root));
				}
			}
			order.sort_by_key(|&(depth, _)| depth);
			for (_, root) in order {
				// A parent's patch above already rendered this one.
				if !self.states.components.dirty.remove(&root) || !self.contains(root) {
					continue;
				}
				let count = self.state::<Renderers>(root).map_or(0, |r| r.0.len());
				for index in 0..count {
					// A previous renderer may patch a sibling, remove the
					// host or schedule another render on it.
					let Some(renderers) = self.state::<Renderers>(root) else {
						break;
					};
					let renderer = &renderers.0[index];
					if renderer.dirty {
						(renderer.run)(self, root);
					}
				}
			}
		}
		let scheduler = &mut self.states.components;
		scheduler.running = false;
		scheduler.due = !scheduler.dirty.is_empty();
		if scheduler.due {
			let now = self.now;
			self.wake_at(now);
		}
	}

	/// Runs `f` with disjoint mutable borrows of the component's state and
	/// the document.
	fn with_state<C: RetainedComponent, R>(
		&mut self,
		root: NodeId,
		f: impl FnOnce(&mut Document, &mut C::State) -> R,
	) -> Option<R> {
		let mut state = self
			.state_mut::<Mounted<C>>(root)?
			.0
			.take()
			.expect("reentrant mutation of the same component");
		// Taking only the allocation's handle leaves state and document disjoint.
		// A callback removing its own subtree gets no resurrected state.
		let previous = self
			.states
			.components
			.active
			.replace((root, TypeId::of::<C>()));
		let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self, &mut state)));
		self.states.components.active = previous;
		if let Some(slot) = self.state_mut::<Mounted<C>>(root)
			&& slot.0.is_none()
		{
			slot.0 = Some(state);
		}
		Some(result.unwrap_or_else(|e| std::panic::resume_unwind(e)))
	}

	/// Reads the nearest `T` and subscribes the nearest component at or
	/// above `node` to it: replacing the provision, or moving the component
	/// under another, renders it again.
	pub fn use_context<T: 'static>(&mut self, node: NodeId) -> Option<&T> {
		if let Some(root) = self.component_root(node) {
			let reader = self
				.states
				.components
				.active
				.filter(|&(owner, _)| owner == root)
				.map(|(_, kind)| kind);
			self.depend_on_context::<T>(root, reader);
		}
		self.context::<T>(node)
	}

	/// The live destination a component chose for caller-supplied children.
	#[doc(hidden)]
	pub fn component_slot<C: RetainedComponent>(&self, root: NodeId) -> NodeId {
		self
			.state::<Mounted<C>>(root)
			.and_then(|s| s.0.as_deref())
			.map_or(root, |state| C::slot(self, root, state))
	}

	/// Supplies updated domain inputs and renders. A removed component
	/// receives no patch.
	pub fn patch_component<C: RetainedComponent>(&mut self, root: NodeId, props: C::Props<'_>) {
		if self
			.with_state::<C, _>(root, |doc, state| C::patch(doc, root, state, props))
			.is_some()
		{
			self.render_now::<C>(root);
		}
	}

	/// Receives `Act`s emitted at or below `node` ([`Self::emit`]) in the
	/// document, synchronously, with `node`: a widget's own policy for what
	/// its parts emit, ahead of any application receiver further up.
	/// Returning true consumes it. Removing `node` releases it.
	pub fn receive_action<Act: 'static>(
		&mut self,
		node: NodeId,
		receive: fn(&mut Document, NodeId, &Act) -> bool,
	) {
		if !self.contains(node) {
			return;
		}
		if let Some(receivers) = self.state_mut::<Receivers<Act>>(node) {
			receivers.0.push(receive);
		} else {
			self.set_state(node, Receivers::<Act>(smallvec::smallvec![receive]));
		}
	}

	/// Sends an action up the current ancestry, stopping at its first
	/// consumer. Past every component receiver, the first node with an
	/// [`Document::on_action`] receiver takes it: delivered right after the
	/// running handler, timer or channel callback returns.
	pub fn emit<Act: 'static>(&mut self, origin: NodeId, action: Act) -> bool {
		if !self.contains(origin) {
			return false;
		}
		let path: SmallVec<[_; 16]> = self.inclusive_ancestors(origin).collect();
		for node in path {
			if !self.contains(node) {
				continue;
			}
			if let Some(receivers) = self.state::<Receivers<Act>>(node) {
				for receive in receivers.0.clone() {
					if receive(self, node, &action) {
						return true;
					}
				}
			}
			if let Some(ingress) = self.state::<DocumentIngress<Act>>(node) {
				let deliver = ingress.0;
				self
					.states
					.components
					.outbox
					.push_back((node, Box::new(action), deliver));
				let now = self.now;
				self.wake_at(now);
				return true;
			}
		}
		false
	}

	/// Receives `Act`s that components at or below `node` emit and no
	/// synchronous receiver consumed (DOM-style bubbling past the component
	/// boundary). Returning false continues to receivers further up.
	/// Receiving again on `node` replaces the receiver; removing `node`
	/// releases it.
	pub fn on_action<Act: 'static>(
		&mut self,
		node: NodeId,
		f: impl Fn(&mut Document, &Act) -> bool + 'static,
	) {
		if !self.contains(node) {
			return;
		}
		self.set_state(node, DocumentReceiver::<Act>(Rc::new(f)));
		self.set_state(node, DocumentIngress::<Act>(deliver::<Act>, PhantomData));
	}
}

/// Continues an action's bubbling from the [`Document::on_action`] receiver
/// that accepted it, through receivers further up.
fn deliver<Act: 'static>(doc: &mut Document, from: NodeId, action: Box<dyn Any>) {
	let action = *action.downcast::<Act>().expect("action type");
	let path: SmallVec<[_; 16]> = doc.inclusive_ancestors(from).collect();
	for node in path {
		if !doc.contains(node) {
			continue;
		}
		if node != from
			&& let Some(receivers) = doc.state::<Receivers<Act>>(node).map(|r| r.0.clone())
		{
			for receive in receivers {
				if receive(doc, node, &action) {
					return;
				}
			}
		}
		if let Some(receive) = doc
			.state::<DocumentReceiver<Act>>(node)
			.map(|r| r.0.clone())
			&& receive(doc, &action)
		{
			return;
		}
	}
}

/// Delivers the actions components emitted since the last delivery, in
/// emission order.
pub(crate) fn deliver_actions(doc: &mut Document) {
	while let Some((node, action, deliver)) = doc.states.components.outbox.pop_front() {
		deliver(doc, node, action);
	}
}

#[doc(hidden)]
pub struct Keyed<K> {
	current: stencil_hash::HashMap<K, NodeId>,
	spare:   stencil_hash::HashMap<K, NodeId>,
	skipped: stencil_hash::HashSet<NodeId>,
}

impl<K> Default for Keyed<K> {
	fn default() -> Self {
		Self { current: Default::default(), spare: Default::default(), skipped: Default::default() }
	}
}

impl Document {
	/// Reconciles one identity domain. Submit all destinations in this scope
	/// together as `(parent, key, props)` in display order; submitting just
	/// one parent gives a conventional keyed list. Keys absent from the domain
	/// are unmounted; a key changing parent moves without changing NodeId.
	/// Managed children precede unmanaged children (after any `::before`).
	/// A row that goes moves none of the others, and one with an exit plays
	/// it where it stood.
	pub fn reconcile_children<K: Eq + Hash + 'static, V>(
		&mut self,
		scope: NodeId,
		rows: impl IntoIterator<Item = (NodeId, K, V)>,
		mut mount: impl FnMut(&mut Document, NodeId, &K, &V) -> NodeId,
		mut patch: impl FnMut(&mut Document, NodeId, &K, &V),
	) {
		if !self.contains(scope) {
			return;
		}
		self.keyed_region::<(), K, _>(scope, Self::prune_patch_node, |doc, model| {
			let rows: Vec<_> = rows
				.into_iter()
				.map(|(parent, key, props)| {
					let old = model.current.remove(&key);
					(parent, key, props, old)
				})
				.collect();
			// Pruned once every destination is mounted: until then the others
			// are placed around them.
			let stale: stencil_hash::HashSet<NodeId> = model.current.values().copied().collect();
			let mut cursors = stencil_hash::HashMap::<NodeId, usize>::default();
			let mut last: Option<(NodeId, usize)> = None;
			for (parent, key, props, old) in rows {
				assert!(
					doc.inclusive_ancestors(parent).any(|n| n == scope),
					"key destination outside its owner scope"
				);
				if last.is_none_or(|(p, _)| p != parent) {
					if let Some((p, i)) = last {
						cursors.insert(p, i);
					}
					last = Some((
						parent,
						cursors
							.remove(&parent)
							.unwrap_or_else(|| doc.patch_cursor(parent)),
					));
				}
				if model.repeated(&key) {
					continue;
				}
				let cursor = &mut last.as_mut().unwrap().1;
				let old = old.filter(|&node| doc.reclaim(node));
				if old.is_some() {
					while doc
						.children(parent)
						.get(*cursor)
						.is_some_and(|child| stale.contains(child))
					{
						*cursor += 1;
					}
				}
				model.put(doc, parent, cursor, key, old, |doc, parent, old, key| {
					if let Some(node) = old {
						patch(doc, node, key, &props);
						node
					} else {
						mount(doc, parent, key, &props)
					}
				});
			}
		});
	}

	/// Reconciles a single parent's keyed rows after its unmanaged children
	/// (before any `::after`). `Site` identifies the owner of these rows.
	/// This independent scope retires stale rows before placing survivors.
	/// Mount may return a detached row; surviving rows keep their elements.
	#[doc(hidden)]
	pub fn reconcile_appended_children<Site: 'static, K: Eq + Hash + 'static, V>(
		&mut self,
		parent: NodeId,
		rows: impl IntoIterator<Item = (K, V)>,
		mut mount: impl FnMut(&mut Self, NodeId, &K, &V) -> NodeId,
		mut patch: impl FnMut(&mut Self, NodeId, &K, &V),
	) {
		if !self.contains(parent) {
			return;
		}
		let order = self.keyed_region::<Site, K, _>(parent, Self::prune_now, |doc, model| {
			let rows = rows.into_iter();
			let mut order = Vec::with_capacity(rows.size_hint().0);
			for (key, props) in rows {
				if model.repeated(&key) {
					continue;
				}
				let node = if let Some(node) = model.take_live(doc, &key) {
					patch(doc, node, &key, &props);
					node
				} else {
					mount(doc, parent, &key, &props)
				};
				model.spare.insert(key, node);
				order.push(node);
			}
			order
		});

		// Place the existing suffix backward so unmanaged children anywhere
		// keep their relative order. A filter that only pruned rows moves none.
		// Append a detached tail forward: inserting a whole new list at the
		// front one row at a time would shift all its siblings on every insert.
		let split = order
			.iter()
			.rposition(|&n| self.parent(n).is_some())
			.map_or(0, |i| i + 1);
		let (rows, tail) = order.split_at(split);
		let mut before = None;
		let after = usize::from(
			self
				.children(parent)
				.last()
				.is_some_and(|&n| self.node(n).pseudo == Some(crate::css::PseudoElement::After)),
		);
		for (placed, &node) in rows.iter().rev().enumerate() {
			let children = self.children(parent);
			let current = children
				.len()
				.checked_sub(placed + after + 1)
				.and_then(|i| children.get(i))
				.copied();
			if current != Some(node) {
				if self.parent(node).is_some() {
					self.lift(node);
				}
				self.insert_before(parent, node, before);
			}
			before = Some(node);
		}
		for &node in tail {
			self.append(parent, node);
		}
	}
}

struct KeyScope<Site, K>(Option<Keyed<K>>, PhantomData<Site>);

impl<K: Eq + Hash> Keyed<K> {
	/// Whether this pass already placed a row under `key`. Keys often come
	/// from data that does not promise them unique (a GitHub timeline, a
	/// check rollup), so release builds drop the repeat (logged once) rather
	/// than take the app down; debug builds panic to point at the caller.
	fn repeated(&self, key: &K) -> bool {
		let repeated = self.spare.contains_key(key);
		debug_assert!(!repeated, "duplicate key in reconciliation scope");
		if repeated {
			static LOGGED: Once = Once::new();
			LOGGED.call_once(|| {
				tracing::error!(
					key = type_name::<K>(),
					"duplicate key in reconciliation scope; row dropped"
				);
			});
		}
		repeated
	}

	fn take_live(&mut self, doc: &mut Document, key: &K) -> Option<NodeId> {
		self.current.remove(key).filter(|&node| doc.reclaim(node))
	}

	/// Keeps rows under a skipped memo that have not moved to a different
	/// rendered destination in this transaction.
	#[doc(hidden)]
	pub fn retain_subtree(&mut self, root: NodeId) {
		self.skipped.insert(root);
	}

	/// Patches one row at a lexical insertion cursor.
	#[doc(hidden)]
	pub fn item(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		cursor: &mut usize,
		key: K,
		render: impl FnOnce(&mut Document, NodeId, Option<NodeId>, &K) -> NodeId,
	) {
		if self.repeated(&key) {
			return;
		}
		let old = self.take_live(doc, &key);
		self.put(doc, parent, cursor, key, old, render);
	}

	/// Places the row of `key` at the cursor: its live element `old`, or a
	/// new one from `render`.
	fn put(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		cursor: &mut usize,
		key: K,
		old: Option<NodeId>,
		render: impl FnOnce(&mut Document, NodeId, Option<NodeId>, &K) -> NodeId,
	) {
		let before = doc.children(parent).get(*cursor).copied();
		if let Some(node) = old
			&& before != Some(node)
		{
			doc.lift(node);
			doc.insert_before(parent, node, before);
		}
		let node = render(doc, parent, old, &key);
		if old.is_none() && doc.children(parent).get(*cursor).copied() != Some(node) {
			doc.insert_before(parent, node, before);
		}
		*cursor += 1;
		self.spare.insert(key, node);
	}
}

impl Document {
	/// Opens a shared key table for an entire compiled update. Prune after
	/// every destination has mounted, including destinations visited after a
	/// conditional removed the key's old parent.
	#[doc(hidden)]
	pub fn patch_key_scope<Site: 'static, K: Eq + Hash + 'static>(
		&mut self,
		owner: NodeId,
		render: impl FnOnce(&mut Document, &mut Keyed<K>),
	) {
		let outer = self.states.patch_prune.is_none();
		if outer {
			self.states.patch_prune = Some(smallvec::SmallVec::new());
		}
		self.keyed_region::<Site, K, _>(owner, Self::prune_patch_node, render);
		if outer {
			for node in self.states.patch_prune.take().expect("patch scope") {
				self.prune_now(node);
			}
		}
	}

	/// Takes a keyed row back from an exit of its own or around it. False
	/// when it is gone.
	fn reclaim(&mut self, node: NodeId) -> bool {
		if !self.contains(node) {
			return false;
		}
		if self.is_exiting(node) {
			self.cancel_exit(node);
		}
		self.reclaim_from_exit(node);
		true
	}

	fn prune_patch_node(&mut self, node: NodeId) {
		if let Some(queue) = &mut self.states.patch_prune {
			queue.push(node);
		} else {
			self.prune_now(node);
		}
	}

	pub(crate) fn prune_now(&mut self, node: NodeId) {
		if !self.contains(node) || self.is_exiting(node) {
			return;
		}
		let exiting = self.ancestors(node).find(|&p| self.is_exiting(p));
		if let Some(exiting) = exiting {
			self.prune_after_exit(exiting, node);
		} else if let Some(exit) = self.state::<TemplateExit>(node) {
			self.exit_retained(node, exit.0);
		} else {
			self.remove(node);
		}
	}

	fn keyed_region<Site: 'static, K: Eq + Hash + 'static, R>(
		&mut self,
		owner: NodeId,
		prune: fn(&mut Self, NodeId),
		render: impl FnOnce(&mut Self, &mut Keyed<K>) -> R,
	) -> R {
		let mut model = self
			.state_mut::<KeyScope<Site, K>>(owner)
			.map(|s| s.0.take().expect("reentrant keyed patch"))
			.unwrap_or_default();
		let result = render(self, &mut model);
		if !model.skipped.is_empty() {
			model.spare.extend(model.current.extract_if(|_, node| {
				self
					.inclusive_ancestors(*node)
					.any(|p| model.skipped.contains(&p))
			}));
			model.skipped.clear();
		}
		for (key, node) in model.current.drain() {
			let retain = self.state::<TemplateExit>(node).is_some();
			prune(self, node);
			if retain && self.contains(node) {
				model.spare.insert(key, node);
			}
		}
		std::mem::swap(&mut model.current, &mut model.spare);
		if let Some(slot) = self.state_mut::<KeyScope<Site, K>>(owner) {
			slot.0 = Some(model);
		} else {
			self.set_state(owner, KeyScope::<Site, K>(Some(model), PhantomData));
		}
		result
	}
}

/// Marks a retained patch site. Different macro expansion sites have distinct
/// types even when they take the same key type on the same parent.
struct MemoKey<Site, K>(K, PhantomData<Site>);

impl Document {
	/// Re-evaluates a fragment's patch only when its key changes. Skipping
	/// is all it does: paint isolation stays the element's own choice
	/// ([`Document::set_retention`], [`RetainedComponent::RETENTION`]).
	pub fn memo<Site: 'static, K: PartialEq + 'static>(
		&mut self,
		root: NodeId,
		key: K,
		patch: impl FnOnce(&mut Document, NodeId),
	) -> bool {
		if !self.contains(root) {
			return false;
		}
		if let Some(old) = self.state_mut::<MemoKey<Site, K>>(root) {
			if old.0 == key {
				return false;
			}
			old.0 = key;
		} else {
			self.set_state(root, MemoKey::<Site, _>(key, PhantomData));
		}
		patch(self, root);
		true
	}
}

/// Per-expansion storage consumed by compiled patch markup. Each slot names
/// a position in the source, not a position in the current child list.
#[doc(hidden)]
pub struct PatchFrame<const N: usize> {
	nodes:    [Option<NodeId>; N],
	seen:     [bool; N],
	/// Slots holding a node someone else owns: leaving detaches, never frees.
	external: [bool; N],
	regions:  smallvec::SmallVec<[(usize, fn(&mut Document, NodeId)); 1]>,
}
struct Template<Site, const N: usize>(Option<Box<PatchFrame<N>>>, PhantomData<Site>);

impl<const N: usize> PatchFrame<N> {
	/// Patches a keyed range. A conditional branch that stops visiting it
	/// releases its key table and rows, but never its surrounding element.
	#[doc(hidden)]
	pub fn region<Site: 'static, K: Eq + Hash + 'static>(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		index: usize,
		render: impl FnOnce(&mut Document, &mut Keyed<K>),
	) {
		if self.nodes[index].is_none() {
			self.regions.push((index, |doc, owner| {
				if !doc.contains(owner) {
					return;
				}
				doc.keyed_region::<Site, K, _>(owner, Document::prune_patch_node, |_, _| {});
				if doc
					.state::<KeyScope<Site, K>>(owner)
					.is_some_and(|s| s.0.as_ref().is_some_and(|m| m.current.is_empty()))
				{
					doc.take_state::<KeyScope<Site, K>>(owner);
				}
			}));
		}
		self.nodes[index] = Some(parent);
		self.seen[index] = true;
		doc.keyed_region::<Site, K, _>(parent, Document::prune_patch_node, render);
	}

	/// Places a compiled slot in the current branch order without detaching
	/// an unchanged child. An independently unmounted slot mounts afresh.
	pub fn child(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		index: usize,
		cursor: &mut usize,
		mount: impl FnOnce(&mut Document, NodeId) -> NodeId,
	) -> (NodeId, bool) {
		let old = self.nodes[index].filter(|&n| doc.contains(n));
		if let Some(node) = old
			&& doc.is_exiting(node)
		{
			doc.cancel_exit(node);
		}
		let node = old.unwrap_or_else(|| mount(doc, parent));
		place(doc, parent, node, cursor);
		self.nodes[index] = Some(node);
		self.seen[index] = true;
		(node, old.is_none())
	}

	/// Places a `{expr}` child: text, an external node, or nothing.
	pub fn expr<C: PatchChild>(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		index: usize,
		cursor: &mut usize,
		value: C,
	) {
		let old = self.nodes[index].filter(|&n| doc.contains(n));
		let next = value.patch_child(doc, old);
		self.settle(doc, parent, index, cursor, next, !C::OWNED);
	}

	/// Places a `{|doc, parent| …}` child: a retained subview this slot owns.
	/// Returning another root than last time frees the previous one.
	pub fn view(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		index: usize,
		cursor: &mut usize,
		render: impl FnOnce(&mut Document, NodeId) -> NodeId,
	) {
		let old = self.nodes[index].filter(|&n| doc.contains(n));
		if let Some(node) = old
			&& doc.is_exiting(node)
		{
			doc.cancel_exit(node);
		}
		let next = render(doc, parent);
		self.settle(doc, parent, index, cursor, Some(next), false);
	}

	fn settle(
		&mut self,
		doc: &mut Document,
		parent: NodeId,
		index: usize,
		cursor: &mut usize,
		next: Option<NodeId>,
		external: bool,
	) {
		if let Some(old) = self.nodes[index].filter(|&n| doc.contains(n))
			&& next != Some(old)
		{
			release(doc, parent, old, self.external[index]);
		}
		self.external[index] = external;
		self.nodes[index] = next;
		self.seen[index] = true;
		if let Some(node) = next {
			place(doc, parent, node, cursor);
		}
	}
}

/// Moves `node` to the cursor without detaching it when it already stands
/// there. A row that waited for an exit to end before it was pruned stays,
/// because the slot holds it again.
fn place(doc: &mut Document, parent: NodeId, node: NodeId, cursor: &mut usize) {
	doc.reclaim_from_exit(node);
	let before = doc.children(parent).get(*cursor).copied();
	if before != Some(node) {
		if doc.parent(node).is_some() {
			doc.lift(node);
		}
		doc.insert_before(parent, node, before);
	}
	*cursor += 1;
}

/// A slot let go of `node`: frees what it owns, and detaches what it only
/// placed while it still stands where the slot put it.
fn release(doc: &mut Document, parent: NodeId, node: NodeId, external: bool) {
	if !external {
		doc.prune_patch_node(node);
	} else if doc.parent(node) == Some(parent) {
		doc.lift(node);
	}
}

/// What a `{expr}` child of patch markup puts at its position: text (strings,
/// numbers, `char`, `bool`) in a retained text node, an existing [`NodeId`]
/// placed but not owned, or nothing for `None`. A closure
/// `{|doc, parent| …}` instead places the retained subview it returns.
pub trait PatchChild {
	/// Whether the slot frees the node when it lets go of it.
	const OWNED: bool = true;
	/// Patches `old`, this slot's previous node, or returns another.
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId>;
}

fn text_slot(doc: &mut Document, old: Option<NodeId>, text: &str) -> Option<NodeId> {
	let node = old.unwrap_or_else(|| doc.create_text(""));
	doc.set_text(node, text);
	Some(node)
}

impl PatchChild for &str {
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		text_slot(doc, old, self)
	}
}
impl PatchChild for &String {
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		text_slot(doc, old, self)
	}
}
impl PatchChild for String {
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		text_slot(doc, old, &self)
	}
}
impl PatchChild for Cow<'_, str> {
	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		text_slot(doc, old, &self)
	}
}
/// An existing node, owned elsewhere: placed here, detached when the slot
/// stops showing it.
impl PatchChild for NodeId {
	const OWNED: bool = false;

	fn patch_child(self, _: &mut Document, _: Option<NodeId>) -> Option<NodeId> {
		Some(self)
	}
}
impl<T: PatchChild> PatchChild for Option<T> {
	const OWNED: bool = T::OWNED;

	fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
		self.and_then(|value| value.patch_child(doc, old))
	}
}
/// Remembers the number a text node shows, so an unchanged one formats
/// nothing.
struct ShownNumber<T>(T);
macro_rules! number_child {
	($($t:ty),*) => { $(impl PatchChild for $t {
		fn patch_child(self, doc: &mut Document, old: Option<NodeId>) -> Option<NodeId> {
			if let Some(node) = old
				&& doc.state::<ShownNumber<Self>>(node).is_some_and(|shown| shown.0 == self)
			{
				return Some(node);
			}
			let node = text_slot(doc, old, &self.to_string());
			if let Some(node) = node {
				doc.set_state(node, ShownNumber(self));
			}
			node
		}
	})* };
}
number_child!(i8, u8, i16, u16, i32, u32, i64, u64, isize, usize, char, f32, f64, bool);

struct RetainedRoot<Site>(NodeId, PhantomData<Site>);
struct TemplateExit(crate::ExitTransition);
struct ItemRenderer<F> {
	bind:    std::rc::Rc<F>,
	columns: usize,
}

struct MarkupClasses<Site> {
	text:  String,
	owned: smallvec::SmallVec<[crate::Atom; 4]>,
	site:  PhantomData<Site>,
}
struct MarkupStyle<Site> {
	text:  String,
	owned: Vec<crate::css::Declaration>,
	site:  PhantomData<Site>,
}

/// A dynamic attribute value in patch markup (`name={expr}`): written only
/// when it differs from what the element holds; `None` removes it.
pub trait PatchAttr {
	/// Brings attribute `name` of `node` to this value.
	fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str);
}

impl PatchAttr for &str {
	fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str) {
		if !matches!(doc.attr(node, name), Some(crate::AttrValue::Str(s)) if s == self) {
			doc.set_attr(node, name, self.to_owned());
		}
	}
}
impl PatchAttr for &String {
	fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str) {
		self.as_str().patch_attr(doc, node, name);
	}
}
impl PatchAttr for String {
	fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str) {
		if !matches!(doc.attr(node, name), Some(crate::AttrValue::Str(s)) if *s == self) {
			doc.set_attr(node, name, self);
		}
	}
}
impl PatchAttr for Cow<'_, str> {
	fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str) {
		(*self).patch_attr(doc, node, name);
	}
}
impl<T: PatchAttr> PatchAttr for Option<T> {
	fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str) {
		match self {
			Some(value) => value.patch_attr(doc, node, name),
			None if doc.attr(node, name).is_some() => doc.remove_attr(node, name),
			None => {},
		}
	}
}
macro_rules! scalar_attr {
	($($t:ty),*) => { $(impl PatchAttr for $t {
		fn patch_attr(self, doc: &mut Document, node: NodeId, name: &'static str) {
			// Scalars convert without allocating; `set_attr` drops an equal value.
			doc.set_attr(node, name, self);
		}
	})* };
}
scalar_attr!(bool, f32, f64, i32, u32, usize);
type EventHandler = fn(&dyn Any, &mut Document, &mut crate::Event);
type ActionHandler<Act> = fn(&dyn Any, &mut Document, NodeId, &Act) -> bool;

struct BoundHandler<Site, Run> {
	handler: Rc<dyn Any>,
	run:     Run,
	site:    PhantomData<Site>,
}
/// The payload a compiled `on:event={Action}` emits: the listener reads the
/// latest one when the event fires.
struct BoundAction<Site, Act>(Act, PhantomData<Site>);
/// The retention a compiled `retain={…}` last set.
struct PatchedRetention<Site>(crate::Retention, PhantomData<Site>);

impl Document {
	/// Used by `exit={…}` to retain the leaving slot until its animation
	/// completes; becoming wanted again cancels the exit on the same ID.
	#[doc(hidden)]
	pub fn set_template_exit(&mut self, node: NodeId, exit: crate::ExitTransition) {
		if let Some(old) = self.state_mut::<TemplateExit>(node) {
			old.0 = exit;
		} else {
			self.set_state(node, TemplateExit(exit));
		}
	}

	/// Gives a compiled virtual list its stable document-only row renderer.
	#[doc(hidden)]
	pub fn template_row_renderer<F>(&mut self, node: NodeId, reinstall: bool, bind: F)
	where
		F: Fn(&mut Document, usize, u64, Option<NodeId>) -> NodeId + 'static,
	{
		self.template_items(node, reinstall, 1, bind, |doc, c, _, f| doc.bind_item_rows(c, f));
	}

	/// Gives a compiled virtual grid its stable direct-cell renderer.
	#[doc(hidden)]
	pub fn template_cell_renderer<F>(
		&mut self,
		node: NodeId,
		reinstall: bool,
		columns: usize,
		bind: F,
	) where
		F: Fn(&mut Document, usize, u64, usize, Option<NodeId>) -> NodeId + 'static,
	{
		self.template_items(node, reinstall, columns, bind, |doc, c, columns, f| {
			doc.bind_item_grid(c, columns, f)
		});
	}

	fn template_items<F: 'static>(
		&mut self,
		node: NodeId,
		reinstall: bool,
		columns: usize,
		bind: F,
		draw: fn(&mut Document, NodeId, usize, &F),
	) {
		let changed = if let Some(slot) = self.state_mut::<ItemRenderer<F>>(node) {
			if let Some(f) = std::rc::Rc::get_mut(&mut slot.bind) {
				*f = bind;
			} else {
				slot.bind = std::rc::Rc::new(bind);
			}
			std::mem::replace(&mut slot.columns, columns) != columns
		} else {
			self.set_state(node, ItemRenderer { bind: std::rc::Rc::new(bind), columns });
			true
		};
		if changed || reinstall {
			self.on_item_demand(node, move |doc, container| {
				let slot = doc
					.state::<ItemRenderer<F>>(container)
					.expect("virtual template binding");
				let (f, columns) = (slot.bind.clone(), slot.columns);
				draw(doc, container, columns, &f);
			});
		}
	}

	/// Recovers one compiled view's existing root without evaluating its
	/// mount function or component inputs.
	#[doc(hidden)]
	pub fn retained_view_root<Site: 'static>(
		&mut self,
		parent: NodeId,
		mount: impl FnOnce(&mut Document, NodeId) -> NodeId,
	) -> (NodeId, bool) {
		if let Some(root) = self
			.state::<RetainedRoot<Site>>(parent)
			.map(|r| r.0)
			.filter(|&n| self.contains(n))
		{
			return (root, false);
		}
		let node = mount(self, parent);
		self.set_state(parent, RetainedRoot::<Site>(node, PhantomData));
		(node, true)
	}

	/// First insertion position after any generated `::before`.
	#[doc(hidden)]
	pub fn patch_cursor(&self, parent: NodeId) -> usize {
		usize::from(
			self
				.children(parent)
				.first()
				.is_some_and(|&n| self.node(n).pseudo == Some(crate::css::PseudoElement::Before)),
		)
	}

	/// Runs the compiled leaf patch; inactive branch slots leave together.
	#[doc(hidden)]
	pub fn patch_template<Site: 'static, const N: usize>(
		&mut self,
		root: NodeId,
		patch: impl FnOnce(&mut Document, &mut PatchFrame<N>, bool),
	) {
		if !self.contains(root) {
			return;
		}
		let existing = self
			.state_mut::<Template<Site, N>>(root)
			.map(|t| t.0.take().expect("reentrant template patch"));
		let fresh = existing.is_none();
		let mut frame = existing.unwrap_or_else(|| {
			Box::new(PatchFrame {
				nodes:    [None; N],
				seen:     [false; N],
				external: [false; N],
				regions:  Default::default(),
			})
		});
		patch(self, &mut frame, fresh);
		for i in 0..N {
			if frame.seen[i] || frame.regions.iter().any(|(slot, _)| *slot == i) {
				continue;
			}
			if let Some(n) = frame.nodes[i] {
				if frame.external[i] {
					if self
						.parent(n)
						.is_some_and(|p| self.inclusive_ancestors(p).any(|a| a == root))
					{
						self.lift(n);
					}
					frame.nodes[i] = None;
					continue;
				}
				self.prune_patch_node(n);
				if !self.contains(n) {
					frame.nodes[i] = None;
				}
			}
		}
		frame.regions.retain(|(i, clear)| {
			if frame.seen[*i] {
				return true;
			}
			if let Some(parent) = frame.nodes[*i] {
				if self.inclusive_ancestors(parent).any(|n| self.is_exiting(n)) {
					return true;
				}
				clear(self, parent);
			}
			frame.nodes[*i] = None;
			false
		});
		frame.seen.fill(false);
		if let Some(slot) = self.state_mut::<Template<Site, N>>(root) {
			slot.0 = Some(frame);
		} else {
			self.set_state(root, Template::<Site, N>(Some(frame), PhantomData));
		}
	}

	/// Replaces only the class tokens owned by a dynamic markup binding.
	#[doc(hidden)]
	pub fn patch_classes<Site: 'static>(&mut self, node: NodeId, value: &str) {
		if self
			.state::<MarkupClasses<Site>>(node)
			.is_some_and(|old| old.text == value)
		{
			return;
		}
		let mut old = self
			.take_state::<MarkupClasses<Site>>(node)
			.unwrap_or_else(|| MarkupClasses {
				text:  String::new(),
				owned: Default::default(),
				site:  PhantomData,
			});
		old.owned.retain(|atom| {
			if value.split_whitespace().any(|t| atom.is(t)) {
				return true;
			}
			// Remove only a token this binding actually introduced, never a
			// marker that was on the component's root before it was bound.
			self.toggle_class_atom(node, *atom, false);
			false
		});
		for token in value.split_whitespace() {
			let atom = crate::Atom::new(token);
			if !self.node(node).has_class(atom) {
				self.toggle_class_atom(node, atom, true);
				old.owned.push(atom);
			}
		}
		value.clone_into(&mut old.text);
		self.set_state(node, old);
	}

	/// Replaces only the inline declarations this dynamic `style={…}` binding
	/// wrote last time; declarations others wrote since (an animation, a
	/// drag) stay. An unchanged value parses nothing.
	#[doc(hidden)]
	pub fn patch_style<Site: 'static>(&mut self, node: NodeId, value: &str) {
		if !self.contains(node)
			|| self
				.state::<MarkupStyle<Site>>(node)
				.is_some_and(|old| old.text == value)
		{
			return;
		}
		let mut binding = self
			.take_state::<MarkupStyle<Site>>(node)
			.unwrap_or_else(|| MarkupStyle {
				text:  String::new(),
				owned: Vec::new(),
				site:  PhantomData,
			});
		let wrote = crate::InlineStyle::from(value).declarations();
		let mut declarations = self
			.node(node)
			.inline
			.as_deref()
			.map_or_else(Vec::new, crate::InlineStyle::declarations);
		declarations.retain(|d| !binding.owned.contains(d));
		declarations.extend(wrote.iter().cloned());
		self.set_style(node, crate::InlineStyle::from(declarations));
		binding.owned = wrote;
		value.clone_into(&mut binding.text);
		self.set_state(node, binding);
	}

	/// Writes a dynamic attribute only when the element holds another value.
	#[doc(hidden)]
	pub fn patch_attr(&mut self, node: NodeId, name: &'static str, value: impl PatchAttr) {
		if self.contains(node) {
			value.patch_attr(self, node, name);
		}
	}

	/// What `bind:style:NAME={signal}` writes: one declaration (or custom
	/// property) from the signal's text, leaving the rest of the inline style.
	#[doc(hidden)]
	pub fn bind_style(&mut self, node: NodeId, name: &'static str, value: &dyn std::fmt::Display) {
		if !self.contains(node) {
			return;
		}
		let text = value.to_string();
		if name.starts_with("--") {
			self.style(node).var(name, text.as_str());
		} else if let Some(property) = crate::css::Property::from_name(name) {
			self.style(node).text(property, &text);
		} else {
			debug_assert!(false, "bind:style names an unknown property: {name}");
		}
	}

	/// Only a new site needs a listener. Reuse its captures unless a callback
	/// is running or a keyed transfer brought a different closure type.
	fn install_handler<Site: 'static, Run: 'static, F: 'static>(
		&mut self,
		node: NodeId,
		handler: F,
		run: Run,
	) -> bool {
		if let Some(slot) = self.state_mut::<BoundHandler<Site, Run>>(node) {
			if let Some(stored) = Rc::get_mut(&mut slot.handler).and_then(|f| f.downcast_mut::<F>()) {
				*stored = handler;
			} else {
				slot.handler = Rc::new(handler);
				slot.run = run;
			}
			return false;
		}
		self.set_state(node, BoundHandler::<Site, Run> {
			handler: Rc::new(handler),
			run,
			site: PhantomData,
		});
		true
	}

	/// Installs a compiled event listener and refreshes its captures on patch.
	/// A handler may end in `doc.emit(…)`; the event, not the action's
	/// consumption, controls propagation and the default action.
	#[doc(hidden)]
	pub fn bind_event<Site: 'static, R>(
		&mut self,
		node: NodeId,
		kind: crate::EventKind,
		handler: impl Fn(&mut Document, &mut crate::Event) -> R + 'static,
	) {
		fn dispatch<F: Fn(&mut Document, &mut crate::Event) -> R + 'static, R>(
			_: &F,
		) -> EventHandler {
			|f, doc, event| {
				f.downcast_ref::<F>().expect("event handler")(doc, event);
			}
		}

		let run = dispatch(&handler);
		if self.install_handler::<Site, _, _>(node, handler, run) {
			self.on_event(node, kind, move |doc, event| {
				if let Some(slot) = doc.state::<BoundHandler<Site, EventHandler>>(node) {
					let f = slot.handler.clone();
					(slot.run)(&*f, doc, event);
				}
			});
		}
	}

	/// Routes `on:action` through the child component's own action type,
	/// after its local policy and before the next ancestor.
	#[doc(hidden)]
	pub fn bind_receiver<Site: 'static, C: RetainedComponent, F>(&mut self, node: NodeId, handler: F)
	where
		F: Fn(&mut Document, NodeId, &C::Action) -> bool + 'static,
	{
		let run: ActionHandler<C::Action> =
			|f, doc, root, action| f.downcast_ref::<F>().expect("action handler")(doc, root, action);
		if self.install_handler::<Site, _, _>(node, handler, run) {
			self.receive_action::<C::Action>(node, |doc, root, action| {
				let Some(slot) = doc.state::<BoundHandler<Site, ActionHandler<C::Action>>>(root) else {
					return false;
				};
				let f = slot.handler.clone();
				(slot.run)(&*f, doc, root, action)
			});
		}
	}

	/// A compiled `on:event={action}`: the first patch installs one listener
	/// that emits the site's current payload; later patches overwrite the
	/// payload in place, so a handler that re-patches the view while the
	/// action is delivered leaves the next event its newest value. The
	/// payload is cloned once per event, never per patch.
	#[doc(hidden)]
	pub fn bind_action<Site: 'static, Act: Clone + 'static>(
		&mut self,
		node: NodeId,
		kind: crate::EventKind,
		action: Act,
	) {
		if let Some(slot) = self.state_mut::<BoundAction<Site, Act>>(node) {
			slot.0 = action;
			return;
		}
		if !self.contains(node) {
			return;
		}
		self.set_state(node, BoundAction::<Site, Act>(action, PhantomData));
		self.on_event(node, kind, move |doc, event| {
			let Some(action) = doc
				.state::<BoundAction<Site, Act>>(node)
				.map(|slot| slot.0.clone())
			else {
				return;
			};
			doc.emit(event.current, action);
		});
	}

	/// A compiled `retain={retention}`: sets it when it differs from what
	/// this site set last. A first [`crate::Retention::NONE`] is where every
	/// node starts, so it claims nothing.
	#[doc(hidden)]
	pub fn patch_retention<Site: 'static>(&mut self, node: NodeId, retention: crate::Retention) {
		if let Some(last) = self.state_mut::<PatchedRetention<Site>>(node) {
			if last.0 == retention {
				return;
			}
			last.0 = retention;
		} else if self.contains(node) {
			self.set_state(node, PatchedRetention::<Site>(retention, PhantomData));
			if retention == crate::Retention::NONE {
				return;
			}
		} else {
			return;
		}
		self.set_retention(node, retention);
	}
}

#[cfg(test)]
mod retained_tests {
	use std::{
		cell::{Cell, RefCell},
		rc::Rc,
	};

	use super::*;
	use crate::{EventKind, Signal, Tag, ui};

	#[test]
	fn keyed_template_reorders_and_prunes_only_absent_rows() {
		fn render(doc: &mut Document, body: NodeId, rows: &[(u8, &str)], visible: bool) -> NodeId {
			ui!(retain doc,body => <ol><li>"header"</li>
				if visible {
					for (id,label) in rows.iter().copied(), key = id { <li>{label}</li> }
				}
				<li>"footer"</li></ol>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = render(&mut doc, body, &[(1, "one"), (2, "two")], true);
		let [head, one, two, tail] = doc.children(root).try_into().unwrap();
		render(&mut doc, body, &[(2, "changed"), (1, "one")], true);
		assert_eq!(doc.children(root), [head, two, one, tail]);
		assert_eq!(doc.text_content(two), "changed");
		render(&mut doc, body, &[(2, "changed")], false);
		assert_eq!(doc.children(root), [head, tail]);
		assert!(!doc.contains(one) && !doc.contains(two));
	}

	/// Reconciles `keys` as rows of `parent`, each fading out once dropped.
	fn fading_rows(doc: &mut Document, parent: NodeId, keys: &[u8]) {
		doc.reconcile_children(
			parent,
			keys.iter().map(|&key| (parent, key, ())),
			|doc, _, _, ()| {
				let row = doc.create(Tag::Div);
				doc.set_state(row, TemplateExit(crate::ExitTransition::fade(200.)));
				row
			},
			|_, _, _, ()| {},
		);
	}

	#[test]
	fn rows_dropped_from_a_keyed_list_leave_the_others_in_place() {
		let mut doc = Document::new();
		let parent = doc.create(Tag::Div);
		doc.append(doc.body(), parent);
		let tail = doc.append_text(parent, "unmanaged");
		fading_rows(&mut doc, parent, &[1, 2, 3, 4]);
		doc.update(0.0);
		let [one, two, three, four, _] = doc.children(parent).try_into().unwrap();

		// The dropped rows fade where they stood.
		fading_rows(&mut doc, parent, &[5, 2, 4]);
		let five = doc.children(parent)[0];
		assert_eq!(doc.children(parent), [five, one, two, three, four, tail]);
		assert!(doc.is_exiting(one) && doc.is_exiting(three));

		// Reordered while they fade, one of them back.
		fading_rows(&mut doc, parent, &[4, 3, 2]);
		assert!(!doc.is_exiting(three));
		let kept: Vec<_> = doc
			.children(parent)
			.iter()
			.copied()
			.filter(|&n| !doc.is_exiting(n))
			.collect();
		assert_eq!(kept, [four, three, two, tail]);

		doc.update(doc.now + 216.0);
		doc.update(doc.now + 16.0);
		assert_eq!(doc.children(parent), [four, three, two, tail]);
	}

	#[test]
	fn appended_keyed_children_keep_pseudos_and_an_independent_managed_scope() {
		struct Tail;
		fn tail(doc: &mut Document, parent: NodeId, keys: &[u8]) {
			doc.reconcile_appended_children::<Tail, _, _>(
				parent,
				keys.iter().copied().map(|key| (key, ())),
				|doc, _, _, ()| doc.create(Tag::Button),
				|_, _, _, ()| {},
			);
		}

		let mut doc = Document::new();
		assert!(
			doc.add_sheet("test.css", ".rows::before{content:'before'}.rows::after{content:'after'}")
				.is_empty()
		);
		let parent = doc.create(Tag::Div);
		doc.add_class(parent, "rows");
		doc.append(doc.body(), parent);
		let header = doc.append_text(parent, "header");
		doc.update(doc.now);
		let [before, _, after] = doc.children(parent).try_into().unwrap();

		doc.reconcile_children(
			parent,
			[(parent, 1u8, ())],
			|doc, _, _, ()| doc.create(Tag::Button),
			|_, _, _, ()| {},
		);
		let managed = doc.children(parent)[1];
		assert_eq!(doc.children(parent), [before, managed, header, after]);

		tail(&mut doc, parent, &[1, 2]);
		let [_, _, _, one, two, _] = doc.children(parent).try_into().unwrap();
		assert_ne!(managed, one, "equal keys in independent scopes have separate elements");
		doc.focus(two);
		tail(&mut doc, parent, &[2]);
		assert_eq!(doc.children(parent), [before, managed, header, two, after]);
		assert_eq!(doc.focused(), Some(two));
		assert!(!doc.contains(one));

		tail(&mut doc, parent, &[3, 2]);
		let three = doc.children(parent)[3];
		assert_eq!(doc.children(parent), [before, managed, header, three, two, after]);
		doc.reconcile_children(
			parent,
			[(parent, 1u8, ())],
			|doc, _, _, ()| doc.create(Tag::Button),
			|_, _, _, ()| {},
		);
		assert_eq!(doc.children(parent), [before, managed, header, three, two, after]);
	}

	#[test]
	fn key_scope_transfers_a_focused_card_between_memoized_lanes() {
		fn render(doc: &mut Document, body: NodeId, lanes: &[(u8, u8, &[u8])]) -> NodeId {
			ui!(retain doc,body => <div>
				for (lane,revision,cards) in lanes.iter().copied(), key = lane {
					<section memo={revision}>
						for card in cards.iter().copied(), key = card { <button key-scope=cards>{card}</button> }
					</section>
				}
			</div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = render(&mut doc, body, &[(1, 0, &[4]), (2, 0, &[])]);
		let card = doc.children(doc.children(root)[0])[0];
		doc.focus(card);
		render(&mut doc, body, &[(1, 0, &[4]), (2, 0, &[])]);
		assert_eq!(doc.focused(), Some(card));
		render(&mut doc, body, &[(2, 1, &[4])]);
		assert_eq!(doc.children(doc.children(root)[0]), [card]);
		assert_eq!(doc.focused(), Some(card));
	}

	#[test]
	fn separate_key_destinations_share_the_rows_compiled_slots() {
		fn render(doc: &mut Document, body: NodeId, left: &[u32], right: &[u32]) -> NodeId {
			ui!(retain doc,body => <div><section>
				for key in left.iter().copied(), key = key { <button key-scope=cards class={"left"}><span>{"old"}</span></button> }
			</section><section>
				for key in right.iter().copied(), key = key { <button key-scope=cards class={"right"}><span>{"new"}</span></button> }
			</section></div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = render(&mut doc, body, &[1], &[]);
		let row = doc.children(doc.children(root)[0])[0];
		let label = doc.children(row)[0];
		doc.focus(row);
		render(&mut doc, body, &[], &[1]);
		assert_eq!(doc.focused(), Some(row));
		assert_eq!(doc.children(doc.children(root)[1]), [row]);
		assert_eq!(doc.children(row), [label]);
		assert!(!doc.has_class(row, "left") && doc.has_class(row, "right"));
		assert_eq!(doc.text_content(label), "new");
	}

	#[test]
	fn conditional_exit_reentry_restores_same_live_subtree() {
		fn render(doc: &mut Document, body: NodeId, visible: bool) -> NodeId {
			ui!(retain doc,body => <div>if visible { <button exit={crate::ExitTransition::fade(200.)}><span>"press"</span></button> }</div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = render(&mut doc, body, true);
		let row = doc.children(root)[0];
		let label = doc.children(row)[0];
		render(&mut doc, body, false);
		assert!(doc.is_exiting(row));
		assert_eq!(doc.text_content(row), "press");
		render(&mut doc, body, true);
		assert!(!doc.is_exiting(row));
		assert_eq!(doc.children(root), [row]);
		assert_eq!(doc.children(row), [label]);
	}

	/// A block that fades over 200 ms once `.closing` and that its exit
	/// keeps, folded, as Tern's work fold does.
	struct Folding {
		doc:   Document,
		block: NodeId,
	}

	impl Folding {
		fn new() -> Self {
			let mut doc = Document::new();
			doc.set_viewport(400.0, 300.0, 1.0);
			assert!(
				doc.add_sheet("exit", "div{transition:opacity 200ms linear} .closing{opacity:0}")
					.is_empty()
			);
			let block = doc.create(Tag::Div);
			doc.append(doc.body(), block);
			Self { doc, block }
		}

		fn close(&mut self) {
			let block = self.block;
			self
				.doc
				.exit_then(block, crate::ExitTransition::class("closing"), move |doc| {
					doc.add_class(block, "folded");
				});
			self.doc.update(self.doc.now + 16.0);
		}

		/// The closing finishes, or it is canceled.
		fn end(&mut self, cancel: bool) {
			if cancel {
				assert!(self.doc.cancel_exit(self.block));
			} else {
				self.doc.update(self.doc.now + 214.0);
				self.doc.update(self.doc.now + 16.0);
				assert!(self.doc.has_class(self.block, "folded"));
			}
			assert!(!self.doc.is_exiting(self.block));
		}
	}

	#[test]
	fn rows_dropped_inside_an_exit_that_keeps_its_node_leave_when_it_ends() {
		/// One paragraph row per text, as a Markdown view's blocks.
		fn paragraphs(doc: &mut Document, root: NodeId, texts: &[&'static str]) {
			doc.reconcile_children(
				root,
				texts.iter().map(|&text| (root, text, ())),
				|doc, _, &text, ()| {
					let p = doc.create(Tag::P);
					doc.append_text(p, text);
					p
				},
				|_, _, _, ()| {},
			);
		}
		for cancel in [false, true] {
			let mut f = Folding::new();
			let root = f.doc.create(Tag::Div);
			f.doc.append(f.block, root);
			paragraphs(&mut f.doc, root, &["streamed"]);
			f.doc.update(0.0);
			let streamed = f.doc.children(root)[0];
			f.close();
			paragraphs(&mut f.doc, root, &["settled"]);
			f.end(cancel);
			assert!(!f.doc.contains(streamed), "canceled: {cancel}");
			assert_eq!(f.doc.text_content(root), "settled", "canceled: {cancel}");
		}
	}

	#[test]
	fn a_slot_shown_again_inside_an_exit_that_keeps_its_node_keeps_its_row() {
		fn render(doc: &mut Document, block: NodeId, visible: bool) -> NodeId {
			ui!(retain doc,block => <div>if visible { <span>"row"</span> }</div>)
		}
		for cancel in [false, true] {
			for again in [false, true] {
				let mut f = Folding::new();
				let root = render(&mut f.doc, f.block, true);
				f.doc.update(0.0);
				let row = f.doc.children(root)[0];
				f.close();
				render(&mut f.doc, f.block, false);
				assert_eq!(f.doc.children(root), [row]);
				if again {
					render(&mut f.doc, f.block, true);
				}
				f.end(cancel);
				let kept: &[NodeId] = if again { &[row] } else { &[] };
				assert_eq!(f.doc.children(root), kept, "again: {again}, canceled: {cancel}");
			}
		}
	}

	#[test]
	fn a_row_with_its_own_exit_starts_it_once_an_exit_that_keeps_its_node_ends() {
		fn render(doc: &mut Document, block: NodeId, keys: &[u8]) -> NodeId {
			ui!(retain doc,block => <div>
				for key in keys.iter().copied(), key = key { <span exit={crate::ExitTransition::fade(200.)}>{key}</span> }
			</div>)
		}
		for cancel in [false, true] {
			for again in [false, true] {
				let case = format!("again: {again}, canceled: {cancel}");
				let mut f = Folding::new();
				let root = render(&mut f.doc, f.block, &[1]);
				f.doc.update(0.0);
				let row = f.doc.children(root)[0];
				f.close();
				render(&mut f.doc, f.block, &[]);
				assert!(!f.doc.is_exiting(row));
				if again {
					render(&mut f.doc, f.block, &[1]);
				}
				f.end(cancel);
				assert_eq!(f.doc.is_exiting(row), !again, "{case}");
				f.doc.update(f.doc.now + 216.0);
				f.doc.update(f.doc.now + 16.0);
				let kept: &[NodeId] = if again { &[row] } else { &[] };
				assert_eq!(f.doc.children(root), kept, "{case}");
			}
		}
	}

	#[test]
	fn grid_markup_retains_focused_cell_across_column_changes() {
		fn render(doc: &mut Document, body: NodeId, columns: usize) -> NodeId {
			ui!(retain doc,body => <VirtualGrid columns={columns} selection={crate::ItemSelection::Widget}
				rows={[(1,0)]} estimate={|_,_|20.0}>
				|_, _, column| <button>{column}</button>
			</VirtualGrid>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let grid = render(&mut doc, body, 2);
		doc.update(doc.now);
		let first = doc.children(grid)[0];
		let second = doc.children(grid)[1];
		doc.focus(first);
		render(&mut doc, body, 1);
		doc.update(doc.now);
		assert_eq!(doc.children(grid), [first]);
		assert_eq!(doc.focused(), Some(first));
		assert!(!doc.contains(second));
	}

	#[test]
	fn virtual_markup_pulls_changed_rows_without_replacing_the_view() {
		fn render(doc: &mut Document, body: NodeId, stamp: u64, label: &'static str) -> NodeId {
			ui!(retain doc,body => <VirtualList style="height:80px;overflow:auto" selection={crate::ItemSelection::Widget}
				rows={[(1,stamp)]} estimate={|_,_|20.0}>
				|index, key| <button class:first={index == 0} data-key={key as f64}><span>{label}</span></button>
			</VirtualList>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let list = render(&mut doc, body, 0, "old");
		doc.update(doc.now);
		let row = doc.item_element(list, 0).unwrap();
		let label = doc.children(row)[0];
		doc.focus(row);
		render(&mut doc, body, 1, "new");
		doc.update(doc.now);
		assert_eq!(doc.item_element(list, 0), Some(row));
		assert_eq!(doc.children(row), [label], "the row's compiled slots stay");
		assert_eq!(doc.text_content(row), "new");
		assert!(doc.has_class(row, "first"));
		assert_eq!(doc.focused(), Some(row));
	}

	#[test]
	fn match_row_templates_give_each_kind_its_own_root_and_handlers() {
		fn render(doc: &mut Document, body: NodeId) -> NodeId {
			ui!(retain doc,body => <VirtualList style="height:80px;overflow:auto" selection={crate::ItemSelection::Widget}
				rows={[(1,0),(2,0)]} estimate={|_,_|20.0}>
				|index, key| match index {
					0 => <button on:click={move |doc, ev| doc.set_text(ev.current, &key.to_string())}>"one"</button>,
					_ => <div>"plain"</div>,
				}
			</VirtualList>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let list = render(&mut doc, body);
		doc.update(doc.now);
		let first = doc.item_element(list, 0).unwrap();
		let second = doc.item_element(list, 1).unwrap();
		assert_eq!(doc.node(first).tag(), Some(Tag::Button));
		assert!(doc.event_kinds(first).any(|kind| kind == EventKind::Click));
		assert_eq!(doc.event_kinds(second).count(), 0, "a plain row takes no events");
		render(&mut doc, body);
		doc.update(doc.now);
		assert_eq!(doc.item_element(list, 1), Some(second));
	}

	#[test]
	fn patch_splits_expression_class_values() {
		let mut doc = Document::new();
		let class = String::from("first\t second  first");
		let body = doc.body();
		let root = ui!(retain &mut doc, body => <div class={class}/>);
		assert!(doc.has_class(root, "first") && doc.has_class(root, "second"));
	}

	#[test]
	fn compiled_classes_and_memo_patch_independently() {
		fn render(doc: &mut Document, parent: NodeId, classes: &str, rev: u8, label: &str) -> NodeId {
			ui!(retain doc,parent => <div class={classes}><span memo={rev}>{label}</span></div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = render(&mut doc, body, "a   b", 1, "before");
		doc.add_class(root, "external");
		let child = doc.children(root)[0];
		let text = doc.children(child)[0];
		render(&mut doc, body, "b\tc", 1, "ignored");
		assert!(
			!doc.has_class(root, "a")
				&& doc.has_class(root, "b")
				&& doc.has_class(root, "c")
				&& doc.has_class(root, "external")
		);
		assert_eq!(doc.text_content(text), "before");
		render(&mut doc, body, "b\tc", 2, "after");
		assert_eq!(doc.children(child), [text]);
		assert_eq!(doc.text_content(text), "after");
		assert!(
			doc.fragment_roots().iter().all(|&(node, ..)| node != child),
			"memoizing records no isolated canvas"
		);
	}

	#[test]
	fn context_rebinds_after_transfer_without_detached_intermediate() {
		let mut doc = Document::new();
		let body = doc.body();
		let left = doc.create(Tag::Div);
		let right = doc.create(Tag::Div);
		doc.append(body, left);
		doc.append(body, right);
		doc.provide(left, 2_u32);
		doc.provide(right, 7_u32);
		let row = doc.create(Tag::Div);
		doc.append(left, row);
		let updates = Rc::new(Cell::new(0));
		let count = updates.clone();
		doc.watch_context::<u32>(row, move |doc, node| {
			count.set(count.get() + 1);
			let value = *doc.context::<u32>(node).unwrap();
			doc.set_text(node, &value.to_string());
		});
		doc.append(right, row);
		doc.provide(left, 3_u32);
		assert_eq!((doc.text_content(row), updates.get()), ("7".to_owned(), 2));
		doc.provide(right, 8_u32);
		doc.provide(right, 8_u32);
		assert_eq!((doc.text_content(row), updates.get()), ("8".to_owned(), 3));
	}

	struct Counter;
	impl RetainedComponent for Counter {
		type Action = u32;
		type Props<'a> = u32;
		type State = u32;

		fn mount(d: &mut Document, p: NodeId, v: u32) -> (NodeId, u32) {
			let n = d.create(Tag::Div);
			d.append(p, n);
			(n, v)
		}

		fn patch(_: &mut Document, _: NodeId, v: &mut u32, props: u32) {
			*v = props;
		}

		fn render(d: &mut Document, n: NodeId, v: &mut u32) {
			ui!(patch d, n => <div>{*v}</div>);
		}

		fn action(_: &mut Document, _: NodeId, v: &mut u32, a: &u32) -> bool {
			*v += a;
			true
		}
	}

	#[test]
	fn moving_a_projected_owner_cannot_make_a_component_its_own_ancestor() {
		let mut doc = Document::new();
		let body = doc.body();
		doc.provide(body, 1_u32);
		let owner = doc.mount_component::<Counter>(body, 1);
		let destination = doc.create(Tag::Div);
		let decoration = doc.create(Tag::Div);
		doc.append(body, destination);
		doc.set_projected_item_prefix(body, owner, &[decoration]);
		doc.watch_context::<u32>(decoration, move |doc, node| {
			if doc.context::<u32>(node).is_none() {
				doc.append(owner, destination);
				doc.set_text(node, "detached");
			}
		});
		doc.update_component::<Counter, _>(owner, |_, value| *value = 2);

		doc.append(destination, owner);

		assert_eq!(doc.parent(decoration), None);
		assert_eq!(doc.text_content(decoration), "detached");
		assert!(
			doc.inclusive_ancestors(owner)
				.take(5)
				.eq([owner, destination, body, doc.root()])
		);
		doc.render_components();
		assert_eq!(doc.text_content(owner), "2");
	}

	#[test]
	fn memoized_component_does_not_evaluate_unchanged_props() {
		fn render(doc: &mut Document, body: NodeId, rev: u32, count: &Cell<u32>) -> NodeId {
			ui!(retain doc,body => <Counter memo={rev} props={{count.set(count.get()+1);rev}}/>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let calls = Cell::new(0);
		let root = render(&mut doc, body, 2, &calls);
		render(&mut doc, body, 2, &calls);
		assert_eq!(calls.get(), 1);
		render(&mut doc, body, 3, &calls);
		assert_eq!(calls.get(), 2);
		assert_eq!(doc.text_content(root), "3");
	}

	#[test]
	fn typed_actions_follow_the_moved_sender() {
		let mut doc = Document::new();
		let body = doc.body();
		let a = doc.mount_component::<Counter>(body, 1);
		let b = doc.mount_component::<Counter>(body, 5);
		let button = doc.create(Tag::Button);
		doc.append(a, button);
		doc.append(b, button);
		assert!(doc.emit(button, 2_u32));
		doc.update(doc.now);
		assert_eq!(doc.text_content(a), "1");
		assert_eq!(doc.text_content(b), "7");
		doc.patch_component::<Counter>(b, 4);
		assert_eq!(doc.text_content(b), "4");
	}

	#[test]
	fn removing_with_document_cancels_resources_and_already_due_deliveries() {
		let mut doc = Document::new();
		let body = doc.body();
		let pane = doc.create(Tag::Div);
		let leaf = doc.create(Tag::Button);
		doc.append(body, pane);
		doc.append(pane, leaf);
		let owned = Rc::new(());
		let weak = Rc::downgrade(&owned);
		let held = owned.clone();
		doc.on(leaf, EventKind::Click, move |_, _| {
			let _ = &held;
		});
		let held = owned.clone();
		doc.on_capture(leaf, EventKind::PointerDown, move |_, _| {
			let _ = &held;
		});
		let held = owned.clone();
		doc.observe_size(leaf, move |_, _, _| {
			let _ = &held;
		});
		let held = owned.clone();
		doc.after_work_for(leaf, move |_| {
			let _ = &held;
			false
		});
		let dropped = Rc::new(Cell::new(0));
		let count = dropped.clone();
		doc.on_unmount(leaf, move || count.set(count.get() + 1));
		let signal = Signal::new(0);
		let held = owned.clone();
		signal.bind(&mut doc, leaf, move |doc, node, v| {
			let _ = &held;
			doc.set_text(node, &v.to_string());
		});
		doc.after_for(pane, 0., move |doc| doc.remove(pane));
		doc.after_for(leaf, 0., move |_| {
			drop(owned);
			panic!("timer ran after owner's unmount");
		});
		doc.run_callbacks();
		doc.remove(pane);
		signal.set(&mut doc, 1);
		assert_eq!(dropped.get(), 1);
		assert!(
			weak.upgrade().is_none(),
			"no timer, observer, signal, handle or worker still owns its captures"
		);
	}

	#[test]
	fn signal_updates_only_its_live_bindings() {
		let mut doc = Document::new();
		let body = doc.body();
		let s = Signal::new(String::from("first"));
		fn bind(doc: &mut Document, body: NodeId, s: &Signal<String>) -> NodeId {
			ui!(retain doc,body => <span bind:text={s}/>)
		}
		let root = bind(&mut doc, body, &s);
		assert_eq!(doc.text_content(root), "first");
		s.set(&mut doc, String::from("second"));
		let generation = doc.generation();
		s.set(&mut doc, String::from("second"));
		assert_eq!(doc.generation(), generation);
		assert_eq!(doc.text_content(root), "second");
		let next = Signal::new(String::from("replacement"));
		bind(&mut doc, body, &next);
		s.set(&mut doc, String::from("stale"));
		assert_eq!(doc.text_content(root), "replacement");
	}

	struct Tally;
	struct TallyState {
		total:   u32,
		renders: Rc<Cell<u32>>,
	}
	impl RetainedComponent for Tally {
		type Action = u32;
		type Props<'a> = Rc<Cell<u32>>;
		type State = TallyState;

		fn mount(d: &mut Document, p: NodeId, renders: Rc<Cell<u32>>) -> (NodeId, TallyState) {
			let n = d.create(Tag::Div);
			d.append(p, n);
			(n, TallyState { total: 0, renders })
		}

		fn patch(_: &mut Document, _: NodeId, _: &mut TallyState, _: Rc<Cell<u32>>) {}

		fn render(d: &mut Document, n: NodeId, s: &mut TallyState) {
			s.renders.set(s.renders.get() + 1);
			ui!(patch d, n => <div>{s.total}</div>);
		}

		fn action(_: &mut Document, _: NodeId, s: &mut TallyState, a: &u32) -> bool {
			s.total += a;
			true
		}
	}

	#[test]
	fn consumed_actions_render_once_per_stable_phase() {
		let mut doc = Document::new();
		let body = doc.body();
		let renders = Rc::new(Cell::new(0));
		let root = doc.mount_component::<Tally>(body, renders.clone());
		let leaf = doc.create(Tag::Button);
		doc.append(root, leaf);
		assert_eq!((doc.text_content(root), renders.get()), ("0".to_owned(), 1));
		assert!(doc.emit(leaf, 2_u32) && doc.emit(leaf, 3_u32));
		assert_eq!(doc.text_content(root), "0", "an action changes state, not the DOM");
		doc.update(doc.now);
		assert_eq!((doc.text_content(root), renders.get()), ("5".to_owned(), 2));
		doc.update(doc.now);
		assert_eq!(renders.get(), 2, "a settled component renders no more");
	}

	struct Themed;
	impl RetainedComponent for Themed {
		type Action = std::convert::Infallible;
		type Props<'a> = ();
		type State = ();

		fn mount(d: &mut Document, p: NodeId, (): ()) -> (NodeId, ()) {
			let n = d.create(Tag::Span);
			d.append(p, n);
			(n, ())
		}

		fn patch(_: &mut Document, _: NodeId, (): &mut (), (): ()) {}

		fn render(d: &mut Document, n: NodeId, (): &mut ()) {
			let theme = d.use_context::<&'static str>(n).copied().unwrap_or("none");
			ui!(patch d, n => <span>{theme}</span>);
		}
	}

	#[test]
	fn context_changes_do_not_patch_a_sibling_on_the_same_host() {
		struct Badge;
		impl RetainedComponent for Badge {
			type Action = std::convert::Infallible;
			type Props<'a> = ();
			type State = ();

			fn mount(_: &mut Document, host: NodeId, (): ()) -> (NodeId, ()) {
				(host, ())
			}

			fn patch(_: &mut Document, _: NodeId, _: &mut (), (): ()) {}

			fn render(doc: &mut Document, owner: NodeId, _: &mut ()) {
				let unread = *doc.use_context::<bool>(owner).unwrap();
				doc.toggle_class(owner, "unread", unread);
			}
		}
		let mut doc = Document::new();
		let body = doc.body();
		doc.provide(body, "light");
		doc.provide(body, true);
		let host = doc.mount_component::<Themed>(body, ());
		doc.attach_component::<Badge>(host, ());
		// Dismiss locally; a theme update must not restore the badge.
		doc.remove_class(host, "unread");
		doc.provide(body, "dark");
		doc.render_components();
		assert_eq!(doc.text_content(host), "dark");
		assert!(!doc.has_class(host, "unread"));
		// Patching the theme must not consume the badge's own notification.
		doc.notify_context::<bool>(body);
		doc.patch_component::<Themed>(host, ());
		doc.render_components();
		assert!(doc.has_class(host, "unread"));
	}

	#[test]
	fn context_changes_and_transfers_render_readers() {
		let mut doc = Document::new();
		let body = doc.body();
		let [left, right] = [doc.create(Tag::Div), doc.create(Tag::Div)];
		doc.append(body, left);
		doc.append(body, right);
		doc.provide(left, "light");
		doc.provide(right, "dark");
		let view = doc.mount_component::<Themed>(left, ());
		assert_eq!(doc.text_content(view), "light");
		doc.provide(left, "sepia");
		doc.render_components();
		assert_eq!(doc.text_content(view), "sepia");
		doc.append(right, view);
		doc.update(doc.now);
		assert_eq!(doc.text_content(view), "dark");
		doc.provide(left, "elsewhere");
		doc.update(doc.now);
		assert_eq!(doc.text_content(view), "dark");
	}

	#[derive(Clone)]
	struct Pick(u32);

	#[test]
	fn application_receives_actions_no_component_consumed() {
		fn view(doc: &mut Document, host: NodeId) -> NodeId {
			ui!(retain doc,host => <ul><li on:click={Pick(7)}>"seven"</li></ul>)
		}
		let mut doc = Document::new();
		let picked = Rc::new(RefCell::new(Vec::new()));
		let body = doc.body();
		let host = doc.create(Tag::Div);
		doc.append(body, host);
		let out = picked.clone();
		doc.on_action::<Pick>(host, move |_, pick| {
			out.borrow_mut().push(pick.0);
			true
		});
		let list = view(&mut doc, host);
		let row = doc.children(list)[0];
		assert!(doc.click(row));
		assert_eq!(*picked.borrow(), [7], "delivered before the click returns");
		doc.remove(host);
		assert!(!doc.emit(row, Pick(8)));
	}

	#[derive(crate::Props)]
	struct PillProps<'a> {
		label: &'a str,
		count: u32,
	}
	struct Pill;
	impl RetainedComponent for Pill {
		type Action = std::convert::Infallible;
		type Props<'a> = PillProps<'a>;
		type State = (String, u32);

		fn mount(d: &mut Document, p: NodeId, props: PillProps<'_>) -> (NodeId, (String, u32)) {
			let n = d.create(Tag::Span);
			d.append(p, n);
			(n, (props.label.to_owned(), props.count))
		}

		fn patch(_: &mut Document, _: NodeId, s: &mut (String, u32), props: PillProps<'_>) {
			props.label.clone_into(&mut s.0);
			s.1 = props.count;
		}

		fn render(d: &mut Document, n: NodeId, s: &mut (String, u32)) {
			ui!(patch d, n => <span>{s.0.as_str()}" "{s.1}</span>);
		}
	}

	#[test]
	fn named_props_patch_the_same_component() {
		fn view(doc: &mut Document, body: NodeId, label: &str, count: u32) -> NodeId {
			ui!(retain doc,body => <div><Pill label={label} count={count} class="pill"/></div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = view(&mut doc, body, "inbox", 1);
		let pill = doc.children(root)[0];
		assert!(doc.has_class(pill, "pill") && doc.attr(pill, "label").is_none());
		assert_eq!(doc.text_content(pill), "inbox 1");
		view(&mut doc, body, "done", 2);
		assert_eq!(doc.children(root), [pill]);
		assert_eq!(doc.text_content(pill), "done 2");
	}

	#[test]
	fn signal_bindings_patch_classes_styles_attributes_and_values() {
		let on = Signal::new(false);
		let opacity = Signal::new(0.5_f32);
		let label = Signal::new(String::from("first"));
		let value = Signal::new(String::from("typed"));
		let mut doc = Document::new();
		let body = doc.body();
		let root = ui!(retain &mut doc,body => <div bind:class:on={&on} bind:style:opacity={&opacity}
			bind:style:--lift={&opacity} bind:attr:aria-label={&label}><input bind:value={&value}/></div>);
		let input = doc.children(root)[0];
		let declares = |doc: &Document, property| {
			doc.node(root)
				.inline
				.as_deref()
				.is_some_and(|s| s.declarations().iter().any(|d| d.property == property))
		};
		assert!(!doc.has_class(root, "on") && declares(&doc, crate::css::Property::Opacity));
		assert_eq!(doc.input_value(input), "typed");
		on.set(&mut doc, true);
		label.set(&mut doc, String::from("second"));
		value.set(&mut doc, String::from("model"));
		assert!(doc.has_class(root, "on"));
		assert!(
			matches!(doc.attr(root, "aria-label"), Some(crate::AttrValue::Str(s)) if s == "second")
		);
		assert_eq!(doc.input_value(input), "model");
	}

	#[test]
	fn dynamic_style_and_attributes_change_only_what_they_wrote() {
		fn view(doc: &mut Document, body: NodeId, style: &str, title: Option<&str>) -> NodeId {
			ui!(retain doc,body => <div style={style} title={title}/>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = view(&mut doc, body, "width:10px;height:4px", Some("a"));
		doc.style(root).var("--drag", 3.0_f32);
		view(&mut doc, body, "width:12px", None);
		let declarations = doc.node(root).inline.as_deref().unwrap().declarations();
		assert!(
			!declarations
				.iter()
				.any(|d| d.property == crate::css::Property::Height)
		);
		assert!(declarations.iter().any(
			|d| matches!(&d.value, crate::css::DeclValue::Custom { name, .. } if name == "--drag")
		));
		assert!(doc.attr(root, "title").is_none());
		doc.update(doc.now);
		assert_eq!(doc.box_size(root).w, 12.0);
		let generation = doc.generation();
		view(&mut doc, body, "width:12px", None);
		assert_eq!(doc.generation(), generation, "an unchanged binding writes nothing");
	}

	#[test]
	fn expression_children_place_external_nodes_and_own_subviews() {
		fn view(doc: &mut Document, body: NodeId, external: Option<NodeId>, badge: bool) -> NodeId {
			ui!(retain doc,body => <div>
				{external}
				if badge { {|doc, parent| ui!(retain doc,parent => <span class="badge">"new"</span>)} }
			</div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let shared = doc.create(Tag::Em);
		doc.append(body, shared);
		let root = view(&mut doc, body, Some(shared), true);
		let badge = doc.children(root)[1];
		assert_eq!(doc.children(root), [shared, badge]);
		view(&mut doc, body, Some(shared), true);
		assert_eq!(doc.children(root), [shared, badge], "a retained subview keeps its node");
		view(&mut doc, body, None, false);
		assert!(
			doc.contains(shared) && doc.parent(shared).is_none(),
			"external: detached, not freed"
		);
		assert!(!doc.contains(badge), "owned: freed with its slot");
	}

	#[test]
	fn ref_slots_follow_a_conditional_element() {
		fn view(doc: &mut Document, body: NodeId, open: bool, slot: &mut Option<NodeId>) -> NodeId {
			*slot = None;
			ui!(retain doc,body => <div>if open { <input ref={slot}/> }</div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let mut field = None;
		let root = view(&mut doc, body, true, &mut field);
		assert_eq!(field, Some(doc.children(root)[0]));
		let first = field;
		view(&mut doc, body, true, &mut field);
		assert_eq!(field, first);
		view(&mut doc, body, false, &mut field);
		assert_eq!(field, None);
	}

	#[test]
	fn channels_and_layout_effects_are_owned_by_their_node() {
		let mut doc = Document::new();
		let body = doc.body();
		let renders = Rc::new(Cell::new(0));
		let counter = doc.mount_component::<Tally>(body, renders);
		let (tx, rx) = flume::unbounded::<u32>();
		doc.receive(counter, rx, move |doc, n| {
			doc.update_component::<Tally, _>(counter, |_, s| s.total += n);
		});
		tx.send(4).unwrap();
		tx.send(5).unwrap();
		doc.run_callbacks();
		doc.update(doc.now);
		assert_eq!(doc.text_content(counter), "9");
		let measured = Rc::new(Cell::new(None));
		let seen = measured.clone();
		doc.set_style(counter, "width:40px;height:10px");
		doc.after_layout(counter, move |doc| seen.set(Some(doc.box_size(counter).w)));
		let sized = Rc::new(Cell::new(0.0));
		let size = sized.clone();
		doc.observe_size(counter, move |_, _, s| size.set(s.w));
		let leaf = doc.create(Tag::Span);
		doc.append(body, leaf);
		let ran = Rc::new(Cell::new(false));
		let flag = ran.clone();
		doc.after_layout(leaf, move |_| flag.set(true));
		doc.remove(leaf);
		doc.begin_layout_batch();
		doc.finish_layout(|_| {});
		assert_eq!((measured.get(), sized.get()), (Some(40.0), 40.0));
		assert!(!ran.get(), "a removed owner's effect never runs");
		doc.remove(counter);
		assert!(tx.send(1).is_err(), "unmount drops the receiver");
	}

	#[test]
	fn a_transferred_row_keeps_its_timers_and_channels_until_unmount() {
		fn render(doc: &mut Document, body: NodeId, lanes: &[(u8, &[u8])]) -> NodeId {
			ui!(retain doc,body => <div>
				for (lane,cards) in lanes.iter().copied(), key = lane {
					<section>for card in cards.iter().copied(), key = card { <p key-scope=cards>{card}</p> }</section>
				}
			</div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let root = render(&mut doc, body, &[(1, &[4]), (2, &[])]);
		let card = doc.children(doc.children(root)[0])[0];
		let fired = Rc::new(Cell::new(0));
		let count = fired.clone();
		doc.after_for(card, 0., move |_| count.set(count.get() + 1));
		let (tx, rx) = flume::unbounded::<()>();
		doc.receive(card, rx, |_, ()| {});
		render(&mut doc, body, &[(1, &[]), (2, &[4])]);
		assert_eq!(doc.children(doc.children(root)[1]), [card]);
		doc.run_callbacks();
		assert_eq!(fired.get(), 1);
		assert!(tx.send(()).is_ok());
		render(&mut doc, body, &[(1, &[]), (2, &[])]);
		assert!(!doc.contains(card));
		assert!(tx.send(()).is_err());
	}

	#[test]
	fn a_typed_action_listens_once_and_emits_its_newest_payload() {
		fn view(doc: &mut Document, host: NodeId, n: u32) -> NodeId {
			ui!(retain doc,host => <ul><li on:click={Pick(n)}>"pick"</li></ul>)
		}
		let mut doc = Document::new();
		let picked = Rc::new(RefCell::new(Vec::new()));
		let body = doc.body();
		let host = doc.create(Tag::Div);
		doc.append(body, host);
		// The receiver re-patches the sender while its action is delivered.
		let out = picked.clone();
		doc.on_action::<Pick>(host, move |doc, pick| {
			out.borrow_mut().push(pick.0);
			view(doc, host, pick.0 + 10);
			true
		});
		let list = view(&mut doc, host, 1);
		let row = doc.children(list)[0];
		view(&mut doc, host, 2);
		let listeners = |doc: &Document| doc.states.events.get(&row).map_or(0, |l| l.len());
		assert_eq!(listeners(&doc), 1, "a patch replaces the payload, not the listener");
		assert!(doc.click(row));
		assert_eq!(*picked.borrow(), [2]);
		assert!(doc.click(row));
		assert_eq!(
			*picked.borrow(),
			[2, 12],
			"the patch made during delivery is what the next click emits"
		);
		assert_eq!(listeners(&doc), 1);
	}

	#[test]
	fn retain_attribute_sets_paint_retention_apart_from_memo() {
		fn render(doc: &mut Document, body: NodeId, rev: u8, dynamic: crate::Retention) -> NodeId {
			ui!(retain doc,body => <div retain="fragment">
				<section memo={rev}>"memoized"</section>
				<p retain="windowed">"windowed"</p>
				<span retain={dynamic}>{rev}</span>
			</div>)
		}
		fn plain(doc: &mut Document, body: NodeId, rev: u8) -> NodeId {
			ui!(retain doc,body => <div memo={rev}><span>{rev}</span></div>)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let host = doc.create(Tag::Div);
		doc.append(body, host);
		let root = plain(&mut doc, host, 1);
		plain(&mut doc, host, 2);
		assert!(
			doc.fragment_roots().is_empty(),
			"a memoized root and its inline children record no layer"
		);
		doc.remove(root);
		let root = render(&mut doc, body, 1, crate::Retention::NONE);
		let [section, p, span] = doc.children(root)[..] else {
			panic!("three children");
		};
		let roots = |doc: &Document| {
			let mut roots: Vec<_> = doc
				.fragment_roots()
				.into_iter()
				.map(|(node, _, windowed)| (node, windowed))
				.collect();
			roots.sort_by_key(|&(node, _)| node);
			roots
		};
		let mut want = vec![(root, false), (p, true)];
		want.sort_by_key(|&(node, _)| node);
		assert_eq!(roots(&doc), want);
		assert!(roots(&doc).iter().all(|&(n, _)| n != section && n != span));
		render(&mut doc, body, 2, crate::Retention::FRAGMENT);
		let mut want = vec![(root, false), (p, true), (span, false)];
		want.sort_by_key(|&(node, _)| node);
		assert_eq!(roots(&doc), want, "a dynamic retention follows its expression");
		render(&mut doc, body, 3, crate::Retention::NONE);
		assert!(roots(&doc).iter().all(|&(n, _)| n != span));
		let mounted = ui!(retain &mut doc, body => <div retain="windowed"/>);
		assert_eq!(
			doc.fragment_roots()
				.into_iter()
				.filter(|&(node, ..)| node == mounted)
				.map(|(node, _, windowed)| (node, windowed))
				.collect::<Vec<_>>(),
			[(mounted, true)]
		);
	}

	#[test]
	fn overdue_timers_keep_deadline_order_and_can_cancel_a_due_sibling() {
		let mut doc = Document::new();
		let body = doc.body();
		let node = doc.create(Tag::Div);
		doc.append(body, node);
		let calls = Rc::new(std::cell::RefCell::new(Vec::new()));
		let held = Rc::new(());
		let weak = Rc::downgrade(&held);
		let cancel = doc.after_for(node, 20.0, move |_| {
			drop(held);
			panic!("canceled timer ran");
		});
		for i in 0..64 {
			let log = calls.clone();
			let owner = if i == 1 { body } else { node };
			doc.after_for(owner, 20.0, move |_| log.borrow_mut().push(i));
		}
		let log = calls.clone();
		doc.after_for(node, 10.0, move |doc| {
			doc.cancel_timer_for(body, cancel);
			assert!(weak.upgrade().is_some(), "wrong owner cannot cancel");
			doc.cancel_timer_for(node, cancel);
			assert!(weak.upgrade().is_none(), "captures released during dispatch");
			doc.after_for(node, 0.0, move |_| log.borrow_mut().push(64));
		});
		doc.update(100.0);
		doc.run_callbacks();
		assert!(calls.borrow().iter().copied().eq(0..64));
		doc.run_callbacks();
		assert!(calls.borrow().iter().copied().eq(0..65));
	}

	#[test]
	fn caller_site_debounces_restart_per_site_and_may_restart_themselves() {
		/// One site, reached from several calls.
		fn poke(doc: &mut Document, node: NodeId, log: &Rc<std::cell::RefCell<Vec<u32>>>, n: u32) {
			let log = log.clone();
			doc.debounce(node, 10.0, move |doc| {
				log.borrow_mut().push(n);
				// Free again as the callback starts: restarting it schedules.
				if n == 2 {
					poke(doc, node, &log, 3);
				}
			});
		}
		let mut doc = Document::new();
		let body = doc.body();
		let node = doc.create(Tag::Div);
		doc.append(body, node);
		let log = Rc::new(std::cell::RefCell::new(Vec::new()));
		poke(&mut doc, node, &log, 1);
		poke(&mut doc, node, &log, 2);
		let other = log.clone();
		doc.debounce(node, 10.0, move |_| other.borrow_mut().push(100));
		doc.update(20.0);
		doc.run_callbacks();
		let mut fired = log.borrow().clone();
		fired.sort_unstable();
		assert_eq!(fired, [2, 100], "the superseded call never fires; another site is independent");
		doc.update(40.0);
		doc.run_callbacks();
		assert_eq!(log.borrow().last(), Some(&3), "a callback restarted its own site");
		poke(&mut doc, node, &log, 4);
		doc.remove(node);
		doc.update(80.0);
		doc.run_callbacks();
		assert!(!log.borrow().contains(&4), "removing the owner cancels its sites");
	}

	/// Shipped builds redact source locations, so all calls look like one
	/// location there, as these two do in every build.
	#[test]
	fn debounces_at_one_source_location_stay_independent() {
		fn later(doc: &mut Document, node: NodeId, f: impl FnOnce(&mut Document) + 'static) {
			doc.debounce(node, 10.0, f);
		}
		let mut doc = Document::new();
		let node = doc.body();
		let fired = Rc::new(Cell::new((false, false)));
		let first = fired.clone();
		later(&mut doc, node, move |_| first.set((true, first.get().1)));
		let second = fired.clone();
		later(&mut doc, node, move |_| second.set((second.get().0, true)));
		doc.update(20.0);
		doc.run_callbacks();
		assert_eq!(fired.get(), (true, true), "neither timer cancels the other");
	}

	#[test]
	fn caller_site_holds_keep_one_resource_per_site_and_key() {
		struct Res(Rc<Cell<u32>>);
		impl Drop for Res {
			fn drop(&mut self) {
				self.0.set(self.0.get() + 1);
			}
		}
		let drops = Rc::new(Cell::new(0));
		let dropped_first = Rc::new(Cell::new(None));
		/// One site, reached from several calls.
		fn hold(
			doc: &mut Document,
			node: NodeId,
			key: u8,
			drops: &Rc<Cell<u32>>,
			seen: &Rc<Cell<Option<u32>>>,
		) -> Option<bool> {
			let (drops, seen) = (drops.clone(), seen.clone());
			doc.hold_keyed(node, key, move |_| {
				seen.set(Some(drops.get()));
				Res(drops)
			})
			.map(|(_, fresh)| fresh)
		}
		let mut doc = Document::new();
		let body = doc.body();
		let node = doc.create(Tag::Div);
		doc.append(body, node);
		assert_eq!(hold(&mut doc, node, 1, &drops, &dropped_first), Some(true));
		assert_eq!(hold(&mut doc, node, 1, &drops, &dropped_first), Some(false));
		let other = drops.clone();
		assert!(
			doc.hold_keyed(node, 1u8, move |_| Res(other))
				.is_some_and(|(_, fresh)| fresh),
			"another call site holds its own"
		);
		assert_eq!(hold(&mut doc, node, 2, &drops, &dropped_first), Some(true));
		assert_eq!(dropped_first.get(), Some(1), "the old resource drops before the new one is made");
		assert_eq!(drops.get(), 1);
		doc.remove(node);
		assert_eq!(drops.get(), 3, "removal drops every site's last resource");
		let gone = doc.create(Tag::Div);
		doc.append(body, gone);
		let after = drops.clone();
		assert!(
			doc.hold_keyed(gone, 1u8, move |doc| {
				doc.remove(gone);
				Res(after)
			})
			.is_none()
		);
		assert_eq!(drops.get(), 4, "an acquire that removes its node drops what it made");
	}
}
