//! Lists and selection (`docs/src/elements/lists.md`): `list`, `item` and
//! `tabs`.
//!
//! A `list` owns its `item` children. It draws the program's selection
//! (the neutral `--row-cur` plate, no accent, no leading bar), a hover tint,
//! the `empty` line when it has no items, and `<mark>` highlights of its
//! `filter` query in the item labels (contiguous case-insensitive substring
//! first, else the kit's fuzzy subsequence). `max` caps it to `{"lines":N}`
//! rows (N × `--sf-row`, the row height `list.css` sets and a sheet may raise)
//! or a fraction of the window, and it scrolls inside itself. Past
//! [`NODE_ITEMS_MAX`] children, all of them items (or with `virtual:true`), the
//! items are not mounted as nodes: rows are one line plus [`ROW_PAD`] tall, or
//! as tall as the tallest row drawn when a stylesheet makes them taller, the
//! item slot is an engine virtual container
//! ([`stencil_ui::Document::set_uniform_items`]) and the rows it wants are
//! drawn from item data cached in the list's state.
//! Clicks send `select`, double clicks `activate`, except a ⌘-click
//! on a link in the item, which opens it; the program owns the selection and
//! answers with `selected`, which the list keeps in view. On the phone a
//! finger's tap on a row of a command block's lens or of a `/` command strip
//! (an editor's caret suggestions, [`super::phone_sheet`]) sends `activate`
//! at once ([`tap_opens`]): double-tapping to open is no phone idiom,
//! selecting a lens row serves nothing there, and a command tapped runs, as
//! Enter would. A strip's rows also end in a fill arrow
//! (`button.sf-item-fill`, iOS's search suggestions' ↖), whose tap sends
//! `select`: the command goes into the prompt to take arguments.
//!
//! An `item` renders on its own too (one row outside a list). Its children
//! take its label's place: an `input` or `editor` child edits the row in
//! place (omp's Other answer typed in its own row). A virtual list draws no
//! children. A `tabs` strip sends `select` with the tab id.
//!
//! DOM:
//! - `list`: `div.sf-list(role=listbox) > div.sf-list-scroll(.max: own
//!   scroller) > div.sf-list-slot (item elements; virtual: the wanted
//!   div.sf-item rows)] + div.sf-list-empty`.
//! - `item`: `div.sf-item(role=option in a list, .sel, .off) > span.sf-item-ic
//!   (icon, tinted by `tone`) + span.sf-item-label (`mark.sf-mark` hits; hidden
//!   while the item has children) + span.sf-item-field (its children, built
//!   with the first) + span.sf-item-detail (dim, truncating; on an editable ask
//!   option it contains `button.sf-item-note`, the note or an Add note cue) +
//!   span.sf-item-value (right) + span.sf-item-hint.kbds (keycaps) +
//!   button.sf-item-fill (a phone strip's rows)`.
//! - `tabs`: the kit's retained tablist (`.kit-tabs`/`.kit-tab`, its roving
//!   focus and its `Select` action) inside the node's `.sf-tabs`, which also
//!   carries the surface's skin (`div.sf-tab(role=tab, aria-selected, data-tab,
//!   .on)`); `.seg` (on the node and the list) is `variant:"segmented"`. A
//!   strip a stylesheet lets scroll sideways (`overflow-x: auto`) keeps its
//!   active tab in view, inside the strip's `scroll-padding`.

use std::{cell::RefCell, ops::Range, rc::Rc};

use serde_json::{Value, json};
use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::{Kbds, Tab, Tabs, TabsAction};
use stencil_term::{
	Document, Kind, Node, RevealAt,
	surface::{Derived, EpochId},
};
use stencil_ui::{
	Document as UiDoc, Event, EventKind, NodeId, ScrollBehavior, Tag,
	css::{Length, Property as P},
};
use tern_icons::Icon;

use crate::{
	files, icons,
	kinds::chips,
	props::Props,
	text::{self, Span},
	view::{self, Cx, FitWhen, Mounted, Pass, State},
};

mod split;

use split::Part;

/// Items past which a list draws rows from cached item data instead of
/// mounting its items as nodes, even without `virtual:true`.
pub const NODE_ITEMS_MAX: usize = 200;
/// Vertical padding of a row (CSS px, zoomed with the region) on top of the
/// line height.
const ROW_PAD: f32 = 6.0;

/// Builds or patches a `list`, `item` or `tabs`.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, _pass: Pass) {
	match node.kind() {
		Kind::List => render_list(cx, node, m),
		Kind::Item => render_item(cx, node, m),
		Kind::Tabs => render_tabs(cx, node, m),
		_ => {},
	}
}

/// After layout: a list keeps its selected item in view and mounts the rows
/// its virtual container wants; a `tabs` strip keeps its active tab in view.
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	match node.kind() {
		Kind::List => fit_list(cx, node, m),
		Kind::Tabs => reveal_tab(cx.ui, m),
		_ => {},
	}
}

fn fit_list(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let ls = m.state::<ListState>();
	// A smaller room can hide an unchanged selection. Reveal it once when
	// the budget tightens; ordinary wheel scrolling must not snap back.
	let rows = cx.st.popup_rows;
	if rows != ls.popup_rows {
		if rows.is_some_and(|n| ls.popup_rows.is_none_or(|old| n < old))
			&& ls.max.is_some()
			&& ls.selected.is_some()
			&& ls.dom.is_some_and(|d| {
				cx.ui
					.closest(d.scroller, ".sf-layer.sf-short-list [data-role='omp.autocomplete']")
					.is_some()
			}) {
			ls.reveal.clone_from(&ls.selected);
		}
		ls.popup_rows = rows;
	}
	if let Some(item) = ls.reveal.take() {
		scroll_to_item(cx, node.id(), ls, &item, RevealAt::Nearest);
	}
	// Rows this fit drew have no committed geometry yet: refit the list once
	// the host lays them out, when the next settle measures real heights
	// rather than placeholder ones.
	if refill(cx, ls) {
		cx.st.refit.push(node.id().to_owned());
	} else if !cx.ui.needs_flush() && ls.measure(cx.ui, cx.st.zoom) {
		refill(cx, ls);
	}
	m.fit = Some(ls.fit_when());
}

/// Scrolls list `node`'s own scroller so `item` shows at `at` (the view
/// calls this for `reveal` ops; the host scrolls the pane itself).
pub fn reveal(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, item: &str, at: RevealAt) {
	if node.kind() != Kind::List {
		return;
	}
	let ls = m.state::<ListState>();
	if scroll_to_item(cx, node.id(), ls, item, at) {
		refill(cx, ls);
	}
}

