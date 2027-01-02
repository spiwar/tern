//! Force-click peek.
//!
//! Force Touch on a path or a link in a file block's code view shows what it
//! names in a glass card anchored under its text, Quick Look style, without
//! leaving the block.
//!
//! A path peeks at its file, resolved as ⌘-click resolves it (against the
//! block's folder, on the block's host): text in a read-only code view with
//! the named line centered and flashed, Markdown rendered, images fitted,
//! PDF and media in the platform's reader on this machine, anything else
//! as its card. A file the window has open shows as the window has it
//! (unsaved text included); any other is read through its host's file hub,
//! at most [`TEXT_BYTES`] of text (to the last whole line, with a note).
//! Missing files and folders show the error card. A URL peeks at its page
//! in a web view (headless: the page's card).
//!
//! ⏎ or the header's Open opens the target as ⌘-click would (⌥: beside,
//! or a URL in a browser block); Esc, input outside it
//! (the kit popover layer) or opening closes the card. The card
//! holds keyboard focus while open (Tab cycles its Open button and text); a
//! click in its text selects for copying. Its view and page are hosted
//! under [`BLOCK`].
//!
//! The same card flies out of a file row of the Files pane while the
//! pointer rests on it ([`hover_row`], timed by `files::flyout`): beside
//! the pane over the stage, its top at the row's and a notch pointing at
//! it, clamped inside the stage. It holds no focus and has no Open button
//! (a click on the row glimpses the file); its header names the file, its
//! `+adds −dels` against git once known and a Peek chip. Its text comes from
//! the document the window holds open for it ([`file::hold_peek`]), with its
//! stored git versions, so the card marks the changes and, like a block
//! opened afresh, centers the first one ([`file::FirstChange`]).
//!
//! The Files pane's own card ([`hover_row`]) is one card for every row: it
//! moves from row to row as the pointer does, starting over on each
//! ([`FileView::restart`]) and reading a row's file only once the pointer
//! rested [`ROW_REST_MS`] on it, and when it hides ([`hide_row`]) its
//! shell leaves the document but is kept for the next row ([`Shell`]). A
//! card shown for another caller ([`open_row`]) is that caller's to
//! restyle, so it is mounted for it and removed when it closes.
//!
//! Bytes read through the hub are decoded off the UI thread ([`Prepare`]),
//! and Markdown is parsed there before it shows rendered ([`Preparse`]);
//! what a peek no longer open asked for is dropped.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use stencil_code::{CodeAction, Document, FileMeta, Kind, LineRange, Mode, OpenTarget, work};
use stencil_editor::{
	EditorAction, EditorPolicy, EditorSource, FileHandle, FileView, Load, Status,
	human_size as human, markdown::Parsed,
};
use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::{
	Kbd,
	browser::{Browser, BrowserView, Page, Tabs},
};
use stencil_textbuf::Rope;
use stencil_ui::{
	Document as UiDocument, Event, EventKind, InlineStyle, Key, NodeId, TimerId, css::Property as P,
	gfx::Rect, ui,
};

use super::{
	Tern,
	file::{self, FileRef, Open, TEXT_BYTES, Where},
};
use crate::{session::file::line_mode, settings::FilesSide};

/// The id the peek's file view and web page are hosted under (no block
/// has it).
pub const BLOCK: u64 = u64::MAX - 1;
/// Shared shell and slot classes for both peek variants.
const CARD_SKIN: super::card::Skin<'static> =
	super::card::Skin { root: &["pop", "tn-ql"], body: "tn-ql-body", foot: "tn-ql-note" };

/// The card's size (px), before the viewport clamps it.
const WIDTH: f32 = 680.0;
/// See [`WIDTH`].
const HEIGHT: f32 = 420.0;
/// Gap between the card and the text it peeks from (px).
const GAP: f32 = 6.0;
/// Least gap between the card and the viewport's edges (px).
const EDGE: f32 = 8.0;
/// A row's card's size (CSS px, at the default font), before the stage
/// clamps it.
const ROW_WIDTH: f32 = 440.0;
/// See [`ROW_WIDTH`].
const ROW_HEIGHT: f32 = 300.0;
/// The narrowest a row's card gets before it does not open (CSS px).
const ROW_MIN_WIDTH: f32 = 240.0;
/// Gap between the Files pane and a row's card, the notch inside it (px).
const ROW_GAP: f32 = 10.0;
/// Least distance between the notch and the card's top or bottom (px).
const NOTCH_INSET: f32 = 16.0;
/// How long (ms) the pointer rests on a row its card moved to from another
/// row before the row's file is read ([`hover_row`]): too short to read as
/// a wait, longer than a pointer crossing the row stays on it.
const ROW_REST_MS: f64 = 80.0;

/// The open peek, if any.
#[derive(Default)]
pub struct QuickLook {
	/// The card.
	pop:   Option<Pop>,
	/// Peeks opened so far (a fetch answers the one that asked).
	seq:   u64,
	/// The Files pane's hover card between rows ([`Shell`]).
	spare: Option<Shell>,
}

/// What a peek shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
	/// A file, at a 1-based line (or lines) and column.
	File(FileRef, Option<LineRange>, Option<u32>),
	/// A web page.
	Url(String),
}

impl Target {
	/// The mode the peek shows it in once it is known to be `kind`: a
	/// link's lines in one that has them ([`line_mode`]).
	fn mode(&self, kind: Kind, rendered: bool) -> Mode {
		let mode = kind.default_mode(rendered);
		match self {
			Self::File(file, Some(line), _) => line_mode(kind, &file.path, mode, *line),
			_ => mode,
		}
	}
}

/// The open card.
struct Pop {
	/// Which peek (see [`QuickLook::seq`]).
	n:       u64,
	/// `.pop.tn-ql`.
	root:    NodeId,
	/// Registration of an interactive card in the overlay stack.
	layer:   Option<stencil_kit::AttachedPopover>,
	/// The block peeked from (`None`: a Files pane row's card).
	owner:   Option<u64>,
	/// A Files pane row's card's own state.
	row:     Option<Row>,
	/// What it shows.
	target:  Target,
	/// The file view and the read-only source it shares with its child editors.
	preview: Option<Preview>,
	/// The page's view.
	web:     Option<Browser>,
	/// The file's kind (settled by its bytes).
	kind:    Kind,
	/// The file's size in bytes, once read (its card's).
	size:    Option<u64>,
	/// When it last changed, for a kind shown as its card.
	changed: Option<String>,
	/// The file loaded or failed.
	loaded:  bool,
	/// The bytes read for it being made ready off the UI thread
	/// ([`present_preview`]); dropping it calls the work off.
	ready:   Option<work::Handle<Ready>>,
	/// Its Markdown text being parsed off the UI thread before it shows
	/// rendered ([`show_text`]).
	reading: Option<Reading>,
	/// Keeps a streamed remote audio/video file alive for its player.
	copy:    Option<file::LocalCopy>,
}

/// The mounted editor and its stable source, kept together across hover rows.
struct Preview {
	handle: FileHandle,
	doc:    Rc<RefCell<Option<Document>>>,
}

/// The line (or lines) and column to reveal once a force-click preview has a
/// size.
struct Reveal(LineRange, Option<u32>);

/// A Markdown text waiting for its tree ([`Preparse`]) to show rendered.
struct Reading {
	/// The parse; dropping it calls the work off.
	handle: work::Handle<Parsed>,
	/// The text.
	text:   Rope,
	/// What the file is.
	meta:   FileMeta,
	/// The whole file's size in bytes.
	size:   u64,
	/// Only the file's first part was read.
	cut:    bool,
}

