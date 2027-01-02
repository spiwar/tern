//! Conditions that depend on the target's ancestors rather than the viewport.
use std::{
	cell::RefCell,
	hash::{Hash, Hasher},
	rc::Rc,
};

use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};

use super::{
	Styles,
	matching::{BucketKey, CompiledSelector, Filing, with_attribute_text},
};
use crate::{
	Atom, AttrValue, Document, NodeId, Tag,
	css::{
		self, Combinator, Compound, ContainerQuery, Keyword as K, Property as P, PseudoClass,
		Selector, SizeAxis, Value,
	},
};

thread_local! { static HOST_ATTRIBUTE: Atom = Atom::new("data-component"); }
pub(super) fn host_attribute() -> Atom {
	HOST_ATTRIBUTE.with(|atom| *atom)
}

#[cfg(test)]
thread_local! {
	/// Elements scope resolution examined on this thread: each extension of
	/// an element's scope state and each ancestor a scope root search visits.
	pub(super) static SCOPE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn visited() {
	SCOPE_VISITS.with(|visits| visits.set(visits.get() + 1));
}

/// Identifies a registered `@scope` prelude or component host boundary for
/// O(1) bitmask pruning in [`super::sheet::RuleIndex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ScopeId(u32);

/// Conservative 128-bit membership mask over [`ScopeId`]s.
///
/// The first 128 live scope IDs occupy distinct bits with zero false
/// positives; additional IDs fold modulo 128 so pruning remains sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ScopeMask([u64; 2]);

impl ScopeMask {
	pub(super) const EMPTY: Self = Self([0; 2]);

	const fn bit(id: ScopeId) -> (usize, u64) {
		let idx = (id.0 as usize) & 127;
		(idx >> 6, 1u64 << (idx & 63))
	}

	pub(super) const fn insert(&mut self, id: ScopeId) {
		let (word, mask) = Self::bit(id);
		self.0[word] |= mask;
	}

	pub(super) const fn contains_id(self, id: ScopeId) -> bool {
		let (word, mask) = Self::bit(id);
		(self.0[word] & mask) != 0
	}

	pub(super) const fn contains(self, required: Self) -> bool {
		(self.0[0] & required.0[0]) == required.0[0] && (self.0[1] & required.0[1]) == required.0[1]
	}

	pub(super) const fn is_empty(self) -> bool {
		(self.0[0] | self.0[1]) == 0
	}

	pub(super) const fn overlaps(self, other: Self) -> bool {
		((self.0[0] & other.0[0]) | (self.0[1] & other.0[1])) != 0
	}

	pub(super) const fn union(self, other: Self) -> Self {
		Self([self.0[0] | other.0[0], self.0[1] | other.0[1]])
	}
}

/// Inclusive scope membership and the nearest component boundaries. A part
/// can itself be a host, so its exporter and that exporter's parent may be
/// the second and third hosts respectively.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ActiveScopes {
	mask:  ScopeMask,
	hosts: [Option<Host>; 3],
}

#[derive(Clone, Copy, Debug)]
struct Host {
	node: NodeId,
	hops: u32,
}

impl ActiveScopes {
	/// Whether the subject could be inside every required scope.
	pub(super) const fn contains(&self, required: ScopeMask) -> bool {
		self.mask.contains(required)
	}

	/// Whether the subject is inside at least one scope in `union`.
	pub(super) const fn overlaps(&self, union: ScopeMask) -> bool {
		self.mask.overlaps(union)
	}

