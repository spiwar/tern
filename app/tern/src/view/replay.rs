//! `session-replay DIR`: a `tern record` recording ([`crate::record`])
//! played back in this window, headless, as the bench replays sessions
//! (`tools/tern/omp-bench.ts replay`).
//!
//! Each host the recording heard from becomes a host of this window
//! ([`Session::attach_client`](crate::session::Session::attach_client)) whose
//! client answers from the recording instead of a daemon
//! ([`Client::replaying`]): first every pane of `start/` (its screen, its
//! whole scrollback and that it is in sync, so the window asks for
//! nothing), then the replies of `frames.bin` as their time comes on the
//! document clock ([`pump`]), so a scenario's `wait`s play them as they came.
//! The replies that answered the recorded window's own requests for screens
//! and scrollback pages are left out (this window asked for none), and so
//! are those that would act on the process (quit, relaunch, relayed control
//! lines). The input the recording took is the scenario's: the bench turns
//! `input.jsonl` into scenario lines.

use std::{
	collections::{HashMap, VecDeque},
	path::{Path, PathBuf},
};

mod film;
use bytes::Bytes;
pub(super) use film::film_session;
use serde::Deserialize;
use stencil_i18n::tr;

use super::Tern;
use crate::{
	daemon::{
		client::{Client, Welcome},
		identity::Identity,
		wire::{self, Reply},
	},
	session::hosts::{HostId, host_of, native, tagged},
};

/// Recordings playing back, each host's replies in time order.
#[derive(Default)]
pub struct Replays {
	/// The hosts with replies still to come.
	hosts: Vec<Replayed>,
	/// Document time (ms) the recording started at.
	start: f64,
	/// When the pending [`pump`] timer fires (document ms).
	wake:  Option<f64>,
}

/// One recorded host's replies.
struct Replayed {
	/// Its stand-in client.
	client: Client,
	/// Its replies not given yet: ms since the recording started, reply.
	queue:  VecDeque<(f64, Reply)>,
}

/// A host of `hosts.json`.
#[derive(Deserialize)]
struct HostEntry {
	host:      HostId,
	name:      String,
	address:   String,
	client:    Option<u64>,
	#[serde(default)]
	level:     Option<u32>,
	#[serde(default)]
	next:      Option<u64>,
	structure: String,
}

/// A pane of `start/panes.json`; a recording from before panes were saved
/// whole names neither its host nor whether it stays open.
#[derive(Deserialize)]
struct PaneEntry {
	id:        String,
	cols:      u16,
	rows:      u16,
	#[serde(default)]
	exited:    Option<i32>,
	#[serde(default)]
	keep_open: bool,
}

/// Starts playing back the recording in `dir`: attaches its hosts with
/// their panes as they started, then gives each its replies on time.
///
/// # Errors
/// What of the recording cannot be read, or a host that cannot attach.
pub fn start(app: &mut Tern, dir: &Path) -> Result<(), String> {
	let read = |path: PathBuf| std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()));
	let hosts: Vec<HostEntry> = serde_json::from_slice(&read(dir.join("hosts.json"))?)
		.map_err(|e| format!("hosts.json: {e}"))?;
	let panes: Vec<PaneEntry> = serde_json::from_slice(&read(dir.join("start").join("panes.json"))?)
		.map_err(|e| format!("start/panes.json: {e}"))?;
	let mut queues = replies(&read(dir.join("frames.bin"))?)?;
	let mut replayed = Vec::new();
	// Host IDs are local to the window; translate the recording's focus
	// before restoring it, once all hosts have attached.
	let focused = std::fs::read(dir.join("meta.json"))
		.ok()
		.and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
		.and_then(|meta| meta["window"]["focused"].as_str()?.parse::<u64>().ok());
	let mut restore = None;
	for host in hosts.into_iter().filter(|h| !h.structure.is_empty()) {
		let Some(number) = host.client else {
			continue;
		};
		let level = host.level.unwrap_or(wire::VERSION);
		let client = Client::replaying(level);
		let mut ids = 0;
		for pane in &panes {
			let id: u64 = pane
				.id
				.parse()
				.map_err(|_| "invalid pane ID in start/panes.json")?;
			if host_of(id) != host.host {
				continue;
			}
			let at = native(id);
			ids = ids.max(at + 1);
			let screen = read(dir.join("start").join(format!("{}.screen", pane.id)))?;
			let history = read(dir.join("start").join(format!("{}.history", pane.id)))?;
			let (cols, rows) = (pane.cols, pane.rows);
			let (exited, keep_open) = (pane.exited, pane.keep_open);
			client.replay(Reply::Snapshot {
				pane: at,
				cols,
				rows,
				exited,
				keep_open,
				screen: Bytes::from(screen),
				instance: 0,
				restart_id: 0,
			});
			let bytes = Bytes::from(history);
			client.replay(Reply::History {
				pane: at,
				cols,
				bytes,
				top: 0,
				more: false,
				generation: 0,
				request: 0,
			});
			let synced = Reply::Synced {
				pane:       at,
				seq:        0,
				lines:      0,
				replayed:   false,
				gone:       false,
				generation: 0,
				child_pid:  None,
			};
			client.replay(synced);
		}
		let welcome = Welcome {
			ids:      host.next.unwrap_or(ids),
			layout:   Some(host.structure),
			identity: Identity { hops: Vec::new() },
			conn:     1,
			build:    None,
			version:  level,
			plugins:  None,
			window:   Some(String::new()),
		};
		let address = if host.address.is_empty() {
			format!("replay@{}", host.name.replace(char::is_whitespace, "-"))
		} else {
			host.address
		};
		let attached = app
			.session
			.attach_client(&address, client.clone(), welcome)?;
		if let Some(id) = focused.filter(|&id| host_of(id) == host.host) {
			restore = Some(tagged(attached, native(id)));
		}
		let queue = queues.remove(&number).unwrap_or_default();
		replayed.push(Replayed { client, queue });
	}
	if replayed.is_empty() {
		return Err(format!("{}: no host with a recorded connection", dir.display()));
	}
	if let Some(id) = restore
		&& app.session.tab_of(id).is_some()
	{
		app.session.focus(id);
	}
	app.replays = Replays { hosts: replayed, start: app.ui.now, wake: None };
	pump(app);
	Ok(())
}

