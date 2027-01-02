//! XML document adapter and resolved-tree output.

mod style;

#[cfg(test)]
mod tests;

use std::{borrow::Cow, cell::RefCell, mem, sync::Arc};

use smallvec::SmallVec;
use stencil_color::Rgb8;
use stencil_encoding::data_url::{DataUrl, strip_scheme};
use stencil_hash::HashMap;
use stencil_math::{Affine2, Rect, Size};
use stencil_path::PathBuilder;
use stencil_xml::{Document, Node as XmlNode, NodeId, RootTag, SVG_NS, XLINK_NS, XML_NS};

use self::style::{ComputedStyle, StyleIndex};
use super::{
	Attr, Bounds, ClipStep, Element, Evaluator, FilterImage, FilterOperation, GradientKind,
	GradientStep, GroupKind, GroupStep, Host, ImageStep, MaskStep, PatternStep, Placement,
	ResolvedFilter, ResourceKey, RootViewport, ShapeStep, Shaper, Sink, StyleColor, TextStep,
	geometry,
	style::dimensions as computed_dimensions,
	walk::{MAX_NODES, intrinsic_size, stroke_pad},
};
use crate::{
	BaseGradient, ClipPath, Color, Error, Fill, FillRule, Filter, FilterImageKind, FilterKind,
	FilterPrimitive, Group, ImageKind, ImageNode, LinearGradient, Mask, Node, Options, Paint,
	PathNode, Pattern, RadialGradient, SharedShaper, Stop, Tree,
	options::{DEFAULT_DPI, DEFAULT_FONT_SIZE, DEFAULT_SIZE},
	units::UnitsContext,
};

struct XmlHost<'doc, 'input, 'opt, 'hooks> {
	doc:        &'doc Document<'input>,
	options:    &'opt Options<'hooks>,
	styles:     StyleIndex,
	defaults:   ComputedStyle,
	by_id:      HashMap<&'doc str, NodeId>,
	attributes: RefCell<Attributes<'doc>>,
	bare_svg:   bool,
}

// Geometry and resource evaluation read several attributes of the same node
// in succession. Index those names once, including absent attributes.
struct Attributes<'doc> {
	node:    Option<NodeId>,
	indices: [u8; Attr::TEXTS.len()],
	values:  SmallVec<[(Attr, &'doc str); 8]>,
}

impl<'doc> Attributes<'doc> {
	fn new() -> Self {
		Self { node: None, indices: [u8::MAX; Attr::TEXTS.len()], values: SmallVec::new() }
	}

	fn load(&mut self, node: XmlNode<'doc, '_>) {
		self.node = Some(node.id());
		for (name, _) in self.values.drain(..) {
			self.indices[name as usize] = u8::MAX;
		}
		for attr in node.attributes() {
			let name = match (attr.namespace(), attr.name()) {
				(None, name) => Attr::from_name(name),
				(Some(XLINK_NS), "href") => Some(Attr::XlinkHref),
				(Some(XML_NS), "space") => Some(Attr::XmlSpace),
				_ => None,
			};
			if let Some(name) = name {
				self.indices[name as usize] = self.values.len() as u8;
				self.values.push((name, attr.value()));
			}
		}
	}
}

impl<'doc, 'input, 'opt, 'hooks> XmlHost<'doc, 'input, 'opt, 'hooks> {
	fn new(doc: &'doc Document<'input>, options: &'opt Options<'hooks>) -> Result<Self, Error> {
		let bare_svg = doc.root_element().tag_name().namespace().is_none();
		let mut by_id = HashMap::default();
		let mut styles = StyleIndex::default();
		for (i, node) in doc.descendants().filter(XmlNode::is_element).enumerate() {
			if i == MAX_NODES {
				return Err(Error::ElementsLimitReached);
			}
			if let Some(id) = node.attribute("id").filter(|id| !id.is_empty()) {
				if by_id.is_empty() {
					by_id.reserve(doc.node_count().min(64));
				}
				by_id.entry(id).or_insert_with(|| node.id());
			}
			if node.has_tag_name("style") {
				styles.add_element(node, bare_svg);
			}
		}
		styles.add_override(options.style_sheet.as_deref());
		Ok(Self {
			doc,
			options,
			by_id,
			styles,
			defaults: ComputedStyle::root_defaults(options),
			attributes: RefCell::new(Attributes::new()),
			bare_svg,
		})
	}
}

impl<'doc, 'input> XmlHost<'doc, 'input, '_, '_> {
	fn node(&self, node: NodeId) -> XmlNode<'doc, 'input> {
		self
			.doc
			.get_node(node)
			.expect("an XML handle from this host")
	}

	fn attribute(&self, node: NodeId, name: Attr) -> Option<&'doc str> {
		let mut attributes = self.attributes.borrow_mut();
		if attributes.node != Some(node) {
			attributes.load(self.node(node));
		}
		attributes
			.values
			.get(usize::from(attributes.indices[name as usize]))
			.map(|&(_, value)| value)
	}

	fn id(&self, node: NodeId) -> &str {
		self.attribute(node, Attr::Id).unwrap_or_default()
	}
}

