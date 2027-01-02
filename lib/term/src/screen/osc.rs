//! OSC sequences: routed by their numeric code.
//!
//! Every OSC kitty handles is dispatched here except the color ones (OSC 4,
//! 10-19, 21, 104, 110-119, 30001, 30101) and OSC 66, which live in their own
//! modules. Replies are framed with the terminator of the request that caused
//! them ([`frame_reply`]) and queued in `Screen::replies`.

use std::{
	num::NonZeroU64,
	path::{Path, PathBuf},
};

use stencil_encoding::{base64::decode_python, percent};

use super::{Screen, ShellInput};
use crate::{
	cell::Prompt,
	clipboard::ClipboardAction,
	dnd::DndAction,
	events::Event,
	notify::{NotifyAction, ProgressState},
	parser::Osc,
	pointer::{PointerDefaults, PointerShape},
	status::{self, Records},
	transfer::TransferAction,
};

/// The per-prompt options of kitty's shell integration (`OSC 133;A`); a
/// `pub(super)` getter lets the resize code consult them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PromptSettings {
	/// Whether the shell redraws prompts at all (`redraw=0` turns it off).
	pub(crate) redraws_prompts:       bool,
	/// Whether the shell understands `special_key=1` cursor movement.
	pub(crate) uses_special_keys:     bool,
	/// Whether the shell asked for prompt click events (`click_events`).
	pub(crate) supports_click_events: bool,
	/// Whether those click events use coordinates relative to the prompt.
	pub(crate) relative_click_events: bool,
}

/// The `redraws_prompts` value a fresh prompt starts with, as in kitty.
const PROMPT_REDRAWS_DEFAULT: PromptSettings = PromptSettings {
	redraws_prompts:       true,
	uses_special_keys:     false,
	supports_click_events: false,
	relative_click_events: false,
};

impl Screen {
	/// The prompt options of the most recent `OSC 133;A`, for the resize code.
	pub(super) const fn prompt_settings(&self) -> &PromptSettings {
		&self.shell.prompt_settings
	}

	/// An OSC sequence.
	pub(super) fn osc_dispatch(&mut self, osc: &Osc<'_>) {
		let (code, payload) = split_code(osc.data);
		let number = parse_osc_code(code);
		let bell = osc.bell;
		match number {
			Some(0) => self.set_titles(payload),
			Some(1) => self.set_icon(payload),
			Some(2) => self.set_title(payload),
			// OSC 7: the shell's working directory.
			Some(7) => self.set_cwd(payload),
			// OSC 8: hyperlinks.
			Some(8) => self.set_hyperlink(payload),
			// OSC 9;9: ConEmu's working directory; the rest of OSC 9 is
			// notifications and progress.
			Some(9) => match payload.strip_prefix(b"9;") {
				Some(dir) => self.set_cwd_path(dir),
				None => self.notify(osc, Which::Osc9, bell),
			},
			Some(99) => self.notify(osc, Which::Osc99, bell),
			Some(777) => self.notify(osc, Which::Osc777, bell),
			// OSC 1337 is not a notification despite the shared dispatch in
			// kitty: only its SetUserVar records are handled.
			Some(1337) => self.set_user_vars(payload),
			// OSC 22: pointer shapes.
			Some(22) => self.pointer(payload, bell),
			// OSC 52 and OSC 5522: the clipboard.
			Some(52) => self.clipboard(osc, false),
			Some(5522) => self.clipboard(osc, true),
			// OSC 72: drag and drop.
			Some(72) => self.dnd(osc),
			// OSC 133: shell integration marks.
			Some(133) => self.shell_mark(payload),
			// OSC 7501: what the program is doing.
			Some(7501) => self.program_status(payload, osc.data.len(), bell),
			// OSC 7577: how to resume the program after a terminal restart.
			Some(7577) => self.program_resume(payload, osc.data.len(), bell),
			// OSC 7578: the program's next scheduled deadline.
			Some(7578) => self.report_keep_awake_until(payload),
			// OSC 5113: file transfers.
			Some(5113) => self.transfer(payload),
			// systemd's OSC 3008 context protocol: ignored, as in kitty.
			Some(3008) => {},
			Some(n @ (4 | 10..=19 | 21 | 104 | 110..=119 | 30001 | 30101)) => self.osc_colors(n, osc),
			Some(66) => self.text_size(osc),
			_ => {},
		}
	}

	/// OSC 0/2: the window title.
	fn set_title(&mut self, payload: &[u8]) {
		let title = sanitize_title_cow(payload);
		if *title == self.titles.title {
			return;
		}
		self.titles.title.clear();
		self.titles.title.push_str(&title);
		self.emit_title_changed();
	}

	/// OSC 0/1: the icon title.
	fn set_icon(&mut self, payload: &[u8]) {
		let icon = sanitize_title_cow(payload);
		if *icon == self.titles.icon_title {
			return;
		}
		self.titles.icon_title.clear();
		self.titles.icon_title.push_str(&icon);
		self.emit_title_changed();
	}

	/// OSC 0: both titles to the same value, reported as one change (kitty
	/// calls its two callbacks, but the event carries both titles so the
	/// embedder never sees a half-updated pair).
	fn set_titles(&mut self, payload: &[u8]) {
		let title = sanitize_title_cow(payload);
		if *title == self.titles.title && *title == self.titles.icon_title {
			return;
		}
		self.titles.title.clear();
		self.titles.title.push_str(&title);
		self.titles.icon_title.clear();
		self.titles.icon_title.push_str(&title);
		self.emit_title_changed();
	}

	/// Reports the current pair of titles to the embedder.
	fn emit_title_changed(&mut self) {
		self.events.push(Event::TitleChanged {
			title: self.titles.title.clone(),
			icon:  self.titles.icon_title.clone(),
		});
	}

	/// The working directory the shell last reported with OSC 7, if any.
	///
	/// The path only; the URL's host is [`Screen::cwd_host`]. It is cleared
	/// by a terminal reset.
	#[must_use]
	pub fn cwd(&self) -> Option<&Path> {
		self.shell.cwd.as_deref()
	}

	/// The host of the OSC 7 URL that reported [`Screen::cwd`]: `None` when
	/// the URL named none or `localhost` (kitty ignores it; an embedder can
	/// tell a remote shell's directory from a local one with it).
	#[must_use]
	pub fn cwd_host(&self) -> Option<&str> {
		self.shell.cwd_host.as_deref()
	}

	/// The OSC 1337 user variables, oldest first (at most 64). A variable
	/// removed with `SetUserVar=name` disappears from here.
	#[must_use]
	pub fn user_vars(&self) -> &[(String, String)] {
		&self.shell.user_vars
	}

	/// The exit status the shell last reported with `OSC 133 D`, 0 when it
	/// reported none.
	#[must_use]
	pub const fn last_exit_status(&self) -> i32 {
		self.shell.last_exit_status
	}

	/// Whether a command the shell started (`OSC 133;C`) is still running:
	/// until its `OSC 133;D` or the next prompt, the shell is not at one.
	#[must_use]
	pub const fn command_running(&self) -> bool {
		self.shell.command_running
	}

	/// The shell's active command line, if the shell reported one.
	#[must_use]
	pub fn command_line(&self) -> Option<&str> {
		(!self.shell.command_line.is_empty()).then_some(self.shell.command_line.as_str())
	}

	/// Whether the running command (since its `OSC 133;C`; the pane's
	/// program without shell integration) began a synchronized update
	/// (?2026 / BSU): it draws its frames in the cells, not on a surface.
	#[must_use]
	pub const fn command_drew(&self) -> bool {
		self.shell.command_drew
	}

	/// Where the last command the shell started (`OSC 133;C`) began its
	/// output: an absolute row, counted as [`Screen::lines_pushed`] counts
	/// (the live screen's top row is `lines_pushed()`), so a viewer can
	/// scroll back to it while the scrollback keeps it.
	#[must_use]
	pub const fn command_row(&self) -> Option<u64> {
		self.shell.command_row
	}

	/// The progress the running program reported with `OSC 9;4` (state and
	/// percent) until it clears it, its shell command ends (`OSC 133;D`, as
	/// [`Event::CommandFinished`] tells the embedder) or a hard reset.
	/// Snapshots keep it: a program reports it as its work starts, before a
	/// window attaching later was there to see [`Event::Progress`].
	#[must_use]
	pub fn progress(&self) -> Option<(ProgressState, u8)> {
		self.host.notifications.progress()
	}

	/// What the program says it is doing (OSC 7501, `OSC 9;4` standing in
	/// until it reports): every record, until a shell prompt or its exit
	/// drops all but the `done` and `error` ones, or a full reset drops
	/// them all. Snapshots keep them.
	#[must_use]
	pub const fn status(&self) -> &Records {
		&self.host.status
	}

	/// The attached process exited: discard its deadline and status
	/// records except `done` and `error`, which wait to be seen.
	pub fn program_exited(&mut self) {
		self.host.keep_awake_until_ms = None;
		self.change_status(Records::exited);
	}

	/// Reports a changed current record, distinguishing a new id or state
	/// from a metadata update ([`Event::Status`]).
	pub(super) fn change_status(&mut self, change: impl FnOnce(&mut Records) -> status::Change) {
		let change = change(&mut self.host.status);
		if change.changed {
			self
				.events
				.push(Event::Status(self.host.status.update(change.entered)));
		}
	}

	/// OSC 7501: a program status report, or the feature query (`?`), which
	/// gets the same body back. `len` is the OSC's payload length: a report
	/// whose whole sequence is past the protocol's limit is discarded.
	fn program_status(&mut self, body: &[u8], len: usize, bell: bool) {
		let whole = b"\x1b]".len() + len + if bell { 1 } else { 2 };
		if whole > status::MAX_SEQUENCE {
			tracing::debug!(bytes = whole, "program status report too long");
			return;
		}
		if body == b"?" {
			self.push_reply(bell, b"7501;?");
			return;
		}
		self.change_status(|records| records.report(body));
	}

	/// Installs the per-terminal OSC 7577 authentication token.
	pub fn set_resume_token(&mut self, token: crate::resume::Token) {
		self.host.resume.set_token(token);
	}

	/// The per-terminal OSC 7577 authentication token, if enabled.
	#[must_use]
	pub const fn resume_token(&self) -> Option<&crate::resume::Token> {
		self.host.resume.token()
	}

	/// OSC 7577: a program resume report. Verified against this terminal's
	/// token and wall clock; ignored reports have no effect, while
	/// authenticated reports emit [`Event::Resume`].
	fn program_resume(&mut self, body: &[u8], len: usize, bell: bool) {
		let whole = b"\x1b]".len() + len + if bell { 1 } else { 2 };
		if let Some(report) = self.host.resume.verify(body, whole) {
			self.events.push(Event::Resume(report));
		}
	}

	/// The program's reported deadline for inhibiting idle hibernation, in Unix
	/// milliseconds.
	#[must_use]
	pub const fn keep_awake_until_ms(&self) -> Option<NonZeroU64> {
		self.host.keep_awake_until_ms
	}

	/// OSC 7578: replace the deadline, or clear it with zero.
	fn report_keep_awake_until(&mut self, body: &[u8]) {
		if body.len() <= 20
			&& body.first().is_some_and(u8::is_ascii_digit)
			&& let Ok(ms) = str::from_utf8(body).unwrap_or_default().parse()
		{
			self.host.keep_awake_until_ms = NonZeroU64::new(ms);
		}
	}

