//! Table layout: the automatic column algorithm over
//! `table > (thead|tbody)? > tr > (th|td)`, cells spanning `colspan` columns
//! (`rowspan` is ignored: every cell takes one row), with `border-collapse`
//! (no spacing between cells) and the separated model (2px `border-spacing`,
//! Chrome's default).
//!
//! Column widths follow css-tables-3 as Blink implements it, percentages
//! aside (a percentage `width` leaves a cell auto): a cell contributes its
//! content's min- and max-content widths, a fixed `width` making its column
//! constrained at that width; the table's width goes first to constrained
//! columns, then to auto ones. Chrome's measurements of these rules are the
//! fixture `tests/fixtures/chrome/table-intrinsic.html`.

use stencil_layout::{
	AbsoluteAxis, AvailableSpace, Baselines, Bfc, Layout, LayoutInput, LayoutOutput, LayoutTree,
	Line, Point, Rect, RequestedAxis, RunMode, Size, SizingMode,
};

use super::{
	computed,
	convert::{BORDER, PADDING, edges},
	tree::{Kind, Ref, Tree, decode, request, tid},
};
use crate::{
	Atom, AttrValue, NodeId, Tag,
	css::{Keyword as K, Length, Property as P, Value},
	gfx, style, text,
};

/// Chrome's default `border-spacing` for separated borders.
const SEPARATED_SPACING: f32 = 2.0;

/// Rows of a table grouped by their row group (`None` = row directly in the
/// table).
fn rows(tree: &Tree<'_>, table: NodeId) -> Vec<(Option<NodeId>, NodeId)> {
	let mut out = Vec::new();
	for &c in &tree.doc.nodes[table].layout.data.children {
		let Ref::Node(c) = decode(c) else { continue };
		match tree.doc.nodes[c].layout.data.kind {
			Kind::Group => {
				for &r in &tree.doc.nodes[c].layout.data.children {
					if let Ref::Node(r) = decode(r)
						&& tree.doc.nodes[r].layout.data.kind == Kind::Row
					{
						out.push((Some(c), r));
					}
				}
			},
			Kind::Row => out.push((None, c)),
			_ => {},
		}
	}
	out
}

/// Cells of a row.
fn cells(tree: &Tree<'_>, row: NodeId) -> impl Iterator<Item = NodeId> {
	tree.doc.nodes[row]
		.layout
		.data
		.children
		.iter()
		.filter_map(|&c| match decode(c) {
			Ref::Node(c) => Some(c),
			Ref::Anon(_) => None,
		})
}

/// The most columns a cell spans (HTML's `colspan` limit).
const MAX_COLSPAN: u32 = 1000;

/// A cell placed on the table's grid of slots.
struct Slot {
	/// The cell.
	cell: NodeId,
	/// Index of its row in the table's rows.
	row:  usize,
	/// Index of its first column.
	col:  usize,
	/// Columns it spans (`colspan`), at least 1.
	cols: usize,
}

/// The table's cells on its grid, in row order, and the column count: each
/// cell takes the `colspan` columns after the previous cell of its row.
fn grid(tree: &Tree<'_>, rows: &[(Option<NodeId>, NodeId)]) -> (Vec<Slot>, usize) {
	// Unset on every cell when the document has never named it.
	let colspan = Atom::lookup("colspan");
	let mut slots = Vec::new();
	let mut columns = 0;
	for (index, &(_, row)) in rows.iter().enumerate() {
		let mut col = 0;
		for cell in cells(tree, row) {
			let cols = span(tree, cell, colspan)
				.filter(|&n| n > 0)
				.map_or(1, |n| n.min(MAX_COLSPAN)) as usize;
			slots.push(Slot { cell, row: index, col, cols });
			col += cols;
		}
		columns = columns.max(col);
	}
	(slots, columns)
}

