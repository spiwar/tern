//! The session daemon: one process per user that owns every pane's program,
//! so sessions outlive the windows showing them.
//!
//! `tern daemon` ([`main`]) listens on a Unix socket, or on Windows a named
//! pipe (`\\.\pipe\tern-<user>`), that only its user may reach
//! ([`socket_path`]; one daemon per user, guarded by a lock file beside the
//! socket or by the pipe's first instance). The first window starts it
//! detached when nothing answers ([`client::Client::launch`]); on macOS
//! launchd does, as Tern's launch agent ([`AGENT`]), when Tern runs from its
//! bundle: a process a window spawned would keep Tern in the Dock as
//! "Running in Background" once Tern quit (one a window spawned, by an
//! older build or while the agent was off, moves under the agent when the
//! window restarts it: [`client::Client::restart_local`]). On Linux it
//! leaves the systemd unit a desktop launched the window in for a scope of
//! its own as it starts (`scope`), so that unit ends with the window. With
//! Settings › Sessions › Start at login on, the system starts it at login too
//! ([`LOGIN`]), with no window, so what it kept comes back on its own. It
//! exits once
//! no window is attached and no program is left running (seconds later, or
//! a minute after it started while no window has reached it yet: the
//! window that started it connects only after its first frame), and works
//! from the home directory however it started.
//!
//! The daemon keeps one authoritative `stencil_term` screen per pane (its
//! scrollback compressed in memory), parsed on a single loop. Each pane's
//! reader thread gathers what its program writes (a batch of up to 64 KiB
//! while the program streams, at once for an interactive trickle), queues
//! it and wakes the loop through its note channel, so reading the
//! pseudoterminal overlaps parsing and a streaming program rarely waits on
//! the loop; a pane whose queue is full stops being read until the loop
//! catches up. On Windows a thread waiting for each program to exit wakes
//! the loop too, as a `ConPTY` pipe stays open after its program ends. It
//! also keeps the last structure a window sent (sessions, tabs, splits, the
//! session and tab each showed), opaque JSON it hands to the next window.
//!
//! # Windows
//!
//! Each window says hello with its window key (empty for the first; a
//! process's other windows are numbered from 2), and each key has a
//! structure and panes of its own: a pane belongs to the key of the client
//! that started it (else of the structure naming it), and its screens,
//! output and exits reach only that key's windows. A window opening afresh
//! (a launch, New Window: the hello's `fresh`) gets sessions of its own:
//! when another window of the daemon's own user (a local connection, not a
//! remote client the network service vouched for) already shows the key it
//! asked for, the daemon gives it the lowest numbered key no window shows
//! nor structure holds, and its welcome names the key. So a second Tern
//! started from a shell opens a window of its own, as New Window does,
//! except that a launch's first window takes, before any new key, the
//! lowest key whose window of this machine left without closing for good
//! (killed, crashed, replaced by a relaunch) and whose structure names
//! panes, so relaunches do not pile up windows running unseen.
//! Windows reconnecting, browser tabs and other machines keep the key they
//! ask for, and two windows of one key mirror each other: a launch whose
//! key only another machine's window shows mirrors that window, so the
//! first windows of two machines share their sessions whichever opened
//! first. Another machine's window asking for a key the daemon keeps
//! nothing for (no structure, no window) takes the lowest key whose
//! structure names panes no window shows, and its welcome names that key
//! (the window asks for it again as it reconnects): sessions left running
//! by a window that never came back show there rather than beside an empty
//! session of its own. The first window's welcome lists the keys whose
//! structures no window shows (`"windows"` in its structure) for it to
//! open again at launch; a key whose structure lost its last pane is
//! forgotten (unless it names the remote session its window shows: its
//! sessions are on that host, and it reopens there), as is
//! one whose window closed for good
//! ([`Request::CloseWindow`](wire::Request::CloseWindow): a window closed
//! while the app keeps others open), whose programs end, unless another
//! window holds it: one of the daemon's own user, or one of another
//! machine or a browser tab whose user viewed it
//! ([`Request::Viewed`](wire::Request::Viewed)); a mirror attached on its
//! own holds nothing and sees them end. The closing window's prompt says
//! which, from [`Reply::Viewers`](wire::Reply::Viewers). Quitting keeps
//! every window's. Panes learn their
//! key (`TERN_WINDOW_KEY`), as do the processes window plugins start, so
//! scripts run in them work on their window (a script in a pane follows
//! it to the key whose structure names it now,
//! [`script::Script::connect_here_in`]); inspections name each
//! client's key, and a script asking for a key no window shows and no
//! structure holds hears which keys windows show
//! ([`script::Script::check_window`]).
//!
//! A phone (the app, or the web client in a phone's or tablet's browser)
//! shows every window at once instead (the hello's `every`,
//! [`wire::EVERY_LEVEL`]): it is welcomed with every window key's
//! structure put together (each key's sessions and tabs, the quick
//! terminal's and cloud jobs' left out) and hears every window key's
//! panes; what it publishes is taken apart again into each key's
//! structure, a new session going to the lowest key that keeps one, and
//! each key whose structure changed is relayed to that key's windows. It
//! is no window of its key: closing it ends nothing, it keeps no key's
//! programs running as that key's window closes for good, and launches
//! reopen and take keys as if it were not there.
//!
//! # Crash recovery
//!
//! The daemon also keeps that structure, every pane's program and
//! arguments, size, directory, screen and (capped) scrollback, and the omp
//! session file the omp it runs reported, and any OSC 7577 program resume
//! records, in a state file ([`wire::State`]), written
//! off its loop (each save appending what changed since the one before)
//! after each structure or resume change and every few seconds of output, once
//! more when SIGTERM, SIGHUP or SIGINT (Unix) or a window's
//! [`Request::Stop`](wire::Request::Stop) stops it or it idles out (no
//! window, nothing running). A daemon that starts and finds one left
//! by a daemon that crashed, was stopped or idled out restarts each pane in its
//! directory, under its saved screen and scrollback (without the prompt a
//! shell sat at; omp transcripts as read-only surfaces): any pane with an
//! accepted OSC 7577 record resumes that program verbatim (including omp's
//! `--restore`); otherwise an agent pane whose session file is still there runs
//! its command again with `--resume`, and every other pane starts a login shell
//! that reopens its chat or restartable command at its first prompt.
//! A program whose directory is not there (an unmounted drive or checkout)
//! runs nowhere else: a login shell at home stands in, saying so, and the
//! pane is saved as it was kept until the directory is back, when its
//! program starts there in its place (`server::persist`); a command its
//! user runs in that shell keeps the shell instead.
//! It offers each saved structure to the next window of its key, the login
//! shells marked restored.
//!
//! # Upgrades
//!
//! A window restarting its daemon to run its own build (Restart session
//! daemon) asks one of protocol 13 or later on Unix to
//! [`Upgrade`](wire::Request::Upgrade): the daemon `exec`s the window's
//! executable in place, keeping its lock file, its listening socket and
//! every pane's controlling pseudoterminal open across it, and leaves its
//! state with every scrollback whole in a handoff file beside the state
//! file ([`wire::Handoff`]). The new image (`tern daemon --handoff PATH`)
//! takes the socket and every pane over as they were: the programs stay
//! the process's children and keep running, and windows reconnect to the
//! same socket.
//!
//! On macOS `exec` keeps the process, and with it the code identity it
//! started with, which macOS privacy holds against every program it
//! starts. There a daemon of protocol 67 or later is asked to hand
//! everything on to a new process instead
//! ([`Handover::Successor`](wire::Handover::Successor)): it starts the
//! window's build's daemon (as Tern's launch agent when the agent runs no
//! daemon) and passes it the same descriptors over a socket beside its own
//! (`SCM_RIGHTS`), with the same handoff, then exits. The programs keep
//! running, no longer children of the daemon: their exit statuses are
//! lost. Only when that fails does it become the build in place.
//!
//! A daemon that cannot do either (older, on Windows, its handoff file
//! unwritable, or the `exec` failed) is stopped and restored as after a
//! crash only when the window's user let its programs end or nothing would
//! be lost ([`client::Programs`]); otherwise it runs on unchanged, and the
//! window says why and offers that restart.
//!
//! `tern restart` asks the daemon to
//! [`Restart`](wire::Request::Restart) Tern: every local window that said
//! it starts again when asked ([`Relaunches`](wire::Request::Relaunches))
//! hears [`Relaunch`](wire::Reply::Relaunch) and quits as Restart Tern does,
//! the Tern it starts attaching once it exited. Once those windows left, or
//! after [`wire::RESTART_WAIT`], the daemon ends the processes of those
//! still there (they hang) and answers how many restarted and how many it
//! ended; then, when the executable the daemon started from changed on
//! disk since (an update, a reinstall), it becomes that build in place as
//! above.
//!
//! # Tray
//!
//! The daemon shows itself in the menu bar or system tray through a helper
//! process, `tern tray`, which it starts itself (never a window): this
//! executable with [`SOCKET_ENV`] naming the daemon's socket, while
//! Settings › Sessions › Show in the menu bar (`tray_icon`) is on, the
//! daemon is its user's own (`tern daemon` on [`socket_path`] with
//! [`SOCKET_ENV`] unset; an in-process stand-in, a daemon beside it on
//! another socket and one a test moved with [`SOCKET_ENV`] start none),
//! it runs in a graphical session (macOS: one with access to the
//! window server; Linux: `DISPLAY` or `WAYLAND_DISPLAY` set), and no tray
//! is attached. The helper connects as [`wire::ClientKind::Tray`]
//! ([`client::Client::connect_tray`]), follows the attention summaries
//! ([Attention](self#attention)) and exits when its connection ends or the
//! daemon says [`Reply::Quit`](wire::Reply::Quit). The daemon looks every
//! couple of seconds: a helper that died is started again, each time
//! later and no more after a few that died young; the setting turned off
//! has the tray told to quit, turned on has one started (a watch of
//! `settings.json` reads it on a thread of its own when the file changes
//! and tells the loop, which never reads it). A second tray
//! saying hello replaces the first, and a daemon upgrading in place ends
//! its helper before the `exec`, so the new image starts its own build's.
//! The tray is the daemon's face, not a reason for it to stay: an attached
//! tray neither keeps the daemon from idling out nor counts as the first
//! client a fresh daemon waits a minute for. With no window attached and
//! no program running the daemon exits as it always did, and the helper,
//! its connection ended, goes with it; the next daemon starts one again.
//! No inspection, client event or summary lists the tray.
//!
//! The tray, a command line or a window on the daemon's machine stops it
//! for its user with [`Request::Shutdown`](wire::Request::Shutdown) (Stop
//! Sessions…, `tern daemon stop`), and the daemon decides
//! ([`wire::Stop`]). Programs end only after their user confirmed a
//! question that named them, or typed the command: an unconfirmed request
//! while programs run is answered with how many, and changes nothing. And
//! a stop is never undone by something starting the daemon again, so the
//! daemon refuses, saying why, when it could not make it hold: a window
//! of a build from before the tray is attached (it would ignore the quit
//! and start a daemon that knows no marker), Tern is restarting, or the
//! held marker cannot be written. Otherwise it writes the marker, answers,
//! tells its machine's windows and the tray to quit, and once those
//! windows left, or after [`wire::RESTART_WAIT`], stops as
//! [`Request::Stop`](wire::Request::Stop) does, its state saved for the
//! next daemon. Until it is gone it becomes no other build (an upgrade
//! asked for is cancelled, later ones and restarts are refused), and a
//! window that attaches is told to quit at once and waited for like the
//! others. The tray also has a window on the daemon's machine show
//! things ([`Request::Show`](wire::Request::Show)): the daemon picks the
//! window (for a pane, one of the key that holds it; else the one focused
//! last, else the first attached) and says whether there was one.
//!
//! The held marker is a file `held` beside the state file ([`hold`],
//! [`held`], [`release`]), holding the Unix time it was written. While it
//! is there nothing but the machine's user starts the daemon again: the
//! network and browser services refuse to start one for a client that
//! reconnects, which hears why (`held_refusal`), and a window that lost
//! its daemon does not relaunch it. A daemon that starts serving removes
//! it: someone opened Tern, ran `tern daemon`, or logged in with Start at
//! login on (the login item is its user's standing instruction: a stop
//! holds for the login session it was made in).
//!
//! # Protocol
//!
//! Frames of [`wire`] messages over the socket: each a little-endian `u32`
//! length, then a protobuf `tern.daemon.Request` or `Reply`
//! (`proto/daemon.proto`), so builds of different protocol levels keep
//! talking: a field a peer does not know is skipped, a message kind it does
//! not know is ignored, and no daemon refuses a client by version (a
//! connection whose first frame is JSON speaks `json.rs`'s protocol: see
//! [Browser automation](self#browser-automation)). A window
//! says [`Request::Hello`](wire::Request::Hello) with its protocol level; the
//! daemon answers [`Reply::Welcome`](wire::Reply::Welcome) (the window's id
//! block, the saved structure, how many panes follow, the connection's id
//! that inspections and client events name it by), then one
//! [`Reply::Snapshot`](wire::Reply::Snapshot) per pane (the screen without
//! scrollback: enough to draw at once), then one
//! [`Reply::History`](wire::Reply::History) per pane (its scrollback, sent
//! after every screen so the first frame never waits on it). From then on
//! every pane's output is teed to every window as
//! [`Reply::Output`](wire::Reply::Output) (raw, or for a window at
//! [`wire::BLOB_LEVEL`] without the TSP `b` messages whose images came
//! just before as [`Reply::Blob`](wire::Reply::Blob)s, and for one at
//! [`wire::IMAGE_LEVEL`] also with a reference in place of each kitty
//! graphics upload whose decoded image came just before as a
//! [`Reply::Image`](wire::Reply::Image)), exits as
//! [`Reply::Exited`](wire::Reply::Exited), and panes other windows start
//! arrive as a `Snapshot` of their blank screen before their first output.
//! Whether a pane's program waits for a password (its terminal reads a line
//! without echoing it) comes as
//! [`Reply::PasswordInput`](wire::Reply::PasswordInput) after the
//! histories and whenever it changes, so windows protect the keystrokes
//! typed into it.
//!
//! A window at [`wire::PULL_LEVEL`] (42) pulls the screens instead, so the
//! one the user looks at comes first and a reconnect costs only what it
//! missed: its welcome counts no panes and is followed by
//! [`Reply::Panes`](wire::Reply::Panes) (the panes of its key and the
//! daemon run's random `epoch`), and nothing of a pane reaches it until it
//! asks [`Request::Sync`](wire::Request::Sync) for that pane. Each pane
//! counts its outputs (`Output`'s `seq`, one more per output, an output
//! with no bytes going to these windows rather than none so the count they
//! applied last is exact) and keeps the frames these windows get of it (up
//! to 1 MiB, the oldest dropped first). A `Sync` naming this run's epoch
//! and the last output its mirror applied gets those frames again from
//! right after that output, when all of them are still kept and they cost
//! less than the screen (or are small: 64 KiB); otherwise the screen as a
//! `Snapshot`, with its `PasswordInput` and tmux view, without its
//! scrollback. [`Reply::Synced`](wire::Reply::Synced) follows (a pane the
//! window may not show is `gone`), and the pane's frames reach that window
//! from the next on. A pane the window starts is in sync at once (its
//! mirror starts blank); one another window starts arrives as its blank
//! `Snapshot` and `Synced`. Scrollback comes a page at a time
//! ([`Request::HistoryPage`](wire::Request::HistoryPage), answered to that
//! window alone as a `History` with the absolute line of its oldest line
//! and whether older ones remain), from the `Synced`'s `lines` down; lines
//! are numbered as they enter the scrollback, so the pages tile it however
//! much output arrives meanwhile, and old lines the scrollback limit drops
//! only end the paging sooner. What renumbers them (a resize rewrapping
//! them, output folded, the newest taken back into the grid) changes the
//! scrollback's numbering, which a fresh `Synced` and every `History` name
//! (`generation`) and each page request gives back: one asked in a
//! numbering whose lines below its `before` moved since is answered by the
//! screen afresh and a `Synced` with where paging starts now, whatever
//! connection asks; and no replay spans a renumbering. A page may travel on
//! a stream of its own and arrive after a screen sent later, so it names the
//! request it answers (`request`, level 97), and the window drops one it
//! asked for before the pane's latest screen. Older windows get the screens
//! pushed as above.
//!
//! Each connection has a byte limit on queued replies, including writes in
//! progress. The remote service shares its limit across that viewer's streams.
//! Windows at [`wire::CREDIT_LEVEL`] (63) additionally flow-control each pane
//! stream with byte reservations ([`wire::Reply::PaneReceipt`]). The mirror
//! returns credit only after parsing through the receipt. From level 64,
//! live output carries its receipt in the same frame. When a pane
//! outruns the viewer, only its delivery pauses; it catches up via replay or
//! a live checkpoint. Ordinary credit is bounded per pane and per viewer;
//! one exceptional asset or checkpoint may use the viewer's bulk allowance.
//! An older viewer, or a wedged transport that
//! overflows the connection budget on non-pane traffic, is disconnected and
//! reconnects and syncs as above.
//!
//! A pane's screen that meets an `image` node naming a blob it lacks reads
//! it from the blob cache of the pane's machine, and then relays it like
//! one the program sent. A window's mirror that still lacks one (sent while
//! the window was away, or before a restart, with the window on another
//! machine) asks for it ([`Request::Blobs`](wire::Request::Blobs)), and the
//! daemon answers that window alone with what its screens or blob cache hold.
//!
//! A window records a pane ([`Request::Record`](wire::Request::Record),
//! level 65): the daemon writes the pane's output, exactly as its program
//! wrote it, into an `.ompcast` v2 clip (gzipped JSON lines, from a keyframe
//! of its screen), on a thread of its own. The key's windows hear where the
//! recording is ([`Reply::Recording`](wire::Reply::Recording): recording,
//! paused, full, and its length then), as it changes and as they join; the
//! window that stops it, or that started it when the pane ends, gets the
//! clip ([`Reply::Recorded`](wire::Reply::Recorded)).
//!
//! The daemon computes the native prompt bars of panes whose shells start
//! with a preset (`tern_prompt`'s engine, on its own threads, against
//! this machine's files and programs): what it computes goes to the pane's
//! screen and to every window as
//! [`Reply::PromptValues`](wire::Reply::PromptValues), never into the
//! program's output. Windows say how bars look
//! ([`Request::PromptConfig`](wire::Request::PromptConfig): on attach and
//! when the settings change; a window on another machine only while none of
//! this machine's is attached, as for the theme, surface settings and
//! scrollback, and a browser tab not on attach); the panes whose bars it
//! computes take it at
//! once, which windows learn as
//! [`Reply::PromptConfig`](wire::Reply::PromptConfig), and so do panes
//! started later. Snapshots carry both.
//!
//! Windows send input ([`Request::Input`](wire::Request::Input)), start and
//! end programs (`Spawn`, `Kill`: closing a tab or session kills its
//! programs; closing a window while others stay open kills its key's,
//! `CloseWindow`; quitting only disconnects), clear a pane (`Clear`: the
//! daemon's screen and every window's, through the pane's output), publish
//! the structure and the theme. A structure (`SwapLayout`, `Layout` from
//! older windows) is relayed to the other windows of its key so they stay
//! live, with its revision; the daemon keeps it only over the revision the
//! window last took or had kept, and refuses it when another client's came
//! in meanwhile, which the window hears first and makes its own edits
//! again over (`session::layout_sync`), so a window and a command editing
//! at once both land.
//! Sizes follow the window of each key the user worked in last: a window
//! that gains focus, or is typed or pressed in, says
//! [`Request::Focus`](wire::Request::Focus), and the panes take the sizes
//! it last asked for (the daemon keeps every window's, applying only the
//! holder's; the first to size a key holds it, and when the holder leaves
//! another window of its key takes over). The daemon tells a pane's live
//! surface each width it applies (TSP `resize`), and windows send none of
//! their own ([`wire::SURFACE_SIZE_LEVEL`]), so a program shown in several
//! windows hears one width. It hears the same window's word on its checkout
//! (TSP `checkout`: whether the window shows the branch itself), which each
//! window says per pane ([`Request::Checkout`](wire::Request::Checkout),
//! [`wire::CHECKOUT_LEVEL`]).
//!
//! Windows also list directories on the daemon's machine
//! ([`Request::ListDir`](wire::Request::ListDir), answered in
//! [`Reply::Dir`](wire::Reply::Dir) batches on a thread of their own), which
//! is how pickers browse a remote host.
//! A window's Files trees run there too: each
//! [`Request::Fs`](wire::Request::Fs) session (at most eight per client)
//! gets its own `stencil_files` engine, whose events come back as
//! [`Reply::Fs`](wire::Reply::Fs) to that client only; closing the session
//! or the connection ends it.
//!
//! # Scripts
//!
//! The same protocol is the API scripts use. A hello says what connects
//! ([`ClientKind`](wire::ClientKind)): a script gets no screens or output,
//! only answers and the events it asks for. Questions carry an id their
//! answer repeats: `Inspect` (the structure, every pane, every client),
//! `Process` (a pane's program and the job in front of its terminal),
//! `Capture` (a pane's screen as text, HTML or ANSI) and `Wait` (until a
//! program exits, its shell shows a prompt or it goes quiet); a question
//! the daemon cannot answer gets [`Reply::Error`](wire::Reply::Error).
//! `Key`, `Mouse` and `Paste` are input the daemon encodes in the pane's
//! current modes, as a window would. `Subscribe` picks the
//! [`Event`](wire::Event)s a client hears: clients coming and going, panes
//! started, resized, closed and exited, structure changes, titles,
//! directories and bells.
//!
//! A pane started with `keep_open` (`SetKeepOpen` changes it) stays after
//! its program exits, its screen and exit status there to read, until it is
//! killed; windows learn it from its snapshot and
//! [`Reply::KeepOpen`](wire::Reply::KeepOpen), and the daemon does not idle
//! out while one is left. A spawn without a program runs the daemon user's
//! login shell.
//!
//! [`script`] builds on this what `tern ls`, `tern split`, `tern move`,
//! `tern wait`, `tern capture`, `tern events` … do ([`cli`]): it names
//! blocks by id, `@focused`, title or program, and edits the structure the
//! way a window does (the split tree's own algorithms), publishing it as
//! `SwapLayout`: the daemon keeps it only over the structure the script
//! edited (the revision `Inspect` gave), else answers that another
//! client's came in meanwhile, which the script loads and edits again, so
//! two commands editing at once (`tern new tab` twice) both land. The
//! daemon relays it and every attached window adopts it live, so a block a
//! script splits off shows in every window at once. A structure may name a
//! pane windows should show (`tern focus`), which they do once as they
//! adopt it.
//!
//! # Attention
//!
//! The daemon knows what each pane's program asks of its user with no
//! window attached: as its loop parses a pane's output it reads the
//! program's status reports (OSC 7501: working, blocked, done, error, with
//! their message) and, from a program that reports none, a notification
//! (OSC 9/99/777) as waiting on the user, the way a window fills its
//! needs-attention inbox ([`crate::attention`] reads for both). So a pane
//! is idle, working, waiting, finished or failed since some moment, with
//! what its program said and, while it waits on a structured approval (an
//! omp tool asking), that approval's surface and node. A wait a
//! notification began ends when somebody types into the pane, its program
//! takes the notification back or its command finishes; a program that
//! exited neither works nor waits.
//!
//! A client that says [`Request::Attention`](wire::Request::Attention)
//! (level 48, [`wire::ATTENTION_LEVEL`]; [`client::Client::attend`]) hears
//! a [`Reply::Attention`](wire::Reply::Attention) at once and after each
//! change: a [`wire::Summary`] of every pane of every window key (its key,
//! label, program, directory, state, message, time in that state, approval,
//! and whether an attached window shows it, which windows say with
//! [`Request::Shown`](wire::Request::Shown)), how many programs run and how
//! many panes work and wait, the keys windows show and those kept with
//! none, and the windows attached (which is on another machine and who it
//! is there, which was focused last). Changes are told at most every
//! quarter second, the last state always, so a pane that flickers between
//! states floods nobody. Only clients that asked hear it, whatever their
//! kind: a tray icon's helper and a phone's notifications follow it. A JSON
//! script cannot ask.
//!
//! # Push
//!
//! A phone whose app is suspended follows nothing, so a desktop host's
//! daemon tells it through a push gateway (the platform repo's `apps/push`,
//! which forwards through APNs and FCM) when a pane needs its user and nobody
//! looks.
//!
//! The phone mints a grant at the gateway and a 32-byte key, and hands the
//! host both over its authenticated remote connection:
//! [`Request::PushGrant`](wire::Request::PushGrant) (level 50,
//! [`wire::PUSH_LEVEL`]; [`client::Client::push_grant`]) with a
//! [`wire::PushGrant`]: the gateway's URL (`https://`; `http://` only to
//! the host itself), the grant's id and secret, the key, the phone's name
//! and what it wants pushed. The daemon checks and keeps it, answering
//! [`Reply::PushGrant`](wire::Reply::PushGrant); a grant of the same id
//! replaces the earlier one, and
//! [`Request::PushRevoke`](wire::Request::PushRevoke) forgets one. Only a
//! client the network service authenticated ([`wire::ClientKind::Remote`])
//! gives or takes a grant: a window on the host, a browser tab (`tern web
//! serve` drops both requests) and a script cannot make the daemon post
//! anywhere. And a grant belongs to who gave it (the principal, how it was
//! verified and the user it acts as, [`identity::Actor`]): another client's
//! grant of the same id or revoke is refused. One client holds 4 grants and
//! the daemon 16; one more takes the place of the least recently used, the
//! client's own first, and what was still to be posted for a grant that
//! goes is dropped.
//!
//! The grants, with their secrets and keys, live in a file of their own
//! beside the state file (`<state file>.push`, the user's alone), so they
//! outlast restarts and upgrades in place; nothing of them is logged.
//!
//! What is pushed follows the panes' attention (above), every change seen
//! once where it happens:
//!
//! - A pane starts waiting on its user: every grant with `needs` is pushed
//!   `needs-you` at once, unless somebody watches.
//! - The host's own user is at the machine: they touched its keyboard or
//!   pointer within the last minute (`stencil_platform::user_idle`; macOS and
//!   Windows say) and a window of the host is attached, which tells them
//!   itself. Nothing is pushed while they stay, however long; the push goes the
//!   moment they are gone, if the pane still waits.
//! - Somebody may be watching: a client on another machine that did not say
//!   [`Request::Presence`](wire::Request::Presence) `false`, which a phone says
//!   when its app leaves the front ([`client::Client::presence`]), or, on a
//!   host that cannot tell where its user is (Linux), its window that was
//!   focused last. They may be about to answer there: the push goes 30 seconds
//!   later, or the moment they left, if the pane still waits.
//! - A pushed pane stops waiting or closes: `clear` takes its notification
//!   back, unless a newer push about the pane replaces it.
//! - A pane's program finishes or fails its turn while nobody watches: grants
//!   with `turns` are pushed `finished` or `failed`.
//!
//! A notification's id is `<grant>.pane-<pane>`, so a newer push about a
//! pane replaces the older notification on that phone. Its title is the
//! pane's label and its body what a window's system notification says of
//! the same event ([`crate::inbox::notice_body`]). The gateway, Apple and
//! Google never read either: the daemon seals them (AES-256-GCM under the
//! grant's key with a fresh nonce, bound to the grant, the id and the
//! kind), cut to the 2560 bytes a payload may take, the body first. Each
//! grant numbers its pushes (`seq`, kept across restarts), and its phone
//! drops one that is not above the last it showed.
//!
//! Posting never holds the loop: a thread posts each message
//! (`POST {gateway}/v1/grants/{grant}/notify` with the grant's secret) and
//! tells the loop how it ended. `2xx` is done. `429` (after its
//! `Retry-After`) and `5xx` are tried again, after a second doubling to a
//! minute, until the message is no longer worth delivering (an hour for a
//! wait and its `clear`, ten minutes for a turn's end); a newer message
//! about the same notification replaces one still waiting. `401`, `404`
//! and `410` mean the grant or its phone is gone: the daemon forgets the
//! grant. Anything else drops the message.
//!
//! ## Live surfaces
//!
//! A grant with [`wire::PushGrant::activity`] (level 51,
//! [`wire::ACTIVITY_LEVEL`]; [`client::Client::activities`]) also asks the
//! host to keep the phone's live surface current: an iOS Live Activity, an
//! Android Live Update, one per host. What it shows is
//! [`crate::activity::shown`] of the panes: the most urgent one decides
//! (waiting, failed, working, finished) and the others are counted. The
//! daemon posts the content state ([`crate::activity::content`]: counts and
//! times in the clear, the host's name, the pane's label and what its
//! program said sealed under the grant's key) to
//! `POST {gateway}/v1/grants/{grant}/activity`:
//!
//! - `update` whenever what is shown changes, never for time passing (the view
//!   counts by itself; it calls itself stale 180 seconds after the last state).
//!   States are numbered by the clock in milliseconds, above every earlier one
//!   and across restarts, so a view never goes back, whether the state came
//!   from the host or from the phone's own app.
//! - Nothing while the phone's app is in front: it shows the panes itself and
//!   ends the surface it ran. The moment it leaves or its connection goes, the
//!   surface is posted how the panes stand.
//! - `end` once nothing has been under way for 3 minutes, the last state
//!   staying 240 seconds; at once when no pane has anything left to show.
//! - `409 no_activity`: the gateway has no surface to post to. While the
//!   grant's phone is attached its token is on the way, so the state is posted
//!   again with the phone's next message or the next change, 5 seconds later at
//!   the latest, a few times, and no surface is started. With the phone gone a
//!   push starts one (`start`), once per stretch of work, as it does for work
//!   that begins after the host ended the surface. No second surface is started
//!   beside one a push started.
//! - No push starts a surface while the host's own user is at the machine (as
//!   above): it would light their phone up for what the host tells them itself.
//!   A surface that runs is posted as ever. The start is made once they are
//!   gone, if agents are still under way.
//! - `410`: that surface is gone for good. Nothing more is posted for the grant
//!   until the client that gave it hands it over again, which a phone does when
//!   it has a new surface; the grant itself stays, and notifications go on.
//!   Another client's attempt is refused as any of its grants is, and changes
//!   nothing of the surface.
//!
//! Everything of a surface hangs on its grant. A grant that goes (revoked,
//! put out to make room, dropped by its gateway) takes along its surface's
//! state, the states and notifications still waiting to be posted, the poll
//! for its answers and the questions it was shown; one handed over with
//! another gateway, secret or key keeps only its numbers.
//!
//! One alert per event: while a grant's surface is posted to, a pane that
//! starts waiting (held back while somebody watches, as its notification
//! is) or, for grants with `turns`, a turn that finished or
//! failed alerts with the surface's next state, and no notification is
//! pushed for it. A wait is delivered at high priority, as an `end` is;
//! every other state is silent and may wait. When that state does not reach
//! the phone (no surface, refused, the gateway out of reach for half a
//! minute), the notification the grant asks for goes after all.
//!
//! A structured approval a pane waits on travels in the sealed text as an
//! `ask`: an unguessable id the daemon mints for every new question, good
//! for 10 minutes. While a surface shows one, a thread long-polls
//! `GET {gateway}/v1/grants/{grant}/answers?wait=25`, one poll per grant,
//! stopping when none is shown. An answer is sealed by the phone under the
//! grant's key ([`crate::activity::seal_reply`]); the daemon applies it
//! only when it opens as that grant's, names the question its pane asks
//! right now and comes before the id expired, by giving the pane's program
//! the event the approval's own buttons send
//! ([`crate::attention::Prompt::events`]). Each id takes one answer;
//! anything else is dropped and logged.
//!
//! # Browser automation
//!
//! Browser pages live in the windows, not here, so a script's
//! [`Request::Browser`](wire::Request::Browser) op (JSON: `{"op": …}`,
//! scripts only; `tern browser`) is relayed to one window on this machine
//! that runs browser ops (it said
//! [`Request::Browsers`](wire::Request::Browsers) after its hello: desktop
//! windows do, those that cannot drive pages answering `unsupported`;
//! `tern web serve` tabs never get ops) as
//! [`Reply::BrowserCall`](wire::Reply::BrowserCall) under a call id of the
//! daemon's; the window's
//! [`Request::BrowserAnswer`](wire::Request::BrowserAnswer) (`{"ok": …}`
//! or `{"error": {"kind", "message"}}`, [`browser_error`]) goes back as
//! [`Reply::Browser`](wire::Reply::Browser) under the script's id. An op
//! goes to the window its `block` lives in: the one whose `open` answered
//! with it, until a `close` of it succeeds; else to the focused window of
//! the script's key, else that key's window that said hello last, else the
//! same among every key's (a JSON script always says the first window's
//! key, though its pane may show in another window or the first may be
//! closed). With no such window on this machine, the op goes to a client
//! on another machine that runs browser ops (from
//! [`wire::REMOTE_BROWSERS_LEVEL`] on; a desktop Tern attached over `tern
//! remote serve` says so while this host's pages load through it) and
//! shows the session the op belongs to, the window key of the pane its
//! `owner` names, else the script's: the one showing that pane, else the
//! focused one, else the one that said hello last; one showing another
//! session never gets it. There the window runs it on this host's blocks
//! alone, in this daemon's ids (`crate::view::automation`). Remote clients
//! never send ops: only this machine's scripts drive browsers, so a client
//! cannot drive another client's pages through this daemon. With no
//! window the op fails at once (`no_window`), and a window
//! leaving fails the ops it held (`window_closed`). The daemon never times
//! an op out: callers do. What the ops do is the window's
//! (`crate::view::automation`): `open` floats a browser picture in picture
//! over the block `owner` names (as `TERN_PANE` does) without taking focus
//! (or, with `how`, docks a focused browser block beside, below or over it,
//! refused as `unsupported` for a web page of a pane on this machine while
//! web links open in the default browser),
//! `blocks` lists every browser block of the window (the user's too), and
//! the rest drive the page of the `block` they name, any browser block.
//!
//! A program that does not link Tern (omp's `browser` tool, which finds the
//! socket in `TERN_PANE_SOCKET`) sends the same ops in JSON frames instead
//! (`json.rs`): `{"hello":{}}`, then `{"id":N,"browser":OP}` answered by
//! `{"id":N,"browser":ANSWER}`. The relay serves it as any other script,
//! and it depends on no protocol level. Its connection is a session: when
//! it closes, every block its ops named and it did not `close` or `release`
//! goes back to the user as if it had sent `release`.
//!
//! # Control relay
//!
//! `tern ctl` in a pane sends a control-protocol command line as a CLI's
//! [`Request::Control`](wire::Request::Control) (level 34); the daemon
//! relays it as [`Reply::ControlCall`](wire::Reply::ControlCall) to the
//! local window showing the CLI's window key that runs control lines (it
//! said [`Request::Controls`](wire::Request::Controls); never a remote
//! client or a `tern web serve` tab): the focused one, else the one that
//! said hello last. The window's one
//! [`Request::ControlAnswer`](wire::Request::ControlAnswer) line goes back
//! verbatim as [`Reply::Control`](wire::Reply::Control); with no such
//! window, or when it leaves, the CLI hears an `{"ok":false,"error":…}`
//! line, as it does at once for `quit`: a pane never ends the window it runs
//! in.
//!
//! # Forks
//!
//! omp's `/fork` in a pane, and an ACP chat's (`tern acp`), ask over the
//! same JSON frames (`{"id":N,"fork":{"block":TERN_PANE}}`) to go on in a
//! block of its own: the daemon splits that block in its window's
//! structure (or, for an op saying `"tab":true`, opens a tab of its own
//! right after the block's), starts the new block running the pane's chat
//! again on a fork of the session it reported (omp's `--fork FILE`, `tern acp
//! --fork AGENT:SESSION`, as a crash restore relaunches it with `--resume`; an
//! ACP chat's op may name the `"handoff"` its fork left, which the new chat
//! gets as `--handoff TOKEN`), focuses it and publishes the structure as a
//! script's split does. The
//! chat that asked keeps its session; an omp whose daemon lists no `fork`
//! in its welcome forks in place.
//!
//! # Stencil account
//!
//! A program in a pane gets an access token of the Stencil account this
//! machine's windows signed in to over the same JSON frames
//! (`{"id":N,"stencil":{}}`, answered `{"ok":{"token","expires"}}` or a
//! `signed_out` or `failed` error): omp uses it for Stencil services when
//! it has no sign-in of its own. The daemon refreshes the windows' session
//! itself (`server/stencil.rs`), so the refresh token stays in Tern and a
//! sign-out in a window ends it for the panes too.
//!
//! # Screen sharing
//!
//! The daemon shares its machine's display with any client it admits (a
//! local window, one over `tern remote serve`, a `tern web serve` tab): view
//! and control, with no setting to turn on. A Screen block opens a session
//! ([`client::Client::screen_session`]); each
//! [`Request::Screen`](wire::Request::Screen) session (at most four per
//! client) gets its own `stencil_screen` host engine whose events come back
//! as [`Reply::Screen`](wire::Reply::Screen) to that client only. The
//! engine captures nothing before the session's `Open`; `Close`, or the
//! client leaving, ends it and releases every key and button it pressed.
//! The window decodes frames on its connection's thread into the session's
//! mirror, so its UI thread only uploads the regions that changed.
//!
//! Frames flow under credit: the window acknowledges each frame it showed
//! and the host keeps at most `stencil_screen::proto::WINDOW` frames
//! unacknowledged, merging what changes meanwhile, so a slow link gets
//! fewer, newer frames instead of a queue (frame tiles are compressed
//! already: nothing compresses them again). Over the network each session
//! has a QUIC stream of its own, so frames never hold up a pane's output.
//!
//! Each host asks its own permission once: macOS for Screen Recording (to
//! capture) and Accessibility (to inject input) for the daemon's app; on
//! Wayland the desktop portal's dialog picks the display and allows remote
//! control, every session; Windows refuses input into windows of a higher
//! integrity level (UIPI: an elevated program's window stays view only);
//! X11 asks nothing. A refusal arrives as the session's `Failed` (capture)
//! or `Input` (control) event. `STENCIL_SCREEN_SOURCE=synthetic` in the
//! daemon's environment (`stencil_screen::source::force_synthetic` in
//! process) shares a deterministic test pattern instead, so tests and
//! headless goldens never capture or drive the real desktop.
//!
//! # Browsers
//!
//! `tern web serve` ([`web`]) puts both on a WebSocket: the wire protocol
//! verbatim (a browser tab is a window of the same sessions) and the
//! scripting commands as JSON requests, behind a token.
//!
//! # tmux
//!
//! A pane whose foreground job is a tmux client gets the directory of the
//! tmux pane that client shows, and the daemon watches the session it shows
//! through a control-mode client of its own (`tmux -C attach-session -f
//! ignore-size`, which never sizes the session), setting the session's user
//! option `@tern-tsp` meanwhile: programs inside read it to know a terminal
//! speaking TSP is behind tmux. A tmux pane whose output starts a TSP
//! message gets a mirror pane of the daemon's, fed that pane's raw output,
//! whose screen answers the program through `send-keys`; windows at
//! [`wire::TMUX_LEVEL`] get mirrors like panes (no structure names them,
//! the state file keeps none) and, per pane a tmux client runs in,
//! [`Reply::Tmux`](wire::Reply::Tmux): the session's windows, the client's
//! status line, and where the visible mirrored panes sit, to draw natively
//! over tmux's own drawing.
//!
//! # Identity
//!
//! Every connection has an [identity chain](identity): the daemon's own user
//! for a local window, the chain `tern remote serve` verified for one over
//! the network ([`remote`], which says it in the hello). Each pane records
//! the chain of the connection that started it and gets it in its
//! environment with its id and the daemon's socket, so `tern whoami` in a
//! pane can ask ([`Request::Whoami`](wire::Request::Whoami)). A pane a
//! remote chain starts has Tern's `pbcopy` first on its `PATH`, copying to
//! the clipboard of the machine the user sits at ([`copy`]).

