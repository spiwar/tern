//! Virtualized file lists for commits, ranges and the working tree.
//!
//! They serve a commit's, a range's (the git block's inspector), and the
//! working tree's unstaged and staged changes (the inspector or the Changes
//! tab, [`super`]), flat (dim directory + name) or as a folder tree
//! (single-child folder chains compacted, folders collapsible).
//!
//! A list is a uniform virtual container inside its sheet's scroller: the
//! engine mounts the row slots in (and near) the scroller's viewport, and
//! the mounted rows re-fill when the items or the marks (the open file,
//! checked paths, the keyboard cursor) change.
//!
//! Each list is one Tab stop (its host) with a keyboard cursor (`.focus`
//! row, kept in the model so it survives the virtualized refill): ↑/↓ (J/K)
//! move it, Home/End and PgUp/PgDn jump, ⏎ opens the file (a folder
//! toggles; ←/→ close/open it), Space checks an unstaged file (opens
//! elsewhere), S / U stage / unstage a working-tree row, ⌦/⌫ asks to
//! discard an unstaged one. The row buttons are pointer shortcuts for
//! these, out of the Tab order.
//!
//! Rows pick together as other lists' do ([`SelectMode`]): ⇧-click picks
//! the range from the last row clicked (the open file's at first),
//! ⌘-click (Ctrl-click) adds or removes a row, ⇧↑/⇧↓ extend, ⌘A picks
//! every row and Esc drops the picks. A picked row's actions (its buttons
//! and check, S / U / ⌦ / Space / V, its menu) act on every picked file.

use std::{borrow::Cow, collections::BTreeMap, path::Path, rc::Rc};

use stencil_diff::patch::Diffstat;
use stencil_git::{
	merge::ConflictSide,
	model::{Change, DiffRequest, FileChange, Oid, Scope, WorkingFile},
	ops::Op,
	repo::{OpenMode, RepoSession},
	repos::Place,
	settings::FileListMode,
};
use stencil_hash::HashSet;
use stencil_i18n::tr;
use stencil_kit::{
	Segmented, SegmentedAction, SelectMode, Selection, TreeDriver, TreeNav, TreeNavAction,
	TreeNavRow, TreeNodes, TreeSelectMode,
};
use stencil_ui::{
	Document, Event, EventKind, Items, Key, Modifiers, NodeId, PointerButton, ScrollBlock, Tag,
	css::Property as P, ui,
};
use tern_icons::Icon;

use super::Panel;
use crate::{
	session::git::annotations::{Annotations, Source, Tone},
	view::{
		Tern,
		git::{
			self, Origin, fmt,
			fold::{Keys, Probe},
			menus::{self, FileScope},
			patch_view::{self, Zeros},
		},
		touch::{self, Haptic},
	},
};

/// Row height (px); matches `.ki-row` in git-inspector.css.
pub const ROW: f32 = 24.0;
/// A phone's two-line file row (px): the name over its directory
/// (`.kp-row` in git-phone.css).
const PHONE_ROW: f32 = 56.0;
/// A phone's one-line tree row (px): folders, and files under them.
const PHONE_TREE_ROW: f32 = 48.0;
/// Indent per tree level (px).
const INDENT: f32 = 14.0;

/// The row stride in window px: compact on desktop, a finger's on the
/// phone. The inspector and Files both carry --tn-zoom; querying layout
/// for each list would flush the document on every refresh.
fn stride(app: &Tern) -> f32 {
	let height = if !crate::view::phone::on(app) {
		ROW
	} else if app.session.settings.git.path_tree {
		PHONE_TREE_ROW
	} else {
		PHONE_ROW
	};
	height * crate::view::zoom::factor(app)
}

/// Which sheet lists are in: a git block's inspector (a commit, a range or
/// a working tree) or the Files pane's Changes tab (the working tree).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sheet {
	/// Git block `id`'s inspector.
	Block(u64),
	/// The Changes tab.
	Changes,
}

impl Sheet {
	/// The repository the sheet shows: the block's, or a linked
	/// worktree's whose working tree the block's inspector shows.
	pub(in crate::view::git) fn root(self, app: &Tern) -> Option<Place> {
		self.panel(app)?.root.clone()
	}

	/// The repository its actions concern, and the block they come from
	/// (none for a linked worktree's: the block shows another repository).
	pub(in crate::view::git) fn origin(self, app: &Tern) -> Option<Origin> {
		let root = self.root(app)?;
		match self {
			Self::Block(id) if git::root(app, id).as_ref() == Some(&root) => {
				Some(Origin { root, block: Some(id) })
			},
			Self::Block(_) | Self::Changes => Some(Origin::repo(root)),
		}
	}

	/// The repository it shows, once open.
	pub(in crate::view::git) fn repo(self, app: &Tern) -> Option<&RepoSession> {
		let root = self.root(app)?;
		app.session.repos.get(&root)
	}

	/// Its mounted parts.
	pub(in crate::view::git) fn panel(self, app: &Tern) -> Option<&Panel> {
		match self {
			Self::Block(id) => git::view(app, id).map(|v| &v.inspector.panel),
			Self::Changes => Some(&app.git.changes.panel),
		}
	}

	/// Its mounted parts, mutably.
	pub(in crate::view::git) fn panel_mut(self, app: &mut Tern) -> Option<&mut Panel> {
		match self {
			Self::Block(id) => git::view_mut(app, id).map(|v| &mut v.inspector.panel),
			Self::Changes => Some(&mut app.git.changes.panel),
		}
	}

	/// Its lists.
	fn lists(self, app: &Tern) -> Option<&Lists> {
		self.panel(app).map(|p| &p.lists)
	}

	/// Its lists, mutably.
	fn lists_mut(self, app: &mut Tern) -> Option<&mut Lists> {
		self.panel_mut(app).map(|p| &mut p.lists)
	}
}

/// A sheet's mounted lists and the folders collapsed in them.
#[derive(Default)]
pub struct Lists {
	/// The scroller the lists are in.
	pub scroll: NodeId,
	/// The lists, top to bottom.
	all:        Vec<List>,
	/// Collapsed folder keys (list prefix + folder path).
	closed:     Keys,
	/// What the lists held before the sheet last rebuilt.
	kept:       Vec<Kept>,
	/// The phone's filter: only paths containing it show (any case).
	pub filter: String,
}

impl Lists {
	/// Forgets the mounted lists (the sheet is rebuilding), keeping their
	/// cursors and picks for the lists that replace them.
	pub fn clear(&mut self) {
		self.kept = self
			.all
			.drain(..)
			.map(|l| Kept { kind: l.kind, cursor: l.cursor, picked: l.picked })
			.collect();
	}

	/// The list showing `kind`.
	fn of(&self, kind: &ListKind) -> Option<&List> {
		self.all.iter().find(|l| l.kind == *kind)
	}

	/// The list showing `kind`, mutably.
	fn of_mut(&mut self, kind: &ListKind) -> Option<&mut List> {
		self.all.iter_mut().find(|l| l.kind == *kind)
	}
}

/// What a list hands over to the list of its kind that replaces it when
/// its sheet rebuilds.
struct Kept {
	/// What it showed.
	kind:   ListKind,
	/// Its keyboard cursor's row.
	cursor: Option<usize>,
	/// Its picked rows.
	picked: Selection<String>,
}

/// What a list shows (decides clicks, menus, row actions).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ListKind {
	/// A commit's files.
	Commit(Oid),
	/// A contiguous range's combined files.
	Range {
		/// Oldest commit.
		oldest: Oid,
		/// Newest commit.
		newest: Oid,
	},
	/// A non-contiguous batch of selected commits (newest first); each file
	/// opens in the newest selected commit that modified it.
	Batch(Vec<Oid>),
	/// Unstaged working-tree changes.
	Unstaged,
	/// Unmerged conflicted files (desktop conflict section).
	Conflicted,
	/// Staged changes (resolved files during a conflict).
	Staged,
	/// A branch's changes since its merge base (a review's,
	/// [`Scope::Compare`]).
	Compare {
		/// The merge base.
		base: Oid,
		/// The branch's tip.
		tip:  Oid,
	},
}

impl ListKind {
	/// The list of files whose diffs open in `scope`.
	pub fn of(scope: &Scope) -> Self {
		match scope {
			Scope::Commit(id) => Self::Commit(id.clone()),
			Scope::Range { oldest, newest } => {
				Self::Range { oldest: oldest.clone(), newest: newest.clone() }
			},
			Scope::Staged => Self::Staged,
			Scope::Unstaged => Self::Unstaged,
			Scope::Compare { base, tip } => Self::Compare { base: base.clone(), tip: tip.clone() },
		}
	}

	/// The diff scope shared by every row in this list (`None` for a
	/// non-contiguous batch, where each file opens in its own commit).
	pub(super) fn scope(&self) -> Option<Scope> {
		Some(match self {
			Self::Commit(id) => Scope::Commit(id.clone()),
			Self::Range { oldest, newest } => {
				Scope::Range { oldest: oldest.clone(), newest: newest.clone() }
			},
			Self::Batch(_) => return None,
			Self::Unstaged | Self::Conflicted => Scope::Unstaged,
			Self::Staged => Scope::Staged,
			Self::Compare { base, tip } => Scope::Compare { base: base.clone(), tip: tip.clone() },
		})
	}

	/// The diff scope a specific file entry opens in.
	fn entry_scope(&self, entry: &Entry) -> Option<Scope> {
		match self {
			Self::Batch(_) => entry.commit.clone().map(Scope::Commit),
			_ => self.scope(),
		}
	}

	/// The context menu's scope.
	const fn menu(&self) -> FileScope {
		match self {
			Self::Commit(_) | Self::Range { .. } | Self::Batch(_) | Self::Compare { .. } => {
				FileScope::Committed
			},
			Self::Unstaged | Self::Conflicted => FileScope::Unstaged,
			Self::Staged => FileScope::Staged,
		}
	}

	/// Folder-key prefix (collapsed folders are remembered per list kind).
	const fn prefix(&self) -> &'static str {
		match self {
			Self::Commit(_) | Self::Range { .. } | Self::Batch(_) | Self::Compare { .. } => "c:",
			Self::Unstaged => "u:",
			Self::Conflicted => "x:",
			Self::Staged => "s:",
		}
	}

	/// Working-tree list.
	const fn wip(&self) -> bool {
		matches!(self, Self::Unstaged | Self::Conflicted | Self::Staged)
	}
}

/// One file of a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
	/// Path.
	pub path:     String,
	/// Rename / copy source.
	pub old_path: Option<String>,
	/// How it changed (`None`: unchanged, shown by "All files").
	pub change:   Option<Change>,
	/// Added lines.
	pub adds:     u32,
	/// Deleted lines.
	pub dels:     u32,
	/// Binary file.
	pub binary:   bool,
	/// Line stats are known (commits and ranges).
	pub stats:    bool,
	/// Specific commit to diff this file in (used by [`ListKind::Batch`]).
	pub commit:   Option<Oid>,
}

impl Entry {
	/// A committed change.
	pub fn committed(f: &FileChange) -> Self {
		Self {
			path:     f.path.clone(),
			old_path: f.old_path.clone(),
			change:   Some(f.change),
			adds:     f.adds,
			dels:     f.dels,
			binary:   f.binary,
			stats:    true,
			commit:   None,
		}
	}

	/// A file of the commit's tree that did not change.
	pub fn unchanged(path: &str) -> Self {
		Self {
			path:     path.to_owned(),
			old_path: None,
			change:   None,
			adds:     0,
			dels:     0,
			binary:   false,
			stats:    false,
			commit:   None,
		}
	}

	/// One side of a working-tree file with that side's line counts, when
	/// git reported them (not for untracked or binary files).
	pub fn working(f: &WorkingFile, change: Change, stat: Option<(u32, u32)>) -> Self {
		Self {
			path:     f.path.clone(),
			old_path: f
				.old_path
				.clone()
				.filter(|_| matches!(change, Change::Renamed | Change::Copied)),
			change:   Some(change),
			adds:     stat.map_or_default(|(a, _)| a),
			dels:     stat.map_or_default(|(_, d)| d),
			binary:   false,
			stats:    stat.is_some(),
			commit:   None,
		}
	}
}

