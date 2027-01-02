//! Stylesheet registry and the rule index.

use std::{
	borrow::{Borrow, Cow},
	cell::{Cell, OnceCell, RefCell},
	path::{Component, Path, PathBuf},
	rc::Rc,
};

use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};

use super::{
	Longhands, Styles,
	cascade::WORDS,
	conditions::{
		ActiveScopes, Conditions, Context, Contexts, Groups, ScopeId, ScopeMask, host_attribute,
	},
	has_longhand,
	matching::{
		AncestorFilter, Bloom, BloomValues, BucketKey, CompiledSelector, Filing, with_attribute_text,
	},
};
use crate::{
	Atom, AttrValue, Document, ElementState, NodeId, Tag,
	css::{self, DeclValue, Declaration, MediaQuery, Property, PseudoElement, Value},
};

/// The built-in user-agent stylesheet.
const UA: Sheet = crate::sheet!("ua.css");

/// A compiled stylesheet from [`sheet!`](crate::sheet!) (file)
/// or [`css!`](crate::css!) (inline). Register it with [`Document::add_style`].
#[derive(Clone, Copy, Debug)]
pub struct Sheet {
	/// Its name in the cascade, as `css` and devtools show it.
	pub name:     &'static str,
	/// The CSS; without comments in shipping builds ([`sheet!`](crate::sheet!)).
	pub css:      &'static str,
	/// The Rust file that included `css` (`file!()`, relative to the
	/// workspace root) and the CSS file's path relative to that file's
	/// directory; `None` for inline sheets and in shipping builds.
	pub include:  Option<(&'static str, &'static str)>,
	/// The compiled tree shared by every document using this sheet.
	#[doc(hidden)]
	pub compiled: &'static css::Stylesheet,
}

// The tree is derived from the source, not a separate part of sheet identity.
impl PartialEq for Sheet {
	fn eq(&self, other: &Self) -> bool {
		self.name == other.name && self.css == other.css && self.include == other.include
	}
}

impl Eq for Sheet {}

impl Sheet {
	/// The CSS file relative to the workspace root, such as
	/// `lib/theme-geist/styles/shell.css`.
	#[must_use]
	pub fn file(&self) -> Option<PathBuf> {
		let (rust, css) = self.include?;
		let mut file = PathBuf::new();
		for part in Path::new(rust).parent()?.join(css).components() {
			match part {
				Component::ParentDir
					if matches!(file.components().next_back(), Some(Component::Normal(_))) =>
				{
					file.pop();
				},
				Component::CurDir => {},
				part => file.push(part),
			}
		}
		Some(file)
	}
}

/// Compiles a CSS file relative to the invoking Rust file into a const
/// [`Sheet`].
///
/// Its cascade name defaults to the filename; pass a name first to override
/// it. Like [`css!`](crate::css!), this emits typed rules and declarations.
/// The embedded text is for inspection and reload, not runtime parsing.
///
/// Checks CSS syntax, local custom properties and fallbacks at build time.
/// Other sheets and inline styles can supply variables at runtime. Sheets
/// using plugin syntax opt in after the path: `rail` for kit scroll rails,
/// `effects` for native effects, `image = "name"` or `filter = "name"` for
/// an app's own functions. Register the corresponding plugins before use.
///
/// Shipping builds (`cfg(stencil_shipping)`, or stencil-ui's `strip-css`
/// feature) embed it without comments ([`css::uncomment`]) and without its
/// source file. Developer builds embed it verbatim: devtools finds a sheet's
/// file by its text to save edits there, and `css reload` swaps in only the
/// files whose text differs from the build's. stencil-ui decides which when
/// it compiles, so the caller's expansion carries no cfg of its own.
///
/// # Example
///
/// ```ignore
/// ui.add_style(sheet!("style.css"));
/// const SHELL: Sheet = sheet!("app-shell.css", "../../styles/shell.css");
/// ```
#[macro_export]
macro_rules! sheet {
	($($args:tt)*) => {
		$crate::__private::sheet_impl!($crate; $($args)*)
	};
}

/// Compiles inline CSS to a const [`Sheet`]. Documents share its selectors
/// and declarations. Variables, color schemes and plugin values still resolve
/// against the document.
///
/// Write CSS directly or use a string literal for syntax Rust cannot tokenize
/// (e.g. `1em`, single-quoted strings or CSS escapes).
///
/// The cascade name defaults to the Rust filename with a `.css` extension
/// (`main.rs` → `main.css`). Distinguish multiple sheets in one file with
/// `css! { "title.css" => .title { … } }` or `css!("title.css", "…")`.
/// The string form accepts the same native extensions as [`sheet!`](crate::sheet!)
/// after the source. Inline sheets have no file for
/// `css reload`. Shipping builds strip comments from the inspection text.
///
/// ```
/// use stencil_ui::{Document, Sheet, css};
///
/// const TITLE: Sheet = css!("title.css", ".title { font-size: 1.2em }");
/// let mut ui = Document::new();
/// ui.add_style(css! {
/// 	 body { margin: 0; }
/// 	 .nav .item { padding: 8px; }
/// });
/// ui.add_style(TITLE);
/// ```
///
/// ```compile_fail
/// use stencil_ui::{Sheet, css};
/// const BAD: Sheet = css!("bad.css", ".title { opacity: opaque }");
/// ```
#[macro_export]
macro_rules! css {
	($($args:tt)*) => {
		$crate::__private::css_impl!($crate; $($args)*)
	};
}

/// Developer builds retain the original text and any reload path.
#[cfg(not(any(stencil_shipping, feature = "strip-css")))]
#[doc(hidden)]
#[macro_export]
macro_rules! __sheet {
	($name:literal, $src:expr, $include:expr, $compiled:expr) => {
		$crate::Sheet { name: $name, css: $src, include: $include, compiled: $compiled }
	};
}

/// Shipping builds embed neither comments nor reload paths.
#[cfg(any(stencil_shipping, feature = "strip-css"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __sheet {
	($name:literal, $src:expr, $include:expr, $compiled:expr) => {
		$crate::Sheet {
			name:     $name,
			css:      const {
				const SRC: &str = $src;
				const CSS: [u8; $crate::css::uncommented_len(SRC)] = $crate::css::uncomment(SRC);
				match ::core::str::from_utf8(&CSS) {
					Ok(css) => css,
					Err(_) => panic!("uncommented CSS is not UTF-8"),
				}
			},
			include:  ::core::option::Option::None,
			compiled: $compiled,
		}
	};
}

/// The attribute a scoped sheet's root carries: rules of
/// [`Document::replace_scoped_sheet`] match only strict descendants of an
/// element whose `data-scope` equals the sheet's scope (TSP program sheets).
pub const SCOPE_ATTR: &str = "data-scope";

/// The cascade origin a stylesheet's rules belong to
/// ([`Document::replace_sheet_in`]).
///
/// Normal declarations rank user agent < user < author (< inline style);
/// `!important` ones reverse that: author < override < inline < user < user
/// agent. Within an origin, cascade layers (`@layer`) rank in the order they
/// were first declared, sublayers before their parent's own rules and
/// unlayered rules last; `!important` declarations rank the layers in
/// reverse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SheetOrigin {
	/// The user agent's defaults: the built-in `ua.css`.
	UserAgent,
	/// A user's preferences: below every author rule, except that their
	/// `!important` declarations beat the author's and inline ones.
	User,
	/// The app's sheets ([`Document::add_sheet`]).
	Author,
	/// A user's restyling of the app, such as a theme: every declaration
	/// counts as `!important` and beats every author rule (author
	/// `!important` and normal inline styles included); only inline
	/// `!important` and user `!important` beat it.
	Override,
}

/// Rank bits below the origin: the layer position.
const LAYER_BITS: u32 = 24;
/// The layer position of unlayered rules, above every layer's.
const UNLAYERED: u32 = (1 << LAYER_BITS) - 1;

impl SheetOrigin {
	/// Its place in the normal-declaration order. An override declares
	/// nothing normal; its `!important` declarations, walked in reverse,
	/// come right after the author's.
	const fn level(self) -> u32 {
		match self {
			Self::UserAgent => 0,
			Self::User => 1,
			Self::Override => 2,
			Self::Author => 3,
		}
	}

	/// Whether its `!important` declarations beat inline `!important` ones.
	pub(super) const fn above_inline(self) -> bool {
		matches!(self, Self::UserAgent | Self::User)
	}

	/// The cascade rank of its rules in layer position `layer` (`None`:
	/// unlayered), ascending for normal declarations.
	const fn rank(self, layer: Option<u32>) -> u32 {
		let position = match layer {
			Some(p) => p,
			None => UNLAYERED,
		};
		(self.level() << LAYER_BITS) | position
	}
}

/// Where inline `!important` declarations sit among rule ranks walked
/// highest-`!important`-first ([`Cascade::setting`](super::Cascade::setting)):
/// rules sort by `2 * rank`, inline between the user's and the override's.
#[cfg(feature = "inspect")]
pub(super) const INLINE_IMPORTANT: u64 = 2 * SheetOrigin::Override.rank(Some(0)) as u64 - 1;

/// Whether rank `rank` is an author or override rule's: presentational hints
/// rank below those and above the user agent's and user's.
#[cfg(feature = "inspect")]
pub(super) const fn above_hints(rank: u32) -> bool {
	rank >> LAYER_BITS >= SheetOrigin::Override.level()
}

/// One style rule, compiled for matching.
#[derive(Debug)]
pub(super) struct Rule {
	/// Compiled selector list.
	pub selectors:  Box<[CompiledSelector]>,
	/// The selector list as parsed (nested rules' `&` resolved), parallel to
	/// `selectors`: what [`Document::cascade`] shows.
	pub source:     css::CssList<css::Selector>,
	/// Materialized at registration for runtime CSS, on demand for compiled
	/// sheets.
	parsed:         OnceCell<Parsed>,
	/// Immutable declarations, shared until this rule first matches.
	compiled:       Option<&'static [Declaration]>,
	/// What its declarations declare is in [`Styles`] ([`note`]): from
	/// registration, or a compiled sheet's rule's first match.
	noted:          Cell<bool>,
	/// Enclosing `@media` condition.
	pub media:      Option<MediaQuery>,
	pub starting:   bool,
	/// Its sheet's [`SheetRecord::program`].
	program:        Option<ScopeId>,
	pub conditions: Option<Rc<Conditions>>,
	/// Origin.
	pub origin:     SheetOrigin,
	/// Its cascade layer: an index into its sheet's
	/// [`SheetRecord::layers`] (`None`: unlayered).
	pub layer:      Option<u32>,
	/// Cascade rank: origin, then layer position ([`SheetOrigin::rank`]);
	/// [`order_layers`] updates it when layers come or go.
	pub rank:       Cell<u32>,
	/// The sheet's cascade slot ([`SheetRecord::slot`]).
	pub sheet:      u32,
	/// Source line within the sheet.
	pub line:       u32,
	/// Column tie-break.
	pub column:     u32,
}