impl Host for XmlHost<'_, '_, '_, '_> {
	type Computed<'doc>
		= ComputedStyle
	where
		Self: 'doc;
	type Image = ImageKind;
	type Node = NodeId;

	fn kind(&self, node: NodeId) -> Element {
		let node = self.node(node);
		if node.is_element() {
			let tag = node.tag_name();
			if tag.namespace() == Some(SVG_NS) || self.bare_svg && tag.namespace().is_none() {
				Element::from_name(tag.name())
			} else {
				Element::Foreign
			}
		} else if node.is_text() {
			Element::Characters
		} else {
			Element::NonElement
		}
	}

	fn children(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
		self.node(node).children().map(|node| node.id())
	}

	fn parent(&self, node: NodeId) -> Option<NodeId> {
		Some(self.node(node).parent_element()?.id())
	}

	fn compare_order(&self, a: NodeId, b: NodeId) -> std::cmp::Ordering {
		a.index().cmp(&b.index())
	}

	fn attr(&self, node: NodeId, name: Attr) -> Option<Cow<'_, str>> {
		self.attribute(node, name).map(Cow::Borrowed)
	}

	fn characters(&self, node: NodeId) -> Option<&str> {
		self.node(node).text()
	}

	fn lookup(&self, id: &str) -> Option<NodeId> {
		self.by_id.get(id).copied()
	}

	fn languages(&self) -> impl Iterator<Item = &str> + '_ {
		self.options.languages.iter().map(String::as_str)
	}

	fn style<'doc>(
		&'doc self,
		node: NodeId,
		parent: Option<&ComputedStyle>,
		units: &UnitsContext,
		_instance: bool,
	) -> Self::Computed<'doc> {
		ComputedStyle::resolve(
			&self.styles,
			self.node(node),
			parent.unwrap_or(&self.defaults),
			units,
			self.options.color_scheme,
		)
	}

	fn attribute_transform(&self, _node: NodeId, style: &ComputedStyle) -> Option<Affine2> {
		style.attribute_transform()
	}

	fn image(&self, _node: NodeId, href: &str) -> Option<(ImageKind, Size)> {
		let kind = decode_image_href(href, self.options)?;
		let size = match &kind {
			ImageKind::Raster(image) => {
				let [w, h] = image.size();
				Size::new(w as f32, h as f32)
			},
			ImageKind::Svg(tree) => tree.size,
		};
		Some((kind, size))
	}
}

