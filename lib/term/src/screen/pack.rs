//! A compact binary form of grid lines and pens, shared by the scrollback's
//! cold pages ([`super::scrollback`]) and screen snapshots
//! ([`super::snapshot`]).
//!
//! A line is a flag byte (soft wrap, prompt mark, surface anchor, prompt
//! bar, live bar, collapsed bar), the anchored surface's handle and the
//! prompt bar's JSON when there are any, its cell count and then segments
//! of cells sharing a pen, hyperlink and mark. A plain segment (narrow
//! characters without combining marks or text sizing) stores its characters
//! as one UTF-8 string, so ordinary text costs about a byte a cell against a
//! [`Cell`]'s 24 in memory; other cells are stored one by one. Integers are
//! LEB128 varints.
//!
//! Live scrollback pages compress these bytes with LZ4 (fast enough to keep
//! up with the screen); snapshots store them deflated ([`Codec`]), the
//! format they always had.
//!
//! The exit status a prompt bar keeps once its command finished
//! ([`RowBar::status`]) is not in the packed lines, so every build reads
//! another's lines: it goes on the side, as [`bar_statuses`] lists it and
//! [`set_bar_statuses`] puts it back (snapshots carry it in fields of
//! their own, which builds that predate it skip).

use std::sync::Arc;

use stencil_color::Rgb8;

use crate::{
	cell::{
		Attrs, Cell, Color, Line, Multicell, OutputTab, Pen, Prompt, Style, Underline, Width,
		is_wide_pair, push_plain_segment, push_wide_segment, segment_len,
	},
	pb::term as pb,
	prompt_bar::{BarState, PromptBar, RowBar},
	surface::SurfaceId,
};

/// A snapshot ([`crate::Screen::restore`]) whose bytes do not decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corrupt;

impl std::fmt::Display for Corrupt {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&stencil_i18n::tr!("screen_pack.corrupt_screen_snapshot"))
	}
}

impl std::error::Error for Corrupt {}

/// Segment flag: every cell is plain text.
const SEG_PLAIN: u8 = 1;
/// Segment flag: the pen follows (else the previous segment's).
const SEG_PEN: u8 = 1 << 1;
/// Segment flag: a hyperlink id follows.
const SEG_LINK: u8 = 1 << 2;
/// Segment flag: a mark group follows.
const SEG_MARK: u8 = 1 << 3;
/// Live-only segment flag: a run of default blank cells (`Cell::BLANK`).
const SEG_BLANK: u8 = 1 << 4;
/// Live-only segment flag: a run of plain `(Wide, Spacer)` pairs as UTF-8.
const SEG_WIDE_UTF8: u8 = 1 << 5;
/// Line flag: the line anchors a surface, whose handle follows.
const LINE_SURFACE: u8 = 1 << 3;
/// Line flag: a prompt bar is drawn above the line, whose JSON follows.
const LINE_BAR: u8 = 1 << 4;
/// Line flag: that prompt bar is the live one.
const LINE_LIVE: u8 = 1 << 5;
/// Line flag: that prompt bar is collapsed (neither flag: past).
const LINE_COLLAPSED: u8 = 1 << 6;

/// Lines being packed ([`encode_lines`]).
#[derive(Default)]
pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
	/// One byte.
	fn u8(&mut self, v: u8) {
		self.0.push(v);
	}

	/// An unsigned LEB128 varint.
	fn uint(&mut self, mut v: u64) {
		loop {
			let low = u8::try_from(v & 0x7f).unwrap_or_default();
			v >>= 7;
			if v == 0 {
				self.0.push(low);
				return;
			}
			self.0.push(low | 0x80);
		}
	}

	/// A `usize` as a varint.
	fn size(&mut self, v: usize) {
		self.uint(u64::try_from(v).unwrap_or(u64::MAX));
	}

	/// A length-prefixed byte string.
	fn bytes(&mut self, v: &[u8]) {
		self.size(v.len());
		self.0.extend_from_slice(v);
	}

	/// A length-prefixed UTF-8 string.
	fn str(&mut self, v: &str) {
		self.bytes(v.as_bytes());
	}

	/// Encodes a packed [`Style`] directly into `buf`, returning its byte length
	/// (`5..=14`).
	#[inline(always)]
	fn encode_style_bytes(style: Style, buf: &mut [u8; 14]) -> usize {
		style.encode_wire(buf)
	}

	/// Encodes a packed [`Style`] as a pen in one contiguous slice write.
	fn pen_style(&mut self, style: Style) {
		let mut buf = [0u8; 14];
		let n = Self::encode_style_bytes(style, &mut buf);
		self.0.extend_from_slice(&buf[..n]);
	}

	/// Patches the two-byte placeholder varint header at `header` for a segment
	/// of `seg_cells` cells and `utf8_bytes` UTF-8 bytes.
	#[inline(always)]
	fn patch_pair_header(&mut self, header: usize, seg_cells: usize, utf8_bytes: usize) {
		if seg_cells < 128 && utf8_bytes < 128 {
			self.0[header] = seg_cells as u8;
			self.0[header + 1] = utf8_bytes as u8;
			return;
		}
		self.patch_pair_header_slow(header, seg_cells, utf8_bytes);
	}

	/// Cold fallback for [`Self::patch_pair_header`] when either varint needs
	/// more than one byte.
	#[cold]
	fn patch_pair_header_slow(&mut self, header: usize, seg_cells: usize, utf8_bytes: usize) {
		let mut hdr = [0u8; 20];
		let mut hlen = write_varint(seg_cells as u64, &mut hdr);
		hlen += write_varint(utf8_bytes as u64, &mut hdr[hlen..]);
		let extra = hlen - 2;
		let old_end = self.0.len();
		self.0.resize(old_end + extra, 0);
		self.0.copy_within(header + 2..old_end, header + hlen);
		self.0[header..header + hlen].copy_from_slice(&hdr[..hlen]);
	}

	/// A line (see the module docs). With `live`, encodes leading/trailing
	/// default blanks as `SEG_BLANK` (avoiding stale-cell `memset` and zero
	/// runs) and plain `(Wide, Spacer)` pairs as `SEG_WIDE_UTF8`, returning
	/// whether any live-only segment was emitted.
	fn line(&mut self, line: &Line, live: bool) -> bool {
		let mut used_live = false;
		let prompt = match line.prompt {
			Prompt::None => 0,
			Prompt::Start => 1,
			Prompt::Secondary => 2,
			Prompt::Output => 3,
		};
		let anchor = if line.surface.is_some() {
			LINE_SURFACE
		} else {
			0
		};
		let bar = match line.bar.as_ref().map(|bar| bar.state) {
			None => 0,
			Some(BarState::Live) => LINE_BAR | LINE_LIVE,
			Some(BarState::Past) => LINE_BAR,
			Some(BarState::Collapsed) => LINE_BAR | LINE_COLLAPSED,
		};
		let (leading, mut rest, trailing) = if live {
			line.packed_parts()
		} else {
			(0, line.cells(), 0)
		};
		let total = leading + rest.len() + trailing;
		let line_flags = u8::from(line.wrapped) | (prompt << 1) | anchor | bar;
		if anchor == 0 && bar == 0 && total < 128 {
			self.0.extend_from_slice(&[line_flags, total as u8]);
		} else {
			self.u8(line_flags);
			if let Some(surface) = line.surface {
				self.uint(u64::from(surface.get()));
			}
			if let Some(bar) = &line.bar {
				self.str(bar.bar.json());
			}
			self.size(total);
		}
		if leading > 0 {
			used_live = true;
			if leading < 128 {
				self.0.extend_from_slice(&[SEG_BLANK, leading as u8]);
			} else {
				self.u8(SEG_BLANK);
				self.size(leading);
			}
		}
		let mut style = Style::DEFAULT;
		while let Some(&first) = rest.first() {
			let plain = first.is_plain();
			let wide = !plain && live && is_wide_pair(rest);
			let mut flags = if plain {
				SEG_PLAIN
			} else if wide {
				used_live = true;
				SEG_WIDE_UTF8
			} else {
				0
			};
			let style_changed = first.style() != style;
			let link = first.link();
			let mark = first.mark();
			// Fast path for the overwhelmingly common plain segment with no
			// link and no mark: write header + pen + 2-byte length placeholder
			// in one contiguous slice append.
			if plain && link == 0 && mark == 0 {
				let header = if style_changed {
					style = first.style();
					let mut hdr = [0u8; 17];
					hdr[0] = SEG_PLAIN | SEG_PEN;
					let plen = Self::encode_style_bytes(style, (&mut hdr[1..15]).try_into().unwrap());
					let header = self.0.len() + 1 + plen;
					self.0.extend_from_slice(&hdr[..1 + plen + 2]);
					header
				} else {
					let header = self.0.len() + 1;
					self.0.extend_from_slice(&[SEG_PLAIN, 0, 0]);
					header
				};
				let (seg_cells, utf8_bytes) = push_plain_segment(rest, &mut self.0);
				self.patch_pair_header(header, seg_cells, utf8_bytes);
				rest = &rest[seg_cells..];
				continue;
			}
			if style_changed {
				flags |= SEG_PEN;
			}
			if link != 0 {
				flags |= SEG_LINK;
			}
			if mark != 0 {
				flags |= SEG_MARK;
			}
			self.u8(flags);
			if style_changed {
				style = first.style();
				self.pen_style(style);
			}
			if link != 0 {
				self.uint(u64::from(link));
			}
			if mark != 0 {
				self.u8(mark);
			}
			if plain {
				// Reserve two bytes for the common `< 128` cell/byte length
				// varints so text encodes in one pass without a pre-scan.
				let header = self.0.len();
				self.0.extend_from_slice(&[0, 0]);
				let (seg_cells, utf8_bytes) = push_plain_segment(rest, &mut self.0);
				self.patch_pair_header(header, seg_cells, utf8_bytes);
				rest = &rest[seg_cells..];
				continue;
			}
			if wide {
				let header = self.0.len();
				self.0.extend_from_slice(&[0, 0]);
				let (seg_cells, utf8_bytes) = push_wide_segment(rest, &mut self.0);
				self.patch_pair_header(header, seg_cells, utf8_bytes);
				rest = &rest[seg_cells..];
				continue;
			}
			let (segment, tail) = rest.split_at(segment_len(rest));
			rest = tail;
			self.size(segment.len());
			self.0.reserve(segment.len() * 4);
			for &cell in segment {
				if !cell.has_extra() && cell.multicell().is_none() && cell.output_tab().is_none() {
					let width = match cell.width() {
						Width::Narrow => 0,
						Width::Wide => 1,
						Width::Spacer => 2,
					};
					let cp = u32::from(cell.ch());
					if cp < 0x80 {
						self.0.extend_from_slice(&[width, cp as u8]);
					} else if cp < 0x4000 {
						self
							.0
							.extend_from_slice(&[width, (cp as u8 & 0x7f) | 0x80, (cp >> 7) as u8]);
					} else {
						self.0.extend_from_slice(&[
							width,
							(cp as u8 & 0x7f) | 0x80,
							((cp >> 7) as u8 & 0x7f) | 0x80,
							(cp >> 14) as u8,
						]);
					}
					continue;
				}
				if let Some(tab) = cell.output_tab() {
					self.u8(3);
					self.uint(u64::from(tab.code()));
					continue;
				}
				let width = match cell.width() {
					Width::Narrow => 0,
					Width::Wide => 1,
					Width::Spacer => 2,
				};
				let extra = line.extra_of(cell);
				let block = cell.multicell();
				self.u8(width | (u8::from(extra.is_some()) << 2) | (u8::from(block.is_some()) << 3));
				self.uint(u64::from(u32::from(cell.ch())));
				if let Some(extra) = extra {
					self.str(extra);
				}
				if let Some(block) = block {
					self.uint(u64::from(block.bits()));
				}
			}
		}
		if trailing > 0 {
			used_live = true;
			self.u8(SEG_BLANK);
			self.size(trailing);
		}
		used_live
	}
}

