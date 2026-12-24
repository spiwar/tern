//! The Files pane's keyboard and pointer: navigation, selection,
//! type-ahead, opening and the tree-scoped chords (the table is
//! `view/keys.rs`'s module doc).
//!
//! Handlers are attached once to the pane (delegation): a row is found
//! from the event target through the rows' virtual container
//! (`Document::item_index`), so rows carry no closures of their own.

use stencil_files::{
	listing::Flags,
	model::{Load, NodeIx},
	proto::Prio,
};
use stencil_kit::{SelectMode, TYPE_AHEAD_MS};
use stencil_ui::{EventKind, Key, Modifiers, NodeId, PointerButton, PointerType};

use super::{FileRef, Tern, activate, file::Where, focus_rows, has_focus};
use crate::filetree::{self, DEEP_LIMIT, set_row_open};

/// Whether the type-ahead buffer is currently empty, mirrored onto `root`.
struct TypeAheadEmpty(bool);

/// Attaches the pane's handlers.
pub fn attach(app: &mut Tern) {
	let (root, body, input, items) =
		(app.tree.root, super::body(app), super::input_node(app), super::items(app));
	let path = app.tree.path_node(&app.ui);
	let doc = &mut app.ui;
	doc.set_state(root, TypeAheadEmpty(true));
	// The rows fill themselves; hovering only arms a prefetch.
	doc.on(body, EventKind::Scroll, |doc, _| {
		crate::view::defer_tracked(doc, super::rows::scrolled);
	});
	doc.on(body, EventKind::PointerDown, move |doc, ev| {
		let row = items.and_then(|it| doc.item_index(it, ev.target));
		let button = ev.button;
		let mods = ev.mods;
		let touch = ev.pointer.kind == PointerType::Touch;
		let (x, y) = (ev.x, ev.y);
		let on_chevron = doc.closest(ev.target, ".tw").is_some();
		let segment = doc.closest(ev.target, ".seg").and_then(|n| {
			doc.attr(n, "data-seg")
				.and_then(|v| v.text())
				.and_then(|t| t.parse::<u16>().ok())
		});
		if row.is_none() {
			if button == PointerButton::Secondary {
				ev.stop();
			}
		} else if button == PointerButton::Secondary || (cfg!(target_os = "macos") && mods.secondary)
		{
			ev.stop();
			ev.prevent();
		} else if button == PointerButton::Auxiliary
			|| (button == PointerButton::Primary && on_chevron)
		{
			ev.prevent();
		}
		crate::view::defer(doc, move |app| {
			press(app, row, button, mods, touch, x, y, on_chevron, segment);
		});
	});
	doc.on(body, EventKind::DblClick, move |doc, ev| {
		let row = items.and_then(|it| doc.item_index(it, ev.target));
		let on_chevron = doc.closest(ev.target, ".tw").is_some();
		crate::view::defer(doc, move |app| double_click(app, row, on_chevron));
	});
	doc.on(body, EventKind::Click, move |doc, ev| {
		if ev.button != PointerButton::Primary
			|| ev.clicks > 1
			|| ev.mods.primary
			|| ev.mods.shift
			|| ev.mods.secondary
		{
			return;
		}
		if doc.closest(ev.target, ".tw").is_some() || doc.closest(ev.target, ".seg").is_some() {
			return;
		}
		let Some(i) = items.and_then(|it| doc.item_index(it, ev.target)) else {
			return;
		};
		let deep = ev.mods.alt;
		crate::view::defer(doc, move |app| click(app, i, deep));
	});
	doc.on(body, EventKind::PointerMove, move |doc, ev| {
		let row = items.and_then(|it| doc.item_index(it, ev.target));
		crate::view::defer_tracked(doc, move |app| hover(app, row));
	});
	super::flyout::attach(app);
	let doc = &mut app.ui;
	doc.on(body, EventKind::ForceClick, move |doc, ev| {
		if let Some(i) = items.and_then(|it| doc.item_index(it, ev.target)) {
			ev.prevent();
			crate::view::defer(doc, move |app| {
				select_only(app, i);
				activate(app, i, Where::Glimpse, false);
			});
		}
	});
	doc.on(path, EventKind::PointerDown, |doc, ev| {
		let Some(i) = doc
			.closest(ev.target, ".ft-seg")
			.and_then(|seg| doc.attr(seg, "data-row"))
			.and_then(|v| v.text())
			.and_then(|t| t.parse::<usize>().ok())
		else {
			return;
		};
		// The folder folds as a press on its row does (⌥: its folders
		// within too), and its row comes back below the line, selected.
		ev.prevent();
		let deep = ev.mods.alt;
		crate::view::defer(doc, move |app| {
			toggle_row(app, i, deep);
			select_only(app, i);
			focus_rows(app);
		});
	});
	doc.on(root, EventKind::KeyDown, move |doc, ev| {
		let Some(key) = ev.key else { return };
		if doc.closest(ev.target, "input").is_some()
			|| doc.has_class(root, "t-changes")
			|| doc.has_class(root, "t-refs")
		{
			return;
		}
		// A header button or page tab keeps its own keys (⏎/Space click it, the
		// tab strip's arrows rove); Esc still leaves the pane.
		if doc.closest(ev.target, "button").is_some() {
			if key == Key::Escape && ev.mods == Modifiers::default() {
				ev.prevent();
				ev.stop();
				crate::view::defer(doc, |app| {
					escape(app);
				});
			}
			return;
		}
		// The keymap's focus keys (⌥⌘ arrows) move focus out of the pane, not
		// the tree's cursor (`commands::focus_dir`).
		if let Some(press) = ev.key_press() {
			let km = crate::view::keymap::current();
			if stencil_ui::Shortcut::pressed(&press).any(|s| {
				km.get(&[s])
					.iter()
					.any(|a| matches!(a, crate::view::keymap::Action::Focus(_)))
			}) {
				return;
			}
		}
		let ta_empty = doc.state::<TypeAheadEmpty>(root).is_none_or(|t| t.0);
		if !will_handle_key(key, ev.mods, ta_empty) {
			return;
		}
		ev.prevent();
		ev.stop();
		let mods = ev.mods;
		let now = ev.time;
		crate::view::defer(doc, move |app| {
			app.tree.keyed = true;
			tree_key(app, key, mods, now);
			app.tree.keyed = false;
		});
	});
	doc.on(root, EventKind::FocusIn, |doc, _| {
		crate::view::defer(doc, super::sync_rows);
	});
	doc.on(root, EventKind::FocusOut, move |doc, _| {
		if doc
			.focused()
			.is_some_and(|f| f == root || doc.ancestors(f).any(|a| a == root))
		{
			return;
		}
		crate::view::defer(doc, |app| {
			end_type_ahead(app);
			app.tree.filter_on = false;
			super::sync(app);
		});
	});
	doc.on(input, EventKind::Input, |doc, ev| {
		let query = doc.input_value(ev.target).to_owned();
		crate::view::defer(doc, move |app| {
			filetree::set_filter(&mut app.session, &query);
			super::sync(app);
		});
	});
	doc.on(input, EventKind::KeyDown, |doc, ev| {
		let Some(key) = ev.key else { return };
		if matches!(key, Key::Down | Key::Enter | Key::Escape) {
			ev.prevent();
			ev.stop();
			let primary = ev.mods.primary;
			crate::view::defer(doc, move |app| filter_key(app, key, primary));
		}
	});
}

