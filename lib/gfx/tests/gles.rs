//! Every pipeline's shaders translate to GLSL as stencil-gfx's OpenGL
//! backend compiles them (`gpu::gl::translate`, included here): GLSL ES 3.10
//! and 3.20 and desktop GLSL 4.30 (EGL on Linux and Android without a Vulkan
//! driver; GL 4.3 and ES 3.1 are the first with the storage buffers the
//! renderer reads), with the binding points of a layout. GLSL pairs each
//! texture with one sampler and ES has no `noperspective`, so WGSL valid on
//! Metal, Direct3D and Vulkan can still fail pipeline creation there.

use naga::front::wgsl;

/// The backend's WGSL to GLSL translation and the translations of a module.
#[path = "support/glsl.rs"]
mod glsl;

use glsl::translate_all;

use crate::limits;

const SHAPES: &str = concat!(
	include_str!("../src/shaders/shape_math.wgsl"),
	"\n",
	include_str!("../src/shaders/shape_data.wgsl"),
	"\n",
);
const COMMON: &str = include_str!("../src/shaders/common.wgsl");
const COMPOSITE: &str = concat!(
	include_str!("../src/shaders/blend.wgsl"),
	"\n",
	include_str!("../src/shaders/composite.wgsl"),
);
/// What ends a module built on common.wgsl, as the renderer picks it for a
/// device: `path_row` reading the path store's binding too, or (where
/// fragment shaders read only three storage buffers) the frame's data alone.
const PATH_ROWS: [(&str, &str); 2] = [
	("stored paths", include_str!("../src/shaders/path_stored.wgsl")),
	("inline paths", include_str!("../src/shaders/path_inline.wgsl")),
];
/// The primitive shader with its built-in paints, as the renderer builds it.
const PRIM: &str = concat!(
	include_str!("../src/shaders/prim.wgsl"),
	"\n",
	include_str!("../src/shaders/prim_paint.wgsl"),
);
/// The built-in filter shader, as the renderer builds it.
const FILTER: &str = concat!(
	include_str!("../src/shaders/filter_common.wgsl"),
	"\n",
	include_str!("../src/shaders/filter.wgsl"),
);

const SPATIAL: &str = concat!(
	include_str!("../src/shaders/filter_common.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_spatial.wgsl"),
);
const GRAPH: &str = concat!(
	include_str!("../src/shaders/filter_common.wgsl"),
	"\n",
	include_str!("../src/shaders/blend.wgsl"),
	"\n",
	include_str!("../src/shaders/turbulence_common.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_graph.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_graph_spatial.wgsl"),
);
const TURBULENCE: &str = concat!(
	include_str!("../src/shaders/turbulence.wgsl"),
	"\n",
	include_str!("../src/shaders/turbulence_common.wgsl"),
);
const CUSTOM: &str = include_str!("../src/shaders/filter_custom.wgsl");

/// The fragment stages `renderer.rs` specializes (its `pathless` pipelines)
/// read both overrides they are given: Safari before WebKit 315653@main
/// (iPadOS 26) fails a pipeline handed a constant its stage doesn't use
/// ("Fragment library could not be created"), a black web client.
#[test]
fn specialized_fragment_stages_read_both_overrides() {
	let caps = limits::wgsl();
	let modules = [
		(
			"prim",
			format!("{caps}{SHAPES}{COMMON}\n{PRIM}"),
			&[
				"fs_prim",
				"fs_text",
				"fs_text_lcd_darken",
				"fs_text_lcd_ink",
				"fs_rect",
				"fs_fill",
				"fs_shadow",
				"fs_shadow_sharp",
				"fs_painted_fill",
				"fs_solid_path",
				"fs_painted_path",
			][..],
		),
		("composite", format!("{caps}{SHAPES}{COMMON}\n{COMPOSITE}"), &["fs_comp_flat"][..]),
	];
	for (name, src, fragments) in &modules {
		for (rows_name, rows) in PATH_ROWS {
			let name = format!("{name}, {rows_name}");
			let src = format!("{}\n{rows}", src.replace("SAMPLING", "center"));
			let module =
				wgsl::parse_str(&src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&src)));
			for fs in *fragments {
				let mut single = module.clone();
				single
					.entry_points
					.retain(|ep| ep.stage == naga::ShaderStage::Fragment && ep.name == *fs);
				assert_eq!(single.entry_points.len(), 1, "{name} has no fragment stage {fs}");
				naga::compact::compact(&mut single, naga::compact::KeepUnused::No);
				let read: Vec<&str> = single
					.overrides
					.iter()
					.filter_map(|(_, o)| o.name.as_deref())
					.collect();
				for constant in ["RETAINED_PATHS", "SHAPE_CLIPS"] {
					assert!(
						read.contains(&constant),
						"{name} {fs} doesn't read {constant} (reads {read:?})"
					);
				}
			}
		}
	}
}

