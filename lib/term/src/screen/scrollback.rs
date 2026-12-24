//! The scrollback's storage: a hot tail of recent lines kept as they are and
//! cold pages of older lines kept packed ([`super::pack`]) and compressed, on
//! packer threads ([`super::packer`]).
//!
//! A [`Line`] costs 24 bytes a cell in memory; a packed page of ordinary
//! output costs about one, so a long scrollback stays small.
//! Reading a cold line (scrolling back, selecting) unpacks its page once and
//! keeps it unpacked while it is among the [`OPEN_PAGES`] most recently read
//! ([`Scrollback::trim_open`] packs the others again); changing one unpacks
//! it for good until it is sealed again. Passes over every line (finding,
//! marking, renumbering hyperlinks) take a page at a time
//! ([`Scrollback::visit`], [`Scrollback::for_each_mut`]), so they never hold
//! the scrollback unpacked, and moving every line elsewhere (a resize
//! rewrapping them, a restore prepending to them) drains a page at a time
//! ([`Scrollback::into_lines`]); [`Scrollback::clear`] gives all of its
//! storage back. Every page holds [`PAGE`] lines; the first may have lost
//! its oldest ones to the scrollback limit (`skip`).
//!
//! A page also notes its [`Landmarks`], the lines that anchor surfaces or
//! carry prompt bars, and snapshots carry them: lines leave through
//! [`Scrollback::drop_front`] without being unpacked, and a restore finds
//! what the screen indexes on the side ([`Scrollback::landmarks`]) by
//! unpacking only the pages with a prompt bar. The exit statuses of those
//! bars, which packed lines leave out ([`super::pack`]), are among the
//! landmarks too, and go back on the bars as a page unpacks.
//!
//! Sealing a page visits only the pages that need it: those unpacked beyond
//! the [`OPEN_PAGES`] most recently read and those whose packing is still
//! out, so the cost of a seal does not grow with the length of the
//! scrollback.

use std::{
	cell::{OnceCell, RefCell},
	collections::VecDeque,
	ops::Range,
};

use prost::{Message as _, encoding::encoded_len_varint};

use super::{
	marks::SnapshotPage,
	pack::{self, Codec, Corrupt},
	packer::{Buffer, Packed},
};
use crate::{
	cell::{Cell, Line},
	pb::term as pb,
	prompt_bar::RowBar,
	surface::SurfaceId,
};

/// Lines per cold page.
pub(crate) const PAGE: usize = 128;
/// Recent lines kept unpacked (the tail holds up to `HOT + PAGE`, or
/// `HOT + BURST_PAGES * PAGE` once streaming past `BURST_PAGES` cold pages).
const HOT: usize = 128;
/// Cold pages sealed together once a scrollback is in a streaming burst,
/// amortizing packer wakeups without enlarging small scrollbacks.
const BURST_PAGES: usize = 4;
/// Cold pages already present before switching from 1-page to [`BURST_PAGES`]
/// sealing (keeps small scrollbacks under ~1,000 lines tightly paged).
const BURST_THRESHOLD: usize = 8;
/// Pages' worth of returned cell buffers kept for rows scrolling in at most
/// (see [`Scrollback::push_back`]).
const SPARE_PAGES: usize = 10;
/// Cold pages kept unpacked once read, the most recently read ones: a tall
/// viewport spans two or three, the rest cover scrolling back and forth, a
/// search's hits and a selection's ends, while an idle pane scrolled through
/// cannot grow back to its whole uncompressed size.
const OPEN_PAGES: usize = 16;

/// The lines of a page that the screen indexes on the side (surface
/// anchors, prompt bars) and whether any line may carry an OSC 8 hyperlink,
/// by index within the page, ascending: what a page tells without being
/// unpacked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Landmarks {
	/// Lines anchoring a surface, with it.
	anchors:   Box<[(u8, SurfaceId)]>,
	/// Lines with a prompt bar above them.
	bars:      Box<[u8]>,
	/// Those of them whose command finished, with its exit status.
	statuses:  Box<[(u8, i32)]>,
	/// Whether any line of the page may contain a non-zero hyperlink id
	/// (in-memory only; restored snapshots default conservatively to `true`).
	has_links: bool,
}

impl Landmarks {
	/// The landmarks among `lines`, gathered in a single pass.
	fn of(lines: &[Line]) -> Self {
		let mut anchors = Vec::new();
		let mut bars = Vec::new();
		let mut statuses = Vec::new();
		let mut has_links = false;
		for (at, line) in (0u8..).zip(lines) {
			has_links |= line.has_links();
			if let Some(surface) = line.surface {
				anchors.push((at, surface));
			}
			if let Some(bar) = &line.bar {
				bars.push(at);
				if let Some(status) = bar.status() {
					statuses.push((at, status));
				}
			}
		}
		Self {
			anchors: anchors.into_boxed_slice(),
			bars: bars.into_boxed_slice(),
			statuses: statuses.into_boxed_slice(),
			has_links,
		}
	}
}

impl From<&Landmarks> for pb::Landmarks {
	fn from(l: &Landmarks) -> Self {
		Self {
			anchors:  l
				.anchors
				.iter()
				.map(|&(line, key)| pb::landmarks::Anchor { line: line.into(), surface: key.get() })
				.collect(),
			bars:     l.bars.iter().copied().map(u32::from).collect(),
			statuses: l
				.statuses
				.iter()
				.map(|&(line, status)| pb::BarStatus { line: line.into(), status })
				.collect(),
		}
	}
}

impl TryFrom<pb::Landmarks> for Landmarks {
	type Error = Corrupt;

	/// Refuses a line past the page, lines out of order, a surface handle of
	/// 0 and a status for a line without a bar.
	fn try_from(m: pb::Landmarks) -> Result<Self, Corrupt> {
		let line = |v: u32| {
			u8::try_from(v)
				.ok()
				.filter(|&at| usize::from(at) < PAGE)
				.ok_or(Corrupt)
		};
		let anchors: Box<[(u8, SurfaceId)]> = m
			.anchors
			.into_iter()
			.map(|a| Ok((line(a.line)?, SurfaceId::new(a.surface).ok_or(Corrupt)?)))
			.collect::<Result<_, Corrupt>>()?;
		let bars: Box<[u8]> = m.bars.into_iter().map(line).collect::<Result<_, _>>()?;
		let statuses: Box<[(u8, i32)]> = m
			.statuses
			.into_iter()
			.map(|s| Ok((line(s.line)?, s.status)))
			.collect::<Result<_, Corrupt>>()?;
		let ascending = anchors.is_sorted_by(|a, b| a.0 < b.0)
			&& bars.is_sorted_by(|a, b| a < b)
			&& statuses.is_sorted_by(|a, b| a.0 < b.0);
		if !ascending
			|| statuses
				.iter()
				.any(|(at, _)| bars.binary_search(at).is_err())
		{
			return Err(Corrupt);
		}
		Ok(Self { anchors, bars, statuses, has_links: true })
	}
}

/// What a line holds that the screen indexes on the side, as
/// [`Scrollback::landmarks`] reports it.
pub(crate) enum Landmark<'a> {
	/// The line anchors this surface.
	Anchor(SurfaceId),
	/// This prompt bar is drawn above the line.
	Bar(&'a RowBar),
}

/// A cold page.
#[derive(Clone, Debug, Default)]
struct Page {
	/// The packed lines; `None` once they changed while unpacked.
	packed:        Option<Packed>,
	/// The unpacked lines, while someone looks at them.
	lines:         OnceCell<Vec<Line>>,
	/// The packed lines' landmarks; `None` when unknown (a page restored
	/// from a snapshot written before they were saved).
	landmarks:     Option<Landmarks>,
	/// Whether packed hyperlink ids on this cold page were invalidated by a
	/// full-pool scrollback clear (`compact_hyperlinks(false, ...)`). Any read,
	/// snapshot save, or `remove_pages` strips link ids lazily, turning
	/// full-pool scrollback clears from O(pages * bytes) into O(pages).
	links_cleared: bool,
}

impl Page {
	/// A page packing `lines`.
	fn new(lines: Vec<Line>) -> Self {
		let landmarks = Some(Landmarks::of(&lines));
		Self {
			packed: Some(Packed::lines(lines)),
			lines: OnceCell::new(),
			landmarks,
			links_cleared: false,
		}
	}

