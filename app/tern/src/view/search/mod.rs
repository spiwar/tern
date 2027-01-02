//! Project search: a bar that drops from the top of the window and streams
//! the project's lines holding the query in under it, grouped by file.
//!
//! Find pressed again while the find bar has the keyboard (⌘F ⌘F, in a
//! pane's scrollback or in a file) widens that search to the project,
//! carrying its query here; ⇧⌘F opens the bar directly and ⇧⌘H with its
//! Replace bar. It searches the project of the pane focused when it opened
//! (its repository's root, else its folder) on that pane's host, as the
//! query is typed, through the host's file hub; the matches listed stay
//! until the next keystroke's search has its own to show. ↑↓ move through
//! the rows, ⏎ opens the selected match (⌘⏎ beside) and puts the bar away,
//! as Esc and a press outside it do; the query and its matches stay for
//! the next time.
//!
//! Aa, ab and .* match case, whole words and regular expressions. The
//! replace glyph adds the Replace bar: every row then replaces its matches
//! and Replace All (or ⏎ in the replacement) every match listed, once
//! confirmed. The funnel adds the include and exclude globs and the switch
//! that searches hidden and git-ignored files too.
//!
//! Find in Folder… (a Files folder's menu) and Search in Current Folder
//! pin the bar to one folder, searched alone rather than its project: a
//! chip before the query names it, and its × widens the search to the
//! project again. The pin holds across Esc until it opens from another
//! pane's folder.

mod light;
mod results;

use std::{
	cell::RefCell,
	path::{Path, PathBuf},
	rc::Rc,
};

pub(super) use light::{Landed, Light};
use results::{At, Results, Row, snippet};
use stencil_files::search::{
	CaseMode, File as SearchFile, ReplaceFilter, SearchOptions, parse_globs,
};
use stencil_i18n::tr;
use stencil_ui::{
	Document, Event, ItemSelection, Key, NodeId, ScrollBlock,
	top_layer::{InputTrap, LayerTier},
	ui,
};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	file::{self, FileRef, Open, Where},
	keymap,
};
use crate::{
	files::wire::{ReplaceError, ReplaceTarget},
	session::hosts::{self, HostId},
};

/// The bar's look: the dim, the glass bars, the results card and its rows.
const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../../styles/search.css");

/// Row heights (px), as `search.css` draws them.
const FILE_ROW: f32 = 32.0;
const HIT_ROW: f32 = 26.0;
/// The list's tallest (px), as `search.css` caps it.
const LIST_MAX: f32 = 560.0;
/// How long (ms) a new search keeps the last one's matches listed before
/// it shows what it found so far ([`Search::next`]; the palette's Search
/// scope holds its rows as long).
pub(super) const HOLD_MS: f64 = 250.0;

/// What the bar asks: the query, the replacement and the options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Fields {
	/// The pattern, literal or a regular expression.
	pub query:        String,
	/// What replaces each match (`$1` names a regex group).
	pub replacement:  String,
	/// The Replace bar shows.
	pub replace_open: bool,
	/// The filters bar shows.
	pub filters_open: bool,
	/// The query is a regular expression (`.*`).
	pub regex:        bool,
	/// How case counts (`Aa`).
	pub case_mode:    CaseMode,
	/// Matches are whole words (`ab`).
	pub whole_word:   bool,
	/// Comma-separated globs a file must match (`*.rs, crates/**`).
	pub include:      String,
	/// Comma-separated globs no file may match (`target/**, *.lock`).
	pub exclude:      String,
	/// Hidden and git-ignored files are searched too.
	pub every_file:   bool,
}

impl Fields {
	/// The hub's options for these fields.
	fn options(&self) -> SearchOptions {
		SearchOptions {
			regex: self.regex,
			case_mode: self.case_mode,
			whole_word: self.whole_word,
			include_globs: parse_globs(&self.include),
			exclude_globs: parse_globs(&self.exclude),
			include_hidden: self.every_file,
			include_ignored: self.every_file,
			..SearchOptions::default()
		}
	}

	/// The filters change which files are searched.
	fn filtering(&self) -> bool {
		self.every_file || !self.include.trim().is_empty() || !self.exclude.trim().is_empty()
	}
}

/// A field of the bars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
	Query,
	Replace,
	Include,
	Exclude,
}

impl Field {
	/// Tab order.
	const ALL: [Self; 4] = [Self::Query, Self::Replace, Self::Include, Self::Exclude];
}

/// The mounted bars' inputs.
#[derive(Clone, Copy)]
struct Inputs {
	query:   NodeId,
	replace: NodeId,
	include: NodeId,
	exclude: NodeId,
}

impl Inputs {
	fn of(self, field: Field) -> NodeId {
		match field {
			Field::Query => self.query,
			Field::Replace => self.replace,
			Field::Include => self.include,
			Field::Exclude => self.exclude,
		}
	}

	fn field(self, node: NodeId) -> Option<Field> {
		Field::ALL.into_iter().find(|&f| self.of(f) == node)
	}
}

/// The mounted overlay.
#[derive(Clone, Copy)]
struct Nodes {
	/// `#tn-ps`: the dim over the window, the top-layer root.
	root:   NodeId,
	/// The column of bars and results; presses outside it put it away.
	column: NodeId,
	inputs: Inputs,
	/// Replace All's Cancel, focused while it asks.
	cancel: NodeId,
	/// The results list.
	list:   NodeId,
}

