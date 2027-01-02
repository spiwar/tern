//! The hold menu: what a long press on the omp transcript opens on a phone
//! ([`crate::Env::phone`]).
//!
//! A finger held on a turn (a block whose chat part is `prompt` or `reply`),
//! a tool card or a code block lifts a preview of it over the
//! blurred chat with its actions under it, so the transcript itself shows no
//! buttons at rest. The press arrives as the engine's secondary press
//! ([`press`]); the menu is built from the document on the next sync
//! ([`sync`]). A finger held on a word of a message selects it instead, under
//! the host's own menu ([`crate::select`]), whose More opens this one with the
//! selection's rows ahead of the message's ([`hold_selected`]):
//!
//! - a prompt: the turn's actions omp lists for a long press (`actions.hold`:
//!   Copy message, Edit & resend, Retry turn, Rewind to here…, Fork from here),
//!   else those of its hover toolbar (Copy message, Rewind…), then Select
//!   text…; its turn heads the preview and its time is in the foot;
//! - a reply: likewise (Copy reply, Retry turn, Rewind to here…, Fork from
//!   here), Select text…, and the turn's usage line at its desktop size in the
//!   foot;
//! - a tool card: Copy command, Copy output, Open file, Open full screen
//!   ([`crate::page`]) and Expand or Collapse;
//! - a code block: Copy code and Open full screen;
//! - any other node with `actions.hold`: those entries, under its text.
//!
//! An entry's `detail` reads dim at its row's end (Edit & resend's "To
//! composer"). A tap anywhere outside the preview and menu, or on a row,
//! closes it (a quick fade); a row
//! runs its action at once. The lift plays a medium haptic; a copy or Edit &
//! resend a light one, Retry turn a medium one, Fork from here a success,
//! any other row a selection tick. Edit & resend also unfolds the composer
//! over the keyboard ([`Output::Compose`]), where omp puts the prompt.
//!
//! DOM (in `layer`): `div.sf-hold > div.sf-hold-scrim + div.sf-hold-card >`
//! `(div.sf-hold-head, div.sf-hold-lift[.user|.mono], div.sf-hold-menu >`
//! `(button.sf-hold-row > i.ico + span.sf-hold-label + span.sf-hold-value)…`
//! `+ div.sf-hold-foot | div.sf-hold-text)`.

use stencil_i18n::tr;
use stencil_term::{
	Document, Kind, Node,
	surface::part::{self, Chat},
};
use stencil_ui::{
	Document as UiDocument, Event, EventKind, InlineStyle, NodeId, PointerButton, Tag,
	css::{Length, Property},
	ui,
};
use tern_icons::Icon;

use crate::{
	Haptic,
	kinds::{self, chips},
	page::{self, Content},
	props::Props,
	select,
	view::{self, Cx, Output, State},
};

/// Room kept between the menu's card and the pane's edges (px).
const MARGIN: f32 = 12.0;

/// A long press waiting for the document.
pub struct Press {
	/// The ids of the nodes under the finger, innermost first.
	ids:      Vec<String>,
	/// The element it landed on.
	el:       NodeId,
	/// The host's rows for the text selected there, which ask for the menu of
	/// the message it is in.
	selected: Option<Vec<Row>>,
}

/// The open menu.
pub struct Hold {
	root:    NodeId,
	choices: Vec<Choice>,
	card:    NodeId,
	text:    String,
	/// The view's state, for the page a row opens.
	rc:      std::rc::Weak<std::cell::RefCell<State>>,
}

/// What a row does.
#[derive(Clone)]
enum Choice {
	/// Runs the program's action `act` on node `id`, as a click on it does.
	Act { id: String, act: String },
	/// Puts the text on the clipboard.
	Copy(String),
	/// Opens the file or address.
	Open(String),
	/// Shows the file in the host's file browser.
	Files(String),
	/// Shows the content full screen.
	Page(Content),
	/// Folds or unfolds the tool card.
	Toggle(String),
	/// Shows the held text to select.
	Select,
	/// Runs the host's action.
	Host(select::Run),
}

/// A row of the menu being built.
struct Row {
	icon:   Icon,
	label:  String,
	value:  Option<String>,
	choice: Choice,
}

/// Listens on `main` for the long presses the menu answers (once, at mount).
pub fn listen(ui: &mut UiDocument, rc: &std::rc::Rc<std::cell::RefCell<State>>, main: NodeId) {
	let rc = std::rc::Rc::clone(rc);
	ui.on_event(main, EventKind::PointerDown, move |ui, ev| {
		let Ok(mut st) = rc.try_borrow_mut() else {
			return;
		};
		press(&mut st, ui, ev);
	});
}

