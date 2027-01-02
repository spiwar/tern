//! Files (Explorer/Finder) block view (`Body::Explorer`):
//! combines macOS Finder and Windows Explorer workflows (Grid with
//! GPU-decoded thumbnails, List/Details, Miller Columns, Gallery with a
//! resizable strip, Home to the pane's working directory, interactive
//! breadcrumbs + editable path bar, live Preview & Inspector,
//! Space full-pane Quick Look, multi-select, batch file ops & undo, recursive
//! search, git status badges, drag and drop) with Tern's full
//! `stencil-editor` preview stack.

mod backend;
mod drag;
mod input;
mod items;
mod menu;
mod model;
mod ops;
mod preview;
mod thumbs;
mod views;

pub(super) use model::entry_icon;
#[cfg(native)]
pub mod world;

use std::path::PathBuf;

use stencil_code::Mode;
use stencil_editor::{FileHandle, FileView};
use stencil_files::model::Load;
use stencil_hash::HashSet;
use stencil_ui::{Document, EventKind, NodeId};
use tern_icons::Icon;

#[cfg(desktop)]
pub(super) use self::thumbs::local_thumbnail;
use self::{
	backend::ExplorerBackend, model::EntryItem, preview::EmbeddedPreview, thumbs::ThumbCache,
};
use crate::{
	session::{
		explorer::ViewMode,
		hosts::{self, HostId},
	},
	view::{Tern, services::Capability},
};

/// Shared clipboard for Copy / Cut / Paste across Files blocks in this window.
#[derive(Clone, Debug)]
pub struct ExplorerClipboard {
	pub(crate) host:  HostId,
	pub(crate) paths: Vec<PathBuf>,
	pub(crate) cut:   bool,
}

/// Window-wide manager for Explorer blocks (shared thumbnail cache +
/// clipboard).
#[derive(Default)]
pub struct ExplorerManager {
	pub(crate) thumbs:    ThumbCache,
	pub(crate) clipboard: Option<ExplorerClipboard>,
}

/// A divider drag in progress, from where the pointer went down.
#[derive(Clone, Copy, Debug)]
pub(super) enum GripDrag {
	/// The inspector's edge, from `x` with the inspector `width` px wide.
	Inspector { x: f32, width: u16 },
	/// The Gallery strip's edge, from `y` with the strip `rows` tall.
	Strip { y: f32, rows: u8 },
}

/// Mounted Files (Explorer) block view inside a stage pane.
pub struct ExplorerView {
	/// The retained component owner and keyboard navigation surface.
	root: NodeId,
	/// Filesystem worker & tree cache.
	pub(crate) backend: ExplorerBackend,
	/// Embedded live `FileView` preview host.
	pub(crate) preview: EmbeddedPreview,
	/// Sorted/filtered visible entries for the active directory (or search).
	pub(crate) visible: Vec<EntryItem>,
	/// Selected absolute paths.
	pub(crate) selected: HashSet<PathBuf>,
	/// Focused cursor index into `visible`.
	pub(crate) cursor: Option<usize>,
	/// Shift-select anchor index into `visible`.
	pub(crate) anchor: Option<usize>,
	/// Inline filter / recursive search query.
	pub(crate) filter: String,
	/// Whether filter searches subfolders recursively via `stencil-files`.
	pub(crate) recursive_search: bool,
	/// Whether the breadcrumb bar is currently in editable path-input mode.
	pub(crate) editing_path: bool,
	/// Whether the Space full-pane Quick Look overlay is showing.
	pub(crate) quicklook_open: bool,
	/// Active inline rename target path.
	pub(crate) renaming: Option<PathBuf>,
	/// Focus inline rename input on the next render.
	pub(crate) rename_needs_focus: bool,
	/// Path to select once the directory listing arrives.
	pub(crate) pending_select: Option<PathBuf>,
	/// Path to enter inline rename on once the newly created item appears.
	pub(crate) pending_rename: Option<PathBuf>,
	/// Scroll cursor item into view on next render.
	pub(crate) scroll_cursor_into_view: bool,
	/// Type-ahead buffer.
	pub(crate) type_ahead: String,
	/// Timestamp of the last type-ahead character.
	pub(crate) type_ahead_at: f64,
	/// Active resize grip drag.
	dragging_grip: Option<GripDrag>,
	/// A drag of files over the block.
	drop: drag::DropState,
	/// Load state and error of the listing `visible` came from.
	pub(super) load: Load,
	pub(super) error: Option<String>,
	/// Stage layout bookkeeping for Grid stepping and width checks.
	stage: items::Stage,
}