/// One list row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
	/// A folder (tree mode).
	Folder {
		/// Collapse key (list prefix + folder path).
		key:    String,
		/// Folder path (no trailing `/`).
		path:   String,
		/// Label: the folder name, or a compacted chain `a/b/c`.
		label:  String,
		/// Nesting depth.
		depth:  u16,
		/// Collapsed.
		closed: bool,
		/// Files under it.
		count:  usize,
	},
	/// A file: its entry index and depth.
	File {
		/// Index into the list's entries.
		entry: usize,
		/// Nesting depth (0 in path mode).
		depth: u16,
	},
}

impl Item {
	/// The row's key among its list's picks: a file's path, a folder's
	/// with a trailing `/` (no file's ends so).
	fn key<'a>(&'a self, entries: &'a [Entry]) -> Cow<'a, str> {
		match self {
			Self::File { entry, .. } => Cow::Borrowed(&entries[*entry].path),
			Self::Folder { path, .. } => Cow::Owned(format!("{path}/")),
		}
	}

	/// The paths of the files the row stands for: a file's own, a folder's
	/// files under it.
	fn paths(&self, entries: &[Entry]) -> Vec<String> {
		match self {
			Self::File { entry, .. } => vec![entries[*entry].path.clone()],
			Self::Folder { path, .. } => under(entries, path),
		}
	}
}

/// A directory while building the tree.
#[derive(Default)]
struct Dir<'a> {
	/// Subfolders by name.
	dirs:  BTreeMap<&'a str, Self>,
	/// File entries directly inside, with their names.
	files: Vec<(&'a str, usize)>,
	/// Files under it (recursively).
	count: usize,
}

/// The rows of `entries`: in path order when flat, else a folder tree.
///
/// The tree has folders first, each level sorted by name, single-child
/// folder chains compacted, and the folders in `closed` (keys
/// `prefix + path`) hiding their contents.
pub fn flatten(
	entries: &[Entry],
	tree: bool,
	prefix: &str,
	closed: &Keys,
	filter: &str,
) -> Vec<Item> {
	let mode = if tree {
		FileListMode::Tree
	} else {
		FileListMode::Path
	};
	flatten_with(entries, mode, false, prefix, closed, filter)
}

/// Allocation-free case-insensitive comparison for sorting file basenames.
fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
	if a.is_ascii() && b.is_ascii() {
		return a
			.as_bytes()
			.iter()
			.map(u8::to_ascii_lowercase)
			.cmp(b.as_bytes().iter().map(u8::to_ascii_lowercase));
	}
	a.chars()
		.flat_map(char::to_lowercase)
		.cmp(b.chars().flat_map(char::to_lowercase))
}

/// Like [`flatten`], supporting [`FileListMode`] (`Path` / `FullPath` / `Tree`)
/// and optional `sort_by_name` ordering (by file basename, then full path).
pub fn flatten_with(
	entries: &[Entry],
	mode: FileListMode,
	sort_by_name: bool,
	prefix: &str,
	closed: &Keys,
	filter: &str,
) -> Vec<Item> {
	let filter = filter.trim().to_lowercase();
	let shows = |e: &Entry| filter.is_empty() || e.path.to_lowercase().contains(&filter);
	if mode != FileListMode::Tree {
		let mut order: Vec<usize> = (0..entries.len()).filter(|&i| shows(&entries[i])).collect();
		if sort_by_name {
			order.sort_by(|&a, &b| {
				let na = fmt::split_path(&entries[a].path).1;
				let nb = fmt::split_path(&entries[b].path).1;
				cmp_ignore_case(na, nb).then_with(|| entries[a].path.cmp(&entries[b].path))
			});
		} else {
			order.sort_by(|&a, &b| entries[a].path.cmp(&entries[b].path));
		}
		return order
			.into_iter()
			.map(|entry| Item::File { entry, depth: 0 })
			.collect();
	}
	let mut root = Dir::default();
	for (i, e) in entries.iter().enumerate().filter(|(_, e)| shows(e)) {
		let mut dir = &mut root;
		dir.count += 1;
		let mut parts = e.path.split('/').peekable();
		while let Some(part) = parts.next() {
			if parts.peek().is_none() {
				dir.files.push((part, i));
			} else {
				dir = dir.dirs.entry(part).or_default();
				dir.count += 1;
			}
		}
	}
	let mut out = Vec::with_capacity(entries.len());
	emit(&root, "", 0, prefix, &mut closed.probe(), &mut out);
	out
}

/// Counts `(matched, total)` files in `entries` against `filter`.
#[must_use]
pub fn filter_count(entries: &[Entry], filter: &str) -> (usize, usize) {
	let q = filter.trim().to_lowercase();
	if q.is_empty() {
		return (entries.len(), entries.len());
	}
	let matched = entries
		.iter()
		.filter(|e| e.path.to_lowercase().contains(&q))
		.count();
	(matched, entries.len())
}

/// Returns the currently multi-picked file paths for `kind` in `sheet` (empty
/// when fewer than 2 rows are picked).
pub(super) fn picked_paths(app: &Tern, sheet: Sheet, kind: &ListKind) -> Vec<String> {
	sheet
		.lists(app)
		.and_then(|l| l.of(kind))
		.map_or_default(List::picked_paths)
}

/// Appends `dir`'s rows (see [`flatten`]); `path` is its folder path with
/// a trailing `/` (empty at the root).
fn emit(
	dir: &Dir<'_>,
	path: &str,
	depth: u16,
	prefix: &str,
	closed: &mut Probe<'_>,
	out: &mut Vec<Item>,
) {
	for (name, sub) in &dir.dirs {
		let mut label = (*name).to_owned();
		let mut sub = sub;
		while sub.files.is_empty() && sub.dirs.len() == 1 {
			let (next, deeper) = sub.dirs.iter().next().expect("one subfolder");
			label.push('/');
			label.push_str(next);
			sub = deeper;
		}
		let full = format!("{path}{label}");
		let is_closed = closed.is_closed(&[prefix, path, &label]);
		out.push(Item::Folder {
			key: closed.key().to_owned(),
			path: full.clone(),
			label,
			depth,
			closed: is_closed,
			count: sub.count,
		});
		if !is_closed {
			emit(sub, &format!("{full}/"), depth + 1, prefix, closed, out);
		}
	}
	let mut files = dir.files.clone();
	files.sort_unstable();
	out.extend(
		files
			.into_iter()
			.map(|(_, entry)| Item::File { entry, depth }),
	);
}

/// `3 modified · 1 added` style counts per change kind, most common first
/// (ties in [`Change`] order); unchanged entries are not counted.
pub fn counts(entries: &[Entry]) -> Vec<(Change, usize)> {
	let order = [
		Change::Modified,
		Change::Added,
		Change::Deleted,
		Change::Renamed,
		Change::Copied,
		Change::TypeChanged,
		Change::Conflicted,
		Change::Untracked,
	];
	let mut out: Vec<(Change, usize)> = order
		.iter()
		.map(|&c| (c, entries.iter().filter(|e| e.change == Some(c)).count()))
		.filter(|&(_, n)| n > 0)
		.collect();
	out.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
	out
}

/// What decorates rows beyond their items: the open file and the checked
/// paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Marks {
	/// Path of the open file when it belongs to this list.
	active:  Option<String>,
	/// Checked paths (unstaged list).
	checked: Vec<String>,
	/// The keyboard cursor's row.
	cursor:  Option<usize>,
	/// Paths marked reviewed (a review's list).
	read:    Vec<String>,
	/// Comments per path (a review's list).
	notes:   Vec<(String, usize)>,
	/// The picked rows while several are ([`List::picks`]).
	picks:   Vec<usize>,
}

/// A mounted list.
pub struct List {
	/// What it shows.
	pub kind: ListKind,
	/// The virtual container the row slots mount into.
	host:     NodeId,
	/// Its files.
	entries:  Rc<Vec<Entry>>,
	/// Its rows.
	items:    Rc<Vec<Item>>,
	/// Marks the mounted rows show (`None`: they re-fill).
	marks:    Option<Rc<Marks>>,
	/// The keyboard cursor's row.
	cursor:   Option<usize>,
	/// The picked rows by key ([`Item::key`]), so the picks survive folders
	/// closing and the sheet rebuilding.
	picked:   Selection<String>,
	/// The picked rows' indices, ascending, while several are (their
	/// actions then act on them all); empty otherwise.
	picks:    Vec<usize>,
}

impl List {
	/// Every row's key, in order.
	fn keys(&self) -> Vec<String> {
		self
			.items
			.iter()
			.map(|item| item.key(&self.entries).into_owned())
			.collect()
	}

	/// Re-finds the picked rows after the rows or the picks changed,
	/// dropping the picks no row shows any more (in a folder closed since,
	/// or gone).
	fn repick(&mut self) {
		self.picks.clear();
		if self.picked.len() < 2 {
			return;
		}
		let (items, entries) = (&self.items, &self.entries);
		self
			.picks
			.extend((0..items.len()).filter(|&at| self.picked.contains(&*items[at].key(entries))));
		if self.picks.len() < self.picked.len() {
			let shown: HashSet<Cow<'_, str>> = self
				.picks
				.iter()
				.map(|&at| items[at].key(entries))
				.collect();
			self.picked.retain(|key| shown.contains(key.as_str()));
		}
		if self.picks.len() < 2 {
			self.picks.clear();
		}
	}

	/// Whether row `at` is among several picked.
	fn in_picks(&self, at: usize) -> bool {
		self.picks.binary_search(&at).is_ok()
	}

	/// The files of the picked rows (a folder's: those under it), sorted.
	fn picked_paths(&self) -> Vec<String> {
		let mut paths: Vec<String> = self
			.picks
			.iter()
			.flat_map(|&at| self.items[at].paths(&self.entries))
			.collect();
		paths.sort_unstable();
		paths.dedup();
		paths
	}
}

/// A retained host may switch repository or revision while showing the
/// same relative path. A gesture belongs to the original source only.
#[derive(PartialEq, Eq, Hash)]
struct ListSource {
	sheet: Sheet,
	kind:  ListKind,
	root:  Option<Place>,
}

/// Snapshot kept on a list's host element so synchronous virtual-item mounts
/// and key handlers can read list metadata on `&mut Document`.
#[derive(Clone)]
struct SlotData {
	source:       Rc<ListSource>,
	entries:      Rc<Vec<Entry>>,
	items:        Rc<Vec<Item>>,
	marks:        Rc<Marks>,
	annotations:  Option<Annotations>,
	badge_source: Option<Rc<Source>>,
	tree:         bool,
	full_path:    bool,
	phone:        bool,
	review_id:    Option<u64>,
}

impl SlotData {
	fn badges<'a>(&'a self, entry: &'a Entry) -> impl Iterator<Item = (&'a str, &'a str, Tone)> {
		entry
			.change
			.and(self.annotations.as_ref())
			.into_iter()
			.flat_map(move |annotations| {
				annotations.badges(&entry.path, self.badge_source.as_deref().map(Source::borrowed))
			})
	}
}

/// Linked worktrees and the standalone Files pane do not show a block's badges.
fn annotations(app: &Tern, sheet: Sheet) -> Option<Annotations> {
	let Sheet::Block(id) = sheet else {
		return None;
	};
	let root = sheet.panel(app)?.root.as_ref()?;
	let pane = app.session.pane(id)?;
	let block = pane.git()?;
	(root.host == crate::session::hosts::host_of(id)
		&& root.root == block.root
		&& !pane.git_annotations.is_empty())
	.then(|| pane.git_annotations.clone())
}

fn badge_source<'a>(app: &'a Tern, sheet: Sheet, scope: &'a Scope) -> Option<Source<&'a str>> {
	let Sheet::Block(id) = sheet else {
		return None;
	};
	git::annotation_scope(app, id, scope)
}

fn review_id(app: &Tern, sheet: Sheet) -> Option<u64> {
	match sheet {
		Sheet::Block(id) if git::review::is(app, id) => Some(id),
		_ => None,
	}
}

