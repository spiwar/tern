//! File blocks in the window: opening files and the window side of the file
//! service.
//!
//! The one way to open a file is [`open`] (every entry point goes through it;
//! the ones a person starts go through [`open_from`] first, where plugins'
//! `tern.route.open` handlers may claim it), then what follows a file the
//! tree renamed or trashed ([`moved`],
//! [`removed`]). The file service side: which document each block shows,
//! loading it from its host's file hub
//! ([`crate::files`]), forwarding edits, saves and closes, and the states the
//! blocks show (loading, failures, disk conflicts, read-only).
//!
//! Which block shows a file is the session's policy
//! ([`Session::open_file`](crate::session::Session::open_file), [`Where`]);
//! this module resolves paths (canonical, so two spellings of one file are
//! one block), sends directories to the file tree instead, and renders.
//!
//! One [`Document`] per file per window: two blocks on one file share it
//! (each view keeps its own carets and scroll), and the hub keeps every
//! window's copy in step. Text files load as text chunks (the view paints
//! the first screen before the load ends); binaries and images load as
//! bytes (or show from disk) and follow their file there as a clean text
//! does ([`watched`]).
//!
//! Other blocks (notebooks, boards, databases) read and write their files
//! through the same documents, with a [`DocHandle`] per block and file
//! ([`open_document`]): their changes come in as changes from elsewhere
//! (no editor undo entry, no auto-save), and their saves report to them
//! alone ([`document_save_state`]). [`stat`] and [`fetch_bytes`] ask a
//! host's hub about other files for them.

use std::{
	cell::RefCell,
	path::{Path, PathBuf},
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
};

use stencil_code::{
	Document, FileMeta, Kind, LineRange, MenuContext, Mode, OpenTarget, document::Spot,
};
use stencil_editor::{
	Bar, Crumb, Failure, FailureKind, FileAction, FileHandle, FileView, Load, SaveFailed,
	SaveRequest, Status,
};
use stencil_hash::HashMap;
use stencil_kit::MenuItem;
use stencil_textbuf::{ChangeSet, Rope, Transaction};
use stencil_ui::{Document as UiDocument, Modifiers, NodeId, Sheet, sheet};
use stencil_window::system::{DialogResult, MessageBox, MessageKind, SaveDialog};

use super::{
	Tern, guard,
	reactive::{self, Change, Phase, Reaction},
	services::Capability,
};
pub use crate::session::file::{FileRef, Open, Where};
use crate::{
	daemon::client::Client,
	files::{
		client::{self, FileEvent, Origin},
		wire,
	},
	plugins::{self, Decision, OpenRequest},
	session::{Pane, hosts::HostId},
	settings::AutoSave,
};

pub(in crate::view) const FILE_PHONE: Sheet = sheet!("../../styles/file-phone.css");
const PHONE_CODE: Sheet = sheet!("../../styles/file-phone-code.css", rail);
const PHONE_DIFF: Sheet = sheet!("../../styles/file-phone-diff.css");
const PHONE_HEX: Sheet = sheet!("../../styles/file-phone-hex.css");
const PHONE_MEDIA: Sheet = sheet!("../../styles/file-phone-media.css");
const PHONE_TABLE: Sheet = sheet!("../../styles/file-phone-table.css");

/// The service outlives individual views: hot-exit buffers and other blocks'
/// document handles stay connected even when there are no editor panes.
pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.stage.root();
	app.subscribe(owner, &[Capability::Files], poll);
	#[cfg(desktop)]
	reactive::install::<vimrc::Import>(&mut app.ui, owner, ());
	reactive::install::<bind::Documents>(&mut app.ui, owner, ());
	reactive::install::<bind::FileStatus>(&mut app.ui, owner, ());
}

/// Shows a plugin's answer to the hover a file editor asked about, while
/// the pointer still rests there (`editor_hover`, `ev:reply`).
#[cfg(native)]
pub(crate) fn plugin_hover_replies(app: &mut Tern) {
	lsp::hover::plugin_replies(app);
}

/// The file block's stage registration. The block wears its file type's
/// icon, its toolbar ends in a close button, and it tells the pane header
/// whether it saves and where its caret is, which the header shows in the
/// toolbar in turn. A provisional file block becomes the more specific block
/// its host binds: it no longer accepts the pane, so the stage retires it.
pub(in crate::view) static FACTORY: super::block::Factory = super::block::Factory {
	accepts: |_, pane| pane.file().is_some(),
	prepare: Some(|app, id| Box::new(editor_host::policy(app, id))),
	mount:   |mut cx| {
		let policy: stencil_editor::EditorPolicy = cx.prepared();
		let id = cx.pane.id;
		let block = cx.pane.file().expect("a file block");
		cx.chrome(block.icon(), "file");
		let rendered = cx.session.settings.files.markdown_rendered;
		let ui = cx.ui;
		// FileView reads its policy when mounting and lends the same source
		// to every editor it creates, including after a mode switch.
		ui.provide(cx.slots.body, policy);
		let source = Rc::new(editor_host::SharedEditorSource::default());
		let handle =
			FileHandle::mount(ui, cx.slots.body, block.kind, block.mode, rendered, source.clone());
		let root = handle.root();
		editor_host::wire(ui, root, id);
		comments::install(ui, handle, id);
		data::watch_access(ui, root);
		reactive::install::<bind::FilePane>(ui, root, (id, source));
		let close = handle
			.with_view(ui, |ui, view| {
				ui.attach_component_sheets(view.toolbar(), "toolbar", &[
					FILE_PHONE,
					PHONE_CODE,
					PHONE_DIFF,
					PHONE_MEDIA,
				]);
				view.add_close(ui, &super::commands::Command::ClosePane.title())
			})
			.expect("mounted file view");
		super::stage::closes(ui, close, id);
		Box::new(handle)
	},
	sync:    None,
	detach:  None,
	focus:   Some(|app, id| {
		// Its shown view takes the keys unless focus is already inside the
		// block (its location field, find bar, a popover).
		let Tern { ui, stage, .. } = app;
		if let Some(handle) = stage.registered::<FileHandle>(id).copied()
			&& !handle.view(ui).is_some_and(|v| v.holds_focus(ui))
		{
			handle.with_view(ui, |ui, v| v.focus(ui));
		}
	}),
	fit:     Some(views::fit),
	head:    Some(&super::block::Head {
		read: |view, ui| {
			view
				.downcast_ref::<FileHandle>()
				.and_then(|h| h.view(ui))
				.map_or((false, String::new()), |v| (v.saving(), v.summary(ui)))
		},
		show: |view, ui, facts| {
			if let Some(&handle) = view.downcast_ref::<FileHandle>() {
				handle.with_view(ui, |ui, v| v.set_facts(ui, facts));
			}
		},
	}),
	phone:   None,
};