/// `frames.bin`'s replies ([`crate::record`] documents the layout) that the
/// playback gives, by the client they came to, each with its time (ms since
/// the recording started).
fn replies(bytes: &[u8]) -> Result<HashMap<u64, VecDeque<(f64, Reply)>>, String> {
	let torn = || tr!("stage.replay.frames_bin_cut_short").into_owned();
	let mut rest = bytes
		.strip_prefix(b"TRF1")
		.ok_or_else(|| tr!("stage.replay.not_a_recording").into_owned())?;
	let mut out: HashMap<u64, VecDeque<(f64, Reply)>> = HashMap::new();
	while !rest.is_empty() {
		let (t, after) = rest.split_first_chunk::<8>().ok_or_else(torn)?;
		let (client, after) = after.split_first_chunk::<8>().ok_or_else(torn)?;
		let (&[dir], after) = after.split_first_chunk::<1>().ok_or_else(torn)?;
		let (len, after) = after.split_first_chunk::<4>().ok_or_else(torn)?;
		let len = usize::try_from(u32::from_le_bytes(*len)).map_err(|e| e.to_string())?;
		let (payload, after) = after.split_at_checked(len).ok_or_else(torn)?;
		rest = after;
		if dir != 0 {
			continue;
		}
		let Some(reply) = Reply::decode(Bytes::copy_from_slice(payload))
			.ok()
			.filter(played)
		else {
			continue;
		};
		#[expect(clippy::cast_precision_loss, reason = "µs of a recording fit an f64 exactly")]
		let ms = u64::from_le_bytes(*t) as f64 / 1000.0;
		out.entry(u64::from_le_bytes(*client))
			.or_default()
			.push_back((ms, reply));
	}
	Ok(out)
}

/// Whether the playback gives `reply`: not the answers to the recorded
/// window's own screen, page and structure requests, nor what would quit,
/// relaunch or drive this process (a pane recording's clip would upload).
const fn played(reply: &Reply) -> bool {
	!matches!(
		reply,
		Reply::History { .. }
			| Reply::Synced { .. }
			| Reply::Welcome { .. }
			| Reply::PaneSaved { .. }
			| Reply::Recorded { .. }
			| Reply::LayoutSwapped { .. }
			| Reply::Quit
			| Reply::Relaunch
			| Reply::ControlCall { .. }
	)
}

/// Gives each replayed host the replies due by now, then sets a timer for
/// the next one due.
fn pump(app: &mut Tern) {
	let now = app.ui.now;
	let replays = &mut app.replays;
	if replays.wake.is_some_and(|w| w <= now) {
		replays.wake = None;
	}
	let start = replays.start;
	let mut given = false;
	let mut next: Option<f64> = None;
	replays.hosts.retain_mut(|host| {
		while let Some((_, reply)) = host.queue.pop_front_if(|(at, _)| start + *at <= now) {
			host.client.replay(reply);
			given = true;
		}
		let Some((at, _)) = host.queue.front() else {
			return false;
		};
		next = Some(next.map_or(start + at, |n: f64| n.min(start + at)));
		true
	});
	if let Some(due) = next
		&& replays.wake.is_none_or(|w| due < w)
	{
		replays.wake = Some(due);
		let root = app.stage.root();
		app.ui
			.after_for(root, due - now, |doc| super::defer_tracked(doc, pump));
	}
	if given {
		app.poll_and_render_screens();
	}
}