/// Configures `host` (`<div class="ki-list">`) as a virtual list of
/// `entries` and registers it with `sheet` (rows mount as the engine settles
/// its window).
pub fn mount(app: &mut Tern, sheet: Sheet, host: NodeId, kind: ListKind, entries: Vec<Entry>) {
	let mode = app.session.settings.git.file_list_mode();
	let tree = mode == FileListMode::Tree;
	let full_path = mode == FileListMode::FullPath;
	let sort_by_name = app.session.settings.git.file_sort_by_name;
	let stride = stride(app);
	let phone = crate::view::phone::on(app);
	let rev = review_id(app, sheet);
	let annotations = annotations(app, sheet);
	let badge_source = annotations.as_ref().and_then(|_| {
		let scope = kind.scope()?;
		badge_source(app, sheet, &scope).map(|source| Rc::new(source.map(str::to_owned)))
	});
	let Some(lists) = sheet.lists(app) else {
		return;
	};
	let items =
		flatten_with(&entries, mode, sort_by_name, kind.prefix(), &lists.closed, &lists.filter);
	let label = match kind {
		ListKind::Unstaged => tr!("git.changes_files.unstaged_files"),
		ListKind::Conflicted => tr!("git.merge.conflicted_files"),
		ListKind::Staged => tr!("git.changes_files.staged_files"),
		ListKind::Commit(_)
		| ListKind::Range { .. }
		| ListKind::Batch(_)
		| ListKind::Compare { .. } => {
			tr!("git.changes_files.changed_files")
		},
	};
	app.ui.add_class(host, "ki-list");
	app.ui.toggle_class(host, "tree", tree);
	app.ui.set_attr(host, "tabindex", "0");
	app.ui.set_attr(host, "role", "listbox");
	app.ui.set_attr(host, "aria-label", label);
	app.ui.set_attr(host, "aria-multiselectable", "true");
	let mut base_marks = marks(app, sheet, &kind);
	let source = Rc::new(ListSource { sheet, kind, root: sheet.root(app) });
	let previous = app.ui.state::<SlotData>(host);
	let first = previous.is_none();
	let switched = previous.is_some_and(|old| old.source != source);
	if first || switched {
		app.ui.set_state(host, TreeNav::default());
	}
	app.ui
		.set_uniform_items(host, stencil_ui::ItemSelection::Widget, items.len(), stride);
	if first {
		app.ui.on(host, EventKind::KeyDown, on_list_key);
		app.ui.on(host, EventKind::Focus, |doc, ev| {
			let host = ev.current;
			if let Some(data) = doc.state::<SlotData>(host) {
				let sheet = data.source.sheet;
				crate::view::defer(doc, move |app| list_focused(app, sheet, host));
			}
		});
		app.ui
			.style(host)
			.var("--ki-row", stencil_ui::css::Length::Px(ROW));
		app.ui.set_items(host, Items {
			mount:   Box::new(move |doc, at| mount_slot(doc, host, at)),
			unmount: Box::new(|doc, _, el| doc.remove(el)),
		});
	}
	let mut slot_data = None;
	if let Some(lists) = sheet.lists_mut(app) {
		let kept = lists
			.kept
			.iter()
			.find(|k| !switched && k.kind == source.kind);
		let cursor = kept
			.and_then(|k| k.cursor)
			.map(|c| c.min(items.len().saturating_sub(1)))
			.filter(|_| !items.is_empty());
		let picked = kept.map_or_default(|k| k.picked.clone());
		let entries_rc = Rc::new(entries);
		let items_rc = Rc::new(items);
		let mut list = List {
			kind: source.kind.clone(),
			host,
			entries: Rc::clone(&entries_rc),
			items: Rc::clone(&items_rc),
			marks: None,
			cursor,
			picked,
			picks: Vec::new(),
		};
		list.repick();
		base_marks.cursor = list.cursor;
		base_marks.picks.clone_from(&list.picks);
		let marks = Rc::new(base_marks);
		list.marks = Some(Rc::clone(&marks));
		slot_data = Some(SlotData {
			source,
			entries: entries_rc,
			items: items_rc,
			marks,
			annotations,
			badge_source,
			tree,
			full_path,
			phone,
			review_id: rev,
		});
		lists.all.push(list);
		pin_cursor(&mut app.ui, host, cursor);
	}
	if let Some(data) = slot_data {
		publish_slots(&mut app.ui, host, data, None);
	}
}

fn pin_cursor(doc: &mut Document, host: NodeId, cursor: Option<usize>) {
	doc.pin_item(host, cursor);
	if let Some(at) = cursor {
		doc.set_attr(host, "aria-activedescendant", format!("tree-{host:?}-{at}"));
	} else {
		doc.remove_attr(host, "aria-activedescendant");
	}
}

/// The index of `sheet`'s list mounted at `host`.
fn list_at(app: &Tern, sheet: Sheet, host: NodeId) -> Option<usize> {
	sheet.lists(app)?.all.iter().position(|l| l.host == host)
}

/// A list took focus: its cursor starts on the open file, else the first
/// row.
fn list_focused(app: &mut Tern, sheet: Sheet, host: NodeId) {
	let Some(i) = list_at(app, sheet, host) else {
		return;
	};
	let Some(list) = sheet.lists(app).and_then(|l| l.all.get(i)) else {
		return;
	};
	if list.cursor.is_some() || list.items.is_empty() {
		return;
	}
	let phone = crate::view::phone::on(app);
	let at = sheet
		.repo(app)
		.and_then(|repo| active(repo, &list.kind, phone))
		.and_then(|path| {
			list.items.iter().position(
				|item| matches!(item, Item::File { entry, .. } if list.entries[*entry].path == path),
			)
		})
		.unwrap_or(0);
	move_cursor(app, sheet, i, at);
}

/// Opens list `i`'s row `at` as a click on it does (a folder: nothing).
fn open_item(app: &mut Tern, sheet: Sheet, i: usize, at: usize) {
	let Some((e, kind)) = sheet
		.lists(app)
		.and_then(|l| l.all.get(i))
		.and_then(|list| match list.items.get(at)? {
			Item::File { entry, .. } => Some((list.entries.get(*entry)?.clone(), list.kind.clone())),
			Item::Folder { .. } => None,
		})
	else {
		return;
	};
	let phone = crate::view::phone::on(app);
	if !phone && (kind == ListKind::Conflicted || e.change == Some(Change::Conflicted)) {
		open_conflict(app, sheet, e.path);
		return;
	}
	let Some(scope) = kind.entry_scope(&e) else {
		return;
	};
	let request =
		DiffRequest { path: e.path, old_path: e.old_path, scope, whitespace: Default::default() };
	let mode = if e.change.is_none() {
		OpenMode::File
	} else {
		OpenMode::Diff
	};
	open(app, sheet, request, mode);
}

/// A primary press on row `at` of `sheet`'s `kind` list: its cursor starts
/// there, so the list taking focus ([`list_focused`]) re-mounts no rows and
/// the press still clicks the row it started on (a click whose pressed row
/// left the document never fires).
fn press_row(app: &mut Tern, sheet: Sheet, kind: &ListKind, at: usize) {
	if let Some(host) = sheet
		.lists_mut(app)
		.and_then(|l| l.of_mut(kind))
		.filter(|l| l.cursor.is_none())
		.map(|list| {
			list.cursor = Some(at);
			list.host
		}) {
		if let Some(data) = app.ui.state_mut::<SlotData>(host) {
			Rc::make_mut(&mut data.marks).cursor = Some(at);
		}
		pin_cursor(&mut app.ui, host, Some(at));
	}
}

/// How a click on a row combines with its list's picks; `None` for a
/// ⌃-click, whose press asked for the menu ([`asks_menu`]).
fn click_mode(ev: &Event) -> Option<SelectMode> {
	(!ev.mods.secondary).then(|| SelectMode::of(ev.mods))
}

/// A click on row `at` of `sheet`'s `kind` list as `mode` asks: picks the
/// row alone, adds or removes it, or picks the range to it from the
/// anchor. While no row anchors the picks, ⇧ and ⌘ start them from the
/// open file's row, else the cursor's. The cursor moves there.
fn pick(app: &mut Tern, sheet: Sheet, kind: &ListKind, at: usize, mode: SelectMode) {
	let phone = crate::view::phone::on(app);
	let active = sheet.repo(app).and_then(|repo| active(repo, kind, phone));
	let Some(list) = sheet.lists_mut(app).and_then(|l| l.of_mut(kind)) else {
		return;
	};
	if at >= list.items.len() {
		return;
	}
	let order = list.keys();
	if mode != SelectMode::Replace
		&& list
			.picked
			.anchor()
			.is_none_or(|anchor| !order.contains(anchor))
		&& let Some(from) = active
			.and_then(|path| order.iter().position(|k| *k == path))
			.or(list.cursor)
			.filter(|&from| from < order.len() && from != at)
	{
		list.picked.select_only(order[from].clone());
	}
	list.picked.click(order[at].clone(), &order, mode);
	list.cursor = Some(at);
	list.repick();
	let host = list.host;
	let staged = *kind == ListKind::Staged;
	pin_cursor(&mut app.ui, host, Some(at));
	refill(app, sheet);
	if staged {
		app.render();
	}
}

/// ⌘A: picks every row of list `i`.
fn pick_all(app: &mut Tern, sheet: Sheet, i: usize) {
	let Some(list) = sheet.lists_mut(app).and_then(|l| l.all.get_mut(i)) else {
		return;
	};
	let staged = list.kind == ListKind::Staged;
	let order = list.keys();
	list.picked.select_all(&order);
	list.repick();
	refill(app, sheet);
	if staged {
		app.render();
	}
}

/// The files an action on row `at` of `sheet`'s `kind` list acts on: every
/// picked row's when the row is among several picked, else `own` (the
/// row's, [`Item::paths`]).
fn targets(app: &Tern, sheet: Sheet, kind: &ListKind, at: usize, own: Vec<String>) -> Vec<String> {
	sheet
		.lists(app)
		.and_then(|l| l.of(kind))
		.filter(|list| list.in_picks(at))
		.map_or(own, List::picked_paths)
}

/// Checks unstaged files `paths` for Stage selected, or unchecks them when
/// every one already is.
fn toggle_checks(app: &mut Tern, sheet: Sheet, paths: &[String]) {
	if let Some(root) = sheet.root(app) {
		app.session
			.repos
			.with(&root, |repo, _| repo.toggle_checked(paths));
	}
	app.render();
}

/// Opens row `at`'s menu at press `(x, y)`: the picked files' when the row is
/// among several picked, else (picking the row alone) `single`, the row's
/// own.
fn row_menu(
	app: &mut Tern,
	sheet: Sheet,
	kind: &ListKind,
	at: usize,
	x: f32,
	y: f32,
	single: impl FnOnce(&mut Tern, &Origin),
) {
	let Some(origin) = sheet.origin(app) else {
		return;
	};
	let picked = sheet
		.lists(app)
		.and_then(|l| l.of(kind))
		.filter(|list| list.in_picks(at))
		.map(List::picked_paths);
	if let Some(paths) = picked {
		menus::files(app, &origin, paths, kind.menu(), x, y);
	} else {
		pick(app, sheet, kind, at, SelectMode::Replace);
		single(app, &origin);
	}
}

/// Puts list `i`'s cursor on row `at` and scrolls the sheet to show it.
fn move_cursor(app: &mut Tern, sheet: Sheet, i: usize, at: usize) {
	let Some(list) = sheet.lists_mut(app).and_then(|l| l.all.get_mut(i)) else {
		return;
	};
	list.cursor = Some(at);
	let host = list.host;
	pin_cursor(&mut app.ui, host, Some(at));
	app.ui.reveal_item(host, at, ScrollBlock::Nearest);
	refill(app, sheet);
}

