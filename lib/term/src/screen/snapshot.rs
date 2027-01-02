//! Whole-screen snapshots as compact bytes: what a session daemon keeps and
//! what a window attaching to it restores to draw at once.
//!
//! The bytes are a `stencil.term.Screen` or `stencil.term.History` protobuf
//! (`proto/term.proto`, the schema between builds; [`crate::pb`] is its
//! generated code), so a build reads another build's snapshot, skipping
//! fields it does not know. Snapshots the previous build wrote (`TSS5`,
//! `TSH3`, told by their first four bytes) are still read through
//! [`super::snapshot_legacy`]; a protobuf never starts with `T`.
//!
//! [`Screen::save`] covers everything on screen: both grids (main and, while
//! a full-screen program runs, alternate), whether the main one was cleared
//! since it last scrolled, the cursor, the colors its program gave it, its
//! saved copies, the scroll region, modes, keyboard flags, character sets, tab
//! stops, titles, the working directory, OSC 1337 user variables,
//! shell-integration state (the current and next prompt bars included),
//! hyperlinks, the program's progress report
//! (`OSC 9;4`, [`Screen::progress`]), its status records (OSC 7501,
//! [`Screen::status`]) and, while a synchronized update holds, the frame it
//! holds ([`Screen::shown`]), so a mirror restored mid-update draws that
//! frame, not the output the update hides.
//! [`Screen::save_history`] is the scrollback: its cold pages are copied as
//! they are stored (already packed and deflated) with their landmarks, the
//! lines anchoring surfaces or carrying prompt bars, so restoring a long
//! scrollback costs a copy and unpacking the pages with a prompt bar, not a
//! decode of every line. A mirror restores the
//! screen first ([`Screen::restore`]) and adds the scrollback when it
//! arrives ([`Screen::restore_history`]), above whatever arrived meanwhile.
//!
//! TSP surfaces ride along in [`Screen::save`], wherever their anchor row
//! is: with the screen state come the TSP messages that rebuild every
//! surface (`Screen::surfaces_snapshot`), which [`Screen::restore`] replays
//! through the parser. An inline surface anchored in the scrollback waits
//! for [`Screen::restore_history`] to bring its row. Lens blocks ride along
//! the same way (`o` with `mode:"block"`); one still running reopens its lens
//! and captures on (`screen/lens.rs`). Their blobs do not: the replayed
//! frames read them back from [`Config::blob_cache`] (a mirror's terminal
//! does it later with [`Config::defer_blobs`]), and a mirror asks its host
//! for the rest ([`Screen::take_missing_blobs`]).
//!
//! A store keeping snapshots one after another takes a scrollback apart
//! ([`split_history`]): each cold page keeps its bytes from one snapshot to
//! the next until it changes or leaves, so the store writes each page once
//! and [`join_history`] puts the snapshot back together.
//!
//! Lines use the packing in [`super::pack`]. Ordinary snapshots omit images;
//! live mirror checkpoints include them. Neither carries user marks or the
//! viewport's scroll position.

use std::{collections::VecDeque, sync::Arc};

use prost::{
	Message,
	encoding::{WireType, decode_key, decode_varint, encoded_len_varint},
};
use stencil_color::Rgb8;

use super::{
	Charset, Cursor, CursorShape, Modes, Saved, Screen,
	bar::{Bars, FreshBar},
	links::HyperlinkPool,
	pack::{self, Corrupt, Writer},
	scrollback::{Landmark, Scrollback},
	snapshot_legacy,
	sync::Frame,
};
use crate::{
	Config,
	cell::{Attrs, Color, Line, Pen, Style, Underline},
	colors::{CursorColors, ProgramColor},
	keys::KeyFlagStack,
	mouse::{MouseEncoding, MouseTracking},
	notify::ProgressState,
	pb::term as pb,
	prompt_bar::PromptBar,
	status::Records,
	surface::SurfaceId,
};

/// How much of a saved screen to build.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Extent {
	/// All of it.
	Whole,
	/// Passing over what its surfaces hold ([`Screen::outline`]).
	Outline,
}

impl Screen {
	/// The screen, without its scrollback, as bytes [`Screen::restore`]
	/// reads back (see the module docs).
	#[must_use]
	pub fn save(&self) -> Vec<u8> {
		let _span =
			tracing::trace_span!("screen_snapshot", cols = self.cols, rows = self.rows).entered();
		pb::Screen::from(self).encode_to_vec()
	}

	/// Saves a sleeping screen with auxiliary surfaces finalized and `archived`
	/// detached.
	#[must_use]
	pub fn save_hibernated(&self, archived: Option<SurfaceId>) -> Vec<u8> {
		let mut saved = message(self, false, false);
		saved.surfaces = self.surfaces_snapshot(super::surface::Snapshot::Frozen(archived));
		saved.encode_to_vec()
	}

	/// Whether the screen can be sent to a live mirror without losing an
	/// unfinished graphics upload.
	#[must_use]
	pub const fn can_save_live(&self) -> bool {
		!self.gfx.main.upload_pending() && !self.gfx.alt.upload_pending()
	}

	/// [`Self::save`] with the parser and graphics needed to continue the
	/// imageless output stream. Take only when [`Self::can_save_live`] holds.
	#[must_use]
	pub fn save_live(&self) -> Vec<u8> {
		let _span =
			tracing::trace_span!("screen_snapshot_live", cols = self.cols, rows = self.rows).entered();
		message(self, true, true).encode_to_vec()
	}

	/// [`Screen::save`] without the TSP surfaces: the grid and every other
	/// piece of state, small however much a surface holds. A session daemon
	/// sends it to a network window that waits for every pane's screen
	/// before it connects, ahead of the full snapshot that replaces it.
	#[must_use]
	pub fn save_bare(&self) -> Vec<u8> {
		let _span =
			tracing::trace_span!("screen_snapshot_bare", cols = self.cols, rows = self.rows).entered();
		message(self, false, false).encode_to_vec()
	}

	/// [`Screen::save`] for a copy others see (a pane recording): without
	/// the OSC 1337 user variables, and with the environment the shell
	/// reported for its prompts ([`crate::prompt_bar::model::ShellState::env`]:
	/// `PATH` and the variables `TERN_PROMPT_ENV` names) cut to `HOME`, which
	/// bars draw the directory under as `~`, in the next prompt's state and
	/// every bar Tern drew from one.
	#[must_use]
	pub fn save_public(&self) -> Vec<u8> {
		public(message(self, true, false)).encode_to_vec()
	}

	/// [`Screen::save_bare`] for a copy others see, as
	/// [`Screen::save_public`].
	#[must_use]
	pub fn save_bare_public(&self) -> Vec<u8> {
		public(message(self, false, false)).encode_to_vec()
	}

	/// A screen from [`Screen::save`] bytes, with `config` (the scrollback
	/// comes later through [`Screen::restore_history`]).
	///
	/// # Errors
	/// When the bytes are not a screen snapshot.
	pub fn restore(bytes: &[u8], config: Config) -> Result<Self, Corrupt> {
		let _span = tracing::debug_span!("screen_restore", bytes = bytes.len()).entered();
		let mut screen = if bytes.starts_with(snapshot_legacy::SCREEN_MAGIC) {
			snapshot_legacy::screen_v5(bytes, config)?
		} else {
			Self::from_message(pb::Screen::decode(bytes).map_err(|_| Corrupt)?, config)?
		};
		// Saved inside a synchronized update by a writer that kept no held
		// frame: the update holds what was saved.
		if screen.synchronized() && screen.held().is_none() {
			screen.freeze();
		}
		Ok(screen)
	}

	/// The outline ([`Screen::outline`]) of the screen [`Screen::save`] bytes
	/// hold: its documents and images are never built.
	///
	/// # Errors
	/// When the bytes are not a screen snapshot.
	pub fn restore_outline(bytes: &[u8], config: Config) -> Result<Self, Corrupt> {
		if bytes.starts_with(snapshot_legacy::SCREEN_MAGIC) {
			let mut screen = Self::restore(bytes, config)?;
			screen.outline();
			return Ok(screen);
		}
		let _span = tracing::debug_span!("screen_restore_outline", bytes = bytes.len()).entered();
		let mut message = pb::Screen::decode(bytes).map_err(|_| Corrupt)?;
		message.graphics_main = None;
		message.graphics_alt = None;
		let mut screen = Self::build(message, config, Extent::Outline)?;
		screen.shed_drawing();
		if screen.synchronized() && screen.held().is_none() {
			screen.freeze();
		}
		Ok(screen)
	}

	/// The scrollback as bytes [`Screen::restore_history`] reads back.
	#[must_use]
	pub fn save_history(&self) -> Vec<u8> {
		let _span = tracing::trace_span!("history_snapshot").entered();
		self.encode_history(self.scroll.history.save())
	}

