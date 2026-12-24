//! Keyed extents of a virtualized sequence: the one geometry model every
//! windowed list (a transcript, a nested column, Markdown chunks and
//! sections, code lines) places its items by.
//!
//! Each item is identified by a stable key and carries an estimate, and
//! once laid out a measurement taken off the item's box ([`Extents::record`]).
//! A measurement outlives what made it current:
//!
//! - an item whose content changes (a new `stamp`) keeps its last measurement
//!   as its extent until it is laid out again;
//! - a new layout constraint (a width or font change, [`Extents::invalidate`])
//!   leaves every measurement standing, as an inexact one that moves with the
//!   item's estimate ([`Extents::set_estimate`]);
//! - items reordered, inserted or removed around it keep theirs by key;
//! - an element remounted inside a virtualized item takes ownership of its
//!   nested list's existing model again (`crate::memo`).
//!
//! So an extent never goes back to a bare estimate, and windows picked by it
//! do not depend on how often their items were mounted. Were it to stand
//! as it is at a new width, a list wrapped at 20 columns would count as
//! several times too tall at 90, and the window over it take many layouts to
//! find what the clip shows. [`Extents::exact`] tells whether an
//! item's extent was laid out under the current content and constraint.
//!
//! An item the host already knows lays out without a box (a folded block)
//! stands in so until laid out ([`Extents::set_boxless`]): no room, nor the
//! gap after it, its estimate kept for when it shows again. A list whose
//! items are mostly hidden then reaches its window in one layout rather
//! than one per screenful of estimates.
//!
//! Positions are Fenwick sums: changing one item's extent, the top of an
//! item, the total and the items a pixel interval reaches cost O(log n)
//! (searches O(log² n)), however long the sequence; only a change of the
//! order, the length or the gap costs a rebuild.
//!
//! # Example
//!
//! ```
//! use stencil_ui::Extents;
//!
//! let mut list = Extents::<u32>::default();
//! list.sync([(0, 0), (1, 0), (2, 0)], |_, _| 20.0);
//! list.record(&1, 50.0, 0.0);
//! assert_eq!(list.top(2), 70.0);
//! // A new width keeps what was measured, inexact until laid out again.
//! list.invalidate();
//! assert_eq!(list.extent(1), 50.0);
//! assert!(!list.exact(1));
//! ```

use std::{
	borrow::Borrow,
	hash::Hash,
	ops::{Range, RangeInclusive},
};

use stencil_hash::HashMap;
use stencil_math::FiniteF32;

/// One item's laid-out extent.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Measure {
	/// Its extent (px): [`Self::taken`], or what became of it at another
	/// constraint ([`Self::moved`]).
	px:       f32,
	/// Its extent (px), as [`Extents::record`] took it.
	taken:    f32,
	/// The part of `px` after its box (its bottom margin and gap).
	after:    f32,
	/// The [`Extents::epoch`] it was taken in; 0: under an unrelated
	/// constraint.
	epoch:    u32,
	/// The item's content stamp it was taken at.
	stamp:    u64,
	/// It was laid out with a box: one without (`display: none`) takes no
	/// room, nor the gap after it ([`Extents::record_none`]).
	boxed:    bool,
	/// The item's estimate when it was taken, for the same content; `None`
	/// when it had none.
	estimate: Option<f32>,
}

impl Measure {
	/// The measurement as it stands once the item's estimate is `estimate`:
	/// its box moves with the estimate, by as many px or as large a part of
	/// itself, whichever leaves it smaller (rounding to whole rows makes
	/// either overshoot, and a window mounts too few items over extents too
	/// large, but only spares over ones too small). Always from what was
	/// taken, so passing widths don't add up. `None` when it has nothing to
	/// move by or stays.
	fn moved(self, estimate: f32) -> Option<Self> {
		let was = self.estimate.filter(|_| estimate > 0.0)?;
		let own = self.taken - self.after;
		if own <= 0.0 {
			return None;
		}
		let scaled = own * (estimate / was);
		let shifted = own + (estimate - was);
		let box_px = if shifted > 0.0 {
			scaled.min(shifted)
		} else {
			scaled
		};
		let px = box_px + self.after;
		(px != self.px).then_some(Self { px, ..self })
	}
}

/// One item of an [`Extents`].
#[derive(Clone, Debug)]
struct Item<K> {
	key:       K,
	/// Never reused while the [`Extents`] lives: identifies the item to
	/// hosts holding a position on it ([`Extents::serial`]).
	serial:    u64,
	/// Its content stamp ([`Extents::sync`]).
	stamp:     u64,
	/// What stands in for it until it is laid out.
	estimate:  f32,
	/// The content stamp `estimate` was given for.
	estimated: u64,
	/// Until laid out it stands in as laid out without a box, `estimate`
	/// kept for when it shows ([`Extents::set_boxless`]).
	boxless:   bool,
	/// Its last laid-out extent.
	measure:   Option<Measure>,
}

/// An estimate as it stands in for an item: finite ([`FiniteF32`] rejects
/// NaN and infinities, which leave the item as it was) and at least zero.
fn admit(px: f32) -> Option<f32> {
	FiniteF32::new(px).map(|px| px.non_negative().get())
}

