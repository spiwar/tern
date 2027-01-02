//! The cascade proper: declared values from matched rules and inline style,
//! custom properties, `var()` resolution, inheritance and computed values.

use std::{
	borrow::Cow,
	cell::{Cell, OnceCell, RefCell},
	rc::{Rc, Weak},
};

use smallvec::SmallVec;
use stencil_hash::HashMap;

use super::{
	ComputedStyle, InlineStyle, Longhands, Vars, font_selection, for_each_longhand,
	groups::{Values, ValuesDraft},
	has_longhand, initial_style,
	resolve::{Expanded, Inputs, resolve_picking_tracking},
	sheet::{Matched, SheetOrigin, confinement_allows},
	vars::Flat as VarsBase,
};
use crate::{
	css::{
		self, BgSize, Calc, ClipShape, CssWide, DeclValue, Declaration, FilterFn, FontLengthMetrics,
		Image, Keyword, Length, LengthContext, Property, PseudoElement, RadialSize, Scheme, Shadow,
		ShapeRadius, TrackSize, Value,
	},
	font_metrics::{self, LengthSource},
	gfx,
};

/// Number of built-in longhands.
const LONGHANDS: usize = Property::BUILTIN_LONGHANDS.len();
/// Words of a per-longhand bitset (built-in and registered longhands).
pub(super) const WORDS: usize = Property::LONGHAND_CAPACITY / 64;

/// Everything one cascade run reads.
pub(super) struct CascadeInput<'a> {
	/// Rules that matched the element, in ascending cascade priority.
	pub matched:     &'a [Matched],
	/// Include @starting-style rules for a first presentation.
	pub starting:    bool,
	/// Which rules apply: the element's (`None`) or a pseudo-element's.
	pub pseudo:      Option<PseudoElement>,
	/// Inline style (elements only).
	pub inline:      Option<&'a InlineStyle>,
	/// Presentational hints (SVG presentation attributes): author-level
	/// declarations ordered before every author rule.
	pub hints:       &'a [Declaration],
	/// The parent's (or, for pseudo-elements, the host's) computed style.
	pub parent:      Option<&'a ComputedStyle>,
	/// Every longhand at its initial value.
	pub initial:     &'a ComputedStyle,
	/// Viewport, root style and lazy font metrics for relative lengths.
	pub lengths:     Lengths<'a>,
	/// The box is blockified (root, flex/grid item).
	pub blockify:    bool,
	/// SVG content (inside an outer `svg`): its lengths are user units the
	/// outer `svg` maps, so it is never zoomed.
	pub svg_content: bool,
	/// The element's previous custom properties, reused when unchanged.
	pub old_vars:    Option<&'a Rc<Vars>>,
	/// The element's previous values, whose unchanged groups are reused.
	pub old_values:  Option<&'a Values>,
	/// Set by [`cascade`] when a declaration took a reset longhand's value
	/// from the parent (`inherit`): the result then depends on more of the
	/// parent than its inherited values, custom properties and whether it
	/// blockifies (what [`super::Walk::shared_style`] compares).
	pub reads_reset: Cell<bool>,
}

/// A longhand's cascaded (declared) value.
#[derive(Clone, Copy)]
enum Slot<'a> {
	/// Not declared.
	None,
	/// A CSS-wide keyword.
	Wide(CssWide),
	/// A typed value.
	Value(&'a Value),
	/// A programmatic expression, deferred until its longhand wins.
	Bound(&'a css::BoundValue),
	/// Index into the pending `var()` declarations.
	Unresolved(u16),
	/// The element's inline slot for this longhand; [`InlineStyle::value`]
	/// resolves it.
	Inline,
}

/// One item of [`each_declaration`].
#[derive(Clone, Copy)]
enum Item<'a> {
	/// A declaration.
	Decl {
		declaration: &'a Declaration,
		/// A confined rule holds it ([`super::sheet::Rule::confined`]).
		confined:    bool,
	},
	/// A longhand held typed in the element's inline style.
	Slot(Property),
}

/// A custom property declaration.
#[derive(Clone, Copy)]
struct Custom<'a> {
	name:     &'a str,
	/// Its text, before substitution.
	raw:      &'a str,
	/// A confined rule holds it ([`super::sheet::Rule::confined`]).
	confined: bool,
}

/// A `var()`-containing declaration, unresolved until its longhands compute.
#[derive(Clone, Copy)]
struct Unresolved<'a> {
	/// What it declares (maybe a shorthand).
	property: Property,
	/// Its text, before substitution.
	raw:      &'a str,
	/// A confined rule holds it ([`super::sheet::Rule::confined`]).
	confined: bool,
}

/// Applies the two scoped sheet checks of [`Declared::resolve`]
/// ([`confinement_allows`]) to `list`, the longhands that `unresolved`
/// resolved to under `vars`.
///
/// Returns `list`, or `None` if a scoped sheet gave it a `url()`, and whether
/// resolving it under the trusted map picked a `light-dark()` branch.
#[inline(never)]
fn confine(
	list: Option<Expanded>,
	unresolved: Unresolved<'_>,
	vars: &Rc<Vars>,
	scheme: Scheme,
) -> (Option<Expanded>, bool) {
	let mut picked = false;
	let list = list.filter(|list| {
		confinement_allows(unresolved.confined, list, vars, |trusted| {
			let (list, trusted_picked) =
				resolve_kept(unresolved.property, unresolved.raw, trusted, scheme);
			picked = trusted_picked;
			list
		})
	});
	(list, picked)
}