/// Writes `v` as unsigned LEB128 into `out`, returning how many bytes were
/// written.
const fn write_varint(mut v: u64, out: &mut [u8]) -> usize {
	let mut n = 0;
	loop {
		let low = (v & 0x7f) as u8;
		v >>= 7;
		if v == 0 {
			out[n] = low;
			return n + 1;
		}
		out[n] = low | 0x80;
		n += 1;
	}
}

/// Packed lines being read ([`decode_lines`]), and the previous build's
/// snapshots ([`super::snapshot_legacy`]).
pub(crate) struct Reader<'a> {
	/// The input.
	buf: &'a [u8],
	/// Read position.
	at:  usize,
}

impl<'a> Reader<'a> {
	/// A reader over `buf`.
	pub(crate) const fn new(buf: &'a [u8]) -> Self {
		Self { buf, at: 0 }
	}

	/// Whether everything was read.
	pub(crate) const fn done(&self) -> bool {
		self.at == self.buf.len()
	}

	/// The next `n` bytes.
	pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], Corrupt> {
		let end = self
			.at
			.checked_add(n)
			.filter(|&e| e <= self.buf.len())
			.ok_or(Corrupt)?;
		let out = &self.buf[self.at..end];
		self.at = end;
		Ok(out)
	}

	/// The next `N` bytes.
	pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], Corrupt> {
		let out = self
			.buf
			.get(self.at..)
			.and_then(<[u8]>::first_chunk)
			.ok_or(Corrupt)?;
		self.at += N;
		Ok(*out)
	}

	/// One byte.
	pub(crate) fn u8(&mut self) -> Result<u8, Corrupt> {
		Ok(self.take(1)?[0])
	}

	/// A boolean byte.
	pub(crate) fn bool(&mut self) -> Result<bool, Corrupt> {
		Ok(self.u8()? != 0)
	}

	/// An unsigned LEB128 varint.
	#[inline]
	pub(crate) fn uint(&mut self) -> Result<u64, Corrupt> {
		let first = *self.buf.get(self.at).ok_or(Corrupt)?;
		self.at += 1;
		if first < 0x80 {
			return Ok(u64::from(first));
		}
		let mut value = u64::from(first & 0x7f);
		for shift in (7..64).step_by(7) {
			let byte = *self.buf.get(self.at).ok_or(Corrupt)?;
			self.at += 1;
			value |= u64::from(byte & 0x7f) << shift;
			if byte < 0x80 {
				return Ok(value);
			}
		}
		Err(Corrupt)
	}

	/// A varint that fits a `usize`.
	pub(crate) fn size(&mut self) -> Result<usize, Corrupt> {
		usize::try_from(self.uint()?).map_err(|_| Corrupt)
	}

	/// A zigzag-encoded signed value.
	pub(crate) fn int(&mut self) -> Result<i64, Corrupt> {
		let v = self.uint()?;
		Ok((v >> 1).cast_signed() ^ -(v & 1).cast_signed())
	}

	/// A varint that fits a `u32`.
	pub(crate) fn u32(&mut self) -> Result<u32, Corrupt> {
		u32::try_from(self.uint()?).map_err(|_| Corrupt)
	}

	/// A length-prefixed byte string.
	pub(crate) fn bytes(&mut self) -> Result<&'a [u8], Corrupt> {
		let len = self.size()?;
		self.take(len)
	}

	/// A length-prefixed UTF-8 string.
	pub(crate) fn str(&mut self) -> Result<&'a str, Corrupt> {
		std::str::from_utf8(self.bytes()?).map_err(|_| Corrupt)
	}

	/// A color.
	fn color(&mut self) -> Result<Color, Corrupt> {
		Ok(match self.u8()? {
			0 => Color::Default,
			1 => Color::Indexed(self.u8()?),
			2 => Color::Rgb(Rgb8(self.array()?)),
			_ => return Err(Corrupt),
		})
	}

	/// A pen.
	pub(crate) fn pen(&mut self) -> Result<Pen, Corrupt> {
		let attrs = Attrs::from_bits(self.u8()?);
		let underline = Underline::from_code(self.u8()?).ok_or(Corrupt)?;
		Ok(Pen {
			fg: self.color()?,
			bg: self.color()?,
			underline_color: self.color()?,
			attrs,
			underline,
		})
	}

	/// A line (snapshot wire format).
	pub(crate) fn line(&mut self) -> Result<Line, Corrupt> {
		self.line_with(false)
	}

	/// A line, allowing live-only `SEG_BLANK` and `SEG_WIDE_UTF8` segments when
	/// `live` is set.
	fn line_with(&mut self, live: bool) -> Result<Line, Corrupt> {
		let flags = self.u8()?;
		let prompt = match (flags >> 1) & 0b11 {
			0 => Prompt::None,
			1 => Prompt::Start,
			2 => Prompt::Secondary,
			_ => Prompt::Output,
		};
		let surface = if flags & LINE_SURFACE == 0 {
			None
		} else {
			Some(SurfaceId::new(self.u32()?).ok_or(Corrupt)?)
		};
		let bar = if flags & LINE_BAR == 0 {
			None
		} else {
			let state = if flags & LINE_LIVE != 0 {
				BarState::Live
			} else if flags & LINE_COLLAPSED != 0 {
				BarState::Collapsed
			} else {
				BarState::Past
			};
			Some(RowBar::new(Arc::new(PromptBar::restore(self.str()?).ok_or(Corrupt)?), state))
		};
		let count = self.size()?;
		let mut line =
			Line::from_cells(Vec::with_capacity(count.min(self.buf.len().saturating_mul(2))));
		let mut has_tabs = false;
		let mut has_links = false;
		let mut style = Style::DEFAULT;
		while line.cells().len() < count {
			let seg = self.u8()?;
			if live && seg == SEG_BLANK {
				let len = self.size()?;
				if len == 0 || line.cells().len() + len > count {
					return Err(Corrupt);
				}
				let cells = line.cells_mut();
				let new_len = cells.len() + len;
				cells.resize(new_len, Cell::BLANK);
				continue;
			}
			if seg & SEG_PEN != 0 {
				style = Style::new(&self.pen()?);
			}
			let link = if seg & SEG_LINK != 0 { self.u32()? } else { 0 };
			has_links |= link != 0;
			let mark = if seg & SEG_MARK != 0 { self.u8()? } else { 0 };
			let len = self.size()?;
			if len == 0 || line.cells().len() + len > count {
				return Err(Corrupt);
			}
			let mut base = Cell::text('\0', style, link);
			base.set_mark(mark);
			if seg & SEG_PLAIN != 0 {
				let bytes = self.bytes()?;
				let cells = line.cells_mut();
				let before = cells.len();
				let cell = |ch: char| {
					let mut cell = base;
					cell.set_ch(ch);
					cell
				};
				// One byte per cell is ASCII text (most of a scrollback): no
				// UTF-8 to decode.
				if bytes.len() == len && bytes.is_ascii() {
					cells.extend(bytes.iter().map(|&b| cell(char::from(b))));
				} else {
					let text = std::str::from_utf8(bytes).map_err(|_| Corrupt)?;
					cells.extend(text.chars().map(cell));
				}
				if cells.len() - before != len {
					return Err(Corrupt);
				}
				continue;
			}
			if live && seg & SEG_WIDE_UTF8 != 0 {
				let bytes = self.bytes()?;
				let text = std::str::from_utf8(bytes).map_err(|_| Corrupt)?;
				let cells = line.cells_mut();
				let before = cells.len();
				let mut wide = base;
				wide.set_width(Width::Wide);
				let mut spacer = base;
				spacer.set_width(Width::Spacer);
				for ch in text.chars() {
					let mut cell = wide;
					cell.set_ch(ch);
					cells.push(cell);
					cells.push(spacer);
				}
				if cells.len() - before != len {
					return Err(Corrupt);
				}
				continue;
			}
			for _ in 0..len {
				let tag = self.u8()?;
				if tag == 3 {
					let mut cell = base;
					cell.set_output_tab(OutputTab::decode(self.u32()?).ok_or(Corrupt)?);
					line.cells_mut().push(cell);
					has_tabs = true;
					continue;
				}
				let width = match tag & 0b11 {
					0 => Width::Narrow,
					1 => Width::Wide,
					2 => Width::Spacer,
					_ => return Err(Corrupt),
				};
				let mut cell = base;
				cell.set_ch(char::from_u32(self.u32()?).ok_or(Corrupt)?);
				cell.set_width(width);
				let extra = if tag & 0b100 != 0 {
					Some(self.str()?)
				} else {
					None
				};
				if tag & 0b1000 != 0 {
					cell.set_multicell(Multicell::from_bits(self.u32()?));
				}
				line.cells_mut().push(cell);
				if extra.is_some() {
					line.set_extra(line.cells().len() - 1, extra);
				}
			}
		}
		if has_tabs {
			// A restored tail must point to a complete head in this row.
			let mut cells = line.cells();
			while let Some((cell, rest)) = cells.split_first() {
				match cell.output_tab() {
					None => cells = rest,
					Some(OutputTab::Tail(_)) => return Err(Corrupt),
					Some(OutputTab::Head(len)) => {
						let (tails, next) = rest.split_at_checked(usize::from(len) - 1).ok_or(Corrupt)?;
						if !tails
							.iter()
							.enumerate()
							.all(|(i, cell)| cell.output_tab() == Some(OutputTab::Tail((i + 1) as u16)))
						{
							return Err(Corrupt);
						}
						cells = next;
					},
				}
			}
		}
		line.set_has_links(has_links);
		line.wrapped = flags & 1 != 0;
		line.prompt = prompt;
		line.surface = surface;
		line.bar = bar;
		Ok(line)
	}
}