mod actions;
mod bind;
pub(in crate::view) mod blame;
mod close;
pub(in crate::view) mod code_host;
pub mod comments;
mod content;
mod context_menu;
mod data;
mod disk;
pub(in crate::view) mod editor_host;
mod editorconfig;
mod events;
mod fetch;
mod format;
mod gitfiles;
mod grammars;
mod handles;
mod info;
pub mod inline_ai;
mod loading;
pub(in crate::view) mod lsp;
pub mod nav;
mod notes;
mod opening;
mod outline;
mod paste;
mod paths;
pub mod phone;
pub mod predict;
mod preview;
mod quick;
mod record;
mod saves;
pub mod send;
#[cfg(native)]
pub mod served;
pub mod sheets;
mod undo;
mod views;
#[cfg(desktop)]
mod vimrc;
mod web;
mod wiki;

use actions::*;
pub use actions::{
	action, command, find, find_bar, has_changes, insert_snippet, open_snippet_picker,
	run_code_chord, run_markdown_chord, toggle_vim_mode, toggle_wrap, wraps,
};
pub(crate) use bind::shown_kind;
pub(super) use bind::{editor_prefs, forget_removed_hosts, sync_preview};
pub(super) use close::loses_text;
use close::*;
pub use close::{close_now, close_pane, guard_close, quit, show_table};
#[cfg(native)]
pub(super) use code_host::{peek, selection_changed, stage};
pub(super) use content::open_text;
#[cfg(native)]
pub(super) use content::read_content;
pub use content::{bar_name, clock_due, disk_caught_up, focused, load, settled, text};
#[cfg(desktop)]
pub(crate) use content::{document_edit, document_pane, document_saved, document_snapshot};
pub use context_menu::menu;
use context_menu::*;
pub(super) use context_menu::{groups, open_with_menu, send_item};
pub use disk::subtitle as disk_subtitle;
#[cfg(native)]
pub(super) use editor_host::mode;
pub use events::{hold_loads, poll};
#[cfg(desktop)]
pub(crate) use fetch::fetch_download;
#[cfg(wasm)]
pub(super) use fetch::fetch_web_download;
use fetch::*;
pub(crate) use fetch::{
	cancel_fetches, fetch_asset, inspect, looking_up, read_through, stream_copy, worker_io,
};
pub(super) use fetch::{
	end_search, end_workspace_symbols, fetch_image, read_profile, replace, search,
	search_with_options, workspace_symbols,
};
pub use fetch::{
	fetch_bytes, fetch_range, fetch_thumbnail, fetched_bytes, fetched_bytes_under, stat,
};
pub use format::{format_document, format_selection};
#[cfg(native)]
pub(super) use gitfiles::{parse_runs, set_synthetic_runs};
use handles::*;
pub use handles::{
	change_document, close_document, discard_document, document, document_save_state, open_document,
	reopen_document, replace_document, revert_document, save_document, unsaved_text,
};
use loading::*;
pub(crate) use lsp::request_format;
pub(in crate::view) use lsp::supports as supports_lsp;
use notes::*;
pub use notes::{new_note, note_undo_pending, reopen_last_note, seeded_note};
use opening::*;
#[cfg(native)]
pub use opening::{Held, open_held};
pub use opening::{associations, goto, moved, open, open_files, open_from, removed};
pub(super) use opening::{
	glimpsed, open_found, open_linked, open_resolved, open_source, show_source, source_target,
	toggles_page,
};
use paste::*;
pub use paste::{paste_markdown_image, pasted_markdown, takes_image, takes_markdown};
#[cfg(desktop)]
pub(crate) use paths::resolve_job;
pub(super) use paths::{HubPath, linked_file, look_up};
pub use paths::{file_url, link_path, page_url, pane_dir};
pub(crate) use paths::{normalize, resolve, resolve_at};
pub use phone::{Return, keep_as_tab, open_page, phone_crumbs, phone_pop};
pub(super) use preview::{PreviewData, Previewed, TEXT_BYTES, preview_file, preview_text};
pub use quick::quick_look;
use saves::*;
pub use saves::{auto_save_pending, save, saving, window_blurred};
use views::*;
pub use views::{record_soon, tick};

/// How long a save may run before the dirty dot turns into a ring (ms).
const SAVING_MS: f64 = 150.0;
/// How long the "Updated from disk" chip stays (ms).
const UPDATED_MS: f64 = 2_000.0;
/// How long a binary's file must rest after a change before its blocks
/// read it again (ms): a build writing a PDF for seconds reloads it once,
/// written.
const SETTLE_MS: f64 = 400.0;

#[derive(Default)]
struct QueryResults {
	pending:  HashMap<u64, Option<(bool, String)>>,
	canceled: Vec<u64>,
}

/// A pending path query owned by its caller, not by an editor.
#[cfg(desktop)]
pub struct LspQuery {
	ticket: u64,
	map:    std::rc::Weak<RefCell<QueryResults>>,
	wake:   stencil_thread::Wake,
}

#[cfg(desktop)]
impl LspQuery {
	/// Takes the hub's reply once it arrives.
	pub fn take(&self) -> Option<(bool, String)> {
		let map = self.map.upgrade()?;
		let mut state = map.borrow_mut();
		state.pending.get(&self.ticket)?.as_ref()?;
		state.pending.remove(&self.ticket)?
	}
}

#[cfg(desktop)]
impl Drop for LspQuery {
	fn drop(&mut self) {
		if let Some(map) = self.map.upgrade() {
			let mut state = map.borrow_mut();
			if state.pending.remove(&self.ticket) == Some(None) {
				state.canceled.push(self.ticket);
				drop(state);
				self.wake.wake();
			}
		}
	}
}

