//! The path picker: the git forms' and Git preferences' replacement for
//! native file dialogs.
//!
//! A text field with live completion: as the user types, the directory the
//! path points into is listed below the field, filtered by the typed name
//! (case-insensitive prefix; dot-entries only when the prefix starts with
//! `.`), git repositories marked with a branch icon. `~` expands to the home
//! directory and relative paths resolve against it. ↑/↓ move through the
//! list, Tab completes the highlighted entry while there is something to
//! complete (a partly typed name, or a highlight the user moved; a
//! directory gains a trailing `/` so the next level lists at once; else
//! Tab moves focus on), Enter completes it once the user
//! moved the highlight (else it submits the surrounding form), a click
//! completes too.
//!
//! Inline pickers (dialogs) keep the list open under the field, like a
//! small browser; floating pickers (preferences) drop it down while the
//! field has focus. Hosts register the inputs for polling; each input owns
//! its listing, navigation and [`Opts::on_change`] callback.
//!
//! A picker lists where its [`Source`] is: this machine's folders on a
//! blocking worker, a remote host's through its daemon ([`poll`] shows
//! them as they arrive; `~` is that host's home, and repositories are
//! not marked there). Typing on in a listed folder narrows its rows at
//! once; a Tab pressed before a new folder's rows arrive waits for them.

#[cfg(native)]
use std::sync::{Arc, Weak};
use std::{
	path::{Path, PathBuf},
	rc::Rc,
};

use stencil_i18n::tr;
use stencil_kit::{
	Completion, CompletionHover, CompletionPointer, CompletionProps, Empty, EmptySize, FieldAction,
	ListboxAction, ListboxReveal, ListboxRow, TextField,
};
use stencil_ui::{Document, Event, EventKind, Key, NodeId, Tag, ui};
use tern_icons::Icon;

use crate::{
	browse::Source,
	daemon::client::Depth,
	view::{Tern, explorer::entry_icon},
};

/// Most entries listed at once.
const LIMIT: usize = 120;
/// How long a folder may take to list before its picker says so (ms).
const NOTE_MS: f64 = 100.0;

/// What the picker completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// Directories only (open, create, clone into).
	Dir,
	/// Files and the directories leading to them (patches, keys, programs).
	File,
}

/// One listed directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
	/// Its file name.
	pub name: String,
	/// A directory (following symlinks).
	pub dir:  bool,
	/// A directory holding a git repository (`.git` inside).
	pub repo: bool,
	/// Local file version for reusing thumbnails as rows scroll back into view.
	pub meta: Option<(i64, u64)>,
}

/// The path `text` names: `~` and `~/…` expand to `home`, relative paths
/// resolve against `home` (else the current directory), absolute paths stay.
pub fn expand(text: &str, home: Option<&Path>) -> PathBuf {
	let text = text.trim();
	let base = home.unwrap_or_else(|| Path::new("."));
	if text.is_empty() || text == "~" {
		return base.to_path_buf();
	}
	// A POSIX host's names may look like Windows drives (`~/C:/x`, `/C:/x`).
	if let Some(rest) = text.strip_prefix("~/") {
		return stencil_files::proto::join(base, rest.as_bytes());
	}
	let windows = base
		.to_str()
		.and_then(crate::pathlink::windows_absolute)
		.is_some();
	if text.starts_with('/') && !windows {
		return PathBuf::from(text);
	}
	crate::pathlink::join(base, Path::new(text))
}

/// `path` for display, with the home directory shortened to `~`.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
	if let Some(home) = home
		&& let Ok(rest) = path.strip_prefix(home)
	{
		if rest.is_empty() {
			return String::from("~");
		}
		return format!("~/{}", rest.display());
	}
	path.display().to_string()
}

/// Splits typed `text` into the directory part (through the last `/`) and
/// the name prefix after it; `""` and `"~"` list the home directory.
pub fn split(text: &str) -> (String, String) {
	let (dir, prefix) = split_prefix(text);
	(dir.to_owned(), prefix.to_owned())
}

fn split_prefix(text: &str) -> (&str, &str) {
	let text = text.trim_start();
	if text.is_empty() || text == "~" {
		return ("~/", "");
	}
	match text.rfind('/') {
		Some(at) => text.split_at(at + 1),
		None => ("", text),
	}
}

/// Whether `dir` holds a git repository.
pub fn is_repo(dir: &Path) -> bool {
	dir.join(".git").exists()
}

/// The entries of `dir` whose names start with `prefix` (case-insensitive):
/// directories (and files for [`Kind::File`]), dot-entries only when
/// `prefix` starts with `.`, directories first, then by name; at most
/// [`LIMIT`].
pub fn list(dir: &Path, prefix: &str, kind: Kind) -> Vec<Entry> {
	let Ok(read) = std::fs::read_dir(dir) else {
		return Vec::new();
	};
	let want = prefix.to_lowercase();
	let hidden = prefix.starts_with('.');
	let mut entries: Vec<Entry> = read
		.filter_map(Result::ok)
		.filter_map(|item| {
			let name = item.file_name().to_string_lossy().into_owned();
			if (!hidden && name.starts_with('.')) || !name.to_lowercase().starts_with(&want) {
				return None;
			}
			let path = item.path();
			// `metadata` follows symlinks, so a linked directory lists as one.
			let metadata = std::fs::metadata(&path).ok();
			let dir = metadata.as_ref().is_some_and(|m| m.is_dir());
			if !dir && kind == Kind::Dir {
				return None;
			}
			let meta = metadata.filter(|m| m.is_file()).and_then(|m| {
				let time = jiff::Timestamp::try_from(m.modified().ok()?).ok()?;
				Some((time.as_second(), m.len()))
			});
			Some(Entry { repo: dir && is_repo(&path), name, dir, meta })
		})
		.collect();
	entries.sort_by(|a, b| {
		b.dir
			.cmp(&a.dir)
			.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
	});
	entries.truncate(LIMIT);
	entries
}

/// The completions for typed `text`: [`list`] of the directory it points
/// into, filtered by the name prefix.
pub fn completions(text: &str, kind: Kind, home: Option<&Path>) -> Vec<Entry> {
	let (dir, prefix) = split(text);
	list(&expand(&dir, home), &prefix, kind)
}

