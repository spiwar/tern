//! `tool` (`docs/src/elements/work.md`): one tool call as data for the
//! head plus generic children for the body.
//!
//! The kind draws the head (icon, verb, target, meta, badges, note, exit
//! chip, timer, status glyph, chevron, hover actions), the single frame (or
//! none, `frame:"inline"`) and the status motion, and it flattens the body:
//! nested `card`/`tool` children render as borderless sections (the sheet
//! `omp-tools.css` strips their rings), so a call never shows a frame inside
//! a frame.
//!
//! DOM: `div.sf-tool.{card|inline}.st-<status>[.clamp-children][.expired]
//! [data-tk=<targetKind>] >
//! [div.sf-tool-head(role=button when collapsible) >
//! [span.sf-tool-ic, span.sf-tool-title, span.sf-tool-target.<kind>,
//! span.sf-tool-meta…, span.sf-badge…, span.sf-tool-sp, span.sf-tool-note,
//! span.sf-chip.st-error (exit), span.sf-tool-time, span.sf-tool-st (error
//! and cancelled glyphs; a running tool's icon breathes instead),
//! span.sf-chev, button.sf-tool-copy, span.sf-tool-acts > button…],
//! div.sf-tool-body, button.sf-tool-more]`.
//!
//! `expired` (a call that ran out its time with nothing to show, a `wait`
//! that timed out) strikes the icon through.
//!
//! An IRC send ([`irc::is_tool`]) is also `.sf-irc[data-irc=out]` with the
//! chat icon and `span.sf-irc-preview` (its first line) after the title; it
//! never clamps, and folds by itself once settled.
//!
//! A `command` prop (else a `command` target) gets a Copy command button
//! (shown on hover, like the actions) that copies the raw command line.
//!
//! Collapse is the same local, sibling-key-remembered state as cards:
//! collapsed with `preview:{lines}` the body is clamped to its first lines
//! under a bottom fade ("N more lines"); with `preview:{tail}` to its last
//! lines under a top fade ("N earlier lines · Show all ⌃O"); with
//! `preview:"children"` it stays whole (class `clamp-children`) and the
//! children's own previews clamp instead; with none it hides. The clamp is
//! decided in [`fit`]. A collapsible tool is a disclosure for the previews
//! inside it ([`Cx::opened`]): whenever its open state flips they refit.

use serde_json::Value;
use stencil_i18n::tr;
use stencil_kit::{Kbd, keycap};
use stencil_term::{Kind, Node, surface::Derived};
use stencil_ui::{Document, EventKind, Key, NodeId, Tag, css::Length};
use tern_icons::Icon;

use crate::{
	clock::{Format, Timer},
	icons, irc,
	kinds::{chips, layout},
	props::Props,
	text::{self, Span},
	view::{self, Cx, FitWhen, LocalKey, Mounted, Output, Pass, State, local_key},
};

/// How a collapsed body is clamped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Preview {
	/// Hidden.
	#[default]
	None,
	/// The first N lines.
	Lines(usize),
	/// The last N lines.
	Tail(usize),
	/// Whole: the children's own previews clamp.
	Children,
}

/// A wait with a result preview already shows its jobs, agents, or output in
/// its body.
pub(crate) fn wait_with_details(p: Props<'_>) -> bool {
	p.str("name") == Some("wait") && p.str("preview") == Some("children")
}

/// A single-job Wait carries the job's name as its title and discloses its
/// output without a body preview.
pub(crate) fn wait_output_only(p: Props<'_>) -> bool {
	p.str("name") == Some("wait") && p.str("preview") == Some("none") && p.flag("collapsible")
}

/// A drawn tool.
#[derive(Default)]
struct Tool {
	/// The head row.
	head:        Option<NodeId>,
	/// The head's text parts (title … note, rebuilt per props pass).
	line:        Option<NodeId>,
	/// The icon holder.
	icon:        Option<NodeId>,
	/// The timer.
	time:        Option<NodeId>,
	/// The status glyph holder.
	glyph:       Option<NodeId>,
	/// Hover actions.
	acts:        Option<NodeId>,
	/// The Copy command button.
	copy:        Option<NodeId>,
	/// The raw command line Copy command copies (`command`, else a
	/// `command` target).
	cmd:         Option<String>,
	/// The body (children slot).
	body:        Option<NodeId>,
	/// The clamp affordance.
	more:        Option<NodeId>,
	/// The hidden line count span inside `more`.
	more_n:      Option<NodeId>,
	/// Hidden line count and tail/head wording last drawn in the affordance.
	more_at:     Option<(usize, bool)>,
	/// Epoch-stamped props cache.
	props:       Derived<()>,
	/// Icon and status drawn.
	shown:       (Option<Icon>, String),
	/// `--sf-clamp` CSS px currently set on `body`.
	clamp_px:    Option<f32>,
	/// The path target whose open handlers are bound.
	path_bound:  Option<NodeId>,
	/// The hover actions drawn, keyed by (id, label, keys): a button
	/// lives as long as what it says and sends.
	shown_acts:  view::KeyedDrawn<(String, String, Vec<String>), (String, String, Vec<String>)>,
	/// The head line's runs drawn, keyed by part and content: a run kept
	/// keeps its element and content.
	shown_runs:  view::KeyedDrawn<(Run, usize, String), (Run, String, Option<Value>)>,
	/// The node's sibling-scoped local-state identity.
	key:         LocalKey<'static>,
	/// Whether the head toggles.
	collapsible: bool,
	/// Collapsed now.
	collapsed:   bool,
	/// The collapsed clamp.
	preview:     Preview,
	/// The `collapsed` prop last seen.
	prop:        Option<bool>,
	/// How far (px) the tail clamp lifts the body's content (0 unclamped).
	lift:        f32,
	/// The approval panel (`status:"ask"`).
	ask:         Option<NodeId>,
	/// What the panel was last built from (look and `ask` props).
	ask_sig:     String,
	/// Generation counter for reconciling `ask` children.
	ask_seq:     u64,
	/// The scope radios drawn (scope id, element).
	scopes:      Vec<(String, NodeId)>,
	/// The scope picked (locally, or the program's `ask.scope`).
	scope:       Option<String>,
	/// The `ask.scope` prop last seen.
	scope_prop:  Option<String>,
	/// The message's first line after the title (IRC sends, [`irc`]).
	irc_preview: Option<NodeId>,
	/// The auto-fold is armed or decided ([`irc::schedule_fold`]).
	irc_armed:   bool,
}

/// The approval looks (`confirm`).
const CONFIRMS: &[&str] = &["card", "strip", "scopes"];

/// Statuses the head knows.
const STATUSES: &[&str] = &["pending", "running", "done", "error", "cancelled", "ask"];

