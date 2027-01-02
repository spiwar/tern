//! The hex view under a finger (a phone; [`HexView::set_touch`]): eight
//! bytes a row and their ASCII, at a thumb's row height,
//!
//! ```text
//! 000000  54 45 52 4e  42 4c 4f 42  TERNBLOB
//! › 0x10–0x47 · 7 rows of 00
//! 000048  00 00 00 00  68 65 6c 6c  ····hell
//! ```
//!
//! — runs of all-zero rows fold into one row a tap opens (a height
//! spring), and a tapped byte tints with
//! its ASCII cell and raises the inspector docked above the pill: the byte
//! read as hex, char, u8, i8, u16 and u32 (little-endian), with Copy.
//!
//! The rows are elements, not painted cells: a list of the items in view
//! (a row, a closed fold, a fold opening) built again only when they or
//! the selection change, its scroll an anchor (the top item's first row
//! and the pixels scrolled into it), so a paged source of any size
//! scrolls without a pixel total. Zero runs are found a page
//! ([`limits::HEX_PAGE`]) at a time once its bytes are in: a paged view
//! never reads more for its folds than it shows, and a run never crosses
//! a page.

use std::{fmt::Write as _, ops::Range};

use stencil_code::{Feel, limits};
use stencil_hash::{HashMap, HashSet};
use stencil_icons::Icon;
use stencil_kit::{
	motion::{Keyframe, SpringAnimation, timing},
	scroll::{Flick, Pan},
};
use stencil_ui::{
	Document, Event, EventKind, NodeId, Tag,
	anim::{AnimId, Fill},
	css::{Length, Property as P, TimingFunction, Transform},
	ui,
};

use super::{ByteClass, Bytes, HexHandle, HexView};
use crate::host::EditorAction;

/// Bytes per row under a finger.
pub const ROW: usize = 8;
/// A row's height (px; `.ed-hx-row` in the styles).
const ROW_H: f64 = 32.0;
/// A closed fold's height with its margins (px; `.ed-hx-fold`).
const FOLD_H: f64 = 40.0;
/// Space above the first row (px).
const PAD_TOP: f64 = 8.0;
/// Space under the last row (px), above the room the styles keep clear of
/// the pill (`.ed-hx-touch`'s foot padding).
const PAD_BOTTOM: f64 = 10.0;
/// Space between the picked byte's row and the inspector (px).
const CARD_GAP: f64 = 2.0;
/// Fewest all-zero rows that fold.
const FOLD_MIN: u64 = 2;
/// Rows in a page.
const PAGE_ROWS: u64 = (limits::HEX_PAGE / ROW) as u64;
/// Pages whose zero runs are remembered.
const RUNS_KEPT: usize = 4_096;

/// The runs of at least [`FOLD_MIN`] consecutive all-zero rows of
/// [`ROW`] bytes in `bytes`, whose first row is row `first` (a partial
/// last row never folds).
pub fn zero_runs(bytes: &[u8], first: u64) -> Vec<Range<u64>> {
	let mut runs = Vec::new();
	let mut from: Option<u64> = None;
	let mut row = first;
	for chunk in bytes.chunks(ROW) {
		let zero = chunk.len() == ROW && chunk.iter().all(|&b| b == 0);
		match (zero, from) {
			(true, None) => from = Some(row),
			(false, Some(start)) => {
				if row - start >= FOLD_MIN {
					runs.push(start..row);
				}
				from = None;
			},
			_ => {},
		}
		row += 1;
	}
	if let Some(start) = from
		&& row - start >= FOLD_MIN
	{
		runs.push(start..row);
	}
	runs
}

/// A fold's words for rows `rows`: `0x10–0x47 · 7 rows of 00`.
pub fn fold_label(rows: &Range<u64>) -> (String, String) {
	let n = rows.end - rows.start;
	let range = format!("0x{:X}–0x{:X}", rows.start * ROW as u64, rows.end * ROW as u64 - 1);
	(range, stencil_i18n::tr!("data_hex.fold_rows", count = n))
}

/// A byte read the ways the inspector shows (`bytes`: it and up to three
/// after it, fewer at the end).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
	/// `68`.
	pub hex:  String,
	/// `'h'`, an escape, or `—`.
	pub char: String,
	/// Unsigned.
	pub u8:   u8,
	/// Signed.
	pub i8:   i8,
	/// It and the next, little-endian (`None` past the end).
	pub u16:  Option<u16>,
	/// It and the next three, little-endian.
	pub u32:  Option<u32>,
}