	/// [`Screen::save_history`] of the newest lines that fit in `max` bytes:
	/// the newest cold pages whole, then the recent lines (those alone may
	/// be over `max`). Costs what it writes, however long the scrollback.
	#[must_use]
	pub fn save_history_within(&self, max: usize) -> Vec<u8> {
		let _span = tracing::trace_span!("history_snapshot", max).entered();
		let history = self
			.scroll
			.history
			.save_within(max.saturating_sub(self.history_header_len()));
		self.encode_history(history)
	}

	/// A page of the scrollback, for a mirror that loads it a page at a
	/// time from the newest: [`Screen::save_history`] of the lines with an
	/// absolute number below `before` (lines are numbered as
	/// [`Screen::lines_pushed`] counts them), the newest that fit in `max`
	/// bytes (whole cold pages, as [`Screen::save_history_within`]; never
	/// empty while such lines are kept), with the absolute number of its
	/// oldest line and whether older lines remain. Pages asked from
	/// [`Screen::lines_pushed`] down, each before the last one's oldest
	/// line, tile the scrollback: lines scrolled in meanwhile are numbered
	/// past them, and lines the scrollback limit drops meanwhile only end
	/// the paging sooner. Costs what it writes, however long the scrollback.
	#[must_use]
	pub fn save_history_page(&self, before: u64, max: usize) -> (Vec<u8>, u64, bool) {
		let _span = tracing::trace_span!("history_page", before, max).entered();
		let header = self.history_header_len();
		let kept = self.scroll.history.len();
		let oldest = self.scroll.pushed - kept as u64;
		let end = before.min(self.scroll.pushed);
		let index = usize::try_from(end.saturating_sub(oldest)).unwrap_or(kept);
		let (history, start) = self
			.scroll
			.history
			.save_before(index, max.saturating_sub(header));
		let top = if end <= oldest {
			end
		} else {
			oldest + start as u64
		};
		(self.encode_history(history), top, end > oldest && start > 0)
	}

	/// `history` encoded with the fields the scrollback leaves to its screen
	/// ([`Screen::history_header_len`] bytes): the width its lines were
	/// wrapped at and whether one may hold an OSC 66 block.
	fn encode_history(&self, mut history: pb::History) -> Vec<u8> {
		history.cols = size_code(self.cols);
		history.blocks = Some(self.scroll.blocks);
		history.encode_to_vec()
	}

	/// What [`Screen::encode_history`] adds to the scrollback's bytes: `cols`
	/// (tag and varint) and `blocks` (tag and byte).
	fn history_header_len(&self) -> usize {
		1 + encoded_len_varint(u64::from(size_code(self.cols))) + 2
	}

	/// Puts the scrollback a [`Screen::save_history`] describes above this
	/// screen's own, rewrapped when the width changed since. Absolute line
	/// numbers shift, so the selection is dropped.
	///
	/// # Errors
	/// When the bytes are not a scrollback snapshot (nothing changes).
	pub fn restore_history(&mut self, bytes: &[u8]) -> Result<(), Corrupt> {
		if self.outlined {
			return Ok(());
		}
		let _span = tracing::debug_span!("history_restore", bytes = bytes.len()).entered();
		self.touch();
		self.settle_reflow();
		let message = if bytes.starts_with(snapshot_legacy::HISTORY_MAGIC) {
			snapshot_legacy::history_v3(bytes)?
		} else {
			pb::History::decode(bytes).map_err(|_| Corrupt)?
		};
		let cols = usize::try_from(message.cols).map_err(|_| Corrupt)?;
		let blocks = message.blocks.unwrap_or(true);
		let mut older = Scrollback::restore(message)?;
		self.scroll.blocks |= blocks;
		if cols != self.cols
			&& let Ok(c) = u16::try_from(cols)
		{
			// Rewrap through a scratch screen of the old width.
			let mut scratch = Self::with_config(c.max(1), 1, self.config.clone());
			scratch.scroll.pushed = older.len() as u64;
			scratch.scroll.history = older;
			scratch.resize(self.cols(), 1);
			older = std::mem::replace(&mut scratch.scroll.history, Scrollback::new());
		}
		// Restored surfaces awaiting their anchor may find it here; any
		// other anchor names a surface this screen never had. The pages'
		// landmarks give both and the bars, unpacking only pages with a bar.
		let awaiting = std::mem::take(&mut self.tsp.surfaces.awaiting);
		let mut stray = false;
		let mut found: Vec<(usize, SurfaceId)> = Vec::new();
		let mut bars = VecDeque::new();
		older.landmarks(|index, mark| match mark {
			Landmark::Anchor(key) if awaiting.contains(&key) => found.push((index, key)),
			Landmark::Anchor(_) => stray = true,
			Landmark::Bar(bar) => bars.push_back((index as u64, bar.clone())),
		});
		if stray {
			older.drop_anchors(|key| !awaiting.contains(&key));
		}
		let added = u64::try_from(older.len()).unwrap_or(u64::MAX);
		self.bar_history_prepending(added, bars);
		self.scroll.history.prepend(older);
		self.scroll.pushed += added;
		self.renumber(0);
		// Absolute numbers of the lines already here moved up by `added`.
		for (abs, _) in &mut self.tsp.anchors {
			*abs += added;
		}
		self.elide_prepended(added);
		self.shift_held(added.cast_signed());
		let base = self.scroll.pushed - self.scroll.history.len() as u64;
		for &(i, key) in found.iter().rev() {
			self.tsp.anchors.push_front((base + i as u64, key));
		}
		for key in awaiting {
			if !found.iter().any(|(_, k)| *k == key) {
				self.tsp.surfaces.remove(key);
			}
		}
		self.trim_history();
		self.clear_selection();
		self.scroll.last_visited_prompt = None;
		Ok(())
	}

	/// The screen a `Screen` message describes, with `config`.
	fn from_message(m: pb::Screen, config: Config) -> Result<Self, Corrupt> {
		Self::build(m, config, Extent::Whole)
	}

	/// `extent` of the screen a `Screen` message describes, with `config`.
	fn build(m: pb::Screen, config: Config, extent: Extent) -> Result<Self, Corrupt> {
		let (cols, rows) = grid_size(size_of(m.cols)?, size_of(m.rows)?)?;
		let grid = grid_of(&m.grid, &m.grid_statuses, rows, cols)?;
		let mut s = Self::with_grid(grid, cols, config);
		s.outlined = extent == Extent::Outline;
		s.scroll.blocks = m.blocks.unwrap_or(true);
		if let Some(main) = &m.main_stash {
			s.scroll.main_stash = Some(grid_of(main, &m.main_stash_statuses, rows, cols)?);
			s.gfx.alt_active = true;
		}
		s.cursor = cursor_of(m.cursor.unwrap_or_default(), rows, cols)?;
		s.vt.saved = [
			m.saved_main
				.map(|saved| saved_of(saved, rows, cols))
				.transpose()?,
			m.saved_alt
				.map(|saved| saved_of(saved, rows, cols))
				.transpose()?,
		];
		s.vt.top = size_of(m.top)?;
		s.vt.bottom = size_of(m.bottom)?;
		if s.vt.top > s.vt.bottom || s.vt.bottom >= rows {
			return Err(Corrupt);
		}
		s.modes = m
			.modes
			.map_or_else(|| Ok(Modes::default()), Modes::try_from)?;
		s.vt.tabs = vec![false; cols];
		for col in m.tabs {
			*s.vt.tabs.get_mut(size_of(col)?).ok_or(Corrupt)? = true;
		}
		s.vt.charsets = [charset_of(m.g0)?, charset_of(m.g1)?];
		s.vt.shift = size_of(m.shift)?.min(1);
		s.titles.title = m.title;
		s.titles.icon_title = m.icon_title;
		s.shell.cwd = m.cwd.map(Into::into);
		s.shell.user_vars = m.user_vars.into_iter().map(|v| (v.name, v.value)).collect();
		s.vt.key_flags = [key_flags_of(&m.key_flags_main)?, key_flags_of(&m.key_flags_alt)?];
		s.look.cursor_shape = shape_of(m.cursor_shape)?;
		s.look.cursor_shape_set = m.cursor_shape_set;
		s.palette
			.restore_cursor_colors(cursor_colors_of(m.cursor_colors));
		s.shell.last_exit_status = m.last_exit_status;
		s.shell.command_running = m.command_running;
		s.shell.command_line = m.command_line;
		s.shell.command_drew = m.command_drew;
		let percent = u8::try_from(m.progress_percent)
			.ok()
			.filter(|&p| p <= 100)
			.ok_or(Corrupt)?;
		s.host
			.notifications
			.set_progress(progress_of(m.progress)?, percent);
		s.host.status =
			Records::restore(&m.status, [m.status_reported, m.status_mapped, m.status_superseded]);
		s.vt.active_link = m.active_link;
		s.vt.links = HyperlinkPool::from_keys(m.link_keys);
		s.scroll.cleared = m.cleared;
		s.shell.prompt_input = m
			.prompt_input
			.map(|p| Ok::<_, Corrupt>((size_of(p.below)?, size_of(p.col)?)))
			.transpose()?;
		let bar = |json: Option<String>| {
			json
				.map(|json| PromptBar::restore(&json).map(Arc::new).ok_or(Corrupt))
				.transpose()
		};
		fn json<T: serde::de::DeserializeOwned>(json: Option<String>) -> Result<Option<T>, Corrupt> {
			json
				.map(|json| serde_json::from_str(&json).map_err(|_| Corrupt))
				.transpose()
		}
		let fresh = bar(m.fresh_prompt_bar)?
			.zip(m.fresh_prompt_cwd)
			.map(|(bar, cwd)| FreshBar { cwd, bar });
		s.shell.bars = Bars {
			fresh,
			current: bar(m.prompt_bar)?,
			next: bar(m.prompt_bar_next)?,
			next_state: json(m.prompt_state_next)?,
			up: m.prompt_bar_up,
			config: json(m.prompt_config)?.unwrap_or_default(),
			values: Arc::new(json(m.prompt_values)?.unwrap_or_default()),
			// A prediction is this screen's own (its input): a restored
			// provisional bar is the live one.
			..Bars::default()
		};
		s.restore_surfaces(m.surfaces_next, &m.surfaces, true);
		if let Some(chunks) = m.surface_chunks {
			s.tsp.surfaces.chunks.restore(chunks);
			if extent == Extent::Outline {
				s.tsp.surfaces.chunks.outline();
			}
		}
		if m.cell_width > 0 && m.cell_height > 0 {
			let cell = crate::CellSize::new(m.cell_width, m.cell_height);
			s.cell_px = cell;
			s.gfx.cell_px = cell;
		}
		if let Some(graphics) = m.graphics_main
			&& !s.gfx.main.restore_snapshot(graphics)
		{
			return Err(Corrupt);
		}
		if let Some(graphics) = m.graphics_alt
			&& !s.gfx.alt.restore_snapshot(graphics)
		{
			return Err(Corrupt);
		}
		// Restored after surfaces (which replay through the parser) so any
		// unfinished escape/UTF-8 sequence stays intact for the next output.
		if let Some(parser) = m.parser
			&& !s.parser.restore_state(parser)
		{
			return Err(Corrupt);
		}
		if let Some(held) = m.held.filter(|_| s.synchronized()) {
			let frame = frame_of(held, rows, cols, s.alt_screen())?;
			s.hold(frame);
		}
		Ok(s)
	}
}