/// A rule's parsed declarations.
#[derive(Debug)]
struct Parsed {
	/// In source order.
	declarations: css::CssList<Declaration>,
	/// One declares `content` (or `all`).
	has_content:  bool,
	/// One declares a custom property (`--*`).
	has_custom:   bool,
	/// Hash filter of custom property names referenced via `var()` in any
	/// unresolved declaration of this rule (same bit mapping as [`VarMask`]).
	var_reads:    u64,
	/// Longhands these declarations could set, including shorthands and `all`.
	properties:   Longhands,
	/// Typed inline patches beaten by an important declaration.
	blocked:      u8,
}

impl Parsed {
	/// `declarations` of a rule of `origin` (an override's all count as
	/// `!important`).
	fn new(mut declarations: css::CssList<Declaration>, origin: SheetOrigin) -> Self {
		declarations.bind_extensions();
		if origin == SheetOrigin::Override {
			for d in &mut declarations {
				d.important = true;
			}
		}
		let has_content = declarations
			.iter()
			.any(|d| matches!(d.property, Property::Content | Property::All));
		let mut has_custom = false;
		let mut var_reads = 0u64;
		let mut properties = [0; WORDS];
		let mut blocked = 0;
		for declaration in &declarations {
			note_property(&mut properties, declaration.property);
			blocked |= super::cascade::blocks_patch(declaration);
			match &declaration.value {
				DeclValue::Custom { .. } => has_custom = true,
				DeclValue::Unresolved(raw) => var_reads |= super::VarMask::of_raw(raw),
				DeclValue::Bound(_) => var_reads = u64::MAX,
				DeclValue::Value(_) => {},
			}
		}
		Self { declarations, has_content, has_custom, var_reads, properties, blocked }
	}
}

/// Adds every longhand `property` could declare without resolving its value.
fn note_property(properties: &mut Longhands, property: Property) {
	if property == Property::All {
		properties.fill(u64::MAX);
	} else if property.is_shorthand() {
		for &p in property.longhands() {
			note_property(properties, p);
		}
	} else if property != Property::Custom {
		let i = property.index();
		properties[i / 64] |= 1 << (i % 64);
	}
}

impl Rule {
	/// Which selectors of an already matched rule the inspector should
	/// highlight.
	#[cfg(feature = "inspect")]
	pub(super) fn matching_selectors(
		&self,
		doc: &Document,
		node: NodeId,
		pseudo: Option<PseudoElement>,
	) -> Vec<bool> {
		let mut contexts = Contexts::default();
		let active = OnceCell::new();
		self
			.selectors
			.iter()
			.zip(&self.source)
			.map(|(selector, source)| {
				if selector.pseudo_element != pseudo || selector.never_matches() {
					return false;
				}
				let test = if self
					.conditions
					.as_ref()
					.is_some_and(|group| group.contextual(source))
				{
					SubjectTest::Contextual
				} else {
					SubjectTest::Candidate { proven: false }
				};
				self
					.match_selector(doc, node, selector, test, |group| {
						let active = active.get_or_init(|| doc.styles.index.active_scopes(doc, node));
						contexts.get(doc, node, active, group, selector.exposes_part())
					})
					.is_some()
			})
			.collect()
	}

	fn match_selector(
		&self,
		doc: &Document,
		node: NodeId,
		selector: &CompiledSelector,
		test: SubjectTest,
		context: impl FnOnce(&Conditions) -> Option<Context>,
	) -> Option<u32> {
		if let SubjectTest::Candidate { proven } = test
			&& !selector.matches_candidate(doc, node, proven)
		{
			return None;
		}
		let Some(group) = &self.conditions else {
			return Some(u32::MAX);
		};
		let cx = context(group)?;
		if matches!(test, SubjectTest::Contextual)
			&& !selector.matches_in_scope(doc, node, cx.root, cx.host)
		{
			return None;
		}
		Some(cx.hops)
	}

	/// From a scoped sheet ([`Document::replace_scoped_sheet`]): what its
	/// `var()` declarations resolve to, and what its custom properties give
	/// other rules', is checked again ([`confinement_allows`]).
	pub(super) const fn confined(&self) -> bool {
		self.program.is_some()
	}

	/// The rule's declarations in source order, constructed at most once.
	pub(super) fn declarations(&self) -> &[Declaration] {
		&self.parsed().declarations
	}

	/// Whether it overrides any typed write in `patched`.
	pub(super) fn blocks_patch(&self, patched: u8) -> bool {
		self.parsed().blocked & patched != 0
	}

	/// Whether it declares `content` (or `all`).
	pub(super) fn has_content(&self) -> bool {
		self.parsed().has_content
	}

	/// Whether it declares any custom property (`--*`).
	pub(super) fn has_custom(&self) -> bool {
		self.parsed().has_custom
	}

	/// Bitmask of custom property names referenced via `var()` in unresolved
	/// declarations of this rule.
	pub(super) fn var_reads(&self) -> u64 {
		self.parsed().var_reads
	}

	/// [`Self::declarations`] and what follows from them.
	fn parsed(&self) -> &Parsed {
		self.parsed.get_or_init(|| {
			let declarations = self
				.compiled
				.expect("uninitialized rules have static declarations");
			Parsed::new(css::CssList::Static(declarations), self.origin)
		})
	}

	/// The cascade sort key below specificity: the sheet's slot, then the
	/// rule's place in it (layers rank above specificity, [`Self::rank`]).
	pub(super) const fn position(&self) -> (u32, u32, u32) {
		(self.sheet, self.line, self.column)
	}
}

/// A rule that matched an element (or one of its pseudo-elements).
#[derive(Clone, Debug)]
pub(super) struct Matched {
	/// The rule.
	pub rule:        Rc<Rule>,
	/// Highest specificity among the rule's matching selectors.
	pub specificity: u32,
	/// Fewer hops to an enclosing scope beat a more distant rule.
	proximity:       u32,
	/// Pseudo-element the rule styles.
	pub pseudo:      Option<PseudoElement>,
	/// Where the rule first matched while collecting, so equal cascade keys
	/// keep discovery order (saturates past `u16::MAX` matches).
	seq:             u16,
}

impl Matched {
	/// Cascade order key (ascending priority for normal declarations).
	fn key(&self) -> (u32, u32, u32, (u32, u32, u32)) {
		(self.rule.rank.get(), self.specificity, u32::MAX - self.proximity, self.rule.position())
	}
}

impl PartialEq for Matched {
	fn eq(&self, other: &Self) -> bool {
		Rc::ptr_eq(&self.rule, &other.rule)
			&& self.specificity == other.specificity
			&& self.proximity == other.proximity
			&& self.pseudo == other.pseudo
	}
}

/// What remains of selector matching after the bucket and state checks.
#[derive(Clone, Copy, Debug)]
enum SubjectTest {
	Trivial,
	Candidate { proven: bool },
	Contextual,
}

impl SubjectTest {
	const fn new(proven: bool, trivial: bool, contextual: bool) -> Self {
		if trivial {
			Self::Trivial
		} else if contextual {
			Self::Contextual
		} else {
			Self::Candidate { proven }
		}
	}
}

#[cfg(test)]
thread_local! {
	/// Index entries tested against an element on this thread.
	pub(super) static ENTRIES_TESTED: Cell<usize> = const { Cell::new(0) };
}

/// An index entry: a rule and which of its selectors is filed here.
#[derive(Debug)]
struct Entry {
	/// The selector's ancestor features, kept here so the entries an
	/// element's ancestors rule out are skipped without reading the rule.
	filter:   AncestorFilter,
	/// The rule.
	rule:     Rc<Rule>,
	/// Index into both selector lists. Nested rules can expand past 64K;
	/// `u32` still fits alongside `state` and `test` in one 64-bit word.
	selector: u32,
	/// Required state of the subject.
	state:    ElementState,
	test:     SubjectTest,
}

impl Entry {
	fn selector(&self) -> &CompiledSelector {
		&self.rule.selectors[self.selector as usize]
	}

	/// The resize walk passes no media environment: entering and leaving rules
	/// both invalidate their subjects.
	///
	/// Scope eligibility is checked per [`Bucket`] group before calling this.
	#[inline]
	#[expect(clippy::too_many_arguments, reason = "hot path avoids re-indexing doc.nodes[node]")]
	fn proximity(
		&self,
		doc: &Document,
		node: NodeId,
		state: ElementState,
		bloom: &Bloom,
		active: &ActiveScopes,
		contexts: &mut Contexts<'_>,
		env: Option<&css::MediaEnv>,
	) -> Option<u32> {
		#[cfg(test)]
		ENTRIES_TESTED.update(|tested| tested + 1);
		if !state.contains(self.state) || !self.filter.admits(bloom) {
			return None;
		}
		if let Some(env) = env
			&& let Some(media) = &self.rule.media
			&& !media.matches(env)
		{
			return None;
		}
		let selector = self.selector();
		self
			.rule
			.match_selector(doc, node, selector, self.test, |group| {
				contexts.get(doc, node, active, group, selector.exposes_part())
			})
	}
}

/// The registration boundary follows a slot across editor replacement and
/// disk reload. Program sheets are untrusted; their transform must run again.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Binding {
	Document,
	Component(&'static str, &'static str),
	Program(Box<str>),
}
impl Binding {
	fn component(&self) -> Option<&'static str> {
		match self {
			Self::Component(name, _) => Some(*name),
			_ => None,
		}
	}

	fn parse(&self, name: &str, source: &str) -> (css::Stylesheet, Vec<css::ParseError>) {
		let (mut sheet, mut errors) = css::parse_stylesheet(source, name);
		if let Self::Program(scope) = self {
			confine(&mut sheet, name, scope, &mut errors);
		}
		(sheet, errors)
	}
}

/// A sheet's `@keyframes` block as registered.
#[derive(Debug)]
pub(crate) struct SheetKeyframes {
	/// The block.
	pub block:    css::Keyframes,
	/// From a scoped sheet ([`Document::replace_scoped_sheet`]), as
	/// [`Rule::confined`]: what its `var()` declarations resolve to is
	/// checked again ([`confinement_allows`]).
	pub confined: bool,
}

