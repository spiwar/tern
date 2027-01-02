//! The hex view: binaries as painted rows of sixteen bytes,
//!
//! ```text
//! 00000000  48 65 6c 6c 6f 20 77 6f  72 6c 64 0a 00 00 00 00  |Hello world.....|
//! ```
//!
//! — the offset in `--ed-num`, and matching colors for each byte in hex
//! and ASCII, where non-printables are dots. It paints through the code
//! view's painter ([`stencil_code`]'s cell grid and glyph cache) and
//! scrolls with kit's overview rail ([`stencil_kit::rail`], its marks the
//! find matches: a press on one centers it), so it scrolls a
//! multi-gigabyte-row range with the same anchor model and
//! zero-allocation frames.
//!
//! Read-only. A selection is a byte range drawn in both columns at once;
//! arrows move a byte (←/→) or a row (↑/↓), ⇞/⇟ a page, ⌘↑/↓ to the ends,
//! ⇧ extends; ⌘C copies the selected bytes as hex. Find accepts hex bytes
//! (`48 65`, `4865`) or text (case-insensitive unless Aa); ⌃G jumps to an
//! offset (`0x1f00`, `1f00h`, `4096`).
//!
//! Discrete wheels glide through the shared [`WheelScroll`] spring when
//! [`stencil_ui::HostPrefs::smooth_scroll`] is on.
//! Vertical notches still travel three rows; horizontal travel keeps its
//! pixel distance. Precise deltas are direct; navigation, replacement and
//! scrollbar drags cancel pending wheel travel.
//!
//! The bytes are either held whole ([`HexView::set_bytes`]: a text's
//! encoded bytes, a remote file fetched) or paged from a [`ByteSource`]
//! ([`HexView::set_source`]: a file on this machine, [`DiskBytes`], of any
//! size, never read whole). A paged view reads the pages the viewport
//! shows (and one either side) on a worker, keeps the most recently shown
//! [`limits::HEX_PAGES`], and draws a row whose page is still on its way
//! as its offset alone. Its find scans the source on a worker in
//! [`limits::HEX_SCAN`] steps; the marks, the current match and ⌘G come
//! from the matches counted so far.

use std::{
	borrow::Cow,
	cell::RefCell,
	fmt::Write as _,
	io,
	ops::{Range, RangeInclusive},
	rc::Rc,
	sync::Arc,
};

use stencil_code::{
	CodeAction, CodePolicy, MenuContext, Metrics, TICKS,
	find::{FindAction, FindBar, FindDirection, FindSkin, Hits, Mode, parse_offset},
	keys::Chord,
	limits,
	paint::{self, Frame, Row, ink},
	work::{self, Budget, Handle, Task},
};
use stencil_encoding::hex;
use stencil_hash::HashMap;
use stencil_kit::rail::{self, Drag, Hit, Mark, Tone};
use stencil_math::Size;
use stencil_thread::Wake;
use stencil_ui::{
	BeforeInput, Document, EditCommand, EditContext, Event, EventKind, NodeId, PointerButton,
	ScrollGlide, WheelScroll,
	css::{Length, Property, Value},
	ui,
};

use crate::host::{EditorAction, with_state};

mod touch;

pub use self::touch::{Reading, fold_label, zero_runs};

/// Bytes per row.
pub const ROW: usize = 16;
/// Characters in the cell-width probe.
const PROBE: usize = 64;
/// Rows a wheel notch scrolls.
const NOTCH_ROWS: f64 = 3.0;
/// Pixels of wheel travel one notch reports.
const NOTCH_PX: f64 = 40.0;
/// How long the scrollbar stays after the last scroll (ms).
const BAR_HOLD_MS: f64 = 900.0;

/// Where the parts of a row sit, in cells, for offsets of `digits` hex
/// digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Columns {
	/// Offset digits.
	pub digits: u32,
}

impl Columns {
	/// The columns for a file of `len` bytes (at least eight offset
	/// digits).
	pub fn for_len(len: u64) -> Self {
		let bits = len.saturating_sub(1).bit_width();
		Self { digits: bits.div_ceil(4).max(8) }
	}

	/// The first column of byte `i` (0–15) of a row in the hex part.
	pub const fn hex(self, i: u32) -> u32 {
		self.digits + 2 + 3 * i + if i >= 8 { 1 } else { 0 }
	}

	/// The column of byte `i` in the ASCII part.
	pub const fn ascii(self, i: u32) -> u32 {
		self.digits + 53 + i
	}

	/// The row's width in cells.
	pub const fn width(self) -> u32 {
		self.digits + 70
	}

	/// The byte of a row under column `col` (fractional cells): its index
	/// (0–15, clamped) and whether the point is past its middle (for caret
	/// placement); `None` over the offset.
	pub fn byte_at(self, col: f64) -> Option<(u32, bool)> {
		let d = f64::from(self.digits);
		if col < d + 1.0 {
			return None;
		}
		let ascii = f64::from(self.ascii(0));
		if col >= ascii - 1.0 {
			let i = (col - ascii).floor().clamp(0.0, 15.0);
			return Some((i as u32, col - ascii - i > 0.5));
		}
		// In the hex part: each byte owns 3 cells (4 around the gap).
		let mut best = 0;
		for i in 0..16u32 {
			if col >= f64::from(self.hex(i)) - 0.5 {
				best = i;
			}
		}
		let start = f64::from(self.hex(best));
		Some((best, col - start > 1.0))
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ByteClass {
	Null      = ink::HEX_NULL,
	Control   = ink::HEX_CONTROL,
	Printable = ink::FG,
	High      = ink::HEX_HIGH,
}

impl ByteClass {
	const fn of(byte: u8) -> Self {
		match byte {
			0 => Self::Null,
			0x01..=0x1f | 0x7f => Self::Control,
			0x20..=0x7e => Self::Printable,
			_ => Self::High,
		}
	}

	const fn decoded(self, byte: u8, dot: char) -> char {
		match self {
			Self::Printable => byte as char,
			_ => dot,
		}
	}
}

/// Writes the row of `chunk` (at most [`ROW`] bytes) starting at byte
/// `start` into `out` (see the module docs) and its ink spans into `spans`.
pub fn format_row(
	chunk: &[u8],
	start: u64,
	cols: Columns,
	out: &mut String,
	spans: &mut smallvec::SmallVec<[(u8, u32, u32); 16]>,
) {
	out.clear();
	spans.clear();
	let chunk = &chunk[..chunk.len().min(ROW)];
	let _ = write!(out, "{:0w$x}  ", start, w = cols.digits as usize);
	for i in 0..ROW {
		if i == 8 {
			out.push(' ');
		}
		if let Some(&b) = chunk.get(i) {
			let _ = write!(out, "{b:02x} ");
		} else {
			out.push_str("   ");
		}
	}
	out.push_str("  ");
	out.extend(chunk.iter().map(|&b| ByteClass::of(b).decoded(b, '.')));
	out.push(' ');

	// Color runs, not cells: repeated bytes share spans, including the
	// intervening spaces in the hex column. Emit in the painter's order.
	let runs = chunk
		.chunk_by(|&a, &b| ByteClass::of(a) == ByteClass::of(b))
		.scan(0u32, |at, run| {
			let start = *at;
			*at += run.len() as u32;
			Some((ByteClass::of(run[0]), start, *at))
		})
		.filter(|&(class, ..)| class != ByteClass::Printable);
	spans.push((ink::NUM, 0, cols.digits));
	spans.extend(
		runs
			.clone()
			.map(|(class, a, b)| (class as u8, cols.hex(a), cols.hex(b - 1) + 2)),
	);
	spans.extend(runs.map(|(class, a, b)| (class as u8, cols.ascii(a), cols.ascii(b))));
}

/// A byte pattern the find bar searches for: hex bytes (`48 65`,
/// `4865`) or text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
	/// The bytes.
	pub bytes: Vec<u8>,
	/// ASCII letters match either case.
	pub fold:  bool,
}

impl Pattern {
	/// Parses a query: hex pairs when every token is, else the text's UTF-8
	/// (case-folded unless `case`).
	pub fn parse(query: &str, case: bool) -> Option<Self> {
		let q = query.trim();
		if q.is_empty() {
			return None;
		}
		let as_hex: Option<Vec<u8>> = q
			.split_whitespace()
			.map(|tok| hex::decode(tok.strip_prefix("0x").unwrap_or(tok).as_bytes()))
			.collect::<Option<Vec<Vec<u8>>>>()
			.map(|parts| parts.concat());
		// A lone word like `cafe` reads as text unless spaced like bytes.
		let spaced = q.split_whitespace().count() > 1 || q.len() <= 2 || q.starts_with("0x");
		match as_hex {
			Some(bytes) if spaced && !bytes.is_empty() => Some(Self { bytes, fold: false }),
			_ => Some(Self { bytes: query.as_bytes().to_vec(), fold: !case }),
		}
	}

