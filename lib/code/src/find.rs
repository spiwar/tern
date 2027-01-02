//! The find bar of the code, hex and rendered Markdown views: floating
//! glass at the view's top-right that drops to the bottom-right when it
//! would cover the current match. It never reflows the view.
//!
//! - Query field, match count (`3 of 1,204`, `100,000+` past the cap), toggles
//!   Aa (case), `ab` (whole word), `.*` (regex), `⌶` (in selection). Where the
//!   text can change, the chevron before the query or ⌥⌘F expands the replace
//!   row (Replace, Replace all ⌥⌘⏎, `$1` in regex replacements, one undo step
//!   for all).
//! - ⏎/⇧⏎ or ⌘G/⇧⌘G step; typing searches incrementally from the caret.
//! - The selection the bar opened on stays tinted while matches are selected in
//!   its place, as long as "in selection" would search it ([`FindBar::scope`]).
//! - Esc closes and keeps the marks for [`FADE_MS`], fading.
//! - ⌃G reuses the bar as a one-field "go to" (a line in code, an offset in
//!   hex).
//!
//! The bar owns the options, the matcher and the results ([`Hits`]: the
//! matches in the viewport, the current match, the streamed count and the
//! scrollbar ticks) and searches the text a view hands it
//! ([`FindBar::search`], [`FindBar::find_next`], [`FindBar::scan`],
//! counting on a worker: [`Count`]): the code view its document, rendered
//! Markdown the text it draws (the Markdown view's find). The hex
//! view searches its bytes itself.
//!
//! The bar's controls emit [`FindAction`] from [`FindBar::root`] via
//! [`Document::emit`]: [`CodeView`] handles them on its own root, and a file
//! editor handles them for its hex view and rendered Markdown.
//!
//! Under a finger (a view inside `.touch`, a phone) the bar docks full
//! width at the view's foot, over the keyboard (`.dock`): the query's field
//! holding the Aa ab .* toggles at its end, then the count and ↑ ↓; the
//! replace row (always, for targets that replace) its field holding the
//! replace and replace-all glyphs, then Done (Done ends the query row when
//! the target does not replace).

use std::{ops::Range, sync::atomic::AtomicBool};

use stencil_icons::{Icon, IconHandle};
use stencil_kit::{FieldAction, FieldHandle, SearchField};
use stencil_textbuf::{
	Bias, ChangeSet, Rope, Selection, Selections, Transaction,
	search::{Matcher, Query},
};
use stencil_thread::Wake;
use stencil_ui::{Document, Event, EventKind, Key, NodeId, Tag, gfx, ui};

use crate::{
	CodeAction, CodeView, edit, host,
	keys::Chord,
	limits,
	work::{self, Budget, Handle, Task},
};

/// How long the marks stay, fading, after the bar closes (ms).
pub const FADE_MS: f64 = 1_000.0;

/// How strong the tint of the selection find was opened on is, as a share of
/// the selection's own ink ([`FindBar::scope`]).
pub const SCOPE_FADE: f32 = 0.45;

/// What a [`FindBar`] emits from its root ([`Document::emit`]) when its
/// controls or shortcuts are used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindAction {
	/// The query text changed.
	Changed,
	/// A search option toggle was clicked.
	Toggle(FindOption),
	/// Step to the next or previous match.
	Step(FindDirection),
	/// Close the bar (Esc, close button, or Done).
	Close,
	/// Replace the current match or all matches.
	Replace(ReplaceScope),
	/// ⏎ in go-to mode.
	SubmitGoto,
	/// ⌥⌘F in the bar's fields: show the replace row.
	OpenReplace,
	/// The chevron: show or hide the replace row.
	ToggleReplace,
}

/// Direction in which a search target advances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindDirection {
	/// Advance to the next match.
	Next,
	/// Return to the previous match.
	Previous,
}

impl FindDirection {
	const fn from_shift(shift: bool) -> Self {
		if shift { Self::Previous } else { Self::Next }
	}
}

/// Which matches a replacement affects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaceScope {
	/// Replace the current match.
	Current,
	/// Replace every match.
	All,
}

/// A search option controlled by the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindOption {
	/// Case-sensitive matching.
	Case,
	/// Whole-word matching.
	Word,
	/// Regular expression matching.
	Regex,
	/// Restrict matching to the captured selection.
	Within,
}

impl FindOption {
	const fn index(self) -> usize {
		match self {
			Self::Case => 0,
			Self::Word => 1,
			Self::Regex => 2,
			Self::Within => 3,
		}
	}
}

/// What the bar is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
	/// Find (and replace).
	Find,
	/// Go to a line or offset.
	Goto,
}

/// Search options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
	/// Match case.
	pub case:   bool,
	/// Whole words.
	pub word:   bool,
	/// Regular expression.
	pub regex:  bool,
	/// Only inside the selection it was opened with.
	pub within: bool,
}

/// Search results the views fill and paint.
#[derive(Default)]
pub struct Hits {
	/// Matches intersecting the viewport, in order.
	pub visible: Vec<Range<usize>>,
	/// The current match.
	pub current: Option<Range<usize>>,
	/// Match starts counted so far (ticks and the current index).
	pub starts:  Vec<usize>,
	/// The count is complete.
	pub done:    bool,
	/// The count hit [`limits::FIND_CAP`].
	pub capped:  bool,
}

impl Hits {
	/// Forgets everything.
	fn clear(&mut self) {
		self.visible.clear();
		self.current = None;
		self.starts.clear();
		self.done = false;
		self.capped = false;
	}

	/// `3 of 1,204`, `1,204`, `100,000+`, `No results`.
	pub fn label(&self) -> String {
		let total = if self.capped {
			format!("{}+", thousands(limits::FIND_CAP))
		} else if self.done || !self.starts.is_empty() {
			thousands(self.starts.len())
		} else {
			return String::new();
		};
		if self.done && self.starts.is_empty() {
			return stencil_i18n::tr!("find.none").into_owned();
		}
		match &self.current {
			Some(c) => {
				let i = self.starts.partition_point(|&s| s < c.start);
				let more = if self.done { "" } else { "…" };
				stencil_i18n::tr!(
					"find.position",
					current = thousands(i + 1),
					total = total,
					more = more
				)
			},
			None => total,
		}
	}
}

