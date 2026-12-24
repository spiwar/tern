//! Prompt bars ([`crate::prompt_bar`]): the information line of a shell
//! prompt, which the terminal draws natively in a block above the prompt's
//! first row, with the prompt itself over the row's first columns. A bar is
//! stored on the row below it (`Line::bar`), which keeps its own text, and
//! moves with that row. Bars belong to the main screen; the alternate
//! screen's rows never carry one.
//!
//! The shell sends the next prompt's bar (`p`) before it prints the prompt;
//! the screen keeps it ([`Bars::next`]) until the prompt starts (`OSC
//! 133;A`), attaches it to the cursor's row as the live bar and remembers it
//! as the current one ([`Bars::current`]), apart from any row: a prompt start
//! without a new bar redraws the current prompt, wherever its row went. The
//! bar it supersedes turns past, or collapsed when ephemeral.
//!
//! A shell that reports its state (`s`, `m`) has Tern draw the bar
//! ([`Bars::config`]); one that also sends a bar of its own (`p`, `u`: zsh's
//! powerlevel10k emulation) has the prompt keep both, and the configuration
//! picks: a preset draws the state, `imported` shows the shell's bar, or
//! none. A new configuration draws every bar again from what it kept.
//!
//! Rows in the scrollback are packed, so the scrollback's bars are indexed
//! on the side (`bar_index`, absolute line numbers oldest first, like the
//! surface anchors) and kept in step by every path that moves lines in or
//! out of it, and stamped, so that a drawer can tell when they changed
//! ([`Screen::history_bars_stamp`]); bars in the grid are found by scanning
//! its rows. At most one row's bar is live: the current prompt's.

use std::{
	collections::{VecDeque, vec_deque},
	ops::{Deref, DerefMut},
	sync::{Arc, atomic::Ordering},
};

use super::{NEXT_VERSION, Screen};
use crate::{
	Event,
	cell::Line,
	prompt_bar::{
		BarState, Inputs, Message, PromptBar, RowBar,
		design::TermColors,
		model::{PromptConfig, ShellState, Values},
	},
};

/// The prompt bars' lifecycle beyond the rows that carry them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Bars {
	/// The next prompt's bar (`p`), until its prompt starts.
	pub next:        Option<Arc<PromptBar>>,
	/// The next prompt's shell state (`s`), until its prompt starts: Tern
	/// draws its bar then.
	pub next_state:  Option<ShellState>,
	/// The current prompt's bar, kept even when its row was blanked.
	pub current:     Option<Arc<PromptBar>>,
	/// The current bar's prompt is up (from `OSC 133;A` to `C`): updates
	/// reach it.
	pub up:          bool,
	/// How Tern draws bars.
	pub config:      PromptConfig,
	/// The values Tern's segments computed for the pane, latest first.
	pub values:      Arc<Values>,
	/// Enters sent on an empty prompt, current or predicted, that the shell
	/// hasn't accepted yet: each of the next line feeds is the shell
	/// accepting one ([`Screen::prompt_bar_keys`]).
	pub enters:      u32,
	/// Input other than a bare Enter was sent while the current prompt was
	/// up: its row may not show it yet (the shell's echo lags), so an Enter
	/// is not known to be empty.
	pub typed:       bool,
	/// Input was sent while no prompt was up (a command ran, or a predicted
	/// prompt hadn't started): it's the next prompt's ([`Self::typed`] when
	/// it starts).
	pub typed_ahead: bool,
	/// The bar the next prompt was predicted to show is live on the row
	/// that prompt goes to; this is what it superseded.
	pub predicted:   Option<Predicted>,
	/// Where a predicted prompt's input will start, (grid row, column): the
	/// cursor is shown there until that prompt's input starts (`OSC 133;B`)
	/// rather than at the row's start ([`Screen::cursor_cell`]).
	pub cursor:      Option<(usize, usize)>,
	/// The shell's own bar (`p`) of the latest prompt in a fresh shell's
	/// state, and where ([`Screen::fresh_prompt_bar`]).
	pub fresh:       Option<FreshBar>,
	/// That prompt is up: its bar's updates (`u`) reach [`Self::fresh`].
	pub fresh_up:    bool,
	/// The shell's own bar the first prompt is expected to bring, which the
	/// predicted one shows in [`crate::PromptStyle::Imported`]
	/// ([`Screen::expect_shell_bar`]).
	pub expected:    Option<Arc<PromptBar>>,
}

/// The shell's own bar of a prompt in a fresh shell's state ([`Bars::fresh`],
/// [`looks_fresh`]): what a shell starting in its directory shows first.
#[derive(Clone, Debug)]
pub(crate) struct FreshBar {
	/// The screen's directory when it showed (`OSC 7`).
	pub cwd: String,
	/// The bar, with the updates it took while up.
	pub bar: Arc<PromptBar>,
}

/// The scrollback's indexed bars: (absolute line, bar), oldest first. Every
/// mutable access takes a new stamp, so no edit of them goes unseen by
/// [`Screen::history_bars_stamp`].
#[derive(Clone, Debug)]
pub(super) struct BarIndex {
	/// The bars.
	rows:  VecDeque<(u64, RowBar)>,
	/// Differs from every other index's and from this one's before its last
	/// mutable access.
	stamp: u64,
}

impl Default for BarIndex {
	fn default() -> Self {
		Self { rows: VecDeque::new(), stamp: NEXT_VERSION.fetch_add(1, Ordering::Relaxed) }
	}
}

impl Deref for BarIndex {
	type Target = VecDeque<(u64, RowBar)>;

	fn deref(&self) -> &Self::Target {
		&self.rows
	}
}

impl DerefMut for BarIndex {
	fn deref_mut(&mut self) -> &mut Self::Target {
		self.stamp = NEXT_VERSION.fetch_add(1, Ordering::Relaxed);
		&mut self.rows
	}
}

impl<'a> IntoIterator for &'a mut BarIndex {
	type IntoIter = vec_deque::IterMut<'a, (u64, RowBar)>;
	type Item = &'a mut (u64, RowBar);

	fn into_iter(self) -> Self::IntoIter {
		self.deref_mut().iter_mut()
	}
}

/// What a predicted prompt ([`Bars::predicted`]) superseded, to put back
/// when no prompt comes.
#[derive(Clone, Debug)]
pub(crate) struct Predicted {
	/// The bar it superseded (the provisional bar shows the same).
	bar: Arc<PromptBar>,
	/// Its prompt was up.
	up:  bool,
}

impl Screen {
	/// The prompt bar drawn above visible row `row` (honoring the scroll
	/// offset, like [`Screen::runs`]); `None` for a row without one, for one
	/// whose bar draws nothing ([`PromptBar::shows`]) and while the
	/// alternate screen is shown.
	#[must_use]
	pub fn prompt_bar(&self, row: u16) -> Option<RowBar> {
		self.prompt_bar_at_range(self.range_row(usize::from(row)))
	}

	/// Range-row counterpart of [`Screen::prompt_bar`].
	#[must_use]
	pub fn prompt_bar_at_range(&self, row: i64) -> Option<RowBar> {
		if self.alt_screen() {
			return None;
		}
		self
			.line_at_range(row)?
			.bar
			.clone()
			.filter(|bar| bar.bar.shows())
	}

	/// Every prompt bar of the main buffer, oldest first, with the range row
	/// it is drawn above (like [`Screen::anchors`]: a grid row at offset 0,
	/// negative for the scrollback), but those that draw nothing
	/// ([`PromptBar::shows`]). Nothing while the alternate screen is
	/// active. A pass over the scrollback's bars and the grid's rows: a
	/// drawer reads [`Screen::history_bars`] only when
	/// [`Screen::history_bars_stamp`] changed.
	#[must_use]
	pub fn prompt_bars(&self) -> Vec<(i64, RowBar)> {
		self
			.history_bars()
			.chain(self.grid_bars())
			.map(|(row, bar)| (row, bar.clone()))
			.collect()
	}

	/// The prompt bars in the scrollback, oldest first, with the range row
	/// each is drawn above (negative), but those that draw nothing
	/// ([`PromptBar::shows`]). Nothing while the alternate screen is
	/// active. A pass over every bar of the scrollback.
	pub fn history_bars(&self) -> impl Iterator<Item = (i64, &RowBar)> {
		(!self.alt_screen())
			.then(|| self.shell.bar_index.iter())
			.into_iter()
			.flatten()
			.filter(|(_, bar)| bar.bar.shows())
			.map(|(abs, bar)| (abs.wrapping_sub(self.scroll.pushed).cast_signed(), bar))
	}

	/// The prompt bars in the grid, top row first, with the range row each
	/// is drawn above (its grid row), but those that draw nothing
	/// ([`PromptBar::shows`]). Nothing while the alternate screen is
	/// active. A pass over the grid's rows, whatever the scrollback holds.
	pub fn grid_bars(&self) -> impl Iterator<Item = (i64, &RowBar)> {
		(!self.alt_screen())
			.then(|| self.grid.iter())
			.into_iter()
			.flatten()
			.enumerate()
			.filter_map(|(row, line)| {
				let bar = line.bar.as_ref().filter(|bar| bar.bar.shows())?;
				Some((i64::try_from(row).unwrap_or(i64::MAX), bar))
			})
	}

	/// Identifies what [`Screen::history_bars`] yields, rows included: equal
	/// stamps, of any screens, mean the same bars at the same rows. Changes
	/// with every edit of the scrollback's bars and every line pushed or
	/// taken back; `(0, 0)` while the alternate screen is active.
	#[must_use]
	pub const fn history_bars_stamp(&self) -> (u64, u64) {
		if self.alt_screen() {
			return (0, 0);
		}
		(self.shell.bar_index.stamp, self.scroll.pushed)
	}

	/// Whether the live bar's prompt is up: shown and taking input, before
	/// its command starts.
	#[must_use]
	pub const fn prompt_bar_up(&self) -> bool {
		self.shell.bars.up && self.shell.bars.current.is_some()
	}

