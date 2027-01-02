//! The ⌘K palette: one fuzzy finder over the current session's panes (every
//! tab's, in tab order), the sessions, the tabs closed lately (↵ reopens
//! one where it was) and every command.
//!
//! A pane row shows its Deck tile, its title (without the session icon the
//! tile wears) and a dot while it needs attention (↵ goes there); a command
//! row shows its shortcut.
//!
//! ↑/↓ (⌃P/⌃N) move, ↵ runs, Esc or a press outside closes, Tab and ⇧Tab
//! (or →/← while the query is empty) cycle the scopes ([`Scope`]). Their
//! tabs fit the card on one row; a scope that needs something of the
//! focused pane shows its tab only where it has it (Git in a repository,
//! Symbols in a text file block) or while it is the one listed. The
//! Sessions scope (⌃⌘K, the session button) is the session switcher:
//! sessions with their tab counts, plus a row creating one named after the
//! query, so ↵ switches or creates, then the hosts to switch to. Its footer
//! teaches the switcher's chord (the keymap's, `⌃⌘K` by default) for those
//! who came by the button. A session row, here and in All, shows rename,
//! start folder and close buttons while selected or hovered. F2 renames,
//! F3 edits the start folder and ⇧⌘⌫ closes through [`super::guard`].
//! Both editors open over the list, which stays open. A remote host's row,
//! here and in the host switcher (⌃⌘H), has a Disconnect button the same way,
//! and ⇧⌘⌫ on the selected one disconnects ([`host_buttons`]).
//!
//! The Panes scope (⌃⌥⌘K, Find pane in all sessions…) lists every
//! session's panes under their session's name, sessions in switcher order;
//! ↵ switches to the pane's session and focuses it. The Running scope
//! (⌃⌥⌘R, Show running tabs…) lists only those where a command or an agent
//! works or a program waits on you ([`running`]); it shows under the Panes
//! tab, and the footer's Running only switch flips between the two.
//!
//! The Commands scope (⇧⌘P, VS Code's Show All Commands) lists only what
//! runs something: commands, the focused SQLite, notebook or board block's
//! actions and, in a git repository, the open diff's and git commands. A query
//! starting with `>` in any other scope switches to it, the rest staying
//! the query; ⌫ on its empty query goes back to the scope `>` left, as
//! deleting VS Code's `>` does. Opened by ⇧⌘P there is no `>` to delete:
//! ⌫ stays put.
//!
//! A query that reads as a web address (`example.com`, `localhost:3000`,
//! `https://…`) lists three rows first: open it in a browser block of its
//! own tab, in a browser block split beside the focused pane, or in the
//! default browser; the default browser's row leads when web links open
//! there (Settings › General › Links).
//!
//! The Hosts scope (⌃⌘H) lists the machines sessions run on for the pick
//! [`super::hosts`] asked for (switch, new session, disconnect), plus Add
//! remote host…. It has no tab of its own: the Sessions tab marks it.
//!
//! A query that names a file (`/…`, `~/…`, `./…`, or a path relative to the
//! focused pane's directory that exists there) lists "Open …" and "Open …
//! in a split" first. The Files scope (⌘P, ⌘O) fuzzy-finds files under the
//! focused pane's directory (a bounded, gitignore-aware background walk on
//! the pane's host, [`crate::browse`]), with recently opened files from that
//! directory on top. Explicit paths can still open files outside it;
//! `path:line[:col]` opens at that line. ↵ opens it in the default place,
//! ⌘↵ in a split, ⌥↵ in a tab of its own ([`super::file::open`]).
//!
//! The Search scope (⇧⌘F, Search in project…) finds the query in the files
//! of the focused pane's project (its repository's root, else its folder),
//! on the pane's host through its file hub ([`super::file::search`]): a
//! row per matching line under its file's path, its matches marked, as
//! they arrive; each new query ends the search before. The footer counts
//! what was found. ↵ opens the file at the line as a Files row does.
//!
//! In a git repository (the focused git block's, or the checkout holding
//! the focused pane's directory) the All scope also lists the git rows
//! ([`super::git::palette`]): the open diff's commands, git commands, a
//! few branches, loaded commits and changed files, ranked by the query
//! (groups that match better list first); the Git scope, shown only there,
//! lists every branch and loaded commit.

use std::{
	borrow::Cow,
	cell::{Cell, OnceCell, RefCell},
	ops::Range,
	path::{Path, PathBuf},
	rc::Rc,
};

use stencil_highlight::Token;
use stencil_kit::{
	Empty, Kbd, Kbds, PaletteAfter, PaletteHandle, PaletteRow, PaletteSource, TabsHandle,
	browser::address,
};
use stencil_textbuf::fuzzy::{Fit, Match, fuzzy, long_match};
use stencil_ui::{Document, Event, EventKind, Key, NodeId, PressFocus, Shortcut, Tag, ui};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	file::{FileRef, Open, Where},
	jump::Place,
	reactive::{self, Change, Phase, Reaction},
	search::{Landed, Light},
	services::Capability,
};
use crate::{session::display_path, settings::ThemePref};

/// What a row found by its whole id scores: above any fuzzy match.
const ID_SCORE: f64 = 1e6;
/// Most rows the Files scope lists.
const FILE_ROWS: usize = 80;

/// Most rows (matching lines) the Search scope lists.
const SEARCH_ROWS: usize = 200;

/// What a better [`Fit`] adds to a row's score: more than any [`Field`].
pub(super) const FIT: f64 = 1e6;

/// What a more telling [`Field`] adds: more than any [`Match::score`].
const FIELD: f64 = 1e4;

/// Where a row matched, the least telling first.
#[derive(Clone, Copy)]
pub(super) enum Field {
	/// A word that finds it but isn't shown.
	Keyword,
	/// The line beside its label, or a file's path.
	Detail,
	/// A pane's directory.
	Place,
	/// A pane's tab.
	Tab,
	/// Its label.
	Label,
}

/// Scores match `m` in a row's `text`: by how much of the text it takes,
/// then by the field, then by [`Match::score`].
pub(super) fn rate(m: &Match, text: &str, field: Field) -> f64 {
	if m.hits.is_empty() {
		return m.score;
	}
	let fit = match field {
		// A row isn't called by these: "theme" lists Change theme… before
		// Toggle appearance, "config" tsconfig.json before config/a.rs.
		Field::Keyword | Field::Detail => m.fit(text).min(Fit::Run),
		// Nor by its folder, which many panes share: "theme" lists Change
		// theme… before a pane in ~/code/theme.
		Field::Place => m.fit(text).min(Fit::Word),
		_ => m.fit(text),
	};
	FIT * f64::from(fit as u8) + FIELD * f64::from(field as u8) + m.score
}

/// Scores `query` in a row by its label or the best of `others` (its
/// details and keywords), with the label's matched characters.
pub(super) fn rate_row<'a>(
	query: &str,
	label: &str,
	others: impl IntoIterator<Item = (&'a str, Field)>,
) -> Option<(f64, Vec<usize>)> {
	let on_label = fuzzy(query, label);
	let mut best = on_label.as_ref().map(|m| rate(m, label, Field::Label));
	// Nothing in the others beats a run in the label.
	if !query.is_empty() && best.is_none_or(|score| score < FIT) {
		best = others
			.into_iter()
			.filter_map(|(text, field)| Some(rate(&fuzzy(query, text)?, text, field)))
			.chain(best)
			.reduce(f64::max);
	}
	Some((best?, on_label.map_or_default(|m| m.hits)))
}

/// The selected session row's rename key.
const RENAME: &str = "f2";

/// The selected session row's start-folder key (not a global binding).
const EDIT_START_FOLDER: &str = "f3";

/// Closes a session, disconnects a host, or forgets a recent file
/// (PCs: Ctrl+Shift+Backspace); no text field edits with it, where ⌘⌫
/// deletes the query to its start.
const CLOSE: &str = "cmd+shift+backspace";

/// What the palette lists; Tab and ⇧Tab (→/← on an empty query) cycle
/// through the ones shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
	/// Panes, sessions and commands (and the git rows in a repository).
	#[default]
	All,
	/// Commands alone: Tern's, the focused block's and the focused
	/// repository's.
	Commands,
	/// Sessions, with a row creating one named after the query, then the
	/// hosts to switch to.
	Sessions,
	/// Every session's panes, under their session's name.
	Panes,
	/// Every session's [`running`] panes, under their session's name; the
	/// Panes tab stands for it.
	Running,
	/// The hosts for a host pick ([`super::hosts::open_pick`]); the
	/// Sessions tab stands for it.
	Hosts,
	/// Files under the focused pane's directory, recent ones first.
	Files,
	/// Lines of the focused pane's project holding the query.
	Search,
	/// Symbols (functions, structs, headings, keys) of the focused file.
	Symbols,
	/// Symbols across the focused pane's workspace.
	WorkspaceSymbols,
	/// The focused repository's branches to check out, then its loaded
	/// commits.
	Git,
	/// Tern's manual (Search Tern manual): its pages, then the sections
	/// holding the query's words ([`manual_items`]); the Search tab stands
	/// for it.
	Manual,
}

impl Scope {
	/// The scopes with a tab, in cycling order.
	pub const TABS: &[Self] = &[
		Self::All,
		Self::Commands,
		Self::Files,
		Self::Search,
		Self::Symbols,
		Self::WorkspaceSymbols,
		Self::Git,
		Self::Sessions,
		Self::Panes,
	];

	/// The scope whose tab marks this one: the host picks show under
	/// Sessions.
	const fn tab(self) -> Self {
		match self {
			Self::Hosts => Self::Sessions,
			Self::Running => Self::Panes,
			Self::Manual => Self::Search,
			scope => scope,
		}
	}

	/// The scope's canonical label in world state.
	pub const fn label(self) -> &'static str {
		match self {
			Self::All => "All",
			Self::Commands => "Commands",
			Self::Sessions => "Sessions",
			Self::Panes => "Panes",
			Self::Running => "Running",
			Self::Hosts => "Hosts",
			Self::Files => "Files",
			Self::Search => "Search",
			Self::Symbols => "Symbols",
			Self::WorkspaceSymbols => "Workspace Symbols",
			Self::Git => "Git",
			Self::Manual => "Manual",
		}
	}

	/// The label of the scope's tab.
	fn localized_label(self) -> Cow<'static, str> {
		match self {
			Self::All => stencil_i18n::tr!("core.palette.all"),
			Self::Commands => stencil_i18n::tr!("core.palette.commands"),
			Self::Sessions | Self::Hosts => stencil_i18n::tr!("core.palette.sessions"),
			Self::Panes | Self::Running => stencil_i18n::tr!("core.palette_group.panes"),
			Self::Files => stencil_i18n::tr!("core.palette.files"),
			Self::Search | Self::Manual => stencil_i18n::tr!("core.palette.search"),
			Self::Symbols => stencil_i18n::tr!("core.palette.symbols"),
			Self::WorkspaceSymbols => stencil_i18n::tr!("core.palette.workspace"),
			Self::Git => Cow::Borrowed("Git"),
		}
	}

	/// The glyph leading the scope's tab.
	const fn icon(self) -> Icon {
		match self {
			Self::All => Icon::Grid,
			Self::Commands => Icon::Bolt,
			Self::Sessions | Self::Hosts => Icon::Layers,
			Self::Panes | Self::Running => Icon::Columns,
			Self::Files => Icon::File,
			Self::Search | Self::Manual => Icon::Search,
			Self::Symbols => Icon::Hash,
			Self::WorkspaceSymbols => Icon::FileCode,
			Self::Git => Icon::Branch,
		}
	}

	/// The query field's placeholder.
	fn placeholder(self) -> Cow<'static, str> {
		match self {
			Self::All => stencil_i18n::tr!("core.palette.run_a_command_or_go_to_a_pane"),
			Self::Commands => stencil_i18n::tr!("core.palette.run_a_command"),
			Self::Sessions => stencil_i18n::tr!("core.palette.find_or_create_a_session"),
			Self::Panes => stencil_i18n::tr!("core.palette.find_a_pane_in_any_session"),
			Self::Running => stencil_i18n::tr!("core.palette.find_a_running_pane"),
			Self::Hosts => stencil_i18n::tr!("core.palette.find_a_host"),
			Self::Files => stencil_i18n::tr!("core.palette.open_a_file_path_line_for_commands"),
			Self::Search => stencil_i18n::tr!("core.palette.search_in_project_for_commands"),
			Self::Symbols => stencil_i18n::tr!("core.palette.go_to_symbol"),
			Self::WorkspaceSymbols => stencil_i18n::tr!("core.palette.go_to_workspace_symbol"),
			Self::Git => stencil_i18n::tr!("core.palette.find_a_branch_or_commit"),
			Self::Manual => stencil_i18n::tr!("core.palette.search_the_manual"),
		}
	}

	/// Whether the scope's tab shows where the focused pane `offers` what
	/// it lists.
	const fn shown(self, offers: Offers) -> bool {
		match self {
			Self::Git => offers.repo,
			Self::Symbols => offers.text,
			_ => true,
		}
	}

	/// The shown tab `step` places along from this scope's, wrapping.
	fn cycle(self, step: isize, offers: Offers) -> Self {
		let n = Self::TABS.len();
		let mut at = Self::TABS
			.iter()
			.position(|&s| s == self.tab())
			.unwrap_or(0);
		for _ in 0..n {
			at = (at + n).saturating_add_signed(step) % n;
			if Self::TABS[at].shown(offers) {
				break;
			}
		}
		Self::TABS[at]
	}
}

/// What the focused pane offers the scopes whose tabs show only where they
/// apply ([`Scope::shown`]).
#[derive(Clone, Copy, Debug, Default)]
struct Offers {
	/// It is in a git repository: the Git tab shows.
	repo: bool,
	/// It is a text file block: the Symbols tab shows.
	text: bool,
}

impl Offers {
	fn of(app: &Tern) -> Self {
		Self { repo: super::git::focused_root(app).is_some(), text: in_text_file(app) }
	}
}

/// Whether the focused pane is a text file block (the Symbols scope lists
/// its symbols).
fn in_text_file(app: &Tern) -> bool {
	app.session
		.focused()
		.and_then(|p| p.file())
		.is_some_and(|f| f.mode.is_text())
}

/// Where a palette row opens the query's web address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UrlIn {
	/// A browser block in a tab of its own.
	Tab,
	/// A browser block split beside the focused pane.
	Split,
	/// The default browser.
	Browser,
}

/// What a row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
	/// Switch to session `id`.
	Space(u64),
	/// Create a session named after the query.
	CreateSpace,
	/// Focus pane `id` (switching to its tab).
	Pane(u64),
	/// Show tab `id`, whose id the query is.
	Tab(u64),
	/// Reopen closed tab `id` ([`crate::session::Session::reopen_closed_tab`]).
	Reopen(u64),
	/// Run the Hosts scope's pick on host `id`.
	Host(crate::session::hosts::HostId),
	/// Run the Hosts scope's pick on saved host `n` of
	/// [`Hosts::saved`](super::hosts::Hosts::saved).
	SavedHost(usize),
	/// Open the query's address.
	OpenUrl(UrlIn),
	/// Open file target `n` of [`Palette::targets`], split beside the
	/// focused pane when `true` (else where ↵'s modifiers say).
	OpenFile(usize, bool),
	/// Open file target `n` of [`Palette::targets`] at the line a search
	/// found (where ↵'s modifiers say).
	Hit(usize),
	/// Jump to a document symbol (0-based line, 0-based column) in the
	/// focused file block.
	DocSymbol(u32, u32),
	/// Open workspace symbol target `n` of [`Palette::targets`].
	WorkspaceSym(usize),
	/// Open page `n` of Tern's manual (`tern_docs::pages`) at a line
	/// (1-based; `None`: its top).
	#[cfg_attr(not(desktop), expect(dead_code, reason = "Tern's manual ships on desktops only"))]
	Manual(usize, Option<u32>),
	/// Run a command.
	Run(Command),
	/// Run git row `n` of [`Palette::git`].
	Git(usize),
	/// Run a SQLite block action in the focused block.
	Sqlite(super::keymap::SqliteChord),
	/// Run a notebook block action in the focused block.
	Notebook(super::keymap::NotebookChord),
	/// Run a board block action in the focused block.
	Board(super::keymap::BoardChord),
	/// Run a canvas block action in the focused block.
	Canvas(super::keymap::CanvasChord),
	/// Run a disassembler block action in the focused block.
	Disasm(super::keymap::DisasmChord),
	/// Run plugin row `n` of [`Palette::plugin_rows`].
	PluginCommand(usize),
	/// Open a block of plugin type `n` of [`Palette::plugin_blocks`].
	PluginBlock(usize),
	/// Run labelled pane action `n` of [`Palette::scoped`] where focus was.
	Scoped(usize),
	/// Open an agent block running command `n` of [`Palette::agent_blocks`].
	#[cfg(desktop)]
	AgentBlock(usize),
}

/// One candidate row.
struct Item {
	/// What choosing it does.
	action: Action,
	/// Group it lists under.
	group:  Cow<'static, str>,
	/// Leading icon.
	icon:   stencil_icons::AnyIcon,
	/// Label (matched).
	label:  String,
	/// Dim detail after the label.
	sub:    String,
	/// Shortcut keycaps.
	keys:   Vec<Cow<'static, str>>,
	/// Destructive.
	danger: bool,
}

/// The mounted palette and its state.
#[derive(Default)]
pub struct Palette {
	/// Kit palette controller.
	pub(super) handle: Option<PaletteHandle>,
	/// What each listed source row is and draws, shared with the source
	/// that fills it and the row slot that reads it.
	rows:              Rows,
	/// Group overflow counts shared with the group header slot.
	groups:            Groups,
	/// Suppresses redundant deferred input work during synchronous `set_query`.
	sync_query:        Rc<Cell<bool>>,
	/// A re-list a press held back ([`refresh`]).
	stale:             bool,
	/// What it lists.
	scope:             Scope,
	/// Where ⌫ on an empty query goes from the Commands scope: the scope
	/// `>` left (`None`: reached otherwise).
	back:              Option<Scope>,
	/// The scope tablist and its tabs, parallel to [`Scope::TABS`].
	scope_tabs:        TabsHandle,
	/// The Files scope's walk.
	walk:              Option<FileWalk>,
	/// Files the walk found so far (relative to its root).
	entries:           Vec<crate::browse::Entry>,
	/// The Search scope's search.
	search:            Search,
	/// A search started while `search` shows an earlier one's outcome: it
	/// keeps that outcome listed until it ends, its rows are all listed
	/// ([`SEARCH_ROWS`]) or [`super::search::HOLD_MS`] pass, so typing
	/// never blanks the list.
	search_next:       Option<Search>,
	/// The Workspace Symbols scope's background query.
	ws_symbols:        WorkspaceSymbolsState,
	/// What each listed search row's label marks (set while the rows are
	/// listed).
	hit_marks:         RefCell<Vec<HitMarks>>,
	/// Tells as the Search scope's rows' colors land.
	landed:            Landed,
	/// What the empty list says instead of "Nothing matches" (the Search
	/// scope's state), shared with its slot.
	empty_note:        Rc<RefCell<Option<(String, String)>>>,
	/// The files the listed rows open: file, line, column (set while the
	/// rows are listed, which only reads the app).
	targets:           std::cell::RefCell<Vec<FileTarget>>,
	/// The git rows listed (set while the rows are listed, which only
	/// reads the app).
	pub(crate) git:    std::cell::RefCell<super::git::palette::Listed>,
	/// The plugins' rows whose `available` check passed at the last
	/// listing ([`crate::plugins::palette_commands`]).
	plugin_rows:       Vec<crate::plugins::Command>,
	/// The versions ([`versions`]) `plugin_rows` were checked at.
	plugins_at:        Option<(u64, u64, u64)>,
	/// Where focus was as the palette opened: the scope of [`Self::scoped`].
	focus_scope:       Option<NodeId>,
	/// The plugin block that held focus before the palette took it.
	focus_block:       Option<String>,
	/// The labelled actions plugin UIs claim for that focus, innermost
	/// first ([`tern_plugins::replica::ScopedAction::in_scope`]); none
	/// claims its chord in the window's keymap.
	scoped:            Vec<tern_plugins::replica::ScopedAction>,
	/// The plugin block types (`plugin.block`) the listed "New … block"
	/// rows open (set while the rows are listed, which only reads the app).
	plugin_blocks:     std::cell::RefCell<Vec<String>>,
	/// The commands the listed "New … block" agent rows run (set while the
	/// rows are listed).
	#[cfg(desktop)]
	agent_blocks:      std::cell::RefCell<Vec<String>>,
}

impl Palette {
	fn controller(&self) -> PaletteHandle {
		self.handle.expect("mounted palette")
	}
}

impl Reaction for Palette {
	type Props = ();

