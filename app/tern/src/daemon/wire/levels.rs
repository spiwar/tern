//! Protocol levels: the wire version and the level each feature arrived at.

use super::*;

/// The protocol level.
///
/// 12: the protobuf encoding and [`Reply::Welcome`]'s `version`. 13:
/// [`Request::Upgrade`], and protobuf payloads for Files trees
/// ([`Request::Fs`], [`Reply::Fs`]), screen sharing ([`Request::Screen`],
/// [`Reply::Screen`]), screen and scrollback snapshots ([`Reply::Snapshot`],
/// [`Reply::History`], [`PaneState`]) — the Files and screen sharing ones on
/// new `oneof` numbers so that a level-12 peer ignores them instead of
/// failing on them; the remote handshake's own version
/// (`remote::proto::VERSION`) is separate. 14: plugins ([`PluginLaunch`],
/// [`Reply::Welcome`]'s `plugins`, [`Request::PluginReload`],
/// [`Request::BlockEvent`], the open relay and their replies). 15:
/// [`Request::Put`], [`Reply::Put`]. 16: [`Request::Hello`]'s `fresh`,
/// [`Reply::Welcome`]'s `window`, [`Request::CloseWindow`]. 17: git
/// sessions ([`Request::Git`], [`Reply::Git`]). 18: a window holds a
/// pane's [`Reply::History`] until that pane's [`Reply::Snapshot`] came,
/// so the network service may send it on a stream of its own. 19:
/// [`Reply::PasswordInput`]. 20: the prompt engine
/// ([`Request::PromptConfig`], [`Request::PromptPreview`],
/// [`Reply::PromptValues`], [`Reply::PromptConfig`]). 21: process
/// sessions ([`Request::Procs`], [`Reply::Procs`]). 22: canvases
/// ([`Request::Canvas`], [`Reply::Canvas`]). 23: [`Reply::Blob`], and a
/// [`Reply::Output`] without TSP `b` messages for windows at this level
/// ([`BLOB_LEVEL`]). 24: [`Reply::Image`], and a [`Reply::Output`] with a
/// reference in place of each kitty graphics upload relayed so for windows
/// at this level ([`IMAGE_LEVEL`]). 25: [`Request::Blobs`]
/// ([`BLOBS_LEVEL`]). 26: [`Request::Paste`]'s `flavors`. 27: git
/// sessions create repositories, fetch avatars and read AI staging units
/// ([`GIT_HOST_LEVEL`]). 28: profile
/// sessions ([`Request::Profile`], [`Reply::Profile`], [`PROFILE_LEVEL`]).
/// 29: omp sessions'
/// gateway posts ([`Request::Omp`], [`Reply::Omp`], [`OMP_LEVEL`]).
/// 30: notebook sessions ([`Request::Notebook`], [`Reply::Notebook`],
/// [`NOTEBOOK_LEVEL`]).
/// 31: hosted Carly (`daemon::omp::OmpRequest::Agent`, [`CARLY_LEVEL`]).
/// 32: tmux clients in panes ([`Reply::Tmux`], [`Request::TmuxWindow`],
/// [`Request::TmuxPane`], [`TMUX_LEVEL`]).
/// 33: SQLite sessions ([`Request::Sqlite`], [`Reply::Sqlite`],
/// [`SQLITE_LEVEL`]).
/// 34: relayed control lines ([`Request::Control`], [`Reply::ControlCall`],
/// [`CONTROL_LEVEL`]).
/// 35: tab resource ceilings ([`Spawn::limits`], [`PaneState::limits`],
/// [`Reply::Welcome`]'s `room`, [`LIMITS_LEVEL`]).
/// 36: git sessions read stored files for media viewers
/// (`stencil_git::worker::Job::Blob`), and a git diff's media sides carry
/// their bytes ([`GIT_BLOB_LEVEL`]).
/// 37: a network window connects at the welcome and takes each pane's
/// [`Reply::Snapshot`] as it comes ([`LATE_SNAPSHOTS`]).
/// 38: the daemon tells a pane's live surface the size it gives the program
/// (TSP `resize`), so windows send none ([`SURFACE_SIZE_LEVEL`]).
/// 39: restarts ([`Request::Restart`], [`Request::Relaunches`],
/// [`Reply::Relaunch`], [`Reply::Restart`], [`RESTART_LEVEL`]).
/// 40: built-in lenses turned off ([`Request::Lenses`]).
/// 41: the fold length of [`Request::Surfaces`] (`fold_lines`).
/// 42: windows pull pane screens and resume them ([`Request::Sync`],
/// [`Reply::Panes`], [`Reply::Synced`], [`Reply::Output`]'s `seq`), page
/// scrollback ([`Request::HistoryPage`], [`Reply::History`]'s `top` and
/// `more`) and say which panes they show ([`Request::Shown`])
/// ([`PULL_LEVEL`]).
/// 43: windows say whether shells draw native prompts
/// ([`Request::NativePrompt`]) and read and edit the machine's host
/// preferences ([`Request::HostSettings`], [`Reply::HostSettings`],
/// [`HOST_SETTINGS_LEVEL`]).
/// 44: git sessions read diff previews (`stencil_git::worker::Job::Peek`,
/// [`GIT_PEEK_LEVEL`]).
/// 45: a window told to relaunch hears when the restart failed
/// ([`Reply::RestartFailed`], [`RESTART_FAILED_LEVEL`]).
/// 46: a window on the daemon's machine names its graphical session when it
/// opens a screen (`stencil_screen::proto::Open::session`).
/// 47: the file hub searches projects
/// (`crate::files::wire::Request::Search`, [`SEARCH_LEVEL`]).
/// 48: clients follow what the panes ask of their user
/// ([`Request::Attention`], [`Reply::Attention`], [`ATTENTION_LEVEL`]).
/// 49: the tray ([`ClientKind::Tray`]) stops the daemon for its user
/// ([`Request::Shutdown`], [`Reply::Shutdown`], [`Stop`], [`Reply::Quit`])
/// and has a window show things ([`Request::Show`], [`Reply::Show`],
/// [`Reply::Shown`], [`Show`]), and a summary says an update is installed
/// ([`Summary::outdated`]) ([`TRAY_LEVEL`]).
/// 50: phones hand the host a grant to push what its panes ask to them
/// and say whether their app is in front ([`Request::PushGrant`],
/// [`Reply::PushGrant`], [`Request::PushRevoke`], [`Request::Presence`],
/// [`PUSH_LEVEL`]).
/// 51: a phone's grant asks the host to keep its Live Activity or Live
/// Update current ([`PushGrant::activity`], [`ACTIVITY_LEVEL`]).
/// 52: windows show the quick terminal ([`Show::Quick`]), and the daemon
/// keeps the quick terminal's window out of the windows it reopens and
/// keeps ([`QUICK_LEVEL`]); a structure taking another window key's pane
/// re-lists both keys' panes ([`HANDOFF_LEVEL`]).
/// 53: windows hear the widgets the daemon's plugins' host halves offer the
/// widget bar, after the welcome and whenever they change
/// ([`Reply::Widgets`]).
/// 54: windows ask for the hosts the machine saved and shares
/// ([`Request::SharedHosts`], [`Reply::SharedHosts`],
/// [`SHARED_HOSTS_LEVEL`]).
/// 55: [`Request::Put`]'s `mode`, the permission bits of a file a window
/// transfers to the daemon's host ([`TRANSFER_LEVEL`]).
/// 56: process sessions sample the machine's meters for a window's widget
/// bar ([`super::super::procs::ProcsRequest::Vitals`], [`VITALS_LEVEL`]).
/// 57: the daemon asked for and reported its own macOS privacy permissions
/// (`Request.Permissions`, `Reply.Permissions`), retired since: on macOS it
/// runs as Tern, which holds the window's permissions.
/// 58: a restart answers once its windows left or [`RESTART_WAIT`] passed,
/// counting apart those that did not leave, whose processes it ends
/// ([`Reply::Restart`]'s `failed`, [`RELAUNCHED_LEVEL`]).
/// 59: windows hand a click on a button of a plugin's widget card to the
/// plugin's host half ([`Request::WidgetAction`], [`WIDGET_ACTION_LEVEL`]).
/// 60: daemons answer [`Request::PaneSave`] ([`SAVE_LEVEL`]), and windows
/// draw omp's agents tray ([`AGENTS_TRAY_LEVEL`]).
/// 61: git sessions read review sources, a branch against its base or
/// commits (`stencil_git::worker::Job::Review`, [`GIT_REVIEW_LEVEL`]), and
/// working-tree files and committed changes carry their stamps.
/// 62: a script's or window's structure goes in only over the one it
/// edited ([`Request::SwapLayout`], [`Reply::LayoutSwapped`],
/// [`Inspect::revision`], [`Reply::Layout`]'s `revision`,
/// [`SWAP_LEVEL`]); daemons tell their panes'
/// programs when the surface feature `tray` comes or goes (a `features`
/// event), and leave it out while a window below [`AGENTS_TRAY_LEVEL`] is
/// attached ([`FEATURES_LEVEL`]).
/// 63: per-pane flow control ([`Request::PaneCredit`], [`CREDIT_LEVEL`]) and
/// lossless live mirror checkpoints (unfinished parser state and kitty
/// graphics in [`Reply::Snapshot`]): a pane that outruns a viewer pauses and
/// catches up in place instead of disconnecting the connection.
/// 64: a live [`Reply::Output`] carries its own parsed-byte credit.
/// 65: pane recordings ([`Request::Record`], [`Reply::Recording`],
/// [`Reply::Recorded`], [`RECORD_LEVEL`]).
/// 66: process sessions measure what panes' processes use for the tab under
/// a window's pointer ([`super::super::procs::ProcsRequest::Load`],
/// [`LOAD_LEVEL`]).
/// 67: a daemon hands its programs to a daemon process of the build it
/// becomes ([`Request::Upgrade`]'s [`Handover::Successor`], [`SUCCESSOR`]).
/// 68: the daemon tells a pane's live surface whether any window shows the
/// pane (TSP `visible`), from what they say they show ([`Request::Shown`];
/// a window out of sight shows nothing), so windows send none
/// ([`SURFACE_SIGHT_LEVEL`]).
/// 69: windows tell the daemon's host plugins their resolved locale
/// ([`Request::PluginLocale`], [`PLUGIN_LOCALE_LEVEL`]).
/// 70: a window (a phone) shows every window's sessions at once
/// ([`Request::Hello`]'s `every`, [`EVERY_LEVEL`]).
/// 71: a client on another machine runs the browser ops of the host's
/// scripts ([`Request::Browsers`] from a remote client,
/// [`REMOTE_BROWSERS_LEVEL`]).
/// 72: screen hosts list the codecs they encode and take a viewer's codec,
/// JPEG quality and bitrate cap, also while sharing
/// (`stencil_screen::proto::Event::Host`'s `codecs`, `Open::quality`,
/// `Request::Quality`); a viewer changes quality only on a host that
/// listed codecs.
/// 73: windows draw omp's job lines (the surface feature `jobs`), which
/// daemons leave out while a window below [`JOB_LINES_LEVEL`] is attached.
/// 74: the daemon tells a pane's live surface whether the window whose
/// sizes apply reads its checkout and shows it itself (TSP `checkout`),
/// from what windows say ([`Request::Checkout`]), so windows send none
/// ([`CHECKOUT_LEVEL`]).
/// 75: screen hosts share their sound (`stencil_screen::proto::Event::Host`'s
/// `audio`, `Open::audio`, `Request::Audio`, `Event::Audio`,
/// `Event::AudioStatus`) on a stream of its own ([`Route::Audio`]).
/// 76: windows draw a screen surface opened with `inline:true` in place of
/// the inline one (the surface feature `inline`), which daemons leave out
/// while a window below [`INLINE_SCREEN_LEVEL`] is attached.
/// 78: plugin catalogs carry named UI entries (`ui_entries`), sent to an
/// older window with those plugins failed and the reason instead; windows
/// ask the daemon that owns a pane for its plugin UI's directory
/// capabilities ([`Request::CapCall`], [`Reply::CapAnswer`],
/// [`NAMED_UI_LEVEL`]).
/// 79: the file hub serves media preview PNGs ([`THUMBNAIL_LEVEL`]).
/// 80: windows show the session a `tmux -CC` client in a pane controls as
/// tabs and panes ([`Reply::TmuxCc`], [`TMUX_CC_LEVEL`]).
/// 81: a block reopened with its closed tab starts as a restart would bring
/// it back ([`Spawn::reopens`]).
/// 82: a client on another machine hosts the live audio of the panes it
/// shows for their programs ([`Request::LiveAudio`], [`Reply::LiveCall`],
/// [`Request::LiveReply`], [`Request::LiveEvent`], [`LIVE_AUDIO_LEVEL`]).
/// 83: windows report held keys to the fields that list them (the surface
/// feature `hold`), which daemons leave out while a window below
/// [`HOLD_LEVEL`] is attached.
/// 84: panes hibernate and wake ([`Request::Hibernate`], [`Request::Wake`],
/// [`Reply::Hibernated`], [`Reply::Waking`]), windows page a sleeping pane's
/// cold chunks and search it offline ([`Request::SurfaceChunk`],
/// [`Request::SurfaceSearch`]), pin panes awake ([`Request::SetKeepAwake`])
/// and restart panes atomically ([`Request::RestartPane`],
/// [`HIBERNATE_LEVEL`]).
/// 85: a window can watch git summaries of its visible panes' directories
/// on the daemon's machine ([`GIT_SUMMARY_LEVEL`]).
/// 86: plugin UI entries may hold up to 1 MiB of Luau
/// (`tern_plugins::replica::SOURCE_LIMIT`), sent to an older window with
/// the plugins over its limit failed and the reason instead
/// ([`LARGE_UI_LEVEL`]).
/// 87: windows send a plugin's host half messages and hear its answers
/// ([`Request::PluginMessage`], [`Reply::PluginAnswer`],
/// [`PLUGIN_MESSAGE_LEVEL`]).
/// 88: windows keep an `md`'s links of the schemes it claims and send their
/// clicks to its program (the surface feature `links`), which daemons leave
/// out while a window below [`LINKS_LEVEL`] is attached.
/// 89: [`Request::WidgetAction`]'s `value`, the value a plugin's widget
/// card slider was let go at ([`WIDGET_SLIDER_LEVEL`]).
/// 90: windows honor a picker's `tap: "select"` on phones. Daemons omit
/// `picker-tap` while a window below [`PICKER_TAP_LEVEL`] is attached.
/// 91: [`ClientInfo::controls`] in [`Inspect`] ([`CONTROL_WINDOWS_LEVEL`]).
/// 92: local windows learn their live PTY children in [`Reply::Synced`]
/// ([`CHILD_PID_LEVEL`]).
/// 93: a restarted pane may reopen itself, going on with what it runs
/// ([`Spawn::reopens`] in [`Request::RestartPane`]).
/// 94: [`Event::StatusChanged`], and whether a pane's question was answered
/// ([`PaneInfo::settled`]).
/// 95: omp sessions run `omp usage --json` for the usage widgets
/// ([`super::super::omp::OmpRequest::Usage`], [`OMP_USAGE_LEVEL`]).
/// 96: a mirror nobody viewed no longer keeps a window's programs running
/// as it closes for good, and windows hear who does
/// ([`Request::FollowViewers`], [`Request::Viewed`], [`Reply::Viewers`],
/// [`VIEWERS_LEVEL`]).
/// 97: a scrollback page names the request it answers
/// ([`Request::HistoryPage`]'s and [`Reply::History`]'s `request`).
/// 98: why omp gave no usage report comes typed, for the window to word
/// ([`super::super::omp::OmpFailure`], [`OMP_FAILURE_LEVEL`]).
///
/// Bumped when a message, a field or a value is added, or a peer starts
/// relying on new behavior, never a gate: peers of different levels serve
/// each other, skipping what they do not know (the compatibility notes in
/// `proto/daemon.proto`), and a window compares the daemon's to tell the
/// user it is behind.
pub const VERSION: u32 = 98;

