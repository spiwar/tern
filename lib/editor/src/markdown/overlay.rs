//! The caret and selection, painted over the column (`div.mde-over`) from
//! the editor's geometry: no DOM changes per caret move or selection drag,
//! so a keystroke that only moves the caret restyles and lays out nothing.
//! The IME's candidate window follows the caret
//! ([`stencil_ui::Document::set_edit_caret`]).
//!
//! The caret takes the host's caret style ([`MarkdownEditor::set_cursor`]):
//! its shape (a block or underline as wide as the character after it), its
//! blink, and, while the editor has focus, a
//! glide to each new place with `stencil_kit::caret`'s trails and pulses
//! drawn under it, all in the column's px. A gap cursor (between blocks
//! where no text is) is a short horizontal line; a selected node gets a
//! ring. An IME composition shows its marked text at the caret
//! (`span.mde-preedit`), the caret after it.
//!
//! It also paints the git change marks in the column's left margin: a bar
//! beside each added or modified block, a wedge above a block where lines
//! were deleted ([`update_marks`]).
//!
//! It marks find's matches on screen under the selection, the current one
//! apart, fading for [`stencil_code::find::FADE_MS`] after the bar closes
//! ([`super::find::marks`]), over a tint of the selection the bar was opened
//! on, and under those the passages the host has comments on
//! ([`MarkdownEditor::set_notes`]).
//!
//! Colors come from custom properties (`--mde-caret`, `--mde-sel`,
//! `--mde-sel-blur`, `--ed-git-add`, `--ed-git-mod`, `--ed-git-del`, and the
//! code view's find marks `--ed-mark`, `--ed-hit`), so themes restyle it
//! with no rebuild.

use std::{cell::RefCell, rc::Rc};

use stencil_code::{cursor, git::Kind};
use stencil_kit::caret::{self, CaretShape, CursorStyle};
use stencil_markdown::edit::Selection as TreeSelection;
use stencil_ui::{
	Document, NodeKind, PaintCx, Painted, Tag, TextPos, VarColor,
	color::Rgba,
	css::{Length, Property as P},
	gfx,
};

use super::{MarkdownEditor, MarkdownHandle};

/// A block or underline caret's width as a share of its line's height,
/// where the character after it gives none (a line's end, an image).
const CELL_W: f32 = 0.55;
/// Selection corner radius (px).
const SEL_RADIUS: f32 = 3.0;
/// A change mark's width (px).
const MARK_W: f32 = 3.0;
/// How far left of the text a change mark sits (px).
const MARK_GAP: f32 = 18.0;
/// A deletion wedge's height (px).
const WEDGE_H: f32 = 6.0;
/// A gap cursor's width (px: a short line, as wide as a few characters).
const GAP_W: f32 = 20.0;
/// A selected node's ring: its width and how far outside the node (px).
const RING: (f32, f32) = (2.0, 2.0);

/// What the overlay painter draws, in the column's coordinates.
#[derive(Default)]
pub struct Overlay {
	/// Selection rects.
	pub sel:   Vec<gfx::Rect>,
	/// The caret's cell: x at the caret, as wide as the character after it
	/// (set only for a block or underline), its line's height.
	pub caret: Option<gfx::Rect>,
	/// The gap cursor's line (zero height at the gap).
	pub gap:   Option<gfx::Rect>,
	/// The selected node's border box.
	pub ring:  Option<gfx::Rect>,
	/// The caret's shape (`None`: the editor's bar).
	pub shape: Option<CaretShape>,
	/// How far the blink has hidden the caret (0 shown, 1 hidden; between
	/// while a smooth blink fades).
	pub blink: f32,
	/// The caret's box mid-glide, in place of its shaped cell.
	pub glide: Option<gfx::Rect>,
	/// The caret's trails and pulses this frame.
	pub fx:    Vec<caret::Shape>,
	/// Whether to dim the selection and dim or outline the caret.
	unfocused: bool,
	/// Git change marks: a block's rect and what changed in it
	/// ([`Kind::Deleted`]: lines deleted above it).
	pub marks: Vec<(gfx::Rect, Kind)>,
	/// The selection find was opened on, tinted under its matches.
	pub scope: Vec<gfx::Rect>,
	/// Find's matches on screen, each with whether it is the current one.
	pub found: Vec<(gfx::Rect, bool)>,
	/// The matches fade out until this time (ms; 0: not fading).
	pub fade:  f64,
	/// Passages commented on, on screen, each with whether its comment is
	/// open.
	pub notes: Vec<(gfx::Rect, bool)>,
	/// Colors: caret, selection, unfocused selection, added, modified,
	/// deleted, match, current match, commented passage, the open comment's,
	/// read from their properties when they change.
	vars:      [VarColor; 10],
	/// The colors as last read ([`VARS`]' order).
	colors:    [Rgba; 10],
}

