//! The device as the threads that create, write and submit see it: each
//! call is a message to the device's thread, answered only where the
//! contract returns what the GL makes (pipelines, readback, waits).

use std::{
	path::Path,
	sync::{Arc, atomic::Ordering},
};

use naga::{ShaderStage, back::glsl::BindingMap};
use parking_lot::Mutex;
use stencil_hash::HashMap;

use super::{
	Gl,
	commands::GlCommands,
	conv::{self, Kind, Texels},
	platform::{Display, Window},
	program,
	resources::{
		BindingsInner, Bound, BufferInner, GlBindings, GlBuffer, GlLayout, GlPipeline, GlSampler,
		GlShader, GlStopwatch, GlStream, GlTexture, GroupSlots, LayoutInner, Name, PipelineInner,
		Program, SamplerInner, ShaderInner, Slot, TextureInner, Tx,
	},
	surface::{GlDrawable, GlSurface, SurfaceState},
	translate::{self, CLASSES, Class, Dialect, Slots, Stage},
	watch::Watch,
	worker::{Fill, Job, Msg, SamplerState, Shared, Timer, VertexSlot},
};
use crate::gpu::{
	backend::Device,
	cache,
	kept::SourceId,
	shader::Wgsl,
	types::{
		Bind, BufferDesc, BufferUses, Caps, EntryKind, Error, LayoutDesc, MAX_GROUPS, PipelineDesc,
		SamplerDesc, Source, SurfaceTarget, TextureDesc, TextureWrite,
	},
};

/// An open OpenGL device: the sender of its thread's work.
#[derive(Debug)]
pub struct GlDevice {
	pub(super) tx:          Tx,
	pub(super) shared:      Arc<Shared>,
	pub(super) display:     Arc<Display>,
	/// The device's thread, joined as the device goes.
	pub(super) thread:      Option<std::thread::JoinHandle<()>>,
	/// llvmpipe pays for linking even the shaders a frame never uses.
	pub(super) defer_links: bool,
}

impl Drop for GlDevice {
	fn drop(&mut self) {
		let _ = self.tx.send(Msg::Quit);
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::error!("the OpenGL device's thread panicked");
		}
	}
}

/// Texture units a program samples, each with the sampler point it is
/// read through.
type Units = Vec<(u8, Option<u8>)>;

/// The error of a call the device's thread no longer takes.
pub(super) fn gone() -> Error {
	Error::Gpu(stencil_i18n::tr!("error.the_opengl_device_is_gone").into_owned())
}

/// A debug label: only debug builds pass one on.
fn label(label: &str) -> Option<String> {
	cfg!(debug_assertions).then(|| label.to_owned())
}

/// The class of binding point an entry takes.
const fn class(kind: EntryKind) -> Class {
	match kind {
		EntryKind::Uniform { .. } => Class::Uniform,
		EntryKind::Storage => Class::Storage,
		EntryKind::Texture { .. } => Class::Texture,
		EntryKind::Sampler => Class::Sampler,
	}
}

impl GlDevice {
	fn build_pipeline(
		&self,
		desc: &PipelineDesc<'_, Gl>,
		defer_link: bool,
	) -> Result<GlPipeline, Error> {
		let layout = &desc.layout.0;
		let (job, pairs) = self.translate(desc)?;
		let program = if defer_link {
			Program::OnBind { job: Mutex::new(Some(Box::new(job))), result: Default::default() }
		} else {
			Program::Ready(self.ask(|reply| Msg::Pipeline(Box::new(job), reply))??)
		};
		let mut bases = [[0; CLASSES]; MAX_GROUPS];
		for (base, group) in bases.iter_mut().zip(&layout.groups) {
			*base = group.base;
		}
		Ok(GlPipeline(Arc::new(PipelineInner {
			program,
			first_value: std::sync::atomic::AtomicU32::new(0),
			topology: conv::topology(desc.topology),
			cull: conv::cull(desc.cull),
			blend: desc.blend,
			depth: desc.depth,
			coverage: desc.alpha_to_coverage,
			bases,
			pairs,
			slots: desc
				.buffers
				.iter()
				.map(|buffer| Slot { stride: buffer.stride, step: buffer.step })
				.collect(),
			tx: self.tx.clone(),
		})))
	}

