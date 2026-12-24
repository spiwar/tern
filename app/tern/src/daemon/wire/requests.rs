//! Decode errors and the client-to-daemon [`Request`].

use super::*;

/// Why a payload did not decode to a message this build handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
	/// Not a message of this schema (bad protobuf, a value out of range, a
	/// required chain missing): the peer is broken; the connection ends.
	Malformed,
	/// A message kind or enum value this build does not know: a newer
	/// peer's. Ignore the frame.
	Unknown,
}

impl std::fmt::Display for DecodeError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::Malformed => "malformed daemon message",
			Self::Unknown => "daemon message of a newer protocol",
		})
	}
}

impl std::error::Error for DecodeError {}

/// What a window asks the daemon (not `Eq`: [`Request::Screen`] input
/// carries coordinates as floats).
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
	/// The first message: the window's protocol level.
	Hello {
		/// [`VERSION`] as the window knows it.
		version:  u32,
		/// Who is connecting, as the network service verified it; `None`
		/// from a local window (the daemon's own user).
		identity: Option<Identity>,
		/// What is connecting.
		kind:     ClientKind,
		/// The window whose structure and panes it shows or scripts (empty:
		/// the first window). Each window key has a structure of its own,
		/// and its panes' screens and output reach only that key's windows.
		window:   String,
		/// A window opening afresh (a launch, New Window), not reconnecting:
		/// when another of the daemon's machine's windows already shows
		/// `window` (or, for a numbered key, its structure waits to reopen),
		/// it gets a key of its own (a launch's first window: first the key
		/// of a window of this machine that left without closing for good),
		/// which [`Reply::Welcome`]'s `window` names; another machine's
		/// window showing it is mirrored.
		fresh:    bool,
		/// A window that shows every window's sessions at once (a phone,
		/// [`EVERY_LEVEL`]): it is welcomed with every window key's
		/// structure together, hears every window key's panes, and its
		/// edits go back into each key's structure; `window` is only where
		/// what it starts goes first. An older daemon shows it the window
		/// `window`.
		every:    bool,
	},
	/// Start a program in a new pane.
	Spawn(Spawn),
	/// Replace the current program atomically, asleep or awake
	/// ([`HIBERNATE_LEVEL`]).
	RestartPane {
		/// The requester's correlation id for this restart.
		id:    u64,
		/// The new program and the pane it replaces.
		spawn: Spawn,
	},
	/// Input for pane `pane`'s program.
	Input {
		/// The pane.
		pane:  u64,
		/// Bytes to write.
		bytes: Bytes,
	},
	/// Resize pane `pane`'s pseudoterminal.
	Resize {
		/// The pane.
		pane:   u64,
		/// Columns.
		cols:   u16,
		/// Rows.
		rows:   u16,
		/// Pixel width of the grid.
		width:  u16,
		/// Pixel height of the grid.
		height: u16,
	},
	/// End pane `pane`'s program and forget it.
	Kill {
		/// The pane.
		pane: u64,
	},
	/// Clear pane `pane`'s screen and scrollback and have its program
	/// redraw: the clear reaches every window as [`Reply::Output`], after
	/// the output before it.
	Clear {
		/// The pane.
		pane: u64,
	},
	/// Show window `@window` of the tmux session the tmux client running in
	/// pane `pane` shows, as a click on its status line would (level 32).
	TmuxWindow {
		/// The pane the tmux client runs in.
		pane:   u64,
		/// The tmux window's `@` number.
		window: u32,
	},
	/// Make the tmux pane daemon pane `pane` mirrors ([`TmuxOverlay`]) the
	/// active pane of its window, as a click into it would (level 32).
	TmuxPane {
		/// The daemon pane mirroring the tmux pane.
		pane: u64,
	},
	/// The sessions, tabs and splits as the window now has them (opaque to
	/// the daemon but for its `panes` ids, JSON): kept as the structure of
	/// the sender's window key and relayed to that key's other windows.
	Layout(String),
	/// The structure as a script or window edited it from the one it took
	/// at revision `base` ([`Inspect::revision`], [`Reply::Layout`]'s
	/// `revision`), answered by [`Reply::LayoutSwapped`] ([`SWAP_LEVEL`]):
	/// kept and relayed as a [`Request::Layout`] only while the sender's
	/// window key's structure is still at that revision, or at the one the
	/// sender's own last kept edit got, so no client writes its edit over
	/// another's it has not taken.
	SwapLayout {
		/// The client's id for the answer.
		id:   u64,
		/// The revision the edit started from.
		base: u64,
		/// The structure (JSON).
		json: String,
	},
	/// Programs should get these colors (boxed: a request is otherwise a
	/// few words).
	Theme(Box<Theme>),
	/// The window gained focus: sizes follow it from now on.
	Focus,
	/// The window closes for good, not as the app quits: that key's programs
	/// end and its structure goes, so no launch reopens it, unless another
	/// window holds its key: one of the daemon's own user showing it, or one
	/// of another machine or a browser tab whose user viewed it
	/// ([`Request::Viewed`]). A mirror attached on its own, which nobody
	/// looked at, holds nothing: it sees the programs end.
	CloseWindow,
	/// Tell this window who else views its key ([`Reply::Viewers`], from
	/// [`VIEWERS_LEVEL`] on), so it can say what closing it for good does.
	FollowViewers,
	/// This window's user asked for it or has had its panes on screen
	/// ([`VIEWERS_LEVEL`]), so another window of its key closing for good
	/// ends nothing. Said once on each connection.
	Viewed,
	/// List a directory on the daemon's machine; answered by
	/// [`Reply::Dir`] batches carrying the same `id`.
	ListDir {
		/// The window's id for this listing.
		id:        u64,
		/// The directory: absolute, or `~`/`~/…`/relative to the daemon
		/// user's home.
		path:      String,
		/// Its children only, or the tree below it.
		depth:     Depth,
		/// Directories only.
		dirs_only: bool,
	},
	/// Stop listing `id` (the window no longer wants it).
	CancelList {
		/// The listing.
		id: u64,
	},
	/// Who started pane `pane` (`tern whoami`); allowed before
	/// [`Request::Hello`], answered by [`Reply::Identity`].
	Whoami {
		/// The pane.
		pane: u64,
	},
	/// What the daemon's screens tell programs in the surface `hello`
	/// (the daemon's screen answers it): the "Native program surfaces"
	/// setting, the window's appearance and its system's clock.
	Surfaces {
		/// Answer `hello` and model surfaces.
		enabled:       bool,
		/// The appearance is dark.
		dark:          bool,
		/// Reduce Motion is on.
		reduce_motion: bool,
		/// Show recognized commands' output as native blocks.
		lenses:        bool,
		/// The window shows native completion: shells start with
		/// `TERN_COMPLETE=1`.
		complete:      bool,
		/// The window's system reads a 12-hour clock.
		hour12:        bool,
		/// Long command output folds past this many lines (the "Fold output
		/// longer than" setting); `None` keeps it whole: no budget, no folds.
		fold_lines:    Option<NonZeroU32>,
		/// The "Agents tray" setting is off: `hello` leaves out `tray`.
		no_tray:       bool,
		/// The "Command blocks" setting is on: prompts keep the command lines
		/// run at them.
		keep_commands: bool,
	},
	/// Keep pane `pane` after its program exits (its screen and exit status
	/// stay until it is killed), or let it go as usual.
	SetKeepOpen {
		/// The pane.
		pane: u64,
		/// Keep it.
		on:   bool,
	},
	/// The structure, every pane and every client; answered by
	/// [`Reply::Inspect`].
	Inspect {
		/// The client's id for the answer.
		id: u64,
	},
	/// Pane `pane`'s program and the job in front of its terminal;
	/// answered by [`Reply::Process`].
	Process {
		/// The client's id for the answer.
		id:   u64,
		/// The pane.
		pane: u64,
	},
	/// Write `bytes` into a file on the daemon's host (level 15): offset 0
	/// starts `<path>.part` afresh, later chunks continue it at `offset`,
	/// `done` moves it to `path`; files are the daemon user's alone
	/// (0600) unless `mode` says otherwise. Answered by [`Reply::Put`].
	Put {
		/// The client's id for the answer.
		id:     u64,
		/// Absolute, or `~`/`~/…`/relative to the daemon user's home.
		path:   String,
		/// Where in the file these bytes go.
		offset: u64,
		/// The chunk.
		bytes:  Bytes,
		/// The file is complete: move it into place.
		done:   bool,
		/// The file's Unix permission bits (narrowed by the daemon's umask)
		/// from [`TRANSFER_LEVEL`], read with offset 0; `None`: 0600.
		mode:   Option<u32>,
	},
	/// Pane `pane`'s screen as the daemon has it; answered by
	/// [`Reply::Capture`].
	Capture {
		/// The client's id for the answer.
		id:         u64,
		/// The pane.
		pane:       u64,
		/// How to write it.
		format:     CaptureFormat,
		/// Its scrollback too.
		scrollback: bool,
		/// Include surface main-region text.
		surfaces:   bool,
	},
	/// A key press for pane `pane`, encoded as its program's keyboard modes
	/// ask (application cursor keys, the kitty keyboard flags).
	Key {
		/// The pane.
		pane: u64,
		/// The key ([`key_named`]).
		key:  String,
		/// The modifiers held.
		mods: Mods,
	},
	/// A pointer event for pane `pane`, reported in its program's mouse
	/// tracking mode and encoding (nothing when it does not track).
	Mouse {
		/// The pane.
		pane:   u64,
		/// What happened.
		action: MouseAction,
		/// The button pressed or released, or held during motion.
		button: Option<MouseButton>,
		/// 0-based column.
		col:    u16,
		/// 0-based row.
		row:    u16,
		/// The modifiers held.
		mods:   Mods,
	},
	/// Text pasted into pane `pane` (bracketed when its program asked).
	Paste {
		/// The pane.
		pane:    u64,
		/// The text.
		text:    String,
		/// The clipboard's other flavors (MIME type, bytes) offered beside
		/// the text to a program that reads pastes (mode 5522); without
		/// text, another program gets the `image/png` one saved on the
		/// daemon's host, by its path. An older daemon pastes the text alone.
		flavors: Vec<(String, Bytes)>,
	},
	/// The events this client wants from now on, as [`Reply::Event`]
	/// (none: stop). With [`Events::STATUS_CHANGED`], how every running pane
	/// stands comes at once.
	Subscribe {
		/// The kinds.
		events: Events,
	},
	/// Answer [`Reply::Waited`] once pane `pane` meets `until`.
	Wait {
		/// The client's id for the answer.
		id:    u64,
		/// The pane.
		pane:  u64,
		/// The condition.
		until: Until,
	},
	/// A message for the Files tree session `id` of this client: the first
	/// starts the session's engine on the daemon's machine,
	/// [`stencil_files::proto::Request::Close`] ends it.
	Fs {
		/// The session (the client allocates it).
		id:      u64,
		/// What the engine is asked.
		request: stencil_files::proto::Request,
	},
	/// A message for git session `id` of this client (level 17): a
	/// `daemon::git::GitRequest` as JSON.
	Git {
		/// The session (the client allocates it).
		id:   u64,
		/// The request (JSON).
		json: String,
	},
	/// A message for process session `id` of this client (level 21): a
	/// `daemon::procs::ProcsRequest` as JSON.
	Procs {
		/// The session (the client allocates it).
		id:   u64,
		/// The request (JSON).
		json: String,
	},
	/// A message for profile session `id` of this client (level 28): a
	/// `daemon::profile::ProfileRequest` as JSON.
	Profile {
		/// The session (the client allocates it).
		id:   u64,
		/// The request (JSON).
		json: String,
	},
	/// A message for omp session `id` of this client (level 29): a
	/// `daemon::omp::OmpRequest` as JSON.
	Omp {
		/// The session (the client allocates it).
		id:   u64,
		/// The request (JSON).
		json: String,
	},
	/// A message for notebook session `id` of this client (level 30): a
	/// `daemon::notebook::NotebookRequest` as JSON.
	Notebook {
		/// The session (the client allocates it).
		id:   u64,
		/// The request (JSON).
		json: String,
	},
	/// A message for SQLite session `id` of this client (level 33): a
	/// `daemon::sqlite::SqliteRequest` as JSON.
	Sqlite {
		/// The session (the client allocates it).
		id:   u64,
		/// The request (JSON).
		json: String,
	},
	/// How every pane's Tern-rendered prompt looks from now on (level 20):
	/// panes started with a native prompt style and those started later
	/// take it. Windows send it on attach and when the settings change.
	PromptConfig(PromptConfig),
	/// Every native prompt shows this config without it being the config
	/// (level 20): the user hovers a choice. `None` shows the config
	/// again; so does a [`Request::PromptConfig`].
	PromptPreview(Option<PromptConfig>),
	/// A file message for the daemon's file hub.
	File(crate::files::wire::Request),
	/// A canvas message for the daemon's canvas hub (level 22).
	Canvas(crate::canvas::wire::Request),
	/// A browser automation op for a window's browser block (from a
	/// [`ClientKind::Cli`] client only): the daemon relays `json` to a local
	/// window, else to a client on another machine that shows the script's
	/// session ([`REMOTE_BROWSERS_LEVEL`]), as [`Reply::BrowserCall`] and
	/// its answer back as [`Reply::Browser`] carrying `id`.
	Browser {
		/// The client's id for the answer.
		id:   u64,
		/// The op (JSON, `{"op": …}`; see the daemon module docs).
		json: String,
	},
	/// A window's answer to [`Reply::BrowserCall`] `call`.
	BrowserAnswer {
		/// The daemon's call id.
		call: u64,
		/// The answer (JSON, `{"ok": …}` or `{"error": {"kind", "message"}}`).
		json: String,
	},
	/// This window runs browser ops (right after its hello): only windows
	/// that said so get [`Reply::BrowserCall`]s; a remote client's counts
	/// from [`REMOTE_BROWSERS_LEVEL`] on.
	Browsers,
	/// Stop the daemon as a stop signal would: every program ends and the
	/// state stays for the next daemon to restore. Only a local window may:
	/// a window restarting an older build's daemon.
	Stop,
	/// A message for screen sharing session `id` of this client:
	/// [`Open`](stencil_screen::proto::Request::Open) starts sharing the
	/// daemon machine's display,
	/// [`Close`](stencil_screen::proto::Request::Close) ends the session;
	/// anything else for a session not open is dropped.
	Screen {
		/// The session (the client allocates it).
		id:      u64,
		/// What the host is asked.
		request: stencil_screen::proto::Request,
	},
	/// Every pane keeps at most `lines` lines of scrollback, those started
	/// later too (the `scrollback_lines` setting): a pane holding more
	/// drops its oldest at once.
	Scrollback {
		/// The cap.
		lines: u64,
	},
	/// Built-in command lenses its screens leave off (the `lenses_disabled`
	/// setting), those running now included: their commands print cells.
	Lenses {
		/// The lenses' ids (`git.log`).
		off: Vec<String>,
	},
	/// Whether shells draw native prompt bars (the window's
	/// `native_prompt` setting, a viewer preference): off, a shell's fork
	/// starts without one.
	NativePrompt(bool),
	/// This machine's host preferences ([`crate::settings::side`]),
	/// answered by [`Reply::HostSettings`]: as they are, or after applying
	/// `patch` (JSON, `settings.json`'s shape, host preferences only) and
	/// saving them. Windows only.
	HostSettings {
		/// What to change; `None` reads.
		patch: Option<String>,
	},
	/// Replace the daemon with the build at `exe`, handing it every running
	/// program with its screen and scrollback ([`Handoff`]) as `handover`
	/// says: nothing ends. Only a local window may ([`HANDOFF`]; a daemon
	/// before [`SUCCESSOR`] becomes it in place whatever `handover` says).
	/// [`Reply::Error`] answers `id` when it cannot; when it did, the
	/// connection closes and the socket answers as the new build.
	Upgrade {
		/// The question's id.
		id:       u64,
		/// The executable to become.
		exe:      String,
		/// In place, or through a new process.
		handover: Handover,
	},
	/// Reload every plugin, or only `plugin` when it is not empty (an
	/// older daemon reloads them all); [`Reply::Plugins`] answers `id` (and
	/// is broadcast with id 0).
	PluginReload {
		/// The question's id.
		id:     u64,
		/// The one plugin to reload (empty: all).
		plugin: String,
	},
	/// The window's resolved locale for host plugins (level 69).
	PluginLocale(stencil_i18n::Locale),
	/// An epoch-pinned input from a direct pane replica.
	PluginUiInput {
		/// Target service pane.
		pane:  u64,
		/// Key, event and the instance epoch it came from.
		input: tern_plugins::replica::UiInput,
	},
	/// One step of a connection-private view of a built-in bundle
	/// (`tern_plugins::replica::ViewOp`, postcard) for a window without a
	/// local Luau VM; the frames come back only to this connection.
	BundledView {
		/// The window's id for the view.
		view:   u64,
		/// The encoded step.
		packet: Bytes,
	},
	/// The window's own settings a plugin UI may read (the allowed keys,
	/// JSON), for the VMs this daemon runs for it.
	ViewerSettings(String),
	/// Put pane `pane` to sleep: stop its program and page its surface to
	/// disk; answered by [`Reply::SleepAnswer`] ([`HIBERNATE_LEVEL`]).
	Hibernate {
		/// The requester's correlation id.
		id:   u64,
		/// The pane.
		pane: u64,
	},
	/// Wake sleeping pane `pane`: run its program again; answered by
	/// [`Reply::SleepAnswer`] ([`HIBERNATE_LEVEL`]).
	Wake {
		/// The requester's correlation id.
		id:   u64,
		/// The pane.
		pane: u64,
	},
	/// Pin pane `pane` awake (`on`) or let hibernation take it again;
	/// answered by [`Reply::SleepAnswer`] ([`HIBERNATE_LEVEL`]).
	SetKeepAwake {
		/// The requester's correlation id.
		id:   u64,
		/// The pane.
		pane: u64,
		/// Whether it stays awake.
		on:   bool,
	},
	/// Ask for cold chunk `chunk` of sleeping pane `pane`'s surface;
	/// answered by [`Reply::SurfaceChunk`] ([`HIBERNATE_LEVEL`]).
	SurfaceChunk {
		/// The pane.
		pane:     u64,
		/// The snapshot the window is showing.
		snapshot: u64,
		/// The chunk's index in its snapshot.
		chunk:    u32,
	},
	/// Search sleeping pane `pane`'s surface on disk; answered by
	/// [`Reply::SurfaceSearch`] with the same `id` ([`HIBERNATE_LEVEL`]).
	SurfaceSearch {
		/// The window's id for the search.
		id:             u64,
		/// The pane.
		pane:           u64,
		/// The snapshot the window is showing.
		snapshot:       u64,
		/// The text to find.
		query:          String,
		/// Whether case must match.
		case_sensitive: bool,
		/// Chunks the window searched locally, to skip on disk.
		loaded:         Vec<u32>,
	},
	/// A plugin UI instance asks for a directory capability (git, files,
	/// SQLite) of pane `pane`, which this daemon owns; it authorizes the
	/// query itself and answers [`Reply::CapAnswer`] with `ticket`.
	CapCall {
		/// The window's id for the call.
		ticket: u64,
		/// The plugin.
		plugin: String,
		/// Its UI entry.
		entry:  String,
		/// The pane, as this daemon knows it.
		pane:   u64,
		/// The query (`tern::caps::Query`, JSON).
		query:  String,
	},
	/// Obtain the pane UI after attaching or missing a delta.
	PluginUiSync {
		/// Pane the connection is attaching.
		pane:     u64,
		/// The client needs operations from its private daemon VM.
		headless: bool,
	},
	/// An event from a lens block's native surface (fire-and-forget).
	BlockEvent {
		/// The pane.
		pane:  u64,
		/// The block's surface id.
		block: u32,
		/// The event (JSON).
		event: String,
	},
	/// Open something in a window (from a CLI client): relayed to a window
	/// that sent [`Request::Opens`] as [`Reply::OpenCall`], answered by
	/// [`Reply::Open`] carrying `id`.
	Open {
		/// The client's id for the answer.
		id:      u64,
		/// The request (`open::Request` JSON).
		request: String,
	},
	/// A window's answer to [`Reply::OpenCall`] `call`.
	OpenAnswer {
		/// The daemon's call id.
		call:  u64,
		/// The answer (`open::Reply` JSON).
		reply: String,
	},
	/// This window takes relayed opens: only windows that said so get
	/// [`Reply::OpenCall`]s.
	Opens,
	/// A control-protocol command line from a [`ClientKind::Cli`] client for
	/// the window showing its window key: relayed to a local window that
	/// said [`Request::Controls`] as [`Reply::ControlCall`], answered by
	/// [`Reply::Control`] carrying `id`.
	Control {
		/// The client's id for the answer.
		id:   u64,
		/// The command line.
		line: String,
	},
	/// A window's reply line to [`Reply::ControlCall`] `call`.
	ControlAnswer {
		/// The daemon's call id.
		call:  u64,
		/// The reply line (control-protocol JSON).
		reply: String,
	},
	/// This window runs relayed control lines (right after its hello): only
	/// windows that said so get [`Reply::ControlCall`]s.
	Controls,
	/// Restart Tern on this machine as it is installed now (from a
	/// [`ClientKind::Cli`] client or the tray, [`RESTART_LEVEL`]): every
	/// local window
	/// that said [`Request::Relaunches`] hears [`Reply::Relaunch`], and
	/// [`Reply::Restart`] answers `id` once those windows left or
	/// [`RESTART_WAIT`] passed, the daemon having ended the processes of
	/// those still there (at once to a client before [`RELAUNCHED_LEVEL`]).
	/// When the daemon's executable changed on disk since it started (the
	/// answer's `kept` is `None`), the daemon then becomes that build in
	/// place, as [`Request::Upgrade`] does: the connection closes, or
	/// [`Reply::Error`] answers `id` with why it could not.
	Restart {
		/// The question's id.
		id: u64,
	},
	/// This window starts Tern again when a restart asks (right after its
	/// hello): only windows that said so get [`Reply::Relaunch`]es.
	Relaunches,
	/// Pane `pane`'s mirror names blobs `ids` in its `image` nodes but
	/// neither holds them nor finds them in the window machine's blob cache
	/// (sent while the window was away, to another pane, or before a
	/// restart): the daemon answers each it holds or finds in its own blob
	/// cache with a [`Reply::Blob`] to this window alone (level 25).
	Blobs {
		/// The pane.
		pane: u64,
		/// The blob ids (sha256, lowercase hex).
		ids:  Vec<String>,
	},
	/// Bring pane `pane`'s mirror in this window into sync ([`PULL_LEVEL`]):
	/// replay the output it missed since `have` (the last [`Reply::Output`]
	/// `seq` it applied, given only for a mirror from daemon run `epoch`)
	/// when the daemon still holds all of it and that costs less than the
	/// screen, else send a fresh [`Reply::Snapshot`]; [`Reply::Synced`]
	/// follows either way, and from then on the pane's output reaches this
	/// window.
	Sync {
		/// The pane.
		pane:  u64,
		/// The daemon run the mirror's `have` counts in ([`Reply::Panes`]).
		epoch: u64,
		/// The last output the mirror applied; `None`: it has no mirror.
		have:  Option<u64>,
	},
	/// Send pane `pane`'s scrollback lines older than absolute line
	/// `before`, the newest that fit in `max` bytes, as a [`Reply::History`]
	/// ([`PULL_LEVEL`]).
	HistoryPage {
		/// The pane.
		pane:       u64,
		/// The absolute line the page ends before ([`Reply::Synced`]'s
		/// `lines`, then each page's `top`).
		before:     u64,
		/// The page's most bytes.
		max:        u32,
		/// The scrollback numbering `before` counts in: the `generation` of
		/// the [`Reply::Synced`] or [`Reply::History`] it came from. When the
		/// daemon renumbered the lines below `before` since (a resize
		/// rewrapped them, output folded), it answers with a fresh
		/// [`Reply::Snapshot`] and [`Reply::Synced`] instead of a page.
		generation: u64,
		/// Names this request in the [`Reply::History`] answering it, never 0
		/// (0 from a window before level 97).
		request:    u64,
	},
	/// The panes this window shows now, the focused one first
	/// ([`PULL_LEVEL`]): the network service sends their streams ahead of
	/// the others, and the daemon says so of each in its attention
	/// summaries ([`PaneSummary::shown`]).
	Shown {
		/// The panes.
		panes: Vec<u64>,
	},
	/// Whether this window reads pane `pane`'s checkout and shows it itself
	/// ([`CHECKOUT_LEVEL`]): the pane's live surface hears (TSP `checkout`)
	/// what the window whose sizes apply said last.
	Checkout {
		/// The pane.
		pane:  u64,
		/// It reads and shows the checkout.
		shown: bool,
	},
	/// Whether this client follows what the daemon's panes ask of their
	/// user ([`ATTENTION_LEVEL`]): a [`Reply::Attention`] at once, then one
	/// after each change, the changes of a quarter second in one.
	Attention {
		/// It follows them (false: it stops).
		on: bool,
	},
	/// Stop the daemon for its user, keeping its sessions for the next one
	/// ([`TRAY_LEVEL`]; from the tray, a command line or a window on its
	/// machine). The daemon decides and answers [`Reply::Shutdown`]
	/// ([`Stop`]): while programs run it stops only when `confirmed`, and
	/// it refuses when it could not make the stop hold. Stopping, it marks
	/// its sessions held (`daemon::hold`, so that nothing but its user
	/// starts one again), answers, tells its machine's windows and the
	/// tray [`Reply::Quit`], and stops as [`Request::Stop`] does once those
	/// windows left or [`RESTART_WAIT`] passed. [`Reply::Error`] answers
	/// `id` when anyone else asks.
	Shutdown {
		/// The question's id.
		id:        u64,
		/// The programs' user said yes to a question that named them, or
		/// typed `tern daemon stop`: without it a daemon whose programs
		/// run only answers what would end ([`Stop::Confirm`]).
		confirmed: bool,
	},
	/// Have a window on the daemon's machine show `what` ([`TRAY_LEVEL`];
	/// from the tray or a command line on its machine): the daemon tells
	/// one [`Reply::Show`] and answers [`Reply::Shown`]. [`Reply::Error`]
	/// answers `id` when anyone else asks.
	Show {
		/// The question's id.
		id:   u64,
		/// What to show.
		what: Show,
	},
	/// A phone hands the host a grant to push what its panes ask of their
	/// user to it while nobody looks ([`PUSH_LEVEL`]), replacing an earlier
	/// one of the same id; answered by a [`Reply::PushGrant`]. Only a
	/// [`ClientKind::Remote`] client may say it: the network service
	/// authenticated it.
	PushGrant {
		/// The request id for the answer.
		id:    u64,
		/// The grant.
		grant: PushGrant,
	},
	/// The daemon forgets grant `grant` and pushes with it no more
	/// ([`PUSH_LEVEL`]); only a [`ClientKind::Remote`] client may say it.
	PushRevoke {
		/// The grant's id.
		grant: String,
	},
	/// A phone's app came to the front or left it ([`PUSH_LEVEL`]): one
	/// that left looks at nothing, so what the panes ask is pushed to it. A
	/// client that never says it counts as active while attached.
	Presence {
		/// Its app is in front.
		active: bool,
	},
	/// The hosts the machine saved and shares with the devices that connect
	/// to it ([`SHARED_HOSTS_LEVEL`]), answered by [`Reply::SharedHosts`].
	/// Windows only.
	SharedHosts,
	/// A click on button `act` of row `row` of plugin `plugin`'s widget
	/// `widget`'s card, or the `value` its slider was let go at, for the
	/// plugin's host half ([`WIDGET_ACTION_LEVEL`], a slider's
	/// [`WIDGET_SLIDER_LEVEL`], fire-and-forget). Windows only.
	WidgetAction {
		/// The plugin's id.
		plugin: String,
		/// The widget's id within the plugin.
		widget: String,
		/// The row's id.
		row:    String,
		/// The button's id (`change` for the row's slider).
		act:    String,
		/// The value the row's slider ended on (`None` for a button).
		value:  Option<f64>,
	},
	/// A message from plugin `plugin`'s window half to its host half here
	/// (`cx.hosts:send`), answered by [`Reply::PluginAnswer`] with `ticket`
	/// ([`PLUGIN_MESSAGE_LEVEL`]). Windows only.
	PluginMessage {
		/// The window's id for the call.
		ticket: u64,
		/// The plugin's id.
		plugin: String,
		/// The message (JSON).
		data:   String,
	},
	/// Pane `pane`'s screen and whole scrollback as the daemon keeps them,
	/// answered by [`Reply::PaneSaved`] ([`SAVE_LEVEL`]): what `tern
	/// record` starts from.
	PaneSave {
		/// The client's id for the answer.
		id:   u64,
		/// The pane.
		pane: u64,
	},
	/// Returns `bytes` of parsed pane-stream credit for `pane`
	/// ([`CREDIT_LEVEL`]): sent once the window's mirror parses output, so
	/// the daemon bounds unacknowledged output per pane and pauses/resyncs
	/// only a lagging pane without closing the connection.
	PaneCredit {
		/// The pane.
		pane:  u64,
		/// Bytes parsed into the mirror since the previous credit return.
		bytes: u64,
	},
	/// Records pane `pane`'s output as an `.ompcast` v2 clip, or pauses,
	/// resumes, stops or discards its recording ([`RECORD_LEVEL`],
	/// fire-and-forget): its key's windows hear where the recording is
	/// ([`Reply::Recording`]); the window that stops it, or started it when
	/// the pane ends it, gets the clip ([`Reply::Recorded`]).
	Record {
		/// The pane.
		pane:   u64,
		/// What to do.
		action: RecordAction,
	},
	/// This client hosts the live audio of the panes it shows for their
	/// programs (right after its hello; [`LIVE_AUDIO_LEVEL`]): a desktop
	/// Tern on another machine. Only a [`ClientKind::Remote`] one's counts.
	LiveAudio,
	/// The hosting viewer's answer to [`Reply::LiveCall`] `op` of pane
	/// `pane`'s call `call` ([`LIVE_AUDIO_LEVEL`]), which the daemon writes
	/// to the program as the query's `r`.
	LiveReply {
		/// The pane.
		pane:  u64,
		/// The program's token for the call.
		call:  String,
		/// The query answered.
		op:    LiveOp,
		/// The SDP offer ([`LiveOp::Offer`] only).
		sdp:   Option<String>,
		/// Why it failed.
		error: Option<String>,
	},
	/// What the hosting viewer of pane `pane`'s call `call` tells its
	/// program ([`LIVE_AUDIO_LEVEL`]); the daemon drops it from any other
	/// client.
	LiveEvent {
		/// The pane.
		pane:  u64,
		/// The program's token for the call.
		call:  String,
		/// What happened.
		event: LiveEvent,
	},
}
