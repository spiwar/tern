//! One block of a tab ([`Pane`]): its program or other body, what its
//! shell reported, and the commands it ran.

use std::{borrow::Cow, sync::Arc};

use parking_lot::RwLock;
use stencil_term::ScreenSummary;

use super::*;

/// The far end of a lost host's text ([`Pane::keep_text`]).
struct Nowhere;

impl stencil_term::Link for Nowhere {
	fn write(&mut self, _bytes: &[u8]) {}

	/// As a link that never comes back: the views keep the drafts typed while
	/// it was lost and drop clicks.
	fn holds_input(&self) -> bool {
		true
	}

	fn resize(&mut self, _cols: u16, _rows: u16, _width: u16, _height: u16) {}

	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// Text that waited for the wake of a lost program
/// ([`Pane::take_lost_draft`]).
pub(super) struct LostDraft {
	text:     String,
	/// The surface and the composer in it that it was typed in.
	composer: Option<(stencil_term::SurfaceId, String)>,
}

/// A command the shell reported started (OSC 133;C).
#[derive(Clone, Debug)]
pub struct Running {
	/// The command line (empty when the shell sent none).
	pub line:    String,
	/// When it started, on the clock durations are measured on
	/// ([`stencil_time::clock::instant`]).
	pub started: Instant,
}

/// A command the shell reported finished (OSC 133;D).
#[derive(Clone, Debug)]
pub struct Finished {
	/// The command line.
	pub line:   String,
	/// Its exit status.
	pub status: i32,
	/// How long it ran.
	pub took:   Duration,
}

/// A command a pane ran, as its history keeps it ([`Pane::ran`]).
#[derive(Clone, Debug)]
pub struct Ran {
	/// The command line.
	pub line:   String,
	/// Its exit status.
	pub status: i32,
	/// How long it ran.
	pub took:   Duration,
	/// When it finished, on the wall clock ([`stencil_time::clock::now`]).
	pub at:     jiff::Timestamp,
	/// Where its output starts in the pane's scrollback
	/// ([`stencil_term::Screen::command_row`]).
	pub row:    Option<u64>,
}

/// How many finished commands a pane's history keeps ([`Pane::ran`]).
pub const RAN: usize = 9;

/// Something a pane did while nobody was looking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
	/// It rang the bell.
	Bell,
	/// A long command finished with this status.
	Done(i32),
	/// The program exited with this (failing) status.
	Exited(i32),
	/// A program waits on the user: it says it is blocked (OSC 7501), or,
	/// not reporting its status, sent a notification (OSC 9/99/777).
	Waiting,
	/// Its program says it finished a piece of work (OSC 7501 `done`).
	Finished,
	/// Its program says it failed and stopped (OSC 7501 `error`).
	Failed,
}

impl Alert {
	/// Whether it calls a parked pane back for attention (anything but a
	/// bell): its card moves to the deck's calling stack ([`park`]).
	pub const fn is_calling(self) -> bool {
		!matches!(self, Self::Bell)
	}
}

/// What a block shows: its own program, a web page, a file, the machine's
/// processes, a repository, a database, a notebook, a task board, a
/// host's display or the conversation with Carly.
pub enum Body {
	/// A program on a pseudoterminal (a shell or agent block).
	Program,
	/// A browser block's pages as tabs; such a pane runs no program.
	Browser(Tabs),
	/// A file block ([`file`]); such a pane runs no program.
	File(Box<FileBlock>),
	/// A task-manager block ([`procs`]); such a pane runs no program.
	Procs(ProcsBlock),
	/// A git block ([`git`]); such a pane runs no program. Only desktop
	/// windows show its repository; elsewhere it stands as a card.
	Git(git::GitBlock),
	/// A SQLite block ([`sqlite`]); such a pane runs no program.
	Sqlite(Box<SqliteBlock>),
	/// A notebook block ([`notebook`]); such a pane runs no program (its
	/// kernel is each window's).
	Notebook(Box<NotebookBlock>),
	/// A board block ([`board`]); such a pane runs no program (the loaded
	/// board and its document are each window's).
	Board(Box<BoardBlock>),
	/// A canvas block ([`canvas`]); such a pane runs no program (the
	/// editor and its undo history are each window's).
	Canvas(Box<CanvasBlock>),
	/// A screen block ([`screen`]); such a pane runs no program (the
	/// session with its host is each window's).
	Screen(ScreenBlock),
	/// A profile block ([`profiler`]); such a pane runs no program (the
	/// recording and the loaded profile are each window's).
	Profile(Box<ProfileBlock>),
	/// A disassembler block ([`disasm`]); such a pane runs no program (the
	/// backend worker and views are each window's).
	Disasm(Box<DisasmBlock>),
	/// A Carly block ([`carly`]); such a pane runs no program (the
	/// conversation is each window's Carly).
	Carly,
	/// A Workplane ([`workplane`]): a plane its agents lie on as sheets,
	/// the only block of its tab's split; such a pane runs no program.
	Workplane(WorkplaneBlock),
	/// A chooser block ([`chooser`]): what a new tab or split opens while
	/// [`Settings::new_blocks`] asks; such a pane runs no program.
	Chooser,
	/// A Files (Explorer/Finder) block ([`explorer`]); runs no program.
	Explorer(Box<ExplorerBlock>),
	/// A GitHub block ([`github`]): a repository's pull requests, issues or
	/// Actions runs; runs no program.
	GitHub(Box<GitHubBlock>),
}

impl Body {
	/// Whether the block runs a program of its own.
	pub const fn is_program(&self) -> bool {
		matches!(self, Self::Program)
	}

	/// The glyph lists of blocks show for it: a terminal, a globe, the
	/// file's type, the activity trace.
	pub fn icon(&self) -> tern_icons::Icon {
		match self {
			Self::Program => tern_icons::Icon::Terminal,
			Self::Browser(_) => tern_icons::Icon::Globe,
			Self::File(block) => block.icon(),
			Self::Procs(_) => tern_icons::Icon::Activity,
			Self::Git(_) => tern_icons::Icon::Branch,
			Self::Sqlite(_) => tern_icons::Icon::Database,
			Self::Notebook(_) => tern_icons::Icon::AppPython,
			Self::Board(_) => tern_icons::Icon::Kanban,
			Self::Canvas(_) => tern_icons::Icon::Sketch,
			Self::Screen(_) => tern_icons::Icon::Monitor,
			Self::Profile(_) => tern_icons::Icon::Flame,
			Self::Disasm(_) => tern_icons::Icon::Cpu,
			Self::Carly => tern_icons::Icon::Message,
			Self::Workplane(_) => tern_icons::Icon::Diagram,
			Self::Chooser => tern_icons::Icon::Plus,
			Self::Explorer(_) => tern_icons::Icon::Folder,
			Self::GitHub(block) => block.icon(),
		}
	}
}

/// One block: a program on a pseudoterminal, a web page (a browser block),
/// a file (a file block), the processes (a task-manager block) or another
/// block kind (git, SQLite, notebook, board): its [`Body`].
pub struct Pane {
	/// Stable id (the view's grid key).
	pub id:                   u64,
	/// The program, `None` before it starts, after it exits or when it
	/// could not start.
	pub term:                 Option<Terminal>,
	/// Where it works ([`WorkDir`]).
	pub dir:                  WorkDir,
	/// Host session to consult on first launch (including a deferred chooser).
	pub(super) folder_of:     Option<u64>,
	/// The title the program set (OSC 0/2), empty when none. The running
	/// command's first surface clears it: until then it is the shell's.
	pub title:                String,
	/// The running command opened a surface (a program speaking the surface
	/// protocol); a new command resets it.
	pub surfaced:             bool,
	/// The commands its shell reported ([`PaneCommands`]).
	pub commands:             PaneCommands,
	/// The program exited with this status (the pane stays to show it).
	pub exited:               Option<i32>,
	/// Why no program runs: it could not start, or it was lost
	/// ([`Self::program_lost`]).
	pub error:                Option<String>,
	/// Whether `error` says that the program was lost, not that it could not
	/// start.
	pub program_lost:         bool,
	/// What its program signalled ([`PaneSignals`]).
	pub signals:              PaneSignals,
	/// Its agent and the prompt handed to it ([`AgentTurn`]).
	pub agent:                AgentTurn,
	/// The exited program's screen, its surfaces closed (kept to draw the
	/// transcript it left without its live parts), or that of one whose host
	/// was lost ([`Pane::keep_text`]).
	pub ended:                Option<Terminal>,
	/// What it shows.
	pub body:                 Body,
	/// The note attached to it (`note:<id>`, [`Session::pane_note`]):
	/// the structure names it, so it outlives every block showing it.
	pub note:                 Option<String>,
	/// The plugin block it runs in place of a program ([`Body::Program`]
	/// still: its host runs the block like a program).
	pub plugin:               Option<PluginPane>,
	/// What the tmux client running in it shows, as its daemon reports
	/// ([`tmux`]); `None` while none runs there.
	pub tmux:                 Option<tmux::Tmux>,
	/// Its program exiting with status 0 ends its whole session (`tern new
	/// … --end-on-success`); the structure keeps it.
	pub end_on_success:       bool,
	/// The block its next start brings back, as its host's daemon numbers
	/// it: one closed with its tab, or itself when it restarts to go on with
	/// what it runs
	/// ([`Spawn::reopens`](crate::daemon::wire::Spawn::reopens)).
	pub(super) reopens:       Option<u64>,
	/// The shell it runs on this machine (the Shell setting's program, else
	/// the login shell); empty on a remote host, whose daemon picks its own
	/// ([`Pane::shell`]).
	pub(super) shell:         String,
	/// Direct program and arguments to spawn instead of the configured shell
	/// (for example, invoking `wsl.exe` on Windows when falling back to `gh`
	/// inside WSL regardless of the user's Windows shell setting).
	pub(super) direct:        Option<(String, Vec<String>)>,
	/// Whether `title` only names `cwd` ([`echoes_dir`]) as last worked out,
	/// with what it was worked out from: it reads the home directory and
	/// this machine's name, which a frame asking every pane's label must
	/// not do again while title and directory hold.
	pub(super) echo:          RefCell<Option<Echo>>,
	/// The formatted directory and its inputs, shared by every view of the pane.
	pub(super) place:         RefCell<Option<super::place::Cached>>,
	/// The last streamed frame classified by [`Session::poll`], not the
	/// current screen. An attach, a direct replay or the background parser
	/// can change that between polls: use [`Terminal::with_screen_summary`].
	pub(super) surface_facts: Option<SurfaceFacts>,
	/// Its daemon put it to sleep ([`Update::Hibernated`](crate::daemon::client::Update::Hibernated)):
	/// no program runs; `term`, when the window holds one, shows its frozen
	/// screen and surface.
	pub hibernated:           bool,
	/// Awaiting confirmation of an atomic restart; its old program may survive.
	pub(super) restarting:    bool,
	/// Request id of the in-flight atomic restart (`Request::RestartPane`), if
	/// any.
	pub(crate) restart_id:    Option<u64>,
	/// Latest daemon instance generation observed for this pane.
	pub(crate) instance:      u64,
	/// It sleeps and its wake is under way: its live screen follows.
	pub waking:               bool,
	/// Its daemon never puts it to sleep ([`Session::set_keep_awake`]).
	pub keep_awake:           bool,
	/// The daemon has a resume recipe and no hard blocker for this pane.
	pub can_sleep:            bool,
	/// Why its last wake failed, while it still sleeps.
	pub wake_error:           Option<String>,
	/// What its daemon showed of it asleep, kept to rebuild `term` in place
	/// when it comes back into sight ([`Session::hydrate_hibernated_pane`]).
	pub hibernate_meta:       Option<HibernatedMeta>,
	/// Cold chunks of its sleeping surface asked of its daemon and not come
	/// yet ([`Session::request_surface_chunk`]).
	pub pending_chunks:       stencil_hash::HashSet<u32>,
	/// Local editing and subsequent input in delivery order, shared with the
	/// frozen terminal.
	pub(crate) wake_input:    Option<WakeQueue>,
	/// The last replayed edit, for the first draw of that live editor only.
	pub(crate) wake_draft:    Option<Box<tern_surface::view::Replay>>,
	/// Input whose original chat cannot safely be identified, never sent to a
	/// program.
	pub(crate) unsent:        Option<String>,
	/// Show the recovered draft when its pane next has focus
	/// ([`Self::unsent_due`]).
	pub(crate) show_unsent:   bool,
	/// It was lost with its program: nothing says that the chat did not
	/// reopen.
	pub(crate) unsent_lost:   bool,
	/// The surface and the composer in it that show it in the text kept last
	/// ([`Self::keep_text`]).
	pub(crate) unsent_shown:  Option<(stencil_term::SurfaceId, String)>,
	/// The outstanding Find generation and its reply, if delivered.
	pub(crate) cold_search:   Option<ColdSearch>,
	/// The notes plugins set on its text, which its surface views draw.
	pub notes:                PaneNotes,
	/// Notes and file badges plugins contribute to this git pane, never saved.
	pub git_annotations:      git::annotations::Annotations,
	/// The program in front of its terminal, asked of its daemon
	/// ([`Session::follow_front`]).
	pub(super) front:         super::front::Front,
}

