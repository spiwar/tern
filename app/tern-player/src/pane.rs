//! One Tern pane replayed from recorded output: a mirror [`Terminal`] fed
//! the recording's bytes, the [`Grid`] drawing it and the [`View`]s of its
//! TSP surfaces mounted into the grid's hosts — a compact port of Tern's
//! per-frame pane glue (`app/tern/src/view/surface.rs`: `Views::sync`,
//! `plan`/`finish`, `tick`) without what only a live program, a window's
//! settings or input need (acks, events, thumbnails, the IME, menus).
//!
//! The frame runs as Tern's does: the writes ([`Pane::sync`]: the views
//! diffed with their documents, then the grid drawn), app logic
//! ([`Pane::tick`]), then once the frame is laid out the fits
//! ([`Pane::fit`]: the grid measures its cell, draws again while the views'
//! fits move what it lays out).

use std::{cell::RefCell, rc::Rc};

use stencil_math::{Size, Vec2};
use stencil_term::{
	CellSize, Config, Inbox, Link, RevealAt, Screen, SurfaceClock, SurfaceId, SurfaceMode, Terminal,
	surface::EpochId,
};
use stencil_termview::{Align, Cover, Grid, GridHandle, Options, Target, TermSource};
use stencil_ui::{Document, ItemsRevision, NodeId, Tag, css::Length, text::LineHeight};
use tern_surface::{
	Chat, ChatWidth, Env, Hosts, Intro, MessageTimes, Output, Place, Tags, View, view::TAB_WIDTH,
};
/// Tern's default terminal and interface font size (px).
const FONT: u16 = 13;
/// Tern's default padding around the cells (px).
const PADDING: f32 = 10.0;
/// The cell (CSS px) assumed until the grid measured its own: Ioskeley
/// Mono Term's advance (0.6 em) and row at [`FONT`].
const CELL: Size = Size::new(7.8, 17.0);
/// Most grid draws and view fits one frame's fit spends settling
/// (Tern's `DRAW_ROUNDS`).
const DRAW_ROUNDS: usize = 3;

/// Tern's grid options (`profile::GRID`): its padding, the face's own line
/// height, bold in the bright colors.
pub fn options() -> Options {
	Options {
		padding: Vec2::splat(PADDING),
		line_height: LineHeight::Normal,
		bold_is_bright: true,
		..Options::default()
	}
}

/// The screen configuration a recorded pane replays with: TSP modeled.
pub fn config() -> Config {
	Config { surfaces: true, ..Config::default() }
}

/// The natural size (CSS px) of a `cols`×`rows` grid of `cell`s with Tern's
/// padding; [`CELL`] before the grid measured one.
pub fn natural(cols: u16, rows: u16, cell: Option<Size>) -> Size {
	let cell = cell.unwrap_or(CELL);
	Size::new(f32::from(cols) * cell.w + 2.0 * PADDING, f32::from(rows) * cell.h + 2.0 * PADDING)
}

/// The far end of the mirror: none. The recording already holds what the
/// program wrote; what the screen answers goes nowhere.
struct Silent;

impl Link for Silent {
	fn write(&mut self, _bytes: &[u8]) {}

	fn resize(&mut self, _cols: u16, _rows: u16, _width: u16, _height: u16) {}

	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// The pane: its terminal, grid and surface views.
pub struct Pane {
	/// The mirror the recording is fed to.
	term:     Rc<RefCell<Terminal>>,
	/// Its output queue.
	inbox:    Inbox,
	/// The pane's element (`.tp-pane`), which the grid fills.
	el:       NodeId,
	/// The grid.
	grid:     GridHandle,
	/// The surfaces' views.
	views:    Views,
	/// Light or dark palette.
	dark:     bool,
	/// The element's size as last set (CSS px).
	sized:    Option<Size>,
	/// The cell and device scale the grid last measured at: a new
	/// measure drops the rows it painted.
	measured: Option<(Size, f32)>,
}

impl Pane {
	/// Mounts a pane showing `screen` into `stage`.
	pub fn mount(doc: &mut Document, stage: NodeId, screen: Screen, dark: bool) -> Self {
		let inbox = Inbox::new();
		let term = Rc::new(RefCell::new(Terminal::remote(screen, Silent, &inbox)));
		let source = Rc::clone(&term);
		let (el, grid) = mount_grid(doc, stage, source);
		let mut pane =
			Self { term, inbox, el, grid, views: Views::default(), dark, sized: None, measured: None };
		pane.size(doc);
		pane
	}