	/// Hands `msg` to the device's thread.
	fn send(&self, msg: Msg) -> Result<(), Error> {
		self.tx.send(msg).map_err(|_| gone())
	}

	/// Sends `msg` made with a reply sender, then waits for the reply.
	fn ask<T>(&self, msg: impl FnOnce(flume::Sender<T>) -> Msg) -> Result<T, Error> {
		let (reply, answer) = flume::bounded(1);
		self.send(msg(reply))?;
		answer.recv().map_err(|_| gone())
	}

	/// GLSL of both stages of `desc`, and the texture units the program
	/// samples with the sampler point each is read through.
	fn translate(&self, desc: &PipelineDesc<'_, Gl>) -> Result<(Job, Units), Error> {
		let layout = &desc.layout.0;
		let dialect = self.shared.features.dialect;
		let dir = cache::dir();
		let vertex = translate_stage(
			&desc.shader.0,
			desc.label,
			ShaderStage::Vertex,
			desc.vertex,
			&[],
			dialect,
			&layout.bindings,
			dir,
		)?;
		let fragment = translate_stage(
			&desc.shader.0,
			desc.label,
			ShaderStage::Fragment,
			desc.fragment,
			desc.constants,
			dialect,
			&layout.bindings,
			dir,
		)?;
		let slots = desc
			.buffers
			.iter()
			.map(|buffer| VertexSlot {
				slot:       Slot { stride: buffer.stride, step: buffer.step },
				attributes: buffer.attributes.to_vec(),
			})
			.collect();
		let units = units(&layout.bindings, vertex.pairs.iter().chain(&fragment.pairs).copied());
		let job = Job { label: desc.label.to_owned(), vertex, fragment, slots };
		Ok((job, units))
	}
}

/// Translates one stage of `shader`, consulting its in-memory cache and the
/// shared on-disk translation cache (`dir`) before running naga's GLSL writer.
///
/// The disk cache is used independently of whether the driver supports program
/// binaries. Only valid translations are cached, so invalid entry points or
/// override constants still miss and return the exact `Wgsl::stage` error.
fn translate_stage(
	shader: &ShaderInner,
	pipeline_label: &str,
	stage: ShaderStage,
	entry: &str,
	constants: &[(&str, f64)],
	dialect: Dialect,
	bindings: &BindingMap,
	dir: Option<&Path>,
) -> Result<Arc<Stage>, Error> {
	let key = program::translation_key(shader.source, stage, entry, constants, dialect, bindings);
	let cached = shader.stages.lock().get(&key).cloned();
	if let Some(cached) = cached {
		tracing::debug!(pipeline = %pipeline_label, ?stage, entry, outcome = "mem", "gl translate");
		return Ok(cached);
	}
	if let Some(cached) = dir.and_then(|dir| program::load_stage(key, dir)) {
		let cached = Arc::new(cached);
		let cached = Arc::clone(shader.stages.lock().entry(key).or_insert(cached));
		tracing::debug!(pipeline = %pipeline_label, ?stage, entry, outcome = "disk", "gl translate");
		return Ok(cached);
	}
	let (module, info) = shader.wgsl.stage(stage, entry, constants)?;
	let translated =
		translate::translate(&module, &info, stage, entry, dialect, bindings).map_err(|e| {
			Error::Gpu(stencil_i18n::tr!(
				"error.pipeline_2",
				pipeline_label = pipeline_label.to_string(),
				e = e
			))
		})?;
	let translated = Arc::new(translated);
	if let Some(dir) = dir {
		program::store_stage(key, dir, Arc::clone(&translated));
	}
	let cached = Arc::clone(shader.stages.lock().entry(key).or_insert(translated));
	tracing::debug!(
		pipeline = %pipeline_label,
		?stage,
		entry,
		outcome = if dir.is_some() { "miss" } else { "off" },
		"gl translate"
	);
	Ok(cached)
}

