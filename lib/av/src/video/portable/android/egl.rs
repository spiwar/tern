use std::{
	ffi::{CStr, c_void},
	mem::transmute,
	panic::{AssertUnwindSafe, catch_unwind},
	ptr::NonNull,
};

use glow::HasContext;
use khronos_egl as egl;
use ndk_sys::AHardwareBuffer;
use stencil_gfx::gpu::gl::Offscreen;

use super::{Result, error};

const NATIVE_BUFFER_ANDROID: egl::Enum = 0x3140;
const TEXTURE_EXTERNAL_OES: u32 = 0x8d65;

type NativeBuffer = unsafe extern "system" fn(*const AHardwareBuffer) -> egl::EGLClientBuffer;
type CreateImage = unsafe extern "system" fn(
	egl::EGLDisplay,
	egl::EGLContext,
	egl::Enum,
	egl::EGLClientBuffer,
	*const egl::Int,
) -> egl::EGLImage;
type DestroyImage = unsafe extern "system" fn(egl::EGLDisplay, egl::EGLImage) -> egl::Boolean;
type ImageTarget = unsafe extern "system" fn(u32, egl::EGLImage);

pub(super) struct Egl {
	gl:            glow::Context,
	offscreen:     Offscreen,
	native_buffer: NativeBuffer,
	create_image:  CreateImage,
	destroy_image: DestroyImage,
	image_target:  ImageTarget,
}

impl Egl {
	pub(super) fn new() -> Result<Self> {
		let offscreen = Offscreen::open().map_err(error)?;
		// glow panics on missing or malformed GL_VERSION rather than returning an
		// error.
		let gl = catch_unwind(AssertUnwindSafe(|| {
			// SAFETY: an OpenGL ES 3 context is current on this thread, and EGL
			// hands out its GL entry points by name.
			unsafe { glow::Context::from_loader_function_cstr(|name| offscreen.proc_address(name)) }
		}))
		.map_err(|_| error("failed to load GLES 3"))?;
		if !gl
			.supported_extensions()
			.contains("GL_OES_EGL_image_external")
		{
			return Err(error("missing GL_OES_EGL_image_external"));
		}
		let load = |name: &CStr| {
			let address = offscreen.proc_address(name);
			if address.is_null() {
				Err(error(format!("missing {}", name.to_string_lossy())))
			} else {
				Ok(address)
			}
		};
		// SAFETY: each signature matches the named Android, KHR or OES entry
		// point. The owning display and current context outlive their use.
		let (native_buffer, create_image, destroy_image, image_target) = unsafe {
			(
				transmute::<*const c_void, NativeBuffer>(load(c"eglGetNativeClientBufferANDROID")?),
				transmute::<*const c_void, CreateImage>(load(c"eglCreateImageKHR")?),
				transmute::<*const c_void, DestroyImage>(load(c"eglDestroyImageKHR")?),
				transmute::<*const c_void, ImageTarget>(load(c"glEGLImageTargetTexture2DOES")?),
			)
		};
		Ok(Self { gl, offscreen, native_buffer, create_image, destroy_image, image_target })
	}

	pub(super) const fn gl(&self) -> &glow::Context {
		&self.gl
	}

	/// # Safety
	/// The caller holds the acquired image through sampling and has bound an
	/// external texture in this current context.
	pub(super) unsafe fn bind_image(&self, buffer: NonNull<AHardwareBuffer>) -> Result<()> {
		let display = self.offscreen.display();
		let failed = |name: &str| error(format!("{name} failed: {:?}", self.offscreen.last_error()));
		// SAFETY: the acquired image keeps its hardware buffer alive.
		let client = unsafe { (self.native_buffer)(buffer.as_ptr()) };
		if client.is_null() {
			return Err(failed("eglGetNativeClientBufferANDROID"));
		}
		let attributes = [egl::IMAGE_PRESERVED, egl::TRUE as egl::Int, egl::NONE];
		// SAFETY: native buffers require EGL_NO_CONTEXT; the client buffer and
		// terminated attributes remain live throughout the import.
		let image = unsafe {
			(self.create_image)(
				display,
				egl::NO_CONTEXT,
				NATIVE_BUFFER_ANDROID,
				client,
				attributes.as_ptr(),
			)
		};
		if image == egl::NO_IMAGE {
			return Err(failed("eglCreateImageKHR"));
		}
		// SAFETY: the bound texture becomes an EGLImage sibling, retaining its
		// storage after we destroy the handle, even before the draw is submitted.
		let destroyed = unsafe {
			(self.image_target)(TEXTURE_EXTERNAL_OES, image);
			(self.destroy_image)(display, image)
		};
		if destroyed != egl::TRUE {
			return Err(failed("eglDestroyImageKHR"));
		}
		// SAFETY: the decoder context is still current on this thread.
		let status = unsafe { self.gl.get_error() };
		if status != glow::NO_ERROR {
			return Err(error(format!("glEGLImageTargetTexture2DOES failed: {status:#x}")));
		}
		Ok(())
	}
}