/// The element showing row `i`, when mounted.
fn row_node(app: &Tern, i: usize) -> Option<NodeId> {
	app.ui.item_element(super::items(app)?, i)
}

/// Rows shown now.
fn len(app: &Tern) -> usize {
	app.session
		.files
		.root()
		.map_or_default(|r| r.shown().1.len())
}

/// The cursor row.
pub fn cursor(app: &Tern) -> Option<usize> {
	app.session.files.root().and_then(|r| {
		let (tree, flat, sel) = r.shown();
		sel.cursor().and_then(|&key| flat.find(tree, key))
	})
}

/// Selects row `i` alone (cursor and anchor).
pub fn select_only(app: &mut Tern, i: usize) {
	if let Some(root) = app.session.files.root_mut() {
		let (_, flat, sel) = root.shown_mut();
		if let Some(row) = flat.get(i) {
			sel.select_only(row.tail);
		}
	}
	after_move(app, i);
}

/// After the cursor moved to `i`: redraw, keep it in view and focused.
pub(super) fn after_move(app: &mut Tern, i: usize) {
	super::sync(app);
	let focus = has_focus(app) || app.ui.focused().is_none();
	if focus && let Some(node) = row_node(app, i) {
		app.ui.focus(node);
	}
	super::scroll_to_focus(app, i, false, focus);
}