// ---------------------------------------------------------------- pure parts

/// The scroll offset that shows the span `top..top + h` in a view `view_h`
/// tall currently scrolled to `view_top`, aligned by `at` (unclamped).
pub fn reveal_offset(top: f32, h: f32, view_top: f32, view_h: f32, at: RevealAt) -> f32 {
	match at {
		RevealAt::Start => top,
		RevealAt::End => top + h - view_h,
		RevealAt::Nearest => {
			if top < view_top || h > view_h {
				top
			} else if top + h > view_top + view_h {
				top + h - view_h
			} else {
				view_top
			}
		},
	}
}

/// `c` folded for search to one char, keeping char indices aligned.
fn lower(c: char) -> char {
	stencil_i18n::search_lowercase(c).next().unwrap_or(c)
}

/// The char ranges of `label` to mark for `filter`: the first
/// case-insensitive occurrence of the whole query, else the kit's fuzzy
/// subsequence hits merged into runs; empty when nothing matches.
pub fn marks(label: &str, filter: &str) -> Vec<Range<usize>> {
	let q: Vec<char> = filter.trim().chars().map(lower).collect();
	if q.is_empty() {
		return Vec::new();
	}
	let t: Vec<char> = label.chars().map(lower).collect();
	if let Some(at) = t.windows(q.len()).position(|w| w == q.as_slice()) {
		return std::iter::once(at..at + q.len()).collect();
	}
	let Some(hit) = stencil_textbuf::fuzzy::fuzzy(filter.trim(), label) else {
		return Vec::new();
	};
	let mut out: Vec<Range<usize>> = Vec::new();
	for i in hit.hits {
		match out.last_mut() {
			Some(run) if run.end == i => run.end = i + 1,
			_ => out.push(i..i + 1),
		}
	}
	out
}

/// `spans` cut at the char ranges `marks` into runs, each flagged whether it
/// is marked; adjacent runs with the same flag are merged.
pub fn split_marks(spans: &[Span], marks: &[Range<usize>]) -> Vec<(bool, Vec<Span>)> {
	let mut out: Vec<(bool, Vec<Span>)> = Vec::new();
	let mut push = |marked: bool, span: &Span, bytes: Range<usize>| {
		let piece = Span {
			t:      span.t[bytes].to_owned(),
			s:      span.s.clone(),
			fx:     span.fx.clone(),
			href:   span.href.clone(),
			title:  span.title.clone(),
			cite:   Vec::new(),
			status: span.status.clone(),
		};
		match out.last_mut() {
			Some((m, run)) if *m == marked => run.push(piece),
			_ => out.push((marked, vec![piece])),
		}
	};
	let mut pos = 0;
	for span in spans {
		let mut run: Option<(bool, usize)> = None;
		for (b, _) in span.t.char_indices() {
			let marked = marks.iter().any(|r| r.contains(&pos));
			match run {
				Some((m, _)) if m == marked => {},
				Some((m, start)) => {
					push(m, span, start..b);
					run = Some((marked, b));
				},
				None => run = Some((marked, b)),
			}
			pos += 1;
		}
		if let Some((m, start)) = run {
			push(m, span, start..span.t.len());
		}
	}
	out
}

// ---------------------------------------------------------------- items

/// One item's content (props of an `item` node).
#[derive(Clone, Debug, Default, PartialEq)]
struct ItemData {
	/// `label` spans.
	label:    Vec<Span>,
	/// `detail` spans (dim, truncating).
	detail:   Vec<Span>,
	/// `value` spans (right).
	value:    Vec<Span>,
	/// `icon` name.
	icon:     Option<String>,
	/// `hint` key names.
	hint:     Vec<String>,
	/// Other opens a text field on the first tap, before its editor arrives.
	other:    bool,
	/// Inline action advertised by an omp ask choice's menu.
	note:     bool,
	/// `disabled`.
	disabled: bool,
	/// Known `tone`.
	tone:     Option<String>,
	/// Its part in a split list ([`split`]).
	part:     Part,
}

impl ItemData {
	/// Reads `node`'s item props.
	fn read(node: &Node) -> Self {
		let p = Props(node.props());
		let disabled = p.flag("disabled");
		Self {
			label: p.text("label"),
			detail: p.text("detail"),
			value: p.text("value"),
			icon: p.str("icon").map(str::to_owned),
			hint: p
				.arr("hint")
				.iter()
				.filter_map(Value::as_str)
				.map(str::to_owned)
				.collect(),
			other: !disabled
				&& match p.str("role") {
					Some("omp.ask.other" | "omp.ask.other.check") => true,
					Some("omp.ask.option" | "omp.ask.check") => node.id().ends_with("/other"),
					_ => false,
				},
			note: !disabled
				&& matches!(p.str("role"), Some("omp.ask.option" | "omp.ask.check"))
				&& p.obj("actions").is_some_and(|a| {
					a.arr("menu")
						.iter()
						.any(|entry| entry.as_str() == Some("note"))
				}),
			disabled,
			tone: p.tone().map(str::to_owned),
			part: Part::Row,
		}
	}
}

/// The parts of a drawn item row.
#[derive(Clone, Copy, Debug)]
struct ItemView {
	/// The row.
	el:     NodeId,
	/// Icon holder.
	ic:     NodeId,
	/// Label spans.
	label:  NodeId,
	/// Detail spans; also the flexible filler.
	detail: NodeId,
	/// Value spans.
	value:  NodeId,
	/// Keycaps.
	hint:   NodeId,
	/// Present only on a choice with an advertised note action.
	note:   Option<NodeId>,
	/// The item's children, in the label's place; built with the first.
	field:  Option<NodeId>,
}

impl ItemView {
	/// Builds the parts inside row `el`.
	fn build(ui: &mut UiDoc, el: NodeId) -> Self {
		let mut part = |class: &str| {
			let s = ui.create(Tag::Span);
			ui.add_class(s, class);
			ui.append(el, s);
			s
		};
		let (ic, label, detail, value, hint) = (
			part("sf-item-ic"),
			part("sf-item-label"),
			part("sf-item-detail"),
			part("sf-item-value"),
			part("sf-item-hint"),
		);
		ui.add_class(hint, "kbds");
		for hidden in [ic, value, hint] {
			ui.add_class(hidden, "sf-hidden");
		}
		Self { el, ic, label, detail, value, hint, note: None, field: None }
	}