/// The custom properties of the colors.
const VARS: [&str; 10] = [
	"--mde-caret",
	"--mde-sel",
	"--mde-sel-blur",
	"--ed-git-add",
	"--ed-git-mod",
	"--ed-git-del",
	"--ed-mark",
	"--ed-hit",
	"--ed-note",
	"--ed-note-cur",
];

/// Fills the outline of `rect`, `w` wide, with `ink`.
fn outline(scene: &mut gfx::Scene, rect: gfx::Rect, w: f32, ink: &gfx::Paint) {
	let z = gfx::Radii::ZERO;
	scene.fill(gfx::Rect::new(rect.x, rect.y, w, rect.h), z, ink);
	scene.fill(gfx::Rect::new(rect.x + rect.w - w, rect.y, w, rect.h), z, ink);
	scene.fill(gfx::Rect::new(rect.x, rect.y, rect.w, w), z, ink);
	scene.fill(gfx::Rect::new(rect.x, rect.y + rect.h - w, rect.w, w), z, ink);
}

/// The overlay's painted content, sharing the editor's [`Overlay`].
pub struct OverlayPainted(pub Rc<RefCell<Overlay>>);

impl Painted for OverlayPainted {
	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		// Change marks and rings sit outside the box.
		None
	}

	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let mut o = self.0.borrow_mut();
		for (k, name) in VARS.iter().enumerate() {
			if o.vars[k].sync(cx.style, name) {
				let fallback = Rgba::new(0.23, 0.42, 1.0, if k == 0 { 1.0 } else { 0.2 });
				o.colors[k] = o.vars[k].get(fallback);
			}
		}
		let (x0, y0) = (cx.content.raw().x, cx.content.raw().y);
		for (r, kind) in &o.marks {
			let (ink, rect, radii) = match kind {
				Kind::Added => (
					o.colors[3],
					gfx::Rect::new(x0 + r.x, y0 + r.y, MARK_W, r.h),
					gfx::Radii::all(MARK_W * 0.5),
				),
				Kind::Modified => (
					o.colors[4],
					gfx::Rect::new(x0 + r.x, y0 + r.y, MARK_W, r.h),
					gfx::Radii::all(MARK_W * 0.5),
				),
				Kind::Deleted => (
					o.colors[5],
					gfx::Rect::new(x0 + r.x, y0 + r.y - WEDGE_H * 0.5, MARK_W + 2.0, WEDGE_H),
					gfx::Radii::all(WEDGE_H * 0.5),
				),
			};
			cx.scene.fill(rect, radii, &gfx::Paint::Solid(ink));
		}
		for (r, current) in &o.notes {
			let ink = if *current { o.colors[9] } else { o.colors[8] };
			cx.scene.fill(
				*r + gfx::Vec2::new(x0, y0),
				gfx::Radii::all(SEL_RADIUS),
				&gfx::Paint::Solid(ink),
			);
		}
		for r in &o.scope {
			cx.scene.fill(
				*r + gfx::Vec2::new(x0, y0),
				gfx::Radii::all(SEL_RADIUS),
				&gfx::Paint::Solid(o.colors[1].fade(stencil_code::find::SCOPE_FADE)),
			);
		}
		let fade = if o.fade > 0.0 {
			((o.fade - cx.now) / stencil_code::find::FADE_MS).clamp(0.0, 1.0) as f32
		} else {
			1.0
		};
		for (r, current) in &o.found {
			let ink = if *current { o.colors[7] } else { o.colors[6] };
			cx.scene.fill(
				*r + gfx::Vec2::new(x0, y0),
				gfx::Radii::all(SEL_RADIUS),
				&gfx::Paint::Solid(ink.fade(fade)),
			);
		}
		if fade < 1.0 && !o.found.is_empty() {
			cx.request_frame();
		}
		let sel = if o.unfocused {
			o.colors[2]
		} else {
			o.colors[1]
		};
		for r in &o.sel {
			cx.scene.fill(
				*r + gfx::Vec2::new(x0, y0),
				gfx::Radii::all(SEL_RADIUS),
				&gfx::Paint::Solid(sel),
			);
		}
		if let Some(r) = o.ring {
			let (w, out) = RING;
			let rect = r.outset(out) + gfx::Vec2::new(x0, y0);
			let ink = if o.unfocused {
				o.colors[2]
			} else {
				o.colors[0]
			};
			outline(cx.scene, rect, w, &gfx::Paint::Solid(ink));
		}
		if let Some(g) = o.gap
			&& o.blink < 1.0
		{
			let ink = o.colors[0].fade(1.0 - o.blink);
			let rect = gfx::Rect::new(x0 + g.x, y0 + g.y - 0.5, GAP_W, 1.0);
			cx.scene
				.fill(rect, gfx::Radii::ZERO, &gfx::Paint::Solid(ink));
		}
		if !o.fx.is_empty() {
			caret::draw(cx.scene, &o.fx, o.colors[0], [x0, y0].into());
		}
		if let Some(c) = o.caret
			&& o.blink < 1.0
		{
			let rect = o
				.glide
				.map_or_else(|| cursor::shaped(o.shape, c.translate(x0, y0)), |g| g.translate(x0, y0));
			let ink = o.colors[0];
			if let Some(alpha) = cursor::fill_alpha(o.shape, !o.unfocused, o.blink) {
				let radii = cursor::radii(o.shape, rect);
				cx.scene
					.fill(rect, radii, &gfx::Paint::Solid(ink.fade(alpha)));
			} else {
				let one = 1.0 / cx.scale.max(1.0);
				outline(cx.scene, rect, one, &gfx::Paint::Solid(ink));
			}
		}
	}
}

