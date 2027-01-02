//! The screen: an xterm-256color grid driven by escape sequences, with
//! scrollback, an alternate screen, a scrolled-back viewport and a selection.
//!
//! Rows scrolled off the top of the main screen (full-width region starting at
//! the first row) enter the scrollback; the alternate screen keeps none. Lines
//! are addressed internally by an absolute number — lines ever pushed to the
//! scrollback plus the grid row — so a selection stays on its text while
//! output scrolls it into history.

mod ahead;
mod bar;
mod colors;
mod commands;
mod csi;
mod dcs;
mod dispatch;
mod edit;
mod elide;
mod embedder;
mod export;
mod graphics;
mod history;
mod lens;
mod links;
mod marks;
mod modes;
mod osc;
mod pack;
mod packer;
mod print;
mod reports;
mod resize;
mod scrollback;
mod selection;
mod sgr;
mod snapshot;
mod snapshot_legacy;
mod surface;
mod sync;
mod url;

use std::{
	collections::VecDeque,
	num::NonZeroU64,
	path::PathBuf,
	sync::atomic::{AtomicU16, AtomicU64, Ordering},
};

use stencil_color::Rgb8;

#[cfg(native)]
use self::surface::DeferredSurface;
#[cfg(native)]
pub(crate) use self::surface::PreparedSurface;
#[cfg(test)]
pub(crate) use self::surface::PreparedSurfaceFrame;
pub use self::{
	commands::CommandBlock,
	dcs::TmuxControl,
	elide::{MarkerClick, OutputFold},
	export::{Capture, CaptureFormat},
	history::CommandOutput,
	marks::{MAX_MARK_GROUP, Marker, SearchSnapshot},
	pack::Corrupt,
	reports::ExtraCursor,
	selection::SelectionMode,
	snapshot::{HistoryParts, join_history, split_history},
	sync::Shown,
	url::{CellUrl, web_url},
};
use self::{
	history::LastVisitedPrompt,
	links::HyperlinkPool,
	osc::PromptSettings,
	selection::{Selection, SelectionState},
};
use crate::{
	cell::{Cell, Color, Line, Multicell, Pen, Prompt, Style, Width},
	clipboard::Clipboard,
	colors::Palette,
	config::Config,
	dnd::Dnd,
	events::Event,
	graphics::{CellSize, Graphics},
	keys::KeyFlagStack,
	mouse::{MouseEncoding, MouseTracking},
	notify::{Notifications, NotifySupport},
	parser::{Feed, Parser},
	pointer::PointerStack,
	prompt_bar::RowBar,
	reflow::{self, Output as _},
	status::Records,
	surface::{SurfaceId, Surfaces},
	transfer::Transfers,
};

/// The next [`Screen::version`], shared by every screen so that no two
/// states of any screens get the same one.
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

/// A run of cells in one row sharing colors, attributes and selection state.
///
/// Screen runs never mix widths: every character cell is one column, or every
/// one is a wide character's two, so a painter can pin each cell's text to
/// its columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
	/// The run's text (wide characters once, no text for their second cell).
	pub text:      String,
	/// Where each character cell's text starts in `text` (byte offsets, one
	/// per cell) when some cell holds a cluster of several characters
	/// (combining marks, decomposed Hangul, an emoji ZWJ sequence); empty
	/// when every cell holds exactly one character.
	pub clusters:  Vec<u32>,
	/// Colors, attributes and underline; `INVERSE` is not applied to the
	/// colors.
	pub pen:       Pen,
	/// OSC 8 hyperlink id (0 when none).
	pub link:      u32,
	/// User mark group (`Screen::set_marker`), 0 when the run is unmarked.
	pub mark:      u8,
	/// Whether the run is inside the selection.
	pub selected:  bool,
	/// First grid column the run covers.
	pub col:       u16,
	/// Grid columns the run covers (wide characters count two).
	pub cols:      u16,
	/// An OSC 66 text sizing block: `Some` on the run of the block's
	/// top-left cell, whose `text` is the block's whole text, `cols` its width
	/// in cells and this its scale and alignment. The other cells of the block
	/// are not reported again, and runs never merge across a block's edge.
	pub multicell: Option<Multicell>,
}

/// The text cursor's shape (DECSCUSR).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CursorShape {
	/// A filled cell.
	#[default]
	Block,
	/// A line under the cell.
	Underline,
	/// A vertical bar before the cell.
	Beam,
}

/// Independent DEC/ANSI modes.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "each flag is an independent terminal mode")]
struct Modes {
	/// DECCKM: cursor keys send SS3 sequences.
	app_cursor:        bool,
	/// DECTCEM: the cursor is shown.
	show_cursor:       bool,
	/// Mode 2004: pastes are wrapped in `ESC [200~` … `ESC [201~`.
	bracketed_paste:   bool,
	/// DECAWM: printing past the last column wraps.
	autowrap:          bool,
	/// DECOM: cursor addressing is relative to the scroll region.
	origin:            bool,
	/// IRM: printing shifts the rest of the row right.
	insert:            bool,
	/// LNM (20): LF/VT/FF also return the carriage.
	newline:           bool,
	/// DECSCNM (?5): the whole screen is drawn in reverse video.
	reverse_video:     bool,
	/// DECARM (?8): keys auto-repeat.
	auto_repeat:       bool,
	/// DECCOLM (?3): 132-column mode was requested (kitty only clears).
	columns_132:       bool,
	/// ?12: the cursor blinks (cleared by DECSCUSR steady shapes).
	cursor_blink:      bool,
	/// ?1000/?1002/?1003: which mouse events are reported.
	mouse_tracking:    MouseTracking,
	/// ?1005/?1006/?1015/?1016: how mouse events are encoded.
	mouse_encoding:    MouseEncoding,
	/// ?1004: focus in/out is reported.
	focus_events:      bool,
	/// ?2026: synchronized update in progress (renderers draw the screen as
	/// it began, [`Screen::shown`]).
	synchronized:      bool,
	/// ?2031: color scheme (dark/light) changes are reported.
	color_scheme:      bool,
	/// ?2033: window visibility changes are reported.
	visibility:        bool,
	/// ?2048: size changes are reported in band.
	inband_resize:     bool,
	/// ?5522: pastes are announced as MIME lists instead of sent.
	paste_events:      bool,
	/// ?19997: ctrl+c/ctrl+z are sent as keys, not turned into signals.
	termios_signals:   bool,
	/// DECSACE (`CSI Ps * x`): DECCARA (`CSI … $ r`) changes a rectangle
	/// instead of the stream of cells between its corners.
	decsace:           bool,
	/// xterm modifyOtherKeys (`CSI > 4 ; Pv m`): 0 off, 1 only ambiguous
	/// keys, 2 every modified key; one level for both screens, as in xterm.
	modify_other_keys: u8,
	/// ?9001: win32-input-mode was asked for, which Windows' `ConPTY` does
	/// as it starts. Keys are still sent as VT; it says a `ConPTY` keeps a
	/// screen of its own between the program and this one
	/// ([`Screen::behind_conpty`]). A reset keeps it: the `ConPTY` stays.
	win32_input:       bool,
	/// Local-navigation mode for frozen/hibernated mirrors: suppresses host
	/// reports and mouse reporting so the view scrolls locally.
	local_navigation:  bool,
}

impl Default for Modes {
	fn default() -> Self {
		Self {
			app_cursor:        false,
			show_cursor:       true,
			bracketed_paste:   false,
			autowrap:          true,
			origin:            false,
			insert:            false,
			newline:           false,
			reverse_video:     false,
			auto_repeat:       true,
			columns_132:       false,
			cursor_blink:      true,
			mouse_tracking:    MouseTracking::Off,
			mouse_encoding:    MouseEncoding::Legacy,
			focus_events:      false,
			synchronized:      false,
			color_scheme:      false,
			visibility:        false,
			inband_resize:     false,
			paste_events:      false,
			termios_signals:   false,
			decsace:           false,
			modify_other_keys: 0,
			win32_input:       false,
			local_navigation:  false,
		}
	}
}