/// A folder the bar is pinned to: searched alone, not its project.
struct Pinned {
	/// Where the bar would look unpinned ([`target`]) as it pinned: the pin
	/// holds while the bar opens from there.
	from: Option<(HostId, PathBuf)>,
}

/// The window's project search: its overlay, what it asks, where it looks
/// and what it found.
#[derive(Default)]
pub struct Search {
	nodes:     Option<Nodes>,
	fields:    Rc<Fields>,
	/// The host and folder searched: the focused pane's as the bar opened,
	/// or the folder pinned.
	target:    Option<(HostId, PathBuf)>,
	/// `target` is a folder searched alone (Find in Folder…).
	pinned:    Option<Pinned>,
	/// The folder the bar names: the project's root where it can tell, or
	/// the folder pinned.
	place:     String,
	/// The search's stream, shared with the list's rows.
	results:   Rc<RefCell<Results>>,
	/// A search started while `results` shows an earlier one's outcome: it
	/// streams in here, keeping that outcome listed until it ends, fills
	/// the list or [`HOLD_MS`] pass, so typing never blanks the list.
	next:      Option<Results>,
	/// The replace request under way.
	replacing: Option<u64>,
	/// Tells as the listed hits' colors land.
	landed:    Landed,
	/// What held the keyboard as the bar opened.
	restore:   Option<NodeId>,
}

impl Search {
	/// The held search's ticket while it streams.
	fn held(&self) -> Option<u64> {
		self.next.as_ref().and_then(Results::pending)
	}

	/// The hub's options: the fields', over the pinned folder alone when
	/// one is.
	fn options(&self) -> SearchOptions {
		SearchOptions { folder_only: self.pinned.is_some(), ..self.fields.options() }
	}
}

/// What a row's press or button asks.
#[derive(Clone, Copy)]
enum How {
	/// Opens a match (beside the focused pane), or folds a file.
	Open { beside: bool },
	/// Replaces the row's matches.
	Replace,
	/// Drops the row from the list.
	Dismiss,
}

/// What the overlay's parts ask of the window.
#[derive(Clone)]
enum Act {
	/// A field's text changed.
	Edit(Field, String),
	Case,
	Word,
	Regex,
	EveryFile,
	ToggleReplace,
	ToggleFilters,
	/// Asks to replace every match listed.
	ReplaceAll,
	/// Confirms Replace All.
	Confirm,
	/// Answers Replace All's question with Cancel.
	Cancel,
	/// The folder chip's ×: searches the pinned folder's project.
	Unpin,
	/// A row's press or one of its buttons; rows name themselves by key.
	Row {
		key: u64,
		how: How,
	},
}

/// The host and folder a search from the focused pane looks in: a file's
/// folder, else the pane's. The palette's Search and Workspace Symbols
/// scopes look there too.
pub(super) fn target(app: &Tern) -> Option<(HostId, PathBuf)> {
	app.session.focused().map(|pane| {
		let dir = match pane.file() {
			Some(b) if !b.is_note() => b.file.dir(),
			_ => pane.dir.path.clone(),
		};
		(hosts::host_of(pane.id), dir)
	})
}

/// How the bar names folder `dir` on `host`: on this machine under `~`,
/// the project root holding it (its repository's, as the hub searches it)
/// unless the folder is `pinned`; another host's folder as it is.
fn place(host: HostId, dir: &std::path::Path, pinned: bool) -> String {
	#[cfg(native)]
	if host == hosts::LOCAL {
		return crate::session::display_path(&if pinned {
			dir.to_path_buf()
		} else {
			stencil_files::search::project_root(dir)
		});
	}
	#[cfg(not(native))]
	let _ = (host, pinned);
	dir.display().to_string()
}

/// Mounts the hidden overlay into `<body>`.
pub fn mount(app: &mut Tern) {
	let ui = &mut app.ui;
	stencil_kit::add_sheets(ui, &[SHEET]);
	let body = ui.body();
	let mut column = None;
	let root = ui!(retain ui, body => <div id="tn-ps"><div ref={&mut column}/></div>);
	let column = column.expect("the overlay's column");
	ui.set_attr(root, "hidden", true);
	ui.on_action::<Act>(root, |doc, act| {
		let act = act.clone();
		crate::view::defer(doc, move |app| run(app, act));
		true
	});
	app.search.landed = Landed::new(ui.work_wake());
	let (results, landed) = (Rc::clone(&app.search.results), app.search.landed.clone());
	ui.after_work_for(root, move |doc| {
		if landed.take() && results.borrow_mut().sync() {
			crate::view::defer(doc, relist);
		}
		false
	});
	render_into(app, root, column);
}

/// Opens the bar, or takes the keyboard back to it, its query selected so
/// typing replaces it; `query` replaces what it asks when given (the find
/// bar's).
pub fn open(app: &mut Tern, query: Option<String>) {
	show(app, query, None);
	focus(app, Field::Query, true);
}

/// Opens the bar pinned to folder `dir` on `host` (Find in Folder…): it
/// searches that folder alone.
pub fn open_folder(app: &mut Tern, host: HostId, dir: PathBuf) {
	show(app, None, Some((host, dir)));
	focus(app, Field::Query, true);
}

/// Search in Current Folder: the bar pinned to the focused pane's folder
/// (a file's own folder), else over the project as ever.
pub fn open_here(app: &mut Tern) {
	match target(app) {
		Some((host, dir)) => open_folder(app, host, dir),
		None => open(app, None),
	}
}