/// The first level whose windows read
/// [`OmpFailure::Failed`](super::super::omp::OmpFailure::Failed) and
/// [`OmpFailure::Unread`](super::super::omp::OmpFailure::Unread).
pub const OMP_FAILURE_LEVEL: u32 = 98;

/// The first level whose windows say that their user viewed them
/// ([`Request::Viewed`]) and whose daemons tell who does
/// ([`Reply::Viewers`]).
pub const VIEWERS_LEVEL: u32 = 96;

/// The first level whose daemons run `omp usage --json` for a window
/// ([`super::super::omp::OmpRequest::Usage`]).
pub const OMP_USAGE_LEVEL: u32 = 95;

/// The first level whose local windows receive a pane's live PTY child PID.
pub const CHILD_PID_LEVEL: u32 = 92;

/// The first level whose phone pickers can select without activating.
pub const PICKER_TAP_LEVEL: u32 = 90;

/// The first level whose daemons report which clients take relayed controls.
pub const CONTROL_WINDOWS_LEVEL: u32 = 91;

/// The first level whose daemons hand [`Request::WidgetAction`]'s `value`
/// to the plugin's host half; an older one drops it, so a window moves a
/// host widget's card slider only on daemons from here on.
pub const WIDGET_SLIDER_LEVEL: u32 = 89;