/// Builds or patches a tool node (see the module docs).
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	if pass.first {
		build(cx, node.id(), m);
	}
	let epoch = cx.doc().node_epoch(node);
	let force = cx.st.look.force;
	let props_due = {
		let s = m.state::<Tool>();
		if force {
			s.props.clear();
		}
		if s.props.get(epoch).is_none() {
			s.props.set(epoch, ());
			true
		} else {
			false
		}
	};
	if props_due {
		props(cx, node, m, pass.first);
	}
	if irc::is_tool(node) {
		arm_irc(cx, node, m, pass.first);
	}
	if let Some(slot) = m.get::<Tool>().and_then(|s| s.irc_preview) {
		let line = irc::preview_line(cx.doc(), node);
		if cx.ui.text_content(slot) != line {
			cx.ui.set_text(slot, &line);
		}
		cx.ui.toggle_class(slot, "sf-hidden", line.is_empty());
	}
	let collapsed = m.get::<Tool>().is_some_and(|s| s.collapsible) && cx.collapsed(node);
	let flipped = !pass.first && m.get::<Tool>().is_some_and(|s| s.collapsed != collapsed);
	apply_collapsed(cx.ui, m, collapsed);
	let body = m.state::<Tool>().body;
	// Collapsed with no preview, the body is `display: none`: nothing below
	// the head draws, so its children are not mounted now. They mount on
	// demand when the head expands the tool and this runs again with
	// `collapsed == false` (a local `toggle` re-renders the node), and are
	// released here once it collapses back.
	let hide_body = collapsed && m.get::<Tool>().is_some_and(|s| s.preview == Preview::None);
	if hide_body {
		for kid in std::mem::take(&mut m.kids) {
			view::release(cx.ui, cx.st, cx.surface.doc(), &kid, node.id());
		}
	} else {
		let ids = node.children();
		let previews = m
			.get::<Tool>()
			.is_some_and(|s| s.collapsed && matches!(s.preview, Preview::Lines(_) | Preview::Tail(_)));
		if pass.first && previews {
			// Clamped by what its content is estimated to take, so its first
			// style pass already has what the first fit would add after it and
			// restyle the whole card for; that fit corrects a wrong guess.
			let estimate = layout::estimated_height(cx, ids.iter().map(|id| &**id), cx.st.line);
			clamp(cx, m, Some(estimate));
		}
		if let Some(body) = body {
			cx.place_children_into(body, ids, &mut m.kids);
			divide(cx, &m.kids);
		}
	}
	if flipped {
		// Previews below follow the open state (the program set `collapsed`).
		cx.st.refit_below(&m.kids);
	}
	m.slot = body;
	// `fit` only clamps the body, which is hidden (and childless) here.
	m.fit = (!hide_body).then_some(FitWhen { resize: true, ..FitWhen::default() });
}

/// Decides IRC send `node`'s fold once it settles: drawn already old as it
/// first draws (a resumed session) it starts folded, else it folds by itself
/// ([`irc::schedule_fold`]). Not when the user or the program decided.
fn arm_irc(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, first: bool) {
	let settled = Props(node.props())
		.str("status")
		.filter(|s| STATUSES.contains(s))
		.is_some_and(|s| !matches!(s, "pending" | "running" | "ask"));
	let s = m.state::<Tool>();
	if !settled || !s.collapsible || s.prop.is_some() || s.irc_armed {
		return;
	}
	s.irc_armed = true;
	if cx.st.local.collapsed.get(&s.key).is_some() {
		return;
	}
	let key = s.key.clone();
	if first && irc::is_historical(cx.doc(), node) {
		cx.st.local.collapsed.insert(key, true);
	} else {
		irc::schedule_fold(cx, node.id(), key, m.el);
	}
}

/// Classes the body's children by their visible neighbors. A `text` between
/// two `code` runs is their elision (omp's `…` where line numbers jump):
/// `sf-tool-gap`, the run above it `sf-tool-cont`, so a sheet can keep the
/// runs and gaps in one well. Any other child whose kind differs from the one
/// before it gets `sf-tool-hr`: the sheet draws a hairline above it (code |
/// output | stats).
fn divide(cx: &mut Cx<'_>, kids: &[String]) {
	let mut shown: Vec<(NodeId, Kind)> = Vec::with_capacity(kids.len());
	for id in kids {
		let (Some(node), Some(el)) = (cx.doc().get(id), cx.st.nodes.get(id).map(|k| k.el)) else {
			continue;
		};
		if Props(node.props()).flag("hidden") {
			for class in ["sf-tool-hr", "sf-tool-gap", "sf-tool-cont"] {
				cx.ui.toggle_class(el, class, false);
			}
		} else {
			shown.push((el, node.kind()));
		}
	}
	let kind = |i: usize| shown.get(i).map(|s| s.1);
	let gap = |i: usize| {
		kind(i) == Some(Kind::Text)
			&& i.checked_sub(1).and_then(kind) == Some(Kind::Code)
			&& kind(i + 1) == Some(Kind::Code)
	};
	for (i, &(el, k)) in shown.iter().enumerate() {
		let is_gap = gap(i);
		let resumes = i > 0 && gap(i - 1);
		let hr = !is_gap && !resumes && i.checked_sub(1).and_then(kind).is_some_and(|p| p != k);
		cx.ui.toggle_class(el, "sf-tool-hr", hr);
		cx.ui.toggle_class(el, "sf-tool-gap", is_gap);
		cx.ui
			.toggle_class(el, "sf-tool-cont", k == Kind::Code && gap(i + 1));
	}
}