/// A press on a row: select (⌘ toggles, ⇧ extends), folders toggle, the
/// chevron toggles without selecting; secondary opens the menu; middle
/// opens in the background. A finger's press arms no drag: a swipe over
/// the rows scrolls them instead of moving files.
#[expect(clippy::too_many_arguments, reason = "deferred pointerdown event snapshot")]
fn press(
	app: &mut Tern,
	row: Option<usize>,
	button: PointerButton,
	mods: Modifiers,
	touch: bool,
	x: f32,
	y: f32,
	on_chevron: bool,
	segment: Option<u16>,
) {
	let Some(i) = row else {
		// Empty area: focus the tree; a secondary press opens its menu.
		if button == PointerButton::Secondary {
			super::menu::area(app, x, y);
		} else {
			focus_rows(app);
		}
		return;
	};
	let secondary =
		button == PointerButton::Secondary || (cfg!(target_os = "macos") && mods.secondary);
	if secondary {
		let selected = app.session.files.root().is_some_and(|r| {
			let (_, flat, sel) = r.shown();
			flat.get(i).is_some_and(|row| sel.contains(&row.tail))
		});
		if !selected {
			select_only(app, i);
		}
		super::menu::rows(app, x, y);
		return;
	}
	if button == PointerButton::Auxiliary {
		activate(app, i, Where::Default, false);
		return;
	}
	if button != PointerButton::Primary {
		return;
	}
	if !touch {
		super::drag::arm(app, i, button, mods, x, y);
	}
	if on_chevron {
		toggle_row(app, i, mods.alt);
		focus_rows(app);
		return;
	}
	let mode = SelectMode::of(mods);
	if mode != SelectMode::Replace {
		if let Some(root) = app.session.files.root_mut() {
			let (_, flat, sel) = root.shown_mut();
			if let Some(row) = flat.get(i) {
				let keys: Vec<_> = flat.rows().iter().map(|r| r.tail).collect();
				sel.click(row.tail, &keys, mode);
			}
		}
		after_move(app, i);
		return;
	}
	select_only(app, i);
	if let Some(k) = segment {
		// A compact chain's segment: act on that folder.
		segment_click(app, i, k);
		return;
	}
	// Folders toggle and files preview on the click: a press that turns
	// into a drag must neither fold its folder nor show its file first.
	focus_rows(app);
}

/// A click on segment `k` of compact row `i`: the last segment acts as
/// the row (toggles it); an earlier one becomes what the row's menu and
/// operations act on (that folder), with the segment highlighted.
fn segment_click(app: &mut Tern, i: usize, k: u16) {
	let target = app
		.session
		.files
		.root()
		.and_then(|root| root.flat.get(i))
		.filter(|row| k < row.span)
		.map(|row| row.tail);
	if let Some(tail) = target {
		app.tree.segment = Some((tail, k));
		super::sync_rows(app);
	} else {
		app.tree.segment = None;
		toggle_row(app, i, false);
	}
	focus_rows(app);
}

/// A click on a row (not its chevron or a compact segment, which the
/// press handled): a folder toggles (⌥ recursively); a file glimpses
/// (with Click opens files on).
fn click(app: &mut Tern, i: usize, deep: bool) {
	match super::row_path(app, i) {
		Some((_, _, true)) => toggle_row(app, i, deep),
		Some((host, path, false)) if app.session.settings.file_tree.preview_click => {
			// Its hover card, when one shows, grows into the glimpse.
			super::flyout::promote(app, &FileRef { host, path });
			activate(app, i, Where::Glimpse, false);
			focus_rows(app);
		},
		Some((_, _, false)) => super::flyout::dismiss(app),
		None => {},
	}
}

/// Double click: a file opens pinned and takes focus.
fn double_click(app: &mut Tern, row: Option<usize>, on_chevron: bool) {
	let Some(i) = row else { return };
	if on_chevron {
		return;
	}
	if let Some((_, _, false)) = super::row_path(app, i) {
		activate(app, i, Where::Default, true);
	}
}

