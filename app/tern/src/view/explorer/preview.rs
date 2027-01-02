//! Embedded live `FileView` preview & Inspector panel for the Files block.
//!
//! Uses Tern's full `stencil_editor::FileView` so selecting *any* file in the
//! Files block shows a rich, live preview immediately: syntax-highlighted code,
//! rendered Markdown, images, interactive 3D models, PDFs, audio, video, Word
//! DOCX / ODT / RTF / EPUB / Slides, archives, fonts, diagrams, structured
//! data (JSON/YAML/TOML/CSV/Parquet), binary facts (ELF/Mach-O/PE, certs, ML
//! models, torrents, MIDI), and hex dumps.
//!
//! One mounted `FileView` per Explorer block is reparented seamlessly between:
//! - The right-hand Inspector preview slot (List & Grid modes)
//! - The rightmost Miller Column preview slot (Columns mode)
//! - The main Gallery preview stage (Gallery mode)
//! - The full-pane Quick Look overlay (Space key)

use std::{cell::RefCell, rc::Rc, sync::Arc};

use stencil_code::{CodeAction, Document, FileMeta, Kind, Mode, work};
use stencil_editor::{
	EditorAction, EditorPolicy, EditorSource, Failure, FileHandle, Load, Status, human_size,
	markdown::Parsed,
};
use stencil_i18n::tr;
use stencil_textbuf::Rope;
use stencil_ui::{Document as UiDocument, NodeId, RetainedComponent, ui};

use crate::{
	session::{file::FileRef, hosts},
	view::{Tern, file},
};

/// Decoded result ready for the preview `FileView`.
enum Ready {
	Text { text: Rope, meta: FileMeta, size: u64, cut: bool },
	Bytes { bytes: Arc<[u8]>, size: u64 },
}

/// Off-thread text decoding / binary wrapping.
struct Prepare {
	bytes: Vec<u8>,
	path:  String,
	kind:  Kind,
	size:  u64,
}

impl work::Task for Prepare {
	type Out = Ready;

	fn run(&mut self, _budget: &work::Budget, out: &mut Vec<Ready>) -> bool {
		let bytes = std::mem::take(&mut self.bytes);
		let path = std::mem::take(&mut self.path);
		out.push(prepare_bytes(bytes, path, self.kind, self.size));
		true
	}
}

/// Off-thread Markdown pre-parsing.
struct Preparse {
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

struct Reading {
	handle: work::Handle<Parsed>,
	text:   Rope,
	meta:   FileMeta,
	size:   u64,
	cut:    bool,
}

/// The editor owns the contents of the body slot. The status strip patches
/// independently, without rebuilding that body when the preview moves.
struct PreviewShell;

impl RetainedComponent for PreviewShell {
	type Action = std::convert::Infallible;
	type Props<'a> = Option<String>;
	type State = Option<String>;

	fn mount(doc: &mut UiDocument, parent: NodeId, note: Self::State) -> (NodeId, Self::State) {
		let root = ui!(retain doc, parent => <div class="ex-pv-host"/>);
		(root, note)
	}

	fn patch(_: &mut UiDocument, _: NodeId, state: &mut Self::State, note: Self::State) {
		*state = note;
	}

	fn slot(doc: &UiDocument, root: NodeId, _: &Self::State) -> NodeId {
		super::views::part(doc, root, &["ex-pv-body"]).unwrap_or(root)
	}