/// Declared values of one element.
struct Declared<'a> {
	/// Per built-in longhand slot.
	slots:       [Slot<'a>; LONGHANDS],
	/// The declared registered longhands' slots.
	registered:  SmallVec<[(Property, Slot<'a>); 2]>,
	/// The longhands whose slot is not [`Slot::None`].
	mask:        Longhands,
	/// Custom property declarations in cascade order.
	customs:     SmallVec<[Custom<'a>; 4]>,
	/// `var()`-containing declarations in cascade order.
	unresolved:  SmallVec<[Unresolved<'a>; 4]>,
	/// Axes of the second pass (only needed with flow-relative declarations).
	axes:        Option<(Keyword, Keyword)>,
	/// Original longhands where the winning declaration was flow-relative.
	sources:     SmallVec<[(Property, Property); 4]>,
	has_logical: bool,
}

impl<'a> Declared<'a> {
	/// Applies one declaration on top of what is declared so far.
	fn apply(&mut self, item: Item<'a>) {
		let (declaration, confined) = match item {
			Item::Decl { declaration, confined } => (declaration, confined),
			Item::Slot(p) => {
				self.put(p, Slot::Inline);
				return;
			},
		};
		let property = declaration.property;
		match &declaration.value {
			DeclValue::Custom { name, value } => {
				self
					.customs
					.push(Custom { name: name.as_str(), raw: value.as_str(), confined });
			},
			DeclValue::Bound(binding) => self.put(property, Slot::Bound(binding)),
			DeclValue::Unresolved(raw) => {
				let index = u16::try_from(self.unresolved.len()).unwrap_or(u16::MAX);
				self
					.unresolved
					.push(Unresolved { property, raw: raw.as_str(), confined });
				if property.is_shorthand() {
					for &longhand in property.longhands() {
						self.put(longhand, Slot::Unresolved(index));
					}
				} else {
					self.put(property, Slot::Unresolved(index));
				}
			},
			DeclValue::Value(Value::Wide(wide)) if property == Property::All => {
				for &p in Property::all_longhands() {
					if !p.is_logical()
						&& !matches!(p, Property::All | Property::Direction | Property::UnicodeBidi)
					{
						self.put(p, Slot::Wide(*wide));
					}
				}
			},
			DeclValue::Value(_) if property.is_shorthand() || property == Property::Custom => {},
			DeclValue::Value(Value::Wide(wide)) => self.put(property, Slot::Wide(*wide)),
			DeclValue::Value(value) => self.put(property, Slot::Value(value)),
		}
	}

	/// Declares longhand `p` as `slot`.
	fn put(&mut self, source: Property, slot: Slot<'a>) {
		let mut p = source;
		if source.is_logical() {
			self.has_logical = true;
			let Some((mode, direction)) = self.axes else {
				return;
			};
			p = source.physical(mode, direction);
		}
		if self.axes.is_some() {
			if let Some(i) = self.sources.iter().position(|&(target, _)| target == p) {
				if source == p {
					self.sources.swap_remove(i);
				} else {
					self.sources[i].1 = source;
				}
			} else if source != p {
				self.sources.push((p, source));
			}
		}
		let i = p.index();
		if let Some(own) = self.slots.get_mut(i) {
			*own = slot;
		} else if let Some((_, own)) = self.registered.iter_mut().find(|(q, _)| *q == p) {
			*own = slot;
		} else {
			self.registered.push((p, slot));
		}
		self.mask[i / 64] |= 1 << (i % 64);
	}

	/// Resolves the `var()` declaration at index `k` of `unresolved`, as
	/// [`resolve_kept`] does, and drops the result if a scoped sheet gave it
	/// a `url()`.
	///
	/// A scoped sheet's text is checked when the sheet is registered, one
	/// declaration at a time. Substitution can still assemble a `url()` from
	/// pieces that each passed, so the parsed result is checked here:
	///
	/// - A confined rule's declaration is dropped if it holds any `url()`.
	/// - Any other rule's declaration is dropped if it holds a `url()` that it
	///   would not hold without the confined rules' custom properties
	///   ([`Vars::trusted`]).
	///
	/// Returns the longhands the declaration resolved to (`None`: invalid at
	/// computed-value time), and whether a `light-dark()` branch was picked,
	/// under `vars` or under the trusted map: the second decides which
	/// `url()` is allowed, so the result follows the color scheme then too.
	#[inline]
	fn resolve(&self, k: usize, vars: &Rc<Vars>, scheme: Scheme) -> (Option<Expanded>, bool) {
		let unresolved = self.unresolved[k];
		let (list, picked) = resolve_kept(unresolved.property, unresolved.raw, vars, scheme);
		// The usual case: no scoped sheet's rule or variable is involved.
		if !unresolved.confined && vars.trusted().is_none() {
			return (list, picked);
		}
		let (list, trusted_picked) = confine(list, unresolved, vars, scheme);
		(list, picked || trusted_picked)
	}

	/// The slot of the longhand with id `i`.
	fn slot(&self, i: usize) -> Slot<'a> {
		match self.slots.get(i) {
			Some(&slot) => slot,
			None => self
				.registered
				.iter()
				.find(|(q, _)| q.index() == i)
				.map_or(Slot::None, |&(_, slot)| slot),
		}
	}
}

/// Runs the cascade for an element or pseudo-element.
pub(super) fn cascade(input: &CascadeInput<'_>) -> ComputedStyle {
	let mut declared = Declared {
		slots:       [Slot::None; LONGHANDS],
		registered:  SmallVec::new(),
		mask:        [0; WORDS],
		customs:     SmallVec::new(),
		unresolved:  SmallVec::new(),
		axes:        None,
		sources:     SmallVec::new(),
		has_logical: false,
	};
	each_declaration::<false>(input, |d| declared.apply(d));
	let parent = input.parent.unwrap_or(input.initial);
	let vars = custom_properties(&declared.customs, &parent.vars, input.old_vars);
	let mut reads_scheme = false;
	if declared.has_logical {
		let mut axis = |p: Property, default: Keyword| {
			let inherited = || parent.keyword(p).unwrap_or(default);
			let keyword = |value: &Value| match value {
				Value::Keyword(k) => *k,
				Value::Wide(CssWide::Initial) => default,
				_ => inherited(),
			};
			match declared.slots[p.index()] {
				Slot::Value(v) => keyword(v),
				Slot::Bound(binding) => {
					let mut inputs = Inputs::new(&vars, parent.scheme());
					let value = binding.resolve(&mut inputs);
					reads_scheme |= inputs.reads_scheme;
					value.as_ref().map_or_else(inherited, keyword)
				},
				Slot::Wide(CssWide::Initial) => default,
				Slot::Inline => input
					.inline
					.and_then(|inline| inline.value(p))
					.as_ref()
					.map_or_else(inherited, keyword),
				Slot::Unresolved(k) => {
					let (list, picked) = declared.resolve(usize::from(k), &vars, parent.scheme());
					reads_scheme |= picked;
					list
						.as_deref()
						.and_then(|list| list.iter().find(|(q, _)| *q == p))
						.map_or_else(inherited, |(_, value)| keyword(value))
				},
				Slot::None | Slot::Wide(_) => inherited(),
			}
		};
		let mode = axis(Property::WritingMode, Keyword::HorizontalTb);
		let mut direction = axis(Property::Direction, Keyword::Ltr);
		if direction == Keyword::Rtl
			&& super::vertical_writing_mode(mode)
			&& axis(Property::TextOrientation, Keyword::Mixed) == Keyword::Upright
		{
			direction = Keyword::Ltr;
		}
		// Replay in cascade order now that aliases have their final targets.
		// This makes physical and logical declarations compete in one slot.
		declared.axes = Some((mode, direction));
		declared.slots.fill(Slot::None);
		declared.mask.fill(0);
		declared.registered.clear();
		declared.unresolved.clear();
		declared.customs.clear();
		each_declaration::<false>(input, |d| declared.apply(d));
	}
	compute(input, &declared, vars, reads_scheme)
}

/// Longhands a typed inline write may change without a cascade
/// ([`patch_inline`]): composite-only, inherited by nothing and read by no
/// other longhand's computed value.
pub(super) const PATCHABLE: [Property; 2] = [Property::Opacity, Property::Transform];

/// Typed writes this declaration can override, in [`PATCHABLE`] order.
/// Matched rules compute this once, not once per animated property per frame.
pub(super) fn blocks_patch(d: &Declaration) -> u8 {
	if !d.important {
		return 0;
	}
	let mut bits = 0;
	for (i, &p) in PATCHABLE.iter().enumerate() {
		if d.property == p
			|| d.property == Property::All
			|| (d.property.is_shorthand() && d.property.longhands().contains(&p))
		{
			bits |= 1 << i;
		}
	}
	bits
}

/// Whether typed inline `value` computes to itself up to the element's zoom:
/// a number, or a transform list whose lengths are px or percentages. Such
/// a value records no [`LengthReads`].
pub(super) fn absolute(value: &Value) -> bool {
	match value {
		Value::Number(_) => true,
		Value::Transforms(list) => {
			let mut relative = false;
			// At zoom 1 only relative lengths and `calc()` need resolving.
			list.clone().absolutize(1.0, |_| relative = true);
			!relative
		},
		_ => false,
	}
}

/// `base` with the longhands among `patched` (bits over [`PATCHABLE`])
/// taken from `inline`'s typed values: what [`cascade`] computes when typed
/// inline writes of those longhands, each replacing an [`absolute`] value,
/// are all that changed since `base` was computed. `None` when the cascade
/// must run: a value is gone or not absolute, or an `!important`
/// declaration of a matched rule or of the inline style beats it. The
/// returned bits identify only computed values that actually changed.
pub(super) fn patch_inline(
	base: &ComputedStyle,
	inline: &InlineStyle,
	matched: &[Matched],
	patched: u8,
) -> Option<(ComputedStyle, u8)> {
	if inline.rest().iter().any(|d| blocks_patch(d) & patched != 0)
		|| matched
			.iter()
			.any(|m| m.pseudo.is_none() && !m.rule.starting && m.rule.blocks_patch(patched))
	{
		return None;
	}
	let mut out = base.clone();
	let mut changed = 0;
	for (i, &p) in PATCHABLE.iter().enumerate() {
		if patched & (1 << i) == 0 {
			continue;
		}
		let value = inline.value(p).filter(absolute)?;
		// As [`compute`] makes declared lengths absolute: px times the zoom.
		let value = match value {
			Value::Transforms(mut list) => {
				let zoom = base.zoom();
				list.absolutize(zoom, |l| {
					if let Length::Px(v) = l {
						*v *= zoom;
					}
				});
				Value::Transforms(list)
			},
			value => value,
		};
		if out.values.set(p, value) {
			changed |= 1 << i;
		}
	}
	Some((out, changed))
}

/// The custom properties [`cascade`] would compute, without computing the
/// longhands: an element keeping its values under changed inherited
/// variables takes these.
pub(super) fn custom_vars(input: &CascadeInput<'_>) -> Rc<Vars> {
	let mut customs: SmallVec<[Custom<'_>; 4]> = SmallVec::new();
	each_declaration::<true>(input, |item| {
		if let Item::Decl { declaration, confined } = item
			&& let DeclValue::Custom { name, value } = &declaration.value
		{
			customs.push(Custom { name: name.as_str(), raw: value.as_str(), confined });
		}
	});
	let parent = &input.parent.unwrap_or(input.initial).vars;
	custom_properties(&customs, parent, input.old_vars)
}

/// Calls `f` with every declaration that applies, in ascending cascade
/// priority. Normal declarations walk the rules in rank order
/// ([`SheetOrigin`]) with presentational hints before the first author rule,
/// then the inline ones (the independent typed slots after the ordered
/// declarations, which include all possible logical/physical conflicts).
/// `!important` ones walk the ranks in reverse, inline `!important` between
/// the override's and the user's. `CUSTOM_ONLY` skips rules that declare no
/// custom properties, without changing where hints or inline text enter.
fn each_declaration<'a, const CUSTOM_ONLY: bool>(
	input: &CascadeInput<'a>,
	mut f: impl FnMut(Item<'a>),
) {
	// Hints and inline style are the host's own: never confined.
	let mut decl =
		|declaration: &'a Declaration, confined: bool| f(Item::Decl { declaration, confined });
	let mut hints = Some(input.hints);
	for m in input
		.matched
		.iter()
		.filter(|m| m.pseudo == input.pseudo && (!m.rule.starting || input.starting))
	{
		if m.rule.origin == SheetOrigin::Author
			&& let Some(hints) = hints.take()
		{
			for d in hints {
				decl(d, false);
			}
		}
		if CUSTOM_ONLY && !m.rule.has_custom() {
			continue;
		}
		let confined = m.rule.confined();
		m.rule
			.declarations()
			.iter()
			.filter(|d| !d.important)
			.for_each(|d| decl(d, confined));
	}
	hints
		.unwrap_or_default()
		.iter()
		.for_each(|d| decl(d, false));
	if let Some(inline) = input.inline {
		inline
			.rest()
			.iter()
			.filter(|d| !d.important)
			.for_each(|d| decl(d, false));
		if !CUSTOM_ONLY {
			inline.slotted().for_each(|p| f(Item::Slot(p)));
		}
	}
	let mut decl =
		|declaration: &'a Declaration, confined: bool| f(Item::Decl { declaration, confined });
	let mut inline = input.inline;
	let ranks = input
		.matched
		.chunk_by(|a, b| a.rule.rank.get() == b.rule.rank.get());
	for rank in ranks.rev() {
		if rank[0].rule.origin.above_inline()
			&& let Some(inline) = inline.take()
		{
			inline
				.rest()
				.iter()
				.filter(|d| d.important)
				.for_each(|d| decl(d, false));
		}
		for m in rank
			.iter()
			.filter(|m| m.pseudo == input.pseudo && (!m.rule.starting || input.starting))
		{
			if CUSTOM_ONLY && !m.rule.has_custom() {
				continue;
			}
			let confined = m.rule.confined();
			m.rule
				.declarations()
				.iter()
				.filter(|d| d.important)
				.for_each(|d| decl(d, confined));
		}
	}
	if let Some(inline) = inline {
		inline
			.rest()
			.iter()
			.filter(|d| d.important)
			.for_each(|d| decl(d, false));
	}
}

/// Builds the custom property map: inherited from the parent, with this
/// element's declarations (their own `var()` references substituted).
///
/// Where a confined rule declares one, here or above, the map also keeps
/// the map without those ([`Vars::trusted`]): the parent's such map with
/// only the other rules' declarations. A value is text, pasted where it is
/// read, so what a confined rule's can assemble shows only in the
/// declaration that reads it; that declaration is resolved under both maps
/// and compared ([`confinement_allows`]).
fn custom_properties(
	customs: &[Custom<'_>],
	parent: &Rc<Vars>,
	old: Option<&Rc<Vars>>,
) -> Rc<Vars> {
	if customs.is_empty() {
		// The parent's map, and with it the parent's map without confined
		// rules' declarations.
		return Rc::clone(parent);
	}
	let mut vars = declare(customs.iter().map(|c| (c.name, c.raw)), parent, old);
	if parent.trusted().is_none() && !customs.iter().any(|c| c.confined) {
		// `declare` may hand back the element's map from before, kept for its
		// equal values. If a confined rule's custom property was in scope
		// then, that map still holds the trusted map of that time.
		if vars.trusted().is_some() {
			Rc::make_mut(&mut vars).set_trusted(None);
		}
		return vars;
	}
	with_trusted_map(vars, customs, parent, old)
}

/// `vars`, the map [`custom_properties`] built, with its trusted map set
/// ([`Vars::trusted`]): the map the element would have without what confined
/// rules declared, built here over the parent's.
#[inline(never)]
fn with_trusted_map(
	mut vars: Rc<Vars>,
	customs: &[Custom<'_>],
	parent: &Rc<Vars>,
	old: Option<&Rc<Vars>>,
) -> Rc<Vars> {
	let trusted = declare(
		customs
			.iter()
			.filter(|c| !c.confined)
			.map(|c| (c.name, c.raw)),
		parent.trusted().unwrap_or(parent),
		old.and_then(|old| old.trusted()),
	);
	if vars
		.trusted()
		.is_some_and(|kept| Rc::ptr_eq(kept, &trusted))
	{
		return vars;
	}
	// A map just built is set in place; one shared with the parent or with
	// the element's map before is copied first.
	Rc::make_mut(&mut vars).set_trusted(Some(trusted));
	vars
}

/// `parent` with `customs` declared over it, in cascade order: `parent` or
/// `old` (the element's map before) itself when it is that already.
fn declare<'c>(
	customs: impl Iterator<Item = (&'c str, &'c str)>,
	parent: &Rc<Vars>,
	old: Option<&Rc<Vars>>,
) -> Rc<Vars> {
	let mut own: SmallVec<[(&str, &str); 4]> = SmallVec::new();
	for (name, raw) in customs {
		match own.iter_mut().find(|(n, _)| *n == name) {
			Some(entry) => entry.1 = raw,
			None => own.push((name, raw)),
		}
	}
	if own.is_empty() {
		return Rc::clone(parent);
	}
	// The values stay borrowed until they go into a new map.
	let mut resolving = Resolving {
		own: &own,
		parent,
		states: SmallVec::from_elem(State::Pending, own.len()),
		stack: SmallVec::new(),
		visits: 0,
	};
	for i in 0..own.len() {
		resolving.visit(i);
	}
	let values: SmallVec<[Own<'_>; 4]> = own
		.iter()
		.zip(resolving.states)
		.map(|(&(name, _), state)| match state {
			State::Done(value) => (name, value),
			_ => (name, None),
		})
		.collect();
	let values = values.iter().map(|(name, value)| (*name, value.as_deref()));
	if let Some(old) = old
		&& !Rc::ptr_eq(old, parent)
		&& old.is_with(parent, values.clone())
	{
		return Rc::clone(old);
	}
	if values
		.clone()
		.all(|(name, value)| parent.get(name).map(Rc::as_ref) == value)
	{
		return Rc::clone(parent);
	}
	Rc::new(parent.with(values, old.map(Rc::as_ref)))
}

/// A custom property an element declares and its substituted value (`None`:
/// guaranteed-invalid), borrowed until it goes into a new map.
type Own<'a> = (&'a str, Option<Cow<'a, str>>);

/// Resolves the custom properties an element declares, each once and after
/// those it reads. The ones in a reference cycle (fallbacks count too) are
/// the strongly connected components, found with Tarjan's algorithm on a stack
/// of its own: a chain may be as long as the declarations.
struct Resolving<'a> {
	/// Names and raw values.
	own:    &'a [(&'a str, &'a str)],
	parent: &'a Vars,
	/// Per entry of `own`.
	states: SmallVec<[State<'a>; 4]>,
	/// The visited entries whose component is not complete yet.
	stack:  SmallVec<[usize; 8]>,
	visits: usize,
}

#[derive(Clone)]
enum State<'a> {
	Pending,
	/// On the stack, visited as the n-th.
	Visited(usize),
	Done(Option<Cow<'a, str>>),
}

/// An entry being visited.
struct Visit {
	entry:  usize,
	/// Visited as the n-th.
	number: usize,
	/// Where its component starts on [`Resolving::stack`] if it is the first.
	depth:  usize,
	/// The entries it reads that are still to be looked at.
	deps:   SmallVec<[usize; 4]>,
	/// The earliest visit on the stack it leads to; its own if none.
	first:  usize,
	cyclic: bool,
}

impl Visit {
	fn leads_to(&mut self, number: usize) {
		self.first = self.first.min(number);
		self.cyclic = true;
	}
}

impl<'a> Resolving<'a> {
	/// Resolves `own[entry]` and everything it reads.
	fn visit(&mut self, entry: usize) {
		let mut visits: SmallVec<[Visit; 2]> = SmallVec::new();
		visits.extend(self.enter(entry));
		while let Some(visit) = visits.last_mut() {
			if let Some(dep) = visit.deps.pop() {
				if let State::Visited(number) = self.states[dep] {
					visit.leads_to(number);
				} else {
					visits.extend(self.enter(dep));
				}
				continue;
			}
			let Some(visit) = visits.pop() else { break };
			if visit.first < visit.number {
				if let Some(reader) = visits.last_mut() {
					reader.leads_to(visit.first);
				}
			} else if visit.cyclic {
				for member in self.stack.drain(visit.depth..) {
					self.states[member] = State::Done(None);
				}
			} else {
				self.stack.truncate(visit.depth);
				let raw = self.own[visit.entry].1;
				let value = css::substitute_vars(raw.trim(), &|name| self.lookup(name));
				self.states[visit.entry] = State::Done(value.map(Cow::Owned));
			}
		}
	}

	/// Starts on a pending entry: resolves it at once if it reads nothing,
	/// else returns its visit.
	fn enter(&mut self, entry: usize) -> Option<Visit> {
		if !matches!(self.states[entry], State::Pending) {
			return None;
		}
		let own = self.own;
		let (name, raw) = own[entry];
		let raw = raw.trim();
		let value = match raw {
			"initial" => None,
			"inherit" | "unset" => self.inherited(name).map(Cow::Borrowed),
			_ if has_var_bytes(raw) => {
				let mut deps = SmallVec::new();
				css::for_each_var(raw, |dep| {
					deps.extend(own.iter().position(|(n, _)| *n == dep));
				});
				let number = self.visits;
				self.visits += 1;
				self.states[entry] = State::Visited(number);
				let depth = self.stack.len();
				self.stack.push(entry);
				return Some(Visit { entry, number, depth, deps, first: number, cyclic: false });
			},
			_ => Some(Cow::Borrowed(raw)),
		};
		self.states[entry] = State::Done(value);
		None
	}

	/// The resolved value of `name`.
	fn lookup(&self, name: &str) -> Option<&str> {
		match self.own.iter().position(|(n, _)| *n == name) {
			Some(i) => match &self.states[i] {
				State::Done(value) => value.as_deref(),
				_ => None,
			},
			None => self.inherited(name),
		}
	}

	fn inherited(&self, name: &str) -> Option<&'a str> {
		self.parent.get(name).map(Rc::as_ref)
	}
}

/// Fast ASCII check for a `var(` substring (case-insensitive).
/// `css::substitute_vars` scans for literal `var(` (not CSS-escaped names) and
/// skips strings/comments itself, so a value without `var(` never substitutes
/// anything and skips full CSS tokenization.
#[inline]
fn has_var_bytes(raw: &str) -> bool {
	raw.as_bytes()
		.windows(4)
		.any(|w| w.eq_ignore_ascii_case(b"var("))
}

/// Turns declared values into computed values.
#[expect(
	clippy::iter_with_drain,
	reason = "the declared values' Vec goes back to `DECLARED_VALUES` with its capacity"
)]
fn compute(
	input: &CascadeInput<'_>,
	declared: &Declared<'_>,
	vars: Rc<Vars>,
	mut reads_scheme: bool,
) -> ComputedStyle {
	let initial = input.initial;
	let parent = input.parent.unwrap_or(initial);
	// Per pending `var()` declaration: `None` until resolved, then its
	// longhands (`None`: invalid at computed-value time).
	let mut resolved: SmallVec<[Option<Option<Expanded>>; 4]> =
		SmallVec::from_elem(None, declared.unresolved.len());
	// `light-dark()` anywhere on the element picks by its own `color-scheme`,
	// so that computes first (inherited unless declared; `initial` is light).
	let scheme = match declared.slots[Property::ColorScheme.index()] {
		Slot::Value(v) => Scheme::of(v),
		Slot::Bound(binding) => {
			let mut inputs = Inputs::new(&vars, parent.scheme());
			let value = binding.resolve(&mut inputs);
			reads_scheme |= inputs.reads_scheme;
			value.as_ref().map_or_else(|| parent.scheme(), Scheme::of)
		},
		Slot::Wide(CssWide::Initial) => Scheme::Light,
		// `color-scheme` has no inline slot.
		Slot::None | Slot::Wide(_) | Slot::Inline => parent.scheme(),
		Slot::Unresolved(k) => {
			let (list, picked) = declared.resolve(usize::from(k), &vars, parent.scheme());
			reads_scheme |= picked;
			list
				.and_then(|list| {
					list
						.iter()
						.find(|(p, _)| *p == Property::ColorScheme)
						.map(|(_, v)| Scheme::of(v))
				})
				.unwrap_or_else(|| parent.scheme())
		},
	};
	let mut inputs = Inputs::new(&vars, scheme);
	// Undeclared longhands keep the groups they start from: the parent's
	// values for inherited ones, the undeclared style's for reset ones.
	let (undeclared, inherits) = undeclared();
	let mut values = ValuesDraft::new(&parent.values, &undeclared.values);
	// Declared values but `zoom` and `font-size`, made absolute once those
	// are known and stored only where they differ: one equal to the parent's
	// or the undeclared style's leaves its group shared.
	let mut declared_values = DECLARED_VALUES.take();
	let mut declared_zoom = None;
	let mut declared_size = None;
	let mut line = None;
	let mut fresh: Longhands = [0; WORDS];
	// Longhands whose value is the parent's.
	let mut inherited: Longhands = std::array::from_fn(|w| inherits[w] & !declared.mask[w]);
	for (word, &bits) in declared.mask.iter().enumerate() {
		let mut rest = bits;
		while rest != 0 {
			let i = word * 64 + rest.trailing_zeros() as usize;
			let bit = rest.isolate_lowest_one();
			rest &= rest - 1;
			let p = Property::from_index(i);
			let source = declared
				.sources
				.iter()
				.find(|&&(target, _)| target == p)
				.map_or(p, |&(_, source)| source);
			// The declared value, or the CSS-wide keyword it amounts to.
			let cascaded = match declared.slot(i) {
				Slot::None => Err(CssWide::Unset),
				Slot::Wide(w) => Err(w),
				// No unit conversion touches it: it goes in as it is, copied
				// only where it differs from the value the group starts with.
				Slot::Value(v) if plain(p, v) => {
					fresh[word] |= bit;
					values.copy(p, v);
					continue;
				},
				Slot::Value(v) => Ok(v.clone()),
				Slot::Bound(binding) => match binding.resolve(&mut inputs) {
					Some(Value::Wide(w)) => Err(w),
					Some(value) => Ok(value),
					None => Err(CssWide::Unset),
				},
				Slot::Inline => match input.inline.and_then(|inline| inline.value(source)) {
					Some(Value::Wide(w)) => Err(w),
					Some(v) => Ok(v),
					None => Err(CssWide::Unset),
				},
				Slot::Unresolved(k) => {
					let k = usize::from(k);
					let list = resolved[k].get_or_insert_with(|| {
						let (list, picked) = declared.resolve(k, &vars, scheme);
						reads_scheme |= picked;
						list
					});
					match list
						.as_deref()
						.and_then(|list| list.iter().find(|(q, _)| *q == source))
					{
						Some((_, Value::Wide(w))) => Err(*w),
						// No unit conversion touches it: it goes in as it is,
						// without a copy to convert.
						Some((_, v)) if plain(p, v) => {
							fresh[word] |= bit;
							values.copy(p, v);
							continue;
						},
						Some((_, v)) => Ok(v.clone()),
						None => Err(CssWide::Unset),
					}
				},
			};
			match cascaded {
				Ok(value) => {
					fresh[word] |= bit;
					match p {
						Property::Zoom => declared_zoom = Some(value),
						Property::FontSize => declared_size = Some(value),
						Property::LineHeight => line = Some(value),
						_ if font_property(p) || unitless(&value) => values.set(p, value),
						_ => declared_values.push((p, value)),
					}
				},
				Err(w)
					if matches!(w, CssWide::Inherit)
						|| (matches!(w, CssWide::Unset) && inherits[word] & bit != 0) =>
				{
					if inherits[word] & bit == 0 {
						input.reads_reset.set(true);
					}
					inherited[word] |= bit;
					values.copy(p, parent.get(source));
				},
				Err(_) => values.copy(p, initial.get(p)),
			}
		}
	}
	reads_scheme |= inputs.reads_scheme;
	let is_fresh = |p: Property| has_longhand(&fresh, p);
	// `zoom` computes to the effective zoom: the declared factor times the
	// parent's. Lengths the parent computed are at its zoom, so they are
	// rescaled to this element's; px this element declares are multiplied by
	// its zoom, `em` follows the zoomed font size.
	let parent_zoom = parent.zoom();
	let zoom = match declared_zoom {
		_ if input.svg_content => 1.0,
		Some(Value::Number(n)) => parent_zoom * n,
		_ => parent_zoom,
	};
	values.set(Property::Zoom, Value::Number(zoom));
	let rezoom = zoom / parent_zoom;
	if rezoom != 1.0 {
		let mut units = Units::rescale(rezoom);
		for_each_longhand(&inherited, |p| {
			if p != Property::Zoom && !unitless(values.get(p)) {
				absolutize(values.get_mut(p), &mut units);
			}
		});
	}
	if let Value::Keyword(k @ (Keyword::Bolder | Keyword::Lighter)) =
		*values.get(Property::FontWeight)
	{
		let base = parent.number(Property::FontWeight).unwrap_or(400.0);
		values.set(Property::FontWeight, Value::Number(relative_weight(base, k == Keyword::Bolder)));
	}

	let lengths = input.lengths;
	let reads = Cell::new(LengthReads::default());
	let parent_size = parent.font_size() * rezoom;
	let parent_metrics = OnceCell::new();
	let parent_font = || *parent_metrics.get_or_init(|| lengths.metrics(parent));
	let root = lengths.root.unwrap_or(initial);
	let root_metrics = OnceCell::new();
	let root_font = || *root_metrics.get_or_init(|| lengths.metrics(root));
	let root_bases = OnceCell::new();
	let vertical = lengths.root.is_none() && vertical(values.get(Property::WritingMode));
	let root_basis = || *root_bases.get_or_init(|| lengths.root_basis(zoom, vertical));
	let mut cx = lengths.context();
	cx.em = parent_size;
	cx.line_height = font_metrics::line_height(parent).map(|height| height * rezoom);

	// Font-size reads the parent's font/line, and the initial root bases on
	// the document root itself. Percentages use the parent's font size.
	if let Some(mut size) = declared_size {
		let basis = |_| root_basis();
		let mut units = Units::new(cx, zoom, &reads, &parent_font, &root_font, &basis);
		compute_font_size(&mut size, &mut units);
		values.set(Property::FontSize, size);
	}
	cx.em = match values.get(Property::FontSize) {
		Value::Length(Length::Px(px)) => *px,
		_ => 16.0,
	};
	let metrics = OnceCell::new();
	if let Some(value) = &mut line {
		let font = || *metrics.get_or_init(|| lengths.font_from(|p| values.get(p)));
		// In its own calculation, `lh` reads the parent; `rlh` on the
		// root reads the initial font's normal line-height.
		let basis =
			|rlh: bool| root_basis().with_current(lengths.root.is_none() && !rlh, cx.em, None);
		let units = Units::new(cx, zoom, &reads, &font, &root_font, &basis);
		compute_line_height(value, parent_size, &parent_font, &units);
	}
	if let Some(value) = line {
		values.set(Property::LineHeight, value);
	}
	cx.line_height = font_metrics::explicit_line_height(values.get(Property::LineHeight), cx.em);
	{
		let font = || *metrics.get_or_init(|| lengths.font_from(|p| values.get(p)));
		let root_font = if lengths.root.is_some() {
			&root_font as &dyn Fn() -> _
		} else {
			&font
		};
		let basis = |_| root_basis().with_current(lengths.root.is_none(), cx.em, cx.line_height);
		let mut units = Units::new(cx, zoom, &reads, &font, root_font, &basis);
		for (_, value) in &mut declared_values {
			absolutize(value, &mut units);
		}
	}
	for (p, value) in declared_values.drain(..) {
		values.set(p, value);
	}
	DECLARED_VALUES.set(declared_values);
	if is_fresh(Property::Color)
		&& *values.get(Property::Color) == Value::Keyword(Keyword::CurrentColor)
	{
		values.copy(Property::Color, parent.get(Property::Color));
	}
	for (style, width) in STYLED_WIDTHS {
		if matches!(values.get(style), Value::Keyword(Keyword::None | Keyword::Hidden)) {
			values.set(width, Value::Length(Length::Px(0.0)));
		} else if !has_longhand(&declared.mask, width) {
			// The undeclared style's width is the 0 of its `none` style.
			values.copy(width, initial.get(width));
		}
	}
	let out_of_flow =
		matches!(values.get(Property::Position), Value::Keyword(Keyword::Absolute | Keyword::Fixed));
	// An absolutely positioned box does not float; a floated one is
	// blockified (CSS 2.1 §9.7).
	if out_of_flow && !matches!(values.get(Property::Float), Value::Keyword(Keyword::None)) {
		values.set(Property::Float, Value::Keyword(Keyword::None));
	}
	let floated = !matches!(values.get(Property::Float), Value::Keyword(Keyword::None));
	if (input.blockify || out_of_flow || floated)
		&& let Value::Keyword(k) = *values.get(Property::Display)
	{
		values.set(Property::Display, Value::Keyword(blockified(k)));
	}
	let values = values.finish(input.old_values);
	let length_reads = reads.get();
	ComputedStyle { values, vars, reads_viewport: length_reads.viewport, reads_scheme, length_reads }
}

/// Computes CSS absolute sizes against the default 16px medium size, and
/// relative sizes against the rezoomed parent.
fn font_size_keyword(keyword: Keyword, parent: f32, zoom: f32) -> Option<f32> {
	let absolute = match keyword {
		Keyword::XxSmall => 9.0,
		Keyword::XSmall => 10.0,
		Keyword::Small => 13.0,
		Keyword::Medium => 16.0,
		Keyword::Large => 18.0,
		Keyword::XLarge => 24.0,
		Keyword::XxLarge => 32.0,
		Keyword::XxxLarge => 48.0,
		Keyword::Smaller => return Some(parent / 1.2),
		Keyword::Larger => return Some(parent * 1.2),
		_ => return None,
	};
	Some(absolute * zoom)
}

/// Whether a cascaded value goes in as it is: no unit conversion touches it
/// ([`unitless`]) and it is neither `zoom` nor `font-size`, whose lengths
/// compute against the parent ([`compute`]).
const fn plain(p: Property, value: &Value) -> bool {
	unitless(value) && !matches!(p, Property::Zoom | Property::FontSize)
}

/// Whether [`absolutize`] leaves `value` as it is under any units: it holds
/// no length, so the cascade stores it without a copy to convert.
const fn unitless(value: &Value) -> bool {
	matches!(
		value,
		Value::Keyword(_)
			| Value::Color(_)
			| Value::Number(_)
			| Value::Integer(_)
			| Value::Percentage(_)
			| Value::Time(_)
			| Value::CaretAnimation(_)
			| Value::NumberPair(_)
			| Value::TextFit(_)
			| Value::Url(_)
			| Value::PaintUrl(_)
			| Value::SvgPath(_)
			| Value::Repeats(_)
			| Value::Keywords(_)
			| Value::FontFamilies(_)
			| Value::FontVariations(_)
			| Value::FontOblique(_)
			| Value::Content(_)
			| Value::Idents(_)
			| Value::Colors(_)
			| Value::Str(_)
			| Value::Timings(_)
			| Value::Times(_)
			| Value::TransitionProperties(_)
			| Value::AnimationNames(_)
			| Value::IterationCounts(_)
			| Value::Timelines(_)
			| Value::GridPlacement(..)
			| Value::Ident(_)
	)
}

/// A [`resolve`] result kept with what it was computed from.
struct Resolution {
	/// The custom properties, held weakly: their allocation stays reserved,
	/// so their address in the key cannot come back as another map, yet the
	/// map itself goes with its last element.
	vars:     Weak<Vars>,
	/// The declared text: its address in the key can come back as other
	/// text (an inline declaration rewritten in place, a dropped sheet).
	raw:      Box<str>,
	/// What it resolved to.
	expanded: Option<Expanded>,
	/// Whether it picked a `light-dark()` branch.
	picked:   bool,
}

/// A [`resolve`] result valid for any [`Vars`] sharing `base` whose `delta`
/// overrides none of the custom properties in `reads`.
struct BaseResolution {
	/// The shared base table, held weakly so its address cannot be reused
	/// while cached.
	base:     Weak<VarsBase>,
	/// The declared text.
	raw:      Box<str>,
	/// Conservative [`super::vars::bit`] mask of every custom property name
	/// looked up during substitution.
	reads:    u64,
	/// What it resolved to.
	expanded: Option<Expanded>,
	/// Whether it picked a `light-dark()` branch.
	picked:   bool,
}

/// The property, whether the scheme is dark, and the addresses of the custom
/// properties (or their shared base) and of the declared text, with its length.
type ResolutionKey = (Property, bool, usize, usize, usize);

/// [`Resolution`]s kept at most; the memo starts over past it.
const RESOLUTIONS: usize = 2048;

/// [`resolve`] results by declaration, custom properties and scheme.
#[derive(Default)]
struct Resolutions {
	/// Exact-`Vars` results.
	entries:       HashMap<ResolutionKey, Resolution>,
	/// Base-`Vars` results, shared across elements whose `delta` does not
	/// touch any custom property read by the declaration.
	base_entries:  HashMap<ResolutionKey, BaseResolution>,
	/// [`css::registrations`] when they were computed.
	registrations: usize,
}

thread_local! {
	/// A declaration under the same custom properties and scheme resolves
	/// to the same values until longhands or functions register
	/// ([`resolve_kept`]).
	static RESOLVED: RefCell<Resolutions> = RefCell::default();
}

/// [`resolve`], computed once per declaration, custom properties in scope
/// and scheme: every element reading a token under one theme root, and each
/// restyle of it, substitutes and looks up the same text.
///
/// The result is a pure function of the property, the declared text, the
/// values in `vars` (a map is never changed once shared), the scheme and
/// the registered longhands and functions. An entry is used only for the
/// same `vars` allocation (or the same shared `Vars` base when neither the
/// cached resolution nor `vars`'s delta touches any looked-up variable) and
/// equal text, and all go when something registers. Also returns whether it
/// picked a `light-dark()` branch ([`resolve_picking`]).
fn resolve_kept(
	property: Property,
	raw: &str,
	vars: &Rc<Vars>,
	scheme: Scheme,
) -> (Option<Expanded>, bool) {
	let dark = scheme == Scheme::Dark;
	let raw_addr = raw.as_ptr().addr();
	let key = (property, dark, Rc::as_ptr(vars).addr(), raw_addr, raw.len());
	let (base_addr, delta_bits) = vars.base_key();
	let base_key = (property, dark, base_addr, raw_addr, raw.len());
	let registrations = css::registrations();
	let kept = RESOLVED.with_borrow_mut(|memo| {
		if memo.registrations != registrations {
			memo.entries.clear();
			memo.base_entries.clear();
			memo.registrations = registrations;
		}
		if let Some(hit) = memo
			.entries
			.get(&key)
			.filter(|hit| std::ptr::eq(hit.vars.as_ptr(), Rc::as_ptr(vars)) && *hit.raw == *raw)
		{
			return Some((hit.expanded.clone(), hit.picked));
		}
		memo
			.base_entries
			.get(&base_key)
			.filter(|hit| {
				hit.base.as_ptr().addr() == base_addr
					&& (hit.reads & delta_bits) == 0
					&& *hit.raw == *raw
			})
			.map(|hit| (hit.expanded.clone(), hit.picked))
	});
	if let Some(kept) = kept {
		return kept;
	}
	let (expanded, picked, reads) = resolve_picking_tracking(property, raw, vars, scheme);
	RESOLVED.with_borrow_mut(|memo| {
		if memo.entries.len() >= RESOLUTIONS {
			memo.entries.clear();
		}
		if memo.base_entries.len() >= RESOLUTIONS {
			memo.base_entries.clear();
		}
		if (reads & delta_bits) == 0 {
			let (_, base, _) = vars.base_weak();
			memo.base_entries.insert(base_key, BaseResolution {
				base,
				raw: raw.into(),
				reads,
				expanded: expanded.clone(),
				picked,
			});
		} else {
			let resolution = Resolution {
				vars: Rc::downgrade(vars),
				raw: raw.into(),
				expanded: expanded.clone(),
				picked,
			};
			memo.entries.insert(key, resolution);
		}
	});
	(expanded, picked)
}

/// Border and outline styles with the width that computes to 0 under them
/// when they are `none` or `hidden`.
const STYLED_WIDTHS: [(Property, Property); 5] = [
	(Property::BorderTopStyle, Property::BorderTopWidth),
	(Property::BorderRightStyle, Property::BorderRightWidth),
	(Property::BorderBottomStyle, Property::BorderBottomWidth),
	(Property::BorderLeftStyle, Property::BorderLeftWidth),
	(Property::OutlineStyle, Property::OutlineWidth),
];

/// [`UNDECLARED`]'s contents, for the longhands registered when built.
struct Undeclared {
	/// What an element declaring nothing computes for every reset longhand:
	/// the initial values, border and outline widths 0 under their initial
	/// `none` styles. The cascade shares its reset groups.
	style:     Rc<ComputedStyle>,
	/// Inherited longhands, built-in and registered.
	inherited: Longhands,
}

impl Undeclared {
	/// For the longhands registered so far.
	fn now() -> Self {
		let mut style = (*initial_style()).clone();
		for (_, width) in STYLED_WIDTHS {
			style.values.set(width, Value::Length(Length::Px(0.0)));
		}
		let mut inherited = [0; WORDS];
		for &p in Property::all_longhands() {
			if p.inherited() {
				let i = p.index();
				inherited[i / 64] |= 1 << (i % 64);
			}
		}
		Self { style: Rc::new(style), inherited }
	}
}

thread_local! {
	/// The undeclared style and the inherited longhands, rebuilt when
	/// longhands register ([`undeclared`]).
	static UNDECLARED: RefCell<Undeclared> = RefCell::new(Undeclared::now());
	/// [`compute`]'s list of declared values, kept for its allocation.
	static DECLARED_VALUES: Cell<Vec<(Property, Value)>> = const { Cell::new(Vec::new()) };
}

/// The shared undeclared style and the inherited longhands ([`UNDECLARED`]),
/// rebuilt first when longhands registered since; otherwise one atomic load.
fn undeclared() -> (Rc<ComputedStyle>, Longhands) {
	UNDECLARED.with_borrow_mut(|undeclared| {
		if !undeclared.style.values.covers_registered() {
			*undeclared = Undeclared::now();
		}
		(Rc::clone(&undeclared.style), undeclared.inherited)
	})
}

/// The shared undeclared style ([`UNDECLARED`]).
pub fn undeclared_style() -> Rc<ComputedStyle> {
	undeclared().0
}

/// Whether `style` departs from the shared undeclared style in any group in
/// `groups`, without cloning the `Rc`.
pub(crate) fn departs_undeclared(style: &ComputedStyle, groups: u64) -> bool {
	UNDECLARED.with_borrow_mut(|undeclared| {
		if !undeclared.style.values.covers_registered() {
			*undeclared = Undeclared::now();
		}
		style.departs(&undeclared.style, groups)
	})
}

/// Applies sampled values in the same font and viewport context as the
/// cascade. Their px have already been zoomed by [`zoom_lengths`].
pub(super) fn apply_overlay(
	style: &mut ComputedStyle,
	overlay: &[(Property, Value)],
	lengths: Lengths<'_>,
	initial: &ComputedStyle,
	parent: Option<&ComputedStyle>,
) {
	if overlay.is_empty() {
		return;
	}
	for (p, value) in overlay {
		if font_property(*p) || *p == Property::Zoom {
			style.values.copy(*p, value);
		}
	}
	let reads = Cell::new(style.length_reads);
	let parent = parent.unwrap_or(initial);
	let root = lengths.root.unwrap_or(initial);
	let parent_metrics = OnceCell::new();
	let root_metrics = OnceCell::new();
	let parent_font = || *parent_metrics.get_or_init(|| lengths.metrics(parent));
	let root_font = || *root_metrics.get_or_init(|| lengths.metrics(root));
	let zoom = style.zoom();
	let root_bases = OnceCell::new();
	let vertical = lengths.root.is_none() && vertical(style.get(Property::WritingMode));
	let root_basis = || *root_bases.get_or_init(|| lengths.root_basis(zoom, vertical));
	let mut cx = lengths.context();
	let rezoom = zoom / parent.zoom();
	let parent_size = parent.font_size() * rezoom;
	cx.em = parent_size;
	cx.line_height = font_metrics::line_height(parent).map(|height| height * rezoom);
	if let Some((_, size)) = overlay.iter().find(|(p, _)| *p == Property::FontSize) {
		let mut size = size.clone();
		let basis = |_| root_basis();
		let mut units = Units::new(cx, 1.0, &reads, &parent_font, &root_font, &basis);
		compute_font_size(&mut size, &mut units);
		style.values.set(Property::FontSize, size);
	}
	cx.em = style.em();
	let metrics = OnceCell::new();
	if let Some((_, value)) = overlay.iter().find(|(p, _)| *p == Property::LineHeight) {
		let mut value = value.clone();
		let font = || *metrics.get_or_init(|| lengths.metrics(style));
		let basis =
			|rlh: bool| root_basis().with_current(lengths.root.is_none() && !rlh, cx.em, None);
		let units = Units::new(cx, 1.0, &reads, &font, &root_font, &basis);
		compute_line_height(&mut value, parent_size, &parent_font, &units);
		style.values.set(Property::LineHeight, value);
	}
	cx.line_height = font_metrics::line_height(style);
	let basis = |_| root_basis().with_current(lengths.root.is_none(), cx.em, cx.line_height);
	for (p, value) in overlay {
		if font_property(*p)
			|| matches!(*p, Property::Zoom | Property::FontSize | Property::LineHeight)
		{
			continue;
		}
		if unitless(value) {
			style.values.copy(*p, value);
		} else {
			let mut value = value.clone();
			let font = || *metrics.get_or_init(|| lengths.metrics(style));
			let root_font = if lengths.root.is_some() {
				&root_font as &dyn Fn() -> _
			} else {
				&font
			};
			absolutize(&mut value, &mut Units::new(cx, 1.0, &reads, &font, root_font, &basis));
			style.values.set(*p, value);
		}
	}
	style.length_reads = reads.get();
	style.reads_viewport |= style.length_reads.viewport;
}

/// Inputs shared by a cascade's computed lengths.
#[derive(Clone, Copy)]
pub(super) struct Lengths<'a> {
	pub(super) source:   LengthSource<'a>,
	pub(super) viewport: gfx::Size,
	/// `None` while cascading the document root itself.
	pub(super) root:     Option<&'a ComputedStyle>,
}

impl Lengths<'_> {
	fn font_from<'a>(self, get: impl Fn(Property) -> &'a Value) -> FontLengthMetrics {
		self
			.source
			.resolve(super::upright_zero(&get), || font_selection(get))
	}

	fn metrics(self, style: &ComputedStyle) -> FontLengthMetrics {
		self.font_from(|p| style.get(p))
	}

	fn root_basis(self, zoom: f32, vertical_writing: bool) -> RootBasis {
		self.root.map_or(
			RootBasis { em: 16.0 * zoom, line_height: None, vertical: vertical_writing },
			|root| {
				let rezoom = zoom / root.zoom();
				RootBasis {
					em:          root.font_size() * rezoom,
					line_height: font_metrics::line_height(root).map(|height| height * rezoom),
					vertical:    vertical(root.get(Property::WritingMode)),
				}
			},
		)
	}

	fn context(self) -> LengthContext {
		LengthContext {
			viewport_width: self.viewport.w,
			viewport_height: self.viewport.h,
			..LengthContext::default()
		}
	}
}