	/// Shows `screen` instead: a keyframe, or a blank screen. The views and
	/// what the grid drew start over (nothing of the last screen's scroll
	/// position or surface blocks carries over); the grid keeps its element
	/// and measured cell, so the next frame draws at once.
	pub fn replace(&mut self, doc: &mut Document, screen: Screen) {
		for m in std::mem::take(&mut self.views.mounted) {
			drop(m.view.unmount(doc));
			if !m.cover {
				self
					.grid
					.with_grid(doc, |grid, doc| grid.drop_block(doc, m.key));
			}
		}
		self.views = Views::default();
		self.grid.with_grid(doc, Grid::reset);
		*self.term.borrow_mut() = Terminal::remote(screen, Silent, &self.inbox);
		self.size(doc);
	}

	/// Feeds `bytes` the program wrote at `at` (ms into the recording: the
	/// TSP surface clock).
	pub fn feed(&mut self, bytes: &[u8], at: u64) {
		let mut term = self.term.borrow_mut();
		term.set_surface_clock(SurfaceClock::Fixed(at));
		self.inbox.push(bytes);
		term.pump();
		while term.backlogged() {
			term.pump();
		}
		// Titles, bells and notifications are the live window's.
		drop(term.events());
	}

	/// The pane resized to `cols`×`rows`.
	pub fn resize(&mut self, doc: &mut Document, cols: u16, rows: u16) {
		self.term.borrow_mut().resize(cols, rows);
		self.size(doc);
	}

	/// Light or dark palette for the surfaces (the grid follows the
	/// document's theme).
	pub const fn set_dark(&mut self, dark: bool) {
		self.dark = dark;
	}

	/// Current grid dimensions `(cols, rows)`.
	pub fn cols_rows(&self) -> (u16, u16) {
		let term = self.term.borrow();
		let screen = term.screen();
		(screen.cols(), screen.rows())
	}

	/// Copies the grid's current selection, returning whether it copied.
	pub fn copy(&self, doc: &mut Document) -> bool {
		self
			.grid
			.with(doc, |grid, doc, term| grid.copy(doc, term.as_deref()))
			.unwrap_or(false)
	}

	/// The measured cell (CSS px), once the grid measured it.
	pub fn cell(&self, doc: &Document) -> Option<Size> {
		self
			.grid
			.get(doc)
			.and_then(Grid::cell)
			.map(stencil_termview::Cell::size)
	}

	/// The pane's natural size (CSS px): the grid and its padding.
	pub fn natural(&self, doc: &Document) -> Size {
		let (cols, rows) = self.cols_rows();
		natural(cols, rows, self.cell(doc))
	}

	/// Sizes the pane's element to its natural size: the grid fits the
	/// screen's cells exactly, never the other way round. Half a pixel more
	/// keeps rounding from losing a column or row to the fit.
	fn size(&mut self, doc: &mut Document) {
		let size = self.natural(doc);
		size_el(doc, self.el, &mut self.sized, size);
	}

	/// The frame's writes: the views diffed with their documents, then the
	/// grid drawn (Tern's `surface::sync`).
	pub fn sync(&mut self, doc: &mut Document) {
		self.grid.with(doc, |grid, doc, term| {
			let Some(term) = term else {
				return;
			};
			self.views.sync(doc, grid, term, self.dark);
			grid.draw(doc, term);
		});
	}

	/// Rebuilds localized surface content, keeping the recording and grid in
	/// place.
	pub fn locale_changed(&mut self, doc: &mut Document) {
		for m in self.views.mounted.drain(..) {
			drop(m.view.unmount(doc));
		}
		self.views.docked = None;
		self.sync(doc);
	}

	/// App logic: the grid's motion and the views' timers (Tern's
	/// `stage::tick` for a pane); true while frames are needed.
	pub fn tick(&mut self, doc: &mut Document) -> bool {
		self
			.grid
			.with(doc, |grid, doc, mut term| {
				let mut frames = grid.tick(doc, term.as_deref_mut(), false);
				if let Some(term) = term {
					self.views.sync(doc, grid, term, self.dark);
				}
				frames |= self.views.tick(doc);
				frames
			})
			.unwrap_or(false)
	}