	const PHASE: Phase = Phase::Overlays;
	const SHEET: Option<(&'static str, &'static stencil_ui::Sheet)> =
		Some((stencil_kit::PALETTE_HOST, &stencil_kit::PALETTE_SHEET));
	const SKINS: &'static [stencil_ui::Sheet] = &[super::sessions::SESSIONS, super::deck::DECK];

	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		if is_open(app) {
			refresh(app);
		}
	}
}

pub(in crate::view) fn install(app: &mut Tern) {
	app.palette.landed = Landed::new(app.ui.work_wake());
	let root = app.palette.controller().root;
	reactive::install::<Palette>(&mut app.ui, root, ());
	app.subscribe(root, &[Capability::Palette, Capability::Browse], poll);
}

/// A file row's target: file, line, column.
type FileTarget = (FileRef, Option<stencil_code::LineRange>, Option<u32>);

/// What a listed search row's label marks.
struct HitMarks {
	/// Its matches, as char indices.
	matches: Vec<usize>,
	/// Its syntax tokens so far, as byte ranges.
	tokens:  Vec<(Token, Range<usize>)>,
}

/// The Search scope's search: what it asked and what came back.
#[derive(Default)]
struct Search {
	/// Its ticket while it runs ([`super::file::search`]).
	ticket: Option<u64>,
	/// The host, the folder whose project it covers, and the query.
	asked:  Option<(crate::session::hosts::HostId, PathBuf, String)>,
	/// The project's folder, as its host spells it (once heard).
	root:   Option<String>,
	/// The files found so far, with their lines.
	files:  Vec<stencil_files::search::File>,
	/// Each file's listed lines' highlighting, started as they list.
	lights: Vec<OnceCell<Light>>,
	/// How many lines `files` hold.
	lines:  usize,
	/// It stopped at a bound.
	capped: bool,
	/// Why it failed.
	error:  Option<String>,
}

impl Search {
	/// Takes a streamed batch: the project's folder `root`, more files, and
	/// whether it ended (`capped`: at a bound).
	fn take(
		&mut self,
		root: &str,
		files: Vec<stencil_files::search::File>,
		done: bool,
		capped: bool,
	) {
		if self.root.is_none() {
			self.root = Some(root.to_owned());
		}
		self.lines += files.iter().map(|f| f.lines.len()).sum::<usize>();
		self.files.extend(files);
		self.lights.resize_with(self.files.len(), OnceCell::new);
		if done {
			self.ticket = None;
			self.capped = capped;
		}
	}

	/// Pulls the colors that landed for its listed lines; whether any did.
	fn sync(&mut self) -> bool {
		Light::sync_all(self.lights.iter_mut().filter_map(OnceCell::get_mut))
	}
}

/// The Workspace Symbols scope's live query state.
#[derive(Debug, Default)]
struct WorkspaceSymbolsState {
	ticket:  Option<u64>,
	asked:   Option<(crate::session::hosts::HostId, PathBuf, String)>,
	root:    Option<String>,
	symbols: Vec<stencil_files::symbols::WorkspaceSymbol>,
	error:   Option<String>,
}

/// Shared group labels and their trailing controls.
type Groups = Rc<RefCell<Vec<(String, GroupTail)>>>;

/// What comes after a group heading's label.
enum GroupTail {
	/// The number of additional Git results and the scope that lists them.
	More(usize, Option<Scope>),
	/// Clear the Files scope's history for the current directory.
	ClearRecent,
}

/// Matched character indices in a row's two text fields.
#[derive(Default)]
struct Highlights {
	label:  Vec<usize>,
	detail: Vec<usize>,
}

/// A candidate with the match and order used by the list.
type Ranked = (Item, Highlights, f64, usize);

/// A directory walk and the absolute root reported by a remote host.
struct FileWalk {
	asked:    FileRef,
	resolved: Option<PathBuf>,
	listing:  crate::browse::Listing,
}

impl FileWalk {
	fn root(&self) -> &Path {
		self.resolved.as_deref().unwrap_or(&self.asked.path)
	}
}

/// The listed rows' projections, by source row ([`RowView`]).
type Rows = Rc<RefCell<Vec<RowView>>>;

/// A listed row as the app sees it, projected when the source lists it so
/// the row slot ([`dress`]) reads no application state.
struct RowView {
	/// What choosing it does.
	action:   Action,
	/// Its label (the session or host its buttons name).
	label:    String,
	/// What the row slot draws for it.
	dress:    Dress,
	after:    PaletteAfter,
	group:    String,
	key:      u64,
	revision: u64,
	icon:     Option<stencil_icons::AnyIcon>,
	detail:   String,
	keys:     Vec<String>,
	danger:   bool,
	score:    f64,
	marks:    Vec<usize>,
}

/// The app data a row slot draws beyond the kit's option.
#[derive(Debug)]
enum Dress {
	/// Nothing.
	Plain,
	/// A pane's deck in place of the icon, and whether it needs you.
	Pane { deck: super::deck::Deck, alert: bool },
	/// A git row's author avatar and trailing hint.
	Git(super::git::palette::Dress),
	/// Session `id`'s color label, waiting, failed and working pane counts,
	/// and its rename and close buttons.
	Space { id: u64, color: Option<crate::session::TabColor>, marks: [usize; 3] },
	/// Host `id`'s row, with a Disconnect button when it `disconnects`.
	Host { id: crate::session::hosts::HostId, disconnects: bool },
	/// A search hit's syntax tokens over its label (none yet: plain).
	Code(Vec<(Token, Range<usize>)>),
	/// A file's directory highlights and its history entry, if any.
	File { detail_marks: Vec<usize>, recent: Option<FileRef> },
}

/// What the palette's row and heading controls ask of the app: emitted from
/// the list ([`Document::emit`]) and run after the press by [`act`].
#[derive(Clone, Debug)]
enum PaletteAct {
	/// The query field changed.
	Typed,
	/// List this scope (a heading's "N more").
	Scope(Scope),
	/// Rename session `id` in its row.
	Rename(u64, NodeId),
	/// Edit session `id`'s start folder under its row.
	EditStartFolder(u64, NodeId),
	/// Close session `id`.
	CloseSpace(u64),
	/// Disconnect remote host `id`.
	Disconnect(crate::session::hosts::HostId),
	/// Forget one file from Recent.
	ForgetRecent(FileRef),
	/// Clear Recent in the listed directory.
	ClearRecent,
	/// Put an author's avatar in a git row's icon tile.
	Avatar { tile: NodeId, name: String, email: String },
}

/// Synchronous key routing uses the same rows as the option slots.
#[derive(Clone, Default)]
struct PaletteKeyState {
	scope:  Scope,
	back:   Option<Scope>,
	offers: Offers,
	rows:   Rows,
}

/// Supplies the palette's app-specific candidates and ranking.
struct Source {
	rows: Rows,
}

/// A hash of what `value` debug-prints, without building the string: the
/// identity and revision stamps of rows whose parts are not `Hash`.
pub(super) fn stamp(value: &impl std::fmt::Debug) -> u64 {
	use std::{fmt::Write, hash::Hasher};
	struct Feed(stencil_hash::ContentHasher);
	impl Write for Feed {
		fn write_str(&mut self, s: &str) -> std::fmt::Result {
			self.0.write(s.as_bytes());
			Ok(())
		}
	}
	let mut feed = Feed(stencil_hash::hasher());
	let _ = write!(feed, "{value:?}");
	feed.0.finish()
}

/// Row `action`'s identity across listings, so its option keeps its node
/// while it stays listed: the thing it acts on, not where it lists (actions
/// that index this listing's targets or rows name their target instead).
fn entry_key(app: &Tern, action: Action, group: &str, label: &str) -> u64 {
	let p = &app.palette;
	match action {
		Action::OpenFile(n, split) => stamp(&("file", p.targets.borrow().get(n), split)),
		Action::Hit(n) => stamp(&("hit", p.targets.borrow().get(n))),
		Action::WorkspaceSym(n) => stamp(&("symbol", p.targets.borrow().get(n), label)),
		Action::Git(n) => {
			stamp(&("git", group, label, p.git.borrow().hits.get(n).map(|h| &h.item.action)))
		},
		Action::SavedHost(n) => stamp(&("saved host", &app.hosts.saved[n].spec)),
		Action::PluginCommand(_) | Action::PluginBlock(_) | Action::Scoped(_) => {
			stamp(&(std::mem::discriminant(&action), group, label))
		},
		#[cfg(desktop)]
		Action::AgentBlock(_) => stamp(&(std::mem::discriminant(&action), group, label)),
		_ => stamp(&action),
	}
}

/// Stable sort and grouping keys for the Git palette's sections.
const fn git_group_key(group: super::git::palette::Group) -> &'static str {
	use super::git::palette::Group;
	match group {
		Group::Editor => "Diff",
		Group::Commands => "Git",
		Group::Branches => "Branches",
		Group::Commits => "Commits",
	}
}

/// The heading row `action` lists under in `scope`: a search hit's file path,
/// the manual's parts and page titles and the Panes scope's session names as
/// they are, the rest localized.
fn shown_group(scope: Scope, action: Action, group: Cow<'static, str>) -> String {
	if matches!(action, Action::Hit(_) | Action::Manual(..))
		|| matches!(scope, Scope::Panes | Scope::Running)
	{
		group.into_owned()
	} else {
		display_group(&group).into_owned()
	}
}

/// Localizes the heading without changing the group's sort and pin identity.
fn display_group(group: &str) -> Cow<'_, str> {
	use super::git::palette::Group;
	match group {
		"Sessions" => stencil_i18n::tr!("core.palette.sessions"),
		"Saved, not connected" => stencil_i18n::tr!("prefs.hosts.saved_not_connected"),
		"Create" => stencil_i18n::tr!("core.palette_group.create"),
		"Add" => stencil_i18n::tr!("core.palette_group.add"),
		"Open" => stencil_i18n::tr!("core.palette_group.open"),
		"Panes" => stencil_i18n::tr!("core.palette_group.panes"),
		"Recently closed" => stencil_i18n::tr!("core.palette_group.recently_closed"),
		"Database" => stencil_i18n::tr!("core.palette_group.database"),
		"Notebook" => stencil_i18n::tr!("core.palette_group.notebook"),
		"Board" => stencil_i18n::tr!("core.palette_group.board"),
		"Canvas" => stencil_i18n::tr!("core.palette_group.canvas"),
		"Symbols" => stencil_i18n::tr!("core.palette.symbols"),
		"Workspace Symbols" => stencil_i18n::tr!("core.palette.workspace_symbols"),
		"Disassembler" => Cow::Borrowed("Disassembler"),
		"Commands" => stencil_i18n::tr!("core.palette.commands"),
		"Plugins" => stencil_i18n::tr!("core.palette_group.plugins"),
		"Agents" => stencil_i18n::tr!("core.palette_group.agents"),
		"Diff" => Group::Editor.title(),
		"Git" => Group::Commands.title(),
		"Branches" => Group::Branches.title(),
		"Commits" => Group::Commits.title(),
		"Recent" => stencil_i18n::tr!("core.palette_group.recent"),
		"Files" => stencil_i18n::tr!("core.palette.files"),
		_ => Cow::Borrowed(group),
	}
}

impl PaletteSource for Source {
	fn rows(&self, _doc: &Document, _query: &str) -> Vec<PaletteRow> {
		self
			.rows
			.borrow()
			.iter()
			.map(|item| {
				let action = item.action;
				let mut row = PaletteRow::new(item.label.clone(), move |doc, activation| {
					let how = if activation.mods.primary {
						Some(Where::Beside)
					} else if activation.mods.alt {
						Some(Where::Tab)
					} else {
						None
					};
					crate::view::defer(doc, move |app| choose_action(app, action, how));
				})
				.after(item.after);
				row.group.clone_from(&item.group);
				row.key = Some(item.key);
				row.revision = item.revision;
				row.icon = item.icon;
				row.detail.clone_from(&item.detail);
				row.keys.clone_from(&item.keys);
				row.danger = item.danger;
				row.score = Some(item.score);
				row.marks = Some(item.marks.clone());
				row
			})
			.collect()
	}
}

/// Syncs [`PaletteKeyState`] on the palette root for synchronous `on_key`.
fn sync_key_state(app: &mut Tern) {
	let Some(handle) = app.palette.handle else {
		return;
	};
	let state = PaletteKeyState {
		scope:  app.palette.scope,
		back:   app.palette.back,
		offers: Offers::of(app),
		rows:   Rc::clone(&app.palette.rows),
	};
	app.ui.set_state(handle.root, state);
}

/// Computes and stores rows for `query` before [`PaletteHandle::relist`] /
/// [`PaletteHandle::open`] / [`PaletteHandle::set_query`].
fn prepare_source(app: &mut Tern, query: &str) {
	if app.palette.scope == Scope::Hosts {
		super::hosts::sync_saved(app);
	} else if app.palette.scope == Scope::Files {
		start_walk(app);
	}
	let hits = ranked(app, query.trim());
	// Running with nothing to list says why, rather than that a query missed.
	if app.palette.scope == Scope::Running {
		let idle = hits.is_empty() && query.trim().is_empty();
		app.palette.empty_note.replace(idle.then(|| {
			(
				stencil_i18n::tr!("core.palette.nothing_is_running").into_owned(),
				stencil_i18n::tr!("core.palette.running_panes_show_here").into_owned(),
			)
		}));
	}
	let mut groups: Vec<_> = app
		.palette
		.git
		.borrow()
		.more
		.iter()
		.filter_map(|(group, count)| {
			if *count == 0 {
				return None;
			}
			use super::git::palette::Group;
			let scope = matches!(group, Group::Branches | Group::Commits)
				.then_some(Scope::Git)
				.filter(|scope| *scope != app.palette.scope);
			Some((display_group(git_group_key(*group)).into_owned(), GroupTail::More(*count, scope)))
		})
		.collect();
	if app.palette.scope == Scope::Files && hits.iter().any(|(item, ..)| item.group == "Recent") {
		groups.push((display_group("Recent").into_owned(), GroupTail::ClearRecent));
	}
	// A heading is keyed by its name. Its controls can change without
	// that identity changing, so patch live slots as well as future mounts.
	let had_groups = !app.palette.groups.borrow().is_empty();
	app.palette.groups.replace(groups);
	if had_groups || !app.palette.groups.borrow().is_empty() {
		let groups = app.palette.groups.borrow();
		if let Some(list) = app.palette.controller().list(&app.ui) {
			for (name, head) in list.group_nodes(&app.ui) {
				group_heading(&mut app.ui, head, &name, &groups);
			}
		}
	}
	let mut views = Vec::with_capacity(hits.len());
	for (item, marks, score, _) in hits {
		let action = item.action;
		let dress = match action {
			Action::Pane(id) => app
				.session
				.pane(id)
				.map_or(Dress::Plain, |pane| Dress::Pane {
					deck:  super::deck::Deck::pane(&app.session, pane),
					alert: pane.signals.alert.is_some(),
				}),
			Action::Git(n) => Dress::Git(super::git::palette::dress(app, n)),
			Action::Space(id) => Dress::Space {
				id,
				color: app.session.space_of(id).and_then(|s| s.color),
				marks: space_marks(app, id),
			},
			Action::Host(id) => Dress::Host { id, disconnects: disconnects(app, id) },
			Action::Hit(n) => Dress::Code(
				app.palette
					.hit_marks
					.borrow()
					.get(n)
					.map_or_default(|h| h.tokens.clone()),
			),
			Action::OpenFile(n, _) if app.palette.scope == Scope::Files => Dress::File {
				detail_marks: marks.detail,
				recent:       (item.group == "Recent")
					.then(|| app.palette.targets.borrow()[n].0.clone()),
			},
			_ => Dress::Plain,
		};
		let group = shown_group(app.palette.scope, action, item.group);
		let key = entry_key(app, action, &group, &item.label);
		let revision = stamp(&dress);
		let after = if let Action::Git(n) = action {
			use super::git::palette::Action as Git;
			if app
				.palette
				.git
				.borrow()
				.hits
				.get(n)
				.is_some_and(|hit| matches!(&hit.item.action, Git::Scope(_)))
			{
				PaletteAfter::StayOpen
			} else {
				PaletteAfter::CloseKeepFocus
			}
		} else {
			PaletteAfter::CloseKeepFocus
		};
		views.push(RowView {
			action,
			after,
			group,
			key,
			revision,
			icon: (!matches!(dress, Dress::Pane { .. })).then_some(item.icon),
			dress,
			label: item.label,
			detail: item.sub,
			keys: item.keys.into_iter().map(Cow::into_owned).collect(),
			danger: item.danger,
			score,
			marks: marks.label,
		});
	}
	app.palette.rows.replace(views);
	sync_key_state(app);
}

/// Mounts the hidden palette into `<body>`.
pub fn mount(app: &mut Tern) {
	let scope_tabs = Rc::new(RefCell::new(TabsHandle::default()));
	let groups = Rc::new(RefCell::new(Vec::new()));
	let rows: Rows = Rc::default();
	let sync_query = Rc::new(Cell::new(false));
	let handle_slot: Rc<Cell<Option<PaletteHandle>>> = Rc::new(Cell::new(None));
	let row_views = Rc::clone(&rows);
	let group_slot = Rc::clone(&groups);
	let tabs_slot = Rc::clone(&scope_tabs);
	let empty_handle = Rc::clone(&handle_slot);
	let input_handle = Rc::clone(&handle_slot);
	let empty_note: Rc<RefCell<Option<(String, String)>>> = Rc::default();
	let note = Rc::clone(&empty_note);
	let sync_query_in = Rc::clone(&sync_query);
	let key_handle = Rc::clone(&handle_slot);
	let ui = &mut app.ui;
	let body = tern_plugins::replica::slots::resolve(
		ui,
		ui.body(),
		tern_plugins::replica::slots::Slot::Modal,
	)
	.expect("shell modal mount");
	let handle = stencil_kit::Palette::new(Source { rows: Rc::clone(&rows) })
		.placeholder(Scope::All.placeholder())
		.row_class("tn-pl-item")
		.group_slot(move |doc, head, group| group_heading(doc, head, group, &group_slot.borrow()))
		.top(move |ui, card| {
			let scopes = ui.create(Tag::Div);
			ui.add_class(scopes, "tn-pl-scopes");
			ui.append(card, scopes);
			let mut tabs = Vec::with_capacity(Scope::TABS.len());
			let scope_label = stencil_i18n::tr!("core.palette.scope_label");
			stencil_kit::Tabs::attach(ui, scopes, &scope_label);
			let mut labels = Vec::with_capacity(Scope::TABS.len());
			for &scope in Scope::TABS {
				let label = scope.localized_label();
				let title = format!("{label}  {}", super::keymap::chord_label("tab"));
				let tab = ui.create(Tag::Button);
				ui.append(scopes, tab);
				ui!(patch ui, tab =>
					<button class="tn-pl-scope" title={title} role="tab"
						aria-selected={if scope == Scope::All { "true" } else { "false" }}
						tabindex={if scope == Scope::All { "0" } else { "-1" }}
						on:click={PaletteAct::Scope(scope)}/>
				);
				stencil_kit::decorative_icon(ui, scope.icon(), tab);
				let lbl = ui.create(Tag::Span);
				ui.append_text(lbl, &label);
				ui.append(tab, lbl);
				tabs.push(tab);
				labels.push(lbl);
			}
			*tabs_slot.borrow_mut() = TabsHandle { root: scopes, tabs, labels };
		})
		.foot(|ui, foot| footer(ui, foot, &[], "", None))
		.empty(move |doc, parent| {
			let (title, body) = note.borrow().clone().unwrap_or_else(|| {
				let query = empty_handle
					.get()
					.map_or("", |handle| doc.input_value(handle.input).trim());
				(
					stencil_i18n::tr!("core.palette.nothing_matches_query", query = query),
					stencil_i18n::tr!("core.palette.try_a_command_name_a_pane_title_or_a").into_owned(),
				)
			});
			let empty = Empty::default()
				.icon(Icon::Search)
				.title(title)
				.body(body)
				.skin(stencil_kit::EmptySkin {
					root: "tn-pl-empty",
					icon: "tn-pl-empty-ic",
					title: "tn-pl-empty-t",
					body: "tn-pl-empty-s",
					..Default::default()
				})
				.mount(doc, parent);
			doc.add_class(empty.root, "ck-empty");
		})
		.matcher(|_, rows| {
			rows
				.iter()
				.enumerate()
				.map(|(index, row)| {
					(index, stencil_textbuf::fuzzy::Match {
						score: row.score.unwrap_or_default(),
						hits:  row.marks.clone().unwrap_or_default(),
					})
				})
				.collect()
		})
		.on_input(move |doc| {
			if !sync_query_in.get()
				&& let Some(handle) = input_handle.get()
			{
				doc.emit(handle.root, PaletteAct::Typed);
			}
		})
		.on_key(move |doc, ev| {
			key_handle
				.get()
				.is_some_and(|handle| palette_key(doc, ev, handle))
		})
		.on_close(|doc| {
			crate::view::defer(doc, |app| {
				stop_search(app);
				stop_workspace_symbols(app);
			});
		})
		.on_dismiss(|doc| {
			crate::view::defer(doc, |app| {
				let opener = app.palette.handle.and_then(|handle| handle.opener(&app.ui));
				super::stage::return_focus(app, opener);
			});
		})
		.row_slot(move |doc, root, index| {
			if let Some(view) = row_views.borrow().get(index) {
				dress(doc, root, view);
			}
		})
		.mount(ui, body);
	handle_slot.set(Some(handle));
	ui.add_class(handle.root, "tn-pal");
	ui.add_class(handle.card, "tn-cmdk");
	// Pressing a result or scope must not clear the pane's selection before
	// the command runs. The search field still handles its own presses. Not
	// `data-preserve-focus`: the touch keyboard's capture handler
	// (`softkeys`) skips those presses, and the keyboard would stay up.
	ui.on_event(handle.card, EventKind::PointerDown, |doc, _| {
		if doc.input().press_focus() == PressFocus::Normal {
			doc.preserve_press_focus();
		}
	});
	let list = handle.list(ui).expect("palette list").root;
	ui.add_class(list, "tn-pl-list");
	ui.on_action::<PaletteAct>(handle.root, |doc, request| {
		match request.clone() {
			// Both draw what they change, in the palette alone.
			request @ (PaletteAct::Typed | PaletteAct::Avatar { .. }) => {
				crate::view::defer_tracked(doc, move |app| act(app, request));
			},
			request => crate::view::defer(doc, move |app| act(app, request)),
		}
		true
	});
	app.palette = Palette {
		handle: Some(handle),
		rows,
		groups,
		sync_query,
		scope_tabs: scope_tabs.take(),
		empty_note,
		..Palette::default()
	};
}