/// Evaluates an already parsed document into its static scene tree.
pub fn build_tree(doc: &Document<'_>, options: &Options<'_>) -> Result<Tree, Error> {
	let root = doc.root_element();
	let root_name = root.tag_name();
	if root_name.name() != "svg" || !matches!(root_name.namespace(), None | Some(SVG_NS)) {
		return Err(Error::NotAnSvg);
	}
	let host = XmlHost::new(doc, options)?;
	let units = UnitsContext {
		dpi: options.dpi,
		..geometry::css_units(options.default_size, options.font_size)
	};
	let svg = Evaluator::new(&host, root.id(), units)?;
	let mut size = svg.intrinsic_size().ok_or(Error::InvalidSize)?;
	let mut shaping = options
		.typesetter
		.as_deref()
		.map(|typesetter| SharedShaper::new(typesetter, &options.font_family));
	let mut output = svg.evaluate(
		&mut TreeBuilder::default(),
		RootViewport::new(Rect::new(0.0, 0.0, size.w, size.h)),
		shaping.as_mut().map(|backend| backend as &mut dyn Shaper),
	)?;
	let Some(Node::Group(root)) = output.pop() else {
		unreachable!("evaluation emits one root group")
	};
	let mut root = *root;
	root.recompute_bounds();
	if svg.view.is_none() && computed_dimensions(&svg.root_style) == [None, None] {
		// Keep the initial viewport as the percentage basis, but size the
		// output to the content's far edges in document coordinates.
		let bounds = root.abs_bounding_box;
		let measured = Size::new(bounds.right(), bounds.bottom());
		if geometry::positive_size(measured) {
			size = measured;
		}
	}
	Ok(Tree { size, root })
}

impl geometry::Attrs for RootTag<'_> {
	fn attr(&self, name: Attr) -> Option<Cow<'_, str>> {
		self.attribute(name.text()).map(Cow::Borrowed)
	}
}

/// Computes intrinsic dimensions from the document's root tag; `None` for a
/// root other than `svg`.
pub fn probe_root(root: &RootTag<'_>) -> Option<Size> {
	let name = root.tag_name();
	if name.name() != "svg" || !matches!(name.namespace(), None | Some(SVG_NS)) {
		return None;
	}
	let view = geometry::view(root);
	let viewport = view.map_or(DEFAULT_SIZE, |(rect, _)| rect.size());
	let units =
		UnitsContext { dpi: DEFAULT_DPI, ..geometry::css_units(viewport, DEFAULT_FONT_SIZE) };
	let (dimensions, units) = style::root_dimensions(root, units);
	intrinsic_size(root, dimensions, &units, view)
}

type Content = SmallVec<[Node; 1]>;

#[derive(Default)]
struct TreeBuilder {
	paints:  HashMap<ResourceKey<NodeId>, (Paint, f32)>,
	clips:   HashMap<ResourceKey<NodeId>, Arc<ClipPath>>,
	masks:   HashMap<ResourceKey<NodeId>, Arc<Mask>>,
	filters: HashMap<ResourceKey<NodeId>, (Arc<Filter>, Rect)>,
	#[cfg(test)]
	glyphs:  Option<Vec<(NodeId, u32, f32, stencil_math::Vec2)>>,
}

impl<'doc, 'input, 'opt, 'hooks> Sink<XmlHost<'doc, 'input, 'opt, 'hooks>> for TreeBuilder {
	type Clip = Arc<ClipPath>;
	type Content = Content;
	type Filter = Arc<Filter>;
	type Mask = Arc<Mask>;
	type Paint = Paint;
	type Shaping<'fonts> = dyn Shaper + 'fonts;

	fn has_content(&self, content: &Content) -> bool {
		!content.is_empty()
	}

	fn append(&mut self, parent: &mut Content, child: Content) {
		parent.extend(child);
	}

	fn bounds(&mut self, content: &mut Content, placement: Placement) -> Bounds {
		if content.is_empty() {
			return Bounds::default();
		}
		let mut group = Group {
			abs_transform: placement.absolute,
			children: mem::take(content).into_vec(),
			..Group::default()
		};
		group.recompute_bounds();
		*content = SmallVec::from_vec(group.children);
		Bounds { object: Some(group.bounding_box), ink: Some(group.stroke_bounding_box) }
	}