/// Mounts the skeleton and its handlers.
fn build(cx: &mut Cx<'_>, id: &str, m: &mut Mounted) {
	let ui = &mut *cx.ui;
	// Every element is built detached and appended once: drawing a class,
	// attr, or child on one already under `m.el` would restyle its ancestors
	// on each call.
	let head = detached(ui, Tag::Div, "sf-tool-head");
	let icon = el(ui, head, Tag::Span, "sf-tool-ic");
	ui.set_attr(icon, "aria-hidden", "true");
	let line = el(ui, head, Tag::Span, "sf-tool-line");
	let time = el(ui, head, Tag::Span, "sf-tool-time");
	let glyph = el(ui, head, Tag::Span, "sf-tool-st");
	ui.set_attr(glyph, "aria-hidden", "true");
	let chev = el(ui, head, Tag::Span, "sf-chev");
	ui.set_attr(chev, "aria-hidden", "true");
	chips::set_icon(ui, chev, Some(Icon::Chev));
	let copy = el(ui, head, Tag::Button, "sf-tool-copy");
	ui.add_class(copy, "sf-hidden");
	ui.set_attr(copy, "title", tr!("tool.copy_command"));
	ui.set_attr(copy, "aria-label", tr!("tool.copy_command"));
	chips::append_icon(ui, copy, Icon::Copy);
	let acts = el(ui, head, Tag::Span, "sf-tool-acts");
	let ask = detached(ui, Tag::Div, "sf-tool-ask");
	ui.add_class(ask, "sf-hidden");
	let body = detached(ui, Tag::Div, "sf-tool-body");
	let more = detached(ui, Tag::Button, "sf-tool-more");
	for e in [head, ask, body, more] {
		ui.append(m.el, e);
	}
	m.state = Some(Box::new(Tool {
		head: Some(head),
		line: Some(line),
		icon: Some(icon),
		time: Some(time),
		glyph: Some(glyph),
		acts: Some(acts),
		copy: Some(copy),
		body: Some(body),
		more: Some(more),
		ask: Some(ask),
		..Tool::default()
	}));
	let key = id.to_owned();
	cx.on(copy, EventKind::Click, move |st: &mut State, _ui, ev| {
		ev.stop();
		let Some(text) = st
			.nodes
			.get(&key)
			.and_then(|m| m.get::<Tool>())
			.and_then(|s| s.cmd.clone())
		else {
			return;
		};
		st.out.push(Output::Copy { text, node: Some(key.clone()) });
		st.dirty = true;
	});
	let key = id.to_owned();
	cx.on(more, EventKind::Click, move |st: &mut State, ui, ev| {
		ev.stop();
		st.toggle(ui, &key);
	});
	let key = id.to_owned();
	cx.on(head, EventKind::Click, move |st: &mut State, ui, ev| {
		let collapsible = st
			.nodes
			.get(&key)
			.and_then(|m| m.get::<Tool>())
			.is_some_and(|s| s.collapsible);
		// A drag that selected the command (to copy it) leaves the tool as it
		// is.
		if collapsible && !ev.mods.primary && !view::click_selected(ui) {
			st.toggle(ui, &key);
		}
	});
	let key = id.to_owned();
	cx.on(head, EventKind::KeyDown, move |st: &mut State, ui, ev| {
		// Enter on a focused head button presses the button, not the head.
		if ev.target == head && matches!(ev.key, Some(Key::Enter | Key::Space)) {
			ev.prevent();
			st.toggle(ui, &key);
		}
	});
}

/// Creates a `tag` element with `class`, detached (the caller appends it).
fn detached(ui: &mut Document, tag: Tag, class: &str) -> NodeId {
	let e = ui.create(tag);
	ui.add_class(e, class);
	e
}

/// A run of a tool's head line, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Run {
	Title,
	/// An irc tool's latest line ([`irc::preview_line`]).
	Preview,
	Target,
	Meta,
	Badge,
	Language(Icon),
	Spacer,
	Note,
	Exit,
	/// "Needs your approval" while a card asks.
	Ask,
	Approved,
}

impl Run {
	/// Its element's classes.
	const fn classes(self) -> &'static [&'static str] {
		match self {
			Self::Title => &["sf-tool-title"],
			Self::Preview => &["sf-irc-preview", "sf-hidden"],
			Self::Target => &["sf-tool-target"],
			Self::Meta => &["sf-tool-meta"],
			Self::Badge => &["sf-badge"],
			Self::Language(_) => &["sf-tool-language"],
			Self::Spacer => &["sf-tool-sp"],
			Self::Note => &["sf-tool-note"],
			Self::Exit => &["sf-chip", "st-error", "sf-tool-exit"],
			Self::Ask => &["sf-tool-askchip"],
			Self::Approved => &["sf-tool-approved"],
		}
	}
}

/// Creates a `tag` element with `class` under `parent`.
fn el(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let e = ui.create(tag);
	ui.add_class(e, class);
	ui.append(parent, e);
	e
}

