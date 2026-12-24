//! Global shortcuts and outside-press dismissal.
//!
//! Keys resolve through the keymap (`keymap`): Tern's chords (macOS ⌘ ones
//! on Apple keyboards, kitty's Ctrl+Shift ones on PCs) and the editor's
//! chords, all at once, under the preset of `settings.json`'s `keymap` and
//! its `keybinds`. [`advance`] picks the first of a key's actions that
//! applies where focus is. A key that starts a sequence (tmux's prefix)
//! waits for the next ([`Sequence`]); while one is under way every key but
//! a modifier belongs to it. A focused grid hands every key that resolves
//! to a Tern action or a sequence to the app ([`grid_keeps`], through
//! `TermPolicy::keeps`); everything else goes to the program. A file
//! view does the same ([`kept_in_file`], through `CodePolicy::keeps`) and
//! runs the editor chords the key resolves to ([`code_chord`],
//! [`markdown_chord`]). These decisions are made while the key is
//! dispatched, from what the app published for it ([`KeyContext`]); the
//! window's listener claims what the keymap takes ([`claims`]) before any
//! default, and the app runs it right after. What programs read (`text:`
//! bindings, `scroll_top_at_shell`) applies only while a grid has focus, the
//! latter only outside full-screen programs so editors keep their keys; the
//! grid never sees those keys, so a program speaking the kitty keyboard
//! protocol gets the bound text, not the chord. Text fields keep every key
//! without ⌘ or ⌃, so ⌥ chords (⌥1…9) type what Option makes there.
//!
//! A modifier key pressed and released with nothing else within
//! [`TAP_MS`] is a tap, which the keymap names by the modifier alone
//! (`cmd>cmd`: ⌘ twice asks Carly). Taps run what they bind on the last
//! one's release, each pressed within [`TAP_MS`] of the one before
//! ([`Taps`]); any other key or a click ends them, and never waits for them.
//!
//! The tables below are the defaults, as Apple keyboards press them. On
//! Windows and Linux, and on a Mac with `swap_ctrl_cmd` (`keymap`), a ⌘
//! chord is Ctrl+Shift and a ⌃ chord Ctrl (⌘D is Ctrl+Shift+D), beside
//! kitty's Ctrl+Shift chords (Ctrl+Shift+T, Ctrl+Shift+Enter, …), so plain
//! Ctrl chords reach the program; the Windows/Super key has no defaults.
//!
//! While ⌥ or ⌘ alone is held (PCs: Alt, or Ctrl+Shift), the tab lists show
//! each of the current session's first nine tabs' numbers, the digits ⌥1…9
//! and ⌘1…9 pick them with ([`numbers`]); releasing it, another modifier
//! joining, a key other than a digit (⌥⌫, ⌘T) or the window losing focus
//! hides them. An auto-hidden
//! tab column comes out for them only once the key has stayed down a moment
//! (`sidebar`).
//!
//! | keys | action |
//! |---|---|
//! | ⌘K | palette |
//! | ⌘ ⌘ (⌘ tapped twice) | ask Carly; again while she has the keys: close her |
//! | ⇧⌘P | the palette's commands alone (its Commands scope; `>` in the palette lists them too, ⌫ on the empty query goes to Files) |
//! | ⌘T | new tab (in the focused pane's directory; a shell or an agent, per Preferences › General) |
//! | ⇧⌘T / ⇧⌘A | new shell block / agent block (a split of the focused pane) |
//! | ⇧⌘B | new browser block (a split of the focused pane, its address field focused); ⌥⌘-click on a link opens it in one |
//! | ⌘L | a browser block's address field (↵ loads an address or searches, Esc restores) |
//! | With a task-manager block focused: ↑↓ ⇧↑↓ ←→, letters / ⌘F, ⌫ / ⌘⌫, ⌘C | move, extend, fold; filter; quit / force quit (asks first); copy rows (`view::procs`) |
//! | With a SQLite block focused: ⌘S, ⌘Z, ⌥⌘1…4, ⌘E ⌥⌘D ⌘I, ⌘L; ⌘C ⌘V ⌘F go to its area | write, undo, areas, sheets, log (`keymap::sqlite`; `view::sqlite`) |
//! | With a notebook block focused: Jupyter's command- and edit-mode keys (⇧↵ ⌃↵ ⌥↵ run, A B X C V D,D Z Y M R 1–6 J K L O I,I 0,0 …), ⌘S; ⌘C ⌘V ⌘F go to its cells | cells, runs, kernel (`keymap::notebook`; `view::notebook`) |
//! | With a board block focused (outside its fields): ↑↓←→ / K J H L, ⌥ or ⇧ with them, Space X, ↵ F2, N O ⇧N ⇧O, ⌫, ⌘Z ⇧⌘Z, ⌘I I, /, V, ⇧X, Esc | select, move, mark done, edit, new, delete, undo, details, filter, view, hide done (`keymap::board`; `view::board`) |
//! | With a screen block focused (Control on): every key Tern doesn't bind, ⌃ and ⌥ chords and unbound ⌘ ones too; ⌘C / ⌘V; ⌃⌥⎋ (PCs: Ctrl+Alt+Esc) | goes to its host by position (`view::screen`); copy / paste on the host with its chord (⌘ on a Mac, else Ctrl), this clipboard's text going first; view only (the pointer and keys stay here), pressed twice it goes to the host |
//! | ⌃⌘K | switch session (the palette's Sessions scope; F2 / ⇧⌘⌫ rename / close the selected session) |
//! | ⇧⌘N (PCs: Ctrl+Shift+F9) | new session (focused Files keep ⇧⌘N for a new folder) |
//! | ⌃⌘H / ⌃⌘N | switch host (the palette's Hosts scope) / add a remote host |
//! | ⌘D / ⇧⌘D | split right / split down |
//! | ⌘W / ⌥⌘W | close pane / close tab |
//! | ⇧⌘↵ | zoom the focused pane, or restore it |
//! | ⌘] ⌘[ | next / previous pane |
//! | ⌥⌘←↑→↓ | focus the pane in that direction |
//! | ⌃⌘←↑→↓ / ⌃⌘= | move the nearest divider / even out splits |
//! | ⇧⌘] ⇧⌘[ | next / previous tab (also three fingers swiping left / right) |
//! | ⌘1…9, ⌥1…9 | the tab by number: the current session's, or any session's while the side tabs number them all |
//! | ⇧⌘R | rename tab |
//! | ⌘C / ⌘V | copy / paste (the grid's and text fields' own keys) |
//! | ⌘⇞ ⌘⇟, ⇧⇞ ⇧⇟; ⇞ ⇟ at a shell prompt and in a chat's composer | scroll a page |
//! | ⌘↖ ⌘↘ | scroll to the top / bottom |
//! | ⌘↑ ⌘↓ | previous / next prompt (in a chat's composer holding text: first the message's start / end) |
//! | ⌘F, ⌘G / ⇧⌘G | find in scrollback, older / newer match |
//! | ⇧⌘K | clear screen and scrollback |
//! | ⌘← ⌘→ / ⌘⌫ | in a block: the line's start / end, delete to its start (`^A` `^E` / `^U`, even to a program speaking the kitty keyboard protocol; `unbind` hands it the ⌘ chord) |
//! | ⌘+ ⌘− ⌘0 | font size up / down / reset |
//! | ⌃⌘E / ⇧⌘E | show/hide Files, focus unchanged / toggle Files with focus (hidden: show and focus; shown: focus; focused: hide, focus back to the focused block) |
//! | With focus in Files: ↑↓ ⇧↑↓ ⌥↑↓ ⌘↑ ←→ ⌥←→ ⌘←→ Home End ⇞⇟ | move, extend, siblings, parent, fold, fold deep, collapse/expand all, first/last, page |
//! | … ⏎ ⌘↓ / ⌘⏎ / ⌥⌘⏎ / Space | open / open beside / open in a new tab / preview (focus stays) |
//! | … ⌥⏎ / ⇧⏎ / ⌘T | insert the paths into the focused block / `cd` it there / new tab there |
//! | … F2 / ⌘N / ⇧⌘N / ⌘⌫ ⌦ / ⇧⌦ / ⌘Z ⇧⌘Z | rename / new file / new folder / move to Trash / delete permanently (asks first) / undo, redo the last file operation |
//! | … ⌘C ⌘X ⌘V / ⌥⌘C ⌥⇧⌘C / ⌥⌘R | copy, cut, paste files / copy absolute, relative paths / reveal in Finder |
//! | … ⌘A / ⌘F or / / ⇧⌘. / ⌘W / Esc / letters | select all / filter / hidden files / hide Files / one layer back / type-ahead |
//! | ⌃⌘L | next layout (rail, float, tiles, studio) |
//! | ⌃⌘T | change theme (the picker previews live; ↵ keeps, Esc restores) |
//! | ↵ | restart an exited pane's shell |
//! | ⇧⌘I | needs-attention inbox (↑↓ select, ↵ go to the pane, ⌫ dismiss, ⌘⌫ clear all, Esc close) |
//! | ⌃⌥↓ / ⌃⌥↑ | tab peek / Mission Control, or back (open: ←→↑↓ select, ↵ open, ⇧F10 tab menu, Esc close) |
//! | ⌃⇧↓ (PCs: Ctrl+Shift+↓) | park the focused pane in the session's deck (`park`; text views and notebooks keep the chord: the palette's Park pane) |
//! | ⌃⇧↑ (PCs: Ctrl+Shift+↑) | the parked panes' hand, its first card lifted; again: deal the lifted card into the current tab (open: ←→ pick, ↵ deal, ⌫ close the pane, Esc or ⌃⇧↓ back) |
//! | ⇧⌘S | horizontal ↔ vertical tabs |
//! | ⌘B (PCs: Ctrl+Alt+Shift+\\) | hide the vertical tab column to a strip at the window's edge, or show it again (`sidebar`; ⌘B is a new branch in a git block, bold in a Markdown view or a SQLite sheet) |
//! | ⌃⇧⇥ | show the previous tab (the last one shown; again: back). ⌃⇥ and ⌃⇧⇥ recorded for next / previous tab step through the session's tabs, wrapping, a browser block's own tabs first (`keymap::bind`) |
//! | ⇧⌘G | go to directory (a new tab there; ⌘↵ a split), or the newer find match while the find bar is open (in a code or hex view, its previous match) |
//! | ⌥⌘P | insert a path at the cursor |
//! | ↑↓ ⌃P ⌃N ⇥ ⇧⇥ / ↵ → / Esc ⌃G / ⌃W | with the shell's Tab completions open (`complete`): move / accept / dismiss / clear the filter; ⌫ on an empty filter dismisses and erases on the line |
//! | ⌃⌘P | picture in picture: pop the focused split pane out over the block taking its place; on a focused picture in picture, return it to its split |
//! | ⌃⌥⌘P | hide every picture in picture of the tab against its edge, or show them |
//! | ⌥⇧⌘B | new browser picture in picture over the focused block |
//! | ⇧⌥⌘←↑→↓ / ⌃⌘←↑→↓ / ⇧⌘↵ on a focused picture in picture | move it to the next corner (at the side: stash it) / grow or shrink it 32px / expand it to its frame, or back |
//! | ⌥ held over a picture in picture | see-through and click-through while held |
//! | ⇧⌥⌘←↑→↓ | move the focused pane past its neighbor that way (or to that edge of the tab); the palette's Move pane to tab… moves it into another tab. With the mouse: drag a pane's grip |
//! | ⌘, | settings (the preferences page; on macOS the menu bar's Settings… item takes it first). Open: ⌘F searches, Esc clears the search or closes, ⌘W closes |
//! | ⌥⌘I, F12 | in a browser block, its page's Web Inspector (Edge's `DevTools` on Windows); elsewhere developer tools for Tern's own interface, open or closed (F12 alone on PCs; `"f12": "unbind"` hands F12 to programs) |
//! | ⌘P, ⌘O | open a file (the palette's Files scope: fuzzy over the focused pane's directory) |
//! | ⌥⌘N | new note: an empty Markdown block beside the focused one, rendered, kept with the session (no file to name; closing it offers Undo) |
//! | ⌘Z | while a closed note's Undo toast is up: bring the note back (else ⌘Z is the focused view's own) |
//! | ⌥⌘G | new git block (on the focused pane's checkout, beside it) |
//!
//! **Git blocks.** While focus is in a git block, or in the Files pane's
//! Changes or Refs tab, the git keys act on its repository ([`git`]; text
//! fields keep the plain keys, undo/redo and back/forward):
//!
//! | keys | action |
//! |---|---|
//! | ⌘F | find in the open diff (the whole file: its code view's find bar), else search the graph (in the block) |
//! | ⌘B | new branch |
//! | ⌘Z / ⇧⌘Z (PCs: Ctrl+Z / Ctrl+Y) | undo / redo the last git operation |
//! | ⌃- / ⌃⇧- (PCs: Alt+← / Alt+→) | back / forward through selections and opened diffs (also a two-finger swipe right / left) |
//! | J / K, ↓ / ↑ | next / previous commit (in the block, no diff open) |
//! | Space | peek at the selected commit / close the peek (in the block) |
//! | W | select the working tree (the Changes tab) |
//! | C | the commit composer's summary field |
//! | R | refresh the repository |
//! | / | filter the Refs tab |
//! | Esc | close the commit peek, else the diff's find, the diff, the graph's search, the selection |
//!
//! While the repository has a file open in the diff surface:
//!
//! | keys | action |
//! |---|---|
//! | ⌥↓ / ⌥↑, ⌃↓ / ⌃↑ | next / previous hunk (the whole file: change), rolling into the adjacent file |
//! | J / K, ↓ / ↑ | in a review (`git::review`): the line cursor down / up, rolling into the adjacent file |
//! | ] / [ | next / previous changed file |
//! | W / B | wrap long lines / whitespace: exact → ignore whitespace → ignore formatting |
//! | Z / ⇧Z | 20 more unchanged lines above and below the current hunk / every unchanged line, or fold them again |
//! | E | edit the working-tree file in a file block |
//! | S / U | stage / unstage the picked lines, else the current hunk in hunk view, else the file |
//! | X | discard the picked lines, else the current hunk in hunk view (asks first) |
//! | ⌦ ⌫ | discard the whole file (asks first) |
//!
//! **File blocks.** While a file block has focus, its view owns the editing
//! keys (the table in `stencil_code::keys`): copy/paste/cut, find and its
//! steps, ⌃⇧↑↓ (add a caret above/below in code; rendered Markdown parks
//! instead), page and document scrolling, ⌘↑↓ (document start/end), ⌘D (add
//! the next occurrence in text; split right stays on the header and the
//! palette), ⌘L (select lines in code; PCs: Ctrl+L), ⌘⏎ (a new line below in
//! code), ⌘+/−/0 in images (zoom) or code (the editor font size).
//! Tern's chords that apply there:
//!
//! | keys | action |
//! |---|---|
//! | ⌘S (PCs: Ctrl+S) / ⌥⇧⌘S | save / save as |
//! | ⌘E (PCs: Ctrl+E) | Markdown: rendered ↔ source; code: use the selection for find (the view's) |
//! | PCs: Ctrl+Shift+V | paste (the editor's, as in a terminal) |
//! | ⌃G | go to line (the location field with `:`) |
//! | ⌥Z | wrap lines on or off (per kind, saved) |
//! | ⌥F5 / ⇧⌥F5 | next / previous git change (Rendered Markdown; code views take them themselves) |
//! | ⌘L (PCs: Ctrl+Shift+L) | the location field (a path, or `:line[:col]`); on a Mac code views take ⌘L to select lines (the palette's Focus address field still opens it there) |
//! | ⌥⌘P | insert a path at the caret |
//! | ⌘W | close the block (asks first with unsaved changes) |
//! | Esc | close the open menu, rename field, preferences, find bar or glass HUD |
//! | ⌘Q | quit |

mod git;

use std::{borrow::Cow, cell::LazyCell, rc::Rc};

use stencil_code::{Mode, keys::Chord as CodeChord};
use stencil_editor::markdown::keys::Chord as MarkdownChord;
use stencil_termview::{Keyboard, OptionAsAlt};
use stencil_ui::{
	Atom, Code, Document, EditCommand, Event, EventKind, InputEvent, Key, KeyPress, Modifiers,
	NodeId, Shortcut, Tag,
};

use super::{
	Tern, commands,
	commands::Command,
	find, keymap,
	keymap::{Action, Keymap},
	palette, prefs, tabbar,
};

/// The left Option / Alt key.
const OPTION: Key = Key::Other(Code::AltLeft);

/// How long after a sequence moves focus or a divider its last key alone
/// does it again (ms): tmux's `repeat-time` for its `bind -r` keys.
const REPEAT_MS: f64 = 500.0;

/// How long a modifier key may stay down and still be a tap, and how soon
/// after a tap's press the next tap's must come to go on with it (ms).
const TAP_MS: f64 = 500.0;

