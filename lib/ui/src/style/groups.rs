//! Storage of computed values: longhands in groups, each group an `Rc`
//! shared between styles until one of its values differs.
//!
//! An element declares few longhands. The others take the parent's value
//! (inherited longhands) or what an element declaring nothing computes
//! (reset longhands), so the cascade starts every group from the parent's or
//! the undeclared style's, and copies only the groups it writes. Cloning,
//! comparing and dropping a style then touch the shared groups by pointer.
//! A group holds only inherited or only reset longhands, so its source is
//! one style. Registered longhands (`css::register_property`) take two more
//! groups, their reset ones and their inherited ones, so a style that
//! declares none of them shares both by pointer.
//!
//! Longhands may register at any time, so a registered group ends where the
//! registrations stood when it was built. A style computed before a longhand
//! registered reads its initial value (nothing could declare it then): the
//! first such read keeps a reference to the current initial style beside the
//! style and reads it there, without allocating. The first write to it grows
//! the group. The shared initial and undeclared styles are rebuilt when
//! longhands register ([`Values::covers_registered`]), so the groups new
//! styles start from hold every registered longhand.

use std::{
	cell::{Cell, OnceCell},
	rc::Rc,
	sync::atomic::{AtomicU32, Ordering},
};

use super::ComputedStyle;
use crate::css::{Keyword, Property, Value};

/// Number of built-in longhands.
const LONGHANDS: usize = Property::BUILTIN_LONGHANDS.len();