/// Synchronous keydown filter on a file list host: runs `ev.prevent()` and
/// `ev.stop()` before deferring the model/selection update to `&mut Tern`.
fn on_list_key(doc: &mut Document, ev: &mut Event) {
	if ev.target != ev.current || ev.mods.secondary || ev.mods.alt {
		return;
	}
	let host = ev.current;
	let Some(data) = doc.state::<SlotData>(host) else {
		return;
	};
	let sheet = data.source.sheet;
	if ev.mods.primary {
		if !ev.mods.shift && matches!(ev.key, Some(Key::Char('a' | 'A'))) {
			ev.prevent();
			ev.stop();
			crate::view::defer(doc, move |app| {
				if let Some(i) = list_at(app, sheet, host) {
					pick_all(app, sheet, i);
				}
			});
		}
		return;
	}
	if data.items.is_empty() {
		return;
	}
	let at = data.marks.cursor.unwrap_or(0).min(data.items.len() - 1);
	let (items, entries) = (Rc::clone(&data.items), Rc::clone(&data.entries));
	let kind = data.source.kind.clone();
	let item = &items[at];
	let picking = !data.marks.picks.is_empty();
	let review = data.review_id.is_some();
	// A letter is the type-ahead's only when it finds a row: the others
	// (the window's single-letter keys) pass on.
	let typed = match ev.key {
		Some(key @ Key::Char(ch))
			if !matches!(ch, 'j' | 'k' | 's' | 'u') && (!review || ch != 'v') =>
		{
			let rows = nav_rows(&items, &entries);
			let time = ev.time;
			Some(
				doc.state_mut::<TreeNav>(host)
					.map_or(TreeNavAction::Ignored, |nav| nav.key(key, &rows, Some(at), 1, time)),
			)
		},
		_ => None,
	};
	let nav_key = matches!(
		ev.key,
		Some(
			Key::Up
				| Key::Down
				| Key::Home
				| Key::End
				| Key::PageUp
				| Key::PageDown
				| Key::Left
				| Key::Right
				| Key::Char('j' | 'k')
		)
	) || typed.is_some_and(|a| a != TreeNavAction::Ignored);
	let action_key = match (&ev.key, item) {
		(Some(Key::Escape), _) if picking => true,
		(Some(Key::Enter | Key::Space), Item::Folder { .. } | Item::File { .. }) => true,
		(Some(Key::Char('v')), Item::File { .. }) if review => true,
		(Some(Key::Char('s')), _) if matches!(kind, ListKind::Unstaged | ListKind::Conflicted) => {
			true
		},
		(Some(Key::Char('u')), _) if kind == ListKind::Staged => true,
		(Some(Key::Delete | Key::Backspace), _) if kind == ListKind::Unstaged => true,
		_ => false,
	};
	if !nav_key && !action_key {
		return;
	}
	let key = ev.key;
	let mods = ev.mods;
	let time = ev.time;
	ev.prevent();
	ev.stop();
	crate::view::defer(doc, move |app| list_key(app, sheet, host, key, mods, time, typed));
}

/// The type-ahead and fold rows of a list's `items`.
fn nav_rows<'a>(items: &'a [Item], entries: &'a [Entry]) -> Vec<TreeNavRow<'a>> {
	items
		.iter()
		.map(|item| match item {
			Item::Folder { depth, closed, label, .. } => {
				TreeNavRow { depth: usize::from(*depth), has_children: true, open: !closed, label }
			},
			Item::File { entry, depth } => TreeNavRow {
				depth:        usize::from(*depth),
				has_children: false,
				open:         false,
				label:        entries[*entry]
					.path
					.rsplit('/')
					.next()
					.unwrap_or(&entries[*entry].path),
			},
		})
		.collect()
}

/// The focused list's keys (see the module docs); `typed` is what the
/// type-ahead made of a letter at the keydown.
fn list_key(
	app: &mut Tern,
	sheet: Sheet,
	host: NodeId,
	ev_key: Option<Key>,
	mods: Modifiers,
	time: f64,
	typed: Option<TreeNavAction>,
) {
	let Some(i) = list_at(app, sheet, host) else {
		return;
	};
	let Some(list) = sheet.lists(app).and_then(|l| l.all.get(i)) else {
		return;
	};
	let len = list.items.len();
	if len == 0 {
		return;
	}
	let at = list.cursor.unwrap_or(0).min(len - 1);
	let kind = list.kind.clone();
	let item = list.items[at].clone();
	let items = list.items.clone();
	let entries = list.entries.clone();
	let picking = !list.picks.is_empty();
	let keys = list.keys();
	// What S, U, ⌦, Space and V act on.
	let paths = |app: &Tern| targets(app, sheet, &kind, at, item.paths(&entries));
	let scroll = sheet.lists(app).map_or(host, |l| l.scroll);
	let stride = stride(app);
	// A review's V marks the file reviewed (no type-ahead).
	let review = review_id(app, sheet);
	let rows = nav_rows(&items, &entries);
	let key = match ev_key {
		Some(Key::Char('j')) => Some(Key::Down),
		Some(Key::Char('k')) => Some(Key::Up),
		Some(
			key @ (Key::Up
			| Key::Down
			| Key::Home
			| Key::End
			| Key::PageUp
			| Key::PageDown
			| Key::Left
			| Key::Right),
		) => Some(key),
		Some(key @ Key::Char(ch)) if ch != 's' && ch != 'u' && (review.is_none() || ch != 'v') => {
			Some(key)
		},
		_ => None,
	};
	// ⇧ with a move picks the range from the anchor (the cursor's row
	// while no picked row shows).
	let extend = mods.shift && key.is_some_and(|key| !matches!(key, Key::Char(_)));
	let driver = TreeDriver {
		root: host,
		scroller: scroll,
		stride,
		nodes: TreeNodes::Virtual(host),
		keys: &keys,
		rows: &rows,
		mode: if extend {
			TreeSelectMode::Extend
		} else {
			TreeSelectMode::Replace
		},
	};
	let page = driver.page(&app.ui);
	// The keydown already ran a letter through the type-ahead.
	let action = typed.unwrap_or_else(|| {
		key.and_then(|key| {
			app.ui
				.state_mut::<TreeNav>(host)
				.map(|nav| nav.key(key, &rows, Some(at), page, time))
		})
		.unwrap_or(TreeNavAction::Ignored)
	});
	let mut picked = sheet
		.lists_mut(app)
		.and_then(|l| l.all.get_mut(i))
		.map_or_default(|l| std::mem::take(&mut l.picked));
	picked.set_cursor(keys[at].clone());
	if extend
		&& matches!(action, TreeNavAction::Move(_))
		&& picked.anchor().is_none_or(|anchor| !keys.contains(anchor))
	{
		picked.select_only(keys[at].clone());
	}
	let action = driver.apply(&mut app.ui, &mut picked, action);
	if let Some(list) = sheet.lists_mut(app).and_then(|l| l.all.get_mut(i)) {
		list.picked = picked;
	}
	if let TreeNavAction::Move(to) = action {
		if let Some(list) = sheet.lists_mut(app).and_then(|l| l.all.get_mut(i)) {
			list.cursor = Some(to);
			list.repick();
		}
		refill(app, sheet);
		if kind == ListKind::Staged && (extend || picking) {
			app.render();
		}
		// A diff glimpsed from the Changes tab follows its cursor (not while
		// ⇧ picks a range).
		let glimpsing = !extend
			&& sheet == Sheet::Changes
			&& sheet
				.root(app)
				.is_some_and(|root| glimpsed(app, &root).is_some());
		if glimpsing {
			open_item(app, sheet, i, to);
		}
	} else if let TreeNavAction::Fold(_) = action {
		if let Item::Folder { key, .. } = &item {
			toggle_folder(app, sheet, key);
		}
	} else if action != TreeNavAction::Handled {
		match (&ev_key, &item) {
			(Some(Key::Escape), _) if picking => {
				if let Some(list) = sheet.lists_mut(app).and_then(|l| l.all.get_mut(i)) {
					list.picked.select_only(keys[at].clone());
					list.repick();
				}
				refill(app, sheet);
				if kind == ListKind::Staged {
					app.render();
				}
			},
			(Some(Key::Enter), Item::Folder { key, .. })
			| (Some(Key::Space), Item::Folder { key, .. }) => toggle_folder(app, sheet, key),
			(Some(Key::Space), Item::File { .. }) if kind == ListKind::Unstaged => {
				let paths = paths(app);
				toggle_checks(app, sheet, &paths);
			},
			(Some(Key::Enter | Key::Space), Item::File { .. }) => open_item(app, sheet, i, at),
			(Some(Key::Char('v')), Item::File { .. }) if let Some(id) = review => {
				let paths = paths(app);
				git::review::toggle_read(app, id, &paths);
			},
			(Some(Key::Char('s')), _) if matches!(kind, ListKind::Unstaged | ListKind::Conflicted) => {
				let paths = paths(app);
				if let Some(origin) = sheet.origin(app) {
					git::run(app, &origin, Op::Stage(paths));
				}
				app.render();
			},
			(Some(Key::Char('u')), _) if kind == ListKind::Staged => {
				let paths = paths(app);
				if let Some(origin) = sheet.origin(app) {
					git::run(app, &origin, Op::Unstage(paths));
				}
				app.render();
			},
			(Some(Key::Delete | Key::Backspace), _) if kind == ListKind::Unstaged => {
				let paths = paths(app);
				if let Some(origin) = sheet.origin(app) {
					super::confirm_discard(app, &origin, &paths);
				}
			},
			_ => {},
		}
	}
}

/// Re-computes every list's rows in `sheet` (a folder opened or closed,
/// the filter changed).
pub(super) fn relayout(app: &mut Tern, sheet: Sheet) {
	let mode = app.session.settings.git.file_list_mode();
	let tree = mode == FileListMode::Tree;
	let sort_by_name = app.session.settings.git.file_sort_by_name;
	let stride = stride(app);
	let Tern { ui, stage, git, .. } = app;
	let lists = match sheet {
		Sheet::Block(id) => stage
			.registered_mut::<crate::view::git::GitView>(id)
			.map(|v| &mut v.inspector.panel.lists),
		Sheet::Changes => Some(&mut git.changes.panel.lists),
	};
	let Some(lists) = lists else {
		return;
	};
	let (closed, filter) = (&lists.closed, &lists.filter);
	for list in &mut lists.all {
		let items =
			flatten_with(&list.entries, mode, sort_by_name, list.kind.prefix(), closed, filter);
		ui.set_uniform_items(list.host, stencil_ui::ItemSelection::Widget, items.len(), stride);
		ui.toggle_class(list.host, "tree", tree);
		if list.cursor.is_some_and(|at| at >= items.len()) {
			list.cursor = items.len().checked_sub(1);
			pin_cursor(ui, list.host, list.cursor);
		}
		list.items = Rc::new(items);
		list.marks = None;
		list.repick();
	}
	refill(app, sheet);
}

/// Toggles a folder open or closed.
fn toggle_folder(app: &mut Tern, sheet: Sheet, key: &str) {
	let Some(lists) = sheet.lists_mut(app) else {
		return;
	};
	lists.closed.toggle(key);
	relayout(app, sheet);
}

/// The file currently focused in a git file list (Changes tab or commit
/// inspector), if any.
pub fn focused_file(app: &Tern) -> Option<DiffRequest> {
	let focused = app.ui.focused()?;
	let data = app.ui.state::<SlotData>(focused)?;
	let at = data.marks.cursor?;
	let Item::File { entry, .. } = data.items.get(at)? else {
		return None;
	};
	let file = data.entries.get(*entry)?;
	let scope = data.source.kind.entry_scope(file)?;
	Some(DiffRequest {
		path: file.path.clone(),
		old_path: file.old_path.clone(),
		scope,
		whitespace: Default::default(),
	})
}

/// Switches every list between Path / Full Path / Tree, persisting the choice.
pub fn set_mode(app: &mut Tern, mode: FileListMode) {
	if app.session.settings.git.file_list_mode() == mode {
		return;
	}
	app.session.settings.git.set_file_list_mode(mode);
	app.session.save_settings();
	app.render();
}

/// Switches every list between paths and a tree, persisting the choice.
pub fn set_tree(app: &mut Tern, tree: bool) {
	set_mode(
		app,
		if tree {
			FileListMode::Tree
		} else {
			FileListMode::Path
		},
	);
}

/// Toggles sorting flat file lists by file name (basename) vs full path.
pub fn toggle_sort_by_name(app: &mut Tern) {
	app.session.settings.git.file_sort_by_name = !app.session.settings.git.file_sort_by_name;
	app.session.save_settings();
	app.render();
}