/// The first level whose windows draw an `md`'s links of the schemes it
/// claims and send their clicks to its program (the surface feature
/// `links`).
///
/// An older one draws them as their text, so while one is attached daemons
/// leave `links` out of what they tell programs, which then show what the
/// links would open some other way.
pub const LINKS_LEVEL: u32 = 88;

/// The first level that watches git summaries for remote pane headers.
pub const GIT_SUMMARY_LEVEL: u32 = 85;

/// The first level whose daemons hand a window's message to a plugin's
/// host half and answer it ([`Request::PluginMessage`]); an older one
/// ignores it, so a window sends it only to daemons from here on.
pub const PLUGIN_MESSAGE_LEVEL: u32 = 87;

/// The first level whose windows report a key held in a program's field to
/// that field (the surface feature `hold`, a `hold` event).
///
/// An older one sends the key's auto-repeat instead, so while one is
/// attached daemons leave `hold` out of what they tell programs, which then
/// tell a hold from the repeats themselves.
pub const HOLD_LEVEL: u32 = 83;

/// First level whose clients on another machine host a pane program's
/// live audio (TSP feature `live-audio`).
///
/// A desktop Tern says so after its hello ([`Request::LiveAudio`]), and
/// the daemon then lists it among the pane's `audio-endpoints` and routes
/// the program's `live-*` queries to it ([`Reply::LiveCall`]).
pub const LIVE_AUDIO_LEVEL: u32 = 82;

