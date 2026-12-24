//! `tmux -CC` clients in panes: tmux control mode, each tmux window a tab
//! of the window and each tmux pane a daemon pane of its own ([`Gateway`]).
//!
//! A pane's screen hands over what a `tmux -CC` client in it writes in
//! control mode ([`TmuxControl`]); from then on the pane is the session's
//! gateway. Commands go to the client as lines typed into the pane, and
//! each answers with exactly one `%begin` … `%end` block (flag 1) in the
//! order sent, so each records what its answer is for ([`Kind`]); what the
//! user types into the gateway goes nowhere but Escape, which detaches.
//!
//! The session's windows and panes are queried afresh on each change tmux
//! notifies. A tmux pane listed for the first time becomes a daemon pane
//! ([`CcPane`]) whose screen starts as `capture-pane` draws it, then takes
//! the pane's `%output`, and whose keys go back through `send-keys`
//! ([`CcLink`]); the sizes windows give it size the tmux window and pane.
//! Windows hear the session ([`Reply::TmuxCc`]) and show each window as a
//! tab.
//!
//! Control mode ends with `%exit` (a detach, the session gone) or with the
//! gateway's program: the panes end, the session going on in tmux, as a
//! tmux pane's daemon pane ends with it. A pane a window closes kills its
//! tmux pane ([`Daemon::cc_closed`]); the daemon stopping kills none.

use std::{
	collections::{BTreeMap, HashMap, VecDeque},
	io::Write as _,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Instant,
};

use stencil_term::{Inbox, Link, Terminal, TmuxControl};

use super::{
	Daemon, FollowedTmux, Note, Notes, Pane, Reply, attention::Attention, replay::Replay, wire,
};
use crate::{
	daemon::{
		tmux::{
			control::{self, Message, Notification, Parser},
			view::{self, Session},
		},
		wire::{TmuxCcPane, TmuxCcView, TmuxCcWindow},
	},
	layout::tmux::{Cell, Cuts},
	profile,
	session::shell_events::HandleTracker,
};

/// Lines of a tmux pane's history its daemon pane starts with.
const HISTORY: u32 = 2000;

/// What a command's answer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	/// Nothing: its answer is dropped.
	Ignored,
	/// `list-windows`.
	Windows,
	/// `list-panes -s`.
	Panes,
	/// `capture-pane` of tmux pane `%N`.
	Capture(u32),
	/// The cursor of tmux pane `%N`.
	Cursor(u32),
	/// `refresh-client -C` sizing window `@N`.
	Size(u32),
}

/// What a window asked of a tmux pane's daemon pane, for its gateway to
/// tell tmux ([`Note::TmuxCc`]).
pub(super) enum Ask {
	/// Keys typed or pasted.
	Keys(Vec<u8>),
	/// A size, in cells.
	Size(u16, u16),
}

/// A tmux pane's screen before its capture came: what its program wrote
/// meanwhile.
#[derive(Default)]
struct Start {
	/// The capture's lines, once they came.
	lines: Option<Vec<String>>,
	/// Output held until the capture is drawn.
	held:  Vec<u8>,
}

/// A pane a `tmux -CC` client runs in, and the session it controls.
pub(super) struct Gateway {
	/// Reads the client's lines.
	parser:     Parser,
	/// What each command sent and not answered yet is for, oldest first.
	kinds:      VecDeque<Kind>,
	/// What its queries answered.
	state:      Session,
	/// Daemon panes by tmux pane.
	panes:      BTreeMap<u32, u64>,
	/// Tmux panes whose screen waits for its capture.
	starting:   HashMap<u32, Start>,
	/// The sizes windows gave each tmux pane's daemon pane.
	wanted:     HashMap<u32, (u16, u16)>,
	/// The size last asked of each tmux window.
	sized:      HashMap<u32, (u16, u16)>,
	/// The size last asked of each tmux pane.
	pane_sized: HashMap<u32, (u16, u16)>,
	/// tmux refused per-window sizes (before 3.2): the client is sized
	/// whole.
	whole:      bool,
	/// A batch of queries is on its way.
	refreshing: bool,
	/// Something changed since that batch was sent.
	dirty:      bool,
	/// What its windows were told last ([`TmuxCcView`] JSON).
	told:       String,
	/// The window key its panes join: the gateway's.
	window:     String,
}