/// The groups, longhands that are usually declared together apart from the
/// rarely declared (and list-valued) ones.
const GROUPS: &[&[Property]] = {
	use Property as P;
	&[
		// Reset.
		&[
			P::Display,
			P::Position,
			P::Float,
			P::Clear,
			P::Top,
			P::Right,
			P::Bottom,
			P::Left,
			P::ZIndex,
			P::BoxSizing,
			P::Order,
		],
		&[
			P::Width,
			P::Height,
			P::MinWidth,
			P::MinHeight,
			P::MaxWidth,
			P::MaxHeight,
			P::X,
			P::Y,
			P::ContainerType,
			P::ContainerName,
		],
		&[P::MarginTop, P::MarginRight, P::MarginBottom, P::MarginLeft],
		&[P::PaddingTop, P::PaddingRight, P::PaddingBottom, P::PaddingLeft],
		&[
			P::FlexDirection,
			P::FlexWrap,
			P::FlexGrow,
			P::FlexShrink,
			P::FlexBasis,
			P::AlignItems,
			P::AlignSelf,
			P::AlignContent,
			P::JustifyContent,
			P::JustifyItems,
			P::JustifySelf,
			P::RowGap,
			P::ColumnGap,
		],
		&[
			P::GridTemplateColumns,
			P::GridTemplateRows,
			P::GridAutoColumns,
			P::GridAutoRows,
			P::GridAutoFlow,
			P::GridColumn,
			P::GridRow,
		],
		&[
			P::BackgroundColor,
			P::OverflowX,
			P::OverflowY,
			P::Resize,
			P::VerticalAlign,
			P::UserSelect,
			P::MixBlendMode,
			P::Isolation,
			P::Contain,
			P::ObjectFit,
			P::ObjectPosition,
		],
		&[
			P::BackgroundImage,
			P::BackgroundPosition,
			P::BackgroundSize,
			P::BackgroundRepeat,
			P::BackgroundOrigin,
			P::BackgroundClip,
		],
		&[
			P::BorderTopWidth,
			P::BorderRightWidth,
			P::BorderBottomWidth,
			P::BorderLeftWidth,
			P::BorderTopStyle,
			P::BorderRightStyle,
			P::BorderBottomStyle,
			P::BorderLeftStyle,
		],
		&[P::BorderTopColor, P::BorderRightColor, P::BorderBottomColor, P::BorderLeftColor],
		&[
			P::BorderTopLeftRadius,
			P::BorderTopRightRadius,
			P::BorderBottomRightRadius,
			P::BorderBottomLeftRadius,
			P::CornerShape,
			P::StencilRim,
			P::StencilRimWidth,
		],
		&[P::BoxShadow, P::Filter, P::BackdropFilter, P::ClipPath, P::WillChange],
		// What moves and fades a layer, often written every frame: a write
		// copies this group alone.
		&[
			P::Opacity,
			P::Transform,
			P::TransformOrigin,
			P::TransformBox,
			P::Translate,
			P::Rotate,
			P::Scale,
			P::Perspective,
			P::PerspectiveOrigin,
		],
		&[
			P::MaskImage,
			P::MaskPosition,
			P::MaskSize,
			P::MaskRepeat,
			P::MaskOrigin,
			P::MaskClip,
			P::MaskComposite,
			P::MaskMode,
		],
		&[
			P::TextDecorationLine,
			P::TextDecorationStyle,
			P::TextDecorationColor,
			P::TextOverflow,
			P::StencilEllipsisAt,
			P::LineClamp,
			P::TextBoxTrim,
			P::AlignmentBaseline,
			P::BaselineShift,
			P::UnicodeBidi,
		],
		&[
			P::TransitionProperty,
			P::TransitionDuration,
			P::TransitionTimingFunction,
			P::TransitionDelay,
		],
		&[
			P::AnimationName,
			P::AnimationDuration,
			P::AnimationTimingFunction,
			P::AnimationDelay,
			P::AnimationIterationCount,
			P::AnimationDirection,
			P::AnimationFillMode,
			P::AnimationPlayState,
			P::AnimationTimeline,
			P::AnimationRange,
			P::ScrollTimelineName,
			P::ScrollTimelineAxis,
			P::TimelineScope,
		],
		&[
			P::ScrollbarWidth,
			P::OverscrollBehaviorX,
			P::OverscrollBehaviorY,
			P::ScrollPaddingTop,
			P::ScrollPaddingRight,
			P::ScrollPaddingBottom,
			P::ScrollPaddingLeft,
			P::TouchAction,
			P::StencilHold,
			P::StencilAim,
			P::StencilBackdropSense,
			P::ScrollBehavior,
			P::OverflowAnchor,
		],
		&[
			P::ContentVisibility,
			P::ContainIntrinsicWidth,
			P::ContainIntrinsicHeight,
			P::ScrollSnapType,
			P::ScrollSnapAlign,
			P::ScrollSnapStop,
			P::AppRegion,
		],
		&[P::OutlineWidth, P::OutlineStyle, P::OutlineColor, P::OutlineOffset],
		&[
			P::Content,
			P::All,
			P::StencilTableShrink,
			P::StencilTableBreak,
			P::StencilTableFloor,
			P::StencilTableMeasure,
			P::FieldSizing,
		],
		&[
			P::StopColor,
			P::StopOpacity,
			P::Cx,
			P::Cy,
			P::R,
			P::Rx,
			P::Ry,
			P::D,
			P::VectorEffect,
			P::MaskType,
			P::FloodColor,
			P::FloodOpacity,
			P::LightingColor,
		],
		// Inherited.
		&[
			P::Zoom,
			P::FontFamily,
			P::FontSize,
			P::FontWeight,
			P::FontStyle,
			P::FontStretch,
			P::FontVariationSettings,
			P::FontOpticalSizing,
			P::LineHeight,
			P::LetterSpacing,
			P::WordSpacing,
		],
		&[
			P::FontVariantCaps,
			P::FontVariantLigatures,
			P::FontVariantNumeric,
			P::FontVariantEmoji,
			P::FontKerning,
			P::WebkitFontSmoothing,
			P::StencilTextSnap,
			P::StencilFontThicken,
		],
		&[
			P::Color,
			P::ColorScheme,
			P::CaretColor,
			P::AccentColor,
			P::ScrollbarColor,
			P::StencilCaretAnimation,
			P::StencilVibrancy,
			P::TextShadow,
			P::WebkitTextStrokeWidth,
			P::WebkitTextStrokeColor,
		],
		&[P::Cursor, P::PointerEvents, P::Visibility, P::ImageRendering],
		&[
			P::TextAlign,
			P::WhiteSpace,
			P::WordBreak,
			P::OverflowWrap,
			P::TextWrap,
			P::TextFit,
			P::TextTransform,
			P::TabSize,
			P::BorderCollapse,
			P::TextDecorationSkipInk,
			P::TextBoxEdge,
		],
		&[P::ListStyleType, P::ListStylePosition, P::ListStyleImage],
		&[
			P::Stroke,
			P::StrokeWidth,
			P::StrokeLinecap,
			P::StrokeLinejoin,
			P::StrokeMiterlimit,
			P::StrokeDasharray,
			P::StrokeDashoffset,
			P::StrokeOpacity,
			P::Fill,
			P::FillOpacity,
			P::FillRule,
			P::ClipRule,
			P::PaintOrder,
		],
		&[
			P::MarkerStart,
			P::MarkerMid,
			P::MarkerEnd,
			P::ShapeRendering,
			P::ColorInterpolation,
			P::ColorInterpolationFilters,
			P::TextRendering,
		],
		&[P::TextAnchor, P::DominantBaseline, P::WritingMode, P::TextOrientation, P::Direction],
	]
};

