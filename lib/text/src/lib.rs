//! Text stack: font matching and fallback, glyph rasterization,
//! HarfBuzz-compatible shaping, line breaking and paragraph layout.
//!
//! The pipeline mirrors Chrome on macOS: CSS font matching over registered
//! `@font-face` families, system families and the platform's cascade list;
//! shaping with harfrust on the same font bytes and variation coordinates;
//! UAX #14 line breaking with CSS `white-space` handling; and Blink line-box
//! metrics.
//!
//! Platform font access sits behind one backend. On macOS it is CoreText:
//! system families, cascade fallback, advances and glyph rasterization with
//! the setup of Skia's `SkScalerContext_Mac` for each
//! `-webkit-font-smoothing` ([`GlyphMask`]). On Windows it is DirectWrite:
//! installed families from the system font collection (by family, GDI
//! family or PostScript name), DirectWrite's system fallback asked like
//! Blink asks it, and glyph rasterization with the setup of Skia's
//! `SkScalerContext_DW`, with light vertical hinting for small TrueType text
//! without native hints, plus `ClearType` variants for the renderer to draw
//! over opaque backgrounds while the system smooths text with `ClearType`
//! (`GlyphKey::subpixel`). Both use Chrome's mask gamma (the `ClearType`
//! Text Tuner's when the user ran it). Elsewhere (and on macOS or Windows with
//! the `portable` feature) it is pure Rust: installed families come from the
//! platform's font directories (fontconfig's and the XDG ones on Linux, the
//! system and per-user font folders on Windows, `/system/fonts` and
//! `/product/fonts` on Android, plus `FontSystem::add_font_dir` and the
//! process's `register_font_folder`, an app's own fonts folder), fallback
//! walks the cascade-only faces of `FontSystem::add_fallback_data` and then
//! the installed ones (per-script preferred families, then codepoint
//! coverage), and glyphs are skrifa outlines filled by tiny-skia. As in
//! Chrome, no backend's cascade walks the `@font-face` families: they draw
//! only runs whose family list names them. Off macOS,
//! generic families resolve through [`FontSystem::alias`], advances come from
//! skrifa, glyphs are always antialiased (like Chrome off macOS), and color
//! glyphs (COLR, CBDT and sbix bitmaps, SVG documents) paint in RGBA from
//! the font bytes.
//!
//! Each grapheme cluster takes its face by its UTS #51 presentation (VS16
//! and emoji-presentation characters prefer color faces, VS15 and
//! text-default characters outline ones). When the host sets an emoji face
//! ([`FontSystem::set_emoji_face`]), emoji it covers take that face before
//! any CSS family or platform fallback.
//!
//! A private-use character (an icon font's glyph) that no family of its
//! style maps draws from the face the app registered for them
//! ([`FontSystem::add_private_use_fallback`]) on either backend, ahead of
//! the platform's cascade: private-use codepoints mean nothing across
//! fonts, so whatever installed font the cascade finds draws unrelated
//! glyphs. With none registered the cascade answers them too.
//!
//! Trace-level spans cover paragraph layout and shaping runs;
//! font registration, loading and discovery use debug-level spans.
//! Font matching diagnostics use the existing caches, never glyph-level
//! events. Raster timing belongs to the renderer's glyph batch.
//!
//! Bidirectional text follows UAX #9 ([`Direction`] gives the paragraph's
//! base direction): right-to-left runs shape right to left, lines reorder
//! visually, and hit testing, carets and selections map between logical
//! offsets and visual positions ([`Paragraph::visual_step`] moves a caret
//! visually). A left-to-right paragraph without right-to-left characters
//! takes the plain left-to-right path.

mod backend;
mod bidi;
mod breaks;
mod fonts;
#[cfg(feature = "gfx")]
mod gfx;
mod i18n;
mod layout;
mod outline;
mod raster;
mod registrations;
mod shape;
mod spaces;

#[cfg(coretext)]
pub use backend::prefetch_families;
#[cfg(all(target_os = "macos", coretext))]
pub use backend::prefetch_rasterization;
#[cfg(any(coretext, portable))]
pub use backend::register_font_folder;
pub use bidi::Direction;
#[cfg(portable)]
pub use fonts::MissingHook;
pub use fonts::{
	EmojiVariant, Error, Face, FaceData, FaceId, Family, FamilyInfo, FontMetrics, FontSystem,
	Kerning, LineHeight, TextStyle, TextTransform, family_key,
};
pub use layout::{
	Align, BoxAlign, DominantBaseline, EllipsisAt, Exclusions, Fit, FitLines, FitMode, GlyphRun,
	Glyphs, InlineItem, Line, OverEdge, OverflowWrap, Paragraph, ParagraphStyle, PlacedBox,
	PlacedGlyph, RunGlyphs, Shaped, SpanStyle, TextBoxTrim, TextOrientation, UnderEdge, WhiteSpace,
	Wrap, WritingMode, layout, layout_around, layout_shaped, relayout_shaped, shape,
};
#[cfg(dwrite)]
pub use raster::Stripes;
pub use raster::{FontSmoothing, GlyphBitmap, GlyphKey, GlyphMask, TextSnap, VectorColorBounds};
pub use registrations::FontRegistrations;

/// No-op on macOS's pure-Rust backend, which needs no CoreText
/// initialization before rasterizing glyphs.
#[cfg(all(target_os = "macos", not(coretext)))]
pub const fn prefetch_rasterization(_data: &'static [u8]) {}