fn folder_prefix(text: &str) -> (&str, &str) {
	let (dir, leaf) = split_prefix(text.trim());
	(if dir.is_empty() { "~/" } else { dir }, leaf)
}

const SUGGESTIONS: usize = 8;

pub(in crate::view) fn suggest_folders(text: &str, home: &Path) -> Vec<String> {
	let (dir, leaf) = folder_prefix(text);
	folder_labels(dir, &list(&expand(dir, Some(home)), leaf, Kind::Dir))
}

fn folder_labels(dir: &str, entries: &[Entry]) -> Vec<String> {
	entries
		.iter()
		.take(SUGGESTIONS)
		.map(|entry| format!("{dir}{}", entry.name))
		.collect()
}

/// `text` with its name part replaced by `entry` (directories end in `/`
/// so the next level lists at once).
pub fn complete(text: &str, entry: &Entry) -> String {
	let (dir, _) = split(text);
	format!("{dir}{}{}", entry.name, if entry.dir { "/" } else { "" })
}

/// Called after the user edits or completes a picker's text.
pub type OnChange = Rc<dyn Fn(&mut Tern, &str)>;

/// The host's registration for a mounted picker.
#[derive(Clone, Copy)]
pub struct Picker {
	/// The text input, also the owner of the listing.
	pub input: NodeId,
}

type Suggestions = fn(&mut Document, NodeId, &[String], bool);

struct Pending {
	listing: crate::daemon::client::Listing,
	listed:  Vec<crate::browse::Entry>,
}

struct Listing {
	root:        NodeId,
	kind:        Kind,
	source:      Source,
	/// Absent for drafts: keep the host expression intact until confirmation.
	on_change:   Option<OnChange>,
	suggestions: Option<Suggestions>,
	/// The folder part and name prefix last listed ([`split`]).
	asked:       (String, String),
	/// That folder as its arrived listing named it.
	here:        String,
	/// The entries of `asked`; none from another folder.
	entries:     Vec<Entry>,
	/// `entries` are every match, so a longer prefix only narrows them.
	whole:       bool,
	/// The listing for `asked` has not arrived.
	waiting:     bool,
	/// Tab waits for that listing.
	held:        bool,
	completion:  Option<Completion>,
	/// Enter completes only after the user moved the highlight.
	navigated:   bool,
	pending:     Option<Pending>,
}

impl Listing {
	/// The row Tab completes: the highlighted one while the user moved the
	/// highlight or its name is not fully typed; else Tab moves focus on.
	fn tab_row(&self, doc: &Document, input: NodeId) -> Option<usize> {
		let row = self.completion?.sel(doc);
		let entry = self.entries.get(row)?;
		let value = doc.input_value(input);
		(self.navigated || (!split(value).1.is_empty() && complete(value, entry) != value))
			.then_some(row)
	}
}

/// How to mount a picker.
pub struct Opts<'a> {
	/// Initial text.
	pub value:       &'a str,
	/// Placeholder.
	pub placeholder: &'a str,
	/// What completes.
	pub kind:        Kind,
	/// Keep the list open under the field (dialogs) instead of dropping it
	/// down while focused (preferences).
	pub inline:      bool,
	/// Where it lists (the host the path is on).
	pub source:      Source,
	/// Hears edits and completions.
	pub on_change:   OnChange,
}

/// Mounts a picker into `parent` and lists the initial completions.
pub fn mount(app: &mut Tern, parent: NodeId, opts: &Opts<'_>) -> Picker {
	let (input, root) = field(&mut app.ui, parent, opts.value, opts.placeholder, opts.inline, None);
	mount_input(
		&mut app.ui,
		input,
		root,
		opts.kind,
		opts.source.clone(),
		Some(opts.on_change.clone()),
		None,
	)
}

/// Edit a named target's path expression, interpreted on its own host.
pub(in crate::view) fn mount_expression(
	app: &mut Tern,
	parent: NodeId,
	target: &str,
	value: &str,
	placeholder: &str,
	source: Source,
) -> Picker {
	let (input, root) = field(&mut app.ui, parent, value, placeholder, true, Some(target));
	mount_input(&mut app.ui, input, root, Kind::Dir, source, None, None)
}

fn field(
	doc: &mut Document,
	parent: NodeId,
	value: &str,
	placeholder: &str,
	inline: bool,
	target: Option<&str>,
) -> (NodeId, NodeId) {
	let root = doc.create(Tag::Div);
	doc.append(parent, root);
	let mut field_node = NodeId::default();
	ui!(patch doc, root =>
		<div class="pp" class:inline={inline} class:float={!inline}>
			<div class="pp-field">
				<i:folder/>
				<TextField ref={&mut field_node} value={value} placeholder={placeholder}
					on:action={|doc, node, act| {
						if !matches!(act, FieldAction::Input(_)) {
							return false;
						}
						let field = doc.component_state::<TextField>(node)
							.expect("mounted path picker").field().input;
						crate::view::defer(doc, move |app| input(app, field));
						true
					}}/>
				<span class="pp-git" title={tr!("git.pathpick.a_git_repository")}>
					<i:branch/>{tr!("git.pathpick.git")}
				</span>
				if let Some(name) = target {
					<span class="pp-caption">{name}</span>
				}
			</div>
		</div>
	);
	let field_input = doc
		.component_state::<TextField>(field_node)
		.expect("mounted pathpick field")
		.field()
		.input;
	doc.on(field_input, EventKind::KeyDown, keydown);
	(field_input, root)
}

/// Use the same listing and draft input in a sheet with its own suggestion
/// rows.
pub(in crate::view) fn mount_suggestions(
	app: &mut Tern,
	input: NodeId,
	root: NodeId,
	value: &str,
	source: Source,
	show: Suggestions,
) -> Picker {
	let doc = &mut app.ui;
	set_draft(doc, input, value);
	doc.on_event(input, EventKind::Input, move |doc, _| {
		crate::view::defer(doc, move |app| refresh(app, input));
	});
	mount_input(doc, input, root, Kind::Dir, source, None, Some(show))
}