/// `1204` → `1,204`.
pub fn thousands(n: usize) -> String {
	let digits = n.to_string();
	let mut out = String::with_capacity(digits.len() + digits.len() / 3);
	for (i, c) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

/// Counts the matches of a query on a worker, streaming their starts.
struct Count {
	/// The text.
	text:    Rope,
	/// The query's matcher.
	matcher: Matcher,
	/// Where the next slice resumes.
	at:      usize,
	/// Where to stop.
	end:     usize,
	/// Matches found.
	found:   usize,
}

impl Task for Count {
	type Out = (Vec<usize>, bool);

	fn run(&mut self, budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let span = tracing::trace_span!("find_count", from = self.at, found = tracing::field::Empty)
			.entered();
		let done = self.pass(budget, out);
		span.record("found", self.found);
		done
	}
}

/// Counts `matcher`'s matches in `range` of `text` on a worker (find, the
/// selection's occurrences), streaming their starts: batches and whether
/// the count stopped at [`limits::FIND_CAP`].
pub(crate) fn count(
	text: &Rope,
	matcher: Matcher,
	range: Range<usize>,
	wake: Wake,
) -> Handle<(Vec<usize>, bool)> {
	let task = Count { text: text.snapshot(), matcher, at: range.start, end: range.end, found: 0 };
	work::spawn(task, wake)
}

impl Count {
	/// One slice of the count; whether the text is done.
	fn pass(&mut self, budget: &Budget, out: &mut Vec<<Self as Task>::Out>) -> bool {
		let mut batch = Vec::with_capacity(1_000);
		let mut done = true;
		for r in self.matcher.matches(&self.text, self.at..self.end) {
			self.at = r.end.max(r.start + 1);
			batch.push(r.start);
			self.found += 1;
			if self.found >= limits::FIND_CAP {
				out.push((batch, true));
				return true;
			}
			if batch.len() == 1_000 {
				if budget.over() {
					done = false;
					break;
				}
				out.push((std::mem::take(&mut batch), false));
			}
		}
		out.push((batch, false));
		done
	}
}

/// CSS classes for the bar's structural elements.
#[derive(Clone, Copy)]
pub struct FindSkin {
	/// Container class.
	pub root:           &'static str,
	/// Row class.
	pub row:            &'static str,
	/// Input class.
	pub input:          &'static str,
	/// Count class.
	pub count:          &'static str,
	/// Toggle class.
	pub toggle:         &'static str,
	/// Icon button class.
	pub button:         &'static str,
	/// Replacement row class.
	pub replacement:    &'static str,
	/// Replacement button class.
	pub replace_button: &'static str,
}

impl FindSkin {
	/// The editor's existing find-bar skin.
	pub const EDITOR: Self = Self {
		root:           "ed-find",
		row:            "ed-find-row",
		input:          "ed-find-q",
		count:          "ed-find-count",
		toggle:         "ed-tg",
		button:         "ed-fb",
		replacement:    "ed-rep",
		replace_button: "ed-rb",
	};
}

/// Nodes exposed for host-specific styling, labels, and additional controls.
#[derive(Clone, Copy)]
pub struct FindBarNodes {
	/// The search container.
	pub root:        NodeId,
	/// The query row, which can hold host-supplied controls.
	pub row:         NodeId,
	/// The replacement row, which can hold host-supplied controls.
	pub replace_row: NodeId,
	/// The query input.
	pub query:       NodeId,
	/// The live match-count label.
	pub count:       NodeId,
	/// Case-sensitive matching toggle.
	pub case:        NodeId,
	/// Whole-word matching toggle.
	pub word:        NodeId,
	/// Regular-expression matching toggle.
	pub regex:       NodeId,
	/// Selection-scope toggle, which hosts may customize.
	pub within:      NodeId,
	/// The replacement input.
	pub replace:     NodeId,
}

/// The find bar (see the module docs).
pub struct FindBar {
	/// The bar.
	root:        NodeId,
	/// The query row.
	row:         NodeId,
	/// The chevron that shows and hides the replacement row, while the target
	/// supports replace.
	more:        NodeId,
	/// The replacement row.
	replace_row: NodeId,
	/// The query field.
	query:       NodeId,
	/// The kit field, for synchronizing programmatic query changes.
	query_field: FieldHandle,
	/// The count label.
	count:       NodeId,
	/// Toggles: case, word, regex, within.
	toggles:     [NodeId; 4],
	/// The previous and next match buttons.
	steps:       [NodeId; 2],
	/// The replace field.
	replace:     NodeId,
	/// Open.
	open:        bool,
	/// Mode.
	mode:        Mode,
	/// The replace row is shown.
	replacing:   bool,
	/// Whether the target supports replace (a docked bar on touch always shows
	/// the replace row then).
	replaces:    bool,
	/// Docked at the view's foot (a phone): Done ends a row.
	docked:      bool,
	/// Where Done waits while the bar floats (never shown).
	park:        NodeId,
	/// Done (docked only).
	done:        NodeId,
	/// Options.
	pub opts:    Options,
	/// The selection "in selection" searches.
	within:      Option<Range<usize>>,
	/// The bar opened searching for that selection's own text.
	seeded:      bool,
	/// The matcher of the current query.
	matcher:     Option<Matcher>,
	/// The results.
	pub hits:    Hits,
	/// The count running.
	counting:    Option<Handle<(Vec<usize>, bool)>>,
	/// The marks fade out until this time (ms; 0: not fading).
	fade:        f64,
	/// The count label shown.
	shown:       String,
	/// The text changed since the count started.
	stale:       bool,
	/// The host marks matches without the bar ([`CodeView::mark_matches`]).
	marking:     bool,
	/// How far below its host's top the bar stands when it has not dropped
	/// (px), measured there: dropped, its box says nothing of that place.
	inset:       f32,
}

impl FindBar {
	/// Mounts a closed bar under `parent` using the supplied `skin` and
	/// `replaces` capability ([`Self::set_replaces`]).
	/// User actions emit [`FindAction`] from [`FindBar::root`].
	pub fn mount(doc: &mut Document, parent: NodeId, skin: FindSkin, replaces: bool) -> Self {
		let (mut row, mut count, mut case, mut word, mut regex, mut within) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let (mut prev, mut next, mut close, mut replace_row, mut replace) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let (mut more, mut one, mut all, mut park, mut rep_field, mut done) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let root = ui!(retain doc, parent =>
			<div class="find-bar ed-find" role="search" aria-label={stencil_i18n::tr!("find.find")}>
				<div ref={&mut row} class="ed-find-row">
					<button ref={&mut more} class="ed-fb find-more" aria-expanded="false" aria-label={stencil_i18n::tr!("find.toggle_replace")}/>
					<span ref={&mut count} class="ed-find-count" aria-live="polite"/>
					<button ref={&mut case} class="ed-tg" aria-pressed="false" title={stencil_i18n::tr!("find.match_case")}><span class="find-sym">"Aa"</span></button>
					<button ref={&mut word} class="ed-tg word" aria-pressed="false" title={stencil_i18n::tr!("find.whole_word")}><span class="find-sym">"ab"</span></button>
					<button ref={&mut regex} class="ed-tg" aria-pressed="false" title={stencil_i18n::tr!("find.regular_expression")}><span class="find-sym">".*"</span></button>
					<button ref={&mut within} class="ed-tg within" aria-pressed="false" title={stencil_i18n::tr!("find.in_selection")}>"⌶"</button>
					<button ref={&mut prev} class="ed-fb" aria-label={stencil_i18n::tr!("find.previous")}/>
					<button ref={&mut next} class="ed-fb down" aria-label={stencil_i18n::tr!("find.next")}/>
					<button ref={&mut close} class="ed-fb close" title={stencil_i18n::tr!("find.close_title")} aria-label={stencil_i18n::tr!("find.close")}/>
				</div>
				<div ref={&mut replace_row} class="ed-find-row ed-rep">
					<input ref={&mut replace} class="ed-find-q" placeholder={stencil_i18n::tr!("find.replace")} aria-label={stencil_i18n::tr!("find.replace")} spellcheck="false"
						autocomplete="off"/>
					<button ref={&mut one} class="ed-rb" title={stencil_i18n::tr!("find.replace_title", shortcut = stencil_kit::named_chord(&["enter"]))}/>
					<button ref={&mut all} class="ed-rb" title={stencil_i18n::tr!("find.replace_all_title", shortcut = stencil_kit::named_chord(&["alt", "cmd", "enter"]))}/>
				</div>
				<div ref={&mut park} class="find-opts">
					<div ref={&mut rep_field} class="fld find-rfield" data-field=""/>
					<button ref={&mut done} class="find-done"/>
				</div>
			</div>
		);
		IconHandle::mount(Icon::ChevR, doc, more);
		IconHandle::mount(Icon::ChevUp, doc, prev);
		IconHandle::mount(Icon::ChevUp, doc, next);
		IconHandle::mount(Icon::X, doc, close);
		let swap = IconHandle::mount(Icon::Swap, doc, replace_row).root;
		doc.add_class(swap, "find-ico");
		doc.insert_before(replace_row, swap, Some(replace));
		let one_ico = IconHandle::mount(Icon::Replace, doc, one).root;
		doc.add_class(one_ico, "find-ico");
		let one_word = doc.create(Tag::Span);
		doc.add_class(one_word, "find-word");
		doc.append_text(one_word, &stencil_i18n::tr!("find.replace"));
		doc.append(one, one_word);
		let all_ico = IconHandle::mount(Icon::ReplaceAll, doc, all).root;
		doc.add_class(all_ico, "find-ico");
		let all_word = doc.create(Tag::Span);
		doc.add_class(all_word, "find-word");
		doc.append_text(all_word, &stencil_i18n::tr!("find.all"));
		doc.append(all, all_word);
		doc.append_text(done, &stencil_i18n::tr!("find.done"));

		// Tab and ⇧Tab cycle through the bar, never into the text under it.
		doc.set_focus_boundary(root, true);
		let query_field = SearchField::<()>::default()
			.placeholder(stencil_i18n::tr!("find.find"))
			.label(stencil_i18n::tr!("find.find"))
			.host_escape(true)
			.render(doc, row);
		doc.add_class(query_field.root, "find-search");
		doc.add_class(query_field.input, "ed-find-q");
		doc.insert_before(row, query_field.root, Some(count));
		// Recipe 11 everywhere: the toggles sit at the query field's end, the
		// replacement and its glyph buttons share one field. The clear button
		// comes before them: it takes its room from the input as it appears, and
		// no toggle moves.
		let modes = ui!(retain doc, query_field.root => <div class="find-modes"/>);
		for toggle in [case, word, regex, within] {
			doc.insert_before(modes, toggle, None);
		}
		doc.insert_before(replace_row, rep_field, Some(replace));
		for node in [replace, one, all] {
			doc.insert_before(rep_field, node, None);
		}
		doc.receive_action::<FieldAction>(root, |doc, root, action| {
			if matches!(action, FieldAction::Input(_)) {
				doc.emit(root, FindAction::Changed);
			}
			true
		});
		doc.on_event(root, EventKind::PointerDown, |_, ev| ev.stop());
		doc.on_event(root, EventKind::KeyDown, move |doc, ev| bar_key(doc, root, ev));
		// Keep typing in whichever of Find and Replace the user was editing.
		for button in [more, case, word, regex, within, prev, next, one, all] {
			doc.set_attr(button, "data-preserve-focus", true);
		}
		for (node, option) in [
			(case, FindOption::Case),
			(word, FindOption::Word),
			(regex, FindOption::Regex),
			(within, FindOption::Within),
		] {
			doc.on_event(node, EventKind::Click, move |doc, _| {
				doc.emit(root, FindAction::Toggle(option));
			});
		}
		doc.on_event(more, EventKind::Click, move |doc, _| {
			doc.emit(root, FindAction::ToggleReplace);
		});
		doc.on_event(prev, EventKind::Click, move |doc, _| {
			doc.emit(root, FindAction::Step(FindDirection::Previous));
		});
		doc.on_event(next, EventKind::Click, move |doc, _| {
			doc.emit(root, FindAction::Step(FindDirection::Next));
		});
		for node in [close, done] {
			doc.on_event(node, EventKind::Click, move |doc, _| {
				doc.emit(root, FindAction::Close);
			});
		}
		doc.on_event(one, EventKind::Click, move |doc, _| {
			doc.emit(root, FindAction::Replace(ReplaceScope::Current));
		});
		doc.on_event(all, EventKind::Click, move |doc, _| {
			doc.emit(root, FindAction::Replace(ReplaceScope::All));
		});
		doc.on_event(replace, EventKind::KeyDown, move |doc, ev| {
			field_key(doc, root, ev, true);
		});
		doc.on_event(query_field.input, EventKind::KeyDown, move |doc, ev| {
			field_key(doc, root, ev, false);
		});
		for (node, class) in [
			(row, "find-row"),
			(replace_row, "find-row"),
			(replace_row, "find-replace"),
			(query_field.input, "find-in"),
			(replace, "find-in"),
			(count, "find-count"),
			(case, "find-toggle"),
			(word, "find-toggle"),
			(regex, "find-toggle"),
			(within, "find-toggle"),
			(more, "find-button"),
			(prev, "find-button"),
			(next, "find-button"),
			(close, "find-button"),
			(one, "find-replace-button"),
			(all, "find-replace-button"),
		] {
			doc.add_class(node, class);
		}
		for (node, old, new) in [
			(root, "ed-find", skin.root),
			(row, "ed-find-row", skin.row),
			(replace_row, "ed-find-row", skin.row),
			(replace_row, "ed-rep", skin.replacement),
			(query_field.input, "ed-find-q", skin.input),
			(replace, "ed-find-q", skin.input),
			(count, "ed-find-count", skin.count),
			(case, "ed-tg", skin.toggle),
			(word, "ed-tg", skin.toggle),
			(regex, "ed-tg", skin.toggle),
			(within, "ed-tg", skin.toggle),
			(more, "ed-fb", skin.button),
			(prev, "ed-fb", skin.button),
			(next, "ed-fb", skin.button),
			(close, "ed-fb", skin.button),
			(one, "ed-rb", skin.replace_button),
			(all, "ed-rb", skin.replace_button),
		] {
			if old != new {
				doc.remove_class(node, old);
				if !new.is_empty() {
					doc.add_class(node, new);
				}
			}
		}
		doc.set_attr(within, "disabled", true);
		doc.set_attr(more, "hidden", !replaces);
		let bar = Self {
			root,
			row,
			more,
			replace_row,
			query: query_field.input,
			query_field,
			count,
			toggles: [case, word, regex, within],
			steps: [prev, next],
			replace,
			open: false,
			mode: Mode::Find,
			replacing: false,
			replaces,
			docked: false,
			park,
			done,
			opts: Options::default(),
			within: None,
			seeded: false,
			matcher: None,
			hits: Hits::default(),
			counting: None,
			fade: 0.0,
			shown: String::new(),
			stale: false,
			marking: false,
			inset: 0.0,
		};
		bar.refresh_keys(doc);
		bar
	}

	/// Returns the bar's nodes for host styling and optional controls.
	pub const fn nodes(&self) -> FindBarNodes {
		FindBarNodes {
			root:        self.root,
			row:         self.row,
			replace_row: self.replace_row,
			query:       self.query,
			count:       self.count,
			case:        self.toggles[FindOption::Case.index()],
			word:        self.toggles[FindOption::Word.index()],
			regex:       self.toggles[FindOption::Regex.index()],
			within:      self.toggles[FindOption::Within.index()],
			replace:     self.replace,
		}
	}

	/// Sets the query and synchronizes the search field's clear control.
	pub fn set_query(&self, ui: &mut Document, query: &str) {
		self.query_field.set_value(ui, query);
	}

	/// Sets the count supplied by a target with its own search engine.
	pub fn set_count(&mut self, ui: &mut Document, label: &str) {
		ui.set_text(self.count, label);
		self.shown.clear();
		self.shown.push_str(label);
	}

	/// Sets the displayed pressed state of a host-owned option.
	pub fn set_toggle(&self, ui: &mut Document, option: FindOption, on: bool) {
		let toggle = self.toggles[option.index()];
		ui.set_attr(toggle, "aria-pressed", if on { "true" } else { "false" });
		ui.toggle_class(toggle, "on", on);
	}

	/// Whether the bar is open.
	pub const fn is_open(&self) -> bool {
		self.open
	}

	/// The bar's root while it is open: a host's Find button closes the bar
	/// by emitting [`FindAction::Close`] there.
	pub fn open_root(&self) -> Option<NodeId> {
		self.open.then_some(self.root)
	}

	/// The bar's mode.
	pub const fn mode(&self) -> Mode {
		self.mode
	}

	/// Whether the replace row is shown.
	pub const fn replacing(&self) -> bool {
		self.replacing
	}

	/// Shows or hides the replace row.
	pub fn set_replacing(&mut self, ui: &mut Document, on: bool) {
		self.replacing = on;
		ui.toggle_class(self.root, "rep", on && self.mode == Mode::Find);
		ui.set_attr(self.more, "aria-expanded", if on { "true" } else { "false" });
	}

	/// The chevron: shows the replace row with the keyboard in its field, or
	/// hides it with the keyboard in the query.
	pub fn toggle_replace(&mut self, ui: &mut Document) {
		self.set_replacing(ui, !self.replacing);
		ui.focus(if self.replacing {
			self.replace
		} else {
			self.query
		});
	}

	/// Whether the target supports replace now (its text may have become
	/// read-only): the chevron shows then, and a docked bar's replace row
	/// always does. Takes effect at the next [`Self::show`].
	pub fn set_replaces(&mut self, ui: &mut Document, replaces: bool) {
		if replaces == self.replaces {
			return;
		}
		self.replaces = replaces;
		ui.set_attr(self.more, "hidden", !replaces);
		self.place_done(ui);
	}

	/// Matches in the viewport (while open or fading).
	pub fn visible(&self) -> &[Range<usize>] {
		if self.open || self.fade > 0.0 || self.marking {
			&self.hits.visible
		} else {
			&[]
		}
	}

	/// Whether a query's matches are marked (the bar open with one, fading,
	/// or the host marking): the selection's occurrences step aside.
	pub const fn marks_shown(&self) -> bool {
		(self.open || self.fade > 0.0 || self.marking) && self.matcher.is_some()
	}

	/// The current match.
	pub fn current(&self) -> Option<Range<usize>> {
		self.hits.current.clone()
	}

	/// When the fading marks disappear (ms; 0: not fading).
	pub const fn fade(&self) -> f64 {
		self.fade
	}

	/// The query text.
	pub fn query<'a>(&self, ui: &'a Document) -> &'a str {
		ui.input_value(self.query)
	}

	/// The replacement text.
	pub fn replacement<'a>(&self, ui: &'a Document) -> &'a str {
		ui.input_value(self.replace)
	}

	/// Shows the open bar again (⌘F or ⌥⌘F over it) when `selected` is its
	/// current match: the query and the captured selection stay as they are,
	/// neither being the match's. False (nothing done) otherwise.
	pub fn show_again(
		&mut self,
		ui: &mut Document,
		mode: Mode,
		replacing: bool,
		selected: &Range<usize>,
	) -> bool {
		let again = self.open
			&& mode == Mode::Find
			&& self.mode == Mode::Find
			&& self.hits.current.as_ref() == Some(selected);
		if again {
			let seeded = self.seeded;
			self.show(ui, mode, replacing, None);
			self.seeded = seeded;
		}
		again
	}

	/// Opens in `mode` (with the replace row), focusing the query with its
	/// text selected; `seed`: text to search for (the selection).
	pub fn show(&mut self, ui: &mut Document, mode: Mode, replacing: bool, seed: Option<&str>) {
		let was = self.mode;
		self.open = true;
		self.marking = false;
		self.mode = mode;
		self.dock(ui);
		let replacing = self.replaces
			&& (replacing
				|| self.docked
				|| (self.replacing && mode == Mode::Find && was == Mode::Find));
		self.set_replacing(ui, replacing);
		self.fade = 0.0;
		ui.add_class(self.root, "on");
		ui.toggle_class(self.root, "goto", mode == Mode::Goto);
		let placeholder = match mode {
			Mode::Find => stencil_i18n::tr!("find.find"),
			Mode::Goto => stencil_i18n::tr!("find.go_to_line"),
		};
		ui.set_attr(self.query, "placeholder", placeholder.clone());
		ui.set_attr(self.query, "aria-label", placeholder);
		self.refresh_keys(ui);
		if mode == Mode::Goto && was != Mode::Goto {
			self.query_field.set_value(ui, "");
		}
		let seed = seed.filter(|s| !s.is_empty() && !s.contains('\n'));
		self.seeded = seed.is_some();
		if let Some(seed) = seed {
			self.query_field.set_value(ui, seed);
		}
		ui.focus(self.query);
		ui.select_input(self.query);
	}

	/// Names the chevron and the step buttons with the keys the host binds now
	/// ([`crate::CodePolicy::keys`]); [`FindBar::show`] does it too.
	pub fn refresh_keys(&self, ui: &mut Document) {
		let keys = |ui: &Document, chord| host::chord_keys(ui, self.root, chord);
		let more =
			stencil_i18n::tr!("find.toggle_replace_title", shortcut = keys(ui, Chord::Find(true)));
		let previous =
			stencil_i18n::tr!("find.previous_title", shortcut = keys(ui, Chord::FindStep(true)));
		let next = stencil_i18n::tr!("find.next_title", shortcut = keys(ui, Chord::FindStep(false)));
		ui.set_attr(self.more, "title", more);
		ui.set_attr(self.steps[0], "title", previous);
		ui.set_attr(self.steps[1], "title", next);
	}

	/// Docks the bar at the view's foot under a finger (a `.touch`
	/// ancestor): Done ends the last row; floats it again otherwise.
	fn dock(&mut self, ui: &mut Document) {
		let docked = ui
			.inclusive_ancestors(self.root)
			.any(|n| ui.has_class(n, "touch"));
		if docked == self.docked {
			return;
		}
		self.docked = docked;
		ui.toggle_class(self.root, "dock", docked);
		self.place_done(ui);
	}

	/// Puts Done at the end of a docked bar's last row, away otherwise.
	fn place_done(&self, ui: &mut Document) {
		let row = match (self.docked, self.replaces) {
			(false, _) => self.park,
			(true, true) => self.replace_row,
			(true, false) => self.row,
		};
		ui.insert_before(row, self.done, None);
	}

	/// Whether the bar docks at the view's foot (a phone).
	pub const fn docked(&self) -> bool {
		self.docked
	}

	/// The bar's root.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// Sets the go-to placeholder (the hex view asks for an offset).
	pub fn set_goto_hint(&self, ui: &mut Document, hint: impl Into<std::borrow::Cow<'static, str>>) {
		if self.mode == Mode::Goto {
			let hint = hint.into();
			ui.set_attr(self.query, "placeholder", hint.clone());
			ui.set_attr(self.query, "aria-label", hint);
		}
	}

	/// Closes; the marks fade for [`FADE_MS`].
	pub fn hide(&mut self, ui: &mut Document) {
		if !self.open {
			return;
		}
		self.open = false;
		self.set_replacing(ui, false);
		self.counting = None;
		ui.remove_class(self.root, "on");
		ui.remove_class(self.root, "low");
		if self.mode == Mode::Find && !self.hits.visible.is_empty() {
			self.fade = ui.now + FADE_MS;
			ui.wake_at(self.fade);
		} else {
			self.hits.clear();
		}
	}

	/// Flips a search option, respecting the available selection scope.
	pub fn flip(&mut self, ui: &mut Document, option: FindOption) {
		let o = &mut self.opts;
		let on = match option {
			FindOption::Case => {
				o.case = !o.case;
				o.case
			},
			FindOption::Word => {
				o.word = !o.word;
				o.word
			},
			FindOption::Regex => {
				o.regex = !o.regex;
				o.regex
			},
			FindOption::Within => {
				o.within = self.within.is_some() && !o.within;
				o.within
			},
		};
		self.set_toggle(ui, option, on);
	}

	/// Ends the fade when due, updates the count label.
	pub fn tick(&mut self, ui: &mut Document, now: f64) -> bool {
		let faded = self.fade > 0.0 && now >= self.fade;
		if faded {
			self.fade = 0.0;
			self.hits.clear();
		}
		if self.open && self.mode == Mode::Find {
			let label = self.hits.label();
			if label != self.shown {
				ui.set_text(self.count, &label);
				ui.toggle_class(self.count, "none", self.hits.done && self.hits.starts.is_empty());
				self.shown = label;
			}
		}
		faded
	}

	/// The document changed: the count restarts on the next search.
	pub const fn edited(&mut self) {
		if self.open {
			self.stale = true;
		}
	}

	/// Pulls counted matches; true when any landed.
	pub fn pull(&mut self) -> bool {
		let Some(handle) = &self.counting else {
			return false;
		};
		let mut any = false;
		let hits = &mut self.hits;
		let done = handle.drain(|(batch, capped)| {
			any |= !batch.is_empty();
			hits.starts.extend_from_slice(&batch);
			hits.capped |= capped;
		});
		if done {
			self.hits.done = true;
			self.counting = None;
			any = true;
		}
		any
	}

	/// Match starts for scrollbar ticks, sampled evenly to at most `n`
	/// (none while closed).
	pub fn tick_starts(&self, n: usize) -> impl Iterator<Item = usize> + '_ {
		let starts: &[usize] = if self.open || self.fade > 0.0 {
			&self.hits.starts
		} else {
			&[]
		};
		let step = starts.len().div_ceil(n.max(1)).max(1);
		starts.iter().step_by(step).copied()
	}

	/// Drops to the bottom-right while the current match (`at`: its box in
	/// viewport px) sits under the bar's place at the top, and goes back up
	/// once the match is clear of it.
	pub fn avoid(&mut self, ui: &mut Document, at: Option<gfx::Rect>) {
		if self.docked || !self.open {
			return;
		}
		let Some(at) = at else {
			return;
		};
		let bar = ui.rect(self.root).raw();
		let host = ui
			.parent(self.root)
			.map_or(bar.y, |host| ui.rect(host).raw().y);
		if !ui.has_class(self.root, "low") {
			self.inset = bar.y - host;
		}
		// Dropped, the bar keeps its left and right edges.
		let home = gfx::Rect::from_origin_size(gfx::Vec2::new(bar.x, host + self.inset), bar.size())
			.outset(8.0);
		ui.toggle_class(self.root, "low", home.intersects(&at));
	}

	/// The range "in selection" searches (offsets in the searched text).
	pub fn within(&self) -> Option<Range<usize>> {
		self.within.clone()
	}

	/// Sets the range "in selection" searches (offsets in the searched
	/// text).
	pub fn set_within(&mut self, ui: &mut Document, within: Option<Range<usize>>) {
		self.within = within.filter(|range| !range.is_empty());
		if self.within.is_some() {
			ui.remove_attr(self.toggles[FindOption::Within.index()], "disabled");
		} else {
			self.opts.within = false;
			ui.set_attr(self.toggles[FindOption::Within.index()], "disabled", true);
			self.set_toggle(ui, FindOption::Within, false);
		}
	}

	/// The captured selection, for the view to tint while the bar is open:
	/// each match takes the selection's place, so nothing else shows what "in
	/// selection" searches. A selection that became the query is tinted only
	/// once the search is limited to it.
	pub fn scope(&self) -> Option<Range<usize>> {
		let shows = self.open && self.mode == Mode::Find && (self.opts.within || !self.seeded);
		self.within.clone().filter(|_| shows)
	}

	/// Whether the open bar holds a captured selection, tinted or not, which
	/// edits must carry along ([`Self::map_scope`]).
	pub const fn captures(&self) -> bool {
		self.open && self.within.is_some()
	}

	/// Maps the captured selection through an edit of the searched text.
	pub fn map_scope(&mut self, changes: &ChangeSet) {
		self.within = self
			.within
			.take()
			.map(|r| changes.map(r.start, Bias::Before)..changes.map(r.end, Bias::After))
			.filter(|r| !r.is_empty());
	}

	/// Forgets the captured selection: its text was replaced whole.
	pub fn drop_scope(&mut self) {
		self.within = None;
	}

	/// The text changed since the last search: step searches again first.
	pub const fn is_stale(&self) -> bool {
		self.stale
	}

	/// Searches `text` (the view's searched text) for the query with the
	/// options: a new matcher and count (`wake`: the count's landings), and
	/// the first match at or after `from` becomes current (incremental
	/// search). `None`: no query, a bad one, or no match.
	pub fn search(
		&mut self,
		ui: &mut Document,
		text: &Rope,
		from: usize,
		wake: Wake,
	) -> Option<Range<usize>> {
		self.hits.clear();
		self.counting = None;
		self.stale = false;
		if self.within.is_none() {
			self.set_within(ui, None);
		}
		let pattern = self.query(ui).to_owned();
		let _span =
			tracing::trace_span!("find_changed", query_len = pattern.len(), regex = self.opts.regex)
				.entered();
		let o = self.opts;
		let within = if o.within { self.within.clone() } else { None };
		let query = Query { pattern, case: o.case, word: o.word, regex: o.regex, within };
		self.matcher = if query.pattern.is_empty() {
			None
		} else {
			Matcher::new(&query).ok()
		};
		ui.toggle_class(self.query, "bad", !query.pattern.is_empty() && self.matcher.is_none());
		let matcher = self.matcher.as_ref()?;
		let r = matcher.find_next(text, from.min(text.len()), false);
		if let Ok(count_matcher) = Matcher::new(&query) {
			let end = query.within.as_ref().map_or(text.len(), |r| r.end);
			let start = query.within.as_ref().map_or_default(|r| r.start);
			self.counting = Some(count(text, count_matcher, start..end, wake));
		}
		self.hits.current.clone_from(&r);
		r
	}

	/// The next match from `from` in `text` (`back`: the previous one before
	/// it), wrapping, becomes current.
	pub fn find_next(&mut self, text: &Rope, from: usize, back: bool) -> Option<Range<usize>> {
		let r = self
			.matcher
			.as_ref()?
			.find_next(text, from.min(text.len()), back)?;
		self.hits.current = Some(r.clone());
		Some(r)
	}

	/// The changes replacing the current match of `text`, or every match,
	/// with the replacement field's text; `None` without a match to replace.
	pub fn replacements(
		&self,
		ui: &Document,
		text: &Rope,
		scope: ReplaceScope,
	) -> Option<ChangeSet> {
		let template = self.replacement(ui);
		let matcher = self.matcher.as_ref()?;
		match scope {
			ReplaceScope::All => matcher.replace_all(text, template, &AtomicBool::new(false)),
			ReplaceScope::Current => {
				let current = self.hits.current.clone()?;
				let mut with = String::new();
				matcher.expand(text, current.clone(), template, &mut with);
				Some(ChangeSet::replace(text.len(), current, with))
			},
		}
	}

	/// Scans `range` of `text` (what the viewport shows) for the marks
	/// while the bar is open or fading, or the host marks.
	pub fn scan(&mut self, text: &Rope, range: Range<usize>) {
		self.hits.visible.clear();
		if !(self.open || self.fade > 0.0 || self.marking) {
			return;
		}
		let Some(matcher) = &self.matcher else {
			return;
		};
		for r in matcher.matches(text, range) {
			if self.hits.visible.len() >= 4_096 {
				break;
			}
			self.hits.visible.push(r);
		}
	}
}