#[derive(Clone, Copy)]
struct RootBasis {
	em:          f32,
	line_height: Option<f32>,
	vertical:    bool,
}

impl RootBasis {
	const fn with_current(self, on_root: bool, em: f32, line_height: Option<f32>) -> Self {
		if on_root {
			Self { em, line_height, ..self }
		} else {
			self
		}
	}
}

const fn vertical(value: &Value) -> bool {
	matches!(
		value,
		Value::Keyword(Keyword::VerticalRl | Keyword::VerticalLr | Keyword::Tb | Keyword::TbRl)
	)
}

pub(super) const fn font_property(p: Property) -> bool {
	matches!(
		p,
		Property::FontFamily
			| Property::FontWeight
			| Property::FontStyle
			| Property::FontStretch
			| Property::FontOpticalSizing
			| Property::FontVariationSettings
			| Property::WritingMode
			| Property::TextOrientation
	)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LengthReads {
	pub(super) viewport: bool,
	pub(super) root:     bool,
	pub(super) font:     bool,
}

/// What [`absolutize`] converts lengths with.
struct Units<'a> {
	cx:          LengthContext,
	zoom:        f32,
	relative:    Option<RelativeUnits<'a>>,
	parent_line: Option<&'a dyn Fn() -> f32>,
}

#[derive(Clone, Copy)]
struct RelativeUnits<'a> {
	reads:   &'a Cell<LengthReads>,
	current: &'a dyn Fn() -> FontLengthMetrics,
	root:    &'a dyn Fn() -> FontLengthMetrics,
	/// The caller may use the initial basis for a cyclic `rlh` while still
	/// using the current root's size for `rem` in the same expression.
	basis:   &'a dyn Fn(bool) -> RootBasis,
}