/// First level whose windows show the session a `tmux -CC` client in one
/// of their panes controls ([`Reply::TmuxCc`]): its windows as tabs, their
/// panes as panes.
pub const TMUX_CC_LEVEL: u32 = 80;

/// The first level whose daemons hibernate panes: they stop a pane's
/// program and page its surface to disk, serve its cold chunks and offline
/// searches, and honor keep-awake pins.
pub const HIBERNATE_LEVEL: u32 = 84;

/// The first level whose windows run UI entries up to 1 MiB: an older
/// window gets the plugins with a larger entry failed
/// ([`tern_plugins::catalog::Catalog::before_large_ui`]), since it would
/// refuse the whole catalog for one.
pub const LARGE_UI_LEVEL: u32 = 86;

/// First level whose file hub answers
/// [`crate::files::wire::Request::Thumbnail`].
pub const THUMBNAIL_LEVEL: u32 = 79;

/// First level whose catalogs carry named UI entries and whose daemons
/// answer [`Request::CapCall`]: an older window gets those plugins failed
/// ([`tern_plugins::catalog::Catalog::before_named_ui`]), an older
/// daemon's single bundle fails its plugin here.
pub const NAMED_UI_LEVEL: u32 = 78;

/// First client supporting pure plugin UI bundles, model checkpoints, typed
/// keyed events ([`Request::PluginUiInput`]) and private views of built-in
/// bundles ([`Request::BundledView`], [`Reply::BundledFrame`]).
pub const PLUGIN_UI_LEVEL: u32 = 77;

