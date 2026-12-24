//! The first prompt, drawn before the shell draws it.
//!
//! A shell takes a while to start (its startup files), and what is typed
//! meanwhile would reach a pseudoterminal that still echoes input itself: the
//! echo lands where the prompt is about to go, and zsh marks it as a partial
//! line (`PROMPT_SP`'s inverse `%`) and draws its prompt below.
//! [`crate::Terminal::expect_prompt`] holds that input back instead, and the
//! screen draws the prompt it predicts on the cursor's row with the typed text
//! in its input: a preset's bar, drawn from what a fresh shell's first prompt
//! reports (status 0, no command timed) with the values Tern's segments
//! computed and the screen's directory, and its prompt over the columns the
//! shell will leave blank for it ([`crate::PromptConfig::prompt_columns`];
//! none for a prompt the shell draws itself, whose text starts the row). In
//! [`crate::PromptStyle::Imported`], whose bar the shell draws, it is the bar
//! the shell is expected to bring ([`Screen::expect_shell_bar`]: what a
//! prompt in a fresh shell's state showed in the same directory), its prompt
//! over the columns that bar's prefix takes; without one, nothing but the
//! text.
//!
//! The shell's prompt takes the predicted one's place where it starts (`OSC
//! 133;A`); once its input starts (`OSC 133;B`) the terminal sends what was
//! held, and the text shows where the input starts until the shell's echo
//! moves the cursor. Output that rules the prediction out first (a command
//! starts, text on or below the cursor's row, the cursor away from a row's
//! start, the alternate screen) ends it, and the terminal sends what was held
//! at once.
//!
//! None of it is the program's: the grid's cells and cursor stay as the
//! program left them. The bar sits in its row's bar slot as the live bar
//! (no prompt of the shell's is up yet to have one); the text and the cursor
//! are drawn over what shows ([`Shown::runs`](super::Shown::runs),
//! [`Screen::cursor_cell`]).

use std::sync::Arc;

use super::{Run, Screen};
use crate::{
	cell::{Cell, Pen},
	prompt_bar::{BarState, Inputs, PromptBar, RowBar, model::ShellState},
	width::char_width,
};

/// The predicted first prompt (see the module docs).
#[derive(Clone, Debug)]
pub(super) struct Ahead {
	/// What was typed for it, as its input shows it.
	text:   String,
	/// A key the text can't follow was typed (a line break, another control
	/// key, an escape sequence): what is typed after it isn't drawn.
	frozen: bool,
	/// The grid row it is on.
	row:    usize,
	/// How far the shell's own prompt got.
	phase:  Phase,
}

/// How far the shell's own prompt got ([`Ahead::phase`]).
#[derive(Clone, Debug)]
enum Phase {
	/// Not started: the screen draws the prompt, with `bar` (a preset's) on
	/// the row.
	Drawn { bar: Option<Arc<PromptBar>> },
	/// Started on the row (`OSC 133;A`), its input not yet (`OSC 133;B`).
	Started,
	/// The typed input went to the shell, whose input starts at column `col`:
	/// the text shows there until the cursor leaves that cell, or the row's
	/// line ([`Screen::line_generation`] `generation`).
	Sent { col: usize, generation: u64 },
}

impl Screen {
	/// Draws the first prompt the shell is about to draw on the cursor's row
	/// (see the module docs); false, drawing nothing, when the screen
	/// already shows a prompt or anything from the cursor on.
	pub(crate) fn expect_prompt(&mut self) -> bool {
		if self.shell.ahead.is_some() || self.shell.bars.current.is_some() || !self.ahead_fits() {
			return false;
		}
		self.shell.ahead = Some(Ahead {
			text:   String::new(),
			frozen: false,
			row:    self.cursor.row,
			phase:  Phase::Drawn { bar: None },
		});
		self.ahead_redraw();
		true
	}

