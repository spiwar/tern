//! The shell on a pseudoterminal: spawning, reading its output, input and
//! resizing.
//!
//! [`Terminal`] is the child process plus the window-side mouse and focus
//! state: it owns the pseudoterminal, the [`Screen`], and the small amount of
//! pointer state mouse reporting needs. Output is read on a background thread
//! into a queue, in batches while the program streams and up to a bound
//! (`reader`); the UI calls [`Terminal::pump`] (after its `wake`) to parse it
//! on its own thread and draw the screen. A remote terminal may parse on a
//! burst worker instead, between its owner's turns (`parse`).
//!
//! On Unix the crate starts programs itself (`spawn`), and a terminal costs
//! one descriptor and no thread while its program is quiet: a reader thread
//! runs only while output flows, and the process's one poller (`poller`)
//! waits for the rest, and writes input a program has no room for yet
//! (`port`). Windows runs programs on `ConPTY` pseudoconsoles (`windows`),
//! whose pipes cannot be polled: a thread reads and one writes per terminal.
//!
//! A terminal may also mirror a program that runs elsewhere
//! ([`Terminal::remote`]): its output arrives through an [`Inbox`] and its
//! input, sizes and exit status travel over a [`Link`]. The far end owns the
//! authoritative screen and answers the program's queries, so a remote
//! terminal drops the answers its own screen composes.
//!
//! wasm32 has no pseudoterminals or processes: there every terminal is remote.

#[cfg(windows)]
pub(crate) mod conpty;
#[cfg(any(windows, test))]
mod conpty_input;
#[cfg(any(windows, test))]
mod conpty_output;
#[cfg(native)]
pub(crate) mod env;
mod parse;
#[cfg(unix)]
mod poller;
#[cfg(unix)]
mod port;
#[cfg(native)]
mod reader;
#[cfg(unix)]
pub(crate) mod spawn;
#[cfg(all(test, unix))]
mod tests;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(native)]
use std::{
	borrow::Cow,
	ffi::OsString,
	path::{Path, PathBuf},
};
use std::{
	collections::VecDeque,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use bytes::{Bytes, BytesMut};
use parking_lot::Mutex;
#[cfg(native)]
use stencil_thread::Wake;
use web_time::Instant;

#[cfg(native)]
use self::env::Env;
#[cfg(unix)]
use self::unix::Local;
#[cfg(windows)]
use self::windows::Local;
#[cfg(windows)]
pub use self::windows::front_paths;
use crate::{
	CellSize, Event, Key, KeyAction, KeyEvent, Mods, MouseButton, MouseEvent, RelayedBlob,
	RelayedImage, Screen,
};
#[cfg(native)]
use crate::{Config, TermProgram, shell, terminfo};

/// How long a synchronized update may keep the screen from being drawn before
/// kitty gives up on it and clears the mode.
pub const SYNC_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a bar predicted for the next prompt (an Enter on an empty native
/// prompt) waits for that prompt before the bar it superseded is put back.
const PREDICTION_TIMEOUT: Duration = Duration::from_secs(1);

/// Why a terminal could not start.
#[cfg(native)]
#[derive(Debug, thiserror::Error)]
pub enum TermError {
	/// Opening the pseudoterminal failed.
	#[error("{}", stencil_i18n::tr!("pty.could_not_open_a_pseudoterminal_0", detail = .0.as_str()))]
	Open(String),
	/// Starting the program failed.
	#[error("{}", stencil_i18n::tr!("pty.could_not_start_program_reason", program = program.as_str(), reason = reason.as_str()))]
	Spawn {
		/// The program that was started.
		program: String,
		/// What went wrong.
		reason:  String,
	},
	/// Taking the pseudoterminal's reader or writer failed.
	#[error("{}", stencil_i18n::tr!("pty.pseudoterminal_i_o_0", detail = .0.as_str()))]
	Io(String),
	/// The thread reading the output (on Unix the poller that starts it)
	/// could not be started.
	#[error("{}", stencil_i18n::tr!("pty.could_not_start_reading_the_output_0", detail = .0.to_string()))]
	Thread(#[from] std::io::Error),
}

/// Whether and how shell integration is offered to the program being spawned.
///
/// The scripts themselves live in the crate's `shell` module; this only
/// selects what the child's environment asks for.
#[cfg(native)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ShellIntegration {
	/// Install the scripts and point the supported shells at them, with
	/// kitty's default flag set (`enabled`).
	#[default]
	Enabled,
	/// Do not inject anything; the child gets
	/// `KITTY_SHELL_INTEGRATION=disabled`.
	Disabled,
	/// Install the scripts and set `KITTY_SHELL_INTEGRATION` to these flags
	/// (`enabled`, `no-cursor`, `no-title`, `no-cwd`, `no-prompt-mark`,
	/// `no-ssh`, `native-prompt=<style>`).
	Flags(String),
	/// [`Self::Enabled`], and the shell hands its prompt to the terminal in
	/// this style (flag `native-prompt=<style>`): it sends the prompt's
	/// information line as [`crate::PromptBar`]s. A preset applies to every
	/// zsh, bash, fish, nushell and PowerShell, which also get
	/// `TERN_PROMPT_COLUMNS` (the preset's
	/// [`crate::PromptConfig::prompt_columns`]);
	/// [`crate::PromptStyle::Imported`] applies only where zsh runs
	/// powerlevel10k.
	NativePrompt(crate::PromptStyle),
}

#[cfg(native)]
impl ShellIntegration {
	/// The `KITTY_SHELL_INTEGRATION` value this choice exports.
	fn flags(&self) -> Cow<'_, str> {
		match self {
			Self::Enabled => Cow::Borrowed("enabled"),
			Self::Disabled => Cow::Borrowed("disabled"),
			Self::Flags(flags) => Cow::Borrowed(flags),
			Self::NativePrompt(style) => Cow::Owned(format!("enabled native-prompt={}", style.name())),
		}
	}
}

/// Everything [`Terminal::spawn_with`] needs to start a program.
///
/// [`Terminal::spawn`] and [`Terminal::spawn_command`] are the shortcuts for
/// the shell and for an arbitrary program with default settings.
#[cfg(native)]
#[derive(Clone, Debug)]
pub struct SpawnOptions<'a> {
	/// The program to run; resolved through `PATH` when it is not absolute.
	pub program:           &'a str,
	/// The program's arguments, without the program itself.
	pub args:              &'a [&'a str],
	/// A command line the program runs under (a sandbox), its program
	/// first: the pseudoterminal runs `launcher… program args…`, the shell
	/// integration still going to `program`. Empty: `program` runs itself.
	pub launcher:          &'a [&'a str],
	/// The working directory.
	pub cwd:               &'a Path,
	/// The initial grid width in cells.
	pub cols:              u16,
	/// The initial grid height in cells.
	pub rows:              u16,
	/// Screen settings: scrollback, theme, clipboard policy, word characters.
	pub config:            Config,
	/// Whether and how to inject shell integration.
	pub shell_integration: ShellIntegration,
	/// The environment the child starts from, replacing this process's;
	/// `None` inherits this process's environment.
	pub base_env:          Option<&'a [(String, String)]>,
	/// Variables set on top of the child's environment (a session daemon
	/// tells each pane who started it and where to ask; [`PATH_PREPEND_ENV`]
	/// keeps directories first on `PATH`).
	pub env:               &'a [(String, String)],
	/// Whether to arm OSC 7577 program resumption: generates a fresh random
	/// [`crate::resume::TOKEN_ENV`] token for the child's initial environment
	/// and verifies OSC 7577 reports on this terminal's screen. Never armed
	/// when the process runs with elevated privileges.
	pub resume:            bool,
}

#[cfg(native)]
impl<'a> SpawnOptions<'a> {
	/// Runs `program` directly, with shell integration and the inherited
	/// environment.
	pub fn new(program: &'a str, args: &'a [&'a str], cwd: &'a Path, cols: u16, rows: u16) -> Self {
		Self {
			program,
			args,
			launcher: &[],
			cwd,
			cols,
			rows,
			config: Config::default(),
			shell_integration: ShellIntegration::Enabled,
			base_env: None,
			env: &[],
			resume: false,
		}
	}
}

/// The variable naming directories (a `PATH`-style list) a spawn wants first
/// on `PATH`.
///
/// It is set in [`SpawnOptions::env`], with `PATH` already starting with
/// them. An integrated shell puts them first again once its startup files,
/// which may rebuild `PATH` (macOS's `path_helper`, a profile's exports),
/// have run: zsh and fish at the first prompt, bash, PowerShell, xonsh and
/// nushell after reading the user's files. The shell never passes it on, and it
/// is never inherited from this process.
#[cfg(native)]
pub const PATH_PREPEND_ENV: &str = "TERN_PATH_PREPEND";

/// Lets [`Terminal::remote`] take a concrete link or one already boxed (a
/// plugin block's, picked at runtime) without boxing it twice.
impl<T: Link + 'static> From<T> for Box<dyn Link> {
	fn from(link: T) -> Self {
		Box::new(link)
	}
}

/// Holds user input behind earlier edits during a handover, without delaying
/// protocol replies.
pub trait DeferredInput: Send {
	/// Queues raw user input in arrival order.
	fn write(&mut self, bytes: &[u8]);
	/// Queues a paste including all original clipboard flavors.
	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>);
}

/// The far end of a [`Terminal::remote`] terminal: a program running
/// elsewhere (a session daemon owning the pseudoterminal).
pub trait Link: Send {
	/// Sends input to the program.
	fn write(&mut self, bytes: &[u8]);
	/// Resizes the program's pseudoterminal to `cols`×`rows` cells covering
	/// `width`×`height` pixels.
	fn resize(&mut self, cols: u16, rows: u16, width: u16, height: u16);
	/// Says, right before [`Self::resize`], that this mirror fitted the
	/// alternate screen to the new size: cells it cut come back only as the
	/// program repaints or the far end sends its screen again.
	fn refitted(&mut self) {}
	/// Pastes `text` and the clipboard's other `flavors` into the program
	/// ([`Terminal::paste`] there): the far end's screen answers a paste
	/// event's follow-up read, so it must hold the data.
	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>);
	/// The program's exit code once it has exited.
	fn exit_status(&mut self) -> Option<i32>;
	/// Clears the screen and scrollback at the far end ([`Terminal::clear`]
	/// there), whose output then clears this mirror too.
	fn clear(&mut self);
	/// Whether the program waits for a password
	/// ([`Terminal::password_input`] at the far end); never for a link
	/// without a pseudoterminal behind it.
	fn password_input(&self) -> bool {
		false
	}
	/// Asks the far end for blobs `ids` this mirror's nodes name
	/// but neither its store nor its blob cache holds
	/// ([`Screen::take_missing_blobs`]); the far end sends those it has
	/// ([`Inbox::push_blob`]). A link with no far end to ask ignores it.
	fn want_blobs(&mut self, _ids: Vec<String>) {}
	/// Whether the far end answers the program's terminal queries (DA, DSR)
	/// but not its TSP messages: a tmux server between the program and this
	/// terminal. Its [`Terminal::remote`] then writes the screen's TSP
	/// answers to the link ([`Screen::set_surface_answers_apart`]) and drops
	/// the rest; a link to a mirror's daemon, which answers everything,
	/// leaves it `false`.
	fn answers_surfaces(&self) -> bool {
		false
	}

	/// Whether the link is lost and holds what is written until it is back
	/// ([`Terminal::input_held`]).
	fn holds_input(&self) -> bool {
		false
	}

	/// Whether the far end tells the program's live surface the size it
	/// gives the program (TSP `resize`): a session daemon sizing a pane
	/// several windows show by one of them. Its [`Terminal::remote`] window
	/// then sends no `resize` events of its own
	/// ([`Terminal::far_end_sizes_surfaces`]), so the program hears one width.
	fn sizes_surfaces(&self) -> bool {
		false
	}
	/// Who tells the program's live surface whether anyone sees its pane
	/// (TSP `visible`): this window alone by default.
	fn sight(&self) -> Sight {
		Sight::Window
	}
	/// Says whether this window reads the program's checkout and shows it
	/// itself (TSP `checkout`) to a far end that tells the program what the
	/// window its sizes come from says: a session daemon showing the pane
	/// in several windows ([`Terminal::tell_checkout`]). False when it
	/// leaves that to the window, which tells the program itself.
	fn tell_checkout(&mut self, _shown: bool) -> bool {
		false
	}
}

