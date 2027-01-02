//! File blocks: panes showing a file beside the terminals.
//!
//! The session keeps each file block's [`FileBlock`]: which file
//! ([`FileRef`]: host and path), its kind and mode, whether it is a preview
//! (replaced by the next preview open) or dirty, where its view stood, and
//! the files it showed before (its back and forward history). The text
//! itself lives with the window ([`crate::view::file`]) and the file hub
//! of the host that owns the file ([`crate::files`]); the published
//! structure carries only the path and the view ([`SavedFile`]), which
//! restores the block after a restart and in every attached window.
//!
//! [`Session::open_file`] is the one open policy every entry point goes
//! through ([`Where`]): a file already shown is focused, not opened twice;
//! a tab reuses its preview block, then its most recently focused clean
//! file block, before it splits, so browsing doesn't fill a tab with
//! splits; a dirty block is never replaced.
//!
//! A **note** ([`Session::new_note`]) is a file block on `note:<id>`
//! ([`FileRef::note`]): Markdown the user never names, which the host's
//! hub keeps in its state directory and saves by itself. It opens
//! rendered, is never taken over by another open, and is called by its
//! first heading or line ([`note_title`]).

use std::{
	path::{Path, PathBuf},
	sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use stencil_code::{Kind, LineRange, Mode};
use stencil_encoding::hex;
use stencil_filetype::{Class, FileType};
use stencil_webview::WebProfile;

use super::{
	Body, Pane, Session,
	hosts::{self, HostId},
};
#[cfg(native)]
use crate::view::services::Capability;
use crate::{
	files::wire::{NOTE_PREFIX, note_id},
	layout::{Axis, Dir},
};

/// A file on a host: identity is (host, canonical path), canonicalized by
/// the host's file hub.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileRef {
	/// The machine the file is on.
	pub host: HostId,
	/// Its path there (absolute).
	pub path: PathBuf,
}

impl FileRef {
	/// `path` on this machine.
	pub fn local(path: impl Into<PathBuf>) -> Self {
		Self { host: hosts::LOCAL, path: path.into() }
	}

	/// The file's name (the path itself when it has none): a Windows
	/// host's by Windows' rules on any machine.
	pub fn name(&self) -> &str {
		if let Some((_, name)) = self.path.to_str().and_then(crate::pathlink::windows_split) {
			return name;
		}
		self
			.path
			.file_name()
			.and_then(|n| n.to_str())
			.or_else(|| self.path.to_str())
			.unwrap_or_default()
	}

	/// The icon the Files pane gives the file, by its [`Self::name`].
	pub fn icon(&self) -> stencil_icons::Icon {
		stencil_icons::Icon::for_path(self.name().as_ref())
	}

	/// The directory holding the file (none for a note): a Windows host's
	/// by Windows' rules on any machine, where [`Path::parent`] on a Mac
	/// finds none in `E:\x\y.rs` and the Files pane would follow nothing.
	pub fn dir(&self) -> PathBuf {
		if let Some((dir, _)) = self.path.to_str().and_then(crate::pathlink::windows_split) {
			return PathBuf::from(dir);
		}
		self
			.path
			.parent()
			.map_or_else(|| self.path.clone(), Path::to_path_buf)
	}

	/// Note `id` on `host`: `note:<id>`.
	pub fn note(host: HostId, id: &str) -> Self {
		Self { host, path: PathBuf::from(format!("{NOTE_PREFIX}{id}")) }
	}

	/// Whether it names a note rather than a file.
	pub fn is_note(&self) -> bool {
		self.path.to_str().is_some_and(|p| note_id(p).is_some())
	}
}

/// Whether `n` is zero (serde: left out).
#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference")]
const fn is_zero(n: &u32) -> bool {
	*n == 0
}

/// Whether `y` is zero (serde: left out).
#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference")]
fn is_origin(y: &f32) -> bool {
	*y == 0.0
}

/// What a note is called before it has a first line.
pub const UNTITLED_NOTE: &str = "Untitled note";

/// Longest note title (characters).
const TITLE_MAX: usize = 80;

/// How many non-empty lines a note's title looks through for a heading.
const TITLE_LINES: usize = 64;

/// A note's title from its lines.
///
/// Its first ATX heading among the first
/// few non-empty lines, else its first non-empty line, with the Markdown
/// markers (heading, list, quote and task markers, emphasis, code, links)
/// taken out; `None` for a note without words.
pub fn note_title(lines: impl IntoIterator<Item = impl AsRef<str>>) -> Option<String> {
	let mut first: Option<String> = None;
	let mut seen = 0;
	for line in lines {
		let line = line.as_ref();
		if line.trim().is_empty() {
			continue;
		}
		seen += 1;
		if seen > TITLE_LINES {
			break;
		}
		let trimmed = line.trim_start();
		let heading = trimmed
			.strip_prefix('#')
			.map(|rest| rest.trim_start_matches('#'))
			.filter(|rest| rest.is_empty() || rest.starts_with([' ', '\t']));
		if let Some(text) = heading.map(plain).filter(|t| !t.is_empty()) {
			return Some(text);
		}
		if first.is_none() {
			first = Some(plain(strip_block_marker(trimmed))).filter(|t| !t.is_empty());
		}
	}
	first
}

/// `line` without a leading list, quote or task marker.
fn strip_block_marker(mut line: &str) -> &str {
	loop {
		let before = line;
		line = line.trim_start();
		if let Some(rest) = line.strip_prefix('>') {
			line = rest;
		} else if let Some(rest) = ["- ", "* ", "+ "].iter().find_map(|m| line.strip_prefix(m)) {
			line = rest;
		} else if let Some(dot) = line.find(['.', ')']).filter(|&i| i > 0 && i <= 9)
			&& line[..dot].bytes().all(|b| b.is_ascii_digit())
			&& line[dot + 1..].starts_with(' ')
		{
			line = &line[dot + 1..];
		} else if let Some(rest) = ["[ ] ", "[x] ", "[X] "]
			.iter()
			.find_map(|m| line.strip_prefix(m))
		{
			line = rest;
		}
		if line == before {
			return line;
		}
	}
}

/// `text` as words: inline Markdown markers dropped (`*`, `_`, `` ` ``,
/// `~~`), links and images as their text, closing heading hashes and
/// surrounding space trimmed, at most [`TITLE_MAX`] characters.
fn plain(text: &str) -> String {
	let mut out = String::with_capacity(text.len().min(TITLE_MAX * 4));
	let mut chars = text.chars().peekable();
	let mut in_url = false;
	while let Some(c) = chars.next() {
		match c {
			'*' | '_' | '`' | '~' | '[' => {},
			'!' if chars.peek() == Some(&'[') => {},
			']' if chars.peek() == Some(&'(') => {
				chars.next();
				in_url = true;
			},
			']' => {},
			')' if in_url => in_url = false,
			_ if in_url => {},
			c => out.push(c),
		}
	}
	let trimmed = out.trim().trim_end_matches('#').trim_end();
	let words: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
	match words.char_indices().nth(TITLE_MAX) {
		Some((at, _)) => format!("{}…", words[..at].trim_end()),
		None => words,
	}
}

/// Which block shows a file [`Session::open_file`] opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
	/// The block already showing it, else the tab's preview block, else
	/// its most recently focused clean file block, else a split beside the
	/// focused pane; it takes focus. A file open in another tab is revealed
	/// there.
	Default,
	/// As [`Where::Default`] within the tab, but focus stays with the
	/// caller and the block used becomes the tab's preview block.
	Preview,
	/// A new pane where the focused pane's tab has room for it (automatic
	/// placement, `Node::placement`).
	Beside,
	/// A new split below the focused pane.
	Below,
	/// A new floating pane over the focused pane's leaf, without changing
	/// its split tree. Requires an existing tab.
	Pip,
	/// A new split on side `dir` of pane `id` (the leaf a `PiP` floats
	/// over), in that pane's tab: a file dropped on a pane's edge.
	Split(u64, Dir),
	/// A new tab.
	Tab,
	/// Block `id` shows it (when it is clean or a preview; a dirty block is
	/// split instead).
	Replace(u64),
	/// A new block in pane `id`'s place, `id` parked (its program keeps
	/// running) until the new block closes, when it goes back into that
	/// slot ([`Session::open_over`]).
	Over(u64),
	/// Shown over the active tab for a look, in no split
	/// ([`Session::open_glimpse`]): it replaces the tab's glimpse (a clean
	/// file glimpse shows the file instead) and focus stays with the
	/// caller. Without a tab, a tab of its own.
	Glimpse,
}

/// What to open, where, and where to put the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
	/// The file.
	pub file: FileRef,
	/// The line to show (1-based), or the lines to select.
	pub line: Option<LineRange>,
	/// The column on that line (1-based, in characters).
	pub col:  Option<u32>,
	/// Which block shows it.
	pub how:  Where,
}

impl Open {
	/// `file` in the default place, with no caret target.
	pub const fn new(file: FileRef, how: Where) -> Self {
		Self { file, line: None, col: None, how }
	}
}

