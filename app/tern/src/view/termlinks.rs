//! ⌘-click on file paths in terminal output (Ctrl elsewhere), as iTerm and
//! VS Code's terminal do.
//!
//! `path`, `path:line`, `path:line:col`, `path:10-20`, `path#L10` and the
//! other forms [`stencil_termview::pathlink`] reads link (a range opens at
//! its first line).
//!
//! While the link modifier is held over a pane's cells, the path under the
//! pointer is underlined in the accent color with the native arrow once
//! the path is known to exist, and resting on it shows the resolved path
//! (with its line and column) as the body's tooltip; the underline follows
//! modifier presses and releases without the pointer moving (the document's key
//! listeners report them), follows the link when the pane's layout or
//! output changes under the pointer (a file opening beside it, a reflow;
//! [`fit`]), and goes when the pointer leaves the pane.
//! ⌘-click opens a file in a file block at the line and column (⌘⌥: in a
//! split beside), a directory in the Files pane. URLs are the grid's own.
//!
//! Paths resolve against the pane's directory (OSC 7) and `~` on the
//! pane's host: a remote host's pane links that host's files, asking its
//! file hub whether they exist and opening them there. A pane whose shell
//! reports a directory on yet another machine (ssh from the pane) links
//! nothing, since nothing here can reach its files. Existence is asked of
//! [`crate::pathlink::Exists`] (this machine's worker, else the host's
//! hub): until it answers there is no underline, and a click made
//! meanwhile opens when the answer comes (within [`ARM_MS`]).
//!
//! A pointer move with the modifier held reuses the row it read (the row's
//! characters and columns, read again only when the row, the scroll or the
//! screen changed). Rows the terminal autowrapped are read
//! as one line (at most [`MAX_ROWS`] of them), so a path wrapped across
//! rows links whole and is underlined on each row it covers.
//!
//! The phone has no ⌘: there every path that exists and every URL in the
//! visible rows of a pane's grid is marked with a dotted accent underline
//! ([`fit`], after each frame's layout; a pane's rows are read again only
//! when its screen, scroll or directory changed, and its paths are asked
//! about once, through the same [`crate::pathlink::Exists`]). A finger on a
//! mark brightens its underline; a tap opens it as ⌘-click does, a URL as
//! the grid opens it. Holding one previews it ([`held`],
//! [`super::path_preview`]). Full-screen programs and programs that take
//! the mouse get no marks, nor do rows a surface stands over (a chat).

use std::{
	fmt::Write as _,
	path::{Path, PathBuf},
};

use serde_json::{Value, json};
use stencil_math::Vec2;
use stencil_term::{Screen, SurfaceMode, SurfaceState};
use stencil_termview::{
	Grid,
	pathlink::{Found, at, breaks, expanded},
};
use stencil_ui::{
	Document, EventKind, Modifiers, NodeId, PointerButton, Tag, css::Property as P, gfx::Rect, ui,
};

use super::{
	Tern,
	file::{self, FileRef, Open, Where},
	phone,
	services::Capability,
};
use crate::{
	files::wire::EntryKind,
	pathlink::{self, Kind},
	session::hosts::{self, HostId},
};

pub(in crate::view) fn install(app: &mut Tern) {
	// Remote paths are asked of the Files service: its answers wake it.
	app.subscribe(app.stage.root(), &[Capability::Termlinks, Capability::Files], poll);
}

/// How long a click on a path whose existence is still being checked waits
/// to open it (ms).
const ARM_MS: f64 = 800.0;
/// The underline's distance above the cell's bottom edge, in cell heights
/// (just under the baseline at any font size).
const UNDERLINE_LIFT: f32 = 0.18;
/// The most visible rows one autowrapped line is read across: a path
/// longer than this many rows links only in part.
const MAX_ROWS: u16 = 8;
/// The most links one pane's visible rows are marked with on the phone
/// (each path among them is asked about once).
const MAX_MARKS: usize = 96;
/// How far around a mark's cells a finger still lands on it (px).
const SLOP: f32 = 6.0;

/// The terminal links' state.
#[derive(Default)]
pub struct TermLinks {
	/// The link modifier is held, as last reported.
	held:               bool,
	/// The pane body under the pointer.
	over:               Option<Over>,
	/// The path under the pointer, if any.
	target:             Target,
	/// A click owns its destination until the stat request completes.
	armed:              Option<PendingOpen>,
	/// Existence answers and the worker.
	exists:             pathlink::Exists,
	/// This machine's home directory (`~`), once needed.
	home:               Option<PathBuf>,
	/// Scratch: the path as written.
	written:            String,
	/// Scratch: a line the marks read.
	line:               Row,
	/// Reusable tooltip text.
	title:              String,
	/// Whether any pane currently has a phone `.tn-marks` overlay mounted.
	has_marks:          bool,
	/// The phone's link preview ([`super::path_preview`]).
	pub(super) preview: super::path_preview::Preview,
}

struct PendingOpen {
	until:    f64,
	pane:     u64,
	path:     Destination,
	fallback: Option<Destination>,
	beside:   bool,
}

struct Destination {
	file: FileRef,
	line: Option<u32>,
	col:  Option<u32>,
}

/// A link the phone marks: a path that exists or a URL ([`held`]).
#[derive(Clone, Debug)]
pub enum Link {
	/// A path, resolved for its pane.
	Path {
		/// Where it points.
		file:    FileRef,
		/// The path as the output wrote it.
		written: String,
		/// Line (1-based).
		line:    Option<u32>,
		/// Column (1-based).
		col:     Option<u32>,
	},
	/// A URL.
	Url {
		/// The URL.
		url:       String,
		/// An OSC 8 hyperlink, whose text need not show where it goes.
		hyperlink: bool,
	},
}

/// A link in a pane's visible rows.
#[derive(Debug)]
struct Mark {
	/// First visible row of its line.
	row:   u16,
	/// The screen's width in columns.
	width: u16,
	/// First cell relative to the beginning of the wrapped line.
	start: u32,
	/// Cell after the last.
	end:   u32,
	/// Only show an inner token if its wider path is missing.
	wider: Option<usize>,
	/// What it is.
	link:  Link,
}

/// Parsed links and hit targets live on the pane's underline layer.
#[derive(Default)]
struct PaneMarks {
	/// The base used to resolve the parsed paths.
	cwd:     PathBuf,
	/// The links found, shown or not.
	marks:   Vec<Mark>,
	/// The underline segments shown: the mark each is under, and its cells'
	/// viewport rect.
	segs:    Vec<(usize, Rect)>,
	/// Some path is still being checked.
	waiting: bool,
	/// The mark a finger is on.
	pressed: Option<usize>,
}

/// The pointer over a pane's body.
#[derive(Clone, Copy, Debug)]
struct Over {
	/// The pane.
	pane:  u64,
	/// Its `.tn-body`.
	body:  NodeId,
	/// Viewport point.
	x:     f32,
	/// Viewport point.
	y:     f32,
	/// Over the grid's cells (not a surface block, the scrollbar, the pill).
	cells: bool,
}