/// Applies the head props.
fn props(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, first: bool) {
	let p = Props(node.props());
	let id = node.id().to_owned();
	let el_ = m.el;
	let status = p
		.str("status")
		.filter(|s| STATUSES.contains(s))
		.unwrap_or("pending");
	let inline = p.str("frame") == Some("inline");
	let name = p.str("name").unwrap_or_default();
	let tk = p.str("targetKind").unwrap_or("text");
	let now = cx.env.now;
	// Timer: live while running, frozen `took` after (quiet under 1s).
	let age = p.num("age");
	let took = p.num("took");
	#[expect(clippy::cast_precision_loss, reason = "ms ages far below 2^52")]
	let live_age = node
		.age_at(cx.env.surfaces.clock())
		.map(|a| a as f64)
		.or(age);
	let timer = match status {
		"running" | "pending" => live_age.map(|a| Timer::new(now, a, None, Format::Short)),
		_ => took
			.or(age)
			.map(|t| Timer::new(now, t, Some(t), Format::Short)),
	};
	let ui = &mut *cx.ui;
	for st in STATUSES {
		ui.toggle_class(el_, &format!("st-{st}"), *st == status);
	}
	ui.toggle_class(el_, "inline", inline);
	ui.toggle_class(el_, "card", !inline);
	ui.toggle_class(el_, "expired", p.flag("expired"));
	ui.set_attr(el_, "data-tk", tk.to_owned());
	// `title` is the head verb here, not the common tooltip the view set.
	ui.remove_attr(el_, "title");
	let is_irc = irc::is_tool(node);
	ui.toggle_class(el_, "sf-irc", is_irc);
	if is_irc {
		ui.set_attr(el_, "data-irc", "out");
	} else {
		ui.remove_attr(el_, "data-irc");
	}
	let s = m.state::<Tool>();
	s.key = local_key(node).into_owned();
	s.collapsible = p.flag("collapsible");
	let prop = p.bool("collapsed");
	if prop != s.prop {
		s.prop = prop;
		if !first {
			cx.st.local.collapsed.remove(&s.key);
		}
	}
	// An IRC send folds to its head line, never to a clamped preview.
	s.preview = match p.get("preview").filter(|_| !is_irc) {
		Some(Value::String(v)) if v == "children" => Preview::Children,
		Some(Value::Object(o)) => {
			let o = Props(o);
			if let Some(n) = o.count("tail").filter(|&n| n > 0) {
				Preview::Tail(n)
			} else {
				o.count("lines")
					.filter(|&n| n > 0)
					.map_or(Preview::None, Preview::Lines)
			}
		},
		_ => Preview::None,
	};
	let output_wait = wait_output_only(p);
	ui.toggle_class(el_, "collapsible", s.collapsible);
	ui.toggle_class(el_, "tail", matches!(s.preview, Preview::Tail(_)));
	ui.toggle_class(el_, "clamp-children", s.preview == Preview::Children);
	ui.toggle_class(el_, "single-job-wait", output_wait);
	let (Some(head), Some(line), Some(icon_el), Some(time), Some(glyph), Some(acts)) =
		(s.head, s.line, s.icon, s.time, s.glyph, s.acts)
	else {
		return;
	};
	// Copy command: the raw command line, whole however the head shows it.
	s.cmd = match (p.str("command"), p.get("target"), tk) {
		(Some(cmd), ..) if !cmd.is_empty() => Some(cmd.to_owned()),
		(_, Some(Value::String(raw)), "command") if !raw.is_empty() => Some(raw.clone()),
		_ => None,
	};
	if let Some(copy) = s.copy {
		ui.toggle_class(copy, "sf-hidden", s.cmd.is_none());
	}
	// Icon from the name (mcp and unknown tools: the plug); an IRC send has
	// the incoming messages' chat icon.
	let icon = if is_irc {
		Some(Icon::Message)
	} else {
		icons::for_role(&format!("omp.tool.{name}"))
	};
	if icon != s.shown.0 {
		chips::set_icon(ui, icon_el, icon);
		s.shown.0 = icon;
	}
	// Running has no glyph: the icon itself breathes (`omp-tools.css`).
	if s.shown.1 != status {
		#[derive(Clone, Copy, PartialEq, Eq, Hash)]
		enum GlyphKey {
			Error,
			Cancelled,
		}
		let key = match status {
			"error" => Some(GlyphKey::Error),
			"cancelled" => Some(GlyphKey::Cancelled),
			_ => None,
		};
		ui.reconcile_children(
			glyph,
			key.into_iter().map(|k| (glyph, k, ())),
			|doc, parent, &k, ()| match k {
				GlyphKey::Error => chips::append_icon(doc, parent, Icon::XCircle),
				GlyphKey::Cancelled => chips::append_icon(doc, parent, Icon::SlashCircle),
			},
			|_, _, _, ()| {},
		);
		status.clone_into(&mut s.shown.1);
	}
	let confirm = p
		.str("confirm")
		.filter(|c| CONFIRMS.contains(c))
		.unwrap_or("card");
	let intent = p.str("intent").map(str::trim).filter(|s| !s.is_empty());
	let wait_details = wait_with_details(p);
	let title = if wait_details {
		intent.into_iter().map(Span::plain).collect()
	} else {
		p.text("title")
	};
	let target = p.text("target");
	let href = match p.get("target") {
		Some(Value::String(raw)) if tk == "path" => {
			// omp's read takes a question about the file after its path
			// (`shot.png?q=…`), and sends the file's own `href` only once read.
			let file = if name == "read" {
				raw.split_once("?q=").map_or(raw.as_str(), |(file, _)| file)
			} else {
				raw
			};
			Some(path_href(file, p.str("href"), p.arr("meta")))
		},
		_ => None,
	};
	// Each run is keyed by its part and its content (a meta or badge by
	// place and value, the target by its kind, link and text, the title,
	// note, exit and approval by their own text): a run kept keeps its
	// element and its content, so a props pass that leaves the line alone
	// redraws nothing (`Run::Preview`'s element is filled by `render`).
	let title_tok = if wait_details {
		intent.unwrap_or_default().to_owned()
	} else {
		p.get("title").map(ToString::to_string).unwrap_or_default()
	};
	let mut runs: Vec<((Run, usize, String), Option<Value>)> =
		vec![((Run::Title, usize::from(wait_details), title_tok), None)];
	if is_irc {
		runs.push(((Run::Preview, 0, String::new()), None));
	}
	if !target.is_empty() {
		let link = href.clone().unwrap_or_default();
		let raw = p.get("target").map(ToString::to_string).unwrap_or_default();
		let href_attr = p.str("href").unwrap_or_default();
		runs.push(((Run::Target, 0, format!("{tk}\u{1f}{link}\u{1f}{raw}\u{1f}{href_attr}")), None));
	}
	let metas = p
		.arr("meta")
		.iter()
		.filter(|meta| !Span::parse(meta).is_empty());
	runs.extend(
		metas
			.enumerate()
			.map(|(i, meta)| ((Run::Meta, i, meta.to_string()), Some(meta.clone()))),
	);
	let badges = p
		.arr("badges")
		.iter()
		.filter_map(|b| Some((b, b.get("text")?.as_str()?)));
	runs.extend(
		badges
			.enumerate()
			.map(|(i, (badge, label))| match (name, label) {
				("eval", "python") => {
					((Run::Language(Icon::AppPython), i, String::from("Python")), None)
				},
				("eval", "js") => {
					((Run::Language(Icon::MiJavascript), i, String::from("JavaScript")), None)
				},
				_ => ((Run::Badge, i, badge.to_string()), Some(badge.clone())),
			}),
	);
	runs.push(((Run::Spacer, 0, String::new()), None));
	let note = p.text("note");
	if !note.is_empty() {
		let note_tok = p.get("note").map(ToString::to_string).unwrap_or_default();
		runs.push(((Run::Note, 0, note_tok), None));
	}
	if let Some(code) = p.num("exit").filter(|c| *c != 0.0) {
		runs.push(((Run::Exit, 0, code.to_string()), None));
	}
	if status == "ask" && confirm == "card" {
		runs.push(((Run::Ask, 0, String::new()), None));
	}
	let approved = p.str("approved").and_then(approved_word);
	if let Some(word) = &approved {
		let kind = p.str("approved").unwrap_or_default();
		runs.push(((Run::Approved, 0, format!("{word}\u{1f}{kind}")), None));
	}
	let rows = runs
		.into_iter()
		.map(|((run, i, tag), v)| ((run, i, tag.clone()), (run, tag, v)));
	let due = view::keyed_children(ui, line, rows, &mut s.shown_runs, |doc, (run, tag, _)| {
		let el = match run {
			Run::Exit => doc.mount_component::<stencil_kit::Chip<()>>(
				line,
				stencil_kit::Chip::default().label(tr!("tool.exit_code", code = tag)),
			),
			Run::Ask => {
				let chip = doc.mount_component::<stencil_kit::Chip<()>>(
					line,
					stencil_kit::Chip::default().label(tr!("tool.needs_your_approval")),
				);
				let dot = detached(doc, Tag::I, "dot");
				doc.insert_before(chip, dot, doc.children(chip).first().copied());
				chip
			},
			Run::Approved => {
				let denied = p.str("approved") == Some("denied");
				let chip = doc.mount_component::<stencil_kit::Chip<()>>(
					line,
					stencil_kit::Chip::default()
						.icon(if denied {
							Icon::SlashCircle
						} else {
							Icon::Check
						})
						.label(approved.as_deref().expect("approval run has a label")),
				);
				doc.set_attr(chip, "data-tone", if denied { "bad" } else { "ok" });
				chip
			},
			_ => doc.create(Tag::Span),
		};
		for class in run.classes() {
			doc.add_class(el, class);
		}
		if *run == Run::Target
			&& let Some((tk, _)) = tag.split_once('\u{1f}')
			&& !tk.is_empty()
		{
			doc.add_class(el, tk);
		}
		el
	});
	if !is_irc {
		s.irc_preview = None;
	}
	let mut path_link = None;
	for (r, (run, tag, value)) in due {
		match run {
			Run::Title => text::render(ui, r, &title),
			// Filled in by `render`, which redraws it as the body changes too.
			Run::Preview => s.irc_preview = Some(r),
			Run::Target => {
				match (p.get("target"), tk) {
					(Some(Value::String(raw)), "command") => command(ui, r, raw),
					(Some(Value::String(raw)), "path") => {
						path(ui, r, raw);
						ui.set_attr(r, "role", "button");
						ui.set_attr(r, "tabindex", "0");
						path_link = href.clone().map(|href| (r, href));
					},
					(Some(Value::String(raw)), "pattern" | "query") => {
						let q = el(ui, r, Tag::Span, "q");
						ui.append_text(q, "\u{201c}");
						ui.append_text(r, raw);
						let q = el(ui, r, Tag::Span, "q");
						ui.append_text(q, "\u{201d}");
					},
					_ => text::append(ui, r, &target),
				}
				// The tool's `href` (on its element: ⌘-click anywhere opens
				// it) is shown as the target's link.
				match p.str("href") {
					Some(href) => ui.set_attr(r, "title", text::link_title(href)),
					None => ui.remove_attr(r, "title"),
				}
			},
			Run::Meta => {
				let Some(meta) = value.as_ref() else { continue };
				match meta {
					Value::String(raw) => meta_text(ui, r, raw),
					_ => text::append(ui, r, &Span::parse(meta)),
				}
			},
			Run::Badge => {
				let Some(b) = value.as_ref().and_then(Value::as_object).map(Props) else {
					continue;
				};
				stencil_kit::Badge::new(b.str("text").unwrap_or_default()).mount_into(ui, r);
				match b.tone() {
					Some(tone) => ui.set_attr(r, "data-tone", tone.to_owned()),
					None => ui.remove_attr(r, "data-tone"),
				}
				match b.str("title") {
					Some(title) => ui.set_attr(r, "title", title.to_owned()),
					None => ui.remove_attr(r, "title"),
				}
			},
			Run::Language(icon) => {
				ui.set_attr(r, "role", "img");
				ui.set_attr(r, "title", tag.clone());
				ui.set_attr(r, "aria-label", tag);
				chips::append_icon(ui, r, icon);
			},
			Run::Spacer | Run::Exit | Run::Ask | Run::Approved => {},
			Run::Note => text::render(ui, r, &note),
		}
	}
	// A path target's handlers bind once per element: its key holds its
	// link, so another link is another element.
	let path_link = path_link.filter(|&(r, _)| s.path_bound.replace(r) != Some(r));
	// Timer (in the view's timer table under the node's id, so dropping the
	// node stops it).
	cx.st.clocks.timers.remove(&id);
	let ui = &mut *cx.ui;
	match timer {
		Some(t) => {
			ui.remove_class(time, "sf-hidden");
			ui.set_text(time, &t.text(now));
			ui.toggle_class(time, "fast", t.stopped.is_some_and(|ms| ms < 1000.0));
			ui.set_attr(time, "role", "timer");
			if t.stopped.is_none() {
				cx.st.clocks.timers.insert(id.clone(), (time, t));
			}
		},
		None => ui.add_class(time, "sf-hidden"),
	}
	// Hover actions.
	let wanted: Vec<(String, String, Vec<String>)> = p
		.arr("tools")
		.iter()
		.filter_map(|a| {
			let a = Props(a.as_object()?);
			let keys = a
				.arr("keys")
				.iter()
				.filter_map(Value::as_str)
				.map(str::to_owned)
				.collect();
			Some((a.str("id")?.to_owned(), a.str("label").unwrap_or_default().to_owned(), keys))
		})
		.collect();
	// A kept action keeps its button (its focus and hover with it); a new
	// one is drawn and bound once, sending its own action.
	let any = !wanted.is_empty();
	let rows = wanted.into_iter().map(|act| (act.clone(), act));
	let s = m.state::<Tool>();
	let due = view::keyed_children(cx.ui, acts, rows, &mut s.shown_acts, |doc, _| {
		let b = doc.create(Tag::Button);
		doc.add_class(b, "sf-tool-act");
		b
	});
	for (b, (act, label, keys)) in due {
		cx.ui.append_text(b, &label);
		for key in &keys {
			Kbd::default().key(keycap(key)).mount_in(cx.ui, b);
		}
		let node_id = id.clone();
		cx.on(b, EventKind::Click, move |st: &mut State, ui, ev| {
			ev.stop();
			view::run_action(st, ui, &node_id, &act, ev);
		});
	}
	let ui = &mut *cx.ui;
	ui.toggle_class(acts, "sf-hidden", !any);
	// Accessibility and the intent tooltip.
	let verb = if wait_details && title.is_empty() {
		name.to_owned()
	} else {
		text::plain(&title)
	};
	let label = [verb, text::plain(&target), status_word(status).to_owned()]
		.into_iter()
		.filter(|t| !t.is_empty())
		.collect::<Vec<_>>()
		.join(", ");
	ui.set_attr(head, "aria-label", label);
	if let Some(tooltip) = intent
		.map(str::to_owned)
		.or_else(|| output_wait.then(|| text::plain(&title)))
	{
		ui.set_attr(head, "title", tooltip);
	} else {
		ui.remove_attr(head, "title");
	}
	if let Some((target_el, target)) = path_link {
		let click_target = target.clone();
		cx.on(target_el, EventKind::Click, move |st: &mut State, _ui, ev| {
			ev.stop();
			st.out
				.push(Output::Open { target: click_target.clone(), mods: ev.mods });
			st.dirty = true;
		});
		cx.on(target_el, EventKind::KeyDown, move |st: &mut State, _ui, ev| {
			if matches!(ev.key, Some(Key::Enter | Key::Space)) {
				ev.prevent();
				ev.stop();
				st.out
					.push(Output::Open { target: target.clone(), mods: ev.mods });
				st.dirty = true;
			}
		});
	}
	ask_panel(cx, node, m, status == "ask", confirm);
	let ui = &mut *cx.ui;
	let s = m.state::<Tool>();
	if s.collapsible {
		ui.set_attr(head, "role", "button");
		ui.set_attr(head, "tabindex", "0");
	} else {
		ui.remove_attr(head, "role");
		ui.remove_attr(head, "tabindex");
		ui.remove_attr(head, "aria-expanded");
	}
}