/// Span attribute `name` of `cell` by HTML's rules for parsing non-negative
/// integers (leading whitespace, an optional `+` and digits, trailing text
/// ignored; a number counts its whole part); `None` when absent or not one,
/// or when `cell` is not a `td` or `th` (only they span).
fn span(tree: &Tree<'_>, cell: NodeId, name: Option<Atom>) -> Option<u32> {
	let node = &tree.doc.nodes[cell];
	if !matches!(node.tag(), Some(Tag::Td | Tag::Th)) {
		return None;
	}
	match node.attr(name?)? {
		// `as` saturates: a huge number reads as `u32::MAX`, clamped later.
		AttrValue::Num(n) if *n >= 0.0 => Some(*n as u32),
		AttrValue::Num(_) | AttrValue::Bool(_) => None,
		AttrValue::Str(s) => {
			let s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
			let s = s.strip_prefix('+').unwrap_or(s);
			let digits = s.bytes().take_while(u8::is_ascii_digit).count();
			(digits > 0).then(|| {
				s.bytes()
					.take(digits)
					.fold(0u32, |n, d| n.saturating_mul(10).saturating_add(u32::from(d - b'0')))
			})
		},
	}
}

/// A column's width constraints: its cells' border boxes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Column {
	/// Min-content width: narrower, a cell overflows.
	min:         f32,
	/// Max-content width, or its cells' fixed `width`.
	max:         f32,
	/// Whether a cell of it has a fixed `width`, which it keeps before auto
	/// columns grow and gives way beyond only once every auto column is at
	/// its max-content width.
	constrained: bool,
}

/// Cell `cell`'s contribution to its columns, from its content (its own
/// `width` aside) and its sizing properties (css-tables-3 §4.1): min-content
/// raised by a fixed `min-width`; max-content capped by a fixed `max-width`,
/// or its fixed `width` (then `constrained`); both at least the min.
fn cell_column(tree: &mut Tree<'_>, cell: NodeId) -> Column {
	let mut content = |space| {
		tree.measure_child_size(
			tid(cell),
			Size::NONE,
			Size::NONE,
			Size { width: space, height: AvailableSpace::MaxContent },
			SizingMode::ContentSize,
			AbsoluteAxis::Horizontal,
			Line::FALSE,
		)
	};
	let min_content = content(AvailableSpace::MinContent);
	let max_content = content(AvailableSpace::MaxContent).max(min_content);
	let cs = computed(tree.doc, cell);
	let inset = edges(&cs, BORDER, 0.0).horizontal() + edges(&cs, PADDING, 0.0).horizontal();
	let border_box = cs.is(P::BoxSizing, K::BorderBox);
	// A percentage resolves against the table, unknown while it is sized.
	let fixed = |p| {
		if matches!(cs.get(p), Value::Length(Length::Percent(_) | Length::Calc(_))) {
			return None;
		}
		cs.px_opt(p, 0.0)
			.map(|w| if border_box { w.max(inset) } else { w + inset })
	};
	let min = min_content.max(fixed(P::MinWidth).unwrap_or(0.0));
	match fixed(P::Width) {
		Some(width) => Column { min, max: width.max(min), constrained: true },
		None => Column {
			min,
			max: max_content
				.min(fixed(P::MaxWidth).unwrap_or(f32::INFINITY))
				.max(min),
			constrained: false,
		},
	}
}

/// Weights sharing width beyond every column's max-content width: the auto
/// columns' max-content widths, else the constrained ones', else equal.
fn excess_weights(columns: &[Column]) -> Vec<f32> {
	let by = |constrained: bool| -> Vec<f32> {
		columns
			.iter()
			.map(|c| {
				if c.constrained == constrained {
					c.max
				} else {
					0.0
				}
			})
			.collect()
	};
	let auto = by(false);
	if auto.iter().sum::<f32>() > 0.0 {
		return auto;
	}
	let fixed = by(true);
	if fixed.iter().sum::<f32>() > 0.0 {
		return fixed;
	}
	vec![1.0; columns.len()]
}

/// Grows `columns`' max-content widths by `excess` along [`excess_weights`]
/// (a spanning cell wanting more than the columns it spans).
fn grow_max(columns: &mut [Column], excess: f32) {
	let weights = excess_weights(columns);
	let total: f32 = weights.iter().sum();
	for (c, w) in columns.iter_mut().zip(weights) {
		c.max += excess * w / total;
	}
}

/// Which columns give up width when the table is narrower than their
/// max-content widths (`-stencil-table-shrink`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shrink {
	/// Every column by the same fraction of its max-content minus
	/// min-content width, as Blink does: a short column with a break
	/// opportunity (`06-14`, `Last edit`) wraps once any column has to.
	Auto,
	/// The widest columns first: a column no wider than the wide ones'
	/// common cap ([`widest_cap`], as terminal table renderers like Rich
	/// share width) keeps its max-content width, and the wide ones share the
	/// rest as `Auto` does, each keeping [`WIDEST_KEEP`] of the cap.
	Widest,
}