/// The pointer resting on a closed folder prefetches its listing.
fn hover(app: &mut Tern, row: Option<usize>) {
	let Some(i) = row else {
		app.tree.hover = None;
		return;
	};
	let node = app.session.files.root().and_then(|r| {
		let (tree, flat, _) = r.shown();
		flat
			.get(i)
			.map(|row| row.tail)
			.filter(|&n| tree.kind(n).is_dir() && tree.load(n) == Load::Unloaded)
	});
	let now = app.ui.now;
	match (node, app.tree.hover) {
		(Some(n), Some((h, _))) if n == h => {},
		(Some(n), _) => {
			app.tree.hover = Some((n, now));
			let body = super::body(app);
			app.ui.debounce(body, 250.0, move |doc| {
				doc.emit(body, super::TreeAction::Prefetch(n));
			});
		},
		(None, _) => app.tree.hover = None,
	}
	// Tooltip: the full relative path, set on hover only; a file's hover
	// card names it instead.
	if let Some(node) = row_node(app, i) {
		if let Some(old) = app.tree.titled.replace(node).filter(|&old| old != node) {
			app.ui.remove_attr(old, "title");
		}
		let card =
			!super::flyout::blocked(app) && matches!(super::row_path(app, i), Some((.., false)));
		if card {
			app.ui.remove_attr(node, "title");
		} else {
			set_title(app, node, i);
		}
	}
}

/// Sets row `i`'s tooltip on its element `node`: the entry's relative path
/// and git state.
pub(super) fn set_title(app: &mut Tern, node: NodeId, i: usize) {
	let title = app.session.files.root().and_then(|r| {
		let (tree, flat, _) = r.shown();
		flat.get(i).map(|row| {
			let mut t = String::from_utf8_lossy_owned(tree.rel(row.tail));
			if tree.flags(row.node).has(Flags::IGNORED) {
				t.push_str(" · ignored");
			}
			let st = if tree.kind(row.tail).is_dir() {
				tree.aggregate(row.tail)
			} else {
				tree.status(row.tail)
			};
			let word = st.localized_word();
			if !word.is_empty() {
				t.push_str(" · ");
				t.push_str(&word);
			}
			t
		})
	});
	match title {
		Some(title) => app.ui.set_attr(node, "title", title),
		None => app.ui.remove_attr(node, "title"),
	}
}

/// Opens or closes row `i`'s folder (`deep`: its folders too, not into
/// ignored ones, at most [`DEEP_LIMIT`] new rows).
pub fn toggle_row(app: &mut Tern, i: usize, deep: bool) {
	let now = app.ui.now;
	let view = filetree::view_of(&app.session.settings.file_tree);
	let files = &mut app.session.files;
	let Some(root) = files.root_mut() else { return };
	let filtering = root.filtering();
	let (tree, flat, _) = root.shown_mut();
	let Some(row) = flat.get(i) else { return };
	if !tree.kind(row.tail).is_dir() {
		return;
	}
	let open = tree.is_open(row.tail);
	if filtering {
		// Filter results are all open: toggling hides a folder's results.
		set_row_open(tree, row, !open);
		if open {
			flat.collapse(i);
		} else {
			flat.expand(tree, view, i);
		}
		root.follow_splices();
		files.generation += 1;
		app.render_files();
		return;
	}
	if open {
		set_row_open(&mut root.tree, row, false);
		if deep {
			close_deep(&mut root.tree, row.tail);
		}
		root.collapsed_at.insert(row.tail, now);
		root.flat.collapse(i);
		root.follow_splices();
	} else {
		set_row_open(&mut root.tree, row, true);
		if deep {
			root.deep = (std::collections::HashSet::from([row.tail]), DEEP_LIMIT);
			open_deep(root, row.tail, view);
		}
		if root.tree.load(row.tail) == Load::Loaded {
			let n = root.flat.expand(&root.tree, view, i);
			root.follow_splices();
			if deep && n >= DEEP_LIMIT {
				let (text, sub) = filetree::deep_stopped();
				stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Info, text, &sub);
			}
		} else {
			let tail = row.tail;
			files.list(tail, Prio::Visible);
		}
		// Unlisted folders the deep open reached.
		if deep {
			let asks: Vec<NodeIx> = app.session.files.root().map_or_default(|r| {
				r.deep
					.0
					.iter()
					.copied()
					.filter(|&n| r.tree.load(n) != Load::Loaded)
					.collect()
			});
			for n in asks {
				app.session.files.list(n, Prio::Visible);
			}
		}
	}
	app.session.files.generation += 1;
	app.render_files();
}

