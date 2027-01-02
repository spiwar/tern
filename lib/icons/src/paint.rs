//! Icons of every set as a component: an `<svg>` element whose painter
//! retains the icon's geometry at every scale, tinted with the computed
//! `stroke` (stroke icons) or `color` (fill icons); color icons keep their
//! own paint, mixed ones with their `currentColor` parts in `color`.
//! `url(#ag)` uses the page's accent gradient.

use std::{
	cell::RefCell,
	sync::{Arc, LazyLock, OnceLock, Weak},
};

use parking_lot::Mutex;
use stencil_cache::Lru;
use stencil_color::Rgba;
use stencil_hash::HashMap;
use stencil_media::{Look, Options, Svg, Tint, TintPaints};
use stencil_svg::eval::{positive_size, rect_transform};
use stencil_ui::{
	ComputedStyle, Document, Handle, NodeId, PaintCx, Painted, Tag,
	css::{Property, Scheme, Value},
	gfx,
};

use crate::{AnyIcon, IconSet, IconStyle};

/// The page's `#ag` gradient goes from top-left to bottom-right.
static AG_STOPS: LazyLock<Arc<[gfx::Stop]>> = LazyLock::new(|| {
	Arc::from([gfx::Stop { offset: 0.0, color: Rgba::from_u32(0x44cfff) }, gfx::Stop {
		offset: 1.0,
		color:  Rgba::from_u32(0x3b6cff),
	}])
});

/// A stroke icon's base paint and the kit's `.ico` width.
const STROKE_STYLE: &str = "svg { stroke: currentColor; stroke-width: 1.45px }";

/// A mounted icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconHandle {
	/// The `<svg>` element.
	pub root: NodeId,
}

impl Handle for IconHandle {
	fn root(&self) -> NodeId {
		self.root
	}
}

impl IconHandle {
	/// Mounts `icon` as a new `<svg>` under `parent`: every set's
	/// [`RetainedComponent::mount`](stencil_ui::RetainedComponent::mount)
	/// (`icon_component!`).
	pub fn mount(icon: impl IconSet, ui: &mut Document, parent: NodeId) -> Self {
		let handle = Self { root: ui.create(Tag::Svg) };
		handle.show(ui, icon);
		ui.append(parent, handle.root);
		handle
	}

	/// The icon this element currently paints, if it still has an icon painter.
	pub fn current(self, ui: &Document) -> Option<AnyIcon> {
		ui.painted::<IconPainted>(self.root).map(|p| p.icon)
	}

	/// Shows `icon` in the mounted `<svg>`: a repaint, no element replaced
	/// (pooled rows swap icons as they scroll). Icons on the 16-unit grid
	/// carry kit's `.ico` (16 px unless their context sizes it); other marks
	/// (the logo) take their viewBox size.
	pub fn show(self, ui: &mut Document, icon: impl IconSet) {
		let icon = icon.any();
		let root = self.root;
		let size = icon.size();
		let (w, h) = (size.w, size.h);
		if icon.style() == IconStyle::Stroke || [w, h] == [16.0, 16.0] {
			ui.add_class(root, "ico");
			ui.style(root)
				.clear(Property::Width)
				.clear(Property::Height);
		} else {
			ui.remove_class(root, "ico");
			ui.style(root)
				.set(Property::Width, w)
				.set(Property::Height, h);
		}
		ui.set_painted(root, IconPainted::new(icon));
	}
}

/// One fitted SVG on a particular texel grid. Integer translations do not
/// change its recording; fractional translations do.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Variant {
	icon:    AnyIcon,
	dark:    bool,
	current: [u32; 4],
	stroke:  Option<u32>,
	accent:  bool,
	scale:   u32,
	fit:     [u32; 4],
}

/// A look keeps its identity while any scene references it, even if a large
/// frame has pushed it out of the hot cache before its next placement.
struct Recordings {
	hot:   Lru<Variant, Arc<gfx::RepeatDrawing>>,
	live:  HashMap<Variant, Weak<gfx::RepeatDrawing>>,
	sweep: usize,
}

impl Recordings {
	fn place(
		&mut self,
		scene: &mut gfx::Scene,
		origin: gfx::Vec2,
		key: Variant,
		create: impl FnOnce() -> gfx::RepeatDrawing,
	) {
		if let Some(drawing) = self.hot.get(&key) {
			scene.repeatable(origin, drawing);
			return;
		}
		let drawing = self
			.live
			.get(&key)
			.and_then(Weak::upgrade)
			.unwrap_or_else(|| {
				if self.live.len() >= self.sweep {
					self.live.retain(|_, drawing| drawing.strong_count() != 0);
					self.sweep = (self.live.len() * 2).max(128);
				}
				let drawing = Arc::new(create());
				self.live.insert(key, Arc::downgrade(&drawing));
				drawing
			});
		scene.repeatable(origin, &drawing);
		self.hot.insert(key, drawing, 1);
	}
}