	/// An `APC npp;…` string: `inner` is what follows `npp;`. Ignored when
	/// malformed and on the alternate screen.
	pub(super) fn prompt_bar_apc(&mut self, inner: &[u8]) {
		if self.alt_screen() {
			return;
		}
		match Message::parse(inner) {
			Some(Message::Prompt(bar)) => self.shell.bars.next = Some(bar),
			Some(Message::State(state)) => {
				self
					.events
					.push(Event::PromptState { state: state.clone(), new_prompt: true });
				self.shell.bars.next_state = Some(state);
			},
			Some(Message::StateUpdate(state)) => {
				self
					.events
					.push(Event::PromptState { state: state.clone(), new_prompt: false });
				if self.prompt_bar_up()
					&& let Some(inputs) = self.shell.bars.current.as_ref().and_then(|b| b.inputs())
				{
					let inputs = Inputs { state, ..Inputs::clone(inputs) };
					self.replace_current(PromptBar::tern(Arc::new(inputs)));
				}
			},
			Some(Message::Update(bar)) if self.prompt_bar_up() => {
				if self.shell.bars.fresh_up
					&& let Some(fresh) = &mut self.shell.bars.fresh
				{
					fresh.bar = Arc::clone(&bar);
				}
				// The shell's half of a bar Tern draws from both.
				let bar = match self.shell.bars.current.as_ref().and_then(|b| b.inputs()) {
					Some(inputs) => {
						let inputs = Inputs { shell: Some(bar), ..Inputs::clone(inputs) };
						Arc::new(PromptBar::tern(Arc::new(inputs)))
					},
					None => bar,
				};
				self.shell.bars.current = Some(Arc::clone(&bar));
				self.edit_live_bar(|slot| {
					if let Some(live) = slot {
						live.bar = bar;
					}
				});
			},
			Some(Message::Update(_)) | None => {},
		}
	}

	/// A prompt starts on the cursor's row (`OSC 133;A`, not a secondary
	/// prompt): a waiting bar becomes the current one there and supersedes
	/// the one before; without one, the current bar moves to this row (the
	/// prompt is redrawn). A prompt start without a bar while the current
	/// prompt's command runs is another program's (a nested shell, an ssh
	/// session's) and leaves the bar where it is.
	pub(super) fn prompt_bar_start(&mut self) {
		// Enters chained on a predicted prompt stay queued for this one.
		self.shell.bars.typed = std::mem::take(&mut self.shell.bars.typed_ahead);
		if self.alt_screen() {
			return;
		}
		self.ahead_prompt_start();
		let row = self.cursor.row;
		let predicted = self.shell.bars.predicted.take().is_some();
		// The shell's state makes a bar Tern draws (keeping the shell's own
		// bar, if it sent one, for the imported style); a bar alone is the
		// shell's.
		let shell = self.shell.bars.next.take();
		// A prompt in a fresh shell's state shows what a shell starting in
		// its directory would.
		self.shell.bars.fresh_up = false;
		if let Some((bar, state)) = shell.as_ref().zip(self.shell.bars.next_state.as_ref())
			&& looks_fresh(state)
		{
			let cwd = self.cwd_text();
			if !cwd.is_empty() {
				self.shell.bars.fresh = Some(FreshBar { cwd, bar: Arc::clone(bar) });
				self.shell.bars.fresh_up = true;
			}
		}
		let next = match self.shell.bars.next_state.take() {
			Some(state) => Some(Arc::new(PromptBar::tern(Arc::new(Inputs {
				config: self.shell.bars.config.clone(),
				state,
				values: Arc::clone(&self.shell.bars.values),
				cwd: self.cwd_text(),
				dark: self.is_dark(),
				term: Some(self.term_colors()),
				shell,
				columns: None,
				command: None,
			})))),
			None => shell,
		};
		let on_row = self.grid[row].bar.as_ref().is_some_and(RowBar::live);
		if let Some(next) = next {
			if predicted {
				// The prediction superseded the bar already: the provisional
				// one takes the real one's content where it is, or goes.
				if !on_row {
					self.edit_live_bar(|slot| *slot = None);
				}
			} else {
				self.supersede_live_bar();
			}
			self.shell.bars.current = Some(Arc::clone(&next));
			self.grid[row].bar = Some(RowBar::new(next, BarState::Live));
		} else if (self.shell.bars.up || predicted)
			&& let Some(current) = self.shell.bars.current.clone()
		{
			if !on_row {
				self.edit_live_bar(|slot| *slot = None);
				let bar = RowBar::new(current, BarState::Live);
				self.grid[row].bar = Some(bar);
			}
		} else {
			return;
		}
		self.shell.bars.up = true;
	}

	/// The live bar's prompt is over and a new one superseded it: it turns
	/// past, or collapsed when ephemeral.
	fn supersede_live_bar(&mut self) {
		self.edit_live_bar(|slot| {
			if let Some(bar) = slot {
				bar.state = if bar.bar.ephemeral {
					BarState::Collapsed
				} else {
					BarState::Past
				};
			}
		});
	}

	/// Input the user sent the program: an Enter on the current prompt's
	/// empty input (`\r`, `\n`, or the kitty keyboard protocol's Enter) is
	/// certain to end in a new prompt identical to this one but for the
	/// time, so the shell's line feed accepting it shows that prompt's bar
	/// at once ([`Screen::prompt_bar_predicted`]) rather than when the shell
	/// gets to report it. Enters sent while that prediction waits for its
	/// prompt chain: each is the predicted prompt's own empty Enter, queued
	/// until the shell accepts it with the line feed after that prompt
	/// ([`Bars::enters`]). An Enter after anything else was typed at this
	/// prompt (or, ahead, at the next) predicts nothing, whatever its row
	/// shows (the echo may not have arrived), and drops the queue; a key
	/// release counts as nothing.
	pub(crate) fn prompt_bar_keys(&mut self, bytes: &[u8]) {
		const ENTERS: [&[u8]; 6] =
			[b"\r", b"\n", b"\x1b[13u", b"\x1b[13;1u", b"\x1b[13;1:1u", b"\x1b[57414u"];
		if bytes.starts_with(b"\x1b[") && bytes.ends_with(b":3u") {
			return;
		}
		let enter = ENTERS.contains(&bytes);
		let up = self.prompt_bar_up();
		let empty = if up {
			!self.shell.bars.typed && self.prompt_input_empty()
		} else {
			self.shell.bars.predicted.is_some() && !self.shell.bars.typed_ahead
		};
		if enter && empty {
			self.shell.bars.enters += 1;
			return;
		}
		self.shell.bars.enters = 0;
		if up {
			self.shell.bars.typed = true;
		} else {
			self.shell.bars.typed_ahead = true;
		}
	}

	/// Whether the current prompt is up with nothing typed: the cursor where
	/// its input starts and nothing but blanks after it (an autosuggestion's
	/// gray text counts as input).
	fn prompt_input_empty(&self) -> bool {
		if self.alt_screen() || self.shell.command_running || !self.prompt_bar_up() {
			return false;
		}
		let (Some(first), Some((below, col))) = (self.prompt_row(), self.shell.prompt_input) else {
			return false;
		};
		let row = first + below;
		let blank = |c: &crate::cell::Cell| matches!(c.ch(), '\0' | ' ');
		self.cursor.row == row
			&& self.cursor.col == col
			&& self.grid[row].cells().iter().skip(col).all(blank)
			&& self
				.grid
				.iter()
				.skip(row + 1)
				.all(|line| line.cells().iter().all(blank))
	}

	/// A line feed moved the cursor to a new row: when it accepts an empty
	/// Enter, the next prompt's bar goes there now (the current one's
	/// content; its own arrives with the prompt), superseding the current
	/// one as that prompt will.
	pub(super) fn prompt_bar_newline(&mut self) {
		if self.shell.bars.enters == 0 {
			return;
		}
		self.shell.bars.enters -= 1;
		if self.alt_screen() {
			return;
		}
		let Some(current) = self.shell.bars.current.clone() else {
			return;
		};
		self.supersede_live_bar();
		let row = self.cursor.row;
		self.grid[row].bar = Some(RowBar::new(Arc::clone(&current), BarState::Live));
		// The next prompt's input starts where this one's did, on the
		// cursor's row when it starts on the prompt's first.
		self.shell.bars.cursor = match self.shell.prompt_input {
			Some((0, col)) => Some((row, col)),
			_ => None,
		};
		self.shell.bars.predicted = Some(Predicted { bar: current, up: self.shell.bars.up });
		self.shell.bars.up = false;
		self.shell.bars.typed = false;
	}

	/// Where the cursor is shown while a predicted prompt
	/// ([`Screen::prompt_bar_keys`], or the first one, `screen/ahead.rs`) is
	/// on its way: where that prompt's input will start (after what was
	/// typed for the first), so the cursor doesn't visit the row's start
	/// while the shell draws it. `None` without a prediction, once its input
	/// starts (`OSC 133;B`; the first one's once the shell echoes what was
	/// typed), or once the cursor left that row or went past that column
	/// (output after all).
	pub(super) fn predicted_cursor(&self) -> Option<(usize, usize)> {
		let (row, col) = self.ahead_cursor().or(self.shell.bars.cursor)?;
		(self.cursor.row == row && self.cursor.col <= col && !self.alt_screen()).then_some((row, col))
	}

	/// The current prompt's input starts (`OSC 133;B`): the cursor shown is
	/// the real one again, and a bar Tern draws fits its prompt into the
	/// columns the shell printed on the prompt's row, whatever style draws
	/// it later.
	pub(super) fn prompt_bar_input(&mut self) {
		self.shell.bars.cursor = None;
		let Some((0, col)) = self.shell.prompt_input else {
			return;
		};
		let columns = u16::try_from(col).ok();
		if let Some(inputs) = self.shell.bars.current.as_ref().and_then(|b| b.inputs())
			&& self.prompt_bar_up()
			&& inputs.columns != columns
		{
			let inputs = Inputs { columns, ..Inputs::clone(inputs) };
			self.replace_current(PromptBar::tern(Arc::new(inputs)));
		}
	}