/// Whether resizing `screen` to `cols`×`rows` fits a full-screen program's
/// cells without rewrapping them ([`Link::refitted`]). A live surface draws
/// from its document, which no size cuts.
fn refits(screen: &Screen, cols: u16, rows: u16) -> bool {
	(cols, rows) != (screen.cols(), screen.rows())
		&& screen.alt_screen()
		&& screen.surfaces().live().is_none()
}

/// Who tells a program's live surface whether anyone sees its pane (TSP
/// `visible`, [`Link::sight`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sight {
	/// The window, which alone shows the pane: when it switches tabs and
	/// when it goes out of sight.
	Window,
	/// The far end, which hears what each window shows (a session daemon):
	/// the window tells nothing.
	FarEnd,
	/// Other windows may show the pane through a far end that tells
	/// nothing (an older session daemon): the window tells its tab
	/// switches only.
	Shared,
}

/// A program served nowhere: a test hands its [`Terminal::remote`] the
/// output.
#[cfg(test)]
pub(crate) struct Silent;

#[cfg(test)]
impl Link for Silent {
	fn write(&mut self, _bytes: &[u8]) {}

	fn resize(&mut self, _cols: u16, _rows: u16, _width: u16, _height: u16) {}

	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// What [`Terminal::clear`] queues as program output: home, ED 2, ED 3.
#[cfg(native)]
const CLEAR: &[u8] = b"\x1b[H\x1b[2J\x1b[3J";

/// Parsed credit and whether to flush a partial return at a burst boundary.
type ConsumedHook = Arc<dyn Fn(u64, bool) + Send + Sync>;

/// Program output waiting to be parsed by a [`Terminal::remote`] terminal.
///
/// The thread receiving it pushes, then wakes the UI, which pumps; or, for a
/// terminal parsing in the background ([`Terminal::parse_in_background`]),
/// the push starts its job.
#[derive(Clone, Default)]
pub struct Inbox {
	queue:    Arc<Mutex<VecDeque<Output>>>,
	/// Called after output/blob/image bytes are parsed into the screen.
	consumed: Option<ConsumedHook>,
	/// The job parsing this output in the background, while its terminal
	/// lives.
	#[cfg(native)]
	job:      Arc<Mutex<std::sync::Weak<parse::Job>>>,
}

impl std::fmt::Debug for Inbox {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Inbox")
			.field("queued", &self.queue.lock().len())
			.finish_non_exhaustive()
	}
}

/// One item of a mirror's output stream. Assets precede the bytes using them.
#[derive(Debug)]
enum Output {
	/// Credit is due when the last byte is parsed. An empty chunk can seal
	/// preceding assets or carry a standalone receipt from an older daemon.
	Bytes {
		bytes:  Bytes,
		credit: u64,
	},
	Blob(RelayedBlob),
	Image(RelayedImage),
	SurfaceFrame(crate::surface::Frame),
	/// Blobs the screen's own nodes name, to look up in the blob cache
	/// ([`Screen::take_unread_blobs`]).
	Unread(Vec<String>),
}

impl Inbox {
	/// An empty inbox.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Invokes `on_consumed` with the credit parsed through in stream order.
	/// The second argument requests a flush of any credit held for batching.
	#[must_use]
	pub fn with_on_consumed(on_consumed: impl Fn(u64, bool) + Send + Sync + 'static) -> Self {
		Self {
			queue:              Arc::default(),
			consumed:           Some(Arc::new(on_consumed)),
			#[cfg(native)]
			job:                Arc::default(),
		}
	}

	/// Queues a receipt to return only after the parser takes earlier items.
	pub fn push_credit(&self, bytes: u64) {
		self.push_output(Bytes::new(), bytes);
	}

	/// Zeroes the credit of the output still queued and returns its sum: the
	/// receipts of a connection that is gone, whose bytes stay to be parsed
	/// while the connection resuming the mirror never hears of them.
	#[must_use]
	pub fn forfeit_credit(&self) -> u64 {
		let mut forfeit = 0u64;
		for output in self.queue.lock().iter_mut() {
			if let Output::Bytes { credit, .. } = output {
				forfeit = forfeit.saturating_add(std::mem::take(credit));
			}
		}
		forfeit
	}

	/// Returns credit for receipts the parser reached in stream order.
	pub(super) fn note_consumed(&self, bytes: u64, flush: bool) {
		if (bytes > 0 || flush)
			&& let Some(hook) = &self.consumed
		{
			hook(bytes, flush);
		}
	}

	/// Copies borrowed output into the queue; use [`Self::push_bytes`] for owned
	/// data.
	pub fn push(&self, bytes: &[u8]) {
		self.push_bytes(Bytes::copy_from_slice(bytes));
	}

	/// Queues owned output, coalescing tiny adjacent frames without crossing
	/// an asset in the stream.
	pub fn push_bytes(&self, bytes: Bytes) {
		self.push_output(bytes, 0);
	}

	/// Queues a live mirror frame and its end-of-frame receipt as one item.
	/// Coalesced tiny frames return their combined credit at the last byte.
	pub fn push_output(&self, bytes: Bytes, credit: u64) {
		const SMALL: usize = 256;
		if bytes.is_empty() && credit == 0 {
			return;
		}
		let mut queue = self.queue.lock();
		if let Some(Output::Bytes { bytes: last, credit: owed }) = queue.back_mut()
			&& (bytes.is_empty() || bytes.len() <= SMALL && last.len() < 4096)
		{
			if !bytes.is_empty() {
				// Preserve the coalesced buffer's spare capacity across frames.
				let old = std::mem::take(last);
				let mut buf = old
					.try_into_mut()
					.unwrap_or_else(|old| BytesMut::from(old.as_ref()));
				buf.extend_from_slice(&bytes);
				*last = buf.freeze();
			}
			*owed = owed.saturating_add(credit);
		} else {
			queue.push_back(Output::Bytes { bytes, credit });
		}
		drop(queue);
		#[cfg(native)]
		self.kick();
	}

	/// Queues a native producer's frame at this point in the program's
	/// output, not on a side channel racing the byte parser.
	pub fn push_surface_frame(&self, frame: crate::surface::Frame) {
		self.enqueue(Output::SurfaceFrame(frame));
	}

	fn enqueue(&self, output: Output) {
		self.queue.lock().push_back(output);
		#[cfg(native)]
		self.kick();
	}

	/// Queues a blob the far end's screen took in
	/// ([`Screen::take_relayed_blobs`]), sent there instead of its `b`
	/// message ([`Tee::blobless`]): the next [`Terminal::pump`] stores it,
	/// and saves it to the blob cache, before it parses the output queued
	/// after it.
	pub fn push_blob(&self, blob: RelayedBlob) {
		self.enqueue(Output::Blob(blob));
	}

	/// Queues an image the far end's screen relayed
	/// ([`Screen::take_relayed_images`]) in place of the upload its output
	/// ([`Tee::imageless`]) refers to it by, ahead of that output: the next
	/// [`Terminal::pump`] hands it to the screen, which takes it in where the
	/// reference is parsed.
	pub fn push_image(&self, image: RelayedImage) {
		self.enqueue(Output::Image(image));
	}

	/// Whether [`Terminal::parse_in_background`] owns delivery wakes for
	/// this inbox, so whoever pushes need not wake the terminal. If the OS
	/// refuses a parser thread, a push wakes the owner to parse instead.
	#[must_use]
	#[cfg(native)]
	pub fn parses_in_background(&self) -> bool {
		self.job.lock().strong_count() > 0
	}

	/// Never parses in the background on wasm: there is no job to hold.
	#[must_use]
	#[cfg(wasm)]
	pub const fn parses_in_background(&self) -> bool {
		false
	}

	/// Whether output waits here.
	fn pending(&self) -> bool {
		!self.queue.lock().is_empty()
	}

	/// Starts the job parsing this output, if one does.
	#[cfg(native)]
	fn kick(&self) {
		let job = self.job.lock().upgrade();
		if let Some(job) = job {
			job.kick();
		}
	}
}

/// Output a [`Terminal::pump_tee`] parsed, for mirrors of the screen, in the
/// forms asked for (`Some`): a screen fed any of them (in any chunking),
/// plus what it needs relayed beside, ends as the screen does.
#[derive(Clone, Debug, Default)]
pub struct Tee {
	/// Exactly as the program wrote it.
	pub raw:       Option<Vec<u8>>,
	/// Without TSP `b` messages, for a screen given the blobs
	/// [`Screen::take_relayed_blobs`] gives ([`Inbox::push_blob`]). Output
	/// that may still be part of an APC string is held back until the
	/// string ends.
	pub blobless:  Option<Vec<u8>>,
	/// [`Tee::blobless`], with a reference where each direct kitty graphics
	/// upload the screen relays ended, in place of the upload, for a screen
	/// also given the images [`Screen::take_relayed_images`] gives
	/// ([`Inbox::push_image`]). An upload is held back until it ends.
	pub imageless: Option<Vec<u8>>,
	/// How many bytes of output were parsed.
	pub parsed:    usize,
}

/// Where a terminal's program runs.
enum Backend {
	/// A child on a local pseudoterminal; dropping it hangs up on the
	/// program.
	#[cfg(native)]
	Pty(Local),
	/// A program served elsewhere.
	Remote { link: Box<dyn Link>, inbox: Inbox },
}

/// A program for a platform's `Local::spawn`.
#[cfg(native)]
pub(crate) struct Spawn<'a> {
	/// The program: a path, or a name looked up in `PATH`.
	pub(crate) program: &'a str,
	/// Its arguments, without the program itself.
	pub(crate) args:    &'a [String],
	/// The working directory.
	pub(crate) cwd:     &'a Path,
	/// The whole environment.
	pub(crate) env:     &'a [(OsString, OsString)],
	/// The initial width in cells.
	pub(crate) cols:    u16,
	/// The initial height in cells.
	pub(crate) rows:    u16,
}

/// A host's surface-clock sample, in monotonic milliseconds.
///
/// [`Terminal::set_surface_clock`] uses its timebase when output is parsed
/// between the host's turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceClock {
	/// Advances with monotonic elapsed time from the original sample, even
	/// when applying it waits behind another pane or the parser's lock.
	Realtime {
		/// Host-clock milliseconds measured at `at`.
		ms: u64,
		/// The instant used to measure `ms`, not when a terminal receives it.
		at: Instant,
	},
	/// Advances only when the host sets it, including during headless replay.
	Fixed(u64),
}

impl SurfaceClock {
	/// Samples milliseconds since `origin` together with the exact instant
	/// used to measure them, preserving the timebase through delayed use.
	pub fn realtime_since(origin: Instant) -> Self {
		let at = Instant::now();
		let ms = u64::try_from(at.saturating_duration_since(origin).as_millis()).unwrap_or(u64::MAX);
		Self::Realtime { ms, at }
	}