#[cfg(native)]
pub mod agents;
#[cfg(native)]
pub mod cli;
pub mod client;
#[cfg(native)]
pub mod copy;
#[cfg(native)]
pub mod ctl;
pub mod git;
pub mod identity;
#[cfg(native)]
mod json;
#[cfg(desktop)]
mod keepalive;
pub(crate) mod legacy;
pub mod looks;
pub mod notebook;
pub mod omp;
#[cfg(native)]
pub mod open;
#[cfg(native)]
pub(crate) mod outbox;
#[cfg(native)]
pub(crate) mod process;
pub mod procs;
pub mod profile;
#[cfg(desktop)]
mod push;
#[cfg(native)]
mod relay;
pub mod remote;
#[cfg(unix)]
mod rescue;
#[cfg(target_os = "linux")]
mod scope;
#[cfg(native)]
pub mod script;
#[cfg(native)]
mod server;
pub mod sqlite;
#[cfg(native)]
mod state;
#[cfg(desktop)]
pub(crate) use state::{session_file, typed_resume};
pub mod sync;
#[cfg(native)]
mod tmux;
#[cfg(native)]
mod transport;
// The browser bridge serves from a desktop host; an iOS app is only a client.
#[cfg(desktop)]
pub mod web;
#[cfg(wasm)]
pub mod websocket;
#[cfg(native)]
mod whoami;
pub mod wire;