impl Modes {
	/// The side-effect-free modes.
	const fn saved(&self) -> SavedModes {
		SavedModes {
			newline:         self.newline,
			insert:          self.insert,
			auto_repeat:     self.auto_repeat,
			bracketed_paste: self.bracketed_paste,
			focus_events:    self.focus_events,
			color_scheme:    self.color_scheme,
			inband_resize:   self.inband_resize,
			visibility:      self.visibility,
			paste_events:    self.paste_events,
			app_cursor:      self.app_cursor,
			show_cursor:     self.show_cursor,
			autowrap:        self.autowrap,
			reverse_video:   self.reverse_video,
			mouse_tracking:  self.mouse_tracking,
			mouse_encoding:  self.mouse_encoding,
		}
	}

	/// Restores the modes [`Modes::saved`] saved (XTRESTORE without
	/// parameters); no side effects are applied, as in kitty.
	const fn apply_saved(&mut self, saved: &SavedModes) {
		self.newline = saved.newline;
		self.insert = saved.insert;
		self.auto_repeat = saved.auto_repeat;
		self.bracketed_paste = saved.bracketed_paste;
		self.focus_events = saved.focus_events;
		self.color_scheme = saved.color_scheme;
		self.inband_resize = saved.inband_resize;
		self.visibility = saved.visibility;
		self.paste_events = saved.paste_events;
		self.app_cursor = saved.app_cursor;
		self.show_cursor = saved.show_cursor;
		self.autowrap = saved.autowrap;
		self.reverse_video = saved.reverse_video;
		self.mouse_tracking = saved.mouse_tracking;
		self.mouse_encoding = saved.mouse_encoding;
	}
}

/// The side-effect-free modes saved by XTSAVE (`CSI ? s`) and restored by
/// XTRESTORE (`CSI ? r`).
#[derive(Clone, Copy, Debug)]
struct SavedModes {
	/// LNM.
	newline:         bool,
	/// IRM.
	insert:          bool,
	/// DECARM.
	auto_repeat:     bool,
	/// ?2004.
	bracketed_paste: bool,
	/// ?1004.
	focus_events:    bool,
	/// ?2031.
	color_scheme:    bool,
	/// ?2048.
	inband_resize:   bool,
	/// ?2033.
	visibility:      bool,
	/// ?5522.
	paste_events:    bool,
	/// DECCKM.
	app_cursor:      bool,
	/// DECTCEM.
	show_cursor:     bool,
	/// DECAWM.
	autowrap:        bool,
	/// DECSCNM.
	reverse_video:   bool,
	/// Which mouse events are reported (?1000/?1002/?1003).
	mouse_tracking:  MouseTracking,
	/// How mouse events are encoded (?1005/?1006/?1015/?1016).
	mouse_encoding:  MouseEncoding,
}

impl Default for SavedModes {
	fn default() -> Self {
		Self::from(&Modes::default())
	}
}

impl From<&Modes> for SavedModes {
	fn from(modes: &Modes) -> Self {
		modes.saved()
	}
}

/// What the embedder last told us about the window's visibility, for ?2033
/// and DSR `? 998 n` (0 unknown, 1 visible, 2 hidden).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Visibility {
	/// Nothing reported yet.
	#[default]
	Unknown,
	/// The window is visible: `CSI ? 999 ; 1 n`.
	Visible,
	/// The window is hidden or occluded: `CSI ? 999 ; 2 n`.
	Hidden,
}

/// One of the two colors of the extra cursors of the multiple-cursors
/// protocol (`CSI > 30 … q` for text under a cursor, `CSI > 40 … q` for the
/// cursor itself).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtraCursorColor {
	/// Same as the main cursor's colors.
	#[default]
	None,
	/// A reverse-video effect.
	Special,
	/// A 24-bit color.
	Rgb(Rgb8),
	/// A palette index.
	Indexed(u8),
}

/// A G0/G1 character set, designated by SCS (`ESC ( x`, `ESC ) x`) and
/// selected with SO/SI: the designation byte
/// `B` (plain ASCII) or any unknown byte, `0` (DEC special graphics), `A`
/// (United Kingdom, `#` is a pound sign), `U` (IBM code page 437) and `V`
/// (the VAX 42 map, code page 437 with Cyrillic letters).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Charset {
	/// Plain ASCII (`B`, and every designation kitty has no table for).
	#[default]
	Ascii,
	/// DEC special graphics (line drawing, `0`).
	LineDrawing,
	/// IBM code page 437 (`U`).
	Cp437,
	/// The VAX 42 map (`V`).
	Vax42,
	/// United Kingdom (`A`): Latin-1 with `#` replaced by `£`.
	Uk,
}

impl Charset {
	/// The set a designation byte names (`screen_designate_charset`).
	const fn designate(byte: u8) -> Self {
		match byte {
			b'0' => Self::LineDrawing,
			b'A' => Self::Uk,
			b'U' => Self::Cp437,
			b'V' => Self::Vax42,
			_ => Self::Ascii,
		}
	}
}

/// The cursor and the pen it prints with.
#[derive(Clone, Copy, Debug, Default)]
struct Cursor {
	/// Grid row.
	row:          usize,
	/// Grid column.
	col:          usize,
	/// Colors and attributes for printed and erased cells.
	style:        Style,
	/// The last column was printed; the next character wraps first.
	wrap_pending: bool,
}

/// State saved by DECSC / mode 1048 / mode 1049: the cursor (position, pen,
/// pending wrap, shape and blink), origin and auto-wrap modes, the reverse
/// video mode and the designated charsets.
#[derive(Clone, Copy, Debug)]
struct Saved {
	/// Cursor position, pen and pending wrap.
	cursor:        Cursor,
	/// Origin mode.
	origin:        bool,
	/// Auto-wrap mode.
	autowrap:      bool,
	/// Screen reverse video (DECSCNM).
	reverse_video: bool,
	/// Cursor shape (DECSCUSR).
	shape:         CursorShape,
	/// Whether the shape was set explicitly.
	shape_set:     bool,
	/// Whether the cursor blinks (?12 / DECSCUSR).
	blink:         bool,
	/// Designated G0/G1 sets.
	charsets:      [Charset; 2],
	/// Which of G0/G1 is shifted in.
	shift:         usize,
}

/// Renumberings of the scrollback a screen keeps apart
/// ([`Screen::history_numbered_below`]): enough that a mirror paging back
/// through a scrollback that folds long output now and then (each fold
/// renumbering only the lines past it) keeps its place.
const RENUMBERINGS: usize = 16;

/// Older cold scrollback pages kept packed at their prior column width during
/// interactive resize drags until settled or scrolled into view.
#[derive(Debug)]
struct DeferredHistory {
	history: scrollback::Scrollback,
	width:   usize,
}

/// The terminal screen model; feed it program output with [`Screen::feed`].
pub struct Screen {
	/// Escape-sequence parser state (kept between feeds).
	parser:    Parser,
	/// Columns.
	cols:      usize,
	/// Rows.
	rows:      usize,
	/// Logical rows; full-grid scrolling rotates the ring without shifting every
	/// line.
	grid:      VecDeque<Line>,
	/// The cursor.
	cursor:    Cursor,
	/// Terminal modes.
	modes:     Modes,
	/// Current selection.
	selection: SelectionState,
	/// Answers to queries (DA, DSR) waiting to be written to the program.
	replies:   Vec<u8>,
	/// Clipboard read answers waiting as whole framed packets, oldest first;
	/// kept apart from `replies` so a large paste never holds up typed input
	/// ([`Screen::take_read_answers`]).
	answers:   Vec<Vec<u8>>,
	/// Settings from the embedder.
	config:    Config,
	/// It follows a remote program without what only drawing it needs
	/// ([`Screen::outline`]).
	outlined:  bool,
	/// Live colors: the theme plus program overrides.
	palette:   Palette,
	/// Cell size in pixels (size reports, graphics); zero until the embedder
	/// sets it.
	cell_px:   CellSize,
	/// Things for the embedder to react to, oldest first.
	events:    Vec<Event>,
	/// The scrollback, the stashed main grid, line numbering and the marker.
	scroll:    ScrollState,
	/// Scroll region, tab stops, charsets, saved state, keyboard flags and
	/// hyperlinks.
	vt:        VtState,
	/// Cursor shape and extra cursors.
	look:      CursorLook,
	/// Window and icon titles.
	titles:    Titles,
	/// Shell integration: prompts, commands, bars and folding.
	shell:     ShellState,
	/// Host-facing protocol state.
	host:      HostState,
	/// Kitty graphics state.
	gfx:       GraphicsState,
	/// TSP surfaces and their traffic.
	tsp:       SurfaceState,
	/// See [`Screen::version`].
	version:   u64,
	/// [`Screen::used_rows`] for the current version; zero before it is read.
	used_rows: AtomicU16,
}

