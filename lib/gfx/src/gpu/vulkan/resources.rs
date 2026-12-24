//! Textures, samplers, buffers, shaders, layouts, pipelines and bindings,
//! and the writes and reads of textures and buffers.

use std::{
	borrow::Cow,
	collections::hash_map,
	ffi::CString,
	path::Path,
	sync::{Arc, OnceLock, atomic::Ordering},
};

use ash::vk;
use naga::{
	ShaderStage,
	back::spv,
	proc::{BoundsCheckPolicies, BoundsCheckPolicy},
};
use parking_lot::Mutex;
use smallvec::SmallVec;
use stencil_hash::HashMap;
use stencil_thread::Qos;

use super::{
	Vulkan, conv,
	device::{Core, Keep, sync},
	memory::{Allocation, Alone, Purpose, Request},
	pass::{self, Target},
	stream::{RingBuffer, StreamShared, StreamView},
	surface::SwapHandle,
	translation::{self, SourceId},
};
use crate::gpu::{
	BufferUses, Entry, EntryKind, Error, Filter, MAX_GROUPS, SamplerDesc, TextureDesc, TextureWrite,
	Uses, cache,
	shader::Wgsl,
	types::{Bind, BufferDesc, LayoutDesc, PipelineDesc, Source},
};

/// Qualcomm's PCI vendor id: its compiler mislinks labeled varyings.
const QUALCOMM: u32 = 0x5143;

/// Apple's PCI vendor id, which MoltenVK reports (under the Android emulator
/// on a Mac). After a pipeline whose fragment stage reads no storage buffer,
/// it gives the next one wrong buffer lengths.
const APPLE: u32 = 0x106b;

/// Framebuffers a texture keeps for the attachments it was last drawn with.
const FRAMEBUFFERS: usize = 4;

/// A texture: an image with its views.
#[derive(Clone, Debug)]
pub struct Texture(pub Arc<TextureInner>);

/// What a [`Texture`] is.
pub struct TextureInner {
	core:         Arc<Core>,
	/// Tells textures apart for framebuffers.
	pub id:       u64,
	/// The image.
	pub image:    vk::Image,
	/// The view shaders sample: every mip and layer.
	pub view:     vk::ImageView,
	/// The view passes attach: mip 0 of layer 0.
	pub attach:   vk::ImageView,
	/// Its format.
	pub format:   vk::Format,
	/// Bytes of a texel.
	pub texel:    u32,
	/// Width and height.
	pub size:     [u32; 2],
	/// Samples per texel.
	pub samples:  u32,
	/// The layout it rests in between uses.
	pub rest:     vk::ImageLayout,
	/// The aspect its views show.
	pub aspect:   vk::ImageAspectFlags,
	/// Its memory; `None` for a swapchain's image.
	memory:       Option<Allocation>,
	/// The swapchain whose image it is, kept until its views are gone.
	_swapchain:   Option<Arc<SwapHandle>>,
	/// Framebuffers it is the color attachment of, most recent last.
	framebuffers: Mutex<Vec<Arc<Framebuffer>>>,
}

impl std::fmt::Debug for TextureInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Texture")
			.field("id", &self.id)
			.field("format", &self.format)
			.field("size", &self.size)
			.finish_non_exhaustive()
	}
}

impl Drop for TextureInner {
	fn drop(&mut self) {
		self.framebuffers.get_mut().clear();
		// SAFETY: every submission that named the texture held it and ran.
		unsafe {
			if self.attach != self.view {
				self.core.raw.destroy_image_view(self.attach, None);
			}
			self.core.raw.destroy_image_view(self.view, None);
			if let Some(memory) = &self.memory {
				self.core.raw.destroy_image(self.image, None);
				self.core.memory.free(&self.core.raw, memory);
			}
		}
	}
}

impl Texture {
	/// The texture as a pass attaches it.
	pub fn target(&self) -> Target {
		let inner = &self.0;
		Target {
			format:  inner.format,
			samples: inner.samples,
			rest:    inner.rest,
			size:    inner.size,
		}
	}

	/// A swapchain's image, resting presentable.
	pub fn swapchain(
		core: &Arc<Core>,
		owner: &Arc<SwapHandle>,
		image: vk::Image,
		format: vk::Format,
		size: [u32; 2],
	) -> Result<Self, Error> {
		let view = view(core, image, format, vk::ImageViewType::TYPE_2D, 1, 1)?;
		Ok(Self(Arc::new(TextureInner {
			core: Arc::clone(core),
			id: core.id(),
			image,
			view,
			attach: view,
			format,
			texel: 4,
			size,
			samples: 1,
			rest: vk::ImageLayout::PRESENT_SRC_KHR,
			aspect: vk::ImageAspectFlags::COLOR,
			memory: None,
			_swapchain: Some(Arc::clone(owner)),
			framebuffers: Mutex::default(),
		})))
	}

	/// The framebuffer of render pass `pass` (or any compatible one) with
	/// this texture as color, resolving into `resolve`, with `depth`.
	pub fn framebuffer(
		&self,
		pass: vk::RenderPass,
		resolve: Option<&Self>,
		depth: Option<&Self>,
	) -> Result<Arc<Framebuffer>, Error> {
		let inner = &self.0;
		let key = (resolve.map_or(0, |r| r.0.id), depth.map_or(0, |d| d.0.id));
		let mut framebuffers = inner.framebuffers.lock();
		if let Some(at) = framebuffers.iter().position(|fb| fb.key == key) {
			let framebuffer = framebuffers.remove(at);
			framebuffers.push(Arc::clone(&framebuffer));
			return Ok(framebuffer);
		}
		let views: SmallVec<[vk::ImageView; 3]> = std::iter::once(inner.attach)
			.chain(resolve.map(|r| r.0.attach))
			.chain(depth.map(|d| d.0.attach))
			.collect();
		let info = vk::FramebufferCreateInfo::default()
			.render_pass(pass)
			.attachments(&views)
			.width(inner.size[0])
			.height(inner.size[1])
			.layers(1);
		// SAFETY: the views are live and fit the render pass.
		let raw = unsafe { inner.core.raw.create_framebuffer(&info, None) }
			.map_err(|e| inner.core.error("creating a framebuffer", e))?;
		let framebuffer = Arc::new(Framebuffer {
			core: Arc::clone(&inner.core),
			raw,
			key,
			_attached: (resolve.cloned(), depth.cloned()),
		});
		if framebuffers.len() == FRAMEBUFFERS {
			framebuffers.remove(0);
		}
		framebuffers.push(Arc::clone(&framebuffer));
		Ok(framebuffer)
	}
}

/// A framebuffer, with the resolve and depth textures it attaches.
pub struct Framebuffer {
	core:      Arc<Core>,
	/// The framebuffer.
	pub raw:   vk::Framebuffer,
	/// The ids of the resolve and depth textures (0: none).
	key:       (u64, u64),
	_attached: (Option<Texture>, Option<Texture>),
}

impl std::fmt::Debug for Framebuffer {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Framebuffer")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for Framebuffer {
	fn drop(&mut self) {
		// SAFETY: every submission that named it held it and ran.
		unsafe { self.core.raw.destroy_framebuffer(self.raw, None) };
	}
}

/// A view of `image`'s first `mips` mips and `layers` layers.
fn view(
	core: &Core,
	image: vk::Image,
	format: vk::Format,
	kind: vk::ImageViewType,
	mips: u32,
	layers: u32,
) -> Result<vk::ImageView, Error> {
	let info = vk::ImageViewCreateInfo::default()
		.image(image)
		.view_type(kind)
		.format(format)
		.subresource_range(
			vk::ImageSubresourceRange::default()
				.aspect_mask(conv::aspect(format))
				.level_count(mips)
				.layer_count(layers),
		);
	// SAFETY: `image` is live and of `format`.
	unsafe { core.raw.create_image_view(&info, None) }
		.map_err(|e| core.error("creating an image view", e))
}

/// How a texture of `uses` is made: its image usage, its memory, and the
/// layout it rests in between uses (`depth`: of a depth format).
pub fn texture_plan(uses: Uses, depth: bool) -> (vk::ImageUsageFlags, Purpose, vk::ImageLayout) {
	let mut usage = vk::ImageUsageFlags::empty();
	if uses.contains(Uses::TARGET) {
		usage |= if depth {
			vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
		} else {
			vk::ImageUsageFlags::COLOR_ATTACHMENT
		};
	}
	if uses.contains(Uses::SAMPLED) {
		usage |= vk::ImageUsageFlags::SAMPLED;
	}
	if uses.contains(Uses::COPY_SRC) {
		usage |= vk::ImageUsageFlags::TRANSFER_SRC;
	}
	if uses.contains(Uses::COPY_DST) {
		usage |= vk::ImageUsageFlags::TRANSFER_DST;
	}
	let transient = uses.contains(Uses::TRANSIENT);
	if transient {
		usage |= vk::ImageUsageFlags::TRANSIENT_ATTACHMENT;
	}
	let purpose = if transient {
		Purpose::Transient
	} else {
		Purpose::Device
	};
	let (src, dst) = (uses.contains(Uses::COPY_SRC), uses.contains(Uses::COPY_DST));
	let rest = if depth {
		vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
	} else if uses.contains(Uses::SAMPLED) {
		vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
	} else if uses.contains(Uses::TARGET) {
		vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
	} else if src && !dst {
		vk::ImageLayout::TRANSFER_SRC_OPTIMAL
	} else if dst && !src {
		vk::ImageLayout::TRANSFER_DST_OPTIMAL
	} else {
		vk::ImageLayout::GENERAL
	};
	(usage, purpose, rest)
}

