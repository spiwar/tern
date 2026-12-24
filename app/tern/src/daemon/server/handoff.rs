//! Upgrading the daemon in place (Unix): a local window's
//! [`Request::Upgrade`](super::Request::Upgrade) has `tern daemon` `exec`
//! the newer build, which takes over every program with its
//! pseudoterminal, screen and scrollback, and the socket itself, so nothing
//! a pane runs ends.
//!
//! `exec` keeps the process, so the programs stay its children. The daemon
//! keeps its lock file, its listening socket and each pane's controlling
//! pseudoterminal open across it (everything else closes, windows'
//! connections included: they reconnect to the same socket), and leaves
//! the rest in a handoff file beside its state file ([`Handoff`]), which
//! the new image's command line names (`tern daemon --handoff PATH`) and
//! [`take`] reads back. Plugin blocks have no pseudoterminal: the plugins
//! stop before the `exec`, and the new image starts each block again from
//! the state it saved last, as a restore does. The plugins' running
//! `tern.process.run` children stay the process's too: their output pipes
//! stay open across the `exec`, and the new image watches them on, reaps
//! them, kills them at their `timeout_ms` and hands each end to its
//! plugin's `process_exit` handlers. An `exec` that never returns leaves
//! the handoff file untaken, which a window rescues the socket from
//! (`daemon::rescue`).
//!
//! The process stays, and on macOS so does the code identity it started
//! with, which macOS privacy holds against every program it starts: there
//! a daemon rather hands the same over to a new process of the build
//! ([`super::successor`]), whose programs are then no children of it.

use std::{
	collections::HashMap,
	os::{
		fd::{BorrowedFd, FromRawFd as _, OwnedFd, RawFd},
		unix::process::CommandExt as _,
	},
	path::{Path, PathBuf},
	process::Command,
	sync::Arc,
	time::Instant,
};

#[cfg(hosts)]
use bytes::Bytes;
use stencil_os::fd::OnExec;
use stencil_term::{Lenses, Screen, Terminal};
#[cfg(hosts)]
use tern_plugins::{
	host::{Handed, HandedChild},
	vm::{ProcessExit, Running},
};

use super::{Daemon, Note, Pane, attention::Attention, replay::Replay};
use crate::{
	daemon::{
		state::{self, Handle, StateUpdate},
		wire::{Handoff, HandoffChild, HandoffPane, PaneState},
	},
	profile,
	session::shell_events::HandleTracker,
};

/// The plugins' `tern.process.run` children a handover passes on.
#[cfg(hosts)]
pub(super) type Children = Vec<Handed>;
/// None: no plugin host runs here.
#[cfg(not(hosts))]
pub(super) type Children = Vec<std::convert::Infallible>;

/// What a handover passes on ([`Daemon::pack`]).
pub(super) struct Packed {
	/// What the build after takes over, descriptors by this process's
	/// numbers.
	pub(super) handoff:  Handoff,
	/// The plugins' children, whose pipes `handoff` names: this image
	/// watches them no more, and takes them back should the handover fail
	/// ([`Daemon::unpack`]).
	pub(super) children: Children,
}

impl Daemon {
	/// Becomes the build at `exe` ([module docs](self)). Returns only when
	/// that failed, with why, everything as it was.
	pub(super) fn hand_over(&mut self, exe: &str) -> String {
		let Some((lock, listener)) = self.life.held else {
			return String::from("this daemon runs inside another program");
		};
		let Some(path) = self.saves.store.handoff() else {
			return String::from("no directory for the daemon's state");
		};
		// The window that asked for this may show a screen block, which
		// started restoring its approval as the window attached: the `exec`
		// would cut it off.
		#[cfg(target_os = "linux")]
		let _restores = stencil_screen::hold_restores();
		let Packed { handoff, children } = match self.pack(lock, listener) {
			Ok(packed) => packed,
			Err(error) => return error,
		};
		if let Err(error) = state::write(&path, &handoff.encode()) {
			self.unpack(children);
			return format!("cannot write the handoff: {error}");
		}
		// The state file is written in full before the `exec`; the store
		// starts its writer again with its next save, should that fail.
		self.saves.store.close();
		let kept: Vec<RawFd> = handoff.descriptors().collect();
		let error = match set_on_exec(&kept, OnExec::Inherit) {
			Ok(()) => {
				tracing::info!(
					exe,
					count = handoff.panes.len(),
					children = handoff.children.len(),
					"daemon handing over"
				);
				// The new image starts its own build's.
				self.tray.stop();
				// `exec` ends the log's writer thread with the lines it has
				// not written yet (up to a second's): this image's last ones
				// go out first.
				stencil_trace::flush();
				let error = Command::new(exe)
					.arg("daemon")
					.arg("--socket")
					.arg(&self.socket)
					.arg("--handoff")
					.arg(&path)
					.exec();
				format!("cannot start {exe}: {error}")
			},
			Err(error) => format!("cannot keep the daemon's descriptors open: {error}"),
		};
		// Still this image: as it was.
		let _ = set_on_exec(&kept, OnExec::Close);
		let _ = std::fs::remove_file(&path);
		self.unpack(children);
		error
	}