fn mount_input(
	doc: &mut Document,
	input: NodeId,
	root: NodeId,
	kind: Kind,
	source: Source,
	on_change: Option<OnChange>,
	suggestions: Option<Suggestions>,
) -> Picker {
	let mut listing = Listing {
		root,
		kind,
		source,
		on_change,
		suggestions,
		asked: Default::default(),
		here: String::new(),
		entries: Vec::new(),
		whole: false,
		waiting: false,
		held: false,
		completion: None,
		navigated: false,
		pending: None,
	};
	fill(doc, input, &mut listing);
	doc.set_state(input, listing);
	Picker { input }
}

pub(in crate::view) fn detach(doc: &mut Document, picker: Picker) {
	doc.take_state::<Listing>(picker.input);
	#[cfg(native)]
	cancel_local(doc, picker.input);
}

/// What an empty list says: why the folder could not be listed
/// (`missing`), else why nothing matches `prefix`.
fn empty_note(kind: Kind, prefix: &str, missing: Option<String>) -> String {
	if let Some(missing) = missing {
		missing
	} else if prefix.is_empty() {
		tr!("git.pathpick.empty_folder").into_owned()
	} else if kind == Kind::File {
		tr!("git.pathpick.prefix_is_a_new_file", prefix = stencil_i18n::Arg::display(&prefix))
	} else {
		tr!(
			"git.pathpick.nothing_named_prefix_here_yet",
			prefix = stencil_i18n::Arg::display(&prefix)
		)
	}
}

/// The node owns the only strong reference. Replacing or dropping it
/// retires a queued read as well as a result already on its way to the UI.
#[cfg(native)]
struct LocalRead(Arc<()>);

/// Discard a local path answer when the user edits or clears its field.
#[cfg(native)]
pub(in crate::view) fn cancel_local(doc: &mut Document, owner: NodeId) {
	doc.take_state::<LocalRead>(owner);
}

/// Only the latest filesystem read for `owner` may answer, even if the
/// user edits a path and changes it back before the first read finishes.
#[cfg(native)]
pub(in crate::view) fn read_local<T: Send + 'static>(
	doc: &mut Document,
	owner: NodeId,
	read: impl FnOnce() -> T + Send + 'static,
	ready: fn(&mut Tern, NodeId, T),
) -> std::io::Result<()> {
	let request = LocalRead(Arc::new(()));
	let live = Arc::downgrade(&request.0);
	doc.set_state(owner, request);
	let (tx, rx) = flume::bounded::<(Weak<()>, T)>(1);
	let wake = doc.receive(owner, rx, move |doc, (live, value)| {
		crate::view::defer_tracked(doc, move |app| {
			if live.strong_count() != 0 {
				cancel_local(&mut app.ui, owner);
				ready(app, owner, value);
			}
		});
	});
	stencil_thread::blocking::run(stencil_thread::Qos::User, move || {
		if live.strong_count() != 0 && tx.send((live, read())).is_ok() {
			wake.wake();
		}
	})
	.inspect_err(|_| cancel_local(doc, owner))
}

/// Re-lists `picker`'s completions from its text. The rows that still match
/// stay usable meanwhile; no row of another folder is selectable.
fn fill(doc: &mut Document, input: NodeId, picker: &mut Listing) {
	let text = doc.input_value(input);
	let (dir, prefix) = if let Some(show) = picker.suggestions {
		if matches!(picker.source, Source::Local) {
			// Fit the sheet to the same local suggestions as Settings in one
			// layout.
			let paths = suggest_folders(text, &crate::session::home_dir());
			return show(doc, picker.root, &paths, false);
		}
		let (dir, leaf) = folder_prefix(text);
		(dir.to_owned(), leaf.to_owned())
	} else {
		split(text)
	};
	let typed = prefix.to_lowercase();
	let (last_dir, last_prefix) = &picker.asked;
	let same_dir = *last_dir == dir && typed.starts_with('.') == last_prefix.starts_with('.');
	let narrowed = picker.whole && same_dir && typed.starts_with(&last_prefix.to_lowercase());
	if narrowed {
		picker
			.entries
			.retain(|e| e.name.to_lowercase().starts_with(&typed));
	} else {
		picker.entries.clear();
	}
	picker.asked = (dir.clone(), prefix.clone());
	picker.whole = narrowed;
	picker.waiting = true;
	picker.held = false;
	picker.navigated = false;
	let remote = matches!(picker.source, Source::Remote(_));
	let home = if remote {
		PathBuf::from("~")
	} else {
		crate::session::home_dir()
	};
	let dir_path = expand(&dir, Some(&home));
	let here = if remote {
		dir_path.to_string_lossy().into_owned()
	} else {
		tilde(&dir_path, Some(&home))
	};
	#[cfg(wasm)]
	if !remote {
		picker.waiting = false;
		render(doc, input, picker, &here, false, &prefix, || {
			tr!("git.pathpick.value_does_not_exist", value = &here)
		});
		return;
	}
	if picker.suggestions.is_some() {
		show_suggestions(doc, picker, false);
	} else if narrowed {
		let kind = picker.kind;
		let repo = picker.entries.iter().any(|e| e.repo && e.name == prefix);
		let here = picker.here.clone();
		render(doc, input, picker, &here, repo, &prefix, || empty_note(kind, &prefix, None));
	} else {
		// Most folders list within a frame: the note would only flicker.
		let here = here.clone();
		doc.after_for(input, NOTE_MS, move |doc| {
			doc.with_node_state(input, |doc, picker: &mut Listing| {
				if picker.waiting && !picker.whole && picker.asked.0 == dir {
					render(doc, input, picker, &here, false, "", || {
						tr!("git.pathpick.listing").into_owned()
					});
				}
			});
		});
	}
	if let Source::Remote(client) = &picker.source {
		// A listing covers all children. Prefix edits don't need a second
		// request.
		if same_dir && picker.pending.is_some() {
			return;
		}
		let path = if picker.on_change.is_none() {
			std::borrow::Cow::Borrowed(picker.asked.0.trim())
		} else {
			dir_path.to_string_lossy()
		};
		let depth = Depth::Children { hidden: prefix.starts_with('.') };
		let listing = client.list_dir(&path, depth, picker.kind == Kind::Dir);
		picker.pending = Some(Pending { listing, listed: Vec::new() });
		return;
	}
	#[cfg(native)]
	{
		let target = expand(doc.input_value(input), Some(&home));
		let kind = picker.kind;
		let started = read_local(
			doc,
			input,
			move || {
				let entries = list(&dir_path, &prefix, kind);
				let missing = entries.is_empty() && !dir_path.is_dir();
				let repo = target.is_dir() && is_repo(&target);
				(here, entries, missing, repo)
			},
			|app, input, (here, entries, missing, repo)| {
				app.ui.with_node_state(input, |doc, picker: &mut Listing| {
					let missing =
						missing.then(|| tr!("git.pathpick.value_does_not_exist", value = &here));
					arrive(doc, input, picker, entries, &here, repo, missing);
				});
			},
		);
		if let Err(error) = started {
			arrive(doc, input, picker, Vec::new(), "", false, Some(error.to_string()));
		}
	}
}

