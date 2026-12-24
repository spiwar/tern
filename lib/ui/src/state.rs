//! Typed per-node state: what a stateful component keeps between events.
//!
//! A component that remembers more than its DOM shows (a chooser's options,
//! its open menu, a slider's drag) stores it on its root node with
//! [`Document::set_state`] when it mounts; its handlers and its handle's
//! methods read it back by node and type ([`Document::state`],
//! [`Document::state_mut`]). The state goes when the node is removed, so a
//! handle is a `Copy` of node ids and nothing is shared through
//! `Rc<RefCell<…>>`.
//!
//! Lookups are a hash probe by node plus a short scan by type, made per event
//! by the component that owns the state; style, layout and paint never read
//! it.

use std::{
	any::{Any, TypeId},
	cell::{Cell, RefCell},
	rc::{Rc, Weak},
};

use smallvec::SmallVec;
use stencil_hash::HashMap;

use crate::{Document, NodeId};

/// Empty only while [`Document::with_node_state`] lends the allocation.
type StateSlot = Option<Box<dyn Any>>;

/// The states of one node, by type.
type Slots = SmallVec<[(TypeId, StateSlot); 1]>;

/// Every node's typed state ([`Document::set_state`]).
#[derive(Default)]
pub struct NodeStates {
	/// The nodes holding any, with each type's value.
	map:                    HashMap<NodeId, Slots>,
	pub(crate) tasks:       crate::callbacks::ScopedCallbacks,
	pub(crate) patch_prune: Option<SmallVec<[NodeId; 8]>>,
	pub(crate) events:      HashMap<NodeId, SmallVec<[(crate::EventKind, u64, DocumentHandler); 2]>>,
	/// Capture-phase listeners ([`Document::on_capture`]).
	pub(crate) captures:    HashMap<NodeId, SmallVec<[(crate::EventKind, u64, DocumentHandler); 2]>>,
	/// How many capture-phase listeners each kind has.
	pub(crate) capturing:   HashMap<crate::EventKind, usize>,
	pub(crate) items:       HashMap<NodeId, crate::items::ItemBuilders>,
	next_listener:          u64,
	watches:                HashMap<NodeId, Vec<ContextWatch>>,
	pub(crate) components:  crate::component::Scheduler,
	/// Nodes with a component size observer, in registration order
	/// ([`Document::observe_size`]); removed ones drop out at the next notify.
	pub(crate) sizes:       Vec<NodeId>,
}

pub(crate) type DocumentHandler = Rc<dyn Fn(&mut Document, &mut crate::Event)>;
type ContextEffect = Rc<dyn Fn(&mut Document, NodeId)>;

struct Context<T>(T);
struct ContextWatch {
	kind:    TypeId,
	resolve: fn(&Document, NodeId) -> Option<NodeId>,
	// Cache the result while resolving the watch against the same document.
	source:  Cell<Option<NodeId>>,
	/// `None`: a component's dependency, scheduling its render.
	run:     Option<ContextEffect>,
	reader:  Option<TypeId>,
}

/// Cleanups run even when the entire document drops rather than removing nodes.
#[derive(Default)]
struct Cleanups(Vec<Box<dyn FnOnce()>>);

impl Drop for Cleanups {
	fn drop(&mut self) {
		for f in self.0.drain(..).rev() {
			f();
		}
	}
}

/// An independently updated value. Bindings patch only their target nodes and
/// unsubscribe synchronously on unmount, without scheduling component renders.
pub struct Signal<T>(Rc<SignalData<T>>);
type Binding<T> = dyn Fn(&mut Document, &T);
struct Subscription<T> {
	source:   Weak<SignalData<T>>,
	callback: Rc<Binding<T>>,
}
impl<T> Drop for Subscription<T> {
	fn drop(&mut self) {
		if let Some(data) = self.source.upgrade() {
			let callback = Rc::downgrade(&self.callback);
			data
				.bindings
				.borrow_mut()
				.retain(|slot| !slot.ptr_eq(&callback));
		}
	}
}
/// Names a per-node timer or resource ([`Document::debounce_at`],
/// [`Document::hold_keyed_at`]): a source location, or a type for generic
/// code whose one call serves several sites. Distinct sites on one node are
/// independent; the same site on another node is another slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SiteKey(SiteName);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SiteName {
	Caller(&'static std::panic::Location<'static>),
	Type(TypeId),
}