	/// Readies a handover of everything to the build after this one
	/// ([`Daemon::hand_over`], [`Daemon::hand_on`]): the plugins stop with
	/// their blocks' state saved; the panes' readers stop, and what they
	/// read goes on the screens first (what the programs write from now on
	/// waits in their pseudoterminals for the build after); the state file
	/// and the canvases are saved; the plugins' children are this image's
	/// no longer. What the build after gets, its descriptors by this
	/// process's numbers (`lock` and `listener`: the socket's), else why
	/// not, everything as it was.
	pub(super) fn pack(&mut self, lock: RawFd, listener: RawFd) -> Result<Packed, String> {
		if self.sleep_changing()
			|| self
				.panes
				.values()
				.any(|p| p.frozen().is_some_and(|h| !h.pending.is_empty()))
		{
			return Err(
				"cannot hand over a pane while it has undelivered input or is changing".into(),
			);
		}
		self.stop_plugins();
		for pane in self.panes.values_mut() {
			pane.term.stop_reading();
		}
		let ids: Vec<u64> = self.panes.keys().copied().collect();
		for id in ids {
			self.output(id);
		}
		let panes: Vec<HandoffPane> = self
			.panes
			.iter()
			.filter_map(|(&pane, p)| {
				Some(HandoffPane {
					pane,
					master: p.term.pty_fd()?,
					pid: p.term.child_pid()?,
					window: p.window.clone(),
					resume_token: p.term.resume_token().map(|t| t.as_str().to_owned()),
				})
			})
			.collect();
		let mut snapshot = self.snapshot(usize::MAX);
		snapshot
			.panes
			.retain(|s| s.hibernated || s.plugin.is_some() || panes.iter().any(|h| h.pane == s.pane));
		// A build after that cannot take the handoff restores this instead,
		// as after a crash.
		if let Some(saved) = self.state() {
			let retire = std::mem::take(&mut self.saves.retire_snapshots);
			self.saves.store.save(StateUpdate::full(saved, retire));
		}
		// The build after loads canvases from disk: what changed in the last
		// second goes there first, or this image stays (windows already
		// dropped the changes the hub acknowledged).
		if let Some(hub) = &self.hubs.canvases
			&& let Err(error) = hub.flush()
		{
			self.resume_reading();
			self.restart_plugins();
			return Err(stencil_i18n::tr!(
				"daemon.server_handoff.save_canvases",
				error = stencil_i18n::Arg::display(&error),
			));
		}
		// From here this image no longer reaps the plugins' processes.
		let children = self.hand_over_children();
		let handoff = Handoff {
			state: snapshot,
			panes,
			listener,
			lock,
			scrollback: u64::try_from(self.defaults.looks.scrollback).unwrap_or(u64::MAX),
			open_files: stencil_os::open_files::inherited(),
			children: records(&children),
		};
		Ok(Packed { handoff, children })
	}

	/// Takes back what [`Daemon::pack`] readied, the handover having
	/// failed: the panes are read again, and the plugins start again and
	/// watch their `children` on.
	pub(super) fn unpack(&mut self, children: Children) {
		self.resume_reading();
		self.restart_plugins();
		self.adopt_children(children);
	}

