//! Options and resource resolution hooks for reading and writing SVG.

use std::sync::Arc;

use stencil_color::{Rgb8, Rgba8};
use stencil_css::{Scheme, values::Ligatures};
use stencil_math::Size;

use crate::{
	Typesetter, has_svg_header,
	tree::{Codec, ImageKind, ImageRendering, RasterImage, ShapeRendering, TextRendering, Tree},
};

pub(crate) const DEFAULT_DPI: f32 = 96.0;
pub(crate) const DEFAULT_FONT_SIZE: f32 = 12.0;
pub(crate) const DEFAULT_SIZE: Size = Size::new(100.0, 100.0);

/// Controls document parsing, inherited rendering hints, and resource loading.
pub struct Options<'a> {
	/// Pixels per inch used to resolve physical units.
	pub dpi:                 f32,
	/// Font family used when no family is specified.
	pub font_family:         String,
	/// Font size used when no size is specified, in CSS pixels.
	pub font_size:           f32,
	/// Preferred languages for matching `systemLanguage`.
	pub languages:           Vec<String>,
	/// Default shape rendering hint.
	pub shape_rendering:     ShapeRendering,
	/// Default text rendering hint.
	pub text_rendering:      TextRendering,
	/// Default image rendering hint.
	pub image_rendering:     ImageRendering,
	/// Initial viewport for automatic or relative root dimensions without a
	/// viewBox, also used if a dimensionless SVG has no measurable bounds.
	pub default_size:        Size,
	/// Color scheme supplied by the host for CSS colors and media queries.
	pub color_scheme:        Scheme,
	/// Additional CSS rules applied when parsing the document.
	pub style_sheet:         Option<String>,
	/// Inherited environment custom properties used unless the document sets
	/// them.
	pub properties:          Vec<(String, String)>,
	/// Supplies shaped glyphs, metrics, and outlines; `None` omits text.
	pub typesetter:          Option<Arc<dyn Typesetter>>,
	/// Supplies metadata and pixels for raster images; `None` skips them by
	/// default.
	pub codec:               Option<Arc<dyn Codec>>,
	/// Hooks for resolving embedded and external image references.
	pub image_href_resolver: ImageHrefResolver<'a>,
	/// What `currentColor` is where the document sets no `color`; `None`
	/// leaves it to the drawing host ([`crate::Color::Current`]). stencil-text
	/// fixes it to black for OpenType SVG glyphs, which draw the same
	/// wherever they are placed.
	pub current_color:       Option<Rgb8>,
}

impl Default for Options<'_> {
	fn default() -> Self {
		Self {
			dpi:                 DEFAULT_DPI,
			font_family:         "Times New Roman".into(),
			font_size:           DEFAULT_FONT_SIZE,
			languages:           vec!["en".into()],
			shape_rendering:     ShapeRendering::GeometricPrecision,
			text_rendering:      TextRendering::OptimizeLegibility,
			image_rendering:     ImageRendering::OptimizeQuality,
			default_size:        DEFAULT_SIZE,
			color_scheme:        Scheme::Light,
			style_sheet:         None,
			properties:          Vec::new(),
			typesetter:          None,
			codec:               None,
			image_href_resolver: ImageHrefResolver::default(),
			current_color:       None,
		}
	}
}

/// One explicit OpenType axis coordinate: the axis tag and its value.
pub type Variation = ([u8; 4], f32);

/// A resolved font request, before selection of a concrete face.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Font {
	/// Requested families in preference order.
	pub families:               Vec<FontFamily>,
	/// Requested face style.
	pub style:                  FontStyle,
	/// Authored oblique angle in degrees (bare `oblique` uses 14 degrees).
	pub oblique_angle:          Option<f32>,
	/// Optional ligature and contextual alternate settings for this run.
	pub ligatures:              Ligatures,
	/// Use tabular rather than proportional figures.
	pub tabular_nums:           bool,
	/// Pair kerning for this run.
	pub kerning:                FontKerning,
	/// Default emoji glyph presentation.
	pub emoji:                  FontEmoji,
	/// Requested face width.
	pub stretch:                FontStretch,
	/// Requested face weight.
	pub weight:                 FontWeight,
	/// Authored width in percent, when specified as a number rather than a
	/// class.
	pub stretch_percent:        Option<f32>,
	/// Explicit OpenType axis coordinates, in cascade order.
	pub variations:             Option<Arc<[Variation]>>,
	/// Use the face's default optical size instead of its size in user units.
	pub disable_optical_sizing: bool,
}

/// A named or generic CSS font family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontFamily {
	/// The generic serif family.
	Serif,
	/// The generic sans-serif family.
	SansSerif,
	/// The generic cursive family.
	Cursive,
	/// The generic fantasy family.
	Fantasy,
	/// The generic monospace family.
	Monospace,
	/// A literal family name.
	Named(String),
}