impl Reading {
	/// Reads `bytes[0]` (and what follows); `None` when empty.
	pub fn of(bytes: &[u8]) -> Option<Self> {
		let &b = bytes.first()?;
		let char = match b {
			0 => String::from("'\\0'"),
			b'\t' => String::from("'\\t'"),
			b'\n' => String::from("'\\n'"),
			b'\r' => String::from("'\\r'"),
			0x20..0x7f => format!("'{}'", b as char),
			_ => String::from("—"),
		};
		Some(Self {
			hex: format!("{b:02x}"),
			char,
			u8: b,
			i8: b.cast_signed(),
			u16: bytes.get(..2).map(|s| u16::from_le_bytes([s[0], s[1]])),
			u32: bytes
				.get(..4)
				.map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
		})
	}

	/// The grid's values in its order: hex, char, u8, u16 le, i8, u32 le.
	fn values(&self) -> [String; 6] {
		let dash = || String::from("—");
		[
			self.hex.clone(),
			self.char.clone(),
			self.u8.to_string(),
			self.u16.map_or_else(dash, |v| v.to_string()),
			self.i8.to_string(),
			self.u32.map_or_else(dash, |v| v.to_string()),
		]
	}
}

/// The grid's labels, in [`Reading::values`]' order.
const LABEL_KEYS: [&str; 6] = [
	"data_hex.hex",
	"data_hex.char",
	"data_hex.u8",
	"data_hex.u16_le",
	"data_hex.i8",
	"data_hex.u32_le",
];

/// One item of the list.
#[derive(Clone, Debug, PartialEq)]
enum Item {
	/// A row of bytes (its index).
	Row(u64),
	/// A closed fold of these rows.
	Fold(Range<u64>),
	/// A fold opening: its rows, shown this tall (px).
	Opening(Range<u64>, f64),
}

impl Item {
	/// Its first row.
	const fn start(&self) -> u64 {
		match self {
			Self::Row(r) => *r,
			Self::Fold(rows) | Self::Opening(rows, _) => rows.start,
		}
	}

	/// The row after it.
	const fn end(&self) -> u64 {
		match self {
			Self::Row(r) => *r + 1,
			Self::Fold(rows) | Self::Opening(rows, _) => rows.end,
		}
	}

	/// Its height (px).
	const fn height(&self) -> f64 {
		match self {
			Self::Row(_) => ROW_H,
			Self::Fold(_) => FOLD_H,
			Self::Opening(_, h) => *h,
		}
	}
}

/// What a tap on an element of the list means.
#[derive(Clone, Debug)]
enum Hit {
	/// The byte at this offset (its hex or ASCII cell).
	Byte(usize),
	/// The fold of these rows.
	Fold(Range<u64>),
}

/// The inspector card's parts.
struct Card {
	/// The card.
	root:   NodeId,
	/// The styled address and surrounding text in its header.
	before: NodeId,
	at:     NodeId,
	after:  NodeId,
	/// The grid's values.
	values: [NodeId; 6],
	/// Its rise animation.
	anim:   Option<AnimId>,
}

/// A hex view's touch state (see the module docs).
pub(super) struct Touch {
	/// The layer over the painted rows.
	layer:    NodeId,
	/// The list of items.
	list:     NodeId,
	/// The inspector.
	card:     Card,
	/// The top item's first row.
	top:      u64,
	/// Pixels scrolled into the top item.
	into:     f64,
	/// A finger panning.
	pan:      Option<Pan>,
	/// It moved past the slop (its click is no tap).
	panned:   bool,
	/// A flick coasting.
	flick:    Option<Flick>,
	/// Each seen page's zero runs.
	runs:     HashMap<u64, Vec<Range<u64>>>,
	/// The folds opened (their first rows).
	open:     HashSet<u64>,
	/// The fold opening and when it began (ms).
	opening:  Option<(Range<u64>, f64)>,
	/// The inspected byte.
	picked:   Option<usize>,
	/// The items shown, and whether they must be built again.
	shown:    Vec<Item>,
	/// Built again on the next layout (bytes, selection or pick changed).
	dirty:    bool,
	/// Incremented when `dirty` forces row remounting in
	/// [`Document::reconcile_children`].
	list_gen: u64,
	/// Offset digits.
	digits:   usize,
	/// The document clock (ms) the opening fold is sampled at.
	now:      f64,
}