/// Modifier keys tapped alone (`keymap`'s `cmd>cmd`): the one pressed
/// alone, which becomes a tap if released in time, and the taps so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Taps {
	/// The modifier key pressed alone and when (document time, ms); `None`
	/// once anything else comes.
	down: Option<(Key, f64)>,
	/// The taps so far.
	keys: Vec<Shortcut>,
	/// When the last of `keys` was pressed (document time, ms).
	last: f64,
}

impl Taps {
	/// Notes `press` before anything handles it: anything but the held
	/// modifier's own auto-repeat ends its tap, and anything but a modifier
	/// pressed alone ends the taps so far.
	fn interrupt(&mut self, press: &KeyPress) {
		if self.down.as_ref().is_some_and(|(key, _)| *key == press.key) {
			return;
		}
		self.down = None;
		if press.lone_modifier().is_none() {
			self.keys.clear();
		}
	}

	/// Notes `press` at `at` once it reaches the keymap: a modifier key
	/// pressed alone may become a tap.
	fn arm(&mut self, press: &KeyPress, at: f64) {
		if self.down.is_none() && press.lone_modifier().is_some() {
			self.down = Some((press.key, at));
		}
	}
}

/// A key's release `up` at `at` with `taps` under way: the action that
/// applies (`here`) of the taps it finishes, and the taps after it.
/// Releasing the modifier pressed alone within [`TAP_MS`] taps it; the tap
/// goes on with the taps so far when pressed within [`TAP_MS`] of the last,
/// else starts over. Taps that run nothing and start no bound taps end.
fn release(
	keymap: &Keymap,
	taps: &Taps,
	up: &KeyPress,
	at: f64,
	here: impl Fn(&Action) -> bool,
) -> (Option<Action>, Taps) {
	let pressed = taps
		.down
		.as_ref()
		.filter(|(down, from)| *down == up.key && at - from <= TAP_MS)
		.map(|&(_, from)| from);
	let tap = up.lone_modifier().and_then(Shortcut::tap);
	let (Some(from), Some(tap)) = (pressed, tap) else {
		return (None, Taps { down: None, ..taps.clone() });
	};
	let fresh = vec![tap];
	let on = (!taps.keys.is_empty() && from - taps.last <= TAP_MS)
		.then(|| [taps.keys.as_slice(), &fresh].concat());
	for keys in on.into_iter().chain([fresh]) {
		if let Some(action) = keymap.get(&keys).iter().find(|a| here(a)) {
			return (Some(action.clone()), Taps::default());
		}
		if keymap.starts(&keys) {
			return (None, Taps { down: None, keys, last: from });
		}
	}
	(None, Taps::default())
}

/// A key sequence under way (`keymap`): the chords pressed so far.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sequence {
	/// The chords so far; empty while no sequence is under way.
	keys:         Vec<Shortcut>,
	/// Document time (ms) until which a repeating sequence's last key runs
	/// again without the chords before it; `None` while the sequence waits
	/// for its next key.
	repeat_until: Option<f64>,
}

impl Sequence {
	/// The window and the editor's synchronous policy read the same prefix.
	fn current(doc: &Document) -> Option<&Self> {
		doc.state::<Self>(doc.root())
	}

	fn store(self, doc: &mut Document) {
		let owner = doc.root();
		if self.keys.is_empty() {
			let _ = doc.take_state::<Self>(owner);
		} else {
			doc.set_state(owner, self);
		}
	}
}

/// Whether a key sequence is under way (`ctrl+b>h` after `ctrl+b`): its next
/// key is the window's, so a page with the keyboard hands it back meanwhile.
pub fn sequence_under_way(doc: &Document) -> bool {
	Sequence::current(doc).is_some()
}

/// What a key press does in the keymap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
	/// Runs a chord's action.
	Run(Action),
	/// Belongs to a sequence: starts or continues it (`None`), finishes it
	/// with an action, or ends it with a key it has no binding for (`None`).
	Sequence(Option<Action>),
}

/// What `press` does where focus is now ([`advance`]).
#[cfg(test)]
pub fn resolve(app: &Tern, press: &KeyPress) -> Option<Resolved> {
	advance(app, press).0
}

/// What `press` does where focus is now, and the sequence after it: the
/// next key of the sequence under way ([`next`]), else the first keymap
/// binding that [`applies`] of the first of its chords bound, or the first
/// key of a sequence ([`first`]). A modifier alone changes nothing. Outside
/// a sequence text fields keep keys without ⌘ or ⌃ and their own editing
/// chords on `keyboard` (Ctrl+A selects all even where a keybind took it;
/// a terminal's input is no text field here), and an Option that is no
/// Alt types the layout's characters ([`option_types`]: `|` on German ⌥7).
fn advance(app: &Tern, press: &KeyPress) -> (Option<Resolved>, Sequence) {
	let keymap = keymap::current();
	let here = Here::new(app);
	let media = media_focused(app);
	advance_in(
		&app.ui,
		&keymap,
		press,
		|action| applies_at(app, &here, action),
		|mods| option_types(app, mods),
		app.session.settings.keyboard(),
		media,
	)
}

/// [`advance`] in document `doc` with `keymap`, given which actions apply
/// (`here`), whether Option types characters (`option_types`), the
/// `keyboard`'s conventions and whether a media view has focus (`media`):
/// the app's own or as it published them for dispatch ([`KeyContext`]).
fn advance_in(
	doc: &Document,
	keymap: &Keymap,
	press: &KeyPress,
	here: impl Fn(&Action) -> bool + Copy,
	option_types: impl Fn(Modifiers) -> bool,
	keyboard: Keyboard,
	media: bool,
) -> (Option<Resolved>, Sequence) {
	if matches!(press.key, Key::Other(code) if code.is_modifier()) {
		return (None, Sequence::current(doc).cloned().unwrap_or_default());
	}
	if let Some(seq) = Sequence::current(doc)
		&& let Some((resolved, after)) = next(keymap, seq, doc.now, press, here)
	{
		return (Some(resolved), after);
	}
	let mods = press.mods;
	let chord = mods.secondary || mods.primary;
	let typed = option_types(mods) && !chord && matches!(press.key, Key::Char(_));
	let media_key = media
		&& !chord
		&& !mods.alt
		&& matches!(
			press.key,
			Key::Space
				| Key::Left
				| Key::Right
				| Key::Up
				| Key::Down
				| Key::Home
				| Key::End
				| Key::Char(_)
		);
	let field = doc.focused().is_some_and(|n| is_field_in(doc, n));
	if typed
		|| media_key
		|| (field && (!chord || super::composer::press_command(keyboard, press).is_some()))
	{
		return (None, Sequence::default());
	}
	// A character the user gave a plugin's command of a built-in block is
	// still typed where text is edited (a file's editor).
	let typing = types(press)
		&& doc
			.focused()
			.and_then(|n| doc.edit_context(n))
			.is_some_and(|context| !context.read_only);
	first(keymap, press, |action| here(action) && !(typing && keymap.native_action(action)))
}

/// Whether `press` types or edits text where text is edited: a character,
/// Space, a dead key, or a plain ↵, ⇥, ⌫ or ⌦, without ⌃, ⌥ or ⌘.
fn types(press: &KeyPress) -> bool {
	let mods = press.mods;
	!(mods.primary || mods.secondary || mods.alt)
		&& match press.key {
			Key::Char(_) | Key::Space => true,
			Key::Enter | Key::Tab | Key::Backspace | Key::Delete => !mods.shift,
			_ => press.physical.us().is_some(),
		}
}

/// Whether an audio or video file view has focus: its media keys (Space,
/// arrows, letters) are its own.
fn media_focused(app: &Tern) -> bool {
	super::file::focused(app).is_some_and(|id| {
		app.session
			.pane(id)
			.and_then(crate::session::Pane::file)
			.is_some_and(|b| matches!(b.mode, Mode::Audio | Mode::Video))
	})
}

/// Whether the Option held in `mods` types the layout's characters rather
/// than acting as Alt, by the grid's rule ([`option_types_by`]).
fn option_types(app: &Tern, mods: Modifiers) -> bool {
	let settings = &app.session.settings;
	let layout = app.ui.host_config().caps.keyboard_layout.map(Atom::text);
	option_types_by(settings.option_as_alt.alt(), layout.as_deref(), settings.keyboard(), mods)
}

/// Whether the Option held in `mods` types characters on `keyboard`: by
/// `setting`, else by the keyboard `layout` ([`OptionAsAlt::for_layout`]).
/// With neither (a headless session reports no layout) the left Option is
/// Alt and the right one types, so ⌥ shortcuts stay scriptable.
fn option_types_by(
	setting: Option<OptionAsAlt>,
	layout: Option<&str>,
	keyboard: Keyboard,
	mods: Modifiers,
) -> bool {
	let option = match (setting, layout) {
		(Some(option), _) => option,
		(None, Some(_)) => OptionAsAlt::for_layout(layout),
		(None, None) => OptionAsAlt::Left,
	};
	mods.alt && !option.is_alt(keyboard, mods)
}

/// The chords `press` may mean ([`Shortcut::pressed`]: physical key, typed
/// character, unshifted character), then a symbol typed with ⇧ without the
/// ⇧ that typed it, so tmux's `%` is ⇧5 on US keyboards and 5 itself on
/// AZERTY.
fn chords(press: &KeyPress) -> impl Iterator<Item = Shortcut> {
	let typed = match press.key {
		Key::Char(c) if press.mods.shift && !c.is_alphabetic() => Some(Shortcut {
			key:  Key::Char(c),
			mods: Modifiers { shift: false, alt_right: false, ..press.mods },
		}),
		_ => None,
	};
	Shortcut::pressed(press).chain(typed)
}

/// Whether `press` is a chord the keymap unbinds on purpose
/// ([`Keymap::unbinds`]): it goes to the program, past the composer's own
/// editing keys (`"ctrl+v": []` hands Ctrl+V to omp's own paste).
pub(super) fn unbound(press: &KeyPress) -> bool {
	let keymap = keymap::current();
	chords(press).any(|chord| keymap.unbinds(&[chord]))
}

/// Whether a sequence's last key repeats `action` on its own for
/// [`REPEAT_MS`] (tmux binds its pane keys `-r`).
const fn repeats(action: &Action) -> bool {
	matches!(action, Action::Focus(_) | Action::Resize(_))
}

/// `press` with no sequence under way: the first action that applies
/// (`here`) of its first chord bound, or the first key of a sequence.
fn first(
	keymap: &Keymap,
	press: &KeyPress,
	here: impl Fn(&Action) -> bool,
) -> (Option<Resolved>, Sequence) {
	for chord in chords(press) {
		let keys = [chord];
		if let Some(action) = keymap.get(&keys).iter().find(|a| here(a)) {
			return (Some(Resolved::Run(action.clone())), Sequence::default());
		}
		if keymap.starts(&keys) {
			let after = Sequence { keys: keys.to_vec(), repeat_until: None };
			return (Some(Resolved::Sequence(None)), after);
		}
	}
	(None, Sequence::default())
}

/// `press` while `seq` is under way at document time `now`: the action
/// that applies (`here`) of the first of its chords that finishes the
/// sequence, else the sequence it continues, else its end. In a repeat
/// window only a repeating action's key counts, and any other key goes on
/// as one of its own (`None`, as also when no sequence is under way or its
/// window has passed).
fn next(
	keymap: &Keymap,
	seq: &Sequence,
	now: f64,
	press: &KeyPress,
	here: impl Fn(&Action) -> bool,
) -> Option<(Resolved, Sequence)> {
	if seq.keys.is_empty() {
		return None;
	}
	let repeating = match seq.repeat_until {
		None => false,
		Some(until) if now <= until => true,
		Some(_) => return None,
	};
	for chord in chords(press) {
		let mut keys = seq.keys.clone();
		keys.push(chord);
		let ran = keymap
			.get(&keys)
			.iter()
			.find(|a| (!repeating || repeats(a)) && here(a));
		if let Some(action) = ran {
			let after = if repeats(action) {
				Sequence { keys: seq.keys.clone(), repeat_until: Some(now + REPEAT_MS) }
			} else {
				Sequence::default()
			};
			return Some((Resolved::Sequence(Some(action.clone())), after));
		}
		if !repeating && keymap.starts(&keys) {
			return Some((Resolved::Sequence(None), Sequence { keys, repeat_until: None }));
		}
	}
	(!repeating).then(|| (Resolved::Sequence(None), Sequence::default()))
}

/// Whether Tern runs `action` itself (the views run editor chords).
const fn is_tern(action: &Action) -> bool {
	!matches!(action, Action::Code(_) | Action::Markdown(_))
}

/// Whether `action` applies where focus is: editor chords in their views,
/// file commands in file blocks, git keys in git blocks and the Files
/// pane's git tabs, browser keys in browser blocks, the chords that act on
/// a terminal's content outside browser pages, file views and git, text
/// editing where text is focused, find steps while the find bar is open,
/// and what programs read (`text:`, Home/End) in a terminal. Under a layer
/// over the stage, what acts on the stage behind it ([`moves_stage`])
/// applies nowhere.
fn applies(app: &Tern, action: &Action) -> bool {
	applies_at(app, &Here::new(app), action)
}

/// The press a binding's keycap denotes. When the binding names a character
/// rather than a position, use the same US physical key as the keymap's
/// `same_press` check. Non-US characters retain their logical identity.
pub(super) fn binding_press(chord: &Shortcut) -> KeyPress {
	let (code, unshifted) = match chord.key {
		Key::Other(code) => (code, code.us_char()),
		key => key.us_physical(),
	};
	let mut mods = chord.mods;
	// A binding can name either the character (`%`) or its base key
	// (`shift+5`). Both presses type `%` and report `5` as unshifted.
	if let (Key::Char(c), Some(base)) = (chord.key, unshifted) {
		mods.shift |= c != base;
	}
	let key = if mods.shift {
		code.us_shifted().map_or(chord.key, Key::Char)
	} else if let (Key::Other(_), Some(c)) = (chord.key, unshifted) {
		Key::Char(c)
	} else {
		chord.key
	};
	KeyPress { key, mods, physical: stencil_ui::Physical { code, unshifted } }
}

/// Probe a binding from its first press, not from the user's in-flight
/// sequence. A physical chord can claim a character or start a prefix
/// before dispatch gets to the logical binding.
fn wins(
	map: &Keymap,
	keys: &[Shortcut],
	action: &Action,
	here: impl Fn(&Action) -> bool + Copy,
) -> bool {
	let Some((start, rest)) = keys.split_first() else {
		return false;
	};
	let (mut ran, mut seq) = first(map, &binding_press(start), here);
	for key in rest {
		if !matches!(ran, Some(Resolved::Sequence(None))) {
			return false;
		}
		let Some((result, after)) = next(map, &seq, 0.0, &binding_press(key), here) else {
			return false;
		};
		ran = Some(result);
		seq = after;
	}
	matches!(&ran, Some(Resolved::Run(a) | Resolved::Sequence(Some(a))) if a == action)
}

/// An editor can open a menu before the stage moves focus to its pane.
/// Resolve editor actions for the target mode, not the previous pane.
/// Before the first publication, don't promise a key taken by a host action.
pub(super) fn binding_wins(doc: &Document, mode: Mode, keys: &[Shortcut], action: &Action) -> bool {
	let map = keymap::current();
	let context = KeyContext::current(doc).filter(|ctx| Rc::ptr_eq(&ctx.keymap, &map));
	wins(&map, keys, action, |other| {
		other == action
			|| editor_claim(mode, other)
				.unwrap_or_else(|| context.is_none_or(|ctx| ctx.applies.contains(&address(other))))
	})
}

/// Claims determined by the target editor alone. An inactive split must
/// not inherit a notebook, browser or terminal's local shortcuts.
fn editor_claim(mode: Mode, action: &Action) -> Option<bool> {
	let data = matches!(mode, Mode::Outline | Mode::Rules);
	Some(match action {
		Action::Code(chord) => code_applies(chord, Some(mode), false, false),
		Action::Markdown(_) => mode == Mode::Rendered,
		Action::Edit(_) if data => mode == Mode::Outline,
		Action::Run(Command::Save | Command::SaveAs | Command::Revert) if data => true,
		Action::Run(
			Command::LspGoToDefinition
			| Command::LspGoToTypeDefinition
			| Command::LspGoToImplementation
			| Command::LspFindReferences
			| Command::LspCodeActions
			| Command::LspRenameSymbol
			| Command::LspHover
			| Command::LspTriggerCompletion
			| Command::LspNextDiagnostic
			| Command::LspPrevDiagnostic,
		) if !mode.is_code() => false,
		Action::Sqlite(_)
		| Action::Notebook(_)
		| Action::Board(_)
		| Action::Canvas(_)
		| Action::Disasm(_)
		| Action::Browser(_)
		| Action::Git(_)
		| Action::Send(_)
		| Action::Edge(_)
		| Action::FindStep(_)
		| Action::Run(
			Command::InspectPage
			| Command::KeepQuick
			| Command::FocusGlance
			| Command::ReleaseScreen
			| Command::ScreenFullScreen
			| Command::ScreenGrab
			| Command::CopySessionLink
			| Command::SelectAll
			| Command::Copy
			| Command::Paste
			| Command::Find
			| Command::ReplyStart,
		) => false,
		_ => return None,
	})
}