/// A secondary press in `main` (a finger's long press) on the phone: takes it
/// for the menu, to open on the next sync, when it landed in a node that may
/// have one ([`holds`]); anywhere else it goes on to the host's menu.
fn press(st: &mut State, ui: &UiDocument, ev: &mut Event) {
	if !st.host.phone || ev.button != PointerButton::Secondary || st.chrome.hold.is_some() {
		return;
	}
	let ids = ids(st, ui, ev.target);
	if !holds(st, &ids) {
		return;
	}
	ev.stop();
	st.chrome.press = Some(Press { ids, el: ev.target, selected: None });
	st.dirty = true;
}

/// The ids of the nodes of `main` that `el` is in, innermost first.
fn ids(st: &State, ui: &UiDocument, el: NodeId) -> Vec<String> {
	ui.inclusive_ancestors(el)
		.take_while(|&n| n != st.regions[0])
		.filter_map(|n| Some(ui.attr(n, "data-id")?.text()?.into_owned()))
		.collect()
}

/// Has the next [`sync`] open the menu of the message that `at` is in, for
/// text selected there: `actions` and its code block's rows come first.
pub fn hold_selected(st: &mut State, ui: &UiDocument, at: NodeId, actions: Vec<select::Action>) {
	let rows = actions
		.into_iter()
		.map(|a| row(a.icon, &a.label, None, Choice::Host(a.run)))
		.collect();
	st.chrome.press = Some(Press { ids: ids(st, ui, at), el: at, selected: Some(rows) });
	st.dirty = true;
}

/// Opens the menu a [`press`] asked for, now that the document is at hand.
/// Returns whether the DOM changed.
pub fn sync(cx: &mut Cx<'_>) -> bool {
	let Some(mut press) = cx.st.chrome.press.take() else {
		return false;
	};
	if !cx.env.phone {
		return false;
	}
	let doc = cx.doc();
	let Some((target, lift, head, rows, foot)) = menu(cx, doc, &mut press) else {
		return false;
	};
	let Some(el) = cx.st.nodes.get(&target).map(|m| m.el) else {
		return false;
	};
	let src = held_block(cx.ui, press.el);
	open(cx, el, src, &lift, head.as_deref(), rows, foot.as_deref());
	true
}

/// The held node's id, its preview, head, rows and foot.
type Menu = (String, Lift, Option<String>, Vec<Row>, Option<String>);

/// The preview: copies of the held thing's blocks, and how it reads.
struct Lift {
	blocks: Vec<Block>,
	class:  Option<&'static str>,
}

impl Lift {
	/// A preview of one block of `text`.
	fn one(text: String, class: Option<&'static str>) -> Self {
		Self { blocks: vec![Block { text, look: Look::Prose, src: None }], class }
	}

	/// Its text whole, as Select text… shows it.
	fn text(&self) -> String {
		let mut out = String::new();
		for (i, b) in self.blocks.iter().enumerate() {
			if i > 0 {
				let item = b.look == Look::Item && self.blocks[i - 1].look == Look::Item;
				out.push_str(if item { "\n" } else { "\n\n" });
			}
			out.push_str(b.text.trim_end());
		}
		out
	}
}

/// One block of the preview (`div.sf-hold-b`).
struct Block {
	text: String,
	look: Look,
	/// The transcript's element it copies, to line the preview up with the
	/// held block ([`held_block`]).
	src:  Option<NodeId>,
}

/// How a [`Block`] reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
	Prose,
	Head,
	Item,
	Code,
}

impl Look {
	/// Its class beside `sf-hold-b`.
	const fn class(self) -> Option<&'static str> {
		match self {
			Self::Prose => None,
			Self::Head => Some("head"),
			Self::Item => Some("item"),
			Self::Code => Some("code"),
		}
	}
}

/// Whether a long press on the nodes `ids` (innermost first) is the hold
/// menu's: not when a command block (`block`: a lens's or a program's
/// output, whose menu is the host's) holds it before a markdown text or a
/// tool card does.
fn holds(st: &State, ids: &[String]) -> bool {
	for id in ids {
		let Some(m) = st.nodes.get(id) else {
			continue;
		};
		if matches!(m.kind, Kind::Md | Kind::Tool) {
			return true;
		}
		if matches!(m.kind, Kind::Block) {
			return false;
		}
	}
	!ids.is_empty()
}