	/// Resolves the host-clock milliseconds at the current instant.
	pub fn now_ms(self) -> u64 {
		match self {
			Self::Realtime { ms, at } => {
				let elapsed = u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX);
				ms.saturating_add(elapsed)
			},
			Self::Fixed(ms) => ms,
		}
	}
}

/// The surface and status facts a window can inspect without taking a
/// background parser's screen. `S` holds its shared string fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenSummary<S> {
	/// The program named by a listening surface.
	pub app:             Option<S>,
	/// Some open surface's program listens for host events.
	pub listening:       bool,
	/// A listening surface or a visible cursor past column 0 on a drawn row.
	pub at_prompt:       bool,
	/// The active buffer has a live surface.
	pub live:            bool,
	/// That live surface is a chat (not just one kept in history).
	pub live_chat:       bool,
	/// That live surface speaks omp's dialect ([`crate::Surface::speaks_omp`]).
	pub live_omp:        bool,
	/// The handle of the live surface, if any.
	pub live_id:         Option<crate::SurfaceId>,
	/// The title `o` gave the live surface, if any.
	pub live_title:      Option<S>,
	/// Whether the live surface flows inline (inline mode, or a stand-in
	/// screen surface) and is not suspended.
	pub live_flows:      bool,
	/// The surface currently taking edits: the live surface, or the active
	/// inline surface when hibernated with no live surface.
	pub editing_id:      Option<crate::SurfaceId>,
	/// Whether the program requested paste events (`Screen::paste_events`).
	pub paste_events:    bool,
	/// Only an outline of its program's screen ([`Screen::outline`]).
	pub outline:         bool,
	/// The running command draws its frames in the cells
	/// ([`Screen::command_drew`]).
	pub drew:            bool,
	/// The newest chat, including a closed transcript, and its document epoch.
	pub chat_doc:        Option<(crate::SurfaceId, crate::surface::EpochId)>,
	/// The state and blocker of the current status record.
	pub status:          Option<(crate::status::State, Option<crate::status::Blocker>)>,
	/// The program reported status since the last prompt, rather than borrowing
	/// it from progress.
	pub status_reported: bool,
	/// The current program report's app, inherited from an ancestor when
	/// omitted.
	pub status_app:      Option<S>,
}

impl<'a> ScreenSummary<&'a str> {
	fn of(screen: &'a Screen) -> Self {
		let surfaces = screen.surfaces();
		let live = surfaces.live();
		let live_id = live.map(crate::Surface::key);
		let live_flows = live.is_some_and(|s| {
			matches!(s.mode(), crate::SurfaceMode::Inline)
				|| (s.mode() == crate::SurfaceMode::Screen && !surfaces.covers(s))
		}) && live.is_some_and(|s| !s.doc().suspended());
		let editing_id = if live_id.is_none() && surfaces.hibernated().is_some() {
			surfaces.active_inline_id()
		} else {
			live_id
		};
		let records = screen.status();
		let current = records.current();
		let status_reported = records.reported();
		let listening = surfaces.listening();
		Self {
			app: surfaces.app(),
			listening,
			at_prompt: listening || screen.cursor_on_content(),
			live: live.is_some(),
			live_chat: live.is_some_and(crate::Surface::chat),
			live_omp: live.is_some_and(crate::Surface::speaks_omp),
			live_id,
			live_title: live.and_then(crate::Surface::title),
			live_flows,
			editing_id,
			paste_events: screen.paste_events(),
			outline: screen.is_outline(),
			drew: screen.command_drew(),
			chat_doc: surfaces
				.iter()
				.rfind(|s| s.chat())
				.map(|s| (s.key(), s.doc().epoch())),
			status: current.map(|r| (r.state, r.blocker)),
			status_reported,
			status_app: current
				.filter(|_| status_reported)
				.and_then(|r| records.app(r)),
		}
	}
}

#[cfg(native)]
impl<S> ScreenSummary<S> {
	const fn with_strings<T>(
		&self,
		app: Option<T>,
		live_title: Option<T>,
		status_app: Option<T>,
	) -> ScreenSummary<T> {
		ScreenSummary {
			app,
			listening: self.listening,
			at_prompt: self.at_prompt,
			live: self.live,
			live_chat: self.live_chat,
			live_omp: self.live_omp,
			live_id: self.live_id,
			live_title,
			live_flows: self.live_flows,
			editing_id: self.editing_id,
			paste_events: self.paste_events,
			outline: self.outline,
			drew: self.drew,
			chat_doc: self.chat_doc,
			status: self.status,
			status_reported: self.status_reported,
			status_app,
		}
	}
}

#[cfg(native)]
impl ScreenSummary<Arc<str>> {
	fn borrowed(&self) -> ScreenSummary<&str> {
		self.with_strings(self.app.as_deref(), self.live_title.as_deref(), self.status_app.as_deref())
	}
}

/// A program on a pseudoterminal, parsed into a [`Screen`].
///
/// Output is read on a background thread into a queue; the UI calls
/// [`Terminal::pump`] (after `wake`) to parse it on its own thread, or a
/// remote terminal parses it on a burst worker between the UI's turns
/// ([`Terminal::parse_in_background`]). Dropping a local terminal kills the
/// program; dropping a remote one only detaches.
pub struct Terminal {
	/// The program: a local child or a remote link.
	backend:         Backend,
	/// The screen model and any mirror output it has yet to parse.
	state:           parse::Lease,
	/// The program's exit code once known.
	status:          Option<i32>,
	/// The cell the pointer was last in, so mouse motion is only reported when
	/// the cell changes (except in the SGR-pixel encoding).
	last_mouse_cell: Option<(u16, u16)>,
	/// The button currently held, filled into a motion that carries none.
	held_button:     Option<MouseButton>,
	/// The last focus state reported by the embedder; focus events are only
	/// sent on a real transition.
	focus:           Option<bool>,
	/// The held synchronized update ([`Screen::held_frame`]) and when the
	/// pump first saw it, for [`SYNC_TIMEOUT`].
	held_update:     Option<(u64, Instant)>,
	/// When the screen predicted the next prompt's bar (an Enter on an empty
	/// prompt) and still waits for that prompt.
	predicted_at:    Option<Instant>,
	/// When a command lens's native view may show the output that arrived
	/// within its last tick ([`Screen::lens_wait`]).
	lens_at:         Option<Instant>,
	/// The screen took a size the program has not been told yet
	/// ([`Terminal::reflow_pixels`]).
	untold:          bool,
	/// The question `kitten ssh`'s askpass waits on, asked on the screen:
	/// typed input answers it instead of reaching the program.
	#[cfg(unix)]
	asking:          Option<crate::kitten::Ask>,
	/// Input typed for the shell's first prompt, oldest first, held back
	/// until that prompt takes input ([`Terminal::expect_prompt`]).
	held:            Option<Vec<Held>>,
	/// A host transferring earlier work to a newly resumed program.
	deferred:        Option<Box<dyn DeferredInput>>,
	/// Its program started with Tern's shell integration
	/// ([`Terminal::integrated`]).
	integrated:      bool,
}

/// Input held back for a shell's first prompt ([`Terminal::expect_prompt`]).
enum Held {
	/// Typed bytes.
	Keys(Vec<u8>),
	/// A paste ([`Terminal::paste`]): its text and the clipboard's other
	/// flavors.
	Paste(String, Vec<(String, Vec<u8>)>),
}

impl std::fmt::Debug for Terminal {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Terminal")
			.field("screen", self.screen())
			.field("status", &self.status)
			.finish_non_exhaustive()
	}
}

impl Terminal {
	/// Spawns the user's login shell in `cwd` at `cols`×`rows`
	/// (`$SHELL -l`, else `/bin/zsh` or `/bin/sh`; `%COMSPEC%` or `cmd.exe` on
	/// Windows), like kitty's default child. `wake` runs on the reader thread
	/// when output arrives (once until a [`Terminal::pump`] takes it) and
	/// when the program's output ends (on Windows when the program exits),
	/// and on the scrollback packer's when it is through with pages a pump or
	/// resize left packing, which the next pump collects.
	///
	/// # Errors
	/// When the pseudoterminal, the shell or the reader thread cannot start.
	#[cfg(native)]
	pub fn spawn(cwd: &Path, cols: u16, rows: u16, wake: Wake) -> Result<Self, TermError> {
		let (program, args) = shell();
		Self::spawn_with(SpawnOptions::new(&program, &args, cwd, cols, rows), wake)
	}

	/// Spawns `program` with `args` like [`Terminal::spawn`] does the shell.
	///
	/// # Errors
	/// When the pseudoterminal, the program or the reader thread cannot start.
	#[cfg(native)]
	pub fn spawn_command(
		program: &str,
		args: &[&str],
		cwd: &Path,
		cols: u16,
		rows: u16,
		wake: Wake,
	) -> Result<Self, TermError> {
		Self::spawn_with(SpawnOptions::new(program, args, cwd, cols, rows), wake)
	}

	/// Spawns a program with full control over its settings, the environment
	/// and shell integration.
	///
	/// The child gets kitty's environment: `TERM=xterm-kitty` with `TERMINFO`
	/// pointing at the generated entry (`TERM=xterm-256color` when the entry
	/// could not be written), `COLORTERM=truecolor`, a fresh
	/// `KITTY_WINDOW_ID`, this process's `KITTY_PID`, `PWD` for the working
	/// directory, and `LANG` when nothing else selects a locale. Supported
	/// shells (`zsh`, `bash`, `fish`, `pwsh` and `powershell`) are pointed at
	/// the integration scripts according to `shell_integration`.
	///
	/// # Errors
	/// When the pseudoterminal, the program or the reader thread cannot start.
	#[cfg(native)]
	pub fn spawn_with(options: SpawnOptions<'_>, wake: Wake) -> Result<Self, TermError> {
		Self::open(options, wake)
	}

	/// The pseudoterminal's controlling side's file descriptor, which a
	/// process handing its programs over keeps open across `exec`
	/// ([`Terminal::adopt`]); `None` for remote terminals.
	#[cfg(unix)]
	#[must_use]
	pub fn pty_fd(&self) -> Option<std::os::fd::RawFd> {
		match &self.backend {
			Backend::Pty(local) => Some(local.fd()),
			Backend::Remote { .. } => None,
		}
	}

	/// Stops reading the program's output and waits for a reader thread:
	/// everything it read is queued for [`Terminal::pump`], and what the
	/// program writes from now on stays in the pseudoterminal (for
	/// [`Terminal::resume_reading`], or a process that adopts it after
	/// `exec`). Nothing for remote terminals.
	#[cfg(unix)]
	pub fn stop_reading(&mut self) {
		if let Backend::Pty(local) = &self.backend {
			local.stop_reading();
		}
	}

	/// Reads the program's output again after [`Terminal::stop_reading`].
	///
	/// # Errors
	/// When nothing can watch for its output.
	#[cfg(unix)]
	pub fn resume_reading(&mut self) -> Result<(), TermError> {
		if let Backend::Pty(local) = &self.backend {
			local.resume_reading()?;
		}
		Ok(())
	}