/// Shows the `entries` listed for `picker` (`missing`: why there are none),
/// keeping the row the user moved to, and answers a Tab that waited.
fn arrive(
	doc: &mut Document,
	input: NodeId,
	picker: &mut Listing,
	entries: Vec<Entry>,
	here: &str,
	repo: bool,
	missing: Option<String>,
) {
	let moved = picker
		.completion
		.filter(|_| picker.navigated)
		.and_then(|c| picker.entries.get(c.sel(doc)))
		.map(|e| e.name.clone());
	here.clone_into(&mut picker.here);
	picker.entries = entries;
	picker.waiting = false;
	picker.whole = missing.is_none() && picker.entries.len() < LIMIT;
	if picker.suggestions.is_some() {
		let failed = missing.is_some() && matches!(picker.source, Source::Remote(_));
		show_suggestions(doc, picker, failed);
		return;
	}
	let (kind, prefix) = (picker.kind, picker.asked.1.clone());
	render(doc, input, picker, here, repo, &prefix, || empty_note(kind, &prefix, missing));
	let row = moved.and_then(|name| picker.entries.iter().position(|e| e.name == name));
	picker.navigated = row.is_some() && picker.completion.is_some();
	if let (Some(row), Some(completion)) = (row, picker.completion) {
		completion.select(doc, row, ListboxReveal::Nearest);
	}
	if std::mem::take(&mut picker.held) {
		crate::view::defer(doc, move |app| {
			if app.ui.focused() != Some(input) {
				return;
			}
			let Some(picker) = app.ui.state::<Listing>(input) else {
				return;
			};
			if let Some(row) = picker.tab_row(&app.ui, input) {
				apply(app, input, row);
			} else {
				app.ui.tab_focus(true);
			}
		});
	}
}

/// Shows remote listings that finished in the pickers waiting for them.
pub fn poll(app: &mut Tern) {
	let doc = &mut app.ui;
	for &picker in app.git.dialog.pickers.iter().chain(&app.prefs.git.pickers) {
		poll_picker(doc, picker);
	}
}

fn poll_picker(doc: &mut Document, Picker { input }: Picker) {
	let Some(pending) = doc
		.state_mut::<Listing>(input)
		.and_then(|p| p.pending.as_mut())
	else {
		return;
	};
	let (more, done) = pending.listing.drain();
	pending.listed.extend(more);
	if !done {
		return;
	}
	let mut picker = doc.take_state::<Listing>(input).expect("pending picker");
	let Pending { listing, listed } = picker.pending.take().expect("pending listing");
	let prefix = picker.asked.1.to_lowercase();
	let mut entries: Vec<_> = listed
		.into_iter()
		.filter(|e| {
			(e.dir || picker.kind == Kind::File) && e.name().to_lowercase().starts_with(&prefix)
		})
		.map(|e| Entry { name: e.name().to_owned(), dir: e.dir, repo: false, meta: None })
		.collect();
	entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
	entries.truncate(LIMIT);
	let here = listing.root().unwrap_or_else(|| {
		let (dir, _) = split(doc.input_value(input));
		expand(&dir, Some(Path::new("~"))).display().to_string()
	});
	arrive(doc, input, &mut picker, entries, &here, false, listing.error());
	doc.set_state(input, picker);
}

/// Settles only results from the live connection that issued the request.
pub(in crate::view) fn poll_remote(
	doc: &mut Document,
	picker: Picker,
	current: Option<&crate::daemon::client::Client>,
) {
	let Some(listing) = doc.state::<Listing>(picker.input) else {
		return;
	};
	if matches!(&listing.source, Source::Remote(client) if current.is_some_and(|c| client.same(c))) {
		return poll_picker(doc, picker);
	}

	let input = picker.input;
	doc.with_node_state(input, |doc, picker: &mut Listing| {
		picker.held = false;
		arrive(
			doc,
			input,
			picker,
			Vec::new(),
			"",
			false,
			Some(tr!("cli.session_hosts.the_host_is_not_connected").into_owned()),
		);
	});
	detach(doc, picker);
}

fn show_suggestions(doc: &mut Document, picker: &Listing, failed: bool) {
	if let Some(show) = picker.suggestions {
		let paths = if failed {
			Vec::new()
		} else {
			folder_labels(&picker.asked.0, &picker.entries)
		};
		show(doc, picker.root, &paths, failed);
	}
}

