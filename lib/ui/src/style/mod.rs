//! The CSS cascade: stylesheets, selector matching, `var()` substitution,
//! inheritance and computed values.
//!
//! Output per element is a [`ComputedStyle`] in [`NodeStyle::computed`]: the
//! cascaded base style with the animation overlay ([`crate::anim`]) applied.
//! Every later stage reads only `computed`.
//!
//! Computed-value conventions (all readers rely on them):
//! - `var()` is substituted and shorthands are expanded;
//! - `inherit` / `initial` / `unset` are resolved;
//! - `em`, `vw` and `vh` lengths (also inside `calc()`) are converted to px, so
//!   inherited lengths such as `letter-spacing` inherit absolute values;
//!   percentages stay percentages and resolve at used time via
//!   [`ComputedStyle::px`] (`line-height` percentages become px; unitless
//!   `line-height` stays a number);
//! - `zoom` computes to the effective zoom (the declared factors multiplied
//!   from the root down; `1` for SVG content, whose user units the outer `svg`
//!   maps): px lengths an element declares are multiplied by it, the lengths it
//!   inherits are rescaled from its parent's zoom, and `em` reads the zoomed
//!   font size, so every reader sees final px; layout zooms natural sizes;
//! - `currentcolor` stays a keyword and resolves through
//!   [`ComputedStyle::color`] (`color: currentcolor` itself computes to the
//!   parent's color);
//! - `font-weight` is a number (`bolder`/`lighter` resolved);
//! - border and outline widths are 0 when their style is `none`/`hidden`;
//! - `display` is blockified for the root, flex/grid items and absolutely or
//!   fixed positioned boxes (`inline`/`inline-block` → `block`, `inline-flex` →
//!   `flex`, `inline-grid` → `grid`).
//!
//! Generated content: `::before`, `::after` and `::marker` boxes are real
//! child nodes ([`crate::Node::pseudo`]) whose computed style is the
//! pseudo-element's style (inheriting from the host) and whose single text
//! child holds the generated text. Text nodes share their parent's computed
//! style `Rc` (refreshed whenever the parent's computed style changes);
//! elements whose cascade inputs are identical (same matched rules, a
//! parent style equal in what the cascade reads of it, no inline style) may
//! share one base style `Rc`.
//! Generated text commits bypass extensions' text replacement
//! ([`crate::ElementExtension::replace_text`]): the cascade already owns style
//! resolution, and layout shapes the updated text afterward.
//!
//! Inspection: [`Document::cascade`] replays one element's cascade as the
//! engine runs it (matched rules in priority order with their sheet, line,
//! specificity and `@media`, each declaration applied or overridden, and the
//! ancestors' inherited declarations) for devtools' Styles pane.

mod cascade;
mod conditions;
mod elements;
mod groups;
mod inline;
mod matching;
mod resolve;
mod sheet;
#[cfg(test)]
mod tests;
#[cfg(feature = "inspect")]
mod trace;
mod vars;

use std::{
	borrow::Cow,
	cell::{Cell, OnceCell, RefCell},
	hash::{Hash, Hasher},
	rc::{Rc, Weak},
};

use smallvec::SmallVec;
use stencil_color::Rgba;
use stencil_hash::{HashMap, HashSet};

#[cfg(feature = "inspect")]
pub use self::trace::{
	Cascade, DeclStatus, InheritedTrace, TracedBlock, TracedDeclaration, TracedRule,
};
use self::{
	cascade::{CascadeInput, LengthReads, Lengths, WORDS, cascade},
	elements::ElementIndex,
	groups::Values,
	matching::{
		ActiveSubject, AncestorDeps, Bloom, Feature, Finder, HasChange, HasMemo, HasReach, Placement,
		STATES, activate_subjects, element_bounds, matches_any, push_subject, reach_below,
		subject_classes,
	},
	sheet::{Matched, RuleIndex, SheetRecord},
};
pub(crate) use self::{
	cascade::{departs_undeclared, undeclared_style, zoom_lengths},
	conditions::QueryFlips,
	groups::group_mask,
	inline::typed_declaration,
	sheet::{SheetKeyframes, confinement_allows},
};
pub use self::{
	inline::{Bound, InlineStyle, PatchStyle, Style, VarValue},
	sheet::{Reload, SCOPE_ATTR, Sheet, SheetInfo, SheetOrigin},
	vars::Vars,
};
use crate::{
	Atom, AttrValue, Dirty, Document, ElementState, Node, NodeId, NodeKind, Nodes, SvgElement, Tag,
	anim,
	css::{
		self, ContentItem, CssWide, DeclValue, FontFamily, GenericFamily, Invalidation, Keyword,
		Length, LengthContext, Property, PseudoElement, Scheme, Value,
	},
	font_metrics::{FontSource, LengthMemos, LengthSource},
	gfx,
	retention::Styling,
	text,
};

/// Per-element cascade output.
#[derive(Clone, Debug)]
pub struct NodeStyle {
	/// Effective style: base plus animation overlay. What layout and paint read.
	pub computed:        Rc<ComputedStyle>,
	/// Cascade result before animations.
	pub base:            Rc<ComputedStyle>,
	/// Pseudo-element styles, boxed while the element has one: most
	/// elements and every text node have none.
	pub(crate) pseudo:   crate::lazy::Lazy<PseudoStyles>,
	/// The most expensive kind of change of the last restyle that touched
	/// `computed`. `Composite` means only transform/opacity/filter-like values
	/// changed: paint must update the display list but may keep layer rasters.
	pub last_change:     Invalidation,
	/// Parsing SVG `d` is independent of the cascade and of the viewport.
	/// A `use` instance reuses this hint when it re-cascades its source.
	svg_path_hint:       OnceCell<Rc<Option<Value>>>,
	/// Classes in this subtree, this element included. Removals may leave
	/// bits set; only the absence of a bit rules out descendant selectors.
	/// Tree construction needs this summary before there is a matching cache.
	subtree_classes:     u64,
	/// An element child was inserted, removed or marked since the last
	/// sibling hash ([`sign_children`]).
	children_marked:     bool,
	/// Where the node stood in its parent's child list when the walk or a
	/// selector last reached it there. It may have moved since: a reader
	/// checks the list ([`matching`]'s `sibling_index`).
	index_hint:          Cell<usize>,
	/// Sibling-anchor index revision for `has_anchor_children`.
	has_anchor_revision: Cell<u32>,
	/// A child may have a matching key at that revision.
	has_anchor_children: Cell<bool>,
	/// The element (or text node) has been styled at least once.
	styled:              bool,
	/// Matching cache, boxed on the first write: text nodes never write it.
	cache:               crate::lazy::Lazy<NodeCache>,
}

impl Default for NodeStyle {
	fn default() -> Self {
		let initial = initial_style();
		Self {
			computed:            Rc::clone(&initial),
			base:                initial,
			pseudo:              crate::lazy::Lazy::default(),
			last_change:         Invalidation::None,
			svg_path_hint:       OnceCell::new(),
			subtree_classes:     0,
			children_marked:     false,
			index_hint:          Cell::default(),
			has_anchor_revision: Cell::default(),
			has_anchor_children: Cell::default(),
			styled:              false,
			cache:               crate::lazy::Lazy::default(),
		}
	}
}

/// An element's pseudo-element styles ([`NodeStyle::pseudo`]).
#[derive(Clone, Debug, Default)]
pub struct PseudoStyles {
	/// `::before` style when it generates a box (`content` is not `none`).
	pub before:         Option<Rc<ComputedStyle>>,
	/// `::after` style when it generates a box.
	pub after:          Option<Rc<ComputedStyle>>,
	/// `::placeholder` style (inputs).
	pub placeholder:    Option<Rc<ComputedStyle>>,
	/// `::marker` style (list items with a marker).
	pub marker:         Option<Rc<ComputedStyle>>,
	/// `::selection` style. Only its `color` and `background-color` are
	/// meaningful; `color` is the `currentcolor` keyword when the rules do not
	/// set it (keep the text's own color).
	pub selection:      Option<Rc<ComputedStyle>>,
	/// `::spelling-error` style (text fields its rules match). Only its
	/// `text-decoration-color` is meaningful, the spelling marks' color
	/// (the default red when the rules do not set it).
	pub spelling_error: Option<Rc<ComputedStyle>>,
	/// `::highlight(name)` styles, by name (the names its rules match), for
	/// a text field's ranges of that highlight, or those of the ordinary text
	/// within ([`Document::set_text_highlights`]). Only `color` and
	/// `background-color` are meaningful; `color` is the `currentcolor`
	/// keyword when the rules do not set it (keep the text's own color).
	pub highlights:     Box<[(css::HighlightName, Rc<ComputedStyle>)]>,
	/// Whether `::-webkit-scrollbar { display: none }` applies.
	pub hide_scrollbar: bool,
}

crate::lazy::vacant_default!(PseudoStyles);

/// Cached inputs of an element's style walk.
#[derive(Clone, Debug, Default)]
struct NodeCache {
	/// A demand read published this node without visiting its children. Its
	/// child inputs share the deferred plan, but are not a reveal (no fresh
	/// animations). The frame replays them with its other pending changes.
	refresh_children: bool,
	/// Opt-in boundary: descendants may retain their last-resolved styles
	/// while this element is `display: none`.
	defer_hidden:     bool,
	/// A hidden pass omitted the descendants.
	deferred:         bool,
	/// An omitted pass recomputed everything (sheets or environment).
	deferred_full:    bool,
	/// An omitted pass re-matched every descendant (a feature a universal
	/// subject's ancestor compound tests changed, a move).
	deferred_rematch: bool,
	/// Only hidden boundaries and demand reads need to save cascade inputs.
	/// Keep the flags inline for walks that only test whether work is pending.
	deferred_inputs:  crate::lazy::Lazy<DeferredInputs>,
	/// Sparse descendant dirty paths remain to be consumed on resolution.
	deferred_dirty:   bool,
	/// Display under which the children were last resolved, before hiding.
	deferred_display: Option<Keyword>,
	/// CSS effects parked (or never started) while hidden resume on reveal,
	/// without restyling clean siblings ([`deferred_animation`]).
	resume_animation: bool,
	/// Moved out of a deferred subtree: its old parent may have unpublished
	/// inheritance and selector changes.
	deferred_move:    bool,
	/// A feature an ancestor compound tests changed above, and one of its
	/// subjects selects the element ([`reach_subjects`]): it re-matches.
	reached:          bool,
	/// An ancestor's [`Document::retime_subtree`] delay changed: the
	/// element's CSS animations are retimed ([`retime_below`]).
	retime:           bool,
	/// Matched rules (element and pseudo-elements), ascending priority.
	matched:          Vec<Matched>,
	has_starting:     bool,
	/// Inputs of the last match.
	sig:              MatchSig,
	/// Inline declarations were present at the last cascade.
	had_inline:       bool,
	/// While `Dirty::CASCADE` is set: the [`cascade::PATCHABLE`] longhands
	/// (bits) typed inline writes changed since it was, each from an
	/// [`cascade::absolute`] value, when nothing else marked the cascade
	/// ([`cascade::patch_inline`]); `None` runs the cascade.
	inline_patch:     Option<u8>,
	/// The element's custom properties are not simply its parent's (it
	/// declares some): what changed in them is not what changed in the
	/// parent's ([`VarMask::between`]).
	own_vars:         bool,
	/// First and last element children at the last restyle (`:first-child` /
	/// `:last-child` invalidation).
	edges:            (Option<NodeId>, Option<NodeId>),
	/// The `place` of the last element child when the children were last
	/// hashed, 0 for none (`:nth-last-*` invalidation: a change of it says
	/// the element children changed).
	siblings:         u64,
	/// The lowest index in the child list of the children marked since
	/// `siblings` was hashed, 0 when one was not among the last few
	/// ([`child_marked`]) and before the first hash: the children before it
	/// keep their `place` ([`sign_children`]).
	marked_from:      usize,
	/// Hash of the element children of the parent up to and including this
	/// one, with their sibling-tested features, as the parent last hashed
	/// them ([`sign_children`]; 0 before): one that differs says the element
	/// or a sibling before it changed (`:nth-child()`, `+`).
	place:            u64,
	/// A child was a list item when the walk last left the children: only
	/// then, or for a child it restyles, does the next walk look at the
	/// children's `display` to number markers ([`Frame::next_child`]).
	lists:            bool,
	/// What [`mark_has_anchors`] last saw of the element.
	has_seen:         HasSeen,
	/// A lower bound on the index, in the child list, of every child with a
	/// style flag set (`Dirty::STYLE`, `CASCADE`, `ANIMATED` or `DESCENDANT`)
	/// since the walk last entered the children; `usize::MAX` when none, 0
	/// before the first walk. Kept by everything that sets one of the flags
	/// ([`child_dirty`]) or moves children down the list
	/// ([`children_changed`], [`children_cleared`]): the walk enters the
	/// children from there when nothing else reaches them
	/// ([`Frame::element`]).
	dirty_from:       usize,
	/// How the ancestor compounds holding a `:has()` the element anchors
	/// matched it when its descendants last re-matched for them
	/// ([`matching::AncestorDeps::has_results`]); 0 when unknown (never
	/// tested, or the element's own features changed since).
	has_results:      u64,
	/// Hash of the previous element sibling and its sibling-tested features
	/// when its siblings last changed (`+` invalidation; 0 for none).
	prev:             u64,
	/// A `:has()` the element anchors may match differently
	/// ([`mark_has_anchors`]): the element re-matches, and so do the
	/// descendants its `:has()` decides for ([`Feature::Has`]).
	has_changed:      bool,
	/// A `:has()` one of its children anchors, tested on a sibling
	/// (`.a:has(.x) + .b`), may match differently: every descendant
	/// re-matches.
	rematch_below:    bool,
	/// A scoped stylesheet confined to this root changed: every descendant
	/// runs a full re-match and recompute without touching sibling subtrees.
	full_below:       bool,
	/// Properties in the last animation overlay. With an unchanged base,
	/// only these and the current overlay can change computed values. Keep
	/// the mask only on elements that have actually had an overlay.
	overlay:          Option<Box<Longhands>>,
}

impl NodeCache {
	/// Publishes the new overlay, returning the properties that might need
	/// restoring. Reuse the mask across ticks, including an empty last tick.
	fn replace_overlay(&mut self, next: Longhands) -> Longhands {
		if let Some(previous) = &mut self.overlay {
			return std::mem::replace(previous.as_mut(), next);
		}
		if next != [0; WORDS] {
			self.overlay = Some(Box::new(next));
		}
		[0; WORDS]
	}
}

crate::lazy::vacant_default!(NodeCache);

/// Inputs accumulated while a boundary's children keep an older style.
#[derive(Clone, Debug, Default)]
struct DeferredInputs {
	/// The reveal recascades only what the combined change reaches.
	change:   Change,
	/// Descendant invalidation subjects (e.g. a pane losing `:hover`).
	/// Re-match only what they reach, not the whole subtree.
	subjects: Vec<ActiveSubject>,
}

crate::lazy::vacant_default!(DeferredInputs);

/// What [`mark_has_anchors`] saw of an element when it last ran for it: at
/// the next change it tells whether the element stood there before and
/// which `:has()` arguments it could match then.
#[derive(Clone, Copy, Debug, Default)]
struct HasSeen {
	/// Its parent.
	parent:     Option<NodeId>,
	/// The generation of the argument groups `groups` was read in
	/// ([`AncestorDeps::has_groups`]).
	generation: u32,
	/// The `:has()` argument groups it was in.
	groups:     u32,
	/// The [`Styles::has_epoch`] it came in at, never styled, into a tree
	/// whose changes wait for one anchor search before the next style walk
	/// ([`has_event`]); 0 for none.
	fresh:      u64,
	/// While `fresh`, the root of that tree: the element that came in never
	/// styled under a parent outside such a tree.
	root:       NodeId,
	/// On such a root, the argument groups the changes inside its tree were
	/// in, before and after ([`flush_has_changes`]); `None` while none waits.
	pending:    Option<u32>,
}

/// The hash of an attribute's text a [`MatchSig`] holds.
fn value_hash(text: &str) -> u64 {
	let mut hasher = stencil_hash::hasher();
	text.hash(&mut hasher);
	hasher.finish()
}

/// The selector-relevant features of an element at its last match.
#[derive(Clone, Debug, Default)]
struct MatchSig {
	/// Parent node (a move re-matches the subtree).
	parent:  Option<NodeId>,
	/// Classes.
	classes: SmallVec<[Atom; 4]>,
	/// Present attributes with a hash of their value.
	attrs:   SmallVec<[(Atom, u64); 2]>,
	/// Interaction state.
	state:   ElementState,
}

impl MatchSig {
	/// Captures the present attributes and their value hashes.
	fn attributes(attrs: &[(Atom, AttrValue)]) -> SmallVec<[(Atom, u64); 2]> {
		attrs
			.iter()
			.filter_map(|(name, value)| Some((*name, value_hash(&value.text()?))))
			.collect()
	}

	/// Whether element `node` changed since its last match in a feature some
	/// selector tests.
	fn outdated(&self, doc: &Document, node: NodeId) -> bool {
		let n = &doc.nodes[node];
		let deps = &doc.styles.deps;
		let classes = |a: &[Atom], b: &[Atom]| {
			a.iter()
				.any(|class| !b.contains(class) && deps.tests_class(*class))
		};
		classes(&n.classes, &self.classes)
			|| classes(&self.classes, &n.classes)
			|| STATES.into_iter().any(|flag| {
				self.state.contains(flag) != n.element_state.contains(flag) && deps.tests_state(n, flag)
			})
			|| n.attrs.iter().any(|(name, value)| {
				deps.tests_attr(doc, node, *name)
					&& value
						.text()
						.is_some_and(|value| !self.attrs.contains(&(*name, value_hash(&value))))
			})
			|| self.attrs.iter().any(|(name, _)| {
				deps.tests_attr(doc, node, *name)
					&& n.attr(*name).is_none_or(|value| value.text().is_none())
			})
	}

	/// Pushes onto `out` the subjects of the descendant invalidation sets
	/// of every feature that changed since the node's last match. False
	/// when every descendant may match differently.
	fn descendant_subjects(
		&self,
		node: &Node,
		new_attrs: &[(Atom, u64)],
		deps: &AncestorDeps,
		root: NodeId,
		out: &mut Vec<ActiveSubject>,
	) -> bool {
		let (old_classes, new_classes) = (self.classes.as_slice(), node.classes.as_slice());
		let old_attrs = self.attrs.as_slice();
		let tag = node.tag();
		let had = |name: Atom| old_attrs.iter().any(|(a, _)| *a == name);
		let has = |name: Atom| new_attrs.iter().any(|(a, _)| *a == name);
		let mut collect = |feature| {
			deps.descendant_subjects(feature, tag, (old_classes, &had), (new_classes, &has), root, out)
		};
		for class in new_classes.iter().chain(old_classes) {
			if (!old_classes.contains(class) || !new_classes.contains(class))
				&& !collect(Feature::Class(*class))
			{
				return false;
			}
		}
		for entry in new_attrs.iter().chain(old_attrs) {
			if (!old_attrs.contains(entry) || !new_attrs.contains(entry))
				&& !collect(Feature::Attr(entry.0))
			{
				return false;
			}
		}
		STATES
			.into_iter()
			.filter(|&f| self.state.contains(f) != node.element_state.contains(f))
			.all(|f| collect(Feature::State(f)))
	}

	/// Pushes onto `out` the subjects of the descendant invalidation sets of
	/// a `:has()` the element anchors
	/// ([`Feature::Has`]). False when every descendant may match differently.
	fn has_subjects(
		node: &Node,
		attrs: &[(Atom, u64)],
		deps: &AncestorDeps,
		root: NodeId,
		out: &mut Vec<ActiveSubject>,
	) -> bool {
		let classes = node.classes.as_slice();
		let has = |name: Atom| attrs.iter().any(|(a, _)| *a == name);
		deps.descendant_subjects(
			Feature::Has,
			node.tag(),
			(classes, &has),
			(classes, &has),
			root,
			out,
		)
	}
}

/// Computed values of every longhand for one element or pseudo-element.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
	/// In groups shared with the parent's, the undeclared style's and
	/// earlier versions of this style ([`groups`]).
	values:             Values,
	/// Custom properties in scope.
	pub vars:           Rc<Vars>,
	/// Some value read viewport units: a resize re-cascades the element
	/// ([`viewport_changed`]).
	pub reads_viewport: bool,
	/// Some declared value picked a `light-dark()` branch (directly or
	/// through `var()`): it computes differently under the other color
	/// scheme. An element without one takes an inherited `color-scheme`
	/// change as a copy instead of a cascade ([`spares`]).
	pub reads_scheme:   bool,
	/// Relative lengths that depend on the document root or font selection.
	length_reads:       LengthReads,
}

impl Default for ComputedStyle {
	fn default() -> Self {
		Self::initial()
	}
}

thread_local! {
	/// Every longhand at its initial value, parsed once per thread and again
	/// when longhands register ([`initial_style`]).
	static INITIAL: RefCell<Rc<ComputedStyle>> = RefCell::new(initial_now());
}

/// Every longhand registered so far at its initial value.
fn initial_now() -> Rc<ComputedStyle> {
	Rc::new(ComputedStyle {
		values:         Values::from_fn(groups::initial_value),
		vars:           Rc::default(),
		reads_viewport: false,
		reads_scheme:   false,
		length_reads:   LengthReads::default(),
	})
}

/// The shared initial style, rebuilt first when longhands registered since
/// it was built; otherwise one atomic load.
fn initial_style() -> Rc<ComputedStyle> {
	INITIAL.with_borrow_mut(|initial| {
		if !initial.values.covers_registered() {
			*initial = initial_now();
		}
		Rc::clone(initial)
	})
}

impl ComputedStyle {
	/// Every longhand at its initial value.
	pub fn initial() -> Self {
		(*initial_style()).clone()
	}

	/// Whether `other` differs from `self`, their custom properties judged
	/// by `vars`: what changed between the two maps ([`VarMask::between`],
	/// or the parent's change for a map that is the parent's), so a restyle
	/// does not compare them name by name again.
	fn differs(&self, other: &Self, vars: VarMask) -> bool {
		let Self { values, vars: map, reads_viewport, reads_scheme, length_reads } = self;
		*values != other.values
			|| *reads_viewport != other.reads_viewport
			|| *reads_scheme != other.reads_scheme
			|| *length_reads != other.length_reads
			|| (!Rc::ptr_eq(map, &other.vars) && !vars.is_empty())
	}

	/// Calls `f` with every longhand whose value differs between `self` and
	/// `other`, skipping the groups they share.
	pub(crate) fn for_each_difference(&self, other: &Self, f: impl FnMut(Property)) {
		self.values.for_each_difference(&other.values, f);
	}

	/// The computed writing mode and used inline direction for property mapping.
	pub(crate) fn writing_axes(&self) -> (Keyword, Keyword) {
		let mode = self
			.keyword(Property::WritingMode)
			.unwrap_or(Keyword::HorizontalTb);
		let direction = self.keyword(Property::Direction).unwrap_or(Keyword::Ltr);
		let direction = if direction == Keyword::Rtl
			&& vertical_writing_mode(mode)
			&& self.is(Property::TextOrientation, Keyword::Upright)
		{
			Keyword::Ltr
		} else {
			direction
		};
		(mode, direction)
	}

	/// The canonical longhand in this style's axes.
	#[inline]
	pub(crate) fn physical_property(&self, p: Property) -> Property {
		if p.is_logical() {
			let (mode, direction) = self.writing_axes();
			p.physical(mode, direction)
		} else {
			p
		}
	}

	/// The computed value of longhand `p`. Panics on shorthands and `Custom`.
	#[inline]
	pub fn get(&self, p: Property) -> &Value {
		self.values.get(self.physical_property(p))
	}

	/// Replaces the computed value of longhand `p`.
	pub fn set(&mut self, p: Property, value: Value) {
		let p = self.physical_property(p);
		self.values.set(p, value);
	}

	/// This style with the inherited longhands in `changed` taken from
	/// `parent`'s: what an element declaring none of them computes after
	/// its parent's changed ([`spares`]); `None` when it has them already.
	fn adopting(&self, parent: &Self, changed: &Longhands) -> Option<Self> {
		let mut out: Option<Self> = None;
		for_each_longhand(changed, |p| {
			if p.inherited() && self.get(p) != parent.get(p) {
				out.get_or_insert_with(|| self.clone())
					.set(p, parent.get(p).clone());
			}
		});
		out
	}

	/// [`Self::adopting`] in place.
	fn adopt(&mut self, parent: &Self, changed: &Longhands) {
		for_each_longhand(changed, |p| {
			if p.inherited() && self.get(p) != parent.get(p) {
				self.set(p, parent.get(p).clone());
			}
		});
	}

	/// Whether a value group in `groups` ([`group_mask`]) is not shared with
	/// `base`'s: some longhand in it may differ.
	pub(crate) fn departs(&self, base: &Self, groups: u64) -> bool {
		self.values.departs(&base.values, groups)
	}

	/// Iterates `(property, value)` over every longhand.
	pub fn iter(&self) -> impl Iterator<Item = (Property, &Value)> {
		Property::all_longhands().iter().map(|&p| (p, self.get(p)))
	}

	/// The value as a keyword, if it is one.
	#[inline]
	pub fn keyword(&self, p: Property) -> Option<Keyword> {
		match self.get(p) {
			Value::Keyword(k) => Some(*k),
			_ => None,
		}
	}

	/// Whether the value is keyword `k`.
	#[inline]
	pub fn is(&self, p: Property, k: Keyword) -> bool {
		self.keyword(p) == Some(k)
	}

	/// Whether `contain` turns on containment type `k` (`size`,
	/// `inline-size`, `layout`, `style` or `paint`), `strict` and `content`
	/// expanded; `size` implies `inline-size`. A size `container-type` adds
	/// style and size (or inline-size) containment but not layout
	/// containment: a query container is neither a stacking context nor the
	/// containing block of its absolute descendants (CSSWG, 2024).
	pub fn contains(&self, k: Keyword) -> bool {
		use Keyword as K;
		if matches!(k, K::Style | K::InlineSize | K::Size) {
			match self.keyword(Property::ContainerType) {
				Some(K::Size) => return true,
				Some(K::InlineSize) if k != K::Size => return true,
				_ => {},
			}
		}
		match self.get(Property::Contain) {
			Value::Keyword(K::Strict) => true,
			Value::Keyword(K::Content) => matches!(k, K::Layout | K::Style | K::Paint),
			Value::Keywords(list) => {
				list.contains(&k) || (k == K::InlineSize && list.contains(&K::Size))
			},
			_ => false,
		}
	}

	/// The color scheme the element's `light-dark()` colors took (its
	/// computed `color-scheme`).
	pub fn scheme(&self) -> Scheme {
		Scheme::of(self.get(Property::ColorScheme))
	}

	/// The value as a length, if it is one.
	pub fn length(&self, p: Property) -> Option<&Length> {
		match self.get(p) {
			Value::Length(l) => Some(l),
			_ => None,
		}
	}

	/// Resolves a length value to px with `percent_base` for percentages. `None`
	/// for keywords such as `auto` / `none` / `normal`. Numbers resolve as px
	/// (SVG-style unitless lengths).
	pub fn px_opt(&self, p: Property, percent_base: f32) -> Option<f32> {
		match self.get(p) {
			// Most computed lengths are px already: no context to build.
			Value::Length(Length::Px(px)) => Some(*px),
			Value::Length(l) => Some(l.resolve(&self.length_context(percent_base))),
			Value::Number(n) => Some(*n),
			_ => None,
		}
	}

	/// [`Self::px_opt`] with `auto`-like keywords as 0.
	pub fn px(&self, p: Property, percent_base: f32) -> f32 {
		self.px_opt(p, percent_base).unwrap_or(0.0)
	}

	/// The value as a number, if it is one (`opacity`, `flex-grow`,
	/// `line-height: 1.5`).
	pub fn number(&self, p: Property) -> Option<f32> {
		match self.get(p) {
			Value::Number(n) => Some(*n),
			Value::Integer(i) => Some(*i as f32),
			Value::Percentage(pc) => Some(pc / 100.0),
			_ => None,
		}
	}

	/// A color property with `currentcolor` resolved against `color`. Non-colors
	/// give transparent.
	pub fn color(&self, p: Property) -> Rgba {
		match self.get(p) {
			Value::Color(c) => *c,
			Value::Keyword(Keyword::CurrentColor) if p != Property::Color => {
				self.color(Property::Color)
			},
			_ => Rgba::new(0.0, 0.0, 0.0, 0.0),
		}
	}

	/// The computed font size in px.
	pub fn font_size(&self) -> f32 {
		self.px_opt(Property::FontSize, 16.0).unwrap_or(16.0)
	}

	/// The effective zoom: the product of every `zoom` from the root down.
	/// Computed lengths are already multiplied by it; layout multiplies
	/// natural sizes (images, inline `svg`, text fields) by it.
	pub fn zoom(&self) -> f32 {
		self.number(Property::Zoom).unwrap_or(1.0)
	}

	/// Length context for used-value resolution with `percent_base` for
	/// percentages. The cascade and animation overlay resolve contextual units
	/// before layout, so this needs only the local font and percent bases.
	pub fn length_context(&self, percent_base: f32) -> LengthContext {
		LengthContext { em: self.em(), percent_base, ..LengthContext::default() }
	}

	/// The px `em` of lengths in this style: its font size, 16 while that is
	/// not px yet.
	fn em(&self) -> f32 {
		match self.get(Property::FontSize) {
			Value::Length(Length::Px(px)) => *px,
			_ => 16.0,
		}
	}

	/// A custom property's text with `var()` substituted (`--side` →
	/// `"244px"`); `light-dark()` stays as written, see [`Self::var_value`].
	pub fn var(&self, name: &str) -> Option<&str> {
		self.vars.get(name).map(|v| &**v)
	}

	/// A custom property's value as a declaration using it sees it:
	/// `light-dark()` picked under this element's color scheme.
	pub fn var_value(&self, name: &str) -> Option<Cow<'_, str>> {
		Some(css::pick_light_dark(self.var(name)?, self.scheme()))
	}

	/// A custom property's value parsed as a color (`--accent` → its
	/// `Rgba`); `None` when unset or not a color. Painters reading a token
	/// every frame keep a [`VarColor`] instead.
	pub fn var_color(&self, name: &str) -> Option<Rgba> {
		css::Variables::color(&mut resolve::Inputs::new(&self.vars, self.scheme()), name)
	}

	/// A theme length or percentage in CSS units, before applying this element's
	/// zoom.
	pub fn var_length(&self, name: &str) -> Option<Length> {
		css::Variables::length(&mut resolve::Inputs::new(&self.vars, self.scheme()), name)
	}

	/// Snapshots the variables of a programmatic keyframe at animation start.
	pub(crate) fn resolve_binding(&self, binding: &css::BoundValue) -> Option<Value> {
		binding.resolve(&mut resolve::Inputs::new(&self.vars, self.scheme()))
	}
}

/// A custom property a painter reads as a color each frame: re-parsed only
/// when the property's text or the element's color scheme changes, so steady
/// frames allocate nothing.
#[derive(Clone, Debug, Default)]
pub struct VarColor {
	/// The property's text as last parsed.
	text:   Option<Box<str>>,
	/// The scheme it was parsed under.
	scheme: Scheme,
	/// The parsed color; `None` while unset or not a color.
	color:  Option<Rgba>,
}