use std::path::PathBuf;
#[cfg(native)]
use std::process::ExitCode;

#[cfg(all(test, unix, hosts))]
pub(crate) use server::carly_for_tests;
/// Runs a session daemon on `socket` in this process until it idles out
/// (`tern daemon`, and in-process stand-ins for hosts in goldens and
/// tests); returns at once when another daemon holds the socket's lock.
#[cfg(native)]
pub use server::serve;
#[cfg(desktop)]
pub use state::omp_note;
#[cfg(native)]
pub use state::{handoff_token, own_acp, read_state, state_dir, window_journals};
#[cfg(native)]
use state::{held_marker, is_held};
use stencil_os::user::Env;
use stencil_platform::Agent;
#[cfg(native)]
pub use whoami::main as whoami;

/// Environment variable naming the daemon's socket (tests, several
/// daemons side by side).
pub const SOCKET_ENV: &str = "TERN_DAEMON_SOCKET";

/// The quick terminal's window key.
///
/// The quick terminal (toggled by a global key, [`wire::Show::Quick`]) is a
/// window like any other to the daemon, which keeps its sessions while it is
/// hidden or closed and gives them back when it opens again, but never
/// reopens it as a window or lists it as kept ([`wire::Summary::kept`],
/// [`wire::QUICK_LEVEL`]).
pub const QUICK_WINDOW: &str = "quick";