	/// Whether the program's output ended: the pseudoterminal closed (every
	/// process holding it is gone) and the reader stopped; what it read is
	/// queued still. Never for remote terminals, nor on Windows, where the
	/// pseudoconsole stays open until the terminal drops.
	#[must_use]
	#[cfg_attr(
		wasm,
		expect(clippy::missing_const_for_fn, reason = "no local pseudoterminal on the web")
	)]
	pub fn output_closed(&self) -> bool {
		match &self.backend {
			#[cfg(native)]
			Backend::Pty(local) => local.out().closed(),
			Backend::Remote { .. } => false,
		}
	}

	/// Opens the pseudoterminal and starts the program, whose output, read
	/// in the background, runs `wake` when it arrives or the pseudoterminal
	/// closes, and again when an exit becomes reportable after the output ends.
	#[cfg(native)]
	fn open(options: SpawnOptions<'_>, wake: Wake) -> Result<Self, TermError> {
		let SpawnOptions {
			program,
			args,
			launcher,
			cwd,
			cols,
			rows,
			config,
			shell_integration,
			base_env,
			env: extra,
			resume,
		} = options;
		let (cols, rows) = (cols.max(1), rows.max(1));
		let mut args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
		let mut env = Env::new(base_env);
		child_env(&mut env, cwd, &shell_integration, config.term_program.as_ref());
		env.overlay(extra);
		#[cfg(windows)]
		shell::share_identity_with_wsl(&mut env);
		// Never allow callers or inherited environments to supply the token;
		// generate a fresh random one only when armed and non-elevated.
		env.remove(&[crate::resume::TOKEN_ENV]);
		let resume_token = (resume && !stencil_os::user::is_elevated())
			.then(crate::resume::Token::generate)
			.flatten();
		if let Some(token) = &resume_token {
			env.set(crate::resume::TOKEN_ENV, token.as_str());
		}
		let integrated =
			shell_dir().is_some_and(|dir| shell::inject(program, &mut args, &mut env, dir));
		let (program, args) = match launcher.split_first() {
			Some((first, rest)) => {
				let line = rest.iter().map(|arg| (*arg).to_owned());
				(*first, line.chain([program.to_owned()]).chain(args).collect())
			},
			None => (program, args),
		};
		let spawn = Spawn { program, args: &args, cwd, env: env.entries(), cols, rows };
		let local = Local::spawn(&spawn, wake)?;
		let mut screen = Screen::with_config(cols, rows, config);
		#[cfg(windows)]
		screen.set_behind_conpty();
		if let Some(token) = resume_token {
			screen.set_resume_token(token);
		}
		// A preset's bars are Tern's to draw, in its style.
		if let ShellIntegration::NativePrompt(style) = shell_integration {
			screen.set_prompt_config(crate::PromptConfig { style, ..crate::PromptConfig::default() });
		}
		Ok(Self {
			backend: Backend::Pty(local),
			state: parse::Lease::new(screen),
			status: None,
			last_mouse_cell: None,
			held_button: None,
			focus: None,
			held_update: None,
			predicted_at: None,
			lens_at: None,
			untold: false,
			#[cfg(unix)]
			asking: None,
			held: None,
			deferred: None,
			integrated,
		})
	}

	/// Whether its program started with Tern's shell integration, which
	/// marks its prompts (`OSC 133`). False for a shell Tern has none for
	/// (`sh`, `dash`, `ksh`), with the integration off, and for an adopted or
	/// remote program, whose start it did not see.
	#[must_use]
	pub const fn integrated(&self) -> bool {
		self.integrated
	}

	/// A terminal for a program already running on a pseudoterminal this
	/// process holds: `master` its controlling side, `pid` the program, a
	/// child of this process (a session daemon that replaced its image
	/// with `exec` keeps both) or of another that passed `master` over (a
	/// session daemon handing its programs to a new process; such a
	/// program's exit status is not told, and it exits with 0), `screen`
	/// what it showed so far ([`Screen::restore`]) and `status` its exit
	/// status when it already exited. Its output is read on as
	/// [`Terminal::spawn_with`]'s is, running `wake`; `master` is closed on
	/// `exec` again.
	///
	/// # Errors
	/// When `master` is not an open descriptor, or nothing can watch for
	/// its output.
	#[cfg(unix)]
	pub fn adopt(
		master: std::os::fd::OwnedFd,
		pid: u32,
		status: Option<i32>,
		screen: Screen,
		wake: Wake,
	) -> Result<Self, TermError> {
		let local = Local::adopt(master, pid, status, wake)?;
		Ok(Self {
			backend: Backend::Pty(local),
			state: parse::Lease::new(screen),
			status,
			last_mouse_cell: None,
			held_button: None,
			focus: None,
			held_update: None,
			predicted_at: None,
			lens_at: None,
			untold: false,
			asking: None,
			held: None,
			deferred: None,
			integrated: false,
		})
	}

	/// A terminal mirroring a program that runs elsewhere: `screen` is its
	/// state so far (see [`Screen::restore`]), `inbox` receives its output
	/// and `link` carries input, sizes and the exit status. The far end
	/// answers the program's queries, so answers this screen composes are
	/// dropped.
	#[must_use]
	pub fn remote(mut screen: Screen, link: impl Into<Box<dyn Link>>, inbox: &Inbox) -> Self {
		let link = link.into();
		drop(screen.take_replies());
		drop(screen.take_read_answers());
		screen.set_surface_answers_apart(link.answers_surfaces());
		Self {
			backend:             Backend::Remote { link, inbox: inbox.clone() },
			state:               parse::Lease::new(screen),
			status:              None,
			last_mouse_cell:     None,
			held_button:         None,
			focus:               None,
			held_update:         None,
			predicted_at:        None,
			lens_at:             None,
			untold:              false,
			#[cfg(unix)]
			asking:              None,
			held:                None,
			deferred:            None,
			integrated:          false,
		}
	}

	/// Takes the program for a shell about to draw its first prompt, on a
	/// screen showing nothing yet: input typed before that prompt takes it
	/// is held back, and the screen draws the prompt it predicts on the
	/// cursor's row with that input in it (a preset native prompt's bar
	/// included), until the shell's input starts (`OSC 133;B`) and gets what
	/// was held. Sent sooner, it would reach a pseudoterminal that still
	/// echoes input itself, above where the prompt goes (zsh marks such a
	/// partial line with an inverse `%` and starts its prompt below it).
	/// Output that rules the prompt out there (a command starts, text on or
	/// below the cursor's row, the cursor off a row's start, the alternate
	/// screen) sends what was held at once, as does a startup file asking a
	/// question. ^C
	/// discards what was typed, as at a prompt; with nothing typed it reaches
	/// the program, interrupting a startup that hangs. Nothing happens on a
	/// screen that shows anything from the cursor on, or a prompt.
	pub fn expect_prompt(&mut self) {
		if self.held.is_none() && self.state.screen_mut().expect_prompt() {
			self.held = Some(Vec::new());
		}
	}

	/// Holds `bytes`, typed for the shell's first prompt, until that prompt
	/// takes input ([`Self::expect_prompt`]); false when they go now.
	fn hold(&mut self, bytes: &[u8]) -> bool {
		let Some(held) = &mut self.held else {
			return false;
		};
		if bytes == b"\x03" {
			if held.is_empty() {
				return false;
			}
			held.clear();
			self.state.screen_mut().ahead_discard();
			return true;
		}
		match held.last_mut() {
			Some(Held::Keys(keys)) => keys.extend_from_slice(bytes),
			_ => held.push(Held::Keys(bytes.to_vec())),
		}
		let screen = self.state.screen_mut();
		screen.ahead_type(bytes);
		screen.prompt_bar_keys(bytes);
		true
	}

	/// Output was parsed: sends the input held for the shell's first prompt
	/// once the screen no longer waits for that prompt to take it (its
	/// input started, or output ruled it out).
	fn release_held(&mut self) {
		if self.state.screen_mut().ahead_output() {
			return;
		}
		for input in self.held.take().unwrap_or_default() {
			match input {
				Held::Keys(bytes) => self.send(&bytes),
				Held::Paste(text, flavors) => self.paste(&text, flavors),
			}
		}
	}

	/// Whether the program runs elsewhere ([`Terminal::remote`]).
	#[must_use]
	pub const fn is_remote(&self) -> bool {
		matches!(self.backend, Backend::Remote { .. })
	}

	/// Whether a remote program's link is lost and holds what is written to
	/// it until it is back ([`Link::holds_input`]): a surface's clicks made
	/// now act on a frame the program may no longer show.
	#[must_use]
	pub fn input_held(&self) -> bool {
		matches!(&self.backend, Backend::Remote { link, .. } if link.holds_input())
	}

	/// Whether the far end tells the program's surfaces its size
	/// ([`Link::sizes_surfaces`]): this window then leaves the `resize`
	/// events to it.
	#[must_use]
	pub fn far_end_sizes_surfaces(&self) -> bool {
		matches!(&self.backend, Backend::Remote { link, .. } if link.sizes_surfaces())
	}

	/// Who tells the program's live surface whether anyone sees its pane
	/// ([`Link::sight`]); a local program's window alone shows it.
	#[must_use]
	pub fn sight(&self) -> Sight {
		match &self.backend {
			Backend::Remote { link, .. } => link.sight(),
			#[cfg(native)]
			Backend::Pty(_) => Sight::Window,
		}
	}

	/// Says whether this window reads the program's checkout and shows it
	/// itself (TSP `checkout`) to the far end, when it decides what the
	/// program hears of it ([`Link::tell_checkout`]). False for a local
	/// program or a link that leaves it to the window, which then tells the
	/// program's live surface itself.
	pub fn tell_checkout(&mut self, shown: bool) -> bool {
		match &mut self.backend {
			Backend::Remote { link, .. } => link.tell_checkout(shown),
			#[cfg(native)]
			Backend::Pty(_) => false,
		}
	}

	/// [`Terminal::pump`], also appending the output it parsed to `tee`
	/// (for mirroring the program to other screens) in the forms it asks
	/// for: raw, without TSP `b` messages for mirrors that receive the blobs
	/// on the side ([`Screen::take_relayed_blobs`]), and also without the
	/// direct kitty graphics uploads whose images they receive on the side
	/// ([`Screen::take_relayed_images`]).
	pub fn pump_tee(&mut self, tee: &mut Tee) -> bool {
		self.pump_inner(Some(tee))
	}

	/// Parses queued output into the screen and writes the screen's answers
	/// back to the program; true when the UI has something new to draw.
	///
	/// While the program holds a synchronized update (kitty mode 2026) the
	/// UI draws the screen as the update began ([`Screen::shown`]): the
	/// function returns true when an update began, whose frame is new, and
	/// false while that update holds, until it ends or [`SYNC_TIMEOUT`]
	/// passes, after which the mode is cleared (as kitty's timer does) and
	/// true is returned. Call it on every wake; the timeout is checked on each
	/// call.
	pub fn pump(&mut self) -> bool {
		self.pump_inner(None)
	}

	/// Whether output a [`Terminal::pump`] left past its parse budget is
	/// waiting, or a terminal parsing in the background has output to parse
	/// still or parsed output no pump took yet (the events it raised wait in
	/// the screen): the host should pump again soon, whether or not it draws.
	#[must_use]
	pub fn backlogged(&self) -> bool {
		self.state.backlogged()
	}

	/// Parses this remote terminal's output on a background worker,
	/// instead of in [`Terminal::pump`], which then only reports what was
	/// parsed: a program flooding output no longer holds up the thread that
	/// owns the terminal.
	///
	/// The worker parses between the owner's turns: the owner's first
	/// access to the terminal locks the screen until it ends its turn with
	/// [`Terminal::release`], and an access while the worker parses
	/// waits for the chunk in hand. `wake` wakes the owner when the worker
	/// starts on output and when the burst ends; in between
	/// [`Terminal::backlogged`] holds, so the owner pumps every frame.
	/// A quiet pane retains no thread. If the OS cannot start a worker,
	/// pushes wake the owner to parse in its pump instead. Nothing for a
	/// local terminal, nor a second time.
	#[cfg(native)]
	pub fn parse_in_background(&mut self, wake: Wake) {
		if let Backend::Remote { inbox, .. } = &self.backend {
			self.state.parse_in_background(inbox, wake);
		}
	}

	/// Takes this turn's screen lease without waiting for a background
	/// parser. On `false`, leave the terminal for a subsequent poll: it
	/// stays [`Self::backlogged`] and the worker yields after its current
	/// chunk until the owner takes the screen and calls [`Self::release`].
	/// A direct [`Self::screen`] read still waits for the current chunk.
	#[cfg(native)]
	#[must_use]
	pub fn try_acquire(&mut self) -> bool {
		self.state.try_acquire()
	}

	/// Ends the owner's turn: the screen goes back to the worker
	/// parsing in the background ([`Terminal::parse_in_background`]) until
	/// the owner's next access. Nothing for a terminal parsed on its owner's
	/// thread.
	pub fn release(&mut self) {
		self.state.release();
	}

	/// Whether more of the program's output is on its way to the next
	/// [`Terminal::pump`]: what was parsed stopped inside an escape sequence
	/// or a character (a kitty image split across batches), or more is
	/// queued, or read into a batch the reader thread is still gathering,
	/// which wakes the host when it is queued. Work only the end of a burst
	/// needs (asking [`Terminal::password_input`] after the prompt a program
	/// prints last, which never ends mid-sequence) can wait while it holds;
	/// a program that stops mid-sequence for good is left to the host's
	/// periodic checks. Never for a remote terminal.
	#[must_use]
	#[cfg_attr(
		wasm,
		expect(clippy::missing_const_for_fn, reason = "no local pseudoterminal on the web")
	)]
	pub fn output_pending(&self) -> bool {
		match &self.backend {
			#[cfg(native)]
			Backend::Pty(local) => self.screen().mid_sequence() || local.out().pending(),
			Backend::Remote { .. } => false,
		}
	}

	/// When the held synchronized update times out, a predicted prompt's
	/// bar does ([`Screen::prompt_bar_predicted`]), or a command lens's
	/// native view may catch up with output that then paused (a prompt
	/// waiting for input), so the host can wake and call [`Terminal::pump`]
	/// then; None when nothing waits.
	#[must_use]
	pub fn sync_deadline(&self) -> Option<Instant> {
		let sync = self.held_update.map(|(_, start)| start + SYNC_TIMEOUT);
		let predicted = self.predicted_at.map(|at| at + PREDICTION_TIMEOUT);
		sync.into_iter().chain(predicted).chain(self.lens_at).min()
	}

	/// [`Terminal::pump`], copying the parsed output to `tee` when given.
	///
	/// Every update is timed on its own: one that ends and the next that
	/// begins in the same batch leave the frame between them frozen to draw,
	/// so back-to-back updates still show the frames they complete.
	fn pump_inner(&mut self, tee: Option<&mut Tee>) -> bool {
		let mut changed = match &mut self.backend {
			#[cfg(native)]
			Backend::Pty(local) => {
				let bytes = local.take_output();
				let n = bytes.len();
				if n != 0 {
					let _span = tracing::trace_span!("pty_parse", bytes = n).entered();
					parse::feed(self.state.screen_mut(), crate::parser::Feed::Owned(bytes), tee);
					bytes.clear();
					// An owned parser/tee buffer can be much larger than the
					// queue's normal high-water mark. Don't circulate it forever.
					if bytes.capacity() > 2 * reader::QUEUE_CAP {
						bytes.clear();
						bytes.shrink_to_fit();
					}
				}
				n != 0
			},
			Backend::Remote { inbox, .. } => {
				let unread = self.state.screen_mut().take_unread_blobs();
				if !unread.is_empty() {
					inbox.enqueue(Output::Unread(unread));
				}
				self.state.pump(inbox, tee)
			},
		};
		let missing = self.state.screen_mut().take_missing_blobs();
		if !missing.is_empty()
			&& let Backend::Remote { link, .. } = &mut self.backend
		{
			link.want_blobs(missing);
		}
		self.flush_replies();
		self.answer_kittens();
		if changed {
			self.release_held();
		}
		self.poll_history();
		// A lens view the tick held back shows though no more output comes.
		changed |= self.state.lens_fed();
		self.lens_at = self
			.screen()
			.lens_wait()
			.map(|ms| Instant::now() + Duration::from_millis(ms));
		// A predicted prompt that doesn't come in time isn't coming: the bar
		// it superseded is live again.
		if self.screen().prompt_bar_predicted() {
			let now = Instant::now();
			match self.predicted_at {
				Some(at) if now.duration_since(at) >= PREDICTION_TIMEOUT => {
					self.state.screen_mut().cancel_prompt_bar_prediction();
					self.predicted_at = None;
					changed = true;
				},
				Some(_) => {},
				None => self.predicted_at = Some(now),
			}
		} else {
			self.predicted_at = None;
		}
		match self.screen().held_frame() {
			Some(frame) => {
				let now = Instant::now();
				match self.held_update {
					Some((seen, start)) if seen == frame => {
						if now.duration_since(start) < SYNC_TIMEOUT {
							return false;
						}
						self.state.screen_mut().clear_synchronized();
						self.held_update = None;
						changed = true;
					},
					// An update began: the frame it froze is new.
					_ => self.held_update = Some((frame, now)),
				}
			},
			None => self.held_update = None,
		}
		changed
	}

	/// Collects what packing the scrollback left behind, unless more output
	/// is on its way and with it another pump: after a program's last output,
	/// or a resize it ignores, nothing else would. Jobs still running by then
	/// wake the host for one more pump.
	fn poll_history(&mut self) {
		match &self.backend {
			#[cfg(native)]
			Backend::Pty(local) => {
				let out = local.out();
				if !out.pending() {
					self.state.screen_mut().poll_history(out.waker());
				}
			},
			Backend::Remote { .. } => {
				if !self.state.backlogged() {
					self.state.poll_history();
				}
			},
		}
	}

	/// Whether user actions currently belong to a handover queue.
	#[must_use]
	pub const fn deferring_input(&self) -> bool {
		self.deferred.is_some()
	}

	/// Routes user writes and pastes to `input` until the host clears it for
	/// replay.
	pub fn defer_input(&mut self, input: Option<Box<dyn DeferredInput>>) {
		self.deferred = input;
	}

	/// Writes raw input and returns the viewport to the live screen. Writes to
	/// an exited program are dropped, and so are host TSP events for a
	/// surface the program has closed since the writer saw it
	/// ([`Screen::heard_surface_input`]). While the terminal asks a question
	/// for `kitten ssh` (a password, say), input answers it instead of
	/// reaching the program.
	pub fn write(&mut self, bytes: &[u8]) {
		self.state.screen_mut().scroll_display(i32::MIN);
		if let Some(input) = &mut self.deferred {
			input.write(bytes);
			return;
		}
		#[cfg(unix)]
		if self.answer_question(bytes) {
			return;
		}
		if self.hold(bytes) {
			return;
		}
		let bytes = self.state.screen().heard_surface_input(bytes);
		// An Enter on an empty native prompt shows the next prompt's bar as
		// soon as the shell accepts it.
		self.state.screen_mut().prompt_bar_keys(&bytes);
		self.send(&bytes);
	}

	/// Pastes `text` into the program from the clipboard, with the
	/// clipboard's other `flavors` (MIME type, bytes: `image/png`,
	/// `text/uri-list`) for a program that reads pastes itself.
	///
	/// With mode 5522 ("paste events") on, the text is *not* sent: the program
	/// is told the paste holds `text/plain` (when there is text, or nothing
	/// else) and the `flavors`, and reads one with an OSC 5522 request
	/// carrying a fresh one-time password, which the screen answers itself.
	/// Without the mode, the text goes to the program directly — bracketed
	/// with `ESC [ 200 ~` … `ESC [ 201 ~` when it enabled mode 2004 — and
	/// the flavors are dropped. A remote terminal hands the paste to the far
	/// end ([`Link::paste`]).
	pub fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		if let Some(input) = &mut self.deferred {
			self.state.screen_mut().scroll_display(i32::MIN);
			input.paste(text, flavors);
			return;
		}
		self.state.screen_mut().prompt_bar_keys(b"");
		// Pasted for the first prompt: pasted into it once it takes input,
		// bracketed as it asks then.
		if let Some(held) = &mut self.held {
			held.push(Held::Paste(text.to_owned(), flavors));
			let screen = self.state.screen_mut();
			screen.scroll_display(i32::MIN);
			screen.ahead_type(text.as_bytes());
			return;
		}
		#[cfg_attr(
			wasm,
			expect(irrefutable_let_patterns, reason = "every terminal is remote on the web")
		)]
		if let Backend::Remote { link, .. } = &mut self.backend {
			self.state.screen_mut().scroll_display(i32::MIN);
			link.paste(text, flavors);
			return;
		}
		// A pasted password answers the question as it was pasted.
		#[cfg(unix)]
		if self.asking.is_some() {
			self.write(text.as_bytes());
			return;
		}
		if self.screen().paste_events() {
			let data = paste_data(text, flavors);
			let password = one_time_password();
			for packet in
				self
					.state
					.screen_mut()
					.paste_event(crate::ClipboardTarget::Clipboard, data, &password)
			{
				self.send(&packet);
			}
			return;
		}
		// Not through `write`: the user's text is no host event to drop, and
		// what is left around one could close the bracket early.
		let bytes = crate::encode_paste(text, self.screen().bracketed_paste());
		let screen = self.state.screen_mut();
		screen.scroll_display(i32::MIN);
		screen.prompt_bar_keys(&bytes);
		self.send(&bytes);
	}

	/// Encodes `event` with the program's current keyboard flags and
	/// application-cursor mode and writes it; false when the event sends
	/// nothing.
	///
	/// With mode 19997 (`HANDLE_TERMIOS_SIGNALS`) set, a one-byte key that the
	/// pseudoterminal's line discipline would turn into a signal (`^C`, `^\`,
	/// `^Z`) signals the foreground process group instead of being written, as
	/// kitty does.
	#[must_use]
	pub fn key(&mut self, event: &KeyEvent<'_>) -> bool {
		// Pushed kitty flags win over modifyOtherKeys, as in kitty and foot.
		let flags = self.screen().key_flags();
		let other = if flags == 0 {
			crate::encode_other_key(event, self.screen().modify_other_keys())
		} else {
			None
		};
		let bytes =
			other.unwrap_or_else(|| crate::encode_key(event, flags, self.screen().app_cursor()));
		if bytes.is_empty() {
			return false;
		}
		// ^C at a question asked on the screen ends the question first.
		#[cfg(unix)]
		let asking = self.asking.is_some();
		#[cfg(not(unix))]
		let asking = false;
		if bytes.len() == 1
			&& !asking
			&& self.deferred.is_none()
			&& self.screen().termios_signals()
			&& self.signal_for_key(bytes[0])
		{
			return true;
		}
		// A key coming up, a bare modifier or a lock types nothing: the view
		// stays where it was scrolled to, and a question on the screen, or
		// input held for a program to start, never hears of them.
		if event.action == crate::KeyAction::Release || event.key.is_silent() {
			if let Some(input) = &mut self.deferred {
				input.write(&bytes);
				return true;
			}
			if asking || self.held.is_some() {
				return false;
			}
			self.send(&bytes);
			return true;
		}
		self.write(&bytes);
		true
	}

	/// Types `key` with `mods` as a press (`tern send BLOCK keys`, Carly's
	/// keys), encoded like [`Self::key`]; a character key carries its text
	/// unless a modifier other than Shift turns it into a shortcut. No key is
	/// down, so a program that hears releases is told it came up at once.
	/// False when it sends nothing.
	pub fn press(&mut self, key: Key, mods: Mods) -> bool {
		let shift = mods.contains(Mods::SHIFT);
		let plain = mods
			.without(Mods::SHIFT | Mods::CAPS_LOCK | Mods::NUM_LOCK)
			.is_empty();
		let (text, shifted_key) = match key {
			Key::Char(ch) if shift => {
				let upper = ch.to_uppercase().next().unwrap_or(ch);
				(
					if plain {
						upper.to_string()
					} else {
						String::new()
					},
					Some(upper),
				)
			},
			Key::Char(ch) if plain => (ch.to_string(), None),
			_ => (String::new(), None),
		};
		let event = KeyEvent {
			key,
			mods,
			action: KeyAction::Press,
			shifted_key,
			base_layout_key: None,
			text: &text,
		};
		if !self.key(&event) {
			return false;
		}
		let _ = self.key(&KeyEvent { action: KeyAction::Release, text: "", ..event });
		true
	}

	/// Reports `event` to the program if its mouse modes ask for it, and says
	/// whether the program consumed it.
	///
	/// `false` means the program is not tracking this event — tracking is off,
	/// the event kind is not requested, the pointer is still in the same cell
	/// during motion, or the encoding cannot express the coordinate — so the
	/// embedder may use it for its own selection.
	pub fn mouse(&mut self, event: &MouseEvent) -> bool {
		let tracking = self.screen().mouse_tracking();
		let encoding = self.screen().mouse_encoding();
		let changed = self.last_mouse_cell != Some((event.col, event.row));
		self.last_mouse_cell = Some((event.col, event.row));
		self.update_held_button(event);
		if tracking == crate::mouse::MouseTracking::Off {
			return false;
		}
		let mut event = *event;
		if event.action == crate::MouseAction::Motion && event.button.is_none() {
			event.button = self.held_button;
		}
		if event.action == crate::MouseAction::Motion
			&& encoding != crate::mouse::MouseEncoding::SgrPixel
			&& !changed
		{
			return false;
		}
		match crate::mouse::encode_mouse(&event, tracking, encoding) {
			Some(bytes) => {
				self.write(&bytes);
				true
			},
			None => false,
		}
	}

	/// Reports that the pointer left the text area at pixel position `x`,`y`.
	///
	/// Only the SGR-pixel encoding (mode 1016) has a leave report; this writes
	/// nothing in any other encoding. Returns whether a report was written.
	#[must_use]
	pub fn mouse_leave(&mut self, mods: crate::Mods, x: u32, y: u32) -> bool {
		match crate::mouse::encode_mouse_leave(mods, x, y, self.screen().mouse_encoding()) {
			Some(bytes) => {
				self.write(&bytes);
				true
			},
			None => false,
		}
	}

	/// Enables or disables local-navigation mode on a frozen/hibernated mirror.
	pub fn set_local_navigation(&mut self, on: bool) {
		self.state.screen_mut().set_local_navigation(on);
	}

	/// Reports a focus transition to the program, when it asked for them
	/// (mode 1004). Only a real change of state sends anything; returns whether
	/// a report was written. A report is not typing: the view stays where it
	/// was scrolled to (Windows' `ConPTY` asks for them in every pane).
	#[must_use]
	pub fn focus(&mut self, focused: bool) -> bool {
		if self.focus == Some(focused) {
			return false;
		}
		self.focus = Some(focused);
		if !self.screen().focus_events() {
			return false;
		}
		self.send(crate::mouse::encode_focus(focused));
		true
	}

	/// Whether the program last heard, or would have, that it has the focus
	/// ([`Self::focus`]).
	#[must_use]
	pub const fn focused(&self) -> bool {
		matches!(self.focus, Some(true))
	}

	/// Reports the window's visibility to the program when it asked for
	/// visibility reports (mode 2033); a repeat of the current state sends
	/// nothing. While hidden, nothing draws its TSP surfaces, so their frames
	/// are acknowledged as they apply instead ([`Screen::surface_rendered`]).
	pub fn set_visible(&mut self, visible: bool) {
		self.state.screen_mut().set_visibility(visible);
		self.flush_replies();
	}

	/// Takes the events the program raised for the embedder (bell, …), oldest
	/// first.
	pub fn events(&mut self) -> Vec<Event> {
		self.state.screen_mut().take_events()
	}

	/// Clears the screen and scrollback and has the program redraw (^L), as
	/// a terminal's Clear command does. The clear is queued as program
	/// output, after what the program wrote so far, so the next pump applies
	/// it and [`Terminal::pump_tee`] passes it on to every mirror. A remote
	/// terminal asks the far end instead ([`Link::clear`]).
	pub fn clear(&mut self) {
		match &mut self.backend {
			Backend::Remote { link, .. } => {
				link.clear();
				self.state.screen_mut().scroll_display(i32::MIN);
			},
			#[cfg(native)]
			Backend::Pty(local) => {
				local.out().inject(CLEAR);
				self.write(b"\x0c");
			},
		}
	}

	/// Runs one embedder answer to a program request — clipboard data,
	/// permission, notification activation — and flushes the screen's answers
	/// to the program immediately.
	pub fn respond(&mut self, f: impl FnOnce(&mut Screen)) {
		f(self.state.screen_mut());
		self.flush_replies();
	}

	/// Resizes the pseudoterminal (the program gets `SIGWINCH`) and the
	/// screen. The pixel size reported to the pty keeps the last cell size set
	/// with [`Terminal::resize_pixels`].
	pub fn resize(&mut self, cols: u16, rows: u16) {
		let (cols, rows) = (cols.max(1), rows.max(1));
		if !self.untold && (cols, rows) == (self.screen().cols(), self.screen().rows()) {
			return;
		}
		self.apply_resize(cols, rows);
	}

	/// Resizes the screen to `cols`×`rows` cells of `cell` pixels, telling the
	/// pseudoterminal both the cell count and the pixel size, as kitty's
	/// window does.
	pub fn resize_pixels(&mut self, cols: u16, rows: u16, cell: CellSize) {
		let (cols, rows) = (cols.max(1), rows.max(1));
		let screen = self.state.screen_mut();
		let cell_changed = screen.cell_size() != cell;
		screen.set_cell_size(cell);
		if !cell_changed && !self.untold && (cols, rows) == (screen.cols(), screen.rows()) {
			return;
		}
		self.apply_resize(cols, rows);
	}

	/// Resizes the screen as [`Terminal::resize_pixels`] does but leaves the
	/// program at its size until the next `resize_pixels` tells it: for a
	/// view resizing frame by frame over a shell that redraws its prompt on
	/// every size it hears of ([`Screen::redraws_prompt`]).
	pub fn reflow_pixels(&mut self, cols: u16, rows: u16, cell: CellSize) {
		let (cols, rows) = (cols.max(1), rows.max(1));
		let screen = self.state.screen_mut();
		let cell_changed = screen.cell_size() != cell;
		screen.set_cell_size(cell);
		if !cell_changed && (cols, rows) == (screen.cols(), screen.rows()) {
			return;
		}
		screen.resize(cols, rows);
		self.untold = true;
	}

	/// Resizes the screen to `cols`×`rows` cells of `cell` pixels, telling the
	/// pseudoterminal whether `tell`.
	/// Resizes the screen interactively during a drag, keeping older cold
	/// scrollback packed until [`Terminal::settle_reflow`], and notifies the
	/// pseudoterminal when `tell` is true.
	pub fn resize_interactive(&mut self, cols: u16, rows: u16, cell: CellSize, tell: bool) {
		let (cols, rows) = (cols.max(1), rows.max(1));
		let screen = self.state.screen_mut();
		let cell_changed = screen.cell_size() != cell;
		screen.set_cell_size(cell);
		if !cell_changed && (!tell || !self.untold) && (cols, rows) == (screen.cols(), screen.rows())
		{
			return;
		}
		let refits = refits(screen, cols, rows);
		screen.resize_interactive(cols, rows);
		if tell {
			self.untold = false;
			let (width, height) = screen.text_area_px();
			let pixels =
				(u16::try_from(width).unwrap_or(u16::MAX), u16::try_from(height).unwrap_or(u16::MAX));
			match &mut self.backend {
				#[cfg(native)]
				Backend::Pty(local) => local.resize(cols, rows, pixels.0, pixels.1),
				Backend::Remote { link, .. } => {
					if refits {
						link.refitted();
					}
					link.resize(cols, rows, pixels.0, pixels.1);
				},
			}
			self.respond(Screen::send_inband_resize);
		} else {
			self.untold = true;
		}
	}

	/// Whether older cold scrollback pages await rewrapping at the current
	/// width ([`Terminal::resize_interactive`]).
	#[must_use]
	pub fn has_deferred_reflow(&self) -> bool {
		self.state.screen().has_deferred_reflow()
	}

	/// Rewraps any deferred cold scrollback pages at the current width.
	pub fn settle_reflow(&mut self) {
		self.state.screen_mut().settle_reflow();
		self.poll_history();
	}

	/// Whether the screen has a size the program has not been told
	/// ([`Terminal::reflow_pixels`]).
	#[must_use]
	pub const fn size_untold(&self) -> bool {
		self.untold
	}

	/// The screen model. A terminal parsing in the background
	/// ([`Terminal::parse_in_background`]) keeps it from the worker
	/// until [`Terminal::release`].
	#[must_use]
	pub fn screen(&self) -> &Screen {
		self.state.screen()
	}

	/// The identity of this terminal's screen, stable across edits. Surface
	/// handles and document versions are local to it.
	#[must_use]
	pub const fn screen_id(&self) -> u64 {
		self.state.id
	}

	/// Reads a coherent summary of the last completed parse without taking
	/// the screen away from its worker. While the owner holds the screen,
	/// reads it directly, including edits made since the last pump.
	pub fn with_screen_summary<T>(&self, read: impl FnOnce(ScreenSummary<&str>) -> T) -> T {
		self.state.with_summary(read)
	}

	/// The screen model, for selection changes.
	pub fn screen_mut(&mut self) -> &mut Screen {
		self.state.screen_mut()
	}

	/// Frees the screen and its history, leaving an empty one, and keeps the
	/// program running: for a process that handed the terminal on and only
	/// waits for the program to end.
	#[cfg(target_os = "macos")]
	pub fn discard_screen(&mut self) {
		self.state = parse::Lease::new(Screen::new(1, 1));
	}

	/// Sets the host's surface clock, as [`Screen::set_surface_clock`].
	/// Background parsing advances [`SurfaceClock::Realtime`] while the
	/// owner is idle, so newly received timers do not inherit that idle
	/// interval. [`SurfaceClock::Fixed`] ages only when the host advances
	/// time. Call before pumping or first enabling
	/// [`Self::parse_in_background`]. Without background parsing the clock
	/// always stays explicit.
	pub fn set_surface_clock(&mut self, clock: SurfaceClock) {
		self.state.set_surface_clock(clock);
	}

	/// Like [`Self::set_surface_clock`], reusing a pre-resolved `now_ms` across
	/// a batch of terminals so each pane avoids a monotonic-clock syscall.
	pub fn set_surface_clock_ms(&mut self, clock: SurfaceClock, now_ms: u64) {
		self.state.set_surface_clock_ms(clock, now_ms);
	}

	/// Scrolls the viewport `delta` lines back into history (negative:
	/// towards the live screen), clamped; 0 offset is the live screen.
	pub fn scroll(&mut self, delta: i32) {
		self.state.screen_mut().scroll_display(delta);
	}

	/// The program's exit code, once the output it wrote before exiting has
	/// been pumped: a local program's once its pseudoterminal's output ended
	/// (unless a process outliving it still holds it open), a mirror's after
	/// the last output preceding the exit notification.
	pub fn exit_status(&mut self) -> Option<i32> {
		if self.status.is_none() {
			self.status = match &mut self.backend {
				#[cfg(native)]
				Backend::Pty(local) => local.try_wait(),
				Backend::Remote { link, .. } => link.exit_status(),
			};
			if let Some(status) = self.status
				&& matches!(self.backend, Backend::Remote { .. })
			{
				tracing::debug!(status, "remote terminal exited");
			}
			// No prompt comes from a program that exited.
			if self.status.is_some() {
				self.held = None;
				self.state.screen_mut().ahead_end();
			}
		}
		let status = self.status?;
		match &self.backend {
			Backend::Remote { inbox, .. } if self.state.exit_pending(inbox) => None,
			_ => Some(status),
		}
	}

	/// The title the program set (OSC 0/2).
	#[must_use]
	pub fn title(&self) -> &str {
		self.screen().title()
	}

	/// Whether the program waits for a password: its pseudoterminal is in a
	/// mode only password reads use ([`reads_password`]), or a `kitten ssh`
	/// askpass asks for a hidden answer on the screen. A remote terminal asks
	/// its far end ([`Link::password_input`]).
	///
	/// A heuristic, polled (nothing signals a termios change): a program
	/// reading a password in raw mode looks like any full-screen program and
	/// goes unnoticed. Never on Windows, whose consoles have no termios.
	#[must_use]
	pub fn password_input(&self) -> bool {
		match &self.backend {
			#[cfg(unix)]
			Backend::Pty(local) => {
				self
					.asking
					.as_ref()
					.is_some_and(|ask| ask.hidden() && ask.waiting())
					|| local.termios().is_some_and(|attrs| reads_password(&attrs))
			},
			#[cfg(windows)]
			Backend::Pty(_) => false,
			Backend::Remote { link, .. } => link.password_input(),
		}
	}

	/// The program's process id (`None` for a remote terminal).
	#[cfg(native)]
	#[must_use]
	#[cfg_attr(
		windows,
		expect(clippy::missing_const_for_fn, reason = "the Unix backend's `pid` is not const")
	)]
	pub fn child_pid(&self) -> Option<u32> {
		match &self.backend {
			Backend::Pty(local) => local.pid(),
			Backend::Remote { .. } => None,
		}
	}

	/// The per-terminal OSC 7577 authentication token, if armed (solely for
	/// handing an already-running terminal to a successor daemon).
	#[cfg(native)]
	#[must_use]
	pub fn resume_token(&self) -> Option<&crate::resume::Token> {
		self.screen().resume_token()
	}

	/// Installs an existing OSC 7577 authentication token on an adopted
	/// terminal so still-running processes can continue reporting.
	#[cfg(native)]
	pub fn set_resume_token(&mut self, token: crate::resume::Token) {
		self.state.screen_mut().set_resume_token(token);
	}

	/// The process group in front of the program: on Unix the
	/// pseudoterminal's foreground group (`tcgetpgrp`), the job the program
	/// runs in front, the shell itself at its prompt. Windows has no process
	/// groups: there it is the program's newest descendant, walking down its
	/// process tree (a Toolhelp32 snapshot) to the child started last at
	/// each level, the program itself at a shell's prompt. `None` for a
	/// remote terminal or once the pseudoterminal closed (the program is
	/// gone).
	#[cfg(native)]
	#[must_use]
	pub fn foreground_pgid(&self) -> Option<i32> {
		match &self.backend {
			Backend::Pty(local) => local.foreground(),
			Backend::Remote { .. } => None,
		}
	}

	/// Resizes the pseudoterminal and the screen and tells the program in-band
	/// when it asked for that (mode 2048).
	fn apply_resize(&mut self, cols: u16, rows: u16) {
		tracing::trace!(cols, rows, "resizing pty");
		self.untold = false;
		let screen = self.state.screen_mut();
		let refits = refits(screen, cols, rows);
		screen.resize(cols, rows);
		let (width, height) = screen.text_area_px();
		let pixels =
			(u16::try_from(width).unwrap_or(u16::MAX), u16::try_from(height).unwrap_or(u16::MAX));
		// A failed resize leaves the program at the old size; the screen
		// still follows the view so nothing is drawn out of bounds.
		match &mut self.backend {
			#[cfg(native)]
			Backend::Pty(local) => local.resize(cols, rows, pixels.0, pixels.1),
			Backend::Remote { link, .. } => {
				if refits {
					link.refitted();
				}
				link.resize(cols, rows, pixels.0, pixels.1);
			},
		}
		self.respond(Screen::send_inband_resize);
		self.poll_history();
	}

	/// Updates the held button from a press or release.
	const fn update_held_button(&mut self, event: &MouseEvent) {
		match event.action {
			crate::MouseAction::Press => {
				if let Some(button) = event.button
					&& !matches!(
						button,
						MouseButton::WheelUp
							| MouseButton::WheelDown
							| MouseButton::WheelLeft
							| MouseButton::WheelRight
					) {
					self.held_button = Some(button);
				}
			},
			crate::MouseAction::Release => self.held_button = None,
			crate::MouseAction::Motion => (),
		}
	}

	/// The pseudoterminal's line discipline settings; `None` for a remote
	/// terminal (its program's pseudoterminal is the far end's) or when they
	/// cannot be read.
	#[cfg(unix)]
	fn termios(&self) -> Option<libc::termios> {
		match &self.backend {
			Backend::Pty(local) => local.termios(),
			Backend::Remote { .. } => None,
		}
	}

	/// Signals the foreground process group when `byte` is the pseudoterminal's
	/// interrupt, quit or suspend character and the line discipline would
	/// handle signals; returns whether it did. A remote program's
	/// pseudoterminal turns the byte into the signal itself.
	#[cfg(unix)]
	fn signal_for_key(&self, byte: u8) -> bool {
		let Some(attrs) = self.termios() else {
			return false;
		};
		if attrs.c_lflag & libc::ISIG == 0 {
			return false;
		}
		let signal = if byte == attrs.c_cc[libc::VINTR] {
			libc::SIGINT
		} else if byte == attrs.c_cc[libc::VSUSP] {
			libc::SIGTSTP
		} else if byte == attrs.c_cc[libc::VQUIT] {
			libc::SIGQUIT
		} else {
			return false;
		};
		let Some(group) = self.foreground_pgid() else {
			return false;
		};
		// SAFETY: `group` is a process group id from the terminal; the call
		// only sends `signal` to it.
		(unsafe { libc::killpg(group, signal) }) == 0
	}

	/// Without a Unix pseudoterminal there are no termios signals to send:
	/// `ConPTY` turns the interrupt character written to it into
	/// `CTRL_C_EVENT` for the console's processes itself (which ignore it
	/// when started with Ctrl+C disabled, as a new process group's are), and
	/// a remote program's pseudoterminal does its own.
	#[cfg(not(unix))]
	#[expect(clippy::unused_self, reason = "the Unix version asks the pseudoterminal")]
	const fn signal_for_key(&self, _byte: u8) -> bool {
		false
	}

	/// Answers `kitten ssh`'s requests ([`crate::kitten`]) for a program on
	/// this terminal's pseudoterminal; a remote terminal's far end answers
	/// for itself.
	fn answer_kittens(&mut self) {
		let requests = self.state.screen_mut().take_kitten_requests();
		#[cfg(native)]
		if !self.is_remote() {
			use crate::kitten::Request;
			for request in requests {
				match request {
					Request::Ssh(payload) => self.send(&crate::kitten::ssh_data(&payload)),
					Request::Echo(payload) => {
						if let Some(digits) = crate::kitten::echo(&payload) {
							self.send(&digits);
						}
					},
					#[cfg(unix)]
					Request::Ask(name) => self.ask(&name),
					#[cfg(not(unix))]
					Request::Ask(_) => {},
				}
			}
		}
		#[cfg(wasm)]
		drop(requests);
	}

	/// Asks the askpass question in object `name` on the screen
	/// ([`crate::kitten::Ask`]). One program asks one question at a time: a
	/// second while the first waits is answered empty at once.
	#[cfg(unix)]
	fn ask(&mut self, name: &[u8]) {
		match crate::kitten::Ask::open(name, self.screen().at_line_start()) {
			Ok((ask, text)) => {
				if self
					.asking
					.as_ref()
					.is_some_and(crate::kitten::Ask::waiting)
				{
					ask.finish(crate::kitten::Outcome::Interrupted);
					return;
				}
				self.asking = Some(ask);
				self.show(&text);
			},
			Err(error) => tracing::warn!(%error, "kitten askpass question refused"),
		}
	}

	/// Hands typed `bytes` to the question asked on the screen, if one is;
	/// false when there is none, or nobody waits on it any more (it is
	/// dropped then), and the bytes are the program's.
	#[cfg(unix)]
	fn answer_question(&mut self, bytes: &[u8]) -> bool {
		let Some(ask) = self.asking.as_mut() else {
			return false;
		};
		if !ask.waiting() {
			self.asking = None;
			return false;
		}
		let mut show = Vec::new();
		if let Some(outcome) = ask.input(bytes, &mut show) {
			if let Some(ask) = self.asking.take() {
				ask.finish(outcome);
			}
			show.extend_from_slice(b"\r\n");
			if outcome == crate::kitten::Outcome::Interrupted {
				self.send(b"\x03");
			}
		}
		if !show.is_empty() {
			self.show(&show);
		}
		true
	}

	/// Shows `bytes` as if the program had written them, for the screen and
	/// its mirrors.
	#[cfg(unix)]
	fn show(&self, bytes: &[u8]) {
		if let Backend::Pty(local) = &self.backend {
			local.out().inject(bytes);
		}
	}

	/// Writes any answers the screen queued (queries, reports) to the
	/// program; a remote terminal's far end answers for itself, but for TSP
	/// behind tmux ([`Link::answers_surfaces`]). Host TSP events (acks,
	/// pointer and view events) are input this window originates, so they go
	/// out either way. A clipboard read's answer is written as whole packets
	/// after the plain replies ([`Terminal::send_bulk`]), so a large paste
	/// never holds up typed input. Once a local program has exited they are
	/// dropped: the terminal now belongs to whatever started it (a shell),
	/// which would take them as typed input.
	fn flush_replies(&mut self) {
		let exited = self.local_exited();
		let screen = self.state.screen_mut();
		let replies = screen.take_replies();
		let read_answers = screen.take_read_answers();
		let answers = screen.take_surface_answers();
		let input = screen.take_surface_input();
		if exited {
			if !(replies.is_empty()
				&& read_answers.is_empty()
				&& answers.is_empty()
				&& input.is_empty())
			{
				tracing::debug!("dropped answers queued for a program that exited");
			}
			return;
		}
		if !replies.is_empty() && !self.is_remote() {
			self.send(&replies);
		}
		if !read_answers.is_empty() && !self.is_remote() {
			self.send_bulk(read_answers);
		}
		if !answers.is_empty() {
			self.send(&answers);
		}
		if !input.is_empty() {
			self.send(&input);
		}
	}

	/// Whether this is a local program that has exited; a remote terminal's
	/// far end decides for itself what its answers reach.
	#[cfg_attr(
		wasm,
		expect(
			clippy::needless_pass_by_ref_mut,
			clippy::missing_const_for_fn,
			reason = "native polls the program's exit status"
		)
	)]
	fn local_exited(&mut self) -> bool {
		match self.backend {
			#[cfg(native)]
			Backend::Pty(_) => self.exit_status().is_some(),
			Backend::Remote { .. } => false,
		}
	}

	/// Writes `bytes` to the program. Failure means it has gone away, which
	/// [`Terminal::exit_status`] reports, so the bytes are dropped.
	fn send(&mut self, bytes: &[u8]) {
		match &mut self.backend {
			#[cfg(native)]
			Backend::Pty(local) => local.send(bytes),
			Backend::Remote { link, .. } => link.write(bytes),
		}
	}

	/// Writes whole clipboard read answer packets to the program: one escape
	/// code each, in order, and never split by typed input
	/// ([`Terminal::flush_replies`]).
	fn send_bulk(&mut self, packets: Vec<Vec<u8>>) {
		match &mut self.backend {
			#[cfg(native)]
			Backend::Pty(local) => local.send_bulk(packets),
			// The far end answers the program's reads itself.
			Backend::Remote { .. } => drop(packets),
		}
	}
}

