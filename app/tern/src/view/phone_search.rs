//! The search, the command palette's shape on the phone.
//!
//! It is the magnifier on the drawer's header line. A tap turns the line
//! into a field with the keyboard up, and the drawer's list gives way to
//! the results in place: five scopes that fit (All, Tabs, Actions, Files,
//! Git) over the palette's own rows, ranked as the palette ranks them, so
//! desktop habits carry over. Commands that have a new name on the phone
//! show it, the desktop's dim under it (`was Split right`). Return runs the
//! top hit; a row runs on a tap; Cancel (or Esc) gives the list back.

use stencil_i18n::tr;
use stencil_icons::AnyIcon;
use stencil_ui::{Document, Event, Key, NodeId, Tag, ui};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	palette::{self, Found, Scope},
	touch::{self, Haptic},
};

/// Most rows the results list.
const ROWS: usize = 40;

/// The search's state (a field of the phone shell).
#[derive(Default)]
pub struct Search {
	/// The field shows in the pill's place.
	on:    bool,
	/// `.dw-q`, the field's row.
	bar:   NodeId,
	/// The field.
	input: NodeId,
	/// The scope chosen.
	scope: Pick,
	/// What the results show: query, scope, the session's version and how
	/// many files the walk found.
	shown: Option<(String, Pick, u64, usize)>,
	/// The rows listed, in order.
	rows:  Vec<Hit>,
}

/// An action can occur more than once in the palette. Its occurrence among
/// identical actions, not its rank in the results, distinguishes those rows.
type HitId = (u64, usize);

struct Hit {
	id:    HitId,
	found: Found,
}

#[derive(Clone, Copy)]
enum SearchAction {
	Input,
	Cancel,
	Scope(Pick),
	First,
	Run(HitId),
	ForgetRecent(HitId),
	ClearRecent,
}

/// A scope of the search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Pick {
	/// Everything the palette lists.
	#[default]
	All,
	/// Tabs and sessions.
	Tabs,
	/// Commands.
	Actions,
	/// Files under the focused pane's directory.
	Files,
	/// The focused checkout's git rows.
	Git,
}

impl Pick {
	/// Every scope, in order.
	const ALL: [Self; 5] = [Self::All, Self::Tabs, Self::Actions, Self::Files, Self::Git];

	/// Its chip's label.
	fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::All => tr!("phone.search.all"),
			Self::Tabs => tr!("phone.search.tabs"),
			Self::Actions => tr!("phone.search.actions"),
			Self::Files => tr!("phone.search.files"),
			Self::Git => tr!("phone.search.git"),
		}
	}

	/// The palette scope it searches.
	const fn scope(self) -> Scope {
		match self {
			Self::All | Self::Tabs | Self::Git => Scope::All,
			Self::Actions => Scope::Commands,
			Self::Files => Scope::Files,
		}
	}

	/// Whether it lists `found`.
	const fn keeps(self, found: &Found) -> bool {
		match self {
			Self::Tabs => found.is_place(),
			Self::Git => found.is_git(),
			Self::All | Self::Actions | Self::Files => true,
		}
	}
}

/// A command's name on the phone, where it has one, and the desktop's it
/// stands for.
fn renamed(
	command: Command,
) -> Option<(std::borrow::Cow<'static, str>, std::borrow::Cow<'static, str>)> {
	match command {
		Command::SplitRight | Command::SplitDown => {
			Some((tr!("phone.search.add_pane_to_this_tab"), tr!("phone.search.split")))
		},
		Command::Pip => {
			Some((tr!("phone.search.watch_in_corner"), tr!("phone.search.picture_in_picture")))
		},
		Command::ParkedPanes => {
			Some((tr!("phone.search.parked_for_later"), tr!("phone.search.parked_panes")))
		},
		Command::MissionControl | Command::Peek => {
			Some((tr!("phone.search.show_tabs_as_cards"), tr!("phone.search.overview")))
		},
		Command::Inbox => Some((tr!("phone.search.needs_you"), tr!("phone.search.inbox"))),
		_ => None,
	}
}