impl Touch {
	/// Mounts the layer into the view's root `root`.
	fn mount(ui: &mut Document, root: NodeId) -> Self {
		let (mut list, mut card, mut before, mut at, mut after, mut copy, mut grid) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let layer = ui!(retain ui, root =>
			<div class="ed-hx-touch">
				<div ref={&mut list} class="ed-hx-list"/>
				<div ref={&mut card} class="ed-hx-insp" role="group" aria-label={stencil_i18n::tr!("data_hex.inspector")} hidden>
					<div class="ed-hx-ih">
						<span ref={&mut before}/>
						<span ref={&mut at} class="ed-hx-mn"/>
						<span ref={&mut after}/>
						<button ref={&mut copy} class="ed-hx-copy tp-press">{stencil_i18n::tr!("data_hex.copy")}</button>
					</div>
					<div ref={&mut grid} class="ed-hx-grid"/>
				</div>
			</div>
		);
		let mut values = [grid; 6];
		for (key, value) in LABEL_KEYS.into_iter().zip(&mut values) {
			let k = ui.create(Tag::Span);
			ui.add_class(k, "ed-hx-k");
			ui.append_text(k, &stencil_i18n::tr!(key));
			ui.append(grid, k);
			*value = ui.create(Tag::Span);
			ui.add_class(*value, "ed-hx-v");
			ui.append(grid, *value);
		}
		ui.on_event(list, EventKind::PointerDown, move |ui, ev| down(ui, root, ev));
		ui.on_event(list, EventKind::PointerMove, move |ui, ev| moved(ui, root, ev));
		ui.on_event(list, EventKind::PointerUp, move |ui, ev| up(ui, root, ev));
		ui.on_event(list, EventKind::Click, move |ui, ev| tap(ui, root, ev));
		ui.on_event(card, EventKind::PointerDown, |_, ev| ev.stop());
		ui.on_event(copy, EventKind::Click, move |ui, ev| {
			ev.stop();
			HexHandle::from_root(root).with(ui, |ui, view| {
				view.copy_picked(ui);
			});
		});
		Self {
			layer,
			list,
			card: Card { root: card, before, at, after, values, anim: None },
			top: 0,
			into: 0.0,
			pan: None,
			panned: false,
			flick: None,
			runs: HashMap::default(),
			open: HashSet::default(),
			opening: None,
			picked: None,
			shown: Vec::new(),
			dirty: true,
			list_gen: 0,
			digits: 6,
			now: 0.0,
		}
	}

	/// Forgets the bytes' folds and scroll (new bytes).
	pub(super) fn reset(&mut self, len: usize) {
		self.top = 0;
		self.into = 0.0;
		self.flick = None;
		self.runs.clear();
		self.open.clear();
		self.opening = None;
		self.picked = None;
		self.dirty = true;
		let bits = (len as u64).saturating_sub(1).bit_width();
		self.digits = bits.div_ceil(4).max(6) as usize;
	}

	/// The lowest visible row bottom, above the inspector when open, else
	/// above the pill. Use the card's resting position, not its rise.
	fn foot(&self, ui: &Document) -> f64 {
		let bottom = if self.picked.is_some() {
			f64::from(ui.offset_in(self.card.root, self.layer).y) - CARD_GAP
		} else {
			f64::from(ui.content_size(self.layer).h) - PAD_BOTTOM
		};
		bottom.max(PAD_TOP + ROW_H)
	}

	/// Build again on the next layout.
	pub(super) const fn invalidate(&mut self) {
		self.dirty = true;
	}
}

/// The rows of `len` bytes.
const fn rows_of(len: usize) -> u64 {
	len.div_ceil(ROW) as u64
}

/// The bytes of row `row` into `out`; how many, `None` while a paged
/// row's page is on its way.
fn row_bytes(bytes: &Bytes, row: u64, out: &mut [u8; ROW]) -> Option<usize> {
	let start = row as usize * ROW;
	let held = page_bytes(bytes, row / PAGE_ROWS)?;
	let at = start - (row / PAGE_ROWS) as usize * limits::HEX_PAGE;
	let n = held.len().saturating_sub(at).min(ROW);
	out[..n].copy_from_slice(&held[at..at + n]);
	Some(n)
}

/// Page `page`'s bytes, when held.
fn page_bytes(bytes: &Bytes, page: u64) -> Option<&[u8]> {
	let start = page as usize * limits::HEX_PAGE;
	match bytes {
		Bytes::Whole(all) => {
			let end = (start + limits::HEX_PAGE).min(all.len());
			all.get(start..end)
		},
		Bytes::Paged(pager) => pager.pages.get(&page).map(|(b, _)| &b[..]),
	}
}