/// A texture of undefined contents, resting in its layout by the next
/// submission.
pub fn texture(core: &Arc<Core>, desc: &TextureDesc<'_>) -> Result<Texture, Error> {
	if core.lost() {
		return Err(Core::gone("texture"));
	}
	let depth = desc.format.is_depth();
	let format = conv::format(desc.format, core.depth_format);
	let (usage, purpose, rest) = texture_plan(desc.uses, depth);
	let layers = desc.layers.unwrap_or(1);
	let samples = conv::samples(desc.samples);
	// SAFETY: the physical device is live.
	let supported = unsafe {
		core
			.instance
			.raw
			.get_physical_device_image_format_properties(
				core.physical,
				format,
				vk::ImageType::TYPE_2D,
				vk::ImageTiling::OPTIMAL,
				usage,
				vk::ImageCreateFlags::empty(),
			)
	};
	match supported {
		Ok(properties) if properties.sample_counts.contains(samples) => {},
		Ok(_) | Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => {
			return Err(Error::Gpu(stencil_i18n::tr!(
				"error.texture_x_as_is_not_supported",
				detail = desc.label.to_string(),
				format = format!("{:?}", format),
				detail_3 = desc.samples.to_string(),
				usage = format!("{:?}", usage)
			)));
		},
		Err(e) => return Err(core.error("texture format query", e)),
	}
	let info = vk::ImageCreateInfo::default()
		.image_type(vk::ImageType::TYPE_2D)
		.format(format)
		.extent(vk::Extent3D { width: desc.size[0], height: desc.size[1], depth: 1 })
		.mip_levels(desc.mips)
		.array_layers(layers)
		.samples(samples)
		.tiling(vk::ImageTiling::OPTIMAL)
		.usage(usage)
		.sharing_mode(vk::SharingMode::EXCLUSIVE)
		.initial_layout(vk::ImageLayout::UNDEFINED);
	// SAFETY: `info` was checked against the device's format support.
	let image = unsafe { core.raw.create_image(&info, None) }
		.map_err(|e| core.error(&format!("texture {}", desc.label), e))?;
	let destroy_image = || {
		// SAFETY: nothing uses the image yet.
		unsafe { core.raw.destroy_image(image, None) };
	};
	let mut dedicated = vk::MemoryDedicatedRequirements::default();
	let mut needs = vk::MemoryRequirements2::default().push_next(&mut dedicated);
	// SAFETY: `image` is live.
	unsafe {
		core.raw.get_image_memory_requirements2(
			&vk::ImageMemoryRequirementsInfo2::default().image(image),
			&mut needs,
		);
	}
	let request = Request {
		needs: needs.memory_requirements,
		purpose,
		linear: false,
		alone: (dedicated.prefers_dedicated_allocation == vk::TRUE
			|| dedicated.requires_dedicated_allocation == vk::TRUE)
			.then_some(Alone::Image(image)),
	};
	let memory = match core.memory.allocate(&core.raw, &request) {
		Ok(memory) => memory,
		Err(e) => {
			destroy_image();
			return Err(core.error(&format!("texture {} memory", desc.label), e));
		},
	};
	// SAFETY: the memory fits the image's requirements and is unbound.
	if let Err(e) = unsafe {
		core
			.raw
			.bind_image_memory(image, memory.memory, memory.offset)
	} {
		destroy_image();
		core.memory.free(&core.raw, &memory);
		return Err(core.error("binding texture memory", e));
	}
	let kind = if desc.layers.is_some() {
		vk::ImageViewType::TYPE_2D_ARRAY
	} else {
		vk::ImageViewType::TYPE_2D
	};
	let views = view(core, image, format, kind, desc.mips, layers).and_then(|sampled| {
		let target = desc.uses.contains(Uses::TARGET);
		if target && (desc.mips > 1 || desc.layers.is_some()) {
			match view(core, image, format, vk::ImageViewType::TYPE_2D, 1, 1) {
				Ok(attach) => Ok((sampled, attach)),
				Err(error) => {
					// SAFETY: nothing uses the view yet.
					unsafe { core.raw.destroy_image_view(sampled, None) };
					Err(error)
				},
			}
		} else {
			Ok((sampled, sampled))
		}
	});
	let (view, attach) = match views {
		Ok(views) => views,
		Err(error) => {
			destroy_image();
			core.memory.free(&core.raw, &memory);
			return Err(error);
		},
	};
	core.name(image, desc.label);
	let texture = Texture(Arc::new(TextureInner {
		core: Arc::clone(core),
		id: core.id(),
		image,
		view,
		attach,
		format,
		texel: desc.format.texel_bytes(),
		size: desc.size,
		samples: desc.samples,
		rest,
		aspect: conv::aspect(format),
		memory: Some(memory),
		_swapchain: None,
		framebuffers: Mutex::default(),
	}));
	// Passes clear transient and depth attachments from `UNDEFINED`; every
	// other texture is in its resting layout before anything uses it.
	if !depth && !desc.uses.contains(Uses::TRANSIENT) {
		core.upload(|core, uploads| {
			let cb = uploads.cb(core)?;
			let barrier = sync::image(
				image,
				vk::ImageAspectFlags::COLOR,
				vk::ImageLayout::UNDEFINED,
				rest,
				vk::AccessFlags::empty(),
				sync::LATER_ACCESS,
			);
			// SAFETY: the upload buffer records outside any pass.
			unsafe {
				core.raw.cmd_pipeline_barrier(
					cb,
					vk::PipelineStageFlags::TOP_OF_PIPE,
					sync::LATER,
					vk::DependencyFlags::empty(),
					&[],
					&[],
					&[barrier],
				);
			}
			uploads.keep(Keep::Texture(texture.clone()));
			Ok(())
		})?;
	}
	Ok(texture)
}

/// A sampler.
#[derive(Clone, Debug)]
pub struct Sampler(pub Arc<SamplerInner>);

/// What a [`Sampler`] is.
pub struct SamplerInner {
	core:    Arc<Core>,
	/// The sampler.
	pub raw: vk::Sampler,
}

impl std::fmt::Debug for SamplerInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Sampler")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for SamplerInner {
	fn drop(&mut self) {
		// SAFETY: every submission that named it held it and ran.
		unsafe { self.core.raw.destroy_sampler(self.raw, None) };
	}
}

/// A sampler.
pub fn sampler(core: &Arc<Core>, desc: &SamplerDesc<'_>) -> Result<Sampler, Error> {
	if core.lost() {
		return Err(Core::gone("sampler"));
	}
	let anisotropy = desc.anisotropy.min(core.caps.max_anisotropy);
	let info = vk::SamplerCreateInfo::default()
		.mag_filter(conv::filter(desc.filter))
		.min_filter(conv::filter(desc.filter))
		.mipmap_mode(conv::mip_filter(desc.mips))
		.address_mode_u(conv::address(desc.address[0]))
		.address_mode_v(conv::address(desc.address[1]))
		.address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
		.min_lod(0.0)
		.max_lod(32.0)
		// Anisotropy filters linearly (as WebGPU requires of it).
		.anisotropy_enable(anisotropy > 1 && desc.filter == Filter::Linear)
		.max_anisotropy(f32::from(anisotropy.max(1)));
	// SAFETY: `info` is complete; anisotropy is on only where the feature is.
	let raw = unsafe { core.raw.create_sampler(&info, None) }
		.map_err(|e| core.error(&format!("sampler {}", desc.label), e))?;
	core.name(raw, desc.label);
	Ok(Sampler(Arc::new(SamplerInner { core: Arc::clone(core), raw })))
}

/// A buffer.
#[derive(Clone, Debug)]
pub struct Buffer(pub Arc<BufferInner>);

/// What a [`Buffer`] is.
pub struct BufferInner {
	core:       Arc<Core>,
	/// The buffer.
	pub raw:    vk::Buffer,
	allocation: Allocation,
}

impl std::fmt::Debug for BufferInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Buffer")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for BufferInner {
	fn drop(&mut self) {
		// SAFETY: every submission that named it held it and ran.
		unsafe { self.core.raw.destroy_buffer(self.raw, None) };
		self.core.memory.free(&self.core.raw, &self.allocation);
	}
}

/// A buffer made from `info`, bound to memory for `purpose`.
pub fn buffer_memory(
	core: &Core,
	info: &vk::BufferCreateInfo<'_>,
	purpose: Purpose,
	label: &str,
) -> Result<(vk::Buffer, Allocation), Error> {
	// SAFETY: `info` is complete.
	let raw = unsafe { core.raw.create_buffer(info, None) }
		.map_err(|e| core.error(&format!("buffer {label}"), e))?;
	let mut dedicated = vk::MemoryDedicatedRequirements::default();
	let mut needs = vk::MemoryRequirements2::default().push_next(&mut dedicated);
	// SAFETY: `raw` is live.
	unsafe {
		core.raw.get_buffer_memory_requirements2(
			&vk::BufferMemoryRequirementsInfo2::default().buffer(raw),
			&mut needs,
		);
	}
	let request = Request {
		needs: needs.memory_requirements,
		purpose,
		linear: true,
		alone: (dedicated.prefers_dedicated_allocation == vk::TRUE
			|| dedicated.requires_dedicated_allocation == vk::TRUE)
			.then_some(Alone::Buffer(raw)),
	};
	let allocation = match core.memory.allocate(&core.raw, &request) {
		Ok(allocation) => allocation,
		Err(e) => {
			// SAFETY: nothing uses the buffer yet.
			unsafe { core.raw.destroy_buffer(raw, None) };
			return Err(core.error(&format!("buffer {label} memory"), e));
		},
	};
	// SAFETY: the memory fits the buffer's requirements and is unbound.
	if let Err(e) = unsafe {
		core
			.raw
			.bind_buffer_memory(raw, allocation.memory, allocation.offset)
	} {
		// SAFETY: as above.
		unsafe { core.raw.destroy_buffer(raw, None) };
		core.memory.free(&core.raw, &allocation);
		return Err(core.error("binding buffer memory", e));
	}
	core.name(raw, label);
	Ok((raw, allocation))
}

