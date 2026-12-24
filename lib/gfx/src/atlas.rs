//! Glyph atlases: texture-array pages (2048² by default) with shelf packing
//! and page-granular LRU eviction. Each array allocates the top of its first
//! page on demand, then grows to the whole page and toward its page limit as
//! glyphs fill it ([`Sheet::grow`]).
//! Glyphs use exact level-zero fetches. Scalable image sprites own isolated,
//! mipmapped textures rather than sharing these packed pages.

use std::collections::hash_map::Entry;

#[cfg(windows)]
use stencil_color::Rgb8;
use stencil_hash::HashMap;
use stencil_math::Rect;

use crate::{
	Filter, Gpu, Layer, Renderer,
	gpu::{self, Format, TextureCopy, TextureDesc, TextureWrite, Uses},
	scene::{GlyphFormat, GlyphImage, GlyphKey, GlyphScene, GlyphSource, Scene},
};

/// Atlas page edge in texels.
const PAGE: u32 = 2048;
/// Rows the first page starts with: a few emoji or a window's labels do not
/// hold a whole page (16 MiB of RGBA).
const FIRST_ROWS: u32 = 256;
/// Pages in the A8 atlas.
const MONO_PAGES: u32 = 4;
/// Pages in the RGBA atlas: on Windows it also holds `ClearType` text
/// (`GlyphFormat::Lcd`), four bytes a texel.
const COLOR_PAGES: u32 = if cfg!(windows) { 4 } else { 2 };
/// Most frames between atlas compactions that do not make room.
const MAX_BACKOFF: u64 = 512;

/// Page size and independent page limits of the two glyph atlases.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AtlasGeometry {
	/// Page edge in texels.
	pub page:        u32,
	/// Maximum pages in the A8 atlas.
	pub mono_pages:  u32,
	/// Maximum pages in the RGBA atlas.
	pub color_pages: u32,
}

impl Default for AtlasGeometry {
	fn default() -> Self {
		Self { page: PAGE, mono_pages: MONO_PAGES, color_pages: COLOR_PAGES }
	}
}

/// Where a glyph lives in an atlas plus its bearings (device px).
#[derive(Copy, Clone, Debug)]
pub struct GlyphSlot {
	/// Array layer (page).
	pub page:   u32,
	/// Texel x.
	pub x:      u32,
	/// Texel y.
	pub y:      u32,
	/// Width in texels.
	pub w:      u32,
	/// Height in texels.
	pub h:      u32,
	/// Bitmap left minus pen x.
	pub left:   i32,
	/// Baseline to bitmap top.
	pub top:    i32,
	/// What its texels hold, and so its atlas ([`GlyphFormat::rgba`]).
	pub format: GlyphFormat,
}

#[derive(Clone, Debug, Default)]
struct Shelf {
	y: u32,
	h: u32,
	x: u32,
}

#[derive(Clone, Debug, Default)]
struct Page {
	shelves:   Vec<Shelf>,
	next_y:    u32,
	last_used: u64,
}

impl Page {
	/// Shelf-allocates `w x h` (plus a 1 texel gutter) on a page `edge`
	/// texels wide and `rows` high. Shelves stack downward, so a page given
	/// more rows keeps what it holds.
	fn alloc(&mut self, w: u32, h: u32, edge: u32, rows: u32) -> Option<(u32, u32)> {
		let (w, h) = (w + 1, h + 1);
		let mut best: Option<usize> = None;
		for (i, s) in self.shelves.iter().enumerate() {
			let fits = s.h >= h && s.h <= h + h / 3 + 2 && s.x + w <= edge;
			if fits && best.is_none_or(|b| self.shelves[b].h > s.h) {
				best = Some(i);
			}
		}
		if let Some(i) = best {
			let s = &mut self.shelves[i];
			let x = s.x;
			s.x += w;
			return Some((x, s.y));
		}
		if self.next_y + h > rows || w > edge {
			return None;
		}
		let y = self.next_y;
		self.next_y += h;
		self.shelves.push(Shelf { y, h, x: w });
		Some((0, y))
	}
}