	/// The first match starting in `from..` of `hay`.
	pub fn find(&self, hay: &[u8], from: usize) -> Option<usize> {
		let n = self.bytes.len();
		if n == 0 || from + n > hay.len() {
			return None;
		}
		if !self.fold {
			return memchr::memmem::find(&hay[from..], &self.bytes).map(|i| from + i);
		}
		let first = self.bytes[0];
		let (lo, hi) = (first.to_ascii_lowercase(), first.to_ascii_uppercase());
		let mut at = from;
		while let Some(i) = memchr::memchr2(lo, hi, &hay[at..]) {
			let s = at + i;
			if s + n > hay.len() {
				return None;
			}
			if hay[s..s + n].eq_ignore_ascii_case(&self.bytes) {
				return Some(s);
			}
			at = s + 1;
		}
		None
	}

	/// The last match starting before `before`.
	pub fn rfind(&self, hay: &[u8], before: usize) -> Option<usize> {
		let n = self.bytes.len();
		let end = before.saturating_add(n - 1).min(hay.len());
		if !self.fold {
			return memchr::memmem::rfind(&hay[..end], &self.bytes);
		}
		(0..end.saturating_sub(n - 1))
			.rev()
			.find(|&s| hay[s..s + n].eq_ignore_ascii_case(&self.bytes))
	}
}

/// Where a paged hex view's bytes come from.
pub trait ByteSource: Send + Sync + 'static {
	/// The size in bytes.
	fn len(&self) -> u64;

	/// Whether the source holds no bytes.
	fn is_empty(&self) -> bool {
		self.len() == 0
	}

	/// Reads from `offset` into `buf`, filling it unless the end comes
	/// first; how many bytes it read. Blocking: workers call it (and a
	/// bounded copy).
	///
	/// # Errors
	///
	/// When the source cannot be read.
	fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
}

/// A file on this machine, read a page at a time (never whole).
pub struct DiskBytes {
	/// The open file.
	file: std::fs::File,
	/// Its size when opened.
	len:  u64,
}

impl DiskBytes {
	/// Opens `path` for paging.
	///
	/// # Errors
	///
	/// When it cannot be opened or stat'ed.
	pub fn open(path: &std::path::Path) -> io::Result<Self> {
		let file = std::fs::File::open(path)?;
		let len = file.metadata()?.len();
		Ok(Self { file, len })
	}
}

impl ByteSource for DiskBytes {
	fn len(&self) -> u64 {
		self.len
	}

	fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
		let mut done = 0;
		while done < buf.len() {
			match read_once(&self.file, offset + done as u64, &mut buf[done..]) {
				Ok(0) => break,
				Ok(n) => done += n,
				Err(e) if e.kind() == io::ErrorKind::Interrupted => {},
				Err(e) => return Err(e),
			}
		}
		Ok(done)
	}
}

/// One positioned read.
#[cfg(unix)]
fn read_once(file: &std::fs::File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
	std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

/// One positioned read.
#[cfg(windows)]
fn read_once(file: &std::fs::File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
	std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

/// One positioned read (no files here).
#[cfg(not(any(unix, windows)))]
fn read_once(_: &std::fs::File, _: u64, _: &mut [u8]) -> io::Result<usize> {
	Err(io::ErrorKind::Unsupported.into())
}

/// A page read on a worker: its index and bytes (or why not).
type PageRead = (u64, Result<Arc<[u8]>, String>);

/// Reads pages of a source on a worker.
struct ReadPages {
	/// The source.
	source: Arc<dyn ByteSource>,
	/// Its size.
	len:    u64,
	/// The pages, in order.
	pages:  Vec<u64>,
	/// The next one.
	next:   usize,
}

impl Task for ReadPages {
	type Out = PageRead;

	fn run(&mut self, budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let _span = tracing::trace_span!("read_pages", pages = self.pages.len()).entered();
		while let Some(&page) = self.pages.get(self.next) {
			self.next += 1;
			let start = page * limits::HEX_PAGE as u64;
			let len = self.len.saturating_sub(start).min(limits::HEX_PAGE as u64) as usize;
			let mut buf = vec![0; len];
			let read = self.source.read_at(start, &mut buf).map(|n| {
				buf.truncate(n);
				Arc::from(buf)
			});
			if let Err(e) = &read {
				tracing::debug!(page, error = %e, "cannot read a hex page");
			}
			out.push((page, read.map_err(|e| e.to_string())));
			if budget.over() {
				return self.next >= self.pages.len();
			}
		}
		true
	}
}

/// A paged view's pages: the ones held, and the reads on their way.
struct Pager {
	/// The source.
	source:   Arc<dyn ByteSource>,
	/// Its size.
	len:      usize,
	/// Held pages and when each was last shown.
	pages:    HashMap<u64, (Arc<[u8]>, u64)>,
	/// The use clock.
	clock:    u64,
	/// The read running.
	reading:  Option<Handle<PageRead>>,
	/// Its pages.
	inflight: Vec<u64>,
	/// Pages to read next.
	queued:   Vec<u64>,
	/// Why the last failed read failed.
	error:    Option<String>,
}

impl Pager {
	/// Pages of `source`, none held.
	fn new(source: Arc<dyn ByteSource>) -> Self {
		let len = usize::try_from(source.len()).unwrap_or(usize::MAX);
		Self {
			source,
			len,
			pages: HashMap::default(),
			clock: 0,
			reading: None,
			inflight: Vec::new(),
			queued: Vec::new(),
			error: None,
		}
	}

	/// The page holding byte `at`.
	const fn page_of(at: usize) -> u64 {
		(at / limits::HEX_PAGE) as u64
	}

	/// Copies row `row`'s bytes into `out`; how many (fewer at the end),
	/// `None` while its page is not in.
	fn row(&mut self, row: u64, out: &mut [u8; ROW]) -> Option<usize> {
		let start = row as usize * ROW;
		if start >= self.len {
			return Some(0);
		}
		self.clock += 1;
		let clock = self.clock;
		let page = Self::page_of(start);
		let (bytes, used) = self.pages.get_mut(&page)?;
		*used = clock;
		let at = (start - page as usize * limits::HEX_PAGE).min(bytes.len());
		let n = (bytes.len() - at).min(ROW);
		out[..n].copy_from_slice(&bytes[at..at + n]);
		Some(n)
	}

	/// Wants pages `pages` (the viewport's): reads those not held or on
	/// their way; earlier wants not read yet are dropped.
	fn want(&mut self, pages: RangeInclusive<u64>, waker: &Wake) {
		self.queued.retain(|p| pages.contains(p));
		for page in pages {
			if !self.pages.contains_key(&page)
				&& !self.inflight.contains(&page)
				&& !self.queued.contains(&page)
			{
				self.queued.push(page);
			}
		}
		self.start(waker);
	}

	/// Starts reading the queued pages unless a read runs.
	fn start(&mut self, waker: &Wake) {
		if self.reading.is_some() || self.queued.is_empty() {
			return;
		}
		self.inflight = std::mem::take(&mut self.queued);
		let task = ReadPages {
			source: Arc::clone(&self.source),
			len:    self.len as u64,
			pages:  self.inflight.clone(),
			next:   0,
		};
		self.reading = Some(work::spawn(task, waker.clone()));
	}

	/// Takes in the pages read; whether any arrived.
	fn pull(&mut self, waker: &Wake) -> bool {
		let Some(handle) = &self.reading else {
			return false;
		};
		let (pages, error, clock) = (&mut self.pages, &mut self.error, &mut self.clock);
		let mut any = false;
		let done = handle.drain(|(page, read)| {
			any = true;
			match read {
				Ok(bytes) => {
					*clock += 1;
					pages.insert(page, (bytes, *clock));
				},
				Err(why) => *error = Some(why),
			}
		});
		if done {
			self.reading = None;
			self.inflight.clear();
			self.start(waker);
		}
		while self.pages.len() > limits::HEX_PAGES {
			let Some(oldest) = self
				.pages
				.iter()
				.min_by_key(|(_, (_, used))| *used)
				.map(|(&p, _)| p)
			else {
				break;
			};
			self.pages.remove(&oldest);
		}
		any
	}
}

/// A hex view's bytes.
enum Bytes {
	/// Held whole.
	Whole(Arc<[u8]>),
	/// Paged from a source.
	Paged(Pager),
}

impl Bytes {
	/// The size.
	fn len(&self) -> usize {
		match self {
			Self::Whole(bytes) => bytes.len(),
			Self::Paged(pager) => pager.len,
		}
	}
}

/// Counts pattern matches in a paged source on a worker, a
/// [`limits::HEX_SCAN`] step at a time (each step reads the pattern's
/// length less one byte past its end, so matches across steps count).
struct CountPaged {
	/// The source.
	source:  Arc<dyn ByteSource>,
	/// Its size.
	len:     usize,
	/// The pattern.
	pattern: Pattern,
	/// Where the next step starts.
	at:      usize,
	/// Matches found.
	found:   usize,
	/// The step's bytes.
	buf:     Vec<u8>,
}

impl Task for CountPaged {
	type Out = (Vec<usize>, bool);

	fn run(&mut self, budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let span =
			tracing::trace_span!("find_count_paged", from = self.at, found = tracing::field::Empty)
				.entered();
		let done = self.pass(budget, out);
		span.record("found", self.found);
		done
	}
}

impl CountPaged {
	/// One slice of the count; whether the file is done.
	fn pass(&mut self, budget: &Budget, out: &mut Vec<<Self as Task>::Out>) -> bool {
		let n = self.pattern.bytes.len();
		let mut batch = Vec::new();
		while self.at < self.len {
			let want = (limits::HEX_SCAN + n - 1).min(self.len - self.at);
			self.buf.resize(want, 0);
			let read = match self.source.read_at(self.at as u64, &mut self.buf) {
				Ok(read) => read,
				Err(e) => {
					tracing::debug!(at = self.at, error = %e, "cannot read bytes for a find");
					break;
				},
			};
			self.buf.truncate(read);
			let mut from = 0;
			while let Some(s) = self.pattern.find(&self.buf, from) {
				if s >= limits::HEX_SCAN {
					break;
				}
				batch.push(self.at + s);
				self.found += 1;
				if self.found >= limits::FIND_CAP {
					out.push((batch, true));
					return true;
				}
				from = s + 1;
			}
			self.at += limits::HEX_SCAN;
			if read < want {
				break;
			}
			if batch.len() >= 1_000 {
				out.push((std::mem::take(&mut batch), false));
			}
			if budget.over() {
				out.push((batch, false));
				return false;
			}
		}
		out.push((batch, false));
		true
	}
}

/// Counts pattern matches on a worker.
struct Count {
	/// The bytes.
	bytes:   Arc<[u8]>,
	/// The pattern.
	pattern: Pattern,
	/// Where the next slice resumes.
	at:      usize,
	/// Matches found.
	found:   usize,
}

impl Task for Count {
	type Out = (Vec<usize>, bool);

	fn run(&mut self, budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let span = tracing::trace_span!("find_count", from = self.at, found = tracing::field::Empty)
			.entered();
		let done = self.pass(budget, out);
		span.record("found", self.found);
		done
	}
}

impl Count {
	/// One slice of the count; whether the bytes are done.
	fn pass(&mut self, budget: &Budget, out: &mut Vec<<Self as Task>::Out>) -> bool {
		let mut batch = Vec::with_capacity(1_000);
		while let Some(s) = self.pattern.find(&self.bytes, self.at) {
			batch.push(s);
			self.at = s + 1;
			self.found += 1;
			if self.found >= limits::FIND_CAP {
				out.push((batch, true));
				return true;
			}
			if batch.len() == 1_000 {
				out.push((std::mem::take(&mut batch), false));
				if budget.over() {
					return false;
				}
			}
		}
		out.push((batch, false));
		true
	}
}

/// Handle to a mounted [`HexView`], identifying its root [`NodeId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HexHandle {
	root: NodeId,
}

impl HexHandle {
	/// Wraps the root node of a mounted [`HexView`].
	pub const fn from_root(root: NodeId) -> Self {
		Self { root }
	}

	/// The hex view's root element.
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// Borrows the mounted [`HexView`], if still present.
	pub fn get(self, doc: &Document) -> Option<&HexView> {
		doc.state::<HexView>(self.root)
	}

	/// Mutably accesses the mounted [`HexView`], returning `None` if removed.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut HexView) -> R,
	) -> Option<R> {
		with_state::<HexView, R>(doc, self.root, f)
	}
}