/// An author sheet's registration: the rules it filed and the `@keyframes`
/// names it was the first to define, so `css` can drop or replace it.
#[derive(Debug)]
pub(super) struct SheetRecord {
	/// File name, as passed to [`Document::add_sheet`].
	pub name:      Box<str>,
	/// The file [`Document::reload_sheets`] reads it from again.
	pub file:      Option<PathBuf>,
	/// Cascade slot: registration order, kept by [`Document::replace_sheet`].
	pub slot:      u32,
	/// Origin of its rules.
	pub origin:    SheetOrigin,
	/// The cascade layers it declares, in order ([`css::Stylesheet::layers`]).
	pub layers:    css::CssList<css::Layer>,
	/// The text it was parsed from (before a scoped sheet's confinement); a
	/// compiled sheet's is the binary's own.
	pub source:    Cow<'static, str>,
	binding:       Binding,
	/// A scoped sheet's scope ([`Binding::Program`]), held until the sheet
	/// goes: its rules are filed under it, so elements outside skip them.
	pub program:   Option<ScopeId>,
	/// Whether parsing produced zero errors (enables no-op skip on repeat
	/// [`Document::replace_sheet`] / [`Document::replace_scoped_sheet`]).
	clean:         bool,
	/// The rules it registered.
	pub rules:     Vec<Rc<Rule>>,
	/// `@keyframes` defined here, including definitions shadowed by a later
	/// sheet.
	pub keyframes: Vec<Rc<SheetKeyframes>>,
}

impl SheetRecord {
	pub(super) fn component_key(&self) -> Option<(&'static str, &'static str)> {
		match &self.binding {
			Binding::Component(host, file) => Some((*host, *file)),
			_ => None,
		}
	}
}

/// A registered stylesheet as [`Document::sheets`] lists it: what the
/// `css` control command reports and devtools' Sources and Styles show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SheetInfo<'a> {
	/// File name, as passed to [`Document::add_sheet`] (`ua.css` for the
	/// user-agent sheet).
	pub name:       &'a str,
	/// Rules it filed.
	pub rules:      usize,
	/// The text it was parsed from: rule lines and columns point into it.
	pub source:     &'a str,
	/// The file `css reload` reads it from again: a compiled sheet's
	/// ([`Sheet::file`], relative to the workspace root) or the one `css NAME
	/// PATH` loaded.
	pub file:       Option<&'a Path>,
	/// The built-in user-agent sheet.
	pub user_agent: bool,
}

pub(super) type SheetReader = Box<dyn Fn(&Path) -> Option<String>>;

/// A sheet [`Document::reload_sheets`] found changed on disk or could not
/// read.
#[derive(Debug)]
pub struct Reload<E> {
	/// The sheet's name.
	pub name:    String,
	/// The file it was read from.
	pub file:    PathBuf,
	/// The parse errors of the new text (invalid rules are dropped, the
	/// rest applies), or why reading failed (the sheet stays as it was).
	pub outcome: Result<Vec<css::ParseError>, E>,
}

/// Selectors filed under one key. Pending-style probes repeatedly ask the
/// same longhand of the same few buckets (e.g. text effects on plain rows).
/// Remember just that answer; filing a rule never needs to construct its body.
///
/// Scoped entries are grouped by their [`ScopeMask`] behind `scoped_union` so
/// elements outside those scopes skip them in O(1) without per-entry checks.
#[derive(Debug, Default)]
struct Bucket {
	unscoped:      Vec<Entry>,
	scoped:        Vec<(ScopeMask, Vec<Entry>)>,
	scoped_union:  ScopeMask,
	last_property: Cell<Option<(Property, bool)>>,
}

impl Bucket {
	fn push(&mut self, scopes: ScopeMask, entry: Entry) {
		self.last_property.set(None);
		if scopes.is_empty() {
			self.unscoped.push(entry);
		} else {
			self.scoped_union = self.scoped_union.union(scopes);
			if let Some((_, entries)) = self.scoped.iter_mut().find(|(m, _)| *m == scopes) {
				entries.push(entry);
			} else {
				self.scoped.push((scopes, vec![entry]));
			}
		}
	}

	/// Returns whether any entries were removed.
	fn retain(&mut self, keep: &mut impl FnMut(&Entry) -> bool) -> bool {
		let before = self.unscoped.len();
		self.unscoped.retain(&mut *keep);
		let mut removed = self.unscoped.len() != before;
		if !self.scoped.is_empty() {
			let mut scoped_removed = false;
			for (_, entries) in &mut self.scoped {
				let before = entries.len();
				entries.retain(&mut *keep);
				scoped_removed |= entries.len() != before;
			}
			if scoped_removed {
				self.scoped.retain(|(_, entries)| !entries.is_empty());
				self.scoped_union = self
					.scoped
					.iter()
					.fold(ScopeMask::EMPTY, |acc, &(mask, _)| acc.union(mask));
				removed = true;
			}
		}
		if removed {
			self.last_property.set(None);
		}
		removed
	}

	const fn is_empty(&self) -> bool {
		self.unscoped.is_empty() && self.scoped.is_empty()
	}

	#[inline]
	fn each_matching(&self, active: &ActiveScopes, mut visit: impl FnMut(&Entry)) {
		for entry in &self.unscoped {
			visit(entry);
		}
		if active.overlaps(self.scoped_union) {
			for (mask, entries) in &self.scoped {
				if active.contains(*mask) {
					for entry in entries {
						visit(entry);
					}
				}
			}
		}
	}

	#[inline]
	fn any_matching(&self, active: &ActiveScopes, mut test: impl FnMut(&Entry) -> bool) -> bool {
		if self.unscoped.iter().any(&mut test) {
			return true;
		}
		if active.overlaps(self.scoped_union) {
			for (mask, entries) in &self.scoped {
				if active.contains(*mask) && entries.iter().any(&mut test) {
					return true;
				}
			}
		}
		false
	}

	fn may_declare(&self, property: Property) -> bool {
		if let Some((cached, found)) = self.last_property.get()
			&& cached == property
		{
			return found;
		}
		let declares = |entry: &Entry| {
			entry.selector().pseudo_element.is_none()
				&& has_longhand(&entry.rule.parsed().properties, property)
		};
		let found = self.unscoped.iter().any(declares)
			|| self
				.scoped
				.iter()
				.flat_map(|(_, entries)| entries)
				.any(declares);
		self.last_property.set(Some((property, found)));
		found
	}
}

/// Entries filed by the features of one element ([`BucketKey`]).
#[derive(Debug, Default)]
struct Buckets {
	/// By `#id`.
	ids:     HashMap<Box<str>, Bucket>,
	/// By `.class`.
	classes: HashMap<Atom, Bucket>,
	/// By type selector.
	tags:    HashMap<Tag, Bucket>,
	/// By attribute name, then exact value (`[name=value]`).
	values:  HashMap<Atom, HashMap<Box<str>, Bucket>>,
	/// By attribute name.
	attrs:   HashMap<Atom, Bucket>,
	/// `:root`.
	root:    Bucket,
}

impl Buckets {
	/// Files `entry` under `key` with required scope mask `scopes`.
	fn file(&mut self, key: BucketKey, scopes: ScopeMask, entry: Entry) {
		match key {
			BucketKey::Root => self.root.push(scopes, entry),
			BucketKey::Id(id) => self.ids.entry(id).or_default().push(scopes, entry),
			BucketKey::Class(class) => self.classes.entry(class).or_default().push(scopes, entry),
			BucketKey::Tag(tag) => self.tags.entry(tag).or_default().push(scopes, entry),
			BucketKey::Value(name, value) => self
				.values
				.entry(name)
				.or_default()
				.entry(value)
				.or_default()
				.push(scopes, entry),
			BucketKey::Attr(name) => self.attrs.entry(name).or_default().push(scopes, entry),
		}
	}

	/// Drops the entries `keep` rejects and any bucket left empty.
	fn retain(&mut self, keep: &mut impl FnMut(&Entry) -> bool) {
		let mut removed = false;
		for entries in self
			.ids
			.values_mut()
			.chain(self.classes.values_mut())
			.chain(self.tags.values_mut())
			.chain(self.values.values_mut().flat_map(HashMap::values_mut))
			.chain(self.attrs.values_mut())
		{
			removed |= entries.retain(keep);
		}
		self.root.retain(keep);
		if removed {
			self.ids.retain(|_, v| !v.is_empty());
			self.classes.retain(|_, v| !v.is_empty());
			self.tags.retain(|_, v| !v.is_empty());
			for values in self.values.values_mut() {
				values.retain(|_, v| !v.is_empty());
			}
			self.values.retain(|_, v| !v.is_empty());
			self.attrs.retain(|_, v| !v.is_empty());
		}
	}

	/// Calls `consider` with every bucket element `node` is in.
	fn each(&self, doc: &Document, node: NodeId, mut consider: impl FnMut(&Bucket)) {
		let n = &doc.nodes[node];
		if !self.ids.is_empty() && !n.attrs.is_empty() {
			with_attribute_text(n.attr(Atom::ID), |id| {
				if let Some(entries) = id.and_then(|id| self.ids.get(id)) {
					consider(entries);
				}
			});
		}
		if !self.classes.is_empty() {
			for class in &n.classes {
				if let Some(entries) = self.classes.get(class) {
					consider(entries);
				}
			}
		}
		if !self.tags.is_empty()
			&& let Some(entries) = n.tag().and_then(|tag| self.tags.get(&tag))
		{
			consider(entries);
		}
		if !(self.values.is_empty() && self.attrs.is_empty()) {
			for (name, value) in &n.attrs {
				if let Some(values) = self.values.get(name) {
					with_attribute_text(Some(value), |text| {
						if let Some(entries) = text.and_then(|text| values.get(text)) {
							consider(entries);
						}
					});
				}
				if *value != AttrValue::Bool(false)
					&& let Some(entries) = self.attrs.get(name)
				{
					consider(entries);
				}
			}
		}
		if !self.root.is_empty() && node == doc.root() {
			consider(&self.root);
		}
	}
}

/// Rules indexed by their subject compound's most selective feature, so an
/// element tests only the rules it may match.
#[derive(Debug, Default)]
pub(super) struct RuleIndex {
	selectors:         SelectorIndex,
	/// Only size-dependent rules need checking on every resize event.
	viewport:          Vec<Rc<Rule>>,
	/// Registered `@scope` preludes and component host boundaries.
	pub(super) scopes: super::conditions::ScopeRegistry,
	/// Per-epoch cache of active scope masks by ancestor node.
	scope_cache:       RefCell<super::conditions::ScopeCache>,
}

/// Shared by the full cascade and the subset of rules crossing a breakpoint.
#[derive(Debug, Default)]
struct SelectorIndex {
	own:       Buckets,
	/// Universal subjects linked by `>` (`.row > *`), by their parent's
	/// features.
	parent:    Buckets,
	universal: Bucket,
}

impl SelectorIndex {
	fn add(&mut self, rule: &Rc<Rule>, values: &mut BloomValues) {
		for (i, selector) in (0..=u32::MAX).zip(rule.selectors.iter()) {
			if !selector.never_matches() {
				self.insert(rule, i, values);
			}
		}
	}

	fn each(&self, doc: &Document, node: NodeId, mut consider: impl FnMut(&Bucket)) {
		self.own.each(doc, node, &mut consider);
		if let Some(parent) = doc.nodes[node].parent {
			self.parent.each(doc, parent, &mut consider);
		}
		consider(&self.universal);
	}