impl VarColor {
	/// Brings the color up to date with `style`'s property `name`; true when
	/// it changed.
	pub fn sync(&mut self, style: &ComputedStyle, name: &str) -> bool {
		let now = style.var(name);
		let scheme = style.scheme();
		if self.text.as_deref() == now && self.scheme == scheme {
			return false;
		}
		self.text = now.map(Box::from);
		self.scheme = scheme;
		self.color = style.var_color(name);
		true
	}

	/// The color, or `fallback` while the property is unset or not a color.
	pub fn get(&self, fallback: Rgba) -> Rgba {
		self.color.unwrap_or(fallback)
	}

	/// The color, if the property is set to one.
	pub const fn color(&self) -> Option<Rgba> {
		self.color
	}
}

/// Cache key of `::selection` styles: the matched rules, the custom
/// properties in scope and whether the host's scheme is dark.
type SelectionKey = (SmallVec<[usize; 2]>, usize, bool);

/// Smallest `::selection` cache size that sweeps entries whose vars went.
const SELECTION_PRUNE_MIN: usize = 64;

/// Stylesheets, rule index and document-wide cascade state.
pub struct Styles {
	/// Something needs restyling (set by [`Document::mark_style`] and friends).
	pub dirty: bool,
	/// A style walk is running outside an extension hook
	/// ([`Styles::scopes_settled`]).
	walking: bool,
	/// Rules by subject feature.
	index: RuleIndex,
	/// `@keyframes` by name (later definitions win).
	keyframes: HashMap<String, Rc<SheetKeyframes>>,
	/// Longhands declared by any keyframe, conservatively retained after
	/// removal.
	keyframe_properties: Longhands,
	/// Sheets in cascade order (the user-agent sheet first), each with the
	/// rules and keyframes it filed so it can be dropped.
	sheets: Vec<SheetRecord>,
	container_sizes: RefCell<conditions::Containers>,
	uses_containers: bool,
	component_sheets: HashSet<(&'static str, &'static str)>,
	/// A developer's source override for sheets first mounted after reload.
	sheet_reader: Option<sheet::SheetReader>,
	/// What selectors test, for invalidation.
	deps: AncestorDeps,
	/// A sheet with `:has()` rules was removed or replaced; rebuild `deps` and
	/// the selector-level flags from the remaining sheets before the next walk.
	deps_stale: bool,
	/// The elements by what `deps` finds its subjects with.
	elements: ElementIndex,
	/// The `:has()` answers of the walk in progress ([`Styles::has_memo`]).
	has_memo: RefCell<HasMemo>,
	/// Longhands some rule sets to `inherit` explicitly (a compiled sheet's
	/// rule counts once it first matches, [`sheet::note`]).
	explicit_inherit: Cell<Longhands>,
	/// Some selector uses `:first-child` / `:last-child`.
	uses_position: bool,
	/// Some selector uses `:nth-*` / `:*-of-type`.
	uses_siblings: bool,
	/// The element extensions owning a longhand some rule, keyframe or
	/// inline style declares ([`crate::extension::owning`]), by
	/// [`crate::ExtensionId::bit`]. Like selector dependency flags,
	/// conservatively retained after removal. A compiled sheet's rule counts
	/// once it first matches ([`sheet::note`]).
	pub(crate) declared: Cell<u64>,
	/// Cascade slots handed out so far (UA included).
	sheet_count: u32,
	/// The next restyle re-matches and recomputes everything.
	full: bool,
	/// Every longhand at its initial value.
	initial: Rc<ComputedStyle>,
	/// Restyle walk state, kept to reuse its allocations.
	walk: Walk,
	/// Opted-in boundaries, so ordinary eager documents do no hidden-effect
	/// bookkeeping. Freed nodes leave it ([`freed`]).
	hidden_roots: HashSet<NodeId>,
	/// The `hidden_roots` that hid ([`hides`]) at the last restyle.
	hiding: HashSet<NodeId>,
	/// `hidden_roots` whose [`hides`] may have changed since the last
	/// restyle (repeats allowed): the only ones it re-checks.
	hiding_dirty: Vec<NodeId>,
	/// The boundaries that joined or left `hiding` since
	/// [`hiding_changed`] last took them (repeats allowed).
	hiding_moved: Vec<NodeId>,
	/// Boundaries [`update_hiding`] re-checked, for tests.
	#[cfg(test)]
	hiding_examined: usize,
	/// Counts style walks: an element that came in during the current count
	/// ([`HasSeen::fresh`]) has had no `:has()` marks consumed since.
	has_epoch: u64,
	/// Roots of trees built since the last walk whose changes wait for their
	/// anchor search ([`HasSeen::pending`], [`flush_has_changes`]).
	has_pending: Vec<NodeId>,
	/// Demand resolution publishes existing inputs, not a new DOM mutation.
	pub(crate) demand_resolution: bool,
	/// Shared `::selection` styles, with a weak handle on the vars they were
	/// computed from ([`Styles::cache_selection`]).
	selection_cache: HashMap<SelectionKey, (Weak<Vars>, Rc<ComputedStyle>)>,
	/// `selection_cache` size at which the next insert drops dead entries.
	selection_prune: usize,
	/// Elements whose styles read the viewport ([`note_lengths`]), so a
	/// resize visits them instead of the document ([`viewport_changed`]).
	/// Freed nodes leave it; one whose styles stopped reading goes at the
	/// next resize.
	viewport_readers: HashSet<NodeId>,
	/// Relative lengths are the only declarations that measure a font while
	/// styling.
	pub(crate) length_memos: LengthMemos,
	length_font_generation: u64,
	font_length_readers: HashSet<NodeId>,
	root_length_readers: HashSet<NodeId>,
	/// SVG raw lengths bypass the CSS cascade, but read the same font registry
	/// and the same document root. Registered lazily during SVG evaluation.
	pub(crate) svg_font_readers: RefCell<HashSet<NodeId>>,
	pub(crate) svg_root_readers: RefCell<HashSet<NodeId>>,
	/// Elements currently carrying `aria-modal="true"` (`attr_changed`/`freed`),
	/// so overlay placement (e.g. toasts clearing open modal sheets) does not
	/// scan the entire document tree on every tick.
	aria_modals: HashSet<NodeId>,
}

impl Default for Styles {
	fn default() -> Self {
		let mut styles = Self {
			dirty: true,
			walking: false,
			index: RuleIndex::default(),
			keyframes: HashMap::default(),
			keyframe_properties: [0; WORDS],
			sheets: Vec::new(),
			container_sizes: RefCell::default(),
			uses_containers: false,
			component_sheets: HashSet::default(),
			sheet_reader: None,
			deps: AncestorDeps::default(),
			deps_stale: false,
			elements: ElementIndex::default(),
			has_memo: RefCell::default(),
			explicit_inherit: Cell::new([0; WORDS]),
			uses_position: false,
			uses_siblings: false,
			declared: Cell::new(0),
			sheet_count: 0,
			full: true,
			initial: initial_style(),
			walk: Walk::default(),
			hidden_roots: HashSet::default(),
			hiding: HashSet::default(),
			hiding_dirty: Vec::new(),
			hiding_moved: Vec::new(),
			#[cfg(test)]
			hiding_examined: 0,
			has_epoch: 1,
			has_pending: Vec::new(),
			demand_resolution: false,
			selection_cache: HashMap::default(),
			selection_prune: SELECTION_PRUNE_MIN,
			viewport_readers: HashSet::default(),
			length_memos: LengthMemos::default(),
			length_font_generation: 0,
			font_length_readers: HashSet::default(),
			root_length_readers: HashSet::default(),
			svg_font_readers: RefCell::default(),
			svg_root_readers: RefCell::default(),
			aria_modals: HashSet::default(),
		};
		sheet::load_user_agent(&mut styles);
		styles
	}
}

impl Styles {
	/// The `@keyframes` block named `name` (the last registered one wins).
	pub fn keyframes(&self, name: &str) -> Option<&css::Keyframes> {
		self.sheet_keyframes(name).map(|keyframes| &keyframes.block)
	}

	/// [`Styles::keyframes`] as registered: with whether its sheet is a
	/// confined one.
	pub(crate) fn sheet_keyframes(&self, name: &str) -> Option<&SheetKeyframes> {
		self.keyframes.get(name).map(Rc::as_ref)
	}

	/// How many `@keyframes` names are registered (devtools' Memory panel).
	pub fn keyframes_len(&self) -> usize {
		self.keyframes.len()
	}

	/// A detached node already awaiting a match has no ancestors to mark.
	/// Keep observing `:has()` changes and edits that must wake a clean tree.
	pub(crate) fn needs_class_mark(&self, node: &Node, class: Atom) -> bool {
		if node.parent.is_none()
			&& self.dirty
			&& node.dirty.contains(Dirty::STYLE)
			&& !self.deps.tracks_has()
		{
			return false;
		}
		self.deps.tests_class(class)
	}

	/// Whether filling or emptying this element can change a selector match.
	pub(crate) fn tests_empty(&self, doc: &Document, node: NodeId) -> bool {
		self.deps.tests_empty(doc, node)
	}

	/// The element extensions owning a longhand some rule, keyframe or
	/// inline style declares, by [`crate::ExtensionId::bit`]: only they are
	/// asked to replace text ([`crate::ElementExtension::replace_text`]).
	pub(crate) const fn declared_extensions(&self) -> u64 {
		self.declared.get()
	}

	/// Records the extensions an inline style declares longhands of at
	/// authoring time, before the next restyle.
	pub(crate) fn declare_inline(&self, inline: &InlineStyle) {
		for declaration in inline.rest() {
			let owners = crate::extension::owning(declaration.property);
			self.declared.update(|declared| declared | owners);
		}
	}

	/// Whether flipping `flag` requires a style mark on `node`, in addition
	/// to any `:has()` anchors the change may affect.
	pub(crate) fn tests_state(&self, node: &Node, flag: ElementState) -> bool {
		self.deps.tests_state(node, flag)
	}

	/// Whether the scope state memoized since the walk began still holds
	/// ([`conditions::ScopeCache`]): no mutation is pending, or a walk is
	/// running outside a hook. The walk's own marks (generated children, which
	/// no selector sees, retimed animations) leave every element's matches as
	/// they were, so they must not send each later element up all its ancestors
	/// again.
	pub(super) const fn scopes_settled(&self) -> bool {
		self.walking || !self.dirty
	}

	/// Where the `:has()` tests of a running walk share their answers; `None`
	/// outside one and in an extension hook, where the tree may change
	/// between two tests.
	fn has_memo(&self) -> Option<&RefCell<HasMemo>> {
		self.walking.then_some(&self.has_memo)
	}

	/// Schedules a full re-match and recompute.
	fn invalidate_all(&mut self) {
		self.full = true;
		self.dirty = true;
		self.selection_cache.clear();
	}

	/// Caches the `::selection` style computed under `vars`. The entry holds
	/// them weakly: their allocation stays reserved, so the address in `key`
	/// cannot come back as other vars, yet the map itself goes with its last
	/// element. Entries whose vars went are dropped whenever the cache has
	/// doubled since the last sweep.
	fn cache_selection(&mut self, key: SelectionKey, vars: &Rc<Vars>, style: Rc<ComputedStyle>) {
		if self.selection_cache.len() >= self.selection_prune {
			self
				.selection_cache
				.retain(|_, (vars, _)| vars.strong_count() > 0);
			self.selection_prune = (2 * self.selection_cache.len()).max(SELECTION_PRUNE_MIN);
		}
		self
			.selection_cache
			.insert(key, (Rc::downgrade(vars), style));
	}

	/// Drops every sheet named `name`, its rules from the index and the
	/// `@keyframes` it introduced; returns how many sheets went.
	///
	/// Selector invalidation tables (`deps`, `uses_position`, `uses_siblings`,
	/// `uses_containers`) are rebuilt lazily before the next walk when a
	/// removed rule uses `:has()`; other accumulated flags (`explicit_inherit`,
	/// `declared`) stay conservatively set.
	fn remove_sheets(&mut self, name: &str) -> usize {
		let removed: Vec<SheetRecord> = self.sheets.extract_if(.., |s| &*s.name == name).collect();
		self.forget(&removed);
		removed.len()
	}

	/// Drops the sheet at `at` in cascade order, as
	/// [`Styles::remove_sheets`] drops sheets by name.
	fn remove_sheet_at(&mut self, at: usize) -> SheetRecord {
		let removed = self.sheets.remove(at);
		self.forget(std::slice::from_ref(&removed));
		removed
	}

	/// Drops the rules and `@keyframes` of `removed` sheets.
	fn forget(&mut self, removed: &[SheetRecord]) {
		if removed.is_empty() {
			return;
		}
		for key in removed.iter().filter_map(SheetRecord::component_key) {
			self.component_sheets.remove(&key);
		}
		for old in removed.iter().flat_map(|s| &s.keyframes) {
			if let Some(active) = self.keyframes.get_mut(old.block.name.as_str())
				&& Rc::ptr_eq(active, old)
			{
				if let Some(previous) = self
					.sheets
					.iter()
					.rev()
					.flat_map(|sheet| sheet.keyframes.iter().rev())
					.find(|keyframes| keyframes.block.name == old.block.name)
				{
					*active = Rc::clone(previous);
				} else {
					self.keyframes.remove(old.block.name.as_str());
				}
			}
		}
		self.index.remove_sheets(removed);
		if removed.iter().flat_map(|sheet| &sheet.rules).any(|rule| {
			rule
				.selectors
				.iter()
				.any(matching::CompiledSelector::uses_has)
				|| rule
					.conditions
					.as_deref()
					.is_some_and(conditions::Conditions::uses_has)
		}) {
			self.deps_stale = true;
		}
		if removed.iter().any(|s| !s.layers.is_empty()) {
			sheet::order_layers(self);
		}
	}

	/// Rebuilds selector invalidation dependencies from the remaining sheets
	/// after a sheet with `:has()` rules was removed or replaced.
	pub(super) fn ensure_deps(&mut self) {
		if !self.deps_stale {
			return;
		}
		self.deps_stale = false;
		// The remaining sheets test nothing the old tables did not.
		let grown = self.deps.grown;
		self.deps = self.deps.cleared_for_rebuild();
		self.uses_position = false;
		self.uses_siblings = false;
		self.uses_containers = false;
		let sheets = std::mem::take(&mut self.sheets);
		let mut host = None;
		let mut seen_groups = HashSet::default();
		for sheet in &sheets {
			for rule in &sheet.rules {
				conditions::record_rule_deps(
					self,
					&rule.selectors,
					rule.conditions.as_ref(),
					&mut host,
					&mut seen_groups,
				);
			}
		}
		self.sheets = sheets;
		self.deps.grown = grown;
	}
}

/// How a node is reached during a restyle walk.
#[derive(Clone, Copy, Debug, Default)]
struct Pass {
	/// Everything is recomputed (sheets or environment changed).
	full:           bool,
	/// Selectors must be re-evaluated (an ancestor's tested features changed).
	rematch:        bool,
	/// How the node's place among its siblings changed (`:nth-*`,
	/// `:first-child`…, `+`): what selectors testing that reach is
	/// re-matched ([`matching::AncestorDeps::sibling_change`]).
	placement:      Placement,
	/// The node's previous element sibling, as the walk passed it.
	prev:           Option<NodeId>,
	/// The parent's inheritance-relevant values changed.
	recascade:      bool,
	/// With `recascade`, the parent's changed longhands when a child whose
	/// own declarations do not read them keeps its style ([`spares`]).
	prune:          Option<Longhands>,
	/// The parent's custom properties that changed: a child keeping its
	/// values takes the new ones ([`revar`]).
	vars:           VarMask,
	/// The parent's computed style `Rc` changed (text nodes re-share it).
	parent_changed: bool,
	/// Descendants are resolving after being hidden, with no before-change
	/// style for CSS transitions.
	fresh:          bool,
	/// An explicit read needs current styles even below hidden boundaries.
	force:          bool,
}

/// Custom property names as a 64-bit hash filter: the variables a restyle
/// changed, so descendants whose declarations read none of them keep their
/// values. A false positive only recascades an element needlessly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VarMask(u64);

impl VarMask {
	/// Whether no variable changed.
	const fn is_empty(self) -> bool {
		self.0 == 0
	}

	/// The names whose values differ between `old` and `new` (empty when
	/// they are the same map).
	fn between(old: &Rc<Vars>, new: &Rc<Vars>) -> Self {
		if Rc::ptr_eq(old, new) {
			return Self::default();
		}
		Self(old.changed_bits(new))
	}

	/// Bitmask of every custom property name referenced via `var()` in `raw`.
	pub(super) fn of_raw(raw: &str) -> u64 {
		let mut mask = 0u64;
		css::for_each_var(raw, |name| mask |= vars::bit(name));
		mask
	}

	/// Whether declared value `raw` may read one of the variables.
	fn read_by(self, raw: &str) -> bool {
		let mut hit = false;
		css::for_each_var(raw, |name| hit |= self.0 & vars::bit(name) != 0);
		hit
	}

	/// Whether a precomputed `var_reads` bitmask overlaps with `self`.
	const fn overlaps(self, mask: u64) -> bool {
		self.0 & mask != 0
	}
}

/// A set of longhands (bit `i` is `Property::from_index(i)`).
type Longhands = [u64; WORDS];

/// Whether longhand `p` is in `set`.
const fn has_longhand(set: &Longhands, p: Property) -> bool {
	let i = p.index();
	set[i / 64] & (1 << (i % 64)) != 0
}

/// Calls `f` with every longhand in `set`.
fn for_each_longhand(set: &Longhands, mut f: impl FnMut(Property)) {
	for (word, &bits) in set.iter().enumerate() {
		let mut rest = bits;
		while rest != 0 {
			f(Property::from_index(word * 64 + rest.trailing_zeros() as usize));
			rest &= rest - 1;
		}
	}
}

/// Inherited longhands whose computed value, undeclared, is the parent's,
/// and that no other value's computation reads: a parent's change of these
/// reaches children declaring none of them as a copy ([`spares`]). They are
/// the ones toggled at runtime on whole subtrees (a disabled panel, a
/// passive card, a grab cursor, text on glass) and the ones a theme flip
/// changes on the root: `color` (`currentcolor` stays a keyword in every other
/// computed value; only `color: currentcolor` reads the parent's, and that
/// declares `color`) and `color-scheme` (read by `light-dark()`, so adoptable
/// only where nothing picked one: [`ComputedStyle::reads_scheme`]).
const ADOPTABLE: [Property; 6] = [
	Property::Cursor,
	Property::PointerEvents,
	Property::Visibility,
	Property::Color,
	Property::ColorScheme,
	Property::StencilVibrancy,
];

/// What a restyle of one node changed.
#[derive(Clone, Copy, Debug, Default)]
struct Change {
	/// `computed` was replaced.
	changed: bool,
	/// Container selection, local CSS units or an observed query result changed.
	query:   bool,
	/// Its custom properties that changed ([`Pass::vars`] of the children).
	vars:    VarMask,
	/// Children must recompute inherited values.
	inherit: bool,
	/// With `inherit`, the changed longhands when children may keep their
	/// style ([`Pass::prune`]).
	prune:   Option<Longhands>,
}

impl Change {
	/// This change followed by `later`, as children that saw neither take
	/// them: everything either changed.
	fn then(self, later: Self) -> Self {
		if !self.changed {
			return later;
		}
		if !later.changed {
			return self;
		}
		Self {
			changed: true,
			query:   self.query || later.query,
			vars:    VarMask(self.vars.0 | later.vars.0),
			inherit: self.inherit || later.inherit,
			prune:   self
				.prune
				.zip(later.prune)
				.map(|(a, b)| std::array::from_fn(|i| a[i] | b[i])),
		}
	}
}

/// Whether a change of the longhands in `set` reaches the children: one is
/// inherited, explicitly inherited somewhere, or `display` ([`diff`]).
fn reaches_children(doc: &Document, set: &Longhands) -> bool {
	let explicit = doc.styles.explicit_inherit.get();
	let mut reaches = false;
	for_each_longhand(set, |p| {
		reaches |= p.inherited() || has_longhand(&explicit, p) || p == Property::Display;
	});
	reaches
}

/// Restyle walk state.
#[derive(Debug, Default)]
struct Walk {
	/// Counting bloom filter of the ancestors of the element being visited.
	bloom:                Bloom,
	/// Subjects of the descendant invalidation sets of the visited element's
	/// ancestors whose tested features changed: a descendant matching one
	/// re-matches.
	subjects:             Vec<ActiveSubject>,
	/// Reused buffer of the subjects the visited element's own changes
	/// activate ([`activate_subjects`]).
	own_subjects:         Vec<ActiveSubject>,
	/// Union of necessary class bits of the active subjects, or all ones if
	/// any cannot be filtered by class. Restored on leaving each frame.
	subject_classes:      u64,
	/// The hidden boundary requested by an explicit style read.
	resolve:              Option<NodeId>,
	/// Publish only the current element; leave changes below it for the frame.
	reading_path:         bool,
	/// Elements that stopped being `display: none`.
	revealed:             Vec<NodeId>,
	/// Styled elements that became `display: none`.
	hid:                  Vec<NodeId>,
	/// The elements whose children the walk is in, outermost first: the
	/// walk's own stack ([`visit`]), kept for its allocation.
	frames:               Vec<Frame>,
	/// Set-associative MRU/LRU cache of cascade results, allocated
	/// lazily on first insert.
	shared:               Vec<Option<Shared>>,
	/// Viewport size the kept results were computed under.
	shared_viewport:      gfx::Size,
	/// Property/function registration count the kept results were computed
	/// under.
	shared_registrations: usize,
	/// Reused buffer of [`sheet::match_rules`].
	matched:              Vec<Matched>,
	/// Reused buffers of [`reach_subjects`].
	finder:               Finder,
}

/// Ways per bucket in [`Walk::shared`].
const SHARED_WAYS: usize = 4;
/// Start with 16 buckets. Only a document that would evict a style
/// needs the larger table.
const SHARED_SLOTS: usize = 16 * SHARED_WAYS;
const MAX_SHARED_SLOTS: usize = 64 * SHARED_WAYS;

/// A cascade result kept for elements with the same inputs ([`Walk::shared`]).
#[derive(Debug)]
struct Shared {
	/// The matched rules of the element that computed it.
	matched:     Vec<Matched>,
	/// Its parent's computed style, held so a pointer match is that style.
	parent:      Rc<ComputedStyle>,
	/// Its cascade took a reset longhand from the parent (`inherit`): only
	/// a parent equal in every value gives the same result.
	reads_reset: bool,
	/// The base style it stored.
	style:       Rc<ComputedStyle>,
	/// Its box was blockified.
	blockify:    bool,
	/// It was its first style: the cascade had no previous custom properties.
	first:       bool,
	/// Hash of `(element_rules, blockify)` for bucket lookup.
	hash:        u64,
	/// Whether any matched element rule declares a custom property.
	has_custom:  bool,
}

impl Shared {
	/// Whether a cascade under `parent` reads what the one that gave the
	/// style read of its parent: the same custom properties and equal
	/// inherited values (the same style, or another row's that differs in
	/// its own box only), and every value equal when a declaration took a
	/// reset one from it.
	fn reads_like(&self, parent: &Rc<ComputedStyle>) -> bool {
		Rc::ptr_eq(&self.parent, parent)
			|| (Rc::ptr_eq(&self.parent.vars, &parent.vars)
				&& if self.reads_reset {
					self.parent.values == parent.values
				} else {
					self.parent.values.inherits_alike(&parent.values)
				})
	}
}

/// Hashes the element rules of `matched` together with `blockify`.
fn hash_shared(matched: &[Matched], blockify: bool) -> u64 {
	let mut hasher = stencil_hash::hasher();
	blockify.hash(&mut hasher);
	for m in matched {
		if m.pseudo.is_none() {
			// Bucket collisions should depend on the sheet, not allocator
			// addresses. A hit still checks the identity of every rule.
			m.rule.position().hash(&mut hasher);
			m.specificity.hash(&mut hasher);
		}
	}
	hasher.finish()
}

/// Whether `kept` (element rules only) equals the element rules of `all`.
fn element_rules_eq(kept: &[Matched], all: &[Matched]) -> bool {
	let mut iter = all.iter().filter(|m| m.pseudo.is_none());
	for a in kept {
		let Some(b) = iter.next() else {
			return false;
		};
		if !(Rc::ptr_eq(&a.rule, &b.rule) && a.specificity == b.specificity) {
			return false;
		}
	}
	iter.next().is_none()
}
impl Walk {
	/// Could any active selector's subject occur in this inclusive subtree?
	const fn subjects_reach(&self, style: &NodeStyle) -> bool {
		self.subject_classes == u64::MAX || self.subject_classes & style.subtree_classes != 0
	}

	/// The table is nonempty and its bucket count is a power of two.
	fn shared_bucket(&mut self, hash: u64) -> &mut [Option<Shared>] {
		let base = (hash as usize & (self.shared.len() / SHARED_WAYS - 1)) * SHARED_WAYS;
		&mut self.shared[base..base + SHARED_WAYS]
	}

	/// Each old bucket splits into disjoint buckets under the wider mask.
	/// Its entries either move to the new slots or pack toward its start,
	/// so visiting in MRU order never overwrites an unvisited entry.
	fn grow_shared(&mut self) {
		self.shared.resize_with(MAX_SHARED_SLOTS, || None);
		for i in 0..SHARED_SLOTS {
			if let Some(entry) = self.shared[i].take() {
				let bucket = self.shared_bucket(entry.hash);
				let slot = bucket
					.iter_mut()
					.find(|s| s.is_none())
					.expect("bucket split");
				*slot = Some(entry);
			}
		}
	}

	/// A base style a cascade gave an earlier element that equals what the
	/// cascade would compute for element `node` (no inline style,
	/// presentational hints or animation, as the element giving it had none)
	/// under `parent` with `blockify`.
	///
	/// The cascade is a pure function of its input ([`CascadeInput`]): the
	/// matched rules (compared by rule identity, the entry holding them), the
	/// parent's computed style, `blockify`, the viewport, and the initial
	/// style, which never changes. Of the parent's style it reads the
	/// custom properties, the inherited values and, where a declaration says
	/// `inherit`, reset ones ([`Shared::reads_like`]): the children of rows
	/// that differ in their own boxes (an inline position) take one style.
	/// The inherited value groups of a style taken from under another
	/// parent are that parent's: equal, not shared with this one's.
	/// The previous custom properties only decide which equal `vars` map is
	/// returned: a styled element takes the style only when it holds that
	/// very map (the cascade would keep it), a first style when the giver's
	/// was a first style too or the map is the parent's (the one both
	/// cascades return then).
	fn shared_style(
		&mut self,
		n: &Node,
		parent: &Rc<ComputedStyle>,
		blockify: bool,
		hash: u64,
	) -> Option<Rc<ComputedStyle>> {
		if self.shared.is_empty() {
			return None;
		}
		let matched = &n.style.cache.matched;
		let bucket = self.shared_bucket(hash);
		let styled = n.style.styled;
		for way in 0..SHARED_WAYS {
			let Some(s) = &bucket[way] else {
				break;
			};
			if s.hash != hash || s.blockify != blockify {
				continue;
			}
			let vars_ok = if !s.has_custom {
				Rc::ptr_eq(&s.style.vars, &parent.vars)
			} else if styled {
				Rc::ptr_eq(&n.style.base.vars, &s.style.vars)
			} else {
				s.first || Rc::ptr_eq(&s.style.vars, &parent.vars)
			};
			if vars_ok && element_rules_eq(&s.matched, matched) && s.reads_like(parent) {
				let style = Rc::clone(&s.style);
				if way > 0 {
					bucket[..=way].rotate_right(1);
				}
				return Some(style);
			}
		}
		None
	}

	/// Keeps cascade result `kept` of an element with `matched` rules for
	/// later elements, replacing the least-recently-used entry in its bucket
	/// (reusing its rule list's allocation). `kept` comes without the rules,
	/// which are copied from `matched` (element rules only).
	fn keep_shared(&mut self, matched: &[Matched], mut kept: Shared) {
		if self.shared.is_empty() {
			self.shared.resize_with(SHARED_SLOTS, || None);
		} else if self.shared.len() == SHARED_SLOTS
			&& self.shared_bucket(kept.hash)[SHARED_WAYS - 1].is_some()
		{
			self.grow_shared();
		}
		kept.has_custom = matched
			.iter()
			.any(|m| m.pseudo.is_none() && m.rule.has_custom());
		let bucket = self.shared_bucket(kept.hash);
		let mut recycled = bucket[SHARED_WAYS - 1]
			.take()
			.map_or_else(Vec::new, |s| s.matched);
		recycled.clear();
		recycled.extend(matched.iter().filter(|m| m.pseudo.is_none()).cloned());
		kept.matched = recycled;
		bucket.rotate_right(1);
		bucket[0] = Some(kept);
	}

	/// Drops the kept cascade results (their rules were replaced).
	fn forget_shared(&mut self) {
		self.shared.clear();
	}

	/// Drops only viewport-dependent cascade results across a window resize,
	/// preserving non-viewport entries and keeping each bucket's `Some` prefix
	/// contiguous for [`Self::shared_style`].
	fn forget_viewport_shared(&mut self) {
		for bucket in self.shared.chunks_exact_mut(SHARED_WAYS) {
			let mut write = 0;
			for read in 0..SHARED_WAYS {
				let keep = bucket[read]
					.as_ref()
					.is_some_and(|s| !s.style.reads_viewport);
				if keep {
					if write != read {
						bucket.swap(write, read);
					}
					write += 1;
				} else {
					bucket[read] = None;
				}
			}
		}
	}
}

/// A cascade result: another element's with the same inputs, or computed
/// here.
#[expect(
	clippy::large_enum_variant,
	reason = "lives for one element's restyle; boxing would add an allocation to every cascade"
)]
enum Cascaded {
	/// Taken from [`Walk::shared_style`].
	Shared(Rc<ComputedStyle>),
	/// Computed by [`cascade`].
	Own(ComputedStyle),
}

impl Cascaded {
	/// The style as an `Rc`, allocating only one computed here.
	fn into_rc(self) -> Rc<ComputedStyle> {
		match self {
			Self::Shared(style) => style,
			Self::Own(style) => Rc::new(style),
		}
	}
}

impl std::ops::Deref for Cascaded {
	type Target = ComputedStyle;

	fn deref(&self) -> &ComputedStyle {
		match self {
			Self::Shared(style) => style.as_ref(),
			Self::Own(style) => style,
		}
	}
}

/// Re-runs the cascade for dirty nodes, starts transitions for changed values
/// and applies the animation overlay; marks layout/paint dirty according to
/// what changed.
pub(crate) fn restyle(doc: &mut Document) {
	restyle_for(doc, None);
}

/// A hook can mutate the tree and probe the cascade before returning. Suspend
/// the walk's exception for pending marks ([`Styles::scopes_settled`]) and
/// discard stale ancestor state before the walk resumes.
pub(crate) fn extension_hook<R>(doc: &mut Document, hook: impl FnOnce(&mut Document) -> R) -> R {
	if !doc.styles.walking {
		return hook(doc);
	}
	let generation = doc.generation();
	doc.styles.walking = false;
	let result = hook(doc);
	// Demand resolution keeps the generation still, whatever the hook changed.
	if doc.styles.demand_resolution || doc.generation() != generation {
		// The walk may style the trees the hook built: no later change may
		// take them for unstyled ones ([`HasSeen::fresh`]).
		flush_has_changes(doc);
		doc.styles.has_epoch += 1;
		doc.styles.index.clear_scope_cache();
		doc.styles.has_memo.get_mut().clear();
	}
	doc.styles.walking = true;
	result
}