/// The path of the file `repo` has open from its `kind` list, when one is.
fn active(repo: &RepoSession, kind: &ListKind, phone: bool) -> Option<String> {
	if !phone
		&& matches!(kind, ListKind::Conflicted | ListKind::Unstaged)
		&& let Some(merge) = repo.merge.as_ref()
	{
		return Some(merge.path.clone());
	}
	let o = repo.open.as_ref()?;
	let same = match (&o.request.scope, kind) {
		(Scope::Commit(a), ListKind::Commit(b)) => a == b,
		(Scope::Commit(a), ListKind::Batch(ids)) => ids.iter().any(|id| id == a),
		(Scope::Range { oldest, newest }, ListKind::Range { oldest: o2, newest: n2 }) => {
			oldest == o2 && newest == n2
		},
		(Scope::Compare { base, tip }, ListKind::Compare { base: b2, tip: t2 }) => {
			base == b2 && tip == t2
		},
		(Scope::Staged, ListKind::Staged) | (Scope::Unstaged, ListKind::Unstaged) => true,
		_ => false,
	};
	same.then(|| o.request.path.clone())
}

/// The marks `kind`'s rows in `sheet` show now, but for the list's own
/// (its cursor and picks).
fn marks(app: &Tern, sheet: Sheet, kind: &ListKind) -> Marks {
	let Some(repo) = sheet.repo(app) else {
		return Marks::default();
	};
	let active = active(repo, kind, crate::view::phone::on(app));
	let checked = if *kind == ListKind::Unstaged {
		repo.checked.iter().cloned().collect()
	} else {
		Vec::new()
	};
	let (read, notes) = match (sheet, kind.scope()) {
		(Sheet::Block(id), Some(scope)) if git::review::is(app, id) => {
			(git::review::reviewed(app, id, &scope), git::review::comment_counts(app, id))
		},
		_ => (Vec::new(), Vec::new()),
	};
	Marks { active, checked, cursor: None, read, notes, picks: Vec::new() }
}

/// Re-fills the mounted rows of each list of `sheet` whose marks, items or
/// badges changed, and keeps the row stride at the sheet's zoom.
pub fn refill(app: &mut Tern, sheet: Sheet) {
	let _span = tracing::trace_span!("git_files_fill").entered();
	let count = sheet.lists(app).map_or_default(|l| l.all.len());
	let stride = stride(app);
	let phone = crate::view::phone::on(app);
	let rev = review_id(app, sheet);
	let annotations = annotations(app, sheet);
	for i in 0..count {
		let Some((host, len, kind)) = sheet
			.lists(app)
			.and_then(|l| l.all.get(i))
			.map(|list| (list.host, list.items.len(), list.kind.clone()))
		else {
			return;
		};
		app.ui
			.set_uniform_items(host, stencil_ui::ItemSelection::Widget, len, stride);
		let Some(list) = sheet.lists(app).and_then(|l| l.all.get(i)) else {
			return;
		};
		let marks =
			Marks { cursor: list.cursor, picks: list.picks.clone(), ..marks(app, sheet, &kind) };
		let Some(old) = app.ui.state::<SlotData>(host) else {
			continue;
		};
		let mode = app.session.settings.git.file_list_mode();
		let tree = mode == FileListMode::Tree;
		let full_path = mode == FileListMode::FullPath;
		let scope = annotations.as_ref().and_then(|_| kind.scope());
		let source = scope
			.as_ref()
			.and_then(|scope| badge_source(app, sheet, scope));
		let same_source = old.badge_source.as_deref().map(Source::borrowed) == source;
		let badges_only = list.marks.as_deref() == Some(&marks)
			&& old.tree == tree
			&& old.full_path == full_path
			&& old.phone == phone
			&& old.review_id == rev;
		let previous = if badges_only {
			let same = match (&old.annotations, &annotations) {
				(Some(a), Some(b)) => a.same(b),
				(None, None) => true,
				_ => false,
			};
			if same && same_source {
				continue;
			}
			Some(old.clone())
		} else {
			None
		};
		let marks = if badges_only {
			Rc::clone(&old.marks)
		} else {
			Rc::new(marks)
		};
		let slot_data = SlotData {
			source: Rc::clone(&old.source),
			entries: Rc::clone(&list.entries),
			items: Rc::clone(&list.items),
			marks: Rc::clone(&marks),
			annotations: annotations.clone(),
			badge_source: if same_source {
				old.badge_source.clone()
			} else {
				source.map(|source| Rc::new(source.map(str::to_owned)))
			},
			tree,
			full_path,
			phone,
			review_id: rev,
		};
		publish_slots(&mut app.ui, host, slot_data, previous.as_ref());
		if let Some(list) = sheet.lists_mut(app).and_then(|l| l.all.get_mut(i)) {
			list.marks = Some(marks);
		}
	}
}

/// Uniform items keep their mounted slots when data changes. Visit the
/// actual children, including an offscreen pin. A slot beyond the new end
/// loses its row now; the virtualizer releases the slot itself on settle.
/// When only the annotations changed, leave rows with the same badges alone.
fn publish_slots(doc: &mut Document, host: NodeId, data: SlotData, previous: Option<&SlotData>) {
	for index in 0..doc.children(host).len() {
		let slot = doc.children(host)[index];
		if doc.has_class(slot, "ki-slot") {
			let at = doc.item_index(host, slot);
			if let (Some(old), Some(at)) = (previous, at) {
				let Some(Item::File { entry, .. }) = data.items.get(at) else {
					continue;
				};
				let entry = &data.entries[*entry];
				if old.badges(entry).eq(data.badges(entry)) {
					continue;
				}
			}
			mount_row(doc, &data, host, slot, at);
		}
	}
	doc.set_state(host, data);
}

/// Builds the (detached) slot of row `at` of `host`'s list.
fn mount_slot(doc: &mut Document, host: NodeId, at: usize) -> NodeId {
	let slot = doc.create(Tag::Div);
	doc.add_class(slot, "ki-slot");
	doc.set_attr(slot, "id", format!("tree-{host:?}-{at}"));
	doc.set_attr(slot, "role", "option");
	let Some(data) = doc.state::<SlotData>(host).cloned() else {
		return slot;
	};
	if at < data.items.len() {
		mount_row(doc, &data, host, slot, Some(at));
	}
	slot
}

/// A virtual slot is positional, but its child belongs to a path. A filter
/// or fold can change that path without unmounting the slot. Keep gestures,
/// action routing and the pressed element only while it is the same row.
fn mount_row(doc: &mut Document, data: &SlotData, host: NodeId, slot: NodeId, at: Option<usize>) {
	let sheet = data.source.sheet;
	let selected = at.is_some_and(|at| {
		data.marks.picks.binary_search(&at).is_ok()
			|| (data.marks.picks.is_empty() && data.marks.cursor == Some(at))
	});
	doc.set_attr(slot, "aria-selected", if selected { "true" } else { "false" });
	let row = at.map(|at| {
		let item = &data.items[at];
		let conflict = data.phone
			&& matches!(item, Item::File { entry, .. }
			if data.entries[*entry].change == Some(Change::Conflicted));
		let key = (
			Rc::clone(&data.source),
			data.phone,
			data.tree,
			conflict,
			item.key(&data.entries).into_owned(),
		);
		(slot, key, at)
	});
	if row.is_none() {
		super::swipe::remove_layer(doc, slot);
	}
	doc.reconcile_children(
		slot,
		row,
		|doc, _, _, &at| {
			super::swipe::remove_layer(doc, slot);
			let row = doc.create(Tag::Div);
			doc.on_action::<RowAction>(row, move |doc, &action| {
				crate::view::defer(doc, move |app| {
					if app.ui.contains(row) {
						handle_row_action(app, sheet, host, row, at, action);
					}
				});
				true
			});
			patch_row(doc, data, row, at);
			if data.phone
				&& data.source.kind.wip()
				&& let Item::File { entry, .. } = &data.items[at]
			{
				let e = &data.entries[*entry];
				super::swipe::attach(
					doc,
					sheet,
					row,
					&data.source.kind,
					&e.path,
					e.change == Some(Change::Conflicted),
				);
			}
			row
		},
		|doc, row, _, &at| patch_row(doc, data, row, at),
	);
}

/// The row receiver supplies its list and position. Resolve paths only for
/// the action that needs them, including the current multi-selection.
#[derive(Clone, Copy)]
enum RowAction {
	Click(SelectMode),
	Tap,
	Menu(f32, f32),
	Hold(f32, f32),
	Press,
	ToggleRead(u64),
	ToggleCheck,
	Discard,
	Stage,
	TakeCurrent,
	TakeIncoming,
	PhoneStage,
}

fn handle_row_action(
	app: &mut Tern,
	sheet: Sheet,
	host: NodeId,
	row: NodeId,
	at: usize,
	action: RowAction,
) {
	let Some(i) = list_at(app, sheet, host) else {
		return;
	};
	let Some(list) = sheet.lists(app).and_then(|lists| lists.all.get(i)) else {
		return;
	};
	let Some(item) = list.items.get(at) else {
		return;
	};
	let kind = list.kind.clone();
	match action {
		RowAction::Click(mode) => {
			let folder = match item {
				Item::Folder { key, .. } => Some(key.clone()),
				Item::File { .. } => None,
			};
			pick(app, sheet, &kind, at, mode);
			if mode != SelectMode::Replace {
				return;
			}
			if let Some(key) = folder {
				toggle_folder(app, sheet, &key);
			} else {
				// Its hover card, when one shows, grows into the glimpse.
				if let Some(file) = hover_file(app, row) {
					crate::view::files::flyout::promote(app, &file);
				}
				open_item(app, sheet, i, at);
			}
		},
		RowAction::Tap => match item {
			Item::Folder { key, .. } => {
				let key = key.clone();
				toggle_folder(app, sheet, &key);
			},
			Item::File { .. } => {
				if !super::swipe::swallow(app, row) {
					open_item(app, sheet, i, at);
				}
			},
		},
		RowAction::Menu(x, y) => match item {
			Item::Folder { path, .. } => {
				let path = path.clone();
				let entries = Rc::clone(&list.entries);
				row_menu(app, sheet, &kind, at, x, y, |app, origin| {
					menus::folder(app, origin, &path, under(&entries, &path), kind.scope(), x, y);
				});
			},
			Item::File { entry, .. } => {
				let file_entry = list.entries[*entry].clone();
				let diff_scope = kind.entry_scope(&file_entry);
				row_menu(app, sheet, &kind, at, x, y, |app, origin| {
					menus::file_in_scope(app, origin, &file_entry.path, kind.menu(), diff_scope, x, y);
				});
			},
		},
		RowAction::Hold(x, y) => {
			let Item::File { entry, .. } = item else {
				return;
			};
			let file_entry = list.entries[*entry].clone();
			let diff_scope = kind.entry_scope(&file_entry);
			touch::haptic(app, Haptic::Medium);
			if kind.wip() {
				super::sheets::file(app, sheet, &kind, &file_entry.path);
			} else if let Some(origin) = sheet.origin(app) {
				menus::file_in_scope(app, &origin, &file_entry.path, kind.menu(), diff_scope, x, y);
			}
		},
		RowAction::Press => press_row(app, sheet, &kind, at),
		RowAction::ToggleRead(id) => {
			let paths = targets(app, sheet, &kind, at, item.paths(&list.entries));
			git::review::toggle_read(app, id, &paths);
		},
		RowAction::ToggleCheck => {
			let paths = targets(app, sheet, &kind, at, item.paths(&list.entries));
			toggle_checks(app, sheet, &paths);
		},
		RowAction::Discard => {
			let paths = targets(app, sheet, &kind, at, item.paths(&list.entries));
			if let Some(origin) = sheet.origin(app) {
				super::confirm_discard(app, &origin, &paths);
			}
		},
		RowAction::Stage | RowAction::PhoneStage => {
			let phone = matches!(action, RowAction::PhoneStage);
			let paths = if !phone && list.in_picks(at) {
				list.picked_paths()
			} else {
				item.paths(&list.entries)
			};
			if let Some(origin) = sheet.origin(app) {
				let op = if kind == ListKind::Staged {
					Op::Unstage(paths)
				} else {
					Op::Stage(paths)
				};
				git::run(app, &origin, op);
			}
			if phone {
				touch::haptic(app, Haptic::Light);
			}
			app.render();
		},
		RowAction::TakeCurrent | RowAction::TakeIncoming => {
			let side = if matches!(action, RowAction::TakeCurrent) {
				ConflictSide::Ours
			} else {
				ConflictSide::Theirs
			};
			let paths = targets(app, sheet, &kind, at, item.paths(&list.entries));
			if let Some(origin) = sheet.origin(app) {
				git::dialog::open(app, &origin, git::dialog::Form::TakeSide { paths, side });
			}
			app.render();
		},
	}
}