/// The variable that tells the shell how many blank columns a native
/// prompt takes ([`crate::PromptConfig::prompt_columns`]).
#[cfg(native)]
const PROMPT_COLUMNS: &str = "TERN_PROMPT_COLUMNS";

/// Adds the terminal's variables to the child's native environment.
///
/// kitty's set is the terminal name and its generated terminfo entry, a
/// true-color hint, this window's unique id, the terminal process's pid (kitty
/// sets it for remote control; this crate has none, so it is informational
/// only), the working directory for shells that report it, a UTF-8 locale when
/// the environment names none, and the shell-integration setting; a host that
/// names itself (`Config::term_program`) adds `TERM_PROGRAM` and
/// `TERM_PROGRAM_VERSION`. The starting variables matter: `shell::inject`
/// reads `HOME`, `ZDOTDIR` and `XDG_DATA_DIRS` to decide how to reach each
/// shell, and a preset native prompt adds `TERN_PROMPT_COLUMNS`
/// (`TERN_PROMPT_FILE` and `TERN_PROMPT_ENV` are never inherited either).
#[cfg(native)]
fn child_env(
	env: &mut Env,
	cwd: &Path,
	shell_integration: &ShellIntegration,
	term_program: Option<&TermProgram>,
) {
	// The terminal's own name only with its entry to look up: without one, a
	// name every system has an entry for.
	if let Some(dir) = terminfo_dir() {
		env.set("TERM", terminfo::term_name());
		env.set("TERMINFO", dir);
	} else {
		env.set("TERM", "xterm-256color");
	}
	env.set("COLORTERM", "truecolor");
	env.set("KITTY_WINDOW_ID", next_window_id().to_string());
	env.set("KITTY_PID", std::process::id().to_string());
	env.set("KITTY_SHELL_INTEGRATION", shell_integration.flags().as_ref());
	// The blank columns a preset's prompt takes, a pane's prompt control file
	// and engine environment, and any outer terminal's OSC 7577 resume token
	// or one-time resume file. Never inherited.
	env.remove(&[
		PROMPT_COLUMNS,
		"TERN_PROMPT_FILE",
		"TERN_PROMPT_ENV",
		PATH_PREPEND_ENV,
		crate::resume::TOKEN_ENV,
		crate::resume::RESUME_FILE_ENV,
	]);
	// The preset as it comes; the control file the daemon writes before the
	// spawn has the user's parts.
	if let ShellIntegration::NativePrompt(style) = shell_integration
		&& *style != crate::PromptStyle::Imported
	{
		let columns =
			crate::PromptConfig { style: *style, ..crate::PromptConfig::default() }.prompt_columns();
		env.set(PROMPT_COLUMNS, columns.to_string());
	}
	if let Some(program) = term_program {
		env.set("TERM_PROGRAM", &program.name);
		env.set("TERM_PROGRAM_VERSION", &program.version);
	}
	if stencil_os::path::enterable_dir(cwd) {
		env.set("PWD", cwd);
	}
	#[cfg(unix)]
	{
		if ["LANG", "LC_ALL", "LC_CTYPE"]
			.iter()
			.all(|key| env.get(key).is_none())
		{
			env.set("LANG", "en_US.UTF-8");
		}
		// The password database's shell (else `/bin/sh`) when nothing names
		// one.
		if env.get("SHELL").is_none() {
			let shell = stencil_os::user::Account::current()
				.and_then(|account| account.shell)
				.unwrap_or_else(|| "/bin/sh".into());
			env.set("SHELL", shell);
		}
	}
}