	/// The surface line `index` anchors, unpacking only a page whose
	/// landmarks are unknown.
	fn anchor(&self, index: usize) -> Option<SurfaceId> {
		match (self.lines.get(), &self.landmarks) {
			(None, Some(known)) => known
				.anchors
				.iter()
				.find(|(at, _)| usize::from(*at) == index)
				.map(|(_, key)| *key),
			_ => self.lines()[index].surface,
		}
	}

	/// The page's lines, unpacked on first use. A page that fails to
	/// unpack (a corrupt snapshot) reads as blank lines.
	fn lines(&self) -> &[Line] {
		self.lines.get_or_init(|| self.unpack())
	}

	/// The packed lines, decoded, with the exit statuses their landmarks
	/// keep for their bars (blank lines for a page that does not unpack).
	fn unpack(&self) -> Vec<Line> {
		let _span = tracing::trace_span!("scrollback_unpack").entered();
		self
			.packed
			.as_ref()
			.and_then(|p| {
				let mut lines = p
					.decode_lines()
					.inspect_err(|e| {
						tracing::warn!(error = %e, "cannot decode scrollback page");
					})
					.ok()?;
				if self.links_cleared {
					for line in &mut lines {
						if line.has_links() {
							for cell in line.cells_mut() {
								if cell.link() != 0 {
									cell.set_link(0);
								}
							}
							line.set_has_links(false);
						}
					}
				}
				let statuses = self.landmarks.iter().flat_map(|known| {
					known
						.statuses
						.iter()
						.map(|&(at, status)| (usize::from(at), status))
				});
				pack::set_bar_statuses(&mut lines, statuses)
					.inspect_err(|e| {
						tracing::warn!(error = %e, "scrollback page statuses miss its bars");
					})
					.ok()?;
				Some(lines)
			})
			.filter(|lines| {
				if lines.len() != PAGE {
					tracing::warn!(lines = lines.len(), "invalid scrollback page length");
				}
				lines.len() == PAGE
			})
			.unwrap_or_else(|| vec![Line::default(); PAGE])
	}

	/// The lines, unpacked unless they already are.
	fn into_lines(mut self) -> Vec<Line> {
		self.lines.take().unwrap_or_else(|| self.unpack())
	}

	/// The lines, unpacked for changing.
	fn lines_mut(&mut self) -> &mut Vec<Line> {
		self.lines();
		self.packed = None;
		self.lines.get_mut().expect("unpacked just now")
	}

	/// Packs changed lines and drops unpacked ones; true when the page went
	/// back to the packers.
	fn seal(&mut self) -> bool {
		if let Some(lines) = self.lines.take()
			&& self.packed.is_none()
		{
			*self = Self::new(lines);
			return true;
		}
		false
	}

	/// The page as snapshots store it: its lines deflated, packing changed
	/// ones on the way, and their landmarks, unpacking the page only when
	/// those are unknown.
	fn save(&self) -> (Box<[u8]>, pb::Landmarks) {
		let bytes = match (&self.packed, self.lines.get()) {
			(Some(packed), _) => packed.deflated(self.links_cleared),
			(None, Some(lines)) => pack::pack_lines(lines),
			(None, None) => pack::pack_lines(&[]),
		};
		let landmarks = match (self.lines.get(), &self.landmarks) {
			(Some(lines), _) => (&Landmarks::of(lines)).into(),
			(None, Some(known)) => known.into(),
			(None, None) => (&Landmarks::of(&self.unpack())).into(),
		};
		(bytes, landmarks)
	}
}

/// Pops [`PAGE`] lines from the front of `hot` into a pre-sized `Vec`,
/// avoiding `VecDeque::drain` back-shifting the remaining hot tail.
fn take_page(hot: &mut VecDeque<Line>) -> Vec<Line> {
	let n = hot.len().min(PAGE);
	let mut page = Vec::with_capacity(n);
	for _ in 0..n {
		if let Some(line) = hot.pop_front() {
			page.push(line);
		}
	}
	page
}

/// A line count on the wire.
fn wire_size(v: usize) -> u32 {
	u32::try_from(v).unwrap_or(u32::MAX)
}

/// The encoded bytes of a `History` field whose value takes `value` bytes:
/// its one-byte tag too.
const fn field_len(value: usize) -> usize {
	1 + value
}

/// The encoded bytes of a `bytes` value of `len`: its length prefix too.
const fn bytes_len(len: usize) -> usize {
	encoded_len_varint(len as u64) + len
}

/// The encoded bytes of a repeated `BarStatus` field holding `statuses`.
fn statuses_len(statuses: &[pb::BarStatus]) -> usize {
	statuses
		.iter()
		.map(|s| field_len(bytes_len(s.encoded_len())))
		.sum()
}

/// Notes the page `name` as the most recently read of the unpacked `open`
/// ones, oldest first.
fn touch(open: &mut VecDeque<u64>, name: u64) {
	if open.back() == Some(&name) {
		return;
	}
	if let Some(at) = open.iter().rposition(|&n| n == name) {
		open.remove(at);
	}
	open.push_back(name);
}

/// The page named `name` (see [`Scrollback::base`]), if still kept.
fn page_mut(pages: &mut VecDeque<Page>, base: u64, name: u64) -> Option<&mut Page> {
	pages.get_mut(usize::try_from(name.checked_sub(base)?).ok()?)
}

/// Scrollback lines, oldest first (see the module docs).
#[derive(Clone, Debug, Default)]
pub(crate) struct Scrollback {
	/// Cold pages, oldest first.
	pages:   VecDeque<Page>,
	/// Lines of the first page already dropped.
	skip:    usize,
	/// Recent lines, unpacked.
	hot:     VecDeque<Line>,
	/// Blank cell buffers of packed lines, for rows scrolling in
	/// ([`Scrollback::spare`]).
	spares:  Vec<Buffer>,
	/// The number of `pages[0]` counting every page ever dropped from the
	/// front: pages are named by these numbers below, which stay valid as
	/// the front moves. A name past the end (a page popped from the back) is
	/// stale and skipped.
	base:    u64,
	/// Pages whose packer answer is not collected yet, oldest first.
	pending: VecDeque<u64>,
	/// Pages unpacked, the least recently read first (see [`OPEN_PAGES`]).
	open:    RefCell<VecDeque<u64>>,
}

impl Scrollback {
	/// An empty scrollback.
	pub(crate) const fn new() -> Self {
		Self {
			pages:   VecDeque::new(),
			skip:    0,
			hot:     VecDeque::new(),
			spares:  Vec::new(),
			base:    0,
			pending: VecDeque::new(),
			open:    RefCell::new(VecDeque::new()),
		}
	}

	/// Page `page`'s lines, noting the page as the most recently read.
	fn read(&self, page: usize) -> &[Line] {
		let p = &self.pages[page];
		touch(&mut self.open.borrow_mut(), self.base + page as u64);
		p.lines()
	}

	/// Page `page`'s lines for changing, noting the page as the most
	/// recently read.
	fn write(&mut self, page: usize) -> &mut Vec<Line> {
		let p = &mut self.pages[page];
		touch(self.open.get_mut(), self.base + page as u64);
		p.lines_mut()
	}

	/// Seals the unpacked pages beyond the [`OPEN_PAGES`] most recently read,
	/// as a new page does: reads only note pages, so whoever holds the
	/// scrollback for changing calls this to bound what they unpacked.
	pub(crate) fn trim_open(&mut self) {
		let open = self.open.get_mut();
		let excess = open.len().saturating_sub(OPEN_PAGES);
		for name in open.drain(..excess) {
			if let Some(p) = page_mut(&mut self.pages, self.base, name)
				&& p.seal()
			{
				self.pending.push_back(name);
			}
		}
	}

	/// A blank row of `cols` default cells in a packed line's buffer, when
	/// the packer has returned one that wide.
	pub(crate) fn spare(&mut self, cols: usize) -> Option<Line> {
		loop {
			while let Some((cells, dirty)) = self.spares.pop() {
				if cells.len() == cols {
					return Some(Line::from_buffer(cells, dirty));
				}
			}
			// Out of buffers between two sealed pages: the oldest page in
			// flight may be back already.
			if !self.reclaim_oldest() {
				return None;
			}
		}
	}