/// Where a file block's view stood.
///
/// Persisted, restored when the block
/// shows its text again: a reopen, a restart, a note's Undo. Positions
/// are lines and character columns, so they survive the file changing
/// elsewhere better than byte offsets.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewState {
	/// Caret line (0-based).
	pub line:    u32,
	/// Caret column (0-based, characters).
	pub col:     u32,
	/// The selection's other end (line, column) when it is not a caret.
	pub sel:     Option<(u32, u32)>,
	/// The scroll anchor's line (0-based): the caret when it was on
	/// screen, else the first line or block on screen.
	pub top:     u32,
	/// The scroll anchor's column (characters).
	pub top_col: u32,
	/// The scroll anchor's distance below the viewport's top, px.
	pub dy:      f32,
	/// Image zoom (`None`: fit).
	pub zoom:    Option<f32>,
}

/// A file block's state in the session.
#[derive(Clone, Debug, PartialEq)]
pub struct FileBlock {
	/// The file shown.
	pub file:       FileRef,
	/// What it is: its name's guess until its document settles it from the
	/// content ([`Session::set_file_kind`]).
	pub kind:       Kind,
	/// How it is shown.
	pub mode:       Mode,
	/// The text differs from the file on disk.
	pub dirty:      bool,
	/// A preview: the next preview open replaces it; an edit pins it.
	pub preview:    bool,
	/// Its unsaved text was restored after a quit (hot exit).
	pub restored:   bool,
	/// Where the view stood.
	pub view:       ViewState,
	/// [`Self::view`] is a place to go back to: the block was restored
	/// (a restart, another window's structure), reopened (a note's Undo) or
	/// recorded where its view stood. Without one, a new look at the file
	/// starts at its first git change ([`Start`]).
	pub saved_view: bool,
	/// A caret target the view applies once: the line, or the lines to
	/// select, and the column (1-based).
	pub goto:       Option<(LineRange, Option<u32>)>,
	/// A 3D scene's viewpoint, by name, the view binds once (an `Anchor`
	/// to `world.wrl#Entry` opened the file).
	pub viewpoint:  Option<String>,
	/// A Markdown heading, by a link's fragment, the view scrolls to once
	/// its text arrives (a `guide.md#setup` link opened the file).
	pub heading:    Option<String>,
	/// Files it showed before, oldest first (toolbar ‹).
	pub back:       Vec<FileRef>,
	/// Files it went back from, nearest first (toolbar ›).
	pub forward:    Vec<FileRef>,
	/// When it last had focus ([`Session::note_file_focus`]'s clock).
	pub focused_at: u64,
	/// Another whenever it starts showing another file, so views reload
	/// ([`next_epoch`]).
	pub epoch:      u64,
	/// A note's title ([`note_title`]; `None`: no words yet).
	pub title:      Option<String>,
	/// The website data store and zoom of the file's page this block showed
	/// before its text, for when it shows it again.
	pub page:       Option<(WebProfile, f32)>,
}

/// Where a file block's view starts once its text is in
/// ([`FileBlock::start`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
	/// On a caret target (an opened `FILE:LINE:COL`, a link): line or lines,
	/// and column, 1-based.
	Goto(LineRange, Option<u32>),
	/// Where it stood ([`FileBlock::view`]).
	Saved,
	/// On the file's first change against git once the diff lands (scrolled
	/// to it, the caret on its first line), unless the view moved first; at
	/// the top for a file without changes or outside a repository.
	FirstChange,
}

/// A file block as the published structure keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedFile {
	/// The file's path on the block's host.
	pub path:    String,
	/// The mode's name ([`Mode::name`]).
	pub mode:    String,
	/// Caret line (0-based).
	#[serde(default)]
	pub line:    u32,
	/// Caret column (0-based).
	#[serde(default)]
	pub col:     u32,
	/// The scroll anchor's line.
	#[serde(default)]
	pub top:     u32,
	/// The scroll anchor's column.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub top_col: u32,
	/// The scroll anchor's distance below the viewport's top, px.
	#[serde(default, skip_serializing_if = "is_origin")]
	pub dy:      f32,
	/// The selection's other end (line, column) when it is not a caret.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sel:     Option<[u32; 2]>,
	/// Image zoom (`None`: fit).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub zoom:    Option<f32>,
	/// It is its tab's preview block.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub preview: bool,
	/// A note's title, so every window names it before its text loads.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub title:   Option<String>,
	/// Its text differs from the file (what `tern open --wait` tells a
	/// discard from a save by).
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub dirty:   bool,
	/// A caret target (line and column, 0-based) every window adopting the
	/// structure moves to once (`tern open FILE:LINE:COL`); windows never
	/// publish one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub goto:    Option<(u32, u32)>,
}

impl SavedFile {
	/// Its caret target as [`FileBlock::goto`] keeps one.
	fn target(&self) -> Option<(LineRange, Option<u32>)> {
		let (line, col) = self.goto?;
		Some((line.saturating_add(1).into(), Some(col.saturating_add(1))))
	}
}

impl FileBlock {
	/// A block showing `file` (`rendered`: Markdown opens rendered; a note
	/// always does).
	pub fn new(file: FileRef, rendered: bool) -> Self {
		let (kind, mode) = kind_of(&file, rendered);
		Self {
			file,
			kind,
			mode,
			dirty: false,
			preview: false,
			restored: false,
			view: ViewState::default(),
			saved_view: false,
			goto: None,
			viewpoint: None,
			heading: None,
			back: Vec::new(),
			forward: Vec::new(),
			focused_at: 0,
			epoch: next_epoch(),
			title: None,
			page: None,
		}
	}

	/// Whether it shows a note.
	pub fn is_note(&self) -> bool {
		self.file.is_note()
	}

	/// What the block is called: a note's title (or [`UNTITLED_NOTE`]),
	/// else the file's name.
	pub fn name(&self) -> &str {
		if self.is_note() {
			self.title.as_deref().unwrap_or(UNTITLED_NOTE)
		} else {
			self.file.name()
		}
	}

	/// What the published structure keeps of it.
	pub fn saved(&self) -> SavedFile {
		SavedFile {
			path:    self.file.path.to_string_lossy().into_owned(),
			mode:    self.mode.name().to_owned(),
			line:    self.view.line,
			col:     self.view.col,
			top:     self.view.top,
			top_col: self.view.top_col,
			dy:      self.view.dy,
			sel:     self.view.sel.map(|(l, c)| [l, c]),
			zoom:    self.view.zoom,
			preview: self.preview,
			title:   self.title.clone().filter(|_| self.is_note()),
			dirty:   self.dirty,
			goto:    None,
		}
	}

	/// The block a published structure describes, on host `host`.
	pub fn restore(host: HostId, saved: &SavedFile) -> Self {
		let file = FileRef { host, path: PathBuf::from(&saved.path) };
		let mut block = Self::new(file, true);
		block.apply(saved);
		block
	}

	/// Follows another window's change to the block: another file, mode or
	/// preview state, or a script's caret target (its own view position
	/// stays its own).
	pub fn follow(&mut self, host: HostId, saved: &SavedFile) {
		let file = FileRef { host, path: PathBuf::from(&saved.path) };
		if file == self.file {
			self.goto = saved.target().or(self.goto);
			if let Some(mode) = Mode::parse(&saved.mode).filter(|&m| self.allows(m)) {
				self.mode = mode;
			}
			self.preview = saved.preview;
			if self.is_note() && saved.title.is_some() {
				self.title.clone_from(&saved.title);
			}
		} else {
			self.show(file, true);
			self.apply(saved);
		}
	}

	/// Takes a saved block's mode, view, preview state, note title and
	/// caret target.
	fn apply(&mut self, saved: &SavedFile) {
		self.goto = saved.target().or(self.goto);
		if self.is_note() && saved.title.is_some() {
			self.title.clone_from(&saved.title);
		}
		if let Some(mode) = Mode::parse(&saved.mode).filter(|&m| self.allows(m)) {
			self.mode = mode;
		}
		self.view = ViewState {
			line:    saved.line,
			col:     saved.col,
			sel:     saved.sel.map(|[l, c]| (l, c)),
			top:     saved.top,
			top_col: saved.top_col,
			dy:      saved.dy,
			zoom:    saved.zoom,
		};
		self.saved_view = true;
		self.preview = saved.preview;
	}

	/// Where its view starts once the text is in: a caret target wins, then
	/// a saved place, else the file's first git change.
	pub const fn start(&self) -> Start {
		match self.goto {
			Some((line, col)) => Start::Goto(line, col),
			None if self.saved_view => Start::Saved,
			None => Start::FirstChange,
		}
	}

	/// Shows `line`, a link's, at `col` in the mode that can ([`line_mode`]).
	fn target_line(&mut self, line: LineRange, col: Option<u32>) {
		self.goto = Some((line, col));
		self.mode = line_mode(self.kind, &self.file.path, self.mode, line);
	}

	/// Whether the block's kind can be shown in `mode`.
	pub fn allows(&self, mode: Mode) -> bool {
		self.kind.modes(true).contains(&mode)
	}

	/// Starts showing `file` (the current one goes on the back history
	/// unless `forget`); the view reloads.
	fn show(&mut self, file: FileRef, rendered: bool) {
		let old = std::mem::replace(&mut self.file, file);
		if old != self.file {
			self.back.push(old);
			self.forward.clear();
		}
		self.reset(rendered);
	}