	/// The holder of the item's children, after the label it stands in for.
	fn field(&mut self, ui: &mut UiDoc) -> NodeId {
		let (row, detail) = (self.el, self.detail);
		*self.field.get_or_insert_with(|| {
			let field = ui.create(Tag::Span);
			ui.add_class(field, "sf-item-field");
			ui.insert_before(row, field, Some(detail));
			field
		})
	}

	/// An editable note is the row's detail, not a second copy of it.
	fn draw_detail(&mut self, ui: &mut UiDoc, rc: &Rc<RefCell<State>>, data: &ItemData) {
		if !data.note {
			if let Some(button) = self.note.take() {
				ui.remove(button);
				ui.remove_class(self.el, "sf-note-row");
			}
			text::render(ui, self.detail, &data.detail);
			return;
		}
		let row = self.el;
		let button = *self.note.get_or_insert_with(|| {
			let button = ui.create(Tag::Button);
			ui.add_class(row, "sf-note-row");
			ui.add_class(button, "sf-item-note");
			ui.set_text(self.detail, "");
			ui.append(self.detail, button);
			view::on_doc(ui, rc, button, EventKind::Click, move |st, ui, e| {
				e.stop();
				if e.clicks > 1 {
					return;
				}
				// A virtual row is reused: take the id it represents *now*.
				let id = ui
					.attr(row, "data-item")
					.or_else(|| ui.attr(row, "data-id"))
					.and_then(|id| id.text())
					.expect("drawn list item")
					.into_owned();
				view::run_action(st, ui, &id, "note", e);
			});
			ui.on_event(button, EventKind::DblClick, |_, e| e.stop());
			button
		});
		let label = if data
			.detail
			.iter()
			.all(|s| s.t.trim().is_empty() && s.cite.is_empty())
		{
			let label = tr!("list.add_note");
			ui.set_text(button, &format!("＋ {label}"));
			label
		} else {
			text::render(ui, button, &data.detail);
			tr!("list.edit_note")
		};
		ui.set_attr(button, "aria-label", label.clone());
		ui.set_attr(button, "title", label);
	}

	/// Draws `new` (marked by `filter`), touching only what differs from
	/// `old` (the data and filter drawn last; `None` draws everything).
	fn draw(
		&mut self,
		ui: &mut UiDoc,
		rc: &Rc<RefCell<State>>,
		new: &ItemData,
		old: Option<(&ItemData, &str)>,
		filter: &str,
	) {
		if old.is_none_or(|(o, f)| o.label != new.label || f != filter) {
			draw_label(ui, self.label, &new.label, filter);
		}
		if old.is_none_or(|(o, _)| o.icon != new.icon) {
			let icon = new.icon.as_deref().and_then(icons::named);
			chips::set_icon(ui, self.ic, icon);
			files::mark_entry(ui, self.ic, icon);
			ui.toggle_class(self.ic, "sf-hidden", icon.is_none());
		}
		if old.is_none_or(|(o, _)| o.detail != new.detail || o.note != new.note) {
			self.draw_detail(ui, rc, new);
		}
		if old.is_none_or(|(o, _)| o.value != new.value) {
			text::render(ui, self.value, &new.value);
			ui.toggle_class(self.value, "sf-hidden", new.value.is_empty());
		}
		if old.is_none_or(|(o, _)| o.hint != new.hint) {
			if !new.hint.is_empty() || ui.component_state::<Kbds>(self.hint).is_some() {
				if ui.component_state::<Kbds>(self.hint).is_none() {
					ui.attach_component::<Kbds>(self.hint, Kbds::default());
				}
				ui.patch_component::<Kbds>(self.hint, Kbds::default().named_keys(&new.hint));
			}
			ui.toggle_class(self.hint, "sf-hidden", new.hint.is_empty());
		}
		if old.is_none_or(|(o, _)| o.other != new.other) {
			ui.toggle_class(self.el, "sf-types", new.other);
		}
		if old.is_none_or(|(o, _)| o.disabled != new.disabled) {
			ui.toggle_class(self.el, "off", new.disabled);
			set_attr_opt(ui, self.el, "aria-disabled", new.disabled.then_some("true"));
		}
		if old.is_none_or(|(o, _)| o.tone != new.tone) {
			set_attr_opt(ui, self.el, "data-tone", new.tone.as_deref());
		}
		if old.is_none_or(|(o, _)| o.part != new.part) {
			ui.toggle_class(self.el, "more", new.part == Part::More);
		}
	}
}

/// Sets or removes attribute `name`.
fn set_attr_opt(ui: &mut UiDoc, el: NodeId, name: &str, value: Option<&str>) {
	match value {
		Some(v) => ui.set_attr(el, name, v.to_owned()),
		None => ui.remove_attr(el, name),
	}
}

/// Replaces `el`'s children with label `spans`, the runs matching `filter`
/// wrapped in `mark.sf-mark`.
fn draw_label(ui: &mut UiDoc, el: NodeId, spans: &[Span], filter: &str) {
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	struct LabelPart(u64, usize);
	struct LabelSeq(u64);
	let ranges = marks(&text::plain(spans), filter);
	if ranges.is_empty() {
		ui.reconcile_children::<LabelPart, NodeId>(
			el,
			[],
			|_, _, _, _| unreachable!(),
			|_, _, _, _| {},
		);
		text::render(ui, el, spans);
		return;
	}
	text::render(ui, el, &[]);
	let seq = if let Some(s) = ui.state_mut::<LabelSeq>(el) {
		s.0 = s.0.wrapping_add(1);
		s.0
	} else {
		ui.set_state(el, LabelSeq(1));
		1
	};
	let staging = ui.create(Tag::Div);
	for (marked, run) in split_marks(spans, &ranges) {
		if marked {
			let mark = ui.create(Tag::Mark);
			ui.add_class(mark, "sf-mark");
			ui.append(staging, mark);
			text::append(ui, mark, &run);
		} else {
			text::append(ui, staging, &run);
		}
	}
	let kids = ui.children(staging).to_vec();
	for &k in &kids {
		ui.detach(k);
	}
	ui.remove(staging);
	ui.reconcile_children(
		el,
		kids
			.into_iter()
			.enumerate()
			.map(|(i, k)| (el, LabelPart(seq, i), k)),
		|doc, parent, _, &k| {
			doc.append(parent, k);
			k
		},
		|_, _, _, _| {},
	);
}