/// A visible line's text, across the rows it autowrapped over.
#[derive(Default)]
struct Row {
	/// Its characters.
	chars: Vec<char>,
	/// The first cell of each character, then where the
	/// last one ends.
	cells: Vec<u32>,
}

/// The link under the pointer.
#[derive(Default)]
struct Target {
	/// The pane containing the active path.
	pane:  Option<u64>,
	/// Origin and stride of the wrapped line containing the path.
	row:   u16,
	width: u16,
	/// First cell relative to the beginning of the wrapped line.
	start: u32,
	/// Cell after the last.
	end:   u32,
	/// Pointer index for a pending wider candidate. Only a press needs
	/// to resolve the original token before the pointer moves.
	token: Option<usize>,
	/// The machine it is on (its pane's host).
	host:  HostId,
	/// Where it points.
	path:  PathBuf,
	/// Line (1-based).
	line:  Option<u32>,
	/// Column (1-based).
	col:   Option<u32>,
}

#[derive(Clone, Copy)]
enum Input {
	Move(Over, Modifiers),
	Leave,
	Wheel,
	Down(Over, PointerButton, Modifiers, u32, bool),
	Lift(bool),
	Tap(f32, f32),
}

/// Whether `mods` hold the link modifier (the grid's own for URLs): the
/// platform's shortcut key, ⌘ on Apple systems, else Ctrl (which PC hosts
/// report as `primary`).
const fn link_mod(mods: Modifiers) -> bool {
	mods.primary
}

/// Mounts pane `pane`'s underline into its body and listens there (the
/// phone's marks mount theirs once [`fit`] places some).
pub fn attach(ui: &mut Document, body: NodeId, pane: u64) {
	underline(ui, body, false);
	ui.on_action(body, move |doc, &input: &Input| {
		super::defer_tracked(doc, move |app| match input {
			Input::Move(over, mods) => {
				hover(app, Some(over));
				let held = link_mod(mods);
				if held != app.links.held {
					set_held(app, held);
				} else if held {
					update(app);
				}
			},
			Input::Leave if app.links.over.is_some_and(|o| o.body == body) => hover(app, None),
			Input::Wheel if app.links.held => update(app),
			Input::Leave | Input::Wheel => {},
			Input::Down(over, button, mods, clicks, direct) => {
				if button == PointerButton::Primary && direct {
					touch_down(app, pane, over.x, over.y);
				}
				press(app, over, button, mods, clicks);
			},
			Input::Lift(kept) => lift(app, pane, kept),
			Input::Tap(x, y) => tap(app, pane, x, y),
		});
		true
	});
	let over = move |doc: &Document, ev: &stencil_ui::Event| Over {
		pane,
		body,
		x: ev.x,
		y: ev.y,
		cells: on_cells(doc, ev.target),
	};
	ui.on_event(body, EventKind::PointerMove, move |doc, ev| {
		doc.emit(body, Input::Move(over(doc, ev), ev.mods));
	});
	ui.on_event(body, EventKind::PointerLeave, move |doc, _| {
		doc.emit(body, Input::Leave);
	});
	ui.on_event(body, EventKind::Wheel, move |doc, _| {
		doc.emit(body, Input::Wheel);
	});
	ui.on_event(body, EventKind::PointerDown, move |doc, ev| {
		doc.emit(
			body,
			Input::Down(over(doc, ev), ev.button, ev.mods, ev.clicks, doc.direct(ev.pointer)),
		);
	});
	ui.on_event(body, EventKind::PointerUp, move |doc, _| {
		doc.emit(body, Input::Lift(true));
	});
	ui.on_event(body, EventKind::PointerCancel, move |doc, _| {
		doc.emit(body, Input::Lift(false));
	});
	ui.on_event(body, EventKind::Click, move |doc, ev| {
		doc.emit(body, Input::Tap(ev.x, ev.y));
	});
}

/// Whether `target` is the grid's cells rather than surface content, the
/// scrollbar, the back-to-live pill or a touch control over the cells.
fn on_cells(ui: &Document, target: NodeId) -> bool {
	for node in ui.inclusive_ancestors(target) {
		if ["tv-block", "tv-dock", "tv-layer", "tv-cover", "tv-bar", "tv-back", "tv-chip", "tv-step"]
			.iter()
			.any(|c| ui.has_class(node, c))
		{
			return false;
		}
		if ui.has_class(node, "tv") {
			return true;
		}
	}
	false
}

/// The modifiers changed (a key press or release, the window losing
/// focus): the underline follows without the pointer moving.
pub fn modifiers(app: &mut Tern, mods: Modifiers) {
	let held = link_mod(mods);
	if held != app.links.held {
		set_held(app, held);
	}
}

/// The link modifier went down (a new hover: existence is asked afresh) or
/// up.
fn set_held(app: &mut Tern, held: bool) {
	if held {
		app.links.exists.forget();
	}
	app.links.held = held;
	update(app);
}

/// Stage changes can retire a grid or turn the phone shell off.
pub fn sync(app: &mut Tern) {
	if !phone::on(app) && app.links.has_marks {
		for (_, root, _) in app.stage.grid_handles() {
			if let Some(layer) = marks_layer(&app.ui, root) {
				app.ui.remove(layer);
			}
		}
		app.links.has_marks = false;
	}
	if app.links.held {
		update(app);
	}
}

/// The worker answered: the underline shows (or not), a click that waited
/// opens and the phone's marks follow; the link preview takes the lines it
/// read.
pub fn poll(app: &mut Tern) {
	if app.links.exists.poll() {
		answered(app);
	}
	super::path_preview::poll(app);
}

/// Another machine's file hub answered stat request `ticket` (`kind`:
/// what the path is, `None` when there is nothing readable): as
/// [`poll`]. False when the request was not a link's.
pub fn answer(app: &mut Tern, ticket: u64, kind: Option<EntryKind>) -> bool {
	let kind = match kind {
		Some(EntryKind::Dir) => Kind::Dir,
		Some(EntryKind::File | EntryKind::Other) => Kind::File,
		None => Kind::Missing,
	};
	if !app.links.exists.answer(ticket, kind) {
		return false;
	}
	answered(app);
	true
}

impl PendingOpen {
	/// The pointer may have moved since the click. Only use the token
	/// captured at press time, and only after a negative answer.
	fn resolve(&mut self, exists: &pathlink::Exists) -> Option<Kind> {
		let file = &self.path.file;
		let kind = exists.get(file.host, &file.path)?;
		if kind == Kind::Missing
			&& let Some(token) = self.fallback.take()
		{
			self.path = token;
			let file = &self.path.file;
			return exists.get(file.host, &file.path);
		}
		Some(kind)
	}
}