/// Scrollback, the stashed main grid and the line numbering and markers over
/// them.
struct ScrollState {
	/// The main grid while the alternate screen is active.
	main_stash:          Option<VecDeque<Line>>,
	/// Lines scrolled off the main screen, oldest first.
	history:             scrollback::Scrollback,
	/// Older cold scrollback pages deferred across interactive resize drags.
	deferred_history:    Option<DeferredHistory>,
	/// How many rows of text a lost program's screen showed
	/// ([`Screen::program_lost`]): a resize keeps as many in sight, as far as
	/// they fit and no marker of hidden output comes before them, for nothing
	/// will print there. `None` while it has a program.
	lost_rows:           Option<usize>,
	/// Lines ever pushed into `history` (the absolute number of grid row 0).
	pushed:              u64,
	/// Times the scrollback's absolute numbering changed under its lines
	/// ([`Screen::history_generation`]).
	renumbered:          u64,
	/// The latest renumberings, oldest first: the generation each made and
	/// the lowest absolute line it changed; past [`RENUMBERINGS`] the oldest
	/// two merge ([`Screen::history_numbered_below`]).
	renumberings:        VecDeque<(u64, u64)>,
	/// Times the cursor's row took another line ([`Screen::line_generation`]).
	relined:             u64,
	/// The main grid was erased whole (ED 2, `clear`) and hasn't scrolled
	/// since ([`Screen::cleared`]).
	cleared:             bool,
	/// Rows down to the lowest the cursor stood on between parsed events
	/// since the last erase below it, prompt start, resize, reset or buffer
	/// switch ([`Screen::used_rows`]): a redraw moving the cursor up to
	/// rewrite what is above keeps the rows it left in use.
	reached:             usize,
	/// Most lines `history` keeps: `scrollback_lines`, or the height the
	/// screen was created with when that is smaller (kitty allocates its
	/// history buffer as `MAX(scrollback, lines)`).
	history_cap:         usize,
	/// How many lines the viewport is scrolled back (0 = live).
	offset:              usize,
	/// Lines dropped from the scrollback as ANSI text, for the scrollback
	/// pager (`scrollback_pager_history_size` bytes of it).
	pager:               Vec<u8>,
	/// Columns the pager history was last rewrapped to.
	pager_cols:          usize,
	/// The prompt the user last visited, the target of
	/// `Screen::scroll_to_prompt(0)`.
	last_visited_prompt: Option<LastVisitedPrompt>,
	/// The user marker whose matches are evaluated virtually on draw, if any.
	marker:              Option<Marker>,
	/// Monotonic counter bumped whenever `marker` changes.
	marker_version:      u64,
	/// Some line (grid, stash or scrollback) may hold an OSC 66 block. Set
	/// by the text sizing protocol and by restoring a snapshot whose writer
	/// had it set (or predates saving it), the only ways blocks arrive, and
	/// never cleared; while false, the edits that
	/// clear blocks they cut (`clear_multicells_intersecting`, on every
	/// scroll) skip looking for them.
	blocks:              bool,
}

/// Escape-sequence state beside the cursor and modes: scroll region, tab stops,
/// charsets, saved cursors and modes, keyboard flags, hyperlinks and
/// synchronized updates.
struct VtState {
	/// Saved cursor for the main (0) and alternate (1) screens.
	saved:            [Option<Saved>; 2],
	/// First row of the scroll region.
	top:              usize,
	/// Last row of the scroll region (inclusive).
	bottom:           usize,
	/// What renderers show while a synchronized update holds
	/// ([`Screen::shown`]): `Some` exactly while ?2026 is set, but for a
	/// batch parsed with [`Self::skip_sync_freeze`].
	frozen:           Option<sync::Frozen>,
	/// The rows of the last synchronized update that froze, for the next one
	/// to overwrite while output keeps coming; [`Screen::poll_history`] frees
	/// them once it pauses.
	frozen_pool:      Vec<Line>,
	/// Whether the batch being parsed ends every update it begins, so none
	/// needs a frozen frame ([`Screen::begin_batch`]).
	skip_sync_freeze: bool,
	/// Tab stops per column.
	tabs:             Vec<bool>,
	/// Designated G0/G1 sets.
	charsets:         [Charset; 2],
	/// Which of G0/G1 is shifted in (SO/SI).
	shift:            usize,
	/// Last printed character, for REP.
	last_char:        Option<char>,
	/// Times text was printed, a line ended or one was cleared
	/// ([`Screen::printed`]).
	printed:          u64,
	/// Kitty keyboard protocol flags for the main (0) and alternate (1)
	/// screens.
	key_flags:        [KeyFlagStack; 2],
	/// OSC 8 hyperlink id printed cells take (0 = none).
	active_link:      u32,
	/// Modes saved by XTSAVE, restored by XTRESTORE.
	saved_modes:      SavedModes,
	/// OSC 8 hyperlink URLs, indexed by the id cells carry.
	links:            HyperlinkPool,
}

/// How the cursor and the extra cursors are drawn.
struct CursorLook {
	/// Cursor shape (DECSCUSR); blinking is `modes.cursor_blink`.
	cursor_shape:       CursorShape,
	/// Whether DECSCUSR set an explicit cursor shape: `false` here renders
	/// as the default block shape but DECRQSS reports it as `1`.
	cursor_shape_set:   bool,
	/// Extra cursors of the multiple-cursors protocol (`CSI > … q`): the
	/// shape (0 none, 1 block, 2 beam, 3 underline, 4 follows the main
	/// cursor) per `row * cols + col`, sorted by cell.
	extra_cursors:      Vec<(u8, u32)>,
	/// Extra-cursor colors: `[0]` is text under the cursor (`CSI > 30 … q`),
	/// `[1]` the cursor itself (`CSI > 40 … q`).
	extra_cursor_color: [ExtraCursorColor; 2],
}

/// The window and icon titles and their stack.
struct Titles {
	/// Window title (OSC 0/2).
	title:       String,
	/// Icon title (OSC 0/1).
	icon_title:  String,
	/// Pushed (icon, window) titles (CSI 22/23 t).
	title_stack: Vec<(String, String)>,
}

/// The input modes a command may change and must give back when it ends
/// ([`ShellState::command_input`]).
#[derive(Clone, Copy, Debug)]
struct ShellInput {
	/// The main screen's kitty keyboard stack depth: frames the command
	/// pushed above it are popped.
	key_depth:    usize,
	/// Whether pastes were announced (?5522). Left on, every paste reaches
	/// the shell as OSC 5522 packets, which it types out.
	paste_events: bool,
}

/// What the shell integration reports: directory, user variables, OSC 133
/// prompts and commands, and the prompt bars, prompt-ahead, folding and lens
/// built on them.
struct ShellState {
	/// OSC 7 working directory reported by the shell.
	cwd:              Option<PathBuf>,
	/// The host of the OSC 7 URL that reported `cwd` (`None` when empty or
	/// `localhost`).
	cwd_host:         Option<String>,
	/// OSC 1337 user variables, oldest first (at most 64).
	user_vars:        Vec<(String, String)>,
	/// OSC 133 prompt options.
	prompt_settings:  PromptSettings,
	/// An OSC 133;B completed the current shell prompt: where its input
	/// starts, as rows below the prompt's first row and a column.
	prompt_input:     Option<(usize, usize)>,
	/// Whether a resize took the prompt the cursor was on out of the reflow
	/// for the shell to redraw, and no `OSC 133;B` (or command) followed yet.
	prompt_redraw:    bool,
	/// Exit status of the last `OSC 133 D` (0 when it reported none).
	last_exit_status: i32,
	/// Whether an `OSC 133;C` started a command that has not ended yet.
	command_running:  bool,
	/// The running command's OSC 133;C line, empty when not supplied.
	command_line:     String,
	/// The shell's input modes at the last `OSC 133;C`, which `OSC 133;D`
	/// gives back: a program killed before it could reset them leaves them
	/// behind.
	command_input:    Option<ShellInput>,
	/// Whether the shell reported a command's end (`OSC 133;D`). Such a shell
	/// always ends a command before its next prompt, so an `OSC 133;A` while
	/// one runs is the program's own mark (pi prints one per message), which
	/// must not take back the keyboard flags it pushed.
	ends_reported:    bool,
	/// The absolute row (in [`Screen::lines_pushed`]'s count) the last
	/// `OSC 133;C` marked as its command's output start.
	command_row:      Option<u64>,
	/// The running command (since its `OSC 133;C`; the pane's program without
	/// shell integration) began a synchronized update: it draws its frames in
	/// the cells, or printed text before asking for a surface (a TSP `hello`).
	command_drew:     bool,
	/// The running command asked for a surface (a TSP `hello`) before it
	/// printed: its first paint does not mark it as drawing in the cells.
	command_hello:    bool,
	/// Folded and over-budget command output (see `screen/elide.rs`).
	elided:           elide::Elided,
	/// Prompt bars in `history`: (absolute line, bar), oldest first (see
	/// `screen/bar.rs`).
	bar_index:        bar::BarIndex,
	/// The prompt bars' lifecycle (see `screen/bar.rs`).
	bars:             bar::Bars,
	/// The first prompt, drawn before the shell draws it (see
	/// `screen/ahead.rs`).
	ahead:            Option<ahead::Ahead>,
	/// The command output being diverted into a lens block (see
	/// `screen/lens.rs`).
	lens:             Option<Box<lens::Capture>>,
	/// The just-finished block a shell hook can still annotate before the
	/// next prompt. An absolute redraw takes its row back as usual.
	finished_lens:    Option<SurfaceId>,
}