	/// Files one selector of `rule` where [`CompiledSelector::filing`] says.
	fn insert(&mut self, rule: &Rc<Rule>, selector: u32, values: &mut BloomValues) {
		let compiled = &rule.selectors[selector as usize];
		let filter = compiled.ancestor_filter(values);
		let roots = rule
			.conditions
			.as_deref()
			.map_or_default(Conditions::scope_roots);
		let (filing, state, proven) = compiled.filing(roots);
		let (mut scopes, contextual) = rule
			.conditions
			.as_ref()
			.map_or((ScopeMask::EMPTY, false), |group| {
				(group.mask, group.contextual(&rule.source[selector as usize]))
			});
		if let Some(program) = rule.program {
			scopes.insert(program);
		}
		let test = SubjectTest::new(proven, proven && compiled.is_single(), contextual);
		let entry = || Entry { filter: filter.clone(), rule: Rc::clone(rule), selector, state, test };
		match filing {
			Filing::Subject(keys) => keys
				.into_iter()
				.for_each(|key| self.own.file(key, scopes, entry())),
			Filing::Parent(keys) => keys
				.into_iter()
				.for_each(|key| self.parent.file(key, scopes, entry())),
			Filing::Universal => self.universal.push(scopes, entry()),
		}
	}
}

#[cfg(test)]
thread_local! {
	/// Identity checks made during stylesheet removal on this thread.
	pub(super) static SHEET_REMOVAL_CHECKS: Cell<usize> = const { Cell::new(0) };
}

impl RuleIndex {
	fn add(&mut self, rule: &Rc<Rule>, values: &mut BloomValues) {
		self.selectors.add(rule, values);
		if rule
			.media
			.is_some_and(|m| m.max_width.is_some() || m.max_height.is_some())
		{
			self.viewport.push(Rc::clone(rule));
		}
	}

	/// Drops rules from `removed` sheets, and any bucket left empty.
	pub(super) fn remove_sheets(&mut self, removed: &[SheetRecord]) {
		for sheet in removed {
			self.scopes.release(sheet.program.as_slice());
		}
		self.scope_cache.get_mut().clear_all();
		let rules = removed.iter().flat_map(|sheet| &sheet.rules);
		// The sheet records keep these allocations alive through the sweep.
		let discarded: HashSet<_> = rules.clone().map(Rc::as_ptr).collect();
		if discarded.is_empty() {
			return;
		}
		let retained = |rule: &Rc<Rule>| {
			#[cfg(test)]
			SHEET_REMOVAL_CHECKS.update(|count| count + 1);
			!discarded.contains(&Rc::as_ptr(rule))
		};
		self.viewport.retain(retained);
		let mut keep = |entry: &Entry| retained(&entry.rule);
		self.selectors.own.retain(&mut keep);
		self.selectors.parent.retain(&mut keep);
		self.selectors.universal.retain(&mut keep);
		for rule in rules {
			if let Some(group) = &rule.conditions {
				self.scopes.release(&group.ids);
			}
		}
	}

	pub(super) fn clear_scope_cache(&mut self) {
		self.scope_cache.get_mut().clear_all();
	}

	/// `node`'s scope state, from its ancestors' (memoized only while no
	/// mutation is pending).
	fn active_scopes(&self, doc: &Document, node: NodeId) -> ActiveScopes {
		if self.scopes.is_empty() {
			return ActiveScopes::default();
		}
		self
			.scope_cache
			.borrow_mut()
			.active(&self.scopes, doc, node)
	}
}

/// Find subjects of changed media rules against the live tree, including
/// mutations pending since the last style pass. No scope cache is read or
/// populated: each level inherits its parent's scopes and bloom filter.
pub(super) fn media_changes(
	doc: &Document,
	before: &css::MediaEnv,
	now: &css::MediaEnv,
) -> Vec<NodeId> {
	let index = &doc.styles.index;
	let mut flipped = index
		.viewport
		.iter()
		.filter(|rule| {
			rule
				.media
				.is_some_and(|m| m.matches(before) != m.matches(now))
		})
		.peekable();
	if flipped.peek().is_none() {
		return Vec::new();
	}

	let mut selectors = SelectorIndex::default();
	let mut values = BloomValues::default();
	for rule in flipped {
		selectors.add(rule, &mut values);
	}
	let mut bloom = Bloom::default();
	bloom.ensure(values);
	let mut changed = Vec::new();
	let root = [doc.root()];
	let mut path = vec![(root.iter(), ActiveScopes::default(), 0)];
	while let Some((siblings, inherited, checkpoint)) = path.last_mut() {
		let Some(&node) = siblings.next() else {
			bloom.pop(*checkpoint);
			path.pop();
			continue;
		};
		let n = &doc.nodes[node];
		let subject = !n.is_text() && n.pseudo.is_none();
		if !subject && n.children.is_empty() {
			continue;
		}
		let mut active = *inherited;
		if !index.scopes.is_empty() {
			index.scopes.extend(doc, node, &mut active);
		}
		if subject {
			// Pseudo-element selectors also invalidate the host.
			let state = n.element_state;
			let mut contexts = Contexts::default();
			let mut found = false;
			selectors.each(doc, node, |bucket| {
				if !found {
					found = bucket.any_matching(&active, |entry| {
						entry
							.proximity(doc, node, state, &bloom, &active, &mut contexts, None)
							.is_some()
					});
				}
			});
			if found {
				changed.push(node);
			}
		}
		if !n.children.is_empty() {
			path.push((n.children.iter(), active, bloom.push(n)));
		}
	}
	changed
}

/// Registers the built-in rules before any author sheet.
pub(super) fn load_user_agent(styles: &mut Styles) {
	add_parsed(
		styles,
		UA.name,
		UA.css.into(),
		UA.compiled.clone(),
		SheetOrigin::UserAgent,
		None,
		UA.file(),
		Binding::Document,
		true,
	);
}

/// Records in `styles` what `rule`'s declarations declare (the extensions
/// owning them, explicit `inherit`s), once: as it is registered, or as a
/// compiled sheet's rule first matches. Only elements a rule matched can
/// depend on what it declares, so its first match is soon enough.
pub(super) fn note(styles: &Styles, rule: &Rule) {
	if rule.noted.replace(true) {
		return;
	}
	for declaration in rule.declarations() {
		let owners = crate::extension::owning(declaration.property);
		styles.declared.update(|declared| declared | owners);
		if declaration.property.is_shorthand() || declaration.property == Property::Custom {
			continue;
		}
		if matches!(declaration.value, DeclValue::Value(Value::Wide(css::CssWide::Inherit))) {
			let property = declaration.property;
			styles.explicit_inherit.update(|mut set| {
				note_property(&mut set, property);
				if property.is_logical() {
					use css::Keyword as K;
					for mode in [K::HorizontalTb, K::VerticalRl, K::VerticalLr] {
						for direction in [K::Ltr, K::Rtl] {
							note_property(&mut set, property.physical(mode, direction));
						}
					}
				}
				set
			});
		}
	}
}

/// Registers the tree in cascade slot `slot` (`None`: after every sheet
/// so far). Static buffers stay shared; runtime buffers move into the index.
#[expect(clippy::too_many_arguments, reason = "sheet registration fields")]
fn add_parsed(
	styles: &mut Styles,
	name: &str,
	source: Cow<'static, str>,
	sheet: css::Stylesheet,
	origin: SheetOrigin,
	slot: Option<u32>,
	file: Option<PathBuf>,
	binding: Binding,
	clean: bool,
) {
	let slot = slot.unwrap_or_else(|| {
		styles.sheet_count += 1;
		styles.sheet_count - 1
	});
	let layered = !sheet.layers.is_empty();
	let component = binding.component();
	let program = match &binding {
		Binding::Program(scope) => {
			let root = css::Selector {
				parts:          vec![(css::Combinator::Descendant, scope_root(scope))].into(),
				specificity:    0,
				pseudo_element: None,
			};
			let compiled = Rc::from([CompiledSelector::new(&root)]);
			Some(
				styles
					.index
					.scopes
					.acquire_roots(Rc::from([root]), &compiled),
			)
		},
		_ => None,
	};
	if let Binding::Component(host, sheet) = &binding {
		styles.component_sheets.insert((*host, *sheet));
	}
	let mut record = SheetRecord {
		name: name.into(),
		file,
		slot,
		binding,
		program,
		clean,
		origin,
		layers: sheet.layers,
		source,
		rules: Vec::with_capacity(sheet.rules.len()),
		keyframes: Vec::with_capacity(sheet.keyframes.len()),
	};
	let mut groups = Groups::default();
	for rule in sheet.rules {
		let (selectors, conditions) =
			groups.compile(styles, rule.conditions, component, &rule.selectors);
		let (parsed, pending) = match rule.declarations {
			css::CssList::Static(declarations) => (OnceCell::new(), Some(declarations)),
			owned => (OnceCell::from(Parsed::new(owned, origin)), None),
		};
		let layer = rule
			.layer
			.map(|l| u32::try_from(l).expect("fewer than 2^32 layers in a sheet"));
		let compiled = Rc::new(Rule {
			selectors,
			source: rule.selectors,
			parsed,
			compiled: pending,
			noted: Cell::new(false),
			media: rule.media,
			starting: rule.starting,
			program,
			conditions,
			origin,
			layer,
			// Layered rules get theirs from `order_layers` below.
			rank: Cell::new(origin.rank(None)),
			sheet: slot,
			line: rule.line,
			column: rule.column,
		});
		if pending.is_none() {
			note(styles, &compiled);
		}
		styles.index.add(&compiled, &mut styles.deps.bloom_values);
		record.rules.push(compiled);
	}
	for mut keyframes in sheet.keyframes {
		for index in 0..keyframes.frames.len() {
			if keyframes.frames[index].declarations.needs_binding() {
				keyframes.frames[index].declarations.bind_extensions();
			}
			let frame = &keyframes.frames[index];
			for declaration in &frame.declarations {
				note_property(&mut styles.keyframe_properties, declaration.property);
				let owners = crate::extension::owning(declaration.property);
				styles.declared.update(|declared| declared | owners);
			}
		}
		record
			.keyframes
			.push(Rc::new(SheetKeyframes { block: keyframes, confined: program.is_some() }));
	}
	let at = styles.sheets.partition_point(|s| s.slot < slot);
	for keyframes in &record.keyframes {
		if !styles.sheets[at..].iter().any(|sheet| {
			sheet
				.keyframes
				.iter()
				.any(|other| other.block.name == keyframes.block.name)
		}) {
			styles
				.keyframes
				.insert(keyframes.block.name.to_string(), Rc::clone(keyframes));
		}
	}
	styles.sheets.insert(at, record);
	styles.index.clear_scope_cache();
	if layered {
		order_layers(styles);
	}
}