	/// Whether the shell can still draw its first prompt at the cursor.
	fn ahead_fits(&self) -> bool {
		let blank = |cell: &Cell| matches!(cell.ch(), '\0' | ' ');
		// A restored command can start before the prompt and draw nothing
		// in the grid, as an inline chat does.
		!self.shell.command_running
			&& !self.alt_screen()
			&& self.cursor.col == 0
			&& self
				.grid
				.iter()
				.skip(self.cursor.row)
				.all(|line| line.cells().iter().all(blank))
	}

	/// Draws the predicted prompt's bar again from the configuration, values,
	/// colors and directory the screen has now, while the shell's prompt
	/// hasn't started.
	pub(super) fn ahead_redraw(&mut self) {
		let Some(Ahead { phase: Phase::Drawn { .. }, .. }) = self.shell.ahead else {
			return;
		};
		let inputs = Inputs {
			config:  self.shell.bars.config.clone(),
			state:   ShellState::default(),
			values:  Arc::clone(&self.shell.bars.values),
			cwd:     self.cwd_text(),
			dark:    self.is_dark(),
			term:    Some(self.term_colors()),
			shell:   self.shell.bars.expected.clone(),
			columns: None,
			command: None,
		};
		let bar = Arc::new(PromptBar::tern(Arc::new(inputs)));
		let bar = bar.shows().then_some(bar);
		if let Some(ahead) = &mut self.shell.ahead {
			ahead.phase = Phase::Drawn { bar };
		}
		self.ahead_unplace();
		self.ahead_place();
	}

	/// Puts the predicted prompt's bar on the cursor's row, unless it is there.
	fn ahead_place(&mut self) {
		let row = self.cursor.row;
		let Some(Ahead { phase: Phase::Drawn { bar }, row: at, .. }) = &mut self.shell.ahead else {
			return;
		};
		let placed = |line: &crate::cell::Line| {
			line
				.bar
				.as_ref()
				.map(|placed| &placed.bar)
				.zip(bar.as_ref())
				.is_some_and(|(placed, bar)| Arc::ptr_eq(placed, bar))
		};
		if *at == row && (bar.is_none() || placed(&self.grid[row])) {
			return;
		}
		*at = row;
		let bar = bar.clone();
		self.ahead_unplace();
		if let Some(bar) = bar {
			self.grid[row].bar = Some(RowBar::new(bar, BarState::Live));
		}
		self.touch();
	}

	/// Takes the predicted prompt's bar off its row. Before the shell's first
	/// prompt it is the only live bar, wherever output moved its row.
	fn ahead_unplace(&mut self) {
		self.edit_live_bar(|slot| *slot = None);
		self.touch();
	}

	/// The shell's prompt starts on the cursor's row (`OSC 133;A`): the
	/// predicted bar gives way to the one the shell's prompt brings.
	pub(super) fn ahead_prompt_start(&mut self) {
		let row = self.cursor.row;
		let Some(ahead) = &mut self.shell.ahead else {
			return;
		};
		if !matches!(ahead.phase, Phase::Drawn { .. }) {
			return;
		}
		ahead.phase = Phase::Started;
		ahead.row = row;
		self.ahead_unplace();
	}