	/// The plugins' `tern.process.run` children for the image the `exec`
	/// starts, once the plugins stopped: this image watches them no more.
	#[cfg_attr(
		not(hosts),
		expect(
			clippy::missing_const_for_fn,
			clippy::unused_self,
			reason = "no plugin host runs in this process here"
		)
	)]
	fn hand_over_children(&self) -> Children {
		#[cfg(hosts)]
		if let Some(plugins) = &self.hubs.plugins {
			return plugins.hand_over();
		}
		Vec::new()
	}

	/// Watches the plugins' `children` on, which the image before handed
	/// over or this image's handover kept: reaps them, kills them at their
	/// `timeout_ms` and hands each end to its plugin's `process_exit`
	/// handlers.
	#[cfg_attr(
		not(hosts),
		expect(
			clippy::unused_self,
			clippy::needless_pass_by_ref_mut,
			reason = "no plugin host runs in this process here"
		)
	)]
	fn adopt_children(&mut self, children: Children) {
		#[cfg(hosts)]
		match &mut self.hubs.plugins {
			Some(plugins) => plugins.adopt(children),
			None if !children.is_empty() => {
				tracing::warn!(count = children.len(), "no plugin host to take plugin processes over");
			},
			None => {},
		}
		#[cfg(not(hosts))]
		let _ = children;
	}

	/// Has every pane's reader read on after a handoff failed.
	fn resume_reading(&mut self) {
		for (id, pane) in &mut self.panes {
			if let Err(error) = pane.term.resume_reading() {
				tracing::error!(id, error = %error, "pane output is no longer read");
			}
		}
	}

	/// Takes over what the image before the `exec` that started this one
	/// handed over ([`Daemon::hand_over`]): its structure and settings,
	/// and every pane's program and pseudoterminal with its screen and
	/// scrollback, running on; each plugin block starts again from the
	/// state it saved last.
	pub(super) fn take_over(&mut self, handoff: Handoff) {
		let Handoff { state, panes, scrollback, children, .. } = handoff;
		self.adopt_children(adopted(children));
		tracing::info!(count = panes.len(), "taking over daemon panes");
		self.windows.skip_to(state.next_block);
		self.defaults.looks.theme = state.theme;
		if let Some(surfaces) = state.surfaces {
			self.defaults.looks.surfaces = surfaces;
			self.defaults.told = true;
		}
		self.defaults.looks.scrollback = usize::try_from(scrollback).unwrap_or(usize::MAX);
		self.windows.layouts = state.layouts;
		// The image before saved its state file too.
		self.saves.hold();
		let mut held: HashMap<u64, HandoffPane> = panes.into_iter().map(|p| (p.pane, p)).collect();
		// A block goes back to the window key whose structure names it.
		let owners: HashMap<u64, String> = self
			.windows
			.layouts
			.iter()
			.flat_map(|(window, layout)| {
				super::pane_ids(layout)
					.into_iter()
					.map(|id| (id, window.clone()))
			})
			.collect();
		let mut restored = Vec::new();
		let mut lost = Vec::new();
		let mut seeded = Vec::with_capacity(state.panes.len());
		for saved in state.panes {
			if saved.plugin.is_some() {
				seeded.push(saved.clone());
				let window = owners.get(&saved.pane).cloned().unwrap_or_default();
				self.restore_block(saved, window);
				continue;
			}
			// A sleeping pane has no program to take over: it sleeps on.
			if saved.hibernated {
				let window = owners.get(&saved.pane).cloned().unwrap_or_default();
				if self.restore_asleep(&saved, &window) {
					seeded.push(saved);
				} else {
					self.retain_snapshot_name(saved.hibernate_snapshot.as_deref());
					tracing::warn!(
						id = saved.pane,
						"cold snapshot unreadable during handoff; recovering from saved state"
					);
					let mut recovered = saved.clone();
					recovered.hibernated = false;
					let id = recovered.pane;
					if self.restore_pane(recovered, window) {
						restored.push(id);
					}
					if self.panes.contains_key(&id) {
						seeded.push(saved);
					} else {
						lost.push(id);
					}
				}
				continue;
			}
			let Some(pane) = held.remove(&saved.pane) else {
				lost.push(saved.pane);
				continue;
			};
			// SAFETY: the image before handed this descriptor over, open;
			// nothing else in this one owns it.
			let master = unsafe { OwnedFd::from_raw_fd(pane.master) };
			let screen = self.screen_of(&saved, self.lenses_for(saved.pane));
			let (notes, id) = (self.notes.clone(), saved.pane);
			let wake = stencil_thread::Wake::new(move || {
				let _ = notes.send(Note::Pane(id));
			});
			let mut term = match Terminal::adopt(master, pane.pid, saved.exited, screen, wake) {
				Ok(term) => term,
				Err(error) => {
					tracing::warn!(id = saved.pane, error = %error, "cannot take over daemon pane");
					lost.push(saved.pane);
					continue;
				},
			};
			if !stencil_os::user::is_elevated()
				&& let Some(token) = pane
					.resume_token
					.and_then(stencil_term::resume::Token::parse)
			{
				term.set_resume_token(token);
			}
			seeded.push(saved.clone());
			// Its program still blocks, works or rests as its screen says.
			let attention = Attention::of(term.screen());
			let handle = saved
				.acp_session
				.map(Handle::Acp)
				.or_else(|| saved.omp_session_file.map(Handle::Omp));
			// Its shell still runs that command, or it ended without its user
			// quitting it; a later restore brings either back.
			let (handle, running, cut_off) = match saved.command {
				Some(line) if saved.cut_off => (None, None, Some((line, handle))),
				line => (handle, line.map(|line| (line, Instant::now())), None),
			};
			self.panes.insert(saved.pane, Pane {
				term,
				open: saved.exited.is_none(),
				exited: saved.exited,
				identity: saved.identity,
				cwd: PathBuf::from(saved.cwd),
				program: saved.program,
				pixels: (saved.width, saved.height),
				args: saved.args,
				keep_open: saved.keep_open,
				prompt: saved.prompt,
				wrote_at: Instant::now(),
				last_input_at: Instant::now(),
				window: pane.window,
				handles: HandleTracker { handle },
				resume: saved.resume,
				resume_file: None,
				typed: None,
				plugin: None,
				inbox: None,
				running,
				cut_off,
				moved_to: None,
				tmux: super::FollowedTmux::default(),
				password: None,
				shadow: None,
				cc: None,
				limits: saved.limits,
				// A new run counts afresh: its windows take every screen again.
				seq: 0,
				sent: Replay::default(),
				attention,
				state_dirty: true,
				persisted: true,
				sleep: super::Sleep::Awake,
				keep_awake: saved.keep_awake,
				instance: 1,
				last_cpu: None,
			});
			// The engine starts over; the shell's state comes with its
			// next prompt.
			self.prompt_open(saved.pane);
		}
		// A pane not taken over leaves the structure: no window keeps a
		// leaf naming it; any sleeping pane recovered as a login shell is
		// marked restored.
		for layout in self.windows.layouts.values_mut() {
			let marked = if restored.is_empty() {
				layout.clone()
			} else {
				super::mark_restored(layout, &restored)
			};
			*layout = super::without_panes(&marked, &lost);
		}
		self.windows.revise_all();
		// A descriptor no saved pane names (none should) closes.
		for pane in held.into_values() {
			// SAFETY: as above.
			drop(unsafe { OwnedFd::from_raw_fd(pane.master) });
		}
		self.saves.store.seed(seeded);
		self.tell_notes();
	}

	/// Pane `saved`'s screen and scrollback as they were, its commands read
	/// by `lenses` (the pane's: the same rules as before the handoff).
	fn screen_of(&self, saved: &PaneState, lenses: Arc<dyn Lenses>) -> Screen {
		let config =
			profile::daemon_config(self.defaults.looks.theme, self.defaults.looks.scrollback, lenses);
		let mut screen = Screen::restore(&saved.screen, config.clone()).unwrap_or_else(|_| {
			tracing::warn!(id = saved.pane, "cannot read a handed-over screen");
			Screen::with_config(saved.cols, saved.rows, config)
		});
		if !saved.history.is_empty()
			&& let Err(error) = screen.restore_history(&saved.history)
		{
			tracing::warn!(id = saved.pane, error = %error, "cannot read a handed-over scrollback");
		}
		self.dress(&mut screen);
		screen.set_tmux_control(true);
		screen
	}
}

