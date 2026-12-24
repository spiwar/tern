//! Drawing the picker from its props: the render pass and its section painters.

use std::{cell::RefCell, rc::Rc};

use stencil_i18n::tr;
use stencil_kit::{Tab, Tabs, TabsAction};

use super::*;
use crate::kinds::editor;

/// Puts the selection bar on the selected row, or hides it. The row's top
/// is only known once the rows are laid out, so the fit after layout places
/// it again ([`super::fit::fit`]): a list mounted with its selection deep
/// down must not show the bar where the unlaid rows put it.
pub(super) fn place_selbar(ui: &mut Document, dom: Dom, ps: &mut PickerState, zoom: f32) {
	if let Some(i) = ps.selected_index() {
		let (y, h) = (ui.item_top(dom.rows, i) / ps.kz(zoom), ps.entry_h(i));
		if ps.selbar_at == Some((y, h)) {
			return;
		}
		ps.selbar_at = Some((y, h));
		ui.remove_class(dom.selbar, "sf-hidden");
		ui.style(dom.selbar)
			.set(P::Transform, Transform::translate_y(y))
			.set(P::Height, h);
		set_attr_opt(
			ui,
			dom.rows,
			"aria-activedescendant",
			ps.selected.as_deref().map(|s| format!("pk-{s}")).as_deref(),
		);
	} else if !ui.has_class(dom.selbar, "sf-hidden") {
		ui.add_class(dom.selbar, "sf-hidden");
		ui.remove_attr(dom.rows, "aria-activedescendant");
	}
}

// ---------------------------------------------------------------- render

/// Whether prop `key` differs from what was drawn (and records it).
fn changed(drawn: &mut HashMap<&'static str, Value>, key: &'static str, v: &Value) -> bool {
	if drawn.get(key) == Some(v) {
		return false;
	}
	drawn.insert(key, v.clone());
	true
}

/// The search line's mounted nodes ([`draw_search`]): the query before the
/// caret, the caret, then the query after it — or, an empty query, the
/// placeholder. They are patched in place across a changed query, caret or
/// placeholder, so the field's element, its caret and the bar's completion
/// ([`super::bar::Bar::complete`]) survive; only a node the new shape lacks
/// is dropped, one it needs mounted.
#[derive(Default)]
pub(super) struct SearchLine {
	/// The query before the caret, or whole while it is selected (`all`,
	/// `.q.sel`).
	before: Option<NodeId>,
	/// The caret, absent while the query is selected whole.
	caret:  Option<NodeId>,
	/// The query after the caret (`.q`), else the placeholder (`.ph`).
	after:  Option<NodeId>,
}

/// Draws the query `q` into the search line `dom.search`: split around its
/// caret (`cursor`, a UTF-16 offset; else at the end), or, an empty query, the
/// caret and the placeholder `ph`; the whole query as one selection (`all`,
/// no caret). The line's nodes are kept across a changed query, caret or
/// placeholder ([`SearchLine`]), so the field survives.
pub(super) fn draw_search(
	ui: &mut Document,
	dom: Dom,
	ps: &mut PickerState,
	q: &str,
	cursor: Option<usize>,
	all: bool,
	ph: &str,
) {
	let at = cursor
		.map_or(q.len(), |c| editor::utf16_to_byte(q, c))
		.min(q.len());
	// An empty query draws the placeholder in the after span; `all` the whole
	// query in the before span with no caret.
	let (before, after, after_ph) = if all {
		(q, "", false)
	} else if q.is_empty() {
		("", ph, true)
	} else {
		let (b, a) = q.split_at(at);
		(b, a, false)
	};
	// The bar's completion lives at the line's end and stays after our spans.
	let ghost = ui
		.children(dom.search)
		.iter()
		.copied()
		.find(|&c| ui.has_class(c, "pk-sb-gh"));
	match (before.is_empty(), ps.search_line.before) {
		(false, Some(n)) => {
			ui.set_text(n, before);
			ui.toggle_class(n, "sel", all);
		},
		(false, None) => {
			let n = el(ui, dom.search, Tag::Span, "q");
			ui.append_text(n, before);
			ui.toggle_class(n, "sel", all);
			let at = ps.search_line.caret.or(ps.search_line.after).or(ghost);
			ui.insert_before(dom.search, n, at);
			ps.search_line.before = Some(n);
		},
		(true, Some(n)) => {
			ui.remove(n);
			ps.search_line.before = None;
		},
		(true, None) => {},
	}
	match (!all, ps.search_line.caret) {
		(true, None) => {
			let n = el(ui, dom.search, Tag::Span, "caret");
			let at = ps.search_line.after.or(ghost);
			ui.insert_before(dom.search, n, at);
			ps.search_line.caret = Some(n);
		},
		(false, Some(n)) => {
			ui.remove(n);
			ps.search_line.caret = None;
		},
		_ => {},
	}
	match (after.is_empty(), ps.search_line.after) {
		(false, Some(n)) => {
			ui.toggle_class(n, "ph", after_ph);
			ui.toggle_class(n, "q", !after_ph);
			ui.set_text(n, after);
		},
		(false, None) => {
			let n = el(ui, dom.search, Tag::Span, if after_ph { "ph" } else { "q" });
			ui.append_text(n, after);
			ui.insert_before(dom.search, n, ghost);
			ps.search_line.after = Some(n);
		},
		(true, Some(n)) => {
			ui.remove(n);
			ps.search_line.after = None;
		},
		(true, None) => {},
	}
}

/// The confirm strip's content: its trash mark, its text and its two buttons.
/// Its keys show in their tooltips (the keycaps are hidden, as on the bar's
/// buttons).
fn draw_confirm(ui: &mut Document, dom: Dom, c: Props<'_>) {
	let host = dom.confirm;
	let label = c
		.str("label")
		.map_or_else(|| tr!("picker_render.delete"), std::borrow::Cow::Borrowed);
	let nodes = view::keyed_rows(
		ui,
		host,
		["icon", "text", "yes", "no"].map(|part| (part, part)),
		|ui, &part| match part {
			"icon" => chips::append_icon(ui, host, Icon::Trash),
			"text" => el(ui, host, Tag::Span, "pk-ct"),
			_ => {
				let yes = part == "yes";
				let b = el(ui, host, Tag::Button, if yes { "pk-btn danger" } else { "pk-btn" });
				ui.set_attr(b, "data-pk", "act");
				if yes {
					ui.append_text(b, &label);
				} else {
					ui.append_text(b, &tr!("picker_render.keep"));
				}
				keycaps(ui, b, &[if yes { "enter" } else { "esc" }.to_owned()]);
				b
			},
		},
	);
	for (node, part) in nodes {
		match part {
			"text" => text::render(ui, node, &c.text("text")),
			"yes" => {
				ui.set_attr(node, "data-v", c.str("act").unwrap_or("confirm").to_owned());
				ui.set_attr(node, "title", format!("{label}  {}", keys_title(&["enter".to_owned()])));
				ui.set_text(ui.children(node)[0], &label);
			},
			"no" => {
				ui.set_attr(node, "data-v", "cancel");
				ui.set_attr(
					node,
					"title",
					tr!("picker_render.keep_shortcut", keys = keys_title(&["esc".to_owned()])),
				);
			},
			_ => {},
		}
	}
}

/// The range (UTF-16 offsets) of the anchor editor's text the query is
/// typed as (`anchor.query`: `[from, to]`).
fn anchor_query(anchor: Option<&Value>) -> Option<(usize, usize)> {
	let range = anchor?.as_object()?.get("query")?.as_array()?;
	let at = |i: usize| usize::try_from(range.get(i)?.as_u64()?).ok();
	let (from, to) = (at(0)?, at(1)?);
	(from <= to).then_some((from, to))
}

/// Stops the rows' `elapsed` timers as the picker's element goes, and
/// gives its anchor editor the text its bar showed back.
pub fn unmount(ui: &mut Document, st: &mut State, m: &Mounted) {
	let Some(ps) = m.get::<PickerState>() else {
		return;
	};
	if ps.elides {
		view::elide(ui, st, None);
	}
	for (&key, row) in &ps.rows {
		stop_timers(&mut st.clocks.timers, &ps.id, key, row.timed);
	}
	if let Some(ph) = &ps.phone {
		picker_phone::unmount(st, &ps.id, ph);
	}
}

/// Whether `m` was built for the other device mode: its phone sheet (or
/// touch bar) on a desktop host, or the desktop's frame on a phone (an
/// iPhone turned to landscape leaves the phone shell). The walk remounts
/// it, since the phone parts are built into the frame once.
pub fn built_for_other_device(m: &Mounted, phone: bool) -> bool {
	m.get::<PickerState>()
		.is_some_and(|ps| ps.dom.is_some() && (ps.phone.is_some() || ps.tap) != phone)
}