/// The popup retains its completion list across edits. Its listbox owns the
/// selected row and the input's active-descendant relation.
fn render(
	doc: &mut Document,
	input: NodeId,
	picker: &mut Listing,
	here: &str,
	repo: bool,
	prefix: &str,
	note: impl FnOnce() -> String,
) {
	// An exact file gets the preview space even when other names share
	// its prefix. Keep the directory listing for subsequent edits, but
	// detach the popup and its accessibility anchor like any empty list.
	let entries = picker.entries.as_slice();
	#[cfg(desktop)]
	let entries = if let Some(slots) = doc.state_mut::<Thumbnails>(input) {
		slots.0.clear();
		if entries
			.iter()
			.any(|entry| !entry.dir && entry.name == prefix)
		{
			picker.navigated = false;
			&[][..]
		} else {
			entries
		}
	} else {
		entries
	};
	let cut = prefix.chars().count();
	let rows: Vec<_> = entries
		.iter()
		.map(|entry| {
			let icon = if entry.repo {
				Icon::Branch
			} else {
				entry_icon(&entry.name, entry.dir, false)
			};
			ListboxRow {
				icon: Some(stencil_icons::IconSet::any(icon)),
				label: entry.name.clone(),
				marks: Some((0..cut).collect()),
				detail: if entry.repo {
					tr!("git.pathpick.repository").into_owned()
				} else {
					String::new()
				},
				revision: u64::from(entry.dir),
				..Default::default()
			}
		})
		.collect();
	if rows.is_empty()
		&& let Some(old) = picker.completion.take()
	{
		old.list().set_anchor(doc, None);
	}
	let label = tr!("git.pathpick.paths");
	let (mut popup, mut scroller) = (None, None);
	ui!(patch doc, picker.root => <div class:repo={repo} class:has={!rows.is_empty()}/>);
	ui!(retain doc, picker.root =>
		<div class="pp-pop">
			<div class="pp-here">{here}</div>
			<div ref={&mut scroller} class="pp-list">
				if rows.is_empty() {
					<Empty body={note()} size={EmptySize::Inline}
						skin={stencil_kit::EmptySkin { root: "pp-empty", ..Default::default() }}/>
				} else {
					<Completion ref={&mut popup} props={CompletionProps {
						class: "pp-completion",
						label: &label,
						rows: &rows,
						max_rows: LIMIT,
						pointer: CompletionPointer::KeepFocus,
						hover: CompletionHover::Ignore,
					}} on:action={move |doc, _, action| {
						if let ListboxAction::Activate(i, _) = *action {
							crate::view::defer(doc, move |app| apply(app, input, i));
						}
						true
					}}/>
				}
			</div>
		</div>
	);
	let Some(popup) = popup else { return };
	// The expression editor closes on blur. Touch capture must see its
	// suggestions as accessories before the completion handles PointerDown.
	if picker.on_change.is_none() && picker.suggestions.is_none() {
		doc.set_attr(popup, "data-preserve-focus", "");
	}
	let completion = *doc
		.component_state::<Completion>(popup)
		.expect("mounted path completions");
	completion.attach_anchor(doc, input);
	completion
		.list()
		.set_scroller(doc, scroller.expect("mounted path list"));
	completion.select(doc, 0, ListboxReveal::Nearest);
	for (i, row) in completion.list().shown_nodes(doc) {
		let entry = &picker.entries[i];
		ui!(patch doc, row => <div class="pp-item" class:dir={entry.dir} class:repo={entry.repo}/>);
		if entry.dir {
			ui!(retain doc, row => <Icon props={Icon::ChevR}/>);
		}
	}
	picker.completion = Some(completion);
	#[cfg(desktop)]
	if doc.state::<Thumbnails>(input).is_some() {
		let dir = expand(&picker.asked.0, Some(&crate::session::home_dir()));
		let mut slots = Vec::new();
		for (i, row) in completion.list().shown_nodes(doc) {
			let entry = &picker.entries[i];
			let path = dir.join(&entry.name);
			let media = !entry.dir
				&& stencil_filetype::FileType::from_path(&path)
					.is_some_and(stencil_av::thumbnail::supports);
			doc.toggle_class(row, "pp-media", media);
			if media && let Some(lead) = completion.lead_slot(doc, i) {
				slots.push(ThumbnailRow { lead, path, meta: entry.meta });
			}
		}
		doc.set_state(input, Thumbnails(slots));
		refresh_thumbnails(doc, input);
	}
}

#[cfg(desktop)]
struct ThumbnailRow {
	lead: NodeId,
	path: PathBuf,
	meta: Option<(i64, u64)>,
}

#[cfg(desktop)]
struct Thumbnails(Vec<ThumbnailRow>);

/// Opt a local file picker into image thumbnails. Only decode rows in view.
#[cfg(desktop)]
pub(in crate::view) fn thumbnails(doc: &mut Document, input: NodeId) {
	const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../../styles/path-thumbnails.css");
	let _ = doc.add_component_sheet("listbox", &SHEET);

	doc.set_state(input, Thumbnails(Vec::new()));
	doc.on(input, EventKind::Focus, move |doc, _| refresh_thumbnails(doc, input));
	doc.on(input, EventKind::Blur, move |doc, _| refresh_thumbnails(doc, input));
}

#[cfg(desktop)]
pub(in crate::view) fn refresh_thumbnails(doc: &mut Document, input: NodeId) {
	if doc.state::<Thumbnails>(input).is_none() {
		return;
	}
	doc.after_layout(input, move |doc| {
		doc.with_node_state(input, |doc, slots: &mut Thumbnails| {
			for ThumbnailRow { lead, path, meta } in &slots.0 {
				if !doc.contains(*lead) {
					continue;
				}
				let visible = doc.focused() == Some(input)
					&& doc
						.visible_part(*lead)
						.is_some_and(|[top, bottom]| bottom > top);
				crate::view::explorer::local_thumbnail(
					doc,
					*lead,
					visible.then_some(path.as_path()),
					*meta,
				);
			}
		});
	});
}

/// Re-lists the completions of the picker at `input` (after the host set
/// its text).
pub fn refresh(app: &mut Tern, input: NodeId) {
	let _span = tracing::trace_span!("git_path_complete").entered();
	let Some(mut picker) = app.ui.take_state::<Listing>(input) else {
		return;
	};
	fill(&mut app.ui, input, &mut picker);
	app.ui.set_state(input, picker);
}

/// The field changed: re-list and tell the host.
fn input(app: &mut Tern, node: NodeId) {
	refresh(app, node);
	let Some(on_change) = app
		.ui
		.state::<Listing>(node)
		.and_then(|p| p.on_change.clone())
	else {
		return;
	};
	let text = app.ui.input_value(node).to_owned();
	on_change(app, &text);
}

/// Replaces the name part with entry `i` and re-lists.
fn apply(app: &mut Tern, input: NodeId, i: usize) {
	let Some(picker) = app.ui.state::<Listing>(input) else {
		return;
	};
	let Some(entry) = picker.entries.get(i) else {
		return;
	};
	let text = complete(app.ui.input_value(input), entry);
	let on_change = picker.on_change.clone();
	app.ui.set_input_value(input, &text);
	app.ui.focus(input);
	refresh(app, input);
	if let Some(on_change) = on_change {
		on_change(app, &text);
	}
}