fn menu(cx: &Cx<'_>, doc: &Document, press: &mut Press) -> Option<Menu> {
	for id in &press.ids {
		let Some(node) = doc.get(id) else {
			continue;
		};
		if node.kind() == Kind::Md
			&& let Some(m) = cx.st.nodes.get(id)
			&& let Some(CodeAt { lang, code, run }) = code_at(cx.ui, press.el, m.el)
		{
			let rows = vec![
				row(Icon::Copy, &tr!("hold.copy_code"), None, Choice::Copy(code.clone())),
				row(
					Icon::Open,
					&tr!("hold.open_full_screen"),
					None,
					Choice::Page(Content::Code {
						title: String::new(),
						lang: lang.clone(),
						text: code.clone(),
						href: None,
						run,
					}),
				),
			];
			let Some(selected) = &mut press.selected else {
				let lift = Lift::one(code, Some("mono"));
				let head = (!lang.is_empty()).then_some(lang);
				return Some((id.clone(), lift, head, rows, None));
			};
			selected.extend(rows);
		}
		if node.kind() == Kind::Tool {
			return Some(tool(cx, doc, node));
		}
		if let Some(chat @ (Chat::Prompt | Chat::Reply)) = part::chat(node) {
			let mut menu = turn(cx, doc, node, chat == Chat::Prompt);
			if let Some(selected) = press.selected.take() {
				menu.3.splice(0..0, selected);
			}
			return Some(menu);
		}
		let rows = hold_rows(node);
		if !rows.is_empty() && press.selected.is_none() {
			let lift = Lift::one(view::copy_text(doc, node), None);
			return Some((id.clone(), lift, None, rows, None));
		}
	}
	None
}

/// The rows of `node`'s `actions.hold` entries: its choosable items, each
/// running its action on the node.
fn hold_rows(node: &Node) -> Vec<Row> {
	let entries = Props(node.props())
		.obj("actions")
		.map_or_default(|a| view::parse_menu(a.arr("hold")));
	entries
		.into_iter()
		.filter(view::MenuItem::choosable)
		.map(|item| Row {
			icon:   item
				.icon
				.as_deref()
				.and_then(crate::icons::named)
				.unwrap_or(Icon::ChevR),
			label:  item.label,
			value:  item.detail,
			choice: Choice::Act { id: node.id().to_owned(), act: item.act },
		})
		.collect()
}

/// A code block of a markdown text, as kit draws it.
struct CodeAt {
	/// Its language, or empty.
	lang: String,
	/// Its code.
	code: String,
	/// Its Run, when the chat can run it ([`kinds::run`]).
	run:  Option<NodeId>,
}

/// The code block (`div.code > div.code-head + pre`) that `el` is in,
/// inside markdown element `md`: a fence at the text's top level or in a
/// list item alike.
fn code_at(ui: &UiDocument, el: NodeId, md: NodeId) -> Option<CodeAt> {
	let card = ui
		.inclusive_ancestors(el)
		.take_while(|&n| n != md)
		.find(|&n| ui.has_class(n, "code"))?;
	let kids = ui.children(card);
	let head = kids
		.iter()
		.copied()
		.find(|&n| ui.has_class(n, "code-head"))?;
	let pre = kids
		.iter()
		.copied()
		.find(|&n| ui.node(n).tag() == Some(Tag::Pre))?;
	// The head's label, a word or an icon named by it, says `text` for a fence
	// without a language.
	let lang = ui
		.children(head)
		.first()
		.map(|&label| {
			ui.attr(label, "aria-label")
				.and_then(|v| v.text())
				.map_or_else(|| ui.text_content(label), |name| name.into_owned())
		})
		.filter(|l| l != "text")
		.unwrap_or_default();
	let run = ui
		.children(head)
		.iter()
		.copied()
		.find(|&b| ui.has_class(b, "code-run"));
	Some(CodeAt { lang, code: ui.text_content(pre), run })
}

/// Markdown read as plain text for the preview: emphasis and code marks and
/// heading hashes dropped.
fn plain(md: &str) -> String {
	md.lines()
		.map(|l| {
			l.trim_start_matches('#')
				.trim_start()
				.replace("**", "")
				.replace('`', "")
		})
		.collect::<Vec<_>>()
		.join("\n")
}

fn row(icon: Icon, label: &str, value: Option<String>, choice: Choice) -> Row {
	Row { icon, label: label.to_owned(), value, choice }
}