/// Default pen wire bytes: empty attrs, no underline, three `Color::Default`
/// tags.
const DEFAULT_PEN_BYTES: [u8; 5] = [0; 5];

/// How a page's packed lines are stored in memory or snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
	/// Standard snapshot wire bytes ([`encode_lines`]), uncompressed.
	Wire,
	/// LZ4-compressed standard wire bytes (4-byte LE uncompressed length
	/// followed by an LZ4 block).
	WireLz4,
	/// Live-extended in-memory format ([`encode_live`]) containing `SEG_BLANK`
	/// or `SEG_WIDE_UTF8` segments, uncompressed.
	Live,
	/// LZ4-compressed [`Codec::Live`] bytes (4-byte LE uncompressed length
	/// followed by an LZ4 block).
	LiveLz4,
	/// zlib deflate over standard wire bytes: snapshots and restored pages.
	Deflate,
}

impl Codec {
	/// `raw` compressed.
	pub(crate) fn compress(self, raw: &[u8]) -> Box<[u8]> {
		match self {
			Self::Wire | Self::Live => Box::from(raw),
			Self::WireLz4 | Self::LiveLz4 => {
				lz4_flex::block::compress_prepend_size(raw).into_boxed_slice()
			},
			Self::Deflate => miniz_oxide::deflate::compress_to_vec(raw, 1).into_boxed_slice(),
		}
	}

	/// The raw bytes [`Codec::compress`] compressed.
	pub(crate) fn decompress(self, packed: &[u8]) -> Result<Vec<u8>, Corrupt> {
		match self {
			Self::Wire | Self::Live => Ok(packed.to_vec()),
			Self::WireLz4 | Self::LiveLz4 => {
				lz4_flex::block::decompress_size_prepended(packed).map_err(|_| Corrupt)
			},
			Self::Deflate => miniz_oxide::inflate::decompress_to_vec(packed).map_err(|_| Corrupt),
		}
	}

	/// Whether this codec wraps its bytes in an LZ4 block.
	pub(crate) const fn is_lz4(self) -> bool {
		matches!(self, Self::WireLz4 | Self::LiveLz4)
	}

	/// Whether this codec already holds standard snapshot wire bytes (no
	/// `SEG_BLANK` or `SEG_WIDE_UTF8` segments).
	pub(crate) const fn is_wire(self) -> bool {
		matches!(self, Self::Wire | Self::WireLz4 | Self::Deflate)
	}

	/// Returns the LZ4-compressed counterpart for an uncompressed live/wire
	/// codec.
	pub(crate) const fn as_lz4(self) -> Self {
		match self {
			Self::Wire | Self::WireLz4 => Self::WireLz4,
			Self::Live | Self::LiveLz4 => Self::LiveLz4,
			Self::Deflate => Self::Deflate,
		}
	}

	/// Returns the uncompressed counterpart for an LZ4 live/wire codec.
	pub(crate) const fn as_raw(self) -> Self {
		match self {
			Self::Wire | Self::WireLz4 => Self::Wire,
			Self::Live | Self::LiveLz4 => Self::Live,
			Self::Deflate => Self::Deflate,
		}
	}
}