/// Parses a Markdown text for the rendered view off the UI thread: it
/// reads the text alone (a snapshot), never the document.
struct Preparse {
	/// The text.
	text: Rope,
}

impl work::Task for Preparse {
	type Out = Parsed;

	fn run(&mut self, _budget: &work::Budget, out: &mut Vec<Parsed>) -> bool {
		let text = std::mem::take(&mut self.text);
		out.push(Parsed::of(text.text(0..text.len()).into_owned()));
		true
	}
}

/// Whether a row's card outlives the row it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lease {
	/// The Files pane's own hover card ([`hover_row`]): its shell is kept
	/// for the next row.
	Kept,
	/// A caller's ([`open_row`]), who may restyle it: removed when it
	/// closes.
	Lent,
}

/// What a Files pane row's card ([`open_row`]) waits for and shows.
struct Row {
	/// Whether its shell is kept when it closes.
	lease:  Lease,
	/// The rest that starts its read ([`ROW_REST_MS`]), while it runs.
	rest:   Option<TimerId>,
	/// The counts it shows.
	counts: Option<(usize, usize)>,
	/// The held document's text is shown (else it is still loading).
	text:   bool,
	/// Its stored git versions were given to the view.
	git:    bool,
	/// The view waits to center the first change.
	first:  file::FirstChange,
}

/// The Files pane's hover card between rows: its nodes, off the document,
/// and its file view, which the next row's card takes over ([`hover_row`])
/// instead of mounting its own.
///
/// Nothing in it is read while it waits: the next row starts the view over
/// ([`FileView::restart`]), refills the header and sets every class, style
/// and attribute a new card gets, and its re-insertion plays the entrance
/// as a new node's does. A shell whose nodes are gone is not taken.
struct Shell {
	/// Its root (`.pop.tn-ql.row`), detached.
	root:    NodeId,
	/// The file view and its text, cleared by [`trim`] or the next row.
	preview: Preview,
	/// The view still holds what it last showed: [`trim`] has it to drop.
	full:    bool,
}

fn child(ui: &UiDocument, parent: NodeId, class: &str) -> NodeId {
	ui.children(parent)
		.iter()
		.copied()
		.find(|&node| ui.has_class(node, class))
		.expect("mounted quicklook slot")
}

/// A read's bytes made ready for the view ([`Prepare`]).
enum Ready {
	/// Text, decoded.
	Text {
		/// The text.
		text: Rope,
		/// What the file is.
		meta: FileMeta,
		/// The whole file's size in bytes.
		size: u64,
		/// Only the file's first part was read.
		cut:  bool,
	},
	/// A binary's bytes, shared for its view, and the note under them.
	Bytes(Arc<[u8]>, Option<String>),
}

/// Makes a peek's read ready off the UI thread: decodes text, shares a
/// binary's bytes ([`ready`]).
struct Prepare {
	/// The bytes read (the file's first part when it is larger).
	bytes: Vec<u8>,
	/// The file's path, as its metadata names it.
	path:  String,
	/// What the bytes say the file is.
	kind:  Kind,
	/// The whole file's size in bytes.
	size:  u64,
}

impl work::Task for Prepare {
	type Out = Ready;

	fn run(&mut self, _budget: &work::Budget, out: &mut Vec<Ready>) -> bool {
		let bytes = std::mem::take(&mut self.bytes);
		out.push(ready(bytes, std::mem::take(&mut self.path), self.kind, self.size));
		true
	}
}

/// What `bytes`, read from the start of a `kind` file of `size` bytes at
/// `path`, show as: text decoded (a cut text ends at its last whole line),
/// a binary's bytes shared.
fn ready(bytes: Vec<u8>, path: String, kind: Kind, size: u64) -> Ready {
	let cut = (bytes.len() as u64) < size;
	if let Some(decoded) = file::preview_text(kind, &bytes, cut) {
		let mut meta = FileMeta::new(path, kind, size, decoded.meta, decoded.lossy);
		meta.detect_interpreter(&bytes);
		Ready::Text { text: decoded.rope, meta, size, cut }
	} else {
		let note = cut.then(|| {
			tr!(
				"stage.quicklook.the_first_of",
				human_hex_bytes = human(bytes.len() as u64),
				human_size = human(size),
			)
		});
		Ready::Bytes(Arc::from(bytes), note)
	}
}

/// Whether a peek shows.
pub const fn is_open(app: &Tern) -> bool {
	app.quicklook.pop.is_some()
}

/// The block the open peek peeks from.
pub fn owner(app: &Tern) -> Option<u64> {
	app.quicklook.pop.as_ref().and_then(|p| p.owner)
}

/// The open card's root (`.pop.tn-ql`), while one shows.
pub fn card(app: &Tern) -> Option<NodeId> {
	app.quicklook.pop.as_ref().map(|p| p.root)
}

/// The Files pane row's card ([`open_row`]) and the file it shows, while
/// one shows.
pub fn row_card(app: &Tern) -> Option<(NodeId, &FileRef)> {
	let pop = app.quicklook.pop.as_ref().filter(|p| p.row.is_some())?;
	match &pop.target {
		Target::File(file, ..) => Some((pop.root, file)),
		Target::Url(_) => None,
	}
}

/// Applies editor settings changed while the peek was open.
pub fn sync(app: &mut Tern) {
	if let Some(handle) = editor(app) {
		handle.with(&mut app.ui, |ui, view, doc| {
			if let Some(doc) = doc {
				file::sync_preview(ui, view, doc, &app.session.settings.files);
			}
		});
	}
}

/// The peek's editor when it holds keyboard focus.
pub fn focused(app: &Tern) -> Option<&FileView> {
	let view = editor(app)?.view(&app.ui)?;
	view.contains_focus(&app.ui).then_some(view)
}

/// The mounted editor of the active file preview.
pub fn editor(app: &Tern) -> Option<FileHandle> {
	Some(app.quicklook.pop.as_ref()?.preview.as_ref()?.handle)
}

/// The file the open peek shows (its assets, a model's materials, resolve
/// against its folder).
pub fn file(app: &Tern) -> Option<FileRef> {
	match &app.quicklook.pop.as_ref()?.target {
		Target::File(file, ..) => Some(file.clone()),
		Target::Url(_) => None,
	}
}

/// The peek's web view, while it shows a page.
pub fn browser(app: &Tern) -> Option<Browser> {
	app.quicklook.pop.as_ref()?.web
}

/// `file`'s path as the header shows it: the home directory as `~`, matched
/// also in its canonical form (a resolved link lands under `/private/var`
/// while `$HOME` reads `/var`).
fn shown_path(file: &FileRef) -> String {
	if file.host != crate::session::hosts::LOCAL {
		return file.path.to_string_lossy().into_owned();
	}
	let home = crate::session::home_dir();
	let tilde = |home: &std::path::Path| {
		file.path.strip_prefix(home).ok().map(|rest| {
			if rest.as_os_str().is_empty() {
				String::from("~")
			} else {
				format!("~/{}", rest.display())
			}
		})
	};
	tilde(&home)
		.or_else(|| std::fs::canonicalize(&home).ok().and_then(|h| tilde(&h)))
		.unwrap_or_else(|| file.path.to_string_lossy().into_owned())
}

/// A header's path as its folder (with its trailing separator) and its
/// name: split at the last `/` or `\`, as a Windows path (on its own
/// machine or a host's) names its folders with either.
fn split_name(path: &str) -> (String, String) {
	path.rfind(['/', '\\']).map_or_else(
		|| (String::new(), path.to_owned()),
		|at| (path[..=at].to_owned(), path[at + 1..].to_owned()),
	)
}

