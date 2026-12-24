//! Media kinds (`docs/src/elements/text.md`, `data.md`): `math` and
//! `image`.
//!
//! - `math`: TeX in `text`, typeset by kit's markdown path (`stencil-tex` SVG
//!   in `currentColor`): `display:true` as a centered display block, else
//!   inline. A formula that does not typeset shows its source, titled with the
//!   error. DOM: `div.sf-math[.display] > div.md > …`.
//! - `image`: the blob `blob` (the sha256 of a `b` verb's bytes) decoded
//!   natively (PNG, JPEG, GIF, WebP; at most [`MAX_SIDE`] px a side), uploaded
//!   premultiplied and painted into a frame with the image's aspect ratio:
//!   `w`/`h` (source px) give the natural size and ratio (else the decoded
//!   size), the frame fills the width but never grows past it, and `max` bounds
//!   it (its width through the common props, its height here). Raster pixels
//!   are placed in the frame by its `object-fit` (`contain` unless a sheet says
//!   otherwise) and sampled by `image-rendering`. Animated GIF, APNG and WebP
//!   blobs upload every frame (see `anim`) and play on the document clock. SVG
//!   frames use the same intrinsic sizing as rasters; their figure tokens
//!   (`var(--fg)` …) draw in the palette the image holds (`--fig-*`,
//!   `content.css`), as figures do; a transparent one drawn for the other
//!   appearance stands on the ground it was drawn for ([`plate`]). `alt` names
//!   it. Children are drawn over the picture in `div.sf-img-over` (the slot). A
//!   blob that is missing (not sent, or evicted) or does not decode shows a
//!   calm placeholder card instead: `div.sf-image.missing > div.sf-img-card >
//!   (image icon + alt)`. DOM when shown: `div.sf-image > img.sf-img-frame +
//!   div.sf-img-over`. The upload is shared by blob id within the view;
//!   [`unmount`] returns it to a bounded idle cache so scrolling an image away
//!   and back does not decode it again. Raster misses decode on a bounded
//!   native worker pool, showing a loading card until a weak-view callback
//!   installs the pixels. wasm defers decoding to the view's next timer turn. A
//!   blob arriving after its image drew (a program may send the frame first)
//!   shows on the next sync ([`arrived`]). `builtin` names an image Tern ships
//!   ([`BUILTIN_IMAGES`]), drawn instead of any blob. A click on a drawn blob
//!   image (`.sf-zoom`, a zoom-in cursor) zooms it (the `zoom` action:
//!   [`crate::Output::Zoom`]) unless the node has a click action of its own; an
//!   `annotate` one ([`crate::Output::Annotate`]) marks it `.sf-annotate` and
//!   lays a pen over the picture (`div.sf-img-edit`, after the slot) that shows
//!   on hover.

use std::{
	cell::{Cell, RefCell},
	rc::{Rc, Weak},
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
};

use stencil_cache::Lru;
use stencil_diagram_view::figure::{self, Palette, PaletteVars};
use stencil_filetype::FileType;
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_image::{Format, Limits};
use stencil_markdown::Options;
use stencil_markdown_view::MarkdownHandle;
use stencil_math::Size;
use stencil_media::{Look, Options as SvgOptions, Svg as MediaSvg, SvgFonts};
use stencil_term::{Blob, Kind, Node, Surfaces};
use stencil_ui::{
	AvailableSpace, Document, EventKind, InlineStyle, NodeId, PaintCx, Painted, Tag,
	css::{Length, Property as P},
	gfx::{self, ImageData, ImageFormat},
	svg_mount,
};
use stencil_xml as xml;
use tern_icons::Icon;

use crate::{
	kinds::{chips, md},
	props::{Extent, Props},
	view::{Cx, Mounted, Pass, State},
};

mod anim;
mod decode_job;
mod plate;
mod thumb;
use anim::FrameSet;
use decode_job::Job;
use plate::Plates;
pub(crate) use thumb::{thumb, thumb_release};

/// The longest image side decoded, in px.
pub const MAX_SIDE: u32 = 4096;

/// Most decoded bytes of one animation's frames; a larger animation (or one
/// with more than [`MAX_FRAMES`]) shows its first frame, still.
const ANIMATION_BYTES: u64 = 64 * 1024 * 1024;

/// Most frames of one animation played.
const MAX_FRAMES: u32 = 1024;

/// Corner radius of a painted image, in CSS px (zoomed with the region).
const RADIUS: f32 = 6.0;

/// Builds or patches a `math` or `image` node (see the module docs).
/// Builds or patches a `math` or `image` node (see the module docs).
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	match node.kind() {
		Kind::Math => math(cx, node, m),
		Kind::Image => {
			if pass.first {
				zoom_on_click(cx, node, m);
				let over = cx.ui.create(Tag::Div);
				cx.ui.add_class(over, "sf-img-over");
				cx.ui.append(m.el, over);
				m.slot = Some(over);
				m.state::<ImageState>().over = Some(over);
			}
			image(cx, node, m);
		},
		_ => {},
	}
}

/// A click on the drawn image zooms it (see the module docs); one on its
/// children does not.
fn zoom_on_click(cx: &mut Cx<'_>, node: &Node, m: &Mounted) {
	let (id, el) = (node.id().to_owned(), m.el);
	cx.on(el, EventKind::Click, move |st, ui, ev| {
		// `.sf-zoom` is off while the node has a click action of its own.
		if !ui.has_class(el, "sf-zoom")
			|| std::iter::once(ev.target)
				.chain(ui.ancestors(ev.target))
				.take_while(|&at| at != el)
				.any(|at| ui.has_class(at, "sf-img-over"))
		{
			return;
		}
		ev.stop();
		crate::view::run_action(st, ui, &id, "zoom", ev);
	});
}

/// The markdown source that typesets `tex`: a `$$` block for display math,
/// else an inline `\(…\)` span (display blocks drop blank lines, which
/// would end them; inline math is one line).
pub fn math_source(tex: &str, display: bool) -> String {
	if display {
		let body: Vec<&str> = tex.lines().filter(|l| !l.trim().is_empty()).collect();
		format!("$$\n{}\n$$\n", body.join("\n"))
	} else {
		format!("\\({}\\)", tex.replace(['\n', '\r'], " ").trim())
	}
}

/// A drawn `math` node.
#[derive(Default)]
struct MathState {
	/// The markdown view.
	view:   Option<MarkdownHandle>,
	/// The source shown.
	source: String,
}

/// Draws a `math` node.
fn math(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let p = Props(node.props());
	let display = p.flag("display");
	let source = math_source(p.str("text").unwrap_or_default(), display);
	let el = m.el;
	cx.ui.toggle_class(el, "display", display);
	let s = m.state::<MathState>();
	if s.source == source && s.view.is_some() {
		return;
	}
	match &mut s.view {
		Some(view) => view.set_source(cx.ui, &source),
		None => {
			s.view = Some(md::mount_view(cx.ui, el, md::Content {
				source:      &source,
				streaming:   false,
				options:     Options { breaks: true, ..Options::default() },
				marks:       md::Marks::default(),
				mark_hosts:  Rc::default(),
				definitions: Rc::default(),
				state:       Rc::downgrade(cx.rc),
				images:      None,
				code_icons:  false,
				cwd:         None,
				base:        Rc::default(),
				diff_tools:  false,
			}));
		},
	}
	s.source = source;
}

/// Images Tern ships, by `builtin` name, as SVG: `omp` is omp's gradient
/// mark, whose classes are animation hooks for the welcome card
/// (`omp-transcript.css`): `trace` (the outline, `pathLength=1` for a
/// draw-on), `mark` (the fills) and the gradient stops `s0`–`s2`.
const BUILTIN_IMAGES: &[(&str, &[u8])] = &[("omp", include_bytes!("../../images/omp.svg"))];

/// The SVG of builtin image `name` ([`BUILTIN_IMAGES`]).
fn builtin(name: &str) -> Option<&'static [u8]> {
	BUILTIN_IMAGES
		.iter()
		.find(|(n, _)| *n == name)
		.map(|(_, svg)| *svg)
}

/// What an image shows: the builtin or blob and the sizing props.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shown {
	/// The `builtin` name, empty for none.
	builtin: String,
	/// The blob id.
	blob:    String,
	/// `alt`.
	alt:     String,
	/// `w`, `h` (source px).
	size:    (Option<f32>, Option<f32>),
	/// The `max.h` bound in px.
	max_h:   Option<f32>,
}