/// An existence answer arrived: a click that waited opens, and the
/// underline follows.
fn answered(app: &mut Tern) {
	if let Some(mut open) = app.links.armed.take()
		&& app.ui.now <= open.until
		&& app.session.pane(open.pane).is_some()
	{
		if let Some(kind) = open.resolve(&app.links.exists) {
			let Destination { file, line, col } = open.path;
			open_path(app, open.pane, file, (line, col), kind, open.beside);
		} else {
			app.links.armed = Some(open);
		}
	}
	if phone::on(app) {
		fit(app);
	}
	if app.links.held {
		update(app);
	}
}

/// A press on pane `over.pane`'s body: with the link modifier, on a path
/// that exists, opens it.
fn press(app: &mut Tern, over: Over, button: PointerButton, mods: Modifiers, clicks: u32) {
	if button != PointerButton::Primary || !link_mod(mods) || clicks > 1 {
		return;
	}
	hover(app, Some(over));
	if app.links.held {
		update(app);
	} else {
		set_held(app, true);
	}
	let links = &app.links;
	let t = &links.target;
	if t.pane != Some(over.pane) {
		return;
	}
	let file = FileRef { host: t.host, path: t.path.clone() };
	let (line, col) = (t.line, t.col);
	app.links.armed = None;
	if let Some(kind) = app.links.exists.get(file.host, &file.path) {
		open_path(app, over.pane, file, (line, col), kind, mods.alt);
		return;
	}
	// Both requests share the click deadline. Ask in parallel, but
	// never let a faster token answer override the wider path.
	let fallback = app.links.target.token.and_then(|i| {
		let row = app.ui.state::<Row>(over.body)?;
		let cwd = &app.session.pane(over.pane)?.dir.path;
		let home = host_home(file.host, &mut app.links.home);
		row.destination(i, file.host, cwd, home, &mut app.links.written)
	});
	if let Some(token) = &fallback {
		let file = &token.file;
		app.links
			.exists
			.ask(file.host, &file.path, |_| app.files.stat(file));
	}
	app.links.armed = Some(PendingOpen {
		until: app.ui.now + ARM_MS,
		pane: over.pane,
		path: Destination { file, line, col },
		fallback,
		beside: mods.alt,
	});
}

/// Opens `file`, linked in pane `pane`, as ⌘-click does: a file in a file
/// block at the line and column given (`beside`: a split beside the pane),
/// a directory in the Files pane.
pub(super) fn open_path(
	app: &mut Tern,
	pane: u64,
	file: FileRef,
	(line, col): (Option<u32>, Option<u32>),
	kind: Kind,
	beside: bool,
) {
	match kind {
		Kind::File => {
			app.session.focus(pane);
			// A plugin may handle the open without rendering the focus change.
			app.edited();
			let how = if beside {
				Where::Beside
			} else {
				Where::Default
			};
			let open = Open { file, line, col, how };
			file::open_from(app, open, crate::plugins::Origin::Link);
		},
		Kind::Dir => super::files::open_dir(app, &file),
		Kind::Missing => {},
	}
}

fn underline(ui: &mut Document, body: NodeId, active: bool) {
	ui!(retain ui, body => <div class="tn-link" class:on={active} aria-hidden="true"/>);
	ui.toggle_class(body, "link", active);
	if !active {
		ui.remove_attr(body, "title");
	}
}

fn hover(app: &mut Tern, next: Option<Over>) {
	if let Some(old) = app.links.over
		&& next.is_none_or(|o| o.body != old.body)
	{
		clear(app, old);
	}
	app.links.over = next;
}

fn clear(app: &mut Tern, over: Over) {
	app.links.target.pane = None;
	if app.ui.contains(over.body) && app.ui.has_class(over.body, "link") {
		underline(&mut app.ui, over.body, false);
		if let Some(handle) = app.stage.grid_handle(over.pane) {
			handle.with_grid(&mut app.ui, |grid, ui| grid.set_links(ui, &[]));
		}
	}
}

/// The grid owns the painted cells. A fresh hit test also tracks layout-only
/// changes such as a split moving underneath a stationary pointer.
fn update(app: &mut Tern) {
	let Some(over) = app.links.over else { return };
	if !app.ui.contains(over.body) {
		hover(app, None);
		return;
	}
	if !app.links.held || !over.cells || find(app, over).is_none() {
		clear(app, over);
		return;
	}
	let Tern { stage, links, ui, session, files, .. } = app;
	let t = &links.target;
	match links.exists.get(t.host, &t.path) {
		Some(Kind::File | Kind::Dir) => {
			let Some(handle) = stage.grid_handle(over.pane) else {
				return;
			};
			let mut cells = [(0, 0, 0); MAX_ROWS as usize];
			let mut count = 0;
			let width = u32::from(t.width);
			let mut at = t.start;
			while at < t.end {
				let (row, col) = (at / width, at % width);
				let stop = t.end.min((row + 1) * width);
				cells[count] = (t.row + row as u16, col as u16, (stop - at) as u16);
				count += 1;
				at = stop;
			}
			handle.with_grid(ui, |grid, ui| grid.set_links(ui, &cells[..count]));
			underline(ui, over.body, true);
			let title = &mut links.title;
			title.clear();
			let _ = write!(title, "{}", t.path.display());
			if let Some(line) = t.line {
				let _ = write!(title, ":{line}");
				if let Some(col) = t.col {
					let _ = write!(title, ":{col}");
				}
			}
			ui.patch_attr(over.body, "title", title.as_str());
		},
		kind => {
			if kind.is_none() {
				#[cfg(native)]
				if !links.exists.started() {
					links.exists.start(session.waker_for(Capability::Termlinks));
				}
				let _ = session;
				let host = t.host;
				links
					.exists
					.ask(host, &t.path, |path| files.stat(&FileRef { host, path: path.to_path_buf() }));
			}
			if ui.has_class(over.body, "link") {
				underline(ui, over.body, false);
				if let Some(handle) = stage.grid_handle(over.pane) {
					handle.with_grid(ui, |grid, ui| grid.set_links(ui, &[]));
				}
			}
		},
	}
}

/// Cache the parser's scratch on this body, not the last visual location.
fn find(app: &mut Tern, over: Over) -> Option<()> {
	let Tern { ui, stage, session, links, .. } = app;
	let handle = stage.grid_handle(over.pane)?;
	let pane = session.pane(over.pane)?;
	// A directory on yet another machine (ssh from the pane): nothing
	// here can reach its files.
	if pane.dir.host.is_some() {
		return None;
	}
	let host = hosts::host_of(pane.id);
	let screen = pane.term.as_ref().or(pane.ended.as_ref())?.screen();
	let (row, col) = handle
		.with_grid(ui, |grid, ui| cell_at(ui, grid, screen, over.x, over.y))
		.flatten()?;
	// A URL (plain or OSC 8) is the grid's to open.
	if screen.url_at(row, col).is_some() {
		return None;
	}
	let (first, rows) = wrapped_span(screen, row);
	let width = screen.cols();
	ui.memo::<Row, _>(over.body, (screen.version(), screen.display_offset(), first), |ui, body| {
		if ui.state::<Row>(body).is_none() {
			ui.set_state(body, Row::default());
		}
		ui.state_mut::<Row>(body).unwrap().read(screen, first, rows);
	});
	let text = ui.state::<Row>(over.body)?;
	let i = text.index(u32::from(row - first) * u32::from(width) + u32::from(col))?;
	let home = host_home(host, &mut links.home);
	let t = &mut links.target;
	let link = t.locate(text, i, host, &pane.dir.path, home, &mut links.written, &links.exists)?;
	t.pane = Some(over.pane);
	t.row = first;
	t.width = width;
	t.start = text.cells[link.span.start];
	t.end = text.cells[link.span.end];
	t.host = host;
	t.line = link.line;
	t.col = link.col;
	Some(())
}