/// Opens the bar with its Replace bar (⇧⌘H): the replacement takes the
/// keyboard once there is a query to replace.
pub fn open_replace(app: &mut Tern) {
	show(app, None, None);
	if !app.search.fields.replace_open {
		Rc::make_mut(&mut app.search.fields).replace_open = true;
		render(app);
	}
	let field = if app.search.fields.query.is_empty() {
		Field::Query
	} else {
		Field::Replace
	};
	focus(app, field, true);
}

/// Find pressed again on a find bar holding the keyboard: its `query`
/// goes on to the project (an empty one keeps the bar's last).
pub fn widen(app: &mut Tern, query: &str) {
	open(app, (!query.is_empty()).then(|| query.to_owned()));
}

/// Shows the overlay over the focused pane's project, or pinned to
/// `folder`, or still pinned while it opens from where it pinned; starts
/// the search it asks for when its folder, its query or a search cut short
/// calls for one.
fn show(app: &mut Tern, query: Option<String>, folder: Option<(HostId, PathBuf)>) {
	super::menus::close(app);
	super::palette::close(app);
	let Some(nodes) = app.search.nodes else {
		return;
	};
	if !is_open(app) {
		let root = nodes.root;
		app.search.restore = app.ui.focused();
		app.ui.cancel_exit(root);
		app.ui.remove_attr(root, "hidden");
		app.ui
			.show_top_layer(root, LayerTier::Modal, InputTrap::OverStage);
		app.ui.set_layer_light_boundary(root, nodes.column, None);
		app.ui
			.on_layer_dismiss(root, |doc| crate::view::defer(doc, close));
	}
	let here = target(app);
	let was_pinned = app.search.pinned.is_some();
	let (target, pinned) = match folder {
		Some(folder) => (Some(folder), Some(Pinned { from: here })),
		None => match app.search.pinned.take() {
			Some(pin) if pin.from == here => (app.search.target.clone(), Some(pin)),
			_ => (here.or_else(|| app.search.target.clone()), None),
		},
	};
	let moved = target.is_some() && (target != app.search.target || pinned.is_some() != was_pinned);
	if moved {
		if let Some((host, dir)) = &target {
			app.search.place = place(*host, dir, pinned.is_some());
		}
		app.search.target = target;
	}
	app.search.pinned = pinned;
	let asked = query.is_some_and(|query| {
		let changed = query != app.search.fields.query;
		if changed {
			Rc::make_mut(&mut app.search.fields).query = query;
		}
		changed
	});
	let cut_short = app.search.next.is_some() || {
		let results = app.search.results.borrow();
		!results.done && results.ticket.is_none() && !app.search.fields.query.is_empty()
	};
	if moved || asked || cut_short {
		search(app);
	} else {
		render(app);
	}
}

/// Puts the overlay away, ending a search still under way (the next open
/// runs it again); the keyboard goes back where it was.
pub fn close(app: &mut Tern) {
	if !is_open(app) {
		return;
	}
	let Some(Nodes { root, .. }) = app.search.nodes else {
		return;
	};
	app.search.results.borrow_mut().confirming = false;
	end(app);
	let inside = has_focus(app);
	app.ui.retire_top_layer(root);
	stencil_kit::motion::leave(&mut app.ui, root, move |doc| {
		doc.hide_top_layer(root);
		doc.set_attr(root, "hidden", true);
	});
	let restore = app.search.restore.take();
	if inside {
		app.ui.blur();
		super::stage::return_focus(app, restore);
	}
}

/// Whether the overlay shows (and is not leaving).
pub fn is_open(app: &Tern) -> bool {
	app.search
		.nodes
		.is_some_and(|n| app.ui.attr(n.root, "hidden").is_none() && !app.ui.is_exiting(n.root))
}

/// Whether the overlay holds the keyboard.
pub fn has_focus(app: &Tern) -> bool {
	is_open(app)
		&& app.search.nodes.is_some_and(|n| {
			app.ui
				.focused()
				.is_some_and(|f| app.ui.inclusive_ancestors(f).any(|a| a == n.root))
		})
}

/// No search streams: the last one ended or none runs (scenario waits).
pub fn settled(app: &Tern) -> bool {
	app.search.results.borrow().pending().is_none() && app.search.held().is_none()
}

/// The open overlay's query, folder and matches (automation state).
pub fn state(app: &Tern) -> Option<serde_json::Value> {
	is_open(app).then(|| {
		let results = app.search.results.borrow();
		let files: Vec<_> = results
			.files
			.iter()
			.map(|f| serde_json::json!({ "path": f.path, "lines": f.lines.len() }))
			.collect();
		serde_json::json!({
			"query": app.search.fields.query,
			"replacement": app.search.fields.replacement,
			"place": app.search.place,
			"folder": app.search.pinned.is_some(),
			"matches": results.matches,
			"files": files,
			"done": results.done,
			"selected": results.selected,
		})
	})
}

/// Focuses `field`, selecting its text when `select`.
fn focus(app: &mut Tern, field: Field, select: bool) {
	let Some(nodes) = app.search.nodes else {
		return;
	};
	let input = nodes.inputs.of(field);
	app.ui.focus(input);
	if select {
		app.ui.select_input(input);
	}
}