/// Byte `at`, when held.
fn byte(bytes: &Bytes, at: usize) -> Option<u8> {
	let page = (at / limits::HEX_PAGE) as u64;
	page_bytes(bytes, page)?
		.get(at - page as usize * limits::HEX_PAGE)
		.copied()
}

impl HexView {
	/// Whether a finger drives the view (a phone): rows of eight bytes,
	/// zero runs folded, a tapped byte inspected (see [`touch`](self)).
	/// The host calls it when the view mounts and whenever it changes.
	pub fn set_touch(&mut self, ui: &mut Document, on: bool) {
		if self.touch.is_some() == on {
			return;
		}
		ui.toggle_class(self.root, "touch", on);
		if on {
			let mut t = Touch::mount(ui, self.root);
			t.reset(self.len());
			self.touch = Some(t);
		} else if let Some(t) = self.touch.take() {
			ui.remove(t.layer);
		}
		self.layout(ui);
	}

	/// Whether a finger drives the view ([`Self::set_touch`]).
	pub const fn touch(&self) -> bool {
		self.touch.is_some()
	}

	/// Jumps to byte `offset` (the phone's Jump sheet; ⌃G's on a desktop):
	/// selects it and, under a finger, opens its fold and inspects it.
	pub fn goto_offset(&mut self, ui: &mut Document, offset: u64) {
		if self.touch.is_none() {
			self.goto(ui, offset);
			return;
		}
		let len = self.len();
		if len == 0 {
			return;
		}
		let at = usize::try_from(offset).unwrap_or(usize::MAX).min(len - 1);
		self.pick(ui, Some(at));
		self.touch_reveal(ui, at, true);
	}

	/// The byte the inspector shows.
	pub fn inspected(&self) -> Option<usize> {
		self.touch.as_ref()?.picked
	}

	/// The item holding row `row` (its page's runs found when its bytes
	/// are in).
	fn item_at(&mut self, row: u64) -> Item {
		let Some(t) = self.touch.as_mut() else {
			return Item::Row(row);
		};
		let page = row / PAGE_ROWS;
		if !t.runs.contains_key(&page)
			&& let Some(held) = page_bytes(&self.bytes, page)
		{
			if t.runs.len() >= RUNS_KEPT {
				t.runs.clear();
			}
			t.runs.insert(page, zero_runs(held, page * PAGE_ROWS));
		}
		let Some(runs) = t.runs.get(&page) else {
			return Item::Row(row);
		};
		let at = runs.partition_point(|r| r.end <= row);
		match runs.get(at) {
			Some(run) if run.start <= row => {
				if !t.open.contains(&run.start) {
					Item::Fold(run.clone())
				} else if let Some((opening, began)) = &t.opening
					&& opening == run
				{
					Item::Opening(run.clone(), opening_height(run, seconds(*began, t.now)))
				} else {
					Item::Row(row)
				}
			},
			_ => Item::Row(row),
		}
	}