/// The buffer usage of `uses`.
pub fn buffer_usage(uses: BufferUses) -> vk::BufferUsageFlags {
	let mut usage = vk::BufferUsageFlags::empty();
	for (use_, flag) in [
		(BufferUses::VERTEX, vk::BufferUsageFlags::VERTEX_BUFFER),
		(BufferUses::INDEX, vk::BufferUsageFlags::INDEX_BUFFER),
		(BufferUses::UNIFORM, vk::BufferUsageFlags::UNIFORM_BUFFER),
		(BufferUses::STORAGE, vk::BufferUsageFlags::STORAGE_BUFFER),
	] {
		if uses.contains(use_) {
			usage |= flag;
		}
	}
	usage
}

/// A buffer holding `contents`, else zeros.
pub fn buffer(
	core: &Arc<Core>,
	desc: &BufferDesc<'_>,
	contents: Option<&[u8]>,
) -> Result<Buffer, Error> {
	if core.lost() {
		return Err(Core::gone("buffer"));
	}
	let info = vk::BufferCreateInfo::default()
		.size(desc.size)
		.usage(buffer_usage(desc.uses) | vk::BufferUsageFlags::TRANSFER_DST)
		.sharing_mode(vk::SharingMode::EXCLUSIVE);
	let (raw, allocation) = buffer_memory(core, &info, Purpose::Device, desc.label)?;
	let mapped = allocation.mapped;
	let buffer = Buffer(Arc::new(BufferInner { core: Arc::clone(core), raw, allocation }));
	match (mapped, contents) {
		// Memory the CPU sees (a phone's): written where it is.
		(Some(mapped), contents) => {
			// SAFETY: the buffer is new, so nothing reads it, and its
			// `desc.size` bytes are mapped.
			let bytes = unsafe { std::slice::from_raw_parts_mut(mapped.ptr(), desc.size as usize) };
			match contents {
				Some(contents) => bytes.copy_from_slice(&contents[..bytes.len()]),
				None => bytes.fill(0),
			}
		},
		(None, Some(contents)) => write_buffer(core, &buffer, 0, contents)?,
		(None, None) => zero_buffer(core, &buffer, desc.size)?,
	}
	Ok(buffer)
}

/// How an unmapped device-local buffer of `size` bytes is zero-initialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZeroFillPlan {
	/// Nothing to write (`size == 0`).
	Empty,
	/// Full GPU-side `vkCmdFillBuffer(..., 0, vk::WHOLE_SIZE, 0)`.
	FillWhole,
	/// Tiny `1..=3` byte stack-backed `write_buffer`.
	CopySmall(usize),
	/// GPU-side `vkCmdFillBuffer` for the 4-byte-aligned prefix plus a
	/// `1..=3` byte staging copy for the unaligned tail.
	FillAndTail { aligned: u64, tail: u64 },
}

/// Chooses the zero-allocation GPU zero-fill strategy for `size` bytes.
const fn zero_fill_plan(size: u64) -> ZeroFillPlan {
	if size == 0 {
		ZeroFillPlan::Empty
	} else if size < 4 {
		ZeroFillPlan::CopySmall(size as usize)
	} else if size.is_multiple_of(4) {
		ZeroFillPlan::FillWhole
	} else {
		let aligned = size & !3;
		ZeroFillPlan::FillAndTail { aligned, tail: size - aligned }
	}
}

/// Zero-initializes an unmapped device-local buffer without allocating a CPU
/// zero buffer.
fn zero_buffer(core: &Arc<Core>, buffer: &Buffer, size: u64) -> Result<(), Error> {
	match zero_fill_plan(size) {
		ZeroFillPlan::Empty => Ok(()),
		ZeroFillPlan::FillWhole => core.upload(|core, uploads| {
			let cb = uploads.cb(core)?;
			// SAFETY: the upload buffer records outside any pass; `size` is a
			// non-zero multiple of 4 and the buffer was created with
			// `TRANSFER_DST`.
			unsafe {
				buffer_barrier(core, cb, true);
				core
					.raw
					.cmd_fill_buffer(cb, buffer.0.raw, 0, vk::WHOLE_SIZE, 0);
				buffer_barrier(core, cb, false);
			}
			uploads.keep(Keep::Buffer(buffer.clone()));
			Ok(())
		}),
		ZeroFillPlan::CopySmall(len) => write_buffer(core, buffer, 0, &[0u8; 4][..len]),
		ZeroFillPlan::FillAndTail { aligned, tail } => core.upload(|core, uploads| {
			let (staging, from) = uploads.stage(core, tail, |into| into.fill(0))?;
			let cb = uploads.cb(core)?;
			let region = vk::BufferCopy { src_offset: from, dst_offset: aligned, size: tail };
			// SAFETY: the upload buffer records outside any pass; `aligned` is a
			// non-zero multiple of 4, `[0, aligned)` and `[aligned, size)` are
			// disjoint, and the buffer was created with `TRANSFER_DST`.
			unsafe {
				buffer_barrier(core, cb, true);
				core.raw.cmd_fill_buffer(cb, buffer.0.raw, 0, aligned, 0);
				core
					.raw
					.cmd_copy_buffer(cb, staging, buffer.0.raw, &[region]);
				buffer_barrier(core, cb, false);
			}
			uploads.keep(Keep::Buffer(buffer.clone()));
			Ok(())
		}),
	}
}

/// The barrier around a transfer write into a buffer: `before` it, earlier
/// reads finish; after it, later reads see it.
///
/// # Safety
/// `cb` is recording outside any pass.
unsafe fn buffer_barrier(core: &Core, cb: vk::CommandBuffer, before: bool) {
	let (src, src_access, dst, dst_access) = if before {
		(
			sync::BUFFER_READS | vk::PipelineStageFlags::TRANSFER,
			vk::AccessFlags::TRANSFER_WRITE,
			vk::PipelineStageFlags::TRANSFER,
			vk::AccessFlags::TRANSFER_WRITE,
		)
	} else {
		(
			vk::PipelineStageFlags::TRANSFER,
			vk::AccessFlags::TRANSFER_WRITE,
			sync::BUFFER_READS | vk::PipelineStageFlags::TRANSFER,
			sync::BUFFER_READ_ACCESS | vk::AccessFlags::TRANSFER_WRITE,
		)
	};
	let barrier = vk::MemoryBarrier::default()
		.src_access_mask(src_access)
		.dst_access_mask(dst_access);
	// SAFETY: the caller's contract.
	unsafe {
		core.raw.cmd_pipeline_barrier(
			cb,
			src,
			dst,
			vk::DependencyFlags::empty(),
			&[barrier],
			&[],
			&[],
		);
	}
}

/// Writes `bytes` into `buffer` from `offset` by the next submission.
pub fn write_buffer(
	core: &Arc<Core>,
	buffer: &Buffer,
	offset: u64,
	bytes: &[u8],
) -> Result<(), Error> {
	core.upload(|core, uploads| {
		let (staging, from) =
			uploads.stage(core, bytes.len() as u64, |into| into.copy_from_slice(bytes))?;
		let cb = uploads.cb(core)?;
		let region =
			vk::BufferCopy { src_offset: from, dst_offset: offset, size: bytes.len() as u64 };
		// SAFETY: the upload buffer records outside any pass; the region lies
		// inside both buffers.
		unsafe {
			buffer_barrier(core, cb, true);
			core
				.raw
				.cmd_copy_buffer(cb, staging, buffer.0.raw, &[region]);
			buffer_barrier(core, cb, false);
		}
		uploads.keep(Keep::Buffer(buffer.clone()));
		Ok(())
	})
}

/// Writes `texels` into `to` of `texture` by the next submission.
pub fn write_texture(
	core: &Arc<Core>,
	texture: &Texture,
	to: &TextureWrite,
	texels: &[u8],
) -> Result<(), Error> {
	let inner = &texture.0;
	let row = to.size[0] as usize * inner.texel as usize;
	let rows = to.size[1] as usize;
	let stride = to.stride as usize;
	core.upload(|core, uploads| {
		let (staging, from) = uploads.stage(core, (row * rows) as u64, |into| {
			for (y, dst) in into.chunks_exact_mut(row).enumerate() {
				dst.copy_from_slice(&texels[y * stride..y * stride + row]);
			}
		})?;
		let cb = uploads.open(core, texture)?;
		let region = vk::BufferImageCopy {
			buffer_offset:       from,
			buffer_row_length:   0,
			buffer_image_height: 0,
			image_subresource:   vk::ImageSubresourceLayers {
				aspect_mask:      inner.aspect,
				mip_level:        to.mip,
				base_array_layer: to.layer,
				layer_count:      1,
			},
			image_offset:        vk::Offset3D { x: to.at[0] as i32, y: to.at[1] as i32, z: 0 },
			image_extent:        vk::Extent3D { width: to.size[0], height: to.size[1], depth: 1 },
		};
		// SAFETY: the upload buffer records outside any pass, the texture is
		// in `TRANSFER_DST_OPTIMAL` there, and the region lies inside it.
		unsafe {
			core.raw.cmd_copy_buffer_to_image(
				cb,
				staging,
				inner.image,
				vk::ImageLayout::TRANSFER_DST_OPTIMAL,
				&[region],
			);
		}
		Ok(())
	})
}