/// The requested face style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontStyle {
	/// An upright face.
	#[default]
	Normal,
	/// An italic face.
	Italic,
	/// An oblique face.
	Oblique,
}

/// The requested pair kerning mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontKerning {
	/// Use the shaper's default kerning.
	#[default]
	Auto,
	/// Enable kerning.
	Normal,
	/// Disable pair kerning.
	None,
}

/// Preferred emoji glyph presentation in the absence of a selector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontEmoji {
	/// The character's Unicode default.
	#[default]
	Normal,
	/// Prefer a monochrome outline.
	Text,
	/// Prefer a color glyph.
	Emoji,
	/// Explicitly request the Unicode default.
	Unicode,
}

/// The requested face width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontStretch {
	/// The narrowest width class.
	UltraCondensed,
	/// A width wider than ultra-condensed.
	ExtraCondensed,
	/// A condensed width.
	Condensed,
	/// A slightly condensed width.
	SemiCondensed,
	/// The standard width.
	#[default]
	Normal,
	/// A slightly expanded width.
	SemiExpanded,
	/// An expanded width.
	Expanded,
	/// A width narrower than ultra-expanded.
	ExtraExpanded,
	/// The widest width class.
	UltraExpanded,
}

/// A numeric CSS face weight (400 is normal, 700 is bold).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontWeight(
	/// Numeric face weight.
	pub u16,
);

impl Default for FontWeight {
	fn default() -> Self {
		Self(400)
	}
}

/// Resolves an embedded image from the MIME type and decoded data of a data
/// URL. The type includes any parameters, defaulting to `text/plain` if
/// omitted.
pub type ImageHrefDataResolverFn<'a> =
	Box<dyn Fn(&str, Arc<[u8]>, &Options<'_>) -> Option<ImageKind> + Send + Sync + 'a>;

/// Resolves an image reference that is not a data URL.
pub type ImageHrefStringResolverFn<'a> =
	Box<dyn Fn(&str, &Options<'_>) -> Option<ImageKind> + Send + Sync + 'a>;

/// Hooks for resolving the `href` of an SVG image.
pub struct ImageHrefResolver<'a> {
	/// Resolves a data URL after its payload has been decoded.
	pub resolve_data:   ImageHrefDataResolverFn<'a>,
	/// Resolves other references. The default does not access files or networks.
	pub resolve_string: ImageHrefStringResolverFn<'a>,
}

impl Default for ImageHrefResolver<'_> {
	fn default() -> Self {
		Self {
			resolve_data:   Box::new(|mime, bytes, options| {
				use stencil_filetype::FileType;
				let kind = FileType::from_mime(mime);
				let load_svg = || {
					Tree::from_data(&bytes, options)
						.ok()
						.map(|tree| ImageKind::Svg(Box::new(tree)))
				};
				if kind == Some(FileType::Svg) {
					return load_svg();
				}
				if has_svg_header(&bytes)
					&& !matches!(
						kind,
						Some(
							FileType::Png
								| FileType::Jpeg
								| FileType::Gif
								| FileType::Webp
								| FileType::Bmp
						)
					)
					&& let Some(svg) = load_svg()
				{
					return Some(svg);
				}
				// The host codec identifies raster formats from the original bytes.
				RasterImage::from_encoded(bytes, options.codec.as_ref()?)
					.map(|image| ImageKind::Raster(Arc::new(image)))
			}),
			resolve_string: Box::new(|_, _| None),
		}
	}
}

/// Controls the formatting and colors of serialized SVG.
#[derive(Clone, Debug)]
pub struct WriteOptions {
	/// Optional prefix added to emitted IDs and their references.
	pub id_prefix:             Option<String>,
	/// Replaces inherited `currentColor` when exporting for a specific host.
	pub current_color:         Option<Rgb8>,
	/// Emits a root backdrop rectangle covering the document's viewBox behind
	/// all content.
	pub background:            Option<Rgba8>,
	/// Number of fractional digits for coordinates.
	pub coordinates_precision: u8,
	/// Number of fractional digits for transforms.
	pub transforms_precision:  u8,
	/// Indentation of nested elements.
	pub indent:                Indent,
	/// Indentation of multi-line attributes, or inline attributes if `None`.
	pub attributes_indent:     Indent,
}

impl Default for WriteOptions {
	fn default() -> Self {
		Self {
			id_prefix:             None,
			current_color:         None,
			background:            None,
			coordinates_precision: 8,
			transforms_precision:  8,
			indent:                Indent::Spaces(4),
			attributes_indent:     Indent::None,
		}
	}
}

/// Whitespace used for each level of indentation in the serializer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indent {
	/// No indentation.
	None,
	/// A given number of spaces per level.
	Spaces(u8),
	/// One tab per level.
	Tabs,
}