/// The daemon as Tern's launch agent (`so.stencil.tern.daemon`).
///
/// `tern daemon` on the default socket, which launchd starts on macOS when
/// a window or command finds none running
/// ([`stencil_platform::start_agent`]). Tern's bundle metadata
/// (`view::world::BUNDLE`) bundles it. It runs as Tern.app, so the programs
/// in its panes hold Tern's privacy permissions (Local Network, Full Disk
/// Access), and must never use `AppKit`: a process that does checks in with
/// Launch Services as Tern, and opening Tern then activates it instead of
/// opening a window. Its menu bar icon runs from Tern's helper app `Tern
/// Tray` instead ([`stencil_platform::helper_program`]).
pub const AGENT: Agent = Agent::new("daemon", &["daemon"]);

/// What the system runs at login while Settings › Sessions › Start at login
/// is on.
///
/// [`stencil_platform::register_login_agent`] registers it: launch agent
/// `so.stencil.tern.login` on macOS, an autostart entry on Linux, a `Run`
/// value on Windows. `tern daemon --login` starts the daemon the way a
/// window does (on macOS as [`AGENT`]) unless one answers, then exits: the
/// daemon restores what it kept with no window open, and an omp cut off
/// mid-turn goes on
/// ([Crash recovery](self#crash-recovery)). Tern's bundle metadata
/// (`view::world::BUNDLE`) bundles it.
pub const LOGIN: Agent = Agent::login("login", &["daemon", "--login"]);