/// Number of groups.
const GROUP_COUNT: usize = GROUPS.len();

/// Each built-in longhand's group and index in it (by [`Property::index`]),
/// checked at compile time: each canonical longhand is in exactly one
/// group, and no group mixes inherited and reset longhands. Flow-relative
/// longhands share the slot of their physical counterpart.
#[expect(clippy::cast_possible_truncation, reason = "32 groups of at most 13 longhands fit `u8`")]
const PLACE: [(u8, u8); LONGHANDS] = {
	assert!(GROUP_COUNT <= u32::BITS as usize, "draft group sets are `u32` bitsets");
	let mut place = [(u8::MAX, u8::MAX); LONGHANDS];
	let mut g = 0;
	while g < GROUP_COUNT {
		let group = GROUPS[g];
		assert!(group.len() <= 13, "a group holds more than 13 longhands");
		let mut i = 0;
		while i < group.len() {
			let p = group[i];
			assert!(!p.is_shorthand(), "groups hold longhands");
			assert!(place[p.index()].0 == u8::MAX, "a longhand is in two groups");
			assert!(
				p.builtin_inherited() == group[0].builtin_inherited(),
				"a group mixes inherited and reset"
			);
			place[p.index()] = (g as u8, i as u8);
			i += 1;
		}
		g += 1;
	}
	let mut p = 0;
	while p < LONGHANDS {
		assert!(
			place[p].0 != u8::MAX || Property::from_index(p).is_logical(),
			"a longhand is in no group"
		);
		p += 1;
	}
	place
};

/// Whether each group holds inherited longhands.
const GROUP_INHERITED: [bool; GROUP_COUNT] = {
	let mut inherited = [false; GROUP_COUNT];
	let mut g = 0;
	while g < GROUP_COUNT {
		inherited[g] = GROUPS[g][0].builtin_inherited();
		g += 1;
	}
	inherited
};
/// Index of the first inherited group in [`GROUPS`]; every group before it
/// is reset and every group from it on is inherited.
const FIRST_INHERITED: usize = {
	let mut first = 0;
	while first < GROUP_COUNT && !GROUP_INHERITED[first] {
		first += 1;
	}
	let mut g = first;
	while g < GROUP_COUNT {
		assert!(GROUP_INHERITED[g], "reset group after inherited group");
		g += 1;
	}
	first
};

/// How many longhands can register: the id space past the built-ins.
const MAX_REGISTERED: usize = Property::LONGHAND_CAPACITY - LONGHANDS;

/// A [`PLACES`] entry not worked out yet.
const UNPLACED: u32 = u32::MAX;