/// One texture array (A8 or RGBA), with one layer per page. With no pages
/// a single 1×1 layer keeps the array binding valid.
#[derive(Debug)]
struct Sheet {
	texture:   gpu::Texture,
	format:    Format,
	pages:     Vec<Page>,
	/// Most layers the array grows to; beyond, full pages are evicted.
	max_pages: u32,
	bpp:       u32,
	/// Width of a page, and its height once whole.
	edge:      u32,
	/// Rows the pages have: fewer than `edge` only while there is one.
	rows:      u32,
	/// Last frame in which [`Self::alloc`] grew it (0: none yet).
	grown:     u64,
	/// Last frame in which a glyph found no room (0: none yet).
	overflow:  u64,
	/// Last frame that started with a compaction (0: none yet).
	compacted: u64,
	/// Frames from one compaction to the next while they do not make room.
	backoff:   u64,
}

/// A `layers`-layer array texture of `format`, each layer `size` texels.
fn array_texture(
	device: &gpu::Device,
	format: Format,
	size: [u32; 2],
	layers: u32,
) -> gpu::Texture {
	device.texture(&TextureDesc {
		layers: Some(layers),
		..TextureDesc::new(
			"glyph atlas",
			format,
			size,
			Uses::SAMPLED | Uses::COPY_DST | Uses::COPY_SRC,
		)
	})
}

impl Sheet {
	/// An empty array that grows up to `max_pages`.
	fn new(device: &gpu::Device, format: Format, edge: u32, max_pages: u32) -> Self {
		Self {
			texture: array_texture(device, format, [1, 1], 1),
			format,
			pages: Vec::new(),
			max_pages,
			bpp: format.texel_bytes(),
			edge,
			// Growing copies in submissions of its own, which D3D11 has a frame
			// wait for once enough are in flight.
			rows: match device.info().api {
				gpu::Api::Direct3D11 => edge,
				_ => FIRST_ROWS.min(edge),
			},
			grown: 0,
			overflow: 0,
			compacted: 0,
			backoff: 1,
		}
	}

	/// Allocates the first page's top rows, doubles its rows up to a whole
	/// page, then doubles the layers (at most `max_pages`), copying what
	/// exists on the GPU. The copy's submission runs after
	/// the uploads queued so far (they reach the old texture first, then the
	/// copy) and before the frame's work, which samples the new texture
	/// once a canvas rebinds it ([`Atlas::textures`]). The first page gets at
	/// least `need` rows, at most all. Returns whether it grew.
	fn grow(&mut self, gpu: &Gpu, need: u32) -> bool {
		let old = self.pages.len() as u32;
		let (layers, rows) = if old == 0 {
			(1, self.rows.max(need).min(self.edge))
		} else if self.rows < self.edge {
			(old, (self.rows * 2).max(need).min(self.edge))
		} else {
			((old * 2).min(self.max_pages), self.rows)
		};
		if (layers, rows) == (old, self.rows) {
			return false;
		}
		tracing::debug!(from = old, to = layers, rows, format = ?self.format, "growing the glyph atlas");
		let texture = array_texture(&gpu.device, self.format, [self.edge, rows], layers);
		// No room for more pages: the ones it has stay, and evict as full ones
		// do.
		if texture.is_void() {
			return false;
		}
		if old != 0 {
			let mut commands = gpu.device.commands();
			commands.copy(&TextureCopy {
				src:       &self.texture,
				src_at:    [0, 0],
				dst:       &texture,
				dst_at:    [0, 0],
				size:      [self.edge, self.rows],
				layers:    old,
				dst_layer: 0,
			});
			gpu.device.submit([commands], None);
		}
		self.texture = texture;
		self.rows = rows;
		self.pages.resize_with(layers as usize, Page::default);
		true
	}