	/// Whether the next frame drawn needs the app: the views still step.
	pub fn frame_pending(&self, doc: &Document) -> bool {
		self.views.stepping
			|| self
				.views
				.mounted
				.iter()
				.any(|m| m.view.window_pending(doc))
	}

	/// The fits once the frame is laid out (Tern's `surface::plan` and
	/// `finish`): the grid measures its cell (the screen keeps its size,
	/// taking only the cell's pixels), draws again when that or its blocks
	/// moved, and the views fit to the part of their blocks it shows,
	/// drawing again while their fits move what it lays out.
	pub fn fit(&mut self, doc: &mut Document) {
		self.grid.with(doc, |grid, doc, term| {
			let Some(term) = term else {
				return;
			};
			let fit = grid.fit(doc, term);
			// The grid drops its painted rows when it measures the cell anew (a
			// zoom to a new device scale, a keyframe of another size): draw them
			// again even when the screen's size held.
			let measured = grid.cell().map(|cell| (cell.size(), doc.scale));
			let remeasured = measured != self.measured;
			self.measured = measured;
			if let Some(cell) = grid.cell() {
				let Size { w, h } = cell.size();
				let scale = doc.scale;
				let px = |v: f32| (v * scale).round() as u32;
				let screen = term.screen();
				let (cols, rows) = (screen.cols(), screen.rows());
				term.resize_pixels(cols, rows, CellSize::new(px(w), px(h)));
			}
			let screen = term.screen();
			let n =
				natural(screen.cols(), screen.rows(), grid.cell().map(stencil_termview::Cell::size));
			size_el(doc, self.el, &mut self.sized, n);
			self.views.hold_folds(doc, grid);
			if remeasured || !grid.laid_out(doc) || fit.draw {
				grid.draw(doc, term);
			}
			let mut draw = self.views.fit(doc, grid, term, self.dark, false);
			let mut rounds = 0;
			loop {
				if grid.laid_out(doc) && !draw {
					for m in &self.views.mounted {
						if m.view.take_fold_settled() && !m.cover {
							grid.follow_at_end(doc, term);
						}
					}
					break;
				}
				// Still settling: the next frame goes on from here.
				if rounds == DRAW_ROUNDS {
					let now = doc.now;
					doc.wake_at(now);
					break;
				}
				rounds += 1;
				grid.draw(doc, term);
				draw = self.views.fit(doc, grid, term, self.dark, true);
			}
			self.views.after_draw(doc, grid, term);
		});
	}
}

/// Writes `n`'s natural size onto `.tp-pane` when it changes.
fn size_el(doc: &mut Document, el: NodeId, sized: &mut Option<Size>, n: Size) {
	let size = Size::new(n.w + 0.5, n.h + 0.5);
	if *sized == Some(size) {
		return;
	}
	*sized = Some(size);
	doc.style(el)
		.var("--tp-w", Length::Px(size.w))
		.var("--tp-h", Length::Px(size.h));
}

/// Mounts a pane element in `stage` and a grid with Tern's options filling
/// it.
fn mount_grid(doc: &mut Document, stage: NodeId, source: TermSource) -> (NodeId, GridHandle) {
	let el = doc.create(Tag::Div);
	doc.add_class(el, "tp-pane");
	doc.append(stage, el);
	let grid = GridHandle::mount(doc, el, source);
	grid.with_grid(doc, |grid, doc| {
		grid.set_options(doc, options());
		grid.set_font(doc, FONT);
	});
	(el, grid)
}

/// What a view of the pane's surfaces syncs and fits with: Tern's default
/// settings, the pane shown and focused in a focused window.
fn env(
	surfaces: &stencil_term::Surfaces,
	dark: bool,
	(cell, advance): (Size, f32),
	now: f64,
) -> Env<'_> {
	let font = f32::from(FONT);
	Env {
		surfaces,
		dark,
		reduce_motion: false,
		font,
		ui_font: font,
		cell,
		advance,
		now,
		visible: true,
		sized_headings: false,
		theme_markdown: false,
		split_diffs: false,
		plain_ask: false,
		tab_width: TAB_WIDTH,
		fold_work: false,
		fold_finished: false,
		expand_thoughts: false,
		thought_lines: 1,
		wrap_code: true,
		chat: Chat::default(),
		focused: true,
		fold_unfocused: true,
		window_focused: true,
		phone: false,
		compact: false,
		caption: Default::default(),
		place: Place::default(),
		dir: "",
		tags: Tags::default(),
		chat_width: ChatWidth::default(),
		times: MessageTimes::default(),
		intro: Intro::default(),
		settings_window: false,
		native_editing: true,
		markdown_composer: false,
		plain_links: false,
		run_code: false,
		native_output: true,
		images: None,
		images_version: 0,
		attach: false,
		draft_editor: false,
		web: None,
	}
}