/// Another machine's `~` stays as written: its hub expands it.
fn host_home(host: HostId, home: &mut Option<PathBuf>) -> &Path {
	if hosts::on_this_machine(host) {
		home.get_or_insert_with(crate::session::home_dir).as_path()
	} else {
		Path::new("~")
	}
}

impl Row {
	fn destination(
		&self,
		i: usize,
		host: HostId,
		cwd: &Path,
		home: &Path,
		written: &mut String,
	) -> Option<Destination> {
		let token = at(&self.chars, i)?;
		let mut path = PathBuf::new();
		written.clear();
		written.extend(&self.chars[token.path]);
		pathlink::resolve_in(&mut path, host, written, cwd, home);
		Some(Destination { file: FileRef { host, path }, line: token.line, col: token.col })
	}
}

impl Target {
	/// Pending is not missing: a click must wait for the wider path even if
	/// the pointer leaves the row before the answer arrives.
	fn locate(
		&mut self,
		text: &Row,
		i: usize,
		host: HostId,
		cwd: &Path,
		home: &Path,
		written: &mut String,
		exists: &pathlink::Exists,
	) -> Option<Found> {
		let mut resolve = |path: &mut PathBuf, link: &Found| {
			written.clear();
			written.extend(&text.chars[link.path.clone()]);
			pathlink::resolve_in(path, host, written, cwd, home);
		};
		self.token = None;
		if let Some(wider) = expanded(&text.chars).find(|f| f.span.contains(&i)) {
			resolve(&mut self.path, &wider);
			match exists.get(host, &self.path) {
				Some(Kind::Missing) => {},
				Some(_) => return Some(wider),
				None => {
					self.token = Some(i);
					return Some(wider);
				},
			}
		}
		let token = at(&text.chars, i)?;
		resolve(&mut self.path, &token);
		Some(token)
	}
}

/// The visible rows of the line visible row `row` is on, joining rows the
/// terminal autowrapped: the first and how many (at most [`MAX_ROWS`]).
fn wrapped_span(screen: &Screen, row: u16) -> (u16, u16) {
	let mut first = row;
	while first > 0 && row - first + 1 < MAX_ROWS && screen.wrapped(first - 1) {
		first -= 1;
	}
	let mut last = row;
	while last + 1 < screen.rows() && last - first + 1 < MAX_ROWS && screen.wrapped(last) {
		last += 1;
	}
	(first, last - first + 1)
}

/// The visible cell under viewport point (`x`, `y`) of `grid`.
fn cell_at(ui: &mut Document, grid: &Grid, screen: &Screen, x: f32, y: f32) -> Option<(u16, u16)> {
	let (rows, cols) = (screen.rows(), screen.cols());
	let first = grid.cell_rect(ui, 0, 0, 1)?;
	if first.w <= 0.0 || first.h <= 0.0 || rows == 0 {
		return None;
	}
	let col = ((x - first.x) / first.w).floor();
	if col < 0.0 || col >= f32::from(cols) {
		return None;
	}
	let on = |ui: &mut Document, row: u16| {
		grid
			.cell_rect(ui, row, 0, 1)
			.map(|r| (r.y <= y, y < r.y + r.h))
	};
	// Rows of one height: the row is a division away; surface blocks
	// between rows make it a search.
	let guess = ((y - first.y) / first.h)
		.floor()
		.clamp(0.0, f32::from(rows - 1)) as u16;
	let row = if on(ui, guess)? == (true, true) {
		guess
	} else {
		let (mut lo, mut hi) = (0, rows);
		while lo + 1 < hi {
			let mid = lo.midpoint(hi);
			if on(ui, mid)?.0 {
				lo = mid;
			} else {
				hi = mid;
			}
		}
		(on(ui, lo)? == (true, true)).then_some(lo)?
	};
	Some((row, col as u16))
}

impl Row {
	/// Reads the visible rows of a wrapped line, one after another.
	fn read(&mut self, screen: &Screen, first: u16, rows: u16) {
		self.chars.clear();
		self.cells.clear();
		let mut next = 0u32;
		for r in 0..rows {
			// A row's unreported tail (the blank a wide character left when it
			// wrapped) is not text: the next row's text follows on directly.
			let base = u32::from(r) * u32::from(screen.cols());
			next = next.max(base);
			for run in screen.runs(first + r) {
				let col = base + u32::from(run.col);
				// Cells no run reports (a wide block's others) read as blanks.
				while next < col {
					self.chars.push(' ');
					self.cells.push(next);
					next += 1;
				}
				next = col + u32::from(run.cols);
				if run.multicell.is_some() {
					self.chars.push(' ');
					self.cells.push(col);
					continue;
				}
				// Wide characters take two columns: where the run is wider than
				// its characters, non-ASCII ones are taken as the wide ones.
				let count = run.text.chars().count();
				let mut wide = usize::from(run.cols).saturating_sub(count);
				let mut at = col;
				for c in run.text.chars() {
					self.chars.push(c);
					self.cells.push(at);
					at += if zero_width(c) {
						0
					} else if wide > 0 && !c.is_ascii() {
						wide -= 1;
						2
					} else {
						1
					};
				}
			}
		}
		self.cells.push(next);
	}

	/// The character at the given cell of this line.
	fn index(&self, cell: u32) -> Option<usize> {
		let starts = &self.cells[..self.chars.len()];
		let i = starts.partition_point(|&c| c <= cell).checked_sub(1)?;
		(cell < self.cells[i + 1].max(starts[i] + 1)).then_some(i)
	}
}

/// Whether `c` takes no column of its own (combining marks, joiners,
/// variation selectors).
const fn zero_width(c: char) -> bool {
	matches!(c, '\u{0300}'..='\u{036F}' | '\u{200B}'..='\u{200F}' | '\u{20D0}'..='\u{20FF}' | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}')
}

/// Whether a check is under way for the link under the pointer, or for a
/// path the phone would mark (scenarios wait for the answers).
pub fn pending(app: &Tern) -> bool {
	let links = &app.links;
	let t = &links.target;
	(links.held && t.pane.is_some() && links.exists.get(t.host, &t.path).is_none())
		|| links
			.armed
			.as_ref()
			.is_some_and(|open| app.ui.now <= open.until)
		|| app.stage.grid_handles().any(|(_, root, _)| {
			marks_layer(&app.ui, root)
				.and_then(|layer| app.ui.state::<PaneMarks>(layer))
				.is_some_and(|m| m.waiting)
		})
}