impl ExplorerView {
	/// Whether keyboard focus is currently anywhere inside this Files block.
	pub fn holds_focus(&self, ui: &Document) -> bool {
		ui.focused()
			.is_some_and(|f| f == self.root || ui.ancestors(f).any(|a| a == self.root))
	}

	/// Whether an editable text input inside this block currently owns focus.
	pub fn input_has_focus(&self, ui: &Document) -> bool {
		let Some(f) = ui.focused() else {
			return false;
		};
		views::is_input(ui, f) && ui.ancestors(f).any(|a| a == self.root)
	}

	/// Focuses the block's main keyboard navigation surface.
	pub fn focus(&self, ui: &mut Document) {
		ui.focus(self.root);
	}

	/// Returns the primary (cursor) selected entry, or the first selected entry.
	pub fn primary_selected(&self) -> Option<&EntryItem> {
		if let Some(cur) = self.cursor
			&& let Some(e) = self.visible.get(cur)
			&& (self.selected.is_empty() || self.selected.contains(&e.path))
		{
			return Some(e);
		}
		self
			.visible
			.iter()
			.find(|e| self.selected.contains(&e.path))
	}

	/// Returns all selected paths in display order.
	pub fn selected_paths(&self) -> Vec<PathBuf> {
		self
			.visible
			.iter()
			.filter(|e| self.selected.contains(&e.path))
			.map(|e| e.path.clone())
			.collect()
	}

	/// Clears transient selection, rename, and path edit state on navigation.
	pub fn clear_selection_and_transient(&mut self) {
		self.selected.clear();
		self.cursor = None;
		self.anchor = None;
		self.renaming = None;
		self.rename_needs_focus = false;
		self.editing_path = false;
		self.quicklook_open = false;
	}
}

/// Mounts a new Files (Explorer) block view inside `body`.
fn mount(
	ui: &mut Document,
	body: NodeId,
	id: u64,
	dir: PathBuf,
	waker: stencil_thread::Wake,
) -> ExplorerView {
	let host = hosts::host_of(id);
	let root = ui.mount_component::<views::ExplorerPane>(body, views::ExplorerProps::default());
	ui.on(root, EventKind::KeyDown, move |doc, ev| input::on_key_doc(doc, root, id, ev));
	drag::attach(ui, root, id);
	views::mount_actions(ui, root, id);
	let insp_slot = ui.component_slot::<views::ExplorerPane>(root);
	let preview = EmbeddedPreview::mount(ui, insp_slot, id, waker);

	ExplorerView {
		root,
		backend: ExplorerBackend::new(host, dir),
		preview,
		visible: Vec::new(),
		selected: HashSet::default(),
		cursor: None,
		anchor: None,
		filter: String::new(),
		recursive_search: false,
		editing_path: false,
		quicklook_open: false,
		renaming: None,
		rename_needs_focus: false,
		pending_select: None,
		pending_rename: None,
		scroll_cursor_into_view: false,
		type_ahead: String::new(),
		type_ahead_at: 0.0,
		dragging_grip: None,
		drop: drag::DropState::default(),
		load: Load::Unloaded,
		error: None,
		stage: items::Stage::default(),
	}
}

/// Local listings and decoded thumbnails, remote file sessions, and preview
/// or thumbnail reads from the file hub all feed the same window cache.
pub(in crate::view) fn install(app: &mut Tern) {
	app.subscribe_tracked(
		app.stage.root(),
		&[Capability::Explorer, Capability::FileTree, Capability::Files],
		poll_producer,
	);
}

/// The Files block's stage registration.
pub(in crate::view) static FACTORY: super::block::Factory = super::block::Factory {
	accepts: |_, pane| pane.explorer().is_some(),
	prepare: Some(|app, _| Box::new(app.service_wake(Capability::Files)) as Box<dyn std::any::Any>),
	mount:   |mut cx| {
		cx.chrome(Icon::Folder, "explorer");
		let waker: stencil_thread::Wake = cx.prepared();
		let dir = cx
			.pane
			.explorer()
			.map_or(&cx.pane.dir.path, |b| &b.dir)
			.clone();
		Box::new(mount(cx.ui, cx.slots.body, cx.pane.id, dir, waker))
	},
	sync:    Some(sync),
	detach:  None,
	focus:   Some(|app, id| {
		super::block::take_keys(app, id, ExplorerView::holds_focus, ExplorerView::focus);
	}),
	fit:     Some(fit),
	head:    None,
	phone:   None,
};