/// Ranks every rule by its origin and cascade layer: per origin, the layers
/// of all sheets merge in cascade order (a name joins the layer an earlier
/// sheet declared within the same parent), each layer ranks after its
/// sublayers and in the order it was first declared, unlayered rules last.
/// Runs when a sheet that declares layers comes or goes.
pub(super) fn order_layers(styles: &Styles) {
	/// A merged layer.
	struct Node {
		/// Its name (`None`: anonymous, joined by nothing).
		name:     Option<css::CssText>,
		/// Sublayers in declaration order.
		children: Vec<usize>,
		/// Rank position, set by `place`.
		position: u32,
	}
	/// Numbers the layers below the root `nodes[0]` from 0, each after its
	/// sublayers. Walks from an explicit stack: a sheet can nest layers deeper
	/// than the native stack holds.
	fn place(nodes: &mut [Node]) {
		let mut position = u32::try_from(nodes.len() - 1)
			.ok()
			.filter(|&layers| layers <= UNLAYERED)
			.expect("fewer than 2^24 cascade layers");
		let mut stack = nodes[0].children.clone();
		// Popping a layer before its sublayers, the last one first, is the
		// reverse of the order they rank in, so positions count down.
		while let Some(id) = stack.pop() {
			position -= 1;
			nodes[id].position = position;
			stack.extend_from_slice(&nodes[id].children);
		}
	}
	// Node 0 of each origin's tree is the root standing for unlayered rules.
	let root = || Node { name: None, children: Vec::new(), position: UNLAYERED };
	let mut trees: [Vec<Node>; 4] = std::array::from_fn(|_| vec![root()]);
	let maps: Vec<Vec<usize>> = styles
		.sheets
		.iter()
		.map(|sheet| {
			let nodes = &mut trees[sheet.origin.level() as usize];
			let mut map: Vec<usize> = Vec::with_capacity(sheet.layers.len());
			for layer in &sheet.layers {
				let parent = layer.parent.map_or(0, |p| map[p]);
				let joined = layer.name.as_ref().and_then(|name| {
					nodes[parent]
						.children
						.iter()
						.copied()
						.find(|&c| nodes[c].name.as_ref() == Some(name))
				});
				map.push(joined.unwrap_or_else(|| {
					nodes.push(Node { name: layer.name.clone(), children: Vec::new(), position: 0 });
					let id = nodes.len() - 1;
					nodes[parent].children.push(id);
					id
				}));
			}
			map
		})
		.collect();
	for nodes in &mut trees {
		place(nodes);
	}
	for (sheet, map) in styles.sheets.iter().zip(&maps) {
		let nodes = &trees[sheet.origin.level() as usize];
		for rule in &sheet.rules {
			let position = rule.layer.map(|l| nodes[map[l as usize]].position);
			rule.rank.set(sheet.origin.rank(position));
		}
	}
}

/// The dotted name of layer `layer` of `sheet` (`theme.dark`; anonymous
/// layers are `<anonymous>`), as devtools show it.
#[cfg(feature = "inspect")]
pub(super) fn layer_name(sheet: &SheetRecord, layer: u32) -> String {
	let mut parts = Vec::new();
	let mut at = Some(layer as usize);
	while let Some(i) = at {
		let l = &sheet.layers[i];
		parts.push(l.name.as_deref().unwrap_or("<anonymous>"));
		at = l.parent;
	}
	parts.reverse();
	parts.join(".")
}

/// What the roots of scoped sheets' `scope` match: `[data-scope="<scope>"]`.
fn scope_root(scope: &str) -> css::Compound {
	css::Compound {
		attrs: vec![css::AttrSelector {
			name:             SCOPE_ATTR.into(),
			op:               css::AttrOp::Equals,
			value:            scope.into(),
			case_insensitive: false,
		}]
		.into(),
		..css::Compound::default()
	}
}

/// Confines `sheet` (named `name`) to the subtree below the `scope` root, as
/// [`Document::replace_scoped_sheet`] documents, pushing one error per
/// dropped declaration onto `errors`.
fn confine(
	sheet: &mut css::Stylesheet,
	name: &str,
	scope: &str,
	errors: &mut Vec<css::ParseError>,
) {
	let root = scope_root(scope);
	// A name no CSS identifier can spell, unique to this scope and sheet.
	let private = |keyframes: &str| format!("{keyframes} {scope} {name}");
	let own: Vec<_> = sheet.keyframes.iter().map(|k| k.name.clone()).collect();
	for keyframes in &mut sheet.keyframes {
		let original = std::mem::take(&mut keyframes.name);
		keyframes.name = private(&original).into();
		for frame in &mut keyframes.frames {
			frame.declarations.to_mut().retain(|d| match escape(d) {
				Some(reason) => {
					errors.push(css::ParseError {
						file:    name.into(),
						line:    0,
						column:  0,
						message: format!("{reason} dropped in @keyframes {original}"),
					});
					false
				},
				None => true,
			});
		}
	}
	for rule in &mut sheet.rules {
		for selector in &mut rule.selectors {
			selector
				.parts
				.insert(0, (css::Combinator::Descendant, root.clone()));
			if let Some((combinator, _)) = selector.parts.get_mut(1) {
				*combinator = css::Combinator::Descendant;
			}
		}
		rule.declarations.to_mut().retain_mut(|d| {
			if let Some(reason) = escape(d) {
				errors.push(css::ParseError {
					file:    name.into(),
					line:    rule.line,
					column:  rule.column,
					message: format!("{reason} dropped: {} outside the surface", d.property.name()),
				});
				return false;
			}
			if let DeclValue::Value(Value::AnimationNames(names)) = &mut d.value {
				*names = names
					.iter()
					.map(|n| match n {
						Some(n) if own.contains(n) => Some(private(n).into()),
						other => other.clone(),
					})
					.collect();
			}
			true
		});
	}
}

/// Why `declaration` reaches outside a scoped sheet's surface (`None`: it
/// does not): a `url()` anywhere in its value, or `position: fixed` (a
/// `var()` in `position` may resolve to it).
///
/// This sees a `var()` declaration's text and a custom property's before
/// substitution, which can still assemble a `url()` from pieces that each
/// pass. So where a value is read, the cascade checks what a confined
/// rule's declaration resolves to, and what a confined rule's custom
/// properties give any rule's ([`confinement_allows`]).
fn escape(declaration: &Declaration) -> Option<&'static str> {
	const URL: &str = "url()";
	match &declaration.value {
		DeclValue::Unresolved(raw) | DeclValue::Custom { value: raw, .. }
			if raw.to_ascii_lowercase().contains("url(") =>
		{
			Some(URL)
		},
		DeclValue::Unresolved(_) if declaration.property == Property::Position => {
			Some("position: var()")
		},
		DeclValue::Value(Value::Keyword(css::Keyword::Fixed))
			if declaration.property == Property::Position =>
		{
			Some("position: fixed")
		},
		DeclValue::Value(value) if has_url(value) => Some(URL),
		_ => None,
	}
}

/// Whether `value` holds a `url()`: directly, as an image layer, or in a
/// filter (`url(#id)`), or among a registered function's arguments.
fn has_url(value: &Value) -> bool {
	let mut any = false;
	each_url(value, &mut |_| any = true);
	any
}

/// Calls `f` with every `url()` in `value` ([`has_url`] names where one
/// can be).
fn each_url<'v>(value: &'v Value, f: &mut dyn FnMut(&'v str)) {
	match value {
		Value::Url(url) => f(url),
		Value::PaintUrl(paint) => f(&paint.0),
		Value::Images(images) => {
			for image in images {
				match image {
					css::Image::Url(url) => f(url),
					css::Image::Registered { args, .. } | css::Image::Paint { args, .. } => {
						args.iter().for_each(|arg| each_url(arg, f));
					},
					_ => {},
				}
			}
		},
		Value::Filters(filters) => {
			for filter in filters {
				match filter {
					css::FilterFn::Url(url) => f(url),
					css::FilterFn::Registered { args, .. } => {
						args.iter().for_each(|arg| each_url(arg, f));
					},
					_ => {},
				}
			}
		},
		_ => {},
	}
}

/// Whether the longhands `values` that a `var()` declaration resolved to under
/// `vars` may apply. If not, the declaration is invalid at computed-value
/// time.
///
/// Every place that resolves a `var()` declaration asks here (the cascade,
/// a spared restyle, keyframes, script animations), so they decide alike:
///
/// - A declaration of a confined rule or keyframes block (`confined`:
///   [`Rule::confined`], [`SheetKeyframes::confined`]) may hold no `url()`.
/// - Any other declaration may hold a `url()` only if it resolves to it without
///   the custom properties of confined rules too ([`super::Vars::trusted`]).
///   One that it does not resolve to there was given by those, whatever pieces
///   they pasted it from.
///
/// `under_trusted` resolves the same declaration under that map. It is called
/// only when `values` holds a `url()` and `vars` has such a map.
pub(crate) fn confinement_allows<T: AsRef<[(Property, Value)]>>(
	confined: bool,
	values: &[(Property, Value)],
	vars: &super::Vars,
	under_trusted: impl FnOnce(&Rc<super::Vars>) -> Option<T>,
) -> bool {
	// The usual case: no scoped sheet's rule or variable is involved.
	let trusted = vars.trusted();
	if !confined && trusted.is_none() {
		return true;
	}
	let mut found: Vec<&str> = Vec::new();
	for (_, value) in values {
		each_url(value, &mut |url| found.push(url));
	}
	if found.is_empty() {
		return true;
	}
	if confined {
		return false;
	}
	// Not confined, so `vars` has the map: the first test returned otherwise.
	let Some(trusted) = trusted else {
		return true;
	};
	// Rare: only now is the declaration resolved a second time.
	let without = under_trusted(trusted);
	let mut kept: Vec<&str> = Vec::new();
	for (_, value) in without.as_ref().map_or_default(AsRef::as_ref) {
		each_url(value, &mut |url| kept.push(url));
	}
	found.iter().all(|url| kept.contains(url))
}

impl Document {
	/// Registers a stylesheet after every sheet so far. Author rules cascade
	/// by cascade layer ([`SheetOrigin`]), then by specificity, then by sheet
	/// in registration order, then by place in their sheet, so a later
	/// sheet's rule beats an earlier one's of equal specificity and layer.
	/// `@font-face` rules are ignored (register fonts directly);
	/// `@keyframes` become available to animations. Returns the parse errors
	/// (invalid rules and declarations are dropped, the rest applies).
	pub fn add_sheet(&mut self, name: &str, src: &str) -> Vec<css::ParseError> {
		let (sheet, errors) = css::parse_stylesheet(src, name);
		let (source, origin) = (src.to_owned().into(), SheetOrigin::Author);
		let clean = errors.is_empty();
		add_parsed(
			&mut self.styles,
			name,
			source,
			sheet,
			origin,
			None,
			None,
			Binding::Document,
			clean,
		);
		self.style_dirty();
		errors
	}