/// The notes plugins set on a pane's text (`cx.session:annotate`), which
/// its surface views draw ([`tern_surface::notes`]): window-local, gone
/// with the pane or the owner's reload.
#[derive(Debug, Default)]
pub struct PaneNotes {
	/// Moves with every change, so the views take the notes again
	/// ([`crate::view::surface::Views::sync_notes`]).
	pub rev:  u64,
	/// Every owner's notes, in the order set.
	pub list: Vec<tern_surface::notes::Note>,
}

impl PaneNotes {
	/// Sets `note` in place of its owner's note of the same id, else after
	/// the others.
	pub fn set(&mut self, note: tern_surface::notes::Note) {
		match self
			.list
			.iter_mut()
			.find(|n| n.owner == note.owner && n.id == note.id)
		{
			Some(old) if *old == note => return,
			Some(old) => *old = note,
			None => self.list.push(note),
		}
		self.bump();
	}

	/// Removes `owner`'s note `id`, or all of its notes with `None`; true
	/// when any went.
	pub fn remove(&mut self, owner: &str, id: Option<&str>) -> bool {
		let before = self.list.len();
		self
			.list
			.retain(|n| n.owner != owner || id.is_some_and(|id| n.id != id));
		let gone = self.list.len() != before;
		if gone {
			self.bump();
		}
		gone
	}

	/// Notes a change: a revision no earlier one had.
	fn bump(&mut self) {
		static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
		self.rev = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
	}
}

/// One search of the pane's current archive; a new query invalidates its
/// predecessor.
pub struct ColdSearch {
	pub generation: u64,
	pub hits:       Option<Vec<crate::daemon::wire::SurfaceSearchHit>>,
}

/// Frozen terminal input after the window took charge of a draft or action.
#[derive(Clone, Default)]
pub struct WakeQueue(Arc<RwLock<WakeBuffer>>);

#[derive(Default)]
struct WakeBuffer {
	/// Display only. The original edit and subsequent keys are sent separately.
	preview:     Option<(String, usize)>,
	items:       Vec<WakeInput>,
	/// The replacement owns input from here on. Until its first screen
	/// arrives the old program can still survive a failed restart.
	restart:     Option<usize>,
	/// Only this chat may take over input typed during an atomic replacement.
	target:      Option<shell_events::SessionHandle>,
	/// The resumed program has shown a surface. Only then can its absence
	/// mean the program closed it for a terminal login.
	saw_surface: bool,
	/// Window-clock deadline for the first surface, never for a login or dialog.
	startup_due: Option<f64>,
}

/// One immutable boundary in the input stream, except for the trailing editable
/// draft.
pub enum WakeInput {
	Draft {
		node:   String,
		text:   String,
		cursor: usize,
		decor:  Option<serde_json::Value>,
		submit: bool,
	},
	Action(serde_json::Value),
	Move(String),
	Bytes(Vec<u8>),
	Paste(String, Vec<(String, Vec<u8>)>),
	/// The caption of files pasted before it ([`Session::paste_caption`]).
	Caption(String),
}

impl WakeInput {
	fn typing(&self) -> Option<&str> {
		let text = match self {
			Self::Bytes(bytes) => std::str::from_utf8(bytes).ok()?,
			Self::Paste(text, flavors) if flavors.is_empty() => text,
			_ => return None,
		};
		(!text.contains(char::is_control)).then_some(text)
	}
}

impl stencil_term::DeferredInput for WakeQueue {
	fn write(&mut self, bytes: &[u8]) {
		self.push(WakeInput::Bytes(bytes.to_vec()));
	}

	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		self.push(WakeInput::Paste(text.to_owned(), flavors));
	}
}

impl WakeQueue {
	/// The draft and any plain text typed at its caret while the program starts.
	pub(crate) fn with_preview(&self, show: impl FnOnce(Option<(&str, usize)>)) {
		let queue = self.0.read();
		show(match queue.items.last() {
			Some(WakeInput::Draft { submit: true, .. }) => Some(("", 0)),
			Some(WakeInput::Draft { text, cursor, .. }) => Some((text, *cursor)),
			_ => queue
				.preview
				.as_ref()
				.map(|(text, cursor)| (text.as_str(), *cursor)),
		});
	}

	pub(crate) fn pending(&self) -> bool {
		let queue = self.0.read();
		queue.restart.is_some() || !queue.items.is_empty()
	}

	pub(super) fn restarting(&self) -> bool {
		self.0.read().restart.is_some()
	}

	fn begin_restart(&self) {
		let mut queue = self.0.write();
		queue.restart = Some(queue.items.len());
	}

	/// Ends a restart: a replacement retires the input before its boundary.
	/// Either way the startup wait starts over for whichever program now runs,
	/// so a deadline that expired during the restart cannot block a new one.
	fn finish_restart(&self, replaced: bool) {
		let mut queue = self.0.write();
		queue.startup_due = None;
		if let Some(boundary) = queue.restart.take()
			&& replaced
		{
			queue.items.drain(..boundary);
			if !queue
				.items
				.iter()
				.any(|i| matches!(i, WakeInput::Draft { .. }))
			{
				queue.preview = None;
			}
		}
	}

	fn direct_input(&self, term: &stencil_term::Terminal) -> bool {
		if let Some(surface) = term.screen().surfaces().live() {
			self.0.write().saw_surface = true;
			Pane::prerequisite(surface)
		} else {
			self.0.read().saw_surface
		}
	}

	fn needs_editor(&self) -> bool {
		self
			.0
			.read()
			.items
			.iter()
			.any(|i| matches!(i, WakeInput::Draft { .. } | WakeInput::Move(_)))
	}

	/// The composer its last draft was typed in.
	fn composer(&self) -> Option<String> {
		self.0.read().items.iter().rev().find_map(|i| match i {
			WakeInput::Draft { node, .. } => Some(node.clone()),
			_ => None,
		})
	}

	// Once a key goes to the program we cannot predict its effect on the draft.
	pub(crate) fn forwarding(&self) -> bool {
		let queue = self.0.read();
		matches!(
			queue.items[queue.restart.unwrap_or_default()..].last(),
			Some(WakeInput::Bytes(_) | WakeInput::Paste(..) | WakeInput::Caption(_))
		)
	}

	pub(crate) fn push(&self, input: WakeInput) {
		let mut queue = self.0.write();
		if matches!(input, WakeInput::Draft { .. })
			&& matches!(queue.items.last(), Some(WakeInput::Draft { submit: false, .. }))
		{
			queue.items.pop();
			// Editing the draft still visible across Restart makes the
			// entire edited value the replacement's, including its caret.
			let at = queue.items.len();
			if let Some(boundary) = &mut queue.restart {
				*boundary = (*boundary).min(at);
			}
		}
		if let Some(typed) = input.typing() {
			if let Some(WakeInput::Draft { text, cursor, submit, .. }) = queue.items.last() {
				queue.preview = Some(if *submit {
					(String::new(), 0)
				} else {
					(text.clone(), *cursor)
				});
			}
			if let Some((text, cursor)) = &mut queue.preview {
				text.insert_str(*cursor, typed);
				*cursor += typed.len();
			}
		} else {
			queue.preview = None;
		}
		queue.items.push(input);
	}

	pub(crate) fn take(&self) -> Vec<WakeInput> {
		let mut queue = self.0.write();
		queue.preview = None;
		std::mem::take(&mut queue.items)
	}