/// The resolved approval's chip text.
fn approved_word(approved: &str) -> Option<std::borrow::Cow<'static, str>> {
	Some(match approved {
		"once" => tr!("tool.allowed_once"),
		"session" => tr!("tool.allowed_this_session"),
		"always" => tr!("tool.always_allowed"),
		"denied" => tr!("tool.denied"),
		_ => return None,
	})
}

/// A `button.sf-button` (the `button` kind's look) labelled `label`.
fn ask_button(
	ui: &mut Document,
	parent: Option<NodeId>,
	label: &str,
	variant: &str,
	key: Option<&str>,
) -> NodeId {
	let b = detached(ui, Tag::Button, "sf-button");
	ui.add_class(b, "sf-tool-ask-btn");
	ui.set_attr(b, "data-variant", variant.to_owned());
	let l = el(ui, b, Tag::Span, "sf-btn-label");
	ui.append_text(l, label);
	if let Some(key) = key {
		let k = el(ui, b, Tag::Span, "sf-kbd");
		Kbd::default().key(keycap(key)).mount_in(ui, k);
	}
	if let Some(parent) = parent {
		ui.append(parent, b);
	}
	b
}

/// Draws the approval panel of `status:"ask"` in look `confirm`; rebuilt
/// only when its props change. The scope picked stays local until the
/// program's `ask.scope` changes.
fn ask_panel(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, on: bool, confirm: &str) {
	let p = Props(node.props());
	let ask_v = p.get("ask").cloned().unwrap_or(Value::Null);
	let empty = serde_json::Map::new();
	let a = Props(ask_v.as_object().unwrap_or(&empty));
	let el_ = m.el;
	let id = node.id().to_owned();
	let s = m.state::<Tool>();
	let Some(panel) = s.ask else { return };
	for c in CONFIRMS {
		cx.ui
			.toggle_class(el_, &format!("ask-{c}"), on && *c == confirm);
	}
	cx.ui.toggle_class(panel, "sf-hidden", !on);
	if !on {
		return;
	}
	let scopes: Vec<(String, String)> = if confirm == "scopes" {
		let given: Vec<(String, String)> = a
			.arr("scopes")
			.iter()
			.filter_map(|v| {
				let o = Props(v.as_object()?);
				let sid = o.str("id")?;
				Some((sid.to_owned(), o.str("label").unwrap_or(sid).to_owned()))
			})
			.collect();
		if given.is_empty() {
			[
				("once", tr!("tool.scope_once")),
				("session", tr!("tool.scope_session")),
				("always", tr!("tool.scope_always")),
			]
			.into_iter()
			.map(|(id, label)| (id.to_owned(), label.into_owned()))
			.collect()
		} else {
			given
		}
	} else {
		Vec::new()
	};
	let prop = a.str("scope").map(str::to_owned);
	if prop != s.scope_prop {
		s.scope_prop.clone_from(&prop);
		s.scope = prop;
	}
	if confirm == "scopes"
		&& !s
			.scope
			.as_ref()
			.is_some_and(|sc| scopes.iter().any(|(i, _)| i == sc))
	{
		s.scope = scopes.first().map(|(i, _)| i.clone());
	}
	let sig = format!("{confirm}\u{1f}{ask_v}");
	if sig != s.ask_sig {
		s.ask_sig = sig;
		s.ask_seq += 1;
		let seq = s.ask_seq;
		s.scopes.clear();
		let ui = &mut *cx.ui;
		for c in CONFIRMS {
			ui.toggle_class(panel, c, *c == confirm);
		}
		let label = |k: &str, d: &str| a.str(k).unwrap_or(d).to_owned();
		let mut buttons: Vec<(NodeId, &'static str)> = Vec::new();
		let mut children: Vec<NodeId> = Vec::new();
		match confirm {
			"strip" => {
				let ic = detached(ui, Tag::Span, "sf-tool-ask-ic");
				ui.set_attr(ic, "aria-hidden", "true");
				chips::append_icon(ui, ic, Icon::Warn);
				let t = detached(ui, Tag::Span, "sf-tool-ask-text");
				ui.append_text(t, &label("text", &tr!("tool.allow_this_command")));
				let sp = detached(ui, Tag::Span, "sf-tool-sp");
				let deny = ask_button(ui, None, &label("deny", &tr!("tool.deny")), "quiet", None);
				let allow = ask_button(ui, None, &label("allow", &tr!("tool.allow")), "primary", None);
				ui.set_attr(deny, "data-size", "sm");
				ui.set_attr(allow, "data-size", "sm");
				buttons.extend([(deny, "deny"), (allow, "allow")]);
				children.extend([ic, t, sp, deny, allow]);
			},
			"scopes" => {
				let t = detached(ui, Tag::Div, "sf-tool-ask-text");
				ui.append_text(t, &label("text", &tr!("tool.allow_this")));
				let group = detached(ui, Tag::Div, "sf-tool-scopes");
				ui.set_attr(group, "role", "radiogroup");
				ui.set_attr(group, "aria-label", label("text", &tr!("tool.allow_this")));
				let mut drawn = Vec::with_capacity(scopes.len());
				for (sid, slabel) in &scopes {
					let r = el(ui, group, Tag::Button, "sf-tool-scope");
					ui.set_attr(r, "role", "radio");
					let dot = el(ui, r, Tag::I, "radio");
					ui.set_attr(dot, "aria-hidden", "true");
					let l = el(ui, r, Tag::Span, "label");
					ui.append_text(l, slabel);
					drawn.push((sid.clone(), r));
				}
				let foot = detached(ui, Tag::Div, "sf-tool-ask-foot");
				el(ui, foot, Tag::Span, "sf-tool-sp");
				let deny = ask_button(ui, Some(foot), &label("deny", &tr!("tool.deny")), "quiet", None);
				let allow = ask_button(
					ui,
					Some(foot),
					&label("allow", &tr!("tool.allow")),
					"primary",
					Some("enter"),
				);
				buttons.extend([(deny, "deny"), (allow, "allow")]);
				children.extend([t, group, foot]);
				for (sid, r) in &drawn {
					let (key, sid) = (id.clone(), sid.clone());
					cx.on(*r, EventKind::Click, move |st: &mut State, ui, ev| {
						ev.stop();
						if !st.host.listens {
							return;
						}
						let Some(s) = st.nodes.get_mut(&key).map(Mounted::state::<Tool>) else {
							return;
						};
						s.scope = Some(sid.clone());
						for (i, r) in &s.scopes {
							let on = *i == sid;
							ui.toggle_class(*r, "on", on);
							ui.set_attr(*r, "aria-checked", if on { "true" } else { "false" });
						}
					});
				}
				m.state::<Tool>().scopes = drawn;
			},
			_ => {
				let ui = &mut *cx.ui;
				if let Some(text) = a.str("text").filter(|t| !t.is_empty()) {
					let t = detached(ui, Tag::Div, "sf-tool-ask-text");
					ui.append_text(t, text);
					children.push(t);
				}
				let foot = detached(ui, Tag::Div, "sf-tool-ask-foot");
				let deny = ask_button(ui, Some(foot), &label("deny", &tr!("tool.deny")), "quiet", None);
				el(ui, foot, Tag::Span, "sf-tool-sp");
				buttons.push((deny, "deny"));
				if a.get("always") != Some(&Value::Bool(false)) {
					let always = ask_button(
						ui,
						Some(foot),
						&label("always", &tr!("tool.scope_always")),
						"default",
						None,
					);
					buttons.push((always, "always"));
				}
				let allow = ask_button(
					ui,
					Some(foot),
					&label("allow", &tr!("tool.allow")),
					"primary",
					Some("enter"),
				);
				buttons.push((allow, "allow"));
				children.push(foot);
			},
		}
		#[derive(Clone, Copy, PartialEq, Eq, Hash)]
		struct AskChild(u64, usize);
		cx.ui.reconcile_children(
			panel,
			children
				.into_iter()
				.enumerate()
				.map(|(i, child)| (panel, AskChild(seq, i), child)),
			|doc, parent, _, &child| {
				doc.append(parent, child);
				child
			},
			|_, _, _, _| {},
		);
		for (b, act) in buttons {
			let key = id.clone();
			cx.on(b, EventKind::Click, move |st: &mut State, ui, ev| {
				ev.stop();
				if !st.host.listens {
					return;
				}
				let scope = st
					.nodes
					.get(&key)
					.and_then(|m| m.get::<Tool>())
					.and_then(|s| s.scope.clone());
				let act = match scope {
					Some(scope) => format!("{act}={scope}"),
					None => act.to_owned(),
				};
				view::run_action(st, ui, &key, &act, ev);
			});
		}
	}
	let s = m.state::<Tool>();
	for (i, r) in &s.scopes {
		let on = s.scope.as_deref() == Some(i);
		cx.ui.toggle_class(*r, "on", on);
		cx.ui
			.set_attr(*r, "aria-checked", if on { "true" } else { "false" });
	}
}

/// The status as read aloud.
const fn status_word(status: &str) -> &'static str {
	match status.as_bytes() {
		b"running" => "running",
		b"error" => "failed",
		b"cancelled" => "canceled",
		b"pending" => "pending",
		b"ask" => "waiting for approval",
		_ => "done",
	}
}