// ------------------------------------------------------------- handlers

/// Handles [`FindAction`] emitted by a [`CodeView`]'s [`FindBar`].
pub(crate) fn on_action(doc: &mut Document, root: NodeId, action: &FindAction) -> bool {
	let action = *action;
	host::run(doc, root, |ui, view, data, out| match action {
		FindAction::Changed => view.find_changed(ui, data),
		FindAction::Toggle(option) => {
			view.search.find.flip(ui, option);
			view.find_changed(ui, data);
			if view.touch() {
				out.push(CodeAction::Feel(crate::Feel::Selection));
			}
		},
		FindAction::Step(direction) => {
			view.find_step(ui, data, direction == FindDirection::Previous);
			if view.touch() {
				out.push(CodeAction::Feel(crate::Feel::Selection));
			}
			out.push(CodeAction::SelectionChanged);
		},
		FindAction::Close => view.close_find(ui, data),
		FindAction::Replace(scope) => {
			let all = scope == ReplaceScope::All;
			if data.read_only() {
				out.push(CodeAction::Refused);
				return;
			}
			if let Some(tx) = view.find_replace(ui, data, all) {
				let touch = view.touch();
				let n = tx.changes.edits().len();
				out.push(CodeAction::Edited(tx));
				out.push(CodeAction::SelectionSynced);
				// A finger's Replace All: an outcome, undoable from a toast.
				if all && touch {
					out.push(CodeAction::Feel(crate::Feel::Success));
					out.push(CodeAction::Undoable(crate::Undoable::Replaced(n)));
				}
			}
		},
		FindAction::SubmitGoto => {
			let input = view.search.find.query(ui).to_owned();
			let (line, ..) = view.caret_point(data);
			if let Some((line, col)) = parse_goto(&input, line + 1) {
				let from = view.selections().primary().head;
				view.close_find(ui, data);
				view.goto(ui, data, line, col);
				out.push(CodeAction::JumpRecord(from));
			}
			out.push(CodeAction::SelectionChanged);
		},
		FindAction::OpenReplace => view.open_find(ui, data, Mode::Find, true),
		FindAction::ToggleReplace => view.search.find.toggle_replace(ui),
	});
	true
}