/// A drawn `item` node.
#[derive(Default)]
struct ItemState {
	/// Its parts, once built.
	view:      Option<ItemView>,
	/// The data drawn.
	data:      Option<ItemData>,
	/// The filter its label was marked with.
	filter:    String,
	/// The list it belongs to (events name it); `None` when standalone.
	list:      Option<String>,
	/// The node's own `actions.click` replaces `select`.
	own_click: bool,
	/// The node's own `actions.dblclick` replaces `activate`.
	own_dbl:   bool,
}

/// Builds or patches an `item` node.
fn render_item(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let doc = cx.surface.doc();
	let list = node
		.parent()
		.and_then(|p| doc.get(p))
		.filter(|n| n.kind() == Kind::List);
	let filter = list
		.and_then(|l| Props(l.props()).str("filter"))
		.unwrap_or("")
		.trim();
	let mut data = ItemData::read(node);
	if let Some(list) = list.filter(|l| split::is_split(Props(l.props()))) {
		data.part = split::part(doc, list, node);
	}
	let actions = Props(node.props()).obj("actions");
	let el = m.el;
	let is = m.state::<ItemState>();
	let fresh = is.view.is_none();
	let fill = fresh && list.is_some() && cx.env.phone && in_strip(doc, node);
	let ui = &mut *cx.ui;
	let view = is.view.get_or_insert_with(|| ItemView::build(ui, el));
	let old = is.data.as_ref().map(|d| (d, is.filter.as_str()));
	view.draw(ui, cx.rc, &data, old, filter);
	let label = view.label;
	let field = (!node.children().is_empty() || view.field.is_some()).then(|| view.field(ui));
	set_attr_opt(ui, el, "role", list.map(|_| "option"));
	if fresh && list.is_some() {
		ui.set_attr(el, "aria-selected", "false");
	}
	is.data = Some(data);
	filter.clone_into(&mut is.filter);
	is.list = list.map(|l| l.id().to_owned());
	is.own_click = actions.is_some_and(|a| a.str("click").is_some());
	is.own_dbl = actions.is_some_and(|a| a.str("dblclick").is_some());
	if fresh {
		for (kind, ev) in [(EventKind::Click, "select"), (EventKind::DblClick, "activate")] {
			let id = node.id().to_owned();
			cx.on(el, kind, move |st: &mut State, ui, e: &mut Event| {
				// A click on a link in the item opens it instead.
				if st.link_click(ui, e).is_some() {
					return;
				}
				let Some(ev) = tapped(st, ui, el, e, ev) else {
					e.stop();
					return;
				};
				item_event(st, e, &id, ev);
			});
		}
	}
	if let Some(field) = field {
		m.kids = cx.place_children(field, node.children());
		let editing = !m.kids.is_empty();
		cx.ui.toggle_class(label, "sf-hidden", editing);
		cx.ui.toggle_class(field, "sf-hidden", !editing);
	}
	if fill {
		fill_button(cx, el, node.id().to_owned());
	}
}

/// Whether `e`, on row element `row`, is a finger's on the phone in a
/// command block's lens or a `/` command strip, whose tap opens (runs) the
/// row (see the module docs).
fn tap_opens(st: &State, ui: &UiDoc, row: NodeId, e: &Event) -> bool {
	st.host.phone
		&& ui.direct(e.pointer)
		&& ui.inclusive_ancestors(row).any(|n| {
			let strip = ui.has_class(n, "ph-strip") && !ui.has_class(n, "ph-files");
			strip || ui.has_class(n, "sf-block")
		})
}

/// Whether item `node` is a row of an overlay at an editor's caret (omp's
/// `/` and `@` suggestions), which a phone shows as a strip over the
/// composer ([`super::phone_sheet`]).
fn in_strip(doc: &Document, node: &Node) -> bool {
	let mut at = node.parent().and_then(|p| doc.get(p));
	while let Some(n) = at {
		if n.kind() == Kind::Overlay {
			return Props(n.props())
				.obj("anchor")
				.is_some_and(|a| a.str("caret").is_some());
		}
		at = n.parent().and_then(|p| doc.get(p));
	}
	false
}

/// Ends phone strip row `row` (item node `id`) with its fill arrow: a tap
/// sends `select`, which puts the command in the prompt rather than running
/// it (the row's own tap). Shown on command rows only (`omp-phone.css`).
fn fill_button(cx: &mut Cx<'_>, row: NodeId, id: String) {
	let ui = &mut *cx.ui;
	let fill = ui.create(Tag::Button);
	ui.add_class(fill, "sf-item-fill");
	ui.add_class(fill, "tp-press");
	ui.set_attr(fill, "aria-label", tr!("list.fill"));
	ui.set_attr(fill, "title", tr!("list.fill"));
	chips::append_icon(ui, fill, Icon::ArrowDiag);
	ui.append(row, fill);
	cx.on(fill, EventKind::Click, move |st: &mut State, _ui, e: &mut Event| {
		e.stop();
		item_event(st, e, &id, "select");
	});
}

/// The event a row's `kind_ev` (`select` for a click, `activate` for a
/// double click) sends for `e` on row element `row`: a lone tap that opens
/// ([`tap_opens`]) sends `activate`, and the taps after it and the double
/// tap they make send nothing (`None`), so one double tap opens once.
fn tapped(
	st: &State,
	ui: &UiDoc,
	row: NodeId,
	e: &Event,
	kind_ev: &'static str,
) -> Option<&'static str> {
	if !tap_opens(st, ui, row, e) {
		return Some(kind_ev);
	}
	(kind_ev == "select" && e.clicks < 2).then_some("activate")
}

/// A click (`select`) or double click (`activate`) on item node `id`.
fn item_event(st: &mut State, e: &mut Event, id: &str, ev: &str) {
	let Some(is) = st.nodes.get(id).and_then(|m| m.get::<ItemState>()) else {
		return;
	};
	let own = if ev == "select" {
		is.own_click
	} else {
		is.own_dbl
	};
	if own || is.data.as_ref().is_some_and(|d| d.disabled) {
		return;
	}
	let list = is.list.clone().unwrap_or_else(|| id.to_owned());
	e.stop();
	st.event(json!({ "ev": ev, "id": list, "item": id }));
}

// ---------------------------------------------------------------- lists

/// The list's own elements.
#[derive(Clone, Copy, Debug)]
struct ListDom {
	/// Scrolls when `max` is set (`.max`).
	scroller: NodeId,
	/// Mounted item elements; virtual: the engine container of the rows.
	slot:     NodeId,
	/// The `empty` line.
	empty:    NodeId,
}

/// A cached item of a virtual list.
struct Row {
	/// Item node id.
	id:      String,
	/// The node version read.
	version: EpochId,
	/// Rich content is parsed only when this row enters the window.
	data:    Derived<ItemData>,
}

