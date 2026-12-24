//! `tern record`: what this window process takes in, kept in a directory so
//! a headless Tern can play the session back (a benchmark of the session as
//! someone drove it, a bug that only their windows show).
//!
//! [`start`] opens the directory with the session as the window holds it
//! then; from then on every daemon message the window gets or sends, every
//! platform event and resize its windows get ([`stencil_window::tap`]) and
//! what it measures itself go to a writer thread, until [`stop`]. The view's
//! `session-record start|stop` world command calls them; `tern record`
//! sends that line to the window showing the pane it runs in.
//!
//! # The directory
//!
//! - `meta.json`: the format ([`FORMAT`]), this build, when it started (and
//!   stopped, with what each file holds), the window's viewport, scale and
//!   appearance, its focused pane and active tab, and its settings.
//! - `hosts.json`: each host the window shows: slot, name, address, the client
//!   number its messages carry in `frames.bin`, its daemon's protocol level,
//!   the id its next block takes and the structure it last published to that
//!   daemon.
//! - `start/panes.json`, `start/<pane>.screen`, `start/<pane>.history`: each
//!   pane as recording started ([`stencil_term::Screen::save`],
//!   [`stencil_term::Screen::save_history`]), its whole scrollback as its
//!   daemon keeps it (`saved: "daemon"`,
//!   [`crate::daemon::wire::Request::PaneSave`]), else, from a daemon too old
//!   to say, what the window held (`"window"`: scrollback it had not paged in
//!   arrives in `frames.bin` if at all). Ids are strings: a remote host's slot
//!   is their top byte, past what JavaScript numbers hold exactly.
//! - `frames.bin`: every daemon message, from every host, in order: the magic
//!   `TRF1`, then per message its time (µs since the start, `u64`), its client
//!   number (`u64`), its direction (`u8`: 0 from the daemon, 1 to it) and its
//!   payload's length (`u32`), all little-endian, then the payload: a
//!   `tern.daemon.Reply` or `Request` protobuf ([`crate::daemon::wire`]).
//! - `input.jsonl`: every platform event and resize each window got, a JSON
//!   object per line: `t` (µs), `window`, `injected` (the control channel made
//!   it), `kind` and its fields; kinds without fields here carry their `debug`
//!   text.
//! - `local.jsonl`: what the window measures rather than hears from a daemon, a
//!   JSON object per line with `t` and `kind`: the widgets' meters (`vitals`),
//!   usage reports (`usage`), git facts (`git`).
//!
//! The recording holds whatever the panes showed and the keys typed,
//! passwords included.

use std::{
	fs::{self, File},
	io::{self, BufWriter, Write as _},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	thread::JoinHandle,
	time::Duration,
};

use parking_lot::RwLock;
use serde::Serialize;
use serde_json::{Value, json};
use stencil_platform::Event;
use stencil_window::tap::{self, Tap, Tapped};
use web_time::Instant;

use crate::{
	daemon::wire::{Reply, Request},
	session::hosts::HostId,
};

/// The directory's format, as `meta.json` names it.
pub const FORMAT: u32 = 1;
/// `frames.bin`'s first bytes.
const MAGIC: &[u8; 4] = b"TRF1";
/// How long written lines may wait in memory before the writer flushes
/// them: a process that ends without [`stop`] loses at most this much.
const FLUSH: Duration = Duration::from_secs(1);

/// Why a recording could not start or stop.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
	/// One is already under way.
	#[error("{}", stencil_i18n::tr!("cli.record.error_recording", detail = stencil_i18n::Arg::display(&_0.display())))]
	Recording(PathBuf),
	/// None is.
	#[error("{}", stencil_i18n::tr!("cli.record.error_idle"))]
	Idle,
	/// The directory or a file in it could not be written.
	#[error("{path}: {source}")]
	Write {
		/// The file.
		path:   PathBuf,
		/// What went wrong.
		source: io::Error,
	},
	/// The writer thread could not start.
	#[error("{}", stencil_i18n::tr!("cli.record.error_thread", detail = stencil_i18n::Arg::display(_0)))]
	Thread(io::Error),
}