/// Runs what the overlay's parts asked for.
fn run(app: &mut Tern, act: Act) {
	match act {
		Act::Edit(field, text) => {
			let fields = Rc::make_mut(&mut app.search.fields);
			let slot = match field {
				Field::Query => &mut fields.query,
				Field::Replace => &mut fields.replacement,
				Field::Include => &mut fields.include,
				Field::Exclude => &mut fields.exclude,
			};
			if *slot == text {
				return;
			}
			*slot = text;
			if field == Field::Replace {
				render(app);
			} else {
				search(app);
			}
		},
		Act::Case => {
			option(app, |f| {
				f.case_mode = match f.case_mode {
					CaseMode::Sensitive => CaseMode::Smart,
					CaseMode::Smart | CaseMode::Insensitive => CaseMode::Sensitive,
				};
			});
		},
		Act::Word => option(app, |f| f.whole_word = !f.whole_word),
		Act::Regex => option(app, |f| f.regex = !f.regex),
		Act::EveryFile => option(app, |f| f.every_file = !f.every_file),
		Act::ToggleReplace => {
			let fields = Rc::make_mut(&mut app.search.fields);
			fields.replace_open = !fields.replace_open;
			let open = fields.replace_open;
			app.search.results.borrow_mut().confirming = false;
			render(app);
			focus(app, if open { Field::Replace } else { Field::Query }, false);
		},
		Act::ToggleFilters => {
			let fields = Rc::make_mut(&mut app.search.fields);
			fields.filters_open = !fields.filters_open;
			let open = fields.filters_open;
			render(app);
			focus(app, if open { Field::Include } else { Field::Query }, false);
		},
		Act::ReplaceAll => ask_replace_all(app),
		Act::Confirm => replace_all(app),
		Act::Cancel => {
			app.search.results.borrow_mut().confirming = false;
			render(app);
			focus(app, Field::Replace, false);
		},
		Act::Unpin => {
			app.search.pinned = None;
			if let Some((host, dir)) = &app.search.target {
				app.search.place = place(*host, dir, false);
			}
			app.search.results.borrow_mut().confirming = false;
			search(app);
			focus(app, Field::Query, false);
		},
		Act::Row { key, how } => row(app, key, how),
	}
}

/// Changes an option with `f` and searches again, the keyboard staying in
/// the query.
fn option(app: &mut Tern, f: impl FnOnce(&mut Fields)) {
	f(Rc::make_mut(&mut app.search.fields));
	search(app);
	focus(app, Field::Query, false);
}

/// Starts the search the fields ask for, ending the one before; an empty
/// query only ends it. The last search's matches (or its "no matches")
/// stay listed while the new one is held ([`Search::next`]).
fn search(app: &mut Tern) {
	end(app);
	let fields = Rc::clone(&app.search.fields);
	let ticket = match app.search.target.clone() {
		Some((host, dir)) if !fields.query.is_empty() => {
			let options = app.search.options();
			Some(file::search_with_options(app, host, &dir, &fields.query, options))
		},
		_ => None,
	};
	let next = Results { ticket, ..Results::default() };
	let shows = {
		let results = app.search.results.borrow();
		results.done || !results.files.is_empty()
	};
	match (ticket, app.search.nodes) {
		(Some(ticket), Some(nodes)) if shows => {
			app.search.next = Some(next);
			app.ui.debounce(nodes.root, HOLD_MS, move |doc| {
				crate::view::defer(doc, move |app| {
					if app.search.held() == Some(ticket) {
						promote(app);
						render(app);
					}
				});
			});
		},
		_ => {
			app.search.next = None;
			*app.search.results.borrow_mut() = next;
		},
	}
	render(app);
}

/// Ends the searches under way, the listed one's and the held one's; what
/// they found stays.
fn end(app: &mut Tern) {
	let listed = app.search.results.borrow_mut().cut();
	let held = app.search.next.as_mut().and_then(Results::cut);
	for ticket in [listed, held].into_iter().flatten() {
		file::end_search(app, ticket);
	}
}

/// Lists the held search in place of the outcome it kept listed, from the
/// top.
fn promote(app: &mut Tern) {
	let Some(next) = app.search.next.take() else {
		return;
	};
	*app.search.results.borrow_mut() = next;
	if let Some(nodes) = app.search.nodes {
		let list = nodes.list;
		app.ui
			.after_layout(list, move |doc| doc.reveal_item(list, 0, ScrollBlock::Start));
	}
}

/// Row `at`'s height (px).
const fn row_height(at: At) -> f32 {
	match at {
		At::File(_) => FILE_ROW,
		At::Hit { .. } => HIT_ROW,
	}
}

/// Whether `results`' rows fill the list, so listing them shows no growth.
fn fills(results: &Results) -> bool {
	results.index.iter().map(|&at| row_height(at)).sum::<f32>() >= LIST_MAX
}

/// Takes a streamed batch of search `ticket`'s files when the bar's search
/// is that one (the palette's Search scope takes the others); a held
/// search shows once it ends or fills the list.
pub(super) fn found(
	app: &mut Tern,
	ticket: u64,
	root: &str,
	files: &mut Vec<SearchFile>,
	done: bool,
	capped: bool,
) -> bool {
	if let Some(next) = app
		.search
		.next
		.as_mut()
		.filter(|next| next.pending() == Some(ticket))
	{
		next.stream(root, files, done, capped);
		if !next.done && !fills(next) {
			return true;
		}
		promote(app);
	} else {
		let mut results = app.search.results.borrow_mut();
		if results.pending() != Some(ticket) {
			return false;
		}
		results.stream(root, files, done, capped);
	}
	render(app);
	true
}