/// The preview blocks of markdown text `node`: copies of the blocks its
/// element `el` draws (the children of its `div.md` chunks, a list item
/// each), so they read as drawn and the held one is found ([`held_block`]);
/// while it draws nothing, its paragraphs with markdown's marks dropped.
fn md_blocks(ui: &UiDocument, el: Option<NodeId>, node: &Node, out: &mut Vec<Block>) {
	let chunks: Vec<NodeId> = el.map_or_default(|el| {
		ui.children(el)
			.iter()
			.copied()
			.filter(|&c| ui.has_class(c, "md"))
			.collect()
	});
	if chunks.iter().all(|&md| ui.children(md).is_empty()) {
		let paras = plain(node.text());
		out.extend(
			paras
				.split("\n\n")
				.map(str::trim)
				.filter(|p| !p.is_empty())
				.map(|p| Block { text: p.to_owned(), look: Look::Prose, src: None }),
		);
		return;
	}
	let mut push = |text: String, look, src| {
		if !text.trim().is_empty() {
			out.push(Block { text, look, src: Some(src) });
		}
	};
	for &b in chunks.iter().flat_map(|&md| ui.children(md)) {
		match ui.node(b).tag() {
			Some(list @ (Tag::Ul | Tag::Ol)) => {
				let items = ui
					.children(b)
					.iter()
					.copied()
					.filter(|&li| ui.node(li).tag() == Some(Tag::Li));
				for (i, li) in items.enumerate() {
					let mark = if list == Tag::Ol {
						format!("{}.", i + 1)
					} else {
						"•".to_owned()
					};
					push(format!("{mark} {}", ui.text_content(li).trim()), Look::Item, li);
				}
			},
			Some(Tag::Hr) => {},
			Some(Tag::H1 | Tag::H2 | Tag::H3 | Tag::H4) => {
				push(ui.text_content(b).trim().to_owned(), Look::Head, b);
			},
			Some(Tag::Table) => {
				let mut rows = Vec::new();
				table_rows(ui, b, &mut rows);
				push(rows.join("\n"), Look::Prose, b);
			},
			_ if ui.has_class(b, "code") => {
				let pre = ui
					.children(b)
					.iter()
					.copied()
					.find(|&n| ui.node(n).tag() == Some(Tag::Pre));
				push(ui.text_content(pre.unwrap_or(b)).trim_end().to_owned(), Look::Code, b);
			},
			_ => push(ui.text_content(b).trim().to_owned(), Look::Prose, b),
		}
	}
}

/// The rows of table `el` (`tr` anywhere under it), their cells two spaces
/// apart.
fn table_rows(ui: &UiDocument, el: NodeId, out: &mut Vec<String>) {
	for &n in ui.children(el) {
		if ui.node(n).tag() == Some(Tag::Tr) {
			let cells: Vec<String> = ui
				.children(n)
				.iter()
				.map(|&c| ui.text_content(c).trim().to_owned())
				.collect();
			out.push(cells.join("  "));
		} else {
			table_rows(ui, n, out);
		}
	}
}

/// The block of a markdown text that `el` is in, as [`md_blocks`] copies
/// it: the `div.md` child holding it, or the list item.
fn held_block(ui: &UiDocument, el: NodeId) -> Option<NodeId> {
	// The two elements under the one visited, innermost last.
	let mut below = [None, None];
	for n in ui.inclusive_ancestors(el) {
		if ui.has_class(n, "md") {
			let block = below[0]?;
			let list = matches!(ui.node(block).tag(), Some(Tag::Ul | Tag::Ol));
			return Some(if list {
				below[1].unwrap_or(block)
			} else {
				block
			});
		}
		below = [Some(n), below[0]];
	}
	None
}