/// A mounted row element of a virtual list.
struct DrawnRow {
	/// Its parts.
	view:       ItemView,
	/// The generation drawn.
	generation: u64,
	/// Drawn as selected.
	sel:        bool,
}

/// A drawn `list`.
#[derive(Default)]
struct ListState {
	/// Elements, once built.
	dom:        Option<ListDom>,
	/// Virtualized.
	virt:       bool,
	/// The viewport or row limit currently applied to the scroller.
	max:        Option<Limit>,
	/// One line plus [`ROW_PAD`] (window px): the least row height.
	line_h:     f32,
	/// [`Self::line_h`] in the region's CSS px.
	line_css:   f32,
	/// Row height (window px): [`Self::line_h`], or the tallest row drawn
	/// when a stylesheet makes rows taller (virtual).
	row_h:      f32,
	/// Row height in the region's CSS px (its zoom makes it [`Self::row_h`]).
	row_css:    f32,
	/// `selected`.
	selected:   Option<String>,
	/// The element drawn selected (not virtual).
	sel_el:     Option<NodeId>,
	/// `filter`, trimmed.
	filter:     String,
	/// `empty` drawn.
	empty:      Vec<Span>,
	/// Virtual: the items and the revision of the list subtree they describe.
	rows:       Vec<Row>,
	rows_epoch: Option<EpochId>,
	/// Virtual: bumps when rows, filter or row height change (rows redraw).
	generation: u64,
	/// Virtual: the mounted rows, items `first..first + drawn.len()`.
	drawn:      Vec<DrawnRow>,
	/// Virtual: the first mounted item.
	first:      usize,
	/// Quick-popup budget at the last fit.
	popup_rows: Option<u8>,
	/// An item to bring into view in the next fit.
	reveal:     Option<String>,
	/// A split list's chevron and menu ([`split`]).
	more:       Option<split::More>,
}

impl ListState {
	/// When the list fits again: a virtual one whenever its rows' window moves.
	fn fit_when(&self) -> FitWhen {
		let items = self.dom.filter(|_| self.virt).map(|dom| dom.slot);
		FitWhen { items, ..FitWhen::default() }
	}

	/// Raises a virtual list's row height to its tallest drawn row (a
	/// stylesheet giving rows a second line), so rows never overlap; true
	/// when it changed.
	fn measure(&mut self, ui: &mut UiDoc, zoom: f32) -> bool {
		let Some(dom) = self.dom.filter(|_| self.virt) else {
			return false;
		};
		let tallest = self
			.drawn
			.iter()
			.map(|r| ui.box_size(r.view.el).h)
			.fold(0.0, f32::max);
		if tallest <= self.row_h + 0.5 {
			return false;
		}
		self.row_h = tallest;
		self.row_css = tallest / zoom;
		self.generation += 1;
		ui.set_uniform_items(
			dom.slot,
			stencil_ui::ItemSelection::Widget,
			self.rows.len(),
			self.row_h,
		);
		true
	}

	/// Re-reads only new row revisions. Edits that preserve order need no
	/// map rebuild; an unchanged subtree needs no walk at all.
	fn refresh_rows(&mut self, doc: &Document, node: &Node) -> bool {
		let epoch = doc.subtree_epoch(node);
		if self.rows_epoch == Some(epoch) {
			return false;
		}
		self.rows_epoch = Some(epoch);
		let ids = node.children();
		if self.rows.len() == ids.len() && self.rows.iter().zip(ids).all(|(r, id)| *r.id == **id) {
			let mut changed = false;
			for row in &mut self.rows {
				let next = doc.node_epoch(doc.get(&row.id).expect("indexed list child"));
				if row.version != next {
					row.version = next;
					changed = true;
				}
			}
			return changed;
		}
		let mut old: HashMap<String, Row> = self.rows.drain(..).map(|r| (r.id.clone(), r)).collect();
		self.rows = ids
			.iter()
			.filter_map(|id| {
				let n = doc.get(id)?;
				Some(match old.remove(&**id) {
					Some(mut r) => {
						r.version = doc.node_epoch(n);
						r
					},
					None => Row {
						id:      id.to_string(),
						version: doc.node_epoch(n),
						data:    Derived::default(),
					},
				})
			})
			.collect();
		true
	}

	/// Mounts the rows the slot's virtual container wants, in order,
	/// keeping rows that stay; true when the DOM changed.
	fn fill(&mut self, ui: &mut UiDoc, doc: &Document, rc: &Rc<RefCell<State>>) -> bool {
		let Some(dom) = self.dom else { return false };
		let wanted = ui.wanted_items(dom.slot);
		let mut changed = wanted != (self.first..self.first + self.drawn.len());
		if changed {
			let mut old: Vec<Option<DrawnRow>> = self.drawn.drain(..).map(Some).collect();
			let start = self.first;
			for i in wanted.clone() {
				let kept = i
					.checked_sub(start)
					.and_then(|k| old.get_mut(k))
					.and_then(Option::take);
				let row = kept.unwrap_or_else(|| {
					let el = ui.create(Tag::Div);
					for class in ["sf", "sf-item"] {
						ui.add_class(el, class);
					}
					ui.set_attr(el, "role", "option");
					ui.set_attr(el, "aria-selected", "false");
					DrawnRow {
						view:       ItemView::build(ui, el),
						generation: u64::MAX,
						sel:        false,
					}
				});
				// Appending in item order keeps the DOM order the item order.
				ui.append(dom.slot, row.view.el);
				self.drawn.push(row);
			}
			for row in old.into_iter().flatten() {
				ui.remove(row.view.el);
			}
			self.first = wanted.start;
			let els: Vec<NodeId> = self.drawn.iter().map(|r| r.view.el).collect();
			ui.set_mounted_items(dom.slot, wanted.start, &els);
		}
		for (k, row) in self.drawn.iter_mut().enumerate() {
			let Some(item) = self.rows.get_mut(self.first + k) else {
				continue;
			};
			let el = row.view.el;
			if row.generation != self.generation {
				ui.style(el).set(P::MinHeight, self.row_css);
				ui.set_attr(el, "data-item", item.id.clone());
				let node = doc.get(&item.id).expect("projected list child");
				let data = item
					.data
					.update(doc.node_epoch(node), |_| ItemData::read(node));
				row.view.draw(ui, rc, data, None, &self.filter);
				row.generation = self.generation;
				changed = true;
			}
			let sel = self.selected.as_deref() == Some(item.id.as_str());
			if sel != row.sel {
				row.sel = sel;
				ui.toggle_class(el, "sel", sel);
				ui.set_attr(el, "aria-selected", if sel { "true" } else { "false" });
				changed = true;
			}
		}
		changed
	}

