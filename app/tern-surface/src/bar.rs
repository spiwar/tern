//! What gives way in omp's composer bar (`omp.composer.bar`) when it is
//! narrower than all it holds: whole items go, in a fixed order, rather than
//! each squeezing to a sliver or send running past the composer's edge.
//!
//! 1. The folder (the view's `.sf-place` deco). Its leading directories get
//!    only the room nothing else needs, ellipsized; the folder goes once its
//!    last directory no longer fits.
//! 2. The host's tags: the omp profile and the pull request (the view's
//!    `.sf-tags` deco).
//! 3. The generation rate (`omp.composer.rate`).
//! 4. The thinking level: the effort chip (`omp.composer.effort`) goes and its
//!    glyph leads the model chip in place of the model icon, as omp draws the
//!    two folded into one (`omp.composer.model.effort`), whichever way it was
//!    asked to. A click on the glyph runs the effort chip's action; the rest of
//!    the chip still opens the model picker.
//! 5. The session's spending (`omp.composer.usage`).
//! 6. The facts (`omp.composer.extras`), once not even one fits whole. Until
//!    then they take what room is left and drop by their own priorities
//!    ([`kinds::chrome`]), the last one standing ellipsized: every step before
//!    theirs is taken only once the items overflow with the facts down to their
//!    narrowest one ([`give`]), so a fact never outlasts the folder or the
//!    session's cost.
//!
//! Then the model's name ellipsizes. Send always stays.
//!
//! [`fit`] first checks whether the current layout shows everything whole.
//! Otherwise it measures the bar with every item back at its natural width
//! (`.sf-measure`: nothing shrinks, every fact shows, the folder is its last
//! directory, `.sf-leaf`) and takes steps until what is left fits, laying
//! out after each. A folder still there then gets its leading directories
//! back, capped (`max-width`) by what they overflow with every fact shown,
//! or stays its last directory while not even an ellipsized leading one
//! fits. It runs when the bar's width changed, when a sync changed the
//! view's decos in it or how anything measures ([`Bar::refit`]), and when
//! what its items say changed (its node's subtree, a deco's text:
//! [`Bar::check`]).
//!
//! A change in what the items say or in the bar's width keeps the last fit
//! while it still holds ([`holds`]): the row still shows whole, has the same
//! items, no shown folder needs its directories re-capped, the facts measure
//! as they did (the narrowest still fits their room and, beside a folder, all
//! of them still take what they took; they drop among themselves in place,
//! [`kinds::chrome`]), and neither narrower items nor a wider bar have freed
//! the room the last item cut needs to come back ([`Held::headroom`]).
//! Avoiding unnecessary `.sf-measure` trials keeps rapid resizes and ticking
//! facts (tok/s, cost, checkout counts, omp's clock) from thrashing layout.
//!
//! The folded composer's caption (the view's `.sf-caption` deco, laid over
//! the bar) then gets the room up to the usage ([`end_caption`]), so a long
//! session name ellipsizes before it rather than running under it; with the
//! usage in it (a phone's pill while omp works), up to the dictation.
//!
//! DOM: an item gone carries `.sf-cut`; the merged glyph is a
//! `span.sf-deco.sf-effort[data-role=omp.composer.model.effort]` leading the
//! model chip; `--sf-caption-end` on the caption.

use stencil_i18n::tr;
use stencil_term::{Document, Kind, Node, surface::EpochId};
use stencil_ui::{
	Atom, Document as UiDocument, EventKind, NodeId, Tag,
	css::{Keyword, Length, Property},
};

use crate::{
	kinds::{self, effort},
	props::Props,
	view::{self, Cx},
};