/// The texels of `rect` of mip 0 of `texture`, once the GPU ran everything
/// submitted.
pub fn read_texture(core: &Arc<Core>, texture: &Texture, rect: [u32; 4]) -> Result<Vec<u8>, Error> {
	if core.lost() {
		return Err(Core::gone("read_texture"));
	}
	let inner = &texture.0;
	let len = u64::from(rect[2]) * u64::from(rect[3]) * u64::from(inner.texel);
	let info = vk::BufferCreateInfo::default()
		.size(len.max(4))
		.usage(vk::BufferUsageFlags::TRANSFER_DST)
		.sharing_mode(vk::SharingMode::EXCLUSIVE);
	let (raw, allocation) = buffer_memory(core, &info, Purpose::Readback, "stencil readback")?;
	// The readback buffer is held by the submission with `Keep::Buffer` until
	// that submission retires, including when the queue reports device loss.
	let readback = Buffer(Arc::new(BufferInner { core: Arc::clone(core), raw, allocation }));
	let buffer = readback.0.raw;
	let recorder = core.recorder()?;
	let cb = recorder.cb;
	let to_src = sync::image(
		inner.image,
		inner.aspect,
		inner.rest,
		vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
		sync::EARLIER_WRITES,
		vk::AccessFlags::TRANSFER_READ,
	);
	let back = sync::image(
		inner.image,
		inner.aspect,
		vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
		inner.rest,
		vk::AccessFlags::empty(),
		sync::LATER_ACCESS,
	);
	let host = vk::MemoryBarrier::default()
		.src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
		.dst_access_mask(vk::AccessFlags::HOST_READ);
	let region = vk::BufferImageCopy {
		buffer_offset:       0,
		buffer_row_length:   0,
		buffer_image_height: 0,
		image_subresource:   vk::ImageSubresourceLayers {
			aspect_mask:      inner.aspect,
			mip_level:        0,
			base_array_layer: 0,
			layer_count:      1,
		},
		image_offset:        vk::Offset3D { x: rect[0] as i32, y: rect[1] as i32, z: 0 },
		image_extent:        vk::Extent3D { width: rect[2], height: rect[3], depth: 1 },
	};
	// SAFETY: the buffer records outside any pass; the region lies inside
	// the texture and the readback buffer.
	unsafe {
		let raw = &core.raw;
		raw.cmd_pipeline_barrier(
			cb,
			sync::EARLIER,
			vk::PipelineStageFlags::TRANSFER,
			vk::DependencyFlags::empty(),
			&[],
			&[],
			&[to_src],
		);
		raw.cmd_copy_image_to_buffer(
			cb,
			inner.image,
			vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
			buffer,
			&[region],
		);
		raw.cmd_pipeline_barrier(
			cb,
			vk::PipelineStageFlags::TRANSFER,
			sync::LATER | vk::PipelineStageFlags::HOST,
			vk::DependencyFlags::empty(),
			&[host],
			&[],
			&[back],
		);
	}
	if let Err(error) = core.end(&recorder) {
		core.recycle(recorder);
		return Err(error);
	}
	let serial = core.submit(
		vec![recorder],
		vec![Keep::Texture(texture.clone()), Keep::Buffer(readback.clone())],
		Vec::new(),
		None,
	)?;
	core.wait_for(serial)?;
	if core.lost() {
		return Err(Core::gone("read_texture"));
	}
	let Some(mapped) = readback.0.allocation.mapped else {
		return Err(Error::Gpu(
			stencil_i18n::tr!("error.readback_memory_is_not_mapped").into_owned(),
		));
	};
	// SAFETY: the copy ran and its writes are visible to the host (the
	// memory is coherent); `readback` keeps the mapped allocation alive and
	// `len` bytes are mapped.
	Ok(unsafe { std::slice::from_raw_parts(mapped.ptr(), len as usize) }.to_vec())
}

/// Cache key for one compiled stage entry point and its override constants.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StageKey {
	stage:     ShaderStage,
	entry:     String,
	constants: Vec<(String, u64)>,
}

/// Normalizes a specialization constant value to a stable bit pattern
/// (`-0.0` → `+0.0`).
const fn constant_bits(value: f64) -> u64 {
	if value == 0.0 {
		0.0_f64.to_bits()
	} else {
		value.to_bits()
	}
}

impl StageKey {
	/// Builds a canonical key for `stage`, `entry`, and `constants`.
	///
	/// Duplicate names keep their last value (matching [`Wgsl::stage`]) and
	/// entries are sorted by name so equivalent override lists share a module.
	fn new(stage: ShaderStage, entry: &str, constants: &[(&str, f64)]) -> Self {
		let mut effective = Vec::with_capacity(constants.len());
		if constants.windows(2).all(|pair| pair[0].0 < pair[1].0) {
			effective.extend(
				constants
					.iter()
					.map(|&(name, value)| (name.to_owned(), constant_bits(value))),
			);
		} else {
			for (i, &(name, value)) in constants.iter().enumerate() {
				if !constants[i + 1..].iter().any(|&(later, _)| later == name) {
					effective.push((name.to_owned(), constant_bits(value)));
				}
			}
			effective.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
		}
		Self { stage, entry: entry.to_owned(), constants: effective }
	}
}

/// One in-flight or completed SPIR-V module compilation.
type ModuleFlight = OnceLock<Result<vk::ShaderModule, Error>>;

/// A stage of a pipeline: what its module is built from.
#[derive(Clone, Copy)]
struct Stage<'a> {
	/// Which stage it is.
	kind:      ShaderStage,
	/// Its entry point.
	entry:     &'a str,
	/// Values for the overrides it reads.
	constants: &'a [(&'a str, f64)],
}

impl<'a> Stage<'a> {
	/// The vertex and fragment stages of `desc`: the vertex stage takes the
	/// module's defaults, the fragment stage `desc`'s constants.
	const fn of(desc: &PipelineDesc<'a, Vulkan>) -> [Self; 2] {
		[Self { kind: ShaderStage::Vertex, entry: desc.vertex, constants: &[] }, Self {
			kind:      ShaderStage::Fragment,
			entry:     desc.fragment,
			constants: desc.constants,
		}]
	}
}

/// Where a stage's module stood when looked up.
enum Lookup {
	/// Built: the module.
	Built(vk::ShaderModule),
	/// Not built: the flight every caller of its key shares, and whether
	/// this lookup made it, which makes its caller the one to compile it.
	Flight { key: StageKey, flight: Arc<ModuleFlight>, made: bool },
}

impl Lookup {
	/// This lookup made the flight: no other caller compiles the module.
	const fn made(&self) -> bool {
		matches!(self, Self::Flight { made: true, .. })
	}
}

/// A WGSL module and its cached SPIR-V shader modules, translated once per
/// stage and override set.
#[derive(Clone, Debug)]
pub struct Shader(pub Arc<ShaderInner>);

/// What a [`Shader`] is.
pub struct ShaderInner {
	core:    Arc<Core>,
	/// The shader cache folder its translations are kept in, if any.
	dir:     Option<Cow<'static, Path>>,
	/// The digest of its WGSL, naming its translations in the shader cache.
	digest:  SourceId,
	/// The WGSL, while it is not parsed: the shader cache knew it valid, so
	/// it parses when a stage is not in the cache.
	source:  Option<(Box<str>, Box<str>)>,
	/// The parsed WGSL module, once a stage needed it.
	wgsl:    OnceLock<Result<Wgsl, Error>>,
	/// Cached `vk::ShaderModule`s per `(stage, entry, constants)`.
	modules: Mutex<HashMap<StageKey, Arc<ModuleFlight>>>,
}

impl std::fmt::Debug for ShaderInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Shader").finish_non_exhaustive()
	}
}

impl Drop for ShaderInner {
	fn drop(&mut self) {
		for flight in self.modules.get_mut().values() {
			if let Some(Ok(raw)) = flight.get() {
				// SAFETY: pipelines keep their own compiled code after
				// `vkCreateGraphicsPipelines`, and `ShaderInner` outlives any
				// in-flight `pipeline()` or `prefetch()` call, pool threads'
				// compiles included, because `desc.shader` borrows it.
				unsafe { self.core.raw.destroy_shader_module(*raw, None) };
			}
		}
	}
}

impl ShaderInner {
	/// The parsed WGSL module, parsed now if [`shader`] left it to the first
	/// stage the shader cache lacks.
	fn wgsl(&self) -> Result<&Wgsl, Error> {
		self
			.wgsl
			.get_or_init(|| {
				let (label, source) = self
					.source
					.as_ref()
					.expect("a shader holds its parsed module or its source");
				Wgsl::parse(label, source)
			})
			.as_ref()
			.map_err(Clone::clone)
	}

	/// Where the module of `stage` stands: built, or the one flight every
	/// caller of its `(stage, entry, constants)` key shares, made here when
	/// there is none.
	fn lookup(&self, stage: Stage<'_>) -> Lookup {
		let key = StageKey::new(stage.kind, stage.entry, stage.constants);
		let (flight, made) = {
			let mut modules = self.modules.lock();
			if let Some(flight) = modules.get(&key) {
				if let Some(Ok(raw)) = flight.get() {
					return Lookup::Built(*raw);
				}
				(Arc::clone(flight), false)
			} else {
				let flight = Arc::new(OnceLock::new());
				modules.insert(key.clone(), Arc::clone(&flight));
				(flight, true)
			}
		};
		Lookup::Flight { key, flight, made }
	}

	/// The SPIR-V shader module of `stage` as `lookup` found it: built, or
	/// compiled by the first caller of its flight while the others wait,
	/// so at most once per `(stage, entry, constants)` key, and owned by
	/// this shader until dropped.
	fn land(&self, stage: Stage<'_>, lookup: Lookup) -> Result<vk::ShaderModule, Error> {
		let (key, flight) = match lookup {
			Lookup::Built(raw) => return Ok(raw),
			Lookup::Flight { key, flight, .. } => (key, flight),
		};
		flight
			.get_or_init(|| {
				let result = compile_module(self, stage.kind, stage.entry, stage.constants);
				if result.is_err() {
					// Waiters see this attempt's diagnostic, while later calls may
					// retry.
					let mut modules = self.modules.lock();
					if let hash_map::Entry::Occupied(occupied) = modules.entry(key)
						&& Arc::ptr_eq(occupied.get(), &flight)
					{
						occupied.remove();
					}
				}
				result
			})
			.clone()
	}