	/// Gives the first page the rows that glyphs of `sizes`, placed next and
	/// in this order, take: growing step by step meanwhile would submit a
	/// copy at each.
	fn reserve(&mut self, gpu: &Gpu, sizes: impl Iterator<Item = (u32, u32)>) {
		if !self.pages.is_empty() && self.rows == self.edge {
			return;
		}
		let mut page = self.pages.first().cloned().unwrap_or_default();
		let mut need = 0;
		for (w, h) in sizes {
			if page.alloc(w, h, self.edge, self.edge).is_none() {
				need = self.edge;
				break;
			}
			need = page.next_y;
		}
		if need > 0 && (self.pages.is_empty() || need > self.rows) {
			self.grow(gpu, need.next_power_of_two());
		}
	}

	/// Replaces all pages with the empty binding. Keeps the cleared pages
	/// usable if even that allocation fails. Returns whether it shrank.
	fn shrink(&mut self, gpu: &Gpu) -> bool {
		if self.pages.is_empty() {
			return false;
		}
		let empty = Self::new(&gpu.device, self.format, self.edge, self.max_pages);
		if empty.texture.is_void() {
			return false;
		}
		tracing::debug!(from = self.pages.len(), format = ?self.format, "shrinking the glyph atlas");
		*self = empty;
		true
	}

	/// Starts `frame`. Right after a frame in which a glyph found no room,
	/// empties every page, so this frame packs the glyphs it draws instead of
	/// finding them pinned again: eviction takes whole pages, and once a
	/// frame's glyphs are scattered over every page (each page holding some
	/// that a later frame drew there) no page can go, however little of it
	/// is in use. A compaction whose own frame still runs out of room (its
	/// glyphs do not fit even packed) doubles the wait before the next.
	/// Returns whether the pages were emptied.
	fn begin_frame(&mut self, frame: u64) -> bool {
		let overflowed = self.overflow != 0 && self.overflow + 1 == frame;
		if self.compacted != 0 && self.compacted + 1 == frame {
			self.backoff = if overflowed {
				(self.backoff * 2).min(MAX_BACKOFF)
			} else {
				1
			};
		}
		if !overflowed || frame < self.compacted + self.backoff {
			return false;
		}
		for page in &mut self.pages {
			*page = Page::default();
		}
		self.compacted = frame;
		true
	}

	/// Allocates `w x h`, growing the array when full ([`Self::grow`]) and,
	/// once it cannot, evicting the least recently used page not touched in
	/// `frame`. Returns the slot and the evicted page, if any.
	fn alloc(
		&mut self,
		gpu: &Gpu,
		w: u32,
		h: u32,
		frame: u64,
	) -> Option<(u32, u32, u32, Option<u32>)> {
		let mut from = 0;
		loop {
			for (i, p) in self.pages.iter_mut().enumerate().skip(from) {
				if let Some((x, y)) = p.alloc(w, h, self.edge, self.rows) {
					p.last_used = frame;
					return Some((i as u32, x, y, None));
				}
			}
			// Only new pages can take it, once the first has all its rows.
			from = if self.rows < self.edge {
				0
			} else {
				self.pages.len()
			};
			// A second growth in one frame takes the whole page: a run of new
			// glyphs no batch announced ([`Self::reserve`]) copies a few times at
			// most.
			let need = if self.grown == frame {
				self.edge
			} else {
				let used = self.pages.first().map_or(0, |page| page.next_y);
				(used + h + 1).min(self.edge).next_power_of_two()
			};
			if !self.grow(gpu, need) {
				break;
			}
			self.grown = frame;
		}
		// Too tall for a page that could not grow: emptying one would not help.
		if h >= self.rows {
			return None;
		}
		let (victim, _) = self
			.pages
			.iter()
			.enumerate()
			.filter(|(_, p)| p.last_used < frame)
			.min_by_key(|(_, p)| p.last_used)?;
		let page = &mut self.pages[victim];
		*page = Page { last_used: frame, ..Page::default() };
		let (x, y) = page.alloc(w, h, self.edge, self.rows)?;
		Some((victim as u32, x, y, Some(victim as u32)))
	}
}