/// One mounted hex view (see the module docs).
pub struct HexView {
	/// The root (focus node).
	root:      NodeId,
	/// The painted rows.
	text_el:   NodeId,
	/// The cell probe.
	probe:     NodeId,
	/// The scrollbar: kit's rail, the find matches its marks.
	bar_el:    NodeId,
	/// What the painter draws.
	frame:     Rc<RefCell<Frame>>,
	/// The bytes.
	bytes:     Bytes,
	/// A paged find waits for its first match at or after this byte.
	seek:      Option<usize>,
	/// Row layout.
	cols:      Columns,
	/// Selection: anchor and head byte offsets (head: the moving end).
	sel:       (usize, usize),
	/// Scroll offset (px).
	offset:    f64,
	/// Horizontal scroll (px).
	scroll_x:  f64,
	/// Cell metrics.
	metrics:   Option<Metrics>,
	/// The computed `font-family` the cell was measured in.
	face:      Option<Value>,
	/// Font size (px).
	font:      u16,
	/// Viewport size: the painted text area on desktop, the full pane on touch.
	size:      Size,
	/// Drag in progress.
	dragging:  bool,
	/// Wheel travel not yet scrolled (px, for notches).
	wheel:     f64,
	/// Discrete wheel travel still gliding on each axis.
	wheel_x:   WheelScroll,
	wheel_y:   WheelScroll,
	/// A rail jump gliding to its place ([`HexView::glide_from`]).
	glide:     ScrollGlide,
	/// The byte the glide centers.
	glide_at:  usize,
	/// When the scrollbar fades.
	bar_until: f64,
	/// The find bar.
	find:      FindBar,
	/// The current find pattern.
	pattern:   Option<Pattern>,
	/// The count running.
	counting:  Option<Handle<(Vec<usize>, bool)>>,
	/// Wakes the window for the count.
	waker:     Wake,
	/// Focused in a focused window.
	focused:   bool,
	/// Spare rows for reuse.
	pool:      Vec<Row>,
	/// A finger drives it ([`Self::set_touch`]).
	touch:     Option<touch::Touch>,
}

impl HexView {
	/// Mounts the hex view into `parent`.
	pub fn mount(ui: &mut Document, parent: NodeId) -> HexHandle {
		let probe_text = "0".repeat(PROBE);
		let (mut text, mut probe, mut bar, mut find) =
			(NodeId::default(), NodeId::default(), NodeId::default(), NodeId::default());
		let root = ui!(retain ui, parent =>
			<div class="ed-code ed-hex railed" role="textbox" aria-multiline="true" aria-readonly="true" aria-label={stencil_i18n::tr!("data_hex.region")}>
				<div ref={&mut text} class="ed-text" aria-hidden="true"/>
				<span ref={&mut probe} class="ed-probe" aria-hidden="true">{probe_text}</span>
				<div ref={&mut bar} class="kit-bar ed-sbar" aria-hidden="true"/>
				<div ref={&mut find} class="ed-findhost"/>
			</div>
		);
		ui.set_edit_context(root, Some(EditContext { multiline: true, read_only: true }));
		ui.on_event(root, EventKind::BeforeInput, move |ui, ev| before_input(ui, root, ev));
		ui.on_event(root, EventKind::KeyDown, move |ui, ev| keydown(ui, root, ev));
		ui.on_event(text, EventKind::PointerDown, move |ui, ev| pointerdown(ui, root, ev));
		ui.on_event(root, EventKind::PointerMove, move |ui, ev| pointermove(ui, root, ev));
		ui.on_event(root, EventKind::PointerUp, move |ui, _| {
			HexHandle::from_root(root).with(ui, |_, view| {
				view.dragging = false;
			});
		});
		ui.on_event(root, EventKind::Wheel, move |ui, ev| wheel(ui, root, ev));
		ui.on_event(bar, EventKind::PointerDown, move |ui, ev| bar_down(ui, root, ev));
		ui.on_event(bar, EventKind::PointerMove, move |ui, ev| bar_move(ui, root, ev));
		ui.on_event(bar, EventKind::PointerUp, move |ui, ev| bar_up(ui, root, ev));
		stencil_kit::Scrollbar::register_edge(ui, bar, move |ui, ev| bar_down(ui, root, ev));
		ui.on_event(bar, EventKind::PointerLeave, move |ui, _| {
			HexHandle::from_root(root).with(ui, |ui, view| {
				rail::hover(ui, view.bar_el, None);
			});
		});
		ui.receive_action::<FindAction>(root, on_find_action);
		let frame = Rc::new(RefCell::new(Frame::default()));
		ui.set_painted(text, paint::TextPainted(Rc::clone(&frame)));
		rail::install(ui, bar, None);
		let find = FindBar::mount(ui, find, FindSkin::EDITOR, false);
		let view = Self {
			root,
			text_el: text,
			probe,
			bar_el: bar,
			frame,
			bytes: Bytes::Whole(Arc::from(Vec::new())),
			seek: None,
			cols: Columns::for_len(0),
			sel: (0, 0),
			offset: 0.0,
			scroll_x: 0.0,
			metrics: None,
			face: None,
			font: 12,
			size: Size::ZERO,
			dragging: false,
			wheel: 0.0,
			wheel_x: WheelScroll::default(),
			wheel_y: WheelScroll::default(),
			glide: ScrollGlide::default(),
			glide_at: 0,
			bar_until: 0.0,
			find,
			pattern: None,
			counting: None,
			waker: Wake::Noop,
			focused: false,
			pool: Vec::new(),
			touch: None,
		};
		ui.set_state(root, view);
		HexHandle::from_root(root)
	}

	/// The root element.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// The find bar.
	pub const fn find_mut(&mut self) -> &mut FindBar {
		&mut self.find
	}

