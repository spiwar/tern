//! Selector matching and cascading computed CSS longhands for static SVG
//! documents.

use std::{
	array,
	borrow::Cow,
	cell::{OnceCell, RefCell},
	iter,
	mem::ManuallyDrop,
	ptr,
	rc::Rc,
	sync::Arc,
};

use smallvec::SmallVec;
use stencil_css::{
	AttrSelector, ClipShape, CssWide, DeclValue, Declaration, FilterFn, FontFamily,
	FontLengthMetrics, GenericFamily, Keyword as K, Length, MediaEnv, MediaQuery,
	ParsedSelectorTree, Position, Property as P, PseudoClass, Scheme, Selector, SelectorMatcher,
	SelectorTree, ShapeRadius, Unit, Value, contains_var, for_each_var, parse_inline,
	parse_stylesheet, resolve_unresolved, substitute_vars,
	svg::{parse_presentation_with_dpi, presentation_property},
};
use stencil_hash::HashMap;
use stencil_math::{Affine2, Size};
use stencil_xml::{Node, RootTag, SVG_NS, XML_NS};

use crate::{
	Typesetter,
	eval::{self, Style, walk::style_units},
	options::{DEFAULT_FONT_SIZE, Options},
	tree::{ImageRendering, ShapeRendering, TextRendering},
	units::{UnitsContext, parse_transform_attribute},
};

/// Traverses the immutable XML tree directly, without copying names or nodes.
struct SvgSelectorTree<'a, 'input>(Option<Node<'a, 'input>>);

impl<'a, 'input> SelectorTree for SvgSelectorTree<'a, 'input> {
	type Element = Node<'a, 'input>;

	fn parent(&self, node: Self::Element) -> Option<Self::Element> {
		node.parent_element()
	}

	fn children(&self, node: Self::Element) -> impl Iterator<Item = Self::Element> {
		node.children().filter(Node::is_element)
	}

	fn preceding(&self, node: Self::Element) -> impl Iterator<Item = Self::Element> {
		iter::successors(node.prev_sibling_element(), Node::prev_sibling_element)
	}

	fn following(&self, node: Self::Element) -> impl Iterator<Item = Self::Element> + Clone {
		iter::successors(node.next_sibling_element(), Node::next_sibling_element)
	}

	fn is_root(&self, node: Self::Element) -> bool {
		node.parent().is_some_and(|n| n.is_root())
	}

	fn is_empty(&self, node: Self::Element) -> bool {
		!node
			.children()
			.any(|n| n.is_element() || n.is_text() && n.text().is_some_and(|s| !s.is_empty()))
	}

	fn same_type(&self, first: Self::Element, second: Self::Element) -> bool {
		let (a, b) = (first.tag_name(), second.tag_name());
		a.namespace() == b.namespace() && a.name().eq_ignore_ascii_case(b.name())
	}
}

impl ParsedSelectorTree for SvgSelectorTree<'_, '_> {
	fn is_element(&self, node: Self::Element) -> bool {
		node.is_element()
	}

	fn has_tag(&self, node: Self::Element, tag: &str) -> bool {
		node.tag_name().name().eq_ignore_ascii_case(tag)
	}

	fn has_id(&self, node: Self::Element, id: &str) -> bool {
		node.attribute("id") == Some(id)
	}

	fn has_class(&self, node: Self::Element, class: &str) -> bool {
		node
			.attribute("class")
			.is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == class))
	}

	fn matches_attribute(&self, node: Self::Element, selector: &AttrSelector) -> bool {
		selector.matches(
			node
				.attributes()
				.find(|attr| {
					attr.namespace().is_none() && attr.name().eq_ignore_ascii_case(&selector.name)
				})
				.map(|attr| attr.value()),
		)
	}

	fn matches_state(&self, n: Self::Element, state: &PseudoClass) -> bool {
		*state == PseudoClass::Scope && self.0.map_or_else(|| self.is_root(n), |scope| scope == n)
	}
}

#[cfg(test)]
fn matches_selector(node: Node<'_, '_>, selector: &Selector) -> bool {
	SelectorMatcher(SvgSelectorTree(None)).matches_selector(selector, node, None)
}

struct Rule {
	selector:     Selector,
	declarations: Rc<[Declaration]>,
	media:        Option<MediaQuery>,
	scopes:       Option<Rc<[stencil_css::RuleCondition]>>,
	tier:         u8,
}

/// The selector index for all embedded stylesheets and the optional overriding
/// author sheet.
#[derive(Default)]
pub(super) struct StyleIndex {
	rules:     Vec<Rule>,
	by_id:     HashMap<String, Vec<usize>>,
	by_class:  HashMap<String, Vec<usize>>,
	by_tag:    HashMap<String, Vec<usize>>,
	universal: Vec<usize>,
}

impl StyleIndex {
	/// Parses CSS `<style>` elements in document order, then the optional
	/// override sheet.
	#[cfg(test)]
	fn new(document: &stencil_xml::Document<'_>, style_sheet: Option<&str>) -> Self {
		let mut index = Self::default();
		let bare_svg = document.root_element().tag_name().namespace().is_none();
		for node in document.descendants().filter(|n| n.has_tag_name("style")) {
			index.add_element(node, bare_svg);
		}
		index.add_override(style_sheet);
		index
	}

	/// Adds the contents of a `<style>` element in document order.
	pub(super) fn add_element(&mut self, node: Node<'_, '_>, bare_svg: bool) {
		let namespace = node.tag_name().namespace();
		if !(namespace == Some(SVG_NS) || bare_svg && namespace.is_none())
			|| node.attribute("type").is_some_and(|s| {
				let s = s.trim();
				!s.is_empty() && !s.eq_ignore_ascii_case(stencil_filetype::mime::TEXT_CSS)
			}) {
			return;
		}
		let mut chunks = node
			.children()
			.filter(Node::is_text)
			.filter_map(|n| n.text());
		if let Some(first) = chunks.next() {
			let mut text = Cow::Borrowed(first);
			for chunk in chunks {
				text.to_mut().push_str(chunk);
			}
			self.add_sheet(&text, 1);
		}
	}

	/// Adds the optional author stylesheet after the embedded stylesheets.
	pub(super) fn add_override(&mut self, sheet: Option<&str>) {
		if let Some(sheet) = sheet {
			self.add_sheet(sheet, 2);
		}
	}

	fn add_sheet(&mut self, text: &str, tier: u8) {
		let (sheet, _) = parse_stylesheet(text, "");
		for rule in sheet.rules {
			// A static image has no first-presentation animation timeline and
			// its SVG shape tree contains no CSS query-container layout boxes.
			if rule.declarations.is_empty()
				|| rule.starting
				|| rule
					.conditions
					.iter()
					.any(|c| matches!(c, stencil_css::RuleCondition::Container(_)))
			{
				continue;
			}
			let scopes = (!rule.conditions.is_empty()).then(|| Rc::from(rule.conditions.into_vec()));
			let declarations: Rc<[_]> = rule.declarations.into_vec().into();
			for selector in rule.selectors {
				let Some((_, subject)) = selector.parts.last() else {
					continue;
				};
				if selector.pseudo_element.is_some() {
					continue;
				}
				let bucket = if let Some(id) = &subject.id {
					self.by_id.entry(id.to_string()).or_default()
				} else if let Some(class) = subject.classes.first() {
					self.by_class.entry(class.to_string()).or_default()
				} else if let Some(tag) = &subject.tag {
					self.by_tag.entry(tag.to_string()).or_default()
				} else {
					&mut self.universal
				};
				bucket.push(self.rules.len());
				self.rules.push(Rule {
					selector,
					declarations: Rc::clone(&declarations),
					media: rule.media,
					scopes: scopes.clone(),
					tier,
				});
			}
		}
	}

	fn for_each_match<'a>(
		&'a self,
		node: Node<'_, '_>,
		media: &MediaEnv,
		mut visit: impl FnMut(usize, &'a Rule, u32),
	) {
		if self.rules.is_empty() {
			return;
		}
		let mut match_bucket = |bucket: &[usize]| {
			for &i in bucket {
				let rule = &self.rules[i];
				if rule.media.is_some_and(|q| !q.matches(media)) {
					continue;
				}
				let mut root = None;
				let mut proximity = 0;
				let mut included = true;
				for condition in rule.scopes.as_deref().unwrap_or_default() {
					let stencil_css::RuleCondition::Scope { roots, limits } = condition else {
						unreachable!()
					};
					let outer = root.unwrap_or_else(|| node.document().root_element());
					let selector = SelectorMatcher(SvgSelectorTree(root));
					let found = stencil_css::scoped_ancestor(
						node,
						outer,
						|n| n.parent_element(),
						|n| {
							roots.is_empty() && outer == n
								|| roots.iter().any(|s| selector.matches_selector(s, n, None))
						},
						(!limits.is_empty()).then_some(|n, r| {
							limits.iter().any(|s| {
								SelectorMatcher(SvgSelectorTree(Some(r))).matches_selector(s, n, None)
							})
						}),
					);
					let Some((r, hops)) = found else {
						included = false;
						break;
					};
					root = Some(r);
					proximity = u32::MAX - hops;
				}
				if included
					&& SelectorMatcher(SvgSelectorTree(root)).matches_selector(
						&rule.selector,
						node,
						None,
					) {
					visit(i, rule, proximity);
				}
			}
		};
		if !self.by_id.is_empty()
			&& let Some(bucket) = node.attribute("id").and_then(|id| self.by_id.get(id))
		{
			match_bucket(bucket);
		}
		if !self.by_class.is_empty()
			&& let Some(classes) = node.attribute("class")
		{
			for class in classes.split_ascii_whitespace() {
				if let Some(bucket) = self.by_class.get(class) {
					match_bucket(bucket);
				}
			}
		}
		if !self.by_tag.is_empty() {
			let tag = node.tag_name().name();
			let key = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
				Cow::Owned(tag.to_ascii_lowercase())
			} else {
				Cow::Borrowed(tag)
			};
			if let Some(bucket) = self.by_tag.get(key.as_ref()) {
				match_bucket(bucket);
			}
		}
		match_bucket(&self.universal);
	}
}

