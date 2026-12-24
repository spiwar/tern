//! Native shell visualization (`shell`).
//!
//! The host computes `ShellVizPresentation` once;
//! this renderer only draws its semantic rows, structure, and attributed
//! output. Controls emit `action {id: shell_id, act: "shell-viz", value}`.
//! Selection, expansion and UTF-16 source crosslinks respond locally before the
//! next frame.
//!
//! In a transcript the node is the command segment of omp's run box: it draws
//! no frame, fill or output of its own (the box's output segment and foot
//! follow it). Its only chrome is a Raw/Pseudo switch at the first line's
//! right edge. With the `inspector` prop it also mounts replay controls, the
//! replay message and the output retained up to the replay cursor.
//!
//! `steps` turns the command into a stream selector: every segment with an
//! execution node (`executionNode`, else its `node`, else its row's) is a
//! button (`.sv-step[role=button][data-exec]`) emitting `select:<node>` of
//! that node, and hovering one marks all of its step's segments
//! (`.sv-step-hover`). A chip with an `expanded` form still only emits
//! `expand:<node>`. There is no details panel and no gutter inspect button:
//! tips, effects and notes are tooltips. `focus` lists the execution nodes of
//! the step whose output the host shows; their segments draw `.sv-focus`
//! (`aria-current`), re-marked on every props pass.
//!
//! `preview: {lines}` clamps the command to that many drawn lines under an
//! Expand button (which opens a folded parent disclosure, else expands in
//! place, then offers "Show less"); an open disclosure and the inspector show
//! every line. The clamped window follows a cursor ([`Follow`]): the write
//! head while the command streams in (`stream`), the playhead while it runs,
//! the first failure once it ends, else the top. Scrolled down, it pins the
//! scope heads enclosing its first line above itself, a third of its lines
//! at most, so deep nesting never crowds out the commands.
//!
//! DOM: `div.sf-shell[data-view] > [div.sf-shell-main > [div.sf-shell-toolbar >
//! button.sf-shell-view-toggle, div.sf-shell-pins > div.sf-shell-row*,
//! div.sf-shell-panes >
//! [div.sf-shell-original?, div.sf-shell-visual] > div.sf-shell-row*],
//! button.sf-shell-more, div.sf-shell-details (empty in step mode),
//! (inspector) div.sf-shell-replay, div.sf-shell-message,
//! div.sf-shell-output]`, each row `div.sf-shell-row > [span.sf-shell-g,
//! span.sf-shell-effects, span.sf-shell-line > [span.sf-shell-t,
//! span.sf-shell-annotations], span.sf-shell-m, span.sf-shell-tools-gap?]`.

use std::{cell::RefCell, fmt::Write as _, rc::Rc};

use serde_json::{Value, json};
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_term::Node;
use stencil_textbuf::segment;
use stencil_ui::{Document, EventKind, Key, NodeId, Tag, VarValue, css::Length};
use tern_icons::Icon;

use super::{chips, layout};
use crate::{
	props::Props,
	text,
	view::{self, Cx, FitWhen, Mounted, Pass, State, place},
};

/// Replay controls the inspector offers, with their labels.
fn replay_labels() -> [(std::borrow::Cow<'static, str>, &'static str); 9] {
	[
		(tr!("shell.play"), "play"),
		(tr!("shell.pause"), "pause"),
		(tr!("shell.step"), "step"),
		(tr!("shell.reset"), "reset"),
		(tr!("shell.live"), "live"),
		(std::borrow::Cow::Borrowed("½×"), "speed:0.5"),
		(std::borrow::Cow::Borrowed("1×"), "speed:1"),
		(std::borrow::Cow::Borrowed("2×"), "speed:2"),
		(std::borrow::Cow::Borrowed("4×"), "speed:4"),
	]
}

/// The panes a clamped window scrolls, in [`Window::off`] order.
const PANES: [&str; 2] = ["original", "visual"];

/// Lines a clamped window keeps in sight around its cursor's row.
const CONTEXT: f32 = 2.0;

/// What a clamped command keeps in sight ([`fit`]), from its props.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Follow {
	/// The first lines: not run yet, or ended without a failure.
	#[default]
	Top,
	/// Wherever the window is: between two commands of a run.
	Hold,
	/// The last line: the command is still streaming in.
	End,
	/// The executing row; [`Follow::Hold`] between two.
	Playhead,
	/// The first failed command of an ended run, else [`Follow::Top`].
	Failure,
}

/// One drawn row of a pane, as a clamped window sees it.
struct Placed {
	/// Its [`Shell::rows`] key.
	key:    String,
	/// Its top, px down the pane.
	top:    f32,
	/// Its bottom, px down the pane.
	bottom: f32,
	depth:  u64,
	/// The playhead's row.
	active: bool,
	/// A failed command, not a scope around one.
	failed: bool,
}

/// A clamped command's window ([`fit`]): how far each pane scrolls and which
/// scope heads pin above it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Window {
	/// Each pane's scroll offset (px), in [`PANES`] order.
	off:   [f32; 2],
	/// The visual rows pinned above the window (row ids), outermost first.
	pins:  Vec<String>,
	/// Lines hide above the window.
	above: bool,
	/// Lines hide below the window.
	below: bool,
	/// The [`Shell::rows`] key of the row drawing the first visible line,
	/// which keeps the switch's room.
	lead:  Option<String>,
}

#[derive(Clone)]
struct Reference {
	node:  Option<String>,
	range: Option<(u64, u64)>,
}

impl Reference {
	fn read(v: &Value) -> Self {
		Self {
			node:  v["node"].as_str().map(str::to_owned),
			range: v["range"]
				.as_array()
				.and_then(|r| Some((r.first()?.as_u64()?, r.get(1)?.as_u64()?))),
		}
	}

	/// A span or note can name its own node/range, else inherits the row's.
	fn within(v: &Value, row: &Self) -> Self {
		let mut reference = Self::read(v);
		if reference.node.is_none() {
			reference.node.clone_from(&row.node);
		}
		if reference.range.is_none() && reference.node == row.node {
			reference.range = row.range;
		}
		reference
	}

	fn matches(&self, other: &Self) -> bool {
		self.node.is_some() && self.node == other.node
			|| matches!((self.range, other.range), (Some((a, b)), Some((c, d))) if a < d && c < b)
	}
}

struct Link {
	el:         NodeId,
	reference:  Reference,
	original:   bool,
	/// What activating it opens in the details panel.
	detail:     String,
	/// Activating it selects (and with `true` expands); `None`: hover only.
	activation: Option<bool>,
	/// Whether `selected` / `linked` is on the element.
	selected:   bool,
	linked:     bool,
}

/// A drawn step segment and the step marks last applied to it.
struct StepSpan {
	el:    NodeId,
	exec:  String,
	focus: bool,
	hover: bool,
}

#[derive(Default)]
struct Local {
	/// Each linked element's link.
	links:         HashMap<NodeId, Link>,
	/// The elements whose [`link`] handlers are bound.
	bound:         HashSet<NodeId>,
	selected:      Option<Reference>,
	hover:         Option<Reference>,
	hovered:       Vec<(NodeId, Reference, bool)>,
	raw:           bool,
	details:       Option<NodeId>,
	length:        u64,
	cursor:        u64,
	active_trails: Vec<NodeId>,
	/// Step mode (`steps` prop): a segment selects the command running it.
	steps:         bool,
	/// Every drawn segment that has an execution node, with that node and
	/// the step marks it carries: what step hover and `focus` mark.
	step_spans:    Vec<StepSpan>,
	/// The execution nodes of the step whose output the host shows (`focus`).
	focus:         Vec<String>,
	/// The execution node of the step under the pointer.
	step_hover:    Option<String>,
}

struct ExecutionAnchor {
	seq: u64,
	at:  f64,
}

#[derive(Default)]
struct Trails {
	anchors:       HashMap<String, ExecutionAnchor>,
	now:           f64,
	clock_ns:      f64,
	allow_new:     bool,
	root:          Option<NodeId>,
	epoch:         Option<u64>,
	replay:        bool,
	cursor:        usize,
	had_snapshot:  bool,
	was_executing: bool,
}

/// The inspector-only parts, mounted while the `inspector` prop is set.
struct Inspector {
	replay:  NodeId,
	seek:    NodeId,
	message: NodeId,
	output:  NodeId,
}

/// The fixed parts of a row. A snapshot can change execution state, notes or
/// metadata without changing its selectable source spans.
struct DrawnRow {
	el:      NodeId,
	gutter:  NodeId,
	marker:  Option<NodeId>,
	effects: NodeId,
	line:    NodeId,
	text:    NodeId,
	notes:   NodeId,
	meta:    NodeId,
	value:   Value,
	seen:    bool,
	/// An explicit replay seek needs to sample trail anchors again.
	rebase:  bool,
	cell:    f32,
}