/// Distributes `width` over `columns` (css-tables-3 §3.9.4, as Blink does,
/// percentages aside): no less than their min-content widths; above them the
/// constrained columns grow to their fixed widths first, then the auto ones
/// toward their max-content widths, each by the same fraction of what it has
/// left (or as `shrink` says when every column is auto); past every
/// max-content width the rest goes along [`excess_weights`].
fn distribute(columns: &[Column], width: f32, shrink: Shrink) -> Vec<f32> {
	let min_guess: f32 = columns.iter().map(|c| c.min).sum();
	let specified_guess: f32 = columns
		.iter()
		.map(|c| if c.constrained { c.max } else { c.min })
		.sum();
	let max_guess: f32 = columns.iter().map(|c| c.max).sum();
	let grow = |c: &Column, t: f32| c.min + (c.max - c.min) * t;
	if columns.is_empty() || width <= min_guess {
		return columns.iter().map(|c| c.min).collect();
	}
	if width <= max_guess && shrink == Shrink::Widest && !columns.iter().any(|c| c.constrained) {
		let (min, max): (Vec<f32>, Vec<f32>) = columns.iter().map(|c| (c.min, c.max)).unzip();
		return share_widest(&min, &max, width);
	}
	if width <= specified_guess {
		let t = (width - min_guess) / (specified_guess - min_guess);
		return columns
			.iter()
			.map(|c| if c.constrained { grow(c, t) } else { c.min })
			.collect();
	}
	if width <= max_guess {
		let t = (width - specified_guess) / (max_guess - specified_guess);
		return columns
			.iter()
			.map(|c| if c.constrained { c.max } else { grow(c, t) })
			.collect();
	}
	let weights = excess_weights(columns);
	let total: f32 = weights.iter().sum();
	columns
		.iter()
		.zip(weights)
		.map(|(c, w)| c.max + (width - max_guess) * w / total)
		.collect()
}

/// The share of the wide columns' common cap ([`widest_cap`]) each wide
/// column keeps under [`Shrink::Widest`], so a column wanting a little more
/// than the cap is not squeezed for one wanting much more.
const WIDEST_KEEP: f32 = 0.75;

/// The one width capping every column (each kept within its own
/// `min`/`max`) so the columns sum to `width`: narrower columns keep their
/// max-content width. Needs `sum(min) < width <= sum(max)` and
/// `min[i] <= max[i]`.
fn widest_cap(min: &[f32], max: &[f32], width: f32) -> f32 {
	let total = |cap: f32| {
		min.iter()
			.zip(max)
			.map(|(&lo, &hi)| cap.clamp(lo, hi))
			.sum()
	};
	solve(min.iter().chain(max).copied().collect(), total, width)
}

/// [`Shrink::Widest`]'s widths summing to `width`: a column no wider than
/// [`widest_cap`] keeps its max-content width; a wider one keeps
/// [`WIDEST_KEEP`] of the cap (or its min-content width) and above that takes
/// Blink's interpolation between its min- and max-content widths, so the wide
/// columns share the rest by the width they want. Needs `sum(min) < width <=
/// sum(max)` and `min[i] <= max[i]`.
fn share_widest(min: &[f32], max: &[f32], width: f32) -> Vec<f32> {
	let cap = widest_cap(min, max, width);
	let floor: Vec<f32> = min
		.iter()
		.zip(max)
		.map(|(&lo, &hi)| {
			if hi <= cap {
				hi
			} else {
				(cap * WIDEST_KEEP).max(lo)
			}
		})
		.collect();
	if floor.iter().sum::<f32>() >= width {
		return floor;
	}
	let at = |t: f32| {
		min.iter()
			.zip(max)
			.zip(&floor)
			.map(move |((&lo, &hi), &f)| (lo + (hi - lo) * t).max(f))
	};
	// A column leaves its floor where its interpolation passes it.
	let bounds = min
		.iter()
		.zip(max)
		.zip(&floor)
		.filter(|((lo, hi), _)| hi > lo);
	let bounds = bounds
		.map(|((&lo, &hi), &f)| (f - lo) / (hi - lo))
		.chain([0.0, 1.0]);
	let t = solve(bounds.collect(), |t| at(t).sum(), width);
	at(t).collect()
}