	/// Takes output the screen just parsed into account: the predicted prompt
	/// moves to the cursor's row while it still fits there, and ends when it
	/// doesn't; the shell's input starting has its text wait for the
	/// shell's echo there; and the echo (the cursor leaving the input's
	/// start) ends it. True while the shell's input hasn't started and input
	/// typed for it stays held ([`crate::Terminal::expect_prompt`]).
	pub(crate) fn ahead_output(&mut self) -> bool {
		let Some(ahead) = &self.shell.ahead else {
			return false;
		};
		match ahead.phase {
			Phase::Drawn { .. } => {
				let fits = self.ahead_fits();
				if fits {
					self.ahead_place();
				} else {
					self.ahead_end();
				}
				fits
			},
			Phase::Started => {
				if self.alt_screen() || self.shell.command_running {
					self.ahead_end();
					return false;
				}
				let Some(((below, col), first)) = self.shell.prompt_input.zip(self.prompt_row()) else {
					return true;
				};
				let generation = self.scroll.relined;
				if let Some(ahead) = self.shell.ahead.as_mut().filter(|a| !a.text.is_empty()) {
					ahead.row = first + below;
					ahead.phase = Phase::Sent { col, generation };
				} else {
					self.shell.ahead = None;
				}
				self.touch();
				false
			},
			Phase::Sent { col, generation } => {
				if (self.cursor.row, self.cursor.col) != (ahead.row, col)
					|| self.scroll.relined != generation
				{
					self.ahead_end();
				}
				false
			},
		}
	}

	/// Ends the predicted prompt: its bar goes, and so does its text.
	pub(crate) fn ahead_end(&mut self) {
		let Some(ahead) = self.shell.ahead.take() else {
			return;
		};
		if matches!(ahead.phase, Phase::Drawn { .. }) {
			self.ahead_unplace();
		}
		self.touch();
	}

	/// The screen took a new size: the predicted prompt follows the cursor
	/// (the shell's, started, is on its row), and text sent to the shell no
	/// longer waits for its echo, which a redrawn prompt puts elsewhere.
	pub(super) fn ahead_resized(&mut self) {
		let row = self.cursor.row;
		let Some(ahead) = &mut self.shell.ahead else {
			return;
		};
		match ahead.phase {
			Phase::Drawn { .. } => {
				// The bar went wherever the reflow put its line, if anywhere.
				ahead.row = usize::MAX;
				self.ahead_place();
			},
			Phase::Started => ahead.row = row,
			Phase::Sent { .. } => self.ahead_end(),
		}
	}

	/// Draws `bytes`, typed for the predicted prompt before the shell's input
	/// started: text joins its input, ⌫ (DEL, ^H) erases a character, ^W a
	/// word and ^U the whole input, as line editors do; anything else stops
	/// the drawing there.
	pub(crate) fn ahead_type(&mut self, bytes: &[u8]) {
		let Some(ahead) = self
			.shell
			.ahead
			.as_mut()
			.filter(|a| !a.frozen && !matches!(a.phase, Phase::Sent { .. }))
		else {
			return;
		};
		for ch in String::from_utf8_lossy(bytes).chars() {
			match ch {
				'\x7f' | '\x08' => {
					ahead.text.pop();
				},
				'\x17' => {
					let word = ahead
						.text
						.trim_end()
						.trim_end_matches(|c: char| !c.is_whitespace())
						.len();
					ahead.text.truncate(word);
				},
				'\x15' => ahead.text.clear(),
				ch if ch.is_control() => {
					ahead.frozen = true;
					break;
				},
				ch => ahead.text.push(ch),
			}
		}
		self.touch();
	}

	/// Input typed for the predicted prompt was discarded (^C): its input is
	/// empty again, and what is typed next is drawn.
	pub(crate) fn ahead_discard(&mut self) {
		if let Some(ahead) = &mut self.shell.ahead {
			ahead.text.clear();
			ahead.frozen = false;
			self.touch();
		}
	}

	/// The grid row and column the predicted prompt's text starts at.
	fn ahead_input(&self) -> Option<(&Ahead, usize)> {
		let ahead = self.shell.ahead.as_ref()?;
		let col = match ahead.phase {
			Phase::Sent { col, .. } => col,
			Phase::Drawn { .. } | Phase::Started => self.ahead_columns(),
		};
		Some((ahead, col))
	}