	fn host(&self, doc: &Document, component: &str, through_part: bool) -> Option<Host> {
		let mut hosts = self.hosts.iter().flatten().copied();
		let mut host = hosts.next()?;
		if through_part && host.hops == 0 {
			host = hosts.next()?;
		}
		let key = host_attribute();
		let matches = |host: Host| {
			with_attribute_text(doc.nodes[host.node].attr(key), |name| name == Some(component))
		};
		if matches(host) {
			return Some(host);
		}
		// Nested hosts participate in the parent's layout. Below them only
		// an exposed part is visible, and only across one boundary.
		if host.hops != 0 && !through_part {
			return None;
		}
		hosts.next().filter(|&host| matches(host))
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ScopeKey {
	Component(&'static str),
	Roots(Rc<[Selector]>),
}

#[derive(Debug)]
struct ScopeEntry {
	key:      ScopeKey,
	refcount: u32,
	roots:    Rc<[CompiledSelector]>,
}

/// Scope root selectors indexed by their subject compound's features.
#[derive(Debug, Default)]
struct ScopeBuckets {
	ids:       HashMap<Box<str>, SmallVec<[ScopeId; 2]>>,
	classes:   HashMap<Atom, SmallVec<[ScopeId; 2]>>,
	tags:      HashMap<Tag, SmallVec<[ScopeId; 2]>>,
	values:    HashMap<Atom, HashMap<Box<str>, SmallVec<[ScopeId; 2]>>>,
	attrs:     HashMap<Atom, SmallVec<[ScopeId; 2]>>,
	root:      SmallVec<[ScopeId; 2]>,
	universal: SmallVec<[ScopeId; 2]>,
}

impl ScopeBuckets {
	fn push(list: &mut SmallVec<[ScopeId; 2]>, id: ScopeId) {
		if !list.contains(&id) {
			list.push(id);
		}
	}

	fn file(&mut self, key: BucketKey, id: ScopeId) {
		match key {
			BucketKey::Root => Self::push(&mut self.root, id),
			BucketKey::Id(name) => Self::push(self.ids.entry(name).or_default(), id),
			BucketKey::Class(class) => Self::push(self.classes.entry(class).or_default(), id),
			BucketKey::Tag(tag) => Self::push(self.tags.entry(tag).or_default(), id),
			BucketKey::Value(name, value) => Self::push(
				self
					.values
					.entry(name)
					.or_default()
					.entry(value)
					.or_default(),
				id,
			),
			BucketKey::Attr(name) => Self::push(self.attrs.entry(name).or_default(), id),
		}
	}

	fn file_universal(&mut self, id: ScopeId) {
		Self::push(&mut self.universal, id);
	}

	fn remove(&mut self, id: ScopeId) {
		let keep = |list: &mut SmallVec<[ScopeId; 2]>| {
			list.retain(|x| *x != id);
			!list.is_empty()
		};
		self.ids.retain(|_, v| keep(v));
		self.classes.retain(|_, v| keep(v));
		self.tags.retain(|_, v| keep(v));
		for values in self.values.values_mut() {
			values.retain(|_, v| keep(v));
		}
		self.values.retain(|_, v| !v.is_empty());
		self.attrs.retain(|_, v| keep(v));
		self.root.retain(|x| *x != id);
		self.universal.retain(|x| *x != id);
	}

	fn each(&self, doc: &Document, node: NodeId, mut consider: impl FnMut(&[ScopeId])) {
		let n = &doc.nodes[node];
		if !self.ids.is_empty() && !n.attrs.is_empty() {
			with_attribute_text(n.attr(Atom::ID), |id| {
				if let Some(ids) = id.and_then(|id| self.ids.get(id)) {
					consider(ids);
				}
			});
		}
		if !self.classes.is_empty() {
			for class in &n.classes {
				if let Some(ids) = self.classes.get(class) {
					consider(ids);
				}
			}
		}
		if !self.tags.is_empty()
			&& let Some(ids) = n.tag().and_then(|tag| self.tags.get(&tag))
		{
			consider(ids);
		}
		if !(self.values.is_empty() && self.attrs.is_empty()) {
			for (name, value) in &n.attrs {
				if let Some(values) = self.values.get(name) {
					with_attribute_text(Some(value), |text| {
						if let Some(ids) = text.and_then(|text| values.get(text)) {
							consider(ids);
						}
					});
				}
				if *value != AttrValue::Bool(false)
					&& let Some(ids) = self.attrs.get(name)
				{
					consider(ids);
				}
			}
		}
		if !self.root.is_empty() && node == doc.root() {
			consider(&self.root);
		}
		if !self.universal.is_empty() {
			consider(&self.universal);
		}
	}
}

/// Registry of active `@scope` preludes and component hosts in a document.
#[derive(Debug, Default)]
pub(super) struct ScopeRegistry {
	entries:      Vec<Option<ScopeEntry>>,
	free:         Vec<u32>,
	by_key:       HashMap<ScopeKey, ScopeId>,
	by_component: HashMap<&'static str, ScopeId>,
	/// Interned `@scope (...) to (...)` limit lists so sheets sharing the same
	/// roots and limits share one [`ScopeCache::bounded`] key across the walk.
	by_limits:    HashMap<Rc<[Selector]>, u32>,
	buckets:      ScopeBuckets,
	active_count: usize,
}

impl ScopeRegistry {
	pub(super) const fn is_empty(&self) -> bool {
		self.active_count == 0
	}

	fn alloc(&mut self, key: ScopeKey, roots: Rc<[CompiledSelector]>) -> ScopeId {
		let id = if let Some(slot) = self.free.pop() {
			self.entries[slot as usize] = Some(ScopeEntry { key: key.clone(), refcount: 1, roots });
			ScopeId(slot)
		} else {
			let slot = u32::try_from(self.entries.len()).expect("fewer than 2^32 scopes");
			self
				.entries
				.push(Some(ScopeEntry { key: key.clone(), refcount: 1, roots }));
			ScopeId(slot)
		};
		self.by_key.insert(key, id);
		self.active_count += 1;
		id
	}

	fn retain(&mut self, id: ScopeId) {
		self.entries[id.0 as usize]
			.as_mut()
			.expect("live scope entry")
			.refcount += 1;
	}

	fn acquire_component(&mut self, component: &'static str) -> ScopeId {
		let key = ScopeKey::Component(component);
		if let Some(&id) = self.by_component.get(component) {
			self.retain(id);
			return id;
		}
		let id = self.alloc(key, Rc::from([]));
		self.by_component.insert(component, id);
		id
	}

	fn intern_limits(&mut self, limits: &[Selector]) -> u32 {
		if let Some(&id) = self.by_limits.get(limits) {
			return id;
		}
		let id = u32::try_from(self.by_limits.len() + 1).expect("fewer than 2^32 scope limit lists");
		self.by_limits.insert(Rc::from(limits), id);
		id
	}

	/// Takes a reference to the scope of the elements matching a root
	/// selector in `source`, for [`Self::release`] to give back. The roots
	/// must match alike whatever the host or enclosing scope.
	pub(super) fn acquire_roots(
		&mut self,
		source: Rc<[Selector]>,
		compiled: &Rc<[CompiledSelector]>,
	) -> ScopeId {
		let key = ScopeKey::Roots(source);
		if let Some(&id) = self.by_key.get(&key) {
			self.retain(id);
			return id;
		}
		let id = self.alloc(key, Rc::clone(compiled));
		for sel in compiled.iter() {
			if sel.never_matches() {
				continue;
			}
			match sel.filing(&[]).0 {
				Filing::Subject(keys) => {
					for k in keys {
						self.buckets.file(k, id);
					}
				},
				Filing::Parent(_) | Filing::Universal => self.buckets.file_universal(id),
			}
		}
		id
	}

	pub(super) fn release(&mut self, ids: &[ScopeId]) {
		for &id in ids {
			let Some(entry) = self.entries[id.0 as usize].as_mut() else {
				continue;
			};
			entry.refcount -= 1;
			if entry.refcount == 0 {
				let entry = self.entries[id.0 as usize].take().expect("checked above");
				self.by_key.remove(&entry.key);
				match entry.key {
					ScopeKey::Component(name) => {
						self.by_component.remove(name);
					},
					ScopeKey::Roots(_) => self.buckets.remove(id),
				}
				self.free.push(id.0);
				self.active_count -= 1;
			}
		}
	}

	/// Advance the parent's scope state to `node`. Unregistered component
	/// hosts still hide their descendants from the enclosing sheet.
	pub(super) fn extend(&self, doc: &Document, node: NodeId, active: &mut ActiveScopes) {
		if !self.by_component.is_empty() {
			for host in active.hosts.iter_mut().flatten() {
				host.hops += 1;
			}
			let n = &doc.nodes[node];
			if !n.attrs.is_empty() {
				with_attribute_text(n.attr(host_attribute()), |name| {
					let Some(name) = name else { return };
					active.hosts.rotate_right(1);
					active.hosts[0] = Some(Host { node, hops: 0 });
					if let Some(&id) = self.by_component.get(name) {
						active.mask.insert(id);
					}
				});
			}
			if self.active_count == self.by_component.len() {
				return;
			}
		}
		self.buckets.each(doc, node, |ids| {
			for &id in ids {
				// Even a folded bit already present cannot change the mask.
				if active.mask.contains_id(id) {
					continue;
				}
				if let Some(entry) = &self.entries[id.0 as usize]
					&& entry
						.roots
						.iter()
						.any(|s| s.matches_candidate(doc, node, false))
				{
					active.mask.insert(id);
				}
			}
		});
	}
}

/// Per-epoch memoized ancestor scope masks so sibling and subtree checks run
/// in O(1) without re-walking ancestors on every rule match.
#[derive(Debug, Default)]
pub(super) struct ScopeCache {
	epoch:   Option<u64>,
	last:    Option<(NodeId, ActiveScopes)>,
	nodes:   HashMap<NodeId, ActiveScopes>,
	nearest: HashMap<(NodeId, ScopeId), Option<Host>>,
	/// Like `nearest`, for scopes with limits: keyed by `(node, root_id,
	/// limit_id)` so every sheet with the same `@scope (roots) to (limits)`
	/// shares one entry.
	bounded: HashMap<(NodeId, ScopeId, u32), Option<Host>>,
}

impl ScopeCache {
	pub(super) fn clear_all(&mut self) {
		self.epoch = None;
		self.last = None;
		self.nodes.clear();
		self.nearest.clear();
		self.bounded.clear();
	}

	fn sync(&mut self, epoch: u64) {
		if self.epoch != Some(epoch) {
			self.clear_all();
			self.epoch = Some(epoch);
		}
	}

	/// Shares an ancestor's closest scope root, including misses.
	fn nearest(
		&mut self,
		doc: &Document,
		node: NodeId,
		id: ScopeId,
		roots: &[CompiledSelector],
	) -> Option<Host> {
		self.sync(doc.styles.has_epoch);
		let mut path = SmallVec::<[NodeId; 16]>::new();
		let mut current = node;
		let mut root = loop {
			if let Some(&cached) = self.nearest.get(&(current, id)) {
				break cached;
			}
			#[cfg(test)]
			visited();
			let result = if roots.iter().any(|root| root.matches(doc, current)) {
				Some(Host { node: current, hops: 0 })
			} else if let Some(parent) = doc.nodes[current].parent {
				path.push(current);
				current = parent;
				continue;
			} else {
				None
			};
			if !doc.nodes[current].children.is_empty() {
				self.nearest.insert((current, id), result);
			}
			break result;
		};
		for ancestor in path.into_iter().rev() {
			if let Some(root) = &mut root {
				root.hops += 1;
			}
			if !doc.nodes[ancestor].children.is_empty() {
				self.nearest.insert((ancestor, id), root);
			}
		}
		root
	}

	/// Shares an ancestor's closest scope root for a scope whose `limits`
	/// test no `:scope` or `:host` (`CompiledSelector::matches` is then the
	/// same test [`Conditions::resolve`] runs for a candidate): a limit hit
	/// below any root excludes every root above it, so each element's result
	/// is its own matched root, else none.
	fn bounded(
		&mut self,
		doc: &Document,
		node: NodeId,
		id: ScopeId,
		chain: u32,
		roots: &[CompiledSelector],
		limits: &[CompiledSelector],
	) -> Option<Host> {
		self.sync(doc.styles.has_epoch);
		let mut path = SmallVec::<[NodeId; 16]>::new();
		let mut current = node;
		let mut result = loop {
			if let Some(&cached) = self.bounded.get(&(current, id, chain)) {
				break cached;
			}
			#[cfg(test)]
			visited();
			let n = &doc.nodes[current];
			let found = if roots.iter().any(|root| root.matches(doc, current)) {
				Some(Host { node: current, hops: 0 })
			} else if limits.iter().any(|limit| limit.matches(doc, current)) {
				None
			} else if let Some(parent) = n.parent {
				path.push(current);
				current = parent;
				continue;
			} else {
				None
			};
			if !n.children.is_empty() {
				self.bounded.insert((current, id, chain), found);
			}
			break found;
		};
		for ancestor in path.into_iter().rev() {
			if let Some(host) = &mut result {
				host.hops += 1;
			}
			if !doc.nodes[ancestor].children.is_empty() {
				self.bounded.insert((ancestor, id, chain), result);
			}
		}
		result
	}

	pub(super) fn active(
		&mut self,
		registry: &ScopeRegistry,
		doc: &Document,
		node: NodeId,
	) -> ActiveScopes {
		self.sync(doc.styles.has_epoch);
		// Probes outside a walk must see pending mutations. Don't read or
		// publish any ancestor state until the next walk starts.
		let cache = doc.styles.scopes_settled();
		let mut active = ActiveScopes::default();
		let mut chain: SmallVec<[NodeId; 16]> = SmallVec::new();
		let mut cur = doc.nodes[node].parent;
		while let Some(id) = cur {
			if cache {
				if let Some((cached, scopes)) = self.last
					&& cached == id
				{
					active = scopes;
					break;
				}
				if let Some(&scopes) = self.nodes.get(&id) {
					self.last = Some((id, scopes));
					active = scopes;
					break;
				}
			}
			chain.push(id);
			cur = doc.nodes[id].parent;
		}
		for &id in chain.iter().rev() {
			#[cfg(test)]
			visited();
			registry.extend(doc, id, &mut active);
			if cache {
				self.nodes.insert(id, active);
				self.last = Some((id, active));
			}
		}
		#[cfg(test)]
		visited();
		registry.extend(doc, node, &mut active);
		if cache && !doc.nodes[node].children.is_empty() {
			self.nodes.insert(node, active);
			self.last = Some((node, active));
		}
		active
	}
}

/// Ancestor combinators may cross a scope root. In component sheets, however,
/// `:has()` cannot see private children and sibling links stop at the host.
fn needs_context(selector: &Selector, component: bool) -> bool {
	fn compound(c: &Compound, component: bool) -> bool {
		c.pseudo.iter().any(|p| match p {
			PseudoClass::Scope | PseudoClass::Host => true,
			PseudoClass::Has(_) if component => true,
			PseudoClass::Not(list)
			| PseudoClass::Is(list)
			| PseudoClass::Where(list)
			| PseudoClass::Has(list) => list.iter().any(|s| needs_context(s, component)),
			PseudoClass::NthChild(_, Some(of)) | PseudoClass::NthLastChild(_, Some(of)) => {
				of.iter().any(|c| compound(c, component))
			},
			_ => false,
		})
	}
	selector.parts.iter().any(|(link, c)| {
		*link == Combinator::Part || (component && link.is_sibling()) || compound(c, component)
	})
}

#[derive(Debug)]
enum Condition {
	Scope {
		roots:    Rc<[CompiledSelector]>,
		limits:   Box<[CompiledSelector]>,
		id:       Option<ScopeId>,
		/// Interned limit list id when `limits` is non-empty and context-free,
		/// so [`ScopeCache::bounded`] shares resolutions across sheets.
		limit_id: u32,
		/// `limits` name no `:scope` or `:host`, so whether an element lies
		/// below one is the same for every candidate root and the walk cache
		/// can share the nearest root.
		shared:   bool,
	},
	Container(Rc<ContainerQuery>),
}

fn host_boundary(styles: &mut Styles) -> CompiledSelector {
	static HOST: Selector = Selector {
		parts:          css::CssList::Static(&[(Combinator::Descendant, Compound {
			tag:     None,
			id:      None,
			classes: css::CssList::Static(&[]),
			pseudo:  css::CssList::Static(&[]),
			attrs:   css::CssList::Static(&[css::AttrSelector {
				name:             css::CssText::Static("data-component"),
				op:               css::AttrOp::Exists,
				value:            css::CssText::Static(""),
				case_insensitive: false,
			}]),
		})]),
		specificity:    0,
		pseudo_element: None,
	};
	let host = CompiledSelector::new(&HOST);
	record_selector(styles, &host, &[]);
	host
}

/// Both flags are unions over individual compounds and their incoming
/// links, so joining a boundary to a subject adds no further tests. `roots`
/// are those of the rule's `@scope`, if any.
fn record_selector(styles: &mut Styles, selector: &CompiledSelector, roots: &[CompiledSelector]) {
	selector.record_deps(roots, &mut styles.deps);
	styles.uses_position = styles.uses_position || selector.uses_position();
	styles.uses_siblings = styles.uses_siblings || selector.uses_siblings();
}

/// Records a compiled rule's invalidation dependencies and boundary links into
/// `styles`. Shared by initial sheet registration ([`Groups::compile`]) and
/// post-removal rebuild ([`Styles::ensure_deps`]).
pub(super) fn record_rule_deps(
	styles: &mut Styles,
	selectors: &[CompiledSelector],
	conditions: Option<&Rc<Conditions>>,
	host: &mut Option<CompiledSelector>,
	seen_groups: &mut HashSet<usize>,
) {
	if let Some(group) = conditions
		&& seen_groups.insert(Rc::as_ptr(group).addr())
	{
		for condition in &group.chain {
			match condition {
				Condition::Container(_) => styles.uses_containers = true,
				Condition::Scope { roots, limits, .. } => {
					for selector in roots.iter().chain(limits) {
						record_selector(styles, selector, &[]);
					}
				},
			}
		}
	}
	let roots = conditions.map_or_default(|group| group.scope_roots());
	for selector in selectors {
		record_selector(styles, selector, roots);
	}
	// Even a document rule without conditions can cross a host via ::part.
	if conditions.is_some_and(|group| group.component.is_some())
		|| selectors.iter().any(CompiledSelector::uses_part)
	{
		let host = host.get_or_insert_with(|| host_boundary(styles));
		boundary(styles, host, selectors);
	}
	if let Some(group) = conditions {
		for condition in &group.chain {
			if let Condition::Scope { roots, limits, .. } = condition {
				for root in roots.iter().chain(limits) {
					boundary(styles, root, selectors);
				}
			}
		}
	}
}

fn boundary(styles: &mut Styles, root: &CompiledSelector, subjects: &[CompiledSelector]) {
	for subject in subjects {
		root.record_boundary(subject, &mut styles.deps);
	}
}

/// A sheet's rules share the complete condition chain, not just its root
/// mask: limits, nested scope order and container queries all affect matching.
#[derive(Debug)]
pub(super) struct Conditions {
	component: Option<&'static str>,
	chain:     Box<[Condition]>,
	/// Necessary (but not sufficient) ancestor features.
	pub mask:  ScopeMask,
	/// One registry reference per rule using this chain.
	pub ids:   SmallVec<[ScopeId; 2]>,
}

type Group = (css::CssList<css::RuleCondition>, Rc<Conditions>);

/// Temporary interner for one sheet, whose rules all have the same binding.
#[derive(Default)]
pub(super) struct Groups {
	by_hash:  HashMap<u64, SmallVec<[Group; 1]>>,
	host:     Option<CompiledSelector>,
	recorded: HashSet<usize>,
}

impl Groups {
	/// Compile each chain once, then file its dependencies and boundary links
	/// through [`record_rule_deps`].
	pub(super) fn compile(
		&mut self,
		styles: &mut Styles,
		conditions: css::CssList<css::RuleCondition>,
		component: Option<&'static str>,
		source: &[Selector],
	) -> (Box<[CompiledSelector]>, Option<Rc<Conditions>>) {
		let group = self.intern(&mut styles.index.scopes, conditions, component);
		let subjects: Box<[_]> = source.iter().map(CompiledSelector::new).collect();
		record_rule_deps(styles, &subjects, group.as_ref(), &mut self.host, &mut self.recorded);
		(subjects, group)
	}

	fn intern(
		&mut self,
		scopes: &mut ScopeRegistry,
		conditions: css::CssList<css::RuleCondition>,
		component: Option<&'static str>,
	) -> Option<Rc<Conditions>> {
		if component.is_none() && conditions.is_empty() {
			return None;
		}
		// Container bounds contain floats. Bucket by name and check the full
		// queries for equality, just as the container watches do.
		let mut hash = stencil_hash::hasher();
		for condition in &conditions {
			match condition {
				css::RuleCondition::Scope { roots, limits } => (roots, limits).hash(&mut hash),
				css::RuleCondition::Container(query) => query.name.hash(&mut hash),
			}
		}
		let bucket = self.by_hash.entry(hash.finish()).or_default();
		if let Some((_, group)) = bucket.iter().find(|(source, _)| *source == conditions) {
			for &id in &group.ids {
				scopes.retain(id);
			}
			return Some(Rc::clone(group));
		}
		let group = Rc::new(Conditions::compile(scopes, &conditions, component));
		bucket.push((conditions, Rc::clone(&group)));
		Some(group)
	}
}

impl Conditions {
	fn compile(
		scopes: &mut ScopeRegistry,
		conditions: &[css::RuleCondition],
		component: Option<&'static str>,
	) -> Self {
		let mut mask = ScopeMask::EMPTY;
		let mut ids = SmallVec::new();
		if let Some(component) = component {
			let id = scopes.acquire_component(component);
			mask.insert(id);
			ids.push(id);
		}
		let chain = conditions
			.iter()
			.map(|condition| match condition {
				css::RuleCondition::Container(q) => Condition::Container(Rc::new(q.clone())),
				css::RuleCondition::Scope { roots, limits } => {
					let shared = !limits.iter().any(|s| needs_context(s, false));
					let limit_id = if shared && !limits.is_empty() {
						scopes.intern_limits(limits)
					} else {
						0
					};
					let compiled: Rc<[CompiledSelector]> =
						roots.iter().map(CompiledSelector::new).collect();
					let limits = limits.iter().map(CompiledSelector::new).collect();
					// The registry matches roots without a host or enclosing scope.
					// A negative contextual test could otherwise prune a valid rule.
					let id = (!roots.is_empty()
						&& !roots.iter().any(|s| needs_context(s, component.is_some())))
					.then(|| {
						let id = scopes.acquire_roots(roots.as_slice().into(), &compiled);
						mask.insert(id);
						ids.push(id);
						id
					});
					Condition::Scope { roots: compiled, limits, id, limit_id, shared }
				},
			})
			.collect();
		Self { component, chain, mask, ids }
	}

	/// Whether any `@scope` root or limit selector in this chain uses `:has()`.
	pub(super) fn uses_has(&self) -> bool {
		self.chain.iter().any(|condition| match condition {
			Condition::Scope { roots, limits, .. } => {
				roots.iter().chain(limits).any(CompiledSelector::uses_has)
			},
			Condition::Container(_) => false,
		})
	}

	/// An implicit scope inherits its enclosing root. A container query
	/// restricts the match but does not bind `:scope`.
	pub(super) fn scope_roots(&self) -> &[CompiledSelector] {
		self
			.chain
			.iter()
			.rev()
			.find_map(|condition| match condition {
				Condition::Scope { roots, .. } if !roots.is_empty() => Some(roots.as_ref()),
				_ => None,
			})
			.unwrap_or_default()
	}

	/// Whether the subject test needs the resolved scope or host.
	pub(super) fn contextual(&self, selector: &Selector) -> bool {
		needs_context(selector, self.component.is_some())
	}

	/// Evaluate the chain for an isolated probe or a new candidate group.
	fn resolve(
		&self,
		doc: &Document,
		node: NodeId,
		active: &ActiveScopes,
		through_part: bool,
		cache: Option<&RefCell<ScopeCache>>,
	) -> Option<Context> {
		if let Some(cache) = cache
			&& self.component.is_none()
			&& let [Condition::Scope { roots, limits, id: Some(id), limit_id, shared }] =
				self.chain.as_ref()
			&& *shared
		{
			let root = if limits.is_empty() {
				cache.borrow_mut().nearest(doc, node, *id, roots)?
			} else {
				cache
					.borrow_mut()
					.bounded(doc, node, *id, *limit_id, roots, limits)?
			};
			return Some(Context { root: Some(root.node), host: None, hops: root.hops });
		}
		let mut ctx = Context { root: None, host: None, hops: u32::MAX };
		if let Some(component) = self.component {
			let host = active.host(doc, component, through_part)?;
			ctx.host = Some(host.node);
			ctx.root = Some(host.node);
			ctx.hops = host.hops;
		}
		// An explicit outer @scope can test the window or any intervening
		// ancestor, while the component still bounds the subjects it can style.
		// Nested @scopes must stay inside the preceding CSS scope.
		let host_hops = ctx.hops;
		let mut outer = doc.root();
		for condition in &self.chain {
			match condition {
				Condition::Scope { roots, limits, .. } => {
					let (root, hops) = css::scoped_ancestor(
						node,
						outer,
						|n| {
							#[cfg(test)]
							visited();
							doc.nodes[n].parent
						},
						|n| {
							(roots.is_empty() && ctx.root.unwrap_or(outer) == n)
								|| roots
									.iter()
									.any(|s| s.matches_in_scope(doc, n, ctx.root, ctx.host))
						},
						(!limits.is_empty()).then_some(|n, root| {
							limits
								.iter()
								.any(|s| s.matches_in_scope(doc, n, Some(root), ctx.host))
						}),
					)?;
					outer = root;
					ctx.root = Some(root);
					ctx.hops = hops.min(host_hops);
				},
				Condition::Container(q) => {
					let container = doc
						.inclusive_ancestors(doc.nodes[node].parent?)
						.find(|&n| eligible(doc, n, q))?;
					let mut sizes = doc.styles.container_sizes.borrow_mut();
					let watches = &mut sizes.observed.entry(container).or_default().tests;
					let result = if let Some(test) = watches
						.iter()
						.find(|test| Rc::ptr_eq(&test.query, q) || *test.query == **q)
					{
						test.matched
					} else {
						let test = QueryTest::new(doc, container, q);
						let result = test.matched;
						watches.push(test);
						result
					};
					if !result {
						return None;
					}
				},
			}
		}
		Some(ctx)
	}
}

/// Scope and proximity for a matching subject.
#[derive(Clone, Copy)]
pub(super) struct Context {
	/// The innermost scope root, defaulting to the component host.
	pub root: Option<NodeId>,
	/// The component sheet's binding for `:host`.
	pub host: Option<NodeId>,
	/// Distance to the closest applicable root.
	pub hops: u32,
}

/// Positive and negative resolutions for one subject. The rules keep the
/// interned chains alive throughout matching, across all candidate buckets.
#[derive(Default)]
pub(super) struct Contexts<'a> {
	resolved: SmallVec<[(*const Conditions, bool, Option<Context>); 16]>,
	cache:    Option<&'a RefCell<ScopeCache>>,
}

impl<'a> Contexts<'a> {
	/// Reuses ancestor resolutions while matching a style pass, or a probe
	/// with no mutation pending.
	pub(super) fn for_walk(cache: &'a RefCell<ScopeCache>, doc: &Document) -> Self {
		Self { cache: doc.styles.scopes_settled().then_some(cache), ..Self::default() }
	}

	/// Resolve each condition chain once per distinct way of crossing a host.
	pub(super) fn get(
		&mut self,
		doc: &Document,
		node: NodeId,
		active: &ActiveScopes,
		conditions: &Conditions,
		through_part: bool,
	) -> Option<Context> {
		let through_part = conditions.component.is_some() && through_part;
		let key = std::ptr::from_ref(conditions);
		if let Some((_, _, result)) = self
			.resolved
			.iter()
			.find(|&&(group, part, _)| group == key && part == through_part)
		{
			return *result;
		}
		let result = conditions.resolve(doc, node, active, through_part, self.cache);
		self.resolved.push((key, through_part, result));
		result
	}
}

fn inline(axis: SizeAxis, vertical: bool) -> bool {
	match axis {
		SizeAxis::Inline => true,
		SizeAxis::Block => false,
		SizeAxis::Width => !vertical,
		SizeAxis::Height => vertical,
	}
}

/// Whether an element's `display` lets it answer size queries.
///
/// `none` does: nothing below it renders, so its contents keep the answers
/// they last matched under, and [`Document::invalidate_container_sizes`]
/// tests them again once it has a box. Hiding and showing a container
/// re-matches its contents only when an answer changed.
pub(super) fn answers_queries(style: &super::ComputedStyle) -> bool {
	!matches!(style.keyword(P::Display), Some(K::Contents | K::Inline | K::TableRow | K::TableCell))
}

fn eligible(doc: &Document, id: NodeId, q: &ContainerQuery) -> bool {
	let s = &doc.nodes[id].style.computed;
	if !matches!(s.keyword(P::ContainerType), Some(K::Size | K::InlineSize))
		|| !answers_queries(s)
		|| q.name.as_ref().is_some_and(
			|name| !matches!(s.get(P::ContainerName), Value::Idents(names) if names.contains(name)),
		) {
		return false;
	}
	s.is(P::ContainerType, K::Size)
		|| q
			.bounds
			.iter()
			.all(|&(axis, ..)| inline(axis, super::text_writing_mode(s).is_vertical()))
}

/// Cache substituted bounds once per container. Geometry changes need only
/// compare numbers, even while dragging across a variable-sized breakpoint.
#[derive(Debug)]
struct QueryTest {
	query:   Rc<ContainerQuery>,
	matched: bool,
	reads:   u64,
	/// Only deferred bounds, in comparison order. `None` never matches.
	lengths: SmallVec<[Option<f32>; 1]>,
}

impl QueryTest {
	fn new(doc: &Document, id: NodeId, query: &Rc<ContainerQuery>) -> Self {
		let mut test =
			Self { query: Rc::clone(query), matched: false, reads: 0, lengths: SmallVec::new() };
		test.resolve(&doc.nodes[id].style.computed);
		test.update(doc, id);
		test
	}

	fn resolve(&mut self, style: &super::ComputedStyle) {
		self.lengths.clear();
		let reads = std::cell::Cell::new(0);
		let lookup = |name: &str| {
			reads.set(reads.get() | super::vars::bit(name));
			style.var(name)
		};
		for (_, _, bound) in &self.query.bounds {
			if matches!(bound, css::SizeThreshold::Deferred(_)) {
				self.lengths.push(bound.resolve(&lookup, style.scheme()));
			}
		}
		self.reads = reads.get();
	}

	fn update(&mut self, doc: &Document, id: NodeId) -> bool {
		let matched = self.evaluate(doc, id);
		std::mem::replace(&mut self.matched, matched) != matched
	}

	fn evaluate(&self, doc: &Document, id: NodeId) -> bool {
		if !doc.layout_ready(id) {
			return false;
		}
		let size = doc.content_size(id);
		let style = &doc.nodes[id].style.computed;
		let vertical = super::text_writing_mode(style).is_vertical();
		let mut lengths = self.lengths.iter();
		self.query.bounds.iter().all(|(axis, comparison, bound)| {
			let limit = match bound {
				css::SizeThreshold::Px(px) => *px,
				css::SizeThreshold::Deferred(_) => match lengths.next() {
					Some(Some(px)) => *px,
					_ => return false,
				},
			};
			let value = if inline(*axis, vertical) != vertical {
				size.w
			} else {
				size.h
			};
			comparison.matches(value, limit * style.zoom())
		})
	}
}

/// Answer changes a container gets each time a flush settles. Even, so one
/// whose size follows its own answer ends on the answer it began with
/// instead of alternating between frames.
const MAX_FLIPS: u32 = 4;

/// How often each container's answers changed while a flush settles them
/// ([`Document::invalidate_container_sizes`]).
///
/// `inline-size` containment leaves the block size to the content, and the
/// inline size can follow it: a taller item takes a new line of a wrapping
/// column and narrows both. Such a query has no answer that agrees with its
/// layout, so its changes are counted and it is held at [`MAX_FLIPS`].
#[derive(Default)]
pub(crate) struct QueryFlips(HashMap<NodeId, u32>);

/// Only containers observed by matching rule candidates, and only the
/// breakpoints those candidates tested. An ordinary layout needs no scan.
#[derive(Debug, Default)]
pub(super) struct Containers {
	observed: HashMap<NodeId, Watch>,
	changed:  Vec<NodeId>,
}
#[derive(Debug, Default)]
struct Watch {
	tests:  Vec<QueryTest>,
	queued: bool,
}

impl Containers {
	pub(super) fn clear(&mut self) {
		self.observed.clear();
		self.changed.clear();
	}

	pub(super) fn forget(&mut self, id: NodeId) {
		self.observed.remove(&id);
	}
}

impl Document {
	/// A variable-only change need not run layout. Refresh the observed
	/// bounds before the cascade descends, including previously missing vars.
	/// Without a box there is no size to hold them against: the layout that
	/// gives it one tests them.
	pub(super) fn container_variables_changed(
		&self,
		id: NodeId,
		vars: super::VarMask,
		scheme_changed: bool,
	) -> bool {
		let mut sizes = self.styles.container_sizes.borrow_mut();
		let Some(watch) = sizes.observed.get_mut(&id) else {
			return false;
		};
		let boxed = self.nodes[id].layout.has_box;
		let mut flipped = false;
		for test in &mut watch.tests {
			if vars.overlaps(test.reads) || (scheme_changed && !test.lengths.is_empty()) {
				test.resolve(&self.nodes[id].style.computed);
				flipped |= boxed && test.update(self, id);
			}
		}
		flipped
	}

	/// Published geometry or eligibility may have changed. No tree traversal
	/// and no allocation for unobserved elements.
	pub(crate) fn container_geometry_changed(&mut self, id: NodeId) {
		let containers = self.styles.container_sizes.get_mut();
		if !containers.observed.is_empty()
			&& let Some(watch) = containers.observed.get_mut(&id)
			&& !watch.queued
		{
			watch.queued = true;
			containers.changed.push(id);
		}
	}

	/// After layout, schedule a descendant re-match for observed breakpoints
	/// whose truth changed. The query never observes the subject's own size.
	/// A container that lost its box keeps its answers ([`answers_queries`]);
	/// getting one again reports its geometry as changed. One at its limit in
	/// `flips` keeps them too, so repeated calls with the same `flips` end.
	pub(crate) fn invalidate_container_sizes(&mut self, flips: &mut QueryFlips) -> bool {
		let queue = &mut self.styles.container_sizes.get_mut().changed;
		if queue.is_empty() {
			return false;
		}
		let mut changed = std::mem::take(queue);
		let mut dirty = false;
		while let Some(id) = changed.pop() {
			let answers = self.nodes[id].layout.has_box
				&& flips.0.get(&id).is_none_or(|&count| count < MAX_FLIPS);
			let mut flipped = false;
			{
				let mut sizes = self.styles.container_sizes.borrow_mut();
				let Some(watch) = sizes.observed.get_mut(&id) else {
					continue;
				};
				watch.queued = false;
				watch.tests.retain_mut(|test| {
					if !eligible(self, id, &test.query) {
						return false;
					}
					flipped |= answers && test.update(self, id);
					true
				});
				if watch.tests.is_empty() {
					sizes.observed.remove(&id);
				}
			}
			if flipped {
				*flips.0.entry(id).or_default() += 1;
				self.nodes[id].style.cache.rematch_below = true;
				self.mark_own_style(id);
				dirty = true;
			}
		}
		self.styles.container_sizes.get_mut().changed = changed;
		dirty
	}
}