/// Where the daemon listens.
///
/// `$TERN_DAEMON_SOCKET`, else `daemon.sock` in `$XDG_RUNTIME_DIR/tern` when
/// set, else in the settings directory. On Windows the pipe
/// `\\.\pipe\tern-%USERNAME%`, and `…-admin` for an elevated process (Run as
/// administrator), whose daemon's programs run elevated too and which keeps
/// its state apart (`tern-%USERNAME%-admin.state`); the two never attach to
/// each other's daemon.
pub fn socket_path() -> Option<PathBuf> {
	let env = Env::current();
	let path = socket_path_in(env)?;
	#[cfg(windows)]
	if env.path(SOCKET_ENV).is_none() && transport::sid::elevated() {
		let mut name = path.into_os_string();
		name.push("-admin");
		return Some(PathBuf::from(name));
	}
	Some(path)
}

/// [`socket_path`] for `env`: the network service finds a user's daemon
/// from that user's login environment.
pub fn socket_path_in(env: Env<'_>) -> Option<PathBuf> {
	if let Some(path) = env.path(SOCKET_ENV) {
		return Some(path);
	}
	if cfg!(windows) {
		let user = env.var("USERNAME")?;
		return Some(PathBuf::from(format!(r"\\.\pipe\tern-{}", user.display())));
	}
	let dir = env
		.runtime_dir("Tern")
		.or_else(|| crate::settings::config_dir_in(env))?;
	Some(dir.join("daemon.sock"))
}