/// Keys in the query and replace fields: ⏎/⇧⏎ step (in go-to: jump),
/// ⌥⌘⏎ replaces all, ⌘G/⇧⌘G step, Esc closes.
fn field_key(doc: &mut Document, root: NodeId, ev: &mut Event, in_replace: bool) {
	// ⌘G / ⌥⌘F on any layout: a non-Latin letter reads as its US key.
	let Some(key) = ev.key_press().map(|press| press.latin_key()) else {
		return;
	};
	let m = ev.mods;
	match key {
		Key::Enter if m.alt && m.primary => {
			ev.prevent();
			doc.emit(root, FindAction::Replace(ReplaceScope::All));
		},
		Key::Enter if in_replace => {
			ev.prevent();
			doc.emit(root, FindAction::Replace(ReplaceScope::Current));
		},
		Key::Enter => {
			ev.prevent();
			if doc.has_class(root, "goto") {
				doc.emit(root, FindAction::SubmitGoto);
			} else {
				doc.emit(root, FindAction::Step(FindDirection::from_shift(m.shift)));
			}
		},
		Key::Char('g') if m.primary => {
			ev.prevent();
			ev.stop();
			doc.emit(root, FindAction::Step(FindDirection::from_shift(m.shift)));
		},
		Key::Char('f') if m.primary && m.alt => {
			ev.prevent();
			doc.emit(root, FindAction::OpenReplace);
		},
		Key::Escape => {
			ev.prevent();
			ev.stop();
			doc.emit(root, FindAction::Close);
		},
		_ => {},
	}
}