/// The first level whose windows draw a screen surface opened with
/// `inline:true` in place of the live inline surface (the surface feature
/// `inline`: omp's subagent chats).
///
/// An older one draws it as a page over the pane, edge to edge and short of
/// the composer, so while one is attached the daemon's screens leave
/// `inline` out of what they tell programs, which then show it in their
/// inline surface.
pub const INLINE_SCREEN_LEVEL: u32 = 76;

/// The first level whose windows draw omp's job lines (the surface feature
/// `jobs`, a `col` with role `omp.hud.jobs` in a surface's dock).
///
/// An older one draws them as unstyled rows at the dock's edge, so while
/// one is attached (a phone not yet updated, say) the daemon's screens
/// leave `jobs` out of what they tell programs, which then send none.
pub const JOB_LINES_LEVEL: u32 = 73;

/// The first level whose clients on another machine run the browser ops
/// of the host's scripts.
///
/// That is [`Request::Browsers`] from a [`ClientKind::Remote`] client; its
/// daemons relay them there when no window of their own runs them.
///
/// An older client never says it to a remote host, and a daemon takes it
/// from no remote client below this level: its scripts get `no_window`
/// as before.
pub const REMOTE_BROWSERS_LEVEL: u32 = 71;

/// The first level whose daemons show a window every window's sessions at
/// once when its hello asks ([`Request::Hello`]'s `every`).
///
/// It gets one structure of every window key's together and every window
/// key's panes, and its edits are taken apart into each key's. An older
/// daemon shows it the window its hello names, which the user
/// switches with Switch host window…
pub const EVERY_LEVEL: u32 = 70;

/// The first level whose daemons take a window's resolved locale for
/// their host plugins ([`Request::PluginLocale`]).
pub const PLUGIN_LOCALE_LEVEL: u32 = 69;

/// The first level whose daemons on Unix hand their running programs to a
/// new daemon process of the build replacing them
/// ([`Handover::Successor`]); older ones become it in place, whatever the
/// window asked.
pub const SUCCESSOR: u32 = 67;

/// The first level whose process sessions measure what panes' processes
/// use ([`super::super::procs::ProcsRequest::Load`]).
///
/// An older daemon drops the request as malformed, so a window asks only
/// daemons from here on.
pub const LOAD_LEVEL: u32 = 66;

