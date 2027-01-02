//! [`VideoView`]: the GPU video player (`Mode::Video`).
//!
//! Native video streams open off-thread via `stencil_code::work`; the browser
//! opens in-memory video on the UI thread. The view presents
//! zero-copy `IOSurface` frames on macOS (`add_external_image`) or in-place
//! updated premultiplied RGBA8 textures (`update_image`) with zero per-frame
//! DOM relayout. The picture fills the view; its transport floats over its
//! foot (`.ed-video-hud`): a timeline across the whole width over a row of
//! glass pills (play · frame steps · mute, its volume sliding out under the
//! pointer · time, then speed · loop at the end). Nothing shows over the
//! picture until the pointer moves over the video; the controls stay while
//! the pointer rests on them or a pause sits under it, and for a moment
//! after a key acts or a tap asks for them. The root carries `hud` while
//! they show, `playing` while the video plays, and `--ed-video-ar` (the
//! frame's width over its height) once known, for hosts that size the view
//! to the video's shape.

use std::{
	cell::{Cell, RefCell},
	path::{Path, PathBuf},
	rc::Rc,
	sync::Arc,
};

use stencil_av::{MediaSource, VideoFrame, VideoInfo, VideoPlayer};
use stencil_code::MenuContext;
#[cfg(not(target_arch = "wasm32"))]
use stencil_code::work::{self, Budget, Handle, Task};
use stencil_color::Rgba;
use stencil_icons::Icon;
use stencil_kit::{decorative_icon, toast};
use stencil_math::{Rect, Size};
use stencil_thread::Wake;
use stencil_ui::{
	ClipboardData, Document, Event, EventKind, ImageKey, Key, NodeId, PaintCx, Painted,
	PointerButton, PointerType, VarColor,
	gfx::{self, Radii, Sampling},
	ui,
};

use super::{
	VolumeBarPainted, VolumeBarState, format_fps, format_rate, format_time_pair, format_timecode,
	fraction_x, is_secondary_click, media_extension, next_rate, set_button_icon, set_vol_drag,
};
use crate::{EditorAction, EditorPolicy, host::with_state};

/// How long the transport bar stays after the pointer last moved over a
/// playing video, a key acted or a tap raised it (ms).
const HUD_IDLE_MS: f64 = 2_500.0;

/// Identifies the source currently loaded or opening in [`VideoView`].
#[derive(Clone, Default)]
enum VideoSourceKey {
	#[default]
	None,
	Path(PathBuf),
	Bytes(Arc<[u8]>),
}

impl VideoSourceKey {
	/// Whether both name the same file or the same bytes.
	fn same(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::Path(a), Self::Path(b)) => a == b,
			(Self::Bytes(a), Self::Bytes(b)) => Arc::ptr_eq(a, b),
			_ => false,
		}
	}
}

/// Where a video stands, carried between two players of it (an inline one
/// and the host's larger view, [`crate::VideoFocus`]):
/// [`VideoView::handoff`] takes it, [`VideoView::resume`] goes on from it.
#[derive(Clone)]
pub struct Handoff {
	key:     VideoSourceKey,
	source:  MediaSource,
	at:      f64,
	playing: bool,
}

/// Background worker task opening [`VideoPlayer`].
#[cfg(not(target_arch = "wasm32"))]
struct OpenVideoTask {
	source:   MediaSource,
	headless: bool,
	wake:     Wake,
	done:     bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Task for OpenVideoTask {
	type Out = Result<VideoPlayer, String>;

	fn run(&mut self, _budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		if !self.done {
			self.done = true;
			let res = VideoPlayer::open(self.source.clone(), self.headless, Some(self.wake.clone()))
				.map_err(|err| err.to_string());
			out.push(res);
		}
		true
	}
}

/// A video frame in a document. Remove its key when no painter needs it.
#[derive(Clone, Copy)]
pub struct VideoTexture {
	/// The image to sample until the next upload.
	pub key:  ImageKey,
	/// The frame's natural dimensions in pixels.
	pub size: Size,
	external: bool,
}

impl VideoTexture {
	/// Reuses an owned texture of the same size, or replaces and retires it.
	/// Pass `None` to keep the preceding frame available for a transition.
	pub fn upload(
		doc: &mut Document,
		owner: NodeId,
		previous: Option<Self>,
		frame: VideoFrame,
	) -> Self {
		let size = Size::new(frame.width() as f32, frame.height() as f32);
		let texture = match frame {
			#[cfg(target_os = "macos")]
			VideoFrame::External { image, .. } => {
				Self { key: doc.add_external_image(image), size, external: true }
			},
			VideoFrame::Rgba { width, height, pixels, .. } => {
				if let Some(old) = previous
					&& !old.external
					&& old.size == size
				{
					let region = gfx::ImageRegion { x: 0, y: 0, width, height };
					doc.update_image(old.key, region, &pixels, width as usize * 4);
					return old;
				}
				let key = doc.add_image_for(owner, gfx::ImageData {
					width,
					height,
					format: gfx::ImageFormat::Rgba8Premul,
					bytes: pixels.to_vec(),
				});
				Self { key, size, external: false }
			},
		};
		if let Some(old) = previous {
			doc.remove_image(old.key);
		}
		texture
	}
}

/// GPU painter for the `.ed-video-stage` video surface.
struct VideoStagePainted {
	state:  Rc<Cell<Option<VideoTexture>>>,
	bg_tok: VarColor,
}

impl VideoStagePainted {
	fn new(state: &Rc<Cell<Option<VideoTexture>>>) -> Self {
		Self { state: Rc::clone(state), bg_tok: VarColor::default() }
	}
}

impl Painted for VideoStagePainted {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let bounds = cx.content.raw();
		if bounds.w <= 0.0 || bounds.h <= 0.0 {
			return;
		}
		self.bg_tok.sync(cx.style, "--ed-video-bg");
		let bg = self.bg_tok.get(Rgba::new(0.04, 0.045, 0.055, 1.0));
		cx.scene.fill(bounds, Radii::ZERO, &gfx::Paint::Solid(bg));

		let Some(texture) = self.state.get() else {
			return;
		};
		let Some(img) = cx.image(texture.key) else {
			return;
		};