	// Recover text in arrival order. If there is no longer a known editor,
	// return plain text for the detached draft instead of arming a retry.
	fn recover(&self, detached: bool) -> (Option<String>, bool) {
		let mut queue = self.0.write();
		queue.preview = None;
		let mut draft: Option<(Option<String>, String, usize, Option<serde_json::Value>, bool)> =
			None;
		let mut canceled = false;
		let edited_since_restart = queue.restart.is_some_and(|at| at < queue.items.len());
		for item in std::mem::take(&mut queue.items) {
			let addition = match item {
				WakeInput::Draft { node, text, cursor, decor, submit } => {
					if let Some((prev_node, joined, caret, prev_decor, prev_submitted)) = draft.as_mut()
					{
						if *prev_submitted {
							joined.push('\n');
							*caret = joined.len() + cursor;
							joined.push_str(&text);
							*prev_node = Some(node);
							*prev_decor = None;
							*prev_submitted = submit;
						} else {
							*prev_node = Some(node);
							*joined = text;
							*caret = cursor;
							*prev_decor = decor;
							*prev_submitted = submit;
						}
					} else {
						draft = Some((Some(node), text, cursor, decor, submit));
					}
					continue;
				},
				WakeInput::Paste(text, flavors) => {
					canceled |= !flavors.is_empty();
					text
				},
				WakeInput::Caption(text) => text,
				WakeInput::Bytes(bytes) => {
					let Ok(text) = String::from_utf8(bytes) else {
						canceled = true;
						continue;
					};
					if text
						.chars()
						.any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
					{
						canceled = true;
						continue;
					}
					if text.contains('\r') {
						text.replace('\r', "\n")
					} else {
						text
					}
				},
				WakeInput::Action(_) | WakeInput::Move(_) => {
					canceled = true;
					continue;
				},
			};
			if let Some((_, text, caret, decor, _)) = &mut draft {
				text.insert_str(*caret, &addition);
				*caret += addition.len();
				*decor = None;
			} else if detached {
				let cursor = addition.len();
				draft = Some((None, addition, cursor, None, false));
			} else {
				canceled = true;
			}
		}
		if detached {
			return (draft.map(|(_, text, ..)| text), canceled);
		}
		if let Some((Some(node), text, cursor, decor, _)) = draft {
			queue
				.items
				.push(WakeInput::Draft { node, text, cursor, decor, submit: false });
		}
		if queue.restart.is_some() {
			queue.restart = Some(if edited_since_restart {
				0
			} else {
				queue.items.len()
			});
		}
		(None, canceled)
	}

	pub(crate) fn restore(&self, screen: &mut stencil_term::Screen) {
		let queue = self.0.read();
		if let Some(WakeInput::Draft { node, text, cursor, decor, submit }) = queue
			.items
			.iter()
			.rev()
			.find(|i| matches!(i, WakeInput::Draft { .. }))
			&& let Some(key) = screen.surfaces().active_inline_id()
		{
			if *submit {
				screen.set_hibernated_draft(key, node, String::new(), 0, Some(serde_json::Value::Null));
			} else {
				screen.set_hibernated_draft(key, node, text.clone(), *cursor, decor.clone());
			}
		}
	}
}

impl Pane {
	/// The daemon generation that scopes a live surface handle to this terminal.
	pub(crate) const fn terminal_instance(&self) -> u64 {
		self.instance
	}

	/// The chat identity associated with this pane's hibernated or live program.
	pub(crate) fn wake_target(&self) -> Option<shell_events::SessionHandle> {
		self.reported_chat().or_else(|| {
			self
				.hibernate_meta
				.as_ref()
				.and_then(|m| m.omp_session_file.clone())
				.map(shell_events::SessionHandle::Omp)
		})
	}

	/// Returns the wake input queue, creating it bound to the pane's current
	/// chat identity when absent.
	pub(crate) fn wake_queue(&mut self) -> &WakeQueue {
		let target = self.wake_target();
		let queue = self.wake_input.get_or_insert_default();
		let mut buffer = queue.0.write();
		if buffer.target.is_none() {
			buffer.target = target;
		}
		drop(buffer);
		queue
	}

	/// Mark the current input boundary while the old mirror stays visible.
	pub(super) fn begin_restart(&mut self) {
		self.restarting = true;
		if self.hibernated || self.wake_input.is_some() {
			self.wake_queue().begin_restart();
		}
	}

	/// Shows `error`: why its program could not start.
	pub(super) fn fail_start(&mut self, error: String) {
		self.error = Some(error);
		self.program_lost = false;
	}

	/// Shows `error`: how its program, which had started, was lost.
	pub(super) fn lose_program(&mut self, error: String) {
		self.error = Some(error);
		self.program_lost = true;
	}

	/// Keep all input for the surviving program if replacement did not commit.
	pub(super) fn cancel_restart(&mut self) -> bool {
		if !std::mem::take(&mut self.restarting) {
			return false;
		}
		self.restart_id = None;
		if let Some(queue) = &self.wake_input {
			queue.finish_restart(false);
		}
		true
	}

	/// Identify the current program, not the previous attach's cached listing.
	fn reported_chat(&self) -> Option<shell_events::SessionHandle> {
		if let Some(handle) = &self.commands.handles.handle {
			return Some(handle.clone());
		}
		let mut handles = shell_events::HandleTracker::default();
		for (name, value) in self.term.as_ref()?.screen().user_vars() {
			if let Some(var) = shell_events::classify_user_var(name, Some(value)) {
				handles.apply_var(var);
			}
		}
		handles.handle
	}

	/// Ends the terminal its daemon fed, which runs it no more or is gone
	/// itself: `error` shows until a daemon sends its screen again. A remote
	/// host's text stays to be read meanwhile, its clocks stopped at `clock`
	/// ([`Self::keep_text`]), but not a plugin block's: the block goes on
	/// showing its last view. Nor does a chat's a phone had not loaded
	/// ([`Self::unloaded`]): its text was not here. Input waiting for a remote
	/// pane's wake ends too: its text becomes an unsent draft
	/// ([`Self::keep_lost_draft`]).
	pub(super) fn drop_terminal(&mut self, error: &str, clock: SurfaceClock) {
		self.cancel_restart();
		let local = super::hosts::host_of(self.id) == super::hosts::LOCAL;
		let draft = if local { None } else { self.take_lost_draft() };
		// The next daemon counts screens from 1 again.
		self.instance = 0;
		// Its sleep went with the daemon that kept it; a reattach says
		// again whether it sleeps.
		if std::mem::take(&mut self.hibernated) {
			self.waking = false;
			self.wake_error = None;
			self.hibernate_meta = None;
			self.cold_search = None;
			self.pending_chunks.clear();
			if self.term.is_none() {
				self.lose_program(error.to_owned());
			}
		}
		if self.term.as_ref().is_some_and(Terminal::is_remote) {
			if local || self.plugin.is_some() || self.unloaded() {
				self.term = None;
			} else {
				self.keep_text(clock);
			}
			self.commands.running = None;
			self.signals.progress = None;
			self.lose_program(error.to_owned());
		}
		if let Some(draft) = draft {
			self.keep_lost_draft(draft);
		}
		// The daemon watching its tmux client is gone with its mirrors.
		self.tmux = None;
	}

	/// Its program ended: nothing it ran or said it was doing goes on. A
	/// status wait the inbox lists is the session's to resolve
	/// ([`Session::resolve_wait`]).
	pub(super) fn program_ended(&mut self) {
		self.commands.running = None;
		self.signals.progress = None;
		self.title.clear();
	}

	/// Keep orphaned text in the pane's local draft editor. Neither a shell
	/// nor a later, unrelated chat inherits its queued Returns.
	pub(super) fn recover_wake_input(&mut self) {
		if let Some(text) = self.take_wake_text() {
			self.keep_unsent(text);
			self.show_unsent = true;
			self.unsent_lost = false;
		}
	}

	/// Ends the wait of input for a wake; its text, if any.
	fn take_wake_text(&mut self) -> Option<String> {
		let queue = self.wake_input.take()?;
		if let Some(term) = &mut self.term {
			term.defer_input(None);
		}
		let (text, canceled) = queue.recover(true);
		if canceled {
			self.wake_error = Some(stencil_i18n::tr!("stage.pane.wake_input_canceled").into_owned());
		}
		text.filter(|text| !text.is_empty())
	}

	/// Takes the input waiting for the wake of a program that is lost: no
	/// later one may hear its Returns and clicks. Its text goes to
	/// [`Self::keep_lost_draft`] once the pane's own is kept.
	pub(super) fn take_lost_draft(&mut self) -> Option<LostDraft> {
		let node = self.wake_input.as_ref()?.composer();
		let text = self.take_wake_text();
		// The loss is told already, and no wake failed.
		self.wake_error = None;
		let surface = self
			.term
			.as_ref()
			.and_then(|t| t.screen().surfaces().active_inline_id());
		Some(LostDraft { text: text?, composer: surface.zip(node) })
	}

	/// Keeps `draft` as an unsent one, which the kept text
	/// ([`Self::keep_text`]) shows in the composer it was typed in, when that
	/// is there.
	pub(super) fn keep_lost_draft(&mut self, draft: LostDraft) {
		let LostDraft { text, composer } = draft;
		self.keep_unsent(text);
		self.show_unsent = true;
		self.unsent_lost = true;
		self.unsent_shown = composer;
		self.refresh_unsent_in_text();
	}

	/// Has the kept text's composer that shows the unsent draft show it as it
	/// is now, empty once there is none.
	pub(crate) fn refresh_unsent_in_text(&mut self) {
		let text = self.unsent.as_deref().unwrap_or_default();
		self.unsent_shown =
			self
				.unsent_shown
				.take()
				.zip(self.ended.as_mut())
				.and_then(|((key, node), term)| {
					let surfaces = term.screen().surfaces();
					let field = surfaces.get(key)?.doc().get(&node)?;
					// One never sent shows there already, with its attachments.
					if field.text() != text {
						let cursor = text.encode_utf16().count();
						term.screen_mut().keep_lost_draft(key, &node, text, cursor);
					}
					Some((key, node))
				});
	}

	/// Whether the kept text is there and shows the recovered draft.
	pub(crate) fn unsent_in_text(&self) -> bool {
		self.unsent_shown.is_some() && self.keeps_text()
	}