/// The shell to run and its arguments.
#[cfg(native)]
fn shell() -> (String, Vec<&'static str>) {
	if cfg!(windows) {
		let program = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_owned());
		return (program, Vec::new());
	}
	let program = std::env::var("SHELL")
		.ok()
		.filter(|s| !s.is_empty() && Path::new(s).exists())
		.or_else(|| {
			["/bin/zsh", "/bin/sh"]
				.into_iter()
				.find(|p| Path::new(p).exists())
				.map(Into::into)
		})
		.unwrap_or_else(|| "/bin/sh".to_owned());
	(program, vec!["-l"])
}

/// The next window id, unique within the process; kitty's ids start at one.
#[cfg(native)]
fn next_window_id() -> u64 {
	static NEXT: AtomicU64 = AtomicU64::new(1);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The terminal core's per-user cache directory
/// ([`Env::cache_dir`](stencil_os::user::Env::cache_dir)).
#[cfg(native)]
fn cache_dir() -> Option<PathBuf> {
	stencil_os::user::Env::current().cache_dir("stencil-term")
}

/// Files the terminal keeps in its cache directory for the programs it starts.
///
/// They are written by the first spawn, which also replaces what an older
/// version left behind, and again by any spawn that finds one missing: macOS
/// and cache cleaners purge caches while the terminal runs, and a program
/// pointed at a deleted directory loses what it was to read there (a zsh whose
/// `ZDOTDIR` is gone skips the user's startup files).
#[cfg(native)]
struct CacheFiles {
	/// What the files are, for the log.
	what:      &'static str,
	/// Where they go; `None` when there is no cache directory.
	dir:       Option<PathBuf>,
	/// Whether every file is in `dir`.
	present:   fn(&Path) -> bool,
	/// Writes the files into `dir`.
	install:   fn(&Path) -> std::io::Result<()>,
	/// Whether this process has written them; held while they are written, so
	/// that two spawns never write the same temporary files at once.
	installed: Mutex<bool>,
}

#[cfg(native)]
impl CacheFiles {
	/// Files to keep in `dir`.
	fn new(
		what: &'static str,
		dir: Option<PathBuf>,
		present: fn(&Path) -> bool,
		install: fn(&Path) -> std::io::Result<()>,
	) -> Self {
		Self { what, dir, present, install, installed: Mutex::new(false) }
	}

	/// The directory, its files written first when this process has not yet
	/// written them or one is gone; `None` when they cannot be written, in
	/// which case the program starts without them.
	fn dir(&self) -> Option<&Path> {
		let dir = self.dir.as_deref()?;
		let mut installed = self.installed.lock();
		if !*installed || !(self.present)(dir) {
			(self.install)(dir)
				.inspect_err(|e| {
					let path = dir.display();
					tracing::warn!(what = self.what, %path, error = %e, "cannot install");
				})
				.ok()?;
			*installed = true;
		}
		Some(dir)
	}
}

/// The directory holding the compiled terminfo entry (see [`CacheFiles`]);
/// `None` when it could not be written, in which case the child runs without
/// `TERMINFO`, as `TERM=xterm-256color`.
#[cfg(native)]
fn terminfo_dir() -> Option<&'static Path> {
	static FILES: std::sync::LazyLock<CacheFiles> = std::sync::LazyLock::new(|| {
		CacheFiles::new(
			"terminfo",
			cache_dir().map(|dir| dir.join("terminfo")),
			terminfo::installed,
			|dir| terminfo::install(dir).map(drop),
		)
	});
	FILES.dir()
}