		let src_aspect = texture.size.w / texture.size.h;
		let dst_aspect = bounds.w / bounds.h;
		let (draw_w, draw_h) = if src_aspect > dst_aspect {
			(bounds.w, bounds.w / src_aspect)
		} else {
			(bounds.h * src_aspect, bounds.h)
		};
		let draw_x = bounds.x + (bounds.w - draw_w) * 0.5;
		let draw_y = bounds.y + (bounds.h - draw_h) * 0.5;
		let rect = Rect::new(draw_x, draw_y, draw_w, draw_h);
		cx.scene
			.image(rect, Radii::ZERO, img, 1.0, Sampling::Linear);
	}
}

/// Shared state read by [`TimelinePainted`].
#[derive(Default)]
struct TimelineState {
	progress:  f32,
	hover:     Option<f32>,
	scrubbing: bool,
}

/// GPU painter for the video timeline scrubber (`.ed-video-scrub`).
struct TimelinePainted {
	state:  Rc<RefCell<TimelineState>>,
	tokens: [VarColor; 4],
}

impl TimelinePainted {
	fn new(state: &Rc<RefCell<TimelineState>>) -> Self {
		Self { state: Rc::clone(state), tokens: Default::default() }
	}
}

impl Painted for TimelinePainted {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let (progress, hover, scrubbing) = {
			let st = self.state.borrow();
			(st.progress, st.hover, st.scrubbing)
		};
		let bounds = cx.content.raw();
		if bounds.w <= 4.0 || bounds.h <= 2.0 {
			return;
		}

		let [track_tok, fill_tok, hover_tok, knob_tok] = &mut self.tokens;
		track_tok.sync(cx.style, "--ed-video-track");
		fill_tok.sync(cx.style, "--ed-video-fill");
		hover_tok.sync(cx.style, "--ed-video-hover");
		knob_tok.sync(cx.style, "--ed-video-knob");

		let track_col = track_tok.get(Rgba::new(1.0, 1.0, 1.0, 0.22));
		let fill_col = fill_tok.get(Rgba::WHITE);
		let hover_col = hover_tok.get(Rgba::new(1.0, 1.0, 1.0, 0.34));
		let knob_col = knob_tok.get(Rgba::WHITE);

		let active = scrubbing || hover.is_some();
		let pad = 6.0;
		let track_w = (bounds.w - pad * 2.0).max(2.0);
		let track_h = if active { 5.0 } else { 3.5 };
		let track_x = bounds.x + pad;
		let track_y = bounds.y + (bounds.h - track_h) * 0.5;
		let track_r = Radii::all(track_h * 0.5);

		// Base track.
		cx.scene.fill(
			Rect::new(track_x, track_y, track_w, track_h),
			track_r,
			&gfx::Paint::Solid(track_col),
		);

		// Hover preview fill.
		if let Some(hover) = hover {
			let hw = track_w * hover.clamp(0.0, 1.0);
			if hw > 0.5 {
				cx.scene.fill(
					Rect::new(track_x, track_y, hw, track_h),
					track_r,
					&gfx::Paint::Solid(hover_col),
				);
			}
		}

		// Elapsed progress fill.
		let progress = progress.clamp(0.0, 1.0);
		let fill_w = track_w * progress;
		if fill_w > 0.5 {
			cx.scene.fill(
				Rect::new(track_x, track_y, fill_w, track_h),
				track_r,
				&gfx::Paint::Solid(fill_col),
			);
		}

		// Thumb knob.
		let knob_d = if scrubbing {
			13.0
		} else if hover.is_some() {
			11.0
		} else {
			8.0
		};
		let knob_x = track_x + fill_w - knob_d * 0.5;
		let knob_y = bounds.y + (bounds.h - knob_d) * 0.5;
		let knob_rect = Rect::new(knob_x, knob_y, knob_d, knob_d);
		cx.scene
			.fill(knob_rect, Radii::all(knob_d * 0.5), &gfx::Paint::Solid(knob_col));
		cx.scene.ring(
			knob_rect,
			Radii::all(knob_d * 0.5),
			1.0,
			&gfx::Paint::Solid(Rgba::new(0.0, 0.0, 0.0, 0.30)),
		);
	}
}

/// Handle to a mounted [`VideoView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VideoHandle {
	pub(crate) root: NodeId,
}

impl VideoHandle {
	/// Mounts a [`VideoView`] inside `parent`.
	pub fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> Self {
		VideoView::mount(doc, parent, waker)
	}

	/// Wraps an already-mounted `.ed-video` root node.
	#[must_use]
	pub const fn from_root(root: NodeId) -> Self {
		Self { root }
	}

	/// `.ed-video`.
	#[must_use]
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// Borrows the mounted [`VideoView`].
	#[must_use]
	pub fn get(self, doc: &Document) -> Option<&VideoView> {
		doc.state(self.root)
	}

	/// Borrows the mounted [`VideoView`] mutably alongside `doc`.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut VideoView) -> R,
	) -> Option<R> {
		with_state::<VideoView, R>(doc, self.root, f)
	}

	/// Advances one frame of playback; see [`VideoView::tick`].
	pub fn tick(self, doc: &mut Document, now: f64) -> bool {
		self.with(doc, |doc, v| v.tick(doc, now)).unwrap_or(false)
	}

	/// Releases playback resources and removes the `.ed-video` root node.
	pub fn unmount(self, doc: &mut Document) {
		if let Some(view) = doc.take_state::<VideoView>(self.root) {
			view.unmount(doc);
		}
	}
}

/// GPU video player view (`Mode::Video`).
pub struct VideoView {
	root:           NodeId,
	stage:          NodeId,
	hud:            NodeId,
	scrub:          NodeId,
	play_btn:       NodeId,
	time_el:        NodeId,
	rate_btn:       NodeId,
	loop_btn:       NodeId,
	mute_btn:       NodeId,
	vol_bar:        NodeId,
	error_box:      NodeId,
	error_detail:   NodeId,
	waker:          Wake,
	headless:       bool,
	source_key:     VideoSourceKey,
	#[cfg(not(target_arch = "wasm32"))]
	opening:        Option<Handle<Result<VideoPlayer, String>>>,
	player:         Option<VideoPlayer>,
	info:           Option<VideoInfo>,
	error:          Option<String>,
	stage_state:    Rc<Cell<Option<VideoTexture>>>,
	timeline_state: Rc<RefCell<TimelineState>>,
	vol_state:      Rc<RefCell<VolumeBarState>>,
	last_frame_seq: u64,
	shown_playing:  bool,
	shown_muted:    bool,
	shown_looping:  bool,
	shown_rate:     String,
	shown_time:     String,
	/// The frame's width over its height, as last written to `--ed-video-ar`.
	shown_ar:       Option<f32>,
	last_pos_secs:  f64,
	duration_secs:  Option<f64>,
	scrubbing_vol:  bool,
	/// What it opened last, for a [`Handoff`].
	source:         Option<MediaSource>,
	/// Where to go, and whether to play, once the opening source lands
	/// ([`VideoView::resume`]).
	#[cfg(not(target_arch = "wasm32"))]
	pending:        Option<(f64, bool)>,
	/// Whether a mouse or pen is over the view.
	hover:          bool,
	/// Whether it rests on the transport bar (which holds the bar up).
	over_hud:       bool,
	/// Until when (ms) the bar stays up without anything holding it.
	hud_until:      f64,
	/// The wake asked for at `hud_until`, so moves do not queue one each.
	hud_wake:       f64,
	/// Whether the root carries `hud`.
	shown_hud:      bool,
}