	/// Scrolls the list `dy` px (positive toward the end); whether it
	/// moved.
	#[expect(
		clippy::while_float,
		reason = "each pass steps a row up and stops at row 0, so it terminates"
	)]
	fn touch_scroll(&mut self, ui: &Document, dy: f64) -> bool {
		let Some(t) = self.touch.as_ref() else {
			return false;
		};
		let before = (t.top, t.into);
		let foot = t.foot(ui);
		let rows = rows_of(self.len());
		let mut top = self.item_at(before.0);
		let mut into = before.1 + dy;
		loop {
			let h = top.height();
			if into < h {
				break;
			}
			if top.end() >= rows {
				into = h;
				break;
			}
			into -= h;
			top = self.item_at(top.end());
		}
		while into < 0.0 {
			if top.start() == 0 {
				into = 0.0;
				break;
			}
			top = self.item_at(top.start() - 1);
			into += top.height();
		}
		// At the end, fill the space down to the same edge as touch_reveal.
		let mut below = PAD_TOP - into;
		let mut item = top.clone();
		loop {
			below += item.height();
			if below >= foot || item.end() >= rows {
				break;
			}
			item = self.item_at(item.end());
		}
		let mut short = foot - below;
		while short > 0.0 && (into > 0.0 || top.start() > 0) {
			if into >= short {
				into -= short;
				break;
			}
			short -= into;
			if top.start() == 0 {
				into = 0.0;
				break;
			}
			top = self.item_at(top.start() - 1);
			into = top.height();
		}
		let Some(t) = self.touch.as_mut() else {
			return false;
		};
		t.top = top.start();
		t.into = into;
		(t.top, t.into) != before
	}

	/// Scrolls so byte `at` shows (`center`: mid-view), opening its fold.
	pub(super) fn touch_reveal(&mut self, ui: &mut Document, at: usize, center: bool) {
		let row = (at / ROW) as u64;
		if let Item::Fold(run) | Item::Opening(run, _) = self.item_at(row)
			&& let Some(t) = self.touch.as_mut()
		{
			t.open.insert(run.start);
			t.opening = None;
		}
		let Some(t) = self.touch.as_mut() else {
			return;
		};
		t.dirty = true;
		t.flick = None;
		let view = f64::from(self.size.h);
		// The row's y from the top of the list as it scrolls now.
		let mut y = PAD_TOP - t.into;
		let mut item = t.top;
		if t.picked.is_some() {
			// Lays out the inspector if this pick just showed it.
			ui.rect(t.card.root);
		}
		let foot = t.foot(ui);
		let rows = rows_of(self.len());
		let mut found = None;
		while y < view && item < rows {
			if item == row {
				found = Some(y);
				break;
			}
			let it = self.item_at(item);
			y += it.height();
			item = it.end();
		}
		let want = (foot - ROW_H).max(PAD_TOP);
		match found {
			Some(y) if !center && (PAD_TOP..=want).contains(&y) => {},
			Some(y) if !center && y < PAD_TOP => {
				self.touch_scroll(ui, y - PAD_TOP);
			},
			Some(y) if !center => {
				self.touch_scroll(ui, y - want);
			},
			_ => {
				if let Some(t) = self.touch.as_mut() {
					t.top = row;
					t.into = 0.0;
				}
				let mid = if center { (want - PAD_TOP) * 0.5 } else { 0.0 };
				self.touch_scroll(ui, -mid);
			},
		}
		self.touch_layout(ui);
	}

	/// Inspects byte `at` (none: closes the inspector), selecting it.
	fn pick(&mut self, ui: &mut Document, at: Option<usize>) {
		let reading = at.and_then(|at| {
			let mut four = [0u8; 4];
			let mut n = 0;
			while n < 4
				&& let Some(b) = byte(&self.bytes, at + n)
			{
				four[n] = b;
				n += 1;
			}
			Reading::of(&four[..n])
		});
		let Some(t) = self.touch.as_mut() else {
			return;
		};
		let was_open = t.picked.is_some();
		t.picked = at.filter(|_| reading.is_some());
		t.dirty = true;
		let card = t.card.root;
		if let (Some(at), Some(reading)) = (t.picked, reading) {
			self.sel = (at, at + 1);
			// Keep the address monospace, wherever the translation places it.
			const ADDRESS: &str = "\u{fffc}";
			let label = stencil_i18n::tr!("data_hex.selected_byte", address = ADDRESS);
			let (before, address, after) = if let Some((before, after)) = label.split_once(ADDRESS) {
				(before, format!("0x{at:X}"), after)
			} else {
				(label.as_str(), String::new(), "")
			};
			ui.set_text(t.card.before, before);
			ui.set_text(t.card.at, &address);
			ui.set_text(t.card.after, after);
			for (node, value) in t.card.values.iter().zip(reading.values()) {
				ui.set_text(*node, &value);
			}
			if !was_open {
				ui.set_attr(card, "hidden", false);
				ui.add_class(card, "on");
				if let Some(anim) = t.card.anim.take() {
					ui.anim_cancel(anim);
				}
				let spring = SpringAnimation::snappy();
				let seconds = spring.settling_duration();
				let count = (seconds * 120.0).ceil().clamp(1.0, 4096.0) as u32;
				let mut frames = Vec::with_capacity(count as usize + 1);
				for i in 0..count {
					let elapsed = seconds * f64::from(i) / f64::from(count);
					let x = spring.sample(elapsed).x;
					frames.push(
						Keyframe::new()
							.set(P::Transform, Transform::translate_y(24.0 * (1.0 - x)))
							.set(P::Opacity, x.clamp(0.0, 1.0)),
					);
				}
				frames.push(
					Keyframe::new()
						.set(P::Transform, Transform::translate_y(0.0_f32))
						.set(P::Opacity, 1.0_f32),
				);
				t.card.anim = Some(ui.animate(
					card,
					frames,
					timing(seconds * 1000.0, TimingFunction::Linear, Fill::None),
				));
			}
		} else {
			self.sel = (self.sel.1, self.sel.1);
			if let Some(anim) = t.card.anim.take() {
				ui.anim_cancel(anim);
			}
			ui.remove_class(card, "on");
			ui.set_attr(card, "hidden", true);
			// The last rows can fill the inspector's space again.
			self.touch_scroll(ui, 0.0);
		}
	}

	/// Copies the inspected byte's value (hex) with the house toast.
	fn copy_picked(&self, ui: &mut Document) {
		let Some(at) = self.inspected() else {
			return;
		};
		let Some(b) = byte(&self.bytes, at) else {
			return;
		};
		let hex = format!("{b:02x}");
		ui.copy(hex.clone());
		stencil_kit::toast(ui, &stencil_i18n::tr!("data_hex.copied"), &hex);
	}

	/// Closes the inspector; whether it was open (Esc's).
	pub(super) fn touch_dismiss(&mut self, ui: &mut Document) -> bool {
		if self.inspected().is_none() {
			return false;
		}
		self.pick(ui, None);
		self.touch_layout(ui);
		true
	}

	/// A frame under a finger: the flick coasts, the opening fold grows.
	pub(super) fn touch_tick(&mut self, ui: &mut Document, now: f64) {
		let Some(t) = self.touch.as_mut() else {
			return;
		};
		t.now = now;
		let mut moved = false;
		if let Some(mut flick) = t.flick.take() {
			let (travel, on) = flick.step(now);
			let scrolled = self.touch_scroll(ui, travel[1]);
			moved |= scrolled;
			if scrolled
				&& on
				&& let Some(t) = self.touch.as_mut()
			{
				t.flick = Some(flick);
				ui.wake_at(now);
			}
		}
		if let Some(t) = self.touch.as_mut()
			&& let Some((_, began)) = &t.opening
		{
			if seconds(*began, now) >= SpringAnimation::smooth().settling_duration() {
				t.opening = None;
			} else {
				ui.wake_at(now);
			}
			moved = true;
		}
		if moved {
			self.touch_layout(ui);
		}
	}

	/// Builds the items in view (again only when they or the selection
	/// changed) and places the list.
	pub(super) fn touch_layout(&mut self, ui: &mut Document) {
		let rows = rows_of(self.len());
		let view = f64::from(self.size.h);
		let Some(t) = self.touch.as_mut() else {
			return;
		};
		t.now = ui.now;
		let _span = tracing::trace_span!("hex_touch_layout").entered();
		let mut items = Vec::with_capacity(32);
		let mut y = PAD_TOP - t.into;
		let mut row = t.top;
		while row < rows && y < view + ROW_H {
			let item = self.item_at(row);
			y += item.height();
			row = item.end();
			items.push(item);
		}
		// A paged view reads the pages in view.
		if let (Bytes::Paged(pager), Some(first), Some(last)) =
			(&mut self.bytes, items.first(), items.last())
		{
			let a = first.start() / PAGE_ROWS;
			let b = (last.end() - 1) / PAGE_ROWS;
			pager.want(a..=b, &self.waker);
		}
		let Some(t) = self.touch.as_mut() else {
			return;
		};
		ui.style(t.list)
			.set(P::Top, Length::Px((PAD_TOP - t.into) as f32));
		if !t.dirty && t.shown == items {
			return;
		}
		if t.dirty {
			t.list_gen = t.list_gen.wrapping_add(1);
			t.dirty = false;
		}
		t.shown = items.clone();
		let list = t.list;
		let list_gen = t.list_gen;
		let digits = t.digits;
		let picked = t.picked;
		let sel = self.sel.0.min(self.sel.1)..self.sel.0.max(self.sel.1);
		let bytes = &self.bytes;
		let mut buf = String::with_capacity(16);
		let mut chunk = [0u8; ROW];
		ui.reconcile_children(
			list,
			items.into_iter().map(|item| {
				let key = match &item {
					Item::Row(r) => (0u8, *r, list_gen),
					Item::Fold(run) => (1u8, run.start, list_gen),
					Item::Opening(run, h) => (2u8, run.start, h.to_bits()),
				};
				(list, key, item)
			}),
			|ui, parent, _key, item| match item {
				Item::Row(r) => {
					let el = touch_row(ui, bytes, digits, picked, *r, &sel, &mut chunk, &mut buf);
					ui.append(parent, el);
					el
				},
				Item::Fold(run) => {
					let (range, words) = fold_label(run);
					let btn = ui.create(Tag::Button);
					ui.append(parent, btn);
					ui!(patch ui, btn =>
						<button class="ed-hx-fold tp-press" aria-expanded="false">
							<i:chev-r class="ed-hx-chev"/>
							<span class="ed-hx-mn">{range}</span>
							<span>{words}</span>
							<span class="ed-hx-mn">"00"</span>
						</button>
					);
					ui.set_state(btn, Hit::Fold(run.clone()));
					btn
				},
				Item::Opening(run, h) => {
					let wrap = ui.create(Tag::Div);
					ui.add_class(wrap, "ed-hx-opening");
					ui.style(wrap).set(P::Height, Length::Px(*h as f32));
					let shown = ((h / ROW_H).ceil() as u64).min(run.end - run.start);
					for r in run.start..run.start + shown {
						let el = touch_row(ui, bytes, digits, picked, r, &sel, &mut chunk, &mut buf);
						ui.append(wrap, el);
					}
					ui.append(parent, wrap);
					wrap
				},
			},
			|_, _, _, _| {},
		);
	}
}