	/// [`Document::add_sheet`] for a sheet compiled into the binary,
	/// remembering its file for [`Document::reload_sheets`].
	///
	/// Both macros share the parsed CSS tree across documents. Only a source
	/// override that differs from the embedded sheet is parsed at runtime.
	///
	/// Most callers with [`sheet!`](crate::sheet!) or [`css!`](crate::css!)
	/// sheets should prefer [`Document::add_style`] or [`Document::add_styles`],
	/// which handle any unexpected parse errors instead of returning them.
	pub fn add_compiled(&mut self, sheet: &Sheet) -> Vec<css::ParseError> {
		self.register_compiled(None, sheet)
	}

	/// Appends a [`sheet!`](crate::sheet!) or [`css!`](crate::css!) sheet to
	/// the cascade. Use [`Document::add_compiled`] to handle errors yourself.
	///
	/// # Panics
	/// In debug builds, on unexpected parse errors (e.g. an invalid disk edit).
	/// Other builds log a warning.
	pub fn add_style(&mut self, sheet: impl Borrow<Sheet>) {
		let sheet = sheet.borrow();
		let errors = self.add_compiled(sheet);
		if !errors.is_empty() {
			tracing::warn!(sheet = sheet.name, count = errors.len(), "stylesheet has parse errors");
		}
		debug_assert!(errors.is_empty(), "stylesheet {} has errors: {errors:?}", sheet.name);
	}

	/// Appends compiled sheets in cascade order, reporting errors as
	/// [`Self::add_style`] does.
	///
	/// # Panics
	/// In debug builds, on unexpected parse errors.
	pub fn add_styles(&mut self, sheets: &[Sheet]) {
		for sheet in sheets {
			self.add_style(sheet);
		}
	}

	/// Makes `root` a host and registers its sheets in order. A component
	/// may share a pack with other hosts; each (host name, sheet name) has
	/// one stable slot, including across remounts and live edits.
	///
	/// [`crate::RetainedComponent`] attaches its `SHEET` and `SKINS` this
	/// way. Use this directly for additional roots or an external pack.
	/// Selectors can refer to ancestors outside the host (including window
	/// layout classes), but cannot style them. A parent can style a nested
	/// host itself and its exposed parts, not its private descendants.
	pub fn attach_component_sheets<'s>(
		&mut self,
		root: NodeId,
		component: &'static str,
		sheets: impl IntoIterator<Item = &'s Sheet>,
	) {
		for sheet in sheets {
			let errors = self.add_component_sheet(component, sheet);
			if !errors.is_empty() {
				tracing::warn!(
					component,
					sheet = sheet.name,
					count = errors.len(),
					"component stylesheet has parse errors"
				);
			}
		}
		self.set_attr(root, "data-component", component);
	}

	/// Registers `sheet` once for all hosts with `data-component=component`.
	/// `:host` selects that host and ordinary internal rules stop at nested
	/// component hosts. `host-selector::part(name)` addresses elements whose
	/// nearest host exports that whitespace-separated `part` name. Editing or
	/// reloading the sheet keeps its registration boundary and cascade slot.
	pub fn add_component_sheet(
		&mut self,
		component: &'static str,
		sheet: &Sheet,
	) -> Vec<css::ParseError> {
		if self
			.styles
			.component_sheets
			.contains(&(component, sheet.name))
		{
			return Vec::new();
		}
		self.register_compiled(Some(component), sheet)
	}

	fn register_compiled(
		&mut self,
		component: Option<&'static str>,
		sheet: &Sheet,
	) -> Vec<css::ParseError> {
		let &Sheet { name, css, .. } = sheet;
		let (origin, file) = (SheetOrigin::Author, sheet.file());
		let binding = component.map_or(Binding::Document, |host| Binding::Component(host, name));
		let (source, parsed, errors) = if let (Some(read), Some(path)) =
			(&self.styles.sheet_reader, &file)
			&& let Some(source) = read(path)
			&& source != css
		{
			let (parsed, errors) = binding.parse(name, &source);
			(Cow::Owned(source), parsed, errors)
		} else {
			(Cow::Borrowed(css), sheet.compiled.clone(), Vec::new())
		};
		let layered = !parsed.layers.is_empty();
		let clean = errors.is_empty();
		let places = (self.styles.uses_position, self.styles.uses_siblings);
		add_parsed(&mut self.styles, name, source, parsed, origin, None, file, binding, clean);
		// Layers first declared by the last sheet leave the order of the others'
		// as it was; an SVG `<style>` stays behind a new sheet. The first
		// selector to test an element's place needs every element's recorded.
		let last = self
			.styles
			.sheets
			.last()
			.is_some_and(|s| s.component_key() == component.map(|host| (host, name)));
		match component {
			Some(host)
				if (last || !layered)
					&& places == (self.styles.uses_position, self.styles.uses_siblings) =>
			{
				self.style_dirty_hosts(host);
			},
			_ => self.style_dirty(),
		}
		errors
	}

	/// Replaces every author sheet named `name` (a built-in or an earlier
	/// call) with one parsed from `src`, as devtools' edits do. The new sheet
	/// takes the first replaced one's place in the cascade (a restyled
	/// built-in keeps its order) and its file; a new `name` is added last, as
	/// [`Document::add_sheet`] does. Returns the parse errors.
	pub fn replace_sheet(&mut self, name: &str, src: &str) -> Vec<css::ParseError> {
		self.replace_sheet_in(name, src, SheetOrigin::Author)
	}

	/// [`Document::replace_sheet`] in cascade origin `origin`
	/// ([`SheetOrigin`]): a user's theme over the app's look goes in
	/// [`SheetOrigin::Override`], where its rules beat the app's of any
	/// specificity, `!important` ones and normal inline styles (custom
	/// properties set with [`crate::Document::set_style`] too) included. A sheet
	/// that was in another origin moves to `origin`. Returns the parse errors.
	pub fn replace_sheet_in(
		&mut self,
		name: &str,
		src: &str,
		origin: SheetOrigin,
	) -> Vec<css::ParseError> {
		let file = self
			.styles
			.sheets
			.iter()
			.find(|s| &*s.name == name)
			.and_then(|s| s.file.clone());
		self.replace_source(name, src, origin, file, None)
	}

	/// [`Document::replace_sheet`] with CSS read from `file`, which
	/// [`Document::reload_sheets`] reads again from then on: the control
	/// protocol's `css NAME PATH`.
	pub fn load_sheet(&mut self, name: &str, src: &str, file: PathBuf) -> Vec<css::ParseError> {
		self.replace_source(name, src, SheetOrigin::Author, Some(file), None)
	}

	/// Reloads current sheets and uses the same source lookup for compiled
	/// sheets mounted later (for example a panel opened after `--css DIR`).
	/// A missing file leaves the embedded version in use on first mount.
	pub fn use_sheet_reader<E>(
		&mut self,
		read: impl Fn(&Path) -> Result<String, E> + 'static,
	) -> Vec<Reload<E>> {
		let reloads = self.reload_sheets(&read);
		self.styles.sheet_reader = Some(Box::new(move |path| read(path).ok()));
		reloads
	}

	/// Reads every sheet that has a file ([`SheetInfo::file`]) again through
	/// `read` and re-parses each whose text changed in its place in the
	/// cascade, keeping its name, origin and file: the control protocol's
	/// `css reload`, which restyles a running app from CSS edited after it
	/// was built. Returns the sheets that changed or could not be read; the
	/// rest stay as they were.
	pub fn reload_sheets<E>(
		&mut self,
		mut read: impl FnMut(&Path) -> Result<String, E>,
	) -> Vec<Reload<E>> {
		let mut reloads = Vec::new();
		for at in 0..self.styles.sheets.len() {
			let record = &self.styles.sheets[at];
			let Some(file) = record.file.clone() else {
				continue;
			};
			let name = record.name.to_string();
			let src = match read(&file) {
				Ok(src) if *src == *record.source => continue,
				Ok(src) => src,
				Err(e) => {
					reloads.push(Reload { name, file, outcome: Err(e) });
					continue;
				},
			};
			let old = self.styles.remove_sheet_at(at);
			let (sheet, errors) = old.binding.parse(&name, &src);
			let slot = Some(old.slot);
			let (origin, old_file) = (old.origin, old.file);
			let clean = errors.is_empty();
			add_parsed(
				&mut self.styles,
				&name,
				src.into(),
				sheet,
				origin,
				slot,
				old_file,
				old.binding,
				clean,
			);
			reloads.push(Reload { name, file, outcome: Ok(errors) });
		}
		if reloads.iter().any(|r| r.outcome.is_ok()) {
			self.style_dirty();
		}
		reloads
	}

	/// [`Document::replace_sheet`] for a sheet confined to `scope`, as TSP
	/// program stylesheets are: every selector gets a leading
	/// `[data-scope="<scope>"]` ancestor ([`SCOPE_ATTR`]; specificity
	/// unchanged), the sheet's own `@keyframes` are private to it (references
	/// to others stay global), and declarations that reach outside the surface
	/// (`url()`, `position: fixed`) are dropped and reported with the parse
	/// errors.
	pub fn replace_scoped_sheet(
		&mut self,
		name: &str,
		src: &str,
		scope: &str,
	) -> Vec<css::ParseError> {
		self.replace_source(
			name,
			src,
			SheetOrigin::Author,
			None,
			Some(Binding::Program(scope.into())),
		)
	}

	/// Reparse source under the registration boundary, keeping cascade order.
	fn replace_source(
		&mut self,
		name: &str,
		source: &str,
		origin: SheetOrigin,
		file: Option<PathBuf>,
		binding: Option<Binding>,
	) -> Vec<css::ParseError> {
		// Different component types can share one source file. A source
		// edit replaces every registered instance without collapsing their
		// independent boundaries or cascade slots.
		if binding.is_none()
			&& self
				.styles
				.sheets
				.iter()
				.any(|s| &*s.name == name && s.component_key().is_some())
			&& self
				.styles
				.sheets
				.iter()
				.filter(|s| &*s.name == name)
				.nth(1)
				.is_some()
		{
			let mut errors = Vec::new();
			for at in 0..self.styles.sheets.len() {
				if &*self.styles.sheets[at].name != name {
					continue;
				}
				let old = self.styles.remove_sheet_at(at);
				let (parsed, issues) = old.binding.parse(name, source);
				let clean = issues.is_empty();
				for issue in issues {
					if !errors.contains(&issue) {
						errors.push(issue);
					}
				}
				add_parsed(
					&mut self.styles,
					name,
					source.to_owned().into(),
					parsed,
					origin,
					Some(old.slot),
					file.clone().or(old.file),
					old.binding,
					clean,
				);
			}
			self.style_dirty();
			return errors;
		}
		let old_index = self.styles.sheets.iter().position(|s| &*s.name == name);
		let duplicate = old_index.is_some_and(|first| {
			self.styles.sheets[first + 1..]
				.iter()
				.any(|s| &*s.name == name)
		});
		let binding = binding
			.or_else(|| old_index.map(|i| self.styles.sheets[i].binding.clone()))
			.unwrap_or(Binding::Document);
		if !duplicate && let Some(i) = old_index {
			let existing = &mut self.styles.sheets[i];
			if existing.clean
				&& existing.origin == origin
				&& existing.binding == binding
				&& &*existing.source == source
			{
				if file.is_some() {
					existing.file = file;
				}
				return Vec::new();
			}
		}
		let slot = old_index.map(|i| self.styles.sheets[i].slot);
		let mut old_scopes: SmallVec<[Box<str>; 2]> = SmallVec::new();
		let mut scoped_only = matches!(binding, Binding::Program(_));
		if scoped_only {
			for s in self.styles.sheets.iter().filter(|s| &*s.name == name) {
				match &s.binding {
					Binding::Program(scope) if s.layers.is_empty() => {
						if !old_scopes.iter().any(|existing| existing == scope) {
							old_scopes.push(scope.clone());
						}
					},
					_ => {
						scoped_only = false;
						break;
					},
				}
			}
		}
		let (sheet, errors) = binding.parse(name, source);
		let new_layered = !sheet.layers.is_empty();
		let new_scope = match &binding {
			Binding::Program(scope) => Some(scope.clone()),
			_ => None,
		};
		let places = (self.styles.uses_position, self.styles.uses_siblings);
		self.styles.remove_sheets(name);
		let source = source.to_owned().into();
		let clean = errors.is_empty();
		add_parsed(&mut self.styles, name, source, sheet, origin, slot, file, binding, clean);
		// The first selector to test an element's place needs every element's
		// recorded.
		if scoped_only
			&& !new_layered
			&& places == (self.styles.uses_position, self.styles.uses_siblings)
			&& let Some(scope) = new_scope
		{
			self.style_dirty_scope(&scope);
			for old_scope in &old_scopes {
				if *old_scope != scope {
					self.style_dirty_scope(old_scope);
				}
			}
		} else {
			self.style_dirty();
		}
		errors
	}

	/// Installs the attached SVG `<style>` sheets after registered author
	/// sheets, in document order. Parse each separately so an unterminated
	/// rule in one sheet cannot consume declarations in the next.
	pub(crate) fn set_svg_sheets(&mut self, sources: impl IntoIterator<Item = (NodeId, String)>) {
		const SVG_SHEET_BASE: u32 = 1 << 31;
		let start = self
			.styles
			.sheets
			.partition_point(|s| s.slot < SVG_SHEET_BASE);
		let mut end = start;
		let mut dirty = false;
		for (id, source) in sources {
			let name = format!("SVG <style> {id:?}");
			let slot =
				SVG_SHEET_BASE + u32::try_from(end - start).expect("fewer than 2^31 SVG sheets");
			if let Some(record) = self.styles.sheets.get(end) {
				if record.name.as_ref() == name.as_str() && record.source.as_ref() == source.as_str() {
					end += 1;
					continue;
				}
				self.styles.remove_sheet_at(end);
			}
			let (sheet, _) = css::parse_stylesheet(&source, &name);
			add_parsed(
				&mut self.styles,
				&name,
				source.into(),
				sheet,
				SheetOrigin::Author,
				Some(slot),
				None,
				Binding::Document,
				true,
			);
			end += 1;
			dirty = true;
		}
		while self.styles.sheets.len() > end {
			self.styles.remove_sheet_at(end);
			dirty = true;
		}
		if dirty {
			self.style_dirty();
		}
	}

	/// Drops every author sheet named `name`, returning how many were there.
	/// The user-agent sheet (`ua.css`) counts too.
	pub fn remove_sheet(&mut self, name: &str) -> usize {
		let mut scopes: SmallVec<[Box<str>; 2]> = SmallVec::new();
		let mut scoped_only = true;
		for s in self.styles.sheets.iter().filter(|s| &*s.name == name) {
			match &s.binding {
				Binding::Program(scope) if s.layers.is_empty() => {
					if !scopes.iter().any(|existing| existing == scope) {
						scopes.push(scope.clone());
					}
				},
				_ => {
					scoped_only = false;
					break;
				},
			}
		}
		let removed = self.styles.remove_sheets(name);
		if removed > 0 {
			if scoped_only && !scopes.is_empty() {
				for scope in &scopes {
					self.style_dirty_scope(scope);
				}
			} else {
				self.style_dirty();
			}
		}
		removed
	}

	/// The registered sheets in cascade order (the user-agent sheet first).
	pub fn sheets(&self) -> Vec<SheetInfo<'_>> {
		self
			.styles
			.sheets
			.iter()
			.map(|s| SheetInfo {
				name:       &s.name,
				rules:      s.rules.len(),
				source:     &s.source,
				file:       s.file.as_deref(),
				user_agent: s.origin == SheetOrigin::UserAgent,
			})
			.collect()
	}

	/// Whether current inline style, candidate rules or keyframes could declare
	/// `property`.
	///
	/// Reads the live selector-index keys, not the last matched rules, so
	/// pending class, attribute and tree changes are already reflected.
	/// False rules, media conditions and overridden declarations may return
	/// true; a false result rules out a declaration without running the cascade.
	/// `property` must be a longhand; inherited values require checking
	/// ancestors.
	pub fn may_declare_style(&self, node: NodeId, property: Property) -> bool {
		if has_longhand(&self.styles.keyframe_properties, property) {
			return true;
		}
		let n = &self.nodes[node];
		if n.tag().is_none() {
			return false;
		}
		if n
			.inline
			.as_ref()
			.is_some_and(|inline| inline.may_declare(property))
		{
			return true;
		}
		let mut found = false;
		self.styles.index.selectors.each(self, node, |bucket| {
			found = found || bucket.may_declare(property);
		});
		found
	}

	/// Schedules a full re-match and recompute after the sheets changed.
	fn style_dirty(&mut self) {
		self.styles.container_sizes.get_mut().clear();
		self.styles.invalidate_all();
		let root = self.root();
		self.mark_style(root);
	}

	/// Schedules a full re-match and recompute of `component`'s hosts and
	/// what is below them, after a sheet of its own was added: its rules
	/// select nothing outside. A host new since the last restyle re-matches
	/// by itself. Without an index of hosts yet, the whole document does.
	fn style_dirty_hosts(&mut self, component: &str) {
		if self.styles.full {
			return;
		}
		let attr = host_attribute();
		let Some(filed) = self.styles.elements.value(attr, component) else {
			return self.style_dirty();
		};
		let hosts: SmallVec<[NodeId; 4]> = filed
			.iter()
			.filter(|&id| {
				self.nodes.get(id).is_some_and(|node| {
					with_attribute_text(node.attr(attr), |value| value == Some(component))
				})
			})
			.collect();
		self.styles.selection_cache.clear();
		for host in hosts {
			self.nodes[host].style.cache.full_below = true;
			self.mark_own_style(host);
		}
	}

	/// Schedules a full re-match and recompute strictly below every
	/// `[data-scope="<scope>"]` root after a confined program sheet changed,
	/// and below those that left the scope since the last restyle.
	fn style_dirty_scope(&mut self, scope: &str) {
		if self.styles.full {
			return;
		}
		self.styles.selection_cache.clear();
		self.styles.walk.forget_shared();
		let mut roots: SmallVec<[NodeId; 4]> = self.scope_roots(scope).into();
		roots.extend(
			self
				.styles
				.elements
				.matched(&self.nodes, Atom::SCOPE, scope),
		);
		for root in roots {
			self.nodes[root].style.cache.full_below = true;
			self.mark_own_style(root);
		}
	}
}