/// A shell command on one line: the program words strong, flags, strings,
/// variables and operators in their own classes.
fn command(ui: &mut Document, parent: NodeId, cmd: &str) {
	for (class, part) in shell_tokens(cmd) {
		if class.is_empty() {
			ui.append_text(parent, part);
		} else {
			let s = el(ui, parent, Tag::Span, class);
			ui.append_text(s, part);
		}
	}
}

/// Splits `cmd` into `(class, text)` runs: `cmd` for a program word, `flag`,
/// `str`, `var`, `op`, `""` for the rest (spaces included).
pub fn shell_tokens(cmd: &str) -> Vec<(&'static str, &str)> {
	let mut out = Vec::new();
	let b = cmd.as_bytes();
	let (mut i, mut expect_cmd) = (0, true);
	while i < b.len() {
		let start = i;
		let c = b[i];
		if c.is_ascii_whitespace() {
			while i < b.len() && b[i].is_ascii_whitespace() {
				i += 1;
			}
			out.push(("", &cmd[start..i]));
			continue;
		}
		if matches!(c, b'|' | b'&' | b';' | b'>' | b'<' | b'(' | b')') {
			while i < b.len() && matches!(b[i], b'|' | b'&' | b';' | b'>' | b'<') {
				i += 1;
			}
			if i == start {
				i += 1;
			}
			let op = &cmd[start..i];
			// Redirections take a file, not a program.
			expect_cmd = !op.starts_with(['>', '<']);
			out.push(("op", op));
			continue;
		}
		if c == b'\'' || c == b'"' {
			i += 1;
			while i < b.len() && b[i] != c {
				if b[i] == b'\\' && c == b'"' {
					i += 1;
				}
				i += 1;
			}
			i = (i + 1).min(b.len());
			out.push(("str", &cmd[start..i]));
			expect_cmd = false;
			continue;
		}
		while i < b.len()
			&& !b[i].is_ascii_whitespace()
			&& !matches!(b[i], b'|' | b'&' | b';' | b'>' | b'<' | b'\'' | b'"')
		{
			i += 1;
		}
		i = cmd.ceil_char_boundary(i);
		let word = &cmd[start..i];
		let class = if c == b'$' {
			"var"
		} else if expect_cmd && !word.contains('=') {
			expect_cmd = false;
			"cmd"
		} else if c == b'-' {
			"flag"
		} else {
			""
		};
		out.push((class, word));
	}
	out
}