/// Marks this machine's sessions held ([module docs](self#tray)).
///
/// Its user stopped the daemon on [`socket_path`], and only they start it
/// again. The daemon writes its own marker before it accepts a
/// [`Request::Shutdown`](wire::Request::Shutdown); this is the same file
/// for whoever stops that daemon another way.
///
/// # Errors
/// When there is no state directory or the marker cannot be written.
#[cfg(native)]
pub fn hold() -> std::io::Result<()> {
	let marker = socket_path()
		.and_then(|socket| held_marker(&socket))
		.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no state directory"))?;
	state::hold(&marker)
}

/// Whether this machine's sessions are held ([`hold`]): nothing but a
/// person opening Tern, `tern daemon` or the login agent starts the daemon
/// on [`socket_path`] then.
#[cfg(native)]
pub fn held() -> bool {
	socket_path().is_some_and(|socket| held_on(&socket))
}

/// [`held`] for the daemon on `socket`.
#[cfg(native)]
pub(crate) fn held_on(socket: &std::path::Path) -> bool {
	held_marker(socket).is_some_and(|marker| is_held(&marker))
}

/// Ends [`held`]: a daemon starting to serve on [`socket_path`] does it for
/// its own marker; this is the same file for whoever knows the user is
/// back.
#[cfg(native)]
pub fn release() {
	if let Some(marker) = socket_path().and_then(|socket| held_marker(&socket)) {
		state::release(&marker);
	}
}