/// A drawn `image` node.
#[derive(Default)]
struct ImageState {
	/// What is drawn (`None` before the first draw).
	shown:   Option<Shown>,
	/// The upload's frames.
	frames:  Option<Rc<FrameSet>>,
	/// The children's overlay (the slot), kept when the picture changes.
	over:    Option<NodeId>,
	/// Holds a reference to a raster cache entry, including loading/errors.
	raster:  bool,
	/// The pending decode's generation.
	loading: Option<u64>,
	/// Natural image size in whole pixels.
	pixels:  (u32, u32),
	/// The blob is SVG, mounted as live DOM or retained drawing (see
	/// [`mount_svg`]).
	vector:  bool,
	/// The pen shown over an image a click annotates ([`show_click`]).
	edit:    Option<NodeId>,
}

impl ImageState {
	/// Whether it shows the program's picture (its blob drawn), which a
	/// click zooms or annotates; a builtin image shows Tern's own.
	fn blob_drawn(&self) -> bool {
		self.frames.is_some()
			|| self.vector
				&& self
					.shown
					.as_ref()
					.is_some_and(|shown| builtin(&shown.builtin).is_none())
	}
}

/// What a click on a drawn blob image does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Click {
	/// Zooms it: the node has no click action of its own.
	Zoom,
	/// Opens it in the host's annotator (its own `annotate`).
	Annotate,
	/// Runs the program's own action.
	Own,
}

impl Click {
	/// What a click on image `id` does.
	fn of(st: &State, id: &str) -> Self {
		match st.click_act(id) {
			None => Self::Zoom,
			Some("annotate") => Self::Annotate,
			Some(_) => Self::Own,
		}
	}
}

/// Shows on image `el` what `click` does once its blob is drawn: `.sf-zoom`
/// (the zoom-in cursor) when it zooms; `.sf-annotate` and the pen over the
/// picture (`div.sf-img-edit`, shown on hover) when it annotates; neither
/// for the program's own action, which keeps the hand of every click action.
fn show_click(ui: &mut Document, el: NodeId, s: &mut ImageState, click: Click) {
	let drawn = s.blob_drawn();
	let annotates = drawn && click == Click::Annotate;
	ui.toggle_class(el, "sf-zoom", drawn && click == Click::Zoom);
	ui.toggle_class(el, "sf-annotate", annotates);
	match (annotates, s.edit) {
		(true, None) => {
			let edit = ui.create(Tag::Div);
			ui.add_class(edit, "sf-img-edit");
			chips::append_icon(ui, edit, Icon::Pen);
			// After the slot: frames and placeholders go before it, and
			// `size_image` takes the first child for the picture.
			ui.append(el, edit);
			s.edit = Some(edit);
		},
		(false, Some(edit)) => {
			ui.remove(edit);
			s.edit = None;
		},
		_ => {},
	}
}

/// Most decoded bytes retained after their last mounted image leaves.
const IDLE_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Bound the bookkeeping for very small images too.
const IDLE_IMAGES: usize = 256;

/// One shared raster upload.
#[derive(Clone)]
struct Upload {
	frames: Rc<FrameSet>,
	pixels: (u32, u32),
	bytes:  usize,
}

/// Decoded premultiplied RGBA8 frames of one size, ready for upload.
struct Decoded {
	width:   u32,
	height:  u32,
	/// The source's size, px: the picture's natural size, which a decode
	/// fitted to a smaller side ([`decode`]) keeps.
	natural: (u32, u32),
	/// Each frame's pixels and delay in ms (one frame for a still).
	frames:  Vec<(Vec<u8>, u32)>,
	/// How many times the animation plays: 0 forever.
	plays:   u32,
}

/// All views in a window share the cost of generating mipmaps and uploading
/// decoded images. Keep a burst of completed jobs from landing in one frame.
struct UploadBatch {
	refresh: u64,
	bytes:   usize,
}

impl UploadBatch {
	/// One large image must always make progress. When the next image
	/// doesn't fit, leave it first in line for the next refresh.
	fn reserve(ui: &mut Document, bytes: usize) -> bool {
		const BUDGET: usize = 8 * 1024 * 1024;
		let refresh = ui.refresh_stamp();
		let root = ui.root();
		if let Some(batch) = ui.state_mut::<Self>(root)
			&& batch.refresh == refresh
		{
			if bytes > BUDGET.saturating_sub(batch.bytes) {
				batch.bytes = BUDGET;
				return false;
			}
			batch.bytes += bytes;
		} else {
			ui.set_state(root, Self { refresh, bytes });
		}
		true
	}
}

/// An entry may have mounted references before its pixels arrive.
enum CachedData {
	Loading(Job),
	Ready(Upload),
	Missing(Missing),
}

/// One shared raster decode/upload. Active images are never evicted.
struct CachedImage {
	data:  CachedData,
	users: HashSet<String>,
	epoch: u64,
}

impl CachedImage {
	/// Resident upload bytes; pending/error bookkeeping is bounded by count.
	const fn bytes(&self) -> usize {
		match &self.data {
			CachedData::Ready(upload) => upload.bytes,
			_ => 0,
		}
	}
}

/// Cache generations: an old callback never drives a replacement decode.
static IMAGE_GENERATION: AtomicU64 = AtomicU64::new(1);

/// A mounted image's cache reference.
enum Acquired {
	Ready(Upload),
	Loading { epoch: u64, start: bool },
	Missing(Missing),
}

/// A finished decode and the mounted nodes waiting for it.
type Completed = (Result<Upload, Missing>, Vec<String>);

/// Raster uploads owned by one view, with a bounded least-recently-used
/// idle queue. Keys cannot cross UI documents. Blob ids are content hashes;
/// callers still check the blob store before reusing a cached upload.
pub(crate) struct ImageCache {
	entries:  HashMap<String, CachedImage>,
	/// Unused entries by id, least recently released first, weighted by their
	/// resident bytes. Unbudgeted: [`ImageCache::trim`] evicts so the GPU
	/// frames of what goes are released too.
	idle:     Lru<String, ()>,
	/// Skip the active-entry eviction walk once every decoder has finished.
	decoding: usize,
	/// Mounted thumbnails by key ([`thumb`]).
	thumbs:   HashMap<String, thumb::Host>,
	/// What SVG blobs read on ([`plate`]).
	plates:   Plates,
	/// The longest side a raster decodes to ([`decode_side`]).
	side:     u32,
}

impl Default for ImageCache {
	fn default() -> Self {
		Self {
			entries:  HashMap::default(),
			idle:     Lru::new(usize::MAX),
			decoding: 0,
			thumbs:   HashMap::default(),
			plates:   Plates::default(),
			side:     MAX_SIDE,
		}
	}
}

/// The longest side a raster decodes to: on a phone, the screen's in device
/// px, more than any picture there shows (zooming one decodes its blob
/// anew); else, or before the screen's size is known, [`MAX_SIDE`].
#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "a screen's side in px, clamped to MAX_SIDE"
)]
pub(crate) fn decode_side(ui: &Document, phone: bool) -> u32 {
	if !phone {
		return MAX_SIDE;
	}
	let long = f64::from(ui.viewport.w.max(ui.viewport.h) * ui.scale);
	if long < 1.0 {
		return MAX_SIDE;
	}
	long.ceil().min(f64::from(MAX_SIDE)) as u32
}

impl ImageCache {
	/// Decodes the rasters acquired from now on to at most `side` px a side
	/// ([`decode_side`]); those decoded already stay.
	pub(crate) const fn fit_to(&mut self, side: u32) {
		self.side = side;
	}

	/// Acquires a mounted reference. A miss only queues shared bytes; no
	/// raster decoding or upload happens on the native UI thread.
	fn acquire(&mut self, id: &str, node: &str, bytes: Arc<[u8]>) -> Acquired {
		if self.entries.get(id).is_some_and(|image| {
			image.users.is_empty() && matches!(image.data, CachedData::Missing(Missing::Absent))
		}) {
			self.entries.remove(id);
			self.idle.remove(id);
		}
		if let Some(image) = self.entries.get_mut(id) {
			if image.users.is_empty() {
				self.idle.remove(id);
			}
			if matches!(image.data, CachedData::Missing(Missing::Absent)) {
				// The source returned before the old poll installed its absent
				// card. Reuse that pending generation and all its subscribers.
				image.data = CachedData::Loading(Job::start(bytes, self.side));
				self.decoding += 1;
			}
			image.users.insert(node.to_owned());
			return match &image.data {
				CachedData::Ready(upload) => Acquired::Ready(upload.clone()),
				CachedData::Loading(_) => Acquired::Loading { epoch: image.epoch, start: false },
				CachedData::Missing(why) => Acquired::Missing(*why),
			};
		}
		let epoch = IMAGE_GENERATION.fetch_add(1, Ordering::Relaxed);
		self.decoding += 1;
		self.entries.insert(id.to_owned(), CachedImage {
			data: CachedData::Loading(Job::start(bytes, self.side)),
			users: HashSet::<_>::from_iter([node.to_owned()]),
			epoch,
		});
		Acquired::Loading { epoch, start: true }
	}

