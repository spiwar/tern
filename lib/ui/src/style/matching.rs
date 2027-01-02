//! Compiled selectors, right-to-left matching against the document tree, and
//! the ancestor bloom filter used while restyling.

use std::{
	cell::RefCell,
	fmt::{self, Write},
	hash::{BuildHasher, Hash, Hasher},
	iter,
	rc::Rc,
};

use hashbrown::{HashTable, hash_table::Entry};
use smallvec::SmallVec;
use stencil_hash::{FixedState, HashMap, HashSet};

use super::elements::{Carriers, ElementIndex};
use crate::{
	Atom, AttrValue, Document, ElementState, Node, NodeId, Nodes, Tag,
	css::{
		self, AttrSelector, Combinator, Compound, Nth, PseudoClass, PseudoElement, RelativeSearch,
		Selector, SelectorArgument, SelectorCompound, SelectorMatcher, SelectorPseudo, SelectorScope,
		SelectorTree,
	},
};

/// A selector with interned names, ready for matching.
#[derive(Debug)]
pub(super) struct CompiledSelector {
	/// Compounds left to right with the combinator linking each to the
	/// previous one.
	parts:              Box<[(Combinator, CompiledCompound)]>,
	/// Pseudo-element the rule styles (`None` for the element itself).
	pub pseudo_element: Option<PseudoElement>,
	/// Packed specificity.
	pub specificity:    u32,
}

/// Bloom hashes of the features a selector's ancestor compounds require:
/// each clause needs at least one feature present. All but the last hash of
/// a disjunctive clause carry [`MORE_HASHES`]; most clauses are one hash.
#[derive(Clone, Debug, Default)]
pub(super) struct AncestorFilter(SmallVec<[u32; 4]>);

/// A clause continues with the next hash. `Bloom` uses only the low 24 bits.
const MORE_HASHES: u32 = 1 << 31;

impl AncestorFilter {
	/// The required features of the compounds of `parts` that are ancestors
	/// of the last one's element: those linked to the next compound by a
	/// child or descendant step. A compound before a `+` or `~` is a
	/// sibling, of the last one's element or of one of its ancestors, and
	/// siblings share their ancestors: it is skipped, what stands before it
	/// counts.
	fn of(parts: &[(Combinator, CompiledCompound)], values: &mut BloomValues) -> Self {
		let mut hashes = SmallVec::new();
		for i in (0..parts.len().saturating_sub(1)).rev() {
			if !parts[i + 1].0.is_sibling() {
				parts[i].1.required_hashes(&mut hashes, values);
			}
		}
		Self(hashes)
	}

	/// Whether every clause has a possible witness in `bloom`, which must
	/// hold every ancestor of the element tested.
	pub(super) fn admits(&self, bloom: &Bloom) -> bool {
		let mut witnessed = false;
		for &hash in &self.0 {
			witnessed = witnessed || bloom.may_contain(hash);
			if hash & MORE_HASHES == 0 {
				if !witnessed {
					return false;
				}
				witnessed = false;
			}
		}
		true
	}
}

/// A compound with interned names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CompiledCompound {
	/// Required tag.
	tag:     Option<Tag>,
	/// The type selector names a tag the document cannot contain.
	never:   bool,
	/// Required `id` attribute value.
	id:      Option<css::CssText>,
	/// Required classes.
	classes: SmallVec<[Atom; 2]>,
	/// Attribute selectors with interned names.
	attrs:   SmallVec<[(Atom, AttrSelector); 1]>,
	/// Precomputed state flags required on the element itself.
	state:   ElementState,
	/// Pseudo-classes.
	pseudo:  SmallVec<[CompiledPseudo; 1]>,
}

/// A compiled pseudo-class.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum CompiledPseudo {
	Scope,
	Host,
	/// `:hover`, `:active`, `:focus`, `:focus-visible`, `:focus-within`.
	State(ElementState),
	/// `:first-child`.
	FirstChild,
	/// `:last-child`.
	LastChild,
	/// `:only-child`.
	OnlyChild,
	/// `:nth-child()` / `:nth-last-child()` (`last`), optionally counting only
	/// siblings matching `of`.
	NthChild {
		/// Selected positions.
		nth:  Nth,
		/// Count from the last sibling.
		last: bool,
		/// `of S` filter.
		of:   Option<Box<[CompiledCompound]>>,
	},
	/// `:nth-of-type()` / `:nth-last-of-type()` (`last`).
	NthOfType {
		/// Selected positions.
		nth:  Nth,
		/// Count from the last sibling.
		last: bool,
	},
	/// `:root`.
	Root,
	/// `:empty`.
	Empty,
	/// `:not(...)`.
	Not(Box<[Alternative]>),
	/// `:is(...)`: any of the listed selectors.
	Is(Box<[Alternative]>),
	/// `:has(...)`: any of the listed relative selectors.
	Has(Box<[Relative]>),
}

/// One selector of an `:is()` / `:not()` list, compounds left to right as in
/// [`CompiledSelector`]: the last ([`Self::own`]) is tested on the element
/// itself, the others (its context) on its ancestors and previous siblings.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Alternative(Box<[(Combinator, CompiledCompound)]>);

impl Alternative {
	/// Compiles one argument selector (never empty: the parser rejects an
	/// empty argument).
	fn new(selector: &Selector) -> Self {
		Self(
			selector
				.parts
				.iter()
				.map(|(combinator, compound)| (*combinator, CompiledCompound::new(compound)))
				.collect(),
		)
	}

	/// The compound the element itself must match.
	fn own(&self) -> &CompiledCompound {
		&self.0[self.0.len() - 1].1
	}

	/// Whether no element can ever match it.
	fn never(&self) -> bool {
		self.0.iter().any(|(_, c)| c.never)
	}

	/// Every compound, its own included.
	fn compounds(&self) -> impl Iterator<Item = &CompiledCompound> {
		self.0.iter().map(|(_, c)| c)
	}

	/// Records what a change elsewhere in the tree can do through the
	/// context compounds (`:is(.on .x)`, `:not(.a + *)`), as
	/// [`CompiledSelector::record_deps`] does for a selector's own compounds,
	/// the host element (the one testing the `:is()`) standing for the last
	/// compound. A context compound is an ancestor or a previous sibling of
	/// the host, so of the outer selector's subject too: with `subject` (the
	/// host is that subject) a feature it tests re-matches the elements
	/// matching the rest of the alternative below it, else its whole subtree.
	fn record_context(&self, subject: bool, deps: &mut AncestorDeps) {
		let parts = &self.0;
		let last = parts.len() - 1;
		for (j, (_, compound)) in parts[..last].iter().enumerate() {
			if !compound.pseudo.is_empty() {
				compound.record_contexts(false, deps);
				let impact = HasImpact::of(compound, &parts[j + 1..], subject);
				compound.record_has(&Relaxed::default(), None, &impact, deps);
			}
			if parts[j + 1].0.is_sibling() {
				compound.record_sibling(deps);
			} else {
				let below = if subject {
					deps.intern(&parts[j + 1..], &ScopeTests::default())
				} else {
					None
				};
				let below = below.as_ref().map(|s| (s, s.len()));
				compound.record_descendants(&Relaxed::default(), below, deps, true);
			}
		}
		// Context compounds testing a place among siblings are the host's
		// ancestors: a sibling change re-matches below them.
		let mut ancestor = true;
		for j in (0..last).rev() {
			if parts[j + 1].0.is_sibling() {
				ancestor = false;
			}
			if ancestor {
				deps.record_placed(&parts[..=j], true);
			}
		}
		for j in 1..=last {
			if !parts[j].0.is_sibling() {
				continue;
			}
			let own = j == last && subject;
			if follows_any(&parts[..=j]) {
				deps.record_following(&parts[..=j], !own);
			} else {
				deps.record_adjacent(&parts[..=j], !own);
			}
		}
	}
}

/// Whether the run of sibling steps ending at the last compound of selector
/// prefix `parts` holds a `~`: any sibling before its element may decide
/// its match, not only the ones a fixed number of `+` steps away.
fn follows_any(parts: &[(Combinator, CompiledCompound)]) -> bool {
	parts
		.iter()
		.rev()
		.take_while(|(link, _)| link.is_sibling())
		.any(|(link, _)| *link == Combinator::SubsequentSibling)
}

/// One argument of a `:has()`, compounds left to right as in
/// [`CompiledSelector`] but with the first one's combinator linking it to the
/// anchor (the element testing the `:has()`): the last is tested on the
/// elements below the anchor, or in the subtree of a later sibling of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Relative {
	/// Compounds left to right.
	parts:           Rc<[(Combinator, CompiledCompound)]>,
	/// The hash of `parts`, under which [`HasMemo`] files its answers.
	hash:            u64,
	/// A compound tests `:scope` or `:host`.
	contextual:      bool,
	/// The sibling steps (`+`, `~`) it starts with: the elements tested are
	/// in the subtree of the anchor's element sibling that many after it (0:
	/// below the anchor).
	span:            usize,
	/// One of those steps is a `~`: every sibling from that one on is tested.
	far:             bool,
	/// How many levels below the anchor (or that sibling) the elements tested
	/// stand: its `>` steps. `None` for any: a descendant step, or an
	/// `:is()` / `:not()` alternative with a context, which may stand anywhere.
	depth:           Option<usize>,
	/// Precomputed: whether any compound can never match.
	never:           bool,
	/// Positive class bits required on the subject (last) compound: any
	/// subtree whose [`NodeStyle::subtree_classes`] lacks them is skipped.
	subject_classes: u64,
	/// Positive class bits the leading sibling steps (`parts[..span]`)
	/// require.
	run_classes:     u64,
	/// Positive class bits required below the anchor, or below the sibling
	/// those steps end at (`parts[span..]`).
	below_classes:   u64,
	/// Leading `>` child steps (when `span == 0`) followed by a non-sibling
	/// step: we narrow through children matching each prefix compound locally
	/// before searching below.
	lead_children:   usize,
}

impl Relative {
	/// Compiles one `:has()` argument (never empty: the parser rejects an
	/// empty argument).
	fn new(selector: &Selector) -> Self {
		let parts: Rc<[(Combinator, CompiledCompound)]> = selector
			.parts
			.iter()
			.map(|(combinator, compound)| (*combinator, CompiledCompound::new(compound)))
			.collect();
		let RelativeSearch { span, far, depth } =
			RelativeSearch::new(&parts, CompiledCompound::nests_ancestor_contexts);
		let never = parts.iter().any(|(_, c)| c.never);
		let compound_bits = |c: &CompiledCompound| {
			c.classes
				.iter()
				.fold(0u64, |bits, class| bits | class.bit())
		};
		let subject_classes = parts.last().map_or(0, |(_, c)| compound_bits(c));
		let bits_of = |parts: &[(Combinator, CompiledCompound)]| {
			parts
				.iter()
				.fold(0u64, |bits, (_, c)| bits | compound_bits(c))
		};
		let run_classes = bits_of(&parts[..span]);
		let below_classes = bits_of(&parts[span..]);
		let mut lead_children = 0;
		if span == 0 {
			while lead_children + 1 < parts.len()
				&& parts[lead_children].0 == Combinator::Child
				&& !parts[lead_children + 1].0.is_sibling()
			{
				lead_children += 1;
			}
		}
		Self {
			hash: FixedState::default().hash_one(&parts),
			contextual: parts.iter().any(|(_, c)| c.has_context_pseudo()),
			parts,
			span,
			far,
			depth,
			never,
			subject_classes,
			run_classes,
			below_classes,
			lead_children,
		}
	}

	/// Every compound.
	fn compounds(&self) -> impl Iterator<Item = &CompiledCompound> {
		self.parts.iter().map(|(_, c)| c)
	}

	/// Whether no element can ever match it.
	const fn never(&self) -> bool {
		self.never
	}

	/// Whether an anchor that matches makes every element around it match, so
	/// that one that does not settles every anchor below it: the argument
	/// starts with a descendant step, and what stands below an element stands
	/// below all its ancestors.
	fn spreads(&self) -> bool {
		self.parts[0].0 == Combinator::Descendant
	}

	/// Evaluates this `:has()` argument against `anchor`. A restyle walk
	/// searches once for each anchor ([`HasMemo`]).
	fn matches_anchor(&self, cx: MatchCx<'_>, anchor: NodeId) -> bool {
		if self.never || self.parts.is_empty() {
			return false;
		}
		let (run, below) = self.parts.split_at(self.span);
		let may_match = if run.is_empty() {
			cx.may_hold(anchor, self.below_classes)
		} else {
			cx.parent(anchor)
				.is_some_and(|p| cx.may_hold(p, self.run_classes | self.below_classes))
		};
		if !may_match {
			return false;
		}
		if run.is_empty() {
			return match cx.doc.styles.has_memo() {
				Some(memo) => HasMemo::answer(memo, self, cx, anchor),
				None => self.find_below(cx, anchor, None).is_some(),
			};
		}
		let search = || {
			SelectorMatcher(cx).any_sibling_end(run, anchor, |top| {
				below.is_empty() || self.find_below(cx, top, None).is_some()
			})
		};
		// `+` steps alone read no more than a lookup does.
		match cx.doc.styles.has_memo() {
			Some(memo) if self.far || !below.is_empty() => {
				HasMemo::answer_beside(memo, self, cx, anchor, search)
			},
			_ => search(),
		}
	}

	/// Whether element `e`, below `top`, matches what follows the leading
	/// sibling steps.
	fn matches_below(&self, cx: MatchCx<'_>, e: NodeId, top: NodeId) -> bool {
		SelectorMatcher(cx).matches(&self.parts[self.span..], e, SelectorScope::Below(top), false)
	}

	/// The first element below `top` matching what follows the leading
	/// sibling steps, pruning subtrees whose [`NodeStyle::subtree_classes`]
	/// cannot satisfy the required positive classes and narrowing leading `>`
	/// child prefixes. Nothing below `skip` matches.
	fn find_below(&self, cx: MatchCx<'_>, top: NodeId, skip: Option<NodeId>) -> Option<NodeId> {
		if !cx.may_hold(top, self.below_classes) {
			return None;
		}
		let search = HasSearch {
			classes: self.subject_classes,
			skip,
			test: |e| self.matches_below(cx, e, top),
		};
		if self.lead_children > 0 {
			return self.walk_lead(cx, top, 0, &search);
		}
		search.subtree(cx, top, false, self.depth, 16)
	}

	fn walk_lead(
		&self,
		cx: MatchCx<'_>,
		parent: NodeId,
		step: usize,
		search: &HasSearch<impl Fn(NodeId) -> bool>,
	) -> Option<NodeId> {
		let compound = &self.parts[step].1;
		let next = step + 1;
		cx.children(parent).find_map(|child| {
			if !cx.may_hold(child, self.subject_classes) || !compound.matches_local(&cx, child) {
				return None;
			}
			if next < self.lead_children {
				return self.walk_lead(cx, child, next, search);
			}
			let rem = self.depth.map(|d| d.saturating_sub(self.lead_children));
			search.subtree(cx, child, false, rem, 16)
		})
	}

	/// The compounds, relaxed, when only an element matching one of them
	/// can flip the `:has()` by coming, going or changing below the anchor;
	/// `None` when any element may.
	///
	/// That holds for an argument of child and descendant steps whose
	/// compounds test only their own element ([`CompiledCompound::plain`]):
	/// it matches through a chain of elements below the anchor, one per
	/// compound, so a change makes or breaks a chain only at an element
	/// that is in one before or after, and such an element matches its
	/// compound, hence the relaxed one, then. A position among siblings is
	/// decided by elements in no chain. So are the `+` and `~` steps an
	/// argument may start with, but only by siblings coming and going after
	/// the anchor, which [`AncestorDeps::has_anchors`] always heeds; a
	/// sibling step further on has no such bound.
	fn heeded(&self) -> Option<Box<[CompiledCompound]>> {
		let plain = self
			.parts
			.iter()
			.enumerate()
			.all(|(i, (link, c))| (i < self.span || !link.is_sibling()) && c.plain());
		if !plain {
			return None;
		}
		let relaxed: Box<[CompiledCompound]> =
			self.compounds().map(|c| c.clone().relaxed()).collect();
		relaxed
			.iter()
			.all(CompiledCompound::named)
			.then_some(relaxed)
	}
}

/// What the `:has()` arguments tested since a restyle walk began matched, so
/// that every rule, invalidation entry and row testing one on the same anchor
/// shares a search of what is below it. The walk changes nothing a selector
/// sees; outside one, and in an extension hook, nothing is kept
/// ([`super::Styles::has_memo`]).
#[derive(Debug, Default)]
pub(super) struct HasMemo {
	args:    HashTable<MemoArg>,
	/// Whether an anchor matches the argument with that [`MemoArg::id`].
	answers: HashMap<(u32, NodeId), bool>,
}

/// An argument in [`HasMemo`], with the context it was tested in.
#[derive(Debug)]
struct MemoArg {
	parts:  Rc<[(Combinator, CompiledCompound)]>,
	/// The hash it is filed under.
	hash:   u64,
	/// The scope root, when a compound tests it.
	scope:  Option<NodeId>,
	/// The component host, which decides what a search may enter.
	host:   Option<NodeId>,
	id:     u32,
	/// The element the last search that matched found.
	found:  Option<NodeId>,
	/// The anchor last searched without a match.
	missed: Option<NodeId>,
}

impl HasMemo {
	/// Forgets every answer: a walk begins, or the tree changed inside one.
	pub(super) fn clear(&mut self) {
		self.args.clear();
		self.answers.clear();
	}

	/// The entry of `rel` as `cx` tests it.
	fn arg(&mut self, rel: &Relative, cx: MatchCx<'_>) -> &mut MemoArg {
		let scope = cx.scope.filter(|_| rel.contextual);
		let hash = FixedState::default().hash_one((rel.hash, scope, cx.host));
		let id = u32::try_from(self.args.len()).expect("fewer arguments than sheets can hold");
		let same = |arg: &MemoArg| {
			arg.scope == scope
				&& arg.host == cx.host
				&& (Rc::ptr_eq(&arg.parts, &rel.parts) || arg.parts == rel.parts)
		};
		self
			.args
			.entry(hash, same, |arg| arg.hash)
			.or_insert_with(|| MemoArg {
				parts: Rc::clone(&rel.parts),
				hash,
				scope,
				host: cx.host,
				id,
				found: None,
				missed: None,
			})
			.into_mut()
	}

	/// Whether `rel`, which starts with no sibling step, matches at `anchor`.
	///
	/// Nested anchors share their searches too when `rel`
	/// [spreads](Relative::spreads): an anchor below one that matched nothing
	/// matches nothing, and one around the element last found most often
	/// matches through it. Matching a descendant tests the anchors around it
	/// from the inside out: a search passes over what is below the last one
	/// that matched nothing when that holds under any anchor, as it does for
	/// a single compound (`.a .x` may find its `.a` between the two).
	fn answer(memo: &RefCell<Self>, rel: &Relative, cx: MatchCx<'_>, anchor: NodeId) -> bool {
		// No borrow is held while matching: an argument may hold a `:has()`.
		let (id, found, missed) = {
			let mut memo = memo.borrow_mut();
			let &mut MemoArg { id, found, missed, .. } = memo.arg(rel, cx);
			if let Some(&answer) = memo.answers.get(&(id, anchor)) {
				return answer;
			}
			if rel.spreads() {
				let around = cx
					.reached_from(anchor)
					.find_map(|a| memo.answers.get(&(id, a)).copied());
				if around == Some(false) {
					memo.answers.insert((id, anchor), false);
					return false;
				}
			}
			(
				id,
				found.filter(|_| rel.spreads()),
				missed.filter(|_| rel.spreads() && rel.parts.len() == 1),
			)
		};
		let found = found
			.filter(|&e| cx.reached_from(e).any(|a| a == anchor) && rel.matches_below(cx, e, anchor))
			.or_else(|| rel.find_below(cx, anchor, missed));
		let mut memo = memo.borrow_mut();
		let arg = memo.arg(rel, cx);
		if found.is_some() {
			arg.found = found;
		} else {
			arg.missed = Some(anchor);
		}
		memo.answers.insert((id, anchor), found.is_some());
		found.is_some()
	}

	/// Whether `rel`, which starts with sibling steps, matches at `anchor`,
	/// as `search` finds.
	fn answer_beside(
		memo: &RefCell<Self>,
		rel: &Relative,
		cx: MatchCx<'_>,
		anchor: NodeId,
		search: impl FnOnce() -> bool,
	) -> bool {
		let id = {
			let mut memo = memo.borrow_mut();
			let id = memo.arg(rel, cx).id;
			if let Some(&answer) = memo.answers.get(&(id, anchor)) {
				return answer;
			}
			id
		};
		let answer = search();
		memo.borrow_mut().answers.insert((id, anchor), answer);
		answer
	}
}

impl SelectorArgument<CompiledCompound> for Alternative {
	fn parts(&self) -> &[(Combinator, CompiledCompound)] {
		&self.0
	}
}

impl SelectorArgument<CompiledCompound> for Relative {
	fn parts(&self) -> &[(Combinator, CompiledCompound)] {
		&self.parts
	}