	fn render(doc: &mut UiDocument, root: NodeId, note: &mut Self::State) {
		let note = note.as_deref().unwrap_or_default();
		ui!(patch doc, root =>
			<div class="ex-pv-host">
				<div class="ex-pv-body"/>
				<div class="ex-pv-note" class:on={!note.is_empty()}>{note}</div>
			</div>
		);
	}
}

/// One Explorer block's live `FileView` preview host.
pub struct EmbeddedPreview {
	/// Container `.ex-pv-host` reparented into whichever slot currently hosts
	/// the live preview.
	pub host:   NodeId,
	/// The mounted `FileHandle` (created lazily on first file preview).
	pub view:   Option<FileHandle>,
	/// Read-only document for text-based previews, shared with [`FileHandle`].
	pub doc:    Rc<RefCell<Option<Document>>>,
	/// Window waker handed to background decode/parse workers.
	waker:      stencil_thread::Wake,
	/// The file currently shown (`None` when showing a folder or empty state).
	pub target: Option<FileRef>,
	/// A streamed remote audio/video file for the native player.
	copy:       Option<file::LocalCopy>,
	/// An explicit choice takes precedence over a newly detected default.
	mode:       Option<Mode>,
	/// Detected `stencil_code::Kind`.
	pub kind:   Kind,
	/// The file's size in bytes, once read (its card's).
	size:       Option<u64>,
	/// When it last changed, for a kind shown as its card.
	changed:    Option<String>,
	/// Sequence number guarding async fetches.
	seq:        u64,
	/// Whether loading has finished.
	pub loaded: bool,
	/// Off-thread decode job.
	ready:      Option<work::Handle<Ready>>,
	/// Off-thread Markdown parse job.
	reading:    Option<Reading>,
}

impl EmbeddedPreview {
	/// Mounts the preview shell under `parent`.
	pub fn mount(
		ui: &mut UiDocument,
		parent: NodeId,
		pane_id: u64,
		waker: stencil_thread::Wake,
	) -> Self {
		let host = ui.mount_component::<PreviewShell>(parent, None);
		let policy_waker = waker.clone();
		ui.provide(host, EditorPolicy {
			waker: Some(Rc::new(move |_, _| policy_waker.clone())),
			mode_keys: file::editor_host::mode_keys(),
			views_diagrams: true,
			..EditorPolicy::default()
		});
		ui.on_action::<EditorAction>(host, move |doc, action| {
			let action = action.clone();
			crate::view::defer(doc, move |app| {
				if !app.ui.contains(host) {
					return;
				}
				match action {
					EditorAction::Mode(mode) => set_mode(app, pane_id, mode),
					other => file::editor_host::dispatch(app, pane_id, other),
				}
			});
			true
		});
		ui.on_action::<CodeAction>(host, move |doc, action| {
			let action = action.clone();
			crate::view::defer(doc, move |app| {
				if app.ui.contains(host) {
					file::code_host::dispatch(app, pane_id, 0, action);
				}
			});
			true
		});
		Self {
			host,
			view: None,
			doc: Rc::new(RefCell::new(None)),
			waker,
			target: None,
			copy: None,
			mode: None,
			kind: Kind::Code,
			size: None,
			changed: None,
			seq: 0,
			loaded: true,
			ready: None,
			reading: None,
		}
	}

	/// Moves the preview host into `slot` if it isn't already there.
	pub fn attach_to(&self, ui: &mut UiDocument, slot: NodeId) {
		if ui.parent(self.host) != Some(slot) {
			ui.append(slot, self.host);
		}
	}

	/// Clears the current file target (e.g. when a folder or nothing is
	/// selected).
	pub fn clear(&mut self, ui: &mut UiDocument) {
		self.seq += 1;
		self.target = None;
		self.copy = None;
		self.ready = None;
		self.reading = None;
		*self.doc.borrow_mut() = None;
		self.loaded = true;
		if let Some(handle) = self.view {
			handle.with_view(ui, |ui, fv| fv.reset(ui));
		}
		ui.patch_component::<PreviewShell>(self.host, None);
	}