	/// The vertex and fragment modules of `desc`'s pipeline. When this call
	/// is the one to compile both, they compile at once: one on the caller,
	/// one on the interactive pool. Else it compiles its own before it
	/// waits on another caller's. The vertex stage's error comes first.
	fn modules(&self, desc: &PipelineDesc<'_, Vulkan>) -> Result<[vk::ShaderModule; 2], Error> {
		let stages = Stage::of(desc);
		let lookups = stages.map(|stage| self.lookup(stage));
		if lookups.iter().all(Lookup::made) {
			let mut built = [None, None];
			stencil_thread::fan_out(
				Qos::Interactive,
				built.iter_mut().zip(stages).zip(lookups),
				|((slot, stage), lookup)| *slot = Some(self.land(stage, lookup)),
			);
			let [vertex, fragment] = built.map(|built| built.expect("fan_out lands every module"));
			return Ok([vertex?, fragment?]);
		}
		let [vertex_stage, fragment_stage] = stages;
		let [vertex, fragment] = lookups;
		if fragment.made() {
			// The vertex module is built or another caller's to compile:
			// the fragment module compiles here before waiting on it.
			let fragment = self.land(fragment_stage, fragment);
			return Ok([self.land(vertex_stage, vertex)?, fragment?]);
		}
		Ok([self.land(vertex_stage, vertex)?, self.land(fragment_stage, fragment)?])
	}

	/// Compiles the modules of `desc`'s pipeline no other caller compiles,
	/// both at once when it is both, without waiting for the others'. A
	/// failure is left to the pipeline's build, which compiles it again and
	/// reports it.
	fn prefetch(&self, desc: &PipelineDesc<'_, Vulkan>) {
		let stages = Stage::of(desc);
		let lookups = stages.map(|stage| self.lookup(stage));
		stencil_thread::fan_out(
			Qos::Interactive,
			stages
				.into_iter()
				.zip(lookups)
				.filter(|(_, lookup)| lookup.made()),
			|(stage, lookup)| {
				let _ = self.land(stage, lookup);
			},
		);
	}
}

/// A module from WGSL source.
pub fn shader(core: &Arc<Core>, label: &str, wgsl: &str) -> Result<Shader, Error> {
	shader_in(core, label, wgsl, cache::dir().map(Cow::Borrowed))
}

/// [`shader`] keeping its translations in `dir`.
fn shader_in(
	core: &Arc<Core>,
	label: &str,
	wgsl: &str,
	dir: Option<Cow<'static, Path>>,
) -> Result<Shader, Error> {
	if core.lost() {
		return Err(Core::gone("shader"));
	}
	let digest = SourceId::of(wgsl);
	let parsed = OnceLock::new();
	let source = if dir
		.as_deref()
		.is_some_and(|dir| translation::validated(digest, dir))
	{
		Some((label.into(), wgsl.into()))
	} else {
		let _ = parsed.set(Ok(Wgsl::parse(label, wgsl)?));
		if let Some(dir) = &dir {
			translation::store_validated(digest, dir);
		}
		None
	};
	Ok(Shader(Arc::new(ShaderInner {
		core: Arc::clone(core),
		dir,
		digest,
		source,
		wgsl: parsed,
		modules: Mutex::default(),
	})))
}

/// A set layout, interned by its entries.
#[derive(Debug)]
pub struct SetLayout {
	/// The set layout.
	pub raw:     vk::DescriptorSetLayout,
	/// Its entries.
	pub entries: Box<[Entry]>,
	/// Per entry: bound with a dynamic offset.
	pub dynamic: Box<[bool]>,
	/// The entries with dynamic offsets, by binding number (Vulkan's order
	/// of dynamic offsets).
	pub order:   Box<[usize]>,
	/// Per entry: its index among the front's dynamic offsets.
	pub front:   Box<[Option<usize>]>,
}

/// Which `entries` take a dynamic offset: those the contract binds with
/// one, then, for following a stream's region without a descriptor set per
/// region, uniform and storage entries while `uniforms` and `storage` (the
/// set's share of the device's dynamic descriptors) last.
pub fn dynamic_mask(entries: &[Entry], uniforms: u32, storage: u32) -> Vec<bool> {
	let mut mask: Vec<bool> = entries
		.iter()
		.map(|entry| matches!(entry.kind, EntryKind::Uniform { dynamic: true, .. }))
		.collect();
	let mut used_uniforms = mask.iter().filter(|&&dynamic| dynamic).count() as u32;
	let mut used_storage = 0;
	for (dynamic, entry) in mask.iter_mut().zip(entries) {
		match entry.kind {
			EntryKind::Uniform { dynamic: false, .. } if used_uniforms < uniforms => {
				*dynamic = true;
				used_uniforms += 1;
			},
			EntryKind::Storage if used_storage < storage => {
				*dynamic = true;
				used_storage += 1;
			},
			_ => {},
		}
	}
	mask
}

/// The set layout of `entries`, made once per device.
fn set_layout(core: &Core, entries: &[Entry]) -> Result<Arc<SetLayout>, Error> {
	let mut layouts = core.set_layouts.lock();
	if let Some(layout) = layouts.get(entries) {
		return Ok(Arc::clone(layout));
	}
	let share = MAX_GROUPS as u32;
	let dynamic = dynamic_mask(
		entries,
		core.limits.dynamic_uniforms / share,
		core.limits.dynamic_storage / share,
	);
	let bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = entries
		.iter()
		.zip(&dynamic)
		.map(|(entry, &dynamic)| {
			vk::DescriptorSetLayoutBinding::default()
				.binding(entry.binding)
				.descriptor_type(conv::descriptor(entry.kind, dynamic))
				.descriptor_count(1)
				.stage_flags(conv::stages(entry.stages))
		})
		.collect();
	let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
	// SAFETY: `info` is complete.
	let raw = unsafe { core.raw.create_descriptor_set_layout(&info, None) }
		.map_err(|e| core.error("creating a set layout", e))?;
	let mut order: Vec<usize> = (0..entries.len()).filter(|&at| dynamic[at]).collect();
	order.sort_by_key(|&at| entries[at].binding);
	let mut fronts = 0;
	let front = entries
		.iter()
		.map(|entry| {
			matches!(entry.kind, EntryKind::Uniform { dynamic: true, .. }).then(|| {
				fronts += 1;
				fronts - 1
			})
		})
		.collect();
	let layout = Arc::new(SetLayout {
		raw,
		entries: entries.into(),
		dynamic: dynamic.into(),
		order: order.into(),
		front,
	});
	layouts.insert(entries.into(), Arc::clone(&layout));
	Ok(layout)
}

/// A pipeline layout.
#[derive(Clone, Debug)]
pub struct Layout(pub Arc<LayoutInner>);

/// What a [`Layout`] is.
pub struct LayoutInner {
	core:     Arc<Core>,
	/// The pipeline layout.
	pub raw:  vk::PipelineLayout,
	/// The set layout of each group.
	pub sets: Vec<Arc<SetLayout>>,
}

impl std::fmt::Debug for LayoutInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Layout")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for LayoutInner {
	fn drop(&mut self) {
		// SAFETY: every pipeline of the layout holds it, so they are gone.
		unsafe { self.core.raw.destroy_pipeline_layout(self.raw, None) };
	}
}

/// A pipeline layout of `desc`'s groups.
pub fn layout(core: &Arc<Core>, desc: &LayoutDesc<'_>) -> Result<Layout, Error> {
	if core.lost() {
		return Err(Core::gone("layout"));
	}
	let sets = desc
		.groups
		.iter()
		.map(|entries| set_layout(core, entries))
		.collect::<Result<Vec<_>, _>>()?;
	let count = |uniform: bool| {
		sets
			.iter()
			.flat_map(|set| set.entries.iter().zip(&*set.dynamic))
			.filter(|(entry, dynamic)| {
				**dynamic && matches!(entry.kind, EntryKind::Uniform { .. }) == uniform
			})
			.count() as u32
	};
	if count(true) > core.limits.dynamic_uniforms || count(false) > core.limits.dynamic_storage {
		return Err(Error::Gpu(stencil_i18n::tr!(
			"error.layout_more_dynamic_buffers_than_the_device_binds",
			detail = desc.label.to_string()
		)));
	}
	let vertex_textures = desc
		.groups
		.iter()
		.flat_map(|group| group.iter())
		.any(|entry| matches!(entry.kind, EntryKind::Texture { .. }) && entry.stages.vertex());
	if vertex_textures {
		core.vertex_textures.store(true, Ordering::Release);
	}
	let raws: Vec<vk::DescriptorSetLayout> = sets.iter().map(|set| set.raw).collect();
	let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&raws);
	// SAFETY: the set layouts are live.
	let raw = unsafe { core.raw.create_pipeline_layout(&info, None) }
		.map_err(|e| core.error(&format!("layout {}", desc.label), e))?;
	core.name(raw, desc.label);
	Ok(Layout(Arc::new(LayoutInner { core: Arc::clone(core), raw, sets })))
}

/// A render pipeline.
#[derive(Clone, Debug)]
pub struct Pipeline(pub Arc<PipelineInner>);

/// What a [`Pipeline`] is.
pub struct PipelineInner {
	core:       Arc<Core>,
	/// The pipeline.
	pub raw:    vk::Pipeline,
	/// Its layout.
	pub layout: Layout,
}