/// The link under the pointer for the `state` JSON: its pane, path,
/// position, what it names and whether it is underlined.
pub fn state(app: &Tern) -> Value {
	let links = &app.links;
	let t = &links.target;
	let Some(pane) = t.pane.filter(|_| links.held) else {
		return Value::Null;
	};
	let width = u32::from(t.width).max(1);
	json!({
		"pane": pane,
		"row": u32::from(t.row) + t.start / width,
		"from": t.start % width,
		"cols": t.end - t.start,
		"rows": (t.end.max(t.start + 1) - 1) / width - t.start / width + 1,
		"path": t.path.to_string_lossy(),
		"line": t.line,
		"col": t.col,
		"host": t.host,
		"kind": links.exists.get(t.host, &t.path).map(|k| format!("{k:?}").to_lowercase()),
		"underlined": links.over.is_some_and(|o| app.ui.contains(o.body) && app.ui.has_class(o.body, "link")),
	})
}

impl PaneMarks {
	/// The mark under viewport point (`x`, `y`), give or take [`SLOP`].
	fn at(&self, x: f32, y: f32) -> Option<usize> {
		self
			.segs
			.iter()
			.find(|(_, r)| {
				r.x - SLOP <= x && x < r.x + r.w + SLOP && r.y - SLOP <= y && y < r.y + r.h + SLOP
			})
			.map(|&(k, _)| k)
	}

	/// The viewport rect around mark `k`'s cells, all rows of it.
	fn rect(&self, k: usize) -> Option<Rect> {
		self
			.segs
			.iter()
			.filter(|(m, _)| *m == k)
			.map(|&(_, r)| r)
			.reduce(|a, b| a.union(&b))
	}

	/// Marks mark `k` (or none) as the one a finger is on: its underline
	/// brightens.
	fn press(&mut self, ui: &mut Document, layer: NodeId, k: Option<usize>) {
		self.pressed = k;
		for (i, &(m, _)) in self.segs.iter().enumerate() {
			if let Some(seg) = ui.children(layer).get(i).copied() {
				ui.toggle_class(seg, "down", k == Some(m));
			}
		}
	}

	/// Places an underline under every mark whose path exists and every
	/// URL, a segment per row it covers; notes whether a path is still
	/// being checked.
	fn place(&mut self, ui: &mut Document, grid: &Grid, exists: &pathlink::Exists, offset: usize) {
		self.segs.clear();
		self.waiting = false;
		for (k, mark) in self.marks.iter().enumerate() {
			if !mark.eligible(&self.marks, exists) {
				continue;
			}
			if let Link::Path { file, .. } = &mark.link {
				match exists.get(file.host, &file.path) {
					Some(Kind::File | Kind::Dir) => {},
					Some(Kind::Missing) => continue,
					None => {
						self.waiting = true;
						continue;
					},
				}
			}
			let width = u32::from(mark.width.max(1));
			let mut at = mark.start;
			while at < mark.end {
				let (row, col) = (at / width, at % width);
				let stop = mark.end.min((row + 1) * width);
				let Some(row) = u16::try_from(row)
					.ok()
					.and_then(|r| mark.row.checked_add(r))
				else {
					break;
				};
				// A row a chat, a block or the dock stands over gets no mark:
				// its text doesn't show.
				if grid.row_shows(ui, row, offset)
					&& let Some(r) = cells(ui, grid, row, col, stop - at)
				{
					self.segs.push((k, r));
				}
				at = stop;
			}
		}
		if self.pressed.is_some_and(|k| k >= self.marks.len()) {
			self.pressed = None;
		}
	}
}

/// The viewport rect of `cols` cells from column `col` of visible row `row`.
fn cells(ui: &mut Document, grid: &Grid, row: u16, col: u32, cols: u32) -> Option<Rect> {
	grid.cell_rect(ui, row, u16::try_from(col).ok()?, u16::try_from(cols).ok()?)
}

/// Marks in this pane are released with their grid. A stage can also move
/// a pane without replacing it, so no window-side registry is needed.
fn body_of(ui: &Document, root: NodeId) -> Option<NodeId> {
	ui.children(root)
		.iter()
		.copied()
		.find(|&n| ui.has_class(n, "tn-body"))
}

fn marks_layer(ui: &Document, root: NodeId) -> Option<NodeId> {
	let body = body_of(ui, root)?;
	ui.children(body)
		.iter()
		.copied()
		.find(|&n| ui.has_class(n, "tn-marks"))
}

fn layer_of(app: &Tern, pane: u64) -> Option<NodeId> {
	marks_layer(&app.ui, app.stage.pane_root(pane)?)
}

/// Lay out the visible links after the grid follows its viewport. Parsing
/// depends only on terminal text and scrolling, not on this frame's geometry.
pub fn fit(app: &mut Tern) {
	if !phone::on(app) {
		if app.links.held && app.links.over.is_some() {
			update(app);
		}
		return;
	}
	let Tern { stage, ui, session, links, files, .. } = app;
	let mut any_marks = false;
	for (id, root, handle) in stage.grid_handles() {
		let Some(body) = body_of(ui, root) else {
			continue;
		};
		let b = ui.rect(body).raw();
		let vp = ui.viewport;
		let visible =
			b.w > 0.0 && b.h > 0.0 && b.x < vp.w && b.y < vp.h && b.x + b.w > 0.0 && b.y + b.h > 0.0;
		let target = session.pane(id).filter(|_| visible).and_then(|pane| {
			let screen = pane.term.as_ref().or(pane.ended.as_ref())?.screen();
			marked(screen).then_some((pane, screen))
		});
		let Some((pane, screen)) = target else {
			if let Some(layer) = marks_layer(ui, root) {
				ui.remove(layer);
			}
			continue;
		};
		any_marks = true;
		let layer = ui!(retain ui, body => <div class="tn-marks" aria-hidden="true"/>);
		if ui.state::<PaneMarks>(layer).is_none() {
			super::path_preview::attach(ui, layer);
			ui.set_state(layer, PaneMarks::default());
		}
		let mut m = std::mem::take(ui.state_mut::<PaneMarks>(layer).unwrap());
		let host = hosts::host_of(id);
		let home = host_home(host, &mut links.home);
		let cwd = pane.dir.host.is_none().then_some(pane.dir.path.as_path());
		let offset = screen.display_offset();
		let parsed =
			ui.memo::<PaneMarks, _>(layer, (screen.version(), offset, cwd.is_some()), |_, _| {
				scan(&mut m.marks, &mut links.line, &mut links.written, screen, host, cwd, home);
			});
		// An OSC 7 change can leave every run unchanged. Re-resolve the
		// parsed paths without scanning any rows or re-reading URLs.
		if let Some(cwd) = cwd
			&& m.cwd != cwd
		{
			if !parsed {
				for mark in &mut m.marks {
					if let Link::Path { file, written, .. } = &mut mark.link {
						pathlink::resolve_in(&mut file.path, host, written, cwd, home);
					}
				}
			}
			m.cwd.clone_from(&pane.dir.path);
		}
		for mark in &m.marks {
			if mark.eligible(&m.marks, &links.exists)
				&& let Link::Path { file, .. } = &mark.link
				&& links.exists.get(host, &file.path).is_none()
			{
				#[cfg(native)]
				if !links.exists.started() {
					links.exists.start(session.waker_for(Capability::Termlinks));
				}
				links.exists.ask(host, &file.path, |path| {
					files.stat(&FileRef { host, path: path.to_path_buf() })
				});
			}
		}
		if !m.marks.is_empty() || parsed {
			handle.with_grid(ui, |grid, ui| m.place(ui, grid, &links.exists, offset));
			segments(ui, layer, b, &m);
		}
		ui.set_state(layer, m);
	}
	links.has_marks = any_marks;
}