	/// Whether the recovered draft is due to be shown: not while the text that
	/// stays of its program shows it.
	pub(crate) fn unsent_due(&self) -> bool {
		self.show_unsent && !self.unsent_in_text()
	}

	/// Retain an unsent draft without overwriting an earlier recovery.
	pub(crate) fn keep_unsent(&mut self, text: String) {
		if let Some(prior) = &mut self.unsent {
			if !prior.is_empty() {
				prior.push('\n');
			}
			prior.push_str(&text);
		} else {
			self.unsent = Some(text);
		}
	}

	/// Retire the previous job only once the daemon has replaced it.
	pub(super) fn reset_for_restart(&mut self) {
		self.wake_error = None;
		if self.restarting
			&& let Some(queue) = &self.wake_input
		{
			queue.finish_restart(true);
			if queue.pending() {
				// Restarting a shell does not relaunch a command typed in it.
				// Even an agent block may open a different session this time.
				let target = self.agent.command.as_ref().and_then(|_| {
					self
						.hibernate_meta
						.as_ref()
						.and_then(|m| m.omp_session_file.clone())
						.map(shell_events::SessionHandle::Omp)
						.or_else(|| self.reported_chat())
				});
				if let Some(target) = target {
					let mut buffer = queue.0.write();
					buffer.target = Some(target);
					buffer.saw_surface = false;
					buffer.startup_due = None;
				} else {
					self.recover_wake_input();
				}
			}
		} else {
			self.wake_input = None;
		}
		self.restarting = false;
		self.restart_id = None;
		self.term = None;
		self.ended = None;
		self.hibernated = false;
		self.waking = false;
		self.hibernate_meta = None;
		self.commands.handles.command_started();
		self.agent.listed_omp_session = None;
		self.agent.listed_acp_session = None;
		self.cold_search = None;
		self.pending_chunks.clear();
		self.can_sleep = false;
		self.agent.error = self
			.agent
			.prompt
			.take()
			.map(|prompt| prompt.recipient_gone());
		self.agent.pending = false;
		self.agent.carly_turn = false;
		self.exited = None;
		self.error = None;
		self.program_ended();
		self.surfaced = false;
	}

	/// A starting agent advertising native submission can draw its field before
	/// it accepts Return.
	pub(crate) fn unsendable(&self) -> bool {
		self
			.term
			.as_ref()
			.is_some_and(|term| term.screen().surfaces().composer_unready())
	}

	/// Cancels pending submissions and resolves any waiting agent caller.
	pub(super) fn wake_failed(&mut self, mut error: String) {
		if let Some(input) = &self.wake_input {
			let (_, canceled) = input.recover(false);
			if canceled {
				error.push('\n');
				error.push_str(&stencil_i18n::tr!("stage.pane.wake_input_canceled"));
			}
			if let Some(term) = &mut self.term {
				input.restore(term.screen_mut());
			}
		}
		if self.agent.prompt.take().is_some() {
			self.agent.pending = false;
			self.agent.carly_turn = false;
			self.agent.error = Some(error.clone());
		}
		self.waking = false;
		self.wake_error = Some(error);
	}

	/// Joins keys and pastes sent to the new mirror to the same ordered queue
	/// as input from the frozen one, without holding protocol acknowledgments.
	pub(crate) fn install_mirror(&mut self, mut term: stencil_term::Terminal) {
		self.wake_draft = None;
		if let Some(queue) = self.wake_input.as_ref().filter(|q| q.pending()) {
			if !queue.direct_input(&term) {
				term.defer_input(Some(Box::new(queue.clone())));
			}
		} else {
			self.wake_input = None;
		}
		self.term = Some(term);
	}

	/// Whether newer grid input must wait behind the edits made before the live
	/// mirror arrived.
	pub(crate) fn handing_over(&self) -> bool {
		!self.hibernated && self.wake_input.as_ref().is_some_and(WakeQueue::pending)
	}

	/// Only the intended chat can show held input, never a prerequisite
	/// dialog or a terminal login.
	pub(crate) fn preview_queue(&self) -> Option<WakeQueue> {
		let queue = self.wake_input.as_ref()?;
		if self.hibernated || self.restarting || !self.term.as_ref()?.deferring_input() {
			return None;
		}
		if let Some(target) = &queue.0.read().target
			&& self.reported_chat().as_ref() != Some(target)
		{
			return None;
		}
		Some(queue.clone())
	}

	/// Arm one window timer while a replacement has not shown its first surface.
	pub(crate) fn watch_startup(&self, due: f64) -> bool {
		if self.restarting || self.hibernated || self.waking {
			return false;
		}
		let Some(input) = &self.wake_input else {
			return false;
		};
		let mut queue = input.0.write();
		if queue.saw_surface || queue.items.is_empty() || queue.startup_due.is_some() {
			return false;
		}
		queue.startup_due = Some(due);
		true
	}

	/// Release a terminal-only program after a bounded wait. An old timer
	/// cannot expire a newer handover or interrupt terminal authentication.
	pub(crate) fn expire_startup(&mut self, now: f64) -> bool {
		if self.restarting
			|| self.hibernated
			|| self.waking
			|| !self.wake_input.as_ref().is_some_and(|input| {
				let queue = input.0.read();
				!queue.saw_surface && queue.startup_due.is_some_and(|due| now >= due)
			})
			|| self
				.term
				.as_ref()
				.is_none_or(|t| t.screen().surfaces().live().is_some())
		{
			return false;
		}
		self.recover_wake_input();
		true
	}

	/// Whether the program on `screen` takes a caption as a bracketed paste:
	/// it reads pastes itself (mode 5522) and takes bracketed ones too (mode
	/// 2004).
	pub(crate) const fn brackets_caption(screen: &stencil_term::Screen) -> bool {
		screen.paste_events() && screen.bracketed_paste()
	}

	/// What types `text`, the caption of files just pasted, into the program
	/// on `screen` that [`Self::brackets_caption`]; `None` for any other. Its
	/// control codes go as their symbols: written as input, the text has
	/// nothing else to keep them from ending the bracket.
	pub(super) fn caption_input(screen: &stencil_term::Screen, text: &str) -> Option<Vec<u8>> {
		Self::brackets_caption(screen)
			.then(|| stencil_term::encode_paste(&crate::paste::replace_controls(text), true))
	}

	/// A dialog can be the prerequisite for the editor becoming sendable.
	/// Its keystrokes and pastes must go to it, never into a pending prompt.
	pub(crate) fn prerequisite(surface: &stencil_term::Surface) -> bool {
		use stencil_term::surface::{Kind, part};
		let doc = surface.doc();
		if doc
			.focus()
			.and_then(|id| doc.get(id))
			.is_some_and(|field| !part::in_prompt_composer(doc, field))
		{
			return true;
		}
		if doc.get("layer").is_some_and(|layer| {
			doc.children(layer).any(|n| {
				n.kind() != Kind::Toast
					&& n.prop("modal").and_then(serde_json::Value::as_bool) != Some(false)
			})
		}) {
			return true;
		}
		fn dialog(doc: &stencil_term::surface::Document, node: &stencil_term::Node) -> bool {
			node.role() == Some("omp.dock.dialog")
				|| part::asks(node)
				|| doc.children(node).any(|child| dialog(doc, child))
		}
		doc.get("dock").is_some_and(|dock| dialog(doc, dock))
	}

	/// Delivers held input against the resumed program's actual editor, even
	/// without a mounted view.
	pub(super) fn replay_wake_input(&mut self) -> bool {
		use serde_json::{Value, json};
		use stencil_term::surface::{Kind, part};
		if self.restarting || self.waking || !self.handing_over() {
			return false;
		}
		let unsendable = self.unsendable();
		let queue = self.wake_input.as_ref().expect("handing over");
		let Some(term) = &mut self.term else {
			return false;
		};
		// A launcher can print warnings before opening the chat. Only a
		// marked shell prompt, exit, or the startup deadline ends the wait.
		// Check shell prompt return before `direct_input` so an agent that
		// showed a surface and then exited back to its integrated shell
		// recovers queued submissions immediately instead of leaving them armed.
		if term.screen().surfaces().live().is_none() && term.screen().shell_prompt_ready() {
			self.recover_wake_input();
			return true;
		}
		// Keep the blank startup screen behind the draft, but allow a
		// foreground login to take input once the program closed its surface.
		if queue.direct_input(term) {
			if term.deferring_input() {
				term.defer_input(None);
				return true;
			}
			return false;
		}
		if !term.deferring_input() {
			term.defer_input(Some(Box::new(queue.clone())));
		}
		if unsendable {
			return false;
		}
		let surfaces = term.screen().surfaces();
		let Some(surface) = surfaces
			.live()
			.filter(|s| s.listens() && s.state() == stencil_term::SurfaceState::Live)
		else {
			return false;
		};
		let doc = surface.doc();
		let editor = doc.focus().and_then(|id| doc.get(id)).filter(|field| {
			field.kind() == Kind::Editor
				&& part::in_prompt_composer(doc, field)
				&& !["readonly", "disabled", "hidden"]
					.iter()
					.any(|p| field.prop(p).and_then(Value::as_bool) == Some(true))
		});
		if editor.is_none() && queue.needs_editor() {
			return false;
		}
		let sf = surface.id().to_owned();
		let send = surfaces.features().send;
		let id = editor.map(|n| n.id().to_owned());
		let epoch = editor.map(|n| doc.node_epoch(n));
		let composer = editor.and_then(|field| {
			std::iter::successors(Some(field), |node| node.parent().and_then(|id| doc.get(id)))
				.find(|node| part::composer(node) == Some("composer") && !part::asks(node))
				.map(|node| node.id().to_owned())
		});
		// A daemon restores the saved draft before announcing this screen.
		// Replace that text (not the old editor id, nor an assumed empty draft).
		let mut len = editor.map_or(0, |n| n.text().encode_utf16().count());
		let target = queue.0.write().target.take();
		if let Some(target) = target
			&& self.reported_chat().as_ref() != Some(&target)
		{
			self.recover_wake_input();
			return true;
		}
		let term = self.term.as_mut().expect("live editor");
		term.defer_input(None);
		let mut inputs = self
			.wake_input
			.take()
			.expect("held input")
			.take()
			.into_iter();
		while let Some(input) = inputs.next() {
			match input {
				WakeInput::Draft { text, cursor, submit, .. } => {
					let caret = text[..cursor].encode_utf16().count();
					let edit = json!({
						"ev":"edit", "sf":sf, "id":id, "len":len, "from":0, "to":len,
						"text":text, "cursor":caret
					});
					term.respond(|s| s.surface_event(&edit));
					if submit {
						if send {
							let event = json!({"ev":"send", "sf":sf, "id":id, "text":text});
							term.respond(|s| s.surface_event(&event));
						} else {
							let _ = term.press(stencil_term::Key::Enter, stencil_term::Mods::EMPTY);
						}
						len = 0;
					} else {
						len = text.encode_utf16().count();
					}
					if let (Some(epoch), Some(node)) = (epoch, &id)
						&& let Some(typed) = inputs
							.as_slice()
							.iter()
							.map(|input| input.typing().map(str::to_owned))
							.collect::<Option<Vec<_>>>()
					{
						self.wake_draft = Some(Box::new(tern_surface::view::Replay {
							epoch,
							node: node.clone(),
							text: (!submit).then_some(text),
							cursor,
							typed,
						}));
					}
				},
				WakeInput::Action(mut event) => {
					event["sf"] = Value::String(sf.clone());
					term.respond(|s| s.surface_event(&event));
				},
				WakeInput::Move(dir) => {
					if let Some(composer) = &composer {
						let event = json!({
							"ev": "action", "sf": sf, "id": composer, "act": "session.move", "value": dir,
						});
						term.respond(|s| s.surface_event(&event));
					}
				},
				WakeInput::Bytes(bytes) => term.write(&bytes),
				WakeInput::Paste(text, flavors) => term.paste(&text, flavors),
				WakeInput::Caption(text) => match Self::caption_input(term.screen(), &text) {
					Some(input) => term.write(&input),
					None => term.paste(&text, Vec::new()),
				},
			}
		}
		true
	}
}