/// A frame's glyph misses, gathered for batched rasterization. Collects the
/// misses (through `collect`) only when placement encounters its first miss.
pub struct GlyphPass<'a> {
	source:  &'a mut dyn GlyphSource,
	collect: Option<&'a mut dyn FnMut(&mut Atlas)>,
}

impl<'a> GlyphPass<'a> {
	/// A pass over `source`, collecting the frame's misses with `collect` when
	/// the source can rasterize them in parallel.
	pub(crate) fn new(
		source: &'a mut dyn GlyphSource,
		collect: &'a mut dyn FnMut(&mut Atlas),
	) -> Self {
		let collect = source.supports_parallel_rasterization().then_some(collect);
		Self { source, collect }
	}

	/// A pass over `source` that never collects, for test preparations.
	#[cfg(test)]
	pub(crate) const fn serial(source: &'a mut dyn GlyphSource) -> Self {
		Self { source, collect: None }
	}

	/// Rasterizes `key`, or takes the scene the GPU draws it from, collecting
	/// (and rasterizing the batch) on the first miss if collecting. Another
	/// page eviction can expose misses after collection.
	fn rasterize(&mut self, gpu: &Gpu, atlas: &mut Atlas, key: GlyphKey) -> Option<Miss> {
		if let Some(collect) = self.collect.take() {
			collect(atlas);
			atlas.rasterize_queued(self.source);
			atlas.reserve_batch(gpu);
		}
		let batched = atlas.batch_keys.remove(&key);
		if let Some(scene) = self.source.scene(key) {
			return Some(Miss::Scene(Box::new(scene)));
		}
		match batched {
			Some(at) => atlas.batch[at].1.take(),
			None => self.source.rasterize(key),
		}
		.map(Miss::Image)
	}
}

/// What fills a missed glyph's slot.
enum Miss {
	/// A bitmap uploaded from memory.
	Image(GlyphImage),
	/// A scene the GPU draws into the slot ([`Painter::paint`]).
	Scene(Box<GlyphScene>),
}

/// Painter atlas pages: a glyph scene draws no glyph runs, so the painter's
/// own atlas stays at its smallest.
const PAINTER_ATLAS: AtlasGeometry =
	AtlasGeometry { page: 16, mono_pages: 1, color_pages: 1 };

/// A color matrix (straight RGBA rows, bias last) that keeps alpha and
/// makes the color white: premultiplied, every channel is the alpha, so an
/// A8 target keeps the coverage.
const WHITE: [[f32; 5]; 4] =
	[[0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0, 1.0], [
		0.0, 0.0, 0.0, 1.0, 0.0,
	]];

/// Glyph cache over the A8 and RGBA atlases, filled lazily from a
/// [`GlyphSource`].
#[derive(Debug)]
pub struct Atlas {
	mono:       Sheet,
	color:      Sheet,
	glyphs:     HashMap<u64, Option<GlyphSlot>>,
	/// Keys of the glyphs whose CPU rasters are pending in [`Self::batch`],
	/// each its index there. Slots and uploads happen only when `get` visits
	/// them.
	batch_keys: HashMap<GlyphKey, usize>,
	/// Rasters gathered for a batch, `None` until a source fills it: the
	/// counterpart of [`Self::batch_keys`], indexed by its values.
	batch:      Vec<(GlyphKey, Option<GlyphImage>)>,
	/// Bumped whenever placed glyphs move or vanish (page eviction, clear):
	/// slots read under one epoch stay valid while it lasts.
	epoch:      u64,
	/// Bumped whenever a sheet's texture is replaced: bindings made under an
	/// earlier count sample the old textures.
	textures:   u64,
	/// Glyphs that found no room (every page in use this frame) so far.
	unplaced:   u64,
	/// Draws [`GlyphScene`]s for their slots, made on the first one.
	painter:    Option<Box<Painter>>,
	/// The subpixel variants the source named ([`GlyphSource::subpixel`]):
	/// each grayscale glyph and ink to its variant's key. Dropped with the
	/// glyphs a compaction or clear forgets, as every run is placed again.
	#[cfg(windows)]
	subpixel:   HashMap<(GlyphKey, Rgb8), GlyphKey>,
	#[cfg(test)]
	lookups:    usize,
}