/// Takes the outcome of replace request `ticket` when it is the bar's: a
/// toast tells what changed, and the search runs again over the files as
/// they are now.
pub(super) fn replaced(
	app: &mut Tern,
	ticket: u64,
	files_changed: u32,
	replacements: u32,
	open_buffers_updated: u32,
	errors: &[ReplaceError],
) -> bool {
	if app.search.replacing != Some(ticket) {
		return false;
	}
	app.search.replacing = None;
	let detail = if errors.is_empty() && open_buffers_updated > 0 {
		let undo = keymap::shown_label(&keymap::Action::Code(stencil_code::keys::Chord::Undo));
		if undo.is_empty() {
			tr!("core.search.open_updated_unbound", count = open_buffers_updated)
		} else {
			tr!("core.search.open_updated", count = open_buffers_updated, shortcut = undo)
		}
	} else {
		String::new()
	};
	match errors.first() {
		None => stencil_kit::toast(
			&mut app.ui,
			&tr!("core.search.replaced", count = replacements, files = files_changed),
			&detail,
		),
		Some(first) => stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Warning,
			&tr!("core.search.replace_failed", count = replacements, failed = errors.len()),
			&first.message,
		),
	}
	search(app);
	true
}

/// Takes the failure of request `ticket` when it is the bar's search (held
/// or not) or replace: the status line shows why.
pub(super) fn failed(app: &mut Tern, ticket: u64, error: &crate::files::wire::Error) -> bool {
	if app.search.held() == Some(ticket) {
		promote(app);
	}
	let replace = app.search.replacing == Some(ticket);
	{
		let mut results = app.search.results.borrow_mut();
		let search = results.pending() == Some(ticket);
		if !search && !replace {
			return false;
		}
		if search {
			results.done = true;
		}
		results.error = Some(error.to_string());
	}
	if replace {
		app.search.replacing = None;
	}
	render(app);
	true
}

/// A row's press or one of its buttons.
fn row(app: &mut Tern, key: u64, how: How) {
	let at = {
		let mut results = app.search.results.borrow_mut();
		let Some(i) = results.find(key) else {
			return;
		};
		if matches!(how, How::Open { .. }) {
			results.selected = Some(i);
		}
		results.index[i]
	};
	match (how, at) {
		(How::Open { .. }, At::File(file)) => {
			app.search.results.borrow_mut().edit(file, |results| {
				let group = &mut results.files[file];
				group.collapsed = !group.collapsed;
			});
			render(app);
		},
		(How::Open { beside }, At::Hit { file, line }) => open_hit(app, file, line, beside),
		(How::Replace, At::File(file)) => replace(app, file, None),
		(How::Replace, At::Hit { file, line }) => replace(app, file, Some(line)),
		(How::Dismiss, At::File(file)) => {
			app.search.results.borrow_mut().edit(file, |results| {
				let removed = results.files.remove(file);
				results.matches -= removed.matches;
			});
			render(app);
		},
		(How::Dismiss, At::Hit { file, line }) => {
			app.search.results.borrow_mut().edit(file, |results| {
				let group = &mut results.files[file];
				let removed = group.lines.remove(line).ranges.len().max(1);
				group.matches -= removed;
				results.matches -= removed;
				if group.lines.is_empty() {
					results.files.remove(file);
				}
			});
			render(app);
		},
	}
}

/// The folder the hub searched, with the host it is on.
fn searched(app: &Tern) -> Option<(HostId, PathBuf)> {
	let (host, dir) = app.search.target.as_ref()?;
	let root = app.search.results.borrow().root.clone();
	Some((*host, root.unwrap_or_else(|| dir.clone())))
}

/// Opens hit `line` of file `file` at its first match (`beside` the
/// focused pane), putting the bar away first.
fn open_hit(app: &mut Tern, file: usize, line: usize, beside: bool) {
	let Some((host, root)) = searched(app) else {
		return;
	};
	let at = {
		let results = app.search.results.borrow();
		results.files.get(file).and_then(|group| {
			let hit = group.lines.get(line)?;
			Some((stencil_files::proto::join(&root, group.path.as_bytes()), hit.number, hit.column))
		})
	};
	let Some((path, line, col)) = at else {
		return;
	};
	close(app);
	let how = if beside {
		Where::Beside
	} else {
		Where::Default
	};
	let open = Open { file: FileRef { host, path }, line: Some(line.into()), col: Some(col), how };
	file::open_from(app, open, crate::plugins::Origin::Palette);
}

/// Replaces the matches of file `file`, or of its hit `line` alone; nothing
/// while the rows are an earlier query's.
fn replace(app: &mut Tern, file: usize, line: Option<usize>) {
	if app.search.next.is_some() {
		return;
	}
	let target = {
		let results = app.search.results.borrow();
		results.files.get(file).map(|group| ReplaceTarget {
			path:   group.path.clone(),
			filter: ReplaceFilter::Lines(match line {
				Some(line) => group
					.lines
					.get(line)
					.map(|l| l.number)
					.into_iter()
					.collect(),
				None => group.lines.iter().map(|l| l.number).collect(),
			}),
		})
	};
	if let Some(target) = target {
		send_replace(app, vec![target]);
	}
}