fn set_draft(doc: &mut Document, input: NodeId, text: &str) {
	doc.set_input_value(input, text);
	let end = text.chars().count();
	doc.select_input_range(input, end, end);
}

pub(in crate::view) fn choose_suggestion(app: &mut Tern, input: NodeId, text: &str) {
	if app.ui.state::<Listing>(input).is_some() {
		set_draft(&mut app.ui, input, text);
		refresh(app, input);
	}
}

/// ↑/↓ highlight; Tab completes a partial name or moved highlight (otherwise
/// moves focus on); Enter completes after navigating.
fn keydown(doc: &mut Document, ev: &mut Event) {
	let input = ev.current;
	let Some(picker) = doc.state::<Listing>(input) else {
		return;
	};
	let m = ev.mods;
	let plain = !m.primary && !m.secondary && !m.alt;
	let Some(completion) = picker.completion.filter(|_| !picker.entries.is_empty()) else {
		// An exact file has matches but no popup. Keep the page's arrow
		// navigation from moving focus away before Enter applies the path.
		if !picker.entries.is_empty() && matches!(ev.key, Some(Key::Up | Key::Down)) && plain {
			ev.stop();
			return;
		}
		// The rows are on their way. Tab waits for them and Enter for Tab; a
		// second Tab leaves a folder that does not answer.
		let hold = plain
			&& picker.waiting
			&& match ev.key {
				Some(Key::Tab) => {
					!m.shift && !picker.held && !split(doc.input_value(input)).1.is_empty()
				},
				Some(Key::Enter) => picker.held,
				_ => return,
			};
		doc.state_mut::<Listing>(input)
			.expect("mounted picker")
			.held = hold;
		if hold {
			ev.prevent();
			ev.stop();
		}
		return;
	};
	match ev.key {
		Some(Key::Down | Key::Up) => {
			let step = if ev.key == Some(Key::Down) { 1 } else { -1 };
			let sel = completion.step_to(doc, step);
			doc.state_mut::<Listing>(input)
				.expect("mounted picker")
				.navigated = true;
			completion.select(doc, sel, ListboxReveal::Nearest);
		},
		Some(Key::Tab) if plain && !m.shift => {
			let Some(row) = picker.tab_row(doc, input) else {
				return;
			};
			crate::view::defer(doc, move |app| apply(app, input, row));
		},
		Some(Key::Enter) if plain && picker.navigated => {
			let sel = completion.sel(doc);
			crate::view::defer(doc, move |app| apply(app, input, sel));
		},
		_ => return,
	}
	ev.prevent();
	ev.stop();
}

#[cfg(test)]
mod tests {
	use std::path::{Path, PathBuf};
	#[cfg(native)]
	use std::{cell::RefCell, rc::Rc, time::Duration};

	#[cfg(native)]
	use stencil_ui::{InputEvent, Key, Modifiers, NodeId};

	use super::{Entry, Kind, complete, completions, expand, list, split, suggest_folders, tilde};
	#[cfg(native)]
	use super::{Listing, LocalRead, Opts, Source, Tern, apply, input, mount};
	#[cfg(native)]
	use crate::{session::Session, settings::Settings};

	/// A directory tree under the temp dir, removed on drop.
	struct Tree(PathBuf);

	impl Tree {
		/// Creates `dirs` (with `repos` holding a `.git`) and `files`.
		fn new(tag: &str, dirs: &[&str], repos: &[&str], files: &[&str]) -> Self {
			let root = std::env::temp_dir().join(format!("git-pathpick-{tag}-{}", std::process::id()));
			let _ = std::fs::remove_dir_all(&root);
			for dir in dirs.iter().chain(repos) {
				std::fs::create_dir_all(root.join(dir)).unwrap();
			}
			for repo in repos {
				std::fs::create_dir_all(root.join(repo).join(".git")).unwrap();
			}
			for file in files {
				std::fs::write(root.join(file), b"x").unwrap();
			}
			Self(root)
		}
	}

	impl Drop for Tree {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	/// The names of `entries`.
	fn names(entries: &[Entry]) -> Vec<&str> {
		entries.iter().map(|e| e.name.as_str()).collect()
	}

	#[test]
	fn split_keeps_the_typed_directory_part() {
		assert_eq!(split(""), (String::from("~/"), String::new()));
		assert_eq!(split("~"), (String::from("~/"), String::new()));
		assert_eq!(split("~/wo"), (String::from("~/"), String::from("wo")));
		assert_eq!(split("/usr/lo"), (String::from("/usr/"), String::from("lo")));
		assert_eq!(split("/usr/"), (String::from("/usr/"), String::new()));
		assert_eq!(split("proj"), (String::new(), String::from("proj")));
	}

	#[test]
	fn folder_suggestions_keep_the_typed_directory_without_a_trailing_slash() {
		let tree = Tree::new(
			"suggest-folders",
			&[".config", "code/site", "code/stencil", "Downloads"],
			&[],
			&[],
		);
		let home = &tree.0;
		for (text, expected) in [
			("", &["~/code", "~/Downloads"][..]),
			("~", &["~/code", "~/Downloads"]),
			("d", &["~/Downloads"]),
			("~/.c", &["~/.config"]),
			("~/code/st", &["~/code/stencil"]),
			("code/", &["code/site", "code/stencil"]),
			("nowhere/x", &[]),
		] {
			assert_eq!(suggest_folders(text, home).as_slice(), expected, "{text:?}");
		}
	}

	#[test]
	fn expand_resolves_tilde_and_relative_paths_against_home() {
		let home = Path::new("/home/ada");
		assert_eq!(expand("~", Some(home)), home);
		assert_eq!(expand("", Some(home)), home);
		assert_eq!(expand("~/src/x", Some(home)), home.join("src/x"));
		assert_eq!(expand("src", Some(home)), home.join("src"));
		assert_eq!(expand("/tmp/a", Some(home)), Path::new("/tmp/a"));
		assert_eq!(tilde(&home.join("src"), Some(home)), "~/src");
		assert_eq!(tilde(home, Some(home)), "~");
		assert_eq!(tilde(Path::new("/tmp"), Some(home)), "/tmp");
	}