	fn relative_search(&self) -> RelativeSearch {
		RelativeSearch { span: self.span, far: self.far, depth: self.depth }
	}
}

/// A feature an element matching a compound has, which the rule index files
/// its selector by.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) enum BucketKey {
	/// `:root`, with nothing more selective.
	Root,
	/// `#id`.
	Id(Box<str>),
	/// `[attr=value]` (case-sensitive).
	Value(Atom, Box<str>),
	/// `.class`.
	Class(Atom),
	/// Type selector.
	Tag(Tag),
	/// `[attr]` and the other attribute operators.
	Attr(Atom),
}

impl BucketKey {
	/// Whether `node` could have supplied this bucket in the rule index.
	fn matches(&self, doc: &Document, node: NodeId) -> bool {
		let n = &doc.nodes[node];
		match self {
			Self::Root => node == doc.root(),
			Self::Id(want) => with_attribute_text(n.attr(Atom::ID), |v| v == Some(want.as_ref())),
			Self::Value(name, want) => {
				with_attribute_text(n.attr(*name), |v| v == Some(want.as_ref()))
			},
			Self::Class(c) => n.has_class(*c),
			Self::Tag(t) => n.tag() == Some(*t),
			Self::Attr(a) => n.attr(*a).is_some_and(|v| *v != AttrValue::Bool(false)),
		}
	}
}

/// Where the rule index files a selector ([`CompiledSelector::filing`]).
pub(super) enum Filing {
	/// Under each key of its subject compound.
	Subject(SmallVec<[BucketKey; 2]>),
	/// A universal subject linked by `>` (`.row > *`): under each key of its
	/// parent compound, tested on that element's children.
	Parent(SmallVec<[BucketKey; 2]>),
	/// Tested on every element.
	Universal,
}

/// The state flags selectors test, in the order of
/// [`AncestorDeps::descendant_states`] and [`AncestorDeps::state_compounds`].
pub(super) const STATES: [ElementState; 8] = [
	ElementState::HOVER,
	ElementState::ACTIVE,
	ElementState::FOCUS,
	ElementState::FOCUS_VISIBLE,
	ElementState::FOCUS_WITHIN,
	ElementState::BACKDROP_DARK,
	ElementState::BACKDROP_LIGHT,
	ElementState::BACKDROP_BUSY,
];

/// The index of `state` in [`STATES`].
fn state_index(state: ElementState) -> Option<usize> {
	STATES.iter().position(|&s| s == state)
}

/// What a compound requires of an element apart from pseudo-classes and
/// attribute values: a superset of the elements it matches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Relaxed {
	/// Required tag.
	tag:     Option<Tag>,
	/// Required classes.
	classes: SmallVec<[Atom; 2]>,
	/// Attributes that must be present (`id` for an id selector), whatever
	/// their value: `[data-role=…]:hover` only concerns elements with a
	/// `data-role`.
	attrs:   SmallVec<[Atom; 1]>,
}

/// What an element `:scope` matches passes, by the roots of the rule's
/// `@scope`. The default, for a rule outside one, knows nothing of it.
#[derive(Debug, Default)]
struct ScopeTests {
	/// What it requires when there is one root selector.
	filter: Relaxed,
	/// The `:is()` of the root selectors' own compounds, relaxed.
	root:   Option<CompiledPseudo>,
}

impl ScopeTests {
	/// The tests of a `:scope` that is one of `roots`.
	fn new(roots: &[CompiledSelector]) -> Self {
		if roots.is_empty() {
			return Self::default();
		}
		let own: SmallVec<[&CompiledCompound; 2]> = roots
			.iter()
			.filter(|root| !root.never_matches())
			.filter_map(|root| root.parts.last().map(|(_, own)| own))
			.collect();
		let filter = if let [root] = own[..] {
			Relaxed::default().with(root)
		} else {
			Relaxed::default()
		};
		let root = own
			.into_iter()
			.map(|own| Alternative(Box::new([(Combinator::Descendant, own.clone().relaxed())])))
			.collect();
		Self { filter, root: Some(CompiledPseudo::Is(root)) }
	}
}

/// A relaxed selector prefix ([`relaxed_prefix`]) with the ancestor features
/// it requires.
#[derive(Debug)]
struct Prefix {
	/// Compounds left to right, as [`CompiledSelector`]'s.
	parts:  Box<[(Combinator, CompiledCompound)]>,
	/// Quick reject on the walk's ancestor bloom.
	filter: AncestorFilter,
}

impl Prefix {
	/// The relaxed `parts`.
	fn new(parts: &[(Combinator, CompiledCompound)], values: &mut BloomValues) -> Self {
		let parts = relaxed_prefix(parts);
		let filter = AncestorFilter::of(&parts, values);
		Self { parts, filter }
	}

	/// Whether element `node`, whose ancestors `bloom` holds, matches.
	fn matches(&self, cx: &MatchCx<'_>, node: NodeId, bloom: &Bloom) -> bool {
		self.filter.admits(bloom)
			&& SelectorMatcher(*cx).matches(&self.parts, node, SelectorScope::Document, false)
	}
}

/// How an element's place among its element siblings changed, by the
/// selectors that test it; also what a compound tests of that place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Placement {
	/// It became or stopped being the first or last one (`:first-child`,
	/// `:last-child`, `:only-child`).
	pub edge:   bool,
	/// The siblings up to it changed: its index from the start may have
	/// (`:nth-child()`, `:nth-of-type()`).
	pub before: bool,
	/// The siblings from it on changed: its index from the end may have
	/// (`:nth-last-child()`, `:nth-last-of-type()`).
	pub after:  bool,
}

impl Placement {
	/// Whether anything changed (or is tested).
	pub(super) const fn any(self) -> bool {
		self.edge || self.before || self.after
	}

	/// Whether a change of `self` concerns a compound testing `tests`.
	const fn concerns(self, tests: Self) -> bool {
		(self.edge && tests.edge) || (self.before && tests.before) || (self.after && tests.after)
	}

	/// Both.
	const fn with(self, other: Self) -> Self {
		Self {
			edge:   self.edge || other.edge,
			before: self.before || other.before,
			after:  self.after || other.after,
		}
	}
}

/// A relaxed selector prefix ending with a compound whose match depends on
/// its element's siblings ([`AncestorDeps::sibling_change`]).
#[derive(Debug)]
struct SiblingPrefix {
	/// The prefix, relaxed ([`relaxed_prefix`]) so it matches a superset of
	/// the elements the prefix can match whatever the siblings.
	prefix:   Prefix,
	/// What its last compound tests of its element's place.
	tests:    Placement,
	/// Its last compound follows a `+` step: the previous sibling decides.
	adjacent: bool,
	/// Its last compound is an ancestor's, not the subject's: the subtree
	/// of an element it matches re-matches.
	ancestor: bool,
}

/// Sibling prefixes filed by a feature of the elements their last compound
/// matches, so an element whose siblings changed tests the few it may
/// match instead of all of them.
#[derive(Debug, Default)]
struct PrefixIndex {
	/// By the last compound's first class.
	by_class:       HashMap<Atom, Vec<SiblingPrefix>>,
	/// By its tag, when it names no class.
	by_tag:         HashMap<Tag, Vec<SiblingPrefix>>,
	/// By its id or first required attribute when it names no class or tag.
	by_attr:        HashMap<Atom, Vec<SiblingPrefix>>,
	/// By a direct parent's required class (`.log > *`).
	by_parent:      HashMap<Atom, Vec<SiblingPrefix>>,
	/// By a direct parent's required attribute (`[role=log] > *`).
	by_parent_attr: HashMap<Atom, Vec<SiblingPrefix>>,
	/// Everything else.
	rest:           Vec<SiblingPrefix>,
}

impl PrefixIndex {
	/// Files `entry` where the elements it may match look for it.
	fn file(&mut self, entry: SiblingPrefix) {
		let parts = &entry.prefix.parts;
		let last = parts.len() - 1;
		let own = &parts[last].1;
		let list = if let Some(&class) = own.classes.first() {
			self.by_class.entry(class).or_default()
		} else if let Some(tag) = own.tag {
			self.by_tag.entry(tag).or_default()
		} else if let Some(name) = Self::attr_key(own) {
			self.by_attr.entry(name).or_default()
		} else if last > 0 && parts[last].0 == Combinator::Child {
			let parent = &parts[last - 1].1;
			if let Some(&class) = parent.classes.first() {
				self.by_parent.entry(class).or_default()
			} else if let Some(name) = Self::attr_key(parent) {
				self.by_parent_attr.entry(name).or_default()
			} else {
				&mut self.rest
			}
		} else {
			&mut self.rest
		};
		list.push(entry);
	}

	/// An attribute that is present whenever `compound` matches.
	fn attr_key(compound: &CompiledCompound) -> Option<Atom> {
		if compound.id.is_some() {
			Some(Atom::ID)
		} else {
			compound.attrs.first().map(|(name, _)| *name)
		}
	}

	/// Calls `consider` with every list element `n` may match an entry of.
	fn each(&self, nodes: &Nodes, n: &Node, mut consider: impl FnMut(&[SiblingPrefix])) {
		if !self.rest.is_empty() {
			consider(&self.rest);
		}
		if !self.by_tag.is_empty()
			&& let Some(list) = n.tag().and_then(|tag| self.by_tag.get(&tag))
		{
			consider(list);
		}
		if !self.by_class.is_empty() {
			for class in &n.classes {
				if let Some(list) = self.by_class.get(class) {
					consider(list);
				}
			}
		}
		if !self.by_attr.is_empty() {
			for (name, _) in &n.attrs {
				if let Some(list) = self.by_attr.get(name) {
					consider(list);
				}
			}
		}
		if let Some(parent) = n.parent {
			if !self.by_parent.is_empty() {
				for class in &nodes[parent].classes {
					if let Some(list) = self.by_parent.get(class) {
						consider(list);
					}
				}
			}
			if !self.by_parent_attr.is_empty() {
				for (name, _) in &nodes[parent].attrs {
					if let Some(list) = self.by_parent_attr.get(name) {
						consider(list);
					}
				}
			}
		}
	}
}

impl Relaxed {
	fn is_unfiltered(&self) -> bool {
		self.tag.is_none() && self.classes.is_empty() && self.attrs.is_empty()
	}

	/// These requirements and `compound`'s (tested on the same element).
	fn with(&self, compound: &CompiledCompound) -> Self {
		let mut out = self.clone();
		out.tag = out.tag.or(compound.tag);
		for &class in &compound.classes {
			if !out.classes.contains(&class) {
				out.classes.push(class);
			}
		}
		let id = compound.id.is_some().then_some(Atom::ID);
		for name in compound.attrs.iter().map(|(name, _)| *name).chain(id) {
			if !out.attrs.contains(&name) {
				out.attrs.push(name);
			}
		}
		out
	}

	/// These requirements without `class`.
	fn without(&self, class: Atom) -> Self {
		let mut out = self.clone();
		out.classes.retain(|c| *c != class);
		out
	}

	/// These requirements without attribute `name`.
	fn without_attr(&self, name: Atom) -> Self {
		let mut out = self.clone();
		out.attrs.retain(|a| *a != name);
		out
	}

	/// Whether an element with `tag`, `classes` and the attributes `has`
	/// accepts meets them.
	fn matches(&self, tag: Option<Tag>, classes: &[Atom], has: &dyn Fn(Atom) -> bool) -> bool {
		self.tag.is_none_or(|t| Some(t) == tag)
			&& self.classes.iter().all(|c| classes.contains(c))
			&& self.attrs.iter().all(|&a| has(a))
	}
}

/// An unqualified `:empty` behind `>` tests children of its parent
/// compound, not every text holder in the document.
#[derive(Debug, Default)]
struct EmptyTests {
	subjects: RelaxedSet,
	parents:  RelaxedSet,
}

/// Relaxed compounds, indexed by their first class.
#[derive(Debug, Default)]
struct RelaxedSet {
	/// Compounds requiring a class, by their first one.
	by_class: HashMap<Atom, Vec<Relaxed>>,
	/// Compounds requiring no class.
	rest:     Vec<Relaxed>,
}

impl RelaxedSet {
	/// Adds `relaxed` (once); whether it is new.
	fn insert(&mut self, relaxed: Relaxed) -> bool {
		let list = match relaxed.classes.first() {
			Some(&class) => self.by_class.entry(class).or_default(),
			None => &mut self.rest,
		};
		let new = !list.contains(&relaxed);
		if new {
			list.push(relaxed);
		}
		new
	}

	/// Whether no compounds are stored.
	fn is_empty(&self) -> bool {
		self.rest.is_empty() && self.by_class.is_empty()
	}

	/// Whether `node` meets one of the stored compounds.
	fn matches_node(&self, node: &Node) -> bool {
		let has = |name: Atom| {
			node
				.attr(name)
				.is_some_and(|value| *value != AttrValue::Bool(false))
		};
		self.any_matches(node.tag(), &node.classes, &has)
	}

	/// Whether an element with `tag`, `classes` and the attributes `has`
	/// accepts meets one of them.
	fn any_matches(&self, tag: Option<Tag>, classes: &[Atom], has: &dyn Fn(Atom) -> bool) -> bool {
		self.rest.iter().any(|r| r.matches(tag, classes, has))
			|| classes.iter().any(|c| {
				self
					.by_class
					.get(c)
					.is_some_and(|list| list.iter().any(|r| r.matches(tag, classes, has)))
			})
	}
}

/// The part of a selector right of one of its ancestor compounds, ending
/// with the subject compound (the host's for pseudo-elements): only the
/// descendants of an element whose features that ancestor compound tests
/// that match it may match the selector differently when those change.
/// The first combinator is the link to the ancestor compound: a `>` link
/// requires the first compound's element to be a child of the element whose
/// feature changed (the root of the active subject).
pub(super) type Subject = Rc<[(Combinator, CompiledCompound)]>;

/// Necessary class bits for a single subject compound: either its first direct
/// class, or the union across every alternative of an `:is()` pseudo-class when
/// every alternative carries a class.
fn compound_class_bits(compound: &CompiledCompound) -> Option<u64> {
	if let Some(class) = compound.classes.first() {
		return Some(class.bit());
	}
	for p in &compound.pseudo {
		if let CompiledPseudo::Is(list) = p
			&& !list.is_empty()
		{
			let mut bits = 0;
			let mut ok = true;
			for alt in list {
				if let Some(b) = compound_class_bits(alt.own()) {
					bits |= b;
				} else {
					ok = false;
					break;
				}
			}
			if ok {
				return Some(bits);
			}
		}
	}
	None
}

/// A [`Subject`] whose changed ancestor compound is `root`: the restyle walk
/// tests the elements below it ([`matches_any`]).
#[derive(Clone, Debug)]
pub(super) struct ActiveSubject {
	parts:   Subject,
	root:    NodeId,
	/// How many leading `parts` match only below `root`
	/// ([`DescendantEntry::subject`]).
	inside:  usize,
	/// A matching element has a class with one of these bits
	/// ([`compound_class_bits`]); `None` when any element may match.
	classes: Option<u64>,
}

impl ActiveSubject {
	fn new(parts: &Subject, inside: usize, root: NodeId) -> Self {
		Self {
			parts: Rc::clone(parts),
			root,
			inside,
			classes: compound_class_bits(&parts[parts.len() - 1].1),
		}
	}
}

/// The most elements a feature says enough about to start a lookup from them
/// without looking for a rarer one.
const FEW_CARRIERS: usize = 32;

/// The most elements a lookup tests. Past that the walk tests what is below
/// the change instead.
const MANY_CARRIERS: usize = 1024;

impl CompiledCompound {
	/// Adds to `out` elements among which are all those the compound matches,
	/// by the class, `id` or attribute it names that the fewest carry, or the
	/// ones of every alternative of an `:is()`. False, leaving `out` as it
	/// was, when it names none or they are more than `most`.
	fn carriers(&self, index: &ElementIndex, most: usize, out: &mut Vec<NodeId>) -> bool {
		type Lists<'a> = SmallVec<[&'a Carriers; 4]>;
		let count = |lists: &Lists<'_>| lists.iter().map(|list| list.len()).sum::<usize>();
		if self.never {
			return true;
		}
		let mut fewest: Option<Lists<'_>> = self
			.classes
			.iter()
			.map(|&class| index.class(class))
			.chain(
				self
					.id
					.as_ref()
					.and_then(|id| index.value(Atom::ID, id.as_str())),
			)
			.min_by_key(|list| list.len())
			.map(|list| SmallVec::from_slice(&[list]));
		for (name, selector) in &self.attrs {
			if fewest.as_ref().is_some_and(|f| count(f) <= FEW_CARRIERS) {
				break;
			}
			let mut lists = Lists::new();
			if index.values(*name, selector, &mut lists)
				&& fewest.as_ref().is_none_or(|f| count(&lists) < count(f))
			{
				fewest = Some(lists);
			}
		}
		if let Some(lists) = fewest {
			let few = count(&lists) <= most;
			if few {
				out.extend(lists.into_iter().flat_map(Carriers::iter));
			}
			return few;
		}
		self.pseudo.iter().any(|p| {
			let CompiledPseudo::Is(list) = p else {
				return false;
			};
			let start = out.len();
			let all = list
				.iter()
				.filter(|alt| !alt.never())
				.all(|alt| alt.own().carriers(index, most, out))
				&& out.len() - start <= most;
			if !all {
				out.truncate(start);
			}
			all
		})
	}
}

/// Looks up the elements below one node that active subjects select
/// ([`ActiveSubject::find`]).
#[derive(Debug, Default)]
pub(super) struct Finder {
	/// The elements the last lookup found.
	pub found: Vec<NodeId>,
	/// Whether the elements tested so far stand below the node: its subjects
	/// name the same few over and over, and every open pane has its own.
	below:     HashMap<NodeId, bool>,
	/// The node, then what stands below it as far as it was counted
	/// ([`Self::holds`]), breadth first.
	subtree:   Vec<NodeId>,
	/// How many of `subtree` have their children in it.
	expanded:  usize,
}

impl Finder {
	/// Starts over for lookups below `node`.
	pub fn begin(&mut self, node: NodeId) {
		self.below.clear();
		self.subtree.clear();
		self.subtree.push(node);
		self.expanded = 0;
	}

	/// Whether at least `count` nodes stand below the node. Counts no further
	/// than that, and goes on from there the next time.
	fn holds(&mut self, doc: &Document, count: usize) -> bool {
		while self.subtree.len() <= count {
			let Some(&next) = self.subtree.get(self.expanded) else {
				return false;
			};
			let children = &doc.nodes[next].children;
			// A long child list answers by its length.
			if self.subtree.len() + children.len() > count {
				return true;
			}
			self.subtree.extend_from_slice(children);
			self.expanded += 1;
		}
		true
	}

	/// Finds the elements below `node` among which are all those `compound`
	/// matches there; false as [`Self::lookup`] is.
	fn carriers(
		&mut self,
		doc: &Document,
		node: NodeId,
		compound: &CompiledCompound,
		most: usize,
	) -> bool {
		let found = self.lookup(doc, compound, most);
		if found {
			self.retain_below(doc, node);
		}
		found
	}

	/// Finds the document's elements among which are all those `compound`
	/// matches. False, finding none, when it names too little
	/// ([`CompiledCompound::carriers`]) or more elements than stand below
	/// the node: testing those instead costs less, and where every row of a
	/// list changes, each would go through the carriers in all the others.
	fn lookup(&mut self, doc: &Document, compound: &CompiledCompound, most: usize) -> bool {
		self.found.clear();
		let counted = self.expanded == self.subtree.len();
		let most = if counted {
			most.min(self.subtree.len() - 1)
		} else {
			most
		};
		if !compound.carriers(&doc.styles.elements, most, &mut self.found) {
			return false;
		}
		if !self.holds(doc, self.found.len()) {
			self.found.clear();
			return false;
		}
		true
	}

	/// Keeps the live elements found that stand below `node`.
	fn retain_below(&mut self, doc: &Document, node: NodeId) {
		#[cfg(test)]
		CARRIERS_TESTED.update(|tested| tested + self.found.len());
		let below = &mut self.below;
		self.found.retain(|&e| {
			*below.entry(e).or_insert_with(|| {
				is_live_element(doc, e) && doc.inclusive_ancestors(e).skip(1).any(|a| a == node)
			})
		});
	}

	/// Replaces the elements found with their descendants `levels` down, or
	/// all of them without `levels`. False past [`MANY_CARRIERS`].
	fn descend(&mut self, doc: &Document, levels: Option<usize>) -> bool {
		let found = &mut self.found;
		let (mut start, mut level) = (0, 0);
		while levels.map_or(start < found.len() || level == 0, |levels| level < levels) {
			let end = found.len();
			for at in start..end {
				if let Some(n) = doc.nodes.get(found[at]) {
					found.extend_from_slice(&n.children);
				}
			}
			start = end;
			level += 1;
			if levels.is_none() && found.len() > MANY_CARRIERS {
				return false;
			}
		}
		if levels.is_some() {
			found.drain(..start);
		}
		true
	}
}