/// Reads and removes the handoff file at `path` an image before this one
/// left ([`Daemon::hand_over`]); `None` (logged) when it does not read.
///
/// Programs this image starts get the open-file limit the image before
/// found ([`Handoff::open_files`]), not the raised one the `exec` kept,
/// whether or not it takes the socket over.
pub(super) fn take(path: &Path) -> Option<Handoff> {
	let bytes = std::fs::read(path)
		.inspect_err(|error| {
			tracing::error!(path = %path.display(), error = %error, "cannot read the daemon handoff");
		})
		.ok()?;
	let _ = std::fs::remove_file(path);
	let handoff = Handoff::decode(&bytes)
		.inspect_err(|error| {
			tracing::error!(path = %path.display(), error = %error, "cannot decode the daemon handoff");
		})
		.ok()?;
	inherit_open_files(&handoff);
	Some(handoff)
}

/// Has the programs this process starts get the open-file limit the daemon
/// before found ([`Handoff::open_files`]), not one it raised since.
pub(super) fn inherit_open_files(handoff: &Handoff) {
	if let Some(limit) = handoff.open_files {
		stencil_os::open_files::inherit(limit);
	}
}

/// The plugins' children as the handoff file keeps them, their pipes by
/// number.
#[cfg(hosts)]
fn records(children: &[Handed]) -> Vec<HandoffChild> {
	use std::os::fd::AsRawFd;

	children
		.iter()
		.map(|Handed { plugin, child }| match child {
			HandedChild::Running(running) => HandoffChild {
				plugin:      plugin.clone(),
				pid:         running.pid,
				stdout:      running.stdout.as_ref().map(AsRawFd::as_raw_fd),
				stderr:      running.stderr.as_ref().map(AsRawFd::as_raw_fd),
				timeout_ms:  running
					.timeout
					.map(|left| u64::try_from(left.as_millis()).unwrap_or(u64::MAX)),
				stdout_tail: Bytes::copy_from_slice(&running.stdout_tail),
				stderr_tail: Bytes::copy_from_slice(&running.stderr_tail),
				status:      None,
				timed_out:   false,
			},
			HandedChild::Ended(exit) => HandoffChild {
				plugin:      plugin.clone(),
				pid:         exit.pid,
				stdout:      None,
				stderr:      None,
				timeout_ms:  None,
				stdout_tail: Bytes::copy_from_slice(&exit.stdout),
				stderr_tail: Bytes::copy_from_slice(&exit.stderr),
				status:      Some(exit.status),
				timed_out:   exit.timed_out,
			},
		})
		.collect()
}