impl VideoView {
	/// Mounts a [`VideoView`] inside `parent`.
	pub fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> VideoHandle {
		let (mut stage, mut hud, mut scrub, mut play_btn, mut prev_btn, mut next_btn) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let (mut time_el, mut rate_btn, mut loop_btn, mut mute_btn, mut vol_bar) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let (mut full, mut full_btn, mut error_box, mut err_ic, mut error_detail) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let root = ui!(retain doc, parent =>
			<div class="ed-video" tabindex="0" role="region" aria-label={stencil_i18n::tr!("av.video_player")}>
				<div ref={&mut stage} class="ed-video-stage"/>
				<div ref={&mut hud} class="ed-video-hud" data-tip-clear="bar">
					<div ref={&mut scrub} class="ed-video-scrub" role="slider" aria-label={stencil_i18n::tr!("av.seek_timeline")}/>
					<div class="ed-video-row">
						<button ref={&mut play_btn} class="ed-av-play" title={stencil_i18n::tr!("av.play")} aria-label={stencil_i18n::tr!("av.play")}/>
						<div class="ed-av-group ed-av-steps">
							<button ref={&mut prev_btn} class="ed-av-btn" title={stencil_i18n::tr!("av.previous_frame_hint")} aria-label={stencil_i18n::tr!("av.previous_frame")}/>
							<button ref={&mut next_btn} class="ed-av-btn" title={stencil_i18n::tr!("av.next_frame_hint")} aria-label={stencil_i18n::tr!("av.next_frame")}/>
						</div>
						<div class="ed-av-group ed-av-volume">
							<button ref={&mut mute_btn} class="ed-av-btn" title={stencil_i18n::tr!("av.mute")} aria-label={stencil_i18n::tr!("av.toggle_mute")}/>
							<div ref={&mut vol_bar} class="ed-av-vol" role="slider" aria-label={stencil_i18n::tr!("av.volume")}/>
						</div>
						<span ref={&mut time_el} class="ed-av-time">"00:00 / --:--"</span>
						<span class="ed-av-sp"/>
						<div class="ed-av-group ed-av-opts">
							<button ref={&mut rate_btn} class="ed-av-rate" title={stencil_i18n::tr!("av.playback_speed")} aria-label={stencil_i18n::tr!("av.playback_speed")}>"1×"</button>
							<button ref={&mut loop_btn} class="ed-av-btn" title={stencil_i18n::tr!("media_image.loop")} aria-label={stencil_i18n::tr!("av.toggle_loop")}/>
						</div>
						<div ref={&mut full} class="ed-av-group ed-video-full">
							<button ref={&mut full_btn} class="ed-av-btn" title={stencil_i18n::tr!("av.full_screen_hint")} aria-label={stencil_i18n::tr!("av.full_screen")}/>
						</div>
					</div>
				</div>
				<div ref={&mut error_box} class="ed-av-error ed-off" role="alert">
					<span ref={&mut err_ic} class="ed-av-error-ic"/>
					<div class="ed-av-error-t">{stencil_i18n::tr!("av.cannot_play_video")}</div>
					<div ref={&mut error_detail} class="ed-av-error-s"/>
				</div>
			</div>
		);

		set_button_icon(doc, play_btn, Icon::Play);
		decorative_icon(doc, Icon::FramePrev, prev_btn);
		decorative_icon(doc, Icon::FrameNext, next_btn);
		decorative_icon(doc, Icon::Repeat, loop_btn);
		set_button_icon(doc, mute_btn, Icon::Volume);
		decorative_icon(doc, Icon::Warn, err_ic);
		// The host's larger view, if it has one: the player opens it, or as
		// that view goes back.
		let large = doc
			.context::<EditorPolicy>(root)
			.and_then(|p| p.video_focus.as_ref().map(|f| f.large));
		doc.toggle_class(full, "ed-off", large.is_none());
		if large == Some(true) {
			decorative_icon(doc, Icon::Shrink, full_btn);
			doc.set_attr(full_btn, "title", stencil_i18n::tr!("av.exit_full_screen_hint"));
			doc.set_attr(full_btn, "aria-label", stencil_i18n::tr!("av.exit_full_screen"));
		} else {
			decorative_icon(doc, Icon::Expand, full_btn);
		}

		doc.on(root, EventKind::KeyDown, move |doc, ev| on_keydown(doc, root, ev));
		doc.on(root, EventKind::PointerMove, move |doc, ev| on_pointer_move(doc, root, ev));
		doc.on(root, EventKind::PointerLeave, move |doc, ev| on_pointer_leave(doc, root, ev));
		doc.on(stage, EventKind::PointerDown, move |doc, ev| on_stage_down(doc, root, ev));
		#[cfg(target_arch = "wasm32")]
		doc.on(stage, EventKind::Click, move |doc, ev| {
			// For non-mouse pointers browsers grant activation on release,
			// which is when the engine dispatches this click.
			if ev.pointer.kind != PointerType::Mouse {
				on_stage_primary(doc, root, ev);
			}
		});
		doc.on(hud, EventKind::PointerDown, |_, ev| ev.stop());
		doc.on(hud, EventKind::PointerEnter, move |doc, ev| on_hud_hover(doc, root, ev, true));
		doc.on(hud, EventKind::PointerLeave, move |doc, ev| on_hud_hover(doc, root, ev, false));

		doc.on(scrub, EventKind::PointerDown, move |doc, ev| on_scrub_down(doc, root, ev));
		doc.on(scrub, EventKind::PointerMove, move |doc, ev| on_scrub_move(doc, root, ev));
		doc.on(scrub, EventKind::PointerUp, move |doc, ev| on_scrub_up(doc, root, ev));
		doc.on(scrub, EventKind::PointerCancel, move |doc, _| on_scrub_cancel(doc, root));
		doc.on(scrub, EventKind::PointerLeave, move |doc, _| on_scrub_leave(doc, root));

		for btn in [play_btn, prev_btn, next_btn, rate_btn, loop_btn, mute_btn, full_btn] {
			doc.on(btn, EventKind::PointerDown, |_, ev| ev.stop());
		}
		doc.on(full_btn, EventKind::Click, move |doc, _| {
			focus_toggle(doc, root);
		});
		doc.on(play_btn, EventKind::Click, move |doc, _| {
			with_video(doc, root, |doc, v| v.toggle(doc));
		});
		doc.on(prev_btn, EventKind::Click, move |doc, _| {
			with_video(doc, root, |doc, v| v.step_frame(doc, -1));
		});
		doc.on(next_btn, EventKind::Click, move |doc, _| {
			with_video(doc, root, |doc, v| v.step_frame(doc, 1));
		});
		doc.on(rate_btn, EventKind::Click, move |doc, _| {
			with_video(doc, root, |doc, v| v.cycle_rate(doc));
		});
		doc.on(loop_btn, EventKind::Click, move |doc, _| {
			with_video(doc, root, |doc, v| v.toggle_loop(doc));
		});
		doc.on(mute_btn, EventKind::Click, move |doc, _| {
			with_video(doc, root, |doc, v| v.toggle_mute(doc));
		});

		doc.on(vol_bar, EventKind::PointerDown, move |doc, ev| on_vol_down(doc, root, ev));
		doc.on(vol_bar, EventKind::PointerMove, move |doc, ev| on_vol_move(doc, root, ev));
		doc.on(vol_bar, EventKind::PointerUp, move |doc, ev| on_vol_up(doc, root, ev));
		doc.on(vol_bar, EventKind::PointerCancel, move |doc, _| on_vol_cancel(doc, root));
		doc.on(vol_bar, EventKind::PointerEnter, move |doc, _| on_vol_hover(doc, root, true));
		doc.on(vol_bar, EventKind::PointerLeave, move |doc, _| on_vol_hover(doc, root, false));

		let stage_state = Rc::new(Cell::new(None));
		let timeline_state = Rc::new(RefCell::new(TimelineState::default()));
		let vol_state = Rc::new(RefCell::new(VolumeBarState { volume: 1.0, ..Default::default() }));

		doc.set_painted(stage, VideoStagePainted::new(&stage_state));
		doc.set_painted(scrub, TimelinePainted::new(&timeline_state));
		doc.set_painted(vol_bar, VolumeBarPainted::new(&vol_state));

		let view = Self {
			root,
			stage,
			hud,
			scrub,
			play_btn,
			time_el,
			rate_btn,
			loop_btn,
			mute_btn,
			vol_bar,
			error_box,
			error_detail,
			waker: waker.clone(),
			headless: false,
			source_key: VideoSourceKey::None,
			#[cfg(not(target_arch = "wasm32"))]
			opening: None,
			player: None,
			info: None,
			error: None,
			stage_state,
			timeline_state,
			vol_state,
			last_frame_seq: 0,
			shown_playing: false,
			shown_muted: false,
			shown_looping: false,
			shown_rate: String::from("1×"),
			shown_time: String::from("00:00 / --:--"),
			shown_ar: None,
			last_pos_secs: 0.0,
			duration_secs: None,
			scrubbing_vol: false,
			source: None,
			#[cfg(not(target_arch = "wasm32"))]
			pending: None,
			hover: false,
			over_hud: false,
			hud_until: 0.0,
			hud_wake: 0.0,
			shown_hud: false,
		};
		doc.set_state(root, view);
		VideoHandle { root }
	}