/// Fast O(1) compressibility probe over [`Codec::Live`] / [`Codec::Wire`]
/// bytes: samples 4-byte windows from two short strips of the page into a
/// 64-entry register-resident table and returns `true` when repeat density
/// indicates LZ4 will shrink the page materially.
#[cfg(native)]
pub(crate) fn looks_compressible(data: &[u8]) -> bool {
	if data.len() < 256 {
		return false;
	}
	// Large pages (> 32 KiB, e.g. dense multi-byte Unicode / combining marks)
	// straddle macOS xzone allocator buckets (32 KiB -> 48 KiB), so even modest
	// 15-20% LZ4 savings cut RSS dramatically; probe every byte for them.
	if data.len() > 32 * 1024 {
		let mut occ = [0u64; 4];
		let mut tags = [0u32; 256];
		let mut hits = 0usize;
		let ptr = data.as_ptr();
		let mut probe = |start: usize, end: usize| -> bool {
			let mut pos = start;
			while pos <= end {
				// SAFETY: `pos <= end <= data.len() - 4`.
				let word = unsafe { ptr.add(pos).cast::<u32>().read_unaligned() };
				let h = (word.wrapping_mul(2_654_435_761) >> 24) as usize;
				let mask = 1u64 << (h & 63);
				if occ[h >> 6] & mask != 0 && tags[h] == word {
					hits += 1;
					if hits >= 8 {
						return true;
					}
				} else {
					occ[h >> 6] |= mask;
					tags[h] = word;
				}
				pos += 1;
			}
			false
		};
		let last = data.len() - 4;
		return probe(0, last.min(160)) || probe(data.len() / 2, (data.len() / 2 + 160).min(last));
	}
	let mut occ = 0u64;
	let mut tags = [0u32; 64];
	let mut hits = 0usize;
	let ptr = data.as_ptr();
	let mut probe = |start: usize, end: usize| -> bool {
		let mut pos = start;
		while pos <= end {
			// SAFETY: `pos <= end <= data.len() - 4`.
			let word = unsafe { ptr.add(pos).cast::<u32>().read_unaligned() };
			let h = (word.wrapping_mul(2_654_435_761) >> 26) as usize;
			let mask = 1u64 << h;
			if occ & mask != 0 && tags[h] == word {
				hits += 1;
				if hits >= 10 {
					return true;
				}
			} else {
				occ |= mask;
				tags[h] = word;
			}
			pos += 4;
		}
		false
	};
	let last = data.len() - 4;
	if probe(0, last.min(192)) {
		return true;
	}
	if last > 512 {
		let mid = data.len() / 2;
		if probe(mid, (mid + 192).min(last)) {
			return true;
		}
	}
	false
}

/// Compresses `raw` as standard LZ4 block format with a 4-byte LE uncompressed
/// length prefix using an accelerated hash-table encoder that skips
/// incompressible regions rapidly (identical wire format to `lz4_flex`,
/// decoded by `lz4_flex::block::decompress_into`).
///
/// Uses a fixed 4096-entry `u16` hash table (8 KiB, fits in L1 cache) when
/// `raw.len() <= u16::MAX`, falling back to `lz4_flex` for larger pages.
#[cfg(native)]
pub(crate) fn compress_fast_lz4_into<'a>(
	raw: &[u8],
	out: &'a mut Vec<u8>,
	table: &mut [u16; 4096],
	large: &mut Option<lz4_flex::block::CompressTable>,
) -> Option<&'a [u8]> {
	const MIN_MATCH: usize = 4;
	const MFLIMIT: usize = 12;
	const LAST_LITERALS: usize = 5;

	let len = raw.len();
	let raw_len = u32::try_from(len).ok()?;
	let max = 4 + lz4_flex::block::get_maximum_output_size(len);
	if out.len() < max {
		out.resize(max, 0);
	}
	out[..4].copy_from_slice(&raw_len.to_le_bytes());

	if len < MFLIMIT + 1 || len > usize::from(u16::MAX) {
		let tbl = large.get_or_insert_with(lz4_flex::block::CompressTable::large);
		let n = lz4_flex::block::compress_into_with_table(raw, &mut out[4..], tbl).ok()?;
		return Some(&out[..4 + n]);
	}

	// Zero the 8 KiB L1-resident hash table (single vectorized memset).
	table.fill(0);

	// For > 32 KiB pages (e.g. dense Unicode/grapheme pages that cross 32 KiB
	// allocator size classes), use step=1 / shift=5 to keep compression tight;
	// for <= 32 KiB pages, start at step=3 / shift=3 for ~2x faster CPU on
	// gitlog/logseq/repeat while preserving high compression ratios.
	let (init_step, skip_trigger, shift) = if len > 32 * 1024 {
		(1usize, 32usize, 5u32)
	} else {
		(3usize, 24usize, 3u32)
	};

	// SAFETY: `out` has length `>= 4 + get_maximum_output_size(len)`, so every
	// valid LZ4 emission stays strictly inside `out[4..]`; `src` reads stay
	// strictly within `0..len` (4-byte probes stop at `mflimit = len - 12`,
	// 8-byte match extensions stop before `match_limit = len - 5`).
	unsafe {
		let src = raw.as_ptr();
		let dst_base = out.as_mut_ptr().add(4);
		let mut dst = dst_base;
		let mflimit = len - MFLIMIT;
		let match_limit = len - LAST_LITERALS;

		let mut anchor = 0usize;

		#[inline(always)]
		const fn hash4(v: u32) -> usize {
			(v.wrapping_mul(2_654_435_761) >> 20) as usize
		}

		#[inline(always)]
		const unsafe fn read_u32(p: *const u8) -> u32 {
			// SAFETY: caller guarantees 4 readable bytes at `p`.
			unsafe { p.cast::<u32>().read_unaligned() }
		}

		#[inline(always)]
		const unsafe fn read_u64(p: *const u8) -> u64 {
			// SAFETY: caller guarantees 8 readable bytes at `p`.
			unsafe { p.cast::<u64>().read_unaligned() }
		}

		#[inline(always)]
		unsafe fn wild_copy(mut src: *const u8, mut dst: *mut u8, n: usize) -> *mut u8 {
			// SAFETY: caller guarantees `src` and `dst` have at least `n`
			// valid bytes plus 8-byte slop, or falls back to exact copy.
			unsafe {
				let end = dst.add(n);
				while dst < end {
					std::ptr::copy_nonoverlapping(src, dst, 8);
					src = src.add(8);
					dst = dst.add(8);
				}
				end
			}
		}

		// Prime slot 0 and start searching at byte 1.
		table[hash4(read_u32(src))] = 0;
		let mut ip = 1usize;

		// Early bailout: after compressing the first quarter of a >= 8 KiB
		// page, if output is already >= 92% of input consumed, the page is
		// unlikely to clear the 7/8 live-storage threshold.
		let bail_ip = if len >= 8192 { len / 4 } else { usize::MAX };
		let mut checked_bail = false;

		'main: loop {
			if !checked_bail && anchor >= bail_ip {
				checked_bail = true;
				let produced = dst.offset_from(dst_base) as usize;
				if produced * 25 > anchor * 23 {
					return None;
				}
			}
			let mut forward_ip = ip;
			let mut step = init_step;
			let mut search_match_nb = skip_trigger;
			let mut ref_pos: usize;

			// Find a 4-byte match.
			loop {
				ip = forward_ip;
				forward_ip += step;
				step = search_match_nb >> shift;
				search_match_nb += 1;
				if forward_ip > mflimit {
					break 'main;
				}
				let v = read_u32(src.add(ip));
				let h = hash4(v);
				ref_pos = usize::from(*table.get_unchecked(h));
				*table.get_unchecked_mut(h) = ip as u16;
				if ref_pos < ip && read_u32(src.add(ref_pos)) == v {
					break;
				}
			}

			// Catch up backwards while bytes before match agree.
			while ip > anchor && ref_pos > 0 && *src.add(ip - 1) == *src.add(ref_pos - 1) {
				ip -= 1;
				ref_pos -= 1;
			}

			// Emit literal length + literals.
			let lit_len = ip - anchor;
			let mut token_ptr = dst;
			dst = dst.add(1);
			if lit_len >= 15 {
				*token_ptr = 15 << 4;
				let mut rem = lit_len - 15;
				while rem >= 255 {
					*dst = 255;
					dst = dst.add(1);
					rem -= 255;
				}
				*dst = rem as u8;
				dst = dst.add(1);
			} else {
				*token_ptr = (lit_len as u8) << 4;
			}
			if lit_len > 0 {
				let dst_end = dst_base.add(max - 4);
				if anchor + lit_len + 8 <= len && dst.add(lit_len + 8) <= dst_end {
					dst = wild_copy(src.add(anchor), dst, lit_len);
				} else {
					std::ptr::copy_nonoverlapping(src.add(anchor), dst, lit_len);
					dst = dst.add(lit_len);
				}
			}

			// Emit match offset and match length; loop cleanly for consecutive
			// matches.
			loop {
				let offset = (ip - ref_pos) as u16;
				dst.cast::<u16>().write_unaligned(offset.to_le());
				dst = dst.add(2);

				ip += MIN_MATCH;
				ref_pos += MIN_MATCH;
				let match_start = ip;
				let mut matched_to_end = true;
				while ip + 8 <= match_limit {
					let diff = read_u64(src.add(ip)) ^ read_u64(src.add(ref_pos));
					if diff == 0 {
						ip += 8;
						ref_pos += 8;
					} else {
						ip += (diff.to_le().trailing_zeros() >> 3) as usize;
						matched_to_end = false;
						break;
					}
				}
				if matched_to_end {
					while ip < match_limit && *src.add(ip) == *src.add(ref_pos) {
						ip += 1;
						ref_pos += 1;
					}
				}
				let match_len = ip - match_start;
				if match_len >= 15 {
					*token_ptr |= 15;
					let mut rem = match_len - 15;
					while rem >= 255 {
						*dst = 255;
						dst = dst.add(1);
						rem -= 255;
					}
					*dst = rem as u8;
					dst = dst.add(1);
				} else {
					*token_ptr |= match_len as u8;
				}

				anchor = ip;
				if ip >= mflimit {
					break 'main;
				}
				// Insert position just before end of match for chaining.
				*table.get_unchecked_mut(hash4(read_u32(src.add(ip - 2)))) = (ip - 2) as u16;
				let v = read_u32(src.add(ip));
				let h = hash4(v);
				ref_pos = usize::from(*table.get_unchecked(h));
				*table.get_unchecked_mut(h) = ip as u16;
				if ref_pos < ip && read_u32(src.add(ref_pos)) == v {
					token_ptr = dst;
					dst = dst.add(1);
					*token_ptr = 0;
					continue;
				}
				ip += 1;
				break;
			}
		}

		// Emit final literals (at least LAST_LITERALS bytes).
		let last_lit = len - anchor;
		let token_ptr = dst;
		dst = dst.add(1);
		if last_lit >= 15 {
			*token_ptr = 15 << 4;
			let mut rem = last_lit - 15;
			while rem >= 255 {
				*dst = 255;
				dst = dst.add(1);
				rem -= 255;
			}
			*dst = rem as u8;
			dst = dst.add(1);
		} else {
			*token_ptr = (last_lit as u8) << 4;
		}
		if last_lit > 0 {
			std::ptr::copy_nonoverlapping(src.add(anchor), dst, last_lit);
			dst = dst.add(last_lit);
		}
		let written = dst.offset_from(dst_base) as usize;
		Some(&out[..4 + written])
	}
}