impl SiteKey {
	/// The source location calling this, or calling the `#[track_caller]`
	/// function this is called from ([`Document::hold_keyed`]). Shipped
	/// builds redact locations (`-Zlocation-detail=none`), which makes them
	/// all equal: where two sites could meet on one node, use [`Self::of`].
	#[track_caller]
	pub fn caller() -> Self {
		Self(SiteName::Caller(std::panic::Location::caller()))
	}

	/// The site type `T` names.
	pub fn of<T: ?Sized + 'static>() -> Self {
		Self(SiteName::Type(TypeId::of::<T>()))
	}
}

/// A node's held resources ([`Document::hold_keyed_at`]): each a site, the
/// type of its [`KeyHold`] (one call site in generic code may hold several)
/// and the hold.
struct Holds(SmallVec<[(SiteKey, TypeId, Box<dyn Any>); 1]>);
struct KeyHold<K, R> {
	key:      K,
	resource: R,
}
struct SignalData<T> {
	value:    RefCell<Rc<T>>,
	bindings: RefCell<Vec<Weak<Binding<T>>>>,
}

impl<T> Clone for Signal<T> {
	fn clone(&self) -> Self {
		Self(self.0.clone())
	}
}

impl<T: 'static> Signal<T> {
	/// Creates a signal with an initial value.
	pub fn new(value: T) -> Self {
		Self(Rc::new(SignalData {
			value:    RefCell::new(Rc::new(value)),
			bindings: RefCell::default(),
		}))
	}

	/// Patches `owner` now and whenever the signal changes.
	pub fn bind(
		&self,
		doc: &mut Document,
		owner: NodeId,
		patch: impl Fn(&mut Document, NodeId, &T) + 'static,
	) {
		if !doc.contains(owner) {
			return;
		}
		let binding = self.subscribe(owner, patch);
		let callback = binding.callback.clone();
		doc.on_unmount(owner, move || drop(binding));
		let current = self.0.value.borrow().clone();
		callback(doc, &current);
	}

	fn subscribe(
		&self,
		owner: NodeId,
		patch: impl Fn(&mut Document, NodeId, &T) + 'static,
	) -> Subscription<T> {
		let callback: Rc<Binding<T>> = Rc::new(move |doc, value| patch(doc, owner, value));
		self.0.bindings.borrow_mut().push(Rc::downgrade(&callback));
		Subscription { source: Rc::downgrade(&self.0), callback }
	}

	/// A compiled signal binding follows a changed source, dropping the
	/// previous subscription before it delivers the new initial value.
	#[doc(hidden)]
	pub fn bind_site<Site: 'static>(
		&self,
		doc: &mut Document,
		owner: NodeId,
		patch: impl Fn(&mut Document, NodeId, &T) + 'static,
	) {
		let Some((binding, true)) =
			doc.hold_keyed_at(owner, SiteKey::of::<Site>(), Rc::as_ptr(&self.0), |_| {
				self.subscribe(owner, patch)
			})
		else {
			return;
		};
		let callback = binding.callback.clone();
		let current = self.0.value.borrow().clone();
		callback(doc, &current);
	}

	/// Notifies live bindings only when the value changes. A nested update
	/// supersedes this notification rather than delivering stale values.
	pub fn set(&self, doc: &mut Document, value: T)
	where
		T: PartialEq,
	{
		if **self.0.value.borrow() == value {
			return;
		}
		let current = {
			let mut stored = self.0.value.borrow_mut();
			if let Some(slot) = Rc::get_mut(&mut *stored) {
				*slot = value;
			} else {
				*stored = Rc::new(value);
			}
			stored.clone()
		};
		let listeners: SmallVec<[_; 4]> = self.0.bindings.borrow().iter().cloned().collect();
		for listener in listeners {
			if !Rc::ptr_eq(&current, &self.0.value.borrow()) {
				break;
			}
			if let Some(listener) = listener.upgrade() {
				listener(doc, &current);
			}
		}
	}
}