	/// The `.ed-video` root element.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// Gives the player keyboard focus.
	pub fn focus(&self, doc: &mut Document) {
		doc.focus(self.root);
	}

	/// Releases playback resources and removes the `.ed-video` root node.
	pub fn unmount(mut self, doc: &mut Document) {
		self.release(doc);
		if doc.contains(self.root) {
			doc.remove(self.root);
		}
	}

	/// Sets whether new streams open muted with deterministic headless pacing.
	pub const fn set_headless(&mut self, headless: bool) {
		self.headless = headless;
	}

	/// Pauses playback if currently playing.
	pub fn pause(&self) {
		if let Some(player) = &self.player {
			player.pause();
		}
	}

	/// Streams a video file straight from disk at `path`. Cheap no-op when
	/// `path` is already loaded or opening.
	pub fn show_path(&mut self, doc: &mut Document, path: &Path) {
		if let VideoSourceKey::Path(prev) = &self.source_key
			&& prev.as_path() == path
		{
			return;
		}
		self.source_key = VideoSourceKey::Path(path.to_path_buf());
		self.open_source(doc, MediaSource::path(path));
	}

	/// Loads a video from in-memory `bytes` (remote files, `QuickLook`, tests).
	/// Cheap no-op when `bytes` points to the same allocation.
	pub fn show_bytes(&mut self, doc: &mut Document, bytes: &Arc<[u8]>, name: &str) {
		if let VideoSourceKey::Bytes(prev) = &self.source_key
			&& Arc::ptr_eq(prev, bytes)
		{
			return;
		}
		self.source_key = VideoSourceKey::Bytes(Arc::clone(bytes));
		let ext = media_extension(name);
		self.open_source(doc, MediaSource::bytes(Arc::clone(bytes), ext));
	}

	/// Opens `source` after releasing any previous player and GPU texture.
	fn open_source(&mut self, doc: &mut Document, source: MediaSource) {
		self.clear_active(doc);
		self.source = Some(source.clone());
		#[cfg(not(target_arch = "wasm32"))]
		{
			self.pending = None;
		}
		self.error = None;
		self.info = None;
		self.duration_secs = None;
		self.last_pos_secs = 0.0;
		self.last_frame_seq = 0;

		doc.add_class(self.error_box, "ed-off");
		doc.remove_class(self.hud, "ed-off");
		doc.add_class(self.root, "loading");

		{
			let mut ts = self.timeline_state.borrow_mut();
			ts.progress = 0.0;
			ts.hover = None;
			ts.scrubbing = false;
		}
		doc.mark_paint(self.stage);
		doc.mark_paint(self.scrub);

		let wake = self.waker.clone();
		let headless = self.headless;
		#[cfg(not(target_arch = "wasm32"))]
		{
			self.opening = Some(work::spawn(
				OpenVideoTask { source, headless, wake: wake.clone(), done: false },
				wake,
			));
		}
		#[cfg(target_arch = "wasm32")]
		{
			let result =
				VideoPlayer::open(source, headless, Some(wake)).map_err(|err| err.to_string());
			self.apply_open_result(doc, result);
		}
	}