/// Requests and state exchanged with the host: notifications, status,
/// clipboard, pointers, drag and drop, transfers, kittens and window
/// visibility.
struct HostState {
	/// The window's visibility, for ?2033 and DSR `? 998 n`.
	visibility:          Visibility,
	/// Desktop notifications (OSC 9/99/777).
	notifications:       Notifications,
	/// The notification capabilities advertised to programs.
	notify_support:      NotifySupport,
	/// What the program says it is doing (OSC 7501).
	status:              Records,
	/// When the live program next needs to run (OSC 7578); not saved in
	/// snapshots.
	keep_awake_until_ms: Option<NonZeroU64>,
	/// OSC 7577 program resume authentication state (never cleared by resets
	/// or prompt marks, and never serialized into snapshots).
	resume:              crate::resume::Verifier,
	/// OSC 52/5522 clipboard state.
	clipboard:           Clipboard,
	/// OSC 22 pointer stacks, main (0) then alternate (1); the protocol
	/// keeps the two screens separate.
	pointers:            [PointerStack; 2],
	/// OS drag and drop (OSC 72).
	dnd:                 Dnd,
	/// OSC 5113 file transfers.
	transfers:           Transfers,
	/// `kitten ssh`'s requests, for the terminal that owns the program's
	/// pseudoterminal to answer ([`crate::kitten`]), oldest first.
	kittens:             Vec<crate::kitten::Request>,
	/// A `tmux -CC` client in control mode (`screen/dcs.rs`).
	tmux:                dcs::TmuxState,
}

/// Kitty graphics: both buffers' images and placements and their layout
/// bookkeeping.
struct GraphicsState {
	/// Images and their placements for the main screen buffer.
	main:        Graphics,
	/// Images and their placements for the alternate screen buffer.
	alt:         Graphics,
	/// Whether the row at this index held image placeholders at the last
	/// graphics frame, so that a row which lost them still has its cell images
	/// dropped. Kept in step with the active grid, not with `history`.
	rows:        Vec<bool>,
	/// The cell size in pixels the placements were last laid out with; a
	/// change relayouts them before the next frame.
	cell_px:     CellSize,
	/// Whether the alternate screen was active at the last buffer switch, so
	/// that entering it clears its images.
	alt_active:  bool,
	/// Direct kitty graphics uploads relayed to mirrors, or from a host (see
	/// `screen/graphics.rs`).
	image_relay: graphics::ImageRelay,
}

/// TSP surfaces, their anchors and the traffic and blobs around them.
struct SurfaceState {
	/// TSP surfaces (see `screen/surface.rs`).
	surfaces:           Surfaces,
	/// Anchor rows in `history`: (absolute line, surface), oldest first.
	anchors:            std::collections::VecDeque<(u64, SurfaceId)>,
	/// Answers to the program's TSP messages, kept apart from
	/// [`Screen::replies`] for a terminal whose far end answers the terminal
	/// queries itself but not TSP ([`Screen::set_surface_answers_apart`]);
	/// `None`: they go with the other replies.
	answers:            Option<Vec<u8>>,
	/// Host-originated TSP events waiting to be written to the program.
	input:              Vec<u8>,
	/// Frames rendered but not yet acknowledged: (surface, highest seq).
	acks:               Vec<(SurfaceId, u64)>,
	/// What anchoring the newest inline surface changed, so the end of the
	/// program's session (its surface removed, or the shell's prompt) can
	/// undo it (see `screen/surface.rs`).
	inline_undo:        Option<(SurfaceId, surface::Anchored)>,
	/// Whether a snapshot's surfaces are being replayed.
	surfaces_restoring: bool,
	/// Whether surfaces are modeled whatever [`crate::SurfaceEnv::enabled`] says
	/// ([`Screen::set_block_surfaces`]).
	block_surfaces:     bool,
	/// What the views showing this screen cannot draw, left out of the
	/// features programs are told ([`Screen::set_surface_blind`]).
	blind:              crate::surface::SurfaceBlind,
	/// Blobs taken in for mirrors ([`Config::relay_blobs`]), until
	/// [`Screen::take_relayed_blobs`].
	relayed_blobs:      Vec<crate::surface::RelayedBlob>,
	/// Blob ids nodes named that neither the store nor the blob
	/// cache holds, until [`Screen::take_missing_blobs`].
	missing_blobs:      Vec<String>,
	/// Blob ids nodes named that were looked for nowhere yet
	/// ([`Config::defer_blobs`]), until [`Screen::take_unread_blobs`].
	unread_blobs:       Vec<String>,
	/// The host routes live audio ([`Screen::set_live_audio`]).
	live_audio:         bool,
	/// The program's live audio queries, for the host to route, until
	/// [`Screen::take_live_queries`].
	live:               Vec<crate::surface::LiveQuery>,
	/// Set while the background parser holds the screen, so work that can
	/// block a lease is deferred until after it unlocks.
	#[cfg(native)]
	defer_surface_work: bool,
	/// Work to finish before parsing any more output.
	#[cfg(native)]
	deferred_surface:   Option<DeferredSurface>,
	/// Bumped on RIS (`surfaces_reset`) so stale off-lock work is discarded
	/// if a reset intervened.
	#[cfg(native)]
	generation:         u64,
}

impl std::fmt::Debug for Screen {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Screen")
			.field("cols", &self.cols)
			.field("rows", &self.rows)
			.field("history", &self.scroll.history.len())
			.field("offset", &self.scroll.offset)
			.field("alt", &self.scroll.main_stash.is_some())
			.finish_non_exhaustive()
	}
}

impl Screen {
	/// An empty `cols`×`rows` screen (each at least 1) with kitty's default
	/// settings.
	#[must_use]
	pub fn new(cols: u16, rows: u16) -> Self {
		Self::with_config(cols, rows, Config::default())
	}

	/// An empty `cols`×`rows` screen (each at least 1) using `config`.
	#[must_use]
	pub fn with_config(cols: u16, rows: u16, config: Config) -> Self {
		let (cols, rows) = (usize::from(cols.max(1)), usize::from(rows.max(1)));
		Self::with_grid(blank_grid(cols, rows), cols, config)
	}