/// Asks before Replace All, Cancel taking the keyboard so a reflex ⏎
/// never replaces; nothing while the matches still stream in or are an
/// earlier query's.
fn ask_replace_all(app: &mut Tern) {
	{
		let mut results = app.search.results.borrow_mut();
		if results.files.is_empty() || results.pending().is_some() || app.search.next.is_some() {
			return;
		}
		results.confirming = true;
	}
	render(app);
	if let Some(nodes) = app.search.nodes {
		app.ui.focus(nodes.cancel);
	}
}

/// Replaces every match listed (the lines not dismissed), or every match in
/// the project when a bound cut the list short.
fn replace_all(app: &mut Tern) {
	let targets = {
		let mut results = app.search.results.borrow_mut();
		results.confirming = false;
		if results.capped {
			Vec::new()
		} else {
			results
				.files
				.iter()
				.map(|f| ReplaceTarget {
					path:   f.path.clone(),
					filter: ReplaceFilter::Lines(f.lines.iter().map(|l| l.number).collect()),
				})
				.collect()
		}
	};
	render(app);
	send_replace(app, targets);
	focus(app, Field::Replace, false);
}

/// Sends a replace of the query's matches in `targets` (every file when
/// empty) to the searched folder's hub.
fn send_replace(app: &mut Tern, targets: Vec<ReplaceTarget>) {
	let fields = Rc::clone(&app.search.fields);
	if fields.query.is_empty() {
		return;
	}
	let Some((host, root)) = searched(app) else {
		return;
	};
	let ticket = file::replace(
		app,
		host,
		&root,
		&fields.query,
		&fields.replacement,
		app.search.options(),
		targets,
	);
	app.search.replacing = Some(ticket);
}

/// Moves the selection a row, bringing it into view.
fn step(app: &mut Tern, down: bool) {
	let selected = {
		let mut results = app.search.results.borrow_mut();
		results.step(down);
		results.selected
	};
	render(app);
	if let (Some(index), Some(nodes)) = (selected, app.search.nodes) {
		let list = nodes.list;
		app.ui
			.after_layout(list, move |doc| doc.reveal_item(list, index, ScrollBlock::Nearest));
	}
}

/// ⏎ in a field: opens the selected match (`beside` the focused pane) or
/// folds the selected file; in the replacement, asks to replace them all.
fn submit(app: &mut Tern, field: Field, beside: bool) {
	if field == Field::Replace {
		ask_replace_all(app);
		return;
	}
	let key = {
		let results = app.search.results.borrow();
		results.selected.map(|i| results.key(i))
	};
	if let Some(key) = key {
		row(app, key, How::Open { beside });
	}
}

/// Tab and ⇧Tab move between the bars' fields that show, wrapping.
fn cycle(app: &mut Tern, from: NodeId, back: bool) {
	let Some(nodes) = app.search.nodes else {
		return;
	};
	let fields = &app.search.fields;
	let shown: Vec<Field> = Field::ALL
		.into_iter()
		.filter(|f| match f {
			Field::Query => true,
			Field::Replace => fields.replace_open,
			Field::Include | Field::Exclude => fields.filters_open,
		})
		.collect();
	let at = nodes
		.inputs
		.field(from)
		.and_then(|f| shown.iter().position(|&s| s == f))
		.unwrap_or(0);
	let next = if back {
		(at + shown.len() - 1) % shown.len()
	} else {
		(at + 1) % shown.len()
	};
	focus(app, shown[next], true);
}