/// Cards live above the stage, outside the pane hosts that normally
/// supply editor zoom, touch chrome and the Files phone preview skin.
fn mount_card(
	ui: &mut UiDocument,
	role: &str,
	label: &str,
	header: impl FnOnce(&mut UiDocument, NodeId),
) -> super::card::Card {
	let body = ui.body();
	let card = super::card::mount(ui, body, role, label, CARD_SKIN, header);
	ui.attach_component_sheets(card.root, "tn-ql", &[
		super::stage::STAGE,
		file::FILE_PHONE,
		super::files::FILES,
	]);
	card
}

/// Force click on `target` in file block `owner`, whose text sits at
/// viewport box `at`: opens the peek (replacing any); false for what has
/// nothing to peek at (a link within the document).
pub fn open(app: &mut Tern, owner: u64, target: &OpenTarget, at: Rect) -> bool {
	let target = match target {
		OpenTarget::Path { path, line, col, .. } if !path.is_empty() => {
			let Some(file) = file::linked_file(app, owner, path) else {
				return false;
			};
			Target::File(file, *line, *col)
		},
		OpenTarget::Url(url) => {
			let doc = app
				.session
				.pane(owner)
				.and_then(|p| p.file())
				.map(|b| &b.file);
			let host = doc.map_or(crate::session::hosts::LOCAL, |f| f.host);
			let dir = doc.map_or_default(FileRef::dir);
			match file::file_url(url, host, &dir) {
				Some((path, line, col)) => Target::File(FileRef { host, path }, line, col),
				None => Target::Url(url.clone()),
			}
		},
		OpenTarget::Path { .. } | OpenTarget::Anchor(_) => return false,
	};
	close(app);
	super::menus::close(app);
	app.quicklook.seq += 1;
	let n = app.quicklook.seq;
	let (icon, dir, name, at_text, kind) = match &target {
		Target::File(file, line, col) => {
			let (dir, name) = split_name(&shown_path(file));
			let at_text = match (line, col) {
				(Some(l), Some(c)) => format!(":{l}:{c}"),
				(Some(l), None) => format!(":{l}"),
				_ => String::new(),
			};
			(file.icon(), dir, name, at_text, Kind::guess(&file.path))
		},
		Target::Url(url) => {
			let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
			let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
			let path = if path.is_empty() {
				String::new()
			} else {
				format!("/{path}")
			};
			(Icon::Globe, String::new(), host.to_owned(), path, Kind::External)
		},
	};
	let label = tr!("stage.quicklook.quick_look", name = AsRef::<str>::as_ref(&name));
	let title = format!("{dir}{name}{at_text}");
	let open = stencil_kit::named_chord(&["enter"]);
	let beside = stencil_kit::named_chord(&["alt", "enter"]);
	let open_title = match target {
		Target::File(..) => {
			tr!("stage.quicklook.open_file_shortcuts", shortcut = open.as_str(), beside = beside)
		},
		Target::Url(_) => {
			tr!("stage.quicklook.open_url_shortcuts", shortcut = open.as_str(), beside = beside)
		},
	};
	let ui = &mut app.ui;
	let r = mount_card(ui, "dialog", &label, |ui, root| {
		ui!(retain ui, root =>
			<div class="tn-ql-head" title={title}>
				<span class="tn-ql-ico" aria-hidden="true"><i:{icon}/></span>
				<span class="tn-ql-path"><span class="tn-ql-dir">{dir}</span><span class="tn-ql-name">{name}</span><span class="tn-ql-at">{at_text}</span></span>
				<button class="btn sm tn-ql-open" title={open_title}
					on:pointerdown={|_, ev| ev.stop()}
					on:click={move |doc, ev| open_target(doc, n, ev.mods.alt)}>
					{tr!("stage.quicklook.open")}<Kbd key={open}/>
				</button>
			</div>
		);
	});
	ui.set_attr(r.root, "tabindex", "-1");
	ui.on(r.root, EventKind::KeyDown, move |doc, ev| key(doc, n, ev));
	ui.set_focus_boundary(r.root, true);
	let card_body = r.body;
	let layer = super::card::dismissible(
		ui,
		r.root,
		None,
		|app| {
			close(app);
		},
		|app| {
			close(app);
			super::stage::focus_grid(app);
		},
	);
	place(app, r.root, at, matches!(target, Target::Url(_)));
	app.quicklook.pop = Some(Pop {
		n,
		root: r.root,
		layer: Some(layer),
		owner: Some(owner),
		row: None,
		target: target.clone(),
		preview: None,
		web: None,
		kind,
		size: None,
		changed: None,
		loaded: false,
		ready: None,
		reading: None,
		copy: None,
	});
	match &target {
		Target::Url(url) => {
			// The store a browser block opened there would start in.
			let cwd = app
				.session
				.pane(owner)
				.map_or_else(|| app.session.start_dir(), |p| p.dir.path.clone());
			let profile = app
				.session
				.new_page_profile(&cwd, crate::session::hosts::host_of(owner));
			let page = Page { profile, ..Page::new(url.clone()) };
			let view = BrowserView::mount(&mut app.ui, card_body, Tabs::new(page));
			super::browser::receive(&mut app.ui, view, BLOCK);
			if let Some(pop) = app.quicklook.pop.as_mut() {
				pop.web = Some(view);
			}
		},
		Target::File(file, ..) => {
			let mode = target.mode(kind, app.session.settings.files.markdown_rendered);
			let preview = mount_view(app, card_body, kind, mode);
			if let Some(pop) = app.quicklook.pop.as_mut() {
				pop.preview = Some(preview);
			}
			status(app, Load::Opening, None);
			load(app, n, file);
		},
	}
	app.ui.focus(r.root);
	app.render();
	true
}

/// Mounts the peek's file view, for a file of `kind`, into `body`.
fn mount_view(app: &mut Tern, body: NodeId, kind: Kind, mode: Mode) -> Preview {
	let rendered = app.session.settings.files.markdown_rendered;
	let headless = app.session.ephemeral();
	let waker = file::editor_host::waker(app);
	let ui = &mut app.ui;
	ui.provide(body, EditorPolicy {
		waker: Some(Rc::new(move |_, _| waker.clone())),
		mode_keys: file::editor_host::mode_keys(),
		opens_disassembler: true,
		views_diagrams: true,
		..EditorPolicy::default()
	});
	let doc = Rc::new(RefCell::new(None));
	let handle = FileHandle::mount(ui, body, kind, mode, rendered, Rc::clone(&doc) as EditorSource);
	handle.with_view(ui, |ui, view| view.set_headless(ui, headless));
	ui.on_action::<EditorAction>(handle.root(), move |ui, event| {
		let event = event.clone();
		super::defer(ui, move |app| {
			if editor(app) != Some(handle) {
				return;
			}
			match event {
				EditorAction::File(what) => action(app, what),
				EditorAction::Mode(mode) => {
					handle.with(&mut app.ui, |ui, view, doc| view.set_mode(ui, doc.as_deref(), mode));
				},
				other => file::editor_host::dispatch(app, BLOCK, other),
			}
		});
		true
	});
	ui.on_action::<CodeAction>(handle.root(), move |ui, event| {
		let event = event.clone();
		super::defer(ui, move |app| {
			if editor(app) == Some(handle) {
				file::code_host::dispatch(app, BLOCK, 0, event);
			}
		});
		true
	});
	Preview { handle, doc }
}