/// The window's open files and its link to their hubs.
#[derive(Default)]
pub struct Files {
	/// The file service client (one link per host).
	client:               client::Files,
	lsp_queries:          Rc<RefCell<QueryResults>>,
	/// Hosts linked so far, with the daemon connection each goes through
	/// (`None`: this machine's in-process hub).
	linked:               Vec<(HostId, Option<Client>)>,
	/// This machine runs its hub in-process (no daemon).
	local:                bool,
	/// Every open document.
	docs:                 Vec<Doc>,
	/// Index of [`Self::docs`] by document id.
	doc_index:            HashMap<u64, usize>,
	/// What each block shows: block id, the session's epoch for it, doc.
	blocks:               Vec<DocumentBinding>,
	/// Index of [`Self::blocks`] by block id.
	block_index:          HashMap<u64, usize>,
	/// The blocks a dialog asks about, one entry per dialog waiting for an
	/// answer (no auto-save meanwhile).
	asking:               Vec<u64>,
	/// Blocks told once that they are read-only.
	told:                 Vec<u64>,
	/// The window's waker, for the documents' highlighters.
	waker:                stencil_thread::Wake,
	/// Blocks awaiting a host-owned format probe before binding a document.
	routes:               HashMap<u64, opening::Route>,
	/// A deliberate mode choice for a block's current file epoch. Unlike a
	/// provisional default, it survives compatible content detection.
	choices:              HashMap<u64, (u64, bool)>,
	/// Byte fetches for other things than a document's own bytes.
	fetches:              Vec<Fetch>,
	/// Disk work whose result is delivered on the next file service wake, for
	/// its owner or, without one, a followed link ([`paths::look_up`]).
	io:                   Vec<(Option<ReadOwner>, IoPoll)>,
	/// Downloads of the web images rendered Markdown shows.
	web:                  web::Downloads,
	/// On-demand Tree-sitter WebAssembly grammar downloads.
	#[cfg_attr(not(native), allow(dead_code))]
	grammars:             grammars::GrammarDownloads,
	/// Files opened lately, newest first (the Files scope lists them on
	/// top).
	recent:               Vec<FileRef>,
	/// Notes closed whose Undo has not run out: deleted when it does.
	closing:              Vec<ClosedNote>,
	/// New notes waiting for their (empty) text to load, and what they
	/// start out holding ([`seeded_note`]).
	seeds:                Vec<(FileRef, String)>,
	/// Texts to open as notes of their own ([`FileEvent::Draft`]).
	drafts:               Vec<(HostId, Rope)>,
	/// Wikilinks' walks for notes and the notes they create ([`wiki`]).
	wiki:                 wiki::Wiki,
	/// A recording of where the views stand is due ([`record_soon`]).
	recording:            bool,
	/// The auto-save delay's timer is set ([`arm_auto_save`]).
	auto_timer:           bool,
	/// Blocks' own documents ([`open_document`]).
	handles:              Vec<Bound>,
	/// Index of [`Self::handles`] by [`DocHandle`] id.
	handle_index:         HashMap<u64, usize>,
	/// The last [`DocHandle`] given out.
	last_handle:          u64,
	/// Stats [`stat`] asked, by ticket, and where each answer goes.
	stats:                Vec<(u64, StatReply)>,
	/// Pasted images on their way into their notes, in the order pasted
	/// ([`save_with_note`]).
	note_images:          Vec<NoteImage>,
	/// Byte fetches of blocks that ended ([`fetch_bytes`]): block, key,
	/// bytes or why not.
	arrived:              Vec<(u64, String, Fetched)>,
	/// The document the Files pane's hover card holds open ([`hold_peek`]).
	peeked:               Option<u64>,
	/// The phone's file pages' ways back ([`phone::Pages`]).
	pages:                phone::Pages,
	/// A tab or session closing as its blocks' unsaved text is settled
	/// ([`guard_close`]).
	settling:             Settling,
	/// Loads stop after each document's first chunk ([`hold_loads`]).
	hold:                 bool,
	/// The events held back meanwhile, in order.
	held:                 Vec<FileEvent>,
	/// Temporary copies written for document attachments opened in file blocks
	/// An attachment file opened from another view (`open_attachment`), removed
	/// on drop.
	attachments:          Vec<LocalCopy>,
	/// Package scripts and commands data views run in terminal panes.
	runs:                 Vec<data::Run>,
	/// Files opened beside a data view, waiting to reveal a key.
	reveals:              Vec<data::Reveal>,
	/// Rules files' censuses and workflows' runs under way.
	probes:               gitfiles::GitFiles,
	/// Window-side LSP state (overlays, diagnostics cache, server status).
	lsp:                  lsp::LspState,
	/// In-flight format requests (`Format Document`, `Format Selection`,
	/// `Format on Save`).
	formats:              Vec<format::PendingFormat>,
	/// Debounced FIM edit prediction worker and cross-file context.
	pub(super) predict:   predict::PredictEngine,
	/// Active streaming Inline AI edit requests.
	pub(super) inline_ai: inline_ai::InlineAiEngine,
	/// Workspace-wide global navigation jump history (`⌃-` / `⌃⇧-`, Vim `⌃O` /
	/// `⌃I`).
	jumps:                nav::JumpHistory,
	/// Off-thread git blame loader and per-document cache.
	blame:                blame::BlameManager,
	/// Comments on rendered documents ([`comments`]).
	comments:             comments::Comments,
	/// `.editorconfig` overrides per document of a file on this machine, read
	/// once when a block first binds it.
	editorconfigs:        HashMap<u64, editorconfig::EditorConfig>,
	/// The selected Vim configuration, shared by file and draft editors.
	vimrc:                Option<Arc<stencil_code::Vimrc>>,
	/// The current request, including after it finishes or fails.
	#[cfg(desktop)]
	vimrc_path:           Option<Arc<str>>,
}

/// Where closing a tab or session stands with the unsaved text of its file
/// blocks ([`guard_close`]).
#[derive(Default)]
struct Settling {
	/// Blocks whose unsaved text the user chose not to save: the close
	/// loses it without asking again.
	discarded:   Vec<u64>,
	/// The close waiting on saves, and the blocks whose saves it waits on.
	after_saves: Option<(guard::Target, Vec<u64>)>,
	/// The close goes on after an answer ([`go_on`]): what was settled
	/// stays settled.
	continuing:  bool,
}

/// The stored git versions of a peeked document.
pub(super) enum PeekGit {
	Pending,
	Ready(Box<Option<stencil_code::git::Bases>>),
}

/// The document [`hold_peek`] holds, as far as it loaded.
pub(super) enum Peeked {
	/// Still arriving.
	Loading,
	/// Its text, metadata and stored git versions once the hub reads them.
	Text(Rope, FileMeta, PeekGit),
	/// It is no text the hub holds (a binary, too large, gone): read it
	/// by its bytes instead.
	Other,
}