/// Recomputes the caret, selection, gap cursor, node ring and composition
/// (after layout, scroll, a change or a selection move), reports the caret
/// to the IME and repaints.
pub fn update(ed: &mut MarkdownEditor, ui: &mut Document) {
	let col = ui.rect_now(ed.col).raw();
	let to_col = |r: gfx::Rect| r - col.origin();
	let editable = ed.editor.editable();
	let mut sel = std::mem::take(&mut ed.overlay.borrow_mut().sel);
	sel.clear();
	// Picked blocks show their own tint (`.mde-picked`), no highlight or
	// ring.
	let state = ed.editor.state();
	let picked = super::chrome::handle::picked(&state.doc, state.selection).is_some();
	if !picked {
		ed.editor.selection_rects(ui, &mut sel);
	}
	for r in &mut sel {
		*r = to_col(*r);
	}
	let ring = ed
		.editor
		.node_selection_rect(ui)
		.filter(|_| !picked)
		.map(to_col);
	let gap = ed
		.editor
		.gap_cursor_rect(ui)
		.filter(|_| editable)
		.map(to_col);
	let mut found = std::mem::take(&mut ed.overlay.borrow_mut().found);
	let mut scope = std::mem::take(&mut ed.overlay.borrow_mut().scope);
	super::find::marks(ed, ui, col, &mut found, &mut scope);
	let mut notes = std::mem::take(&mut ed.overlay.borrow_mut().notes);
	note_rects(ed, ui, col, &mut notes);
	if let Some(el) = sync_preedit(ed, ui, col) {
		// The marked text's trailing edge is known only after its span
		// has been shaped at the surrounding text's font size.
		let handle = MarkdownHandle::from_root(ed.root);
		ui.after_layout(el, move |ui| {
			let _ = handle.with_view(ui, |ui, ed| {
				let r = ui.rect_now(el).raw();
				let col = ui.rect_now(ed.col).raw();
				set_caret(ed, ui, col, Some(gfx::Rect::new(r.right(), r.y, 0.0, r.h)));
				ui.mark_paint(ed.over);
			});
		});
	} else {
		let caret = ed.editor.caret_rect(ui);
		set_caret(ed, ui, col, caret);
	}
	let mut o = ed.overlay.borrow_mut();
	o.sel = sel;
	o.found = found;
	o.scope = scope;
	o.notes = notes;
	o.fade = ed.find.fade();
	o.gap = gap;
	o.ring = ring;
	drop(o);
	ui.mark_paint(ed.over);
}