/// What a client on another machine hears, while the sessions of the
/// daemon on `socket` at `host` are held, instead of a daemon started for
/// it; `None` when they are not, and one may start.
#[cfg(desktop)]
pub(crate) fn held_refusal(socket: &std::path::Path, host: &str) -> Option<String> {
	held_on(socket).then(|| {
		format!("Sessions on {host} were stopped there. Open Tern on it to start them again.")
	})
}

/// A browser automation error answer ([module docs](self#browser-automation)):
/// `{"error": {"kind": kind, "message": message}}`, `kind` one of
/// `invalid`, `not_found`, `no_window`, `window_closed`, `unsupported`,
/// `js` and `failed`.
pub fn browser_error(kind: &str, message: &str) -> String {
	serde_json::json!({ "error": { "kind": kind, "message": message } }).to_string()
}

/// A socket for a daemon of its own (an in-process stand-in, a test).
///
/// Named after the private directory `dir`: `daemon.sock` in it on Unix,
/// on Windows (where pipes live apart from the filesystem) a pipe named
/// after `dir`'s whole path, its separators dashes.
pub fn private_socket(dir: &std::path::Path) -> PathBuf {
	if cfg!(windows) {
		let name: String = dir
			.to_string_lossy()
			.chars()
			.map(|c| {
				if matches!(c, '\\' | '/' | ':') {
					'-'
				} else {
					c
				}
			})
			.collect();
		return PathBuf::from(format!(r"\\.\pipe\tern-{name}"));
	}
	dir.join("daemon.sock")
}