/// The first level whose daemons record a pane's output as an `.ompcast`
/// v2 clip ([`Request::Record`]) and tell windows where each recording is
/// ([`Reply::Recording`]).
///
/// An older daemon cannot decode the request, so a window sends it only to
/// daemons from here on; it tells only windows from here on, which an older
/// one would not understand.
pub const RECORD_LEVEL: u32 = 65;

/// First window level that consumes a receipt on its live output frame.
pub const OUTPUT_CREDIT_LEVEL: u32 = 64;

/// The first level whose windows return parsed-byte credit per pane
/// ([`Request::PaneCredit`]).
///
/// Its daemons bound in-flight pane output per viewer, pausing and
/// checkpointing only a lagging pane instead of dropping the connection.
pub const CREDIT_LEVEL: u32 = 63;

/// Maximum encoded size of one split live checkpoint, including both graphics
/// buffers.
pub(in crate::daemon) const MAX_CHECKPOINT: usize = 1 << 30;

/// The first level whose daemons answer [`Request::SwapLayout`] and give
/// the revision of the structure they keep ([`Inspect::revision`],
/// [`Reply::Layout`]'s `revision`).
///
/// A script's or window's structure edit goes in only over the structure it
/// edited, and is made again over another client's that came in meanwhile.
/// An older daemon ignores the request, so a client publishes to it as
/// before ([`Request::Layout`]), the last structure in winning.
pub const SWAP_LEVEL: u32 = 62;

/// The first level whose windows draw omp's agents tray (the surface
/// feature `tray`, a `col` with role `omp.tray` in a surface's dock).
///
/// An older one draws the tray as a plain column of every card, finished
/// ones included, over the transcript, so while one is attached (a phone
/// not yet updated, say) the daemon's screens leave `tray` out of what they
/// tell programs, which then show their running work themselves.
pub const AGENTS_TRAY_LEVEL: u32 = 60;

/// The first level whose daemons tell their panes' programs themselves
/// when the surface feature `tray` comes or goes (a `features` event).
///
/// They decide from the windows' Agents tray setting, and the windows
/// attached ([`AGENTS_TRAY_LEVEL`]).
///
/// A window tells an older one's programs through its mirrors of their
/// panes, and one of this level's not: its mirror, which knows only its own
/// setting, could put back the tray a window too old to draw it hides.
pub const FEATURES_LEVEL: u32 = 62;

/// The first level whose daemons answer [`Request::PaneSave`]: `tern
/// record` takes each pane's whole scrollback from them, an older one's
/// from what the window holds.
pub const SAVE_LEVEL: u32 = 60;

/// The first level whose daemons hand [`Request::WidgetAction`] to the
/// plugin's host half; an older one cannot decode it, so a window sends it
/// only to daemons from here on.
pub const WIDGET_ACTION_LEVEL: u32 = 59;

/// The first level whose process sessions sample the machine's meters
/// ([`super::super::procs::ProcsRequest::Vitals`]).
///
/// An older daemon drops the request as malformed, so a window asks only
/// daemons from here on.
pub const VITALS_LEVEL: u32 = 56;

/// The first level whose daemons answer [`Request::SharedHosts`]; an older
/// one ignores it, so a window asks only daemons from here on.
pub const SHARED_HOSTS_LEVEL: u32 = 54;

/// The first level whose daemons give a file [`Request::Put`] writes the
/// permission bits its `mode` carries.
///
/// An older one ignores `mode` and keeps the file the user's alone (0600).
pub const TRANSFER_LEVEL: u32 = 55;

/// The first level whose windows show the quick terminal for
/// [`Show::Quick`].
///
/// Its daemons keep the quick terminal's window key (`daemon::QUICK_WINDOW`)
/// out of the windows they reopen and list as kept ([`Summary::kept`]).
///
/// An older window ignores the request, and an older daemon would reopen
/// the quick terminal as a plain window.
pub const QUICK_LEVEL: u32 = 52;

/// The first level whose daemons re-list the panes of both window keys
/// ([`Reply::Panes`]) when a structure ([`Request::Layout`]) takes a pane
/// from another key.
///
/// An older one leaves the pane listed under the key it left, so a window
/// hands a pane off to another window only on daemons from here on.
pub const HANDOFF_LEVEL: u32 = 52;

/// The first level whose daemons post a host's activity for a grant that
/// asks for it ([`PushGrant::activity`]); an older one keeps the grant and
/// posts none, so a phone asks only daemons from here on.
pub const ACTIVITY_LEVEL: u32 = 51;