thread_local! {
	static RECORDINGS: RefCell<Recordings> = RefCell::new(Recordings {
		hot: Lru::new(128), live: HashMap::default(), sweep: 128,
	});
}

#[derive(Clone, Copy)]
struct Grid {
	scale:  f32,
	offset: gfx::Vec2,
}

impl Grid {
	/// The fitted rect in the fragment, and the canvas placed in the parent
	/// raster. Both edges of the canvas lie on whole parent texels.
	fn placement(self, fit: gfx::Rect) -> Option<(gfx::Rect, gfx::Rect)> {
		let px = fit.origin() * self.scale + self.offset;
		let start = px.floor();
		let phase = px - start;
		let size_px = (phase + gfx::Vec2::from(fit.size()) * self.scale).ceil();
		// Large illustrations stay vectors; small repeated icons are the case
		// worth retaining an extra render target for.
		if !(size_px.x > 0.0 && size_px.y > 0.0 && size_px.max_element() <= 256.0) {
			return None;
		}
		let local = gfx::Rect::from_origin_size(phase / self.scale, fit.size());
		let at = (start - self.offset) / self.scale;
		let canvas = gfx::Rect::from_origin_size(at, (size_px / self.scale).into());
		Some((local, canvas))
	}
}

/// An icon's painted content.
struct IconPainted {
	icon:   AnyIcon,
	parsed: OnceLock<Option<Arc<ParsedIcon>>>,
}

impl IconPainted {
	const fn new(icon: AnyIcon) -> Self {
		Self { icon, parsed: OnceLock::new() }
	}

	fn parsed(&self, scheme: Scheme) -> Option<(&Arc<ParsedIcon>, bool)> {
		let light = self.parsed.get_or_init(|| parsed(self.icon)).as_ref()?;
		if scheme == Scheme::Dark
			&& let Some(dark) = &light.dark
		{
			return dark
				.get_or_init(|| parse_icon(self.icon, Scheme::Dark))
				.as_ref()
				.map(|dark| (dark, true));
		}
		Some((light, false))
	}

	fn look(&self, style: &ComputedStyle) -> Look<'_> {
		match self.icon.style() {
			IconStyle::Stroke => {
				let stroke_width = Some(stroke_width(style));
				if let Value::Url(url) = style.get(Property::Stroke)
					&& url.trim_start_matches('#') == "ag"
					&& let Some((parsed, _)) = self.parsed(style.scheme())
				{
					// The paint server replaces the stroke, not any authored fill.
					return Look { current: Rgba::BLACK, tint: Some(parsed.accent()), stroke_width };
				}
				Look { current: style.color(Property::Stroke), stroke_width, tint: None }
			},
			IconStyle::Fill | IconStyle::Mixed => {
				Look { current: style.color(Property::Color), ..Look::default() }
			},
			IconStyle::Color => Look::default(),
		}
	}

	/// Maps the shared drawing onto `rect` without changing the parsed document.
	fn draw(
		&self,
		scene: &mut gfx::Scene,
		rect: gfx::Rect,
		look: &Look<'_>,
		scheme: Scheme,
		grid: Option<Grid>,
	) {
		if look.tint.is_none()
			&& look.current.a() <= 0.0
			&& matches!(self.icon.style(), IconStyle::Stroke | IconStyle::Fill)
		{
			return;
		}
		let Some((parsed, dark)) = self.parsed(scheme) else {
			return;
		};
		// A box off the icon's aspect fits it centered, as SVG's default
		// `xMidYMid meet` does (a wide logo in a square mark).
		let gfx::Size { w, h } = parsed.svg.size();
		let scale = (rect.w / w).min(rect.h / h);
		let fit = gfx::Rect::new(
			rect.x + (rect.w - w * scale) / 2.0,
			rect.y + (rect.h - h * scale) / 2.0,
			w * scale,
			h * scale,
		);
		if let Some(grid) = grid
			&& let Some((local, canvas)) = grid.placement(fit)
		{
			let key = Variant {
				icon: self.icon,
				dark,
				current: look.current.0.map(f32::to_bits),
				stroke: look.stroke_width.map(f32::to_bits),
				accent: look.tint.is_some(),
				scale: grid.scale.to_bits(),
				fit: local.to_array().map(f32::to_bits),
			};
			RECORDINGS.with_borrow_mut(|cache| {
				cache.place(scene, canvas.origin(), key, || {
					let parsed = Arc::clone(parsed);
					let (current, stroke_width) = (look.current, look.stroke_width);
					gfx::RepeatDrawing::new(canvas.size(), move |scene, at| {
						let tint = key.accent.then(|| parsed.accent());
						parsed
							.svg
							.drawing()
							.draw(scene, local.translate(at.x, at.y), &Look {
								current,
								tint,
								stroke_width,
							});
					})
				});
			});
			return;
		}
		parsed.svg.drawing().draw(scene, fit, look);
	}
}