/// The session as the window holds it when a recording starts, gathered on
/// its thread ([`crate::session::Session::recording_start`]).
pub struct Start {
	/// `meta.json`'s window fields: viewport, scale, appearance, settings.
	pub window: Value,
	/// `hosts.json`.
	pub hosts:  Vec<StartHost>,
	/// Each pane's mirror.
	pub panes:  Vec<StartPane>,
}

/// A host in `hosts.json`.
#[derive(Debug, Serialize)]
pub struct StartHost {
	/// Its slot (the top byte of its panes' ids).
	pub host:      HostId,
	/// What the views call it.
	pub name:      String,
	/// Where it is.
	pub address:   String,
	/// The client number its messages carry in `frames.bin`; `None` while
	/// it has no connection.
	pub client:    Option<u64>,
	/// Its daemon's protocol level, while connected.
	pub level:     Option<u32>,
	/// The id its next block takes (daemon numbering): a replay's window
	/// numbers the blocks it opens as the recorded one did, so the
	/// daemon's replies about them find them.
	pub next:      u64,
	/// The structure the window last published to it (JSON text).
	pub structure: String,
}

/// A pane's mirror when a recording starts.
pub struct StartPane {
	/// Its id, as the window numbers it (host slot in the top byte).
	pub id:      u64,
	/// Its host's slot.
	pub host:    HostId,
	/// Its id at its daemon.
	pub native:  u64,
	/// What its header shows.
	pub title:   String,
	/// Its working directory.
	pub cwd:     PathBuf,
	/// Its grid.
	pub cols:    usize,
	/// Its grid.
	pub rows:    usize,
	/// Its program's exit status, if it exited.
	pub exited:  Option<i32>,
	/// [`stencil_term::Screen::save`].
	pub screen:  Vec<u8>,
	/// [`stencil_term::Screen::save_history`].
	pub history: Vec<u8>,
	/// Its daemon, when that saves panes whole: the start's screen and
	/// scrollback come from it instead.
	pub daemon:  Option<crate::daemon::client::Client>,
}

/// What a recording under way reports (the view's `state`).
#[derive(Debug, Clone, Serialize)]
pub struct Status {
	/// Its directory.
	pub dir:    PathBuf,
	/// Milliseconds since it started.
	pub ms:     u64,
	/// Daemon messages so far.
	pub frames: u64,
	/// Their payloads' bytes.
	pub bytes:  u64,
	/// Input events and resizes so far.
	pub inputs: u64,
}

/// What the writer thread takes.
enum Entry {
	/// A daemon message.
	Frame { t: u64, client: u64, out: bool, payload: Vec<u8> },
	/// A line of `input.jsonl`.
	Input(String),
	/// A line of `local.jsonl`.
	Local(String),
}

/// Running totals, shared with [`Status`].
#[derive(Default)]
struct Counts {
	frames: AtomicU64,
	bytes:  AtomicU64,
	inputs: AtomicU64,
}

/// The recording under way.
struct Active {
	dir:    PathBuf,
	start:  Instant,
	tx:     flume::Sender<Entry>,
	counts: Arc<Counts>,
	writer: JoinHandle<io::Result<()>>,
	/// The thread replacing the start's panes with their daemons' saves.
	saver:  JoinHandle<io::Result<()>>,
	/// `meta.json` as written at the start, which [`stop`] completes.
	meta:   Value,
}

/// Whether a recording is under way (the hot paths' only cost otherwise).
static ON: AtomicBool = AtomicBool::new(false);
/// The recording under way.
static ACTIVE: RwLock<Option<Active>> = RwLock::new(None);
/// The next daemon client's number.
static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);

/// A new daemon client's number in `frames.bin` (unique in this process,
/// kept across the client's reconnects).
pub fn client_number() -> u64 {
	NEXT_CLIENT.fetch_add(1, Ordering::Relaxed)
}

/// Where a recording goes when `tern record` names no directory:
/// `recordings/<UTC time>` in the user's state directory; `None` where
/// there is none (the web).
#[cfg_attr(wasm, expect(clippy::missing_const_for_fn, reason = "native reads the state directory"))]
pub fn default_dir() -> Option<PathBuf> {
	#[cfg(wasm)]
	return None;
	#[cfg(native)]
	{
		let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
		Some(crate::daemon::state_dir()?.join("recordings").join(stamp))
	}
}