#[derive(Default)]
struct Shell {
	local:       Rc<RefCell<Local>>,
	toolbar:     Option<NodeId>,
	view_toggle: Option<NodeId>,
	body:        Option<NodeId>,
	inspector:   Option<Inspector>,
	/// Inspector replay buttons and their action values.
	buttons:     Vec<(NodeId, String)>,
	rows:        HashMap<String, DrawnRow>,
	row_key:     String,
	panes:       [Option<NodeId>; 2],
	titles:      [Option<NodeId>; 2],
	/// Reused scratch for the DOM order, including the optional pane title.
	order:       [Vec<NodeId>; 2],
	seen:        bool,
	playhead:    Option<NodeId>,
	trails:      Trails,
	/// What the panes were drawn for: raw view, split panes, step mode.
	shape:       Option<(bool, bool, bool)>,
	selection:   Option<String>,
	/// The first visual row's trailing spacer: the switch's room, a flex
	/// item so the row's code, notes and meta all stop before it.
	tools_gap:   Option<NodeId>,
	/// The preview's "N more lines" / "Show less" button.
	more:        Option<NodeId>,
	/// Drawn lines the command shows while folded (`preview.lines`); never
	/// in the inspector.
	preview:     Option<usize>,
	/// The user expanded the clamped preview.
	expanded:    bool,
	/// The folded disclosure the preview button opens instead (last fit).
	fold:        Option<String>,
	/// What the preview button offers: `Some(false)` Expand, `Some(true)`
	/// Show less, `None` hidden.
	note:        Option<bool>,
	/// The pinned scope heads' container, over the panes.
	pins:        Option<NodeId>,
	/// What the clamped window keeps in sight (last props pass).
	follow:      Follow,
	/// The clamped window (last fit).
	window:      Window,
	/// The window may glide (not streaming; last props pass).
	glide:       bool,
	/// The last fit clamped the command: a first placement never glides.
	clamped:     bool,
}

impl Shell {
	/// The row drawing the command's first visible line, which keeps the
	/// switch's room: the window's, else the visual pane's first row; none
	/// in split panes (their titles keep it).
	fn lead(&self, ui: &Document, split: bool) -> Option<NodeId> {
		if split {
			return None;
		}
		self
			.window
			.lead
			.as_ref()
			.and_then(|key| self.rows.get(key))
			.map(|row| row.el)
			.or_else(|| {
				ui.children(self.panes[1]?)
					.iter()
					.copied()
					.find(|&el| ui.has_class(el, "sf-shell-row"))
			})
	}
}

fn el(ui: &mut Document, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let child = loose(ui, tag, class);
	ui.append(parent, child);
	child
}

/// A detached `tag` with `class`: what a part is built in before it is
/// appended whole, so its many class, attribute and text changes reach no
/// ancestor's `:has()` (only the one insertion does).
fn loose(ui: &mut Document, tag: Tag, class: &str) -> NodeId {
	let child = ui.create(tag);
	for class in class.split_whitespace() {
		ui.add_class(child, class);
	}
	child
}

fn label(ui: &mut Document, parent: NodeId, class: &str, value: &str) -> NodeId {
	let child = el(ui, parent, Tag::Div, class);
	ui.set_text(child, value);
	child
}

fn action(st: &mut State, id: &str, value: &str) {
	st.event(json!({"ev": "action", "id": id, "act": "shell-viz", "value": value}));
	st.dirty = true;
}

fn crosslink(ui: &mut Document, local: &mut Local) {
	for link in local.links.values_mut() {
		let selected = ui.has_class(link.el, "sf-shell-node-select")
			&& local
				.selected
				.as_ref()
				.is_some_and(|r| r.matches(&link.reference));
		if selected != link.selected {
			link.selected = selected;
			ui.toggle_class(link.el, "selected", selected);
		}
		let opposite = local
			.hovered
			.last()
			.is_some_and(|(_, _, original)| *original != link.original);
		let linked = opposite
			&& local
				.hover
				.as_ref()
				.is_some_and(|r| r.matches(&link.reference));
		if linked != link.linked {
			link.linked = linked;
			ui.toggle_class(link.el, "linked", linked);
		}
	}
}

/// Drop bindings to replaced parts before applying selection and split hover.
fn refresh_links(ui: &mut Document, local: &mut Local) {
	local.links.retain(|_, link| ui.contains(link.el));
	local.bound.retain(|&el| ui.contains(el));
	local.hovered.retain(|(el, ..)| ui.contains(*el));
	local.hover = local
		.hovered
		.last()
		.map(|(_, reference, _)| reference.clone());
	crosslink(ui, local);
}

fn select(
	st: &mut State,
	ui: &mut Document,
	local: &Rc<RefCell<Local>>,
	reference: Reference,
	detail: &str,
	id: &str,
	expand: bool,
) {
	let mut l = local.borrow_mut();
	l.selected = Some(reference.clone());
	crosslink(ui, &mut l);
	if let Some(details) = l.details {
		ui.set_text(details, detail);
		ui.toggle_class(details, "open", !detail.is_empty());
	}
	if let Some(node) = &reference.node {
		action(st, id, &format!("select:{node}"));
		if expand {
			action(st, id, &format!("expand:{node}"));
		}
	}
	st.refit.push(String::from("main"));
	st.dirty = true;
}

/// Links `element` to `reference`: hovering it crosslinks what shares the
/// reference, and with an `activation` (whether it expands) a click or ⏎
/// selects it and opens `detail`. An element keeps one link: linked again
/// (kept across draws), it takes the new reference and detail, its
/// handlers bound once and reading what its link holds when they run.
fn link(
	cx: &mut Cx<'_>,
	element: NodeId,
	original: bool,
	reference: Reference,
	local: &Rc<RefCell<Local>>,
	id: &str,
	detail: String,
	activation: Option<bool>,
) {
	let mut l = local.borrow_mut();
	let old = l.links.remove(&element);
	if reference.node.is_none() && reference.range.is_none() && detail.is_empty() {
		return;
	}
	l.links.insert(element, Link {
		el: element,
		reference: reference.clone(),
		original,
		detail: detail.clone(),
		activation,
		selected: old.as_ref().is_some_and(|link| link.selected),
		linked: old.as_ref().is_some_and(|link| link.linked),
	});
	let fresh = l.bound.insert(element);
	drop(l);
	if activation.is_some() {
		cx.ui.set_attr(element, "tabindex", "0");
		cx.ui.set_attr(element, "role", "button");
	} else {
		cx.ui.remove_attr(element, "tabindex");
		cx.ui.remove_attr(element, "role");
	}
	if let Some(node) = &reference.node {
		cx.ui.set_attr(element, "data-node", node.clone());
	}
	if let Some((lo, hi)) = reference.range {
		cx.ui.set_attr(element, "data-range", format!("{lo}:{hi}"));
	}
	if activation.is_some() && !detail.is_empty() {
		cx.ui.set_attr(element, "title", detail);
	} else {
		cx.ui.remove_attr(element, "title");
	}
	if !fresh {
		return;
	}
	let l = Rc::clone(local);
	cx.on(element, EventKind::PointerEnter, move |_: &mut State, ui, _| {
		let mut l = l.borrow_mut();
		let Some((reference, original)) = l
			.links
			.get(&element)
			.map(|link| (link.reference.clone(), link.original))
		else {
			return;
		};
		l.hovered.retain(|(el, ..)| *el != element);
		l.hovered.push((element, reference.clone(), original));
		l.hover = Some(reference);
		crosslink(ui, &mut l);
	});
	let l = Rc::clone(local);
	cx.on(element, EventKind::PointerLeave, move |_: &mut State, ui, _| {
		let mut l = l.borrow_mut();
		l.hovered.retain(|(el, ..)| *el != element);
		l.hover = l.hovered.last().map(|(_, reference, _)| reference.clone());
		crosslink(ui, &mut l);
	});
	let (l, key) = (Rc::clone(local), id.to_owned());
	cx.on(element, EventKind::Click, move |st: &mut State, ui, ev| {
		let Some((reference, detail, expand)) = activated(&l, element) else {
			return;
		};
		if crate::view::click_selected(ui) {
			return;
		}
		ev.stop();
		select(st, ui, &l, reference, &detail, &key, expand);
	});
	let (l, key) = (Rc::clone(local), id.to_owned());
	cx.on(element, EventKind::KeyDown, move |st: &mut State, ui, ev| {
		if !matches!(ev.key, Some(Key::Enter | Key::Space)) {
			return;
		}
		let Some((reference, detail, expand)) = activated(&l, element) else {
			return;
		};
		ev.prevent();
		ev.stop();
		select(st, ui, &l, reference, &detail, &key, expand);
	});
}

/// What activating `element` selects (its link's reference and detail, and
/// whether it expands), while its link activates.
fn activated(local: &Rc<RefCell<Local>>, element: NodeId) -> Option<(Reference, String, bool)> {
	let l = local.borrow();
	let link = l.links.get(&element)?;
	Some((link.reference.clone(), link.detail.clone(), link.activation?))
}

/// What activating a segment does in step mode ([`step_hit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepHit<'a> {
	/// A chip with an `expanded` form: expand that node (`expand:<node>`).
	Expand(&'a str),
	/// Select the step, the command running the segment (`select:<node>`).
	Select(&'a str),
}

impl StepHit<'_> {
	/// The `shell-viz` action value it emits.
	fn value(self) -> String {
		match self {
			Self::Expand(node) => format!("expand:{node}"),
			Self::Select(node) => format!("select:{node}"),
		}
	}
}

/// What activating `segment` of `row` does in step mode: a chip that
/// expands keeps expanding its own node, any other segment selects its
/// execution node ([`execution_node`]); none without one.
fn step_hit<'a>(segment: &'a Value, row: &'a Value, chip: bool) -> Option<StepHit<'a>> {
	if chip && segment["expanded"].is_string() {
		return segment["node"]
			.as_str()
			.or_else(|| row["node"].as_str())
			.map(StepHit::Expand);
	}
	execution_node(segment, row).map(StepHit::Select)
}