/// Shows `file` in a card flown out of a Files pane row.
///
/// `row` is the viewport box, and `side` is the pane to its left (replacing
/// any peek; see the module docs). `warm` takes over from another row's card
/// without an entrance. False when the stage has no room for it. The card
/// is the caller's to restyle ([`row_card`]): it is mounted for this call
/// and removed when it closes, and its file is read at once.
pub fn open_row(app: &mut Tern, file: &FileRef, row: Rect, side: Rect, warm: bool) -> bool {
	show_row(app, file, row, (side, FilesSide::Left), warm, Lease::Lent)
}

/// [`open_row`] for the Files pane's own hover card.
///
/// The card is one for every row: an open one moves over, a hidden one's
/// kept shell ([`hide_row`]) comes back, and only the first is mounted.
/// `warm` (the pointer came from another row's card) also holds the file's
/// read back until the pointer rested [`ROW_REST_MS`] on the row: rows it
/// only crosses name their file in the card and read nothing. The card opens
/// over the stage: left of a pane on the right.
pub fn hover_row(app: &mut Tern, file: &FileRef, row: Rect, pane: Rect, warm: bool) -> bool {
	let side = app.session.settings.file_tree.side;
	show_row(app, file, row, (pane, side), warm, Lease::Kept)
}

/// Fills a row's card's header: the path as the pane names it (`full`,
/// whole, in its tooltip) and the Peek chip. Returns the `+adds −dels` slot.
fn fill_head(
	ui: &mut UiDocument,
	head: NodeId,
	full: String,
	dir: String,
	name: String,
	icon: Icon,
) -> NodeId {
	let mut stat = NodeId::default();
	ui!(patch ui, head =>
		<div class="tn-ql-head" title={full}>
			<span class="tn-ql-ico" aria-hidden="true"><i:{icon}/></span>
			<span class="tn-ql-path"><span class="tn-ql-dir">{dir}</span><span class="tn-ql-name">{name}</span></span>
			<span ref={&mut stat} class="tn-ql-stat"/>
			<span class="tn-ql-chip">{tr!("stage.quicklook.peek")}</span>
		</div>
	);
	stat
}

fn show_counts(ui: &mut UiDocument, stat: NodeId, counts: Option<(usize, usize)>) {
	let (adds, dels) = counts.unwrap_or_default();
	ui!(patch ui, stat =>
		<span class="tn-ql-stat">
			if adds > 0 {
				<span class="a">{format!("+{adds}")}</span>
			}
			if dels > 0 {
				<span class="d">{format!("−{dels}")}</span>
			}
		</span>
	);
}

/// Mounts a row's card's own nodes on the body (`.pop.tn-ql.row`, named
/// `label`), its header left to [`fill_head`].
fn mount_frame(ui: &mut UiDocument, label: &str) -> NodeId {
	let r = mount_card(ui, "tooltip", label, |ui, root| {
		ui!(retain ui, root => <span class="tn-ql-notch" aria-hidden="true"/>);
		ui!(retain ui, root => <div class="tn-ql-head"/>);
	});
	ui.add_class(r.root, "row");
	r.root
}

/// A row's card for [`open_row`] and [`hover_row`] (`lease`: whose it is).
fn show_row(
	app: &mut Tern,
	file: &FileRef,
	row: Rect,
	(pane, side): (Rect, FilesSide),
	warm: bool,
	lease: Lease,
) -> bool {
	let stage = app.ui.rect(app.stage.root()).raw();
	let zoom = super::zoom::factor(app);
	let room = match side {
		FilesSide::Left => stage.max().x - pane.max().x,
		FilesSide::Right => pane.x - stage.x,
	};
	let w = (ROW_WIDTH * zoom).min(room - ROW_GAP - EDGE);
	let left = match side {
		FilesSide::Left => pane.max().x + ROW_GAP,
		FilesSide::Right => pane.x - ROW_GAP - w,
	};
	let h = (ROW_HEIGHT * zoom).min(stage.h - 2.0 * EDGE);
	if w < ROW_MIN_WIDTH * zoom || h < ROW_MIN_WIDTH * zoom * 0.5 {
		return false;
	}
	// The pane's own card moves over from the row it shows: no peek closed
	// or opened, so nothing renders for it.
	let moved = lease == Lease::Kept
		&& app
			.quicklook
			.pop
			.as_ref()
			.and_then(|p| p.row.as_ref())
			.is_some_and(|r| r.lease == Lease::Kept);
	if moved {
		shut(app);
	} else {
		close(app);
	}
	let spare = match lease {
		Lease::Kept => app.quicklook.spare.take(),
		Lease::Lent => None,
	}
	.filter(|shell| app.ui.contains(shell.root));
	app.quicklook.seq += 1;
	let n = app.quicklook.seq;
	// The path as the pane names it (from its root), whole in the tooltip.
	let full = file.path.to_string_lossy().into_owned();
	let path = app
		.session
		.files
		.root()
		.filter(|r| r.key.host == file.host)
		.and_then(|r| file.path.strip_prefix(&r.key.path).ok())
		.map_or_else(|| full.clone(), |rel| rel.to_string_lossy().into_owned());
	let (dir, name) = split_name(&path);
	let kind = file::shown_kind(&app.session.settings, Kind::guess(&file.path));
	let label = tr!("stage.quicklook.peek_2", name = AsRef::<str>::as_ref(&name));
	let rendered = app.session.settings.files.markdown_rendered;
	let mode = kind.default_mode(rendered);
	let ui = &mut app.ui;
	// The card's own nodes: the kept shell's, back on the document where a
	// new card is put, else mounted.
	let (root, old_view) = match spare {
		Some(Shell { root, preview, .. }) => {
			let body = ui.body();
			ui.append(body, root);
			ui.set_attr(root, "aria-label", label);
			(root, Some(preview))
		},
		None => (mount_frame(ui, &label), None),
	};
	let head = child(ui, root, "tn-ql-head");
	let stat = fill_head(ui, head, full, dir, name, file.icon());
	ui.toggle_class(root, "warm", warm);
	// Transpose the stage to clamp the vertical position of this side-opening
	// card with the same fixed-box placement used by the anchored card.
	let top = stencil_ui::placement::place_fixed(
		Rect::new(row.y, row.x, 0.0, 0.0),
		[h, w].into(),
		Rect::new(stage.y, stage.x, stage.h, stage.w),
		0.0,
		EDGE,
		stencil_ui::placement::Side::Below,
		stencil_ui::placement::Overflow::Prefer,
	)
	.x;
	let notch = (row.center().y - top).clamp(NOTCH_INSET * zoom, h - NOTCH_INSET * zoom);
	app.ui.toggle_class(root, "up", top < row.y);
	app.ui
		.toggle_class(root, "leftward", side == FilesSide::Right);
	app.ui.set_style(
		root,
		InlineStyle::new()
			.with(P::Left, left)
			.with(P::Top, top)
			.with(P::Width, w)
			.with(P::Height, h),
	);
	let notch_node = child(&app.ui, root, "tn-ql-notch");
	app.ui.style(notch_node).set(P::Top, notch);
	// Its file view: the kept one starts over as one mounted for this file.
	let preview = if let Some(preview) = old_view {
		show_counts(&mut app.ui, stat, None);
		preview.doc.borrow_mut().take();
		let headless = app.session.ephemeral();
		preview.handle.with_view(&mut app.ui, |ui, view| {
			view.restart(ui, kind, mode, rendered);
			view.set_headless(ui, headless);
		});
		preview
	} else {
		let body = child(&app.ui, root, "tn-ql-body");
		mount_view(app, body, kind, mode)
	};
	app.quicklook.pop = Some(Pop {
		n,
		root,
		layer: None,
		owner: None,
		row: Some(Row {
			lease,
			rest: None,
			counts: None,
			text: false,
			git: false,
			first: file::FirstChange::arm(),
		}),
		target: Target::File(file.clone(), None, None),
		preview: Some(preview),
		web: None,
		kind,
		size: None,
		changed: None,
		loaded: false,
		ready: None,
		reading: None,
		copy: None,
	});
	status(app, Load::Opening, None);
	// The pane's card coming from another row reads this one's file once
	// the pointer rested on it; any other card reads at once.
	let rests = warm && lease == Lease::Kept;
	if rests {
		let due = app.ui.now + ROW_REST_MS;
		let rest = app.ui.after_for(root, ROW_REST_MS, move |doc| {
			super::defer(doc, move |app| rested(app, n));
		});
		if let Some(pop) = app.quicklook.pop.as_mut() {
			if let Some(preview) = &pop.preview {
				preview
					.handle
					.with_view(&mut app.ui, |_, view| view.loading_from(due));
			}
			if let Some(row) = pop.row.as_mut() {
				row.rest = Some(rest);
			}
		}
	} else {
		load(app, n, file);
	}
	// A card moved over closed and opened no peek, and reads nothing yet:
	// its render comes with its read ([`rested`]).
	if !(moved && rests) {
		app.render();
	}
	true
}