/// What makes a daemon pane show a tmux pane of a `tmux -CC` client's
/// session.
pub(super) struct CcPane {
	/// Its gateway pane.
	gateway:   u64,
	/// The tmux pane (`%N`'s number).
	tmux:      u32,
	/// Its tmux pane is gone, or control mode ended: its link reports an
	/// exit and kills nothing.
	gone:      Arc<AtomicBool>,
	/// Its program asked for bracketed paste.
	bracketed: Arc<AtomicBool>,
}

/// The link of a tmux pane's daemon pane: what it is asked goes to the
/// gateway, through the loop ([`Note::TmuxCc`]); tmux answers the
/// program's terminal queries itself.
struct CcLink {
	/// The loop.
	notes:     Arc<Notes>,
	/// The gateway pane.
	gateway:   u64,
	/// The tmux pane.
	pane:      u32,
	/// [`CcPane::gone`].
	gone:      Arc<AtomicBool>,
	/// [`CcPane::bracketed`].
	bracketed: Arc<AtomicBool>,
}

impl CcLink {
	/// Tells the gateway `ask`.
	fn ask(&self, ask: Ask) {
		self
			.notes
			.send(Note::TmuxCc { gateway: self.gateway, pane: self.pane, ask });
	}
}

impl Link for CcLink {
	fn write(&mut self, bytes: &[u8]) {
		self.ask(Ask::Keys(bytes.to_vec()));
	}

	fn resize(&mut self, cols: u16, rows: u16, _: u16, _: u16) {
		self.ask(Ask::Size(cols, rows));
	}

	fn paste(&mut self, text: &str, _: Vec<(String, Vec<u8>)>) {
		let bracketed = self.bracketed.load(Ordering::Relaxed);
		self.ask(Ask::Keys(stencil_term::encode_paste(text, bracketed)));
	}

	fn exit_status(&mut self) -> Option<i32> {
		self.gone.load(Ordering::Relaxed).then_some(0)
	}

	fn clear(&mut self) {}

	fn answers_surfaces(&self) -> bool {
		true
	}
}

impl Daemon {
	/// Pane `gateway`'s `tmux -CC` client wrote `heard` in control mode.
	pub(super) fn cc_heard(&mut self, gateway: u64, heard: Vec<TmuxControl>) {
		for control in heard {
			match control {
				TmuxControl::Begin => self.cc_begin(gateway),
				TmuxControl::Data(bytes) => {
					let mut messages = Vec::new();
					if let Some(gate) = self.watch.gates.get_mut(&gateway) {
						gate.parser.feed(&bytes, &mut messages);
					}
					for message in messages {
						self.cc_message(gateway, message);
					}
				},
				TmuxControl::End => self.cc_end(gateway),
			}
		}
		self.cc_tell(gateway);
	}

	/// Pane `gateway` entered control mode: no native status line over it
	/// any more, and the session is queried.
	fn cc_begin(&mut self, gateway: u64) {
		let Some(window) = self.panes.get(&gateway).map(|p| p.window.clone()) else {
			return;
		};
		self.cc_end(gateway);
		self.tmux_unhost(gateway);
		tracing::info!(pane = gateway, "tmux control mode began");
		self.watch.gates.insert(gateway, Gateway {
			parser: Parser::default(),
			kinds: VecDeque::new(),
			state: Session::default(),
			panes: BTreeMap::new(),
			starting: HashMap::new(),
			wanted: HashMap::new(),
			sized: HashMap::new(),
			pane_sized: HashMap::new(),
			whole: false,
			refreshing: false,
			dirty: false,
			told: String::new(),
			window,
		});
		self.cc_refresh(gateway);
	}