	/// The mouse pointer shape in effect on the active screen: the top of its
	/// stack, or the configured default when the program set none (the
	/// embedder may override it while the mouse is grabbed or a hyperlink is
	/// hovered).
	#[must_use]
	pub fn pointer_shape(&self) -> PointerShape {
		self.host.pointers[usize::from(self.alt_screen())]
			.current()
			.unwrap_or(self.config.default_pointer_shape)
	}

	/// OSC 7: the shell's working directory, as `file://host/path` or kitty's
	/// own `kitty-shell-cwd://host/path`; the host is kept beside the path.
	fn set_cwd(&mut self, payload: &[u8]) {
		if let Ok(s) = std::str::from_utf8(payload) {
			self.set_cwd_str(s);
		} else {
			let owned = String::from_utf8_lossy(payload);
			self.set_cwd_str(&owned);
		}
	}

	/// Parses an OSC 7 URL and updates `cwd`/`cwd_host`, avoiding heap
	/// allocations when the URL reports the same working directory and host.
	fn set_cwd_str(&mut self, url: &str) {
		use std::borrow::Cow;
		let Some((host, path)) = parse_osc7_cow(url) else {
			self.change_cwd(None, None);
			return;
		};
		let host = host.filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("localhost"));
		let same_path = self
			.shell
			.cwd
			.as_deref()
			.is_some_and(|cur| cur == Path::new(path.as_ref()));
		let same_host = self.shell.cwd_host.as_deref() == host.as_deref();
		if same_path && same_host {
			return;
		}
		let path = PathBuf::from(path.into_owned());
		self.change_cwd(Some(path), host.map(Cow::into_owned));
	}

	/// OSC 9;9: `ConEmu`'s working directory, a path as this system names it,
	/// bare or in double quotes, with no host: what Windows Terminal reads,
	/// so what cmd prompts set up for it, oh-my-posh and nushell send. An
	/// empty path says nothing.
	fn set_cwd_path(&mut self, payload: &[u8]) {
		let text = String::from_utf8_lossy(payload).replace('\0', "");
		let text = text.trim();
		let path = text.strip_circumfix('"', '"').unwrap_or(text);
		if !path.is_empty() {
			self.change_cwd(Some(PathBuf::from(path)), None);
		}
	}

	/// Keeps the working directory a shell reported, telling the embedder
	/// when it changed.
	fn change_cwd(&mut self, path: Option<PathBuf>, host: Option<String>) {
		if path == self.shell.cwd && host == self.shell.cwd_host {
			return;
		}
		self.shell.cwd = path;
		self.shell.cwd_host = host;
		self.events.push(Event::CwdChanged {
			path: self.shell.cwd.clone(),
			host: self.shell.cwd_host.clone(),
		});
		self.prompt_bar_cwd();
	}

	/// OSC 8: `params;url`, where `params` is a colon separated list that may
	/// carry `id=`. A missing `;` is malformed and ignored, as in kitty.
	fn set_hyperlink(&mut self, payload: &[u8]) {
		let Some(boundary) = memchr::memchr(b';', payload) else {
			return;
		};
		let params = &payload[..boundary];
		let url = &payload[boundary + 1..];
		let id = if params.is_empty() {
			None
		} else if let Some(val) = params.strip_prefix(b"id=")
			&& memchr::memchr(b':', val).is_none()
		{
			(!val.is_empty()).then_some(val)
		} else {
			params
				.split(|&b| b == b':')
				.find_map(|token| token.strip_prefix(b"id=").filter(|v| !v.is_empty()))
		};
		self.activate_hyperlink(id, url);
	}

	/// OSC 9, 99 and 777: desktop notifications and `ConEmu` progress.
	fn notify(&mut self, osc: &Osc<'_>, which: Which, bell: bool) {
		let actions = match which {
			Which::Osc9 => self.host.notifications.osc9(osc.data),
			Which::Osc99 => self.host.notifications.osc99(osc.data),
			Which::Osc777 => self.host.notifications.osc777(osc.data),
		};
		for action in actions {
			match action {
				NotifyAction::Show(notification) => self.events.push(Event::Notification(notification)),
				NotifyAction::Close(id) => self.events.push(Event::CloseNotification(id)),
				NotifyAction::Reply(bytes) => self.push_reply(bell, &bytes),
				NotifyAction::Progress { state, percent } => {
					self.events.push(Event::Progress { state, percent });
					self.change_status(|records| records.progress(state, percent));
				},
			}
		}
	}

	/// OSC 1337: `SetUserVar=name=base64value` records separated by `;`.
	/// Everything else in OSC 1337 is ignored, as in kitty.
	fn set_user_vars(&mut self, payload: &[u8]) {
		let text = String::from_utf8_lossy(payload);
		for record in text.split(';') {
			let (key, val) = record.split_once('=').unwrap_or((record, ""));
			if key != "SetUserVar" {
				continue;
			}
			let (name, value) = val.split_once('=').unwrap_or((val, ""));
			let name = sanitize_control_codes(name).replace('\n', " ");
			// `SetUserVar=name` without a value (and without even the second
			// `=`) removes the variable.
			if value.is_empty() && !val.contains('=') {
				self.set_user_var(&name, None);
				continue;
			}
			let decoded = if value.is_empty() {
				Vec::new()
			} else {
				match decode_python(value.as_bytes()) {
					Some(bytes) => bytes,
					// Invalid base64 makes kitty abort the whole escape code.
					None => return,
				}
			};
			let sanitized =
				sanitize_control_codes(&String::from_utf8_lossy(&decoded)).replace('\n', " ");
			self.set_user_var(&name, Some(sanitized));
		}
	}

	/// Stores (or removes) one user variable, keeping kitty's 64-entry bound.
	fn set_user_var(&mut self, name: &str, value: Option<String>) {
		let name = name.to_owned();
		self
			.shell
			.user_vars
			.retain(|(existing, _)| *existing != name);
		if self.shell.user_vars.len() > 64 {
			self.shell.user_vars.remove(0);
		}
		if let Some(text) = &value {
			self.shell.user_vars.push((name.clone(), text.clone()));
		}
		self.events.push(Event::UserVar { name, value });
	}

	/// The shell-integration mark (`OSC 133`) of the row `row` shows,
	/// honoring the scroll offset like [`Screen::runs`].
	#[must_use]
	pub fn prompt_mark(&self, row: u16) -> Prompt {
		self
			.visible_line(usize::from(row))
			.map_or(Prompt::None, |line| line.prompt)
	}

	/// Whether the shell waits for a command: the cursor is on a line the
	/// shell marked as its prompt (`OSC 133;A`, shell integration), or after
	/// a prompt `OSC 133;B` completed: a prompt of several lines (starship's
	/// in PowerShell) marks only its first.
	#[must_use]
	pub fn at_shell_prompt(&self) -> bool {
		self.shell.prompt_input.is_some()
			|| self
				.grid
				.get(self.cursor.row)
				.is_some_and(|line| matches!(line.prompt, Prompt::Start | Prompt::Secondary))
	}

	/// OSC 22: the mouse pointer shape. `payload` is what follows `22;`
	/// (which is what [`crate::pointer::PointerStack::handle`] wants), not
	/// the whole escape code.
	fn pointer(&mut self, payload: &[u8], bell: bool) {
		let defaults = PointerDefaults {
			default: self.config.default_pointer_shape,
			grabbed: self.config.pointer_shape_when_grabbed,
		};
		let index = usize::from(self.alt_screen());
		let update = self.host.pointers[index].handle(payload, defaults);
		if let Some(reply) = update.reply {
			self.push_reply(bell, &reply);
		}
		if update.modified {
			let shape = self.host.pointers[index]
				.current()
				.unwrap_or(self.config.default_pointer_shape);
			self.events.push(Event::PointerShape(shape));
		}
	}

	/// OSC 52 (plain text) and OSC 5522 (MIME packets): the clipboard.
	fn clipboard(&mut self, osc: &Osc<'_>, extended: bool) {
		let actions = if extended {
			self.host.clipboard.osc5522(osc.data)
		} else {
			self.host.clipboard.osc52(osc.data, osc.more)
		};
		self.handle_clipboard_actions(actions, osc.bell);
	}

	/// Runs the actions the clipboard module returned.
	pub(super) fn handle_clipboard_actions(&mut self, actions: Vec<ClipboardAction>, bell: bool) {
		for action in actions {
			match action {
				ClipboardAction::Write { target, data } => {
					self.events.push(Event::ClipboardWrite { target, data });
				},
				ClipboardAction::Read(request) => {
					self.events.push(Event::ClipboardRead(request));
				},
				ClipboardAction::AskPermission(request) => {
					self.events.push(Event::ClipboardPermission(request));
				},
				ClipboardAction::Reply(bytes) => self.push_reply(bell, &bytes),
				ClipboardAction::ReadAnswer(payloads) => {
					for payload in payloads {
						self.push_read_answer(bell, &payload);
					}
				},
			}
		}
	}

	/// OSC 72: drag and drop.
	fn dnd(&mut self, osc: &Osc<'_>) {
		// `Dnd::osc72` wants the bytes after `72;`.
		let Some(payload) = after_code(osc.data) else {
			return;
		};
		let actions = self.host.dnd.osc72(payload);
		self.handle_dnd_actions(actions);
	}

	/// Runs the actions the drag-and-drop module returned: replies go to the
	/// program, everything else to the embedder.
	pub(super) fn handle_dnd_actions(&mut self, actions: Vec<DndAction>) {
		for action in actions {
			match action {
				DndAction::Reply(bytes) => self.replies.extend_from_slice(&bytes),
				other => self.events.push(Event::Dnd(other)),
			}
		}
	}

	/// OSC 133: shell integration marks. The marks and their options are
	/// ASCII and matched as bytes; only a command line is decoded as text.
	pub(super) fn shell_mark(&mut self, payload: &[u8]) {
		let _span = tracing::trace_span!("shell_integration", bytes = payload.len()).entered();
		if payload.is_empty() || self.cursor.row >= self.rows {
			tracing::debug!(
				kind = "osc133",
				bytes = payload.len(),
				"malformed shell integration mark"
			);
			return;
		}
		let (mark, rest) = (payload[0], &payload[1..]);
		let params = rest.strip_prefix(b";");
		match mark {
			b'A' => {
				self.shell.prompt_input = None;
				// The shell starts (or continues) a prompt; the options of the
				// previous prompt are forgotten.
				self.shell.prompt_settings = PROMPT_REDRAWS_DEFAULT;
				let mut kind = Prompt::Start;
				parse_prompt_mark(rest, &mut kind, &mut self.shell.prompt_settings);
				if kind == Prompt::Start {
					// A capture the shell never ended with `D` ends here,
					// before the prompt's row is marked (an unwrapped one
					// moves the cursor).
					#[cfg(native)]
					if self.lens_defers_end(0, payload) {
						return;
					}
					self.lens_finish(0);
					self.shell.finished_lens = None;
					self.lens_clamp_before_prompt();
					// The previous command's output ended here. Its input
					// modes go back only when the shell does not report ends.
					self.finish_command(0, !self.shell.ends_reported);
					// The program that reported is gone.
					self.change_status(Records::prompt);
					// The shell prints a prompt, so a surface's program is
					// gone; giving its anchor back can move the cursor too.
					self.discard_surfaces();
					// The prompt's bar goes above its first row.
					self.prompt_bar_start();
					// Rows below the prompt the last program's cursor left
					// are no longer in use.
					self.scroll.reached = 0;
				}
				self.grid[self.cursor.row].prompt = kind;
			},
			b'B' => {
				self.shell.prompt_redraw = false;
				self.shell.prompt_input = self
					.prompt_row()
					.filter(|_| !self.alt_screen() && !self.shell.command_running)
					.map(|first| {
						// A prompt filling its row exactly leaves the wrap
						// pending: input starts at the next row's first cell,
						// not on the prompt's last one.
						let below = self.cursor.row - first;
						if self.cursor.wrap_pending {
							(below + 1, 0)
						} else {
							(below, self.cursor.col)
						}
					});
				self.prompt_bar_input();
			},
			b'C' => {
				self.shell.prompt_input = None;
				self.shell.finished_lens = None;
				self.shell.prompt_redraw = false;
				// The bar stays live over the command; updates stop.
				self.prompt_bar_command();
				self.grid[self.cursor.row].prompt = Prompt::Output;
				self.shell.command_row = Some(self.scroll.pushed + self.cursor.row as u64);
				// Everything after `C;` starts with `cmdline=` or
				// `cmdline_url=`.
				let (cmdline, expanded) = params
					.filter(|params| params.starts_with(b"cmdline"))
					.map_or_else(
						|| (String::new(), None),
						|params| command_lines(&String::from_utf8_lossy(params)),
					);
				self.prompt_bar_command_line(&cmdline);
				tracing::debug!("shell command started");
				// Without a command line it may be the running program's own
				// mark (omp prints one per message).
				if params.is_some_and(|params| params.starts_with(b"cmdline")) {
					self.host.keep_awake_until_ms = None;
					self.host.status.command();
				}
				self.shell.command_running = true;
				self.shell.command_line.clone_from(&cmdline);
				self.shell.command_drew = false;
				self.shell.command_hello = false;
				// A program's own marks inside the command keep the shell's
				// modes from its start.
				if self.shell.command_input.is_none() {
					self.shell.command_input = Some(ShellInput {
						key_depth:    self.vt.key_flags[0].depth(),
						paste_events: self.modes.paste_events,
					});
				}
				self.elide_started();
				self.lens_open(&cmdline, expanded.as_deref());
				self
					.events
					.push(Event::CommandStarted { cmdline, cwd: self.shell.cwd.clone() });
			},
			b'D' => {
				self.shell.prompt_input = None;
				let status = params
					.and_then(|params| std::str::from_utf8(params).ok())
					.and_then(|params| params.parse::<i32>().ok())
					.unwrap_or(0);
				#[cfg(native)]
				if self.lens_defers_end(status, payload) {
					return;
				}
				self.lens_finish(status);
				self.shell.ends_reported = true;
				self.finish_command(status, true);
				// A program's own `133;A` already ended the command; the
				// shell's end still gives its input modes back.
				self.restore_command_input();
			},
			_ => {},
		}
	}

	/// Ends the current command, if one was started with `OSC 133;C` (kitty
	/// ignores an end mark that has no matching start). `restore_input` gives
	/// the shell's input modes back.
	fn finish_command(&mut self, exit_status: i32, restore_input: bool) {
		if !self.shell.command_running {
			return;
		}
		self.shell.command_running = false;
		self.shell.command_line.clear();
		self.shell.last_exit_status = exit_status;
		// The bar of the prompt it ran at, still live over it, keeps how it
		// ended.
		self.edit_live_bar(|slot| {
			if let Some(bar) = slot {
				bar.set_status(exit_status);
			}
		});
		// Long output folds.
		self.elide_finished();
		if restore_input {
			self.restore_command_input();
		}
		// A program that died mid-work leaves its report up.
		self
			.host
			.notifications
			.set_progress(ProgressState::Unset, 0);
		self.change_status(|records| records.progress(ProgressState::Unset, 0));
		tracing::debug!(status = exit_status, "shell command finished");
		self.events.push(Event::CommandFinished { exit_status });
	}

	/// Input modes a killed program changed and never reset go back to the
	/// shell's: keyboard frames it pushed on the main screen (the shell's own,
	/// at or below the depth, stay) and paste events.
	fn restore_command_input(&mut self) {
		if let Some(input) = self.shell.command_input.take() {
			self.vt.key_flags[0].truncate(input.key_depth);
			self.modes.paste_events = input.paste_events;
		}
	}

	/// OSC 5113: a file transfer.
	fn transfer(&mut self, payload: &[u8]) {
		let actions = self.host.transfers.handle(payload);
		self.handle_transfer_actions(actions);
	}

	/// Runs the actions the file-transfer module returned and drains the
	/// batches of bulk replies it produces.
	pub(super) fn handle_transfer_actions(&mut self, actions: Vec<TransferAction>) {
		for action in actions {
			match action {
				TransferAction::Reply(bytes) => self.replies.extend_from_slice(&bytes),
				TransferAction::Ask(request) => self.events.push(Event::TransferRequest(request)),
				// The session ended; an embedder dialog for it can be closed.
				TransferAction::Done { .. } => {},
			}
		}
		let mut more = self.host.transfers.poll();
		while !more.is_empty() {
			for action in more {
				match action {
					TransferAction::Reply(bytes) => self.replies.extend_from_slice(&bytes),
					TransferAction::Ask(request) => self.events.push(Event::TransferRequest(request)),
					TransferAction::Done { .. } => {},
				}
			}
			more = self.host.transfers.poll();
		}
	}

	/// Queues `payload` as an OSC reply, terminated like the request that
	/// caused it: BEL for a BEL-terminated request, ST otherwise.
	pub(super) fn push_reply(&mut self, bell: bool, payload: &[u8]) {
		let framed = frame_reply(bell, payload);
		self.replies.extend_from_slice(&framed);
	}

	/// Queues `payload` as one packet of a clipboard read's answer, framed
	/// like the request that caused it. The screen keeps the packets whole
	/// ([`Screen::take_read_answers`]), so a multi-megabyte answer is
	/// written behind the program's input without holding up a key.
	pub(super) fn push_read_answer(&mut self, bell: bool, payload: &[u8]) {
		self.answers.push(frame_reply(bell, payload));
	}

	/// DCS `@kitty-cmd`: a remote-control command (the bytes after the
	/// prefix, the JSON object included).
	pub(super) fn remote_control(&mut self, command: &[u8]) {
		self.events.push(Event::RemoteControl(command.to_vec()));
	}
}