/// Keys anywhere in the bar (the fields' own run first): Tab and ⇧Tab
/// cycle through its controls, never into the text under it; Esc on a
/// toggle or button closes, as in the fields.
fn bar_key(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if ev.key == Some(Key::Escape) {
		ev.prevent();
		ev.stop();
		doc.emit(root, FindAction::Close);
	} else if ev.mods.primary
		&& ev
			.key_press()
			.is_some_and(|press| press.latin_key() == Key::Char('g'))
	{
		ev.prevent();
		ev.stop();
		doc.emit(root, FindAction::Step(FindDirection::from_shift(ev.mods.shift)));
	}
}

/// A go-to line: `120`, `120:8`, `-10`/`+5` (relative to `current`,
/// 1-based) → (1-based line, 1-based column).
pub fn parse_goto(input: &str, current: usize) -> Option<(usize, Option<u32>)> {
	let input = input.trim().trim_start_matches(':');
	let (line, col) = match input.split_once(':') {
		Some((l, c)) => (l, Some(c.trim().parse::<u32>().ok()?)),
		None => (input, None),
	};
	let line = line.trim();
	let n = if let Some(rel) = line.strip_prefix('-') {
		current.saturating_sub(rel.parse::<usize>().ok()?).max(1)
	} else if let Some(rel) = line.strip_prefix('+') {
		current + rel.parse::<usize>().ok()?
	} else {
		line.parse::<usize>().ok()?
	};
	Some((n.max(1), col))
}