	/// The columns the predicted prompt takes before its input: a preset's
	/// ([`crate::PromptConfig::prompt_columns`]), or in
	/// [`crate::PromptStyle::Imported`] the expected bar's prefix.
	fn ahead_columns(&self) -> usize {
		if self.shell.bars.config.style != crate::PromptStyle::Imported {
			return usize::from(self.shell.bars.config.prompt_columns());
		}
		self.shell.bars.expected.as_ref().map_or(0, |bar| {
			bar.prefix
				.0
				.iter()
				.flat_map(|run| run.text.chars())
				.map(|ch| usize::from(char_width(ch)))
				.sum()
		})
	}

	/// The characters of the predicted prompt's text that fit on its row from
	/// `col`, each with its column and width (characters without one left
	/// out).
	fn ahead_cells(&self, text: &str, col: usize) -> Vec<(char, usize, usize)> {
		let mut at = col;
		let mut cells = Vec::with_capacity(text.len());
		for ch in text.chars() {
			let width = usize::from(char_width(ch));
			if width == 0 {
				continue;
			}
			if at + width > self.cols {
				break;
			}
			cells.push((ch, at, width));
			at += width;
		}
		cells
	}

	/// Draws the predicted prompt's text over `runs`, those of visible row
	/// `row`, when its input is on that row and shows only blanks there yet
	/// (a prompt's blank columns, zsh's erased `PROMPT_SP` mark).
	pub(super) fn ahead_text(&self, row: u16, runs: &mut Vec<Run>) {
		let Some((ahead, col)) = self.ahead_input() else {
			return;
		};
		// Whether `run` shows nothing but narrow blanks from `col` on.
		let blank = |run: &Run| {
			let start = usize::from(run.col);
			start + usize::from(run.cols) <= col
				|| run.multicell.is_none()
					&& run.clusters.is_empty()
					&& run.text.chars().count() == usize::from(run.cols)
					&& run
						.text
						.chars()
						.skip(col.saturating_sub(start))
						.all(|c| c == ' ')
		};
		if ahead.text.is_empty()
			|| usize::from(row) != ahead.row + self.scroll.offset
			|| !runs.iter().all(blank)
		{
			return;
		}
		runs.retain(|run| usize::from(run.col) < col);
		if let Some(run) = runs.last_mut()
			&& usize::from(run.col) + usize::from(run.cols) > col
		{
			// One column a character, as checked above.
			let keep = col - usize::from(run.col);
			let end = run
				.text
				.char_indices()
				.nth(keep)
				.map_or(run.text.len(), |(at, _)| at);
			run.text.truncate(end);
			run.cols = u16::try_from(keep).unwrap_or(u16::MAX);
		}
		// Narrow and wide characters never share a run.
		let mut wide = None;
		for (ch, at, width) in self.ahead_cells(&ahead.text, col) {
			let cols = u16::try_from(width).unwrap_or(1);
			match runs.last_mut() {
				Some(run) if wide == Some(width > 1) => {
					run.text.push(ch);
					run.cols += cols;
				},
				_ => runs.push(Run {
					text: ch.to_string(),
					clusters: Vec::new(),
					pen: Pen::default(),
					link: 0,
					mark: 0,
					selected: false,
					col: u16::try_from(at).unwrap_or(u16::MAX),
					cols,
					multicell: None,
				}),
			}
			wide = Some(width > 1);
		}
	}

	/// Where the cursor shows while the predicted prompt is up: after its
	/// text, (grid row, column).
	pub(super) fn ahead_cursor(&self) -> Option<(usize, usize)> {
		let (ahead, col) = self.ahead_input()?;
		let end = self
			.ahead_cells(&ahead.text, col)
			.last()
			.map_or(col, |&(_, at, width)| at + width);
		Some((ahead.row, end.min(self.cols.saturating_sub(1))))
	}
}

#[cfg(test)]
mod tests {
	use parking_lot::Mutex;

	use super::*;
	use crate::{Inbox, Link, PromptConfig, PromptStyle, Terminal};

	/// What reached a recorded program, in order.
	#[derive(Clone, Debug, PartialEq, Eq)]
	enum Got {
		/// Bytes written.
		Keys(Vec<u8>),
		/// A paste's text.
		Paste(String),
	}