/// Builds row `r`'s element: the offset, the bytes and their ASCII
/// (`sel`: the selection, tinted; the picked byte, filled), attaching each
/// cell's [`Hit`] on its DOM node.
fn touch_row(
	ui: &mut Document,
	bytes: &Bytes,
	digits: usize,
	picked_byte: Option<usize>,
	r: u64,
	sel: &Range<usize>,
	chunk: &mut [u8; ROW],
	buf: &mut String,
) -> NodeId {
	let el = ui.create(Tag::Div);
	ui.add_class(el, "ed-hx-row");
	let start = r as usize * ROW;
	buf.clear();
	let _ = write!(buf, "{:0w$x}", start, w = digits);
	let off = ui.create(Tag::Span);
	ui.add_class(off, "ed-hx-off");
	ui.append_text(off, buf);
	ui.append(el, off);
	let Some(n) = row_bytes(bytes, r, chunk) else {
		// On its way: the offset alone.
		return el;
	};
	let ascii = ui.create(Tag::Span);
	ui.add_class(ascii, "ed-hx-asc");
	for (i, &b) in chunk[..n].iter().enumerate() {
		let at = start + i;
		let picked = picked_byte == Some(at);
		let tinted = sel.contains(&at);
		let kind = ByteClass::of(b);
		let cell = ui.create(Tag::Span);
		let a = ui.create(Tag::Span);
		ui.add_class(cell, "ed-hx-b");
		ui.add_class(a, "ed-hx-a");
		let class = match kind {
			ByteClass::Null => Some("hx-null"),
			ByteClass::Control => Some("hx-control"),
			ByteClass::High => Some("hx-high"),
			ByteClass::Printable => None,
		};
		if let Some(class) = class {
			ui.add_class(cell, class);
			ui.add_class(a, class);
		}
		ui.toggle_class(cell, "half", i == ROW / 2);
		ui.toggle_class(cell, "sel", tinted && !picked);
		ui.toggle_class(cell, "on", picked);
		buf.clear();
		let _ = write!(buf, "{b:02x}");
		ui.append_text(cell, buf);
		ui.set_state(cell, Hit::Byte(at));
		ui.append(el, cell);
		ui.toggle_class(a, "sel", tinted || picked);
		buf.clear();
		buf.push(kind.decoded(b, '·'));
		ui.append_text(a, buf);
		ui.set_state(a, Hit::Byte(at));
		ui.append(ascii, a);
	}
	ui.append(el, ascii);
	el
}