/// A go-to offset: `0x1f00`, `1f00h`, or decimal `4096`.
pub fn parse_offset(input: &str) -> Option<u64> {
	let s = input.trim().replace(['_', ' '], "");
	if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
		return u64::from_str_radix(hex, 16).ok();
	}
	if let Some(hex) = s.strip_suffix('h') {
		return u64::from_str_radix(hex, 16).ok();
	}
	s.parse().ok()
}

// ------------------------------------------------------------ code view

impl CodeView {
	/// Opens the find bar (⌘F, ⌥⌘F with replace) or go-to (⌃G).
	pub fn open_find(
		&mut self,
		ui: &mut Document,
		doc: &crate::Document,
		mode: Mode,
		replacing: bool,
	) {
		let p = self.selections().primary();
		if self.search.find.show_again(ui, mode, replacing, &p.range()) {
			return;
		}
		let seed = (mode == Mode::Find && !p.is_empty() && p.range().len() < 256)
			.then(|| doc.text.text(p.range()).into_owned());
		if !self.search.find.is_open() {
			self.input.find_from_text = self.focused(ui);
		}
		self
			.search
			.find
			.set_within(ui, (!p.is_empty()).then(|| p.range()));
		self.search.find.set_replaces(ui, !doc.read_only());
		self.search.find.show(ui, mode, replacing, seed.as_deref());
		if mode == Mode::Find {
			self.find_changed(ui, doc);
		}
	}