impl Document {
	pub(crate) fn free_node_scope(&mut self, node: NodeId) {
		if !self.states.items.is_empty() {
			self.states.items.remove(&node);
		}
		if !self.states.events.is_empty()
			&& let Some(events) = self.states.events.remove(&node)
		{
			for (kind, ..) in events {
				self.anim.motion.unlisten(kind, 1);
			}
		}
		if !self.states.captures.is_empty()
			&& let Some(captures) = self.states.captures.remove(&node)
		{
			for (kind, ..) in captures {
				self.anim.motion.unlisten(kind, 1);
				if let Some(count) = self.states.capturing.get_mut(&kind) {
					*count -= 1;
					if *count == 0 {
						self.states.capturing.remove(&kind);
					}
				}
			}
		}
		if !self.states.watches.is_empty() {
			self.states.watches.remove(&node);
		}
		self.states.components.forget(node);
		self.states.tasks.remove(node);
		if self.states.map.is_empty() {
			return;
		}
		self.release_node_images(node);
		self.states.map.remove(&node);
	}

	/// Keeps an acquired resource while this call site's key is unchanged
	/// on `node`: the source location calling it names the resource
	/// ([`SiteKey::caller`]), so no marker type is needed unless another call
	/// holds the same key and resource types on `node`. The old resource
	/// drops before acquiring its replacement; removal drops the last one.
	/// Returns the resource and whether it was just acquired.
	#[track_caller]
	pub fn hold_keyed<K: PartialEq + 'static, R: 'static>(
		&mut self,
		node: NodeId,
		key: K,
		acquire: impl FnOnce(&mut Document) -> R,
	) -> Option<(&R, bool)> {
		self.hold_keyed_at(node, SiteKey::caller(), key, acquire)
	}

	/// [`Self::hold_keyed`] for the resource `site` names on `node`. An
	/// `acquire` that holds the same site again (reentrantly) is replaced
	/// by the resource it returns; one that removes `node` drops it.
	pub fn hold_keyed_at<K: PartialEq + 'static, R: 'static>(
		&mut self,
		node: NodeId,
		site: SiteKey,
		key: K,
		acquire: impl FnOnce(&mut Document) -> R,
	) -> Option<(&R, bool)> {
		if !self.contains(node) {
			return None;
		}
		let ty = TypeId::of::<KeyHold<K, R>>();
		let at = |doc: &Document| {
			doc.state::<Holds>(node)?
				.0
				.iter()
				.position(|(s, t, _)| *s == site && *t == ty)
		};
		let found = at(&*self);
		let fresh = !found.is_some_and(|i| {
			self.state::<Holds>(node).is_some_and(|h| {
				h.0[i]
					.2
					.downcast_ref::<KeyHold<K, R>>()
					.is_some_and(|hold| hold.key == key)
			})
		});
		if fresh {
			if let Some(i) = found
				&& let Some(holds) = self.state_mut::<Holds>(node)
			{
				drop(holds.0.swap_remove(i));
			}
			let resource = acquire(self);
			if !self.contains(node) {
				return None;
			}
			let hold: Box<dyn Any> = Box::new(KeyHold { key, resource });
			match at(&*self) {
				Some(i) => {
					if let Some(holds) = self.state_mut::<Holds>(node) {
						holds.0[i].2 = hold;
					}
				},
				None => {
					if let Some(holds) = self.state_mut::<Holds>(node) {
						holds.0.push((site, ty, hold));
					} else {
						self.set_state(node, Holds(smallvec::smallvec![(site, ty, hold)]));
					}
				},
			}
		}
		let holds = self.state::<Holds>(node)?;
		let i = holds
			.0
			.iter()
			.position(|(s, t, _)| *s == site && *t == ty)?;
		holds.0[i]
			.2
			.downcast_ref::<KeyHold<K, R>>()
			.map(|hold| (&hold.resource, fresh))
	}

	/// Registers a destructor owned by this node. Detaching or moving it
	/// keeps the resource; removing it, an ancestor, or the document releases
	/// it.
	pub fn on_unmount(&mut self, node: NodeId, f: impl FnOnce() + 'static) {
		if !self.contains(node) {
			f();
			return;
		}
		if let Some(cleanups) = self.state_mut::<Cleanups>(node) {
			cleanups.0.push(Box::new(f));
		} else {
			self.set_state(node, Cleanups(vec![Box::new(f)]));
		}
	}