	/// The find bar's root while it is open ([`FindBar::open_root`]).
	pub fn find_bar(&self) -> Option<NodeId> {
		self.find.open_root()
	}

	/// The selected byte range.
	pub const fn selection(&self) -> Range<usize> {
		let (a, h) = self.sel;
		if a < h { a..h } else { h..a }
	}

	/// Shows `bytes` (a binary, or a text file's encoded bytes); `waker`
	/// wakes the window for background counts.
	pub fn set_bytes(&mut self, ui: &mut Document, bytes: Arc<[u8]>, waker: Wake) {
		self.replace(ui, Bytes::Whole(bytes), waker);
	}

	/// Shows the bytes of `source`, paged (see the module docs); `waker`
	/// wakes the window for pages and counts.
	pub fn set_source(&mut self, ui: &mut Document, source: Arc<dyn ByteSource>, waker: Wake) {
		self.replace(ui, Bytes::Paged(Pager::new(source)), waker);
	}

	/// Whether nothing runs in the background: no count, no page read.
	pub const fn settled(&self) -> bool {
		self.counting.is_none()
			&& match &self.bytes {
				Bytes::Paged(pager) => pager.reading.is_none() && pager.queued.is_empty(),
				Bytes::Whole(_) => true,
			}
	}

	/// Why a page could not be read, if one could not.
	pub fn read_error(&self) -> Option<&str> {
		match &self.bytes {
			Bytes::Paged(pager) => pager.error.as_deref(),
			Bytes::Whole(_) => None,
		}
	}

	/// Shows `bytes` instead of what showed.
	fn replace(&mut self, ui: &mut Document, bytes: Bytes, waker: Wake) {
		let _span = tracing::debug_span!(
			"hex_open",
			bytes = bytes.len(),
			paged = matches!(bytes, Bytes::Paged(_))
		)
		.entered();
		self.clear_wheel();
		self.cols = Columns::for_len(bytes.len() as u64);
		self.bytes = bytes;
		self.waker = waker;
		let len = self.len();
		self.sel = (self.sel.0.min(len), self.sel.1.min(len));
		self.invalidate_rows();
		if let Some(t) = self.touch.as_mut() {
			t.reset(len);
		}
		if self.find.is_open() {
			self.find_changed(ui);
		}
		self.layout(ui);
	}

	/// Formats every row afresh on the next layout.
	fn invalidate_rows(&self) {
		for row in &mut self.frame.borrow_mut().rows {
			row.line = usize::MAX;
		}
	}

	/// The size in bytes.
	fn len(&self) -> usize {
		self.bytes.len()
	}

	/// Sets the editor font size in CSS px.
	pub fn set_font(&mut self, ui: &mut Document, px: u16) {
		if px != self.font {
			self.font = px;
			self.metrics = None;
			ui.mark_paint(self.text_el);
		}
	}

	/// Opens the find bar (⌘F's; a phone's pill Find).
	pub fn open_find(&mut self, ui: &mut Document) {
		self.find.show(ui, Mode::Find, false, None);
	}

	/// Gives the view keyboard focus.
	pub fn focus(&mut self, ui: &mut Document) {
		if ui.focused() != Some(self.root) {
			ui.focus(self.root);
		}
	}

	/// `0x00001f00`, or `12 bytes (0xc) at 0x1f00` with a selection.
	pub fn summary(&self) -> String {
		let r = self.selection();
		if r.is_empty() {
			format!("0x{:0w$x}", self.sel.1, w = self.cols.digits as usize)
		} else {
			stencil_i18n::tr!(
				"data_hex.selection",
				count = r.len(),
				size = format!("0x{:x}", r.len()),
				offset = format!("0x{:x}", r.start),
			)
		}
	}

	/// Rows of content.
	fn rows(&self) -> u64 {
		(self.len().div_ceil(ROW)).max(1) as u64
	}

	/// Row height.
	fn row_h(&self) -> f64 {
		f64::from(self.metrics.map_or(17.0, |m| m.h))
	}

	/// Bytes in a page: the viewport's rows less one of overlap.
	fn page(&self) -> i64 {
		((f64::from(self.size.h) / self.row_h()).floor().max(2.0) as i64 - 1) * ROW as i64
	}

	/// Total content height (px).
	fn total(&self) -> f64 {
		self.rows() as f64 * self.row_h()
	}

	/// The largest scroll offset.
	fn max_offset(&self) -> f64 {
		(self.total() - f64::from(self.size.h)).max(0.0)
	}

	/// The largest horizontal offset (px).
	fn max_x(&self) -> f64 {
		self.metrics.map_or_default(|m| {
			(f64::from(self.cols.width() + 1) * f64::from(m.w) - f64::from(self.size.w)).max(0.0)
		})
	}

	/// Drops the wheel's and a jump's glides and any fraction of a wheel
	/// notch on ownership changes.
	const fn clear_wheel(&mut self) {
		self.wheel_x.clear();
		self.wheel_y.clear();
		self.glide.clear();
		self.wheel = 0.0;
	}

	/// The offset that centers byte `at`'s row (px, clamped).
	fn centered(&self, at: usize) -> f64 {
		let h = self.row_h();
		let view = f64::from(self.size.h);
		((at / ROW) as f64)
			.mul_add(h, -(view - h) * 0.5)
			.clamp(0.0, self.max_offset())
	}

	/// Turns the jump that just centered byte `at` into a glide from offset
	/// `from` on the document's smooth-scroll curve (a jump in place stays
	/// where the jump put it).
	fn glide_from(&mut self, ui: &mut Document, from: f64, at: usize) {
		let to = self.offset;
		if (to - from).abs() < 1.0 {
			return;
		}
		let now = ui.now;
		self.glide_at = at;
		self.glide.start(from, to, now);
		self.offset = from;
		self.layout(ui);
		ui.wake_at(now);
	}

	/// One frame of a jump's glide.
	fn step_glide(&mut self, ui: &mut Document, now: f64) {
		let place = self.centered(self.glide_at);
		let Some(to) = self.glide.step(now, place) else {
			return;
		};
		self.offset = to;
		self.show_bar(ui);
		self.layout(ui);
		if self.glide.active() {
			ui.wake_at(now);
		}
	}

	/// Applies one frame without canceling the wheel's own remaining travel.
	fn step_wheel(&mut self, ui: &mut Document, now: f64) {
		let animate = ui.host_config().prefs.smooth_scroll;
		let dx = self.wheel_x.step(now, animate);
		let dy = self.wheel_y.step(now, animate);
		if dx != 0.0 || dy != 0.0 {
			self.offset += dy;
			self.scroll_x += dx;
			self.show_bar(ui);
			self.layout(ui);
		}
		if self.wheel_x.active() || self.wheel_y.active() {
			ui.wake_at(now);
		}
	}

	/// A frame: measures the cell (again when the font size or face
	/// changed) and the box, pulls the find count, fades the scrollbar.
	/// Advances discrete wheel glides too. `window`: the window has key focus.
	pub fn tick(&mut self, ui: &mut Document, now: f64, window: bool) -> bool {
		let _span = tracing::trace_span!("hex_tick").entered();
		if self.metrics.is_none() {
			let font = f32::from(self.font);
			ui.style(self.root)
				.var("--ed-fs", Length::Px(font))
				.var("--ed-lh", Length::Px((font * 1.42).round()));
		}
		let root = self.root;
		ui.after_layout(root, move |ui| {
			HexHandle::from_root(root).with(ui, |ui, view| view.fit(ui));
		});
		let mut relayout = false;
		let focused = window && ui.focused() == Some(self.root);
		if focused != self.focused {
			self.focused = focused;
			relayout = true;
		}
		let faded = self.find.tick(ui, now);
		let (counted, found) = self.pull_count();
		if counted || faded {
			relayout = true;
		}
		if let Bytes::Paged(pager) = &mut self.bytes
			&& pager.pull(&self.waker)
		{
			self.invalidate_rows();
			if let Some(t) = self.touch.as_mut() {
				t.invalidate();
			}
			relayout = true;
		}
		if let Some(at) = found {
			self.reveal(ui, at, false);
		} else if relayout {
			self.layout(ui);
		}
		self.step_wheel(ui, now);
		self.step_glide(ui, now);
		self.touch_tick(ui, now);
		if self.bar_until > 0.0 && now >= self.bar_until && !rail::held(ui, self.bar_el) {
			self.bar_until = 0.0;
			ui.remove_class(self.bar_el, "on");
		}
		if self.bar_until > now {
			ui.wake_at(self.bar_until);
		}
		work::drive(ui);
		false
	}

	/// Read the probe and viewport together, after font and pane changes land.
	fn fit(&mut self, ui: &mut Document) {
		let face = ui
			.node(self.probe)
			.style()
			.computed
			.get(Property::FontFamily);
		let size = if self.touch.is_some() {
			ui.box_size(self.root)
		} else {
			ui.content_size(self.text_el)
		};
		let refaced = self.face.as_ref() != Some(face);
		if self.metrics.is_none() || refaced {
			let w = ui.box_size(self.probe).w / PROBE as f32;
			if w <= 0.0 {
				return;
			}
			let font = f32::from(self.font);
			self.face = Some(face.clone());
			self.metrics = Some(Metrics { font, w, h: (font * 1.42).round() });
			let mut frame = self.frame.borrow_mut();
			frame.metrics = self.metrics;
			frame.invalidate();
		} else if size == self.size {
			return;
		}
		self.size = size;
		self.clear_wheel();
		self.layout(ui);
	}