impl From<&Screen> for pb::Screen {
	fn from(s: &Screen) -> Self {
		message(s, true, false)
	}
}

/// `s` as a snapshot message, its surfaces' rebuilding TSP messages only
/// when `surfaces`, and its live parser/graphics state only when `live`.
fn message(s: &Screen, surfaces: bool, live: bool) -> pb::Screen {
	let (progress, percent) = s.progress().unwrap_or_default();
	let (status, [status_reported, status_mapped, status_superseded]) = s.host.status.save();
	pb::Screen {
		cols: size_code(s.cols),
		rows: size_code(s.rows),
		grid: grid_code(&s.grid),
		main_stash: s.scroll.main_stash.as_ref().map(grid_code),
		cursor: Some(pb::Cursor::from(&s.cursor)),
		saved_main: s.vt.saved[0].as_ref().map(pb::SavedCursor::from),
		saved_alt: s.vt.saved[1].as_ref().map(pb::SavedCursor::from),
		top: size_code(s.vt.top),
		bottom: size_code(s.vt.bottom),
		modes: Some(pb::Modes::from(&s.modes)),
		tabs: s
			.vt
			.tabs
			.iter()
			.enumerate()
			.filter(|(_, t)| **t)
			.map(|(col, _)| size_code(col))
			.collect(),
		g0: charset_code(s.vt.charsets[0]),
		g1: charset_code(s.vt.charsets[1]),
		shift: size_code(s.vt.shift),
		title: s.titles.title.clone(),
		icon_title: s.titles.icon_title.clone(),
		cwd: s
			.shell
			.cwd
			.as_ref()
			.map(|cwd| cwd.to_string_lossy().into_owned()),
		user_vars: s
			.shell
			.user_vars
			.iter()
			.map(|(name, value)| pb::UserVar { name: name.clone(), value: value.clone() })
			.collect(),
		key_flags_main: s.vt.key_flags[0].entries().to_vec(),
		key_flags_alt: s.vt.key_flags[1].entries().to_vec(),
		cursor_shape: shape_code(s.look.cursor_shape),
		cursor_shape_set: s.look.cursor_shape_set,
		last_exit_status: s.shell.last_exit_status,
		command_running: s.shell.command_running,
		command_line: s.shell.command_line.clone(),
		command_drew: s.shell.command_drew,
		blocks: Some(s.scroll.blocks),
		active_link: s.vt.active_link,
		link_keys: s.vt.links.keys().map(<[u8]>::to_vec).collect(),
		surfaces_next: s.tsp.surfaces.next,
		surfaces: if surfaces {
			s.surfaces_snapshot(super::surface::Snapshot::Live)
		} else {
			Vec::new()
		},
		cleared: s.scroll.cleared,
		prompt_input: s
			.shell
			.prompt_input
			.map(|(below, col)| pb::PromptInput { below: size_code(below), col: size_code(col) }),
		prompt_bar: s
			.shell
			.bars
			.current
			.as_ref()
			.map(|bar| bar.json().to_owned()),
		prompt_bar_next: s.shell.bars.next.as_ref().map(|bar| bar.json().to_owned()),
		prompt_bar_up: s.shell.bars.up,
		prompt_config: Some(serde_json::to_string(&s.shell.bars.config).unwrap_or_default()),
		prompt_state_next: s
			.shell
			.bars
			.next_state
			.as_ref()
			.and_then(|state| serde_json::to_string(state).ok()),
		prompt_values: Some(serde_json::to_string(&*s.shell.bars.values).unwrap_or_default()),
		progress: progress_code(progress),
		progress_percent: u32::from(percent),
		status,
		status_reported,
		status_mapped,
		status_superseded,
		surface_chunks: if live {
			s.tsp.surfaces.chunks.save()
		} else {
			None
		},
		grid_statuses: pack::bar_statuses(&s.grid),
		main_stash_statuses: s
			.scroll
			.main_stash
			.as_ref()
			.map_or_default(pack::bar_statuses),
		fresh_prompt_bar: s
			.shell
			.bars
			.fresh
			.as_ref()
			.map(|fresh| fresh.bar.json().to_owned()),
		fresh_prompt_cwd: s.shell.bars.fresh.as_ref().map(|fresh| fresh.cwd.clone()),
		parser: live.then(|| s.parser.save_state()).flatten(),
		graphics_main: live.then(|| s.gfx.main.save_snapshot()).flatten(),
		graphics_alt: live.then(|| s.gfx.alt.save_snapshot()).flatten(),
		cell_width: if live { s.cell_px.width } else { 0 },
		cell_height: if live { s.cell_px.height } else { 0 },
		held: s.held().map(pb::HeldFrame::from),
		cursor_colors: cursor_colors_code(s.palette.cursor_colors()),
	}
}

impl From<&Frame> for pb::HeldFrame {
	fn from(f: &Frame) -> Self {
		Self {
			grid:             grid_code(&f.lines),
			grid_statuses:    pack::bar_statuses(&f.lines),
			cursor_row:       f.cursor.map(|(row, _)| u32::from(row)),
			cursor_col:       f.cursor.map_or(0, |(_, col)| u32::from(col)),
			show_cursor:      f.show_cursor,
			cursor_shape:     shape_code(f.shape),
			cursor_shape_set: f.shape_set,
			cursor_blink:     f.blink,
			alt_screen:       Some(f.alt_screen),
			cursor_colors:    cursor_colors_code(f.cursor_colors),
		}
	}
}

/// The frame a held synchronized update draws, as `h` describes it, inside
/// a `rows`×`cols` grid; of the buffer `alt_screen` names when `h` does not
/// say.
fn frame_of(
	h: pb::HeldFrame,
	rows: usize,
	cols: usize,
	alt_screen: bool,
) -> Result<Frame, Corrupt> {
	let cell = |v: u32, end: usize| {
		u16::try_from(v)
			.ok()
			.filter(|&v| usize::from(v) < end)
			.ok_or(Corrupt)
	};
	let cursor = h
		.cursor_row
		.map(|row| Ok((cell(row, rows)?, cell(h.cursor_col, cols)?)))
		.transpose()?;
	Ok(Frame {
		lines: grid_of(&h.grid, &h.grid_statuses, rows, cols)?.into(),
		cursor,
		show_cursor: h.show_cursor,
		shape: shape_of(h.cursor_shape)?,
		shape_set: h.cursor_shape_set,
		blink: h.cursor_blink,
		alt_screen: h.alt_screen.unwrap_or(alt_screen),
		cursor_colors: cursor_colors_of(h.cursor_colors),
	})
}

