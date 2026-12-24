//! Scene traversal: turns a [`Scene`] into a canvas's instances, data records
//! and ordered list of GPU operations (`Canvas::ops`), and composites the
//! canvases of the fragments it references.
//!
//! Ordering: a layer's content passes and filter passes are appended to the
//! global op list as soon as the layer is met, so they run before any pass of
//! an ancestor. Each surface buffers its own passes as segments and emits them
//! when it is finished; backdrop work (which reads the parent's content so
//! far) is a segment of the parent, splitting its pass.

use std::{
	borrow::Cow,
	cell::RefCell,
	hash::{Hash, Hasher},
	ops::Range,
	ptr,
	rc::Rc,
	sync::{Arc, Weak},
};

use stencil_color::{PremulRgba, Rgba};
use stencil_hash::HashMap;
use stencil_math::{Affine2, Insets, Mat2, Mat3, Mat4, Size, Vec2, Vec3, Vec4};

use crate::{
	Rect,
	atlas::Lookup,
	bins,
	canvas::{Access, Canvas, FragViews, LayerLookup, Published, View, measured},
	custom::{FilterKind, MAX_FILTER_PARAMS, MAX_SPATIAL_PARAMS, PaintFill, PaintKind, PaintRecord},
	damage::{Feed, composite_params, filters_hash, hash_of, mix},
	gpu,
	gpu_types::{Comp, FParams, Globals, NONE, Prim, fmode, kind},
	limits::{MAX_TAPS, MAX_TILE_SEGMENTS},
	raster::{axis_aligned, raster_stretch, transform_scale},
	renderer::{
		BackdropAtlas, BackdropEntry, CacheEntry, DeferredRasterCache, DeferredRasterEntry, Draw,
		EffectState, Op, Pipe, SLOT, Shared, Slot, Tex,
	},
	scene::{
		BlendMode, Cmd, Dash, Filter, Fragment, FragmentId, Layer, LineStyle, Mask, Paint, Radii,
		Sampling, Scene, Shadow, ShapeSet, StrokeAlign, Tile, Vibrancy,
	},
	sense::Ticket,
	slots::{SlotId, Slots},
};

mod affine;
mod content;
mod effects;
mod fragments;
mod frame;
mod geom;
mod glass;
mod graph;
mod graph_spatial;
mod layers;
mod prims;
#[cfg(test)]
mod tests;
/// Stroke tile edge, logical px.
mod types;

pub use fragments::*;
pub use geom::*;
use glass::{GlassShape, GlassSlot};
#[cfg(test)]
pub use prims::WHOLE_RASTERS;
pub use types::*;