	/// Publishes a result once, only for this live generation. References
	/// disappeared in the meantime cannot create an orphan upload.
	fn complete(
		&mut self,
		ui: &mut Document,
		owner: NodeId,
		id: &str,
		epoch: u64,
	) -> Option<Completed> {
		let image = self
			.entries
			.get_mut(id)
			.filter(|image| image.epoch == epoch)?;
		if let CachedData::Loading(job) = &image.data {
			let decoded = job.take_if(|image| {
				let bytes = image.width as usize * image.height as usize * 4 * image.frames.len();
				UploadBatch::reserve(ui, bytes)
			})?;
			self.decoding -= 1;
			image.data = match decoded {
				Some(Decoded { width, height, natural, frames, plays }) => {
					let mut bytes = 0;
					let mut keys = Vec::with_capacity(frames.len());
					let mut delays = Vec::with_capacity(frames.len());
					for (pixels, delay) in frames {
						bytes += pixels.len();
						delays.push(delay);
						keys.push(ui.add_mipmapped_image_for(owner, ImageData {
							width,
							height,
							format: ImageFormat::Rgba8Premul,
							bytes: pixels,
						}));
					}
					let frames = FrameSet { owner, keys: keys.into(), delays: delays.into(), plays };
					CachedData::Ready(Upload { frames: Rc::new(frames), pixels: natural, bytes })
				},
				None => CachedData::Missing(Missing::Undecodable),
			};
		}
		let result = match &image.data {
			CachedData::Ready(upload) => Ok(upload.clone()),
			CachedData::Missing(why) => Err(*why),
			CachedData::Loading(_) => unreachable!("a pending decode returned above"),
		};
		Some((result, image.users.iter().cloned().collect()))
	}

	/// Whether any raster still awaits its completion callback, or an SVG its
	/// plate's measure.
	pub(crate) fn pending_images(&self) -> bool {
		self.loading()
			|| self.entries.values().any(|image| {
				!image.users.is_empty() && matches!(image.data, CachedData::Missing(Missing::Absent))
			})
	}

	/// Whether images shown are being decoded or measured: they change size
	/// once they land.
	pub(crate) fn loading(&self) -> bool {
		self.decoding != 0 || self.plates.pending()
	}

	/// Whether this callback still has a live decode to drive.
	fn pending(&self, id: &str, epoch: u64) -> bool {
		self
			.entries
			.get(id)
			.is_some_and(|image| image.epoch == epoch && matches!(image.data, CachedData::Loading(_)))
	}

	/// Returns a mounted reference; keep recent unused uploads for remounts.
	fn release(&mut self, ui: &mut Document, id: &str, node: &str) {
		let Some(image) = self.entries.get_mut(id) else {
			return;
		};
		if !image.users.remove(node) || !image.users.is_empty() {
			return;
		}
		if matches!(image.data, CachedData::Loading(_)) {
			// Dropping the job cancels it. Do not cache work nobody needs.
			self.decoding -= 1;
			self.entries.remove(id);
			return;
		}
		self.idle.insert(id.to_owned(), (), image.bytes());
		self.trim(ui, IDLE_IMAGE_BYTES);
	}

	/// Evicts every unused upload ([`Self::trim`] to nothing).
	pub(crate) fn drop_idle(&mut self, ui: &mut Document) {
		self.trim(ui, 0);
	}

	/// Evicts only unused uploads, oldest first.
	fn trim(&mut self, ui: &mut Document, bytes: usize) {
		while self.idle.weight() > bytes || self.idle.len() > IDLE_IMAGES {
			let Some((id, ())) = self.idle.pop_lru() else {
				break;
			};
			if let Some(image) = self.entries.remove(&id)
				&& let CachedData::Ready(upload) = image.data
			{
				upload.frames.remove(ui);
			}
		}
	}

	/// The blob store may evict data independently of the viewport. Do not
	/// retain its idle upload; mounted images keep their current pixels.
	pub(crate) fn prune(&mut self, ui: &mut Document, surfaces: &Surfaces) {
		self.idle.retain(|id, ()| {
			if surfaces.blob(id).is_some() {
				return true;
			}
			if let Some(image) = self.entries.remove(id)
				&& let CachedData::Ready(upload) = image.data
			{
				upload.frames.remove(ui);
			}
			false
		});
		if self.decoding != 0 {
			for (id, image) in &mut self.entries {
				if matches!(image.data, CachedData::Loading(_)) && surfaces.blob(id).is_none() {
					// The existing poll installs an absent card, not pixels whose
					// source vanished before decoding completed.
					image.data = CachedData::Missing(Missing::Absent);
					self.decoding -= 1;
				}
			}
		}
	}

	/// Releases active and idle uploads when their whole view is removed.
	pub(crate) fn clear(&mut self, ui: &mut Document) {
		for (_, image) in self.entries.drain() {
			if let CachedData::Ready(upload) = image.data {
				upload.frames.remove(ui);
			}
		}
		self.idle.clear();
		self.decoding = 0;
		self.thumbs.clear();
	}
}

/// Why an image shows its placeholder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Missing {
	/// The blob is not in the store.
	Absent,
	/// Validity is not known yet: the queued decoder has not finished.
	Loading,
	/// The bytes are no image this decodes (or too large).
	Undecodable,
}

/// Decodes `bytes` to premultiplied RGBA8 frames, each fitted to at most
/// `side` px a side (its natural size kept): every frame of an animation
/// within [`ANIMATION_BYTES`] and [`MAX_FRAMES`], else the first. A frame
/// that fails to decode ends the animation where it is.
fn decode(bytes: &[u8], side: u32) -> Option<Decoded> {
	let format = Format::sniff(bytes)?;
	let limits = Limits { side: MAX_SIDE, pixels: u64::from(MAX_SIDE) * u64::from(MAX_SIDE) };
	let mut source = stencil_image::decode_frames(format, bytes, limits).ok()?;
	let count = source.frame_count();
	let frame_bytes = u64::from(source.width()) * u64::from(source.height()) * 4;
	let animate = (2..=MAX_FRAMES).contains(&count)
		&& u64::from(count).saturating_mul(frame_bytes) <= ANIMATION_BYTES;
	let plays = source.plays();
	let (mut width, mut height, mut natural) = (0, 0, (0, 0));
	let mut frames = Vec::new();
	for frame in source.by_ref() {
		let Ok(frame) = frame else { break };
		natural = (frame.bitmap.width, frame.bitmap.height);
		let bitmap = stencil_image::fit(frame.bitmap, side);
		(width, height) = (bitmap.width, bitmap.height);
		frames.push((bytemuck::allocation::cast_vec(bitmap.pixels), frame.delay_ms));
		if !animate {
			break;
		}
	}
	if frames.len() == 1 {
		frames[0].1 = 0;
	}
	(!frames.is_empty()).then_some(Decoded { width, height, natural, frames, plays })
}

/// The natural CSS size of an image: `w`/`h` when given (one of them
/// completes through the decoded ratio), else the decoded size.
pub fn natural_size(props: (Option<f32>, Option<f32>), pixels: (u32, u32)) -> Size {
	#[expect(clippy::cast_precision_loss, reason = "sides are at most MAX_SIDE px")]
	let (pw, ph) = (pixels.0.max(1) as f32, pixels.1.max(1) as f32);
	match props {
		(Some(w), Some(h)) => Size::new(w, h),
		(Some(w), None) => Size::new(w, w * ph / pw),
		(None, Some(h)) => Size::new(h * pw / ph, h),
		(None, None) => Size::new(pw, ph),
	}
}

/// Draws an `image` node: its picture, then what a click on it does.
fn image(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	picture(cx, node, m);
	let click = Click::of(cx.st, node.id());
	show_click(cx.ui, m.el, m.state::<ImageState>(), click);
}