impl std::fmt::Debug for PipelineInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Pipeline")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for PipelineInner {
	fn drop(&mut self) {
		// SAFETY: every submission that named it held it and ran.
		unsafe { self.core.raw.destroy_pipeline(self.raw, None) };
	}
}

/// The SPIR-V module of entry point `entry` of `stage` ([`spv_options`]),
/// from the shader's cache folder when it holds it.
fn compile_module(
	shader: &ShaderInner,
	stage: ShaderStage,
	entry: &str,
	constants: &[(&str, f64)],
) -> Result<vk::ShaderModule, Error> {
	let core = &*shader.core;
	let options = spv_options(core);
	let dir = shader.dir.as_deref();
	let key = dir.map(|_| translation::stage_key(shader.digest, stage, entry, constants, &options));
	let kept = dir
		.zip(key)
		.and_then(|(dir, key)| translation::load_stage(key, dir));
	let words = if let Some(words) = kept {
		words
	} else {
		let words = translate(shader.wgsl()?, &options, stage, entry, constants)?;
		if let Some((dir, key)) = dir.zip(key) {
			translation::store_stage(key, dir, &words);
		}
		words
	};
	let create = vk::ShaderModuleCreateInfo::default().code(&words);
	// SAFETY: `words` is a SPIR-V module naga wrote, now or when it was kept
	// (a kept entry holds exactly the words naga wrote: its length and
	// checksum match).
	unsafe { core.raw.create_shader_module(&create, None) }
		.map_err(|e| core.error(&format!("shader module `{entry}`"), e))
}

/// The options SPIR-V is written with for `core`'s device, wgpu's on
/// Vulkan: out-of-range indices read the last element (`Restrict`), loops
/// are bounded, the y flip is the viewport's. Indices into buffers are
/// unchecked on MoltenVK, whose lengths ([`APPLE`]) would move valid ones.
fn spv_options(core: &Core) -> spv::Options<'static> {
	let mut flags = spv::WriterFlags::FORCE_POINT_SIZE;
	if core.vendor != QUALCOMM {
		flags |= spv::WriterFlags::LABEL_VARYINGS;
	}
	if cfg!(debug_assertions) {
		flags |= spv::WriterFlags::DEBUG;
	}
	let lang_version = match core.version {
		v if v >= vk::API_VERSION_1_3 => (1, 6),
		v if v >= vk::API_VERSION_1_2 => (1, 5),
		_ => (1, 3),
	};
	spv::Options {
		lang_version,
		flags,
		bounds_check_policies: BoundsCheckPolicies {
			index:         BoundsCheckPolicy::Restrict,
			buffer:        if core.vendor == APPLE {
				BoundsCheckPolicy::Unchecked
			} else {
				BoundsCheckPolicy::Restrict
			},
			image_load:    BoundsCheckPolicy::Restrict,
			binding_array: BoundsCheckPolicy::Unchecked,
		},
		force_loop_bounding: true,
		// `@group(g) @binding(b)` is set `g`, binding `b`.
		fake_missing_bindings: true,
		..spv::Options::default()
	}
}

/// The SPIR-V of `wgsl`'s `entry` for `stage` with its overrides at
/// `constants`, written with `options`.
fn translate(
	wgsl: &Wgsl,
	options: &spv::Options<'_>,
	stage: ShaderStage,
	entry: &str,
	constants: &[(&str, f64)],
) -> Result<Vec<u32>, Error> {
	let (module, info) = wgsl.stage(stage, entry, constants)?;
	let pipeline = spv::PipelineOptions { shader_stage: stage, entry_point: entry.to_owned() };
	spv::write_vec(&module, &info, options, Some(&pipeline)).map_err(|e| {
		Error::Gpu(stencil_i18n::tr!(
			"error.shader_entry_point",
			entry = entry.to_string(),
			e = e.to_string()
		))
	})
}

/// Builds the shader modules [`pipeline`] of `desc` needs that no other
/// caller builds, so that a batch's builds, called after every pipeline's
/// prefetch, are left with `vkCreateGraphicsPipelines` alone. Nothing on a
/// lost device.
pub fn prefetch(core: &Core, desc: &PipelineDesc<'_, Vulkan>) {
	if !core.lost() {
		desc.shader.0.prefetch(desc);
	}
}

/// A render pipeline, compiled before it returns. Its two shader modules,
/// when neither is built, build at once.
pub fn pipeline(core: &Arc<Core>, desc: &PipelineDesc<'_, Vulkan>) -> Result<Pipeline, Error> {
	if core.lost() {
		return Err(Core::gone("pipeline"));
	}
	let [vertex, fragment] = desc.shader.0.modules(desc)?;
	let raw = build(core, desc, vertex, fragment)?;
	core.name(raw, desc.label);
	Ok(Pipeline(Arc::new(PipelineInner {
		core: Arc::clone(core),
		raw,
		layout: desc.layout.clone(),
	})))
}

/// The pipeline of `desc` with its two stages' modules.
fn build(
	core: &Core,
	desc: &PipelineDesc<'_, Vulkan>,
	vertex: vk::ShaderModule,
	fragment: vk::ShaderModule,
) -> Result<vk::Pipeline, Error> {
	let entry = |name: &str| {
		CString::new(name).map_err(|_| {
			Error::Gpu(stencil_i18n::tr!("error.entry_point_name", name = name.to_string()))
		})
	};
	let (vertex_name, fragment_name) = (entry(desc.vertex)?, entry(desc.fragment)?);
	let stages = [
		vk::PipelineShaderStageCreateInfo::default()
			.stage(vk::ShaderStageFlags::VERTEX)
			.module(vertex)
			.name(&vertex_name),
		vk::PipelineShaderStageCreateInfo::default()
			.stage(vk::ShaderStageFlags::FRAGMENT)
			.module(fragment)
			.name(&fragment_name),
	];
	let buffers: Vec<vk::VertexInputBindingDescription> = desc
		.buffers
		.iter()
		.enumerate()
		.map(|(slot, layout)| vk::VertexInputBindingDescription {
			binding:    slot as u32,
			stride:     layout.stride,
			input_rate: conv::step(layout.step),
		})
		.collect();
	let attributes: Vec<vk::VertexInputAttributeDescription> = desc
		.buffers
		.iter()
		.enumerate()
		.flat_map(|(slot, layout)| {
			layout
				.attributes
				.iter()
				.map(move |attribute| vk::VertexInputAttributeDescription {
					location: attribute.location,
					binding:  slot as u32,
					format:   conv::vertex_format(attribute.format),
					offset:   attribute.offset,
				})
		})
		.collect();
	let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
		.vertex_binding_descriptions(&buffers)
		.vertex_attribute_descriptions(&attributes);
	let assembly =
		vk::PipelineInputAssemblyStateCreateInfo::default().topology(conv::topology(desc.topology));
	let viewport = vk::PipelineViewportStateCreateInfo::default()
		.viewport_count(1)
		.scissor_count(1);
	// The viewport flips y, so counterclockwise in clip space stays
	// counterclockwise.
	let raster = vk::PipelineRasterizationStateCreateInfo::default()
		.polygon_mode(vk::PolygonMode::FILL)
		.cull_mode(conv::cull(desc.cull))
		.front_face(vk::FrontFace::COUNTER_CLOCKWISE)
		.line_width(1.0);
	let multisample = vk::PipelineMultisampleStateCreateInfo::default()
		.rasterization_samples(conv::samples(desc.samples))
		.alpha_to_coverage_enable(desc.alpha_to_coverage);
	let depth_state = desc.depth.map(|depth| {
		vk::PipelineDepthStencilStateCreateInfo::default()
			.depth_test_enable(true)
			.depth_write_enable(depth.write)
			.depth_compare_op(conv::compare(depth.compare))
	});
	let blend = desc.blend.map_or_else(
		|| vk::PipelineColorBlendAttachmentState::default().blend_enable(false),
		|blend| {
			vk::PipelineColorBlendAttachmentState::default()
				.blend_enable(true)
				.src_color_blend_factor(conv::factor(blend.color[0]))
				.dst_color_blend_factor(conv::factor(blend.color[1]))
				.color_blend_op(vk::BlendOp::ADD)
				.src_alpha_blend_factor(conv::factor(blend.alpha[0]))
				.dst_alpha_blend_factor(conv::factor(blend.alpha[1]))
				.alpha_blend_op(vk::BlendOp::ADD)
		},
	);
	let blends = [blend.color_write_mask(vk::ColorComponentFlags::RGBA)];
	let color_blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
	let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
	let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
	let format = conv::format(desc.format, core.depth_format);
	let depth_format = desc.depth.map(|_| core.depth_format);
	let formats = [format];
	let mut rendering = vk::PipelineRenderingCreateInfo::default()
		.color_attachment_formats(&formats)
		.depth_attachment_format(depth_format.unwrap_or(vk::Format::UNDEFINED));
	let mut info = vk::GraphicsPipelineCreateInfo::default()
		.stages(&stages)
		.vertex_input_state(&vertex_input)
		.input_assembly_state(&assembly)
		.viewport_state(&viewport)
		.rasterization_state(&raster)
		.multisample_state(&multisample)
		.color_blend_state(&color_blend)
		.dynamic_state(&dynamic)
		.layout(desc.layout.0.raw);
	if let Some(depth_state) = &depth_state {
		info = info.depth_stencil_state(depth_state);
	}
	if core.rendering.is_some() {
		info = info.push_next(&mut rendering);
	} else {
		let key = pass::pipeline_key(format, desc.samples, depth_format);
		info = info.render_pass(core.render_pass(&key)?.raw).subpass(0);
	}
	let start = std::time::Instant::now();
	// SAFETY: `info` and everything it points to is complete and alive.
	let built = unsafe {
		core
			.raw
			.create_graphics_pipelines(core.pipeline_cache, &[info], None)
	};
	match built {
		Ok(pipelines) => {
			core.cache.built(start.elapsed());
			Ok(pipelines[0])
		},
		Err((pipelines, e)) => {
			for pipeline in pipelines.into_iter().filter(|p| *p != vk::Pipeline::null()) {
				// SAFETY: nothing uses the pipeline.
				unsafe { core.raw.destroy_pipeline(pipeline, None) };
			}
			Err(core.error(&format!("pipeline {}", desc.label), e))
		},
	}
}