/// The storage buffers the entry points of `stage` in `module` (named
/// `name`) read, each by its `(group, binding)`.
fn storage_read(
	name: &str,
	module: &naga::Module,
	stage: naga::ShaderStage,
) -> std::collections::BTreeSet<(u32, u32)> {
	use naga::valid::{Capabilities, ValidationFlags, Validator};

	let info = Validator::new(ValidationFlags::all(), Capabilities::default())
		.validate(module)
		.unwrap_or_else(|e| panic!("{name}: {e:?}"));
	let mut read = std::collections::BTreeSet::new();
	for (index, point) in module.entry_points.iter().enumerate() {
		if point.stage != stage {
			continue;
		}
		let uses = info.get_entry_point(index);
		for (handle, var) in module.global_variables.iter() {
			if matches!(var.space, naga::AddressSpace::Storage { .. }) && !uses[handle].is_empty() {
				read.extend(var.binding.as_ref().map(|at| (at.group, at.binding)));
			}
		}
	}
	read
}

/// The main modules read the storage buffers their layout binds on either
/// kind of device: the three per-frame arrays in both stages and, only
/// when built with the path store's `path_row`, the store's rows in
/// fragment stages. A module reading those without their binding fails
/// every pipeline of a device whose fragment shaders read three storage
/// buffers (some OpenGL ES 3.1 phones).
#[test]
fn only_modules_built_with_the_path_store_read_its_binding() {
	let caps = limits::wgsl();
	let frame = [(0, 1), (0, 2), (0, 3)];
	let store = (0, 7);
	for (stored, (rows_name, rows)) in [true, false].into_iter().zip(PATH_ROWS) {
		let modules = [
			("prim", format!("{caps}{SHAPES}{COMMON}\n{PRIM}\n{rows}")),
			("composite", format!("{caps}{SHAPES}{COMMON}\n{COMPOSITE}\n{rows}")),
		];
		for (name, src) in &modules {
			let name = format!("{name}, {rows_name}");
			let src = src.replace("SAMPLING", "center");
			let module =
				wgsl::parse_str(&src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&src)));
			let vertex = storage_read(&name, &module, naga::ShaderStage::Vertex);
			let fragment = storage_read(&name, &module, naga::ShaderStage::Fragment);
			assert!(
				vertex.iter().all(|at| frame.contains(at)),
				"{name}: vertex stages read {vertex:?}"
			);
			assert_eq!(fragment.contains(&store), stored, "{name}: fragment stages read {fragment:?}");
			assert!(
				fragment.iter().all(|at| *at == store || frame.contains(at)),
				"{name}: fragment stages read {fragment:?}"
			);
		}
	}
}

#[test]
fn every_entry_point_translates_to_glsl() {
	let caps = limits::wgsl();
	let mut modules = Vec::new();
	for (rows_name, rows) in PATH_ROWS {
		modules
			.push((format!("prim, {rows_name}"), format!("{caps}{SHAPES}{COMMON}\n{PRIM}\n{rows}")));
		modules.push((
			format!("composite, {rows_name}"),
			format!("{caps}{SHAPES}{COMMON}\n{COMPOSITE}\n{rows}"),
		));
	}
	modules.extend([
		("filter".to_owned(), format!("{caps}{FILTER}")),
		("filter graph".to_owned(), format!("{caps}{GRAPH}")),
		(
			"custom filter".to_owned(),
			format!(
				"{caps}{}\n{}\n{CUSTOM}",
				include_str!("../src/shaders/filter_common.wgsl"),
				"fn filter_main(q: vec2i, pos: vec4f) -> vec4f { return textureLoad(src, q, 0); }",
			),
		),
		("turbulence".to_owned(), format!("{caps}{TURBULENCE}")),
	]);
	for (name, body) in [
		("glass filter", include_str!("../src/shaders/glass.wgsl")),
		("ripple filter", include_str!("../../effects/src/gpu/ripple.wgsl")),
		("blur filter", include_str!("../../effects/src/gpu/blur.wgsl")),
		("warp filter", include_str!("../../effects/src/gpu/warp.wgsl")),
		("dissolve filter", include_str!("../../effects/src/gpu/dissolve.wgsl")),
	] {
		modules.push((name.to_owned(), format!("{caps}{SHAPES}{SPATIAL}\n{body}\n{CUSTOM}")));
	}
	let mut failures = Vec::new();
	for (name, src) in &modules {
		// Both interpolations the renderer substitutes: single-sample and MSAA.
		for sampling in ["center", "sample"] {
			let src = src.replace("SAMPLING", sampling);
			let module =
				wgsl::parse_str(&src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&src)));
			failures.extend(translate_all(name, sampling == "sample", &module));
		}
	}
	assert!(failures.is_empty(), "{failures:#?}");
}