/// Whether the step of execution node `exec` is one the host shows.
fn focused(exec: &str, focus: &[String]) -> bool {
	focus.iter().any(|node| node == exec)
}

/// Marks every drawn step segment focused (`sv-focus`, `aria-current`) or
/// hovered (`sv-step-hover`), dropping replaced spans first. Runs on each
/// props pass, so a new `focus` lands even when no row changed, and touches
/// only the spans whose mark changes.
fn apply_steps(ui: &mut Document, local: &mut Local) {
	local.step_spans.retain(|span| ui.contains(span.el));
	let steps = local.steps;
	for span in &mut local.step_spans {
		let focus = steps && focused(&span.exec, &local.focus);
		if span.focus != focus {
			span.focus = focus;
			ui.toggle_class(span.el, "sv-focus", focus);
			if focus {
				ui.set_attr(span.el, "aria-current", "true");
			} else {
				ui.remove_attr(span.el, "aria-current");
			}
		}
		let hover = steps && local.step_hover.as_deref() == Some(span.exec.as_str());
		if span.hover != hover {
			span.hover = hover;
			ui.toggle_class(span.el, "sv-step-hover", hover);
		}
	}
}

/// Binds segment `span` in step mode: it joins its step's hover and focus
/// marks (`exec`), and `hit` makes it a button emitting [`StepHit::value`].
/// Only `lead`, the first segment of its step on the row, is a tab stop.
fn step(
	cx: &mut Cx<'_>,
	span: NodeId,
	exec: Option<&str>,
	hit: Option<StepHit<'_>>,
	lead: bool,
	local: &Rc<RefCell<Local>>,
	id: &str,
) {
	if let Some(exec) = exec {
		cx.ui.set_attr(span, "data-exec", exec.to_owned());
		local.borrow_mut().step_spans.push(StepSpan {
			el:    span,
			exec:  exec.to_owned(),
			focus: false,
			hover: false,
		});
	}
	let Some(hit) = hit else {
		return;
	};
	let tab = lead || matches!(hit, StepHit::Expand(_));
	cx.ui.set_attr(span, "role", "button");
	cx.ui
		.set_attr(span, "tabindex", if tab { "0" } else { "-1" });
	if let StepHit::Select(exec) = hit {
		cx.ui.add_class(span, "sv-step");
		let (l, node) = (Rc::clone(local), exec.to_owned());
		cx.on(span, EventKind::PointerEnter, move |_: &mut State, ui, _| {
			let mut l = l.borrow_mut();
			l.step_hover = Some(node.clone());
			apply_steps(ui, &mut l);
		});
		let (l, node) = (Rc::clone(local), exec.to_owned());
		cx.on(span, EventKind::PointerLeave, move |_: &mut State, ui, _| {
			let mut l = l.borrow_mut();
			if l.step_hover.as_deref() == Some(node.as_str()) {
				l.step_hover = None;
				apply_steps(ui, &mut l);
			}
		});
	}
	let (key, value) = (id.to_owned(), hit.value());
	cx.on(span, EventKind::Click, move |st: &mut State, ui, ev| {
		if crate::view::click_selected(ui) {
			return;
		}
		ev.stop();
		action(st, &key, &value);
	});
	let (key, value) = (id.to_owned(), hit.value());
	cx.on(span, EventKind::KeyDown, move |st: &mut State, _, ev| {
		if matches!(ev.key, Some(Key::Enter | Key::Space)) {
			ev.prevent();
			ev.stop();
			action(st, &key, &value);
		}
	});
}

/// One inspector replay button routing `value`.
fn control(
	cx: &mut Cx<'_>,
	parent: NodeId,
	id: &str,
	text: &str,
	value: &str,
	buttons: &mut Vec<(NodeId, String)>,
) {
	let button = el(cx.ui, parent, Tag::Button, "sf-shell-control");
	cx.ui.set_text(button, text);
	cx.ui.set_attr(button, "type", "button");
	cx.ui.set_attr(button, "data-value", value.to_owned());
	let (id, value) = (id.to_owned(), value.to_owned());
	buttons.push((button, value.clone()));
	cx.on(button, EventKind::Click, move |st: &mut State, ui, ev| {
		ev.stop();
		if ui.has_class(button, "disabled") || !st.host.listens {
			return;
		}
		action(st, &id, &value);
	});
}

/// Labels the Raw/Pseudo switch with the view it shows.
fn view_label(ui: &mut Document, toggle: NodeId, raw: bool) {
	ui.set_text(
		toggle,
		&if raw {
			tr!("shell.raw")
		} else {
			tr!("shell.pseudo")
		},
	);
	ui.set_attr(toggle, "aria-pressed", if raw { "true" } else { "false" });
	ui.set_attr(
		toggle,
		"aria-label",
		if raw {
			tr!("shell.view_raw_switch_to_pseudo")
		} else {
			tr!("shell.view_pseudo_switch_to_raw")
		},
	);
	ui.set_attr(
		toggle,
		"title",
		if raw {
			tr!("shell.switch_to_pseudo")
		} else {
			tr!("shell.switch_to_raw")
		},
	);
}

fn mount(cx: &mut Cx<'_>, root: NodeId, shell: &mut Shell, id: &str) {
	cx.ui.set_attr(root, "role", "group");
	cx.ui
		.set_attr(root, "aria-label", tr!("shell.shell_visualization"));
	let main = el(cx.ui, root, Tag::Div, "sf-shell-main");
	let toolbar = el(cx.ui, main, Tag::Div, "sf-shell-toolbar");
	let toggle = el(cx.ui, toolbar, Tag::Button, "sf-shell-view-toggle");
	cx.ui.set_attr(toggle, "type", "button");
	let local = Rc::clone(&shell.local);
	let key = id.to_owned();
	cx.on(toggle, EventKind::Click, move |st: &mut State, ui, ev| {
		ev.stop();
		if !st.host.listens {
			return;
		}
		let raw = !local.borrow().raw;
		local.borrow_mut().raw = raw;
		view_label(ui, toggle, raw);
		action(st, &key, if raw { "view:raw" } else { "view:pseudo" });
	});
	shell.view_toggle = Some(toggle);
	shell.toolbar = Some(toolbar);
	let pins = el(cx.ui, main, Tag::Div, "sf-shell-pins");
	// Copies of rows the panes draw as well.
	cx.ui.set_attr(pins, "aria-hidden", "true");
	shell.pins = Some(pins);
	shell.body = Some(el(cx.ui, main, Tag::Div, "sf-shell-panes"));
	// Outside `main`, so the clamp never clips it or the first line's controls.
	let more = el(cx.ui, root, Tag::Button, "sf-shell-more sf-code-more sf-hidden");
	cx.ui.set_attr(more, "type", "button");
	hook_more(cx, id, more);
	shell.more = Some(more);
	let details = el(cx.ui, root, Tag::Div, "sf-shell-details");
	cx.ui.set_attr(details, "aria-live", "polite");
	shell.local.borrow_mut().details = Some(details);
}

/// Hooks the preview button of shell node `id`: inside a folded disclosure
/// it opens that (the command stays clamped there), else it expands or
/// folds the command, as a `code` block's preview button does.
fn hook_more(cx: &mut Cx<'_>, id: &str, more: NodeId) {
	let key = id.to_owned();
	cx.on(more, EventKind::Click, move |st: &mut State, ui, ev| {
		ev.stop();
		let Some(m) = st.nodes.get_mut(&key) else {
			return;
		};
		let s = m.state::<Shell>();
		if let Some(fold) = s.fold.clone() {
			st.toggle(ui, &fold);
			return;
		}
		s.expanded = !s.expanded;
		let open = s.expanded;
		st.refit.push(key.clone());
		st.dirty = true;
		st.folded(ui, &key, open);
	});
}

/// Draws the preview button: Expand while clamped, Show less once expanded
/// (`Some(true)`), hidden for `None`. The window moves, so it names no count.
fn more_note(ui: &mut Document, more: NodeId, note: Option<bool>) {
	let Some(open) = note else {
		ui.add_class(more, "sf-hidden");
		return;
	};
	ui.remove_class(more, "sf-hidden");
	let label = if open {
		tr!("shell.show_less")
	} else {
		tr!("shell.expand")
	};
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	enum Part {
		Label,
		Chev,
	}
	ui.reconcile_children(
		more,
		[(more, Part::Label, ()), (more, Part::Chev, ())],
		|doc, p, part, ()| match part {
			Part::Label => {
				let t = doc.create_text(&label);
				doc.append(p, t);
				t
			},
			Part::Chev => {
				let chev = chips::append_icon(doc, p, Icon::Chev);
				doc.add_class(chev, "chev");
				chev
			},
		},
		|doc, node, part, ()| {
			if matches!(part, Part::Label) {
				doc.set_text(node, &label);
			}
		},
	);
	ui.toggle_class(more, "open", open);
	ui.set_attr(
		more,
		"title",
		if open {
			tr!("shell.show_fewer_lines")
		} else {
			tr!("shell.show_all_lines")
		},
	);
	ui.set_attr(more, "aria-expanded", if open { "true" } else { "false" });
}