fn click_row(doc: &mut Document, ev: &Event, phone: bool) {
	if phone {
		doc.emit(ev.current, RowAction::Tap);
	} else if let Some(mode) = click_mode(ev) {
		doc.emit(ev.current, RowAction::Click(mode));
	}
}

fn row_button(doc: &mut Document, ev: &mut Event, action: RowAction) {
	ev.stop();
	doc.emit(ev.current, action);
}

fn patch_row(doc: &mut Document, data: &SlotData, row: NodeId, at: usize) {
	let phone = data.phone;
	let tree = data.tree;
	let kind = &data.source.kind;
	let marks = &data.marks;
	let picked = |at: usize| marks.picks.binary_search(&at).is_ok();
	let sel = !phone && picked(at);
	let (up, down) = (sel && at > 0 && picked(at - 1), sel && picked(at + 1));
	let focus = marks.cursor == Some(at);
	let mut acts = NodeId::default();
	match &data.items[at] {
		Item::Folder { path, label, closed, count, depth, .. } => {
			let expanded = phone.then_some(if *closed { "false" } else { "true" });
			// A compacted chain wears its last folder's icon.
			let icon = Icon::from(stencil_icons::Icon::for_entry(
				fmt::split_path(path).1,
				stencil_icons::Entry::Folder { open: !*closed },
			));
			ui!(patch doc, row =>
				<div class="ki-row ki-folder" class:kp-row={phone} class:kp-one={phone}
					class:tp-press={phone} class:closed={*closed} class:focus={focus}
					class:sel={sel} class:sel-up={up} class:sel-down={down}
					title={path} aria-expanded={expanded}
					on:click={move |doc, ev| click_row(doc, ev, phone)}
					on:pointerdown={move |doc, ev| {
						if !phone && asks_menu(ev) {
							ev.prevent();
							ev.stop();
							doc.emit(ev.current, RowAction::Menu(ev.x, ev.y));
						}
					}}>
					<i:chev class="fchev"/>
					<i:{icon} class="fic"/>
					<span class="ki-name">{label.as_str()}</span>
					<span class="ki-count">
						if phone {
							{tr!("git.changes_files.count_plural_one_file_other_files", count = *count)}
						} else {
							{*count}
						}
					</span>
					<span ref={&mut acts} class={if phone { "kp-acts" } else { "ki-acts" }}/>
				</div>
			);
			indent(doc, row, *depth, tree);
			if kind.wip() {
				row_actions(doc, acts, kind, phone, label, false);
			}
		},
		Item::File { entry, depth } => {
			let e = &data.entries[*entry];
			let (dir, name) = fmt::split_path(&e.path);
			let icon = Icon::from(stencil_icons::Icon::for_path(Path::new(name)));
			let change = e.change;
			let conflict = change == Some(Change::Conflicted);
			let active = marks.active.as_deref() == Some(e.path.as_str());
			let review_id = data.review_id.filter(|_| !phone);
			let checks = !phone && *kind == ListKind::Unstaged && review_id.is_none();
			let checked = checks && marks.checked.contains(&e.path);
			let read = review_id.is_some() && marks.read.contains(&e.path);
			let notes = marks
				.notes
				.iter()
				.find(|(p, _)| p == &e.path)
				.map_or(0, |&(_, n)| n);
			let title = (!phone && data.source.sheet != Sheet::Changes).then(|| {
				e.old_path.as_ref().map_or_else(
					|| Cow::Borrowed(e.path.as_str()),
					|old| Cow::Owned(format!("{old} → {}", e.path)),
				)
			});
			let data_path =
				(!phone && data.source.sheet == Sheet::Changes && change != Some(Change::Deleted))
					.then_some(e.path.as_str());
			let st_class = format!("ki-st {}", change.map_or("same", Change::as_str));
			let old_name = e
				.old_path
				.as_ref()
				.map(|old| format!("← {}", fmt::split_path(old).1));
			let mut stat = NodeId::default();
			let mut badges = data.badges(e).peekable();
			let has_badges = badges.peek().is_some();
			ui!(patch doc, row =>
				<div class="ki-row ki-file" class:kp-row={phone} class:tp-press={phone}
					class:kp-one={phone && tree} class:on={active} class:focus={focus}
					class:dim={change.is_none()} class:conflict={conflict} class:read={read}
					class:sel={sel} class:sel-up={up} class:sel-down={down}
					title={title} data-path={data_path} aria-label={phone.then_some(e.path.as_str())}
					on:click={move |doc, ev| click_row(doc, ev, phone)}
					on:pointerdown={move |doc, ev| {
						if ev.button == PointerButton::Secondary || (!phone && asks_menu(ev)) {
							ev.prevent();
							ev.stop();
							let action = if phone {
								RowAction::Hold(ev.x, ev.y)
							} else {
								RowAction::Menu(ev.x, ev.y)
							};
							doc.emit(ev.current, action);
						} else if ev.button == PointerButton::Primary {
							doc.emit(ev.current, RowAction::Press);
						}
					}}>
					if checks {
						<button class="ki-cb" class:on={checked} tabindex="-1" role="checkbox"
							aria-checked={if checked { "true" } else { "false" }}
							aria-label={tr!("git.changes_files.select_file")}
							title={tr!("git.changes_files.select_file_space")}
							on:click={|doc, ev| row_button(doc, ev, RowAction::ToggleCheck)}><i:check/></button>
					}
					<span class={st_class} title={change.map(Change::label)}>{change.map_or("", Change::marker)}</span>
					<i:{icon} class="fic"/>
					if phone {
						<span class="kp-txt">
							<span class="kp-l1">
								<span class="ki-name">{name}</span>
								if let Some(old_name) = old_name { <span class="ki-from">{old_name}</span> }
								<span ref={&mut stat} class="ki-stat"/>
							</span>
							if !tree && !dir.is_empty() { <span class="kp-dir">{dir}</span> }
						</span>
					} else {
						<span class="ki-path">
							if !tree && data.full_path {
								<span class="ki-name ki-fullpath">{e.path.as_str()}</span>
							} else {
								if !tree && !dir.is_empty() { <span class="ki-dir">{dir}</span> }
								<span class="ki-name">{name}</span>
							}
							if let Some(old_name) = old_name { <span class="ki-from">{old_name}</span> }
						</span>
						if notes > 0 {
							<span class="ki-notes" title={tr!("git.changes_files.count_plural_one_comment_other_comments", count = notes)}>
								<i:message/>{notes}
							</span>
						}
						<span ref={&mut stat} class="ki-stat"/>
						if let Some(id) = review_id {
							<button class="gr-rv" class:on={read} tabindex="-1"
								aria-pressed={if read { "true" } else { "false" }}
								aria-label={tr!("git.changes_files.reviewed")}
								title={tr!("git.changes_files.reviewed_v")}
								on:click={move |doc, ev| row_button(doc, ev, RowAction::ToggleRead(id))}><i:check/></button>
						}
					}
					if has_badges {
						<span class="ki-badges">
							for (owner, label, tone) in badges, key = owner.to_owned() {
								<span class="ki-badge" class:warn={tone == Tone::Warning}
									class:bad={tone == Tone::Error} class:ok={tone == Tone::Success}>{label}</span>
							}
						</span>
					}
					<span ref={&mut acts} class={if phone { "kp-acts" } else { "ki-acts" }}/>
				</div>
			);
			indent(doc, row, *depth, tree);
			let show_stat = e.stats && change.is_some();
			let (plus, minus) = if show_stat && !e.binary {
				patch_view::diffstat_parts(
					Diffstat { added: e.adds as usize, removed: e.dels as usize },
					Zeros::Omit,
				)
			} else {
				(None, None)
			};
			ui!(patch doc, stat =>
				<span class="ki-stat">
					if show_stat && e.binary {
						<span class="bin">{tr!("git.changes_files.bin")}</span>
					} else if plus.is_some() || minus.is_some() {
						<span class="ki-lines">
							if let Some(a) = plus { <span class="a">{a}</span> }
							if let Some(d) = minus { <span class="d">{d}</span> }
						</span>
					}
				</span>
			);
			if kind.wip() {
				row_actions(doc, acts, kind, phone, name, conflict);
			}
		},
	}
}

/// Whether press `ev` asks for a row's context menu: the secondary button,
/// or ⌃-click.
fn asks_menu(ev: &Event) -> bool {
	ev.button == PointerButton::Secondary
		|| (ev.button == PointerButton::Primary && ev.mods.secondary)
}

/// The paths of `entries` under folder `path`.
fn under(entries: &[Entry], path: &str) -> Vec<String> {
	let prefix = format!("{path}/");
	entries
		.iter()
		.filter(|e| e.path.starts_with(&prefix))
		.map(|e| e.path.clone())
		.collect()
}

/// Opens `request` of the sheet's repository in a git block's diff
/// surface. In a block on it, its own (closed instead when it already
/// shows it). From the Changes tab or a linked worktree's sheet in another
/// repository's block: the tab's git block on that repository, else the
/// one glimpsed over the tab ([`glimpsed`]), else a new one glimpsed there,
/// which shows the diff alone; the working tree selected, so no commit's
/// inspector stays beside it. A review of that working tree glimpsed over
/// the tab shows the file instead ([`git::review::show`]).
fn open(app: &mut Tern, sheet: Sheet, request: DiffRequest, mode: OpenMode) {
	let Some(root) = sheet.root(app) else {
		return;
	};
	let own = matches!(sheet, Sheet::Block(id) if git::root(app, id).as_ref() == Some(&root));
	if !own && git::review::show(app, &root, &request, mode) {
		return;
	}
	if !own {
		show_elsewhere(app, sheet, &root);
	}
	// The file already open in this block: a second click closes it, back
	// to the commit list (a review keeps its diff).
	let shown = own
		&& !matches!(sheet, Sheet::Block(id) if git::review::is(app, id))
		&& app
			.session
			.repos
			.get(&root)
			.and_then(|r| r.open.as_ref())
			.is_some_and(|o| o.request.path == request.path && o.request.scope == request.scope);
	let Some(origin) = sheet.origin(app) else {
		return;
	};
	if shown {
		if git::dialog::guard_unsaved(app, &origin, git::dialog::AfterUnsaved::CloseFile) {
			app.render();
			return;
		}
		app.session.repos.with(&root, |repo, _| repo.close_file());
		app.render();
		return;
	}
	if git::dialog::guard_unsaved(app, &origin, git::dialog::AfterUnsaved::OpenFile {
		request: request.clone(),
		mode,
	}) {
		app.render();
		return;
	}
	app.session
		.repos
		.with(&root, |repo, _| repo.open_file(request, mode));
	// A review's keys read the diff.
	if let Sheet::Block(id) = sheet
		&& git::review::is(app, id)
	{
		git::diff::focus(app, id);
	}
	app.render();
}

/// Has a git block show the working tree of `root`, which `sheet` lists
/// without a block of its own on it: the tab's, else a new one glimpsed over
/// the tab.
fn show_elsewhere(app: &mut Tern, sheet: Sheet, root: &Place) {
	if git::block_for(app, root)
		.or_else(|| glimpsed(app, root))
		.is_none()
	{
		// Presses on the sheet show another file in the glimpse.
		let from = match sheet {
			Sheet::Changes => Some(app.tree.root),
			Sheet::Block(id) => app.stage.pane_root(id),
		};
		if let Some(from) = from {
			crate::view::glimpse::set_invoker(app, from);
		}
		app.session
			.new_git(root.clone(), crate::view::file::Where::Glimpse);
	}
	app.session.repos.with(root, |repo, _| repo.select_wip());
}