/// Draws an `image` node's picture: the frame, SVG or placeholder.
fn picture(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let p = Props(node.props());
	let positive = |key: &str| p.num(key).filter(|v| *v > 0.0).map(px);
	let size = (positive("w"), positive("h"));
	let max_h = p
		.obj("max")
		.and_then(|mx| mx.get("h"))
		.and_then(Extent::parse)
		.and_then(|e| match e {
			Extent::Lines(n) => Some(px(n) * cx.st.text_line()),
			Extent::Ch(n) => Some(px(n) * cx.env.cell.w),
			Extent::Fraction(_) => None,
		});
	let shown = Shown {
		builtin: p.str("builtin").unwrap_or_default().to_owned(),
		blob: p.str("blob").unwrap_or_default().to_owned(),
		alt: p.str("alt").unwrap_or_default().to_owned(),
		size,
		max_h,
	};
	let el = m.el;
	let s = m.state::<ImageState>();
	let blob_changed = s
		.shown
		.as_ref()
		.is_none_or(|old| (&old.builtin, &old.blob) != (&shown.builtin, &shown.blob));
	if !blob_changed && s.shown.as_ref() == Some(&shown) && (s.raster || s.vector) {
		return;
	}
	let ui = &mut *cx.ui;
	// Only an absent image retries on a change. Pending and invalid blobs
	// retain their shared reference instead of restarting the decoder.
	if blob_changed || (!s.raster && !s.vector) {
		if s.raster
			&& let Some(old) = &s.shown
		{
			cx.st.resources.images.release(ui, &old.blob, node.id());
		}
		s.frames = None;
		s.raster = false;
		s.loading = None;
		s.vector = false;
		clear_picture(ui, el, s);
		let blob = cx.env.surfaces.blob(&shown.blob);
		let svg = builtin(&shown.builtin).or_else(|| {
			blob
				.filter(|blob| blob.file_type() == Some(FileType::Svg))
				.map(Blob::bytes)
		});
		let missing = match (svg, blob) {
			(Some(svg), _) => match mount_svg(ui, el, s.over, svg, &format!("sf{}", node.id())) {
				None => Some(Missing::Undecodable),
				Some((root, pixels)) => {
					s.vector = true;
					s.pixels = pixels;
					// Tern's own images follow its theme.
					if let Some(blob) = blob.filter(|_| builtin(&shown.builtin).is_none()) {
						let images = &cx.st.resources.images;
						images
							.plates
							.show(ui, cx.st.regions[0], root, &shown.blob, blob.shared());
					}
					None
				},
			},
			(None, None) => Some(Missing::Absent),
			(None, Some(blob)) => {
				s.raster = true;
				let images = &mut cx.st.resources.images;
				images.fit_to(decode_side(ui, cx.env.phone));
				match images.acquire(&shown.blob, node.id(), blob.shared()) {
					Acquired::Ready(upload) => {
						s.frames = Some(upload.frames);
						s.pixels = upload.pixels;
						None
					},
					Acquired::Loading { epoch, start } => {
						s.loading = Some(epoch);
						if start {
							poll_image(
								ui,
								cx.st.regions[0],
								Rc::downgrade(cx.rc),
								shown.blob.clone(),
								epoch,
							);
						}
						Some(Missing::Loading)
					},
					Acquired::Missing(why) => Some(why),
				}
			},
		};
		match (&s.frames, missing) {
			(Some(frames), _) => frame(ui, el, s.over, Rc::clone(frames), s.pixels),
			(None, None) => {},
			(None, Some(why)) => placeholder(ui, el, s.over, &shown.alt, why),
		}
		ui.toggle_class(el, "missing", s.frames.is_none() && !s.vector);
	} else if s.frames.is_none() && !s.vector {
		clear_picture(ui, el, s);
		let why = if s.loading.is_some() {
			Missing::Loading
		} else {
			Missing::Undecodable
		};
		placeholder(ui, el, s.over, &shown.alt, why);
	}
	size_image(ui, el, s, &shown);
	s.shown = Some(shown);
}

/// Draws again the mounted images whose blob was absent and is in the store
/// now; [`crate::View::sync`] calls it when blobs came since it last did.
/// Returns whether any did.
pub(crate) fn arrived(cx: &mut Cx<'_>) -> bool {
	let surfaces = cx.env.surfaces;
	let waiting: Vec<String> = cx
		.st
		.nodes
		.iter()
		.filter(|(_, m)| m.kind == Kind::Image)
		.filter_map(|(id, m)| {
			let s = m.state.as_ref()?.downcast_ref::<ImageState>()?;
			let blob = &s.shown.as_ref()?.blob;
			(!s.raster && !s.vector && surfaces.blob(blob).is_some()).then(|| id.clone())
		})
		.collect();
	for id in &waiting {
		let Some(node) = cx.doc().get(id) else {
			continue;
		};
		let Some(mut m) = cx.st.nodes.remove(id) else {
			continue;
		};
		image(cx, node, &mut m);
		cx.st.nodes.insert(id.clone(), m);
	}
	if thumb::arrived(cx) {
		return true;
	}
	!waiting.is_empty()
}

/// Applies the latest sizing/name props, whether rendered or completed.
fn size_image(ui: &mut Document, el: NodeId, s: &ImageState, shown: &Shown) {
	let size = natural_size(shown.size, s.pixels);
	if s.vector
		&& let Some(&svg) = ui.children(el).first()
	{
		ui.set_intrinsic(svg, Some(size));
		let mut style = InlineStyle::new().with(P::MaxWidth, Length::Percent(100.0));
		if ui.node(svg).tag() == Some(Tag::Div) {
			// A painted div does not have the replaced element's intrinsic
			// width. Set it here; its painter supplies the proportional height
			// after layout applies max-width.
			let width = shown
				.max_h
				.map_or(size.w, |mh| size.w.min(mh * (size.w / size.h)));
			style = style.with(P::Width, width);
		}
		if let Some(mh) = shown.max_h {
			style = style.with(P::MaxHeight, mh);
		}
		ui.set_style(svg, style);
		let name = if shown.alt.is_empty() {
			"Image"
		} else {
			shown.alt.as_str()
		};
		ui.set_attr(svg, "aria-label", name.to_owned());
	} else if s.frames.is_some()
		&& let Some(&frame) = ui.children(el).first()
	{
		ui.set_intrinsic(frame, Some(size));
		ui.set_style(
			frame,
			shown
				.max_h
				.map_or_else(InlineStyle::new, |mh| InlineStyle::new().with(P::MaxHeight, mh)),
		);
		let name = if shown.alt.is_empty() {
			"Image"
		} else {
			shown.alt.as_str()
		};
		ui.set_attr(frame, "alt", name.to_owned());
	}
}

/// Polls once per frame only while this blob's generation is pending.
/// The view's main region owns the poll and upload, not the first subscriber:
/// thumbnails and virtualized images can leave while others still need them.
fn poll_image(ui: &mut Document, owner: NodeId, rc: Weak<RefCell<State>>, id: String, epoch: u64) {
	let delay = if cfg!(wasm) { 0.0 } else { 16.0 };
	ui.after_for(owner, delay, move |ui| {
		let Some(strong) = rc.upgrade() else { return };
		let again = match strong.try_borrow_mut() {
			Err(_) => true,
			Ok(mut st) => match st.resources.images.complete(ui, owner, &id, epoch) {
				None => st.resources.images.pending(&id, epoch),
				Some((result, nodes)) => {
					land_images(ui, &mut st, &id, epoch, result, nodes);
					false
				},
			},
		};
		if again {
			poll_image(ui, owner, rc, id, epoch);
		}
	});
}

/// Patches only mounted subscribers; no document/subtree replay is needed.
fn land_images(
	ui: &mut Document,
	st: &mut State,
	id: &str,
	epoch: u64,
	result: Result<Upload, Missing>,
	nodes: Vec<String>,
) {
	let mut landed = false;
	for node in nodes {
		if thumb::land(ui, st, id, epoch, &result, &node) {
			landed = true;
			continue;
		}
		let click = Click::of(st, &node);
		let Some(m) = st.nodes.get_mut(&node) else {
			st.resources.images.release(ui, id, &node);
			continue;
		};
		let el = m.el;
		let Some(s) = m
			.state
			.as_mut()
			.and_then(|state| state.downcast_mut::<ImageState>())
		else {
			st.resources.images.release(ui, id, &node);
			continue;
		};
		if s.loading != Some(epoch) || s.shown.as_ref().is_none_or(|shown| shown.blob != id) {
			st.resources.images.release(ui, id, &node);
			continue;
		}
		s.loading = None;
		clear_picture(ui, el, s);
		match &result {
			Ok(upload) => {
				s.frames = Some(Rc::clone(&upload.frames));
				s.pixels = upload.pixels;
				frame(ui, el, s.over, Rc::clone(&upload.frames), upload.pixels);
			},
			&Err(why) => {
				if why == Missing::Absent {
					s.raster = false;
					st.resources.images.release(ui, id, &node);
				}
				let alt = &s.shown.as_ref().expect("a pending image is shown").alt;
				placeholder(ui, el, s.over, alt, why);
			},
		}
		ui.toggle_class(el, "missing", s.frames.is_none());
		show_click(ui, el, s, click);
		size_image(ui, el, s, s.shown.as_ref().expect("a pending image is shown"));
		// Fits above an image may depend on its now-known natural height.
		for ancestor in ui.ancestors(el) {
			if let Some(id) = ui
				.node(ancestor)
				.attr("data-id".into())
				.and_then(|v| v.text())
			{
				st.refit.push(id.into_owned());
			}
		}
		st.dirty = true;
		landed = true;
	}
	if landed {
		// The host's sync/fit precedes app callbacks. Give its queued
		// ancestor fits a frame even when this was the final decode.
		let now = ui.now;
		ui.wake_at(now);
	}
}