impl<K> Item<K> {
	const fn extent(&self) -> f32 {
		match self.measure {
			Some(m) => m.px,
			None if self.boxless => 0.0,
			None => self.estimate,
		}
	}

	/// Whether it takes room, and so a gap after it: estimated with a box,
	/// or laid out with one.
	fn takes_room(&self) -> bool {
		self.measure.map_or(!self.boxless, |m| m.boxed)
	}

	/// What it adds to the sums: its extent, and the gap after it when it
	/// takes room; never below zero (an extent below minus a gap that has
	/// since shrunk), so positions only grow.
	fn span(&self, gap: f32) -> f64 {
		let gap = if self.takes_room() {
			f64::from(gap)
		} else {
			0.0
		};
		(f64::from(self.extent()) + gap).max(0.0)
	}
}

/// A Fenwick tree over non-negative values: point updates, prefix sums and
/// the longest prefix within a bound in O(log n).
#[derive(Clone, Debug, Default)]
struct Fenwick {
	/// 1-based; `tree[0]` unused.
	tree: Vec<f64>,
}

impl Fenwick {
	fn build(values: impl ExactSizeIterator<Item = f64>) -> Self {
		let n = values.len();
		let mut tree = Vec::with_capacity(n + 1);
		tree.push(0.0);
		tree.extend(values);
		for i in 1..=n {
			let j = i + i.isolate_lowest_one();
			if j <= n {
				let v = tree[i];
				tree[j] += v;
			}
		}
		Self { tree }
	}

	/// Adds `delta` to value `index`.
	fn add(&mut self, index: usize, delta: f64) {
		let mut i = index + 1;
		while i < self.tree.len() {
			self.tree[i] += delta;
			i += i.isolate_lowest_one();
		}
	}

	/// The sum of the first `count` values.
	fn prefix(&self, count: usize) -> f64 {
		let mut i = count.min(self.tree.len().saturating_sub(1));
		let mut sum = 0.0;
		while i > 0 {
			sum += self.tree[i];
			i &= i - 1;
		}
		sum
	}

	/// The most leading values whose sum stays within `bound`.
	fn within(&self, bound: f64) -> usize {
		let n = self.tree.len().saturating_sub(1);
		let mut at = 0;
		let mut left = bound;
		let mut step = n.isolate_highest_one();
		while step > 0 {
			let next = at + step;
			if next <= n && self.tree[next] <= left {
				at = next;
				left -= self.tree[next];
			}
			step >>= 1;
		}
		at
	}
}

/// Measured and estimated extents of a keyed sequence (see the module docs).
#[derive(Clone, Debug)]
pub struct Extents<K> {
	items:     Vec<Item<K>>,
	/// Index of each key in `items`.
	positions: HashMap<K, usize>,
	/// Each item's [`Item::span`].
	sums:      Fenwick,
	/// 1 for each item that takes room.
	rooms:     Fenwick,
	/// Last item taking room; only a change of room membership can move it.
	last_room: Option<usize>,
	/// Revision of item positions and extents, independent of measurement
	/// freshness.
	geometry:  u64,
	/// Space between consecutive items (px).
	gap:       f32,
	/// Counts layout constraints ([`Extents::invalidate`]), from 1.
	epoch:     u32,
	/// The constraint [`Extents::constrain`] last took.
	bound:     Option<[u32; 2]>,
	/// The next item serial.
	serial:    u64,
	/// Counts changes to the extents ([`Extents::revision`]).
	revision:  u64,
}

impl<K> Default for Extents<K> {
	fn default() -> Self {
		Self {
			items:     Vec::new(),
			positions: HashMap::default(),
			sums:      Fenwick::default(),
			rooms:     Fenwick::default(),
			last_room: None,
			geometry:  0,
			gap:       0.0,
			epoch:     1,
			bound:     None,
			serial:    0,
			revision:  0,
		}
	}
}

/// The items a window mounts and the space standing in for the rest
/// ([`Extents::span`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
	/// The items mounted, by index.
	pub range: Range<usize>,
	/// The space above them, without the gap that follows it.
	pub above: f32,
	/// The space below them, without the gap that precedes it.
	pub below: f32,
}

impl<K: Clone + Eq + Hash> Extents<K> {
	/// Sets the space between consecutive items; true when it changed.
	pub fn set_gap(&mut self, gap: f32) -> bool {
		if !gap.is_finite() {
			return false;
		}
		let gap = gap.max(0.0);
		if (self.gap - gap).abs() < f32::EPSILON {
			return false;
		}
		self.gap = gap;
		self.rebuild();
		true
	}

	/// Rebuilds the sums from the items, a change to every position.
	fn rebuild(&mut self) {
		let gap = self.gap;
		self.sums = Fenwick::build(self.items.iter().map(|item| item.span(gap)));
		self.rooms = Fenwick::build(
			self
				.items
				.iter()
				.map(|item| if item.takes_room() { 1.0 } else { 0.0 }),
		);
		self.last_room = self.items.iter().rposition(Item::takes_room);
		self.geometry += 1;
		self.revision += 1;
	}