/// Takes and prepares the reusable cascade state for either kind of walk.
#[expect(
	clippy::suspicious_operation_groupings,
	reason = "`shared_viewport` caches `doc.viewport`; the names differ on purpose"
)]
fn begin_walk(doc: &mut Document, full: bool) -> Walk {
	let styles = &mut doc.styles;
	styles
		.elements
		.sync(&mut doc.nodes, styles.deps.tested_attrs());
	let grown = std::mem::take(&mut styles.deps.grown);
	if !full {
		catch_up(doc, grown);
	}
	// Longhands registered since the last restyle: styles computed from now
	// on start from groups that hold them ([`groups`]).
	let initial = initial_style();
	let initial_changed = !Rc::ptr_eq(&initial, &doc.styles.initial);
	if initial_changed {
		doc.styles.initial = initial;
		doc.extensions.refresh_undeclared();
	}
	// The walk consumes `:has()` marks: changes in trees that came in before
	// it search anchors again ([`has_event`]).
	doc.styles.has_epoch += 1;
	let mut walk = std::mem::take(&mut doc.styles.walk);
	let registrations = css::registrations();
	if full || initial_changed || walk.shared_registrations != registrations {
		// New sheets or registrations: drop stale entries.
		walk.forget_shared();
		walk.shared_viewport = doc.viewport;
		walk.shared_registrations = registrations;
	} else if walk.shared_viewport != doc.viewport {
		// Viewport resize: keep styles that do not depend on viewport units.
		walk.forget_viewport_shared();
		walk.shared_viewport = doc.viewport;
	}
	doc.styles.has_memo.get_mut().clear();
	walk.bloom.ensure(doc.styles.deps.bloom_values);
	walk.subjects.clear();
	walk.subject_classes = 0;
	walk
}

/// Brings what the elements last matched with up to date in the features
/// selectors began to test (`grown`) without a full restyle: the next change
/// of one is told by comparing with it.
fn catch_up(doc: &mut Document, grown: matching::Grown) {
	if grown.siblings {
		// As if never hashed: the next change among them counts for all.
		for (_, n) in doc.nodes.iter_mut() {
			if let Some(cache) = n.style.cache.held_mut() {
				cache.place = 0;
				cache.prev = 0;
				cache.siblings = 0;
			}
		}
	}
	if grown.any {
		let outdated: Vec<NodeId> = doc
			.nodes
			.iter()
			.filter(|(id, n)| {
				n.style.styled
					&& n.pseudo.is_none()
					&& !n.is_text()
					&& !n.dirty.contains(Dirty::STYLE)
					&& n.style.cache.sig.outdated(doc, *id)
			})
			.map(|(id, _)| id)
			.collect();
		for node in outdated {
			doc.mark_own_style(node);
		}
	}
}

fn restyle_for(doc: &mut Document, resolve: Option<NodeId>) {
	sync_length_fonts(doc);
	flush_has_changes(doc);
	doc.styles.ensure_deps();
	let previous_demand = std::mem::replace(&mut doc.styles.demand_resolution, resolve.is_some());
	doc.styles.dirty = false;
	let walking = std::mem::replace(&mut doc.styles.walking, true);
	let full = std::mem::take(&mut doc.styles.full);
	let mut walk = begin_walk(doc, full);
	walk.resolve = resolve;
	let root = doc.root();
	let pass = Pass {
		full,
		rematch: full,
		placement: Placement::default(),
		prev: None,
		recascade: full,
		prune: None,
		vars: VarMask::default(),
		parent_changed: full,
		fresh: false,
		force: false,
	};
	// Nothing is marked from the root down: no node is entered.
	if !untouched(doc, root, &pass, &walk) {
		visit(doc, root, pass, &mut walk);
	}
	// The walk prunes the clean subtree of an element that stopped or started
	// rendering, so the CSS effects there stop, or the CSS animations
	// configured while hidden start, now: a pass samples the changed ones.
	let hid = !walk.hid.is_empty() && anim::stop_hidden(doc, &walk.hid);
	walk.hid.clear();
	let revealed = !walk.revealed.is_empty() && anim::start_revealed(doc, &walk.revealed);
	walk.revealed.clear();
	if hid || revealed {
		// An extension hook may have changed the document since the first
		// visit. What this one reveals stays in `walk.revealed` for the next
		// pass: nothing else starts the animations waiting on it.
		visit(doc, root, Pass::default(), &mut walk);
		walk.hid.clear();
	}
	doc.styles.walking = walking;
	doc.styles.walk = walk;
	update_hiding(doc);
	// Nothing parks while every opted-in boundary shows.
	if !doc.styles.hiding.is_empty() {
		anim::hide_deferred(doc);
	}
	// Generated-node bookkeeping during the walk may have re-set flags that the
	// walk then consumed.
	let clean = !doc.nodes[root]
		.dirty
		.intersects(Dirty::STYLE | Dirty::DESCENDANT | Dirty::ANIMATED);
	if clean && !doc.styles.full {
		doc.styles.dirty = false;
	}
	doc.styles.demand_resolution = previous_demand;
}

impl Document {
	/// Sets when `node`'s hidden descendants resolve
	/// ([`crate::Document::set_retention`]).
	pub(crate) fn set_styling(&mut self, node: NodeId, styling: Styling) {
		let on = styling == Styling::Deferred;
		let cache = &mut self.nodes[node].style.cache;
		if cache.defer_hidden != on {
			cache.defer_hidden = on;
			if on || may_skip(&self.nodes[node]) {
				add_root(&mut self.styles, node);
			} else {
				drop_root(&mut self.styles, node);
			}
			self.mark_style(node);
		}
	}

	/// Resolves live computed styles in `node`'s subtree, including omitted
	/// hidden ancestors, without forcing layout or advancing animation time.
	/// Normally a flush already resolved these values; this is only needed
	/// for explicit reads below a deferred boundary ([`Styling::Deferred`]).
	pub fn resolve_styles(&mut self, node: NodeId) {
		sync_length_fonts(self);
		if self.styles.dirty {
			restyle(self);
		}
		if self.styles.hidden_roots.is_empty() {
			return;
		}
		let root = match deferred_ancestor(self, node) {
			Some(root) => root,
			// Nothing above omitted `node`'s inputs, and the restyle above left
			// its subtree current: a forced pass would find nothing to replay.
			None
				if !self.styles.dirty
					&& self.styles.hiding_dirty.is_empty()
					&& !replays_below(self, node) =>
			{
				return;
			},
			None => node,
		};
		request_resolution(self, root);
		restyle_for(self, Some(root));
	}

	/// Publishes pending computed styles on the path to `node`, without
	/// laying out or draining unrelated dirty branches. Use
	/// [`Self::resolve_styles`] when the read includes its whole subtree.
	pub fn resolve_pending_styles(&mut self, node: NodeId) {
		sync_length_fonts(self);
		flush_has_changes(self);
		if !self.styles_pending(node) {
			return;
		}
		let path: SmallVec<[NodeId; 16]> = self.inclusive_ancestors(node).collect();
		if path.last().copied() != Some(self.root()) {
			return;
		}
		// Hidden retention replays omitted inputs and starts or parks animations
		// together. Generated nodes are synchronized by their host's cascade.
		if path.iter().any(|&id| {
			let n = &self.nodes[id];
			n.pseudo.is_some()
				|| n.style.cache.deferred
				|| n.style.cache.deferred_move
				|| n.style.cache.resume_animation
				|| hides(&self.nodes, id)
		}) {
			self.resolve_styles(node);
			return;
		}
		let full = self.styles.full;
		let mut walk = begin_walk(self, full);
		// Like a frame cascade, don't re-enter the same dirty pass from an
		// extension notified while publishing a computed style.
		self.styles.dirty = false;
		let walking = std::mem::replace(&mut self.styles.walking, true);
		walk.reading_path = true;
		walk.resolve = None;
		let mut pass =
			Pass { full, rematch: full, recascade: full, parent_changed: full, ..Pass::default() };
		let mut placement = false;
		for &id in path.iter().rev() {
			let n = &self.nodes[id];
			if pass.rematch
				|| pass.recascade
				|| (pass.parent_changed && n.is_text())
				|| !walk.subjects.is_empty()
				|| !n.style.styled
				|| n
					.dirty
					.intersects(Dirty::STYLE | Dirty::CASCADE | Dirty::ANIMATED)
			{
				let _ = enter(self, id, pass, &mut walk);
			}
			// Structural selectors match the live DOM, not the frame's old
			// sibling hashes. If the siblings change *back* before that frame,
			// it must still revisit styles sampled under this interim order.
			if placement {
				self.nodes[id].dirty.insert(Dirty::STYLE);
			}
			let n = &self.nodes[id];
			let cache = &n.style.cache;
			placement |=
				n.style.children_marked && (self.styles.uses_position || self.styles.uses_siblings);
			for subject in &cache.deferred_inputs.subjects {
				push_subject(&mut walk.subjects, subject.clone());
			}
			let change = cache.deferred_inputs.change;
			let next_full = pass.full || cache.deferred_full;
			pass = Pass {
				full: next_full,
				rematch: placement || pass.rematch || cache.deferred_rematch || next_full,
				recascade: next_full || change.inherit,
				parent_changed: next_full || change.changed,
				prune: if cache.deferred_full {
					None
				} else {
					change.prune
				},
				vars: change.vars,
				..Pass::default()
			};
			if !n.is_text() {
				walk.bloom.push(n);
			}
		}
		if placement {
			request_resolution(self, node);
		}
		walk.reading_path = false;
		self.styles.walking = walking;
		self.styles.dirty = true;
		let visibility_changed = !walk.revealed.is_empty() || !walk.hid.is_empty();
		self.styles.walk = walk;
		// A display change has document-wide animation lifecycle work, even
		// for clean descendants. Consume it via the ordinary pipeline.
		if visibility_changed {
			self.resolve_styles(node);
		}
	}

	/// Whether a pending style change may reach `node` or one of its
	/// ancestors ([`may_restyle`]): what [`Self::resolve_pending_styles`]
	/// would resolve. Lets a caller skip costlier checks of its own when
	/// the computed styles are already current.
	#[must_use]
	pub fn styles_pending(&self, node: NodeId) -> bool {
		(self.styles.dirty && (!self.styles.has_pending.is_empty() || may_restyle(self, node)))
			|| (!self.styles.font_length_readers.is_empty()
				&& self.styles.length_font_generation != self.fonts.cascade_generation())
	}
}

/// Whether a forced resolution of `node`'s subtree would replay anything
/// there: a node in it omitted its descendants, hides them now, moved out
/// of a deferred subtree or parked its animations for a reveal.
fn replays_below(doc: &Document, node: NodeId) -> bool {
	let mut stack: SmallVec<[NodeId; 32]> = SmallVec::new();
	stack.push(node);
	while let Some(id) = stack.pop() {
		let n = &doc.nodes[id];
		let cache = &n.style.cache;
		let pending = cache.deferred || cache.deferred_move || cache.resume_animation;
		if pending || hides(&doc.nodes, id) {
			return true;
		}
		stack.extend_from_slice(&n.children);
	}
	false
}

/// The outermost deferred ancestor of `node`, including itself.
fn deferred_ancestor(doc: &Document, node: NodeId) -> Option<NodeId> {
	let mut at = Some(node);
	let mut deferred = None;
	while let Some(id) = at {
		let n = &doc.nodes[id];
		if n.style.cache.deferred {
			deferred = Some(id);
		}
		at = n.parent;
	}
	deferred
}

/// Resolves pending hidden inputs before an API samples a node's base style.
/// Unlike `resolve_styles`, this leaves ordinary eager callers unchanged.
pub(crate) fn resolve_deferred(doc: &mut Document, node: NodeId) {
	if doc.styles.hidden_roots.is_empty() {
		return;
	}
	let Some(root) = deferred_ancestor(doc, node) else {
		return;
	};
	request_resolution(doc, root);
	restyle_for(doc, Some(root));
}

/// Queues a node for child bookkeeping or a demand read through the normal
/// ancestor walk, without reporting a DOM change or re-matching the node.
fn request_resolution(doc: &mut Document, node: NodeId) {
	let mut at = Some(node);
	while let Some(id) = at {
		doc.nodes[id].dirty.insert(Dirty::DESCENDANT);
		at = doc.nodes[id].parent;
		if let Some(parent) = at {
			child_dirty(&mut doc.nodes, parent, id);
		}
	}
	doc.styles.dirty = true;
}

/// Whether `node` is a boundary that hides its subtree now: opted in
/// ([`Styling::Deferred`]) and `display: none`, or skipping its
/// contents ([`crate::visibility`]).
pub(crate) fn hides(nodes: &Nodes, node: NodeId) -> bool {
	let n = &nodes[node];
	(n.style.cache.defer_hidden && n.style.computed.is(Property::Display, Keyword::None))
		|| crate::visibility::skips(n)
}

/// Whether `node`'s `content-visibility` may skip its contents (`auto` or
/// `hidden`): a hidden boundary of its own.
fn may_skip(node: &Node) -> bool {
	crate::visibility::used(node.tag(), &node.style.computed) != Keyword::Visible
}

/// Registers `node` as a hidden boundary while its `content-visibility` may
/// skip its contents (`on`).
pub(crate) fn content_visibility_changed(doc: &mut Document, node: NodeId, on: bool) {
	if on {
		add_root(&mut doc.styles, node);
	} else if doc.nodes[node].style.cache.defer_hidden {
		hiding_touched(doc, node);
	} else {
		drop_root(&mut doc.styles, node);
	}
}

/// Registers `node` as a hidden boundary; the next restyle checks whether it
/// hides.
fn add_root(styles: &mut Styles, node: NodeId) {
	styles.hidden_roots.insert(node);
	styles.hiding_dirty.push(node);
}

/// Unregisters `node` as a hidden boundary, which then hides nothing.
fn drop_root(styles: &mut Styles, node: NodeId) {
	if styles.hidden_roots.remove(&node) && styles.hiding.remove(&node) {
		styles.hiding_moved.push(node);
	}
}

/// Drops a freed node from the hidden boundaries.
pub(crate) fn freed(styles: &mut Styles, node: NodeId) {
	styles.container_sizes.get_mut().forget(node);
	if !styles.hidden_roots.is_empty() {
		drop_root(styles, node);
	}
	if !styles.viewport_readers.is_empty() {
		styles.viewport_readers.remove(&node);
	}
	styles.font_length_readers.remove(&node);
	styles.root_length_readers.remove(&node);
	styles.svg_font_readers.get_mut().remove(&node);
	styles.svg_root_readers.get_mut().remove(&node);
	if !styles.aria_modals.is_empty() {
		styles.aria_modals.remove(&node);
	}
}

/// Registers the nonlocal length bases used by an element's styles.
fn note_lengths(doc: &mut Document, node: NodeId) {
	let n = &doc.nodes[node];
	if n.is_text() || n.pseudo.is_some() {
		return;
	}
	let s = &n.style;
	if s.base.reads_viewport || s.computed.reads_viewport || pseudo_reads_viewport(s) {
		doc.styles.viewport_readers.insert(node);
	}
	if reads_length(s, |r| r.font) {
		doc.styles.font_length_readers.insert(node);
	} else if !doc.styles.font_length_readers.is_empty() {
		doc.styles.font_length_readers.remove(&node);
	}
	if reads_length(s, |r| r.root) {
		doc.styles.root_length_readers.insert(node);
	} else if !doc.styles.root_length_readers.is_empty() {
		doc.styles.root_length_readers.remove(&node);
	}
}

fn reads_length(style: &NodeStyle, read: impl Fn(LengthReads) -> bool) -> bool {
	read(style.base.length_reads)
		|| read(style.computed.length_reads)
		|| pseudo_styles(style).any(|s| read(s.length_reads))
}

fn invalidate_length_readers(doc: &mut Document, readers: &HashSet<NodeId>, skip: Option<NodeId>) {
	for &node in readers {
		if Some(node) != skip {
			let animated = !doc.nodes[node].anim.overlay().is_empty();
			doc.mark_cascade(node);
			if animated {
				doc.mark_animated(node);
			}
		}
	}
}

fn repaint_svg_length_readers(doc: &mut Document, readers: &HashSet<NodeId>) {
	for &node in readers {
		doc.mark_repaint(node);
	}
}

/// Font registration changes can alter `ch` et al. without a DOM mutation.
pub(crate) fn sync_length_fonts(doc: &mut Document) {
	let generation = doc.fonts.cascade_generation();
	if doc.styles.length_font_generation == generation {
		return;
	}
	doc.styles.length_font_generation = generation;
	doc.styles.walk.forget_shared();
	doc.styles
		.selection_cache
		.retain(|_, (_, style)| !style.length_reads.font);
	let readers = std::mem::take(&mut doc.styles.font_length_readers);
	invalidate_length_readers(doc, &readers, None);
	doc.styles.font_length_readers = readers;
	let svg = std::mem::take(doc.styles.svg_font_readers.get_mut());
	repaint_svg_length_readers(doc, &svg);
	*doc.styles.svg_font_readers.get_mut() = svg;
}

fn root_length_basis_changed(doc: &mut Document, walk: &mut Walk, old: &ComputedStyle) {
	let root = doc.root();
	let new = &doc.nodes[root].style.computed;
	let mut changed = false;
	old.for_each_difference(new, |p| {
		changed |= cascade::font_property(p)
			|| matches!(p, Property::FontSize | Property::LineHeight | Property::Zoom);
	});
	if !changed {
		return;
	}
	walk.forget_shared();
	doc.styles
		.selection_cache
		.retain(|_, (_, style)| !style.length_reads.root);
	let readers = std::mem::take(&mut doc.styles.root_length_readers);
	invalidate_length_readers(doc, &readers, Some(root));
	doc.styles.root_length_readers = readers;
	let svg = std::mem::take(doc.styles.svg_root_readers.get_mut());
	repaint_svg_length_readers(doc, &svg);
	*doc.styles.svg_root_readers.get_mut() = svg;
}

/// Notes that an input of [`hides`] changed for `node` (its skipped state):
/// the next restyle re-checks it if it is a hidden boundary.
pub(crate) fn hiding_touched(doc: &mut Document, node: NodeId) {
	let styles = &mut doc.styles;
	if styles.hidden_roots.contains(&node) {
		styles.hiding_dirty.push(node);
	}
}

/// [`hiding_touched`] when `node`'s computed style goes from `old` to `new`
/// and that changes what [`hides`] reads (`display: none`, a used
/// `content-visibility: hidden`).
fn restyled_boundary(doc: &mut Document, node: NodeId, old: &ComputedStyle, new: &ComputedStyle) {
	if doc.styles.hidden_roots.is_empty() {
		return;
	}
	let tag = doc.nodes[node].tag();
	let reads = |s: &ComputedStyle| {
		(s.is(Property::Display, Keyword::None), crate::visibility::used(tag, s) == Keyword::Hidden)
	};
	if reads(old) != reads(new) {
		hiding_touched(doc, node);
	}
}

/// Re-checks [`hides`] for the boundaries whose inputs changed since the
/// last restyle, not for every boundary, keeping `hiding` current.
fn update_hiding(doc: &mut Document) {
	let nodes = &doc.nodes;
	let styles = &mut doc.styles;
	for id in styles.hiding_dirty.drain(..) {
		#[cfg(test)]
		{
			styles.hiding_examined += 1;
		}
		let now = styles.hidden_roots.contains(&id) && nodes.contains_key(id) && hides(nodes, id);
		let moved = if now {
			styles.hiding.insert(id)
		} else {
			styles.hiding.remove(&id)
		};
		if moved {
			styles.hiding_moved.push(id);
		}
	}
}

/// Resolves the contents a skipped element deferred now that it is
/// relevant: the next restyle replays them like a revealed hidden boundary.
pub(crate) fn reveal_skipped(doc: &mut Document, node: NodeId) {
	request_resolution(doc, node);
}

/// Whether a hidden boundary's ancestry answers need to be revisited.
pub(crate) const fn hiding_changed_since_park(doc: &Document) -> bool {
	!doc.styles.hiding_moved.is_empty()
}

/// Moves into `out` the boundaries that started or stopped hiding
/// ([`hides`]) since the last call: the answers of [`hidden_boundary_memo`]
/// hold across passes but for those boundaries' subtrees (and moved ones).
pub(crate) fn hiding_changed(doc: &mut Document, out: &mut Vec<NodeId>) {
	out.append(&mut doc.styles.hiding_moved);
}

/// Whether the pending restyle may change the computed style of `node` or an
/// ancestor (all a text replacement reads,
/// [`Document::resolve_pending_styles`]): one of them is marked (classes,
/// attributes, state, inline style, animated or viewport-read values), had its
/// child list or a sibling-tested feature of a child change ([`child_marked`];
/// removals mark the parent), or defers hidden descendants; or everything
/// restyles. Elsewhere a pending change reaches none of them.
pub(crate) fn may_restyle(doc: &Document, node: NodeId) -> bool {
	doc.styles.full
		|| doc.inclusive_ancestors(node).any(|id| {
			let n = &doc.nodes[id];
			let cache = &n.style.cache;
			n.dirty
				.intersects(Dirty::STYLE | Dirty::CASCADE | Dirty::ANIMATED)
				|| (id != node
					&& (cache.refresh_children
						|| (n.style.children_marked
							&& (doc.styles.uses_position || doc.styles.uses_siblings))))
				|| cache.deferred
				|| cache.deferred_move
		})
}

/// Whether an opted-in hidden ancestor excludes `node` from rendering.
pub(crate) fn hidden_boundary(nodes: &Nodes, node: NodeId) -> bool {
	let mut at = nodes[node].parent;
	while let Some(id) = at {
		if hides(nodes, id) {
			return true;
		}
		at = nodes[id].parent;
	}
	false
}

/// [`hidden_boundary`] for many nodes in one pass: `memo` keeps, for every
/// node walked, whether it or an ancestor hides, so an ancestor the nodes
/// share is walked once per pass instead of once per node below it. The
/// answers hold while no node moves and no boundary shows or hides; `path`
/// is scratch.
pub(crate) fn hidden_boundary_memo(
	nodes: &Nodes,
	node: NodeId,
	memo: &mut HashMap<NodeId, bool>,
	path: &mut Vec<NodeId>,
) -> bool {
	path.clear();
	let mut at = nodes[node].parent;
	let hidden = loop {
		let Some(id) = at else {
			break false;
		};
		if let Some(&known) = memo.get(&id) {
			break known;
		}
		path.push(id);
		if hides(nodes, id) {
			break true;
		}
		at = nodes[id].parent;
	};
	memo.extend(path.drain(..).map(|id| (id, hidden)));
	hidden
}

/// Whether [`deferred_animation`] parked `node`'s CSS effects for the reveal
/// and no pass has resolved it since.
pub(crate) fn awaits_reveal(nodes: &Nodes, node: NodeId) -> bool {
	nodes[node].style.cache.resume_animation
}

/// Carries invalidation out of a hidden boundary before the old parent is
/// unlinked. Reparenting cannot discard its unpublished inherited values.
pub(crate) fn moving(doc: &mut Document, node: NodeId) {
	if !doc.styles.hidden_roots.is_empty() && deferred_ancestor(doc, node).is_some() {
		doc.nodes[node].style.cache.deferred_move = true;
	}
}

/// Invalidation that would be lost by omitting a boundary's children.
#[derive(Clone, Copy)]
struct DeferredPlan {
	/// Everything below recomputes ([`Pass::full`]).
	full:    bool,
	/// Every descendant re-matches.
	rematch: bool,
	/// What the boundary's restyle changed.
	change:  Change,
	/// A descendant is dirty.
	dirty:   bool,
	/// The boundary's display before this pass.
	display: Option<Keyword>,
}

/// Records sparse animation work beneath an omitted boundary, without
/// scheduling a visible ancestor pass: on reveal the node's CSS effects
/// resume where the timeline is, and the ones never started start.
pub(crate) fn deferred_animation(doc: &mut Document, node: NodeId) {
	doc.nodes[node].style.cache.resume_animation = true;
	doc.nodes[node].dirty.insert(Dirty::ANIMATED);
	let mut child = node;
	let mut at = doc.nodes[node].parent;
	while let Some(id) = at {
		child_dirty(&mut doc.nodes, id, child);
		if hides(&doc.nodes, id) {
			doc.nodes[id].style.cache.deferred_dirty = true;
			break;
		}
		let n = &mut doc.nodes[id];
		n.dirty.insert(Dirty::DESCENDANT);
		child = id;
		at = n.parent;
	}
}

/// Marks the elements below `node` that have CSS animations to be retimed
/// ([`anim::retime`]) after `node`'s [`Document::retime_subtree`] delay
/// changed: what an `animation-delay` rule on `node *` would restyle every
/// descendant for, only these update, when the walk reaches them (the next
/// pass, or on the reveal of a hidden boundary on the way, as any dirty
/// path).
pub(crate) fn retime_below(doc: &mut Document, node: NodeId) {
	let targets = anim::css_animated_under(&doc.nodes, &doc.anim, node);
	if targets.is_empty() {
		return;
	}
	for id in targets {
		let n = &mut doc.nodes[id];
		n.style.cache.retime = true;
		n.dirty.insert(Dirty::ANIMATED);
		let mut child = id;
		let mut at = n.parent;
		while let Some(p) = at {
			child_dirty(&mut doc.nodes, p, child);
			if p == node {
				break;
			}
			let n = &mut doc.nodes[p];
			n.dirty.insert(Dirty::DESCENDANT);
			child = p;
			at = n.parent;
		}
	}
	let mut at = Some(node);
	while let Some(id) = at {
		let n = &mut doc.nodes[id];
		if n.dirty.contains(Dirty::DESCENDANT) {
			break;
		}
		n.dirty.insert(Dirty::DESCENDANT);
		at = n.parent;
		if let Some(parent) = at {
			child_dirty(&mut doc.nodes, parent, id);
		}
	}
	doc.styles.dirty = true;
}

/// Omits hidden children without discarding sparse dirty paths or promoting
/// the boundary's own changes (a hide/show, inherited values) into a full
/// subtree cascade: the reveal recascades what their union reaches. Active
/// descendant invalidation subjects (a hidden pane losing `:hover`) are kept
/// for the reveal, which re-matches only what they reach.
fn defer_children(
	doc: &mut Document,
	node: NodeId,
	force: bool,
	subjects: usize,
	plan: DeferredPlan,
	walk: &mut Walk,
) -> bool {
	if force || !hides(&doc.nodes, node) {
		return false;
	}
	let n = &doc.nodes[node];
	let has_children = !n.children.is_empty();
	let cache = &mut doc.nodes[node].style.cache;
	if !cache.deferred && !cache.refresh_children {
		cache.deferred_display = plan.display;
	}
	cache.deferred = has_children;
	cache.deferred_full |= plan.full;
	cache.deferred_rematch |= plan.rematch;
	cache.deferred_dirty |= plan.dirty;
	let rematch = cache.deferred_full || cache.deferred_rematch;
	let inputs = &mut *cache.deferred_inputs;
	inputs.change = inputs.change.then(plan.change);
	if rematch {
		// The replay re-matches everything the subjects reach.
		inputs.subjects.clear();
	} else if has_children {
		for subject in &walk.subjects {
			push_subject(&mut inputs.subjects, subject.clone());
		}
	}
	walk.subjects.truncate(subjects);
	clear_style_flags(doc, node);
	true
}

/// Clears the flags the style stage consumes.
fn clear_style_flags(doc: &mut Document, node: NodeId) {
	let n = &mut doc.nodes[node];
	n.dirty
		.remove(Dirty::STYLE | Dirty::DESCENDANT | Dirty::ANIMATED | Dirty::CASCADE);
	// Text nodes hold no cache, so these are false already.
	if let Some(cache) = n.style.cache.held_mut() {
		cache.deferred_move = false;
		cache.reached = false;
		cache.resume_animation = false;
	}
}

/// The longhand a live SVG hint sets; dimensions on other tags remain geometry.
fn presentation_property(tag: Tag, name: Atom) -> Option<Property> {
	let property = css::svg::presentation_property(&name.text())?;
	if !css::svg::geometry_presentation_applies(property, tag.name()) {
		return None;
	}
	match property {
		Property::Width | Property::Height
			if !matches!(
				tag,
				Tag::Svg | Tag::SvgElement(SvgElement::Use | SvgElement::Symbol | SvgElement::Image)
			) =>
		{
			None
		},
		// The SVG painter resolves mask attributes in SVG user space, not as CSS
		// images.
		Property::MaskImage if name.is("mask") => None,
		property => Some(property),
	}
}

/// Presentational hints of an SVG element: its valid presentation attributes
/// as author-level declarations (empty for other elements).
fn presentational_hints(n: &Node) -> SmallVec<[css::Declaration; 4]> {
	let mut out = SmallVec::new();
	if n.attrs.is_empty() {
		return out;
	}
	let Some(tag) = n.tag() else {
		return out;
	};
	if !(tag == Tag::Svg || tag.is_svg_content()) {
		return out;
	}
	if let Some(atom) = Atom::lookup("xml:space")
		&& let Some(space) = n.attr(atom).and_then(crate::AttrValue::text)
		&& let Some(space) = stencil_svg::eval::xml_space(&space)
	{
		out.push(css::Declaration {
			property:  Property::WhiteSpace,
			value:     DeclValue::Value(Value::Keyword(if space == "pre" {
				Keyword::Pre
			} else {
				Keyword::Normal
			})),
			important: false,
		});
	}
	// A shorthand is the default for any longhand not individually set.
	for shorthand in [Property::Marker, Property::Overflow] {
		let Some(text) = Atom::lookup(shorthand.name())
			.and_then(|atom| n.attr(atom))
			.and_then(crate::AttrValue::text)
		else {
			continue;
		};
		let longhands = shorthand.longhands();
		if let Some(value) = css::svg::parse_presentation(longhands[0], &text) {
			for &property in longhands {
				out.push(css::Declaration {
					property,
					value: DeclValue::Value(value.clone()),
					important: false,
				});
			}
		} else {
			out.extend(var_hint(shorthand, &text));
		}
	}
	for (name, value) in &n.attrs {
		let Some(property) = presentation_property(tag, *name) else {
			continue;
		};
		if property == Property::D {
			let parsed = n.style.svg_path_hint.get_or_init(|| {
				Rc::new(
					value
						.text()
						.and_then(|text| css::svg::parse_presentation(property, &text)),
				)
			});
			if let Some(parsed) = parsed.as_ref() {
				out.push(css::Declaration {
					property,
					value: DeclValue::Value(parsed.clone()),
					important: false,
				});
			} else if let Some(text) = value.text() {
				out.extend(var_hint(property, &text));
			}
			continue;
		}
		if let AttrValue::Num(number) = value
			&& matches!(
				property,
				Property::Cx
					| Property::Cy
					| Property::R
					| Property::Rx
					| Property::Ry
					| Property::X
					| Property::Y
			) {
			#[expect(clippy::cast_possible_truncation, reason = "SVG geometry uses f32 coordinates")]
			let number = *number as f32;
			if number.is_finite()
				&& let Some(value) = property.number_value(number)
			{
				out.push(css::Declaration {
					property,
					value: DeclValue::Value(value),
					important: false,
				});
			}
			continue;
		}
		let Some(text) = value.text() else {
			continue;
		};
		let value = if property == Property::Transform {
			stencil_svg::units::transform_hint(&text)
		} else {
			css::svg::parse_presentation(property, &text)
		};
		if let Some(value) = value {
			out.push(css::Declaration { property, value: DeclValue::Value(value), important: false });
		} else {
			out.extend(var_hint(property, &text));
		}
	}
	out
}

/// The hint of presentation attribute text `text` for `property` that does
/// not parse as a value but uses `var()`: kept for substitution at
/// computed-value time and then parsed as a CSS value, as Firefox and WebKit
/// do (w3c/svgwg#1031). `None` for text without `var()`.
fn var_hint(property: Property, text: &str) -> Option<css::Declaration> {
	(text.contains('(') && css::contains_var(text)).then(|| css::Declaration {
		property,
		value: DeclValue::Unresolved(text.into()),
		important: false,
	})
}