/// Compresses `raw` as [`Codec::LiveLz4`] (4-byte LE uncompressed length +
/// LZ4 block) into `out` reusing `small`/`large` hash tables to avoid per-page
/// heap allocations (full-effort LZ4 for bounded overflow stores).
#[cfg(native)]
pub(crate) fn compress_live_lz4_into<'a>(
	raw: &[u8],
	out: &'a mut Vec<u8>,
	small: &mut lz4_flex::block::CompressTable,
	large: &mut Option<lz4_flex::block::CompressTable>,
) -> Option<&'a [u8]> {
	let raw_len = u32::try_from(raw.len()).ok()?;
	let max = 4 + lz4_flex::block::get_maximum_output_size(raw.len());
	if out.len() < max {
		out.resize(max, 0);
	}
	out[..4].copy_from_slice(&raw_len.to_le_bytes());
	let table = if raw.len() < usize::from(u16::MAX) {
		small
	} else {
		large.get_or_insert_with(lz4_flex::block::CompressTable::large)
	};
	let n = lz4_flex::block::compress_into_with_table(raw, &mut out[4..], table).ok()?;
	Some(&out[..4 + n])
}

/// Decompresses [`Codec::LiveLz4`] `packed` bytes into `out`, reusing its
/// capacity across pages.
pub(crate) fn decompress_live_lz4_into(packed: &[u8], out: &mut Vec<u8>) -> Result<(), Corrupt> {
	let header: [u8; 4] = packed
		.get(..4)
		.and_then(|s| s.try_into().ok())
		.ok_or(Corrupt)?;
	let len = u32::from_le_bytes(header) as usize;
	if out.len() < len {
		out.resize(len, 0);
	}
	let n = lz4_flex::block::decompress_into(&packed[4..], &mut out[..len]).map_err(|_| Corrupt)?;
	if n != len {
		return Err(Corrupt);
	}
	out.truncate(len);
	Ok(())
}

/// Decodes `packed` bytes stored with `codec` without copying when
/// uncompressed.
pub(crate) fn decode_packed(codec: Codec, packed: &[u8]) -> Result<Vec<Line>, Corrupt> {
	match codec {
		Codec::Wire => decode_lines(packed),
		Codec::WireLz4 => decode_lines(&codec.decompress(packed)?),
		Codec::Live => decode_live(packed),
		Codec::LiveLz4 => decode_live(&codec.decompress(packed)?),
		Codec::Deflate => decode_lines(&codec.decompress(packed)?),
	}
}