/// A prompt's or reply's menu. Its preview is the turn's markdown, plain
/// text and code, its thoughts and the output of its tools and command
/// blocks left out.
fn turn(cx: &Cx<'_>, doc: &Document, node: &Node, user: bool) -> Menu {
	let (n, of) = turn_number(doc, node);
	// The turn's own list for a long press, else (an omp before it) its
	// hover toolbar's icons.
	let mut rows = hold_rows(node);
	let toolbar = rows.is_empty();
	// What its footer says: a prompt's time, a reply's usage.
	let mut foot = None;
	let mut texts = Vec::new();
	let says = |n: &Node| matches!(n.kind(), Kind::Md | Kind::Code) || select::says(node, n);
	walk(doc, node, &mut |n| {
		if view::is_thought(n) || matches!(n.kind(), Kind::Tool | Kind::Block) {
			return false;
		}
		let p = Props(n.props());
		let role = p.str("role").unwrap_or_default();
		if role == "omp.user.time" {
			foot = Some(view::copy_text(doc, n).trim().to_owned());
		}
		if role == "omp.turn.usage" {
			foot = Some(
				view::copy_text(doc, n)
					.trim_start_matches(['·', ' '])
					.to_owned(),
			);
		}
		if matches!(role, "omp.user.tool" | "omp.turn.copy")
			&& let Some(act) = p.obj("actions").and_then(|a| a.str("click"))
		{
			if !toolbar {
				return false;
			}
			let label = match act {
				"copy-message" => tr!("hold.copy_message"),
				"copy-answer" => tr!("hold.copy_reply"),
				"rewind" => tr!("hold.rewind"),
				_ => {
					std::borrow::Cow::Borrowed(p.str("aria").or_else(|| p.str("title")).unwrap_or(act))
				},
			};
			let icon = match act {
				"rewind" => Icon::Rewind,
				_ if act.starts_with("copy") => Icon::Copy,
				_ => Icon::ChevR,
			};
			rows.push(row(icon, &label, None, Choice::Act {
				id:  n.id().to_owned(),
				act: act.to_owned(),
			}));
			return false;
		}
		if says(n) {
			texts.push(n);
			return false;
		}
		// Into the toolbars too: their icons are the rows (above).
		true
	});
	if says(node) {
		texts.push(node);
	}
	// Without a copy action its text copies, as it does in place of the
	// program's copy of the message with no program left to run that;
	// without text either, nothing does. Other copy actions stay as they are.
	let act =
		|r: &Row, is: fn(&str) -> bool| matches!(&r.choice, Choice::Act { act, .. } if is(act));
	let copies = rows.iter().any(|r| act(r, |a| a.starts_with("copy")));
	let copy = rows
		.iter()
		.position(|r| act(r, |a| matches!(a, "copy-message" | "copy-answer")))
		.filter(|_| !(cx.surface.listens() || cx.surface.is_hibernated()));
	if copy.is_some() || !copies {
		let text = |n: &&Node| match n.kind() {
			Kind::Md => n.text().trim().to_owned(),
			// Its first line keeps its indent.
			Kind::Code => view::copy_text(doc, n).trim_end().to_owned(),
			_ => view::copy_text(doc, n).trim().to_owned(),
		};
		let mut parts: Vec<_> = texts.iter().map(text).collect();
		parts.retain(|part| !part.is_empty());
		let text = (!parts.is_empty()).then(|| Choice::Copy(parts.join("\n\n")));
		match (copy, text) {
			(Some(i), Some(text)) => rows[i].choice = text,
			(Some(i), None) => {
				rows.remove(i);
			},
			(None, Some(text)) => {
				let label = if user {
					tr!("hold.copy_message")
				} else {
					tr!("hold.copy_reply")
				};
				rows.insert(0, row(Icon::Copy, &label, None, text));
			},
			(None, None) => {},
		}
	}
	rows.push(row(Icon::AlignJustify, &tr!("hold.select_text"), None, Choice::Select));
	let head = tr!("hold.turn_of", turn = n, total = of);
	let mut blocks = Vec::new();
	for n in texts {
		if n.kind() == Kind::Md {
			let el = cx.st.nodes.get(n.id()).map(|m| m.el);
			md_blocks(cx.ui, el, n, &mut blocks);
		} else {
			let look = if n.kind() == Kind::Code {
				Look::Code
			} else {
				Look::Prose
			};
			blocks.push(Block { text: view::copy_text(doc, n), look, src: None });
		}
	}
	let lift = Lift { blocks, class: user.then_some("user") };
	(node.id().to_owned(), lift, Some(head), rows, foot)
}

/// Which prompt `node` is (or answers), and how many there are.
fn turn_number(doc: &Document, node: &Node) -> (usize, usize) {
	let Some(main) = doc.get("main") else {
		return (0, 0);
	};
	let (mut n, mut of) = (0, 0);
	let mut seen = false;
	for block in doc.children(main) {
		if part::chat(block) == Some(Chat::Prompt) {
			of += 1;
			if !seen {
				n = of;
			}
		}
		if block.id() == node.id() {
			seen = true;
		}
	}
	(n.max(1), of.max(1))
}