/// A path: the directory dim, the name strong, a `:line` suffix quiet.
fn path(ui: &mut Document, parent: NodeId, raw: &str) {
	let (file, suffix) = text::split_line_suffix(raw);
	let cut = file.rfind('/').map_or_default(|i| i + 1);
	if cut > 0 {
		let d = el(ui, parent, Tag::Span, "dir");
		ui.append_text(d, &file[..cut]);
	}
	let n = el(ui, parent, Tag::Span, "name");
	ui.append_text(n, &file[cut..]);
	if !suffix.is_empty() {
		let l = el(ui, parent, Tag::Span, "ln");
		ui.append_text(l, suffix);
	}
}

/// Converts a displayed path and position to the host's file-link format.
fn path_href(raw: &str, explicit: Option<&str>, meta: &[Value]) -> String {
	let (file, target_suffix) = text::split_line_suffix(raw);
	let suffix = if target_suffix.is_empty() {
		meta
			.iter()
			.filter_map(Value::as_str)
			.find(|s| {
				let (file, suffix) = text::split_line_suffix(s);
				file.is_empty() && !suffix.is_empty()
			})
			.unwrap_or_default()
	} else {
		target_suffix
	};
	let mut href =
		explicit.map_or_else(|| file.replace('%', "%25").replace('#', "%23"), str::to_owned);
	if explicit.is_some_and(|href| href.contains('#')) {
		return href;
	}
	if let Some(position) = suffix.strip_prefix(':') {
		href.push_str("#L");
		let mut parts = position.splitn(2, ':');
		let line = parts.next().unwrap_or_default();
		if let Some((start, end)) = line.split_once('-').or_else(|| line.split_once(',')) {
			href.push_str(start);
			href.push_str("-L");
			href.push_str(end);
		} else {
			href.push_str(line);
		}
		if let Some(col) = parts.next() {
			href.push('C');
			href.push_str(col);
		}
	} else {
		href.push_str(suffix);
	}
	href
}