/// Turns the pill into the field, the drawer open, the keyboard up.
pub fn open(app: &mut Tern) {
	if !super::phone::on(app) {
		return;
	}
	super::phone::open(app);
	if app.phone_ui.bar.search.on {
		let input = app.phone_ui.bar.search.input;
		app.ui.focus(input);
		return;
	}
	palette::prepare(app);
	let d = super::phone::drawer_parts(app);
	let ui = &mut app.ui;
	let mut input = NodeId::default();
	let bar = ui!(retain ui, d.find =>
		<div class="dw-q" data-field="">
			<i:search/>
			<input ref={&mut input} type="search" class="dw-qi" placeholder={tr!("phone.search.search_tabs_files_actions")}
				spellcheck="false" aria-label={tr!("phone.search.search")} autocomplete="off"
				on:input={SearchAction::Input} on:keydown={|doc, ev| key(doc, ev)}/>
			<button class="dw-qx tp-press" type="button" on:click={SearchAction::Cancel}>{tr!("phone.search.cancel")}</button>
		</div>
	);
	for node in [bar, d.results] {
		ui.on_action::<SearchAction>(node, move |doc, &action| {
			super::defer(doc, move |app| {
				let s = &app.phone_ui.bar.search;
				if !s.on || s.input != input {
					return;
				}
				match action {
					SearchAction::Input => list(app),
					SearchAction::Cancel => end(app),
					SearchAction::Scope(pick) => scope(app, pick),
					SearchAction::First => {
						list(app);
						run(app, 0);
					},
					SearchAction::Run(id) => {
						if let Some(i) = s.rows.iter().position(|row| row.id == id) {
							run(app, i);
						}
					},
					SearchAction::ForgetRecent(id) => {
						if let Some(file) = s
							.rows
							.iter()
							.find(|row| row.id == id)
							.and_then(|row| row.found.recent_file(app))
						{
							app.files.forget_recent(&file);
							relist(app);
						}
					},
					SearchAction::ClearRecent => {
						palette::clear_recent(app);
						relist(app);
					},
				}
			});
			true
		});
	}
	ui.add_class(d.find, "searching");
	ui.set_attr(d.nav, "hidden", true);
	// A scope tap or a scroll starting on a result must not end composition.
	ui.set_attr(d.results, "data-preserve-focus", true);
	ui.remove_attr(d.results, "hidden");
	ui.focus(input);
	let s = &mut app.phone_ui.bar.search;
	s.on = true;
	s.bar = bar;
	s.input = input;
	s.scope = Pick::All;
	s.shown = None;
	list(app);
}

/// Gives the drawer its list back.
pub fn end(app: &mut Tern) {
	if !app.phone_ui.bar.search.on {
		return;
	}
	let d = super::phone::drawer_parts(app);
	let s = &mut app.phone_ui.bar.search;
	s.on = false;
	s.shown = None;
	s.rows.clear();
	let bar = s.bar;
	let ui = &mut app.ui;
	ui.remove(bar);
	ui.remove_class(d.find, "searching");
	ui.remove_attr(d.nav, "hidden");
	ui.set_attr(d.results, "hidden", true);
	results(ui, d.results, s);
}

/// Whether the field shows.
pub const fn is_open(app: &Tern) -> bool {
	app.phone_ui.bar.search.on
}

/// Lists again when the session changed or the walk found more files.
pub fn sync(app: &mut Tern) {
	if app.phone_ui.bar.search.on {
		list(app);
	}
}

/// Lists again when the history or the walk's resolved directory changed.
pub(super) fn relist(app: &mut Tern) {
	app.phone_ui.bar.search.shown = None;
	sync(app);
}