	/// Uploads newly decoded frames with zero relayout and syncs the HUD.
	/// Returns `true` if the host should keep ticking without waiting for a
	/// media event.
	pub fn tick(&mut self, doc: &mut Document, _now: f64) -> bool {
		#[cfg(not(target_arch = "wasm32"))]
		{
			let mut open_result = None;
			if let Some(handle) = &self.opening {
				let done = handle.drain(|res| open_result = Some(res));
				if open_result.is_some() || done {
					self.opening = None;
				}
			}
			if let Some(res) = open_result {
				self.apply_open_result(doc, res);
			}
		}

		let Some(player) = &self.player else {
			#[cfg(not(target_arch = "wasm32"))]
			return self.opening.is_some();
			#[cfg(target_arch = "wasm32")]
			return false;
		};

		let frame = player.latest_frame();
		#[cfg(target_arch = "wasm32")]
		if let Some(err) = player.playback_error() {
			self.clear_active(doc);
			self.apply_open_result(doc, Err(err.to_string()));
			doc.mark_paint(self.stage);
			return false;
		}
		let st = player.state();

		if let Some((seq, frame)) = frame
			&& seq != self.last_frame_seq
		{
			self.last_frame_seq = seq;
			self.upload_frame(doc, frame);
		}

		self.duration_secs = st.duration_secs;
		if self.info.is_none() || st.info.width > 0 {
			self.info = Some(st.info.clone());
		}

		let scrubbing = self.timeline_state.borrow().scrubbing;
		if !scrubbing {
			let pos = st.position_secs;
			let progress = st
				.duration_secs
				.filter(|&d| d > 0.0)
				.map_or(0.0, |d| (pos / d).clamp(0.0, 1.0) as f32);
			let moved = (pos - self.last_pos_secs).abs() > 1e-3;
			self.last_pos_secs = pos;
			let old_progress = self.timeline_state.borrow().progress;
			if moved || (old_progress - progress).abs() > 1e-4 {
				self.timeline_state.borrow_mut().progress = progress;
				doc.mark_paint(self.scrub);
			}
			self.sync_timecode(doc, pos, st.duration_secs);
		}

		self.sync_controls(doc, st.playing, st.muted, st.looping, st.rate, st.volume);
		self.sync_ratio(doc);
		self.sync_hud(doc);
		#[cfg(not(target_arch = "wasm32"))]
		return st.playing || self.opening.is_some() || (self.last_frame_seq == 0 && !st.ready);
		#[cfg(target_arch = "wasm32")]
		return st.playing;
	}

	/// True once background open settled and frame 0 (or an error card) has
	/// arrived.
	pub fn settled(&self) -> bool {
		#[cfg(not(target_arch = "wasm32"))]
		if self.opening.is_some() {
			return false;
		}
		if self.error.is_some() || self.player.is_none() {
			return true;
		}
		self.last_frame_seq > 0
			|| self
				.player
				.as_ref()
				.is_some_and(|p| p.state().ready && p.latest_frame().is_none())
	}

	/// Concise toolbar facts summary, e.g.
	/// `"1920 × 1080 · 30 fps · H.264 · 01:45"`.
	pub fn summary(&self) -> String {
		let Some(info) = &self.info else {
			return String::new();
		};
		let mut parts = Vec::with_capacity(4);
		if info.width > 0 && info.height > 0 {
			parts.push(format!("{} × {}", info.width, info.height));
		}
		if let Some(fps) = format_fps(info.fps) {
			parts.push(fps);
		}
		if !info.codec.is_empty() {
			parts.push(info.codec.clone());
		}
		if let Some(dur) = self.duration_secs.or(info.duration_secs)
			&& dur.is_finite()
			&& dur >= 0.0
		{
			parts.push(format_timecode(dur));
		}
		parts.join(" · ")
	}

	/// Natural video frame dimensions in CSS px, when known.
	pub fn intrinsic(&self) -> Option<Size> {
		if let Some(texture) = self.stage_state.get() {
			return Some(texture.size);
		}
		let info = self.info.as_ref()?;
		(info.width > 0 && info.height > 0).then(|| Size::new(info.width as f32, info.height as f32))
	}

	/// Returns a straight-alpha RGBA8 bitmap of the current video frame for
	/// clipboard copy.
	pub fn copy_frame_bitmap(&self) -> Option<stencil_image::Bitmap> {
		self.player.as_ref()?.copy_frame_rgba()
	}

	/// Stops playback, drops the player, and releases the active GPU image.
	pub fn release(&mut self, doc: &mut Document) {
		self.clear_active(doc);
		self.source_key = VideoSourceKey::None;
		self.source = None;
		#[cfg(not(target_arch = "wasm32"))]
		{
			self.pending = None;
		}
	}

	/// Where the video stands (its source, time, whether it plays), for
	/// another player of it to go on from ([`Self::resume`]); `None` until
	/// it opened.
	pub fn handoff(&self) -> Option<Handoff> {
		let st = self.player.as_ref()?.state();
		Some(Handoff {
			key:     self.source_key.clone(),
			source:  self.source.clone()?,
			at:      st.position_secs,
			playing: st.playing,
		})
	}

	/// Goes on from `from`: its time, playing if it played; opens its source
	/// first when this player shows another.
	pub fn resume(&mut self, doc: &mut Document, from: Handoff) {
		let Handoff { key, source, at, playing } = from;
		if self.player.is_some() && self.source_key.same(&key) {
			self.go_to(doc, at, playing);
			return;
		}
		self.source_key = key;
		self.open_source(doc, source);
		#[cfg(not(target_arch = "wasm32"))]
		{
			self.pending = Some((at, playing));
		}
		#[cfg(target_arch = "wasm32")]
		self.go_to(doc, at, playing);
	}

	/// Seeks to `at` and plays or pauses.
	fn go_to(&mut self, doc: &mut Document, at: f64, playing: bool) {
		self.seek_to(doc, at);
		if let Some(player) = &self.player {
			if playing {
				player.play();
			} else {
				player.pause();
			}
			let st = player.state();
			self.sync_controls(doc, st.playing, st.muted, st.looping, st.rate, st.volume);
		}
	}