/// Texture units a program reads and the sampler point each is sampled
/// through, from both stages' pairs of `@group @binding`s.
fn units(
	bindings: &naga::back::glsl::BindingMap,
	pairs: impl IntoIterator<Item = (naga::ResourceBinding, Option<naga::ResourceBinding>)>,
) -> Units {
	let mut units = Units::new();
	for (texture, sampler) in pairs {
		let Some(&unit) = bindings.get(&texture) else {
			continue;
		};
		let sampler = sampler.and_then(|sampler| bindings.get(&sampler).copied());
		match units.iter_mut().find(|(known, _)| *known == unit) {
			Some((_, known)) => *known = known.or(sampler),
			None => units.push((unit, sampler)),
		}
	}
	units
}

impl Device<Gl> for GlDevice {
	const PREFETCHES: bool = true;

	fn caps(&self) -> Caps {
		self.shared.caps
	}

	fn texture(&self, desc: &TextureDesc<'_>) -> Result<GlTexture, Error> {
		let inner = Arc::new(TextureInner {
			name:    Name::default(),
			kind:    Kind::of(desc),
			format:  desc.format,
			size:    desc.size,
			layers:  desc.layers.unwrap_or(1),
			mips:    desc.mips,
			samples: desc.samples,
			tx:      self.tx.clone(),
		});
		self.send(Msg::Texture(Arc::clone(&inner), label(desc.label)))?;
		Ok(GlTexture(inner))
	}

	fn sampler(&self, desc: &SamplerDesc<'_>) -> Result<GlSampler, Error> {
		let inner = Arc::new(SamplerInner { name: Name::default(), tx: self.tx.clone() });
		let state = SamplerState {
			address:    desc.address,
			filter:     desc.filter,
			mips:       desc.mips,
			anisotropy: desc.anisotropy,
		};
		self.send(Msg::Sampler(Arc::clone(&inner), state, label(desc.label)))?;
		Ok(GlSampler(inner))
	}

	fn buffer(&self, desc: &BufferDesc<'_>, contents: Option<&[u8]>) -> Result<GlBuffer, Error> {
		let inner =
			Arc::new(BufferInner { name: Name::default(), size: desc.size, tx: self.tx.clone() });
		let fill = contents.map_or(Fill::Zeros, |bytes| Fill::Bytes(bytes.to_vec()));
		self.send(Msg::Buffer(Arc::clone(&inner), fill, label(desc.label)))?;
		Ok(GlBuffer(inner))
	}

	fn stream(&self, label_: &str, size: u64, _: BufferUses) -> Result<GlStream, Error> {
		let buffer = Arc::new(BufferInner { name: Name::default(), size, tx: self.tx.clone() });
		self.send(Msg::Buffer(Arc::clone(&buffer), Fill::Stream, label(label_)))?;
		Ok(GlStream { buffer, spares: Arc::default() })
	}

	fn shader(&self, label: &str, wgsl: &str) -> Result<GlShader, Error> {
		let parsed = Wgsl::parse(label, wgsl)?;
		Ok(GlShader(Arc::new(ShaderInner {
			wgsl:   parsed,
			source: SourceId::of(wgsl),
			stages: Mutex::new(HashMap::default()),
		})))
	}

	fn layout(&self, desc: &LayoutDesc<'_>) -> Result<GlLayout, Error> {
		let mut slots = Slots::default();
		let groups = desc
			.groups
			.iter()
			.enumerate()
			.map(|(group, entries)| {
				let base = slots.base();
				for entry in *entries {
					slots.add(group as u32, entry.binding, class(entry.kind));
				}
				GroupSlots { entries: entries.to_vec(), base }
			})
			.collect();
		Ok(GlLayout(Arc::new(LayoutInner { groups, bindings: slots.into_map() })))
	}

	/// Translates `desc` here and asks the device's thread to start its
	/// program, waiting for nothing: the thread issues every compile and
	/// link of a batch before its first pipeline request waits for one. The
	/// request translates again from the shader's stages it cached here.
	fn prefetch_pipeline(&self, desc: &PipelineDesc<'_, Gl>) {
		if self.defer_links {
			return;
		}
		// A translation error comes again from the pipeline's request.
		if let Ok((job, _)) = self.translate(desc) {
			let _ = self.send(Msg::Prefetch(Box::new(job)));
		}
	}