/// Starts recording into `dir` (made if missing; it must hold no recording)
/// from `start`, the session as the window holds it now.
///
/// # Errors
/// [`RecordError::Recording`] while one is under way, [`RecordError::Write`]
/// when `dir` or its start files cannot be written, [`RecordError::Thread`]
/// when the writer cannot start.
pub fn start(dir: &Path, start: Start) -> Result<(), RecordError> {
	let mut active = ACTIVE.write();
	if let Some(on) = &*active {
		return Err(RecordError::Recording(on.dir.clone()));
	}
	let begun = Instant::now();
	let write = |path: PathBuf, bytes: &[u8]| {
		fs::write(&path, bytes).map_err(|source| RecordError::Write { path, source })
	};
	let starts = dir.join("start");
	fs::create_dir_all(&starts)
		.map_err(|source| RecordError::Write { path: starts.clone(), source })?;
	if dir.join("meta.json").exists() {
		return Err(RecordError::Write {
			path:   dir.join("meta.json"),
			source: io::Error::new(
				io::ErrorKind::AlreadyExists,
				stencil_i18n::tr!("cli.record.a_recording_is_there_already").into_owned(),
			),
		});
	}
	// The mirrors now, which the saver replaces with their daemons' saves.
	for pane in &start.panes {
		write(starts.join(format!("{}.screen", pane.id)), &pane.screen)?;
		write(starts.join(format!("{}.history", pane.id)), &pane.history)?;
	}
	let listed: Vec<Value> = start.panes.iter().map(|p| pane_json(p, None)).collect();
	write(starts.join("panes.json"), &pretty(&json!(listed)))?;
	write(dir.join("hosts.json"), &pretty(&json!(start.hosts)))?;
	let meta = json!({
		"format": FORMAT,
		"tern": crate::VERSION,
		"commit": crate::commit(),
		"os": std::env::consts::OS,
		"started": jiff::Timestamp::now().to_string(),
		"window": start.window,
	});
	write(dir.join("meta.json"), &pretty(&meta))?;
	let open = |name: &str| -> Result<BufWriter<File>, RecordError> {
		let path = dir.join(name);
		File::create(&path)
			.map(BufWriter::new)
			.map_err(|source| RecordError::Write { path, source })
	};
	let mut frames = open("frames.bin")?;
	frames
		.write_all(MAGIC)
		.map_err(|source| RecordError::Write { path: dir.join("frames.bin"), source })?;
	let (input, local) = (open("input.jsonl")?, open("local.jsonl")?);
	let (tx, rx) = flume::unbounded();
	let counts = Arc::new(Counts::default());
	let writer = stencil_thread::Builder::new("tern-record", stencil_thread::Qos::Utility)
		.spawn(move || write_out(&rx, frames, input, local))
		.map_err(RecordError::Thread)?;
	let panes = start.panes;
	let saver = stencil_thread::Builder::new("tern-record-start", stencil_thread::Qos::Utility)
		.spawn(move || save_whole(&starts, panes))
		.map_err(RecordError::Thread)?;
	let taps = tx.clone();
	let tapped = Arc::clone(&counts);
	tap::install(Some(Box::new(move |tap: Tap| {
		let t = micros(begun, tap.at);
		tapped.inputs.fetch_add(1, Ordering::Relaxed);
		let _ = taps.send(Entry::Input(input_line(t, &tap).to_string()));
	})));
	*active = Some(Active { dir: dir.to_path_buf(), start: begun, tx, counts, writer, saver, meta });
	ON.store(true, Ordering::Release);
	tracing::info!(dir = %dir.display(), "recording started");
	Ok(())
}