	/// Removes the mounted rows.
	fn clear_rows(&mut self, ui: &mut UiDoc) {
		for row in self.drawn.drain(..) {
			ui.remove(row.view.el);
		}
		self.first = 0;
	}
}

/// `max` limits a list to a fraction of the window or a number of themed rows.
#[derive(Clone, Copy, PartialEq)]
enum Limit {
	Viewport(f64),
	Rows(f64),
}

impl Limit {
	fn parse(p: Props<'_>) -> Option<Self> {
		let positive = |n: &Value| n.as_f64().filter(|v| v.is_finite() && *v > 0.0);
		let max = p.get("max")?;
		match max.get("lines") {
			Some(lines) => positive(lines).map(Self::Rows),
			None => positive(max).map(Self::Viewport),
		}
	}
}

/// Builds or patches a `list` and places its items.
fn render_list(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let doc = cx.surface.doc();
	let p = Props(node.props());
	let el = m.el;
	let ids = node.children();
	let existing = m.state::<ListState>().dom;
	let dom = existing.unwrap_or_else(|| {
		let dom = build_list(cx, node, el);
		m.state::<ListState>().dom = Some(dom);
		dom
	});
	let ls = m.state::<ListState>();
	let ui = &mut *cx.ui;

	let line_css = cx.st.line_css().max(1.0) + ROW_PAD;
	let line_h = line_css * cx.st.zoom;
	if (line_css - ls.line_css).abs() > f32::EPSILON || (line_h - ls.line_h).abs() > f32::EPSILON {
		// Rows measure again ([`ListState::measure`]) from the new line.
		ls.line_css = line_css;
		ls.line_h = line_h;
		ls.row_css = line_css;
		ls.row_h = line_h;
		ls.generation += 1;
	}
	let max = Limit::parse(p);
	if ls.max != max {
		ui.toggle_class(dom.scroller, "max", max.is_some());
		let mut style = ui.style(dom.scroller);
		match max {
			Some(Limit::Viewport(fraction)) => {
				#[expect(clippy::cast_possible_truncation, reason = "a CSS viewport percentage")]
				let height = Length::Vh((fraction * 100.0) as f32);
				style.clear_var("--sf-max-rows").set(P::MaxHeight, height);
			},
			Some(Limit::Rows(rows)) => {
				style.clear(P::MaxHeight).var("--sf-max-rows", rows);
			},
			None => {
				style.clear(P::MaxHeight).clear_var("--sf-max-rows");
			},
		}
		ls.max = max;
	}
	let filter = p.str("filter").unwrap_or("").trim();
	let refilter = ls.filter != filter;
	if refilter {
		filter.clone_into(&mut ls.filter);
		ls.generation += 1;
	}
	let empty = p.text("empty");
	if ls.empty != empty {
		text::render(ui, dom.empty, &empty);
		ls.empty = empty;
	}
	ui.toggle_class(dom.empty, "sf-hidden", !ids.is_empty() || ls.empty.is_empty());
	ui.toggle_class(dom.scroller, "sf-hidden", ids.is_empty());
	let selected = p.str("selected");
	if ls.selected.as_deref() != selected {
		ls.selected = selected.map(str::to_owned);
		ls.reveal = ls.selected.clone();
	}

	// Only `item` rows can be drawn from item data: a long list of other
	// kinds (headings, links, `el` rows) stays mounted.
	let virt = p.flag("virtual")
		|| (ids.len() > NODE_ITEMS_MAX
			&& ids
				.iter()
				.all(|id| doc.get(id).is_none_or(|n| n.kind() == Kind::Item)));
	if virt != ls.virt {
		ls.virt = virt;
		ui.toggle_class(el, "virtual", virt);
		ls.sel_el = None;
		if !virt {
			ls.clear_rows(ui);
			ls.rows.clear();
			ls.rows_epoch = None;
			ui.clear_items(dom.slot);
		}
	}
	if virt {
		// Item elements mounted before the list went virtual leave the slot;
		// the drawn rows in it are the virtual container's and stay.
		if !m.kids.is_empty() {
			m.kids = cx.place_children(dom.slot, &[] as &[&str]);
		}
		let ls = m.state::<ListState>();
		if ls.refresh_rows(doc, node) {
			ls.generation += 1;
		}
		cx.ui
			.set_uniform_items(dom.slot, stencil_ui::ItemSelection::Widget, ls.rows.len(), ls.row_h);
		cx.st.track_items(dom.slot);
	} else {
		let kids = cx.place_children(dom.slot, ids);
		let ls = m.state::<ListState>();
		if refilter {
			for kid in &kids {
				let Some(is) = cx
					.st
					.nodes
					.get_mut(kid)
					.and_then(|k| k.state.as_mut())
					.and_then(|s| s.downcast_mut::<ItemState>())
				else {
					continue;
				};
				if let (Some(view), Some(data)) = (is.view, &is.data)
					&& is.filter != ls.filter
				{
					draw_label(cx.ui, view.label, &data.label, &ls.filter);
					is.filter.clone_from(&ls.filter);
				}
			}
		}
		let sel_el = ls
			.selected
			.as_deref()
			.filter(|s| kids.iter().any(|k| k == s))
			.and_then(|s| cx.st.nodes.get(s))
			.map(|k| k.el);
		if sel_el != ls.sel_el {
			if let Some(old) = ls.sel_el.filter(|&e| cx.ui.contains(e)) {
				cx.ui.remove_class(old, "sel");
				cx.ui.set_attr(old, "aria-selected", "false");
			}
			if let Some(new) = sel_el {
				cx.ui.add_class(new, "sel");
				cx.ui.set_attr(new, "aria-selected", "true");
			}
			ls.sel_el = sel_el;
		}
		let (lead, variants) = if split::is_split(p) {
			let lead = kids.first().and_then(|k| cx.st.nodes.get(k)).map(|k| k.el);
			let variants = kids
				.iter()
				.filter_map(|k| doc.get(k))
				.filter(|n| split::part(doc, node, n) == split::Part::More)
				.map(|n| (n.id().to_owned(), text::plain(&Props(n.props()).text("label"))))
				.collect();
			(lead, variants)
		} else {
			(None, Vec::new())
		};
		let selected = ls.selected.clone();
		split::draw(cx, node, &mut ls.more, lead, variants, selected.as_deref());
		m.kids = kids;
	}
	let ls = m.state::<ListState>();
	m.fit = Some(ls.fit_when());
}