	/// Resets what the block knew of its previous file.
	fn reset(&mut self, rendered: bool) {
		(self.kind, self.mode) = kind_of(&self.file, rendered);
		self.title = None;
		self.page = None;
		self.dirty = false;
		self.restored = false;
		self.view = ViewState::default();
		self.saved_view = false;
		self.goto = None;
		self.viewpoint = None;
		self.heading = None;
		self.epoch = next_epoch();
	}

	/// Whether another file may take its place: it is clean (a preview's
	/// first edit pins it, so a dirty preview is pinned) and not a note
	/// (a note is its own place).
	pub fn replaceable(&self) -> bool {
		!self.dirty && !self.is_note()
	}

	/// The file Back (`forward`: Forward) in its history shows.
	pub fn neighbor(&self, forward: bool) -> Option<&FileRef> {
		if forward {
			self.forward.last()
		} else {
			self.back.last()
		}
	}

	/// The one-color icon tabs, lists and headers show for it: a note's, or
	/// the one the Files pane gives its file.
	pub fn icon(&self) -> tern_icons::Icon {
		if self.is_note() {
			tern_icons::Icon::Note
		} else {
			self.file.icon().into()
		}
	}

	/// What its file is to the eye: a note, or the file's type from its
	/// settled kind and its name (Deck cards show its tile).
	pub fn glyph(&self) -> FileGlyph {
		if self.is_note() {
			return FileGlyph::Note;
		}
		match self.kind {
			Kind::Markdown => FileGlyph::Markdown,
			Kind::Image => FileGlyph::Image,
			Kind::Vector => FileGlyph::Vector,
			Kind::Model => FileGlyph::Model,
			Kind::Hex => FileGlyph::Binary,
			Kind::Document | Kind::Markup => FileGlyph::Document,
			Kind::Pdf => FileGlyph::Pdf,
			Kind::Audio => FileGlyph::Audio,
			Kind::Video => FileGlyph::Video,
			Kind::Archive => FileGlyph::Archive,
			Kind::Diagram => FileGlyph::Diagram,
			Kind::Slides => FileGlyph::Slides,
			Kind::Font => FileGlyph::Font,
			Kind::BinaryData => FileGlyph::Data,
			Kind::External => match FileType::from_path(&self.file.path).map(FileType::class) {
				Some(Class::Audio) => FileGlyph::Audio,
				_ => FileGlyph::Video,
			},
			Kind::Unsupported
			| Kind::Code
			| Kind::Data
			| Kind::Manifest
			| Kind::Lockfile
			| Kind::Tasks
			| Kind::Rules => {
				use stencil_files::kind::FileKind;
				let ty = FileType::from_path(&self.file.path);
				match ty.map_or(FileKind::Other, FileKind::from) {
					FileKind::Code => match ty {
						Some(FileType::Python) => FileGlyph::Python,
						Some(FileType::Go) => FileGlyph::Go,
						Some(FileType::JavaScript | FileType::Jsx) => FileGlyph::Node,
						_ => FileGlyph::Code,
					},
					FileKind::Markdown => FileGlyph::Markdown,
					FileKind::Data => FileGlyph::Data,
					FileKind::Lock => FileGlyph::Lock,
					FileKind::Image => FileGlyph::Image,
					FileKind::Archive => FileGlyph::Archive,
					FileKind::Script => FileGlyph::Script,
					FileKind::Docker => FileGlyph::Docker,
					FileKind::Build => FileGlyph::Build,
					FileKind::Node => FileGlyph::Node,
					FileKind::Git => FileGlyph::Git,
					FileKind::Text => FileGlyph::Text,
					FileKind::Font => FileGlyph::Font,
					// A model's name on content that is not one.
					FileKind::Folder | FileKind::Model | FileKind::Other if self.kind == Kind::Code => {
						FileGlyph::Text
					},
					// Structured data under a name of no known type.
					FileKind::Folder | FileKind::Model | FileKind::Other
						if self.kind != Kind::Unsupported =>
					{
						FileGlyph::Data
					},
					FileKind::Folder | FileKind::Model | FileKind::Other => FileGlyph::Other,
				}
			},
		}
	}
}

/// What a file block shows, as its tile says it ([`FileBlock::glyph`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileGlyph {
	/// A note (New Note).
	Note,
	/// Markdown.
	Markdown,
	/// A raster image.
	Image,
	/// An SVG drawing.
	Vector,
	/// A diagram (Mermaid or Graphviz DOT).
	Diagram,
	/// A 3D model.
	Model,
	/// Source code without a mark of its own.
	Code,
	/// Python.
	Python,
	/// Go.
	Go,
	/// JavaScript, `package.json`.
	Node,
	/// A shell script.
	Script,
	/// Data or configuration.
	Data,
	/// A lock file.
	Lock,
	/// A Dockerfile or compose file.
	Docker,
	/// A Makefile or justfile.
	Build,
	/// Git's own files.
	Git,
	/// Plain text.
	Text,
	/// An archive.
	Archive,
	/// A PDF.
	Pdf,
	/// A Word document.
	Document,
	/// A presentation deck (`.pptx`).
	Slides,
	/// A font file.
	Font,
	/// A video.
	Video,
	/// Audio.
	Audio,
	/// Binary content in hex.
	Binary,
	/// A format nothing here shows.
	Other,
}

impl FileGlyph {
	/// Its full-color app icon (`tile-*`), the one a file block's Deck card
	/// shows: a language's own where it has one, else the kind of file's.
	pub const fn tile(self) -> tern_icons::Icon {
		use tern_icons::Icon;
		match self {
			Self::Note => Icon::TileNote,
			Self::Markdown => Icon::TileMarkdown,
			Self::Image => Icon::TileImage,
			Self::Vector => Icon::TileVector,
			Self::Diagram => Icon::TileVector,
			Self::Model => Icon::TileModel,
			Self::Code => Icon::TileCode,
			Self::Python => Icon::TilePython,
			Self::Go => Icon::TileGo,
			Self::Node => Icon::TileNode,
			Self::Script => Icon::TileScript,
			Self::Data => Icon::TileData,
			Self::Lock => Icon::TileLock,
			Self::Docker => Icon::TileDocker,
			Self::Build => Icon::TileMake,
			Self::Git => Icon::TileGit,
			Self::Text => Icon::TileText,
			Self::Archive => Icon::TileArchive,
			Self::Pdf => Icon::TilePdf,
			Self::Document => Icon::TileDocument,
			Self::Slides => Icon::TileDocument,
			Self::Font => Icon::TileDocument,
			Self::Video => Icon::TileVideo,
			Self::Audio => Icon::TileAudio,
			Self::Binary => Icon::TileBinary,
			Self::Other => Icon::TileDocument,
		}
	}

	/// What it is called (tooltips, `state`).
	pub const fn label(self) -> &'static str {
		match self {
			Self::Note => "Note",
			Self::Markdown => "Markdown",
			Self::Image => "Image",
			Self::Vector => "SVG",
			Self::Diagram => "Diagram",
			Self::Model => "3D model",
			Self::Code => "Code",
			Self::Python => "Python",
			Self::Go => "Go",
			Self::Node => "JavaScript",
			Self::Script => "Script",
			Self::Data => "Data",
			Self::Lock => "Lock file",
			Self::Docker => "Docker",
			Self::Build => "Build file",
			Self::Git => "Git",
			Self::Text => "Text",
			Self::Archive => "Archive",
			Self::Pdf => "PDF",
			Self::Document => "Document",
			Self::Slides => "Slides",
			Self::Font => "Font",
			Self::Video => "Video",
			Self::Audio => "Audio",
			Self::Binary => "Binary",
			Self::Other => "File",
		}
	}
}

/// What `file` is and how a new block shows it: a note is Markdown,
/// rendered; a file goes by its name (`rendered`: Markdown opens
/// rendered).
fn kind_of(file: &FileRef, rendered: bool) -> (Kind, Mode) {
	if file.is_note() {
		return (Kind::Markdown, Kind::Markdown.default_mode(true));
	}
	let kind = Kind::guess(&file.path);
	(kind, opening_mode(kind, &file.path, rendered, None))
}

/// The default presentation of a file block opened by a window or the
/// daemon, at `line` when a link names one ([`line_mode`]). JSON Lines opens
/// as records.
pub(crate) fn opening_mode(
	kind: Kind,
	path: &Path,
	rendered: bool,
	line: Option<LineRange>,
) -> Mode {
	let mode = if kind == Kind::Data && stencil_db::format::JSONL.names(path) {
		Mode::Outline
	} else {
		kind.default_mode(rendered)
	};
	line.map_or(mode, |line| line_mode(kind, path, mode, line))
}