/// The `x` at which `total`, increasing and linear between consecutive
/// `bounds`, reaches `width`. Needs `total(min bound) < width <= total(max
/// bound)`.
fn solve(mut bounds: Vec<f32>, total: impl Fn(f32) -> f32, width: f32) -> f32 {
	bounds.sort_by(f32::total_cmp);
	let (mut lo, mut at_lo) = (bounds[0], total(bounds[0]));
	for &hi in &bounds[1..] {
		let at_hi = total(hi);
		if at_hi >= width {
			return lo + (hi - lo) * (width - at_lo) / (at_hi - at_lo);
		}
		(lo, at_lo) = (hi, at_hi);
	}
	lo
}

/// The share of what a column wants beyond its min-content width (Blink's
/// interpolation weight) that every column keeps before long words give way
/// under `-stencil-table-break`.
const WHOLE_WORD_ROOM: f32 = 0.25;

/// `-stencil-table-break: longest`: lowers the min-content width of every
/// column whose cells all break inside words toward `longest` (no lower than
/// that), as far as `room` needs to give each column [`WHOLE_WORD_ROOM`] of
/// what it wants beyond its minimum. With room to spare a long word (an
/// identifier, a path) stays whole; short of room it breaks rather than
/// widen its column while the prose beside it is squeezed to one word a
/// line, or the table overflows.
fn yield_long_words(
	tree: &Tree<'_>,
	slots: &[Slot],
	min: &mut [f32],
	max: &[f32],
	longest: f32,
	room: f32,
) {
	let mut floor: Vec<f32> = min.iter().map(|m| m.min(longest)).collect();
	for slot in slots.iter().filter(|slot| !breaks_words(tree, slot.cell)) {
		let cols = slot.col..slot.col + slot.cols;
		floor[cols.clone()].copy_from_slice(&min[cols]);
	}
	let give: f32 = min.iter().zip(&floor).map(|(m, f)| m - f).sum();
	if give <= 0.0 {
		return;
	}
	// Blink gives each column `t = (room - Σmin) / (Σmax - Σmin)` of its
	// max - min beyond its min: the min-content sum that makes `t` the
	// share kept, and how much of `give` reaches it.
	let sum_min: f32 = min.iter().sum();
	let sum_max: f32 = max.iter().sum();
	let wanted = (room - WHOLE_WORD_ROOM * sum_max) / (1.0 - WHOLE_WORD_ROOM);
	let part = ((sum_min - wanted) / give).clamp(0.0, 1.0);
	for (m, f) in min.iter_mut().zip(&floor) {
		*m -= (*m - f) * part;
	}
}

/// Whether cell `cell`'s lines break inside words (`overflow-wrap:
/// break-word | anywhere` on wrapping text).
fn breaks_words(tree: &Tree<'_>, cell: NodeId) -> bool {
	let cs = &tree.doc.nodes[cell].style.computed;
	style::overflow_wrap(cs).breaks_words()
		&& matches!(style::white_space(cs), text::WhiteSpace::Normal | text::WhiteSpace::PreWrap)
}

/// The width at which every cell of a column wraps to two lines at most, given
/// its longest word `min` and longest line `max` (padding in both): a first
/// line left short by more than a word would have taken that word.
const fn two_lines(min: f32, max: f32) -> f32 {
	min.midpoint(max)
}

/// Widens the columns wanting more than `measure` toward it, each by the same
/// fraction of what it lacks, by `spare` in all at most.
fn give_prose(min: &mut [f32], max: &[f32], measure: f32, spare: f32) {
	let lacks = |lo: f32, hi: f32| {
		if hi > measure {
			(measure - lo).max(0.0)
		} else {
			0.0
		}
	};
	let short: f32 = min.iter().zip(max).map(|(&lo, &hi)| lacks(lo, hi)).sum();
	if short <= 0.0 {
		return;
	}
	let part = (spare / short).min(1.0);
	for (lo, &hi) in min.iter_mut().zip(max) {
		*lo += lacks(*lo, hi) * part;
	}
}