/// Whether `node` is an element of the tree itself: not freed, no text, not
/// generated.
fn is_live_element(doc: &Document, node: NodeId) -> bool {
	doc.nodes
		.get(node)
		.is_some_and(|n| !n.is_text() && n.pseudo.is_none())
}

impl ActiveSubject {
	/// Finds the elements below `node` the subject matches, `node` being its
	/// root or below it and the one `finder` began with, by the features its
	/// compounds name ([`ElementIndex`]). False when they name too little for
	/// what stands below `node`: the walk then tests every element there
	/// ([`matches_any`]).
	pub(super) fn find(&self, doc: &Document, node: NodeId, finder: &mut Finder) -> bool {
		if !self.gather(doc, node, finder) {
			return false;
		}
		let matcher = SelectorMatcher(MatchCx::new(doc));
		finder.found.retain(|&e| {
			is_live_element(doc, e)
				&& matcher.matches(&self.parts, e, SelectorScope::Subject(self.root), false)
		});
		true
	}

	/// Collects elements below `node` among which are all those the subject
	/// matches: the ones its own compound names when they are few, else what
	/// is below the few an ancestor compound names (`.git .icon`: the icons
	/// are many). By `>` steps alone it stands a fixed number of levels below
	/// its root.
	fn gather(&self, doc: &Document, node: NodeId, finder: &mut Finder) -> bool {
		let last = self.parts.len() - 1;
		let own = &self.parts[last].1;
		if finder.carriers(doc, node, own, FEW_CARRIERS) {
			return true;
		}
		// So little stands below that the walk tests it for less than another
		// lookup costs.
		if !finder.holds(doc, FEW_CARRIERS) {
			return false;
		}
		// Below a root above `node`, an ancestor compound's elements may stand
		// between the two.
		if node == self.root {
			for at in (0..last).rev() {
				let link = self.parts[at + 1].0;
				if link != Combinator::Child && link != Combinator::Descendant {
					break;
				}
				if finder.lookup(doc, &self.parts[at].1, FEW_CARRIERS) {
					// A scoped selector can start at the changed boundary itself
					// (`:scope.card .row`) or above it (`.outer .row`). Dropping
					// those carriers would lose rows. Try the row index or walk.
					if at >= self.inside
						&& !finder.found.is_empty()
						&& doc
							.inclusive_ancestors(node)
							.any(|a| finder.found.contains(&a))
					{
						break;
					}
					finder.retain_below(doc, node);
					let tied = self.parts[at + 1..]
						.iter()
						.all(|(link, _)| *link == Combinator::Child);
					if finder.descend(doc, tied.then_some(last - at)) {
						return true;
					}
					break;
				}
			}
			if self
				.parts
				.iter()
				.all(|(link, _)| *link == Combinator::Child)
			{
				finder.found.clear();
				finder.found.push(node);
				return finder.descend(doc, Some(self.parts.len()));
			}
		}
		finder.carriers(doc, node, own, MANY_CARRIERS)
	}
}

/// One necessary class per invalidation subject. A subject without a direct
/// class (or `:is(...)` whose every alternative carries one) cannot be ruled
/// out by a subtree's class bits.
pub(super) fn subject_classes(subjects: &[ActiveSubject]) -> u64 {
	subjects
		.iter()
		.try_fold(0, |bits, subject| Some(bits | subject.classes?))
		.unwrap_or(u64::MAX)
}

/// A descendant invalidation entry of a feature (class, attribute or state
/// flag) that an ancestor compound tests: when the feature changes on an
/// element meeting `filter`, its descendants matching `subject` may match
/// the selector differently.
#[derive(Debug)]
struct DescendantEntry {
	/// The ancestor compound's tag and classes, the keyed class left out.
	filter:  Relaxed,
	/// The rest of the selector; `None` when its subject is universal and
	/// not tied by `>` steps to a keyed compound or to the element itself
	/// ([`AncestorDeps::intern`]): every descendant is re-matched. With it,
	/// how many of its leading compounds match only below the changed
	/// element: all of them, except that a scoped selector's own may match
	/// at or above a scope boundary ([`CompiledSelector::record_boundary`]).
	/// Scoped and plain selectors share interned subjects, so the count
	/// stays here.
	subject: Option<(Subject, usize)>,
	/// For a `:has()` entry, the compound holding the `:has()`, when it is
	/// tested on the element that anchors it: its descendants match
	/// differently only when that compound does
	/// ([`AncestorDeps::has_results`]). `None` for the other features, and
	/// for a `:has()` in an `of S` filter, which siblings are tested with.
	test:    Option<CompiledCompound>,
}

impl DescendantEntry {
	fn covers_subtree(&self) -> bool {
		self.subject.is_none() && self.test.is_none() && self.filter.is_unfiltered()
	}
}

/// The list a descendant entry goes in ([`AncestorDeps::descendant_seen`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DescendantKey {
	Class(Atom),
	Attr(Atom),
	State(usize),
}

/// A feature of an element that changed.
#[derive(Clone, Copy)]
pub(super) enum Feature {
	/// A class was added or removed.
	Class(Atom),
	/// An attribute (`id` included) was set, changed or removed.
	Attr(Atom),
	/// A state flag flipped.
	State(ElementState),
	/// A `:has()` the element anchors may match differently.
	Has,
}

/// What a `:has()` that may match differently re-matches
/// ([`AncestorDeps::has_anchors`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HasReach {
	/// The anchor and, when an ancestor compound holds the `:has()`, the
	/// descendants matching the rest of the selector ([`Feature::Has`]).
	Anchor,
	/// Just the returned element: the subject a final `+` or `~` step takes
	/// after the anchor ([`HasImpact::Next`], [`HasImpact::Later`]).
	Subject,
	/// Everything below the anchor's parent, for a sibling dependency
	/// whose subjects are not found from the anchor alone
	/// (`:nth-child(… of :has(.x))`, a `~` subject after an anchor the
	/// changed element only stands beside).
	Siblings,
}

/// Where a selector consumes a `:has()` result.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HasImpact {
	/// The compound is the subject or an ancestor of it.
	Anchor,
	/// The compound is a sibling of the subject or of one of its ancestors.
	Siblings,
	/// A final `+` step selects the subject. Relaxed source and subject
	/// compounds reject either element when its own features cannot match.
	Next(Box<[CompiledCompound; 2]>),
	/// A final `~` step selects the subject: the later siblings matching
	/// the subject compound, relaxed as for [`Self::Next`].
	Later(Box<[CompiledCompound; 2]>),
}

impl HasImpact {
	/// How `source` can reach the subject through `suffix`. An alternative
	/// inside an ancestor's `:is()`/`:not()` is not itself the subject.
	fn of(
		source: &CompiledCompound,
		suffix: &[(Combinator, CompiledCompound)],
		subject: bool,
	) -> Self {
		match suffix {
			[(Combinator::NextSibling, target)] if subject => {
				Self::Next(Box::new([source.clone().relaxed(), target.clone().relaxed()]))
			},
			[(Combinator::SubsequentSibling, target)] if subject => {
				Self::Later(Box::new([source.clone().relaxed(), target.clone().relaxed()]))
			},
			[(link, _), ..] if link.is_sibling() => Self::Siblings,
			_ => Self::Anchor,
		}
	}

	/// The kind of style mark an affected element gets.
	const fn reach(&self) -> HasReach {
		match self {
			Self::Anchor => HasReach::Anchor,
			Self::Siblings => HasReach::Siblings,
			Self::Next(_) | Self::Later(_) => HasReach::Subject,
		}
	}
}

/// An argument whose result is decided by just the next element: its own
/// predicate and, optionally, one of its immediate children's predicates.
#[derive(Debug, PartialEq, Eq)]
struct AdjacentArg {
	/// The predicate on the next element.
	own:   CompiledCompound,
	/// The predicate on an element child, if required.
	child: Option<Box<CompiledCompound>>,
}

impl AdjacentArg {
	/// Compiles arguments independent of the replaced sibling's position
	/// or context. Those dependencies require the conservative search.
	fn of(relative: &Relative) -> Option<Self> {
		match &*relative.parts {
			[(Combinator::NextSibling, own)] if own.plain() => {
				Some(Self { own: own.clone(), child: None })
			},
			[(Combinator::NextSibling, own), (Combinator::Child, child)]
				if own.plain() && child.plain() =>
			{
				Some(Self { own: own.clone(), child: Some(Box::new(child.clone())) })
			},
			_ => None,
		}
	}

	/// Whether `id`, if it is the next element, makes the argument true.
	fn matches(&self, cx: &MatchCx<'_>, id: Option<NodeId>) -> bool {
		let Some(id) = id else { return false };
		let nodes = &cx.doc.nodes;
		let n = &nodes[id];
		SelectorMatcher(*cx).compound_matches(&self.own, id)
			&& self.child.as_deref().is_none_or(|child| {
				n.children.iter().any(|&kid| {
					is_element_sibling(&nodes[kid]) && SelectorMatcher(*cx).compound_matches(child, kid)
				})
			})
	}
}

/// The elements whose `:has()` argument may match differently after a change
/// at another element.
#[derive(Debug, PartialEq)]
struct HasAnchor {
	/// The compound holding the `:has()` (with its host's requirements when
	/// nested in `:is()` / `:not()`), relaxed: anchors meet it.
	filter:     Relaxed,
	/// [`Relative::span`]: 0 when anchors are ancestors of the changed
	/// element, else they are siblings of it or of one of its ancestors, the
	/// closest this many before it.
	span:       usize,
	/// [`Relative::far`]: with a `span`, every sibling before the changed
	/// element (or its ancestor) may be an anchor.
	far:        bool,
	/// [`Relative::depth`]: how many levels above the changed element the
	/// anchor (for a `span`, the sibling it precedes) stands at most.
	depth:      Option<usize>,
	/// The argument tests positions among siblings: with a `span`, an anchor
	/// after the changed element may match differently too.
	positional: bool,
	/// What a flip re-matches.
	impact:     HasImpact,
	/// Exact test for a change that swaps the anchor's adjacent element.
	swap:       Option<Box<AdjacentArg>>,
	/// State inputs whose flip can change this argument ([`HasStates`]).
	states:     u32,
	/// The bit of its argument's compounds in [`HasArgs`] when only a change
	/// at an element matching one of them can flip it
	/// ([`Relative::heeded`]); 0 when any change below can.
	group:      u32,
}

impl HasAnchor {
	/// Whether an anchor may stand `level` levels above the changed element.
	fn reaches(&self, level: usize) -> bool {
		self.depth.is_none_or(|d| level <= d)
	}

	/// What a flip re-matches. A `~` subject is found from the anchor only
	/// when anchors are ancestors of the changed element, one per level:
	/// anchors beside it may be every earlier sibling, and marking each one's
	/// later siblings would go quadratic in the length of the list.
	const fn reach(&self) -> HasReach {
		match self.impact {
			HasImpact::Later(_) if self.span > 0 => HasReach::Siblings,
			_ => self.impact.reach(),
		}
	}

	/// The bit in [`AncestorDeps::has_anchors`]'s per-element `seen` that
	/// one mark settles for every anchor of the same reach there: none for a
	/// `~` subject, since each such rule marks later siblings of its own.
	const fn seen_bit(&self) -> u8 {
		match self.reach() {
			HasReach::Subject if matches!(self.impact, HasImpact::Later(_)) => 0,
			reach => reach_bit(reach),
		}
	}

	/// Emits the mark for an affected anchor, or for the subjects after it
	/// when the result is consumed by a final `+` or `~` step.
	fn mark(
		&self,
		cx: &MatchCx<'_>,
		anchor: NodeId,
		seen: &mut u8,
		out: &mut SmallVec<[(NodeId, HasReach); 4]>,
	) {
		let reach = self.reach();
		let before = out.len();
		match &self.impact {
			HasImpact::Next(compounds) | HasImpact::Later(compounds) if reach == HasReach::Subject => {
				if SelectorMatcher(*cx).compound_matches(&compounds[0], anchor) {
					let steps = if matches!(self.impact, HasImpact::Next(_)) {
						1
					} else {
						usize::MAX
					};
					for subject in cx.following(anchor).take(steps) {
						if SelectorMatcher(*cx).compound_matches(&compounds[1], subject) {
							out.push((subject, reach));
						}
					}
				}
			},
			_ => out.push((anchor, reach)),
		}
		if out.len() > before {
			*seen |= self.seen_bit();
		}
	}
}

/// The [`HasAnchor`]s of one kind, filed by a class their anchors have, so
/// an element is tested against the few it may anchor.
#[derive(Debug, Default)]
struct HasAnchors {
	/// By the first class of their filter.
	by_class:         HashMap<Atom, Vec<HasAnchor>>,
	/// By tag, when the filter names no class.
	by_tag:           HashMap<Tag, Vec<HasAnchor>>,
	/// By attribute name, when the filter names neither class nor tag.
	by_attr:          HashMap<Atom, Vec<HasAnchor>>,
	/// An otherwise unkeyed child of a parent requiring this attribute.
	by_parent_attr:   HashMap<Atom, Vec<HasAnchor>>,
	/// Revision of the anchor index; zero is the uncached revision.
	revision:         u32,
	/// Those with neither an element key nor a parent key.
	rest:             Vec<HasAnchor>,
	/// Whether there is one.
	any:              bool,
	/// The deepest [`HasAnchor::depth`].
	depth:            usize,
	/// Groups of open-depth arguments.
	open_groups:      u32,
	/// Required states of ungrouped open arguments testing just one compound.
	open_leaf_states: ElementState,
	/// An ungrouped open argument cannot be ruled out from a leaf’s state.
	open_any_leaf:    bool,
	/// Some has no depth.
	open:             bool,
	/// The longest [`HasAnchor::span`] of those neither positional nor far.
	span:             usize,
	/// Some is positional.
	positional:       bool,
	/// Some is [`HasAnchor::far`].
	far:              bool,
	/// Deepest [`HasAnchor::depth`] of [`HasAnchor::far`] anchors with a bound.
	far_depth:        usize,
	/// Some [`HasAnchor::far`] anchor has no depth bound.
	far_open:         bool,
	/// [`HasAnchor::group`]s of [`HasAnchor::far`] anchors.
	far_groups:       u32,
	/// [`HasAnchor::states`] of [`HasAnchor::far`] anchors.
	far_states:       u32,
	/// Some [`HasAnchor::far`] anchor has `group == 0`.
	far_ungrouped:    bool,
	/// Required states of ungrouped [`HasAnchor::far`] anchors testing just one
	/// compound, so an unhovered leaf inserted or removed skips the `~` scan.
	far_leaf_states:  ElementState,
	/// Some ungrouped [`HasAnchor::far`] anchor cannot be ruled out from a
	/// leaf's state.
	far_any_leaf:     bool,
	/// Some [`HasAnchor::far`] anchor skips intervening siblings (`span > 1`),
	/// so any sibling inserted or removed at level 0 may shift its step count.
	far_span_shift:   bool,
	/// The state inputs of the filed anchors.
	states:           u32,
	/// The [`HasAnchor::group`]s of those that have one.
	groups:           u32,
	/// Some has no group: any change may flip it.
	ungrouped:        bool,
}

impl HasAnchors {
	/// Adds `anchor` (once).
	fn insert(&mut self, anchor: HasAnchor, parent_attr: Option<Atom>, leaf_state: ElementState) {
		let (depth, span, positional, far) =
			(anchor.depth, anchor.span, anchor.positional, anchor.far);
		let group = anchor.group;
		let states = anchor.states;
		let list = if let Some(&class) = anchor.filter.classes.first() {
			self.by_class.entry(class).or_default()
		} else if let Some(tag) = anchor.filter.tag {
			self.by_tag.entry(tag).or_default()
		} else if let Some(&attr) = anchor.filter.attrs.first() {
			self.by_attr.entry(attr).or_default()
		} else if let Some(name) = parent_attr {
			self.by_parent_attr.entry(name).or_default()
		} else {
			&mut self.rest
		};
		if list.contains(&anchor) {
			return;
		}
		list.push(anchor);
		self.revision = self.revision.wrapping_add(1).max(1);
		self.any = true;
		self.groups |= group;
		self.states |= states;
		self.ungrouped |= group == 0;
		if let Some(depth) = depth {
			self.depth = self.depth.max(depth);
		} else {
			self.open = true;
			self.open_groups |= group;
			if group == 0 {
				self.open_any_leaf |= leaf_state == ElementState::default();
				self.open_leaf_states.set(leaf_state, true);
			}
		}
		if positional {
			self.positional = true;
		} else if far {
			self.far = true;
			self.far_groups |= group;
			self.far_states |= states;
			self.far_ungrouped |= group == 0;
			if let Some(depth) = depth {
				self.far_depth = self.far_depth.max(depth);
			} else {
				self.far_open = true;
			}
			// A `~` anchor with `span > 1` (e.g. `:has(+ * ~ .x)`) counts
			// intervening siblings, so any inserted/removed sibling at level 0
			// can flip it regardless of its own features.
			if span > 1 {
				self.far_span_shift = true;
			}
			if group == 0 {
				self.far_any_leaf |= leaf_state == ElementState::default();
				self.far_leaf_states.set(leaf_state, true);
			}
		} else {
			self.span = self.span.max(span);
		}
	}

	/// Whether a [`HasAnchor::far`] (`~`) anchor could be flipped by `change`
	/// at `node` (at `level` below the sibling list), warranting a full scan of
	/// all preceding siblings instead of the bounded `+` [`Self::span`].
	fn far_may_apply(
		&self,
		doc: &Document,
		has_args: &HasArgs,
		node: NodeId,
		change: HasChange,
		level: usize,
		leaf: bool,
		below: &mut Option<u32>,
	) -> bool {
		if !self.far {
			return false;
		}
		if !self.far_open && level > self.far_depth {
			return false;
		}
		if !change.states.is_none_or(|s| s & self.far_states != 0) {
			return false;
		}
		if change.states.is_some() {
			return true;
		}
		if level == 0 && change.subtree && self.far_span_shift {
			return true;
		}
		if (change.groups & self.far_groups) != 0 {
			return true;
		}
		if self.far_any_leaf {
			return true;
		}
		// At the depth limit only the changed element can match. Scanning
		// below it can turn a large, unrelated subtree into every group and
		// force a walk of all earlier siblings.
		let reaches_below = self.far_open || level < self.far_depth;
		if self.far_ungrouped
			&& (!change.subtree
				|| (reaches_below && !leaf)
				|| doc.nodes[node]
					.element_state
					.intersection(self.far_leaf_states)
					!= ElementState::default())
		{
			return true;
		}
		if reaches_below && change.subtree && !leaf && self.far_groups != 0 {
			let b = *below.get_or_insert_with(|| has_args.below(doc, node));
			if (b & self.far_groups) != 0 {
				return true;
			}
		}
		false
	}

	/// Could this element anchor a rule indexed by its own features?
	fn keyed(&self, n: &Node) -> bool {
		n.tag().is_some_and(|tag| self.by_tag.contains_key(&tag))
			|| n.classes.iter().any(|c| self.by_class.contains_key(c))
			|| n.attrs.iter().any(|(a, _)| self.by_attr.contains_key(a))
	}

	/// Reject an entire sibling list before locating the changed node or walking
	/// the list for `~`. A positive may outlive its child; a negative is
	/// maintained by `note_has_child` on insertions and feature changes.
	fn may_anchor_children(&self, nodes: &Nodes, parent: &Node) -> bool {
		if !self.rest.is_empty()
			|| parent
				.attrs
				.iter()
				.any(|(a, _)| self.by_parent_attr.contains_key(a))
		{
			return true;
		}
		let style = &parent.style;
		if style.has_anchor_revision.get() == self.revision {
			return style.has_anchor_children.get();
		}
		let any = parent.children.iter().any(|c| self.keyed(&nodes[*c]));
		style.has_anchor_revision.set(self.revision);
		style.has_anchor_children.set(any);
		any
	}

	/// Whether one may stand `level` levels above the changed element.
	const fn reaches(&self, level: usize) -> bool {
		self.any && (self.open || level <= self.depth)
	}

	/// Calls `visit` with every anchor filed under a feature of element `n`
	/// and a test of whether `n` meets that anchor's filter: the visitor runs
	/// its cheap checks first and asks for the filter only when they pass.
	fn each_matching(
		&self,
		nodes: &Nodes,
		n: &Node,
		states: Option<u32>,
		mut visit: impl FnMut(&HasAnchor, &dyn Fn(&HasAnchor) -> bool),
	) {
		let has = |name: Atom| {
			n.attr(name)
				.is_some_and(|value| *value != AttrValue::Bool(false))
		};
		let meets = |anchor: &HasAnchor| anchor.filter.matches(n.tag(), n.classes.as_slice(), &has);
		let mut test = |list: &[HasAnchor]| {
			for anchor in list {
				if states.is_none_or(|s| s & anchor.states != 0) {
					visit(anchor, &meets);
				}
			}
		};
		if !self.by_parent_attr.is_empty()
			&& let Some(parent) = n.parent
		{
			for (name, _) in &nodes[parent].attrs {
				if let Some(list) = self.by_parent_attr.get(name) {
					test(list);
				}
			}
		}
		if !self.rest.is_empty() {
			test(&self.rest);
		}
		if !self.by_tag.is_empty()
			&& let Some(list) = n.tag().and_then(|tag| self.by_tag.get(&tag))
		{
			test(list);
		}
		if !self.by_class.is_empty() && !n.classes.is_empty() {
			for class in &n.classes {
				if let Some(list) = self.by_class.get(class) {
					test(list);
				}
			}
		}
		if !self.by_attr.is_empty() && !n.attrs.is_empty() {
			for (name, value) in &n.attrs {
				if *value != AttrValue::Bool(false)
					&& let Some(list) = self.by_attr.get(name)
				{
					test(list);
				}
			}
		}
	}
}