// Only longhands used by the SVG evaluator or its hosts participate in this
// cascade.
const PROPERTIES: &[P] = &[
	P::Color,
	P::Fill,
	P::Stroke,
	P::FontSize,
	P::FontFamily,
	P::FontWeight,
	P::FontStyle,
	P::FontStretch,
	P::FontVariationSettings,
	P::FontOpticalSizing,
	P::WritingMode,
	P::LineHeight,
	P::StopColor,
	P::FloodColor,
	P::Transform,
	P::TransformOrigin,
	P::TransformBox,
	P::Translate,
	P::Rotate,
	P::Scale,
	P::PaintOrder,
	P::Display,
	P::Visibility,
	P::Opacity,
	P::FillOpacity,
	P::FillRule,
	P::ClipRule,
	P::StrokeWidth,
	P::StrokeOpacity,
	P::StrokeLinecap,
	P::StrokeLinejoin,
	P::StrokeMiterlimit,
	P::StrokeDasharray,
	P::StrokeDashoffset,
	P::VectorEffect,
	P::ClipPath,
	P::MaskImage,
	P::MaskType,
	P::Filter,
	P::BackdropFilter,
	P::MarkerStart,
	P::MarkerMid,
	P::MarkerEnd,
	P::StopOpacity,
	P::FloodOpacity,
	P::LightingColor,
	P::MixBlendMode,
	P::Isolation,
	P::BackgroundColor,
	P::PointerEvents,
	P::Cursor,
	P::ShapeRendering,
	P::TextRendering,
	P::ImageRendering,
	P::ColorInterpolation,
	P::ColorInterpolationFilters,
	P::Width,
	P::Height,
	P::Rx,
	P::Ry,
	P::D,
	P::Cx,
	P::Cy,
	P::R,
	P::X,
	P::Y,
	P::OverflowX,
	P::OverflowY,
	P::WhiteSpace,
	P::LetterSpacing,
	P::WordSpacing,
	P::FontVariantCaps,
	P::FontVariantLigatures,
	P::FontVariantNumeric,
	P::FontVariantEmoji,
	P::FontKerning,
	P::TextDecorationLine,
	P::TextDecorationStyle,
	P::TextDecorationColor,
	P::TextAnchor,
	P::DominantBaseline,
	P::AlignmentBaseline,
	P::BaselineShift,
	P::Direction,
	P::UnicodeBidi,
];
const COUNT: usize = PROPERTIES.len();
const INHERITED: u128 = {
	let mut mask = 0;
	let mut i = 0;
	while i < COUNT {
		if PROPERTIES[i].builtin_inherited() {
			mask |= 1 << i;
		}
		i += 1;
	}
	mask
};
const SLOTS: [u8; P::LONGHAND_CAPACITY] = {
	let mut slots = [u8::MAX; P::LONGHAND_CAPACITY];
	let mut i = 0;
	while i < COUNT {
		slots[PROPERTIES[i].index()] = i as u8;
		i += 1;
	}
	slots
};

fn slot(property: P) -> Option<usize> {
	let slot = *SLOTS.get(property.index())?;
	(slot != u8::MAX).then_some(usize::from(slot))
}

/// The CSS defaults, after adding the initial values supplied by the SVG
/// loader.
#[derive(Debug)]
struct Defaults {
	css:         Rc<[Value; COUNT]>,
	font_size:   Value,
	font_family: Value,
	rendering:   [Value; 3],
}

thread_local! {
	// Share defaults across documents on each parsing thread.
	static INITIAL: Rc<[Value; COUNT]> = Rc::new(array::from_fn(|i| match PROPERTIES[i] {
		P::TransformOrigin => Value::Position(Position { x: Length::ZERO, y: Length::ZERO }),
		// With no authored override, decorations use the text paint.
		P::TextDecorationColor => Value::Keyword(K::None),
		property => property.initial().expect("an SVG longhand has an initial value"),
	}));
	static DEFAULTS: Rc<Defaults> = Rc::new(Defaults::new(&Options::default()));
	static EMPTY_CUSTOM: Rc<HashMap<String, String>> = Rc::default();
}

impl Defaults {
	fn shared(options: &Options<'_>) -> Rc<Self> {
		DEFAULTS.with(|standard| {
			let Value::FontFamilies(families) = &standard.font_family else {
				unreachable!("default font is a family list")
			};
			if options.font_size == DEFAULT_FONT_SIZE
				&& matches!(
					families.as_ref(),
					[FontFamily::Named(name)] if *name == options.font_family
				)
				&& options.shape_rendering == ShapeRendering::GeometricPrecision
				&& options.text_rendering == TextRendering::OptimizeLegibility
				&& options.image_rendering == ImageRendering::OptimizeQuality
			{
				Rc::clone(standard)
			} else {
				Rc::new(Self::new(options))
			}
		})
	}

	fn new(options: &Options<'_>) -> Self {
		Self {
			css:         INITIAL.with(Rc::clone),
			font_size:   Value::Length(Length::Px(options.font_size)),
			font_family: Value::FontFamilies([default_family(&options.font_family)].into()),
			rendering:   [
				Value::Keyword(match options.shape_rendering {
					ShapeRendering::OptimizeSpeed => K::OptimizeSpeed,
					ShapeRendering::CrispEdges => K::CrispEdges,
					ShapeRendering::GeometricPrecision => K::GeometricPrecision,
				}),
				Value::Keyword(match options.text_rendering {
					TextRendering::OptimizeSpeed => K::OptimizeSpeed,
					TextRendering::OptimizeLegibility => K::OptimizeLegibility,
					TextRendering::GeometricPrecision => K::GeometricPrecision,
				}),
				Value::Keyword(match options.image_rendering {
					ImageRendering::OptimizeQuality => K::Auto,
					ImageRendering::OptimizeSpeed => K::OptimizeSpeed,
					ImageRendering::Smooth => K::Smooth,
					ImageRendering::HighQuality => K::HighQuality,
					ImageRendering::CrispEdges => K::CrispEdges,
					ImageRendering::Pixelated => K::Pixelated,
				}),
			],
		}
	}

	fn get(&self, property: P, i: usize) -> &Value {
		match property {
			P::FontSize => &self.font_size,
			P::FontFamily => &self.font_family,
			P::ShapeRendering => &self.rendering[0],
			P::TextRendering => &self.rendering[1],
			P::ImageRendering => &self.rendering[2],
			_ => &self.css[i],
		}
	}
}

fn default_family(name: &str) -> FontFamily {
	let generic = [
		("serif", GenericFamily::Serif),
		("sans-serif", GenericFamily::SansSerif),
		("monospace", GenericFamily::Monospace),
		("cursive", GenericFamily::Cursive),
		("fantasy", GenericFamily::Fantasy),
	];
	if let Some((_, family)) = generic
		.into_iter()
		.find(|(keyword, _)| name.eq_ignore_ascii_case(keyword))
	{
		FontFamily::Generic(family)
	} else {
		FontFamily::Named(name.into())
	}
}

// Keep scalar overrides inline; share lists, URLs and calculations so
// inheritance does not copy their payloads. Initial and reset values need no
// per-element entry.
#[derive(Clone, Debug)]
enum StoredValue {
	// Style::get lends a Value even for these payloads, none of which own
	// memory. Do not run Value's destructor on them.
	Scalar(ManuallyDrop<Value>),
	Inline(Value),
	Shared(Rc<Value>),
	Rule(Rc<[Declaration]>, usize),
}

impl StoredValue {
	fn new(
		value: Cow<'_, Value>,
		source: Option<(&Rc<[Declaration]>, usize)>,
		inherited: bool,
	) -> Self {
		if matches!(
			value.as_ref(),
			Value::Keyword(_)
				| Value::Number(_)
				| Value::Color(_)
				| Value::Ident(_)
				| Value::Length(Length::Px(_) | Length::Percent(_))
		) {
			return Self::Scalar(ManuallyDrop::new(value.into_owned()));
		}
		let share = match value.as_ref() {
			Value::Dashes(_)
			| Value::Filters(_)
			| Value::Transforms(_)
			| Value::Url(_)
			| Value::PaintUrl(_)
			| Value::Length(Length::Calc(_))
			| Value::ClipPath(_) => true,
			Value::Position(p) => matches!(p.x, Length::Calc(_)) || matches!(p.y, Length::Calc(_)),
			_ => false,
		};
		if !share {
			return Self::Inline(value.into_owned());
		}
		if let (Cow::Borrowed(value), Some((declarations, i))) = (&value, source)
			&& let DeclValue::Value(authored) = &declarations[i].value
			&& ptr::eq(*value, authored)
		{
			return Self::Rule(Rc::clone(declarations), i);
		}
		if inherited {
			Self::Shared(Rc::new(value.into_owned()))
		} else {
			Self::Inline(value.into_owned())
		}
	}