/// Builds or patches a picker.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, _pass: Pass) {
	let root = m.el;
	let dom = if let Some(dom) = m.get::<PickerState>().and_then(|ps| ps.dom) {
		dom
	} else {
		let dom = build(cx, node, root);
		let tap = cx.env.phone && touch_bar(Props(node.props()));
		cx.ui.toggle_class(root, "pk-tap", tap);
		let phone = (cx.env.phone && !tap).then(|| {
			picker_phone::build(cx, node.id(), picker_phone::Frame {
				root,
				dim: dom.dim,
				sheet: dom.sheet,
				title: dom.title,
				search: dom.search,
				esc: dom.esc,
				bar: dom.bar,
			})
		});
		let level = picker_level::mount(cx, dom.sheet, dom.bar, node.id());
		let ps = m.state::<PickerState>();
		ps.dom = Some(dom);
		ps.phone = phone;
		ps.tap = tap;
		ps.level = Some(level);
		node.id().clone_into(&mut ps.id);
		dom
	};
	m.slot = Some(dom.pv_slot);
	// Every size the fit reads (the sheet's, bar's and list's widths)
	// follows the node's box: a pane only growing taller changes no
	// region's width. The rows the engine wants mount in every fit pass.
	m.fit = Some(FitWhen { box_size: true, always: true, ..FitWhen::default() });
	cx.st.track_items(dom.rows);
	cx.ui
		.toggle_class(dom.pv_empty, "sf-hidden", !node.children().is_empty());
	let p = Props(node.props());
	let rc = Rc::clone(cx.rc);
	let ui = &mut *cx.ui;
	// `title` is the sheet's heading here, not the common tooltip.
	ui.remove_attr(root, "title");
	let ps = m.state::<PickerState>();
	let null = Value::Null;
	let get = |k: &str| p.get(k).unwrap_or(&null);

	// Frame classes.
	let size = p
		.str("size")
		.filter(|s| matches!(*s, "md" | "lg" | "screen"))
		.unwrap_or("lg");
	for s in ["md", "lg", "screen"] {
		ui.toggle_class(root, &format!("sz-{s}"), s == size);
	}
	let layout = Layout::parse(p.str("layout"));
	for l in Layout::ALL {
		ui.toggle_class(root, &format!("lay-{}", l.class()), l == layout);
	}
	let modeless = p.get("modal") == Some(&Value::Bool(false));
	ps.modeless = modeless;
	ps.select_only = cx.env.phone && p.str("tap") == Some("select");
	ui.toggle_class(root, "pk-inline", modeless);
	for results in [dom.rows, dom.tiles] {
		ui.set_attr(results, "data-preserve-focus", modeless);
	}
	ui.toggle_class(dom.dim, "sf-hidden", size == "screen" || modeless);
	if modeless {
		ui.remove_attr(dom.sheet, "aria-modal");
	} else {
		ui.set_attr(dom.sheet, "aria-modal", "true");
	}
	// Search in the list (`search: "list"`): the head row goes, the search
	// leads the column heads' row and the head actions top the scopes.
	// Snug rows (`density: "snug"`): shorter rows and group headers, tighter
	// rail and level (`.snug`).
	let snug = p.str("density") == Some("snug") && ps.phone.is_none() && !ps.tap;
	if snug != ps.snug {
		ps.snug = snug;
		ui.toggle_class(root, "snug", snug);
		ps.drawn.remove("order");
		let parts = ui.children(dom.sheet).to_vec();
		for part in parts {
			if snug {
				ui.style(part).set(P::Zoom, SNUG_SCALE);
			} else {
				ui.style(part).clear(P::Zoom);
			}
		}
	}
	let search_none = p.str("search") == Some("none") && ps.phone.is_none();
	ui.toggle_class(root, "sq-none", search_none);
	let inline = p.str("search") == Some("list") && ps.phone.is_none();
	if inline != ps.inline {
		ps.inline = inline;
		ui.toggle_class(root, "sq-list", inline);
		ps.homed = false;
		// The rows redraw their group heads with or without the columns',
		// and the icon becomes the search's glyph.
		ps.drawn.remove("columns");
		ps.drawn.remove("order");
		ps.drawn.remove("head");
	}
	// The fit places a sheet rising from the composer (`.at-composer` once
	// it found one).
	let anchor = p.get("anchor");
	let anchor_caret = anchor
		.and_then(Value::as_object)
		.and_then(|o| o.get("caret"))
		.and_then(Value::as_str)
		.map(str::to_owned);
	ps.at_composer = (anchor.and_then(Value::as_str) == Some("composer") || anchor_caret.is_some())
		&& ps.phone.is_none();
	ps.anchor_caret = if ps.at_composer { anchor_caret } else { None };
	if !ps.at_composer && ps.placed.take().is_some() {
		ui.remove_class(root, "at-composer");
		ui.remove_class(root, "drop");
		ui.remove_class(root, "moored");
	}
	// The preview: beside the list, under it, none, or (`aside`) a card of
	// its own beside an anchored md sheet, which a sheet without an anchor
	// draws as `side` and a phone not at all.
	let default_pv = if size == "md" { "none" } else { "side" };
	let preview = match p
		.str("preview")
		.filter(|s| matches!(*s, "side" | "below" | "none" | "aside"))
		.unwrap_or(default_pv)
	{
		"aside" if ps.phone.is_some() => "none",
		"aside" if !(ps.at_composer && size == "md") => "side",
		pv => pv,
	};
	for pv in ["side", "below", "none", "aside"] {
		ui.toggle_class(root, &format!("pv-{pv}"), pv == preview);
	}
	ps.pv_side = preview == "side";
	ui.toggle_class(dom.pv, "sf-hidden", preview == "none");
	// The aside card is the sheet's sibling, as the scope bar is: out of the
	// sheet's clip and glass, over the backdrop.
	let aside = preview == "aside";
	if aside != ps.aside {
		ps.aside = aside;
		ui.append(if aside { root } else { dom.center }, dom.pv);
		ps.aside_at = None;
		ui.remove_class(root, "aside-off");
	}
	// The search and scopes in a bar beside the sheet (`search: "bar"`),
	// which only an anchored sheet has a side for.
	let barred = p.str("search") == Some("bar") && ps.at_composer;
	if barred != ps.barred {
		ps.barred = barred;
		ui.toggle_class(root, "sq-bar", barred);
		ps.homed = false;
		ps.drawn.remove("bar");
	}
	// A list reading up from its bar (`flow: "up"`): the first entry sits by
	// the bar, at the bottom, and the sheet always rises.
	let up = barred && p.str("flow") == Some("up");
	if up != ps.up {
		ps.up = up;
		ui.toggle_class(root, "flow-up", up);
		ps.drawn.remove("order");
	}
	// The bar is where the query is typed (`anchor.query`): its anchor
	// editor leaves that part of its text, and its caret, to the pill. Not
	// on a phone, whose text input keeps its caret and selection on the
	// draft as typed.
	let elided = ps
		.anchor_caret
		.clone()
		.filter(|_| barred && !ps.tap)
		.zip(anchor_query(anchor));
	if elided.is_some() || ps.elides {
		ps.elides = elided.is_some();
		ui.toggle_class(root, "sq-held", ps.elides);
		view::elide(ui, cx.st, elided);
	}
	let focus = p.str("focus").unwrap_or("list");
	for f in ["list", "scopes", "tabs", "strip", "preview"] {
		ui.toggle_class(dom.sheet, &format!("f-{f}"), f == focus);
	}
	let state = p.str("state").unwrap_or("ready");
	for s in ["loading", "error"] {
		ui.toggle_class(root, &format!("st-{s}"), s == state);
	}

	// Head: the icon, the title's spans and the sheet's label each patch
	// alone, so a changed icon or placeholder keeps the title's spans (and
	// their element). Without a title the head is the icon and the search
	// alone; the placeholder (else the noun) names the sheet.
	if changed(&mut ps.drawn, "head", get("icon")) {
		let icon = if ps.inline {
			Some(Icon::Search)
		} else {
			p.str("icon").and_then(icons::named).or(Some(Icon::List))
		};
		chips::set_icon(ui, dom.icon, icon);
	}
	let titled = changed(&mut ps.drawn, "title", &json!([get("title"), get("subtitle")]));
	let labelled = changed(
		&mut ps.drawn,
		"aria",
		&json!([get("placeholder"), get("noun"), get("title"), get("subtitle")]),
	);
	if titled || labelled {
		let title = p.text("title");
		let sub = p.text("subtitle");
		let plain = text::plain(&title);
		let untitled = plain.is_empty();
		if titled {
			ui.toggle_class(root, "no-title", untitled);
			ui.toggle_class(dom.title, "sf-hidden", untitled);
			let parts = [
				(!untitled).then_some((Tag::Span, "t")),
				(!untitled && !sub.is_empty()).then_some((Tag::Span, "sub")),
			];
			for (node, part) in view::slots(ui, dom.title, parts.into_iter().flatten()) {
				text::render(ui, node, if part == "t" { &title } else { &sub });
			}
			if untitled {
				ui.remove_attr(dom.title, "title");
			} else if sub.is_empty() {
				ui.set_attr(dom.title, "title", plain.clone());
			} else {
				ui.set_attr(dom.title, "title", format!("{plain} · {}", text::plain(&sub)));
			}
		}
		if labelled {
			let name = p.str("placeholder").or_else(|| p.str("noun"));
			set_attr_opt(ui, dom.search, "aria-label", name);
			if untitled {
				let name = name.unwrap_or_default().trim_end_matches('…');
				ui.set_attr(dom.sheet, "aria-label", name.to_owned());
			} else {
				ui.set_attr(dom.sheet, "aria-label", plain);
			}
		}
	}
	let query = p.str("query");
	if changed(
		&mut ps.drawn,
		"search",
		&json!([get("query"), get("cursor"), get("placeholder"), get("noun")]),
	) {
		ui.toggle_class(dom.search, "sf-hidden", query.is_none());
		// Without a search an md sheet's head is the title's alone: it wraps
		// there whole, the subtitle under it (a question with its options).
		ui.toggle_class(root, "no-query", query.is_none());
		let q = query.unwrap_or("");
		ps.filtering = !q.is_empty();
		ui.toggle_class(root, "filtering", ps.filtering);
		ps.query = query.map(|q| (q.to_owned(), p.count("cursor")));
		ps.all = false;
		let ph = if q.is_empty() {
			let noun = p.str("noun").unwrap_or("items");
			p.str("placeholder")
				.map_or_else(|| tr!("picker_render.search_noun", noun = noun), str::to_owned)
		} else {
			String::new()
		};
		draw_search(ui, dom, ps, q, p.count("cursor"), false, &ph);
	}

	// Actions (the head's esc and the backdrop use the one bound to escape).
	if changed(&mut ps.drawn, "actions", get("actions")) {
		draw_actions(ui, dom, p.arr("actions"), &mut ps.lists);
		// New buttons: the next fit measures them unfolded.
		ps.fold = Fold::None;
		ps.fold.apply(ui, root);
	}

	// Scopes. The active one follows the keys into sight; counts updating
	// leave a column scrolled by hand where it is.
	let opened = !ps.drawn.contains_key("scope");
	let moved =
		changed(&mut ps.drawn, "scope", get("scope")) | changed(&mut ps.drawn, "tab", get("tab"));
	ps.reveal_scope |= moved;
	ps.rescoped |= moved && !opened;
	let scope_style = p.str("scopeStyle");
	let rail = scope_style == Some("rail");
	ui.toggle_class(root, "sc-rail", rail);
	if changed(&mut ps.drawn, "scopes", &json!([get("scopes"), get("scope"), rail])) {
		let active = p.str("scope");
		ps.scopes =
			draw_scopes(ui, dom, p.arr("scopes"), (active, rail), &mut ps.lists.scopes, &rc, &ps.id);
	}

	if ps.barred {
		let fresh = changed(&mut ps.drawn, "bar", &json!([get("scopes"), get("scope")]));
		let bar = ps.bar.get_or_insert_with(|| bar::build(ui, root, ps.tap));
		if fresh {
			bar.draw(ui, p.arr("scopes"), p.str("scope"));
		}
		bar.type_in(ps.filtering);
	}

	// Tabs. A redrawn chip row starts scrolled to its start: the active
	// chip comes into sight.
	if changed(&mut ps.drawn, "tabs", &json!([get("tabs"), get("tab")])) {
		draw_tabs(ui, dom, p.arr("tabs"), p.str("tab"), &mut ps.tabs_row, &rc, &ps.id);
		ps.reveal_tab = true;
	}

	// Columns.
	let mut regrow = changed(&mut ps.drawn, "columns", get("columns"));
	if regrow {
		ps.columns = p
			.arr("columns")
			.iter()
			.filter_map(|c| {
				let c = Props(c.as_object()?);
				let fmt = Fmt::parse(c.str("format"));
				#[expect(clippy::cast_precision_loss, reason = "small ch counts")]
				let min = c
					.count("min")
					.map_or_default(|ch| ch as f32 * FACT_CH + 4.0);
				let width = fmt.width().max(min);
				Some(Column {
					id: c.str("id")?.to_owned(),
					head: c.str("head").unwrap_or("").to_owned(),
					fmt,
					priority: c.num("priority").unwrap_or(100.0),
					width,
					natural: width,
				})
			})
			.take(MAX_COLUMNS)
			.collect();
		// The search and its glyph wait in the head while their row is
		// rebuilt.
		if let Some(head) = ui.parent(dom.esc) {
			ui.insert_before(head, dom.search, Some(dom.count));
			let first = ui.children(head).first().copied();
			ui.insert_before(head, dom.icon, first);
		}
		draw_colhead(ui, dom.colhead, &ps.columns);
		ps.homed = false;
		ps.heads = ps.columns.iter().any(|c| !c.head.is_empty());
		ps.hidden = u32::MAX;
	}

	// Catalog.
	let reset = changed(&mut ps.drawn, "items", get("items"));
	let now = cx.env.now;
	if reset {
		ps.items = p
			.arr("items")
			.iter()
			.filter_map(|v| Item::read(v, now))
			.collect();
		regrow = true;
	}
	// Patches apply on top of the catalog: again after it was replaced.
	if changed(&mut ps.drawn, "itemsPatch", &json!([get("itemsAdd"), get("itemsDel")])) || reset {
		for v in p.arr("itemsAdd") {
			if let Some((id, item)) = Item::read(v, now) {
				ps.items.insert(id, item);
			}
		}
		for id in p.arr("itemsDel").iter().filter_map(Value::as_str) {
			ps.items.remove(id);
		}
		regrow = true;
	}
	// Columns or values changed: `text` columns measure again.
	if regrow {
		measure_columns(&mut ps.columns, &ps.items);
		ps.fact_w.clear();
		let items = &ps.items;
		ps.lines.retain(|id, _| items.contains_key(id));
	}
	if changed(&mut ps.drawn, "hits", get("hits")) {
		ps.hits = p.obj("hits").map_or_default(|h| {
			h.0.iter()
				.map(|(k, v)| (k.clone(), ranges(Some(v))))
				.collect()
		});
		regrow = true;
	}
	if changed(&mut ps.drawn, "current", get("current")) {
		ps.current = p
			.arr("current")
			.iter()
			.filter_map(Value::as_str)
			.map(str::to_owned)
			.collect();
		ui.toggle_class(root, "has-cur", !ps.current.is_empty());
		regrow = true;
	}
	let mut arrive = false;
	let order_changed = changed(&mut ps.drawn, "order", get("order"));
	let window_changed = changed(&mut ps.drawn, "window", get("window"));
	if order_changed || window_changed || layout != ps.layout || regrow {
		let order = p.arr("order");
		// A phone's roles fold their fallbacks into the role's page.
		let folded = ps.phone.is_some() && p.str("noun") == Some("roles");
		let tracked = ps.selection_in_view(ui, ps.kz(cx.st.zoom));
		let old = std::mem::take(&mut ps.entries);
		let loaded = |o: &Value| {
			o.as_str()
				.filter(|id| ps.items.contains_key(*id) && !(folded && id.starts_with("fallback:")))
				.map(str::to_owned)
		};
		// A list reading down lays out the whole list of which `order` is
		// the window `at…`: placeholders where it has no item, as tall as
		// its first item.
		let window = p
			.obj("window")
			.filter(|_| !ps.up && layout != Layout::Tiles)
			.and_then(|w| Some((w.count("at")?, w.count("size")?.min(WINDOW_MAX))));
		let was_windowed = ps.windowed;
		ps.windowed = window.is_some();
		if window.is_some() {
			let first = order
				.iter()
				.find_map(loaded)
				.and_then(|id| ps.items.get(&id));
			let bare = Item::default();
			ps.pend_h = layout.row_h(Some(first.unwrap_or(&bare)), ps.density());
		} else {
			ps.asked = None;
		}
		let mut entries = if let Some((at, size)) = window {
			let mut entries = vec![Entry::Pending; size];
			for (slot, o) in entries.iter_mut().skip(at).zip(order) {
				if let Some(id) = loaded(o) {
					*slot = Entry::Item(id);
				}
			}
			// A filled span may be evicted before it comes back into view.
			ps.asked.take_if(|span| {
				entries
					.get(span.clone())
					.is_none_or(|rows| !rows.contains(&Entry::Pending))
			});
			entries
		} else if p.get("order").is_some() {
			order
				.iter()
				.filter_map(|o| match o {
					Value::String(id) => (ps.items.contains_key(id)
						&& !(folded && id.starts_with("fallback:")))
					.then(|| Entry::Item(id.clone())),
					Value::Object(g) => {
						let g = Props(g);
						g.get("group").map(|_| Entry::Group {
							label: g.text("label"),
							count: g.count("count").map(|c| c as u64),
						})
					},
					_ => None,
				})
				.collect()
		} else {
			let mut ids: Vec<(usize, String)> = p
				.arr("items")
				.iter()
				.enumerate()
				.filter_map(|(i, v)| Some((i, v.get("id")?.as_str()?.to_owned())))
				.filter(|(_, id)| ps.items.contains_key(id))
				.collect();
			ids.sort_by_key(|(i, _)| *i);
			ids.into_iter().map(|(_, id)| Entry::Item(id)).collect()
		};
		if ps.up {
			entries.reverse();
		}
		ps.entries = entries;
		ps.first_group = if ps.windowed {
			None
		} else {
			ps.entries.iter().position(Entry::is_group)
		};
		// A window moving over the same list is no new row set.
		let new_set =
			old != ps.entries && !(was_windowed && ps.windowed && window_moved(&old, &ps.entries));
		arrive = new_set && !old.is_empty();
		// Rows coming and going keep a selection the reader was watching in
		// view; a list scrolled away from it stays put however the live
		// updates (costs ticking, new activity) reshuffle it. A list reading
		// up stays by its bar.
		ps.reveal |= old.is_empty() || layout != ps.layout || ((tracked || ps.up) && new_set);
		ps.layout = layout;
		ps.sync_entries(ui, ps.kz(cx.st.zoom));
		ps.generation += 1;
		// The heads ride on the first group header when the list opens
		// with one; otherwise they get their own row.
		let own_row = ps.inline || (ps.heads && !ps.entries.first().is_some_and(Entry::is_group));
		ui.toggle_class(dom.colhead, "sf-hidden", !own_row);
	}
	ps.arrive = arrive;

	// Selection.
	let selected = p.str("selected").map(str::to_owned);
	if selected != ps.selected {
		if ps.clicked.as_deref() != selected.as_deref() {
			ps.clicked = None;
		}
		ps.selected = selected;
		ps.reveal = true;
	}
	ps.selbar_at = None;
	place_selbar(ui, dom, ps, cx.st.zoom);

	if layout == Layout::Tiles
		&& changed(&mut ps.drawn, "tiles", &json!([ps.generation, ps.selected, get("columns")]))
	{
		draw_tiles(ui, dom, ps);
	}

	// Confirm strip over the selected row: it slides with the selection, its
	// buttons rebuilt only when its own props change (so they keep focus).
	let confirm = p.obj("confirm");
	let at = ps.selected_index();
	let showing = confirm.is_some() && at.is_some();
	if showing != ps.confirm {
		ps.confirm = showing;
		ui.toggle_class(dom.rows, "confirming", showing);
		ui.toggle_class(dom.confirm, "sf-hidden", !showing);
	}
	if let (Some(c), Some(i)) = (confirm, at) {
		let top = ui.item_top(dom.rows, i) / ps.kz(cx.st.zoom);
		ui.style(dom.confirm)
			.set(P::Top, top)
			.set(P::Height, ps.entry_h(i));
		if changed(&mut ps.drawn, "confirm", get("confirm")) {
			draw_confirm(ui, dom, c);
		}
	}

	// The search and head actions where `search` puts them.
	if !ps.homed {
		ps.homed = true;
		if ps.inline {
			let first = ui.children(dom.colhead).first().copied();
			ui.insert_before(dom.colhead, dom.icon, first);
			ui.insert_before(dom.colhead, dom.search, first);
			if let Some(body) = ui.parent(dom.scopes) {
				ui.insert_before(body, dom.hacts, Some(dom.scopes));
			}
		} else if let Some(head) = ui.parent(dom.esc) {
			let first = ui.children(head).first().copied();
			ui.insert_before(head, dom.icon, first);
			ui.insert_before(head, dom.search, Some(dom.count));
			ui.insert_before(head, dom.hacts, Some(dom.esc));
		}
		if ps.barred
			&& let Some(bar) = ps.bar.as_mut()
		{
			bar.adopt(ui, dom.search);
		}
	}

	// The bar completes the query with the selected item: what accepting it
	// adds (`completion`), else the rest of its label when that extends the
	// query, else its label; its icon in place of the search glyph, and its
	// last text fact in place of the scope's count.
	if ps.barred
		&& changed(
			&mut ps.drawn,
			"ghost",
			&json!([get("completion"), get("query"), ps.selected, ps.generation]),
		)
		&& let Some(bar) = &mut ps.bar
	{
		let item = ps.selected.as_ref().and_then(|id| ps.items.get(id));
		let q = query.unwrap_or_default();
		let ghost = match (p.str("completion").filter(|c| !c.is_empty()), item) {
			(Some(rest), _) => bar::Ghost::Rest(rest.to_owned()),
			(None, Some(item)) => {
				let label = text::plain(&item.label);
				match label.get(..q.len()) {
					Some(head) if !q.is_empty() && head.eq_ignore_ascii_case(q) => {
						bar::Ghost::Rest(label[q.len()..].to_owned())
					},
					_ => bar::Ghost::Label(label),
				}
			},
			(None, None) => bar::Ghost::None,
		};
		let fact = item.and_then(|item| {
			ps.columns
				.iter()
				.rev()
				.find_map(|c| match item.fact(&c.id)? {
					Fact::Text(t) => Some(text::plain(t)).filter(|t| !t.is_empty()),
					Fact::Num(_) => None,
				})
		});
		bar.complete(ui, bar::Shown {
			id: item.and_then(|_| ps.selected.clone()),
			ghost,
			icon: item.and_then(|item| item.icon),
			fact,
		});
	}

	// Strip, level.
	if changed(&mut ps.drawn, "strip", get("strip")) {
		draw_strip(ui, dom, p.obj("strip"), &mut ps.lists.strip);
	}
	if changed(&mut ps.drawn, "level", get("level"))
		&& let Some(lv) = &mut ps.level
	{
		picker_level::draw(ui, lv, p.obj("level"));
	}
	if let Some(ph) = &mut ps.phone {
		picker_phone::render(ui, ph, &ps.drawn, p.get("level").is_some(), cx.surface.speaks_omp());
		// Inherit the keyboard from a typed command at the same detent as
		// a tap on Search. Later frames must respect a drag back down.
		if opened && cx.env.focused && query.is_some() && size == "md" && !modeless {
			ui.add_class(root, "ph-up");
		}
	}

	// Count, states: a window's list counts whole.
	let shown = if ps.windowed {
		ps.entries.len()
	} else {
		ps.entries
			.iter()
			.filter(|e| matches!(e, Entry::Item(_)))
			.count()
	} as u64;
	let total = p.count("total").map(|t| t as u64);
	let count = match (state, total) {
		("loading", _) => "…".to_owned(),
		(_, Some(t)) if t != shown => format!("{} of {}", thousands(shown), thousands(t)),
		_ => thousands(shown),
	};
	if ui.text_content(dom.count) != count {
		ui.set_text(dom.count, &count);
	}
	if changed(
		&mut ps.drawn,
		"state",
		&json!([
			state,
			get("message"),
			get("empty"),
			shown == 0,
			get("query"),
			get("noun"),
			get("actions")
		]),
	) {
		draw_state(ui, dom, p, state, shown == 0);
	}
	let listing = state != "loading" && state != "error" && shown > 0;
	ui.toggle_class(dom.list, "sf-hidden", !listing);
	ui.toggle_class(dom.colhead, "pk-off", !listing && !ps.inline);
	ps.fill(ui, &mut cx.st.clocks.timers, now);
	crate::agents::picker(cx, node, root);
}