	/// Translate and validate eagerly. On hardware, finish the native link
	/// started by prefetch; on llvmpipe hand the job to the first bind.
	fn pipeline(&self, desc: &PipelineDesc<'_, Gl>) -> Result<GlPipeline, Error> {
		self.build_pipeline(desc, self.defer_links)
	}

	fn effect_pipeline(&self, desc: &PipelineDesc<'_, Gl>) -> Result<GlPipeline, Error> {
		self.build_pipeline(desc, false)
	}

	fn bindings(
		&self,
		layout: &GlLayout,
		group: u32,
		binds: &[Bind<'_, Gl>],
	) -> Result<GlBindings, Error> {
		let group = layout.0.groups.get(group as usize).ok_or_else(|| {
			Error::Gpu(stencil_i18n::tr!("error.the_layout_has_no_group", group = group.to_string()))
		})?;
		let mut counts = [0u8; CLASSES];
		let entries = group
			.entries
			.iter()
			.zip(binds)
			.map(|(entry, bind)| {
				let class = class(entry.kind);
				let index = counts[class.index()];
				counts[class.index()] += 1;
				let bound = match (entry.kind, bind) {
					(EntryKind::Uniform { dynamic, .. }, Bind::Buffer { source, offset, size }) => {
						Bound::Uniform {
							buffer: source_buffer(source),
							offset: *offset,
							size: *size,
							dynamic,
						}
					},
					(_, Bind::Buffer { source, offset, size }) => {
						Bound::Storage { buffer: source_buffer(source), offset: *offset, size: *size }
					},
					(_, Bind::Texture(texture)) => Bound::Texture(Arc::clone(&texture.0)),
					(_, Bind::Sampler(sampler)) => Bound::Sampler(Arc::clone(&sampler.0)),
				};
				(class, index, bound)
			})
			.collect();
		Ok(GlBindings(Arc::new(BindingsInner { entries })))
	}

	fn write_texture(
		&self,
		texture: &GlTexture,
		to: &TextureWrite,
		texels: &[u8],
	) -> Result<(), Error> {
		let inner = &texture.0;
		let format = Texels::of(inner.format, self.shared.features.dialect.es);
		// One pass: packs rows and (on OpenGL ES BGRA) swaps red and blue.
		let row = to.size[0] as usize * inner.format.texel_bytes() as usize;
		let tight =
			conv::pack_texels(texels, row, to.size[1] as usize, to.stride as usize, format.swap);
		self.send(Msg::WriteTexture(Arc::clone(inner), *to, tight))
	}

	fn write_buffer(&self, buffer: &GlBuffer, offset: u64, bytes: &[u8]) -> Result<(), Error> {
		self.send(Msg::WriteBuffer(Arc::clone(&buffer.0), offset, bytes.to_vec()))
	}

	fn commands(&self) -> Result<GlCommands, Error> {
		Ok(GlCommands::default())
	}

	fn submit(
		&self,
		commands: impl IntoIterator<Item = GlCommands>,
		present: Option<GlDrawable>,
	) -> Result<(), Error> {
		let commands: Vec<GlCommands> = commands.into_iter().collect();
		for (watch, lap) in commands.iter().flat_map(|c| &c.stamps) {
			watch.submitted(*lap);
		}
		self.send(Msg::Submit(commands, present))
	}

	fn read_texture(&self, texture: &GlTexture, rect: [u32; 4]) -> Result<Vec<u8>, Error> {
		self.ask(|reply| Msg::Read(Arc::clone(&texture.0), rect, reply))?
	}

	fn stopwatch(&self, laps: u32) -> Option<GlStopwatch> {
		(self.shared.features.timer != Timer::None).then(|| GlStopwatch(Arc::new(Watch::new(laps))))
	}

	fn finish_background(&self) {
		let _ = self.ask(Msg::Fence);
	}

	fn wait(&self) {
		let _ = self.ask(Msg::Wait);
	}

	fn lost(&self) -> bool {
		self.shared.lost()
	}

	fn lost_reason(&self) -> Option<String> {
		self.shared.reason.lock().clone()
	}

	fn hangs(&self) -> u64 {
		self.shared.hangs.load(Ordering::Relaxed)
	}

	fn failures(&self) -> u64 {
		self.shared.failures.load(Ordering::Relaxed)
	}

	unsafe fn surface(&self, target: SurfaceTarget) -> Result<GlSurface, Error> {
		#[cfg(target_os = "linux")]
		let mut commits = None;
		let window = match target {
			#[cfg(target_os = "linux")]
			SurfaceTarget::Wayland { surface, commits: gate, .. } => {
				commits = Some(gate);
				Window::Wayland { surface: surface.as_ptr() }
			},
			#[cfg(target_os = "linux")]
			SurfaceTarget::Xcb { connection, window, .. } => {
				Window::Xcb { connection: connection.as_ptr(), window: window.get() }
			},
			#[cfg(target_os = "android")]
			SurfaceTarget::Window(window) => Window::Android { window: window.as_ptr() },
			#[cfg(windows)]
			SurfaceTarget::Hwnd(hwnd) => Window::Hwnd { hwnd: hwnd.get() },
		};
		// SAFETY: the window is live and outlives the surface (the caller's
		// contract).
		let config = unsafe { self.display.window_config(window) }?;
		Ok(GlSurface {
			state:    Arc::new(SurfaceState::new(
				window,
				config,
				#[cfg(target_os = "linux")]
				commits,
			)),
			tx:       self.tx.clone(),
			platform: self.display.platform,
			latency:  1,
			texture:  None,
			pending:  None,
			set_up:   false,
		})
	}
}

/// The buffer a binding reads: a buffer's, or a stream's.
fn source_buffer(source: &Source<'_, Gl>) -> Arc<BufferInner> {
	match source {
		Source::Buffer(buffer) => Arc::clone(&buffer.0),
		Source::Stream(stream) => Arc::clone(&stream.buffer),
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use naga::{ResourceBinding, ShaderStage};
	use parking_lot::Mutex;
	use stencil_hash::HashMap;

	use super::{translate_stage, units};
	use crate::gpu::{
		gl::{
			program,
			resources::ShaderInner,
			translate::{Class, Dialect, Slots},
		},
		kept::SourceId,
		shader::Wgsl,
	};

	const TEST_WGSL: &str = "
		override SCALE: f32 = 1.0;
		struct Out {
			@builtin(position) position: vec4f,
			@location(0) @interpolate(linear) uv: vec2f,
		}
		@group(0) @binding(0) var<uniform> tint: vec4f;
		@group(0) @binding(1) var lin: sampler;
		@group(1) @binding(0) var tex: texture_2d<f32>;
		@vertex fn vs(@builtin(instance_index) i: u32) -> Out {
			return Out(vec4f(f32(i)) * tint, vec2f(0.5));
		}
		@fragment fn fs(input: Out) -> @location(0) vec4f {
			return textureSample(tex, lin, input.uv) * tint * SCALE;
		}
	";

	fn make_shader(src: &str) -> ShaderInner {
		ShaderInner {
			wgsl:   Wgsl::parse("test", src).unwrap(),
			source: SourceId::of(src),
			stages: Mutex::new(HashMap::default()),
		}
	}

	#[test]
	fn texture_units_take_the_sampler_either_stage_pairs_them_with() {
		let mut slots = Slots::default();
		slots.add(0, 0, Class::Uniform);
		slots.add(0, 4, Class::Texture);
		slots.add(0, 6, Class::Sampler);
		assert_eq!(slots.base(), [1, 0, 1, 1]);
		slots.add(1, 0, Class::Texture);
		let map = slots.into_map();
		let rb = |group, binding| ResourceBinding { group, binding };
		let pairs = [
			(rb(1, 0), None),
			(rb(0, 4), Some(rb(0, 6))),
			(rb(1, 0), Some(rb(0, 6))),
			(rb(9, 9), None),
		];
		assert_eq!(units(&map, pairs), [(1, Some(0)), (0, Some(0))]);
	}

	#[test]
	fn translate_stage_caches_warm_start_reflection_and_preserves_errors() {
		let mut slots = Slots::default();
		slots.add(0, 0, Class::Uniform);
		slots.add(0, 1, Class::Sampler);
		slots.add(1, 0, Class::Texture);
		let bindings = slots.into_map();
		let es = Dialect {
			es:              true,
			es32:            false,
			glsl450:         false,
			draw_parameters: false,
		};
		let desktop_dp = Dialect {
			es:              false,
			es32:            false,
			glsl450:         false,
			draw_parameters: true,
		};

		let dir = std::env::temp_dir().join(format!("stencil-gl-stage-cache-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);

		// Cold translate: verify reflection pairs and first_instance.
		let shader1 = make_shader(TEST_WGSL);
		let vs1 = translate_stage(
			&shader1,
			"test",
			ShaderStage::Vertex,
			"vs",
			&[],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		assert!(vs1.first_instance);
		let fs_one = translate_stage(
			&shader1,
			"test",
			ShaderStage::Fragment,
			"fs",
			&[("SCALE", 2.0)],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		let rb = |group, binding| ResourceBinding { group, binding };
		assert_eq!(fs_one.pairs, [(rb(1, 0), Some(rb(0, 1)))]);

		// In-memory hit reuses the exact Arc<Stage>.
		let fs_mem = translate_stage(
			&shader1,
			"test",
			ShaderStage::Fragment,
			"fs",
			&[("SCALE", 2.0)],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		assert!(Arc::ptr_eq(&fs_one, &fs_mem));

		// Override variant stays distinct.
		let fs_two = translate_stage(
			&shader1,
			"test",
			ShaderStage::Fragment,
			"fs",
			&[("SCALE", 4.0)],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		assert_ne!(fs_one.source, fs_two.source);

		// Dialect variant stays distinct.
		let vs_dp = translate_stage(
			&shader1,
			"test",
			ShaderStage::Vertex,
			"vs",
			&[],
			desktop_dp,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		assert!(!vs_dp.first_instance);

		// Persist synchronously for deterministic warm-start test (store_stage
		// writes async).
		let vs_key =
			program::translation_key(shader1.source, ShaderStage::Vertex, "vs", &[], es, &bindings);
		let fs_key = program::translation_key(
			shader1.source,
			ShaderStage::Fragment,
			"fs",
			&[("SCALE", 2.0)],
			es,
			&bindings,
		);
		vs_key.store(&dir, &program::encode_stage(&vs1));
		fs_key.store(&dir, &program::encode_stage(&fs_one));

		// Fresh shader (empty in-memory cache) hits disk and recovers identical
		// GLSL + reflection.
		let shader2 = make_shader(TEST_WGSL);
		let vs2 = translate_stage(
			&shader2,
			"test",
			ShaderStage::Vertex,
			"vs",
			&[],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		let fs2 = translate_stage(
			&shader2,
			"test",
			ShaderStage::Fragment,
			"fs",
			&[("SCALE", 2.0)],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		assert_eq!(*vs2, *vs1);
		assert_eq!(*fs2, *fs_one);

		// Corrupt on-disk entry falls back cleanly to re-translating.
		std::fs::write(fs_key.path(&dir), b"corrupt").unwrap();
		let shader3 = make_shader(TEST_WGSL);
		let fs3 = translate_stage(
			&shader3,
			"test",
			ShaderStage::Fragment,
			"fs",
			&[("SCALE", 2.0)],
			es,
			&bindings,
			Some(&dir),
		)
		.unwrap();
		assert_eq!(*fs3, *fs_one);

		// Missing entry point and unknown override still produce errors.
		assert!(
			translate_stage(
				&shader3,
				"test",
				ShaderStage::Vertex,
				"missing",
				&[],
				es,
				&bindings,
				Some(&dir),
			)
			.is_err()
		);
		assert!(
			translate_stage(
				&shader3,
				"test",
				ShaderStage::Fragment,
				"fs",
				&[("UNKNOWN", 1.0)],
				es,
				&bindings,
				Some(&dir),
			)
			.is_err()
		);

		let _ = std::fs::remove_dir_all(&dir);
	}
}