/// Which of the three notification escape codes arrived.
#[derive(Clone, Copy, Debug)]
enum Which {
	/// `OSC 9` (also `ConEmu` progress).
	Osc9,
	/// `OSC 99`.
	Osc99,
	/// `OSC 777`.
	Osc777,
}

/// Parses an ASCII decimal OSC code directly from bytes without UTF-8
/// validation, a leading `+` allowed as in [`str::parse`].
#[inline]
fn parse_osc_code(code: &[u8]) -> Option<u32> {
	let code = code.strip_prefix(b"+").unwrap_or(code);
	if code.is_empty() {
		return None;
	}
	let mut acc: u32 = 0;
	for &b in code {
		if !b.is_ascii_digit() {
			return None;
		}
		acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
	}
	Some(acc)
}

/// Splits an OSC payload into its numeric code and the rest.
#[inline]
fn split_code(data: &[u8]) -> (&[u8], &[u8]) {
	match memchr::memchr(b';', data) {
		Some(i) => (&data[..i], &data[i + 1..]),
		None => (data, &[]),
	}
}

/// The bytes after the first `;` of an OSC payload, if there is one.
fn after_code(data: &[u8]) -> Option<&[u8]> {
	data.iter().position(|&b| b == b';').map(|i| &data[i + 1..])
}

/// Frames an OSC reply: `ESC ] payload` plus `BEL` or `ESC \`.
pub(super) fn frame_reply(bell: bool, payload: &[u8]) -> Vec<u8> {
	let mut out = Vec::with_capacity(payload.len() + 4);
	out.extend_from_slice(b"\x1b]");
	out.extend_from_slice(payload);
	if bell {
		out.push(0x07);
	} else {
		out.extend_from_slice(b"\x1b\\");
	}
	out
}

/// `payload`, decoded like [`String::from_utf8_lossy`]: control characters
/// are dropped, then runs of whitespace become one space. Unlike
/// [`sanitize_control_codes`], `DEL` and the C0 separators survive here
/// (kitty's title regexes do not list them).
fn sanitize_title_cow(payload: &[u8]) -> std::borrow::Cow<'_, str> {
	use std::borrow::Cow;
	if is_clean_utf8_title(payload) {
		// SAFETY: `is_clean_utf8_title` validated UTF-8 and verified no dropped
		// control characters or collapsible whitespace exist.
		return Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(payload) });
	}
	let mut out = String::with_capacity(payload.len());
	let mut in_space = false;
	// A dropped control character leaves `in_space` alone: the runs of
	// whitespace are those of the text without it.
	let mut push = |c: char| {
		if matches!(c, '\u{0}'..='\u{19}' | '\u{80}'..='\u{9f}') {
			return;
		}
		let space = c.is_whitespace();
		if !(space && in_space) {
			out.push(if space { ' ' } else { c });
		}
		in_space = space;
	};
	for chunk in payload.utf8_chunks() {
		chunk.valid().chars().for_each(&mut push);
		if !chunk.invalid().is_empty() {
			push(char::REPLACEMENT_CHARACTER);
		}
	}
	Cow::Owned(out)
}

/// Whether `payload` is already valid UTF-8 requiring no control-character
/// removal or whitespace collapsing (fast zero-alloc path for ordinary window
/// titles, including UTF-8 punctuation such as em dashes).
#[inline]
fn is_clean_utf8_title(payload: &[u8]) -> bool {
	let mut prev_space = false;
	let mut i = 0;
	while i < payload.len() {
		let b = payload[i];
		if b < 0x80 {
			if b < 0x20 {
				return false;
			}
			let space = b == b' ';
			if space && prev_space {
				return false;
			}
			prev_space = space;
			i += 1;
			continue;
		}
		// Non-ASCII: validate the rest once and check only non-ASCII chars.
		let Ok(rest) = std::str::from_utf8(&payload[i..]) else {
			return false;
		};
		for c in rest.chars() {
			if matches!(c, '\u{0}'..='\u{19}' | '\u{80}'..='\u{9f}') {
				return false;
			}
			if c.is_whitespace() {
				if c != ' ' || prev_space {
					return false;
				}
				prev_space = true;
			} else {
				prev_space = false;
			}
		}
		return true;
	}
	true
}