/// Whether cell `cell` stays in view as its table scrolls sideways (`position:
/// sticky` with a `left` or `right`), covering the columns under it.
fn pins_column(tree: &Tree<'_>, cell: NodeId) -> bool {
	let cs = &tree.doc.nodes[cell].style.computed;
	cs.is(P::Position, K::Sticky) && !(cs.is(P::Left, K::Auto) && cs.is(P::Right, K::Auto))
}

/// Lays out table `table` (out of line: see `Tree::leaf`).
#[inline(never)]
pub(super) fn compute(tree: &mut Tree<'_>, table: NodeId, inputs: LayoutInput) -> LayoutOutput {
	let cs = computed(tree.doc, table);
	let basis = inputs.parent_size.width.unwrap_or(0.0);
	let b = edges(&cs, BORDER, basis);
	let p = edges(&cs, PADDING, basis);
	let spacing = if cs.is(P::BorderCollapse, K::Collapse) {
		0.0
	} else {
		SEPARATED_SPACING
	};
	let inset_w = b.horizontal() + p.horizontal();
	let inset_h = b.vertical() + p.vertical();
	let rows = rows(tree, table);
	let (slots, columns) = grid(tree, &rows);

	// Column constraints: single-column cells first, then each spanning cell
	// (fewest columns first) widens the columns it spans by what it needs
	// beyond them and the spacing between them: its min-content width as the
	// table's width goes to columns, its max-content width along
	// `excess_weights`.
	let mut cols = vec![Column::default(); columns];
	let mut spanning = Vec::new();
	for slot in &slots {
		let cell = cell_column(tree, slot.cell);
		if slot.cols == 1 {
			let c = &mut cols[slot.col];
			c.min = c.min.max(cell.min);
			c.max = c.max.max(cell.max);
			c.constrained |= cell.constrained;
		} else {
			spanning.push((slot, cell));
		}
	}
	spanning.sort_by_key(|(slot, _)| slot.cols);
	for (slot, cell) in spanning {
		let span = &mut cols[slot.col..slot.col + slot.cols];
		let inner = spacing * (slot.cols - 1) as f32;
		if cell.min - inner > span.iter().map(|c| c.min).sum::<f32>() {
			let widths = distribute(span, cell.min - inner, Shrink::Auto);
			for (c, w) in span.iter_mut().zip(widths) {
				c.min = w;
				c.max = c.max.max(w);
			}
		}
		let excess = cell.max - inner - span.iter().map(|c| c.max).sum::<f32>();
		if excess > 0.0 {
			grow_max(span, excess);
		}
	}
	let mut min: Vec<f32> = cols.iter().map(|c| c.min).collect();
	let max: Vec<f32> = cols.iter().map(|c| c.max).collect();
	let spacing_total = if columns > 0 {
		spacing * (columns + 1) as f32
	} else {
		0.0
	};
	let styled = cs.px_opt(P::Width, basis).filter(|_| {
		inputs.parent_size.width.is_some()
			|| !matches!(cs.get(P::Width), crate::css::Value::Length(crate::css::Length::Percent(_)))
	});
	let styled = styled.map(|w| {
		if cs.is(P::BoxSizing, K::BorderBox) {
			w
		} else {
			w + inset_w
		}
	});
	let outer = inputs.known_dimensions.width.or(styled);
	// The width the columns share before their min/max-content widths
	// clamp it.
	let room = outer.unwrap_or(match inputs.available_space.width {
		AvailableSpace::Definite(w) => w,
		AvailableSpace::MinContent => 0.0,
		AvailableSpace::MaxContent => f32::INFINITY,
	}) - inset_w
		- spacing_total;
	if let Some(longest) = cs.px_opt(P::StencilTableBreak, basis) {
		yield_long_words(tree, &slots, &mut min, &max, longest, room);
	}
	// `-stencil-table-floor`: a column wanting more than the floor keeps at
	// least that much, so short of room the table overflows (its scroller
	// scrolls) rather than squeezing prose to a few words a line. One whose
	// lines fit on two in less gives up the rest, unless it is short (half
	// the floor) and stays whole.
	let floor = cs.px_opt(P::StencilTableFloor, basis).unwrap_or(0.0);
	for (lo, &hi) in min.iter_mut().zip(&max) {
		*lo = lo.max(hi.min(floor).min(two_lines(*lo, hi).max(floor / 2.0)));
	}
	// `-stencil-table-measure`: a table that overflows its container gives its
	// columns up to this much; one that fits gives it to its prose before other
	// columns unwrap. Measured against the container, not `room`: the pass that
	// places the table gets its overflowing width as `known_dimensions`.
	if let Some(measure) = cs.px_opt(P::StencilTableMeasure, basis)
		&& let Some(container) = inputs.parent_size.width
	{
		let sum: f32 = min.iter().sum();
		let container = container - inset_w - spacing_total;
		if sum > container {
			let mut wanted = vec![measure; columns];
			for slot in slots.iter().filter(|slot| pins_column(tree, slot.cell)) {
				wanted[slot.col..slot.col + slot.cols].fill(floor);
			}
			for ((lo, &hi), wanted) in min.iter_mut().zip(&max).zip(wanted) {
				*lo = lo.max(hi.min(wanted));
			}
		} else {
			give_prose(&mut min, &max, measure, (container.min(room) - sum).max(0.0));
		}
	}
	for (c, &lo) in cols.iter_mut().zip(&min) {
		c.min = lo;
	}
	let sum_min: f32 = min.iter().sum();
	let sum_max: f32 = max.iter().sum();
	let content_w = if outer.is_some() {
		room.max(sum_min)
	} else {
		sum_max.min(room).max(sum_min)
	};
	let shrink = if cs.is(P::StencilTableShrink, K::Widest) {
		Shrink::Widest
	} else {
		Shrink::Auto
	};
	let widths = distribute(&cols, content_w, shrink);
	let table_w = outer
		.unwrap_or(0.0)
		.max(content_w + inset_w + spacing_total);
	if inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
		return LayoutOutput::from_outer_size(Size { width: table_w, height: 0.0 });
	}

	let perform = inputs.run_mode == RunMode::PerformLayout;
	let row_w = content_w + spacing * columns.saturating_sub(1) as f32;
	// Column offsets within a row, and a cell's width: its columns and the
	// spacing between them.
	let mut col_x = Vec::with_capacity(columns);
	let mut at = 0.0;
	for w in &widths {
		col_x.push(at);
		at += w + spacing;
	}
	let span_w = |slot: &Slot| {
		widths[slot.col..slot.col + slot.cols].iter().sum::<f32>() + spacing * (slot.cols - 1) as f32
	};

	// Row heights: a row's own `height` and its cells'.
	let mut heights: Vec<f32> = rows
		.iter()
		.map(|&(_, row)| {
			computed(tree.doc, row)
				.px_opt(P::Height, 0.0)
				.unwrap_or(0.0)
		})
		.collect();
	for slot in &slots {
		let w = span_w(slot);
		let h = tree
			.size_of(slot.cell, Some(w), AvailableSpace::Definite(w), Size {
				width:  Some(row_w),
				height: None,
			})
			.size
			.height;
		heights[slot.row] = heights[slot.row].max(h);
	}

	let x0 = b.left + p.left + spacing;
	let mut y = b.top + p.top + spacing;
	let mut group: Option<(NodeId, f32)> = None;
	let mut first_baseline = None;
	let mut slots = slots.iter().peekable();
	for (index, &(row_group, row)) in rows.iter().enumerate() {
		if group.map(|(g, _)| Some(g)) != Some(row_group) {
			if let Some((g, top)) = group.take() {
				set_box(tree, g, gfx::Vec2::new(x0, top), gfx::Size::new(row_w, y - spacing - top));
			}
			group = row_group.map(|g| (g, y));
		}
		let height = heights[index];
		while perform && let Some(slot) = slots.next_if(|slot| slot.row == index) {
			let cell = slot.cell;
			let w = span_w(slot);
			let out = tree.layout_child(
				tid(cell),
				request(
					RunMode::PerformLayout,
					Size { width: Some(w), height: Some(height) },
					Size { width: Some(row_w), height: None },
					Size {
						width:  AvailableSpace::Definite(w),
						height: AvailableSpace::Definite(height),
					},
				),
				Bfc::Own,
			);
			if first_baseline.is_none() {
				first_baseline = out.baselines.first.map(|b| b + y);
			}
			let cell_cs = computed(tree.doc, cell);
			let cb = edges(&cell_cs, BORDER, row_w);
			let cp = edges(&cell_cs, PADDING, row_w);
			tree.doc.nodes[cell].layout.data.unrounded = Layout {
				location:            Point { x: col_x[slot.col], y: 0.0 },
				size:                Size { width: w, height },
				scrollable_overflow: out.scrollable_overflow,
				border:              Rect {
					top:    cb.top,
					right:  cb.right,
					bottom: cb.bottom,
					left:   cb.left,
				},
				padding:             Rect {
					top:    cp.top,
					right:  cp.right,
					bottom: cp.bottom,
					left:   cp.left,
				},
				margin:              Rect::ZERO,
			};
			tree.wrote(tid(cell));
		}
		if perform {
			let top = group.map_or_default(|(_, t)| t);
			let origin = if row_group.is_some() {
				gfx::Vec2::new(0.0, y - top)
			} else {
				gfx::Vec2::new(x0, y)
			};
			set_box(tree, row, origin, gfx::Size::new(row_w, height));
		}
		y += height + spacing;
	}
	if let Some((g, top)) = group {
		set_box(tree, g, gfx::Vec2::new(x0, top), gfx::Size::new(row_w, y - spacing - top));
	}
	let mut height = y + b.bottom + p.bottom;
	if let Some(h) = cs.px_opt(P::Height, inputs.parent_size.height.unwrap_or(0.0)) {
		height = height.max(if cs.is(P::BoxSizing, K::BorderBox) {
			h
		} else {
			h + inset_h
		});
	}
	let height = inputs.known_dimensions.height.unwrap_or(height);
	LayoutOutput {
		baselines: Baselines::from_first(first_baseline),
		..LayoutOutput::from_sizes(Size { width: table_w, height }, Rect {
			left:   0.0,
			right:  table_w - b.horizontal(),
			top:    0.0,
			bottom: height - b.vertical(),
		})
	}
}