/// The column head row (`span.pk-ch-fill`, `span.pk-facts` with a head per
/// column, the current mark's `span.pk-cur`): its parts built once, a head
/// keyed by its column's id in its place and format, so a column kept
/// keeps its head and only its label is written again.
fn draw_colhead(ui: &mut Document, colhead: NodeId, columns: &[Column]) {
	let facts = match *ui.children(colhead) {
		[_, facts, _] => facts,
		_ => {
			#[derive(Clone, Copy, PartialEq, Eq, Hash)]
			enum ColHeadPart {
				Fill,
				Facts,
				Cur,
			}
			let mut facts_out = colhead;
			ui.reconcile_children(
				colhead,
				[
					(colhead, ColHeadPart::Fill, ()),
					(colhead, ColHeadPart::Facts, ()),
					(colhead, ColHeadPart::Cur, ()),
				],
				|doc, p, &part, ()| match part {
					ColHeadPart::Fill => el(doc, p, Tag::Span, "pk-ch-fill"),
					ColHeadPart::Facts => {
						let facts = el(doc, p, Tag::Span, "pk-facts");
						doc.set_attr(facts, "aria-hidden", "true");
						facts_out = facts;
						facts
					},
					ColHeadPart::Cur => el(doc, p, Tag::Span, "pk-cur"),
				},
				|_, _, _, ()| {},
			);
			facts_out
		},
	};
	draw_fact_heads(ui, facts, columns);
}

