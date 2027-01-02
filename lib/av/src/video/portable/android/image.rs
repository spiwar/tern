use std::{
	cell::RefCell,
	ffi::c_void,
	ptr::{self, NonNull},
	rc::Rc,
	sync::atomic::{AtomicUsize, Ordering},
};

use ndk::native_window::NativeWindow;
use ndk_sys as ffi;

use super::{Result, RgbaFrame, admit_dimensions, avc, error, gpu::Gpu, yuv420_8bit_to_rgba8};

static NEXT_TOKEN: AtomicUsize = AtomicUsize::new(1);
static LISTENERS: parking_lot::Mutex<Vec<(usize, flume::Sender<()>)>> =
	parking_lot::const_mutex(Vec::new());

fn check(status: ffi::media_status_t) -> Result<()> {
	if status != ffi::media_status_t::AMEDIA_OK {
		return Err(error(format_args!("image reader status {}", status.0)));
	}
	Ok(())
}

extern "C" fn image_available(context: *mut c_void, _: *mut ffi::AImageReader) {
	if let Some((_, wake)) = LISTENERS
		.lock()
		.iter()
		.find(|(token, _)| *token == context.addr())
	{
		let _ = wake.try_send(());
	}
}

pub(super) struct Reader {
	raw:                   NonNull<ffi::AImageReader>,
	token:                 usize,
	gpu:                   Option<Rc<RefCell<Gpu>>>,
	logged:                bool,
	pub(super) codec_crop: avc::CodecCrop,
	pub(super) ready:      flume::Receiver<()>,
}

impl Drop for Reader {
	fn drop(&mut self) {
		LISTENERS.lock().retain(|(token, _)| *token != self.token);
		// SAFETY: the reader owns this handle, and acquired images never escape
		// frame(). A queued callback can only look up the retired token.
		unsafe {
			ffi::AImageReader_setImageListener(self.raw.as_ptr(), ptr::null_mut());
			ffi::AImageReader_delete(self.raw.as_ptr());
		}
	}
}