/// Keys in the overlay: Tab between fields, ↑↓ through the rows, ⏎ in a
/// field, Esc (one layer: Replace All's question, then the overlay).
fn keydown(doc: &mut Document, ev: &mut Event) {
	let Some(key) = ev.key else {
		return;
	};
	let target = ev.target;
	let mods = ev.mods;
	let input = doc.closest(target, "input").is_some();
	match key {
		Key::Tab if !mods.primary && !mods.secondary && !mods.alt => {
			let back = mods.shift;
			crate::view::defer(doc, move |app| cycle(app, target, back));
		},
		Key::Down | Key::Up if !mods.primary && !mods.alt => {
			let down = key == Key::Down;
			crate::view::defer(doc, move |app| step(app, down));
		},
		Key::Enter if input => {
			let beside = mods.primary || mods.alt;
			crate::view::defer(doc, move |app| {
				if let Some(field) = app.search.nodes.and_then(|n| n.inputs.field(target)) {
					submit(app, field, beside);
				}
			});
		},
		Key::Escape => {
			crate::view::defer(doc, |app| {
				if app.search.results.borrow().confirming {
					run(app, Act::Cancel);
				} else {
					close(app);
				}
			});
		},
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

/// A field's edit, as the text it now holds.
fn edited(doc: &mut Document, ev: &Event, field: Field) {
	let text = doc.input_value(ev.target).to_owned();
	doc.emit(ev.current, Act::Edit(field, text));
}

/// A press on row `key`: ⌘ or ⌥ opens a match beside.
fn clicked(doc: &mut Document, ev: &mut Event, key: u64) {
	let beside = ev.mods.primary || ev.mods.alt;
	doc.emit(ev.current, Act::Row { key, how: How::Open { beside } });
}

/// A row's button: acts on its row without the row's own press.
fn row_button(doc: &mut Document, ev: &mut Event, key: u64, how: How) {
	ev.stop();
	doc.emit(ev.current, Act::Row { key, how });
}

/// Redraws the overlay from the fields and the results.
fn render(app: &mut Tern) {
	if let Some(nodes) = app.search.nodes {
		render_into(app, nodes.root, nodes.column);
	}
}

/// Draws the overlay's column (`column`, in the dim `root`).
fn render_into(app: &mut Tern, root: NodeId, column: NodeId) {
	let Tern { ui, search, .. } = app;
	let fields = &*search.fields;
	let results = search.results.borrow();
	let case_title = match fields.case_mode {
		CaseMode::Sensitive => tr!("core.search.case_on"),
		CaseMode::Smart | CaseMode::Insensitive => {
			tr!("core.search.case_off")
		},
	};
	let placeholder = if search.place.is_empty() {
		tr!("core.palette.search_in_project").into_owned()
	} else {
		tr!("core.search.search_in", place = search.place.as_str())
	};
	let asked = !fields.query.is_empty();
	let listed = !results.files.is_empty();
	let pending = results.pending().is_some();
	// A held search pulses the dot before the tally it keeps listed.
	let live = pending || (search.held().is_some() && results.error.is_none());
	let status = results.status();
	let question = results.question();
	let empty = if search.place.is_empty() {
		tr!("core.search.empty_project").into_owned()
	} else {
		tr!("core.search.empty_folder", place = search.place.as_str())
	};
	let replace_title = match Command::ReplaceInProject.shortcut() {
		keys if keys.is_empty() => tr!("core.search.replace").into_owned(),
		keys => tr!("core.search.replace_shortcut", keys = keys),
	};
	let hint = tr!("core.search.open_beside", keys = keymap::chord_label("cmd+enter"));
	// The pinned folder's chip: its name, the whole path in its tooltip.
	let pinned = search.pinned.is_some();
	let folder = search
		.target
		.as_ref()
		.filter(|_| pinned)
		.and_then(|(_, dir)| dir.file_name())
		.map_or_else(|| search.place.clone(), |name| name.to_string_lossy().into_owned());
	let unpin = stencil_i18n::tr!("core.search.unpin_folder");
	let (mut list, mut cancel) = (None, None);
	let (mut query, mut replace, mut include, mut exclude) = (None, None, None, None);
	ui!(patch ui, column =>
		<div class="ps-col" role="dialog" aria-label={tr!("core.palette.search_in_project")}
			on:keydown={|doc, ev| keydown(doc, ev)}>
			<div class="ps-bar" role="search">
				<i:search/>
				if pinned {
					<span class="ps-scope" title={search.place.as_str()}>
						<i:folder/>
						<span class="ps-scope-name">{folder.as_str()}</span>
						<button class="ps-scope-x" title={&*unpin} aria-label={&*unpin}
							on:click={Act::Unpin}><i:x/></button>
					</span>
				}
				<input class="ps-in" ref={&mut query} type="text" spellcheck="false"
					placeholder={placeholder.as_str()} aria-label={tr!("core.palette.search_in_project")}
					on:input={|doc, ev| edited(doc, ev, Field::Query)}/>
				<span class="ps-opts" role="group" aria-label={tr!("core.search.options")}>
					<button class="ps-opt" class:on={fields.case_mode == CaseMode::Sensitive}
						title={case_title.as_ref()} aria-label={tr!("core.search.match_case")} on:click={Act::Case}>"Aa"</button>
					<button class="ps-opt word" class:on={fields.whole_word}
						title={tr!("core.search.whole_word")} aria-label={tr!("core.search.whole_word")} on:click={Act::Word}>"ab"</button>
					<button class="ps-opt" class:on={fields.regex}
						title={tr!("core.search.regex")} aria-label={tr!("core.search.regex")}
						on:click={Act::Regex}>".*"</button>
					<span class="ps-sep" aria-hidden="true"/>
					<button class="ps-opt" class:on={fields.replace_open}
						title={replace_title.as_str()} aria-label={tr!("core.search.replace")}
						on:click={Act::ToggleReplace}><i:replace/></button>
					<button class="ps-opt" class:on={fields.filtering()} class:open={fields.filters_open}
						title={tr!("core.search.filters")} aria-label={tr!("core.search.filters")}
						on:click={Act::ToggleFilters}><i:funnel/></button>
				</span>
			</div>
			<div class="ps-bar ps-sub" class:off={!fields.replace_open}>
				<i:replace/>
				<input class="ps-in" ref={&mut replace} type="text" spellcheck="false"
					placeholder={tr!("core.search.replace_hint")} aria-label={tr!("core.search.replace_with")}
					on:input={|doc, ev| edited(doc, ev, Field::Replace)}/>
				<span class="ps-ask" class:off={!results.confirming}>{question.as_str()}</span>
				<button class="ps-btn" ref={&mut cancel} class:off={!results.confirming}
					on:click={Act::Cancel}>{tr!("core.search.cancel")}</button>
				<button class="ps-btn bad" class:off={!results.confirming}
					on:click={Act::Confirm}>{tr!("core.search.replace")}</button>
				<button class="ps-btn" class:off={results.confirming}
					on:click={Act::ReplaceAll}>{tr!("core.search.replace_all")}</button>
			</div>
			<div class="ps-bar ps-sub" class:off={!fields.filters_open}>
				<i:funnel/>
				<input class="ps-in" ref={&mut include} type="text" spellcheck="false"
					placeholder={tr!("core.search.include_hint")} aria-label={tr!("core.search.include")}
					on:input={|doc, ev| edited(doc, ev, Field::Include)}/>
				<span class="ps-sep" aria-hidden="true"/>
				<input class="ps-in" ref={&mut exclude} type="text" spellcheck="false"
					placeholder={tr!("core.search.exclude_hint")} aria-label={tr!("core.search.exclude")}
					on:input={|doc, ev| edited(doc, ev, Field::Exclude)}/>
				<button class="ps-opt" class:on={fields.every_file}
					title={tr!("core.search.hidden")} aria-label={tr!("core.search.hidden")}
					on:click={Act::EveryFile}><i:eye/></button>
			</div>
			<div class="ps-card" class:off={!asked}>
				<div class="ps-list" class:off={!listed}>
					<div ref={&mut list} role="tree" aria-label={tr!("core.search.matches")}/>
				</div>
				<div class="ps-empty" class:off={listed || pending || results.error.is_some()}>
					{empty.as_str()}
				</div>
				<div class="ps-foot" class:off={!listed && !pending && results.error.is_none()}
					class:flush={!listed}>
					<span class="ps-status" class:live={live} class:err={results.error.is_some()}>
						{status.as_str()}
					</span>
					<span class="ps-hint" class:off={!listed}>{hint.as_str()}</span>
				</div>
			</div>
		</div>
	);
	let (Some(list), Some(cancel)) = (list, cancel) else {
		return;
	};
	let (Some(query), Some(replace), Some(include), Some(exclude)) =
		(query, replace, include, exclude)
	else {
		return;
	};
	let inputs = Inputs { query, replace, include, exclude };
	for field in Field::ALL {
		let value = match field {
			Field::Query => &fields.query,
			Field::Replace => &fields.replacement,
			Field::Include => &fields.include,
			Field::Exclude => &fields.exclude,
		};
		ui.sync_input_value(inputs.of(field), None, value);
	}
	show_rows(ui, list, search);
	drop(results);
	search.nodes = Some(Nodes { root, column, inputs, cancel, list });
}

/// Redraws the list's rows alone, for highlighting that landed.
fn relist(app: &mut Tern) {
	if let Some(nodes) = app.search.nodes {
		show_rows(&mut app.ui, nodes.list, &app.search);
	}
}

/// Binds the list's rows to the result set, pulled as they scroll in.
fn show_rows(ui: &mut Document, list: NodeId, search: &Search) {
	let rows = search.results.borrow();
	let data = Rc::clone(&search.results);
	let fields = Rc::clone(&search.fields);
	let landed = search.landed.clone();
	let selected = rows.selected;
	let replacing = fields.replace_open;
	let preview = (replacing && !rows.index.is_empty()).then(|| fields.options());
	ui!(patch ui, list =>
		<VirtualList selection={ItemSelection::Widget}
			rows={rows.items(&fields)}
			estimate={|index, _| row_height(rows.index[index])}>
			|index, key| match data.borrow().row(index, &landed) {
				Row::File(group) => <div class="ps-file" class:on={selected == Some(index)}
					class:folded={group.collapsed} role="treeitem"
					aria-expanded={if group.collapsed { "false" } else { "true" }}
					aria-selected={if selected == Some(index) { "true" } else { "false" }}
					on:click={move |doc, ev| clicked(doc, ev, key)}>
					<span class="ps-file-ic" aria-hidden="true"><i:{Icon::from(stencil_icons::Icon::for_path(Path::new(&group.path)))}/></span>
					<span class="ps-name">{group.path.rsplit('/').next().unwrap_or(&group.path)}</span>
					<span class="ps-dir">{group.path.rsplit_once('/').map_or("", |(dir, _)| dir)}</span>
					<span class="ps-count">{group.matches}</span>
					<span class="ps-acts">
						if replacing {
							<button class="ps-act" title={tr!("core.search.replace_file_hint")}
								aria-label={tr!("core.search.replace_file")}
								on:click={move |doc, ev| row_button(doc, ev, key, How::Replace)}><i:replace/></button>
						}
						<button class="ps-act" title={tr!("core.search.remove")} aria-label={tr!("core.search.remove")}
							on:click={move |doc, ev| row_button(doc, ev, key, How::Dismiss)}><i:x/></button>
					</span>
					<span class="ps-fold" aria-hidden="true"><i:chev/></span>
				</div>,
				Row::Hit(line, tokens) => <div class="ps-hit" class:on={selected == Some(index)} role="treeitem"
					aria-selected={if selected == Some(index) { "true" } else { "false" }}
					on:click={move |doc, ev| clicked(doc, ev, key)}>
					<span class="ps-code">
						for (run, (class, text)) in snippet(line, tokens, &fields, preview.as_ref())
							.into_iter()
							.enumerate(), key = run {
							<span class={class}>{text}</span>
						}
					</span>
					<span class="ps-lno">{line.number}</span>
					<span class="ps-acts">
						if replacing {
							<button class="ps-act" title={tr!("core.search.replace_line_hint")}
								aria-label={tr!("core.search.replace_line")}
								on:click={move |doc, ev| row_button(doc, ev, key, How::Replace)}><i:replace/></button>
						}
						<button class="ps-act" title={tr!("core.search.remove")} aria-label={tr!("core.search.remove")}
							on:click={move |doc, ev| row_button(doc, ev, key, How::Dismiss)}><i:x/></button>
					</span>
				</div>,
			}
		</VirtualList>
	);
}