	fn group(
		&mut self,
		host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		parent: &mut Content,
		node: NodeId,
		step: GroupStep<Self::Clip, Self::Mask, Self::Filter>,
		mut content: Content,
	) {
		let placement = step.placement;
		if step.kind == GroupKind::Leaf && content.is_empty() {
			return;
		}
		if step.kind == GroupKind::Leaf
			&& content.len() == 1
			&& placement.local == Affine2::IDENTITY
			&& !step.effect_scope
			&& step.viewport_clip.is_none()
			&& step.filters.is_empty()
		{
			let mut leaf = content.pop().expect("one leaf");
			if leaf.id().is_empty() {
				host.id(node).clone_into(node_id(&mut leaf));
			}
			parent.push(leaf);
			return;
		}
		let id = if matches!(step.kind, GroupKind::Resource | GroupKind::Anonymous) {
			String::new()
		} else if step.kind == GroupKind::Leaf {
			let authored = host.id(node);
			content
				.iter_mut()
				.find(|child| child.id() == authored && !authored.is_empty())
				.map_or_else(|| authored.to_owned(), |child| mem::take(node_id(child)))
		} else {
			host.id(node).to_owned()
		};
		let clip_path = if let Some(clip) = step.viewport_clip {
			rect_clip(clip, step.clip)
		} else {
			step.clip
		};
		parent.push(Node::Group(Box::new(Group {
			id,
			children: content.into_vec(),
			transform: placement.local,
			abs_transform: placement.absolute,
			opacity: step.opacity,
			blend_mode: step.blend.tree_mode(),
			isolate: step.isolate,
			clip_path,
			mask: step.mask,
			filters: step.filters,
			..Group::default()
		})));
	}

	fn shape(
		&mut self,
		_host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		content: &mut Content,
		_node: NodeId,
		step: ShapeStep<Paint>,
	) {
		let stroke = step
			.stroke
			.map(|stroke| stroke.into_tree(step.placement.absolute));
		let stroke_bounds = stroke
			.as_ref()
			.map_or(step.bounds, |stroke| step.bounds.outset(stroke_pad(step.kind, &stroke.style)));
		let fill = step
			.fill
			.map(|f| Fill { paint: f.paint, opacity: f.opacity, rule: f.rule });
		let axis_raster = crate::AxisRaster::classify(&step.path, fill.as_ref(), stroke.as_ref());
		content.push(Node::Path(Box::new(PathNode {
			id: String::new(),
			axis_raster,
			visible: step.visible,
			fill,
			stroke,
			paint_order: step.order,
			rendering_mode: step.rendering,
			data: step.path,
			abs_transform: step.placement.absolute,
			bounding_box: step.bounds,
			stroke_bounding_box: stroke_bounds,
		})));
	}

	fn image(
		&mut self,
		_host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		content: &mut Content,
		_node: NodeId,
		step: ImageStep<ImageKind>,
	) {
		content.push(Node::Image(Box::new(ImageNode {
			id:             String::new(),
			visible:        step.visible,
			size:           step.size,
			rendering_mode: step.rendering,
			kind:           step.image,
			abs_transform:  step.placement.absolute,
			bounding_box:   Rect::new(0.0, 0.0, step.size.w, step.size.h),
		})));
	}

	fn solid(&mut self, color: StyleColor) -> Paint {
		Paint::Color(color.tree_color().0)
	}

	fn place_paint(&mut self, mut paint: Paint, map: Affine2) -> Option<Paint> {
		if matches!(paint, Paint::Color(_)) || map == Affine2::IDENTITY {
			return Some(paint);
		}
		if !map.is_finite() {
			return None;
		}
		match &mut paint {
			Paint::LinearGradient(value) => {
				let value = Arc::make_mut(value);
				value.base.transform = map * value.base.transform;
			},
			Paint::RadialGradient(value) => {
				let value = Arc::make_mut(value);
				value.base.transform = map * value.base.transform;
			},
			Paint::Pattern(value) => {
				let value = Arc::make_mut(value);
				value.transform = map * value.transform;
			},
			Paint::Color(_) => {},
		}
		Some(paint)
	}