	/// Drops the active player, open task, and GPU texture.
	fn clear_active(&mut self, doc: &mut Document) {
		#[cfg(not(target_arch = "wasm32"))]
		{
			self.opening = None;
		}
		self.player = None;
		self.last_frame_seq = 0;
		if let Some(texture) = self.stage_state.take() {
			doc.remove_image(texture.key);
		}
	}

	/// Applies the completed background open result and immediately pulls frame
	/// 0 if already decoded.
	fn apply_open_result(&mut self, doc: &mut Document, res: Result<VideoPlayer, String>) {
		doc.remove_class(self.root, "loading");
		match res {
			Ok(player) => {
				let st = player.state();
				self.duration_secs = st.duration_secs.or(st.info.duration_secs);
				self.last_pos_secs = st.position_secs;
				self.info = Some(st.info.clone());
				self.error = None;
				doc.add_class(self.error_box, "ed-off");
				doc.remove_class(self.hud, "ed-off");
				if let Some((seq, frame)) = player.latest_frame() {
					self.last_frame_seq = seq;
					self.upload_frame(doc, frame);
				}
				self.player = Some(player);
				self.sync_timecode(doc, st.position_secs, self.duration_secs);
				self.sync_controls(doc, st.playing, st.muted, st.looping, st.rate, st.volume);
				self.sync_ratio(doc);
				#[cfg(not(target_arch = "wasm32"))]
				if let Some((at, playing)) = self.pending.take() {
					self.go_to(doc, at, playing);
				}
			},
			Err(msg) => {
				self.error = Some(msg.clone());
				self.player = None;
				doc.set_text(self.error_detail, &msg);
				doc.add_class(self.hud, "ed-off");
				doc.remove_class(self.error_box, "ed-off");
			},
		}
	}

	/// Uploads or updates `frame` on the GPU and marks only `.ed-video-stage`
	/// paint-dirty (zero relayout per video frame).
	fn upload_frame(&self, doc: &mut Document, frame: VideoFrame) {
		if frame.width() == 0 || frame.height() == 0 {
			return;
		}
		let texture = VideoTexture::upload(doc, self.stage, self.stage_state.get(), frame);
		self.stage_state.set(Some(texture));
		doc.mark_paint(self.stage);
	}

	fn sync_timecode(&mut self, doc: &mut Document, pos: f64, dur: Option<f64>) {
		let label = format_time_pair(pos, dur);
		if label != self.shown_time {
			self.shown_time = label;
			doc.set_text(self.time_el, &self.shown_time);
		}
	}

	/// Writes `--ed-video-ar` on the root once the frame's size is known.
	fn sync_ratio(&mut self, doc: &mut Document) {
		let Some(size) = self.intrinsic() else {
			return;
		};
		let ratio = size.w / size.h;
		if self.shown_ar != Some(ratio) {
			self.shown_ar = Some(ratio);
			doc.style(self.root).var("--ed-video-ar", ratio);
		}
	}

	/// Keeps the transport bar up for [`HUD_IDLE_MS`] from now.
	fn poke_hud(&mut self, doc: &mut Document) {
		self.hud_until = doc.now + HUD_IDLE_MS;
		self.sync_hud(doc);
	}

	/// Shows the transport bar (`hud` on the root) while a drag or the
	/// pointer on it holds it, while a pause sits under the pointer, or
	/// until `hud_until`; asks for a frame then to take it down.
	fn sync_hud(&mut self, doc: &mut Document) {
		let held = self.over_hud || self.scrubbing_vol || self.timeline_state.borrow().scrubbing;
		let fresh = doc.now < self.hud_until;
		let up = self.player.is_some() && (held || fresh || (self.hover && !self.shown_playing));
		if up != self.shown_hud {
			self.shown_hud = up;
			doc.toggle_class(self.root, "hud", up);
		}
		if fresh && self.hud_wake <= doc.now {
			self.hud_wake = self.hud_until;
			doc.wake_at(self.hud_until);
		}
	}

	fn sync_controls(
		&mut self,
		doc: &mut Document,
		playing: bool,
		muted: bool,
		looping: bool,
		rate: f32,
		volume: f32,
	) {
		if playing != self.shown_playing {
			self.shown_playing = playing;
			set_button_icon(doc, self.play_btn, if playing { Icon::Pause } else { Icon::Play });
			let label = if playing {
				stencil_i18n::tr!("av.pause")
			} else {
				stencil_i18n::tr!("av.play")
			};
			doc.set_attr(self.play_btn, "title", label.clone());
			doc.set_attr(self.play_btn, "aria-label", label);
			doc.toggle_class(self.root, "playing", playing);
			self.sync_hud(doc);
		}
		if muted != self.shown_muted {
			self.shown_muted = muted;
			set_button_icon(doc, self.mute_btn, if muted { Icon::VolumeX } else { Icon::Volume });
			doc.toggle_class(self.mute_btn, "on", muted);
			let label = if muted {
				stencil_i18n::tr!("av.unmute")
			} else {
				stencil_i18n::tr!("av.mute")
			};
			doc.set_attr(self.mute_btn, "title", label.clone());
			doc.set_attr(self.mute_btn, "aria-label", label);
		}
		if looping != self.shown_looping {
			self.shown_looping = looping;
			doc.toggle_class(self.loop_btn, "on", looping);
		}
		let rate_str = format_rate(rate);
		if rate_str != self.shown_rate {
			self.shown_rate = rate_str;
			doc.set_text(self.rate_btn, &self.shown_rate);
		}
		let vol_changed = {
			let mut vs = self.vol_state.borrow_mut();
			if (vs.volume - volume).abs() > 1e-3 || vs.muted != muted {
				vs.volume = volume;
				vs.muted = muted;
				true
			} else {
				false
			}
		};
		if vol_changed {
			doc.mark_paint(self.vol_bar);
		}
	}

	fn toggle(&mut self, doc: &mut Document) {
		if let Some(player) = &self.player {
			player.toggle();
			let st = player.state();
			self.sync_controls(doc, st.playing, st.muted, st.looping, st.rate, st.volume);
		}
	}

	fn seek_delta(&mut self, doc: &mut Document, delta_secs: f64) {
		if let Some(player) = &self.player {
			let at = player.state().position_secs + delta_secs;
			self.seek_to(doc, at);
		}
	}