	/// Whether a predicted prompt's bar ([`Screen::prompt_bar_keys`]) waits
	/// for its prompt to start.
	#[must_use]
	pub const fn prompt_bar_predicted(&self) -> bool {
		self.shell.bars.predicted.is_some()
	}

	/// The predicted prompt didn't come (the Enter did something else, or a
	/// command started): its bar goes and the one it superseded is live
	/// again.
	pub fn cancel_prompt_bar_prediction(&mut self) {
		self.shell.bars.enters = 0;
		self.shell.bars.cursor = None;
		let Some(Predicted { bar, up }) = self.shell.bars.predicted.take() else {
			return;
		};
		self.touch();
		self.edit_live_bar(|slot| *slot = None);
		self.edit_bar(
			|row| !row.live() && Arc::ptr_eq(&row.bar, &bar),
			|slot| {
				if let Some(row) = slot {
					row.state = BarState::Live;
				}
			},
		);
		self.shell.bars.up = up;
	}

	/// How Tern draws this screen's bars.
	#[must_use]
	pub const fn prompt_config(&self) -> &PromptConfig {
		&self.shell.bars.config
	}

	/// Draws Tern's bars with `config` from now on: every bar Tern drew, on
	/// screen and in the scrollback, is drawn again with it (each from its
	/// own prompt's state and values).
	pub fn set_prompt_config(&mut self, config: PromptConfig) {
		if config == self.shell.bars.config {
			return;
		}
		self.touch();
		self.shell.bars.config = config;
		let config = self.shell.bars.config.clone();
		self.redraw_tern_bars(|inputs, state| {
			inputs.config = config.clone();
			// An earlier prompt's bar collapses, or stays, as the
			// configuration says now.
			if *state != BarState::Live {
				*state = if config.parts.collapse {
					BarState::Collapsed
				} else {
					BarState::Past
				};
			}
		});
		self.ahead_redraw();
	}

	/// The terminal's colors changed (a theme change, OSC 4, 10, 11): bars
	/// Tern drew in other colors are drawn again, every palette in its
	/// variant for the background and `tern`'s tints from the new colors.
	pub(super) fn prompt_bar_theme(&mut self) {
		let has_bars = self.shell.bars.current.is_some()
			|| !self.shell.bar_index.is_empty()
			|| self.shell.ahead.is_some();
		if !has_bars {
			return;
		}
		let (dark, term) = (self.is_dark(), Some(self.term_colors()));
		self.redraw_tern_bars(|inputs, _| {
			inputs.dark = dark;
			inputs.term = term;
		});
		self.ahead_redraw();
	}

	/// The terminal's resolved colors now, which the `tern` palette tints
	/// its blocks from ([`PromptConfig::render_on`]).
	#[must_use]
	pub fn term_colors(&self) -> TermColors {
		TermColors::of(&self.palette)
	}

	/// Draws every bar Tern drew again, on screen, in the scrollback and the
	/// current one, after `edit` changed its inputs (and its row's state).
	fn redraw_tern_bars(&mut self, edit: impl Fn(&mut Inputs, &mut BarState)) {
		let redraw = |slot: &mut Option<RowBar>| {
			if let Some(row) = slot
				&& let Some(inputs) = row.bar.inputs()
			{
				let mut edited = Inputs::clone(inputs);
				edit(&mut edited, &mut row.state);
				if edited != **inputs {
					row.bar = Arc::new(PromptBar::tern(Arc::new(edited)));
				}
			}
		};
		for line in self
			.grid
			.iter_mut()
			.chain(self.scroll.main_stash.iter_mut().flatten())
		{
			redraw(&mut line.bar);
		}
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		for (abs, bar) in &mut self.shell.bar_index {
			let mut slot = Some(bar.clone());
			redraw(&mut slot);
			if let Some(redrawn) = slot {
				if let Ok(index) = usize::try_from(*abs - oldest)
					&& let Some(line) = self.scroll.history.get_mut(index)
				{
					line.bar = Some(redrawn.clone());
				}
				*bar = redrawn;
			}
		}
		if let Some(inputs) = self.shell.bars.current.as_ref().and_then(|b| b.inputs()) {
			let mut edited = Inputs::clone(inputs);
			edit(&mut edited, &mut BarState::Live);
			if edited != **inputs {
				self.shell.bars.current = Some(Arc::new(PromptBar::tern(Arc::new(edited))));
			}
		}
	}

	/// The values Tern's segments computed for this pane: the next prompt's
	/// bar shows them, and so does the current one while its prompt is up.
	pub fn set_prompt_values(&mut self, values: Arc<Values>) {
		if values == self.shell.bars.values {
			return;
		}
		self.touch();
		self.shell.bars.values = values;
		self.redraw_current();
		self.ahead_redraw();
	}

	/// The screen's directory changed (OSC 7): the current bar's directory
	/// follows while its prompt is up.
	pub(super) fn prompt_bar_cwd(&mut self) {
		self.redraw_current();
		self.ahead_redraw();
	}

	/// Draws the current bar again from the latest values and directory,
	/// while its prompt is up and Tern draws it.
	fn redraw_current(&mut self) {
		if !self.prompt_bar_up() {
			return;
		}
		let Some(inputs) = self.shell.bars.current.as_ref().and_then(|b| b.inputs()) else {
			return;
		};
		let inputs = Inputs {
			values: Arc::clone(&self.shell.bars.values),
			cwd: self.cwd_text(),
			dark: self.is_dark(),
			term: Some(self.term_colors()),
			..Inputs::clone(inputs)
		};
		self.replace_current(PromptBar::tern(Arc::new(inputs)));
	}

	/// The current bar is now `bar`, on its row too.
	fn replace_current(&mut self, bar: PromptBar) {
		let bar = Arc::new(bar);
		self.shell.bars.current = Some(Arc::clone(&bar));
		self.edit_live_bar(|slot| {
			if let Some(live) = slot {
				live.bar = bar;
			}
		});
	}

	/// The screen's directory as Tern's bars take it; empty when unknown.
	pub(super) fn cwd_text(&self) -> String {
		self
			.shell
			.cwd
			.as_ref()
			.map_or_default(|cwd| cwd.to_string_lossy().into_owned())
	}

	/// The current prompt's command starts (`OSC 133;C`): its bar stays live,
	/// but updates no longer reach it. A bar predicted for the next prompt
	/// goes, and the command's prompt's bar is live again.
	pub(super) fn prompt_bar_command(&mut self) {
		// A command after all: the predicted prompt isn't coming, the bar
		// stays over the command as without a prediction.
		self.cancel_prompt_bar_prediction();
		self.shell.bars.up = false;
		self.shell.bars.fresh_up = false;
		self.shell.bars.typed = false;
		self.shell.bars.typed_ahead = false;
	}

	/// The command line the shell said it runs at the current prompt (after
	/// [`Screen::prompt_bar_command`]): a bar Tern draws keeps it, so it
	/// stays with the prompt's row ([`Screen::command_at`]), when the host
	/// asks ([`crate::SurfaceEnv::keep_commands`]). A program's own marks
	/// inside the command leave the first one.
	pub(super) fn prompt_bar_command_line(&mut self, line: &str) {
		if !self.tsp.surfaces.env.keep_commands {
			return;
		}
		if let Some(inputs) = self.shell.bars.current.as_ref().and_then(|b| b.inputs())
			&& inputs.command.is_none()
			&& !line.is_empty()
		{
			let inputs = Inputs { command: Some(line.into()), ..Inputs::clone(inputs) };
			self.replace_current(PromptBar::tern(Arc::new(inputs)));
		}
	}

	/// The shell's own bar (`npp;p`, the imported style's) of this screen's
	/// latest prompt in a fresh shell's state (the last command, if any,
	/// succeeded quickly; no jobs), with the directory it showed in: what the
	/// first prompt of a shell starting there shows. The latest version while
	/// that prompt is up (an async git status arrived); `None` before such a
	/// prompt, or when its shell sent no bar of its own.
	#[must_use]
	pub fn fresh_prompt_bar(&self) -> Option<(&str, &Arc<PromptBar>)> {
		self
			.shell
			.bars
			.fresh
			.as_ref()
			.map(|fresh| (fresh.cwd.as_str(), &fresh.bar))
	}

	/// The first prompt is expected to bring the shell's own bar `bar`
	/// (another screen's [`Screen::fresh_prompt_bar`] in the directory the
	/// shell starts in): in [`crate::PromptStyle::Imported`], whose bars the
	/// shell draws, the predicted prompt
	/// ([`crate::Terminal::expect_prompt`]) shows it, as powerlevel10k's
	/// instant prompt would.
	pub fn expect_shell_bar(&mut self, bar: Arc<PromptBar>) {
		self.shell.bars.expected = Some(bar);
		self.ahead_redraw();
	}

	/// Runs `edit` on the bar slot of the row carrying the live bar, in the
	/// main buffer's grid or its scrollback; nothing without a live bar.
	pub(super) fn edit_live_bar(&mut self, edit: impl FnOnce(&mut Option<RowBar>)) {
		self.edit_bar(RowBar::live, edit);
	}

	/// Runs `edit` on the bar slot of the newest row whose bar is `wanted`,
	/// in the main buffer's grid or its scrollback; nothing without one.
	fn edit_bar(
		&mut self,
		wanted: impl Fn(&RowBar) -> bool,
		edit: impl FnOnce(&mut Option<RowBar>),
	) {
		let is = |line: &Line| line.bar.as_ref().is_some_and(&wanted);
		let grid = self.scroll.main_stash.as_mut().unwrap_or(&mut self.grid);
		if let Some(line) = grid.iter_mut().rev().find(|line| is(line)) {
			edit(&mut line.bar);
			return;
		}
		let Some(at) = self
			.shell
			.bar_index
			.iter()
			.rposition(|(_, bar)| wanted(bar))
		else {
			return;
		};
		let (abs, bar) = self.shell.bar_index[at].clone();
		let mut slot = Some(bar);
		edit(&mut slot);
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		if let Ok(index) = usize::try_from(abs - oldest)
			&& let Some(line) = self.scroll.history.get_mut(index)
		{
			line.bar.clone_from(&slot);
		}
		match slot {
			Some(bar) => self.shell.bar_index[at].1 = bar,
			None => {
				self.shell.bar_index.remove(at);
			},
		}
	}