	/// Subscribes `handler` to `kind` events targeting `node` or bubbling
	/// through it ([`Document::on`]).
	pub fn on_event(
		&mut self,
		node: NodeId,
		kind: crate::EventKind,
		handler: impl Fn(&mut Document, &mut crate::Event) + 'static,
	) {
		self.on(node, kind, handler);
	}

	/// Capture-phase document subscription ([`Document::on_capture`]).
	pub fn on_capture_event(
		&mut self,
		node: NodeId,
		kind: crate::EventKind,
		handler: impl Fn(&mut Document, &mut crate::Event) + 'static,
	) {
		self.on_capture(node, kind, handler);
	}

	pub(crate) fn event_kinds(&self, node: NodeId) -> impl Iterator<Item = crate::EventKind> + '_ {
		self
			.states
			.events
			.get(&node)
			.into_iter()
			.flatten()
			.map(|(kind, ..)| *kind)
	}

	pub(crate) fn listener_order(&mut self) -> u64 {
		let seq = self.states.next_listener;
		self.states.next_listener += 1;
		seq
	}

	fn context_source<T: 'static>(&self, node: NodeId) -> Option<NodeId> {
		self
			.inclusive_ancestors(node)
			.find(|&n| self.state::<Context<T>>(n).is_some())
	}

	/// Nearest provision of `T`, following the current tree rather than the
	/// tree in which this component was first mounted.
	pub fn context<T: 'static>(&self, node: NodeId) -> Option<&T> {
		self
			.context_source::<T>(node)
			.and_then(|n| self.state::<Context<T>>(n))
			.map(|v| &v.0)
	}

	/// Replaces a provision and wakes only subscribers whose effective value
	/// changed.
	pub fn provide<T: PartialEq + 'static>(&mut self, node: NodeId, value: T) {
		if !self.contains(node) || self.state::<Context<T>>(node).is_some_and(|v| v.0 == value) {
			return;
		}
		self.set_state(node, Context(value));
		self.refresh_context(node, Some(TypeId::of::<T>()));
	}

	/// Notifies consumers of an existing provision whose contents changed
	/// in place. A nearer provision still shadows this one.
	pub fn notify_context<T: 'static>(&mut self, node: NodeId) {
		if self.state::<Context<T>>(node).is_some() {
			self.refresh_context(node, Some(TypeId::of::<T>()));
		}
	}

	/// Observes the nearest `T` now and on replacement or transfer into another
	/// scope.
	pub fn watch_context<T: 'static>(
		&mut self,
		node: NodeId,
		effect: impl Fn(&mut Document, NodeId) + 'static,
	) {
		if !self.contains(node) {
			return;
		}
		let source = self.context_source::<T>(node);
		let run: ContextEffect = Rc::new(effect);
		self
			.states
			.watches
			.entry(node)
			.or_default()
			.push(ContextWatch {
				kind:    TypeId::of::<T>(),
				resolve: Self::context_source::<T>,
				source:  Cell::new(source),
				run:     Some(run.clone()),
				reader:  None,
			});
		run(self, node);
	}

	/// Makes component `root` render again when its nearest `T` changes or
	/// it moves under another provision ([`Document::use_context`]).
	pub(crate) fn depend_on_context<T: 'static>(&mut self, root: NodeId, reader: Option<TypeId>) {
		let kind = TypeId::of::<T>();
		if self.states.watches.get(&root).is_some_and(|w| {
			w.iter()
				.any(|w| w.kind == kind && w.reader == reader && w.run.is_none())
		}) {
			return;
		}
		let source = self.context_source::<T>(root);
		self
			.states
			.watches
			.entry(root)
			.or_default()
			.push(ContextWatch {
				kind,
				resolve: Self::context_source::<T>,
				source: Cell::new(source),
				run: None,
				reader,
			});
	}

	pub(crate) fn refresh_context(&mut self, root: NodeId, kind: Option<TypeId>) {
		if self.states.watches.is_empty() || !self.contains(root) {
			return;
		}
		let mut pending = SmallVec::<[(NodeId, Option<ContextEffect>, Option<TypeId>); 4]>::new();
		let mut effects = 0;
		let mut collect = |node, watches: &[ContextWatch]| {
			// A move changes every context, but only under the moved root.
			if kind.is_none() && !self.inclusive_ancestors(node).any(|p| p == root) {
				return;
			}
			for watch in watches {
				if kind.is_some_and(|k| k != watch.kind) {
					continue;
				}
				let source = (watch.resolve)(self, node);
				if kind.is_some() {
					// Resolving this type tests both ancestry and shadowing.
					// All subscriptions of the same type here see the same source.
					if source != Some(root) {
						return;
					}
				} else if source == watch.source.get() {
					continue;
				}
				watch.source.set(source);
				effects += usize::from(watch.run.is_some());
				pending.push((node, watch.run.clone(), watch.reader));
			}
		};
		if self.children(root).is_empty() {
			// Most insertions are new leaves: just one lookup, regardless of
			// how many other nodes read context.
			if let Some(watches) = self.states.watches.get(&root) {
				collect(root, watches);
			}
		} else {
			// Providers and moved branches can cover thousands of unwatched
			// nodes. Never walk those subtrees to find their subscribers.
			for (&node, watches) in &self.states.watches {
				collect(node, watches);
			}
		}
		// Synchronous effects run parent first and in registration order on
		// the same node. Component renders have their own ordered scheduler.
		if effects > 1 {
			pending.sort_by(|a, b| self.compare_tree_order(a.0, b.0));
		}
		for (node, run, reader) in pending {
			if !self.contains(node) {
				continue;
			}
			match run {
				Some(run) => run(self, node),
				None => self.schedule_render_for(node, reader),
			}
		}
	}

	/// Node `node`'s state of type `T`, when it holds one.
	pub fn state<T: 'static>(&self, node: NodeId) -> Option<&T> {
		let id = TypeId::of::<T>();
		self
			.states
			.map
			.get(&node)?
			.iter()
			.find(|(t, _)| *t == id)
			.and_then(|(_, v)| v.as_ref()?.downcast_ref())
	}

	fn state_slot_mut<T: 'static>(&mut self, node: NodeId) -> Option<&mut StateSlot> {
		let id = TypeId::of::<T>();
		self
			.states
			.map
			.get_mut(&node)?
			.iter_mut()
			.find(|(t, _)| *t == id)
			.map(|(_, slot)| slot)
	}

	/// Node `node`'s state of type `T`, mutably, when it holds one.
	pub fn state_mut<T: 'static>(&mut self, node: NodeId) -> Option<&mut T> {
		self.state_slot_mut::<T>(node)?.as_mut()?.downcast_mut()
	}

	/// Lends `node`'s state and the document disjointly to `f`, without
	/// moving or reallocating the state. Returns `None` if the state is
	/// absent or already lent. The state is restored even on unwind, unless
	/// `f` removed the node or replaced the state.
	pub fn with_node_state<T: 'static, R>(
		&mut self,
		node: NodeId,
		f: impl FnOnce(&mut Document, &mut T) -> R,
	) -> Option<R> {
		let mut value = self.state_slot_mut::<T>(node)?.take()?;
		let state = value.downcast_mut::<T>().expect("typed node slot");
		let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self, state)));
		if let Some(slot) = self.state_slot_mut::<T>(node)
			&& slot.is_none()
		{
			*slot = Some(value);
		}
		Some(result.unwrap_or_else(|e| std::panic::resume_unwind(e)))
	}

	/// Gives node `node` the state `value`, replacing its state of that type.
	/// No-op for a removed node: what it would hold goes at once.
	pub fn set_state<T: 'static>(&mut self, node: NodeId, value: T) {
		if !self.contains(node) {
			return;
		}
		let id = TypeId::of::<T>();
		let slots = self.states.map.entry(node).or_default();
		match slots.iter_mut().find(|(t, _)| *t == id) {
			Some((_, Some(slot))) => *slot.downcast_mut::<T>().expect("typed node slot") = value,
			Some((_, slot)) => *slot = Some(Box::new(value)),
			None => slots.push((id, Some(Box::new(value)))),
		}
	}

	/// Takes node `node`'s state of type `T` off it.
	pub fn take_state<T: 'static>(&mut self, node: NodeId) -> Option<T> {
		let id = TypeId::of::<T>();
		let slots = self.states.map.get_mut(&node)?;
		let i = slots.iter().position(|(t, _)| *t == id)?;
		let value = slots[i].1.take()?;
		slots.swap_remove(i);
		if slots.is_empty() {
			self.states.map.remove(&node);
		}
		value.downcast().ok().map(|v| *v)
	}
}