/// Opens conflicted `path` in the desktop 3-pane merge conflict resolver.
fn open_conflict(app: &mut Tern, sheet: Sheet, path: String) {
	let Some(root) = sheet.root(app) else {
		return;
	};
	let own = matches!(sheet, Sheet::Block(id) if git::root(app, id).as_ref() == Some(&root));
	if !own {
		show_elsewhere(app, sheet, &root);
	}
	let shown = own
		&& app
			.session
			.repos
			.get(&root)
			.and_then(|r| r.merge.as_ref())
			.is_some_and(|m| m.path == path);
	if shown {
		if let Sheet::Block(id) = sheet {
			git::merge::request_close(app, id);
		} else {
			app.session
				.repos
				.with(&root, |repo, _| repo.close_conflict());
		}
		app.render();
		return;
	}
	let Some(origin) = sheet.origin(app) else {
		return;
	};
	if git::dialog::guard_unsaved(app, &origin, git::dialog::AfterUnsaved::OpenConflict {
		path: path.clone(),
	}) {
		app.render();
		return;
	}
	app.session
		.repos
		.with(&root, |repo, _| repo.open_conflict(&path));
	app.render();
}

/// The active tab's glimpse when it is a git block on `root` other than a
/// review: where [`open`] shows the diffs of a sheet on `root` that has no
/// git block in the tab.
fn glimpsed(app: &Tern, root: &Place) -> Option<u64> {
	let id = app.session.glimpse()?.pane;
	(git::root(app, id).as_ref() == Some(root) && !git::review::is(app, id)).then_some(id)
}

/// The gitlink in the Changes tab, not a file the preview can read from disk.
pub fn submodule_preview(app: &Tern, file: &crate::session::file::FileRef) -> Option<String> {
	let root = app.git.changes.panel.root.as_ref()?;
	if root.host != file.host {
		return None;
	}
	let repo = app.session.repos.get(root)?;
	let rel = file.path.strip_prefix(&root.root).ok()?;
	let module = repo
		.snap
		.submodules
		.iter()
		.find(|m| rel == std::path::Path::new(&m.path))?;
	let dirty = module.state == stencil_git::model::SubmoduleState::Current
		&& repo.snap.working.unstaged().any(|f| f.path == module.path);
	let suffix = if dirty { "-dirty" } else { "" };
	Some(format!("Subproject commit {}{suffix}\n", module.oid))
}

/// The working-tree file Changes tab row element `row` (`.ki-file`) shows,
/// for the Files pane's hover card; `None` for other rows and deleted
/// files.
pub fn hover_file(app: &Tern, row: NodeId) -> Option<crate::session::file::FileRef> {
	let rel = app.ui.attr(row, "data-path")?.text()?.into_owned();
	let root = Sheet::Changes.root(app)?;
	let path = stencil_files::proto::join(&root.root, rel.as_bytes());
	Some(crate::session::file::FileRef { host: root.host, path })
}

/// Indents a tree row by `depth`.
fn indent(doc: &mut Document, row: NodeId, depth: u16, tree: bool) {
	if tree {
		doc.style(row)
			.set(P::PaddingLeft, 10.0 + f32::from(depth) * INDENT);
	}
}

/// Action emitted by working-tree count filter buttons onto `.ki-counts`.
#[derive(Clone)]
struct CountsPick {
	root:   Place,
	scope:  Scope,
	change: Change,
}

/// The phone's trailing 44 px button, or the desktop hover actions. A
/// conflict stages as "Mark resolved".
fn row_actions(
	doc: &mut Document,
	acts: NodeId,
	kind: &ListKind,
	phone: bool,
	name: &str,
	conflict: bool,
) {
	let staged = *kind == ListKind::Staged;
	if phone {
		let (label, icon) = if staged {
			(tr!("git.changes_files.unstage_name", name = name), Icon::Minus)
		} else if conflict {
			(tr!("git.changes_files.mark_name_resolved", name = name), Icon::Check)
		} else {
			(tr!("git.changes_files.stage_name", name = name), Icon::Plus)
		};
		ui!(patch doc, acts =>
			<span class="kp-acts">
				<button class="kp-stage tp-press tp-btn" class:un={staged} tabindex="-1"
					aria-label={label.as_str()} title={label.as_str()}
					on:click={|doc, ev| row_button(doc, ev, RowAction::PhoneStage)}>
					<span class="kp-sc"><i:{icon}/></span>
				</button>
			</span>
		);
		return;
	}
	ui!(patch doc, acts =>
		<span class="ki-acts">
			if staged {
				<button class="ki-act" tabindex="-1" title={tr!("git.changes_files.unstage_u")}
					on:click={|doc, ev| row_button(doc, ev, RowAction::Stage)}>
					<i:minus/>{tr!("git.changes_files.unstage")}
				</button>
			} else if conflict {
				<button class="ki-act icon" tabindex="-1"
					title={tr!("git.merge.take_current")}
					aria-label={tr!("git.merge.take_current")}
					on:click={|doc, ev| row_button(doc, ev, RowAction::TakeCurrent)}>
					<i:arrow-left/>
				</button>
				<button class="ki-act icon" tabindex="-1"
					title={tr!("git.merge.take_incoming")}
					aria-label={tr!("git.merge.take_incoming")}
					on:click={|doc, ev| row_button(doc, ev, RowAction::TakeIncoming)}>
					<i:arrow-right/>
				</button>
				<button class="ki-act icon" tabindex="-1"
					title={tr!("git.merge.mark_resolved")}
					aria-label={tr!("git.merge.mark_resolved")}
					on:click={|doc, ev| row_button(doc, ev, RowAction::Stage)}>
					<i:check/>
				</button>
			} else {
				<button class="ki-act icon" tabindex="-1"
					title={tr!(
						"git.changes_files.discard_changes",
						shortcut = stencil_kit::named_chord(&["backspace"])
					)}
					aria-label={tr!("git.changes_files.discard_changes_2")}
					on:click={|doc, ev| row_button(doc, ev, RowAction::Discard)}><i:revert/></button>
				<button class="ki-act" tabindex="-1"
					title={tr!("git.changes_files.stage_s")}
					on:click={|doc, ev| row_button(doc, ev, RowAction::Stage)}>
					<i:plus/>{tr!("git.changes_files.stage")}
				</button>
			}
		</span>
	);
}

/// Mounts or patches the Path / Full Path / Tree layout toggle inside `parent`.
///
/// On desktop, includes a Sort by Name toggle button (`compact`: icons only).
/// On phone, keeps the 2-way Path / Tree segmented control without the desktop
/// sort button so `.kp-tools` stays compact.
pub fn mount_mode(app: &mut Tern, parent: NodeId, compact: bool) {
	let mode = app.session.settings.git.file_list_mode();
	if crate::view::phone::on(app) {
		let tree = mode == FileListMode::Tree;
		let props = Segmented::default()
			.icon_option("path", Icon::List, tr!("git.changes_files.paths"))
			.icon_option("tree", Icon::Tree, tr!("git.changes_files.folder_tree"))
			.value(if tree { "tree" } else { "path" });
		let seg = ui!(retain &mut app.ui, parent =>
			<Segmented props={props} class="ki-seg" class:compact={compact}
				aria-label={tr!("git.changes_files.file_list_layout")}
				on:action={|doc, _, act| {
					let SegmentedAction::Select(value) = act;
					let tree = value == "tree";
					crate::view::defer(doc, move |app| set_tree(app, tree));
					true
				}}/>
		);
		if !compact {
			let doc = &mut app.ui;
			let &[_, path, tree] = doc.children(seg) else {
				return;
			};
			if doc.children(path).len() == 1 {
				doc.append_text(path, &tr!("git.changes_files.path"));
			}
			if doc.children(tree).len() == 1 {
				doc.append_text(tree, &tr!("git.changes_files.tree"));
			}
		}
		return;
	}
	let sort_by_name = app.session.settings.git.file_sort_by_name;
	let value = match mode {
		FileListMode::Path => "path",
		FileListMode::FullPath => "full",
		FileListMode::Tree => "tree",
	};
	let props = Segmented::default()
		.icon_option("path", Icon::List, tr!("git.changes_files.paths"))
		.icon_option("full", Icon::AlignLeft, tr!("git.changes_files.full_paths"))
		.icon_option("tree", Icon::Tree, tr!("git.changes_files.folder_tree"))
		.value(value);
	let mut seg = NodeId::default();
	ui!(retain &mut app.ui, parent =>
		<div class="ki-mode-bar">
			<Segmented ref={&mut seg} props={props} class="ki-seg" class:compact={compact}
				aria-label={tr!("git.changes_files.file_list_layout")}
				on:action={|doc, _, act| {
					let SegmentedAction::Select(value) = act;
					let mode = match value.as_str() {
						"full" => FileListMode::FullPath,
						"tree" => FileListMode::Tree,
						_ => FileListMode::Path,
					};
					crate::view::defer(doc, move |app| set_mode(app, mode));
					true
				}}/>
			if mode != FileListMode::Tree {
				<button class="icon-btn ki-sort" class:on={sort_by_name}
					aria-pressed={if sort_by_name { "true" } else { "false" }}
					aria-label={tr!("git.changes_files.sort_by_name")}
					title={tr!("git.changes_files.sort_by_name")}
					on:click={|doc: &mut Document, _| {
						crate::view::defer(doc, toggle_sort_by_name);
					}}>
					<i:list-ordered/>
				</button>
			}
		</div>
	);
	if !compact {
		let doc = &mut app.ui;
		let &[_, path, full, tree] = doc.children(seg) else {
			return;
		};
		if doc.children(path).len() == 1 {
			doc.append_text(path, &tr!("git.changes_files.path"));
		}
		if doc.children(full).len() == 1 {
			doc.append_text(full, &tr!("git.changes_files.full_path"));
		}
		if doc.children(tree).len() == 1 {
			doc.append_text(tree, &tr!("git.changes_files.tree"));
		}
	}
}

/// Mounts the desktop inline `Filter files` input with live match count into
/// `slot` for `sheet`.
///
/// Typing updates `lists.filter`, relayouts every list in `sheet`, and updates
/// the counter without disturbing input focus.
pub fn mount_filter(app: &mut Tern, sheet: Sheet, slot: NodeId, matched: usize, total: usize) {
	let query = sheet.lists(app).map_or_default(|l| l.filter.clone());
	let filtering = !query.trim().is_empty();
	let count_text = if filtering {
		format!("{matched}/{total}")
	} else {
		String::new()
	};
	let mut input = NodeId::default();
	ui!(patch &mut app.ui, slot =>
		<div class="ki-filter">
			<i:funnel class="ki-filter-ic"/>
			<input ref={&mut input} class="ki-filter-in"
				type="text"
				placeholder={tr!("git.changes_files.filter_files")}
				aria-label={tr!("git.changes_files.filter_files")}
				autocomplete="off"
				spellcheck="false"
				on:input={move |doc: &mut Document, ev: &mut Event| {
					let value = doc.input_value(ev.current).to_owned();
					crate::view::defer(doc, move |app| set_filter(app, sheet, value));
				}}
				on:keydown={move |doc: &mut Document, ev: &mut Event| {
					if ev.key == Some(Key::Escape) && !doc.input_value(ev.current).is_empty() {
						ev.prevent();
						ev.stop();
						doc.set_input_value(ev.current, "");
						crate::view::defer(doc, move |app| set_filter(app, sheet, String::new()));
					}
				}}/>
			if filtering {
				<span class="ki-filter-cnt">{count_text}</span>
				<button class="icon-btn ki-filter-x"
					aria-label={tr!("git.changes_files.clear_filter")}
					title={tr!("git.changes_files.clear_filter")}
					on:click={move |doc: &mut Document, _| {
						crate::view::defer(doc, move |app| set_filter(app, sheet, String::new()));
					}}><i:x/></button>
			}
		</div>
	);
	if app.ui.contains(input)
		&& app.ui.focused() != Some(input)
		&& app.ui.input_value(input) != query
	{
		app.ui.set_input_value(input, &query);
	}
}