/// A change at an element, as the `:has()`s that may test it see it
/// ([`AncestorDeps::has_anchors`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct HasChange {
	/// The `:has()` argument groups the element is in, and was in before
	/// the change ([`AncestorDeps::has_groups`]; every group when unknown,
	/// only its present ones when it is new where it stands).
	pub groups:          u32,
	/// For a state flip alone, which state inputs it matches. The named
	/// groups are immaterial then: state inputs carry their own filters.
	pub states:          Option<u32>,
	/// The element comes or goes with everything below it (an insertion, a
	/// removal), rather than changing a feature where it stands.
	pub subtree:         bool,
	/// Its index in its parent's child list, when the caller has it.
	pub index:           Option<usize>,
	/// Whether a feature tested by [`AncestorDeps::has_contexts`] may have
	/// flipped on the changed element.
	pub context_changed: bool,
}

/// Sources of state changes inside `:has()` arguments: a flag and a
/// relaxed compound on the element whose flag flips. Each has a bit in
/// the anchors it can affect; a shared bit only admits extra anchors.
#[derive(Debug, Default)]
struct HasStates {
	by_flag: [Vec<(Relaxed, u32)>; STATES.len()],
	next:    u32,
}

impl HasStates {
	/// The bit of `source` testing flag `i`, shared across its anchors.
	fn intern(&mut self, i: usize, source: Relaxed) -> u32 {
		let list = &mut self.by_flag[i];
		if let Some((_, bit)) = list.iter().find(|(other, _)| *other == source) {
			return *bit;
		}
		let bit = 1u32.rotate_left(self.next);
		self.next = self.next.wrapping_add(1);
		list.push((source, bit));
		bit
	}

	/// All the argument sources a flip of flag `i` on `node` can affect.
	fn matching(&self, i: usize, node: &Node) -> u32 {
		let has = |name: Atom| {
			node
				.attr(name)
				.is_some_and(|value| *value != AttrValue::Bool(false))
		};
		let mut bits = 0;
		for (source, bit) in &self.by_flag[i] {
			if source.matches(node.tag(), &node.classes, &has) {
				bits |= *bit;
			}
		}
		bits
	}
}

/// How many elements below a changed one [`HasArgs::below`] tests before
/// taking the change to concern every `:has()`.
const HAS_BELOW: usize = 64;

/// The relaxed compounds of the `:has()` arguments that only elements
/// matching them can flip ([`Relative::heeded`]), each argument a group (a
/// bit, shared once there are more than 32), filed by a feature of the
/// elements they match.
#[derive(Debug, Default)]
struct HasArgs {
	/// By the compound's first class.
	by_class:   HashMap<Atom, Vec<(CompiledCompound, u32)>>,
	/// By its tag, when it names no class.
	by_tag:     HashMap<Tag, Vec<(CompiledCompound, u32)>>,
	/// By an attribute it tests (`id` for an id), when it names neither.
	by_attr:    HashMap<Atom, Vec<(CompiledCompound, u32)>>,
	/// The arguments filed, with their group.
	sets:       Vec<(Box<[CompiledCompound]>, u32)>,
	/// How many times the groups changed: the groups an element was found
	/// in before ([`AncestorDeps::has_groups`]) hold for one generation.
	generation: u32,
}

impl HasArgs {
	/// The group of the argument with these relaxed compounds, filed first
	/// when new.
	fn group(&mut self, compounds: Box<[CompiledCompound]>) -> u32 {
		if let Some((_, group)) = self.sets.iter().find(|(set, _)| *set == compounds) {
			return *group;
		}
		let group = 1 << (self.sets.len() % 32);
		for compound in &compounds {
			self.file(compound.clone(), group);
		}
		self.sets.push((compounds, group));
		self.generation = self.generation.wrapping_add(1).max(1);
		group
	}

	/// Files `compound` (which names a class, tag, id or attribute) in
	/// `group`.
	fn file(&mut self, compound: CompiledCompound, group: u32) {
		let list = if let Some(&class) = compound.classes.first() {
			self.by_class.entry(class).or_default()
		} else if let Some(tag) = compound.tag {
			self.by_tag.entry(tag).or_default()
		} else {
			let name = match compound.attrs.first() {
				Some((name, _)) if compound.id.is_none() => *name,
				_ => Atom::ID,
			};
			self.by_attr.entry(name).or_default()
		};
		match list.iter_mut().find(|(filed, _)| *filed == compound) {
			Some((_, groups)) => *groups |= group,
			None => list.push((compound, group)),
		}
	}

	/// The groups with a compound element `id` matches.
	fn groups(&self, cx: &MatchCx<'_>, id: NodeId) -> u32 {
		let n = &cx.doc.nodes[id];
		let mut groups = 0;
		let mut test = |list: &[(CompiledCompound, u32)]| {
			for (compound, group) in list {
				if (groups & *group) != *group && SelectorMatcher(*cx).compound_matches(compound, id) {
					groups |= *group;
				}
			}
		};
		if !self.by_class.is_empty() && !n.classes.is_empty() {
			for class in &n.classes {
				if let Some(list) = self.by_class.get(class) {
					test(list);
				}
			}
		}
		if !self.by_tag.is_empty()
			&& let Some(list) = n.tag().and_then(|tag| self.by_tag.get(&tag))
		{
			test(list);
		}
		if !self.by_attr.is_empty() && !n.attrs.is_empty() {
			for (name, _) in &n.attrs {
				if let Some(list) = self.by_attr.get(name) {
					test(list);
				}
			}
		}
		groups
	}

	/// The groups with a compound some element below `node` matches; every
	/// group when there are more than [`HAS_BELOW`] elements there.
	fn below(&self, doc: &Document, node: NodeId) -> u32 {
		let cx = MatchCx::new(doc);
		let mut stack: SmallVec<[NodeId; 16]> = SmallVec::new();
		stack.extend_from_slice(&doc.nodes[node].children);
		let mut groups = 0;
		let mut seen = 0;
		while let Some(id) = stack.pop() {
			let n = &doc.nodes[id];
			if !is_element_sibling(n) {
				continue;
			}
			seen += 1;
			if seen > HAS_BELOW || stack.len() + n.children.len() > 4 * HAS_BELOW {
				return u32::MAX;
			}
			groups |= self.groups(&cx, id);
			stack.extend_from_slice(&n.children);
		}
		groups
	}
}

/// Reach bitmask for [`AncestorDeps::has_anchors`] deduplication per node.
const fn reach_bit(reach: HasReach) -> u8 {
	match reach {
		HasReach::Anchor => 1,
		HasReach::Siblings => 2,
		HasReach::Subject => 4,
	}
}
/// What selectors test, for invalidation: descendant invalidation sets for
/// features tested on ancestors, the features tested anywhere, and what
/// tests an element's place among its siblings.
#[derive(Debug, Default)]

pub(super) struct AncestorDeps {
	/// Compounds whose own contents are tested by `:empty`.
	empty:                  EmptyTests,
	/// Descendant invalidation entries by class.
	descendant_classes:     HashMap<Atom, Vec<DescendantEntry>>,
	/// Descendant invalidation entries by attribute name (`id` included).
	descendant_attrs:       HashMap<Atom, Vec<DescendantEntry>>,
	/// Descendant invalidation entries by state flag ([`STATES`] order).
	descendant_states:      [Vec<DescendantEntry>; STATES.len()],
	/// Descendant invalidation entries of ancestor compounds holding a
	/// `:has()` ([`Feature::Has`]).
	descendant_has:         Vec<DescendantEntry>,
	/// The `:has()`s whose anchors are ancestors of the elements their
	/// argument tests, by what a change elsewhere can flip
	/// ([`AncestorDeps::has_anchors`]).
	has_inside:             HasAnchors,
	/// The `:has()`s whose argument starts with a `+` or `~` step: their
	/// anchors are siblings of the changed element or of one of its
	/// ancestors.
	has_beside:             HasAnchors,
	/// The arguments only elements matching them can flip.
	has_args:               HasArgs,
	/// The context compounds of `:is()` / `:not()` alternatives inside
	/// `:has()` arguments, relaxed: a change on an element meeting one may
	/// flip a `:has()` anywhere below its parent.
	has_contexts:           RelaxedSet,
	/// Classes and attributes tested by those context compounds: an in-place
	/// change of an unrelated class or attribute cannot flip them.
	has_context_classes:    HashSet<Atom>,
	has_context_attrs:      HashSet<Atom>,
	has_context_structural: bool,
	/// Argument state inputs and the subset tested by `:is()` / `:not()`
	/// contexts (which may stand outside an anchor's subtree).
	has_states:             HasStates,
	has_context_states:     u32,
	/// Interned subjects of the entries and their hashes (reused on table
	/// growth, without visiting the compounds again).
	subjects:               HashTable<(u64, Subject)>,
	/// Every descendant entry added, by feature, filter, subject address and
	/// count ([`AncestorDeps::add_descendant`]): adding one stays O(1) instead
	/// of scanning its list, which made compiling large sheets quadratic.
	descendant_seen:        HashSet<(DescendantKey, Relaxed, (usize, usize))>,
	/// Classes any selector tests, on any compound: toggling another one
	/// cannot change what anything matches.
	classes:                HashSet<Atom>,
	/// Per state flag, the relaxed compounds testing it outside `:has()`
	/// arguments. These need a style mark on the element whose flag flipped;
	/// an argument needs one on its anchors instead.
	state_compounds:        [RelaxedSet; STATES.len()],
	/// Per tested attribute (`id` included), buckets of the elements whose
	/// change may flip a selector. None means a test has no independent key.
	selector_attrs:         HashMap<Atom, Option<SmallVec<[BucketKey; 2]>>>,
	/// Attribute names with an exact value tested by an ancestor filter.
	pub bloom_values:       BloomValues,
	/// Selector prefixes up to a subject or ancestor compound that tests the
	/// element's position among its siblings (`:nth-*`, `:first-child`…) or
	/// follows a `~` step (the siblings before it decide), and up to an
	/// ancestor compound that follows a `+` step (an element they match
	/// whose previous sibling changed re-matches its subtree)
	/// ([`AncestorDeps::sibling_change`]).
	prefixes:               PrefixIndex,
	/// Everything some prefix tests of its element's place: a change no
	/// selector tests re-matches nothing.
	pub placed:             Placement,
	/// Some prefix follows a `+` step.
	adjacent:               bool,
	/// Classes tested on an element's siblings: on a `+` step's previous
	/// sibling, a `~` step's earlier ones and in `:nth-child(… of S)`
	/// filters. Only these (with
	/// [`AncestorDeps::sibling_attrs`]) make a change among siblings.
	pub sibling_classes:    HashSet<Atom>,
	/// Attribute names tested on siblings (`id` included), as
	/// [`AncestorDeps::sibling_classes`].
	pub sibling_attrs:      HashSet<Atom>,
	/// State flags tested on siblings (`.a:hover + .b`), as
	/// [`AncestorDeps::sibling_classes`].
	sibling_states:         ElementState,
	/// The compounds that test each flag on a sibling. A hovered pane is
	/// not a different sibling just because `.cy-pill:hover + …` exists.
	sibling_state_tests:    [RelaxedSet; STATES.len()],
	/// What selectors began to test since the last walk.
	pub grown:              Grown,
}

/// Features no selector tested at the last walk but one does now: a change
/// of them before left the elements unmarked, with what they last matched
/// with out of date ([`super::catch_up`]).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Grown {
	/// On any compound.
	pub any:      bool,
	/// On an element's siblings.
	pub siblings: bool,
}

impl AncestorDeps {
	/// The attributes selectors test (`id` included).
	pub(super) fn tested_attrs(&self) -> impl ExactSizeIterator<Item = &Atom> + Clone {
		self.selector_attrs.keys()
	}

	/// Fresh dependency tables carrying forward the monotonic `:has()`
	/// revisions (so cached per-node fingerprints never collide across a
	/// rebuild) and `bloom_values` (so existing `RuleIndex` filters stay valid).
	pub(super) fn cleared_for_rebuild(&self) -> Self {
		let mut deps = Self { bloom_values: self.bloom_values, ..Self::default() };
		deps.has_args.generation = self.has_args.generation.wrapping_add(1).max(1);
		deps.has_inside.revision = self.has_inside.revision.wrapping_add(1).max(1);
		deps.has_beside.revision = self.has_beside.revision.wrapping_add(1).max(1);
		deps
	}

	#[cfg(test)]
	pub(super) const fn unkeyed_has_anchors(&self) -> bool {
		!self.has_inside.rest.is_empty() || !self.has_beside.rest.is_empty()
	}

	/// Whether filling or emptying `node` can flip a selector.
	pub(crate) fn tests_empty(&self, doc: &Document, node: NodeId) -> bool {
		(!self.empty.subjects.is_empty() && self.empty.subjects.matches_node(&doc.nodes[node]))
			|| (!self.empty.parents.is_empty()
				&& doc.nodes[node]
					.parent
					.is_some_and(|p| self.empty.parents.matches_node(&doc.nodes[p])))
	}

	/// Whether a compiled selector has an ancestor or sibling `:has()` anchor.
	pub(super) const fn tracks_has(&self) -> bool {
		self.has_inside.any || self.has_beside.any
	}

	/// Keep a cached negative sibling-anchor lookup sound across a new or
	/// changed child.
	pub(super) fn note_has_child(&self, parent: &Node, child: &Node) {
		let anchors = &self.has_beside;
		let style = &parent.style;
		if anchors.any
			&& style.has_anchor_revision.get() == anchors.revision
			&& !style.has_anchor_children.get()
			&& anchors.keyed(child)
		{
			style.has_anchor_children.set(true);
		}
	}

	/// Whether any selector uses a `+` combinator.
	pub(super) const fn has_adjacent(&self) -> bool {
		self.adjacent
	}

	/// Whether some selector tests `class`.
	pub(super) fn tests_class(&self, class: Atom) -> bool {
		self.classes.contains(&class)
	}

	/// Whether a selector could test `name` on this element, regardless of
	/// its old or new value.
	pub(super) fn tests_attr(&self, doc: &Document, node: NodeId, name: Atom) -> bool {
		self.selector_attrs.get(&name).is_some_and(|keys| {
			keys
				.as_ref()
				.is_none_or(|keys| keys.iter().any(|key| key.matches(doc, node)))
		})
	}

	/// Whether a state flip on `node` needs a style mark there, apart from
	/// the separate invalidation of `:has()` anchors.
	pub(super) fn tests_state(&self, node: &Node, flag: ElementState) -> bool {
		state_index(flag).is_none_or(|i| self.state_compounds[i].matches_node(node))
	}

	/// The set state flags on `node` that a sibling selector can observe.
	pub(super) fn sibling_state(&self, node: &Node) -> ElementState {
		let mut set = node.element_state.intersection(self.sibling_states);
		if set != ElementState::default() {
			for (i, flag) in STATES.into_iter().enumerate() {
				if set.contains(flag) && !self.sibling_state_tests[i].matches_node(node) {
					set.set(flag, false);
				}
			}
		}
		set
	}

	/// Which `:has()` argument inputs this single state flip can affect.
	pub(super) fn has_state_inputs(&self, node: &Node, flag: ElementState) -> u32 {
		state_index(flag).map_or(0, |i| self.has_states.matching(i, node))
	}

	/// Adds to `out` the subjects of the descendant invalidation entries of
	/// `feature` whose filter an element with `tag` and `old` or `new` classes
	/// and attributes meets (both: a class added and another removed at once).
	/// False when one has no subject: every descendant may match differently.
	pub(super) fn descendant_subjects(
		&self,
		feature: Feature,
		tag: Option<Tag>,
		old: (&[Atom], &dyn Fn(Atom) -> bool),
		new: (&[Atom], &dyn Fn(Atom) -> bool),
		root: NodeId,
		out: &mut Vec<ActiveSubject>,
	) -> bool {
		let entries = match feature {
			Feature::Class(class) => self.descendant_classes.get(&class),
			Feature::Attr(name) => self.descendant_attrs.get(&name),
			Feature::State(state) => state_index(state).map(|i| &self.descendant_states[i]),
			Feature::Has => Some(&self.descendant_has),
		};
		for entry in entries.map_or_default(Vec::as_slice) {
			if !(entry.filter.matches(tag, old.0, old.1) || entry.filter.matches(tag, new.0, new.1)) {
				continue;
			}
			let Some((subject, inside)) = &entry.subject else {
				return false;
			};
			out.push(ActiveSubject::new(subject, *inside, root));
		}
		true
	}

	/// The interned subject for selector suffix `parts` (right of an
	/// ancestor compound): its subject compound keyed
	/// ([`CompiledCompound::keyed`]), or tied by `>` steps alone to a keyed
	/// compound (`.on #list > *`: toggling `.on` re-matches the list's
	/// children, not everything below) or to the ancestor compound itself
	/// (`.on > *`, `:focus-within > * > *`: the changed element's children
	/// or grandchildren), which tests each element against a fixed number
	/// of its parents. `None` otherwise: testing a universal subject below a
	/// descendant step (`.on .list *`) would search each element's
	/// ancestors, so the whole subtree re-matches instead.
	///
	/// A `:scope` is keyed by the roots it stands for in `scope`
	/// (`@scope (.card) { .on :scope {} }`: toggling `.on` re-matches the
	/// cards).
	fn intern(
		&mut self,
		parts: &[(Combinator, CompiledCompound)],
		scope: &ScopeTests,
	) -> Option<Subject> {
		// Invalidation subjects match without a rule's `@scope` root or
		// component `:host` (`MatchCx::new`): replace those context-bound
		// pseudo-classes so the subject over-approximates rather than
		// missing elements whose scope root is not the document root.
		let freed: Option<Box<[(Combinator, CompiledCompound)]>> =
			parts.iter().any(|(_, c)| c.has_context_pseudo()).then(|| {
				parts
					.iter()
					.map(|(link, c)| (*link, c.without_context_pseudos(scope)))
					.collect()
			});
		let parts = freed.as_deref().unwrap_or(parts);
		// Every link after the last keyed compound must be `>`. When there
		// is no key, this includes the first link to the ancestor compound.
		for (link, compound) in parts.iter().rev() {
			if compound.keyed() {
				break;
			}
			if *link != Combinator::Child {
				return None;
			}
		}
		// Only `>` links to the ancestor compound are checked (against the
		// subject's root); any other link is matched as a descendant one.
		let ((link, head), tail) = parts.split_first().unwrap();
		let first = match link {
			Combinator::Child => Combinator::Child,
			_ => Combinator::Descendant,
		};
		let hash = FixedState::default().hash_one((first, head, tail));
		let entry = self.subjects.entry(
			hash,
			|(_, s)| s[0].0 == first && s[0].1 == *head && s[1..] == *tail,
			|(h, _)| *h,
		);
		Some(match entry {
			Entry::Occupied(e) => Rc::clone(&e.get().1),
			Entry::Vacant(e) => {
				let interned: Subject = if first == *link {
					Rc::from(parts)
				} else {
					std::iter::once((first, head.clone()))
						.chain(tail.iter().cloned())
						.collect()
				};
				e.insert((hash, Rc::clone(&interned)));
				interned
			},
		})
	}

	fn has_broad_descendant(&self, key: DescendantKey) -> bool {
		let list = match key {
			DescendantKey::Class(class) => self.descendant_classes.get(&class),
			DescendantKey::Attr(name) => self.descendant_attrs.get(&name),
			DescendantKey::State(i) => Some(&self.descendant_states[i]),
		};
		list
			.and_then(|list| list.first())
			.is_some_and(DescendantEntry::covers_subtree)
	}

	/// Whether broad entries already cover the keys of a pseudo-free
	/// boundary compound.
	fn covers_boundary(&self, root: &CompiledCompound) -> bool {
		root
			.classes
			.iter()
			.all(|&class| self.has_broad_descendant(DescendantKey::Class(class)))
			&& root
				.attrs
				.iter()
				.all(|(name, _)| self.has_broad_descendant(DescendantKey::Attr(*name)))
			&& (root.id.is_none() || self.has_broad_descendant(DescendantKey::Attr(Atom::ID)))
	}