/// The pointer rested on the row peek `n`'s card moved to ([`hover_row`]):
/// its file is read now, the skeleton's delay counting from here.
fn rested(app: &mut Tern, n: u64) {
	let now = app.ui.now;
	let Some(pop) = app.quicklook.pop.as_mut().filter(|p| p.n == n) else {
		return;
	};
	let (Some(row), Target::File(file, ..)) = (pop.row.as_mut(), &pop.target) else {
		return;
	};
	row.rest = None;
	let file = file.clone();
	if let Some(preview) = &pop.preview {
		preview
			.handle
			.with_view(&mut app.ui, |_, view| view.loading_from(now));
	}
	load(app, n, &file);
	app.render();
}

/// Brings a row's card up to its held document ([`file::peeked`]): the
/// text once it loaded, then its stored git versions; a document the hub
/// holds no text for is read as the force-click peek reads it.
fn follow_held(app: &mut Tern) {
	let Some(pop) = app.quicklook.pop.as_ref() else {
		return;
	};
	let (Some(row), Target::File(target, ..)) = (&pop.row, &pop.target) else {
		return;
	};
	if row.text && row.git {
		return;
	}
	if row.text {
		// Its text shows: only the stored versions are still to come, and
		// asking for them copies no text.
		if let Some(file::PeekGit::Ready(bases)) = file::peeked_git(app) {
			take_git(app, *bases);
		}
		return;
	}
	let (n, target) = (pop.n, target.clone());
	match file::peeked(app) {
		None | Some(file::Peeked::Loading) => {},
		Some(file::Peeked::Other) => {
			file::hold_peek(app, None);
			if let Some(row) = app.quicklook.pop.as_mut().and_then(|p| p.row.as_mut()) {
				(row.text, row.git) = (true, true);
			}
			load(app, n, &target);
		},
		Some(file::Peeked::Text(text, meta, git)) => {
			let size = meta.size;
			show_text(app, text, meta, size, false);
			if let Some(row) = app.quicklook.pop.as_mut().and_then(|p| p.row.as_mut()) {
				row.text = true;
			}
			if let file::PeekGit::Ready(bases) = git {
				take_git(app, *bases);
			}
		},
	}
}

/// Gives a row's card's view its file's stored git versions, once.
fn take_git(app: &mut Tern, bases: Option<stencil_code::git::Bases>) {
	let Tern { ui, quicklook, .. } = app;
	let Some(pop) = quicklook.pop.as_mut() else {
		return;
	};
	let Some(row) = pop.row.as_mut().filter(|r| !r.git) else {
		return;
	};
	row.git = true;
	if let Some(preview) = &pop.preview {
		preview
			.handle
			.with(ui, |ui, view, doc| view.set_git_bases(ui, doc.as_deref(), bases));
	}
}

/// A row's card's view centers the first change once its diff landed, and
/// the header counts the lines added and removed.
fn follow_changes(app: &mut Tern) -> bool {
	let Tern { ui, quicklook, .. } = app;
	let Some(pop) = quicklook.pop.as_mut() else {
		return false;
	};
	let root = pop.root;
	let (Some(row), Some(preview)) = (pop.row.as_mut().filter(|row| row.git), &pop.preview) else {
		return false;
	};
	let text = preview.doc.borrow();
	let Some(doc) = text.as_ref() else {
		return false;
	};
	preview
		.handle
		.with_view(ui, |ui, view| {
			let moved = row.first.advance(ui, view, doc, true);
			if !view.git_settled(ui, doc) {
				return moved;
			}
			let hunks = view.git_hunks(ui);
			let counts = (!hunks.is_empty()).then(|| {
				hunks
					.iter()
					.fold((0, 0), |(a, d), h| (a + h.new.len(), d + h.old.len()))
			});
			if counts != row.counts {
				row.counts = counts;
				let stat = child(ui, child(ui, root, "tn-ql-head"), "tn-ql-stat");
				show_counts(ui, stat, counts);
			}
			moved
		})
		.unwrap_or(false)
}

/// Puts the card under the text at `at` (above it when there is no room
/// below), its left edge at the text's, on screen; a page gets more
/// height. The card itself is not zoomed (its text takes the font size),
/// so its box is window px: the size grows with the font size, as its
/// text and chrome do.
fn place(app: &mut Tern, pop: NodeId, at: Rect, page: bool) {
	let stencil_ui::gfx::Size { w: vw, h: vh } = app.ui.viewport;
	let zoom = super::zoom::factor(app);
	let w = (WIDTH * zoom).min(vw - 2.0 * EDGE);
	let h = ((if page { HEIGHT + 60.0 } else { HEIGHT }) * zoom).min(vh - 2.0 * EDGE);
	let placed = stencil_ui::placement::place_fixed(
		at,
		[w, h].into(),
		Rect::new(0.0, 0.0, vw, vh),
		GAP,
		EDGE,
		stencil_ui::placement::Side::Below,
		stencil_ui::placement::Overflow::Prefer,
	);
	app.ui
		.toggle_class(pop, "above", placed.side == stencil_ui::placement::Side::Above);
	app.ui.set_style(
		pop,
		InlineStyle::new()
			.with(P::Left, placed.x)
			.with(P::Top, placed.y)
			.with(P::Width, w)
			.with(P::Height, h),
	);
}