/// A bar item that gives way.
#[derive(Clone, Copy)]
enum Item {
	/// One of the view's decos, by class.
	Deco(&'static str),
	/// One of omp's parts, by composer capability.
	Part(&'static str),
}

/// The bar's items in the order they give way.
const STEPS: [Item; 6] = [
	Item::Deco("sf-place"),
	Item::Deco("sf-tags"),
	Item::Part("rate"),
	Item::Part("effort"),
	Item::Part("usage"),
	Item::Part("extras"),
];
/// The step that merges the effort chip into the model chip.
const MERGE: usize = 3;
/// The usage's step.
const USAGE: usize = 4;
/// The facts' step, taken only when not one fact fits whole.
const FACTS: usize = 5;

/// The bar's fit, kept in the view's state.
#[derive(Default)]
pub struct Bar {
	/// What a sync asked of the next fit ([`Self::check`], [`Self::refit`]).
	due:         Due,
	/// The bar element last fitted, its width (px) and its node's subtree
	/// revision.
	fitted:      Option<(NodeId, f32, EpochId)>,
	/// Measurement to consume on the next layout of this same subtree.
	trial:       Option<Trial>,
	/// Where the last fit left the row, while nothing measures it.
	held:        Option<Held>,
	/// The caption and its last written inset, in CSS px.
	caption_end: Option<(NodeId, Option<f32>)>,
	/// The effort glyph merged into the model chip, while drawn.
	merged:      Option<Merged>,
}

impl Bar {
	/// What an item in the bar says changed (a deco's text), or the caption
	/// joined the bar: the next fit keeps its cuts while they still hold
	/// ([`holds`]).
	pub(crate) fn check(&mut self) {
		if self.due == Due::None {
			self.due = Due::Check;
		}
	}

	/// The view's decos in the bar came, went or moved, or how its items
	/// measure changed (a new look, a fold): the next fit measures every item
	/// again.
	pub(crate) const fn refit(&mut self) {
		self.due = Due::Full;
	}

	/// Whether a sync asked for a fit ([`Self::check`], [`Self::refit`]).
	pub(crate) fn due(&self) -> bool {
		self.due != Due::None
	}
}

/// How much of the bar's fit a sync asked for.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Due {
	#[default]
	None,
	/// See [`Bar::check`].
	Check,
	/// See [`Bar::refit`].
	Full,
}

/// Where the last fit left the bar's row ([`holds`]).
struct Held {
	/// The items in the row that keep their natural width (all but the
	/// folder, the facts and what grows), with their widths (px).
	widths:   Vec<(NodeId, f32)>,
	/// The facts' subtree revision.
	facts:    Option<EpochId>,
	/// The facts' natural widths at that revision ([`fact_widths`]).
	sizes:    Option<FactWidths>,
	/// How many px those items must give up before the last item cut fits
	/// again; infinite with nothing cut.
	headroom: f32,
}

/// The natural widths (px) of the facts in the bar ([`fact_widths`]).
#[derive(Clone, Copy)]
struct FactWidths {
	/// The narrowest fact's, the least room the bar keeps for them; `None`
	/// without a fact.
	narrowest: Option<f32>,
	/// All of theirs together: a folder's leading directories get only the
	/// room every fact leaves ([`fit_place`]).
	total:     f32,
}

enum Trial {
	/// The remaining steps after an earlier cut (or all items at natural
	/// width), the room the last item cut took (px), and any merged model chip
	/// with its pre-merge width so `last` reflects net width saved.
	Cut { from: usize, merged: bool, last: Option<f32>, model: Option<(NodeId, f32)> },
	/// Compare the full path with the space its last directory occupied.
	Place { leaf: f32 },
	/// Use the ordinary flex layout to end the caption and fit the facts,
	/// then hold the row ([`Held::headroom`]).
	Caption { headroom: f32 },
}

pub(crate) fn fitting(st: &view::State) -> bool {
	st.composer.bar.trial.is_some()
}

/// The effort glyph leading the model chip once the effort chip gave way.
struct Merged {
	/// Its `span.sf-deco.sf-effort`.
	el:     NodeId,
	/// The effort chip's node, whose click it runs.
	effort: String,
	/// What it drew.
	glyph:  effort::Glyph,
}

/// Fits omp's composer bar to its width (see the module docs); true when the
/// DOM changed.
pub fn fit(cx: &mut Cx<'_>) -> bool {
	let doc = cx.doc();
	let bar = view::composer_bar(cx.st, doc)
		.filter(|n| Props(n.props()).bool("responsive").unwrap_or(true))
		.and_then(|n| Some((n, cx.st.nodes.get(n.id())?.el)));
	let Some((bar, el)) = bar else {
		let Some(m) = std::mem::take(&mut cx.st.composer.bar).merged else {
			return false;
		};
		if cx.ui.contains(m.el) {
			cx.ui.remove(m.el);
		}
		return true;
	};
	let bar_l = cx.ui.node(el).layout();
	let width = if bar_l.has_box {
		(bar_l.width
			- bar_l.border.left
			- bar_l.border.right
			- bar_l.padding.left
			- bar_l.padding.right)
			.max(0.0)
	} else {
		0.0
	};
	let key = (el, width, doc.subtree_epoch(bar));
	let measuring = cx.ui.has_class(el, "sf-measure");
	let state = &mut cx.st.composer.bar;
	if width <= 0.0 {
		state.trial = None;
		state.fitted = None;
		state.held = None;
		if measuring {
			cx.ui.remove_class(el, "sf-measure");
			return true;
		}
		return false;
	}
	// Only what the items say or the bar's width changed, in a row this
	// element fitted and no longer measures: the last fit may still hold.
	let mut check = None;
	let trial = if state.due != Due::None || state.fitted != Some(key) {
		if state.due != Due::Full
			&& state.trial.is_none()
			&& !measuring
			&& let Some((e, was_width, _)) = state.fitted
			&& e == el
		{
			check = Some(width - was_width);
		}
		state.due = Due::None;
		state.fitted = Some(key);
		state.trial = None;
		None
	} else {
		let Some(trial) = state.trial.take() else {
			return false;
		};
		Some(trial)
	};
	let before = cx.ui.generation();
	let drawn = |role: &str| {
		child(doc, bar, role)
			.and_then(|n| cx.st.nodes.get(n.id()))
			.map(|m| m.el)
	};
	let deco = |class: &str| {
		let class = Atom::new(class);
		cx.ui
			.children(el)
			.iter()
			.copied()
			.find(|&c| cx.ui.node(c).has_class(class))
	};
	let steps = STEPS.map(|item| match item {
		Item::Deco(class) => deco(class),
		Item::Part(part) => drawn(part),
	});
	let [place, ..] = steps;
	let extras = child(doc, bar, "extras");
	let facts = extras.map(|n| doc.subtree_epoch(n));
	let flexible = [place, steps[FACTS]];
	let cut = Atom::new("sf-cut");
	if let Some(trial) = trial {
		match trial {
			Trial::Cut { from, merged, last, model: prior_model } => {
				let model = drawn("model");
				let effort = child(doc, bar, "effort");
				let give = extras.map_or(0.0, |x| give(cx, x, steps[FACTS]));
				let pair = model.zip(effort);
				let last = match (last, prior_model) {
					(Some(save), Some((m, was))) if cx.ui.contains(m) => {
						Some((save - (cx.ui.box_size(m).w - was).max(0.0)).max(0.0))
					},
					_ => last,
				};
				cut_items(cx, el, steps, Cutting { from, merged, last, pair, give });
			},
			Trial::Place { leaf } => {
				if let Some(place) = place {
					fit_place(cx, el, place, leaf);
				}
				finish_measure(cx, el, f32::INFINITY);
			},
			Trial::Caption { headroom } => {
				end_caption(cx, bar, el, steps[USAGE]);
				if let Some(extras) = extras {
					cx.st.refit.push(extras.id().to_owned());
				}
				let widths = rigid(cx.ui, el, flexible);
				let sizes = extras.and_then(|x| fact_widths(cx, x));
				cx.st.composer.bar.held = Some(Held { widths, facts, sizes, headroom });
			},
		}
		return cx.ui.generation() != before;
	}
	if !measuring
		&& cx.st.composer.bar.merged.is_none()
		&& extras.is_none_or(|n| n.kind() == Kind::Status)
		&& steps
			.iter()
			.flatten()
			.all(|&item| !cx.ui.node(item).has_class(cut))
		&& place.is_none_or(|place| {
			cx.ui
				.node(place)
				.style()
				.computed
				.is(Property::MaxWidth, Keyword::None)
		})
		&& fits_whole(cx.ui, el)
	{
		end_caption(cx, bar, el, steps[USAGE]);
		let widths = rigid(cx.ui, el, flexible);
		let sizes = extras.and_then(|x| fact_widths(cx, x));
		cx.st.composer.bar.held = Some(Held { widths, facts, sizes, headroom: f32::INFINITY });
		return cx.ui.generation() != before;
	}
	if let Some(width_delta) = check
		&& holds(cx, el, place, flexible, extras, width_delta)
	{
		end_caption(cx, bar, el, steps[USAGE]);
		if width_delta != 0.0
			&& let Some(extras) = extras
			&& flexible[1].is_some_and(|x| cx.ui.node(x).layout().has_box)
		{
			cx.st.refit.push(extras.id().to_owned());
		}
		return cx.ui.generation() != before;
	}
	cx.st.composer.bar.held = None;
	// Without items to give way there is nothing to measure.
	if extras.is_none() && cx.st.composer.bar.merged.is_none() && steps.iter().all(Option::is_none) {
		if measuring {
			finish_measure(cx, el, f32::INFINITY);
		} else {
			end_caption(cx, bar, el, None);
		}
		return cx.ui.generation() != before;
	}
	// Everything back at its natural width.
	for &item in steps.iter().flatten() {
		if cx.ui.node(item).has_class(cut) {
			cx.ui.remove_class(item, "sf-cut");
		}
	}
	if let Some(place) = place {
		cx.ui.style(place).clear(Property::MaxWidth);
		cx.ui.add_class(place, "sf-leaf");
	}
	if let Some(m) = &cx.st.composer.bar.merged {
		cx.ui.add_class(m.el, "sf-cut");
	}
	if let Some(extras) = extras {
		// Every fact back in the row, whole.
		view::with_mounted(cx, extras.id(), |cx, node, m| {
			if node.kind() == Kind::Status {
				kinds::chrome::undrop(cx, m);
			} else {
				kinds::unfit(cx, node, m);
			}
		});
	}
	cx.ui.add_class(el, "sf-measure");
	cx.st.composer.bar.trial =
		Some(Trial::Cut { from: 0, merged: false, last: None, model: None });
	cx.ui.generation() != before
}

/// Whether the last fit of bar `el` still holds after what its items say or
/// its width changed by `width_delta` (see the module docs): its row still
/// shows whole, with the same items keeping their natural width, no shown
/// folder needing its directories re-capped, facts strip `extras` still able
/// to fit its narrowest fact, and short of room for the last item cut. A
/// folder squeezed to fit (`place` capped, or its last directory alone) also
/// wants none of that room back. Holding, the row is kept as the items' new
/// widths left it, and the facts drop among themselves to their room.
fn holds(
	cx: &mut Cx<'_>,
	el: NodeId,
	place: Option<NodeId>,
	flexible: [Option<NodeId>; 2],
	extras: Option<&Node>,
	width_delta: f32,
) -> bool {
	let facts = extras.map(|n| cx.doc().subtree_epoch(n));
	let ui = &*cx.ui;
	let Some(held) = cx.st.composer.bar.held.as_ref() else {
		return false;
	};
	if overflow(ui, el) > SLACK {
		return false;
	}
	// A shown folder caps its leading directories against the bar's exact
	// spare room, and non-status extras manage their own width.
	if width_delta != 0.0
		&& (place.is_some_and(|p| ui.node(p).layout().has_box)
			|| extras.is_some_and(|n| n.kind() != Kind::Status))
	{
		return false;
	}
	let widths = rigid(ui, el, flexible);
	if widths.len() != held.widths.len()
		|| widths
			.iter()
			.zip(&held.widths)
			.any(|((a, _), (b, _))| a != b)
	{
		return false;
	}
	let l = ui.node(el).layout();
	let (left, right) = (l.border.left + l.padding.left, l.width - l.border.right - l.padding.right);
	let drop = Atom::new("sf-drop");
	if !widths
		.iter()
		.all(|&(item, _)| child_whole(ui, item, left, right, drop))
	{
		return false;
	}
	// A wider bar frees room just as narrower rigid items do.
	let mut grew = widths.iter().map(|&(_, w)| w).sum::<f32>()
		- held.widths.iter().map(|&(_, w)| w).sum::<f32>()
		- width_delta;
	let facts_room = flexible[1]
		.map(|x| ui.node(x).layout())
		.filter(|l| l.has_box)
		.map(|l| l.width - l.border.left - l.border.right - l.padding.left - l.padding.right);
	let sizes = if held.facts == facts {
		if let Some(room) = facts_room {
			match held.sizes {
				Some(FactWidths { narrowest: Some(is), .. }) if is > room + SLACK => return false,
				None if width_delta != 0.0 => return false,
				_ => {},
			}
		}
		held.sizes
	} else {
		let (Some(then), Some(now)) = (held.sizes, extras.and_then(|x| fact_widths(cx, x))) else {
			return false;
		};
		match (then.narrowest, now.narrowest) {
			// The narrowest fact is what the items before the facts make
			// room for: it moves their room as their own widths do.
			(Some(was), Some(is)) => {
				let room = facts_room.unwrap_or(0.0);
				if is > room + SLACK {
					return false;
				}
				grew += is - was;
			},
			(None, None) => {},
			_ => return false,
		}
		if place.is_some_and(|p| ui.node(p).layout().has_box)
			&& (now.total - then.total).abs() > SLACK
		{
			return false;
		}
		Some(now)
	};
	let squeezed = place.is_some_and(|p| {
		let n = ui.node(p);
		n.layout().has_box
			&& (n.has_class(Atom::new("sf-leaf"))
				|| !n.style().computed.is(Property::MaxWidth, Keyword::None))
	});
	if held.headroom + grew <= 0.0 || (squeezed && grew < -SLACK) {
		return false;
	}
	let Some(held) = cx.st.composer.bar.held.as_mut() else {
		return false;
	};
	held.headroom += grew;
	held.widths = widths;
	held.facts = facts;
	held.sizes = sizes;
	true
}

/// The children of bar `el` in its row that keep their natural width once
/// it fits, with their widths (px): all but the `flexible` ones (the folder,
/// the facts) and what grows into the room left.
fn rigid(ui: &UiDocument, el: NodeId, flexible: [Option<NodeId>; 2]) -> Vec<(NodeId, f32)> {
	ui.children(el)
		.iter()
		.copied()
		.filter(|&c| {
			let n = ui.node(c);
			let style = &n.style().computed;
			n.layout().has_box
				&& !flexible.contains(&Some(c))
				&& !style.is(Property::Position, Keyword::Absolute)
				&& !style.is(Property::Position, Keyword::Fixed)
				&& style.number(Property::FlexGrow).unwrap_or(0.0) <= 0.0
		})
		.map(|c| (c, ui.node(c).layout().width))
		.collect()
}

/// Where [`cut_items`] goes on from, and what it works with.
struct Cutting<'a> {
	/// The first step still to take.
	from:   usize,
	/// Whether the effort chip merged into the model chip.
	merged: bool,
	/// The room (px) the last item cut took.
	last:   Option<f32>,
	/// The model chip and the effort chip's node, to merge.
	pair:   Option<(NodeId, &'a Node)>,
	/// What the facts give up dropping to their narrowest one ([`give`]).
	give:   f32,
}

/// Cut every item known to be necessary from this snapshot. Merging can
/// change the model width, so wait for its layout before deciding on usage.
fn cut_items(cx: &mut Cx<'_>, el: NodeId, steps: [Option<NodeId>; STEPS.len()], at: Cutting<'_>) {
	let Cutting { from, mut merged, mut last, pair, give } = at;
	let gap = cx.ui.node(el).style().computed.px(Property::ColumnGap, 0.0);
	let mut over = overflow(cx.ui, el) - give;
	let mut remaining = steps
		.into_iter()
		.enumerate()
		.skip(from)
		.filter_map(|(step, item)| item.map(|item| (step, item)))
		.peekable();
	while let Some((step, item)) = remaining.next() {
		if over <= SLACK {
			break;
		}
		let item_l = cx.ui.node(item).layout();
		let save = if item_l.has_box {
			item_l.width + item_l.margin.left + item_l.margin.right + gap
		} else {
			0.0
		};
		cx.ui.add_class(item, "sf-cut");
		let mut model_before = None;
		if step == MERGE
			&& let Some((model, effort)) = pair
		{
			let was = cx.ui.box_size(model).w;
			merged = merge(cx, model, effort);
			if merged {
				model_before = Some((model, was));
			}
		}
		over -= save;
		last = Some(save);
		if remaining.peek().is_some() && (step == MERGE || (over <= SLACK && over > -VERIFY_MARGIN)) {
			cx.st.composer.bar.trial =
				Some(Trial::Cut { from: step + 1, merged, last, model: model_before });
			return;
		}
	}
	// Taking the last item cut back would overflow by `over + save`.
	let headroom = last.map_or(f32::INFINITY, |save| over + save - SLACK);
	if !merged
		&& let Some(m) = cx.st.composer.bar.merged.take()
		&& cx.ui.contains(m.el)
	{
		cx.ui.remove(m.el);
	}
	if let Some(place) = steps[0] {
		let leaf = cx.ui.box_size(place).w;
		cx.ui.remove_class(place, "sf-leaf");
		if !cx.ui.has_class(place, "sf-cut") {
			cx.st.composer.bar.trial = Some(Trial::Place { leaf });
			return;
		}
	}
	finish_measure(cx, el, headroom);
}

fn fit_place(cx: &mut Cx<'_>, el: NodeId, place: NodeId, leaf: f32) {
	let over = overflow(cx.ui, el);
	if over <= SLACK {
		return;
	}
	let room = cx.ui.box_size(place).w - over;
	// Ellipsized leading directories need an `…` and the `/`,
	// a mono cell each, beside the last one.
	let sep = cx
		.ui
		.children(place)
		.iter()
		.find(|&&c| cx.ui.has_class(c, "sf-place-sep"))
		.map_or(0.0, |&c| cx.ui.box_size(c).w);
	if room < leaf + 2.0 * sep {
		cx.ui.add_class(place, "sf-leaf");
	} else {
		let width = cx.st.css(room);
		cx.ui.style(place).set(Property::MaxWidth, width);
	}
}

fn finish_measure(cx: &mut Cx<'_>, el: NodeId, headroom: f32) {
	cx.ui.remove_class(el, "sf-measure");
	cx.st.composer.bar.trial = Some(Trial::Caption { headroom });
}

/// The drawn dictation control (`omp.composer.dictation`) of bar `bar`.
fn dictation(cx: &Cx<'_>, bar: &Node) -> Option<NodeId> {
	cx.doc()
		.children(bar)
		.find(|n| Props(n.props()).str("role") == Some("omp.composer.dictation"))
		.and_then(|n| cx.st.nodes.get(n.id()))
		.map(|m| m.el)
}

/// Ends the folded caption in bar `el` where `usage` begins, or, while the
/// usage shows in the caption (composer.rs `sync_status`), where
/// `dictation` does, else at the bar's end: its `--sf-caption-end`, the CSS
/// px from the bar's right padding edge to that item's left edge. None while
/// the usage is cut or absent (the sheet's default). Read only after the
/// ordinary flex layout has replaced the natural-width measurement.
fn end_caption(cx: &mut Cx<'_>, bar: &Node, el: NodeId, usage: Option<NodeId>) {
	let caption_class = Atom::new("sf-caption");
	let Some(caption) = cx
		.ui
		.children(el)
		.iter()
		.copied()
		.find(|&c| cx.ui.node(c).has_class(caption_class))
	else {
		return;
	};
	let moved = usage.is_some_and(|u| cx.ui.parent(u) == Some(caption));
	let bound = if moved {
		dictation(cx, bar)
	} else {
		usage.filter(|&u| !cx.ui.has_class(u, "sf-cut"))
	};
	let end = match bound {
		Some(bound) => {
			let l = cx.ui.node(el).layout();
			let end = l.width - l.border.right - cx.ui.node(bound).layout().x;
			Some(cx.st.css(end.max(0.0)))
		},
		None if moved => Some(cx.st.css(cx.ui.node(el).layout().padding.right)),
		None => None,
	};
	if cx.st.composer.bar.caption_end == Some((caption, end)) {
		return;
	}
	cx.st.composer.bar.caption_end = Some((caption, end));
	let mut style = cx.ui.style(caption);
	if let Some(end) = end {
		style.var("--sf-caption-end", Length::Px(end));
	} else {
		style.clear_var("--sf-caption-end");
	}
}

/// The ordinary flex layout can hide overflow by shrinking the place or
/// facts. Reuse it only if even their unclipped text fits and no fact was
/// dropped; a bar's in-flow right edge alone cannot prove that.
fn fits_whole(ui: &UiDocument, bar: NodeId) -> bool {
	overflow(ui, bar) <= SLACK && shows_whole(ui, bar, Atom::new("sf-drop"))
}

/// Looks through flex items whose own boxes can fit while their contents
/// do not: a fact group aligned to the right can overflow to the left,
/// and the text layout may already show only an ellipsis.
fn shows_whole(ui: &UiDocument, el: NodeId, drop: Atom) -> bool {
	let l = ui.node(el).layout();
	let left = l.border.left + l.padding.left;
	let right = l.width - l.border.right - l.padding.right;
	l.scroll_width <= l.width - l.border.left - l.border.right + SLACK
		&& l
			.inline
			.as_deref()
			.into_iter()
			.chain(&l.anonymous)
			.all(|inline| inline.origin[0] + inline.paragraph.max_content <= right + SLACK)
		&& ui
			.children(el)
			.iter()
			.all(|&child| child_whole(ui, child, left, right, drop))
}

/// Whether `child` of an element whose content box spans `left..right` (px)
/// stays inside it and shows whole ([`shows_whole`]); out of flow or boxless,
/// it does.
fn child_whole(ui: &UiDocument, child: NodeId, left: f32, right: f32, drop: Atom) -> bool {
	let n = ui.node(child);
	if n.classes.contains(&drop) {
		return false;
	}
	let c = n.layout();
	!c.has_box
		|| n.style().computed.is(Property::Position, Keyword::Absolute)
		|| n.style().computed.is(Property::Position, Keyword::Fixed)
		|| (c.x >= left - SLACK && c.x + c.width <= right + SLACK && shows_whole(ui, child, drop))
}

/// The child of `bar` with composer capability `part`.
fn child<'d>(doc: &'d Document, bar: &'d Node, part: &str) -> Option<&'d Node> {
	doc.children(bar)
		.find(|n| stencil_term::surface::part::composer(n) == Some(part))
}

/// How many px facts strip `extras` (drawn as `el`, measured whole) gives up
/// by dropping its facts down to its narrowest one; 0 without a fact.
fn give(cx: &Cx<'_>, extras: &Node, el: Option<NodeId>) -> f32 {
	let Some(el) = el else { return 0.0 };
	fact_widths(cx, extras)
		.and_then(|f| f.narrowest)
		.map_or(0.0, |narrowest| cx.ui.box_size(el).w - narrowest)
}

/// The natural widths of facts strip `extras`'s facts as laid out now, the
/// dropped ones too (`.sf-drop` keeps them measured out of flow); `None`
/// while the strip gave way or a fact shows cut short.
fn fact_widths(cx: &Cx<'_>, extras: &Node) -> Option<FactWidths> {
	let ui = &*cx.ui;
	let drop = Atom::new("sf-drop");
	let mut widths = FactWidths { narrowest: None, total: 0.0 };
	for n in cx.doc().children(extras).filter(|n| n.kind() == Kind::Seg) {
		let el = cx.st.nodes.get(n.id())?.el;
		let l = ui.node(el).layout();
		if !l.has_box || !shows_whole(ui, el, drop) {
			return None;
		}
		widths.narrowest = Some(widths.narrowest.map_or(l.width, |w| w.min(l.width)));
		widths.total += l.width;
	}
	Some(widths)
}

/// Overflow (px) under [`SLACK`] counts as fitting: layout widths are
/// fractional.
const SLACK: f32 = 0.5;

/// Spare room (px) below which cutting a non-merged item re-measures the row
/// before finishing, in case fractional rounding or margins keep it over
/// [`SLACK`].
const VERIFY_MARGIN: f32 = 2.0;

/// How far bar `el`'s items in flow reach past its content box's right edge
/// (px, 0 or less when they fit; exact while they overflow, as no free space
/// is left to spread).
fn overflow(ui: &UiDocument, el: NodeId) -> f32 {
	let l = ui.node(el).layout();
	let right = l.width - l.border.right - l.padding.right;
	ui.children(el)
		.iter()
		.map(|&c| ui.node(c))
		.filter(|n| {
			n.layout().has_box && !n.style().computed.is(Property::Position, Keyword::Absolute)
		})
		.map(|n| n.layout().x + n.layout().width - right)
		.fold(f32::NEG_INFINITY, f32::max)
}

/// Leads model chip `model` with effort chip `effort`'s glyph at its level;
/// false when `effort` draws none (an omp that draws the level as a meter:
/// the chip just goes).
fn merge(cx: &mut Cx<'_>, model: NodeId, effort: &Node) -> bool {
	let doc = cx.doc();
	let Some(level) = doc
		.children(effort)
		.find(|n| n.kind() == Kind::Effort)
		.and_then(|n| Props(n.props()).str("level"))
	else {
		return false;
	};
	let mut m = match cx.st.composer.bar.merged.take() {
		Some(m) if cx.ui.contains(m.el) => m,
		_ => Merged { el: glyph(cx), effort: String::new(), glyph: effort::Glyph::default() },
	};
	let ui = &mut *cx.ui;
	let lead = ui
		.children(model)
		.iter()
		.copied()
		.find(|&c| ui.node(c).pseudo.is_none());
	if lead != Some(m.el) {
		ui.insert_before(model, m.el, lead);
	}
	match Props(effort.props()).str("title") {
		Some(title) => ui.set_attr(m.el, "title", title.to_owned()),
		None => ui.remove_attr(m.el, "title"),
	}
	effort::paint(ui, m.el, &mut m.glyph, level, cx.env.reduce_motion);
	ui.remove_class(m.el, "sf-cut");
	effort.id().clone_into(&mut m.effort);
	cx.st.composer.bar.merged = Some(m);
	true
}

/// A new merged glyph, styled as omp's folded one; a click on it runs the
/// effort chip's action ([`Merged::effort`]), not the model chip's.
fn glyph(cx: &mut Cx<'_>) -> NodeId {
	let el = cx.ui.create(Tag::Span);
	cx.ui.add_class(el, "sf-deco");
	cx.ui.add_class(el, "sf-effort");
	cx.ui.set_attr(el, "data-role", "omp.composer.model.effort");
	cx.ui.set_attr(el, "aria-label", tr!("bar.thinking_effort"));
	cx.on(el, EventKind::Click, |st, ui, ev| {
		let Some(id) = st.composer.bar.merged.as_ref().map(|m| m.effort.clone()) else {
			return;
		};
		if st.click(ui, &id, ev) {
			ev.stop();
		}
	});
	el
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_bar_that_fits_its_boxes_may_still_hide_or_truncate_facts() {
		let mut ui = UiDocument::new();
		let css = ".bar{display:flex;width:300px}
			.facts{flex:1 1 0;min-width:0;overflow:hidden}
			.fact{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
			.sf-drop{display:none}.usage{flex:none;width:80px}";
		assert!(ui.add_sheet("bar.css", css).is_empty());
		let body = ui.body();
		let mut append = |parent, class| {
			let el = ui.create(Tag::Div);
			ui.add_class(el, class);
			ui.append(parent, el);
			el
		};
		let bar = append(body, "bar");
		let facts = append(bar, "facts");
		let fact = append(facts, "fact");
		append(bar, "usage");
		ui.append_text(fact, "87% cached");
		ui.update(ui.now);
		assert!(fits_whole(&ui, bar), "everything fits at its natural width");

		ui.style(bar).set(Property::Width, 81.0);
		ui.update(ui.now);
		assert!(overflow(&ui, bar) <= SLACK, "flex shrank the facts' box to fit");
		assert!(!fits_whole(&ui, bar), "an ellipsized fact needs measurement");

		ui.style(bar).set(Property::Width, 300.0);
		ui.add_class(fact, "sf-drop");
		ui.update(ui.now);
		assert!(!fits_whole(&ui, bar), "a hidden fact must be reconsidered");
		ui.remove_class(fact, "sf-drop");
		ui.update(ui.now);
		assert!(fits_whole(&ui, bar));
	}

	struct BarHarness {
		ui:     UiDocument,
		view:   crate::View,
		screen: stencil_term::Screen,
		seq:    u64,
		place:  bool,
	}

	impl BarHarness {
		fn new() -> Self {
			<stencil_effects::Effects as stencil_ui::Plugin>::register();
			let mut ui = UiDocument::new();
			<stencil_effects::Effects as stencil_ui::Plugin>::install(&mut ui);
			stencil_kit::install(&mut ui, &[
				&stencil_theme_geist::GEIST,
				&stencil_theme_geist::PRODUCT,
			]);
			stencil_kit::add_sheets(&mut ui, crate::SHEETS);
			ui.set_viewport(900.0, 600.0, 1.0);
			ui.set_lazy(false);
			let body = ui.body();
			let mut host = || {
				let el = ui.create(Tag::Div);
				ui.append(body, el);
				el
			};
			let [main, dock, layer] = [host(), host(), host()];
			let view = crate::View::mount(&mut ui, crate::view::Hosts { main, dock, layer });
			let mut screen = stencil_term::Screen::with_config(100, 30, stencil_term::Config {
				surfaces: true,
				..stencil_term::Config::default()
			});
			screen.feed(
				b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\"]}\x1b\\",
			);
			screen
				.feed(b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"inline\",\"role\":\"omp.session\"}\x1b\\");
			Self { ui, view, screen, seq: 0, place: true }
		}

		fn frame(&mut self, ops: serde_json::Value) {
			self.seq += 1;
			let frame = serde_json::json!({"sf": "s1", "s": self.seq, "ops": ops});
			self
				.screen
				.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		}

		fn sync(&mut self) {
			let env = crate::view::Env {
				surfaces:          self.screen.surfaces(),
				dark:              false,
				reduce_motion:     false,
				font:              crate::view::DESIGN_FONT,
				ui_font:           crate::view::DESIGN_FONT,
				cell:              stencil_math::Size::new(8.0, 17.0),
				advance:           8.0,
				now:               self.ui.now,
				visible:           true,
				sized_headings:    false,
				theme_markdown:    false,
				split_diffs:       false,
				plain_ask:         false,
				tab_width:         crate::view::TAB_WIDTH,
				fold_work:         false,
				fold_finished:     false,
				expand_thoughts:   false,
				thought_lines:     1,
				wrap_code:         false,
				chat:              crate::view::Chat::default(),
				focused:           true,
				fold_unfocused:    false,
				window_focused:    true,
				phone:             false,
				compact:           false,
				caption:           crate::view::Caption {
					title: "Ack path refactor",
					..crate::view::Caption::default()
				},
				place:             if self.place {
					crate::view::Place {
						label: "work/tern",
						path: "/work/tern",
						..crate::view::Place::default()
					}
				} else {
					crate::view::Place::default()
				},
				dir:               if self.place { "/work/tern" } else { "" },
				tags:              crate::view::Tags::default(),
				chat_width:        crate::view::ChatWidth::default(),
				times:             crate::MessageTimes::default(),
				intro:             crate::view::Intro::default(),
				settings_window:   false,
				native_editing:    true,
				markdown_composer: false,
				plain_links:       false,
				run_code:          false,
				native_output:     true,
				images:            None,
				images_version:    0,
				attach:            false,
				draft_editor:      false,
				web:               None,
			};
			let surface = env.surfaces.live().expect("surface");
			self.ui.begin_layout_batch();
			self.view.sync(&mut self.ui, surface, &env);
			assert!(self.view.crash_why().is_none(), "{:?}", self.view.crash_why());
			self.ui.update(self.ui.now);
			let view = &mut self.view;
			stencil_ui::finish_layout_with(
				&mut self.ui,
				|ui| ui,
				|ui| {
					view.fit(ui, surface, &env);
				},
			);
			assert!(self.view.crash_why().is_none(), "{:?}", self.view.crash_why());
		}

		fn el(&self, id: &str) -> NodeId {
			self
				.ui
				.nodes
				.iter()
				.find_map(|(nid, node)| {
					(self.ui.is_attached(nid)
						&& node
							.attr(Atom::new("data-id"))
							.and_then(|v| v.text())
							.is_some_and(|v| v == id))
					.then_some(nid)
				})
				.expect("node mounted")
		}

		fn mount_full_bar(&mut self) {
			self.frame(serde_json::json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
				{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
					{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
						{"id": "ed", "k": "editor", "p": {"text": ""}},
					]},
					{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
						{"id": "model", "k": "row", "p": {"role": "omp.composer.model"}, "c": [
							{"id": "model.i", "k": "icon", "p": {"name": "model"}},
							{"id": "model.t", "k": "text", "p": {"wrap": "none", "spans": [{"t": "Opus 5.5"}]}},
						]},
						{"id": "effort", "k": "row", "p": {"role": "omp.composer.effort", "align": "center", "title": "Thinking effort: high"}, "c": [
							{"id": "effort.m", "k": "effort", "p": {"level": "high"}},
							{"id": "effort.t", "k": "text", "p": {"wrap": "none", "text": "high"}},
						]},
						{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras", "transparent": true, "grow": 1}, "c": [
							{"id": "f1", "k": "seg", "p": {"priority": 5, "spans": [{"t": "2/3 · 3 ahead"}]}},
							{"id": "f2", "k": "seg", "p": {"priority": 4, "spans": [{"t": "main"}]}},
							{"id": "f3", "k": "seg", "p": {"priority": 3, "spans": [{"t": "87% cached"}]}},
							{"id": "f4", "k": "seg", "p": {"priority": 2, "spans": [{"t": "lint ✓"}]}},
						]},
						{"id": "usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.13", "wrap": "none"}},
						{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"]}},
					]},
				]},
			]}]]));
			self.sync();
		}
	}

	/// Resizing across folder cut, effort merge and usage cut must settle in a
	/// single frame: neither `.sf-measure` nor undropped overflowing facts may
	/// leak into the painted frame.
	#[test]
	fn resizing_across_merge_and_usage_settles_in_one_frame() {
		let mut h = BarHarness::new();
		h.mount_full_bar();
		let bar = h.el("bar");
		let extras = h.el("extras");
		for width in [600.0, 480.0, 380.0, 320.0, 260.0, 220.0, 300.0, 420.0, 600.0] {
			h.ui.set_viewport(width, 600.0, 1.0);
			h.sync();
			assert!(
				!h.ui.has_class(bar, "sf-measure"),
				"{width}px: .sf-measure leaked past one frame"
			);
			if !h.ui.has_class(extras, "sf-cut") {
				let bar_r = h.ui.rect_now(bar).raw();
				let st_l = h.ui.query_all(".sf-st-l").expect("status left")[0];
				let st_r = h.ui.rect_now(st_l).raw();
				assert!(
					st_r.x >= bar_r.x - SLACK && st_r.w <= h.ui.box_size(extras).w + SLACK,
					"{width}px: facts stayed undropped/overflowed ({st_r:?} inside bar {bar_r:?})"
				);
			}
		}
	}

	/// Resizing within a cut tier (headroom remaining, narrowest fact fitting)
	/// keeps the bar's fit without re-entering `.sf-measure`, then re-measures
	/// cleanly once a threshold is crossed.
	#[test]
	fn resizing_within_a_cut_tier_keeps_the_fit_without_remeasuring() {
		use std::{cell::Cell, rc::Rc};

		let mut h = BarHarness::new();
		h.mount_full_bar();
		let bar = h.el("bar");
		let effort = h.el("effort");
		let usage = h.el("usage");
		let extras = h.el("extras");
		// Find a width where place is cut and effort is merged, while usage and
		// facts stay shown with spare room above the narrowest fact.
		let start = (220_u16..=700)
			.rev()
			.step_by(5)
			.map(f32::from)
			.find(|&w| {
				h.ui.set_viewport(w, 600.0, 1.0);
				h.sync();
				h.ui.has_class(effort, "sf-cut")
					&& !h.ui.has_class(usage, "sf-cut")
					&& !h.ui.has_class(extras, "sf-cut")
					&& h.ui.box_size(extras).w > 55.0
			})
			.expect("a width with merged effort and room for facts");

		fn watch(ui: &mut UiDocument, el: NodeId, measured: Rc<Cell<u32>>) {
			ui.after_layout(el, move |ui| {
				if ui.has_class(el, "sf-measure") {
					measured.set(measured.get() + 1);
				}
				watch(ui, el, measured);
			});
		}
		let measured = Rc::new(Cell::new(0));
		watch(&mut h.ui, bar, Rc::clone(&measured));

		for delta in [-4.0, -8.0, -4.0, 0.0] {
			h.ui.set_viewport(start + delta, 600.0, 1.0);
			h.sync();
			assert_eq!(
				measured.get(),
				0,
				"{}px: resizing within the cut tier did not re-measure",
				start + delta
			);
			assert!(h.ui.has_class(effort, "sf-cut"));
			assert!(!h.ui.has_class(usage, "sf-cut"));
		}

		// Shrinking well past the narrowest fact cuts usage in one frame.
		h.ui.set_viewport((start - 100.0).max(160.0), 600.0, 1.0);
		h.sync();
		assert!(
			!h.ui.has_class(bar, "sf-measure"),
			"crossing a threshold still settles in one frame"
		);
		assert!(h.ui.has_class(usage, "sf-cut"), "usage gave way once facts ran out of room");
	}

	/// Hiding a bar while `.sf-measure` is on it removes the measuring class
	/// rather than leaving it stranded when the bar later shows again.
	#[test]
	fn hiding_a_bar_mid_measure_clears_sf_measure() {
		let mut h = BarHarness::new();
		h.mount_full_bar();
		let bar = h.el("bar");
		h.ui.add_class(bar, "sf-measure");
		h.ui.style(bar).set(Property::Display, Keyword::None);
		h.sync();
		assert!(!h.ui.has_class(bar, "sf-measure"), "hidden bar cleared .sf-measure");
	}
}