/// One retained segment per occupied row of a mark. Geometry is expressed
/// relative to the body; hit testing stays in viewport coordinates.
fn segments(ui: &mut Document, layer: NodeId, body: Rect, marks: &PaneMarks) {
	let patch = |ui: &mut Document, node, _: &(u16, u32, usize), &(k, r): &(usize, Rect)| {
		ui!(patch ui, node =>
			<span class:url={matches!(marks.marks[k].link, Link::Url { .. })}
				class:down={marks.pressed == Some(k)}/>
		);
		ui.style(node)
			.set(P::Left, r.x - body.x)
			.set(P::Top, r.y - body.y + r.h * (1.0 - UNDERLINE_LIFT))
			.set(P::Width, r.w);
	};
	let mut previous = None;
	let mut line = 0;
	ui.reconcile_children(
		layer,
		marks.segs.iter().map(|&(k, r)| {
			line = if previous == Some(k) { line + 1 } else { 0 };
			previous = Some(k);
			let mark = &marks.marks[k];
			(layer, (mark.row, mark.start, line), (k, r))
		}),
		|ui, parent, key, r| {
			let node = ui.create(Tag::Span);
			ui.append(parent, node);
			patch(ui, node, key, r);
			node
		},
		patch,
	);
}

/// Whether the phone marks the links in `screen`'s rows: not for a
/// full-screen program or one that takes the mouse, nor while a surface
/// stands over the grid (a screen surface covering the pane, a live inline
/// one owning it: a chat's transcript and composer show where the rows'
/// text would).
fn marked(screen: &Screen) -> bool {
	!screen.alt_screen()
		&& !screen.mouse_reporting()
		&& screen.surfaces().live().is_none_or(|s| {
			s.mode() != SurfaceMode::Screen
				&& !(s.mode() == SurfaceMode::Inline && s.state() == SurfaceState::Live)
		})
}

impl Mark {
	fn eligible(&self, marks: &[Self], exists: &pathlink::Exists) -> bool {
		let Some(k) = self.wider else { return true };
		let Link::Path { file, .. } = &marks[k].link else {
			return false;
		};
		exists.get(file.host, &file.path) == Some(Kind::Missing)
	}
}

/// Reads `screen`'s visible rows into `out`: each URL, and each
/// path (resolved against `cwd` and `home` on `host`; none without `cwd`)
/// with a separator, a position or explicit quotes. At most
/// [`MAX_MARKS`].
fn scan(
	out: &mut Vec<Mark>,
	line: &mut Row,
	written: &mut String,
	screen: &Screen,
	host: HostId,
	cwd: Option<&Path>,
	home: &Path,
) {
	out.clear();
	let rows = screen.rows();
	let width = u32::from(screen.cols().max(1));
	let mut r = 0;
	// A wider path and the tokens it replaces share capacity. Paths with
	// no original token use only the slots left after scanning.
	let mut limit = MAX_MARKS;
	let mut extra = Vec::new();
	while r < rows && out.len() < limit {
		let mut last = r;
		while last + 1 < rows && last - r + 1 < MAX_ROWS && screen.wrapped(last) {
			last += 1;
		}
		line.read(screen, r, last - r + 1);
		let chars = &line.chars;
		let cells = &line.cells;
		let mark = |start: usize, end: usize, link: Link| Mark {
			row: r,
			width: screen.cols(),
			start: cells[start],
			end: cells[end],
			wider: None,
			link,
		};
		let url_at = |at: usize| {
			let cell = cells[at];
			let row = r.checked_add(u16::try_from(cell / width).ok()?)?;
			screen.url_at(row, u16::try_from(cell % width).ok()?)
		};
		// URLs first: what they hold is no path.
		let urls = out.len();
		let mut j = 0;
		while j < chars.len() && out.len() < limit {
			if !chars[j..].starts_with(&[':', '/', '/']) {
				// A URL written without a scheme starts a word; the screen
				// tells which are (and opens them with the `http://` it adds).
				if (j == 0 || !chars[j - 1].is_alphanumeric())
					&& chars[j].is_ascii_alphanumeric()
					&& let Some(url) = url_at(j).filter(|u| !u.hyperlink)
					&& let Some(text) = url.url.strip_prefix("http://")
				{
					// Its cells are the text matched, not the URL's length; a
					// URL the screen continued past this line ends with it.
					let n = chars[j..]
						.iter()
						.zip(text.chars())
						.take_while(|&(&a, b)| a == b)
						.count();
					if n > 0 && (n == text.chars().count() || j + n == chars.len()) {
						out.push(mark(j, j + n, Link::Url { url: url.url, hyperlink: false }));
						j += n;
						continue;
					}
				}
				j += 1;
				continue;
			}
			let mut s = j;
			while s > 0
				&& (chars[s - 1].is_ascii_alphanumeric() || matches!(chars[s - 1], '+' | '-' | '.'))
			{
				s -= 1;
			}
			let url = (s < j).then(|| url_at(s)).flatten();
			let Some(url) = url else {
				j += 3;
				continue;
			};
			let end = (s + url.url.chars().count()).clamp(j + 3, chars.len());
			out.push(mark(s, end, Link::Url { url: url.url, hyperlink: url.hyperlink }));
			j = end;
		}
		let Some(cwd) = cwd else {
			r = last + 1;
			continue;
		};
		let mut path_mark = |found: Found| {
			written.clear();
			written.extend(&chars[found.path]);
			let mut path = PathBuf::new();
			pathlink::resolve_in(&mut path, host, written, cwd, home);
			let link = Link::Path {
				file:    FileRef { host, path },
				written: written.clone(),
				line:    found.line,
				col:     found.col,
			};
			mark(found.span.start, found.span.end, link)
		};
		let paths = out.len();
		let mut i = 0;
		while i < chars.len() && out.len() < limit {
			if breaks(chars[i]) {
				i += 1;
				continue;
			}
			if let Some(url) = out[urls..paths].iter().find(|u| {
				let at = cells[i];
				u.start <= at && at < u.end
			}) {
				let end = url.end;
				while i < chars.len() && cells[i] < end {
					i += 1;
				}
				continue;
			}
			let Some(found) = at(chars, i) else {
				while i < chars.len() && !breaks(chars[i]) {
					i += 1;
				}
				continue;
			};
			i = found.span.end;
			let path = &chars[found.path.clone()];
			if (found.line.is_some() || path.iter().any(|&c| matches!(c, '/' | '\\')))
				&& !path.iter().all(|&c| matches!(c, '/' | '\\' | '.' | '~'))
			{
				out.push(path_mark(found));
			}
		}
		let end = out.len();
		let mut token = paths;
		for found in expanded(chars) {
			let start = cells[found.span.start];
			let stop = cells[found.span.end];
			if out[urls..paths]
				.iter()
				.any(|url| url.start < stop && start < url.end)
			{
				continue;
			}
			while token < end && out[token].start < start {
				token += 1;
			}
			if token < end && out[token].start < stop {
				let parent = out.len();
				while token < end && out[token].start < stop {
					out[token].wider = Some(parent);
					token += 1;
				}
				out.push(path_mark(found));
				limit += 1;
			} else if extra.len() < limit - out.len() {
				extra.push(path_mark(found));
			}
		}
		r = last + 1;
	}
	out.extend(extra.into_iter().take(limit - out.len()));
}