	/// Seeks to `at` seconds, clamped to the video, moving the timeline and
	/// time with it.
	fn seek_to(&mut self, doc: &mut Document, at: f64) {
		if let Some(player) = &self.player {
			let st = player.state();
			let target = at.max(0.0);
			let target = st.duration_secs.map_or(target, |d| target.min(d));
			player.seek(target);
			self.last_pos_secs = target;
			if let Some(d) = st.duration_secs
				&& d > 0.0
			{
				self.timeline_state.borrow_mut().progress = (target / d).clamp(0.0, 1.0) as f32;
				doc.mark_paint(self.scrub);
			}
			self.sync_timecode(doc, target, st.duration_secs);
		}
	}

	fn seek_fraction(&mut self, doc: &mut Document, frac: f32) {
		let frac = frac.clamp(0.0, 1.0);
		self.timeline_state.borrow_mut().progress = frac;
		doc.mark_paint(self.scrub);
		if let Some(dur) = self.duration_secs
			&& dur > 0.0
		{
			let target = f64::from(frac) * dur;
			self.last_pos_secs = target;
			self.sync_timecode(doc, target, Some(dur));
			if let Some(player) = &self.player {
				player.seek(target);
			}
		}
	}

	fn step_frame(&mut self, doc: &mut Document, delta: i32) {
		if let Some(player) = &self.player {
			player.pause();
			player.step_frame(delta);
			let st = player.state();
			self.sync_controls(doc, st.playing, st.muted, st.looping, st.rate, st.volume);
		}
	}

	fn cycle_rate(&mut self, doc: &mut Document) {
		if let Some(player) = &self.player {
			let st = player.state();
			let next = next_rate(st.rate);
			player.set_rate(next);
			self.sync_controls(doc, st.playing, st.muted, st.looping, next, st.volume);
		}
	}

	fn toggle_loop(&mut self, doc: &mut Document) {
		if let Some(player) = &self.player {
			let st = player.state();
			let next = !st.looping;
			player.set_looping(next);
			self.sync_controls(doc, st.playing, st.muted, next, st.rate, st.volume);
		}
	}

	fn toggle_mute(&mut self, doc: &mut Document) {
		if let Some(player) = &self.player {
			let st = player.state();
			let next = !st.muted;
			player.set_muted(next);
			self.sync_controls(doc, st.playing, next, st.looping, st.rate, st.volume);
		}
	}

	fn adjust_volume(&mut self, doc: &mut Document, delta: f32) {
		if let Some(player) = &self.player {
			let st = player.state();
			let next = (st.volume + delta).clamp(0.0, 1.0);
			let muted = if delta > 0.0 { false } else { st.muted };
			if muted != st.muted {
				player.set_muted(muted);
			}
			player.set_volume(next);
			self.sync_controls(doc, st.playing, muted, st.looping, st.rate, next);
		}
	}

	fn set_volume_fraction(&mut self, doc: &mut Document, frac: f32) {
		let vol = frac.clamp(0.0, 1.0);
		if let Some(player) = &self.player {
			let st = player.state();
			let muted = vol <= 0.001;
			if muted != st.muted {
				player.set_muted(muted);
			}
			player.set_volume(vol);
			self.sync_controls(doc, st.playing, muted, st.looping, st.rate, vol);
		} else {
			{
				let mut vs = self.vol_state.borrow_mut();
				vs.volume = vol;
				vs.muted = vol <= 0.001;
			}
			doc.mark_paint(self.vol_bar);
		}
	}
}

/// Resolves a `.ed-video` root from either `video_root` or a `MediaView` root.
fn resolve_video_root(doc: &Document, video_root: NodeId) -> NodeId {
	if doc.state::<VideoView>(video_root).is_some() {
		return video_root;
	}
	doc.state::<crate::media::MediaView>(video_root)
		.and_then(|m| m.video().map(VideoHandle::root))
		.unwrap_or(video_root)
}

/// Copies the current frame of `video_root` to the clipboard via
/// [`EditorAction::CopyImage`].
pub fn copy_video_frame(doc: &mut Document, video_root: NodeId) {
	let root = resolve_video_root(doc, video_root);
	let Some(bitmap) = doc
		.state::<VideoView>(root)
		.and_then(VideoView::copy_frame_bitmap)
	else {
		return;
	};
	let (width, height) = (bitmap.width, bitmap.height);
	let image = stencil_input::Image {
		width,
		height,
		scale: 1.0,
		pixels: Arc::from(bitmap.pixels.as_slice()),
		template: false,
	};
	let data = ClipboardData { image: Some(image), ..ClipboardData::default() };
	doc.emit(root, EditorAction::CopyImage(data));
	toast(
		doc,
		&stencil_i18n::tr!("media_image.copied_image"),
		&stencil_i18n::tr!("media_common.dimensions", width = width, height = height),
	);
}

fn with_video(doc: &mut Document, root: NodeId, f: impl FnOnce(&mut Document, &mut VideoView)) {
	with_state::<VideoView, _>(doc, root, f);
}

/// Opens the host's larger view of the video (or, from it, goes back):
/// the full-screen button and `f` ([`crate::VideoFocus`]); whether it did.
fn focus_toggle(doc: &mut Document, root: NodeId) -> bool {
	let toggle = doc
		.context::<EditorPolicy>(root)
		.and_then(|p| p.video_focus.as_ref().map(|f| Rc::clone(&f.toggle)));
	toggle.is_some_and(|toggle| toggle(doc, root))
}

/// A mouse or pen moved over the view: the bar shows for [`HUD_IDLE_MS`].
fn on_pointer_move(doc: &mut Document, root: NodeId, ev: &Event) {
	if ev.pointer.kind == PointerType::Touch {
		return;
	}
	with_video(doc, root, |doc, v| {
		v.hover = true;
		v.poke_hud(doc);
	});
}

/// A mouse or pen left the view: the bar goes unless a drag holds it. A pen
/// lifted off the screen leaves it up for the rest of [`HUD_IDLE_MS`], as a
/// finger does, so the next tap can reach it.
fn on_pointer_leave(doc: &mut Document, root: NodeId, ev: &Event) {
	let direct = doc.direct(ev.pointer);
	with_video(doc, root, |doc, v| {
		v.hover = false;
		if !direct {
			v.hud_until = 0.0;
		}
		v.sync_hud(doc);
	});
}

/// A mouse or pen came to rest on the bar (which holds it up) or left it.
fn on_hud_hover(doc: &mut Document, root: NodeId, ev: &Event, over: bool) {
	if ev.pointer.kind == PointerType::Touch {
		return;
	}
	with_video(doc, root, |doc, v| {
		v.over_hud = over;
		v.sync_hud(doc);
	});
}