/// Whether an attribute of SVG element `n` (its [`presentational_hints`])
/// reads a variable in `changed`.
fn hints_read(n: &Node, changed: VarMask) -> bool {
	n.tag()
		.is_some_and(|tag| tag == Tag::Svg || tag.is_svg_content())
		&& n
			.attrs
			.iter()
			.any(|(_, value)| value.text().is_some_and(|text| changed.read_by(&text)))
}

fn lengths(doc: &Document, on_root: bool) -> Lengths<'_> {
	Lengths {
		source:   LengthSource {
			memos: &doc.styles.length_memos,
			fonts: FontSource::Document(&doc.fonts),
		},
		viewport: doc.viewport,
		root:     (!on_root).then(|| &*doc.nodes[doc.root()].style.computed),
	}
}

impl NodeStyle {
	/// Before the first walk both lower bounds are zero. There is no
	/// earlier child to record and no need to allocate a matching cache.
	fn mark_child(&mut self, index: usize, element: bool) {
		self.children_marked |= element;
		if let Some(cache) = self.cache.held_mut() {
			cache.dirty_from = cache.dirty_from.min(index);
			if element {
				cache.marked_from = cache.marked_from.min(index);
			}
		}
	}

	pub(crate) fn has_starting(&self) -> bool {
		self.cache.has_starting
	}

	/// The cascade was marked for more than typed inline writes
	/// ([`NodeCache::inline_patch`]).
	pub(crate) fn forget_inline_patch(&mut self) {
		if let Some(cache) = self.cache.held_mut() {
			cache.inline_patch = None;
		}
	}
}

/// The synthetic before-change style for first presentation. Never stored as
/// the base style: inheritance, selection and subsequent transitions see the
/// ordinary cascade.
pub(crate) fn starting_style(doc: &Document, node: NodeId) -> Option<ComputedStyle> {
	let n = &doc.nodes[node];
	if !n.style.has_starting() {
		return None;
	}
	let root = node == doc.root();
	let parent = n.parent.map(|p| &doc.nodes[p]);
	let host = if n.pseudo.is_some() { parent? } else { n };
	let parent = parent.map(|n| &*n.style.computed);
	let hints = presentational_hints(n);
	Some(cascade(&CascadeInput {
		starting: true,
		matched: &host.style.cache.matched,
		pseudo: n.pseudo,
		inline: n.inline.as_deref(),
		hints: &hints,
		parent,
		initial: &doc.styles.initial,
		lengths: lengths(doc, root),
		blockify: root
			|| n.pseudo != Some(PseudoElement::Marker)
				&& n.parent.is_some_and(|p| lays_out_items(doc, p)),
		svg_content: n.pseudo.is_none() && doc.is_svg_content(node),
		old_vars: None,
		old_values: None,
		reads_reset: Cell::new(false),
	}))
}

/// Computes an SVG node's style in its actual viewport, under the parent
/// used by the evaluator. Selectors match the original DOM even for a use
/// instance.
pub(crate) fn svg_instance_style<'a>(
	doc: &'a Document,
	node: NodeId,
	parent: &'a ComputedStyle,
	viewport: gfx::Size,
	source: LengthSource<'a>,
) -> ComputedStyle {
	let n = doc.node(node);
	let hints = presentational_hints(n);
	let mut style = cascade(&CascadeInput {
		starting:    false,
		matched:     &n.style.cache.matched,
		pseudo:      None,
		inline:      n.inline.as_deref(),
		hints:       &hints,
		parent:      Some(parent),
		initial:     &doc.styles.initial,
		lengths:     Lengths { viewport, source, ..lengths(doc, false) },
		blockify:    false,
		svg_content: true,
		old_vars:    Some(&n.style.base.vars),
		old_values:  Some(&n.style.base.values),
		reads_reset: Cell::new(false),
	});
	cascade::apply_overlay(
		&mut style,
		n.anim.overlay(),
		Lengths { viewport, source, ..lengths(doc, false) },
		&doc.styles.initial,
		Some(parent),
	);
	style
}

/// Invalidation for a changed attribute `name` of `node`
/// ([`Document::set_attr`] / [`Document::remove_attr`]). Attributes of SVG
/// elements that no selector tests skip the re-match: presentation
/// attributes re-run the cascade with the cached matches, while geometry
/// that is not a CSS property (such as `x1` or `offset`) only repaints.
pub(crate) fn attr_changed(doc: &mut Document, node: NodeId, name: Atom) {
	let Some(tag) = doc.nodes[node].tag() else {
		return;
	};
	if name.is("aria-modal") {
		let is_modal = doc.nodes[node]
			.attr(name)
			.is_some_and(|v| matches!(v, AttrValue::Str(s) if s.as_ref() == "true"));
		if is_modal {
			doc.styles.aria_modals.insert(node);
		} else {
			doc.styles.aria_modals.remove(&node);
		}
	}
	let svg = tag == Tag::Svg || tag.is_svg_content();
	if matches!(tag, Tag::SvgElement(SvgElement::Path)) && name.is("d") {
		doc.nodes[node].style.svg_path_hint.take();
	}
	if tag.is_text_field() && (name.is("placeholder") || name.is("type")) {
		// The placeholder is laid out as the field's text, and a password's
		// value as masks.
		doc.mark_layout(node);
	}
	if name.is("dir") {
		direction_changed(doc, node, name);
	}
	if matches!(tag, Tag::Td | Tag::Th) && name.is("colspan") {
		// The table places and sizes its cells by it.
		doc.mark_layout(node);
	}
	if doc.spell_checker().is_some() {
		if name.is("spellcheck") {
			doc.spellcheck_changed(node);
		} else if tag.is_text_field()
			&& ["type", "readonly", "disabled"]
				.iter()
				.any(|attr| name.is(attr))
		{
			doc.recheck_field_spelling(node);
		}
	}
	let metadata =
		name.is("title") || name.is("lang") || name.is("dir") || name.text().starts_with("aria-");
	if (!metadata && !svg) || doc.styles.deps.tests_attr(doc, node, name) {
		doc.mark_style(node);
	} else if [&doc.nodes[node].style.pseudo.before, &doc.nodes[node].style.pseudo.after]
		.into_iter()
		.flatten()
		.any(|s| {
			matches!(s.get(Property::Content), Value::Content(items)
			if items.iter().any(|item| matches!(item, ContentItem::Attr(attr) if name.is(attr))))
		}) {
		// Generated text can read the attribute without an attribute selector.
		doc.mark_own_style(node);
		if svg && !metadata {
			// Geometry can read the same attribute independently of style.
			doc.mark_paint(node);
		}
	} else if metadata {
		doc.changed(node);
	} else if presentation_property(tag, name).is_some()
		|| name.is("marker")
		|| name.is("overflow")
		|| name.is("xml:space")
	{
		doc.mark_cascade(node);
	} else {
		doc.mark_paint(node);
	}
}

/// Reshapes cached field text wherever it inherits the changed direction.
fn direction_changed(doc: &mut Document, root: NodeId, name: Atom) {
	let mut pending: SmallVec<[NodeId; 16]> = SmallVec::new();
	pending.push(root);
	while let Some(id) = pending.pop() {
		let n = &doc.nodes[id];
		if id != root && direction_attr(n.attr(name)).is_some() {
			continue;
		}
		pending.extend_from_slice(&n.children);
		if n.tag().is_some_and(Tag::is_text_field) {
			doc.relayout(id);
		}
	}
}

/// How an element changes for the `:has()`s that may test it
/// ([`has_event`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HasEvent {
	/// A feature of it changed where it stands (or it was marked for any
	/// other reason).
	Changed,
	/// It was inserted, with everything below it.
	Entered,
	/// It is about to leave its parent, with everything below it.
	Leaving,
}

/// Marks the elements whose `:has()` a change of a feature of element
/// `node` may flip for re-matching ([`Document::mark_style`]).
pub(crate) fn mark_has_anchors(doc: &mut Document, node: NodeId) {
	has_event(doc, node, HasEvent::Changed, None);
}

/// [`mark_has_anchors`] for element `node` just inserted at `index` of its
/// parent's children ([`Document::insert_before`]).
pub(crate) fn entered(doc: &mut Document, node: NodeId, index: usize) {
	has_event(doc, node, HasEvent::Entered, Some(index));
}

/// [`mark_has_anchors`] for element `node` about to leave its parent, while
/// it still stands where the `:has()`s it leaves are anchored, at `index`
/// of its parent's children when the caller has it.
pub(crate) fn leaving(doc: &mut Document, node: NodeId, index: Option<usize>) {
	has_event(doc, node, HasEvent::Leaving, index);
}

/// Keep ordinary tree edits out of anchor invalidation until a sheet uses
/// `:has()`.
fn has_event(doc: &mut Document, node: NodeId, event: HasEvent, index: Option<usize>) {
	if doc.styles.deps.tracks_has() {
		invalidate_has(doc, node, event, index);
	}
}

/// Marks the elements whose `:has()` `event` at element `node` may flip for
/// re-matching, with what their `:has()` decides for
/// ([`matching::AncestorDeps::has_anchors`]).
///
/// A `:has()` whose argument only elements matching its compounds can flip
/// is left alone by a change at an element that matches none of them, nor
/// did before, and, when the element comes or goes, has no such element
/// below it (a feature change moves nothing below it, so nothing there is
/// looked at). What it matched before is what this function saw the last
/// time it ran for the element ([`HasSeen`]): insertions, removals and
/// changes to features the relaxed argument compounds test come through
/// here. State alone cannot change those groups. An inserted element, or one
/// under another parent than at the last run, is new where it stands and
/// matched nothing there before (a leaving one is recorded as standing
/// nowhere). Once the sheets' arguments changed, the groups read before
/// count as every group for a changed element and as its present ones for a
/// leaving one, which has not changed since or it would have been seen.
///
/// An element never styled that comes in under a parent outside such a
/// tree roots one until the next style walk ([`HasSeen::fresh`]): changes
/// inside it, and to it in place, add the groups they concern to the root
/// and search no anchors. Before the walk the root searches once for all of
/// them ([`flush_has_changes`]): what it reaches from its place reaches
/// whatever a change further down would, and the elements of the tree match
/// anew when its root is first styled, the whole tree with it. A view built
/// in place, its root inserted first and each element appended and given
/// its classes and attributes after, searches twice instead of once per
/// change.
fn invalidate_has(doc: &mut Document, node: NodeId, event: HasEvent, index: Option<usize>) {
	let n = &doc.nodes[node];
	if n.is_text() || n.pseudo.is_some() {
		return;
	}
	let parent = n.parent;
	if event != HasEvent::Leaving
		&& let Some(p) = parent
	{
		doc.styles.deps.note_has_child(&doc.nodes[p], n);
	}
	let seen = n.style.cache.has_seen;
	let epoch = doc.styles.has_epoch;
	let (generation, groups) = doc.styles.deps.has_groups(doc, node);
	// One never observed did not come: what it matched here is not known.
	let came = event == HasEvent::Entered || seen.parent.is_some_and(|p| Some(p) != parent);
	let before = match event {
		// A sheet brought new arguments after the element was last seen. What
		// it matched before a change is not known, but a leaving element would
		// have been seen changing: it matches what it did all along.
		HasEvent::Changed if seen.generation != generation => u32::MAX,
		HasEvent::Leaving if seen.generation != generation => groups,
		_ if came => 0,
		_ => seen.groups,
	};
	let stands = if event == HasEvent::Leaving {
		None
	} else {
		parent
	};
	// The tree this change stays inside: its parent's, or its own when it
	// roots one and changed in place.
	let tree = match parent.map(|p| doc.nodes[p].style.cache.has_seen) {
		Some(p) if p.fresh == epoch => Some(p.root),
		_ if event == HasEvent::Changed && seen.fresh == epoch && seen.root == node => Some(node),
		_ => None,
	};
	let (fresh, root) = match (tree, event) {
		(Some(root), HasEvent::Entered) => (epoch, root),
		(Some(root), HasEvent::Changed) => (seen.fresh, root),
		(None, HasEvent::Entered) if !n.style.styled => (epoch, node),
		_ => (0, NodeId::default()),
	};
	let context_changed = {
		let n = &doc.nodes[node];
		if event == HasEvent::Changed && n.style.styled && n.style.cache.sig.parent == parent {
			doc.styles.deps.has_context_changed(
				n,
				&n.style.cache.sig.classes,
				&n.style.cache.sig.attrs,
			)
		} else {
			doc.styles.deps.has_context(n)
		}
	};
	// What waits on a root changed in place goes on waiting, also once a new
	// tree took it in ([`merge_nested_has_changes`]).
	let pending = seen
		.pending
		.filter(|_| event == HasEvent::Changed && seen.fresh == epoch);
	doc.nodes[node].style.cache.has_seen =
		HasSeen { parent: stands, generation, groups, fresh, root, pending };
	let Some(tree) = tree else {
		let change = HasChange {
			groups: before | groups,
			states: None,
			subtree: came || event == HasEvent::Leaving,
			index,
			context_changed,
		};
		apply_has_change(doc, node, change);
		return;
	};
	// A root changed in place may flip matches beside it through a context
	// compound; inside the tree, its first style re-matches them.
	if tree == node && context_changed {
		mark_has_reach(doc, node, HasReach::Siblings);
	}
	let below = if event != HasEvent::Changed && !doc.nodes[node].children.is_empty() {
		doc.styles.deps.has_below(doc, node)
	} else {
		0
	};
	let root = &mut doc.nodes[tree].style.cache.has_seen;
	let waiting = root.pending.is_some();
	root.pending = Some(root.pending.unwrap_or(0) | before | groups | below);
	if !waiting {
		doc.styles.has_pending.push(tree);
	}
}

/// Whether `node` roots a tree built since the last style walk, whose `epoch`
/// this is ([`HasSeen::fresh`]): all of it matches anew in the next one.
fn roots_fresh_tree(doc: &Document, node: NodeId, epoch: u64) -> bool {
	let seen = &doc.nodes[node].style.cache.has_seen;
	seen.fresh == epoch && seen.root == node
}

/// Hands the changes waiting on `roots` to the outermost tree built since the
/// last walk around each, adding its root when none waited there. A tree
/// filled off the document roots each branch by itself, as nothing around it
/// has come in yet.
fn merge_nested_has_changes(doc: &mut Document, roots: &mut Vec<NodeId>, epoch: u64) {
	for i in 0..roots.len() {
		let root = roots[i];
		if !doc.contains(root) {
			continue;
		}
		let outer = doc
			.inclusive_ancestors(root)
			.take_while(|&id| doc.nodes[id].style.cache.has_seen.fresh == epoch)
			.last();
		let Some(outer) = outer.filter(|&id| id != root && roots_fresh_tree(doc, id, epoch)) else {
			continue;
		};
		let Some(groups) = doc.nodes[root].style.cache.has_seen.pending.take() else {
			continue;
		};
		let pending = &mut doc.nodes[outer].style.cache.has_seen.pending;
		if pending.is_none() {
			roots.push(outer);
		}
		*pending = Some(pending.unwrap_or(0) | groups);
	}
}

/// Searches the anchors the changes inside each tree built since the last
/// walk may flip, from its root ([`has_event`]); run before a walk or a path
/// read consumes the marks. A root that left its place since searched then,
/// with everything below it.
///
/// Such trees side by side search once, from the first of them: it stands no
/// further from an anchor before them than the others do, and those among
/// them match anew. Otherwise each item of a long list mounted at once would
/// go through all the items before it.
fn flush_has_changes(doc: &mut Document) {
	if doc.styles.has_pending.is_empty() {
		return;
	}
	let epoch = doc.styles.has_epoch;
	let mut roots = std::mem::take(&mut doc.styles.has_pending);
	merge_nested_has_changes(doc, &mut roots, epoch);
	let mut placed: Vec<(NodeId, NodeId)> = roots
		.into_iter()
		.filter(|&root| doc.contains(root) && roots_fresh_tree(doc, root, epoch))
		.filter_map(|root| {
			let n = &doc.nodes[root];
			n.style.cache.has_seen.pending?;
			Some((n.parent?, root))
		})
		.collect();
	placed.sort_unstable();
	// The root to search from, the argument groups and whether a context
	// compound of an argument matches a root.
	let mut searches: SmallVec<[(NodeId, (u32, bool)); 4]> = SmallVec::new();
	for list in placed.chunk_by(|a, b| a.0 == b.0) {
		let (parent, only) = list[0];
		let children = match list {
			[_] => std::slice::from_ref(&only),
			// Unstyled roots are dirty, so none stands before the bound.
			_ => {
				let n = &doc.nodes[parent];
				n.children
					.get(n.style.cache.dirty_from..)
					.unwrap_or(&n.children)
			},
		};
		let mut first = None;
		let mut waiting = None;
		for &child in children {
			let n = &doc.nodes[child];
			if n.is_text() || n.pseudo.is_some() {
				continue;
			}
			if !roots_fresh_tree(doc, child, epoch) {
				searches.extend(first.take().zip(waiting.take()));
				continue;
			}
			first.get_or_insert(child);
			if let Some(groups) = n.style.cache.has_seen.pending {
				let (all, context) = waiting.get_or_insert((0, false));
				*all |= groups;
				*context |= doc.styles.deps.has_context(n);
			}
		}
		searches.extend(first.zip(waiting));
	}
	for (_, root) in placed {
		doc.nodes[root].style.cache.has_seen.pending = None;
	}
	for (root, (groups, context_changed)) in searches {
		let change = HasChange { groups, states: None, subtree: false, index: None, context_changed };
		apply_has_change(doc, root, change);
	}
}

/// A state flag changed in place. An argument such as `:has(~ :hover)`
/// tests the state of any element but only its anchors need a re-match;
/// the element itself changes in the DOM whether or not CSS tests it.
pub(crate) fn state_changed(doc: &mut Document, node: NodeId, flag: ElementState) {
	let n = &doc.nodes[node];
	let own = doc.styles.tests_state(n, flag);
	let states = doc.styles.deps.has_state_inputs(n, flag);
	if own {
		doc.mark_own_style(node);
	} else {
		doc.changed(node);
	}
	if states != 0 && !doc.nodes[node].is_text() && doc.nodes[node].pseudo.is_none() {
		// The state inputs have already tested the unchanged classes, tag
		// and attributes; a pure state flip cannot change `HasSeen`.
		let change = HasChange {
			groups:          u32::MAX,
			states:          Some(states),
			subtree:         false,
			index:           None,
			context_changed: false,
		};
		apply_has_change(doc, node, change);
	}
}

/// Applies the anchor reach computed for a structural, feature or state change.
///
/// A change inside a tree off the document whose root no style pass reached
/// has none to apply: inserting that root matches its whole tree afresh (an
/// element never styled re-matches everything below it), so a view built
/// off the document and inserted once skips the anchor search per element.
fn apply_has_change(doc: &mut Document, node: NodeId, change: HasChange) {
	let mut anchors = SmallVec::new();
	doc.styles.deps.has_anchors(doc, node, change, &mut anchors);
	if anchors.is_empty() {
		return;
	}
	let top = doc.inclusive_ancestors(node).last().unwrap_or(node);
	if top != doc.root() && !doc.nodes[top].style.styled {
		return;
	}
	for (target, reach) in anchors {
		mark_has_reach(doc, target, reach);
	}
}

/// Marks the element reached by a possible `:has()` flip ([`HasReach`]).
fn mark_has_reach(doc: &mut Document, node: NodeId, reach: HasReach) {
	let target = match reach {
		HasReach::Anchor | HasReach::Subject => node,
		HasReach::Siblings => doc.nodes[node].parent.unwrap_or(node),
	};
	let cache = &mut doc.nodes[target].style.cache;
	match reach {
		HasReach::Anchor => cache.has_changed = true,
		HasReach::Siblings => cache.rematch_below = true,
		HasReach::Subject => {},
	}
	doc.mark_own_style(target);
}

/// The child list of element `parent` changed by the removal of the child
/// at `index`: `:first-child` / `:last-child` and list-item ordinals of the
/// remaining children may change, and the children after it moved down.
/// (Insertions mark the inserted node, which already reaches the parent.)
pub(crate) fn children_changed(doc: &mut Document, parent: NodeId, index: usize) {
	// A marked child after the removed one stands one lower now.
	if let Some(cache) = doc.nodes[parent].style.cache.held_mut()
		&& cache.dirty_from != usize::MAX
		&& cache.dirty_from > index
	{
		cache.dirty_from -= 1;
	}
	let n = &doc.nodes[parent];
	if n.is_text() || n.pseudo.is_some() {
		return;
	}
	// A list item among the children the walk last entered: one not styled
	// yet is numbered when it is.
	let lists = n.style.cache.lists;
	if doc.styles.uses_position || doc.styles.uses_siblings || lists {
		// The places from the removed child's on are hashed again.
		let style = &mut doc.nodes[parent].style;
		style.children_marked = true;
		if let Some(cache) = style.cache.held_mut() {
			cache.marked_from = cache.marked_from.min(index);
		}
		// Only the children need a structural check. `leaving` and the
		// `:empty` transition mark any affected selectors on the parent.
		request_resolution(doc, parent);
	}
}

/// Every child of `parent` but its generated ones was taken out at once
/// (`clear_children`): the ones left moved down the list.
pub(crate) fn children_cleared(nodes: &mut Nodes, parent: NodeId) {
	if let Some(cache) = nodes[parent].style.cache.held_mut() {
		cache.dirty_from = 0;
		cache.marked_from = 0;
	}
}

/// Whether element `node` matches `:empty`: no children but generated ones
/// and zero-length text.
pub(crate) fn is_empty(doc: &Document, node: NodeId) -> bool {
	doc.nodes[node]
		.children
		.iter()
		.all(|&c| !has_content(doc, c))
}

/// Whether child `node` makes its parent non-`:empty` (an element that is
/// not generated, non-empty text).
pub(crate) fn has_content(doc: &Document, node: NodeId) -> bool {
	let n = &doc.nodes[node];
	match &n.kind {
		NodeKind::Text(text) => !text.is_empty(),
		NodeKind::Element(_) => n.pseudo.is_none(),
	}
}

/// Restyles `root` and, where needed, its subtree, depth first. The walk
/// keeps its own stack of [`Frame`]s instead of recursing, so a DOM of any
/// depth restyles in constant native stack.
fn visit(doc: &mut Document, root: NodeId, pass: Pass, walk: &mut Walk) {
	let mut frames = std::mem::take(&mut walk.frames);
	frames.extend(enter(doc, root, pass, walk));
	while let Some(frame) = frames.last_mut() {
		if let Some((child, pass)) = frame.next_child(doc) {
			frame.entered = !untouched(doc, child, &pass, walk);
			if frame.entered {
				doc.nodes[child].style.index_hint.set(frame.next - 1);
				frames.extend(enter(doc, child, pass, walk));
			}
		} else if let Some(frame) = frames.pop() {
			frame.leave(doc, walk);
		}
	}
	walk.frames = frames;
}

/// Whether entering `node` with `pass` would do nothing: the pass carries no
/// change to it, no walk state reaches it, and it has no flag or pending
/// hidden-boundary work. The clean children of an element on a dirty path
/// are skipped without running [`enter`].
fn untouched(doc: &Document, node: NodeId, pass: &Pass, walk: &Walk) -> bool {
	if pass.force
		|| pass.full
		|| pass.rematch
		|| pass.placement.any()
		|| pass.recascade
		|| walk.resolve == Some(node)
	{
		return false;
	}
	let n = &doc.nodes[node];
	let cache = &n.style.cache;
	// Text re-shares a replaced parent style; elements read only `recascade`.
	(!pass.parent_changed || !n.is_text())
		&& !walk.subjects_reach(&n.style)
		&& n.style.styled
		&& !cache.deferred
		&& !cache.deferred_move
		&& !cache.reached
		&& !cache.resume_animation
		&& !n
			.dirty
			.intersects(Dirty::STYLE | Dirty::DESCENDANT | Dirty::ANIMATED | Dirty::CASCADE)
}