/// Runs what a row or heading control asked for ([`PaletteAct`]), once the
/// press is done.
fn act(app: &mut Tern, act: PaletteAct) {
	match act {
		PaletteAct::Typed => {
			let scope = app.palette.scope;
			typed(app);
			render(app);
			if app.palette.scope != scope {
				app.render_heard();
			}
		},
		PaletteAct::Scope(scope) => set_scope(app, scope),
		PaletteAct::Rename(id, row) if app.ui.contains(row) => rename_space(app, id, row),
		PaletteAct::Rename(..) => {},
		PaletteAct::EditStartFolder(id, row) => edit_space_start_folder(app, id, row),
		PaletteAct::CloseSpace(id) => close_space(app, id),
		PaletteAct::Disconnect(id) => super::hosts::disconnect(app, id),
		PaletteAct::ForgetRecent(file) => {
			app.files.forget_recent(&file);
			render(app);
		},
		PaletteAct::ClearRecent => {
			clear_recent(app);
			render(app);
		},
		PaletteAct::Avatar { tile, name, email } => {
			if app.ui.contains(tile) {
				super::git::palette::avatar(app, tile, &name, &email);
			}
		},
	}
}

/// Refreshes the mounted palette's scope tabs, placeholder, footer hints, and
/// open rows when the active locale changes.
pub(super) fn locale_changed(app: &mut Tern) {
	let scope = app.palette.scope;
	let input = app.palette.controller().input;
	if app.ui.contains(input) {
		app.ui.set_attr(input, "placeholder", scope.placeholder());
	}
	let bar = app.palette.scope_tabs.root;
	if app.ui.contains(bar) {
		app.ui
			.set_attr(bar, "aria-label", stencil_i18n::tr!("core.palette.scope_label"));
	}
	let tabs = &app.palette.scope_tabs;
	for ((&tab, &words), &s) in tabs.tabs.iter().zip(&tabs.labels).zip(Scope::TABS) {
		if app.ui.contains(tab) {
			let label = s.localized_label();
			app.ui.set_text(words, &label);
			app.ui
				.set_attr(tab, "title", format!("{label}  {}", super::keymap::chord_label("tab")));
		}
	}
	set_hint(app, scope);
	if is_open(app) {
		let block = app.palette.focus_block.clone();
		app.palette.plugin_rows = crate::plugins::palette_commands(app, block.as_deref());
		app.palette.plugins_at = Some(versions(app));
		if let Some(handle) = app.palette.handle {
			let query = app
				.ui
				.input_value(app.palette.controller().input)
				.to_owned();
			prepare_source(app, &query);
			handle.relist(&mut app.ui);
		}
	}
}
/// Opens the palette in `scope` with an empty query.
pub fn open_scope(app: &mut Tern, scope: Scope) {
	open(app);
	set_scope(app, scope);
}

/// Opens the palette in the Commands scope (⇧⌘P).
pub fn open_commands(app: &mut Tern) {
	open_scope(app, Scope::Commands);
}

/// Whether the palette shows `scope` with keyboard focus inside it.
fn focused_in(app: &Tern, scope: Scope) -> bool {
	let root = app.palette.controller().root;
	is_open(app)
		&& app.palette.scope == scope
		&& app.ui.focused().is_some_and(|f| {
			app.ui.contains(f) && (f == root || app.ui.ancestors(f).any(|a| a == root))
		})
}

/// A shortcut for `scope` (⌘K's All, ⌃⌘K's Sessions, ⇧⌘P's Commands):
/// pressed again while the palette shows that scope with focus, it closes
/// the palette; otherwise it opens the palette there (focusing it).
pub fn toggle_scope(app: &mut Tern, scope: Scope) {
	// The phone's palette is the drawer's search pill.
	if scope == Scope::All && super::phone::on(app) {
		super::phone_search::open(app);
		return;
	}
	if focused_in(app, scope) {
		close(app);
	} else if scope == Scope::All {
		open(app);
	} else {
		open_scope(app, scope);
	}
}

/// Lists `scope` (the query stays).
pub fn set_scope(app: &mut Tern, scope: Scope) {
	let input = app.palette.controller().input;
	let tab_focused = app
		.ui
		.focused()
		.is_some_and(|node| app.palette.scope_tabs.tabs.contains(&node));
	take_scope(app, scope);
	relist(app);
	if !tab_focused {
		app.ui.focus(input);
	}
}

/// Makes `scope` the one listed, its tab, placeholder and hint, without
/// listing it.
fn take_scope(app: &mut Tern, scope: Scope) {
	app.palette.scope = scope;
	app.palette.back = None;
	// The Sessions scope lists the hosts to switch to, whatever host pick
	// listed before it.
	if scope == Scope::Sessions {
		app.hosts.pick = super::hosts::Pick::Switch;
	}
	if scope == Scope::Search {
		start_search(app);
	} else if scope == Scope::WorkspaceSymbols {
		start_workspace_symbols(app);
	} else if scope == Scope::Symbols {
		symbols_status(app);
	} else {
		app.palette.empty_note.replace(None);
	}
	let input = app.palette.controller().input;
	app.ui.set_attr(input, "placeholder", scope.placeholder());
	let offers = Offers::of(app);
	let tabs = &app.palette.scope_tabs;
	if let Some(on) = Scope::TABS.iter().position(|&s| s == scope.tab()) {
		tabs.set_selected(&mut app.ui, on);
	}
	for (&tab, &s) in tabs.tabs.iter().zip(Scope::TABS) {
		let shown = s == scope.tab() || s.shown(offers);
		app.ui.toggle_class(tab, "off", !shown);
		app.ui.set_attr(tab, "hidden", !shown);
	}
	set_hint(app, scope);
}

/// Fills the footer's hint for `scope`: in Sessions and Panes, the chord
/// that opens the scope from anywhere (the keymap's, so a rebinding shows);
/// hidden elsewhere or while no key runs it.
fn set_hint(app: &mut Tern, scope: Scope) {
	if scope == Scope::Search {
		search_status(app);
		return;
	}
	if scope == Scope::WorkspaceSymbols {
		workspace_symbols_status(app);
		return;
	}
	if scope == Scope::Symbols {
		symbols_status(app);
		return;
	}
	let (keys, words) = match scope {
		Scope::Sessions => (Command::SwitchSession.keys(), Cow::Borrowed("switch sessions anywhere")),
		Scope::Panes => {
			(Command::FindPane.keys(), stencil_i18n::tr!("core.palette.find_panes_anywhere"))
		},
		Scope::Running => {
			(Command::ShowRunning.keys(), stencil_i18n::tr!("core.palette.running_panes_anywhere"))
		},
		_ => (Vec::new(), Cow::Borrowed("")),
	};
	let text = if keys.is_empty() { "" } else { words.as_ref() };
	// The Panes and Running scopes flip between each other with the
	// Running only switch.
	let running = match scope {
		Scope::Panes => Some(false),
		Scope::Running => Some(true),
		_ => None,
	};
	footer(&mut app.ui, app.palette.controller().foot, &keys, text, running);
}

/// A single retained slot for both a scope's chord and a search's progress;
/// with `running`, the Running only switch after it (on or off): a quiet
/// text toggle listing the Running scope, or the Panes scope again.
fn footer(
	ui: &mut Document,
	foot: NodeId,
	keys: &[Cow<'static, str>],
	text: &str,
	running: Option<bool>,
) {
	let on = running == Some(true);
	ui!(patch ui, foot =>
		<div class="ck-foot">
			<span><Kbd key="↑"/><Kbd key="↓"/><span>{stencil_i18n::tr!("core.palette.nav_hint")}</span></span>
			<span><Kbd key="↵"/><span>{stencil_i18n::tr!("core.palette.run_hint")}</span></span>
			<span class="tn-pl-hint" hidden={text.is_empty()}>
				if !keys.is_empty() {
					<Kbds keys={keys}/>
				}
				<span>{text}</span>
			</span>
			if running.is_some() {
				<button class="tn-pl-run" class:on={on} role="switch"
					aria-checked={if on { "true" } else { "false" }}
					title={Command::ShowRunning.title()}
					on:click={PaletteAct::Scope(if on { Scope::Panes } else { Scope::Running })}>
					if on { <i:check/> }
					<span>{stencil_i18n::tr!("core.palette.running_only")}</span>
				</button>
			}
			<span class="grow"><Kbd key="esc"/><span>{stencil_i18n::tr!("core.palette.close_hint")}</span></span>
		</div>
	);
}

/// The scope listed (automation state).
pub const fn scope(app: &Tern) -> Scope {
	app.palette.scope
}

/// Opens the palette with an empty query.
pub fn open(app: &mut Tern) {
	super::menus::close(app);
	let was_open = is_open(app);
	if !was_open {
		// The pane's own actions are those claimed where focus is now; the
		// palette taking focus must not change them.
		let focus = app.ui.focused();
		app.palette.focus_scope = focus;
		app.palette.focus_block = crate::plugins::focused_block(app).map(str::to_owned);
		app.palette.scoped = focus
			.map(|f| tern_plugins::replica::ScopedAction::in_scope(&app.ui, f))
			.unwrap_or_default();
	}
	app.hosts.pick = super::hosts::Pick::default();
	super::git::palette::prepare(app);
	let block = app.palette.focus_block.clone();
	app.palette.plugin_rows = crate::plugins::palette_commands(app, block.as_deref());
	app.palette.plugins_at = Some(versions(app));
	let Some(handle) = app.palette.handle else {
		return;
	};
	if was_open {
		set_query(app, "");
		set_scope(app, Scope::All);
		return;
	}
	// Opening lists once, in All, from the top with the first row selected
	// (the kit's open lists the source; its rows mount there).
	take_scope(app, Scope::All);
	if let Some(list) = handle.list(&app.ui) {
		list.clear_selection(&mut app.ui);
		app.ui.set_scroll(list.root, 0.0, 0.0);
	}
	app.palette.stale = false;
	prepare_source(app, "");
	handle.open(&mut app.ui);
}

/// Closes the palette; focus returns to the focused pane.
pub fn close(app: &mut Tern) {
	if !is_open(app) {
		return;
	}
	if let Some(handle) = app.palette.handle {
		handle.close(&mut app.ui);
	}
}

/// Whether the palette shows.
pub fn is_open(app: &Tern) -> bool {
	app.palette
		.handle
		.is_some_and(|handle| handle.is_open(&app.ui))
}

/// `#pal`, its `.cmdk` card and its `.ck-top` query row once mounted, which
/// the dock uses to position the palette and keep the query row stationary in
/// the dock while the card animates.
pub(super) fn query_parts(app: &Tern) -> Option<(NodeId, NodeId, NodeId)> {
	let handle = app.palette.handle?;
	let top = app.ui.parent(handle.input)?;
	Some((handle.root, handle.card, top))
}

/// Types `query` into the open palette (automation).
pub fn set_query(app: &mut Tern, query: &str) {
	if let Some(handle) = app.palette.handle {
		app.ui.set_input_value(handle.input, query);
		typed(app);
		let current = app.ui.input_value(handle.input).to_owned();
		prepare_source(app, &current);
		app.palette.sync_query.set(true);
		handle.set_query(&mut app.ui, &current);
		app.palette.sync_query.set(false);
	}
}

/// Re-lists for the query typed. A leading `>` is VS Code's commands
/// prefix: dropped, and outside the Commands scope it switches there,
/// remembering the scope it left for ⌫.
fn typed(app: &mut Tern) {
	let input = app.palette.controller().input;
	if let Some(rest) = app
		.ui
		.input_value(input)
		.strip_prefix('>')
		.map(str::to_owned)
	{
		app.ui.set_input_value(input, &rest);
		let from = app.palette.scope;
		if from != Scope::Commands {
			set_scope(app, Scope::Commands);
			app.palette.back = Some(from);
			sync_key_state(app);
			return;
		}
	}
	if app.palette.scope == Scope::Search {
		start_search(app);
	} else if app.palette.scope == Scope::WorkspaceSymbols {
		start_workspace_symbols(app);
	}
	sync_plugin_rows(app);
	app.palette.stale = false;
}

/// Lists the plugins' rows in the scopes showing them. Their `available`
/// checks (plugin calls) run again only when the session or a repository
/// changed since they last ran (opening runs them anew), not on every
/// keystroke.
fn sync_plugin_rows(app: &mut Tern) {
	if !matches!(app.palette.scope, Scope::All | Scope::Commands) {
		app.palette.plugin_rows = Vec::new();
		app.palette.plugins_at = None;
		return;
	}
	let now = versions(app);
	if app.palette.plugins_at != Some(now) {
		let block = app.palette.focus_block.clone();
		app.palette.plugin_rows = crate::plugins::palette_commands(app, block.as_deref());
		app.palette.plugins_at = Some(now);
	}
}

/// The query (automation state).
pub fn query(app: &Tern) -> String {
	app.ui
		.input_value(app.palette.controller().input)
		.to_owned()
}

/// Re-lists rows that went stale under the palette, unless a button is
/// down: new rows would take the press's target, and with it the release's
/// click (a running program changes the session many times a second, so a
/// trackpad's physical click, slower than a tap, would rarely land). The
/// first frame after the release re-lists instead ([`tick`]).
fn refresh(app: &mut Tern) {
	if app.ui.input().pressed().is_some() {
		app.palette.stale = true;
	} else {
		render(app);
	}
}

/// Re-lists the Search scope's rows whose colors landed, and what a press
/// held back once it was released ([`refresh`]).
pub fn tick(app: &mut Tern) {
	if app.palette.landed.take()
		&& app.palette.search.sync()
		&& is_open(app)
		&& app.palette.scope == Scope::Search
	{
		refresh(app);
	}
	if app.palette.stale && is_open(app) && app.ui.input().pressed().is_none() {
		render(app);
	}
}

/// The session, git and locale revisions the palette reads.
const fn versions(app: &Tern) -> (u64, u64, u64) {
	(app.session.version, super::git::palette::version(app), app.locale_rev)
}

/// Every session, with its tab count; in the Sessions scope a row creating
/// one named `query` unless a session has that name already.
fn space_items(app: &Tern, query: &str, create: bool) -> Vec<Item> {
	let s = &app.session;
	let mut out: Vec<Item> = s
		.spaces
		.iter()
		.map(|space| {
			let n = s.space_tabs(space.id).len();
			let mut tabs = stencil_i18n::tr!("core.palette.tabs_count", count = n);
			if let Some(host) = s.remote_host_of(space.id) {
				tabs = format!("{tabs} · {}", host.name);
			}
			Item {
				action: Action::Space(space.id),
				group:  "Sessions".into(),
				icon:   if space.id == s.space {
					Icon::Check.any()
				} else {
					Icon::Layers.any()
				},
				label:  space.name.clone(),
				sub:    if space.id == s.space {
					stencil_i18n::tr!("core.palette.tabs_current", tabs = tabs.as_str())
				} else {
					tabs
				},
				keys:   Vec::new(),
				danger: false,
			}
		})
		.collect();
	out.sort_by_key(|item| match item.action {
		Action::Space(id) => s.switcher_rank(id),
		_ => usize::MAX,
	});
	if create && !query.is_empty() && !s.spaces.iter().any(|x| x.name.eq_ignore_ascii_case(query)) {
		out.push(Item {
			action: Action::CreateSpace,
			group:  "Create".into(),
			icon:   Icon::Plus.any(),
			label:  stencil_i18n::tr!("core.palette.create_session_query", query = query),
			sub:    String::new(),
			keys:   Vec::new(),
			danger: false,
		});
	}
	out
}

/// How many of the manual's sections a query lists at most.
#[cfg(desktop)]
const MANUAL_HITS: usize = 50;

/// The Manual scope's rows: without a query every page of Tern's manual
/// under its part, in reading order; with one the sections holding every
/// word of it ([`tern_docs::search`]), best first, under their page.
#[cfg(desktop)]
fn manual_items(query: &str) -> Vec<Item> {
	let pages = tern_docs::pages();
	let row =
		|n: usize, line: Option<u32>, group: &'static str, icon, label: &str, sub: String| Item {
			action: Action::Manual(n, line),
			group: Cow::Borrowed(group),
			icon,
			label: label.to_owned(),
			sub,
			keys: Vec::new(),
			danger: false,
		};
	if query.is_empty() {
		return pages
			.iter()
			.enumerate()
			.map(|(n, page)| {
				// The chapters before the book's first part are the book's.
				let part = if page.part.is_empty() {
					"Tern"
				} else {
					page.part
				};
				row(n, None, part, Icon::File.any(), page.title, page.path.to_owned())
			})
			.collect();
	}
	tern_docs::search(query, MANUAL_HITS)
		.into_iter()
		.filter_map(|hit| {
			let n = pages.iter().position(|page| std::ptr::eq(page, hit.page))?;
			let label = hit.heading.unwrap_or(hit.page.title);
			Some(row(
				n,
				u32::try_from(hit.line).ok(),
				hit.page.title,
				Icon::Hash.any(),
				label,
				hit.excerpt,
			))
		})
		.collect()
}

/// Tern's manual is not built into this target.
#[cfg(not(desktop))]
fn manual_items(_query: &str) -> Vec<Item> {
	Vec::new()
}

/// The chars of `label` the manual's search matches `query` on: each word
/// of it that starts with a word of the query, ignoring case, as far as that
/// word goes.
fn word_marks(query: &str, label: &str) -> Vec<usize> {
	let words: Vec<&str> = query
		.split(|c: char| !c.is_alphanumeric())
		.filter(|word| !word.is_empty())
		.collect();
	let mut marks = Vec::new();
	let mut before: Option<char> = None;
	for (n, (at, c)) in label.char_indices().enumerate() {
		if c.is_alphanumeric() && before.is_none_or(|b| !b.is_alphanumeric()) {
			let matched = words
				.iter()
				.filter(|word| {
					label[at..]
						.get(..word.len())
						.is_some_and(|head| head.eq_ignore_ascii_case(word))
				})
				.map(|word| word.chars().count())
				.max();
			if let Some(len) = matched {
				marks.extend(n..n + len);
			}
		}
		before = Some(c);
	}
	marks
}