/// The first level whose daemons take a phone's push grant
/// ([`Request::PushGrant`], [`Request::PushRevoke`]) and heed its presence
/// ([`Request::Presence`]).
///
/// An older one ignores all three, so a phone that asked it would wait for
/// a [`Reply::PushGrant`] that never comes.
pub const PUSH_LEVEL: u32 = 50;

/// The first level whose daemons serve a tray ([`ClientKind::Tray`]).
///
/// They stop for their user ([`Request::Shutdown`]), have a window show
/// what the tray asks ([`Request::Show`]) and tell windows to quit
/// ([`Reply::Quit`]); an older one ignores the tray's hello and both
/// requests.
pub const TRAY_LEVEL: u32 = 49;

/// The first level whose daemons tell a client that asks what their panes
/// ask of their user ([`Request::Attention`], [`Reply::Attention`]).
///
/// An older one ignores the request, so its client would wait for a
/// summary that never comes.
pub const ATTENTION_LEVEL: u32 = 48;

/// The first level whose daemons' file hubs answer
/// `crate::files::wire::Request::Search`; an older one drops it as an
/// unknown request and never answers.
pub const SEARCH_LEVEL: u32 = 47;

/// The first level whose daemons read review sources for a window's git
/// sessions (`stencil_git::worker::Job::Review`); an older one drops the job
/// as a malformed request and never answers it.
pub const GIT_REVIEW_LEVEL: u32 = 61;

/// The first level whose daemons read diff previews for a window's git
/// sessions (`stencil_git::worker::Job::Peek`); an older one drops the job
/// as a malformed request and never answers it.
pub const GIT_PEEK_LEVEL: u32 = 44;

/// The first level whose daemons answer [`Request::HostSettings`]: a
/// window shows and edits a remote host's host preferences
/// ([`crate::settings::side`]) only on one of this level or later.
pub const HOST_SETTINGS_LEVEL: u32 = 43;

/// The first level whose windows pull each pane's screen.
///
/// A window of this level gets [`Reply::Panes`] after its welcome instead
/// of every screen and scrollback: it asks for each pane's screen with
/// [`Request::Sync`] (resuming a mirror it kept across a reconnect from the
/// last [`Reply::Output`] `seq` it applied), in the order it shows them and
/// a few at a time, and for scrollback a page at a time with
/// [`Request::HistoryPage`]. A pane's output reaches it only once that pane
/// is in sync ([`Reply::Synced`]).
pub const PULL_LEVEL: u32 = 42;

/// The first protocol level whose daemons hand their running programs to
/// the build replacing them ([`Request::Upgrade`]); older ones are stopped
/// and restore what they saved.
pub const HANDOFF: u32 = 13;

/// The first level whose daemons take [`Request::Put`]: send to cloud checks a
/// cloud machine's.
pub const PUT: u32 = 15;

/// The first level whose daemons run git sessions ([`Request::Git`]).
pub const GIT_LEVEL: u32 = 17;

/// The first level whose daemons create repositories, fetch avatars and
/// read AI staging units for a window's git sessions.
pub const GIT_HOST_LEVEL: u32 = 27;

/// The first level whose daemons sample their machine's processes for a
/// window ([`Request::Procs`]).
pub const PROCS_LEVEL: u32 = 21;

/// The first level whose daemons keep canvases ([`Request::Canvas`]).
pub const CANVAS_LEVEL: u32 = 22;

/// The first level whose daemons record profiles for a window
/// ([`Request::Profile`]).
pub const PROFILE_LEVEL: u32 = 28;

/// The first level whose daemons run omp sessions' gateway posts
/// ([`Request::Omp`]).
pub const OMP_LEVEL: u32 = 29;

/// The first level whose daemons run notebook kernels for a window
/// ([`Request::Notebook`]).
pub const NOTEBOOK_LEVEL: u32 = 30;

/// The first level whose daemons host Carly for a window
/// (`daemon::omp::OmpRequest::Agent` on [`Request::Omp`]).
pub const CARLY_LEVEL: u32 = 31;

/// The first level whose daemons tell a window what the tmux clients in its
/// panes show ([`Reply::Tmux`]) and switch their windows and panes
/// ([`Request::TmuxWindow`], [`Request::TmuxPane`]).
pub const TMUX_LEVEL: u32 = 32;

/// The first level whose daemons run SQLite engines for a window
/// ([`Request::Sqlite`]).
pub const SQLITE_LEVEL: u32 = 33;

/// The first level whose daemons relay control lines to windows
/// ([`Request::Control`]).
pub const CONTROL_LEVEL: u32 = 34;