impl css::Absolutize for Units<'_> {
	fn length(&mut self, l: &mut Length) {
		length(l, self);
	}

	fn image(&mut self, i: &mut Image) {
		image(i, self);
	}

	fn zoom(&self) -> f32 {
		self.zoom
	}
}

impl<'a> Units<'a> {
	const fn new(
		cx: LengthContext,
		zoom: f32,
		reads: &'a Cell<LengthReads>,
		current: &'a dyn Fn() -> FontLengthMetrics,
		root: &'a dyn Fn() -> FontLengthMetrics,
		basis: &'a dyn Fn(bool) -> RootBasis,
	) -> Self {
		Self {
			cx,
			zoom,
			relative: Some(RelativeUnits { reads, current, root, basis }),
			parent_line: None,
		}
	}

	/// Multiplies px by `zoom`, leaving relative units as they are.
	fn rescale(zoom: f32) -> Self {
		Self { cx: LengthContext::default(), zoom, relative: None, parent_line: None }
	}
}

fn compute_font_size(size: &mut Value, units: &mut Units<'_>) {
	match size {
		Value::Length(l) => {
			units.cx.percent_base = units.cx.em;
			length(l, units);
			*l = Length::Px(l.resolve(&units.cx));
		},
		Value::Keyword(k) => {
			if let Some(px) = font_size_keyword(*k, units.cx.em, units.zoom) {
				*size = Value::Length(Length::Px(px));
			}
		},
		_ => {},
	}
}

