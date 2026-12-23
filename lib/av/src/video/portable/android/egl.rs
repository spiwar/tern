//! The decoder worker's private GLES context and Android native-buffer import.

use std::{ffi::c_void, mem::transmute, ptr::NonNull};

use glow::HasContext;
use khronos_egl as egl;
use ndk_sys::AHardwareBuffer;

use super::{Result, error};

const NATIVE_BUFFER_ANDROID: egl::Enum = 0x3140;
const TEXTURE_EXTERNAL_OES: u32 = 0x8d65;

type Instance = egl::DynamicInstance<egl::EGL1_4>;
type Proc = extern "system" fn();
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

struct Current {
	lib:     Instance,
	display: egl::Display,
	context: egl::Context,
	surface: Option<egl::Surface>,
}

impl Current {
	fn new() -> Result<Self> {
		// SAFETY: Android's system EGL library has no initializer preconditions.
		let lib = unsafe { Instance::load_required_from_filename("libEGL.so") }.map_err(error)?;
		if lib.get_current_context().is_some() {
			return Err(error("decoder thread already has an EGL context"));
		}
		// SAFETY: Android's default display needs no native display object.
		let display = unsafe { lib.get_display(egl::DEFAULT_DISPLAY) }
			.ok_or_else(|| error("no default EGL display"))?;
		lib.initialize(display).map_err(error)?;
		let extensions = lib
			.query_string(Some(display), egl::EXTENSIONS)
			.map_err(error)?;
		let extensions = extensions.to_str().map_err(error)?;
		for required in ["EGL_ANDROID_image_native_buffer", "EGL_KHR_image_base"] {
			if !extensions
				.split_ascii_whitespace()
				.any(|ext| ext == required)
			{
				return Err(error(format!("missing {required}")));
			}
		}
		lib.bind_api(egl::OPENGL_ES_API).map_err(error)?;
		let attributes = [
			egl::RENDERABLE_TYPE,
			egl::OPENGL_ES3_BIT,
			egl::SURFACE_TYPE,
			egl::PBUFFER_BIT,
			egl::NONE,
		];
		let config = lib
			.choose_first_config(display, &attributes)
			.map_err(error)?
			.ok_or_else(|| error("no GLES 3 pbuffer configuration"))?;
		let context = lib
			.create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE])
			.map_err(error)?;
		let mut current = Self { lib, display, context, surface: None };
		// Rendering goes to an FBO; the pbuffer only makes the context current.
		let attributes = [egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE];
		let surface = current
			.lib
			.create_pbuffer_surface(display, config, &attributes)
			.map_err(error)?;
		current.surface = Some(surface);
		current
			.lib
			.make_current(display, Some(surface), Some(surface), Some(context))
			.map_err(error)?;
		Ok(current)
	}
}

impl Drop for Current {
	fn drop(&mut self) {
		if self.lib.get_current_context() == Some(self.context) {
			let _ = self.lib.make_current(self.display, None, None, None);
		}
		if let Some(surface) = self.surface {
			let _ = self.lib.destroy_surface(self.display, surface);
		}
		let _ = self.lib.destroy_context(self.display, self.context);
		// Never terminate Android's process-wide display: the renderer shares it.
	}
}

pub(super) struct Egl {
	gl:            glow::Context,
	current:       Current,
	_gles:         libloading::Library,
	native_buffer: NativeBuffer,
	create_image:  CreateImage,
	destroy_image: DestroyImage,
	image_target:  ImageTarget,
}

impl Egl {
	pub(super) fn new() -> Result<Self> {
		let current = Current::new()?;
		// EGL 1.4 need not resolve core GLES functions through eglGetProcAddress.
		// SAFETY: Android's GLES library has no initializer preconditions. It
		// stays loaded until after the current context and its GL dispatch table
		// drop.
		let gles = unsafe { libloading::Library::new("libGLESv3.so") }.map_err(error)?;
		// glow panics on missing or malformed GL_VERSION rather than returning an
		// error.
		let gl = std::panic::catch_unwind(|| {
			// SAFETY: a GLES 3 context is current and the library exports its core
			// ABI.
			unsafe {
				glow::Context::from_loader_function_cstr(|name| {
					gles
						.get::<*const c_void>(name.to_bytes_with_nul())
						.map_or(std::ptr::null(), |symbol| *symbol)
				})
			}
		})
		.map_err(|_| error("failed to load GLES 3"))?;
		if !gl
			.supported_extensions()
			.contains("GL_OES_EGL_image_external")
		{
			return Err(error("missing GL_OES_EGL_image_external"));
		}
		let load = |name: &str| {
			current
				.lib
				.get_proc_address(name)
				.ok_or_else(|| error(format!("missing {name}")))
		};
		// SAFETY: each signature matches the named Android, KHR or OES entry
		// point. The owning EGL library and current context outlive their use.
		let (native_buffer, create_image, destroy_image, image_target) = unsafe {
			(
				transmute::<Proc, NativeBuffer>(load("eglGetNativeClientBufferANDROID")?),
				transmute::<Proc, CreateImage>(load("eglCreateImageKHR")?),
				transmute::<Proc, DestroyImage>(load("eglDestroyImageKHR")?),
				transmute::<Proc, ImageTarget>(load("glEGLImageTargetTexture2DOES")?),
			)
		};
		Ok(Self {
			gl,
			current,
			_gles: gles,
			native_buffer,
			create_image,
			destroy_image,
			image_target,
		})
	}

	pub(super) const fn gl(&self) -> &glow::Context {
		&self.gl
	}

	/// # Safety
	/// The caller holds the acquired image through sampling and has bound an
	/// external texture in this current context.
	pub(super) unsafe fn bind_image(&self, buffer: NonNull<AHardwareBuffer>) -> Result<()> {
		let display = self.current.display.as_ptr();
		let failed = |name: &str| error(format!("{name} failed: {:?}", self.current.lib.get_error()));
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