/// The sheet's keyed lists as last drawn ([`view::keyed_children`]).
#[derive(Default)]
pub(super) struct Lists {
	/// The bar's buttons by action id, the spacer by `None`
	/// ([`draw_actions`]).
	bar:    view::KeyedDrawn<Option<String>, Value>,
	/// The head's buttons by action id.
	head:   view::KeyedDrawn<String, Value>,
	/// The scope column's kit list ([`draw_scopes`]).
	scopes: ScopesRow,
	/// The strip's chips by id ([`draw_strip`]): the selected one is
	/// presentation, patched on the kept chip, not part of the key.
	strip:  view::KeyedDrawn<String, Value>,
	/// The tiles by item id, with the id, the item and its facts in column
	/// order ([`draw_tiles`]).
	tiles:  view::KeyedDrawn<String, (String, Item, Vec<Option<Fact>>)>,
}

/// The picker's tab row as drawn: the kit [`Tabs`] root and each tab's label
/// slot with the spans and count drawn into it.
#[derive(Default)]
pub(super) struct TabsRow {
	root:  Option<NodeId>,
	drawn: Vec<(NodeId, Vec<Span>, Option<u64>)>,
}

/// The picker's scope column as drawn: the kit [`Tabs`] root and, per scope,
/// the label slot its content was drawn into and the scope that content came
/// from (an unchanged one is left alone).
#[derive(Default)]
pub(super) struct ScopesRow {
	root:  Option<NodeId>,
	drawn: Vec<(NodeId, Scope)>,
}