/// Lists what the query finds in the scope, unless it shows already.
fn list(app: &mut Tern) {
	let s = &app.phone_ui.bar.search;
	let query = app.ui.input_value(s.input);
	let pick = s.scope;
	let version = app.session.version;
	let files = palette::files_found(app);
	if let Some((text, scope, session, count)) = &s.shown
		&& text == query
		&& *scope == pick
		&& *session == version
		&& *count == files
	{
		return;
	}
	let query = query.to_owned();
	let found = palette::find(app, pick.scope(), &query);
	let mut occurrences = stencil_hash::HashMap::<u64, usize>::default();
	let mut rows = std::mem::take(&mut app.phone_ui.bar.search.rows);
	rows.clear();
	for mut row in found.into_iter().filter(|f| pick.keeps(f)).take(ROWS) {
		let key = row.key(app);
		if let Some((name, was)) = row.command().and_then(renamed) {
			// Split right/down and Peek/Overview each become one phone action.
			if rows.iter().any(|r| {
				r.found.label.as_str() == name.as_ref() && r.found.command().and_then(renamed).is_some()
			}) {
				continue;
			}
			row.sub = tr!("phone.search.previous_name", name = was);
			row.label = name.into_owned();
			row.marks.clear();
		}
		let occurrence = occurrences.entry(key).or_default();
		rows.push(Hit { id: (key, *occurrence), found: row });
		*occurrence += 1;
	}
	let parent = super::phone::drawer_parts(app).results;
	let files = palette::files_found(app);
	let s = &mut app.phone_ui.bar.search;
	s.rows = rows;
	s.shown = Some((query, pick, version, files));
	results(&mut app.ui, parent, s);
}

/// The parts share one flat scrollport; a group heading precedes its first hit.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
	Scopes,
	Heading(HitId),
	Row(HitId),
	Empty,
}

fn results(doc: &mut Document, parent: NodeId, search: &Search) {
	let rows = &search.rows;
	let items = rows.iter().enumerate().flat_map(|(i, hit)| {
		let previous = if i == 0 {
			""
		} else {
			rows[i - 1].found.group.as_str()
		};
		(hit.found.group != previous)
			.then_some((parent, Part::Heading(hit.id), i))
			.into_iter()
			.chain(std::iter::once((parent, Part::Row(hit.id), i)))
	});
	let parts = search
		.on
		.then_some((parent, Part::Scopes, 0))
		.into_iter()
		.chain(items)
		.chain((search.on && rows.is_empty()).then_some((parent, Part::Empty, 0)));
	let patch = |doc: &mut Document, node, part: &Part, &i: &usize| match *part {
		Part::Scopes => {
			ui!(patch doc, node =>
				<div class="dw-scopes" role="tablist" aria-label={tr!("phone.search.search_in")}>
					for p in Pick::ALL, key = p {
						<button class="dw-scope tp-press tp-btn" class:on={p == search.scope}
							role="tab" type="button" aria-selected={if p == search.scope { "true" } else { "false" }}
							on:click={SearchAction::Scope(p)}>{p.label()}</button>
					}
				</div>
			);
		},
		Part::Heading(_) => {
			let row = &rows[i].found;
			ui!(patch doc, node =>
				<div class="dw-rg">
					<h3>{row.group.as_str()}</h3>
					if row.recent {
						<button class="dw-recent-clear tp-press" type="button" on:click={SearchAction::ClearRecent}>
							{tr!("core.palette.clear_recent")}
						</button>
					}
				</div>
			);
		},
		Part::Row(id) => hit(doc, node, &rows[i].found, id, i == 0),
		Part::Empty => {
			let text = if search
				.shown
				.as_ref()
				.is_some_and(|(q, ..)| q.trim().is_empty())
			{
				tr!("phone.search.type_to_find_a_tab_a_file_an")
			} else {
				tr!("phone.search.nothing_matches")
			};
			ui!(patch doc, node => <p class="dw-rnone">{text}</p>);
		},
	};
	doc.reconcile_children(
		parent,
		parts,
		|doc, parent, part, index| {
			let node = doc.create(match part {
				Part::Scopes | Part::Heading(_) | Part::Row(_) => Tag::Div,
				Part::Empty => Tag::P,
			});
			doc.append(parent, node);
			patch(doc, node, part, index);
			node
		},
		patch,
	);
}