/// `m` for a copy others see ([`Screen::save_public`]): the shell's
/// environment cut to `HOME` in the next prompt's state, the current, next
/// and fresh bars, and the bars on the rows of the grid, the alternate
/// screen's stash and a held frame.
fn public(mut m: pb::Screen) -> pb::Screen {
	m.user_vars.clear();
	for json in [&mut m.prompt_bar, &mut m.prompt_bar_next, &mut m.fresh_prompt_bar]
		.into_iter()
		.flatten()
	{
		if let Some(bar) = PromptBar::restore(json).and_then(|bar| bar.public()) {
			bar.json().clone_into(json);
		}
	}
	m.prompt_state_next = m
		.prompt_state_next
		.and_then(|json| crate::prompt_bar::public_state(json.as_bytes()));
	for grid in [Some(&mut m.grid), m.main_stash.as_mut(), m.held.as_mut().map(|h| &mut h.grid)]
		.into_iter()
		.flatten()
	{
		public_grid(grid);
	}
	m
}

/// The packed lines of `grid` with their bars' environment cut to `HOME`;
/// as they are when no bar has more, or they do not unpack.
fn public_grid(grid: &mut Vec<u8>) {
	let Ok(mut lines) = pack::decode_lines(grid) else {
		return;
	};
	let mut changed = false;
	for row in lines.iter_mut().filter_map(|line| line.bar.as_mut()) {
		if let Some(bar) = row.bar.public() {
			row.bar = Arc::new(bar);
			changed = true;
		}
	}
	if changed {
		*grid = grid_code(&lines);
	}
}

/// `lines` packed, uncompressed.
fn grid_code<'a>(lines: impl IntoIterator<Item = &'a Line>) -> Vec<u8> {
	let mut w = Writer::default();
	pack::encode_lines(&mut w, lines);
	w.0
}

/// The most cells a snapshot's grid may have (about 100 MB of them). A few
/// bytes can describe a grid of any size; no real screen comes near this.
const MAX_GRID_CELLS: usize = 1 << 22;

/// `cols` and `rows` as a snapshot gives them, when a screen can be that
/// large.
pub(super) fn grid_size(cols: usize, rows: usize) -> Result<(usize, usize), Corrupt> {
	let side = 1..=usize::from(u16::MAX);
	if side.contains(&cols) && side.contains(&rows) && cols * rows <= MAX_GRID_CELLS {
		Ok((cols, rows))
	} else {
		Err(Corrupt)
	}
}

/// The `rows` lines of a packed grid, each fitted to `cols` cells, with the
/// exit statuses of their prompt bars.
fn grid_of(
	packed: &[u8],
	statuses: &[pb::BarStatus],
	rows: usize,
	cols: usize,
) -> Result<VecDeque<Line>, Corrupt> {
	let mut lines = pack::decode_untrusted(packed)?;
	if lines.len() != rows {
		return Err(Corrupt);
	}
	pack::set_bar_statuses(&mut lines, pack::status_pairs(statuses))?;
	for line in &mut lines {
		line.fit(cols);
	}
	Ok(lines.into())
}

/// `History.pages`' field number (`proto/term.proto`).
const PAGES: u32 = 3;

/// A scrollback snapshot ([`Screen::save_history`]) taken apart by
/// [`split_history`].
#[derive(Debug)]
pub struct HistoryParts<'a> {
	/// Each cold page, oldest first, as the snapshot holds it: the same
	/// bytes in every snapshot until the page changes (a resize rewraps it)
	/// or leaves the scrollback.
	pub pages: Vec<&'a [u8]>,
	/// Everything else: the width, the hot tail and the pages' landmarks.
	pub rest:  Vec<u8>,
}

/// `history` (a [`Screen::save_history`] snapshot) as its cold pages and the
/// rest.
///
/// For a store that keeps each page once however many snapshots hold it.
/// Bytes that are not a protobuf snapshot (a legacy one, a corrupt one) are
/// all rest.
#[must_use]
pub fn split_history(history: &[u8]) -> HistoryParts<'_> {
	let mut parts = HistoryParts { pages: Vec::new(), rest: Vec::new() };
	let mut buf = history;
	while !buf.is_empty() {
		let field = buf;
		let Some(page) = skip_field(&mut buf) else {
			return HistoryParts { pages: Vec::new(), rest: history.to_vec() };
		};
		let field = &field[..field.len() - buf.len()];
		if page {
			parts.pages.push(field);
		} else {
			parts.rest.extend_from_slice(field);
		}
	}
	parts
}

/// The snapshot [`split_history`] took apart into `rest` and `pages`.
/// Protobuf appends a repeated field's values in the order they come, so
/// the pages may follow the rest.
#[must_use]
pub fn join_history<'a>(rest: &[u8], pages: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
	let mut out = rest.to_vec();
	for page in pages {
		out.extend_from_slice(page);
	}
	out
}

/// Moves `buf` past its first field; whether that is a cold page. `None`
/// when it is not a protobuf field.
fn skip_field(buf: &mut &[u8]) -> Option<bool> {
	let (tag, wire) = decode_key(buf).ok()?;
	let len = match wire {
		WireType::Varint => {
			decode_varint(buf).ok()?;
			0
		},
		WireType::SixtyFourBit => 8,
		WireType::ThirtyTwoBit => 4,
		WireType::LengthDelimited => usize::try_from(decode_varint(buf).ok()?).ok()?,
		WireType::StartGroup | WireType::EndGroup => return None,
	};
	*buf = buf.get(len..)?;
	Some(tag == PAGES && wire == WireType::LengthDelimited)
}

/// A `usize` on the wire.
fn size_code(v: usize) -> u32 {
	u32::try_from(v).unwrap_or(u32::MAX)
}

/// A `usize` the wire carries.
fn size_of(v: u32) -> Result<usize, Corrupt> {
	usize::try_from(v).map_err(|_| Corrupt)
}

impl From<&Cursor> for pb::Cursor {
	fn from(c: &Cursor) -> Self {
		Self {
			row:          size_code(c.row),
			col:          size_code(c.col),
			pen:          Some(pb::Pen::from(&c.style.pen())),
			wrap_pending: c.wrap_pending,
		}
	}
}

/// The cursor `c` describes, inside a `rows`×`cols` grid.
fn cursor_of(c: pb::Cursor, rows: usize, cols: usize) -> Result<Cursor, Corrupt> {
	let row = size_of(c.row)?;
	let col = size_of(c.col)?;
	if row >= rows || col >= cols {
		return Err(Corrupt);
	}
	let pen = c.pen.map_or_else(|| Ok(Pen::default()), Pen::try_from)?;
	Ok(Cursor { row, col, style: Style::new(&pen), wrap_pending: c.wrap_pending })
}

impl From<&Saved> for pb::SavedCursor {
	fn from(s: &Saved) -> Self {
		Self {
			cursor:        Some(pb::Cursor::from(&s.cursor)),
			origin:        s.origin,
			autowrap:      s.autowrap,
			reverse_video: s.reverse_video,
			shape:         shape_code(s.shape),
			shape_set:     s.shape_set,
			blink:         s.blink,
			g0:            charset_code(s.charsets[0]),
			g1:            charset_code(s.charsets[1]),
			shift:         size_code(s.shift),
		}
	}
}

/// The saved cursor `s` describes, inside a `rows`×`cols` grid.
fn saved_of(s: pb::SavedCursor, rows: usize, cols: usize) -> Result<Saved, Corrupt> {
	Ok(Saved {
		cursor:        cursor_of(s.cursor.unwrap_or_default(), rows, cols)?,
		origin:        s.origin,
		autowrap:      s.autowrap,
		reverse_video: s.reverse_video,
		shape:         shape_of(s.shape)?,
		shape_set:     s.shape_set,
		blink:         s.blink,
		charsets:      [charset_of(s.g0)?, charset_of(s.g1)?],
		shift:         size_of(s.shift)?.min(1),
	})
}

impl From<&Pen> for pb::Pen {
	fn from(pen: &Pen) -> Self {
		Self {
			fg:              color_code(pen.fg),
			bg:              color_code(pen.bg),
			underline_color: color_code(pen.underline_color),
			attrs:           u32::from(pen.attrs.bits()),
			underline:       match pen.underline {
				Underline::None => pb::Underline::None,
				Underline::Straight => pb::Underline::Straight,
				Underline::Double => pb::Underline::Double,
				Underline::Curly => pb::Underline::Curly,
				Underline::Dotted => pb::Underline::Dotted,
				Underline::Dashed => pb::Underline::Dashed,
			} as i32,
		}
	}
}

impl TryFrom<pb::Pen> for Pen {
	type Error = Corrupt;

	fn try_from(pen: pb::Pen) -> Result<Self, Corrupt> {
		Ok(Self {
			fg:              color_of(pen.fg)?,
			bg:              color_of(pen.bg)?,
			underline_color: color_of(pen.underline_color)?,
			attrs:           Attrs::from_bits(u8::try_from(pen.attrs).map_err(|_| Corrupt)?),
			underline:       match pb::Underline::try_from(pen.underline).map_err(|_| Corrupt)? {
				pb::Underline::None => Underline::None,
				pb::Underline::Straight => Underline::Straight,
				pb::Underline::Double => Underline::Double,
				pb::Underline::Curly => Underline::Curly,
				pb::Underline::Dotted => Underline::Dotted,
				pb::Underline::Dashed => Underline::Dashed,
			},
		})
	}
}