/// A tool card's menu.
fn tool(cx: &Cx<'_>, doc: &Document, node: &Node) -> Menu {
	let p = Props(node.props());
	let command = p.str("command").map(str::to_owned).or_else(|| {
		(p.str("targetKind") == Some("command"))
			.then(|| p.str("target").map(str::to_owned))
			.flatten()
	});
	let href = p.str("href").map(str::to_owned);
	let target = p.str("target").unwrap_or_default().to_owned();
	let mut output = None;
	let mut content = None;
	walk(doc, node, &mut |n| {
		let role = Props(n.props()).str("role").unwrap_or_default();
		match n.kind() {
			Kind::Diff if content.is_none() => {
				let dp = Props(n.props());
				let hunks = match dp.get("hunks").and_then(serde_json::Value::as_array) {
					Some(values) => kinds::diff::from_hunks(values),
					None => kinds::diff::parse(n.text()).hunks,
				};
				content = Some(Content::Diff { title: target.clone(), hunks, href: href.clone() });
			},
			Kind::Code if !role.ends_with(".command") && content.is_none() => {
				content = Some(Content::Code {
					title: target.clone(),
					lang:  Props(n.props()).str("lang").unwrap_or_default().to_owned(),
					text:  n.text().to_owned(),
					href:  href.clone(),
					run:   None,
				});
			},
			Kind::Ansi if output.is_none() => output = Some(n.text().to_owned()),
			_ => {},
		}
		true
	});
	let mut rows = Vec::new();
	if let Some(cmd) = &command {
		rows.push(row(Icon::Copy, &tr!("hold.copy_command"), None, Choice::Copy(cmd.clone())));
	}
	if let Some(out) = &output {
		rows.push(row(Icon::Copy, &tr!("hold.copy_output"), None, Choice::Copy(out.clone())));
		if content.is_none() {
			content = Some(Content::Output {
				title: command.clone().unwrap_or_else(|| target.clone()),
				text:  out.clone(),
			});
		}
	}
	if let Some(href) = &href {
		rows.push(row(Icon::File, &tr!("hold.open_file"), None, Choice::Open(href.clone())));
		if href.starts_with("file://") || href.starts_with('/') {
			rows.push(row(
				Icon::Folder,
				&tr!("hold.show_in_files"),
				None,
				Choice::Files(href.clone()),
			));
		}
	}
	if let Some(content) = content {
		rows.push(row(Icon::Open, &tr!("hold.open_full_screen"), None, Choice::Page(content)));
	}
	if p.flag("collapsible") {
		let label = if cx.collapsed(node) {
			"Expand"
		} else {
			"Collapse"
		};
		rows.push(row(Icon::Chev, label, None, Choice::Toggle(node.id().to_owned())));
	}
	let title = p.str("title").unwrap_or_default();
	let lift =
		Lift::one(format!("{title}  {}", command.as_deref().unwrap_or(&target)), Some("mono"));
	(node.id().to_owned(), lift, None, rows, None)
}

/// The haptic a phone pairs with action `act` on `node`: an error card's
/// Retry a medium impact, its Copy error and Switch model a light one; a tap
/// picking a turn on omp's rewind page (`rewind-pick`) a selection tick.
pub fn feel(node: &Node, act: &str) -> Option<Haptic> {
	if act == crate::rewind::PICK {
		return Some(Haptic::Selection);
	}
	(Props(node.props()).str("role") == Some("omp.error.action")).then_some(if act == "retry" {
		Haptic::Medium
	} else {
		Haptic::Light
	})
}

/// Visits `node`'s descendants depth first; `f` returning false skips a
/// node's own children.
pub fn walk<'d>(doc: &'d Document, node: &'d Node, f: &mut impl FnMut(&'d Node) -> bool) {
	for child in doc.children(node) {
		if f(child) {
			walk(doc, child, f);
		}
	}
}