	/// Pulls counted matches into the find bar: whether any landed, and
	/// the match a paged find waited for (now current and selected: the
	/// caller reveals it).
	fn pull_count(&mut self) -> (bool, Option<usize>) {
		let Some(handle) = &self.counting else {
			return (false, None);
		};
		let mut any = false;
		let hits = &mut self.find.hits;
		let done = handle.drain(|(batch, capped)| {
			any = true;
			hits.starts.extend_from_slice(&batch);
			hits.capped |= capped;
		});
		if done {
			self.find.hits.done = true;
			self.counting = None;
			any = true;
		}
		let mut found = None;
		if let (Some(from), Some(p)) = (self.seek, &self.pattern) {
			let starts = &self.find.hits.starts;
			let at = starts.partition_point(|&s| s < from);
			let pick = starts.get(at).or_else(|| {
				if self.find.hits.done {
					starts.first()
				} else {
					None
				}
			});
			if let Some(&s) = pick {
				let n = p.bytes.len();
				self.find.hits.current = Some(s..s + n);
				self.sel = (s, s + n);
				found = Some(s);
			}
			if pick.is_some() || self.find.hits.done {
				self.seek = None;
			}
		}
		(any, found)
	}

	/// Lays out the visible rows, their marks and the scrollbar.
	pub fn layout(&mut self, ui: &mut Document) {
		if self.touch.is_some() {
			self.touch_layout(ui);
			return;
		}
		let Some(m) = self.metrics else {
			return;
		};
		let _span = tracing::trace_span!("hex_layout").entered();
		let h = f64::from(m.h);
		self.offset = self.offset.clamp(0.0, self.max_offset());
		self.scroll_x = self.scroll_x.clamp(0.0, self.max_x());
		let top = (self.offset / h).floor() as u64;
		let view_rows = (f64::from(self.size.h) / h).ceil() as u64 + 1;
		let last = (top + view_rows).min(self.rows());
		let len = self.len();
		// Find marks in view.
		let range = (top as usize * ROW)..((last as usize) * ROW).min(len);
		self.find.hits.visible.clear();
		if let Some(p) = &self.pattern
			&& (self.find.is_open() || self.find.fade() > 0.0)
		{
			let n = p.bytes.len();
			let visible = &mut self.find.hits.visible;
			match &self.bytes {
				Bytes::Whole(bytes) => {
					let mut at = range.start.saturating_sub(n);
					while let Some(s) = p.find(bytes, at) {
						if s >= range.end || visible.len() >= 4_096 {
							break;
						}
						visible.push(s..s + n);
						at = s + 1;
					}
				},
				// The matches counted so far (in order).
				Bytes::Paged(_) => {
					let starts = &self.find.hits.starts;
					let from = starts.partition_point(|&s| s + n <= range.start);
					for &s in &starts[from..] {
						if s >= range.end || visible.len() >= 4_096 {
							break;
						}
						visible.push(s..s + n);
					}
				},
			}
		}
		// A paged view reads the pages in view, and one either side.
		if let Bytes::Paged(pager) = &mut self.bytes {
			let first = Pager::page_of(range.start).saturating_sub(1);
			let end = Pager::page_of(range.end.saturating_sub(1)) + 1;
			let end = end.min(Pager::page_of(len.saturating_sub(1)));
			pager.want(first..=end.max(first), &self.waker);
		}
		let sel = self.selection();
		let current = self.find.hits.current.clone();
		let cols = self.cols;
		let mut frame = self.frame.borrow_mut();
		// Reuse rows that stay.
		let mut old = std::mem::take(&mut frame.rows);
		let mut chunk = [0u8; ROW];
		for r in top..last {
			let row = if let Some(i) = old.iter().position(|o| o.line == r as usize) {
				old.swap_remove(i)
			} else {
				let mut row = self.pool.pop().or_else(|| old.pop()).unwrap_or_default();
				row.clear();
				row.line = r as usize;
				let start = r as usize * ROW;
				let bytes = match &mut self.bytes {
					Bytes::Whole(bytes) => bytes.get(start..(start + ROW).min(bytes.len())),
					Bytes::Paged(pager) => pager.row(r, &mut chunk).map(|n| &chunk[..n]),
				};
				if let Some(bytes) = bytes {
					format_row(bytes, start as u64, cols, &mut row.text, &mut row.spans);
				} else {
					// On its way: the offset alone, formatted again when
					// the page lands.
					row.text.clear();
					row.spans.clear();
					let _ = write!(row.text, "{:0w$x}", start, w = cols.digits as usize);
					row.spans.push((ink::NUM, 0, cols.digits));
				}
				row
			};
			frame.rows.push(row);
		}
		self.pool.append(&mut old);
		frame.first = top;
		frame.top = (top as f64).mul_add(h, -self.offset);
		frame.scroll_x = self.scroll_x as f32;
		frame.gutter = 0;
		frame.tab = 8;
		frame.focused = self.focused;
		frame.carets.clear();
		frame.lines.clear();
		frame.current.clear();
		frame.brackets.clear();
		frame.marks_fade = self.find.fade();
		for row in &mut frame.rows {
			let base = row.line * ROW;
			row.sel.clear();
			row.marks.clear();
			let span = |r: &Range<usize>| -> Option<(u32, u32)> {
				let a = r.start.max(base);
				let b = r.end.min(base + ROW).min(len);
				(a < b).then(|| ((a - base) as u32, (b - base) as u32))
			};
			if let Some((a, b)) = span(&sel) {
				row.sel.push((cols.hex(a), cols.hex(b - 1) + 2, false));
				row.sel.push((cols.ascii(a), cols.ascii(b - 1) + 1, false));
			}
			for m in &self.find.hits.visible {
				if let Some((a, b)) = span(m) {
					let cur = current.as_ref() == Some(m);
					row.marks.push((cols.hex(a), cols.hex(b - 1) + 2, cur));
					row.marks.push((cols.ascii(a), cols.ascii(b - 1) + 1, cur));
				}
			}
			row.marks.sort_unstable_by_key(|m| m.0);
		}
		// The caret: a thin mark before the head byte when nothing is
		// selected.
		if sel.is_empty() {
			let row = (self.sel.1 / ROW) as u64;
			let i = (self.sel.1 % ROW) as u32;
			frame.carets.push(paint::Caret { row, col: cols.hex(i) });
		}
		drop(frame);
		let total = self.total();
		let view = f64::from(self.size.h);
		ui.toggle_class(self.bar_el, "has", total > view);
		rail::set_view(ui, self.bar_el, view, total, self.offset);
		// The matches (px), sampled evenly; written in place, so a scroll
		// frame compares them and allocates nothing.
		let h = self.row_h();
		let current = current.map(|r| r.start);
		let marks = self
			.find
			.tick_starts(TICKS)
			.map(|s| Mark::new((s / ROW) as f64 * h, 0.0, Tone::Found).lit(current == Some(s)));
		rail::set_marks(ui, self.bar_el, marks);
		ui.mark_paint(self.text_el);
	}

	/// Scrolls so byte `at` shows (`center`: mid-view).
	fn reveal(&mut self, ui: &mut Document, at: usize, center: bool) {
		if self.touch.is_some() {
			self.touch_reveal(ui, at, center);
			return;
		}
		self.clear_wheel();
		let h = self.row_h();
		let y = (at / ROW) as f64 * h;
		let view = f64::from(self.size.h);
		if center {
			self.offset = self.centered(at);
		} else if y < self.offset {
			self.offset = y;
		} else if y + h > self.offset + view {
			self.offset = y + h - view;
		}
		self.layout(ui);
	}

	/// Jumps to byte `offset`, selecting it.
	pub fn goto(&mut self, ui: &mut Document, offset: u64) {
		let len = self.len();
		let at = usize::try_from(offset)
			.unwrap_or(usize::MAX)
			.min(len.saturating_sub(1));
		self.sel = (at, (at + 1).min(len));
		self.frame.borrow_mut().flash = Some(((at / ROW), ui.now));
		self.reveal(ui, at, true);
	}

	/// Selects every byte.
	pub fn select_all(&mut self, ui: &mut Document) {
		self.sel = (0, self.len());
		self.layout(ui);
	}