fn compute_line_height(
	value: &mut Value,
	parent_size: f32,
	parent_font: &dyn Fn() -> FontLengthMetrics,
	units: &Units<'_>,
) {
	if let Value::Length(l) = value {
		// Substitute only the cyclic `lh` basis. The other relative units,
		// including `em`, still read this element's font.
		let normal = || {
			units.cx.line_height.unwrap_or_else(|| {
				Length::Lh(1.0).resolve_with(
					&LengthContext { em: parent_size, ..LengthContext::default() },
					parent_font,
					FontLengthMetrics::default,
				)
			})
		};
		let mut units = Units {
			cx:          LengthContext { percent_base: units.cx.em, ..units.cx },
			zoom:        units.zoom,
			relative:    units.relative,
			parent_line: Some(&normal),
		};
		length(l, &mut units);
		*l = Length::Px(l.resolve(&units.cx));
	}
}

/// Multiplies the px lengths throughout `value` by `zoom` (relative units
/// stay): the animation sampler zooms declared keyframes with it.
pub fn zoom_lengths(value: &mut Value, zoom: f32) {
	if zoom != 1.0 {
		absolutize(value, &mut Units::rescale(zoom));
	}
}

/// The blockified `display` of a flex/grid item or out-of-flow box.
pub(super) const fn blockified(display: Keyword) -> Keyword {
	match display {
		Keyword::Inline
		| Keyword::InlineBlock
		| Keyword::TableRow
		| Keyword::TableCell
		| Keyword::TableRowGroup
		| Keyword::TableHeaderGroup => Keyword::Block,
		Keyword::InlineFlex => Keyword::Flex,
		Keyword::InlineGrid => Keyword::Grid,
		Keyword::WebkitInlineBox => Keyword::WebkitBox,
		other => other,
	}
}