	/// Interned subjects stay alive in `self.subjects`, so their addresses
	/// identify them without scanning the feature's growing list.
	fn add_descendant(
		&mut self,
		key: DescendantKey,
		filter: Relaxed,
		subject: Option<(&Subject, usize)>,
	) {
		let list = match key {
			DescendantKey::Class(class) => self.descendant_classes.entry(class).or_default(),
			DescendantKey::Attr(name) => self.descendant_attrs.entry(name).or_default(),
			DescendantKey::State(i) => &mut self.descendant_states[i],
		};
		if list.first().is_some_and(DescendantEntry::covers_subtree) {
			return;
		}
		if subject.is_none() && filter.is_unfiltered() {
			// Full subtree rematching subsumes every entry for this key.
			list.clear();
			list.push(DescendantEntry { filter, subject: None, test: None });
			return;
		}
		let at = subject.map_or((0, 0), |(s, inside)| (Rc::as_ptr(s).cast::<()>().addr(), inside));
		if self.descendant_seen.insert((key, filter.clone(), at)) {
			let subject = subject.map(|(s, inside)| (Rc::clone(s), inside));
			list.push(DescendantEntry { filter, subject, test: None });
		}
	}

	/// Adds a descendant invalidation entry (once) for the `:has()` of
	/// `compound`, an ancestor compound whose elements meet `filter`; `own`
	/// tells whether it is tested on the anchor itself ([`DescendantEntry`]).
	fn add_has_descendant(
		&mut self,
		compound: &CompiledCompound,
		own: bool,
		filter: Relaxed,
		subject: Option<(&Subject, usize)>,
	) {
		let test = own.then_some(compound);
		let same = |e: &DescendantEntry| {
			e.filter == filter
				&& e.test.as_ref() == test
				&& match (&e.subject, subject) {
					(Some((a, m)), Some((b, n))) => Rc::ptr_eq(a, b) && *m == n,
					(a, b) => a.is_none() && b.is_none(),
				}
		};
		if !self.descendant_has.iter().any(same) {
			self.descendant_has.push(DescendantEntry {
				filter,
				subject: subject.map(|(s, inside)| (Rc::clone(s), inside)),
				test: test.cloned(),
			});
		}
	}

	/// A fingerprint (never 0) of how the ancestor compounds holding a
	/// `:has()` that element `node` may anchor match it now: while it stays
	/// the same, and `node`'s own features with it, no descendant matches
	/// such a selector differently. 0 when one of them cannot be tested on
	/// `node` alone: its descendants may always match differently.
	pub(super) fn has_results(&self, doc: &Document, node: NodeId) -> u64 {
		let n = &doc.nodes[node];
		let has = |name: Atom| {
			n.attr(name)
				.is_some_and(|value| *value != AttrValue::Bool(false))
		};
		let cx = MatchCx::new(doc);
		let mut hasher = stencil_hash::hasher();
		self.has_inside.revision.hash(&mut hasher);
		self.has_beside.revision.hash(&mut hasher);
		for (index, entry) in self.descendant_has.iter().enumerate() {
			if !entry.filter.matches(n.tag(), n.classes.as_slice(), &has) {
				continue;
			}
			let Some(test) = &entry.test else {
				return 0;
			};
			index.hash(&mut hasher);
			SelectorMatcher(cx)
				.compound_matches(test, node)
				.hash(&mut hasher);
		}
		hasher.finish() | 1
	}

	/// Records `:has()` argument `rel` anchored at the elements meeting
	/// `filter`, a flip re-matching what `impact` says, with the context
	/// compounds of its `:is()` / `:not()` alternatives.
	fn add_has(
		&mut self,
		rel: &Relative,
		filter: Relaxed,
		parent_attr: Option<Atom>,
		impact: &HasImpact,
	) {
		let group = rel
			.heeded()
			.map_or(0, |compounds| self.has_args.group(compounds));
		let mut states = 0;
		for compound in rel.compounds() {
			compound.each_state(&Relaxed::default(), &mut |i, source| {
				states |= self.has_states.intern(i, source);
			});
		}
		let anchor = HasAnchor {
			filter,
			states,
			span: rel.span,
			far: rel.far,
			depth: rel.depth,
			positional: rel
				.compounds()
				.any(|c| c.uses(&|p| p.is_edge() || p.is_indexed())),
			impact: impact.clone(),
			swap: AdjacentArg::of(rel).map(Box::new),
			group,
		};
		let leaf_state = match rel.parts.as_ref() {
			[(_, c)] if c.plain() => c.state,
			_ => ElementState::default(),
		};
		if rel.span == 0 {
			self.has_inside.insert(anchor, parent_attr, leaf_state);
		} else {
			self.has_beside.insert(anchor, parent_attr, leaf_state);
		}
		for compound in rel.compounds() {
			compound.record_has_contexts(self);
		}
	}

	/// The generation of the `:has()` argument groups and the groups element
	/// `node` is in now ([`HasAnchor::group`]): 0 and none while no argument
	/// is filed. A style marker keeps both per element, to tell at its next
	/// change which groups it was in before ([`AncestorDeps::has_anchors`]).
	pub(super) fn has_groups(&self, doc: &Document, node: NodeId) -> (u32, u32) {
		let args = &self.has_args;
		if args.sets.is_empty() {
			return (0, 0);
		}
		(args.generation, args.groups(&MatchCx::new(doc), node))
	}

	/// Whether `change` at element `node` may flip `anchor`'s `:has()`:
	/// `node` is or was in the anchor's argument group, or it comes or goes
	/// and an element below it is in the group, or (`beside`) it is itself
	/// a sibling coming or going after the anchor. `below` keeps the groups
	/// found below `node` for the next anchor; a feature change never looks
	/// there.
	fn heeds(
		&self,
		doc: &Document,
		node: NodeId,
		anchor: &HasAnchor,
		change: HasChange,
		beside: bool,
		below: &mut Option<u32>,
	) -> bool {
		anchor.group == 0
			|| (change.groups & anchor.group) != 0
			|| (change.subtree
				&& (beside
					|| (*below.get_or_insert_with(|| self.has_args.below(doc, node)) & anchor.group)
						!= 0))
	}

	/// The `:has()` argument groups some element below `node` is in; every
	/// group when there are too many elements to look at.
	pub(super) fn has_below(&self, doc: &Document, node: NodeId) -> u32 {
		if self.has_args.sets.is_empty() {
			return 0;
		}
		self.has_args.below(doc, node)
	}

	/// Whether element `n` matches a context compound of a `:has()`
	/// argument (`.ctx` in `:has(:is(.ctx .x))`): a change of its features
	/// may flip matches anywhere below its parent ([`HasReach::Siblings`]).
	pub(super) fn has_context(&self, n: &Node) -> bool {
		self.tracks_has() && !self.has_contexts.is_empty() && self.has_contexts.matches_node(n)
	}

	/// Whether an in-place feature change on styled element `n` (whose last
	/// match saw `old_classes` and `old_attrs`) can flip any context compound
	/// of a `:has()` argument: ignores changes to classes/attributes none of
	/// those context compounds test.
	pub(super) fn has_context_changed(
		&self,
		n: &Node,
		old_classes: &[Atom],
		old_attrs: &[(Atom, u64)],
	) -> bool {
		if !self.tracks_has() || self.has_contexts.is_empty() {
			return false;
		}
		let relevant = self.has_context_structural
			|| (!self.has_context_classes.is_empty()
				&& n.classes.iter().chain(old_classes).any(|c| {
					(!old_classes.contains(c) || !n.classes.contains(c))
						&& self.has_context_classes.contains(c)
				}))
			|| (!self.has_context_attrs.is_empty() && {
				let new_attrs = super::MatchSig::attributes(&n.attrs);
				new_attrs.iter().chain(old_attrs).any(|entry| {
					(!old_attrs.contains(entry) || !new_attrs.contains(entry))
						&& self.has_context_attrs.contains(&entry.0)
				})
			});
		if !relevant {
			return false;
		}
		self.has_contexts.matches_node(n)
			|| self
				.has_contexts
				.any_matches(n.tag(), old_classes, &|name| old_attrs.iter().any(|(a, _)| *a == name))
	}

	/// Pushes onto `out` (once each) the elements whose `:has()` may match
	/// differently after `change` at element `node` (its features changed,
	/// it was inserted or is about to leave), with what each flip
	/// re-matches.
	///
	/// Each ancestor up to the deepest level a `:has()` argument reaches
	/// (every one for an argument with a descendant step) looks up the
	/// anchors filed under its classes. Only an argument starting with `+`
	/// or `~` needs the element's place among its siblings, and only for a
	/// change such an argument heeds: the caller's index, or a search from the
	/// end of the child list.
	pub(super) fn has_anchors(
		&self,
		doc: &Document,
		node: NodeId,
		change: HasChange,
		out: &mut SmallVec<[(NodeId, HasReach); 4]>,
	) {
		if !self.tracks_has() {
			return;
		}
		let nodes = &doc.nodes;
		let cx = MatchCx::new(doc);
		// Such a context may stand anywhere above or before the elements it
		// lets match, so their anchors may be anywhere below its parent (and
		// above it: every `:has()` with one has no depth).
		let n = &nodes[node];
		if change
			.states
			.map_or(change.context_changed, |states| states & self.has_context_states != 0)
		{
			out.push((node, HasReach::Siblings));
		}
		let leaf = n.children.is_empty()
			|| matches!(n.children.as_slice(), [child] if nodes[*child].is_text());
		let mut below = if !change.subtree || leaf {
			Some(0)
		} else {
			None
		};
		let inside_may = self.has_inside.any
			&& change
				.states
				.is_none_or(|s| s & self.has_inside.states != 0)
			&& (self.has_inside.ungrouped
				|| ((change.groups | below.unwrap_or(u32::MAX)) & self.has_inside.groups) != 0);
		let beside_may = self.has_beside.any
			&& change
				.states
				.is_none_or(|s| s & self.has_beside.states != 0)
			&& (change.subtree
				|| self.has_beside.ungrouped
				|| (change.groups & self.has_beside.groups) != 0);
		if !(inside_may || beside_may) {
			return;
		}
		// Do not walk to the root for an unrelated leaf just because another rule
		// tests an arbitrary descendant (notably `:has(:focus-visible)`).
		let inside = &self.has_inside;
		let inside_open = inside.open
			&& (!change.subtree
				|| !leaf
				|| inside.open_any_leaf
				|| change.groups & inside.open_groups != 0
				|| n.element_state.intersection(inside.open_leaf_states) != ElementState::default());
		let element = |c: &&NodeId| is_element_sibling(&nodes[**c]);
		let mut level = 0;
		let mut at = Some(node);
		while let Some(x) = at {
			let inside_here = level > 0
				&& inside_may
				&& (inside_open || level <= inside.depth)
				&& (self.has_inside.ungrouped
					|| ((change.groups | below.unwrap_or(u32::MAX)) & self.has_inside.groups) != 0);
			let beside_here = beside_may
				&& self.has_beside.reaches(level)
				&& (level == 0
					|| self.has_beside.ungrouped
					|| ((change.groups | below.unwrap_or(u32::MAX)) & self.has_beside.groups) != 0);
			if !inside_here && !beside_here {
				if !(inside_open || level <= inside.depth || self.has_beside.reaches(level)) {
					break;
				}
				if level > 0 && below.is_some() {
					break;
				}
			}
			if inside_here {
				let mut seen = 0u8;
				self
					.has_inside
					.each_matching(nodes, &nodes[x], change.states, |anchor, meets| {
						if !((seen & anchor.seen_bit()) == 0
							&& anchor.reaches(level)
							&& (anchor.group == 0
								|| ((change.groups | below.unwrap_or(u32::MAX)) & anchor.group) != 0))
							|| !meets(anchor)
						{
							return;
						}
						if self.heeds(doc, node, anchor, change, false, &mut below) {
							anchor.mark(&cx, x, &mut seen, out);
						}
					});
			}
			let parent = nodes[x].parent;
			let mut run_beside = beside_here
				&& parent.is_some_and(|p| {
					nodes[p].children.len() > 1 && self.has_beside.may_anchor_children(nodes, &nodes[p])
				});
			if run_beside
				&& level > 0
				&& change.subtree
				&& below.is_none()
				&& !self.has_beside.ungrouped
				&& (change.groups & self.has_beside.groups) == 0
			{
				let b = *below.get_or_insert_with(|| self.has_args.below(doc, node));
				run_beside = (b & self.has_beside.groups) != 0;
			}
			if run_beside && let Some(parent) = parent {
				// The siblings `x` is within `span` `+` steps of; with a
				// matching `~` anchor or positional test, every earlier one.
				let far = self.has_beside.far_may_apply(
					doc,
					&self.has_args,
					node,
					change,
					level,
					leaf,
					&mut below,
				);
				let near = if self.has_beside.positional || far {
					usize::MAX
				} else {
					self.has_beside.span
				};
				let siblings = nodes[parent].children.as_slice();
				let index = if near == 0 {
					None
				} else {
					change
						.index
						.filter(|&i| level == 0 && siblings.get(i) == Some(&x))
						.or_else(|| {
							if !(level == 0 && self.has_beside.positional) && siblings.first() == Some(&x)
							{
								None
							} else {
								sibling_index(nodes, siblings, x)
							}
						})
				};
				if let Some(i) = index {
					let mut following = None;
					let earlier = siblings[..i].iter().rev().filter(element).take(near);
					for (steps, &sibling) in earlier.enumerate() {
						#[cfg(test)]
						HAS_SIBLINGS_TESTED.update(|tested| tested + 1);
						let mut seen = 0u8;
						self.has_beside.each_matching(
							nodes,
							&nodes[sibling],
							change.states,
							|anchor, meets| {
								if !((seen & anchor.seen_bit()) == 0
									&& anchor.reaches(level)
									&& (anchor.positional || (far && anchor.far) || steps < anchor.span)
									&& ((level == 0 && change.subtree && (!anchor.far || anchor.span > 1))
										|| anchor.group == 0
										|| ((change.groups | below.unwrap_or(u32::MAX)) & anchor.group) != 0))
									|| !meets(anchor)
								{
									return;
								}
								if level == 0
									&& change.index == Some(i)
									&& let Some(test) = &anchor.swap
								{
									// In either the post-insertion or pre-removal list,
									// the changed element and the one after it are the
									// two possible next siblings of the anchor.
									let next = *following.get_or_insert_with(|| {
										siblings[i + 1..].iter().find(element).copied()
									});
									if test.matches(&cx, Some(node)) == test.matches(&cx, next) {
										return;
									}
								}
								let shifts = level == 0 && (!anchor.far || anchor.span > 1);
								if self.heeds(doc, node, anchor, change, shifts, &mut below) {
									anchor.mark(&cx, sibling, &mut seen, out);
								}
							},
						);
					}
					if level == 0 && self.has_beside.positional {
						for &sibling in siblings[i + 1..].iter().filter(element) {
							let mut seen = 0u8;
							self.has_beside.each_matching(
								nodes,
								&nodes[sibling],
								change.states,
								|anchor, meets| {
									if (seen & anchor.seen_bit()) != 0
										|| !anchor.reaches(level)
										|| !anchor.positional
										|| !meets(anchor)
									{
										return;
									}
									anchor.mark(&cx, sibling, &mut seen, out);
								},
							);
						}
					}
				}
			}
			level += 1;
			at = parent;
		}
	}

	/// Records that the last compound of selector prefix `parts` (the
	/// subject's, or an `ancestor`'s) tests its element's place among its
	/// siblings, when it does.
	fn record_placed(&mut self, parts: &[(Combinator, CompiledCompound)], ancestor: bool) {
		let tests = parts[parts.len() - 1].1.placement();
		if !tests.any() {
			return;
		}
		self.placed = self.placed.with(tests);
		let prefix = Prefix::new(parts, &mut self.bloom_values);
		self
			.prefixes
			.file(SiblingPrefix { prefix, tests, adjacent: false, ancestor });
	}

	/// Records that the last compound of selector prefix `parts` (the
	/// subject's, or an `ancestor`'s) ends a run of sibling steps holding a
	/// `~` ([`follows_any`]): the siblings before its element decide its
	/// match, as does what the run's compounds test of their own place.
	fn record_following(&mut self, parts: &[(Combinator, CompiledCompound)], ancestor: bool) {
		let mut tests = Placement { before: true, ..Placement::default() };
		for (i, (link, _)) in parts.iter().enumerate().rev() {
			if i == 0 || !link.is_sibling() {
				break;
			}
			tests = tests.with(parts[i - 1].1.placement());
		}
		self.placed = self.placed.with(tests);
		let prefix = Prefix::new(parts, &mut self.bloom_values);
		self
			.prefixes
			.file(SiblingPrefix { prefix, tests, adjacent: false, ancestor });
	}

	/// Records that the last compound of selector prefix `parts` follows a
	/// `+` step, keeping its ancestor context even for subjects.
	fn record_adjacent(&mut self, parts: &[(Combinator, CompiledCompound)], ancestor: bool) {
		self.adjacent = true;
		self.prefixes.file(SiblingPrefix {
			prefix: Prefix::new(parts, &mut self.bloom_values),
			tests: Placement::default(),
			adjacent: true,
			ancestor,
		});
	}

	/// What a change among `node`'s siblings can change: whether `node`
	/// itself may match differently (a selector tests the subject's
	/// position as `placement` says it changed, follows a `~` step while
	/// the siblings before `node` changed, or follows a `+` step while
	/// `adjacent`: `node`'s previous sibling changed) and whether its
	/// descendants may (the same, tested on an ancestor), each on a compound
	/// that, pseudo-classes aside, matches `node`. `bloom` holds `node`'s
	/// ancestors.
	///
	/// Nothing is tested when no selector tests what changed; otherwise only
	/// the prefixes filed under `node`'s or its parent's required features
	/// are.
	pub(super) fn sibling_change(
		&self,
		doc: &Document,
		node: NodeId,
		placement: Placement,
		adjacent: bool,
		bloom: &Bloom,
	) -> (bool, bool) {
		if !(placement.concerns(self.placed) || (adjacent && self.adjacent)) {
			return (false, false);
		}
		let mut own = false;
		let mut below = false;
		let cx = MatchCx::new(doc);
		self.prefixes.each(&doc.nodes, &doc.nodes[node], |list| {
			if own && below {
				return;
			}
			for entry in list {
				let seen = if entry.ancestor { below } else { own };
				let concerned = placement.concerns(entry.tests) || (adjacent && entry.adjacent);
				if seen || !concerned || !entry.prefix.matches(&cx, node, bloom) {
					continue;
				}
				if entry.ancestor {
					below = true;
				} else {
					own = true;
				}
				if own && below {
					break;
				}
			}
		});
		(own, below)
	}
}

/// `parts` (a selector prefix) relaxed for
/// [`AncestorDeps::sibling_change`]: each compound [`CompiledCompound::relaxed`],
/// and each compound tested on a previous sibling (`X + Y`, `X ~ Y`)
/// dropped, `Y` taking `X`'s link to what came before (siblings share their
/// ancestors). So `.log > * + *` becomes `.log > *`.
fn relaxed_prefix(
	parts: &[(Combinator, CompiledCompound)],
) -> Box<[(Combinator, CompiledCompound)]> {
	let mut out: Vec<(Combinator, CompiledCompound)> = Vec::with_capacity(parts.len());
	for (combinator, compound) in parts {
		let compiled = compound.clone().relaxed();
		let link = if combinator.is_sibling() {
			out.pop().map_or(*combinator, |(link, _)| link)
		} else {
			*combinator
		};
		out.push((link, compiled));
	}
	out.into_boxed_slice()
}

impl CompiledSelector {
	/// Compiles `selector` without recording invalidation dependencies; callers
	/// that register a rule into [`Styles`] record them through
	/// [`Self::record_deps`].
	pub(super) fn new(selector: &Selector) -> Self {
		let parts: Box<[(Combinator, CompiledCompound)]> = selector
			.parts
			.iter()
			.map(|(combinator, compound)| (*combinator, CompiledCompound::new(compound)))
			.collect();
		Self { parts, pseudo_element: selector.pseudo_element, specificity: selector.specificity }
	}

	/// Records this compiled selector's invalidation dependencies into `deps`.
	/// A `:scope` in it is one of `roots`, those of the rule's `@scope`: a
	/// feature it tests changes nothing on other elements.
	pub(super) fn record_deps(&self, roots: &[Self], deps: &mut AncestorDeps) {
		for (_, compiled) in &self.parts {
			compiled.record_names(compiled, deps);
			compiled.each_state(&Relaxed::default(), &mut |i, source| {
				deps.grown.any |= deps.state_compounds[i].insert(source);
			});
		}
		let scope = if self.parts.iter().any(|(_, c)| c.has_context_pseudo()) {
			ScopeTests::new(roots)
		} else {
			ScopeTests::default()
		};
		Self::record_path(&self.parts, self.parts.len(), &scope, deps);
	}