/// Collects into `out` (cleared first) the rules matching element `node`
/// (and its pseudo-elements), deduplicated per rule and sorted in ascending
/// cascade priority.
pub(super) fn match_rules(doc: &Document, node: NodeId, bloom: &Bloom, out: &mut Vec<Matched>) {
	out.clear();
	let n = &doc.nodes[node];
	if n.tag().is_none() {
		return;
	}
	let state = n.element_state;
	let index = &doc.styles.index;
	let active_scopes = index.active_scopes(doc, node);
	let mut contexts = Contexts::for_walk(&index.scope_cache, doc);
	let env = doc.media_env();
	index.selectors.each(doc, node, |bucket| {
		bucket.each_matching(&active_scopes, |entry| {
			let Some(proximity) =
				entry.proximity(doc, node, state, bloom, &active_scopes, &mut contexts, Some(&env))
			else {
				return;
			};
			let rule = &entry.rule;
			let selector = entry.selector();
			note(&doc.styles, rule);
			out.push(Matched {
				rule: Rc::clone(rule),
				specificity: selector.specificity,
				proximity,
				pseudo: selector.pseudo_element,
				seq: u16::try_from(out.len()).unwrap_or(u16::MAX),
			});
		});
	});
	if out.len() > 1 {
		merge_duplicates(out);
		out.sort_unstable_by_key(|m| (m.key(), m.seq));
	}
}

/// Merges `out`'s repeated (rule, pseudo-element) matches into the first of
/// each, at its highest specificity.
fn merge_duplicates(out: &mut Vec<Matched>) {
	out.sort_unstable_by_key(|m| (Rc::as_ptr(&m.rule).addr(), m.seq));
	let mut kept = 0;
	// Start of the kept run of matches sharing one rule.
	let mut run = 0;
	for i in 0..out.len() {
		if kept == 0 || !Rc::ptr_eq(&out[run].rule, &out[i].rule) {
			run = kept;
		} else if let Some(at) = out[run..kept]
			.iter()
			.position(|m| m.pseudo == out[i].pseudo)
		{
			let specificity = out[i].specificity;
			let first = &mut out[run + at];
			first.specificity = first.specificity.max(specificity);
			continue;
		}
		out.swap(kept, i);
		kept += 1;
	}
	out.truncate(kept);
}

#[cfg(test)]
mod tests {
	use std::rc::Rc;

	use super::Sheet;
	use crate::{Document, ElementState, NodeId, Tag, css::Property, style::restyle};

	fn div(doc: &mut Document, parent: NodeId, class: &str) -> NodeId {
		let node = doc.create(Tag::Div);
		doc.add_class(node, class);
		doc.append(parent, node);
		node
	}

	fn opacity(doc: &Document, node: NodeId) -> f32 {
		doc.nodes[node]
			.style
			.computed
			.number(Property::Opacity)
			.unwrap_or(1.0)
	}

	#[test]
	fn candidate_buckets_follow_rule_changes_and_live_parent_keys() {
		let mut doc = Document::new();
		doc.remove_sheet("ua.css");
		let parent = doc.create(Tag::Div);
		let child = doc.create(Tag::Div);
		doc.append(doc.body(), parent);
		doc.append(parent, child);
		doc.add_class(parent, "pane");
		assert!(
			doc.add_sheet(
				"base.css",
				"* { color: red } .pane > * { color: blue } div::before { margin: 0 }"
			)
			.is_empty()
		);
		let property = Property::MarginLeft;
		assert!(!doc.may_declare_style(child, property), "a pseudo is not its host");

		assert!(
			doc.add_sheet("child.css", ".pane > * { margin: 0 }")
				.is_empty()
		);
		assert!(doc.may_declare_style(child, property));
		doc.remove_class(parent, "pane");
		assert!(!doc.may_declare_style(child, property));
		doc.add_class(parent, "pane");
		doc.remove_sheet("child.css");
		assert!(!doc.may_declare_style(child, property), "the base parent bucket survives");

		assert!(doc.add_sheet("all.css", "* { margin: 0 }").is_empty());
		assert!(!doc.may_declare_style(child, Property::Opacity));
		assert!(doc.may_declare_style(child, property));
		doc.remove_sheet("all.css");
		assert!(!doc.may_declare_style(child, property), "the base universal bucket survives");
	}