/// `bolder` / `lighter` relative to the parent's weight (CSS Fonts 4 table).
fn relative_weight(parent: f32, bolder: bool) -> f32 {
	if bolder {
		if parent < 350.0 {
			400.0
		} else if parent < 550.0 {
			700.0
		} else {
			parent.max(900.0)
		}
	} else if parent < 550.0 {
		100.0_f32.min(parent)
	} else if parent < 750.0 {
		400.0
	} else {
		700.0
	}
}

/// Converts contextual lengths (also inside `calc()`) to px throughout a
/// value; percentages stay.
fn absolutize(value: &mut Value, cx: &mut Units) {
	match value {
		Value::Length(l) | Value::Remembered(Some(l)) => length(l, cx),
		Value::LengthPair(list) => list.iter_mut().for_each(|l| length(l, cx)),
		Value::Native(native) => native.absolutize(cx),
		Value::Radius(h, v) => {
			length(h, cx);
			length(v, cx);
		},
		Value::Position(p) => {
			length(&mut p.x, cx);
			length(&mut p.y, cx);
		},
		Value::Positions(list) => {
			for p in list.iter_mut() {
				length(&mut p.x, cx);
				length(&mut p.y, cx);
			}
		},
		Value::Sizes(list) => {
			for size in list.iter_mut() {
				if let BgSize::Explicit(w, h) = size {
					w.iter_mut().chain(h.iter_mut()).for_each(|l| length(l, cx));
				}
			}
		},
		Value::Shadows(list) => list.iter_mut().for_each(|s| shadow(s, cx)),
		Value::Transforms(list) => list.absolutize(cx.zoom, |l| length(l, cx)),
		Value::Filters(list) => {
			for f in list {
				match f {
					FilterFn::Blur(l) => length(l, cx),
					FilterFn::Registered { args, .. } => self::args(args, cx),
					FilterFn::DropShadow(s) => shadow(s, cx),
					_ => {},
				}
			}
		},
		Value::GridTracks(list) => list.tracks.iter_mut().for_each(|t| track(t, cx)),
		Value::Dashes(list) => list.iter_mut().for_each(|l| length(l, cx)),
		Value::ClipPath(clip) => {
			let shape_radius = |radius: &mut ShapeRadius, cx: &mut Units<'_>| {
				if let ShapeRadius::Length(l) = radius {
					length(l, cx);
				}
			};
			match clip.shape.as_mut() {
				Some(ClipShape::Inset(rect)) => {
					for l in [&mut rect.top, &mut rect.right, &mut rect.bottom, &mut rect.left] {
						length(l, cx);
					}
					for (h, v) in &mut rect.radii {
						length(h, cx);
						length(v, cx);
					}
				},
				Some(ClipShape::Circle(radius, position)) => {
					shape_radius(radius, cx);
					length(&mut position.x, cx);
					length(&mut position.y, cx);
				},
				Some(ClipShape::Ellipse(rx, ry, position)) => {
					shape_radius(rx, cx);
					shape_radius(ry, cx);
					length(&mut position.x, cx);
					length(&mut position.y, cx);
				},
				Some(ClipShape::Polygon(_, points)) => {
					for (x, y) in points {
						length(x, cx);
						length(y, cx);
					}
				},
				Some(ClipShape::Path(..)) | None => {},
			}
		},
		Value::Images(list) => list.iter_mut().for_each(|image| self::image(image, cx)),
		Value::Ranges(list) => list
			.iter_mut()
			.flatten()
			.flatten()
			.for_each(|l| length(l, cx)),
		_ => {},
	}
}