/// Clamps the command to its preview's drawn lines, scrolled to keep its
/// cursor ([`Follow`]) in sight.
///
/// A wrapped line counts as many. The clamp holds while the disclosure is
/// folded or until the user expands it; an open disclosure, or the
/// inspector, shows every line. Each pane scrolls on its own; scrolled down,
/// the visual pane (unsplit) pins the scope heads enclosing its first line,
/// the innermost third of the window's lines at most. Only the panes clip:
/// the switch stays on the first visible line.
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let opened = cx.opened(node);
	let fold = cx.folded(node);
	let line = cx.st.line;
	let el = m.el;
	let s = m.state::<Shell>();
	let (Some(body), Some(more)) = (s.body, s.more) else {
		return;
	};
	s.fold = fold;
	let panes = s.panes;
	// The panes' content keeps its natural height under the clamp: measured
	// as if unscrolled. Layout is already up to date when `fit` runs.
	let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
	for (pane, off) in panes.into_iter().zip(s.window.off) {
		if let Some(pane) = pane {
			let rect = cx.ui.rect_now(pane).raw();
			top = top.min(rect.y + off);
			bottom = bottom.max(rect.y + off + rect.h);
		}
	}
	let natural = (bottom - top).max(0.0);
	let budget = s.preview.filter(|_| !opened).and_then(|n| {
		#[expect(clippy::cast_precision_loss, reason = "a small line count")]
		let px = n as f32 * line;
		layout::clamp_state(natural, px, line).map(|_| px)
	});
	// Inside a folded disclosure the button opens it: the command stays clamped.
	let shut = budget.filter(|_| !s.expanded || s.fold.is_some());
	cx.ui.toggle_class(el, "clamped", shut.is_some());
	cx.ui
		.toggle_class(el, "sv-glide", s.glide && s.clamped && shut.is_some());
	s.clamped = shut.is_some();
	let split = cx.ui.has_class(body, "split");
	let next = shut.map_or_default(|budget| {
		let rows = panes.map(|pane| pane.map_or_default(|pane| placed(cx.ui, pane, &s.rows)));
		let cap = if split { 0 } else { s.preview.unwrap_or(0) / 3 };
		window(&rows, &s.window, s.follow, budget, line, cap)
	});
	if let Some(budget) = shut {
		#[expect(clippy::cast_precision_loss, reason = "two pins at most")]
		let pinned = next.pins.len() as f32 * line;
		cx.ui
			.style(body)
			.var("--sf-clamp", Length::Px(cx.st.css(budget - pinned)));
	}
	if next != s.window {
		let repin = next.pins != s.window.pins;
		s.window = next;
		scroll_panes(cx, s);
		cx.ui.toggle_class(el, "sv-above", s.window.above);
		cx.ui.toggle_class(el, "sv-below", s.window.below);
		cx.ui
			.toggle_class(el, "sv-pinned", !s.window.pins.is_empty());
		if repin {
			let presented = Props(node.props())
				.obj("presentation")
				.map_or(&[][..], |p| p.arr("rows"));
			draw_pins(cx, s, node.id(), presented);
			refresh_links(cx.ui, &mut s.local.borrow_mut());
		}
		let lead = s.lead(cx.ui, split);
		reserve_tools(cx.ui, s, lead);
	}
	let note = budget.map(|_| shut.is_none());
	if note != s.note {
		s.note = note;
		more_note(cx.ui, more, note);
	}
}

/// The window `budget` px tall over each pane's `rows`, moved as little as
/// possible from `prev` to keep `follow` in sight, with `cap` pins at most.
fn window(
	rows: &[Vec<Placed>; 2],
	prev: &Window,
	follow: Follow,
	budget: f32,
	line: f32,
	cap: usize,
) -> Window {
	let mut next = Window::default();
	for (pane, rows) in rows.iter().enumerate() {
		let Some(content) = rows.last().map(|row| row.bottom) else {
			continue;
		};
		let focus = match follow {
			Follow::Top => Some((0.0, 0.0)),
			Follow::Hold => None,
			Follow::End => Some((content, content)),
			Follow::Playhead => rows
				.iter()
				.find(|row| row.active)
				.map(|row| (row.top, row.bottom)),
			Follow::Failure => Some(
				rows
					.iter()
					.find(|row| row.failed)
					.map_or((0.0, 0.0), |row| (row.top, row.bottom)),
			),
		};
		let cap = if PANES[pane] == "visual" { cap } else { 0 };
		// Pins shorten the view they pin over, which can move the first line
		// and with it the pins: settle both.
		let view = |pins: usize| {
			#[expect(clippy::cast_precision_loss, reason = "two pins at most")]
			let pinned = pins as f32 * line;
			budget - pinned
		};
		// Don't chase the playhead's context back and forth through a loop
		// that fits. Restore context only when the row leaves the visible lines,
		// and keep it once a pin made it leave, or the passes below alternate.
		let mut chase = follow != Follow::Playhead;
		let mut track = |height: f32| {
			let off = prev.off[pane];
			let target = focus.filter(|&(top, bottom)| {
				chase |= top < off - 0.5 || bottom > off + height + 0.5;
				chase
			});
			scroll(off, target, height, content, line)
		};
		let mut pins = Vec::new();
		let mut off = track(budget);
		for _ in 0..3 {
			let again = pinned(rows, off, cap);
			if again == pins {
				break;
			}
			pins = again;
			off = track(view(pins.len()));
		}
		// A scope head on the scrolled window's first line pins too, rather
		// than fading at the edge: its body scrolls up under it, the window's
		// bottom edge stays put, and the cursor below it stays in sight.
		if off > 0.5
			&& pins.len() < cap
			&& let Some(first) = rows.iter().position(|row| row.bottom > off + 0.5)
			&& let (Some(head), Some(body)) = (rows.get(first), rows.get(first + 1))
			&& head.top > off - 0.5
			&& body.depth > head.depth
			&& focus.is_none_or(|(top, _)| top >= head.bottom - 0.5)
			&& head.bottom <= content - view(pins.len() + 1) + 0.5
		{
			off = head.bottom;
			pins = pinned(rows, off, cap);
		}
		next.off[pane] = off;
		next.above |= off > 0.5;
		next.below |= off + view(pins.len()) < content - line * 0.25;
		if cap > 0 {
			next.pins = pins
				.iter()
				.filter_map(|&pin| rows[pin].key.strip_prefix("visual/"))
				.map(str::to_owned)
				.collect();
			next.lead = match next.pins.first() {
				Some(pin) => Some(format!("pin/{pin}")),
				None => rows
					.iter()
					.find(|row| row.bottom > off + 0.5)
					.map(|row| row.key.clone()),
			};
		}
	}
	next
}

/// The scroll offset (px down the pane) of a window `view` px tall over
/// `content`, moved as little as possible from `prev` to keep `focus` (a top
/// and bottom; `None` holds) in sight with [`CONTEXT`] lines around it, as an
/// editor's scroll-off does: whole lines, never past either end.
fn scroll(prev: f32, focus: Option<(f32, f32)>, view: f32, content: f32, line: f32) -> f32 {
	let mut off = prev;
	if let Some((top, bottom)) = focus {
		// In a short window the context gives way to the row itself.
		let context = (CONTEXT * line).min(((view - (bottom - top)) / 2.0).max(0.0));
		if bottom + context > off + view {
			off = bottom + context - view;
		}
		if top - context < off {
			off = top - context;
		}
	}
	if line > 0.0 {
		off = (off / line).round() * line;
	}
	off.clamp(0.0, (content - view).max(0.0))
}

/// The rows a window starting `off` px down pins above itself: the scope
/// heads enclosing its first line (rows of lesser depth before it), the
/// innermost `cap` of them, outermost first.
fn pinned(rows: &[Placed], off: f32, cap: usize) -> Vec<usize> {
	let Some(first) = rows.iter().position(|row| row.bottom > off + 0.5) else {
		return Vec::new();
	};
	let mut depth = rows[first].depth;
	let mut pins = Vec::new();
	for (at, row) in rows[..first].iter().enumerate().rev() {
		if pins.len() == cap || depth == 0 {
			break;
		}
		if row.depth < depth {
			depth = row.depth;
			pins.push(at);
		}
	}
	pins.reverse();
	pins
}

/// Pane `pane`'s drawn rows, px down from its top.
fn placed(ui: &Document, pane: NodeId, rows: &HashMap<String, DrawnRow>) -> Vec<Placed> {
	let origin = ui.rect_now(pane).raw().y;
	ui.children(pane)
		.iter()
		.filter_map(|&row| {
			let key = ui.node(row).attr("data-row".into())?.text()?.into_owned();
			let depth = rows.get(&key)?.value["depth"].as_u64().unwrap_or(0);
			let rect = ui.rect_now(row).raw();
			let scope = ["head", "mid", "tail"]
				.iter()
				.any(|role| ui.has_class(row, role));
			Some(Placed {
				top: rect.y - origin,
				bottom: rect.y - origin + rect.h,
				depth,
				active: ui.has_class(row, "active") || ui.has_class(row, "has-active-segment"),
				failed: ui.has_class(row, "st-fail") && !scope,
				key,
			})
		})
		.collect()
}

/// Scrolls each pane to its [`Window::off`].
fn scroll_panes(cx: &mut Cx<'_>, s: &Shell) {
	for (pane, off) in s.panes.into_iter().zip(s.window.off) {
		if let Some(pane) = pane {
			cx.ui
				.style(pane)
				.var("--sv-off", Length::Px(cx.st.css(-off)));
		}
	}
}