/// What a sleeping pane's daemon showed of it
/// ([`Update::Hibernated`](crate::daemon::client::Update::Hibernated)): enough
/// to draw it again without asking.
pub struct HibernatedMeta {
	/// Generation of the archive on the daemon.
	pub snapshot:         u64,
	/// Monotonic counter bumped whenever the frozen mirror is rebuilt or
	/// refreshed (even for the same snapshot) so cold Find restarts cleanly.
	pub mirror_gen:       u64,
	/// The title its program set last.
	pub title:            String,
	/// Its working directory.
	pub cwd:              String,
	/// Columns of its frozen screen.
	pub cols:             u16,
	/// Rows of its frozen screen.
	pub rows:             u16,
	/// The session file of the omp it ran.
	pub omp_session_file: Option<String>,
	/// Its frozen surface's header ([`stencil_term::FrozenSurfaceHeader`]),
	/// empty when it had none.
	pub header:           bytes::Bytes,
	/// Its frozen screen ([`stencil_term::Screen::restore`]).
	pub tail_screen:      bytes::Bytes,
	/// Chunks already embedded in the tail screen, in archive order.
	pub loaded:           Vec<u32>,
	/// The pane's terminal was rebuilt from this as it came back into sight
	/// ([`Session::hydrate_hibernated_pane`]); its daemon's own answer may
	/// still follow.
	pub rebuilt:          bool,
}

impl HibernatedMeta {
	/// Whether a terminal built from `other` shows what one built from this
	/// does.
	pub(super) fn shows_as(&self, other: &Self) -> bool {
		self.snapshot == other.snapshot
			&& (self.cols, self.rows) == (other.cols, other.rows)
			&& self.loaded == other.loaded
			&& self.header == other.header
			&& self.tail_screen == other.tail_screen
	}
}

/// Where a pane works: its directory, the host that reported it, and
/// whether its shell did.
#[derive(Clone)]
pub struct WorkDir {
	/// The working directory: where it started, then what the shell reports
	/// (OSC 7), or, with no shell reporting it (an agent), where its daemon
	/// sees its program work.
	pub path:     PathBuf,
	/// The host that reported `cwd` when it isn't this machine (`ssh` in the
	/// pane, or a remote host's shell): `cwd` names a directory there.
	pub host:     Option<String>,
	/// The shell reported its directory (OSC 7) at least once; otherwise
	/// `cwd` is where it started or where its program moved.
	pub reported: bool,
}

/// The commands a pane's shell reported: the one running, the ones that
/// finished, and the chat session handle they carried.
pub struct PaneCommands {
	/// Monotonic identity of the latest shell-reported command start.
	pub generation:     u64,
	/// Identity of the command in `last`, never inferred from its text.
	pub finished:       Option<u64>,
	/// The command running now.
	pub running:        Option<Running>,
	/// The last command that finished.
	pub last:           Option<Finished>,
	/// The commands that finished, newest first ([`Self::last`] the first),
	/// at most [`RAN`]: the Last command widget's card lists them.
	pub ran:            VecDeque<Ran>,
	/// When the running command started, on the wall clock, and where its
	/// output starts in the scrollback ([`stencil_term::Screen::command_row`]).
	pub run_mark:       Option<(jiff::Timestamp, Option<u64>)>,
	/// The running command reported its status or progress at least once,
	/// so what it says, not its lifetime, says whether it works
	/// ([`Pane::busy`]).
	pub reports:        bool,
	/// Chat session handle tracked from OSC 1337 user variables across OSC 133
	/// command boundaries (`shell_events`).
	pub(super) handles: shell_events::HandleTracker,
}

/// A pane's agent: what an agent block runs and the prompt handed to it.
pub struct AgentTurn {
	/// What the login shell runs; `None` for an interactive shell.
	pub command:            Option<String>,
	/// The opener excluded this command from agent detection.
	pub no_agent:           bool,
	/// An agent prompt queued or submitted before its program said it took
	/// it up (working or blocked).
	pub pending:            bool,
	/// A window-owned agent prompt, handed to its program once input is ready.
	pub(crate) prompt:      Option<crate::plugins::ops::agents::QueuedPrompt>,
	/// Why a queued prompt cannot be delivered; reported by agent list/wait.
	pub error:              Option<String>,
	/// Carly prompted the agent's turn, queued or under way. A user prompt or
	/// the program leaving work clears it ([`Pane::carly_working`]).
	pub carly_turn:         bool,
	/// A chat agent started in it ([`Pane::starting_chat`]) and its composer
	/// has not taken a submission since: a Return typed meanwhile waits
	/// (`view::composer::holds`).
	pub launching:          bool,
	/// The omp session file its daemon listed it with (`omp_session_file`)
	/// as the window attached, or again after its link came back, or that
	/// the window it moved from knew: what an omp that reported its session
	/// before this window saw its output runs (`Pane::omp_session`).
	pub listed_omp_session: Option<String>,
	/// The `tern acp` chat its daemon listed it with, as
	/// `listed_omp_session` is for omp (`Pane::acp_session`).
	pub listed_acp_session: Option<String>,
}

/// What a pane's program signalled: alerts, bells, finished turns and
/// progress.
pub struct PaneSignals {
	/// The newest unseen [`Alert`] (the inbox keeps the rest).
	pub alert:           Option<Alert>,
	/// Bells rung so far (the view flashes when it grows).
	pub bells:           u32,
	/// Pieces of work its program said it finished so far (OSC 7501
	/// `done`; the view closes the edge ring when it grows).
	pub turns:           u32,
	/// The composer should not highlight a failure from the current status
	/// after it has been seen. A new status resets this.
	pub failure_seen:    bool,
	/// When its program's status ([`Pane::state`]) last changed
	/// ([`stencil_time::clock::now`]: pinned in headless runs); `None` before
	/// it said any or once it cleared it. The Agents widget's card tells how
	/// long each agent has been working or waiting.
	pub since:           Option<jiff::Timestamp>,
	/// Progress the program reported (OSC 9;4): state and percent.
	pub progress:        Option<(ProgressState, u8)>,
	/// Its program said so itself (OSC 7501) when it last failed out of
	/// sight, not its progress alone (OSC 9;4): what lets its tab say it.
	pub said_failed:     bool,
	/// The password prompt its program rests at ([`password`]).
	#[cfg(native)]
	pub(super) password: Option<password::Prompt>,
	/// The status records the poll last read for the tab's line
	/// ([`Records::revision`]), while [`Settings::tab_activity`] shows it.
	pub(super) records:  u64,
	/// What the line could read of them ([`crate::attention::line_hash`]).
	pub(super) line:     u64,
	/// The state of its program's status reports as plugins last heard it
	/// ([`PaneSignals::report`]) and read it (`cx.session:panes()`), so the
	/// two always agree.
	pub status:          AttentionState,
}

impl PaneSignals {
	/// Takes `state` as what the program of pane `pane` reports now; the
	/// event telling plugins when that is another state.
	pub(super) fn report(
		&mut self,
		pane: u64,
		state: AttentionState,
	) -> Option<crate::plugins::Event> {
		(std::mem::replace(&mut self.status, state) != state)
			.then_some(crate::plugins::Event::StatusChanged { pane, state })
	}
}

/// What views other than a pane's surface views read of its program's
/// surfaces: the live surface, its title (the pane's label), the program's
/// name, whether it listens, whether it speaks omp, the structured prompt
/// its waiting status asks and, while the tabs show it, its step. A surface
/// frame changing none of them changes only the pane's screen
/// ([`Session::poll`]).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SurfaceFacts {
	/// Surface handles belong to this terminal, even across a pane reconnect.
	pub(super) screen:    u64,
	/// The live surface.
	pub(super) live:      Option<stencil_term::SurfaceId>,
	/// Its title.
	pub(super) title:     Option<String>,
	/// The program's name.
	pub(super) app:       Option<String>,
	/// The program listens.
	pub(super) listening: bool,
	/// The live surface speaks omp.
	pub(super) omp:       bool,
	/// The question, approval or plan its blocked status waits on.
	pub(super) prompt:    Option<attention::Prompt>,
	/// Its [`silent_step`], while
	/// [`Settings::tab_activity`](crate::settings::Settings) shows it.
	pub(super) step:      Option<String>,
}