/// The directory holding the shell-integration scripts (see [`CacheFiles`]);
/// `None` when they could not be written, in which case the shell starts
/// without integration, from its usual startup files.
#[cfg(native)]
fn shell_dir() -> Option<&'static Path> {
	static FILES: std::sync::LazyLock<CacheFiles> = std::sync::LazyLock::new(|| {
		CacheFiles::new(
			"shell integration",
			// Versions that start the scripts differently share this cache: raise
			// the number when scripts and the code that starts them must match.
			cache_dir().map(|dir| dir.join("shell-integration").join("v2")),
			shell::installed,
			shell::install,
		)
	});
	FILES.dir()
}

/// `ssh` with `args`, as the integrated shells' `ssh` function runs it
/// (`shell/ssh/ssh.sh`); plain `ssh` when the scripts cannot be written.
///
/// The first session with a pseudoterminal on a host copies the terminfo
/// entry `TERM` names there; a host that cannot take it, and any host when
/// the entry is not here to copy, gets `TERM=xterm-256color`. `TERMINFO`
/// names the entry's directory unless the
/// environment names one. For ssh started where that function is not
/// (`tern ssh` from scripts, tmux bindings, `command ssh`).
#[cfg(unix)]
pub fn ssh_command<S: AsRef<std::ffi::OsStr>>(
	args: impl IntoIterator<Item = S>,
) -> std::process::Command {
	let Some(dir) = shell_dir() else {
		let mut command = std::process::Command::new("ssh");
		command.env_remove(crate::resume::TOKEN_ENV).args(args);
		return command;
	};
	let mut command = std::process::Command::new("sh");
	command
		.env_remove(crate::resume::TOKEN_ENV)
		.arg(dir.join("ssh/ssh.sh"))
		.args(args);
	if std::env::var_os("TERMINFO").is_none()
		&& let Some(terminfo) = terminfo_dir()
	{
		command.env("TERMINFO", terminfo);
	}
	command
}