	/// Opens the find bar searching for `query` with `case` and `regex`
	/// set (scripts; the user types into the bar instead).
	pub fn search(
		&mut self,
		ui: &mut Document,
		doc: &crate::Document,
		query: &str,
		case: bool,
		regex: bool,
	) {
		let selected = self.selections().primary();
		self
			.search
			.find
			.set_within(ui, (!selected.is_empty()).then(|| selected.range()));
		self.search.find.set_replaces(ui, !doc.read_only());
		self.search.find.show(ui, Mode::Find, false, None);
		self.search.find.query_field.set_value(ui, query);
		for (option, want) in [(FindOption::Case, case), (FindOption::Regex, regex)] {
			let on = if option == FindOption::Case {
				self.search.find.opts.case
			} else {
				self.search.find.opts.regex
			};
			if on != want {
				self.search.find.flip(ui, option);
			}
		}
		self.find_changed(ui, doc);
	}

	/// Marks `query`'s matches the way the bar does, with `current` as the
	/// current match, while the bar stays closed: a host searching across
	/// several views (a notebook's cells) runs one bar of its own and has
	/// each view paint its matches. `None` clears the marks.
	pub fn mark_matches(
		&mut self,
		ui: &mut Document,
		doc: &crate::Document,
		query: Option<&Query>,
		current: Option<Range<usize>>,
	) {
		if self.search.find.is_open() {
			return;
		}
		self.search.find.counting = None;
		self.search.find.fade = 0.0;
		self.search.find.hits.clear();
		self.search.find.matcher = query.and_then(|q| Matcher::new(q).ok());
		self.search.find.marking = self.search.find.matcher.is_some();
		self.search.find.hits.current = current.filter(|_| self.search.find.marking);
		self.layout(ui, doc);
	}

	/// Closes the find bar; focus returns to the text.
	pub fn close_find(&mut self, ui: &mut Document, doc: &crate::Document) {
		self.search.find.hide(ui);
		// A finger that found from reading goes back to reading: no
		// keyboard.
		if self.input.touch && !self.input.find_from_text {
			ui.blur();
		} else {
			self.focus(ui);
		}
		self.layout(ui, doc);
	}

	/// ⌘E: the selection (or the word at the caret) becomes the query.
	pub fn use_selection_for_find(&mut self, ui: &mut Document, doc: &crate::Document) {
		let sel = crate::select::word_of(&doc.text, self.selections().primary());
		if sel.is_empty() {
			return;
		}
		let text = doc.text.text(sel.range()).into_owned();
		let selected = self.selections().primary();
		self
			.search
			.find
			.set_within(ui, (!selected.is_empty()).then(|| selected.range()));
		self.search.find.set_replaces(ui, !doc.read_only());
		self.search.find.show(ui, Mode::Find, false, Some(&text));
		self.focus(ui);
		self.find_changed(ui, doc);
	}

	/// The query or options changed: a new matcher, a new count, and the
	/// first match at or after the caret becomes current (incremental
	/// search).
	pub fn find_changed(&mut self, ui: &mut Document, doc: &crate::Document) {
		self.find_from(ui, doc, self.selections().primary().start());
	}

	fn find_from(&mut self, ui: &mut Document, doc: &crate::Document, from: usize) {
		if self.search.find.mode() != Mode::Find {
			return;
		}
		if let Some(r) = self.search.find.search(ui, &doc.text, from, waker(doc)) {
			self.set_selections(ui, doc, Selections::single(Selection::new(r.start, r.end)));
			self.avoid_bar(ui, doc);
		} else {
			self.layout(ui, doc);
		}
	}