/// A wire number as CSS px.
#[expect(clippy::cast_possible_truncation, reason = "CSS px sizes fit f32")]
const fn px(v: f64) -> f32 {
	v as f32
}

/// Removes the drawn picture (frame, SVG or placeholder) from `el`, keeping
/// the children's overlay and the pen.
fn clear_picture(ui: &mut Document, el: NodeId, s: &ImageState) {
	for child in ui.children(el).to_vec() {
		if ![s.over, s.edit].contains(&Some(child)) && ui.node(child).pseudo.is_none() {
			ui.remove(child);
		}
	}
}

/// Mounts the painted frame of upload `frames` into `el`, before `over`.
/// The frame's `object-fit` places the pixels (natural size: the decoded
/// px), clipped to its content box; `image-rendering` samples them. An
/// animation starts at its first paint, shows the frame the document clock
/// is on and asks for a repaint when the next one is due while in view;
/// seeking the timeline (`motion-at`) moves its start.
fn frame(
	ui: &mut Document,
	el: NodeId,
	over: Option<NodeId>,
	frames: Rc<FrameSet>,
	pixels: (u32, u32),
) {
	let frame = painted(ui, frames, pixels, RADIUS);
	ui.add_class(frame, "sf-img-frame");
	ui.insert_before(el, frame, over);
}

/// An upload's painted `img` (see [`frame`]): the frame the document clock
/// is on.
struct Picture {
	/// The upload's frames.
	frames:  Rc<FrameSet>,
	/// The decoded size, px.
	natural: Size,
	/// Corner radius, CSS px.
	radius:  f32,
	/// When the animation started on the document clock (NaN before its
	/// first paint), shared with the node's seek hook.
	start:   Rc<Cell<f64>>,
}

impl Painted for Picture {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let Self { frames, natural, radius, start } = self;
		let (index, next) = if frames.animated() {
			if start.get().is_nan() {
				start.set(cx.now);
			}
			let (index, next) = anim::frame_at(&frames.delays, frames.plays, cx.now - start.get());
			(index, next.map(|at| start.get() + at))
		} else {
			(0, None)
		};
		if let Some(at) = next
			&& cx.in_view(cx.content)
		{
			cx.request_frame_at(at);
		}
		let Some(image) = cx.image(frames.keys[index]) else {
			return;
		};
		let rect = cx.object_rect(*natural);
		let shown = rect.intersect(&cx.content).raw();
		let rect = rect.raw();
		if shown.is_empty() {
			return;
		}
		let radii = gfx::Radii::all(*radius * cx.style.zoom());
		let sampling = cx.image_sampling();
		if shown == rect {
			cx.scene.image(rect, radii, image, 1.0, sampling);
		} else {
			cx.scene.push_clip(shown, radii);
			cx.scene.image(rect, gfx::Radii::ZERO, image, 1.0, sampling);
			cx.scene.pop_clip();
		}
	}
}

/// A detached `img` painting upload `frames` (decoded size `pixels`) with
/// corners of `radius` px (see [`frame`]).
#[expect(clippy::cast_precision_loss, reason = "decoded sides are at most MAX_SIDE px")]
fn painted(ui: &mut Document, frames: Rc<FrameSet>, pixels: (u32, u32), radius: f32) -> NodeId {
	let natural = Size::new(pixels.0 as f32, pixels.1 as f32);
	// An `img` is replaced content: its intrinsic size (the decoded px,
	// unless the caller sets another) keeps the ratio as one side follows
	// the other.
	let frame = ui.create(Tag::Img);
	ui.set_intrinsic(frame, Some(natural));
	// When the animation started on the document clock (NaN before its
	// first paint).
	let start = Rc::new(Cell::new(f64::NAN));
	if frames.animated() {
		let start = Rc::clone(&start);
		ui.set_painter_timeline(frame, Some(Rc::new(move |now, elapsed| start.set(now - elapsed))));
	}
	ui.set_painted(frame, Picture { frames, natural, radius, start });
	frame
}

/// What zooming image blob `blob`, drawn in element `el`, shows
/// ([`crate::Output::Zoom`]): an SVG drawn in its host's colors as `el`
/// shows it ([`standalone_svg`] in the palette `el` holds), any other blob as
/// it is. Its figure tokens and `currentColor` mean nothing away from `el`:
/// the viewer would draw them black.
pub(crate) fn zoomed(ui: &Document, el: NodeId, blob: &Blob) -> Arc<[u8]> {
	let themed = || {
		if blob.file_type() != Some(FileType::Svg) {
			return None;
		}
		let source = std::str::from_utf8(blob.bytes())
			.ok()
			.filter(|s| host_colored(s))?;
		let palette = PaletteVars::default().read(&ui.node(el).style().computed);
		standalone_svg(ui, el, source, &palette)
	};
	themed().map_or_else(|| blob.shared(), |svg| Arc::from(svg.into_bytes()))
}

/// Whether SVG `source` draws in its host's colors: figure tokens
/// (`var(--fg)` …) or `currentColor`.
fn host_colored(source: &str) -> bool {
	source.contains("var(")
		|| source
			.as_bytes()
			.array_windows::<12>()
			.any(|w| w.eq_ignore_ascii_case(b"currentcolor"))
}

/// SVG `source` drawn standalone in `palette` over the page color under
/// element `el`, made opaque (a glass window's page is translucent): what a
/// zoomed SVG figure ([`crate::Output::Figure`]) or host-colored SVG image
/// ([`zoomed`]) shows. `None` without a page color or when it does not parse.
pub(crate) fn standalone_svg(
	ui: &Document,
	el: NodeId,
	source: &str,
	palette: &Palette,
) -> Option<String> {
	let page = ui
		.node(el)
		.style()
		.computed
		.var_color("--bg-2")?
		.to_rgba8()
		.rgb()
		.opaque();
	figure::to_svg(source, palette, page)
}

/// Mounts SVG `bytes` into `el` (before `over`) as `.sf-img-svg[role=img]`.
/// Live DOM responds to CSS and keyframes, its figure tokens (`var(--fg)` …)
/// set on `.sf-img-svg` (`content.css`); complex SVGs paint into a div
/// ([`SvgPicture`]).
/// Returns the mounted root and natural size, or `None` if the bytes cannot be
/// parsed.
fn mount_svg(
	ui: &mut Document,
	el: NodeId,
	over: Option<NodeId>,
	bytes: &[u8],
	scope: &str,
) -> Option<(NodeId, (u32, u32))> {
	if bytes.len() > svg_mount::MAX_BYTES {
		return None;
	}
	let text = std::str::from_utf8(bytes).ok()?;
	let source = xml::Document::parse(text).ok()?;
	let (root, size) = match svg_mount::mount(ui, el, over, &source, Some(scope)) {
		Ok((root, size)) => {
			// Surface sizes the live root itself; nested SVGs keep their
			// dimensions.
			ui.remove_attr(root, "width");
			ui.remove_attr(root, "height");
			(root, size)
		},
		Err(svg_mount::Error::Unsupported) => {
			drop(source);
			let fonts = SvgFonts::of(&mut ui.fonts);
			let picture = SvgPicture::new(bytes, fonts, text.contains("var("))?;
			let size = picture.size;
			let root = ui.create(Tag::Div);
			ui.set_painted(root, picture);
			ui.insert_before(el, root, over);
			(root, size)
		},
		Err(_) => return None,
	};
	ui.add_class(root, "sf-img-svg");
	ui.set_attr(root, "role", "img");
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "SVG sizes are small positive px"
	)]
	Some((root, (size.w.max(1.0).round() as u32, size.h.max(1.0).round() as u32)))
}