/// Every host for the Hosts scope's pick (remote ones only to disconnect,
/// those running an older Tern to update, or disconnected saved hosts to
/// connect or forget). Switching checks the current host and offers to add one.
fn host_items(app: &Tern) -> Vec<Item> {
	let pick = app.hosts.pick;
	let s = &app.session;
	let mut out: Vec<Item> = s
		.hosts()
		.iter()
		.filter(|h| pick.lists(app, h))
		.map(|h| Item {
			action: Action::Host(h.id),
			group:  pick.group().into(),
			icon:   if h.id == s.current_host() && pick == super::hosts::Pick::Switch {
				Icon::Check.any()
			} else if h.is_local() {
				Icon::Laptop.any()
			} else {
				Icon::Server.any()
			},
			label:  h.name.clone(),
			sub:    match (pick, h.service()) {
				(super::hosts::Pick::Update, Some(service)) => {
					stencil_i18n::tr!(
						"core.palette.runs_value1_this_tern_is_value2",
						value1 = stencil_i18n::Arg::display(&(service.describe())),
						value2 = stencil_i18n::Arg::display(&(crate::this_build()))
					)
				},
				_ => super::hosts::describe(app, h),
			},
			keys:   Vec::new(),
			danger: pick == super::hosts::Pick::Disconnect,
		})
		.collect();
	if app.palette.scope == Scope::Hosts
		&& matches!(pick, super::hosts::Pick::Switch | super::hosts::Pick::Forget)
	{
		let forget = pick == super::hosts::Pick::Forget;
		let group = if forget {
			pick.group()
		} else {
			"Saved, not connected"
		};
		out.extend(app.hosts.saved.iter().enumerate().map(|(n, h)| Item {
			action: Action::SavedHost(n),
			group:  group.into(),
			icon:   Icon::Server.any(),
			label:  h.name.clone().unwrap_or_else(|| h.spec.name()),
			sub:    if forget {
				stencil_i18n::tr!(
					"core.palette.value1_saved_not_connected",
					value1 = stencil_i18n::Arg::display(&h.spec)
				)
			} else {
				h.spec.to_string()
			},
			keys:   Vec::new(),
			danger: forget,
		}));
	}
	if pick == super::hosts::Pick::Switch {
		out.push(Item {
			action: Action::Run(Command::AddRemoteHost),
			group:  "Add".into(),
			icon:   Icon::Plus.any(),
			label:  Command::AddRemoteHost.label().into_owned(),
			sub:    stencil_i18n::tr!("core.palette.an_address_or_a_tailnet_peer").into_owned(),
			keys:   Command::AddRemoteHost.keys(),
			danger: false,
		});
		if Command::TryDemo.available(app) {
			out.push(Item {
				action: Action::Run(Command::TryDemo),
				group:  "Add".into(),
				icon:   Command::TryDemo.icon().any(),
				label:  Command::TryDemo.label().into_owned(),
				sub:    stencil_i18n::tr!("core.palette.a_pretend_computer_inside_the_app")
					.into_owned(),
				keys:   Command::TryDemo.keys(),
				danger: false,
			});
		}
		if Command::ConnectMobile.available(app) {
			out.push(Item {
				action: Action::Run(Command::ConnectMobile),
				group:  "Add".into(),
				icon:   Command::ConnectMobile.icon().any(),
				label:  Command::ConnectMobile.label().into_owned(),
				sub:    stencil_i18n::tr!("core.palette.scan_a_code_with_your_phone").into_owned(),
				keys:   Command::ConnectMobile.keys(),
				danger: false,
			});
		}
	}
	out
}

/// Every candidate of the scope: the current session's panes, sessions,
/// git rows and commands (All), what runs something (Commands), sessions
/// and hosts (Sessions), every session's panes (Panes), hosts (Hosts) or a
/// repository's branches and commits (Git).
fn items(app: &Tern, query: &str) -> Vec<Item> {
	let s = &app.session;
	match app.palette.scope {
		Scope::Sessions => {
			let mut out = space_items(app, query, true);
			out.extend(host_items(app));
			return out;
		},
		Scope::Panes => {
			let mut out = every_pane_item(app, false);
			id_items(app, query, &mut out);
			return out;
		},
		Scope::Running => return every_pane_item(app, true),
		Scope::Hosts => return host_items(app),
		Scope::Files => return Vec::new(), // Ranked directly against relative paths.
		Scope::Search => return search_items(app),
		Scope::Symbols => return document_symbol_items(app),
		Scope::WorkspaceSymbols => return workspace_symbol_items(app),
		Scope::Commands => return command_items(app, query),
		Scope::Git => return git_items(app, query),
		Scope::Manual => return manual_items(query),
		Scope::All => {},
	}
	let mut out = Vec::new();
	out.extend(path_items(app, query));
	if let Some(url) = address(query) {
		let mut rows = [
			(UrlIn::Tab, Icon::Globe, stencil_i18n::tr!("core.palette.in_a_browser_block")),
			(UrlIn::Split, Icon::Globe, stencil_i18n::tr!("core.palette.in_a_split")),
			(UrlIn::Browser, Icon::Open, stencil_i18n::tr!("core.palette.in_the_default_browser")),
		];
		if !app.session.settings.link_target.in_tern(&url) {
			rows.rotate_right(1);
		}
		for (place, glyph, label) in rows {
			out.push(Item {
				action: Action::OpenUrl(place),
				group:  "Open".into(),
				icon:   glyph.any(),
				label:  stencil_i18n::tr!(
					"core.palette.open_url_label",
					url = stencil_i18n::Arg::display(&url),
					label = label.as_ref()
				),
				sub:    String::new(),
				keys:   Vec::new(),
				danger: false,
			});
		}
	}
	pane_items(app, s.space, &s.numbered_tabs(), &Cow::Borrowed("Panes"), false, &mut out);
	id_items(app, query, &mut out);
	out.extend(space_items(app, query, false));
	// The tabs closed lately, newest first: ↵ brings one back where it was.
	for closed in s.closed_tabs() {
		out.push(Item {
			action: Action::Reopen(closed.id),
			group:  "Recently closed".into(),
			icon:   Icon::Rewind.any(),
			label:  closed.title.clone(),
			sub:    display_path(&closed.cwd),
			keys:   Vec::new(),
			danger: false,
		});
	}
	out.extend(command_items(app, query));
	out
}

/// Session `space`'s panes (only the [`running`] ones with `only_running`),
/// each tab's in reading order with a `PiP` right after its owner, listed
/// under `group`; the tab's chord (its place in `numbered`,
/// [`crate::session::Session::numbered_tabs`]) shows on its focused pane,
/// the one it lands on.
#[expect(
	clippy::ptr_arg,
	reason = "each item clones the `Cow` itself: a `&str` would make the `'static` borrowed group \
	          allocate"
)]
fn pane_items(
	app: &Tern,
	space: u64,
	numbered: &[usize],
	group: &Cow<'static, str>,
	only_running: bool,
	out: &mut Vec<Item>,
) {
	let s = &app.session;
	for i in s.space_tabs(space) {
		let tab = &s.tabs[i];
		let nth = numbered.iter().position(|&n| n == i);
		for id in tab.blocks() {
			let Some(pane) = s.pane(id).filter(|p| !only_running || running(p)) else {
				continue;
			};
			let place = match tab.pip(id) {
				Some(p) => stencil_i18n::tr!(
					"core.palette.picture_in_picture_over_value1",
					value1 = stencil_i18n::Arg::display(
						&(s.pane(p.owner).map_or_default(crate::session::Pane::label))
					)
				),
				None => s.place(pane).label,
			};
			let label = super::deck::Card::of(s, pane).beside(pane.label());
			let sub = match &tab.name {
				Some(name) => format!("{name} · {place}"),
				// A shell titled by its folder: said once.
				None if place == label => String::new(),
				None => place,
			};
			out.push(Item {
				action: Action::Pane(id),
				group: group.clone(),
				// The row mounts the pane's tile over it.
				icon: Icon::Terminal.any(),
				label,
				sub,
				keys: match nth {
					Some(nth) if id == tab.focus => {
						super::keymap::shown_caps(&super::keymap::Action::Tab(nth))
					},
					_ => Vec::new(),
				},
				danger: false,
			});
		}
	}
}

/// Adds the panes and tabs whose id `query` is, in every session and parked
/// ones included, that `out` doesn't list yet ([`Place::named`]).
fn id_items(app: &Tern, query: &str, out: &mut Vec<Item>) {
	let s = &app.session;
	for place in Place::named(s, query) {
		let action = Action::from(place);
		if out.iter().any(|item| item.action == action) {
			continue;
		}
		let space = place.space(s).and_then(|id| s.space_of(id));
		let session = space.map_or_default(|space| space_label(s, space));
		// The Panes scope's groups are the sessions.
		let (group, sub) = if app.palette.scope == Scope::Panes {
			(Cow::Owned(session), String::new())
		} else {
			(Cow::Borrowed("Panes"), session)
		};
		out.push(Item {
			action,
			group,
			icon: match place {
				Place::Pane(_) => Icon::Terminal.any(),
				Place::Tab(_) => Icon::TabsH.any(),
			},
			label: place.title(s),
			sub,
			keys: Vec::new(),
			danger: false,
		});
	}
}

impl From<Place> for Action {
	fn from(place: Place) -> Self {
		match place {
			Place::Pane(id) => Self::Pane(id),
			Place::Tab(id) => Self::Tab(id),
		}
	}
}

/// Session `space`'s name, with its host's for a remote one.
fn space_label(s: &crate::session::Session, space: &crate::session::Space) -> String {
	match s.remote_host_of(space.id) {
		Some(host) => format!("{} · {}", space.name, host.name),
		None => space.name.clone(),
	}
}

/// Whether pane `p` is running: a command or an agent works there
/// ([`crate::session::Pane::busy`]), or its program waits on you.
fn running(p: &crate::session::Pane) -> bool {
	p.busy() || p.state() == Some(stencil_term::status::State::Blocked)
}

/// The Panes scope's rows (the Running scope's with `only_running`): every
/// session's panes under the session's name (with its host's for a remote
/// one), sessions in switcher order.
fn every_pane_item(app: &Tern, only_running: bool) -> Vec<Item> {
	let s = &app.session;
	let mut spaces: Vec<&crate::session::Space> = s.spaces.iter().collect();
	spaces.sort_by_key(|space| s.switcher_rank(space.id));
	let numbered = s.numbered_tabs();
	let mut out = Vec::new();
	for space in spaces {
		let group = Cow::Owned(space_label(s, space));
		pane_items(app, space.id, &numbered, &group, only_running, &mut out);
	}
	out
}

/// The rows that run something (All and Commands): the focused
/// repository's git rows (in All also a few branches, commits and changed
/// files), the focused SQLite, notebook or board block's actions and every
/// available command.
fn command_items(app: &Tern, query: &str) -> Vec<Item> {
	let s = &app.session;
	let mut out = Vec::new();
	out.extend(git_items(app, query));
	// The focused SQLite block's actions (the block's and its area's).
	for chord in super::sqlite::palette_chords(app) {
		let action = super::keymap::Action::Sqlite(chord);
		out.push(Item {
			action: Action::Sqlite(chord),
			group:  "Database".into(),
			icon:   Icon::Database.any(),
			label:  chord.label().into_owned(),
			sub:    String::new(),
			keys:   super::keymap::shown_caps(&action),
			danger: chord == super::keymap::SqliteChord::Close,
		});
	}
	// The focused notebook block's actions (cells, runs, the kernel).
	for chord in super::notebook::palette_chords(app) {
		let action = super::keymap::Action::Notebook(chord);
		out.push(Item {
			action: Action::Notebook(chord),
			group:  "Notebook".into(),
			icon:   Icon::AppPython.any(),
			label:  chord.label().into_owned(),
			sub:    String::new(),
			keys:   super::keymap::shown_caps(&action),
			danger: false,
		});
	}
	// The focused board block's actions (cards, lanes, the view).
	for chord in super::board::palette_chords(app) {
		let action = super::keymap::Action::Board(chord);
		out.push(Item {
			action: Action::Board(chord),
			group:  "Board".into(),
			icon:   Icon::Kanban.any(),
			label:  chord.label().into_owned(),
			sub:    String::new(),
			keys:   super::keymap::shown_caps(&action),
			danger: matches!(
				chord,
				super::keymap::BoardChord::Delete | super::keymap::BoardChord::DeleteLane
			),
		});
	}
	// The focused canvas block's actions (tools, arrangement, the look).
	for chord in super::canvas::palette_chords(app) {
		let action = super::keymap::Action::Canvas(chord);
		out.push(Item {
			action: Action::Canvas(chord),
			group:  "Canvas".into(),
			icon:   tern_icons::Icon::Sketch.any(),
			label:  chord.label().into_owned(),
			sub:    String::new(),
			keys:   super::keymap::shown_caps(&action),
			danger: false,
		});
	}
	// The focused disassembler block's actions (navigation, editing,
	// decompiler).
	for chord in super::disasm::palette_chords(app) {
		let action = super::keymap::Action::Disasm(chord);
		out.push(Item {
			action: Action::Disasm(chord),
			group:  "Disassembler".into(),
			icon:   Icon::Cpu.any(),
			label:  chord.label().into_owned(),
			sub:    String::new(),
			keys:   super::keymap::shown_caps(&action),
			danger: chord.is_danger(),
		});
	}
	// The plugins' commands, each under its plugin's group.
	for (n, row) in app.palette.plugin_rows.iter().enumerate() {
		let action = super::keymap::Action::Plugin(row.action.as_str().into());
		out.push(Item {
			action: Action::PluginCommand(n),
			group:  row.group.clone().into(),
			icon:   tern_surface::icons::resolve(&row.icon).unwrap_or_else(|| Icon::Puzzle.any()),
			label:  row.title.clone(),
			sub:    String::new(),
			keys:   super::keymap::shown_caps(&action),
			danger: false,
		});
	}
	// The focused plugin pane's labelled actions, with the keys they take
	// there.
	for (n, scoped) in app.palette.scoped.iter().enumerate() {
		out.push(Item {
			action: Action::Scoped(n),
			group:  if scoped.category.is_empty() {
				"Plugins".into()
			} else {
				scoped.category.clone().into()
			},
			icon:   Icon::Puzzle.any(),
			label:  scoped.label.clone(),
			sub:    String::new(),
			keys:   super::keymap::caps(std::slice::from_ref(&scoped.chord)),
			danger: false,
		});
	}
	out.extend(block_items(app));
	#[cfg(desktop)]
	out.extend(agent_items(app));
	let shared_name = s.shared_name_tab(s.space).is_some();
	for command in Command::ALL.into_iter().filter(|c| c.available(app)) {
		if shared_name && command == Command::RenameSession {
			continue;
		}
		let sub = match command {
			Command::Theme => s
				.themes
				.get(s.theme(app.dark_slot()))
				.map_or_default(|t| t.title.clone()),
			Command::ToggleAppearance => {
				let shown = if app.dark_slot() {
					ThemePref::Dark
				} else {
					ThemePref::Light
				};
				shown.localized_label().into_owned()
			},
			Command::CopyOnSelect => (if s.settings.copy_on_select {
				stencil_i18n::tr!("core.palette.on")
			} else {
				stencil_i18n::tr!("core.palette.off")
			})
			.into_owned(),
			Command::NativeSurfaces => (if s.settings.native_surfaces {
				stencil_i18n::tr!("core.palette.on")
			} else {
				stencil_i18n::tr!("core.palette.off")
			})
			.into_owned(),
			Command::SurfaceHeadings(None) if s.settings.surface_headings.is_none() => {
				stencil_i18n::tr!(
					"core.palette.current_value1",
					value1 = stencil_i18n::Arg::display(&(s.settings.headings().localized_label()))
				)
			},
			Command::SurfaceHeadings(None) => crate::settings::Headings::of(s.settings.surface_chat)
				.localized_label()
				.into_owned(),
			Command::SurfaceHeadings(h) if h == s.settings.surface_headings => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::SurfaceMdColors(None) if s.settings.surface_md_colors.is_none() => {
				stencil_i18n::tr!(
					"core.palette.current_value1",
					value1 = stencil_i18n::Arg::display(&(s.settings.md_colors().localized_label()))
				)
			},
			Command::SurfaceMdColors(None) => {
				crate::settings::MarkdownColors::of(s.settings.surface_chat)
					.localized_label()
					.into_owned()
			},
			Command::SurfaceMdColors(c) if c == s.settings.surface_md_colors => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::SurfaceDiffs => s.settings.surface_diffs.localized_label().into_owned(),
			Command::ComposerText => s.settings.composer_text.localized_label().into_owned(),
			Command::NativePrompt => (if s.settings.native_prompt {
				stencil_i18n::tr!("core.palette.on_new_blocks")
			} else {
				stencil_i18n::tr!("core.palette.off_new_blocks")
			})
			.into_owned(),
			Command::PromptStyle => {
				crate::settings::localized_prompt_style_label(s.settings.prompt_style).into_owned()
			},
			Command::PromptPart(part) => part
				.current(&s.settings.prompt_config().resolve())
				.title()
				.into_owned(),
			Command::PromptCollapse => (if s.settings.prompt_parts.collapse {
				stencil_i18n::tr!("core.palette.on")
			} else {
				stencil_i18n::tr!("core.palette.off")
			})
			.into_owned(),
			Command::PromptSegments => match &s.settings.prompt_parts.layout {
				None => stencil_i18n::tr!("core.palette.the_style_s").into_owned(),
				Some(layout) => stencil_i18n::tr!(
					"core.palette.segment_count",
					count = layout.left.len() + layout.right.len()
				),
			},
			Command::NextLayout => s.settings.layout.localized_label().into_owned(),
			Command::Layout(layout) if layout == s.settings.layout => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::Chat(chat) if chat == s.settings.surface_chat => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::FoldWork => (if s.settings.surface_fold_work {
				stencil_i18n::tr!("core.palette.on")
			} else {
				stencil_i18n::tr!("core.palette.off")
			})
			.into_owned(),
			Command::FoldThinking => (if s.settings.surface_fold_thinking {
				stencil_i18n::tr!("core.palette.on")
			} else {
				stencil_i18n::tr!("core.palette.off")
			})
			.into_owned(),
			Command::FontUp | Command::FontDown | Command::FontReset => {
				format!("{}px", s.settings.font_size)
			},
			Command::ShowPreviousTab => s.previous_tab().map_or_default(|i| s.tab_title(&s.tabs[i])),
			Command::ReopenClosedTab => s.closed_tabs().next().map_or_default(|c| c.title.clone()),
			Command::SwitchHost => s
				.host(s.current_host())
				.filter(|h| s.named(h))
				.map_or_default(|h| h.name.clone()),
			Command::Tabs(tabs) if tabs == s.settings.tabs => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::GroupTabs(by) if by == s.settings.tab_grouping => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::SortTabs(by) if by == s.settings.tab_sorting => {
				stencil_i18n::tr!("core.palette.current").into_owned()
			},
			Command::InterfaceStyle => format!(
				"{} · {} · {}",
				s.settings.layout.localized_label(),
				s.settings.material.localized_label(),
				s.settings.density.localized_label()
			),
			#[cfg(desktop)]
			Command::CheckForUpdates => crate::this_build(),
			#[cfg(desktop)]
			Command::InstallOmp | Command::CheckOmpUpdates | Command::StopManagingOmp => {
				super::managed::summary(app, &crate::managed::OMP)
			},
			#[cfg(desktop)]
			Command::InstallOvnfs | Command::CheckOvnfsUpdates | Command::StopManagingOvnfs => {
				super::managed::summary(app, &crate::managed::OVNFS)
			},
			#[cfg(desktop)]
			Command::InstallAbkit | Command::CheckAbkitUpdates | Command::StopManagingAbkit => {
				super::managed::summary(app, &crate::managed::ABKIT)
			},
			#[cfg(desktop)]
			Command::RestartToUpdate => {
				super::update::pending(app).map_or_default(crate::update::Release::label)
			},
			#[cfg(desktop)]
			Command::GoBackToPreviousVersion => {
				super::update::way_back(app).map_or_default(crate::update::Release::label)
			},
			_ => String::new(),
		};
		out.push(Item {
			action: Action::Run(command),
			group: "Commands".into(),
			icon: if command.current(app) {
				Icon::Check.any()
			} else {
				command.icon().any()
			},
			label: match command {
				Command::Files => super::files::toggle_label(super::files::is_open(app)),
				Command::AgentInspector => super::inspector_dock::toggle_label(app),
				Command::Sidebar if super::sidebar::hidden(app) == Some(true) => {
					stencil_i18n::tr!("core.palette.show_sidebar")
				},
				Command::Sidebar => stencil_i18n::tr!("core.palette.hide_sidebar"),
				Command::WidgetBar if super::widgets::hidden(app) == Some(true) => {
					stencil_i18n::tr!("core.palette.show_widget_bar")
				},
				Command::WidgetBar => stencil_i18n::tr!("core.palette.hide_widget_bar"),
				Command::Rename if shared_name => Command::RenameSession.label_in(app),
				_ => command.label_in(app),
			}
			.into_owned(),
			sub,
			keys: command.keys(),
			danger: command.danger(),
		});
	}
	out
}

/// "New <title> block" for every block type the current host's plugins offer
/// ([`crate::session::Session::block_offers`]), remembered for the choice.
fn block_items(app: &Tern) -> Vec<Item> {
	let mut kinds = Vec::new();
	let mut out = Vec::new();
	for offer in app.session.block_offers() {
		out.push(Item {
			action: Action::PluginBlock(kinds.len()),
			group:  "Plugins".into(),
			icon:   offer.icon,
			label:  stencil_i18n::tr!(
				"core.palette.new_value1_block",
				value1 = stencil_i18n::Arg::display(&offer.title)
			),
			sub:    offer.plugin.to_owned(),
			keys:   Vec::new(),
			danger: false,
		});
		kinds.push(offer.kind);
	}
	app.palette.plugin_blocks.replace(kinds);
	out
}