/// Draws the pinned scope heads ([`Window::pins`]) from the presentation's
/// `rows`: copies of the visual rows, outermost first.
fn draw_pins(cx: &mut Cx<'_>, s: &mut Shell, id: &str, rows: &[Value]) {
	let Some(pins) = s.pins else {
		return;
	};
	let ids = std::mem::take(&mut s.window.pins);
	let mut kept = Vec::with_capacity(ids.len());
	for pin in &ids {
		if let Some(row) = rows.iter().find(|row| row["id"].as_str() == Some(pin)) {
			kept.push(draw_row(cx, pins, row, s, id, "pin").0);
		}
	}
	// A copy keeps its element while its row stays pinned (its links and
	// tooltips with it); the rows unpinned leave, and the rest stand in the
	// pins' order, outermost first.
	s.rows.retain(|key, drawn| {
		let stays = !key.starts_with("pin/") || kept.contains(&drawn.el);
		if !stays {
			cx.ui.remove(drawn.el);
		}
		stays
	});
	for (i, &row) in kept.iter().enumerate() {
		let at = cx.ui.children(pins).get(i).copied();
		if at != Some(row) {
			cx.ui.insert_before(pins, row, at);
		}
	}
	s.window.pins = ids;
}

/// Removes the pinned copies and what tracked them, as the body they copy
/// is built anew for another shape.
fn unpin(ui: &mut Document, s: &mut Shell) {
	let Some(pins) = s.pins else {
		return;
	};
	for c in ui.children(pins).to_vec() {
		if ui.node(c).pseudo.is_none() {
			ui.remove(c);
		}
	}
	s.rows.retain(|key, _| !key.starts_with("pin/"));
}

/// Mounts the inspector's replay controls, replay message and output.
fn mount_inspector(cx: &mut Cx<'_>, root: NodeId, shell: &mut Shell, id: &str) -> Inspector {
	let replay = el(cx.ui, root, Tag::Div, "sf-shell-replay");
	let replay_buttons = el(cx.ui, replay, Tag::Div, "sf-shell-controls");
	for (name, value) in replay_labels() {
		control(cx, replay_buttons, id, &name, value, &mut shell.buttons);
	}
	let seek = el(cx.ui, replay, Tag::Div, "sf-shell-seek");
	cx.ui.set_attr(seek, "role", "slider");
	cx.ui.set_attr(seek, "tabindex", "0");
	cx.ui
		.set_attr(seek, "aria-label", tr!("shell.replay_position_arrows_step_home_resets"));
	let (local, key) = (Rc::clone(&shell.local), id.to_owned());
	cx.on(seek, EventKind::Click, move |st: &mut State, ui, ev| {
		let l = local.borrow();
		if l.length == 0 {
			return;
		}
		let rect = ui.rect(seek).raw();
		let fraction = f64::from((ev.x - rect.x) / rect.w.max(1.0)).clamp(0.0, 1.0);
		let cursor = (fraction * f64::from(u32::try_from(l.length).unwrap_or(u32::MAX))).round();
		action(st, &key, &format!("seek:{cursor:.0}"));
	});
	let (local, key) = (Rc::clone(&shell.local), id.to_owned());
	cx.on(seek, EventKind::KeyDown, move |st: &mut State, _, ev| {
		let l = local.borrow();
		if l.length == 0 {
			return;
		}
		let value = match ev.key {
			Some(Key::Left) => format!("seek:{}", l.cursor.saturating_sub(1)),
			Some(Key::Right) => format!("seek:{}", (l.cursor + 1).min(l.length)),
			Some(Key::Home) => String::from("reset"),
			Some(Key::End) => String::from("live"),
			_ => return,
		};
		ev.prevent();
		ev.stop();
		action(st, &key, &value);
	});
	let message = el(cx.ui, root, Tag::Div, "sf-shell-message");
	let output = el(cx.ui, root, Tag::Div, "sf-shell-output");
	cx.ui
		.set_attr(output, "aria-label", tr!("shell.visible_output_at_replay_cursor"));
	Inspector { replay, seek, message, output }
}

fn execution_node<'a>(segment: &'a Value, row: &'a Value) -> Option<&'a str> {
	segment["executionNode"]
		.as_str()
		.or_else(|| segment["node"].as_str())
		.or_else(|| row["node"].as_str())
}

/// Completion identity is independent of a rendered span: recreated spans
/// resume the same exact 500ms decay rather than starting it again.
fn execution_trail(
	cx: &mut Cx<'_>,
	span: NodeId,
	segment: &Value,
	row: &Value,
	trails: &mut Trails,
	local: &Rc<RefCell<Local>>,
) {
	let inherit = segment["node"].is_null() || execution_node(segment, row) == row["node"].as_str();
	if segment["active"]
		.as_bool()
		.unwrap_or_else(|| inherit && row["active"].as_bool().unwrap_or(false))
	{
		return;
	}
	let node = execution_node(segment, row);
	let seq = segment["executionSeq"]
		.as_u64()
		.or_else(|| inherit.then(|| row["executionSeq"].as_u64()).flatten());
	let end = segment["executedAtNs"]
		.as_f64()
		.or_else(|| inherit.then(|| row["executedAtNs"].as_f64()).flatten());
	let (Some(node), Some(seq), Some(end), Some(root)) = (node, seq, end, trails.root) else {
		return;
	};
	let journal_age = ((trails.clock_ns - end) / 1e6).max(0.0);
	let entry = trails
		.anchors
		.entry(node.to_owned())
		.or_insert_with(|| ExecutionAnchor {
			seq,
			at: trails.now - journal_age - if trails.allow_new { 0.0 } else { 500.0 },
		});
	if entry.seq != seq {
		*entry = ExecutionAnchor {
			seq,
			at: trails.now - journal_age - if trails.allow_new { 0.0 } else { 500.0 },
		};
	}
	let age = (trails.now - entry.at).max(0.0);
	if age >= 500.0 {
		return;
	}
	cx.ui.add_class(span, "sf-shell-trail");
	cx.ui
		.style(span)
		.var("--sv-trail-delay", VarValue::Milliseconds(-age));
	local.borrow_mut().active_trails.push(span);
	for kind in [EventKind::AnimationEnd, EventKind::AnimationCancel] {
		let local = Rc::clone(local);
		cx.on(span, kind, move |st: &mut State, ui, ev| {
			if ev.target != span {
				return;
			}
			ui.remove_class(span, "sf-shell-trail");
			let mut local = local.borrow_mut();
			local
				.active_trails
				.retain(|el| *el != span && ui.contains(*el));
			ui.toggle_class(root, "sv-trailing", !local.active_trails.is_empty());
			st.dirty = true;
		});
	}
}

fn segments(
	cx: &mut Cx<'_>,
	parent: NodeId,
	original: bool,
	values: &[Value],
	local: &Rc<RefCell<Local>>,
	id: &str,
	row: &Value,
	trails: &mut Trails,
) {
	let mut failed = Vec::new();
	let steps = local.borrow().steps;
	// The previous segment's step: a step's first segment on the row is its
	// tab stop.
	let mut previous = None;
	let row_reference = Reference::read(row);
	let last_text = values.iter().rposition(|segment| {
		segment["text"]
			.as_str()
			.is_some_and(|text| !text.is_empty())
	});
	for (index, segment) in values.iter().enumerate() {
		let node = execution_node(segment, row);
		if segment["state"] == "fail" && !node.is_some_and(|node| failed.contains(&node)) {
			let glyph = loose(cx.ui, Tag::Span, "sf-shell-part-g");
			cx.ui.set_text(glyph, "×");
			cx.ui
				.set_attr(glyph, "title", tr!("shell.failed_executable_part_inspect_for_exit"));
			cx.ui.append(parent, glyph);
			if let Some(node) = node {
				failed.push(node);
			}
		}
		// Built detached, appended once drawn.
		let span = loose(cx.ui, Tag::Span, "sf-shell-segment");
		let styles = segment["style"].as_str().unwrap_or_default();
		let devnull = styles.split_whitespace().find_map(discard);
		if let Some((icon, _)) = devnull {
			cx.ui.append_text(span, " ");
			chips::append_icon(cx.ui, span, icon);
		} else {
			let text = segment["text"].as_str().unwrap_or_default();
			let text = if row.is_object() && Some(index) == last_text {
				text
					.strip_suffix('\n')
					.map_or(text, |text| text.strip_suffix('\r').unwrap_or(text))
			} else {
				text
			};
			cx.ui.set_text(span, text);
		}
		execution_trail(cx, span, segment, row, trails, local);
		let mut chip = false;
		for style in styles.split_whitespace() {
			let token = match style {
				"cmd" | "fn" => "tk-function",
				"flag" => "tk-operator",
				"path" | "str" => "tk-string",
				"var" => "tk-variable",
				"subst" | "kw" => "tk-keyword",
				"op" | "redir" => "tk-operator",
				"num" => "tk-number",
				"comment" => "tk-comment",
				"chip" => "sv-chip",
				"badge" => "sv-badge",
				"secret" => "sv-secret",
				_ => "",
			};
			chip |= matches!(style, "chip" | "badge");
			if !token.is_empty() {
				cx.ui.add_class(span, token);
			}
		}
		cx.ui
			.toggle_class(span, "active", segment["active"].as_bool().unwrap_or(false));
		cx.ui
			.toggle_class(span, "st-skipped", segment["state"] == "skipped");
		if let Some(lang) = segment["language"].as_str() {
			cx.ui.set_attr(span, "data-language", lang.to_owned());
		}
		let expanded = segment["expanded"].as_str();
		let tip = segment["tip"].as_str();
		let reference = Reference::within(segment, &row_reference);
		if steps {
			// No details panel: a tip is only the tooltip.
			link(cx, span, original, reference, local, id, String::new(), None);
			let lead = node.is_some() && node != previous;
			step(cx, span, node, step_hit(segment, row, chip), lead, local, id);
			previous = node;
			if let Some(tip) = tip.filter(|tip| !tip.is_empty()) {
				cx.ui.set_attr(span, "title", tip.to_owned());
			}
		} else {
			let activation = if chip && expanded.is_some() {
				Some(true)
			} else if chip && tip.is_some() {
				Some(false)
			} else {
				None
			};
			let detail = if activation.is_some() {
				expanded.or(tip).unwrap_or_default().to_owned()
			} else {
				String::new()
			};
			link(cx, span, original, reference, local, id, detail, activation);
		}
		if let Some((_, what)) = devnull {
			cx.ui.set_attr(span, "aria-label", what);
			if cx.ui.attr(span, "title").is_none() {
				cx.ui.set_attr(span, "title", what);
			}
		}
		cx.ui.append(parent, span);
	}
}