/// Absolutizes one length.
fn length(l: &mut Length, units: &mut Units<'_>) {
	match l {
		Length::Px(v) => *v *= units.zoom,
		Length::Percent(_) => {},
		Length::Calc(_) => {
			let Length::Calc(boxed) = std::mem::replace(l, Length::ZERO) else {
				return;
			};
			let mut tree = boxed.into_inner();
			calc(&mut tree, units);
			*l = match tree.simplify() {
				Calc::Leaf(leaf) => leaf,
				Calc::Number(n) => Length::Px(n),
				other => Length::Calc(css::CssBox::new(other)),
			};
		},
		_ => {
			let Some(relative) = units.relative else {
				return;
			};
			let mut reads = relative.reads.get();
			reads.viewport |= matches!(
				l,
				Length::Vw(_)
					| Length::Vh(_)
					| Length::Vmin(_)
					| Length::Vmax(_)
					| Length::Vi(_)
					| Length::Vb(_)
			);
			let reads_root =
				matches!(l, Length::Rem(_) | Length::Rlh(_) | Length::Vi(_) | Length::Vb(_));
			reads.root |= reads_root;
			reads.font |= matches!(
				l,
				Length::Ch(_) | Length::Ex(_) | Length::Cap(_) | Length::Ic(_) | Length::Lh(_)
			);
			relative.reads.set(reads);
			let mut cx = units.cx;
			if reads_root {
				let root = (relative.basis)(matches!(l, Length::Rlh(_)));
				cx.rem = root.em;
				cx.root_line_height = root.line_height;
				cx.viewport_vertical = root.vertical;
			}
			if matches!(l, Length::Lh(_))
				&& let Some(parent_line) = units.parent_line
			{
				cx.line_height = Some(parent_line());
			}
			let root = || {
				relative.reads.update(|mut reads| {
					reads.font = true;
					reads
				});
				(relative.root)()
			};
			*l = Length::Px(l.resolve_with(&cx, relative.current, root));
		},
	}
}