/// Reads the peek's file: the window's own text when it has the file open,
/// else its bytes through the host's hub.
fn load(app: &mut Tern, n: u64, file: &FileRef) {
	let _span = tracing::debug_span!("quicklook_load", path = %file.path.display()).entered();
	if let Some(summary) = crate::view::git::changes::files::submodule_preview(app, file) {
		if let Some(row) = app.quicklook.pop.as_mut().and_then(|p| p.row.as_mut()) {
			(row.text, row.git) = (true, true);
		}
		set_kind(app, Kind::Code);
		present_preview(app, file::Previewed {
			kind:     Kind::Code,
			size:     summary.len() as u64,
			modified: None,
			data:     file::PreviewData::Bytes(summary.into_bytes()),
		});
		return;
	}
	if let Some((text, meta)) = file::open_text(app, file) {
		if wants_held(app) && file::hold_peek(app, Some(file)) {
			follow_held(app);
			return;
		}
		let size = meta.size;
		show_text(app, text, meta, size, false);
		return;
	}
	let target = file.clone();
	file::preview_file(
		app,
		BLOCK,
		file,
		move |app, kind, size| {
			if !app.quicklook.pop.as_ref().is_some_and(|p| p.n == n) {
				return false;
			}
			set_kind(app, kind);
			!(kind.is_text()
				&& size <= TEXT_BYTES
				&& wants_held(app)
				&& file::hold_peek(app, Some(&target)))
		},
		move |app, result| {
			if app.quicklook.pop.as_ref().is_some_and(|p| p.n == n) {
				if let Some(row) = app.quicklook.pop.as_mut().and_then(|p| p.row.as_mut()) {
					(row.text, row.git) = (true, true);
				}
				match result {
					Ok(found) => present_preview(app, found),
					Err(err) => status(app, Load::Failed(err), None),
				}
			}
		},
	);
}

fn wants_held(app: &Tern) -> bool {
	app.quicklook
		.pop
		.as_ref()
		.and_then(|p| p.row.as_ref())
		.is_some_and(|r| !r.text)
}

/// The inspected file is ready for its player or decoder.
fn present_preview(app: &mut Tern, found: file::Previewed) {
	let file::Previewed { kind, size, modified, data } = found;
	let Some(pop) = app.quicklook.pop.as_mut() else {
		return;
	};
	pop.size = Some(size);
	pop.changed = modified;
	let Target::File(file, ..) = &pop.target else {
		return;
	};
	let bytes = match data {
		file::PreviewData::Bytes(bytes) => bytes,
		file::PreviewData::Player(copy) => {
			pop.copy = copy;
			let path = pop
				.copy
				.as_ref()
				.map_or(file.path.as_path(), file::LocalCopy::path);
			if let Some(preview) = &pop.preview {
				preview
					.handle
					.with_view(&mut app.ui, |ui, view| view.show_media_path(ui, path));
			}
			return status(app, Load::Ready, None);
		},
		file::PreviewData::External => {
			let path =
				crate::session::hosts::on_this_machine(file.host).then_some(file.path.as_path());
			if let Some(preview) = &pop.preview {
				preview.handle.with_view(&mut app.ui, |ui, view| {
					view.show_external(ui, path, &tr!("stage.quicklook.remote_media"));
				});
			}
			return status(app, Load::Ready, None);
		},
		file::PreviewData::Pages(pages) => {
			status(app, Load::Ready, None);
			if let Some(handle) = editor(app) {
				handle.with_view(&mut app.ui, |ui, view| view.show_pages(ui, &pages));
			}
			return;
		},
		file::PreviewData::TooLarge => {
			let reason = tr!("stage.quicklook.is_too_large_to_peek_at", human_size = human(size));
			return status(app, Load::Ready, Some(reason));
		},
	};
	let task = Prepare { bytes, path: file.path.to_string_lossy().into_owned(), kind, size };
	let handle = work::spawn(task, file::editor_host::waker(app));
	// Where workers are the UI thread's own turns, the first is asked for.
	work::drive(&mut app.ui);
	if let Some(pop) = app.quicklook.pop.as_mut() {
		pop.ready = Some(handle);
	}
}

/// Shows what peek's read came to once the workers made it ready
/// ([`present_preview`]).
fn take_ready(app: &mut Tern) {
	let Some(pop) = app.quicklook.pop.as_mut() else {
		return;
	};
	let Some(handle) = pop.ready.as_ref() else {
		return;
	};
	let mut got = None;
	if handle.drain(|ready| got = Some(ready)) {
		pop.ready = None;
	}
	match got {
		Some(Ready::Text { text, meta, size, cut }) => show_text(app, text, meta, size, cut),
		Some(Ready::Bytes(bytes, note)) => {
			status(app, Load::Ready, note);
			if let Some(handle) = editor(app) {
				handle.with_view(&mut app.ui, |ui, view| view.show_bytes(ui, &bytes));
			}
		},
		None => {},
	}
}

/// The file turned out to be `kind` (its bytes say): the view follows.
fn set_kind(app: &mut Tern, kind: Kind) {
	let kind = file::shown_kind(&app.session.settings, kind);
	let rendered = app.session.settings.files.markdown_rendered;
	let Tern { ui, quicklook, .. } = app;
	let Some(pop) = quicklook.pop.as_mut() else {
		return;
	};
	if pop.kind != kind {
		pop.kind = kind;
		let mode = pop.target.mode(kind, rendered);
		if let Some(preview) = &pop.preview {
			preview
				.handle
				.with_view(ui, |ui, view| view.set_kind(ui, kind, mode));
		}
	}
}

/// Shows `text` read-only (`cut`: the first part of a larger file) at the
/// target's line. Markdown shown rendered is parsed on a worker first
/// ([`Preparse`]): [`tick`] shows it once its tree is back, unless the
/// peek closed or took another text meanwhile.
fn show_text(app: &mut Tern, text: Rope, meta: FileMeta, size: u64, cut: bool) {
	let kind = meta.kind;
	set_kind(app, kind);
	let Some(pop) = app.quicklook.pop.as_mut() else {
		return;
	};
	pop.reading = None;
	let rendered = kind == Kind::Markdown
		&& pop
			.preview
			.as_ref()
			.and_then(|preview| preview.handle.view(&app.ui))
			.is_some_and(|v| v.mode() == Mode::Rendered);
	if !rendered {
		present_text(app, text, meta, size, cut, None);
		return;
	}
	let waker = file::editor_host::waker(app);
	let handle = work::spawn(Preparse { text: text.clone() }, waker);
	// Where workers are the UI thread's own turns, the first is asked for.
	work::drive(&mut app.ui);
	if let Some(pop) = app.quicklook.pop.as_mut() {
		pop.reading = Some(Reading { handle, text, meta, size, cut });
	}
}

/// Shows the Markdown text whose tree came back from its worker
/// ([`show_text`]).
fn take_read(app: &mut Tern) {
	let Some(pop) = app.quicklook.pop.as_mut() else {
		return;
	};
	let Some(reading) = pop.reading.as_ref() else {
		return;
	};
	let mut parsed = None;
	let done = reading.handle.drain(|tree| parsed = Some(tree));
	if parsed.is_none() && !done {
		return;
	}
	if let Some(Reading { text, meta, size, cut, .. }) = pop.reading.take() {
		present_text(app, text, meta, size, cut, parsed);
	}
}

/// Puts `text` in the peek's view at the target's line ([`show_text`]);
/// `parsed` is its Markdown tree when it was read ahead.
fn present_text(
	app: &mut Tern,
	text: Rope,
	mut meta: FileMeta,
	size: u64,
	cut: bool,
	parsed: Option<Parsed>,
) {
	meta.read_only = Some(tr!(
		"stage.quicklook.a_peek_is_read_only_open_it",
		shortcut = stencil_kit::named_chord(&["enter"])
	));
	// Structured views only consume a ready document. Unlike a file block,
	// a peek presents its text once, not again on the next frame.
	let note = cut.then(|| {
		tr!(
			"stage.quicklook.the_first_of_open_it_for_the",
			human_text_bytes = human(TEXT_BYTES),
			human_size = human(size),
		)
	});
	status(app, Load::Ready, note);
	let waker = file::editor_host::waker(app);
	let Some(pop) = &app.quicklook.pop else {
		return;
	};
	let Some(preview) = &pop.preview else {
		return;
	};
	preview.handle.with_view(&mut app.ui, |ui, view| {
		let mut source = preview.doc.borrow_mut();
		let doc = source.insert(Document::new(text, meta, &waker));
		file::sync_preview(ui, view, doc, &app.session.settings.files);
		match parsed {
			Some(parsed) => view.show_parsed(ui, doc, parsed),
			None => view.show(ui, Some(doc)),
		}
	});
	if let Target::File(_, Some(line), col) = pop.target {
		app.ui.set_state(preview.handle.root(), Reveal(line, col));
		reveal(&mut app.ui, preview.handle);
	}
}