	/// Changes item `index` by `change`, keeping the sums; true when its
	/// state changed.
	fn update(&mut self, index: usize, change: impl FnOnce(&mut Item<K>)) -> bool {
		let gap = self.gap;
		let item = &mut self.items[index];
		let state = |item: &Item<K>| (item.estimate, item.boxless, item.measure);
		let (span, room, before) = (item.span(gap), item.takes_room(), state(item));
		let px = item.extent();
		change(item);
		if state(item) == before {
			return false;
		}
		let (now, takes) = (item.span(gap), item.takes_room());
		if now != span {
			self.sums.add(index, now - span);
		}
		if takes != room {
			self.rooms.add(index, if takes { 1.0 } else { -1.0 });
			if takes {
				self.last_room = Some(self.last_room.map_or(index, |last| last.max(index)));
			} else if self.last_room == Some(index) {
				let left = self.rooms.prefix(index);
				self.last_room = (left >= 0.5).then(|| self.rooms.within(left - 0.5));
			}
		}
		if px != item.extent() || room != takes {
			self.geometry += 1;
		}
		self.revision += 1;
		true
	}

	/// Counts changes to any extent, the gap, the order or the constraint:
	/// a projection of the extents taken at one revision holds until it
	/// moves.
	pub const fn revision(&self) -> u64 {
		self.revision
	}

	/// Counts changes to item positions, extents and order, not to content
	/// stamps.
	pub(crate) const fn geometry_revision(&self) -> u64 {
		self.geometry
	}

	/// Starts a new layout constraint: every measurement stays as the
	/// items' extent, inexact until laid out again.
	pub const fn invalidate(&mut self) {
		self.epoch += 1;
		self.revision += 1;
	}

	/// Takes `width` and `line` (px) as the layout constraint, invalidating
	/// the measurements when either changed; true when it did.
	pub fn constrain(&mut self, width: f32, line: f32) -> bool {
		if !width.is_finite() || !line.is_finite() {
			return false;
		}
		let bound = [width.to_bits(), line.to_bits()];
		if self.bound == Some(bound) {
			return false;
		}
		let first = self.bound.is_none();
		self.bound = Some(bound);
		if !first {
			self.invalidate();
		}
		!first
	}

	/// The current constraint's count, from 1.
	pub const fn epoch(&self) -> u32 {
		self.epoch
	}

	/// Takes `items` (key and content stamp, in order) as the sequence. An
	/// item already present keeps its serial and measurement; `estimate`
	/// (called with its new index) gives what stands in for a new item, or
	/// an item whose stamp changed and has no measurement. True when
	/// anything changed.
	pub fn sync(
		&mut self,
		items: impl IntoIterator<Item = (K, u64)>,
		mut estimate: impl FnMut(usize, &K) -> f32,
	) -> bool {
		let mut items = items.into_iter();
		let mut prefix = 0;
		let first = loop {
			match items.next() {
				Some((key, stamp))
					if self
						.items
						.get(prefix)
						.is_some_and(|v| v.key == key && v.stamp == stamp) =>
				{
					prefix += 1;
				},
				mismatch => break mismatch,
			}
		};
		if first.is_none() && prefix == self.items.len() {
			return false;
		}
		let old = std::mem::take(&mut self.items);
		let mut changed = false;
		let mut taken = vec![false; old.len()];
		taken[..prefix].fill(true);
		let mut next = Vec::with_capacity(old.len());
		next.extend_from_slice(&old[..prefix]);
		for (n, (key, stamp)) in first.into_iter().chain(items).enumerate() {
			let index = prefix + n;
			let found = old
				.get(index)
				.filter(|item| item.key == key)
				.map(|_| index)
				.or_else(|| self.positions.get(&key).copied())
				.filter(|&at| !taken[at]);
			let item = if let Some(at) = found {
				taken[at] = true;
				let mut item = old[at].clone();
				changed |= at != index;
				if item.stamp != stamp {
					item.stamp = stamp;
					if item.measure.is_none()
						&& let Some(px) = admit(estimate(index, &key))
					{
						item.estimate = px;
						item.estimated = stamp;
					}
					changed = true;
				}
				item
			} else {
				changed = true;
				self.serial += 1;
				Item {
					estimate: admit(estimate(index, &key)).unwrap_or(0.0),
					estimated: stamp,
					boxless: false,
					key,
					serial: self.serial,
					stamp,
					measure: None,
				}
			};
			next.push(item);
		}
		changed |= next.len() != old.len();
		self.items = next;
		if changed {
			self.positions.clear();
			self.positions.extend(
				self
					.items
					.iter()
					.enumerate()
					.map(|(i, item)| (item.key.clone(), i)),
			);
			self.rebuild();
		}
		changed
	}