/// The commented passages on screen into `out` (column px, `col` the
/// column's viewport rect).
fn note_rects(
	ed: &MarkdownEditor,
	ui: &mut Document,
	col: gfx::Rect,
	out: &mut Vec<(gfx::Rect, bool)>,
) {
	out.clear();
	if ed.notes.is_empty() {
		return;
	}
	let shown = ed.shown_positions(ui);
	let mut rects = Vec::new();
	for (range, current) in &ed.notes {
		let (a, b) = (ed.editor.pos_of(range.start), ed.editor.pos_of(range.end));
		if a >= b || b < shown.start || a > shown.end {
			continue;
		}
		rects.clear();
		ed.editor.view().selection_rects(ui, a, b, &mut rects);
		out.extend(rects.iter().map(|r| (*r - col.origin(), *current)));
	}
}

/// Reports the same viewport caret to the IME and the overlay painter.
fn set_caret(ed: &mut MarkdownEditor, ui: &mut Document, col: gfx::Rect, caret: Option<gfx::Rect>) {
	if let Some(c) = caret {
		ui.set_edit_caret(
			ed.editor.root(),
			gfx::Rect::new(c.x, c.y, stencil_code::cursor::THIN, c.h),
		);
	}
	let shape = ed.cursor.shape;
	let caret = caret.filter(|_| ed.editor.editable()).map(|c| {
		let w = match shape {
			Some(CaretShape::Block | CaretShape::Soft | CaretShape::Underline) => {
				next_width(ed, ui, c).unwrap_or(c.h * CELL_W)
			},
			_ => 0.0,
		};
		gfx::Rect::new(c.x - col.x, c.y - col.y, w, c.h)
	});
	follow_caret(ed, ui, caret);
	ed.overlay.borrow_mut().caret = caret;
}

/// Shows the IME composition's marked text at its caret (`span.mde-preedit`
/// over the column, in the font size there) or removes it. Returns the
/// span whose trailing edge will carry the caret.
fn sync_preedit(
	ed: &mut MarkdownEditor,
	ui: &mut Document,
	col: gfx::Rect,
) -> Option<stencil_ui::NodeId> {
	let Some((text, pos)) = ed.editor.preedit().map(|p| (&p.text, p.pos)) else {
		if let Some(el) = ed.preedit_el.take()
			&& ui.contains(el)
		{
			ui.remove(el);
		}
		return None;
	};
	let at = ed.editor.coords_at_pos(ui, pos, 1)?;
	let el = if let Some(el) = ed.preedit_el.filter(|&el| ui.contains(el)) {
		el
	} else {
		let el = ui.create(Tag::Span);
		ui.add_class(el, "mde-preedit");
		ui.append(ed.col, el);
		ed.preedit_el = Some(el);
		el
	};
	ui.set_text(el, text);
	let dom = ed.editor.view().dom_from_pos(ui, pos, 1).node;
	let host = match ui.node(dom).kind {
		NodeKind::Text(_) => ui.parent(dom).unwrap_or(dom),
		_ => dom,
	};
	let size = ui.node(host).style().computed.font_size();
	// Window px (the caret, the column, the computed font size) written
	// under a zoomed column (Tern's `--tn-zoom`) would be zoomed again.
	let z = ui.node(ed.col).style().computed.zoom();
	ui.style(el)
		.set(P::Left, (at.x - col.x) / z)
		.set(P::Top, (at.y - col.y) / z)
		.set(P::Height, at.h / z)
		// In px: a bare number is a multiple of the font size there.
		.set(P::LineHeight, Length::Px(at.h / z))
		.set(P::FontSize, size / z);
	Some(el)
}