	/// Fits the mounted `FileView` to its laid-out box.
	pub fn fit(&mut self, ui: &mut UiDocument) {
		if let Some(handle) = self.view {
			let doc = self.doc.borrow();
			handle.with_view(ui, |ui, fv| fv.fit(ui, doc.as_ref()));
		}
	}
}

/// Starts previewing `file` inside Explorer block `pane_id`.
pub fn show_file(app: &mut Tern, pane_id: u64, target: &FileRef) {
	let same = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.and_then(|v| v.preview.target.as_ref())
		== Some(target);
	if same {
		return;
	}

	let kind = file::shown_kind(&app.session.settings, Kind::guess(&target.path));
	let rendered = app.session.settings.files.markdown_rendered;
	let mode = kind.default_mode(rendered);
	let headless = app.session.ephemeral();

	let seq = {
		let Tern { ui, stage, .. } = app;
		let Some(view) = stage.registered_mut::<crate::view::explorer::ExplorerView>(pane_id) else {
			return;
		};
		let pv = &mut view.preview;
		pv.seq += 1;
		pv.target = Some(target.clone());
		pv.copy = None;
		pv.mode = None;
		pv.kind = kind;
		pv.size = None;
		pv.changed = None;
		*pv.doc.borrow_mut() = None;
		pv.ready = None;
		pv.reading = None;
		pv.loaded = false;
		if let Some(handle) = pv.view {
			handle.with_view(ui, |ui, fv| {
				fv.restart(ui, kind, mode, rendered);
				fv.set_headless(ui, headless);
			});
		} else {
			let body = ui.component_slot::<PreviewShell>(pv.host);
			let handle =
				FileHandle::mount(ui, body, kind, mode, rendered, Rc::clone(&pv.doc) as EditorSource);
			handle.with_view(ui, |ui, fv| fv.set_headless(ui, headless));
			pv.view = Some(handle);
		}
		pv.seq
	};

	set_status(app, pane_id, Load::Opening, None);

	// Reuse the open buffer, including unsaved edits.
	if let Some((text, meta)) = file::open_text(app, target) {
		file::cancel_fetches(app, pane_id);
		let size = meta.size;
		show_text(app, pane_id, text, meta, size, false);
		return;
	}

	file::preview_file(
		app,
		pane_id,
		target,
		move |app, kind, _| {
			if !app
				.stage
				.registered::<crate::view::explorer::ExplorerView>(pane_id)
				.is_some_and(|v| v.preview.seq == seq)
			{
				return false;
			}
			set_kind(app, pane_id, kind);
			true
		},
		move |app, result| {
			if let Some(target) = app
				.stage
				.registered::<crate::view::explorer::ExplorerView>(pane_id)
				.filter(|v| v.preview.seq == seq)
				.and_then(|v| v.preview.target.clone())
			{
				on_fetched(app, pane_id, &target, result);
			}
		},
	);
}

/// Switches preview mode (e.g. Rendered ↔ Source ↔ Hex) for Explorer block
/// `pane_id`.
pub fn set_mode(app: &mut Tern, pane_id: u64, mode: Mode) {
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::explorer::ExplorerView>(pane_id) else {
		return;
	};
	let pv = &mut view.preview;
	if pv.kind.modes(true).contains(&mode)
		&& let Some(handle) = pv.view
	{
		pv.mode = Some(mode);
		let doc = pv.doc.borrow();
		handle.with_view(ui, |ui, fv| fv.set_mode(ui, doc.as_ref(), mode));
	}
}

/// Polls completed byte fetches, off-thread decode jobs, and `FileView::tick`
/// for Explorer block `pane_id`. Returns whether more frames are needed.
pub fn tick(app: &mut Tern, pane_id: u64, window: bool) -> bool {
	// Drain off-thread `Prepare` decode job.
	let ready = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
		.and_then(|v| {
			let handle = v.preview.ready.as_ref()?;
			let mut got = None;
			if handle.drain(|r| got = Some(r)) {
				v.preview.ready = None;
			}
			got
		});
	match ready {
		Some(Ready::Text { text, meta, size, cut }) => {
			show_text(app, pane_id, text, meta, size, cut);
		},
		Some(Ready::Bytes { bytes, size }) => {
			let note = ((bytes.len() as u64) < size).then(|| {
				tr!(
					"files_carly.explorer.showing_first",
					amount = human_size(bytes.len() as u64).as_str(),
					size = human_size(size).as_str()
				)
			});
			set_status(app, pane_id, Load::Ready, note);
			let Tern { ui, stage, .. } = app;
			if let Some(handle) = stage
				.registered::<crate::view::explorer::ExplorerView>(pane_id)
				.and_then(|v| v.preview.view)
			{
				handle.with_view(ui, |ui, fv| fv.show_bytes(ui, &bytes));
			}
		},
		None => {},
	}

	// 3. Drain off-thread Markdown `Preparse` job.
	let parsed_reading = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
		.and_then(|v| {
			let reading = v.preview.reading.as_ref()?;
			let mut parsed = None;
			let done = reading.handle.drain(|tree| parsed = Some(tree));
			if parsed.is_none() && !done {
				return None;
			}
			v.preview.reading.take().map(|r| (r, parsed))
		});
	if let Some((Reading { text, meta, size, cut, .. }, parsed)) = parsed_reading {
		present_text(app, pane_id, text, meta, size, cut, parsed);
	}

	// 4. Advance `FileView::tick` (syntax highlighting, animations, decoded
	//    frames).
	let now = app.ui.now;
	let handle = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.and_then(|v| v.preview.view);
	let ticked = handle.is_some_and(|h| h.tick(&mut app.ui, now, window));
	work::drive(&mut app.ui);
	ticked
}

fn on_fetched(
	app: &mut Tern,
	pane_id: u64,
	target: &FileRef,
	result: Result<file::Previewed, Failure>,
) {
	let file::Previewed { kind, size, modified, data } = match result {
		Ok(found) => found,
		Err(err) => return set_status(app, pane_id, Load::Failed(err), None),
	};
	if let Some(v) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		v.preview.size = Some(size);
		v.preview.changed = modified;
	}
	let bytes = match data {
		file::PreviewData::Bytes(bytes) => bytes,
		file::PreviewData::Player(copy) => {
			if let Some(v) = app
				.stage
				.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
			{
				v.preview.copy = copy;
				let path = v
					.preview
					.copy
					.as_ref()
					.map_or(target.path.as_path(), file::LocalCopy::path)
					.to_path_buf();
				if let Some(handle) = v.preview.view {
					handle.with_view(&mut app.ui, |ui, fv| fv.show_media_path(ui, &path));
				}
			}
			return set_status(app, pane_id, Load::Ready, None);
		},
		file::PreviewData::External => {
			let path = hosts::on_this_machine(target.host).then_some(target.path.as_path());
			if let Some(handle) = app
				.stage
				.registered::<crate::view::explorer::ExplorerView>(pane_id)
				.and_then(|v| v.preview.view)
			{
				handle.with_view(&mut app.ui, |ui, fv| {
					fv.show_external(
						ui,
						path,
						&tr!("files_carly.explorer.remote_media_can_be_opened_in_a_file_block"),
					);
				});
			}
			return set_status(app, pane_id, Load::Ready, None);
		},
		file::PreviewData::Pages(pages) => {
			set_status(app, pane_id, Load::Ready, None);
			if let Some(handle) = app
				.stage
				.registered::<crate::view::explorer::ExplorerView>(pane_id)
				.and_then(|v| v.preview.view)
			{
				handle.with_view(&mut app.ui, |ui, fv| fv.show_pages(ui, &pages));
			}
			return;
		},
		file::PreviewData::TooLarge => {
			return set_status(
				app,
				pane_id,
				Load::Ready,
				Some(tr!("files_carly.explorer.too_large", size = human_size(size).as_str())),
			);
		},
	};
	let Some(waker) = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.map(|v| v.preview.waker.clone())
	else {
		return;
	};
	let task = Prepare { bytes, path: target.path.to_string_lossy().into_owned(), kind, size };
	let handle = work::spawn(task, waker);
	work::drive(&mut app.ui);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		view.preview.ready = Some(handle);
	}
}