/// A standalone SVG drawn by the full renderer. One using `var()` draws the
/// figure tokens (`var(--fg)` …) in the palette its element holds
/// (`--fig-<token>`, [`PaletteVars`]): parsed at its first paint, and again
/// when that palette changes.
struct SvgPicture {
	/// The drawing; `None` until a themed one first paints, or while it does
	/// not parse.
	svg:    Option<MediaSvg>,
	/// The natural size in CSS px.
	size:   Size,
	/// A themed one's source.
	themed: Option<Themed>,
}

/// The source of an SVG using `var()` and the palette it was last parsed in.
struct Themed {
	source: Box<[u8]>,
	fonts:  SvgFonts,
	vars:   PaletteVars,
}

impl SvgPicture {
	/// Draws `bytes`, `themed` when they use `var()`; `None` when they are not
	/// an SVG (a themed one: when it has no size).
	fn new(bytes: &[u8], fonts: SvgFonts, themed: bool) -> Option<Self> {
		if themed {
			let size = stencil_media::probe(bytes)?;
			let themed = Themed { source: bytes.into(), fonts, vars: PaletteVars::default() };
			return Some(Self { svg: None, size, themed: Some(themed) });
		}
		let svg = MediaSvg::parse(bytes, Some(&fonts)).ok()?;
		Some(Self { size: svg.size(), svg: Some(svg), themed: None })
	}
}

impl Themed {
	/// The source with its figure tokens in `palette`; `None` when it does
	/// not parse.
	fn parse(&self, palette: Palette) -> Option<MediaSvg> {
		// Text without a family takes the host's sans face, close to the UI font
		// it would inherit in a live mount, not the renderer's serif default.
		let options = SvgOptions {
			font_family: "sans-serif".to_owned(),
			properties: palette.properties(),
			typesetter: Some(self.fonts.typesetter()),
			..SvgOptions::default()
		};
		MediaSvg::parse_with(&self.source, options)
			.inspect_err(|e| tracing::debug!(error = %e, "a themed SVG image does not parse"))
			.ok()
	}
}

impl Painted for SvgPicture {
	/// Parses a themed SVG again when its element's palette changed, then
	/// draws it centered in the content box at its aspect ratio.
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		if let Some(themed) = &mut self.themed {
			let parsed = themed.vars.last();
			let palette = themed.vars.read(cx.style);
			if parsed != Some(palette) {
				self.svg = themed.parse(palette);
			}
		}
		let Some(svg) = &self.svg else {
			return;
		};
		let scale = (cx.content.raw().w / self.size.w).min(cx.content.raw().h / self.size.h);
		let dest = gfx::Rect::from_center_size(cx.content.raw().center(), self.size * scale);
		let look = Look { current: cx.style.color(P::Color), ..Look::default() };
		svg.drawing().draw(cx.scene, dest, &look);
	}

	fn measure(
		&self,
		doc: &Document,
		node: NodeId,
		_known: [Option<f32>; 2],
		available: [AvailableSpace; 2],
	) -> Option<Size> {
		let size = doc.node(node).intrinsic.unwrap_or(self.size);
		let width = available[0].unwrap_or(size.w).max(0.0);
		Some(Size::new(width, width * (size.h / size.w)))
	}
}

/// Mounts the placeholder card into `el`, before `over`.
fn placeholder(ui: &mut Document, el: NodeId, over: Option<NodeId>, alt: &str, why: Missing) {
	let card = ui.create(Tag::Div);
	ui.add_class(card, "sf-img-card");
	ui.set_attr(card, "role", "img");
	ui.set_attr(
		card,
		"aria-busy",
		if why == Missing::Loading {
			"true"
		} else {
			"false"
		},
	);
	ui.set_attr(card, "title", match why {
		Missing::Absent => tr!("media.the_image_data_has_not_arrived"),
		Missing::Loading => tr!("media.the_image_is_loading"),
		Missing::Undecodable => tr!("media.not_an_image_format_tern_can"),
	});
	let icon = ui.create(Tag::Span);
	ui.add_class(icon, "sf-img-ic");
	chips::append_icon(ui, icon, Icon::Image);
	ui.append(card, icon);
	let text = ui.create(Tag::Span);
	ui.add_class(text, "sf-img-alt");
	let status = if why == Missing::Loading {
		tr!("media.image_loading")
	} else {
		tr!("media.image_unavailable")
	};
	let label = if alt.is_empty() {
		if why == Missing::Loading {
			tr!("media.image_loading_2")
		} else {
			tr!("media.image_unavailable_2")
		}
	} else {
		std::borrow::Cow::Borrowed(alt)
	};
	ui.append_text(text, &label);
	ui.append(card, text);
	ui.insert_before(el, card, over);
	ui.set_attr(card, "aria-label", tr!("media.image_label", label = label, status = status));
}

/// Returns the image's upload reference to the view's idle cache.
pub fn unmount(ui: &mut Document, st: &mut State, m: &Mounted) {
	if let Some(s) = m.get::<ImageState>()
		&& s.raster
		&& let Some(shown) = &s.shown
	{
		let id = ui
			.node(m.el)
			.attr("data-id".into())
			.and_then(|v| v.text())
			.map(|id| id.into_owned());
		if let Some(id) = id {
			st.resources.images.release(ui, &shown.blob, &id);
		}
	}
}

#[cfg(test)]
#[path = "../../../../lib/gfx/tests/support/device.rs"]
mod test_gpu;

#[cfg(test)]
mod tests {
	use stencil_ui::{
		SvgElement,
		picture::{self, Picture},
		text::FontSystem,
	};

	use super::*;

	test_gpu::batch!(shared_device_regressions:
		external_svg_image_uses_the_retained_renderer,
		inline_svg_style_is_resolved_and_mounted_as_a_painted_image,
	);

	/// `svg` at 1× through the export path, straight alpha.
	fn render(svg: &MediaSvg) -> stencil_image::Bitmap {
		let gpu = test_gpu::device().expect("GPU");
		let picture = Picture::at_scale(svg.clone(), 1.0).unwrap();
		picture::render(&gpu, &mut gfx::Renderer::new(&gpu), &mut FontSystem::new(), &picture)
			.unwrap()
			.unpremultiply()
	}

	/// A 1×1 two-frame GIF: red for 100 ms, then blue for 200 ms, looping
	/// forever when `forever` (a NETSCAPE block), else playing once.
	fn gif(forever: bool) -> Vec<u8> {
		let mut gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\xff".to_vec();
		if forever {
			gif.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
		}
		for (delay_cs, lzw) in [(10u8, 0x44u8), (20, 0x4c)] {
			gif.extend_from_slice(&[0x21, 0xf9, 4, 0, delay_cs, 0, 0, 0]);
			gif.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
			gif.extend_from_slice(&[2, 2, lzw, 1, 0]);
		}
		gif.push(0x3b);
		gif
	}

	#[test]
	fn animated_gifs_decode_every_frame_with_delays_and_plays() {
		let decoded = decode(&gif(true), MAX_SIDE).expect("GIF");
		assert_eq!((decoded.width, decoded.height, decoded.plays), (1, 1, 0));
		assert_eq!(decoded.frames, [(vec![255, 0, 0, 255], 100), (vec![0, 0, 255, 255], 200)]);
		assert_eq!(decode(&gif(false), MAX_SIDE).expect("GIF").plays, 1);
		// A still decodes to one frame with no delay.
		let still = decode(&png(2, 1), MAX_SIDE).expect("PNG");
		assert_eq!((still.width, still.frames.len(), still.frames[0].1), (2, 1, 0));
	}

	/// A phone decodes a picture no larger than its screen: fitted to the
	/// side, laid out at its own size all the same, and never upscaled.
	#[test]
	fn pictures_decode_fitted_to_the_screen_and_keep_their_natural_size() {
		let wide = decode(&png(64, 32), 16).expect("PNG");
		assert_eq!((wide.width, wide.height), (16, 8), "fitted to the side");
		assert_eq!(wide.frames[0].0.len(), 16 * 8 * 4, "only the fitted pixels");
		assert_eq!(wide.natural, (64, 32), "laid out at its own size");
		let small = decode(&png(8, 4), 16).expect("PNG");
		assert_eq!((small.width, small.height, small.natural), (8, 4, (8, 4)), "never upscaled");

		let mut ui = Document::new();
		ui.set_viewport(390.0, 844.0, 3.0);
		assert_eq!(decode_side(&ui, true), 2532, "the screen's long side in device px");
		assert_eq!(decode_side(&ui, false), MAX_SIDE, "a window decodes as large as it may");
	}