	/// A far end recording what reaches its program.
	struct Recorded(Arc<Mutex<Vec<Got>>>);

	impl Link for Recorded {
		fn write(&mut self, bytes: &[u8]) {
			let mut got = self.0.lock();
			match got.last_mut() {
				Some(Got::Keys(keys)) => keys.extend_from_slice(bytes),
				_ => got.push(Got::Keys(bytes.to_vec())),
			}
		}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, text: &str, _: Vec<(String, Vec<u8>)>) {
			self.0.lock().push(Got::Paste(text.to_owned()));
		}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	/// A 40×6 shell terminal drawing classic prompts that expects its first
	/// prompt, its inbox and what reaches its program.
	fn expecting() -> (Terminal, Inbox, Arc<Mutex<Vec<Got>>>) {
		let mut screen = Screen::new(40, 6);
		screen.set_prompt_config(classic());
		let inbox = Inbox::new();
		let got = Arc::new(Mutex::new(Vec::new()));
		let mut term = Terminal::remote(screen, Recorded(Arc::clone(&got)), &inbox);
		term.expect_prompt();
		(term, inbox, got)
	}

	fn classic() -> PromptConfig {
		PromptConfig { style: PromptStyle::Classic, ..PromptConfig::default() }
	}

	/// The columns a classic prompt takes before its input.
	fn columns() -> u16 {
		classic().prompt_columns()
	}

	/// What zsh writes up to its first prompt's input: its state, the
	/// `PROMPT_SP` mark erased again (the cursor was at a row's start), the
	/// prompt's start, its blank columns, its input's start.
	fn first_prompt() -> String {
		let blanks = " ".repeat(usize::from(columns()));
		format!(
			"\x1b_npp;s;{{\"status\":0}}\x1b\\\x1b[1m\x1b[7m%\x1b[27m\x1b[0m{}\r \
			 \r\x1b]133;A\x07{blanks}\x1b]133;B\x07",
			" ".repeat(39),
		)
	}

	/// Visible row `row` as drawn (narrow text), from column `from` on and
	/// without trailing blanks.
	fn drawn(term: &Terminal, row: u16, from: u16) -> String {
		let mut cells = vec![' '; usize::from(term.screen().cols())];
		for run in term.screen().shown().runs(row) {
			for (i, ch) in run.text.chars().enumerate() {
				if let Some(cell) = cells.get_mut(usize::from(run.col) + i) {
					*cell = ch;
				}
			}
		}
		let text: String = cells[usize::from(from)..].iter().collect();
		text.trim_end().to_owned()
	}

	/// The rows with a bar, and whether each is live.
	fn bars(term: &Terminal) -> Vec<(i64, bool)> {
		term
			.screen()
			.prompt_bars()
			.iter()
			.map(|(row, bar)| (*row, bar.live()))
			.collect()
	}

	#[test]
	fn typing_before_the_first_prompt_waits_in_the_predicted_one_until_the_shell_takes_it() {
		let (mut term, inbox, got) = expecting();
		let input = columns();
		assert_eq!(bars(&term), [(0, true)], "the prompt shows before the shell");
		assert_eq!(term.screen().cursor(), Some((0, input)));
		term.write(b"lss");
		term.write(b"\x7f");
		assert!(got.lock().is_empty(), "nothing reaches a shell not taking input");
		assert_eq!(drawn(&term, 0, input), "ls");
		assert_eq!(term.screen().cursor(), Some((0, input + 2)));

		inbox.push(first_prompt().as_bytes());
		term.pump();
		assert_eq!(*got.lock(), [Got::Keys(b"lss\x7f".to_vec())]);
		assert_eq!(bars(&term), [(0, true)], "the shell's prompt where the predicted one was");
		assert!(!drawn(&term, 0, 0).contains('%'), "no partial line before the prompt");
		assert_eq!(drawn(&term, 0, input), "ls", "the text waits for the shell's echo");
		assert_eq!(term.screen().cursor(), Some((0, input + 2)));

		inbox.push(b"ls");
		term.pump();
		assert_eq!(drawn(&term, 0, input), "ls");
		// The shell erasing its line erases it for good.
		inbox.push(b"\x08\x08\x1b[K");
		term.pump();
		assert_eq!(drawn(&term, 0, input), "");
		assert_eq!(term.screen().cursor(), Some((0, input)));
	}