	/// Resumes a removed container's owned model. Its replacement may have
	/// registered its items before its enclosing keyed item was known, so
	/// reconcile that sequence once, when the container binds to its memo.
	/// An unchanged order keeps the previous allocations and item serials;
	/// changed content keeps its old measurement as an inexact stand-in.
	pub(crate) fn resume(&mut self, mut previous: Self) {
		if let Some([width, line]) = self.bound {
			previous.constrain(f32::from_bits(width), f32::from_bits(line));
			previous.set_gap(self.gap);
		}
		let same_order = self.items.len() == previous.items.len()
			&& self
				.items
				.iter()
				.zip(&previous.items)
				.all(|(item, old)| item.key == old.key);
		if !same_order {
			previous.sync(self.items.iter().map(|item| (item.key.clone(), item.stamp)), |i, _| {
				self.items[i].estimate
			});
		}
		for (i, item) in self.items.iter().enumerate() {
			if same_order {
				previous.restamp(&item.key, item.stamp, || item.estimate);
			}
			previous.set_estimate_at(i, item.estimate);
			previous.set_boxless_at(i, item.boxless);
			if let Some(measure) = item.measure {
				let epoch = if self.bound == previous.bound && measure.epoch == self.epoch {
					previous.epoch
				} else {
					0
				};
				previous.update(i, |old| old.measure = Some(Measure { epoch, ..measure }));
			}
		}
		// The receiving container keeps its instance: retire any projection
		// of its provisional extents, even if both counters happened to match.
		previous.geometry = self.geometry + 1;
		*self = previous;
	}

	/// Changes item `key`'s content stamp, re-estimating it when it has no
	/// measurement; true when it changed.
	pub fn restamp<Q>(&mut self, key: &Q, stamp: u64, estimate: impl FnOnce() -> f32) -> bool
	where
		K: Borrow<Q>,
		Q: Hash + Eq + ?Sized,
	{
		let Some(&i) = self.positions.get(key) else {
			return false;
		};
		if self.items[i].stamp == stamp {
			return false;
		}
		self.items[i].stamp = stamp;
		self.update(i, |item| {
			if item.measure.is_none()
				&& let Some(px) = admit(estimate())
			{
				item.estimate = px;
				item.estimated = stamp;
			}
		});
		self.revision += 1;
		true
	}

	/// Replaces item `key`'s estimate, which stands in for it until it is
	/// measured; true when its extent changed. A measurement taken under
	/// another constraint moves with the estimate since. A
	/// non-finite estimate is rejected (false, nothing changes); a negative
	/// one counts as zero.
	pub fn set_estimate<Q>(&mut self, key: &Q, px: f32) -> bool
	where
		K: Borrow<Q>,
		Q: Hash + Eq + ?Sized,
	{
		let Some(&i) = self.positions.get(key) else {
			return false;
		};
		self.set_estimate_at(i, px)
	}

	/// [`Self::set_estimate`] by index.
	pub fn set_estimate_at(&mut self, index: usize, px: f32) -> bool {
		let Some(px) = admit(px) else {
			return false;
		};
		let epoch = self.epoch;
		let Some(item) = self.items.get_mut(index) else {
			return false;
		};
		item.estimated = item.stamp;
		let moved = item
			.measure
			.filter(|m| m.epoch != epoch)
			.and_then(|m| m.moved(px));
		if (item.estimate - px).abs() <= f32::EPSILON && moved.is_none() {
			return false;
		}
		let before = item.extent();
		// A boxless item, or one measured under this constraint, keeps its
		// extent: the estimate waits.
		if item.measure.is_none() || moved.is_some() {
			self.update(index, |item| {
				item.estimate = px;
				item.measure = moved;
			});
		} else {
			item.estimate = px;
		}
		self.items[index].extent() != before
	}

	/// Has item `key` stand in, until it is laid out, as laid out without a
	/// box (`on`: no room, nor the gap after it, as [`Self::record_none`]
	/// records one) or by its estimate again; a measurement stands either
	/// way. True when what stands in for it changed.
	pub fn set_boxless<Q>(&mut self, key: &Q, on: bool) -> bool
	where
		K: Borrow<Q>,
		Q: Hash + Eq + ?Sized,
	{
		let Some(&i) = self.positions.get(key) else {
			return false;
		};
		self.set_boxless_at(i, on)
	}

	/// [`Self::set_boxless`] by index.
	fn set_boxless_at(&mut self, index: usize, on: bool) -> bool {
		let Some(item) = self.items.get(index) else {
			return false;
		};
		if item.boxless == on {
			return false;
		}
		if item.measure.is_none() {
			return self.update(index, |item| item.boxless = on);
		}
		self.items[index].boxless = on;
		false
	}

	/// Records item `key` as laid out `px` tall (`after` of which follows
	/// its box) under the current content and constraint; true when its
	/// extent moved by half a pixel or more. A negative margin pulling what
	/// follows up over the item takes `px` below zero, down to minus the
	/// gap: there the item takes no room, the gap after it included.
	pub fn record<Q>(&mut self, key: &Q, px: f32, after: f32) -> bool
	where
		K: Borrow<Q>,
		Q: Hash + Eq + ?Sized,
	{
		let Some(&i) = self.positions.get(key) else {
			return false;
		};
		self.record_at(i, px, after)
	}

	/// [`Self::record`] by index.
	pub fn record_at(&mut self, index: usize, px: f32, after: f32) -> bool {
		if !px.is_finite() || !after.is_finite() {
			return false;
		}
		let epoch = self.epoch;
		let Some(item) = self.items.get(index) else {
			return false;
		};
		let px = px.max(-self.gap);
		let moved = (item.extent() - px).abs() >= 0.5;
		let estimate = (item.estimated == item.stamp && item.estimate > 0.0).then_some(item.estimate);
		let measure =
			Measure { px, taken: px, after, epoch, stamp: item.stamp, boxed: true, estimate };
		self.update(index, |item| item.measure = Some(measure));
		moved
	}