/// A finger landed at (`x`, `y`) on pane `pane`'s body: the mark under it
/// brightens.
fn touch_down(app: &mut Tern, pane: u64, x: f32, y: f32) {
	let Some(layer) = layer_of(app, pane) else {
		return;
	};
	if let Some(mut m) = app.ui.take_state::<PaneMarks>(layer) {
		let k = m.at(x, y);
		m.press(&mut app.ui, layer, k);
		app.ui.set_state(layer, m);
	}
}

/// The finger lifted (`kept`: as a tap may, the click to come opens the
/// mark) or panned away: the underline dims back.
fn lift(app: &mut Tern, pane: u64, kept: bool) {
	let Some(layer) = layer_of(app, pane) else {
		return;
	};
	if let Some(mut m) = app.ui.take_state::<PaneMarks>(layer) {
		if let Some(k) = m.pressed {
			m.press(&mut app.ui, layer, None);
			if kept {
				m.pressed = Some(k);
			}
		}
		app.ui.set_state(layer, m);
	}
}

/// A tap on pane `pane`'s body: on the mark the finger went down on, opens
/// it.
fn tap(app: &mut Tern, pane: u64, x: f32, y: f32) {
	let Some(layer) = layer_of(app, pane) else {
		return;
	};
	let Some(m) = app.ui.state_mut::<PaneMarks>(layer) else {
		return;
	};
	let Some(k) = m.pressed.take() else {
		return;
	};
	if m.at(x, y) != Some(k) {
		return;
	}
	let link = m.marks[k].link.clone();
	open_link(app, pane, &link);
}

/// Opens `link`, marked in pane `pane`: a path as ⌘-click does, a URL as
/// the grid does (an OSC 8 one after [`super::ask::hyperlink`]).
pub(super) fn open_link(app: &mut Tern, pane: u64, link: &Link) {
	match link {
		Link::Path { file, line, col, .. } => {
			let kind = kind(app, file).unwrap_or(Kind::File);
			open_path(app, pane, file.clone(), (*line, *col), kind, false);
		},
		Link::Url { url, hyperlink: true } => {
			super::open_hyperlink(app, pane, url, Modifiers::default())
		},
		Link::Url { url, hyperlink: false } => super::open_url(app, pane, url, Modifiers::default()),
	}
}

/// What `file` names, when known.
pub(super) fn kind(app: &Tern, file: &FileRef) -> Option<Kind> {
	app.links.exists.get(file.host, &file.path)
}

/// The middle of the first underline of the first link the phone marks in
/// pane `id` whose path (as written) or URL holds `text` (scenarios hold
/// it).
pub fn mark_point(app: &Tern, id: u64, text: &str) -> Option<Vec2> {
	let m = app.ui.state::<PaneMarks>(layer_of(app, id)?)?;
	m.segs.iter().find_map(|&(k, r)| {
		let found = match &m.marks[k].link {
			Link::Path { written, .. } => written.contains(text),
			Link::Url { url, .. } => url.contains(text),
		};
		found.then_some(r.center())
	})
}

/// Whether the phone marks a link at viewport point (`x`, `y`) of the grid
/// rooted at `grid`, as [`held`] finds it: read while a long press is
/// dispatched, before the grid selects the word there.
pub(super) fn marked_at(doc: &Document, grid: NodeId, x: f32, y: f32) -> bool {
	doc.closest(grid, ".tn-pane")
		.and_then(|pane| marks_layer(doc, pane))
		.and_then(|layer| doc.state::<PaneMarks>(layer))
		.is_some_and(|m| m.at(x, y).is_some())
}