/// Stops the recording under way, once everything it took is written, and
/// completes its `meta.json`; its directory.
///
/// # Errors
/// [`RecordError::Idle`] when none is under way, [`RecordError::Write`] when
/// its files could not all be written.
pub fn stop() -> Result<PathBuf, RecordError> {
	ON.store(false, Ordering::Release);
	tap::install(None);
	let Some(Active { dir, start, tx, counts, writer, saver, mut meta }) = ACTIVE.write().take()
	else {
		return Err(RecordError::Idle);
	};
	drop(tx);
	let joined = |thread: JoinHandle<io::Result<()>>| {
		thread.join().unwrap_or_else(|_| {
			Err(io::Error::other(
				stencil_i18n::tr!("cli.record.a_recording_thread_panicked").into_owned(),
			))
		})
	};
	let (saved, written) = (joined(saver), joined(writer));
	saved
		.and(written)
		.map_err(|source| RecordError::Write { path: dir.clone(), source })?;
	meta["stopped"] = json!(jiff::Timestamp::now().to_string());
	meta["ms"] = json!(micros(start, Instant::now()) / 1000);
	meta["frames"] = json!(counts.frames.load(Ordering::Relaxed));
	meta["frame_bytes"] = json!(counts.bytes.load(Ordering::Relaxed));
	meta["inputs"] = json!(counts.inputs.load(Ordering::Relaxed));
	let path = dir.join("meta.json");
	fs::write(&path, pretty(&meta)).map_err(|source| RecordError::Write { path, source })?;
	tracing::info!(dir = %dir.display(), "recording stopped");
	Ok(dir)
}

/// The recording under way, if any.
pub fn status() -> Option<Status> {
	let active = ACTIVE.read();
	let on = active.as_ref()?;
	Some(Status {
		dir:    on.dir.clone(),
		ms:     micros(on.start, Instant::now()) / 1000,
		frames: on.counts.frames.load(Ordering::Relaxed),
		bytes:  on.counts.bytes.load(Ordering::Relaxed),
		inputs: on.counts.inputs.load(Ordering::Relaxed),
	})
}

/// Records reply `reply` that client `client`'s daemon sent (but the
/// recording's own pane saves, which `start/` holds).
pub fn reply(client: u64, reply: &Reply) {
	if ON.load(Ordering::Acquire) && !matches!(reply, Reply::PaneSaved { .. }) {
		let encoded = match *reply {
			Reply::Synced { pane, seq, lines, replayed, gone, generation, child_pid: Some(_) } => {
				// Replaying a recording does not bring its processes back.
				Reply::Synced { pane, seq, lines, replayed, gone, generation, child_pid: None }.encode()
			},
			_ => reply.encode(),
		};
		frame(client, false, encoded);
	}
}

/// Records request `request` that client `client` sent its daemon (but the
/// recording's own pane saves).
pub fn request(client: u64, request: &Request) {
	if ON.load(Ordering::Acquire) && !matches!(request, Request::PaneSave { .. }) {
		frame(client, true, request.encode());
	}
}

/// `start/panes.json`'s entry for `pane`, saved by its daemon as `saved`
/// says, else as the window held it.
fn pane_json(pane: &StartPane, saved: Option<&crate::daemon::client::SavedPane>) -> Value {
	let (cols, rows, exited) = saved.map_or((pane.cols, pane.rows, pane.exited), |s| {
		(usize::from(s.cols), usize::from(s.rows), s.exited)
	});
	json!({
		"id": pane.id.to_string(), "host": pane.host, "native": pane.native.to_string(),
		"title": pane.title, "cwd": pane.cwd, "cols": cols, "rows": rows, "exited": exited,
		"keep_open": saved.is_some_and(|s| s.keep_open),
		"saved": if saved.is_some() { "daemon" } else { "window" },
	})
}

/// The saver thread: has each pane's daemon, where it can, save the pane
/// whole into `starts`, then lists them all in `panes.json`.
fn save_whole(starts: &Path, panes: Vec<StartPane>) -> io::Result<()> {
	let mut listed = Vec::with_capacity(panes.len());
	for pane in &panes {
		let saved = pane.daemon.as_ref().and_then(|daemon| {
			daemon
				.pane_save(pane.native)
				.inspect_err(
					|error| tracing::warn!(pane = pane.id, %error, "recording: pane not saved"),
				)
				.ok()
		});
		if let Some(saved) = &saved {
			fs::write(starts.join(format!("{}.screen", pane.id)), &saved.screen)?;
			fs::write(starts.join(format!("{}.history", pane.id)), &saved.history)?;
		}
		listed.push(pane_json(pane, saved.as_ref()));
	}
	fs::write(starts.join("panes.json"), pretty(&json!(listed)))
}