	/// A screen showing `grid` (at least one line, each `cols` wide) using
	/// `config`.
	fn with_grid(grid: VecDeque<Line>, cols: usize, config: Config) -> Self {
		let rows = grid.len();
		let clipboard = Clipboard::new(config.clipboard);
		let surfaces = Surfaces::new(config.surfaces, config.surface_budget);
		Self {
			parser: Parser::new(),
			cols,
			rows,
			grid,
			cursor: Cursor::default(),
			modes: Modes::default(),
			selection: SelectionState::None,
			replies: Vec::new(),
			answers: Vec::new(),
			outlined: false,
			palette: Palette::new(config.theme),
			cell_px: CellSize::default(),
			events: Vec::new(),
			scroll: ScrollState {
				main_stash:          None,
				history:             scrollback::Scrollback::new(),
				deferred_history:    None,
				lost_rows:           None,
				pushed:              0,
				renumbered:          0,
				renumberings:        VecDeque::new(),
				relined:             0,
				cleared:             false,
				reached:             0,
				history_cap:         config.scrollback_lines.max(rows),
				offset:              0,
				pager:               Vec::new(),
				pager_cols:          cols,
				last_visited_prompt: None,
				marker:              None,
				marker_version:      0,
				blocks:              false,
			},
			vt: VtState {
				saved:            [None, None],
				top:              0,
				bottom:           rows - 1,
				frozen:           None,
				frozen_pool:      Vec::new(),
				skip_sync_freeze: false,
				tabs:             default_tabs(cols, config.output_tab_width),
				charsets:         [Charset::Ascii; 2],
				shift:            0,
				last_char:        None,
				printed:          0,
				key_flags:        [KeyFlagStack::new(), KeyFlagStack::new()],
				active_link:      0,
				saved_modes:      SavedModes::default(),
				links:            HyperlinkPool::new(),
			},
			look: CursorLook {
				cursor_shape:       CursorShape::Block,
				cursor_shape_set:   false,
				extra_cursors:      Vec::new(),
				extra_cursor_color: [ExtraCursorColor::None; 2],
			},
			titles: Titles {
				title:       String::new(),
				icon_title:  String::new(),
				title_stack: Vec::new(),
			},
			shell: ShellState {
				cwd:              None,
				cwd_host:         None,
				user_vars:        Vec::new(),
				prompt_settings:  PromptSettings::default(),
				prompt_input:     None,
				prompt_redraw:    false,
				last_exit_status: 0,
				command_running:  false,
				command_line:     String::new(),
				command_input:    None,
				ends_reported:    false,
				command_row:      None,
				command_drew:     false,
				command_hello:    false,
				elided:           elide::Elided::default(),
				bar_index:        bar::BarIndex::default(),
				bars:             bar::Bars::default(),
				ahead:            None,
				lens:             None,
				finished_lens:    None,
			},
			host: HostState {
				visibility: Visibility::Unknown,
				notifications: Notifications::new(),
				notify_support: NotifySupport::default(),
				status: Records::default(),
				keep_awake_until_ms: None,
				resume: crate::resume::Verifier::default(),
				clipboard,
				pointers: [PointerStack::new(), PointerStack::new()],
				dnd: Dnd::default(),
				transfers: Transfers::new(),
				kittens: Vec::new(),
				tmux: dcs::TmuxState::default(),
			},
			gfx: GraphicsState {
				main:        Graphics::new(),
				alt:         Graphics::new(),
				rows:        vec![false; rows],
				cell_px:     CellSize::default(),
				alt_active:  false,
				image_relay: graphics::ImageRelay::default(),
			},
			tsp: SurfaceState {
				surfaces,
				anchors: std::collections::VecDeque::new(),
				answers: None,
				input: Vec::new(),
				acks: Vec::new(),
				inline_undo: None,
				surfaces_restoring: false,
				block_surfaces: false,
				blind: crate::surface::SurfaceBlind::default(),
				relayed_blobs: Vec::new(),
				missing_blobs: Vec::new(),
				unread_blobs: Vec::new(),
				live_audio: false,
				live: Vec::new(),
				#[cfg(native)]
				defer_surface_work: false,
				#[cfg(native)]
				deferred_surface: None,
				#[cfg(native)]
				generation: 0,
			},
			version: NEXT_VERSION.fetch_add(1, Ordering::Relaxed),
			used_rows: AtomicU16::new(0),
			config,
		}
	}

	/// Cuts a mirror out of sight down to what following its program takes:
	/// the grid, the program's state (title, directory, command, status) and
	/// which surfaces it has open. Their documents, stylesheets and blobs,
	/// the images and the scrollback go, and what output brings of them from
	/// now on is passed over. Nothing brings them back: to be drawn again,
	/// the mirror needs a fresh snapshot of the program's screen.
	pub fn outline(&mut self) {
		if !self.outlined {
			self.outlined = true;
			self.shed_drawing();
		}
	}

	/// Whether it is only an outline ([`Screen::outline`]), which must not be
	/// drawn as the program's screen.
	#[must_use]
	pub const fn is_outline(&self) -> bool {
		self.outlined
	}

	/// Drops what an outline goes without ([`Screen::outline`]).
	fn shed_drawing(&mut self) {
		self.outline_surfaces();
		self.gfx.main = Graphics::new();
		self.gfx.alt = Graphics::new();
		self.gfx.image_relay = graphics::ImageRelay::default();
		self.gfx.rows.fill(false);
		self.config.lenses = None;
		self.config.fold_long_output = false;
		self.config.scrollback_pager_history_size = 0;
		self.clear_history();
		self.set_scrollback_lines(0);
		self.touch();
	}

	/// Identifies what [`Screen::runs`] reads at each line: the cells of the
	/// grid, the alternate screen and the scrollback, the selection, the
	/// marker's marks and the hyperlinks. Every change to them (output
	/// parsed, a resize, a restored history, selecting, marking, closing
	/// surfaces) takes a new value no screen had before, so equal values —
	/// across screens too — mean a line reads the same runs. Scrolling the
	/// viewport keeps it: a viewport row's line moves with
	/// [`Screen::display_offset`].
	#[must_use]
	pub const fn version(&self) -> u64 {
		self.version
	}

	/// Update a read-only mirror of the visible cells, not the parser, PTY,
	/// scrollback, shell metadata or surface documents. Local selection stays
	/// anchored to absolute lines while they remain in the viewport.
	pub fn mirror_cells(&mut self, source: &Self) {
		if self.cols != source.cols || self.rows != source.rows {
			*self = Self::with_config(source.cols(), source.rows(), self.config.clone());
		}
		let top = source.shown().abs_row(0);
		let frozen = source.held().filter(|_| source.display_offset() == 0);
		let src_at = |row| match frozen {
			Some(frame) => frame.lines.get(row),
			None => source.visible_line(row),
		};
		let selected = self.selection.range().and_then(|s| {
			if s.start.line < top || s.end.line >= top + self.rows as u64 {
				self.clear_selection();
				return None;
			}
			let changed = (s.start.line..=s.end.line).any(|line| {
				let at = usize::try_from(line - top).expect("viewport row");
				self
					.line_at_abs(line)
					.zip(src_at(at))
					.is_none_or(|(a, b)| a.stamp() != b.stamp() || a.wrapped != b.wrapped)
			});
			changed.then(|| self.selection_text()).flatten()
		});
		self.scroll.pushed = top;
		for (row, dst) in self.grid.iter_mut().enumerate() {
			if let Some(src) = src_at(row) {
				dst.mirror_cells(src);
			} else {
				dst.reset(self.cols);
			}
		}
		if let Some(expected) = selected
			&& self.selection_text().as_deref() != Some(expected.as_str())
		{
			self.clear_selection();
		}
		self.touch();
	}

	/// Takes a new [`Screen::version`] and invalidates the occupied row count.
	fn touch(&mut self) {
		self.version = NEXT_VERSION.fetch_add(1, Ordering::Relaxed);
		*self.used_rows.get_mut() = 0;
	}

	/// Takes the events raised since the last call, oldest first.
	pub fn take_events(&mut self) -> Vec<Event> {
		std::mem::take(&mut self.events)
	}

	/// The live colors (theme plus program overrides) to render with.
	#[must_use]
	pub const fn palette(&self) -> &Palette {
		&self.palette
	}

	/// Parses program output into the screen. Keeps no rows for another
	/// synchronized update: only a pump polls the screen to free them.
	pub fn feed(&mut self, bytes: &[u8]) {
		self.feed_tee(bytes, None, None);
		self.vt.frozen_pool = Vec::new();
	}

	/// Parses program output without a mirror tee, yielding at a message
	/// that needs work off the screen lock. Returns the bytes consumed.
	#[cfg(native)]
	pub(crate) fn feed_yielding(&mut self, bytes: &[u8]) -> usize {
		self.touch();
		let _span = tracing::trace_span!("vt", bytes = bytes.len()).entered();
		self.gfx.image_relay.relaying(false);
		self.begin_batch(bytes);
		let mut parser = std::mem::take(&mut self.parser);
		let consumed = self.defer_surface_work(|screen| parser.advance_yielding(screen, bytes));
		self.parser = parser;
		self.end_batch();
		self.defer_surface_work(Self::lens_fed);
		self.sweep_surface_anchors();
		consumed
	}