	/// Records how changes to this scope boundary can affect `subject`.
	/// Both selectors already registered their own dependencies.
	pub(super) fn record_boundary(&self, subject: &Self, deps: &mut AncestorDeps) {
		// For a simple root joined by a descendant step, only the root's
		// descendant entries are new. Sibling and position tests index the
		// complete prefix, so they still need the joined path.
		if let [(_, root)] = &*self.parts
			&& root.pseudo.is_empty()
			&& subject.parts[0].0 == Combinator::Descendant
			&& !subject
				.parts
				.iter()
				.any(|(link, c)| link.is_sibling() || c.placement().any())
		{
			if !root.never && !deps.covers_boundary(root) && !subject.never_matches() {
				let below = deps.intern(&subject.parts, &ScopeTests::default());
				let below = below.as_ref().map(|s| (s, 0));
				root.record_descendants(&Relaxed::default(), below, deps, true);
			}
			return;
		}
		let path = [self.parts.as_ref(), subject.parts.as_ref()].concat();
		// Descendant entries entirely within the subject use the same
		// compound and suffix as before the join. The other dependency
		// passes still see the full path, including the boundary prefix.
		Self::record_path(&path, self.parts.len(), &ScopeTests::default(), deps);
	}

	/// Records what a change to the elements of path `parts` invalidates,
	/// its first `new_ancestors` compounds as ancestors. An element `:scope`
	/// matches passes `scope`.
	fn record_path(
		parts: &[(Combinator, CompiledCompound)],
		new_ancestors: usize,
		scope: &ScopeTests,
		deps: &mut AncestorDeps,
	) {
		let last = parts.len().saturating_sub(1);
		// Descendant invalidation sets: every compound linked to its successor
		// by a child or descendant step is an ancestor of the subject (the
		// successor being the subject, an ancestor of it or a sibling of one).
		// Compounds before a `+` or `~` are siblings: the sibling signatures
		// cover them.
		let ancestors = new_ancestors.min(last);
		if ancestors > 0 && !parts.iter().any(|(_, c)| c.never) {
			for i in 0..ancestors {
				if !parts[i + 1].0.is_sibling() {
					let subject = deps.intern(&parts[i + 1..], scope);
					let compound = &parts[i].1;
					let anywhere = Relaxed::default();
					let outer = if compound.pseudo.contains(&CompiledPseudo::Scope) {
						&scope.filter
					} else {
						&anywhere
					};
					// Compounds past `new_ancestors` are a scoped selector's
					// own, not tied to the boundary before them.
					let subject = subject.as_ref().map(|s| (s, new_ancestors - (i + 1)));
					compound.record_descendants(outer, subject, deps, true);
				}
			}
		}
		for (i, (combinator, compound)) in parts.iter().enumerate() {
			if combinator.is_sibling() && i > 0 {
				parts[i - 1].1.record_sibling(deps);
			}
			if compound.pseudo.is_empty() {
				continue;
			}
			let parent = (i > 0 && *combinator == Combinator::Child).then(|| &parts[i - 1].1);
			compound.record_empty(&Relaxed::default(), parent, &mut deps.empty);
			compound.record_of_filters(deps);
			if !compound.never {
				compound.record_contexts(i == last, deps);
				let impact = HasImpact::of(compound, &parts[i + 1..], true);
				let parent_attr = parent.and_then(PrefixIndex::attr_key);
				compound.record_has(&Relaxed::default(), parent_attr, &impact, deps);
			}
		}
		// Compounds whose element's match depends on its siblings: the
		// subject and the ancestor ones (a compound before a `+` or `~` only
		// decides its successor's match, recorded as that one's).
		let mut ancestor = true;
		for i in (0..=last).rev() {
			if i < last && parts[i + 1].0.is_sibling() {
				ancestor = false;
			}
			if i < last && !ancestor {
				continue;
			}
			// Contexts inside its `:is()`s are `record_contexts`'.
			deps.record_placed(&parts[..=i], i < last);
			if i > 0 && parts[i].0.is_sibling() {
				if follows_any(&parts[..=i]) {
					deps.record_following(&parts[..=i], i < last);
				} else {
					deps.record_adjacent(&parts[..=i], i < last);
				}
			}
		}
	}

	/// Whether no element can ever match (unknown type selector somewhere).
	pub(super) fn never_matches(&self) -> bool {
		self.parts.iter().any(|(_, c)| c.never)
	}

	/// Where the rule index files the selector so that an element tests only
	/// the selectors it may match: by its subject compound's keys (one of
	/// which every element it matches has; a subject keyed only through
	/// `:is()`, as `:is(h1, h2)`, by each alternative's), else, when the
	/// subject is universal and a child (`.row > *`), by its parent's.
	/// Also returns the subject's required state and whether the filing
	/// proves everything else about it.
	pub(super) fn filing(&self, roots: &[Self]) -> (Filing, ElementState, bool) {
		let mut keys = SmallVec::new();
		let filing = match &*self.parts {
			[.., (_, subject)] if subject.rule_buckets(&mut keys, roots) => Filing::Subject(keys),
			[.., (_, parent), (Combinator::Child, _)] if parent.rule_buckets(&mut keys, roots) => {
				Filing::Parent(keys)
			},
			_ => Filing::Universal,
		};
		let (_, subject) = &self.parts[self.parts.len() - 1];
		let proven = subject.proven_after_filing(matches!(filing, Filing::Subject(_)));
		(filing, subject.state, proven)
	}

	/// The bloom hashes the selector's ancestor compounds require.
	pub(super) fn ancestor_filter(&self, values: &mut BloomValues) -> AncestorFilter {
		AncestorFilter::of(&self.parts, values)
	}

	/// Whether the selector uses `:first-child` / `:last-child` /
	/// `:only-child` anywhere (tracked through the first/last element child).
	pub(super) fn uses_position(&self) -> bool {
		self
			.parts
			.iter()
			.any(|(_, c)| c.uses(&CompiledPseudo::is_edge))
	}

	/// Whether the selector uses an index-based structural pseudo-class
	/// (`:nth-*`, `:*-of-type`) or a sibling combinator (`+`, `~`): any
	/// sibling change can affect it.
	pub(super) fn uses_siblings(&self) -> bool {
		self.parts.iter().any(|(combinator, c)| {
			combinator.is_sibling() || c.uses(&CompiledPseudo::is_indexed) || c.links_siblings()
		})
	}

	/// Whether the selector crosses a component boundary with `::part()`.
	pub(super) fn uses_part(&self) -> bool {
		self.parts.iter().any(|(link, _)| *link == Combinator::Part)
	}

	/// Whether the selector uses `:has()` anywhere, including inside `:is()`,
	/// `:not()`, or `:nth-child(... of ...)`.
	pub(super) fn uses_has(&self) -> bool {
		self.parts.iter().any(|(_, c)| c.uses_has())
	}

	/// Whether this selector has only a single compound (no combinators).
	#[inline]
	pub(super) const fn is_single(&self) -> bool {
		self.parts.len() == 1
	}

	/// Matches an indexed candidate, reusing any subject proof.
	pub(super) fn matches_candidate(&self, doc: &Document, id: NodeId, proven: bool) -> bool {
		SelectorMatcher(MatchCx::new(doc)).matches(&self.parts, id, SelectorScope::Document, proven)
	}

	pub(super) fn exposes_part(&self) -> bool {
		self
			.parts
			.last()
			.is_some_and(|(link, _)| *link == Combinator::Part)
	}

	pub(super) fn matches_in_scope(
		&self,
		doc: &Document,
		node: NodeId,
		scope: Option<NodeId>,
		host: Option<NodeId>,
	) -> bool {
		SelectorMatcher(MatchCx { doc, scope, host }).matches(
			&self.parts,
			node,
			SelectorScope::Document,
			false,
		)
	}

	/// Whether element `node` matches.
	pub(super) fn matches(&self, doc: &Document, node: NodeId) -> bool {
		self.matches_candidate(doc, node, false)
	}
}

impl CompiledCompound {
	/// Interns a compound's names.
	fn new(compound: &Compound) -> Self {
		let (tag, never) = match &compound.tag {
			Some(name) => Tag::from_name(name).map_or((None, true), |t| (Some(t), false)),
			None => (None, false),
		};
		let pseudo: SmallVec<[CompiledPseudo; 1]> = compound
			.pseudo
			.iter()
			.filter_map(CompiledPseudo::new)
			.collect();
		let mut state = ElementState::default();
		for p in &pseudo {
			if let CompiledPseudo::State(s) = p {
				state.set(*s, true);
			}
		}
		Self {
			tag,
			never,
			id: compound.id.clone(),
			classes: compound.classes.iter().map(|c| Atom::new(c)).collect(),
			attrs: compound
				.attrs
				.iter()
				.cloned()
				.chain(compound.pseudo.iter().filter_map(presence_attr))
				.map(|a| (Atom::new(&a.name), a))
				.collect(),
			state,
			pseudo,
		}
	}

	/// The compound without the pseudo-classes that test more than an
	/// element's own tag, id, classes and attributes. An `:is()` / `:where()`
	/// list keeps each alternative's own compound relaxed alike; a `:not()`
	/// list is kept only when every alternative is already static and local.
	/// Relaxing a negated predicate would wrongly exclude elements.
	fn relaxed(self) -> Self {
		let pseudo = self
			.pseudo
			.into_iter()
			.filter_map(|p| match p {
				CompiledPseudo::Is(list) => Some(CompiledPseudo::Is(
					list
						.iter()
						.map(|alt| {
							Alternative(Box::new([(Combinator::Descendant, alt.own().clone().relaxed())]))
						})
						.collect(),
				)),
				CompiledPseudo::Not(list)
					if list.iter().all(|alt| {
						alt.0.len() == 1
							&& alt.own().plain()
							&& !alt.own().uses(&|p| matches!(p, CompiledPseudo::State(_)))
					}) =>
				{
					Some(CompiledPseudo::Not(list))
				},
				_ => None,
			})
			.collect();
		Self { state: ElementState::default(), pseudo, ..self }
	}

	/// Whether this compound (including nested selector lists) tests
	/// `:scope` or `:host`, which depend on a rule's scope/host context.
	fn has_context_pseudo(&self) -> bool {
		self.pseudo.iter().any(|p| match p {
			CompiledPseudo::Scope | CompiledPseudo::Host => true,
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => list
				.iter()
				.flat_map(Alternative::compounds)
				.any(Self::has_context_pseudo),
			CompiledPseudo::Has(list) => list
				.iter()
				.flat_map(|r| r.parts.iter().map(|(_, c)| c))
				.any(Self::has_context_pseudo),
			CompiledPseudo::NthChild { of: Some(list), .. } => {
				list.iter().any(Self::has_context_pseudo)
			},
			_ => false,
		})
	}

	/// Over-approximates this compound for context-free invalidation
	/// matching: `:scope` becomes what `scope` knows of its roots, `:host`
	/// is dropped. Negated, `:has()` and `of S` predicates that mention them
	/// are dropped wholesale so stripping cannot invert a negation into
	/// under-invalidation.
	fn without_context_pseudos(&self, scope: &ScopeTests) -> Self {
		let pseudo = self
			.pseudo
			.iter()
			.filter_map(|p| match p {
				CompiledPseudo::Scope => scope.root.clone(),
				CompiledPseudo::Host => None,
				CompiledPseudo::Is(list) => Some(CompiledPseudo::Is(
					list
						.iter()
						.map(|alt| {
							Alternative(
								alt.0
									.iter()
									.map(|(link, c)| (*link, c.without_context_pseudos(scope)))
									.collect(),
							)
						})
						.collect(),
				)),
				CompiledPseudo::Not(list)
					if list
						.iter()
						.flat_map(Alternative::compounds)
						.any(Self::has_context_pseudo) =>
				{
					None
				},
				CompiledPseudo::Has(list)
					if list
						.iter()
						.flat_map(|r| r.parts.iter().map(|(_, c)| c))
						.any(Self::has_context_pseudo) =>
				{
					None
				},
				CompiledPseudo::NthChild { of: Some(list), .. }
					if list.iter().any(Self::has_context_pseudo) =>
				{
					None
				},
				other => Some(other.clone()),
			})
			.collect();
		Self { pseudo, ..self.clone() }
	}

	/// Whether one of this compound's `:is()` / `:not()` alternatives (nested
	/// ones included) has a `+` or `~` step.
	fn links_siblings(&self) -> bool {
		self.pseudo.iter().any(|p| match p {
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => list.iter().any(|alt| {
				alt.0.iter().skip(1).any(|(link, _)| link.is_sibling())
					|| alt.compounds().any(Self::links_siblings)
			}),
			_ => false,
		})
	}

	/// Records the context compounds of this compound's `:is()` / `:not()`
	/// alternatives (nested ones included): [`Alternative::record_context`],
	/// `subject` telling whether this compound is its selector's subject.
	fn record_contexts(&self, subject: bool, deps: &mut AncestorDeps) {
		for pseudo in &self.pseudo {
			if let CompiledPseudo::Not(list) | CompiledPseudo::Is(list) = pseudo {
				for alt in list.iter().filter(|alt| !alt.never()) {
					alt.record_context(subject, deps);
					alt.own().record_contexts(subject, deps);
				}
			}
		}
	}