/// The grid's cell and advance (CSS px), or the screen's cell before the
/// grid measured one.
fn cell(grid: &Grid, screen: &Screen) -> (Size, f32) {
	let px = |v: u32| v as f32;
	grid.cell().map_or_else(
		|| {
			let c = screen.cell_size();
			(Size::new(px(c.width), px(c.height)), px(c.width))
		},
		|cell| (cell.size(), cell.advance()),
	)
}

/// One surface's view in the pane.
struct Mounted {
	/// The surface.
	key:    SurfaceId,
	/// Its view.
	view:   View,
	/// Mounted over the whole pane (a screen-mode surface).
	cover:  bool,
	/// The last `reveal` request handled.
	reveal: u64,
	/// The part of its block shown at its last fit.
	fitted: Option<(f32, f32)>,
	/// Drawn since its marks were last read.
	remark: bool,
	/// The version of its blocks' extents its marks were last read at.
	marked: Option<ItemsRevision>,
}

/// The pane's surface views (Tern's `surface::Views`, trimmed).
#[derive(Default)]
struct Views {
	/// Mounted surfaces.
	mounted:  Vec<Mounted>,
	/// Continuous motion or pending fits from the last [`Views::tick`].
	stepping: bool,
	/// The live inline view's floor and slot as last read, with the
	/// surface, its document version and the UI document's structure
	/// generation they were read at.
	docked:   Option<Docked>,
}

/// The live inline view's floor and slot, with what they were read at:
/// the surface, its document epoch and the UI document's structure
/// generation.
type Docked = ((SurfaceId, EpochId, u64), [Option<NodeId>; 2]);