/// `colors` on the wire: no message when the program set neither.
fn cursor_colors_code(colors: CursorColors) -> Option<pb::CursorColors> {
	let code = |color| match color {
		ProgramColor::NotSet => None,
		ProgramColor::Special => Some(pb::CursorColor { rgb: None }),
		ProgramColor::Rgb(rgb) => Some(pb::CursorColor { rgb: Some(rgb_code(rgb)) }),
	};
	(colors != CursorColors::default())
		.then(|| pb::CursorColors { fill: code(colors.fill), text: code(colors.text) })
}

/// The colors [`cursor_colors_code`] wrote.
fn cursor_colors_of(colors: Option<pb::CursorColors>) -> CursorColors {
	let of = |color: Option<pb::CursorColor>| match color {
		None => ProgramColor::NotSet,
		Some(pb::CursorColor { rgb: None }) => ProgramColor::Special,
		Some(pb::CursorColor { rgb: Some(rgb) }) => ProgramColor::Rgb(rgb_of(rgb)),
	};
	colors.map_or_default(|colors| CursorColors { fill: of(colors.fill), text: of(colors.text) })
}

/// `rgb` on the wire: `0x00RRGGBB`.
const fn rgb_code(Rgb8([r, g, b]): Rgb8) -> u32 {
	u32::from_be_bytes([0, r, g, b])
}

/// The color [`rgb_code`] wrote.
const fn rgb_of(rgb: u32) -> Rgb8 {
	let [_, r, g, b] = rgb.to_be_bytes();
	Rgb8([r, g, b])
}

/// `color` on the wire: no message for the default.
fn color_code(color: Color) -> Option<pb::Color> {
	let kind = match color {
		Color::Default => return None,
		Color::Indexed(i) => pb::color::Kind::Indexed(u32::from(i)),
		Color::Rgb(rgb) => pb::color::Kind::Rgb(rgb_code(rgb)),
	};
	Some(pb::Color { kind: Some(kind) })
}

/// The color `color` names; none, or none of its kinds, is the default.
fn color_of(color: Option<pb::Color>) -> Result<Color, Corrupt> {
	Ok(match color.and_then(|c| c.kind) {
		None => Color::Default,
		Some(pb::color::Kind::Indexed(i)) => Color::Indexed(u8::try_from(i).map_err(|_| Corrupt)?),
		Some(pb::color::Kind::Rgb(rgb)) => Color::Rgb(rgb_of(rgb)),
	})
}

impl From<&Modes> for pb::Modes {
	fn from(m: &Modes) -> Self {
		Self {
			app_cursor:        m.app_cursor,
			show_cursor:       m.show_cursor,
			bracketed_paste:   m.bracketed_paste,
			autowrap:          m.autowrap,
			origin:            m.origin,
			insert:            m.insert,
			newline:           m.newline,
			reverse_video:     m.reverse_video,
			auto_repeat:       m.auto_repeat,
			columns_132:       m.columns_132,
			cursor_blink:      m.cursor_blink,
			mouse_tracking:    match m.mouse_tracking {
				MouseTracking::Off => pb::MouseTracking::Off,
				MouseTracking::Normal => pb::MouseTracking::Normal,
				MouseTracking::Button => pb::MouseTracking::Button,
				MouseTracking::Any => pb::MouseTracking::Any,
			} as i32,
			mouse_encoding:    match m.mouse_encoding {
				MouseEncoding::Legacy => pb::MouseEncoding::Legacy,
				MouseEncoding::Utf8 => pb::MouseEncoding::Utf8,
				MouseEncoding::Sgr => pb::MouseEncoding::Sgr,
				MouseEncoding::Urxvt => pb::MouseEncoding::Urxvt,
				MouseEncoding::SgrPixel => pb::MouseEncoding::SgrPixel,
			} as i32,
			focus_events:      m.focus_events,
			synchronized:      m.synchronized,
			color_scheme:      m.color_scheme,
			visibility:        m.visibility,
			inband_resize:     m.inband_resize,
			paste_events:      m.paste_events,
			termios_signals:   m.termios_signals,
			decsace:           m.decsace,
			modify_other_keys: u32::from(m.modify_other_keys),
			win32_input:       m.win32_input,
		}
	}
}

impl TryFrom<pb::Modes> for Modes {
	type Error = Corrupt;

	fn try_from(m: pb::Modes) -> Result<Self, Corrupt> {
		Ok(Self {
			app_cursor:        m.app_cursor,
			show_cursor:       m.show_cursor,
			bracketed_paste:   m.bracketed_paste,
			autowrap:          m.autowrap,
			origin:            m.origin,
			insert:            m.insert,
			newline:           m.newline,
			reverse_video:     m.reverse_video,
			auto_repeat:       m.auto_repeat,
			columns_132:       m.columns_132,
			cursor_blink:      m.cursor_blink,
			mouse_tracking:    match pb::MouseTracking::try_from(m.mouse_tracking)
				.map_err(|_| Corrupt)?
			{
				pb::MouseTracking::Off => MouseTracking::Off,
				pb::MouseTracking::Normal => MouseTracking::Normal,
				pb::MouseTracking::Button => MouseTracking::Button,
				pb::MouseTracking::Any => MouseTracking::Any,
			},
			mouse_encoding:    match pb::MouseEncoding::try_from(m.mouse_encoding)
				.map_err(|_| Corrupt)?
			{
				pb::MouseEncoding::Legacy => MouseEncoding::Legacy,
				pb::MouseEncoding::Utf8 => MouseEncoding::Utf8,
				pb::MouseEncoding::Sgr => MouseEncoding::Sgr,
				pb::MouseEncoding::Urxvt => MouseEncoding::Urxvt,
				pb::MouseEncoding::SgrPixel => MouseEncoding::SgrPixel,
			},
			focus_events:      m.focus_events,
			synchronized:      m.synchronized,
			color_scheme:      m.color_scheme,
			visibility:        m.visibility,
			inband_resize:     m.inband_resize,
			paste_events:      m.paste_events,
			termios_signals:   m.termios_signals,
			decsace:           m.decsace,
			modify_other_keys: u8::try_from(m.modify_other_keys.min(2)).unwrap_or(0),
			win32_input:       m.win32_input,
			local_navigation:  false,
		})
	}
}

/// A keyboard flag stack from its wire bytes (exactly
/// [`KeyFlagStack::DEPTH`] of them).
fn key_flags_of(bytes: &[u8]) -> Result<KeyFlagStack, Corrupt> {
	let entries = bytes.try_into().map_err(|_| Corrupt)?;
	Ok(KeyFlagStack::from_entries(entries))
}

/// `shape` on the wire.
const fn shape_code(shape: CursorShape) -> i32 {
	(match shape {
		CursorShape::Block => pb::CursorShape::Block,
		CursorShape::Underline => pb::CursorShape::Underline,
		CursorShape::Beam => pb::CursorShape::Beam,
	}) as i32
}

/// The cursor shape wire value `v` names.
fn shape_of(v: i32) -> Result<CursorShape, Corrupt> {
	Ok(match pb::CursorShape::try_from(v).map_err(|_| Corrupt)? {
		pb::CursorShape::Block => CursorShape::Block,
		pb::CursorShape::Underline => CursorShape::Underline,
		pb::CursorShape::Beam => CursorShape::Beam,
	})
}

/// `state` on the wire.
const fn progress_code(state: ProgressState) -> i32 {
	(match state {
		ProgressState::Unset => pb::ProgressState::Unset,
		ProgressState::Set => pb::ProgressState::Set,
		ProgressState::Error => pb::ProgressState::Error,
		ProgressState::Indeterminate => pb::ProgressState::Indeterminate,
		ProgressState::Paused => pb::ProgressState::Paused,
	}) as i32
}

/// The progress state wire value `v` names.
fn progress_of(v: i32) -> Result<ProgressState, Corrupt> {
	Ok(match pb::ProgressState::try_from(v).map_err(|_| Corrupt)? {
		pb::ProgressState::Unset => ProgressState::Unset,
		pb::ProgressState::Set => ProgressState::Set,
		pb::ProgressState::Error => ProgressState::Error,
		pb::ProgressState::Indeterminate => ProgressState::Indeterminate,
		pb::ProgressState::Paused => ProgressState::Paused,
	})
}

/// `set` on the wire.
const fn charset_code(set: Charset) -> i32 {
	(match set {
		Charset::Ascii => pb::Charset::Ascii,
		Charset::LineDrawing => pb::Charset::LineDrawing,
		Charset::Cp437 => pb::Charset::Cp437,
		Charset::Vax42 => pb::Charset::Vax42,
		Charset::Uk => pb::Charset::Uk,
	}) as i32
}

/// The character set wire value `v` names.
fn charset_of(v: i32) -> Result<Charset, Corrupt> {
	Ok(match pb::Charset::try_from(v).map_err(|_| Corrupt)? {
		pb::Charset::Ascii => Charset::Ascii,
		pb::Charset::LineDrawing => Charset::LineDrawing,
		pb::Charset::Cp437 => Charset::Cp437,
		pb::Charset::Vax42 => Charset::Vax42,
		pb::Charset::Uk => Charset::Uk,
	})
}

