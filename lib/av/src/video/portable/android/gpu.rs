use std::{mem::MaybeUninit, ptr::NonNull, sync::Arc};

use glow::HasContext;
use ndk_sys as ffi;

use super::{Result, admit_dimensions, avc, egl::Egl, error};

const TEXTURE_EXTERNAL_OES: u32 = 0x8d65;

const VERTEX: &str = r"#version 300 es
void main() {
    vec2 corner = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);
    gl_Position = vec4(corner, 0.0, 1.0);
}";

// Hardware buffer row zero is the top row. Put it at framebuffer y=0 so
// glReadPixels returns it first. gl_FragCoord already includes the half texel.
const FRAGMENT: &str = r"#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision highp float;
uniform highp samplerExternalOES frame;
uniform vec4 crop;
out vec4 color;
void main() {
    vec2 uv = (crop.xy + gl_FragCoord.xy) * crop.zw;
    color = vec4(texture(frame, uv).rgb, 1.0);
}";

pub(super) struct Gpu {
	egl:   Egl,
	crop:  glow::UniformLocation,
	size:  (i32, i32),
	input: ([i32; 4], (u32, u32)),
}

fn check(gl: &glow::Context, operation: &str) -> Result<()> {
	// SAFETY: the worker keeps this context current throughout conversion.
	let code = unsafe { gl.get_error() };
	if code != glow::NO_ERROR {
		return Err(error(format_args!("{operation}: GL error {code:#x}")));
	}
	Ok(())
}

impl Gpu {
	pub(super) fn new() -> Result<Self> {
		let egl = Egl::new()?;
		let gl = egl.gl();
		// SAFETY: Egl made this GLES 3 context current. All handles are created
		// here and used only on this worker, before the context is dropped.
		let crop = unsafe {
			let program = gl.create_program().map_err(error)?;
			for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
				let shader = gl.create_shader(kind).map_err(error)?;
				gl.shader_source(shader, source);
				gl.compile_shader(shader);
				if !gl.get_shader_compile_status(shader) {
					return Err(error(gl.get_shader_info_log(shader)));
				}
				gl.attach_shader(program, shader);
				gl.delete_shader(shader);
			}
			gl.link_program(program);
			if !gl.get_program_link_status(program) {
				return Err(error(gl.get_program_info_log(program)));
			}
			gl.use_program(Some(program));
			let framebuffer = gl.create_framebuffer().map_err(error)?;
			let color = gl.create_renderbuffer().map_err(error)?;
			gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
			gl.bind_renderbuffer(glow::RENDERBUFFER, Some(color));
			gl.framebuffer_renderbuffer(
				glow::FRAMEBUFFER,
				glow::COLOR_ATTACHMENT0,
				glow::RENDERBUFFER,
				Some(color),
			);
			check(gl, "setting up RGBA conversion")?;
			gl.get_uniform_location(program, "crop")
				.ok_or_else(|| error("missing crop uniform"))?
		};
		Ok(Self { egl, crop, size: (0, 0), input: Default::default() })
	}

	fn resize(&mut self, width: i32, height: i32) -> Result<()> {
		let gl = self.egl.gl();
		// SAFETY: our framebuffer and its color renderbuffer remain bound. The
		// viewport query writes exactly two integers.
		unsafe {
			let mut max = [0; 2];
			gl.get_parameter_i32_slice(glow::MAX_VIEWPORT_DIMS, &mut max);
			if width > max[0] || height > max[1] {
				return Err(error(format_args!("viewport too large: {width}x{height}")));
			}
			self.size = (0, 0);
			gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width, height);
			gl.viewport(0, 0, width, height);
			check(gl, "allocating RGBA target")?;
			let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
			if status != glow::FRAMEBUFFER_COMPLETE {
				return Err(error(format_args!("incomplete RGBA framebuffer: {status:#x}")));
			}
		}
		self.size = (width, height);
		Ok(())
	}

	/// # Safety
	/// The caller must hold the acquired image owning `buffer` until return.
	pub(super) unsafe fn read(
		&mut self,
		buffer: NonNull<ffi::AHardwareBuffer>,
		crop: ffi::AImageCropRect,
		codec_crop: &avc::CodecCrop,
	) -> Result<(u32, u32, Arc<[u8]>)> {
		let mut desc = MaybeUninit::uninit();
		// SAFETY: the image keeps buffer live; describe fills the whole
		// descriptor.
		let desc = unsafe {
			ffi::AHardwareBuffer_describe(buffer.as_ptr(), desc.as_mut_ptr());
			desc.assume_init()
		};
		let rect = [crop.left, crop.top, crop.right, crop.bottom];
		let extent = (desc.width, desc.height);
		let [left, top, right, bottom] = codec_crop.private_rect(rect, extent).ok_or_else(|| {
			error(format_args!(
				"invalid image {crop:?}, codec {codec_crop:?} for AHardwareBuffer {desc:?}"
			))
		})?;
		let (width, height) = (right - left, bottom - top);
		admit_dimensions(width as u32, height as u32)?;
		if self.input != (rect, extent) || self.size != (width, height) {
			tracing::debug!(
				message = format_args!(
					"decoder AHardwareBuffer {}x{}, crop={crop:?}, codec_crop={codec_crop:?}, \
					 resolved=[{left}, {top}, {right}, {bottom}] ({width}x{height})",
					desc.width, desc.height
				)
			);
			self.input = (rect, extent);
		}
		if self.size != (width, height) {
			self.resize(width, height)?;
		}

		let len = width as usize * height as usize * 4;
		// SAFETY: zero is valid for every u8. Glow requires initialized bytes.
		let mut pixels = unsafe { Arc::<[u8]>::new_zeroed_slice(len).assume_init() };
		let gl = self.egl.gl();
		// SAFETY: the context is current and buffer remains acquired through
		// synchronous readback. Default pack alignment (4) adds no RGBA padding,
		// and the admitted dimensions match the destination exactly.
		unsafe {
			let texture = gl.create_texture().map_err(error)?;
			gl.bind_texture(TEXTURE_EXTERNAL_OES, Some(texture));
			let result = self.egl.bind_image(buffer).and_then(|()| {
				gl.uniform_4_f32(
					Some(&self.crop),
					left as f32,
					top as f32,
					1.0 / desc.width as f32,
					1.0 / desc.height as f32,
				);
				gl.draw_arrays(glow::TRIANGLES, 0, 3);
				gl.read_pixels(
					0,
					0,
					width,
					height,
					glow::RGBA,
					glow::UNSIGNED_BYTE,
					glow::PixelPackData::Slice(Arc::get_mut(&mut pixels)),
				);
				check(gl, "sampling decoder image")
			});
			// A failed readback need not have waited for the draw. Deleting the
			// bound texture also unbinds it and releases the EGLImage sibling.
			if result.is_err() {
				gl.finish();
			}
			gl.delete_texture(texture);
			result?;
		}
		Ok((width as u32, height as u32, pixels))
	}
}