/// Patches a result without replacing the button under a finger.
fn hit(doc: &mut Document, node: NodeId, row: &Found, id: HitId, top: bool) {
	let description = (!row.sub.is_empty())
		.then(|| tr!("phone.search.result_description", label = &row.label, description = &row.sub));
	let mut label = NodeId::default();
	let mut detail = NodeId::default();
	ui!(patch doc, node =>
		<div class="dw-result" class:top={top}>
			<button class="dw-hit tp-press" type="button"
				aria-label={description.as_deref().unwrap_or(&row.label)} on:click={SearchAction::Run(id)}>
				<span class="dw-hi" aria-hidden="true"><AnyIcon props={row.icon}/></span>
				<span class="dw-tx">
					<span ref={&mut label} class="dw-tt"/>
					<span ref={&mut detail} class="dw-sub" hidden={row.sub.is_empty()}/>
				</span>
			</button>
			if row.recent {
				<button class="dw-recent-remove tp-press" type="button"
					aria-label={tr!("core.palette.remove_from_recent", name = row.label.as_str())}
					on:click={SearchAction::ForgetRecent(id)}><i:x/></button>
			}
		</div>
	);
	highlight(doc, label, &row.label, &row.marks);
	highlight(doc, detail, &row.sub, &row.detail_marks);
}

/// Reconciles highlighted character runs without replacing unchanged text
/// nodes.
fn highlight(doc: &mut Document, label: NodeId, text: &str, marks: &[usize]) {
	let mut chars = text.char_indices().enumerate().peekable();
	let runs = std::iter::from_fn(|| {
		let (index, (start, _)) = chars.next()?;
		let marked = marks.contains(&index);
		while chars
			.next_if(|(i, _)| marks.contains(i) == marked)
			.is_some()
		{}
		let end = chars.peek().map_or(text.len(), |(_, (byte, _))| *byte);
		Some((label, (start, marked), &text[start..end]))
	});
	doc.reconcile_children(
		label,
		runs,
		|doc, parent, &(_, marked), text| {
			let run = if marked {
				let mark = doc.create(Tag::Mark);
				doc.append_text(mark, text);
				mark
			} else {
				doc.create_text(text)
			};
			doc.append(parent, run);
			run
		},
		|doc, node, _, text| doc.set_text(node, text),
	);
}

/// Chooses scope `pick`, with a selection tick.
fn scope(app: &mut Tern, pick: Pick) {
	if app.phone_ui.bar.search.scope == pick {
		return;
	}
	app.phone_ui.bar.search.scope = pick;
	touch::haptic(app, Haptic::Selection);
	list(app);
	let input = app.phone_ui.bar.search.input;
	app.ui.focus(input);
}

/// Runs result `i`: the drawer closes and the row runs as the palette's
/// would (Watch in corner watches the focused pane).
fn run(app: &mut Tern, i: usize) {
	let search = &mut app.phone_ui.bar.search;
	if i >= search.rows.len() {
		return;
	}
	let found = search.rows.swap_remove(i).found;
	let query = app.ui.input_value(search.input).to_owned();
	end(app);
	super::phone::close(app);
	match found.command() {
		Some(Command::Pip) => {
			if let Some(pane) = app.session.focus_id() {
				super::phone_watch::watch(app, pane);
			}
		},
		Some(Command::MissionControl | Command::Peek) => super::phone::show_cards(app),
		Some(Command::SplitRight | Command::SplitDown) => super::phone_new::open_in_tab(app),
		Some(Command::ParkedPanes) => super::phone_switch::open_parked(app),
		_ => palette::run_found(app, &found, &query),
	}
}

/// The field's keys: Return runs the top hit, Esc gives the list back.
fn key(doc: &mut Document, ev: &mut Event) {
	let action = match ev.key {
		Some(Key::Enter) => SearchAction::First,
		Some(Key::Escape) => SearchAction::Cancel,
		_ => return,
	};
	ev.prevent();
	ev.stop();
	doc.emit(ev.current, action);
}