/// Opens every listed, not ignored folder under `dir` (⌥→), marking the
/// unlisted ones to cascade as they list.
fn open_deep(root: &mut filetree::Root, dir: NodeIx, view: stencil_files::model::View) {
	let mut stack = vec![dir];
	let mut budget = DEEP_LIMIT;
	while let Some(at) = stack.pop() {
		root.tree.set_open(at, true);
		if root.tree.load(at) != Load::Loaded {
			root.deep.0.insert(at);
			continue;
		}
		let kids = root.tree.kids(at).len();
		if kids > budget {
			break;
		}
		budget -= kids;
		for &k in root.tree.kids(at) {
			if root.tree.kind(k).is_dir()
				&& view.shows(&root.tree, k)
				&& !root.tree.flags(k).has(Flags::IGNORED)
			{
				stack.push(k);
			}
		}
	}
	root.deep.1 = budget;
}

/// Closes every folder under `dir` (⌥←).
fn close_deep(tree: &mut stencil_files::model::Tree, dir: NodeIx) {
	let mut stack = vec![dir];
	while let Some(at) = stack.pop() {
		tree.set_open(at, false);
		for &k in tree.kids(at) {
			if tree.is_open(k) {
				stack.push(k);
			}
		}
	}
}

/// Keys in the filter field: ↓ into the results, ⏎ opens the best match,
/// Esc clears then leaves.
fn filter_key(app: &mut Tern, key: Key, primary: bool) {
	match key {
		Key::Down => focus_rows(app),
		Key::Enter => {
			if let Some(i) = cursor(app) {
				let how = if primary {
					Where::Beside
				} else {
					Where::Default
				};
				activate(app, i, how, true);
			}
		},
		Key::Escape => escape_filter(app),
		_ => {},
	}
}

/// Esc in the filter: clears the query (the real tree reveals the result
/// that had the cursor), else leaves the field.
fn escape_filter(app: &mut Tern) {
	let input = super::input_node(app);
	if app.ui.input_value(input).is_empty() {
		app.tree.filter_on = false;
		focus_rows(app);
		return;
	}
	let target = app.session.files.root().and_then(|r| {
		let f = r.filter.as_ref().filter(|f| f.answered)?;
		let key = *f.sel.cursor()?;
		Some(f.tree.rel(key))
	});
	app.ui.set_input_value(input, "");
	filetree::set_filter(&mut app.session, "");
	if let Some(rel) = target {
		filetree::reveal(&mut app.session, rel, true);
	} else if let Some(scroll) = app.session.files.root().map(|r| r.scroll) {
		let (body, to) = (super::body(app), scroll * super::zoom::factor(app));
		app.ui.set_scroll(body, 0.0, to);
	}
	app.tree.filter_on = true;
	super::sync(app);
}

/// Opens the filter (⌘F or /).
pub fn open_filter(app: &mut Tern) {
	end_type_ahead(app);
	app.tree.filter_on = true;
	super::sync(app);
	let input = super::input_node(app);
	app.ui.focus(input);
	app.ui.select_input(input);
}

/// Whether [`tree_key`] handles `(key, m)` so the synchronous `KeyDown` handler
/// knows whether to stop/prevent the event before deferring.
fn will_handle_key(key: Key, m: Modifiers, ta_empty: bool) -> bool {
	let (cmd, shift, alt, ctrl) = (m.primary, m.shift, m.alt, m.secondary);
	match key {
		Key::Down
		| Key::Up
		| Key::Right
		| Key::Left
		| Key::Home
		| Key::End
		| Key::PageDown
		| Key::PageUp
		| Key::Enter
		| Key::Escape => true,
		Key::Backspace if cmd => true,
		Key::Delete if !cmd && !alt && !ctrl => true,
		Key::F(2) if !cmd => true,
		Key::Char(c) if cmd => {
			!ctrl
				&& match c.to_ascii_lowercase() {
					'a' | 'f' | 'c' | 'x' | 'v' | 'z' => true,
					// Only New File and New Folder belong to the tree. Leave
					// Alt-modified N to the window's configured bindings.
					'n' => !alt,
					'w' => !shift && !alt,
					't' => !shift,
					'r' => alt,
					'o' | '.' | '>' => shift,
					_ => false,
				}
		},
		Key::Space | Key::Char(' ') if ta_empty => true,
		Key::Space if !ctrl && !alt => true,
		Key::Char('/') if ta_empty && !ctrl => true,
		Key::Char(_) if !ctrl && !alt => true,
		_ => false,
	}
}