/// Records a sample of host `host`'s meters.
pub fn vitals(host: HostId, sample: &stencil_procs::Vitals) {
	local(|| json!({ "kind": "vitals", "host": host, "sample": sample }));
}

/// Records a usage run's outcome.
pub fn usage(outcome: &Result<crate::usage::Report, crate::daemon::omp::OmpFailure>) {
	local(|| match outcome {
		Ok(report) => json!({ "kind": "usage", "debug": format!("{report:?}") }),
		Err(why) => json!({ "kind": "usage", "failed": crate::usage::why(why) }),
	});
}

/// Records what the git reader found in `dir`.
pub fn git(dir: &Path, checkout: &impl std::fmt::Debug) {
	local(|| json!({ "kind": "git", "dir": dir, "debug": format!("{checkout:?}") }));
}

/// Hands a daemon message to the writer.
fn frame(client: u64, out: bool, payload: Vec<u8>) {
	let active = ACTIVE.read();
	let Some(on) = &*active else {
		return;
	};
	on.counts.frames.fetch_add(1, Ordering::Relaxed);
	on.counts
		.bytes
		.fetch_add(payload.len() as u64, Ordering::Relaxed);
	let t = micros(on.start, Instant::now());
	let _ = on.tx.send(Entry::Frame { t, client, out, payload });
}

/// Hands the `local.jsonl` line `line` builds (its `t` added) to the writer.
fn local(line: impl FnOnce() -> Value) {
	if !ON.load(Ordering::Acquire) {
		return;
	}
	let active = ACTIVE.read();
	let Some(on) = &*active else {
		return;
	};
	let mut value = line();
	value["t"] = json!(micros(on.start, Instant::now()));
	let _ = on.tx.send(Entry::Local(value.to_string()));
}

/// The writer thread: writes what comes until every sender is gone,
/// flushing at least every [`FLUSH`].
fn write_out(
	rx: &flume::Receiver<Entry>,
	mut frames: BufWriter<File>,
	mut input: BufWriter<File>,
	mut local: BufWriter<File>,
) -> io::Result<()> {
	loop {
		match rx.recv_timeout(FLUSH) {
			Ok(Entry::Frame { t, client, out, payload }) => {
				let len = u32::try_from(payload.len()).map_err(io::Error::other)?;
				frames.write_all(&t.to_le_bytes())?;
				frames.write_all(&client.to_le_bytes())?;
				frames.write_all(&[u8::from(out)])?;
				frames.write_all(&len.to_le_bytes())?;
				frames.write_all(&payload)?;
			},
			Ok(Entry::Input(line)) => writeln!(input, "{line}")?,
			Ok(Entry::Local(line)) => writeln!(local, "{line}")?,
			Err(flume::RecvTimeoutError::Timeout) => {
				frames.flush()?;
				input.flush()?;
				local.flush()?;
			},
			Err(flume::RecvTimeoutError::Disconnected) => break,
		}
	}
	frames.flush()?;
	input.flush()?;
	local.flush()
}

/// Microseconds from `start` to `at`.
fn micros(start: Instant, at: Instant) -> u64 {
	u64::try_from(at.saturating_duration_since(start).as_micros()).unwrap_or(u64::MAX)
}

/// `value` as indented JSON.
fn pretty(value: &Value) -> Vec<u8> {
	serde_json::to_vec_pretty(value).unwrap_or_default()
}

/// `input.jsonl`'s line for `tap`, `t` µs into the recording.
fn input_line(t: u64, tap: &Tap) -> Value {
	let mut line = match &tap.what {
		Tapped::Resized { w, h, scale } => {
			json!({ "kind": "resized", "w": w, "h": h, "scale": scale })
		},
		Tapped::Event { event, injected } => {
			let mut line = event_json(event);
			line["injected"] = json!(injected);
			line
		},
	};
	line["t"] = json!(t);
	line["window"] = json!(tap.window);
	line
}