/// Restyles `node`; returns the frame entering its children when the walk
/// goes on below it.
fn enter(doc: &mut Document, node: NodeId, mut pass: Pass, walk: &mut Walk) -> Option<Frame> {
	let n = &doc.nodes[node];
	pass.force |= walk.resolve == Some(node);
	if n.style.cache.deferred_move {
		pass.full = true;
		pass.rematch = true;
		pass.recascade = true;
		pass.prune = None;
		pass.parent_changed = true;
		pass.fresh = true;
	}
	let flags = n.dirty;
	let resume_animation = n.style.cache.resume_animation;
	if resume_animation {
		pass.fresh = true;
	}
	if n.is_text() {
		if pass.force
			|| pass.parent_changed
			|| pass.full
			|| flags.contains(Dirty::STYLE)
			|| !n.style.styled
		{
			sync_text(doc, node);
		}
		clear_style_flags(doc, node);
		return None;
	}
	let styled = n.style.styled;
	let style_dirty = flags.contains(Dirty::STYLE) || !styled;
	let animated = flags.contains(Dirty::ANIMATED);
	let cascade_dirty = flags.contains(Dirty::CASCADE);
	// A sibling change re-matches only what selectors testing an element's
	// place can reach: the node when one tests the subject's, its subtree
	// when one tests an ancestor's. Toggling a class on one child does not
	// re-match every sibling and its whole subtree.
	let (resibling, resibling_below) = if pass.placement.any() && n.pseudo.is_none() {
		// `+` selectors see only the previous sibling: whether it changed.
		let adjacent = if doc.styles.deps.has_adjacent() || doc.nodes[node].style.cache.prev != 0 {
			let prev = pass.prev.map_or_default(|p| {
				let mut hasher = stencil_hash::hasher();
				hash_sibling(doc, p, &mut hasher);
				hasher.finish() | 1
			});
			std::mem::replace(&mut doc.nodes[node].style.cache.prev, prev) != prev
		} else {
			false
		};
		doc.styles
			.deps
			.sibling_change(doc, node, pass.placement, adjacent, &walk.bloom)
	} else {
		(false, false)
	};
	// Its CSS animations are retimed for an ancestor's changed
	// [`Document::retime_subtree`] delay ([`retime_below`]).
	let retime = std::mem::take(&mut doc.nodes[node].style.cache.retime);
	// A `:has()` here or on a child may match differently
	// ([`mark_has_anchors`]); both come with `Dirty::STYLE`.
	let has_changed = std::mem::take(&mut doc.nodes[node].style.cache.has_changed);
	let rematch_below = std::mem::take(&mut doc.nodes[node].style.cache.rematch_below);
	let full_below = std::mem::take(&mut doc.nodes[node].style.cache.full_below);
	// What typed inline writes marked, consumed here whatever runs: a patch
	// outliving its mark must not stand in for a later cascade.
	let inline_patch =
		std::mem::take(&mut doc.nodes[node].style.cache.inline_patch).filter(|_| cascade_dirty);
	let n = &doc.nodes[node];
	// Below an element whose features an ancestor compound tests, what
	// matches one of those selectors' subjects re-matches.
	let subject = !pass.rematch
		&& n.pseudo.is_none()
		&& (n.style.cache.reached
			|| (!walk.subjects.is_empty() && matches_any(doc, node, &walk.subjects)));
	// Only the parent's computed values changed: no selector match to redo.
	let clean = styled
		&& n.pseudo.is_none()
		&& !(pass.rematch
			|| resibling
			|| resibling_below
			|| subject
			|| animated
			|| cascade_dirty
			|| flags.contains(Dirty::STYLE));
	// A change of the parent's inherited values leaves alone a child whose
	// own declarations do not read the changed ones, and copies over the
	// changed ones it only inherits ([`spares`]). When only custom
	// properties changed (`changed` all zeros), no longhand changed, so it
	// is spared without walking the element's declarations.
	let spared = if pass.recascade && clean {
		pass.prune.and_then(|changed| {
			if changed == [0; WORDS] {
				Some([0; WORDS])
			} else {
				spares(doc, node, &changed)
			}
		})
	} else {
		None
	};
	let keep = spared.is_some();
	// The changed inherited longhands it takes over as they are.
	let mut adopt = spared.filter(|adopted| *adopted != [0; WORDS]);
	let recascade = pass.recascade && !keep;
	// A kept style still takes the parent's changed custom properties.
	let revar = keep && !pass.vars.is_empty();
	if !(pass.force
		|| pass.rematch
		|| resibling
		|| resibling_below
		|| subject
		|| recascade
		|| adopt.is_some()
		|| revar
		|| style_dirty
		|| animated
		|| cascade_dirty
		|| flags.contains(Dirty::DESCENDANT)
		|| (n.style.cache.deferred && (pass.force || !hides(&doc.nodes, node))))
	{
		// Nothing here or below is dirty; only active subjects reach below,
		// and only those that can match that deep.
		if !walk.reading_path && n.pseudo.is_none() && reach_below(doc, node, &walk.subjects) {
			let subjects = walk.subjects.len();
			let deferred = DeferredPlan {
				full:    false,
				rematch: false,
				change:  Change::default(),
				dirty:   flags.contains(Dirty::DESCENDANT),
				display: n.style.computed.keyword(Property::Display),
			};
			if !defer_children(doc, node, pass.force, subjects, deferred, walk) {
				return Frame::element(doc, node, ChildPlan::default(), subjects, walk);
			}
		}
		return None;
	}
	if n.pseudo.is_some() {
		return enter_generated(doc, node, pass, animated);
	}

	let display_before = n.style.computed.keyword(Property::Display);
	let parent = n.parent;
	// Read once: the re-match block and the cascade below both need them.
	let has_inline = n.inline.as_ref().is_some_and(|i| !i.is_empty());
	let hinted = n.tag().is_some_and(|t| t == Tag::Svg || t.is_svg_content());
	// A frame propagates an incoming rematch down the subtree. A path read
	// propagates it only to the next path element in `resolve_pending_styles`.
	// Queue only changes originating here for the frame to replay.
	let mut rematch_children =
		(!walk.reading_path && pass.rematch) || resibling_below || rematch_below || full_below;
	let rematch = pass.rematch || resibling || subject;
	let mut need_cascade = recascade || !styled || cascade_dirty;
	let subjects = walk.subjects.len();
	let mut moved = false;
	let mut rules_changed = false;
	if rematch || style_dirty {
		let mut matched = std::mem::take(&mut walk.matched);
		sheet::match_rules(doc, node, &walk.bloom, &mut matched);
		let n = &doc.nodes[node];
		let attrs = MatchSig::attributes(&n.attrs);
		let cache = &n.style.cache;
		let sig = &cache.sig;
		moved = sig.parent != n.parent;
		let classes_changed = !sig.classes.iter().eq(&n.classes);
		let attrs_changed = sig.attrs != attrs;
		// A changed feature (or `:has()`) that an ancestor compound tests
		// re-matches the descendants matching those selectors' subjects; a new
		// or moved element (or a universal subject not tied to a keyed compound
		// by `>` steps) re-matches its whole subtree.
		let deps = &doc.styles.deps;
		let same = !moved && !classes_changed && !attrs_changed && sig.state == n.element_state;
		// A `:has()` it anchors on an ancestor compound re-matches the
		// descendants only when one of those compounds matches it differently
		// than when they last re-matched for them. That is known while its
		// own features stay (a change of them re-matches the descendants by
		// itself, under other results) and the sheets do; a flagged element
		// that is new, moved or re-matching everything below is not tested.
		let kept = if same && !pass.full {
			cache.has_results
		} else {
			0
		};
		let has_results = if !has_changed {
			kept
		} else if styled && !moved && !rematch_children {
			deps.has_results(doc, node)
		} else {
			0
		};
		let has_flipped = has_changed && (has_results == 0 || has_results != kept);
		if !rematch_children
			&& (!styled
				|| moved
				|| (!same && !sig.descendant_subjects(n, &attrs, deps, node, &mut walk.own_subjects))
				|| (has_flipped
					&& !MatchSig::has_subjects(n, &attrs, deps, node, &mut walk.own_subjects)))
		{
			rematch_children = true;
			walk.own_subjects.clear();
		}
		activate_subjects(&mut walk.subjects, &mut walk.own_subjects);
		// A moved element inherits from a new parent.
		need_cascade |= moved;
		rules_changed = cache.matched != matched;
		// With the same rules the cascade reads what it read before unless
		// the inline declarations changed, which comes with `Dirty::CASCADE`
		// (or as them appearing or going), or the presentational hints did,
		// with the element's attributes (`Dirty::STYLE`). An element
		// catching up after hiding with either still runs it, to start its
		// CSS animations from the result.
		if classes_changed || attrs_changed {
			doc.styles
				.elements
				.file(&doc.nodes, node, sig, &n.classes, &attrs);
		}
		let declares = has_inline || cache.had_inline || hinted;
		if rules_changed
			|| has_inline != cache.had_inline
			|| (hinted && style_dirty)
			|| (declares && pass.fresh)
		{
			need_cascade = true;
		}
		let n = &mut doc.nodes[node];
		let cache = &mut n.style.cache;
		if rules_changed {
			cache.has_starting = matched
				.iter()
				.any(|m| m.pseudo.is_none() && m.rule.starting);
			cache.matched.clone_from(&matched);
		}
		cache.sig.parent = n.parent;
		cache.sig.state = n.element_state;
		if classes_changed {
			cache.sig.classes.clone_from(&n.classes);
		}
		if attrs_changed {
			cache.sig.attrs = attrs;
		}
		cache.has_results = has_results;
		cache.had_inline = has_inline;
		matched.clear();
		walk.matched = matched;
	}

	if rematch || style_dirty || need_cascade {
		doc.flush_times.restyled += 1;
		#[cfg(feature = "inspect")]
		if let Some(trace) = &mut doc.work_trace {
			trace.restyled.push(node);
		}
	}
	let mut base_changed = false;
	// What changed in the element's custom properties.
	let mut vars = VarMask::default();
	if revar && !need_cascade {
		match self::revar(doc, node, pass.vars) {
			Revar::Same => {},
			Revar::Cascade => need_cascade = true,
			Revar::Swapped(mut new, changed) => {
				base_changed = true;
				vars = changed;
				if let (Some(adopted), Some(parent)) = (adopt.take(), parent) {
					new.adopt(&doc.nodes[parent].style.computed, &adopted);
				}
				let new = Rc::new(*new);
				let old = Rc::clone(&doc.nodes[node].style.base);
				anim::style_changed(doc, node, Some(&old), &new);
				doc.nodes[node].style.base = new;
			},
		}
		if need_cascade {
			doc.flush_times.restyled += 1;
			#[cfg(feature = "inspect")]
			if let Some(trace) = &mut doc.work_trace {
				trace.restyled.push(node);
			}
		}
	}
	// With new custom properties `revar` took them along; a cascade computes
	// them.
	if !need_cascade && let (Some(adopted), Some(parent)) = (adopt, parent) {
		let old = Rc::clone(&doc.nodes[node].style.base);
		if let Some(new) = old.adopting(&doc.nodes[parent].style.computed, &adopted) {
			base_changed = true;
			let new = Rc::new(new);
			anim::style_changed(doc, node, Some(&old), &new);
			doc.nodes[node].style.base = new;
		}
	}
	// Typed inline writes of composite longhands are all that changed: they
	// patch the base style without a cascade ([`cascade::patch_inline`]).
	let patched = inline_patch
		.filter(|_| styled && !(recascade || rematch || style_dirty || animated || pass.fresh))
		.and_then(|bits| {
			let n = &doc.nodes[node];
			cascade::patch_inline(&n.style.base, n.inline.as_deref()?, &n.style.cache.matched, bits)
		});
	let mut patch_delta = 0;
	if let Some((new, changed)) = patched {
		if changed != 0 {
			let style = &doc.nodes[node].style;
			if !base_changed && Rc::ptr_eq(&style.base, &style.computed) {
				patch_delta = changed;
			}
			base_changed = true;
			let new = Rc::new(new);
			let old = Rc::clone(&doc.nodes[node].style.base);
			anim::style_changed(doc, node, Some(&old), &new);
			doc.nodes[node].style.base = new;
		}
	} else if need_cascade {
		let root = doc.root();
		let n = &doc.nodes[node];
		let parent_style = parent.map(|p| Rc::clone(&doc.nodes[p].style.computed));
		let blockify = node == root || parent.is_some_and(|p| lays_out_items(doc, p));
		// Without inline style, presentational hints (SVG) or an animation,
		// the element's cascade reads only what an earlier element's may have
		// read: identical siblings (code tokens, list rows) take one style.
		let shares = !has_inline && !hinted && !animated && n.anim.overlay().is_empty();
		let hash =
			(shares && parent_style.is_some()).then(|| hash_shared(&n.style.cache.matched, blockify));
		let shared = parent_style
			.as_ref()
			.zip(hash)
			.and_then(|(parent, hash)| walk.shared_style(n, parent, blockify, hash));
		let reused = shared.is_some();
		let mut reads_reset = false;
		let new = if let Some(style) = shared {
			Cascaded::Shared(style)
		} else {
			let hints = if hinted {
				presentational_hints(n)
			} else {
				SmallVec::new()
			};
			let input = CascadeInput {
				starting: false,
				matched: &n.style.cache.matched,
				pseudo: None,
				inline: n.inline.as_deref(),
				hints: &hints,
				parent: parent_style.as_deref(),
				initial: &doc.styles.initial,
				lengths: lengths(doc, node == root),
				blockify,
				svg_content: doc.is_svg_content(node),
				old_vars: styled.then_some(&n.style.base.vars),
				old_values: styled.then_some(&n.style.base.values),
				reads_reset: Cell::new(false),
			};
			let own = cascade(&input);
			reads_reset = input.reads_reset.get();
			Cascaded::Own(own)
		};
		let own_vars = parent_style
			.as_deref()
			.is_none_or(|p| !Rc::ptr_eq(&new.vars, &p.vars));
		let cache = &n.style.cache;
		if styled && !Rc::ptr_eq(&n.style.base.vars, &new.vars) {
			// Unless the element declares variables (now or before), its are
			// the parent's, which changed as `pass.vars` says.
			vars = if cache.own_vars || own_vars || pass.vars.is_empty() {
				VarMask::between(&n.style.base.vars, &new.vars)
			} else {
				pass.vars
			};
		}
		if !styled || n.style.base.differs(&new, vars) {
			base_changed = true;
			let new = new.into_rc();
			let old = (styled && !pass.fresh).then(|| Rc::clone(&n.style.base));
			anim::style_changed(doc, node, old.as_deref(), &new);
			doc.nodes[node].style.base = new;
		} else if pass.fresh {
			// An initially hidden node may keep the same base on reveal, but
			// still needs to start its CSS animations at reveal time.
			let base = Rc::clone(&n.style.base);
			anim::style_changed(doc, node, None, &base);
		}
		let cache = &mut doc.nodes[node].style.cache;
		cache.own_vars = own_vars;
		cache.had_inline = has_inline;
		if !reused && let Some((parent, hash)) = parent_style.zip(hash) {
			let n = &doc.nodes[node];
			let kept = Shared {
				matched: Vec::new(),
				parent,
				reads_reset,
				style: Rc::clone(&n.style.base),
				blockify,
				first: !styled,
				hash,
				has_custom: false,
			};
			walk.keep_shared(&n.style.cache.matched, kept);
		}
	} else if resume_animation {
		let base = Rc::clone(&doc.nodes[node].style.base);
		anim::style_changed(doc, node, None, &base);
	}
	// Unless the CSS animations were just updated against the base style, an
	// ancestor's changed [`Document::retime_subtree`] delay, or a move under
	// another, retimes them.
	let synced = base_changed || (need_cascade && pass.fresh) || (!need_cascade && resume_animation);
	let retimed = !synced
		&& styled
		&& (retime || (moved && anim::retimes_after_move(&doc.nodes, &doc.anim, node)));
	if retimed {
		anim::retime(doc, node);
	}
	let animated = animated || retimed;
	let old_root = (node == doc.root()).then(|| Rc::clone(&doc.nodes[node].style.computed));
	let mut change =
		finalize(doc, node, base_changed, animated || pass.fresh, !styled, vars, patch_delta);
	// The children of `display: contents` blockify by its box parent's
	// `display` ([`lays_out_items`]): a change of that, or a move under
	// another box parent, reaches them through it, whatever its own style
	// did ([`spares`] spares no such element).
	if (moved
		|| pass.recascade
			&& pass
				.prune
				.is_none_or(|p| has_longhand(&p, Property::Display)))
		&& doc.nodes[node]
			.style
			.computed
			.is(Property::Display, Keyword::Contents)
	{
		let i = Property::Display.index();
		change.prune = if change.inherit {
			change.prune.map(|mut prune| {
				prune[i / 64] |= 1 << (i % 64);
				prune
			})
		} else {
			let mut prune = [0; WORDS];
			prune[i / 64] |= 1 << (i % 64);
			Some(prune)
		};
		change.changed = true;
		change.inherit = true;
	}
	rematch_children |= change.query;
	if change.changed
		&& let Some(old) = old_root
	{
		root_length_basis_changed(doc, walk, &old);
	}
	doc.nodes[node].style.styled = true;
	let none = doc.nodes[node]
		.style
		.computed
		.is(Property::Display, Keyword::None);
	if display_before == Some(Keyword::None) && !none {
		walk.revealed.push(node);
	}
	if styled && none && display_before != Some(Keyword::None) {
		walk.hid.push(node);
	}

	// Pseudo-element styles read the element's matched rules (a re-match
	// that finds the same ones leaves them), the sheets' initial style, and,
	// as their parent, its computed style the way its children's cascades
	// do: a change of no inherited, explicitly inherited or custom property
	// and not of `display` (`change.inherit` false) leaves them as they are,
	// unless one reads the viewport (a resize re-cascades the element).
	// Generated text also reads the element's attributes (`attr()`; a change
	// marks it).
	// Generated children exist only for the pseudo-elements styled at the
	// last synchronization: a host with none before or after has nothing to
	// synchronize (no child list to search).
	let generated = |s: &NodeStyle| {
		s.pseudo.before.is_some() || s.pseudo.after.is_some() || s.pseudo.marker.is_some()
	};
	let vars_only = change.inherit && !change.vars.is_empty() && change.prune == Some([0; WORDS]);
	let pseudo_needs_vars = |doc: &Document| {
		let n = &doc.nodes[node];
		generated(&n.style)
			|| n.style.cache.matched.iter().any(|m| {
				m.pseudo.is_some() && (change.vars.overlaps(m.rule.var_reads()) || m.rule.has_custom())
			})
	};
	let pseudo = !styled
		|| pass.full
		|| rules_changed
		|| (change.inherit && (!vars_only || pseudo_needs_vars(doc)))
		|| (need_cascade
			&& pseudo_styles(&doc.nodes[node].style).any(|s| {
				let r = s.length_reads;
				r.viewport || r.root || r.font
			}));
	let had = generated(&doc.nodes[node].style);
	if pseudo {
		update_pseudo_styles(doc, node);
	}
	note_lengths(doc, node);
	if (pseudo || style_dirty) && (had || generated(&doc.nodes[node].style)) {
		sync_generated(doc, node);
	}

	if walk.reading_path {
		// Preserve sparse descendant marks and sibling placement bookkeeping.
		let n = &mut doc.nodes[node];
		n.dirty
			.remove(Dirty::STYLE | Dirty::CASCADE | Dirty::ANIMATED);
		if !n.children.is_empty()
			&& (rematch_children || full_below || walk.subjects.len() > subjects || change.changed)
		{
			let cache = &mut n.style.cache;
			if !cache.refresh_children {
				cache.deferred_display = display_before;
			}
			cache.refresh_children = true;
			cache.deferred_full |= full_below;
			cache.deferred_rematch |= rematch_children;
			let inputs = &mut *cache.deferred_inputs;
			inputs.change = inputs.change.then(change);
			for subject in &walk.subjects[subjects..] {
				push_subject(&mut inputs.subjects, subject.clone());
			}
			n.dirty.insert(Dirty::DESCENDANT);
		}
		if n.style.computed.is(Property::Display, Keyword::ListItem)
			&& let Some(parent) = n.parent
		{
			doc.nodes[parent].style.cache.lists = true;
		}
		return None;
	}
	let deferred = DeferredPlan {
		full: pass.full || full_below,
		rematch: rematch_children,
		change,
		// Retimed animations below ([`retime_below`]) mark it too.
		dirty: doc.nodes[node].dirty.contains(Dirty::DESCENDANT),
		display: display_before,
	};
	if defer_children(doc, node, pass.force, subjects, deferred, walk) {
		return None;
	}
	let display = doc.nodes[node].style.computed.keyword(Property::Display);
	let cache = &mut doc.nodes[node].style.cache;
	let replay = std::mem::take(&mut cache.deferred);
	let sampled = std::mem::take(&mut cache.refresh_children);
	let replay_full = std::mem::take(&mut cache.deferred_full);
	let replay_rematch = std::mem::take(&mut cache.deferred_rematch);
	let replay_dirty = std::mem::take(&mut cache.deferred_dirty);
	let previous_display = cache.deferred_display.take();
	let inputs = cache.deferred_inputs.held_mut().map(std::mem::take);
	if (replay || sampled) && !replay_full {
		// The children take everything changed since the first omitted
		// pass as one change.
		if let Some(previous) = &inputs {
			change = previous.change.then(change);
		}
		if let Some(prune) = &mut change.prune {
			// `none` was never published below this boundary: only a display
			// other than the one they resolved under reaches them (a demand
			// read while hidden publishes blockification under `none`).
			let i = Property::Display.index();
			if previous_display != display {
				prune[i / 64] |= 1 << (i % 64);
			} else if !sampled && display != Some(Keyword::Contents) {
				// A path read may have published the intermediate display to
				// some children. They must blockify again if it changed back.
				// A `display: contents` element keeps the bit: it carries its
				// box parent's change to them ([`lays_out_items`]).
				prune[i / 64] &= !(1 << (i % 64));
			}
			change.inherit = !change.vars.is_empty() || reaches_children(doc, prune);
		} else if previous_display != display {
			change.changed = true;
			change.inherit = true;
		}
	}
	if replay_dirty {
		doc.nodes[node].dirty.insert(Dirty::DESCENDANT);
	}
	// Left with this element by `visit_children`, as its own subjects are.
	if let Some(inputs) = inputs {
		for subject in inputs.subjects {
			push_subject(&mut walk.subjects, subject);
		}
	}

	let style = &mut doc.nodes[node].style;
	let marked = std::mem::take(&mut style.children_marked);
	let marked_from = std::mem::replace(&mut style.cache.marked_from, usize::MAX);

	// `:first-child` / `:last-child` invalidation: only needed when the child
	// list changed, on first style, full restyle, or deferred replay.
	let mut edge_changed: SmallVec<[NodeId; 4]> = SmallVec::new();
	if doc.styles.uses_position && (pass.full || replay || marked || !styled) {
		let edges = element_bounds(doc, node);
		let old = std::mem::replace(&mut doc.nodes[node].style.cache.edges, edges);
		// The elements that became or stopped being an end: an appended
		// child leaves the first one as it is.
		if old.0 != edges.0 {
			edge_changed.extend([old.0, edges.0].into_iter().flatten());
		}
		if old.1 != edges.1 {
			edge_changed.extend([old.1, edges.1].into_iter().flatten());
		}
	}
	// `:nth-*` / `:*-of-type` / `+` invalidation: a change to the element
	// children (order, tags, classes, attributes) reaches the children from
	// the first one whose place changed on, and every child only where a
	// selector counts siblings from the end. A marked child near the end of
	// the list (an appended one) leaves the places before it unhashed; a
	// removal, new sheets or a reveal hash them all.
	let (shifted, resized) = if doc.styles.uses_siblings && (pass.full || replay || marked) {
		let from = if pass.full || replay { 0 } else { marked_from };
		sign_children(doc, node, from)
	} else {
		(None, false)
	};
	let plan = ChildPlan {
		full: pass.full || replay_full || full_below,
		rematch: rematch_children || replay_rematch,
		shifted,
		shifted_back: resized && doc.styles.deps.placed.after,
		edge_changed,
		change,
		fresh: pass.fresh || replay,
		force: pass.force,
	};
	if !plan.rematch {
		reach_subjects(doc, node, subjects, walk);
	}
	Frame::element(doc, node, plan, subjects, walk)
}

/// Marks the elements below `node` that the subjects active from `subjects`
/// on select, for the walk to re-match them alone ([`NodeCache::reached`]).
/// The subjects it cannot look up stay active: the walk tests them on what is
/// below. Under an element hiding its contents the marks wait for the reveal.
fn reach_subjects(doc: &mut Document, node: NodeId, subjects: usize, walk: &mut Walk) {
	if walk.subjects.len() == subjects || doc.nodes[node].children.is_empty() {
		return;
	}
	let mut finder = std::mem::take(&mut walk.finder);
	finder.begin(node);
	let mut kept = subjects;
	for at in subjects..walk.subjects.len() {
		if !walk.subjects[at].find(doc, node, &mut finder) {
			walk.subjects.swap(kept, at);
			kept += 1;
			continue;
		}
		for &e in &finder.found {
			if !std::mem::replace(&mut doc.nodes[e].style.cache.reached, true) {
				doc.mark_below(e);
			}
		}
	}
	walk.subjects.truncate(kept);
	walk.finder = finder;
}

/// How the walk enters an element's children.
#[derive(Debug, Default)]
struct ChildPlan {
	/// Everything is recomputed.
	full:         bool,
	/// Every descendant re-matches.
	rematch:      bool,
	/// The index of the first child whose place changed
	/// ([`sign_children`]): it and the children after it have other
	/// siblings before them (`:nth-child()`, `+`).
	shifted:      Option<usize>,
	/// The element children changed and some selector counts them from the
	/// end (`:nth-last-child()`): every child's place may have.
	shifted_back: bool,
	/// Children whose `:first-child` / `:last-child` state may have changed.
	edge_changed: SmallVec<[NodeId; 4]>,
	/// What the element's restyle changed.
	change:       Change,
	/// No before-change style for descendants catching up after hiding.
	fresh:        bool,
	/// An explicit read includes hidden descendants.
	force:        bool,
}

impl ChildPlan {
	/// Whether it reaches no child: each is entered for its own marks only.
	fn idle(&self) -> bool {
		!(self.full
			|| self.rematch
			|| self.shifted.is_some()
			|| self.shifted_back
			|| !self.edge_changed.is_empty()
			|| self.change.changed
			|| self.change.inherit
			|| !self.change.vars.is_empty()
			|| self.fresh
			|| self.force)
	}

	/// How the walk reaches `child`, the `index`th of the child list, after
	/// element sibling `prev`.
	fn pass(&self, child: NodeId, index: usize, prev: Option<NodeId>) -> Pass {
		Pass {
			full: self.full,
			rematch: self.full || self.rematch,
			placement: Placement {
				edge:   self.edge_changed.contains(&child),
				before: self.shifted.is_some_and(|from| index >= from),
				after:  self.shifted_back,
			},
			prev,
			recascade: self.full || self.change.inherit,
			prune: if self.full { None } else { self.change.prune },
			vars: self.change.vars,
			parent_changed: self.full || self.change.changed,
			fresh: self.fresh,
			force: self.force,
		}
	}
}

/// A node whose children the walk is in ([`visit`]).
#[derive(Debug)]
struct Frame {
	node:    NodeId,
	/// Its child count: visiting a child can change that child's generated
	/// children, but never this sibling list (the host's generated children
	/// were synchronized when it was entered).
	len:     usize,
	/// The index of the child the walk enters next.
	next:    usize,
	/// The walk entered the child before `next` ([`enter`]): its style may
	/// have changed.
	entered: bool,
	kind:    FrameKind,
}

/// What a [`Frame`] enters its node's children with.
#[derive(Debug)]
enum FrameKind {
	/// An element's children, entered as `plan` says.
	Element {
		plan:           ChildPlan,
		/// The descendant invalidation subjects there were before the
		/// element pushed its own.
		subjects:       usize,
		/// Parent's active subject mask and ancestor-filter checkpoint.
		parent_classes: u64,
		bloom:          usize,
		/// The last element child visited (`+` selectors).
		prev:           Option<NodeId>,
		/// The list items visited (`::marker` ordinals).
		ordinal:        usize,
		/// A child was a list item when the walk last left the children
		/// ([`NodeCache::lists`]): every child's `display` is read.
		lists:          bool,
	},
	/// A generated node's children, all entered with `pass`.
	Generated { pass: Pass },
}

impl Frame {
	/// Enters element `node`'s children as `plan` says, adding its features
	/// to the bloom filter.
	///
	/// When nothing reaches the children but their own marks (an idle
	/// `plan`, no active subject, no demand read) and none is a list item to
	/// number, the walk starts at the first marked child
	/// ([`NodeCache::dirty_from`]) instead of the first: the children before
	/// it would all be skipped ([`untouched`]). The element sibling before
	/// it is found from there; no list item stands before it.
	fn element(
		doc: &mut Document,
		node: NodeId,
		plan: ChildPlan,
		subjects: usize,
		walk: &mut Walk,
	) -> Option<Self> {
		let n = &mut doc.nodes[node];
		// Every marked child is entered from here: the bound starts over.
		let from = std::mem::replace(&mut n.style.cache.dirty_from, usize::MAX);
		let lists = n.style.cache.lists;
		let len = n.children.len();
		let parent_classes = walk.subject_classes;
		walk.subject_classes |= subject_classes(&walk.subjects[subjects..]);
		let marked_only =
			plan.idle() && !lists && !walk.subjects_reach(&n.style) && walk.resolve.is_none();
		let next = if marked_only { from.min(len) } else { 0 };
		if next == len {
			n.style.cache.lists = false;
			walk.subject_classes = parent_classes;
			walk.subjects.truncate(subjects);
			clear_style_flags(doc, node);
			return None;
		}
		let bloom = walk.bloom.push(n);
		let prev = doc.nodes[node].children[..next]
			.iter()
			.rev()
			.copied()
			.find(|&c| {
				let c = &doc.nodes[c];
				c.pseudo.is_none() && !c.is_text()
			});
		let kind =
			FrameKind::Element { plan, subjects, parent_classes, bloom, prev, ordinal: 0, lists };
		Some(Self { node, len, next, entered: false, kind })
	}

	/// Finishes the child visited last (its subtree is done) and returns the
	/// next one with how the walk reaches it, if any.
	fn next_child(&mut self, doc: &mut Document) -> Option<(NodeId, Pass)> {
		if self.next > 0
			&& let FrameKind::Element { prev, ordinal, lists, .. } = &mut self.kind
		{
			let child = doc.nodes[self.node].children[self.next - 1];
			let c = &doc.nodes[child];
			if c.pseudo.is_none() && !c.is_text() {
				*prev = Some(child);
				// With no list item among the children before this walk, only
				// a child it restyled can be one.
				if (*lists || self.entered) && c.style.computed.is(Property::Display, Keyword::ListItem)
				{
					*ordinal += 1;
					renumber_marker(doc, child, *ordinal);
				}
			}
		}
		if self.next == self.len {
			return None;
		}
		let index = self.next;
		let child = doc.nodes[self.node].children[index];
		self.next += 1;
		let pass = match &self.kind {
			FrameKind::Element { plan, prev, .. } => plan.pass(child, index, *prev),
			FrameKind::Generated { pass } => *pass,
		};
		Some((child, pass))
	}

	/// Leaves the node, clearing its style flags. An element also drops its
	/// features from the bloom filter and the descendant invalidation
	/// subjects it pushed.
	fn leave(self, doc: &mut Document, walk: &mut Walk) {
		if let FrameKind::Element { subjects, parent_classes, bloom, ordinal, .. } = self.kind {
			walk.bloom.pop(bloom);
			walk.subject_classes = parent_classes;
			walk.subjects.truncate(subjects);
			doc.nodes[self.node].style.cache.lists = ordinal > 0;
		}
		clear_style_flags(doc, self.node);
	}
}

/// How far from the end of its parent's child list [`child_marked`] looks
/// for the marked child (an appended one stands before a generated
/// `::after` at most).
const MARKED_TAIL: usize = 4;

/// The index of `child` in `children` when it is among the last
/// [`MARKED_TAIL`], else 0: a lower bound on it found without walking the
/// list (children are added at the end).
fn tail_index(children: &[NodeId], child: NodeId) -> usize {
	children
		.iter()
		.rev()
		.take(MARKED_TAIL)
		.position(|&c| c == child)
		.map_or(0, |back| children.len() - 1 - back)
}

/// Carries newly seen classes up the tree. A move carries the subtree's
/// accumulated bits to its new parent; leaving and bit collisions can only
/// make a future walk consider extra elements.
pub(crate) fn include_classes(nodes: &mut Nodes, mut id: NodeId, bits: u64) {
	loop {
		let n = &mut nodes[id];
		if bits & !n.style.subtree_classes == 0 {
			break;
		}
		n.style.subtree_classes |= bits;
		let Some(parent) = n.parent else { break };
		id = parent;
	}
}

/// Records that `node`, just marked for restyle
/// ([`Document::mark_style`]), is a marked child of its parent
/// ([`NodeCache::dirty_from`]) and, when it is an element, may have changed
/// the places of its parent's children ([`sign_children`]): insertions and
/// tested class and attribute changes mark the child, removals the parent
/// itself ([`children_changed`]), so a parent with neither keeps its
/// children's places without hashing them. A child found near the end of
/// the list leaves the children before it alone; any other has the walk
/// start at the first one and all the places hashed, without looking for
/// it.
pub(crate) fn child_marked(nodes: &mut Nodes, node: NodeId) {
	// `node_mut` callers publish raw class-list edits through `mark_style`.
	let bits = nodes[node].classes.iter().fold(0, |bits, c| bits | c.bit());
	include_classes(nodes, node, bits);
	let n = &nodes[node];
	let Some(parent) = n.parent else {
		return;
	};
	let element = n.pseudo.is_none() && !n.is_text();
	let at = tail_index(&nodes[parent].children, node);
	nodes[parent].style.mark_child(at, element);
}

/// [`child_marked`] for `child` just inserted at `index` of `parent`'s
/// children ([`Document::insert_before`]): nothing before it changed.
pub(crate) fn child_inserted(nodes: &mut Nodes, parent: NodeId, child: NodeId, index: usize) {
	let n = &mut nodes[child];
	let element = n.pseudo.is_none() && !n.is_text();
	for class in &n.classes {
		n.style.subtree_classes |= class.bit();
	}
	let bits = n.style.subtree_classes;
	include_classes(nodes, parent, bits);
	nodes[parent].style.mark_child(index, element);
}

/// Records that `child` of `parent` has a style flag set (it is marked, or
/// a node below it is): the walk enters `parent`'s children from it at the
/// latest ([`NodeCache::dirty_from`]). Every writer of `Dirty::STYLE`,
/// `CASCADE`, `ANIMATED` or `DESCENDANT` calls it for the node it flags.
pub(crate) fn child_dirty(nodes: &mut Nodes, parent: NodeId, child: NodeId) {
	let n = &mut nodes[parent];
	if let Some(cache) = n.style.cache.held_mut()
		&& cache.dirty_from != 0
	{
		cache.dirty_from = cache.dirty_from.min(tail_index(&n.children, child));
	}
}

/// Hashes `parent`'s element children from child index `from` on, in order,
/// each with the features structural selectors test on siblings and chained
/// to the one before it, into their places ([`NodeCache::place`]): identity
/// and tag (`:nth-*`, `:*-of-type`), and only the classes, attributes and
/// state flags a `+` step's sibling or an `of S` filter tests
/// ([`matching::AncestorDeps::sibling_classes`]), so a class no such
/// selector names (a pane shown or hidden) changes nothing.
///
/// The children before `from` keep their places: the caller knows nothing
/// before it came, went or changed a tested feature since they were hashed
/// (0 hashes every child; so does an element before `from` that was never
/// hashed). Returns the index of the first child whose place changed, none
/// when no place did, and whether the last element child's place (the
/// parent's [`NodeCache::siblings`]) changed: a child came or went, or one
/// changed a tested feature.
fn sign_children(doc: &mut Document, parent: NodeId, from: usize) -> (Option<usize>, bool) {
	let len = doc.nodes[parent].children.len();
	let from = from.min(len);
	// The chain goes on from the last element before `from`.
	let seed = doc.nodes[parent].children[..from]
		.iter()
		.rev()
		.map(|&c| &doc.nodes[c])
		.find(|c| c.pseudo.is_none() && !c.is_text())
		.map(|c| c.style.cache.place);
	let (start, mut place) = match seed {
		Some(0) => (0, 0),
		Some(place) => (from, place),
		None => (from, 0),
	};
	let mut first = None;
	for index in start..len {
		let child = doc.nodes[parent].children[index];
		let c = &doc.nodes[child];
		if c.pseudo.is_some() || c.is_text() {
			continue;
		}
		let mut hasher = stencil_hash::hasher();
		place.hash(&mut hasher);
		hash_sibling(doc, child, &mut hasher);
		// 0 stands for a child never hashed.
		place = hasher.finish() | 1;
		let cache = &mut doc.nodes[child].style.cache;
		if cache.place != place {
			cache.place = place;
			if first.is_none() {
				first = Some(index);
			}
		}
	}
	let last = &mut doc.nodes[parent].style.cache.siblings;
	let resized = std::mem::replace(last, place) != place;
	(first, resized)
}

/// Hashes element `c` as selectors testing it as a sibling see it: its
/// identity and tag and the classes, attributes and state flags they test.
fn hash_sibling(doc: &Document, c: NodeId, hasher: &mut stencil_hash::ContentHasher) {
	let deps = &doc.styles.deps;
	let n = &doc.nodes[c];
	c.hash(hasher);
	n.tag().hash(hasher);
	deps.sibling_state(n).hash(hasher);
	for class in n
		.classes
		.iter()
		.filter(|k| deps.sibling_classes.contains(k))
	{
		class.hash(hasher);
	}
	for (name, value) in n
		.attrs
		.iter()
		.filter(|(name, _)| deps.sibling_attrs.contains(name))
	{
		name.hash(hasher);
		value.text().hash(hasher);
	}
}

/// Restyles a generated `::before` / `::after` / `::marker` node from its
/// host's pseudo-element style; returns the frame entering its children.
fn enter_generated(doc: &mut Document, node: NodeId, pass: Pass, animated: bool) -> Option<Frame> {
	let n = &doc.nodes[node];
	let styled = n.style.styled;
	let source = n.parent.and_then(|host| {
		let host = &doc.nodes[host].style;
		match n.pseudo {
			Some(PseudoElement::Before) => host.pseudo.before.clone(),
			Some(PseudoElement::After) => host.pseudo.after.clone(),
			Some(PseudoElement::Marker) => host.pseudo.marker.clone(),
			_ => None,
		}
	});
	let Some(new) = source else {
		clear_style_flags(doc, node);
		return None;
	};
	let base_changed = !styled || !Rc::ptr_eq(&new, &n.style.base);
	let vars = if styled {
		VarMask::between(&n.style.base.vars, &new.vars)
	} else {
		VarMask::default()
	};
	if base_changed {
		let old = (styled && !pass.fresh).then(|| Rc::clone(&n.style.base));
		anim::style_changed(doc, node, old.as_deref(), &new);
		doc.nodes[node].style.base = new;
	} else if pass.fresh {
		anim::style_changed(doc, node, None, &new);
	}
	let change = finalize(doc, node, base_changed, animated || pass.fresh, !styled, vars, 0);
	doc.nodes[node].style.styled = true;
	let pass = Pass {
		full:           pass.full,
		rematch:        false,
		placement:      Placement::default(),
		prev:           None,
		recascade:      change.inherit || pass.full,
		prune:          None,
		vars:           VarMask::default(),
		parent_changed: change.changed || pass.full,
		fresh:          pass.fresh,
		force:          pass.force,
	};
	let len = doc.nodes[node].children.len();
	Some(Frame { node, len, next: 0, entered: false, kind: FrameKind::Generated { pass } })
}