/// A shortcut for a visible control whose keys are shared with other actions.
/// The control can still show its own key while disabled (for example,
/// Execute before any SQL is typed).
pub(super) fn available_caps(app: &Tern, action: &Action) -> Vec<Cow<'static, str>> {
	let map = keymap::current();
	let here = LazyCell::new(|| Here::new(app));
	map.keys(action)
		.find(|keys| {
			wins(&map, keys, action, |other| other == action || applies_at(app, &here, other))
		})
		.map_or_default(keymap::caps)
}

/// Data hints mount before focus enters the editor. Project the target
/// mode, including the edit context that Outline (but not Rules) registers.
pub(super) fn data_keeps(app: &Tern, mode: Mode, press: &KeyPress) -> bool {
	let here =
		Here { embed: app.is_embed(), file: Some(mode), editor: Some(mode), ..Here::default() };
	is_kept(
		first(&keymap::current(), press, |action| {
			editor_claim(mode, action).unwrap_or_else(|| applies_at(app, &here, action))
		})
		.0,
	)
}

/// Where focus is, as [`applies`] reads it for every action it is asked
/// about.
#[derive(Clone, Copy, Default)]
struct Here<'a> {
	plugin_block: Option<&'a str>,
	embed:        bool,
	over_stage:   bool,
	browser:      bool,
	file:         Option<Mode>,
	procs:        bool,
	git:          bool,
	sqlite:       bool,
	sql_editor:   bool,
	notebook:     bool,
	cell_editor:  bool,
	board:        bool,
	canvas:       bool,
	disasm:       bool,
	screen:       bool,
	draft:        Option<Mode>,
	editor:       Option<Mode>,
	grid:         bool,
}

impl<'a> Here<'a> {
	fn new(app: &'a Tern) -> Self {
		let file =
			super::file::focused(app).and_then(|id| app.session.pane(id)?.file().map(|b| b.mode));
		let sqlite = super::sqlite::focused(app).is_some();
		let notebook = super::notebook::focused(app).is_some();
		// The scratch file editor takes keys before the pane it covers.
		let draft = super::draft::focused(app);
		Self {
			plugin_block: crate::plugins::focused_block(app),
			embed: app.is_embed(),
			over_stage: over_stage(app),
			browser: super::browser::focused(app),
			file,
			// Task-manager and profile blocks have no terminal content.
			procs: super::procs::focused(app) || super::profiler::focused(app),
			git: in_git(app),
			sqlite,
			// A SQLite block's SQL editor takes the editor chords (⌘⏎ stays
			// its Execute), and the font size keys zoom it.
			sql_editor: sqlite && super::sqlite::editor_focused(app),
			notebook,
			// A notebook cell's editor takes the editor chords too (its run
			// keys come first), and the font size keys zoom it.
			cell_editor: notebook && super::notebook::editor_focused(app),
			board: super::board::focused(app).is_some(),
			canvas: super::canvas::focused(app).is_some(),
			disasm: super::disasm::focused(app).is_some(),
			screen: super::screen::focused(app),
			draft,
			editor: draft.or(file),
			grid: app
				.ui
				.focused()
				.is_some_and(|n| app.ui.has_class(n, "tv-input")),
		}
	}
}

/// Which editor shortcuts run in a file, SQL editor or notebook cell.
fn code_applies(
	chord: &CodeChord,
	editor: Option<Mode>,
	sql_editor: bool,
	cell_editor: bool,
) -> bool {
	let source = editor.is_some_and(|m| m.is_code() || m == Mode::Hex);
	match chord {
		// Leave Enter to Execute SQL and Run Cell.
		CodeChord::Leave | CodeChord::NewLine(false) => source,
		CodeChord::SelectLine if sql_editor => false,
		CodeChord::Find(_) if cell_editor => false,
		CodeChord::Find(_) | CodeChord::FindStep(_) | CodeChord::UseSelection
			if editor == Some(Mode::Rendered) =>
		{
			true
		},
		_ => source || sql_editor || cell_editor,
	}
}

/// [`applies`] where focus is `here`.
fn applies_at(app: &Tern, here: &Here<'_>, action: &Action) -> bool {
	if here.embed
		&& !matches!(
			action,
			Action::Run(
				Command::Copy
					| Command::Paste
					| Command::SelectAll
					| Command::Find
					| Command::FontUp
					| Command::FontDown
					| Command::FontReset
					| Command::LineUp
					| Command::LineDown
					| Command::PageUp
					| Command::PageDown
					| Command::ScrollTop
					| Command::ScrollBottom
					| Command::PromptUp
					| Command::PromptDown
					| Command::ReplyStart
			) | Action::FindStep(_)
				| Action::Edge(_)
				| Action::Edit(_)
				| Action::Send(_)
		) {
		return false;
	}
	if moves_stage(action) && here.over_stage {
		return false;
	}
	let Here {
		browser,
		file,
		procs,
		git,
		sqlite,
		sql_editor,
		notebook,
		cell_editor,
		board,
		canvas,
		disasm,
		screen,
		draft,
		editor,
		grid,
		..
	} = *here;
	match action {
		Action::Code(chord) => code_applies(chord, editor, sql_editor, cell_editor),
		Action::Markdown(_) => editor == Some(Mode::Rendered),
		// Its chords need a focused SQLite block, which `sqlite` already read.
		Action::Sqlite(chord) => sqlite && super::sqlite::applies(app, *chord),
		Action::Notebook(chord) => super::notebook::applies(app, *chord),
		Action::Board(chord) => super::board::applies(app, *chord),
		Action::Canvas(chord) => super::canvas::applies(app, *chord),
		Action::Disasm(chord) => super::disasm::applies(app, *chord),
		Action::Edit(command) => {
			(!browser
				&& !grid
				&& !screen
				&& app
					.ui
					.focused()
					.is_some_and(|n| is_field(app, n) || app.ui.edit_context(n).is_some()))
				|| super::composer::applies(app, *command)
		},
		// Only while a closed note's or canvas's Undo toast is up; else ⌘Z
		// stays the focused view's (the editor's undo).
		Action::Run(Command::ReopenNote) => {
			super::file::note_undo_pending(app) || super::canvas::undo_pending(app)
		},
		// Only in the quick terminal, on a terminal.
		Action::Run(Command::KeepQuick) => Command::KeepQuick.available(app),
		// A terminal's own text: a field or editor keeps its select all.
		Action::Run(Command::SelectAll) => grid,
		// Where a composer holds a draft, or in the draft editor (back to
		// the composer); elsewhere ⌃G stays the program's or the view's.
		Action::Run(Command::EditDraft) => super::draft::applies(app),
		// In a chat with a glance; elsewhere ⌘. stays the view's or the
		// program's.
		Action::Run(Command::FocusGlance) => super::surface::has_glance(app),
		Action::Run(Command::FocusAddress) => browser || file.is_some(),
		Action::Run(Command::InspectPage) => browser,
		// Only while a screen block drives its host; elsewhere the program
		// gets the keys.
		Action::Run(Command::ReleaseScreen) => super::screen::controlled(app),
		// Only on a screen block; elsewhere the program gets the keys.
		Action::Run(Command::ScreenFullScreen) => super::screen::focused(app),
		Action::Run(Command::ScreenGrab) => super::screen::drives(app),
		// With tabs along the top ⌘B reaches the view or the program.
		Action::Run(Command::Sidebar) => super::vtabs::vertical(app),
		// With no widget bar to put away ⌘J reaches the view or the program.
		Action::Run(Command::WidgetBar) => Command::WidgetBar.available(app),
		// Only on an omp chat: elsewhere the keys stay the view's (a canvas
		// block's Copy as PNG on PCs).
		#[cfg(desktop)]
		Action::Run(Command::CopySessionLink) => app
			.session
			.focus_id()
			.is_some_and(|id| super::session_link::shows(app, id)),
		#[cfg(not(desktop))]
		Action::Run(Command::CopySessionLink) => false,
		// The outline and the forms edit the text in place: they save too.
		Action::Run(command @ (Command::Save | Command::SaveAs | Command::Revert)) => {
			command.available(app)
		},
		Action::Run(Command::LspGoToDefinition)
			if draft.is_none()
				&& !super::files::has_focus(app)
				&& super::file::lsp::focused_server(app).is_some_and(|s| {
					matches!(
						s.state,
						super::file::lsp::Status::Waiting | super::file::lsp::Status::Starting
					)
				}) =>
		{
			true
		},
		Action::Run(
			cmd @ (Command::LspGoToDefinition
			| Command::LspGoToTypeDefinition
			| Command::LspGoToImplementation
			| Command::LspFindReferences
			| Command::LspCodeActions
			| Command::LspRenameSymbol
			| Command::LspHover
			| Command::LspTriggerCompletion
			| Command::LspNextDiagnostic
			| Command::LspPrevDiagnostic),
		) => draft.is_none() && !super::files::has_focus(app) && cmd.available(app),
		Action::Run(Command::GoToLine) => {
			file.is_some_and(Mode::is_text) || super::draft::value_focused(app)
		},
		Action::Run(
			Command::FormatDocument | Command::DocumentSymbols | Command::WorkspaceSymbols,
		) => file.is_some_and(Mode::is_text),
		Action::Run(Command::ToggleSource) => {
			matches!(
				file,
				Some(
					Mode::Rendered
						| Mode::Diagram
						| Mode::Source
						| Mode::Outline
						| Mode::Form
						| Mode::Packages
						| Mode::Rules
				)
			)
		},
		// Code views keep ⌃⇧↑↓ for their carets, notebooks for moving cells
		// (the palette parks them); rendered Markdown has no carets to add,
		// so it parks. The open hand takes them anywhere.
		Action::Run(Command::ParkPane | Command::ParkedPanes) => {
			app.park.is_open()
				|| !(file.is_some_and(Mode::is_code) || draft.is_some() || sql_editor || notebook)
		},
		Action::Run(Command::ToggleWrap | Command::InsertSnippet) => file.is_some_and(Mode::is_code),
		Action::Run(
			Command::NextChange
			| Command::PrevChange
			| Command::NavigateBack
			| Command::NavigateForward,
		) => file.is_some(),
		Action::Run(Command::InsertPath) => {
			file.is_none_or(Mode::is_text) && draft.is_none() && !browser && !git && !screen
		},
		// Images and PDFs zoom with the font size keys; a screen's host gets
		// them.
		Action::Run(Command::FontUp | Command::FontDown | Command::FontReset) => {
			!matches!(file, Some(Mode::Image | Mode::Pdf)) && !sql_editor && !cell_editor && !screen
		},
		// A task-manager block copies its selected rows and finds with its
		// filter; a screen block copies on its host.
		// A surface `doc` being edited copies its own selection (`edit.copy`).
		Action::Run(Command::Copy) => {
			!browser && file.is_none() && draft.is_none() && !git && !super::surface::doc_editing(app)
		},
		Action::Run(Command::Find) => file.is_none() && draft.is_none() && !git && !screen && !disasm,
		// A screen block pastes on its host; a focused text field takes the
		// editor's paste.
		Action::Run(Command::Paste) => {
			!browser
				&& file.is_none()
				&& draft.is_none()
				&& !procs
				&& !git
				&& !sqlite
				&& !notebook
				&& !board
				&& !disasm
				&& !app
					.ui
					.focused()
					.is_some_and(|n| is_field(app, n) || app.ui.edit_context(n).is_some())
		},
		// Only in a chat: elsewhere its keys jump to the previous prompt.
		Action::Run(Command::ReplyStart) => {
			!browser && file.is_none() && Command::ReplyStart.available(app)
		},
		Action::Run(
			Command::PasteSelection
			| Command::LineUp
			| Command::LineDown
			| Command::PageUp
			| Command::PageDown
			| Command::ScrollTop
			| Command::ScrollBottom
			| Command::PromptUp
			| Command::PromptDown
			| Command::OpenScrollback
			| Command::CopyCommand
			| Command::CopyCommandOutput
			| Command::FoldOutput
			| Command::Clear
			| Command::Restart,
		) => {
			!browser
				&& file.is_none()
				&& draft.is_none()
				&& !procs
				&& !git
				&& !sqlite
				&& !notebook
				&& !board
				&& !canvas
				&& !disasm
				&& !screen
		},
		// Git keys need focus in a git block or the Changes or Refs tab, which
		// `git` ([`in_git`]) already read.
		Action::Git(key) => git && git::applies(app, *key),
		// In the browser block itself, not the Files pane beside it; its
		// tab keys only once it has tabs.
		Action::Browser(key) => {
			browser
				&& !git
				&& !super::files::has_focus(app)
				&& (!key.on_tabs() || super::browser::tabbed(app))
		},
		Action::FindStep(_) => file.is_none() && find::is_open(app),
		Action::Send(_) => grid,
		Action::Plugin(name) => match app.plugins.scope(name) {
			Some(block) => here.plugin_block == Some(block),
			None => app.plugins.keys().actions.contains(name.as_ref()),
		},
		Action::Edge(_) => {
			grid
				&& app
					.session
					.focused()
					.and_then(|p| p.term.as_ref())
					.is_some_and(|t| !t.screen().alt_screen())
		},
		_ => true,
	}
}

/// Whether `action` acts on the stage: shows another tab, moves focus to
/// another pane, or rearranges or closes the active tab's panes. A layer
/// over the stage ([`KeyCapture::OverStage`]) holds these keys.
const fn moves_stage(action: &Action) -> bool {
	matches!(
		action,
		Action::Tab(_)
			| Action::LastTab
			| Action::Focus(_)
			| Action::Resize(_)
			| Action::Run(
				Command::NextTab
					| Command::PrevTab
					| Command::NextTabAcross
					| Command::PrevTabAcross
					| Command::ShowPreviousTab
					| Command::MoveTabLeft
					| Command::MoveTabRight
					| Command::CloseTab
					| Command::NextPane
					| Command::PrevPane
					| Command::SplitRight
					| Command::SplitDown
					| Command::Equalize
					| Command::GrowPane
					| Command::ShrinkPane
					| Command::SizePane(_)
					| Command::Zoom
					| Command::BroadcastInput
					| Command::MovePane(_)
					| Command::NextLayout
					| Command::Layout(_)
			)
	)
}

/// Whether `command`'s chord runs it where focus is, for menus that show the
/// chord beside it (a notebook keeps ⌃⇧↓ for its cells).
pub fn runs(app: &Tern, command: Command) -> bool {
	applies(app, &Action::Run(command))
}

/// Whether focus is in a git block or the Files pane's Changes or Refs tab
/// (the terminal's chords don't apply there).
fn in_git(app: &Tern) -> bool {
	let block =
		app.session.focused().is_some_and(|p| p.git().is_some()) && !super::files::has_focus(app);
	block || super::git::changes::has_focus(app) || super::git::refs::has_focus(app)
}

/// Whether `press` is the app's rather than the focused grid's or view's:
/// Tern's actions and every key of a sequence.
#[cfg(test)]
pub fn kept(app: &Tern, press: &KeyPress) -> bool {
	is_kept(resolve(app, press))
}

/// Whether what a key resolved to is the app's: a Tern action or a key of a
/// sequence.
fn is_kept(resolved: Option<Resolved>) -> bool {
	match resolved {
		Some(Resolved::Run(action)) => is_tern(&action),
		Some(Resolved::Sequence(_)) => true,
		None => false,
	}
}

/// What the keymap reads of the app to claim a key during dispatch, ahead
/// of the focused grid, field or view that would encode or consume it
/// ([`claims`], [`grid_keeps`], [`kept_in_file`]): published on the
/// document's root at the end of every turn ([`publish`]), as the app
/// stands for the next input. What the key does still runs with the app,
/// after dispatch ([`keydown_app`]).
pub(super) struct KeyContext {
	/// The keymap the context was read with.
	keymap:         Rc<Keymap>,
	/// The actions in `keymap` that apply where focus is ([`applies`]), by
	/// address: `keymap` stays alive and unchanged with them.
	applies:        stencil_hash::HashSet<usize>,
	/// The Option as Alt setting ([`option_types_by`]).
	option:         Option<OptionAsAlt>,
	/// The keyboard keys are read on.
	keyboard:       Keyboard,
	/// An audio or video view has focus ([`media_focused`]).
	media:          bool,
	/// What the focused composer takes.
	composer:       super::composer::Keys,
	/// Ctrl+C copies text selected in the focused pane's grid
	/// ([`super::transcript::takes`]).
	copies:         bool,
	/// A plain Escape closes a surface popover or a canvas glimpse
	/// ([`closes_popover`]).
	closes_popover: bool,
	/// A plain Escape takes omp back from a subagent
	/// ([`super::surface::leaves_agent`]).
	leaves_agent:   bool,
	/// A web page in the focused chat has the keyboard
	/// ([`super::surface::web_focused`]).
	web:            bool,
	/// A surface `doc` is being edited ([`super::surface::doc_editing`]).
	doc_editing:    bool,
	/// The settings sheet has focus ([`prefs::key`]).
	prefs:          bool,
	/// The focused pane's program ended: ↵ restarts it ([`restart_ended`]).
	ended:          bool,
	/// The extra keys hold modifiers for the next character
	/// ([`super::extrakeys::text`]).
	extra_held:     bool,
	/// What each pane's grid asks of the app.
	panes:          stencil_hash::HashMap<u64, PaneKeys>,
}