/// Transcodes [`Codec::Live`] (or [`Codec::Wire`]) bytes directly into standard
/// snapshot wire bytes ([`encode_lines`]) without materializing [`Line`] or
/// `Vec<Cell>` allocations. When `strip_links` is `true`, clears `SEG_LINK` and
/// drops link id varints on the fly.
pub(crate) fn live_to_wire_ex(
	live: &[u8],
	out: &mut Vec<u8>,
	strip_links: bool,
) -> Result<(), Corrupt> {
	let mut r = Reader::new(live);
	let mut copied_up_to = 0usize;

	let flush = |out: &mut Vec<u8>, copied_up_to: &mut usize, to: usize| {
		if *copied_up_to < to {
			out.extend_from_slice(&live[*copied_up_to..to]);
			*copied_up_to = to;
		}
	};

	while !r.done() {
		let flags = r.u8()?;
		if flags & LINE_SURFACE != 0 {
			let _ = r.u32()?;
		}
		if flags & LINE_BAR != 0 {
			let _ = r.bytes()?;
		}
		let count = r.size()?;
		let mut cells = 0usize;
		let mut live_pen: &[u8] = &DEFAULT_PEN_BYTES;
		let mut wire_pen_is_default = true;
		let mut wire_matches_live = true;

		while cells < count {
			let seg_pos = r.at;
			let seg = r.u8()?;
			if seg == SEG_BLANK {
				let len = r.size()?;
				if len == 0 || cells + len > count {
					return Err(Corrupt);
				}
				cells += len;
				flush(out, &mut copied_up_to, seg_pos);
				if wire_pen_is_default {
					out.push(SEG_PLAIN);
				} else {
					out.push(SEG_PLAIN | SEG_PEN);
					out.extend_from_slice(&DEFAULT_PEN_BYTES);
				}
				let mut hdr = [0u8; 20];
				let n1 = write_varint(len as u64, &mut hdr);
				let n2 = write_varint(len as u64, &mut hdr[n1..]);
				out.extend_from_slice(&hdr[..n1 + n2]);
				out.resize(out.len() + len, 0);
				copied_up_to = r.at;
				wire_pen_is_default = true;
				wire_matches_live = live_pen == DEFAULT_PEN_BYTES;
				continue;
			}

			let after_seg = r.at;
			if seg & SEG_PEN != 0 {
				let pen_start = r.at;
				let _ = r.u8()?;
				let _ = Underline::from_code(r.u8()?).ok_or(Corrupt)?;
				for _ in 0..3 {
					match r.u8()? {
						0 => {},
						1 => {
							let _ = r.u8()?;
						},
						2 => {
							let _ = r.take(3)?;
						},
						_ => return Err(Corrupt),
					}
				}
				live_pen = &live[pen_start..r.at];
			}
			let pen_end = r.at;
			let need_pen = seg & SEG_PEN != 0 || !wire_matches_live;
			let dropping_link = strip_links && seg & SEG_LINK != 0;
			let link_mark_start = r.at;
			if seg & SEG_LINK != 0 {
				let _ = r.u32()?;
			}
			let after_link = r.at;
			if seg & SEG_MARK != 0 {
				let _ = r.u8()?;
			}
			let link_mark_end = r.at;
			let len = r.size()?;
			if len == 0 || cells + len > count {
				return Err(Corrupt);
			}
			cells += len;

			if seg & SEG_WIDE_UTF8 != 0 {
				let utf8 = r.bytes()?;
				let text = std::str::from_utf8(utf8).map_err(|_| Corrupt)?;
				flush(out, &mut copied_up_to, seg_pos);
				let mut wire_flags =
					(seg & !(SEG_WIDE_UTF8 | SEG_PEN)) | if need_pen { SEG_PEN } else { 0 };
				if dropping_link {
					wire_flags &= !SEG_LINK;
				}
				out.push(wire_flags);
				if need_pen {
					out.extend_from_slice(live_pen);
				}
				let lm_start = if dropping_link {
					after_link
				} else {
					link_mark_start
				};
				out.extend_from_slice(&live[lm_start..link_mark_end]);
				if len < 128 {
					out.push(len as u8);
				} else {
					let mut len_buf = [0u8; 10];
					let n = write_varint(len as u64, &mut len_buf);
					out.extend_from_slice(&len_buf[..n]);
				}
				let mut emitted = 0usize;
				// At most 6 bytes per wide pair (`[1, 3-byte varint, 2, 0]`),
				// i.e. 3 bytes per cell (`len` cells = `len / 2` pairs).
				out.reserve(len * 3);
				let mut cur = out.len();
				let dst = out.as_mut_ptr();
				// SAFETY: `out` has reserved at least `len * 3` bytes past
				// `cur`, and we check `emitted + 2 <= len` before each pair
				// write (at most 6 bytes per pair = 3 bytes per cell).
				unsafe {
					for ch in text.chars() {
						emitted += 2;
						if emitted > len {
							out.set_len(cur);
							return Err(Corrupt);
						}
						let cp = u32::from(ch);
						*dst.add(cur) = 1;
						if cp >= 0x4000 {
							*dst.add(cur + 1) = (cp as u8 & 0x7f) | 0x80;
							*dst.add(cur + 2) = ((cp >> 7) as u8 & 0x7f) | 0x80;
							*dst.add(cur + 3) = (cp >> 14) as u8;
							*dst.add(cur + 4) = 2;
							*dst.add(cur + 5) = 0;
							cur += 6;
						} else if cp >= 0x80 {
							*dst.add(cur + 1) = (cp as u8 & 0x7f) | 0x80;
							*dst.add(cur + 2) = (cp >> 7) as u8;
							*dst.add(cur + 3) = 2;
							*dst.add(cur + 4) = 0;
							cur += 5;
						} else {
							*dst.add(cur + 1) = cp as u8;
							*dst.add(cur + 2) = 2;
							*dst.add(cur + 3) = 0;
							cur += 4;
						}
					}
					out.set_len(cur);
				}
				if emitted != len {
					return Err(Corrupt);
				}
				copied_up_to = r.at;
				wire_matches_live = true;
				wire_pen_is_default = live_pen == DEFAULT_PEN_BYTES;
				continue;
			}

			if seg & SEG_PLAIN != 0 {
				let _ = r.bytes()?;
			} else {
				for _ in 0..len {
					let tag = r.u8()?;
					let _ = r.u32()?;
					if tag != 3 {
						if tag & 0b100 != 0 {
							let _ = r.bytes()?;
						}
						if tag & 0b1000 != 0 {
							let _ = r.u32()?;
						}
					}
				}
			}

			if dropping_link || (need_pen && seg & SEG_PEN == 0) {
				flush(out, &mut copied_up_to, seg_pos);
				let mut wire_flags = seg;
				if need_pen {
					wire_flags |= SEG_PEN;
				}
				if dropping_link {
					wire_flags &= !SEG_LINK;
				}
				out.push(wire_flags);
				if need_pen {
					out.extend_from_slice(live_pen);
				} else {
					out.extend_from_slice(&live[after_seg..pen_end]);
				}
				copied_up_to = if dropping_link { after_link } else { pen_end };
			}
			wire_matches_live = true;
			wire_pen_is_default = live_pen == DEFAULT_PEN_BYTES;
		}
	}
	flush(out, &mut copied_up_to, live.len());
	Ok(())
}

#[cfg(test)]
pub(crate) fn live_to_wire(live: &[u8], out: &mut Vec<u8>) -> Result<(), Corrupt> {
	live_to_wire_ex(live, out, false)
}

/// Packs `lines` into `w` in the standard snapshot wire format (uncompressed).
pub(crate) fn encode_lines<'a>(w: &mut Writer, lines: impl IntoIterator<Item = &'a Line>) {
	for line in lines {
		let _ = w.line(line, false);
	}
}

/// Packs `lines` into `w` in the compact in-memory live format, returning
/// `true` when any line emitted live-only `SEG_BLANK` or `SEG_WIDE_UTF8`
/// segments (`false` means the bytes are already standard snapshot wire bytes).
pub(crate) fn encode_live<'a>(w: &mut Writer, lines: impl IntoIterator<Item = &'a Line>) -> bool {
	let mut used_live = false;
	for line in lines {
		used_live |= w.line(line, true);
	}
	used_live
}

/// The lines [`encode_lines`] packed.
pub(crate) fn decode_lines(raw: &[u8]) -> Result<Vec<Line>, Corrupt> {
	let mut r = Reader::new(raw);
	let mut lines = Vec::new();
	while !r.done() {
		lines.push(r.line_with(false)?);
	}
	Ok(lines)
}

/// The lines [`encode_live`] packed.
pub(crate) fn decode_live(raw: &[u8]) -> Result<Vec<Line>, Corrupt> {
	let mut r = Reader::new(raw);
	let mut lines = Vec::new();
	while !r.done() {
		lines.push(r.line_with(true)?);
	}
	Ok(lines)
}

/// Outcome of [`remap_live_links_into`].
pub(crate) struct RemappedLinks {
	/// Whether any link id changed (if `true`, `out` holds the rewritten bytes).
	pub(crate) changed:   bool,
	/// Whether any segment in the page still carries a non-zero link id.
	pub(crate) has_links: bool,
}

/// Remaps OSC 8 hyperlink ids inside a [`Codec::Live`] or [`Codec::Wire`]
/// packed page without decoding its lines into `Vec<Cell>`, writing rewritten
/// bytes into `out` (reusing its allocation across pages) only when at least
/// one link id changes.
///
/// Calls `remap(old_id)` for each non-zero segment hyperlink id in visit order
/// (oldest line first, left to right).
pub(crate) fn remap_live_links_into(
	packed: &[u8],
	out: &mut Vec<u8>,
	remap: &mut impl FnMut(u32) -> u32,
) -> Result<RemappedLinks, Corrupt> {
	let mut r = Reader::new(packed);
	let mut changed = false;
	let mut copied_up_to = 0usize;
	let mut any_link = false;

	while !r.done() {
		let flags = r.u8()?;
		if flags & LINE_SURFACE != 0 {
			let _ = r.u32()?;
		}
		if flags & LINE_BAR != 0 {
			let _ = r.bytes()?;
		}
		let count = r.size()?;
		let mut cells = 0usize;
		while cells < count {
			let seg_pos = r.at;
			let seg = r.u8()?;
			if seg == SEG_BLANK {
				let len = r.size()?;
				if len == 0 || cells + len > count {
					return Err(Corrupt);
				}
				cells += len;
				continue;
			}
			let pen_start = r.at;
			if seg & SEG_PEN != 0 {
				let _ = r.take(2)?;
				for _ in 0..3 {
					match r.u8()? {
						0 => {},
						1 => {
							let _ = r.u8()?;
						},
						2 => {
							let _ = r.take(3)?;
						},
						_ => return Err(Corrupt),
					}
				}
			}
			let pen_end = r.at;
			if seg & SEG_LINK != 0 {
				let old = r.u32()?;
				let link_end = r.at;
				let new = if old != 0 { remap(old) } else { 0 };
				any_link |= new != 0;
				if new != old {
					if !changed {
						out.clear();
						if out.capacity() < packed.len() {
							out.reserve(packed.len() - out.capacity());
						}
						changed = true;
					}
					out.extend_from_slice(&packed[copied_up_to..seg_pos]);
					let new_seg = if new == 0 { seg & !SEG_LINK } else { seg };
					out.push(new_seg);
					out.extend_from_slice(&packed[pen_start..pen_end]);
					if new != 0 {
						let mut tmp = [0u8; 10];
						let n = write_varint(u64::from(new), &mut tmp);
						out.extend_from_slice(&tmp[..n]);
					}
					copied_up_to = link_end;
				}
			}
			if seg & SEG_MARK != 0 {
				let _ = r.u8()?;
			}
			let len = r.size()?;
			if len == 0 || cells + len > count {
				return Err(Corrupt);
			}
			cells += len;
			if seg & (SEG_PLAIN | SEG_WIDE_UTF8) != 0 {
				let _ = r.bytes()?;
			} else {
				for _ in 0..len {
					let tag = r.u8()?;
					let _ = r.u32()?;
					if tag != 3 {
						if tag & 0b100 != 0 {
							let _ = r.bytes()?;
						}
						if tag & 0b1000 != 0 {
							let _ = r.u32()?;
						}
					}
				}
			}
		}
	}

	if changed {
		out.extend_from_slice(&packed[copied_up_to..]);
	}
	Ok(RemappedLinks { changed, has_links: any_link })
}