fn on_stage_down(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if is_secondary_click(ev) {
		ev.prevent();
		ev.stop();
		doc.emit(root, EditorAction::Menu {
			x:  ev.x,
			y:  ev.y,
			at: MenuContext::Image { pixel: None },
		});
		return;
	}
	if ev.button == PointerButton::Primary {
		#[cfg(target_arch = "wasm32")]
		if ev.pointer.kind != PointerType::Mouse {
			return;
		}
		on_stage_primary(doc, root, ev);
	}
}

fn on_stage_primary(doc: &mut Document, root: NodeId, ev: &mut Event) {
	ev.prevent();
	// A finger, or a pen on the screen, rests on nothing between taps: its
	// first tap raises the bar, a tap while it shows plays or pauses.
	let touch = doc.direct(ev.pointer);
	with_video(doc, root, |doc, v| {
		v.focus(doc);
		if !touch || v.shown_hud {
			v.toggle(doc);
		}
		if touch {
			v.poke_hud(doc);
		}
	});
}

fn on_keydown(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if ev.mods.primary || ev.mods.alt || ev.mods.secondary {
		return;
	}
	let Some(key) = ev.key else {
		return;
	};
	let mut handled = true;
	with_video(doc, root, |doc, v| {
		match key.lowercase() {
			Key::Space | Key::Char('k') => v.toggle(doc),
			Key::Char('j') => v.seek_delta(doc, -10.0),
			Key::Char('l') => v.seek_delta(doc, 10.0),
			Key::Left => v.seek_delta(doc, -5.0),
			Key::Right => v.seek_delta(doc, 5.0),
			Key::Char(',') => v.step_frame(doc, -1),
			Key::Char('.') => v.step_frame(doc, 1),
			Key::Char('m') => v.toggle_mute(doc),
			Key::Up => v.adjust_volume(doc, 0.05),
			Key::Down => v.adjust_volume(doc, -0.05),
			_ => handled = false,
		}
		if handled {
			v.poke_hud(doc);
		}
	});
	if !handled && key.lowercase() == Key::Char('f') {
		handled = focus_toggle(doc, root);
	}
	if handled {
		ev.prevent();
		ev.stop();
	}
}

fn on_scrub_down(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	ev.prevent();
	ev.stop();
	let (x, target) = (ev.x, ev.current);
	with_video(doc, root, |doc, v| {
		v.focus(doc);
		doc.set_pointer_capture(target);
		let frac = fraction_x(doc, v.scrub, x);
		{
			let mut ts = v.timeline_state.borrow_mut();
			ts.scrubbing = true;
			ts.hover = Some(frac);
		}
		v.seek_fraction(doc, frac);
		v.sync_hud(doc);
	});
}

fn on_scrub_move(doc: &mut Document, root: NodeId, ev: &Event) {
	let x = ev.x;
	with_video(doc, root, |doc, v| {
		let frac = fraction_x(doc, v.scrub, x);
		let scrubbing = {
			let mut ts = v.timeline_state.borrow_mut();
			ts.hover = Some(frac);
			ts.scrubbing
		};
		if scrubbing {
			v.seek_fraction(doc, frac);
		} else {
			doc.mark_paint(v.scrub);
		}
	});
}

fn on_scrub_up(doc: &mut Document, root: NodeId, ev: &Event) {
	let x = ev.x;
	with_video(doc, root, |doc, v| {
		let was = v.timeline_state.borrow().scrubbing;
		if was {
			doc.release_pointer_capture();
			let frac = fraction_x(doc, v.scrub, x);
			v.timeline_state.borrow_mut().scrubbing = false;
			v.seek_fraction(doc, frac);
			v.poke_hud(doc);
		}
	});
}

fn on_scrub_cancel(doc: &mut Document, root: NodeId) {
	with_video(doc, root, |doc, v| {
		let was = v.timeline_state.borrow().scrubbing;
		if was {
			doc.release_pointer_capture();
			v.timeline_state.borrow_mut().scrubbing = false;
			doc.mark_paint(v.scrub);
			v.sync_hud(doc);
		}
	});
}

fn on_scrub_leave(doc: &mut Document, root: NodeId) {
	with_video(doc, root, |doc, v| {
		let cleared = {
			let mut ts = v.timeline_state.borrow_mut();
			if !ts.scrubbing && ts.hover.is_some() {
				ts.hover = None;
				true
			} else {
				false
			}
		};
		if cleared {
			doc.mark_paint(v.scrub);
		}
	});
}

fn on_vol_down(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	ev.prevent();
	ev.stop();
	let (x, target) = (ev.x, ev.current);
	with_video(doc, root, |doc, v| {
		doc.set_pointer_capture(target);
		v.scrubbing_vol = true;
		set_vol_drag(doc, v.vol_bar, &v.vol_state, true);
		v.sync_hud(doc);
		let frac = fraction_x(doc, v.vol_bar, x);
		v.set_volume_fraction(doc, frac);
	});
}

fn on_vol_move(doc: &mut Document, root: NodeId, ev: &Event) {
	let x = ev.x;
	with_video(doc, root, |doc, v| {
		if v.scrubbing_vol {
			let frac = fraction_x(doc, v.vol_bar, x);
			v.set_volume_fraction(doc, frac);
		}
	});
}

fn on_vol_up(doc: &mut Document, root: NodeId, ev: &Event) {
	let x = ev.x;
	with_video(doc, root, |doc, v| {
		if v.scrubbing_vol {
			doc.release_pointer_capture();
			v.scrubbing_vol = false;
			set_vol_drag(doc, v.vol_bar, &v.vol_state, false);
			let frac = fraction_x(doc, v.vol_bar, x);
			v.set_volume_fraction(doc, frac);
			doc.mark_paint(v.vol_bar);
			v.poke_hud(doc);
		}
	});
}

fn on_vol_cancel(doc: &mut Document, root: NodeId) {
	with_video(doc, root, |doc, v| {
		if v.scrubbing_vol {
			doc.release_pointer_capture();
			v.scrubbing_vol = false;
			set_vol_drag(doc, v.vol_bar, &v.vol_state, false);
			doc.mark_paint(v.vol_bar);
			v.sync_hud(doc);
		}
	});
}

fn on_vol_hover(doc: &mut Document, root: NodeId, hovered: bool) {
	with_video(doc, root, |doc, v| {
		let changed = {
			let mut vs = v.vol_state.borrow_mut();
			std::mem::replace(&mut vs.hovered, hovered) != hovered
		};
		if changed {
			doc.mark_paint(v.vol_bar);
		}
	});
}