/// What pane's grid asks of the app while it is dispatched to.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PaneKeys {
	/// Plain `PageUp` and `PageDown` page its scrollback while a program runs,
	/// and while it sleeps (`TermPolicy::pages`).
	pub(super) pages: bool,
	/// What its starting agent is not ready for (`TermPolicy::holds`).
	pub(super) hold:  super::composer::Hold,
}

impl KeyContext {
	/// The context published on `doc`.
	pub(super) fn current(doc: &Document) -> Option<&Self> {
		doc.state::<Self>(doc.root())
	}

	/// What pane `id`'s grid asks of the app.
	pub(super) fn pane(&self, id: u64) -> PaneKeys {
		self.panes.get(&id).copied().unwrap_or_default()
	}

	/// Whether a web page in the focused chat has the keyboard.
	pub(super) const fn web(&self) -> bool {
		self.web
	}

	/// Whether the extra keys hold modifiers for the next character.
	pub(super) const fn extra_held(&self) -> bool {
		self.extra_held
	}

	/// Whether typed text goes to the focused composer.
	pub(super) const fn composer_inserts(&self) -> bool {
		self.composer.inserts()
	}

	/// What `press` does in `doc` ([`advance`]).
	fn resolve(&self, doc: &Document, press: &KeyPress) -> Option<Resolved> {
		let layout = doc.host_config().caps.keyboard_layout.map(Atom::text);
		let here = |action: &Action| self.applies.contains(&address(action));
		let option = |mods| option_types_by(self.option, layout.as_deref(), self.keyboard, mods);
		advance_in(doc, &self.keymap, press, here, option, self.keyboard, self.media).0
	}

	/// Whether `press`, which resolved to `resolved`, runs a plugin command of
	/// a built-in block by its default key: the block's own keys come first,
	/// also those the keymap does not know (rendered Markdown's ⌘⌥0). A key
	/// the user gave the command comes before them ([`recorded_event`]).
	fn yields(&self, press: &KeyPress, resolved: Option<&Resolved>) -> bool {
		matches!(resolved, Some(Resolved::Run(action))
			if self.keymap.native_action(action)
				&& !chords(press).any(|chord| self.keymap.recorded(&chord, action)))
	}

	/// Whether `press` is the transcript's copy ([`super::transcript::takes`]).
	fn copies(&self, press: &KeyPress) -> bool {
		let m = press.mods;
		self.copies
			&& m.primary
			&& !(m.secondary || m.alt || m.shift)
			&& matches!(press.latin_key(), Key::Char('c' | 'C'))
	}
}

/// The address of `action` in its keymap ([`KeyContext::applies`]).
fn address(action: &Action) -> usize {
	std::ptr::from_ref(action).addr()
}

/// What [`KeyContext`] was last published from: the document's generation
/// (any DOM, focus, style or edit change bumps it), the session revision and
/// the keymap in effect.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Published {
	generation: u64,
	session:    u64,
	keymap:     usize,
}

/// [`publish`] once per change, for the window's turns and ticks: a frame or
/// pointer move that changed nothing it reads keeps the context it has.
pub(super) fn refresh(app: &mut Tern) {
	let root = app.ui.root();
	let now = Published {
		generation: app.ui.generation(),
		session:    app.session.version,
		keymap:     Rc::as_ptr(&keymap::current()).addr(),
	};
	if app.ui.state::<Published>(root) == Some(&now) {
		return;
	}
	let _span = tracing::trace_span!("keys_publish").entered();
	publish(app);
	// After publishing, which may have bumped the generation itself.
	let after = Published { generation: app.ui.generation(), ..now };
	app.ui.set_state(root, after);
}

/// Publishes the app's [`KeyContext`] on its document: at the end of every
/// turn ([`refresh`]), and before app code dispatches input itself.
pub(super) fn publish(app: &mut Tern) {
	let keymap = keymap::current();
	let here = Here::new(app);
	// Sized as last time: the set grows without rehashing as it fills.
	let before = KeyContext::current(&app.ui).map_or(0, |ctx| ctx.applies.len());
	let mut applies = stencil_hash::HashSet::with_capacity_and_hasher(before, Default::default());
	applies.extend(
		keymap
			.binds()
			.iter()
			.flat_map(|(_, actions)| actions)
			.filter(|action| applies_at(app, &here, action))
			.map(address),
	);
	let escape = KeyPress::new(Key::Escape, Modifiers::default());
	let ctrl_c = KeyPress::new(Key::Char('c'), Modifiers { primary: true, ..Modifiers::default() });
	// Only visible panes (not hidden tabs with `.off`) can receive keyboard
	// dispatch, so skip hidden panes to avoid locking background parsers or
	// walking surface trees for off-screen tabs on every turn.
	let ids: Vec<u64> = app
		.stage
		.grid_handles()
		.filter(|&(_, root, _)| !app.ui.has_class(root, "off"))
		.map(|(id, ..)| id)
		.collect();
	let mut panes = stencil_hash::HashMap::with_capacity_and_hasher(ids.len(), Default::default());
	for id in ids {
		// A sleeping pane's PageUp and PageDown scroll it, never waking its
		// program.
		let pages = app.session.pane(id).is_some_and(|p| {
			p.hibernated
				|| p
					.term
					.as_ref()
					.zip(app.stage.surfaces(id))
					.is_some_and(|(term, views)| views.pages(&app.ui, term))
		});
		let hold = super::composer::hold(app, id);
		panes.insert(id, PaneKeys { pages, hold });
	}
	let settings = &app.session.settings;
	let context = KeyContext {
		applies,
		option: settings.option_as_alt.alt(),
		keyboard: settings.keyboard(),
		media: media_focused(app),
		composer: super::composer::Keys::of(app),
		copies: super::transcript::takes(app, &ctrl_c),
		closes_popover: closes_popover(app, &escape),
		leaves_agent: super::surface::leaves_agent(app, &escape),
		web: super::surface::web_focused(app),
		doc_editing: super::surface::doc_editing(app),
		prefs: prefs::has_focus(app),
		ended: !prefs::has_focus(app) && app.session.focused().is_some_and(|p| !p.alive()),
		extra_held: super::extrakeys::holds_mods(app),
		panes,
		keymap,
	};
	let root = app.ui.root();
	app.ui.set_state(root, context);
	super::surface::sync_tray_keys(app);
}

/// Whether Tern's keymap takes `press` where focus is in `doc`, as the
/// window's keydown listener does after the focused element left it
/// ([`keydown_app`]): a view or screen that passes a key on to the window
/// prevents and stops it when this is true, and still has the app run it.
/// Decided during dispatch, from the published [`KeyContext`].
pub(crate) fn claims(doc: &Document, press: &KeyPress) -> bool {
	let Some(ctx) = KeyContext::current(doc) else {
		return false;
	};
	let (key, mods) = (press.key, press.mods);
	if matches!(key, Key::Other(code) if code.is_modifier()) {
		return false;
	}
	let chord = mods.primary || mods.secondary;
	let plain_escape = key == Key::Escape && mods == Modifiers::default();
	if doc.layer_owns_keys() {
		return plain_escape;
	}
	if plain_escape && doc.layer_owns_back() {
		return true;
	}
	// A chat's web page has the keyboard: no key without ⌘ or ⌃ goes on.
	if ctx.web {
		return !chord;
	}
	if ctx.doc_editing {
		if plain_escape {
			return true;
		}
		if !chord {
			return false;
		}
	}
	if plain_escape && ctx.leaves_agent {
		return true;
	}
	if ctx.prefs
		&& mods.primary
		&& !(mods.secondary || mods.alt || mods.shift)
		&& matches!(key, Key::Char('w' | 'W' | 'f' | 'F'))
	{
		return true;
	}
	match ctx.resolve(doc, press) {
		Some(Resolved::Sequence(_)) => true,
		resolved => {
			ctx.copies(press)
				|| ctx.composer.takes(press)
				|| match resolved {
					Some(Resolved::Run(action)) if is_tern(&action) => true,
					_ if chord => false,
					// Escape puts off one layer of chrome, or ends a git
					// interaction ([`dismiss_chrome`], [`git_escape`]).
					_ => key == Key::Escape || (key == Key::Enter && ctx.ended),
				}
		},
	}
}

/// Whether a focused grid hands `press` to the app (`TermPolicy::keeps`):
/// the transcript's copy, the composer's keys, Tern's actions and every key
/// of a sequence, an Escape that closes a popover or leaves a subagent, and
/// every key while a chat's web page has the keyboard.
pub(super) fn grid_keeps(doc: &Document, _: NodeId, press: &KeyPress) -> bool {
	let Some(ctx) = KeyContext::current(doc) else {
		return false;
	};
	let plain_escape = press.key == Key::Escape && press.mods == Modifiers::default();
	ctx.web
		|| ctx.copies(press)
		|| ctx.composer.takes(press)
		|| (plain_escape && (doc.layer_owns_back() || ctx.closes_popover || ctx.leaves_agent))
		|| is_kept(ctx.resolve(doc, press))
}

/// Whether the focused grid's text takes `press` ahead of the window's
/// shortcuts: the transcript's copy, the composer's editing keys and the
/// `edit.*` keybinds that apply to it. A chat tray hands the keyboard back
/// to the composer for them ([`super::surface::tray_key`]).
pub(crate) fn edits_grid(doc: &Document, press: &KeyPress) -> bool {
	let Some(ctx) = KeyContext::current(doc) else {
		return false;
	};
	ctx.copies(press)
		|| ctx.composer.takes(press)
		|| matches!(ctx.resolve(doc, press), Some(Resolved::Run(Action::Edit(_))))
}

/// Whether `press` is one of `action`'s keys wherever focus is, for views
/// that look a chord up themselves: a screen block passing its release
/// chord through, a dialog's text fields their Set NULL.
pub fn binds(press: &KeyPress, action: &Action) -> bool {
	let keymap = keymap::current();
	chords(press).any(|chord| keymap.get(&[chord]).contains(action))
}

/// Whether a focused grid hands a plain Escape to the app because its pane
/// shows a surface popover (omp's todo list), which the Escape closes
/// ([`dismiss_chrome`]) instead of interrupting the program, a tab or
/// session is being dragged, which it puts back, it is a canvas shown as
/// the glimpse, which reads no keys and closes as a file glimpse does, or a
/// pane is summoned, which it puts off ([`super::summon`]).
pub fn closes_popover(app: &Tern, press: &KeyPress) -> bool {
	matches!(press.key, Key::Escape)
		&& press.mods == Modifiers::default()
		&& (app.ui.layer_owns_back()
			|| super::surface::popover_open(app)
			|| super::glimpse::canvas_focused(app))
}

/// Whether a focused code, hex or Markdown view hands `press` to the app
/// (`CodePolicy::keeps`): Tern's actions and every key of a sequence. A
/// plugin's default key ([`KeyContext::yields`]) reaches the app only when the
/// view has nothing of its own on it, as it does past Vim's catch-all.
pub(super) fn kept_in_file(doc: &Document, root: NodeId, press: &KeyPress) -> bool {
	KeyContext::current(doc).is_some_and(|ctx| {
		let resolved = ctx.resolve(doc, press);
		if ctx.yields(press, resolved.as_ref()) {
			return stencil_code::vim::swallows(doc, root, press);
		}
		is_kept(resolved)
	})
}

/// The code or hex view chord `press` runs where focus is
/// (`CodePolicy::chord`): rebound and context-dependent editor keys
/// included, none for a key Tern took ([`kept_in_file`]).
pub(super) fn code_chord(doc: &Document, _: NodeId, press: &KeyPress) -> Option<CodeChord> {
	match KeyContext::current(doc)?.resolve(doc, press)? {
		Resolved::Run(Action::Code(chord)) => Some(chord),
		_ => None,
	}
}

/// The rendered Markdown chord `press` runs where focus is
/// (`EditorPolicy::markdown_chord`).
pub(super) fn markdown_chord(doc: &Document, _: NodeId, press: &KeyPress) -> Option<MarkdownChord> {
	match KeyContext::current(doc)?.resolve(doc, press)? {
		Resolved::Run(Action::Markdown(chord)) => Some(chord),
		_ => None,
	}
}

/// The key policy every code view in Tern starts from: the app keeps its
/// actions and sequences ([`kept_in_file`]) and the keymap picks the
/// editor's chords ([`code_chord`]). Views add their own keys to `keeps`.
pub(in crate::view) fn code_policy() -> stencil_code::CodePolicy {
	stencil_code::CodePolicy {
		keeps: Some(Rc::new(kept_in_file)),
		chord: code_chord,
		keys: code_keys,
		..stencil_code::CodePolicy::default()
	}
}

/// The shortcut code views show for `chord`
/// ([`stencil_code::CodePolicy::keys`]). Tern's own commands step through a
/// file's changes.
pub(in crate::view) fn code_keys(_: &Document, chord: CodeChord) -> String {
	keymap::shown_label(&match chord {
		CodeChord::StepChange(false) => Action::Run(Command::NextChange),
		CodeChord::StepChange(true) => Action::Run(Command::PrevChange),
		chord => Action::Code(chord),
	})
}

/// Puts `settings.json`'s preset, the plugins' binds and `keybinds` in
/// effect (ending a sequence under way) and rebuilds the menu bar, which
/// shows them; `keybinds` entries that do not parse or were left out raise
/// an error toast.
pub fn apply(app: &mut Tern) {
	Sequence::default().store(&mut app.ui);
	let errors = keymap::apply(&app.session.settings, app.plugins.keys());
	app.bar.set_bar(super::window::menu_bar(app));
	refresh_editor_keys(app);
	if let Some(first) = errors.first() {
		let more = match errors.len() {
			1 => String::new(),
			n => stencil_i18n::tr!(
				"core.keys.and_value1_more",
				value1 = stencil_i18n::Arg::display(&(n - 1))
			),
		};
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Error,
			&stencil_i18n::tr!("core.keys.some_keybinds_were_left_out"),
			&format!("{first}{more}"),
		);
	}
}

/// Relabel mounted editors when bindings or their layout-dependent claims
/// change.
pub(super) fn refresh_editor_keys(app: &mut Tern) {
	for &handle in app.stage.registered_views::<stencil_editor::FileHandle>() {
		if let Some(mut policy) = app
			.ui
			.context::<stencil_editor::EditorPolicy>(handle.root())
			.cloned()
		{
			super::file::editor_host::refresh_keys(app, &mut policy);
			app.ui.provide(handle.root(), policy);
		}
		handle.with_view(&mut app.ui, |ui, view| view.refresh_keys(ui));
	}
}

/// Puts the keymap in effect and installs the document-level key handlers
/// and the press listener ending a modifier tap.
pub fn install(app: &mut Tern) {
	apply(app);
	let body = app.ui.body();
	app.ui.on(body, EventKind::KeyDown, keydown_event);
	app.ui.on(body, EventKind::KeyUp, keyup_event);
	app.ui.on_capture(body, EventKind::KeyDown, interrupt_event);
	app.ui.on_capture(body, EventKind::KeyDown, recorded_event);
	app.ui
		.on_capture(body, EventKind::PointerDown, interrupt_event);
	app.ui
		.on_capture(body, EventKind::KeyDown, follow_numbers_event);
	app.ui
		.on_capture(body, EventKind::KeyUp, follow_numbers_event);
	// omp's ←← and Escape echoes, ahead of the composer's own keys.
	app.ui
		.on_capture(body, EventKind::KeyDown, super::surface::tray_keys);
	app.ui
		.on_capture(body, EventKind::KeyUp, super::surface::tray_keys);
	// Keys a program's field hears held, ahead of the grid's own keys.
	for kind in [EventKind::KeyDown, EventKind::KeyUp, EventKind::FocusOut] {
		app.ui.on_capture(body, kind, super::surface::hold::event);
	}
}

fn follow_numbers_event(doc: &mut Document, ev: &mut Event) {
	// A `KeyScope::Local` surface keeps every shortcut from the window behind
	// it.
	let Some(press) = ev.key_press() else {
		return;
	};
	if doc.layer_owns_keys() {
		return;
	}
	let down = ev.kind == EventKind::KeyDown;
	// The tab lists restyle themselves ([`tabbar::hold_numbers`]).
	super::defer_tracked(doc, move |app| follow_numbers(app, &press, down));
}

/// The document's capture-phase key listener: follows ⌥ or ⌘ alone held for
/// the tabs' numbers ([`numbers`], [`tabbar::hold_numbers`]) whatever
/// handles the key, as a focused grid keeps
/// ⌥⌫ from the document's own listeners. ⌥ shows none while the left ⌥
/// types characters ([`option_types`]).
fn follow_numbers(app: &mut Tern, press: &KeyPress, down: bool) {
	let held = tabbar::numbers_held(app);
	let typing = option_types(app, Modifiers { alt: true, alt_right: false, ..press.mods });
	let keyboard = app.session.settings.keyboard();
	tabbar::hold_numbers(app, numbers(held, press, down, !typing, keyboard));
}