#[cfg(test)]
mod tests {
	use prost::encoding::{WireType, encode_key, encode_varint};

	use super::*;

	/// What a viewer sees of `s`: every visible row's runs, the cursor, the
	/// modes a program set and the whole scrollback's text.
	fn seen(s: &Screen) -> impl PartialEq + std::fmt::Debug {
		let rows: Vec<_> = (0..s.rows()).map(|r| s.runs(r)).collect();
		(
			rows,
			s.cursor(),
			(s.app_cursor(), s.bracketed_paste(), s.alt_screen(), s.mouse_reporting()),
			(s.title().to_owned(), s.cwd().map(std::path::Path::to_path_buf)),
			(s.history_len(), s.scrollback_text()),
		)
	}

	/// A screen with a long scrollback, a style-heavy region, links, wide
	/// text and a full-screen program's modes.
	fn busy() -> Screen {
		let mut s = Screen::new(80, 24);
		for i in 0..2000 {
			s.feed(
				format!(
					"\x1b[38;5;{}mline {i} \x1b[1;4:3;48;2;{};40;90mstyled\x1b[m plain text\r\n",
					i % 256,
					i % 256
				)
				.as_bytes(),
			);
		}
		s.feed("\x1b]2;btop\x07\x1b]7;file://host/tmp/work\x07\x1b]8;;https://stencil.so\x1b\\link\x1b]8;;\x1b\\ 漢字 e\u{301}".as_bytes());
		for row in 0..8 {
			s.feed(format!("\x1b[{};1H", row + 3).as_bytes());
			for col in 0..40 {
				s.feed(format!("\x1b[{};{}m█", 30 + (row + col) % 8, 40 + col % 8).as_bytes());
			}
		}
		s.feed(
			b"\x1b[m\x1b[?1h\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[5;20r\x1b[>1u\x1b[6 q\x1b[12;7H",
		);
		s
	}

	/// `s` saved and restored, scrollback included.
	fn round_trip(s: &Screen) -> Screen {
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		copy
	}

	#[test]
	fn a_snapshot_round_trips_scrollback_modes_and_styles() {
		let s = busy();
		let copy = round_trip(&s);
		assert_eq!(seen(&copy), seen(&s));
		assert_eq!(copy.vt.key_flags[0].current(), 1);
		assert_eq!((copy.vt.top, copy.vt.bottom), (4, 19));
		assert_eq!(copy.vt.links.keys().collect::<Vec<_>>(), s.vt.links.keys().collect::<Vec<_>>());
		assert!(
			copy
				.grid
				.iter()
				.flat_map(|l| l.cells())
				.any(|c| copy.hyperlink(c.link()) == Some("https://stencil.so"))
		);
		assert_eq!(copy.save(), s.save());
	}

	/// A window attaching after omp drew its terminal interface must not hold
	/// typing for a surface that never comes.
	#[test]
	fn a_snapshot_keeps_that_the_running_command_draws_in_the_cells() {
		let mut s = Screen::new(80, 24);
		s.feed(b"\x1b]133;C\x07\x1b[?2026hframe\x1b[?2026l");
		assert!(round_trip(&s).command_drew());
	}

	/// An outline still says whose session is open, what it reports and when
	/// it ends, however it was made, and never takes documents, images or
	/// scrollback in again.
	/// A live mirror taken between two chunks of a frame gets the first with
	/// its screen, so the frame applies once the rest reaches it as output.
	#[test]
	fn a_live_snapshot_carries_a_half_received_frame() {
		let config = Config { surfaces: true, ..Config::default() };
		let mut host = Screen::with_config(80, 24, config.clone());
		host.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[]}\x1b\\");
		host.feed(b"\x1b_tsp;o;{\"id\":\"s1\"}\x1b\\");
		host.feed(b"\x1b_tsp;f;c=k;m=1;{\"sf\":\"s1\",\"s\":1,\"ops\":[[\"add\",\"m\",\x1b\\");
		let rest: &[u8] =
			b"\x1b_tsp;f;c=k;\"s1\",null,{\"id\":\"m\",\"k\":\"text\",\"p\":{\"text\":\"whole\"}}]]}\x1b\\";
		let drawn = |s: &Screen| {
			s.surfaces()
				.live()
				.is_some_and(|live| live.doc().get("m").is_some())
		};
		let mut mirror = Screen::restore(&host.save_live(), config.clone()).unwrap();
		let mut stored = Screen::restore(&host.save(), config.clone()).unwrap();
		let mut outline = Screen::restore_outline(&host.save_live(), config.clone()).unwrap();
		for s in [&mut host, &mut mirror, &mut stored, &mut outline] {
			assert!(!drawn(s));
			s.feed(rest);
		}
		assert!(drawn(&host) && drawn(&mirror));
		assert!(!drawn(&stored), "a copy that gets no more output holds no half");
		assert!(!drawn(&outline));