/// Synchronizes one Explorer block `pane_id`.
pub fn sync(app: &mut Tern, pane_id: u64) {
	let Some(block) = app
		.session
		.pane(pane_id)
		.and_then(|p| p.explorer())
		.cloned()
	else {
		return;
	};
	let host = hosts::host_of(pane_id);
	let wake = app.service_wake(Capability::Explorer);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		if let Some(handle) = view.preview.view {
			let doc = view.preview.doc.borrow();
			if let Some(doc) = doc.as_ref() {
				handle.with_view(&mut app.ui, |ui, fv| {
					super::file::sync_preview(ui, fv, doc, &app.session.settings.files);
				});
			}
		}
		view.backend.sync_target(
			&app.session,
			wake,
			host,
			&block.dir,
			block.mode,
			block.show_hidden,
			block.show_ignored,
		);
	}
	views::sync_pane(app, pane_id, &block);
}

/// Polls all Explorer blocks' filesystem workers, remote thumbnail fetches,
/// thumbnail decoder, and embedded `FileView` previews.
pub fn poll(app: &mut Tern) -> bool {
	let ids: Vec<u64> = app
		.session
		.panes
		.iter()
		.filter(|p| p.is_explorer())
		.map(|p| p.id)
		.collect();
	ThumbCache::poll(app);
	let mut changed = false;

	for id in ids {
		let (ev_changed, ops_done) = app
			.stage
			.registered_mut::<crate::view::explorer::ExplorerView>(id)
			.map_or((false, Vec::new()), |v| v.backend.poll());
		if ev_changed {
			changed = true;
		}
		for done in ops_done {
			changed = true;
			ops::handle_op_done(app, id, done);
		}
		if preview::tick(app, id, true) {
			changed = true;
		}
	}

	if changed {
		app.render();
	}
	changed
}

/// Fits the breadcrumbs and embedded preview `FileView` after layout.
fn fit(app: &mut Tern, id: u64) {
	views::fit_crumbs(app, id);
	let Tern { ui, stage, .. } = app;
	if let Some(view) = stage.registered_mut::<ExplorerView>(id) {
		view.preview.fit(ui);
	}
}

/// Advances animations / highlighting inside every Explorer block's preview.
pub fn tick_all(app: &mut Tern, window: bool) -> bool {
	let ids: Vec<u64> = app
		.session
		.panes
		.iter()
		.filter(|p| p.is_explorer())
		.map(|p| p.id)
		.collect();
	let mut need = false;
	for id in ids {
		if preview::tick(app, id, window) {
			need = true;
		}
	}
	need
}

/// Whether `pane_id` is an Explorer block hosting an embedded preview
/// `FileView`.
pub fn hosts_preview(app: &Tern, pane_id: u64) -> bool {
	app.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.is_some_and(|v| v.preview.view.is_some())
}

/// Returns the embedded preview's `FileHandle` for Explorer block `pane_id`.
pub fn preview_handle(app: &Tern, pane_id: u64) -> Option<FileHandle> {
	app.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)?
		.preview
		.view
}

/// Returns the embedded preview `FileView` for Explorer block `pane_id`.
pub fn editor(app: &Tern, pane_id: u64) -> Option<&FileView> {
	preview_handle(app, pane_id)?.view(&app.ui)
}

/// Switches the preview mode (e.g. Rendered ↔ Source ↔ Hex) for Explorer block
/// `pane_id`.
pub fn set_preview_mode(app: &mut Tern, pane_id: u64, mode: Mode) {
	preview::set_mode(app, pane_id, mode);
	app.render();
}

/// Opens a new Files (Explorer) block beside the focused pane (or as chosen
/// by the current landing) in the focused pane's directory.
pub fn open(app: &mut Tern) {
	let id = app
		.session
		.open_explorer(None, crate::session::file::Where::Beside);
	app.render();
	focus_content(app, id);
}

fn poll_producer(app: &mut Tern) {
	let _ = poll(app);
}