	/// Pane `gateway` left control mode, or ended: its tmux panes' daemon
	/// panes end and its windows hear so.
	pub(super) fn cc_end(&mut self, gateway: u64) {
		let Some(gate) = self.watch.gates.remove(&gateway) else {
			return;
		};
		tracing::info!(pane = gateway, panes = gate.panes.len(), "tmux control mode ended");
		for pane in gate.panes.values() {
			self.cc_gone(*pane);
		}
		let ended = Reply::TmuxCc { pane: gateway, view: String::new() };
		self.tell_pane_at(gateway, &ended, |level| level >= wire::TMUX_CC_LEVEL);
	}

	/// Daemon pane `pane`'s tmux pane is gone: it ends (the loop reaps it).
	fn cc_gone(&mut self, pane: u64) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		if let Some(cc) = &p.cc {
			cc.gone.store(true, Ordering::Relaxed);
			p.open = false;
		}
	}

	/// Whether pane `pane` runs a `tmux -CC` client in control mode.
	pub(super) fn is_gateway(&self, pane: u64) -> bool {
		self.watch.gates.contains_key(&pane)
	}

	/// Keys typed into gateway `gateway`: Escape detaches its client; the
	/// rest would be commands tmux answers out of turn, so they go nowhere.
	pub(super) fn cc_typed(&mut self, gateway: u64, bytes: &[u8]) {
		if bytes == b"\x1b" {
			self.cc_command(gateway, Kind::Ignored, "detach-client");
		}
	}

	/// Sends command `line` (one line) to gateway `gateway`'s client.
	fn cc_command(&mut self, gateway: u64, kind: Kind, line: &str) {
		let (Some(pane), Some(gate)) =
			(self.panes.get_mut(&gateway), self.watch.gates.get_mut(&gateway))
		else {
			return;
		};
		let mut bytes = Vec::with_capacity(line.len() + 1);
		bytes.extend_from_slice(line.as_bytes());
		bytes.push(b'\n');
		pane.term.write(&bytes);
		gate.kinds.push_back(kind);
	}

	/// One message of gateway `gateway`'s client.
	fn cc_message(&mut self, gateway: u64, message: Message) {
		match message {
			// The attach's own.
			Message::Block { ours: false, .. } => {},
			Message::Block { ours: true, ok, lines } => {
				let kind = self
					.watch
					.gates
					.get_mut(&gateway)
					.and_then(|g| g.kinds.pop_front())
					.unwrap_or(Kind::Ignored);
				self.cc_reply(gateway, kind, ok, lines);
			},
			Message::Output { pane, bytes } => self.cc_output(gateway, pane, bytes),
			Message::Notify(Notification::PaneMode) => {},
			Message::Notify(_) => self.cc_refresh(gateway),
			Message::Exit => self.cc_end(gateway),
		}
	}

	/// Queries gateway `gateway`'s session again: at once, or after the
	/// batch on its way.
	fn cc_refresh(&mut self, gateway: u64) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		if gate.refreshing {
			gate.dirty = true;
			return;
		}
		gate.refreshing = true;
		gate.dirty = false;
		self.cc_command(gateway, Kind::Windows, &view::own_windows_query());
		self.cc_command(gateway, Kind::Panes, &view::own_panes_query());
	}

	/// The answer to one of gateway `gateway`'s commands.
	fn cc_reply(&mut self, gateway: u64, kind: Kind, ok: bool, lines: Vec<String>) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		if !ok {
			tracing::debug!(pane = gateway, ?kind, error = %lines.join(" "), "tmux command failed");
		}
		match kind {
			Kind::Ignored => {},
			Kind::Windows => {
				if ok {
					gate.state.set_windows(&lines);
				}
			},
			Kind::Panes => {
				gate.refreshing = false;
				if ok {
					gate.state.set_panes(&lines);
					self.cc_fit(gateway);
				}
				if self.watch.gates.get(&gateway).is_some_and(|g| g.dirty) {
					self.cc_refresh(gateway);
				}
			},
			Kind::Capture(pane) => {
				if let Some(start) = gate.starting.get_mut(&pane) {
					start.lines = Some(if ok { lines } else { Vec::new() });
				}
			},
			Kind::Cursor(pane) => {
				let cursor = ok
					.then(|| {
						let (x, y) = lines.first()?.split_once(view::SEP)?;
						Some((x.parse::<u16>().ok()?, y.parse::<u16>().ok()?))
					})
					.flatten();
				self.cc_started(gateway, pane, cursor);
			},
			Kind::Size(window) => {
				if !ok && !gate.whole {
					// Older than per-window sizes: the client is sized whole.
					gate.whole = true;
					gate.sized.remove(&window);
					self.cc_size(gateway, window);
				}
			},
		}
	}

	/// Gateway `gateway`'s daemon panes as its panes listing has them: a
	/// tmux pane listed for the first time gets one, one no longer listed
	/// ends.
	fn cc_fit(&mut self, gateway: u64) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		let listed: Vec<(u32, u16, u16)> = gate
			.state
			.panes
			.iter()
			.map(|p| (p.id, p.width, p.height))
			.collect();
		let gone: Vec<u32> = gate
			.panes
			.keys()
			.copied()
			.filter(|tmux| !listed.iter().any(|&(id, ..)| id == *tmux))
			.collect();
		let mut ended = Vec::new();
		for tmux in gone {
			ended.extend(gate.panes.remove(&tmux));
			gate.starting.remove(&tmux);
			gate.wanted.remove(&tmux);
			gate.pane_sized.remove(&tmux);
		}
		let new: Vec<(u32, u16, u16)> = listed
			.into_iter()
			.filter(|(id, ..)| !gate.panes.contains_key(id))
			.collect();
		for pane in ended {
			self.cc_gone(pane);
		}
		for (tmux, cols, rows) in new {
			self.cc_pane(gateway, tmux, cols, rows);
		}
	}

	/// A daemon pane for tmux pane `%tmux` of gateway `gateway`'s session,
	/// at its size: its blank screen reaches the windows before the view
	/// naming it, and its capture is asked for.
	fn cc_pane(&mut self, gateway: u64, tmux: u32, cols: u16, rows: u16) {
		let Some(cwd) = self.panes.get(&gateway).map(|p| p.dir().to_path_buf()) else {
			return;
		};
		let pane = self.tmux_id();
		let config = profile::daemon_config(
			self.defaults.looks.theme,
			self.defaults.looks.scrollback,
			self.lenses_for(pane),
		);
		let mut screen = stencil_term::Screen::with_config(cols.max(1), rows.max(1), config);
		self.dress(&mut screen);
		let inbox = Inbox::new();
		let gone = Arc::new(AtomicBool::new(false));
		let bracketed = Arc::new(AtomicBool::new(false));
		let link = CcLink {
			notes: Arc::clone(&self.notes),
			gateway,
			pane: tmux,
			gone: Arc::clone(&gone),
			bracketed: Arc::clone(&bracketed),
		};
		let term = Terminal::remote(screen, link, &inbox);
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		gate.panes.insert(tmux, pane);
		gate.starting.insert(tmux, Start::default());
		let window = gate.window.clone();
		tracing::debug!(id = pane, gateway, tmux, cols, rows, "tmux pane shown");
		self.panes.insert(pane, Pane {
			term,
			open: true,
			exited: None,
			identity: self.local.clone(),
			cwd,
			program: String::from("tmux"),
			pixels: (0, 0),
			args: vec![format!("%{tmux}")],
			keep_open: false,
			prompt: None,
			wrote_at: Instant::now(),
			last_input_at: Instant::now(),
			window,
			handles: HandleTracker::new(),
			resume: Vec::new(),
			resume_file: None,
			typed: None,
			plugin: None,
			inbox: Some(inbox),
			running: None,
			cut_off: None,
			moved_to: None,
			tmux: FollowedTmux::default(),
			password: None,
			shadow: None,
			cc: Some(CcPane { gateway, tmux, gone, bracketed }),
			limits: None,
			seq: 0,
			sent: Replay::default(),
			attention: Attention::new(),
			state_dirty: false,
			persisted: false,
			sleep: super::Sleep::Awake,
			keep_awake: false,
			instance: 1,
			last_cpu: None,
		});
		self.announce(pane, None, |_| true);
		self.sync_panes();
		let capture = format!("capture-pane -p -e -C -t %{tmux} -S -{HISTORY}");
		self.cc_command(gateway, Kind::Capture(tmux), &capture);
		let cursor = view::cursor_query(tmux);
		self.cc_command(gateway, Kind::Cursor(tmux), &cursor);
	}

	/// Tmux pane `%tmux`'s capture and cursor (`cursor`) came: its screen
	/// draws the capture, the cursor where tmux has it among the last rows
	/// (tmux's screen), then what its program wrote meanwhile.
	fn cc_started(&mut self, gateway: u64, tmux: u32, cursor: Option<(u16, u16)>) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		let (Some(start), Some(&pane)) = (gate.starting.remove(&tmux), gate.panes.get(&tmux)) else {
			return;
		};
		let tmux_rows = gate.state.pane(tmux).map_or(0, |p| usize::from(p.height));
		let Some(rows) = self
			.panes
			.get(&pane)
			.map(|p| usize::from(p.term.screen().rows()))
		else {
			return;
		};
		let lines = start.lines.unwrap_or_default();
		let mut bytes = Vec::new();
		for (at, line) in lines.iter().enumerate() {
			if at > 0 {
				bytes.extend_from_slice(b"\r\n");
			}
			bytes.extend(unescape_capture(line.as_bytes()));
		}
		bytes.extend_from_slice(b"\x1b[0m");
		if let Some((x, y)) = cursor {
			let top = lines.len().min(rows).saturating_sub(tmux_rows);
			let _ = write!(bytes, "\x1b[{};{}H", top + usize::from(y) + 1, usize::from(x) + 1);
		}
		bytes.extend_from_slice(&start.held);
		self.cc_feed(pane, &bytes);
	}

	/// Tmux pane `%tmux` of gateway `gateway`'s session wrote `bytes`: to
	/// its daemon pane, held while its screen waits for its capture.
	fn cc_output(&mut self, gateway: u64, tmux: u32, bytes: Vec<u8>) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		if let Some(start) = gate.starting.get_mut(&tmux) {
			start.held.extend_from_slice(&bytes);
			return;
		}
		// A pane not listed yet: its capture will draw it.
		if let Some(&pane) = gate.panes.get(&tmux) {
			self.cc_feed(pane, &bytes);
		}
	}

	/// Daemon pane `pane`'s tmux pane wrote `bytes`.
	fn cc_feed(&mut self, pane: u64, bytes: &[u8]) {
		let Some(p) = self.panes.get_mut(&pane) else {
			return;
		};
		if let Some(inbox) = &p.inbox {
			inbox.push(bytes);
		}
		self.output(pane);
		if let Some(p) = self.panes.get(&pane)
			&& let Some(cc) = &p.cc
		{
			let on = p.term.screen().bracketed_paste();
			cc.bracketed.store(on, Ordering::Relaxed);
		}
	}

	/// A window asked `ask` of tmux pane `%tmux`'s daemon pane
	/// ([`Note::TmuxCc`]).
	pub(super) fn cc_asked(&mut self, gateway: u64, tmux: u32, ask: Ask) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		match ask {
			Ask::Keys(bytes) => {
				for line in control::send_keys_lines(tmux, &bytes) {
					self.cc_command(gateway, Kind::Ignored, &line);
				}
			},
			Ask::Size(cols, rows) => {
				gate.wanted.insert(tmux, (cols, rows));
				if let Some(window) = gate.state.pane(tmux).map(|p| p.window) {
					self.cc_size(gateway, window);
				}
			},
		}
	}

	/// A window closed pane `pane` ([`wire::Request::Kill`]): when it shows
	/// a tmux pane still there, that pane is killed too.
	pub(super) fn cc_closed(&mut self, pane: u64) {
		let Some(cc) = self.panes.get(&pane).and_then(|p| p.cc.as_ref()) else {
			return;
		};
		if cc.gone.swap(true, Ordering::Relaxed) {
			return;
		}
		let (gateway, tmux) = (cc.gateway, cc.tmux);
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		gate.panes.remove(&tmux);
		gate.starting.remove(&tmux);
		gate.wanted.remove(&tmux);
		gate.pane_sized.remove(&tmux);
		self.cc_command(gateway, Kind::Ignored, &format!("kill-pane -t %{tmux}"));
	}

	/// Sizes tmux window `@window` so its panes take the sizes windows gave
	/// their daemon panes: the window as its cuts add them up, then each
	/// pane of a split window.
	fn cc_size(&mut self, gateway: u64, window: u32) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		let panes: Vec<view::Pane> = gate
			.state
			.panes
			.iter()
			.filter(|p| p.window == window)
			.copied()
			.collect();
		let cells: Vec<Cell> = panes
			.iter()
			.map(|p| Cell { left: p.left, top: p.top, cols: p.width, rows: p.height })
			.collect();
		let Some(cuts) = Cuts::of(&cells) else {
			return;
		};
		let wanted: Vec<Option<(u16, u16)>> = panes
			.iter()
			.map(|p| gate.wanted.get(&p.id).copied())
			.collect();
		let size = |at: usize| wanted[at].unwrap_or((panes[at].width, panes[at].height));
		let (cols, rows) = cuts.size(&size);
		let mut lines = Vec::new();
		if gate.sized.get(&window) != Some(&(cols, rows)) {
			gate.sized.insert(window, (cols, rows));
			let line = if gate.whole {
				format!("refresh-client -C {cols}x{rows}")
			} else {
				format!("refresh-client -C @{window}:{cols}x{rows}")
			};
			lines.push((Kind::Size(window), line));
		}
		let zoomed = gate
			.state
			.windows
			.iter()
			.any(|w| w.id == window && w.zoomed);
		if panes.len() > 1 && !zoomed {
			for (at, p) in panes.iter().enumerate() {
				let Some(want) = wanted[at] else {
					continue;
				};
				if gate.pane_sized.get(&p.id) != Some(&want) {
					gate.pane_sized.insert(p.id, want);
					let (cols, rows) = want;
					let line = format!("resize-pane -t %{} -x {cols} -y {rows}", p.id);
					lines.push((Kind::Ignored, line));
				}
			}
		}
		for (kind, line) in lines {
			self.cc_command(gateway, kind, &line);
		}
	}

	/// Tells gateway `gateway`'s windows its session when it changed.
	fn cc_tell(&mut self, gateway: u64) {
		let Some(gate) = self.watch.gates.get_mut(&gateway) else {
			return;
		};
		let view = cc_view(&gate.state, &gate.panes);
		let Ok(json) = serde_json::to_string(&view) else {
			return;
		};
		if json == gate.told {
			return;
		}
		gate.told.clone_from(&json);
		let reply = Reply::TmuxCc { pane: gateway, view: json };
		self.tell_pane_at(gateway, &reply, |level| level >= wire::TMUX_CC_LEVEL);
	}

	/// What each gateway among the panes a window of `key` sees controls,
	/// for that window saying hello.
	pub(super) fn cc_views_of(&self, key: &super::KeyState) -> Vec<Reply> {
		self
			.watch
			.gates
			.iter()
			.filter(|(pane, _)| self.panes.get(pane).is_some_and(|p| key.sees(&p.window)))
			.filter(|(_, gate)| !gate.told.is_empty())
			.map(|(&pane, gate)| Reply::TmuxCc { pane, view: gate.told.clone() })
			.collect()
	}
}