impl SurfaceFacts {
	/// What `term`'s surfaces show now; `tab_activity`: the setting.
	pub(super) fn of(term: &Terminal, tab_activity: bool) -> Self {
		let surfaces = term.screen().surfaces();
		let live = surfaces.live();
		Self {
			screen:    term.screen_id(),
			live:      live.map(stencil_term::Surface::key),
			title:     live
				.and_then(stencil_term::Surface::title)
				.map(str::to_owned),
			app:       surfaces.app().map(str::to_owned),
			listening: surfaces.listening(),
			omp:       live.is_some_and(stencil_term::Surface::speaks_omp),
			prompt:    Self::prompt(term),
			step:      tab_activity.then(|| silent_step(term.screen())).flatten(),
		}
	}

	/// The structured prompt a blocked program asks, if any.
	fn prompt(term: &Terminal) -> Option<attention::Prompt> {
		let screen = term.screen();
		if screen.status().current()?.state != State::Blocked {
			return None;
		}
		attention::prompt_all(screen, "")
	}

	/// Whether `term` still shows these. Allocates only to read the prompt of
	/// a blocked program and, with `tab_activity`, the step of a working one.
	pub(super) fn holds(&self, term: &Terminal, tab_activity: bool) -> bool {
		let surfaces = term.screen().surfaces();
		let live = surfaces.live();
		self.screen == term.screen_id()
			&& self.live == live.map(stencil_term::Surface::key)
			&& self.title.as_deref() == live.and_then(stencil_term::Surface::title)
			&& self.app.as_deref() == surfaces.app()
			&& self.listening == surfaces.listening()
			&& self.omp == live.is_some_and(stencil_term::Surface::speaks_omp)
			&& self.prompt == Self::prompt(term)
			&& self.step == tab_activity.then(|| silent_step(term.screen())).flatten()
	}
}

/// The step on the open chat's working row
/// ([`crate::agent_snapshot::working_step`]) while its program reports that
/// it works but not at what, as omp does. An empty string means the chat
/// has no specific step. Keep that distinct from `None` in `SurfaceFacts`:
/// the tabs can start showing the step between frames, when the setting
/// changes or a status message clears.
fn silent_step(screen: &stencil_term::Screen) -> Option<String> {
	if !attention::works_silently(screen.status()) {
		return None;
	}
	let chat = crate::agent_snapshot::chat_surface(screen).filter(|chat| chat.is_open())?;
	Some(crate::agent_snapshot::working_step(chat.doc()).unwrap_or_default())
}

/// A chat agent's `hello` name. Protocol names are usually lowercase:
/// don't allocate a normalized name on every window observation.
fn chat_hello(name: &str) -> bool {
	let lower;
	let name = if name
		.bytes()
		.any(|b| b.is_ascii_uppercase() || !b.is_ascii())
	{
		lower = name.to_lowercase();
		&lower
	} else {
		name
	};
	program::Program::named(name).is_chat_agent()
}

/// A [`Pane::program_title`] verdict on whether a title only names the
/// pane's directory, and the fields it read.
pub(super) struct Echo {
	/// The title.
	pub(super) title:    String,
	/// The directory.
	pub(super) cwd:      PathBuf,
	/// The host that reported the directory.
	pub(super) cwd_host: Option<String>,
	/// The title only names the directory.
	pub(super) echoes:   bool,
}

impl Pane {
	/// A block about to start in `cwd`, running `command` (`None`: the
	/// shell).
	pub(super) fn new(id: u64, cwd: PathBuf, command: Option<String>) -> Self {
		Self {
			id,
			agent: AgentTurn {
				command,
				no_agent: false,
				pending: false,
				prompt: None,
				error: None,
				carly_turn: false,
				launching: false,
				listed_omp_session: None,
				listed_acp_session: None,
			},
			commands: PaneCommands {
				handles:    shell_events::HandleTracker::new(),
				running:    None,
				generation: 0,
				finished:   None,
				last:       None,
				ran:        VecDeque::new(),
				run_mark:   None,
				reports:    false,
			},
			term: None,
			dir: WorkDir { path: cwd, host: None, reported: false },
			folder_of: None,
			title: String::new(),
			surfaced: false,
			exited: None,
			error: None,
			program_lost: false,
			signals: PaneSignals {
				alert:                   None,
				bells:                   0,
				turns:                   0,
				failure_seen:            false,
				since:                   None,
				progress:                None,
				said_failed:             false,
				#[cfg(native)]
				password:                None,
				records:                 0,
				line:                    0,
				status:                  AttentionState::Idle,
			},
			ended: None,
			body: Body::Program,
			note: None,
			plugin: None,
			tmux: None,
			end_on_success: false,
			reopens: None,
			shell: String::new(),
			direct: None,
			echo: RefCell::new(None),
			place: RefCell::new(None),
			surface_facts: None,
			hibernated: false,
			restarting: false,
			restart_id: None,
			instance: 0,
			waking: false,
			keep_awake: false,
			can_sleep: false,
			wake_error: None,
			hibernate_meta: None,
			pending_chunks: stencil_hash::HashSet::default(),
			wake_input: None,
			wake_draft: None,
			unsent: None,
			show_unsent: false,
			unsent_lost: false,
			unsent_shown: None,
			cold_search: None,
			notes: PaneNotes::default(),
			git_annotations: git::annotations::Annotations::default(),
			front: super::front::Front::default(),
		}
	}

	/// A browser block showing `tabs`, in `cwd` (the directory of the pane
	/// it opened beside).
	pub(super) fn browser(id: u64, cwd: PathBuf, tabs: Tabs) -> Self {
		Self { body: Body::Browser(tabs), ..Self::new(id, cwd, None) }
	}

	/// A file block showing `block`'s file, in the file's directory.
	pub(super) fn file_block(id: u64, block: FileBlock) -> Self {
		let cwd = block.file.dir();
		Self { body: Body::File(Box::new(block)), ..Self::new(id, cwd, None) }
	}

	/// Every program status record, including completed work after exit.
	pub fn statuses(&self) -> Option<&Records> {
		Some(
			self
				.term
				.as_ref()
				.or(self.ended.as_ref())?
				.screen()
				.status(),
		)
	}

	/// The record its program says most with (OSC 7501, or its `OSC 9;4`
	/// progress standing in: [`stencil_term::status`]), also after it
	/// exited.
	pub fn status(&self) -> Option<&Record> {
		self.statuses()?.current()
	}

	/// Observes the live or last screen's published facts without taking its
	/// parser's lease.
	pub(crate) fn with_screen_summary<T>(&self, read: impl FnOnce(ScreenSummary<&str>) -> T) -> T {
		match self.term.as_ref().or(self.ended.as_ref()) {
			Some(term) => term.with_screen_summary(read),
			None => read(ScreenSummary::default()),
		}
	}

	/// What its program says it is doing ([`Pane::status`]).
	pub fn state(&self) -> Option<State> {
		self.with_screen_summary(|summary| summary.status.map(|(state, _)| state))
	}

	/// Progress for pane chrome and inspection: OSC 7501 takes precedence
	/// over legacy progress, including when it clears or omits a percentage.
	pub fn progress(&self) -> Option<(ProgressState, u8)> {
		let records = self.statuses();
		if !records.is_some_and(Records::reported) {
			return self.signals.progress;
		}
		let record = records?.current()?;
		let state = match record.state {
			State::Working if record.progress.is_some() => ProgressState::Set,
			State::Working => ProgressState::Indeterminate,
			State::Blocked => ProgressState::Paused,
			State::Error => ProgressState::Error,
			State::Idle | State::Done => return None,
		};
		Some((state, record.progress.unwrap_or(0)))
	}

	/// Whether its program says it is mid-work: working, or blocked on the
	/// user. A sleeping pane's does not.
	pub fn working(&self) -> bool {
		!self.hibernated && self.state().is_some_and(State::under_way)
	}

	/// The step its chat shows while it works without saying at what
	/// ([`crate::agent_snapshot::working_step`]).
	pub fn step(&self) -> Option<String> {
		silent_step(self.term.as_ref()?.screen()).filter(|step| !step.is_empty())
	}

	/// Whether it works: while the running command reports its status (omp
	/// rests between turns), whether that says it is mid-work; else whether a
	/// command runs at all. A sleeping pane's does not.
	pub fn busy(&self) -> bool {
		!self.hibernated
			&& (self.working() || (self.commands.running.is_some() && !self.commands.reports))
	}

	/// Whether its agent works on the prompt Carly handed it: the turn is
	/// hers ([`Pane::carly_turn`]), delivered, and its program says it is
	/// mid-work. The view gives it the edge glow (stage.css `.tn-glow`).
	pub fn carly_working(&self) -> bool {
		self.agent.carly_turn && self.agent.prompt.is_none() && self.working()
	}

	/// Whether its program stopped to ask for a password that nobody saw it
	/// ask for or answered yet (`agents.notify_password`).
	pub const fn awaits_password(&self) -> bool {
		#[cfg(native)]
		{
			matches!(self.signals.password, Some(prompt) if prompt.waits())
		}
		#[cfg(wasm)]
		{
			false
		}
	}

	/// Whether it is an agent, however it started: an agent block (it runs
	/// [`Pane::command`]), or a shell running omp or Hermes now, typed at its
	/// prompt by the user or Carly. They are known by their surface `hello` or
	/// the running command line, never by a title that may outlive it. Agents
	/// wear the Agent chip, and Carly prompts them through `cx.agents` (both
	/// speak omp's chat vocabulary and the TSP `send` feature), as is any
	/// program whose live surface is a chat. A plugin block is one exactly
	/// while its live surface is a chat. A sleeping pane that ran omp stays
	/// one whether or not the window holds its terminal. An explicit
	/// opt-out takes precedence over all these signals.
	pub fn is_agent(&self) -> bool {
		if self.agent.no_agent {
			return false;
		}
		if self.body.is_program() && self.plugin.is_none() && self.agent.command.is_some() {
			return true;
		}
		self.omp_asleep() || self.with_agent_summary(|_| ()).is_some()
	}

	/// Whether an omp chat sleeps in it, whether or not the window holds its
	/// terminal.
	pub fn omp_asleep(&self) -> bool {
		self
			.hibernate_meta
			.as_ref()
			.is_some_and(|m| m.omp_session_file.is_some())
	}