/// The width of the character after the caret at `caret` (viewport px),
/// when text draws one on the caret's line (not while composing).
fn next_width(ed: &MarkdownEditor, ui: &Document, caret: gfx::Rect) -> Option<f32> {
	if ed.editor.preedit().is_some() {
		return None;
	}
	let head = ed.editor.state().selection.cursor()?;
	let at = ed.editor.view().dom_from_pos(ui, head, 1);
	let NodeKind::Text(text) = &ui.node(at.node).kind else {
		return None;
	};
	let ch = text
		.get(at.offset..)?
		.chars()
		.next()
		.filter(|&c| c != '\n' && c != '\u{200b}')?;
	let next = ui.caret_rect(TextPos::new(ui, at.node, at.offset + ch.len_utf8()))?;
	let w = next.x - caret.x;
	((next.y - caret.y).abs() < 0.5 && w > 0.0).then_some(w)
}

/// The caret style as it applies now: still (no glide or effects) unless
/// the editor has focus.
fn caret_style(ed: &MarkdownEditor, ui: &Document) -> CursorStyle {
	if ui.focused() == Some(ed.editor.root()) {
		ed.cursor
	} else {
		ed.cursor.still()
	}
}

/// Feeds the caret's glide and effects its cell `caret` (column px; `None`:
/// no caret shows): a new place it glides to while the editor has focus,
/// else (or its head unchanged since the last
/// place: a re-layout) it jumps there.
fn follow_caret(ed: &mut MarkdownEditor, ui: &mut Document, caret: Option<gfx::Rect>) {
	let Some(cell) = caret else {
		ed.travel.hide();
		return;
	};
	let to = cursor::shaped(ed.cursor.shape, cell);
	if ed.travel.target() == Some(to) {
		return;
	}
	let style = caret_style(ed, ui);
	let head = ed.editor.state().selection.head();
	let moved = ed.travel_head.replace(head) != Some(head);
	if (style.glide_ms > 0 || style.effects()) && moved {
		let now = ui.now;
		ed.travel.moved(to, now);
		// The glide and effects step on the frames that follow.
		ui.wake_at(now);
	} else {
		ed.travel.jump(to);
	}
}

/// A frame of the caret's glide and of its trails and pulses: hands the
/// painter the box the caret shows at mid-glide and the effects' shapes,
/// repainting while either changes; true while either goes on.
pub fn step_caret(ed: &mut MarkdownEditor, ui: &mut Document, now: f64) -> bool {
	let style = caret_style(ed, ui);
	let mut o = ed.overlay.borrow_mut();
	let drew = o.glide.is_some() || !o.fx.is_empty();
	o.glide = None;
	if let (Some(_), Some(to)) = (o.caret, ed.travel.target())
		&& ed.travel.gliding()
	{
		let at = ed.travel.place(to, now, style.glide_ms);
		if at != to {
			o.glide = Some(at);
		}
	}
	let row = o.caret.map_or_default(|c| c.h);
	ed.travel.effects(now, style, row, &mut o.fx);
	let draws = o.glide.is_some() || !o.fx.is_empty();
	drop(o);
	if drew || draws {
		ui.mark_paint(ed.over);
	}
	ed.travel.gliding() || draws
}