	fn value(&self) -> &Value {
		match self {
			Self::Scalar(value) => value,
			Self::Inline(value) => value,
			Self::Shared(value) => value,
			Self::Rule(declarations, i) => match &declarations[*i].value {
				DeclValue::Value(value) => value,
				_ => unreachable!("only computed rule values are shared"),
			},
		}
	}
}

#[derive(Clone, Copy, Debug, Default)]
struct Slots(u128);

impl Slots {
	const fn add(&mut self, slot: usize) {
		self.0 |= 1 << slot;
	}

	fn index(self, slot: usize) -> Option<usize> {
		let bit = 1 << slot;
		(self.0 & bit != 0).then(|| (self.0 & (bit - 1)).count_ones() as usize)
	}
}

impl IntoIterator for Slots {
	type IntoIter = SlotIter;
	type Item = usize;

	fn into_iter(self) -> Self::IntoIter {
		SlotIter(self.0)
	}
}

struct SlotIter(u128);

impl Iterator for SlotIter {
	type Item = usize;

	fn next(&mut self) -> Option<usize> {
		if self.0 == 0 {
			return None;
		}
		let slot = self.0.trailing_zeros() as usize;
		self.0 &= self.0 - 1;
		Some(slot)
	}
}

#[derive(Debug, Default)]
struct Store {
	slots:  Slots,
	values: SmallVec<[StoredValue; 4]>,
}

impl Store {
	fn get(&self, slot: usize) -> Option<&StoredValue> {
		Some(&self.values[self.slots.index(slot)?])
	}

	fn push(&mut self, slot: usize, value: StoredValue) {
		debug_assert!(self.slots.0 < (1 << slot));
		self.slots.add(slot);
		self.values.push(value);
	}
}

const FONT_METRIC_PROPERTIES: [P; 6] = [
	P::FontFamily,
	P::FontStyle,
	P::FontWeight,
	P::FontStretch,
	P::FontVariationSettings,
	P::FontOpticalSizing,
];

type FontMetricKey = [Value; FONT_METRIC_PROPERTIES.len()];

struct FontMetricsCache {
	typesetter: Arc<dyn Typesetter>,
	faces:      RefCell<Vec<(FontMetricKey, f32, FontLengthMetrics)>>,
}

impl FontMetricsCache {
	fn get(&self, style: &ComputedStyle) -> FontLengthMetrics {
		let key = FONT_METRIC_PROPERTIES.map(|property| style.get(property));
		let size = style.font_size();
		let mut faces = self.faces.borrow_mut();
		if let Some((_, _, metrics)) = faces.iter().find(|(cached, cached_size, metrics)| {
			(!metrics.uses_optical_size || *cached_size == size)
				&& key.iter().zip(cached).all(|(&a, b)| a == b)
		}) {
			return *metrics;
		}
		let mut font = eval::font(style);
		let Value::FontFamilies(fallback) = &style.shared.defaults.font_family else {
			unreachable!("default font is a family list")
		};
		if !matches!(key[0], Value::FontFamilies(families) if families.contains(&fallback[0])) {
			let fallback = eval::style::font_family(&fallback[0]);
			if !font.families.contains(&fallback) {
				font.families.push(fallback);
			}
		}
		let metrics = self.typesetter.length_metrics(&font, size);
		faces.push((key.map(Value::clone), size, metrics));
		metrics
	}
}

// A complete computed style when there are no local overrides. Non-inherited
// longhands and SVG attribute transforms are never part of the shared state.
struct InheritedStyle {
	values:       Store,
	defaults:     Rc<Defaults>,
	font_cache:   Option<Rc<FontMetricsCache>>,
	font_metrics: OnceCell<FontLengthMetrics>,
}

/// SVG computed longhands; children share the immutable inherited state until
/// they change it, but always reset their own local values.
pub(super) struct ComputedStyle {
	shared:                 Rc<InheritedStyle>,
	local:                  Store,
	custom_props:           Rc<HashMap<String, String>>,
	viewport:               Size,
	media:                  Option<MediaEnv>,
	presentation_transform: Option<Affine2>,
}

impl Style for ComputedStyle {
	fn font_length_metrics(&self) -> FontLengthMetrics {
		self
			.shared
			.font_cache
			.as_ref()
			.map_or_else(FontLengthMetrics::default, |cache| {
				*self.shared.font_metrics.get_or_init(|| cache.get(self))
			})
	}

	fn get(&self, property: P) -> &Value {
		let i = slot(property).expect("an SVG style longhand");
		self
			.overrides(i)
			.map_or_else(|| self.shared.defaults.get(property, i), StoredValue::value)
	}

	fn viewport(&self) -> Size {
		self.viewport
	}
}

impl ComputedStyle {
	fn overrides(&self, i: usize) -> Option<&StoredValue> {
		let store = if INHERITED & (1 << i) != 0 {
			&self.shared.values
		} else {
			&self.local
		};
		store.get(i)
	}

	/// Creates the style of the synthetic parent of the document element.
	pub(super) fn root_defaults(options: &Options<'_>) -> Self {
		let mut values = Store::default();
		let color = options
			.current_color
			.map_or(Value::Keyword(K::CurrentColor), |rgb| Value::Color(rgb.into()));
		values.push(slot(P::Color).unwrap(), StoredValue::Scalar(ManuallyDrop::new(color)));
		Self {
			shared:                 Rc::new(InheritedStyle {
				values,
				defaults: Defaults::shared(options),
				font_cache: options.typesetter.as_ref().map(|typesetter| {
					Rc::new(FontMetricsCache {
						typesetter: Arc::clone(typesetter),
						faces:      RefCell::default(),
					})
				}),
				font_metrics: OnceCell::new(),
			}),
			local:                  Store::default(),
			custom_props:           if options.properties.is_empty() {
				EMPTY_CUSTOM.with(Rc::clone)
			} else {
				let mut remaining = MAX_CUSTOM_BYTES;
				let mut props = HashMap::<String, String>::default();
				for (name, value) in &options.properties {
					let refund = props.get(name).map_or(0, |old| name.len() + old.len());
					if let Some(left) = (remaining + refund).checked_sub(name.len() + value.len()) {
						remaining = left;
						props.insert(name.clone(), value.clone());
					}
				}
				Rc::new(props)
			},
			viewport:               Size::default(),
			media:                  None,
			presentation_transform: None,
		}
	}

	/// Cascades a node's presentation attributes, matched rules and inline
	/// declarations.
	pub(super) fn resolve(
		index: &StyleIndex,
		node: Node<'_, '_>,
		parent: &Self,
		units: &UnitsContext,
		color_scheme: Scheme,
	) -> Self {
		let media = parent.media.unwrap_or_else(|| MediaEnv {
			width: units.viewport.w,
			height: units.viewport.h,
			color_scheme,
			..MediaEnv::default()
		});
		if index.rules.is_empty() {
			let mut presentation = Presentation::default();
			let inline = presentation_attributes(node, |property, declaration, input| {
				presentation.set(property, declaration, input);
			});
			if let Some(inline) = inline {
				return Self::resolve_author(
					index,
					node,
					parent,
					units,
					media,
					Some((presentation, inline)),
				);
			}
			let custom = &parent.custom_props;
			return Self::settle(
				node,
				parent,
				units,
				media,
				&mut Selected::presented(&presentation, custom, media.color_scheme),
				custom,
			);
		}
		Self::resolve_author(index, node, parent, units, media, None)
	}