/// An action's `keys`.
fn action_keys(a: Props<'_>) -> Vec<String> {
	a.arr("keys")
		.iter()
		.filter_map(Value::as_str)
		.map(str::to_owned)
		.collect()
}

/// The action bar (plus the head's esc target). Secondary actions sit on
/// the left, those flagged `end` on the right, and the primary one last,
/// in the corner, as in a macOS sheet. The head's esc button shows only
/// when no bar action is bound to escape, or once a tight bar folds that
/// action away ([`Fold`]). Buttons are keyed by their action's id
/// ([`view::keyed_children`]): one whose action did not change keeps its
/// element untouched (its focus, hover and tooltip with it), one whose
/// action changed is redrawn in place, and the clicks reach them through
/// the sheet's `data-pk` delegation.
fn draw_actions(ui: &mut Document, dom: Dom, actions: &[Value], drawn: &mut Lists) {
	let mut close = None;
	let mut folds = false;
	let mut spacer = false;
	let mut bar: Vec<(Option<String>, Value)> = Vec::new();
	let mut head: Vec<(String, Value)> = Vec::new();
	let (primary, rest): (Vec<Props<'_>>, Vec<Props<'_>>) = actions
		.iter()
		.filter_map(|a| a.as_object().map(Props))
		.partition(|a| a.flag("primary"));
	for a in rest.into_iter().chain(primary) {
		let Some(id) = a.str("id") else { continue };
		let value = Value::Object(a.0.clone());
		if a.flag("head") {
			head.push((id.to_owned(), value));
			continue;
		}
		let escape = action_keys(a)
			.iter()
			.any(|k| matches!(k.as_str(), "escape" | "esc"));
		let primary = a.flag("primary");
		if escape {
			close = Some(id.to_owned());
			folds = !primary;
		}
		if (a.flag("end") || primary) && !spacer {
			bar.push((None, Value::Null));
			spacer = true;
		}
		bar.push((Some(id.to_owned()), value));
	}
	let in_bar = bar.iter().any(|(id, _)| id.is_some());
	let due = view::keyed_children(ui, dom.bar, bar, &mut drawn.bar, |doc, action| {
		if action.is_null() {
			let fill = doc.create(Tag::Span);
			doc.add_class(fill, "pk-bar-fill");
			return fill;
		}
		let b = doc.create(Tag::Button);
		doc.add_class(b, "pk-btn");
		doc.set_attr(b, "data-pk", "act");
		let label = doc.create(Tag::Span);
		doc.add_class(label, "lbl");
		doc.append(b, label);
		b
	});
	for (b, action) in due {
		if let Value::Object(a) = &action {
			draw_bar_action(ui, b, Props(a));
		}
	}
	let due = view::keyed_children(ui, dom.hacts, head, &mut drawn.head, |doc, _| {
		let b = doc.create(Tag::Button);
		doc.add_class(b, "pk-hact");
		doc.set_attr(b, "data-pk", "act");
		b
	});
	for (b, action) in due {
		if let Value::Object(a) = &action {
			draw_head_action(ui, b, Props(a));
		}
	}
	ui.toggle_class(dom.bar, "sf-hidden", !in_bar);
	let no_hacts = ui.children(dom.hacts).is_empty();
	ui.toggle_class(dom.hacts, "sf-hidden", no_hacts);
	ui.toggle_class(dom.esc, "dup", close.is_some());
	ui.toggle_class(dom.esc, "folds", folds);
	let close = close.unwrap_or_else(|| "close".to_owned());
	ui.set_attr(dom.esc, "data-v", close.clone());
	ui.set_attr(dom.esc, "title", tr!("picker_render.close_esc"));
	ui.set_attr(dom.dim, "data-v", close);
}

/// Draws bar action `a` on its button `b` (`span.lbl`, then its keys'
/// chord): primary, folding into the head's esc, danger, `on` pressed,
/// `disabled` dimmed and silent, the label and keys (or the reason it is
/// disabled) as tooltip.
fn draw_bar_action(ui: &mut Document, b: NodeId, a: Props<'_>) {
	let Some(id) = a.str("id") else { return };
	let label = a.str("label").unwrap_or(id);
	let keys = action_keys(a);
	let escape = keys.iter().any(|k| matches!(k.as_str(), "escape" | "esc"));
	let primary = a.flag("primary");
	ui.toggle_class(b, "primary", primary);
	// A tight bar folds this one into the head's esc ([`Fold::Esc`]).
	ui.toggle_class(b, "esc", escape && !primary);
	ui.toggle_class(b, "danger", a.flag("danger"));
	ui.set_attr(b, "data-v", id.to_owned());
	if let Some(&l) = ui.children(b).first() {
		ui.set_text(l, label);
	}
	// The chord is one element after the label: drawn again with the keys.
	if let Some(&chord) = ui.children(b).get(1) {
		ui.remove(chord);
	}
	keycaps(ui, b, &keys);
	press_state(ui, b, a, label, &keys);
}

/// Head action `a` (`head: true`): an icon-only button in the head (its
/// `icon`, else its label's initial), the label and keys as tooltip, `on`
/// pressed, `disabled` dimmed and silent. Draws on its button `b`.
fn draw_head_action(ui: &mut Document, b: NodeId, a: Props<'_>) {
	let Some(id) = a.str("id") else { return };
	let label = a.str("label").unwrap_or(id);
	let keys = action_keys(a);
	ui.set_attr(b, "data-v", id.to_owned());
	ui.set_attr(b, "aria-label", label.to_owned());
	// Its face is its one child.
	if let Some(&face) = ui.children(b).first() {
		ui.remove(face);
	}
	if let Some(icon) = a.str("icon").and_then(icons::named) {
		chips::append_icon(ui, b, icon);
	} else {
		text_el(ui, b, "pk-hact-l", &label.chars().take(1).collect::<String>());
	}
	press_state(ui, b, a, label, &keys);
}

/// An action button's `on` (pressed), `disabled` (dimmed, silent) and
/// tooltip (the reason it is disabled, else its label and keys), set or
/// cleared as the action says now.
fn press_state(ui: &mut Document, b: NodeId, a: Props<'_>, label: &str, keys: &[String]) {
	match a.bool("on") {
		Some(on) => {
			ui.toggle_class(b, "on", on);
			ui.set_attr(b, "aria-pressed", if on { "true" } else { "false" });
		},
		None => {
			ui.remove_class(b, "on");
			ui.remove_attr(b, "aria-pressed");
		},
	}
	let reason = disabled(a.get("disabled"));
	let title = match &reason {
		Some(r) if !r.is_empty() => r.clone(),
		_ if keys.is_empty() => label.to_owned(),
		_ => format!("{label}  {}", keys_title(keys)),
	};
	ui.set_attr(b, "title", title);
	ui.toggle_class(b, "off", reason.is_some());
	if reason.is_some() {
		ui.set_attr(b, "aria-disabled", "true");
	} else {
		ui.remove_attr(b, "aria-disabled");
	}
}

/// An entry of the scope column ([`draw_scopes`]): a group's heading, a
/// hairline parting groups, or a scope.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ScopeRow {
	/// A group's heading (`div.kit-tab-head`, `role=presentation`): the full
	/// column only.
	Group(String),
	/// A separator: a groupless run starts, or in the rail any group.
	Sep,
	/// A scope.
	Scope(Scope),
}

/// A scope read from its props ([`Scope::read`]): its kit [`Tab`] and the
/// content of its label slot.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Scope {
	/// Its stable value (the kit tab's key).
	pub(super) id:     String,
	/// Its label spans.
	pub(super) label:  Vec<Span>,
	/// Its glyph, when it has no mark.
	pub(super) icon:   Option<Icon>,
	/// Its provider/person mark, when it has one.
	pub(super) mark:   Option<Mark>,
	/// Its count, when it has one.
	pub(super) count:  Option<usize>,
	/// Its status dot's tone.
	pub(super) dot:    Option<String>,
	/// Why it is disabled (`Some("")` for a bare `true`), else `None`.
	pub(super) reason: Option<String>,
}

impl Scope {
	/// Reads a scope from its props, `None` without an `id`.
	fn read(v: &Value) -> Option<Self> {
		let o = v.as_object()?;
		let p = Props(o);
		Some(Self {
			id:     p.str("id")?.to_owned(),
			label:  p.text("label"),
			icon:   p.str("icon").and_then(icons::named),
			mark:   mark(p.get("mark")),
			count:  p.count("count"),
			dot:    tone(p.get("dot")),
			reason: disabled(p.get("disabled")),
		})
	}

	/// Its label text, plain.
	fn plain(&self) -> String {
		text::plain(&self.label)
	}

	/// Its count as the `  N` a label and tooltip append, empty without one.
	fn count_text(&self) -> String {
		self
			.count
			.map_or_default(|n| format!("  {}", thousands(n as u64)))
	}
}