#[cfg(test)]
mod tests {
	use crate::{Document, Tag};

	/// A component's state.
	#[derive(Debug, PartialEq)]
	struct Count(u32);

	#[test]
	fn context_watchers_follow_a_moved_subtree_and_respect_nearer_providers() {
		let mut doc = Document::new();
		let [left, right, group, label, inner, nested] =
			std::array::from_fn(|_| doc.create(Tag::Div));
		doc.append(doc.body(), left);
		doc.append(doc.body(), right);
		doc.append(left, group);
		doc.append(group, label);
		doc.append(group, inner);
		doc.append(inner, nested);
		doc.provide(left, "left");
		doc.provide(right, "right");
		for node in [label, nested] {
			doc.watch_context::<&str>(node, |d, n| {
				let value = *d.context::<&str>(n).expect("a provider");
				d.set_text(n, value);
			});
		}
		assert_eq!(doc.text_content(group), "leftleft");
		doc.provide(inner, "inner");
		doc.append(right, group);
		assert_eq!(doc.text_content(group), "rightinner");
		doc.provide(left, "old");
		doc.provide(right, "new");
		assert_eq!(doc.text_content(group), "newinner");
	}

	#[test]
	fn state_is_typed_per_node_and_mutable() {
		let mut doc = Document::new();
		let body = doc.body();
		let a = doc.create(Tag::Div);
		let b = doc.create(Tag::Div);
		doc.append(body, a);
		doc.append(body, b);
		assert_eq!(doc.state::<Count>(a), None);
		doc.set_state(a, Count(1));
		doc.set_state(a, String::from("label"));
		assert_eq!(doc.state::<Count>(a), Some(&Count(1)));
		assert_eq!(doc.state::<String>(a).map(String::as_str), Some("label"));
		assert_eq!(doc.state::<Count>(b), None, "another node holds none");
		doc.state_mut::<Count>(a).unwrap().0 += 1;
		assert_eq!(doc.state::<Count>(a), Some(&Count(2)));
		doc.set_state(a, Count(7));
		assert_eq!(doc.state::<Count>(a), Some(&Count(7)), "setting again replaces");
		assert_eq!(doc.take_state::<Count>(a), Some(Count(7)));
		assert_eq!(doc.state::<Count>(a), None);
		assert_eq!(doc.state::<String>(a).map(String::as_str), Some("label"));
	}