	fn resolve_author(
		index: &StyleIndex,
		node: Node<'_, '_>,
		parent: &Self,
		units: &UnitsContext,
		media: MediaEnv,
		presentation: Option<(Presentation<'_>, &str)>,
	) -> Self {
		// The declarations must outlive the cascade's references to them.
		let inline;
		let mut cascade = Cascade::<false>::default();
		let text = if let Some((presentation, text)) = presentation {
			// The sparse pass already chose the last hint for each slot.
			for (i, input) in presentation.active.into_iter().zip(presentation.winners) {
				cascade.set(PROPERTIES[i], PRESENTATION, input);
			}
			Some(text)
		} else {
			presentation_attributes(node, |property, declaration, input| {
				cascade.set(property, Rank { declaration, ..PRESENTATION }, input);
			})
		};
		inline = text.map_or_else(Vec::new, |text| parse_inline(text, None));
		index.for_each_match(node, &media, |order, rule, proximity| {
			cascade.declarations(
				Declarations::Rule(&rule.declarations),
				rule.tier,
				rule.selector.specificity,
				proximity,
				order,
			);
		});
		cascade.declarations(Declarations::Inline(&inline), 3, 0, 0, 0);
		let custom = (!cascade.custom.is_empty())
			.then(|| Rc::new(compute_custom(&cascade.custom, &parent.custom_props)));
		let custom = custom.as_ref().unwrap_or(&parent.custom_props);
		Self::settle(
			node,
			parent,
			units,
			media,
			&mut Selected::new(&cascade, custom, media.color_scheme),
			custom,
		)
	}

	fn settle(
		node: Node<'_, '_>,
		parent: &Self,
		units: &UnitsContext,
		media: MediaEnv,
		selected: &mut Selected<'_, '_>,
		custom_props: &Rc<HashMap<String, String>>,
	) -> Self {
		let root_origin = node.has_tag_name("svg")
			&& node
				.parent_element()
				.is_none_or(|n| n.has_tag_name("foreignObject"));
		let origin_slot = slot(P::TransformOrigin).unwrap();
		let transform_slot = slot(P::Transform).unwrap();
		let mut active = selected.active;
		let changes_inheritance = active.0 & INHERITED != 0;
		let initial = &parent.shared.defaults;
		let mut style = Self {
			shared:                 if changes_inheritance {
				Rc::new(InheritedStyle {
					values:       Store::default(),
					defaults:     Rc::clone(initial),
					font_cache:   parent.shared.font_cache.clone(),
					font_metrics: OnceCell::new(),
				})
			} else {
				Rc::clone(&parent.shared)
			},
			local:                  Store::default(),
			custom_props:           Rc::clone(custom_props),
			viewport:               units.viewport,
			media:                  Some(media),
			presentation_transform: None,
		};
		if active.0 == 0 && !root_origin {
			return style;
		}

		let root = node.parent_element().is_none();
		let font_size = if active.0 & (1 << slot(P::FontSize).unwrap()) != 0 {
			let mut parent_units = style_units(*units, parent);
			if root {
				parent_units.root_style = Some(parent);
			}
			compute_font_size(selected, &parent_units, initial_font_size(initial), root)
		} else {
			parent.font_size()
		};
		let units = UnitsContext {
			font_size,
			root_font_size: if root {
				font_size
			} else {
				units.root_font_size
			},
			x_height: font_size * 0.5,
			..*units
		};
		let root_origin_value =
			Value::Position(Position { x: Length::Percent(50.0), y: Length::Percent(50.0) });
		if changes_inheritance {
			active.0 |= parent.shared.values.slots.0;
		}
		if root_origin {
			active.add(origin_slot);
		}
		let mut presentation_transform = None;
		for i in active {
			let property = PROPERTIES[i];
			let inherited_property = INHERITED & (1 << i) != 0;
			let units = UnitsContext {
				font_style: Some(&style),
				root_style: if root { Some(&style) } else { units.root_style },
				..units
			};
			let value = if property == P::FontSize {
				Some(Cow::Owned(Value::Length(Length::Px(font_size))))
			} else if i == transform_slot {
				match selected.transform(i, &units) {
					SelectedTransform::Attribute(matrix) => {
						presentation_transform = Some(matrix);
						None
					},
					SelectedTransform::Css(value) => {
						if matches!(value.as_deref(), Some(Value::Wide(CssWide::Inherit))) {
							presentation_transform = parent.presentation_transform;
						}
						value
					},
				}
			} else {
				selected.value(i, &units)
			};
			let value = value.filter(|value| valid(property, value));
			let inherit = match value.as_deref() {
				Some(Value::Wide(CssWide::Inherit)) => true,
				Some(Value::Keyword(K::CurrentColor)) if property == P::Color => true,
				Some(Value::Wide(CssWide::Unset)) | None => inherited_property,
				_ => false,
			};
			let stored = if inherit {
				parent.overrides(i).cloned()
			} else {
				let value = value.filter(|value| {
					!(matches!(value.as_ref(), Value::Wide(_))
						|| matches!(property, P::ShapeRendering | P::TextRendering | P::ImageRendering)
							&& matches!(value.as_ref(), Value::Keyword(K::Auto)))
				});
				let value = value.or_else(|| {
					(i == origin_slot && root_origin).then_some(Cow::Borrowed(&root_origin_value))
				});
				value.and_then(|value| {
					let value = compute_value(property, value, parent, &units);
					(value.as_ref() != initial.get(property, i))
						.then(|| StoredValue::new(value, selected.rule_source(i), inherited_property))
				})
			};
			if let Some(value) = stored {
				let values = if inherited_property {
					&mut Rc::get_mut(&mut style.shared)
						.expect("a new inherited set")
						.values
				} else {
					&mut style.local
				};
				values.push(i, value);
			}
		}
		style.presentation_transform = presentation_transform;
		style
	}

	/// Returns the winning SVG transform attribute.
	pub(super) const fn attribute_transform(&self) -> Option<Affine2> {
		self.presentation_transform
	}
}

fn initial_font_size(defaults: &Defaults) -> f32 {
	let Value::Length(Length::Px(size)) = defaults.font_size else {
		unreachable!("initial font size is in px")
	};
	size
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
	important:   bool,
	tier:        u8,
	specificity: u32,
	proximity:   u32,
	rule:        usize,
	declaration: usize,
}

const PRESENTATION: Rank = Rank {
	important:   false,
	tier:        0,
	specificity: 0,
	proximity:   0,
	rule:        0,
	declaration: 0,
};

#[derive(Clone, Copy)]
struct Ranked<T> {
	rank:  Rank,
	value: T,
}

#[derive(Clone, Copy)]
enum Input<'a> {
	Presentation(&'a str, Option<P>),
	Keyword(K),
	Inline(&'a Declaration),
	Rule(&'a Rc<[Declaration]>, usize),
}

#[derive(Clone, Copy)]
enum Declarations<'a> {
	Inline(&'a [Declaration]),
	Rule(&'a Rc<[Declaration]>),
}

/// Resolves only sizing declarations present on the root start tag.
pub(super) fn root_dimensions(
	root: &RootTag<'_>,
	mut units: UnitsContext<'static>,
) -> ([Option<f32>; 2], UnitsContext<'static>) {
	// Declared first: the cascade borrows the parsed declarations until it
	// drops.
	let declarations;
	let mut cascade = Cascade::<true>::default();
	let mut inline = None;
	for attr in root.attributes() {
		if attr.namespace().is_none() {
			let property = match attr.name() {
				"width" => P::Width,
				"height" => P::Height,
				"font-size" => P::FontSize,
				"writing-mode" => P::WritingMode,
				"style" => {
					inline = Some(attr.value());
					continue;
				},
				_ => continue,
			};
			cascade.set(property, PRESENTATION, Input::Presentation(attr.value(), None));
		}
	}
	declarations = inline.map_or_else(Vec::new, |text| parse_inline(text, None));
	cascade.declarations(Declarations::Inline(&declarations), 3, 0, 0, 0);
	let custom = compute_custom(&cascade.custom, &HashMap::default());
	let mut selected = Selected::new(&cascade, &custom, MediaEnv::default().color_scheme);
	let inherited = units;
	let normal = Value::Keyword(K::Normal);
	let mut style = RootSizing {
		font_size:    Value::Length(Length::Px(units.font_size)),
		writing_mode: selected
			.value(slot(P::WritingMode).unwrap(), &units)
			.unwrap_or(Cow::Borrowed(&normal)),
		line_height:  Cow::Borrowed(&normal),
		viewport:     units.viewport,
	};
	let parent_units = UnitsContext { root_style: Some(&style), ..units };
	let size = compute_font_size(&mut selected, &parent_units, DEFAULT_FONT_SIZE, false);
	units.font_size = size;
	units.root_font_size = size;
	units.x_height = size * 0.5;
	style.font_size = Value::Length(Length::Px(size));
	let sizing_units = UnitsContext { font_style: Some(&style), root_style: Some(&style), ..units };
	style.line_height = match selected.value(slot(P::LineHeight).unwrap(), &sizing_units) {
		Some(value) => match value.as_ref() {
			Value::Length(l) => {
				Cow::Owned(Value::Length(Length::Px(sizing_units.resolve_line_height(l, &inherited))))
			},
			_ => value,
		},
		None => Cow::Borrowed(&normal),
	};
	let sizing_units = UnitsContext { font_style: Some(&style), root_style: Some(&style), ..units };
	let dimensions =
		[(P::Width, units.viewport.w), (P::Height, units.viewport.h)].map(|(property, basis)| {
			let value = selected.value(slot(property).unwrap(), &sizing_units)?;
			let Value::Length(length) = value.as_ref() else {
				return None;
			};
			let size = sizing_units.resolve_length(length, basis);
			(size.is_finite() && size >= 0.0).then_some(size)
		});
	(dimensions, units)
}

struct RootSizing<'a> {
	font_size:    Value,
	writing_mode: Cow<'a, Value>,
	line_height:  Cow<'a, Value>,
	viewport:     Size,
}

impl Style for RootSizing<'_> {
	fn get(&self, property: P) -> &Value {
		match property {
			P::FontSize => &self.font_size,
			P::WritingMode => &self.writing_mode,
			P::LineHeight => &self.line_height,
			_ => unreachable!("the intrinsic size reader only accesses sizing longhands"),
		}
	}

	fn viewport(&self) -> Size {
		self.viewport
	}
}

#[derive(Default)]
struct Presentation<'a> {
	active:  Slots,
	winners: SmallVec<[Input<'a>; 6]>,
}

impl<'a> Presentation<'a> {
	fn set(&mut self, property: P, declaration: usize, input: Input<'a>) {
		let Some(i) = slot(property) else { return };
		let bit = 1 << i;
		let rank = (self.active.0 & (bit - 1)).count_ones() as usize;
		if self.active.0 & bit != 0 {
			// UA and xml:space hints are lower priority regardless of XML order.
			if declaration != 0 {
				self.winners[rank] = input;
			}
		} else {
			self.active.0 |= bit;
			self.winners.insert(rank, input);
		}
	}
}

struct Cascade<'a, const SIZING_ONLY: bool> {
	winners: SmallVec<[Ranked<Input<'a>>; 6]>,
	indices: [u8; COUNT],
	active:  Slots,
	custom:  HashMap<&'a str, Ranked<&'a str>>,
}

impl<const SIZING_ONLY: bool> Default for Cascade<'_, SIZING_ONLY> {
	fn default() -> Self {
		Self {
			winners: SmallVec::new(),
			indices: [u8::MAX; COUNT],
			active:  Slots::default(),
			custom:  HashMap::default(),
		}
	}
}

impl<'a, const SIZING_ONLY: bool> Cascade<'a, SIZING_ONLY> {
	fn set(&mut self, property: P, rank: Rank, value: Input<'a>) {
		if SIZING_ONLY
			&& !matches!(property, P::Width | P::Height | P::FontSize | P::WritingMode | P::LineHeight)
		{
			return;
		}
		if let Some(i) = slot(property) {
			if let Some(winner) = self.winners.get_mut(usize::from(self.indices[i])) {
				if rank >= winner.rank {
					*winner = Ranked { rank, value };
				}
			} else {
				self.indices[i] = self.winners.len() as u8;
				self.winners.push(Ranked { rank, value });
				self.active.add(i);
			}
		}
	}