	/// Classifies the pane and observes the very same parse. Only a live
	/// terminal identifies an agent through its surfaces; an agent block
	/// that exited can still have a chat transcript and a final status.
	pub(crate) fn with_agent_summary<T>(
		&self,
		read: impl FnOnce(ScreenSummary<&str>) -> T,
	) -> Option<T> {
		if self.agent.no_agent || !self.body.is_program() {
			return None;
		}
		self.with_screen_summary(|summary| {
			let live = self.term.is_some();
			let chat = live && summary.live_chat;
			let agent = if self.plugin.is_some() {
				chat
			} else {
				self.agent.command.is_some()
					|| chat
					|| (live && summary.app.is_some_and(chat_hello))
					|| self
						.commands
						.running
						.as_ref()
						.is_some_and(|r| program::Program::of_line(&r.line).is_chat_agent())
			};
			agent.then(|| read(summary))
		})
	}

	/// Whether a chat agent is starting in it: an agent block, or a command
	/// line running omp or Hermes ([`program::Program::launches_chat`]),
	/// whose program is alive, shows no surface yet and draws no frames in
	/// the cells either: one drawing them (omp's terminal interface) reads
	/// its keys from the pty and never shows the surface that would end the
	/// hold. Its grid holds the typing meanwhile (`view::composer::holds`).
	pub fn starting_chat(&self) -> bool {
		if !self.body.is_program()
			|| self.hibernated
			|| self.plugin.is_some()
			|| self.exited.is_some()
			|| self.error.is_some()
		{
			return false;
		}
		let Some(term) = self.term.as_ref() else {
			return false;
		};
		let Some(line) = self
			.commands
			.running
			.as_ref()
			.map(|r| r.line.as_str())
			.or(self.agent.command.as_deref())
		else {
			return false;
		};
		// The summary before lexing the line: it rules out every chat that
		// shows its surface or draws already.
		term.with_screen_summary(|summary| !summary.live && !summary.drew)
			&& program::Program::launches_chat(line)
	}

	/// Whether its terminal is only an outline of its program's screen
	/// ([`Session::outline_pane`]).
	pub fn outlined(&self) -> bool {
		self
			.term
			.as_ref()
			.is_some_and(|term| term.with_screen_summary(|s| s.outline))
	}

	/// Whether its terminal is the outline of a chat or another surface
	/// ([`Self::outlined`]): the cells are a shell's screen, but none of what
	/// the program shows.
	pub fn unloaded(&self) -> bool {
		self.term.as_ref().is_some_and(|term| {
			term.with_screen_summary(|s| s.outline && (s.live || s.chat_doc.is_some()))
		})
	}

	/// Whether its live surface is a chat session
	/// ([`stencil_term::Surface::chat`]).
	pub(crate) fn chat_surface(&self) -> bool {
		self
			.term
			.as_ref()
			.is_some_and(|term| term.with_screen_summary(|summary| summary.live_chat))
	}

	/// Carly typed a prompt into it and submitted it (`send_input`,
	/// `cx:run`): on an agent the turn is hers, as through `cx.agents:ask`,
	/// so it glows while it works on it ([`Pane::carly_working`]).
	pub fn carly_prompted(&mut self) {
		if self.is_agent() {
			self.agent.pending = true;
			self.agent.carly_turn = true;
		}
	}

	/// Whether closing it ends more than an idle shell: its program is alive
	/// and runs a command or names itself something other than a shell (an
	/// editor that set its title). A program that reports its status, omp
	/// (which rests between turns, also before this window saw a report) and
	/// a plugin block count only while they say they are mid-work: an agent
	/// that finished its turn is idle. A program whose open surface says
	/// `closable:true` never counts.
	pub fn runs_program(&self) -> bool {
		use program::Program;
		if !self.body.is_program()
			|| self.hibernated
			|| self.exited.is_some()
			|| self.error.is_some()
			|| self
				.term
				.as_ref()
				.is_some_and(|t| t.screen().surfaces().closable())
		{
			return false;
		}
		if self.plugin.is_some() {
			return self.working();
		}
		let program = Program::of(self);
		if self.commands.reports || program == Program::Omp || self.chat_surface() {
			return self.working();
		}
		self.commands.running.is_some() || self.agent.command.is_some() || program != Program::Shell
	}

	/// A browser block's shown page.
	pub fn page(&self) -> Option<&Page> {
		self.tabs().map(Tabs::shown)
	}

	/// A browser block's shown page, mutably.
	pub fn page_mut(&mut self) -> Option<&mut Page> {
		self.tabs_mut().map(Tabs::shown_mut)
	}

	/// A browser block's tabs.
	pub const fn tabs(&self) -> Option<&Tabs> {
		match &self.body {
			Body::Browser(tabs) => Some(tabs),
			_ => None,
		}
	}

	/// A browser block's tabs, mutably.
	pub const fn tabs_mut(&mut self) -> Option<&mut Tabs> {
		match &mut self.body {
			Body::Browser(tabs) => Some(tabs),
			_ => None,
		}
	}

	/// A file block's state.
	pub fn file(&self) -> Option<&FileBlock> {
		match &self.body {
			Body::File(file) => Some(file),
			_ => None,
		}
	}

	/// A file block's state, mutably.
	pub fn file_mut(&mut self) -> Option<&mut FileBlock> {
		match &mut self.body {
			Body::File(file) => Some(file),
			_ => None,
		}
	}