/// Applies an animation-only change without walking the tree when nothing
/// it can change reaches descendants, layout or a still pointer.
pub(crate) fn repaint_overlay(doc: &mut Document, node: NodeId) -> bool {
	let n = &doc.nodes[node];
	if !n.style.styled
		|| n.is_text()
		|| n
			.dirty
			.intersects(Dirty::STYLE | Dirty::CASCADE | Dirty::ANIMATED)
		|| doc.styles_pending(node)
		|| (!doc.styles.hiding.is_empty() && hidden_boundary(&doc.nodes, node))
	{
		return false;
	}
	let explicit = doc.styles.explicit_inherit.get();
	let eligible = |p: Property| {
		!p.inherited()
			&& !has_longhand(&explicit, p)
			&& matches!(p.invalidation(), Invalidation::Paint | Invalidation::Composite)
	};
	let mut candidates = n
		.style
		.cache
		.overlay
		.as_deref()
		.copied()
		.unwrap_or_default();
	for &(p, _) in n.anim.overlay() {
		let i = p.index();
		candidates[i / 64] |= 1 << (i % 64);
	}
	let mut safe = true;
	for_each_longhand(&candidates, |p| safe &= eligible(p));
	// A registered filter may read arbitrary style values to decide whether
	// it needs a layer. Leave those effects to the full cascade.
	let filters = [Property::Filter, Property::BackdropFilter]
		.into_iter()
		.any(|p| {
			matches!(n.style.computed.get(p), Value::Filters(filters)
			if filters.iter().any(|f| matches!(f, css::FilterFn::Registered { .. })))
		});
	if !safe || filters {
		return false;
	}
	if !hit_neutral(&candidates, || {
		let before = n.style.computed.number(Property::Opacity).unwrap_or(1.0);
		let effective = n
			.anim
			.overlay()
			.iter()
			.find_map(|(p, value)| (*p == Property::Opacity).then_some(value))
			.unwrap_or_else(|| n.style.base.get(Property::Opacity));
		let after = if let Value::Number(n) = effective {
			*n
		} else {
			1.0
		};
		(before < 1.0) != (after < 1.0)
	}) {
		return false;
	}
	let old = Rc::clone(&n.style.computed);
	if !paint_only_animation(doc, node) {
		doc.bump();
	}
	if finalize(doc, node, false, true, false, VarMask::default(), 0).changed {
		sync_overlay_text(doc, node, &old);
		note_lengths(doc, node);
	}
	true
}

/// Brings the direct text children sharing `old` along with the overlay.
fn sync_overlay_text(doc: &mut Document, node: NodeId, old: &Rc<ComputedStyle>) {
	let new = Rc::clone(&doc.nodes[node].style.computed);
	for i in 0..doc.nodes[node].children.len() {
		let c = doc.nodes[node].children[i];
		let t = &mut doc.nodes[c];
		if t.is_text() && Rc::ptr_eq(&t.style.computed, old) {
			t.style.base = Rc::clone(&new);
			t.style.computed = Rc::clone(&new);
		}
	}
}

/// Whether a normally reset slot property is explicitly inherited.
pub(crate) fn slot_inherited(doc: &Document, properties: &[Property]) -> bool {
	let explicit = doc.styles.explicit_inherit.get();
	properties.iter().any(|&p| has_longhand(&explicit, p))
}

/// Publishes a value slot's computed style for existing CSSOM readers,
/// mutating its snapshot in place when no caller kept the old one.
pub(crate) fn slot_restyle(doc: &mut Document, node: NodeId) {
	let n = &doc.nodes[node];
	let base = Rc::clone(&n.style.base);
	let mut computed = std::mem::replace(&mut doc.nodes[node].style.computed, Rc::clone(&base));
	let mut texts = SmallVec::<[NodeId; 4]>::new();
	for i in 0..doc.nodes[node].children.len() {
		let c = doc.nodes[node].children[i];
		let t = &mut doc.nodes[c];
		if t.is_text() && Rc::ptr_eq(&t.style.computed, &computed) {
			t.style.base = Rc::clone(&base);
			t.style.computed = Rc::clone(&base);
			texts.push(c);
		}
	}
	let n = &mut doc.nodes[node];
	let mut held = [0; WORDS];
	for &(p, _) in n.anim.overlay() {
		let i = p.index();
		held[i / 64] |= 1 << (i % 64);
	}
	let old_overlay = n.style.cache.replace_overlay(held);
	// The style walk always publishes a new base and its computed style
	// together. Only values overridden by the previous overlay can differ.
	if n.anim.overlay().is_empty() {
		computed = base;
	} else {
		let effective = Rc::make_mut(&mut computed);
		for_each_longhand(&old_overlay, |p| {
			if !has_longhand(&held, p) {
				effective.values.copy(p, base.get(p));
			}
		});
		effective.reads_viewport = base.reads_viewport;
		effective.reads_scheme = base.reads_scheme;
		effective.length_reads = base.length_reads;
		overlay_lengths(doc, node, effective);
	}
	for c in texts {
		let t = &mut doc.nodes[c];
		t.style.base = Rc::clone(&computed);
		t.style.computed = Rc::clone(&computed);
	}
	doc.nodes[node].style.computed = computed;
	note_lengths(doc, node);
}

fn overlay_lengths(doc: &Document, node: NodeId, effective: &mut ComputedStyle) {
	let n = &doc.nodes[node];
	cascade::apply_overlay(
		effective,
		n.anim.overlay(),
		lengths(doc, node == doc.root()),
		&doc.styles.initial,
		n.parent.map(|p| &*doc.nodes[p].style.computed),
	);
}

/// Points a text node's style at its parent's computed style.
fn sync_text(doc: &mut Document, node: NodeId) {
	let Some(parent) = doc.nodes[node].parent else {
		return;
	};
	let style = Rc::clone(&doc.nodes[parent].style.computed);
	if !doc.styles.hidden_roots.is_empty() {
		let old = Rc::clone(&doc.nodes[node].style.computed);
		restyled_boundary(doc, node, &old, &style);
	}
	let n = &mut doc.nodes[node];
	n.style.base = Rc::clone(&style);
	n.style.computed = style;
	n.style.styled = true;
}

/// Applies the animation overlay onto the base style, stores the result and
/// marks layout/paint according to what changed; `vars` are the custom
/// properties that changed with the base style. A nonzero `patch_delta`
/// names the exact differences from the former computed style to this base.
fn finalize(
	doc: &mut Document,
	node: NodeId,
	base_changed: bool,
	animated: bool,
	first: bool,
	vars: VarMask,
	patch_delta: u8,
) -> Change {
	if !(base_changed || animated || first) {
		return Change::default();
	}
	let n = &doc.nodes[node];
	let base = Rc::clone(&n.style.base);
	let anim_overlay = n.anim.overlay();
	let mut overlay: Longhands = [0; WORDS];
	let computed = if anim_overlay.is_empty() {
		base
	} else {
		let mut overlaid = false;
		for (property, value) in anim_overlay {
			let i = property.index();
			overlay[i / 64] |= 1 << (i % 64);
			overlaid |= !groups::value_eq(base.get(*property), value);
		}
		if overlaid {
			let mut effective = (*base).clone();
			overlay_lengths(doc, node, &mut effective);
			Rc::new(effective)
		} else {
			base
		}
	};
	// Starting or retargeting a transition can overlay a different value.
	let patched = patch_delta != 0 && Rc::ptr_eq(&computed, &n.style.base);
	let old = Rc::clone(&n.style.computed);
	let candidates = if anim_overlay.is_empty() && n.style.cache.overlay.is_none() {
		overlay
	} else {
		let previous = doc.nodes[node].style.cache.replace_overlay(overlay);
		std::array::from_fn(|i| overlay[i] | previous[i])
	};
	if !first && Rc::ptr_eq(&old, &computed) {
		return Change::default();
	}
	if base_changed || first || !promotion_neutral(&candidates) {
		doc.paint.invalidate_promotion();
	}
	let (invalidation, inherit, prune) = if first {
		(Invalidation::Layout, true, None)
	} else if patched {
		let mut changed = [0; WORDS];
		for (i, &p) in cascade::PATCHABLE.iter().enumerate() {
			if patch_delta & (1 << i) != 0 {
				changed[p.index() / 64] |= 1 << (p.index() % 64);
			}
		}
		(Invalidation::Composite, reaches_children(doc, &changed), Some(changed))
	} else {
		diff(
			&old,
			&computed,
			&doc.styles.explicit_inherit.get(),
			vars,
			(!base_changed).then_some(&candidates),
		)
	};
	match invalidation {
		// SVG content has no CSS box: layout-affecting values only repaint.
		Invalidation::Layout if !doc.is_svg_content(node) => doc.relayout(node),
		Invalidation::Layout | Invalidation::Paint => doc.mark_repaint(node),
		Invalidation::Composite => doc.recomposite(node),
		Invalidation::None => {},
	}
	// A `cursor` change invalidates nothing else, but a still pointer over
	// the node must pick it up (a view toggling its cursor on a modifier).
	// A change of only values no hit test reads (a color shimmer, a
	// background sweep, a fade that keeps its stacking context) leaves
	// the target under a still pointer as it was.
	// `filters::reorders` derives `Look::of(new)` over every property the
	// paint order reads: the two checks below ask the same question of this
	// node and style, so it is derived at most once.
	let reorders_cache: std::cell::Cell<Option<bool>> = std::cell::Cell::new(None);
	let reorders = |doc: &Document, style: &ComputedStyle| {
		reorders_cache.get().unwrap_or_else(|| {
			let value = crate::paint::filters::reorders(&doc.nodes[node], style);
			reorders_cache.set(Some(value));
			value
		})
	};
	let hit_moved = invalidation != Invalidation::None
		&& !(vars.is_empty()
			&& prune
				.as_ref()
				.is_some_and(|changed| hit_neutral(changed, || reorders(&*doc, &computed))));
	if hit_moved {
		doc.input.moved(node);
	} else if old.keyword(Property::Cursor) != computed.keyword(Property::Cursor) {
		doc.input.cursor_changed(node);
	}
	if invalidation != Invalidation::None {
		// The accessibility tree reads a few longhands; geometry (transforms,
		// boxes) only moves bounds, and relayout records the boxes it moves.
		if crate::a11y::reads_style(&old, &computed) {
			doc.changed(node);
		} else if matches!(invalidation, Invalidation::Layout | Invalidation::Composite) {
			doc.moved(node);
		} else if !vars.is_empty()
			|| !prune.as_ref().is_some_and(registered_paint_only)
			|| reorders(&*doc, &computed)
		{
			// Registered paint-only longhands do not alter shaped text,
			// resolved text paint, layout or accessibility. Preserve the
			// inline bake cache unless one changes what the paint order
			// reads, which it rebuilds only at a new generation.
			doc.bump();
		}
	}
	crate::extension::style_changed(doc, node, &computed);
	let tag = doc.nodes[node].tag();
	let was = if first {
		Keyword::Visible
	} else {
		crate::visibility::used(tag, &old)
	};
	let is = crate::visibility::used(tag, &computed);
	if was != is && doc.nodes[node].pseudo.is_none() {
		crate::visibility::styled(doc, node, was, is);
	}
	restyled_boundary(doc, node, &old, &computed);
	if !groups::value_eq(old.get(Property::Perspective), computed.get(Property::Perspective)) {
		doc.paint.invalidate_slot_environment();
	}
	doc.restyle_fragments(node, &old, &computed);
	doc.anim.value_slots.invalidate_transform(node);
	let mut query = doc.styles.uses_containers
		&& invalidation == Invalidation::Layout
		&& (old.get(Property::ContainerType) != computed.get(Property::ContainerType)
			|| (matches!(
				computed.keyword(Property::ContainerType),
				Some(Keyword::Size | Keyword::InlineSize)
			) && (old.get(Property::ContainerName) != computed.get(Property::ContainerName)
				|| conditions::answers_queries(&old) != conditions::answers_queries(&computed)
				|| old.get(Property::WritingMode) != computed.get(Property::WritingMode)
				|| old.zoom() != computed.zoom())));
	if query {
		doc.container_geometry_changed(node);
	}
	if doc.anim.has_scroll_linked()
		&& (old.keyword(Property::OverflowX) != computed.keyword(Property::OverflowX)
			|| old.keyword(Property::OverflowY) != computed.keyword(Property::OverflowY)
			|| old.keyword(Property::Display) != computed.keyword(Property::Display))
	{
		doc.anim.invalidate_scroll_resolution();
	}
	if !doc.nodes[node].is_text() {
		if !computed.is(Property::MixBlendMode, Keyword::Normal) {
			doc.paint.blending.insert(node);
		} else if !doc.paint.blending.is_empty() {
			doc.paint.blending.remove(&node);
		}
	}
	let style = &mut doc.nodes[node].style;
	style.last_change = invalidation;
	style.computed = computed;
	if doc.styles.uses_containers
		&& !first
		&& matches!(
			style.computed.keyword(Property::ContainerType),
			Some(Keyword::Size | Keyword::InlineSize)
		) {
		let scheme_changed = old.scheme() != style.computed.scheme();
		if !vars.is_empty() || scheme_changed {
			query |= doc.container_variables_changed(node, vars, scheme_changed);
		}
	}
	Change { changed: true, query, vars, inherit, prune }
}

/// Whether every animated longhand in `candidates` is confined to painting
/// the background and cannot change promotion eligibility.
fn promotion_neutral(candidates: &Longhands) -> bool {
	let mut neutral = true;
	for_each_longhand(candidates, |p| {
		neutral &= matches!(
			p,
			Property::BackgroundColor | Property::BackgroundPosition | Property::BackgroundSize
		);
	});
	neutral
}

/// Whether `property` is a registered longhand that only repaints
/// ([`Invalidation::Paint`]): extensions read it while painting, never for
/// shaped text, resolved text paint, layout, hit tests or accessibility.
fn registered_paint(property: Property) -> bool {
	property.is_registered() && property.invalidation() == Invalidation::Paint
}

/// Whether every longhand in `changed` is one no hit test
/// ([`crate::Document::hit_test`]) reads, directly or through the paint order
/// and box geometry it walks: colors, background positions and sizes,
/// registered paint-only longhands, and `opacity` unless `reorders()` (a value
/// crossing 1 makes or ends a stacking context, which the walk follows).
fn hit_neutral(changed: &Longhands, reorders: impl FnOnce() -> bool) -> bool {
	let mut only = true;
	let mut opacity = false;
	for_each_longhand(changed, |property| {
		if property == Property::Opacity {
			opacity = true;
			return;
		}
		only &= registered_paint(property)
			|| matches!(
				property,
				Property::Color
					| Property::BackgroundColor
					| Property::BackgroundPosition
					| Property::BackgroundSize
					| Property::BorderTopColor
					| Property::BorderRightColor
					| Property::BorderBottomColor
					| Property::BorderLeftColor
					| Property::OutlineColor
					| Property::TextDecorationColor
					| Property::CaretColor
			);
	});
	only && !(opacity && reorders())
}

/// Whether every longhand in `changed` is a registered paint-only one.
fn registered_paint_only(changed: &Longhands) -> bool {
	let mut only = true;
	for_each_longhand(changed, |property| only &= registered_paint(property));
	only
}

/// Whether `node` animates only registered paint-only longhands: they change
/// neither paragraph geometry nor resolved text paint. Includes the last
/// overlay so an animation finishing is safe too.
pub(crate) fn paint_only_animation(doc: &Document, node: NodeId) -> bool {
	let n = doc.node(node);
	let mut any = false;
	let mut only = true;
	for &(property, _) in n.anim.overlay() {
		any = true;
		only &= registered_paint(property);
	}
	if let Some(previous) = &n.style.cache.overlay {
		for_each_longhand(previous, |property| {
			any = true;
			only &= registered_paint(property);
		});
	}
	any && only
}

/// The most expensive invalidation among changed longhands; whether
/// children must recompute (inherited values, `display`, explicitly inherited
/// values or the custom properties `vars` changed); and the changed
/// longhands, unless `font-size` or `font-weight` changed: children's
/// cascades read those beyond inheriting them (`em`, `bolder`), so no child
/// may keep its style ([`spares`]). A child keeping its style under
/// changed custom properties takes the new ones ([`revar`]). A `display`
/// change (blockification) spares the children that declare only displays
/// blockification keeps. When only the animation overlay changed,
/// `candidates` includes its previous and current properties: values outside
/// that union still come from the unchanged base.
fn diff(
	old: &ComputedStyle,
	new: &ComputedStyle,
	explicit_inherit: &Longhands,
	vars: VarMask,
	candidates: Option<&Longhands>,
) -> (Invalidation, bool, Option<Longhands>) {
	let mut invalidation = Invalidation::None;
	let mut inherit = false;
	let mut changed: Longhands = [0; WORDS];
	old.values.for_each_difference(&new.values, |p| {
		if candidates.is_none_or(|set| has_longhand(set, p)) {
			let i = p.index();
			invalidation = invalidation.max(p.invalidation());
			inherit |= p.inherited() || has_longhand(explicit_inherit, p) || p == Property::Display;
			changed[i / 64] |= 1 << (i % 64);
		}
	});
	let prunable = ![Property::FontSize, Property::FontWeight]
		.into_iter()
		.any(|p| has_longhand(&changed, p));
	if !vars.is_empty() {
		inherit = true;
		// Painters read custom properties (`PaintCx::style.var`).
		invalidation = invalidation.max(Invalidation::Paint);
	}
	(invalidation, inherit, prunable.then_some(changed))
}

/// Whether styled element `node`, its selector matches current, computes its
/// style again without a cascade after its parent's computed style changed
/// in the `changed` longhands only (`font-size` and `font-weight` unchanged;
/// changed custom properties are [`revar`]'s to check): `Some` with the
/// changed inherited longhands it takes over from the parent as they are
/// ([`ComputedStyle::adopting`]; none: it keeps its values), `None` when a
/// cascade is due.
///
/// Each changed longhand is either declared or adopted:
/// - Declared: the element's own declarations (element rules, inline style,
///   presentational hints) set it, and none of their declarations of it reads
///   the parent: no `inherit`, no `unset` of an inherited longhand, no `color:
///   currentcolor`, no `all`, and no `var()` that substitutes to one of those
///   or fails (`unset`). Then whichever declaration wins the cascade computes
///   independently of the parent (`em` reads the element's own, unchanged font
///   size; `var()` its own custom properties). The parent's `display` changing
///   (whether its children are blockified flex or grid items) spares an element
///   that declares `display`, only values blockification keeps (`block`,
///   `flex`, `grid`, `none`, …).
/// - Adopted: an inherited longhand in [`ADOPTABLE`] the element does not
///   declare reaches it only by inheritance, and no other value's computation
///   reads it, so it is a copy of the parent's. `color-scheme` is read by
///   `light-dark()`: it is adoptable only by an element none of whose values
///   picked one ([`ComputedStyle::reads_scheme`]), so a theme flip restyles the
///   elements whose colors follow the scheme, not every element below the root.
///
/// A changed reset longhand the element does not declare does not reach it.
fn spares(doc: &Document, node: NodeId, changed: &Longhands) -> Option<Longhands> {
	let n = &doc.nodes[node];
	if reads_length(&n.style, |r| r.font) {
		let mut font_changed = false;
		for_each_longhand(changed, |p| {
			font_changed |= cascade::font_property(p) || p == Property::LineHeight;
		});
		if font_changed {
			return None;
		}
	}
	let hints = presentational_hints(n);
	let vars = &n.style.base.vars;
	let axes_changed = has_longhand(changed, Property::WritingMode)
		|| has_longhand(changed, Property::Direction)
		|| has_longhand(changed, Property::TextOrientation);
	let parent = n.parent.map(|p| &*doc.nodes[p].style.computed);
	let logical_reads_change = |p: Property| {
		p.is_logical()
			&& (axes_changed
				|| parent.is_some_and(|parent| has_longhand(changed, parent.physical_property(p))))
	};
	let mut declared: Longhands = [0; WORDS];
	// Records the declared value of changed longhand `p` (`None`: invalid at
	// computed-value time, so `unset`); false when it reads the parent's.
	// A `display: contents` element passes the parent's `display` on to its
	// children's blockification ([`lays_out_items`]).
	let mut record = |p: Property, value: Option<&Value>| match value {
		_ if p == Property::Display
			&& !matches!(value, Some(&Value::Keyword(k))
				if k != Keyword::Contents && cascade::blockified(k) == k) =>
		{
			false
		},
		Some(Value::Wide(CssWide::Inherit)) => false,
		None | Some(Value::Wide(CssWide::Unset)) if p.inherited() => false,
		// A declared zoom multiplies the parent's.
		_ if p == Property::Zoom => false,
		Some(Value::Keyword(Keyword::CurrentColor)) if p == Property::Color => false,
		_ => {
			declared[p.index() / 64] |= 1 << (p.index() % 64);
			true
		},
	};
	let inline = n.inline.as_deref();
	if let Some(inline) = inline {
		for p in inline.slotted() {
			if logical_reads_change(p)
				|| (has_longhand(changed, p) && !record(p, inline.value(p).as_ref()))
			{
				return None;
			}
		}
	}
	let declarations = n
		.style
		.cache
		.matched
		.iter()
		.filter(|m| m.pseudo.is_none())
		.flat_map(|m| m.rule.declarations().iter().map(|d| (d, m.rule.confined())))
		.chain(
			inline
				.map_or_default(InlineStyle::rest)
				.iter()
				.map(|d| (d, false)),
		)
		.chain(hints.iter().map(|d| (d, false)));
	for (d, confined) in declarations {
		let p = d.property;
		if logical_reads_change(p) || p.longhands().iter().copied().any(logical_reads_change) {
			return None;
		}
		match &d.value {
			DeclValue::Custom { .. } => {},
			_ if p == Property::All => return None,
			DeclValue::Unresolved(raw) => {
				let longhands = if p.is_shorthand() {
					p.longhands()
				} else {
					std::slice::from_ref(&p)
				};
				if !longhands.iter().any(|&l| has_longhand(changed, l)) {
					continue;
				}
				// As the cascade resolves it ([`Rule::confined`]).
				let scheme = n.style.base.scheme();
				let resolved = resolve::resolve(p, raw, vars, scheme).filter(|list| {
					confinement_allows(confined, list, vars, |trusted| {
						resolve::resolve(p, raw, trusted, scheme)
					})
				});
				for &l in longhands.iter().filter(|&&l| has_longhand(changed, l)) {
					let value = resolved
						.iter()
						.flat_map(|list| list.iter())
						.find(|(q, _)| *q == l)
						.map(|(_, v)| v);
					if !record(l, value) {
						return None;
					}
				}
			},
			DeclValue::Bound(_) if has_longhand(changed, p) => return None,
			DeclValue::Bound(_) => {},
			DeclValue::Value(_) if p.is_shorthand() || !has_longhand(changed, p) => {},
			DeclValue::Value(value) => {
				if !record(p, Some(value)) {
					return None;
				}
			},
		}
	}
	// Every changed inherited longhand is declared or adoptable, and
	// `display` declared if it changed (undeclared, its initial `inline` is
	// blockified).
	let mut adopted: Longhands = [0; WORDS];
	for (word, (&c, &d)) in changed.iter().zip(&declared).enumerate() {
		let mut missing = c & !d;
		while missing != 0 {
			let bit = missing.trailing_zeros() as usize;
			let p = Property::from_index(word * 64 + bit);
			// Any `light-dark()`, declared or reached through `var()`, follows
			// the inherited scheme.
			if p == Property::Display
				|| (p.inherited() && !ADOPTABLE.contains(&p))
				|| (p == Property::ColorScheme && n.style.base.reads_scheme)
			{
				return None;
			}
			if p.inherited() {
				adopted[word] |= 1 << bit;
			}
			missing &= missing - 1;
		}
	}
	Some(adopted)
}

/// Whether children of a box with this style are flex or grid items.
fn is_flex_or_grid(style: &ComputedStyle) -> bool {
	matches!(
		style.keyword(Property::Display),
		Some(Keyword::Flex | Keyword::InlineFlex | Keyword::Grid | Keyword::InlineGrid)
	)
}

/// Whether the children of element `node` are flex or grid items, so their
/// boxes blockify: it is a flex or grid container, or `display: contents`
/// (no box of its own) whose box parent is one (CSS Display 3 §2.5).
fn lays_out_items(doc: &Document, node: NodeId) -> bool {
	let mut at = node;
	loop {
		let style = &doc.nodes[at].style.computed;
		if !style.is(Property::Display, Keyword::Contents) {
			return is_flex_or_grid(style);
		}
		match doc.nodes[at].parent {
			Some(parent) => at = parent,
			None => return false,
		}
	}
}

/// Outcome of [`revar`].
enum Revar {
	/// The element's custom properties did not change.
	Same,
	/// Its kept values with its new custom properties, and which changed.
	Swapped(Box<ComputedStyle>, VarMask),
	/// One of its declarations reads a changed variable: a cascade is due.
	Cascade,
}

/// Element `node`'s kept values (its parent's change spared them,
/// [`spares`]) under the parent's changed custom properties `parent`:
/// recomputes only its own variables, then checks that none of its
/// declarations (pseudo-elements' included) reads a changed one.
fn revar(doc: &Document, node: NodeId, parent: VarMask) -> Revar {
	let n = &doc.nodes[node];
	let base = &n.style.base;
	let has_own_custom = n.style.cache.own_vars
		|| n
			.style
			.cache
			.matched
			.iter()
			.any(|m| m.pseudo.is_none() && m.rule.has_custom())
		|| n.inline.as_deref().is_some_and(|i| {
			i.rest()
				.iter()
				.any(|d| matches!(d.value, DeclValue::Custom { .. }))
		});
	let vars = if has_own_custom {
		let input = CascadeInput {
			starting:    false,
			matched:     &n.style.cache.matched,
			pseudo:      None,
			inline:      n.inline.as_deref(),
			hints:       &[],
			parent:      n.parent.map(|p| &*doc.nodes[p].style.computed),
			initial:     &doc.styles.initial,
			lengths:     lengths(doc, node == doc.root()),
			blockify:    false,
			svg_content: doc.is_svg_content(node),
			old_vars:    Some(&base.vars),
			old_values:  None,
			reads_reset: Cell::new(false),
		};
		cascade::custom_vars(&input)
	} else {
		n.parent
			.map_or_default(|p| Rc::clone(&doc.nodes[p].style.computed.vars))
	};
	if Rc::ptr_eq(&vars, &base.vars) {
		return Revar::Same;
	}
	let changed = if has_own_custom {
		VarMask::between(&base.vars, &vars)
	} else {
		parent
	};
	let reads = n
		.style
		.cache
		.matched
		.iter()
		.any(|m| changed.overlaps(m.rule.var_reads()))
		|| n.inline.as_deref().is_some_and(|inline| {
			inline.rest().iter().any(|d| match &d.value {
				DeclValue::Unresolved(raw) => changed.read_by(raw),
				DeclValue::Bound(_) => !changed.is_empty(),
				_ => false,
			})
		})
		|| hints_read(n, changed);
	if reads {
		return Revar::Cascade;
	}
	let style = ComputedStyle {
		values: base.values.clone(),
		vars,
		reads_viewport: base.reads_viewport,
		reads_scheme: base.reads_scheme,
		length_reads: base.length_reads,
	};
	Revar::Swapped(Box::new(style), changed)
}

/// Whether a `::before`/`::after` style generates a box.
fn generates_box(style: &ComputedStyle) -> bool {
	matches!(style.get(Property::Content), Value::Content(_))
		&& !style.is(Property::Display, Keyword::None)
}

/// Keeps `old` when it equals `new` (stable `Rc`s avoid needless restyles of
/// generated nodes).
fn keep_equal(
	old: Option<&Rc<ComputedStyle>>,
	new: Option<ComputedStyle>,
) -> Option<Rc<ComputedStyle>> {
	let new = new?;
	match old {
		Some(old) if **old == new => Some(Rc::clone(old)),
		_ => Some(Rc::new(new)),
	}
}