	/// Records item `key` as laid out without a box (`display: none`): it
	/// takes no room, nor the gap after it, as such an element is no flex or
	/// grid item. True when its extent moved by half a pixel or more.
	pub fn record_none<Q>(&mut self, key: &Q) -> bool
	where
		K: Borrow<Q>,
		Q: Hash + Eq + ?Sized,
	{
		let Some(&i) = self.positions.get(key) else {
			return false;
		};
		let epoch = self.epoch;
		let item = &self.items[i];
		let moved = item.extent() >= 0.5 || (item.takes_room() && self.gap > 0.0);
		let measure = Measure {
			px: 0.0,
			taken: 0.0,
			after: 0.0,
			epoch,
			stamp: item.stamp,
			boxed: false,
			estimate: None,
		};
		self.update(i, |item| item.measure = Some(measure));
		moved
	}

	/// How many items there are.
	pub const fn len(&self) -> usize {
		self.items.len()
	}

	/// Whether there are none.
	pub const fn is_empty(&self) -> bool {
		self.items.is_empty()
	}

	/// Item `index`'s key.
	pub fn key(&self, index: usize) -> &K {
		&self.items[index].key
	}

	/// The index of item `key`.
	pub fn index<Q>(&self, key: &Q) -> Option<usize>
	where
		K: Borrow<Q>,
		Q: Hash + Eq + ?Sized,
	{
		self.positions.get(key).copied()
	}

	/// Item `index`'s serial: never reused for another item.
	pub fn serial(&self, index: usize) -> u64 {
		self.items[index].serial
	}

	/// Item `index`'s content stamp.
	pub fn stamp(&self, index: usize) -> u64 {
		self.items[index].stamp
	}

	/// Item `index`'s extent (px): laid out, else estimated.
	pub fn extent(&self, index: usize) -> f32 {
		self.items[index].extent()
	}

	/// First item from `from` with a positive extent (not just a gap).
	pub(crate) fn next_positive(&self, from: usize) -> Option<usize> {
		self
			.items
			.get(from..)?
			.iter()
			.position(|item| item.extent() > 0.0)
			.map(|i| from + i)
	}

	/// The part of item `index`'s extent after its box (its bottom
	/// margin): as laid out, else 0.
	pub fn after(&self, index: usize) -> f32 {
		self.items[index].measure.map_or_default(|m| m.after)
	}

	/// The space between consecutive items (px).
	pub const fn gap(&self) -> f32 {
		self.gap
	}

	/// Whether item `index`'s extent was laid out under its current content
	/// and the current constraint.
	pub fn exact(&self, index: usize) -> bool {
		let item = &self.items[index];
		item
			.measure
			.is_some_and(|m| m.epoch == self.epoch && m.stamp == item.stamp)
	}

	/// The constraint epoch item `index` was last laid out in, whether or
	/// not its content changed since: what its extent's width wraps to; 0
	/// when never laid out under one of this list's constraints.
	pub fn laid_out_in(&self, index: usize) -> u32 {
		self.items[index].measure.map_or_default(|m| m.epoch)
	}

	/// The top (px from the first item's) of the item at `count` items in,
	/// `count` clamped to the length. Gaps separate the items that take
	/// room: the last such item has none after it.
	fn top_at(&self, count: usize) -> f64 {
		let count = count.min(self.items.len());
		let sum = self.sums.prefix(count);
		if self.last_room.is_some_and(|last| count > last) {
			sum - f64::from(self.gap)
		} else {
			sum
		}
	}

	/// How many of the counts `from..to` satisfy `pred` on their top, `pred`
	/// holding for a leading run of them.
	fn leading(&self, from: usize, to: usize, pred: impl Fn(f64) -> bool) -> usize {
		let (mut lo, mut hi) = (from, to);
		while lo < hi {
			let mid = lo.midpoint(hi);
			if pred(self.top_at(mid)) {
				lo = mid + 1;
			} else {
				hi = mid;
			}
		}
		lo - from
	}

	/// Item `index`'s top (px from the first item's).
	pub fn top(&self, index: usize) -> f32 {
		#[expect(clippy::cast_possible_truncation, reason = "px")]
		let top = self.top_at(index) as f32;
		top
	}

	/// The whole sequence's extent, gaps included.
	pub fn total(&self) -> f32 {
		self.top(self.items.len())
	}

	/// The index of the item at `y` (px from the first item's top),
	/// clamped to the items; `None` when there are none.
	pub fn at(&self, y: f32) -> Option<usize> {
		let len = self.items.len();
		if len == 0 {
			return None;
		}
		let y = f64::from(y);
		Some(self.leading(1, len + 1, |end| end <= y).min(len - 1))
	}