/// Draws the menu over the held element `held`, lifting the preview in
/// place: its top where `held` shows, the copy of the block the finger was on
/// (`src`, [`held_block`]) where that block was, the rest of a long text a
/// scroll away.
fn open(
	cx: &mut Cx<'_>,
	held: NodeId,
	src: Option<NodeId>,
	lift: &Lift,
	head: Option<&str>,
	rows: Vec<Row>,
	foot: Option<&str>,
) {
	let layer = cx.st.regions[2];
	let ui = &mut *cx.ui;
	let at = ui.rect_now(held).raw();
	let pane = ui.rect_now(layer).raw();
	let root = el(ui, layer, Tag::Div, "sf-hold");
	ui.set_attr(root, "role", "dialog".to_owned());
	ui.set_attr(root, "aria-label", tr!("hold.actions"));
	el(ui, root, Tag::Div, "sf-hold-scrim");
	let card = el(ui, root, Tag::Div, "sf-hold-card");
	let (preview, menu) = card_content(ui, card, head, None);
	if let Some(class) = lift.class {
		ui.add_class(preview, class);
	}
	let mut copy = None;
	for b in &lift.blocks {
		let e = el(ui, preview, Tag::Div, "sf-hold-b");
		if let Some(class) = b.look.class() {
			ui.add_class(e, class);
		}
		ui.append_text(e, b.text.trim_end());
		if b.src.is_some() && b.src == src {
			copy = Some(e);
		}
	}
	let n = rows.len();
	let mut choices = Vec::with_capacity(n);
	for (i, r) in rows.into_iter().enumerate() {
		let b = el(ui, menu, Tag::Button, "sf-hold-row");
		ui.add_class(b, "tp-press");
		ui.set_attr(b, "role", "menuitem".to_owned());
		chips::append_icon(ui, b, r.icon);
		let l = el(ui, b, Tag::Span, "sf-hold-label");
		ui.append_text(l, &r.label);
		if let Some(v) = &r.value {
			let v_el = el(ui, b, Tag::Span, "sf-hold-value");
			ui.append_text(v_el, v);
		}
		choices.push(r.choice);
		let rc = cx.rc.clone();
		ui.on_event(b, EventKind::Click, move |ui, ev| {
			let Ok(mut st) = rc.try_borrow_mut() else {
				return;
			};
			ev.stop();
			choose(&mut st, ui, i);
		});
	}
	if let Some(foot) = foot.filter(|f| !f.is_empty()) {
		let f = el(ui, menu, Tag::Div, "sf-hold-foot");
		ui.append_text(f, foot);
	}
	// The card keeps to the pane's margins, the preview giving way to the head
	// and menu (it scrolls); measured once laid out, it moves to where the held
	// thing shows, kept on the pane.
	let zoom = cx.st.zoom.max(0.01);
	let margin = MARGIN * zoom;
	let place = move |top: f32| {
		InlineStyle::new()
			.with(Property::Top, Length::Px(top / zoom))
			.with(Property::MaxHeight, Length::Px((pane.h - 2.0 * margin) / zoom))
	};
	ui.set_style(card, place(margin));
	// The original row can leave the virtual window before layout. Keep
	// where it was pressed, and let replacing the preview cancel placement.
	let block = src
		.zip(copy)
		.map(|(src, copy)| (ui.rect_now(src).raw().y, copy));
	ui.after_layout(preview, move |ui| {
		let tall = ui.box_size(card).h;
		let lift_y = ui.offset_in(preview, card).y;
		let top = (at.y.max(pane.y) - pane.y - lift_y)
			.min(pane.h - margin - tall)
			.max(margin);
		ui.set_style(card, place(top));
		if let Some((source_y, copy)) = block {
			// Where the block was, moved up as far as it takes to show whole.
			let shown = ui.client_size(preview).h;
			let want = (source_y - (pane.y + top + lift_y))
				.min(shown - ui.box_size(copy).h)
				.max(0.0);
			let room = ui.scroll_size(preview).h - shown;
			let y = (ui.offset_in(copy, preview).y - want).clamp(0.0, room.max(0.0));
			ui.set_scroll(preview, 0.0, y);
		}
	});
	// A hold in the menu is no hold on what lies under it.
	let rc = cx.rc.clone();
	ui.on_event(root, EventKind::PointerDown, move |ui, ev| {
		if ev.button == PointerButton::Secondary {
			ev.prevent();
			ev.stop();
		} else if ev.button == PointerButton::Primary
			&& ui.has_class(card, "selecting")
			&& !ui.inclusive_ancestors(ev.target).any(|p| p == card)
			&& let Ok(mut st) = rc.try_borrow_mut()
		{
			// Text selection can consume the rest of the tap.
			ev.prevent();
			ev.stop();
			close(&mut st, ui);
		}
	});
	// A tap anywhere but the held preview or the menu closes it: the scrim,
	// and the card's empty room beside the right-aligned menu and the head.
	let rc = cx.rc.clone();
	ui.on_event(root, EventKind::Click, move |ui, ev| {
		if ui
			.inclusive_ancestors(ev.target)
			.any(|p| p == preview || p == menu || ui.has_class(p, "sf-hold-text"))
		{
			return;
		}
		let Ok(mut st) = rc.try_borrow_mut() else {
			return;
		};
		ev.stop();
		close(&mut st, ui);
	});
	// The card spans the pane's width, so the blurred space beside the menu
	// and in its gaps is the card's own: a tap there closes like the scrim.
	let rc = cx.rc.clone();
	ui.on_event(card, EventKind::Click, move |ui, ev| {
		if ev.target != card {
			return;
		}
		let Ok(mut st) = rc.try_borrow_mut() else {
			return;
		};
		ev.stop();
		close(&mut st, ui);
	});
	cx.st.chrome.hold =
		Some(Hold { root, choices, card, text: lift.text(), rc: std::rc::Rc::downgrade(cx.rc) });
	cx.st.out.push(Output::Haptic(Haptic::Medium));
}