	/// Whether the output fed so far stopped inside an escape sequence or a
	/// character, so more of it must follow.
	pub(crate) fn mid_sequence(&self) -> bool {
		self.parser.mid_sequence()
	}

	pub(crate) fn continuation_len(&self, bytes: &[u8]) -> usize {
		self.parser.continuation_len(bytes)
	}

	/// [`Screen::feed`], also appending the output parsed so far to the
	/// copies given, for mirrors: `blobless` without its TSP `b` messages,
	/// for a mirror that receives the blobs separately
	/// ([`crate::Config::relay_blobs`]); `imageless` also with the direct
	/// kitty graphics uploads the screen relays
	/// ([`Screen::take_relayed_images`]) replaced by references to them.
	/// Output that may still be part of an APC string, or of an upload, is
	/// held back until it ends.
	pub(crate) fn feed_tee<'a>(
		&mut self,
		bytes: impl Into<Feed<'a>>,
		blobless: Option<&mut Vec<u8>>,
		imageless: Option<&mut Vec<u8>>,
	) {
		self.touch();
		let bytes = bytes.into();
		let _span = tracing::trace_span!("vt", bytes = bytes.len()).entered();
		let relaying = imageless.is_some();
		self.gfx.image_relay.relaying(relaying);
		self.begin_batch(&bytes);
		let mut parser = std::mem::take(&mut self.parser);
		if blobless.is_none() && !relaying {
			parser.advance(self, &bytes);
		} else {
			parser.advance_tee(self, bytes, blobless, imageless);
		}
		if relaying {
			self.gfx.image_relay.referenced(parser.relayed());
		}
		self.parser = parser;
		self.end_batch();
		self.lens_fed();
		self.sweep_surface_anchors();
	}

	/// Columns.
	#[must_use]
	pub const fn cols(&self) -> u16 {
		self.cols as u16
	}

	/// Rows.
	#[must_use]
	pub const fn rows(&self) -> u16 {
		self.rows as u16
	}

	/// Window title set by OSC 0/2 (empty until set).
	#[must_use]
	pub fn title(&self) -> &str {
		&self.titles.title
	}

	/// Whether cursor keys use application mode (DECCKM).
	#[must_use]
	pub const fn app_cursor(&self) -> bool {
		self.modes.app_cursor
	}

	/// Whether the program asked for bracketed paste (mode 2004).
	#[must_use]
	pub const fn bracketed_paste(&self) -> bool {
		self.modes.bracketed_paste
	}

	/// Whether the alternate screen (full-screen programs) is active.
	#[must_use]
	pub const fn alt_screen(&self) -> bool {
		self.scroll.main_stash.is_some()
	}

	/// The cursor's visible (row, column), or `None` when hidden or scrolled
	/// out of the viewport.
	#[must_use]
	pub fn cursor(&self) -> Option<(u16, u16)> {
		if !self.modes.show_cursor {
			return None;
		}
		self.cursor_cell()
	}

	/// The cursor's (row, column) in the viewport, shown or hidden (programs
	/// hide it while they redraw), or `None` when scrolled out of the
	/// viewport.
	#[must_use]
	pub fn cursor_cell(&self) -> Option<(u16, u16)> {
		self.cursor_cell_at(self.scroll.offset)
	}

	/// [`Screen::cursor_cell`] in a viewport scrolled back `offset` lines.
	fn cursor_cell_at(&self, offset: usize) -> Option<(u16, u16)> {
		let (row, col) = self.cursor_cell_range();
		let row = usize::try_from(row).ok()? + offset;
		(row < self.rows).then_some((row as u16, col))
	}

	/// The cursor's (row, column) on the live grid (never clipped by
	/// scrollback offset).
	#[must_use]
	pub fn cursor_cell_range(&self) -> (i64, u16) {
		let (row, col) = self
			.predicted_cursor()
			.unwrap_or((self.cursor.row, self.cursor.col));
		(row as i64, col as u16)
	}

	/// The cursor's range (row, column) on the live grid, or `None` when
	/// hidden.
	#[must_use]
	pub fn cursor_range(&self) -> Option<(i64, u16)> {
		self.modes.show_cursor.then(|| self.cursor_cell_range())
	}

	/// Whether the program rests right after a prompt for a line: on the main
	/// screen, or in the lens block its output is diverted into, its cursor
	/// shown behind text that ends in a colon.
	///
	/// Only the colon is looked for (a full-width one too), never a word, and
	/// with the cursor behind at most two blank cells, which may have wrapped
	/// to the next row: a form, a progress bar and a program busy in the middle
	/// of a line show none.
	#[must_use]
	pub fn after_prompt(&self) -> bool {
		const BLANKS: usize = 2;
		let screen = self.output();
		let (grid, cursor) = (&screen.grid, &screen.cursor);
		// In the last column it stays on the character it is behind.
		let end = cursor.col + usize::from(cursor.wrap_pending);
		!screen.alt_screen()
			&& screen.modes.show_cursor
			&& (0..=cursor.row)
				.rev()
				.take_while(|&row| row == cursor.row || grid[row].wrapped)
				.flat_map(|row| {
					let cells = grid[row].cells();
					let end = if row == cursor.row {
						end.min(cells.len())
					} else {
						cells.len()
					};
					cells[..end].iter().rev()
				})
				.take(BLANKS + 1)
				.map(|cell| cell.ch())
				.find(|ch| !matches!(ch, '\0' | ' '))
				.is_some_and(|ch| matches!(ch, ':' | '\u{ff1a}'))
	}

	/// Changes each time the program prints text, ends a line or clears one
	/// (or the screen), in a lens block too, not as a resize rewraps the lines,
	/// a block's output goes back to the grid, text is selected or the program
	/// sets a title. Counts for this screen alone: a restored one starts over.
	#[must_use]
	pub const fn printed(&self) -> u64 {
		self.vt.printed
	}

	/// Whether the cursor sits in the last column with its character
	/// printed: the next one wraps to the next row first (DECAWM's pending
	/// wrap).
	#[must_use]
	pub const fn wrap_pending(&self) -> bool {
		self.cursor.wrap_pending
	}

	/// Counts the times the cursor's row took another line: the region
	/// around it scrolled, lines were inserted or deleted at it, the display
	/// was erased whole or reset, or the other screen became active. A row
	/// number names the same line only while this stays (a program asking a
	/// new question on the bottom row scrolls the old one away under a
	/// cursor that never moved).
	#[must_use]
	pub const fn line_generation(&self) -> u64 {
		self.scroll.relined
	}

	/// Changes each time the scrollback's lines may have taken other
	/// absolute numbers ([`Screen::lines_pushed`] counts them): a resize
	/// rewrapping them, the newest taken back into the grid, long output
	/// folded or unfolded, older lines put above them. So does giving their
	/// hyperlinks other ids. Lines scrolling in and the scrollback limit
	/// dropping the oldest leave it, as they leave every kept line its number.
	#[must_use]
	pub const fn history_generation(&self) -> u64 {
		self.scroll.renumbered
	}

	/// Whether every line before absolute line `before` kept its number
	/// since [`Screen::history_generation`] was `generation`, so pages of
	/// scrollback ([`Screen::save_history_page`]) asked before it then and
	/// now tile. May say no when they did (renumberings long past are only
	/// kept merged), never yes when they did not.
	#[must_use]
	pub fn history_numbered_below(&self, generation: u64, before: u64) -> bool {
		generation <= self.scroll.renumbered
			&& self
				.scroll
				.renumberings
				.iter()
				.filter(|&&(made, _)| made > generation)
				.all(|&(_, from)| from >= before)
	}

	/// The scrollback's lines from absolute line `from` on may have taken
	/// other numbers ([`Screen::history_generation`]).
	pub(crate) fn renumber(&mut self, from: u64) {
		self.scroll.renumbered += 1;
		if self.scroll.renumberings.len() >= RENUMBERINGS
			&& let Some((_, oldest)) = self.scroll.renumberings.pop_front()
			&& let Some((_, next)) = self.scroll.renumberings.front_mut()
		{
			*next = (*next).min(oldest);
		}
		self
			.scroll
			.renumberings
			.push_back((self.scroll.renumbered, from));
	}

	/// Viewport-relative `row` (honoring the scroll offset) as attribute
	/// runs, including rows just below the viewport while scrolled back
	/// for pixel scrolling. Trailing default blanks outside the selection
	/// are omitted, and narrow and wide characters never share a run.
	#[must_use]
	pub fn runs(&self, row: u16) -> Vec<Run> {
		self.runs_at_range(self.range_row(usize::from(row)))
	}

	/// Whether a visible cursor sits past column zero on a row with runs.
	pub(crate) fn cursor_on_content(&self) -> bool {
		let Some((row, 1..)) = self.cursor() else {
			return false;
		};
		let row = self.range_row(usize::from(row));
		let Some(line) = self.line_at_range(row) else {
			return false;
		};
		let (cells, _) = Self::run_cells(line, self.selection.range(), self.abs_of_range(row));
		cells
			.iter()
			.any(|cell| cell.multicell().is_none_or(|block| block.is_origin()))
	}

	/// Range-row counterpart of [`Screen::runs`].
	#[must_use]
	pub fn runs_at_range(&self, row: i64) -> Vec<Run> {
		if self.alt_screen() && row < 0 {
			return Vec::new();
		}
		self.line_at_range(row).map_or_default(|line| {
			Self::line_runs(
				line,
				self.selection.range(),
				self.scroll.marker.as_ref(),
				self.abs_of_range(row),
			)
		})
	}

	/// Whether range row `row` has any multicell origin taller than one row.
	#[must_use]
	pub fn has_tall_multicell_at_range(&self, row: i64) -> bool {
		if !self.scroll.blocks || (self.alt_screen() && row < 0) {
			return false;
		}
		self.line_at_range(row).is_some_and(|line| {
			line.cells().iter().any(|c| {
				c.multicell()
					.is_some_and(|b| b.is_origin() && b.cells_high() > 1)
			})
		})
	}

	/// Whether each column of range row `row` holds a sized multicell cell
	/// that stays in its columns; empty when none does.
	#[must_use]
	pub fn fixed_columns_at_range(&self, row: i64) -> Vec<bool> {
		if !self.scroll.blocks || (self.alt_screen() && row < 0) {
			return Vec::new();
		}
		let Some(line) = self.line_at_range(row) else {
			return Vec::new();
		};
		if !line.cells().iter().any(|c| c.multicell().is_some()) {
			return Vec::new();
		}
		line
			.cells()
			.iter()
			.map(|c| c.multicell().is_some())
			.collect()
	}

	/// Absolute line number of range row `row` (0 is the live grid's top row,
	/// negative values index scrollback).
	#[must_use]
	pub const fn abs_row_at_range(&self, row: i64) -> u64 {
		self.abs_of_range(row)
	}

	/// Per-row content stamp for visible `row`: stable while that row's
	/// rendered runs remain unchanged even as other rows stream new output.
	#[must_use]
	pub fn row_stamp(&self, row: u16) -> u64 {
		self.row_stamp_at_range(self.range_row(usize::from(row)))
	}

	/// Range-row counterpart of [`Screen::row_stamp`].
	#[must_use]
	pub fn row_stamp_at_range(&self, row: i64) -> u64 {
		if self.alt_screen() && row < 0 {
			return 0;
		}
		let Some(line) = self.line_at_range(row) else {
			return 0;
		};
		let abs = self.abs_of_range(row);
		let selection = self.selection.range();
		let sel_span = selection.and_then(|s| s.span(abs, line.cells().len()));
		let has_marker = self.scroll.marker.is_some();
		let has_ahead = self.shell.ahead.is_some();
		let bar = line.bar.as_ref();
		if sel_span.is_none() && !has_marker && !has_ahead && bar.is_none() {
			return u64::from(line.stamp());
		}
		let bar_key = bar.map(|b| (std::sync::Arc::as_ptr(&b.bar).addr(), b.state as u8, b.status()));
		let ahead_key = has_ahead.then_some(self.version);
		let marker_key = has_marker.then_some(self.scroll.marker_version);
		stencil_hash::hash((
			line.stamp(),
			sel_span,
			marker_key,
			ahead_key,
			bar_key,
			bar.is_some().then_some(self.cols),
		))
	}

	/// Per-row content stamp for a frozen synchronized-update row.
	fn frozen_row_stamp(
		line: &Line,
		frozen_version: u64,
		abs: u64,
		selection: Option<Selection>,
		has_marker: bool,
		marker_version: u64,
		cols: u16,
	) -> u64 {
		let sel_span = selection.and_then(|s| s.span(abs, line.cells().len()));
		let bar = line.bar.as_ref();
		let bar_key = bar.map(|b| (std::sync::Arc::as_ptr(&b.bar).addr(), b.state as u8, b.status()));
		stencil_hash::hash((
			frozen_version,
			line.stamp(),
			sel_span,
			has_marker.then_some(marker_version),
			bar_key,
			bar.is_some().then_some(cols),
		))
	}

	/// The cells that can contribute runs, keeping selected trailing blanks.
	fn run_cells(
		line: &Line,
		selection: Option<Selection>,
		abs: u64,
	) -> (&[Cell], impl Fn(usize) -> bool + '_) {
		let cells = line.cells();
		let span = selection
			.and_then(|s| s.span(abs, cells.len()))
			.map(|(from, to)| selection::whole_tabs(cells, from, to));
		let selected = move |col| span.is_some_and(|span| selection::covers(span, cells, col));
		let scan_end = if span.is_some() {
			cells.len()
		} else {
			line.content_len().min(cells.len())
		};
		let end = cells[..scan_end]
			.iter()
			.enumerate()
			.rposition(|(col, cell)| !cell.is_default_blank() || selected(col))
			// A wide character's spacer, a default blank itself, goes with it.
			.map_or_default(|last| {
				let wide = cells[last].width() == Width::Wide;
				(last + 1 + usize::from(wide)).min(cells.len())
			});
		(&cells[..end], selected)
	}

	/// The runs of `line`, absolute line `abs`, with `selection` and virtual
	/// `marker` highlighted ([`Screen::runs`]), pre-sizing each run's text
	/// buffer via single-pass lookahead.
	fn line_runs(
		line: &Line,
		selection: Option<Selection>,
		marker: Option<&Marker>,
		abs: u64,
	) -> Vec<Run> {
		let (cells, selected) = Self::run_cells(line, selection, abs);
		if cells.is_empty() {
			return Vec::new();
		}
		let end = cells.len();
		let mut virtual_marks = Vec::new();
		if let Some(marker) = marker {
			let mut scratch = marks::LineScratch::default();
			marks::mark_columns_into(line, marker, &mut virtual_marks, &mut scratch);
		}
		let mut out = Vec::with_capacity(4);
		let mut col = 0usize;
		while col < end {
			let cell = cells[col];
			// A block's text is reported once, by its top-left cell.
			if let Some(block) = cell.multicell()
				&& !block.is_origin()
			{
				col += 1;
				continue;
			}
			let sel = selected(col);
			let mark = virtual_marks
				.get(col)
				.copied()
				.unwrap_or(0)
				.max(cell.mark());
			// A spacer goes with the wide character before it.
			let style = cell.style();
			let cell_wide = cell.width() != Width::Narrow;
			let link = cell.link();
			let multicell = cell.multicell();
			// Look ahead to the end of this uniform run so `text` can be
			// sized once without growth reallocations.
			let mut run_end = col + 1;
			let mut any_extra = cell.has_extra();
			if multicell.is_none() {
				if selection.is_none() && virtual_marks.is_empty() {
					while run_end < end {
						let next = cells[run_end];
						if next.style() != style
							|| (next.width() != Width::Narrow) != cell_wide
							|| next.link() != link
							|| next.mark() != mark
							|| next.multicell().is_some()
						{
							break;
						}
						any_extra |= next.has_extra();
						run_end += 1;
					}
				} else {
					while run_end < end {
						let next = cells[run_end];
						if next.style() != style
							|| (next.width() != Width::Narrow) != cell_wide
							|| next.link() != link
							|| next.multicell().is_some()
						{
							break;
						}
						let next_mark = virtual_marks
							.get(run_end)
							.copied()
							.unwrap_or(0)
							.max(next.mark());
						if next_mark != mark || selected(run_end) != sel {
							break;
						}
						any_extra |= next.has_extra();
						run_end += 1;
					}
				}
			}
			let run_len = run_end - col;
			let cols = multicell.map_or(run_len as u16, |block| u16::from(block.cells_wide()));
			let mut text = String::with_capacity(run_len);
			let mut clusters = Vec::new();
			if any_extra {
				clusters.reserve(run_len);
				for (offset, &c) in cells[col..run_end].iter().enumerate() {
					let c_col = col + offset;
					let at = text.len();
					if c.has_extra() {
						line.push_text(c_col, &mut text);
					} else if c.width() != Width::Spacer {
						let ch = c.ch();
						text.push(if ch == '\0' { ' ' } else { ch });
					}
					if text.len() > at {
						clusters.push(at as u32);
					}
				}
			} else if cell_wide {
				for &c in &cells[col..run_end] {
					if c.width() == Width::Spacer {
						continue;
					}
					let ch = c.ch();
					text.push(if ch == '\0' { ' ' } else { ch });
				}
			} else {
				for &c in &cells[col..run_end] {
					let ch = c.ch();
					text.push(if ch == '\0' { ' ' } else { ch });
				}
			}
			out.push(Run {
				text,
				clusters,
				pen: cell.pen(),
				link,
				mark,
				selected: sel,
				col: col as u16,
				cols,
				multicell,
			});
			col = run_end;
		}
		out
	}

	/// Takes the pending answers to terminal queries, TSP replies and errors
	/// included: what a pty would write back to the program. Hosts without a
	/// pty (headless renders) read them here. A clipboard read's answer
	/// packets are [`Screen::take_read_answers`].
	pub fn take_replies(&mut self) -> Vec<u8> {
		std::mem::take(&mut self.replies)
	}

	/// Takes the pending clipboard read answers, oldest first: each is one
	/// whole `ESC ] payload ST` packet of an OSC 5522 `OK`/`DATA`/`DONE`
	/// stream or the OSC 52 text reply. A pty writes them as whole packets
	/// behind the program's input, so a large paste never holds up typed
	/// keys; [`Screen::take_replies`] has everything else.
	pub fn take_read_answers(&mut self) -> Vec<Vec<u8>> {
		std::mem::take(&mut self.answers)
	}

	/// Keeps the answers to TSP messages (`hello`, op errors, `gone`) apart
	/// from the other replies, for [`Screen::take_surface_answers`]: a tmux
	/// server in front of the program answers its terminal queries, but
	/// only Tern answers TSP.
	pub fn set_surface_answers_apart(&mut self, apart: bool) {
		self.tsp.answers = apart.then(Vec::new);
	}

	/// Takes the answers to TSP messages kept apart
	/// ([`Screen::set_surface_answers_apart`]); empty otherwise, where they
	/// are among [`Screen::take_replies`].
	pub fn take_surface_answers(&mut self) -> Vec<u8> {
		self.tsp.answers.as_mut().map_or_default(std::mem::take)
	}

	/// Queues a `kitten ssh` request. A screen nobody answers for (a
	/// headless render) keeps only the first few.
	fn kitten_request(&mut self, request: crate::kitten::Request) {
		/// More than one kitten waiting at once is already unusual.
		const MAX_PENDING: usize = 16;
		if self.host.kittens.len() < MAX_PENDING {
			self.host.kittens.push(request);
		}
	}

	/// Takes the pending `kitten ssh` requests, oldest first.
	pub(crate) fn take_kitten_requests(&mut self) -> Vec<crate::kitten::Request> {
		std::mem::take(&mut self.host.kittens)
	}

	/// Whether the cursor is at the start of its line.
	#[cfg(unix)]
	pub(crate) const fn at_line_start(&self) -> bool {
		self.cursor.col == 0
	}
}