/// A glyph key as the frame's prepass left it ([`Atlas::lookup`]).
#[derive(Copy, Clone, Debug)]
pub enum Lookup {
	/// Placed in this slot.
	Placed(GlyphSlot),
	/// No ink: nothing to draw.
	Inkless,
	/// Found no room (or was never looked up).
	Absent,
}

/// Pages per atlas a [`PageSet`] can name.
const SET_PAGES: u32 = 32;

/// A set of atlas pages (A8 pages in the low half, RGBA in the high half),
/// for marking the pages of glyph slots read in an earlier frame as used.
pub type PageSet = u64;

impl GlyphSlot {
	/// This slot's page as a [`PageSet`], `None` beyond what one can name.
	pub const fn page_set(&self) -> Option<PageSet> {
		if self.page >= SET_PAGES {
			return None;
		}
		Some(1 << (self.page + if self.format.rgba() { SET_PAGES } else { 0 }))
	}
}

impl Atlas {
	/// Creates two empty arrays. Each grows independently up to `geo`'s
	/// page limit as glyphs of its format arrive.
	pub fn new(device: &gpu::Device, geo: AtlasGeometry) -> Self {
		let caps = device.caps();
		let edge = geo.page.clamp(16, caps.max_texture_size);
		let sheet =
			|format, pages: u32| Sheet::new(device, format, edge, pages.clamp(1, caps.max_layers));
		Self {
			mono:                     sheet(Format::R8, geo.mono_pages),
			color:                    sheet(Format::Rgba8, geo.color_pages),
			glyphs:                   HashMap::default(),
			batch_keys:               HashMap::default(),
			batch:                    Vec::new(),
			epoch:                    0,
			textures:                 0,
			unplaced:                 0,
			painter:                  None,
			#[cfg(windows)]
			subpixel:                 HashMap::default(),
			#[cfg(test)]
			lookups:                  0,
		}
	}

	/// Texel bytes of both arrays, including the 1×1 bindings when empty.
	pub fn bytes(&self) -> u64 {
		self.mono.texture.bytes() + self.color.texture.bytes()
	}

	/// Forgets every glyph and releases both arrays' pages under memory
	/// pressure. Later frames allocate pages again on demand. Between frames.
	pub fn shrink(&mut self, gpu: &Gpu) {
		self.clear();
		let mono = self.mono.shrink(gpu);
		let color = self.color.shrink(gpu);
		if mono || color {
			self.textures += 1;
		}
	}

	/// Forgets every glyph (a new key space, e.g. a new font system).
	pub fn clear(&mut self) {
		tracing::debug!(glyphs = self.glyphs.len(), "clearing the glyph atlas");
		self.glyphs.clear();
		#[cfg(windows)]
		self.subpixel.clear();
		self.epoch += 1;
		for sheet in [&mut self.mono, &mut self.color] {
			for page in &mut sheet.pages {
				*page = Page::default();
			}
		}
	}

	/// The current epoch: slots read under an earlier one may be stale.
	pub const fn epoch(&self) -> u64 {
		self.epoch
	}

	/// Counts the sheets' texture replacements: bindings of the textures
	/// made under another count are stale.
	pub const fn textures(&self) -> u64 {
		self.textures
	}

	/// How many lookups so far found no room for their glyph.
	pub const fn unplaced(&self) -> u64 {
		self.unplaced
	}

	/// Whether some glyph found no room in `frame`.
	pub const fn overflowed(&self, frame: u64) -> bool {
		frame != 0 && (self.mono.overflow == frame || self.color.overflow == frame)
	}

