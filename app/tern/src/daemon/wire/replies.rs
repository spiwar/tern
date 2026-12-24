//! The daemon-to-client [`Reply`].

use super::*;

/// What the daemon tells a window (not `Eq`: [`Reply::Fs`] events carry
/// timings as floats).
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
	/// The answer to [`Request::Hello`]: ids from `ids` on are the window's
	/// to allocate; `layout` is the last structure a window of its key
	/// ([`Request::Hello`]'s `window`) sent; a [`Reply::Snapshot`] follows
	/// for each of `panes` panes (that key's), then their
	/// [`Reply::History`], then their [`Reply::PasswordInput`].
	Welcome {
		/// First id of the window's block.
		ids:      u64,
		/// The saved structure (JSON) of the window's key, if any.
		layout:   Option<String>,
		/// How many snapshots follow.
		panes:    u32,
		/// Who the daemon takes the window for.
		identity: Identity,
		/// The connection's id at the daemon: the `conn` its [`ClientInfo`]
		/// and client [`Event`]s carry.
		conn:     u64,
		/// The commit the daemon's build was made from (`None`: a
		/// development build), so a window of another build can offer to
		/// restart it.
		build:    Option<String>,
		/// [`VERSION`] as the daemon knows it: a window of a higher level
		/// tells the user to restart the daemon.
		version:  u32,
		/// The plugin catalog (JSON); `None` from a daemon before level 14.
		plugins:  Option<String>,
		/// The window key the window attached as ([`Request::Hello`]'s
		/// `fresh` may give another than it asked for); `None` from a daemon
		/// before level 16.
		window:   Option<String>,
		/// The daemon's machine, the most a tab's resource ceilings can be
		/// there; `None` from a daemon before level 35.
		room:     Option<Room>,
	},
	/// Pane `pane`'s screen for a fresh `cols`×`rows` screen
	/// (`stencil_term::Screen::save`).
	Snapshot {
		/// The pane.
		pane:       u64,
		/// Columns of the screen it was taken from.
		cols:       u16,
		/// Rows.
		rows:       u16,
		/// The program's exit status, if it has exited.
		exited:     Option<i32>,
		/// The pane stays after its program exits: windows keep showing it.
		keep_open:  bool,
		/// The screen (`stencil_term::Screen::restore` reads it).
		screen:     Bytes,
		/// Monotonic per-pane lifecycle instance ([`HIBERNATE_LEVEL`]).
		instance:   u64,
		/// Correlates an atomic [`Request::RestartPane`] ([`HIBERNATE_LEVEL`]).
		restart_id: u64,
	},
	/// Pane `pane`'s scrollback (`stencil_term::Screen::save_history`) at
	/// width `cols`.
	History {
		/// The pane.
		pane:       u64,
		/// Width it was laid out at.
		cols:       u16,
		/// The scrollback (`stencil_term::Screen::restore_history` reads it).
		bytes:      Bytes,
		/// The absolute line of its oldest line, where the next
		/// [`Request::HistoryPage`] starts (0 from a daemon before
		/// [`PULL_LEVEL`]).
		top:        u64,
		/// Older lines remain above `top`.
		more:       bool,
		/// The scrollback numbering `top` counts in, for the next
		/// [`Request::HistoryPage`] (0 from a daemon before [`PULL_LEVEL`]).
		generation: u64,
		/// The [`Request::HistoryPage`]'s `request` this answers (0 from a
		/// daemon before level 97 and for scrollback nothing asked for).
		request:    u64,
	},
	/// Program output of pane `pane`: raw as the program wrote it for a
	/// window below level 23, without TSP `b` messages (their blobs come as
	/// [`Reply::Blob`] first) for later ones, and from level 24 with a
	/// reference where each kitty graphics upload whose image came as a
	/// [`Reply::Image`] first ended, in place of the upload.
	Output {
		/// The pane.
		pane:   u64,
		/// The output.
		bytes:  Bytes,
		/// The pane's output count after this output: one more than its
		/// previous output's, which [`Request::Sync`] resumes from (0 from a
		/// daemon before [`PULL_LEVEL`]).
		seq:    u64,
		/// Parsed-byte credit to return after this output and the assets
		/// preceding it. Zero on replay and before [`OUTPUT_CREDIT_LEVEL`].
		credit: u64,
	},
	/// A surface image pane `pane`'s screen took in, ahead of the
	/// [`Reply::Output`] it was left out of (level 23), or one a
	/// [`Request::Blobs`] asked for: the window stores it in its mirror
	/// instead of decoding it again.
	Blob {
		/// The pane.
		pane:  u64,
		/// Its sha256, lowercase hex.
		id:    String,
		/// Its MIME type.
		mime:  String,
		/// The image file.
		bytes: Bytes,
	},
	/// A kitty graphics image pane `pane`'s screen decoded from a direct
	/// upload (`stencil_term::RelayedImage`), ahead of the
	/// [`Reply::Output`] that refers to it in place of the upload (level
	/// 24): the window's mirror takes it in there instead of receiving and
	/// decoding the upload.
	Image {
		/// The pane.
		pane:    u64,
		/// The serial the reference names.
		serial:  u64,
		/// The keys of the command that started the upload.
		command: Bytes,
		/// Width in pixels.
		width:   u32,
		/// Height in pixels.
		height:  u32,
		/// Sent as RGB.
		opaque:  bool,
		/// RGBA8 pixels.
		pixels:  Bytes,
	},
	/// A piece of a large checkpoint; an empty [`Self::Snapshot`] seals it.
	CheckpointPart {
		/// Pane whose stream carries this piece.
		pane:  u64,
		/// The next bytes of the checkpoint, in order.
		bytes: Bytes,
	},
	/// Credit to return after applying the preceding pane frames.
	PaneReceipt {
		/// Pane whose stream carries this receipt.
		pane:  u64,
		/// Bytes the daemon reserved for the batch.
		bytes: u64,
	},
	/// Pane `pane`'s program exited.
	Exited {
		/// The pane.
		pane:   u64,
		/// Its exit status.
		status: i32,
	},
	/// Another client changed the structure.
	Layout {
		/// The structure (JSON).
		json:     String,
		/// Its revision ([`Inspect::revision`]): the `base` of the window's
		/// next [`Request::SwapLayout`]. 0 from a daemon before
		/// [`SWAP_LEVEL`].
		revision: u64,
	},
	/// Pane `pane`'s program could not start.
	Failed {
		/// The pane.
		pane:       u64,
		/// Why.
		error:      String,
		/// The previous pane no longer exists after this failure
		/// ([`HIBERNATE_LEVEL`]).
		terminal:   bool,
		/// Correlates an atomic [`Request::RestartPane`] ([`HIBERNATE_LEVEL`]).
		restart_id: u64,
	},
	/// A batch of listing `id` ([`Request::ListDir`]).
	Dir {
		/// The listing.
		id:      u64,
		/// The absolute directory listed.
		root:    String,
		/// Entries, relative to `root`.
		entries: Vec<Entry>,
		/// The last batch.
		done:    bool,
		/// Why the listing failed (with `done`).
		error:   Option<String>,
	},
	/// The chain [`Request::Whoami`] asked for.
	Identity(Identity),
	/// Pane `pane` now stays after its program exits, or no longer does.
	KeepOpen {
		/// The pane.
		pane: u64,
		/// It stays.
		on:   bool,
	},
	/// Whether pane `pane`'s program now waits for a password
	/// (`stencil_term::Terminal::password_input` at the daemon), so windows
	/// protect the keystrokes typed into it.
	PasswordInput {
		/// The pane.
		pane: u64,
		/// It waits for one.
		on:   bool,
	},
	/// What the tmux client running in pane `pane` shows, for the window to
	/// draw over it; `None` once no tmux client runs there (level 32).
	Tmux {
		/// The pane the tmux client runs in.
		pane: u64,
		/// What it shows.
		view: Option<TmuxView>,
	},
	/// The tmux session the `tmux -CC` client in pane `pane` controls, for
	/// the window to show each of its windows as a tab and each of their
	/// panes as a pane: [`TmuxCcView`] JSON, empty once control mode ended
	/// ([`TMUX_CC_LEVEL`]).
	TmuxCc {
		/// The pane the `tmux -CC` client runs in.
		pane: u64,
		/// The session ([`TmuxCcView`] JSON), empty once it ended.
		view: String,
	},
	/// What the daemon's prompt engine computed for pane `pane`'s bar
	/// (level 20), for windows to apply to their mirror of its screen.
	PromptValues {
		/// The pane.
		pane:   u64,
		/// The values.
		values: Arc<Values>,
	},
	/// How pane `pane`'s Tern-rendered prompt looks now, after a
	/// [`Request::PromptConfig`] (level 20), for windows to apply to their
	/// mirror of its screen.
	PromptConfig {
		/// The pane.
		pane:   u64,
		/// Its config.
		config: PromptConfig,
	},
	/// The answer to [`Request::Inspect`] `id`.
	Inspect {
		/// The request.
		id:      u64,
		/// What runs.
		inspect: Inspect,
	},
	/// The answer to [`Request::SwapLayout`] `id` ([`SWAP_LEVEL`]).
	LayoutSwapped {
		/// The request.
		id:       u64,
		/// The daemon kept the structure; false: another client's came in
		/// since the revision the edit started from, and nothing changed.
		swapped:  bool,
		/// The revision of the window key's structure now.
		revision: u64,
	},
	/// The answer to [`Request::Process`] `id`.
	Process {
		/// The request.
		id:      u64,
		/// The pane's processes.
		process: ProcessInfo,
	},
	/// The answer to [`Request::Put`] `id`: the chunk is written; with
	/// `done` the file is in place.
	Put {
		/// The request.
		id: u64,
	},
	/// The answer to [`Request::Capture`] `id`.
	Capture {
		/// The request.
		id:   u64,
		/// The screen in the format asked for.
		text: String,
	},
	/// The answer to [`Request::Wait`] `id`: the condition holds.
	Waited {
		/// The request.
		id:     u64,
		/// The program's exit status, when it exited.
		status: Option<i32>,
	},
	/// Request `id` cannot be answered (no such pane, it was killed).
	Error {
		/// The request.
		id:    u64,
		/// Why.
		error: String,
	},
	/// Something a [`Request::Subscribe`] asked to hear about.
	Event(Event),
	/// What the Files tree session `id` ([`Request::Fs`]) reports.
	Fs {
		/// The session.
		id:    u64,
		/// The engine's event.
		event: stencil_files::proto::Event,
	},
	/// What git session `id` ([`Request::Git`]) reports: a
	/// `daemon::git::GitReply` as JSON.
	Git {
		/// The session.
		id:   u64,
		/// The reply (JSON).
		json: String,
	},
	/// What process session `id` ([`Request::Procs`]) reports: a
	/// `daemon::procs::ProcsReply` as JSON.
	Procs {
		/// The session.
		id:   u64,
		/// The reply (JSON).
		json: String,
	},
	/// What profile session `id` ([`Request::Profile`]) reports: a
	/// `daemon::profile::ProfileReply` as JSON.
	Profile {
		/// The session.
		id:   u64,
		/// The reply (JSON).
		json: String,
	},
	/// What omp session `id` ([`Request::Omp`]) reports: a
	/// `daemon::omp::OmpReply` as JSON.
	Omp {
		/// The session.
		id:   u64,
		/// The reply (JSON).
		json: String,
	},
	/// What notebook session `id` ([`Request::Notebook`]) reports: a
	/// `daemon::notebook::NotebookReply` as JSON.
	Notebook {
		/// The session.
		id:   u64,
		/// The reply (JSON).
		json: String,
	},
	/// What SQLite session `id` ([`Request::Sqlite`]) reports: a
	/// `daemon::sqlite::SqliteReply` as JSON.
	Sqlite {
		/// The session.
		id:   u64,
		/// The reply (JSON).
		json: String,
	},
	/// A file message from the daemon's file hub.
	File(crate::files::wire::Reply),
	/// A canvas message from the daemon's canvas hub (level 22).
	Canvas(crate::canvas::wire::Reply),
	/// The answer to [`Request::Browser`] `id`.
	Browser {
		/// The request.
		id:   u64,
		/// The answer (JSON, `{"ok": …}` or `{"error": {"kind", "message"}}`).
		json: String,
	},
	/// A browser automation op for this window to run and answer with
	/// [`Request::BrowserAnswer`] carrying `call`.
	BrowserCall {
		/// The daemon's call id.
		call: u64,
		/// The op (JSON), as the script sent it.
		json: String,
	},
	/// What screen sharing session `id` ([`Request::Screen`]) reports.
	Screen {
		/// The session.
		id:    u64,
		/// The host's event.
		event: stencil_screen::proto::Event,
	},
	/// The plugin catalog (JSON): the answer to [`Request::PluginReload`]
	/// `id`, or with id 0 the broadcast after any reload.
	Plugins {
		/// The request (0: the broadcast).
		id:      u64,
		/// The catalog.
		catalog: String,
		/// The one plugin reloaded (empty: all of them).
		plugin:  String,
	},
	/// A pane UI model and its keyed operations (binary).
	UiFrame {
		/// Pane described by the update.
		pane:   u64,
		/// Encoded replica checkpoint or delta.
		packet: Bytes,
	},
	/// Operations of a connection-private bundled view
	/// (`tern_plugins::replica::ViewFrame`, postcard).
	BundledFrame {
		/// The window's id for the view.
		view:   u64,
		/// The encoded frame.
		packet: Bytes,
	},
	/// The answer to [`Request::CapCall`].
	CapAnswer {
		/// The call.
		ticket: u64,
		/// Whether it succeeded.
		ok:     bool,
		/// Its JSON result, or why it failed.
		value:  String,
	},
	/// The answer to [`Request::PluginMessage`] ([`PLUGIN_MESSAGE_LEVEL`]).
	PluginAnswer {
		/// The call.
		ticket: u64,
		/// Whether a `message` hook answered.
		ok:     bool,
		/// Its answer (JSON), or why there is none.
		value:  String,
	},
	/// Pane `pane` went to sleep: what a window needs to show it without its
	/// program ([`HIBERNATE_LEVEL`]).
	Hibernated {
		/// The pane.
		pane:             u64,
		/// This hibernation's identity, for chunk and search requests.
		snapshot:         u64,
		/// The title its program last set.
		title:            String,
		/// Its working directory.
		cwd:              String,
		/// Columns.
		cols:             u16,
		/// Rows.
		rows:             u16,
		/// The session file the omp it ran reported, which waking resumes.
		omp_session_file: Option<String>,
		/// It is pinned awake.
		keep_awake:       bool,
		/// The surface snapshot's header.
		header:           Bytes,
		/// Its last visible screen.
		tail_screen:      Bytes,
		/// How many cold chunks the snapshot holds.
		tail_chunks:      u32,
		/// Chunk indices already loaded.
		loaded_chunks:    Vec<u32>,
		/// Why the last wake failed, if it did.
		wake_error:       Option<String>,
		/// Monotonic per-pane lifecycle instance ([`HIBERNATE_LEVEL`]).
		instance:         u64,
		/// Scrollback history lines available on disk ([`HIBERNATE_LEVEL`]).
		history_lines:    u64,
	},
	/// Sleeping pane `pane` started waking ([`HIBERNATE_LEVEL`]).
	Waking {
		/// The pane.
		pane:     u64,
		/// Monotonic per-pane lifecycle instance ([`HIBERNATE_LEVEL`]).
		instance: u64,
	},
	/// The answer to [`Request::SurfaceChunk`]: one cold chunk of sleeping
	/// pane `pane`'s surface.
	SurfaceChunk {
		/// The pane.
		pane:     u64,
		/// The requested snapshot.
		snapshot: u64,
		/// The chunk's index in its snapshot.
		chunk:    u32,
		/// The chunk, empty if the snapshot is no longer available.
		bytes:    Bytes,
	},
	/// The answer to [`Request::SurfaceSearch`].
	SurfaceSearch {
		/// The search.
		id:       u64,
		/// The pane.
		pane:     u64,
		/// The requested snapshot.
		snapshot: u64,
		/// The chunks that match.
		hits:     Vec<SurfaceSearchHit>,
	},
	/// Result of a hibernate, wake or keep-awake command ([`HIBERNATE_LEVEL`]).
	SleepAnswer {
		/// The requester's correlation id (0 for unsolicited input rejections).
		id:    u64,
		/// The pane.
		pane:  u64,
		/// Why the daemon refused, or `None` if it accepted the command.
		error: Option<String>,
		/// True when this reports an input/paste wake rejection rather than a
		/// sleep command answer.
		input: bool,
	},
	/// A pane's sleep eligibility and pin, on sync and changes
	/// ([`HIBERNATE_LEVEL`]).
	SleepState {
		/// The pane.
		pane:       u64,
		/// The daemon can stop and resume its program.
		can_sleep:  bool,
		/// It is pinned awake.
		keep_awake: bool,
	},
	/// A lens block's native view after a block event.
	LensView {
		/// The pane.
		pane:  u64,
		/// The block's surface id.
		block: u32,
		/// The view (JSON); `None`: none.
		view:  Option<String>,
	},
	/// Effects a plugin asks of this window (JSON list).
	Effects {
		/// The effects.
		effects: String,
	},
	/// The widgets the daemon's plugins' host halves offer the widget bar,
	/// each with what it shows now (JSON list of
	/// `tern_plugins::widget::HostWidget`): after the welcome when there
	/// are some, then to every window whenever they change.
	Widgets {
		/// The widgets.
		widgets: String,
	},
	/// An open for this window to run and answer with
	/// [`Request::OpenAnswer`] carrying `call`.
	OpenCall {
		/// The daemon's call id.
		call:    u64,
		/// The request (`open::Request` JSON).
		request: String,
	},
	/// The answer to [`Request::Open`] `id`.
	Open {
		/// The request.
		id:    u64,
		/// The answer (`open::Reply` JSON).
		reply: String,
	},
	/// A control line for this window to run and answer with
	/// [`Request::ControlAnswer`] carrying `call`.
	ControlCall {
		/// The daemon's call id.
		call: u64,
		/// The command line.
		line: String,
	},
	/// The answer to [`Request::Control`] `id`.
	Control {
		/// The request.
		id:    u64,
		/// The reply line (control-protocol JSON).
		reply: String,
	},
	/// Tern restarts ([`Request::Restart`]): quit and start again as
	/// installed, as Restart Tern does.
	Relaunch,
	/// The answer to [`Request::Restart`] `id`.
	Restart {
		/// The request.
		id:      u64,
		/// How many windows told to start again left to do so (before
		/// [`RELAUNCHED_LEVEL`]: were told).
		windows: u32,
		/// How many windows told to start again were still there once
		/// [`RESTART_WAIT`] passed: hung, their processes ended
		/// ([`RELAUNCHED_LEVEL`]).
		failed:  u32,
		/// Why the daemon keeps running its build; `None`: it becomes the
		/// build installed now.
		kept:    Option<String>,
	},
	/// The restart a [`Reply::Relaunch`] announced failed, with why: the
	/// window stays, on the daemon running its build ([`RESTART_FAILED_LEVEL`]).
	RestartFailed {
		/// Why.
		error: String,
	},
	/// The panes of the window's key it may sync ([`PULL_LEVEL`]), right
	/// after the [`Reply::Welcome`] (whose `panes` is then 0).
	Panes {
		/// This daemon's run: a [`Request::Sync`]'s `have` counts only within
		/// one.
		epoch: u64,
		/// The panes.
		panes: Vec<u64>,
	},
	/// What the daemon's panes ask of their user and who looks at them,
	/// for a client that follows it ([`Request::Attention`]).
	Attention(Summary),
	/// The answer to [`Request::Shutdown`] `id`; when the daemon stops,
	/// said before any window is told to quit.
	Shutdown {
		/// The request.
		id:      u64,
		/// What became of it.
		outcome: Stop,
	},
	/// The daemon stops for its user ([`Request::Shutdown`]), or its tray
	/// is no longer wanted: a window quits as its Quit command does, every
	/// window of its process, and starts neither Tern nor a daemon again;
	/// the tray exits.
	Quit,
	/// Show this ([`Request::Show`]), told to one window on the daemon's
	/// machine.
	Show(Show),
	/// The answer to [`Request::Show`] `id`.
	Shown {
		/// The request.
		id:     u64,
		/// A window was told; false: none is attached on the daemon's
		/// machine.
		window: bool,
	},
	/// The answer to [`Request::PushGrant`] `id` ([`PUSH_LEVEL`]).
	PushGrant {
		/// The request.
		id:    u64,
		/// Why the daemon does not keep the grant; `None`: it does.
		error: Option<String>,
	},
	/// The answer to [`Request::SharedHosts`]: the machine's saved hosts in
	/// its order, but those it keeps to itself
	/// ([`crate::settings::Settings::private_hosts`]).
	SharedHosts(Vec<SharedHost>),
	/// The answer to [`Request::PaneSave`] `id`.
	PaneSaved {
		/// The request.
		id:        u64,
		/// The pane's grid.
		cols:      u16,
		/// Its rows.
		rows:      u16,
		/// Its program's exit status, if it exited.
		exited:    Option<i32>,
		/// It stays after its program exits.
		keep_open: bool,
		/// Its screen (`stencil_term::Screen::save`).
		screen:    Bytes,
		/// Its whole scrollback (`stencil_term::Screen::save_history`).
		history:   Bytes,
	},
	/// The answer to [`Request::HostSettings`]: the machine's host
	/// preferences after the patch, if any.
	HostSettings {
		/// The host preferences (JSON, `settings.json`'s shape).
		settings: String,
		/// Why the patch was refused or did not save; empty when it did (or
		/// there was none).
		error:    String,
	},
	/// Pane `pane` is in sync ([`PULL_LEVEL`]): its [`Reply::Snapshot`], or
	/// the output the window missed (`replayed`), came just before on its
	/// stream. Also confirms a pane just started, with its child PID for
	/// a local window supporting it (even the one that started it).
	Synced {
		/// The pane.
		pane:       u64,
		/// Its output count now ([`Reply::Output`]'s `seq`).
		seq:        u64,
		/// The absolute line just past the newest scrollback line the
		/// snapshot leaves out, where [`Request::HistoryPage`] starts (0 when
		/// `replayed`).
		lines:      u64,
		/// The output the window missed came again in place of a snapshot.
		replayed:   bool,
		/// The daemon has no such pane.
		gone:       bool,
		/// The scrollback numbering `lines` counts in, which the
		/// [`Request::HistoryPage`]s paging from it give (0 when `replayed`:
		/// the mirror pages on as it did).
		generation: u64,
		/// The live PTY child, on the window's own machine, if known.
		child_pid:  Option<u32>,
	},
	/// Where pane `pane`'s recording is ([`RECORD_LEVEL`]): sent to its
	/// key's windows as it starts, pauses, resumes, fills or ends, and to a
	/// window joining while it runs.
	Recording {
		/// The pane.
		pane:  u64,
		/// The recording; `None`: the pane is not recorded (any more).
		state: Option<RecordState>,
	},
	/// A recording of pane `pane` ended ([`Request::Record`]): to the window
	/// that stopped it, or the one that started it when the pane ended it.
	Recorded {
		/// The pane.
		pane:  u64,
		/// The clip: gzipped `.ompcast` v2 JSON lines (empty with `error`).
		cast:  Bytes,
		/// Why there is no clip.
		error: Option<String>,
	},
	/// Who else views the window's sessions, for one that said
	/// [`Request::FollowViewers`] ([`VIEWERS_LEVEL`]): once someone does,
	/// then at each change.
	Viewers(Viewers),
	/// Pane `pane`'s program asks this viewer, which hosts its call `call`,
	/// to act on the call's media ([`LIVE_AUDIO_LEVEL`]; only to a client
	/// that said [`Request::LiveAudio`]): answer with
	/// [`Request::LiveReply`].
	LiveCall {
		/// The pane.
		pane: u64,
		/// The program's token for the call.
		call: String,
		/// What it asks.
		ask:  LiveAsk,
	},
}