/// The document's capture-phase keydown listener for the keys the user gave
/// plugin commands of a built-in block ([`Keymap::recorded`]): the block's
/// own handlers (a file list's J, K and type-ahead) would stop them first.
fn recorded_event(doc: &mut Document, ev: &mut Event) {
	if !KeyContext::current(doc).is_some_and(|ctx| ctx.keymap.has_recorded())
		|| doc.layer_owns_keys()
	{
		return;
	}
	let Some(press) = ev.key_press() else {
		return;
	};
	let recorded = KeyContext::current(doc).is_some_and(|ctx| match ctx.resolve(doc, &press) {
		Some(Resolved::Run(action)) => {
			chords(&press).any(|chord| ctx.keymap.recorded(&chord, &action))
		},
		_ => false,
	});
	if !recorded {
		return;
	}
	ev.prevent();
	ev.stop();
	let (mods, time) = (ev.mods, ev.time);
	super::defer_tracked(doc, move |app| keydown_app(app, &press, mods, time));
}

fn interrupt_event(doc: &mut Document, ev: &mut Event) {
	let press = ev.key_press();
	// Only the taps under way change; nothing shows them.
	super::defer_tracked(doc, move |app| interrupt(app, press.as_ref()));
}

/// The document's capture-phase key and pointer press listener: ends the
/// modifier tap under way, whatever handles the press ([`Taps`]). A key
/// other than a bare modifier is typing wherever it goes (a terminal, an
/// editor, a page's or a dialog's field), which a pane waiting on you
/// waits out ([`super::summon::typed`]).
fn interrupt(app: &mut Tern, press: Option<&KeyPress>) {
	match press {
		Some(press) => {
			app.input.taps.interrupt(press);
			if press.key.modifier().is_none() {
				super::summon::typed(app);
			}
		},
		None => app.input.taps = Taps::default(),
	}
}

/// Whether keyboard focus sits inside a modal dialog or menu other than the
/// phone shell's navigation drawer.
fn focused_in_dialog(app: &Tern) -> bool {
	app.ui.focused().is_some_and(|focused| {
		app.ui
			.closest(focused, "dialog,[role=dialog],[role=alertdialog],[role=menu]")
			.is_some_and(|root| {
				app.ui
					.attr(root, "id")
					.and_then(|value| value.text())
					.as_deref()
					!= Some("tn-drawer")
			})
	})
}

/// Stage commands do not bypass a presented card, even when focus moves.
fn over_stage(app: &Tern) -> bool {
	app.ui.input_trap() >= stencil_ui::top_layer::InputTrap::OverStage
}

fn local_keys(app: &Tern) -> bool {
	app.ui.layer_owns_keys()
}

fn blocks_back(app: &Tern) -> bool {
	app.ui.layer_owns_back() || focused_in_dialog(app)
}

/// Android navigation, not a key for the focused program. Transients keep
/// their own Escape handlers; only the unobscured phone shell goes back
/// ([`super::phone::back`]: up a level of a child page, else its drawer).
/// The Android host gives a visible software keyboard Back first.
pub fn back(app: &mut Tern) -> bool {
	if !super::phone::on(app) || blocks_back(app) {
		return false;
	}
	dismiss_chrome(app) || super::phone::back(app)
}

/// Presented surfaces own Escape in paint order. Non-surface interactions
/// follow: a chat's popovers, a git interaction, the find bar, then focus on
/// the window's chrome.
fn dismiss_chrome(app: &mut Tern) -> bool {
	stencil_kit::dismiss_top_layer(&mut app.ui)
		|| super::surface::escape(app)
		|| git_escape(app)
		|| close_find(app)
		|| super::tabbar::escape_chrome(app)
}

/// Esc with the find bar open (and its field unfocused): closes it.
fn close_find(app: &mut Tern) -> bool {
	let open = find::is_open(app);
	if open {
		find::close(app);
	}
	open
}

/// The document keydown listener.
///
/// What the keymap takes is decided here, during dispatch, from what the
/// app published ([`claims`]): the key is prevented and stopped before the
/// window, the menu bar or a text field's default sees it, as the focused
/// grid left it ([`grid_keeps`]). The action runs with the app right after
/// ([`keydown_app`]).
fn keydown_event(doc: &mut Document, ev: &mut Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	// A chat tray's cards have the keyboard: what they left goes on to the
	// program before the window's shortcuts, as from the composer.
	if super::surface::tray_key(doc, ev) {
		return;
	}
	let key = press.key;
	if doc.layer_owns_keys() {
		if matches!(key, Key::Escape) && stencil_kit::dismiss_top_layer(doc) {
			ev.prevent();
			ev.stop();
		}
		return;
	}
	// A `KeyScope::Back` surface (a summoned pane, tab/pane drag, peek) owns
	// plain Escape whatever it shows: it puts one layer off.
	if matches!(key, Key::Escape) && press.mods == Modifiers::default() && doc.layer_owns_back() {
		ev.prevent();
		ev.stop();
		super::defer(doc, |app| {
			let _ = dismiss_chrome(app);
		});
		return;
	}
	// The focused view ran its own key, which a plugin's default gives way to.
	if ev.is_prevented()
		&& KeyContext::current(doc)
			.is_some_and(|ctx| ctx.yields(&press, ctx.resolve(doc, &press).as_ref()))
	{
		return;
	}
	if claims(doc, &press) {
		ev.prevent();
		ev.stop();
	}
	let mods = ev.mods;
	let time = ev.time;
	// A key that only types re-renders nothing: [`keydown_app`] marks the
	// window edited where the keymap or the chrome acted.
	super::defer_tracked(doc, move |app| keydown_app(app, &press, mods, time));
}

/// What the document keydown listener has the app do with `press`
/// ([`keydown_event`]); views that pass keys on to the window run it too,
/// having claimed them ([`claims`]).
pub(super) fn keydown_app(app: &mut Tern, press: &KeyPress, mods: Modifiers, time: f64) {
	let _span = tracing::trace_span!("keymap_dispatch").entered();
	if keydown_acts(app, press, mods, time) {
		app.edited();
	}
}

/// [`keydown_app`]'s dispatch; whether it acted, beyond what the hovered
/// links, a picture in picture's see-through, the taps and the key
/// sequence follow by themselves.
fn keydown_acts(app: &mut Tern, press: &KeyPress, mods: Modifiers, time: f64) -> bool {
	let key = press.key;
	super::termlinks::modifiers(app, mods);
	if matches!(key, OPTION) {
		super::pip::option(app, true);
	}
	if local_keys(app) {
		return matches!(key, Key::Escape) && stencil_kit::dismiss_top_layer(&mut app.ui);
	}
	if matches!(key, Key::Escape)
		&& press.mods == Modifiers::default()
		&& app.ui.layer_owns_back()
		&& dismiss_chrome(app)
	{
		return true;
	}
	// A web page in the focused chat has the keyboard (a click into it):
	// Escape hands it back to the chat, and no other key that reaches the
	// window is the program's or the composer's. Chords go on unprevented,
	// to the menu bar and the page (⌘C copies in the page).
	if super::surface::web_focused(app) {
		if matches!(key, Key::Escape) && press.mods == Modifiers::default() {
			super::surface::leave_web(app);
			return true;
		}
		return false;
	}
	// A surface `doc` being edited (an omp plan) has the keyboard: its own
	// handlers took what it reads, Escape ends the editing, and no other key
	// without ⌘ or ⌃ is the window's. Chords go on to the keymap (the
	// palette, tabs, the editing commands it sends the doc).
	if super::surface::doc_editing(app) {
		if matches!(key, Key::Escape) && press.mods == Modifiers::default() {
			super::surface::leave_doc(app);
			return true;
		}
		if !mods.primary && !mods.secondary {
			return false;
		}
	}
	// omp's way back from a subagent (Esc on an empty draft; ←← is
	// `surface::tray_keys`'), taken here so it never depends on the keys
	// reaching omp as it reads them.
	if super::surface::leave_agent(app, press) {
		return true;
	}
	app.input.taps.arm(press, time);
	let (resolved, after) = advance(app, press);
	prefs::key(app, &key, mods) || {
		after.store(&mut app.ui);
		match resolved {
			Some(Resolved::Sequence(action)) => {
				if let Some(action) = action {
					pressed(app, action);
				}
				true
			},
			resolved => {
				super::transcript::key(app, press)
					|| super::composer::key(app, press)
					|| match resolved {
						Some(Resolved::Run(action)) if is_tern(&action) => {
							pressed(app, action);
							true
						},
						_ if mods.primary || mods.secondary => false,
						_ => match key {
							Key::Escape => dismiss_chrome(app),
							Key::Enter => !prefs::has_focus(app) && restart_ended(app),
							_ => false,
						},
					}
			},
		}
	}
}

fn keyup_event(doc: &mut Document, ev: &mut Event) {
	let mods = ev.mods;
	let time = ev.time;
	let up = ev.key_press();
	// Marks the window edited only when a modifier tap ran an action.
	super::defer_tracked(doc, move |app| keyup_app(app, mods, time, up.as_ref()));
}

/// The document keyup listener: tracks ⌥ for pictures in picture and the
/// link modifier for terminal links, and runs what modifier taps bind
/// ([`Taps`]).
pub(super) fn keyup_app(app: &mut Tern, mods: Modifiers, time: f64, up: Option<&KeyPress>) {
	super::termlinks::modifiers(app, mods);
	let Some(up) = up else {
		return;
	};
	if matches!(up.key, OPTION) || !mods.alt {
		super::pip::option(app, false);
	}
	let keymap = keymap::current();
	let (ran, after) = release(&keymap, &app.input.taps, up, time, |a| applies(app, a));
	app.input.taps = after;
	if let Some(action) = ran {
		Sequence::default().store(&mut app.ui);
		pressed(app, action);
		app.edited();
	}
}

/// Whether a tab-picking modifier alone is held for the tabs' numbers after
/// a key event (`down`: a press; `held`: whether it was before it): the
/// left ⌥ (when `option` lets it pick tabs rather than type) or ⌘ —
/// Ctrl+Shift on a PC `keyboard`, where ⌘ chords land — from the press
/// completing it until a modifier goes up, another joins or a key other
/// than a digit goes down (⌥⌫ or ⌘T picks no tab). Hosts report a modifier
/// key's own flag before (Wayland) or after (macOS, the web) its change, so
/// a modifier's own event sets its flag by `down`, every other key's by the
/// flags it carries.
fn numbers(held: bool, press: &KeyPress, down: bool, option: bool, keyboard: Keyboard) -> bool {
	let mut m = press.mods;
	let picks = |m: Modifiers| {
		let option_alone = option && m.alt && !m.alt_right && !(m.secondary || m.shift || m.primary);
		let cmd = if keyboard.is_pc() {
			m.primary && m.shift
		} else {
			m.primary && !m.shift
		};
		option_alone || (cmd && !m.alt && !m.secondary)
	};
	match press.key {
		Key::Other(code) if code.is_modifier() => {
			let Some(own) = press.key.modifier() else {
				return false;
			};
			let set = |flag: &mut bool, mine: bool| {
				if mine {
					*flag = down;
				}
			};
			set(&mut m.shift, own.shift);
			set(&mut m.secondary, own.secondary);
			set(&mut m.alt, own.alt);
			set(&mut m.primary, own.primary);
			// The right Option types characters.
			m.alt_right |= code == Code::AltRight;
			down && picks(m)
		},
		_ => held && picks(m) && (!down || digit(press)),
	}
}

/// Whether `press` is on a digit key: by what it types, or by its place
/// where the layout types something else there (AZERTY's `é` on `2`), as
/// the keymap's `alt+digit_N` picks tabs.
fn digit(press: &KeyPress) -> bool {
	matches!(press.key, Key::Char(c) if c.is_ascii_digit())
		|| press.physical.us().is_some_and(|c| c.is_ascii_digit())
}

/// Whether `node` is a text field (a terminal's or a screen's input is not
/// one here).
pub fn is_field(app: &Tern, node: NodeId) -> bool {
	is_field_in(&app.ui, node)
}

/// [`is_field`] in `doc`.
fn is_field_in(doc: &Document, node: NodeId) -> bool {
	doc.contains(node)
		&& matches!(doc.node(node).tag(), Some(Tag::Input | Tag::Textarea))
		&& !doc.has_class(node, "tv-input")
		&& !doc.has_class(node, super::screen::INPUT_CLASS)
}

/// Runs a named action through the same dispatch as a shortcut.
#[cfg(native)]
pub fn named(app: &mut Tern, name: &str) -> Result<(), String> {
	run(app, name.parse::<Action>().map_err(|error| error.to_string())?);
	Ok(())
}

/// Runs the action keys pressed (a chord, a sequence's last key, a modifier
/// tap). While the settings window shows, the Close block and Close tab
/// keys close it instead, wherever focus is: a close meant for it never
/// ends the block behind it.
fn pressed(app: &mut Tern, action: Action) {
	if matches!(action, Action::Run(Command::ClosePane | Command::CloseTab)) {
		if prefs::is_open(app) {
			prefs::close(app);
			return;
		}
		if super::draft::value_focused(app) {
			super::draft::close(app);
			return;
		}
	}
	run(app, action);
}

/// Runs a shortcut's action.
pub(super) fn run(app: &mut Tern, action: Action) {
	let _span = tracing::trace_span!("keymap_action").entered();
	match action {
		Action::Run(command) => command.run(app),
		Action::Palette => palette::toggle_scope(app, palette::Scope::All),
		Action::Tab(n) => {
			app.session.select_numbered_tab(n);
			app.render();
		},
		Action::LastTab => {
			app.session.select_last_numbered_tab();
			app.render();
		},
		Action::Focus(dir) => commands::focus_dir(app, dir),
		Action::Resize(dir) => commands::resize(app, dir),
		Action::FindStep(older) => find::step(app, older),
		Action::Edge(top) => {
			let command = if top {
				Command::ScrollTop
			} else {
				Command::ScrollBottom
			};
			command.run(app);
		},
		Action::Send(bytes) => {
			if let Some(id) = app.session.focus_id() {
				if let Some(handle) = app.stage.grid_handle(id) {
					app.stage.lend_terms(&mut app.session);
					stencil_termview::release_held(&mut app.ui, handle.root());
					app.stage.reclaim_terms(&mut app.session);
				}
				super::composer::send_kept(app, id);
				super::composer::sent(app, id, tern_surface::EditSent::Other);
				super::broadcast::type_bytes(app, id, &bytes);
				tabbar::typed(app);
				super::summon::typed(app);
				super::pip::typed(app, id);
				super::park::dodge(app);
			}
			app.render();
		},
		// The window reads the clipboard (`Doc::sync`).
		Action::Edit(EditCommand::Paste) => app.input.paste = Some(super::Paste::Text),
		Action::Edit(command) => {
			if !super::composer::run(app, command) {
				app.ui.handle_input(InputEvent::Command(command));
			}
		},
		Action::Code(chord) => {
			if super::draft::focused(app).is_some() {
				super::draft::run_code_chord(app, chord);
			} else if let Some(id) = super::file::focused(app) {
				super::file::run_code_chord(app, id, chord);
			}
		},
		Action::Markdown(chord) => {
			if let Some(id) = super::file::focused(app) {
				super::file::run_markdown_chord(app, id, chord);
			}
		},
		Action::Git(key) => git::run(app, key),
		Action::Browser(key) => super::browser::run(app, key),
		Action::Sqlite(chord) => super::sqlite::run_chord(app, chord),
		Action::Notebook(chord) => super::notebook::run_chord(app, chord),
		Action::Board(chord) => super::board::run_chord(app, chord),
		Action::Canvas(chord) => super::canvas::run_chord(app, chord),
		Action::Disasm(chord) => super::disasm::run_chord(app, chord),
		Action::Plugin(name) => {
			if !crate::plugins::run_action(app, &name) {
				stencil_kit::toast_level(
					&mut app.ui,
					stencil_kit::ToastLevel::Error,
					&stencil_i18n::tr!("core.keys.no_plugin_has_this_action"),
					&name,
				);
			}
		},
	}
}

/// Esc for git: cancels a ref drag, else closes the git transients
/// ([`git::escape`]).
fn git_escape(app: &mut Tern) -> bool {
	super::git::refdrag::cancel(app) || git::escape(app)
}

/// ↵ on a pane whose shell exited or failed to start: restarts it.
fn restart_ended(app: &mut Tern) -> bool {
	let Some(pane) = app.session.focused().filter(|p| !p.alive()) else {
		return false;
	};
	let id = pane.id;
	app.session.retry(id);
	app.render();
	true
}