	/// Real straight-alpha pixels shared by the cache/job regressions.
	fn png(width: u32, height: u32) -> Arc<[u8]> {
		let mut bytes = Vec::new();
		stencil_image::encode_png(
			width,
			height,
			&vec![stencil_ui::color::Rgba8::new(120, 80, 40, 128); (width * height) as usize],
			&mut bytes,
		)
		.expect("PNG");
		bytes.into()
	}

	/// Acquiring a miss never installs an upload, even if its worker finishes.
	fn queued(cache: &mut ImageCache, id: &str, node: &str, bytes: Arc<[u8]>) -> u64 {
		let Acquired::Loading { epoch, start: true } = cache.acquire(id, node, bytes) else {
			panic!("a cache miss queues one job")
		};
		epoch
	}

	fn cache_view() -> (Document, NodeId, ImageCache) {
		let mut ui = Document::new();
		let main = ui.create(Tag::Div);
		ui.append(ui.body(), main);
		(ui, main, ImageCache::default())
	}

	/// Waits only in the regression: production callbacks never block.
	fn complete(
		cache: &mut ImageCache,
		ui: &mut Document,
		main: NodeId,
		id: &str,
		epoch: u64,
	) -> Completed {
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
		loop {
			if let Some(completed) = cache.complete(ui, main, id, epoch) {
				return completed;
			}
			assert!(std::time::Instant::now() < deadline, "decode timed out");
			std::thread::sleep(std::time::Duration::from_millis(1));
		}
	}

	#[test]
	fn a_burst_of_uploads_waits_for_refresh_not_document_time() {
		let mut ui = Document::new();
		ui.set_refresh_time(1.0);
		assert!(UploadBatch::reserve(&mut ui, 4));
		let large = usize::try_from(ANIMATION_BYTES).unwrap();
		assert!(!UploadBatch::reserve(&mut ui, large));
		assert!(!UploadBatch::reserve(&mut ui, 4), "smaller jobs can't jump the queue");
		ui.set_refresh_time(2.0);
		assert!(UploadBatch::reserve(&mut ui, large), "one oversized upload can land");
		assert!(!UploadBatch::reserve(&mut ui, 4));
		ui.set_refresh_time(3.0);
		assert!(UploadBatch::reserve(&mut ui, 4));
	}

	#[test]
	fn raster_cache_queues_once_shares_pixels_and_evicts_only_idle_uploads() {
		let png = png(1, 1);
		let (mut ui, main, mut cache) = cache_view();
		let epoch = queued(&mut cache, "first", "a", Arc::clone(&png));
		assert!(ui.images.is_empty(), "a miss does not decode/upload synchronously");
		assert!(matches!(
			cache.acquire("first", "b", Arc::clone(&png)),
			Acquired::Loading { epoch: shared, start: false } if shared == epoch
		));
		let (first, users) = complete(&mut cache, &mut ui, main, "first", epoch);
		let first = first.expect("first upload");
		assert_eq!(users.len(), 2);
		assert_eq!(first.pixels, (1, 1));
		assert_eq!(
			ui.images[&first.frames.keys[0]]
				.pending
				.as_ref()
				.expect("pixels")
				.bytes,
			[60, 40, 20, 128],
			"workers preserve premultiplied RGBA8"
		);
		cache.release(&mut ui, "first", "a");
		cache.trim(&mut ui, 0);
		assert!(matches!(
			cache.acquire("first", "c", Arc::clone(&png)),
			Acquired::Ready(upload) if Rc::ptr_eq(&upload.frames, &first.frames)
		));
		cache.release(&mut ui, "first", "b");
		cache.release(&mut ui, "first", "c");
		assert!(matches!(
			cache.acquire("first", "d", Arc::clone(&png)),
			Acquired::Ready(upload) if Rc::ptr_eq(&upload.frames, &first.frames)
		));
		cache.release(&mut ui, "first", "d");
		cache.trim(&mut ui, 0);
		assert!(!ui.images.contains_key(&first.frames.keys[0]));
		let epoch = queued(&mut cache, "first", "e", png);
		let next = complete(&mut cache, &mut ui, main, "first", epoch)
			.0
			.expect("new upload");
		assert_ne!(next.frames.keys[0], first.frames.keys[0]);
		cache.release(&mut ui, "first", "e");
		cache.prune(&mut ui, &Surfaces::default());
		assert!(!ui.images.contains_key(&next.frames.keys[0]));
		cache.clear(&mut ui);
		assert!(cache.entries.is_empty());
	}

	#[test]
	fn raster_failures_resolve_once_without_uploading_and_obey_limits() {
		let (mut ui, main, mut cache) = cache_view();
		for (id, bytes) in [
			("invalid", Arc::<[u8]>::from(&b"\x89PNG\r\n\x1a\ninvalid"[..])),
			("oversized", png(MAX_SIDE + 1, 1)),
		] {
			let epoch = queued(&mut cache, id, "node", Arc::clone(&bytes));
			assert!(matches!(
				complete(&mut cache, &mut ui, main, id, epoch).0,
				Err(Missing::Undecodable)
			));
			assert!(matches!(
				cache.acquire(id, "node", bytes),
				Acquired::Missing(Missing::Undecodable)
			));
			cache.release(&mut ui, id, "node");
		}
		assert!(ui.images.is_empty(), "errors never allocate uploads");
	}

	#[test]
	fn raster_unmount_replacement_and_clear_discard_stale_completions() {
		let (mut ui, main, mut cache) = cache_view();
		let bytes = png(2, 1);
		let old = queued(&mut cache, "same", "node", Arc::clone(&bytes));
		cache.release(&mut ui, "same", "node");
		assert!(cache.complete(&mut ui, main, "same", old).is_none());
		assert!(!cache.pending("same", old));
		let new = queued(&mut cache, "same", "node", bytes);
		assert_ne!(old, new);
		assert!(cache.complete(&mut ui, main, "same", old).is_none());
		let upload = complete(&mut cache, &mut ui, main, "same", new)
			.0
			.expect("replacement");
		assert_eq!(
			ui.images
				.values()
				.filter(|entry| entry.size != [0, 0])
				.count(),
			1
		);
		cache.clear(&mut ui);
		assert!(!ui.images.contains_key(&upload.frames.keys[0]));
		assert!(cache.complete(&mut ui, main, "same", new).is_none());
		let pending = queued(&mut cache, "pending", "node", png(1, 1));
		cache.clear(&mut ui);
		assert!(cache.complete(&mut ui, main, "pending", pending).is_none());
		assert!(cache.entries.is_empty());
	}

	#[test]
	fn raster_source_eviction_cancels_pending_pixels_and_can_retry_on_arrival() {
		let (mut ui, main, mut cache) = cache_view();
		let bytes = png(2, 1);
		let epoch = queued(&mut cache, "source", "node", Arc::clone(&bytes));
		cache.prune(&mut ui, &Surfaces::default());
		assert!(matches!(
			cache.complete(&mut ui, main, "source", epoch),
			Some((Err(Missing::Absent), _))
		));
		assert!(ui.images.is_empty());
		cache.release(&mut ui, "source", "node");
		let replacement = queued(&mut cache, "source", "node", bytes);
		assert_ne!(replacement, epoch);
		assert!(
			complete(&mut cache, &mut ui, main, "source", replacement)
				.0
				.is_ok()
		);

		// Arrival before the absent callback runs preserves the old pending
		// subscribers and its already-scheduled generation.
		let bytes = png(1, 2);
		let epoch = queued(&mut cache, "race", "old", Arc::clone(&bytes));
		cache.prune(&mut ui, &Surfaces::default());
		assert!(matches!(
			cache.acquire("race", "new", bytes),
			Acquired::Loading { epoch: same, start: false } if same == epoch
		));
		let (upload, users) = complete(&mut cache, &mut ui, main, "race", epoch);
		assert!(upload.is_ok());
		assert_eq!(users.len(), 2);
		assert_eq!(cache.decoding, 0);
	}