	fn declarations(
		&mut self,
		source: Declarations<'a>,
		tier: u8,
		specificity: u32,
		proximity: u32,
		rule: usize,
	) {
		let declarations: &[Declaration] = match source {
			Declarations::Inline(decls) => decls,
			Declarations::Rule(decls) => decls,
		};
		for (declaration, decl) in declarations.iter().enumerate() {
			let rank =
				Rank { important: decl.important, tier, specificity, proximity, rule, declaration };
			let input = match source {
				Declarations::Inline(_) => Input::Inline(decl),
				Declarations::Rule(decls) => Input::Rule(decls, declaration),
			};
			if let DeclValue::Custom { name, value } = &decl.value {
				let winner = self.custom.entry(name).or_insert(Ranked { rank, value });
				if rank > winner.rank {
					*winner = Ranked { rank, value };
				}
			} else if decl.property == P::All {
				for &property in PROPERTIES {
					if !matches!(property, P::Direction | P::UnicodeBidi) {
						self.set(property, rank, input);
					}
				}
			} else if matches!(decl.value, DeclValue::Unresolved(_))
				&& !decl.property.longhands().is_empty()
			{
				// A shorthand that becomes invalid at computed-value time still
				// unsets its longhands.
				for &property in decl.property.longhands() {
					self.set(property, rank, input);
				}
			} else {
				self.set(decl.property, rank, input);
			}
		}
	}
}

fn presentation_attributes<'a>(
	node: Node<'a, '_>,
	mut set: impl FnMut(P, usize, Input<'a>),
) -> Option<&'a str> {
	let tag = node.tag_name();
	if tag.namespace().is_none_or(|ns| ns == SVG_NS)
		&& (matches!(tag.name(), "marker" | "symbol" | "pattern" | "image")
			|| (tag.name() == "svg" && node.parent_element().is_some()))
	{
		// SVG's UA stylesheet is lower priority than presentation attributes.
		set(P::OverflowX, 0, Input::Keyword(K::Hidden));
		set(P::OverflowY, 0, Input::Keyword(K::Hidden));
	}
	let mut inline = None;
	for (i, attr) in node.attributes().enumerate() {
		match attr.namespace() {
			None => {},
			Some(XML_NS) if attr.name() == "space" => {
				let hint = match eval::xml_space(attr.value()) {
					Some("normal") => K::Normal,
					Some("pre") => K::Pre,
					_ => continue,
				};
				set(P::WhiteSpace, 0, Input::Keyword(hint));
				continue;
			},
			Some(_) => continue,
		}
		let name = attr.name();
		match name {
			"style" => inline = Some(attr.value()),
			// Unlike the CSS property, line-height is not a presentation
			// attribute.
			"line-height" => {},
			"marker" | "overflow" => {
				let shorthand = if name == "marker" {
					P::Marker
				} else {
					P::Overflow
				};
				let input = Input::Presentation(attr.value(), Some(shorthand));
				for &property in shorthand.longhands() {
					set(property, i + 1, input);
				}
			},
			_ => {
				if let Some(property) = presentation_property(name)
					&& stencil_css::svg::geometry_presentation_applies(property, tag.name())
				{
					set(property, i + 1, Input::Presentation(attr.value(), None));
				}
			},
		}
	}
	inline
}

/// In addition to CSS's per-substitution limit, bound the values retained
/// together on one element, including inherited values.
const MAX_CUSTOM_BYTES: usize = 4 << 20;

fn compute_custom(
	local: &HashMap<&str, Ranked<&str>>,
	inherited: &HashMap<String, String>,
) -> HashMap<String, String> {
	let mut out = HashMap::default();
	let mut remaining = MAX_CUSTOM_BYTES;
	let mut computed = HashMap::default();
	for (name, value) in inherited {
		// Explicit inheritance has the same priority as implicit inheritance,
		// independent of the order in which local declarations are resolved.
		if let Some((&key, item)) = local.get_key_value(name.as_str()) {
			if !matches!(wide(item.value), Some(CssWide::Inherit | CssWide::Unset)) {
				continue;
			}
			computed.insert(key, Some(value.clone()));
		} else {
			out.insert(name.clone(), value.clone());
		}
		remaining -= name.len() + value.len();
	}
	let mut stack = Vec::new();
	for &name in local.keys() {
		compute_var(name, local, inherited, &mut computed, &mut stack, &mut remaining);
	}
	for (name, value) in computed {
		if let Some(value) = value {
			out.insert(name.to_owned(), value);
		}
	}
	out
}

fn compute_var<'a>(
	name: &'a str,
	local: &HashMap<&'a str, Ranked<&str>>,
	inherited: &HashMap<String, String>,
	computed: &mut HashMap<&'a str, Option<String>>,
	stack: &mut Vec<&'a str>,
	remaining: &mut usize,
) {
	if computed.contains_key(name) {
		return;
	}
	if name.len() > *remaining {
		computed.insert(name, None);
		return;
	}
	let raw = local[name].value;
	if wide(raw).is_some() {
		// Inherited entries were reserved before resolving local values.
		computed.insert(name, None);
		return;
	}
	if let Some(cycle) = stack.iter().position(|&n| n == name) {
		for &member in &stack[cycle..] {
			computed.insert(member, None);
		}
		return;
	}
	// Bound traversal for untrusted stylesheet input, like stencil-css's
	// nested var() substitution.
	if stack.len() >= 64 {
		computed.insert(name, None);
		return;
	}
	stack.push(name);
	for_each_var(raw, |dep| {
		if let Some((&name, _)) = local.get_key_value(dep) {
			compute_var(name, local, inherited, computed, stack, remaining);
		}
	});
	if !computed.contains_key(name) {
		let resolved = substitute_vars(raw, &|dep| match computed.get(dep) {
			Some(value) => value.as_deref(),
			None => inherited.get(dep).map(String::as_str),
		});
		// A memoized dependency can be large even when this var() call is
		// shallow. A rejected value must stay invalid for subsequent lookups.
		let value = resolved.and_then(|value| {
			*remaining = remaining.checked_sub(name.len() + value.len())?;
			Some(value)
		});
		computed.insert(name, value);
	}
	stack.pop();
}

fn wide(text: &str) -> Option<CssWide> {
	let text = text.trim();
	if text.eq_ignore_ascii_case("inherit") {
		Some(CssWide::Inherit)
	} else if text.eq_ignore_ascii_case("initial") {
		Some(CssWide::Initial)
	} else if text.eq_ignore_ascii_case("unset") {
		Some(CssWide::Unset)
	} else {
		None
	}
}

enum Winners<'a, 'cx> {
	Presentation(&'cx [Input<'a>]),
	Cascade(&'cx [Ranked<Input<'a>>], &'cx [u8; COUNT]),
}

struct Selected<'a, 'cx> {
	winners:   Winners<'a, 'cx>,
	active:    Slots,
	custom:    &'cx HashMap<String, String>,
	scheme:    Scheme,
	expanded:  Vec<(&'a Declaration, Vec<(P, Value)>)>,
	shorthand: SmallVec<[(P, Option<Value>); 2]>,
}

enum SelectedTransform<'a> {
	Attribute(Affine2),
	Css(Option<Cow<'a, Value>>),
}

impl<'a, 'cx> Selected<'a, 'cx> {
	fn new<const SIZING_ONLY: bool>(
		cascade: &'cx Cascade<'a, SIZING_ONLY>,
		custom: &'cx HashMap<String, String>,
		scheme: Scheme,
	) -> Self {
		Self::from_winners(
			Winners::Cascade(&cascade.winners, &cascade.indices),
			cascade.active,
			custom,
			scheme,
		)
	}