/// Recomputes the pseudo-element styles of element `node` from its matched
/// rules and its (final) computed style.
fn update_pseudo_styles(doc: &mut Document, node: NodeId) {
	let n = &doc.nodes[node];
	let host = Rc::clone(&n.style.computed);
	let matched = n.style.cache.matched.as_slice();
	let has_pseudo_rules = matched
		.iter()
		.any(|m| m.pseudo.is_some() && !m.rule.starting);
	let list_marker = !host.is(Property::Display, Keyword::None)
		&& host.is(Property::Display, Keyword::ListItem)
		&& !host.is(Property::ListStyleType, Keyword::None);
	if !has_pseudo_rules && !list_marker {
		let pseudo = &mut doc.nodes[node].style.pseudo;
		let highlights_changed = pseudo.spelling_error.is_some() || !pseudo.highlights.is_empty();
		let scrollbar_changed = pseudo.hide_scrollbar;
		*pseudo = crate::lazy::Lazy::default();
		if scrollbar_changed || highlights_changed {
			doc.mark_repaint(node);
		}
		return;
	}
	let styles = &doc.styles;
	let run =
		|kind: PseudoElement, parent: &ComputedStyle, blockify: bool, old_values: Option<&Values>| {
			cascade(&CascadeInput {
				starting: false,
				matched,
				pseudo: Some(kind),
				inline: None,
				hints: &[],
				parent: Some(parent),
				initial: &styles.initial,
				lengths: lengths(doc, false),
				blockify,
				svg_content: false,
				old_vars: None,
				old_values,
				reads_reset: Cell::new(false),
			})
		};
	let rendered = !host.is(Property::Display, Keyword::None);
	let replaced = n
		.tag()
		.is_some_and(|t| t.is_text_field() || matches!(t, Tag::Img | Tag::Svg) || t.is_svg_content());
	let host_flex = lays_out_items(doc, node);
	let content_box = |kind: PseudoElement| {
		let old_values = match kind {
			PseudoElement::Before => n.style.pseudo.before.as_deref(),
			PseudoElement::After => n.style.pseudo.after.as_deref(),
			_ => None,
		}
		.map(|s| &s.values);
		(rendered && !replaced && rules_for(matched, kind).any(|m| m.rule.has_content()))
			.then(|| run(kind, &host, host_flex, old_values))
			.filter(generates_box)
	};
	let before = content_box(PseudoElement::Before);
	let after = content_box(PseudoElement::After);
	let marker = (rendered
		&& host.is(Property::Display, Keyword::ListItem)
		&& !host.is(Property::ListStyleType, Keyword::None))
	.then(|| {
		run(PseudoElement::Marker, &host, false, n.style.pseudo.marker.as_deref().map(|s| &s.values))
	});
	let field = n.tag().is_some_and(Tag::is_text_field);
	let placeholder = (field
		&& rules_for(matched, PseudoElement::Placeholder)
			.next()
			.is_some())
	.then(|| {
		run(
			PseudoElement::Placeholder,
			&host,
			false,
			n.style.pseudo.placeholder.as_deref().map(|s| &s.values),
		)
	});
	// Highlight pseudo-elements paint a field's spelling marks and ranges,
	// and ranges of ordinary text. Each keeps the host's text color, mark
	// color or background unless its rules set one.
	let declares = |kind: PseudoElement, properties: &[Property]| {
		rules_for(matched, kind)
			.flat_map(|m| m.rule.declarations().iter())
			.any(|d| properties.contains(&d.property))
	};
	let spelling_error = (field
		&& rules_for(matched, PseudoElement::SpellingError)
			.next()
			.is_some())
	.then(|| {
		let kind = PseudoElement::SpellingError;
		let old = n.style.pseudo.spelling_error.as_deref().map(|s| &s.values);
		let mut style = run(kind, &host, false, old);
		if !declares(kind, &[Property::TextDecorationColor, Property::TextDecoration]) {
			let red = Value::Color(crate::input::spelling::MARK_COLOR);
			style.set(Property::TextDecorationColor, red);
		}
		style
	});
	let mut highlights: SmallVec<[(css::HighlightName, ComputedStyle); 1]> = SmallVec::new();
	for m in matched {
		if let Some(kind @ PseudoElement::Highlight(name)) = m.pseudo
			&& !m.rule.starting
			&& !highlights.iter().any(|(h, _)| *h == name)
		{
			let old = n
				.style
				.pseudo
				.highlights
				.iter()
				.find(|(h, _)| *h == name)
				.map(|(_, s)| &s.values);
			let mut style = run(kind, &host, false, old);
			if !declares(kind, &[Property::Color]) {
				style.set(Property::Color, Value::Keyword(Keyword::CurrentColor));
			}
			highlights.push((name, style));
		}
	}
	let hide_scrollbar = rules_for(matched, PseudoElement::WebkitScrollbar)
		.flat_map(|m| m.rule.declarations().iter())
		.filter(|d| d.property == Property::Display)
		.last()
		.is_some_and(|d| d.value == DeclValue::Value(Value::Keyword(Keyword::None)));
	let selection_rules: SmallVec<[&Matched; 2]> =
		rules_for(matched, PseudoElement::Selection).collect();
	let mut fresh_selection = None;
	let selection = if selection_rules.is_empty() {
		None
	} else {
		let key: SelectionKey = (
			selection_rules
				.iter()
				.map(|m| Rc::as_ptr(&m.rule).addr())
				.collect(),
			Rc::as_ptr(&host.vars).addr(),
			host.scheme() == css::Scheme::Dark,
		);
		let cached = styles
			.selection_cache
			.get(&key)
			.map(|(_, style)| Rc::clone(style));
		cached.or_else(|| {
			// The originating element's vars and `color-scheme`, so
			// `light-dark()` picks by the host's used scheme.
			let mut parent = (*styles.initial).clone();
			parent.vars = Rc::clone(&host.vars);
			parent.set(Property::ColorScheme, host.get(Property::ColorScheme).clone());
			let mut style = run(PseudoElement::Selection, &parent, false, None);
			let sets_color = selection_rules
				.iter()
				.flat_map(|m| m.rule.declarations().iter())
				.any(|d| d.property == Property::Color);
			if !sets_color {
				style.set(Property::Color, Value::Keyword(Keyword::CurrentColor));
			}
			// Only the colors are read: without the host's vars the style
			// does not keep them alive, and hosts whose vars differ only in
			// names the rules do not read (mostly a host and its parent)
			// share it.
			style.vars = Rc::clone(&styles.initial.vars);
			let style = n
				.parent
				.and_then(|p| doc.nodes[p].style.pseudo.selection.clone())
				.filter(|s| **s == style)
				.unwrap_or_else(|| Rc::new(style));
			fresh_selection = Some((key, Rc::clone(&style)));
			Some(style)
		})
	};
	// Ends the borrow of the node's matched rules before the node is mutated.
	drop(selection_rules);
	if let Some((key, style)) = fresh_selection {
		doc.styles.cache_selection(key, &host.vars, style);
	}
	let pseudo = &mut doc.nodes[node].style.pseudo;
	if before.is_none()
		&& after.is_none()
		&& marker.is_none()
		&& placeholder.is_none()
		&& selection.is_none()
		&& spelling_error.is_none()
		&& highlights.is_empty()
		&& !hide_scrollbar
	{
		// No pseudo-element styles: the element drops its box, if any.
		if pseudo.held_mut().is_some() {
			let highlights_changed = pseudo.spelling_error.is_some() || !pseudo.highlights.is_empty();
			let scrollbar_changed = pseudo.hide_scrollbar;
			*pseudo = crate::lazy::Lazy::default();
			if highlights_changed {
				doc.repaint_highlights(node);
			} else if scrollbar_changed {
				doc.mark_repaint(node);
			}
		}
		return;
	}
	let style = &mut **pseudo;
	style.before = keep_equal(style.before.as_ref(), before);
	style.after = keep_equal(style.after.as_ref(), after);
	style.marker = keep_equal(style.marker.as_ref(), marker);
	style.placeholder = keep_equal(style.placeholder.as_ref(), placeholder);
	style.selection = selection;
	let spelling_error = keep_equal(style.spelling_error.as_ref(), spelling_error);
	let mut highlights_changed = match (&style.spelling_error, &spelling_error) {
		(Some(old), Some(new)) => !Rc::ptr_eq(old, new),
		(old, new) => old.is_some() != new.is_some(),
	};
	style.spelling_error = spelling_error;
	let same_highlights = style.highlights.len() == highlights.len()
		&& style
			.highlights
			.iter()
			.zip(&highlights)
			.all(|((a, old), (b, new))| a == b && **old == *new);
	if !same_highlights {
		style.highlights = highlights
			.into_iter()
			.map(|(name, computed)| (name, Rc::new(computed)))
			.collect();
		highlights_changed = true;
	}
	let scrollbar_changed = style.hide_scrollbar != hide_scrollbar;
	style.hide_scrollbar = hide_scrollbar;
	// A pseudo-only selector change can leave the host's computed style
	// identical, but changes its paint-order scrollbar decision or the
	// colors its spelling marks and highlighted ranges paint in.
	if highlights_changed {
		doc.repaint_highlights(node);
	} else if scrollbar_changed {
		doc.mark_repaint(node);
	}
}

/// Whether one of an element's pseudo-element styles reads the viewport
/// (`vw` / `vh`): a resize re-cascades the element for it
/// ([`viewport_changed`]).
fn pseudo_reads_viewport(s: &NodeStyle) -> bool {
	pseudo_styles(s).any(|style| style.reads_viewport)
}

fn pseudo_styles(s: &NodeStyle) -> impl Iterator<Item = &ComputedStyle> {
	[
		&s.pseudo.before,
		&s.pseudo.after,
		&s.pseudo.marker,
		&s.pseudo.placeholder,
		&s.pseudo.selection,
		&s.pseudo.spelling_error,
	]
	.into_iter()
	.filter_map(|style| style.as_deref())
	.chain(s.pseudo.highlights.iter().map(|(_, style)| &**style))
}

/// Creates, updates or removes the generated child nodes of `host` to match
/// its pseudo-element styles.
fn sync_generated(doc: &mut Document, host: NodeId) {
	let style = &doc.nodes[host].style;
	let wanted = [
		(PseudoElement::Marker, style.pseudo.marker.clone()),
		(PseudoElement::Before, style.pseudo.before.clone()),
		(PseudoElement::After, style.pseudo.after.clone()),
	];
	for (kind, style) in wanted {
		let existing = find_generated(doc, host, kind);
		let Some(style) = style else {
			if let Some(id) = existing {
				doc.remove(id);
			}
			continue;
		};
		let id = match existing {
			Some(id) => {
				if !Rc::ptr_eq(&doc.nodes[id].style.base, &style) {
					doc.mark_style(id);
				}
				id
			},
			None => create_generated(doc, host, kind),
		};
		doc.nodes[id].style.cache.has_starting = doc.nodes[host]
			.style
			.cache
			.matched
			.iter()
			.any(|m| m.pseudo == Some(kind) && m.rule.starting);
		// Marker text depends on the ordinal, which the parent's walk sets
		// ([`renumber_marker`]).
		if kind != PseudoElement::Marker {
			let text = content_text(&style, &doc.nodes[host]);
			set_generated_text(doc, id, &text);
		}
	}
}

/// The matched rules styling pseudo-element `kind`.
fn rules_for(matched: &[Matched], kind: PseudoElement) -> impl Iterator<Item = &Matched> {
	matched
		.iter()
		.filter(move |m| m.pseudo == Some(kind) && !m.rule.starting)
}

/// The generated child of `host` for `kind`, if any.
fn find_generated(doc: &Document, host: NodeId, kind: PseudoElement) -> Option<NodeId> {
	doc.nodes[host]
		.children
		.iter()
		.copied()
		.find(|&c| doc.nodes[c].pseudo == Some(kind))
}

/// Creates and inserts a generated node: `::marker` first, `::before` after
/// the marker, `::after` last.
fn create_generated(doc: &mut Document, host: NodeId, kind: PseudoElement) -> NodeId {
	let id = doc.create(Tag::Span);
	doc.nodes[id].pseudo = Some(kind);
	let children = &doc.nodes[host].children;
	let before = match kind {
		PseudoElement::Marker => children.first().copied(),
		PseudoElement::Before => children
			.iter()
			.copied()
			.find(|&c| doc.nodes[c].pseudo != Some(PseudoElement::Marker)),
		_ => None,
	};
	doc.insert_before(host, id, before);
	id
}

/// Sets the single text child of a generated node (none for empty text).
///
/// May run after the walk already passed `id` (marker renumbering), so a new
/// text node is attached and styled directly instead of being marked dirty.
fn set_generated_text(doc: &mut Document, id: NodeId, text: &str) {
	let text_child = doc.nodes[id].children.first().copied();
	match (text_child, text.is_empty()) {
		(Some(child), true) => doc.remove(child),
		(Some(child), false) => doc.commit_text(child, text),
		(None, false) => {
			let child = doc.create_text(text);
			doc.nodes[child].parent = Some(id);
			doc.nodes[id].children.push(child);
			crate::extension::linked(doc, child, id);
			sync_text(doc, child);
			clear_style_flags(doc, child);
			doc.mark_layout(id);
		},
		(None, true) => {},
	}
}

/// The generated text of a `content` value (`attr()` reads the host).
fn content_text(style: &ComputedStyle, host: &Node) -> String {
	let Value::Content(items) = style.get(Property::Content) else {
		return String::new();
	};
	let mut out = String::new();
	for item in items {
		match item {
			ContentItem::Str(s) => out.push_str(s),
			ContentItem::Attr(name) => {
				if let Some(text) = host.attr(Atom::new(name)).and_then(AttrValue::text) {
					out.push_str(&text);
				}
			},
		}
	}
	out
}

/// Marker text for a list item's `list-style-type`.
fn marker_text(host: &ComputedStyle, ordinal: usize) -> String {
	match host.get(Property::ListStyleType) {
		Value::Keyword(Keyword::Disc) => "\u{2022} ".to_owned(),
		Value::Keyword(Keyword::Circle) => "\u{25e6} ".to_owned(),
		Value::Keyword(Keyword::Square) => "\u{25aa} ".to_owned(),
		Value::Keyword(Keyword::Decimal) => format!("{ordinal}. "),
		Value::Str(s) => s.as_str().to_owned(),
		_ => String::new(),
	}
}

/// Sets a list item's marker text for its `list-style-type` and ordinal
/// (1-based among the sibling list items). Called by the parent's walk after
/// the item was visited.
fn renumber_marker(doc: &mut Document, item: NodeId, ordinal: usize) {
	let Some(marker) = find_generated(doc, item, PseudoElement::Marker) else {
		return;
	};
	let text = marker_text(&doc.nodes[item].style.computed, ordinal);
	let current = doc.nodes[marker]
		.children
		.first()
		.and_then(|&c| match &doc.nodes[c].kind {
			NodeKind::Text(t) => Some(t.as_str()),
			NodeKind::Element(_) => None,
		})
		.unwrap_or("");
	if current != text {
		set_generated_text(doc, marker, &text);
	}
}

/// The face selection and coordinates shared by length resolution and shaping.
pub(super) fn font_selection<'a>(get: impl Fn(Property) -> &'a Value) -> text::TextStyle {
	let mut families = match get(Property::FontFamily) {
		Value::FontFamilies(list) => text_families(list),
		_ => Vec::new(),
	};
	if families.is_empty() {
		families.push(text::Family::SystemUi);
	}
	text::TextStyle {
		size: match get(Property::FontSize) {
			Value::Length(Length::Px(px)) => *px,
			_ => 16.0,
		},
		weight: match get(Property::FontWeight) {
			Value::Number(weight) => *weight,
			_ => 400.0,
		},
		italic: matches!(get(Property::FontStyle), Value::Keyword(Keyword::Italic)),
		width: get(Property::FontStretch).font_stretch_percent(),
		oblique: get(Property::FontStyle).oblique_angle(),
		variations: match get(Property::FontVariationSettings) {
			Value::FontVariations(list) => Some(list.clone().into_arc()),
			_ => None,
		},
		disable_optical_sizing: matches!(
			get(Property::FontOpticalSizing),
			Value::Keyword(Keyword::None)
		),
		..text::TextStyle::with_families(families)
	}
}

/// The text style for runs styled by `style`.
pub fn text_style(style: &ComputedStyle) -> text::TextStyle {
	let line_height = match style.get(Property::LineHeight) {
		Value::Number(n) => text::LineHeight::Number(*n),
		Value::Length(l) => text::LineHeight::Px(l.resolve(&style.length_context(style.font_size()))),
		_ => text::LineHeight::Normal,
	};
	text::TextStyle {
		letter_spacing: style.px_opt(Property::LetterSpacing, 0.0).unwrap_or(0.0),
		word_spacing: style.px_opt(Property::WordSpacing, 0.0).unwrap_or(0.0),
		ligatures: style.get(Property::FontVariantLigatures).ligatures(),
		tabular_nums: style.get(Property::FontVariantNumeric).tabular_nums(),
		kerning: match style.keyword(Property::FontKerning) {
			Some(Keyword::Normal) => text::Kerning::Normal,
			Some(Keyword::None) => text::Kerning::None,
			_ => text::Kerning::Auto,
		},
		small_caps: style.keyword(Property::FontVariantCaps) == Some(Keyword::SmallCaps),
		line_height,
		transform: match style.keyword(Property::TextTransform) {
			Some(Keyword::Uppercase) => text::TextTransform::Uppercase,
			Some(Keyword::Lowercase) => text::TextTransform::Lowercase,
			Some(Keyword::Capitalize) => text::TextTransform::Capitalize,
			_ => text::TextTransform::None,
		},
		hidden: match style.keyword(Property::StencilHiddenText) {
			Some(Keyword::Mark) => text::HiddenText::Mark,
			Some(Keyword::MarkAll) => text::HiddenText::MarkAll,
			_ => text::HiddenText::Normal,
		},
		nowrap: matches!(white_space(style), text::WhiteSpace::NoWrap | text::WhiteSpace::Pre),
		emoji: match style.keyword(Property::FontVariantEmoji) {
			Some(Keyword::Text) => text::EmojiVariant::Text,
			Some(Keyword::Emoji) => text::EmojiVariant::Emoji,
			Some(Keyword::Unicode) => text::EmojiVariant::Unicode,
			_ => text::EmojiVariant::Normal,
		},
		..font_selection(|property| style.get(property))
	}
}

/// The text families of `src`, a CSS `font-family` list such as a custom
/// property holds, mapped as [`text_style`] maps the computed
/// `font-family`; empty when it does not parse.
pub fn font_families(src: &str) -> Vec<text::Family> {
	match css::parse_value(Property::FontFamily, src) {
		Ok(Value::FontFamilies(list)) => text_families(&list),
		_ => Vec::new(),
	}
}

/// The text families of a `font-family` list, duplicates dropped.
fn text_families(list: &[FontFamily]) -> Vec<text::Family> {
	let mut families: Vec<text::Family> = Vec::new();
	for family in list {
		let mapped = match family {
			FontFamily::Named(name) => named_family(name),
			FontFamily::Generic(generic) => generic_family(*generic),
		};
		if !families.contains(&mapped) {
			families.push(mapped);
		}
	}
	families
}

/// The computed `-stencil-font-thicken` strength when set, else the computed
/// `-webkit-font-smoothing` (`subpixel-antialiased` is `auto` on macOS,
/// which has no LCD text).
pub fn font_smoothing(style: &ComputedStyle) -> text::FontSmoothing {
	if let Value::Integer(strength) = style.get(Property::StencilFontThicken)
		&& let Ok(strength) = u8::try_from(*strength)
	{
		return text::FontSmoothing::Thicken(strength);
	}
	match style.keyword(Property::WebkitFontSmoothing) {
		Some(Keyword::Antialiased) => text::FontSmoothing::Antialiased,
		Some(Keyword::None) => text::FontSmoothing::None,
		_ => text::FontSmoothing::Auto,
	}
}

/// The computed `-stencil-text-snap`: where painters put glyph pens.
pub fn text_snap(style: &ComputedStyle) -> text::TextSnap {
	match style.keyword(Property::StencilTextSnap) {
		Some(Keyword::Pixel) => text::TextSnap::Pixel,
		_ => text::TextSnap::None,
	}
}

/// Maps a named family, folding macOS system aliases onto the system fonts.
/// Installed families such as "SF Mono" or "Menlo" stay named: Chrome walks
/// them as ordinary families, so a glyph missing from `ui-monospace` (SF Mono,
/// e.g. U+21B5) comes from Menlo rather than the system cascade.
fn named_family(name: &str) -> text::Family {
	const SYSTEM: [&str; 7] = [
		"-apple-system",
		"blinkmacsystemfont",
		"system-ui",
		"sf pro text",
		"sf pro display",
		"sf pro",
		"sans-serif",
	];
	let is = |alias: &str| name.eq_ignore_ascii_case(alias);
	if SYSTEM.into_iter().any(is) {
		text::Family::SystemUi
	} else if is("ui-monospace") {
		text::Family::Monospace
	} else if is("cursive") {
		text::Family::Cursive
	} else {
		text::Family::Named(name.to_owned())
	}
}

/// Maps a generic family.
fn generic_family(generic: GenericFamily) -> text::Family {
	match generic {
		GenericFamily::SansSerif | GenericFamily::SystemUi | GenericFamily::UiSansSerif => {
			text::Family::SystemUi
		},
		GenericFamily::UiMonospace => text::Family::Monospace,
		// Chrome's default fixed-width family on macOS (Menlo), resolved by the
		// text crate.
		GenericFamily::Monospace => text::Family::Named("monospace".to_owned()),
		GenericFamily::Cursive => text::Family::Cursive,
		GenericFamily::Serif | GenericFamily::UiSerif => text::Family::Named("serif".to_owned()),
		GenericFamily::Fantasy => text::Family::Named("fantasy".to_owned()),
		GenericFamily::UiRounded => text::Family::Named("ui-rounded".to_owned()),
	}
}

/// `white-space`, with `text-wrap: nowrap` keeping lines whole too. A
/// textarea reads it to tell whether its lines wrap.
pub fn white_space(style: &ComputedStyle) -> text::WhiteSpace {
	match style.keyword(Property::WhiteSpace) {
		Some(Keyword::Nowrap) => text::WhiteSpace::NoWrap,
		Some(Keyword::Pre) => text::WhiteSpace::Pre,
		Some(Keyword::PreWrap | Keyword::BreakSpaces) => text::WhiteSpace::PreWrap,
		_ if style.keyword(Property::TextWrap) == Some(Keyword::Nowrap) => text::WhiteSpace::NoWrap,
		_ => text::WhiteSpace::Normal,
	}
}

/// Paragraph settings of a block container.
///
/// `overflow-wrap` with `word-break: break-word | break-all`, which break
/// inside any word as `anywhere` does. Paragraphs read it, and tables to
/// tell columns that may narrow below their longest word
/// (`-stencil-table-break`).
pub fn overflow_wrap(style: &ComputedStyle) -> text::OverflowWrap {
	if matches!(style.keyword(Property::WordBreak), Some(Keyword::BreakWord | Keyword::BreakAll)) {
		return text::OverflowWrap::Anywhere;
	}
	match style.keyword(Property::OverflowWrap) {
		Some(Keyword::Anywhere) => text::OverflowWrap::Anywhere,
		Some(Keyword::BreakWord) => text::OverflowWrap::BreakWord,
		_ => text::OverflowWrap::Normal,
	}
}

/// Whether the CSS writing mode has a vertical inline axis (including SVG
/// aliases).
const fn vertical_writing_mode(mode: Keyword) -> bool {
	matches!(mode, Keyword::VerticalRl | Keyword::VerticalLr | Keyword::Tb | Keyword::TbRl)
}

/// ASCII zero stays upright only in vertical text with `text-orientation:
/// upright`.
pub(crate) fn upright_zero<'a>(get: impl Fn(Property) -> &'a Value) -> bool {
	matches!(get(Property::WritingMode), Value::Keyword(mode) if vertical_writing_mode(*mode))
		&& matches!(get(Property::TextOrientation), Value::Keyword(Keyword::Upright))
}

/// The used paragraph writing mode, including the SVG 1.1 aliases.
pub fn text_writing_mode(style: &ComputedStyle) -> text::WritingMode {
	match style.keyword(Property::WritingMode) {
		Some(Keyword::VerticalRl | Keyword::Tb | Keyword::TbRl) => text::WritingMode::VerticalRl,
		Some(Keyword::VerticalLr) => text::WritingMode::VerticalLr,
		_ => text::WritingMode::HorizontalTb,
	}
}

/// The span's text orientation and dominant baseline.
pub fn text_span_style(style: &ComputedStyle) -> text::SpanStyle {
	use text::{DominantBaseline as B, TextOrientation as O};
	text::SpanStyle {
		orientation: match style.keyword(Property::TextOrientation) {
			Some(Keyword::Upright) => O::Upright,
			Some(Keyword::Sideways) => O::Sideways,
			_ => O::Mixed,
		},
		baseline:    match style.keyword(Property::DominantBaseline) {
			Some(Keyword::Alphabetic) => B::Alphabetic,
			Some(Keyword::Ideographic) => B::Ideographic,
			Some(Keyword::Middle) => B::Middle,
			Some(Keyword::Central) => B::Central,
			Some(Keyword::Mathematical) => B::Mathematical,
			Some(Keyword::Hanging) => B::Hanging,
			Some(Keyword::TextTop | Keyword::TextBeforeEdge) => B::TextTop,
			Some(Keyword::TextBottom | Keyword::TextAfterEdge) => B::TextBottom,
			_ => B::Auto,
		},
		raise:       0.0,
	}
}

/// Used baseline shift. Like vector text, sub/super move by half the
/// declaring font's typographic height and percentages use its font size.
pub fn text_baseline_shift(style: &ComputedStyle, fonts: &mut text::FontSystem) -> f32 {
	let sign = match style.keyword(Property::BaselineShift) {
		Some(Keyword::Sub) => -1.0,
		Some(Keyword::Super) => 1.0,
		Some(Keyword::Baseline) => return 0.0,
		_ => {
			return style
				.px_opt(Property::BaselineShift, style.font_size())
				.unwrap_or_default();
		},
	};
	let metrics = fonts.metrics(&text_style(style));
	sign * f32::midpoint(metrics.ascent, metrics.descent)
}

/// Reads the computed properties [`text::ParagraphStyle`] needs.
///
/// Covers `white-space`, `text-wrap`, `overflow-wrap`/`word-break`,
/// `text-overflow`, `-stencil-ellipsis-at`, `line-clamp`, `text-align`,
/// `tab-size` and `text-fit`. `ellipsis` mirrors `text-overflow: ellipsis`;
/// layout applies it only where it is effective (overflow clipped, no
/// wrapping). `-stencil-ellipsis-at: end | middle | path` (initial `end`,
/// not inherited) says where it cuts: after the start, between both ends,
/// or between `/` / `\` path segments keeping the leaf ([`text::EllipsisAt`]).
pub fn paragraph_style(style: &ComputedStyle) -> text::ParagraphStyle {
	let writing_mode = text_writing_mode(style);
	let span_style = text_span_style(style);
	let rtl = style.writing_axes().1 == Keyword::Rtl;
	let align = text_align(style, rtl);
	let tab_size = match style.get(Property::TabSize) {
		Value::Number(n) => *n,
		// A length tab size in multiples of an approximate space advance.
		Value::Length(l) => {
			let size = style.font_size();
			l.resolve(&style.length_context(size)) / (size * 0.25).max(1.0)
		},
		_ => 8.0,
	};
	text::ParagraphStyle {
		white_space: white_space(style),
		wrap: if style.keyword(Property::TextWrap) == Some(Keyword::Balance) {
			text::Wrap::Balance
		} else {
			text::Wrap::Normal
		},
		overflow_wrap: overflow_wrap(style),
		ellipsis: style.is(Property::TextOverflow, Keyword::Ellipsis),
		ellipsis_at: match style.keyword(Property::StencilEllipsisAt) {
			Some(Keyword::Middle) => text::EllipsisAt::Middle,
			Some(Keyword::Path) => text::EllipsisAt::Path,
			_ => text::EllipsisAt::End,
		},
		line_clamp: match style.get(Property::LineClamp) {
			Value::Integer(n) => u32::try_from(*n).ok(),
			_ => None,
		},
		align,
		tab_size,
		direction: if rtl {
			text::Direction::Rtl
		} else {
			text::Direction::Ltr
		},
		writing_mode,
		span_style,
		span_styles: Vec::new(),
		fit: text_fit(style),
		trim: text::TextBoxTrim::default(),
	}
}

/// The trim `text-box-trim` and `text-box-edge` of block container `style`
/// give its paragraph holding its first formatted line (`first`) and/or its
/// last (`last`).
///
/// `auto` edges are `text`; the ideographic ones, which need the font's
/// ideographic baselines, trim as `text`.
pub fn text_box_trim(style: &ComputedStyle, first: bool, last: bool) -> text::TextBoxTrim {
	let (start, end) = match style.keyword(Property::TextBoxTrim) {
		Some(Keyword::TrimStart) => (first, false),
		Some(Keyword::TrimEnd) => (false, last),
		Some(Keyword::TrimBoth) => (first, last),
		_ => return text::TextBoxTrim::default(),
	};
	let (over, under) = match style.get(Property::TextBoxEdge) {
		Value::Keyword(k) => (*k, Keyword::Text),
		Value::Keywords(pair) => (pair[0], pair[1]),
		_ => (Keyword::Text, Keyword::Text),
	};
	text::TextBoxTrim {
		start: start.then_some(match over {
			Keyword::Cap => text::OverEdge::Cap,
			Keyword::Ex => text::OverEdge::Ex,
			_ => text::OverEdge::Text,
		}),
		end:   end.then_some(if under == Keyword::Alphabetic {
			text::UnderEdge::Alphabetic
		} else {
			text::UnderEdge::Text
		}),
	}
}

/// The computed `text-fit` as the text layout takes it (`None` for `none`).
fn text_fit(style: &ComputedStyle) -> Option<text::Fit> {
	let Value::TextFit(fit) = style.get(Property::TextFit) else {
		return None;
	};
	let (mode, target, limit) = fit.scale()?;
	Some(text::Fit {
		mode: match mode {
			css::FitMode::Grow => text::FitMode::Grow,
			css::FitMode::Shrink => text::FitMode::Shrink,
		},
		lines: match target {
			css::FitTarget::Consistent => text::FitLines::Consistent,
			css::FitTarget::PerLine => text::FitLines::PerLine,
			css::FitTarget::PerLineAll => text::FitLines::PerLineAll,
		},
		limit,
	})
}

/// Physical `text-align` of `style` in a paragraph whose base direction is
/// right to left when `rtl`: `start` (the initial value) and `end` follow
/// the direction.
pub fn text_align(style: &ComputedStyle, rtl: bool) -> text::Align {
	match style.keyword(Property::TextAlign) {
		Some(Keyword::Center) => text::Align::Center,
		Some(Keyword::Right) => text::Align::Right,
		Some(Keyword::Left) => text::Align::Left,
		Some(Keyword::End) if rtl => text::Align::Left,
		Some(Keyword::End) => text::Align::Right,
		_ if rtl => text::Align::Right,
		_ => text::Align::Left,
	}
}

/// Base direction of node `node`'s text: the `dir` attribute (`ltr`, `rtl`,
/// `auto`) of it or its nearest ancestor element with one (HTML
/// directionality), left to right without.
pub fn direction(doc: &Document, node: NodeId) -> text::Direction {
	let name = Atom::new("dir");
	let mut at = Some(node);
	while let Some(id) = at {
		let n = &doc.nodes[id];
		if let Some(direction) = direction_attr(n.attr(name)) {
			return direction;
		}
		at = n.parent;
	}
	text::Direction::Ltr
}

/// The base direction named by an HTML `dir` attribute.
pub(crate) fn direction_attr(value: Option<&AttrValue>) -> Option<text::Direction> {
	let value = value?.text()?;
	if value.eq_ignore_ascii_case("rtl") {
		Some(text::Direction::Rtl)
	} else if value.eq_ignore_ascii_case("auto") {
		Some(text::Direction::Auto)
	} else if value.eq_ignore_ascii_case("ltr") {
		Some(text::Direction::Ltr)
	} else {
		None
	}
}

/// `para` laid out in direction `direction` (from [`direction`]) with
/// `style`'s `text-align` mapped by the direction `text` resolves to; a
/// left-to-right `direction` leaves it as [`paragraph_style`] made it.
pub fn set_direction(
	para: &mut text::ParagraphStyle,
	style: &ComputedStyle,
	direction: text::Direction,
	text: &str,
) {
	if direction != text::Direction::Ltr
		&& !(para.writing_mode.is_vertical()
			&& para.span_style.orientation == text::TextOrientation::Upright)
	{
		para.direction = direction;
		para.align = text_align(style, direction.resolves_rtl(text));
	}
}

/// An accessibility preference changed: re-evaluate `@media`.
pub(crate) fn environment_changed(doc: &mut Document) {
	doc.styles.invalidate_all();
	let root = doc.root();
	doc.mark_style(root);
}

/// The viewport resized from `old`: elements a rule whose `@media` condition
/// flipped matches re-match, elements whose values read the viewport
/// ([`ComputedStyle::reads_viewport`]) re-cascade, and those whose animation
/// overlay alone read it re-apply it. A window resize restyles those
/// elements (and whatever their changes reach) instead of the document.
pub(crate) fn viewport_changed(doc: &mut Document, old: gfx::Size) {
	let now = doc.media_env();
	let before = css::MediaEnv { width: old.w, height: old.h, ..now };
	for node in sheet::media_changes(doc, &before, &now) {
		// The applicable rules changed, not the features that `:has()` sees.
		doc.mark_own_style(node);
	}
	// `::selection` styles are shared across hosts, keyed by their rules and
	// the host's vars: a flip that changes either misses the cache, so only
	// entries whose values read the viewport can go stale. Their hosts
	// re-cascade below and refill them.
	doc.styles
		.selection_cache
		.retain(|_, (_, style)| !style.reads_viewport);
	let mut readers = std::mem::take(&mut doc.styles.viewport_readers);
	readers.retain(|&node| {
		let Some(n) = doc.nodes.get(node) else {
			return false;
		};
		let s = &n.style;
		let recascade = s.base.reads_viewport || pseudo_reads_viewport(s);
		let animated = s.computed.reads_viewport;
		if !n.dirty.contains(Dirty::STYLE) {
			if recascade {
				doc.mark_cascade(node);
			} else if animated {
				doc.mark_animated(node);
			}
		}
		recascade || animated
	});
	doc.styles.viewport_readers = readers;
}