/// Drops `\0`-`\t`, `\x0b`-`\x1f` and `DEL`-`\x9f` (so `\n` survives and the
/// caller can turn it into a space).
fn sanitize_control_codes(text: &str) -> String {
	text
		.chars()
		.filter(|&c| !matches!(c, '\u{0}'..='\u{9}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
		.collect()
}

/// Borrowed-when-possible parsing of a `file://` or `kitty-shell-cwd://` URL:
/// returns `(Some(authority), path)` with percent-decoding (for `file://`) and
/// NUL removal, or `None` for a non-URL / empty path.
///
/// The path is spelled as the shell's machine names it: [`windows_path`] for
/// a drive path (`/C:/x`, [`drive_url`]) on any machine, which only a Windows
/// shell reports: a Mac or browser window showing a remote Windows host's
/// pane hands it back to that host, whose git and file system read `C:\x`,
/// not `/C:/x`. On Windows also for the forms only a Windows shell writes
/// ([`windows_only`]: Git Bash's `/c/x`, a share's `//server/x`); any other
/// rooted path stays as it is, as a Windows window mirrors a remote Linux
/// host's panes, whose `/home/me` is no `\home\me`.
fn parse_osc7_cow(
	url: &str,
) -> Option<(Option<std::borrow::Cow<'_, str>>, std::borrow::Cow<'_, str>)> {
	use std::borrow::Cow;
	let (host, path): (Cow<'_, str>, Cow<'_, str>) =
		if let Some(rest) = url.strip_prefix("kitty-shell-cwd://") {
			let slash = memchr::memchr(b'/', rest.as_bytes())?;
			(Cow::Borrowed(&rest[..slash]), Cow::Borrowed(&rest[slash..]))
		} else {
			let rest = url.strip_prefix("file://")?;
			let slash = memchr::memchr(b'/', rest.as_bytes())?;
			let (host, rest) = rest.split_at(slash);
			let end = memchr::memchr2(b'?', b'#', rest.as_bytes()).unwrap_or(rest.len());
			let raw_path = &rest[..end];
			let dec_host = if memchr::memchr(b'%', host.as_bytes()).is_some() {
				percent::decode_str_lossy(host)
			} else {
				Cow::Borrowed(host)
			};
			let dec_path = if memchr::memchr(b'%', raw_path.as_bytes()).is_some() {
				percent::decode_str_lossy(raw_path)
			} else {
				Cow::Borrowed(raw_path)
			};
			(dec_host, dec_path)
		};
	let path: Cow<'_, str> = if memchr::memchr(0, path.as_bytes()).is_some() {
		Cow::Owned(path.replace('\0', ""))
	} else {
		path
	};
	if path.is_empty() {
		return None;
	}
	let path = if drive_url(&path) || (cfg!(windows) && windows_only(&path)) {
		Cow::Owned(windows_path(&path))
	} else {
		path
	};
	let host = if memchr::memchr(0, host.as_bytes()).is_some() {
		Cow::Owned(host.replace('\0', ""))
	} else {
		host
	};
	Some((Some(host), path))
}

/// A file URL's path as Windows names it: `/C:/x` is the drive path `C:\x`
/// (RFC 8089's form for a drive letter), `/c/x` (MSYS's, as Git Bash writes
/// it) is `C:\x`, `//server/share` the UNC path `\\server\share`, and every
/// `/` a `\`.
fn windows_path(path: &str) -> String {
	let bytes = path.as_bytes();
	let msys = bytes.len() >= 2
		&& bytes[0] == b'/'
		&& bytes[1].is_ascii_alphabetic()
		&& matches!(bytes.get(2), None | Some(b'/'));
	if msys {
		let mut native = format!("{}:", char::from(bytes[1].to_ascii_uppercase()));
		native.push_str(&path[2..].replace('/', "\\"));
		if native.len() == 2 {
			native.push('\\');
		}
		return native;
	}
	let drive = drive_url(path);
	let mut native = if drive { &path[1..] } else { path }.replace('/', "\\");
	// `C:` alone is the drive's current directory, not its root.
	if drive && native.len() == 2 {
		native.push('\\');
	}
	native
}

/// Whether a file URL's path is one only a Windows shell writes: MSYS's
/// drive form (`/c`, `/c/x`) or a share (`//server/share`).
fn windows_only(path: &str) -> bool {
	let bytes = path.as_bytes();
	path.starts_with("//")
		|| (bytes.len() >= 2
			&& bytes[0] == b'/'
			&& bytes[1].is_ascii_alphabetic()
			&& matches!(bytes.get(2), None | Some(b'/')))
}

/// Whether a file URL's path is RFC 8089's form of a Windows drive path:
/// `/C:` or `/C:/x`.
fn drive_url(path: &str) -> bool {
	let bytes = path.as_bytes();
	bytes.len() >= 3
		&& bytes[0] == b'/'
		&& bytes[1].is_ascii_alphabetic()
		&& bytes[2] == b':'
		&& matches!(bytes.get(3), None | Some(b'/'))
}

/// Parses the options of an `OSC 133;A` mark.
fn parse_prompt_mark(options: &[u8], kind: &mut Prompt, settings: &mut PromptSettings) {
	for token in options.split(|&b| b == b';') {
		match token {
			b"k=s" => *kind = Prompt::Secondary,
			b"redraw=0" => settings.redraws_prompts = false,
			b"special_key=1" => settings.uses_special_keys = true,
			b"click_events=1" => {
				settings.supports_click_events = true;
				settings.relative_click_events = false;
			},
			b"click_events=2" => {
				settings.supports_click_events = true;
				settings.relative_click_events = true;
			},
			_ => {},
		}
	}
}

/// The typed and, when the shell sent one, the alias-expanded command line
/// of a `133;C` mark's parameters: `cmdline=` (or `cmdline_url=`, which
/// takes the rest of the mark as kitty does) and `cmdline_expanded=`, each
/// `%q`-quoted and separated by unquoted `;`.
fn command_lines(params: &str) -> (String, Option<String>) {
	if params.starts_with("cmdline_url=") {
		return (decode_cmdline(params), None);
	}
	let mut typed = String::new();
	let mut expanded = None;
	for param in split_quoted(params) {
		match param.split_once('=') {
			Some(("cmdline_expanded", value)) => expanded = Some(first_shell_word(value)),
			Some(("cmdline" | "cmdline_url", _)) => typed = decode_cmdline(param),
			_ => {},
		}
	}
	(typed, expanded)
}

/// `text` split at every `;` outside shell quotes and backslash escapes.
fn split_quoted(text: &str) -> Vec<&str> {
	let mut out = Vec::new();
	let mut quote: Option<u8> = None;
	let mut start = 0;
	let mut escaped = false;
	for (i, byte) in text.bytes().enumerate() {
		if escaped {
			escaped = false;
			continue;
		}
		match (quote, byte) {
			(Some(b'\''), b'\'') | (Some(b'"'), b'"') => quote = None,
			(Some(b'\''), _) => {},
			(_, b'\\') => escaped = true,
			(None, b'\'' | b'"') => quote = Some(byte),
			(None, b';') => {
				out.push(&text[start..i]);
				start = i + 1;
			},
			_ => {},
		}
	}
	out.push(&text[start..]);
	out
}

/// `cmdline=<shell quoted value>` gives that value with its quoting removed
/// (the shells send the whole command line as one word, `%q`-encoded, so the
/// first shell word *is* the command line), `cmdline_url=<url>` a percent
/// decoded string, anything else is empty.
fn decode_cmdline(text: &str) -> String {
	let (kind, value) = text.split_once('=').unwrap_or((text, ""));
	match kind {
		"cmdline" => first_shell_word(value),
		"cmdline_url" => percent::decode_str_lossy(value).into_owned(),
		_ => String::new(),
	}
}

/// The first word of a shell quoted string, with `'…'`, `"…"`, backslash
/// escapes and backslash-newline continuations resolved.
fn first_shell_word(text: &str) -> String {
	let mut chars = text.chars().peekable();
	while chars.peek().is_some_and(|c| c.is_whitespace()) {
		chars.next();
	}
	let mut out = String::new();
	let mut quote: Option<char> = None;
	while let Some(c) = chars.next() {
		match (quote, c) {
			(Some('\''), '\'') => quote = None,
			(Some('\''), _) => out.push(c),
			(Some('"'), '"') => quote = None,
			(Some('"'), '\\') => {
				if let Some(escaped) = chars.next() {
					out.push(escaped);
				}
			},
			(Some('"'), _) => out.push(c),
			// Any other quote character (only the two above are ever stored).
			(Some(_), _) => out.push(c),
			(None, '\'' | '"') => quote = Some(c),
			(None, '\\') => {
				if chars.peek() == Some(&'\n') {
					chars.next();
				} else if let Some(escaped) = chars.next() {
					out.push(escaped);
				}
			},
			(None, c) if c.is_whitespace() => break,
			(None, _) => out.push(c),
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use stencil_encoding::base64::{Engine as _, STANDARD, decode_python};

	use super::{Screen, windows_path};
	use crate::{
		cell::Prompt,
		clipboard::{ClipboardTarget, PermissionAnswer},
		events::Event,
		notify::ProgressState,
		pointer::PointerShape,
		status::{State, Update},
	};

	/// Feeds `bytes` and returns everything they produced, as the pty would
	/// write it: plain replies first, then clipboard read answer packets.
	fn feed(screen: &mut Screen, bytes: &[u8]) -> Vec<u8> {
		screen.feed(bytes);
		let mut out = screen.take_replies();
		out.extend(screen.take_read_answers().concat());
		out
	}

	/// Feeds an escape sequence written as text.
	fn osc(screen: &mut Screen, text: &str) -> Vec<u8> {
		feed(screen, text.as_bytes())
	}

	#[test]
	fn titles_are_sanitized_and_reported_once() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]2;a\x00\x01 \t\n\x0c\rb\x07");
		assert_eq!(screen.title(), "a b");
		assert_eq!(screen.take_events(), vec![Event::TitleChanged {
			title: "a b".to_owned(),
			icon:  String::new(),
		}]);
		// Setting the same title again changes nothing.
		osc(&mut screen, "\x1b]2;a b\x1b\\");
		assert!(screen.take_events().is_empty());
		// The code is a number as `str::parse` reads one: a `+` may lead it.
		osc(&mut screen, "\x1b]+2;plus\x1b\\");
		assert_eq!(screen.title(), "plus");
		osc(&mut screen, "\x1b]++2;two\x1b\\");
		assert_eq!(screen.title(), "plus");
		// Bytes that are not UTF-8 decode as in `String::from_utf8_lossy`.
		feed(&mut screen, b"\x1b]2;\xff\xfe x  \x01 y\x07");
		assert_eq!(screen.title(), "\u{fffd}\u{fffd} x y");
		screen.take_events();
		osc(&mut screen, "\x1b]2;a b\x1b\\");
		screen.take_events();
		// OSC 1 sets only the icon.
		osc(&mut screen, "\x1b]1;icon\x07");
		assert_eq!(screen.title(), "a b");
		assert_eq!(screen.titles.icon_title, "icon");
		assert_eq!(screen.take_events(), vec![Event::TitleChanged {
			title: "a b".to_owned(),
			icon:  "icon".to_owned(),
		}]);
		// OSC 0 sets both, and an empty title resets to "".
		osc(&mut screen, "\x1b]0;both\x07");
		assert_eq!((screen.title(), screen.titles.icon_title.as_str()), ("both", "both"));
		screen.take_events();
		osc(&mut screen, "\x1b]0;\x07");
		assert_eq!((screen.title(), screen.titles.icon_title.as_str()), ("", ""));
		assert_eq!(screen.take_events(), vec![Event::TitleChanged {
			title: String::new(),
			icon:  String::new(),
		}]);
	}

	#[test]
	fn osc7_reports_the_working_directory() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]7;file://host/tmp/x\x07");
		assert_eq!(screen.cwd(), Some(Path::new("/tmp/x")));
		assert_eq!(screen.cwd_host(), Some("host"));
		assert_eq!(screen.take_events(), vec![Event::CwdChanged {
			path: Some("/tmp/x".into()),
			host: Some("host".into()),
		}]);
		// Percent escapes are decoded and any query or fragment dropped.
		osc(&mut screen, "\x1b]7;file://host/tmp/a%20b?q#f\x07");
		assert_eq!(screen.cwd(), Some(Path::new("/tmp/a b")));
		// A file URL with no authority, or `localhost`, names no host.
		osc(&mut screen, "\x1b]7;file:///tmp/c\x07");
		assert_eq!((screen.cwd(), screen.cwd_host()), (Some(Path::new("/tmp/c")), None));
		osc(&mut screen, "\x1b]7;file://LocalHost/tmp/c\x07");
		assert_eq!(screen.cwd_host(), None);
		// kitty's own scheme.
		osc(&mut screen, "\x1b]7;kitty-shell-cwd://box.lan/tmp/y\x07");
		assert_eq!((screen.cwd(), screen.cwd_host()), (Some(Path::new("/tmp/y")), Some("box.lan")));
		// The same path from another host is a change.
		screen.take_events();
		osc(&mut screen, "\x1b]7;file://other/tmp/y\x07");
		assert_eq!(screen.take_events(), vec![Event::CwdChanged {
			path: Some("/tmp/y".into()),
			host: Some("other".into()),
		}]);
		// Anything else, and an empty path, clear both.
		osc(&mut screen, "\x1b]7;not-a-url\x07");
		assert_eq!((screen.cwd(), screen.cwd_host()), (None, None));
		assert_eq!(screen.take_events(), vec![Event::CwdChanged { path: None, host: None }]);
		osc(&mut screen, "\x1b]7;not-a-url\x07");
		assert!(screen.take_events().is_empty(), "an unchanged cwd raises nothing");
	}

	#[test]
	fn osc7_from_a_wsl_shell_names_a_windows_directory_on_this_machine() {
		// The integration in WSL writes the directory as Windows names it
		// (`wsl` flag): the distribution's share, or a mounted drive.
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]7;file:////wsl.localhost/Ubuntu/home/me/a%20b\x07");
		let share = if cfg!(windows) {
			r"\\wsl.localhost\Ubuntu\home\me\a b"
		} else {
			"//wsl.localhost/Ubuntu/home/me/a b"
		};
		assert_eq!((screen.cwd(), screen.cwd_host()), (Some(Path::new(share)), None));
	}

	#[test]
	fn osc7_names_a_windows_drive_as_windows_does_on_any_machine() {
		// PowerShell on a remote Windows host, seen from a Mac: the host's
		// git and file system read the directory only as Windows spells it.
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]7;file://DESKTOP-1/C%3A/Users/me/My%20Repo\x07");
		let want = (Some(Path::new(r"C:\Users\me\My Repo")), Some("DESKTOP-1"));
		assert_eq!((screen.cwd(), screen.cwd_host()), want);
		osc(&mut screen, "\x1b]7;file:///d:\x07");
		assert_eq!(screen.cwd(), Some(Path::new(r"d:\")));
		// A colon further on is no drive.
		osc(&mut screen, "\x1b]7;file:///C:x/y\x07");
		let colon = if cfg!(windows) { r"\C:x\y" } else { "/C:x/y" };
		assert_eq!(screen.cwd(), Some(Path::new(colon)));
	}

	#[test]
	fn osc9_9_reports_the_working_directory_not_a_notification() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]9;9;\"C:\\Users\\me\\My Project\"\x1b\\");
		assert_eq!(screen.take_events(), vec![Event::CwdChanged {
			path: Some(r"C:\Users\me\My Project".into()),
			host: None,
		}]);
		// cmd's `$P` comes bare, and replaces an OSC 7 directory and its host.
		osc(&mut screen, "\x1b]7;file://box/tmp\x07");
		osc(&mut screen, "\x1b]9;9;D:\\src\x07");
		assert_eq!((screen.cwd(), screen.cwd_host()), (Some(Path::new(r"D:\src")), None));
		// An empty path says nothing.
		screen.take_events();
		osc(&mut screen, "\x1b]9;9;\x07");
		osc(&mut screen, "\x1b]9;9;\"\"\x07");
		assert!(screen.take_events().is_empty());
		assert_eq!(screen.cwd(), Some(Path::new(r"D:\src")));
	}

	#[test]
	fn file_url_paths_name_windows_drives_and_shares() {
		assert_eq!(windows_path("/C:/Users/a%b"), r"C:\Users\a%b");
		assert_eq!(windows_path("/d:"), r"d:\");
		assert_eq!(windows_path("/C:"), r"C:\");
		assert_eq!(windows_path("//server/share/dir"), r"\\server\share\dir");
		// Git Bash's (MSYS) drive form.
		assert_eq!(windows_path("/c/Users/me"), r"C:\Users\me");
		assert_eq!(windows_path("/c"), r"C:\");
		assert_eq!(windows_path("/d/"), r"D:\");
		// Not a drive: a longer name, or a colon further on.
		assert_eq!(windows_path("/cd/x"), r"\cd\x");
		assert_eq!(windows_path("/C:x"), r"\C:x");
		assert_eq!(windows_path("/tmp/x"), r"\tmp\x");
		assert_eq!(windows_path("/"), r"\");
	}

	#[test]
	fn osc7_keeps_a_remote_posix_directory_as_its_host_names_it() {
		// A Windows window mirroring a Linux host's pane: the path goes back
		// to that host, so its separators must stay `/`.
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]7;file://box/home/me/%E6%96%87%E6%A1%A3/code\x07");
		assert_eq!(screen.cwd().and_then(Path::to_str), Some("/home/me/文档/code"));
	}

	#[test]
	fn osc1337_sets_and_removes_user_variables() {
		let mut screen = Screen::new(10, 2);
		// "hello" base64 encoded.
		osc(&mut screen, "\x1b]1337;SetUserVar=greeting=aGVsbG8=\x07");
		assert_eq!(screen.user_vars(), &[("greeting".to_owned(), "hello".to_owned())][..]);
		assert_eq!(screen.take_events(), vec![Event::UserVar {
			name:  "greeting".to_owned(),
			value: Some("hello".to_owned()),
		}]);
		// Several records in one escape code; an empty value is an empty
		// string, not a removal.
		osc(&mut screen, "\x1b]1337;SetUserVar=a=Yg==;SetUserVar=b=\x07");
		assert_eq!(
			screen.user_vars(),
			&[
				("greeting".to_owned(), "hello".to_owned()),
				("a".to_owned(), "b".to_owned()),
				("b".to_owned(), String::new()),
			][..]
		);
		screen.take_events();
		// No second `=` removes the variable.
		osc(&mut screen, "\x1b]1337;SetUserVar=a\x07");
		assert_eq!(
			screen.user_vars(),
			&[("greeting".to_owned(), "hello".to_owned()), ("b".to_owned(), String::new())][..]
		);
		assert_eq!(screen.take_events(), vec![Event::UserVar { name: "a".to_owned(), value: None }]);
		// Every other OSC 1337 command is ignored.
		osc(&mut screen, "\x1b]1337;CurrentDir=/tmp\x07");
		assert_eq!(screen.user_vars().len(), 2);
		assert!(screen.take_events().is_empty());
	}

	#[test]
	fn automatic_submission_requires_a_complete_prompt_not_startup_text() {
		let mut screen = Screen::new(80, 8);
		screen.feed(b"Startup question: ");
		assert!(!screen.shell_prompt_ready());
		osc(&mut screen, "\x1b]133;B\x07");
		assert!(!screen.shell_prompt_ready(), "B without a prompt is not readiness");
		osc(&mut screen, "\x1b]133;A\x07");
		screen.feed(b"Partial prompt");
		assert!(screen.at_prompt());
		assert!(!screen.shell_prompt_ready(), "prompt start is not prompt completion");
		osc(&mut screen, "\x1b]133;B\x07");
		assert!(screen.shell_prompt_ready());
		osc(&mut screen, "\x1b]133;C\x07");
		assert!(!screen.shell_prompt_ready());
		osc(&mut screen, "\x1b]133;D;130\x07");
		assert!(!screen.shell_prompt_ready(), "an interrupted command is not a prompt");
		osc(&mut screen, "\x1b]133;A\x07");
		assert!(!screen.shell_prompt_ready(), "slow prompt hook");
		osc(&mut screen, "\x1b]133;B\x07");
		assert!(screen.shell_prompt_ready());
		screen.feed(b"\x1bc");
		assert!(!screen.shell_prompt_ready(), "reset discards prompt readiness");
	}

	#[test]
	fn the_input_start_is_where_the_prompt_ended_and_moves_with_it() {
		let mut screen = Screen::new(20, 3);
		screen.feed(b"out\r\n\x1b]133;A\x07$ \x1b]133;B\x07ls");
		assert_eq!(screen.input_start(), Some((1, 2)));
		screen.feed(b"\x1b[?25l\r\n\r\n");
		assert_eq!(screen.input_start(), Some((0, 2)), "it scrolls with the prompt, cursor hidden");
		osc(&mut screen, "\x1b]133;C\x07");
		assert_eq!(screen.input_start(), None, "a command runs");
	}

	#[test]
	fn a_prompt_filling_its_row_starts_the_input_on_the_next() {
		let mut screen = Screen::new(10, 3);
		screen.feed(b"\x1b]133;A\x07$ 1234567>\x1b]133;B\x07");
		assert_eq!(screen.input_start(), Some((1, 0)));
	}

	#[test]
	fn the_input_start_survives_a_snapshot() {
		let mut screen = Screen::new(20, 3);
		screen.feed(b"out\r\n\x1b]133;A\x07$ \x1b]133;B\x07ls");
		let copy = Screen::restore(&screen.save(), crate::Config::default()).expect("restores");
		assert_eq!(copy.input_start(), Some((1, 2)));
	}

	/// `tern wait --until prompt` with starship's two-line prompt in
	/// PowerShell, which marks only the prompt's first row.
	#[test]
	fn a_completed_prompt_of_two_lines_waits_for_a_command() {
		let mut screen = Screen::new(20, 4);
		screen.feed(b"\x1b]133;A\x07~/src\r\n");
		assert!(!screen.at_shell_prompt(), "the prompt is still being printed");
		screen.feed(b"> \x1b]133;B\x07");
		assert!(screen.at_shell_prompt());
		screen.feed(b"ls\r\n\x1b]133;C\x07");
		assert!(!screen.at_shell_prompt());
	}

	#[test]
	fn osc133_marks_rows_and_reports_commands() {
		let mut screen = Screen::new(10, 4);
		// A prompt starts at the cursor row.
		osc(&mut screen, "\x1b]133;A\x07");
		assert_eq!(screen.prompt_mark(0), Prompt::Start);
		assert!(screen.take_events().is_empty(), "an A without a command raises nothing");
		// A secondary prompt marks the row differently and keeps its options.
		osc(&mut screen, "\x1b]133;A;k=s;redraw=0;special_key=1;click_events=2\x07");
		assert_eq!(screen.prompt_mark(0), Prompt::Secondary);
		assert!(!screen.prompt_settings().redraws_prompts);
		assert!(screen.prompt_settings().uses_special_keys);
		assert!(screen.prompt_settings().supports_click_events);
		assert!(screen.prompt_settings().relative_click_events);
		// A plain A starts a fresh prompt: all options are forgotten.
		osc(&mut screen, "\x1b]133;A\x07");
		assert!(screen.prompt_settings().redraws_prompts);
		assert!(!screen.prompt_settings().uses_special_keys);
		assert!(!screen.prompt_settings().supports_click_events);
		assert_eq!(screen.prompt_mark(0), Prompt::Start);
		// C marks the output and reports the command line. The shells encode
		// the whole command line as one shell word with `%q`, so `ls\ -la`
		// decodes to the whole line, spaces included.
		osc(&mut screen, "\x1b]133;C;cmdline=ls\\ -la\x07");
		assert_eq!(screen.prompt_mark(0), Prompt::Output);
		assert_eq!(screen.take_events(), vec![Event::CommandStarted {
			cmdline: "ls -la".to_owned(),
			cwd:     None,
		}]);
		// Quotes are resolved too.
		osc(&mut screen, "\x1b]133;C;cmdline=echo\\ \\\"hi\\ there\\\"\x07");
		assert_eq!(screen.take_events(), vec![Event::CommandStarted {
			cmdline: "echo \"hi there\"".to_owned(),
			cwd:     None,
		}]);
		// D ends it with the reported status.
		osc(&mut screen, "\x1b]133;D;42\x07");
		assert_eq!(screen.last_exit_status(), 42);
		assert_eq!(screen.take_events(), vec![Event::CommandFinished { exit_status: 42 }]);
		// A stored status survives a following mark with no status, and a D
		// without a command does nothing.
		osc(&mut screen, "\x1b]133;D\x07");
		assert_eq!(screen.last_exit_status(), 42);
		assert!(screen.take_events().is_empty());
		// `cmdline_url=` is percent decoded.
		osc(&mut screen, "\x1b]133;C;cmdline_url=%2Fbin%2Fsh\x07");
		assert_eq!(screen.take_events(), vec![Event::CommandStarted {
			cmdline: "/bin/sh".to_owned(),
			cwd:     None,
		}]);
		// A following A ends the running command with status 0.
		osc(&mut screen, "\x1b]133;A\x07");
		assert_eq!(screen.last_exit_status(), 0);
		assert_eq!(screen.take_events(), vec![Event::CommandFinished { exit_status: 0 }]);
	}

	#[test]
	fn a_command_that_resets_the_terminal_still_finishes() {
		// `reset` and `kitten __benchmark__` send RIS, a program may send
		// DECSTR: the shell's command runs on and its D still ends it.
		for reset in ["\x1b]\x1b\\\x1bc", "\x1b[!p"] {
			let mut screen = Screen::new(10, 4);
			osc(&mut screen, "\x1b]133;A\x07$ \x1b]133;C;cmdline=reset\x07");
			screen.take_events();
			osc(&mut screen, reset);
			assert!(screen.command_running(), "{reset:?}");
			osc(&mut screen, "\x1b]133;D;0\x07");
			assert_eq!(
				screen.take_events(),
				vec![Event::CommandFinished { exit_status: 0 }],
				"{reset:?}"
			);
		}
	}

	#[test]
	fn redraws_prompt_only_at_a_prompt_the_shell_redraws() {
		let mut screen = Screen::new(10, 4);
		// No shell integration: no prompt known.
		osc(&mut screen, "out\r\n");
		assert!(!screen.redraws_prompt());
		// A two-line prompt: the cursor sits on the unmarked second line.
		osc(&mut screen, "\x1b]133;A\x07top\r\n$ ls");
		assert!(screen.redraws_prompt());
		// Running a command: the cursor is in its output.
		osc(&mut screen, "\x1b]133;C\x07\r\nfile\r\n");
		assert!(!screen.redraws_prompt());
		// A shell that never redraws.
		osc(&mut screen, "\x1b]133;A;redraw=0\x07$ ");
		assert!(!screen.redraws_prompt());
		// The alternate screen is the program's, whatever the main one shows.
		osc(&mut screen, "\x1b]133;A\x07$ \x1b[?1049h");
		assert!(!screen.redraws_prompt());
	}

	#[test]
	fn osc22_sets_the_pointer_shape_and_answers_queries() {
		let mut screen = Screen::new(10, 2);
		assert_eq!(screen.pointer_shape(), PointerShape::Text, "kitty's default is `beam`");
		// A BEL terminated query is answered with BEL, an ST one with ST.
		assert_eq!(osc(&mut screen, "\x1b]22;?__current__\x07"), b"\x1b]22;0\x07");
		assert_eq!(osc(&mut screen, "\x1b]22;?__default__\x1b\\"), b"\x1b]22;text\x1b\\");
		// Setting a shape raises the event the embedder applies.
		assert!(osc(&mut screen, "\x1b]22;wait\x07").is_empty());
		assert_eq!(screen.take_events(), vec![Event::PointerShape(PointerShape::Wait)]);
		assert_eq!(screen.pointer_shape(), PointerShape::Wait);
		assert_eq!(osc(&mut screen, "\x1b]22;?__current__\x07"), b"\x1b]22;wait\x07");
		// An unknown name changes nothing but is still applied (kitty
		// re-applies the pointer outside its per-name loop).
		osc(&mut screen, "\x1b]22;no-such-shape\x07");
		assert_eq!(screen.take_events(), vec![Event::PointerShape(PointerShape::Wait)]);
		// The alternate screen keeps its own stack.
		osc(&mut screen, "\x1b[?1049h");
		assert!(screen.alt_screen(), "mode 1049 enters the alternate screen");
		assert_eq!(screen.pointer_shape(), PointerShape::Text);
		osc(&mut screen, "\x1b]22;crosshair\x07");
		assert_eq!(screen.pointer_shape(), PointerShape::Crosshair);
		screen.take_events();
		osc(&mut screen, "\x1b[?1049l");
		assert_eq!(screen.pointer_shape(), PointerShape::Wait);
	}

	/// The states of the [`Event::Status`] events `screen` queued.
	fn statuses(screen: &mut Screen) -> Vec<Option<State>> {
		screen
			.take_events()
			.into_iter()
			.filter_map(|e| match e {
				Event::Status(update) => Some(update.record.map(|r| r.state)),
				_ => None,
			})
			.collect()
	}

	#[test]
	fn scheduled_deadline_survives_program_marks_but_not_the_next_command() {
		let mut screen = Screen::new(20, 4);
		osc(&mut screen, "\x1b]7578;1750000000000\x1b\\");
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;0\x07");
		for malformed in
			["", "+1", "-1", "1.5", "1;2", "18446744073709551616", "000000000000000000000"]
		{
			osc(&mut screen, &format!("\x1b]7578;{malformed}\x07"));
			assert_eq!(screen.keep_awake_until_ms().map(|ms| ms.get()), Some(1_750_000_000_000));
		}
		osc(&mut screen, "\x1b]133;C;cmdline_url=other\x07");
		assert_eq!(screen.keep_awake_until_ms(), None, "the next job inherits no deadline");

		osc(&mut screen, "\x1b]7578;1750000000000\x07");
		screen.program_exited();
		assert_eq!(screen.keep_awake_until_ms(), None, "the exiting job leaves no deadline");
	}

	#[test]
	fn program_status_is_queried_reported_and_outlived() {
		let mut screen = Screen::new(10, 2);
		// The query gets its body back, terminated like the request.
		assert_eq!(osc(&mut screen, "\x1b]7501;?\x1b\\"), b"\x1b]7501;?\x1b\\");
		assert_eq!(osc(&mut screen, "\x1b]7501;?\x07"), b"\x1b]7501;?\x07");
		assert!(screen.take_events().is_empty());
		// Each change of the current state is an event; a repeat is not.
		osc(&mut screen, "\x1b]7501;state=working:app=omp\x07");
		osc(&mut screen, "\x1b]7501;state=working:app=omp\x07");
		osc(&mut screen, "\x1b]7501;state=blocked:kind=question:app=omp:msg=T2s/\x07");
		assert_eq!(statuses(&mut screen), [Some(State::Working), Some(State::Blocked)]);
		assert_eq!(screen.status().current().and_then(|r| r.msg.as_deref()), Some("Ok?"));
		// A new prompt drops what was under way; `done` waits to be seen.
		osc(&mut screen, "\x1b]7501;state=done:id=sub\x07\x1b]133;A\x07");
		assert_eq!(statuses(&mut screen), [Some(State::Done)]);
		osc(&mut screen, "\x1b]7501;state=working\x07");
		screen.program_exited();
		assert_eq!(statuses(&mut screen), [Some(State::Working), Some(State::Done)]);
		// A full reset drops everything.
		osc(&mut screen, "\x1bc");
		assert_eq!(statuses(&mut screen), [None]);
		// A sequence past 4096 bytes is discarded whole.
		let long = format!("\x1b]7501;state=done:x={}\x1b\\", "a".repeat(4096 - 21));
		assert_eq!(long.len(), 4097);
		osc(&mut screen, &long);
		assert!(screen.status().is_empty());
		osc(&mut screen, &long.replacen("x=a", "x=", 1));
		assert_eq!(statuses(&mut screen), [Some(State::Done)]);
	}

	#[test]
	fn program_status_updates_metadata_and_selects_other_records_in_the_same_state() {
		let mut screen = Screen::new(10, 2);
		let take = |screen: &mut Screen| {
			screen
				.take_events()
				.into_iter()
				.filter_map(|e| match e {
					Event::Status(Update { record: Some(record), entered, .. }) => {
						Some((record.id, record.state, record.msg, entered))
					},
					_ => None,
				})
				.collect::<Vec<_>>()
		};
		osc(&mut screen, "\x1b]7501;state=blocked:id=build/a:msg=Rmlyc3Q/\x07");
		assert_eq!(take(&mut screen), [(
			String::from("build/a"),
			State::Blocked,
			Some(String::from("First?")),
			true
		)]);
		osc(&mut screen, "\x1b]7501;state=blocked:id=build/a:msg=TmV4dD8=\x07");
		assert_eq!(take(&mut screen), [(
			String::from("build/a"),
			State::Blocked,
			Some(String::from("Next?")),
			false
		)]);
		osc(&mut screen, "\x1b]7501;state=blocked:id=build/a:msg=TmV4dD8=\x07");
		assert!(take(&mut screen).is_empty(), "an identical report is not a new event");
		osc(&mut screen, "\x1b]7501;state=blocked:id=build/b\x07");
		assert_eq!(take(&mut screen), [(String::from("build/b"), State::Blocked, None, true)]);
		osc(&mut screen, "\x1b]7501;state=clear:id=build/b\x07");
		assert_eq!(take(&mut screen), [(
			String::from("build/a"),
			State::Blocked,
			Some(String::from("Next?")),
			true
		)]);
		osc(&mut screen, "\x1b]7501;state=working:id=build/a:progress=25\x07");
		take(&mut screen);
		osc(&mut screen, "\x1b]7501;state=working:id=build/a:progress=75\x07");
		assert_eq!(take(&mut screen), [(String::from("build/a"), State::Working, None, false)]);
		assert_eq!(screen.status().current().and_then(|r| r.progress), Some(75));
	}

	#[test]
	fn outcomes_outlive_a_programs_own_marks_but_not_the_next_commands_report() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;C;cmdline=omp\x07\x1b]7501;state=working\x07");
		osc(&mut screen, "\x1b]7501;state=error:id=job\x07");
		// omp marks a message as a whole command.
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;B\x07hi\x1b]133;C\x07\x1b]133;D;0\x07");
		osc(&mut screen, "\x1b]7501;state=working\x07");
		assert!(screen.status().get("job").is_some(), "its own marks");
		osc(&mut screen, "\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;C;cmdline_url=ls\x07");
		assert!(screen.status().get("job").is_some(), "ls reports nothing");
		statuses(&mut screen);
		osc(&mut screen, "\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;C;cmdline=omp\x07");
		osc(&mut screen, "\x1b]7501;state=working\x07");
		assert_eq!(statuses(&mut screen), [Some(State::Working)]);
		assert!(screen.status().get("job").is_none());
	}

	#[test]
	fn a_status_event_tells_progress_standing_in_from_a_report() {
		let mut screen = Screen::new(10, 2);
		let mut mapped = |output: &str| {
			osc(&mut screen, output);
			screen
				.take_events()
				.into_iter()
				.filter_map(|e| match e {
					Event::Status(update) => Some(update.mapped),
					_ => None,
				})
				.collect::<Vec<_>>()
		};
		assert_eq!(mapped("\x1b]9;4;2\x07"), [true]);
		assert_eq!(mapped("\x1b]7501;state=error\x07"), [false], "the same state, now said");
		assert!(mapped("\x1b]7501;state=error\x07").is_empty());
	}

	#[test]
	fn progress_stands_in_for_status_until_its_command_ends() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]133;C\x07\x1b]9;4;3\x07");
		assert_eq!(statuses(&mut screen), [Some(State::Working)]);
		// The command ends with its progress up: the status goes with it.
		osc(&mut screen, "\x1b]133;D;1\x07");
		assert_eq!(statuses(&mut screen), [None]);
		// A program reporting for itself is not overruled by its progress.
		osc(&mut screen, "\x1b]133;C\x07\x1b]7501;state=idle\x07\x1b]9;4;3\x07");
		assert_eq!(statuses(&mut screen), [Some(State::Idle)]);
	}

	#[test]
	fn notifications_arrive_as_events() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]9;hello\x07");
		let events = screen.take_events();
		let [Event::Notification(notification)] = events.as_slice() else {
			panic!("expected one notification, got {events:?}");
		};
		assert_eq!((notification.title.as_str(), notification.body.as_str()), ("hello", ""));
		// ConEmu progress (the status it stands in for follows it).
		osc(&mut screen, "\x1b]9;4;1;50\x07");
		assert_eq!(
			screen.take_events().first(),
			Some(&Event::Progress { state: ProgressState::Set, percent: 50 })
		);
		// OSC 777 (rxvt-unicode).
		osc(&mut screen, "\x1b]777;notify;title;body\x07");
		let shown = screen.take_events();
		let [Event::Notification(notification)] = shown.as_slice() else {
			panic!("expected one notification, got {shown:?}");
		};
		assert_eq!((notification.title.as_str(), notification.body.as_str()), ("title", "body"));
		// The OSC 99 capability query is mirrored with the request's own
		// terminator.
		let query_bytes = osc(&mut screen, "\x1b]99;i=7:p=?\x07");
		let query = String::from_utf8(query_bytes).unwrap();
		assert!(query.starts_with("\x1b]99;i=7:p=?;a=focus,report:"), "{query:?}");
		assert!(query.ends_with('\x07'), "{query:?}");
		assert!(query.contains("p=title,body,?,close,icon,alive,buttons"), "{query:?}");
		// Close requests become close events.
		osc(&mut screen, "\x1b]99;i=7:p=close\x07");
		assert!(screen.take_events().is_empty(), "an untracked id is not closed");
	}

	#[test]
	fn osc52_writes_reads_and_chunking() {
		let mut screen = Screen::new(10, 2);
		// Writing is allowed by kitty's default policy.
		osc(&mut screen, "\x1b]52;c;aGk=\x07");
		assert_eq!(screen.take_events(), vec![Event::ClipboardWrite {
			target: ClipboardTarget::Clipboard,
			data:   vec![("text/plain".to_owned(), b"hi".to_vec())],
		}]);
		// Reading asks the user first (kitty's default policy), and the
		// answer produces the read request.
		osc(&mut screen, "\x1b]52;p;?\x07");
		let prompted = screen.take_events();
		let [Event::ClipboardPermission(permission)] = prompted.as_slice() else {
			panic!("expected a permission prompt, got {prompted:?}");
		};
		assert_eq!(
			(permission.target, permission.for_write),
			(ClipboardTarget::PrimarySelection, false)
		);
		assert!(screen.take_events().is_empty());
		let prompt = permission.clone();
		screen.resolve_clipboard_permission(&prompt, PermissionAnswer::Always);
		let answered = screen.take_events();
		let [Event::ClipboardRead(read)] = answered.as_slice() else {
			panic!("expected a read request, got {answered:?}");
		};
		assert_eq!(read.target, ClipboardTarget::PrimarySelection);
		assert_eq!(read.mimes, ["text/plain"]);
		// Answering the read queues the base64 text reply as one escape code.
		let request = read.clone();
		screen.clipboard_read(&request, "text/plain", b"hi");
		assert_eq!(screen.take_read_answers(), vec![b"\x1b]52;p;aGk=\x1b\\".to_vec()]);
	}

	#[test]
	fn osc52_writes_chunked_payloads() {
		// A payload larger than the parser's escape-code limit arrives in
		// pieces; the screen must accumulate it into one write.
		let mut screen = Screen::new(10, 2);
		let data: Vec<u8> = (0..300_000u32).map(|i| b'a' + (i % 26) as u8).collect();
		let encoded = STANDARD.encode(&data);
		let mut escape = Vec::with_capacity(encoded.len() + 8);
		escape.extend_from_slice(b"\x1b]52;c;");
		escape.extend_from_slice(encoded.as_bytes());
		escape.push(0x07);
		feed(&mut screen, &escape);
		assert_eq!(screen.take_events(), vec![Event::ClipboardWrite {
			target: ClipboardTarget::Clipboard,
			data:   vec![("text/plain".to_owned(), data)],
		}]);
	}

	#[test]
	fn osc52_chunked_primary_write_keeps_its_target() {
		let mut screen = Screen::new(10, 2);
		let data: Vec<u8> = (0..300_000u32).map(|i| b'a' + (i % 26) as u8).collect();
		let encoded = STANDARD.encode(&data);
		let mut escape = Vec::with_capacity(encoded.len() + 8);
		escape.extend_from_slice(b"\x1b]52;p;");
		escape.extend_from_slice(encoded.as_bytes());
		escape.push(0x07);
		feed(&mut screen, &escape);
		assert_eq!(screen.take_events(), vec![Event::ClipboardWrite {
			target: ClipboardTarget::PrimarySelection,
			data:   vec![("text/plain".to_owned(), data)],
		}]);
		// With no write in flight, an empty where field means the clipboard.
		osc(&mut screen, "\x1b]52;;aGk=\x07");
		assert_eq!(screen.take_events(), vec![Event::ClipboardWrite {
			target: ClipboardTarget::Clipboard,
			data:   vec![("text/plain".to_owned(), b"hi".to_vec())],
		}]);
	}

	#[test]
	fn osc5522_reads_and_writes() {
		let mut screen = Screen::new(10, 2);
		// A write needs no prompt; its mime type and data live in the
		// metadata section and the payload.
		osc(&mut screen, "\x1b]5522;type=write\x07");
		osc(&mut screen, "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;aGk=\x07");
		assert!(screen.take_events().is_empty(), "the data is not committed yet");
		osc(&mut screen, "\x1b]5522;type=wdata\x07");
		assert_eq!(screen.take_events(), vec![Event::ClipboardWrite {
			target: ClipboardTarget::Clipboard,
			data:   vec![("text/plain".to_owned(), b"hi".to_vec())],
		}]);
		// A read is prompted (kitty's default policy asks), and the answer
		// produces a read request whose reply is a 5522 OK / DATA / DONE
		// sequence.
		osc(&mut screen, "\x1b]5522;type=read;dGV4dC9wbGFpbg==\x07");
		let prompted = screen.take_events();
		let [Event::ClipboardPermission(permission)] = prompted.as_slice() else {
			panic!("expected a permission prompt, got {prompted:?}");
		};
		assert_eq!(permission.target, ClipboardTarget::Clipboard);
		let prompt = permission.clone();
		screen.resolve_clipboard_permission(&prompt, PermissionAnswer::Allow);
		let answered = screen.take_events();
		let [Event::ClipboardRead(read)] = answered.as_slice() else {
			panic!("expected a read request, got {answered:?}");
		};
		assert_eq!(read.mimes, ["text/plain"]);
		let request = read.clone();
		screen.clipboard_read(&request, "text/plain", b"hi");
		let replies = String::from_utf8(screen.take_read_answers().concat()).unwrap();
		assert!(replies.contains("5522;type=read:status=OK"), "{replies:?}");
		assert!(replies.contains("status=DATA:mime=dGV4dC9wbGFpbg==;"), "{replies:?}");
		assert!(replies.contains("status=DONE"), "{replies:?}");
	}

	#[test]
	fn a_paste_event_answers_the_following_read_itself() {
		// The embedder refuses every read (Tern does): the pasted data must
		// still reach the program.
		let mut screen = Screen::new(10, 2);
		let packets = screen.paste_event(
			ClipboardTarget::Clipboard,
			vec![("text/plain".to_owned(), b"hi".to_vec())],
			"pw123",
		);
		let text = String::from_utf8(packets.concat()).unwrap();
		assert!(text.contains("status=OK") && text.contains("status=DONE"), "{text:?}");
		// The program reads the announced type with the one-time password: the
		// screen answers with the pasted bytes, asking the embedder nothing.
		let read = "\x1b]5522;type=read:name=UGFzdGUgZXZlbnQ=:pw=cHcxMjM=;dGV4dC9wbGFpbg==\x1b\\";
		let replies = String::from_utf8(osc(&mut screen, read)).unwrap();
		assert_eq!(screen.take_events(), vec![]);
		assert_eq!(
			replies,
			"\x1b]5522;type=read:status=OK\x1b\\\x1b]5522;type=read:status=DATA:\
			 mime=dGV4dC9wbGFpbg==;aGk=\x1b\\\x1b]5522;type=read:status=DONE\x1b\\"
		);
		// Spent: the same password now goes through the policy, which asks.
		osc(&mut screen, read);
		assert!(matches!(screen.take_events().as_slice(), [Event::ClipboardPermission(_)]));
	}

	#[test]
	fn osc5113_asks_for_permission_and_answers() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]5113;ac=send;id=s1\x07");
		let asked = screen.take_events();
		let [Event::TransferRequest(request)] = asked.as_slice() else {
			panic!("expected a transfer request, got {asked:?}");
		};
		assert_eq!(request.id, "s1");
		let id = request.id.clone();
		screen.permit_transfer(&id, false);
		let replies = String::from_utf8(screen.take_replies()).unwrap();
		assert!(replies.starts_with("\x1b]5113;ac=status;id=s1;st="), "{replies:?}");
		// The status is base64 on the wire ("EPERM:User refused the transfer").
		let encoded = replies
			.split("st=")
			.nth(1)
			.unwrap()
			.trim_end_matches("\x1b\\");
		let decoded = decode_python(encoded.as_bytes()).expect("status is base64");
		let status = String::from_utf8(decoded).unwrap();
		assert!(status.starts_with("EPERM"), "{status:?}");
	}

	#[test]
	fn osc72_answers_queries_and_reports_drags() {
		let mut screen = Screen::new(10, 2);
		// `t=q` is answered with a complete escape code (the drag protocol
		// frames its own replies, so the request's terminator is not used).
		let query = osc(&mut screen, "\x1b]72;t=q\x07");
		assert_eq!(query, b"\x1b]72;t=q\x1b\\");
		// Opting in to drops, then an OS drag over the window is forwarded to
		// the program.
		osc(&mut screen, "\x1b]72;t=a\x07");
		assert!(screen.take_events().is_empty(), "the ack is not an embedder event");
		screen.drag_enter((3, 1), (24, 16), &crate::dnd::DropOffer {
			mimes:     vec!["text/plain".to_owned()],
			ops:       crate::dnd::DropOps::Copy,
			from_self: false,
		});
		let replies = String::from_utf8(screen.take_replies()).unwrap();
		assert!(replies.starts_with("\x1b]72;t=m:"), "{replies:?}");
		assert!(screen.take_events().is_empty());
	}

	#[test]
	fn clipboard_refusals_follow_the_policy() {
		// Reads denied, writes allowed.
		let no_reads =
			crate::clipboard::ClipboardPolicy::from_option_string("write-clipboard write-primary");
		let config =
			crate::config::Config { clipboard: no_reads, ..crate::config::Config::default() };
		let mut screen = Screen::with_config(10, 2, config);
		// A refused read gets the empty text reply, framed with the request's
		// own terminator, and never prompts.
		assert_eq!(osc(&mut screen, "\x1b]52;c;?\x07"), b"\x1b]52;c;\x07");
		assert_eq!(osc(&mut screen, "\x1b]52;p;?\x1b\\"), b"\x1b]52;p;\x1b\\");
		assert!(screen.take_events().is_empty());
		// Writes are allowed, so they produce the event.
		osc(&mut screen, "\x1b]52;c;aGk=\x07");
		assert_eq!(screen.take_events().len(), 1);
		// The other way round: a refused write is silent (OSC 52 cannot
		// report it).
		let no_writes = crate::clipboard::ClipboardPolicy::from_option_string("read-clipboard");
		let config =
			crate::config::Config { clipboard: no_writes, ..crate::config::Config::default() };
		let mut screen = Screen::with_config(10, 2, config);
		assert!(osc(&mut screen, "\x1b]52;c;aGk=\x07").is_empty());
		assert!(screen.take_events().is_empty());
	}

	#[test]
	fn a_5522_write_can_need_permission() {
		// Writes denied by the policy, but the program offers a name and a
		// password, so the user is asked once.
		let no_writes =
			crate::clipboard::ClipboardPolicy::from_option_string("read-clipboard read-primary");
		let config =
			crate::config::Config { clipboard: no_writes, ..crate::config::Config::default() };
		let mut screen = Screen::with_config(10, 2, config);
		// `name=app`, `pw=pw` (base64).
		osc(&mut screen, "\x1b]5522;type=write:name=YXBw:pw=cHc=\x07");
		let prompted = screen.take_events();
		let [Event::ClipboardPermission(permission)] = prompted.as_slice() else {
			panic!("expected a permission prompt, got {prompted:?}");
		};
		assert!(permission.for_write, "this is a write prompt");
		let prompt = permission.clone();
		// `Always` remembers the password for the rest of the session.
		screen.resolve_clipboard_permission(&prompt, PermissionAnswer::Always);
		osc(&mut screen, "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;aGk=\x07");
		osc(&mut screen, "\x1b]5522;type=wdata\x07");
		assert_eq!(screen.take_events(), vec![Event::ClipboardWrite {
			target: ClipboardTarget::Clipboard,
			data:   vec![("text/plain".to_owned(), b"hi".to_vec())],
		}]);
		// The same password is granted now: no second prompt.
		osc(&mut screen, "\x1b]5522;type=write:name=YXBw:pw=cHc=\x07");
		assert!(screen.take_events().is_empty());
		osc(&mut screen, "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;aGk=\x07");
		osc(&mut screen, "\x1b]5522;type=wdata\x07");
		assert_eq!(screen.take_events().len(), 1);
	}

	#[test]
	fn kitty_remote_control_is_reported_but_not_executed() {
		let mut screen = Screen::new(10, 2);
		feed(&mut screen, b"\x1bP@kitty-cmd{\"cmd\":\"ls\"}\x1b\\");
		assert_eq!(screen.take_events(), vec![Event::RemoteControl(b"{\"cmd\":\"ls\"}".to_vec())]);
		// systemd's OSC 3008 is ignored, as in kitty.
		osc(&mut screen, "\x1b]3008;user=1\x07");
		assert!(screen.take_events().is_empty());
	}

	/// What Ctrl+C sends with the screen's keyboard flags.
	fn ctrl_c(screen: &Screen) -> Vec<u8> {
		use crate::{
			keys::{Key, KeyAction, KeyEvent, encode_key},
			mods::Mods,
		};
		let event = KeyEvent {
			key:             Key::Char('c'),
			mods:            Mods::CTRL,
			action:          KeyAction::Press,
			shifted_key:     None,
			base_layout_key: None,
			text:            "",
		};
		encode_key(&event, screen.key_flags(), false)
	}

	#[test]
	fn command_end_pops_keyboard_flags_the_command_left() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
		// The program pushes and is killed before popping.
		feed(&mut screen, b"\x1b[>1u\x1b[>3u");
		assert_eq!(ctrl_c(&screen), b"\x1b[99;5u");
		osc(&mut screen, "\x1b]133;D;137\x07");
		assert_eq!(screen.key_flags(), 0);
		assert_eq!(ctrl_c(&screen), b"\x03");
	}

	#[test]
	fn command_end_leaves_the_shells_keyboard_flags() {
		// The shell pushes at its prompt and pops before the command.
		let mut screen = Screen::new(10, 2);
		feed(&mut screen, b"\x1b]133;A\x07\x1b[>1u\x1b]133;B\x07\x1b[<u\x1b]133;C\x07");
		osc(&mut screen, "\x1b]133;D;0\x07");
		assert_eq!(screen.key_flags(), 0);
		// Its next prompt pushes again; the end of the next command keeps that.
		feed(&mut screen, b"\x1b]133;A\x07\x1b[>1u\x1b]133;B\x07");
		assert_eq!(screen.key_flags(), 1);
		// It pops only after 133;C: nothing is pushed back at the end.
		feed(&mut screen, b"\x1b]133;C\x07\x1b[<u");
		osc(&mut screen, "\x1b]133;D;0\x07");
		assert_eq!(screen.key_flags(), 0);
		// A frame pushed at the prompt and kept over the command stays.
		feed(&mut screen, b"\x1b]133;A\x07\x1b[>1u\x1b]133;B\x07\x1b]133;C\x07\x1b[>3u");
		osc(&mut screen, "\x1b]133;D;0\x07");
		assert_eq!(screen.key_flags(), 1);
	}

	#[test]
	fn command_end_turns_off_paste_events_the_command_left() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
		// An omp turns paste events on and is killed before turning them off.
		feed(&mut screen, b"\x1b[?5522h");
		assert!(screen.paste_events());
		osc(&mut screen, "\x1b]133;D;137\x07");
		assert!(!screen.paste_events(), "the shell would type the packets out");
		// Turned on at the prompt and kept over the command, they stay.
		feed(&mut screen, b"\x1b]133;A\x07\x1b[?5522h\x1b]133;B\x07\x1b]133;C\x07");
		osc(&mut screen, "\x1b]133;D;0\x07");
		assert!(screen.paste_events());
	}

	#[test]
	fn a_prompt_ends_input_modes_of_a_shell_that_reports_no_ends() {
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
		feed(&mut screen, b"\x1b[?5522h\x1b[>3u");
		osc(&mut screen, "\x1b]133;A\x07");
		assert!(!screen.paste_events());
		assert_eq!(screen.key_flags(), 0);
	}

	#[test]
	fn a_programs_own_prompt_mark_keeps_its_keyboard_flags() {
		// pi wraps each message in 133;A/B/C under a shell that reports ends.
		let mut screen = Screen::new(10, 2);
		osc(&mut screen, "\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
		osc(&mut screen, "\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07");
		feed(&mut screen, b"\x1b[>7u");
		feed(&mut screen, b"\x1b]133;A\x07msg\x1b]133;B\x07\x1b]133;C\x07");
		assert_eq!(screen.key_flags(), 7);
		// Killed, it leaves them to the shell's end, which pops them.
		osc(&mut screen, "\x1b]133;D;137\x07");
		assert_eq!(screen.key_flags(), 0);
	}

	#[test]
	fn keyboard_flags_stay_without_a_command_end() {
		let mut screen = Screen::new(10, 2);
		// No shell integration at all.
		feed(&mut screen, b"\x1b[>1u");
		assert_eq!(screen.key_flags(), 1);
		// A started command that never reports its end.
		feed(&mut screen, b"\x1b]133;C\x07\x1b[>3u\x1b[0m");
		assert_eq!(screen.key_flags(), 3);
		assert_eq!(ctrl_c(&screen), b"\x1b[99;5u");
	}

	#[test]
	fn a_prompt_for_a_line_ends_in_a_colon_right_before_the_cursor() {
		let after = |output: &str| {
			let mut screen = Screen::new(20, 4);
			osc(&mut screen, output);
			screen.after_prompt()
		};
		assert!(after("Password:"));
		assert!(after("Password: "));
		assert!(after("パスワード："), "a wide colon");
		assert!(after("0123456789012345678:"), "in the last column");
		assert!(after("0123456789012345678: "), "its blank wrapped to the next row");
		assert!(after("012345678901234567: "), "its blank in the last column");
		assert!(after("012345678901234567:  "), "a blank on either row");
		for output in ["", "Password", "Password:   ", "Go? ", "a:\x1b[?25l", "\x1b[?1049ha:"] {
			assert!(!after(output), "{output:?}");
		}
		for output in
			["0123456789012345678:   ", "0123456789012345678:\r\n ", "0123456789012345678? "]
		{
			assert!(!after(output), "{output:?}");
		}
	}

	#[test]
	fn only_what_changes_the_text_counts_as_printed() {
		let mut s = Screen::new(40, 6);
		osc(&mut s, "Reading the list\r\nPassword: ");
		let before = s.printed();
		s.resize(7, 4);
		s.resize(40, 6);
		s.select((0, 0), (1, 1));
		s.feed(b"\x1b]2;title\x07\x1b[31m");
		assert_eq!(s.printed(), before);
		for output in
			["\rPassword: ", "\x1b[b", "\x1b]66;;:\x07", "\n", "\x1b[2K", "\x1b[2J", "\x1bc"]
		{
			let before = s.printed();
			s.feed(output.as_bytes());
			assert_ne!(s.printed(), before, "{output:?}");
		}
	}
}