	/// Starts `frame`: compacts each atlas that ran out of room in the frame
	/// before ([`Sheet::begin_frame`]), forgetting its glyphs (a new epoch).
	pub fn begin_frame(&mut self, frame: u64) {
		for rgba in [false, true] {
			let sheet = if rgba {
				&mut self.color
			} else {
				&mut self.mono
			};
			if sheet.begin_frame(frame) {
				tracing::debug!(rgba, "compacting the glyph atlas: the last frame ran out of room");
				self
					.glyphs
					.retain(|_, slot| slot.is_none_or(|slot| slot.format.rgba() != rgba));
				#[cfg(windows)]
				self.subpixel.clear();
				self.epoch += 1;
			}
		}
	}

	/// Marks `pages` used in `frame` (not evictable until the next frame),
	/// as [`Self::get`] does for the pages of the slots it returns.
	pub fn touch(&mut self, pages: PageSet, frame: u64) {
		let mut rest = pages;
		while rest != 0 {
			let bit = rest.trailing_zeros();
			rest &= rest - 1;
			let (sheet, page) = if bit >= SET_PAGES {
				(&mut self.color, bit - SET_PAGES)
			} else {
				(&mut self.mono, bit)
			};
			if let Some(p) = sheet.pages.get_mut(page as usize) {
				p.last_used = frame;
			}
		}
	}

	/// The A8 array (binding 4).
	pub const fn mono(&self) -> &gpu::Texture {
		&self.mono.texture
	}

	/// The RGBA array (binding 5).
	pub const fn color(&self) -> &gpu::Texture {
		&self.color.texture
	}

	#[cfg(test)]
	pub(crate) const fn lookups(&self) -> usize {
		self.lookups
	}

	/// Queues a scene's absent glyphs through [`Self::queue_raster`].
	pub(crate) fn queue_scene(&mut self, scene: &Scene) {
		for run in scene.glyph_runs() {
			for glyph in run.glyphs {
				self.queue_raster(glyph.key);
			}
		}
	}

	/// Queues an absent glyph once, without touching or allocating atlas pages.
	fn queue_raster(&mut self, key: GlyphKey) {
		if self.glyphs.contains_key(&key.0) {
			return;
		}
		let next = self.batch.len();
		if let Entry::Vacant(entry) = self.batch_keys.entry(key) {
			entry.insert(next);
			self.batch.push((key, None));
		}
	}

	/// Rasterizes the queued keys through `source`, unless there are too few:
	/// short runs do not pay for a dispatch, so below 32 it clears them
	/// instead, letting [`Self::get`] rasterize each on its own.
	fn rasterize_queued(&mut self, source: &mut dyn GlyphSource) {
		if self.batch.len() >= 32 {
			let _span =
				tracing::trace_span!("glyph_raster_batch", glyphs = self.batch.len()).entered();
			source.rasterize_batch(&mut self.batch);
		} else {
			self.clear_rasters();
		}
	}

	/// Gives each atlas's first page the rows the batch's rasters take
	/// ([`Sheet::reserve`]).
	fn reserve_batch(&mut self, gpu: &Gpu) {
		for sheet in [&mut self.mono, &mut self.color] {
			let rgba = sheet.format == Format::Rgba8;
			let most = sheet.edge - 1;
			let sizes = self
				.batch
				.iter()
				.filter_map(|(_, image)| image.as_ref())
				.filter(|image| image.format.rgba() == rgba && image.width > 0 && image.height > 0)
				.map(|image| (image.width.min(most), image.height.min(most)));
			let before = (sheet.pages.len(), sheet.rows);
			sheet.reserve(gpu, sizes);
			if (sheet.pages.len(), sheet.rows) != before {
				self.textures += 1;
			}
		}
	}

	/// Drops every pending raster and its key.
	pub(crate) fn clear_rasters(&mut self) {
		self.batch_keys.clear();
		self.batch.clear();
	}