	/// A line entered the scrollback as its newest, absolute line `abs`.
	pub(super) fn bar_line_pushed(&mut self, abs: u64, line: &Line) {
		if let Some(bar) = &line.bar {
			self.shell.bar_index.push_back((abs, bar.clone()));
		}
	}

	/// Lines left either end of the scrollback: their bars leave the index.
	pub(super) fn bar_index_trim(&mut self) {
		// Every evicted line comes here: most outputs have no bars at all.
		if self.shell.bar_index.is_empty() {
			return;
		}
		let oldest = self.scroll.pushed - self.scroll.history.len() as u64;
		while self
			.shell
			.bar_index
			.pop_front_if(|(abs, _)| *abs < oldest)
			.is_some()
		{}
		while self
			.shell
			.bar_index
			.pop_back_if(|(abs, _)| *abs >= self.scroll.pushed)
			.is_some()
		{}
	}

	/// The scrollback was cleared.
	pub(super) fn bar_history_cleared(&mut self) {
		self.shell.bar_index.clear();
	}

	/// The scrollback was rebuilt (a resize) with `bars` (index among its
	/// lines, bar): re-index it.
	pub(super) fn bar_history_rebuilt(&mut self, bars: Vec<(usize, RowBar)>) {
		let base = self.scroll.pushed - self.scroll.history.len() as u64;
		*self.shell.bar_index = bars
			.into_iter()
			.map(|(i, bar)| (base + i as u64, bar))
			.collect();
	}

	/// `added` older lines are about to go before the scrollback, whose
	/// lines' absolute numbers then move up by that: their bars (`older`, by
	/// index among them) go before the indexed ones.
	pub(super) fn bar_history_prepending(&mut self, added: u64, mut older: VecDeque<(u64, RowBar)>) {
		for (abs, _) in &mut self.shell.bar_index {
			*abs += added;
		}
		let base = self.scroll.pushed - self.scroll.history.len() as u64;
		for (abs, _) in &mut older {
			*abs += base;
		}
		older.append(&mut self.shell.bar_index);
		*self.shell.bar_index = older;
	}
}