/// Incremental restyles: what a change re-matches, and that what the walk
/// keeps between restyles (child places, list flags, `:has()` argument
/// groups, resolved declarations) follows every change it depends on.
#[cfg(test)]
#[allow(clippy::float_cmp, reason = "tests compare exact px values")]
mod incremental {
	use std::{ops::Range, rc::Rc, sync::Arc};

	use super::{ComputedStyle, restyle};
	use crate::{
		Document, ElementState, FlushTimes, NodeId, NodeKind, SpellChecker, Tag,
		css::{Property, PseudoElement},
	};

	/// A spelling service that finds nothing.
	struct NoMisspellings;

	impl SpellChecker for NoMisspellings {
		fn check(&self, _: &str) -> Vec<Range<usize>> {
			Vec::new()
		}

		fn guesses(&self, _: &str, _: Range<usize>) -> Vec<String> {
			Vec::new()
		}

		fn learn(&self, _: &str) {}

		fn ignore(&self, _: &str) {}
	}

	/// A document with one author sheet (asserting it parses cleanly).
	fn doc_with(css: &str) -> Document {
		let mut doc = Document::new();
		let errors = doc.add_sheet("test.css", css);
		assert!(errors.is_empty(), "{errors:?}");
		doc
	}

	/// Appends an element with classes to `parent`.
	fn el(doc: &mut Document, parent: NodeId, tag: Tag, classes: &str) -> NodeId {
		let node = doc.create(tag);
		for class in classes.split_whitespace() {
			doc.add_class(node, class);
		}
		doc.append(parent, node);
		node
	}

	/// `count` rows appended to a new list in the body.
	fn list_of(doc: &mut Document, count: usize) -> (NodeId, Vec<NodeId>) {
		let body = doc.body();
		let list = el(doc, body, Tag::Div, "");
		let rows = (0..count).map(|_| el(doc, list, Tag::Div, "row")).collect();
		(list, rows)
	}

	/// The node's computed style after a restyle.
	fn computed(doc: &mut Document, node: NodeId) -> Rc<ComputedStyle> {
		restyle(doc);
		Rc::clone(&doc.node(node).style.computed)
	}

	/// A length of the node's computed style in px, after a restyle.
	fn px(doc: &mut Document, node: NodeId, p: Property) -> f32 {
		computed(doc, node).px(p, 0.0)
	}

	#[test]
	fn root_line_height_rlh_uses_the_initial_line_box() {
		let mut doc = Document::new();
		let root = doc.root();
		let initial = ComputedStyle::initial();
		let face = super::font_selection(|p| initial.get(p));
		let metrics = doc.fonts.length_metrics(&face);
		let basis = face.size * metrics.line_height.unwrap_or(1.2);
		doc.set_style(root, "font-size:32px;line-height:calc(1rlh + 1rem)");
		let height = px(&mut doc, root, Property::LineHeight);
		assert!((height - (basis + 32.0)).abs() < 0.001);
	}

	#[test]
	fn upright_vertical_ch_uses_one_em_without_vertical_metrics() {
		let mut doc = Document::new();
		doc.fonts
			.add_face(
				"Cell Text",
				std::path::Path::new("../text/tests/fixtures/IoskeleyMonoTerm-Regular.ttf"),
				(400.0, 400.0),
				false,
			)
			.expect("the fixture face");
		let body = doc.body();
		let child = el(&mut doc, body, Tag::Div, "");
		doc.set_style(
			body,
			"writing-mode:vertical-rl;font:20px 'Cell Text';text-orientation:upright",
		);
		doc.set_style(child, "width:2ch");
		assert_eq!(px(&mut doc, child, Property::Width), 40.0);
		let upright_cell = doc.terminal_cell_advance(child, 20.0).unwrap();
		doc.set_style(body, "writing-mode:vertical-rl;font:20px 'Cell Text';text-orientation:mixed");
		let horizontal_ch = doc.font_metrics(child).unwrap().ch;
		assert!(horizontal_ch < 20.0);
		assert_eq!(px(&mut doc, child, Property::Width), 2.0 * horizontal_ch);
		assert_eq!(doc.terminal_cell_advance(child, 20.0), Some(upright_cell));
	}

	#[test]
	fn relative_lengths_use_the_root_viewport_and_the_parent_during_font_cycles() {
		let mut doc = Document::new();
		let root = doc.root();
		let body = doc.body();
		let child = el(&mut doc, body, Tag::Div, "");
		doc.set_viewport(640.0, 320.0, 1.0);
		doc.set_style(root, "font-size:1.25rem;line-height:2rem;writing-mode:vertical-rl");
		doc.set_style(body, "font-size:1lh;line-height:1.5;writing-mode:horizontal-tb");
		doc.set_style(
			child,
			"font-size:.5lh;line-height:calc(.5lh + .5em);width:calc(1rem + 1rlh + 5vi + \
			 10vmin);height:calc(1lh + 5vb + 10vmax)",
		);
		assert_eq!(px(&mut doc, child, Property::FontSize), 30.0);
		assert_eq!(px(&mut doc, child, Property::LineHeight), 45.0);
		assert_eq!(px(&mut doc, child, Property::Width), 108.0);
		assert_eq!(px(&mut doc, child, Property::Height), 141.0);

		doc.set_style(root, "font-size:30px;line-height:1rem;writing-mode:vertical-rl");
		doc.set_viewport(900.0, 100.0, 1.0);
		assert_eq!(px(&mut doc, child, Property::FontSize), 22.5);
		assert_eq!(px(&mut doc, child, Property::Width), 75.0);
		assert_eq!(px(&mut doc, child, Property::Height), 168.75);
	}

	/// The red channel of a color of the node's computed style, after a
	/// restyle.
	fn red(doc: &mut Document, node: NodeId, p: Property) -> u8 {
		computed(doc, node).color(p).to_rgba8().rgb().0[0]
	}

	/// Restyles and starts counting restyled elements.
	fn settle(doc: &mut Document) {
		restyle(doc);
		doc.flush_times = FlushTimes::default();
	}

	/// Restyles; how many elements matched or cascaded since [`settle`].
	fn restyled(doc: &mut Document) -> u64 {
		restyle(doc);
		doc.flush_times.restyled
	}

	/// The text of `item`'s list marker.
	fn marker(doc: &Document, item: NodeId) -> Option<String> {
		let marker = doc
			.children(item)
			.iter()
			.copied()
			.find(|&c| doc.node(c).pseudo == Some(PseudoElement::Marker))?;
		let &text = doc.children(marker).first()?;
		match &doc.node(text).kind {
			NodeKind::Text(text) => Some(text.clone()),
			NodeKind::Element(_) => None,
		}
	}

	/// An appended child restyles itself and the child that stops being the
	/// last one, however many came before; the others keep their style.
	#[test]
	fn an_appended_child_leaves_the_earlier_ones_alone() {
		let mut doc = doc_with(
			".row{margin-left:1px} .row:nth-child(even){margin-left:2px} .row+.row{margin-top:3px} \
			 .row:last-child{padding-left:4px}",
		);
		let (list, rows) = list_of(&mut doc, 30);
		let kept = computed(&mut doc, rows[5]);
		assert_eq!(px(&mut doc, rows[29], Property::PaddingLeft), 4.0);
		settle(&mut doc);
		let new = el(&mut doc, list, Tag::Div, "row");
		assert_eq!(restyled(&mut doc), 2, "the new row and the one that was last");
		assert!(Rc::ptr_eq(&kept, &doc.node(rows[5]).style.computed), "an earlier row is kept");
		assert_eq!(px(&mut doc, rows[29], Property::PaddingLeft), 0.0, "no longer the last");
		assert_eq!(px(&mut doc, rows[29], Property::MarginLeft), 2.0);
		assert_eq!(px(&mut doc, new, Property::PaddingLeft), 4.0);
		assert_eq!(px(&mut doc, new, Property::MarginLeft), 1.0, "the 31st: odd");
		assert_eq!(px(&mut doc, new, Property::MarginTop), 3.0, "after a row");
	}

	/// An insertion re-matches the children after it where a selector counts
	/// from the start, none before it; so does a removal.
	#[test]
	fn an_insertion_re_matches_the_children_after_it() {
		let mut doc = doc_with(".row:nth-child(even){margin-left:2px}");
		let (list, rows) = list_of(&mut doc, 10);
		let kept = computed(&mut doc, rows[5]);
		assert_eq!(px(&mut doc, rows[6], Property::MarginLeft), 0.0, "the 7th");
		settle(&mut doc);
		let new = doc.create(Tag::Div);
		doc.add_class(new, "row");
		doc.insert_before(list, new, Some(rows[6]));
		assert_eq!(restyled(&mut doc), 5, "the new row and the four after it");
		assert!(Rc::ptr_eq(&kept, &doc.node(rows[5]).style.computed));
		assert_eq!(px(&mut doc, rows[6], Property::MarginLeft), 2.0, "now the 8th");
		assert_eq!(px(&mut doc, rows[7], Property::MarginLeft), 0.0);
		settle(&mut doc);
		doc.remove(new);
		assert_eq!(restyled(&mut doc), 4, "the four after it, not the parent");
		assert_eq!(px(&mut doc, rows[6], Property::MarginLeft), 0.0, "the 7th again");
	}

	/// A selector counting from the end reaches the children before a change.
	#[test]
	fn counting_from_the_end_reaches_the_children_before_a_change() {
		let mut doc = doc_with(".row:nth-last-child(2){padding-left:3px}");
		let (list, rows) = list_of(&mut doc, 6);
		assert_eq!(px(&mut doc, rows[4], Property::PaddingLeft), 3.0);
		let new = el(&mut doc, list, Tag::Div, "row");
		assert_eq!(px(&mut doc, rows[5], Property::PaddingLeft), 3.0, "now the second to last");
		assert_eq!(px(&mut doc, rows[4], Property::PaddingLeft), 0.0);
		doc.remove(new);
		assert_eq!(px(&mut doc, rows[4], Property::PaddingLeft), 3.0, "the second to last again");
		assert_eq!(px(&mut doc, rows[5], Property::PaddingLeft), 0.0);
	}

	/// A change near the end of a list hashes the places from it on, going
	/// on from the place before it: the next row still sees its previous
	/// sibling change. A change further up hashes them all.
	#[test]
	fn a_change_near_the_end_reaches_the_next_sibling() {
		let mut doc = doc_with(".on+.row{margin-left:5px}");
		let (list, rows) = list_of(&mut doc, 6);
		restyle(&mut doc);
		doc.add_class(rows[5], "on");
		restyle(&mut doc);
		let last = el(&mut doc, list, Tag::Div, "row");
		assert_eq!(px(&mut doc, last, Property::MarginLeft), 5.0, "after the `.on` row");
		doc.remove_class(rows[5], "on");
		assert_eq!(px(&mut doc, last, Property::MarginLeft), 0.0, "the `.on` went");
		settle(&mut doc);
		doc.add_class(rows[1], "on");
		assert_eq!(restyled(&mut doc), 2, "the row and the one after it");
		assert_eq!(px(&mut doc, rows[2], Property::MarginLeft), 5.0);
	}

	/// Only the children that become or stop being an end re-match
	/// `:first-child`, `:last-child` and `:only-child`.
	#[test]
	fn ends_follow_insertions_and_removals() {
		let mut doc = doc_with(
			".row:first-child{margin-left:1px} .row:last-child{margin-right:1px} \
			 .row:only-child{padding-left:2px}",
		);
		let (list, rows) = list_of(&mut doc, 5);
		let first = computed(&mut doc, rows[0]);
		settle(&mut doc);
		let last = el(&mut doc, list, Tag::Div, "row");
		assert_eq!(restyled(&mut doc), 2, "the new row and the one that was last");
		assert!(Rc::ptr_eq(&first, &doc.node(rows[0]).style.computed), "still the first");
		assert_eq!(px(&mut doc, rows[4], Property::MarginRight), 0.0);
		assert_eq!(px(&mut doc, last, Property::MarginRight), 1.0);
		settle(&mut doc);
		let front = doc.create(Tag::Div);
		doc.add_class(front, "row");
		doc.insert_before(list, front, Some(rows[0]));
		assert_eq!(restyled(&mut doc), 2, "the new row and the one that was first");
		assert_eq!(px(&mut doc, rows[0], Property::MarginLeft), 0.0);
		assert_eq!(px(&mut doc, front, Property::MarginLeft), 1.0);
		doc.remove(front);
		assert_eq!(px(&mut doc, rows[0], Property::MarginLeft), 1.0, "the first again");
		for &row in &rows[1..] {
			doc.remove(row);
		}
		doc.remove(last);
		assert_eq!(px(&mut doc, rows[0], Property::PaddingLeft), 2.0, "the only child");
		let second = el(&mut doc, list, Tag::Div, "row");
		assert_eq!(px(&mut doc, rows[0], Property::PaddingLeft), 0.0);
		assert_eq!(px(&mut doc, second, Property::MarginRight), 1.0);
	}

	/// A `:has()` an ancestor anchors is left alone by a change its argument
	/// cannot match and follows the ones it can: a class, an attribute
	/// value, an element inside what comes or goes.
	#[test]
	fn has_heeds_only_what_its_argument_can_match() {
		let mut doc = doc_with(
			".dock:has(.work) .seg{margin-left:1px} .dock:has([data-role='w']) .seg{margin-top:1px} \
			 .row{padding-left:1px}",
		);
		let body = doc.body();
		let dock = el(&mut doc, body, Tag::Div, "dock");
		let log = el(&mut doc, dock, Tag::Div, "log");
		let bar = el(&mut doc, dock, Tag::Div, "bar");
		let seg = el(&mut doc, bar, Tag::Div, "seg");
		for _ in 0..20 {
			el(&mut doc, log, Tag::Div, "row");
		}
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0);
		settle(&mut doc);
		let row = el(&mut doc, log, Tag::Div, "row");
		assert_eq!(restyled(&mut doc), 1, "a row no argument can match: the row alone");
		doc.add_class(row, "work");
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0);
		doc.remove_class(row, "work");
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0);
		doc.set_attr(row, "data-role", "w");
		assert_eq!(px(&mut doc, seg, Property::MarginTop), 1.0);
		doc.set_attr(row, "data-role", "x");
		assert_eq!(px(&mut doc, seg, Property::MarginTop), 0.0, "another value");
		// Inside an element the argument does not match.
		let wrap = doc.create(Tag::Div);
		el(&mut doc, wrap, Tag::Div, "work");
		doc.append(log, wrap);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0, "came with its parent");
		doc.remove(wrap);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0, "went with it");
		// Among more elements than a change looks at.
		let wide = doc.create(Tag::Div);
		el(&mut doc, wide, Tag::Div, "work");
		for _ in 0..80 {
			el(&mut doc, wide, Tag::Div, "");
		}
		doc.append(log, wide);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0);
		doc.remove(wide);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0);
	}

	/// An argument a later sheet adds is heeded for an element last marked
	/// before it was there.
	#[test]
	fn has_arguments_of_a_later_sheet_are_heeded() {
		let mut doc = doc_with(".dock:has(.work) .seg{margin-left:1px}");
		let body = doc.body();
		let dock = el(&mut doc, body, Tag::Div, "dock");
		let log = el(&mut doc, dock, Tag::Div, "log");
		let seg = el(&mut doc, dock, Tag::Div, "seg");
		let late = el(&mut doc, log, Tag::Div, "late");
		restyle(&mut doc);
		let errors = doc.add_sheet("late.css", ".dock:has(.late) .seg{margin-top:2px}");
		assert!(errors.is_empty(), "{errors:?}");
		assert_eq!(px(&mut doc, seg, Property::MarginTop), 2.0);
		doc.remove_class(late, "late");
		assert_eq!(px(&mut doc, seg, Property::MarginTop), 0.0);
	}

	/// Markers are numbered across the items a walk does not restyle, and a
	/// list that had no item notices its first.
	#[test]
	#[expect(
		clippy::literal_string_with_formatting_args,
		reason = "CSS braces, not format arguments"
	)]
	fn list_markers_follow_items_that_come_and_go() {
		let mut doc = doc_with(".plain{display:block}");
		let body = doc.body();
		let list = el(&mut doc, body, Tag::Ol, "");
		let a = el(&mut doc, list, Tag::Li, "plain");
		let b = el(&mut doc, list, Tag::Li, "plain");
		let c = el(&mut doc, list, Tag::Li, "plain");
		restyle(&mut doc);
		assert_eq!(marker(&doc, b), None);
		doc.remove_class(b, "plain");
		restyle(&mut doc);
		assert_eq!(marker(&doc, b).as_deref(), Some("1. "), "the first item of the list");
		doc.remove_class(a, "plain");
		restyle(&mut doc);
		assert_eq!(marker(&doc, a).as_deref(), Some("1. "));
		assert_eq!(marker(&doc, b).as_deref(), Some("2. "), "renumbered without a restyle");
		doc.add_class(a, "plain");
		doc.add_class(b, "plain");
		restyle(&mut doc);
		doc.remove_class(c, "plain");
		restyle(&mut doc);
		assert_eq!(marker(&doc, c).as_deref(), Some("1. "), "the first item again");
	}

	/// A re-match that finds what it found before keeps the style, inline
	/// declarations included; each input of the cascade that changes
	/// replaces it.
	#[test]
	fn a_kept_style_follows_every_input() {
		let mut doc = doc_with(
			".p{color:rgb(1,0,0)} .p.warm{color:rgb(2,0,0)} .c{margin-left:1px} \
			 .c.on{margin-left:2px} .c:hover{margin-left:3px} .c+.c{margin-top:4px} \
			 .c:nth-child(3){padding-left:5px}",
		);
		let body = doc.body();
		let p = el(&mut doc, body, Tag::Div, "p");
		let c1 = el(&mut doc, p, Tag::Div, "c");
		let c2 = el(&mut doc, p, Tag::Div, "c");
		doc.style(c1).set(Property::Top, 4.0);
		let kept = [computed(&mut doc, c1), computed(&mut doc, c2)];
		// The same inputs.
		doc.mark_style(c1);
		doc.mark_style(c2);
		restyle(&mut doc);
		assert!(Rc::ptr_eq(&kept[0], &doc.node(c1).style.computed), "inline style and all");
		assert!(Rc::ptr_eq(&kept[1], &doc.node(c2).style.computed));
		// The parent's inherited values.
		doc.add_class(p, "warm");
		assert_eq!(red(&mut doc, c1, Property::Color), 2);
		assert_eq!(red(&mut doc, c2, Property::Color), 2);
		assert!(!Rc::ptr_eq(&kept[1], &doc.node(c2).style.computed));
		assert_eq!(px(&mut doc, c1, Property::Top), 4.0);
		// Its classes and state.
		doc.add_class(c2, "on");
		assert_eq!(px(&mut doc, c2, Property::MarginLeft), 2.0);
		doc.node_mut(c2)
			.element_state
			.set(ElementState::HOVER, true);
		doc.mark_style(c2);
		assert_eq!(px(&mut doc, c2, Property::MarginLeft), 3.0);
		// Its inline declarations, re-matched at once.
		doc.style(c1).set(Property::Top, 9.0);
		doc.mark_style(c1);
		assert_eq!(px(&mut doc, c1, Property::Top), 9.0);
		doc.style(c1).clear(Property::Top);
		doc.mark_style(c1);
		assert_eq!(computed(&mut doc, c1).px_opt(Property::Top, 0.0), None);
		doc.style(c1).set(Property::Top, 4.0);
		assert_eq!(px(&mut doc, c1, Property::Top), 4.0);
		// Its siblings.
		assert_eq!(px(&mut doc, c1, Property::MarginTop), 0.0);
		let c3 = el(&mut doc, p, Tag::Div, "c");
		assert_eq!(px(&mut doc, c3, Property::PaddingLeft), 5.0);
		let front = doc.create(Tag::Div);
		doc.add_class(front, "c");
		doc.insert_before(p, front, Some(c1));
		assert_eq!(px(&mut doc, c1, Property::MarginTop), 4.0, "after an element now");
		assert_eq!(px(&mut doc, c1, Property::Top), 4.0);
		assert_eq!(px(&mut doc, c2, Property::PaddingLeft), 5.0, "the third now");
		assert_eq!(px(&mut doc, c3, Property::PaddingLeft), 0.0);
	}

	/// A declaration resolved once per custom properties and scheme follows
	/// the scheme, the properties and its own text.
	#[test]
	fn resolved_declarations_follow_scheme_properties_and_text() {
		let mut doc = doc_with(
			".p{--bg:light-dark(#0a0000,#140000);--k1:#280000;--k2:#320000} \
			 .p.dark{color-scheme:dark} .p.alt{--bg:#1e0000} .c{background-color:var(--bg)}",
		);
		let body = doc.body();
		let p = el(&mut doc, body, Tag::Div, "p");
		let c = el(&mut doc, p, Tag::Div, "c");
		let twin = el(&mut doc, p, Tag::Div, "c");
		let bg = |doc: &mut Document, node: NodeId| red(doc, node, Property::BackgroundColor);
		assert_eq!([bg(&mut doc, c), bg(&mut doc, twin)], [10, 10]);
		for _ in 0..2 {
			doc.add_class(p, "dark");
			assert_eq!([bg(&mut doc, c), bg(&mut doc, twin)], [20, 20]);
			doc.remove_class(p, "dark");
			assert_eq!([bg(&mut doc, c), bg(&mut doc, twin)], [10, 10]);
		}
		doc.add_class(p, "alt");
		assert_eq!(bg(&mut doc, c), 30);
		doc.remove_class(p, "alt");
		assert_eq!(bg(&mut doc, c), 10);
		doc.style(c).text(Property::BackgroundColor, "var(--k1)");
		assert_eq!(bg(&mut doc, c), 40);
		doc.style(c).text(Property::BackgroundColor, "var(--k2)");
		assert_eq!(bg(&mut doc, c), 50, "other text of the same length");
		assert_eq!(bg(&mut doc, twin), 10, "the rule's declaration is another");
	}

	/// The children of rows that differ in their own boxes take one style;
	/// not under a row with another value to inherit, nor a child that
	/// takes a reset value from its row.
	#[test]
	fn cousins_share_what_their_parents_agree_on() {
		let mut doc = doc_with(".c{margin-left:1px} .k{top:inherit} .warm{color:rgb(2,0,0)}");
		let body = doc.body();
		let rows: Vec<NodeId> = (0..3).map(|_| el(&mut doc, body, Tag::Div, "")).collect();
		for (&row, top) in rows.iter().zip([4.0_f32, 9.0, 14.0]) {
			doc.style(row).set(Property::Top, top);
		}
		doc.add_class(rows[2], "warm");
		let plain: Vec<NodeId> = rows
			.iter()
			.map(|&row| el(&mut doc, row, Tag::Div, "c"))
			.collect();
		let keyed: Vec<NodeId> = rows
			.iter()
			.map(|&row| el(&mut doc, row, Tag::Div, "k"))
			.collect();
		restyle(&mut doc);
		let base = |doc: &Document, node: NodeId| Rc::clone(&doc.node(node).style.base);
		assert!(Rc::ptr_eq(&base(&doc, plain[0]), &base(&doc, plain[1])), "rows apart in `top`");
		assert!(!Rc::ptr_eq(&base(&doc, plain[0]), &base(&doc, plain[2])), "another color");
		assert_eq!(red(&mut doc, plain[2], Property::Color), 2);
		assert_eq!(px(&mut doc, plain[1], Property::MarginLeft), 1.0);
		assert_eq!(px(&mut doc, keyed[0], Property::Top), 4.0);
		assert_eq!(px(&mut doc, keyed[1], Property::Top), 9.0, "its own row's");
		assert_eq!(px(&mut doc, keyed[2], Property::Top), 14.0);
	}

	/// A marked child is entered wherever it stands by the time of the
	/// walk: after children before it left, with others marked far from the
	/// end, below a late child, and for an inline write.
	#[test]
	fn marked_children_are_entered_after_the_list_shifts() {
		let mut doc = doc_with(".on{margin-left:1px}");
		let (list, rows) = list_of(&mut doc, 10);
		restyle(&mut doc);
		doc.add_class(rows[9], "on");
		doc.remove(rows[0]);
		assert_eq!(px(&mut doc, rows[9], Property::MarginLeft), 1.0, "moved down after its mark");
		doc.add_class(rows[2], "on");
		doc.add_class(rows[8], "on");
		assert_eq!(px(&mut doc, rows[2], Property::MarginLeft), 1.0, "far from the end");
		assert_eq!(px(&mut doc, rows[8], Property::MarginLeft), 1.0);
		let deep = el(&mut doc, rows[9], Tag::Div, "");
		restyle(&mut doc);
		doc.add_class(deep, "on");
		let front = doc.create(Tag::Div);
		doc.insert_before(list, front, Some(rows[1]));
		assert_eq!(px(&mut doc, deep, Property::MarginLeft), 1.0, "below a late child");
		assert!(doc.node(front).style.styled, "the inserted one too");
		doc.style(rows[7]).set(Property::Top, 3.0);
		doc.remove(rows[1]);
		doc.remove(rows[3]);
		assert_eq!(px(&mut doc, rows[7], Property::Top), 3.0, "an inline write, moved down twice");
	}

	/// A flagged `:has()` anchor re-matches its descendants only when the
	/// compound holding the `:has()` matches it differently; a result taken
	/// before the anchor's own features changed says nothing.
	#[test]
	fn has_re_matches_below_only_when_it_flips() {
		let mut doc = doc_with(".dock.open:has(.work) .seg{margin-left:1px} .row{padding-left:1px}");
		let body = doc.body();
		let dock = el(&mut doc, body, Tag::Div, "dock open");
		let log = el(&mut doc, dock, Tag::Div, "log");
		let seg = el(&mut doc, dock, Tag::Div, "seg");
		let first = el(&mut doc, log, Tag::Div, "row work");
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0);
		let second = el(&mut doc, log, Tag::Div, "row work");
		settle(&mut doc);
		let third = el(&mut doc, log, Tag::Div, "row work");
		assert_eq!(restyled(&mut doc), 2, "the new row and the anchor: the `:has()` still matches");
		doc.remove(first);
		doc.remove(second);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0, "one is left");
		doc.remove(third);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0, "the last one went");
		// Tested while the anchor's own attribute keeps the compound from
		// matching, which then matches by that attribute alone.
		let mut doc = doc_with(".dock[data-m='on']:has(.work) .seg{margin-left:1px}");
		let body = doc.body();
		let dock = el(&mut doc, body, Tag::Div, "dock");
		doc.set_attr(dock, "data-m", "off");
		let log = el(&mut doc, dock, Tag::Div, "log");
		let seg = el(&mut doc, dock, Tag::Div, "seg");
		restyle(&mut doc);
		let first = el(&mut doc, log, Tag::Div, "work");
		restyle(&mut doc);
		let second = el(&mut doc, log, Tag::Div, "work");
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0);
		doc.set_attr(dock, "data-m", "on");
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0);
		doc.remove(first);
		doc.remove(second);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0, "not what it was under `off`");
	}

	/// A feature change on an element is not taken for what stands below
	/// it; leaving and coming back with it are.
	#[test]
	fn has_tells_a_feature_change_from_coming_and_going() {
		let mut doc = doc_with(".dock:has(.work) .seg{margin-left:1px} .wrap.sel{padding-left:1px}");
		let body = doc.body();
		let dock = el(&mut doc, body, Tag::Div, "dock");
		let log = el(&mut doc, dock, Tag::Div, "log");
		let seg = el(&mut doc, dock, Tag::Div, "seg");
		let wrap = el(&mut doc, log, Tag::Div, "wrap");
		el(&mut doc, wrap, Tag::Div, "work");
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0);
		settle(&mut doc);
		doc.add_class(wrap, "sel");
		assert_eq!(restyled(&mut doc), 1, "the wrapper alone: nothing below it moved");
		doc.detach(wrap);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 0.0, "left with what is below it");
		doc.append(log, wrap);
		assert_eq!(px(&mut doc, seg, Property::MarginLeft), 1.0, "came back with it");
	}

	/// A field being mounted or re-enabled doesn't recheck other fields.
	#[test]
	fn spelling_attributes_recheck_only_for_checked_fields() {
		let mut doc = doc_with("");
		doc.set_spell_checker(Some(Arc::new(NoMisspellings)));
		let body = doc.body();
		let checked = el(&mut doc, body, Tag::Input, "");
		restyle(&mut doc);
		doc.focus(checked);
		let queued = |doc: &mut Document| -> Vec<NodeId> {
			doc.take_spell_requests()
				.into_iter()
				.map(|request| request.field)
				.collect()
		};
		assert_eq!(queued(&mut doc), [checked], "checked from its first focus");
		let quiet = doc.create(Tag::Input);
		doc.set_attr(quiet, "spellcheck", "false");
		doc.append(body, quiet);
		let wrap = doc.create(Tag::Div);
		doc.set_attr(wrap, "spellcheck", "true");
		doc.append(body, wrap);
		assert!(queued(&mut doc).is_empty(), "no field they reach is checked");
		doc.set_attr(checked, "spellcheck", "false");
		assert!(!doc.spellchecks(checked));
		assert!(queued(&mut doc).is_empty());
		doc.set_attr(checked, "spellcheck", "true");
		assert_eq!(queued(&mut doc), [checked], "checked again");
		doc.remove_attr(quiet, "spellcheck");
		assert!(queued(&mut doc).is_empty(), "never focused");
		doc.focus(quiet);
		assert_eq!(queued(&mut doc), [quiet]);
		doc.set_attr(checked, "type", "password");
		doc.remove_attr(checked, "type");
		assert_eq!(queued(&mut doc), [checked], "only the field changing type");
	}

	#[test]
	fn inherited_spellcheck_reaches_checked_and_focused_fields_up_to_overrides() {
		let mut doc = doc_with("");
		doc.set_spell_checker(Some(Arc::new(NoMisspellings)));
		let body = doc.body();
		let wrap = el(&mut doc, body, Tag::Div, "");
		let inherited = el(&mut doc, wrap, Tag::Textarea, "");
		doc.set_attr(inherited, "spellcheck", "invalid");
		let override_root = el(&mut doc, wrap, Tag::Div, "");
		doc.set_attr(override_root, "spellcheck", "true");
		let independent = el(&mut doc, override_root, Tag::Input, "");
		let focused = el(&mut doc, wrap, Tag::Input, "");
		restyle(&mut doc);
		doc.focus(inherited);
		doc.focus(independent);
		doc.check_spelling_now();
		doc.set_attr(wrap, "spellcheck", "false");
		doc.focus(focused);
		assert!(doc.take_spell_requests().is_empty());
		doc.remove_attr(wrap, "spellcheck");
		let queued = doc.take_spell_requests();
		assert_eq!(queued.len(), 2);
		assert!(queued.iter().any(|r| r.field == inherited));
		assert!(queued.iter().any(|r| r.field == focused));
	}

	/// Presentational hints re-run the cascade when their attribute changes
	/// under the same rules.
	#[test]
	fn presentational_hints_follow_their_attribute() {
		let mut doc = doc_with("[opacity]{margin-left:1px}");
		let body = doc.body();
		let svg = el(&mut doc, body, Tag::Svg, "");
		doc.set_attr(svg, "opacity", "0.5");
		assert_eq!(computed(&mut doc, svg).number(Property::Opacity), Some(0.5));
		doc.set_attr(svg, "opacity", "0.25");
		assert_eq!(computed(&mut doc, svg).number(Property::Opacity), Some(0.25));
	}
}