/// "New <name> block" for every agent that can start now: omp while it is
/// installed, then each available ACP agent. The one agent blocks run
/// (New agent block) shows its chord. Their commands are remembered for
/// the choice.
#[cfg(desktop)]
fn agent_items(app: &Tern) -> Vec<Item> {
	let agents = &app.session.agents;
	let omp = agents
		.omp()
		.then(|| ("omp", "omp", String::new(), String::from(crate::settings::DEFAULT_AGENT)));
	let acp = agents.list().iter().filter(|a| a.available).map(|agent| {
		let version = agent.version.clone().unwrap_or_default();
		(&*agent.id, &*agent.name, version, crate::agents::acp_command(&agent.id))
	});
	let default = app.session.settings.agent_command.trim();
	let mut commands = Vec::new();
	let mut out = Vec::new();
	for (id, name, version, command) in omp.into_iter().chain(acp) {
		out.push(Item {
			action: Action::AgentBlock(commands.len()),
			group:  "Agents".into(),
			icon:   crate::program::Program::named(id).icon().any(),
			label:  stencil_i18n::tr!("core.palette.new_name_block", name = name),
			sub:    version,
			keys:   if command == default {
				Command::NewAgentBlock.keys()
			} else {
				Vec::new()
			},
			danger: false,
		});
		commands.push(command);
	}
	app.palette.agent_blocks.replace(commands);
	out
}

/// The git rows of the scope ([`super::git::palette::rows`]), remembered
/// for the render and the choice.
fn git_items(app: &Tern, query: &str) -> Vec<Item> {
	let sections = super::git::palette::rows(app, app.palette.scope, query);
	let mut listed = super::git::palette::Listed::default();
	let mut out = Vec::new();
	for section in sections {
		listed.more.push((section.group, section.more));
		for hit in section.hits {
			let item = &hit.item;
			out.push(Item {
				action: Action::Git(listed.hits.len()),
				group:  git_group_key(section.group).into(),
				icon:   item.icon().any(),
				label:  item.label.clone(),
				sub:    item.sub.clone().unwrap_or_default(),
				keys:   super::git::palette::keys(&item.hint),
				danger: item.danger,
			});
			listed.hits.push(hit);
		}
	}
	app.palette.git.replace(listed);
	out
}

/// Lists a new query or scope from its top, the first row selected.
fn relist(app: &mut Tern) {
	if let Some(list) = app.palette.handle.and_then(|handle| handle.list(&app.ui)) {
		list.clear_selection(&mut app.ui);
		// From the top before the rows near the scrollport mount.
		app.ui.set_scroll(list.root, 0.0, 0.0);
	}
	render(app);
}

