//! The session daemon end to end: a real `tern daemon` on a temporary
//! socket keeps a program running while no window is attached, and a window
//! attaching again gets its screen, its scrollback and its live output; a
//! daemon killed hard comes back from its state file. Scripts ask
//! it what runs, read screens, type keys, follow events and wait for programs.
//! A window mirrors the daemon's (synthetic) display and drives it. An omp
//! forks itself into a block beside its own, or into a tab of its own.
#![cfg(unix)]

use std::{
	os::unix::fs::PermissionsExt as _,
	path::{Path, PathBuf},
	process::{Child, Command},
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	thread,
	time::{Duration, Instant},
};

use bytes::Bytes;
use json_script::JsonScript;
use serde_json::json;
use stencil_os::process::{Signal, signal};
use stencil_screen::{
	Button, Buttons, FailureKind, Mods as ScreenMods,
	proto::{Event as ScreenEvent, Open, Request as ScreenRequest},
};
use stencil_term::{CaptureFormat, Config, ProgressState, SurfaceEnv, Terminal};
use tern::{
	daemon::{
		client::{Attach, Client, ConnectError, ScreenSession, Update, Welcome},
		script::{Launch, Script},
		wire::{self, ClientKind, Event, Events, Handover, Spawn, Until},
	},
	layout::{Axis, Node},
};

use crate::{checkout, json_script};

/// A daemon on its own socket. Dropped, it is killed, and every other
/// daemon on its socket is ended with it ([`clear_socket`]).
struct Daemon {
	/// The process.
	child:  Child,
	/// Its socket.
	socket: PathBuf,
}

impl Daemon {
	/// Where it keeps its state.
	fn state(&self) -> PathBuf {
		state_of(&self.socket)
	}

	/// Kills it hard (SIGKILL, as a crash) and starts another on the same
	/// socket.
	fn crash_and_restart(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		self.child = start(&self.socket, &[]);
	}
}

impl Drop for Daemon {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		clear_socket(&self.socket);
	}
}

/// Ends every `tern daemon` process on `socket`, then removes the socket
/// and its state file. A successor or a replacement another process started
/// is no child of the test, and one stuck before it claimed the socket
/// outlives the socket's removal, which ends only a daemon serving it.
pub fn clear_socket(socket: &Path) {
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut daemons = daemons_on(socket);
	for &pid in &daemons {
		let _ = signal(pid, Signal::Terminate);
	}
	while !daemons.is_empty() {
		if Instant::now() >= deadline {
			for pid in daemons {
				let _ = signal(pid, Signal::Kill);
			}
			break;
		}
		thread::sleep(Duration::from_millis(20));
		daemons = daemons_on(socket);
	}
	let _ = std::fs::remove_file(socket);
	let _ = std::fs::remove_file(state_of(socket));
}

/// The `tern daemon` processes started on `socket`, by their command line
/// (`ps`): whichever process started them, serving it or not.
fn daemons_on(socket: &Path) -> Vec<u32> {
	let tail = format!(" daemon --socket {}", socket.display());
	let ps = Command::new("ps")
		.args(["-A", "-ww", "-o", "pid=,command="])
		.output()
		.expect("ps lists the processes");
	String::from_utf8_lossy(&ps.stdout)
		.lines()
		.filter_map(|line| {
			let (pid, command) = line.trim_start().split_once(' ')?;
			if !command.trim_end().ends_with(&tail) {
				return None;
			}
			pid.parse().ok()
		})
		.collect()
}

/// Starts `tern daemon` on a fresh socket.
fn daemon(name: &str) -> Daemon {
	daemon_with(name, &[])
}

/// Starts `tern daemon` on a fresh socket with `env` set.
fn daemon_with(name: &str, env: &[(&str, &str)]) -> Daemon {
	let socket = std::env::temp_dir().join(format!("tern-{name}-{}.sock", std::process::id()));
	let _ = std::fs::remove_file(&socket);
	// A state file left by an earlier run would be restored.
	let _ = std::fs::remove_file(state_of(&socket));
	Daemon { child: start(&socket, env), socket }
}

/// The state file of the daemon on `socket` (beside it, as the socket is
/// not the user's own).
fn state_of(socket: &Path) -> PathBuf {
	socket.with_added_extension("state")
}

/// Starts `tern daemon` on `socket` with `env` set.
fn start(socket: &Path, env: &[(&str, &str)]) -> Child {
	Command::new(checkout::tern())
		.args(["daemon", "--socket"])
		.arg(socket)
		.envs(env.iter().copied())
		.spawn()
		.expect("the daemon starts")
}

/// Waits for pane `pane`'s scrollback to arrive.
fn history(client: &Client, pane: u64) -> Bytes {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		if let Some(bytes) = client.updates().into_iter().find_map(|u| match u {
			Update::History { pane: p, bytes, .. } if p == pane => Some(bytes),
			_ => None,
		}) {
			return bytes;
		}
		assert!(Instant::now() < deadline, "no scrollback arrived");
		thread::sleep(Duration::from_millis(20));
	}
}

/// Pane `pane`'s terminal from the screen the daemon sends `client`,
/// waiting for it (a window pulls each screen after its welcome).
fn screen(client: &Client, pane: u64) -> Terminal {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		if let Some(term) = client.take_terminal(pane, Config::default()) {
			return term;
		}
		assert!(Instant::now() < deadline, "no screen of pane {pane} arrived");
		thread::sleep(Duration::from_millis(20));
	}
}

/// Waits until the daemon told `client` it runs no pane `pane` for it.
fn runs_none(client: &Client, pane: u64) {
	let deadline = Instant::now() + Duration::from_secs(10);
	while client.screen_due(pane) {
		assert!(Instant::now() < deadline, "pane {pane} still runs for the window");
		thread::sleep(Duration::from_millis(20));
	}
}

/// Connects a window, waiting for the daemon to listen; it takes the
/// screens of the panes it finds in the daemon's order, as a window does.
fn connect(socket: &Path) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_to(socket) {
			Ok(attached) => {
				attached.0.prioritize(&[], 0);
				return attached;
			},
			Err(error) if Instant::now() >= deadline => {
				panic!("no daemon on {}: {error}", socket.display())
			},
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

/// Connects as a script, waiting for the daemon to listen.
fn connect_cli(socket: &Path) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_as(socket, ClientKind::Cli, "") {
			Ok(attached) => return attached,
			Err(error) if Instant::now() >= deadline => {
				panic!("no daemon on {}: {error}", socket.display())
			},
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

/// Connects a window of key `window`, taking it as `attach` says, waiting
/// for the daemon to listen; it takes the screens of the panes it finds,
/// as [`connect`]'s does.
fn connect_window(socket: &Path, window: &str, attach: Attach) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_window(socket, window, attach) {
			Ok(attached) => {
				attached.0.prioritize(&[], 0);
				return attached;
			},
			Err(error) if Instant::now() >= deadline => {
				panic!("no daemon on {}: {error}", socket.display())
			},
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

/// Pane `pane` running `program args…` in the temporary directory, 40×10.
fn pane(pane: u64, program: &str, args: &[&str]) -> Spawn {
	Spawn {
		pane,
		cwd: std::env::temp_dir().to_string_lossy().into_owned(),
		program: program.to_owned(),
		args: args.iter().map(|a| (*a).to_owned()).collect(),
		cols: 40,
		rows: 10,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	}
}

/// A screen session's mirror as a front end keeps it: one RGBA image.
#[derive(Default)]
struct Image {
	/// Frame width and height.
	size: [u32; 2],
	/// Premultiplied RGBA rows.
	rgba: Vec<u8>,
}

impl Image {
	/// Takes what changed in `session`'s mirror; the newest frame it
	/// includes, if anything changed.
	fn update(&mut self, session: &ScreenSession) -> Option<u64> {
		session.mirror().drain(|size, region| {
			let width = size[0] as usize * 4;
			if size != self.size {
				self.size = size;
				self.rgba = vec![0; width * size[1] as usize];
			}
			let row = region.rect.width as usize * 4;
			for y in 0..region.rect.height as usize {
				let to = (region.rect.y as usize + y) * width + region.rect.x as usize * 4;
				let from = y * region.stride;
				self.rgba[to..to + row].copy_from_slice(&region.pixels[from..from + row]);
			}
		})
	}
}

/// Every event `session` received so far, besides `seen`, until one
/// satisfies `want`.
fn screen_event(
	session: &ScreenSession,
	seen: &mut Vec<ScreenEvent>,
	what: &str,
	want: impl Fn(&ScreenEvent) -> bool,
) -> ScreenEvent {
	eventually(what, || {
		while let Some(event) = session.try_recv() {
			seen.push(event);
		}
		seen.iter().find(|e| want(e)).cloned()
	})
}

/// Asks `probe` until it has an answer.
fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		if let Some(found) = probe() {
			return found;
		}
		assert!(Instant::now() < deadline, "waited for {what}");
		thread::sleep(Duration::from_millis(20));
	}
}

#[test]
fn a_read_only_client_gets_bounded_thumbnail_pngs_not_source_media() {
	use stencil_av::thumbnail::MAX_SIDE;
	use stencil_color::Rgba8;
	use stencil_image::{Format, Limits};
	use tern::{
		files::{
			client::{FileEvent, Files},
			wire::Error,
		},
		session::{file::FileRef, hosts::LOCAL},
	};

	let d = daemon("thumbnail");
	let (client, _) = connect_cli(&d.socket);
	let mut files = Files::new();
	files.connect(LOCAL, &client);
	let mut fetch = |path: &Path| -> Result<Vec<u8>, Error> {
		let ticket = files.thumbnail(&FileRef::local(path));
		let mut png = Vec::new();
		eventually("thumbnail response", || {
			for event in files.poll() {
				match event {
					FileEvent::Bytes { ticket: id, offset, bytes, size, last } if id == ticket => {
						assert_eq!(offset, png.len() as u64);
						png.extend_from_slice(&bytes);
						if last {
							assert_eq!(size, png.len() as u64);
							return Some(Ok(std::mem::take(&mut png)));
						}
					},
					FileEvent::Failed { ticket: id, error } if id == ticket => return Some(Err(error)),
					_ => {},
				}
			}
			None
		})
	};

	let dir = tempfile::tempdir().unwrap();
	let mut check_green = |path: &Path| {
		let png = fetch(path).unwrap();
		assert_eq!(Format::sniff(&png), Some(Format::Png));
		let limits = Limits { side: MAX_SIDE, pixels: u64::from(MAX_SIDE).pow(2) };
		let bitmap = stencil_image::decode(Format::Png, &png, limits).expect("bounded PNG");
		let center = (bitmap.height / 2 * bitmap.width + bitmap.width / 2) as usize;
		let [r, g, b, a] = bitmap.pixels[center].0;
		assert!(a > 220 && g > r.max(b).saturating_add(100), "{path:?}: center {r},{g},{b},{a}");
	};
	let bmp = dir.path().join("wide.bmp");
	let width = MAX_SIDE * 2;
	let green = vec![Rgba8::new(30, 220, 60, 255); (width * 96) as usize];
	stencil_image::encode_bmp(width, 96, &green, std::fs::File::create(&bmp).unwrap()).unwrap();
	check_green(&bmp);

	if Command::new("ffmpeg")
		.arg("-version")
		.output()
		.is_ok_and(|o| o.status.success())
	{
		let movie = dir.path().join("clip.mp4");
		let made = Command::new("ffmpeg")
			.args([
				"-hide_banner",
				"-loglevel",
				"error",
				"-f",
				"lavfi",
				"-i",
				"color=c=0x22CC44:s=64x64:d=0.5:r=15",
				"-c:v",
				"libx264",
				"-pix_fmt",
				"yuv420p",
			])
			.arg(&movie)
			.output()
			.unwrap();
		assert!(made.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&made.stderr));
		check_green(&movie);
	}

	let text = dir.path().join("not-media.txt");
	std::fs::write(&text, b"this is not a picture").unwrap();
	assert!(fetch(&text).is_err());
	assert!(fetch(&dir.path().join("absent.mp4")).is_err());
}