/// Holds `file`'s document open for the Files pane's hover card (`None`:
/// lets it go), so its text and stored git versions load as a block's do,
/// and a block opening it next finds it loaded: one let go closes at the
/// next sync unless a block bound it (a click glimpsing the card's file).
/// False when `file`'s host has no hub linked.
pub(super) fn hold_peek(app: &mut Tern, file: Option<&FileRef>) -> bool {
	let files = &mut app.files;
	let held = match file.filter(|f| files.is_linked(f.host)) {
		Some(file) => Some(if let Some(d) = files.doc_of(file) {
			d.id
		} else {
			let id = files.client.open(file, false);
			files.push_doc(Doc::new(id, file.clone(), Kind::guess(&file.path)));
			id
		}),
		None => None,
	};
	files.peeked = held;
	held.is_some()
}

/// The document [`hold_peek`] holds, as far as it loaded; `None` without
/// one.
pub(super) fn peeked(app: &Tern) -> Option<Peeked> {
	let id = app.files.peeked?;
	let doc = app.files.doc(id)?;
	if doc.error.is_some() || matches!(doc.load, Load::Failed(_)) {
		return Some(Peeked::Other);
	}
	let text = doc.text.as_ref().filter(|_| doc.load == Load::Ready);
	Some(text.map_or(Peeked::Loading, |text| {
		let text = text.borrow();
		Peeked::Text(text.text.clone(), text.meta.clone(), doc.peek_git())
	}))
}

/// The stored git versions of the document [`hold_peek`] holds, for a card
/// that shows its text already and waits only for them: what [`peeked`]
/// would say of them, without copying the text again. `None` while
/// `peeked` has no text to give.
pub(super) fn peeked_git(app: &Tern) -> Option<PeekGit> {
	let id = app.files.peeked?;
	let doc = app.files.doc(id)?;
	let failed = doc.error.is_some() || matches!(doc.load, Load::Failed(_));
	(!failed && doc.text.is_some() && doc.load == Load::Ready).then(|| doc.peek_git())
}

/// A block's fetched file bytes ([`fetch_bytes`]), or why not.
pub type Fetched = Result<Arc<[u8]>, String>;

/// Where a [`stat`] or [`fetch::locate`] answer goes: the file's canonical
/// path on its host, and what it is.
type StatReply = Box<dyn FnOnce(&mut Tern, Result<(String, wire::Stat), wire::Error>)>;

/// A block's own document on a file ([`open_document`]): what a notebook,
/// board or database block reads and writes its file through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DocHandle(u64);

/// A [`DocHandle`]: its block, its file and the document it binds.
struct Bound {
	/// The handle.
	handle:  DocHandle,
	/// The block it belongs to (it goes with the block).
	block:   u64,
	/// The file.
	file:    FileRef,
	/// A missing file opens as a new, empty one.
	create:  bool,
	/// The document (client id) once its host's hub is linked.
	doc:     Option<u64>,
	/// Where its last save stands.
	save:    SaveState,
	/// Text [`replace_document`] gave before the document loaded.
	text:    Option<String>,
	/// A save [`save_document`] asked before the document loaded: to, over,
	/// create folders.
	saving:  Option<(Option<PathBuf>, Option<u64>, bool)>,
	/// [`close_document`] ran: it goes once what waits above is sent.
	closing: bool,
}

/// A block document as its block reads it ([`document`]).
#[derive(Clone, Debug)]
pub struct DocState {
	/// Where the load stands.
	pub load:      Load,
	/// The text (while it loads, what arrived; `None` for a binary).
	pub text:      Option<Rope>,
	/// The text's version: any change from anywhere bumps it.
	pub version:   u64,
	/// Bumped when the text changes from the disk (a reload, a revert, a
	/// hub that reopened it) or a save no handle asked for wrote it
	/// (another window's, a file block's).
	pub disk_seq:  u64,
	/// The text matches the disk.
	pub clean:     bool,
	/// The file does not exist (yet, or any more): a save creates it.
	pub missing:   bool,
	/// Why changes are refused.
	pub read_only: Option<String>,
	/// Decoding replaced bytes its encoding can't read: a save would not
	/// write them back.
	pub lossy:     bool,
	/// Why the hub could not open it as text.
	pub failed:    Option<wire::Error>,
}

/// Where a block document's last save stands ([`document_save_state`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SaveState {
	/// None asked.
	#[default]
	Idle,
	/// Asked, not written yet.
	Saving,
	/// Written (`created`: the file did not exist before).
	Saved {
		/// The save created the file.
		created: bool,
	},
	/// It failed, for this reason.
	Failed(String),
	/// The file changed on disk since the document last matched it: the
	/// disk as it is now (save with its hash as `over` to overwrite).
	Changed(wire::Disk),
}

/// A note closed whose Undo has not run out: what brings it back as it
/// was.
struct ClosedNote {
	/// The note.
	file: FileRef,
	/// Where its view stood.
	view: crate::session::file::ViewState,
	/// How it was shown (rendered or source).
	mode: Mode,
}

/// How long the views rest (caret, selection, scroll) before where they
/// stand is recorded into the session, which publishes it.
const RECORD_MS: f64 = 500.0;

/// How long a closed note can come back (the Undo toast's 6 s and its
/// fade) before it is deleted.
const NOTE_UNDO_MS: f64 = 6_500.0;

/// How many recently opened files the Files scope remembers.
const RECENT: usize = 10;

/// A byte fetch in flight and what it is for.
struct Fetch {
	/// The client's ticket.
	ticket: u64,
	/// What asked.
	what:   Fetching,
	/// The bytes so far.
	bytes:  Vec<u8>,
	/// The file's whole size (the fetch may ask for less).
	size:   u64,
}

/// What a [`Fetch`] is for.
enum Fetching {
	/// An asset block `id`'s view referenced by `path` (a Markdown image).
	Asset(u64, String),
	/// The disk version of block `id`'s file, for Compare.
	Disk(u64),
	/// The disk version of block `id`'s file, for the phone's
	/// changed-on-disk card ([`disk::fetched`]).
	Note(u64),
	/// A host-generated PNG; the caller owns its lifetime, not a pane.
	Thumbnail(ThumbnailReply),
	/// A bounded read for a viewer; the callback receives the file's whole size.
	Read(ReadOwner, ReadReply),
	/// A Markdown image shared by all panes on the host.
	Image(FileRef),
	/// Bytes block `block` asked for under a key ([`fetch_bytes`]).
	Block(u64, String),
	/// Profile block `block`'s file, parsed as its pieces come
	/// ([`read_profile`]).
	Profile(u64),
	/// A file of download `job`, written where it goes as its pieces come
	/// ([`fetch_download`]).
	#[cfg(desktop)]
	Download(u64),
	/// A file the browser collects in a Blob for Download.
	#[cfg(wasm)]
	WebDownload(crate::view::web_download::Read),
	/// A file a remote host's page asked for, handed to it as its pieces
	/// come ([`served`]).
	#[cfg(native)]
	Page(crate::daemon::remote::FileAsk),
}