/// Produces pre-ranked rows, including query-dependent file and git results.
fn ranked(app: &Tern, query: &str) -> Vec<Ranked> {
	if app.palette.scope == Scope::Files {
		return ranked_files(app, query);
	}
	let by_id: Vec<Action> = Place::named(&app.session, query)
		.map(Action::from)
		.collect();
	let mut hits: Vec<Ranked> = items(app, query)
		.into_iter()
		.enumerate()
		.filter_map(|(i, item)| {
			// The create and open rows stand for the query itself: always
			// listed, never highlighted.
			if matches!(item.action, Action::CreateSpace | Action::OpenUrl(_)) {
				return Some((item, Vec::new(), 0.0, i));
			}
			// The query is this pane's or tab's id: the exact match leads.
			if by_id.contains(&item.action) {
				return Some((item, Vec::new(), ID_SCORE, i));
			}
			// An explicit path's Open rows stand for the query itself.
			if matches!(item.action, Action::OpenFile(..)) {
				return Some((item, Vec::new(), 0.0, i));
			}
			// Search rows keep their order (file by file, line by line) and
			// mark the search's matches.
			if let Action::Hit(n) = item.action {
				let marks = app
					.palette
					.hit_marks
					.borrow()
					.get(n)
					.map_or_default(|h| h.matches.clone());
				return Some((item, marks, 0.0, i));
			}
			if let Action::WorkspaceSym(_) = item.action {
				let marks = fuzzy(query, &item.label).map_or_default(|m| m.hits);
				return Some((item, marks, (1000usize.saturating_sub(i)) as f64, i));
			}
			// The manual's rows keep the book's order, or its search's.
			if let Action::Manual(..) = item.action {
				let marks = word_marks(query, &item.label);
				return Some((item, marks, (1000usize.saturating_sub(i)) as f64, i));
			}
			// Git rows were ranked by their own source (keywords, sub
			// lines, commit subjects).
			if let Action::Git(n) = item.action {
				let (score, marks) = app
					.palette
					.git
					.borrow()
					.hits
					.get(n)
					.map_or_default(|h| (h.score, h.marks.clone()));
				return Some((item, marks, score, i));
			}
			// Pane titles run long (an agent's task, a command line): a
			// scattered subsequence of one is noise. Its tab's name and the
			// place its row shows count too, each on its own, unmarked.
			if let Action::Pane(id) = item.action {
				let s = &app.session;
				let name = s.tab_of(id).and_then(|i| s.tabs[i].name.as_deref());
				let place = s
					.pane(id)
					.filter(|_| !s.is_pip(id))
					.map(|p| s.place(p).label);
				let title = long_match(query, &item.label);
				let score = [(name, Field::Tab), (place.as_deref(), Field::Place)]
					.into_iter()
					.filter_map(|(text, field)| Some(rate(&long_match(query, text?)?, text?, field)))
					.chain(title.as_ref().map(|m| rate(m, &item.label, Field::Label)))
					.reduce(f64::max)?;
				return Some((item, title.map_or_default(|m| m.hits), score, i));
			}
			// A command is found by its keywords ("docs") too, unmarked.
			let (score, marks) = if let Action::Run(command) = item.action {
				let english = command.english_label();
				let aliases = command.aliases();
				let words = std::iter::once(&*english).chain(aliases.iter().map(String::as_str));
				rate_row(query, &item.label, words.map(|word| (word, Field::Keyword)))?
			} else {
				rate_row(query, &item.label, [])?
			};
			Some((item, marks, score, i))
		})
		.map(|(item, label, score, order)| {
			(item, Highlights { label, detail: Vec::new() }, score, order)
		})
		.collect();
	// Rows standing for the query itself lead. The rest go best group first,
	// with these ranks breaking ties or ordering an empty query. The Panes
	// scope's groups are session names and keep the switcher's order instead.
	let named = !matches!(app.palette.scope, Scope::Panes | Scope::Running);
	let pinned = |g: &str| !(named && g == "Open");
	let group_rank = |g: &str| match g {
		_ if !named => 4,
		"Panes" => 0,
		"Sessions" => 1,
		"Create" => 2,
		"Recently closed" => 3,
		_ => 4,
	};
	// The git groups lead the commands without a query.
	let group_order = |g: &str| match g {
		_ if !named => 4,
		"Diff" => 0,
		"Git" => 1,
		"Branches" => 2,
		"Commits" => 3,
		_ => 4,
	};
	let mut best: Vec<(Cow<'static, str>, f64)> = Vec::new();
	if !query.is_empty() {
		for (item, _, score, _) in &hits {
			match best.iter_mut().find(|(g, _)| *g == item.group) {
				Some((_, top)) => *top = top.max(*score),
				None => best.push((item.group.clone(), *score)),
			}
		}
	}
	let best_of = |g: &str| {
		best
			.iter()
			.find(|(x, _)| x == g)
			.map_or_default(|(_, s)| *s)
	};
	// Groups tied on all of that keep their rows together, in listing
	// order (the Panes scope's sessions).
	let mut first: Vec<(Cow<'static, str>, usize)> = Vec::new();
	for (item, _, _, i) in &hits {
		if !first.iter().any(|(g, _)| *g == item.group) {
			first.push((item.group.clone(), *i));
		}
	}
	let first_of = |g: &str| {
		first
			.iter()
			.find(|(x, _)| x == g)
			.map_or(usize::MAX, |(_, i)| *i)
	};
	hits.sort_by(|a, b| {
		pinned(&a.0.group)
			.cmp(&pinned(&b.0.group))
			.then(best_of(&b.0.group).total_cmp(&best_of(&a.0.group)))
			.then(group_rank(&a.0.group).cmp(&group_rank(&b.0.group)))
			.then(group_order(&a.0.group).cmp(&group_order(&b.0.group)))
			.then(first_of(&a.0.group).cmp(&first_of(&b.0.group)))
			.then(b.2.total_cmp(&a.2))
			.then(a.3.cmp(&b.3))
	});
	hits
}

/// A row the phone's search pill lists ([`super::phone_search`]): one of the
/// palette's own, ranked as the palette ranks them.
pub struct Found {
	/// What choosing it does.
	action:                  Action,
	/// The group it lists under.
	pub group:               String,
	/// Its icon.
	pub icon:                stencil_icons::AnyIcon,
	/// Its label.
	pub label:               String,
	/// The dim detail after it.
	pub sub:                 String,
	/// The label's matched characters.
	pub marks:               Vec<usize>,
	/// The detail's matched characters.
	pub(super) detail_marks: Vec<usize>,
	/// Whether this file is listed under Recent.
	pub(super) recent:       bool,
}

impl Found {
	/// The history entry this row can forget.
	pub(super) fn recent_file(&self, app: &Tern) -> Option<FileRef> {
		let Action::OpenFile(n, _) = self.action else {
			return None;
		};
		self
			.recent
			.then(|| app.palette.targets.borrow()[n].0.clone())
	}

	/// The palette's stable identity for this result, before phone-specific
	/// renaming.
	pub(super) fn key(&self, app: &Tern) -> u64 {
		entry_key(app, self.action, &self.group, &self.label)
	}

	/// The command it runs, if it runs one.
	pub const fn command(&self) -> Option<Command> {
		match self.action {
			Action::Run(command) => Some(command),
			_ => None,
		}
	}

	/// Whether it goes to a pane, a tab or a session.
	pub const fn is_place(&self) -> bool {
		matches!(
			self.action,
			Action::Pane(_) | Action::Tab(_) | Action::Space(_) | Action::CreateSpace
		)
	}

	/// Whether it is a git row (the focused repository's).
	pub const fn is_git(&self) -> bool {
		matches!(self.action, Action::Git(_))
	}
}

/// Readies the palette's rows for a search outside it (the phone's search
/// pill): the focused repository's git rows and the plugins' commands.
pub fn prepare(app: &mut Tern) {
	app.hosts.pick = super::hosts::Pick::default();
	super::git::palette::prepare(app);
	let block = crate::plugins::focused_block(app).map(str::to_owned);
	app.palette.plugin_rows = crate::plugins::palette_commands(app, block.as_deref());
	app.palette.plugins_at = Some(versions(app));
}

/// What `query` finds in `scope` for the phone's search pill: the
/// palette's rows, ranked as it ranks them (the Files scope walks the
/// focused pane's directory, its finds arriving as [`files_found`] grows).
pub fn find(app: &mut Tern, scope: Scope, query: &str) -> Vec<Found> {
	if scope == Scope::Files {
		start_walk(app);
	}
	app.palette.scope = scope;
	ranked(app, query.trim())
		.into_iter()
		.map(|(item, marks, ..)| Found {
			action:       item.action,
			recent:       scope == Scope::Files && item.group == "Recent",
			group:        shown_group(scope, item.action, item.group),
			icon:         item.icon,
			label:        item.label,
			sub:          item.sub,
			marks:        marks.label,
			detail_marks: marks.detail,
		})
		.collect()
}

/// How many files the Files scope's walk found so far.
pub const fn files_found(app: &Tern) -> usize {
	app.palette.entries.len()
}

/// Runs `found` as choosing its palette row would, `query` standing for
/// the palette's (a row creating a session or opening an address takes
/// it).
pub fn run_found(app: &mut Tern, found: &Found, query: &str) {
	let input = app.palette.controller().input;
	app.ui.set_input_value(input, query);
	choose_action(app, found.action, None);
}

/// Refreshes the source without changing the scroll position.
fn render(app: &mut Tern) {
	sync_plugin_rows(app);
	app.palette.stale = false;
	if let Some(handle) = app.palette.handle {
		let query = app
			.ui
			.input_value(app.palette.controller().input)
			.to_owned();
		prepare_source(app, &query);
		handle.relist(&mut app.ui);
	}
}

/// Draws the trailing control for a group heading, if it has one.
fn group_heading(doc: &mut Document, head: NodeId, group: &str, groups: &[(String, GroupTail)]) {
	let extra = groups
		.iter()
		.find(|(name, _)| name == group)
		.map(|(_, tail)| tail);
	let more = match extra {
		Some(&GroupTail::More(count, scope)) => {
			Some((stencil_i18n::tr!("core.palette.count_more", count = count), scope))
		},
		_ => None,
	};
	let label = doc.children(head)[0];
	ui!(patch doc, head =>
		<div class="ck-group" class:tn-pl-head={extra.is_some()}>
			{label}
			if let Some((more, scope)) = more {
				if let Some(scope) = scope {
					<button class="tn-pl-more link"
						title={stencil_i18n::tr!("core.palette.show_all_value1", value1 = stencil_i18n::Arg::display(&group.to_lowercase()))}
						on:click={move |doc, ev| {
							ev.stop();
							doc.emit(ev.current, PaletteAct::Scope(scope));
						}}>
						{more}<i:chev-r/>
					</button>
				} else {
					<span class="tn-pl-more">{more}</span>
				}
			} else if matches!(extra, Some(GroupTail::ClearRecent)) {
				<button class="tn-pl-more link tn-pl-clear-recent" type="button"
					on:pointerdown={|_, ev| ev.keep_focus()}
					on:click={move |doc, ev| {
						ev.stop();
						doc.emit(ev.current, PaletteAct::ClearRecent);
					}}>
					{stencil_i18n::tr!("core.palette.clear_recent")}
				</button>
			}
		</div>
	);
}

/// Draws listed row `view`'s app data into the kit's option `root` as it
/// mounts (the list mounts the rows near its scrollport, and others as they
/// scroll in; a changed [`Dress`] rebuilds the option and draws it again).
/// What only the app can do goes to it as a [`PaletteAct`].
fn dress(doc: &mut Document, root: NodeId, view: &RowView) {
	let children = doc.children(root);
	let label_node = children
		.iter()
		.copied()
		.find(|&node| doc.has_class(node, "ck-label"));
	let sub = children
		.iter()
		.copied()
		.find(|&node| doc.has_class(node, "ck-sub"));
	if let (Dress::Code(tokens), Some(label_node)) = (&view.dress, label_node) {
		code_label(doc, label_node, &view.label, &view.marks, tokens);
	}
	if let (Some(label_node), Some(sub)) = (label_node, sub) {
		doc.append(label_node, sub);
	}
	match &view.dress {
		Dress::Plain | Dress::Code(_) => {},
		Dress::File { detail_marks, recent } => {
			if let Some(sub) = sub.filter(|_| !detail_marks.is_empty()) {
				doc.set_text(sub, "");
				stencil_kit::mark_hits(doc, sub, &view.detail, detail_marks);
			}
			if let Some(file) = recent {
				recent_button(doc, root, file.clone());
			}
		},
		Dress::Pane { deck, alert } => {
			let Some(ic) = doc.children(root).first().copied() else {
				return;
			};
			doc.add_class(ic, "deck");
			doc.remove_attr(ic, "hidden");
			super::deck::mount(doc, ic, deck, None);
			if *alert && let Some(label) = doc.children(root).get(1).copied() {
				let words = stencil_i18n::tr!("core.palette.needs_attention");
				ui!(retain doc, label =>
					<span class="tn-pl-dot" role="img" aria-label={words.as_ref()} title={words.as_ref()}/>
				);
			}
		},
		Dress::Git(git) => {
			if let (Some((name, email)), Some(tile)) =
				(&git.avatar, doc.children(root).first().copied())
			{
				// The option is attached to the list (and so reaches the
				// palette's receiver) once the layout that pulled it is done.
				let act = PaletteAct::Avatar { tile, name: name.clone(), email: email.clone() };
				doc.after_layout(tile, move |doc| {
					doc.emit(tile, act);
				});
			}
			if let Some(hint) = &git.hint {
				ui!(retain doc, root => <span class="ck-hint">{hint.as_str()}</span>);
			}
		},
		Dress::Space { id, color, marks } => {
			super::tabbar::color(doc, root, *color);
			if let Some(label_node) = label_node {
				if color.is_some() {
					let dot = doc.create(Tag::Span);
					doc.add_class(dot, "tn-tc");
					doc.set_attr(dot, "aria-hidden", "true");
					let first = doc.children(label_node).first().copied();
					doc.insert_before(label_node, dot, first);
				}
				space_state(doc, label_node, *marks);
			}
			space_buttons(doc, root, *id, &view.label);
		},
		Dress::Host { id, disconnects } => {
			if *disconnects {
				host_buttons(doc, root, *id, &view.label);
			}
		},
	}
}

/// Draws a search hit's `label` into its `.ck-label` `node` in place of
/// the kit's text: each match in a `<mark>` as the kit marks them, the text
/// between in its `tokens`' `.tk-*` classes.
fn code_label(
	doc: &mut Document,
	node: NodeId,
	label: &str,
	marks: &[usize],
	tokens: &[(Token, Range<usize>)],
) {
	/// What a char of the label is drawn as.
	#[derive(Clone, Copy, PartialEq, Eq)]
	enum Ink {
		Plain,
		Mark,
		Token(Token),
	}
	for child in doc.children(node).to_vec() {
		doc.remove(child);
	}
	let mut marks = marks.iter().copied().peekable();
	let mut tokens = tokens.iter().peekable();
	// Where each run of one ink starts.
	let mut runs: Vec<(Ink, usize)> = Vec::new();
	for (i, (at, _)) in label.char_indices().enumerate() {
		while tokens.next_if(|(_, r)| r.end <= at).is_some() {}
		let ink = if marks.next_if_eq(&i).is_some() {
			Ink::Mark
		} else {
			tokens
				.peek()
				.filter(|(_, r)| r.start <= at)
				.map_or(Ink::Plain, |(token, _)| Ink::Token(*token))
		};
		if runs.last().is_none_or(|&(last, _)| last != ink) {
			runs.push((ink, at));
		}
	}
	for (k, &(ink, from)) in runs.iter().enumerate() {
		let to = runs.get(k + 1).map_or(label.len(), |&(_, at)| at);
		let text = &label[from..to];
		let run = match ink {
			Ink::Plain => {
				doc.append_text(node, text);
				continue;
			},
			Ink::Mark => doc.create(Tag::Mark),
			Ink::Token(token) => {
				let span = doc.create(Tag::Span);
				doc.add_class(span, token.class());
				span
			},
		};
		doc.append_text(run, text);
		doc.append(node, run);
	}
}

/// How many of session `id`'s panes wait on you, failed or work. Parked
/// panes count with the session whose deck holds them.
fn space_marks(app: &Tern, id: u64) -> [usize; 3] {
	use super::deck::Mark;
	let s = &app.session;
	let mut counts = [0usize; 3];
	let tabs = s.space_tabs(id).into_iter().flat_map(|i| {
		s.tabs[i]
			.blocks()
			.into_iter()
			.chain(s.tabs[i].terminal_glimpse)
	});
	let parked = s.park_of(id).into_iter().flat_map(|park| park.cards());
	for mark in tabs
		.chain(parked)
		.filter_map(|pane| s.pane(pane))
		.filter_map(Mark::of)
	{
		match mark {
			Mark::Waiting => counts[0] += 1,
			Mark::Failed => counts[1] += 1,
			Mark::Working => counts[2] += 1,
			Mark::Done | Mark::Bell => {},
		}
	}
	counts
}

/// What a session's panes are up to ([`space_marks`]), after its name in
/// its row `label`: each a badge's shape with its words, so the switcher
/// says which session to go to.
fn space_state(doc: &mut Document, label: NodeId, counts: [usize; 3]) {
	use super::deck::Mark;
	let chips = [
		(
			Mark::Waiting,
			counts[0],
			stencil_i18n::tr!("core.palette.state_waiting", count = counts[0]),
		),
		(Mark::Failed, counts[1], stencil_i18n::tr!("core.palette.state_failed", count = counts[1])),
		(
			Mark::Working,
			counts[2],
			stencil_i18n::tr!("core.palette.state_working", count = counts[2]),
		),
	];
	for (mark, n, words) in chips {
		if n > 0 {
			let chip = doc.create(Tag::Span);
			doc.append(label, chip);
			ui!(patch doc, chip =>
				<span class="tn-st tn-pl-st" data-st={mark.key()}><span class="tn-sh"/>{words}</span>
			);
		}
	}
}

/// Row buttons keep focus in the query and never choose the underlying row.
fn space_buttons(doc: &mut Document, root: NodeId, id: u64, name: &str) {
	let rename = stencil_i18n::tr!(
		"core.palette.rename_session_value1",
		value1 = stencil_i18n::Arg::display(&(super::keymap::chord_label(RENAME)))
	);
	let start_folder = Command::SetSessionStartFolder.label();
	let close = format!("{}  {}", Command::CloseSession.label(), super::keymap::chord_label(CLOSE));
	ui!(retain doc, root =>
		<span class="tn-pl-acts" on:pointerdown={|_, ev| ev.keep_focus()}>
			<button class="icon-btn" title={rename}
				aria-label={stencil_i18n::tr!("core.palette.rename_name", name = name)}
				on:click={move |doc, ev| {
					ev.stop();
					doc.emit(ev.current, PaletteAct::Rename(id, root));
				}}><i:pen/></button>
			<button class="icon-btn cmdk-start-folder" title={start_folder.as_ref()}
				aria-label={start_folder.as_ref()}
				on:click={move |doc, ev| {
					ev.stop();
					doc.emit(ev.current, PaletteAct::EditStartFolder(id, root));
				}}><i:folder-open/></button>
			<button class="icon-btn danger" title={close}
				aria-label={stencil_i18n::tr!("core.palette.close_name", name = name)}
				on:click={move |doc, ev| {
					ev.stop();
					doc.emit(ev.current, PaletteAct::CloseSpace(id));
				}}><i:x/></button>
		</span>
	);
}

/// Whether host `id`'s row offers Disconnect beside what choosing it does:
/// a remote host's in the host switcher (the other picks' rows act on the
/// host themselves).
fn disconnects(app: &Tern, id: crate::session::hosts::HostId) -> bool {
	app.hosts.pick == super::hosts::Pick::Switch
		&& app.session.host(id).is_some_and(|h| !h.is_local())
}

/// Remote host `id`'s Disconnect button at the end of its row `root` in
/// the host switcher, shown and pressed as a session row's buttons are
/// ([`space_buttons`]): the palette stays open on the hosts left.
fn host_buttons(doc: &mut Document, root: NodeId, id: crate::session::hosts::HostId, name: &str) {
	let title = stencil_i18n::tr!(
		"core.palette.disconnect_value1",
		value1 = stencil_i18n::Arg::display(&(super::keymap::chord_label(CLOSE)))
	);
	ui!(retain doc, root =>
		<span class="tn-pl-acts" on:pointerdown={|_, ev| ev.keep_focus()}>
			<button class="icon-btn danger" title={title}
				aria-label={stencil_i18n::tr!("core.palette.disconnect_name", name = name)}
				on:click={move |doc, ev| {
					ev.stop();
					doc.emit(ev.current, PaletteAct::Disconnect(id));
				}}><i:x/></button>
		</span>
	);
}

/// Removes a Recent row without opening it or leaving the query.
fn recent_button(doc: &mut Document, root: NodeId, file: FileRef) {
	let chord = super::keymap::chord_label(CLOSE);
	let title = stencil_i18n::tr!("core.palette.remove_from_recent_key", chord = chord.as_str());
	let name = file.name().to_owned();
	ui!(retain doc, root =>
		<span class="tn-pl-acts tn-pl-recent" on:pointerdown={|_, ev| ev.keep_focus()}>
			<button class="icon-btn tn-pl-forget-recent" type="button" title={title}
				aria-label={stencil_i18n::tr!("core.palette.remove_from_recent", name = name.as_str())}
				on:click={move |doc, ev| {
					ev.stop();
					doc.emit(ev.current, PaletteAct::ForgetRecent(file.clone()));
				}}><i:x/></button>
		</span>
	);
}

/// Opens the rename field for session `id` under its row `row`, the palette
/// staying open under it; ↵ or Esc there gives the keyboard back to the query
/// field, focused first for that.
fn rename_space(app: &mut Tern, id: u64, row: NodeId) {
	let input = app.palette.controller().input;
	app.ui.focus(input);
	super::menus::rename_session(app, id, row);
}

/// Keep the palette open and return focus to its query when the editor closes.
fn edit_space_start_folder(app: &mut Tern, id: u64, row: NodeId) {
	if is_open(app) && app.ui.is_attached(row) {
		let input = app.palette.controller().input;
		app.ui.focus(input);
		super::menus::edit_session_start_folder(app, id, row);
	}
}

/// Closes session `id` as Close session does ([`super::guard::close`]: a
/// locked one refuses, Confirm before closing may ask); the list follows.
fn close_space(app: &mut Tern, id: u64) {
	super::guard::close(app, super::guard::Target::Space(id));
}

/// Runs the selected row's keys: editing or closing a session, or
/// disconnecting a remote host. Returns whether the row handled the key.
fn row_key(doc: &mut Document, ev: &Event, handle: PaletteHandle, state: &PaletteKeyState) -> bool {
	let rename = presses(ev, RENAME);
	let edit_start_folder = presses(ev, EDIT_START_FOLDER);
	let close = presses(ev, CLOSE);
	if !rename && !edit_start_folder && !close {
		return false;
	}
	let Some(list) = handle.list(doc) else {
		return false;
	};
	let Some(index) = list.selected_source(doc) else {
		return false;
	};
	let rows = state.rows.borrow();
	match rows.get(index).map(|row| &row.dress) {
		Some(&Dress::Space { id, .. }) => {
			let Some((_, row)) = list.shown_nodes(doc).into_iter().find(|(i, _)| *i == index) else {
				return false;
			};
			crate::view::defer(doc, move |app| {
				if rename {
					rename_space(app, id, row);
				} else if edit_start_folder {
					edit_space_start_folder(app, id, row);
				} else {
					close_space(app, id);
				}
			});
			true
		},
		Some(&Dress::Host { id, disconnects: true }) if close => {
			crate::view::defer(doc, move |app| super::hosts::disconnect(app, id));
			true
		},
		Some(Dress::File { recent: Some(file), .. }) if close => {
			doc.emit(handle.root, PaletteAct::ForgetRecent(file.clone()));
			true
		},
		_ => false,
	}
}

/// Whether `ev` presses `spelled`, a chord as keybinds spell it.
fn presses(ev: &Event, spelled: &str) -> bool {
	let chord: Shortcut = spelled.parse().expect("palette chords parse");
	ev.key_press()
		.is_some_and(|press| Shortcut::pressed(&press).any(|s| s == chord))
}

/// Runs an app-specific source action with the requested file placement.
fn choose_action(app: &mut Tern, action: Action, how: Option<Where>) {
	if let Action::OpenFile(n, _) | Action::Hit(n) | Action::WorkspaceSym(n) = action {
		let split = matches!(action, Action::OpenFile(_, true));
		let Some((file, line, col)) = app.palette.targets.borrow().get(n).cloned() else {
			return;
		};
		let how = how.unwrap_or(if split { Where::Beside } else { Where::Default });
		let open = Open { file: file.clone(), line, col, how };
		super::file::open_from(app, open, crate::plugins::Origin::Palette);
		app.files.note_recent(&file);
		super::stage::focus_grid(app);
		return;
	}
	if let Action::DocSymbol(line, col) = action {
		if let Some(id) = app.session.focus_id() {
			super::file::goto(app, id, (line + 1).into(), Some(col + 1));
		}
		super::stage::focus_grid(app);
		return;
	}
	// A git row: a scope row lists that scope, the rest run on the
	// focused repository.
	if let Action::Git(n) = action {
		use super::git::palette::Action as Git;
		let Some(git) = app
			.palette
			.git
			.borrow()
			.hits
			.get(n)
			.map(|h| h.item.action.clone())
		else {
			return;
		};
		if let Git::Scope(scope) = git {
			set_scope(app, scope);
			return;
		}
		super::git::palette::choose(app, git);
		if app.ui.focused().is_none() {
			super::stage::focus_grid(app);
		}
		return;
	}
	let query = query(app).trim().to_owned();
	// Any row may change the session or tab, so focus is decided after it
	// settles.
	match action {
		Action::Space(id) => {
			app.session.switch_space(id);
			app.render();
		},
		Action::CreateSpace => {
			app.session.new_space(Some(query));
			app.render();
		},
		Action::Pane(id) => Place::Pane(id).go(app),
		Action::Tab(id) => Place::Tab(id).go(app),
		Action::Reopen(id) => {
			app.session.reopen_closed_tab(Some(id));
			app.render();
		},
		Action::Host(id) => super::hosts::pick(app, id),
		Action::SavedHost(n) => super::hosts::pick_saved(app, n),
		Action::OpenUrl(place) => {
			if let Some(url) = address(&query) {
				match place {
					UrlIn::Tab => {
						app.session.new_browser(&url, Where::Tab);
						app.render();
					},
					UrlIn::Split => super::browser::open(app, &url),
					UrlIn::Browser => app.system.open_url(url),
				}
			}
		},
		Action::Run(command) => command.run(app),
		Action::Sqlite(chord) => super::sqlite::run_chord(app, chord),
		Action::Notebook(chord) => super::notebook::run_chord(app, chord),
		Action::Board(chord) => super::board::run_chord(app, chord),
		Action::Canvas(chord) => super::canvas::run_chord(app, chord),
		Action::Disasm(chord) => super::disasm::run_chord(app, chord),
		Action::PluginCommand(n) => {
			if let Some(row) = app.palette.plugin_rows.get(n) {
				let action = row.action.clone();
				crate::plugins::run_action(app, &action);
			}
		},
		Action::Scoped(n) => {
			// Back where it was claimed first: it runs only while its owner
			// still claims it there.
			if let (Some(scoped), Some(focus)) =
				(app.palette.scoped.get(n).cloned(), app.palette.focus_scope)
			{
				super::stage::return_focus(app, Some(focus));
				scoped.run(&mut app.ui, focus);
			}
		},
		#[cfg(desktop)]
		Action::AgentBlock(n) => {
			let command = app.palette.agent_blocks.borrow().get(n).cloned();
			if let Some(command) = command {
				app.session.new_agent_block(command);
				app.render();
			}
		},
		Action::PluginBlock(n) => {
			let kind = app.palette.plugin_blocks.borrow().get(n).cloned();
			if let Some(kind) = kind {
				let host = app.session.current_host();
				app.session.new_plugin_block(
					host,
					&kind,
					Vec::new(),
					None,
					how.unwrap_or(Where::Default),
				);
				app.render();
			}
		},
		Action::Manual(page, line) => {
			#[cfg(desktop)]
			super::manual::open(app, Some(page), line, how.unwrap_or(Where::Default));
			#[cfg(not(desktop))]
			let _ = (page, line);
		},
		Action::OpenFile(..) | Action::Hit(_) | Action::DocSymbol(..) | Action::WorkspaceSym(_) => {},
		Action::Git(_) => {},
	}
	// Rows that opened another overlay already focused it.
	if app.ui.focused().is_none() {
		super::stage::focus_grid(app);
	}
}

/// The host and directory the focused pane is working in.
fn files_root(app: &Tern) -> Option<FileRef> {
	let pane = app.session.focused()?;
	// A note has no directory of its own, only the one it was opened from.
	if let Some(block) = pane.file().filter(|block| !block.is_note()) {
		return Some(FileRef { host: block.file.host, path: block.file.dir() });
	}
	let host = super::git::pane_host(app, pane).ok()?;
	(!pane.dir.path.is_empty()).then(|| FileRef { host, path: pane.dir.path.clone() })
}

/// Starts the Files walk when its host or directory changed.
fn start_walk(app: &mut Tern) {
	let root = files_root(app);
	if app.palette.walk.as_ref().map(|walk| &walk.asked) == root.as_ref() {
		return;
	}
	app.palette.entries.clear();
	app.palette.walk = root.and_then(|asked| {
		let source = if crate::session::hosts::on_this_machine(asked.host) {
			crate::browse::Source::Local
		} else {
			crate::browse::Source::Remote(app.session.files_client(asked.host)?)
		};
		let listing = source.walk(&asked.path, false, app.service_wake(Capability::Palette));
		Some(FileWalk { asked, resolved: None, listing })
	});
}

/// Takes what the Files scope's walk found since; re-lists when it grew.
pub fn poll(app: &mut Tern) {
	let Some(walk) = app.palette.walk.as_mut() else {
		return;
	};
	let (entries, _) = walk.listing.drain();
	let root_changed = walk.resolved.is_none() && {
		walk.resolved = walk.listing.root();
		walk.resolved.is_some()
	};
	if entries.is_empty() && !root_changed {
		return;
	}
	app.palette
		.entries
		.extend(entries.into_iter().filter(|e| !e.dir));
	if app.palette.scope == Scope::Files {
		if is_open(app) {
			refresh(app);
		}
		if root_changed {
			super::phone_search::relist(app);
		}
	}
}

/// Clears the current host and directory's history, even entries filtered out
/// by the query.
pub(super) fn clear_recent(app: &mut Tern) {
	if let Some(walk) = &app.palette.walk {
		let root = FileRef { host: walk.asked.host, path: walk.root().to_path_buf() };
		app.files.clear_recent(&root);
	}
}

/// The match that ranks a file: the filename counts more than the path.
#[derive(Default)]
struct FileMatch {
	score: f64,
	hits:  Vec<usize>,
	field: Option<Field>,
}

fn file_match(query: &str, name: &str, path: &str) -> Option<FileMatch> {
	if query.is_empty() {
		return Some(FileMatch::default());
	}
	let found = |text, field| {
		let m = fuzzy(query, text).filter(|m| m.score > 0.0)?;
		Some(FileMatch { score: rate(&m, text, field), hits: m.hits, field: Some(field) })
	};
	let leaf = found(name, Field::Label);
	if name == path || leaf.as_ref().is_some_and(|m| m.score >= FIT) {
		return leaf;
	}
	let full = found(path, Field::Detail);
	match (leaf, full) {
		(Some(leaf), Some(full)) if full.score > leaf.score => Some(full),
		(Some(leaf), _) => Some(leaf),
		(None, full) => full,
	}
}

impl FileMatch {
	/// Projects the winning match onto the filename and directory text.
	fn marks(self, detail: &str) -> Highlights {
		let mut hits = self.hits;
		if !matches!(self.field, Some(Field::Detail)) {
			return Highlights { label: hits, detail: Vec::new() };
		}
		let n = detail.chars().count();
		let mut label = hits.split_off(hits.partition_point(|&i| i < n));
		for i in &mut label {
			*i -= n;
		}
		Highlights { label, detail: hits }
	}
}

/// The Files scope's rows: scoped recents, then the walk's best matches.
/// An explicit path is an open request, not a fuzzy search.
fn ranked_files(app: &Tern, query: &str) -> Vec<Ranked> {
	let (q, line, col) = stencil_editor::file::split_position(query);
	if explicit_path(q) {
		return path_items(app, query)
			.into_iter()
			.enumerate()
			.map(|(i, item)| (item, Highlights::default(), 0.0, i))
			.collect();
	}
	let Some(walk) = &app.palette.walk else {
		set_targets(app, Vec::new());
		return Vec::new();
	};
	let root = walk.root();
	let host = walk.asked.host;
	let mut rows = Vec::new();
	let mut targets = Vec::new();
	let add = |rows: &mut Vec<Ranked>,
	           targets: &mut Vec<FileTarget>,
	           group,
	           file: FileRef,
	           rel: &str,
	           matched: FileMatch| {
		let (prefix, name) = rel.split_at(rel.rfind('/').map_or(0, |i| i + 1));
		let score = matched.score;
		let n = targets.len();
		let item = Item {
			action: Action::OpenFile(n, false),
			group:  Cow::Borrowed(group),
			icon:   file.icon().any(),
			label:  name.to_owned(),
			sub:    prefix.to_owned(),
			keys:   Vec::new(),
			danger: false,
		};
		targets.push((file, line, col));
		rows.push((item, matched.marks(prefix), score, n));
	};
	for file in app.files.recent().iter().filter(|f| f.host == host) {
		let Some(rel) = crate::pathlink::below(&file.path, root).filter(|path| !path.is_empty())
		else {
			continue;
		};
		let rel = rel.to_string_lossy();
		let rel = if rel.contains('\\')
			&& file
				.path
				.to_str()
				.and_then(crate::pathlink::windows_absolute)
				.is_some()
		{
			Cow::Owned(rel.replace('\\', "/"))
		} else {
			rel
		};
		let name = rel.rsplit('/').next().unwrap_or(&rel);
		if let Some(matched) = file_match(q, name, &rel) {
			add(&mut rows, &mut targets, "Recent", file.clone(), &rel, matched);
		}
	}
	let recents = targets.len();
	let mut append = |entry: &crate::browse::Entry, matched| {
		let path = entry.under(root);
		if !targets[..recents]
			.iter()
			.any(|(file, ..)| crate::pathlink::below(&file.path, &path).is_some_and(Path::is_empty))
		{
			add(&mut rows, &mut targets, "Files", FileRef { host, path }, &entry.rel, matched);
		}
	};
	if q.is_empty() {
		for entry in app.palette.entries.iter().take(FILE_ROWS) {
			append(entry, FileMatch::default());
		}
	} else {
		let mut ranked: Vec<_> = app
			.palette
			.entries
			.iter()
			.enumerate()
			.filter_map(|(i, e)| Some((file_match(q, e.name(), &e.rel)?, i)))
			.collect();
		let order = |a: &(FileMatch, usize), b: &(FileMatch, usize)| {
			b.0.score.total_cmp(&a.0.score).then(a.1.cmp(&b.1))
		};
		if ranked.len() > FILE_ROWS {
			ranked.select_nth_unstable_by(FILE_ROWS, order);
			ranked.truncate(FILE_ROWS);
		}
		ranked.sort_unstable_by(order);
		for (matched, i) in ranked {
			append(&app.palette.entries[i], matched);
		}
		rows[..recents].sort_by(|a, b| b.2.total_cmp(&a.2));
	}
	set_targets(app, targets);
	rows
}

/// Whether the query asks to open a path rather than search for a name.
fn explicit_path(path: &str) -> bool {
	rooted_path(path) || path.starts_with('\\') || path.starts_with("./") || path.starts_with("../")
}

/// Whether a path can be resolved without the shell's working directory.
fn rooted_path(path: &str) -> bool {
	path.starts_with('/')
		|| path.starts_with("~/")
		|| crate::pathlink::windows_absolute(path).is_some()
}

/// "Open …" rows for a query naming a file: `/…`, `~/…`, `./…`, or a path
/// that exists relative to the focused pane's directory (this machine).
fn path_items(app: &Tern, query: &str) -> Vec<Item> {
	let (path, line, col) = stencil_editor::file::split_position(query);
	let explicit = explicit_path(path);
	if path.is_empty() || (!explicit && !path.contains('.') && !path.contains('/')) {
		set_targets(app, Vec::new());
		return Vec::new();
	}
	let root = files_root(app).or_else(|| {
		// A shell may be on an unattached SSH hop. Rooted paths still work
		// on the pane's own host, but its cwd must not be used there.
		let id = app.session.focus_id().filter(|_| rooted_path(path))?;
		Some(FileRef { host: crate::session::hosts::host_of(id), path: PathBuf::new() })
	});
	let Some(FileRef { host, path: root }) = root else {
		set_targets(app, Vec::new());
		return Vec::new();
	};
	let local = crate::session::hosts::on_this_machine(host);
	let home = if local {
		crate::session::home_dir()
	} else {
		PathBuf::from("~")
	};
	let path = stencil_termview::pathlink::unescape_path(path);
	let mut full = PathBuf::new();
	if local
		&& Path::new(&*path)
			.components()
			.any(|c| c == std::path::Component::ParentDir)
	{
		// A symlink before `..` is followed before folding.
		full = super::file::resolve_at(host, Path::new(&*path), || root);
	} else {
		crate::pathlink::resolve_in(&mut full, host, &path, &root, &home);
	}
	let exists = if local {
		std::fs::metadata(&full).is_ok_and(|m| m.is_file())
	} else {
		explicit
	};
	if !exists && !explicit {
		set_targets(app, Vec::new());
		return Vec::new();
	}
	let file = FileRef { host, path: full };
	let name = file.name().to_owned();
	let icon = file.icon().any();
	let at = line.map_or_default(|l| format!(":{l}"));
	set_targets(app, vec![(file, line, col)]);
	let split_key: Shortcut = "cmd+enter".parse().expect("palette chords parse");
	let split_press = stencil_ui::KeyPress::new(split_key.key, split_key.mods);
	let show_split_key = palette_chord_action(&split_press).is_none();
	[
		(
			false,
			stencil_i18n::tr!("core.palette.open_name_at", name = name.as_str(), at = at.as_str()),
		),
		(
			true,
			stencil_i18n::tr!(
				"core.palette.open_name_at_in_a_split",
				name = name.as_str(),
				at = at.as_str()
			),
		),
	]
	.into_iter()
	.map(|(split, label)| Item {
		action: Action::OpenFile(0, split),
		group: "Open".into(),
		icon,
		label,
		sub: if exists {
			String::new()
		} else {
			stencil_i18n::tr!("core.palette.new_file").into_owned()
		},
		keys: if split && show_split_key {
			super::keymap::caps(std::slice::from_ref(&split_key))
		} else {
			Vec::new()
		},
		danger: false,
	})
	.collect()
}

/// Searches the focused pane's project (on its host) for the query, ending
/// the search before: nothing new while that search runs or after it ran,
/// and an empty query only ends it. What the last search found (or that it
/// found nothing) stays listed while the new one is held
/// ([`Palette::search_next`]).
fn start_search(app: &mut Tern) {
	let query = query(app);
	let asked = super::search::target(app).map(|(host, dir)| (host, dir, query));
	let p = &app.palette;
	if asked.is_some() && p.search_next.as_ref().unwrap_or(&p.search).asked == asked {
		return;
	}
	let Some((host, dir, query)) = asked.filter(|(.., query)| !query.is_empty()) else {
		stop_search(app);
		search_status(app);
		return;
	};
	// Whether the list shows an outcome: rows, or that the search ended
	// with none (ending it below makes a running one look ended).
	let s = &app.palette.search;
	let shows = s.asked.is_some() && (s.ticket.is_none() || s.lines > 0);
	end_searches(app);
	let ticket = super::file::search(app, host, &dir, &query);
	let next = Search { ticket: Some(ticket), asked: Some((host, dir, query)), ..Search::default() };
	if shows {
		app.palette.search_next = Some(next);
		let root = app.palette.controller().root;
		app.ui.debounce(root, super::search::HOLD_MS, move |doc| {
			crate::view::defer(doc, move |app| {
				if promote_search(app, ticket) {
					show_search(app);
				}
			});
		});
	} else {
		app.palette.search_next = None;
		app.palette.search = next;
	}
	search_status(app);
}

/// Ends the Search scope's searches and forgets what they found.
fn stop_search(app: &mut Tern) {
	end_searches(app);
	app.palette.search = Search::default();
	app.palette.search_next = None;
}

/// Ends the Search scope's searches under way, listed and held; what they
/// found stays.
fn end_searches(app: &mut Tern) {
	let p = &mut app.palette;
	let tickets = [p.search.ticket.take(), p.search_next.as_mut().and_then(|n| n.ticket.take())];
	for ticket in tickets.into_iter().flatten() {
		super::file::end_search(app, ticket);
	}
}

/// Lists the held search `ticket` in place of what the last one found;
/// whether it was the one held.
fn promote_search(app: &mut Tern, ticket: u64) -> bool {
	let p = &mut app.palette;
	let Some(next) = p.search_next.take_if(|n| n.ticket == Some(ticket)) else {
		return false;
	};
	p.search = next;
	true
}

/// Shows the Search scope's state and re-lists its rows.
fn show_search(app: &mut Tern) {
	search_status(app);
	if is_open(app) && app.palette.scope == Scope::Search {
		refresh(app);
	}
}

/// Shows the Search scope's state: the footer counts what was found so
/// far, the empty list says why nothing is listed.
fn search_status(app: &mut Tern) {
	if app.palette.scope != Scope::Search {
		return;
	}
	let s = &app.palette.search;
	let running = s.ticket.is_some();
	let note = match (&s.error, &s.asked) {
		(Some(error), _) => {
			(stencil_i18n::tr!("core.palette.cannot_search").into_owned(), error.clone())
		},
		(None, None) => (
			stencil_i18n::tr!("core.palette.search_in_project").into_owned(),
			stencil_i18n::tr!("core.palette.search_project_help").into_owned(),
		),
		(None, Some(_)) if running => {
			(stencil_i18n::tr!("core.palette.searching").into_owned(), String::new())
		},
		(None, Some((.., query))) => (
			stencil_i18n::tr!("core.palette.no_results_for_query", query = query),
			stencil_i18n::tr!("core.palette.git_ignored_hidden_binary_and_large_files_are_not")
				.into_owned(),
		),
	};
	let (lines, files) = (s.lines, s.files.len());
	let mut status = String::new();
	if lines > 0 {
		let counts = stencil_i18n::tr!("core.palette.search_counts", lines = lines, files = files);
		status = if running {
			stencil_i18n::tr!("core.palette.searching_counts", counts = counts.as_str())
		} else if s.capped {
			stencil_i18n::tr!("core.palette.first_counts", counts = counts.as_str())
		} else {
			counts
		};
		if lines > SEARCH_ROWS {
			status.push_str(&stencil_i18n::tr!("core.palette.search_listed", count = SEARCH_ROWS));
		}
	}
	app.palette.empty_note.replace(Some(note));
	let foot = app.palette.controller().foot;
	footer(&mut app.ui, foot, &[], &status, None);
}

/// The Search scope's rows: each matching line under its file's path, in
/// the order found, at most [`SEARCH_ROWS`]; their matches are marked
/// ([`Palette::hit_marks`]).
fn search_items(app: &Tern) -> Vec<Item> {
	let s = &app.palette.search;
	let mut targets = Vec::new();
	let mut marks = Vec::new();
	let mut out = Vec::new();
	if let (Some((host, ..)), Some(root)) = (&s.asked, &s.root) {
		let root = Path::new(root);
		for (file, light) in s.files.iter().zip(&s.lights) {
			let room = SEARCH_ROWS - out.len();
			if room == 0 {
				break;
			}
			let lines = &file.lines[..file.lines.len().min(room)];
			let light = light.get_or_init(|| Light::start(&file.path, lines, &app.palette.landed));
			let path = stencil_files::proto::join(root, file.path.as_bytes());
			let icon = stencil_icons::Icon::for_path(&path).any();
			for line in lines {
				marks.push(HitMarks {
					matches: line
						.text
						.char_indices()
						.enumerate()
						.filter(|(_, (at, _))| {
							line
								.ranges
								.iter()
								.any(|r| (r.start as usize..r.end as usize).contains(at))
						})
						.map(|(i, _)| i)
						.collect(),
					tokens:  light.tokens(line.number).to_vec(),
				});
				out.push(Item {
					action: Action::Hit(out.len()),
					group: file.path.clone().into(),
					icon,
					label: line.text.clone(),
					sub: stencil_i18n::tr!(
						"core.palette.line_value1",
						value1 = stencil_i18n::Arg::display(&line.number)
					),
					keys: Vec::new(),
					danger: false,
				});
				targets.push((
					FileRef { host: *host, path: path.clone() },
					Some(line.number.into()),
					Some(line.column),
				));
			}
		}
	}
	set_targets(app, targets);
	app.palette.hit_marks.replace(marks);
	out
}

/// Takes what the Search scope's search `ticket` found
/// ([`super::file::search`]): the project's folder `root` and more files;
/// re-lists while the rows listed grow and once it ends. A held search
/// shows once it ends or has every row it lists.
pub(super) fn found(
	app: &mut Tern,
	ticket: u64,
	root: &str,
	files: Vec<stencil_files::search::File>,
	done: bool,
	capped: bool,
) {
	if let Some(mut next) = app
		.palette
		.search_next
		.take_if(|n| n.ticket == Some(ticket))
	{
		next.take(root, files, done, capped);
		if next.ticket.is_none() || next.lines >= SEARCH_ROWS {
			app.palette.search = next;
			show_search(app);
		} else {
			app.palette.search_next = Some(next);
		}
		return;
	}
	let s = &mut app.palette.search;
	if s.ticket != Some(ticket) {
		return;
	}
	let listed = s.lines.min(SEARCH_ROWS);
	s.take(root, files, done, capped);
	let grew = s.lines.min(SEARCH_ROWS) > listed;
	search_status(app);
	if is_open(app) && app.palette.scope == Scope::Search && (grew || done) {
		refresh(app);
	}
}

/// Whether request `ticket` is the Search scope's search (held or not),
/// which failed with `error` (the empty list says why).
pub(super) fn search_failed(
	app: &mut Tern,
	ticket: u64,
	error: &crate::files::wire::Error,
) -> bool {
	promote_search(app, ticket);
	let s = &mut app.palette.search;
	if s.ticket != Some(ticket) {
		return false;
	}
	s.ticket = None;
	s.error = Some(error.to_string());
	show_search(app);
	true
}

/// Lists the focused file block's document symbols (`⇧⌘O`).
fn document_symbol_items(app: &Tern) -> Vec<Item> {
	let Some(id) = app.session.focus_id() else {
		return Vec::new();
	};
	let symbols = super::file::document_symbols(app, id);
	symbols
		.into_iter()
		.map(|sym| {
			let kind_label = sym.kind.label();
			let sub = match &sym.container {
				Some(container) => format!("{kind_label} · {container} · :{}", sym.line + 1),
				None => format!("{kind_label} · :{}", sym.line + 1),
			};
			Item {
				action: Action::DocSymbol(sym.line, sym.column),
				group: "Symbols".into(),
				icon: Icon::Hash.any(),
				label: sym.name,
				sub,
				keys: Vec::new(),
				danger: false,
			}
		})
		.collect()
}

fn symbols_status(app: &mut Tern) {
	if app.palette.scope != Scope::Symbols {
		return;
	}
	if in_text_file(app) {
		app.palette.empty_note.replace(None);
	} else {
		app.palette.empty_note.replace(Some((
			stencil_i18n::tr!("core.palette.no_open_file").into_owned(),
			stencil_i18n::tr!("core.palette.focus_file").into_owned(),
		)));
	}
	let foot = app.palette.controller().foot;
	footer(&mut app.ui, foot, &[], "", None);
}

/// Starts or updates the Workspace Symbols background query (`⌘T`).
fn start_workspace_symbols(app: &mut Tern) {
	let query = query(app);
	let asked = super::search::target(app).map(|(host, dir)| (host, dir, query));
	if asked.is_some() && app.palette.ws_symbols.asked == asked {
		return;
	}
	stop_workspace_symbols(app);
	if let Some((host, dir, query)) = asked {
		let ticket = super::file::workspace_symbols(app, host, &dir, &query, 200);
		app.palette.ws_symbols = WorkspaceSymbolsState {
			ticket: Some(ticket),
			asked: Some((host, dir, query)),
			..WorkspaceSymbolsState::default()
		};
	}
	workspace_symbols_status(app);
}

fn stop_workspace_symbols(app: &mut Tern) {
	if let Some(ticket) = app.palette.ws_symbols.ticket {
		super::file::end_workspace_symbols(app, ticket);
	}
	app.palette.ws_symbols = WorkspaceSymbolsState::default();
}

fn workspace_symbols_status(app: &mut Tern) {
	if app.palette.scope != Scope::WorkspaceSymbols {
		return;
	}
	let ws = &app.palette.ws_symbols;
	let running = ws.ticket.is_some();
	let note = if let Some(err) = &ws.error {
		Some((stencil_i18n::tr!("core.palette.index_failed").into_owned(), err.clone()))
	} else if running && ws.symbols.is_empty() {
		Some((stencil_i18n::tr!("core.palette.indexing_workspace").into_owned(), String::new()))
	} else {
		None
	};
	app.palette.empty_note.replace(note);
	let foot = app.palette.controller().foot;
	let status = if running {
		stencil_i18n::tr!("core.palette.indexing").into_owned()
	} else if !ws.symbols.is_empty() {
		stencil_i18n::tr!("core.palette.symbol_count", count = ws.symbols.len())
	} else {
		String::new()
	};
	footer(&mut app.ui, foot, &[], &status, None);
}

fn workspace_symbol_items(app: &Tern) -> Vec<Item> {
	let ws = &app.palette.ws_symbols;
	let mut targets = Vec::new();
	let mut out = Vec::new();
	if let (Some((host, ..)), Some(root)) = (&ws.asked, &ws.root) {
		let root = Path::new(root);
		for sym in &ws.symbols {
			let path = stencil_files::proto::join(root, sym.path.as_bytes());
			let icon = stencil_icons::Icon::for_path(&path).any();
			let kind_label = sym.symbol.kind.label();
			let sub = match &sym.symbol.container {
				Some(container) => {
					format!("{kind_label} · {container} · {}:{}", sym.path, sym.symbol.line + 1)
				},
				None => format!("{kind_label} · {}:{}", sym.path, sym.symbol.line + 1),
			};
			out.push(Item {
				action: Action::WorkspaceSym(targets.len()),
				group: "Workspace Symbols".into(),
				icon,
				label: sym.symbol.name.clone(),
				sub,
				keys: Vec::new(),
				danger: false,
			});
			targets.push((
				FileRef { host: *host, path },
				Some((sym.symbol.line + 1).into()),
				Some(sym.symbol.column + 1),
			));
		}
	}
	set_targets(app, targets);
	out
}

/// Receives workspace symbols from the file hub for the palette's Workspace
/// Symbols scope.
pub(super) fn workspace_symbols_found(
	app: &mut Tern,
	ticket: u64,
	root: &str,
	symbols: Vec<stencil_files::symbols::WorkspaceSymbol>,
	done: bool,
) {
	let ws = &mut app.palette.ws_symbols;
	if ws.ticket != Some(ticket) {
		return;
	}
	ws.root = Some(root.to_owned());
	ws.symbols = symbols;
	if done {
		ws.ticket = None;
	}
	workspace_symbols_status(app);
	if is_open(app) && app.palette.scope == Scope::WorkspaceSymbols {
		refresh(app);
	}
}

/// Handles a failed workspace symbol query.
pub(super) fn workspace_symbols_failed(
	app: &mut Tern,
	ticket: u64,
	error: &crate::files::wire::Error,
) -> bool {
	let ws = &mut app.palette.ws_symbols;
	if ws.ticket != Some(ticket) {
		return false;
	}
	ws.ticket = None;
	ws.error = Some(error.to_string());
	workspace_symbols_status(app);
	if is_open(app) && app.palette.scope == Scope::WorkspaceSymbols {
		refresh(app);
	}
	true
}

/// Remembers the file rows' targets (the palette re-lists from scratch on
/// each render, so the last list's targets are the ones its rows name).
fn set_targets(app: &Tern, targets: Vec<FileTarget>) {
	app.palette.targets.replace(targets);
}

/// Whether `ev` holds the Ctrl key alone of Ctrl, ⌘/Win and Alt: the list
/// fields' ⌃N/⌃P, read physically ([`stencil_ui::Modifiers::physical`])
/// since PC hosts report Ctrl as `primary`.
pub(super) fn ctrl_key(ev: &Event) -> bool {
	let held = ev.mods.physical(super::keymap::keyboard().keymap());
	held.ctrl && !held.meta && !held.alt
}

fn palette_chord_action(press: &stencil_ui::KeyPress) -> Option<super::keymap::Action> {
	let keymap = super::keymap::current();
	for shortcut in Shortcut::pressed(press) {
		for action in keymap.get(&[shortcut]) {
			if matches!(
				action,
				super::keymap::Action::Palette
					| super::keymap::Action::Run(
						Command::SwitchSession
							| Command::FindPane
							| Command::ShowRunning
							| Command::ShowCommands
					)
			) {
				return Some(action.clone());
			}
		}
	}
	None
}

/// Handles scope cycling, command-prefix backtracking and session shortcuts.
fn palette_key(doc: &mut Document, ev: &mut Event, handle: PaletteHandle) -> bool {
	if let Some(action) = ev.key_press().as_ref().and_then(palette_chord_action) {
		crate::view::defer(doc, move |app| super::keys::run(app, action));
		return true;
	}
	let state = doc
		.state::<PaletteKeyState>(handle.root)
		.cloned()
		.unwrap_or_default();
	let empty = doc.input_value(handle.input).is_empty();
	if ev.key == Some(Key::Backspace)
		&& empty
		&& let Some(back) = state.back
	{
		crate::view::defer(doc, move |app| set_scope(app, back));
		return true;
	}
	if row_key(doc, ev, handle, &state) {
		return true;
	}
	let turn = match ev.key {
		Some(Key::Tab) => Some(if ev.mods.shift { -1 } else { 1 }),
		Some(Key::Left)
			if empty && !ev.mods.primary && !ev.mods.secondary && !ev.mods.alt && !ev.mods.shift =>
		{
			Some(-1)
		},
		Some(Key::Right)
			if empty && !ev.mods.primary && !ev.mods.secondary && !ev.mods.alt && !ev.mods.shift =>
		{
			Some(1)
		},
		_ => None,
	};
	if let Some(turn) = turn {
		let next = state.scope.cycle(turn, state.offers);
		crate::view::defer(doc, move |app| set_scope(app, next));
		return true;
	}
	let delta = match ev.key {
		Some(Key::Char('n')) if ctrl_key(ev) => 1,
		Some(Key::Char('p')) if ctrl_key(ev) => -1,
		_ => return false,
	};
	if let Some(list) = handle.list(doc) {
		let n = list.len(doc);
		if n > 0 {
			let selected = list.selected(doc).unwrap_or(0);
			let next = if delta > 0 {
				(selected + 1) % n
			} else {
				(selected + n - 1) % n
			};
			list.select(doc, Some(next), stencil_kit::ListboxReveal::Nearest);
		}
	}
	true
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::{Action, Command, Scope, Tern};
	use crate::{session::Session, settings::Settings};

	#[cfg(desktop)]
	#[test]
	fn the_manual_lists_its_pages_then_the_sections_a_query_finds() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let pages = super::find(&mut app, Scope::Manual, "");
		assert_eq!(pages.len(), tern_docs::pages().len());
		for (n, row) in pages.iter().enumerate() {
			assert_eq!(row.action, Action::Manual(n, None), "{} in reading order", row.label);
		}
		let rows = super::find(&mut app, Scope::Manual, "remote update");
		let best = tern_docs::search("remote update", 1);
		let best = best.first().expect("a hit");
		let first = rows.first().expect("a row");
		assert_eq!(first.group, best.page.title, "the best hit's page leads");
		let Action::Manual(n, line) = first.action else {
			panic!("{:?} opens no page", first.action);
		};
		assert!(std::ptr::eq(&tern_docs::pages()[n], best.page));
		assert_eq!(line, u32::try_from(best.line).ok(), "at the hit's line");
	}

	#[test]
	fn manual_rows_mark_the_words_the_search_matched() {
		assert_eq!(super::word_marks("rem upd", "Updating remote hosts"), [0, 1, 2, 9, 10, 11]);
		assert!(super::word_marks("date", "Updating remote hosts").is_empty(), "inside a word");
	}

	#[test]
	fn help_and_docs_find_the_documentation_command() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		super::open(&mut app);
		for query in ["help", "docs", "manual", "Help & doc"] {
			super::set_query(&mut app, query);
			let rows = app.palette.rows.borrow();
			assert!(
				rows
					.iter()
					.any(|row| row.action == Action::Run(Command::Help)),
				"{query:?}: {:?}",
				rows.iter().map(|row| row.action).collect::<Vec<_>>()
			);
		}
	}

	/// The Panes scope lists every session's panes under their session's
	/// name, where All lists the current session's alone; choosing another
	/// session's pane switches to that session and focuses it.
	#[test]
	fn the_panes_scope_finds_panes_in_every_session() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let home = app.session.space;
		let here = app.session.focus_id().expect("a pane");
		app.session.pane_mut(here).expect("the pane").title = "cargo watch".to_owned();
		let away = app.session.new_space(Some("deploys".to_owned()));
		let there = app.session.focus_id().expect("the new session's pane");
		app.session.pane_mut(there).expect("the pane").title = "cargo publish".to_owned();
		app.session.switch_space(home);
		let home_name = app.session.current_space().name.clone();
		super::open(&mut app);

		let panes = |app: &mut Tern, scope| {
			let mut rows: Vec<(Action, String)> = super::find(app, scope, "cargo")
				.into_iter()
				.filter(|f| matches!(f.action, Action::Pane(_)))
				.map(|f| (f.action, f.group))
				.collect();
			rows.sort_by_key(|(action, _)| *action == Action::Pane(there));
			rows
		};
		assert_eq!(panes(&mut app, Scope::All), [(Action::Pane(here), "Panes".to_owned())]);
		let rows = panes(&mut app, Scope::Panes);
		assert_eq!(rows, [
			(Action::Pane(here), home_name),
			(Action::Pane(there), "deploys".to_owned())
		]);

		let found = super::find(&mut app, Scope::Panes, "publish");
		let pick = found
			.iter()
			.find(|f| f.action == Action::Pane(there))
			.expect("the other session's pane");
		super::run_found(&mut app, pick, "publish");
		assert_eq!(app.session.space, away, "switched to the pane's session");
		assert_eq!(app.session.focus_id(), Some(there), "focused the pane");
	}

	/// A whole id finds its pane or tab once, whatever session it is in and
	/// whether or not a tab holds it; part of one finds nothing.
	#[test]
	fn an_id_finds_its_pane_or_tab_in_every_session() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.session.continue_ids_at((44_165 << 32) | 1);
		let home = app.session.space;
		app.session.new_space(Some("deploys".to_owned()));
		let there = app.session.focus_id().expect("the new session's pane");
		let tab = app.session.tab().expect("its tab").id;
		app.session.split(crate::layout::Axis::Row);
		let parked = app.session.focus_id().expect("the split's pane");
		assert!(app.session.park_pane(parked));
		app.session.switch_space(home);
		super::open(&mut app);
		for scope in [Scope::All, Scope::Panes] {
			for (id, action) in
				[(there, Action::Pane(there)), (tab, Action::Tab(tab)), (parked, Action::Pane(parked))]
			{
				let id = id.to_string();
				let rows = super::find(&mut app, scope, &id);
				let rows: Vec<_> = rows.iter().map(|f| f.action).collect();
				assert_eq!(rows, [action], "{scope:?}: {id}");
				let part = super::find(&mut app, scope, &id[..id.len() - 1]);
				assert!(part.iter().all(|f| !f.is_place()), "{scope:?}: part of {id}");
			}
		}
	}

	/// ↵ on a session without tabs switches there and stays, though closing
	/// the palette gave focus back to the terminal it opened over; Escape
	/// leaves that terminal its focus.
	#[test]
	fn choosing_an_empty_session_leaves_the_focused_terminal() {
		let settings = Settings { close_empty_sessions: false, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let home = app.session.space;
		let empty = app.session.new_space(Some("empty".to_owned()));
		app.session.close_tab(app.session.nav.active);
		app.session.switch_space(home);
		// A touch client only gives the grid the keys while the user is typing.
		super::super::softkeys::resume(&mut app, true);
		app.render();
		let terminal = app.ui.focused().expect("the terminal has the keys");

		let press = |app: &mut Tern, key| {
			super::toggle_scope(app, Scope::Sessions);
			super::set_query(app, "empty");
			app.ui.handle_input(InputEvent::KeyDown {
				key,
				mods: Modifiers::default(),
				repeat: false,
				physical: Default::default(),
			});
			// The closed palette's focus events, then what they deferred.
			for _ in 0..3 {
				app.drain_deferred();
				app.ui.dispatch_pending();
			}
			app.drain_deferred();
		};
		press(&mut app, Key::Escape);
		assert_eq!((app.session.space, app.ui.focused()), (home, Some(terminal)));

		press(&mut app, Key::Enter);
		assert_eq!(app.session.space, empty, "the chosen session stays shown");
		assert!(app.session.space_tabs(empty).is_empty(), "and empty");
		assert_eq!(app.ui.focused(), None, "no pane out of sight has the keys");
	}

	/// Titles the focused pane and puts it in `dir`.
	fn set(app: &mut Tern, title: &str, dir: &str) -> Action {
		let id = app.session.focus_id().expect("a pane");
		let pane = app.session.pane_mut(id).expect("the pane");
		pane.title = title.to_owned();
		pane.dir.path = dir.into();
		Action::Pane(id)
	}

	/// A row the query names whole leads one where it starts a word, which
	/// leads one that holds it anywhere else. Within each, a label leads the
	/// other fields.
	#[test]
	fn rows_go_by_whole_word_and_part_before_field() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let home = app.session.space;
		let part_title = set(&mut app, "redeploys api", "/srv");
		// Not the only tab, whose name its session would share.
		app.session.new_tab();
		let part_tab = set(&mut app, "run checks", "/srv");
		app.session.rename_tab(Some("redeploys"));
		let mut tab = |title, dir| {
			app.session.new_tab();
			set(&mut app, title, dir)
		};
		tab("run checks", "/srv/theme");
		let place = tab("run checks", "/srv/deploys");
		let word_title = tab("deploys watcher", "/srv");
		let whole_tab = tab("run checks", "/srv");
		app.session.rename_tab(Some("deploys"));
		let session = Action::Space(app.session.new_space(Some("Deploys".to_owned())));
		app.session.switch_space(home);
		super::open(&mut app);

		let found: Vec<Action> = super::find(&mut app, Scope::All, "deploys")
			.into_iter()
			.map(|f| f.action)
			.filter(|a| matches!(a, Action::Pane(_) | Action::Space(_)))
			.collect();
		assert_eq!(found, [session, whole_tab, word_title, place, part_title, part_tab]);

		// A pane's folder isn't its name, however whole, nor a keyword a
		// command's.
		let first = super::find(&mut app, Scope::All, "theme")
			.first()
			.and_then(|f| f.command());
		assert_eq!(first, Some(Command::Theme));
		let theme = super::find(&mut app, Scope::Commands, "theme");
		let at = |command| {
			theme
				.iter()
				.position(|f| f.command() == Some(command))
				.expect("the command")
		};
		assert!(at(Command::Theme) < at(Command::ToggleAppearance));
	}

	#[test]
	fn a_files_whole_name_leads_a_longer_one_and_a_directory() {
		let score = |q, path: &str| {
			super::file_match(q, path.rsplit('/').next().unwrap(), path)
				.unwrap()
				.score
		};
		assert!(score("palette.rs", "app/view/palette.rs") > score("palette.rs", "palette.rs.bak"));
		assert!(score("palette.rs", "palette.rs.bak") > score("palette.rs", "palette.rs/notes"));
		assert!(score("config", "tsconfig.json") > score("config", "config/a.rs"));
	}

	#[test]
	fn files_find_and_mark_the_relative_path_and_keep_the_requested_position() {
		let dir = tempfile::tempdir().unwrap();
		let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
		super::start_walk(&mut app);
		app.palette.entries = ["é/src/view.rs", "é/sv/log.txt", "é/s/view.rs"]
			.into_iter()
			.map(|rel| crate::browse::Entry { rel: rel.to_owned(), dir: false })
			.collect();
		let found = super::find(&mut app, Scope::Files, "sv:12:3");
		let row = |sub: &str| found.iter().find(|row| row.sub == sub).unwrap();
		assert_eq!(row("é/src/").detail_marks, [2]);
		assert_eq!(row("é/src/").marks, [0]);
		assert_eq!(row("é/sv/").detail_marks, [2, 3]);
		assert!(row("é/sv/").marks.is_empty());
		let Action::OpenFile(n, _) = row("é/src/").action else {
			panic!("no file target")
		};
		{
			let (file, line, col) = &app.palette.targets.borrow()[n];
			assert_eq!(file.path, dir.path().join("é/src/view.rs"));
			assert_eq!((*line, *col), (Some(12.into()), Some(3)));
		}
		let explicit = super::find(&mut app, Scope::Files, "../other.txt:12");
		assert_eq!(explicit.len(), 2);
		assert!(
			explicit
				.iter()
				.all(|row| !row.recent && row.group == "Open")
		);
		assert_eq!(
			app.palette.targets.borrow()[0].0.path,
			dir.path().parent().unwrap().join("other.txt")
		);
	}

	#[test]
	#[cfg(unix)]
	fn files_open_rooted_paths_without_a_reachable_shell_directory() {
		let dir = tempfile::tempdir().unwrap();
		let cwd = dir.path().join("work");
		std::fs::create_dir(&cwd).unwrap();
		let mut app = Tern::new(Session::new(Settings::default(), cwd.clone(), true));
		let plain = dir.path().join("plain.txt");
		let spaced = dir.path().join("a space.txt");
		for path in [&plain, &spaced, &cwd.join("relative.txt")] {
			std::fs::write(path, "existing file").unwrap();
		}
		let id = app.session.focus_id().unwrap();
		app.session.pane_mut(id).unwrap().dir.host = Some("unattached.invalid".into());

		for scope in [Scope::Files, Scope::All] {
			for (query, expected) in [
				(format!("{}:2:4", plain.display()), &plain),
				(format!("{}:2:4", spaced.display()), &spaced),
				(format!("{}:2:4", spaced.to_string_lossy().replace(' ', r"\ ")), &spaced),
			] {
				let rows = super::find(&mut app, scope, &query);
				let open = rows
					.iter()
					.find(|row| matches!(row.action, Action::OpenFile(_, false)))
					.unwrap();
				assert!(open.sub.is_empty(), "{query} should open an existing file");
				let (file, line, col) = &app.palette.targets.borrow()[0];
				assert_eq!(file.path, *expected);
				assert_eq!((*line, *col), (Some(2.into()), Some(4)));
			}
			let relative = super::find(&mut app, scope, "./relative.txt");
			assert!(
				!relative
					.iter()
					.any(|row| matches!(row.action, Action::OpenFile(..)))
			);
		}
	}

	#[test]
	fn recent_files_are_scoped_bounded_and_can_be_forgotten_without_leaving_files() {
		use super::FileRef;

		let dir = tempfile::tempdir().unwrap();
		let root = dir.path().join("work");
		std::fs::create_dir(&root).unwrap();
		let mut app = Tern::new(Session::new(Settings::default(), root.clone(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let outside = FileRef::local(dir.path().join("work-other/task.txt"));
		for n in 0..12 {
			app.files
				.note_recent(&FileRef::local(root.join(format!("task{n}.txt"))));
		}
		let found = super::find(&mut app, Scope::Files, "task");
		assert_eq!(found.len(), 10);
		assert_eq!(found[0].label, "task11.txt");
		assert!(!found.iter().any(|row| row.label == "task1.txt"));
		app.files.note_recent(&outside);
		let foreign = FileRef { host: 13, path: root.join("from-other-host.txt") };
		app.files.note_recent(&foreign);
		assert!(
			super::find(&mut app, Scope::Files, "")
				.iter()
				.all(|row| row.label != "task.txt" && row.label != "from-other-host.txt")
		);

		super::open_scope(&mut app, Scope::Files);
		let file = FileRef::local(root.join("task11.txt"));
		std::fs::write(&file.path, "").unwrap();
		app.palette
			.entries
			.push(crate::browse::Entry { rel: "task11.txt".into(), dir: false });
		super::set_query(&mut app, "task11");
		stencil_window::update(&mut app, 500.0);
		let remove = app.ui.query_all(".tn-pl-forget-recent").unwrap()[0];
		app.ui.click(remove);
		app.drain_deferred();
		assert!(super::is_open(&app));
		let found = super::find(&mut app, Scope::Files, "task11");
		assert_eq!(found.len(), 1);
		assert!(!found[0].recent, "the file is still searchable");
		assert!(file.path.is_file());
		super::set_query(&mut app, "task10");
		stencil_window::update(&mut app, 1_000.0);
		let clear = app.ui.query_all(".tn-pl-clear-recent").unwrap()[0];
		app.ui.click(clear);
		app.drain_deferred();
		assert!(
			super::find(&mut app, Scope::Files, "")
				.iter()
				.all(|row| !row.recent)
		);
		assert_eq!(app.files.recent(), [foreign, outside]);
	}

	/// A keyword finds a row, but no row by it leads one whose label holds
	/// the query, or its words' initials.
	#[test]
	fn a_label_leads_a_keyword() {
		let score = |query, label, keyword| {
			super::rate_row(query, label, [(keyword, super::Field::Keyword)]).map(|(score, _)| score)
		};
		assert!(score("view", "Review changes", "") > score("view", "Install ABKit", "web view"));
		assert!(score("sw", "some-work", "switch") > score("sw", "main", "switch"));
		assert!(score("docs", "Help", "docs") > score("docs", "Undo close session", ""));
	}

	/// A pane is found by its tab's name and the place its row shows too,
	/// but not by a query running across both.
	#[test]
	fn panes_are_found_by_their_tabs_name_and_place() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let placed = set(&mut app, "fix flaky test", "/srv/atlas");
		app.session.rename_tab(Some("deploys"));
		app.session.new_tab();
		let titled = set(&mut app, "watch atlas deploys", "/srv/ingest");
		super::open(&mut app);

		for scope in [Scope::All, Scope::Panes] {
			let mut panes = |query| -> Vec<(Action, bool)> {
				super::find(&mut app, scope, query)
					.into_iter()
					.filter(|f| matches!(f.action, Action::Pane(_)))
					.map(|f| (f.action, f.marks.is_empty()))
					.collect()
			};
			assert_eq!(panes("deploys"), [(placed, true), (titled, false)], "the tab's name");
			assert_eq!(panes("atlas"), [(titled, false), (placed, true)], "its directory");
			assert_eq!(panes("ingest"), [(titled, true)]);
			assert_eq!(panes("srv").len(), 2, "the folders above, which the rows show");
			assert_eq!(panes("deploysatlas"), []);
		}

		// Floating, its row says what it floats over instead.
		app.session.split(crate::layout::Axis::Row);
		let floating = set(&mut app, "build log", "/srv/harbor");
		let found = |app: &mut Tern| {
			super::find(app, Scope::Panes, "harbor")
				.iter()
				.any(|f| f.action == floating)
		};
		assert!(found(&mut app));
		let id = app.session.focus_id().expect("the split pane");
		assert!(app.session.float(id, None, None));
		assert!(!found(&mut app), "a place its row doesn't show");
	}

	/// The Running scope lists the panes of every session where a command
	/// runs, and none of the idle ones beside them.
	#[test]
	fn the_running_scope_lists_running_panes_in_every_session() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let home = app.session.space;
		let idle = app.session.focus_id().expect("a pane");
		app.session.new_space(Some("deploys".to_owned()));
		let busy = app.session.focus_id().expect("the new session's pane");
		app.session
			.pane_mut(busy)
			.expect("the pane")
			.commands
			.running = Some(crate::session::Running {
			line:    String::from("cargo publish"),
			started: stencil_time::clock::instant(),
		});
		app.session.switch_space(home);
		super::open(&mut app);

		let panes = |app: &mut Tern, scope| -> Vec<(Action, String)> {
			super::find(app, scope, "")
				.into_iter()
				.filter(|f| matches!(f.action, Action::Pane(_)))
				.map(|f| (f.action, f.group))
				.collect()
		};
		assert!(
			panes(&mut app, Scope::Panes)
				.iter()
				.any(|(a, _)| *a == Action::Pane(idle))
		);
		assert_eq!(panes(&mut app, Scope::Running), [(Action::Pane(busy), "deploys".to_owned())]);

		app.session
			.pane_mut(busy)
			.expect("the pane")
			.commands
			.running = None;
		assert!(panes(&mut app, Scope::Running).is_empty(), "nothing runs");
	}

	/// ⌫ in the empty query of the palette ⇧⌘P opened stays in Commands:
	/// there is no `>` to delete. After a typed `>` it goes back to the
	/// scope the `>` left.
	#[test]
	fn backspace_on_an_empty_query_undoes_only_a_typed_prompt() {
		use stencil_ui::{InputEvent, Key, Modifiers};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let backspace = |app: &mut Tern| {
			let input = app.palette.controller().input;
			app.ui.focus(input);
			app.ui.handle_input(InputEvent::KeyDown {
				key:      Key::Backspace,
				mods:     Modifiers::default(),
				repeat:   false,
				physical: Default::default(),
			});
			app.drain_deferred();
		};
		super::open_commands(&mut app);
		backspace(&mut app);
		assert_eq!(app.palette.scope, Scope::Commands, "⇧⌘P's empty query keeps Commands");

		super::open(&mut app);
		super::set_query(&mut app, ">");
		assert_eq!(app.palette.scope, Scope::Commands, "`>` switches to Commands");
		backspace(&mut app);
		assert_eq!(app.palette.scope, Scope::All, "⌫ deletes the `>`");
	}

	#[test]
	fn typing_lists_matches_without_presenting_the_other_views() {
		use stencil_ui::InputEvent;

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		super::open(&mut app);
		app.drain_deferred();
		let presents = crate::view::reactive::count_presents(&mut app);
		let all = app.palette.rows.borrow().len();
		let input = app.palette.controller().input;
		app.ui.focus(input);
		app.ui.handle_input(InputEvent::Text("split".into()));
		app.drain_deferred();
		assert_eq!(super::query(&app), "split");
		let listed = app.palette.rows.borrow().len();
		assert!(listed > 0 && listed < all, "{listed} of {all} rows match");
		assert_eq!(presents.get(), 0);
	}

	#[test]
	fn tab_skips_the_scopes_the_focused_pane_lacks() {
		use super::Offers;

		let plain = Offers::default();
		let repo = Offers { repo: true, text: false };
		let file = Offers { repo: false, text: true };
		assert_eq!(Scope::Search.cycle(1, plain), Scope::WorkspaceSymbols, "Symbols: a text file");
		assert_eq!(Scope::Search.cycle(1, file), Scope::Symbols);
		assert_eq!(Scope::Sessions.cycle(-1, plain), Scope::WorkspaceSymbols, "Git: a repository");
		assert_eq!(Scope::Sessions.cycle(-1, repo), Scope::Git);
		assert_eq!(Scope::All.cycle(-1, plain), Scope::Panes);
		assert_eq!(Scope::Panes.cycle(1, plain), Scope::All);
		assert_eq!(Scope::Hosts.cycle(1, plain), Scope::Panes, "a host pick is under Sessions");
	}

	/// The Sessions tab lists the sessions, then the hosts to switch to,
	/// whatever host pick listed before it; a host pick lists its hosts
	/// alone under that tab.
	#[test]
	fn the_sessions_tab_lists_the_hosts_and_marks_the_host_picks() {
		use crate::view::hosts::{self, Pick};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let devbox = app.session.stage_host("me@devbox").expect("a host");
		let space = app.session.space;
		let at = Scope::TABS.iter().position(|&s| s == Scope::Sessions);
		let tab = app.palette.scope_tabs.tabs[at.expect("a Sessions tab")];
		let listed = |app: &Tern, action| {
			let rows = app.palette.rows.borrow();
			rows.iter().position(|row| row.action == action)
		};

		hosts::open_pick(&mut app, Pick::NewSession);
		assert!(app.ui.has_class(tab, "on"), "the Sessions tab marks the pick");
		assert!(listed(&app, Action::Host(devbox)).is_some());
		assert!(listed(&app, Action::Space(space)).is_none(), "the pick lists hosts alone");

		super::set_scope(&mut app, Scope::Sessions);
		assert_eq!(app.hosts.pick, Pick::Switch, "hosts to switch to");
		let session = listed(&app, Action::Space(space)).expect("the session");
		let host = listed(&app, Action::Host(devbox)).expect("the host");
		assert!(session < host, "sessions first");
	}

	/// In the host switcher each remote host's row carries a Disconnect
	/// button: a click on it, or ⇧⌘⌫ on the selected row, disconnects that
	/// host and the switcher stays open on the rest. This machine's row has
	/// neither, and the Disconnect pick's rows (chosen to disconnect) get no
	/// button.
	#[test]
	fn the_host_switcher_disconnects_a_remote_host_in_place() {
		use stencil_ui::{InputEvent, Key, Modifiers};

		use crate::view::hosts::{self, Pick};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let buttons = |app: &mut Tern| {
			// The palette now mounts its virtual rows on the window's next update.
			let now = app.ui.now;
			stencil_window::update(app, now);
			app.ui
				.query_all(".tn-pl-item .tn-pl-acts button")
				.expect("a selector")
		};
		let remotes = |app: &Tern| {
			let hosts = app.session.hosts().iter();
			hosts
				.filter(|h| !h.is_local())
				.map(|h| h.id)
				.collect::<Vec<_>>()
		};
		let press = |app: &mut Tern, key: Key, mods: Modifiers| {
			let input = app.palette.controller().input;
			app.ui.focus(input);
			let physical = Default::default();
			app.ui
				.handle_input(InputEvent::KeyDown { key, mods, repeat: false, physical });
			app.drain_deferred();
		};
		let disconnect = Modifiers { primary: true, shift: true, ..Modifiers::default() };

		let devbox = app.session.stage_host("me@devbox").expect("a host");
		let buildbox = app.session.stage_host("me@buildbox").expect("a host");
		hosts::open_pick(&mut app, Pick::Switch);
		let list = app.palette.controller().list(&app.ui).expect("host list");
		assert_eq!(
			buttons(&mut app).len(),
			2,
			"one per remote host, none on this machine's row: {} options, mounted {:?}, labels {:?}",
			list.len(&app.ui),
			app.ui.mounted_items(list.root),
			app.ui.text_content(list.root)
		);

		// This machine's row is selected first: the key disconnects nothing.
		press(&mut app, Key::Backspace, disconnect);
		assert_eq!(remotes(&app), [devbox, buildbox]);

		let first = buttons(&mut app)[0];
		app.ui.click(first);
		app.drain_deferred();
		assert_eq!(remotes(&app), [buildbox], "the click disconnected its row's host only");
		assert!(super::is_open(&app), "the switcher stays open");
		assert_eq!(app.palette.scope, Scope::Hosts);
		assert_eq!(buttons(&mut app).len(), 1, "the list follows");

		press(&mut app, Key::Down, Modifiers::default());
		press(&mut app, Key::Backspace, disconnect);
		assert!(remotes(&app).is_empty(), "the key disconnected the selected remote host");
		assert!(super::is_open(&app));

		app.session.stage_host("me@devbox").expect("a host");
		hosts::open_pick(&mut app, Pick::Disconnect);
		assert_eq!(buttons(&mut app).len(), 0, "rows chosen to disconnect need no button");
	}
}