/// A key the tree handles; `false` leaves it to the global table.
fn tree_key(app: &mut Tern, key: Key, m: Modifiers, now: f64) -> bool {
	let n = len(app);
	let cur = cursor(app);
	let (cmd, shift, alt, ctrl) = (m.primary, m.shift, m.alt, m.secondary);
	let step = |app: &mut Tern, to: usize, extend: bool| {
		if let Some(root) = app.session.files.root_mut() {
			let (_, flat, sel) = root.shown_mut();
			if let Some(row) = flat.get(to) {
				if extend {
					let keys: Vec<_> = flat.rows().iter().map(|r| r.tail).collect();
					sel.extend_to(row.tail, &keys);
				} else {
					sel.select_only(row.tail);
				}
			}
		}
		after_move(app, to);
		if !extend {
			super::follow_glimpse(app, to);
		}
	};
	match key {
		Key::Down if !cmd && !alt => {
			let to = cur.map_or_default(|c| (c + 1).min(n.saturating_sub(1)));
			if n > 0 {
				step(app, to, shift);
			}
			true
		},
		Key::Up if !cmd && !alt => {
			let to = cur.map_or_default(|c| c.saturating_sub(1));
			if n > 0 {
				step(app, to, shift);
			}
			true
		},
		Key::Down | Key::Up if alt && !cmd => {
			if let Some(c) = cur
				&& let Some(to) = sibling(app, c, matches!(key, Key::Down))
			{
				step(app, to, shift);
			}
			true
		},
		Key::Down | Key::Up if cmd && shift && !alt && super::order::manual(app) => {
			super::order::move_selection(app, key == Key::Down);
			true
		},
		Key::Up if cmd => {
			if let Some(c) = cur
				&& let Some(p) = parent_row(app, c)
			{
				step(app, p, false);
			}
			true
		},
		Key::Down if cmd => {
			if let Some(c) = cur {
				open_selection(app, Where::Default, true);
				let _ = c;
			}
			true
		},
		Key::Right if cmd => {
			expand_all(app);
			true
		},
		Key::Left if cmd => {
			super::collapse_all(app);
			true
		},
		Key::Right => {
			let Some(c) = cur else { return true };
			let Some((_, _, dir)) = super::row_path(app, c) else {
				return true;
			};
			if !dir {
				return true;
			}
			let open = row_open(app, c);
			if alt || !open {
				if !open || alt {
					toggle_row(app, c, alt);
				}
			} else if c + 1 < len(app) && is_child(app, c) {
				step(app, c + 1, false);
			}
			true
		},
		Key::Left => {
			let Some(c) = cur else { return true };
			if row_open(app, c) {
				toggle_row(app, c, alt);
			} else if let Some(p) = parent_row(app, c) {
				step(app, p, false);
			}
			true
		},
		Key::Home => {
			if n > 0 {
				step(app, 0, shift);
			}
			true
		},
		Key::End => {
			if n > 0 {
				step(app, n - 1, shift);
			}
			true
		},
		Key::PageDown | Key::PageUp => {
			let page = super::items(app).map_or(10, |items| {
				stencil_kit::rows::visible(&app.ui, items, super::body(app))
					.len()
					.max(2)
					- 1
			});
			let to = match key {
				Key::PageDown => cur.map_or_default(|c| (c + page).min(n.saturating_sub(1))),
				_ => cur.map_or_default(|c| c.saturating_sub(page)),
			};
			if n > 0 {
				step(app, to, shift);
			}
			true
		},
		Key::Enter if cmd && alt => {
			open_selection(app, Where::Tab, true);
			true
		},
		Key::Enter if cmd => {
			open_selection(app, Where::Beside, true);
			true
		},
		Key::Enter if alt => {
			super::ops::insert_paths(app);
			true
		},
		Key::Enter if shift => {
			super::ops::cd_here(app);
			true
		},
		Key::Enter => {
			if let Some(c) = cur {
				match super::row_path(app, c) {
					Some((_, _, true)) => toggle_row(app, c, false),
					Some(_) => open_selection(app, Where::Default, true),
					None => {},
				}
			}
			true
		},
		Key::Escape => escape(app),
		Key::Backspace if cmd => {
			super::ops::trash_selection(app);
			true
		},
		Key::Delete if !cmd && !alt && !ctrl => {
			if shift {
				super::ops::delete_selection(app);
			} else {
				super::ops::trash_selection(app);
			}
			true
		},
		Key::F(2) if !cmd => {
			super::ops::rename_cursor(app);
			true
		},
		Key::Char(c) if cmd => cmd_char(app, c, shift, alt, ctrl),
		Key::Space | Key::Char(' ') if app.tree.ta_buf.buffer().is_empty() => {
			if let Some(c) = cur {
				super::ops::toggle_glimpse(app, c);
			}
			true
		},
		Key::Space if !ctrl && !alt => {
			type_ahead(app, ' ', now);
			true
		},
		Key::Char('/') if app.tree.ta_buf.buffer().is_empty() && !ctrl => {
			open_filter(app);
			true
		},
		Key::Char(ch) if !ctrl && !alt => {
			type_ahead(app, ch, now);
			true
		},
		_ => false,
	}
}