type ReadReply = Box<dyn FnOnce(&mut Tern, Result<(Vec<u8>, u64), wire::Error>)>;
type ThumbnailReply = Box<dyn FnOnce(&mut Tern, Option<Vec<u8>>)>;
type IoDone = Box<dyn FnOnce(&mut Tern)>;
type IoPoll = Box<dyn FnMut() -> Option<IoDone>>;

/// Document ids are hub tickets, not viewer/block ids.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadOwner {
	Document(u64),
	Viewer(u64),
}

/// Where the platform's reader or player (`stencil_editor::Media::External`:
/// PDFs, video, audio) reads a host's file from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadFrom {
	/// The file itself, on this machine's disk.
	Disk,
	/// A [`LocalCopy`]: the file is on another host, or it is a revision of
	/// it.
	Copy,
	/// The browser video player decodes a bounded in-memory copy.
	Memory,
	/// No disk or player for this format in the browser.
	Nowhere,
}

impl ReadFrom {
	/// Chooses a source for a reader or player on this client.
	pub(crate) const fn here(
		host: crate::session::hosts::HostId,
		revision: bool,
		kind: Kind,
	) -> Self {
		Self::of(host, revision, kind, cfg!(wasm))
	}

	const fn of(
		host: crate::session::hosts::HostId,
		revision: bool,
		kind: Kind,
		browser: bool,
	) -> Self {
		if browser {
			if matches!(kind, Kind::Video) {
				Self::Memory
			} else {
				Self::Nowhere
			}
		} else if host == crate::session::hosts::LOCAL && !revision {
			Self::Disk
		} else {
			Self::Copy
		}
	}
}

/// The browser buffers a video before handing it to the player; bound the
/// download.
pub(crate) const WEB_VIDEO_MAX: u64 = 512 << 20;

/// A file's copy on this machine for the platform's reader or player
/// (`stencil_editor::Media::External` needs a local path): a remote file
/// streamed down, or a git revision's bytes. It lives in this session's
/// temporary directory under its owner's key (a document, a media viewer)
/// and is removed when dropped.
pub(crate) struct LocalCopy(std::path::PathBuf);

impl LocalCopy {
	/// A new, empty copy named after `file`'s name, for owner `key`.
	fn create(key: u64, file: &FileRef) -> std::io::Result<(std::fs::File, Self)> {
		let name = file
			.path
			.file_name()
			.map_or_else(|| std::ffi::OsString::from("file"), ToOwned::to_owned);
		Self::open(key, &name)
	}

	/// A copy of `bytes` named `name` (its extension tells the reader the
	/// format), for owner `key`.
	pub(crate) fn write(key: u64, name: &std::ffi::OsStr, bytes: &[u8]) -> std::io::Result<Self> {
		use std::io::Write as _;
		let (mut out, copy) = Self::open(key, name)?;
		out.write_all(bytes)?;
		Ok(copy)
	}

	/// The copy's path.
	pub(crate) fn path(&self) -> &std::path::Path {
		&self.0
	}

	/// Creates owner `key`'s empty file `name`, in a folder of its own: a
	/// fresh copy of a file that changed has another address than the copy
	/// it replaces (which goes when dropped). The web client has no files of
	/// its own ([`ReadFrom::Nowhere`]): an error.
	fn open(key: u64, name: &std::ffi::OsStr) -> std::io::Result<(std::fs::File, Self)> {
		/// Tells one owner's copies apart.
		static NEXT: AtomicU64 = AtomicU64::new(0);
		if cfg!(wasm) {
			return Err(std::io::Error::new(
				std::io::ErrorKind::Unsupported,
				"no local files in the browser",
			));
		}
		let n = NEXT.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir()
			.join(format!("tern-files-{}", std::process::id()))
			.join(format!("{key}-{n}"));
		std::fs::create_dir_all(&dir)?;
		let path = dir.join(name);
		Ok((std::fs::File::create(&path)?, Self(path)))
	}
}

impl Drop for LocalCopy {
	fn drop(&mut self) {
		let _ = std::fs::remove_file(&self.0);
		if let Some(dir) = self.0.parent() {
			let _ = std::fs::remove_dir(dir);
		}
	}
}

/// A file-service binding, independent of whether the editor is mounted.
/// The epoch changes on replacement, not on edits or clean disk reloads.
#[derive(Clone, Copy, Debug)]
struct DocumentBinding {
	id:    u64,
	epoch: u64,
	doc:   u64,
}

/// A view waiting to show its file's first change against git
/// ([`crate::session::file::Start::FirstChange`]): the stored versions
/// arrive and the diff runs off the UI thread, so it moves there once they
/// land, and only if the view has not moved since it started waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FirstChange {
	/// Not waiting.
	#[default]
	Off,
	/// Waiting; where the view stood (primary selection, scroll anchor)
	/// when it first had a place (`None`: not yet).
	Armed(Option<(stencil_textbuf::Selection, usize)>),
}

impl FirstChange {
	/// Starts waiting.
	pub(super) const fn arm() -> Self {
		Self::Armed(None)
	}

	/// Advances on `view` showing `doc` (`git_known`: the file's stored
	/// versions arrived, or none exist): once the view's diff for this text
	/// landed, moves the caret to the first change and centers it (no
	/// change: stays at the top) and stops; a view the user moved
	/// meanwhile stops where it is. Whether it moved the view.
	pub(super) fn advance(
		&mut self,
		ui: &mut UiDocument,
		view: &mut FileView,
		doc: &Document,
		git_known: bool,
	) -> bool {
		let Self::Armed(start) = *self else {
			return false;
		};
		let Some(at) = view.position(ui, doc) else {
			return false;
		};
		let now = (at.selection, at.top);
		match start {
			None => *self = Self::Armed(Some(now)),
			Some(was) if was != now => {
				*self = Self::Off;
				return false;
			},
			Some(_) => {},
		}
		if !git_known || !view.git_settled(ui, doc) {
			return false;
		}
		*self = Self::Off;
		let Some(line) = view.first_change(ui, doc) else {
			return false;
		};
		view.goto(ui, doc, (line + 1).into(), None);
		true
	}
}