	/// Records the `:has()`s of this compound and of its `:is()` / `:not()`
	/// alternatives' own compounds (with `outer`, a nested compound's host's
	/// requirements) as anchored at the element it matches, a flip
	/// re-matching what `impact` says. Those of its `of S` filters anchor at
	/// siblings: a flip re-matches everything below the parent.
	fn record_has(
		&self,
		outer: &Relaxed,
		parent_attr: Option<Atom>,
		impact: &HasImpact,
		deps: &mut AncestorDeps,
	) {
		if self.never || self.pseudo.is_empty() {
			return;
		}
		let relaxed = outer.with(self);
		// Every anchor nested on this element shares its positive :is()
		// constraints, including a :has() nested inside :not(). Keep the fallback
		// if even one possible alternative has no key.
		if relaxed.tag.is_none()
			&& relaxed.classes.is_empty()
			&& relaxed.attrs.is_empty()
			&& let Some(list) = self.pseudo.iter().find_map(|p| match p {
				CompiledPseudo::Is(list) if list.iter().all(|a| a.never() || a.own().named()) => {
					Some(list)
				},
				_ => None,
			}) {
			for alt in list.iter().filter(|a| !a.never()) {
				self.record_has(&relaxed.with(alt.own()), parent_attr, impact, deps);
			}
			return;
		}
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::Has(list) => {
					for rel in list.iter().filter(|rel| !rel.never()) {
						deps.add_has(rel, relaxed.clone(), parent_attr, impact);
					}
				},
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					list
						.iter()
						.for_each(|alt| alt.own().record_has(&relaxed, parent_attr, impact, deps));
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list.iter().for_each(|c| {
						c.record_has(&Relaxed::default(), None, &HasImpact::Siblings, deps);
					});
				},
				_ => {},
			}
		}
	}

	/// Records, for a compound of a `:has()` argument, the context compounds
	/// of its `:is()` / `:not()` alternatives (nested ones and those in `of S`
	/// filters included) as [`AncestorDeps::has_contexts`], with what they
	/// test.
	fn record_has_contexts(&self, deps: &mut AncestorDeps) {
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					for alt in list.iter().filter(|alt| !alt.never()) {
						let last = alt.0.len() - 1;
						for (_, context) in &alt.0[..last] {
							deps.has_contexts.insert(Relaxed::default().with(context));
							context.record_has_context_features(deps);
							context.each_state(&Relaxed::default(), &mut |i, source| {
								deps.has_context_states |= deps.has_states.intern(i, source);
							});
						}
						alt.compounds().for_each(|c| c.record_has_contexts(deps));
					}
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list.iter().for_each(|c| c.record_has_contexts(deps));
				},
				_ => {},
			}
		}
	}

	/// Records every class, attribute, or non-local pseudo-class tested by a
	/// `:has()` context compound so unrelated in-place feature edits skip
	/// [`HasReach::Siblings`].
	fn record_has_context_features(&self, deps: &mut AncestorDeps) {
		deps
			.has_context_classes
			.extend(self.classes.iter().copied());
		deps
			.has_context_attrs
			.extend(self.attrs.iter().map(|(name, _)| *name));
		if self.id.is_some() {
			deps.has_context_attrs.insert(Atom::ID);
		}
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::State(_) => {},
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					for alt in list {
						if alt.0.len() > 1 {
							deps.has_context_structural = true;
						}
						alt.compounds()
							.for_each(|c| c.record_has_context_features(deps));
					}
				},
				_ => deps.has_context_structural = true,
			}
		}
	}

	/// Whether one of its `:is()` / `:not()` alternatives (nested ones and
	/// those in `of S` filters included) has an ancestor context. A sibling
	/// context is at the same depth as its subject.
	fn nests_ancestor_contexts(&self) -> bool {
		self.pseudo.iter().any(|p| match p {
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => list.iter().any(|alt| {
				alt.0.iter().skip(1).any(|(link, _)| !link.is_sibling())
					|| alt.compounds().any(Self::nests_ancestor_contexts)
			}),
			CompiledPseudo::NthChild { of: Some(list), .. } => {
				list.iter().any(Self::nests_ancestor_contexts)
			},
			_ => false,
		})
	}

	/// Whether the compound only matches elements carrying a tag, id, class
	/// or attribute it names: itself, or every alternative of one of its
	/// `:is()` lists (`.on>:is(.head,.body)`). A compound that is not keyed
	/// (`*`, `:not(.x)`, `:hover`) may match any element: unless `>` steps
	/// tie it to a keyed compound or to the element that changed, a change
	/// it depends on re-matches a whole subtree rather than testing it
	/// ([`AncestorDeps::intern`]).
	fn keyed(&self) -> bool {
		self.never
			|| self.tag.is_some()
			|| self.id.is_some()
			|| !self.classes.is_empty()
			|| !self.attrs.is_empty()
			|| self.pseudo.iter().any(|p| match p {
				CompiledPseudo::Is(list) => list.iter().all(|alt| alt.own().keyed()),
				_ => false,
			})
	}

	/// A subject with only state flags and at most one tag, id, class,
	/// `:root`, exact case-sensitive `[name=value]`, or presence `[name]`
	/// test needs no compound match: when that test is present, its own
	/// bucket must have supplied the candidate. A parent bucket proves
	/// nothing about the subject. `:is()` alternatives keep testing (the
	/// key may be just one test of an alternative).
	fn proven_after_filing(&self, own_bucket: bool) -> bool {
		if self.never {
			return false;
		}
		let mut keys =
			self.classes.len() + usize::from(self.tag.is_some()) + usize::from(self.id.is_some());
		match self.attrs.as_slice() {
			[] => {},
			[(_, a)]
				if a.op == css::AttrOp::Exists
					|| (a.op == css::AttrOp::Equals && !a.case_insensitive) =>
			{
				keys += 1;
			},
			_ => return false,
		}
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::State(_) => {},
				CompiledPseudo::Root => keys += 1,
				_ => return false,
			}
		}
		keys <= usize::from(own_bucket)
	}

	/// `:scope` itself must match one of the scope's root selectors. File
	/// `:scope` and `:scope > *` under those keys rather than resolving the
	/// enclosing scope on every descendant. The keys don't prove the match:
	/// nested scopes, limits and the rest of the selector still apply.
	fn rule_buckets(&self, out: &mut SmallVec<[BucketKey; 2]>, roots: &[CompiledSelector]) -> bool {
		if self.buckets(out, None) {
			return true;
		}
		if roots.is_empty() || !self.pseudo.contains(&CompiledPseudo::Scope) {
			return false;
		}
		for root in roots.iter().filter(|root| !root.never_matches()) {
			let (_, subject) = root.parts.last().expect("a selector has a subject");
			if !subject.buckets(out, None) {
				// One unkeyed alternative can introduce the scope anywhere.
				out.clear();
				return false;
			}
		}
		true
	}

	/// Pushes onto `out` (once each) the index buckets of the elements this
	/// compound matches: its most selective key, `:root`'s, or else the
	/// buckets of every alternative of an `:is()` they all have (one that can
	/// match nothing has none). False, leaving `out` as it was, when it may
	/// match any element. For attribute invalidation `except` is the attribute
	/// being changed: no requirement on its presence or value is stable.
	fn buckets(&self, out: &mut SmallVec<[BucketKey; 2]>, except: Option<Atom>) -> bool {
		let value = self.attrs.iter().find(|(name, a)| {
			Some(*name) != except && a.op == css::AttrOp::Equals && !a.case_insensitive
		});
		let key = if let Some(id) = &self.id
			&& except != Some(Atom::ID)
		{
			BucketKey::Id(id.as_str().into())
		} else if let Some((name, a)) = value {
			BucketKey::Value(*name, a.value.as_str().into())
		} else if let Some(&class) = self.classes.first() {
			BucketKey::Class(class)
		} else if let Some(tag) = self.tag {
			BucketKey::Tag(tag)
		} else if let Some((name, _)) = self.attrs.iter().find(|(name, _)| Some(*name) != except) {
			BucketKey::Attr(*name)
		} else if self.pseudo.contains(&CompiledPseudo::Root) {
			BucketKey::Root
		} else {
			return self.pseudo.iter().any(|p| {
				let CompiledPseudo::Is(list) = p else {
					return false;
				};
				let start = out.len();
				let mut alts = list.iter().filter(|alt| !alt.never()).peekable();
				if alts.peek().is_none() || !alts.all(|alt| alt.own().buckets(out, except)) {
					out.truncate(start);
					return false;
				}
				true
			});
		};
		if !out.contains(&key) {
			out.push(key);
		}
		true
	}

	/// Files the inputs a change may flip. An alternative's own compound
	/// tests its host: either's other requirements can rule an element out.
	/// Context compounds, relative arguments and `of S` filters may test a
	/// different element and must not require anything of the outer host.
	fn record_names(&self, host: &Self, deps: &mut AncestorDeps) {
		for &class in &self.classes {
			deps.grown.any |= deps.classes.insert(class);
		}
		let id = self.id.is_some().then_some(Atom::ID);
		for name in self.attrs.iter().map(|(name, _)| *name).chain(id) {
			let guards = deps
				.selector_attrs
				.entry(name)
				.or_insert_with(|| Some(SmallVec::new()));
			let before = guards.as_ref().map(SmallVec::len);
			if let Some(keys) = guards
				&& !host.buckets(keys, Some(name))
				&& (std::ptr::eq(host, self) || !self.buckets(keys, Some(name)))
			{
				*guards = None;
			}
			deps.grown.any |= guards.as_ref().map(SmallVec::len) != before;
		}
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					for alt in list {
						for (_, c) in &alt.0[..alt.0.len() - 1] {
							c.record_names(c, deps);
						}
						alt.own().record_names(host, deps);
					}
				},
				CompiledPseudo::Has(list) => {
					list
						.iter()
						.flat_map(Relative::compounds)
						.for_each(|c| c.record_names(c, deps));
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list.iter().for_each(|c| c.record_names(c, deps));
				},
				_ => {},
			}
		}
	}

	/// Record the requirements of the element whose content `:empty` tests.
	/// An alternative's subject is its host; a context, relative-selector
	/// compound, or `of S` filter can test a different element.
	fn record_empty(&self, outer: &Relaxed, parent: Option<&Self>, tests: &mut EmptyTests) {
		if self.never || self.pseudo.is_empty() {
			return;
		}
		let own = outer.with(self);
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::Empty => self.each_alternative(&own, |source| {
					if source == Relaxed::default()
						&& let Some(parent) = parent
					{
						parent.each_alternative(&Relaxed::default().with(parent), |p| {
							tests.parents.insert(p);
						});
					} else {
						tests.subjects.insert(source);
					}
				}),
				CompiledPseudo::Is(list) | CompiledPseudo::Not(list) => {
					for alt in list.iter().filter(|a| !a.never()) {
						for (_, context) in &alt.0[..alt.0.len() - 1] {
							context.record_empty(&Relaxed::default(), None, tests);
						}
						alt.own().record_empty(&own, parent, tests);
					}
				},
				CompiledPseudo::Has(list) => {
					for c in list.iter().flat_map(Relative::compounds) {
						c.record_empty(&Relaxed::default(), None, tests);
					}
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					for c in list {
						c.record_empty(&Relaxed::default(), None, tests);
					}
				},
				_ => {},
			}
		}
	}

	/// A match also meets one alternative of its first positive `:is()` or
	/// `:where()`. A negation never adds positive requirements.
	fn each_alternative(&self, own: &Relaxed, mut visit: impl FnMut(Relaxed)) {
		if let Some(list) = self.pseudo.iter().find_map(|p| match p {
			CompiledPseudo::Is(list) => Some(list),
			_ => None,
		}) {
			for alt in list.iter().filter(|alt| !alt.never()) {
				visit(own.with(alt.own()));
			}
		} else {
			visit(own.clone());
		}
	}

	/// Visits state tests with the requirements on the element whose flag
	/// flips. Alternatives' own compounds share their host's requirements;
	/// context compounds and `of S` filters test other elements. A `:has()`
	/// argument has its own invalidation target and is registered separately.
	fn each_state(&self, outer: &Relaxed, visit: &mut impl FnMut(usize, Relaxed)) {
		if self.never || self.pseudo.is_empty() {
			return;
		}
		let relaxed = outer.with(self);
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::State(state) => {
					let Some(i) = state_index(*state) else {
						continue;
					};
					self.each_alternative(&relaxed, |source| visit(i, source));
				},
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					for alt in list.iter().filter(|alt| !alt.never()) {
						for (_, context) in &alt.0[..alt.0.len() - 1] {
							context.each_state(&Relaxed::default(), visit);
						}
						alt.own().each_state(&relaxed, visit);
					}
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list
						.iter()
						.for_each(|c| c.each_state(&Relaxed::default(), visit));
				},
				_ => {},
			}
		}
	}

	/// Records the descendant invalidation entries of this ancestor compound
	/// (or a nested compound, with its host's requirements `outer`): one per
	/// class, attribute and state flag it tests, filtered by its tag and
	/// classes, invalidating `subject`. `own` tells whether the compound is
	/// tested on the ancestor itself rather than, as an `of S` filter, on its
	/// siblings: a `:has()` it holds is then tested there for a flip
	/// ([`AncestorDeps::has_results`]).
	fn record_descendants(
		&self,
		outer: &Relaxed,
		subject: Option<(&Subject, usize)>,
		deps: &mut AncestorDeps,
		own: bool,
	) {
		let relaxed = outer.with(self);
		for &class in &self.classes {
			deps.add_descendant(DescendantKey::Class(class), relaxed.without(class), subject);
		}
		for (name, _) in &self.attrs {
			deps.add_descendant(DescendantKey::Attr(*name), relaxed.without_attr(*name), subject);
		}
		if self.id.is_some() {
			deps.add_descendant(
				DescendantKey::Attr(Atom::ID),
				relaxed.without_attr(Atom::ID),
				subject,
			);
		}
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::State(state) => {
					if let Some(i) = state_index(*state) {
						deps.add_descendant(DescendantKey::State(i), relaxed.clone(), subject);
					}
				},
				CompiledPseudo::Has(_) => {
					deps.add_has_descendant(self, own, relaxed.clone(), subject);
				},
				// The context compounds are recorded by `record_contexts`.
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					list
						.iter()
						.for_each(|alt| alt.own().record_descendants(&relaxed, subject, deps, own));
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list
						.iter()
						.for_each(|c| c.record_descendants(&relaxed, subject, deps, false));
				},
				_ => {},
			}
		}
	}

	/// Records the features this compound can test on a sibling.
	fn record_sibling(&self, deps: &mut AncestorDeps) {
		self.each_state(&Relaxed::default(), &mut |i, source| {
			deps.sibling_states.set(STATES[i], true);
			deps.grown.siblings |= deps.sibling_state_tests[i].insert(source);
		});
		self.record_sibling_names(deps);
	}

	/// Adds every class and attribute tested here to the sibling signature.
	fn record_sibling_names(&self, deps: &mut AncestorDeps) {
		for &class in &self.classes {
			deps.grown.siblings |= deps.sibling_classes.insert(class);
		}
		let id = self.id.is_some().then_some(Atom::ID);
		for name in self.attrs.iter().map(|(name, _)| *name).chain(id) {
			deps.grown.siblings |= deps.sibling_attrs.insert(name);
		}
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					list
						.iter()
						.flat_map(Alternative::compounds)
						.for_each(|c| c.record_sibling_names(deps));
				},
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list.iter().for_each(|c| c.record_sibling_names(deps));
				},
				_ => {},
			}
		}
	}

	/// Records the `:nth-child(… of S)` filters in this compound (nested
	/// ones included) as tested on siblings.
	fn record_of_filters(&self, deps: &mut AncestorDeps) {
		for pseudo in &self.pseudo {
			match pseudo {
				CompiledPseudo::NthChild { of: Some(list), .. } => {
					list.iter().for_each(|c| c.record_sibling(deps));
				},
				CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
					list
						.iter()
						.flat_map(Alternative::compounds)
						.for_each(|c| c.record_of_filters(deps));
				},
				_ => {},
			}
		}
	}

	/// Whether the compound tests nothing but its own element's features
	/// and state: no pseudo-class but state flags and `:is()` / `:not()` of
	/// such compounds alone (no context compound).
	fn plain(&self) -> bool {
		self.pseudo.iter().all(|p| match p {
			CompiledPseudo::State(_) => true,
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
				list.iter().all(|alt| alt.0.len() == 1 && alt.own().plain())
			},
			_ => false,
		})
	}

	/// Whether the compound itself names a tag, id, class or attribute its
	/// elements have.
	fn named(&self) -> bool {
		self.tag.is_some() || self.id.is_some() || !self.classes.is_empty() || !self.attrs.is_empty()
	}

	/// What the compound tests of its element's place among its siblings
	/// (inside `:not()` / `:is()` too, but not on their context compounds).
	fn placement(&self) -> Placement {
		let from = |end: bool| {
			move |p: &CompiledPseudo| match p {
				CompiledPseudo::NthChild { last, .. } | CompiledPseudo::NthOfType { last, .. } => {
					*last == end
				},
				_ => false,
			}
		};
		Placement {
			edge:   self.uses_own(&CompiledPseudo::is_edge),
			before: self.uses_own(&from(false)),
			after:  self.uses_own(&from(true)),
		}
	}

	/// Bloom clauses for the features an element must have to match.
	fn required_hashes(&self, out: &mut SmallVec<[u32; 4]>, values: &mut BloomValues) {
		if let Some(tag) = self.tag {
			out.push(feature_hash(0, tag));
		}
		if let Some(id) = &self.id {
			out.push(feature_hash(1, &**id));
		}
		out.extend(self.classes.iter().map(|&c| feature_hash(2, c)));
		out.extend(
			self
				.attrs
				.iter()
				.map(|(name, attr)| values.require(*name, attr)),
		);
		for pseudo in &self.pseudo {
			if let CompiledPseudo::Is(list) = pseudo
				&& Self::alternative_hashes(list, out, values)
			{
				// One such clause is enough to reject unrelated subtrees.
				break;
			}
		}
	}

	/// Adds a disjunctive clause when every possible alternative requires
	/// a named feature. Only the alternative's own compound is known to
	/// stand on an ancestor: its context might test a previous sibling.
	fn alternative_hashes(
		list: &[Alternative],
		out: &mut SmallVec<[u32; 4]>,
		values: &mut BloomValues,
	) -> bool {
		let start = out.len();
		for alt in list {
			if !alt.never() && !alt.own().witness_hashes(out, values) {
				out.truncate(start);
				return false;
			}
		}
		if out.len() == start {
			return false;
		}
		let end = out.len() - 1;
		for hash in &mut out[start..end] {
			*hash |= MORE_HASHES;
		}
		out[end] &= !MORE_HASHES;
		true
	}

	/// Adds one necessary feature, or a necessary disjunction for a nested
	/// list. Prefers more selective features over a tag.
	fn witness_hashes(&self, out: &mut SmallVec<[u32; 4]>, values: &mut BloomValues) -> bool {
		let hash = if let Some(id) = &self.id {
			feature_hash(1, &**id)
		} else if let Some(&class) = self.classes.first() {
			feature_hash(2, class)
		} else if let Some((name, attr)) = self.attrs.first() {
			values.require(*name, attr)
		} else if let Some(tag) = self.tag {
			feature_hash(0, tag)
		} else {
			return self.pseudo.iter().any(
				|p| matches!(p, CompiledPseudo::Is(list) if Self::alternative_hashes(list, out, values)),
			);
		};
		out.push(hash);
		true
	}

	/// Whether a pseudo-class tested on the compound's own element (inside
	/// `:not()` / `:is()` too, but not on their context compounds) satisfies
	/// `f`.
	fn uses_own(&self, f: &dyn Fn(&CompiledPseudo) -> bool) -> bool {
		self.pseudo.iter().any(|p| match p {
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => {
				list.iter().any(|alt| alt.own().uses_own(f))
			},
			other => f(other),
		})
	}

	/// Whether any pseudo-class (inside `:not()` / `:is()`, their context
	/// compounds included) satisfies `f`.
	fn uses(&self, f: &dyn Fn(&CompiledPseudo) -> bool) -> bool {
		self.pseudo.iter().any(|p| match p {
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => list
				.iter()
				.flat_map(Alternative::compounds)
				.any(|c| c.uses(f)),
			other => f(other),
		})
	}

	fn uses_has(&self) -> bool {
		self.pseudo.iter().any(|p| match p {
			CompiledPseudo::Has(_) => true,
			CompiledPseudo::Not(list) | CompiledPseudo::Is(list) => list
				.iter()
				.flat_map(Alternative::compounds)
				.any(Self::uses_has),
			CompiledPseudo::NthChild { of: Some(list), .. } => list.iter().any(Self::uses_has),
			_ => false,
		})
	}
}

/// The `[name]` test a pseudo-class that is an attribute's presence
/// (`:checked`, `:disabled`) stands for, so it matches, indexes and
/// invalidates as that attribute selector does.
fn presence_attr(pseudo: &PseudoClass) -> Option<AttrSelector> {
	let name = match pseudo {
		PseudoClass::Checked => "checked",
		PseudoClass::Disabled => "disabled",
		_ => return None,
	};
	Some(AttrSelector {
		name:             css::CssText::Static(name),
		op:               css::AttrOp::Exists,
		value:            css::CssText::default(),
		case_insensitive: false,
	})
}

impl CompiledPseudo {
	/// Compiles one pseudo-class; `None` for the ones [`presence_attr`]
	/// turns into attribute tests.
	fn new(pseudo: &PseudoClass) -> Option<Self> {
		Some(match pseudo {
			PseudoClass::Hover => Self::State(ElementState::HOVER),
			PseudoClass::Active => Self::State(ElementState::ACTIVE),
			PseudoClass::Focus => Self::State(ElementState::FOCUS),
			PseudoClass::FocusVisible => Self::State(ElementState::FOCUS_VISIBLE),
			PseudoClass::FocusWithin => Self::State(ElementState::FOCUS_WITHIN),
			PseudoClass::BackdropDark => Self::State(ElementState::BACKDROP_DARK),
			PseudoClass::BackdropLight => Self::State(ElementState::BACKDROP_LIGHT),
			PseudoClass::BackdropBusy => Self::State(ElementState::BACKDROP_BUSY),
			PseudoClass::FirstChild => Self::FirstChild,
			PseudoClass::LastChild => Self::LastChild,
			PseudoClass::OnlyChild => Self::OnlyChild,
			PseudoClass::NthChild(nth, of) | PseudoClass::NthLastChild(nth, of) => Self::NthChild {
				nth:  *nth,
				last: matches!(pseudo, PseudoClass::NthLastChild(..)),
				of:   of
					.as_ref()
					.map(|list| list.iter().map(CompiledCompound::new).collect()),
			},
			PseudoClass::NthOfType(nth) => Self::NthOfType { nth: *nth, last: false },
			PseudoClass::NthLastOfType(nth) => Self::NthOfType { nth: *nth, last: true },
			PseudoClass::Root => Self::Root,
			PseudoClass::Scope => Self::Scope,
			PseudoClass::Host => Self::Host,
			PseudoClass::Empty => Self::Empty,
			PseudoClass::Not(list) => Self::Not(list.iter().map(Alternative::new).collect()),
			// Specificity is the selector's, settled at parse; matching is
			// `:is()`'s.
			PseudoClass::Is(list) | PseudoClass::Where(list) => {
				Self::Is(list.iter().map(Alternative::new).collect())
			},
			PseudoClass::Has(list) => Self::Has(list.iter().map(Relative::new).collect()),
			PseudoClass::Checked | PseudoClass::Disabled => return None,
		})
	}
}

impl CompiledPseudo {
	/// Tracked through the first/last element child.
	const fn is_edge(&self) -> bool {
		matches!(self, Self::FirstChild | Self::LastChild | Self::OnlyChild)
	}

	/// Depends on the element's index among its siblings.
	const fn is_indexed(&self) -> bool {
		matches!(self, Self::NthChild { .. } | Self::NthOfType { .. })
	}
}

/// Borrows the native document, keeping interned names and state in place.
#[derive(Clone, Copy)]
pub(super) struct MatchCx<'a> {
	doc:   &'a Document,
	scope: Option<NodeId>,
	host:  Option<NodeId>,
}

impl<'a> MatchCx<'a> {
	fn new(doc: &'a Document) -> Self {
		Self { doc, scope: None, host: None }
	}

	/// Whether `top` or something below it may have all of the class bits
	/// `classes` ([`NodeStyle::subtree_classes`]).
	fn may_hold(&self, top: NodeId, classes: u64) -> bool {
		self.doc.nodes[top].style.subtree_classes & classes == classes
	}

	/// Whether selectors see the children of `id`: another component's host
	/// hides its own from a component's rules.
	fn shows_children(&self, id: NodeId) -> bool {
		self.host.is_none() || self.host == Some(id) || !self.is_component_host(id)
	}

	/// The ancestors of `id` a search of what is below them reaches it from,
	/// nearest first.
	fn reached_from(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
		let around = |id| self.parent(id).filter(|&p| self.shows_children(p));
		iter::successors(around(id), move |&a| around(a))
	}
}

impl SelectorTree for MatchCx<'_> {
	type Element = NodeId;

	fn parent(&self, id: NodeId) -> Option<NodeId> {
		// A sheet's subject is confined by conditions::context, not its
		// ancestor tests: `html.compact :host` can observe the layout.
		self.doc.nodes[id].parent
	}

	fn is_component_host(&self, id: NodeId) -> bool {
		self.doc.nodes[id]
			.attr(super::conditions::host_attribute())
			.is_some()
	}

	fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
		let children = if self.shows_children(id) {
			self.doc.nodes[id].children.as_slice()
		} else {
			&[]
		};
		element_siblings(&self.doc.nodes, children, 0)
	}

	fn preceding(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
		let before = if self.host == Some(id) {
			&[]
		} else {
			sibling_ranges(self.doc, id).0
		};
		element_siblings(&self.doc.nodes, before, 0).rev()
	}

	fn following(&self, id: NodeId) -> impl Iterator<Item = NodeId> + Clone {
		let (before, after) = if self.host == Some(id) {
			(&[][..], &[][..])
		} else {
			sibling_ranges(self.doc, id)
		};
		element_siblings(&self.doc.nodes, after, before.len() + 1)
	}

	fn count_prior_siblings(
		&self,
		id: NodeId,
		last: bool,
		counts: impl Fn(NodeId) -> bool,
	) -> usize {
		fn before(
			nodes: &Nodes,
			id: NodeId,
			siblings: impl Iterator<Item = NodeId>,
			counts: impl Fn(NodeId) -> bool,
		) -> usize {
			let mut count = 0;
			for sibling in siblings {
				if sibling == id {
					return count;
				}
				if is_element_sibling(&nodes[sibling]) && counts(sibling) {
					count += 1;
				}
			}
			0
		}

		let nodes = &self.doc.nodes;
		let Some(parent) = nodes[id].parent else {
			return 0;
		};
		let siblings = nodes[parent].children.iter().copied();
		if last {
			before(nodes, id, siblings.rev(), counts)
		} else {
			before(nodes, id, siblings, counts)
		}
	}

	fn is_root(&self, id: NodeId) -> bool {
		id == self.doc.root()
	}

	fn is_empty(&self, id: NodeId) -> bool {
		super::is_empty(self.doc, id)
	}

	fn same_type(&self, first: NodeId, second: NodeId) -> bool {
		self.doc.nodes[first].tag() == self.doc.nodes[second].tag()
	}

	fn is_first_child(&self, id: NodeId) -> bool {
		self
			.parent(id)
			.is_none_or(|p| element_bounds(self.doc, p).0 == Some(id))
	}

	fn is_last_child(&self, id: NodeId) -> bool {
		self
			.parent(id)
			.is_none_or(|p| element_bounds(self.doc, p).1 == Some(id))
	}
}

impl<'doc> SelectorCompound<MatchCx<'doc>> for CompiledCompound {
	type Alternative = Alternative;
	type Relative = Relative;

	fn matches_local(&self, tree: &MatchCx<'doc>, id: NodeId) -> bool {
		let node = &tree.doc.nodes[id];
		if self.never {
			return false;
		}
		let Some(tag) = node.tag() else { return false };
		if self.tag.is_some_and(|t| t != tag) {
			return false;
		}
		if !node.element_state.contains(self.state) {
			return false;
		}
		if node.classes.len() < self.classes.len() {
			return false;
		}
		match self.classes.as_slice() {
			[class] => {
				if !node.has_class(*class) {
					return false;
				}
			},
			_ => {
				if !self.classes.iter().all(|&c| node.has_class(c)) {
					return false;
				}
			},
		}
		if (self.id.is_some() || !self.attrs.is_empty()) && node.attrs.is_empty() {
			return false;
		}
		if self.id.as_deref().is_some_and(|want| {
			!with_attribute_text(node.attr(Atom::ID), |actual| actual == Some(want))
		}) {
			return false;
		}
		match self.attrs.as_slice() {
			[] => {},
			[(name, sel)] => {
				if !matches_attribute(node.attr(*name), sel) {
					return false;
				}
			},
			_ => {
				if !self
					.attrs
					.iter()
					.all(|(name, sel)| matches_attribute(node.attr(*name), sel))
				{
					return false;
				}
			},
		}
		true
	}