		// What an outline knows of its surfaces survives the cut too, also as
		// a whole screen becomes one: here the session's end.
		host.feed(b"\x1b_tsp;x;c=k;m=1;{\"id\":\x1b\\");
		let mut cut = Screen::restore(&host.save_live(), config.clone()).unwrap();
		cut.outline();
		let mut restored = Screen::restore_outline(&host.save_live(), config).unwrap();
		for s in [&mut cut, &mut restored] {
			assert!(s.surfaces().live().is_some());
			s.feed(b"\x1b_tsp;x;c=k;\"s1\"}\x1b\\");
			assert!(s.surfaces().live().is_none());
		}
	}

	/// Neither a large frame that reaches an outline nor one put off as the
	/// screen became it is prepared for it.
	#[cfg(native)]
	#[test]
	fn an_outline_puts_no_frame_off_for_a_worker() {
		let config = Config { surfaces: true, ..Config::default() };
		let mut s = Screen::with_config(80, 24, config);
		s.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[]}\x1b\\");
		s.feed(b"\x1b_tsp;o;{\"id\":\"s1\"}\x1b\\");
		let text = "transcript ".repeat(1024);
		let frame = format!(
			"\x1b_tsp;f;{{\"sf\":\"s1\",\"s\":1,\"ops\":[[\"add\",\"m\",\"s1\",null,{{\"id\":\"m\",\"\
			 k\":\"text\",\"p\":{{\"text\":\"{text}\"}}}}]]}}\x1b\\"
		);
		s.feed_yielding(frame.as_bytes());
		assert!(s.has_deferred_surface());
		let before = s.surface_generation();
		s.outline();
		assert!(!s.has_deferred_surface());
		assert_ne!(s.surface_generation(), before, "one on a worker is of the screen it was");
		s.feed_yielding(frame.as_bytes());
		assert!(!s.has_deferred_surface());
	}

	#[test]
	fn an_outline_follows_its_program_without_what_drawing_it_takes() {
		let config = Config { surfaces: true, scrollback_lines: 1000, ..Config::default() };
		let mut host = Screen::with_config(80, 4, config.clone());
		host.set_cell_size(crate::CellSize::new(10, 20));
		host.feed(b"\x1b_Ga=T,f=24,i=7,s=1,v=1,q=2;QUJD\x1b\\\r\n");
		host.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[]}\x1b\\");
		host.feed(b"\x1b_tsp;o;{\"id\":\"s:1\",\"role\":\"omp.session\",\"closable\":true}\x1b\\");
		let frame = |s: u32| {
			let text = "transcript ".repeat(8192);
			let frame = serde_json::json!({"sf": "s:1", "s": s, "ops": [
				["add", format!("m{s}"), "s:1", null, {"id": format!("m{s}"), "k": "text", "p": {"text": text}}],
			]});
			format!("\x1b_tsp;f;{frame}\x1b\\")
		};
		host.feed(frame(1).as_bytes());
		// Stops inside a title, which only the output after it ends.
		host.feed(b"\x1b]2;wor");
		let bytes = host.save_live();
		let mut cut = Screen::restore(&bytes, config.clone()).unwrap();
		assert!(cut.surfaces().weight() > 8192 && !cut.layers().is_empty());
		cut.outline();
		let restored = Screen::restore_outline(&bytes, config).unwrap();
		for mut s in [Box::new(cut), Box::new(restored)] {
			assert!(s.is_outline());
			s.feed(b"king\x07");
			assert_eq!(s.title(), "working");
			let bare = s.surfaces().weight();
			assert!(bare < 1024, "{bare}");
			s.feed(frame(2).as_bytes());
			s.feed(b"\x1b_Ga=T,f=24,i=8,s=1,v=1,q=2;QUJD\x1b\\");
			s.set_scrollback_lines(1000);
			s.feed(&b"line\r\n".repeat(500));
			s.restore_history(&host.save_history()).unwrap();
			assert_eq!(s.surfaces().weight(), bare);
			assert!(s.layers().is_empty());
			assert!(s.history_len() <= 4);
			// Its anchor is long gone; the session is not.
			assert!(s.surfaces().live().is_some_and(crate::Surface::chat));
			assert_eq!(s.surfaces().app(), Some("omp"));
			assert!(s.surfaces().closable());
			s.feed(b"\x1b]7501;state=blocked:kind=question:app=omp:msg=T2s/\x07");
			assert_eq!(s.status().current().and_then(|r| r.msg.as_deref()), Some("Ok?"));
			s.feed(b"\x1b_tsp;x;{\"id\":\"s:1\"}\x1b\\");
			assert!(s.surfaces().live().is_none());
		}
	}

	#[test]
	fn live_snapshot_preserves_mid_sequence_parser_and_graphics() {
		let mut host = Screen::with_config(20, 4, Config::default());
		host.set_cell_size(crate::CellSize::new(10, 20));
		// Upload and place a 10x20 RGB image on the main screen.
		let rgb = vec![0x40u8; 10 * 20 * 3];
		let b64 =
			stencil_encoding::base64::Engine::encode(&*stencil_encoding::base64::STANDARD, &rgb);
		let cmd = format!("\x1b_Ga=T,f=24,i=7,s=10,v=20,q=2;{b64}\x1b\\");
		host.feed(cmd.as_bytes());
		assert_eq!(host.layers().len(), 1);
		// Stop mid-CSI (bold + red fg) AND verify restored mirror parses the rest
		// identically.
		host.feed(b"\x1b[1;31");
		let snap_csi = host.save_live();
		let mut mirror_csi = Screen::restore(&snap_csi, Config::default()).expect("restores");
		assert_eq!(mirror_csi.layers().len(), 1);
		assert_eq!(mirror_csi.layers()[0].image_id, host.layers()[0].image_id);
		host.feed(b"mOK");
		mirror_csi.feed(b"mOK");
		assert_eq!(seen(&mirror_csi), seen(&host));
		assert_eq!(mirror_csi.save(), host.save());

		// Also verify mid-UTF-8 continuity ('€' = E2 82 AC).
		host.feed(&[0xe2, 0x82]);
		let snap_utf8 = host.save_live();
		let mut mirror_utf8 = Screen::restore(&snap_utf8, Config::default()).expect("restores");
		host.feed(&[0xac]);
		mirror_utf8.feed(&[0xac]);
		assert_eq!(seen(&mirror_utf8), seen(&host));
		assert!(mirror_utf8.scrollback_text().contains('€'), "{:?}", mirror_utf8.scrollback_text());
	}

	#[test]
	fn a_snapshot_keeps_the_main_screen_under_a_full_screen_program() {
		let mut s = Screen::new(10, 3);
		s.feed(b"shell$ ls\r\nfile\r\n\x1b[?1049h\x1b[2;3Hvim\x1b[?25l");
		let mut copy = round_trip(&s);
		assert_eq!(seen(&copy), seen(&s));
		s.feed(b"\x1b[?1049l");
		copy.feed(b"\x1b[?1049l");
		assert_eq!(seen(&copy), seen(&s));
	}

	/// A window attaching to a pane whose program colored the cursor draws it
	/// so, mid-update in the colors the update began on.
	#[test]
	fn a_snapshot_keeps_the_cursors_colors() {
		let mut s = Screen::new(10, 2);
		s.feed(b"\x1b]12;#ff0000\x07\x1b[?2026h\x1b]21;cursor=;cursor_text=#010203\x07");
		let copy = round_trip(&s);
		let red = ProgramColor::Rgb(Rgb8::new(0xff, 0, 0));
		assert_eq!(copy.shown().cursor_colors(), CursorColors {
			fill: red,
			text: ProgramColor::NotSet,
		});
		assert_eq!(copy.palette().cursor_colors(), CursorColors {
			fill: ProgramColor::Special,
			text: ProgramColor::Rgb(Rgb8::new(1, 2, 3)),
		});
	}

	#[test]
	fn a_held_frame_without_its_buffer_is_read_as_the_active_screens() {
		for (enter, first) in [("", "r2"), ("\x1b[?1049h", "r0")] {
			let mut s = Screen::new(10, 4);
			s.feed(format!("{enter}r0\r\nr1\r\nr2\r\nr3\x1b[?2026h").as_bytes());
			let mut message = pb::Screen::from(&s);
			message.held.as_mut().expect("an update holds").alt_screen = None;
			let mut copy = Screen::from_message(message, Config::default()).expect("restores");
			copy.resize(10, 2);
			assert_eq!(copy.shown().runs(0)[0].text, first);
		}
	}

	#[test]
	fn a_snapshot_keeps_the_programs_progress_until_its_command_ends() {
		let mut s = Screen::new(20, 4);
		s.feed(b"\x1b]133;A\x07$ \x1b]133;C;cmdline=omp\x07\x1b]9;4;1;40\x07");
		let mut copy = round_trip(&s);
		assert_eq!(copy.progress(), Some((ProgressState::Set, 40)));
		// A pause without a percent keeps the restored one, as it would have
		// kept the live one.
		copy.feed(b"\x1b]9;4;4\x07");
		assert_eq!(copy.progress(), Some((ProgressState::Paused, 40)));
		// The program died mid-work: its shell's end mark clears the report.
		s.feed(b"\x1b]133;D;1\x07");
		assert_eq!(s.progress(), None);
		assert_eq!(round_trip(&s).progress(), None);
		let mut message = pb::Screen::from(&s);
		message.progress_percent = 101;
		assert_eq!(Screen::from_message(message, Config::default()).err(), Some(Corrupt));
	}

	#[test]
	fn a_small_snapshot_cannot_ask_for_a_huge_grid() {
		let blank_lines = |cols: u32, rows: u32| pb::Screen {
			cols,
			rows,
			grid: [0, 0].repeat(rows as usize), // no flags, no cells
			..pb::Screen::from(&Screen::new(20, 4))
		};
		let wide = Screen::from_message(blank_lines(1024, 512), Config::default()).expect("restores");
		assert_eq!((wide.cols(), wide.rows()), (1024, 512));
		assert_eq!(wide.grid.iter().map(|line| line.cells().len()).max(), Some(1024));
		let huge = blank_lines(4096, 4096);
		assert_eq!(Screen::from_message(huge, Config::default()).err(), Some(Corrupt));
	}

	#[test]
	fn a_small_legacy_snapshot_cannot_ask_for_a_huge_grid() {
		let blank_lines = |cols| {
			let mut bytes = snapshot_legacy::SCREEN_MAGIC.to_vec();
			// Columns, rows, then the packed line count.
			for size in [cols, 512, 512] {
				encode_varint(size, &mut bytes);
			}
			// Two zero bytes per blank line, then the 50-byte TSS5 tail
			// with no stash, cursor at home, empty strings and no surfaces.
			bytes.resize(bytes.len() + 2 * 512 + 50, 0);
			bytes
		};
		let small = Screen::restore(&blank_lines(20), Config::default()).expect("restores");
		assert_eq!((small.cols(), small.rows()), (20, 512));
		assert_eq!(Screen::restore(&blank_lines(8193), Config::default()).err(), Some(Corrupt));
	}

	#[test]
	fn a_snapshot_keeps_the_programs_status_records() {
		let mut s = Screen::new(20, 4);
		s.feed(
			b"\x1b]7501;state=done:app=omp:msg=VHVybiBkb25l\x1b\\\x1b]7501;state=working:id=sub\x07",
		);
		let mut copy = round_trip(&s);
		assert_eq!(copy.status(), s.status());
		// Restored, the program still speaks for itself: its progress does
		// not stand in.
		copy.feed(b"\x1b]9;4;3\x07");
		assert_eq!(copy.status(), s.status());
		// Progress standing in survives too, and still goes when it clears.
		let mut s = Screen::new(20, 4);
		s.feed(b"\x1b]9;4;1;40\x07");
		let mut copy = round_trip(&s);
		assert_eq!(copy.status(), s.status());
		copy.feed(b"\x1b]9;4;0\x07");
		assert!(copy.status().is_empty());
		// So does a command having started since an outcome.
		let mut s = Screen::new(20, 4);
		s.feed(b"\x1b]7501;state=error:id=a\x07\x1b]133;A\x07\x1b]133;C;cmdline=omp\x07");
		let mut copy = round_trip(&s);
		assert_eq!(copy.status(), s.status());
		for screen in [&mut s, &mut copy] {
			screen.feed(b"\x1b]7501;state=working\x07");
			assert!(screen.status().get("a").is_none());
		}
		assert_eq!(copy.status(), s.status());
	}

	#[test]
	fn a_snapshot_keeps_user_variables_but_a_public_copy_drops_them() {
		let mut s = Screen::new(20, 4);
		s.feed(b"\x1b]1337;SetUserVar=greeting=aGVsbG8=\x07");
		assert_eq!(round_trip(&s).user_vars(), &[("greeting".to_owned(), "hello".to_owned())][..]);
		let public = Screen::restore(&s.save_public(), Config::default()).expect("restores");
		assert!(public.user_vars().is_empty());
	}

	#[test]
	fn restored_history_goes_above_what_arrived_since_at_the_new_width() {
		let mut s = Screen::new(8, 2);
		for i in 0..300 {
			s.feed(format!("line {i}\r\n").as_bytes());
		}
		let history = s.save_history();
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy.feed(b"next\r\nmore\r\n");
		s.feed(b"next\r\nmore\r\n");
		copy.restore_history(&history).expect("restores history");
		assert_eq!(copy.scrollback_text(), s.scrollback_text());
		let mut wide = Screen::new(12, 2);
		wide.restore_history(&history).expect("restores history");
		assert!(wide.scrollback_text().starts_with("line 0\nline 1\n"));
	}

	#[test]
	fn a_history_within_a_cap_fits_it_and_keeps_the_newest_lines() {
		let s = busy();
		let whole = s.save_history();
		let max = whole.len() / 2;
		let part = s.save_history_within(max);
		assert!(part.len() <= max, "{} > {max}", part.len());
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy.restore_history(&part).expect("restores history");
		let kept = copy.history_len();
		assert!(kept > 128 && kept < s.history_len());
		assert!(s.scrollback_text().ends_with(&copy.scrollback_text()));
	}

	#[test]
	fn history_pages_tile_the_scrollback_while_output_scrolls_and_the_limit_trims() {
		let feed = |s: &mut Screen, lines: std::ops::Range<u64>| {
			for i in lines {
				s.feed(format!("line {i} {:x}\r\n", i * 2_654_435_761 % 1_000_003).as_bytes());
			}
		};
		let mut s =
			Screen::with_config(40, 4, Config { scrollback_lines: 1600, ..Config::default() });
		feed(&mut s, 0..1500);
		let newest = s.lines_pushed();
		assert_eq!(s.save_history_page(newest + 10, 1 << 10), s.save_history_page(newest, 1 << 10));
		let mut pages = Vec::new();
		let mut before = newest;
		let mut next = 1500;
		loop {
			let (bytes, top, more) = s.save_history_page(before, 4 << 10);
			// Over the cap only for the recent lines, which go whole.
			assert!(bytes.len() <= 4 << 10 || before - top <= 256, "{} bytes", bytes.len());
			pages.push(bytes);
			if !more {
				break;
			}
			assert!(top < before, "a page moves up");
			before = top;
			// Output scrolls lines in meanwhile, the limit dropping old ones.
			feed(&mut s, next..next + 300);
			next += 300;
		}
		let oldest = s.lines_pushed() - s.history_len() as u64;
		assert!(oldest > 0, "the limit trimmed");
		let mut mirror = Screen::new(40, 4);
		for page in &pages {
			mirror.restore_history(page).expect("restores");
		}
		let numbers: Vec<u64> = mirror
			.scrollback_text()
			.lines()
			// The mirror's own grid is blank.
			.filter(|line| !line.is_empty())
			.map(|line| {
				line
					.split(' ')
					.nth(1)
					.and_then(|n| n.parse().ok())
					.expect("a line")
			})
			.collect();
		// Every line once, in order, up to the newest when paging began.
		let first = *numbers.first().expect("lines");
		assert_eq!(numbers, (first..newest).collect::<Vec<_>>());
		// Nothing older than the oldest kept line: an empty last page.
		let (bytes, top, more) = s.save_history_page(oldest, 1 << 20);
		let mut empty = Screen::new(40, 4);
		empty.restore_history(&bytes).expect("restores");
		assert_eq!((empty.history_len(), top, more), (0, oldest, false));
	}

	#[test]
	fn a_split_history_keeps_its_pages_in_the_next_snapshot_and_joins_back_whole() {
		let feed = |s: &mut Screen, lines: std::ops::Range<u64>| {
			for i in lines {
				// Varied text, so pages do not deflate to the same bytes.
				s.feed(format!("line {i} {:x}\r\n", i * 2_654_435_761 % 1_000_003).as_bytes());
			}
		};
		let mut s = Screen::new(40, 4);
		feed(&mut s, 0..1000);
		let before = s.save_history();
		feed(&mut s, 1000..1300);
		let after = s.save_history();
		let (old, new) = (split_history(&before), split_history(&after));
		assert!(old.pages.len() > 4, "{} pages", old.pages.len());
		// The pages already there come again unchanged, the new ones after.
		assert!(new.pages.len() > old.pages.len());
		assert!(new.pages.starts_with(&old.pages));
		let mut whole = Screen::new(40, 4);
		whole.restore_history(&after).expect("restores");
		let mut joined = Screen::new(40, 4);
		joined
			.restore_history(&join_history(&new.rest, new.pages.iter().copied()))
			.expect("restores");
		assert_eq!(joined.scrollback_text(), whole.scrollback_text());
		// Bytes that are no protobuf snapshot come back as they were.
		for bytes in [&b"TSH3\x01\x02"[..], b"", &after[..after.len() - 1]] {
			let parts = split_history(bytes);
			assert!(parts.pages.is_empty());
			assert_eq!(join_history(&parts.rest, parts.pages), bytes);
		}
	}

	#[test]
	fn corrupt_snapshots_are_refused() {
		let s = busy();
		let bytes = s.save();
		assert!(Screen::restore(&bytes[..bytes.len() - 1], Config::default()).is_err());
		assert!(Screen::restore(b"nope", Config::default()).is_err());
		assert!(Screen::restore(b"TSS5", Config::default()).is_err());
		let mut copy = Screen::new(80, 24);
		assert!(copy.restore_history(&bytes).is_err());
		assert_eq!(copy.history_len(), 0);
		copy.feed(b"existing\r\nstate");
		let screen_before = copy.save();
		let history_before = copy.save_history();
		let mut history = s.save_history();
		let truncated = &history[..history.len() - 1];
		assert!(copy.restore_history(truncated).is_err());
		assert_eq!(copy.save(), screen_before);
		assert_eq!(copy.save_history(), history_before);
		history.push(0);
		assert!(copy.restore_history(&history).is_err());
		assert_eq!(copy.save(), screen_before);
		assert_eq!(copy.save_history(), history_before);
		assert!(!copy.scroll.blocks, "invalid history must not change block handling");
	}

	/// Scrolling skips looking for OSC 66 blocks only while none can exist:
	/// a restored screen keeps that from its writer, so a pane reattached
	/// after a relaunch keeps its fast paths, and a writer predating the
	/// field counts as having blocks.
	#[test]
	fn restoring_keeps_whether_blocks_may_exist() {
		let mut plain = Screen::new(20, 3);
		plain.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
		assert!(!round_trip(&plain).scroll.blocks);

		let mut sized = Screen::new(20, 3);
		sized.feed(b"\x1b]66;s=2;hi\x07\r\n\r\n\r\n\r\nend");
		assert!(round_trip(&sized).scroll.blocks);
		let mut screen_only = Screen::restore(&sized.save(), Config::default()).expect("restores");
		assert!(screen_only.scroll.blocks);
		screen_only
			.restore_history(&plain.save_history())
			.expect("restores history");
		assert!(screen_only.scroll.blocks, "history without blocks must not clear the screen's");

		let mut old_screen = pb::Screen::from(&plain);
		old_screen.blocks = None;
		assert!(
			Screen::from_message(old_screen, Config::default())
				.expect("restores")
				.scroll
				.blocks
		);
		let mut old_history = pb::History::decode(&*plain.save_history()).expect("decodes");
		old_history.blocks = None;
		let mut copy = Screen::restore(&plain.save(), Config::default()).expect("restores");
		copy
			.restore_history(&old_history.encode_to_vec())
			.expect("restores history");
		assert!(copy.scroll.blocks);
	}

	#[test]
	fn a_cursor_outside_the_grid_or_an_inverted_region_is_corrupt() {
		let s = busy();
		let message = pb::Screen::from(&s);
		assert!(Screen::from_message(message.clone(), Config::default()).is_ok());
		let mut outside = message.clone();
		outside.cursor = Some(pb::Cursor { row: 24, col: 0, ..Default::default() });
		assert_eq!(Screen::from_message(outside, Config::default()).err(), Some(Corrupt));
		let mut inverted = message.clone();
		(inverted.top, inverted.bottom) = (19, 4);
		assert_eq!(Screen::from_message(inverted, Config::default()).err(), Some(Corrupt));
		let mut tab = message;
		tab.tabs.push(80);
		assert_eq!(Screen::from_message(tab, Config::default()).err(), Some(Corrupt));
	}

	#[test]
	fn fields_a_newer_build_adds_are_skipped() {
		let s = busy();
		let mut bytes = s.save();
		encode_key(1000, WireType::Varint, &mut bytes);
		encode_varint(42, &mut bytes);
		let copy = Screen::restore(&bytes, Config::default()).expect("restores");
		assert_eq!(copy.save(), s.save());
		let mut history = s.save_history();
		encode_key(1000, WireType::LengthDelimited, &mut history);
		encode_varint(3, &mut history);
		history.extend_from_slice(b"new");
		let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
		copy.restore_history(&history).expect("restores history");
		assert_eq!(copy.scrollback_text(), s.scrollback_text());
	}
}