/// A question a dialog asks about a block.
#[derive(Clone, Debug)]
enum Ask {
	/// Where to Save As.
	SaveAs(u64),
	/// Save, don't save or cancel closing dirty block `id`.
	Close(u64),
	/// Save, don't save or cancel closing tab or session `target`, whose
	/// `blocks` hold unsaved text the close would lose ([`guard_close`]).
	CloseAll { blocks: Vec<u64>, target: guard::Target },
	/// Save, don't save or cancel showing dirty block `id`'s file as a
	/// table ([`show_table`]).
	Table(u64),
	/// Overwrite a file that changed on disk (its hash now).
	Overwrite(u64, u64),
}

impl Ask {
	/// The blocks asked about.
	fn blocks(&self) -> &[u64] {
		match self {
			Self::SaveAs(id) | Self::Close(id) | Self::Table(id) | Self::Overwrite(id, _) => {
				std::slice::from_ref(id)
			},
			Self::CloseAll { blocks, .. } => blocks,
		}
	}
}

/// How a block leaves once its text is written (Save in a question about
/// it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leave {
	/// It closes.
	Close,
	/// Its file's table takes its place ([`show_table`]).
	Table,
	/// Its file is staged as resolved and the page goes
	/// ([`disk::staged`]).
	Stage,
}

/// Where a note's Save As stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum SaveAs {
	/// None under way.
	#[default]
	Idle,
	/// Its hub has not answered the one to this path: the note is not closed
	/// (which would delete it) and takes no image (its hub refuses them).
	Pending(PathBuf),
	/// The last one, to this path, failed: the block says so until the user
	/// saves again, whatever the note's own saves do.
	Failed(PathBuf),
}

impl SaveAs {
	/// Whether its hub has not answered.
	const fn pending(&self) -> bool {
		matches!(self, Self::Pending(_))
	}
}

/// One open file.
struct Doc {
	/// The client's id for it.
	id:          u64,
	/// The file.
	file:        FileRef,
	/// What it is (from the extension until its bytes say): the one
	/// decision every block showing it follows
	/// ([`follow_kinds`](bind::follow_kinds)).
	kind:        Kind,
	/// Its text, for text kinds once the hub sent its metadata.
	text:        Option<Rc<RefCell<Document>>>,
	/// Inspected prefix when the native reader or hex pager holds the file,
	/// not its bytes. Sibling blocks can route immediately from the same head.
	head:        Option<Arc<[u8]>>,
	/// Its bytes, for binary kinds once they arrived.
	bytes:       Option<Arc<[u8]>>,
	/// Its file paged from disk for the hex view (a binary or a text past
	/// the text limit on this machine: never read whole).
	pages:       Option<Arc<dyn stencil_editor::ByteSource>>,
	/// Bytes arriving for binary kinds (ticket, buffer).
	fetch:       Option<(u64, Vec<u8>)>,
	/// The local copy of a remote External file, once it arrived.
	local:       Option<LocalCopy>,
	/// Where the load stands.
	load:        Load,
	/// The file on disk as last seen (`None`: new or removed).
	disk:        Option<wire::Disk>,
	/// The path did not exist: the first save creates it.
	new_file:    bool,
	/// Why edits are refused.
	read_only:   Option<String>,
	/// The disk bar.
	bar:         Bar,
	/// Unsaved text came from a hot-exit journal.
	restored:    bool,
	/// Reloaded from disk at this time (the quiet chip).
	updated:     Option<f64>,
	/// A save started at this time.
	saving:      Option<f64>,
	/// The last save that left nothing unsaved finished at this time (the
	/// phone's `✓ Saved` under the title).
	saved:       Option<f64>,
	/// How many undo steps the text held at that save (the edits since
	/// count from it).
	saved_undo:  usize,
	/// The last save failed (the block shows why, with the fix).
	save_failed: Option<SaveFailed>,
	/// Where its Save As stands, for a note.
	save_as:     SaveAs,
	/// Blocks leaving once this save finishes.
	leaving:     Vec<(u64, Leave)>,
	/// The user kept their text over this disk version (its hash): the next
	/// save overwrites it without asking.
	over:        Option<u64>,
	/// The file's size.
	size:        u64,
	/// Modification time (ns since the epoch).
	mtime:       Option<i64>,
	/// The text version a note's title was taken from.
	titled:      Option<u64>,
	/// Its stored versions in its repository (the inline git diff).
	git:         Option<stencil_code::git::Bases>,
	/// The hub said what they are (none, too).
	git_known:   bool,
	/// Stages sent and not answered.
	staging:     u32,
	/// This window changed the text since it was last saved: what
	/// auto-save may write (another window's edits are its own to save).
	edited:      bool,
	/// When the auto-save delay runs out ([`AutoSave::AfterDelay`]).
	auto_at:     Option<f64>,
	/// The save in flight is an auto-save: a disk change it runs into
	/// raises the conflict bar instead of asking.
	auto:        bool,
	/// Bumped as [`DocState::disk_seq`] says.
	disk_seq:    u64,
	/// Why the hub could not open it ([`DocState::failed`]).
	error:       Option<wire::Error>,
	/// Who asked each save in flight, oldest first: a block (`None`), or
	/// a handle and whether the file was missing then.
	savers:      std::collections::VecDeque<Option<(DocHandle, bool)>>,
	/// A binary's file on disk as its watch last told ([`watched`]).
	seen:        Option<Result<wire::Stat, wire::Error>>,
	/// This window's text when its hub reopened the file, until the fresh
	/// text has loaded ([`reopened`]).
	mine:        Option<Mine>,
}

/// A document's text when its hub lost the buffer and reopened the file
/// ([`FileEvent::Reopened`]), and what this window knew of it then.
struct Mine {
	/// The text.
	text:     Rope,
	/// It held text the disk did not.
	dirty:    bool,
	/// The disk it was last told of.
	disk:     Option<wire::Disk>,
	/// The conflict bar showed.
	conflict: bool,
}

impl Doc {
	/// Whether its hub said what it holds: its text is on the way, or why not.
	const fn answered(&self) -> bool {
		self.text.is_some() || self.error.is_some()
	}

	/// A Save As of this note to `to` was sent to its hub.
	fn save_as_sent(&mut self, to: PathBuf) {
		self.save_as = SaveAs::Pending(to);
		self.save_failed = None;
	}

	/// No answer to a Save As under way comes any more: the blocks waiting
	/// for it stay.
	fn save_as_lost(&mut self) {
		if self.save_as.pending() {
			self.save_as = SaveAs::Idle;
			self.leaving.clear();
		}
	}

	/// Its stored git versions as a hover card takes them ([`peeked`]).
	fn peek_git(&self) -> PeekGit {
		if self.git_known {
			PeekGit::Ready(Box::new(self.git.clone()))
		} else {
			PeekGit::Pending
		}
	}