impl Views {
	/// Mounts views for new surfaces, drops those of gone ones and diffs
	/// every view with its document.
	fn sync(&mut self, ui: &mut Document, grid: &mut Grid, term: &Terminal, dark: bool) {
		let screen = term.screen();
		let surfaces = screen.surfaces();
		let chat = Chat::default();
		grid.set_underlap(chat.underlap());
		grid.set_docking(chat.docking());
		let mut at = 0;
		while at < self.mounted.len() {
			let key = self.mounted[at].key;
			let cover = surfaces.get(key).map(|s| s.mode() == SurfaceMode::Screen);
			if cover.is_some_and(|c| c == self.mounted[at].cover) {
				at += 1;
				continue;
			}
			let gone = self.mounted.swap_remove(at);
			drop(gone.view.unmount(ui));
			if !gone.cover {
				grid.drop_block(ui, key);
			}
		}
		// Shown before the views sync: a screen surface's first `reveal`
		// scrolls its `main`, which a hidden cover can't.
		let covered = surfaces
			.live()
			.is_some_and(|s| s.mode() == SurfaceMode::Screen);
		grid.set_cover(ui, if covered { Cover::On } else { Cover::Off });
		let cell = cell(grid, screen);
		let tail = surfaces
			.iter()
			.rfind(|surface| surface.mode() != SurfaceMode::Screen)
			.map(stencil_term::Surface::key);
		let (mut floor, mut slot) = (None, None);
		for surface in surfaces.iter() {
			let key = surface.key();
			let cover = surface.mode() == SurfaceMode::Screen;
			if !self.mounted.iter().any(|m| m.key == key) {
				// A screen surface's dock and overlays live in the cover with
				// it: the pane's dock and layer hold the inline surface's.
				let (main, dock, layer) = if cover {
					(grid.cover(), grid.cover(), grid.cover())
				} else {
					(grid.block(ui, key), grid.dock(), grid.layer())
				};
				let mut view = View::mount(ui, Hosts { main, dock, layer });
				view.pace(true);
				self.mounted.push(Mounted {
					key,
					view,
					cover,
					reveal: 0,
					fitted: None,
					remark: false,
					marked: None,
				});
			}
			let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) else {
				continue;
			};
			let env = env(surfaces, dark, cell, ui.now);
			m.remark |= m.view.sync(ui, surface, &env);
			// The live inline surface's composer floors the pane's dock.
			if tail == Some(key) {
				let at = (key, surface.doc().epoch(), ui.structure_generation());
				let parts = match self.docked {
					Some((seen, parts)) if seen == at => parts,
					_ => {
						let parts = [m.view.floor(ui, surface), m.view.slot(ui)];
						self.docked = Some((at, parts));
						parts
					},
				};
				[floor, slot] = parts;
			}
		}
		self.hold_folds(ui, grid);
		grid.set_floor(floor);
		grid.set_slot(slot);
	}

	/// Lets the grid go of the content's end where the user opened a fold
	/// ([`View::hold_fold`]). A cover scrolls itself.
	fn hold_folds(&self, ui: &mut Document, grid: &mut Grid) {
		for m in self.mounted.iter().filter(|m| !m.cover) {
			m.view.hold_fold(ui, grid);
		}
	}

	/// Fits the views to the laid-out frame: every view, or with `moved`
	/// only those whose part of their block shown changed since their last
	/// fit; reads the marks of the views drawn, scrolled or measured anew.
	/// True when the marks changed: the grid draws its track again.
	fn fit(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &Terminal,
		dark: bool,
		moved: bool,
	) -> bool {
		let screen = term.screen();
		let surfaces = screen.surfaces();
		let cell = cell(grid, screen);
		let mut marked = false;
		for m in &mut self.mounted {
			let Some(surface) = surfaces.get(m.key) else {
				continue;
			};
			let measured = if m.cover {
				None
			} else {
				grid.block_view(m.key)
			};
			if !moved || measured != m.fitted {
				let env = env(surfaces, dark, cell, ui.now);
				m.remark |= m.view.fit(ui, surface, &env);
			}
			if m.cover {
				m.fitted = measured;
				continue;
			}
			let revision = m.view.items_revision(ui);
			if m.remark || m.fitted != measured || m.marked != revision {
				m.remark = false;
				m.marked = revision;
				if let Some(marks) = m.view.marks(ui, surface) {
					grid.set_marks(m.key, marks);
					marked = true;
				}
			}
			m.fitted = measured;
		}
		marked
	}

	/// After the grid drew: scrolls to what the program asked to reveal and
	/// drops the views' other outputs (a recording answers nothing).
	fn after_draw(&mut self, ui: &mut Document, grid: &mut Grid, term: &mut Terminal) {
		let mut reveals = Vec::new();
		for m in &mut self.mounted {
			let Some(surface) = term.screen().surfaces().get(m.key) else {
				continue;
			};
			if let Some(r) = surface.reveal()
				&& r.serial > m.reveal
			{
				m.reveal = r.serial;
				reveals.push((m.key, r.id.clone(), None, r.at));
			}
			for out in m.view.take() {
				if let Output::Reveal { id, span, at } = out {
					reveals.push((m.key, id, span, at));
				}
			}
		}
		for (key, id, span, at) in reveals {
			let Some(m) = self.mounted.iter().find(|m| m.key == key && !m.cover) else {
				continue;
			};
			let Some(surface) = term.screen().surfaces().get(key) else {
				continue;
			};
			let Some((top, h)) = m.view.offset(ui, surface, &id) else {
				continue;
			};
			let (top, h) = span.map_or((top, h), |(at, h)| (top + at, h));
			let align = match at {
				RevealAt::Start => Align::Start,
				RevealAt::End => Align::End,
				RevealAt::Nearest => Align::Nearest,
			};
			grid.reveal(ui, term, Target::Block { key, top, h }, align);
		}
	}

	/// Keeps continuous motion on the repaint grid, or asks for the frame
	/// the next discrete change is due at; true when the next display frame
	/// is needed.
	fn tick(&mut self, doc: &mut Document) -> bool {
		let now = doc.now;
		let next = self
			.mounted
			.iter_mut()
			.filter_map(|m| m.view.tick(doc, now))
			.reduce(f64::min);
		self.stepping = next.is_some_and(|due| due <= now);
		let Some(due) = next else {
			return false;
		};
		if self.stepping {
			let paced = doc
				.frame_policy()
				.next_tick(stencil_ui::anim::AnimClass::Repaint, now);
			let Some(at) = paced else {
				return true;
			};
			doc.wake_at(at);
			return false;
		}
		doc.wake_at(due);
		false
	}
}