	/// Copies the selected bytes as spaced hex (a paged view: the first
	/// [`limits::HEX_COPY`] of them); false with nothing selected.
	pub fn copy(&mut self, ui: &mut Document) -> bool {
		let r = self.selection();
		if r.is_empty() {
			return false;
		}
		let bytes: Cow<'_, [u8]> = match &self.bytes {
			Bytes::Whole(bytes) => Cow::Borrowed(&bytes[r]),
			Bytes::Paged(pager) => {
				let mut buf = vec![0; r.len().min(limits::HEX_COPY)];
				let n = pager.source.read_at(r.start as u64, &mut buf).unwrap_or(0);
				buf.truncate(n);
				Cow::Owned(buf)
			},
		};
		let mut s = String::with_capacity(bytes.len() * 3);
		for (i, b) in bytes.iter().enumerate() {
			if i > 0 {
				s.push(' ');
			}
			let _ = write!(s, "{b:02x}");
		}
		ui.copy(s);
		self.frame.borrow_mut().copied = ui.now + paint::COPIED_MS;
		ui.mark_paint(self.text_el);
		true
	}

	/// Moves the head by `delta` bytes (⇧: `extend`).
	fn move_by(&mut self, ui: &mut Document, delta: i64, extend: bool) {
		let len = self.len();
		let head = (self.sel.1 as i64 + delta).clamp(0, len as i64) as usize;
		self.sel = if extend {
			(self.sel.0, head)
		} else {
			(head, head)
		};
		self.reveal(ui, head.min(len.saturating_sub(1)), false);
	}

	/// The byte under viewport (`x`, `y`) (a caret position: past a byte's
	/// middle is after it).
	fn hit(&self, ui: &mut Document, x: f32, y: f32) -> Option<usize> {
		let m = self.metrics?;
		let origin = ui.rect(self.text_el).raw();
		let row = ((f64::from(y - origin.y) + self.offset) / f64::from(m.h))
			.floor()
			.max(0.0) as usize;
		let col = (f64::from(x - origin.x) + self.scroll_x) / f64::from(m.w);
		let (i, after) = self.cols.byte_at(col)?;
		Some((row * ROW + i as usize + usize::from(after)).min(self.len()))
	}

	/// The query or options changed: a new pattern, count and current match.
	pub fn find_changed(&mut self, ui: &mut Document) {
		if self.find.mode() == Mode::Goto {
			self
				.find
				.set_goto_hint(ui, stencil_i18n::tr!("data_hex.goto"));
			return;
		}
		self.find.hits = Hits::default();
		self.counting = None;
		self.seek = None;
		let q = self.find.query(ui).to_owned();
		let _span = tracing::trace_span!("hex_find_changed", query_len = q.len()).entered();
		self.pattern = Pattern::parse(&q, self.find.opts.case);
		if let Some(p) = &self.pattern {
			match &self.bytes {
				Bytes::Whole(bytes) => {
					let task =
						Count { bytes: Arc::clone(bytes), pattern: p.clone(), at: 0, found: 0 };
					self.counting = Some(work::spawn(task, self.waker.clone()));
					if let Some(s) = p.find(bytes, self.selection().start) {
						self.find.hits.current = Some(s..s + p.bytes.len());
						self.sel = (s, s + p.bytes.len());
						self.reveal(ui, s, false);
						return;
					}
				},
				Bytes::Paged(pager) => {
					let task = CountPaged {
						source:  Arc::clone(&pager.source),
						len:     pager.len,
						pattern: p.clone(),
						at:      0,
						found:   0,
						buf:     Vec::new(),
					};
					self.counting = Some(work::spawn(task, self.waker.clone()));
					// The first match from the selection on becomes current
					// once counted.
					self.seek = Some(self.selection().start);
				},
			}
		}
		self.layout(ui);
	}

	/// The next (`back`: previous) match, wrapping.
	pub fn find_step(&mut self, ui: &mut Document, back: bool) {
		let Some(p) = &self.pattern else {
			return;
		};
		let r = self.selection();
		let found = match &self.bytes {
			Bytes::Whole(bytes) if back => p
				.rfind(bytes, r.start)
				.or_else(|| p.rfind(bytes, bytes.len())),
			Bytes::Whole(bytes) => p.find(bytes, r.start + 1).or_else(|| p.find(bytes, 0)),
			// The matches counted so far; forward past them waits for the
			// count.
			Bytes::Paged(_) => {
				let hits = &self.find.hits;
				let at = hits.starts.partition_point(|&s| s < r.start);
				if back {
					at.checked_sub(1)
						.map(|i| hits.starts[i])
						.or_else(|| hits.done.then(|| hits.starts.last().copied()).flatten())
				} else {
					let next = hits.starts[at..].iter().copied().find(|&s| s > r.start);
					match next {
						Some(s) => Some(s),
						None if hits.done => hits.starts.first().copied(),
						None => {
							self.seek = Some(r.start + 1);
							None
						},
					}
				}
			},
		};
		if let Some(s) = found {
			let n = p.bytes.len();
			self.find.hits.current = Some(s..s + n);
			self.sel = (s, s + n);
			self.reveal(ui, s, false);
		}
	}

	/// Closes the find bar; focus returns to the bytes.
	pub fn close_find(&mut self, ui: &mut Document) {
		self.find.hide(ui);
		self.focus(ui);
		self.layout(ui);
	}

	/// Shows the scrollbar for a moment.
	fn show_bar(&mut self, ui: &mut Document) {
		self.bar_until = ui.now + BAR_HOLD_MS;
		ui.add_class(self.bar_el, "on");
	}
}

/// Handles [`FindAction`] emitted by the hex view's find bar.
fn on_find_action(ui: &mut Document, root: NodeId, action: &FindAction) -> bool {
	HexHandle::from_root(root)
		.with(ui, |ui, view| match *action {
			FindAction::Changed => {
				view.find_changed(ui);
				true
			},
			FindAction::Toggle(option) => {
				view.find_mut().flip(ui, option);
				view.find_changed(ui);
				true
			},
			FindAction::Step(direction) => {
				view.find_step(ui, direction == FindDirection::Previous);
				true
			},
			FindAction::Close => {
				view.close_find(ui);
				true
			},
			FindAction::SubmitGoto => {
				let input = view.find_mut().query(ui).to_owned();
				if let Some(offset) = parse_offset(&input) {
					view.close_find(ui);
					view.goto(ui, offset);
				}
				true
			},
			FindAction::Replace(_) | FindAction::OpenReplace | FindAction::ToggleReplace => false,
		})
		.unwrap_or(false)
}

/// Motion and copy commands (the view is read-only: edits are refused).
fn before_input(ui: &mut Document, root: NodeId, ev: &mut Event) {
	let Some(input) = ev.before_input.clone() else {
		return;
	};
	ev.prevent();
	let refused = HexHandle::from_root(root)
		.with(ui, |ui, view| match input {
			BeforeInput::Command(cmd) => {
				match cmd {
					EditCommand::MoveLeft { extend } | EditCommand::MoveWordLeft { extend } => {
						view.move_by(ui, -1, extend);
					},
					EditCommand::MoveRight { extend } | EditCommand::MoveWordRight { extend } => {
						view.move_by(ui, 1, extend);
					},
					EditCommand::MoveUp { extend } => view.move_by(ui, -(ROW as i64), extend),
					EditCommand::MoveDown { extend } => view.move_by(ui, ROW as i64, extend),
					EditCommand::MoveLineStart { extend }
					| EditCommand::MoveParagraphBackward { extend } => {
						let d = -((view.sel.1 % ROW) as i64);
						view.move_by(ui, d, extend);
					},
					EditCommand::MoveLineEnd { extend }
					| EditCommand::MoveParagraphForward { extend } => {
						let d = (ROW - 1 - view.sel.1 % ROW) as i64;
						view.move_by(ui, d, extend);
					},
					EditCommand::MoveDocStart { extend } => view.move_by(ui, i64::MIN / 2, extend),
					EditCommand::MoveDocEnd { extend } => view.move_by(ui, i64::MAX / 2, extend),
					EditCommand::PageUp { extend } => view.move_by(ui, -view.page(), extend),
					EditCommand::PageDown { extend } => view.move_by(ui, view.page(), extend),
					EditCommand::SelectAll => {
						view.sel = (0, view.len());
						view.layout(ui);
					},
					EditCommand::Copy | EditCommand::Cut => {
						view.copy(ui);
					},
					EditCommand::Cancel => {
						if view.touch_dismiss(ui) {
							// The inspector closed.
						} else if view.find.is_open() {
							view.close_find(ui);
						} else {
							view.sel = (view.sel.1, view.sel.1);
							view.layout(ui);
						}
					},
					EditCommand::InsertNewline
					| EditCommand::InsertTab
					| EditCommand::DeleteBackward
					| EditCommand::DeleteForward
					| EditCommand::DeleteWordBackward
					| EditCommand::DeleteWordForward
					| EditCommand::DeleteToLineStart
					| EditCommand::DeleteToLineEnd
					| EditCommand::Paste
					| EditCommand::Yank
					| EditCommand::Undo
					| EditCommand::Redo => return true,
					// Home / End on a Mac: unbound here (⌘↑ / ⌘↓ reach the ends).
					EditCommand::ScrollToStart | EditCommand::ScrollToEnd => {},
				}
				false
			},
			BeforeInput::Insert(_) | BeforeInput::Paste(_) => true,
			BeforeInput::Select { anchor, focus } => {
				view.sel = (anchor.min(view.len()), focus.min(view.len()));
				view.layout(ui);
				false
			},
			BeforeInput::Preedit { .. } => false,
		})
		.unwrap_or(false);
	if refused {
		ui.emit(root, CodeAction::Refused);
	}
}