	/// The title the program set, unless it only restates the working
	/// directory (a shell's `user@host:~/dir`), which the crumbs already show.
	///
	/// A program speaking the surface protocol (omp) names its session in
	/// the title, so that title stands even when it reads like a directory,
	/// and until it sets one the title its surface opened with stands in.
	pub fn title(&self) -> Option<Cow<'_, str>> {
		match &self.body {
			Body::Browser(tabs) => {
				return Some(tabs.shown().title.trim())
					.filter(|t| !t.is_empty())
					.map(Cow::Borrowed);
			},
			Body::File(file) => return Some(Cow::Borrowed(file.name())),
			Body::Procs(_) => return Some(Cow::Borrowed(procs::TITLE)),
			Body::Git(block) => return Some(Cow::Borrowed(block.name())),
			Body::Sqlite(block) => return Some(Cow::Borrowed(block.name())),
			Body::Notebook(block) => return Some(Cow::Borrowed(block.name())),
			Body::Board(block) => return Some(Cow::Borrowed(block.name())),
			Body::Canvas(_) => return Some(Cow::Borrowed(canvas::TITLE)),
			Body::Screen(_) => return Some(Cow::Borrowed(screen::TITLE)),
			Body::Profile(block) => return Some(Cow::Borrowed(&block.process)),
			Body::Disasm(block) => return Some(Cow::Borrowed(block.name())),
			Body::Carly => return Some(Cow::Borrowed(carly::TITLE)),
			Body::Workplane(_) => return Some(Cow::Borrowed(workplane::TITLE)),
			Body::Chooser => return Some(Cow::Borrowed(chooser::TITLE)),
			Body::Explorer(block) => return Some(Cow::Borrowed(block.name())),
			Body::GitHub(block) => return Some(Cow::Borrowed(block.name())),
			Body::Program => {},
		}
		self.program_title().or_else(|| {
			self
				.plugin
				.as_ref()
				.map(|p| Cow::Borrowed(p.title.as_str()))
		})
	}

	/// The card form of its [`title`](Self::title) (an omp session's
	/// `🧪 FLAKY: Fix flaky park tests`), whose icon its Deck tile wears.
	pub fn mark(&self) -> Option<mark::Mark<'_>> {
		self.title().and_then(mark::Mark::of_cow)
	}

	/// The glyph lists of blocks show for it: its body's, or a plugin
	/// block's own icon.
	pub fn icon(&self) -> stencil_icons::AnyIcon {
		match &self.plugin {
			Some(plugin) => tern_surface::icons::resolve(&plugin.icon)
				.unwrap_or_else(|| tern_icons::Icon::Puzzle.any()),
			None => self.body.icon().any(),
		}
	}

	/// [`Self::title`] of a pane running a program.
	pub(super) fn program_title(&self) -> Option<Cow<'_, str>> {
		let title = self.title.trim();
		// Asleep, an omp's title (the one its daemon showed it with) names
		// its session, as its surface did awake, though no surface listens.
		if !title.is_empty() && self.omp_asleep() {
			return Some(Cow::Borrowed(title));
		}
		if let Some(term) = self.term.as_ref() {
			let listened = term.with_screen_summary(|s| {
				if !s.listening {
					return None;
				}
				if !title.is_empty() {
					return Some(Some(Cow::Borrowed(title)));
				}
				Some(
					s.live_title
						.map(str::trim)
						.filter(|t| !t.is_empty())
						.map(|t| Cow::Owned(t.to_owned())),
				)
			});
			if let Some(found) = listened {
				return found;
			}
		}
		// The machine `cwd` is on: the host that reported it, else this one
		// (a remote host's pane, whose machine the pane doesn't know, takes
		// any).
		if title.is_empty() {
			return None;
		}
		let mut echo = self.echo.borrow_mut();
		let echoes = match &*echo {
			Some(e)
				if e.title == self.title && e.cwd == self.dir.path && e.cwd_host == self.dir.host =>
			{
				e.echoes
			},
			_ => {
				let here = hosts::on_this_machine(hosts::host_of(self.id));
				let names_cwd_host = |name: &str| match self.dir.host.as_deref() {
					Some(host) => hosts::same_host(name, host),
					None => !here || hosts::names_this_machine(name),
				};
				let echoes = echoes_dir(title, &self.dir.path, names_cwd_host);
				*echo = Some(Echo {
					title: self.title.clone(),
					cwd: self.dir.path.clone(),
					cwd_host: self.dir.host.clone(),
					echoes,
				});
				echoes
			},
		};
		(!echoes).then_some(Cow::Borrowed(title))
	}

	/// The session file of the omp it runs: the one omp reported since this
	/// window saw its output (the OSC 1337 user variable
	/// [`OMP_SESSION_VAR`](crate::daemon::OMP_SESSION_VAR)), else the one its
	/// daemon listed it with ([`Pane::listed_omp_session`]); `None` when
	/// neither said one.
	#[cfg(native)]
	pub fn omp_session(&self) -> Option<&str> {
		if let Some(shell_events::SessionHandle::Omp(file)) = &self.commands.handles.handle {
			return Some(file.as_str());
		}
		self
			.term
			.as_ref()
			.and_then(|t| {
				t.screen()
					.user_vars()
					.iter()
					.find(|(name, _)| name == shell_events::OMP_SESSION_VAR)
			})
			.and_then(|(_, file)| shell_events::parse_omp_session(file))
			.or(self.agent.listed_omp_session.as_deref())
	}

	/// The `<agent>:<session>` of the `tern acp` chat it runs: the one the
	/// chat reported since this window saw its output (the OSC 1337 user
	/// variable [`ACP_SESSION_VAR`](shell_events::ACP_SESSION_VAR)), else the
	/// one its daemon listed it with ([`Pane::listed_acp_session`]); `None`
	/// when neither said one. The screen's copy of the variable counts only
	/// in an agent block: in a shell it outlives the chat that set it.
	#[cfg(native)]
	pub fn acp_session(&self) -> Option<&str> {
		match &self.commands.handles.handle {
			Some(shell_events::SessionHandle::Acp(session)) => return Some(session.as_str()),
			// An omp started where a chat ended without taking its report back.
			Some(shell_events::SessionHandle::Omp(_)) => return None,
			None => {},
		}
		self
			.term
			.as_ref()
			.filter(|_| self.agent.command.is_some())
			.and_then(|t| {
				t.screen()
					.user_vars()
					.iter()
					.find(|(name, _)| name == shell_events::ACP_SESSION_VAR)
			})
			.and_then(|(_, session)| shell_events::parse_acp_session(session))
			.or(self.agent.listed_acp_session.as_deref())
	}

	/// Where the omp session it runs keeps its `local://` files, when this
	/// machine can read that directory: the pane and what it reports are
	/// both of this machine. omp keeps them beside the session file:
	/// `…/<session>.jsonl` has `…/<session>/local/`.
	#[cfg(desktop)]
	pub fn omp_local_dir(&self) -> Option<PathBuf> {
		if !hosts::on_this_machine(hosts::host_of(self.id)) || self.dir.host.is_some() {
			return None;
		}
		Some(
			shell_events::host_omp_session(self.omp_session()?)?
				.with_extension("")
				.join("local"),
		)
	}

	/// Whether the pane shows an omp chat: its program's live surface speaks
	/// omp's dialect ([`stencil_term::Surface::speaks_omp`]).
	pub fn shows_omp(&self) -> bool {
		self
			.term
			.as_ref()
			.is_some_and(|term| term.with_screen_summary(|summary| summary.live_omp))
	}

	/// Whether the pane shows a chat (omp's, an ACP agent's): its program's
	/// live surface is a chat session ([`stencil_term::Surface::chat`]),
	/// standing over the terminal's grid and scrollback.
	pub fn shows_chat(&self) -> bool {
		self.chat_surface()
	}

	/// What to call the pane: the program's [`title`](Self::title), else the
	/// running command, else an agent block's program, else the working
	/// directory's name, but at home a shell's (`zsh`): `~` alone names a
	/// tab too narrow to hit.
	pub fn label(&self) -> String {
		if let Some(title) = self.display_title() {
			return title.into_owned();
		}
		if let Some(web) = self.page() {
			return web.site();
		}
		if let Some(run) = self
			.commands
			.running
			.as_ref()
			.filter(|r| !r.line.is_empty())
		{
			return run.line.clone();
		}
		if let Some(program) = self
			.agent
			.command
			.as_deref()
			.and_then(|c| c.split_whitespace().next())
		{
			return program.to_owned();
		}
		if self.dir.path == home_dir()
			&& let Some(shell) = self.command_word()
		{
			return shell.to_owned();
		}
		dir_name(&self.dir.path)
	}

	fn display_title(&self) -> Option<std::borrow::Cow<'_, str>> {
		Some(match &self.body {
			Body::Procs(_) => stencil_i18n::tr!("cli.session_pane.processes"),
			Body::Canvas(_) => stencil_i18n::tr!("cli.session_pane.canvas"),
			Body::Screen(_) => stencil_i18n::tr!("cli.session_pane.screen"),
			Body::Carly => stencil_i18n::tr!("cli.session_pane.carly"),
			Body::Workplane(_) => stencil_i18n::tr!("cli.session_pane.workplane"),
			Body::Chooser => stencil_i18n::tr!("cli.session_pane.new_block"),
			Body::File(file) if file.is_note() && file.title.is_none() => {
				stencil_i18n::tr!("cli.session_pane.untitled_note")
			},
			_ => return self.title(),
		})
	}

	/// What a window title calls the pane (the studio layout's tabs and
	/// headers): the program's own
	/// [`title`](Self::title) when it set one, else its directory as `place`
	/// names it ([`place::Place::label`]) and the program — `~/Apps/web -
	/// zsh` at a prompt, `~: btop - btop` while a command runs.
	pub fn caption(&self, place: &str) -> String {
		if let Some(title) = self.display_title() {
			return title.into_owned();
		}
		if let Some(web) = self.page() {
			return web.site();
		}
		let base = |word: &str| word.rsplit('/').next().unwrap_or(word).to_owned();
		if let Some(line) = self
			.commands
			.running
			.as_ref()
			.map(|r| r.line.as_str())
			.filter(|l| !l.is_empty())
		{
			let program = base(line.split_whitespace().next().unwrap_or(line));
			return format!("{place}: {line} - {program}");
		}
		let program = self
			.agent
			.command
			.as_deref()
			.and_then(|c| c.split_whitespace().next())
			.unwrap_or_else(|| self.shell());
		if program.is_empty() {
			return place.to_owned();
		}
		format!("{place} - {}", base(program))
	}

	/// The name of the program in front: the running command's, else the
	/// block's command's, else the login shell's (`cargo`, `zsh`).
	pub fn program_name(&self) -> String {
		self
			.front_word()
			.unwrap_or_else(|| word_base(self.shell()))
			.to_owned()
	}

	/// The shell it runs: the one it started in on this machine, else (a
	/// remote host's, its daemon's to pick) this machine's login shell.
	pub(crate) fn shell(&self) -> &str {
		if self.shell.is_empty() {
			profile::shell()
		} else {
			&self.shell
		}
	}

	/// [`Self::program_name`] of a terminal block, borrowed (`cargo`,
	/// `codex`, `zsh` at the prompt); `None` in a block that runs no program
	/// (a file, git or browser block).
	pub fn command_word(&self) -> Option<&str> {
		if !matches!(self.body, Body::Program) {
			return None;
		}
		Some(self.front_word().unwrap_or_else(|| word_base(self.shell())))
			.filter(|word| !word.is_empty())
	}

	/// What a restart would replace. Another window can start a new command
	/// or replace the terminal without changing this pane's id.
	pub(crate) const fn restart_target(&self) -> (u64, u64, u64, bool) {
		(self.id, self.instance, self.commands.generation, self.hibernated)
	}

	/// The name of the program the block's own command runs (`claude` of
	/// `FOO=1 claude`); `None` in a login shell's pane.
	pub(crate) fn block_word(&self) -> Option<&str> {
		self
			.agent
			.command
			.as_deref()
			.and_then(command_word_of)
			.map(word_base)
	}

	/// The running command's name, else the block's command's.
	pub(super) fn front_word(&self) -> Option<&str> {
		self
			.commands
			.running
			.as_ref()
			.map(|r| r.line.as_str())
			.filter(|l| !l.is_empty())
			.or(self.agent.command.as_deref())
			.and_then(command_word_of)
			.map(word_base)
	}

	/// The arguments the block's shell `program` runs with: its
	/// [`profile::login_args`] (none for an empty program, whose daemon adds
	/// its own), then the agent command through it when there is one
	/// ([`profile::command_args`]).
	pub fn args(&self, program: &str) -> Vec<String> {
		let mut args = profile::login_args(program);
		if let Some(command) = &self.agent.command {
			args.extend(profile::command_args(program, command));
		}
		args
	}

	/// The terminal to scroll, search and select in: its program's, or a
	/// lost host's text ([`Self::keep_text`]), not the last screen of a
	/// program that exited.
	pub fn navigable(&self) -> Option<&Terminal> {
		let kept = || {
			self
				.ended
				.as_ref()
				.filter(|t| t.screen().local_navigation())
		};
		self.term.as_ref().or_else(kept)
	}

	/// [`Self::navigable`], to change.
	pub fn navigable_mut(&mut self) -> Option<&mut Terminal> {
		let kept = self
			.ended
			.as_mut()
			.filter(|t| t.screen().local_navigation());
		self.term.as_mut().or(kept)
	}

	/// Keeps the screen of a program whose host was lost, or runs it no more,
	/// to be read: it says nothing of what the program does now, its clocks
	/// stop at `clock`, and input goes nowhere.
	pub(super) fn keep_text(&mut self, clock: SurfaceClock) {
		let Some(mut lost) = self.term.take() else {
			return;
		};
		// Out of the terminal, whose worker may parse on what is left of the
		// output.
		let mut screen = std::mem::replace(lost.screen_mut(), stencil_term::Screen::new(1, 1));
		screen.set_surface_clock(clock.now_ms());
		screen.program_exited();
		screen.program_lost();
		let mut term = Terminal::remote(screen, Nowhere, &stencil_term::Inbox::new());
		term.set_local_navigation(true);
		self.ended = Some(term);
		self.unsent_shown = None;
	}

	/// Whether it shows the text of a lost host's program
	/// ([`Self::keep_text`]), not the last screen of one that exited.
	pub fn keeps_text(&self) -> bool {
		self
			.ended
			.as_ref()
			.is_some_and(|t| t.screen().local_navigation())
	}

	/// Takes the terminal its grid scrolls and selects in
	/// ([`Self::navigable`]). [`Self::give_back`] returns it.
	pub(crate) fn lend(&mut self) -> Option<Terminal> {
		self
			.term
			.take()
			.or_else(|| self.ended.take_if(|t| t.screen().local_navigation()))
	}

	/// Returns what [`Self::lend`] took.
	pub(crate) fn give_back(&mut self, term: Terminal) {
		// Awake, only a lost host's text navigates locally.
		if !self.hibernated && term.screen().local_navigation() {
			self.ended = Some(term);
		} else {
			self.term = Some(term);
		}
	}

	/// Whether a program runs (or is about to start) in the pane.
	pub const fn alive(&self) -> bool {
		self.exited.is_none() && self.error.is_none()
	}

	/// Whether the live terminal shows a prompt or its surface is listening,
	/// without taking the parser's screen.
	pub fn at_prompt(&self) -> bool {
		self
			.term
			.as_ref()
			.is_some_and(|term| term.with_screen_summary(|summary| summary.at_prompt))
	}
}

#[cfg(all(test, desktop))]
mod tests;