/// Seconds from `began` to `now` (ms).
fn seconds(began: f64, now: f64) -> f64 {
	((now - began) / 1000.0).max(0.0)
}

/// A fold of `run` opening for `seconds`: its height (px), from a closed
/// fold's to its rows' (at most a screenful: the rest come in at once).
fn opening_height(run: &Range<u64>, seconds: f64) -> f64 {
	let full = ((run.end - run.start) as f64 * ROW_H).min(900.0);
	let x = SpringAnimation::smooth().sample(seconds).x.clamp(0.0, 1.0);
	(full - FOLD_H).mul_add(x, FOLD_H)
}

/// A finger touches the list: it stops a flick and may pan.
fn down(ui: &mut Document, root: NodeId, ev: &mut Event) {
	HexHandle::from_root(root).with(ui, |ui, view| {
		if !ui.direct(ev.pointer) {
			return;
		}
		ev.keep_focus();
		let time = ev.time;
		if let Some(t) = view.touch.as_mut() {
			t.flick = None;
			t.panned = false;
			t.pan = Some(Pan::new(ev.x, ev.y, time));
		}
	});
}

/// A finger past the slop pans the list.
fn moved(ui: &mut Document, root: NodeId, ev: &Event) {
	HexHandle::from_root(root).with(ui, |ui, view| {
		let Some(t) = view.touch.as_mut() else {
			return;
		};
		let Some(finger) = t.pan.as_mut() else {
			return;
		};
		if let Some(travel) = finger.to(ui, ev.x, ev.y, ev.time) {
			t.panned = true;
			if view.touch_scroll(ui, travel[1]) {
				view.touch_layout(ui);
			}
		}
	});
}