	#[test]
	fn a_state_loan_restores_on_unwind_but_never_over_a_replacement_or_removal() {
		let mut doc = Document::new();
		let node = doc.create(Tag::Div);
		doc.append(doc.body(), node);
		doc.set_state(node, Count(1));
		let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
			doc.with_node_state::<Count, ()>(node, |doc, count| {
				assert_eq!(doc.with_node_state::<Count, _>(node, |_, c| c.0), None);
				assert_eq!(doc.take_state::<Count>(node), None);
				count.0 += 1;
				panic!("interrupted callback");
			});
		}));
		assert!(result.is_err());
		assert_eq!(doc.state::<Count>(node), Some(&Count(2)));

		doc.with_node_state::<Count, _>(node, |doc, _| doc.set_state(node, Count(3)));
		assert_eq!(doc.state::<Count>(node), Some(&Count(3)));
		doc.with_node_state::<Count, _>(node, |doc, _| doc.remove(node));
		assert_eq!(doc.state::<Count>(node), None);
	}

	#[test]
	fn image_replacement_and_unmount_cancel_pending_uploads() {
		let mut doc = Document::new();
		let body = doc.body();
		let host = doc.create(Tag::Div);
		let img = doc.create(Tag::Span);
		doc.append(body, host);
		doc.append(host, img);
		let pixel = |red| crate::gfx::ImageData {
			width:  1,
			height: 1,
			format: crate::gfx::ImageFormat::Rgba8Premul,
			bytes:  vec![red, 0, 0, 255],
		};
		let old = doc.add_image_for(img, pixel(1));
		let next = doc.replace_image_for(img, old, pixel(2));
		assert!(!doc.images.contains_key(&old));
		assert_eq!(doc.images[&next].pending.as_ref().unwrap().bytes, [2, 0, 0, 255]);
		doc.remove(host);
		assert!(!doc.images.contains_key(&next));
	}

	#[test]
	fn images_replaced_between_paints_do_not_pile_up() {
		let mut doc = Document::new();
		let node = doc.create(Tag::Div);
		doc.append(doc.body(), node);
		let pixel = |red| crate::gfx::ImageData {
			width:  1,
			height: 1,
			format: crate::gfx::ImageFormat::Rgba8Premul,
			bytes:  vec![red, 0, 0, 255],
		};
		let mut shown = doc.add_image_for(node, pixel(0));
		for frame in 1..=10_000_u32 {
			shown = doc.replace_image_for(node, shown, pixel(frame as u8));
		}
		assert_eq!(doc.images.len(), 1, "only the frame shown last is kept");
		assert!(doc.images.contains_key(&shown));
		assert!(doc.images.capacity() < 100, "nor does the map keep room for the others");
	}

	#[test]
	fn one_node_owns_several_images_independently() {
		let mut doc = Document::new();
		let body = doc.body();
		let host = doc.create(Tag::Div);
		let other = doc.create(Tag::Div);
		doc.append(body, host);
		doc.append(body, other);
		let pixel = |red| crate::gfx::ImageData {
			width:  1,
			height: 1,
			format: crate::gfx::ImageFormat::Rgba8Premul,
			bytes:  vec![red, 0, 0, 255],
		};
		let live = |doc: &Document, k| doc.images.contains_key(&k);
		let [a, b] = [1, 2].map(|red| doc.add_image_for(host, pixel(red)));
		let c = doc.add_mipmapped_image_for(host, pixel(3));
		doc.update_image(
			c,
			crate::gfx::ImageRegion { x: 0, y: 0, width: 1, height: 1 },
			&[255; 4],
			4,
		);
		assert_eq!(doc.images[&c].pending.as_ref().unwrap().bytes, [3, 0, 0, 255]);
		let foreign = doc.add_image_for(other, pixel(9));
		assert!([a, b, c].iter().all(|&k| live(&doc, k)), "adding keeps the others");
		// Replacing one releases only it; a key the node does not own is not
		// released and the data joins the node's images.
		let b2 = doc.replace_image_for(host, b, pixel(4));
		assert!(!live(&doc, b) && live(&doc, a) && live(&doc, c) && live(&doc, b2));
		let joined = doc.replace_image_for(host, foreign, pixel(5));
		assert!(live(&doc, foreign) && live(&doc, joined));
		assert!(!doc.release_image_for(host, foreign), "owned by another node");
		assert!(doc.release_image_for(host, a));
		assert!(!doc.release_image_for(host, a), "released once");
		assert!(!live(&doc, a) && live(&doc, c));
		let frame = doc.add_image_for(host, pixel(7));
		doc.remove_image(frame);
		assert!(!live(&doc, frame) && !doc.release_image_for(host, frame));
		doc.remove(host);
		assert!([b2, c, joined].iter().all(|&k| !live(&doc, k)));
		assert!(live(&doc, foreign), "another node's image stays");
		// A removed node cannot leave pending pixels behind.
		let gone = doc.add_image_for(host, pixel(6));
		assert!(!doc.images.contains_key(&gone));
	}

	#[test]
	fn state_goes_with_its_node() {
		let mut doc = Document::new();
		let body = doc.body();
		let list = doc.create(Tag::Ul);
		let item = doc.create(Tag::Li);
		doc.append(body, list);
		doc.append(list, item);
		doc.set_state(list, Count(1));
		doc.set_state(item, Count(2));
		doc.remove(list);
		assert_eq!(doc.state::<Count>(list), None);
		assert_eq!(doc.state::<Count>(item), None, "a removed subtree's state goes too");
		assert!(doc.states.map.is_empty());
		doc.set_state(list, Count(3));
		assert_eq!(doc.state::<Count>(list), None, "a removed node takes none");
		assert!(doc.states.map.is_empty());
	}
}