impl Painted for IconPainted {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let rect = cx.content.raw();
		if rect.w <= 0.0 || rect.h <= 0.0 {
			return;
		}
		// Magnified/projected layer rasters can exceed the fragment planner's
		// density ceiling; mildly minified fragments are kept at device scale.
		// Paint vectors on those grids, not a resampled otherwise-identical icon.
		let grid =
			(cx.scale == cx.doc.scale).then_some(Grid { scale: cx.scale, offset: cx.raster_offset });
		self.draw(cx.scene, rect, &self.look(cx.style), cx.style.scheme(), grid);
	}

	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		None
	}
}

/// A stroke icon's `stroke-width` in viewBox units. The `<svg>` element is
/// a CSS box, so its computed lengths carry its `zoom`; the viewBox → box
/// mapping scales the drawing by that zoom already (the box is zoomed), so
/// the width is taken back to user units here, as SVG content's own lengths
/// are (`stroke-width: 1.45` under `zoom: 2` strokes 2 × 1.45 css px per
/// unit of box scale, not 4 ×).
fn stroke_width(style: &ComputedStyle) -> f32 {
	let width = match style.get(Property::StrokeWidth) {
		// A bare number is user units already.
		Value::Number(n) => *n,
		_ => style
			.px_opt(Property::StrokeWidth, 0.0)
			.map_or(1.0, |w| w / style.zoom()),
	};
	width.max(0.0)
}

/// One icon's shared document and lazily prepared object-bounding-box accent.
pub struct ParsedIcon {
	/// The parsed document shared by painting and
	/// [`AnyIcon::svg`](crate::AnyIcon::svg).
	pub(super) svg: Svg,
	accent:         OnceLock<Vec<gfx::Paint>>,
	/// Only CSS-bearing SVGs can select a different paint in dark appearance.
	dark:           Option<OnceLock<Option<Arc<Self>>>>,
}

impl ParsedIcon {
	fn accent(&self) -> Tint<'_> {
		let paints = self.accent.get_or_init(|| {
			self
				.svg
				.drawing()
				.shape_boxes()
				.iter()
				.map(|&bounds| {
					if positive_size(bounds.size()) {
						return accent_gradient(rect_transform(bounds));
					}
					let side = bounds.w.max(bounds.h);
					if side == 0.0 {
						return gfx::Paint::Solid(AG_STOPS[0].color);
					}
					// Give axis-aligned strokes a square paint box in their own
					// coordinates so the selection accent doesn't erase them.
					let x = bounds.x - (side - bounds.w) / 2.0;
					let y = bounds.y - (side - bounds.h) / 2.0;
					accent_gradient(rect_transform(gfx::Rect::new(x, y, side, side)))
				})
				.collect()
		});
		Tint { paints: TintPaints::PerShape(paints), strokes_only: true }
	}
}

fn accent_gradient(transform: stencil_math::Affine2) -> gfx::Paint {
	gfx::Paint::Gradient(
		gfx::Gradient::new(
			gfx::GradientGeometry::Linear { start: gfx::Vec2::ZERO, end: gfx::Vec2::ONE },
			Arc::clone(&AG_STOPS),
		)
		.with_transform(transform)
		.with_interpolation(gfx::AlphaInterpolation::Straight, gfx::GradientColorSpace::Srgb)
		.with_later_hard_stops(),
	)
}

/// One entry per icon across all sets and threads; `None` caches a parse
/// failure.
type Icons = HashMap<AnyIcon, Option<Arc<ParsedIcon>>>;
static ICONS: LazyLock<Mutex<Icons>> = LazyLock::new(Mutex::default);

/// Shares the icon's base drawing and any alternate appearance across views.
pub fn parsed(icon: AnyIcon) -> Option<Arc<ParsedIcon>> {
	ICONS
		.lock()
		.entry(icon)
		.or_insert_with(|| parse_icon(icon, Scheme::Light))
		.clone()
}

fn parse_icon(icon: AnyIcon, scheme: Scheme) -> Option<Arc<ParsedIcon>> {
	let source = icon.source();
	let svg = parse_with_scheme(source.as_bytes(), icon.style(), scheme)?;
	Some(Arc::new(ParsedIcon {
		svg,
		accent: OnceLock::new(),
		// In the SVG parser, only <style> and style attributes can read the
		// scheme.
		dark: (scheme == Scheme::Light && source.contains("style")).then(OnceLock::new),
	}))
}

/// Drops `icon`'s cached parse.
pub fn forget(icon: AnyIcon) {
	ICONS.lock().remove(&icon);
}

/// Parses an icon's SVG as `style` draws it in the default appearance.
pub fn parse(source: &[u8], style: IconStyle) -> Option<Svg> {
	parse_with_scheme(source, style, Scheme::Light)
}

fn parse_with_scheme(source: &[u8], style: IconStyle, color_scheme: Scheme) -> Option<Svg> {
	Svg::parse_with(source, Options {
		style_sheet: (style == IconStyle::Stroke).then(|| STROKE_STYLE.into()),
		color_scheme,
		..Options::default()
	})
	.ok()
}