/// Pane `pane`'s screen as the daemon has it, as text, once it satisfies
/// `done`.
fn capture_until(client: &Client, pane: u64, what: &str, done: impl Fn(&str) -> bool) -> String {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let text = client
			.capture(pane, CaptureFormat::Text, stencil_term::Capture::default())
			.expect("a capture");
		if done(&text) {
			return text;
		}
		assert!(Instant::now() < deadline, "waited for {what}; the screen reads:\n{text}");
		thread::sleep(Duration::from_millis(20));
	}
}

/// Pumps `term` until its text satisfies `done`.
fn wait_for(term: &mut Terminal, what: &str, done: impl Fn(&str) -> bool) -> String {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		term.pump();
		let text = term.screen().scrollback_text();
		if done(&text) {
			return text;
		}
		assert!(Instant::now() < deadline, "waited for {what}; the screen reads:\n{text}");
		thread::sleep(Duration::from_millis(20));
	}
}

/// The highest `tick N` in `text`.
fn last_tick(text: &str) -> u32 {
	text
		.lines()
		.filter_map(|l| l.trim().strip_prefix("tick "))
		.filter_map(|n| n.trim().parse().ok())
		.max()
		.unwrap_or(0)
}

/// The descriptors process `pid` holds above the standard three.
#[cfg(target_os = "macos")]
pub fn descriptors_above_stdio(pid: u32) -> Vec<i32> {
	let entry = std::mem::size_of::<libc::proc_fdinfo>();
	let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(256);
	let room = libc::c_int::try_from(256 * entry).expect("room");
	// SAFETY: `fds` has room for `room` bytes, which `proc_pidinfo` fills at
	// most.
	let filled = unsafe {
		libc::proc_pidinfo(
			libc::c_int::try_from(pid).expect("a pid"),
			libc::PROC_PIDLISTFDS,
			0,
			fds.as_mut_ptr().cast(),
			room,
		)
	};
	// SAFETY: `proc_pidinfo` wrote `filled` bytes of whole entries.
	unsafe { fds.set_len(usize::try_from(filled).unwrap_or(0) / entry) };
	fds.iter().map(|f| f.proc_fd).filter(|&fd| fd > 2).collect()
}

/// A daemon handing itself on to a new daemon process of the build keeps
/// every program running: the socket answers from the new one, and the
/// counter goes on in the same process, its screen and scrollback with it.
/// The old process exits, on macOS once the program it started ended: it
/// stays its parent, holding nothing, so the program keeps the permissions
/// macOS privacy gave Tern.
#[test]
fn a_daemon_handing_itself_on_to_a_new_process_keeps_its_programs_running() {
	let mut d = daemon("hand-on");
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let counter = "echo \"pid $$\"; i=0; while :; do i=$((i+1)); echo \"tick $i\"; sleep 0.02; done";
	let mut term = client.spawn(pane(id, "/bin/sh", &["-c", counter]), Config::default());
	let text = wait_for(&mut term, "the counter", |t| last_tick(t) >= 10);
	let program: u32 = text
		.lines()
		.find_map(|l| l.trim().strip_prefix("pid "))
		.and_then(|pid| pid.trim().parse().ok())
		.expect("the program's pid");
	client.publish(String::from("{\"layout\":1}"));
	client
		.upgrade(&checkout::tern(), Handover::Successor)
		.expect("the daemon hands itself on");
	#[cfg(not(target_os = "macos"))]
	{
		let old = d.child.wait().expect("the old daemon's end");
		assert!(old.success(), "the old daemon exits once handed on: {old:?}");
	}
	#[cfg(target_os = "macos")]
	{
		let old = d.child.id();
		eventually("the old daemon letting go of everything", || {
			descriptors_above_stdio(old).is_empty().then_some(())
		});
		assert!(d.child.try_wait().expect("the old daemon").is_none(), "it reaps");
		let parent = stencil_os::process::bsd_info(program).map(|info| info.pbi_ppid);
		assert_eq!(parent, Some(old), "the program it started is still its child");
	}

	let (client, welcome) = connect(&d.socket);
	assert_eq!(welcome.layout.as_deref(), Some("{\"layout\":1}"), "the structure goes along");
	let mut term = screen(&client, id);
	term
		.screen_mut()
		.restore_history(&history(&client, id))
		.expect("a scrollback snapshot");
	let text = term.screen().scrollback_text();
	assert!(text.contains(&format!("pid {program}\n")), "the same program's screen:\n{text}");
	let now = last_tick(&text);
	wait_for(&mut term, "the counter going on", |t| last_tick(t) > now + 10);
	assert!(stencil_os::process::alive(program), "the program was not restarted");

	#[cfg(target_os = "macos")]
	{
		signal(program, Signal::Kill).expect("ends the program");
		eventually("the new daemon telling the program ended", || {
			let inspect = client.inspect().ok()?;
			inspect
				.panes
				.iter()
				.find(|p| p.pane == id)
				.is_none_or(|p| p.exited.is_some())
				.then_some(())
		});
		let old = eventually("the old daemon's end", || d.child.try_wait().expect("the old daemon"));
		assert!(old.success(), "the old daemon exits once its program ended: {old:?}");
		assert!(!stencil_os::process::alive(program), "the old daemon reaped it: no zombie");
	}
}

/// Queries the peer process id serving `socket` via `LOCAL_PEERPID`.
#[cfg(target_os = "macos")]
fn socket_peer_pid(socket: &Path) -> Option<u32> {
	use std::os::{fd::AsRawFd as _, unix::net::UnixStream};

	let stream = UnixStream::connect(socket).ok()?;
	let mut pid: libc::pid_t = 0;
	let mut len = libc::socklen_t::try_from(size_of::<libc::pid_t>()).ok()?;
	// SAFETY: `stream` is a live connected Unix socket and `pid` has `len`
	// writable bytes for `LOCAL_PEERPID`.
	let ok = unsafe {
		libc::getsockopt(
			stream.as_raw_fd(),
			libc::SOL_LOCAL,
			libc::LOCAL_PEERPID,
			(&raw mut pid).cast(),
			&raw mut len,
		)
	};
	(ok == 0 && pid > 0)
		.then(|| u32::try_from(pid).ok())
		.flatten()
}

/// When a handed-on successor crashes while the old macOS reaper is still
/// holding its handed-on programs, sending `SIGUSR1` to the reaper spawns a
/// replacement daemon that serves the socket and restores saved panes while the
/// reaper continues reaping until its programs end.
#[cfg(target_os = "macos")]
#[test]
fn a_reaper_spawns_a_replacement_daemon_on_sigusr1() {
	let mut d = daemon("reaper-spawns");
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let mut term = client.spawn(
		pane(id, "/bin/sh", &["-c", "trap '' HUP; echo \"pid $$\"; exec sleep 60"]),
		Config::default(),
	);
	let text = wait_for(&mut term, "the program's pid", |t| t.contains("pid "));
	let program: u32 = text
		.lines()
		.find_map(|l| l.trim().strip_prefix("pid "))
		.and_then(|pid| pid.trim().parse().ok())
		.expect("the program's pid");
	client
		.upgrade(&checkout::tern(), Handover::Successor)
		.expect("the daemon hands itself on");
	let old = d.child.id();
	let spawn_mark = d.socket.with_added_extension(format!("reaper-spawn.{old}"));
	eventually("reaper drops descriptors and writes spawn mark", || {
		(descriptors_above_stdio(old).is_empty() && spawn_mark.is_file()).then_some(())
	});
	let successor =
		eventually("successor daemon pid", || socket_peer_pid(&d.socket).filter(|&p| p != old));
	drop(term);
	drop(client);

	// Simulate the successor crashing while the old reaper is still reaping.
	signal(successor, Signal::Kill).expect("kill successor");
	eventually("successor gone", || (!stencil_os::process::alive(successor)).then_some(()));
	assert!(d.child.try_wait().expect("reaper").is_none(), "reaper stays alive");

	// SAFETY: `old` is our live reaper process with a `SIGUSR1` handler.
	assert_eq!(unsafe { libc::kill(libc::pid_t::try_from(old).expect("pid"), libc::SIGUSR1) }, 0);
	let (replacement, _) = connect(&d.socket);
	let new_pid = eventually("replacement daemon pid", || {
		socket_peer_pid(&d.socket).filter(|&p| p != old && p != successor)
	});
	assert_ne!(new_pid, old);
	assert_ne!(new_pid, successor);
	drop(replacement);

	// Ending the reaped program lets the reaper exit and clean up both marks.
	signal(program, Signal::Kill).expect("end program");
	let status = eventually("reaper exits", || d.child.try_wait().expect("reaper"));
	assert!(status.success(), "reaper exited cleanly: {status:?}");
	assert!(!spawn_mark.exists(), "spawn mark cleaned up on reaper exit");
	assert!(
		!d.socket
			.with_added_extension(format!("reaper.{old}"))
			.exists()
	);
}

/// A daemon handing itself on with no program running exits at once.
#[test]
fn a_daemon_handing_itself_on_with_no_programs_exits_at_once() {
	let mut d = daemon("hand-on-idle");
	let (client, _) = connect(&d.socket);
	client
		.upgrade(&checkout::tern(), Handover::Successor)
		.expect("the daemon hands itself on");
	let old = d.child.wait().expect("the old daemon's end");
	assert!(old.success(), "the old daemon exits once handed on: {old:?}");
	connect(&d.socket);
}