	#[test]
	fn remote_completion_preserves_absolute_and_home_relative_directories() {
		for (typed, expected) in [
			("/home/me/repo", "/home/me/repo"),
			("~/work/repo", "~/work/repo"),
			("work/repo", "~/work/repo"),
			("~/", "~"),
			("~/C:/repo", "~/C:/repo"),
			("/C:/repo", "/C:/repo"),
			(r"C:\work\repo", r"C:\work\repo"),
		] {
			let path = expand(typed, Some(Path::new("~")));
			assert_eq!(path.as_os_str(), expected);
		}
		let (dir, prefix) = split("work/re");
		assert_eq!(expand(&dir, Some(Path::new("~"))).as_os_str(), "~/work/");
		assert_eq!(prefix, "re");
	}

	#[test]
	fn lists_matching_directories_first_and_marks_repositories() {
		let tree = Tree::new("list", &["alpha", "Apps", "beta", ".hidden"], &["api"], &[
			"archive.txt",
			"b.txt",
		]);
		let dirs = list(&tree.0, "a", Kind::Dir);
		assert_eq!(
			names(&dirs),
			["alpha", "api", "Apps"],
			"case-insensitive, files excluded, sorted"
		);
		assert!(
			dirs
				.iter()
				.find(|e| e.name == "api")
				.is_some_and(|e| e.repo)
		);
		assert!(dirs.iter().all(|e| e.name == "api" || !e.repo));
		let files = list(&tree.0, "a", Kind::File);
		assert_eq!(
			names(&files),
			["alpha", "api", "Apps", "archive.txt"],
			"directories before files"
		);
		assert!(
			names(&list(&tree.0, "", Kind::Dir))
				.iter()
				.all(|n| !n.starts_with('.')),
			"dot entries hidden"
		);
		assert_eq!(names(&list(&tree.0, ".h", Kind::Dir)), [".hidden"], "shown when asked for");
		assert!(list(&tree.0.join("missing"), "", Kind::Dir).is_empty());
	}

	/// A mounted, focused local picker and what its host last heard.
	#[cfg(native)]
	struct Mounted {
		app:     Tern,
		wakes:   flume::Receiver<()>,
		field:   NodeId,
		changed: Rc<RefCell<String>>,
	}

	#[cfg(native)]
	impl Mounted {
		fn new(tree: &Tree, value: &str) -> Self {
			let mut app = Tern::new(Session::new(Settings::default(), tree.0.clone(), true));
			let (tx, wakes) = flume::bounded(1);
			app.ui.set_work_wake(stencil_thread::Wake::Channel(tx));
			let changed = Rc::new(RefCell::new(String::new()));
			let observed = Rc::clone(&changed);
			let parent = app.ui.body();
			let field = mount(&mut app, parent, &Opts {
				value,
				placeholder: "",
				kind: Kind::Dir,
				inline: true,
				source: Source::Local,
				on_change: Rc::new(move |_, text| text.clone_into(&mut observed.borrow_mut())),
			})
			.input;
			app.ui.focus(field);
			assert_eq!(app.ui.focused(), Some(field));
			Self { app, wakes, field, changed }
		}

		/// Replaces the text as typing does; its listing has not arrived.
		fn type_text(&mut self, text: &str) {
			self.app.ui.set_input_value(self.field, text);
			input(&mut self.app, self.field);
		}

		/// Delivers the listing under way, and those it leads to.
		fn settle(&mut self) {
			let deadline = std::time::Instant::now() + Duration::from_secs(5);
			while self.app.ui.state::<LocalRead>(self.field).is_some() {
				self.wakes.recv_deadline(deadline).expect("local listing");
				self.app.poll();
			}
		}

		fn press(&mut self, key: Key) {
			self.app.ui.handle_input(InputEvent::KeyDown {
				key,
				mods: Modifiers::default(),
				repeat: false,
				physical: Default::default(),
			});
			self.app.drain_deferred();
		}
	}

	#[cfg(desktop)]
	impl Mounted {
		fn background(dir: &Path) -> Self {
			use crate::view::prefs;

			let mut app = Tern::new(Session::new(Settings::default(), dir.to_owned(), true));
			let (tx, wakes) = flume::bounded(1);
			app.wakes
				.bus
				.set_wake(stencil_thread::Wake::Channel(tx.clone()));
			app.ui.set_work_wake(stencil_thread::Wake::Channel(tx));
			app.ui.set_viewport(1280.0, 800.0, 1.0);
			prefs::open(&mut app, Some(prefs::Page::Appearance));
			app.render();
			app.drain_deferred();
			let field = app.prefs.git.pickers.last().unwrap().input;
			app.ui.update(1000.0);
			app.ui.focus(field);
			app.ui
				.scroll_into_view(field, stencil_ui::ScrollBlock::Center);
			Self { app, wakes, field, changed: Rc::default() }
		}

		fn wait_until(&mut self, ready: impl Fn(&Tern) -> bool) {
			let deadline = std::time::Instant::now() + Duration::from_secs(5);
			loop {
				self.app.poll();
				self.app.ui.dispatch_pending();
				self.app.ui.begin_layout_batch();
				self.app.ui.update(2000.0);
				self.app.ui.finish_layout(|_| {});
				self.app.drain_deferred();
				if ready(&self.app) {
					return;
				}
				self
					.wakes
					.recv_deadline(deadline)
					.expect("background picker ready");
			}
		}
	}