/// Sets a row or row group's unrounded box (no borders or padding of its own).
fn set_box(tree: &mut Tree<'_>, node: NodeId, origin: gfx::Vec2, size: gfx::Size) {
	tree.doc.nodes[node].layout.data.unrounded = Layout {
		location: Point { x: origin.x, y: origin.y },
		size: Size { width: size.w, height: size.h },
		..Layout::ZERO
	};
	tree.wrote(tid(node));
}

#[cfg(test)]
mod tests {
	use super::{Column, Shrink, distribute};

	fn auto(min: f32, max: f32) -> Column {
		Column { min, max, constrained: false }
	}

	#[test]
	fn widest_keeps_a_column_under_the_cap_whole_and_shares_the_rest_by_content() {
		// A head like "All 20" (min 20, max 110) beside two prose columns: the
		// cap is 125, so it keeps its line, and the prose wanting 600 gets more
		// than the one wanting 300.
		let columns = [auto(20.0, 110.0), auto(40.0, 600.0), auto(40.0, 300.0)];
		let widths = distribute(&columns, 360.0, Shrink::Widest);
		assert!((widths[0] - 110.0).abs() < 0.01, "{widths:?}");
		assert!(widths[1] > widths[2] && widths[2] >= 125.0 * 0.75 - 0.01, "{widths:?}");
		assert!((widths.iter().sum::<f32>() - 360.0).abs() < 0.01, "{widths:?}");
	}

	#[test]
	fn constrained_columns_reach_their_width_before_auto_columns_grow() {
		let fixed = Column { min: 20.0, max: 100.0, constrained: true };
		let columns = [fixed, auto(20.0, 220.0)];
		// Halfway from the min-content guess (40) to the specified one (120):
		// only the fixed column grows.
		assert_eq!(distribute(&columns, 80.0, Shrink::Auto), [60.0, 20.0]);
		// Past it the auto column takes the rest up to its max-content width.
		assert_eq!(distribute(&columns, 220.0, Shrink::Auto), [100.0, 120.0]);
		// Beyond every max-content width the auto column takes all the excess.
		assert_eq!(distribute(&columns, 420.0, Shrink::Auto), [100.0, 320.0]);
		// With no auto column, the constrained ones share it by width.
		let both = [fixed, Column { min: 0.0, max: 300.0, constrained: true }];
		assert_eq!(distribute(&both, 600.0, Shrink::Auto), [150.0, 450.0]);
	}
}