	#[test]
	fn the_predicted_bar_is_the_one_the_first_prompt_brings() {
		let (mut term, inbox, _) = expecting();
		let predicted = term.screen().prompt_bar(0).expect("a predicted bar").bar;
		inbox.push(first_prompt().as_bytes());
		term.pump();
		let real = term.screen().prompt_bar(0).expect("the shell's bar").bar;
		assert_eq!(predicted.look, real.look);
		assert_eq!(predicted.prefix.plain(), real.prefix.plain());
	}

	#[test]
	fn output_before_the_prompt_moves_it_down_and_a_question_sends_what_was_held() {
		let (mut term, inbox, got) = expecting();
		term.write(b"y");
		inbox.push(b"Welcome\r\n");
		term.pump();
		assert!(got.lock().is_empty());
		assert_eq!(bars(&term), [(1, true)]);
		assert_eq!(drawn(&term, 1, columns()), "y");

		inbox.push(b"Update now? [Y/n] ");
		term.pump();
		assert_eq!(*got.lock(), [Got::Keys(b"y".to_vec())]);
		assert_eq!(bars(&term), [], "no prompt was coming there");
		assert_eq!(drawn(&term, 1, 0), "Update now? [Y/n]");
		assert_eq!(term.screen().cursor(), Some((1, 18)));
	}

	#[test]
	fn a_command_started_before_the_first_prompt_gets_its_input() {
		let (mut term, inbox, got) = expecting();
		term.write(b"/");
		assert!(got.lock().is_empty());

		// The shell runs its restored command without drawing a prompt, and
		// the command (an inline chat, for example) draws no terminal text.
		inbox.push(b"\x1b]133;C\x07");
		term.pump();
		assert_eq!(*got.lock(), [Got::Keys(b"/".to_vec())]);
		assert!(bars(&term).is_empty());

		term.write(b"\r");
		assert_eq!(*got.lock(), [Got::Keys(b"/\r".to_vec())]);
	}

	#[test]
	fn ctrl_c_discards_what_was_typed_and_with_nothing_typed_reaches_the_startup() {
		let (mut term, _, got) = expecting();
		term.write(b"sleep 9");
		term.write(b"\x03");
		assert!(got.lock().is_empty());
		assert_eq!(drawn(&term, 0, 0), "");
		term.write(b"\x03");
		assert_eq!(*got.lock(), [Got::Keys(b"\x03".to_vec())]);
	}

	#[test]
	fn a_paste_before_the_first_prompt_is_pasted_into_it_after_what_was_typed() {
		let (mut term, inbox, got) = expecting();
		term.write(b"x");
		term.paste("echo hi\necho there", Vec::new());
		assert!(got.lock().is_empty());
		assert_eq!(drawn(&term, 0, columns()), "xecho hi");
		inbox.push(first_prompt().as_bytes());
		term.pump();
		assert_eq!(*got.lock(), [
			Got::Keys(b"x".to_vec()),
			Got::Paste(String::from("echo hi\necho there"))
		]);
	}