fn set_kind(app: &mut Tern, pane_id: u64, kind: Kind) {
	let kind = file::shown_kind(&app.session.settings, kind);
	let rendered = app.session.settings.files.markdown_rendered;
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::explorer::ExplorerView>(pane_id) else {
		return;
	};
	let pv = &mut view.preview;
	if pv.kind != kind {
		pv.kind = kind;
		if let Some(handle) = pv.view {
			let mode = pv
				.mode
				.filter(|m| kind.modes(rendered).contains(m))
				.unwrap_or_else(|| kind.default_mode(rendered));
			handle.with_view(ui, |ui, fv| fv.set_kind(ui, kind, mode));
		}
	}
}

fn show_text(app: &mut Tern, pane_id: u64, text: Rope, meta: FileMeta, size: u64, cut: bool) {
	let kind = meta.kind;
	set_kind(app, pane_id, kind);
	let rendered = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.is_some_and(|v| {
			kind == Kind::Markdown
				&& v
					.preview
					.view
					.and_then(|h| h.view(&app.ui))
					.is_some_and(|fv| fv.mode() == Mode::Rendered)
		});
	if !rendered {
		present_text(app, pane_id, text, meta, size, cut, None);
		return;
	}
	let Some(waker) = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(pane_id)
		.map(|v| v.preview.waker.clone())
	else {
		return;
	};
	let handle = work::spawn(Preparse { text: text.clone() }, waker);
	work::drive(&mut app.ui);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::explorer::ExplorerView>(pane_id)
	{
		view.preview.reading = Some(Reading { handle, text, meta, size, cut });
	}
}