/// ⌘ chords with tree focus.
fn cmd_char(app: &mut Tern, c: char, shift: bool, alt: bool, ctrl: bool) -> bool {
	if ctrl {
		return false;
	}
	match c.to_ascii_lowercase() {
		'a' => {
			if let Some(root) = app.session.files.root_mut() {
				let (_, flat, sel) = root.shown_mut();
				let keys: Vec<_> = flat.rows().iter().map(|r| r.tail).collect();
				sel.select_all(&keys);
			}
			super::sync(app);
			true
		},
		'f' => {
			open_filter(app);
			true
		},
		'c' if alt => {
			super::ops::copy_paths(app, shift);
			true
		},
		'c' => {
			super::ops::copy(app, false);
			true
		},
		'x' => {
			super::ops::copy(app, true);
			true
		},
		'v' => {
			super::ops::paste(app);
			true
		},
		'z' => {
			super::ops::undo(app, shift);
			true
		},
		'n' if !alt => {
			super::ops::new_entry(app, shift);
			true
		},
		't' if !shift => {
			super::ops::new_tab_here(app);
			true
		},
		'r' if alt => {
			super::ops::reveal_in_finder(app);
			true
		},
		'o' if shift => {
			super::open_folder(app);
			true
		},
		'.' | '>' if shift => {
			app.session.settings.file_tree.hidden = !app.session.settings.file_tree.hidden;
			app.session.save_settings();
			app.render();
			true
		},
		'w' if !shift && !alt => {
			super::toggle(app);
			true
		},
		_ => false,
	}
}

/// Esc: one layer at a time — a pane's drag, the glimpse, the cut,
/// multi-selection to the cursor, the filter, then focus back to the
/// focused block.
fn escape(app: &mut Tern) -> bool {
	if crate::view::panedrag::cancel(app) || crate::view::glimpse::escape(app) {
		return true;
	}
	if app.session.files.cut.take().is_some() {
		app.session.files.generation += 1;
		super::sync(app);
		return true;
	}
	let many = app
		.session
		.files
		.root()
		.is_some_and(|r| r.shown().2.len() > 1);
	if many {
		if let Some(root) = app.session.files.root_mut() {
			root.shown_mut().2.clear_to_cursor();
		}
		super::sync(app);
		return true;
	}
	if app.session.files.root().is_some_and(|r| r.filter.is_some()) {
		escape_filter(app);
		return true;
	}
	app.ui.blur();
	app.render();
	super::super::stage::focus_grid(app);
	true
}

/// Types into the type-ahead buffer and moves to the next matching row.
fn type_ahead(app: &mut Tern, ch: char, now: f64) {
	app.tree.ta_buf.expire(now);
	app.tree.ta_buf.push(ch, now);
	let root = app.tree.root;
	app.ui
		.set_state(root, TypeAheadEmpty(app.tree.ta_buf.buffer().is_empty()));
	let cur = cursor(app).unwrap_or(0);
	let found = app.session.files.root().and_then(|r| {
		let (tree, flat, _) = r.shown();
		find_prefix(&app.tree.ta_buf, flat.len(), cur, |i| {
			flat.get(i).map(|row| tree.name_str(row.node))
		})
	});
	app.tree.ta_miss = found.is_none();
	if let Some(i) = found {
		select_only(app, i);
	} else {
		super::sync(app);
		app.system.beep();
	}
	// The last key's timer ends the buffer (a later key re-arms it); the
	// frame clock may lag the timer, so the deadline decides, not `now`.
	if let Some(deadline) = app.tree.ta_buf.deadline() {
		app.ui.debounce(root, TYPE_AHEAD_MS, move |doc| {
			doc.emit(root, super::TreeAction::EndTypeAhead(deadline));
		});
	}
}

/// Empties the type-ahead buffer and hides its chip.
pub(super) fn end_type_ahead(app: &mut Tern) {
	if app.tree.ta_buf.buffer().is_empty() && !app.tree.ta_miss {
		return;
	}
	app.tree.ta_buf.clear();
	app.tree.ta_miss = false;
	let root = app.tree.root;
	app.ui.set_state(root, TypeAheadEmpty(true));
	super::sync(app);
}