#[test]
fn a_window_attaching_mid_work_sees_the_progress_reported_before_it_came() {
	let mut d = daemon("progress");
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	// As omp reports a turn: once, as it starts.
	let script = "printf '\\033]9;4;3\\007working\\n'; exec cat";
	let mut term = client.spawn(pane(id, "/bin/sh", &["-c", script]), Config::default());
	wait_for(&mut term, "the report", |t| t.contains("working"));
	client.publish(String::from("{\"layout\":1}"));
	let state = d.state();
	eventually("the state file", || state.exists().then_some(()));
	client.detach();
	drop(term);

	let (client, _) = connect(&d.socket);
	let term = screen(&client, id);
	assert_eq!(term.screen().progress(), Some((ProgressState::Indeterminate, 0)));
	client.detach();
	drop(term);

	// A restored daemon runs a fresh program there, which reported nothing.
	d.crash_and_restart();
	let (client, _) = connect(&d.socket);
	let term = screen(&client, id);
	assert_eq!(term.screen().progress(), None);
}

#[test]
fn a_daemon_killed_hard_comes_back_with_the_structure_screen_and_scrollback() {
	let mut d = daemon("crash");
	let (client, welcome) = connect(&d.socket);
	let pane = welcome.ids + 1;
	let spawn = Spawn {
		pane,
		cwd: std::env::temp_dir().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: vec![
			String::from("-c"),
			String::from(
				"i=0; while [ $i -lt 40 ]; do i=$((i+1)); echo \"old $i\"; done; echo before-crash; \
				 exec cat",
			),
		],
		cols: 40,
		rows: 10,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	let mut term = client.spawn(spawn, Config::default());
	wait_for(&mut term, "the output", |t| t.contains("before-crash"));
	let layout = String::from("{\"layout\":\"saved\"}");
	client.publish(layout.clone());
	// The structure is saved at once, for this user's eyes only.
	let state = d.state();
	let deadline = Instant::now() + Duration::from_secs(10);
	while !state.exists() {
		assert!(Instant::now() < deadline, "no state file at {}", state.display());
		thread::sleep(Duration::from_millis(20));
	}
	let mode = std::fs::metadata(&state)
		.expect("stat")
		.permissions()
		.mode()
		& 0o777;
	assert_eq!(mode, 0o600, "the state file is private");
	drop(term);
	d.crash_and_restart();

	let (client, welcome) = connect(&d.socket);
	assert_eq!(welcome.layout, Some(layout), "the saved structure is offered");
	assert!(welcome.ids > pane, "a new id block past the saved panes");
	let mut term = screen(&client, pane);
	term
		.screen_mut()
		.restore_history(&history(&client, pane))
		.expect("a scrollback snapshot");
	let text = term.screen().scrollback_text();
	assert!(
		text.contains("old 1\n") && text.contains("old 40\n") && text.contains("before-crash"),
		"the old scrollback and screen come back as scrollback:\n{text}"
	);
	// A fresh shell runs under it.
	term.write(b"echo restored-$((6*7))\r");
	wait_for(&mut term, "the fresh shell", |t| t.contains("restored-42"));
}

#[test]
fn tern_ls_lists_the_blocks_a_session_parks_file_blocks_too_and_not_as_detached() {
	use tern::{
		daemon::open::{Place, Target},
		session::Session,
		settings::Settings,
	};

	let d = daemon_with("ls-parked", &[("SHELL", "/bin/sh")]);
	let mut window = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
	let (client, welcome) = connect(&d.socket);
	window.attach(client, welcome);
	let mut script = Script::connect_in(&d.socket, "").expect("a script");
	let work = script
		.new_session("work", &Launch::default())
		.expect("a session");
	// A running program, named by its command, that the window parks.
	let sleeper = Launch { command: Some(String::from("sleep 600")), ..Launch::default() };
	let shell = script
		.split(work.block, Axis::Row, &sleeper)
		.expect("a split")
		.block;
	// A pane the daemon runs in no tab and no deck stays detached.
	let (cli, cli_welcome) = connect_cli(&d.socket);
	let loose = cli_welcome.ids + 1;
	cli.start(pane(loose, "", &[]));
	let dir = tempfile::tempdir().expect("a directory");
	let path = dir.path().join("parked.txt");
	std::fs::write(&path, "parked\n").expect("a file");
	let path = path.display().to_string();
	let target = Target { path: path.clone(), line: None, col: None };
	let file = script
		.open(&[target], Place::Right, Some(work.block))
		.expect("opens")[0];
	// The window parks the shell, then the file, as its Park pane does.
	eventually("the window holding both blocks", || {
		let _ = window.poll();
		(window.tab_of(shell).is_some() && window.tab_of(file).is_some()).then_some(())
	});
	assert!(window.park_pane(shell) && window.park_pane(file), "both park");
	let tree = eventually("the parked blocks in the tree", || {
		let _ = window.poll();
		window.publish();
		script.reload().ok()?;
		let tree = script.tree();
		let parked = tree
			.sessions
			.iter()
			.any(|s| s.name == "work" && s.parked.len() == 2);
		(parked && tree.detached.iter().any(|b| b.id == loose)).then_some(tree)
	});
	let session = tree
		.sessions
		.iter()
		.find(|s| s.name == "work")
		.expect("work");
	let parked: Vec<u64> = session.parked.iter().map(|b| b.id).collect();
	assert_eq!(parked, [shell, file], "in deck order");
	assert_eq!(session.parked[1].file.as_deref(), Some(path.as_str()), "the file block is listed");
	let shown: Vec<u64> = session
		.tabs
		.iter()
		.flat_map(|t| t.blocks.iter().map(|b| b.id))
		.collect();
	assert_eq!(shown, [work.block]);
	let detached: Vec<u64> = tree.detached.iter().map(|b| b.id).collect();
	assert_eq!(detached, [loose], "parked blocks aren't detached");
	// Parked blocks resolve like any other: a running one by its name,
	// a file block by its id.
	assert_eq!(script.resolve("sleep").expect("the parked program"), shell);
	assert_eq!(script.resolve(&file.to_string()).expect("the parked file"), file);
	let json = serde_json::to_value(&tree).expect("serializes");
	let work_json = json["sessions"]
		.as_array()
		.and_then(|s| s.iter().find(|s| s["name"] == "work"))
		.expect("work in the JSON");
	assert_eq!(work_json["parked"][0]["id"], shell, "`tern ls --json` carries them");
}

#[test]
fn a_window_rides_out_a_daemon_crash_and_reattaches_to_its_restored_panes() {
	let mut d = daemon("rejoin");
	let (client, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let spawn = Spawn {
		program: String::from("/bin/sh"),
		args: vec![
			String::from("-c"),
			String::from(
				"printf '\\033]2;build-log\\007'; i=0; while [ $i -lt 30 ]; do i=$((i+1)); echo \"old \
				 $i\"; done; echo before-crash; exec cat",
			),
		],
		..pane(id, "", &[])
	};
	let mut term = client.spawn(spawn, Config::default());
	wait_for(&mut term, "the output", |t| t.contains("before-crash"));
	assert_eq!(term.screen().title(), "build-log");
	// The structure names the pane's agent command; the daemon keeps it
	// opaque but for the restored mark.
	let layout = format!(
		r#"{{"spaces":[{{"id":1,"name":"work"}}],"panes":[{{"id":{id},"cwd":"/tmp","command":"omp"}}]}}"#
	);
	client.publish(layout);
	let state = d.state();
	eventually("the state file", || state.exists().then_some(()));
	drop(term);
	d.crash_and_restart();

	// The window hears its daemon go…
	eventually("the lost connection", || {
		client
			.updates()
			.iter()
			.any(|u| matches!(u, Update::Lost))
			.then_some(())
	});
	// …and redials the one that restarted on the same socket.
	let (client, welcome) = connect(&d.socket);
	let json: serde_json::Value =
		serde_json::from_str(welcome.layout.as_deref().expect("the saved structure")).expect("JSON");
	let saved = &json["panes"][0];
	assert_eq!(saved["id"], id, "pane ids are stable across the crash");
	assert_eq!(saved["restored"], true, "a restored pane is flagged");
	assert_eq!(saved["command"], "omp", "the window, not the daemon, drops the command");
	assert_eq!(json["spaces"][0]["name"], "work", "the rest of the structure is kept");
	let mut term = screen(&client, id);
	assert_eq!(term.screen().title(), "build-log", "the title seeds the restored pane");
	term
		.screen_mut()
		.restore_history(&history(&client, id))
		.expect("a scrollback snapshot");
	let text = term.screen().scrollback_text();
	assert!(
		text.contains("old 1\n") && text.contains("before-crash"),
		"the scrollback is back:\n{text}"
	);
	// A login shell runs there now.
	term.write(b"echo rejoined-$((6*7))\r");
	wait_for(&mut term, "the fresh shell", |t| t.contains("rejoined-42"));
}

/// A stand-in login shell, `sh` in a directory of its own: its first run
/// prints a prompt between shell-integration marks and plays `first` as
/// though typed there; a run after that (the daemon restoring it) prints
/// `restored`, a prompt, and keeps the line it is typed in `typed` beside
/// itself. `omp` stands for omp starting in it: its command mark and the
/// session file it reports (`session.jsonl` beside it).
fn fake_shell(dir: &Path, first: &str) -> PathBuf {
	std::fs::create_dir_all(dir).expect("the shell's directory");
	std::fs::write(dir.join("session.jsonl"), b"{}\n").expect("the session file");
	let shell = dir.join("sh");
	let script = format!(
		r#"#!/bin/sh
here=$(dirname "$0")
prompt() {{ printf '\033]133;A\007$ \033]133;B\007'; }}
omp() {{
	printf 'omp\r\n\033]133;C;cmdline=omp\007'
	file=$(printf %s "$here/session.jsonl" | base64 | tr -d '\n')
	printf '\033]1337;SetUserVar=omp_session_file=%s\007' "$file"
}}
if [ -e "$here/ran" ]; then
	echo restored
	prompt
	IFS= read -r line
	printf '%s\n' "$line" > "$here/typed.tmp" && mv "$here/typed.tmp" "$here/typed"
	exec sleep 30
fi
: > "$here/ran"
prompt
{first}
exec sleep 30
"#
	);
	std::fs::write(&shell, script).expect("the shell");
	std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).expect("chmod");
	shell
}

#[test]
fn a_restored_shell_resumes_the_omp_it_ran_unless_its_user_quit_it() {
	let mut d = daemon_with("ompshell", &[("SHELL", "/bin/sh")]);
	let dir = std::env::temp_dir().join(format!("tern-ompshell-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	// Each shell's omp: how it ended (its exit status) and whether a restore
	// resumes it. Still running; SIGTERM (128 + 15), as a Mac shutting down
	// sends it before it stops the daemon; a crash; quit; Ctrl+C.
	let ends = [
		("running", None, true),
		("stopped", Some(143), true),
		("crashed", Some(1), true),
		("quit", Some(0), false),
		("interrupted", Some(130), false),
	];
	let (client, welcome) = connect(&d.socket);
	let panes: Vec<_> = (welcome.ids + 1..)
		.zip(ends)
		.map(|(id, (name, status, _))| {
			let end = status.map_or_default(|s| format!(r"printf '\033]133;D;{s}\007'; prompt; "));
			let shell = fake_shell(&dir.join(name), &format!("omp; {end}echo omp-{name}"));
			let program = shell.to_str().expect("UTF-8");
			let term = client.spawn(pane(id, program, &["-l"]), Config::default());
			capture_until(&client, id, name, |t| t.contains(&format!("omp-{name}")));
			(id, term)
		})
		.collect();
	// The structure is saved at once, with what the panes showed.
	let leaves: Vec<_> = panes
		.iter()
		.map(|(id, _)| format!(r#"{{"id":{id}}}"#))
		.collect();
	client.publish(format!(r#"{{"panes":[{}]}}"#, leaves.join(",")));
	let state = d.state();
	eventually("the state file", || state.exists().then_some(()));
	d.crash_and_restart();

	let (client, _) = connect(&d.socket);
	for (&(id, _), (name, _, resumed)) in panes.iter().zip(ends) {
		if resumed {
			let typed = eventually("the resume typed into the shell omp ran in", || {
				std::fs::read_to_string(dir.join(name).join("typed")).ok()
			});
			let file = dir.join(name).join("session.jsonl");
			assert_eq!(typed.trim_end(), format!("omp --resume '{}'", file.display()), "{name}");
		} else {
			capture_until(&client, id, "the restored prompt", |t| t.contains("restored"));
		}
	}
	// Nothing is typed where its user quit omp.
	thread::sleep(Duration::from_millis(300));
	for (name, _, resumed) in ends {
		assert_eq!(dir.join(name).join("typed").exists(), resumed, "{name}");
	}
	let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_restored_shell_runs_again_the_agent_cli_it_was_running_but_not_a_build() {
	let mut d = daemon_with("rerun", &[("SHELL", "/bin/sh")]);
	let dir = std::env::temp_dir().join(format!("tern-rerun-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let started = |line: &str| format!(r"printf '{line}\r\n\033]133;C;cmdline={line}\007'");
	let agent =
		fake_shell(&dir.join("agent"), &format!("{}; echo agent-running", started("claude")));
	let build = fake_shell(&dir.join("build"), &format!("{}; echo build-running", started("make")));
	let (client, welcome) = connect(&d.socket);
	let (a, b) = (welcome.ids + 1, welcome.ids + 2);
	let _a = client.spawn(pane(a, agent.to_str().expect("UTF-8"), &["-l"]), Config::default());
	let _b = client.spawn(pane(b, build.to_str().expect("UTF-8"), &["-l"]), Config::default());
	capture_until(&client, a, "claude running", |t| t.contains("agent-running"));
	capture_until(&client, b, "make running", |t| t.contains("build-running"));
	client.publish(format!(r#"{{"panes":[{{"id":{a}}},{{"id":{b}}}]}}"#));
	let state = d.state();
	eventually("the state file", || state.exists().then_some(()));
	d.crash_and_restart();

	let (client, _) = connect(&d.socket);
	let typed = eventually("claude typed into the shell it ran in", || {
		std::fs::read_to_string(dir.join("agent/typed")).ok()
	});
	assert_eq!(typed.trim_end(), "claude");
	capture_until(&client, b, "the restored prompt", |t| t.contains("restored"));
	thread::sleep(Duration::from_millis(300));
	assert!(!dir.join("build/typed").exists(), "a build is not run again");
	let _ = std::fs::remove_dir_all(&dir);
}

/// Which omp a [`fake_omp`] stands in for.
#[derive(Clone, Copy)]
enum OmpBuild {
	/// One that speaks OSC 7577 to report its own `--restore` command.
	Restoring,
	/// Older build that only reports `omp_session_file` (OSC 1337).
	Older,
}

/// A stand-in omp, `omp` in a directory of its own: it reports the session
/// file beside it (`session.jsonl`) as `build` does, says `omp-up`, and
/// keeps what it was run with, if anything (a fork's or a restart's
/// arguments), in `argv` beside itself.
fn fake_omp(dir: &Path, build: OmpBuild) -> PathBuf {
	std::fs::create_dir_all(dir).expect("omp's directory");
	std::fs::write(dir.join("session.jsonl"), b"{}\n").expect("the session file");
	let omp = dir.join("omp");
	let restore = match build {
		OmpBuild::Restoring => {
			r#"if [ -n "${OSC7577_TOKEN-}" ]; then
  a0=$(printf %s "$0" | base64 | tr -d '\n')
  a1=$(printf %s "--restore" | base64 | tr -d '\n')
  a2=$(printf %s "$here/session.jsonl" | base64 | tr -d '\n')
  body="pid=$$:time=$(date +%s):argv=$a0,$a1,$a2"
  mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-64)
  printf '\033]7577;%s:mac=%s\033\\' "$body" "$mac"
fi"#
		},
		OmpBuild::Older => "",
	};
	let script = format!(
		r#"#!/bin/sh
here=$(dirname "$0")
# Written whole, then renamed: a reader never sees it half written.
if [ $# -gt 0 ]; then printf '%s\n' "$@" > "$here/argv.part" && mv "$here/argv.part" "$here/argv"; fi
file=$(printf %s "$here/session.jsonl" | base64 | tr -d '\n')
{restore}
printf '\033]1337;SetUserVar=omp_session_file=%s\007' "$file"
echo omp-up
exec sleep 30
"#
	);
	std::fs::write(&omp, script).expect("omp");
	std::fs::set_permissions(&omp, std::fs::Permissions::from_mode(0o755)).expect("chmod");
	omp
}

#[test]
fn osc7577_resumes_program_with_exact_argv_and_cwd_once_that_is_there_and_respects_clear() {
	let shell = if Path::new("/bin/zsh").exists() {
		"/bin/zsh"
	} else {
		"/bin/bash"
	};
	let mut d = daemon_with("osc7577", &[("SHELL", shell)]);
	let dir = std::env::temp_dir().join(format!("tern-osc7577-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let work_ok = dir.join("work-ok");
	let work_gone = dir.join("work-gone");
	std::fs::create_dir_all(&work_ok).expect("work-ok");
	std::fs::create_dir_all(&work_gone).expect("work-gone");

	let helper = dir.join("reporter");
	let script = r#"#!/bin/sh
mode="$1"
out="$2"
cwd_arg="$3"
if [ "$mode" = "resumed" ]; then
  { printf 'PWD=%s\n' "$PWD"; shift 3; for a in "$@"; do printf 'ARG=<%s>\n' "$a"; done; } > "$out.part"
  mv "$out.part" "$out"
  echo resumed-ok
  exec sleep 30
fi
b64() { printf %s "$1" | base64 | tr -d '\n'; }
send() {
  body="$1"
  mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-64)
  printf '\033]7577;%s:mac=%s\033\\' "$body" "$mac"
}
a0=$(b64 "$0")
a1=$(b64 "resumed")
a2=$(b64 "$out")
a3=$(b64 "$cwd_arg")
a4=$(b64 '$(echo PWNED)')
a5=$(b64 'a; echo PWNED')
c=$(b64 "$cwd_arg")
send "pid=$$:time=$(date +%s):argv=$a0,$a1,$a2,$a3,,$a4,$a5:cwd=$c"
if [ "$mode" = "clear" ]; then
  send "pid=$$:time=$(date +%s):clear=1"
fi
echo "ready-$mode"
exec sleep 30
"#;
	std::fs::write(&helper, script).expect("helper");
	std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).expect("chmod");

	let (client, welcome) = connect(&d.socket);
	let (p_ok, p_gone, p_clear) = (welcome.ids + 1, welcome.ids + 2, welcome.ids + 3);
	let out_ok = dir.join("out-ok");
	let out_gone = dir.join("out-gone");
	let out_clear = dir.join("out-clear");
	let helper_s = helper.to_string_lossy().into_owned();
	let _a = client.spawn(
		pane(p_ok, &helper_s, &["set", out_ok.to_str().unwrap(), work_ok.to_str().unwrap()]),
		Config::default(),
	);
	// An agent pane: its own shell stands in while the folder is missing.
	let command = format!("{helper_s} set {} {}", out_gone.display(), work_gone.display());
	let _b = client.spawn(pane(p_gone, shell, &["-l", "-c", &command]), Config::default());
	let _c = client.spawn(
		pane(p_clear, &helper_s, &["clear", out_clear.to_str().unwrap(), work_ok.to_str().unwrap()]),
		Config::default(),
	);
	capture_until(&client, p_ok, "p_ok ready", |t| t.contains("ready-set"));
	capture_until(&client, p_gone, "p_gone ready", |t| t.contains("ready-set"));
	capture_until(&client, p_clear, "p_clear ready", |t| t.contains("ready-clear"));
	client.publish(format!(r#"{{"panes":[{{"id":{p_ok}}},{{"id":{p_gone}}},{{"id":{p_clear}}}]}}"#));
	let state = d.state();
	eventually("the state file", || state.exists().then_some(()));
	// Remove work_gone before restart so its explicit cwd no longer exists.
	std::fs::remove_dir_all(&work_gone).expect("remove work_gone");
	d.crash_and_restart();

	let _ = connect(&d.socket);
	let got = eventually("resumed output", || std::fs::read_to_string(&out_ok).ok());
	let canonical_ok = std::fs::canonicalize(&work_ok).unwrap_or(work_ok);
	let lines: Vec<&str> = got.lines().collect();
	assert_eq!(lines.len(), 4, "got: {got:?}");
	let got_pwd = std::fs::canonicalize(lines[0].strip_prefix("PWD=").unwrap()).unwrap();
	assert_eq!(got_pwd, canonical_ok);
	assert_eq!(lines[1], "ARG=<>");
	assert_eq!(lines[2], "ARG=<$(echo PWNED)>");
	assert_eq!(lines[3], "ARG=<a; echo PWNED>");
	thread::sleep(Duration::from_millis(300));
	assert!(!out_gone.exists(), "missing explicit cwd must not resume");
	// The explicit cwd is back (a drive mounted late): the program resumes
	// there.
	std::fs::create_dir(&work_gone).expect("work_gone back");
	let got = eventually("the late resume's output", || std::fs::read_to_string(&out_gone).ok());
	let pwd = got.lines().next().and_then(|l| l.strip_prefix("PWD="));
	assert_eq!(
		std::fs::canonicalize(pwd.expect("its directory")).expect("canonical"),
		std::fs::canonicalize(&work_gone).expect("canonical")
	);
	assert!(!out_clear.exists(), "cleared record must not resume");
	let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_omp_that_understands_restore_is_relaunched_with_it_after_a_crash() {
	let mut d = daemon_with("restore", &[("SHELL", "/bin/sh")]);
	let dir = std::env::temp_dir().join(format!("tern-restore-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let restoring = fake_omp(&dir.join("restoring"), OmpBuild::Restoring);
	let older = fake_omp(&dir.join("older"), OmpBuild::Older);
	let (client, welcome) = connect(&d.socket);
	let (a, b) = (welcome.ids + 1, welcome.ids + 2);
	let restoring = restoring.to_str().expect("UTF-8");
	let older = older.to_str().expect("UTF-8");
	let _a = client.spawn(pane(a, "/bin/sh", &["-l", "-c", restoring]), Config::default());
	let _b = client.spawn(pane(b, "/bin/sh", &["-l", "-c", older]), Config::default());
	capture_until(&client, a, "the omp that restores", |t| t.contains("omp-up"));
	capture_until(&client, b, "the older omp", |t| t.contains("omp-up"));
	// The structure is saved at once, with the sessions the omps reported.
	client.publish(format!(r#"{{"panes":[{{"id":{a}}},{{"id":{b}}}]}}"#));
	let state = d.state();
	eventually("the state file", || state.exists().then_some(()));
	d.crash_and_restart();

	let _ = connect(&d.socket);
	let argv = |omp: &str| {
		eventually("the relaunch's arguments", || {
			std::fs::read_to_string(dir.join(omp).join("argv")).ok()
		})
	};
	let file = dir.join("restoring/session.jsonl");
	assert_eq!(argv("restoring"), format!("--restore\n{}\n", file.display()));
	let file = dir.join("older/session.jsonl");
	assert_eq!(argv("older"), format!("--resume\n{}\n", file.display()), "it only resumes");
	let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_omp_forks_into_a_focused_block_beside_it_or_in_a_tab_that_runs_its_command_on_a_fork() {
	let d = daemon_with("fork", &[("SHELL", "/bin/sh")]);
	let dir = std::env::temp_dir().join(format!("tern-fork-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let omp = fake_omp(&dir, OmpBuild::Older);
	// A window's tab: the omp as its agent command, a shell below it.
	let (window, _) = connect(&d.socket);
	let (cli, _) = connect_cli(&d.socket);
	let mut script = Script::connect_in(&d.socket, "").expect("a script");
	let agent = Launch { command: Some(omp.display().to_string()), ..Launch::default() };
	let omp_block = script.new_session("work", &agent).expect("a session").block;
	let shell = script
		.split(omp_block, Axis::Column, &Launch::default())
		.expect("a split")
		.block;
	capture_until(&cli, omp_block, "omp up", |t| t.contains("omp-up"));

	let (mut json, welcome) = JsonScript::connect(&d.socket);
	assert_eq!(welcome["welcome"]["ops"], json!(["browser", "fork", "stencil"]), "{welcome}");
	// A block running no omp has no session to fork.
	json.send(&json!({ "id": 1, "fork": { "block": shell } }));
	let refused = json.next();
	assert_eq!(
		(&refused["id"], &refused["fork"]["error"]["kind"]),
		(&json!(1), &json!("not_agent"))
	);
	json.send(&json!({ "id": 2, "fork": { "block": omp_block } }));
	let answer = json.next();
	assert_eq!(answer["id"], 2);
	let fork = answer["fork"]["ok"]["block"]
		.as_u64()
		.unwrap_or_else(|| panic!("no fork: {answer}"));

	// The fork runs the omp's command again on a fork of the session file
	// that omp reported.
	let argv = eventually("the fork's arguments", || std::fs::read_to_string(dir.join("argv")).ok());
	assert_eq!(argv, format!("--fork\n{}\n", dir.join("session.jsonl").display()));
	// It sits right of the omp, focused, and every window shows it.
	script.reload().expect("reloads");
	let tree = script.tree();
	let tab = &tree.sessions[0].tabs[0];
	let ids: Vec<u64> = tab.blocks.iter().map(|b| b.id).collect();
	assert_eq!(ids, [omp_block, fork, shell]);
	assert!(tab.blocks[1].focused, "the fork has the focus");
	let Node::Split(outer) = &tab.splits else {
		panic!("no split: {:?}", tab.splits);
	};
	assert!(
		matches!(&*outer.a, Node::Split(s)
			if s.axis == Axis::Row && *s.a == Node::Leaf(omp_block) && *s.b == Node::Leaf(fork)),
		"{:?}",
		tab.splits
	);
	eventually("the window shown the fork", || {
		window.updates().into_iter().find_map(|u| match u {
			Update::Layout { json: layout, .. } => serde_json::from_str::<serde_json::Value>(&layout)
				.ok()
				.filter(|l| l["reveal"] == fork),
			_ => None,
		})
	});
	screen(&window, fork);

	// Asked for a tab, it opens one right after the omp's, shown, the fork
	// alone in it.
	json.send(&json!({ "id": 3, "fork": { "block": omp_block, "tab": true } }));
	let answer = json.next();
	let ok = &answer["fork"]["ok"];
	let (Some(tabbed), Some(tab)) = (ok["block"].as_u64(), ok["tab"].as_u64()) else {
		panic!("no tab fork: {answer}");
	};
	script.reload().expect("reloads");
	let tree = script.tree();
	let tabs = &tree.sessions[0].tabs;
	assert_eq!(tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [tabs[0].id, tab]);
	assert!(tabs[1].shown, "the fork's tab is shown");
	let blocks: Vec<_> = tabs[1].blocks.iter().map(|b| (b.id, b.focused)).collect();
	assert_eq!(blocks, [(tabbed, true)]);
	screen(&window, tabbed);
	let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_daemon_answers_the_surface_hello_without_further_input_and_names_tern() {
	let d = daemon("hello");
	let (client, welcome) = connect(&d.socket);
	let pane = welcome.ids + 1;
	// Asks for the surface `hello` in raw mode and prints whether the reply
	// came before the DA1 answer.
	let probe = "stty raw -echo; printf \
	             '\\033_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"probe\"}\\033\\\\\\033[c'; \
	             reply=$(dd bs=1 count=8 2>/dev/null); stty sane; case \"$reply\" in *'tsp;r;'*) \
	             echo \"HELLO-OK $TERM_PROGRAM\" ;; *) echo NO-HELLO ;; esac; sleep 5";
	let spawn = Spawn {
		pane,
		cwd: std::env::temp_dir().to_string_lossy().into_owned(),
		program: String::from("/bin/sh"),
		args: vec![String::from("-c"), String::from(probe)],
		cols: 80,
		rows: 10,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	// The window's own screen drops its replies (the daemon's is
	// authoritative), and nothing is ever typed into the pane.
	let mut term = client.spawn(spawn, Config { surfaces: true, ..Config::default() });
	let text = wait_for(&mut term, "the hello outcome", |t| t.contains("HELLO"));
	assert!(text.contains("HELLO-OK tern"), "the daemon's screen must answer at once:\n{text}");
}

#[test]
fn a_second_window_sees_the_same_pane_live_and_its_input_reaches_the_program() {
	let d = daemon("two");
	let (first, welcome) = connect(&d.socket);
	let (second, _) = connect(&d.socket);
	let pane = welcome.ids + 1;
	let spawn = Spawn {
		pane,
		cwd: std::env::temp_dir().to_string_lossy().into_owned(),
		program: String::from("/bin/cat"),
		args: Vec::new(),
		cols: 40,
		rows: 10,
		theme: None,
		keep_open: false,
		prompt: None,
		plugin: None,
		limits: None,
		reopens: None,
	};
	let mut mine = first.spawn(spawn, Config::default());
	// The other window gets the new pane's screen, then its output.
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut theirs = loop {
		if let Some(term) = second.take_terminal(pane, Config::default()) {
			break term;
		}
		assert!(Instant::now() < deadline, "the second window never saw the pane");
		thread::sleep(Duration::from_millis(20));
	};
	theirs.write(b"from the second window\r");
	wait_for(&mut mine, "input from the other window", |t| t.contains("from the second window"));
	wait_for(&mut theirs, "its own echo", |t| t.contains("from the second window"));
	// Each window scrolls on its own.
	mine.scroll(3);
	assert_eq!(theirs.screen().display_offset(), 0);
}

#[test]
fn windows_know_a_pane_reads_a_password_until_the_line_is_read() {
	let d = daemon("password");
	let (first, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let script = "stty -echo; printf GO; read l; stty echo; printf DONE; sleep 5";
	let mut mine = first.spawn(pane(id, "/bin/sh", &["-c", script]), Config::default());
	wait_for(&mut mine, "the prompt", |t| t.contains("GO"));
	eventually("the prompt to count", || mine.password_input().then_some(()));
	// A window attaching meanwhile learns it with the pane.
	let (second, _) = connect(&d.socket);
	let theirs = screen(&second, id);
	eventually("the attaching window to hear", || theirs.password_input().then_some(()));
	mine.write(b"secret\r");
	wait_for(&mut mine, "the line read", |t| t.contains("DONE"));
	eventually("the prompt to end", || (!mine.password_input()).then_some(()));
	eventually("the other window to hear", || (!theirs.password_input()).then_some(()));
}

#[test]
fn a_window_mirrors_the_daemons_display_drives_it_and_opens_at_most_four() {
	let d = daemon_with("screen", &[("STENCIL_SCREEN_SOURCE", "synthetic")]);
	let (client, _) = connect(&d.socket);
	let wakes = Arc::new(AtomicUsize::new(0));
	let counter = Arc::clone(&wakes);
	client.set_wake(stencil_thread::Wake::new(move || {
		counter.fetch_add(1, Ordering::SeqCst);
	}));
	let woken = wakes.load(Ordering::SeqCst);

	// The host says what it is, starts, and its frames fill the mirror off
	// the window's thread.
	let session = client.screen_session();
	session.send(ScreenRequest::Open(Open::default()));
	let mut seen = Vec::new();
	let started =
		screen_event(&session, &mut seen, "the start", |e| matches!(e, ScreenEvent::Started { .. }));
	let ScreenEvent::Started { width, height, .. } = started else {
		unreachable!()
	};
	assert!(
		matches!(seen.first(), Some(ScreenEvent::Host { displays, .. }) if !displays.is_empty()),
		"the host comes first: {seen:?}"
	);
	let mut image = Image::default();
	let first = eventually("the first frame", || image.update(&session));
	assert_eq!(image.size, [width, height]);
	assert_eq!(session.mirror().size(), Some([width, height]));
	assert!(image.rgba.chunks(4).any(|px| px != [0, 0, 0, 0]), "the frame drew");
	assert!(wakes.load(Ordering::SeqCst) > woken, "screen replies wake the window");

	// Input reaches the host, whose pattern draws it into a later frame.
	let before = image.rgba.clone();
	session.send(ScreenRequest::Ack(first));
	let (x, y) = (f32::from(u16::try_from(width / 2).unwrap_or(1)), 2.0);
	for buttons in [Button::Left.bit(), Buttons::default()] {
		session.send(ScreenRequest::Pointer { x, y, buttons, mods: ScreenMods::NONE });
	}
	session.send(ScreenRequest::Text(String::from("tern")));
	let later = eventually("a frame drawing the input", || {
		image.update(&session).filter(|_| image.rgba != before)
	});
	assert!(later > first);
	session.send(ScreenRequest::Ack(later));

	// Dropping the session closes it: four more open, the fifth is refused.
	drop(session);
	let sessions: Vec<ScreenSession> = (0..5)
		.map(|_| {
			let session = client.screen_session();
			session.send(ScreenRequest::Open(Open::default()));
			session
		})
		.collect();
	let refused = screen_event(&sessions[4], &mut Vec::new(), "the refusal", |e| {
		matches!(e, ScreenEvent::Failed(_))
	});
	assert!(
		matches!(&refused, ScreenEvent::Failed(f) if f.kind == FailureKind::Other),
		"{refused:?}"
	);
	for session in &sessions[..4] {
		screen_event(session, &mut Vec::new(), "another start", |e| {
			matches!(e, ScreenEvent::Started { .. })
		});
	}
	drop(sessions);
	client.detach();
}

#[test]
fn inspect_lists_every_pane_and_client() {
	let d = daemon("inspect");
	let (window, welcome) = connect(&d.socket);
	let (script, _) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	let _term = window.spawn(pane(id, "/bin/sh", &["-c", "sleep 30"]), Config::default());
	window.publish(String::from("{\"layout\":2}"));
	let inspect = eventually("the pane and the structure", || {
		script
			.inspect()
			.ok()
			.filter(|i| !i.panes.is_empty() && i.layout.is_some())
	});
	assert_eq!(inspect.layout.as_deref(), Some("{\"layout\":2}"));
	let p = &inspect.panes[0];
	assert_eq!(p.pane, id);
	assert_eq!(p.program, "/bin/sh");
	assert_eq!(p.args, ["-c", "sleep 30"]);
	assert_eq!((p.cols, p.rows, p.exited, p.keep_open), (40, 10, None, false));
	let mut kinds: Vec<_> = inspect
		.clients
		.iter()
		.map(|c| format!("{:?}", c.kind))
		.collect();
	kinds.sort();
	assert_eq!(kinds, ["Cli", "Window"], "both connections: {:?}", inspect.clients);
	assert!(inspect.clients.iter().all(|c| c.since > 0), "each knows when it came");
	let mine = inspect.clients.iter().find(|c| c.conn == window.conn_id());
	assert_eq!(mine.map(|c| c.kind), Some(ClientKind::Window), "the welcome names its own entry");
	assert_eq!(welcome.conn, window.conn_id());
	assert_ne!(window.conn_id(), script.conn_id());
}

#[test]
fn a_window_opening_afresh_gets_sessions_of_its_own_and_a_reconnecting_one_mirrors() {
	let d = daemon("fresh-window");
	let (first, welcome) = connect_window(&d.socket, "", Attach::Fresh);
	assert_eq!(welcome.window.as_deref(), Some(""), "no window shows the first key yet");
	let id = welcome.ids + 1;
	let _term = first.spawn(pane(id, "/bin/sh", &["-c", "sleep 30"]), Config::default());
	first.publish(format!(r#"{{"panes":[{{"id":{id}}}]}}"#));
	eventually("the first window's pane", || first.inspect().ok().filter(|i| !i.panes.is_empty()));
	// Tern started again from a shell asks for the first key afresh: a
	// window of its own, as New Window gives, without the first's sessions.
	let (second, welcome) = connect_window(&d.socket, "", Attach::Fresh);
	assert_eq!(welcome.window.as_deref(), Some("2"));
	assert_eq!(welcome.layout, None);
	runs_none(&second, id);
	// That process's New Window asks for the key its own first window took.
	let (_third, welcome) = connect_window(&d.socket, "2", Attach::Fresh);
	assert_eq!(welcome.window.as_deref(), Some("3"));
	// A window reconnecting keeps the key it asks for and mirrors it.
	let (mirror, welcome) = connect_window(&d.socket, "", Attach::Restore);
	assert_eq!(welcome.window.as_deref(), Some(""));
	assert!(
		welcome
			.layout
			.is_some_and(|l| l.contains(&format!(r#""id":{id}"#)))
	);
	screen(&mirror, id);
}

#[test]
fn a_window_closed_for_good_ends_its_programs_and_only_windows_that_quit_reopen() {
	let d = daemon("close-window");
	// The first window and windows 2 and 3, each running a program.
	let mut windows = Vec::new();
	let mut ids = Vec::new();
	for key in ["", "2", "3"] {
		let (client, welcome) = connect_window(&d.socket, key, Attach::Fresh);
		assert_eq!(welcome.window.as_deref(), Some(key));
		let id = welcome.ids + 1;
		ids.push(id);
		let term = client.spawn(pane(id, "/bin/sh", &["-c", "sleep 30"]), Config::default());
		client.publish(format!(r#"{{"panes":[{{"id":{id}}}]}}"#));
		eventually("the window's pane and structure", || {
			client
				.inspect()
				.ok()
				.filter(|i| !i.panes.is_empty() && i.layout.is_some())
		});
		windows.push((client, term));
	}
	let (third, _third_term) = windows.pop().expect("window 3");
	let (second, _second_term) = windows.pop().expect("window 2");
	let (first, _first_term) = windows.pop().expect("the first window");
	// While another window mirrors window 2, closing it ends nothing (its
	// requests are answered in order: the inspection sees the close).
	let (mirror, _) = connect_window(&d.socket, "2", Attach::Restore);
	second.close_window();
	let kept = second.inspect().expect("inspect");
	assert_eq!(kept.panes.len(), 1, "the mirror still shows it");
	let gone = second.conn_id();
	second.detach();
	eventually("window 2 to leave", || {
		mirror
			.inspect()
			.ok()
			.filter(|i| i.clients.iter().all(|c| c.conn != gone))
	});
	// Closed for good by its last window, its program ends and its
	// structure goes.
	mirror.close_window();
	let closed = mirror.inspect().expect("inspect");
	assert!(closed.panes.is_empty(), "its program ended: {:?}", closed.panes);
	assert_eq!(closed.layout, None);
	mirror.detach();
	// Window 3 quits with the app: only disconnects.
	third.detach();
	// The first window, closed for good too, keeps nothing of its own…
	first.close_window();
	let closed = first.inspect().expect("inspect");
	assert!(closed.panes.is_empty() && closed.layout.is_none(), "{closed:?}");
	first.detach();
	// …so the next launch's first window (once the others left) shows
	// window 3, which kept its program, rather than an empty session
	// beside it, and has no other window to reopen.
	let (launch, welcome) = eventually("the launch's first window taking window 3", || {
		let (client, welcome) = connect_window(&d.socket, "", Attach::Fresh);
		if welcome.window.as_deref() == Some("3") {
			Some((client, welcome))
		} else {
			client.detach();
			None
		}
	});
	let layout = welcome.layout.expect("window 3's structure");
	assert!(layout.contains(&format!(r#""id":{}"#, ids[2])), "{layout}");
	assert!(!layout.contains("windows"), "nothing else to reopen: {layout}");
	screen(&launch, ids[2]);
	let (script, _) = Client::connect_as(&d.socket, ClientKind::Cli, "3").expect("window 3's key");
	assert_eq!(script.inspect().expect("inspect").panes.len(), 1, "window 3's program runs on");
	// A launch beside it finds nothing left to take: a fresh first window.
	let (_beside, welcome) = connect_window(&d.socket, "", Attach::Fresh);
	assert_eq!(welcome.window.as_deref(), Some(""));
	assert_eq!(welcome.layout, None);
}

#[test]
fn mirrors_closing_together_end_their_window() {
	let d = daemon("close-mirrors");
	let (window, welcome) = connect_window(&d.socket, "2", Attach::Fresh);
	let id = welcome.ids + 1;
	let _term = window.spawn(pane(id, "/bin/sh", &["-c", "sleep 30"]), Config::default());
	window.publish(format!(r#"{{"panes":[{{"id":{id}}}]}}"#));
	let (mirror, _) = connect_window(&d.socket, "2", Attach::Restore);
	eventually("the mirror's pane and structure", || {
		mirror
			.inspect()
			.ok()
			.filter(|i| !i.panes.is_empty() && i.layout.is_some())
	});
	// Both close before either connection ends (the first close read
	// before the second: answers come in order): neither keeps the window
	// for the other.
	window.close_window();
	assert_eq!(window.inspect().expect("inspect").panes.len(), 1, "the mirror still shows it");
	mirror.close_window();
	let closed = mirror.inspect().expect("inspect");
	assert!(closed.panes.is_empty() && closed.layout.is_none(), "{closed:?}");
}

#[test]
fn process_names_the_job_in_front_of_the_shell() {
	let d = daemon("process");
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	// An interactive shell gives each job the terminal.
	script.start(pane(id, "/bin/sh", &["-i"]));
	script.input(id, b"sleep 30\r");
	let process = eventually("sleep in front", || {
		script
			.process(id)
			.ok()
			.filter(|p| p.foreground.as_ref().is_some_and(|f| f.name == "sleep"))
	});
	let child = process.child.expect("the shell");
	let front = process.foreground.expect("the job");
	assert_ne!(child.pid, front.pid, "the job is not the shell");
	assert_eq!(front.argv, ["sleep", "30"]);
	assert_eq!(process.group, Some(front.pid), "it leads its group");
	assert!(front.cwd.is_some(), "its directory is readable");
	assert!(script.process(id + 1).is_err(), "no such pane");
}

/// A shell reports where it is (OSC 7) and starts tmux, which keeps its own
/// shells' reports to itself: the pane follows the tmux pane the client
/// shows instead, and goes back to the shell's directory once tmux left.
#[test]
fn a_pane_running_tmux_follows_the_tmux_panes_directory() {
	if Command::new("tmux").arg("-V").output().is_err() {
		eprintln!("no tmux on PATH: nothing to follow");
		return;
	}
	let d = daemon("tmux");
	let (script, welcome) = connect_cli(&d.socket);
	let made = |name: &str| {
		let dir = std::env::temp_dir().join(format!("tern-tmux-{name}-{}", std::process::id()));
		std::fs::create_dir_all(&dir).expect("a directory");
		dir.canonicalize().expect("its real path")
	};
	let (shell, inner, deeper) = (made("shell"), made("inner"), made("deeper"));
	let socket = std::env::temp_dir().join(format!("tt-{}", std::process::id()));
	let tmux = |args: &[&str]| {
		Command::new("tmux")
			.arg("-S")
			.arg(&socket)
			.args(args)
			.env_remove("TMUX")
			.output()
	};
	let feed = script.subscribe(Events::CWD_CHANGED);
	script.inspect().expect("inspect");
	let id = welcome.ids + 1;
	let line = format!(
		"printf '\\033]7;file://{shell}\\007'; TERM=xterm-256color tmux -S '{socket}' -f /dev/null \
		 new-session -c '{inner}' sh; sleep 30",
		shell = shell.display(),
		socket = socket.display(),
		inner = inner.display(),
	);
	script.start(pane(id, "/bin/sh", &["-c", &line]));
	let followed = |want: &Path| {
		let want = want.to_string_lossy().into_owned();
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			let left = deadline.saturating_duration_since(Instant::now());
			match feed.recv_timeout(left).expect("the move is heard") {
				Event::CwdChanged { pane, cwd, followed: true } if pane == id && cwd == want => break,
				_ => {},
			}
		}
	};
	followed(&inner);
	// The tmux pane's shell moves.
	script.input(id, format!("cd '{}'\r", deeper.display()).as_bytes());
	followed(&deeper);
	// What a window attaching later reads its panes' directories from.
	let (late, _) = connect_cli(&d.socket);
	let listed = late.inspect().expect("inspect").panes.remove(0);
	assert_eq!((listed.cwd.as_str(), listed.followed), (deeper.to_str().expect("UTF-8"), true));
	// tmux leaves: the shell's own report stands again.
	let _ = tmux(&["kill-server"]);
	followed(&shell);
	let listed = late.inspect().expect("inspect").panes.remove(0);
	assert_eq!((listed.cwd.as_str(), listed.followed), (shell.to_str().expect("UTF-8"), false));
	for dir in [&shell, &inner, &deeper] {
		let _ = std::fs::remove_dir(dir);
	}
}

#[test]
fn capture_reads_the_daemons_screen_as_text_html_and_ansi() {
	let d = daemon("capture");
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	let print = "printf 'marker <tag> & \\033[1mbold\\033[m\\n'; sleep 30";
	script.start(pane(id, "/bin/sh", &["-c", print]));
	let text = capture_until(&script, id, "the marker", |t| t.contains("marker <tag> & bold"));
	assert!(text.ends_with("bold\n"), "trailing blanks trimmed: {text:?}");
	let html = script
		.capture(id, CaptureFormat::Html, stencil_term::Capture {
			scrollback: true,
			surfaces:   false,
		})
		.expect("html");
	assert!(html.starts_with("<pre"), "{html}");
	assert!(
		html.contains("marker &lt;tag&gt; &amp; <span style=\"font-weight:bold;\">bold</span>"),
		"{html}"
	);
	let ansi = script
		.capture(id, CaptureFormat::Ansi, stencil_term::Capture::default())
		.expect("ansi");
	assert!(ansi.contains("marker <tag> & \x1b[0;1mbold\x1b[m"), "{ansi:?}");
}

#[test]
fn an_upload_lands_whole_as_the_users_own_and_chunks_out_of_order_are_refused() {
	let d = daemon("put");
	let (script, _) = connect_cli(&d.socket);
	let dir = std::env::temp_dir().join(format!("tern-put-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let target = dir.join("nested").join("cloud.bundle");
	let payload: Vec<u8> = (0..(5 << 19)).map(|i| (i % 251) as u8).collect();
	let mut reported = Vec::new();
	let sent = script
		.upload(target.to_str().expect("utf-8"), None, &mut payload.as_slice(), &mut |n| {
			reported.push(n);
		})
		.expect("the upload");
	assert_eq!(sent, payload.len() as u64);
	assert_eq!(reported, [1 << 20, 2 << 20, 5 << 19], "progress after each chunk");
	assert_eq!(std::fs::read(&target).expect("the file"), payload);
	let mode = std::fs::metadata(&target)
		.expect("meta")
		.permissions()
		.mode();
	assert_eq!(mode & 0o777, 0o600, "the daemon user's alone");
	assert!(!target.with_added_extension("part").exists(), "no part is left behind");
	let empty = dir.join("empty");
	let sent = script
		.upload(empty.to_str().expect("utf-8"), None, &mut std::io::empty(), &mut |_| {})
		.expect("an empty upload");
	assert_eq!((sent, std::fs::read(&empty).expect("the file").len()), (0, 0));
	// A transfer keeps the file's permission bits.
	let script_file = dir.join("run.sh");
	let path = script_file.to_str().expect("utf-8");
	script
		.upload(path, Some(0o700), &mut &b"#!/bin/sh"[..], &mut |_| {})
		.expect("an upload with a mode");
	let mode = std::fs::metadata(&script_file)
		.expect("meta")
		.permissions()
		.mode();
	assert_eq!(mode & 0o777, 0o700, "its own bits");
	let stray = dir.join("stray");
	let error = script
		.put(stray.to_str().expect("utf-8"), 5, Bytes::from_static(b"late"), true, None)
		.expect_err("a chunk with no beginning");
	assert!(!stray.exists() && error.kind() == std::io::ErrorKind::Other, "{error}");
	let _ = std::fs::remove_dir_all(&dir);
}

/// A settings directory of its own holding `json` as `settings.json`.
fn settings_dir(name: &str, json: &str) -> PathBuf {
	let dir = std::env::temp_dir().join(format!("tern-{name}-{}-config", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).expect("the settings directory");
	std::fs::write(dir.join("settings.json"), json).expect("the settings");
	dir
}

/// Starts pane `id` printing whether its shell got the lens and completion
/// variables.
fn env_probe(client: &Client, id: u64) {
	let print = "echo \"lens[$TERN_LENSES] complete[$TERN_COMPLETE]\"; sleep 30";
	client.start(pane(id, "/bin/sh", &["-c", print]));
}

#[test]
fn panes_a_daemon_starts_before_any_window_speaks_get_the_lens_and_completion_variables() {
	let config = settings_dir("envdefault", "{}");
	let d = daemon_with("envdefault", &[("TERN_CONFIG_DIR", config.to_str().expect("UTF-8"))]);
	// A script, which never sends the window's surface settings.
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	env_probe(&script, id);
	capture_until(&script, id, "both variables, the settings being on", |t| {
		t.contains("lens[1] complete[1]")
	});
	let _ = std::fs::remove_dir_all(&config);
}

#[test]
fn a_setting_turned_off_keeps_its_variable_out_of_new_panes() {
	let config = settings_dir("envoff", r#"{"command_lenses": false}"#);
	let d = daemon_with("envoff", &[("TERN_CONFIG_DIR", config.to_str().expect("UTF-8"))]);
	let (window, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	env_probe(&window, id);
	capture_until(&window, id, "completion without lenses", |t| t.contains("lens[] complete[1]"));
	// What a window says wins over the settings file.
	window.surfaces(SurfaceEnv { enabled: true, lenses: true, ..SurfaceEnv::default() });
	env_probe(&window, id + 1);
	capture_until(&window, id + 1, "lenses without completion", |t| {
		t.contains("lens[1] complete[]")
	});
	let _ = std::fs::remove_dir_all(&config);
}

#[test]
fn a_pane_names_the_lenses_turned_off_to_its_shell() {
	let config = settings_dir("envlensoff", r#"{"lenses_disabled": ["git.log", "git.diff"]}"#);
	let d = daemon_with("envlensoff", &[("TERN_CONFIG_DIR", config.to_str().expect("UTF-8"))]);
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	let print = "echo \"off[$TERN_LENSES_OFF]\"; sleep 30";
	script.start(pane(id, "/bin/sh", &["-c", print]));
	capture_until(&script, id, "the lenses turned off", |t| t.contains("off[git.log git.diff]"));
	let _ = std::fs::remove_dir_all(&config);
}

#[test]
fn panes_start_from_a_login_environment_not_the_daemons_starters() {
	let d = daemon_with("cleanenv", &[
		("NO_COLOR", "1"),
		("CI", "true"),
		("GIT_PAGER", "cat"),
		("FOO_LEAK", "1"),
	]);
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	#[allow(
		clippy::literal_string_with_formatting_args,
		reason = "shell parameter expansions, not format arguments"
	)]
	let print = "echo \"leak[$NO_COLOR$CI$GIT_PAGER$FOO_LEAK] home[${HOME:+y}] user[${USER:+y}] \
	             shell[${SHELL:+y}] agent[${SSH_AUTH_SOCK:+y}]\"; sleep 30";
	script.start(pane(id, "/bin/sh", &["-c", print]));
	let agent = if std::env::var_os("SSH_AUTH_SOCK").is_some_and(|s| !s.is_empty()) {
		"y"
	} else {
		""
	};
	let expected = format!("leak[] home[y] user[y] shell[y] agent[{agent}]");
	capture_until(&script, id, "the login variables without the daemon's", |t| {
		t.replace('\n', "").contains(&expected)
	});
}

#[test]
fn a_key_is_encoded_in_the_programs_cursor_key_mode() {
	let d = daemon("keys");
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	// Application cursor keys on, then the raw bytes of one key in hex.
	let probe = "printf '\\033[?1h'; stty raw -echo; echo READY; dd bs=1 count=3 2>/dev/null | od \
	             -An -tx1; stty sane; sleep 30";
	script.start(pane(id, "/bin/sh", &["-c", probe]));
	capture_until(&script, id, "raw mode", |t| t.contains("READY"));
	script.key(id, "Up").expect("a key");
	capture_until(&script, id, "ESC O A", |t| {
		t.split_whitespace()
			.collect::<Vec<_>>()
			.array_windows()
			.any(|&w| w == ["1b", "4f", "41"])
	});
	assert!(script.key(id, "Hyper+Nope").is_err(), "unknown keys are refused here");
}

#[test]
fn a_subscriber_hears_clients_and_panes_come_and_go_in_order() {
	let d = daemon("events");
	let (script, _) = connect_cli(&d.socket);
	let kinds = [
		Events::CLIENT_CONNECTED,
		Events::CLIENT_LEFT,
		Events::PANE_SPAWNED,
		Events::PANE_RESIZED,
		Events::PANE_CLOSED,
		Events::PANE_EXITED,
	];
	let feed = script.subscribe(kinds.into_iter().fold(Events::NONE, Events::with));
	// An answer on the same connection: the subscription is in place.
	script.inspect().expect("inspect");
	let (window, welcome) = connect(&d.socket);
	let id = welcome.ids + 1;
	let mut term =
		window.spawn(pane(id, "/bin/sh", &["-c", "read -r line; exit 3"]), Config::default());
	term.resize(100, 30);
	// Out of time is the condition unmet, not a daemon that went quiet.
	let early = window
		.wait(id, Until::Exit, Some(Duration::from_millis(20)))
		.expect_err("still running");
	assert_eq!(early.kind(), std::io::ErrorKind::TimedOut);
	assert!(
		early
			.to_string()
			.contains(&format!("waiting for block {id} to exit")),
		"{early}"
	);
	term.write(b"go\r");
	let status = window
		.wait(id, Until::Exit, Some(Duration::from_secs(10)))
		.expect("it exits");
	assert_eq!(status, Some(3));
	window.kill(id);
	window.detach();
	let mut heard = Vec::new();
	while !matches!(heard.last(), Some(Event::ClientLeft(_))) {
		let event = feed
			.recv_timeout(Duration::from_secs(10))
			.unwrap_or_else(|| panic!("the feed stalled after {heard:?}"));
		heard.push(event);
	}
	let Event::ClientConnected(joined) = &heard[0] else {
		panic!("the window's hello comes first: {heard:?}");
	};
	assert_eq!(joined.kind, ClientKind::Window);
	let by = joined.conn;
	let Event::ClientLeft(left) = &heard[5] else {
		panic!("six events: {heard:?}");
	};
	assert_eq!(left.conn, by);
	assert_eq!(heard[1..5], [
		Event::PaneSpawned { pane: id, by },
		Event::PaneResized { pane: id, cols: 100, rows: 30 },
		Event::PaneExited { pane: id, status: 3 },
		Event::PaneClosed { pane: id, by },
	]);
}

#[test]
fn a_kept_open_pane_outlives_its_program_until_it_is_killed() {
	let d = daemon("keep");
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	let mut spawn = pane(id, "/bin/sh", &["-c", "echo kept-output; exit 7"]);
	spawn.keep_open = true;
	script.start(spawn);
	let status = script
		.wait(id, Until::Exit, Some(Duration::from_secs(10)))
		.expect("it exits");
	assert_eq!(status, Some(7));
	let inspect = script.inspect().expect("inspect");
	let p = inspect
		.panes
		.iter()
		.find(|p| p.pane == id)
		.expect("the pane stays");
	assert_eq!((p.exited, p.keep_open), (Some(7), true));
	capture_until(&script, id, "its last words", |t| t.contains("kept-output"));
	// A window attaching now keeps showing it.
	let (window, _) = connect(&d.socket);
	screen(&window, id);
	assert!(window.keeps_open(id));
	script.set_keep_open(id, false);
	eventually("the window hears it is no longer kept", || (!window.keeps_open(id)).then_some(()));
	// Killing it is what ends it.
	script.kill(id);
	eventually("the pane gone", || script.inspect().ok().filter(|i| i.panes.is_empty()));
	assert!(
		script
			.wait(id, Until::Exit, Some(Duration::from_secs(1)))
			.is_err(),
		"no such pane"
	);
}

#[test]
fn an_empty_program_is_the_daemon_users_login_shell() {
	let d = daemon_with("login", &[("SHELL", "/bin/sh")]);
	let (script, welcome) = connect_cli(&d.socket);
	let id = welcome.ids + 1;
	script.start(pane(id, "", &[]));
	let inspect = eventually("the shell", || script.inspect().ok().filter(|i| !i.panes.is_empty()));
	assert_eq!(inspect.panes[0].program, "/bin/sh", "$SHELL as the daemon has it");
	assert_eq!(inspect.panes[0].args, ["-l"], "a login shell");
	script.input(id, b"echo login-$((6*7))\r");
	capture_until(&script, id, "the shell's answer", |t| t.contains("login-42"));
}

#[test]
fn two_windows_showing_different_tabs_do_not_echo_each_others_structure() {
	use tern::{session::Session, settings::Settings};

	let d = daemon("echo");
	// A third client counts the structures the daemon passes on.
	let (watcher, _) = connect(&d.socket);
	let window = || Session::new(Settings::default(), PathBuf::from("/tmp"), true);
	let mut a = window();
	let (client, welcome) = connect(&d.socket);
	a.attach(client, welcome);
	let first = a.tab().expect("A's initial tab").id;
	// Publish is asynchronous. B must join A's existing layout, not create
	// an independent default tab if its hello reaches the daemon first.
	eventually("the daemon publishing A's initial tab", || {
		a.poll();
		a.publish();
		watcher
			.updates()
			.into_iter()
			.find_map(|update| match update {
				Update::Layout { json, .. } => {
					let layout = serde_json::from_str::<serde_json::Value>(&json).expect("layout");
					(layout["tabs"][0]["id"].as_u64() == Some(first)).then_some(())
				},
				_ => None,
			})
	});
	let mut b = window();
	let (client, welcome) = connect(&d.socket);
	b.attach(client, welcome);
	assert_eq!(b.tab().map(|tab| tab.id), Some(first), "B joined A's initial tab");
	// A opens a tab and shows it; B takes the tab and keeps showing its own.
	// Both windows poll and publish as they do every frame: a write the
	// daemon refused (its structure moved on meanwhile, as when a new pane's
	// directory comes in) is rebased and sent again on A's next poll.
	a.new_tab();
	let exchange = |a: &mut Session, b: &mut Session| {
		a.poll();
		b.poll();
		a.publish();
		b.publish();
		watcher
			.updates()
			.iter()
			.filter(|u| matches!(u, Update::Layout { .. }))
			.count()
	};
	eventually("B adopting A's tab", || {
		exchange(&mut a, &mut b);
		(b.tabs.len() == 2 && a.tabs.len() == 2).then_some(())
	});
	assert_eq!(b.tab().map(|tab| tab.id), Some(first), "B kept its selection");
	assert_ne!(a.tab().expect("A shows its new tab").id, first);
	// Once they agree, nothing more goes back and forth between them.
	let settle = Instant::now() + Duration::from_millis(300);
	while Instant::now() < settle {
		exchange(&mut a, &mut b);
		thread::sleep(Duration::from_millis(10));
	}
	let mut echoed = 0;
	let deadline = Instant::now() + Duration::from_millis(500);
	while Instant::now() < deadline {
		echoed += exchange(&mut a, &mut b);
		thread::sleep(Duration::from_millis(10));
	}
	assert_eq!(echoed, 0, "nothing echoed between the windows once both show A's tab");
}

/// The env var naming the socket [`stale_daemon_stand_in`] serves.
const STALE_SOCKET: &str = "TERN_TEST_STALE_DAEMON";

/// An older build's daemon, as far as a window can tell: it holds the
/// socket's lock and hangs up on every hello without a word, as a daemon
/// from before protocol 12 does with a protobuf one. Runs only as the
/// child of [`a_stale_daemon_is_replaced_by_this_builds_daemon`].
#[test]
#[ignore = "child of a_stale_daemon_is_replaced_by_this_builds_daemon"]
fn stale_daemon_stand_in() {
	let Some(socket) = std::env::var_os(STALE_SOCKET).map(PathBuf::from) else {
		return;
	};
	let lock = std::fs::File::create(socket.with_added_extension("lock")).expect("the lock file");
	lock.try_lock().expect("the socket's lock");
	let _ = std::fs::remove_file(&socket);
	let listener = std::os::unix::net::UnixListener::bind(&socket).expect("the socket");
	for mut stream in listener.incoming().flatten() {
		let _ = wire::read_frame(&mut stream);
	}
}

#[test]
fn a_stale_daemon_is_replaced_by_this_builds_daemon() {
	use std::os::unix::process::ExitStatusExt as _;

	let socket = std::env::temp_dir().join(format!("tern-stale-{}.sock", std::process::id()));
	let _ = std::fs::remove_file(&socket);
	let _ = std::fs::remove_file(state_of(&socket));
	// Dropped, it ends the daemon that replaced it too.
	let mut stand_in = Daemon {
		child:  Command::new(std::env::current_exe().expect("the test binary"))
			.args(["daemon::stale_daemon_stand_in", "--exact", "--ignored", "--nocapture"])
			.env(STALE_SOCKET, &socket)
			.spawn()
			.expect("the stand-in starts"),
		socket: socket.clone(),
	};
	let stale = eventually("the stand-in's hang-up", || match Client::connect_to(&socket) {
		Err(error) => match ConnectError::from(error) {
			ConnectError::Stale(stale) => Some(stale),
			ConnectError::Silent | ConnectError::Failed(_) => None,
		},
		Ok(_) => panic!("the stand-in welcomed a window"),
	});
	assert_eq!(stale.pid, Some(stand_in.child.id()), "the socket's peer is the stand-in");

	let (client, welcome) =
		Client::replace(&checkout::tern(), &socket, &stale, "", Attach::Fresh).expect("replaced");
	let status = stand_in.child.wait().expect("the stand-in's status");
	assert_eq!(status.signal(), Some(libc::SIGTERM), "stopped politely: {status:?}");

	let id = welcome.ids + 1;
	let _term =
		client.spawn(pane(id, "/bin/sh", &["-c", "echo replaced; sleep 5"]), Config::default());
	capture_until(&client, id, "the replaced daemon runs programs", |t| t.contains("replaced"));
}

#[test]
fn a_daemon_hanging_up_on_the_hello_is_told_apart_from_none() {
	// A daemon from before protocol 12 reads a protobuf hello as malformed
	// and hangs up without a word: an older build's, with a process to
	// replace.
	let socket = std::env::temp_dir().join(format!("tern-hangup-{}.sock", std::process::id()));
	let _ = std::fs::remove_file(&socket);
	let listener = std::os::unix::net::UnixListener::bind(&socket).expect("the socket");
	stencil_thread::Builder::new("hung-daemon", stencil_thread::Qos::User)
		.spawn(move || {
			for mut stream in listener.incoming().flatten() {
				let _ = wire::read_frame(&mut stream);
			}
		})
		.expect("spawn");
	let error = Client::connect_as(&socket, ClientKind::Window, "2").expect_err("hung up");
	let ConnectError::Stale(stale) = ConnectError::from(error) else {
		panic!("a hang-up is an older daemon's");
	};
	assert_eq!(stale.pid, Some(std::process::id()), "the socket's peer credentials");
	let _ = std::fs::remove_file(&socket);
	let error = Client::connect_as(&socket, ClientKind::Window, "2").expect_err("nobody there");
	assert!(matches!(ConnectError::from(error), ConnectError::Failed(_)));
}