/// Copies pane `id`'s selection; the grid flashes it and raises its
/// "Copied" chip. False when nothing is selected.
pub fn copy(app: &mut Tern, id: u64) -> bool {
	if super::procs::copy(app, id)
		|| super::screen::copy(app, id)
		|| super::board::copy(app, id)
		|| super::canvas::copy(app, id)
		|| super::profiler::copy(app, id)
		|| super::github::copy(app, id)
	{
		return true;
	}
	if super::sqlite::copy(app, id) {
		return true;
	}
	if super::notebook::copy(app, id) {
		return true;
	}
	let Tern { ui, session, stage, .. } = app;
	let term = session.pane(id).and_then(|p| p.term.as_ref());
	stage
		.grid_handle(id)
		.and_then(|handle| handle.with_grid(ui, |grid, doc| grid.copy(doc, term)))
		.unwrap_or(false)
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Held, Physical};

	use super::*;
	use crate::plugins::PluginKeys;

	/// Modifiers from flags: ⇧ ⌃ ⌥ ⌘.
	#[expect(clippy::fn_params_excessive_bools, reason = "one flag per modifier key")]
	const fn mods(shift: bool, ctrl: bool, alt: bool, meta: bool) -> Modifiers {
		Modifiers { shift, secondary: ctrl, alt, primary: meta, alt_right: false }
	}

	const NONE: Modifiers = mods(false, false, false, false);

	/// A press of `key`, with Ctrl as this host reports it when `ctrl`.
	fn press(key: Key, ctrl: bool) -> KeyPress {
		let held = Held { ctrl, ..Held::default() };
		KeyPress::new(key, held.modifiers(stencil_termview::Keyboard::HOST.keymap()))
	}

	/// tmux's table behind ⌃B.
	fn tmux() -> Keymap {
		let settings = crate::settings::Settings {
			keymap: crate::settings::KeymapPreset::Tmux,
			..Default::default()
		};
		Keymap::new(&settings, &PluginKeys::default()).0
	}

	#[test]
	fn scoped_digit_shortcuts_precede_physical_tab_keys_only_in_scope() {
		let name = "plugin.probe.next";
		let action = Action::Plugin(name.into());
		let mut plugin = PluginKeys::default();
		plugin.scopes.insert(name.into(), "probe.view".into());
		plugin.actions.insert(name.into());
		plugin.binds.push(("alt+1".into(), name.into()));
		let map = Keymap::defaults(&crate::settings::Settings::default(), &plugin);
		let digit = letter('1', mods(false, false, true, false));
		assert_eq!(first(&map, &digit, |_| true).0, Some(Resolved::Run(action.clone())));
		assert_eq!(first(&map, &digit, |a| *a != action).0, Some(Resolved::Run(Action::Tab(0))));
	}

	#[test]
	fn missing_plugin_shortcuts_do_not_take_terminal_input() {
		use crate::settings::{Binding, Settings};
		let mut settings = Settings::default();
		settings
			.keybinds
			.insert("j".into(), Binding::One("plugin.gone.next".into()));
		settings
			.keybinds
			.insert("k".into(), Binding::Many(vec!["plugin.gone.prev".into(), "new_tab".into()]));
		let app = Tern::new(crate::session::Session::new(settings, std::env::temp_dir(), true));
		let _ = keymap::apply(&app.session.settings, app.plugins.keys());
		assert_eq!(resolve(&app, &letter('j', NONE)), None);
		assert_eq!(
			resolve(&app, &letter('k', NONE)),
			Some(Resolved::Run(Action::Run(Command::NewTab)))
		);
		let _ = keymap::apply(&Settings::default(), &PluginKeys::default());
	}

	#[test]
	fn shortcut_hints_skip_keys_taken_by_an_earlier_action_in_this_view() {
		use crate::settings::{Binding, Settings};

		let dir = tempfile::tempdir().unwrap();
		let settings = Settings {
			keybinds: [
				("f6".into(), Binding::Many(vec!["palette".into(), "new_tab".into()])),
				("f7".into(), Binding::Many(vec!["editor.undo".into(), "new_tab".into()])),
			]
			.into(),
			..Settings::default()
		};
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		apply(&mut app);
		let new_tab = Action::Run(Command::NewTab);
		assert_eq!(available_caps(&app, &new_tab), ["F7"]);
		assert_eq!(resolve(&app, &press(Key::F(7), false)), Some(Resolved::Run(new_tab)));
	}

	#[test]
	fn an_editors_next_change_hint_follows_the_rebound_command() {
		use crate::settings::{Binding, Settings};

		let plugins = PluginKeys::default();
		let next = Action::Run(Command::NextChange);
		let mut settings = Settings::default();
		for (keys, actions) in Keymap::defaults(&settings, &plugins).binds() {
			if actions.contains(&next) {
				settings
					.keybinds
					.insert(keymap::spelled(keys), Binding::Many(Vec::new()));
			}
		}
		let hint = |settings: &Settings| {
			keymap::apply(settings, &plugins);
			code_keys(&Document::new(), CodeChord::StepChange(false))
		};
		let unbound = hint(&settings);
		settings
			.keybinds
			.insert("f9".into(), Binding::One(next.to_string()));
		let rebound = hint(&settings);
		keymap::apply(&Settings::default(), &plugins);
		assert_eq!([unbound.as_str(), rebound.as_str()], ["", "F9"]);
	}

	#[test]
	fn physical_shortcuts_and_prefixes_win_over_logical_hints() {
		use crate::settings::{Binding, Settings};

		let dir = tempfile::tempdir().unwrap();
		let settings = Settings {
			keybinds: [
				("ctrl+key_k".into(), Binding::One("palette".into())),
				("ctrl+key_j>f1".into(), Binding::One("palette".into())),
				("ctrl+k".into(), Binding::One("sqlite.execute.execute".into())),
				("ctrl+j".into(), Binding::One("sqlite.execute.execute".into())),
				("f8".into(), Binding::One("sqlite.execute.execute".into())),
			]
			.into(),
			..Settings::default()
		};
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		apply(&mut app);
		let ctrl = Held { ctrl: true, ..Held::default() }.modifiers(keymap::keyboard().keymap());
		assert_eq!(resolve(&app, &letter('k', ctrl)), Some(Resolved::Run(Action::Palette)));
		assert_eq!(resolve(&app, &letter('j', ctrl)), Some(Resolved::Sequence(None)));
		let run = Action::Sqlite(keymap::SqliteChord::Execute(keymap::sqlite::execute::Key::Execute));
		assert_eq!(available_caps(&app, &run), ["F8"]);
	}

	#[test]
	fn a_sequence_hint_uses_the_shift_that_types_its_symbol() {
		use crate::settings::{Binding, Settings};

		let settings = Settings {
			keybinds: [
				("f6>digit_5".into(), Binding::One("palette".into())),
				("f6>%".into(), Binding::One("new_tab".into())),
			]
			.into(),
			..Settings::default()
		};
		let (map, errors) = Keymap::new(&settings, &PluginKeys::default());
		assert!(errors.is_empty(), "{errors:?}");
		let (_, seq) = first(&map, &press(Key::F(6), false), |_| true);
		let percent = KeyPress {
			key:      Key::Char('%'),
			mods:     Modifiers { shift: true, ..NONE },
			physical: Physical { code: Code::Digit5, unshifted: Some('5') },
		};
		let tab = Action::Run(Command::NewTab);
		let (ran, _) = next(&map, &seq, 0.0, &percent, |_| true).unwrap();
		assert_eq!(ran, Resolved::Sequence(Some(tab.clone())));
		let keys = map.keys(&tab).find(|k| k.len() == 2).unwrap();
		assert!(wins(&map, keys, &tab, |_| true));
	}

	#[test]
	fn a_prefix_waits_for_its_next_key_and_an_unbound_one_ends_it() {
		let map = tmux();
		let all = |_: &Action| true;
		let (started, seq) = first(&map, &press(Key::Char('b'), true), all);
		assert_eq!(started, Some(Resolved::Sequence(None)));
		// ⇧5 types `%` on US keyboards.
		let percent = KeyPress::new(Key::Char('%'), mods(true, false, false, false));
		let (ran, after) = next(&map, &seq, 0.0, &percent, all).expect("under way");
		assert_eq!(ran, Resolved::Sequence(Some(Action::Run(Command::SplitRight))));
		assert_eq!(after, Sequence::default());
		let unbound = next(&map, &seq, 0.0, &press(Key::Char('y'), false), all);
		assert_eq!(unbound, Some((Resolved::Sequence(None), Sequence::default())));
		// Without a sequence the same key is the program's.
		assert!(next(&map, &Sequence::default(), 0.0, &percent, all).is_none());
		assert_eq!(first(&map, &percent, all).0, None);
		// Where its action does not apply, the sequence still swallows it.
		let nowhere = |_: &Action| false;
		let swallowed = next(&map, &seq, 0.0, &percent, nowhere);
		assert_eq!(swallowed, Some((Resolved::Sequence(None), Sequence::default())));
	}

	/// tmux's `send-prefix`: the prefix pressed again goes to the program as
	/// itself, for a prefix the user's own sequences start too.
	#[test]
	fn a_prefix_pressed_twice_sends_itself_to_the_program() {
		let tmux = crate::settings::Settings {
			keymap: crate::settings::KeymapPreset::Tmux,
			keymap_prefix: String::from("ctrl+a"),
			..Default::default()
		};
		let own = crate::settings::Settings {
			keybinds: [(String::from("ctrl+a>c"), crate::settings::Binding::One("new_tab".into()))]
				.into(),
			..Default::default()
		};
		for settings in [tmux, own] {
			let map = Keymap::new(&settings, &PluginKeys::default()).0;
			let all = |_: &Action| true;
			let ctrl_a = press(Key::Char('a'), true);
			let (started, seq) = first(&map, &ctrl_a, all);
			assert_eq!(started, Some(Resolved::Sequence(None)));
			let (ran, after) = next(&map, &seq, 0.0, &ctrl_a, all).expect("under way");
			assert_eq!(ran, Resolved::Sequence(Some(Action::Send(b"\x01".as_slice().into()))));
			assert_eq!(after, Sequence::default(), "the next ⌃A starts over");
		}
	}

	#[test]
	fn pane_keys_repeat_without_the_prefix_for_a_moment() {
		let map = tmux();
		let all = |_: &Action| true;
		let (_, seq) = first(&map, &press(Key::Char('b'), true), all);
		let (ran, after) = next(&map, &seq, 1000.0, &press(Key::Left, false), all).expect("bound");
		assert_eq!(ran, Resolved::Sequence(Some(Action::Focus(crate::layout::Dir::Left))));
		let right = press(Key::Right, false);
		let (ran, again) = next(&map, &after, 1000.0 + REPEAT_MS, &right, all).expect("repeats");
		assert_eq!(ran, Resolved::Sequence(Some(Action::Focus(crate::layout::Dir::Right))));
		// A key that does not repeat goes on as one of its own, as does any
		// key once the window has passed.
		assert!(next(&map, &again, 1100.0, &press(Key::Char('c'), false), all).is_none());
		assert!(next(&map, &again, 1000.0 + 3.0 * REPEAT_MS, &right, all).is_none());
	}

	/// The left ⌘ key (a PC's Ctrl, by role).
	const CMD: Key = Key::Other(Code::MetaLeft);
	const META: Modifiers = mods(false, false, false, true);

	/// ⌘ pressed at `at` with `down` held and released `held` ms later with
	/// `up` held, after `taps`.
	fn tap(
		map: &Keymap,
		taps: &Taps,
		at: f64,
		held: f64,
		(down, up): (Modifiers, Modifiers),
	) -> (Option<Action>, Taps) {
		let press = KeyPress::new(CMD, down);
		let mut taps = taps.clone();
		taps.interrupt(&press);
		taps.arm(&press, at);
		release(map, &taps, &KeyPress::new(CMD, up), at + held, |_| true)
	}

	#[test]
	fn cmd_tapped_twice_within_half_a_second_asks_carly() {
		let map = Keymap::new(&crate::settings::Settings::default(), &PluginKeys::default()).0;
		let carly = Some(Action::Run(Command::Carly));
		// macOS reports a modifier's own flag after its change, Wayland before.
		for flags in [(META, NONE), (NONE, META)] {
			let (ran, once) = tap(&map, &Taps::default(), 0.0, 80.0, flags);
			assert_eq!(ran, None);
			let (ran, after) = tap(&map, &once, 300.0, 80.0, flags);
			assert_eq!(ran, carly);
			assert_eq!(after, Taps::default());
		}
		let flags = (META, NONE);
		let (_, once) = tap(&map, &Taps::default(), 0.0, 80.0, flags);
		assert_eq!(tap(&map, &once, TAP_MS + 1.0, 80.0, flags).0, None, "too far apart");
		assert_eq!(tap(&map, &once, 300.0, TAP_MS + 1.0, flags).0, None, "held too long");
		let shift = mods(true, false, false, true);
		assert_eq!(tap(&map, &once, 300.0, 80.0, (shift, NONE)).0, None, "with ⇧ held");
		// Typing between the taps ends them.
		let mut typed = once.clone();
		typed.interrupt(&press(Key::Char('a'), false));
		assert_eq!(tap(&map, &typed, 300.0, 80.0, flags).0, None);
		// A held ⌘'s auto-repeat keeps its first press's time.
		let mut held = once;
		let press = KeyPress::new(CMD, META);
		for at in [300.0, 700.0, 800.0] {
			held.interrupt(&press);
			held.arm(&press, at);
		}
		assert_eq!(release(&map, &held, &KeyPress::new(CMD, NONE), 820.0, |_| true).0, None);
	}

	/// A US keyboard's press of letter `c` (lowercase) with `mods` as the host
	/// reports them, typing the capital with ⇧.
	fn letter(c: char, mods: Modifiers) -> KeyPress {
		let (code, unshifted) = Key::Char(c).us_physical();
		let key = Key::Char(if mods.shift {
			c.to_ascii_uppercase()
		} else {
			c
		});
		KeyPress { key, mods, physical: stencil_ui::Physical { code, unshifted } }
	}

	/// `press` as a host delivers it to `app`: the key down, the character
	/// it types when nothing took it and no ⌘ or ⌃ is held, the key up.
	fn type_key(app: &mut Tern, press: &KeyPress) {
		let KeyPress { key, mods, physical } = press.clone();
		let down = InputEvent::KeyDown { key, mods, repeat: false, physical };
		// As the window's turn does before every input.
		publish(app);
		app.stage.lend_terms(&mut app.session);
		let taken = app.ui.handle_input(down);
		app.stage.reclaim_terms(&mut app.session);
		app.drain_deferred();
		publish(app);
		if !taken
			&& !mods.primary
			&& !mods.secondary
			&& let Key::Char(c) = key
		{
			app.stage.lend_terms(&mut app.session);
			app.ui.handle_input(InputEvent::Text(c.to_string()));
			app.stage.reclaim_terms(&mut app.session);
			app.drain_deferred();
		}
		app.ui
			.handle_input(InputEvent::KeyUp { key, mods, physical });
		app.drain_deferred();
		app.render();
	}

	/// A window on a PC keyboard (a Mac with Ctrl and ⌘ swapped reads keys
	/// as one) with `path`, a Markdown file, open rendered and focused: the
	/// window, the block and the keyboard.
	fn pc_markdown(
		dir: &std::path::Path,
		path: &std::path::Path,
	) -> (Tern, u64, stencil_termview::Keyboard) {
		use crate::view::file::{self, FileRef, Open, Where};
		let mut settings = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			swap_ctrl_cmd: true,
			..Default::default()
		};
		settings.files.markdown_rendered = true;
		let keyboard = settings.keyboard();
		assert!(keyboard.is_pc());
		let session = crate::session::Session::new(settings, dir.to_path_buf(), true);
		let mut app = Tern::new(session);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		let file = FileRef::local(dunce::canonicalize(path).expect("the file"));
		let block = file::open(&mut app, Open::new(file, Where::Default)).expect("a file block");
		let start = std::time::Instant::now();
		while file::load(&app, block) != Some(stencil_editor::Load::Ready)
			|| app
				.stage
				.registered::<stencil_editor::FileHandle>(block)
				.is_none()
		{
			assert!(start.elapsed().as_secs() < 20, "the file never loaded");
			std::thread::sleep(std::time::Duration::from_millis(10));
			app.poll();
			app.render();
		}
		assert_eq!(
			(file::focused(&app), file_mode(&app, block)),
			(Some(block), Some(Mode::Rendered))
		);
		(app, block, keyboard)
	}

	/// Block `block`'s file view mode.
	fn file_mode(app: &Tern, block: u64) -> Option<Mode> {
		app.session
			.pane(block)
			.and_then(|p| p.file())
			.map(|b| b.mode)
	}

	/// On PC keyboards, and on a Mac with Ctrl and ⌘ swapped, kitty's paste
	/// key pastes in a rendered Markdown block instead of showing its
	/// source, Ctrl+E (⌘E as a view's chord) shows the source, and ⇧ with a
	/// letter types the capital.
	#[test]
	fn ctrl_shift_v_pastes_in_rendered_markdown_and_ctrl_e_shows_the_source() {
		use crate::view::file;
		let dir = tempfile::tempdir().expect("tmp");
		let path = dir.path().join("notes.md");
		std::fs::write(&path, "# Notes\n\nSome text.\n").expect("write");
		let (mut app, block, keyboard) = pc_markdown(dir.path(), &path);
		let mode = |app: &Tern| file_mode(app, block);
		// The host reports the PC's Ctrl key as `primary`.
		let ctrl =
			|shift: bool| Held { shift, ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
		let shift = mods(true, false, false, false);

		let capital = letter('v', shift);
		assert_eq!(resolve(&app, &capital), None);
		type_key(&mut app, &capital);
		assert_eq!(mode(&app), Some(Mode::Rendered));
		assert!(
			file::text(&app, block).is_some_and(|t| t.contains('V')),
			"{:?}",
			file::text(&app, block)
		);

		let paste = letter('v', ctrl(true));
		assert_eq!(resolve(&app, &paste), Some(Resolved::Run(Action::Edit(EditCommand::Paste))));
		type_key(&mut app, &paste);
		assert_eq!(mode(&app), Some(Mode::Rendered));
		assert_eq!(app.input.paste, Some(crate::view::Paste::Text));

		type_key(&mut app, &letter('e', ctrl(false)));
		assert_eq!(mode(&app), Some(Mode::Source));
	}

	/// On PC keyboards kitty's paste key over a terminal pastes into a
	/// focused text field (an omp popup's), not the pane's program.
	#[test]
	fn ctrl_shift_v_pastes_into_a_focused_field_over_a_terminal() {
		let settings = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			swap_ctrl_cmd: true,
			..Default::default()
		};
		let keyboard = settings.keyboard();
		assert!(keyboard.is_pc());
		let dir = tempfile::tempdir().expect("tmp");
		let session = crate::session::Session::new(settings, dir.path().to_path_buf(), true);
		let mut app = Tern::new(session);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();
		let field = app.ui.create(Tag::Input);
		let body = app.ui.body();
		app.ui.append(body, field);
		app.render();
		app.ui.focus(field);
		assert_eq!(app.ui.focused(), Some(field));
		let ctrl = Held { shift: true, ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
		let paste = letter('v', ctrl);
		assert_eq!(resolve(&app, &paste), Some(Resolved::Run(Action::Edit(EditCommand::Paste))));
		type_key(&mut app, &paste);
		assert_eq!(app.input.paste, Some(crate::view::Paste::Text));
	}

	/// A focused text field keeps its own editing chords (Ctrl+A selects
	/// all) even where a keybind took the chord for the window (#366).
	#[test]
	fn a_focused_field_keeps_its_editing_chords_over_keybinds() {
		let settings = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			swap_ctrl_cmd: true,
			keybinds: [(String::from("ctrl+a"), crate::settings::Binding::One("palette".into()))]
				.into(),
			..Default::default()
		};
		let keyboard = settings.keyboard();
		let keymap = Keymap::new(&settings, &PluginKeys::default()).0;
		let dir = tempfile::tempdir().expect("tmp");
		let session = crate::session::Session::new(settings, dir.path().to_path_buf(), true);
		let mut app = Tern::new(session);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();
		let ctrl = Held { ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
		let select_all = letter('a', ctrl);
		let resolve_with = |app: &Tern| {
			advance_in(&app.ui, &keymap, &select_all, |_| true, |_| false, keyboard, false).0
		};
		assert!(resolve_with(&app).is_some(), "the keybind runs outside fields");
		let field = app.ui.create(Tag::Input);
		let body = app.ui.body();
		app.ui.append(body, field);
		app.render();
		app.ui.focus(field);
		assert_eq!(resolve_with(&app), None, "the field selects all");
	}

	/// On PC keyboards Ctrl+S saves a Markdown block, as in every PC editor
	/// (Windows' and Linux's, and a Mac with Ctrl and ⌘ swapped), rendered
	/// or in source.
	#[test]
	fn ctrl_s_saves_a_markdown_file_on_pc_keyboards() {
		use crate::view::file;
		let dir = tempfile::tempdir().expect("tmp");
		let path = dir.path().join("notes.md");
		std::fs::write(&path, "# Notes\n\nSome text.\n").expect("write");
		let (mut app, block, keyboard) = pc_markdown(dir.path(), &path);
		let ctrl = Held { ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
		let ctrl_s = letter('s', ctrl);
		let on_disk = |want: char| std::fs::read_to_string(&path).expect("read").contains(want);
		let saved = |app: &mut Tern, want: char| {
			let start = std::time::Instant::now();
			while !on_disk(want) {
				assert!(start.elapsed().as_secs() < 20, "Ctrl+S never saved {want:?}");
				std::thread::sleep(std::time::Duration::from_millis(10));
				app.poll();
				app.render();
			}
		};
		for (letter_typed, toggle) in [('q', true), ('z', false)] {
			let capital = letter_typed.to_ascii_uppercase();
			type_key(&mut app, &letter(letter_typed, mods(true, false, false, false)));
			assert!(file::text(&app, block).is_some_and(|t| t.contains(capital)));
			assert!(!on_disk(capital), "nothing saves before Ctrl+S (auto-save is off)");
			assert_eq!(resolve(&app, &ctrl_s), Some(Resolved::Run(Action::Run(Command::Save))));
			type_key(&mut app, &ctrl_s);
			saved(&mut app, capital);
			if toggle {
				type_key(&mut app, &letter('e', ctrl));
				assert_eq!(file_mode(&app, block), Some(Mode::Source));
			}
		}
	}

	/// The first node at or under `node` whose class list holds `class`.
	fn find_class(ui: &Document, node: NodeId, class: &str) -> Option<NodeId> {
		if ui.has_class(node, class) {
			return Some(node);
		}
		ui.children(node)
			.iter()
			.find_map(|&child| find_class(ui, child, class))
	}

	/// The Markdown block's mode control segment tooltips on `settings`'
	/// keyboard, whose keymap the toggle key comes from: the PC keymap's
	/// Ctrl+E where ⌘ is Ctrl (Windows, Linux, a Mac with `swap_ctrl_cmd`,
	/// which draws that Ctrl key as ⌘E as macOS does), ⌘E on Apple keyboards.
	#[test]
	fn the_mode_control_tooltip_shows_the_keymap_key() {
		let titles = |settings: crate::settings::Settings| {
			let dir = tempfile::tempdir().expect("tmp");
			let mut app =
				Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
			app.session.set_wake(stencil_thread::Wake::Noop);
			app.ui.set_viewport(1280.0, 800.0, 1.0);
			apply(&mut app);
			let parent = app.ui.body();
			let policy = crate::view::file::editor_host::policy(&app, 0);
			app.ui.provide(parent, policy);
			let source: stencil_editor::EditorSource =
				std::rc::Rc::new(std::cell::RefCell::new(None::<stencil_code::Document>));
			let view = stencil_editor::FileView::mount(
				&mut app.ui,
				parent,
				stencil_code::Kind::Markdown,
				Mode::Rendered,
				true,
				source,
			);
			let seg = find_class(&app.ui, view.root(), "mode-seg").expect("the mode control");
			app.ui
				.children(seg)
				.iter()
				.filter(|&&button| app.ui.has_class(button, "ico-seg"))
				.map(|&button| {
					app.ui
						.attr(button, "title")
						.and_then(|v| v.text())
						.map(std::borrow::Cow::into_owned)
						.expect("a tooltip")
				})
				.collect::<Vec<_>>()
		};

		let pc = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			swap_ctrl_cmd: true,
			..crate::settings::Settings::default()
		};
		assert!(pc.keyboard().is_pc());
		let shown = if cfg!(target_os = "macos") {
			"⌘E"
		} else {
			"Ctrl+E"
		};
		assert_eq!(titles(pc), [format!("Rendered  {shown}"), format!("Source  {shown}")]);
		// A Mac's own keys.
		#[cfg(target_os = "macos")]
		{
			let apple = crate::settings::Settings {
				shell: String::from("/bin/sh"),
				..crate::settings::Settings::default()
			};
			assert!(!apple.keyboard().is_pc());
			assert_eq!(titles(apple), ["Rendered  ⌘E", "Source  ⌘E"]);
		}
	}

	/// With Settings open and focus outside it, Close block's key closes
	/// Settings and leaves the blocks alone; pressed again, it closes the
	/// focused block.
	#[test]
	fn close_block_key_closes_open_settings_before_any_block() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			confirm_close: crate::settings::ConfirmClose::Never,
			..Default::default()
		};
		let keyboard = settings.keyboard();
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.session.split(crate::layout::Axis::Row);
		app.render();
		let close = if keyboard.is_pc() {
			let ctrl_shift = Held { shift: true, ctrl: true, ..Held::default() };
			letter('w', ctrl_shift.modifiers(keyboard.keymap()))
		} else {
			letter('w', META)
		};
		assert_eq!(resolve(&app, &close), Some(Resolved::Run(Action::Run(Command::ClosePane))));

		prefs::open(&mut app, None);
		app.ui.blur();
		app.render();
		assert!(prefs::is_open(&app) && !prefs::has_focus(&app));
		type_key(&mut app, &close);
		assert!(!prefs::is_open(&app));
		assert_eq!(app.session.panes.len(), 2);

		type_key(&mut app, &close);
		assert_eq!(app.session.panes.len(), 1);
	}

	/// ⌘[ ⌘] ⌘R (PCs: Alt+← Alt+→ Ctrl+R) go back, forward and reload in a
	/// focused browser block's page, as in Safari, and focus stays there; in
	/// a terminal ⌘[ (PCs: Ctrl+Shift+[) still steps to the previous block
	/// and ⌘R (PCs: Ctrl+R, the shell's history search) reaches the program.
	#[test]
	fn browser_keys_drive_the_page_and_leave_terminals_alone() {
		use stencil_webview::{WebDocument as _, WebNav};

		use crate::view::keymap::BrowserKey;

		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let keyboard = settings.keyboard();
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		let shell = app.session.focus_id().expect("the shell block");
		let web = app
			.session
			.new_browser("https://example.com/", crate::session::file::Where::Beside);
		app.render();
		crate::view::browser::sync(&mut app);
		assert_eq!(app.session.focus_id(), Some(web));
		let (back, forward, reload, previous) = if keyboard.is_pc() {
			let alt = mods(false, false, true, false);
			let ctrl = Held { ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
			let ctrl_shift =
				Held { shift: true, ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
			(
				KeyPress::new(Key::Left, alt),
				KeyPress::new(Key::Right, alt),
				KeyPress::new(Key::Char('r'), ctrl),
				KeyPress::new(Key::Char('['), ctrl_shift),
			)
		} else {
			(
				KeyPress::new(Key::Char('['), META),
				KeyPress::new(Key::Char(']'), META),
				KeyPress::new(Key::Char('r'), META),
				KeyPress::new(Key::Char('['), META),
			)
		};

		let page = app
			.stage
			.registered::<stencil_kit::browser::Browser>(web)
			.and_then(|view| view.page(&app.ui))
			.expect("the block's view");
		app.ui.take_web_requests(page);
		for (press, key) in
			[(&back, BrowserKey::Back), (&forward, BrowserKey::Forward), (&reload, BrowserKey::Reload)]
		{
			let action = Action::Browser(key);
			assert_eq!(resolve(&app, press), Some(Resolved::Run(action.clone())), "{key:?}");
			run(&mut app, action);
		}
		assert_eq!(app.ui.take_web_requests(page).navs, [
			WebNav::Back,
			WebNav::Forward,
			WebNav::Reload
		]);
		assert_eq!(app.session.focus_id(), Some(web), "focus stays on the browser block");

		app.session.focus(shell);
		app.render();
		assert_eq!(app.session.focus_id(), Some(shell));
		assert_eq!(resolve(&app, &previous), Some(Resolved::Run(Action::Run(Command::PrevPane))));
		assert_eq!(resolve(&app, &reload), None, "⌘R / Ctrl+R is the program's in a terminal");
		if keyboard.is_pc() {
			assert_eq!(resolve(&app, &back), None, "Alt+← is the program's in a terminal");
		}
	}

	/// A browser block takes Chrome's tab keys once it has tabs; before,
	/// ⌘T / ⌘W (PCs Ctrl+T / Ctrl+Shift+W) stay a new Tern tab and closing
	/// the block, and ⌃⇧Tab the previous Tern tab.
	#[test]
	fn browser_tab_keys_take_over_only_in_a_block_with_tabs() {
		use stencil_kit::browser::TabEdit;

		use crate::view::keymap::BrowserKey;

		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let keyboard = settings.keyboard();
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		let web = app
			.session
			.new_browser("https://a.example/", crate::session::file::Where::Beside);
		app.render();
		let held = |shift: bool, ctrl: bool, meta: bool| {
			Held { shift, ctrl, meta, ..Held::default() }.modifiers(keyboard.keymap())
		};
		// ⌘ on Apple keyboards, Ctrl on PCs.
		let shortcut = held(false, keyboard.is_pc(), !keyboard.is_pc());
		let new_tab = KeyPress::new(Key::Char('t'), shortcut);
		let close = KeyPress::new(Key::Char('w'), shortcut);
		let previous = KeyPress::new(Key::Tab, held(true, true, false));
		let next = KeyPress::new(Key::Tab, held(false, true, false));
		assert_eq!(
			resolve(&app, &previous),
			Some(Resolved::Run(Action::Run(Command::ShowPreviousTab)))
		);
		if !keyboard.is_pc() {
			assert_eq!(resolve(&app, &new_tab), Some(Resolved::Run(Action::Run(Command::NewTab))));
			assert_eq!(resolve(&app, &close), Some(Resolved::Run(Action::Run(Command::ClosePane))));
		}

		crate::view::browser::edit_tabs(&mut app, web, TabEdit::New);
		let tabs = |app: &Tern| {
			app.session
				.pane(web)
				.and_then(crate::session::Pane::tabs)
				.cloned()
				.expect("tabs")
		};
		for (press, key) in [
			(&new_tab, BrowserKey::NewTab),
			(&close, BrowserKey::CloseTab),
			(&next, BrowserKey::NextTab),
			(&previous, BrowserKey::PrevTab),
		] {
			assert_eq!(resolve(&app, press), Some(Resolved::Run(Action::Browser(key))), "{key:?}");
		}
		run(&mut app, Action::Browser(BrowserKey::NewTab));
		assert_eq!(tabs(&app).len(), 3);
		run(&mut app, Action::Browser(BrowserKey::NextTab));
		assert_eq!(tabs(&app).shown_index(), 0, "the next after the last is the first");
		run(&mut app, Action::Browser(BrowserKey::PrevTab));
		run(&mut app, Action::Browser(BrowserKey::CloseTab));
		assert_eq!(tabs(&app).len(), 2);
		assert_eq!(app.session.focus_id(), Some(web), "the block stays");
	}

	/// ⌃Tab and ⌃⇧Tab recorded for Next tab and Previous tab (Settings ›
	/// Keyboard) step through the current session's tabs, wrapping and never
	/// into another session; a browser block with tabs still takes them for
	/// its own, and resetting the commands gives the keys their defaults back.
	#[test]
	fn recorded_ctrl_tab_cycles_the_sessions_tabs_but_a_browsers_own_first() {
		use stencil_kit::browser::TabEdit;

		use crate::view::keymap::BrowserKey;

		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let keyboard = settings.keyboard();
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		let held =
			|shift: bool| Held { shift, ctrl: true, ..Held::default() }.modifiers(keyboard.keymap());
		let next = KeyPress::new(Key::Tab, held(false));
		let previous = KeyPress::new(Key::Tab, held(true));
		let (next_tab, prev_tab) = (Action::Run(Command::NextTab), Action::Run(Command::PrevTab));
		let show_previous = Action::Run(Command::ShowPreviousTab);
		// Out of the box ⌃Tab is the terminal program's and ⌃⇧Tab shows the
		// tab shown last.
		assert_eq!(resolve(&app, &next), None);
		assert_eq!(resolve(&app, &previous), Some(Resolved::Run(show_previous.clone())));

		let session = app.session.new_space(None);
		app.session.new_tab();
		app.session.new_tab();
		let tabs = app.session.space_tabs(session);
		let ids: Vec<u64> = tabs.iter().map(|&i| app.session.tabs[i].id).collect();
		assert_eq!(ids.len(), 3);
		app.session.select_tab(tabs[2]);
		app.render();

		let chord = |spelled: &str| keymap::extra_key(&app.session.settings, spelled).expect(spelled);
		let (ctrl_tab, ctrl_shift_tab) = (chord("ctrl+tab"), chord("ctrl+shift+tab"));
		let settings = &mut app.session.settings;
		assert!(keymap::bind(settings, &ctrl_tab, &next_tab).is_empty());
		assert_eq!(keymap::bind(settings, &ctrl_shift_tab, &prev_tab), [show_previous.clone()]);
		apply(&mut app);

		let shown = |app: &Tern| app.session.tab().map(|t| t.id);
		for (press, to) in [(&next, 0), (&next, 1), (&previous, 0), (&previous, 2)] {
			type_key(&mut app, press);
			assert_eq!(shown(&app), Some(ids[to]), "{press:?}");
			assert_eq!(app.session.space, session, "never into another session");
		}

		let web = app
			.session
			.new_browser("https://a.example/", crate::session::file::Where::Beside);
		app.render();
		assert_eq!(resolve(&app, &next), Some(Resolved::Run(next_tab.clone())), "no tabs yet");
		crate::view::browser::edit_tabs(&mut app, web, TabEdit::New);
		assert_eq!(resolve(&app, &next), Some(Resolved::Run(Action::Browser(BrowserKey::NextTab))));
		assert_eq!(
			resolve(&app, &previous),
			Some(Resolved::Run(Action::Browser(BrowserKey::PrevTab)))
		);

		let settings = &mut app.session.settings;
		keymap::reset(settings, &next_tab);
		keymap::reset(settings, &prev_tab);
		keymap::reset(settings, &show_previous);
		assert!(settings.keybinds.is_empty(), "{:?}", settings.keybinds);
	}

	/// The focused editor must actually receive the recorded chord, not
	/// just return the right action from `resolve`.
	#[cfg(native)]
	#[test]
	fn recorded_ctrl_tab_cycles_sql_tabs_before_the_outer_tab() {
		use crate::{
			session::{
				Session,
				file::Where,
				sqlite::{Start, Target},
			},
			settings::Settings,
			view::sqlite::{SqliteView, execute},
		};

		let dir = tempfile::tempdir().unwrap();
		let mut settings = Settings { shell: "/bin/sh".into(), ..Settings::default() };
		let keys = keymap::extra_key(&settings, "ctrl+tab").unwrap();
		keymap::bind(&mut settings, &keys, &Action::Run(Command::NextTab));
		let next = KeyPress::new(
			Key::Tab,
			Held { ctrl: true, ..Held::default() }.modifiers(settings.keyboard().keymap()),
		);
		let mut app = Tern::new(Session::new(settings, dir.path().to_owned(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		let shell = app.session.tab().unwrap().id;
		let id = app
			.session
			.new_sqlite(Target::Memory, Start::Open, Where::Tab);
		let outer = app.session.tab().unwrap().id;
		assert_ne!(outer, shell);
		app.render();
		let start = std::time::Instant::now();
		while !app
			.stage
			.registered::<SqliteView>(id)
			.is_some_and(SqliteView::is_open)
		{
			assert!(start.elapsed().as_secs() < 10, "in-memory database did not open");
			app.poll();
			app.render();
			std::thread::sleep(std::time::Duration::from_millis(5));
		}
		execute::open_sql(&mut app, id, "Second query", "SELECT 2".into(), false);
		let queries =
			|app: &Tern| execute::state(app.stage.registered::<SqliteView>(id).unwrap(), &app.ui);
		assert_eq!(queries(&app)["tabs"].as_array().unwrap().len(), 2);
		assert_eq!(queries(&app)["current"], 1);
		assert!(execute::any_editor_focused(&app));
		type_key(&mut app, &next);
		assert_eq!(app.session.tab().unwrap().id, outer);
		assert_eq!(queries(&app)["current"], 0);

		execute::chord(&mut app, id, keymap::sqlite::execute::Key::CloseTab);
		app.render();
		assert_eq!(queries(&app)["tabs"].as_array().unwrap().len(), 1);
		execute::focus_editor(&mut app, id);
		assert!(execute::any_editor_focused(&app));
		type_key(&mut app, &next);
		assert_eq!(app.session.tab().unwrap().id, shell);
	}

	/// New session's ⇧⌘N (PCs: Ctrl+Shift+F9) starts a session.
	#[test]
	fn the_new_session_key_starts_one() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let keyboard = settings.keyboard();
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		let press = if keyboard.is_pc() {
			let held = Held { shift: true, ctrl: true, ..Held::default() };
			KeyPress::new(Key::F(9), held.modifiers(keyboard.keymap()))
		} else {
			letter('n', mods(true, false, false, true))
		};
		let before = app.session.spaces.len();
		assert_eq!(resolve(&app, &press), Some(Resolved::Run(Action::Run(Command::NewSession))));
		type_key(&mut app, &press);
		assert_eq!(app.session.spaces.len(), before + 1);
	}

	/// Settings' and the palette's shortcuts toggle: open and focused they
	/// close; Settings open without focus takes focus first; another
	/// palette scope's shortcut switches scope instead of closing.
	#[test]
	fn settings_and_palette_shortcuts_toggle() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();

		let settings = Action::Run(Command::Preferences);
		run(&mut app, settings.clone());
		app.render();
		assert!(prefs::is_open(&app) && prefs::has_focus(&app));
		run(&mut app, settings.clone());
		assert!(!prefs::is_open(&app), "second press closes");

		run(&mut app, settings.clone());
		app.ui.blur();
		app.render();
		assert!(prefs::is_open(&app) && !prefs::has_focus(&app));
		run(&mut app, settings.clone());
		app.render();
		assert!(prefs::is_open(&app) && prefs::has_focus(&app), "unfocused: focuses");
		run(&mut app, settings);
		assert!(!prefs::is_open(&app));

		run(&mut app, Action::Palette);
		app.render();
		assert!(palette::is_open(&app));
		run(&mut app, Action::Run(Command::SwitchSession));
		app.render();
		assert!(palette::is_open(&app), "another scope's key switches scope");
		assert_eq!(palette::scope(&app), palette::Scope::Sessions);
		run(&mut app, Action::Run(Command::SwitchSession));
		assert!(!palette::is_open(&app), "same scope's key closes");
	}

	#[test]
	fn numbers_show_while_left_option_alone_is_held() {
		let alt = mods(false, false, true, false);
		let chord = KeyPress::new;
		let option = OPTION;
		let numbers =
			|held, press: &KeyPress, down| numbers(held, press, down, true, Keyboard::Apple);
		// macOS and the web report ⌥'s own flag after the change, Wayland
		// before it.
		assert!(numbers(false, &chord(option, alt), true));
		assert!(numbers(false, &chord(option, NONE), true));
		assert!(!numbers(true, &chord(option, NONE), false));
		assert!(!numbers(true, &chord(option, alt), false));
		// Picking a tab keeps them; typing without ⌥ hides them.
		assert!(numbers(true, &chord(Key::Char('2'), alt), true));
		assert!(numbers(true, &chord(Key::Char('2'), alt), false));
		assert!(!numbers(true, &chord(Key::Char('a'), NONE), true));
		assert!(
			!numbers(false, &chord(Key::Char('2'), alt), true),
			"only ⌥ pressed alone shows them"
		);
		// An ⌥ chord picking no tab hides them; AZERTY's digit keys type
		// letters but pick tabs by their place.
		assert!(!numbers(true, &chord(Key::Backspace, alt), true), "⌥⌫");
		assert!(!numbers(true, &chord(Key::Char('b'), alt), true), "⌥B");
		let azerty_2 = KeyPress {
			physical: Physical { code: Code::Digit2, unshifted: Some('é') },
			..chord(Key::Char('é'), alt)
		};
		assert!(numbers(true, &azerty_2, true));
		// Another modifier joining, before or after ⌥, hides them.
		assert!(!numbers(true, &chord(Key::Other(Code::ShiftLeft), alt), true), "⇧ down");
		assert!(!numbers(true, &chord(Key::Char('2'), mods(false, false, true, true)), true));
		assert!(!numbers(false, &chord(option, mods(true, false, true, false)), true));
		// The right Option types characters: no numbers.
		assert!(!numbers(false, &chord(Key::Other(Code::AltRight), alt), true));
	}

	#[test]
	fn numbers_show_while_the_tab_chords_modifier_alone_is_held() {
		let chord = KeyPress::new;
		let cmd = mods(false, false, false, true);
		let cmd_key = Key::Other(Code::MetaLeft);
		let apple = |held, press: &KeyPress, down| numbers(held, press, down, true, Keyboard::Apple);
		// ⌘ alone, as hosts report its flag after or before the change.
		assert!(apple(false, &chord(cmd_key, cmd), true));
		assert!(apple(false, &chord(cmd_key, NONE), true));
		assert!(!apple(true, &chord(cmd_key, NONE), false), "⌘ up");
		assert!(apple(true, &chord(Key::Char('3'), cmd), true), "⌘3 keeps them");
		assert!(!apple(true, &chord(Key::Char('t'), cmd), true), "⌘T hides them");
		assert!(!apple(true, &chord(Key::Other(Code::ShiftLeft), cmd), true), "⇧⌘ hides them");
		// On a PC ⌘ chords are Ctrl+Shift: Ctrl alone is the program's.
		let ctrl_shift = mods(true, false, false, true);
		let pc = |held, press: &KeyPress, down| numbers(held, press, down, true, Keyboard::Linux);
		assert!(!pc(false, &chord(cmd_key, cmd), true), "Ctrl alone");
		assert!(pc(false, &chord(Key::Other(Code::ShiftLeft), cmd), true), "then Shift");
		assert!(
			pc(false, &chord(cmd_key, mods(true, false, false, false)), true),
			"Shift, then Ctrl"
		);
		assert!(pc(true, &chord(Key::Char('2'), ctrl_shift), true));
		assert!(!pc(true, &chord(Key::Other(Code::ShiftLeft), ctrl_shift), false), "Shift up");
		// ⌥ that types characters shows none; ⌘ still does.
		let typing =
			|held, press: &KeyPress, down| numbers(held, press, down, false, Keyboard::Apple);
		assert!(!typing(false, &chord(OPTION, NONE), true));
		assert!(typing(false, &chord(cmd_key, NONE), true));
	}

	#[test]
	fn option_types_by_layout_unless_set() {
		const GERMAN: Option<&str> = Some("com.apple.keylayout.German");
		const US: Option<&str> = Some("com.apple.keylayout.US");
		let left = mods(false, false, true, false);
		let right = Modifiers { alt_right: true, ..left };
		let apple = Keyboard::Apple;
		assert!(option_types_by(None, GERMAN, apple, left), "German ⌥7 types |");
		assert!(!option_types_by(None, US, apple, left), "U.S. ⌥7 picks tab 7");
		let set = Some(OptionAsAlt::Left);
		assert!(!option_types_by(set, GERMAN, apple, left), "left ⌥7 picks tab 7");
		assert!(option_types_by(set, GERMAN, apple, right), "right ⌥7 types |");
		assert!(!option_types_by(None, GERMAN, apple, NONE), "no ⌥ held");
		assert!(!option_types_by(None, GERMAN, Keyboard::Linux, left), "Alt is Alt off Apple");
		assert!(!option_types_by(None, None, apple, left), "no layout: left ⌥ is Alt");
		assert!(option_types_by(None, None, apple, right), "no layout: right ⌥ types");
	}

	#[test]
	fn top_layer_gates_and_dismisses_open_layers() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();

		assert!(!local_keys(&app));
		assert!(!blocks_back(&app));

		palette::toggle_scope(&mut app, palette::Scope::All);
		app.render();
		assert_eq!(app.ui.top_layer(), app.palette.handle.map(|h| h.root));
		assert!(local_keys(&app));
		assert!(blocks_back(&app));
		assert!(dismiss_chrome(&mut app));
		assert!(!local_keys(&app));

		crate::view::hud::open(&mut app, crate::view::hud::Knob::Opacity);
		app.render();
		assert_eq!(app.ui.top_layer(), app.ui.get_element_by_id("hud"));
		assert!(blocks_back(&app));
		type_key(&mut app, &KeyPress::new(Key::Escape, NONE));
		assert!(!crate::view::hud::is_open(&app));
		assert!(app.ui.top_layer().is_none());

		prefs::open(&mut app, None);
		find::open(&mut app);
		app.render();
		assert!(prefs::is_open(&app) && find::is_open(&app));
		// Each Esc is its own turn: what a dismissal deferred runs, and the
		// layers present again, before the next key.
		assert!(dismiss_chrome(&mut app), "first Esc dismisses prefs ahead of find");
		app.drain_deferred();
		app.render();
		assert!(!prefs::is_open(&app) && find::is_open(&app));
		assert!(dismiss_chrome(&mut app), "second Esc dismisses find");
		app.drain_deferred();
		app.render();
		assert!(!find::is_open(&app));
	}

	#[test]
	fn ctrl_c_copies_a_grid_selection_once_then_returns_to_the_shell() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			swap_ctrl_cmd: true,
			..Default::default()
		};
		let mut session = crate::session::Session::new(settings, dir.path().to_path_buf(), true);
		let id = session.focus_id().unwrap();
		// An ephemeral session starts no shell: play the pane's output.
		session.pane_mut(id).unwrap().term = Some(stencil_term::Terminal::remote(
			stencil_term::Screen::new(80, 24),
			crate::session::tests::Played,
			&stencil_term::Inbox::new(),
		));
		let mut app = Tern::new(session);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();
		let input = app.stage.grid(&app.ui, id).unwrap().input();
		app.ui.focus(input);
		let screen = app
			.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut();
		screen.feed(b"\x1b[2J\x1b[H$ ls\r\nfile");
		screen.select((0, 2), (1, 3));
		let copy = KeyPress::new(Key::Char('c'), Modifiers { primary: true, ..NONE });
		type_key(&mut app, &copy);
		let mut requests = Vec::new();
		app.ui.drain_host_requests(&mut requests);
		assert!(requests.iter().any(
			|r| matches!(r, stencil_ui::HostRequest::Clipboard { text, .. } if text == "ls\nfile")
		));
		assert!(!super::super::transcript::takes(&app, &copy));
	}

	/// Regression: a focused terminal encoded ⌃⇧Tab itself (`9;6u` in the
	/// shell) because the keymap ran only after dispatch. The grid leaves
	/// the keymap's chords to it and the window's listener claims them while
	/// the key is dispatched; a key nothing binds stays the program's, and
	/// an Escape that reaches the window is claimed so its default never
	/// runs beside Tern's own.
	#[test]
	fn a_focused_terminal_leaves_tab_chords_to_the_keymap() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();
		let first = app.session.tab().map(|t| t.id);
		app.session.new_tab();
		app.render();
		assert_ne!(app.session.tab().map(|t| t.id), first);
		let id = app.session.focus_id().expect("a pane");
		let root = app.stage.grid_handle(id).expect("its grid").root();
		let input = app.stage.grid(&app.ui, id).expect("its grid").input();
		app.ui.focus(input);
		publish(&mut app);

		let mut back = press(Key::Tab, true);
		back.mods.shift = true;
		assert!(grid_keeps(&app.ui, root, &back), "the grid leaves ⌃⇧Tab to the keymap");
		assert!(claims(&app.ui, &back), "the window claims ⌃⇧Tab during dispatch");
		let typed = KeyPress::new(Key::Char('a'), NONE);
		assert!(!grid_keeps(&app.ui, root, &typed), "an unbound key is the program's");
		assert!(!claims(&app.ui, &typed));

		type_key(&mut app, &back);
		assert_eq!(app.session.tab().map(|t| t.id), first, "⌃⇧Tab showed the previous tab");

		app.ui.blur();
		publish(&mut app);
		assert!(claims(&app.ui, &KeyPress::new(Key::Escape, NONE)));
	}

	/// Regression: tab and pane keys switched tabs and moved focus behind a
	/// glimpse (a review over the stage); they stand down until it closes,
	/// while the window's own keys still run.
	#[test]
	fn a_glimpse_holds_the_stage_keys_until_it_closes() {
		use crate::{
			layout::{Axis, Dir},
			session::{
				file::{FileRef, Open, Where},
				hosts,
			},
		};

		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.session.split(Axis::Row);
		let stage = [
			Action::Run(Command::NextTab),
			Action::Tab(0),
			Action::Focus(Dir::Left),
			Action::Resize(Dir::Left),
			Action::Run(Command::SplitRight),
			Action::Run(Command::CloseTab),
		];
		assert!(stage.iter().all(|a| applies(&app, a)));

		let file = FileRef { host: hosts::LOCAL, path: dir.path().join("one.rs") };
		app.session
			.open_file(&Open::new(file, Where::Glimpse))
			.expect("opens");
		// The glimpse holds the stage once it is presented (its card's
		// top-layer trap), as it is before the next key reaches the window.
		app.render();
		assert!(over_stage(&app));
		for action in &stage {
			assert!(!applies(&app, action), "{action:?} reached the stage behind the glimpse");
		}
		assert!(applies(&app, &Action::Run(Command::NewTab)));
		assert!(applies(&app, &Action::Palette));

		assert!(dismiss_chrome(&mut app), "Esc closes the glimpse");
		app.drain_deferred();
		app.render();
		assert!(!over_stage(&app));
		assert!(stage.iter().all(|a| applies(&app, a)));
	}

	#[test]
	fn publish_skips_hidden_tab_panes_and_updates_on_tab_switch() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut app =
			Tern::new(crate::session::Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		apply(&mut app);
		app.render();
		let first = app.session.focus_id().expect("first pane");
		app.session.new_tab();
		app.render();
		let second = app.session.focus_id().expect("second pane");
		assert_ne!(first, second);

		publish(&mut app);
		let ctx = KeyContext::current(&app.ui).expect("published context");
		assert!(ctx.panes.contains_key(&second), "visible pane is published");
		assert!(!ctx.panes.contains_key(&first), "hidden tab pane is skipped");

		app.session.select_tab(0);
		app.render();
		publish(&mut app);
		let ctx = KeyContext::current(&app.ui).expect("republished context");
		assert!(ctx.panes.contains_key(&first), "newly visible pane is published");
		assert!(!ctx.panes.contains_key(&second), "previously visible pane is now skipped");
	}
}