/// Registered longhands' storage: [`Values::registered`] at index `0` holds the
/// reset ones, `[1]` the inherited ones, each in id order. Per registered
/// longhand (by id past the built-ins): its group in bit 16 and its index in
/// it below, or [`UNPLACED`]. A place depends only on the registrations
/// before it, which never change, so threads working one out at once store
/// the same value and relaxed accesses suffice.
static PLACES: [AtomicU32; MAX_REGISTERED] = [const { AtomicU32::new(UNPLACED) }; MAX_REGISTERED];

/// Where registered longhand `p` is stored: its group in
/// [`Values::registered`] and index in it. One relaxed load once known.
fn registered_place(p: Property) -> (usize, usize) {
	let slot = &PLACES[p.index() - LONGHANDS];
	let mut place = slot.load(Ordering::Relaxed);
	if place == UNPLACED {
		let group = u32::from(p.inherited());
		let earlier = Property::all_longhands()[LONGHANDS..p.index()]
			.iter()
			.filter(|q| u32::from(q.inherited()) == group)
			.count();
		place = (group << 16) | u32::try_from(earlier).unwrap_or(u32::MAX >> 16);
		slot.store(place, Ordering::Relaxed);
	}
	((place >> 16) as usize, (place & 0xffff) as usize)
}

/// The registered longhands stored in group `g` of [`Values::registered`],
/// in storage order.
fn members(g: usize) -> impl Iterator<Item = Property> {
	Property::all_longhands()[LONGHANDS..]
		.iter()
		.copied()
		.filter(move |&p| registered_place(p).0 == g)
}

/// Longhand `p`'s initial value, as the initial style holds it.
pub(super) fn initial_value(p: Property) -> Value {
	p.initial().unwrap_or(Value::Keyword(Keyword::Auto))
}