/// Whether a prompt in `state` draws as a fresh shell's first one would: the
/// last command line, if any, succeeded within a second, and no job runs in
/// the background (status, timing and job segments show nothing of theirs).
fn looks_fresh(state: &ShellState) -> bool {
	/// The longest command a prompt in a fresh shell's state may follow (ms),
	/// below the time segments' usual threshold (powerlevel10k's: 3 s).
	const QUICK_MS: u64 = 1000;
	state.status == 0
		&& state.pipestatus.iter().all(|&status| status == 0)
		&& state.duration_ms.is_none_or(|ms| ms < QUICK_MS)
		&& state.jobs == 0
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		Config,
		prompt_bar::{StyledText, design::Parts, model::Layout},
	};

	/// OSC 133;C: the command starts.
	const C: &str = "\x1b]133;C\x07";

	/// A `p` message: the next prompt's bar, a native one whose only segment
	/// reads `dir`.
	fn next(dir: &str) -> String {
		format!("\x1b_npp;p;{}\x1b\\", payload(dir, false))
	}

	/// [`next`] for an ephemeral bar.
	fn next_ephemeral(dir: &str) -> String {
		format!("\x1b_npp;p;{}\x1b\\", payload(dir, true))
	}

	/// A `u` message with [`next`]'s payload.
	fn update(dir: &str) -> String {
		format!("\x1b_npp;u;{}\x1b\\", payload(dir, false))
	}

	/// [`update`] for an ephemeral bar.
	fn update_ephemeral(dir: &str) -> String {
		format!("\x1b_npp;u;{}\x1b\\", payload(dir, true))
	}

	/// A native bar payload whose only segment reads `dir`.
	fn payload(dir: &str, ephemeral: bool) -> String {
		format!(r#"{{"v":1,"ephemeral":{ephemeral},"left":[{{"k":"dir","t":[{{"t":"{dir}"}}]}}]}}"#)
	}

	/// A shell's prompt: the bar message `bar` (empty for a redraw), the
	/// prompt's start mark, two blank columns, the input mark.
	fn prompt(bar: &str) -> String {
		format!("{bar}\x1b]133;A\x07  \x1b]133;B\x07")
	}

	/// The directory a bar shows and its state.
	fn seen(bar: &RowBar) -> (String, BarState) {
		let crate::prompt_bar::BarLook::Native { left, .. } = &bar.bar.look else {
			panic!("a native bar");
		};
		(left[0].spans[0].text.clone(), bar.state)
	}

	/// What the bar above visible row `row` shows, if any.
	fn shown(s: &Screen, row: u16) -> Option<(String, BarState)> {
		s.prompt_bar(row).as_ref().map(seen)
	}

	/// Every bar with its range row, directory and state.
	fn all(s: &Screen) -> Vec<(i64, String, BarState)> {
		s.prompt_bars()
			.iter()
			.map(|(row, bar)| {
				let (dir, state) = seen(bar);
				(*row, dir, state)
			})
			.collect()
	}

	/// `(row, dir, state)` for [`all`].
	fn at(row: i64, dir: &str, state: BarState) -> (i64, String, BarState) {
		(row, dir.into(), state)
	}

	use BarState::{Collapsed, Live, Past};

	/// Range row `row` as text, without the prompt's blank columns and
	/// trailing blanks.
	fn line_text(s: &Screen, row: i64) -> String {
		let line = s.line_at_range(row).expect("a row");
		let text: String = line
			.cells()
			.iter()
			.filter(|c| c.ch() != '\0')
			.map(|c| c.ch())
			.collect();
		text.trim().to_owned()
	}

	/// Whether no row of the main buffer, scrollback included, carries a
	/// bar (the index could miss one).
	fn no_rows_with_bars(s: &Screen) -> bool {
		(-(s.history_len() as i64)..i64::from(s.rows()))
			.all(|row| s.line_at_range(row).is_none_or(|line| line.bar.is_none()))
	}

	/// A `cols`×`rows` screen fed `input`.
	fn screen(cols: u16, rows: u16, input: &str) -> Screen {
		let mut s = Screen::new(cols, rows);
		s.feed(input.as_bytes());
		s
	}

	#[test]
	fn a_bar_waits_for_its_prompt_and_goes_above_the_prompt_row() {
		let mut s = screen(20, 4, &format!("out\r\n{}", next("~/a")));
		// Sent, not shown: the prompt hasn't started.
		assert!(s.prompt_bars().is_empty());
		s.feed(prompt("").as_bytes());
		assert_eq!(all(&s), [at(1, "~/a", Live)]);
		assert_eq!(shown(&s, 1), Some(("~/a".into(), Live)));
		assert_eq!(shown(&s, 0), None);
		assert!(s.prompt_bar_up());
		// The old in-prompt verb and malformed bars draw nothing.
		let s = screen(20, 4, &prompt(r#"\x1b_npp;b;{"v":1}\x1b\\\x1b_npp;p;nope\x1b\\"#));
		assert!(s.prompt_bars().is_empty());
	}

	#[test]
	fn enter_keeps_the_bar_live_and_the_next_prompt_supersedes_it() {
		let mut s = screen(20, 6, &prompt(&next("~/a")));
		s.feed(format!("ls\r\n{C}out\r\n").as_bytes());
		// The command runs under the full bar; updates no longer reach it.
		assert!(!s.prompt_bar_up());
		s.feed(update("~/x").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
		// The next prompt's bar arrives and attaches with its prompt: the old
		// one turns past at the same time.
		s.feed(next("~/b").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
		s.feed(prompt("").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Past), at(2, "~/b", Live)]);
		// Updates reach the bar while its prompt is up.
		s.feed(update("~/c").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Past), at(2, "~/c", Live)]);
		// An ephemeral bar collapses when superseded.
		s.feed(format!("\r\n{C}{}", prompt(&next_ephemeral("~/d"))).as_bytes());
		s.feed(format!("\r\n{C}{}", prompt(&next("~/e"))).as_bytes());
		assert_eq!(all(&s), [
			at(0, "~/a", Past),
			at(2, "~/c", Past),
			at(3, "~/d", Collapsed),
			at(4, "~/e", Live)
		]);
	}

	#[test]
	fn a_prompt_start_without_a_bar_redraws_the_current_one_even_after_a_clear() {
		let mut s = screen(20, 4, &format!("out\r\n{}", prompt(&next("~/a"))));
		// A redraw on the same row changes nothing.
		s.feed(format!("\r\x1b[K{}", prompt("")).as_bytes());
		assert_eq!(all(&s), [at(1, "~/a", Live)]);
		// Ctrl+L: the clear blanks the row, the redraw puts the bar back.
		s.feed(b"\x1b[H\x1b[2J");
		assert!(s.prompt_bars().is_empty());
		s.feed(prompt("").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
		// A redraw elsewhere moves it.
		s.feed(format!("\r\n\r\n{}", prompt("")).as_bytes());
		assert_eq!(all(&s), [at(2, "~/a", Live)]);
		// A secondary prompt leaves it where it is.
		s.feed(b"\r\n\x1b]133;A;k=s\x07> ");
		assert_eq!(all(&s), [at(2, "~/a", Live)]);
		// A reset forgets it.
		s.feed(format!("\x1bc{}{}", prompt(""), update("~/b")).as_bytes());
		assert!(s.prompt_bars().is_empty());
		assert!(no_rows_with_bars(&s));
	}

	#[test]
	fn a_prompt_inside_a_running_command_leaves_the_bar_over_the_command() {
		// `ssh host` to a shell with its own integration: its prompts start
		// while the outer command runs and bring no bar of their own.
		let mut s = screen(20, 6, &prompt(&next("~/a")));
		s.feed(format!("ssh host\r\n{C}").as_bytes());
		s.feed(format!("\r\n{}", prompt("")).as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
		// The outer shell's next prompt still supersedes it.
		s.feed(format!("\r\n{}", prompt(&next("~/b"))).as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Past), at(3, "~/b", Live)]);
	}

	#[test]
	fn bars_scroll_into_the_scrollback_with_their_row_and_stay_current() {
		let mut s = screen(20, 3, &format!("{}ls\r\n{C}", prompt(&next("~/a"))));
		for i in 0..5 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		assert_eq!(s.history_len(), 4);
		assert_eq!(all(&s), [at(-4, "~/a", Live)]);
		assert_eq!((0..3).map(|row| shown(&s, row)).collect::<Vec<_>>(), [None, None, None]);
		s.scroll_display(4);
		assert_eq!(shown(&s, 0), Some(("~/a".into(), Live)));
		assert_eq!(line_text(&s, -4), "ls");
		s.scroll_display(-4);
		// Superseded from the scrollback.
		s.feed(prompt(&next("~/b")).as_bytes());
		assert_eq!(all(&s), [at(-4, "~/a", Past), at(2, "~/b", Live)]);
		// Pulled back toward the grid (`CSI + T`), it keeps its state.
		s.feed(b"\x1b[4+T");
		let (row, dir, state) = all(&s)[0].clone();
		assert!(row > -4, "{row}");
		assert_eq!((dir.as_str(), state), ("~/a", Past));
	}

	#[test]
	fn a_live_bar_in_the_scrollback_still_updates_and_collapses() {
		// A long continuation scrolls the prompt's row away, past a packed page
		// of the scrollback, while the prompt is still up.
		let mut s = screen(20, 2, &prompt(&next_ephemeral("~/a")));
		s.feed(b"for x in a b\r\n");
		for _ in 0..300 {
			s.feed(b"> x\r\n");
		}
		s.feed(update_ephemeral("~/b").as_bytes());
		let row = -(s.history_len() as i64);
		assert_eq!(all(&s), [at(row, "~/b", Live)]);
		// Snapshots keep which bar is current and whether its prompt is up.
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(all(&copy), all(&s));
		assert!(copy.prompt_bar_up());
		for s in [&mut s, &mut copy] {
			s.feed(format!("> done\r\n{C}{}", prompt(&next("~/c"))).as_bytes());
			let bars = all(s);
			assert_eq!(bars[0], at(row - 1, "~/b", Collapsed));
			assert_eq!(bars[1].2, Live);
			let line = s.line_at_range(row - 1).expect("the prompt's row");
			assert_eq!(line.bar.as_ref().map(|bar| bar.state), Some(Collapsed));
			assert_eq!(line_text(s, row - 1), "for x in a b");
		}
	}

	#[test]
	fn the_alternate_screen_shows_no_bars_and_takes_none() {
		let mut s = screen(20, 3, &prompt(&next("~/a")));
		s.feed(format!("\x1b[?1049h{}", prompt(&next("~/vim"))).as_bytes());
		assert!(s.prompt_bars().is_empty());
		assert_eq!(shown(&s, 0), None);
		s.feed(b"\x1b[?1049l");
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
	}

	#[test]
	fn bars_travel_with_their_row_through_resizes() {
		let mut s = screen(
			20,
			4,
			&format!("{}ls -la src\r\n{C}out\r\n{}vim", prompt(&next("~/a")), prompt(&next("~/b"))),
		);
		for (cols, rows) in [(8, 4), (30, 4), (8, 3), (20, 4)] {
			s.resize(cols, rows);
			let bars = all(&s);
			let seen: Vec<(&str, BarState)> = bars
				.iter()
				.map(|(_, dir, state)| (dir.as_str(), *state))
				.collect();
			assert_eq!(seen, [("~/a", Past), ("~/b", Live)], "at {cols}x{rows}");
			// The current prompt stays put: its bar is above the cursor's row,
			// which keeps its text.
			assert_eq!(bars[1].0, s.cursor.row as i64, "at {cols}x{rows}");
			assert_eq!(line_text(&s, bars[1].0), "vim", "at {cols}x{rows}");
			// The earlier one rewraps: its bar stays on the first row.
			let first = line_text(&s, bars[0].0);
			if cols == 8 {
				assert_eq!(first, "ls -la", "at {cols}x{rows}");
			} else {
				assert_eq!(first, "ls -la src", "at {cols}x{rows}");
			}
		}
	}

	#[test]
	fn a_bar_continuing_a_long_line_goes_to_its_first_row_in_the_scrollback() {
		let mut s = screen(
			10,
			3,
			&format!(
				"{}\r\n{}ls\r\n{C}out\r\n{}vim",
				"x".repeat(25),
				prompt(&next("~/a")),
				prompt(&next("~/b"))
			),
		);
		// The `ls` prompt's row continues the long line: rewrapped five wide
		// and three high, that line's first row has gone to the new
		// scrollback by the time the bar's row is reached.
		s.scroll
			.history
			.get_mut(2)
			.expect("the long line's last row")
			.wrapped = true;
		s.resize(5, 3);
		let bars = all(&s);
		let seen: Vec<(&str, BarState)> = bars
			.iter()
			.map(|(_, dir, state)| (dir.as_str(), *state))
			.collect();
		assert_eq!(seen, [("~/a", Past), ("~/b", Live)]);
		let first = bars[0].0;
		assert_eq!(first, -(s.history_len() as i64), "the oldest line");
		assert_eq!(line_text(&s, first), "xxxxx");
		assert!(
			s.line_at_range(first)
				.is_some_and(|line| line.bar.is_some())
		);
	}

	#[test]
	fn each_bar_keeps_the_exit_status_its_command_finished_with() {
		let mut s = screen(20, 3, &prompt(&next("~/a")));
		s.feed(format!("false\r\n{C}\x1b]133;D;101\x07").as_bytes());
		// An empty line runs nothing: its bar keeps no status.
		s.feed(prompt(&next("~/b")).as_bytes());
		s.feed(b"\r\n");
		s.feed(prompt(&next("~/c")).as_bytes());
		s.feed(format!("true\r\n{C}out\r\n\x1b]133;D;0\x07").as_bytes());
		// Past a page of scrollback, so the earlier bars' rows are packed.
		for i in 0..400 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		s.feed(prompt(&next("~/d")).as_bytes());
		let statuses = |s: &Screen| {
			s.prompt_bars()
				.iter()
				.map(|(_, bar)| bar.status())
				.collect::<Vec<_>>()
		};
		assert_eq!(statuses(&s), [Some(101), None, Some(0), None]);
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(statuses(&copy), statuses(&s));
	}

	/// A screen with finished commands' bars in a cold page (101), the hot
	/// tail (7) and on the grid (3), and a live bar.
	fn finished_everywhere() -> Screen {
		let mut s = screen(20, 3, &prompt(&next("~/a")));
		s.feed(format!("false\r\n{C}\x1b]133;D;101\x07").as_bytes());
		for i in 0..400 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		s.feed(prompt(&next("~/b")).as_bytes());
		s.feed(format!("false\r\n{C}\x1b]133;D;7\x07").as_bytes());
		for i in 0..10 {
			s.feed(format!("more {i}\r\n").as_bytes());
		}
		s.feed(prompt(&next("~/c")).as_bytes());
		s.feed(format!("x\r\n{C}\x1b]133;D;3\x07").as_bytes());
		s.feed(prompt(&next("~/d")).as_bytes());
		s
	}

	/// The exit statuses of `s`'s bars, oldest first.
	fn bar_statuses(s: &Screen) -> Vec<Option<i32>> {
		s.prompt_bars()
			.iter()
			.map(|(_, bar)| bar.status())
			.collect()
	}

	#[test]
	fn exit_statuses_round_trip_beside_the_packed_lines() {
		use prost::Message as _;

		use crate::pb::term as pb;

		let s = finished_everywhere();
		let screen = pb::Screen::decode(s.save().as_slice()).expect("a screen");
		let history = pb::History::decode(s.save_history().as_slice()).expect("a history");
		// Each place lines are packed carries its statuses on the side.
		let line_statuses =
			|statuses: &[pb::BarStatus]| -> Vec<i32> { statuses.iter().map(|b| b.status).collect() };
		assert_eq!(line_statuses(&screen.grid_statuses), [3]);
		assert_eq!(line_statuses(&history.hot_statuses), [7]);
		let cold: Vec<i32> = history
			.landmarks
			.iter()
			.flat_map(|marks| line_statuses(&marks.statuses))
			.collect();
		assert_eq!(cold, [101]);
		assert_eq!(bar_statuses(&s), [Some(101), Some(7), Some(3), None]);
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(bar_statuses(&copy), bar_statuses(&s));
	}

	#[test]
	fn a_snapshot_without_exit_statuses_loads_with_its_bars_unfinished() {
		use prost::Message as _;

		use crate::pb::term as pb;

		// What a build that predates the statuses reads: the same packed
		// lines with the status fields skipped.
		let s = finished_everywhere();
		let mut screen = pb::Screen::decode(s.save().as_slice()).expect("a screen");
		screen.grid_statuses.clear();
		screen.main_stash_statuses.clear();
		let mut history = pb::History::decode(s.save_history().as_slice()).expect("a history");
		history.hot_statuses.clear();
		for marks in &mut history.landmarks {
			marks.statuses.clear();
		}
		let mut copy = Screen::restore(&screen.encode_to_vec(), Config::default()).expect("restores");
		copy
			.restore_history(&history.encode_to_vec())
			.expect("restores history");
		assert_eq!(bar_statuses(&copy), [None; 4]);
		assert_eq!(copy.scrollback_text(), s.scrollback_text());
	}

	#[test]
	fn bars_round_trip_snapshots_and_the_packed_scrollback() {
		let mut s = screen(20, 3, &format!("{}ls\r\n{C}", prompt(&next_ephemeral("~/a"))));
		s.feed(prompt(&next("~/b")).as_bytes());
		s.feed(format!("ls\r\n{C}").as_bytes());
		// Past a page of scrollback, so the earlier bars' rows are packed.
		for i in 0..400 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		s.feed(prompt(&next("~/c")).as_bytes());
		// The next bar waits, unattached, in the snapshot too.
		s.feed(format!("ls\r\n{C}out\r\n{}", next("~/d")).as_bytes());
		let expected = all(&s);
		let states: Vec<BarState> = expected.iter().map(|b| b.2).collect();
		assert_eq!(states, [Collapsed, Past, Live]);
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(all(&copy), expected);
		assert!(!copy.prompt_bar_up());
		// The restored waiting bar attaches with its prompt and supersedes the
		// restored current one; the clear in between doesn't lose it.
		copy.feed(b"\x1b[H\x1b[2J");
		copy.feed(prompt("").as_bytes());
		assert_eq!(all(&copy).last(), Some(&at(0, "~/d", Live)));
	}
	#[test]
	fn a_collapsed_styled_bar_keeps_its_transient_prompt_through_snapshots() {
		let transient = r#"{"v":1,"ephemeral":true,"styled":{"left":["~/a"],"input":"╰─\u001b[32m❯\u001b[0m ","transient":"\u001b[32m❯\u001b[0m "}}"#;
		let mut s = screen(20, 3, &prompt(&format!("\x1b_npp;p;{transient}\x1b\\")));
		s.feed(format!("ls\r\n{C}").as_bytes());
		// Past a page of scrollback, so the collapsed row is packed.
		s.feed(prompt(&next("~/b")).as_bytes());
		for i in 0..400 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		for s in [&s, &copy] {
			let (_, bar) = s
				.prompt_bars()
				.into_iter()
				.next()
				.expect("the collapsed bar");
			assert_eq!(bar.state, Collapsed);
			assert_eq!(bar.bar.prefix.plain(), "╰─❯ ");
			let shown = bar.bar.transient.as_ref().expect("its transient prompt");
			assert_eq!(shown.plain(), "❯ ");
			assert_eq!(shown.0[0].fg, crate::cell::Color::Indexed(2));
		}
	}

	/// An `s` message: the next prompt's shell state, with `status` and
	/// HOME `/home/u`.
	fn state(status: i32) -> String {
		format!("\x1b_npp;s;{{\"status\":{status},\"env\":{{\"HOME\":\"/home/u\"}}}}\x1b\\")
	}

	/// OSC 7: the shell is in `dir`.
	fn cwd(dir: &str) -> String {
		format!("\x1b]7;file://h{dir}\x07")
	}

	/// The plain text of a styled bar's left side.
	fn left(bar: &RowBar) -> String {
		match &bar.bar.look {
			crate::prompt_bar::BarLook::Styled(b) => b.left.iter().map(|t| t.plain()).collect(),
			other => panic!("not styled: {other:?}"),
		}
	}

	/// `values` computed in `dir`, with git on branch `branch`.
	fn values(dir: &str, branch: &str) -> Arc<Values> {
		let mut values = Values { cwd: dir.into(), ..Values::default() };
		values.core.dir = Some(crate::prompt_bar::model::Dir {
			root: "~".into(),
			parts: dir
				.trim_start_matches("/home/u/")
				.split('/')
				.map(String::from)
				.collect(),
			..Default::default()
		});
		values.core.vcs =
			Some(crate::prompt_bar::model::Vcs { branch: branch.into(), ..Default::default() });
		Arc::new(values)
	}

	/// A screen in lean style.
	fn lean(cols: u16, rows: u16) -> Screen {
		let mut s = Screen::new(cols, rows);
		s.set_prompt_config(PromptConfig {
			style: crate::PromptStyle::Lean,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		s
	}

	#[test]
	fn a_shell_state_draws_the_bar_and_values_and_state_changes_reach_it_while_up() {
		let mut s = lean(60, 6);
		s.feed(format!("{}{}", cwd("/home/u/a"), prompt(&state(0))).as_bytes());
		let events = s.take_events();
		assert!(events.contains(&Event::PromptState {
			state:      ShellState {
				env: [("HOME".to_owned(), "/home/u".to_owned())].into(),
				..ShellState::default()
			},
			new_prompt: true,
		}));
		let live = |s: &Screen| s.prompt_bars().last().expect("a bar").1.clone();
		// No values yet: the directory from OSC 7 under HOME.
		assert!(left(&live(&s)).contains("~/a"), "{}", left(&live(&s)));
		// The values arrive: git shows up on the live bar.
		s.set_prompt_values(values("/home/u/a", "main"));
		assert!(left(&live(&s)).contains("main"));
		// The vi mode changes while up (`m`): the prefix follows; the state is
		// the bar's.
		s.feed(b"\x1b_npp;m;{\"vi\":\"normal\"}\x1b\\");
		assert_eq!(live(&s).bar.prefix.plain(), "\u{276e} ");
		assert_eq!(live(&s).bar.shell_state().map(|st| st.vi.as_str()), Some("normal"));
		assert!(
			s.take_events()
				.iter()
				.any(|e| matches!(e, Event::PromptState { new_prompt: false, .. }))
		);
		// The command runs: the bar stays as it was, values and states wait for
		// the next prompt.
		s.feed(format!("x\r\n{C}").as_bytes());
		s.set_prompt_values(values("/home/u/a", "next"));
		s.feed(b"\x1b_npp;m;{\"vi\":\"insert\"}\x1b\\");
		assert!(left(&live(&s)).contains("main"));
		assert_eq!(live(&s).bar.prefix.plain(), "\u{276e} ");
		s.feed(format!("\r\n{}", prompt(&state(1))).as_bytes());
		let bars = s.prompt_bars();
		assert_eq!(bars.len(), 2);
		assert_eq!(bars[0].1.state, Past);
		assert!(left(&bars[0].1).contains("main"), "the past bar keeps its values");
		assert!(left(&bars[1].1).contains("next"));
		assert_eq!(bars[1].1.bar.shell_state().map(|st| st.status), Some(1));
	}

	#[test]
	fn a_public_snapshot_keeps_the_bars_and_home_but_not_the_rest_of_the_environment() {
		const SECRET: &str = "/opt/s3cret/bin";
		let state = |status: i32| {
			format!(
				"\x1b_npp;s;{{\"status\":{status},\"env\":{{\"HOME\":\"/home/u\",\"PATH\":\"{SECRET}\"\
				 }}}}\x1b\\"
			)
		};
		let mut s = lean(60, 6);
		s.feed(format!("{}{}", cwd("/home/u/a"), prompt(&state(0))).as_bytes());
		// A past bar and a live one on the grid, and the next prompt's state.
		s.feed(format!("ls\r\n{C}\r\n{}{}", prompt(&state(1)), state(2)).as_bytes());
		let holds = |bytes: &[u8]| bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes());
		assert!(holds(&s.save()));
		for saved in [s.save_public(), s.save_bare_public()] {
			assert!(!holds(&saved));
			let copy = Screen::restore(&saved, Config::default()).expect("restores");
			let bars = copy.prompt_bars();
			assert_eq!(bars.len(), 2);
			let state = bars[1].1.bar.shell_state().expect("a bar Tern drew");
			assert_eq!(state.status, 1);
			assert_eq!(state.env, [("HOME".to_owned(), "/home/u".to_owned())].into());
			// No values: the directory from OSC 7 under HOME, as `~`.
			assert!(left(&bars[0].1).contains("~/a"), "{}", left(&bars[0].1));
		}
	}

	#[test]
	fn values_for_another_directory_are_not_drawn_after_cd() {
		let mut s = lean(60, 6);
		s.set_prompt_values(values("/home/u/a", "main"));
		s.feed(format!("{}{}", cwd("/home/u/a"), prompt(&state(0))).as_bytes());
		let live = |s: &Screen| left(&s.prompt_bars().last().expect("a bar").1);
		assert!(live(&s).contains("main"));
		s.feed(format!("cd b\r\n{C}\r\n{}{}", cwd("/home/u/b"), prompt(&state(0))).as_bytes());
		assert!(live(&s).contains("~/b") && !live(&s).contains("main"), "{}", live(&s));
		// Values for this directory before its directory is computed: the path.
		s.set_prompt_values(Arc::new(Values { cwd: "/home/u/b".into(), ..Values::default() }));
		assert!(live(&s).contains("~/b"), "{}", live(&s));
		s.set_prompt_values(values("/home/u/b", "dev"));
		assert!(live(&s).contains("dev"), "{}", live(&s));
		// The directory changes while up (`cd` in a widget): it follows.
		s.feed(cwd("/home/u/c").as_bytes());
		assert!(live(&s).contains("~/c") && !live(&s).contains("dev"), "{}", live(&s));
	}

	#[test]
	fn a_new_config_draws_every_bar_again_in_the_scrollback_too() {
		let mut s = lean(40, 3);
		s.set_prompt_values(values("/home/u/a", "main"));
		s.feed(format!("{}{}ls\r\n{C}", cwd("/home/u/a"), prompt(&state(0))).as_bytes());
		// Past a page of scrollback, so the first bar's row is packed.
		for i in 0..400 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		s.feed(prompt(&state(0)).as_bytes());
		// An explicit bar is the shell's: it stays as it is.
		s.feed(format!("ls\r\n{C}{}", prompt(&next("~/explicit"))).as_bytes());
		s.feed(format!("ls\r\n{C}{}", prompt(&state(0))).as_bytes());
		let looks = |s: &Screen| -> Vec<&'static str> {
			s.prompt_bars()
				.iter()
				.map(|(_, bar)| match &bar.bar.look {
					crate::prompt_bar::BarLook::Styled(_) => "styled",
					crate::prompt_bar::BarLook::Shaped(_) => "shaped",
					crate::prompt_bar::BarLook::Native { .. } => "native",
				})
				.collect()
		};
		assert_eq!(looks(&s), ["styled", "styled", "native", "styled"]);
		let before = s.version();
		s.set_prompt_config(PromptConfig {
			style: crate::PromptStyle::Classic,
			..PromptConfig::default()
		});
		assert_ne!(s.version(), before, "the view draws again");
		assert_eq!(looks(&s), ["shaped", "shaped", "native", "shaped"]);
		// A layout applies to every bar, the past ones too.
		let layout = Layout { left: vec!["vcs".into()], right: vec![] };
		s.set_prompt_config(PromptConfig {
			style: crate::PromptStyle::Lean,
			parts: Parts { layout: Some(layout), ..Parts::default() },
		});
		let first = s.prompt_bars().remove(0).1;
		assert_eq!(left(&first).trim(), "\u{f126} main", "{:?}", left(&first));
		// Snapshots keep the configuration, the values, the waiting state and
		// what each bar was drawn from.
		s.feed(format!("ls\r\n{C}{}", state(7)).as_bytes());
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(copy.prompt_config(), s.prompt_config());
		assert_eq!(copy.prompt_bars(), s.prompt_bars());
		copy.feed(b"\r\n\x1b]133;A\x07  \x1b]133;B\x07");
		let live = copy.prompt_bars().last().expect("a bar").1.clone();
		assert_eq!(live.bar.shell_state().map(|st| st.status), Some(7));
		assert!(left(&live).contains("main"), "{:?}", left(&live));
	}

	/// The user presses Enter.
	fn enter(s: &mut Screen) {
		s.prompt_bar_keys(b"\r");
	}

	#[test]
	fn an_empty_enter_shows_the_next_prompts_bar_with_the_shells_newline() {
		let mut s = screen(20, 6, &prompt(&next_ephemeral("~/a")));
		enter(&mut s);
		// The accept newline: the transient bar collapses and the next
		// prompt's bar is there in the same step.
		s.feed(b"\r\n");
		assert_eq!(all(&s), [at(0, "~/a", Collapsed), at(1, "~/a", Live)]);
		assert!(s.prompt_bar_predicted());
		assert!(!s.prompt_bar_up(), "the prompt isn't up between the two");
		// The real prompt on that row only brings its content.
		s.feed(prompt(&next_ephemeral("~/b")).as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Collapsed), at(1, "~/b", Live)]);
		assert!(!s.prompt_bar_predicted() && s.prompt_bar_up());
		// On another row (the shell printed something first), the provisional
		// bar goes without a trace.
		enter(&mut s);
		s.feed(format!("\r\nnote\r\n{}", prompt(&next("~/c"))).as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Collapsed), at(1, "~/b", Collapsed), at(3, "~/c", Live)]);
		// A key release after the Enter (kitty's protocol) changes nothing;
		// the scroll at the bottom row predicts too.
		let mut s = screen(20, 2, &format!("\r\n{}", prompt(&next("~/a"))));
		s.prompt_bar_keys(b"\x1b[13u");
		s.prompt_bar_keys(b"\x1b[13;1:3u");
		s.feed(b"\r\n");
		assert_eq!(all(&s), [at(0, "~/a", Past), at(1, "~/a", Live)]);
		assert_eq!(s.history_len(), 1, "the screen scrolled");
	}

	#[test]
	fn typed_or_suggested_input_and_other_keys_predict_nothing() {
		for (typed, keys) in [
			("ls", &b"\r"[..]),
			// An autosuggestion: gray text after the cursor.
			("\x1b[90mls -la\x1b[0m\x1b[6D", b"\r"),
			("", b"a"),
		] {
			let mut s = screen(20, 6, &format!("{}{typed}", prompt(&next("~/a"))));
			s.prompt_bar_keys(keys);
			s.feed(b"\r\n");
			assert_eq!(all(&s), [at(0, "~/a", Live)], "{typed:?}");
			assert!(!s.prompt_bar_predicted());
		}
		// An Enter, then more input before the newline: no prediction.
		let mut s = screen(20, 6, &prompt(&next("~/a")));
		enter(&mut s);
		s.prompt_bar_keys(b"x");
		s.feed(b"\r\n");
		assert!(!s.prompt_bar_predicted());
		// A command keeps the bar over its output, as before.
		let mut s = screen(20, 6, &format!("{}ls", prompt(&next("~/a"))));
		s.prompt_bar_keys(b"\r");
		s.feed(format!("\r\n{C}out\r\n").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
	}

	#[test]
	fn a_predicted_prompt_that_doesnt_come_puts_the_bar_back() {
		let mut s = screen(20, 6, &prompt(&next_ephemeral("~/a")));
		enter(&mut s);
		s.feed(b"\r\n");
		s.cancel_prompt_bar_prediction();
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
		assert!(s.prompt_bar_up() && !s.prompt_bar_predicted());
		assert!(no_extra_bars(&s));
	}

	/// Whether only the rows [`all`] lists carry bars.
	fn no_extra_bars(s: &Screen) -> bool {
		let rows = (-(s.history_len() as i64)..i64::from(s.rows()))
			.filter(|&row| s.line_at_range(row).is_some_and(|line| line.bar.is_some()))
			.count();
		rows == all(s).len()
	}

	#[test]
	fn a_terminals_enter_predicts_and_its_clock_gives_up_on_a_prompt_that_doesnt_come() {
		let inbox = crate::Inbox::new();
		let mut term = crate::Terminal::remote(Screen::new(20, 6), crate::pty::Silent, &inbox);
		inbox.push(prompt(&next("~/a")).as_bytes());
		term.pump();
		term.write(b"\r");
		inbox.push(b"\r\n");
		term.pump();
		assert_eq!(all(term.screen()), [at(0, "~/a", Past), at(1, "~/a", Live)]);
		assert_eq!(term.screen().cursor(), Some((1, 2)), "where the next input starts");
		let due = term.sync_deadline().expect("the prediction has a deadline");
		std::thread::sleep(
			due.saturating_duration_since(std::time::Instant::now())
				+ std::time::Duration::from_millis(20),
		);
		assert!(term.pump(), "the restored bar is new to draw");
		assert_eq!(all(term.screen()), [at(0, "~/a", Live)]);
		assert_eq!(term.screen().cursor(), Some((1, 0)), "the real cursor again");
		assert_eq!(term.sync_deadline(), None);
	}

	/// A screen in classic style with the default configuration (earlier
	/// prompts collapse).
	fn classic(cols: u16, rows: u16) -> Screen {
		let mut s = Screen::new(cols, rows);
		s.set_prompt_config(PromptConfig {
			style: crate::PromptStyle::Classic,
			..PromptConfig::default()
		});
		s
	}

	/// The states of the screen's bars, oldest first.
	fn states(s: &Screen) -> Vec<BarState> {
		s.prompt_bars().iter().map(|(_, bar)| bar.state).collect()
	}

	#[test]
	fn tern_bars_collapse_to_the_transient_prompt_by_default_and_the_setting_converts_them() {
		let mut s = classic(40, 4);
		s.feed(format!("{}{}ls\r\n{C}", cwd("/home/u/a"), prompt(&state(1))).as_bytes());
		// Past a page of scrollback, so the first bar's row is packed.
		for i in 0..400 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		s.feed(prompt(&state(0)).as_bytes());
		assert_eq!(states(&s), [Collapsed, Live]);
		let first = s.prompt_bars().remove(0).1;
		let transient = first.bar.transient.as_ref().expect("a transient prompt");
		assert_eq!(transient.plain(), "\u{276f} ");
		assert_eq!(transient.0[0].fg, crate::cell::Color::Indexed(196), "its prompt failed");
		// Snapshots keep it collapsed, with its transient prompt.
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(copy.prompt_bars(), s.prompt_bars());
		// Keeping past bars turns the collapsed ones past, and back.
		let mut keep = s.prompt_config().clone();
		keep.parts.collapse = false;
		s.set_prompt_config(keep.clone());
		assert_eq!(states(&s), [Past, Live]);
		s.feed(format!("ls\r\n{C}{}", prompt(&state(0))).as_bytes());
		assert_eq!(states(&s), [Past, Past, Live]);
		keep.parts.collapse = true;
		s.set_prompt_config(keep);
		assert_eq!(states(&s), [Collapsed, Collapsed, Live]);
		// The empty Enter's prediction collapses the bar at once.
		enter(&mut s);
		s.feed(b"\r\n");
		assert_eq!(states(&s), [Collapsed, Collapsed, Collapsed, Live]);
	}

	#[test]
	fn typed_input_whose_echo_lags_predicts_nothing_and_a_command_undoes_a_prediction() {
		// `ls` and Enter before the shell echoed `ls`: the row is still blank.
		let mut s = screen(20, 6, &prompt(&next_ephemeral("~/a")));
		s.prompt_bar_keys(b"ls");
		enter(&mut s);
		s.feed(format!("ls\r\n{C}out\r\n").as_bytes());
		assert_eq!(all(&s), [at(0, "~/a", Live)]);
		assert!(!s.prompt_bar_predicted());
		// The next prompt forgets what was typed: an empty Enter predicts.
		s.feed(prompt(&next_ephemeral("~/b")).as_bytes());
		enter(&mut s);
		s.feed(b"\r\n");
		assert!(s.prompt_bar_predicted());
		// A command starts after all (an alias of nothing, a key binding): the
		// bar it ran from is live again before any output.
		s.feed(C.as_bytes());
		assert!(!s.prompt_bar_predicted());
		assert_eq!(all(&s), [at(0, "~/a", Collapsed), at(2, "~/b", Live)]);
		assert!(no_extra_bars(&s));
	}

	#[test]
	fn a_predicted_prompt_shows_the_cursor_where_its_input_will_start() {
		let mut s = screen(20, 6, &prompt(&next("~/a")));
		assert_eq!(s.cursor(), Some((0, 2)));
		enter(&mut s);
		s.feed(b"\r\n");
		// The shell's newline left the cursor at the row's start; it shows
		// after the prompt's two columns, as the prompt will leave it.
		assert_eq!(s.cursor(), Some((1, 2)));
		// The prompt arrives in pieces: the cursor doesn't move.
		for piece in [next("~/a").as_str(), "\x1b]133;A\x07", " ", " ", "\x1b]133;B\x07"] {
			s.feed(piece.as_bytes());
			assert_eq!(s.cursor(), Some((1, 2)), "after {piece:?}");
		}
		assert!(s.prompt_bar_up() && !s.prompt_bar_predicted());
		// Output after all: the real cursor shows, on another row or past
		// the prompt's columns.
		enter(&mut s);
		s.feed(b"\r\n");
		assert_eq!(s.cursor(), Some((2, 2)));
		s.feed(b"note");
		assert_eq!(s.cursor(), Some((2, 4)));
		s.feed(b"\r\n");
		assert_eq!(s.cursor(), Some((3, 0)));
		// A command or a prediction given up on shows the real one too.
		s.feed(prompt(&next("~/a")).as_bytes());
		enter(&mut s);
		s.feed(b"\r\n");
		assert_eq!(s.cursor(), Some((4, 2)));
		s.feed(C.as_bytes());
		assert_eq!(s.cursor(), Some((4, 0)));
		// A hidden cursor stays hidden.
		let mut s = screen(20, 6, &prompt(&next("~/a")));
		enter(&mut s);
		s.feed(b"\r\n\x1b[?25l");
		assert_eq!((s.cursor(), s.cursor_cell()), (None, Some((1, 2))));
	}

	/// What `s` shows of its bars and cursor, and its rows' text.
	fn outcome(s: &Screen) -> impl PartialEq + std::fmt::Debug {
		let text: Vec<String> = (0..i64::from(s.rows()))
			.map(|row| line_text(s, row))
			.collect();
		(all(s), s.cursor(), s.prompt_bar_up(), s.prompt_bar_predicted(), text)
	}

	#[test]
	fn enters_sent_before_their_prompts_chain_one_prediction_per_newline() {
		// The shell's output for three empty Enters: newline, next prompt.
		let start = prompt(&next("~/a"));
		let accept = format!("\r\n{}", prompt(&next("~/a")));
		let mut real = screen(20, 6, &start);
		for _ in 0..3 {
			real.feed(accept.as_bytes());
		}
		// All three sent before the first newline, or one and then two while
		// its prediction waits: each newline predicts its prompt.
		for early in [3, 1] {
			let mut s = screen(20, 6, &start);
			for _ in 0..early {
				enter(&mut s);
			}
			for row in 1..=3 {
				s.feed(b"\r\n");
				assert!(s.prompt_bar_predicted(), "newline {row} of {early}");
				assert_eq!(s.cursor(), Some((row, 2)));
				assert_eq!(shown(&s, row).map(|b| b.1), Some(Live));
				if row == 1 {
					for _ in early..3 {
						enter(&mut s);
					}
				}
				s.feed(prompt(&next("~/a")).as_bytes());
				assert_eq!(s.cursor(), Some((row, 2)));
			}
			assert_eq!(outcome(&s), outcome(&real), "{early} early");
			assert!(no_extra_bars(&s));
			// The queue is spent: a newline now is output's.
			s.feed(b"\r\n");
			assert!(!s.prompt_bar_predicted());
		}
		// Typing while a prediction waits drops the queue, and that input is
		// the next prompt's: an Enter there predicts nothing.
		let mut s = screen(20, 6, &start);
		enter(&mut s);
		enter(&mut s);
		s.feed(b"\r\n");
		s.prompt_bar_keys(b"x");
		enter(&mut s);
		s.feed(prompt(&next("~/a")).as_bytes());
		s.feed(b"\r\n");
		assert!(!s.prompt_bar_predicted());
		assert_eq!(all(&s), [at(0, "~/a", Past), at(1, "~/a", Live)]);
	}

	/// A screen whose bars are drawn in `style`, past bars kept.
	fn styled(style: crate::PromptStyle) -> Screen {
		let mut s = Screen::new(40, 8);
		s.set_prompt_config(PromptConfig {
			style,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		s
	}

	/// What the bar above range row `row` draws: the shell's native payload's
	/// directory, `styled`/`shaped` for Tern's looks, `None` for no bar.
	fn drawn(s: &Screen, row: i64) -> Option<String> {
		let bars = s.prompt_bars();
		let (_, bar) = bars.iter().find(|(at, _)| *at == row)?;
		Some(match &bar.bar.look {
			crate::prompt_bar::BarLook::Native { left, .. } => left[0].spans[0].text.clone(),
			crate::prompt_bar::BarLook::Styled(_) => "styled".into(),
			crate::prompt_bar::BarLook::Shaped(_) => "shaped".into(),
		})
	}

	#[test]
	fn a_prompt_keeps_the_shells_bar_and_state_and_the_config_picks_what_is_drawn() {
		use crate::PromptStyle::{Classic, Imported, Lean};
		let mut s = styled(Imported);
		// zsh's p10k emulation: its state, then its own bar, before the
		// prompt; then a plain prompt: its state alone.
		s.feed(format!("{}{C}", prompt(&format!("{}{}", state(0), next("~/a")))).as_bytes());
		s.feed(format!("\r\n{}", prompt(&state(0))).as_bytes());
		assert_eq!([drawn(&s, 0), drawn(&s, 1)], [Some("~/a".into()), None]);
		assert_eq!(s.prompt_bar(1), None, "imported without a bar of the shell's: none");
		assert!(s.prompt_bars()[0].1.bar.shell_state().is_some());
		// A preset draws both from their state at once, no shell output.
		s.set_prompt_config(PromptConfig {
			style: Lean,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		assert_eq!([drawn(&s, 0), drawn(&s, 1)], [Some("styled".into()), Some("styled".into())]);
		assert_eq!(states(&s), [Past, Live]);
		s.set_prompt_config(PromptConfig {
			style: Imported,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		assert_eq!([drawn(&s, 0), drawn(&s, 1)], [Some("~/a".into()), None]);
		// Updates reach their own half of the live bar: `u` the shell's bar,
		// `m` the state.
		s.feed(format!("{C}\r\n{}", prompt(&format!("{}{}", state(0), next("~/b")))).as_bytes());
		s.feed(update("~/c").as_bytes());
		assert_eq!(drawn(&s, 2), Some("~/c".into()));
		s.feed(b"\x1b_npp;m;{\"status\":7}\x1b\\");
		assert_eq!(drawn(&s, 2), Some("~/c".into()));
		let live = s.prompt_bars().pop().expect("a live bar").1;
		assert_eq!(live.bar.shell_state().map(|state| state.status), Some(7));
		s.set_prompt_config(PromptConfig {
			style: Classic,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		assert_eq!(drawn(&s, 2), Some("shaped".into()));
		s.feed(update("~/d").as_bytes());
		assert_eq!(drawn(&s, 2), Some("shaped".into()), "the shell's half, not drawn");
		// Snapshots keep both halves.
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		assert_eq!(copy.prompt_bars(), s.prompt_bars());
		copy.set_prompt_config(PromptConfig {
			style: Imported,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		assert_eq!([drawn(&copy, 0), drawn(&copy, 1), drawn(&copy, 2)], [
			Some("~/a".into()),
			None,
			Some("~/d".into())
		]);
		// A bar without a state stays the shell's whatever the style.
		let mut s = styled(Lean);
		s.feed(prompt(&next("~/a")).as_bytes());
		assert_eq!(drawn(&s, 0), Some("~/a".into()));
		assert!(s.prompt_bars()[0].1.bar.shell_state().is_none());
	}

	#[test]
	fn the_prompt_drawn_over_the_row_fits_the_columns_the_shell_printed() {
		use crate::PromptStyle::{Classic, Lean};
		// A lean prompt: two columns (`❯ `).
		let mut s = styled(Lean);
		s.feed(prompt(&state(0)).as_bytes());
		let prefix = |s: &Screen| s.prompt_bars().pop().expect("a bar").1.bar.prefix.plain();
		assert_eq!(prefix(&s), "❯ ");
		// Classic's is four (`╰─❯ `): until the shell prints its next
		// prompt, the live one has two, and so does every earlier one.
		s.set_prompt_config(PromptConfig {
			style: Classic,
			parts: Parts { collapse: false, ..Parts::default() },
		});
		assert_eq!(prefix(&s), "╰─");
		let collapsed = PromptConfig { style: Classic, ..PromptConfig::default() };
		s.set_prompt_config(collapsed);
		let bar = s.prompt_bars().pop().expect("a bar").1;
		assert_eq!(bar.bar.transient.as_ref().map(StyledText::plain).as_deref(), Some("❯ "));
		// A prompt printed for classic draws it whole; a wider one pads it.
		s.feed(format!("{C}\r\n{}\x1b]133;A\x07    \x1b]133;B\x07", state(0)).as_bytes());
		assert_eq!(prefix(&s), "╰─❯ ");
		s.feed(format!("{C}\r\n{}\x1b]133;A\x07      \x1b]133;B\x07", state(0)).as_bytes());
		assert_eq!(prefix(&s), "╰─❯   ");
	}

	#[test]
	fn fitting_text_pads_or_cuts_it_by_columns() {
		let text = StyledText::parse("\x1b[1mab\x1b[0m界c");
		let fit = |columns| text.clone().fit(columns);
		assert_eq!(fit(5).plain(), "ab界c");
		assert_eq!(fit(7).plain(), "ab界c  ");
		assert_eq!(fit(3).plain(), "ab ", "no half of a wide character");
		assert_eq!(fit(1).plain(), "a");
		assert!(fit(1).0[0].bold);
		assert_eq!(fit(0).plain(), "");
		assert_eq!(StyledText::default().fit(2).plain(), "  ");
	}
}