	#[test]
	fn raster_idle_cache_bounds_small_image_bookkeeping_too() {
		let (mut ui, main, mut cache) = cache_view();
		for i in 0..=IDLE_IMAGES {
			let id = format!("image{i}");
			let epoch = queued(&mut cache, &id, "node", png(u32::try_from(i + 1).expect("small"), 1));
			assert!(complete(&mut cache, &mut ui, main, &id, epoch).0.is_ok());
			cache.release(&mut ui, &id, "node");
		}
		assert_eq!(cache.entries.len(), IDLE_IMAGES);
		assert_eq!(cache.idle.len(), IDLE_IMAGES);
		assert!(cache.idle.weight() <= IDLE_IMAGE_BYTES);
		assert_eq!(
			ui.images
				.values()
				.filter(|entry| entry.size != [0, 0])
				.count(),
			IDLE_IMAGES
		);
		cache.clear(&mut ui);
		assert!(ui.images.is_empty());
	}

	#[test]
	fn math_sources_pick_delimiters_by_display() {
		assert_eq!(math_source("a^2\n\n+ b", true), "$$\na^2\n+ b\n$$\n");
		assert_eq!(math_source(" x\ny ", false), "\\(x y\\)");
	}

	#[test]
	fn live_svg_keeps_attributes_and_prefixes_ids() {
		let src = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:link="http://www.w3.org/1999/xlink" width="64" height="32" viewBox="0 0 64 32" font-family="Geist, sans-serif" letter-spacing="1"><linearGradient id="g"><stop offset="0"/></linearGradient><path id="p" d="M0 0h1" fill="url(#g)" mask="url( '#m')" stroke="url(other.svg#g)" tabindex="0"/><svg width="8" height="4"><use link:href="#p"/></svg><text><tspan>caption</tspan></text></svg>"##;
		let mut ui = Document::new();
		let body = ui.body();
		let (root, pixels) = mount_svg(&mut ui, body, None, src, "n1").expect("SVG mounted");
		assert_eq!(pixels, (64, 32));
		assert_eq!(ui.node(root).tag(), Some(Tag::Svg));
		let attr = |node, name| {
			ui.attr(node, name)
				.and_then(stencil_ui::AttrValue::text)
				.unwrap()
		};
		// Attributes the drawing relies on reach the cascade; only the outer
		// viewport's dimensions come from the surface's sizing.
		assert_eq!(attr(root, "viewBox"), "0 0 64 32");
		assert_eq!(attr(root, "font-family"), "Geist, sans-serif");
		assert_eq!(attr(root, "letter-spacing"), "1");
		assert!(ui.attr(root, "width").is_none());
		assert!(ui.attr(root, "height").is_none());
		let [grad, path, nested, text] = ui.children(root) else {
			panic!("SVG children")
		};
		assert_eq!(ui.node(*grad).tag(), Some(Tag::SvgElement(SvgElement::LinearGradient)));
		assert_eq!(attr(*grad, "id"), "n1-g");
		assert_eq!(attr(*path, "id"), "n1-p");
		assert_eq!(attr(*path, "d"), "M0 0h1");
		assert_eq!(attr(*path, "fill"), "url(#n1-g)");
		assert_eq!(attr(*path, "mask"), "url(#n1-m)");
		assert_eq!(attr(*path, "stroke"), "url(other.svg#g)");
		assert!(ui.attr(*path, "tabindex").is_none());
		let [use_el] = ui.children(*nested) else {
			panic!("nested SVG child")
		};
		assert_eq!(ui.node(*nested).tag(), Some(Tag::Svg));
		assert_eq!(attr(*nested, "width"), "8");
		assert_eq!(attr(*nested, "height"), "4");
		assert_eq!(ui.node(*use_el).tag(), Some(Tag::SvgElement(SvgElement::Use)));
		assert_eq!(attr(*use_el, "xlink:href"), "#n1-p");
		let [tspan] = ui.children(*text) else {
			panic!("text span")
		};
		assert_eq!(ui.node(*tspan).tag(), Some(Tag::SvgElement(SvgElement::Tspan)));
		assert_eq!(ui.text_content(*tspan), "caption");
		assert!(mount_svg(&mut ui, body, None, b"<html/>", "n1").is_none());
		assert!(
			mount_svg(&mut ui, body, None, &vec![b' '; svg_mount::MAX_BYTES + 1], "n1").is_none()
		);
	}

	/// The drawing of the SVG picture painted at `node`, if any.
	fn drawing(ui: &Document, node: NodeId) -> Option<MediaSvg> {
		ui.painted::<SvgPicture>(node)?.svg.clone()
	}

	#[cfg_attr(not(target_os = "macos"), test)]
	fn external_svg_image_uses_the_retained_renderer() {
		let mut ui = Document::new();
		let body = ui.body();
		let source = br#"<svg width="8" height="4"><rect width="8" height="4" fill="blue"/>
			<image href="file:///not-a-host-asset.png" width="8" height="4"/></svg>"#;
		let (root, pixels) = mount_svg(&mut ui, body, None, source, "n1").expect("SVG mounted");
		assert_eq!(pixels, (8, 4));
		let bitmap =
			render(&drawing(&ui, root).expect("external image requires the retained renderer"));
		assert_eq!(bitmap.pixel(4, 2).0, [0, 0, 255, 255]);
	}

	#[cfg_attr(not(target_os = "macos"), test)]
	fn inline_svg_style_is_resolved_and_mounted_as_a_painted_image() {
		let src = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 32"><rect width="64" height="32" style="fill:#ff0000"/></svg>"#;
		let mut ui = Document::new();
		ui.set_viewport(20.0, 40.0, 1.0);
		let el = ui.create(Tag::Div);
		let root = ui.root();
		ui.append(root, el);
		let (child, pixels) = mount_svg(&mut ui, el, None, src, "n1").expect("SVG mounted");
		assert_eq!(ui.node(child).tag(), Some(Tag::Div));
		let bitmap =
			render(&drawing(&ui, child).expect("inline SVG styles require the full renderer"));
		assert_eq!(bitmap.pixel(32, 16).0, [255, 0, 0, 255]);
		let state = ImageState { vector: true, pixels, ..ImageState::default() };
		let shown = Shown {
			builtin: String::new(),
			blob:    String::new(),
			alt:     String::new(),
			size:    (None, None),
			max_h:   None,
		};
		size_image(&mut ui, el, &state, &shown);
		assert_eq!(ui.rect(child).raw().size(), Size::new(20.0, 10.0));
	}

	#[test]
	fn painted_figure_tokens_draw_in_the_palette_their_element_holds() {
		let src = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 4"><style>rect{fill:var(--surface)}</style><rect width="8" height="4"/></svg>"#;
		let gpu = gfx::Gpu::new().expect("GPU");
		let mut renderer = gfx::Renderer::new(&gpu);
		let mut ui = Document::new();
		ui.set_viewport(16.0, 16.0, 1.0);
		let el = ui.create(Tag::Div);
		let root = ui.root();
		ui.append(root, el);
		let (child, pixels) = mount_svg(&mut ui, el, None, src, "n1").expect("SVG mounted");
		assert_eq!(pixels, (8, 4));
		let mut center = |ui: &mut Document, surface: &str| {
			ui.style(el).var("--fig-surface", surface);
			ui.update(0.0);
			ui.scene(&gpu, &mut renderer);
			let svg = drawing(ui, child).expect("drawn in its element's palette");
			render(&svg).pixel(4, 2).0
		};
		assert_eq!(center(&mut ui, "#00ff00"), [0, 255, 0, 255]);
		assert_eq!(center(&mut ui, "#0000ff"), [0, 0, 255, 255], "a new palette draws it again");
	}

	#[test]
	fn builtin_images_keep_their_animation_hooks() {
		let mut doc = Document::new();
		let body = doc.body();
		for (index, (name, svg)) in BUILTIN_IMAGES.iter().enumerate() {
			let source = xml::Document::parse(str::from_utf8(svg).unwrap()).unwrap();
			let (root, size) = svg_mount::mount(&mut doc, body, None, &source, None)
				.unwrap_or_else(|_| panic!("{name} mounts as DOM"));
			assert!(size.w > 0.0 && size.h > 0.0, "{name}");
			if index == 0 {
				for hook in [".trace", ".mark", ".s0", ".s1", ".s2"] {
					assert!(!doc.query_all_in(root, hook).unwrap().is_empty(), "{hook}");
				}
			}
		}
	}

	#[test]
	fn natural_size_completes_the_ratio_from_pixels() {
		assert_eq!(natural_size((Some(200.0), Some(50.0)), (10, 10)), Size::new(200.0, 50.0));
		assert_eq!(natural_size((Some(200.0), None), (400, 100)), Size::new(200.0, 50.0));
		assert_eq!(natural_size((None, Some(50.0)), (400, 100)), Size::new(200.0, 50.0));
		assert_eq!(natural_size((None, None), (400, 100)), Size::new(400.0, 100.0));
	}
}