/// Type-ahead's next row among `n` from `from` whose name starts with the
/// buffer, case-insensitively (Finder: a repeated single character cycles
/// from the row after the cursor; longer buffers include the cursor).
/// Visible rows only: type-ahead never loads anything.
fn find_prefix<'a>(
	ta: &stencil_kit::TypeAhead,
	n: usize,
	from: usize,
	name: impl Fn(usize) -> Option<std::borrow::Cow<'a, str>>,
) -> Option<usize> {
	let buffer = ta.buffer();
	let cycle = ta.is_cycle();
	let first = buffer.chars().next()?;
	let starts = |label: &str| {
		if cycle {
			return label.chars().next().is_some_and(|c| {
				stencil_i18n::search_lowercase(c).eq(stencil_i18n::search_lowercase(first))
			});
		}
		let mut l = label.chars().flat_map(stencil_i18n::search_lowercase);
		buffer
			.chars()
			.flat_map(stencil_i18n::search_lowercase)
			.all(|b| l.next() == Some(b))
	};
	(0..n)
		.map(|k| (from + k + usize::from(cycle)) % n)
		.find(|&i| name(i).is_some_and(|label| starts(&label)))
}

/// Whether row `i`'s folder shows open.
fn row_open(app: &Tern, i: usize) -> bool {
	app.session.files.root().is_some_and(|r| {
		let (tree, flat, _) = r.shown();
		flat
			.get(i)
			.is_some_and(|row| tree.kind(row.tail).is_dir() && tree.is_open(row.tail))
	})
}

/// Whether row `i + 1` is inside row `i`.
fn is_child(app: &Tern, i: usize) -> bool {
	app.session.files.root().is_some_and(|r| {
		let flat = r.shown().1;
		matches!((flat.get(i), flat.get(i + 1)), (Some(a), Some(b)) if b.depth > a.depth)
	})
}

/// The row of row `i`'s folder.
fn parent_row(app: &Tern, i: usize) -> Option<usize> {
	let flat = app.session.files.root()?.shown().1;
	let depth = flat.get(i)?.depth;
	(0..i)
		.rev()
		.find(|&j| flat.get(j).is_some_and(|r| r.depth < depth))
}

/// The next (`down`) or previous sibling of row `i`, skipping subtrees.
fn sibling(app: &Tern, i: usize, down: bool) -> Option<usize> {
	let flat = app.session.files.root()?.shown().1;
	let depth = flat.get(i)?.depth;
	if down {
		let end = flat.subtree_end(i);
		flat.get(end).filter(|r| r.depth == depth).map(|_| end)
	} else {
		(0..i)
			.rev()
			.find(|&j| flat.get(j).is_some_and(|r| r.depth <= depth))
			.filter(|&j| flat.get(j).is_some_and(|r| r.depth == depth))
	}
}

/// ⌘→: opens every listed folder.
fn expand_all(app: &mut Tern) {
	let view = filetree::view_of(&app.session.settings.file_tree);
	if let Some(root) = app.session.files.root_mut() {
		let mut stack = vec![root.tree.root()];
		while let Some(at) = stack.pop() {
			for j in 0..root.tree.kids(at).len() {
				let k = root.tree.kids(at)[j];
				if root.tree.kind(k).is_dir() && root.tree.load(k) == Load::Loaded {
					root.tree.set_open(k, true);
					stack.push(k);
				}
			}
		}
		root.rebuild(view);
		root.sel.clear();
	}
	app.session.files.generation += 1;
	app.render_files();
}

/// Opens the selected files (at most 20) per `how`.
pub fn open_selection(app: &mut Tern, how: Where, focus_editor: bool) {
	let rows = app.session.files.root().map_or_default(filetree::top_most);
	let files: Vec<usize> = rows
		.into_iter()
		.filter(|&i| super::row_path(app, i).is_some_and(|(_, _, d)| !d))
		.collect();
	if files.len() > 20 {
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Info,
			&stencil_i18n::tr!("files_carly.files_input.opened_the_first_20_files"),
			"",
		);
	}
	for (k, i) in files.into_iter().take(20).enumerate() {
		let how = if k == 0 { how } else { Where::Beside };
		activate(app, i, how, focus_editor);
	}
}

impl Tern {
	/// Re-syncs only the Files pane (its own changes don't re-render the
	/// chrome).
	pub fn render_files(&mut self) {
		super::sync(self);
	}
}