fn present_text(
	app: &mut Tern,
	pane_id: u64,
	text: Rope,
	mut meta: FileMeta,
	size: u64,
	cut: bool,
	parsed: Option<Parsed>,
) {
	meta.read_only = Some(tr!(
		"files_carly.explorer.preview_double_click_or_press_to_open",
		shortcut = stencil_kit::named_chord(&["enter"]),
	));
	// Data views skip a document that still reports itself as opening.
	let note = cut.then(|| {
		tr!(
			"files_carly.explorer.showing_first_open",
			amount = human_size(file::TEXT_BYTES).as_str(),
			size = human_size(size).as_str()
		)
	});
	set_status(app, pane_id, Load::Ready, note);
	let files_settings = app.session.settings.files.clone();
	{
		let Tern { ui, stage, .. } = app;
		let Some(view) = stage.registered_mut::<crate::view::explorer::ExplorerView>(pane_id) else {
			return;
		};
		let pv = &mut view.preview;
		*pv.doc.borrow_mut() = Some(Document::new(text, meta, &pv.waker));
		let doc_ref = pv.doc.borrow();
		if let (Some(handle), Some(doc)) = (pv.view, doc_ref.as_ref()) {
			handle.with_view(ui, |ui, fv| {
				file::sync_preview(ui, fv, doc, &files_settings);
				match parsed {
					Some(parsed) => fv.show_parsed(ui, doc, parsed),
					None => fv.show(ui, Some(doc)),
				}
			});
		}
	}
}

fn set_status(app: &mut Tern, pane_id: u64, load: Load, note: Option<String>) {
	let now = app.ui.now;
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::explorer::ExplorerView>(pane_id) else {
		return;
	};
	let pv = &mut view.preview;
	pv.loaded = !matches!(load, Load::Opening | Load::Loading { .. });
	if let (Some(handle), Some(target)) = (pv.view, &pv.target) {
		let status = Status {
			path: target.path.to_string_lossy().into_owned(),
			load,
			read_only: Some(tr!("files_carly.explorer.preview").into_owned()),
			size: pv.size,
			modified: pv.changed.clone(),
			..Status::default()
		};
		handle.with_view(ui, |ui, fv| fv.status(ui, &status, now));
	}
	ui.patch_component::<PreviewShell>(pv.host, note);
}

fn prepare_bytes(bytes: Vec<u8>, path: String, kind: Kind, size: u64) -> Ready {
	let cut = (bytes.len() as u64) < size;
	if let Some(decoded) = file::preview_text(kind, &bytes, cut) {
		let mut meta = FileMeta::new(path, kind, size, decoded.meta, decoded.lossy);
		meta.detect_interpreter(&bytes);
		Ready::Text { text: decoded.rope, meta, size, cut }
	} else {
		Ready::Bytes { bytes: Arc::from(bytes), size }
	}
}