	/// A document about to open `file` as client doc `id`.
	fn new(id: u64, file: FileRef, kind: Kind) -> Self {
		Self {
			id,
			file,
			kind,
			text: None,
			head: None,
			bytes: None,
			pages: None,
			fetch: None,
			local: None,
			load: Load::Opening,
			disk: None,
			new_file: false,
			read_only: None,
			bar: Bar::None,
			restored: false,
			updated: None,
			saving: None,
			saved: None,
			saved_undo: 0,
			save_failed: None,
			save_as: SaveAs::Idle,
			leaving: Vec::new(),
			over: None,
			size: 0,
			mtime: None,
			titled: None,
			git: None,
			git_known: false,
			staging: 0,
			edited: false,
			auto_at: None,
			auto: false,
			disk_seq: 0,
			error: None,
			savers: std::collections::VecDeque::new(),
			seen: None,
			mine: None,
		}
	}
}

/// What [`open_from`] did with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
	/// A block shows it (a plugin block a route chose included).
	Block(u64),
	/// A plugin's route took it with no block to show: it followed a URL
	/// instead, or handled the file itself (`handled = true`).
	Routed,
	/// Nothing opened it.
	Failed,
}

impl Opened {
	/// The block showing the file, if one does.
	pub const fn block(self) -> Option<u64> {
		match self {
			Self::Block(id) => Some(id),
			Self::Routed | Self::Failed => None,
		}
	}
}

impl From<Option<u64>> for Opened {
	fn from(block: Option<u64>) -> Self {
		block.map_or(Self::Failed, Self::Block)
	}
}

impl Files {
	/// Issues a local read-only query without creating a document in the window.
	#[cfg(desktop)]
	pub fn lsp_query(&mut self, path: String, method: &str, params: serde_json::Value) -> LspQuery {
		let ticket =
			self
				.client
				.lsp_query(crate::session::hosts::LOCAL, path, method, params.to_string());
		self.lsp_queries.borrow_mut().pending.insert(ticket, None);
		LspQuery { ticket, map: Rc::downgrade(&self.lsp_queries), wake: self.waker.clone() }
	}

	/// Whether the file service has a live link to `host`'s hub, so a read there
	/// can succeed.
	pub(crate) fn reaches(&self, host: HostId) -> bool {
		self.client.reaches(host)
	}

	/// Whether host `host`'s hub is linked ([`link_hosts`](bind::link_hosts)):
	/// its blocks open their files.
	fn is_linked(&self, host: HostId) -> bool {
		self.linked.iter().any(|(h, _)| *h == host)
	}

	/// Files opened lately, newest first.
	pub fn recent(&self) -> &[FileRef] {
		&self.recent
	}

	/// Asks `file`'s hub what it is; the answer goes to
	/// [`super::termlinks::answer`] by the returned ticket.
	pub fn stat(&mut self, file: &FileRef) -> u64 {
		self.client.stat(file)
	}

	/// Notes `file` as just opened.
	pub fn note_recent(&mut self, file: &FileRef) {
		self.recent.retain(|f| f != file);
		self.recent.insert(0, file.clone());
		self.recent.truncate(RECENT);
	}

	/// Forgets one history entry without touching the file.
	pub(super) fn forget_recent(&mut self, file: &FileRef) {
		self.recent.retain(|f| f != file);
	}

	/// Forgets the history under `root` without touching other directories or
	/// hosts.
	pub(super) fn clear_recent(&mut self, root: &FileRef) {
		self
			.recent
			.retain(|f| f.host != root.host || crate::pathlink::below(&f.path, &root.path).is_none());
	}

	/// The document showing `file`.
	fn doc_of(&self, file: &FileRef) -> Option<&Doc> {
		self.docs.iter().find(|d| &d.file == file)
	}

	/// Document `id` in O(1).
	fn doc(&self, id: u64) -> Option<&Doc> {
		self.doc_index.get(&id).and_then(|&i| self.docs.get(i))
	}

	/// Document `id`, mutably, in O(1).
	fn doc_mut(&mut self, id: u64) -> Option<&mut Doc> {
		self
			.doc_index
			.get(&id)
			.copied()
			.and_then(|i| self.docs.get_mut(i))
	}

	/// Bound block `id` in O(1).
	fn block(&self, id: u64) -> Option<&DocumentBinding> {
		self.block_index.get(&id).and_then(|&i| self.blocks.get(i))
	}

	/// Bound block `id`, mutably, in O(1).
	fn block_mut(&mut self, id: u64) -> Option<&mut DocumentBinding> {
		self
			.block_index
			.get(&id)
			.copied()
			.and_then(|i| self.blocks.get_mut(i))
	}

	/// Handle `h`'s binding in O(1), closing handles included.
	fn handle(&self, h: DocHandle) -> Option<&Bound> {
		self
			.handle_index
			.get(&h.0)
			.and_then(|&i| self.handles.get(i))
	}

	/// Handle `h`'s binding, mutably, in O(1), closing handles included.
	fn handle_mut(&mut self, h: DocHandle) -> Option<&mut Bound> {
		self
			.handle_index
			.get(&h.0)
			.copied()
			.and_then(|i| self.handles.get_mut(i))
	}

	/// Appends `doc` and records its index in [`Self::doc_index`].
	fn push_doc(&mut self, doc: Doc) {
		let idx = self.docs.len();
		self.doc_index.insert(doc.id, idx);
		self.docs.push(doc);
	}

	/// Retains documents matching `f`, rebuilding [`Self::doc_index`] if any
	/// were dropped.
	fn retain_docs(&mut self, f: impl FnMut(&Doc) -> bool) {
		let before = self.docs.len();
		self.docs.retain(f);
		if self.docs.len() != before {
			self.rebuild_doc_index();
			self.drop_closed_reads();
		}
	}

	/// Rebuilds [`Self::doc_index`] from [`Self::docs`].
	fn rebuild_doc_index(&mut self) {
		self.doc_index.clear();
		for (i, d) in self.docs.iter().enumerate() {
			self.doc_index.insert(d.id, i);
		}
	}

	/// Inserts or replaces `shown` in [`Self::blocks`], keeping
	/// [`Self::block_index`] in sync.
	fn upsert_block(&mut self, shown: DocumentBinding) {
		if let Some(&idx) = self.block_index.get(&shown.id) {
			self.blocks[idx] = shown;
		} else {
			let idx = self.blocks.len();
			self.block_index.insert(shown.id, idx);
			self.blocks.push(shown);
		}
	}