/// Fits `lines` to `cols`×`rows` **without** rewrapping: every row is
/// truncated or padded,
/// rows past the new height are dropped from the bottom, blank rows pad the
/// bottom, and the caller clamps the cursors. Only the alternate screen is
/// resized this way; the main screen is rewrapped with [`reflow::Reflow`].
fn fit_grid(lines: &mut VecDeque<Line>, cols: usize, rows: usize) -> Fitted {
	for line in lines.iter_mut() {
		line.fit(cols);
	}
	let content_before = reflow::content_rows(lines.iter());
	lines.truncate(rows);
	lines.resize_with(rows, || Line::blank(cols, Color::Default));
	Fitted { content_before, content_after: content_before.min(rows) }
}

/// What one buffer looked like around a resize.
#[derive(Clone, Copy, Debug, Default)]
struct Fitted {
	/// Rows holding content before the resize.
	content_before: usize,
	/// Rows holding content after the resize.
	content_after:  usize,
}

/// The main screen's rows as a resize rewraps them ([`reflow::Reflow`]):
/// the newest `keep` (the new height) wait in `grid`, which takes its rows
/// from the end once the rewrap is done; older ones go straight into the new
/// scrollback, trimmed like any row scrolling off ([`Screen::push_history`]),
/// so the rewrapped scrollback is packed as it grows rather than held whole.
struct Rewrapped {
	/// The new scrollback.
	history:  scrollback::Scrollback,
	/// The newest rows, at most `keep`.
	grid:     VecDeque<Line>,
	/// Rows `grid` holds at most: the new height.
	keep:     usize,
	/// Surfaces anchored in `history`: (index, surface), oldest first.
	surfaces: Vec<(usize, SurfaceId)>,
	/// Prompt bars in `history`: (index, bar), oldest first.
	bars:     Vec<(usize, RowBar)>,
}