/// Returns a structured JSON snapshot of Explorer block `id` for `view::read`.
pub fn read(app: &Tern, id: u64) -> serde_json::Value {
	let Some(block) = app.session.pane(id).and_then(|p| p.explorer()) else {
		return serde_json::json!({});
	};
	let (items, selected) = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(id)
		.map(|v| {
			let items: Vec<&str> = v.visible.iter().take(64).map(|e| e.name.as_str()).collect();
			let sel: Vec<String> = v
				.selected_paths()
				.into_iter()
				.map(|p| p.display().to_string())
				.collect();
			(items, sel)
		})
		.unwrap_or_default();
	serde_json::json!({
		"dir": block.dir.display().to_string(),
		"mode": block.mode.code(),
		"items": items,
		"selected": selected,
	})
}

/// Focuses the block's root for keyboard navigation.
pub fn focus_content(app: &mut Tern, pane_id: u64) {
	if let Some(root) = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.map(|v| v.root)
	{
		app.ui.focus(root);
	}
}

/// Toggles the Space full-pane Quick Look overlay for the selected file.
pub fn toggle_quicklook(app: &mut Tern, pane_id: u64) {
	let toggled = if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		if view.quicklook_open {
			view.quicklook_open = false;
			true
		} else if view.primary_selected().is_some_and(|e| !e.is_dir()) {
			view.quicklook_open = true;
			true
		} else {
			false
		}
	} else {
		false
	};
	if toggled {
		app.render();
	}
}

/// Enters inline editable path-bar mode (`⌘L` or clicking the breadcrumb bar)
/// with the current folder's path selected.
pub fn start_path_edit(app: &mut Tern, pane_id: u64) {
	let dir = app
		.session
		.pane(pane_id)
		.and_then(|p| p.explorer())
		.map(|b| b.dir.display().to_string());
	let Some((view, dir)) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
		.zip(dir)
	else {
		return;
	};
	view.editing_path = true;
	let Some(node) = views::part(&app.ui, view.root, &["ex-bar", "ex-addr", "ex-path-in"]) else {
		return;
	};
	app.ui.set_input_value(node, &dir);
	app.render();
	app.ui.focus(node);
	app.ui.select_input(node);
}

pub(super) fn commit_path_edit(app: &mut Tern, pane_id: u64, raw: &str) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		view.editing_path = false;
	}
	let trimmed = raw.trim();
	if !trimmed.is_empty() {
		let host = hosts::host_of(pane_id);
		let expanded = if trimmed == "~" && hosts::on_this_machine(host) {
			crate::session::home_dir()
		} else if let Some(rest) = trimmed.strip_prefix("~/")
			&& hosts::on_this_machine(host)
		{
			crate::session::home_dir().join(rest)
		} else {
			PathBuf::from(trimmed)
		};
		ops::navigate(app, pane_id, expanded);
	} else {
		app.render();
	}
	focus_content(app, pane_id);
}

/// Focuses the inline filter/search input (`⌘F` / `/`).
pub fn focus_filter(app: &mut Tern, pane_id: u64) {
	if let Some(node) = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.and_then(|v| views::filter_input(&app.ui, v.root))
	{
		app.ui.focus(node);
	}
}

/// Clears the filter/search box.
pub fn clear_filter(app: &mut Tern, pane_id: u64) {
	let node = if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		view.filter.clear();
		view.backend.set_search(String::new());
		views::filter_input(&app.ui, view.root)
	} else {
		None
	};
	if let Some(n) = node {
		app.ui.set_input_value(n, "");
	}
	app.render();
}

pub(super) fn set_filter(app: &mut Tern, pane_id: u64, query: String) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		if let Some(node) = views::filter_input(&app.ui, view.root)
			&& app.ui.input_value(node) != query
		{
			app.ui.set_input_value(node, &query);
		}
		if view.recursive_search {
			view.backend.set_search(query.clone());
		}
		view.filter = query;
	}
	app.render();
}

pub(super) fn toggle_recursive(app: &mut Tern, pane_id: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		view.recursive_search = !view.recursive_search;
		let q = if view.recursive_search {
			view.filter.clone()
		} else {
			String::new()
		};
		view.backend.set_search(q);
	}
	app.render();
}

pub(super) fn set_mode(app: &mut Tern, pane_id: u64, mode: ViewMode) {
	app.session.update_explorer(pane_id, |b| b.mode = mode);
	app.render();
}