	/// The find bar's root while it is open ([`FindBar::open_root`]).
	pub fn find_bar(&self) -> Option<NodeId> {
		self.search.find.open_root()
	}

	/// Whether the find bar is closed or has counted every match of its
	/// query (the count runs on a worker; scripts wait on it before a shot).
	pub const fn find_counted(&self) -> bool {
		!self.search.find.is_open() || self.search.find.counting.is_none()
	}

	/// ⌘G / ⇧⌘G: the next or previous match (wrapping) becomes current and
	/// selected.
	pub fn find_step(&mut self, ui: &mut Document, doc: &crate::Document, back: bool) {
		if self.search.find.stale {
			self.find_changed(ui, doc);
		}
		let p = self.selections().primary();
		let from = if back {
			p.start()
		} else {
			p.end().max(p.start() + usize::from(p.is_empty()))
		};
		if let Some(r) = self.search.find.find_next(&doc.text, from, back) {
			self.set_selections(ui, doc, Selections::single(Selection::new(r.start, r.end)));
			self.avoid_bar(ui, doc);
		}
	}

	/// Replaces the current match (then steps) or every match (one undo
	/// step); returns the transaction for the host.
	pub fn find_replace(
		&mut self,
		ui: &mut Document,
		doc: &mut crate::Document,
		all: bool,
	) -> Option<Transaction> {
		if self.search.find.stale {
			self.find_changed(ui, doc);
		}
		let scope = if all {
			ReplaceScope::All
		} else {
			ReplaceScope::Current
		};
		let changes = self.search.find.replacements(ui, &doc.text, scope)?;
		let tx = {
			let quoted = |_: usize| false;
			let cx = self.ctx(doc, &quoted, ui.now);
			match edit::replace_all(&cx, changes) {
				edit::Outcome::Edit(tx) => tx,
				_ => return None,
			}
		};
		self.apply(ui, doc, &tx);
		if all {
			self.find_changed(ui, doc);
		} else {
			let edit = &tx.changes.edits()[0];
			self.find_from(ui, doc, edit.range.start + edit.text.len());
		}
		Some(tx)
	}

	/// Moves the bar out of the way of the current match.
	fn avoid_bar(&mut self, ui: &mut Document, doc: &crate::Document) {
		let Some(current) = self.search.find.hits.current.clone() else {
			return;
		};
		// Docked at the foot (a phone): the match goes to the upper third of
		// what the bar leaves.
		if self.search.find.docked() {
			let bar = ui.rect(self.search.find.root()).raw().h;
			let y = ((self.text.size[1] - bar).max(0.0) / 3.0).floor();
			self.place(ui, doc, current.start, y);
			return;
		}
		let at = self.match_box(ui, doc, &current);
		self.search.find.avoid(ui, at);
	}

	/// The viewport box of match `r` when the row it starts on is on screen:
	/// its text on that row, or the full width of every row it runs over.
	fn match_box(
		&mut self,
		ui: &mut Document,
		doc: &crate::Document,
		r: &Range<usize>,
	) -> Option<gfx::Rect> {
		let m = self.font.metrics?;
		let (_, row, start) = self.text.map.point(&doc.text, r.start);
		let (_, end_row, end) = self.text.map.point(&doc.text, r.end);
		let y = (row as f64).mul_add(f64::from(m.h), -self.offset());
		if y < -f64::from(m.h) || y > f64::from(self.text.size[1]) {
			return None;
		}
		let text = ui.rect(self.nodes.text).raw();
		let y = text.y + y as f32;
		if end_row != row {
			return Some(gfx::Rect::from_origin_size(
				gfx::Vec2::new(text.x, y),
				gfx::Size::new(text.w, (end_row - row + 1) as f32 * m.h),
			));
		}
		let gutter = self.gutter_cols(doc) as f32 * m.w;
		let frame = self.rows.frame.borrow();
		let (start, end) = frame.index(row).map_or((start, end), |i| {
			let row = &frame.rows[i];
			(row.visual_col_glyph(start), row.visual_col_caret(end))
		});
		let x = (f64::from(start) * f64::from(m.w) - self.scroll.x) as f32;
		let w = end.saturating_sub(start).max(1) as f32 * m.w;
		Some(gfx::Rect::from_origin_size(
			gfx::Vec2::new(text.x + gutter, y) + gfx::Vec2::new(x, 0.0),
			gfx::Size::new(w, m.h),
		))
	}
}

/// The document's waker.
fn waker(doc: &crate::Document) -> Wake {
	doc.waker().clone()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn step_buttons_show_the_keys_the_host_binds_when_the_bar_opens() {
		let mut ui = Document::new();
		let body = ui.body();
		let mut bar = FindBar::mount(&mut ui, body, FindSkin::EDITOR, false);
		let titles = |ui: &Document, bar: &FindBar| {
			bar.steps
				.map(|b| ui.attr(b, "title").unwrap().text().unwrap().into_owned())
		};
		let next = stencil_i18n::tr!("find.next_title", shortcut = stencil_kit::primary_chord("G"));
		assert_eq!(titles(&ui, &bar)[1], next);
		ui.provide(body, crate::CodePolicy {
			keys: |_, chord| match chord {
				Chord::FindStep(true) => String::from("F6"),
				_ => String::new(),
			},
			..crate::CodePolicy::default()
		});
		bar.show(&mut ui, Mode::Find, false, None);
		assert_eq!(titles(&ui, &bar), [
			stencil_i18n::tr!("find.previous_title", shortcut = "F6"),
			stencil_i18n::tr!("find.next_title", shortcut = ""),
		]);
	}

	#[test]
	fn goto_accepts_absolute_relative_and_columns() {
		assert_eq!(parse_goto("120", 50), Some((120, None)));
		assert_eq!(parse_goto("120:8", 50), Some((120, Some(8))));
		assert_eq!(parse_goto(":7", 50), Some((7, None)));
		assert_eq!(parse_goto("-10", 50), Some((40, None)));
		assert_eq!(parse_goto("-99", 50), Some((1, None)));
		assert_eq!(parse_goto("+5", 50), Some((55, None)));
		assert_eq!(parse_goto("x", 50), None);
		assert_eq!(parse_offset("0x1f00"), Some(0x1f00));
		assert_eq!(parse_offset("1F00h"), Some(0x1f00));
		assert_eq!(parse_offset("4096"), Some(4096));
		assert_eq!(parse_offset("zz"), None);
	}

	#[test]
	fn count_labels() {
		let mut h = Hits { starts: (0..1_204).collect(), done: true, ..Hits::default() };
		assert_eq!(h.label(), "1,204");
		h.current = Some(2..3);
		assert_eq!(h.label(), "3 of 1,204");
		h.capped = true;
		assert_eq!(h.label(), "3 of 100,000+");
		let none = Hits { done: true, ..Hits::default() };
		assert_eq!(none.label(), "No results");
	}
}