/// The icon and spoken name that replace a `/dev/null` redirect badge's
/// emoji label (` 🔇 err`), by the `badge-discard-*` style token omp tags it
/// with: the glyphs omp's TUI draws from its Nerd Font.
fn discard(style: &str) -> Option<(Icon, &'static str)> {
	match style {
		"badge-discard-out" => Some((Icon::MessageOff, "stdout to /dev/null")),
		"badge-discard-err" => Some((Icon::WarnX, "stderr to /dev/null")),
		"badge-discard-all" => Some((Icon::VolumeX, "stdout and stderr to /dev/null")),
		_ => None,
	}
}

fn row_values<'a>(value: &'a Value, key: &str) -> &'a [Value] {
	value[key].as_array().map_or(&[], Vec::as_slice)
}

fn row_failure(value: &Value) -> bool {
	value["state"] == "fail"
		&& !matches!(value["role"].as_str(), Some("head" | "mid" | "tail"))
		&& !row_values(value, "segments")
			.iter()
			.any(|segment| segment["state"] == "fail")
}

fn draw_row(
	cx: &mut Cx<'_>,
	parent: NodeId,
	value: &Value,
	shell: &mut Shell,
	id: &str,
	prefix: &str,
) -> (NodeId, bool) {
	let key = &mut shell.row_key;
	key.clear();
	key.push_str(prefix);
	key.push('/');
	key.push_str(value["id"].as_str().unwrap_or_default());
	let original = prefix == "original";
	let seen = shell.seen;
	if let Some(drawn) = shell.rows.get_mut(key.as_str()) {
		let first = drawn.seen != seen;
		drawn.seen = seen;
		patch_row(cx, drawn, value, &shell.local, &mut shell.trails, id, original);
		return (drawn.el, first);
	}
	// Built detached, appended once drawn.
	let row = loose(cx.ui, Tag::Div, "sf-shell-row");
	cx.ui.set_attr(row, "data-row", key.clone());
	let gutter = el(cx.ui, row, Tag::Span, "sf-shell-g");
	let effects = el(cx.ui, row, Tag::Span, "sf-shell-effects");
	// The line fills the space between effects and right-aligned meta;
	// notes can wrap under the code rather than narrow it.
	let line = el(cx.ui, row, Tag::Span, "sf-shell-line");
	let text = el(cx.ui, line, Tag::Span, "sf-shell-t");
	let notes = el(cx.ui, line, Tag::Span, "sf-shell-annotations");
	let meta = el(cx.ui, row, Tag::Span, "sf-shell-m");
	let mut drawn = DrawnRow {
		el: row,
		gutter,
		marker: None,
		effects,
		line,
		text,
		notes,
		meta,
		value: Value::Null,
		seen,
		rebase: false,
		cell: 0.0,
	};
	patch_row(cx, &mut drawn, value, &shell.local, &mut shell.trails, id, original);
	cx.ui.append(parent, row);
	shell.rows.insert(key.clone(), drawn);
	(row, true)
}

fn patch_row(
	cx: &mut Cx<'_>,
	drawn: &mut DrawnRow,
	value: &Value,
	local: &Rc<RefCell<Local>>,
	trails: &mut Trails,
	id: &str,
	original: bool,
) {
	let row = drawn.el;
	let fresh = drawn.marker.is_none();
	let steps = local.borrow().steps;
	let cell = cx.st.css(cx.env.cell.w);
	let note_resize =
		!original && drawn.cell != cell && !row_values(value, "annotations").is_empty();
	let equal = &drawn.value == value;
	if !fresh && !drawn.rebase && !note_resize && equal {
		return;
	}
	let old = &drawn.value;
	let changed = |key: &str| fresh || old[key] != value[key];
	let role = value["role"].as_str().unwrap_or("stmt");
	if changed("role") {
		for r in ["stmt", "head", "mid", "tail", "raw", "context", "document"] {
			cx.ui.toggle_class(row, r, r == role);
		}
	}
	if changed("state") {
		let state = value["state"].as_str().unwrap_or("pending");
		for (st, class) in [
			("pending", "st-pending"),
			("running", "st-running"),
			("ok", "st-ok"),
			("fail", "st-fail"),
			("skipped", "st-skipped"),
		] {
			cx.ui.toggle_class(row, class, state == st);
		}
	}
	if changed("active") {
		cx.ui
			.toggle_class(row, "active", value["active"].as_bool().unwrap_or(false));
	}
	let code_changed = changed("segments");
	let code = row_values(value, "segments");
	if code_changed {
		cx.ui
			.toggle_class(row, "has-active-segment", code.iter().any(|s| s["active"] == true));
	}
	let refs = changed("node") || changed("range");
	if refs && !fresh {
		// The row itself survives, but its source attributes describe a
		// different token ([`link`] gives it the new one).
		for attr in ["data-node", "data-range"] {
			cx.ui.remove_attr(row, attr);
		}
		let mut local = local.borrow_mut();
		local.hovered.retain(|(el, ..)| *el != row);
		cx.ui.remove_class(row, "linked");
		if let Some(link) = local.links.get_mut(&row) {
			link.linked = false;
		}
	}
	if refs {
		link(cx, row, original, Reference::read(value), local, id, String::new(), None);
	}
	let fail = row_failure(value);
	if fresh || row_failure(old) != fail || (!original && (refs || changed("detail"))) {
		cx.ui.set_text(drawn.gutter, if fail { "×" } else { "" });
		// Every row keeps a marker slot; only the executing one shows it.
		let marker = el(cx.ui, drawn.gutter, Tag::Span, "sf-shell-mark");
		cx.ui.set_attr(marker, "aria-hidden", "true");
		drawn.marker = Some(marker);
		if !original && !steps {
			let inspect = el(cx.ui, drawn.gutter, Tag::Button, "sf-shell-node-select");
			cx.ui.set_attr(inspect, "type", "button");
			cx.ui
				.set_attr(inspect, "aria-label", tr!("shell.inspect_command"));
			link(
				cx,
				inspect,
				original,
				Reference::read(value),
				local,
				id,
				value["detail"].as_str().unwrap_or_default().to_owned(),
				Some(false),
			);
		}
	}
	if refs || changed("effects") {
		// By place: a chip keeps its element (its link and tooltip with it).
		let effects = row_values(value, "effects").iter().enumerate();
		let chips = view::keyed_rows(cx.ui, drawn.effects, effects, |doc, _| {
			let chip = doc.create(Tag::Span);
			doc.add_class(chip, "sf-shell-effect");
			chip
		});
		for (chip, effect) in chips {
			cx.ui
				.set_text(chip, effect["glyph"].as_str().unwrap_or_default());
			let detail = format!(
				"{}: {}",
				effect["label"].as_str().unwrap_or_default(),
				effect["why"].as_str().unwrap_or_default()
			);
			tip_or_link(cx, chip, original, Reference::read(value), local, id, detail, steps);
		}
	}
	if changed("depth") {
		cx.ui
			.style(drawn.line)
			.var("--sf-shell-d", value["depth"].as_u64().unwrap_or(0));
	}
	// Segment crosslinks, line endings and trails also read inherited row
	// fields: equal segment arrays alone don't prove their DOM is current.
	if drawn.rebase
		|| code_changed
		|| refs
		|| old.is_object() != value.is_object()
		|| ["active", "executionSeq", "executedAtNs"]
			.into_iter()
			.any(changed)
	{
		for c in cx.ui.children(drawn.text).to_vec() {
			if cx.ui.node(c).pseudo.is_none() {
				cx.ui.remove(c);
			}
		}
		segments(cx, drawn.text, original, code, local, id, value, trails);
	}
	// Setter notes can move without retokenizing the source. The original
	// split pane never shows them.
	if !original && (refs || changed("annotations") || note_resize) {
		draw_notes(cx, drawn.notes, value, local, id, cell);
	}
	if changed("meta") || changed("role") {
		cx.ui.set_text(
			drawn.meta,
			if matches!(role, "mid" | "tail") {
				""
			} else {
				value["meta"].as_str().unwrap_or_default()
			},
		);
	}
	drawn.rebase = false;
	drawn.cell = cell;
	if !equal {
		drawn.value = value.clone();
	}
}