/// Reads the scope column's entries from `scopes`, in order: a group's
/// heading (in the `rail`, a separator), then its scopes. Also returns each
/// scope's `(id, label)` for the narrow head's menu.
pub(super) fn scope_rows(scopes: &[Value], rail: bool) -> (Vec<ScopeRow>, Vec<(String, String)>) {
	let mut rows = Vec::new();
	let mut out = Vec::new();
	let mut group: Option<String> = None;
	for v in scopes {
		let Some(scope) = Scope::read(v) else {
			continue;
		};
		let g = v.get("group").and_then(Value::as_str);
		if g != group.as_deref() {
			if let Some(g) = g
				&& !rail
			{
				rows.push(ScopeRow::Group(g.to_owned()));
			} else if !out.is_empty() {
				rows.push(ScopeRow::Sep);
			}
			group = g.map(str::to_owned);
		}
		out.push((scope.id.clone(), format!("{}{}", scope.plain(), scope.count_text())));
		rows.push(ScopeRow::Scope(scope));
	}
	(rows, out)
}

/// The kit [`Tab`] for a scope entry: a heading, a separator, or the scope's
/// tab (its label in a slot, disabled when it is locked).
pub(super) fn scope_tab(row: &ScopeRow) -> Tab {
	match row {
		ScopeRow::Group(g) => Tab::heading(g.clone()),
		ScopeRow::Sep => Tab::separator(),
		// The slot renders its own label; a fallback text node would sit beside
		// it.
		ScopeRow::Scope(s) => Tab::new(s.id.clone(), "")
			.label_slot()
			.disabled(s.reason.is_some()),
	}
}

/// The scope column, or the icon `rail` (group headings become separators,
/// labels tooltips, and it never folds into the head); returns `(id, label)`
/// pairs for the narrow menu. The column is the kit [`Tabs`], vertical and
/// bare: an unchanged scope keeps its button, label slot, focus, hover and
/// tooltip (only a changed scope redraws its slot), and a click or key emits
/// the kit's [`TabsAction::Select`], turned into the picker's `scope`
/// action. A locked scope keeps its action — the program runs its sign-in
/// path for it — through the `data-pk` delegation its kit tab cannot bind.
fn draw_scopes(
	ui: &mut Document,
	dom: Dom,
	scopes: &[Value],
	(active, rail): (Option<&str>, bool),
	row: &mut ScopesRow,
	rc: &Rc<RefCell<State>>,
	id: &str,
) -> Vec<(String, String)> {
	let (rows, out) = scope_rows(scopes, rail);
	let kit = Tabs::<()>::default()
		.bare(true)
		.vertical(true)
		.tabs(rows.iter().map(scope_tab).collect())
		.selected(active.unwrap_or_default())
		.label(tr!("picker_render.scope"))
		.tab_class("pk-scope nav-row");
	let root = match row.root {
		Some(root) => {
			ui.patch_component::<Tabs<()>>(root, kit);
			root
		},
		None => {
			let root = ui.mount_component::<Tabs<()>>(dom.scopes, kit);
			let id = id.to_owned();
			view::on_action_doc::<TabsAction>(ui, rc, root, move |st, _ui, action| {
				let TabsAction::Select(value) = action else {
					return false;
				};
				if picker_state(st, &id).is_some_and(|ps| ps.phone.is_some() || ps.tap) {
					st.out.push(Output::Haptic(Haptic::Selection));
				}
				st.event(json!({ "ev": "action", "id": id, "act": "scope", "value": value }));
				true
			});
			row.root = Some(root);
			root
		},
	};
	// The kit's entries carry the app's own heading and separator classes,
	// and every scope's slot gets its scope drawn into it. The kit rebuilds
	// the buttons on any signature change, so resolve them anew each draw.
	let kids = ui.children(root).to_vec();
	for &node in &kids {
		if ui.has_class(node, "kit-tab-head") {
			ui.add_class(node, "pk-sgh");
		} else if ui.has_class(node, "kit-tab-sep") {
			ui.add_class(node, "pk-ssep");
		}
	}
	let buttons: Vec<NodeId> = kids
		.iter()
		.copied()
		.filter(|&n| ui.has_class(n, "kit-tab"))
		.collect();
	row.drawn.truncate(buttons.len());
	let drawn_scopes = rows.iter().filter_map(|r| match r {
		ScopeRow::Scope(s) => Some(s),
		_ => None,
	});
	for (i, (&button, scope)) in buttons.iter().zip(drawn_scopes).enumerate() {
		let slot = ui
			.children(button)
			.iter()
			.copied()
			.find(|&n| ui.has_class(n, "kit-tab-label"))
			.unwrap_or(button);
		ui.add_class(slot, "pk-scope-t");
		ui.set_attr(button, "data-v", scope.id.clone());
		// A locked scope's kit tab binds no click and the roving keys skip
		// it; the delegation sends its action the program still runs.
		let plain = scope.plain();
		let title = match &scope.reason {
			Some(reason) => {
				let reason = if reason.is_empty() {
					format!("{plain} is unavailable")
				} else {
					reason.clone()
				};
				Some(format!("{reason}  {}", stencil_kit::named_chord(&["enter"])))
			},
			None if rail => Some(format!("{plain}{}", scope.count_text())),
			None => None,
		};
		if scope.reason.is_some() {
			ui.set_attr(button, "data-pk", "scope");
			ui.set_attr(button, "aria-disabled", "true");
		} else {
			ui.remove_attr(button, "data-pk");
			ui.remove_attr(button, "aria-disabled");
		}
		match &title {
			Some(t) => ui.set_attr(button, "title", t.clone()),
			None => ui.remove_attr(button, "title"),
		}
		if rail {
			ui.set_attr(button, "aria-label", plain);
		} else {
			ui.remove_attr(button, "aria-label");
		}
		if let Some((old_slot, old_scope)) = row.drawn.get_mut(i) {
			if *old_slot == slot && old_scope == scope {
				continue;
			}
			*old_slot = slot;
			old_scope.clone_from(scope);
		} else {
			row.drawn.push((slot, scope.clone()));
		}
		draw_scope(ui, slot, scope);
	}
	ui.toggle_class(dom.scopes, "sf-hidden", out.is_empty());
	ui.toggle_class(dom.scopebtn, "has", !out.is_empty() && !rail);
	let active_label = rows.iter().find_map(|r| match r {
		ScopeRow::Scope(s) if Some(s.id.as_str()) == active => Some(s.plain()),
		_ => None,
	});
	let label = active_label
		.as_deref()
		.map_or_else(|| tr!("picker_render.scope"), std::borrow::Cow::Borrowed);
	// The narrow head's button: its label, then the chevron, built once.
	match *ui.children(dom.scopebtn) {
		[l, _] => ui.set_text(l, &label),
		_ => {
			#[derive(Clone, Copy, PartialEq, Eq, Hash)]
			enum ScopeBtnPart {
				Lbl,
				Chev,
			}
			ui.reconcile_children(
				dom.scopebtn,
				[(dom.scopebtn, ScopeBtnPart::Lbl, ()), (dom.scopebtn, ScopeBtnPart::Chev, ())],
				|doc, p, &part, ()| match part {
					ScopeBtnPart::Lbl => text_el(doc, p, "lbl", &label),
					ScopeBtnPart::Chev => chips::append_icon(doc, p, Icon::Chev),
				},
				|_, _, _, ()| {},
			);
		},
	}
	ui.set_attr(dom.scopebtn, "title", tr!("picker_render.scope"));
	out
}

/// Draws scope `s` into its label slot: its mark (else icon), label, dot and
/// count, then a lock when it is disabled. The slot is `display: contents`,
/// so all of it is a flex item of the tab itself; a later draw leaves a slot
/// whose scope did not change alone.
fn draw_scope(ui: &mut Document, slot: NodeId, s: &Scope) {
	let lead = if s.mark.is_some() {
		"pk-mark"
	} else if s.icon.is_some() {
		"icon"
	} else {
		"pk-mark none"
	};
	let parts = [Some(lead), Some("lbl"), Some("meta"), s.reason.as_ref().map(|_| "pk-lock")];
	let parts = parts.into_iter().flatten().map(|part| (part, part));
	for (node, part) in view::keyed_rows(ui, slot, parts, |ui, &part| {
		if part == "icon" {
			chips::append_icon(ui, slot, s.icon.expect("scope icon"))
		} else {
			el(ui, slot, Tag::Span, part)
		}
	}) {
		match part {
			"pk-mark" => {
				let mark = s.mark.as_ref().expect("scope mark");
				ui.set_attr(node, "aria-hidden", "true");
				fill_mark(ui, node, &mark.text, &mark.seed, mark.icon);
			},
			"icon" => chips::patch_icon_node(ui, node, s.icon.expect("scope icon")),
			"lbl" => text::render(ui, node, &s.label),
			"meta" => {
				let parts = s
					.dot
					.as_ref()
					.map(|_| (node, "dot", ()))
					.into_iter()
					.chain(s.count.map(|_| (node, "count", ())));
				ui.reconcile_children(
					node,
					parts,
					|ui, _, &key, _| {
						if key == "dot" {
							let d = el(ui, node, Tag::Span, "pk-dot");
							ui.set_attr(d, "data-tone", s.dot.clone().expect("scope dot"));
							d
						} else {
							ui.create_text(s.count_text().trim_start())
						}
					},
					|ui, n, &key, _| {
						if key == "dot" {
							ui.set_attr(n, "data-tone", s.dot.clone().expect("scope dot"));
						} else {
							ui.set_text(n, s.count_text().trim_start());
						}
					},
				);
			},
			"pk-lock" => chips::set_icon(ui, node, Some(Icon::KeyRound)),
			_ => {},
		}
	}
}