	fn pseudos<'a>(
		&'a self,
		cx: &'a MatchCx<'doc>,
		node: NodeId,
	) -> impl Iterator<Item = SelectorPseudo<'a, Self, Alternative, Relative>> {
		self.pseudo.iter().map(move |pseudo| match pseudo {
			CompiledPseudo::State(_) => SelectorPseudo::Local,
			CompiledPseudo::FirstChild => SelectorPseudo::FirstChild,
			CompiledPseudo::LastChild => SelectorPseudo::LastChild,
			CompiledPseudo::OnlyChild => SelectorPseudo::OnlyChild,
			CompiledPseudo::NthChild { nth, last, of } => {
				SelectorPseudo::NthChild(*nth, *last, of.as_deref())
			},
			CompiledPseudo::NthOfType { nth, last } => SelectorPseudo::NthOfType(*nth, *last),
			CompiledPseudo::Root => SelectorPseudo::Root,
			CompiledPseudo::Scope => {
				SelectorPseudo::State(node == cx.scope.unwrap_or_else(|| cx.doc.root()))
			},
			CompiledPseudo::Host => SelectorPseudo::State(Some(node) == cx.host),
			CompiledPseudo::Empty => SelectorPseudo::Empty,
			CompiledPseudo::Not(list) => SelectorPseudo::Not(list),
			CompiledPseudo::Is(list) => SelectorPseudo::Is(list),
			CompiledPseudo::Has(list) => {
				SelectorPseudo::State(list.iter().any(|rel| rel.matches_anchor(*cx, node)))
			},
		})
	}
}

fn matches_attribute(value: Option<&AttrValue>, selector: &AttrSelector) -> bool {
	if selector.op == css::AttrOp::Exists {
		return value.is_some_and(|value| *value != AttrValue::Bool(false));
	}
	with_attribute_text(value, |text| selector.matches(text))
}

#[cfg(test)]
thread_local! {
	/// Elements [`HasSearch`] read on this thread.
	pub(super) static HAS_SEARCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a `:has()` argument looks for below its anchor
/// ([`Relative::find_below`]).
struct HasSearch<F> {
	/// Class bits a matching element has: a subtree without them is passed
	/// over.
	classes: u64,
	/// An element known to have no match below it.
	skip:    Option<NodeId>,
	/// Whether an element matches.
	test:    F,
}

impl<F: Fn(NodeId) -> bool> HasSearch<F> {
	/// The first matching element below `top` (or `top` itself with
	/// `include_top`), `depth` levels down when given. Recurses `frames`
	/// levels at most, then goes on in [`Self::deep`].
	fn subtree(
		&self,
		cx: MatchCx<'_>,
		top: NodeId,
		include_top: bool,
		depth: Option<usize>,
		frames: usize,
	) -> Option<NodeId> {
		if include_top && depth.is_none_or(|d| d == 0) && (self.test)(top) {
			return Some(top);
		}
		if depth == Some(0) || self.skip == Some(top) {
			return None;
		}
		if frames == 0 {
			return self.deep(cx, top, depth);
		}
		cx.children(top).find_map(|child| {
			if !self.may_enter(cx, child) {
				return None;
			}
			self.subtree(cx, child, true, depth.map(|d| d - 1), frames - 1)
		})
	}

	/// [`Self::subtree`] on a stack of its own, for a tree of any depth.
	fn deep(&self, cx: MatchCx<'_>, top: NodeId, depth: Option<usize>) -> Option<NodeId> {
		let mut stack = Vec::new();
		let mut children = cx.children(top).peekable();
		loop {
			let level = stack.len() + 1;
			if let Some(element) = children.next() {
				if !self.may_enter(cx, element) {
					continue;
				}
				if depth.is_none_or(|d| d == level) && (self.test)(element) {
					return Some(element);
				}
				if depth.is_none_or(|d| level < d) && self.skip != Some(element) {
					let mut nested = cx.children(element).peekable();
					if nested.peek().is_some() {
						stack.push(children);
						children = nested;
					}
				}
			} else {
				children = stack.pop()?;
			}
		}
	}

	/// Whether `element` or something below it may match, by its class bits.
	fn may_enter(&self, cx: MatchCx<'_>, element: NodeId) -> bool {
		#[cfg(test)]
		HAS_SEARCHED.update(|read| read + 1);
		cx.may_hold(element, self.classes)
	}
}

/// Exposes native attribute text to selector and index lookups without an
/// owned string, including the decimal `Display` spelling of numeric values.
pub(super) fn with_attribute_text<R>(
	value: Option<&AttrValue>,
	read: impl FnOnce(Option<&str>) -> R,
) -> R {
	match value {
		Some(AttrValue::Str(text)) => read(Some(text)),
		Some(AttrValue::Bool(true)) => read(Some("")),
		Some(AttrValue::Num(number)) => numeric_attribute_text(*number, read),
		None | Some(AttrValue::Bool(false)) => read(None),
	}
}

#[cold]
fn numeric_attribute_text<R>(number: f64, read: impl FnOnce(Option<&str>) -> R) -> R {
	struct Decimal {
		// Sign, `0.`, and fewer than 325 fractional digits, or at most
		// 309 integer digits. `f64`'s Display does not use exponents.
		bytes: [u8; 328],
		len:   usize,
	}

	impl Write for Decimal {
		fn write_str(&mut self, text: &str) -> fmt::Result {
			let end = self.len + text.len();
			self
				.bytes
				.get_mut(self.len..end)
				.ok_or(fmt::Error)?
				.copy_from_slice(text.as_bytes());
			self.len = end;
			Ok(())
		}
	}

	let mut decimal = Decimal { bytes: [0; 328], len: 0 };
	write!(decimal, "{number}").expect("enough space for a decimal f64");
	read(Some(std::str::from_utf8(&decimal.bytes[..decimal.len]).expect("f64 formats as ASCII")))
}

/// Whether `node` counts as an element sibling (generated and text nodes do
/// not).
const fn is_element_sibling(node: &Node) -> bool {
	node.pseudo.is_none() && !node.is_text()
}

#[cfg(test)]
thread_local! {
	/// Child list entries [`sibling_index`] scanned on this thread.
	pub(super) static SIBLINGS_SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
	/// Earlier siblings [`AncestorDeps::has_anchors`] tested as anchors on
	/// this thread.
	pub(super) static HAS_SIBLINGS_TESTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The elements of `siblings`, the part of a child list from index `start`
/// on. Each one read keeps its index for a sibling step from it
/// ([`sibling_index`]).
fn element_siblings<'a>(
	nodes: &'a Nodes,
	siblings: &'a [NodeId],
	start: usize,
) -> impl DoubleEndedIterator<Item = NodeId> + Clone + 'a {
	siblings.iter().enumerate().filter_map(move |(i, &id)| {
		let node = &nodes[id];
		is_element_sibling(node).then(|| {
			node.style.index_hint.set(start + i);
			id
		})
	})
}

/// The index of `id` in `siblings`, its parent's child list. The style walk
/// and [`element_siblings`] leave the index of each child they reach
/// ([`NodeStyle::index_hint`]), so the sibling steps of a rule tested on
/// every element (`.a + *`) do not read a long list again for each.
/// Otherwise it is looked up from the end, where streamed children are added.
///
/// [`NodeStyle::index_hint`]: super::NodeStyle::index_hint
fn sibling_index(nodes: &Nodes, siblings: &[NodeId], id: NodeId) -> Option<usize> {
	let hint = &nodes[id].style.index_hint;
	if siblings.get(hint.get()) == Some(&id) {
		return Some(hint.get());
	}
	let at = siblings.iter().rposition(|&c| c == id);
	#[cfg(test)]
	SIBLINGS_SCANNED.with(|n| n.set(n.get() + siblings.len() - at.unwrap_or(0)));
	if let Some(at) = at {
		hint.set(at);
	}
	at
}

/// Raw sibling slices, split at `id`.
fn sibling_ranges(doc: &Document, id: NodeId) -> (&[NodeId], &[NodeId]) {
	let Some(parent) = doc.nodes[id].parent else {
		return (&[], &[]);
	};
	let children = &doc.nodes[parent].children;
	let Some(at) = sibling_index(&doc.nodes, children, id) else {
		return (&[], &[]);
	};
	(&children[..at], &children[at + 1..])
}

/// The first and last element children of `parent` (ignoring generated
/// nodes).
pub(super) fn element_bounds(doc: &Document, parent: NodeId) -> (Option<NodeId>, Option<NodeId>) {
	let children = &doc.nodes[parent].children;
	let pick = |c: &&NodeId| is_element_sibling(&doc.nodes[**c]);
	(children.iter().find(pick).copied(), children.iter().rev().find(pick).copied())
}

#[cfg(test)]
thread_local! {
	/// Active subjects [`push_subject`] searched for a repeat on this thread.
	pub(super) static SUBJECTS_SEARCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
	/// Elements [`Finder::retain_below`] tested on this thread.
	pub(super) static CARRIERS_TESTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Moves the subjects one element's changes collected in `own` to `active`,
/// each once, with the smallest `inside` it was collected with. They all have
/// that element as root and none active before does, so those are not
/// searched: where every item of a long list flips a `:has()`, each would
/// search all its ancestors activated.
pub(super) fn activate_subjects(active: &mut Vec<ActiveSubject>, own: &mut Vec<ActiveSubject>) {
	debug_assert!(own.array_windows().all(|[a, b]| a.root == b.root));
	own.sort_unstable_by_key(|s| (Rc::as_ptr(&s.parts).addr(), s.inside));
	own.dedup_by(|a, b| Rc::ptr_eq(&a.parts, &b.parts));
	active.append(own);
}

/// Adds `subject` to `out`, once.
pub(super) fn push_subject(out: &mut Vec<ActiveSubject>, subject: ActiveSubject) {
	#[cfg(test)]
	SUBJECTS_SEARCHED.update(|searched| searched + out.len());
	match out
		.iter_mut()
		.find(|s| s.root == subject.root && Rc::ptr_eq(&s.parts, &subject.parts))
	{
		Some(same) => same.inside = same.inside.min(subject.inside),
		None => out.push(subject),
	}
}

/// Whether element `node` matches one of `subjects` (the active ones of
/// descendant invalidation sets). A focus move activates a hundred or more
/// over whole panes, so their class bits rule out most before any selector
/// match.
pub(super) fn matches_any(doc: &Document, node: NodeId, subjects: &[ActiveSubject]) -> bool {
	let matcher = SelectorMatcher(MatchCx::new(doc));
	let own = doc.nodes[node]
		.classes
		.iter()
		.fold(0, |bits, class| bits | class.bit());
	subjects.iter().any(|s| {
		s.classes.is_none_or(|bits| bits & own != 0)
			&& matcher.matches(&s.parts, node, SelectorScope::Subject(s.root), false)
	})
}

/// Whether one of `subjects` can match an element below `node`, itself at
/// or below their roots. One with a descendant (or `+`) step can at any
/// depth; one of `>` steps alone only as many levels below its root as it
/// has compounds (`.on > *` at the root's children, no deeper), so past that
/// the walk need not enter a subtree for it.
pub(super) fn reach_below(doc: &Document, node: NodeId, subjects: &[ActiveSubject]) -> bool {
	subjects.iter().any(|ActiveSubject { parts, root, .. }| {
		if parts.iter().any(|(link, _)| *link != Combinator::Child) {
			return true;
		}
		let mut at = node;
		for _ in 0..parts.len() {
			if at == *root {
				return true;
			}
			let Some(parent) = doc.nodes[at].parent else {
				return false;
			};
			at = parent;
		}
		false
	})
}

/// Hashes one bloom feature (`kind` separates tags, ids, classes and
/// attributes).
fn feature_hash(kind: u8, value: impl Hash) -> u32 {
	let mut hasher = stencil_hash::hasher();
	kind.hash(&mut hasher);
	value.hash(&mut hasher);
	let h = hasher.finish();
	#[expect(clippy::cast_possible_truncation, reason = "folding a 64-bit hash to 32 bits")]
	let folded = (h ^ (h >> 32)) as u32;
	folded & !MORE_HASHES
}

/// Long attribute values use presence alone: adding a feature never hashes
/// arbitrary amounts of attribute text as the walk enters or leaves a node.
const BLOOM_VALUE_BYTES: usize = 64;

/// A fixed set of attribute-name hash bits. A collision may add an unneeded
/// value witness, never omit a needed one. A dropped sheet's bits can stay set.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BloomValues([u64; 4]);

impl BloomValues {
	/// The bit of an attribute name's feature hash.
	const fn bit(hash: u32) -> (usize, u64) {
		(((hash >> 6) & 3) as usize, 1 << (hash & 63))
	}

	/// Whether to add a value feature for an attribute with this name hash.
	const fn contains(&self, hash: u32) -> bool {
		let (word, bit) = Self::bit(hash);
		self.0[word] & bit != 0
	}

	/// A feature every element matching `attr` has: its exact value when
	/// case-sensitive and short, otherwise just its name.
	fn require(&mut self, name: Atom, attr: &AttrSelector) -> u32 {
		let hash = feature_hash(3, name);
		if attr.op == css::AttrOp::Equals
			&& !attr.case_insensitive
			&& attr.value.len() <= BLOOM_VALUE_BYTES
		{
			let (word, bit) = Self::bit(hash);
			self.0[word] |= bit;
			feature_hash(4, (name, attr.value.as_str()))
		} else {
			hash
		}
	}
}

/// Calls `f` with the bloom hash of every feature of element `node`.
fn element_features(node: &Node, values: &BloomValues, mut f: impl FnMut(u32)) {
	if let Some(tag) = node.tag() {
		f(feature_hash(0, tag));
	}
	for (name, value) in &node.attrs {
		if *value == AttrValue::Bool(false) {
			continue;
		}
		let hash = feature_hash(3, *name);
		f(hash);
		let id = *name == Atom::ID;
		let exact = values.contains(hash);
		if id || exact {
			with_attribute_text(Some(value), |text| {
				let Some(text) = text else { return };
				if id {
					f(feature_hash(1, text));
				}
				if exact && text.len() <= BLOOM_VALUE_BYTES {
					f(feature_hash(4, (*name, text)));
				}
			});
		}
	}
	for &class in &node.classes {
		f(feature_hash(2, class));
	}
}

/// Number of 64-bit words in the 4096-bit ancestor bloom filter.
const BLOOM_WORDS: usize = 64;
/// Mask selecting a slot from hash bits (0..4096).
const BLOOM_MASK: u32 = 4095;

/// Membership filter over the current ancestor path. Descending records
/// only newly occupied bits, so ascending never rehashes an element.
#[derive(Debug)]
pub(super) struct Bloom {
	occupied: [u64; BLOOM_WORDS],
	trail:    Vec<u16>,
	/// Which attribute values need to be represented in the filter.
	values:   BloomValues,
}

impl Default for Bloom {
	fn default() -> Self {
		Self { occupied: [0; BLOOM_WORDS], trail: Vec::new(), values: BloomValues::default() }
	}
}

impl Bloom {
	/// Reuses an empty filter after a walk or a partial ancestor-path read.
	pub(super) fn ensure(&mut self, values: BloomValues) {
		self.values = values;
		self.pop(0);
	}

	/// The two bit slots of a hash.
	#[inline]
	const fn slots(hash: u32) -> [usize; 2] {
		[(hash & BLOOM_MASK) as usize, ((hash >> 12) & BLOOM_MASK) as usize]
	}

	/// Whether a feature may be present.
	#[inline]
	fn may_contain(&self, hash: u32) -> bool {
		let [a, b] = Self::slots(hash);
		let wa = (self.occupied[a >> 6] >> (a & 63)) & 1;
		let wb = (self.occupied[b >> 6] >> (b & 63)) & 1;
		(wa & wb) != 0
	}

	/// Adds an element's features (entering its subtree).
	pub(super) fn push(&mut self, node: &Node) -> usize {
		let start = self.trail.len();
		element_features(node, &self.values, |h| {
			for slot in Self::slots(h) {
				let word = &mut self.occupied[slot >> 6];
				let bit = 1u64 << (slot & 63);
				if *word & bit == 0 {
					*word |= bit;
					#[expect(clippy::cast_possible_truncation, reason = "12-bit bloom slot")]
					self.trail.push(slot as u16);
				}
			}
		});
		start
	}

	/// Restores the filter to the checkpoint returned by [`Self::push`].
	pub(super) fn pop(&mut self, start: usize) {
		for slot in self.trail.drain(start..) {
			let slot = usize::from(slot);
			self.occupied[slot >> 6] &= !(1u64 << (slot & 63));
		}
	}
}

impl Document {
	/// Whether element `node` matches the selector list (DOM
	/// `Element.matches`). Invalid lists and pseudo-element selectors match
	/// nothing.
	pub fn matches(&self, node: NodeId, selectors: &str) -> bool {
		let Ok(compiled) = compiled_list(selectors) else {
			return false;
		};
		self.nodes[node].tag().is_some()
			&& compiled
				.iter()
				.any(|s| s.matches_in_scope(self, node, Some(node), None))
	}

	/// Every connected element currently carrying `aria-modal="true"`, in
	/// document order. Maintained incrementally on attribute mutations so
	/// callers checking for open modal sheets do not walk the whole DOM.
	pub fn aria_modals(&self) -> Vec<NodeId> {
		if self.styles.aria_modals.is_empty() {
			return Vec::new();
		}
		let mut out: Vec<NodeId> = self
			.styles
			.aria_modals
			.iter()
			.copied()
			.filter(|&n| {
				self.contains(n)
					&& self.nodes[n].tag().is_some()
					&& self.nodes[n].pseudo.is_none()
					&& self.is_attached(n)
			})
			.collect();
		if out.len() > 1 {
			out.sort_by(|&a, &b| self.compare_tree_order(a, b));
		}
		out
	}

	/// Every element matching the selector list, in document order (DOM
	/// `querySelectorAll` on the document). Pseudo-element boxes never match.
	///
	/// # Errors
	/// The selector list does not parse.
	pub fn query_all(&self, selectors: &str) -> Result<Vec<NodeId>, css::ParseError> {
		self.select(vec![self.root()], selectors, None)
	}

	/// Every element below `scope` matching the selector list, in document
	/// order (DOM `Element.querySelectorAll`): `scope` itself never matches,
	/// though combinators still see its ancestors. Walks `scope`'s subtree
	/// alone, where [`Self::query_all`] walks the whole document.
	///
	/// # Errors
	/// The selector list does not parse.
	pub fn query_all_in(
		&self,
		scope: NodeId,
		selectors: &str,
	) -> Result<Vec<NodeId>, css::ParseError> {
		self.select(
			self.nodes[scope].children.iter().rev().copied().collect(),
			selectors,
			Some(scope),
		)
	}

	/// The elements in the subtrees of `stack` (popped from the end, so last
	/// first) matching the selector list, in document order.
	fn select(
		&self,
		mut stack: Vec<NodeId>,
		selectors: &str,
		scope: Option<NodeId>,
	) -> Result<Vec<NodeId>, css::ParseError> {
		let compiled = compiled_list(selectors)?;
		let mut found = Vec::new();
		while let Some(node) = stack.pop() {
			let n = &self.nodes[node];
			if n.tag().is_none() || n.pseudo.is_some() {
				continue;
			}
			if compiled.iter().any(|s| match scope {
				None => s.matches(self, node),
				Some(root) => s.matches_in_scope(self, node, Some(root), None),
			}) {
				found.push(node);
			}
			stack.extend(n.children.iter().rev().copied());
		}
		Ok(found)
	}

	/// The nearest inclusive ancestor element of `node` matching the selector
	/// list (DOM `Element.closest`); none once `node` is removed.
	pub fn closest(&self, node: NodeId, selectors: &str) -> Option<NodeId> {
		let compiled = compiled_list(selectors).ok()?;
		self.inclusive_ancestors(node).find(|&n| {
			self.nodes[n].tag().is_some()
				&& compiled
					.iter()
					.any(|s| s.matches_in_scope(self, n, Some(node), None))
		})
	}
}

/// A compiled ad-hoc selector list, or the error its source failed to parse
/// with.
type Compiled = Result<Rc<[CompiledSelector]>, css::ParseError>;

/// Ad-hoc selector lists kept before the memo is cleared.
const MEMO_CAP: usize = 256;

thread_local! {
	/// Compiled ad-hoc selector lists by source text. Per thread because atoms
	/// are interned per thread.
	static MEMO: RefCell<HashMap<Box<str>, Compiled>> = RefCell::new(HashMap::default());
}

/// The compiled list for `selectors`, parsing it only on first use.
fn compiled_list(selectors: &str) -> Compiled {
	MEMO.with_borrow_mut(|memo| {
		if let Some(hit) = memo.get(selectors) {
			return hit.clone();
		}
		if memo.len() >= MEMO_CAP {
			memo.clear();
		}
		let compiled = css::parse_selectors(selectors).map(|list| compile_list(&list).into());
		memo.insert(selectors.into(), compiled.clone());
		compiled
	})
}

/// Compiles an ad-hoc selector list (element selectors only).
fn compile_list(list: &[Selector]) -> Vec<CompiledSelector> {
	list
		.iter()
		.filter(|s| {
			s.pseudo_element.is_none() && !s.parts.iter().any(|(link, _)| *link == Combinator::Part)
		})
		.map(CompiledSelector::new)
		.collect()
}