/// Builds a list's elements and handlers inside `el`.
fn build_list(cx: &mut Cx<'_>, node: &Node, el: NodeId) -> ListDom {
	let ui = &mut *cx.ui;
	let mut div = |parent: NodeId, class: &str| {
		let d = ui.create(Tag::Div);
		ui.add_class(d, class);
		ui.append(parent, d);
		d
	};
	let scroller = div(el, "sf-list-scroll");
	let slot = div(scroller, "sf-list-slot");
	let empty = div(el, "sf-list-empty");
	ui.set_attr(el, "role", "listbox");
	let list = node.id().to_owned();
	// Virtual rows carry `data-item`; item nodes handle their own clicks.
	for (kind, ev) in [(EventKind::Click, "select"), (EventKind::DblClick, "activate")] {
		let list = list.clone();
		cx.on(slot, kind, move |st: &mut State, ui, e: &mut Event| {
			let row = ui
				.inclusive_ancestors(e.target)
				.take_while(|&n| n != slot)
				.find(|&n| ui.attr(n, "data-item").is_some());
			let Some(row) = row else { return };
			if ui.has_class(row, "off") {
				return;
			}
			let Some(ev) = tapped(st, ui, row, e, ev) else {
				e.stop();
				return;
			};
			let Some(item) = ui
				.attr(row, "data-item")
				.and_then(|v| v.text())
				.map(|v| v.into_owned())
			else {
				return;
			};
			e.stop();
			st.event(json!({ "ev": ev, "id": list, "item": item }));
		});
	}
	ListDom { scroller, slot, empty }
}

/// Scrolls `ls`'s own scroller so `item` shows at `at`; false when the list
/// does not scroll itself or does not show `item`.
fn scroll_to_item(cx: &mut Cx<'_>, id: &str, ls: &mut ListState, item: &str, at: RevealAt) -> bool {
	let Some(dom) = ls.dom.filter(|_| ls.max.is_some()) else {
		return false;
	};
	// A row this fit drew has no committed layout yet: bring the item into
	// view once it lands, when the batch refits this list.
	if cx.ui.needs_flush() {
		ls.reveal = Some(item.to_owned());
		cx.st.refit.push(id.to_owned());
		return false;
	}
	let ui = &mut *cx.ui;
	let nodes = &cx.st.nodes;
	let span = if ls.virt {
		ls.rows
			.iter()
			.position(|r| r.id == item)
			.map(|i| (ui.offset_in(dom.slot, dom.scroller)[1] + ui.item_top(dom.slot, i), ls.row_h))
	} else {
		nodes
			.get(item)
			.map(|k| k.el)
			.filter(|&el| ui.contains(el) && ui.parent(el) == Some(dom.slot))
			.map(|el| (ui.offset_in(el, dom.scroller)[1], ui.box_size(el).h))
	};
	let Some((top, h)) = span else { return false };
	let (left, current) = {
		let s = ui.node(dom.scroller).scroll;
		(s.x, s.y)
	};
	let view_h = ui.client_size(dom.scroller).h;
	let y = reveal_offset(top, h, current, view_h, at);
	ui.scroll_to(dom.scroller, left, y, ScrollBehavior::Instant);
	true
}

/// Mounts the rows a virtual list's container wants (as of the last
/// layout); true when it drew any.
fn refill(cx: &mut Cx<'_>, ls: &mut ListState) -> bool {
	if !ls.virt || !ls.fill(cx.ui, cx.surface.doc(), cx.rc) {
		return false;
	}
	cx.st.dirty = true;
	true
}

// ---------------------------------------------------------------- tabs

/// What a `tabs` strip keeps: the kit list's root, each tab's button with
/// the label spans drawn into it, and the active id (to keep it in view).
#[derive(Default)]
struct TabsState {
	mounted:  bool,
	/// Each tab's label slot, in order, with the spans drawn into it.
	tabs:     Vec<(NodeId, Vec<Span>)>,
	/// The active tab's whole box (including its close button) and index.
	active:   Option<(NodeId, usize)>,
	revealed: Option<(NodeId, usize, f32)>,
}