/// Platform event `event` as JSON: its kind and every field, for the kinds
/// a session's input is made of; any other kind with its `debug` text.
fn event_json(event: &Event) -> Value {
	let pos = |p: &stencil_platform::Vec2| json!([p.x, p.y]);
	let mods = |m: &stencil_platform::Modifiers| {
		json!({
			"shift": m.shift, "secondary": m.secondary, "alt": m.alt,
			"primary": m.primary, "alt_right": m.alt_right,
		})
	};
	let pointer = |p: &stencil_platform::Pointer| {
		json!({
			"kind": format!("{:?}", p.kind), "id": p.id, "pressure": p.pressure, "tilt": p.tilt,
			"primary": p.primary, "eraser": p.eraser, "activating": p.activating,
		})
	};
	let debug = |v: &dyn std::fmt::Debug| format!("{v:?}");
	match event {
		Event::PointerDown { pos: p, button, clicks, pointer: who, mods: m } => json!({
			"kind": "pointer-down", "pos": pos(p), "button": debug(button), "clicks": clicks,
			"pointer": pointer(who), "mods": mods(m),
		}),
		Event::PointerUp { pos: p, button, pointer: who, mods: m } => json!({
			"kind": "pointer-up", "pos": pos(p), "button": debug(button),
			"pointer": pointer(who), "mods": mods(m),
		}),
		Event::PointerMove { pos: p, pressed, pointer: who, mods: m } => json!({
			"kind": "pointer-move", "pos": pos(p), "pressed": pressed,
			"pointer": pointer(who), "mods": mods(m),
		}),
		Event::PointerCancel { id } => json!({ "kind": "pointer-cancel", "id": id }),
		Event::PointerLeave => json!({ "kind": "pointer-leave" }),
		Event::Scroll { pos: p, dx, dy, precise, phase, momentum, mods: m } => json!({
			"kind": "scroll", "pos": pos(p), "dx": dx, "dy": dy, "precise": precise,
			"phase": debug(phase), "momentum": debug(momentum), "mods": mods(m),
		}),
		Event::Magnify { pos: p, delta, phase } => {
			json!({ "kind": "magnify", "pos": pos(p), "delta": delta, "phase": debug(phase) })
		},
		Event::Rotate { pos: p, degrees, phase } => {
			json!({ "kind": "rotate", "pos": pos(p), "degrees": degrees, "phase": debug(phase) })
		},
		Event::SmartMagnify { pos: p } => json!({ "kind": "smart-magnify", "pos": pos(p) }),
		Event::Swipe { pos: p, direction } => {
			json!({ "kind": "swipe", "pos": pos(p), "direction": debug(direction) })
		},
		Event::FingerSwipe { pos: p, dx, dy, phase } => json!({
			"kind": "finger-swipe", "pos": pos(p), "dx": dx, "dy": dy, "phase": debug(phase),
		}),
		Event::Pressure { pos: p, stage, pressure } => {
			json!({ "kind": "pressure", "pos": pos(p), "stage": stage, "pressure": pressure })
		},
		Event::Key { key, code, unshifted, chars, mods: m, repeat, down } => json!({
			"kind": "key", "key": debug(key), "code": code.name(), "unshifted": unshifted,
			"chars": chars, "mods": mods(m), "repeat": repeat, "down": down,
		}),
		Event::Text(text) => json!({ "kind": "text", "text": text }),
		Event::Preedit { text, cursor } => {
			json!({ "kind": "preedit", "text": text, "cursor": cursor })
		},
		Event::Command(command) => json!({ "kind": "command", "command": debug(command) }),
		Event::SelectText { anchor, focus } => {
			json!({ "kind": "select-text", "anchor": anchor, "focus": focus })
		},
		Event::WindowFocus(on) => json!({ "kind": "window-focus", "on": on }),
		Event::Fullscreen(on) => json!({ "kind": "fullscreen", "on": on }),
		Event::Appearance { dark } => json!({ "kind": "appearance", "dark": dark }),
		Event::WindowMoved => json!({ "kind": "window-moved" }),
		Event::CloseRequested => json!({ "kind": "close-requested" }),
		Event::Menu(id) => json!({ "kind": "menu", "id": id }),
		other => json!({ "kind": "other", "debug": debug(other) }),
	}
}