/// The link the phone marks under viewport point (`x`, `y`) of pane `id`,
/// and the viewport rect around its cells; the finger's press on it ends.
pub fn held(app: &mut Tern, id: u64, x: f32, y: f32) -> Option<(Link, Rect)> {
	let layer = layer_of(app, id)?;
	let mut m = app.ui.take_state::<PaneMarks>(layer)?;
	m.press(&mut app.ui, layer, None);
	let hit = m
		.at(x, y)
		.and_then(|k| Some((m.marks[k].link.clone(), m.rect(k)?)));
	app.ui.set_state(layer, m);
	hit
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The URL marks [`scan`] finds on a 30×3 screen showing `text`: their
	/// first and after-last cells and URLs.
	fn urls(text: &str) -> Vec<(u32, u32, String)> {
		let mut screen = Screen::new(30, 3);
		screen.feed(text.as_bytes());
		scanned(&screen)
			.into_iter()
			.filter_map(|m| match m.link {
				Link::Url { url, .. } => Some((m.start, m.end, url)),
				Link::Path { .. } => None,
			})
			.collect()
	}

	/// The marks the phone draws over `screen`'s rows, as [`fit`]
	/// reads them.
	fn scanned(screen: &Screen) -> Vec<Mark> {
		let mut out = Vec::new();
		if !marked(screen) {
			return out;
		}
		let (mut line, mut written) = (Row::default(), String::new());
		scan(&mut out, &mut line, &mut written, screen, hosts::LOCAL, None, Path::new("/"));
		out
	}

	#[test]
	fn quoted_diagnostic_falls_back_on_desktop_and_phone() {
		let message = r#"error: "cannot open ./src/main.rs""#;
		let mut screen = Screen::new(80, 1);
		screen.feed(message.as_bytes());
		let mut row = Row::default();
		let host = 3;
		let cwd = Path::new("/project");
		let mut written = String::new();
		let mut marks = Vec::new();
		scan(&mut marks, &mut row, &mut written, &screen, host, Some(cwd), cwd);
		let i = message.find("main").unwrap();
		let mut target = Target::default();
		let mut exists = pathlink::Exists::default();
		let locate = |target: &mut Target, exists: &pathlink::Exists| {
			target
				.locate(&row, i, host, cwd, cwd, &mut String::new(), exists)
				.unwrap()
		};
		let wide = locate(&mut target, &exists);
		let mut click = PendingOpen {
			until:    1.0,
			pane:     1,
			beside:   false,
			path:     Destination {
				file: FileRef { host, path: target.path.clone() },
				line: wide.line,
				col:  wide.col,
			},
			fallback: row.destination(target.token.unwrap(), host, cwd, cwd, &mut written),
		};
		let token = cwd.join("src").join("main.rs");
		let visible = |exists: &pathlink::Exists| {
			marks
				.iter()
				.filter(|m| m.eligible(&marks, exists))
				.filter_map(|m| {
					let Link::Path { file, .. } = &m.link else {
						return None;
					};
					(exists.get(host, &file.path) == Some(Kind::File)).then_some((m.start, m.end))
				})
				.collect::<Vec<_>>()
		};
		exists.ask(host, &token, |_| 1);
		assert!(exists.answer(1, Kind::File));
		assert!(visible(&exists).is_empty());
		assert_eq!(click.resolve(&exists), None);
		exists.ask(host, &target.path, |_| 2);
		assert!(exists.answer(2, Kind::Missing));
		assert_eq!(click.resolve(&exists), Some(Kind::File));
		assert_eq!(click.path.file.path, token);
		let narrow = locate(&mut target, &exists);
		assert_eq!(target.path, token);
		assert_eq!(visible(&exists), [(narrow.span.start as u32, narrow.span.end as u32)]);
		exists.forget();
		exists.ask(host, &token, |_| 3);
		assert!(exists.answer(3, Kind::File));
		locate(&mut target, &exists);
		exists.ask(host, &target.path, |_| 4);
		assert!(exists.answer(4, Kind::File));
		assert_eq!(locate(&mut target, &exists), wide);
		assert_eq!(visible(&exists), [(wide.span.start as u32, wide.span.end as u32)]);

		// The wide candidate can also answer before the original token.
		exists.forget();
		locate(&mut target, &exists);
		click.path.file.path.clone_from(&target.path);
		click.fallback = row.destination(i, host, cwd, cwd, &mut written);
		exists.ask(host, &target.path, |_| 5);
		exists.ask(host, &token, |_| 6);
		assert!(exists.answer(5, Kind::Missing));
		assert_eq!(click.resolve(&exists), None);
		assert!(exists.answer(6, Kind::Missing));
		assert_eq!(click.resolve(&exists), Some(Kind::Missing));
		assert!(visible(&exists).is_empty());
	}

	#[test]
	fn unquoted_spaced_path_is_one_desktop_target_and_phone_mark() {
		let path = "/project/My Docs/notes.txt";
		let text = format!("See {path}:3:2 for details");
		let mut screen = Screen::new(80, 1);
		screen.feed(text.as_bytes());
		let mut row = Row::default();
		let host = 3;
		let cwd = Path::new("/project");
		let mut written = String::new();
		let mut marks = Vec::new();
		scan(&mut marks, &mut row, &mut written, &screen, host, Some(cwd), cwd);
		let mut exists = pathlink::Exists::default();
		exists.ask(host, Path::new(path), |_| 1);
		assert!(exists.answer(1, Kind::File));

		let mut target = Target::default();
		let span = 4..4 + path.len() + ":3:2".len();
		for i in span.clone() {
			let found = target
				.locate(&row, i, host, cwd, cwd, &mut written, &exists)
				.unwrap();
			assert_eq!(target.path, Path::new(path));
			assert_eq!(found.span, span);
			assert_eq!((found.line, found.col), (Some(3), Some(2)));
		}
		let visible: Vec<_> = marks
			.iter()
			.filter(|m| m.eligible(&marks, &exists))
			.filter_map(|m| {
				let Link::Path { file, line, col, .. } = &m.link else {
					return None;
				};
				(exists.get(file.host, &file.path) == Some(Kind::File))
					.then_some((m.start, m.end, *line, *col))
			})
			.collect();
		assert_eq!(visible, [(span.start as u32, span.end as u32, Some(3), Some(2))]);
	}

	#[test]
	fn quoted_alternatives_do_not_displace_other_mobile_links() {
		let mut screen = Screen::new(80, MAX_MARKS as u16);
		screen.feed(b"\"my notes\" \"cannot open ./first.txt\"\r\n");
		for i in 1..MAX_MARKS {
			if i > 1 {
				screen.feed(b"\r\n");
			}
			screen.feed(format!("./file{i}.txt").as_bytes());
		}
		let cwd = Path::new("/project");
		let mut marks = Vec::new();
		scan(&mut marks, &mut Row::default(), &mut String::new(), &screen, 3, Some(cwd), cwd);
		let last = format!("./file{}.txt", MAX_MARKS - 1);
		let has = |name: &str| {
			marks
				.iter()
				.any(|m| matches!(&m.link, Link::Path { written, .. } if written == name))
		};
		assert!(has("./first.txt"));
		assert!(has("cannot open ./first.txt"));
		assert!(has(&last));
		assert!(!has("my notes"));
	}

	#[test]
	fn rows_a_chat_stands_over_get_no_marks() {
		let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
		let mut screen = Screen::with_config(40, 6, config);
		let tsp = |verb: &str, body: Value| format!("\x1b_tsp;{verb};{body}\x1b\\");
		screen.feed(b"$ omp\r\n");
		screen.feed(tsp("o", json!({"id": "s1"})).as_bytes());
		// What the shell or the program left on the grid under the chat.
		screen.feed(b"\r\n/tmp/x/ovnfs.sock see https://example.com/a\r\n");
		assert_eq!(scanned(&screen).len(), 0, "the live chat owns the pane");
		screen.feed(tsp("f", json!({"sf": "s1", "s": 1, "ops": [["suspend"]]})).as_bytes());
		assert_eq!(scanned(&screen).len(), 1, "suspended, it hands the rows back");
		screen.feed(tsp("o", json!({"id": "s2", "mode": "screen"})).as_bytes());
		assert_eq!(scanned(&screen).len(), 0, "a screen surface covers them");
		screen.feed(tsp("x", json!({"id": "s2"})).as_bytes());
		assert_eq!(scanned(&screen).len(), 1, "plain terminal output keeps its marks");
	}

	#[test]
	fn a_url_without_a_scheme_marks_its_cells() {
		assert_eq!(urls("see www.example.com now"), [(4, 19, "http://www.example.com".to_owned())]);
		assert_eq!(urls("go https://www.example.com"), [(
			3,
			26,
			"https://www.example.com".to_owned()
		)]);
		assert_eq!(urls("www.conf and a.www.example.com"), []);
	}
}