	/// The items `lo..hi` (px) reaches.
	pub fn range(&self, lo: f32, hi: f32) -> Range<usize> {
		let len = self.items.len();
		let (lo, hi) = (f64::from(lo), f64::from(hi));
		let gap = f64::from(self.gap);
		let total = self.top_at(len);
		// Items whose box ends above `lo` (the gap after one is not its own).
		let first = self.leading(1, len + 1, |end| {
			let edge = if end < total { end - gap } else { end };
			edge < lo
		});
		let end = self.leading(0, len, |top| top <= hi);
		first.min(end)..end
	}

	/// How many of the items `range` take room (laid out with a box, or
	/// estimated without standing in as boxless): the rows a virtual
	/// window's budget counts ([`crate::MAX_LIVE_ROWS`]).
	pub fn rooms(&self, range: Range<usize>) -> usize {
		let len = self.items.len();
		let (start, end) = (range.start.min(len), range.end.min(len));
		if start >= end {
			return 0;
		}
		#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a count")]
		let rooms = (self.rooms.prefix(end) - self.rooms.prefix(start)).round() as usize;
		rooms
	}

	/// The lengths `n` whose leading items `0..n` hold exactly `rooms` items
	/// taking room: from just past the `rooms`-th such item (0 for none) to
	/// the next one, or to the end past the last; `rooms` past how many
	/// there are gives the end alone.
	pub fn room_lengths(&self, rooms: usize) -> RangeInclusive<usize> {
		let len = self.items.len();
		// Prefix sums of 0/1 values are exact: half-integer bounds split them.
		let count = rooms as f64;
		let first = if rooms == 0 {
			0
		} else {
			(self.rooms.within(count - 0.5) + 1).min(len)
		};
		first..=self.rooms.within(count + 0.5)
	}

	/// `range` mounted, with the space of the items around it.
	pub fn span(&self, range: Range<usize>) -> Slice {
		let total = self.top_at(self.items.len());
		let gap = f64::from(self.gap);
		let start = self.top_at(range.start);
		let above = if range.is_empty() || range.start == 0 {
			start
		} else {
			start - gap
		}
		.max(0.0);
		let below = (total - self.top_at(range.end)).max(0.0);
		#[expect(clippy::cast_possible_truncation, reason = "px")]
		let slice = Slice { range, above: above as f32, below: below as f32 };
		slice
	}
}

#[cfg(test)]
mod tests {
	use super::Extents;

	fn list(n: u32) -> Extents<u32> {
		let mut list = Extents::default();
		list.sync((0..n).map(|k| (k, 0)), |_, _| 10.0);
		list
	}

	#[test]
	fn measurements_survive_reorders_inserts_and_removals_by_key() {
		let mut list = list(4);
		list.record(&2, 40.0, 0.0);
		let serial = list.serial(2);
		list.sync([(9, 0), (2, 0), (0, 0)], |_, _| 5.0);
		assert_eq!(list.index(&2), Some(1));
		assert_eq!(list.extent(1), 40.0);
		assert_eq!(list.serial(1), serial, "a kept item keeps its identity");
		assert_eq!(list.extent(0), 5.0, "a new item stands in by its estimate");
		assert_eq!(list.total(), 55.0);
	}

	#[test]
	fn non_finite_estimates_are_rejected_and_negative_ones_count_as_zero() {
		let mut list = list(3);
		assert!(!list.set_estimate(&0, f32::NAN));
		assert!(!list.set_estimate(&0, f32::INFINITY));
		assert!(!list.set_estimate(&0, f32::NEG_INFINITY));
		assert_eq!(list.total(), 30.0, "rejected estimates leave the item as it was");
		assert!(list.set_estimate(&0, -4.0));
		assert_eq!(list.extent(0), 0.0);
		// A restamped item keeps its estimate over a non-finite one; a new one
		// stands at zero.
		list.sync(
			[(0, 1), (1, 0), (2, 0), (3, 0)],
			|_, k| if *k == 0 { f32::NAN } else { f32::INFINITY },
		);
		assert_eq!(list.extent(0), 0.0);
		assert_eq!(list.extent(1), 10.0);
		assert_eq!(list.extent(3), 0.0);
		assert_eq!(list.total(), 20.0);
	}

	#[test]
	fn a_measurement_is_never_replaced_by_an_estimate() {
		let mut list = list(2);
		list.record(&0, 80.0, 0.0);
		// New content: the old height stays until laid out again.
		list.sync([(0, 1), (1, 0)], |_, _| 3.0);
		assert_eq!(list.extent(0), 80.0);
		assert!(!list.exact(0));
		assert_eq!(list.laid_out_in(0), 1, "still laid out at the same width");
		assert_eq!(list.laid_out_in(1), 0, "never laid out");
		assert!(!list.set_estimate(&0, 3.0), "a measured item ignores estimates");
		// A new constraint: inexact, same extent.
		assert!(!list.constrain(100.0, 17.0), "the first constraint invalidates nothing");
		list.record(&0, 70.0, 0.0);
		assert!(list.exact(0));
		assert!(list.constrain(200.0, 17.0));
		assert_eq!(list.extent(0), 70.0);
		assert!(!list.exact(0));
		assert_eq!(list.laid_out_in(0), 1, "not laid out at the new width yet");
		list.record(&0, 60.0, 0.0);
		assert!(list.exact(0));
		assert_eq!(list.laid_out_in(0), 2);
	}