/// Builds or patches a `tabs` strip on the kit's retained [`Tabs`]: the
/// list, its roving focus, its selection and its `select` action are kit's;
/// the surface keeps its `sf-tabs`/`sf-tab` skin, draws the label spans (the
/// kit label is plain text) and turns the kit's [`TabsAction::Select`] into
/// the `select` event.
fn render_tabs(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let p = Props(node.props());
	let (tabs, items): (Vec<_>, Vec<_>) = p
		.arr("items")
		.iter()
		.filter_map(|item| {
			let item = Props(item.as_object()?);
			let id = item.str("id")?;
			let label = item.text("label");
			let mut tab = Tab::new(id, text::plain(&label)).label_slot();
			if let Some(icon) = item.str("icon").and_then(icons::named) {
				tab = tab.icon(icon);
			}
			if let Some(badge) = item.str("badge") {
				tab = tab.badge(badge);
			}
			if item.str("close").is_some() {
				tab = tab.closable();
			}
			Some((tab, (item, label)))
		})
		.unzip();
	let active = p.str("active").unwrap_or_default();
	let seg = p.str("variant") == Some("segmented");
	let root = m.el;
	if !m.state::<TabsState>().mounted {
		let id = node.id().to_owned();
		Tabs::<()>::attach(cx.ui, root, p.str("aria").unwrap_or_default());
		// The role may change while the strip stays.
		stencil_kit::scroll::wheel_sideways(cx.ui, root, |ui, strip| {
			ui.attr(strip, "data-role")
				.and_then(|role| role.text())
				.as_deref()
				== Some("omp.jobs.tabs")
		});
		cx.ui
			.attach_component::<Tabs<()>>(root, stencil_kit::TabsState::default());
		cx.on_action::<TabsAction>(root, move |st, _ui, action| {
			let event = match action {
				TabsAction::Select(item) => json!({ "ev": "select", "id": id, "item": item }),
				TabsAction::Close(item) => {
					json!({ "ev": "action", "id": id, "act": "close-tab", "value": item })
				},
			};
			st.event(event);
			true
		});
		m.state::<TabsState>().mounted = true;
	}
	cx.ui.patch_component::<Tabs<()>>(
		root,
		Tabs::<()>::default()
			.bare(true)
			.tabs(tabs)
			.selected(active)
			.label(p.str("aria").unwrap_or_default())
			.class("sf-tabs")
			.tab_class("sf-tab"),
	);
	let ui = &mut *cx.ui;
	let ts = m.state::<TabsState>();
	// `seg` sits on the node, which is the kit root holding the tabs (what
	// the surface's sheets and programs target).
	ui.toggle_class(root, "seg", seg);
	// Closable tabs have a wrapper so the two buttons remain siblings.
	let tops = ui.children(root).to_vec();
	ts.tabs.truncate(items.len());
	ts.active = None;
	for (i, (top, (item, label))) in tops.into_iter().zip(items).enumerate() {
		let (button, close) = if ui.has_class(top, "kit-tab-item") {
			let &[button, close] = ui.children(top) else {
				continue;
			};
			(button, Some(close))
		} else {
			(top, None)
		};
		// The kit mounts a tab's icon itself: a logo keeps the viewBox size it
		// mounted with until the strip's icon slot fits it.
		let icons: Vec<NodeId> = ui
			.children(button)
			.iter()
			.copied()
			.filter(|&c| ui.attr(c, "part").and_then(|v| v.text()).as_deref() == Some("icon"))
			.collect();
		for icon in icons {
			chips::fit_icon(ui, icon);
		}
		let Some(slot) = ui
			.children(button)
			.iter()
			.copied()
			.find(|&n| ui.has_class(n, "kit-tab-label"))
		else {
			continue;
		};
		if ts.tabs.len() <= i {
			ts.tabs.push((slot, Vec::new()));
		}
		let (drawn_slot, drawn) = &mut ts.tabs[i];
		if *drawn_slot != slot {
			*drawn_slot = slot;
			drawn.clear();
		}
		let tab_id = item.str("id");
		set_attr_opt(ui, button, "data-tab", tab_id);
		set_attr_opt(ui, button, "data-tone", item.str("tone"));
		set_attr_opt(ui, button, "title", item.str("title"));
		set_attr_opt(ui, button, "aria-label", item.str("aria"));
		if let Some(close) = close {
			set_attr_opt(ui, close, "aria-label", item.str("close"));
			set_attr_opt(ui, close, "title", item.str("close"));
		}
		if tab_id == Some(active) {
			ts.active = Some((top, i));
		}
		if *drawn != label {
			text::render(ui, slot, &label);
			*drawn = label;
		}
	}
	// What the strip shows changed, or the region's width will: the active tab
	// stays in view ([`reveal_tab`]).
	m.fit = Some(FitWhen { resize: true, box_size: true, ..FitWhen::default() });
}

/// Reveals the selection without fighting sideways scrolling as labels update.
fn reveal_tab(ui: &mut UiDoc, m: &mut Mounted) {
	let strip = m.el;
	let ts = m.state::<TabsState>();
	let Some((tab, index)) = ts.active else {
		ts.revealed = None;
		return;
	};
	let view = ui.client_size(strip).w;
	let max = ui.max_scroll(strip)[0];
	if max <= 0.0 || !ui.user_scrollable(strip)[0] {
		ts.revealed = None;
		return;
	}
	let visible = (tab, index, view);
	if ts.revealed.replace(visible) == Some(visible) {
		return;
	}
	let node = ui.node(strip);
	let (current, top) = {
		let s = node.scroll;
		(s.x, s.y)
	};
	let style = &node.style().computed;
	let [before, after] = [P::ScrollPaddingLeft, P::ScrollPaddingRight].map(|p| style.px(p, view));
	// The tab's box in the strip's scroll coordinates, grown by the padding.
	let start = ui.offset_in(tab, strip)[0] - node.layout().border.left - before;
	let width = ui.box_size(tab).w + before + after;
	let at = reveal_offset(start, width, current, view, RevealAt::Nearest).clamp(0.0, max);
	if (at - current).abs() > 0.5 {
		ui.scroll_to(strip, at, top, ScrollBehavior::Instant);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// `marks` as `(start, end)` pairs.
	fn runs(label: &str, filter: &str) -> Vec<(usize, usize)> {
		marks(label, filter)
			.into_iter()
			.map(|r| (r.start, r.end))
			.collect()
	}

	#[test]
	fn turkish_marks_take_the_first_occurrence_in_any_case() {
		stencil_i18n::with_locale(stencil_i18n::Locale::parse("tr").unwrap(), || {
			assert_eq!(runs("aışık ışık", "IŞIK"), [(1, 5)]);
		});
	}

	#[test]
	fn marks_prefer_a_contiguous_match_then_fuzzy_runs() {
		assert_eq!(runs("Session Lifecycle", "LIFE"), [(8, 12)]);
		assert_eq!(runs("session-lifecycle", "sl"), [(0, 1), (8, 9)]);
		assert_eq!(runs("abcdef", "abd"), [(0, 2), (3, 4)]);
		assert!(marks("abc", "zz").is_empty());
		assert!(marks("abc", "  ").is_empty());
	}

	#[test]
	fn split_marks_cuts_across_spans_and_keeps_styles() {
		let spans =
			[Span::plain("foo"), Span { t: "bar".into(), s: "accent".into(), ..Span::default() }];
		let cut = split_marks(&spans, &[Range { start: 2, end: 4 }]);
		let texts: Vec<(bool, Vec<(&str, &str)>)> = cut
			.iter()
			.map(|(m, r)| (*m, r.iter().map(|s| (s.t.as_str(), s.s.as_str())).collect()))
			.collect();
		assert_eq!(texts, [
			(false, vec![("fo", "")]),
			(true, vec![("o", ""), ("b", "accent")]),
			(false, vec![("ar", "accent")]),
		]);
	}

	#[test]
	fn reveal_offset_aligns_and_scrolls_least_for_nearest() {
		// View 100 px tall at 200.
		assert!((reveal_offset(250.0, 20.0, 200.0, 100.0, RevealAt::Nearest) - 200.0).abs() < 1e-6);
		assert!((reveal_offset(150.0, 20.0, 200.0, 100.0, RevealAt::Nearest) - 150.0).abs() < 1e-6);
		assert!((reveal_offset(300.0, 20.0, 200.0, 100.0, RevealAt::Nearest) - 220.0).abs() < 1e-6);
		assert!((reveal_offset(300.0, 20.0, 200.0, 100.0, RevealAt::Start) - 300.0).abs() < 1e-6);
		assert!((reveal_offset(300.0, 20.0, 200.0, 100.0, RevealAt::End) - 220.0).abs() < 1e-6);
	}
}