#[cfg(test)]
struct TestRemappedLinks {
	bytes:     Option<Box<[u8]>>,
	has_links: bool,
}

#[cfg(test)]
fn remap_live_links(
	packed: &[u8],
	remap: &mut impl FnMut(u32) -> u32,
) -> Result<TestRemappedLinks, Corrupt> {
	let mut out = Vec::new();
	let res = remap_live_links_into(packed, &mut out, remap)?;
	Ok(TestRemappedLinks {
		bytes:     res.changed.then(|| out.into_boxed_slice()),
		has_links: res.has_links,
	})
}

/// Packs `lines` and deflates them (a snapshot page).
pub(crate) fn pack_lines<'a>(lines: impl IntoIterator<Item = &'a Line>) -> Box<[u8]> {
	let mut w = Writer::default();
	encode_lines(&mut w, lines);
	Codec::Deflate.compress(&w.0)
}

/// The lines [`pack_lines`] packed.
pub(crate) fn unpack_lines(packed: &[u8]) -> Result<Vec<Line>, Corrupt> {
	decode_lines(&Codec::Deflate.decompress(packed)?)
}

/// The exit statuses `lines`' prompt bars keep, each with its line's index:
/// what packing the lines leaves out (see the module docs).
pub(crate) fn bar_statuses<'a>(lines: impl IntoIterator<Item = &'a Line>) -> Vec<pb::BarStatus> {
	(0u32..)
		.zip(lines)
		.filter_map(|(line, l)| Some(pb::BarStatus { line, status: l.bar.as_ref()?.status()? }))
		.collect()
}

/// Gives `lines`' prompt bars back the exit statuses [`bar_statuses`] took.
///
/// # Errors
/// When a status names a line past `lines` or one without a prompt bar.
pub(crate) fn set_bar_statuses(
	lines: &mut [Line],
	statuses: impl IntoIterator<Item = (usize, i32)>,
) -> Result<(), Corrupt> {
	for (at, status) in statuses {
		let bar = lines
			.get_mut(at)
			.and_then(|l| l.bar.as_mut())
			.ok_or(Corrupt)?;
		bar.set_status(status);
	}
	Ok(())
}