fn draw_notes(
	cx: &mut Cx<'_>,
	notes: NodeId,
	value: &Value,
	local: &Rc<RefCell<Local>>,
	id: &str,
	cell: f32,
) {
	let steps = local.borrow().steps;
	let annotations = row_values(value, "annotations");
	// The first note's prefix: its name, separator, value and one rounding
	// cell. Spacing stays outside so short values do not become ellipses
	// at the boundary.
	if let Some(first) = annotations.first() {
		let value_cells = first["value"]
			.as_str()
			.unwrap_or_default()
			.chars()
			.count()
			.clamp(1, 8);
		let name_cells = text::cells(first["name"].as_str().unwrap_or_default());
		cx.ui
			.style(notes)
			.var("--sv-note-min", Length::Px(cells(cell, name_cells + 4 + value_cells)));
	}
	let row_reference = Reference::read(value);
	// By place: a note keeps its element (its link and tooltip with it) as
	// its value moves on.
	let drawn = view::keyed_rows(cx.ui, notes, annotations.iter().enumerate(), |doc, _| {
		let note = doc.create(Tag::Span);
		doc.add_class(note, "sf-shell-annotation");
		for class in ["tk-variable", "tk-operator", "tk-string"] {
			let part = doc.create(Tag::Span);
			doc.add_class(part, class);
			doc.append(note, part);
		}
		note
	});
	for (note, annotation) in drawn {
		let name = annotation["name"].as_str().unwrap_or_default();
		let recorded = annotation["value"].as_str().unwrap_or_default();
		let preview = note_value(recorded);
		// It starts at its name, separator and one cell for the value's
		// ellipsis and grows to its whole width (CSS `max-width:
		// max-content` does not bound a flex item), plus a pixel: text
		// runs measure a fraction wider than their cells.
		let name_cells = text::cells(name);
		let whole = name_cells + 3 + text::cells(&preview);
		cx.ui
			.style(note)
			.var("--sv-name-min", Length::Px(cells(cell, name_cells + 4)))
			.var("--sv-note-max", Length::Px(cells(cell, whole) + 1.0));
		cx.ui.set_attr(note, "data-watch", name.to_owned());
		match annotation["scopeId"].as_str() {
			Some(scope) => cx.ui.set_attr(note, "data-scope", scope.to_owned()),
			None => cx.ui.remove_attr(note, "data-scope"),
		}
		match annotation["setterSeq"].as_u64() {
			Some(seq) => cx.ui.set_attr(note, "data-setter-seq", seq.to_string()),
			None => cx.ui.remove_attr(note, "data-setter-seq"),
		}
		if let &[variable, equals, literal] = cx.ui.children(note) {
			cx.ui.set_text(variable, name);
			cx.ui.set_text(equals, " = ");
			cx.ui.set_text(literal, &preview);
		}
		let mut detail = format!("{name} = {recorded}");
		if let Some(scope) = annotation["scope"].as_str() {
			let _ = write!(detail, "\nScope: {scope}");
		}
		if let Some(scope) = annotation["scopeId"].as_str() {
			let _ = write!(detail, "\nScope identity: {scope}");
		}
		if let Some(length) = annotation["fullLength"].as_u64() {
			let _ = write!(detail, "\nOriginal length: {length}; recorded value may be truncated");
		}
		if let Some(seq) = annotation["setterSeq"].as_u64() {
			let _ = write!(detail, "\nSetter event: {seq}");
		}
		let reference = Reference::within(annotation, &row_reference);
		tip_or_link(cx, note, false, reference, local, id, detail, steps);
	}
}

/// Binds an effect chip or a note: its `detail` only as the tooltip in step
/// mode (no details panel there), else a [`link`] opening the details.
fn tip_or_link(
	cx: &mut Cx<'_>,
	element: NodeId,
	original: bool,
	reference: Reference,
	local: &Rc<RefCell<Local>>,
	id: &str,
	detail: String,
	steps: bool,
) {
	if steps {
		link(cx, element, original, reference, local, id, String::new(), None);
		cx.ui.set_attr(element, "title", detail);
	} else {
		link(cx, element, original, reference, local, id, detail, Some(false));
	}
}

/// The most cells a note's value shows.
const NOTE_VALUE_CELLS: usize = 16;

/// What a note shows of `value`: line breaks as `↵`, `""` when empty, and
/// past [`NOTE_VALUE_CELLS`] cut to an ellipsis (the note's title has it all).
fn note_value(value: &str) -> String {
	let mut shown = String::new();
	let mut width = 0;
	// The longest prefix that leaves the ellipsis its cell.
	let mut cut = 0;
	for ch in value.chars() {
		let ch = if matches!(ch, '\n' | '\r') { '↵' } else { ch };
		width += segment::char_width(ch);
		if width > NOTE_VALUE_CELLS {
			shown.truncate(cut);
			shown.push('…');
			return shown;
		}
		shown.push(ch);
		if width < NOTE_VALUE_CELLS {
			cut = shown.len();
		}
	}
	if shown.is_empty() {
		shown.push_str("\"\"");
	}
	shown
}

/// The CSS px of `n` grid cells, `cell` px each.
fn cells(cell: f32, n: usize) -> f32 {
	f32::from(u16::try_from(n).unwrap_or(u16::MAX)) * cell
}

/// Keeps the switch's room at the end of row `lead` ([`Shell::lead`];
/// a redrawn row loses its spacer, so it is re-added). Split panes reserve it
/// in CSS instead.
fn reserve_tools(ui: &mut Document, shell: &mut Shell, lead: Option<NodeId>) {
	if let Some(gap) = shell.tools_gap {
		let placed = lead
			.is_some_and(|row| ui.parent(gap) == Some(row) && ui.children(row).last() == Some(&gap));
		if placed {
			return;
		}
		if ui.contains(gap) {
			ui.remove(gap);
		}
		shell.tools_gap = None;
	}
	if let Some(row) = lead {
		let gap = el(ui, row, Tag::Span, "sf-shell-tools-gap");
		ui.set_attr(gap, "aria-hidden", "true");
		shell.tools_gap = Some(gap);
	}
}

/// Reconcile row membership separately from payloads. A streaming tail can
/// grow, shrink or retokenize without replacing the preceding rows.
fn sync_rows(cx: &mut Cx<'_>, shell: &mut Shell, id: &str, values: [&[Value]; 2]) {
	shell.seen = !shell.seen;
	let mut order = std::mem::take(&mut shell.order);
	for (i, rows) in values.into_iter().enumerate() {
		order[i].clear();
		if let Some(pane) = shell.panes[i] {
			order[i].extend(shell.titles[i]);
			for value in rows {
				let (row, first) = draw_row(cx, pane, value, shell, id, PANES[i]);
				if first {
					order[i].push(row);
				}
			}
		}
	}
	shell.rows.retain(|key, row| {
		if row.seen == shell.seen || key.starts_with("pin/") {
			true
		} else {
			cx.ui.remove(row.el);
			false
		}
	});
	for (pane, order) in shell.panes.into_iter().zip(&order) {
		if let Some(pane) = pane {
			place(cx.ui, pane, order);
		}
	}
	shell.order = order;
}