/// Value equality that short-circuits shared and static slices by pointer
/// before comparing element by element (matching [`Values`]'s `Rc::ptr_eq`
/// shortcut at the group level).
#[inline]
pub(super) fn value_eq(a: &Value, b: &Value) -> bool {
	match (a, b) {
		(Value::Images(x), Value::Images(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Positions(x), Value::Positions(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Sizes(x), Value::Sizes(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Repeats(x), Value::Repeats(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Keywords(x), Value::Keywords(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Timings(x), Value::Timings(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Times(x), Value::Times(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::TransitionProperties(x), Value::TransitionProperties(y))
			if std::ptr::eq(&**x, &**y) =>
		{
			true
		},
		(Value::AnimationNames(x), Value::AnimationNames(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::IterationCounts(x), Value::IterationCounts(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Timelines(x), Value::Timelines(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::Ranges(x), Value::Ranges(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::FontFamilies(x), Value::FontFamilies(y)) if std::ptr::eq(&**x, &**y) => true,
		(Value::FontVariations(x), Value::FontVariations(y)) if std::ptr::eq(&**x, &**y) => true,
		_ => a == b,
	}
}

/// Element-wise [`value_eq`] over two equal-length value slices.
#[inline]
fn slice_eq(a: &[Value], b: &[Value]) -> bool {
	a.len() == b.len() && a.iter().zip(b).all(|(x, y)| value_eq(x, y))
}

/// The bit of longhand `p`'s group in a set of groups: built-in groups take
/// bits `0..GROUP_COUNT`, the registered reset and inherited groups the next
/// two ([`Values::departs`]).
pub fn group_mask(p: Property) -> u64 {
	// All possible physical counterparts of an alias are in the same group.
	let p = p.physical(Keyword::HorizontalTb, Keyword::Ltr);
	if let Some(&(g, _)) = PLACE.get(p.index()) {
		return 1 << g;
	}
	1 << (GROUP_COUNT + registered_place(p).0)
}

const _: () = assert!(GROUP_COUNT + 2 <= 64, "group sets are `u64` bitsets");

/// Computed values of every longhand, grouped ([`GROUPS`]).
#[derive(Clone)]
pub(super) struct Values {
	/// The built-in longhands' groups.
	groups:     [Rc<[Value]>; GROUP_COUNT],
	/// The registered longhands' groups: reset, then inherited.
	registered: [Rc<[Value]>; 2],
	/// The initial style the values of longhands registered after
	/// `registered` was built are read from, taken by the first such read
	/// (see the [module](self) docs).
	late:       OnceCell<Rc<ComputedStyle>>,
}

/// The groups ([`Values::late`] is derived).
impl std::fmt::Debug for Values {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Values")
			.field("groups", &self.groups)
			.field("registered", &self.registered)
			.finish_non_exhaustive()
	}
}

impl Values {
	/// Values with `value(p)` for every longhand `p`.
	pub(super) fn from_fn(mut value: impl FnMut(Property) -> Value) -> Self {
		let groups = std::array::from_fn(|g| GROUPS[g].iter().map(|&p| value(p)).collect());
		let registered = std::array::from_fn(|g| members(g).map(&mut value).collect());
		Self { groups, registered, late: OnceCell::new() }
	}

	/// Whether the registered groups hold every longhand registered so far:
	/// one atomic load.
	pub(super) fn covers_registered(&self) -> bool {
		self.registered[0].len() + self.registered[1].len()
			== Property::all_longhands().len() - LONGHANDS
	}

	/// Registered longhand `p`'s value, at index `i` of registered group `g`.
	fn registered_at(&self, g: usize, i: usize, p: Property) -> &Value {
		match self.registered[g].get(i) {
			Some(value) => value,
			None => self.late(p),
		}
	}

	/// The initial value of registered longhand `p`, which registered after
	/// this style's groups were built: read from the initial style
	/// [`Self::late`] keeps (which, built before `p` too, reads it from a
	/// newer one in turn).
	#[cold]
	fn late(&self, p: Property) -> &Value {
		self.late.get_or_init(super::initial_style).get(p)
	}

	/// Whether registered group `g` holds the same values in `self` and
	/// `other`.
	fn registered_eq(&self, other: &Self, g: usize) -> bool {
		let (a, b) = (&self.registered[g], &other.registered[g]);
		if a.len() == b.len() {
			return Rc::ptr_eq(a, b) || slice_eq(a, b);
		}
		members(g)
			.enumerate()
			.take(a.len().max(b.len()))
			.all(|(i, p)| value_eq(self.registered_at(g, i, p), other.registered_at(g, i, p)))
	}

	/// The value of longhand `p`.
	#[inline]
	pub(super) fn get(&self, p: Property) -> &Value {
		if let Some(&(g, i)) = PLACE.get(p.index()) {
			return &self.groups[usize::from(g)][usize::from(i)];
		}
		let (g, i) = registered_place(p);
		self.registered_at(g, i, p)
	}

	/// The value of longhand `p`, its group unshared first (and grown to
	/// every longhand registered so far when it ends before `p`).
	pub(super) fn get_mut(&mut self, p: Property) -> &mut Value {
		if let Some(&(g, i)) = PLACE.get(p.index()) {
			return &mut Rc::make_mut(&mut self.groups[usize::from(g)])[usize::from(i)];
		}
		let (g, i) = registered_place(p);
		let group = &mut self.registered[g];
		if group.len() <= i {
			let len = group.len();
			*group = group
				.iter()
				.cloned()
				.chain(members(g).skip(len).map(initial_value))
				.collect();
		}
		&mut Rc::make_mut(group)[i]
	}

	/// Stores `value` for longhand `p`, its group unshared first. A group
	/// other styles share is copied around the new value: the one replaced
	/// is not copied to be dropped.
	fn store(&mut self, p: Property, value: Value) {
		let Some(&(g, i)) = PLACE.get(p.index()) else {
			*self.get_mut(p) = value;
			return;
		};
		let (group, i) = (&mut self.groups[usize::from(g)], usize::from(i));
		if let Some(values) = Rc::get_mut(group) {
			values[i] = value;
			return;
		}
		let mut value = Some(value);
		*group = group
			.iter()
			.enumerate()
			.map(|(at, old)| value.take_if(|_| at == i).unwrap_or_else(|| old.clone()))
			.collect();
	}

	/// Sets longhand `p` to `value`, unsharing its group unless it holds
	/// that value already. Returns whether the value changed.
	#[inline]
	pub(super) fn set(&mut self, p: Property, value: Value) -> bool {
		if value_eq(self.get(p), &value) {
			return false;
		}
		self.store(p, value);
		true
	}

	/// [`Self::set`] with a copy of `value`, made only when it differs.
	#[inline]
	pub(super) fn copy(&mut self, p: Property, value: &Value) {
		if !value_eq(self.get(p), value) {
			self.store(p, value.clone());
		}
	}

	/// Whether some group in `groups` ([`group_mask`]) is not shared with
	/// `base`: one pointer compare per group.
	pub(super) fn departs(&self, base: &Self, groups: u64) -> bool {
		let mut set = groups;
		while set != 0 {
			let g = set.trailing_zeros() as usize;
			set &= set - 1;
			let (a, b) = match g.checked_sub(GROUP_COUNT) {
				None => (&self.groups[g], &base.groups[g]),
				Some(r) => (&self.registered[r], &base.registered[r]),
			};
			if !Rc::ptr_eq(a, b) {
				return true;
			}
		}
		false
	}

	/// Whether every inherited longhand has the same value in `self` and
	/// `other`: their inherited groups are shared or hold equal values.
	pub(super) fn inherits_alike(&self, other: &Self) -> bool {
		self.groups[FIRST_INHERITED..]
			.iter()
			.zip(&other.groups[FIRST_INHERITED..])
			.all(|(a, b)| Rc::ptr_eq(a, b) || slice_eq(a, b))
			&& self.registered_eq(other, 1)
	}

	/// Calls `f` with every longhand whose value differs between `self`
	/// and `other`, skipping the groups they share.
	pub(super) fn for_each_difference(&self, other: &Self, mut f: impl FnMut(Property)) {
		for (g, (a, b)) in self.groups.iter().zip(&other.groups).enumerate() {
			if Rc::ptr_eq(a, b) {
				continue;
			}
			for (&p, (x, y)) in GROUPS[g].iter().zip(a.iter().zip(b.iter())) {
				if !value_eq(x, y) {
					f(p);
				}
			}
		}
		for (g, (a, b)) in self.registered.iter().zip(&other.registered).enumerate() {
			if Rc::ptr_eq(a, b) {
				continue;
			}
			for (i, p) in members(g).enumerate().take(a.len().max(b.len())) {
				if !value_eq(self.registered_at(g, i, p), other.registered_at(g, i, p)) {
					f(p);
				}
			}
		}
	}
}

impl PartialEq for Values {
	fn eq(&self, other: &Self) -> bool {
		self
			.groups
			.iter()
			.zip(&other.groups)
			.all(|(a, b)| Rc::ptr_eq(a, b) || slice_eq(a, b))
			&& (0..2).all(|g| self.registered_eq(other, g))
	}
}
thread_local! {
	/// Reusable per-group staging buffers for [`ValuesDraft`], boxed so
	/// taking and returning them is a single pointer move instead of moving
	/// and dropping every `Vec` per cascade.
	static SCRATCH: Cell<Option<Box<[Vec<Value>; GROUP_COUNT]>>> = const { Cell::new(None) };
}

/// Stages longhand writes during a cascade so each modified group allocates
/// at most one `Rc<[Value]>`, or reuses an equal group from the previous
/// style without allocating at all.
pub(super) struct ValuesDraft<'a> {
	/// Starting built-in groups (inherited from `parent`, reset from `reset`).
	base:          [&'a Rc<[Value]>; GROUP_COUNT],
	/// Starting registered groups (`reset`, `inherited`).
	reg_base:      [&'a Rc<[Value]>; 2],
	/// Per-group scratch buffers, returned to [`SCRATCH`] on drop.
	scratch:       Option<Box<[Vec<Value>; GROUP_COUNT]>>,
	/// Bitset of built-in groups staged in `scratch`.
	dirty:         u32,
	/// First proven difference from each base, or `u8::MAX` if unknown.
	first_diff:    [u8; GROUP_COUNT],
	/// Staged registered groups (`reset`, `inherited`).
	reg_dirty:     [Option<Vec<Value>>; 2],
	/// Bitset of registered groups modified more than once.
	reg_rewritten: u8,
	/// Initial style for late-registered longhands missing from `reg_base`.
	late:          OnceCell<Rc<ComputedStyle>>,
}

impl<'a> ValuesDraft<'a> {
	/// Starts staging values sharing inherited groups with `inherited` and
	/// reset groups with `reset`.
	pub(super) fn new(inherited: &'a Values, reset: &'a Values) -> Self {
		let scratch = SCRATCH
			.take()
			.unwrap_or_else(|| Box::new([const { Vec::new() }; GROUP_COUNT]));
		Self {
			base:          std::array::from_fn(|g| {
				if GROUP_INHERITED[g] {
					&inherited.groups[g]
				} else {
					&reset.groups[g]
				}
			}),
			reg_base:      [&reset.registered[0], &inherited.registered[1]],
			scratch:       Some(scratch),
			dirty:         0,
			first_diff:    [u8::MAX; GROUP_COUNT],
			reg_dirty:     [None, None],
			reg_rewritten: 0,
			late:          OnceCell::new(),
		}
	}

	/// The borrowed scratch buffers (always `Some` until [`Drop`]).
	#[inline]
	fn scratch(&self) -> &[Vec<Value>; GROUP_COUNT] {
		self
			.scratch
			.as_deref()
			.expect("ValuesDraft scratch present")
	}

	/// Mutable reference to the scratch buffers (always `Some` until [`Drop`]).
	#[inline]
	fn scratch_mut(&mut self) -> &mut [Vec<Value>; GROUP_COUNT] {
		self
			.scratch
			.as_deref_mut()
			.expect("ValuesDraft scratch present")
	}

	/// The current staged value of longhand `p`.
	#[inline]
	pub(super) fn get(&self, p: Property) -> &Value {
		if let Some(&(g, i)) = PLACE.get(p.index()) {
			let g = usize::from(g);
			let i = usize::from(i);
			if self.dirty & (1 << g) != 0 {
				return &self.scratch()[g][i];
			}
			return &self.base[g][i];
		}
		let (g, i) = registered_place(p);
		let slice = self.reg_dirty[g].as_deref().unwrap_or(self.reg_base[g]);
		match slice.get(i) {
			Some(value) => value,
			None => self.late.get_or_init(super::initial_style).get(p),
		}
	}

	/// Mutable reference to longhand `p`, staging its group first.
	pub(super) fn get_mut(&mut self, p: Property) -> &mut Value {
		if let Some(&(g, i)) = PLACE.get(p.index()) {
			let g = usize::from(g);
			let bit = 1u32 << g;
			if self.dirty & bit == 0 {
				self.dirty |= bit;
				let base = self.base[g];
				self.scratch_mut()[g].extend_from_slice(base);
			}
			if self.first_diff[g] == i {
				self.first_diff[g] = u8::MAX;
			}
			return &mut self.scratch_mut()[g][usize::from(i)];
		}
		let (g, i) = registered_place(p);
		self.reg_rewritten |= 1 << g;
		let vec = self.reg_dirty[g].get_or_insert_with(|| {
			let base = self.reg_base[g];
			let mut v = Vec::with_capacity(base.len().max(i + 1));
			v.extend_from_slice(base);
			v
		});
		if vec.len() <= i {
			let len = vec.len();
			vec.extend(members(g).skip(len).map(initial_value));
		}
		&mut vec[i]
	}

	/// Stores `value` for longhand `p` into the staged buffer.
	fn store(&mut self, p: Property, value: Value) {
		if let Some(&(g, i)) = PLACE.get(p.index()) {
			let g = usize::from(g);
			let bit = 1u32 << g;
			if self.dirty & bit == 0 {
				self.dirty |= bit;
				self.first_diff[g] = i;
				let i = usize::from(i);
				let base = self.base[g];
				let scratch = &mut self.scratch_mut()[g];
				scratch.reserve(base.len());
				scratch.extend_from_slice(&base[..i]);
				scratch.push(value);
				scratch.extend_from_slice(&base[i + 1..]);
			} else {
				if self.first_diff[g] == i {
					self.first_diff[g] = u8::MAX;
				}
				self.scratch_mut()[g][usize::from(i)] = value;
			}
			return;
		}
		let (g, i) = registered_place(p);
		if self.reg_dirty[g].is_none() && self.reg_base[g].len() > i {
			let base = self.reg_base[g];
			let mut v = Vec::with_capacity(base.len());
			v.extend_from_slice(&base[..i]);
			v.push(value);
			v.extend_from_slice(&base[i + 1..]);
			self.reg_dirty[g] = Some(v);
			return;
		}
		*self.get_mut(p) = value;
	}

	/// Sets longhand `p` to `value` unless it already holds that value.
	#[inline]
	pub(super) fn set(&mut self, p: Property, value: Value) {
		if !value_eq(self.get(p), &value) {
			self.store(p, value);
		}
	}

	/// [`Self::set`] cloning `value` only when it differs.
	#[inline]
	pub(super) fn copy(&mut self, p: Property, value: &Value) {
		if !value_eq(self.get(p), value) {
			self.store(p, value.clone());
		}
	}

	/// Builds [`Values`], reusing equal groups from `old` (or `base` when
	/// rewritten back) without allocating new `Rc<[Value]>`s.
	pub(super) fn finish(mut self, old: Option<&Values>) -> Values {
		let scratch_all = self
			.scratch
			.as_deref_mut()
			.expect("ValuesDraft scratch present");
		let dirty = self.dirty;
		let first_diff = &self.first_diff;
		let base_all = &self.base;
		let groups = std::array::from_fn(|g| {
			let bit = 1u32 << g;
			if dirty & bit == 0 {
				return Rc::clone(base_all[g]);
			}
			let base = base_all[g];
			let scratch = &mut scratch_all[g];
			let previous = old
				.map(|old| &old.groups[g])
				.filter(|old| !Rc::ptr_eq(old, base));
			let rc = if let Some(previous) = previous
				&& slice_eq(previous, scratch)
			{
				Rc::clone(previous)
			} else if first_diff[g] == u8::MAX && slice_eq(base, scratch) {
				Rc::clone(base)
			} else {
				scratch.drain(..).collect()
			};
			scratch.clear();
			rc
		});
		self.dirty = 0;
		let registered = std::array::from_fn(|g| {
			let Some(reg) = self.reg_dirty[g].take() else {
				return Rc::clone(self.reg_base[g]);
			};
			let rewritten = self.reg_rewritten & (1 << g) != 0;
			if let Some(old) = old
				&& (!Rc::ptr_eq(&old.registered[g], self.reg_base[g]) || rewritten)
				&& slice_eq(&old.registered[g], &reg)
			{
				Rc::clone(&old.registered[g])
			} else if rewritten && slice_eq(&reg, self.reg_base[g]) {
				Rc::clone(self.reg_base[g])
			} else {
				reg.into_iter().collect()
			}
		});
		Values { groups, registered, late: OnceCell::new() }
	}
}

impl Drop for ValuesDraft<'_> {
	fn drop(&mut self) {
		if let Some(mut scratch) = self.scratch.take() {
			let mut d = self.dirty;
			while d != 0 {
				let g = d.trailing_zeros() as usize;
				d &= d - 1;
				scratch[g].clear();
			}
			SCRATCH.set(Some(scratch));
		}
	}
}