	#[test]
	fn indexed_numeric_attributes_use_their_decimal_spelling() {
		let mut doc = Document::new();
		let tiny = -f64::from_bits(1);
		let decimal = tiny.to_string();
		let errors = doc.add_sheet(
			"numeric.css",
			&format!(
				"[data-number='{decimal}']:has(> [data-end='42']) > [data-end='42'] {{ opacity: .5 }}"
			),
		);
		assert!(errors.is_empty(), "{errors:?}");
		let parent = doc.create(Tag::Div);
		let child = doc.create(Tag::Div);
		doc.set_attr(parent, "data-number", tiny);
		doc.set_attr(child, "data-end", 42);
		doc.append(doc.body(), parent);
		doc.append(parent, child);
		restyle(&mut doc);

		let rule = &doc.styles.sheets.last().unwrap().rules[0];
		assert!(
			doc.nodes[child]
				.style
				.cache
				.matched
				.iter()
				.any(|m| Rc::ptr_eq(&m.rule, rule))
		);
	}

	#[test]
	fn indexed_subjects_match_the_full_selector() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"indexed.css",
			"\
			.head { opacity: 1 }
			.pane > .head:hover::after { opacity: 1 }
			.head + .head { opacity: 1 }
			.pane > :hover { opacity: 1 }
			.head.extra { opacity: 1 }
			:is(.head.extra, #elsewhere) { opacity: 1 }
			[data-mode^=go] { opacity: 1 }",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let pane = doc.create(Tag::Div);
		doc.add_class(pane, "pane");
		doc.append(doc.body(), pane);
		let heads = [pane, pane, doc.body()].map(|parent| {
			let head = doc.create(Tag::Div);
			doc.add_class(head, "head");
			doc.set_attr(head, "data-mode", "stop");
			doc.append(parent, head);
			head
		});
		for &head in &heads[1..] {
			doc.nodes[head].element_state.set(ElementState::HOVER, true);
		}
		restyle(&mut doc);
		let rules = &doc.styles.sheets.last().unwrap().rules;
		for head in heads {
			let matched = &doc.nodes[head].style.cache.matched;
			for rule in rules {
				let selector = &rule.selectors[0];
				let indexed = matched.iter().find(|m| Rc::ptr_eq(&m.rule, rule));
				assert_eq!(
					indexed.map(|m| (m.specificity, m.pseudo)),
					selector
						.matches(&doc, head)
						.then_some((selector.specificity, selector.pseudo_element)),
					"{:?}",
					rule.source
				);
			}
		}
	}

	#[test]
	fn scope_proximity_and_limits_distinguish_chains_with_the_same_root() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"proximity.css",
			"@scope (.inner) to (.stop) {
				.outer .item { opacity: .25 }
				.outer .item { opacity: .5 }
			}
			@scope (.inner) to (.other) { .outer .item { opacity: .625 } }
			@scope (.outer) { .outer .item { opacity: .75 } }",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let outer = div(&mut doc, body, "outer");
		let inner = div(&mut doc, outer, "inner");
		let stop = div(&mut doc, inner, "stop");
		let item = div(&mut doc, stop, "item");
		restyle(&mut doc);
		// The ancestor in `.outer .item` lies outside the nearer scope.
		assert_eq!(opacity(&doc, item), 0.625);
		doc.add_class(stop, "other");
		restyle(&mut doc);
		assert_eq!(opacity(&doc, item), 0.75);
		doc.remove_class(stop, "stop");
		restyle(&mut doc);
		assert_eq!(opacity(&doc, item), 0.5);
	}

	#[test]
	fn nested_scope_rebinds_scope_for_roots_limits_and_subjects() {
		let mut doc = Document::new();
		let errors = doc.add_sheet(
			"nested.css",
			"@scope (.outer) {
				@scope (:scope > .inner) to (:scope > .stop) {
					:scope .item { opacity: .5 }
					:is(:scope) > .item { opacity: .25 }
				}
			}",
		);
		assert!(errors.is_empty(), "{errors:?}");
		let body = doc.body();
		let outer = div(&mut doc, body, "outer");
		let inner = div(&mut doc, outer, "inner");
		let visible = div(&mut doc, inner, "item");
		let stop = div(&mut doc, inner, "stop");
		let hidden = div(&mut doc, stop, "item");
		let other = div(&mut doc, body, "inner");
		let outside = div(&mut doc, other, "item");
		restyle(&mut doc);
		assert_eq!(opacity(&doc, visible), 0.25);
		assert_eq!(opacity(&doc, hidden), 1.0);
		assert_eq!(opacity(&doc, outside), 1.0);
	}

	#[test]
	fn component_context_separates_private_children_hosts_and_exported_parts() {
		let mut doc = Document::new();
		let body = doc.body();
		div(&mut doc, body, "before");
		let host = div(&mut doc, body, "outer");
		let nested = div(&mut doc, host, "inner");
		let private = div(&mut doc, nested, "private");
		let part = div(&mut doc, nested, "private");
		let leaf = div(&mut doc, part, "private");
		let outside = div(&mut doc, body, "private");
		doc.set_attr(nested, "data-component", "Inner");
		doc.set_attr(part, "data-component", "Leaf");
		doc.set_attr(part, "part", "icon label");
		doc.set_attr(leaf, "part", "label");
		const OUTER: Sheet = crate::css! { "outer.css" =>
			:host { opacity: .25 }
			.before + .outer { opacity: .125 }
			.private { opacity: .375 }
			.inner::part(label) { opacity: .5 }
			@scope (.inner:not(:has(.private))) { :scope { opacity: .75 } }
		};
		doc.attach_component_sheets(host, "Outer", &[OUTER]);
		restyle(&mut doc);
		assert_eq!(opacity(&doc, host), 0.25);
		assert_eq!(opacity(&doc, nested), 0.75);
		assert_eq!(opacity(&doc, private), 1.0);
		assert_eq!(opacity(&doc, part), 0.5);
		assert_eq!(opacity(&doc, leaf), 1.0);
		assert_eq!(opacity(&doc, outside), 1.0);
		doc.set_attr(nested, "data-component", "Outer");
		restyle(&mut doc);
		assert_eq!(opacity(&doc, private), 0.375);
	}

	#[test]
	fn inline_sheets_keep_cascade_order_and_nested_selectors() {
		const BASE: Sheet = crate::css! {
			.card {
				opacity: 0.25;
				&:hover { opacity: 0.75 }
			}
		};
		let mut doc = Document::new();
		// Inspection text is not an input to either registration or first match.
		let base = Sheet { css: "", ..BASE };
		doc.add_styles(&[base, crate::css!("override.css", ".card { opacity: 0.5 }")]);

		let body = doc.body();
		let card = div(&mut doc, body, "card");
		restyle(&mut doc);
		assert!((opacity(&doc, card) - 0.5).abs() < 1e-4);
		doc.remove_sheet("override.css");
		restyle(&mut doc);
		assert!((opacity(&doc, card) - 0.25).abs() < 1e-4);
		// Matching must not detach the compiler's rule buffers.
		const RULE: &crate::css::StyleRule = &BASE.compiled.rules.as_slice()[0];
		let registered = &doc.styles.sheets.last().unwrap().rules[0];
		assert!(std::ptr::eq(registered.source.as_slice(), RULE.selectors.as_slice()));
		assert!(std::ptr::eq(registered.declarations(), RULE.declarations.as_slice()));

		doc.nodes[card].element_state.set(ElementState::HOVER, true);
		doc.mark_style(card);
		restyle(&mut doc);
		assert!((opacity(&doc, card) - 0.75).abs() < 1e-4);
	}

	#[test]
	fn scope_bitmask_prunes_out_of_scope_rules_and_releases_on_removal() {
		let mut doc = Document::new();
		doc.remove_sheet("ua.css");
		assert!(
			doc.add_sheet(
				"scopes.css",
				"@scope (.card) { :scope { opacity: 0.5 } .item { color: red } }
				 @scope (.panel) to (.stop) { .item { color: blue } }",
			)
			.is_empty()
		);
		assert!(!doc.styles.index.scopes.is_empty());

		let card = doc.create(Tag::Div);
		doc.add_class(card, "card");
		let card_item = doc.create(Tag::Div);
		doc.add_class(card_item, "item");
		let outside = doc.create(Tag::Div);
		doc.add_class(outside, "item");
		let panel = doc.create(Tag::Div);
		doc.add_class(panel, "panel");
		let stop = doc.create(Tag::Div);
		doc.add_class(stop, "stop");
		let stopped_item = doc.create(Tag::Div);
		doc.add_class(stopped_item, "item");
		doc.append(doc.body(), card);
		doc.append(card, card_item);
		doc.append(doc.body(), outside);
		doc.append(doc.body(), panel);
		doc.append(panel, stop);
		doc.append(stop, stopped_item);
		restyle(&mut doc);

		let rules = &doc.styles.sheets.last().unwrap().rules;
		let card_scope_mask = rules[0].conditions.as_ref().unwrap().mask;
		let panel_scope_mask = rules[2].conditions.as_ref().unwrap().mask;
		assert_ne!(card_scope_mask, super::super::conditions::ScopeMask::EMPTY);
		assert_ne!(panel_scope_mask, super::super::conditions::ScopeMask::EMPTY);
		assert_ne!(card_scope_mask, panel_scope_mask);

		assert!(
			doc.styles
				.index
				.active_scopes(&doc, card)
				.contains(card_scope_mask)
		);
		assert!(
			doc.styles
				.index
				.active_scopes(&doc, card_item)
				.contains(card_scope_mask)
		);
		assert!(
			!doc
				.styles
				.index
				.active_scopes(&doc, outside)
				.contains(card_scope_mask)
		);
		assert!(
			!doc
				.styles
				.index
				.active_scopes(&doc, outside)
				.contains(panel_scope_mask)
		);
		assert_eq!(doc.nodes[card].style.cache.matched.len(), 1);
		assert_eq!(doc.nodes[card_item].style.cache.matched.len(), 1);
		assert!(doc.nodes[outside].style.cache.matched.is_empty());
		assert!(doc.nodes[stopped_item].style.cache.matched.is_empty());

		doc.remove_sheet("scopes.css");
		assert!(doc.styles.index.scopes.is_empty());
	}
}