	/// A provisional pane waiting for a route cannot bind a document.
	fn retain_blocks(&mut self, mut keep: impl FnMut(&DocumentBinding) -> bool) {
		let before = self.blocks.len();
		self
			.blocks
			.retain(|b| !self.routes.contains_key(&b.id) && keep(b));
		if self.blocks.len() != before {
			self.rebuild_block_index();
		}
	}

	/// Rebuilds [`Self::block_index`] from [`Self::blocks`].
	fn rebuild_block_index(&mut self) {
		self.block_index.clear();
		for (i, s) in self.blocks.iter().enumerate() {
			self.block_index.insert(s.id, i);
		}
	}

	/// Appends `bound` and records its index in [`Self::handle_index`].
	fn push_handle(&mut self, bound: Bound) {
		let idx = self.handles.len();
		self.handle_index.insert(bound.handle.0, idx);
		self.handles.push(bound);
	}

	/// Removes handle `h` from [`Self::handles`], preserving order and
	/// rebuilding [`Self::handle_index`].
	fn remove_handle(&mut self, h: DocHandle) {
		if let Some(&idx) = self.handle_index.get(&h.0) {
			self.handles.remove(idx);
			self.rebuild_handle_index();
		}
	}

	/// Retains handles matching `f`, rebuilding [`Self::handle_index`] if any
	/// were dropped.
	fn retain_handles(&mut self, f: impl FnMut(&Bound) -> bool) {
		let before = self.handles.len();
		self.handles.retain(f);
		if self.handles.len() != before {
			self.rebuild_handle_index();
		}
	}

	/// Rebuilds [`Self::handle_index`] from [`Self::handles`].
	fn rebuild_handle_index(&mut self) {
		self.handle_index.clear();
		for (i, b) in self.handles.iter().enumerate() {
			self.handle_index.insert(b.handle.0, i);
		}
	}

	/// Closes document `doc` and unbinds its blocks: the next sync opens
	/// their file afresh ([`bind_blocks`](bind::bind_blocks)).
	fn reopen(&mut self, doc: u64) {
		self.retain_docs(|d| d.id != doc);
		self.client.close(doc);
		self.lsp.forget_doc(doc);
		self.retain_blocks(|s| s.doc != doc);
		for b in &mut self.handles {
			if b.doc == Some(doc) {
				b.doc = None;
			}
		}
	}

	/// Binds every handle whose host's hub is linked to its file's document,
	/// opening it as needed.
	fn bind_handles(&mut self) {
		let Self { client, linked, docs, doc_index, handles, .. } = self;
		let waiting = handles
			.iter_mut()
			.filter(|b| b.doc.is_none() && linked.iter().any(|(h, _)| *h == b.file.host));
		for b in waiting {
			let doc = if let Some(d) = docs.iter().find(|d| d.file == b.file) {
				d.id
			} else {
				let doc = client.open(&b.file, b.create);
				let idx = docs.len();
				doc_index.insert(doc, idx);
				docs.push(Doc::new(doc, b.file.clone(), Kind::guess(&b.file.path)));
				doc
			};
			b.doc = Some(doc);
		}
	}

	/// Whether document `d` holds text its file on disk does not.
	fn unsaved(&self, d: &Doc) -> bool {
		d.edited || d.restored || (d.answered() && self.client.dirty(d.id))
	}

	/// Closes the documents no block shows, no handle binds and no route to a
	/// page waits for.
	fn close_unused(&mut self) {
		let Self {
			client,
			lsp,
			routes,
			blocks,
			handles,
			docs,
			doc_index,
			peeked,
			blame,
			editorconfigs,
			..
		} = self;
		let before = docs.len();
		docs.retain(|d| {
			let used = blocks.iter().any(|s| s.doc == d.id)
				|| handles.iter().any(|b| b.doc == Some(d.id))
				|| *peeked == Some(d.id)
				|| routes.values().any(|r| r.doc == Some(d.id));
			if !used {
				client.close(d.id);
				lsp.forget_doc(d.id);
			}
			used
		});
		if docs.len() != before {
			doc_index.clear();
			for (i, d) in docs.iter().enumerate() {
				doc_index.insert(d.id, i);
			}
			blame.retain(docs);
			editorconfigs.retain(|id, _| doc_index.contains_key(id));
			self.drop_closed_reads();
		}
	}

	/// Stop pulling or writing a file when its last block or handle closed.
	fn drop_closed_reads(&mut self) {
		let docs = &self.doc_index;
		let live =
			|owner: ReadOwner| !matches!(owner, ReadOwner::Document(id) if !docs.contains_key(&id));
		for fetch in self
			.fetches
			.extract_if(.., |f| matches!(f.what, Fetching::Read(owner, _) if !live(owner)))
		{
			self.client.cancel_bytes(fetch.ticket);
		}
		self.io.retain(|(owner, _)| owner.is_none_or(live));
	}

	/// Handle `h`'s binding, unless it was closed.
	fn bound(&self, h: DocHandle) -> Option<&Bound> {
		self.handle(h).filter(|b| !b.closing)
	}

	/// Handle `h`'s binding, mutably, unless it was closed.
	fn bound_mut(&mut self, h: DocHandle) -> Option<&mut Bound> {
		self.handle_mut(h).filter(|b| !b.closing)
	}

	/// The document handle `h` binds.
	fn doc_of_handle(&self, h: DocHandle) -> Option<&Doc> {
		self.doc(self.bound(h)?.doc?)
	}

	/// The document block `id` shows.
	fn doc_of_block(&self, id: u64) -> Option<&Doc> {
		self.doc(self.block(id)?.doc)
	}

	/// Gives the service the window's waker (and the documents' highlighters
	/// theirs).
	pub fn set_wake(&mut self, wake: stencil_thread::Wake) {
		self.waker = wake.clone();
		self.client.set_wake(wake);
	}

	/// Whether any block shows unsaved text (the quit hot-exits it).
	pub fn any_dirty(&self) -> bool {
		self.docs.iter().any(|d| self.client.dirty(d.id))
	}
}

/// Document symbols of file block `id`, when it holds a loaded text document.
pub(super) fn document_symbols(app: &Tern, id: u64) -> Vec<outline::DocumentSymbol> {
	let Some(d) = app.files.doc_of_block(id) else {
		return Vec::new();
	};
	let Some(text) = &d.text else {
		return Vec::new();
	};
	outline::document_symbols(&d.file.path, &text.borrow().text)
}

#[cfg(all(test, unix))]
mod tests;