/// The session `state` as windows show it: each window with its panes
/// that have daemon panes (`panes`: by tmux pane).
fn cc_view(state: &Session, panes: &BTreeMap<u32, u64>) -> TmuxCcView {
	let windows = state
		.windows
		.iter()
		.filter_map(|w| {
			let shown: Vec<TmuxCcPane> = state
				.panes
				.iter()
				.filter(|p| p.window == w.id)
				.filter_map(|p| {
					Some(TmuxCcPane {
						pane:   *panes.get(&p.id)?,
						left:   p.left,
						top:    p.top,
						cols:   p.width,
						rows:   p.height,
						active: p.active,
					})
				})
				.collect();
			(!shown.is_empty()).then(|| TmuxCcWindow {
				id:     w.id,
				name:   w.name.clone(),
				active: w.active,
				zoomed: w.zoomed,
				panes:  shown,
			})
		})
		.collect();
	TmuxCcView { windows }
}

/// A `capture-pane -C` line decoded: each `\ooo` the byte it names, `\\` a
/// backslash.
fn unescape_capture(line: &[u8]) -> Vec<u8> {
	let mut out = Vec::with_capacity(line.len());
	let mut rest = line;
	while let Some(at) = rest.iter().position(|&b| b == b'\\') {
		out.extend_from_slice(&rest[..at]);
		rest = &rest[at..];
		if rest.get(1) == Some(&b'\\') {
			out.push(b'\\');
			rest = &rest[2..];
			continue;
		}
		let end = rest.len().min(4);
		let decoded = control::unescape(&rest[..end]);
		// `unescape` takes a whole `\ooo`, or leaves the backslash be.
		if decoded.len() == 1 && end == 4 {
			out.extend(decoded);
			rest = &rest[4..];
		} else {
			out.push(b'\\');
			rest = &rest[1..];
		}
	}
	out.extend_from_slice(rest);
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn captures_decode_octal_and_doubled_backslashes() {
		assert_eq!(unescape_capture(b"\\033[1mhi\\033[0m"), b"\x1b[1mhi\x1b[0m");
		assert_eq!(unescape_capture(b"a\\\\b"), b"a\\b");
		assert_eq!(unescape_capture(b"end\\"), b"end\\");
		assert_eq!(unescape_capture(b"\\9x \\12"), b"\\9x \\12");
	}

	#[test]
	fn the_view_names_only_windows_with_daemon_panes() {
		let mut state = Session::default();
		state.set_windows(&[
			String::from("@1,0,1,*,80,24,0,shell"),
			String::from("@2,1,0,-,80,24,0,logs"),
		]);
		state.set_panes(&[
			String::from("@1,%1,0,0,40,24,1,0"),
			String::from("@1,%2,41,0,39,24,0,0"),
			String::from("@2,%3,0,0,80,24,1,0"),
		]);
		let panes = BTreeMap::from([(1, 10), (2, 11)]);
		assert_eq!(cc_view(&state, &panes), TmuxCcView {
			windows: vec![TmuxCcWindow {
				id:     1,
				name:   String::from("shell"),
				active: true,
				zoomed: false,
				panes:  vec![
					TmuxCcPane {
						pane:   10,
						left:   0,
						top:    0,
						cols:   40,
						rows:   24,
						active: true,
					},
					TmuxCcPane {
						pane:   11,
						left:   41,
						top:    0,
						cols:   39,
						rows:   24,
						active: false,
					},
				],
			}],
		});
	}
}