	#[cfg(desktop)]
	#[test]
	fn an_exact_picture_closes_completions_and_enter_applies_the_draft() {
		use crate::settings::BackgroundSource;

		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("wallpaper");
		let other = dir.path().join("wallpaper-copy.png");
		let pixels = [stencil_color::Rgba8::new(9, 8, 7, 255)];
		stencil_image::encode_png(1, 1, &pixels, std::fs::File::create(&file).unwrap()).unwrap();
		std::fs::copy(&file, &other).unwrap();
		let mut m = Mounted::background(dir.path());
		m.type_text(&format!("{}/wall", dir.path().display()));
		m.settle();
		assert!(m.app.ui.attr(m.field, "aria-activedescendant").is_some());
		m.type_text(other.to_str().unwrap());
		assert!(m.app.ui.attr(m.field, "aria-controls").is_none());
		m.app.drain_deferred();
		// Change the path before the queued result can be delivered. The
		// old image may paint in the list, never as the current draft.
		m.type_text(&format!("{}/wall", dir.path().display()));
		m.settle();
		m.wait_until(|app| !app.ui.query_all(".pp-media .has-thumb").unwrap().is_empty());
		assert!(
			m.app
				.ui
				.query_all(".tn-bg-preview.has-thumb")
				.unwrap()
				.is_empty()
		);
		m.type_text(file.to_str().unwrap());
		m.settle();
		m.wait_until(|app| {
			!app
				.ui
				.query_all(".tn-bg-preview.has-thumb")
				.unwrap()
				.is_empty()
		});
		assert!(m.app.session.settings.background.source.is_none());
		assert!(m.app.ui.attr(m.field, "aria-controls").is_none());
		assert!(m.app.ui.attr(m.field, "aria-activedescendant").is_none());
		assert!(
			m.app
				.ui
				.query_all(".tn-bg-picker .pp.has")
				.unwrap()
				.is_empty()
		);
		m.press(Key::Down);
		assert_eq!(m.app.ui.focused(), Some(m.field));
		m.press(Key::Enter);
		m.wait_until(|app| app.session.settings.background.source.is_some());
		assert_eq!(
			m.app.session.settings.background.source,
			Some(BackgroundSource::File(file.to_str().unwrap().to_owned()))
		);
	}

	#[cfg(desktop)]
	#[test]
	fn scrolling_settings_reveals_thumbnails_and_blurring_releases_them() {
		let dir = tempfile::tempdir().unwrap();
		for i in 0..4 {
			std::fs::copy("goldens/fixtures/files/photo.jpg", dir.path().join(format!("{i}.jpg")))
				.unwrap();
		}
		let mut m = Mounted::background(dir.path());
		m.app
			.ui
			.scroll_into_view(m.field, stencil_ui::ScrollBlock::End);
		m.type_text(&format!("{}/", dir.path().display()));
		m.settle();
		m.app.ui.update(2000.0);
		let lead = m
			.app
			.ui
			.state::<Listing>(m.field)
			.unwrap()
			.completion
			.unwrap()
			.row(&m.app.ui, 3)
			.unwrap()
			.lead;
		assert!(!m.app.ui.has_class(lead, "has-thumb"));
		m.app
			.ui
			.scroll_into_view(m.field, stencil_ui::ScrollBlock::Start);
		m.wait_until(|app| app.ui.has_class(lead, "has-thumb"));
		m.app.ui.blur();
		m.wait_until(|app| !app.ui.has_class(lead, "has-thumb"));
	}

	#[cfg(native)]
	#[test]
	fn a_local_picker_completes_only_the_latest_directory() {
		let tree = Tree::new("picker", &["old/other", "new/current"], &[], &[]);
		let root = tree.0.display();
		let mut m = Mounted::new(&tree, &format!("{root}/old/"));
		m.type_text(&format!("{root}/new/c"));
		m.settle();
		let listing = m.app.ui.state::<Listing>(m.field).unwrap();
		assert_eq!(names(&listing.entries), ["current"]);
		apply(&mut m.app, m.field, 0);
		assert_eq!(*m.changed.borrow(), format!("{root}/new/current/"));
	}

	#[cfg(native)]
	#[test]
	fn tab_right_after_typing_completes_once_the_folder_is_read() {
		let tree = Tree::new("held-tab", &["work/stencil"], &[], &[]);
		let root = tree.0.display();
		let mut m = Mounted::new(&tree, "/");
		m.type_text(&format!("{root}/work/st"));
		m.press(Key::Tab);
		assert_eq!(m.app.ui.focused(), Some(m.field), "Tab waits in the field");
		m.settle();
		assert_eq!(*m.changed.borrow(), format!("{root}/work/stencil/"));
	}

	#[cfg(native)]
	#[test]
	fn typing_on_in_a_listed_folder_completes_without_waiting() {
		let tree = Tree::new("narrow", &["alpha", "beta"], &[], &[]);
		let root = tree.0.display();
		let mut m = Mounted::new(&tree, &format!("{root}/"));
		m.settle();
		m.type_text(&format!("{root}/B"));
		assert!(m.app.ui.state::<LocalRead>(m.field).is_some(), "still reading");
		m.press(Key::Tab);
		assert_eq!(*m.changed.borrow(), format!("{root}/beta/"));
	}

	#[cfg(native)]
	#[test]
	fn a_listing_that_arrives_keeps_the_row_the_user_moved_to() {
		let tree = Tree::new("moved", &["aa", "ab", "ac"], &[], &[]);
		let root = tree.0.display();
		let mut m = Mounted::new(&tree, &format!("{root}/"));
		m.settle();
		m.type_text(&format!("{root}/a"));
		m.press(Key::Down);
		m.settle();
		m.press(Key::Enter);
		assert_eq!(*m.changed.borrow(), format!("{root}/ab/"));
	}

	#[test]
	fn completion_descends_through_typed_paths() {
		let tree = Tree::new(
			"complete",
			&["work/stencil/crates", "work/scratch", "music"],
			&["work/tools"],
			&[],
		);
		let root = tree.0.display().to_string();
		let typed = format!("{root}/wo");
		let found = completions(&typed, Kind::Dir, None);
		assert_eq!(names(&found), ["work"]);
		let next = complete(&typed, &found[0]);
		assert_eq!(next, format!("{root}/work/"));
		let found = completions(&next, Kind::Dir, None);
		assert_eq!(names(&found), ["scratch", "stencil", "tools"]);
		assert!(found[2].repo);
		let home = tree.0.clone();
		let found = completions("~/mu", Kind::Dir, Some(&home));
		assert_eq!(complete("~/mu", &found[0]), "~/music/", "keeps the tilde form");
		let file = Entry { name: String::from("a.patch"), dir: false, repo: false, meta: None };
		assert_eq!(complete("~/x/a.p", &file), "~/x/a.patch", "files get no slash");
	}
}