	/// Reuses a row consumed directly from the hot tail (streaming command
	/// capture) as a spare, just like a row the packer handed back.
	pub(crate) fn recycle(&mut self, line: Line) {
		self.spares.push(line.into_buffer());
	}

	/// Takes back the buffers of the oldest page in flight if the packer is
	/// done with it; false when there is none or it is still packing.
	fn reclaim_oldest(&mut self) -> bool {
		let Some(&name) = self.pending.front() else {
			return false;
		};
		if let Some(packed) =
			page_mut(&mut self.pages, self.base, name).and_then(|p| p.packed.as_mut())
		{
			let Some(returned) = packed.poll() else {
				return false;
			};
			self.spares.extend(returned);
		}
		self.pending.pop_front();
		true
	}

	/// Bytes the scrollback holds in memory, about: the cold pages' compressed
	/// bytes, the lines kept unpacked (the hot tail, cold pages being read)
	/// and the spare cell buffers. A page whose job still packs it counts
	/// nothing yet. A pass over the pages that unpacks none.
	pub(crate) fn footprint(&self) -> usize {
		let line = |l: &Line| size_of::<Line>() + l.heap_bytes();
		let pages: usize = self
			.pages
			.iter()
			.map(|p| {
				let packed = p.packed.as_ref().and_then(Packed::packed_len);
				let open = p
					.lines
					.get()
					.map_or(0, |lines| lines.iter().map(line).sum());
				packed.unwrap_or(0) + open
			})
			.sum();
		let hot: usize = self.hot.iter().map(line).sum();
		let spares: usize = self
			.spares
			.iter()
			.map(|(cells, _)| cells.capacity() * size_of::<Cell>())
			.sum();
		pages + hot + spares
	}

	/// Lines in the cold pages.
	const fn cold(&self) -> usize {
		(self.pages.len() * PAGE).saturating_sub(self.skip)
	}

	/// Lines kept.
	pub(crate) const fn len(&self) -> usize {
		self.cold() + self.hot.len()
	}

	/// Line `index` (0 is the oldest).
	pub(crate) fn get(&self, index: usize) -> Option<&Line> {
		let cold = self.cold();
		if index < cold {
			let at = index + self.skip;
			return Some(&self.read(at / PAGE)[at % PAGE]);
		}
		self.hot.get(index - cold)
	}

	/// Line `index` for changing; a cold one's page stays unpacked until it
	/// is sealed again.
	pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut Line> {
		let cold = self.cold();
		if index < cold {
			let at = index + self.skip;
			return Some(&mut self.write(at / PAGE)[at % PAGE]);
		}
		self.hot.get_mut(index - cold)
	}

	/// Appends the newest line, sealing one or [`BURST_PAGES`] cold pages once
	/// the hot tail reaches its threshold.
	pub(crate) fn push_back(&mut self, line: Line) {
		self.hot.push_back(line);
		let batch = if self.pages.len() >= BURST_THRESHOLD {
			BURST_PAGES
		} else {
			1
		};
		if self.hot.len() >= HOT + batch * PAGE {
			self.seal_hot(batch);
		}
	}

	/// Seals `count` pages from the front of `hot` and submits them together to
	/// the packer thread.
	fn seal_hot(&mut self, count: usize) {
		self.trim_open();
		let in_flight = self.pending.len();
		let (pages, spares) = (&mut self.pages, &mut self.spares);
		self.pending.retain(|&name| {
			let Some(packed) = page_mut(pages, self.base, name).and_then(|p| p.packed.as_mut()) else {
				return false;
			};
			let Some(returned) = packed.poll() else {
				return true;
			};
			spares.extend(returned);
			false
		});
		// Keep enough spare buffers to cover the next burst without hoarding
		// unused cell allocations across the scrollback.
		let spare_cap = (in_flight.min(2) + count + 1).min(SPARE_PAGES) * PAGE;
		self.spares.truncate(spare_cap);
		if count == 1 {
			let page = take_page(&mut self.hot);
			let mut page = Page::new(page);
			if let Some(returned) = page.packed.as_mut().and_then(Packed::poll) {
				self.spares.extend(returned);
				self.spares.truncate(spare_cap);
			} else {
				self.pending.push_back(self.base + self.pages.len() as u64);
			}
			self.pages.push_back(page);
			return;
		}
		let mut raw_pages = Vec::with_capacity(count);
		let mut landmarks = Vec::with_capacity(count);
		for _ in 0..count {
			let page = take_page(&mut self.hot);
			landmarks.push(Some(Landmarks::of(&page)));
			raw_pages.push(page);
		}
		for (mut packed, marks) in Packed::batch(raw_pages).into_iter().zip(landmarks) {
			if let Some(returned) = packed.poll() {
				self.spares.extend(returned);
			} else {
				self.pending.push_back(self.base + self.pages.len() as u64);
			}
			self.pages.push_back(Page {
				packed:        Some(packed),
				lines:         OnceCell::new(),
				landmarks:     marks,
				links_cleared: false,
			});
		}
		self.spares.truncate(spare_cap);
	}

	/// Removes the oldest line.
	pub(crate) fn pop_front(&mut self) -> Option<Line> {
		if self.pages.is_empty() {
			return self.hot.pop_front();
		}
		let line = self.read(0)[self.skip].clone();
		self.advance_front();
		Some(line)
	}

	/// Removes the oldest line, returning the surface it anchored: a
	/// [`Scrollback::pop_front`] that unpacks no page for the line itself.
	pub(crate) fn drop_front(&mut self) -> Option<SurfaceId> {
		if self.pages.is_empty() {
			return self.hot.pop_front()?.surface;
		}
		if self.pages[0].landmarks.is_none() {
			// The landmarks of a page from an older snapshot are only known
			// unpacked.
			self.read(0);
		}
		let anchor = self.pages[0].anchor(self.skip);
		self.advance_front();
		anchor
	}

	/// Steps past the first cold page's oldest line.
	fn advance_front(&mut self) {
		self.skip += 1;
		if self.skip == PAGE {
			self.pages.pop_front();
			self.base += 1;
			self.skip = 0;
		}
	}

	/// Removes the newest line.
	pub(crate) fn pop_back(&mut self) -> Option<Line> {
		if self.hot.is_empty()
			&& let Some(mut page) = self.pages.pop_back()
		{
			let skip = if self.pages.is_empty() {
				std::mem::take(&mut self.skip)
			} else {
				0
			};
			let lines = std::mem::take(page.lines_mut());
			self.hot.extend(lines.into_iter().skip(skip));
		}
		self.hot.pop_back()
	}

	/// Where line `index` sits in its page: the lines after it start a
	/// page when this is `PAGE - 1`.
	pub(crate) const fn slot(&self, index: usize) -> usize {
		(index + self.skip) % PAGE
	}

	/// Takes out up to `count` whole cold pages from line `index` on, as
	/// they are packed, and moves the lines after them up; nothing when
	/// `index` does not start a page. Their landmarks go unreported: the
	/// caller takes out only pages without any (`screen/elide.rs`).
	pub(crate) fn remove_pages(&mut self, index: usize, count: usize) -> Vec<Packed> {
		let at = index + self.skip;
		let first = at / PAGE;
		let count = count.min(self.pages.len().saturating_sub(first));
		if !at.is_multiple_of(PAGE) || count == 0 {
			return Vec::new();
		}
		// Page names past the gap move down with their pages; names inside
		// it go with theirs.
		let (from, to) = (self.base + first as u64, self.base + (first + count) as u64);
		let renamed = |name: u64| match name {
			n if n < from => Some(n),
			n if n < to => None,
			n => Some(n - count as u64),
		};
		self.pending = self.pending.iter().filter_map(|&n| renamed(n)).collect();
		let open = self.open.get_mut();
		*open = open.iter().filter_map(|&n| renamed(n)).collect();
		self
			.pages
			.drain(first..first + count)
			.map(|mut page| {
				if page.links_cleared {
					return Packed::here(page.into_lines());
				}
				match page.packed.take() {
					Some(packed) => packed,
					None => Packed::here(page.into_lines()),
				}
			})
			.collect()
	}