/// Only a force-click card has a line target. Closing it disposes the
/// editor root, canceling the pending layout effect along with the target.
fn reveal(ui: &mut UiDocument, handle: FileHandle) {
	let root = handle.root();
	ui.after_layout(root, move |ui| {
		handle.with(ui, |ui, view, doc| {
			let Some(doc) = doc else { return };
			if ui.rect(view.body()).raw().h <= 0.0 {
				reveal(ui, handle);
			} else if let Some(Reveal(line, col)) = ui.take_state(root) {
				view.goto(ui, doc, line, col);
			}
		});
	});
}

/// Shows where the peek's load stands, and `note` under the body.
fn status(app: &mut Tern, load: Load, note: Option<String>) {
	let now = app.ui.now;
	let Tern { ui, quicklook, .. } = app;
	let Some(pop) = quicklook.pop.as_mut() else {
		return;
	};
	pop.loaded = !matches!(load, Load::Opening | Load::Loading { .. });
	if let (Some(preview), Target::File(file, ..)) = (&pop.preview, &pop.target) {
		let status = Status {
			path: file.path.to_string_lossy().into_owned(),
			load,
			read_only: Some(tr!("stage.quicklook.peek").into_owned()),
			size: pop.size,
			modified: pop.changed.clone(),
			..Status::default()
		};
		preview
			.handle
			.with_view(ui, |ui, view| view.status(ui, &status, now));
	}
	let note = note.unwrap_or_default();
	let note_node = child(ui, pop.root, "tn-ql-note");
	ui.toggle_class(note_node, "on", !note.is_empty());
	ui.set_text(note_node, &note);
}

/// Advances the peek's view (highlighting, the line flash, decoded
/// frames) and takes in what its read came to; whether frames are needed.
/// Nothing to do without a peek.
pub fn tick(app: &mut Tern, window: bool) -> bool {
	if app.quicklook.pop.is_none() {
		return false;
	}
	let _span = tracing::trace_span!("quicklook_tick").entered();
	take_ready(app);
	take_read(app);
	follow_held(app);
	let now = app.ui.now;
	let frames = editor(app).is_some_and(|handle| handle.tick(&mut app.ui, now, window));
	follow_changes(app) || frames
}

/// Fits the peek's view to the frame's layout
/// ([`stencil_editor::FileView::fit`]).
pub fn fit(app: &mut Tern) {
	if let Some(handle) = editor(app) {
		handle.with(&mut app.ui, |ui, view, doc| view.fit(ui, doc.as_deref()));
	}
}