impl Rewrapped {
	/// No rows yet, the newest `keep` to be kept for the grid.
	fn new(keep: usize) -> Self {
		Self {
			history: scrollback::Scrollback::new(),
			grid: VecDeque::with_capacity(keep + 1),
			keep,
			surfaces: Vec::new(),
			bars: Vec::new(),
		}
	}

	/// Moves a row into the scrollback, noting its surface and bar.
	fn retire(&mut self, mut line: Line) {
		line.truncate(line.content_len());
		let at = self.history.len();
		if let Some(key) = line.surface {
			self.surfaces.push((at, key));
		}
		if let Some(bar) = &line.bar {
			self.bars.push((at, bar.clone()));
		}
		self.history.push_back(line);
	}

	/// The grid: the rows from `at` on, those before it joining the
	/// scrollback.
	fn grid_from(&mut self, at: usize) -> VecDeque<Line> {
		while self.history.len() < at
			&& let Some(line) = self.grid.pop_front()
		{
			self.retire(line);
		}
		std::mem::take(&mut self.grid)
	}
}

impl reflow::Output for Rewrapped {
	fn len(&self) -> usize {
		self.history.len() + self.grid.len()
	}

	fn push(&mut self, line: Line) {
		self.grid.push_back(line);
		if self.grid.len() > self.keep
			&& let Some(oldest) = self.grid.pop_front()
		{
			self.retire(oldest);
		}
	}

	fn put_bar(&mut self, index: usize, bar: RowBar) {
		if let Some(at) = index.checked_sub(self.history.len()) {
			if let Some(line) = self.grid.get_mut(at) {
				line.bar.get_or_insert(bar);
			}
			return;
		}
		// Only the first row of a logical line takes a bar, and the rows
		// retired after it continue that line: `bars` stays in order.
		if let Some(line) = self.history.get_mut(index)
			&& line.bar.is_none()
		{
			line.bar = Some(bar.clone());
			self.bars.push((index, bar));
		}
	}
}

/// `rows` blank lines of `cols` cells.
fn blank_grid(cols: usize, rows: usize) -> VecDeque<Line> {
	(0..rows)
		.map(|_| Line::blank(cols, Color::Default))
		.collect()
}

/// Output-view tab stops, or kitty's eight-column stops.
fn default_tabs(cols: usize, width: Option<std::num::NonZeroU8>) -> Vec<bool> {
	let width = width.map_or(8, |n| usize::from(n.get()));
	(0..cols)
		.map(|col| col.is_multiple_of(width) && col > 0)
		.collect()
}

/// The tab stops for a `cols`-wide screen: the old stops that still fit, with
/// the new columns taking the configured defaults.
fn resized_tabs(tabs: &[bool], cols: usize, width: Option<std::num::NonZeroU8>) -> Vec<bool> {
	let mut new = default_tabs(cols, width);
	new.iter_mut()
		.zip(tabs)
		.take(cols)
		.for_each(|(stop, old)| *stop = *old);
	new
}

#[cfg(test)]
mod tests;