	fn presented(
		presentation: &'cx Presentation<'a>,
		custom: &'cx HashMap<String, String>,
		scheme: Scheme,
	) -> Self {
		Self::from_winners(
			Winners::Presentation(&presentation.winners),
			presentation.active,
			custom,
			scheme,
		)
	}

	fn from_winners(
		winners: Winners<'a, 'cx>,
		active: Slots,
		custom: &'cx HashMap<String, String>,
		scheme: Scheme,
	) -> Self {
		Self { winners, active, custom, scheme, expanded: Vec::new(), shorthand: SmallVec::new() }
	}

	fn input(&self, i: usize) -> Option<Input<'a>> {
		match self.winners {
			Winners::Presentation(winners) => Some(winners[self.active.index(i)?]),
			Winners::Cascade(winners, indices) => winners
				.get(usize::from(indices[i]))
				.map(|winner| winner.value),
		}
	}

	fn parse_attribute(&self, text: &'a str, property: P, units: &UnitsContext) -> Option<Value> {
		let Some(text) = self.presentation(text) else {
			return Some(Value::Wide(CssWide::Unset));
		};
		parse_presentation_with_dpi(property, &text, units.dpi)
	}

	fn presentation(&self, text: &'a str) -> Option<Cow<'a, str>> {
		// Most attributes cannot contain a function at all; avoid scanning
		// every byte of path data for the variable spelling.
		if text.contains('(') && contains_var(text) {
			substitute_vars(text, &|name| self.custom.get(name).map(String::as_str)).map(Cow::Owned)
		} else {
			Some(Cow::Borrowed(text))
		}
	}

	fn value(&mut self, i: usize, units: &UnitsContext) -> Option<Cow<'a, Value>> {
		match self.input(i)? {
			Input::Presentation(text, None) => self
				.parse_attribute(text, PROPERTIES[i], units)
				.map(Cow::Owned),
			Input::Presentation(text, Some(shorthand)) => {
				// Each expanded longhand uses the same SVG attribute grammar.
				if let Some((_, value)) = self.shorthand.iter().find(|(p, _)| *p == shorthand) {
					return value.clone().map(Cow::Owned);
				}
				let value = self.parse_attribute(text, PROPERTIES[i], units);
				self.shorthand.push((shorthand, value.clone()));
				value.map(Cow::Owned)
			},
			Input::Keyword(keyword) => Some(Cow::Owned(Value::Keyword(keyword))),
			Input::Inline(decl) => Some(self.declaration(i, decl)),
			Input::Rule(decls, index) => Some(self.declaration(i, &decls[index])),
		}
	}

	fn rule_source(&self, i: usize) -> Option<(&'a Rc<[Declaration]>, usize)> {
		match self.input(i)? {
			Input::Rule(declarations, index) => Some((declarations, index)),
			_ => None,
		}
	}

	fn transform(&mut self, i: usize, units: &UnitsContext) -> SelectedTransform<'a> {
		if let Some(Input::Presentation(text, _)) = self.input(i) {
			return match self.presentation(text) {
				Some(text) if !text.trim().eq_ignore_ascii_case("none") && wide(&text).is_none() => {
					// The SVG attribute accepts unitless angles and rotate(angle,
					// cx, cy).
					parse_transform_attribute(&text)
						.map_or(SelectedTransform::Css(None), SelectedTransform::Attribute)
				},
				Some(text) => SelectedTransform::Css(
					parse_presentation_with_dpi(P::Transform, &text, units.dpi).map(Cow::Owned),
				),
				None => SelectedTransform::Css(Some(Cow::Owned(Value::Wide(CssWide::Unset)))),
			};
		}
		SelectedTransform::Css(self.value(i, units))
	}

	fn declaration(&mut self, i: usize, decl: &'a Declaration) -> Cow<'a, Value> {
		match &decl.value {
			DeclValue::Value(value) => Cow::Borrowed(value),
			DeclValue::Unresolved(raw) => {
				let at = self
					.expanded
					.iter()
					.position(|(old, _)| ptr::eq(*old, decl));
				let at = at.unwrap_or_else(|| {
					let list = resolve_unresolved(
						decl.property,
						raw,
						&|name| self.custom.get(name).cloned(),
						self.scheme,
					);
					self.expanded.push((decl, list.unwrap_or_default()));
					self.expanded.len() - 1
				});
				let list = &mut self.expanded[at].1;
				// A longhand occurs only once in an expansion. Move the selected
				// value.
				if let Some((P::All, Value::Wide(wide))) = list.first() {
					Cow::Owned(Value::Wide(*wide))
				} else if let Some(at) = list.iter().position(|(p, _)| *p == PROPERTIES[i]) {
					Cow::Owned(list.swap_remove(at).1)
				} else {
					Cow::Owned(Value::Wide(CssWide::Unset))
				}
			},
			DeclValue::Bound(_) => unreachable!("parsed SVG styles contain no Rust bindings"),
			DeclValue::Custom { .. } => unreachable!("custom properties have no longhand slot"),
		}
	}
}

fn compute_font_size(
	selected: &mut Selected<'_, '_>,
	units: &UnitsContext<'_>,
	initial: f32,
	root: bool,
) -> f32 {
	let inherited = units.font_size;
	let value = selected.value(slot(P::FontSize).unwrap(), units);
	let size = match value.as_deref() {
		Some(Value::Length(l)) => {
			let vertical = if root && l.any_unit(|u| matches!(u, Unit::Vi | Unit::Vb)) {
				selected
					.value(slot(P::WritingMode).unwrap(), units)
					.map(|mode| {
						matches!(
							mode.as_ref(),
							Value::Keyword(K::VerticalRl | K::VerticalLr | K::Tb | K::TbRl)
						)
					})
			} else {
				None
			};
			units.resolve_length_in(l, inherited, vertical)
		},
		Some(Value::Wide(CssWide::Initial) | Value::Keyword(K::Medium)) => initial,
		Some(Value::Keyword(K::XxSmall)) => initial * 0.6,
		Some(Value::Keyword(K::XSmall)) => initial * 0.75,
		Some(Value::Keyword(K::Small)) => initial * 0.889,
		Some(Value::Keyword(K::Large)) => initial * 1.2,
		Some(Value::Keyword(K::XLarge)) => initial * 1.5,
		Some(Value::Keyword(K::XxLarge)) => initial * 2.0,
		Some(Value::Keyword(K::XxxLarge)) => initial * 3.0,
		Some(Value::Keyword(K::Smaller)) => inherited / 1.2,
		Some(Value::Keyword(K::Larger)) => inherited * 1.2,
		_ => inherited,
	};
	if size.is_finite() && size >= 0.0 {
		size
	} else {
		inherited
	}
}

fn valid(property: P, value: &Value) -> bool {
	fn nonnegative(length: &Length) -> bool {
		length.split().is_none_or(|(_, n)| n >= 0.0)
	}

	match (property, value) {
		(P::StrokeMiterlimit, Value::Number(n)) => *n >= 1.0,
		(P::Width | P::Height | P::R | P::Rx | P::Ry | P::StrokeWidth, Value::Length(l)) => {
			nonnegative(l)
		},
		(P::StrokeDasharray, Value::Dashes(list)) => list.iter().all(nonnegative),
		_ => true,
	}
}

fn compute_value<'a>(
	property: P,
	mut value: Cow<'a, Value>,
	parent: &ComputedStyle,
	units: &UnitsContext,
) -> Cow<'a, Value> {
	if property == P::FontWeight && matches!(value.as_ref(), Value::Keyword(K::Bolder | K::Lighter))
	{
		let Value::Number(weight) = *parent.get(P::FontWeight) else {
			unreachable!("font weights are computed numbers")
		};
		let weight = if matches!(value.as_ref(), Value::Keyword(K::Bolder)) {
			if weight < 350.0 {
				400.0
			} else if weight < 550.0 {
				700.0
			} else if weight < 900.0 {
				900.0
			} else {
				weight
			}
		} else if weight < 100.0 {
			weight
		} else if weight < 550.0 {
			100.0
		} else if weight < 750.0 {
			400.0
		} else {
			700.0
		};
		return Cow::Owned(Value::Number(weight));
	}
	if property == P::LineHeight
		&& let Value::Length(l) = value.as_ref()
		&& !matches!(l, Length::Px(_))
	{
		let inherited = style_units(*units, parent);
		return Cow::Owned(Value::Length(Length::Px(units.resolve_line_height(l, &inherited))));
	}
	// Computed lengths fix font and viewport units before inheritance;
	// percentages remain available to the evaluator with their property's
	// used-value basis.
	if value_needs_length_context(&value) {
		match value.to_mut() {
			Value::Length(l) => units.absolutize(l),
			Value::Dashes(list) => list.iter_mut().for_each(|l| units.absolutize(l)),
			Value::Position(p) => {
				units.absolutize(&mut p.x);
				units.absolutize(&mut p.y);
			},
			Value::Transforms(list) => list.absolutize(1.0, |l| units.absolutize(l)),
			Value::Filters(list) => {
				for filter in list {
					match filter {
						FilterFn::Blur(l) => units.absolutize(l),
						FilterFn::DropShadow(shadow) => {
							units.absolutize(&mut shadow.x);
							units.absolutize(&mut shadow.y);
							units.absolutize(&mut shadow.blur);
						},
						_ => {},
					}
				}
			},
			Value::ClipPath(clip) => {
				if let Some(shape) = &mut clip.shape {
					absolutize_clip(shape, units);
				}
			},
			_ => unreachable!("only values with length components need normalization"),
		}
	}
	value
}