	fn gradient(
		&mut self,
		host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		node: NodeId,
		step: GradientStep,
	) -> Paint {
		let base = BaseGradient {
			id:                  host.id(node).to_owned(),
			transform:           step.transform,
			spread_method:       step.spread,
			color_interpolation: step.color_interpolation,
			stops:               step
				.stops
				.into_iter()
				.map(|stop| {
					let (color, alpha) = stop.color.tree_color();
					Stop { offset: stop.offset, color, opacity: stop.opacity * alpha }
				})
				.collect(),
		};
		match step.kind {
			GradientKind::Linear(from, to) => Paint::LinearGradient(Arc::new(LinearGradient {
				base,
				x1: from.x,
				y1: from.y,
				x2: to.x,
				y2: to.y,
			})),
			GradientKind::Radial { center, radius, focus, fr } => {
				Paint::RadialGradient(Arc::new(RadialGradient {
					base,
					cx: center.x,
					cy: center.y,
					r: radius,
					fx: focus.x,
					fy: focus.y,
					fr,
				}))
			},
		}
	}

	fn pattern(
		&mut self,
		host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		node: NodeId,
		step: PatternStep,
		content: Content,
	) -> Paint {
		Paint::Pattern(Arc::new(Pattern {
			id:        host.id(node).to_owned(),
			rect:      step.rect,
			transform: step.transform,
			root:      resource_root(content, step.content),
		}))
	}

	fn clip(
		&mut self,
		host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		node: NodeId,
		step: ClipStep<Self::Clip>,
		content: Content,
	) -> Self::Clip {
		Arc::new(ClipPath {
			id:        if host.kind(node) == Element::ClipPath {
				host.id(node).to_owned()
			} else {
				String::new()
			},
			transform: step.transform,
			clip_path: step.nested,
			root:      resource_root(content, IDENTITY_PLACEMENT),
		})
	}

	fn mask(
		&mut self,
		host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		node: NodeId,
		step: MaskStep<Self::Mask>,
		content: Content,
	) -> Self::Mask {
		Arc::new(Mask {
			id:   host.id(node).to_owned(),
			rect: step.rect,
			kind: step.kind,
			mask: step.nested,
			root: resource_root(content, step.content),
		})
	}

	fn filter(
		&mut self,
		host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		filter: ResolvedFilter<NodeId, ImageKind, Content>,
	) -> Self::Filter {
		Arc::new(Filter {
			id:         filter
				.node
				.map_or_else(String::new, |node| host.id(node).to_owned()),
			rect:       filter.rect,
			primitives: filter
				.primitives
				.into_iter()
				.map(|primitive| FilterPrimitive {
					rect:                primitive.rect,
					color_interpolation: primitive.color_interpolation,
					result:              primitive.result,
					kind:                match primitive.operation {
						FilterOperation::Svg(kind) => kind,
						FilterOperation::Image { aspect, rendering, data } => FilterKind::Image {
							aspect,
							rendering_mode: rendering,
							data: match data {
								FilterImage::Image(image) => FilterImageKind::Image(image),
								FilterImage::Binding(_) => {
									unreachable!("static images are eagerly resolved")
								},
								FilterImage::Content(content) => FilterImageKind::Use(Box::new(
									resource_root(content, IDENTITY_PLACEMENT),
								)),
							},
						},
					},
				})
				.collect(),
		})
	}

	fn cached_paint(&self, key: ResourceKey<NodeId>) -> Option<(Paint, f32)> {
		self.paints.get(&key).cloned()
	}

	fn cache_paint(&mut self, key: ResourceKey<NodeId>, paint: &(Paint, f32)) {
		self.paints.insert(key, paint.clone());
	}