/// What a paste event announces ([`Terminal::paste`]): `text` as
/// `text/plain` first, then `flavors`; an empty text only when nothing else
/// is there (an empty paste still tells the program one came).
fn paste_data(text: &str, flavors: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
	if text.is_empty() && !flavors.is_empty() {
		return flavors;
	}
	let mut data = Vec::with_capacity(flavors.len() + 1);
	data.push((stencil_filetype::mime::TEXT_PLAIN.to_owned(), text.as_bytes().to_vec()));
	data.extend(flavors);
	data
}

/// A fresh one-time password for a paste event, as the OSC 5522 protocol
/// requires (kitty uses a UUID). 64 bits of hashed, per-process-seeded
/// entropy are enough for a grant that is also tied to the window (wasm32
/// has no process id; the random keys and the clock still differ).
fn one_time_password() -> String {
	use std::hash::{BuildHasher, Hasher};

	static COUNTER: AtomicU64 = AtomicU64::new(0);
	let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
	hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
	#[cfg(native)]
	hasher.write_u32(std::process::id());
	hasher.write_u128(
		web_time::SystemTime::now()
			.duration_since(web_time::UNIX_EPOCH)
			.map_or_default(|since| since.as_nanos()),
	);
	format!("{:016x}", hasher.finish())
}

/// Whether termios `attrs` are a password read's: echo off, and either
/// whole lines (`ICANON`: `read -s`, `ssh`, `getpass`) or sudo's
/// half-cooked mode, which reads its password a key at a time: `ICANON`
/// and `IEXTEN` off, `ISIG` on, and the input and output modes left as the
/// shell had them (`ICRNL` and `OPOST` on, `INLCR` off).
///
/// Line editors, REPLs, pagers and full-screen programs read keys without
/// echo too, but change one of those: zsh keeps `IEXTEN`; readline, fish
/// and irb turn off `ICRNL`; libedit (macOS's sqlite3, lua and basic
/// Python REPL) turns on `INLCR`; Python's REPL since 3.13 turns off
/// `OPOST`; node, `IPython`, vim and sudo relaying a command's own
/// pseudoterminal turn off `ISIG`.
#[cfg(unix)]
const fn reads_password(attrs: &libc::termios) -> bool {
	let (local, input, output) = (attrs.c_lflag, attrs.c_iflag, attrs.c_oflag);
	local & libc::ECHO == 0
		&& (local & libc::ICANON != 0
			|| local & (libc::ISIG | libc::IEXTEN) == libc::ISIG
				&& input & (libc::ICRNL | libc::INLCR) == libc::ICRNL
				&& output & libc::OPOST != 0)
}