/// Keys on the card: Esc closes, ⏎ opens (⌥⏎ beside); ⌘C and the rest
/// go to the text.
fn key(doc: &mut UiDocument, n: u64, ev: &mut Event) {
	match ev.key {
		Some(Key::Escape) => {
			stencil_kit::dismiss_top_layer(doc);
		},
		Some(Key::Enter) if !ev.mods.primary && !ev.mods.secondary => {
			open_target(doc, n, ev.mods.alt)
		},
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

fn open_target(doc: &mut UiDocument, n: u64, beside: bool) {
	super::defer(doc, move |app| go(app, n, beside));
}

/// Opens what the peek shows, as ⌘-click would (`beside`: ⌥), and closes
/// it.
fn go(app: &mut Tern, n: u64, beside: bool) {
	let Some(pop) = app.quicklook.pop.as_ref().filter(|p| p.n == n) else {
		return;
	};
	let (owner, target) = (pop.owner, pop.target.clone());
	close(app);
	match target {
		Target::File(file, line, col) => {
			let how = match owner {
				_ if beside => Where::Beside,
				Some(owner) => Where::Replace(owner),
				None => Where::Default,
			};
			file::open_linked(app, Open { file, line, col, how }, |_, _| {});
		},
		Target::Url(url) if beside => {
			if let Some(owner) = owner {
				app.session.focus(owner);
			}
			super::browser::open(app, &url);
		},
		Target::Url(url) => {
			let focus = owner.unwrap_or_default();
			if !super::github::route(app, focus, &url) {
				app.system.open_url(url);
				super::stage::focus_grid(app);
			}
		},
	}
}

/// A button of the peek's card (the error card's).
///
/// Close closes the peek,
/// Open in default app hands the file to the system (another host's as a
/// copy brought here: `super::transfer::open_copy`), Try again reads it
/// again.
pub fn action(app: &mut Tern, what: stencil_editor::FileAction) {
	use stencil_editor::FileAction;
	let Some(pop) = app.quicklook.pop.as_ref() else {
		return;
	};
	let (n, target) = (pop.n, pop.target.clone());
	match (what, target) {
		(FileAction::Close, _) => {
			close(app);
			super::stage::focus_grid(app);
		},
		(FileAction::Retry, Target::File(file, ..)) => {
			status(app, Load::Opening, None);
			load(app, n, &file);
		},
		(FileAction::OpenInDisassembler, Target::File(file, ..)) => {
			close(app);
			super::disasm::open_file(app, file, crate::session::file::Where::Default);
		},
		(FileAction::OpenOutside, Target::File(file, ..))
			if crate::session::hosts::on_this_machine(file.host) =>
		{
			close(app);
			app.system.open_path(&file.path);
		},
		#[cfg(desktop)]
		(FileAction::OpenOutside, Target::File(file, ..)) => {
			close(app);
			super::transfer::open_copy(app, &file);
		},
		_ => {},
	}
}

/// Closes the peek; whether one was open.
pub fn close(app: &mut Tern) -> bool {
	if !shut(app) {
		return false;
	}
	trim(app);
	app.render();
	true
}

/// Hides a Files pane row's card from a pointer, wheel or key handler;
/// whether one showed.
///
/// The card leaves the document at once ([`shut`]: the pane's own keeps
/// its shell for the next row). What a closed peek leaves to do, dropping
/// what the card showed ([`trim`]) and the render that follows, runs once
/// in the next frame's timers, before anything is drawn, however many
/// cards hid until then.
pub fn hide_row(app: &mut Tern) -> bool {
	if app.quicklook.pop.as_ref().is_none_or(|p| p.row.is_none()) {
		return false;
	}
	shut(app);
	app.ui.debounce(app.tree.root, 0.0, |doc| {
		super::defer(doc, |app| {
			trim(app);
			app.render();
		});
	});
	true
}

/// Closes the peek, short of the render a closed peek needs ([`close`],
/// [`hide_row`]); whether one was open.
///
/// The Files pane's own hover card is parked: its nodes leave the document
/// in one piece and wait, with its file view, for the next row
/// ([`Shell`]). With keyboard focus inside it, or for any other card,
/// everything is removed.
fn shut(app: &mut Tern) -> bool {
	let Some(mut pop) = app.quicklook.pop.take() else {
		return false;
	};
	file::cancel_fetches(app, BLOCK);
	let row = pop.row.take();
	if let Some(rest) = row.as_ref().and_then(|r| r.rest) {
		app.ui.cancel_timer_for(pop.root, rest);
	}
	let root = pop.root;
	// Focus would stay on a node off the document: such a card goes whole.
	let focused = app
		.ui
		.focused()
		.is_some_and(|f| app.ui.inclusive_ancestors(f).any(|a| a == root));
	let kept = row
		.as_ref()
		.filter(|r| r.lease == Lease::Kept && !focused && app.ui.contains(root));
	match (kept, pop.preview.take()) {
		(Some(_), Some(preview)) => {
			app.ui.detach(root);
			let shell = Shell { root, preview, full: true };
			// One shell is kept: an earlier one's nodes go with it.
			if let Some(old) = app.quicklook.spare.replace(shell)
				&& app.ui.contains(old.root)
			{
				app.ui.remove(old.root);
			}
		},
		(_, preview) => {
			if let Some(preview) = preview {
				preview
					.handle
					.with_view(&mut app.ui, |ui, view| view.reset(ui));
			}
			if let Some(layer) = pop.layer.take() {
				layer.close(&mut app.ui);
			}
			if app.ui.contains(root) {
				app.ui.remove(root);
			}
		},
	}
	if row.is_some() {
		super::files::flyout::release_host(app);
		file::hold_peek(app, None);
	}
	true
}

/// Drops what a parked shell's file view still holds (its views, its
/// text): the teardown [`shut`] left for later. The shell itself stays.
fn trim(app: &mut Tern) {
	let Tern { ui, quicklook, .. } = app;
	if let Some(shell) = quicklook.spare.as_mut().filter(|shell| shell.full) {
		shell
			.preview
			.handle
			.with_view(ui, |ui, view| view.reset(ui));
		shell.preview.doc.borrow_mut().take();
		shell.full = false;
	}
}

/// Whether the peek settled (what `file peek` and `file wait peek` wait
/// for); true without a peek.
///
/// It finished loading and its text is highlighted or its image decoded,
/// and a row's card has its file's stored git versions and their diff.
pub fn settled(app: &Tern) -> bool {
	let Some(pop) = app.quicklook.pop.as_ref() else {
		return true;
	};
	let Some(preview) = &pop.preview else {
		return matches!(pop.target, Target::Url(_));
	};
	let ui = &app.ui;
	let text = preview.doc.borrow();
	pop.loaded
		&& ui.state::<Reveal>(preview.handle.root()).is_none()
		&& pop.row.as_ref().is_none_or(|row| row.git)
		&& preview.handle.view(ui).is_some_and(|view| {
			view.media_settled(ui) && text.as_ref().is_none_or(|doc| view.git_settled(ui, doc))
		})
		&& text
			.as_ref()
			.and_then(Document::highlighter)
			.is_none_or(|h| {
				let (known, lines) = h.progress();
				known >= lines
			})
}

/// What the peek shows, for `state`.
pub fn state(app: &Tern) -> serde_json::Value {
	let Some(pop) = app.quicklook.pop.as_ref() else {
		return serde_json::Value::Null;
	};
	let (target, line) = match &pop.target {
		Target::File(file, line, _) => {
			(file.path.to_string_lossy().into_owned(), line.map(|lines| lines.first))
		},
		Target::Url(url) => (url.clone(), None),
	};
	let text = pop
		.preview
		.as_ref()
		.and_then(|p| p.doc.borrow().as_ref().map(|d| d.text.len_lines()));
	let view = editor(app).and_then(|handle| handle.view(&app.ui));
	serde_json::json!({
		"owner": pop.owner,
		"target": target,
		"line": line,
		"kind": pop.kind.label().as_ref(),
		"lines": text,
		"mode": view.map(|v| v.mode().name()),
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		session::{Session, hosts::LOCAL},
		settings::Settings,
	};

	/// A window laid out at 1280 × 800.
	fn app() -> Tern {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		app.ui.update(0.0);
		app
	}

	/// The text of the open row card's header.
	fn head_text(app: &Tern) -> String {
		let root = app
			.quicklook
			.pop
			.as_ref()
			.filter(|p| p.row.is_some())
			.expect("a row's card")
			.root;
		app.ui.text_content(child(&app.ui, root, "tn-ql-head"))
	}

	#[test]
	fn a_hidden_hover_card_comes_back_as_the_next_rows() {
		let mut app = app();
		let row = Rect::new(20.0, 120.0, 200.0, 22.0);
		let side = Rect::new(0.0, 0.0, 240.0, 800.0);
		let one = FileRef { host: LOCAL, path: "/nowhere/src/one.rs".into() };
		let two = FileRef { host: LOCAL, path: "/nowhere/docs/two.md".into() };
		// `warm`: the read waits for a rest no frame here brings.
		assert!(hover_row(&mut app, &one, row, side, true));
		let first = card(&app).expect("the card");
		assert!(hide_row(&mut app));
		assert!(!is_open(&app) && !app.ui.is_attached(first), "hidden: off the document");
		assert!(hover_row(&mut app, &two, row, side, true));
		let (again, shown) = row_card(&app).expect("the card");
		assert_eq!((again, shown), (first, &two), "the kept shell shows the next row");
		assert_eq!(app.ui.query_all(".tn-ql").unwrap().len(), 1, "one card on the document");
		let head = head_text(&app);
		assert!(head.contains("two.md") && !head.contains("one.rs"), "{head}");
		// Moving on while it shows: still that card, started over.
		assert!(hover_row(&mut app, &one, row, side, true));
		assert_eq!(card(&app), Some(first));
		assert_eq!(app.ui.query_all(".tn-ql").unwrap().len(), 1, "one card on the document");
		let head = head_text(&app);
		assert!(head.contains("one.rs") && !head.contains("two.md"), "{head}");
	}

	#[test]
	fn a_hover_card_shows_the_rules_on_the_first_read() {
		let mut app = app();
		let file = FileRef { host: LOCAL, path: "/nowhere/.gitignore".into() };
		let row = Rect::new(20.0, 120.0, 200.0, 22.0);
		let side = Rect::new(0.0, 0.0, 240.0, 800.0);
		assert!(hover_row(&mut app, &file, row, side, true));
		let bytes = b"generated-output\n";
		let Ready::Text { text, meta, size, cut } = ready(
			bytes.to_vec(),
			file.path.to_string_lossy().into_owned(),
			Kind::Rules,
			bytes.len() as u64,
		) else {
			panic!("expected rules text");
		};
		show_text(&mut app, text, meta, size, cut);
		assert!(
			app.ui
				.text_content(card(&app).unwrap())
				.contains("generated-output")
		);
	}

	#[test]
	fn a_cut_text_ends_at_its_last_whole_line() {
		let part = ready(b"one\ntwo\nthr".to_vec(), String::from("a.rs"), Kind::Code, 64);
		let Ready::Text { text, cut, size, .. } = part else {
			unreachable!("text is decoded");
		};
		assert!(cut && size == 64);
		assert_eq!(&*text.text(0..text.len()), "one\ntwo\n");
		let whole = ready(b"one\ntwo".to_vec(), String::from("a.rs"), Kind::Code, 7);
		let Ready::Text { text, cut, .. } = whole else {
			unreachable!("text is decoded");
		};
		assert!(!cut);
		assert_eq!(&*text.text(0..text.len()), "one\ntwo");
		let Ready::Bytes(bytes, note) = ready(vec![0; 4], String::from("a.bin"), Kind::Hex, 4) else {
			unreachable!("a binary's bytes are shared");
		};
		assert!(bytes.len() == 4 && note.is_none());
	}
}