#[cfg(test)]
mod tests {
	use stencil_color::{Rgb8, Rgba8};
	use stencil_math::Affine2;
	use stencil_svg::{Color, Node, Paint};
	use stencil_ui::{
		ComputedStyle, Document, NodeId, Tag,
		css::{Length, Property, Scheme, Value},
		ui,
	};

	use super::{IconHandle, IconPainted, Look, Rgba, accent_gradient, gfx, parsed};
	use crate::{AnyIcon, Icon, IconData, IconStyle};

	#[test]
	fn dynamic_icon_changes_the_glyph_without_replacing_the_node() {
		fn draw(doc: &mut Document, parent: NodeId, icon: Icon) {
			ui!(patch doc, parent => <button><i:{icon}/></button>);
		}
		let mut doc = Document::new();
		let button = doc.create(Tag::Button);
		doc.append(doc.body(), button);
		draw(&mut doc, button, Icon::Check);
		let glyph = IconHandle { root: doc.children(button)[0] };
		assert_eq!(glyph.current(&doc), Some(Icon::Check.to_any()));
		draw(&mut doc, button, Icon::Minus);
		assert_eq!(doc.children(button), &[glyph.root]);
		assert_eq!(glyph.current(&doc), Some(Icon::Minus.to_any()));
	}

	#[test]
	fn every_icon_parses_plain_and_with_the_gradient() {
		let mut style = ComputedStyle::initial();
		style.set(Property::Stroke, Value::Url("#ag".into()));
		style.set(Property::StrokeWidth, Value::Number(1.45));
		for &icon in Icon::ALL {
			let painted = IconPainted::new(icon.any());
			let (parsed, _) = painted
				.parsed(Scheme::Light)
				.unwrap_or_else(|| panic!("{} does not parse", icon.name()));
			let rect = gfx::Rect::from_origin_size(gfx::Vec2::ZERO, parsed.svg.size());
			let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
			painted.draw(&mut scene, rect, &Look::default(), Scheme::Light, None);
			if icon.style() == IconStyle::Stroke {
				painted.draw(
					&mut scene,
					rect,
					&Look { stroke_width: Some(2.0), ..Look::default() },
					Scheme::Light,
					None,
				);
				painted.draw(&mut scene, rect, &painted.look(&style), Scheme::Light, None);
			}
		}
	}

	#[test]
	fn an_icon_repaints_its_gradient_when_the_scheme_changes() {
		static ADAPTIVE: IconData = IconData {
			name:   "adaptive",
			source: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
				<defs><linearGradient id="ink">
					<stop offset="0" style="stop-color:light-dark(#fff,#000)"/>
					<stop offset="1" style="stop-color:light-dark(#ddd,#222)"/>
				</linearGradient></defs>
				<rect width="16" height="16" fill="url(#ink)"/>
			</svg>"##,
			size:   stencil_math::Size::new(16.0, 16.0),
			style:  IconStyle::Color,
		};
		let painter = IconPainted::new(AnyIcon(&ADAPTIVE));
		let rect = gfx::Rect::new(0.0, 0.0, 16.0, 16.0);
		for (scheme, expected) in [
			(Scheme::Light, [0xffffff, 0xdddddd]),
			(Scheme::Dark, [0x000000, 0x222222]),
			(Scheme::Light, [0xffffff, 0xdddddd]),
		] {
			let mut scene = gfx::Scene::new(Rgba8::TRANSPARENT);
			painter.draw(&mut scene, rect, &Look::default(), scheme, None);
			let stops = (0..scene.command_count())
				.find_map(|i| {
					scene.inspect_command(i, |cmd| {
						let gfx::RecordedCommand::FillPath { paint: gfx::Paint::Gradient(paint), .. } =
							cmd
						else {
							return None;
						};
						Some(
							paint
								.stops()
								.iter()
								.map(|stop| stop.color)
								.collect::<Vec<_>>(),
						)
					})
				})
				.expect("icon draws its gradient");
			assert_eq!(stops, expected.map(Rgba::from_u32));
		}
	}

	#[test]
	fn the_stroke_width_is_in_view_box_units_under_zoom() {
		let mut style = ComputedStyle::initial();
		style.set(Property::StrokeWidth, Value::Length(Length::Px(1.45)));
		assert_eq!(super::stroke_width(&style), 1.45);
		// `stroke-width: 1.45` under `zoom: 2` computes to 2.9px on the
		// zoomed `<svg>`; the zoomed box scales the drawing once already.
		style.set(Property::Zoom, Value::Number(2.0));
		style.set(Property::StrokeWidth, Value::Length(Length::Px(2.9)));
		assert_eq!(super::stroke_width(&style), 1.45);
		style.set(Property::StrokeWidth, Value::Number(1.45));
		assert_eq!(super::stroke_width(&style), 1.45);
	}