/// What a group holds for one entry.
#[derive(Debug)]
enum Held {
	/// Bytes of a buffer.
	Buffer { buffer: Buffer, offset: u64, size: u64 },
	/// Bytes of the region a stream was last written in; `slot` is its index
	/// among the group's streams.
	Stream { slot: usize, offset: u64, size: u64 },
	/// A texture.
	Texture(Texture),
	/// A sampler.
	Sampler(Sampler),
}

/// A descriptor set for one combination of stream memory and regions, freed
/// once no work reads it.
pub struct Set {
	core:    Arc<Core>,
	pool:    vk::DescriptorPool,
	/// The set.
	pub raw: vk::DescriptorSet,
	/// Per stream: its memory's id and, where the entry is not dynamic, the
	/// region the set points at.
	key:     SmallVec<[(u64, u64); 4]>,
	_rings:  SmallVec<[Arc<RingBuffer>; 4]>,
}

impl std::fmt::Debug for Set {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Set")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for Set {
	fn drop(&mut self) {
		self.core.free_set(self.pool, self.raw);
	}
}

/// The resources of one group, bound together.
#[derive(Clone, Debug)]
pub struct Bindings(pub Arc<BindingsInner>);

/// What [`Bindings`] are.
pub struct BindingsInner {
	core:    Arc<Core>,
	layout:  Arc<SetLayout>,
	held:    Vec<Held>,
	streams: SmallVec<[Arc<StreamShared>; 4]>,
	/// The one set, without streams.
	fixed:   Option<(vk::DescriptorPool, vk::DescriptorSet)>,
	/// Sets following the streams, most recent last.
	sets:    Mutex<Vec<Arc<Set>>>,
}

impl std::fmt::Debug for BindingsInner {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Bindings")
			.field("held", &self.held)
			.finish_non_exhaustive()
	}
}

impl Drop for BindingsInner {
	fn drop(&mut self) {
		if let Some((pool, set)) = self.fixed {
			self.core.free_set(pool, set);
		}
	}
}

/// What a bind reads: the set, its dynamic offsets, and the set to hold
/// until the GPU ran the bind when it follows streams.
pub type Resolved = (vk::DescriptorSet, SmallVec<[u32; 8]>, Option<Arc<Set>>);

/// Finds an entry matching `matches` in `items` (checking the MRU tail first),
/// moves an earlier hit to the back, and returns `true` when found (leaving
/// the matching entry at `items.last()`).
fn promote_mru<T>(items: &mut Vec<T>, matches: impl Fn(&T) -> bool) -> bool {
	if items.last().is_some_and(&matches) {
		return true;
	}
	let earlier = items.len().saturating_sub(1);
	let Some(at) = items[..earlier].iter().rposition(matches) else {
		return false;
	};
	let item = items.remove(at);
	items.push(item);
	true
}

impl BindingsInner {
	/// Writes the descriptors of `set` for streams in `views`.
	fn write(&self, set: vk::DescriptorSet, views: &[StreamView]) {
		let mut buffers = Vec::with_capacity(self.held.len());
		let mut images = Vec::with_capacity(self.held.len());
		for (at, held) in self.held.iter().enumerate() {
			match held {
				Held::Buffer { buffer, offset, size } => buffers.push(vk::DescriptorBufferInfo {
					buffer: buffer.0.raw,
					offset: *offset,
					range:  *size,
				}),
				Held::Stream { slot, offset, size } => {
					let view = &views[*slot];
					let base = if self.layout.dynamic[at] {
						0
					} else {
						view.base
					};
					buffers.push(vk::DescriptorBufferInfo {
						buffer: view.ring.raw,
						offset: base + offset,
						range:  *size,
					});
				},
				Held::Texture(texture) => images.push(vk::DescriptorImageInfo {
					sampler:      vk::Sampler::null(),
					image_view:   texture.0.view,
					image_layout: texture.0.rest,
				}),
				Held::Sampler(sampler) => images.push(vk::DescriptorImageInfo {
					sampler:      sampler.0.raw,
					image_view:   vk::ImageView::null(),
					image_layout: vk::ImageLayout::UNDEFINED,
				}),
			}
		}
		let (mut next_buffer, mut next_image) = (0, 0);
		let writes: Vec<vk::WriteDescriptorSet<'_>> = self
			.held
			.iter()
			.zip(self.layout.entries.iter().zip(&*self.layout.dynamic))
			.map(|(held, (entry, &dynamic))| {
				let write = vk::WriteDescriptorSet::default()
					.dst_set(set)
					.dst_binding(entry.binding)
					.descriptor_type(conv::descriptor(entry.kind, dynamic));
				match held {
					Held::Buffer { .. } | Held::Stream { .. } => {
						next_buffer += 1;
						write.buffer_info(std::slice::from_ref(&buffers[next_buffer - 1]))
					},
					Held::Texture(_) | Held::Sampler(_) => {
						next_image += 1;
						write.image_info(std::slice::from_ref(&images[next_image - 1]))
					},
				}
			})
			.collect();
		// SAFETY: the set is this one's alone and no submitted work reads it
		// yet; every resource it names is live and held.
		unsafe { self.core.raw.update_descriptor_sets(&writes, &[]) };
	}

	/// The set and dynamic offsets a bind with the contract's dynamic
	/// `offsets` reads, following each stream to its current region.
	pub fn resolve(&self, offsets: &[u32]) -> Result<Resolved, Error> {
		self.resolve_cached(offsets, None)
	}

	/// Like [`Self::resolve`], skipping the [`Arc::clone`] of the retained
	/// [`Set`] when the resolved handle already equals `already_bound`
	/// (already held by the caller's command buffer).
	pub(super) fn resolve_cached(
		&self,
		offsets: &[u32],
		already_bound: Option<vk::DescriptorSet>,
	) -> Result<Resolved, Error> {
		let layout = &self.layout;
		let views: SmallVec<[StreamView; 4]> =
			self.streams.iter().map(|stream| stream.view()).collect();
		let (raw, follow) = if let Some((_, set)) = self.fixed {
			(set, None)
		} else {
			let key: SmallVec<[(u64, u64); 4]> = self
				.held
				.iter()
				.enumerate()
				.filter_map(|(at, held)| match held {
					Held::Stream { slot, .. } => {
						let view = &views[*slot];
						Some((view.ring.id, if layout.dynamic[at] { 0 } else { view.base }))
					},
					_ => None,
				})
				.collect();
			let mut sets = self.sets.lock();
			if promote_mru(&mut sets, |set| set.key == key)
				&& let Some(last) = sets.last()
			{
				let raw = last.raw;
				let follow = (already_bound != Some(raw)).then(|| Arc::clone(last));
				(raw, follow)
			} else {
				// Sets of memory a stream has left are of no more use.
				sets.retain(|set| set.key.iter().zip(&key).all(|(old, new)| old.0 == new.0));
				let (pool, raw) = self.core.allocate_set(layout.raw)?;
				self.write(raw, &views);
				let set = Arc::new(Set {
					core: Arc::clone(&self.core),
					pool,
					raw,
					key,
					_rings: views.iter().map(|view| Arc::clone(&view.ring)).collect(),
				});
				sets.push(Arc::clone(&set));
				(raw, Some(set))
			}
		};
		let dynamic = layout
			.order
			.iter()
			.map(|&at| {
				let front = layout.front[at]
					.and_then(|k| offsets.get(k))
					.copied()
					.unwrap_or(0);
				let base = match &self.held[at] {
					Held::Stream { slot, .. } => views[*slot].base as u32,
					_ => 0,
				};
				front + base
			})
			.collect();
		Ok((raw, dynamic, follow))
	}
}