/// Draws Raw/Pseudo semantic rows; parsing and execution remain host-owned.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, _pass: Pass) {
	let props = Props(node.props());
	let root = m.el;
	m.fit = Some(FitWhen { resize: true, ..FitWhen::default() });
	let shell = m.state::<Shell>();
	let id = node.id();
	if shell.toolbar.is_none() {
		mount(cx, root, shell, id);
	}
	let inspector = props.flag("inspector");
	let preview = props
		.obj("preview")
		.and_then(|preview| preview.count("lines"))
		.filter(|_| !inspector);
	if preview != shell.preview {
		shell.preview = preview;
		shell.expanded = false;
	}
	cx.ui.toggle_class(root, "sv-inspector", inspector);
	let steps = props.flag("steps");
	cx.ui.toggle_class(root, "sv-steps", steps);
	if inspector && shell.inspector.is_none() {
		shell.inspector = Some(mount_inspector(cx, root, shell, id));
	} else if !inspector && let Some(parts) = shell.inspector.take() {
		for part in [parts.replay, parts.message, parts.output] {
			cx.ui.remove(part);
		}
		shell.buttons.clear();
	}
	let Some(p) = props.obj("presentation") else {
		if let Some(details) = shell.local.borrow().details {
			cx.ui.set_text(
				details,
				&tr!("shell.shell_visualization_unavailable_presentation_is_required"),
			);
			cx.ui.add_class(details, "open");
		}
		return;
	};
	let prefs = p.obj("preferences");
	let view = if prefs.and_then(|prefs| prefs.str("view")) == Some("raw") {
		"raw"
	} else {
		"pseudo"
	};
	let split = view == "pseudo" && prefs.is_some_and(|p| p.flag("split"));
	shell.local.borrow_mut().raw = view == "raw";
	if let Some(toggle) = shell.view_toggle {
		view_label(cx.ui, toggle, view == "raw");
	}
	let layers = prefs.and_then(|p| p.obj("layers"));
	let timeline = p.obj("timeline");
	let length = timeline.and_then(|t| t.count("length")).unwrap_or(0);
	let cursor = timeline.and_then(|t| t.count("cursor")).unwrap_or(length);
	let replay = prefs.is_some_and(|prefs| prefs.get("cursor").is_some());
	let playing = prefs.is_some_and(|prefs| prefs.flag("playing"));
	let epoch = props.get("replayEpoch").and_then(Value::as_u64);
	let rebase = shell.trails.had_snapshot
		&& (epoch != shell.trails.epoch
			|| replay != shell.trails.replay
			|| cursor < shell.trails.cursor
			|| (epoch.is_none() && replay && !playing && cursor != shell.trails.cursor));
	if rebase {
		shell.trails.anchors.clear();
		let old = std::mem::take(&mut shell.local.borrow_mut().active_trails);
		for span in old {
			if cx.ui.contains(span) {
				cx.ui.remove_class(span, "sf-shell-trail");
			}
		}
		for row in shell.rows.values_mut() {
			row.rebase = true;
		}
	}
	let stepped = replay && cursor > shell.trails.cursor && shell.trails.had_snapshot && !rebase;
	shell.trails.allow_new = playing
		|| (!rebase
			&& ((!replay && props.flag("liveOrigin"))
				|| (shell.trails.had_snapshot
					&& (stepped || (!replay && (p.flag("executing") || shell.trails.was_executing))))));
	shell.trails.now = cx.env.now;
	shell.trails.clock_ns = timeline
		.and_then(|timeline| timeline.num("elapsedNs"))
		.unwrap_or(0.0);
	shell.trails.root = Some(root);
	shell.trails.epoch = epoch;
	shell.trails.replay = replay;
	shell.trails.cursor = cursor;
	shell.trails.had_snapshot = true;
	shell.trails.was_executing = p.flag("executing");
	{
		let mut local = shell.local.borrow_mut();
		local.length = u64::try_from(length).unwrap_or(u64::MAX);
		local.cursor = u64::try_from(cursor).unwrap_or(u64::MAX);
		let selected = prefs
			.and_then(|p| p.get("selectedNode"))
			.and_then(Value::as_str)
			.map(str::to_owned);
		if shell.selection != selected {
			local.selected = selected
				.clone()
				.map(|node| Reference { node: Some(node), range: None });
			shell.selection = selected;
		}
		if local.steps != steps {
			local.steps = steps;
			local.step_hover = None;
		}
		local.focus.clear();
		local.focus.extend(
			props
				.get("focus")
				.and_then(Value::as_array)
				.into_iter()
				.flatten()
				.filter_map(Value::as_str)
				.map(str::to_owned),
		);
		// Step mode has no details panel.
		if steps && let Some(details) = local.details {
			cx.ui.set_text(details, "");
			cx.ui.remove_class(details, "open");
		}
	}
	// A run starts with its first retained record: before that nothing ran
	// (the command may still stream in), so nothing dims, although an
	// unstarted trace counts as executing.
	let underway = p.flag("executing") && length > 0;
	cx.ui
		.toggle_class(root, "sv-running", p.flag("running") || underway || playing);
	let stream = props.flag("stream");
	cx.ui.toggle_class(root, "sv-stream", stream);
	shell.follow = if stream {
		Follow::End
	} else if p.flag("running") || playing {
		Follow::Playhead
	} else if underway {
		Follow::Hold
	} else if p.flag("executing") {
		Follow::Top
	} else {
		Follow::Failure
	};
	// The window glides after the playhead; the write head it keeps at once.
	shell.glide = !stream;
	cx.ui
		.toggle_class(root, "sv-no-color", layers.is_some_and(|layers| !layers.flag("color")));
	cx.ui.set_attr(root, "data-view", view.to_owned());
	for (button, value) in &shell.buttons {
		let on = if let Some(speed) = value.strip_prefix("speed:") {
			prefs
				.and_then(|p| p.num("speed"))
				.unwrap_or(1.0)
				.to_string()
				== speed
		} else {
			match value.as_str() {
				"play" => playing,
				"live" => !replay,
				_ => false,
			}
		};
		cx.ui.toggle_class(*button, "pressed", on);
		cx.ui
			.set_attr(*button, "aria-pressed", if on { "true" } else { "false" });
		let disabled = length == 0;
		cx.ui.toggle_class(*button, "disabled", disabled);
		cx.ui
			.set_attr(*button, "aria-disabled", if disabled { "true" } else { "false" });
		if disabled {
			cx.ui.set_attr(
				*button,
				"title",
				tr!("shell.replay_unavailable_no_retained_execution_history"),
			);
		} else {
			cx.ui.remove_attr(*button, "title");
		}
	}
	if let Some(parts) = &shell.inspector {
		let seek = parts.seek;
		cx.ui.set_attr(seek, "aria-valuemin", "0");
		cx.ui.set_attr(seek, "aria-valuemax", length.to_string());
		cx.ui.set_attr(seek, "aria-valuenow", cursor.to_string());
		let progress = if length == 0 {
			0.0
		} else {
			timeline.and_then(|t| t.num("cursor")).unwrap_or(0.0)
				/ timeline.and_then(|t| t.num("length")).unwrap_or(1.0)
		};
		#[expect(clippy::cast_possible_truncation, reason = "a CSS percentage")]
		let percent = Length::Percent((progress * 100.0) as f32);
		cx.ui.style(seek).var("--sv-progress", percent);
		cx.ui
			.set_text(parts.output, p.str("output").unwrap_or_default());
		let mut text = p.str("message").unwrap_or_default().to_owned();
		if length == 0 {
			if !text.is_empty() {
				text.push_str(" · ");
			}
			text.push_str(&tr!("shell.replay_unavailable_no_retained_execution_history"));
		}
		if timeline.is_some_and(|timeline| timeline.flag("trimmed")) {
			if !text.is_empty() {
				text.push_str(" · ");
			}
			text.push_str(&tr!("shell.retained_execution_history_was_truncated"));
		}
		cx.ui.set_text(parts.message, &text);
	}
	let shape = (view == "raw", split, steps);
	let Some(body) = shell.body else {
		return;
	};
	if shell.shape != Some(shape) {
		for c in cx.ui.children(body).to_vec() {
			if cx.ui.node(c).pseudo.is_none() {
				cx.ui.remove(c);
			}
		}
		unpin(cx.ui, shell);
		shell.rows.clear();
		shell.window.pins.clear();
		shell.window.lead = None;
		shell.shape = Some(shape);
		cx.ui.toggle_class(body, "split", split);
		let original = split.then(|| el(cx.ui, body, Tag::Div, "sf-shell-original"));
		let visual = el(cx.ui, body, Tag::Div, "sf-shell-visual");
		shell.panes = [original, Some(visual)];
		shell.titles = [
			original.map(|pane| label(cx.ui, pane, "sf-shell-pane-title", &tr!("shell.original"))),
			split.then(|| label(cx.ui, visual, "sf-shell-pane-title", &tr!("shell.visualization"))),
		];
		scroll_panes(cx, shell);
	}
	sync_rows(cx, shell, id, [p.arr("original"), p.arr("rows")]);
	// A command longer than its preview clamps before it first lays out, as
	// its fit would: the rows past the clip then skip their contents from the
	// start (`content.css`) rather than all laying out to find it long. A row
	// takes a line at least, so more rows than lines always clamp.
	if !shell.clamped
		&& let Some(lines) = shell.preview
		&& !cx.opened(node)
		&& (!shell.expanded || cx.folded(node).is_some())
		&& shell.order[1].len() - usize::from(shell.titles[1].is_some()) > lines
	{
		#[expect(clippy::cast_precision_loss, reason = "a small line count")]
		let px = lines as f32 * cx.st.line;
		cx.ui.add_class(root, "clamped");
		cx.ui
			.style(body)
			.var("--sf-clamp", Length::Px(cx.st.css(px)));
	}
	draw_pins(cx, shell, id, p.arr("rows"));
	let lead = shell.lead(cx.ui, split);
	reserve_tools(cx.ui, shell, lead);
	// Only the first executing visual row carries a marker, never its
	// copies in the original or pinned panes.
	let marker = if p.flag("running") || playing {
		shell.order[1]
			.iter()
			.copied()
			.find(|&row| cx.ui.has_class(row, "active") || cx.ui.has_class(row, "has-active-segment"))
			.and_then(|row| cx.ui.node(row).attr("data-row".into())?.text())
			.and_then(|key| shell.rows.get(key.as_ref())?.marker)
	} else {
		None
	};
	if shell.playhead != marker {
		if let Some(old) = shell.playhead.filter(|&el| cx.ui.contains(el)) {
			cx.ui.set_text(old, "");
			cx.ui.remove_class(old, "sf-shell-playhead");
		}
		if let Some(new) = marker {
			cx.ui.set_text(new, "▸");
			cx.ui.add_class(new, "sf-shell-playhead");
		}
		shell.playhead = marker;
	}
	let mut local = shell.local.borrow_mut();
	local.active_trails.retain(|el| cx.ui.contains(*el));
	cx.ui
		.toggle_class(root, "sv-trailing", !local.active_trails.is_empty());
	refresh_links(cx.ui, &mut local);
	apply_steps(cx.ui, &mut local);
}

#[cfg(test)]
mod tests;