	#[test]
	fn the_element_stroke_overrides_the_file() {
		// This file is authored at 1.25; its parsed document uses the kit's 1.45.
		let icon = Icon::BrushMonoline.any();
		let svg = icon.svg().expect("brush-monoline parses");
		let path = svg
			.tree()
			.root
			.children
			.iter()
			.find_map(|node| match node {
				Node::Path(path) if path.stroke.is_some() => Some(path),
				_ => None,
			})
			.expect("brush-monoline has a stroke");
		let stroke = path.stroke.as_ref().unwrap();
		assert_eq!(stroke.style.width, 1.45);
		assert!(matches!(&stroke.paint, Paint::Color(Color::Current)));

		let painted = IconPainted::new(icon);
		let rect = gfx::Rect::from_origin_size(gfx::Vec2::ZERO, svg.size());
		let mut style = ComputedStyle::initial();
		style.set(Property::StrokeWidth, Value::Number(3.0));
		let current = Rgba::from_u32(0xc70007);
		style.set(Property::Stroke, Value::Color(current));
		let look = painted.look(&style);
		assert_eq!(look.current, current);
		assert_eq!(look.stroke_width, Some(3.0));
		assert!(look.tint.is_none());
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		painted.draw(&mut scene, rect, &look, Scheme::Light, None);
		let stroke_style = gfx::StrokeStyle { width: 3.0, ..stroke.style.clone() };
		let thick = gfx::prepare_stroke(&path.data, &stroke_style);
		assert!((0..scene.command_count()).any(|i| scene.inspect_command(i, |cmd| {
			matches!(cmd, gfx::RecordedCommand::StrokePath {
				stroke, paint: gfx::Paint::Solid(color), ..
			} if stroke.key() == thick.key() && *color == current)
		})));

		style.set(Property::Stroke, Value::Url("#ag".into()));
		let look = painted.look(&style);
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		painted.draw(&mut scene, rect, &look, Scheme::Light, None);
		assert!((0..scene.command_count()).any(|i| scene.inspect_command(i, |cmd| {
			let gfx::RecordedCommand::StrokePath {
				stroke, paint: gfx::Paint::Gradient(gradient), ..
			} = cmd
			else {
				return false;
			};
			assert_eq!(gradient.stops(), [
				gfx::Stop { offset: 0.0, color: Rgba::from_u32(0x44cfff) },
				gfx::Stop { offset: 1.0, color: Rgba::from_u32(0x3b6cff) },
			]);
			stroke.key() == thick.key()
		})));
	}

	#[test]
	fn the_accent_uses_the_strokes_object_box_and_leaves_the_fill_alone() {
		let mut style = ComputedStyle::initial();
		style.set(Property::Stroke, Value::Url("#ag".into()));
		style.set(Property::StrokeWidth, Value::Number(3.0));
		let rect = gfx::Rect::new(0.0, 0.0, 16.0, 16.0);
		for (icon, transform, filled) in [
			(Icon::Split, Some([12.0, 0.0, 0.0, 12.0, 2.0, 2.0]), false),
			(Icon::FillSolid, Some([10.5, 0.0, 0.0, 10.5, 2.75, 2.75]), true),
			(Icon::Sliders, None, false),
		] {
			let expected = transform.map(|m| accent_gradient(Affine2::from_cols_array(&m)));
			let painted = IconPainted::new(icon.any());
			let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
			painted.draw(&mut scene, rect, &painted.look(&style), Scheme::Light, None);
			let (mut saw_gradient, mut saw_fill) = (false, false);
			for i in 0..scene.command_count() {
				scene.inspect_command(i, |cmd| match cmd {
					gfx::RecordedCommand::FillPath { paint, .. } => {
						assert_eq!(paint, &gfx::Paint::Solid(Rgba::BLACK));
						saw_fill = true;
					},
					gfx::RecordedCommand::StrokePath { paint, .. } => {
						assert!(matches!(paint, gfx::Paint::Gradient(_)), "{icon:?}: {paint:?}");
						if let Some(expected) = &expected {
							assert_eq!(paint, expected, "{icon:?}");
						}
						saw_gradient = true;
					},
					_ => {},
				});
			}
			assert!(saw_gradient, "{icon:?}");
			assert_eq!(saw_fill, filled, "{icon:?}");
		}
	}

	/// A mixed mark: a square in `currentColor` beside one in brand red.
	static MIXED: IconData = IconData {
		name:   "mixed",
		source: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill="currentColor" d="M0 0h8v8H0z"/><path fill="#c70007" d="M8 8h8v8H8z"/></svg>"##,
		size:   stencil_math::Size::new(16.0, 16.0),
		style:  IconStyle::Mixed,
	};