/// The resources of group `group` of `layout`.
pub fn bindings(
	core: &Arc<Core>,
	layout: &Layout,
	group: u32,
	binds: &[Bind<'_, Vulkan>],
) -> Result<Bindings, Error> {
	if core.lost() {
		return Err(Core::gone("bindings"));
	}
	let Some(set_layout) = layout.0.sets.get(group as usize) else {
		return Err(Error::Gpu(stencil_i18n::tr!(
			"error.the_layout_has_no_group",
			group = group.to_string()
		)));
	};
	let mut streams = SmallVec::new();
	let held = binds
		.iter()
		.map(|bind| match bind {
			Bind::Buffer { source: Source::Buffer(buffer), offset, size } => {
				Held::Buffer { buffer: (*buffer).clone(), offset: *offset, size: *size }
			},
			Bind::Buffer { source: Source::Stream(stream), offset, size } => {
				streams.push(stream.shared());
				Held::Stream { slot: streams.len() - 1, offset: *offset, size: *size }
			},
			Bind::Texture(texture) => Held::Texture((*texture).clone()),
			Bind::Sampler(sampler) => Held::Sampler((*sampler).clone()),
		})
		.collect();
	let mut inner = BindingsInner {
		core: Arc::clone(core),
		layout: Arc::clone(set_layout),
		held,
		streams,
		fixed: None,
		sets: Mutex::default(),
	};
	if inner.streams.is_empty() {
		let (pool, set) = core.allocate_set(set_layout.raw)?;
		inner.write(set, &[]);
		inner.fixed = Some((pool, set));
	}
	Ok(Bindings(Arc::new(inner)))
}

#[cfg(test)]
mod tests {
	use ash::vk::{ImageLayout as I, ImageUsageFlags as U};
	use naga::ShaderStage;

	use super::{
		StageKey, ZeroFillPlan, constant_bits, dynamic_mask, promote_mru, texture_plan,
		zero_fill_plan,
	};
	use crate::gpu::{Entry, EntryKind, Stages, Uses, vulkan::memory::Purpose};

	fn memory_purpose_is_transient(purpose: Purpose) -> bool {
		purpose == Purpose::Transient
	}

	const fn entry(binding: u32, kind: EntryKind) -> Entry {
		Entry { binding, stages: Stages::Both, kind }
	}

	#[test]
	fn transient_attachments_get_lazy_memory_and_rest_as_attachments() {
		let (usage, purpose, rest) = texture_plan(Uses::TARGET | Uses::TRANSIENT, false);
		assert_eq!(usage, U::COLOR_ATTACHMENT | U::TRANSIENT_ATTACHMENT);
		assert!(memory_purpose_is_transient(purpose));
		assert_eq!(rest, I::COLOR_ATTACHMENT_OPTIMAL);
		let (usage, purpose, rest) = texture_plan(Uses::TARGET | Uses::TRANSIENT, true);
		assert_eq!(usage, U::DEPTH_STENCIL_ATTACHMENT | U::TRANSIENT_ATTACHMENT);
		assert!(memory_purpose_is_transient(purpose));
		assert_eq!(rest, I::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
	}

	#[test]
	fn textures_rest_where_they_are_used_most() {
		let canvas = Uses::TARGET | Uses::SAMPLED | Uses::COPY_SRC | Uses::COPY_DST;
		let (usage, purpose, rest) = texture_plan(canvas, false);
		assert_eq!(usage, U::COLOR_ATTACHMENT | U::SAMPLED | U::TRANSFER_SRC | U::TRANSFER_DST);
		assert!(!memory_purpose_is_transient(purpose));
		assert_eq!(rest, I::SHADER_READ_ONLY_OPTIMAL);
		assert_eq!(texture_plan(Uses::TARGET | Uses::COPY_SRC, false).2, I::COLOR_ATTACHMENT_OPTIMAL);
		assert_eq!(
			texture_plan(Uses::SAMPLED | Uses::COPY_DST, false).2,
			I::SHADER_READ_ONLY_OPTIMAL
		);
		assert_eq!(texture_plan(Uses::COPY_SRC | Uses::COPY_DST, false).2, I::GENERAL);
	}

	#[test]
	fn dynamic_offsets_go_to_the_contract_first_then_to_streams_within_the_share() {
		let main = [
			entry(0, EntryKind::Uniform { size: 64, dynamic: true }),
			entry(1, EntryKind::Storage),
			entry(2, EntryKind::Storage),
			entry(3, EntryKind::Storage),
			entry(4, EntryKind::Texture { array: true, filterable: true }),
			entry(6, EntryKind::Sampler),
		];
		assert_eq!(dynamic_mask(&main, 2, 2), [true, true, true, false, false, false]);
		assert_eq!(dynamic_mask(&main, 4, 4), [true, true, true, true, false, false]);
		// The contract's dynamic entries stay dynamic past the share.
		assert_eq!(dynamic_mask(&main, 0, 0), [true, false, false, false, false, false]);
		let model =
			[entry(0, EntryKind::Uniform { size: 64, dynamic: false }), entry(1, EntryKind::Storage)];
		assert_eq!(dynamic_mask(&model, 2, 1), [true, true]);
		assert_eq!(dynamic_mask(&model, 0, 1), [false, true]);
	}

	#[test]
	fn a_shader_the_cache_knows_builds_from_kept_spirv_and_fails_as_before() {
		use super::{super::instance, Shader, Stage, shader_in, spv_options};
		use crate::gpu::{
			types::InstanceDesc,
			vulkan::{Device, translation},
		};

		const SOURCE: &str = "
			override LIFT: f32 = 0.0;
			@vertex fn vs(@builtin(vertex_index) v: u32) -> @builtin(position) vec4f {
				return vec4f(f32(v), LIFT, 0.0, 1.0);
			}
		";
		let Some(adapter) = instance::adapters(InstanceDesc::default())
			.into_iter()
			.next()
		else {
			return; // No Vulkan driver installed.
		};
		// A folder of this test's own: the process's shader cache folder stays
		// unset.
		let dir = std::env::temp_dir().join(format!("stencil-spirv-cache-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		let folder = || Some(std::borrow::Cow::Owned(dir.clone()));
		let device = Device::open(&adapter, Default::default()).unwrap();
		let core = device.core();
		// Built as pipelines build them: the shader owns (and destroys) its
		// modules.
		let module = |shader: &Shader, entry, constants| {
			let stage = Stage { kind: ShaderStage::Vertex, entry, constants };
			shader.0.land(stage, shader.0.lookup(stage))
		};
		let lifted: &[(&str, f64)] = &[("LIFT", 0.5)];
		let first = shader_in(core, "first", SOURCE, folder()).unwrap();
		assert!(first.0.source.is_none(), "an unknown source parses as the shader is made");
		module(&first, "vs", lifted).unwrap();
		// The entries are written in the background.
		let digest = translation::SourceId::of(SOURCE);
		let stage =
			translation::stage_key(digest, ShaderStage::Vertex, "vs", lifted, &spv_options(core));
		let kept =
			|| translation::validated(digest, &dir) && translation::load_stage(stage, &dir).is_some();
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
		while !kept() && std::time::Instant::now() < deadline {
			std::thread::sleep(std::time::Duration::from_millis(10));
		}
		assert!(kept(), "the source's mark and the stage's SPIR-V are kept");

		let again = shader_in(core, "again", SOURCE, folder()).unwrap();
		assert!(again.0.wgsl.get().is_none(), "a known source waits to parse");
		module(&again, "vs", lifted).unwrap();
		assert!(again.0.wgsl.get().is_none(), "a kept stage builds without parsing");
		// What the cache lacks parses then, and fails as it did.
		assert!(module(&again, "missing", &[]).is_err());
		assert!(module(&again, "vs", &[("SINK", 1.0)]).is_err());
		assert!(matches!(again.0.wgsl.get(), Some(Ok(_))));
		// A damaged entry is translated anew.
		let path = stage.path(&dir);
		let mut bytes = std::fs::read(&path).unwrap();
		*bytes.last_mut().unwrap() ^= 1;
		std::fs::write(&path, bytes).unwrap();
		let fresh = shader_in(core, "fresh", SOURCE, folder()).unwrap();
		module(&fresh, "vs", lifted).unwrap();
		assert!(matches!(fresh.0.wgsl.get(), Some(Ok(_))), "a damaged stage parses");
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
		while !kept() && std::time::Instant::now() < deadline {
			std::thread::sleep(std::time::Duration::from_millis(10));
		}
		assert!(kept(), "the stage is kept again");
		drop((first, again, fresh, device));
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn stage_key_normalizes_negative_zero_order_and_duplicates() {
		assert_eq!(constant_bits(-0.0), constant_bits(0.0));
		assert_ne!(constant_bits(0.0), constant_bits(1.0));

		let a = StageKey::new(ShaderStage::Fragment, "fs", &[("B", 2.0), ("A", -0.0)]);
		let b = StageKey::new(ShaderStage::Fragment, "fs", &[("A", 0.0), ("B", 2.0)]);
		assert_eq!(a, b);
		assert_eq!(stencil_hash::hash(&a), stencil_hash::hash(&b));

		// Duplicate constant names keep the last value (matching Wgsl::stage).
		let dup = StageKey::new(ShaderStage::Fragment, "fs", &[("A", 9.0), ("B", 2.0), ("A", -0.0)]);
		assert_eq!(dup, b);

		// Different stage or entry point yields a distinct key.
		let vs = StageKey::new(ShaderStage::Vertex, "fs", &[("A", 0.0), ("B", 2.0)]);
		let other = StageKey::new(ShaderStage::Fragment, "fs_alt", &[("A", 0.0), ("B", 2.0)]);
		assert_ne!(a, vs);
		assert_ne!(a, other);
	}

	#[test]
	fn zero_fill_plan_avoids_heap_allocations_for_every_size() {
		assert_eq!(zero_fill_plan(0), ZeroFillPlan::Empty);
		assert_eq!(zero_fill_plan(1), ZeroFillPlan::CopySmall(1));
		assert_eq!(zero_fill_plan(3), ZeroFillPlan::CopySmall(3));
		assert_eq!(zero_fill_plan(4), ZeroFillPlan::FillWhole);
		assert_eq!(zero_fill_plan(4 * 1024 * 1024), ZeroFillPlan::FillWhole);
		assert_eq!(zero_fill_plan(5), ZeroFillPlan::FillAndTail { aligned: 4, tail: 1 });
		assert_eq!(zero_fill_plan(7), ZeroFillPlan::FillAndTail { aligned: 4, tail: 3 });
		assert_eq!(zero_fill_plan(1026), ZeroFillPlan::FillAndTail { aligned: 1024, tail: 2 });
	}

	#[test]
	fn promote_mru_hits_tail_first_and_moves_earlier_hits_to_back() {
		let mut items = vec![10, 20, 30];
		// Tail hit keeps order intact.
		assert!(promote_mru(&mut items, |&x| x == 30));
		assert_eq!(items, [10, 20, 30]);
		// Earlier hit moves to back.
		assert!(promote_mru(&mut items, |&x| x == 10));
		assert_eq!(items, [20, 30, 10]);
		// Miss leaves order unchanged.
		assert!(!promote_mru(&mut items, |&x| x == 99));
		assert_eq!(items, [20, 30, 10]);
		// Empty vec misses cleanly.
		let mut empty: Vec<i32> = Vec::new();
		assert!(!promote_mru(&mut empty, |&x| x == 1));
	}
}