fn contextual(length: &Length) -> bool {
	length.any_unit(|unit| !matches!(unit, Unit::Px | Unit::Percent))
}

fn value_needs_length_context(value: &Value) -> bool {
	match value {
		Value::Length(l) => contextual(l),
		Value::Dashes(list) => list.iter().any(contextual),
		Value::Position(p) => contextual(&p.x) || contextual(&p.y),
		Value::Transforms(list) => list.needs_length_context(),
		Value::Filters(list) => list.iter().any(|filter| match filter {
			FilterFn::Blur(l) => contextual(l),
			FilterFn::DropShadow(shadow) => {
				contextual(&shadow.x) || contextual(&shadow.y) || contextual(&shadow.blur)
			},
			_ => false,
		}),
		Value::ClipPath(clip) => clip.shape.as_ref().is_some_and(clip_needs_context),
		_ => false,
	}
}

fn clip_needs_context(shape: &ClipShape) -> bool {
	let radius = |r: &ShapeRadius| matches!(r, ShapeRadius::Length(l) if contextual(l));
	let center = |p: &Position| contextual(&p.x) || contextual(&p.y);
	match shape {
		ClipShape::Inset(inset) => {
			[&inset.top, &inset.right, &inset.bottom, &inset.left]
				.into_iter()
				.any(contextual)
				|| inset
					.radii
					.iter()
					.any(|(x, y)| contextual(x) || contextual(y))
		},
		ClipShape::Circle(r, p) => radius(r) || center(p),
		ClipShape::Ellipse(x, y, p) => radius(x) || radius(y) || center(p),
		ClipShape::Polygon(_, points) => points.iter().any(|(x, y)| contextual(x) || contextual(y)),
		ClipShape::Path(..) => false,
	}
}