/// A finger lifts: a flick coasts on.
fn up(ui: &mut Document, root: NodeId, ev: &Event) {
	HexHandle::from_root(root).with(ui, |ui, view| {
		let Some(t) = view.touch.as_mut() else {
			return;
		};
		if let Some(finger) = t.pan.take()
			&& let Some(flick) = finger.lift(ui, ev.time)
		{
			t.flick = Some(flick);
			let now = ui.now;
			ui.wake_at(now);
		}
	});
}

/// A tap: a byte is inspected (again: closed), a fold opens.
fn tap(ui: &mut Document, root: NodeId, ev: &mut Event) {
	let feel = HexHandle::from_root(root)
		.with(ui, |ui, view| {
			let Some(t) = view.touch.as_mut() else {
				return false;
			};
			if std::mem::take(&mut t.panned) {
				return false;
			}
			let hit = ui
				.inclusive_ancestors(ev.target)
				.take(4)
				.find_map(|n| ui.state::<Hit>(n).cloned());
			let Some(hit) = hit else {
				return false;
			};
			ev.stop();
			match hit {
				Hit::Byte(at) if t.picked == Some(at) => {
					view.pick(ui, None);
					view.touch_layout(ui);
					false
				},
				Hit::Byte(at) => {
					view.pick(ui, Some(at));
					view.touch_reveal(ui, at, false);
					true
				},
				Hit::Fold(run) => {
					t.open.insert(run.start);
					let now = ui.now;
					t.now = now;
					t.opening = Some((run, now));
					ui.wake_at(now);
					t.dirty = true;
					view.touch_layout(ui);
					false
				},
			}
		})
		.unwrap_or(false);
	if feel {
		ui.emit(root, EditorAction::Feel(Feel::Selection));
	}
}

/// Wheel travel over the list (`dy` px).
pub(super) fn wheel(view: &mut HexView, ui: &mut Document, dy: f64) {
	if let Some(t) = view.touch.as_mut() {
		t.flick = None;
	}
	if view.touch_scroll(ui, dy) {
		view.touch_layout(ui);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn zero_runs_fold_whole_rows_of_two_or_more() {
		// The fixture's head: a row with zeros in it, seven zero rows, a row
		// starting with zeros.
		let mut bytes = b"TERNBLOB\x00\x01\x02\x03\x00\x00\x00\x00".to_vec();
		bytes.extend([0; 56]);
		bytes.extend(b"\x00\x00\x00\x00hell");
		assert_eq!(zero_runs(&bytes, 0), vec![2..9]);
		// Offset rows, a lone zero row stays, a run at the end, a partial
		// zero tail never folds.
		let mut b = vec![1; 8];
		b.extend([0; 8]);
		b.extend([1; 8]);
		b.extend([0; 24]);
		b.extend([0; 4]);
		assert_eq!(zero_runs(&b, 100), vec![103..106]);
		assert!(zero_runs(&[], 0).is_empty());
		assert_eq!(zero_runs(&[0; 16], 0), vec![0..2]);
	}

	#[test]
	fn fold_labels_name_the_byte_range_and_rows() {
		assert_eq!(fold_label(&(2..9)), (String::from("0x10–0x47"), String::from(" · 7 rows of ")));
	}

	#[test]
	fn readings_match_the_mockup_and_stop_at_the_end() {
		let r = Reading::of(b"hell").unwrap();
		assert_eq!(r.values(), ["68", "'h'", "104", "25960", "104", "1819043176"].map(String::from));
		let r = Reading::of(&[0xff, 0x00]).unwrap();
		assert_eq!((r.u8, r.i8, r.u16, r.u32), (255, -1, Some(0xff), None));
		assert_eq!(r.char, "—");
		assert_eq!(Reading::of(&[0]).unwrap().char, "'\\0'");
		assert!(Reading::of(&[]).is_none());
	}
}