	fn cached_clip(&self, key: ResourceKey<NodeId>) -> Option<Self::Clip> {
		self.clips.get(&key).cloned()
	}

	fn cache_clip(&mut self, key: ResourceKey<NodeId>, clip: &Self::Clip) {
		self.clips.insert(key, Arc::clone(clip));
	}

	fn cached_mask(&self, key: ResourceKey<NodeId>) -> Option<Self::Mask> {
		self.masks.get(&key).cloned()
	}

	fn cache_mask(&mut self, key: ResourceKey<NodeId>, mask: &Self::Mask) {
		self.masks.insert(key, Arc::clone(mask));
	}

	fn cached_filter(
		&self,
		_host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		key: ResourceKey<NodeId>,
	) -> Option<(Self::Filter, Rect)> {
		self.filters.get(&key).cloned()
	}

	fn cache_filter(
		&mut self,
		_host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		key: ResourceKey<NodeId>,
		filter: &(Self::Filter, Rect),
	) {
		self.filters.insert(key, filter.clone());
	}

	fn text<'fonts>(
		&mut self,
		_host: &XmlHost<'doc, 'input, 'opt, 'hooks>,
		content: &mut Content,
		_node: NodeId,
		step: &TextStep<'_, NodeId, Paint>,
		shaping: &mut Self::Shaping<'fonts>,
	) {
		#[cfg(test)]
		if let Some(glyphs) = &mut self.glyphs {
			for run in step.runs() {
				glyphs.extend(run.glyphs().map(|glyph| {
					(run.source.node, run.face, run.span.font_size, glyph.placement.translation)
				}));
			}
		}
		if let Some(text) = step.outline(shaping) {
			content.push(Node::Text(Box::new(text)));
		}
	}
}

const IDENTITY_PLACEMENT: Placement = Placement {
	local:    Affine2::IDENTITY,
	absolute: Affine2::IDENTITY,
	world:    Affine2::IDENTITY,
};

fn resource_root(content: Content, placement: Placement) -> Group {
	let mut root = Group {
		transform: placement.local,
		abs_transform: placement.absolute,
		children: content.into_vec(),
		..Group::default()
	};
	root.recompute_bounds();
	root
}

fn node_id(node: &mut Node) -> &mut String {
	match node {
		Node::Group(node) => &mut node.id,
		Node::Path(node) => &mut node.id,
		Node::Image(node) => &mut node.id,
		Node::Text(node) => &mut node.id,
	}
}

fn rect_clip(bounds: Rect, clip_path: Option<Arc<ClipPath>>) -> Option<Arc<ClipPath>> {
	let mut path = PathBuilder::default();
	path.push_rect(bounds.x, bounds.y, bounds.w, bounds.h, 0.0, 0.0);
	let local = Node::Path(Box::new(PathNode {
		id:                  String::new(),
		visible:             true,
		fill:                Some(Fill {
			paint:   Paint::Color(Color::Rgb(Rgb8::BLACK)),
			opacity: 1.0,
			rule:    FillRule::NonZero,
		}),
		stroke:              None,
		paint_order:         Default::default(),
		rendering_mode:      Default::default(),
		data:                path.finish()?,
		axis_raster:         None,
		abs_transform:       Affine2::IDENTITY,
		bounding_box:        bounds,
		stroke_bounding_box: bounds,
	}));
	let root = resource_root(SmallVec::from_buf([local]), IDENTITY_PLACEMENT);
	Some(Arc::new(ClipPath { id: String::new(), root, clip_path, transform: Affine2::IDENTITY }))
}

fn decode_image_href(href: &str, options: &Options<'_>) -> Option<ImageKind> {
	let href = href.trim();
	if strip_scheme(href).is_none() {
		return (options.image_href_resolver.resolve_string)(href, options);
	}
	let data = DataUrl::parse(href)?;
	let bytes = data.decode().ok()?;
	(options.image_href_resolver.resolve_data)(
		&data.content_type(),
		Arc::from(bytes.as_ref()),
		options,
	)
}
