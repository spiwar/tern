use std::ptr::{self, NonNull};

use ndk::native_window::NativeWindow;
use ndk_sys as ffi;

use super::{
	super::FramePosition, Result, RgbaFrame, admit_dimensions, avc, error, gpu::Gpu,
	yuv420_8bit_to_rgba8,
};

const YUV: i32 = ffi::AIMAGE_FORMATS::AIMAGE_FORMAT_YUV_420_888.0 as i32;
const YV12: i32 = i32::from_le_bytes(*b"YV12");

fn check(status: ffi::media_status_t) -> Result<()> {
	if status != ffi::media_status_t::AMEDIA_OK {
		return Err(error(format_args!("image reader status {}", status.0)));
	}
	Ok(())
}

pub(super) struct Reader {
	handle: NonNull<ffi::AImageReader>,
	gpu:    Option<Box<Gpu>>,
	logged: bool,
}

impl Drop for Reader {
	fn drop(&mut self) {
		// SAFETY: the reader owns this handle, and acquired images never escape
		// frame().
		unsafe { ffi::AImageReader_delete(self.handle.as_ptr()) };
	}
}

impl Reader {
	pub(super) fn new(width: u32, height: u32, private: bool) -> Result<Self> {
		let gpu = if private {
			Some(Box::new(Gpu::new()?))
		} else {
			None
		};
		let mut reader = ptr::null_mut();
		// SAFETY: dimensions were admitted by the decoder; the out pointer is
		// writable. PRIVATE buffers are only sampled, never CPU-locked.
		check(unsafe {
			if private {
				ffi::AImageReader_newWithUsage(
					width as i32,
					height as i32,
					ffi::AIMAGE_FORMATS::AIMAGE_FORMAT_PRIVATE.0 as i32,
					ffi::AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE.0,
					2,
					&mut reader,
				)
			} else {
				ffi::AImageReader_new(width as i32, height as i32, YUV, 2, &mut reader)
			}
		})?;
		let handle = NonNull::new(reader).ok_or_else(|| error("missing image reader"))?;
		Ok(Self { handle, gpu, logged: false })
	}

	pub(super) fn is_private(&self) -> bool {
		self.gpu.is_some()
	}

	pub(super) fn window(&self) -> Result<NativeWindow> {
		let mut window = ptr::null_mut();
		// SAFETY: self keeps the reader and its borrowed window alive while we
		// acquire a reference.
		unsafe {
			check(ffi::AImageReader_getWindow(self.handle.as_ptr(), &mut window))?;
			let ptr = NonNull::new(window).ok_or_else(|| error("missing decoder surface"))?;
			Ok(NativeWindow::clone_from_ptr(ptr))
		}
	}

	pub(super) fn frame(
		&mut self,
		position: FramePosition,
		bt709: bool,
		full: bool,
	) -> Result<Option<RgbaFrame>> {
		let mut ptr = ptr::null_mut();
		// SAFETY: the reader is live; acquisition writes an owned image on
		// success.
		let status = unsafe { ffi::AImageReader_acquireNextImage(self.handle.as_ptr(), &mut ptr) };
		if status == ffi::media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
			return Ok(None);
		}
		check(status)?;
		let image = Image(NonNull::new(ptr).ok_or_else(|| error("missing output image"))?);
		let mut crop = ffi::AImageCropRect { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: image owns the acquired buffer and crop is writable.
		check(unsafe { ffi::AImage_getCropRect(ptr, &mut crop) })?;
		if crop.left < 0 || crop.top < 0 || crop.right <= crop.left || crop.bottom <= crop.top {
			return Err(error(format_args!("invalid image crop: {crop:?}")));
		}
		let width = (crop.right - crop.left) as u32;
		let height = (crop.bottom - crop.top) as u32;
		admit_dimensions(width, height)?;
		if let Some(gpu) = &mut self.gpu {
			let mut buffer = ptr::null_mut();
			// SAFETY: image is live and the out pointer is writable.
			check(unsafe { ffi::AImage_getHardwareBuffer(ptr, &mut buffer) })?;
			let buffer = NonNull::new(buffer).ok_or_else(|| error("missing hardware buffer"))?;
			// SAFETY: image retains the borrowed buffer until synchronous readback
			// ends.
			let pixels = unsafe { gpu.read(buffer, crop) }?;
			if !self.logged {
				tracing::info!(width, height, "Android AVC first GPU frame read back");
				self.logged = true;
			}
			return Ok(Some(RgbaFrame { width, height, pixels, position }));
		}
		let (mut format, mut planes) = (0, 0);
		// SAFETY: image owns the acquired buffer and both outputs are writable.
		unsafe {
			check(ffi::AImage_getFormat(ptr, &mut format))?;
			check(ffi::AImage_getNumberOfPlanes(ptr, &mut planes))?;
		}
		if !matches!(format, YUV | YV12) || planes != 3 {
			return Err(error(format_args!("invalid YUV image: format={format} planes={planes}")));
		}
		let (w, h) = (width as usize, height as usize);
		let origin = (crop.left as usize, crop.top as usize);
		let chroma = (origin.0 / 2, origin.1 / 2);
		let size = (w.div_ceil(2), h.div_ceil(2));
		let (y, ys, yp) = image.plane(0, origin, (w, h))?;
		let (u, us, up) = image.plane(1, chroma, size)?;
		let (v, vs, vp) = image.plane(2, chroma, size)?;
		if yp != 1 || up != vp || (format == YV12 && up != 1) {
			return Err(error(format_args!("invalid YUV pixel strides: {yp}/{up}/{vp}")));
		}
		let pixels = yuv420_8bit_to_rgba8(w, h, up, bt709, full, y, ys, u, us, v, vs)?;
		Ok(Some(RgbaFrame { width, height, pixels: pixels.into(), position }))
	}
}

struct Image(NonNull<ffi::AImage>);

impl Drop for Image {
	fn drop(&mut self) {
		// SAFETY: this is the sole owner of the acquired image, after all plane
		// borrows ended.
		unsafe { ffi::AImage_delete(self.0.as_ptr()) };
	}
}

impl Image {
	fn plane(
		&self,
		index: i32,
		origin: (usize, usize),
		size: (usize, usize),
	) -> Result<(&[u8], usize, usize)> {
		let image = self.0.as_ptr();
		let (mut row, mut pixel, mut len) = (0, 0, 0);
		let mut data = ptr::null_mut();
		// SAFETY: self owns the image; each out parameter is writable. Check the
		// raw results before borrowing: ndk 0.9's plane_data constructs a slice
		// immediately.
		unsafe {
			check(ffi::AImage_getPlaneRowStride(image, index, &mut row))?;
			check(ffi::AImage_getPlanePixelStride(image, index, &mut pixel))?;
			check(ffi::AImage_getPlaneData(image, index, &mut data, &mut len))?;
		}
		let span = avc::plane_span(data, len, row, pixel, origin, size).ok_or_else(|| {
			error(format_args!(
				"invalid plane {index}: null={} len={len} row={row} pixel={pixel} origin={origin:?} \
				 size={size:?}",
				data.is_null()
			))
		})?;
		// SAFETY: the NDK lends the plane until image deletion. The non-null byte
		// span fits the reported positive i32 length and is borrowed only for
		// self's lifetime.
		let bytes = unsafe { std::slice::from_raw_parts(data.add(span.start), span.len()) };
		Ok((bytes, row as usize, pixel as usize))
	}
}