fn absolutize_clip(shape: &mut ClipShape, units: &UnitsContext<'_>) {
	let radius = |r: &mut ShapeRadius| {
		if let ShapeRadius::Length(l) = r {
			units.absolutize(l);
		}
	};
	let center = |p: &mut Position| {
		units.absolutize(&mut p.x);
		units.absolutize(&mut p.y);
	};
	match shape {
		ClipShape::Inset(inset) => {
			for l in [&mut inset.top, &mut inset.right, &mut inset.bottom, &mut inset.left] {
				units.absolutize(l);
			}
			for (x, y) in &mut inset.radii {
				units.absolutize(x);
				units.absolutize(y);
			}
		},
		ClipShape::Circle(r, p) => {
			radius(r);
			center(p);
		},
		ClipShape::Ellipse(x, y, p) => {
			radius(x);
			radius(y);
			center(p);
		},
		ClipShape::Polygon(_, points) => {
			for (x, y) in points {
				units.absolutize(x);
				units.absolutize(y);
			}
		},
		ClipShape::Path(..) => {},
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgb8;
	use stencil_css::{pack_specificity, parse_selectors};
	use stencil_math::Vec2;
	use stencil_xml::Document;

	use super::*;

	const UNITS: UnitsContext<'static> = UnitsContext {
		viewport:       Size::new(200.0, 100.0),
		dpi:            96.0,
		font_size:      12.0,
		root_font_size: 12.0,
		x_height:       6.0,
		font_style:     None,
		root_style:     None,
	};

	fn find<'a, 'input>(doc: &'a Document<'input>, id: &str) -> Node<'a, 'input> {
		doc.descendants()
			.find(|n| n.attribute("id") == Some(id))
			.unwrap()
	}

	fn resolve(doc: &Document<'_>, index: &StyleIndex, id: &str) -> ComputedStyle {
		let mut units = UNITS;
		let mut style = ComputedStyle::root_defaults(&Options::default());
		let chain: Vec<_> = find(doc, id)
			.ancestors()
			.take_while(Node::is_element)
			.collect();
		for node in chain.into_iter().rev() {
			style = ComputedStyle::resolve(index, node, &style, &units, Scheme::Light);
			if node.parent_element().is_none() {
				units.root_font_size = style.font_size();
			}
			units.font_size = style.font_size();
			units.x_height = style.font_size() * 0.5;
		}
		style
	}

	fn solid(color: Rgb8) -> eval::PaintSpec<'static> {
		eval::PaintSpec::Color(eval::StyleColor::Concrete(color.into()))
	}

	#[test]
	fn selectors_match_combinators_and_structural_pseudo_classes() {
		let doc = Document::parse(
			r#"
			<svg id="svg" xmlns:other="urn:other"><g id="g" class="group main">
				<RECT id="a" class="first edge" data-role="AbC-x"/>
				<!-- textual siblings do not count for :nth-child -->
				<circle id="b"/><rect id="c"> </rect><line id="d"><path id="leaf" other:mode="hidden"/></line>
			</g><other:g id="foreign"/></svg>
		"#,
		)
		.unwrap();
		for (id, css, expected) in [
			("svg", "svg:root", true),
			("g", "g:first-child:first-of-type:last-of-type", true),
			("foreign", "g:only-of-type", true),
			("a", "svg > g.main rect.first.edge[data-role|=abc i]:first-child", true),
			("a", "[data-role]:not([data-role^=abc s]):empty", true),
			("a", "rect:first-of-type", true),
			("a", "rect:only-of-type", false),
			("b", "rect + :is(circle, path):only-of-type", true),
			("b", "g > :nth-last-child(2n+1)", true),
			("c", "rect.first ~ rect:nth-child(2 of rect):last-of-type", true),
			("c", ":empty", false),
			("d", "g > :last-child:has(> path)", true),
			("a", "rect:has(+ circle + rect ~ line > path)", true),
			("a", "rect:has(+ circle > path)", false),
			("a", "rect:has(~ line > :is(g path))", true),
			("leaf", "path[mode]", false),
			("leaf", "svg .group :where(line) > path:only-child", true),
			("leaf", "g > path", false),
			("leaf", "path::before", false),
		] {
			let selectors = parse_selectors(css).unwrap();
			assert_eq!(matches_selector(find(&doc, id), &selectors[0]), expected, "{id} {css}");
		}
		let only = parse_selectors(":only-of-type").unwrap();
		assert_eq!(only[0].specificity, pack_specificity((0, 1, 0)));
	}

	#[test]
	fn author_tiers_and_important_properties_cascade_independently() {
		let doc = Document::parse(
			r##"
			<svg>
				<style type="text/plain">rect { fill: cyan !important; }</style>
				<style><![CDATA[
					#a { stroke-width: 7; stroke: orange !important; }
					rect { fill: blue; }
					.special { opacity: .5 !important; }
					#b { fill: yellow; }
				]]></style>
				<style type="TEXT/CSS">.special { fill: black; } #b { fill: purple; }</style>
				<rect id="a" class="special" fill="red" stroke="black" stroke-width="1"
					style="fill: lime; opacity: .8;"/>
				<rect id="b" class="special" fill="red" stroke-width="1" style="stroke: #f0f !important"/>
				<path id="presentation" fill="#123"/>
			</svg>
		"##,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, Some("rect { stroke-width: 2.5; stroke: green; }"));
		let a = resolve(&doc, &index, "a");
		assert_eq!(eval::paint(&a, P::Fill), solid(Rgb8::new(0, 255, 0)));
		assert_eq!(eval::paint(&a, P::Stroke), solid(Rgb8::new(255, 165, 0)));
		assert_eq!(eval::stroke_width(&a), 2.5);
		assert_eq!(eval::opacity(&a, P::Opacity), 0.5);
		let b = resolve(&doc, &index, "b");
		assert_eq!(eval::paint(&b, P::Fill), solid(Rgb8::new(128, 0, 128)));
		assert_eq!(eval::paint(&b, P::Stroke), solid(Rgb8::new(255, 0, 255)));
		assert_eq!(
			eval::paint(&resolve(&doc, &index, "presentation"), P::Fill),
			solid(Rgb8::new(17, 34, 51))
		);
	}

	#[test]
	fn static_svg_respects_scope_and_excludes_nonrenderable_conditions() {
		let doc = Document::parse(r#"<svg><style>
			rect {fill:red} @scope (.group) to (.hole) { :scope > rect {fill:blue} rect {fill:blue} }
			@container (min-width:0px) {rect {fill:lime !important}}
			@starting-style {rect {fill:lime !important}}
		</style><g class="group"><rect id="in"/><g class="hole"><rect id="hole"/></g></g><rect id="out"/></svg>"#).unwrap();
		let index = StyleIndex::new(&doc, None);
		for (id, color) in [
			("in", Rgb8::new(0, 0, 255)),
			("hole", Rgb8::new(255, 0, 0)),
			("out", Rgb8::new(255, 0, 0)),
		] {
			assert_eq!(eval::paint(&resolve(&doc, &index, id), P::Fill), solid(color));
		}
	}

	#[test]
	fn presentation_winners_and_nested_variables_keep_author_precedence() {
		let doc = Document::parse(
			r#"
			<svg style="--extent: 3px">
				<style>rect { fill: blue; stroke: green !important }</style>
				<rect id="mixed" fill="red" stroke="red" stroke-width="calc(2 * VaR(--extent))"
					style="fill: lime; stroke: black"/>
				<rect id="sheet" fill="red" stroke="red" style="stroke: black !important"/>
			</svg>
		"#,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		let mixed = resolve(&doc, &index, "mixed");
		assert_eq!(eval::paint(&mixed, P::Fill), solid(Rgb8::new(0, 255, 0)));
		assert_eq!(eval::paint(&mixed, P::Stroke), solid(Rgb8::new(0, 128, 0)));
		assert_eq!(eval::stroke_width(&mixed), 6.0);
		let sheet = resolve(&doc, &index, "sheet");
		assert_eq!(eval::paint(&sheet, P::Fill), solid(Rgb8::new(0, 0, 255)));
		assert_eq!(eval::paint(&sheet, P::Stroke), solid(Rgb8::new(0, 0, 0)));
	}

	#[test]
	fn declaration_free_elements_inherit_only_inherited_longhands() {
		let doc = Document::parse(
			r#"
			<svg fill="red" opacity=".25">
				<g id="pass" fill-rulx="evenodd">
					<path id="leaf" opacity="inherit" />
				</g>
			</svg>
		"#,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		let pass = resolve(&doc, &index, "pass");
		assert_eq!(eval::paint(&pass, P::Fill), solid(Rgb8::new(255, 0, 0)));
		assert_eq!(eval::opacity(&pass, P::Opacity), 1.0);
		assert_eq!(pass.get(P::FillRule), &Value::Keyword(K::Nonzero));
		let leaf = resolve(&doc, &index, "leaf");
		assert_eq!(eval::paint(&leaf, P::Fill), solid(Rgb8::new(255, 0, 0)));
		assert_eq!(eval::opacity(&leaf, P::Opacity), 1.0);
	}

	#[test]
	fn presentation_only_keeps_xml_hint_priority_and_authored_attribute_order() {
		let doc = Document::parse(
			r#"<svg>
				<marker id="sparse" white-space="normal" xml:space="preserve"
					overflow-x="hidden" overflow="visible" marker="url(#a)" marker-end="url(#b)"/>
				<marker id="inline" white-space="normal" xml:space="preserve"
					overflow-x="hidden" overflow="visible" marker="url(#a)" marker-end="url(#b)"
					style="opacity: .3"/>
			</svg>"#,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		for id in ["sparse", "inline"] {
			let style = resolve(&doc, &index, id);
			assert_eq!(style.get(P::WhiteSpace), &Value::Keyword(K::Normal));
			assert_eq!(style.get(P::OverflowX), &Value::Keyword(K::Visible));
			assert_eq!(eval::reference(&style, P::MarkerStart), Some("a"));
			assert_eq!(eval::reference(&style, P::MarkerEnd), Some("b"));
		}
	}

	#[test]
	fn css_wide_presentation_values_inherit_or_reset_according_to_the_longhand() {
		let doc = Document::parse(
			r#"
			<svg fill="red" opacity=".25">
				<path id="inherit" fill="InHeRiT" opacity="inherit"/>
				<path id="initial" fill="initial" opacity="initial"/>
				<path id="unset" fill="unset" opacity="unset"/>
			</svg>
		"#,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		for (id, fill, opacity) in [
			("inherit", Rgb8::new(255, 0, 0), 0.25),
			("initial", Rgb8::new(0, 0, 0), 1.0),
			("unset", Rgb8::new(255, 0, 0), 1.0),
		] {
			let style = resolve(&doc, &index, id);
			assert_eq!(eval::paint(&style, P::Fill), solid(fill));
			assert_eq!(eval::opacity(&style, P::Opacity), opacity);
		}
	}

	#[test]
	fn custom_values_share_space_with_inherited_values() {
		let mut local = HashMap::default();
		local.insert("--a", Ranked { rank: PRESENTATION, value: "red" });
		local.insert("--b", Ranked { rank: PRESENTATION, value: "var(--a) var(--a)" });
		let mut inherited = HashMap::default();
		inherited.insert("--parent".to_owned(), "x".repeat(MAX_CUSTOM_BYTES - "--parent".len() - 6));
		let values = compute_custom(&local, &inherited);
		assert_eq!(values["--a"], "red");
		assert!(!values.contains_key("--b"));
		for keyword in ["inherit", "unset"] {
			local.insert("--parent", Ranked { rank: PRESENTATION, value: keyword });
			let values = compute_custom(&local, &inherited);
			assert_eq!(values["--parent"], inherited["--parent"]);
			assert!(!values.contains_key("--b"));
		}
		// Replacing the inherited property frees its share of the budget.
		local.insert("--parent", Ranked { rank: PRESENTATION, value: "initial" });
		let values = compute_custom(&local, &inherited);
		assert_eq!(values["--b"], "red red");
		assert!(!values.contains_key("--parent"));
	}

	#[test]
	fn custom_values_compute_before_inheritance_and_paint_uses_local_color() {
		let doc = Document::parse(
			r##"
			<svg color="#123456" fill="currentColor"
				style="--paint: #789; --inherited-ink: var(--paint); --a: var(--b); --b: var(--a); opacity: .4;">
				<style>.child {color: var(--inherited-ink); stroke: url(#missing) currentColor; }</style>
				<g id="child" class="child" style="--paint: magenta; stop-color: var(--a, currentColor);"/>
				<g id="invalid" style="fill: var(--missing);" fill="red" />
			</svg>
		"##,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		let child = resolve(&doc, &index, "child");
		let ink = Rgb8::new(119, 136, 153);
		let ink_color = eval::StyleColor::Concrete(ink.into());
		assert_eq!(child.current_color(), ink_color);
		assert_eq!(eval::paint(&child, P::Fill), solid(ink));
		assert_eq!(eval::paint(&child, P::Stroke), eval::PaintSpec::Url("missing", Some(ink_color)));
		assert_eq!(eval::stop_color(&child).0, ink_color);
		assert_eq!(eval::opacity(&child, P::Opacity), 1.0);
		assert!(!child.custom_props.contains_key("--a"));
		// A winning declaration with an invalid variable unsets the
		// property; it does not expose a lower presentation declaration.
		assert_eq!(
			eval::paint(&resolve(&doc, &index, "invalid"), P::Fill),
			solid(Rgb8::new(18, 52, 86))
		);
	}

	#[test]
	fn font_size_is_resolved_before_other_lengths_on_the_same_element() {
		let doc = Document::parse(
			r#"
			<svg font-size="20">
				<style>.relative { font-size: 150%; stroke-width: .5em; letter-spacing: .1em; }</style>
				<g class="relative" id="percent">
					<rect id="relative" font-size="2em" rx="2rem" ry="1ex" stroke-width="1em"/>
					<rect id="smaller" style="font-size: smaller; stroke-width: 1em"/>
					<rect id="medium" style="font-size: medium; stroke-width: 1em"/>
				</g>
			</svg>
		"#,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		let percent = resolve(&doc, &index, "percent");
		assert_eq!(percent.get(P::FontSize), &Value::Length(Length::Px(30.0)));
		assert_eq!(eval::stroke_width(&percent), 15.0);
		assert_eq!(eval::spacing(&percent, P::LetterSpacing), 3.0);
		let relative = resolve(&doc, &index, "relative");
		assert_eq!(relative.font_size(), 60.0);
		assert_eq!(eval::stroke_width(&relative), 60.0);
		assert_eq!(eval::radii(&relative), [Some(40.0), Some(30.0)]);
		assert!((eval::stroke_width(&resolve(&doc, &index, "smaller")) - 25.0).abs() < 0.0001);
		assert_eq!(eval::stroke_width(&resolve(&doc, &index, "medium")), 12.0);
	}

	#[test]
	fn css_transform_replaces_presentation_transform_and_applies_origin() {
		let doc = Document::parse(
			r#"
			<svg><style>#css { transform: scale(2); transform-origin: 50% 25%; }</style>
				<g id="css" transform="translate(40 30)"/>
				<g id="attribute" transform="rotate(90 1 2)"/>
				<g id="none" transform="scale(2)" style="transform: none"/>
				<g style="font-size: 15px; transform: translate(2em, 25%)">
					<g id="inherited" style="font-size: 10px; transform: inherit"/>
				</g>
			</svg>
		"#,
		)
		.unwrap();
		let index = StyleIndex::new(&doc, None);
		let css = resolve(&doc, &index, "css");
		assert_eq!(eval::transform_origin(&css), Vec2::new(100.0, 25.0));
		let transform = |style: &ComputedStyle| {
			let reference = stencil_math::Rect::from_origin_size(Vec2::ZERO, style.viewport());
			eval::transform(style, style.attribute_transform(), reference)
		};
		assert_eq!(transform(&css).unwrap().transform_point2(Vec2::ZERO), Vec2::new(-100.0, -25.0));
		let attribute = transform(&resolve(&doc, &index, "attribute")).unwrap();
		let point = attribute.transform_point2(Vec2::new(2.0, 2.0));
		assert!((point - Vec2::new(1.0, 3.0)).length() < 0.0001);
		assert!(transform(&resolve(&doc, &index, "none")).is_none());
		let inherited = transform(&resolve(&doc, &index, "inherited")).unwrap();
		assert_eq!(inherited.transform_point2(Vec2::ZERO), Vec2::new(30.0, 25.0));
	}
}