/// `tern daemon [--socket PATH] [--handoff PATH] [--login]`: serves until
/// nothing needs it. `tern daemon stop [--socket PATH]` stops the one
/// serving there for its user instead ([`cli::stop`]).
///
/// `--handoff` names what the image before an upgrade in place left this
/// one (the daemon passes it to itself); `--login` (what [`LOGIN`] runs)
/// starts the daemon on the socket unless one answers there, and exits.
/// The daemon exits when no window is attached and no
/// program runs, when a window asks it to stop, or (on Unix) on
/// SIGTERM, SIGHUP or SIGINT, which exit with 128 plus the signal after the
/// state is written.
#[cfg(native)]
pub fn main() -> ExitCode {
	let mut args = std::env::args().skip(2);
	let mut socket = None;
	let mut handoff = None;
	let mut login = false;
	let mut stop = false;
	while let Some(arg) = args.next() {
		match arg.as_str() {
			"--socket" => socket = args.next().map(PathBuf::from),
			"--handoff" => handoff = args.next().map(PathBuf::from),
			"--login" => login = true,
			"stop" => stop = true,
			other => {
				stencil_trace::errln!(
					"{}",
					stencil_i18n::tr!(
						"daemon.mod.unknown_argument_usage_socket_path_login",
						other = stencil_i18n::Arg::display(&other),
					)
				);
				return ExitCode::from(2);
			},
		}
	}
	let Some(socket) = socket.or_else(socket_path) else {
		stencil_trace::errln!("{}", stencil_i18n::tr!("daemon.mod.no_directory_socket"));
		return ExitCode::FAILURE;
	};
	if stop {
		return cli::stop(&socket);
	}
	if login {
		return start_at_login(&socket);
	}
	// launchd starts the launch agent in `/`; whatever started it, the
	// daemon's helpers inherit the home directory.
	if let Err(error) = std::env::set_current_dir(crate::session::home_dir()) {
		tracing::warn!(error = %error, "cannot work from the home directory");
	}
	// Typed keys and the output they bring wait on the daemon's threads:
	// they run in the class they ask for even when a window, not launchd,
	// started the daemon, instead of with every compiler.
	stencil_thread::set(stencil_thread::Qos::User);
	stencil_thread::uncap();
	// The Stencil account the panes' programs get tokens of (`stencil` op)
	// is the one the windows keep.
	#[cfg(desktop)]
	stencil_secrets::use_window_store();
	match server::serve_process(&socket, handoff.as_deref()) {
		Ok(None) => ExitCode::SUCCESS,
		Ok(Some(signal)) => ExitCode::from(u8::try_from(128 + signal).unwrap_or(u8::MAX)),
		Err(error) => {
			tracing::error!(path = %socket.display(), error = %error, "daemon failed");
			ExitCode::FAILURE
		},
	}
}

/// `tern daemon --login`: starts this executable's daemon on `socket`
/// detached ([`client::start_daemon`]) unless one answers there already.
///
/// Fails when the executable is unknown or the daemon's process cannot
/// start.
#[cfg(native)]
fn start_at_login(socket: &std::path::Path) -> ExitCode {
	#[cfg(all(desktop, target_os = "linux"))]
	remote::start_at_login();
	if transport::connect(socket).is_ok() {
		tracing::info!(path = %socket.display(), "session daemon already running at login");
		return ExitCode::SUCCESS;
	}
	let started = std::env::current_exe().and_then(|exe| client::start_daemon(&exe, socket));
	match started {
		Ok(()) => {
			tracing::info!(path = %socket.display(), "session daemon started at login");
			ExitCode::SUCCESS
		},
		Err(error) => {
			tracing::error!(path = %socket.display(), error = %error, "cannot start the session daemon at login");
			ExitCode::FAILURE
		},
	}
}