/// Absolutizes the leaves of a calc tree.
fn calc(tree: &mut Calc, cx: &mut Units) {
	match tree {
		Calc::Leaf(l) => length(l, cx),
		Calc::Number(_) => {},
		Calc::Sum(a, b) | Calc::Difference(a, b) | Calc::Product(a, b) | Calc::Quotient(a, b) => {
			calc(a, cx);
			calc(b, cx);
		},
		Calc::Min(items) | Calc::Max(items) => items.iter_mut().for_each(|c| calc(c, cx)),
	}
}

/// Absolutizes a shadow.
fn shadow(s: &mut Shadow, cx: &mut Units) {
	for l in [&mut s.x, &mut s.y, &mut s.blur, &mut s.spread] {
		length(l, cx);
	}
}

/// Absolutizes a grid track size.
fn track(t: &mut TrackSize, cx: &mut Units) {
	match t {
		TrackSize::Length(l) | TrackSize::FitContent(l) => length(l, cx),
		TrackSize::MinMax(a, b) => {
			track(a, cx);
			track(b, cx);
		},
		_ => {},
	}
}

/// Absolutizes gradient geometry.
fn image(image: &mut Image, cx: &mut Units) {
	match image {
		Image::Linear(g) => g
			.stops
			.iter_mut()
			.filter_map(|s| s.position.as_mut())
			.for_each(|l| length(l, cx)),
		Image::Radial(g) => {
			match &mut g.size {
				RadialSize::Circle(r) => length(r, cx),
				RadialSize::Ellipse(a, b) => {
					length(a, cx);
					length(b, cx);
				},
				_ => {},
			}
			length(&mut g.position.x, cx);
			length(&mut g.position.y, cx);
			g.stops
				.iter_mut()
				.filter_map(|s| s.position.as_mut())
				.for_each(|l| length(l, cx));
		},
		Image::Conic(g) => {
			length(&mut g.position.x, cx);
			length(&mut g.position.y, cx);
		},
		Image::Registered { args, .. } | Image::Paint { args, .. } => self::args(args, cx),
		Image::None | Image::Url(_) => {},
	}
}

/// Absolutizes a registered function's arguments, copying them only when
/// one has a length.
fn args(args: &mut css::CssShared<Value>, cx: &mut Units) {
	let plain = |a: &Value| matches!(a, Value::Number(_) | Value::Color(_) | Value::Keyword(_));
	if !args.iter().all(plain) {
		for a in args.iter_mut() {
			absolutize(a, cx);
		}
	}
}