/// A meta string: `+N` in the added tone, `−N`/`-N` in the removed tone.
fn meta_text(ui: &mut Document, parent: NodeId, raw: &str) {
	for (i, word) in raw.split(' ').enumerate() {
		if i > 0 {
			ui.append_text(parent, " ");
		}
		let digits = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
		let class = if word.strip_prefix('+').is_some_and(digits) {
			"add"
		} else if word
			.strip_prefix('\u{2212}')
			.or_else(|| word.strip_prefix('-'))
			.is_some_and(digits)
		{
			"del"
		} else {
			""
		};
		if class.is_empty() {
			ui.append_text(parent, word);
		} else {
			let s = el(ui, parent, Tag::Span, class);
			ui.append_text(s, word);
		}
	}
}

/// Shows collapse state `collapsed`.
fn apply_collapsed(ui: &mut Document, m: &mut Mounted, collapsed: bool) {
	let el_ = m.el;
	let s = m.state::<Tool>();
	s.collapsed = collapsed;
	ui.toggle_class(el_, "collapsed", collapsed);
	ui.toggle_class(el_, "nopreview", collapsed && s.preview == Preview::None);
	if !collapsed {
		ui.remove_class(el_, "clamped");
	}
	if let Some(head) = s.head
		&& s.collapsible
	{
		ui.set_attr(head, "aria-expanded", if collapsed { "false" } else { "true" });
	}
}

/// Whether a collapsible tool is drawn collapsed; `None` when it does not
/// collapse.
pub fn collapsed(m: &Mounted) -> Option<bool> {
	m.get::<Tool>()
		.filter(|s| s.collapsible)
		.map(|s| s.collapsed)
}

/// Whether a tool shows part of its body while collapsed (any `preview`).
pub fn previews(m: &Mounted) -> bool {
	m.get::<Tool>().is_some_and(|s| s.preview != Preview::None)
}

/// Whether a tool may fold by itself ([`irc::schedule_fold`]): collapsible,
/// open, and with no `collapsed` from the program.
pub fn foldable(m: &Mounted) -> bool {
	m.get::<Tool>()
		.is_some_and(|s| s.collapsible && !s.collapsed && s.prop.is_none())
}

/// Flips the local collapse state (the `toggle` action); `None` when the
/// tool does not collapse.
pub fn toggle(ui: &mut Document, m: &mut Mounted) -> Option<layout::Toggle> {
	let s = m.get::<Tool>()?;
	if !s.collapsible {
		return None;
	}
	let collapsed = !s.collapsed;
	let key = s.key.clone();
	apply_collapsed(ui, m, collapsed);
	Some(layout::Toggle { key, collapsed })
}

/// Collapsed with a preview: clamps the body when it is taller, with the
/// affordance line.
///
/// Children fit before their parent, so when the clamp lifts the body's
/// content somewhere new they fit again: output paints only the lines where
/// it sits ([`super::term`]).
pub fn fit(cx: &mut Cx<'_>, _node: &Node, m: &mut Mounted) {
	let lift = clamp(cx, m, None);
	let s = m.state::<Tool>();
	if s.lift == lift {
		return;
	}
	s.lift = lift;
	cx.st.refit_below(&m.kids);
}

/// Applies the clamp the body's content height decides: as laid out, or
/// `estimate` (px) before it is ([`render`]'s first draw). Returns how far
/// it lifts the body's content.
fn clamp(cx: &mut Cx<'_>, m: &mut Mounted, estimate: Option<f32>) -> f32 {
	let el_ = m.el;
	let line = cx.st.line;
	let s = m.state::<Tool>();
	let (Some(body), Some(more)) = (s.body, s.more) else {
		return 0.0;
	};
	let (true, Preview::Lines(lines) | Preview::Tail(lines)) = (s.collapsed, s.preview) else {
		cx.ui.remove_class(el_, "clamped");
		return 0.0;
	};
	let tail = matches!(s.preview, Preview::Tail(_));
	#[expect(clippy::cast_precision_loss, reason = "a small line count")]
	let clamp = lines as f32 * line;
	let natural = match estimate {
		Some(px) => px,
		None => layout::content_height(cx.ui, body),
	};
	let Some(hidden) = layout::clamp_state(natural, clamp, line) else {
		cx.ui.remove_class(el_, "clamped");
		return 0.0;
	};
	cx.ui.add_class(el_, "clamped");
	// On the body: the tool's own inline style is the common props', which
	// every `set` replaces, and the body would lay out unclamped until the
	// next fit.
	let css = cx.st.css(clamp);
	if s.clamp_px != Some(css) {
		s.clamp_px = Some(css);
		cx.ui.style(body).var("--sf-clamp", Length::Px(css));
	}
	let lift = if tail { natural - clamp } else { 0.0 };
	if s.more_at == Some((hidden, tail)) {
		return lift;
	}
	s.more_at = Some((hidden, tail));
	let noun = if tail { "earlier" } else { "more" };
	let label = if hidden == 1 {
		format!("1 {noun} line")
	} else {
		format!("{hidden} {noun} lines")
	};
	if s.more_n.is_none() {
		let n = el(cx.ui, more, Tag::Span, "n");
		let sep = el(cx.ui, more, Tag::Span, "dot");
		cx.ui.append_text(sep, "\u{b7}");
		cx.ui.append_text(more, &tr!("tool.show_all"));
		Kbd::default()
			.key(stencil_kit::named_chord(&["ctrl", "o"]))
			.mount_in(cx.ui, more);
		m.state::<Tool>().more_n = Some(n);
	}
	if let Some(n) = m.get::<Tool>().and_then(|s| s.more_n) {
		cx.ui.set_text(n, &label);
	}
	cx.ui
		.set_attr(more, "title", tr!("tool.show_all_2", label = label));
	lift
}

#[cfg(test)]
mod tests {
	use super::shell_tokens;

	#[test]
	fn shell_words_split_into_program_flags_strings_and_operators() {
		let runs = shell_tokens("CI=1 cargo test -p x \"a b\" | tee out.log && echo $HOME");
		let classed: Vec<(&str, &str)> = runs
			.into_iter()
			.filter(|(_, t)| !t.trim().is_empty())
			.collect();
		assert_eq!(classed, [
			("", "CI=1"),
			("cmd", "cargo"),
			("", "test"),
			("flag", "-p"),
			("", "x"),
			("str", "\"a b\""),
			("op", "|"),
			("cmd", "tee"),
			("", "out.log"),
			("op", "&&"),
			("cmd", "echo"),
			("var", "$HOME"),
		]);
	}

	#[test]
	fn a_redirect_target_is_not_a_program() {
		let runs = shell_tokens("make >out 2>&1");
		let classed: Vec<(&str, &str)> = runs
			.into_iter()
			.filter(|(_, t)| !t.trim().is_empty())
			.collect();
		assert_eq!(classed[0], ("cmd", "make"));
		assert!(classed.iter().all(|(c, t)| *c != "cmd" || *t == "make"));
	}
}