	#[test]
	fn a_mixed_icon_paints_current_color_and_keeps_its_own() {
		let icon = AnyIcon(&MIXED);
		let svg = icon.svg().expect("the mixed mark parses");
		let colors: Vec<_> = svg
			.tree()
			.root
			.children
			.iter()
			.filter_map(|node| {
				let Node::Path(path) = node else {
					return None;
				};
				match &path.fill.as_ref()?.paint {
					Paint::Color(color) => Some(*color),
					_ => None,
				}
			})
			.collect();
		assert_eq!(colors, [Color::Current, Color::Rgb(Rgb8([0xc7, 0, 7]))]);

		let painted = IconPainted::new(icon);
		let rect = gfx::Rect::from_origin_size(gfx::Vec2::ZERO, svg.size());
		for current in [Rgba::from_u32(0xeeeef0), Rgba::from_u32(0x111112)] {
			let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
			painted.draw(&mut scene, rect, &Look { current, ..Look::default() }, Scheme::Light, None);
			let fills: Vec<_> = (0..scene.command_count())
				.filter_map(|i| {
					scene.inspect_command(i, |cmd| match cmd {
						gfx::RecordedCommand::FillPath { paint: gfx::Paint::Solid(color), .. } => {
							Some(*color)
						},
						_ => None,
					})
				})
				.collect();
			assert_eq!(fills, [current, Rgba::from_u32(0xc70007)]);
		}
	}

	/// A mark with nested groups: a translucent `currentColor` square under
	/// a stroke in brand red.
	static NESTED: IconData = IconData {
		name:   "nested",
		source: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><g transform="matrix(0.5 0 0 0.5 0 0)"><path fill="currentColor" fill-opacity="0.45" d="M2 2h12v12H2z"/><g transform="translate(4 4)"><path fill="none" stroke="#c70007" stroke-width="2" d="M4 4h20v20"/></g></g></svg>"##,
		size:   stencil_math::Size::new(16.0, 16.0),
		style:  IconStyle::Mixed,
	};

	#[cfg(not(target_arch = "wasm32"))]
	struct NoGlyphs;

	#[cfg(not(target_arch = "wasm32"))]
	impl gfx::GlyphSource for NoGlyphs {
		fn rasterize(&mut self, _: gfx::GlyphKey) -> Option<gfx::GlyphImage> {
			None
		}
	}

	/// Record each icon in its own paint chunk: a duplicate may not become
	/// visible to the renderer until immutable and moved chunks meet.
	#[cfg(not(target_arch = "wasm32"))]
	fn file_sheet(count: u32, mut place: impl FnMut(&mut gfx::Scene, u32, gfx::Rect)) -> gfx::Scene {
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		for i in 0..count {
			let mut chunk = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
			let rect = gfx::Rect::new((i % 40 * 16) as f32, (i / 40 * 16) as f32, 16.0, 16.0);
			place(&mut chunk, i, rect);
			if i % 2 == 0 {
				scene.append_cached(&std::sync::Arc::new(chunk));
			} else {
				scene.append(&mut chunk);
			}
		}
		scene
	}

	#[cfg(not(target_arch = "wasm32"))]
	#[test]
	fn cold_file_singletons_cost_exactly_the_inline_draws() {
		let gpu = gfx::Gpu::new().expect("graphics device");
		let grid = super::Grid { scale: 1.0, offset: gfx::Vec2::ZERO };
		for count in [1, 32] {
			let [inline, candidates] = [None, Some(grid)].map(|grid| {
				let sheet = file_sheet(count, |chunk, i, rect| {
					let look = Look {
						current: Rgba::from_u32(0x114400 + i),
						stroke_width: Some(1.45),
						..Look::default()
					};
					IconPainted::new(Icon::File.any()).draw(chunk, rect, &look, Scheme::Light, grid);
				});
				let mut renderer = gfx::Renderer::new(&gpu);
				renderer.render_offscreen(
					&gpu,
					&sheet,
					&mut NoGlyphs,
					count * 16,
					16,
					1.0,
					Rgba::WHITE,
				);
				renderer.frame_timings()
			});
			assert!(inline.draws > 0);
			assert_eq!((candidates.canvases, candidates.draws), (0, inline.draws), "{count} looks");
		}
	}

	#[cfg(not(target_arch = "wasm32"))]
	fn explicit_file_fragment(look: &Look<'_>) -> std::sync::Arc<gfx::Fragment> {
		let tile = gfx::Rect::new(0.0, 0.0, 16.0, 16.0);
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		IconPainted::new(Icon::File.any()).draw(&mut scene, tile, look, Scheme::Light, None);
		std::sync::Arc::new(gfx::Fragment {
			id: gfx::FragmentId::next(),
			version: 1,
			size: tile.size(),
			origin: gfx::Vec2::ZERO,
			scene,
		})
	}