/// None: no plugin host runs here.
#[cfg(not(hosts))]
const fn records(_children: &[std::convert::Infallible]) -> Vec<HandoffChild> {
	Vec::new()
}

/// The plugins' children the image before handed over, their pipes this
/// image's now.
#[cfg(hosts)]
fn adopted(records: Vec<HandoffChild>) -> Children {
	let pipe = |fd: Option<RawFd>| {
		// SAFETY: the image before handed this descriptor over, open;
		// nothing else in this one owns it.
		fd.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
	};
	records
		.into_iter()
		.map(|record| {
			let child = match record.status {
				Some(status) => HandedChild::Ended(ProcessExit {
					pid: record.pid,
					status,
					stdout: record.stdout_tail.to_vec(),
					stderr: record.stderr_tail.to_vec(),
					timed_out: record.timed_out,
				}),
				None => HandedChild::Running(Running {
					pid:         record.pid,
					stdout:      pipe(record.stdout),
					stderr:      pipe(record.stderr),
					timeout:     record.timeout_ms.map(std::time::Duration::from_millis),
					stdout_tail: record.stdout_tail.to_vec(),
					stderr_tail: record.stderr_tail.to_vec(),
				}),
			};
			Handed { plugin: record.plugin, child }
		})
		.collect()
}

/// None: no plugin host runs here.
#[cfg(not(hosts))]
fn adopted(_records: Vec<HandoffChild>) -> Children {
	Vec::new()
}

/// Closes every descriptor `handoff` holds (its programs hang up): this
/// image could not take the socket over.
pub(super) fn release(handoff: &Handoff) {
	for fd in handoff.descriptors() {
		// SAFETY: descriptors the image before handed over; nothing in this
		// one took them.
		drop(unsafe { OwnedFd::from_raw_fd(fd) });
	}
}

/// Sets what `exec` does with each of `fds`, descriptors the daemon holds.
fn set_on_exec(fds: &[RawFd], on_exec: OnExec) -> std::io::Result<()> {
	for &fd in fds {
		// SAFETY: the daemon's lock, listener and pane masters, which it
		// keeps open while it runs.
		let fd = unsafe { BorrowedFd::borrow_raw(fd) };
		stencil_os::fd::set_on_exec(fd, on_exec)?;
	}
	Ok(())
}