/// Page keys and the find chords.
fn keydown(ui: &mut Document, root: NodeId, ev: &mut Event) {
	let Some(press) = ev.key_press() else {
		return;
	};
	let policy = ui.context::<CodePolicy>(root);
	if policy
		.as_ref()
		.and_then(|p| p.keeps.as_ref())
		.is_some_and(|f| f(ui, root, &press))
	{
		return;
	}
	let chord = policy
		.as_ref()
		.map_or_else(|| stencil_code::keys::chord(&press), |p| (p.chord)(ui, root, &press));
	let key = press.key;
	let handled = HexHandle::from_root(root)
		.with(ui, |ui, view| {
			let page = view.page();
			match key {
				stencil_ui::Key::PageUp => view.move_by(ui, -page, ev.mods.shift),
				stencil_ui::Key::PageDown => view.move_by(ui, page, ev.mods.shift),
				_ => match chord {
					Some(Chord::Find(_)) => view.find.show(ui, Mode::Find, false, None),
					Some(Chord::Goto) => {
						view.find.show(ui, Mode::Goto, false, None);
						view
							.find
							.set_goto_hint(ui, stencil_i18n::tr!("data_hex.goto"));
					},
					Some(Chord::FindStep(back)) => view.find_step(ui, back),
					Some(Chord::Escape) if view.find.is_open() => view.close_find(ui),
					Some(Chord::Escape) if view.touch_dismiss(ui) => {},
					_ => return false,
				},
			}
			true
		})
		.unwrap_or(false);
	if handled {
		ev.prevent();
		ev.stop();
	}
}

/// Press: focus and select from the byte under the pointer (⇧ extends);
/// the secondary button opens the menu.
fn pointerdown(ui: &mut Document, root: NodeId, ev: &mut Event) {
	let menu = HexHandle::from_root(root)
		.with(ui, |ui, view| {
			view.clear_wheel();
			view.focus(ui);
			ev.prevent();
			let at = view.hit(ui, ev.x, ev.y)?;
			if ev.button == PointerButton::Secondary {
				Some(!view.selection().is_empty())
			} else {
				view.sel = if ev.mods.shift {
					(view.sel.0, at)
				} else {
					(at, at)
				};
				view.dragging = true;
				view.layout(ui);
				None
			}
		})
		.flatten();
	if let Some(selection) = menu {
		ui.emit(root, EditorAction::Menu { x: ev.x, y: ev.y, at: MenuContext::Hex { selection } });
	}
}

/// Drag: extends the selection.
fn pointermove(ui: &mut Document, root: NodeId, ev: &Event) {
	HexHandle::from_root(root).with(ui, |ui, view| {
		if !view.dragging {
			return;
		}
		if let Some(at) = view.hit(ui, ev.x, ev.y) {
			view.sel.1 = at;
			view.reveal(ui, at.min(view.len().saturating_sub(1)), false);
		}
	});
}

/// Wheel and trackpad scrolling.
fn wheel(ui: &mut Document, root: NodeId, ev: &mut Event) {
	HexHandle::from_root(root).with(ui, |ui, view| {
		if ev.precise {
			view.clear_wheel();
		}
		if stencil_code::within(ui, ev.target, "ed-find") {
			return;
		}
		ev.prevent();
		ev.stop();
		// The user's scrolling takes over from a jump's glide.
		view.glide.clear();
		if view.touch.is_some() {
			let dy = f64::from(ev.delta[1]);
			touch::wheel(view, ui, if ev.precise { dy } else { dy * NOTCH_ROWS });
			return;
		}
		let (mut dx, mut dy) = (f64::from(ev.delta[0]), f64::from(ev.delta[1]));
		if ev.mods.shift && dx == 0.0 {
			(dx, dy) = (dy, 0.0);
		}
		if !ev.precise {
			view.wheel += dy;
			let notches = (view.wheel / NOTCH_PX).trunc();
			view.wheel -= notches * NOTCH_PX;
			dy = notches * NOTCH_ROWS * view.row_h();
			if dx != 0.0 {
				view.wheel_x.push(dx, ui.now, view.scroll_x, view.max_x());
			}
			if dy != 0.0 {
				view
					.wheel_y
					.push(dy, ui.now, view.offset, view.max_offset());
			}
			view.step_wheel(ui, ui.now);
			return;
		}
		view.offset += dy;
		view.scroll_x += dx;
		view.show_bar(ui);
		view.layout(ui);
	});
}

/// Glides to the find match rail mark `i` stands for, centered.
fn jump(ui: &mut Document, view: &mut HexView, i: usize) {
	let at = view.find.tick_starts(TICKS).nth(i);
	if let Some(at) = at {
		let from = view.offset;
		view.reveal(ui, at, true);
		view.glide_from(ui, from, at);
	}
}

/// Press on the rail: a match centers, the thumb is held to drag, the bare
/// track pages toward the press.
fn bar_down(ui: &mut Document, root: NodeId, ev: &mut Event) {
	ev.prevent();
	ev.stop();
	HexHandle::from_root(root).with(ui, |ui, view| {
		view.clear_wheel();
		view.show_bar(ui);
		match rail::press(ui, view.bar_el, ev) {
			Some(Hit::Mark(i)) => jump(ui, view, i),
			Some(Hit::Track(at)) => {
				let page = f64::from(view.size.h) - view.row_h();
				view.offset += if at < view.offset { -page } else { page };
				view.layout(ui);
			},
			Some(Hit::Thumb) | None => {},
		}
	});
}

/// The pointer over the rail: a held thumb scrolls to where it is dragged;
/// a free pointer follows the marks.
fn bar_move(ui: &mut Document, root: NodeId, ev: &mut Event) {
	ev.stop();
	HexHandle::from_root(root).with(ui, |ui, view| {
		if !rail::held(ui, view.bar_el) {
			rail::hover(ui, view.bar_el, Some(ev.y));
			return;
		}
		let Some(Drag::Thumb(off)) = rail::drag(ui, view.bar_el, ev) else {
			return;
		};
		view.clear_wheel();
		view.offset = off;
		view.show_bar(ui);
		view.layout(ui);
	});
}

/// Release of the rail: a click on a match under the thumb centers it.
fn bar_up(ui: &mut Document, root: NodeId, ev: &mut Event) {
	ev.stop();
	HexHandle::from_root(root).with(ui, |ui, view| {
		if let Some(i) = rail::release(ui, view.bar_el) {
			jump(ui, view, i);
		}
	});
}

#[cfg(test)]
mod tests {
	use smallvec::SmallVec;
	use stencil_ui::{
		InputEvent, Pointer, ScrollPhase,
		css::{Keyword as K, Property as P},
	};

	use super::*;

	struct Harness {
		doc:  Document,
		view: HexHandle,
	}

	fn app() -> Harness {
		let mut doc = Document::new();
		stencil_kit::install(&mut doc, &[&stencil_theme_geist::GEIST]);
		stencil_kit::add_sheets(&mut doc, crate::SHEETS);
		doc.set_viewport(320.0, 200.0, 1.0);
		let body = doc.body();
		doc.style(body)
			.set(P::Display, K::Flex)
			.set(P::Height, 200.0);
		let view = HexView::mount(&mut doc, body);
		view.with(&mut doc, |doc, v| v.set_bytes(doc, Arc::from(vec![0u8; ROW * 100]), Wake::Noop));
		let mut harness = Harness { doc, view };
		frame(&mut harness, 0.0);
		frame(&mut harness, 16.0);
		harness
	}

	/// One window frame: due timers, the view's tick, then layout with its
	/// after-layout callbacks (where the view measures its font and pane).
	fn frame(app: &mut Harness, now: f64) {
		app.doc.update(now);
		app.view.with(&mut app.doc, |doc, v| v.tick(doc, now, true));
		app.doc.begin_layout_batch();
		app.doc.update(now);
		app.doc.finish_layout(|_| {});
	}

	fn wheel(app: &mut Harness, dx: f32, dy: f32, precise: bool) {
		let text = app.view.get(&app.doc).expect("mounted").text_el;
		let rect = app.doc.rect(text).raw();
		app.doc.handle_input(InputEvent::Wheel {
			x: rect.x + rect.w * 0.5,
			y: rect.y + rect.h * 0.5,
			dx,
			dy,
			precise,
			phase: ScrollPhase::Changed,
			momentum: ScrollPhase::None,
			mods: Default::default(),
		});
	}

	#[test]
	fn scrolling_to_the_corner_keeps_the_last_hex_row_and_decoded_byte_visible() {
		let mut app = app();
		wheel(&mut app, 10_000.0, 10_000.0, true);
		let view = app.view.get(&app.doc).expect("mounted");
		let frame = view.frame.borrow();
		let metrics = frame.metrics.expect("laid out");
		let last = frame.rows.last().expect("last row");
		assert_eq!(last.line, 99);
		let bottom = frame.top + (last.line as f64 + 1.0 - frame.first as f64) * view.row_h();
		let right = view.cols.ascii(ROW as u32) as f32 * metrics.w - frame.scroll_x;
		let viewport = app.doc.content_size(view.text_el);
		assert!(bottom <= f64::from(viewport.h) + 0.001, "bottom {bottom} outside {viewport:?}");
		assert!(right <= viewport.w + 0.001, "right edge {right} outside {viewport:?}");
	}