	#[cfg(not(target_arch = "wasm32"))]
	#[test]
	fn cold_and_warm_file_sheet_sample_every_placement() {
		let gpu = gfx::Gpu::new().expect("graphics device");
		let grid = super::Grid { scale: 1.0, offset: gfx::Vec2::ZERO };
		let look =
			Look { current: Rgba::from_u32(0x571bc1), stroke_width: Some(1.45), ..Look::default() };
		let fragment = explicit_file_fragment(&look);
		let frame = |renderer: &mut gfx::Renderer, sheet: &gfx::Scene, width: u32| {
			renderer.render_offscreen(&gpu, sheet, &mut NoGlyphs, width, 480, 1.0, Rgba::WHITE);
			renderer.frame_timings()
		};

		// Controls for the old cold frame (first inline), and for the exact
		// cost of one raster and 1,200 samples on this graphics backend.
		let [first_inline, all_samples] = [true, false].map(|first_inline| {
			let sheet = file_sheet(1200, |chunk, i, rect| {
				if first_inline && i == 0 {
					IconPainted::new(Icon::File.any()).draw(chunk, rect, &look, Scheme::Light, None);
				} else {
					chunk.fragment(rect, &fragment);
				}
			});
			frame(&mut gfx::Renderer::new(&gpu), &sheet, 640)
		});
		assert_eq!(all_samples.canvases, 1);
		assert!(first_inline.draws > all_samples.draws, "the control must detect a stray vector");

		let candidates = || {
			file_sheet(1200, |chunk, _, rect| {
				IconPainted::new(Icon::File.any()).draw(chunk, rect, &look, Scheme::Light, Some(grid));
			})
		};
		let sheet = candidates();
		let mut renderer = gfx::Renderer::new(&gpu);
		let cold = frame(&mut renderer, &sheet, 640);
		assert_eq!((cold.canvases, cold.draws), (1, all_samples.draws));
		// A new recording and resized root must draw all placements again,
		// but the same renderer already has the immutable icon's pixels.
		let warm = frame(&mut renderer, &candidates(), 641);
		assert_eq!((warm.canvases, warm.draws), (0, 1));
		eprintln!(
			"1,200 files, draws: first inline {}, all samples {}, warm {}",
			first_inline.draws, cold.draws, warm.draws
		);

		// Draw counts alone can't detect a missing placement in an instance
		// batch. Compare *every* displayed tile to an independent inline one.
		let inline =
			renderer.render_to_image(&gpu, &fragment.scene, &mut NoGlyphs, 16, 16, 1.0, Rgba::WHITE);
		assert!(inline.pixels.iter().any(|p| p.0[1] < 128), "the file glyph must have ink");
		let image = renderer.render_to_image(&gpu, &sheet, &mut NoGlyphs, 640, 480, 1.0, Rgba::WHITE);
		for y in 0..480 {
			for x in 0..640 {
				let expected = inline.pixel(x % 16, y % 16).0;
				let actual = image.pixel(x, y).0;
				assert!(
					actual
						.into_iter()
						.zip(expected)
						.all(|(a, b)| a.abs_diff(b) <= 3),
					"file tile at ({x}, {y}): {actual:?} != {expected:?}"
				);
			}
		}
	}

	#[cfg(not(target_arch = "wasm32"))]
	#[test]
	fn cold_file_repeat_survives_128_intervening_looks() {
		let gpu = gfx::Gpu::new().expect("graphics device");
		let grid = super::Grid { scale: 1.0, offset: gfx::Vec2::ZERO };
		let look = |i| Look {
			current: Rgba::from_u32(0x714400 + i),
			stroke_width: Some(1.45),
			..Look::default()
		};
		let fragment = explicit_file_fragment(&look(0));
		// The paint cache can evict the first look, but a live paint chunk
		// still owns its placement. Its next occurrence has to meet it.
		let [control, candidates] = [false, true].map(|candidates| {
			let sheet = file_sheet(130, |chunk, i, rect| {
				let color = if i == 129 { 0 } else { i };
				if !candidates && color == 0 {
					chunk.fragment(rect, &fragment);
				} else {
					IconPainted::new(Icon::File.any()).draw(
						chunk,
						rect,
						&look(color),
						Scheme::Light,
						candidates.then_some(grid),
					);
				}
			});
			let mut renderer = gfx::Renderer::new(&gpu);
			renderer.render_offscreen(&gpu, &sheet, &mut NoGlyphs, 640, 64, 1.0, Rgba::WHITE);
			renderer.frame_timings()
		});
		assert_eq!(control.canvases, 1);
		assert_eq!((candidates.canvases, candidates.draws), (1, control.draws));
	}