	#[test]
	fn a_stale_measurement_moves_with_its_estimate() {
		let mut list = list(3);
		list.constrain(200.0, 17.0);
		// Wrapped at 200 px: 12 px after its box, and 10 px more than estimated.
		list.set_estimate(&0, 120.0);
		list.record(&0, 142.0, 12.0);
		list.record(&1, 20.0, 0.0);
		// Its content changed after its estimate was given.
		list.restamp(&2, 1, || 0.0);
		list.record(&2, 400.0, 0.0);
		assert_eq!(list.total(), 562.0);

		for _ in 0..3 {
			list.constrain(800.0, 17.0);
			assert!(list.set_estimate(&0, 30.0), "a quarter of the rows");
			assert_eq!(list.extent(0), 44.5, "a quarter of its box, less than 90 px off it");
			assert!(!list.exact(0));
			assert!(!list.set_estimate(&1, 10.0), "a line estimated alike stays");
			assert!(!list.set_estimate(&2, 30.0), "nothing to move it by");
			assert_eq!(list.extent(2), 400.0);
			assert_eq!(list.total(), 464.5);

			// Two rows estimated as one: five more estimated ones make six, not
			// ten.
			list.constrain(40.0, 17.0);
			assert!(list.set_estimate(&1, 50.0));
			assert_eq!(list.extent(1), 60.0);

			// Back at the first width without a layout between: what it was.
			list.constrain(200.0, 17.0);
			assert!(list.set_estimate(&0, 120.0));
			assert!(list.set_estimate(&1, 10.0));
			assert_eq!((list.extent(0), list.extent(1)), (142.0, 20.0));
		}
		// Laid out, only another layout changes it.
		list.record(&0, 150.0, 12.0);
		assert!(!list.set_estimate(&0, 60.0));
		assert_eq!(list.extent(0), 150.0);
	}

	#[test]
	fn a_boxless_item_takes_no_room_nor_gap_until_it_shows_or_is_laid_out() {
		let mut list = list(3);
		list.set_gap(2.0);
		assert_eq!(list.total(), 34.0);
		assert!(list.set_boxless(&1, true));
		assert_eq!(list.total(), 22.0, "no room, nor the gap after it");
		assert_eq!(list.top(2), 12.0);
		assert!(!list.set_estimate(&1, 30.0), "a new estimate waits for it to show");
		assert_eq!(list.total(), 22.0);
		assert!(list.set_boxless(&1, false));
		assert_eq!(list.total(), 54.0, "it shows at its estimate");
		list.record(&1, 5.0, 0.0);
		assert!(!list.set_boxless(&1, true), "a measurement stands");
		assert_eq!(list.total(), 29.0);
	}

	#[test]
	fn spans_preserve_the_total_and_place_items_between_gaps() {
		let mut list = Extents::default();
		list.sync((0..4).map(|k| (k, 0)), |_, _| 0.0);
		list.set_gap(2.0);
		for (k, px) in [(0, 10.0), (1, 20.0), (2, 30.0), (3, 40.0)] {
			list.record(&k, px, 0.0);
		}
		assert_eq!(list.total(), 106.0);
		assert_eq!(list.range(34.0, 60.0), 2..3);
		let middle = list.span(2..3);
		assert_eq!(middle.above + 2.0, list.top(2));
		assert_eq!(middle.above + 2.0 + 30.0 + 2.0 + middle.below, list.total());
		let none = list.span(0..0);
		assert_eq!(none.above + none.below, list.total());
		assert_eq!(list.range(200.0, 300.0), 4..4);
		assert_eq!(list.at(33.0), Some(1));
		assert_eq!(list.at(1e9), Some(3));
	}

	#[test]
	fn an_item_without_a_box_takes_no_room_nor_a_gap() {
		let mut list = Extents::default();
		list.sync((0..4).map(|k| (k, 0)), |_, _| 0.0);
		list.set_gap(2.0);
		for (k, px) in [(0, 10.0), (1, 20.0), (2, 30.0)] {
			list.record(&k, px, 0.0);
		}
		list.record_none(&3);
		assert_eq!(list.total(), 64.0, "the trailing hidden item takes no gap either");
		assert!(list.record_none(&1), "hiding a laid-out item moves what follows");
		assert_eq!(list.top(2), 12.0);
		assert_eq!(list.total(), 42.0);
		list.record(&1, 20.0, 0.0);
		assert_eq!(list.top(2), 34.0, "shown again, it takes its room and gap");
	}

	#[test]
	fn an_item_pulled_up_by_its_margin_takes_back_its_gap() {
		let mut list = Extents::default();
		list.sync((0..3).map(|k| (k, 0)), |_, _| 0.0);
		list.set_gap(20.0);
		list.record(&0, 30.0, 0.0);
		// No height, a top margin of minus the gap: a footer hung over the gap.
		list.record(&1, -20.0, 0.0);
		list.record(&2, 40.0, 0.0);
		assert_eq!(list.top(2), 50.0, "what follows sits one gap under the first");
		assert_eq!(list.total(), 90.0);
		list.record(&2, -20.0, 0.0);
		assert_eq!(list.total(), 30.0, "trailing, they end where the first does");
		list.record(&1, -50.0, 0.0);
		assert_eq!(list.top(2), 50.0, "none takes back more than its gap");
	}