	/// Forgets every line, releasing the storage they took (pages, the hot
	/// tail's and the queues' capacity, the spare cell buffers).
	pub(crate) fn clear(&mut self) {
		*self = Self { base: self.base + self.pages.len() as u64, ..Self::new() };
	}

	/// Gives back the capacity lines that left no longer need (after many
	/// were dropped from the front).
	pub(crate) fn shrink_to_fit(&mut self) {
		self.pages.shrink_to_fit();
		self.hot.shrink_to_fit();
		self.pending.shrink_to_fit();
	}

	/// Calls `f` with the index of every line anchoring a surface or carrying
	/// a prompt bar, and which, oldest first: what a restore indexes on the
	/// side. A cold page is decoded for it (and for it only, when not
	/// unpacked already) when it has a bar, whose value only its lines hold,
	/// or when its landmarks are unknown, which it learns on the way.
	pub(crate) fn landmarks(&mut self, mut f: impl FnMut(usize, Landmark<'_>)) {
		/// Reports `line`'s landmarks as line `index`'s.
		fn report(f: &mut impl FnMut(usize, Landmark<'_>), index: usize, line: &Line) {
			if let Some(key) = line.surface {
				f(index, Landmark::Anchor(key));
			}
			if let Some(bar) = &line.bar {
				f(index, Landmark::Bar(bar));
			}
		}
		let skip = self.skip;
		for (i, page) in self.pages.iter_mut().enumerate() {
			let from = if i == 0 { skip } else { 0 };
			let index = |at: usize| i * PAGE + at - skip;
			if page.lines.get().is_none()
				&& let Some(known) = &page.landmarks
				&& known.bars.is_empty()
			{
				for &(at, key) in &known.anchors {
					let at = usize::from(at);
					if at >= from {
						f(index(at), Landmark::Anchor(key));
					}
				}
				continue;
			}
			let decoded;
			let lines = if let Some(lines) = page.lines.get() {
				lines
			} else {
				decoded = page.unpack();
				page
					.landmarks
					.get_or_insert_with(|| Landmarks::of(&decoded));
				&decoded
			};
			for (at, line) in lines.iter().enumerate().skip(from) {
				report(&mut f, index(at), line);
			}
		}
		let cold = self.cold();
		for (at, line) in self.hot.iter().enumerate() {
			report(&mut f, cold + at, line);
		}
	}

	/// Every line, oldest first, each cold page unpacked only when the
	/// iterator reaches it and freed when it moves on: moving a long
	/// scrollback elsewhere (a resize rewrapping it, a restore prepending to
	/// it) never holds it all unpacked.
	pub(crate) fn into_lines(self) -> impl Iterator<Item = Line> {
		let skip = self.skip;
		self
			.pages
			.into_iter()
			.enumerate()
			.flat_map(move |(i, page)| {
				page
					.into_lines()
					.into_iter()
					.skip(if i == 0 { skip } else { 0 })
			})
			.chain(self.hot)
	}

	/// The index of the newest line matching `pred`
	/// ([`Scrollback::rposition_in`]).
	pub(crate) fn rposition(&self, pred: impl FnMut(&Line) -> bool) -> Option<usize> {
		self.rposition_in(0..self.len(), pred)
	}

	/// The index of the newest line among those at `range` matching `pred`.
	/// Like [`Scrollback::visit`] it decodes a cold page not unpacked already
	/// for the search only, and it stops at the first match, so a match near
	/// the end costs a page at most.
	pub(crate) fn rposition_in(
		&self,
		range: Range<usize>,
		mut pred: impl FnMut(&Line) -> bool,
	) -> Option<usize> {
		let cold = self.cold();
		let hot = |index: usize| index.saturating_sub(cold).min(self.hot.len());
		let (from, to) = (hot(range.start), hot(range.end));
		if from < to
			&& let Some(at) = self.hot.range(from..to).rposition(&mut pred)
		{
			return Some(cold + from + at);
		}
		// Where the range's cold lines sit among the pages' slots.
		let (start, end) = (range.start.min(cold) + self.skip, range.end.min(cold) + self.skip);
		if start >= end {
			return None;
		}
		let pages = self.pages.iter().enumerate();
		for (i, page) in pages.take(end.div_ceil(PAGE)).skip(start / PAGE).rev() {
			let from = start.saturating_sub(i * PAGE);
			let to = (end - i * PAGE).min(PAGE);
			let found = match page.lines.get() {
				Some(lines) => lines[from..to].iter().rposition(&mut pred),
				None => page.unpack()[from..to].iter().rposition(&mut pred),
			};
			if let Some(at) = found {
				return Some(i * PAGE + from + at - self.skip);
			}
		}
		None
	}

	/// Runs `f` on every line, oldest first; `f` says whether it changed the
	/// line. A cold page not unpacked already is unpacked for it and, when a
	/// line of it changed, packed again on this thread before the next, so
	/// changing a long scrollback through (marking, renumbering hyperlinks)
	/// holds one page of lines at a time.
	#[cfg(test)]
	pub(crate) fn for_each_mut(&mut self, f: impl FnMut(&mut Line) -> bool) {
		self.change(|_| true, f);
	}

	/// Remaps or clears OSC 8 hyperlink ids across the scrollback, oldest
	/// first. Cold [`Codec::Live`] and [`Codec::LiveLz4`] pages whose full line
	/// range is live are rewritten directly in their packed bytes without
	/// decoding into `Vec<Cell>`; link-free cold pages are skipped altogether.
	pub(crate) fn remap_links(&mut self, mut remap_id: impl FnMut(u32) -> u32) {
		fn apply_lines(lines: &mut [Line], remap_id: &mut impl FnMut(u32) -> u32) -> bool {
			let mut any_changed = false;
			for line in lines {
				if !line.has_links() {
					continue;
				}
				let mut any_link = false;
				for cell in line.cells_mut() {
					let old = cell.link();
					if old == 0 {
						continue;
					}
					let new = remap_id(old);
					any_changed |= new != old;
					any_link |= new != 0;
					cell.set_link(new);
				}
				line.set_has_links(any_link);
			}
			any_changed
		}
		let skip = self.skip;
		let mut decode_buf = Vec::new();
		let mut rewrite_buf = Vec::new();
		for (i, page) in self.pages.iter_mut().enumerate() {
			let from = if i == 0 { skip } else { 0 };
			if let Some(lines) = page.lines.get_mut() {
				if apply_lines(&mut lines[from..], &mut remap_id) {
					page.packed = None;
				}
				continue;
			}
			if page.links_cleared
				|| page
					.landmarks
					.as_ref()
					.is_some_and(|known| !known.has_links)
			{
				continue;
			}
			if from == 0
				&& let Some(packed) = &page.packed
			{
				let (bytes, codec) = packed.shared();
				let remapped = match codec {
					Codec::Wire | Codec::Live => {
						pack::remap_live_links_into(&bytes, &mut rewrite_buf, &mut remap_id).ok()
					},
					Codec::WireLz4 | Codec::LiveLz4 => {
						pack::decompress_live_lz4_into(&bytes, &mut decode_buf)
							.and_then(|()| {
								pack::remap_live_links_into(&decode_buf, &mut rewrite_buf, &mut remap_id)
							})
							.ok()
					},
					Codec::Deflate => None,
				};
				if let Some(remapped) = remapped {
					if remapped.changed {
						page.packed = Some(Packed::repack_live(&rewrite_buf, codec));
					}
					if let Some(known) = &mut page.landmarks {
						known.has_links = remapped.has_links;
					}
					continue;
				}
			}
			let mut lines = page.unpack();
			if !apply_lines(&mut lines[from..], &mut remap_id) {
				if let Some(known) = &mut page.landmarks {
					known.has_links = lines[from..].iter().any(Line::has_links);
				}
				continue;
			}
			let landmarks = Some(Landmarks::of(&lines));
			let mut packed = Packed::here(lines);
			let room = (2 * PAGE).saturating_sub(self.spares.len());
			self
				.spares
				.extend(packed.poll().unwrap_or_default().into_iter().take(room));
			*page =
				Page { packed: Some(packed), lines: OnceCell::new(), landmarks, links_cleared: false };
		}
		apply_lines(self.hot.make_contiguous(), &mut remap_id);
	}

	/// Clears every OSC 8 hyperlink id in the scrollback without rewriting
	/// cold packed pages eagerly: unpacked lines and the hot tail are cleared
	/// immediately, while cold pages are flagged `links_cleared` so any later
	/// unpack, snapshot save, or extraction strips their stale link ids.
	pub(crate) fn clear_links(&mut self) {
		fn clear_lines(lines: &mut [Line]) -> bool {
			let mut changed = false;
			for line in lines {
				if !line.has_links() {
					continue;
				}
				for cell in line.cells_mut() {
					if cell.link() != 0 {
						changed = true;
						cell.set_link(0);
					}
				}
				line.set_has_links(false);
			}
			changed
		}
		let skip = self.skip;
		for (i, page) in self.pages.iter_mut().enumerate() {
			let from = if i == 0 { skip } else { 0 };
			if let Some(lines) = page.lines.get_mut() {
				if clear_lines(&mut lines[from..]) {
					page.packed = None;
					page.links_cleared = false;
				}
				if let Some(known) = &mut page.landmarks {
					known.has_links = false;
				}
				continue;
			}
			let may_have_links = page.landmarks.as_ref().is_none_or(|known| known.has_links);
			if may_have_links {
				page.links_cleared = true;
				if let Some(known) = &mut page.landmarks {
					known.has_links = false;
				}
			}
		}
		clear_lines(self.hot.make_contiguous());
	}

	/// Whether any cold page may currently carry OSC 8 hyperlinks.
	pub(crate) fn has_linked_cold_pages(&self) -> bool {
		self.pages.iter().any(|page| {
			if let Some(lines) = page.lines.get() {
				lines.iter().any(Line::has_links)
			} else if page.links_cleared {
				false
			} else {
				page.landmarks.as_ref().is_none_or(|known| known.has_links)
			}
		})
	}

	/// Removes the surface anchors `stray` picks, unpacking only the cold
	/// pages whose landmarks hold one (or are unknown).
	pub(crate) fn drop_anchors(&mut self, stray: impl Fn(SurfaceId) -> bool) {
		self.change(
			|known| known.anchors.iter().any(|&(_, key)| stray(key)),
			|line| {
				let hit = line.surface.is_some_and(&stray);
				if hit {
					line.surface = None;
				}
				hit
			},
		);
	}

	/// [`Scrollback::for_each_mut`] over the hot tail and the cold pages
	/// unpacked already, whose landmarks are unknown or that `touches` picks
	/// by their landmarks.
	fn change(
		&mut self,
		touches: impl Fn(&Landmarks) -> bool,
		mut f: impl FnMut(&mut Line) -> bool,
	) {
		let skip = self.skip;
		let mut apply =
			|lines: &mut [Line]| lines.iter_mut().fold(false, |changed, l| f(l) | changed);
		for (i, page) in self.pages.iter_mut().enumerate() {
			let from = if i == 0 { skip } else { 0 };
			if let Some(lines) = page.lines.get_mut() {
				// Open already (so noted): sealed with the others.
				if apply(&mut lines[from..]) {
					page.packed = None;
				}
				continue;
			}
			if page.landmarks.as_ref().is_some_and(|known| !touches(known)) {
				continue;
			}
			let mut lines = page.unpack();
			if !apply(&mut lines[from..]) {
				continue;
			}
			let landmarks = Some(Landmarks::of(&lines));
			let mut packed = Packed::here(lines);
			let room = (2 * PAGE).saturating_sub(self.spares.len());
			self
				.spares
				.extend(packed.poll().unwrap_or_default().into_iter().take(room));
			*page =
				Page { packed: Some(packed), lines: OnceCell::new(), landmarks, links_cleared: false };
		}
		apply(self.hot.make_contiguous());
	}

	/// Visits every line, oldest first, without keeping pages unpacked: a
	/// cold page not unpacked already is decoded for the visit only.
	pub(crate) fn visit(&self, mut f: impl FnMut(&Line)) {
		let skip = self.skip;
		for (i, page) in self.pages.iter().enumerate() {
			let from = if i == 0 { skip } else { 0 };
			match page.lines.get() {
				Some(lines) => lines[from..].iter().for_each(&mut f),
				None => page.unpack()[from..].iter().for_each(&mut f),
			}
		}
		self.hot.iter().for_each(f);
	}

	/// The scrollback as a snapshot message (its `cols` and `blocks` left for
	/// the caller): the cold pages as they are stored with their landmarks,
	/// then the hot tail as one more page (see [`Scrollback::restore`]).
	pub(crate) fn save(&self) -> pb::History {
		let (pages, landmarks) = self
			.pages
			.iter()
			.map(|page| {
				let (bytes, landmarks) = page.save();
				(bytes.into_vec(), landmarks)
			})
			.unzip();
		pb::History {
			cols: 0,
			skip: wire_size(self.skip),
			pages,
			hot_lines: wire_size(self.hot.len()),
			hot: pack::pack_lines(&self.hot).into_vec(),
			landmarks,
			hot_statuses: pack::bar_statuses(&self.hot),
			blocks: None,
		}
	}

	/// [`Scrollback::save`] of the newest lines only: the hot tail and as
	/// many of the newest cold pages as fit in `cap` encoded bytes with it
	/// (whole pages, so the cost is that of the pages written, not of the
	/// whole scrollback). `cap` counts each field's tag and length too; the
	/// tail is written even when it alone is over `cap`.
	pub(crate) fn save_within(&self, cap: usize) -> pb::History {
		let hot = pack::pack_lines(&self.hot).into_vec();
		let hot_statuses = pack::bar_statuses(&self.hot);
		let fixed = field_len(encoded_len_varint(u64::from(wire_size(self.skip))))
			+ field_len(encoded_len_varint(u64::from(wire_size(self.hot.len()))))
			+ field_len(bytes_len(hot.len()))
			+ statuses_len(&hot_statuses);
		let mut left = cap.saturating_sub(fixed);
		let (mut pages, mut landmarks) = (Vec::new(), Vec::new());
		for page in self.pages.iter().rev() {
			let (bytes, marks) = page.save();
			let cost = field_len(bytes_len(bytes.len())) + field_len(bytes_len(marks.encoded_len()));
			let Some(rest) = left.checked_sub(cost) else {
				break;
			};
			left = rest;
			pages.push(bytes.into_vec());
			landmarks.push(marks);
		}
		pages.reverse();
		landmarks.reverse();
		pb::History {
			cols: 0,
			skip: if pages.len() == self.pages.len() {
				wire_size(self.skip)
			} else {
				0
			},
			pages,
			hot_lines: wire_size(self.hot.len()),
			hot,
			landmarks,
			hot_statuses,
			blocks: None,
		}
	}

	/// [`Scrollback::save`] of the newest lines before line `end` that fit
	/// in `cap` encoded bytes, and the index of the oldest line it holds:
	/// the lines of `end`'s page before `end` as the tail, then as many of
	/// the whole pages before them as fit, as they are stored (so the cost
	/// is that of the pages written). The tail is written even when it alone
	/// is over `cap`, and without a tail one page is, so lines before `end`
	/// always give a page that is not empty.
	pub(crate) fn save_before(&self, end: usize, cap: usize) -> (pb::History, usize) {
		let end = end.min(self.len());
		let cold = self.cold();
		let (tail, mut first): (Vec<&Line>, usize) = if end > cold {
			(self.hot.range(..end - cold).collect(), self.pages.len())
		} else {
			let at = end + self.skip;
			let (page, within) = (at / PAGE, at % PAGE);
			let from = if page == 0 { self.skip } else { 0 };
			let tail = if within > from {
				self.read(page)[from..within].iter().collect()
			} else {
				Vec::new()
			};
			(tail, page)
		};
		let tail_from = end - tail.len();
		let hot = pack::pack_lines(tail.iter().copied()).into_vec();
		let hot_statuses = pack::bar_statuses(tail.iter().copied());
		let fixed = field_len(encoded_len_varint(u64::from(wire_size(self.skip))))
			+ field_len(encoded_len_varint(u64::from(wire_size(tail.len()))))
			+ field_len(bytes_len(hot.len()))
			+ statuses_len(&hot_statuses);
		let mut left = cap.saturating_sub(fixed);
		let (mut pages, mut landmarks) = (Vec::new(), Vec::new());
		while first > 0 {
			let (bytes, marks) = self.pages[first - 1].save();
			let cost = field_len(bytes_len(bytes.len())) + field_len(bytes_len(marks.encoded_len()));
			left = match left.checked_sub(cost) {
				Some(rest) => rest,
				None if tail.is_empty() && pages.is_empty() => 0,
				None => break,
			};
			pages.push(bytes.into_vec());
			landmarks.push(marks);
			first -= 1;
		}
		pages.reverse();
		landmarks.reverse();
		let start = match (pages.is_empty(), first) {
			(true, _) => tail_from,
			(false, 0) => 0,
			(false, page) => page * PAGE - self.skip,
		};
		let history = pb::History {
			cols: 0,
			skip: if first == 0 && !pages.is_empty() {
				wire_size(self.skip)
			} else {
				0
			},
			pages,
			hot_lines: wire_size(tail.len()),
			hot,
			landmarks,
			hot_statuses,
			blocks: None,
		};
		(history, start)
	}

	/// A scrollback [`Scrollback::save`] wrote (its `cols` are the caller's).
	/// Cold pages stay packed until read; those of a snapshot without
	/// landmarks learn theirs in [`Scrollback::landmarks`].
	///
	/// # Errors
	/// When the hot tail does not unpack or its statuses name a line without
	/// a bar, `skip` is past the first page, or the landmarks are not one per
	/// page or name lines out of order, past the page, a surface handle of 0
	/// or a status for a line without a bar.
	pub(crate) fn restore(history: pb::History) -> Result<Self, Corrupt> {
		let skip = usize::try_from(history.skip).map_err(|_| Corrupt)?;
		let count = history.pages.len();
		if skip >= PAGE.max(1) && count > 0 {
			return Err(Corrupt);
		}
		if !history.landmarks.is_empty() && history.landmarks.len() != count {
			return Err(Corrupt);
		}
		let mut landmarks = history.landmarks.into_iter();
		let pages = history
			.pages
			.into_iter()
			.map(|packed| {
				let packed = Some(Packed::new(packed.into_boxed_slice(), Codec::Deflate));
				let landmarks = landmarks.next().map(Landmarks::try_from).transpose()?;
				Ok(Page { packed, lines: OnceCell::new(), landmarks, links_cleared: false })
			})
			.collect::<Result<_, Corrupt>>()?;
		let mut hot = pack::unpack_lines(&history.hot)?;
		if hot.len() != usize::try_from(history.hot_lines).map_err(|_| Corrupt)? {
			return Err(Corrupt);
		}
		pack::set_bar_statuses(&mut hot, pack::status_pairs(&history.hot_statuses))?;
		let skip = if count == 0 { 0 } else { skip };
		let mut out = Self { pages, skip, ..Self::new() };
		for line in hot {
			out.push_back(line);
		}
		Ok(out)
	}

	/// Puts `older` before these lines.
	pub(crate) fn prepend(&mut self, mut older: Self) {
		for line in std::mem::take(self).into_lines() {
			older.push_back(line);
		}
		*self = older;
	}

	/// Puts `older` before these lines without unpacking cold pages when
	/// `older` holds only whole cold pages and `self` starts on a page
	/// boundary; falls back to [`Self::prepend`] otherwise.
	pub(crate) fn prepend_fast(&mut self, mut older: Self) {
		if older.is_empty() {
			return;
		}
		if self.is_empty() {
			*self = older;
			return;
		}
		if self.skip == 0 && older.hot.is_empty() {
			let added = older.pages.len() as u64;
			let old_base = self.base;
			let older_base = older.base;
			// Splice `older.pages` directly ahead of `self.pages` without
			// decoding or re-packing any page.
			older.pages.append(&mut self.pages);
			self.pages = older.pages;
			self.skip = older.skip;
			let new_base = old_base;
			for name in &mut self.pending {
				*name = new_base + added + (*name - old_base);
			}
			for name in older.pending.into_iter().rev() {
				self.pending.push_front(new_base + (name - older_base));
			}
			let open = self.open.get_mut();
			for name in open.iter_mut() {
				*name = new_base + added + (*name - old_base);
			}
			for name in older.open.into_inner().into_iter().rev() {
				open.push_front(new_base + (name - older_base));
			}
			self.trim_open();
			return;
		}
		self.prepend(older);
	}

	/// Whether no lines are stored.
	pub(crate) const fn is_empty(&self) -> bool {
		self.len() == 0
	}

	/// Appends lightweight search pages sharing cold compressed buffers in
	/// O(1) per packed page without decompressing them on the calling thread.
	pub(crate) fn push_snapshot_pages(&self, out: &mut Vec<SnapshotPage>) {
		for (i, page) in self.pages.iter().enumerate() {
			let skip = if i == 0 { self.skip } else { 0 };
			if let Some(packed) = &page.packed {
				let (bytes, codec) = packed.shared();
				out.push(SnapshotPage::Packed { bytes, codec, skip });
			} else if let Some(lines) = page.lines.get() {
				out.push(SnapshotPage::Lines(lines[skip..].to_vec()));
			}
		}
		if !self.hot.is_empty() {
			out.push(SnapshotPage::Lines(self.hot.iter().cloned().collect()));
		}
	}

	/// Detaches a leading prefix of whole cold pages that holds no landmarks
	/// (surfaces or prompt bars), stays strictly below `max_prefix_lines`,
	/// leaves at least `keep_at_least` newest lines in `self`, and ends on a
	/// hard line break (`!wrapped`), unpacking at most the boundary page.
	pub(crate) fn split_cold_prefix(
		&mut self,
		keep_at_least: usize,
		max_prefix_lines: usize,
	) -> Option<Self> {
		let total = self.len();
		let max_detachable = total.saturating_sub(keep_at_least).min(max_prefix_lines);
		if max_detachable < PAGE || self.pages.is_empty() {
			return None;
		}
		let mut max_pages = ((max_detachable + self.skip) / PAGE).min(self.pages.len());
		// Never detach a page carrying landmarks (or unknown landmarks).
		let mut safe = 0;
		while safe < max_pages {
			let Some(known) = &self.pages[safe].landmarks else {
				break;
			};
			if !known.anchors.is_empty() || !known.bars.is_empty() {
				break;
			}
			safe += 1;
		}
		max_pages = safe;
		if max_pages == 0 {
			return None;
		}
		// Find the newest page among `0..max_pages` ending on a hard newline.
		let mut split = 0;
		for count in (1..=max_pages).rev() {
			let lines = self.read(count - 1);
			if lines.last().is_some_and(|line| !line.wrapped) {
				split = count;
				break;
			}
		}
		if split == 0 {
			return None;
		}
		let prefix_skip = self.skip;
		let prefix_base = self.base;
		let pages: VecDeque<Page> = self.pages.drain(..split).collect();
		self.skip = 0;
		self.base += split as u64;
		let cutoff = self.base;
		let mut prefix_pending = VecDeque::new();
		self.pending.retain(|&name| {
			if name < cutoff {
				prefix_pending.push_back(name);
				false
			} else {
				true
			}
		});
		let mut prefix_open = VecDeque::new();
		self.open.get_mut().retain(|&name| {
			if name < cutoff {
				prefix_open.push_back(name);
				false
			} else {
				true
			}
		});
		Some(Self {
			pages,
			skip: prefix_skip,
			hot: VecDeque::new(),
			spares: Vec::new(),
			base: prefix_base,
			pending: prefix_pending,
			open: RefCell::new(prefix_open),
		})
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::{
		cell::{Color, Pen},
		prompt_bar::{BarState, PromptBar},
	};

	/// A one-cell line reading `n`'s last digit.
	fn line(n: usize) -> Line {
		let mut l = Line::blank(1, Color::Default);
		l.cells_mut()[0].set_ch(char::from(b'0' + u8::try_from(n % 10).unwrap_or(0)));
		l.wrapped = n.is_multiple_of(3);
		l
	}

	/// Every line of `sb`, oldest first.
	fn lines(sb: Scrollback) -> Vec<Line> {
		sb.into_lines().collect()
	}

	/// A scrollback holding `lines`, oldest first.
	fn of(lines: Vec<Line>) -> Scrollback {
		let mut sb = Scrollback::new();
		for line in lines {
			sb.push_back(line);
		}
		sb
	}

	#[test]
	fn behaves_like_a_deque_across_page_boundaries() {
		let mut sb = Scrollback::new();
		let mut model: VecDeque<Line> = VecDeque::new();
		for n in 0..(PAGE * 5 + 17) {
			sb.push_back(line(n));
			model.push_back(line(n));
		}
		assert!(sb.pages.len() >= 3, "old lines are paged");
		for _ in 0..(PAGE + 3) {
			assert_eq!(sb.pop_front(), model.pop_front());
		}
		for _ in 0..(HOT + PAGE + 5) {
			assert_eq!(sb.pop_back(), model.pop_back());
		}
		// Reuse a removed tail page's number, modify a cold row, and cross
		// two more seals before saving while packing may still be pending.
		let blue = Pen { bg: Color::Indexed(4), ..Pen::default() };
		sb.get_mut(7).expect("cold row").cells_mut()[0].set_pen(&blue);
		model[7].cells_mut()[0].set_pen(&blue);
		for n in 0..(HOT + 2 * PAGE) {
			sb.push_back(line(n));
			model.push_back(line(n));
		}
		assert_eq!(sb.len(), model.len());
		for (i, expected) in model.iter().enumerate() {
			assert_eq!(sb.get(i), Some(expected));
		}
		sb.for_each_mut(|l| {
			l.wrapped = true;
			true
		});
		for l in &mut model {
			l.wrapped = true;
		}
		let restored = Scrollback::restore(sb.save()).expect("restores");
		assert_eq!(lines(restored), Vec::from(model.clone()));
		assert_eq!(lines(sb), Vec::from(model));
	}

	#[test]
	fn dropping_reports_the_surfaces_lines_anchored() {
		let total = PAGE * 4;
		let key = |n: usize| SurfaceId::new(u32::try_from(n + 1).unwrap_or(1));
		let mut sb = Scrollback::new();
		for n in 0..total {
			let mut l = line(n);
			l.surface = key(n).filter(|_| n.is_multiple_of(7));
			sb.push_back(l);
		}
		// A cold anchor removed in place, then its page sealed again by more
		// lines arriving.
		sb.get_mut(14).expect("cold line").surface = None;
		let mut restored = Scrollback::restore(sb.save()).expect("restores");
		let expected: Vec<_> = (0..total)
			.map(|n| key(n).filter(|_| n.is_multiple_of(7) && n != 14))
			.collect();
		for s in [&mut sb, &mut restored] {
			// Decode restored anchors, release that cache at a seal, then
			// cross another complete page before eviction reaches them.
			assert_eq!(s.get(7).expect("cold anchor").surface, key(7));
			for n in 0..(HOT + 2 * PAGE) {
				s.push_back(line(n));
			}
			let dropped: Vec<_> = (0..total).map(|_| s.drop_front()).collect();
			assert_eq!(dropped, expected);
			let remaining: Vec<_> = (0..(HOT + 2 * PAGE)).map(line).collect();
			assert_eq!(lines(std::mem::take(s)), remaining);
		}
	}

	#[test]
	fn passes_over_every_line_leave_the_pages_packed() {
		let mut sb = Scrollback::new();
		for n in 0..(PAGE * 4) {
			let mut l = line(n);
			l.surface = SurfaceId::new(5).filter(|_| n == PAGE + 3);
			sb.push_back(l);
		}
		let mut restored = Scrollback::restore(sb.save()).expect("restores");
		let packed = |s: &Scrollback| s.pages.iter().all(|p| p.lines.get().is_none());
		let all = lines(sb);
		let mut seen = Vec::new();
		restored.visit(|l| seen.push(l.clone()));
		assert_eq!(seen, all);
		assert!(packed(&restored));
		restored.for_each_mut(|l| {
			l.wrapped = !l.wrapped;
			true
		});
		assert!(packed(&restored), "changed pages are packed again");
		let dropped: Vec<_> = (0..=PAGE + 3).map(|_| restored.drop_front()).collect();
		assert!(packed(&restored), "landmarks tell anchors without unpacking");
		assert_eq!(dropped[PAGE + 3], SurfaceId::new(5));
		let flipped: Vec<bool> = all[PAGE + 4..].iter().map(|l| !l.wrapped).collect();
		let wrapped: Vec<bool> = restored.into_lines().map(|l| l.wrapped).collect();
		assert_eq!(wrapped, flipped);
	}

	#[test]
	fn reading_every_page_leaves_only_the_latest_unpacked_after_a_trim() {
		let total = PAGE * (OPEN_PAGES + 8) + HOT;
		let mut expected: Vec<Line> = (0..total).map(line).collect();
		let mut sb = of(expected.clone());
		assert!(sb.pages.len() > OPEN_PAGES + 4, "more pages than the bound");
		let unpacked = |s: &Scrollback| s.pages.iter().filter(|p| p.lines.get().is_some()).count();
		// A cold line changed while its page is unpacked: that page is the
		// oldest read and must be packed again with the change.
		let blue = Pen { bg: Color::Indexed(4), ..Pen::default() };
		sb.get_mut(3).expect("cold line").cells_mut()[0].set_pen(&blue);
		expected[3].cells_mut()[0].set_pen(&blue);
		for page in 0..sb.pages.len() {
			assert!(sb.get(page * PAGE).is_some());
		}
		assert_eq!(unpacked(&sb), sb.pages.len(), "reading alone keeps pages unpacked");
		sb.trim_open();
		assert_eq!(unpacked(&sb), OPEN_PAGES);
		assert!(
			sb.pages
				.iter()
				.rev()
				.take(OPEN_PAGES)
				.all(|p| p.lines.get().is_some()),
			"the most recently read pages stay"
		);
		assert!(
			sb.pages[0].lines.get().is_none() && sb.pages[0].packed.is_some(),
			"a changed page is packed again"
		);
		let read: Vec<Line> = (0..sb.len()).filter_map(|i| sb.get(i).cloned()).collect();
		assert_eq!(read, expected);
		sb.trim_open();
		assert!(unpacked(&sb) <= OPEN_PAGES);
		assert_eq!(lines(sb), expected);
	}

	/// What [`Scrollback::landmarks`] reports: each line index with the
	/// surface it anchors, or `None` for a prompt bar.
	fn landmarks(sb: &mut Scrollback) -> Vec<(usize, Option<SurfaceId>)> {
		let mut out = Vec::new();
		sb.landmarks(|at, mark| {
			out.push((at, match mark {
				Landmark::Anchor(key) => Some(key),
				Landmark::Bar(_) => None,
			}));
		});
		out
	}

	/// [`landmarks`] as `sb`'s lines tell it, every page unpacked.
	fn landmarks_of_lines(sb: &Scrollback) -> Vec<(usize, Option<SurfaceId>)> {
		sb.clone()
			.into_lines()
			.enumerate()
			.flat_map(|(at, l)| {
				let anchor = l.surface.map(|key| (at, Some(key)));
				anchor.into_iter().chain(l.bar.map(|_| (at, None)))
			})
			.collect()
	}

	/// Four cold pages and a hot tail of lines anchoring surfaces (every
	/// line `n` with `n % 50 == 7`, its surface numbered `n`) and two
	/// prompt bars (one on the third page, one in the tail), the oldest ten
	/// lines dropped.
	fn landmarked() -> Scrollback {
		let mut bar = RowBar::new(
			Arc::new(PromptBar::from_json(r#"{"v":1}"#).expect("a bar")),
			BarState::Collapsed,
		);
		bar.set_status(1);
		let mut sb = Scrollback::new();
		for n in 0..(PAGE * 5) {
			let mut l = line(n);
			l.surface = SurfaceId::new(u32::try_from(n).unwrap_or(1)).filter(|_| n % 50 == 7);
			l.bar = (n == PAGE * 2 + 9 || n == PAGE * 4 + 1).then(|| bar.clone());
			sb.push_back(l);
		}
		for _ in 0..10 {
			sb.drop_front();
		}
		sb
	}

	#[test]
	fn landmarks_come_through_snapshots_without_unpacking_pages_without_bars() {
		let mut sb = landmarked();
		let expected = landmarks_of_lines(&sb);
		assert!(expected.contains(&(PAGE * 2 - 1, None)), "a cold bar");
		let saved = sb.save();
		// An older writer's snapshot: the pages are unpacked to find them.
		let mut older = saved.clone();
		older.landmarks.clear();
		// The second page has anchors and no bar, so restoring never reads
		// its bytes.
		let mut garbled = saved.clone();
		garbled.pages[1] = vec![0xff; 8];
		let mut older = Scrollback::restore(older).expect("restores");
		for s in [&mut sb, &mut older, &mut Scrollback::restore(garbled).expect("restores")] {
			assert_eq!(landmarks(s), expected);
		}
		// All but the bars' exit statuses, which it never had.
		let mut learned = saved.landmarks.clone();
		for marks in &mut learned {
			marks.statuses.clear();
		}
		assert_eq!(older.save().landmarks, learned, "an older snapshot's pages learn them");
		// Whole pages kept (here all but the oldest) keep theirs.
		let mut part =
			Scrollback::restore(sb.save_within(saved.encoded_len() - 1)).expect("restores");
		let gone = sb.len() - part.len();
		assert_eq!(gone, PAGE - 10);
		let tail: Vec<_> = expected
			.iter()
			.filter(|(at, _)| *at >= gone)
			.map(|&(at, mark)| (at - gone, mark))
			.collect();
		assert_eq!(landmarks(&mut part), tail);
		// Dropping stray anchors leaves the others, in the lines as in the
		// landmarks.
		let mut restored = Scrollback::restore(saved).expect("restores");
		restored.drop_anchors(|key| key.get() % 100 == 7);
		let kept: Vec<_> = expected
			.into_iter()
			.filter(|(_, mark)| mark.is_none_or(|key| key.get() % 100 != 7))
			.collect();
		assert_eq!(landmarks_of_lines(&restored), kept);
		assert_eq!(landmarks(&mut restored), kept);
	}

	#[test]
	fn landmarks_that_do_not_fit_their_pages_are_corrupt() {
		let saved = landmarked().save();
		let mut short = saved.clone();
		short.landmarks.pop();
		let mut past = saved.clone();
		past.landmarks[0].bars.push(wire_size(PAGE));
		let mut unordered = saved.clone();
		unordered.landmarks[0].anchors.reverse();
		let mut unnamed = saved;
		unnamed.landmarks[0].anchors[0].surface = 0;
		for history in [short, past, unordered, unnamed] {
			assert_eq!(Scrollback::restore(history).err(), Some(Corrupt));
		}
	}

	#[test]
	fn clearing_gives_the_storage_back() {
		let mut sb = Scrollback::new();
		for n in 0..(PAGE * 8) {
			sb.push_back(line(n));
		}
		let next = sb.base + sb.pages.len() as u64;
		sb.clear();
		assert_eq!(sb.len(), 0);
		assert_eq!(sb.base, next, "page names stay unique");
		assert_eq!(
			(sb.pages.capacity(), sb.hot.capacity(), sb.spares.capacity(), sb.pending.capacity()),
			(0, 0, 0, 0)
		);
		sb.push_back(line(1));
		assert_eq!(lines(sb), vec![line(1)]);
	}

	#[test]
	fn rposition_finds_the_newest_match_past_dropped_lines() {
		let tag = |n: usize| SurfaceId::new(u32::try_from(n + 1).unwrap_or(1));
		let total = PAGE * 4 + 9;
		let mut sb = Scrollback::new();
		for n in 0..total {
			let mut l = line(n);
			l.surface = tag(n);
			sb.push_back(l);
		}
		for _ in 0..5 {
			sb.drop_front();
		}
		let kept: Vec<usize> = (5..total).collect();
		// The first page past its dropped lines, a later cold page, the
		// first and last lines of the hot tail.
		for want in [5, 6, PAGE + 1, PAGE * 3, total - 1] {
			let at = sb.rposition(|l| l.surface == tag(want));
			assert_eq!(at, kept.iter().position(|&n| n == want), "line {want}");
		}
		assert_eq!(sb.rposition(|l| l.surface == tag(2)), None, "dropped lines are gone");
		let tenth = |l: &Line| l.surface.is_some_and(|s| s.get().is_multiple_of(10));
		assert_eq!(sb.rposition(tenth), kept.iter().rposition(|&n| (n + 1).is_multiple_of(10)));
		// Only among the lines asked for, whatever pages they start and end in.
		let len = kept.len();
		for range in [0..0, 0..4, 3..PAGE, 7..PAGE * 2 + 3, PAGE * 3..len - 2, len - 3..len] {
			let want = range.clone().rfind(|&i| (kept[i] + 1).is_multiple_of(10));
			assert_eq!(sb.rposition_in(range.clone(), tenth), want, "{range:?}");
		}
	}

	#[test]
	fn saving_within_a_cap_keeps_the_newest_whole_pages() {
		let mut sb = Scrollback::new();
		let total = PAGE * 10 + 5;
		for n in 0..total {
			let mut l = Line::blank(40, Color::Default);
			for (i, cell) in l.cells_mut().iter_mut().enumerate() {
				cell.set_ch(char::from(b'a' + u8::try_from((n * 7 + i * 13) % 26).unwrap_or(0)));
			}
			sb.push_back(l);
		}
		let whole = sb.save().encoded_len();
		let within = sb.save_within(whole / 2);
		assert!(within.encoded_len() <= whole / 2);
		let kept = Scrollback::restore(within).expect("restores");
		let all = lines(sb);
		let n = kept.len();
		assert!(n > HOT + PAGE && n < all.len(), "kept {n} of {}", all.len());
		assert_eq!((all.len() - n) % PAGE, 0, "whole pages go");
		assert_eq!(lines(kept), all[all.len() - n..].to_vec());
		let everything = of(all.clone()).save_within(usize::MAX);
		let restored = Scrollback::restore(everything).expect("restores");
		assert_eq!(lines(restored), all);
	}

	#[test]
	fn pages_before_a_line_tile_the_scrollback() {
		let mut sb = Scrollback::new();
		let total = PAGE * 6 + 40;
		for n in 0..total {
			let mut l = Line::blank(40, Color::Default);
			for (i, cell) in l.cells_mut().iter_mut().enumerate() {
				cell.set_ch(char::from(b'a' + u8::try_from((n * 7 + i * 13) % 26).unwrap_or(0)));
			}
			sb.push_back(l);
		}
		// The limit took a part of the first page.
		for _ in 0..PAGE / 3 {
			sb.pop_front();
		}
		let all = lines(sb.clone());
		let one_page = sb.save_before(PAGE * 3, 1).0.encoded_len();
		// Ends inside the hot tail, inside a cold page, on a page boundary.
		for end in [all.len(), all.len() - 3, PAGE * 4 + 9, PAGE * 3 - PAGE / 3] {
			for cap in [1, one_page * 2, usize::MAX] {
				let mut got: Vec<Line> = Vec::new();
				let mut before = end;
				while before > 0 {
					let (history, start) = sb.save_before(before, cap);
					assert!(start < before, "a page from {before} at cap {cap} is empty");
					let page = lines(Scrollback::restore(history).expect("restores"));
					assert_eq!(page.len(), before - start);
					got = [page, got].concat();
					before = start;
				}
				assert_eq!(got, all[..end].to_vec(), "end {end}, cap {cap}");
			}
		}
		assert_eq!(sb.save_before(0, usize::MAX).1, 0);
	}

	#[test]
	fn prepending_keeps_the_older_lines_first() {
		let mut older = Scrollback::new();
		for n in 0..=(PAGE * 2) {
			older.push_back(line(n));
		}
		let mut newer = of(vec![line(7), line(8)]);
		newer.prepend(older);
		let all = lines(newer);
		assert_eq!(all.len(), PAGE * 2 + 3);
		assert_eq!(all[0], line(0));
		assert_eq!(all[all.len() - 1], line(8));
	}
}