	#[cfg(not(target_arch = "wasm32"))]
	#[test]
	fn repeated_fractional_icons_match_inline_under_transforms() {
		use stencil_math::{Mat4, Vec3};
		let gpu = gfx::Gpu::new().expect("graphics device");
		for scale in [1.0, 2.0] {
			for rotated in [false, true] {
				let render = |share: bool| {
					let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
					let offset = if rotated {
						gfx::Vec2::ZERO
					} else {
						gfx::Vec2::splat(0.25 * scale)
					};
					let mut layer = gfx::Layer::new(gfx::Rect::new(0.0, 0.0, 70.0, 40.0));
					layer.transform = Mat4::from_translation(Vec3::new(10.25, 2.25, 0.0));
					if rotated {
						layer.transform *= Mat4::from_rotation_z(0.17);
					}
					layer.raster_scale = Some(scale);
					layer.raster_offset = Some(offset);
					scene.push_layer(layer);
					scene.push_clip(gfx::Rect::new(3.0, 1.0, 52.0, 34.0), gfx::Radii::all(3.0));
					for (i, icon) in [AnyIcon(&NESTED), Icon::Check.any()]
						.into_iter()
						.enumerate()
					{
						let painters = [(); 3].map(|()| IconPainted::new(icon));
						let mut style = ComputedStyle::initial();
						style.set(Property::Color, Value::Color(Rgba::new(0.2, 0.3, 0.8, 0.8)));
						style.set(Property::Stroke, Value::Url("#ag".into()));
						style.set(Property::StrokeWidth, Value::Number(2.375));
						for (x, painter) in [1.125, 19.125, 37.125].into_iter().zip(&painters) {
							let rect = gfx::Rect::new(x, 1.375 + i as f32 * 17.0, 17.75, 15.25);
							let grid = super::Grid { scale, offset };
							painter.draw(
								&mut scene,
								rect,
								&painter.look(&style),
								Scheme::Light,
								share.then_some(grid),
							);
							if x == 1.125 {
								// Covers ink from this icon and lies behind the next
								// two. Gathering all samples at either end changes ink.
								scene.fill(
									gfx::Rect::new(2.0, rect.y + 2.0, 48.0, 8.0),
									gfx::Radii::ZERO,
									&gfx::Paint::Solid(Rgba::new(0.8, 0.2, 0.1, 0.65)),
								);
							}
						}
					}
					scene.pop_clip();
					scene.pop_layer();
					gfx::Renderer::new(&gpu).render_to_image(
						&gpu,
						&scene,
						&mut NoGlyphs,
						160,
						100,
						scale,
						Rgba::WHITE,
					)
				};
				let original = render(false);
				let shared = render(true);
				let diff = original
					.pixels
					.iter()
					.zip(&shared.pixels)
					.flat_map(|(a, b)| a.0.into_iter().zip(b.0).map(|(a, b)| a.abs_diff(b)))
					.max()
					.unwrap();
				eprintln!("scale {scale}, rotated {rotated}: worst pixel channel difference {diff}");
				assert!(diff <= 3, "scale {scale}, rotated {rotated}: worst channel difference {diff}");
			}
		}
	}

	/// What `painted` draws into `rect` as `look`, as the scene's debug text.
	fn drawn(painted: &IconPainted, rect: gfx::Rect, look: &Look<'_>) -> String {
		let mut scene = gfx::Scene::new(stencil_color::Rgba8::TRANSPARENT);
		painted.draw(&mut scene, rect, look, Scheme::Light, None);
		format!("{scene:?}")
	}

	/// Paints `looks` one after another with one painter: each draws what a
	/// painter new to it draws, and not what the look before it drew.
	fn repaints(icon: AnyIcon, looks: &[(gfx::Rect, Look<'_>)]) {
		let reused = IconPainted::new(icon);
		let mut before = String::new();
		for (rect, look) in looks {
			let now = drawn(&reused, *rect, look);
			assert_eq!(now, drawn(&IconPainted::new(icon), *rect, look), "{icon:?}");
			assert_ne!(now, before, "{icon:?} drew the look before again");
			before = now;
		}
	}

	#[test]
	fn a_repaint_in_another_look_or_box_draws_what_a_first_paint_does() {
		let small = gfx::Rect::new(4.0, 6.0, 16.0, 16.0);
		let large = gfx::Rect::new(4.0, 6.0, 24.0, 20.0);
		let icon = Icon::Check.any();
		let parsed = parsed(icon).expect("check parses");
		let accent = parsed.accent();
		let stroke = |width: f32, red: f32, tint| Look {
			stroke_width: Some(width),
			current: Rgba::new(red, 0.5, 0.5, 1.0),
			tint,
		};
		repaints(icon, &[
			(small, stroke(1.45, 0.0, None)),
			(small, stroke(3.0, 0.0, None)),
			(small, stroke(3.0, 1.0, None)),
			(large, stroke(3.0, 1.0, None)),
			(large, stroke(3.0, 1.0, Some(accent))),
			(small, stroke(1.45, 0.0, None)),
		]);
		let mixed = |current: Rgba8| Look { current: current.into(), ..Look::default() };
		repaints(AnyIcon(&NESTED), &[
			(small, mixed(Rgba8([0xee, 0xee, 0xf0, 0xff]))),
			(small, mixed(Rgba8([0x11, 0x11, 0x12, 0xff]))),
			(large, mixed(Rgba8([0x11, 0x11, 0x12, 0xff]))),
		]);
	}
}