	#[test]
	fn a_remounted_list_resumes_the_owned_model_and_its_stale_sizes() {
		let mut old = list(100_000);
		old.constrain(300.0, 17.0);
		old.record(&0, 50.0, 0.0);
		old.record(&1, 60.0, 0.0);
		let storage = (old.items.as_ptr(), old.sums.tree.as_ptr(), old.rooms.tree.as_ptr());
		let serial = old.serial(1);
		let mut new = Extents::default();
		new.sync((0..100_000).map(|key| (key, u64::from(key == 1))), |_, _| 10.0);
		new.constrain(300.0, 17.0);
		new.record(&2, 33.0, 0.0);
		new.resume(old);
		assert_eq!(
			(new.items.as_ptr(), new.sums.tree.as_ptr(), new.rooms.tree.as_ptr()),
			storage,
			"the logical model and logarithmic indexes move, not clone"
		);
		assert_eq!(new.serial(1), serial);
		assert_eq!(new.extent(0), 50.0);
		assert!(new.exact(0));
		assert_eq!(new.extent(1), 60.0, "changed content keeps the previous size");
		assert!(!new.exact(1), "the old stamp must not become fresh");
		assert_eq!(new.extent(2), 33.0, "its own measurement stays");
		let mut wider = list(100_000);
		wider.constrain(500.0, 17.0);
		wider.resume(new);
		assert_eq!(wider.extent(0), 50.0, "stands in at another width");
		assert!(!wider.exact(0));
	}

	#[test]
	fn resuming_reconciles_logical_deletions_and_does_not_refresh_invalidated_sizes() {
		let mut old = list(3);
		old.constrain(300.0, 17.0);
		old.record(&1, 60.0, 0.0);
		let serial = old.serial(1);
		old.invalidate();
		let mut new = Extents::default();
		new.sync([(2, 0), (1, 0), (9, 0)], |_, _| 7.0);
		new.constrain(300.0, 17.0);
		new.resume(old);
		assert_eq!(new.index(&0), None);
		assert_eq!(new.serial(1), serial);
		assert_eq!(new.extent(1), 42.0, "its stale size follows its estimate");
		assert!(!new.exact(1), "equal bounds do not erase constraint provenance");
		assert_eq!(new.extent(2), 7.0);
		assert!(new.serial(2) > serial);
	}

	/// Positions as a plain prefix walk computes them.
	fn naive(list: &Extents<u32>) -> Vec<f32> {
		let rooms: Vec<bool> = (0..list.len())
			.map(|i| list.items[i].takes_room())
			.collect();
		let last = rooms.iter().rposition(|&r| r).unwrap_or(0);
		let mut tops = vec![0.0];
		let mut top = 0.0;
		for (i, &room) in rooms.iter().enumerate() {
			top += list.extent(i);
			if i < last && room {
				top += list.gap();
			}
			tops.push(top);
		}
		tops
	}

	#[test]
	fn room_counts_skip_boxless_items_and_bound_their_runs() {
		// Rooms at 1, 4 and 5.
		let mut list = list(8);
		for k in [0, 2, 3, 6, 7] {
			list.set_boxless(&k, true);
		}
		assert_eq!(list.rooms(0..8), 3);
		assert_eq!(list.rooms(2..5), 1);
		assert_eq!(list.rooms(5..20), 1, "past the end counts nothing");
		assert_eq!(list.room_lengths(0), 0..=1);
		assert_eq!(list.room_lengths(1), 2..=4);
		assert_eq!(list.room_lengths(2), 5..=5);
		assert_eq!(list.room_lengths(3), 6..=8);
		assert_eq!(list.room_lengths(4), 8..=8, "past the last: the end alone");
	}

	#[test]
	fn positions_match_a_prefix_walk_through_any_edits() {
		let mut list = list(200);
		list.set_gap(3.0);
		let mut seed = 0x9e37_79b9_u32;
		let mut next = |n: u32| {
			seed ^= seed << 13;
			seed ^= seed >> 17;
			seed ^= seed << 5;
			seed % n
		};
		for step in 0..2000_u32 {
			let k = next(200);
			match next(5) {
				0 => {
					list.record_none(&k);
				},
				1 => {
					list.set_estimate(&k, next(90) as f32);
				},
				2 => {
					list.restamp(&k, u64::from(step), || 7.0);
				},
				_ => {
					list.record(&k, next(400) as f32 / 4.0, 0.0);
				},
			}
			if step % 400 == 0 {
				list.sync((0..200).rev().map(|k| (k, 0)), |_, _| 12.0);
			}
			let tops = naive(&list);
			for (i, &top) in tops.iter().enumerate() {
				assert!((list.top(i) - top).abs() < 1e-3, "step {step}: top({i})");
			}
			for y in [0.0, 1.0, 333.0, 1234.5, tops[200] - 1.0, tops[200] + 5.0] {
				let at = tops[1..].partition_point(|&end| end <= y).min(199);
				assert_eq!(list.at(y), Some(at), "step {step}: at({y})");
			}
		}
	}
}