	/// What [`Self::get`] did with `key`, read-only (planning after the
	/// frame's glyph prepass).
	pub fn lookup(&self, key: GlyphKey) -> Lookup {
		match self.glyphs.get(&key.0) {
			Some(Some(slot)) => Lookup::Placed(*slot),
			Some(None) => Lookup::Inkless,
			None => Lookup::Absent,
		}
	}

	/// Places the subpixel variant of grayscale glyph `key` for text in
	/// `ink` as [`Self::get`] places a key, when the source names one
	/// ([`GlyphSource::subpixel`]).
	#[cfg(windows)]
	pub(crate) fn get_subpixel(
		&mut self,
		gpu: &Gpu,
		glyphs: &mut GlyphPass<'_>,
		key: GlyphKey,
		ink: Rgb8,
		frame: u64,
	) -> Option<GlyphSlot> {
		let variant = match self.subpixel.entry((key, ink)) {
			Entry::Occupied(entry) => *entry.get(),
			Entry::Vacant(entry) => *entry.insert(glyphs.source.subpixel(key, ink)?),
		};
		self.get(gpu, glyphs, variant, frame)
	}

	/// What [`Self::get_subpixel`] did with `key` and `ink`, read-only:
	/// `None` when the source named no variant.
	#[cfg(windows)]
	pub(crate) fn lookup_subpixel(&self, key: GlyphKey, ink: Rgb8) -> Option<Lookup> {
		self
			.subpixel
			.get(&(key, ink))
			.map(|&variant| self.lookup(variant))
	}

	/// Looks up (rasterizing and uploading on a miss) the slot for `key`.
	/// `None` for inkless glyphs or when every page is in use this frame.
	pub fn get(
		&mut self,
		gpu: &Gpu,
		glyphs: &mut GlyphPass<'_>,
		key: GlyphKey,
		frame: u64,
	) -> Option<GlyphSlot> {
		#[cfg(test)]
		{
			self.lookups += 1;
		}
		if let Some(entry) = self.glyphs.get(&key.0) {
			let slot = (*entry)?;
			let sheet = if slot.format.rgba() {
				&mut self.color
			} else {
				&mut self.mono
			};
			sheet.pages[slot.page as usize].last_used = frame;
			return Some(slot);
		}
		let Some(miss) = glyphs.rasterize(gpu, self, key) else {
			self.glyphs.insert(key.0, None);
			return None;
		};
		let (width, height, left, top, format) = match &miss {
			Miss::Image(img) => (img.width, img.height, img.left, img.top, img.format),
			Miss::Scene(glyph) => {
				let format = if glyph.color {
					GlyphFormat::Color
				} else {
					GlyphFormat::Mask
				};
				(glyph.width, glyph.height, glyph.left, glyph.top, format)
			},
		};
		if width == 0 || height == 0 {
			self.glyphs.insert(key.0, None);
			return None;
		}
		let rgba = format.rgba();
		let sheet = if rgba {
			&mut self.color
		} else {
			&mut self.mono
		};
		let (w, h) = (width.min(sheet.edge - 1), height.min(sheet.edge - 1));
		// A bitmap's row bytes; a scene has none.
		let stride = match &miss {
			Miss::Image(img) => {
				let stride = width.checked_mul(sheet.bpp);
				let bytes = stride.and_then(|s| (s as usize).checked_mul(height as usize));
				let Some(stride) = stride.filter(|_| bytes.is_some_and(|n| img.data.len() >= n)) else {
					self.glyphs.insert(key.0, None);
					return None;
				};
				stride
			},
			Miss::Scene(_) => 0,
		};
		if w == 0 || h == 0 {
			self.glyphs.insert(key.0, None);
			return None;
		}
		let extent = (sheet.pages.len(), sheet.rows);
		let placed = sheet.alloc(gpu, w, h, frame);
		if (sheet.pages.len(), sheet.rows) != extent {
			self.textures += 1;
		}
		let Some((page, x, y, evicted)) = placed else {
			sheet.overflow = frame;
			if self.unplaced == 0 {
				tracing::warn!(
					width = w,
					height = h,
					rgba,
					"no room in the glyph atlas: every page is in use"
				);
			}
			self.unplaced += 1;
			return None;
		};
		match miss {
			Miss::Image(img) => gpu.device.write_texture(
				&sheet.texture,
				&TextureWrite { at: [x, y], size: [w, h], layer: page, mip: 0, stride },
				&img.data,
			),
			Miss::Scene(glyph) => {
				let painter = self
					.painter
					.get_or_insert_with(|| Box::new(Painter::new(gpu)));
				painter.paint(gpu, *glyph, &sheet.texture, page, [x, y], [w, h]);
			},
		}
		if let Some(p) = evicted {
			tracing::debug!(page = p, rgba, "evicting a glyph atlas page");
			self
				.glyphs
				.retain(|_, s| s.is_none_or(|s| s.format.rgba() != rgba || s.page != p));
			self.epoch += 1;
		}
		let slot = GlyphSlot { page, x, y, w, h, left, top, format };
		self.glyphs.insert(key.0, Some(slot));
		Some(slot)
	}
}