/// The mode a link to `line` shows a `kind` file at `path` in, from `mode`.
///
/// That is `mode` itself, or the source when `mode` has nothing to show for
/// the link: a picture, a diagram, bytes and rendered markup have no lines, a
/// structured view reveals one entry but selects no range, and a line of JSON
/// Lines is its source, not a record row.
pub(crate) fn line_mode(kind: Kind, path: &Path, mode: Mode, line: LineRange) -> Mode {
	let shown = match mode {
		Mode::Image | Mode::Diagram | Mode::Hex => false,
		Mode::Rendered => kind != Kind::Markup,
		Mode::Outline => line.is_single() && !stencil_db::format::JSONL.names(path),
		Mode::Form | Mode::Packages | Mode::Rules => line.is_single(),
		_ => true,
	};
	// Code's own view is its text; it has no other source.
	let text = if kind == Kind::Code {
		Mode::Text
	} else {
		Mode::Source
	};
	if shown || !kind.modes(true).contains(&text) {
		mode
	} else {
		text
	}
}

/// An epoch no block had before ([`FileBlock::epoch`]): a pane going from its
/// file's page back to its text takes a new block under the same id, which an
/// answer still on its way to the one before must not pass for.
fn next_epoch() -> u64 {
	static NEXT: AtomicU64 = AtomicU64::new(1);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What [`Session::open_file`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
	/// The block showing the file.
	pub id:    u64,
	/// The block started showing it now (a new block or another file):
	/// its view loads the file.
	pub fresh: bool,
}

impl Session {
	/// Publishes the specialized viewer chosen by the host's file header,
	/// preserving the block ID handed to the opener and its placement.
	pub(crate) fn bind_file_body(&mut self, id: u64, body: super::Body) {
		if let Some(pane) = self.pane_mut(id) {
			pane.body = body;
			self.touch();
		}
	}

	/// Opens `open.file` per `open.how` (see [`Where`]); `None` when the
	/// file's host is not attached.
	pub fn open_file(&mut self, open: &Open) -> Option<Opened> {
		let file = &open.file;
		let _span = tracing::debug_span!("file_block_open", host = file.host,
			path = %file.path.display())
		.entered();
		self.host(file.host)?;
		// Tabs hold one host's blocks: a file elsewhere opens among that
		// host's sessions.
		if file.host != self.current_host() {
			self.switch_host(file.host);
		}
		let rendered = self.settings.files.markdown_rendered;
		let glimpse = self.glimpse().map(|g| g.pane);
		// Opening the file the glimpse shows somewhere lasting keeps the
		// glimpse there instead of opening it twice.
		if let Some(id) = glimpse.filter(|&id| self.shows(id, file))
			&& !matches!(open.how, Where::Glimpse | Where::Preview)
			&& self.keep_glimpse(open.how).is_some()
		{
			if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut)
				&& let Some(line) = open.line
			{
				block.target_line(line, open.col);
			}
			return Some(Opened { id, fresh: false });
		}
		let opened = match open.how {
			Where::Glimpse => {
				let clean = glimpse.filter(|&id| {
					hosts::host_of(id) == file.host
						&& self.pane(id).is_some_and(|p| match p.file() {
							Some(block) => block.replaceable(),
							// A look at an HTML file's page goes on to the next
							// file in the same card.
							None => p.tabs().is_some_and(|t| t.len() == 1) && self.page_file(id).is_some(),
						})
				});
				if let Some(id) = glimpse.filter(|&id| self.shows(id, file)) {
					Opened { id, fresh: false }
				} else if let Some(id) = clean {
					self.retarget(id, file.clone(), rendered);
					self.touch();
					Opened { id, fresh: true }
				} else {
					let id = self.add_file_block(file.clone(), rendered, false);
					let focus = self.focus_id();
					self.put(focus, id, Where::Glimpse);
					Opened { id, fresh: true }
				}
			},
			Where::Default | Where::Preview => {
				let preview = open.how == Where::Preview;
				if let Some(id) = self
					.tab_blocks()
					.into_iter()
					.find(|&id| self.shows(id, file))
				{
					if !preview {
						self.focus(id);
					}
					Opened { id, fresh: false }
				} else if let Some(id) = (!preview)
					.then(|| {
						self
							.file_block_ids()
							.into_iter()
							.find(|&id| self.shows(id, file))
					})
					.flatten()
				{
					// Open in another tab: reveal it there.
					self.focus(id);
					Opened { id, fresh: false }
				} else if let Some(id) = self.reusable(preview) {
					self.retarget(id, file.clone(), rendered);
					if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut) {
						block.preview = preview || block.preview;
					}
					if !preview {
						self.focus(id);
					}
					Opened { id, fresh: true }
				} else {
					let id = self.add_file_block(file.clone(), rendered, preview);
					let focus = self.focus_id();
					self.open_beside(focus, id);
					if preview && let (Some(back), Some(tab)) = (focus, self.tab_mut()) {
						tab.focus = back;
					}
					Opened { id, fresh: true }
				}
			},
			Where::Beside => {
				let id = self.add_file_block(file.clone(), rendered, false);
				let focus = self.focus_id();
				self.open_beside(focus, id);
				Opened { id, fresh: true }
			},
			Where::Below => {
				let id = self.add_file_block(file.clone(), rendered, false);
				let focus = self.focus_id();
				self.open_split(focus, id, Some(Axis::Column));
				Opened { id, fresh: true }
			},
			Where::Pip => {
				self.tab()?;
				let id = self.add_file_block(file.clone(), rendered, false);
				self.open_pip(id)?;
				Opened { id, fresh: true }
			},
			Where::Split(target, dir) => {
				let id = self.add_file_block(file.clone(), rendered, false);
				self.split_file(target, id, dir);
				Opened { id, fresh: true }
			},
			Where::Tab => {
				let id = self.add_file_block(file.clone(), rendered, false);
				self.open_beside(None, id);
				Opened { id, fresh: true }
			},
			Where::Over(target) => {
				let id = self.add_file_block(file.clone(), rendered, false);
				self.open_over(target, id);
				Opened { id, fresh: true }
			},
			Where::Replace(target) => {
				let clean = self
					.pane(target)
					.and_then(Pane::file)
					.is_some_and(FileBlock::replaceable);
				if clean {
					if !self.shows(target, file) {
						self.retarget(target, file.clone(), rendered);
					}
					self.focus(target);
					Opened { id: target, fresh: true }
				} else {
					let id = self.add_file_block(file.clone(), rendered, false);
					if self.tab_of(target).is_some() {
						self.focus(target);
					}
					let focus = self.focus_id();
					self.open_beside(focus, id);
					Opened { id, fresh: true }
				}
			},
		};
		if let Some(block) = self.pane_mut(opened.id).and_then(Pane::file_mut)
			&& let Some(line) = open.line
		{
			block.target_line(line, open.col);
		}
		tracing::debug!(id = opened.id, host = file.host, fresh = opened.fresh, "file block opened");
		self.note_file_focus();
		self.touch();
		Some(opened)
	}

	/// The focused, else the most recently focused, file block of the
	/// active tab: the file the file tree follows.
	pub fn active_file(&self) -> Option<FileRef> {
		self
			.active_file_block()
			.and_then(|id| self.pane(id))
			.and_then(Pane::file)
			.map(|b| b.file.clone())
	}

	/// The id of [`Self::active_file`]'s block.
	pub fn active_file_block(&self) -> Option<u64> {
		let tab = self.tab()?;
		if self.pane(tab.focus).and_then(Pane::file).is_some() {
			return Some(tab.focus);
		}
		self
			.tab_blocks()
			.into_iter()
			.filter_map(|id| Some((id, self.pane(id)?.file()?.focused_at)))
			.max_by_key(|&(_, at)| at)
			.map(|(id, _)| id)
	}

	/// Every file block showing `file`, in every tab.
	pub fn blocks_showing(&self, file: &FileRef) -> Vec<u64> {
		self
			.panes
			.iter()
			.filter(|p| p.file().is_some_and(|b| &b.file == file))
			.map(|p| p.id)
			.collect()
	}

	/// Whether note `file` is a session's or a block's note
	/// ([`Self::session_note`], [`Self::pane_note`]): the structure names
	/// it, so closing the blocks showing it keeps it.
	pub fn note_attached(&self, file: &FileRef) -> bool {
		let Some(path) = file.path.to_str() else {
			return false;
		};
		let named = |note: &Option<String>| note.as_deref() == Some(path);
		self.spaces.iter().any(|s| named(&s.note)) || self.panes.iter().any(|p| named(&p.note))
	}

	/// Every file block's id.
	pub fn file_block_ids(&self) -> Vec<u64> {
		self
			.panes
			.iter()
			.filter(|p| p.file().is_some())
			.map(|p| p.id)
			.collect()
	}

	/// Stamps the focused pane when it is a file block, so
	/// [`Self::active_file`] and the reuse rule know which was last used.
	pub fn note_file_focus(&mut self) {
		let Some(id) = self.focus_id() else {
			return;
		};
		let latest = self
			.panes
			.iter()
			.filter_map(|p| p.file().map(|b| b.focused_at))
			.max()
			.unwrap_or(0);
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut)
			&& (block.focused_at < latest || block.focused_at == 0)
		{
			block.focused_at = latest + 1;
		}
	}

	/// Pins preview block `id` (its first edit, a double-click on its
	/// header or tab, ⏎ from the tree).
	pub fn pin(&mut self, id: u64) {
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut)
			&& block.preview
		{
			block.preview = false;
			self.touch();
		}
	}

	/// Marks file block `id` dirty or clean (an edit pins a preview).
	pub fn set_file_dirty(&mut self, id: u64, dirty: bool) {
		let Some(block) = self.pane_mut(id).and_then(Pane::file_mut) else {
			return;
		};
		if block.dirty == dirty && !(dirty && block.preview) {
			return;
		}
		block.dirty = dirty;
		if dirty {
			block.preview = false;
		}
		self.touch();
	}

	/// Shows file block `id` in `mode` (when its kind allows it).
	pub fn set_file_mode(&mut self, id: u64, mode: Mode) {
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut)
			&& block.mode != mode
			&& block.allows(mode)
		{
			block.mode = mode;
			self.touch();
		}
	}

	/// Shows file block `id` as `kind`: its document's settled kind
	/// (`crate::view::file` keeps every block on it), or "Open as Text
	/// Anyway". A changed kind keeps the block's mode when it still
	/// applies, else takes the kind's default; content found binary always
	/// shows its bytes (there is no text for the Text mode its name chose).
	pub fn set_file_kind(&mut self, id: u64, kind: Kind) {
		let rendered = self.settings.files.markdown_rendered;
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut)
			&& block.kind != kind
		{
			block.kind = kind;
			if kind == Kind::Hex || !kind.modes(rendered).contains(&block.mode) {
				let line = block.goto.map(|(line, _)| line);
				block.mode = opening_mode(kind, &block.file.path, rendered, line);
			}
			self.touch();
		}
	}

	/// Every block showing `file` starts over on it as a fresh open does:
	/// kind and mode from its name, view at the top (its file now holds
	/// other content than the block knew, as a text turned binary).
	pub fn reset_file(&mut self, file: &FileRef) {
		let rendered = self.settings.files.markdown_rendered;
		let mut any = false;
		for block in self.panes.iter_mut().filter_map(Pane::file_mut) {
			if &block.file == file {
				block.reset(rendered);
				any = true;
			}
		}
		if any {
			self.touch();
		}
	}

	/// Remembers where file block `id`'s view stands; a change is
	/// published with the structure (the caller debounces).
	pub fn set_file_view(&mut self, id: u64, view: ViewState) {
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut) {
			block.saved_view = true;
			if block.view != view {
				block.view = view;
				self.touch();
			}
		}
	}

	/// Goes back (`forward`: forward) through file block `id`'s history;
	/// false when there is nowhere to go or the block is dirty.
	pub fn file_history(&mut self, id: u64, forward: bool) -> bool {
		let rendered = self.settings.files.markdown_rendered;
		let Some(block) = self
			.pane_mut(id)
			.and_then(Pane::file_mut)
			.filter(|b| b.replaceable())
		else {
			return false;
		};
		let next = if forward {
			block.forward.pop()
		} else {
			block.back.pop()
		};
		let Some(next) = next else {
			return false;
		};
		let old = std::mem::replace(&mut block.file, next);
		if forward {
			block.back.push(old);
		} else {
			block.forward.push(old);
		}
		block.reset(rendered);
		self.touch();
		true
	}

	/// File block `id` shows its file at the path of `to`, where another
	/// window put it, keeping its text, dirty state and view: its epoch.
	pub fn move_file(&mut self, id: u64, to: &FileRef) -> Option<u64> {
		let pane = self.pane_mut(id)?;
		let block = pane.file_mut()?;
		block.file = to.clone();
		let epoch = block.epoch;
		pane.dir.path = to.dir();
		self.touch();
		Some(epoch)
	}

	/// A tree rename or move: blocks showing `from` (or a file under it,
	/// when it was a directory) show the file at its new path, keeping
	/// their text, dirty state and view.
	pub fn file_moved(&mut self, from: &FileRef, to: &FileRef) -> Vec<u64> {
		let mut moved = Vec::new();
		for pane in &mut self.panes {
			let id = pane.id;
			let Some(block) = pane.file_mut().filter(|b| b.file.host == from.host) else {
				continue;
			};
			let path = if block.file.path == from.path {
				Some(to.path.clone())
			} else {
				block
					.file
					.path
					.strip_prefix(&from.path)
					.ok()
					.map(|rest| to.path.join(rest))
			};
			if let Some(path) = path {
				block.file = FileRef { host: to.host, path };
				pane.dir.path = block.file.dir();
				moved.push(id);
			}
		}
		if !moved.is_empty() {
			self.touch();
		}
		moved
	}

	/// A rename or move on disk: pages of `from` (or of a file under it, when
	/// it was a directory) load from its new path; whether there were any.
	pub fn pages_moved(&mut self, from: &FileRef, to: &FileRef) -> bool {
		let mut any = false;
		for pane in &mut self.panes {
			if hosts::host_of(pane.id) == from.host
				&& let Some(tabs) = pane.tabs_mut()
			{
				any |= super::web::move_pages(tabs, from, to);
			}
		}
		if any {
			self.touch();
		}
		any
	}

	/// What in-process pane `pane`'s programs get for `tern open` to reach
	/// this window ([`crate::daemon::open`]): its socket (started with the
	/// first such pane) and the pane's id. Nothing when the socket cannot
	/// be made (`tern open` then goes to the daemon).
	#[cfg(native)]
	pub(super) fn open_env(&mut self, pane: u64) -> Vec<(String, String)> {
		use crate::daemon::open::{Listener, WINDOW_PANE_ENV, WINDOW_SOCKET_ENV};
		if self.daemon.opens.is_none() {
			self.daemon.opens = Listener::start(self.waker_for(Capability::Open))
				.inspect_err(|error| {
					tracing::warn!(error = %error, "cannot start window file-open listener");
				})
				.ok();
		}
		self.daemon.opens.as_ref().map_or_default(|opens| {
			vec![
				(String::from(WINDOW_SOCKET_ENV), opens.socket().to_string_lossy().into_owned()),
				(String::from(WINDOW_PANE_ENV), pane.to_string()),
			]
		})
	}

	/// The `tern open` requests this window's panes made since the last
	/// call.
	#[cfg(native)]
	pub fn take_opens(&self) -> Vec<crate::daemon::open::Incoming> {
		self.daemon.take_opens()
	}

	/// Enables relay routing once a view owns this session and consumes
	/// its opens. Existing and subsequently attached hosts then route
	/// `tern open` through that view's plugins; session-only clients leave
	/// the requests to the daemon's structure-edit path.
	#[cfg(native)]
	pub(crate) fn enable_open_routes(&mut self) {
		if !self.daemon.enable_open_routes() {
			return;
		}
		for client in self.hosts.iter().filter_map(|h| h.link.client.as_ref()) {
			client.take_opens();
		}
	}

	/// Queues the `tern open` host `host`'s daemon relayed through `client`
	/// as call `call` (`request`: `open::Request` JSON, its pane the
	/// daemon's id) for the view, and wakes the window; a request that does
	/// not decode is answered failed at once.
	#[cfg(native)]
	pub(super) fn hear_open_call(
		&mut self,
		host: HostId,
		client: &crate::daemon::client::Client,
		call: u64,
		request: &str,
	) {
		use crate::daemon::open::{Incoming, Replier, Reply, Request};
		let mut reply = Replier::relayed(client.clone(), call);
		let mut request = match serde_json::from_str::<Request>(request) {
			Ok(request) => request,
			Err(error) => {
				tracing::warn!(host, error = %error, "malformed relayed open request");
				reply.send(&Reply::Failed {
					error: stencil_i18n::tr!(
						"cli.session_file.not_a_request",
						error = stencil_i18n::Arg::display(&error),
					),
				});
				return;
			},
		};
		request.pane = request.pane.map(|p| hosts::tagged(host, p));
		self
			.out
			.relayed_opens
			.push((host, Incoming { request, reply }));
		self.wakes.publish(Capability::Open);
	}

	/// The daemon client of every attached host, for the file hub links
	/// (a host without one — this machine without a daemon — is absent).
	pub fn file_links(&self) -> Vec<(HostId, crate::daemon::client::Client)> {
		self
			.hosts
			.iter()
			.filter_map(|h| Some((h.id, h.link.client.clone()?)))
			.collect()
	}

	/// The active tab's blocks, in reading order.
	fn tab_blocks(&self) -> Vec<u64> {
		self.tab().map_or_default(|t| t.root.leaves())
	}

	/// Whether pane `id` is a file block showing `file`.
	fn shows(&self, id: u64, file: &FileRef) -> bool {
		self
			.pane(id)
			.and_then(Pane::file)
			.is_some_and(|b| &b.file == file)
	}

	/// The active tab's block a new file may take over: its clean preview
	/// block, else (unless `preview`) its most recently focused clean file
	/// block.
	fn reusable(&self, preview: bool) -> Option<u64> {
		let blocks: Vec<(u64, &FileBlock)> = self
			.tab_blocks()
			.into_iter()
			.filter_map(|id| Some((id, self.pane(id)?.file()?)))
			.filter(|(_, b)| b.replaceable())
			.collect();
		if let Some(&(id, _)) = blocks.iter().find(|(_, b)| b.preview) {
			return Some(id);
		}
		if preview {
			return None;
		}
		blocks
			.iter()
			.max_by_key(|(_, b)| b.focused_at)
			.map(|&(id, _)| id)
	}

	/// Block `id` starts showing `file`; one showing a page becomes a file
	/// block, the pane staying where it is.
	fn retarget(&mut self, id: u64, file: FileRef, rendered: bool) {
		let Some(pane) = self.pane_mut(id) else {
			return;
		};
		pane.dir.path = file.dir();
		match &mut pane.body {
			Body::File(block) => block.show(file, rendered),
			body => *body = Body::File(Box::new(FileBlock::new(file, rendered))),
		}
	}

	/// Source: browser block `id` shows the text of `file`, whose page it
	/// showed ([`Self::page_file`]), in the page's place.
	pub fn show_page_source(&mut self, id: u64, file: FileRef) {
		let look = self
			.pane(id)
			.and_then(Pane::page)
			.map(|page| (page.profile.clone(), page.zoom));
		self.retarget(id, file, self.settings.files.markdown_rendered);
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut) {
			block.page = look;
		}
		self.touch();
	}

	/// Text (a CSV file's Table / Text switch): a new file block on SQLite
	/// block `id`'s file takes the SQLite block's place, which closes
	/// ([`Session::swap_pane`]). Returns the file block; `None` when `id` is
	/// no SQLite block on a file.
	pub fn swap_to_text(&mut self, id: u64) -> Option<u64> {
		let path = self.pane(id)?.sqlite()?.target.path()?.to_path_buf();
		let file = FileRef { host: hosts::host_of(id), path };
		let new = self.add_file_block(file, self.settings.files.markdown_rendered, false);
		// The SQLite switch explicitly requests the source, even for files
		// which would normally open in their outline.
		self.set_file_mode(new, Mode::Source);
		self.swap_pane(id, new);
		Some(new)
	}

	/// Adds a file block showing `file` on its host (not yet in a tab). A
	/// note, which has no directory, works in the focused pane's.
	fn add_file_block(&mut self, file: FileRef, rendered: bool, preview: bool) -> u64 {
		let id = self.id_on(file.host);
		let note = file.is_note();
		let mut block = FileBlock::new(file, rendered);
		block.preview = preview;
		let mut pane = Pane::file_block(id, block);
		if note {
			pane.dir.path = self.start_dir();
		}
		self.push_pane(pane);
		id
	}

	/// Puts new block `id` on the `dir` side of pane `target` (the leaf a
	/// `PiP` or the glimpse floats over), half and half, and focuses it;
	/// beside the focused pane when `target` is gone or has its tab to
	/// itself ([`Self::indivisible`]). A card on a Workplane has no side to
	/// split: the block hangs off its sheet ([`Self::new_tile`]).
	pub(super) fn split_file(&mut self, target: u64, id: u64, dir: Dir) {
		if self.on_plane(target)
			&& let Some(at) = self.panes.iter().position(|pane| pane.id == id)
		{
			let pane = self.panes.remove(at);
			if self.new_tile(pane, target).is_some() {
				self.focus(id);
			}
			return;
		}
		let target = self.leaf_under(target);
		let split = self.id_on(hosts::host_of(target));
		let placed = !self.indivisible(target)
			&& self
				.tab_of(target)
				.is_some_and(|at| self.tabs[at].root.insert(target, id, split, dir));
		if placed {
			self.focus(id);
		} else {
			let focus = self.focus_id();
			self.open_beside(focus, id);
		}
	}

	/// Puts new block `id` where `how` says and focuses it, `focus` being
	/// the pane focused before it was added: a tab of its own, a split below
	/// `focus` or on a side of a pane, floating over the focused leaf (a tab
	/// of its own when none can take it), in a pane's place until it closes
	/// ([`Self::open_over`]), else beside `focus`. Only file blocks reuse a
	/// block ([`Self::open_file`]): for every other kind `Default`, `Preview`
	/// and `Replace` place it beside. A block that has its tab to itself
	/// ([`Self::indivisible`]) gets a tab of its own whatever `how` says.
	pub(super) fn put(&mut self, focus: Option<u64>, id: u64, how: Where) {
		let how = if self.indivisible(id) {
			Where::Tab
		} else {
			how
		};
		match how {
			Where::Tab => self.open_beside(None, id),
			Where::Over(target) => self.open_over(target, id),
			Where::Below => self.open_split(focus, id, Some(super::Axis::Column)),
			Where::Pip => {
				if self.open_pip(id).is_none() {
					self.open_beside(None, id);
				}
			},
			Where::Split(target, dir) => self.split_file(target, id, dir),
			Where::Glimpse => {
				if self.open_glimpse(id).is_none() {
					self.open_beside(None, id);
				}
			},
			Where::Default | Where::Preview | Where::Beside | Where::Replace(_) => {
				self.open_beside(focus, id);
			},
		}
	}

	/// Opens a new, empty note beside the focused block (on the current
	/// host) and focuses it; its block id, `None` when the host is not
	/// attached.
	pub fn new_note(&mut self) -> Option<u64> {
		self.new_note_on(self.current_host())
	}

	/// [`Self::new_note`] on `host`.
	pub fn new_note_on(&mut self, host: HostId) -> Option<u64> {
		let id = self.new_note_id();
		let file = FileRef::note(host, &id);
		self
			.open_file(&Open::new(file, Where::Beside))
			.map(|o| o.id)
	}

	/// Shows the current session's note (creating it the first time):
	/// the current tab's block showing it takes focus, else it opens beside
	/// the focused block. Every tab of the session reaches the same note.
	/// Its block id; `None` when the session's host is not attached.
	pub fn session_note(&mut self) -> Option<u64> {
		let host = self.current_host();
		self.host(host)?;
		let space = self.space;
		let path = if let Some(path) = self.space_of(space).and_then(|s| s.note.clone()) {
			path
		} else {
			let path = format!("{NOTE_PREFIX}{}", self.new_note_id());
			self.spaces.iter_mut().find(|s| s.id == space)?.note = Some(path.clone());
			path
		};
		self.show_note(FileRef { host, path: PathBuf::from(path) })
	}

	/// Shows the focused block's note (creating it the first time) as
	/// [`Session::session_note`] does; `None` when no block is focused, the
	/// focused block is a note itself or its host is not attached.
	pub fn pane_note(&mut self) -> Option<u64> {
		let owner = self.focus_id()?;
		let host = hosts::host_of(owner);
		self.host(host)?;
		let pane = self.pane(owner)?;
		if pane.file().is_some_and(FileBlock::is_note) {
			return None;
		}
		let path = if let Some(path) = pane.note.clone() {
			path
		} else {
			let path = format!("{NOTE_PREFIX}{}", self.new_note_id());
			self.pane_mut(owner)?.note = Some(path.clone());
			path
		};
		self.show_note(FileRef { host, path: PathBuf::from(path) })
	}

	/// Focuses the current tab's block showing note `file`, else opens it
	/// beside the focused block; its block id.
	fn show_note(&mut self, file: FileRef) -> Option<u64> {
		if let Some(id) = self
			.tab_blocks()
			.into_iter()
			.find(|&id| self.shows(id, &file))
		{
			self.focus(id);
			self.touch();
			return Some(id);
		}
		self
			.open_file(&Open::new(file, Where::Beside))
			.map(|o| o.id)
	}

	/// A fresh note (or canvas) id: 128 random bits in hex (a fixed
	/// sequence in ephemeral sessions, so headless runs repeat).
	pub(super) fn new_note_id(&mut self) -> String {
		let mut bytes = [0u8; 16];
		#[cfg(native)]
		let random = !self.ephemeral
			&& getrandom::fill(&mut bytes)
				.inspect_err(|error| {
					tracing::warn!(error = %error, "cannot randomize note identity; using session sequence");
				})
				.is_ok();
		#[cfg(wasm)]
		let random = false;
		if !random {
			// The session's seeded sequence (its clock outside ephemeral
			// sessions).
			let (a, b) = (super::splitmix(&mut self.names), super::splitmix(&mut self.names));
			bytes[..8].copy_from_slice(&a.to_le_bytes());
			bytes[8..].copy_from_slice(&b.to_le_bytes());
		}
		hex::encode(&bytes)
	}

	/// Names note block `id` from its text's lines ([`note_title`]); the
	/// structure is published only when the name changed.
	pub fn set_note_title(&mut self, id: u64, title: Option<String>) {
		if let Some(block) = self.pane_mut(id).and_then(Pane::file_mut)
			&& block.is_note()
			&& block.title != title
		{
			block.title = title;
			self.touch();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::settings::Settings;

	fn session() -> Session {
		Session::new(Settings::default(), std::env::temp_dir(), true)
	}

	fn open(s: &mut Session, path: &str, how: Where) -> Opened {
		s.open_file(&Open::new(FileRef::local(path), how))
			.expect("this machine is attached")
	}

	/// A tab's flat icon is its file's in Files, following the block to the
	/// next file; a note, a Markdown file by path, stays a note.
	#[test]
	fn a_file_block_wears_the_icon_files_gives_its_file() {
		use tern_icons::Icon;
		let mut s = session();
		let id = open(&mut s, "/tmp/src/main.rs", Where::Pip).id;
		let worn = |s: &Session| crate::program::Program::of(s.pane(id).unwrap()).glyph();
		assert_eq!(worn(&s), Icon::MiRust);
		let block = s.pane_mut(id).unwrap().file_mut().unwrap();
		block.show(FileRef::local("/tmp/AGENTS.md"), true);
		assert_eq!(worn(&s), Icon::MiRobots);
		let block = s.pane_mut(id).unwrap().file_mut().unwrap();
		block.show(FileRef::note(HostId::default(), "n1"), true);
		assert_eq!(worn(&s), Icon::Note);
	}

	#[test]
	fn pip_files_leave_the_split_tree_unchanged_even_when_a_pip_is_focused() {
		let mut s = session();
		let owner = s.focus_id().unwrap();
		s.split(super::super::Axis::Row);
		let leaf = s.focus_id().unwrap();
		let root = s.tab().unwrap().root.clone();
		let a = open(&mut s, "/tmp/floating-a.rs", Where::Pip);
		assert_eq!(s.tab().unwrap().root, root);
		assert_eq!(s.pip(a.id).unwrap().owner, leaf);
		assert_eq!(s.focus_id(), Some(a.id));
		let b = open(&mut s, "/tmp/floating-b.rs", Where::Pip);
		assert_eq!(s.tab().unwrap().root, root);
		assert_eq!(s.pip(b.id).unwrap().owner, leaf);
		assert_eq!(s.tab().unwrap().root.leaves(), [owner, leaf]);
		assert_eq!(s.tab().unwrap().pips.len(), 2);
	}

	#[test]
	fn default_reuses_the_last_clean_file_block_and_never_a_dirty_one() {
		let mut s = session();
		let shell = s.focus_id().expect("a shell pane");
		let a = open(&mut s, "/tmp/a.rs", Where::Default);
		assert!(a.fresh);
		assert_eq!(s.tab().expect("tab").root.leaves(), [shell, a.id]);
		// Browsing on replaces the clean block; the old file goes back.
		let b = open(&mut s, "/tmp/b.rs", Where::Default);
		assert_eq!(b.id, a.id);
		let block = s.pane(a.id).and_then(Pane::file).expect("file block");
		assert_eq!(block.file, FileRef::local("/tmp/b.rs"));
		assert_eq!(block.back, [FileRef::local("/tmp/a.rs")]);
		// A dirty block is kept: the next file splits.
		s.set_file_dirty(a.id, true);
		let c = open(&mut s, "/tmp/c.rs", Where::Default);
		assert_ne!(c.id, a.id);
		assert_eq!(s.tab().expect("tab").root.leaves().len(), 3);
		// A file already shown is focused, not opened again.
		s.focus(shell);
		let again = open(&mut s, "/tmp/b.rs", Where::Default);
		assert_eq!(again, Opened { id: a.id, fresh: false });
		assert_eq!(s.focus_id(), Some(a.id));
	}

	#[test]
	fn preview_keeps_focus_and_reuses_only_the_preview_block() {
		let mut s = session();
		let shell = s.focus_id().expect("a shell pane");
		let pinned = open(&mut s, "/tmp/pinned.rs", Where::Default);
		s.focus(shell);
		let p = open(&mut s, "/tmp/p1.rs", Where::Preview);
		assert_ne!(p.id, pinned.id, "a pinned block is not a preview slot");
		assert_eq!(s.focus_id(), Some(shell));
		assert!(s.pane(p.id).and_then(Pane::file).is_some_and(|b| b.preview));
		let q = open(&mut s, "/tmp/p2.rs", Where::Preview);
		assert_eq!(q.id, p.id);
		// The first edit pins it; the next preview gets a block of its own.
		s.set_file_dirty(p.id, true);
		assert!(
			s.pane(p.id)
				.and_then(Pane::file)
				.is_some_and(|b| !b.preview)
		);
		let r = open(&mut s, "/tmp/p3.rs", Where::Preview);
		assert_ne!(r.id, p.id);
	}

	#[test]
	fn a_file_open_in_another_tab_is_revealed_there() {
		let mut s = session();
		let a = open(&mut s, "/tmp/a.md", Where::Tab);
		let first = s.nav.active;
		s.new_tab();
		assert_ne!(s.nav.active, first);
		let again = open(&mut s, "/tmp/a.md", Where::Default);
		assert_eq!(again, Opened { id: a.id, fresh: false });
		assert_eq!(s.nav.active, first);
		assert_eq!(s.active_file(), Some(FileRef::local("/tmp/a.md")));
	}

	#[test]
	fn split_opens_on_that_side_of_the_target_not_the_focus() {
		let mut s = session();
		let shell = s.focus_id().expect("a shell pane");
		let other = open(&mut s, "/tmp/other.rs", Where::Beside);
		assert_eq!(s.focus_id(), Some(other.id));
		let a = open(&mut s, "/tmp/a.rs", Where::Split(shell, Dir::Left));
		assert_eq!(s.tab().expect("tab").root.leaves(), [a.id, shell, other.id]);
		assert_eq!(s.focus_id(), Some(a.id));
	}

	#[test]
	fn json_lines_open_in_outline_but_line_links_and_table_text_show_source() {
		let mut s = session();
		let file = FileRef::local("/tmp/events.NDJSON");
		let id = open(&mut s, "/tmp/events.NDJSON", Where::Default).id;
		let mode = |s: &Session, id| s.pane(id).unwrap().file().unwrap().mode;
		assert_eq!(mode(&s, id), Mode::Outline);
		let mut link = Open::new(file, Where::Default);
		link.line = Some(3.into());
		assert_eq!(s.open_file(&link).unwrap().id, id);
		assert_eq!(mode(&s, id), Mode::Source);
		assert_eq!(s.pane(id).unwrap().file().unwrap().goto, Some((3.into(), None)));
		assert_eq!(open(&mut s, "/tmp/events.NDJSON", Where::Default).id, id);
		assert_eq!(mode(&s, id), Mode::Source, "revealing a file keeps its mode");
		let table = s.swap_to_table(id).unwrap();
		let text = s.swap_to_text(table).unwrap();
		assert_eq!(mode(&s, text), Mode::Source);
	}

	#[test]
	fn a_glimpsed_csv_switches_between_table_and_text_in_the_glimpse() {
		let mut s = session();
		let text = open(&mut s, "/tmp/people.csv", Where::Glimpse).id;
		assert_eq!(s.glimpse().map(|g| g.pane), Some(text));
		let table = s.swap_to_table(text).expect("a file block");
		assert_eq!(s.glimpse().map(|g| g.pane), Some(table), "the table shows in the glimpse");
		assert_eq!(s.focus_id(), Some(table));
		let back = s.swap_to_text(table).expect("a SQLite block on a file");
		assert_eq!(s.glimpse().map(|g| g.pane), Some(back), "so does the text");
		assert!(s.pane(back).is_some());
	}

	#[test]
	fn a_csv_files_table_and_text_take_each_others_place() {
		use crate::{layout::Corner, session::sqlite::Target};
		let mut s = session();
		let shell = s.focus_id().expect("a shell pane");
		let text = open(&mut s, "/tmp/people.csv", Where::Beside).id;
		let pip = open(&mut s, "/tmp/notes.rs", Where::Beside).id;
		assert!(s.float(pip, Some(text), Some(Corner::TopLeft)));
		s.focus(text);
		let table = s.swap_to_table(text).expect("a file block");
		assert!(s.pane(text).is_none(), "the text block closed");
		assert_eq!(s.tab().expect("tab").root.leaves(), [shell, table]);
		assert_eq!(s.focus_id(), Some(table));
		assert_eq!(s.pip(pip).map(|p| p.owner), Some(table), "PiPs follow the slot");
		let target = s
			.pane(table)
			.and_then(Pane::sqlite)
			.map(|b| b.target.clone());
		assert_eq!(
			target,
			Some(Target::File { path: PathBuf::from("/tmp/people.csv"), read_only: false })
		);
		let back = s.swap_to_text(table).expect("a SQLite block on a file");
		assert!(s.pane(table).is_none(), "the table closed");
		assert_eq!(s.tab().expect("tab").root.leaves(), [shell, back]);
		assert_eq!(s.blocks_showing(&FileRef::local("/tmp/people.csv")), [back]);
		assert_eq!(s.pip(pip).map(|p| p.owner), Some(back));
		// A floating one keeps floating.
		assert!(s.float(back, Some(shell), Some(Corner::TopLeft)));
		let floating = s.swap_to_table(back).expect("a file block");
		assert_eq!(s.pip(floating).map(|p| p.owner), Some(shell));
		assert_eq!(s.focus_id(), Some(floating));
	}

	#[test]
	fn replace_splits_instead_of_losing_unsaved_text() {
		let mut s = session();
		let a = open(&mut s, "/tmp/a.rs", Where::Beside);
		s.set_file_dirty(a.id, true);
		let b = open(&mut s, "/tmp/b.rs", Where::Replace(a.id));
		assert_ne!(b.id, a.id);
		assert!(
			s.pane(a.id)
				.and_then(Pane::file)
				.is_some_and(|x| x.file == FileRef::local("/tmp/a.rs"))
		);
	}

	#[test]
	fn history_walks_back_and_forward() {
		let mut s = session();
		let a = open(&mut s, "/tmp/1.rs", Where::Default);
		open(&mut s, "/tmp/2.rs", Where::Default);
		open(&mut s, "/tmp/3.rs", Where::Default);
		assert!(s.file_history(a.id, false));
		assert_eq!(s.active_file(), Some(FileRef::local("/tmp/2.rs")));
		assert!(s.file_history(a.id, true));
		assert_eq!(s.active_file(), Some(FileRef::local("/tmp/3.rs")));
		assert!(!s.file_history(a.id, true));
	}

	#[test]
	fn moves_follow_files_and_directories() {
		let mut s = session();
		let a = open(&mut s, "/tmp/src/a.rs", Where::Beside);
		let b = open(&mut s, "/tmp/src/deep/b.rs", Where::Beside);
		let moved = s.file_moved(&FileRef::local("/tmp/src"), &FileRef::local("/tmp/lib"));
		assert_eq!(moved, [a.id, b.id]);
		assert_eq!(s.blocks_showing(&FileRef::local("/tmp/lib/deep/b.rs")), [b.id]);

		// Pages go along, in every tab, where they stood in the page.
		let page = s.new_browser("file:///tmp/lib/a%20b.html?x=1#top", Where::Beside);
		assert!(s.open_web_tab(page, "file:///tmp/lib/deep/c.html", 0));
		let web = s.new_browser("https://example.com/tmp/lib/a.html", Where::Beside);
		let urls = |s: &Session, id| -> Vec<String> {
			let tabs = s.pane(id).and_then(Pane::tabs).expect("a browser block");
			tabs.iter().map(|(_, page)| page.url.clone()).collect()
		};
		assert!(s.pages_moved(&FileRef::local("/tmp/lib"), &FileRef::local("/tmp/new")));
		assert!(
			s.pages_moved(&FileRef::local("/tmp/new/a b.html"), &FileRef::local("/tmp/new/d.html"))
		);
		assert_eq!(urls(&s, page), ["file:///tmp/new/d.html?x=1#top", "file:///tmp/new/deep/c.html"]);
		assert_eq!(urls(&s, web), ["https://example.com/tmp/lib/a.html"]);
	}

	#[test]
	fn a_note_opens_rendered_beside_the_focus_and_is_never_taken_over() {
		let mut s = session();
		let shell = s.focus_id().expect("a shell pane");
		let cwd = s.pane(shell).expect("shell").dir.path.clone();
		let note = s.new_note().expect("this machine is attached");
		assert_eq!(s.focus_id(), Some(note));
		assert_eq!(s.tab().expect("tab").root.leaves(), [shell, note]);
		let pane = s.pane(note).expect("note pane");
		let block = pane.file().expect("file block");
		assert!(block.is_note());
		assert_eq!((block.kind, block.mode), (Kind::Markdown, Mode::Rendered));
		assert_eq!(pane.dir.path, cwd, "a note works where its neighbor does");
		assert_eq!(pane.label(), UNTITLED_NOTE);
		// Opening a file keeps the note and splits instead.
		let file = open(&mut s, "/tmp/a.rs", Where::Default);
		assert_ne!(file.id, note);
		// Two notes never share an id.
		let other = s.new_note().expect("attached");
		let path = |id| s.pane(id).and_then(Pane::file).map(|b| b.file.clone());
		assert_ne!(path(note), path(other));
	}

	#[test]
	fn a_note_is_named_by_its_first_heading_or_line() {
		assert_eq!(note_title(["", "  ", "# Groceries ##", "milk"]).as_deref(), Some("Groceries"));
		assert_eq!(note_title(["Call **Ana** about `tern`", "## Later"]).as_deref(), Some("Later"));
		assert_eq!(
			note_title(["- [ ] buy [oat milk](https://x.y)"]).as_deref(),
			Some("buy oat milk")
		);
		assert_eq!(note_title(["> 1. quoted _item_"]).as_deref(), Some("quoted item"));
		assert_eq!(note_title(["#hashtag"]).as_deref(), Some("#hashtag"));
		assert_eq!(note_title(["", "   ", "#", "***"]), None);
		let long = "word ".repeat(40);
		let title = note_title([long.as_str()]).expect("a title");
		assert!(title.chars().count() <= TITLE_MAX + 1, "{title}");
		assert!(title.ends_with('…'));
	}

	#[test]
	fn a_note_keeps_its_id_title_and_caret_through_the_structure() {
		let mut s = session();
		let id = s.new_note().expect("attached");
		s.set_note_title(id, Some(String::from("Groceries")));
		s.set_file_view(id, ViewState { line: 3, col: 5, ..ViewState::default() });
		let block = s.pane(id).and_then(Pane::file).expect("note").clone();
		let json = serde_json::to_string(&block.saved()).expect("serializes");
		let back: SavedFile = serde_json::from_str(&json).expect("parses");
		let restored = FileBlock::restore(hosts::LOCAL, &back);
		assert_eq!(restored.file, block.file);
		assert!(restored.is_note());
		assert_eq!(restored.name(), "Groceries");
		assert_eq!((restored.view.line, restored.view.col), (3, 5));
		assert_eq!(restored.mode, Mode::Rendered);
	}

	#[test]
	fn saved_blocks_round_trip() {
		let mut block = FileBlock::new(FileRef::local("/tmp/notes.md"), true);
		block.mode = Mode::Source;
		block.view = ViewState {
			line:    12,
			col:     3,
			sel:     Some((10, 0)),
			top:     4,
			top_col: 2,
			dy:      18.5,
			zoom:    None,
		};
		block.preview = true;
		let json = serde_json::to_string(&block.saved()).expect("serializes");
		let back: SavedFile = serde_json::from_str(&json).expect("parses");
		let restored = FileBlock::restore(hosts::LOCAL, &back);
		assert_eq!(restored.mode, Mode::Source);
		assert_eq!(restored.view, block.view);
		assert!(restored.preview);
		assert_eq!(restored.kind, Kind::Markdown);
	}

	#[test]
	fn a_link_to_lines_opens_the_source_where_the_view_cannot_show_them() {
		let mut s = session();
		let mut mode = |name: &str, line: LineRange| {
			let file = FileRef::local(format!("/tmp/{name}"));
			let open = Open { line: Some(line), ..Open::new(file, Where::Tab) };
			let id = s.open_file(&open).expect("attached").id;
			s.pane(id).and_then(Pane::file).expect("block").mode
		};
		let (line, range) = (LineRange::from(4), LineRange::new(4, 9));
		// No lines in a picture, a diagram or rendered markup.
		for name in ["logo.svg", "flow.mmd", "guide.rst"] {
			assert_eq!(mode(name, line), Mode::Source, "{name}");
		}
		// A structured view reveals the entry on a line, and selects no range.
		for (name, structured) in [
			("Cargo.toml", Mode::Form),
			("Cargo.lock", Mode::Packages),
			("justfile", Mode::Form),
			(".gitignore", Mode::Rules),
		] {
			assert_eq!(mode(name, line), structured, "{name}");
			assert_eq!(mode(name, range), Mode::Source, "{name}");
		}
		// These show lines as they open, and a photo has none to show.
		assert_eq!(mode("notes.md", range), Mode::Rendered);
		assert_eq!(mode("main.rs", range), Mode::Text);
		assert_eq!(mode("photo.png", range), Mode::Image);
		// Bytes have no lines, but a code file's text does.
		assert_eq!(line_mode(Kind::Code, Path::new("main.rs"), Mode::Hex, line), Mode::Text);
	}

	#[test]
	fn a_view_starts_at_a_line_then_its_saved_place_then_the_first_change() {
		let mut s = session();
		// A new look at a file: its first change (the top without one).
		let id = open(&mut s, "/tmp/start-a.rs", Where::Default).id;
		let start = |s: &Session, id| s.pane(id).and_then(Pane::file).map(FileBlock::start);
		assert_eq!(start(&s, id), Some(Start::FirstChange));
		// An explicit line wins over everything.
		let line = Open {
			line: Some(12.into()),
			col: Some(3),
			..Open::new(FileRef::local("/tmp/start-b.rs"), Where::Beside)
		};
		let lined = s.open_file(&line).expect("attached").id;
		assert_ne!(lined, id);
		assert_eq!(start(&s, lined), Some(Start::Goto(12.into(), Some(3))));
		// Once its view stood somewhere, that is where it goes back to; a
		// line target still wins.
		s.set_file_view(id, ViewState { line: 40, ..ViewState::default() });
		assert_eq!(start(&s, id), Some(Start::Saved));
		let block = s.pane(id).and_then(Pane::file).expect("block").clone();
		let mut restored = FileBlock::restore(hosts::LOCAL, &block.saved());
		assert_eq!(restored.start(), Start::Saved);
		restored.goto = Some((8.into(), None));
		assert_eq!(restored.start(), Start::Goto(8.into(), None));
		// The same block shown another file (the glimpse following the tree)
		// is a new look.
		let glimpse = open(&mut s, "/tmp/start-c.rs", Where::Glimpse).id;
		s.set_file_view(glimpse, ViewState { line: 9, ..ViewState::default() });
		let next = open(&mut s, "/tmp/start-d.rs", Where::Glimpse);
		assert_eq!((next.id, next.fresh), (glimpse, true));
		assert_eq!(start(&s, glimpse), Some(Start::FirstChange));
	}
}