/// The `(line, status)` pairs of `statuses` (a snapshot's), for
/// [`set_bar_statuses`].
pub(crate) fn status_pairs(statuses: &[pb::BarStatus]) -> impl Iterator<Item = (usize, i32)> {
	statuses
		.iter()
		.map(|s| (usize::try_from(s.line).unwrap_or(usize::MAX), s.status))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::Screen;

	#[test]
	fn lines_round_trip_with_styles_links_and_wide_text() {
		let mut s = Screen::new(30, 3);
		s.feed(
			"\x1b[1;4:3;38;2;1;2;3;48;5;200mhot\x1b[m \x1b]8;;https://x.io\x1b\\link\x1b]8;;\x1b\\ \
			 漢字 e\u{301}\r\n"
				.as_bytes(),
		);
		s.feed(b"\x1b[44m\x1b[K\x1b[m");
		let lines = s.grid.iter().cloned().collect::<Vec<Line>>();
		let packed = pack_lines(&lines);
		assert_eq!(unpack_lines(&packed), Ok(lines.clone()));
		let mut w = Writer::default();
		encode_live(&mut w, &lines);
		assert_eq!(decode_live(&w.0), Ok(lines));
	}

	#[cfg(native)]
	#[test]
	fn compress_fast_lz4_round_trips_edge_sizes_and_repetitive_data() {
		let mut out = Vec::new();
		let mut table = [0u16; 4096];
		let mut large = None;
		let mut decoded = Vec::new();

		let cases: Vec<Vec<u8>> = vec![
			Vec::new(),
			vec![b'a'],
			b"short input!".to_vec(),
			vec![b'x'; 256],
			b"2026-12-23T08:00:00Z INFO worker::pipeline status=ok\n".repeat(300),
			b"prefix-pattern-repeat-0123456789\n".repeat(2500),
		];
		for raw in cases {
			let compressed = compress_fast_lz4_into(&raw, &mut out, &mut table, &mut large)
				.expect("fast lz4 compresses");
			decompress_live_lz4_into(compressed, &mut decoded).expect("lz4_flex decodes");
			assert_eq!(decoded, raw);
		}
		// Regression: a match whose first 8-byte diff lands within 8 bytes of
		// `match_limit` (where `ip + 8 > match_limit` after advancing `ip` but
		// not `ref_pos`) must NOT fall through to the byte-tail loop.
		let mut tail_match = b"0123456789abcdef_match_prefix_".to_vec();
		tail_match.extend_from_slice(b"UNIQUE_DIFF_XXXX");
		tail_match.extend_from_slice(b"0123456789abcdef_match_prefix_");
		tail_match.extend_from_slice(b"YYYYZZZZ!"); // mismatch within 8 B of match_limit
		let compressed = compress_fast_lz4_into(&tail_match, &mut out, &mut table, &mut large)
			.expect("tail_match compresses");
		decompress_live_lz4_into(compressed, &mut decoded).expect("tail_match decodes");
		assert_eq!(decoded, tail_match);

		// Deterministic pseudo-random fuzz across sizes/patterns (including
		// near-tail matches at every alignment mod 8) verifying exact round-trip.
		let mut seed = 0x9e37_79b9_7f4a_7c15u64;
		let mut next = || {
			seed ^= seed << 13;
			seed ^= seed >> 7;
			seed ^= seed << 17;
			seed
		};
		for case in 0..200 {
			let n = (next() as usize) % 5000 + 16;
			let mut raw = Vec::with_capacity(n);
			let motif_len = (next() as usize % 24) + 4;
			let motif: Vec<u8> = (0..motif_len).map(|_| (next() & 0xff) as u8).collect();
			while raw.len() < n {
				if (next() & 3) == 0 {
					let take = motif_len.min(n - raw.len());
					raw.extend_from_slice(&motif[..take]);
				} else {
					raw.push((next() & 0xff) as u8);
				}
			}
			// Mutate a byte near the end to exercise tail match mismatches at
			// every offset relative to `match_limit`.
			let tail_off = n.saturating_sub(6 + (case % 16));
			raw[tail_off] ^= 0x55;
			if let Some(compressed) = compress_fast_lz4_into(&raw, &mut out, &mut table, &mut large) {
				decompress_live_lz4_into(compressed, &mut decoded).expect("fuzz block decodes");
				assert_eq!(decoded, raw);
			}
		}

		// High-entropy >= 8 KiB input may either bail out early (`None`) or
		// produce a valid decodable LZ4 block.
		let noisy: Vec<u8> = (0..=u16::MAX)
			.map(|i| (i.wrapping_mul(31) ^ (i >> 5)) as u8)
			.collect();
		if let Some(compressed) = compress_fast_lz4_into(&noisy, &mut out, &mut table, &mut large) {
			decompress_live_lz4_into(compressed, &mut decoded).expect("lz4_flex decodes");
			assert_eq!(decoded, noisy);
		}
	}

	#[test]
	fn live_to_wire_ex_strip_links_matches_unlinked_encode_lines() {
		let mut s = Screen::new(40, 4);
		s.feed(
			"\x1b]8;;https://a.test\x1b\\\x1b[31mred\x1b]8;;\x1b\\ plain \x1b]8;;https://b.test\x1b\\漢字\x1b]8;;\x1b\\\r\n"
				.as_bytes(),
		);
		let lines: Vec<Line> = s.grid.iter().cloned().collect();
		let mut live = Writer::default();
		encode_live(&mut live, &lines);

		let mut stripped = Vec::new();
		live_to_wire_ex(&live.0, &mut stripped, true).expect("transcodes");
		let decoded = decode_lines(&stripped).expect("decodes");
		assert!(
			decoded
				.iter()
				.all(|l| !l.has_links() && l.cells().iter().all(|c| c.link() == 0))
		);
		for (got, orig) in decoded.iter().zip(&lines) {
			assert_eq!(got.cells().len(), orig.cells().len());
			for (g, o) in got.cells().iter().zip(orig.cells()) {
				assert_eq!(g.ch(), o.ch());
				assert_eq!(g.style(), o.style());
				assert_eq!(g.width(), o.width());
				assert_eq!(g.link(), 0);
			}
		}
	}

	#[test]
	fn live_encoding_round_trips_long_runs_blanks_wide_pairs_and_link_remaps() {
		let mut s = Screen::new(150, 4);
		// A >128-cell plain run exercises multi-byte segment header patching,
		// while bare `\n` produces leading blanks (`SEG_BLANK`) and CJK/emoji
		// produce `SEG_WIDE_UTF8`.
		let long_ascii = "a".repeat(140);
		s.feed(long_ascii.as_bytes());
		s.feed(b"\r\n");
		s.feed(
			"prefix\n\x1b]8;;https://one.test\x1b\\\x1b[32m漢字🦀\x1b]8;;https://two.test\x1b\\ok\x1b]8;;\x1b\\ e\u{301}"
				.as_bytes(),
		);
		let lines: Vec<Line> = s.grid.iter().cloned().collect();
		let mut w = Writer::default();
		encode_live(&mut w, &lines);
		assert_eq!(decode_live(&w.0), Ok(lines.clone()));

		// Identity remap returns None (no reallocation) and preserves has_links.
		let identity = remap_live_links(&w.0, &mut |id| id).expect("valid");
		assert!(identity.bytes.is_none());
		assert!(identity.has_links);

		// Remapping link 1 -> 5 and clearing link 2 -> 0 matches cell-level
		// edits.
		let changed = remap_live_links(&w.0, &mut |id| if id == 1 { 5 } else { 0 }).expect("valid");
		assert!(changed.has_links);
		let remapped = decode_live(&changed.bytes.expect("changed")).expect("valid");
		let mut expected = lines;
		for line in &mut expected {
			for cell in line.cells_mut() {
				let next = match cell.link() {
					1 => 5,
					_ => 0,
				};
				cell.set_link(next);
			}
		}
		assert_eq!(remapped, expected);

		// Clearing every link reports has_links == false.
		let cleared = remap_live_links(&w.0, &mut |_| 0).expect("valid");
		assert!(!cleared.has_links);
		let cleared_lines = decode_live(&cleared.bytes.expect("changed")).expect("valid");
		assert!(
			cleared_lines
				.iter()
				.all(|l| !l.has_links() && l.cells().iter().all(|c| c.link() == 0))
		);
	}

	#[test]
	fn live_to_wire_and_live_lz4_round_trip_without_materializing_lines() {
		let mut s = Screen::new(150, 5);
		let long_ascii = "x".repeat(135);
		s.feed(long_ascii.as_bytes());
		s.feed(b"\r\n");
		s.feed(
			"pre\n\x1b]8;;https://wide.test\x1b\\\x1b[1;38;2;9;8;7m漢字🦀\x1b[m plain e\u{301}\r\n"
				.as_bytes(),
		);
		s.feed(b"\x1b[44mstyled\x1b[m");
		let lines: Vec<Line> = s.grid.iter().cloned().collect();
		let mut w = Writer::default();
		encode_live(&mut w, &lines);

		let mut wire = Vec::new();
		live_to_wire(&w.0, &mut wire).expect("transcodes");
		assert_eq!(decode_lines(&wire), Ok(lines.clone()));

		// Also cover a synthetic mid-line `SEG_BLANK` between two styled
		// segments where the second inherits its pen from the first.
		let mut synthetic = Writer::default();
		synthetic.u8(0); // flags
		synthetic.size(4); // 4 cells
		// Cell 0: styled 'A'
		synthetic.u8(SEG_PLAIN | SEG_PEN);
		synthetic.pen_style(Style::new(&Pen { fg: Color::Indexed(1), ..Pen::default() }));
		synthetic.size(1);
		synthetic.bytes(b"A");
		// Cells 1..3: mid-line default blanks
		synthetic.u8(SEG_BLANK);
		synthetic.size(2);
		// Cell 3: inherits pen from cell 0
		synthetic.u8(SEG_PLAIN);
		synthetic.size(1);
		synthetic.bytes(b"B");
		let mut synthetic_wire = Vec::new();
		live_to_wire(&synthetic.0, &mut synthetic_wire).expect("mid-line blank transcodes");
		assert_eq!(decode_lines(&synthetic_wire), decode_live(&synthetic.0));

		// Codec::LiveLz4 round-trips via both `decode_packed` and scratch
		// decompression.
		let lz4 = Codec::LiveLz4.compress(&w.0);
		assert_eq!(decode_packed(Codec::LiveLz4, &lz4), Ok(lines.clone()));
		let mut scratch = Vec::new();
		decompress_live_lz4_into(&lz4, &mut scratch).expect("decompresses");
		assert_eq!(scratch, w.0);
	}

	#[test]
	fn a_bars_exit_status_goes_beside_the_packed_lines() {
		let bar = |status: Option<i32>| {
			let mut bar = RowBar::new(
				Arc::new(PromptBar::from_json(r#"{"v":1}"#).expect("a bar")),
				BarState::Past,
			);
			if let Some(status) = status {
				bar.set_status(status);
			}
			let mut line = Line::from_cells(Vec::new());
			line.bar = Some(bar);
			line
		};
		let finished = [bar(Some(-2)), bar(None), bar(Some(130))];
		let unfinished = [bar(None), bar(None), bar(None)];
		// The packed lines are those of a build that knows no statuses.
		assert_eq!(pack_lines(&finished), pack_lines(&unfinished));
		let statuses = bar_statuses(&finished);
		assert_eq!(statuses, [pb::BarStatus { line: 0, status: -2 }, pb::BarStatus {
			line:   2,
			status: 130,
		}]);
		let mut lines = unpack_lines(&pack_lines(&finished)).expect("unpacks");
		set_bar_statuses(&mut lines, status_pairs(&statuses)).expect("bars to set");
		assert_eq!(lines, finished);
		let stray = [pb::BarStatus { line: 3, status: 1 }];
		assert_eq!(set_bar_statuses(&mut lines, status_pairs(&stray)), Err(Corrupt));
		let mut plain = vec![Line::from_cells(Vec::new())];
		assert_eq!(set_bar_statuses(&mut plain, [(0, 1)]), Err(Corrupt));
	}

	#[test]
	fn varints_and_signed_values_round_trip() {
		let mut w = Writer::default();
		for v in [0, 1, 127, 128, u64::MAX] {
			w.uint(v);
		}
		let mut r = Reader::new(&w.0);
		for v in [0, 1, 127, 128, u64::MAX] {
			assert_eq!(r.uint(), Ok(v));
		}
		assert!(r.done());
		assert_eq!(Reader::new(&[0x80]).uint(), Err(Corrupt));
		// Zigzag: 0, -1, 1, -2 are 0, 1, 2, 3.
		let mut r = Reader::new(&[0, 1, 2, 3]);
		for v in [0, -1, 1, -2] {
			assert_eq!(r.int(), Ok(v));
		}
		assert!(r.done());
	}
}