/// Draws [`GlyphScene`]s into atlas slots: a renderer of its own and, per
/// atlas format, one target every glyph draws into the top-left corner of,
/// a power of two on each side that grows to the largest glyph seen, so a
/// run of new glyphs allocates no texture per glyph.
#[derive(Debug)]
struct Painter {
	renderer: Renderer,
	/// The RGBA target.
	color:    Option<gpu::Texture>,
	/// The A8 target.
	mono:     Option<gpu::Texture>,
}

impl Painter {
	fn new(gpu: &Gpu) -> Self {
		Self {
			renderer: Renderer::with_atlas_geometry(gpu, PAINTER_ATLAS),
			color:    None,
			mono:     None,
		}
	}

	/// Draws `glyph` and copies its `size` texels into `page` of the atlas
	/// array `dst` at `at`, in one submission after the uploads queued so
	/// far: no texel visits the CPU. A glyph for the A8 atlas is drawn
	/// white ([`WHITE`]) into an A8 target, which keeps its alpha.
	fn paint(
		&mut self,
		gpu: &Gpu,
		glyph: GlyphScene,
		dst: &gpu::Texture,
		page: u32,
		at: [u32; 2],
		size: [u32; 2],
	) {
		let _span = tracing::trace_span!("glyph_scene", width = size[0], height = size[1]).entered();
		let mut scene = glyph.scene;
		let (format, target) = if glyph.color {
			(Format::Rgba8, &mut self.color)
		} else {
			let mut layer = Layer::new(Rect::new(0.0, 0.0, size[0] as f32, size[1] as f32));
			layer.filters.push(Filter::ColorMatrix(WHITE));
			let mut white = Scene::new(stencil_color::Rgba8::TRANSPARENT);
			white.push_layer(layer);
			white.append(&mut scene);
			white.pop_layer();
			scene = white;
			(Format::R8, &mut self.mono)
		};
		let max = gpu.device.caps().max_texture_size;
		let fits = |t: &gpu::Texture| {
			let [w, h] = t.size();
			size[0] <= w && size[1] <= h
		};
		if !target.as_ref().is_some_and(fits) {
			let old = target.as_ref().map_or([0; 2], |t| t.size());
			let edge = |i: usize| size[i].next_power_of_two().max(old[i]).min(max);
			tracing::debug!(width = edge(0), height = edge(1), ?format, "glyph painter target");
			*target = Some(gpu.device.texture(&TextureDesc::new(
				"glyph painter target",
				format,
				[edge(0), edge(1)],
				Uses::TARGET | Uses::COPY_SRC,
			)));
		}
		let Some(target) = target else {
			return;
		};
		let copy = TextureCopy {
			src: target,
			src_at: [0, 0],
			dst,
			dst_at: at,
			size,
			layers: 1,
			dst_layer: page,
		};
		self.renderer.paint_glyph(gpu, &scene, &copy);
	}
}