	/// What an imported-style (powerlevel10k) zsh writes for a prompt in
	/// `dir` after a command line that ended with `status`: its directory,
	/// its state, its own bar (a styled line reading `line`, the prompt `❯ `
	/// before its input), the prompt's start, the blank columns the bar's
	/// prompt goes over, its input's start.
	fn imported_prompt(dir: &str, status: i32, line: &str) -> String {
		format!(
			"\x1b]7;file://h{dir}\x07\x1b_npp;s;{{\"status\":{status}}}\x1b\\\x1b_npp;p;{{\"styled\":\
			 {{\"left\":[\"{line}\"],\"input\":\"❯ \"}}}}\x1b\\\x1b]133;A\x07  \x1b]133;B\x07"
		)
	}

	/// The left side of the styled bar above visible row `row`.
	fn styled_left(term: &Terminal, row: u16) -> Option<String> {
		let bar = term.screen().prompt_bar(row)?.bar;
		let crate::prompt_bar::BarLook::Styled(look) = &bar.look else {
			panic!("a styled bar");
		};
		Some(
			look
				.left
				.iter()
				.map(crate::prompt_bar::StyledText::plain)
				.collect(),
		)
	}

	/// A terminal on a `cols`×6 screen whose bars are imported, its inbox and
	/// what reaches its program.
	fn imported(cols: u16) -> (Terminal, Inbox, Arc<Mutex<Vec<Got>>>) {
		let mut screen = Screen::new(cols, 6);
		screen.set_prompt_config(PromptConfig::default());
		let inbox = Inbox::new();
		let got = Arc::new(Mutex::new(Vec::new()));
		let term = Terminal::remote(screen, Recorded(Arc::clone(&got)), &inbox);
		(term, inbox, got)
	}

	#[test]
	fn an_imported_first_prompt_shows_the_bar_of_a_fresh_prompt_in_its_directory() {
		let (mut shown, inbox, _) = imported(40);
		inbox.push(imported_prompt("/w", 0, "w main").as_bytes());
		inbox.push(b"\x1b]133;C\x07\r\nerr\r\n");
		inbox.push(imported_prompt("/w", 1, "w main x").as_bytes());
		shown.pump();
		let (dir, bar) = shown
			.screen()
			.fresh_prompt_bar()
			.expect("a fresh prompt's bar");
		assert_eq!(dir, "/w");
		let bar = Arc::clone(bar);
		let restored =
			Screen::restore(&shown.screen().save(), crate::Config::default()).expect("restores");
		assert_eq!(
			restored
				.fresh_prompt_bar()
				.map(|(dir, bar)| (dir.to_owned(), bar.json().to_owned())),
			Some((String::from("/w"), bar.json().to_owned())),
			"a failed command's prompt isn't a fresh one; a reattached window knows it too"
		);

		let (mut term, inbox, got) = imported(40);
		term.expect_prompt();
		assert_eq!(bars(&term), [], "unknown, the shell's own bar isn't predicted");
		term.screen_mut().expect_shell_bar(bar);
		assert_eq!(styled_left(&term, 0).as_deref(), Some("w main"), "the fresh prompt's bar");
		term.write(b"ls");
		assert_eq!(drawn(&term, 0, 2), "ls", "typed after its prompt's columns");
		assert_eq!(term.screen().cursor(), Some((0, 4)));
		assert!(got.lock().is_empty());

		inbox.push(imported_prompt("/w", 0, "w main").as_bytes());
		term.pump();
		assert_eq!(*got.lock(), [Got::Keys(b"ls".to_vec())]);
		assert_eq!(bars(&term), [(0, true)], "the shell's bar where the predicted one was");
	}

	#[test]
	fn a_screen_showing_output_expects_no_prompt() {
		let mut screen = Screen::new(40, 6);
		screen.feed(b"$ ");
		let inbox = Inbox::new();
		let got = Arc::new(Mutex::new(Vec::new()));
		let mut term = Terminal::remote(screen, Recorded(Arc::clone(&got)), &inbox);
		term.expect_prompt();
		term.write(b"ls");
		assert_eq!(*got.lock(), [Got::Keys(b"ls".to_vec())]);
	}
}