/// The first level whose daemons restart Tern for a CLI
/// ([`Request::Restart`]).
pub const RESTART_LEVEL: u32 = 39;

/// The first level whose windows hear that a restart they were told of
/// failed ([`Reply::RestartFailed`]).
pub const RESTART_FAILED_LEVEL: u32 = 45;

/// The first level whose daemons answer [`Request::Restart`] once the
/// windows told left or [`RESTART_WAIT`] passed, saying how many did not
/// ([`Reply::Restart`]'s `failed`); they answer an older client at once.
pub const RELAUNCHED_LEVEL: u32 = 58;

/// How long a restarting daemon waits for the windows it told to leave
/// before it ends the processes of those still there and goes on
/// ([`Request::Restart`]).
pub const RESTART_WAIT: Duration = Duration::from_secs(10);

/// The first level whose daemons read stored files for a window's git
/// sessions.
///
/// They send a diff's media sides with their bytes
/// (`stencil_git::worker::Job::Blob`); older ones send image sides only,
/// binaries sized.
pub const GIT_BLOB_LEVEL: u32 = 36;

/// The first level whose daemons start a pane under its tab's resource
/// ceilings ([`Spawn::limits`]); an older one would start it unconfined.
pub const LIMITS_LEVEL: u32 = 35;

/// The first level whose windows take a pane's surface images as
/// [`Reply::Blob`]s and its [`Reply::Output`] without the TSP `b` messages
/// that carried them; older ones get the output raw.
pub const BLOB_LEVEL: u32 = 23;

/// The first level whose windows take kitty graphics uploads decoded.
///
/// They get the images a pane's screen decoded from direct uploads as
/// [`Reply::Image`]s and its [`Reply::Output`] (also without TSP `b`
/// messages) with a reference in place of each such upload; windows at
/// [`BLOB_LEVEL`] get the uploads in their output.
pub const IMAGE_LEVEL: u32 = 24;

/// The first level whose daemons answer [`Request::Blobs`]: a window asks
/// only those for the blobs its mirrors lack.
pub const BLOBS_LEVEL: u32 = 25;

/// The first level whose network windows connect at the [`Reply::Welcome`]
/// and take each pane's [`Reply::Snapshot`] as it comes.
///
/// An older one waits for every pane's screen within its connect deadline,
/// which megabytes of TSP surfaces (an omp chat) overrun on a slow link, so
/// a session daemon sends it each large screen twice: first without its
/// surfaces (`Screen::save_bare`), then whole, which replaces it. Its
/// scrollback rides the pane's stream, behind the whole screen, rather than
/// a stream of its own ([`Route::History`]), which could bring it before the
/// replacement and lose it.
pub const LATE_SNAPSHOTS: u32 = 37;

/// The first level whose daemons tell a pane's live surface whether any
/// window shows the pane (TSP `visible`).
///
/// They tell it from the windows' [`Request::Shown`]: windows send no `visible`
/// of their own, and a pane one window hides but another shows stays shown. A
/// window below it never says it hides anything, so while one is attached every
/// pane counts as shown.
pub const SURFACE_SIGHT_LEVEL: u32 = 68;

/// The first level whose daemons tell a pane's live surface whether the
/// window whose sizes apply reads its checkout and shows it itself (TSP
/// `checkout`).
///
/// They tell it from the windows' [`Request::Checkout`], following the
/// sizes, so the program draws its bar for the window it is laid out for:
/// a phone (which shows no checkout) and a computer's window showing the
/// same omp chat no longer overrule each other, the last to draw it
/// winning. A holder below it tells its programs itself.
pub const CHECKOUT_LEVEL: u32 = 74;

/// The first level whose daemons resize a pane's live surface.
///
/// The first level whose daemons tell a pane's live surface the size they
/// give its program (TSP `resize`, as the window whose sizes apply resizes
/// it or another window takes them over): windows showing the pane send no
/// `resize` of their own, so the program hears one width, not each
/// window's.
pub const SURFACE_SIZE_LEVEL: u32 = 38;

/// How many bytes one [`Request::Put`] carries at most.
pub const PUT_CHUNK: usize = 1 << 20;

/// Where windows put files from their own machine attached on the daemon's
/// host.
///
/// [`Request::Put`] writes each as `<xxh3 of its bytes>/<its name>` here (`~`:
/// the daemon user's home), for a pane or Carly; daemons remove ones older
/// than a week.
pub const ATTACHMENTS: &str = "~/.cache/tern/attachments";

/// The largest frame either side accepts (a snapshot of a huge scrollback
/// fits well within it).
pub const MAX_FRAME: usize = 256 << 20;