/// Blinks the caret (and the gap cursor), switching or fading as the caret
/// style says, waking for its next change ([`cursor::blink`]),
/// and dims it all when the editor loses focus.
pub fn blink(ed: &MarkdownEditor, ui: &mut Document, now: f64) {
	let focused = ui.focused() == Some(ed.editor.root());
	let sel = ed.editor.state().selection;
	let blinking = focused
		&& ed.editor.editable()
		&& (sel.cursor().is_some() || sel.is_gap())
		&& ed.cursor.blink;
	let (hidden, wake) = cursor::blink(ed.cursor, blinking, ed.epoch, now);
	if let Some(at) = wake {
		ui.wake_at(at);
	}
	let mut o = ed.overlay.borrow_mut();
	let unfocused = !focused;
	if o.blink != hidden || o.unfocused != unfocused {
		o.blink = hidden;
		o.unfocused = unfocused;
		drop(o);
		ui.mark_paint(ed.over);
	}
}

/// The border box (viewport px) of the block drawing position `pos`: its
/// textblock, or the leaf block after it.
fn block_rect(ed: &MarkdownEditor, ui: &Document, pos: usize) -> Option<gfx::Rect> {
	let doc = &ed.editor.state().doc;
	let rp = doc.resolve(TreeSelection::near(&doc.resolve(pos), 1).from());
	let before = if rp.depth() > 0 && rp.parent().is_textblock() {
		rp.before(rp.depth())
	} else {
		rp.pos()
	};
	let dom = ed.editor.view().node_dom(before)?;
	let r = ui.rect_now(dom).raw();
	(r.h > 0.0).then_some(r)
}

/// Recomputes the git change marks near the viewport (after layout, or
/// when a diff landed) and repaints: every block a hunk's lines draw in
/// gets a bar (added or modified), and the block after lines deleted a
/// wedge above it. Lines map to blocks through their source offsets.
pub fn update_marks(ed: &MarkdownEditor, ui: &mut Document, text: &stencil_textbuf::Rope) {
	let mut marks = std::mem::take(&mut ed.overlay.borrow_mut().marks);
	let had = !marks.is_empty();
	marks.clear();
	let hunks = ed.git.hunks();
	if !hunks.is_empty() && !text.is_empty() {
		let col = ui.rect_now(ed.col).raw();
		let column = ui.rect_now(ed.editor.root()).raw();
		let view = ui.rect_now(ed.root).raw();
		let x = column.x - col.x - MARK_GAP * ui.current_zoom(ed.col);
		let last = text.len_lines() - 1;
		let line_at = |ui: &mut Document, y: f32| {
			let at = ed.editor.view().pos_at_coords(ui, column.x + 1.0, y)?;
			let offset = ed.editor.offset_of(at.pos).min(text.len());
			Some(text.byte_to_line(offset))
		};
		let top = line_at(ui, view.y + 1.0).unwrap_or(0);
		let bottom = line_at(ui, view.y + view.h - 1.0).unwrap_or(last);
		let pos_of_line = |line: usize| ed.editor.pos_of(text.line_to_byte(line.min(last)));
		for h in hunks {
			let (first, end) = (h.new.start, h.new.end.max(h.new.start + 1));
			if end <= top.saturating_sub(1) || first > bottom + 1 {
				continue;
			}
			let Some(a) = block_rect(ed, ui, pos_of_line(first)) else {
				continue;
			};
			let mark = match h.kind {
				Kind::Deleted => gfx::Rect::new(x, a.y - col.y, 0.0, 0.0),
				Kind::Added | Kind::Modified => {
					let b = block_rect(ed, ui, pos_of_line(end - 1)).unwrap_or(a);
					let (y0, y1) = (a.y.min(b.y), (a.y + a.h).max(b.y + b.h));
					gfx::Rect::new(x, y0 - col.y, 0.0, y1 - y0)
				},
			};
			marks.push((mark, h.kind));
		}
	}
	let changed = had || !marks.is_empty();
	ed.overlay.borrow_mut().marks = marks;
	if changed {
		ui.mark_paint(ed.over);
	}
}