impl Reader {
	pub(super) fn new(
		width: u32,
		height: u32,
		private: bool,
		gpu_cache: &mut Option<Rc<RefCell<Gpu>>>,
	) -> Result<Self> {
		let gpu = if private {
			if gpu_cache.is_none() {
				*gpu_cache = Some(Rc::new(RefCell::new(Gpu::new()?)));
			}
			gpu_cache.clone()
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
				ffi::AImageReader_new(
					width as i32,
					height as i32,
					ffi::AIMAGE_FORMATS::AIMAGE_FORMAT_YUV_420_888.0 as i32,
					2,
					&mut reader,
				)
			}
		})?;
		let raw = NonNull::new(reader).ok_or_else(|| error("missing image reader"))?;
		let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
		let (wake, ready) = flume::bounded(1);
		let reader =
			Self { raw, token, gpu, logged: false, codec_crop: avc::CodecCrop::default(), ready };
		LISTENERS.lock().push((token, wake));
		let mut listener = ffi::AImageReader_ImageListener {
			context:          ptr::without_provenance_mut(token),
			onImageAvailable: Some(image_available),
		};
		// SAFETY: the live reader copies the listener; its context is an opaque
		// integer, never dereferenced, even if a callback outlives the reader.
		check(unsafe { ffi::AImageReader_setImageListener(raw.as_ptr(), &mut listener) })?;
		Ok(reader)
	}

	pub(super) fn is_private(&self) -> bool {
		self.gpu.is_some()
	}

	pub(super) fn window(&self) -> Result<NativeWindow> {
		let mut window = ptr::null_mut();
		// SAFETY: self keeps the reader and its borrowed window alive while we
		// acquire a reference.
		unsafe {
			check(ffi::AImageReader_getWindow(self.raw.as_ptr(), &mut window))?;
			let ptr = NonNull::new(window).ok_or_else(|| error("missing decoder surface"))?;
			Ok(NativeWindow::clone_from_ptr(ptr))
		}
	}

	pub(super) fn frame(
		&mut self,
		pts_secs: f64,
		bt709: bool,
		full: bool,
	) -> Result<Option<RgbaFrame>> {
		let mut ptr = ptr::null_mut();
		// SAFETY: the reader is live; acquisition writes an owned image on
		// success.
		let status = unsafe { ffi::AImageReader_acquireNextImage(self.raw.as_ptr(), &mut ptr) };
		if status == ffi::media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
			return Ok(None);
		}
		check(status)?;
		let image = Image(NonNull::new(ptr).ok_or_else(|| error("missing output image"))?);
		let mut crop = ffi::AImageCropRect { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: image owns the acquired buffer and crop is writable.
		check(unsafe { ffi::AImage_getCropRect(ptr, &mut crop) })?;
		if let Some(gpu) = &self.gpu {
			let mut buffer = ptr::null_mut();
			// SAFETY: image is live and the out pointer is writable.
			check(unsafe { ffi::AImage_getHardwareBuffer(ptr, &mut buffer) })?;
			let buffer = NonNull::new(buffer).ok_or_else(|| error("missing hardware buffer"))?;
			// SAFETY: image retains the borrowed buffer until synchronous readback
			// ends.
			let (width, height, pixels) =
				unsafe { gpu.borrow_mut().read(buffer, crop, &self.codec_crop) }?;
			if !self.logged {
				tracing::info!(width, height, "Android AVC first GPU frame read back");
				self.logged = true;
			}
			return Ok(Some(RgbaFrame { width, height, pixels, pts_secs }));
		}
		let (mut format, mut planes) = (0, 0);
		// SAFETY: image owns the acquired buffer and all outputs point to
		// initialized locals.
		unsafe {
			check(ffi::AImage_getFormat(ptr, &mut format))?;
			check(ffi::AImage_getNumberOfPlanes(ptr, &mut planes))?;
		}
		if !matches!(format, avc::YUV_420_888 | avc::YV12) || planes != 3 {
			return Err(error(format_args!(
				"invalid YUV image: format={format} planes={planes} crop={crop:?}"
			)));
		}
		let (mut y_pixel, mut u_pixel, mut v_pixel) = (0, 0, 0);
		// SAFETY: image owns the acquired buffer and the plane indices are valid.
		unsafe {
			check(ffi::AImage_getPlanePixelStride(ptr, 0, &mut y_pixel))?;
			check(ffi::AImage_getPlanePixelStride(ptr, 1, &mut u_pixel))?;
			check(ffi::AImage_getPlanePixelStride(ptr, 2, &mut v_pixel))?;
		}
		let Some((width, height, chroma_pixel)) = avc::yuv420_geometry(
			format,
			planes,
			(crop.left, crop.top, crop.right, crop.bottom),
			y_pixel,
			u_pixel,
			v_pixel,
		) else {
			return Err(error(format_args!(
				"invalid YUV image: format={format} planes={planes} crop={crop:?} pixel \
				 strides={y_pixel}/{u_pixel}/{v_pixel}"
			)));
		};
		admit_dimensions(width, height)?;
		let (w, h) = (width as usize, height as usize);
		let origin = (crop.left as usize, crop.top as usize);
		let chroma = (origin.0 / 2, origin.1 / 2);
		let size = (w.div_ceil(2), h.div_ceil(2));
		let (y, ys) = image.plane(0, origin, (w, h), 1)?;
		let (u, us) = image.plane(1, chroma, size, chroma_pixel)?;
		let (v, vs) = image.plane(2, chroma, size, chroma_pixel)?;
		let pixels = yuv420_8bit_to_rgba8(w, h, chroma_pixel, bt709, full, y, ys, u, us, v, vs)?;
		Ok(Some(RgbaFrame { width, height, pixels: pixels.into(), pts_secs }))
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
	/// Plane `index` of `image` from the crop's `origin` (`pixel`: bytes
	/// between its samples), and its row stride.
	fn plane(
		&self,
		index: i32,
		origin: (usize, usize),
		size: (usize, usize),
		pixel: usize,
	) -> Result<(&[u8], usize)> {
		let image = self.0.as_ptr();
		let (mut row, mut len) = (0, 0);
		let mut data = ptr::null_mut();
		// SAFETY: self owns the image; each out parameter is writable. Check the
		// raw results before borrowing: ndk 0.9's plane_data constructs a slice
		// immediately.
		unsafe {
			check(ffi::AImage_getPlaneRowStride(image, index, &mut row))?;
			check(ffi::AImage_getPlaneData(image, index, &mut data, &mut len))?;
		}
		let span = avc::plane_span(data, len, row, pixel as i32, origin, size).ok_or_else(|| {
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
		Ok((bytes, row as usize))
	}
}