	#[test]
	fn wheel_glides_both_axes_reverses_and_clamps_without_edge_debt() {
		let mut app = app();
		let travel = 3.0 * app.view.get(&app.doc).expect("mounted").row_h();
		wheel(&mut app, 80.0, 80.0, false);
		assert_eq!(app.view.get(&app.doc).expect("mounted").offset, 0.0);
		frame(&mut app, 32.0);
		let view = app.view.get(&app.doc).expect("mounted");
		assert!(view.offset > 0.0 && view.offset < 2.0 * travel);
		assert!(view.scroll_x > 0.0 && view.scroll_x < 80.0);
		let reverse_x = (view.scroll_x - 10.0).max(0.0);
		wheel(&mut app, -10.0, -40.0, false);
		for now in (48..=400).step_by(16) {
			frame(&mut app, f64::from(now));
		}
		let view = app.view.get(&app.doc).expect("mounted");
		assert_eq!(view.offset, 0.0);
		assert!((view.scroll_x - reverse_x).abs() < 1e-9);
		assert!(!view.wheel_x.active() && !view.wheel_y.active());
		wheel(&mut app, 80.0, 40.0, false);
		for now in (416..=800).step_by(16) {
			frame(&mut app, f64::from(now));
		}
		let view = app.view.get(&app.doc).expect("mounted");
		assert!((view.offset - travel).abs() < 1e-9);
		assert!((view.scroll_x - reverse_x - 80.0).abs() < 1e-9);
	}

	#[test]
	fn wheel_is_immediate_without_motion_and_cancels_for_precise_goto_and_thumb_drag() {
		let mut app = app();
		let travel = 3.0 * app.view.get(&app.doc).expect("mounted").row_h();
		let mut host = *app.doc.host_config();
		host.prefs.smooth_scroll = false;
		app.doc.set_host_config(host);
		wheel(&mut app, 20.0, 40.0, false);
		assert!((app.view.get(&app.doc).expect("mounted").offset - travel).abs() < 1e-9);
		host.prefs.smooth_scroll = true;
		app.doc.set_host_config(host);
		wheel(&mut app, 80.0, 40.0, false);
		wheel(&mut app, 7.0, 5.0, true);
		let direct = app.view.get(&app.doc).expect("mounted").offset;
		frame(&mut app, 32.0);
		assert_eq!(app.view.get(&app.doc).expect("mounted").offset, direct);
		wheel(&mut app, 80.0, 40.0, false);
		app.view.with(&mut app.doc, |doc, v| v.goto(doc, 0));
		let view = app.view.get(&app.doc).expect("mounted");
		assert!(!view.wheel_x.active() && !view.wheel_y.active());
		wheel(&mut app, 80.0, 40.0, false);
		let bar_el = app.view.get(&app.doc).expect("mounted").bar_el;
		let rect = app.doc.rect(bar_el).raw();
		let geometry = rail::geometry(&mut app.doc, bar_el).expect("a rail");
		let (top, len) = geometry.thumb.expect("scrollbar");
		let (x, y) = (rect.x + rect.w * 0.5, top + len * 0.5);
		app.doc.handle_input(InputEvent::PointerDown {
			x,
			y,
			button: PointerButton::Primary,
			clicks: 1,
			pointer: Pointer::default(),
			mods: Default::default(),
		});
		assert!(rail::held(&app.doc, bar_el));
		app.doc.handle_input(InputEvent::PointerMove {
			x,
			y: y + 30.0,
			pointer: Pointer::default(),
			mods: Default::default(),
		});
		app.doc.handle_input(InputEvent::PointerUp {
			x,
			y: y + 30.0,
			button: PointerButton::Primary,
			pointer: Pointer::default(),
			mods: Default::default(),
		});
		let dragged = app.view.get(&app.doc).expect("mounted").offset;
		assert!(dragged > 0.0, "the thumb drag moves the view");
		for now in (48..=400).step_by(16) {
			frame(&mut app, f64::from(now));
		}
		assert_eq!(app.view.get(&app.doc).expect("mounted").offset, dragged);
		wheel(&mut app, 80.0, 40.0, false);
		app.view.with(&mut app.doc, |doc, v| {
			v.set_bytes(doc, Arc::from(vec![0u8; ROW * 50]), Wake::Noop);
		});
		let view = app.view.get(&app.doc).expect("mounted");
		assert!(!view.wheel_x.active() && !view.wheel_y.active());
	}

	#[test]
	fn rows_format_offsets_bytes_and_ascii() {
		let bytes = b"Hello world\n\0\0\0\0tail";
		let cols = Columns::for_len(bytes.len() as u64);
		let (mut s, mut spans) = (String::new(), SmallVec::new());
		format_row(&bytes[..16], 0, cols, &mut s, &mut spans);
		assert_eq!(
			s,
			"00000000  48 65 6c 6c 6f 20 77 6f  72 6c 64 0a 00 00 00 00   Hello world..... "
		);
		assert_eq!(s.len() as u32, cols.width());
		format_row(&bytes[16..], 16, cols, &mut s, &mut spans);
		// A short last row keeps the ASCII gutter aligned.
		assert!(s.starts_with("00000010  74 61 69 6c "));
		assert_eq!(s.find("tail"), Some(cols.ascii(0) as usize));
		assert!(s.ends_with(" tail "));
		assert!(spans.is_sorted_by(|a, b| a.1 <= b.1));
	}

	#[test]
	fn byte_ink_matches_in_both_columns_across_the_hex_gap() {
		let bytes = [0, b'\t', b'\n', b' ', b'.', b'~', 0x7f, 0x80, 0xff, 0];
		let cols = Columns::for_len(bytes.len() as u64);
		let (mut text, mut spans) = (String::new(), SmallVec::new());
		format_row(&bytes, 16, cols, &mut text, &mut spans);

		let ink_at = |col| {
			spans
				.iter()
				.find(|&&(_, start, end)| (start..end).contains(&col))
				.map_or(ink::FG, |s| s.0)
		};
		let expected = [
			ink::HEX_NULL,
			ink::HEX_CONTROL,
			ink::HEX_CONTROL,
			ink::FG,
			ink::FG,
			ink::FG,
			ink::HEX_CONTROL,
			ink::HEX_HIGH,
			ink::HEX_HIGH,
			ink::HEX_NULL,
		];
		for (i, color) in expected.into_iter().enumerate() {
			let i = i as u32;
			assert_eq!(ink_at(cols.hex(i)), color, "hex byte {i}");
			assert_eq!(ink_at(cols.hex(i) + 1), color, "second hex digit of byte {i}");
			assert_eq!(ink_at(cols.ascii(i)), color, "decoded byte {i}");
		}
		assert_eq!(ink_at(cols.hex(10)), ink::FG, "last-row padding is not a byte");
		assert_eq!(&text[cols.ascii(0) as usize..], "... .~.... ");
	}

	#[test]
	fn offset_digits_grow_past_four_gigabytes() {
		assert_eq!(Columns::for_len(0).digits, 8);
		assert_eq!(Columns::for_len(1 << 32).digits, 8);
		assert_eq!(Columns::for_len((1 << 32) + 1).digits, 9);
	}

	#[test]
	fn columns_map_both_ways() {
		let c = Columns { digits: 8 };
		assert_eq!(c.hex(0), 10);
		assert_eq!(c.hex(7), 31);
		assert_eq!(c.hex(8), 35, "the gap after eight bytes");
		assert_eq!(c.ascii(0), 61);
		for i in 0..16 {
			assert_eq!(c.byte_at(f64::from(c.hex(i)) + 0.5), Some((i, false)));
			assert_eq!(c.byte_at(f64::from(c.hex(i)) + 1.5), Some((i, true)));
			assert_eq!(c.byte_at(f64::from(c.ascii(i)) + 0.2), Some((i, false)));
		}
		assert_eq!(c.byte_at(3.0), None, "over the offset");
	}

	#[test]
	fn patterns_read_hex_bytes_or_text() {
		assert_eq!(Pattern::parse("48 65", false).map(|p| p.bytes), Some(vec![0x48, 0x65]));
		assert_eq!(Pattern::parse("0x4865", false).map(|p| p.bytes), Some(vec![0x48, 0x65]));
		let text = Pattern::parse("cafe", false).expect("text");
		assert_eq!((text.bytes.as_slice(), text.fold), (&b"cafe"[..], true));
		let hay = b"xx CAFE yy cafe";
		assert_eq!(text.find(hay, 0), Some(3));
		assert_eq!(text.find(hay, 4), Some(11));
		assert_eq!(text.rfind(hay, 11), Some(3));
		let exact = Pattern::parse("cafe", true).expect("text");
		assert_eq!(exact.find(hay, 0), Some(11));
	}
}