/// A tab's glyph: its `icon`, else omp's model categories by id, else an icon
/// named like the id.
fn tab_icon(t: Props<'_>, id: &str) -> Option<Icon> {
	if let Some(icon) = t.str("icon").and_then(icons::named) {
		return Some(icon);
	}
	Some(match id {
		"all" => Icon::Grid,
		"chat" => Icon::Message,
		"tiny" => Icon::Bolt,
		"tts" => Icon::Volume,
		"stt" => Icon::Mic,
		"judge" => Icon::Scale,
		"embedding" => Icon::Binary,
		"rerank" => Icon::ListOrdered,
		_ => return icons::named(id),
	})
}

/// The tab row: the kit's retained tablist (`.pk-tabs-in`), a segmented
/// control for up to four, chips beyond. A chip is its glyph (`.ico`), then
/// the label and count (`span.pk-tab-t`), which sheets may leave to its
/// tooltip (`Chat · 617`).
///
/// Tabs are keyed by id by the kit list: an unchanged tab keeps its button
/// and label (focus, hover and tooltip with it); a click emits the kit's
/// [`TabsAction::Select`], turned into the picker's `tab` action.
fn draw_tabs(
	ui: &mut Document,
	dom: Dom,
	tabs: &[Value],
	active: Option<&str>,
	row: &mut TabsRow,
	rc: &Rc<RefCell<State>>,
	id: &str,
) {
	let items: Vec<(String, Vec<Span>, Option<Icon>, Option<u64>)> = tabs
		.iter()
		.filter_map(|t| {
			let t = Props(t.as_object()?);
			let tid = t.str("id")?.to_owned();
			let icon = tab_icon(t, &tid);
			let count = t.count("count").map(|n| n as u64);
			Some((tid, t.text("label"), icon, count))
		})
		.collect();
	let seg = items.len() <= 4;
	ui.toggle_class(dom.tabs, "seg", seg);
	ui.toggle_class(dom.tabs, "chips", !seg);
	let kit = |items: &[(String, Vec<Span>, Option<Icon>, Option<u64>)], active: Option<&str>| {
		Tabs::<()>::default()
			.bare(true)
			.tabs(
				items
					.iter()
					.map(|(id, _, icon, _)| {
						let tab = Tab::new(id.clone(), "").label_slot();
						match icon {
							Some(icon) => tab.icon(icon.any()),
							None => tab,
						}
					})
					.collect(),
			)
			.selected(active.unwrap_or_default())
			.class("pk-tabs-in")
			.tab_class("pk-tab")
	};
	let root = match row.root {
		Some(root) => {
			ui.patch_component::<Tabs<()>>(root, kit(&items, active));
			root
		},
		None => {
			let root = ui.mount_component::<Tabs<()>>(dom.tabs, kit(&items, active));
			let id = id.to_owned();
			view::on_action_doc::<TabsAction>(ui, rc, root, move |st, _ui, action| {
				let TabsAction::Select(value) = action else {
					return false;
				};
				if picker_state(st, &id).is_some_and(|ps| ps.phone.is_some() || ps.tap) {
					st.out.push(Output::Haptic(Haptic::Selection));
				}
				st.event(json!({ "ev": "action", "id": id, "act": "tab", "value": value }));
				true
			});
			row.root = Some(root);
			root
		},
	};
	// Draw each tab's `.ico` (the kit icon) and its `.pk-tab-t` (the kit
	// label slot) with the label spans and count, re-drawing only the tabs
	// whose content changed.
	let buttons: Vec<NodeId> = ui
		.children(root)
		.iter()
		.copied()
		.filter(|&b| ui.has_class(b, "kit-tab"))
		.collect();
	row.drawn.truncate(buttons.len());
	for (i, &button) in buttons.iter().enumerate() {
		if let Some(icon) = ui
			.children(button)
			.iter()
			.copied()
			.find(|&n| ui.attr(n, "part").and_then(|v| v.text()).as_deref() == Some("icon"))
		{
			chips::fit_icon(ui, icon);
		}
		let slot = ui
			.children(button)
			.iter()
			.copied()
			.find(|&n| ui.has_class(n, "kit-tab-label"))
			.unwrap_or(button);
		ui.add_class(slot, "pk-tab-t");
		if row.drawn.len() <= i {
			row.drawn.push((slot, Vec::new(), None));
		}
		let (drawn_slot, drawn, drawn_n) = &mut row.drawn[i];
		if *drawn_slot != slot {
			*drawn_slot = slot;
			drawn.clear();
			*drawn_n = None;
		}
		let (tid, label, _, count) = &items[i];
		ui.set_attr(button, "data-v", tid.clone());
		let plain = text::plain(label);
		let tip = match count {
			Some(n) => format!("{plain} · {}", thousands(*n)),
			None => plain,
		};
		ui.set_attr(button, "title", tip.clone());
		ui.set_attr(button, "aria-label", tip);
		if *drawn != *label || *drawn_n != *count {
			let parts = std::iter::once((Tag::Span, "lbl")).chain(count.map(|_| (Tag::Span, "n")));
			for (node, part) in view::slots(ui, slot, parts) {
				if part == "lbl" {
					text::render(ui, node, label);
				} else if let Some(n) = count {
					ui.set_text(node, &thousands(*n));
				}
			}
			drawn.clone_from(label);
			*drawn_n = *count;
		}
	}
	ui.toggle_class(dom.tabs, "sf-hidden", tabs.is_empty());
}

/// Draws a `tiles` picker's items left to right: each tile its icon (named
/// in `data-icon`), label, short name (the first column's fact) and other
/// facts, which `.tf-*` faces show or drop; then lights them
/// ([`mark_tiles`]).
///
/// Tiles are keyed by item id: a tile whose item and facts did not change
/// keeps its element untouched (hover and tooltip with it), a changed one
/// is redrawn in place.
fn draw_tiles(ui: &mut Document, dom: Dom, ps: &mut PickerState) {
	let rows = ps.entries.iter().filter_map(|entry| {
		let Entry::Item(id) = entry else { return None };
		let item = ps.items.get(id)?;
		let facts: Vec<Option<Fact>> = ps
			.columns
			.iter()
			.map(|c| item.fact(&c.id).cloned())
			.collect();
		Some((id.clone(), (id.clone(), item.clone(), facts)))
	});
	let due = view::keyed_children(ui, dom.tiles, rows, &mut ps.lists.tiles, |doc, _| {
		let t = doc.create(Tag::Div);
		doc.add_class(t, "pk-cell");
		doc.set_attr(t, "role", "option");
		doc.set_attr(t, "data-pk", "row");
		t
	});
	for (t, (id, item, facts)) in due {
		ui.set_attr(t, "id", format!("pk-{id}"));
		ui.set_attr(t, "data-v", id);
		ui.toggle_class(t, "off", item.disabled.is_some());
		set_attr_opt(ui, t, "aria-disabled", item.disabled.is_some().then_some("true"));
		set_attr_opt(ui, t, "data-icon", item.icon.map(Icon::name));
		set_attr_opt(ui, t, "data-tone", item.tone.as_deref());
		let parts = item
			.icon
			.map(|_| (("pk-cell-ic", None), None))
			.into_iter()
			.chain([(("pk-cell-l", None), None)])
			.chain(facts.iter().enumerate().filter_map(|(i, fact)| {
				Some((
					(if i == 0 { "pk-cell-s" } else { "pk-cell-n" }, Some(ps.columns[i].id.clone())),
					Some(fact.as_ref()?),
				))
			}));
		let rows = parts.map(|(key, fact)| {
			let class = key.0;
			(key, (class, fact))
		});
		for (node, (class, fact)) in
			view::keyed_rows(ui, t, rows, |ui, &(class, _)| el(ui, t, Tag::Span, class))
		{
			if let Some(fact) = fact {
				render_fact(ui, node, fact);
			} else if class == "pk-cell-ic" {
				chips::set_icon(ui, node, item.icon);
			} else {
				text::render(ui, node, &item.label);
			}
		}
	}
	mark_tiles(ui, ps);
}

/// Writes `fact` into `e`: its spans, a number compact.
fn render_fact(ui: &mut Document, e: NodeId, fact: &Fact) {
	match fact {
		Fact::Text(spans) => text::render(ui, e, spans),
		Fact::Num(v) => ui.set_text(e, &compact(*v)),
	}
}

/// The tile description line's last drawn content, so the line under the
/// tiles is rebuilt only when what it shows changes (not on every hover).
#[derive(Default, PartialEq)]
pub(super) struct Desc {
	/// The shown item's icon.
	icon:   Option<&'static str>,
	/// Its first column's fact.
	short:  Option<Fact>,
	/// Its detail line.
	detail: Vec<Span>,
}