/// Updates `sheet`'s file filter, relayouts all its lists, and refreshes the
/// match counter badge in place.
fn set_filter(app: &mut Tern, sheet: Sheet, query: String) {
	if let Some(lists) = sheet.lists_mut(app) {
		if lists.filter == query {
			return;
		}
		lists.filter = query;
	}
	relayout(app, sheet);
	app.render();
}

/// A working-tree list whose counts each show their kind of change alone
/// in it ([`RepoSession::toggle_only`]).
pub struct Pick {
	/// The repository.
	pub root:  Place,
	/// The list: [`Scope::Unstaged`] or [`Scope::Staged`].
	pub scope: Scope,
	/// The kind it shows alone now.
	pub only:  Option<Change>,
}

/// Combined line changes, when the list has a nonzero diffstat to show.
pub(super) fn line_totals(entries: &[Entry]) -> Option<Diffstat> {
	let mut stat = Diffstat::default();
	let mut known = false;
	for e in entries {
		known |= e.stats;
		if e.change.is_some() {
			stat.added += e.adds as usize;
			stat.removed += e.dels as usize;
		}
	}
	(known && (stat.added > 0 || stat.removed > 0)).then_some(stat)
}

/// Patches the colored addition and deletion totals into `node`.
pub(super) fn patch_line_totals(doc: &mut Document, node: NodeId, stat: Diffstat) {
	let (plus, minus) = patch_view::diffstat_parts(stat, Zeros::Show);
	ui!(patch doc, node =>
		<span class="ki-lines">
			if let Some(a) = plus.as_deref() { <span class="a">{a}</span> }
			if let Some(d) = minus.as_deref() { <span class="d">{d}</span> }
		</span>
	);
}

/// Mounts or patches the colored `3 modified · 1 added` counts (and line totals
/// when known) into `parent`; with `pick` and more than one kind, each count
/// is a toggle showing its kind alone in that list.
pub fn mount_counts(app: &mut Tern, parent: NodeId, entries: &[Entry], pick: Option<&Pick>) {
	#[derive(Clone, Copy, PartialEq, Eq, Hash)]
	enum Token {
		Empty,
		Sep(Change),
		Kind(Change, bool),
		Lines,
	}
	let counts = counts(entries);
	let pick = pick.filter(|_| counts.len() > 1);
	let stat = line_totals(entries);
	let empty = counts.is_empty().then_some((parent, Token::Empty, 0));
	let lines = stat.map(|_| (parent, Token::Lines, 0));
	let tokens = counts.into_iter().enumerate().flat_map(|(i, (change, n))| {
		let sep = (i != 0).then_some((parent, Token::Sep(change), 0));
		sep.into_iter()
			.chain([(parent, Token::Kind(change, pick.is_some()), n)])
	});
	app.ui.on_action::<CountsPick>(parent, |doc, act| {
		let root = act.root.clone();
		let scope = act.scope.clone();
		let change = act.change;
		crate::view::defer(doc, move |app| {
			app.session
				.repos
				.with(&root, |repo, _| repo.toggle_only(&scope, change));
			touch::haptic(app, Haptic::Selection);
			app.render();
		});
		true
	});
	let patch = |doc: &mut Document, node: NodeId, &token: &Token, n: &usize| match token {
		Token::Empty => {
			ui!(patch doc, node => <span class="ki-none">{tr!("git.changes_files.no_changes")}</span>);
		},
		Token::Sep(_) => {
			ui!(patch doc, node => <span class="sep">"·"</span>);
		},
		Token::Kind(change, _) => {
			let label = change.label();
			let class = format!("ki-kind {}", change.as_str());
			if let Some(p) = pick {
				let on = p.only == Some(change);
				let title = if on {
					tr!("git.changes_files.show_all_files").into_owned()
				} else {
					tr!("git.changes_files.show_only_label_files", label = &label)
				};
				let act = CountsPick { root: p.root.clone(), scope: p.scope.clone(), change };
				ui!(patch doc, node =>
					<button class={class} class:on={on} aria-pressed={if on { "true" } else { "false" }}
						title={title} on:click={act}><b>{*n}</b>{format!(" {label}")}</button>
				);
			} else {
				ui!(patch doc, node =>
					<span class={class}><b>{*n}</b>{format!(" {label}")}</span>
				);
			}
		},
		Token::Lines => {
			if let Some(stat) = stat {
				patch_line_totals(doc, node, stat);
			}
		},
	};
	app.ui.reconcile_children(
		parent,
		empty.into_iter().chain(tokens).chain(lines),
		|doc, _, key, n| {
			let tag = if matches!(key, Token::Kind(_, true)) {
				Tag::Button
			} else {
				Tag::Span
			};
			let node = doc.create(tag);
			patch(doc, node, key, n);
			node
		},
		patch,
	);
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entry(path: &str) -> Entry {
		Entry::unchanged(path)
	}

	#[test]
	fn changed_file_slot_shows_each_owners_badge_and_clears_it_on_reuse() {
		use crate::session::git::annotations::Set;

		let mut annotations = Annotations::default();
		for (owner, label) in [("z", "Checked"), ("a", "Generated")] {
			annotations.set(owner, Set {
				files: BTreeMap::from([
					(String::from("new.rs"), (String::from(label), Tone::Success)),
					(String::from("same.rs"), (String::from("Hidden"), Tone::Info)),
				]),
				..Set::default()
			});
		}
		annotations.set("staged", Set {
			source: Some(Source::Worktree(Some(
				crate::session::git::annotations::WorktreeSide::Staged,
			))),
			files: BTreeMap::from([(String::from("new.rs"), (String::from("Index"), Tone::Warning))]),
			..Set::default()
		});
		let mut changed = entry("new.rs");
		changed.change = Some(Change::Renamed);
		changed.old_path = Some(String::from("old.rs"));
		let mut data = SlotData {
			source:       Rc::new(ListSource {
				sheet: Sheet::Block(1),
				kind:  ListKind::Staged,
				root:  None,
			}),
			entries:      Rc::new(vec![changed, entry("same.rs")]),
			items:        Rc::new(vec![Item::File { entry: 0, depth: 0 }]),
			marks:        Rc::new(Marks::default()),
			annotations:  Some(annotations),
			badge_source: None,
			tree:         false,
			full_path:    false,
			phone:        false,
			review_id:    None,
		};
		let mut doc = Document::new();
		let host = doc.create(Tag::Div);
		let slot = doc.create(Tag::Div);
		doc.append(doc.body(), host);
		doc.append(host, slot);
		let labels = |doc: &Document| -> Vec<String> {
			doc.query_all(".ki-badge")
				.expect("badge selector")
				.into_iter()
				.map(|node| doc.text_content(node))
				.collect()
		};

		mount_row(&mut doc, &data, host, slot, Some(0));
		assert_eq!(labels(&doc), ["Generated", "Checked"]);

		data.badge_source = Some(Rc::new(Source::Worktree(Some(
			crate::session::git::annotations::WorktreeSide::Staged,
		))));
		mount_row(&mut doc, &data, host, slot, Some(0));
		assert_eq!(labels(&doc), ["Generated", "Index", "Checked"]);

		data.badge_source = None;
		data.annotations.as_mut().unwrap().remove("a");
		mount_row(&mut doc, &data, host, slot, Some(0));
		assert_eq!(labels(&doc), ["Checked"]);

		Rc::get_mut(&mut data.items).unwrap()[0] = Item::File { entry: 1, depth: 0 };
		mount_row(&mut doc, &data, host, slot, Some(0));
		assert!(
			doc.query_all(".ki-badges")
				.expect("badge group selector")
				.is_empty()
		);
	}

	fn labels(items: &[Item], entries: &[Entry]) -> Vec<String> {
		items
			.iter()
			.map(|item| match item {
				Item::Folder { label, depth, closed, count, .. } => {
					format!(
						"{}{label}/ ({count}){}",
						"  ".repeat(usize::from(*depth)),
						if *closed { " +" } else { "" }
					)
				},
				Item::File { entry, depth } => {
					format!(
						"{}{}",
						"  ".repeat(usize::from(*depth)),
						fmt::split_path(&entries[*entry].path).1
					)
				},
			})
			.collect()
	}

	#[test]
	fn flat_mode_sorts_by_path() {
		let entries = vec![entry("src/b.rs"), entry("README.md"), entry("src/a.rs")];
		let items = flatten(&entries, false, "c:", &Keys::default(), "");
		let order: Vec<&str> = items
			.iter()
			.map(|i| match i {
				Item::File { entry, depth: 0 } => entries[*entry].path.as_str(),
				_ => panic!("flat mode has only top-level files"),
			})
			.collect();
		assert_eq!(order, ["README.md", "src/a.rs", "src/b.rs"]);
	}

	#[test]
	fn tree_puts_folders_first_and_compacts_single_child_chains() {
		let entries = vec![
			entry("crates/tern/src/view/inspector.rs"),
			entry("crates/tern/src/view/graph.rs"),
			entry("crates/tern/styles/inspector.css"),
			entry("Cargo.toml"),
			entry("docs/guide/intro.md"),
		];
		let items = flatten(&entries, true, "c:", &Keys::default(), "");
		assert_eq!(labels(&items, &entries), [
			"crates/tern/ (3)",
			"  src/view/ (2)",
			"    graph.rs",
			"    inspector.rs",
			"  styles/ (1)",
			"    inspector.css",
			"docs/guide/ (1)",
			"  intro.md",
			"Cargo.toml",
		]);
	}

	#[test]
	fn closed_folders_hide_their_contents_by_prefixed_key() {
		let entries = vec![entry("a/x.rs"), entry("a/b/y.rs"), entry("a/b/z.rs"), entry("c.rs")];
		let closed = Keys::from_iter([String::from("u:a/b")]);
		let items = flatten(&entries, true, "u:", &closed, "");
		assert_eq!(labels(&items, &entries), ["a/ (3)", "  b/ (2) +", "  x.rs", "c.rs"]);
		// Another list's prefix does not collapse it.
		let items = flatten(&entries, true, "s:", &closed, "");
		assert_eq!(items.len(), 6);
	}

	#[test]
	fn the_filter_keeps_matching_paths_in_either_layout() {
		let entries =
			vec![entry("crates/acpchat/src/a.rs"), entry("crates/app/b.rs"), entry("Cargo.toml")];
		let flat = flatten(&entries, false, "u:", &Keys::default(), " ACP ");
		assert_eq!(labels(&flat, &entries), ["a.rs"]);
		let tree = flatten(&entries, true, "u:", &Keys::default(), "acp");
		assert_eq!(labels(&tree, &entries), ["crates/acpchat/src/ (1)", "  a.rs"]);
	}

	#[test]
	fn counts_order_by_frequency_and_skip_unchanged() {
		let mut entries = vec![entry("same.rs")];
		for (path, change) in [
			("a", Change::Added),
			("b", Change::Modified),
			("c", Change::Modified),
			("d", Change::Deleted),
			("e", Change::Modified),
		] {
			let mut e = entry(path);
			e.change = Some(change);
			entries.push(e);
		}
		assert_eq!(counts(&entries), [
			(Change::Modified, 3),
			(Change::Added, 1),
			(Change::Deleted, 1)
		]);
	}

	#[test]
	fn sort_by_name_orders_by_basename_and_filter_count_tracks_matches() {
		let entries =
			vec![entry("z/alpha.rs"), entry("a/zeta.rs"), entry("m/Beta.rs"), entry("b/alpha.rs")];
		let by_name =
			flatten_with(&entries, FileListMode::FullPath, true, "u:", &Keys::default(), "");
		let paths: Vec<&str> = by_name
			.iter()
			.map(|item| match item {
				Item::File { entry, depth: 0 } => entries[*entry].path.as_str(),
				_ => panic!("full path mode is flat"),
			})
			.collect();
		assert_eq!(paths, ["b/alpha.rs", "z/alpha.rs", "m/Beta.rs", "a/zeta.rs"]);
		assert_eq!(filter_count(&entries, ""), (4, 4));
		assert_eq!(filter_count(&entries, "ALPHA"), (2, 4));
		assert_eq!(filter_count(&entries, "missing"), (0, 4));
	}
}