fn el(ui: &mut UiDocument, parent: NodeId, tag: Tag, class: &str) -> NodeId {
	let e = ui.create(tag);
	ui.add_class(e, class);
	ui.append(parent, e);
	e
}

/// Row `i` chosen.
fn choose(st: &mut State, ui: &mut UiDocument, i: usize) {
	let Some(choice) = st
		.chrome
		.hold
		.as_ref()
		.and_then(|h| h.choices.get(i).cloned())
	else {
		return;
	};
	match choice {
		Choice::Act { id, act } => {
			view::commit_composition(st, ui);
			view::queue_act(st, &id, None, &act, stencil_ui::Modifiers::default());
			let feel = match act.as_str() {
				"edit-turn" => Haptic::Light,
				"retry-turn" => Haptic::Medium,
				"fork-turn" => Haptic::Success,
				_ if act.starts_with("copy") => Haptic::Light,
				_ => Haptic::Selection,
			};
			st.out.push(Output::Haptic(feel));
			// Edit & resend: the prompt comes back in the composer, typed into.
			if act == "edit-turn" {
				st.out.push(Output::Compose);
			}
		},
		Choice::Copy(text) => {
			st.out.push(Output::Copy { text, node: None });
			st.out.push(Output::Haptic(Haptic::Light));
		},
		Choice::Open(target) => st
			.out
			.push(Output::Open { target, mods: stencil_ui::Modifiers::default() }),
		Choice::Files(path) => st.out.push(Output::ShowInFiles(path)),
		Choice::Toggle(id) => {
			st.toggle(ui, &id);
			st.out.push(Output::Haptic(Haptic::Selection));
		},
		Choice::Page(content) => {
			let Some(rc) = st.chrome.hold.as_ref().map(|h| h.rc.clone()) else {
				return;
			};
			close(st, ui);
			page::open(&rc, st, ui, content);
			return;
		},
		Choice::Select => {
			select(st, ui);
			return;
		},
		Choice::Host(run) => {
			run(ui);
			st.out.push(Output::Haptic(Haptic::Selection));
		},
	}
	close(st, ui);
}

/// Keep the lifted card and its position while switching its contents.
fn card_content(
	ui: &mut UiDocument,
	card: NodeId,
	head: Option<&str>,
	text: Option<&str>,
) -> (NodeId, NodeId) {
	let (mut preview, mut menu) = (NodeId::default(), NodeId::default());
	ui!(patch ui, card =>
		<div class="sf-hold-card">
			if let Some(text) = text {
				<div class="sf-hold-text">{text}</div>
			} else {
				if let Some(head) = head { <div class="sf-hold-head">{head}</div> }
				<div ref={&mut preview} class="sf-hold-lift"/>
				<div ref={&mut menu} class="sf-hold-menu" role="menu"/>
			}
		</div>
	);
	(preview, menu)
}

/// Select text…: the menu gives way to the held text, selectable.
fn select(st: &mut State, ui: &mut UiDocument) {
	let Some(hold) = &st.chrome.hold else {
		return;
	};
	card_content(ui, hold.card, None, Some(hold.text.trim()));
	ui.add_class(hold.card, "selecting");
	st.dirty = true;
}

/// Closes the menu with its exit fade.
pub fn close(st: &mut State, ui: &mut UiDocument) -> bool {
	let Some(hold) = st.chrome.hold.take() else {
		return false;
	};
	ui.remove(hold.root);
	st.dirty = true;
	true
}