/// Lights `ps`'s selected tile (`.sel`) and the one under the pointer
/// (`.hot`), and writes the line under the tiles for the hovered one, else
/// the selected one: its short name, then its `detail`.
pub(super) fn mark_tiles(ui: &mut Document, ps: &mut PickerState) {
	let Some(dom) = ps.dom else { return };
	let is = |v: Option<&str>, id: Option<&String>| v.is_some() && v == id.map(String::as_str);
	for t in ui.children(dom.tiles).to_vec() {
		let v = ui
			.attr(t, "data-v")
			.and_then(|v| v.text())
			.map(|v| v.into_owned());
		let sel = is(v.as_deref(), ps.selected.as_ref());
		ui.toggle_class(t, "sel", sel);
		ui.set_attr(t, "aria-selected", if sel { "true" } else { "false" });
		ui.toggle_class(t, "hot", is(v.as_deref(), ps.hot.as_ref()));
	}
	let shown = ps
		.hot
		.iter()
		.chain(&ps.selected)
		.find_map(|id| ps.items.get(id));
	let icon = shown.and_then(|i| i.icon).map(Icon::name);
	let desc = Desc {
		icon,
		short: ps
			.columns
			.first()
			.and_then(|c| shown.and_then(|i| i.fact(&c.id)))
			.cloned(),
		detail: shown.map(|i| i.detail.clone()).unwrap_or_default(),
	};
	if ps.desc.as_ref() == Some(&desc) {
		return;
	}
	set_attr_opt(ui, dom.tdesc, "data-icon", icon);
	let parts = desc
		.short
		.as_ref()
		.map(|_| (Tag::Span, "k"))
		.into_iter()
		.chain(shown.map(|_| (Tag::Span, "d")));
	for (node, part) in view::slots(ui, dom.tdesc, parts) {
		if part == "d" {
			text::render(ui, node, &desc.detail);
		} else if let Some(short) = &desc.short {
			render_fact(ui, node, short);
		}
	}
	ps.desc = Some(desc);
}

/// The chip strip docked above the action bar.
/// Its label (when it has one) and its chips keep their elements: a chip is
/// keyed by id, an unchanged one untouched (focus, hover with it), a
/// changed one redrawn in place; clicks reach them through the `data-pk`
/// delegation.
fn draw_strip(
	ui: &mut Document,
	dom: Dom,
	strip: Option<Props<'_>>,
	drawn: &mut view::KeyedDrawn<String, Value>,
) {
	let Some(s) = strip else {
		ui.add_class(dom.strip, "sf-hidden");
		return;
	};
	ui.remove_class(dom.strip, "sf-hidden");
	let label = s.text("label");
	// The label (`false`) when it has one, then the chips' row (`true`).
	let parts = (!label.is_empty())
		.then_some(false)
		.into_iter()
		.chain([true])
		.map(|chips| (chips, chips));
	let parts = view::keyed_rows(ui, dom.strip, parts, |doc, &chips| {
		let part = doc.create(if chips { Tag::Div } else { Tag::Span });
		doc.add_class(
			part,
			if chips {
				"pk-strip-chips"
			} else {
				"pk-strip-l"
			},
		);
		part
	});
	let mut chips_el = None;
	for (part, chips) in parts {
		if chips {
			chips_el = Some(part);
		} else {
			text::render(ui, part, &label);
		}
	}
	let Some(chips_el) = chips_el else { return };
	let selected = s.str("selected");
	let rows = s.arr("items").iter().filter_map(|c| {
		let id = c.get("id")?.as_str()?;
		c.is_object().then(|| (id.to_owned(), c.clone()))
	});
	let due = view::keyed_children(ui, chips_el, rows, drawn, |doc, _| {
		let b = doc.create(Tag::Button);
		doc.add_class(b, "pk-schip");
		doc.set_attr(b, "role", "switch");
		doc.set_attr(b, "data-pk", "strip");
		b
	});
	for (b, c) in due {
		let Some(c) = c.as_object().map(Props) else {
			continue;
		};
		let Some(id) = c.str("id") else { continue };
		let on = c.flag("on");
		ui.toggle_class(b, "on", on);
		ui.set_attr(b, "aria-checked", if on { "true" } else { "false" });
		ui.set_attr(b, "data-v", id.to_owned());
		let parts = c
			.str("dot")
			.map(|_| (Tag::I, "pk-cdot"))
			.into_iter()
			.chain([(Tag::Span, "lbl")]);
		for (node, part) in view::slots(ui, b, parts) {
			if part == "lbl" {
				text::render(ui, node, &c.text("label"));
			} else if let Some(dot) = c.str("dot") {
				fill_chip_dot(ui, node, dot);
			}
		}
	}
	// The selected chip is presentation: patch the kept chips in place, so
	// moving the selection redraws no chip's content.
	for b in ui.children(chips_el).to_vec() {
		let sel = ui.attr(b, "data-v").and_then(|v| v.text()).as_deref() == selected;
		ui.toggle_class(b, "sel", sel);
	}
}

/// Loading skeleton, error card and empty states in the list area.
fn draw_state(ui: &mut Document, dom: Dom, p: Props<'_>, state: &str, empty: bool) {
	let action = |ui: &mut Document, b: NodeId, id: &str, label: &str, keys: &[String]| {
		ui.set_attr(b, "data-pk", "act");
		ui.set_attr(b, "data-v", id.to_owned());
		let children = std::iter::once((b, None, ()))
			.chain((!keys.is_empty()).then(|| (b, Some(keys.to_vec()), ())));
		ui.reconcile_children(
			b,
			children,
			|ui, _, k, _| {
				if k.is_none() {
					text_el(ui, b, "lbl", label)
				} else {
					keycaps(ui, b, keys);
					*ui.children(b).last().expect("action keycaps")
				}
			},
			|ui, el, k, _| {
				if k.is_none() {
					ui.set_text(el, label);
				}
			},
		);
	};
	let find_action = |pred: &dyn Fn(Props<'_>) -> bool| {
		p.arr("actions")
			.iter()
			.filter_map(|a| a.as_object().map(Props))
			.find(|a| pred(*a))
			.and_then(|a| {
				let keys = a
					.arr("keys")
					.iter()
					.filter_map(Value::as_str)
					.map(str::to_owned)
					.collect::<Vec<_>>();
				Some((a.str("id")?.to_owned(), a.str("label").unwrap_or("").to_owned(), keys))
			})
	};
	let (class, count) = match state {
		"loading" => ("pk-sk", SKELETON_ROWS),
		"error" => ("pk-err", 1),
		_ if empty => ("pk-empty", 1),
		_ => ("", 0),
	};
	ui.toggle_class(dom.state, "sf-hidden", count == 0);
	ui.toggle_class(dom.state, "loading", class == "pk-sk");
	ui.toggle_class(dom.state, "error", class == "pk-err");
	ui.toggle_class(dom.state, "empty", class == "pk-empty");
	set_attr_opt(ui, dom.state, "aria-busy", (class == "pk-sk").then_some("true"));
	let parts = std::iter::repeat_n((Tag::Div, class), count);
	for (i, (card, class)) in view::slots(ui, dom.state, parts).enumerate() {
		if class == "pk-sk" {
			skeleton_bars(ui, card, i);
			continue;
		}
		let error = class == "pk-err";
		let q = p.str("query").unwrap_or("").trim();
		let noun = p.str("noun").unwrap_or("items");
		let button = if error {
			ui.set_attr(card, "role", "alert");
			find_action(&|a| a.str("id") == Some("retry")).map(|(id, label, keys)| {
				(
					id,
					if label.is_empty() {
						"Retry".to_owned()
					} else {
						label
					},
					keys,
				)
			})
		} else if q.is_empty() {
			find_action(&|a| a.arr("keys").iter().any(|k| k.as_str() == Some("tab")))
		} else {
			Some(("clear".to_owned(), tr!("picker_render.clear_search").into_owned(), vec![
				"esc".to_owned(),
			]))
		};
		let parts = [
			error.then_some((Tag::Span, "ic")),
			Some(if error {
				(Tag::Div, "msg")
			} else if q.is_empty() {
				(Tag::Div, "t")
			} else {
				(Tag::Span, "t")
			}),
			button.as_ref().map(|_| (Tag::Button, "pk-btn")),
		];
		for (node, part) in view::slots(ui, card, parts.into_iter().flatten()) {
			match part {
				"ic" => chips::set_icon(ui, node, Some(Icon::Warn)),
				"msg" => text::render(ui, node, &p.text("message")),
				"pk-btn" => {
					if let Some((id, label, keys)) = &button {
						action(ui, node, id, label, keys);
					}
				},
				_ if !q.is_empty() => {
					ui.set_text(node, &tr!("picker_render.no_matches", noun = noun, query = q))
				},
				_ => {
					let empty = p.text("empty");
					if empty.is_empty() {
						ui.set_text(node, &tr!("picker_render.no_items", noun = noun));
					} else {
						text::render(ui, node, &empty);
					}
				},
			}
		}
	}
}
