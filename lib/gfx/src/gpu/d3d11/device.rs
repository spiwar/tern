//! The device ([`Device`]): what every handle of it shares ([`Shared`]),
//! writes, readback, submission and device removal.

use std::{
	sync::{
		Arc, Weak,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use parking_lot::{Mutex, MutexGuard};
use windows::{
	Win32::{
		Foundation::{E_OUTOFMEMORY, HWND},
		Graphics::{
			Direct3D11::{
				D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
				D3D11_MESSAGE, D3D11_MESSAGE_SEVERITY_CORRUPTION, D3D11_MESSAGE_SEVERITY_ERROR,
				D3D11_MESSAGE_SEVERITY_WARNING, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
				ID3D11Device1, ID3D11InfoQueue, ID3D11Texture2D,
			},
			Dxgi::{
				Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC},
				DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
				DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
				DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1,
				IDXGIAdapter3, IDXGIFactory2,
			},
		},
	},
	core::{HRESULT, Interface},
};

use super::{
	Direct3D11,
	commands::{Commands, Pool},
	context::{Backlog, Immediate},
	pipeline::{self, Layout, Pipeline, Shader},
	resources::{self, Bindings, Buffer, Sampler, Texture},
	stopwatch::Stopwatch,
	stream::{self, Stream},
	surface::{self, Drawable, Surface},
};
use crate::gpu::{
	backend,
	faults::Faults,
	types::{
		Bind, BufferDesc, BufferUses, Caps, Error, LayoutDesc, PipelineDesc, SamplerDesc,
		SurfaceTarget, TextureDesc, TextureWrite,
	},
};

/// The errors that mean the device is gone, each with what it means.
const REMOVALS: [(HRESULT, &str); 4] = [
	(DXGI_ERROR_DEVICE_REMOVED, "the GPU was removed, disabled or its driver updated"),
	(DXGI_ERROR_DEVICE_HUNG, "the GPU hung on badly formed or too long work"),
	(DXGI_ERROR_DEVICE_RESET, "the GPU was reset by badly formed work"),
	(DXGI_ERROR_DRIVER_INTERNAL_ERROR, "the driver failed"),
];

/// How long after one answer [`Shared::check_later`] asks the system again.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// Optional driver and factory capabilities detected when opening a device.
pub(super) struct Features {
	pub offsetting:              bool,
	pub partial_constant_update: bool,
	pub tearing:                 bool,
	/// WARP can map buffers with raw views.
	pub mapped_storage:          bool,
	/// This device runs on Microsoft's WARP software adapter.
	pub warp:                    bool,
}

/// A courier can lose the device presenting the last frame before idle.
/// Keep only weak references to the windows waiting for that news.
#[derive(Debug, Default)]
struct Loss {
	reason: Option<String>,
	wakes:  Vec<Weak<dyn Fn() + Send + Sync>>,
}

/// What a device and every resource of it share.
#[derive(Debug)]
pub(super) struct Shared {
	pub device: ID3D11Device1,
	pub adapter: IDXGIAdapter1,
	/// The factory of `adapter`, which makes swapchains for it.
	pub factory: IDXGIFactory2,
	/// The immediate context. Submissions call [`Self::drain`] on admission;
	/// waits and readbacks use [`Self::lock`] to drain before accessing it.
	pub immediate: Mutex<Immediate>,
	/// Texture and buffer writes waiting for the context. Never wait for the
	/// context or call the driver while holding this lock.
	writes: Mutex<Pending>,
	pub caps: Caps,
	/// The driver binds windows of constant buffers
	/// (`*SetConstantBuffers1`).
	pub offsetting: bool,
	/// The driver updates ranges of constant buffers (`UpdateSubresource1`).
	pub partial_constant_update: bool,
	/// Presents may tear (`DXGI_FEATURE_PRESENT_ALLOW_TEARING`).
	pub tearing: bool,
	/// WARP accepted a mapped buffer with a raw shader resource view.
	pub mapped_storage: bool,
	warp: bool,
	pub faults: Arc<Faults>,
	commands: Arc<Pool>,
	/// The debug layer's messages, under validation.
	pub messages: Option<ID3D11InfoQueue>,
	lost: AtomicBool,
	loss: Mutex<Loss>,
	/// When [`Self::check_later`] may ask again; `None` while it is asking.
	next_check: Mutex<Option<Instant>>,
	/// Answers for the system in [`Self::removal_reason`].
	#[cfg(test)]
	test_reason: std::sync::OnceLock<fn() -> HRESULT>,
}

impl Shared {
	/// A device's shared state.
	pub(super) fn new(
		device: ID3D11Device1,
		adapter: IDXGIAdapter1,
		factory: IDXGIFactory2,
		immediate: Immediate,
		caps: Caps,
		features: Features,
		faults: Arc<Faults>,
		messages: Option<ID3D11InfoQueue>,
	) -> Self {
		let Features { offsetting, partial_constant_update, tearing, mapped_storage, warp } =
			features;
		Self {
			device,
			adapter,
			factory,
			immediate: Mutex::new(immediate),
			writes: Mutex::default(),
			caps,
			offsetting,
			partial_constant_update,
			tearing,
			mapped_storage,
			warp,
			faults,
			commands: Arc::default(),
			messages,
			lost: AtomicBool::new(false),
			loss: Mutex::default(),
			next_check: Mutex::new(Some(Instant::now())),
			#[cfg(test)]
			test_reason: std::sync::OnceLock::new(),
		}
	}

	/// Locks the immediate context after the writes queued so far, which it
	/// applies first, in the order they were made: what the caller replays,
	/// copies or waits for under the lock follows them.
	pub(super) fn lock(&self) -> MutexGuard<'_, Immediate> {
		let mut immediate = self.immediate.lock();
		self.drain(&mut immediate, false);
		immediate
	}

	/// Take a batch only *after* locking the context: no other drain or
	/// submission can overtake it. While the driver works, writers can fill
	/// one more bounded batch. Only the scheduled job clears its own flag.
	fn drain(&self, immediate: &mut Immediate, scheduled: bool) -> bool {
		let mut pending = self.writes.lock();
		if scheduled {
			pending.scheduled = false;
		}
		pending.held = 0;
		let writes = std::mem::take(&mut pending.writes);
		drop(pending);
		let any = !writes.is_empty();
		for (write, bytes) in writes {
			if self.gone() {
				break;
			}
			write.apply(self, immediate, &bytes);
		}
		any
	}

	/// The error of `what` failing with `error`; a removal loses the
	/// device.
	pub(super) fn error(&self, what: &str, error: &windows::core::Error) -> Error {
		let code = error.code();
		if REMOVALS.iter().any(|(removal, _)| *removal == code) {
			self.lose();
			return Error::Gpu(stencil_i18n::tr!(
				"error.the_direct3d_11_device_is_lost",
				what = what.to_string(),
				error = error.to_string()
			));
		}
		if code == E_OUTOFMEMORY {
			Error::OutOfMemory(format!("{what}: {error}"))
		} else {
			Error::Gpu(format!("{what}: {error}"))
		}
	}

	/// `made`, once `result` says the call that filled it succeeded.
	pub(super) fn made<T>(
		&self,
		what: &str,
		result: windows::core::Result<()>,
		made: Option<T>,
	) -> Result<T, Error> {
		result.map_err(|error| self.error(what, &error))?;
		made.ok_or_else(|| {
			Error::Gpu(stencil_i18n::tr!("error.the_driver_returned_nothing", what = what.to_string()))
		})
	}

	/// Raises `what` failing with `error`, where no caller takes an error
	/// (a removal is raised once, as it loses the device).
	pub(super) fn raise(&self, what: &str, error: &windows::core::Error) {
		let error = self.error(what, error);
		if !self.gone() {
			self.faults.raise(error);
		}
	}

	/// Whether the device is known lost.
	pub(super) fn gone(&self) -> bool {
		self.lost.load(Ordering::Acquire)
	}

	/// An error once the device is lost: every call returns at once.
	pub(super) fn live(&self) -> Result<(), Error> {
		if self.gone() {
			return Err(Error::Gpu(
				stencil_i18n::tr!("error.the_direct3d_11_device_is_lost_3").into_owned(),
			));
		}
		Ok(())
	}

	/// The final event-query fallback could not prove completion. Stop
	/// accepting further work rather than publishing an unfinished tile or
	/// letting the background lane run arbitrarily far ahead.
	pub(super) fn wait_failed(&self, error: &windows::core::Error) {
		if REMOVALS.iter().any(|(removal, _)| *removal == error.code()) {
			self.lose();
		} else if !self.lost.swap(true, Ordering::AcqRel) {
			self.report_loss(format!("cannot observe completion of submitted work: {error}"));
		}
	}

	/// Why the system removed the device, if it did. The call can block for as
	/// long as the driver resets: never make it on the UI thread.
	fn removal_reason(&self) -> windows::core::Result<()> {
		#[cfg(test)]
		if let Some(reason) = self.test_reason.get() {
			return reason().ok();
		}
		// SAFETY: a device method, free-threaded.
		unsafe { self.device.GetDeviceRemovedReason() }
	}

	/// Asks the system whether it removed the device, which can block
	/// ([`Self::removal_reason`]).
	fn check(&self) -> bool {
		if !self.gone() && self.removal_reason().is_err() {
			self.lose();
		}
		self.gone()
	}

	/// [`Self::check`] on the blocking pool, one at a time and at most once
	/// per [`CHECK_EVERY`]. A removal wakes the windows ([`Self::on_loss`]).
	///
	/// Failing calls lose the device by themselves. This finds a removal that
	/// no call reports, as when the swapchain stops handing out frames and
	/// nothing presents any more.
	fn check_later(self: &Arc<Self>) {
		let mut next = self.next_check.lock();
		if next.is_none_or(|at| Instant::now() < at) {
			return;
		}
		*next = None;
		drop(next);
		let shared = Arc::downgrade(self);
		let started = stencil_thread::blocking::run(stencil_thread::Qos::User, move || {
			if let Some(shared) = shared.upgrade() {
				shared.check();
				shared.rest_check();
			}
		});
		if let Err(error) = started {
			tracing::debug!(%error, "could not check for a lost Direct3D 11 device");
			self.rest_check();
		}
	}

	/// Lets [`Self::check_later`] ask again in [`CHECK_EVERY`].
	fn rest_check(&self) {
		*self.next_check.lock() = Some(Instant::now() + CHECK_EVERY);
	}

	/// Marks the device lost, with the reason the system gives, and raises
	/// it once.
	pub(super) fn lose(&self) {
		if self.lost.swap(true, Ordering::AcqRel) {
			return;
		}
		let reason = match self.removal_reason() {
			Ok(()) => "no reason given".to_owned(),
			Err(error) => {
				let meaning = REMOVALS
					.iter()
					.find(|(removal, _)| *removal == error.code())
					.map_or("", |(_, meaning)| meaning);
				format!("{meaning} ({error})")
			},
		};
		self.report_loss(reason);
	}

	fn report_loss(&self, reason: String) {
		tracing::error!(%reason, "Direct3D 11 device lost");
		self.faults.raise(Error::Gpu(stencil_i18n::tr!(
			"error.the_direct3d_11_device_is_lost_2",
			reason = reason.clone()
		)));
		let wakes = {
			let mut loss = self.loss.lock();
			loss.reason = Some(reason);
			std::mem::take(&mut loss.wakes)
		};
		for wake in wakes.into_iter().filter_map(|wake| wake.upgrade()) {
			wake();
		}
	}

	fn on_loss(&self, wake: &Arc<dyn Fn() + Send + Sync>) {
		let mut loss = self.loss.lock();
		if loss.reason.is_some() {
			drop(loss);
			wake();
		} else {
			loss.wakes.retain(|weak| weak.strong_count() != 0);
			loss.wakes.push(Arc::downgrade(wake));
		}
	}

	/// Logs what the debug layer said since the last call.
	fn log_messages(&self) {
		let Some(queue) = &self.messages else {
			return;
		};
		// SAFETY: the info queue of this device; each message is read into a
		// buffer of the size the first call reports, aligned for the
		// message struct.
		unsafe {
			for index in 0..queue.GetNumStoredMessages() {
				let mut len = 0_usize;
				if queue.GetMessage(index, None, &mut len).is_err() || len == 0 {
					continue;
				}
				let mut storage = vec![0_u64; len.div_ceil(8)];
				let message = storage.as_mut_ptr().cast::<D3D11_MESSAGE>();
				if queue.GetMessage(index, Some(message), &mut len).is_err() {
					continue;
				}
				let message = &*message;
				let text =
					std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength);
				let text = String::from_utf8_lossy(text);
				let text = text.trim_end_matches('\0');
				let severity = message.Severity;
				if severity == D3D11_MESSAGE_SEVERITY_CORRUPTION
					|| severity == D3D11_MESSAGE_SEVERITY_ERROR
				{
					tracing::error!(target: "d3d11", "{text}");
				} else if severity == D3D11_MESSAGE_SEVERITY_WARNING {
					tracing::warn!(target: "d3d11", "{text}");
				} else {
					tracing::debug!(target: "d3d11", "{text}");
				}
			}
			queue.ClearStoredMessages();
		}
	}
}

/// One CPU-readable staging texture, keyed by its exact extent and format.
#[derive(Debug)]
pub(super) struct Readback {
	size:   [u32; 2],
	format: DXGI_FORMAT,
	raw:    ID3D11Texture2D,
}

impl Readback {
	fn new(shared: &Shared, size: [u32; 2], format: DXGI_FORMAT) -> Result<Self, Error> {
		let desc = D3D11_TEXTURE2D_DESC {
			Width:          size[0],
			Height:         size[1],
			MipLevels:      1,
			ArraySize:      1,
			Format:         format,
			SampleDesc:     DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
			Usage:          D3D11_USAGE_STAGING,
			BindFlags:      0,
			CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
			MiscFlags:      0,
		};
		let mut raw = None;
		// SAFETY: a complete description and a valid out slot.
		let result = unsafe { shared.device.CreateTexture2D(&desc, None, Some(&mut raw)) };
		Ok(Self { size, format, raw: shared.made("readback", result, raw)? })
	}
}

/// Bound both the copies and what they keep alive. One full 4096-square
/// RGBA upload (64 MiB each of texels and texture) fits twice. The count
/// also bounds metadata and driver objects for tiny writes.
const MAX_HELD: u64 = 256 * 1024 * 1024;
const MAX_WRITES: usize = 1024;

#[derive(Debug, Default)]
struct Pending {
	writes:    Vec<(Write, Vec<u8>)>,
	/// Copied bytes plus the footprint of each distinct destination.
	held:      u64,
	/// One drain queued on the blocking pool or waiting for the context.
	scheduled: bool,
}

impl Pending {
	/// Returns the write untouched if it won't fit. Even a one-texel patch
	/// can pin a large texture; many patches of one atlas pin it only once.
	fn push(&mut self, write: Write, bytes: &[u8], budget: u64) -> Result<(), Write> {
		let mut held = self.held + bytes.len() as u64;
		let mut count = self.writes.len();
		let mut first = true;
		let mut reuse = None;
		for (index, (old, copy)) in self.writes.iter().enumerate() {
			if write.same_resource(old) {
				first = false;
				if write.covers(old) {
					held -= copy.len() as u64;
					count -= 1;
					if copy.len() == bytes.len() {
						reuse = Some(index);
					}
				}
			}
		}
		if first {
			held += match &write.target {
				Target::Texture(texture) => texture.0.retained,
				Target::Buffer(buffer) => buffer.0.retained,
			};
		}
		if held > budget || count >= MAX_WRITES {
			return Err(write);
		}
		let mut copy = if let Some(index) = reuse {
			let mut copy = self.writes.remove(index).1;
			copy.clear();
			copy
		} else {
			let mut copy = Vec::new();
			if (count == self.writes.len() && self.writes.try_reserve(1).is_err())
				|| copy.try_reserve_exact(bytes.len()).is_err()
			{
				return Err(write);
			}
			copy
		};
		// No read can intervene in this batch. Append, don't replace in
		// place: a later partial overlap must still precede the new write.
		if count < self.writes.len() {
			self
				.writes
				.retain(|(old, _)| !(write.same_resource(old) && write.covers(old)));
		}
		copy.extend_from_slice(bytes);
		self.writes.push((write, copy));
		self.held = held;
		Ok(())
	}
}

#[derive(Debug)]
enum Target {
	Texture(Texture),
	Buffer(Buffer),
}

/// One update: the box addresses texels of a subresource or bytes of a
/// buffer. Its source is copied for staging, borrowed under pressure.
#[derive(Debug)]
struct Write {
	target:      Target,
	subresource: u32,
	region:      D3D11_BOX,
	stride:      u32,
}

impl Write {
	fn same_resource(&self, other: &Self) -> bool {
		match (&self.target, &other.target) {
			(Target::Texture(a), Target::Texture(b)) => Arc::ptr_eq(&a.0, &b.0),
			(Target::Buffer(a), Target::Buffer(b)) => Arc::ptr_eq(&a.0, &b.0),
			_ => false,
		}
	}

	/// Whether this replaces all of `other` on the same resource.
	const fn covers(&self, other: &Self) -> bool {
		self.subresource == other.subresource
			&& self.region.left <= other.region.left
			&& self.region.top <= other.region.top
			&& self.region.right >= other.region.right
			&& self.region.bottom >= other.region.bottom
	}

	/// Writes on the context, whose lock `immediate` is: work replayed
	/// before keeps what it read, Direct3D 11 orders the write before what
	/// is replayed after.
	fn apply(self, shared: &Shared, immediate: &mut Immediate, bytes: &[u8]) {
		use windows::Win32::Graphics::Direct3D11::D3D11_COPY_DISCARD;

		let Self { target, subresource, region, stride } = self;
		let buffer = match target {
			Target::Texture(texture) => {
				// SAFETY: the region lies in the texture (the front checks it)
				// and `bytes` holds every row at `stride`; the call copies them.
				unsafe {
					immediate.context.UpdateSubresource(
						&texture.0.raw,
						subresource,
						Some(&raw const region),
						bytes.as_ptr().cast(),
						stride,
						0,
					);
				}
				return;
			},
			Target::Buffer(buffer) => buffer,
		};
		let start = region.left as usize;
		let end = region.right as usize;
		let raw = buffer.0.raw.as_ref();
		if let Some(shadow) = &buffer.0.shadow {
			let mut shadow = shadow.lock();
			// The bounded update costs an additional context call. Keep
			// the single full upload for one window or a large write.
			let upload = if raw.is_some()
				&& shared.partial_constant_update
				&& shadow.len() > crate::gpu::types::UNIFORM_ALIGN as usize
			{
				let range = resources::constant_range(start..end);
				if range.len() <= shadow.len() / 2 {
					match resources::constant_upload(
						shared,
						&mut immediate.constant_upload,
						range.len() as u32,
					) {
						Ok(upload) => Some((upload, range)),
						Err(_) if shared.gone() => return,
						Err(error) => {
							// The scratch buffer is only an optimization. Upload the
							// full shadow rather than losing this patch on failure.
							tracing::debug!(%error, "using a full constant buffer update");
							None
						},
					}
				} else {
					None
				}
			} else {
				None
			};
			shadow[start..end].copy_from_slice(bytes);
			if let Some(raw) = raw {
				if let Some((upload, range)) = upload {
					let offset = range.start as u32;
					let region = resources::buffer_region(0, range.len() as u32);
					let bytes = &shadow[range];
					// Partial constant updates require DISCARD or NO_OVERWRITE.
					// Discard only the upload buffer, then copy the defined
					// region in order without discarding adjacent constants.
					// SAFETY: both default buffers contain these aligned ranges;
					// the updated shadow provides every byte of the source.
					unsafe {
						immediate.context.UpdateSubresource1(
							upload,
							0,
							Some(&raw const region),
							bytes.as_ptr().cast(),
							0,
							0,
							D3D11_COPY_DISCARD.0 as u32,
						);
						immediate.context.CopySubresourceRegion(
							raw,
							0,
							offset,
							0,
							0,
							upload,
							0,
							Some(&raw const region),
						);
					}
				} else {
					// SAFETY: the shadow holds the entire constant buffer,
					// which the call copies.
					unsafe {
						immediate
							.context
							.UpdateSubresource(raw, 0, None, shadow.as_ptr().cast(), 0, 0);
					}
				}
			}
			return;
		}
		let Some(raw) = raw else {
			return;
		};
		// SAFETY: the region lies in the buffer and `bytes` holds it; the
		// call copies them.
		unsafe {
			immediate.context.UpdateSubresource(
				raw,
				0,
				Some(&raw const region),
				bytes.as_ptr().cast(),
				0,
				0,
			);
		}
	}
}

/// An open device. Cloning is the front's: it shares one.
#[derive(Debug)]
pub struct Device(pub(super) Arc<Shared>);

impl Device {
	pub(in crate::gpu) fn on_loss(&self, wake: &Arc<dyn Fn() + Send + Sync>) {
		self.0.on_loss(wake);
	}

	pub(in crate::gpu) fn gone(&self) -> bool {
		self.0.gone()
	}

	/// Normally just copy, without touching the context. At the soft limit,
	/// schedule a drain even if nobody submits. If staging is exhausted,
	/// apply the write directly in queue order, without another allocation.
	fn defer(&self, write: Write, bytes: &[u8]) -> Result<(), Error> {
		let mut pending = self.0.writes.lock();
		if let Err(write) = pending.push(write, bytes, MAX_HELD) {
			drop(pending);
			self.pressure(Some((write, bytes)));
			return self.0.live();
		}
		if !pending.scheduled
			&& (pending.held >= MAX_HELD / 4 || pending.writes.len() >= MAX_WRITES / 2)
		{
			pending.scheduled = true;
			drop(pending);
			let shared = Arc::downgrade(&self.0);
			if let Err(error) = stencil_thread::blocking::run(stencil_thread::Qos::User, move || {
				if let Some(shared) = shared.upgrade() {
					Self(shared).pressure(None);
				}
			}) {
				// The batch is still queued and subject to the hard limit.
				self.0.writes.lock().scheduled = false;
				tracing::debug!(%error, "could not schedule a Direct3D upload");
			}
		}
		Ok(())
	}

	/// A pressure drain is a submission too: flush it even without a frame,
	/// and subject it to the same bound on work outstanding on the GPU.
	fn pressure(&self, direct: Option<(Write, &[u8])>) {
		let shared = &*self.0;
		let mut immediate = self.throttle();
		let any = shared.drain(&mut immediate, direct.is_none());
		if shared.gone() || (!any && direct.is_none()) {
			return;
		}
		if let Some((write, bytes)) = direct {
			write.apply(shared, &mut immediate, bytes);
			if shared.gone() {
				return;
			}
		}
		immediate.mark_submission(shared);
		// SAFETY: the context lock covers the writes, their marker and flush.
		unsafe { immediate.context.Flush() };
	}

	/// Replays `commands` and presents `present`, under the context's lock,
	/// once the GPU is close enough behind ([`Self::throttle`]).
	fn run(
		&self,
		commands: impl IntoIterator<Item = Commands>,
		present: Option<Drawable>,
	) -> Result<(), Error> {
		let shared = &*self.0;
		let mut guard = self.throttle();
		let immediate = &mut *guard;
		shared.drain(immediate, false);
		if shared.gone() {
			return Ok(());
		}
		immediate.poll_stamps(shared);
		for commands in commands {
			immediate.replay(shared, &commands);
		}
		immediate.close_stamps();
		if let Some(drawable) = &present {
			drawable.seal(immediate);
		}
		immediate.mark_submission(shared);
		if present.is_none() {
			// SAFETY: hands the replayed work to the GPU.
			unsafe { immediate.context.Flush() };
		}
		shared.log_messages();
		// Drop the immediate-context lock before presenting: `Present` uses
		// D3D11's own multithread lock (`SetMultithreadProtected`), so a slow
		// or vsync-stalled present no longer blocks concurrent uploads on
		// `shared.immediate`.
		drop(guard);
		if let Some(drawable) = present {
			surface::present(shared, &drawable)?;
		}
		Ok(())
	}

	/// Waits for the GPU to reach everything recorded on the immediate context
	/// so far, releasing the context lock while waiting. Returns whether the
	/// device is still live.
	fn wait_idle(&self) -> bool {
		let shared = &*self.0;
		let mut immediate = shared.lock();
		if shared.gone() {
			immediate.poll_stamps(shared);
			return false;
		}
		let point = match immediate.signal_fence(shared) {
			Ok(None) => {
				Immediate::wait_query(immediate, shared);
				return !shared.gone();
			},
			point => point,
		};
		drop(immediate);

		let waited = point.and_then(|point| point.map_or(Ok(()), |point| point.wait()));
		let mut immediate = shared.immediate.lock();
		match waited {
			Ok(()) => immediate.poll_stamps(shared),
			Err(error) => {
				immediate.disable_fence();
				if REMOVALS.iter().any(|(removal, _)| *removal == error.code()) {
					shared.lose();
				}
				if shared.check() {
					immediate.poll_stamps(shared);
				} else {
					tracing::debug!(%error, "D3D11 fence wait failed; using event queries");
					Immediate::wait_query(immediate, shared);
				}
			},
		}
		!shared.gone()
	}

	/// Waits until the GPU ran all but the last few submissions
	/// ([`Immediate::backlog`]): for a fence without the context's lock, for
	/// an event query polling it under the lock. A failed fence wait gives
	/// the fence up for event queries, as [`backend::Device::wait`] does.
	/// Keep the lock on admission so two submitters cannot take the last
	/// slot between checking the backlog and recording their work.
	fn throttle(&self) -> MutexGuard<'_, Immediate> {
		let shared = &*self.0;
		loop {
			let mut immediate = shared.immediate.lock();
			if shared.gone() {
				return immediate;
			}
			match immediate.backlog() {
				Backlog::Clear => return immediate,
				Backlog::Fence(point) => {
					drop(immediate);
					if let Err(error) = point.wait() {
						let mut immediate = shared.immediate.lock();
						immediate.disable_fence();
						if REMOVALS.iter().any(|(removal, _)| *removal == error.code()) {
							shared.lose();
							return immediate;
						}
						tracing::debug!(%error, "D3D11 fence wait failed; using event queries");
					}
				},
				Backlog::Query => {
					drop(immediate);
					std::thread::sleep(Duration::from_micros(250));
				},
			}
		}
	}
}

impl backend::Device<Direct3D11> for Device {
	const PREFETCHES: bool = true;

	fn caps(&self) -> Caps {
		self.0.caps
	}

	fn texture(&self, desc: &TextureDesc<'_>) -> Result<Texture, Error> {
		resources::texture(&self.0, desc)
	}

	fn sampler(&self, desc: &SamplerDesc<'_>) -> Result<Sampler, Error> {
		resources::sampler(&self.0, desc)
	}

	fn buffer(&self, desc: &BufferDesc<'_>, contents: Option<&[u8]>) -> Result<Buffer, Error> {
		resources::buffer(&self.0, desc, contents)
	}

	fn stream(&self, label: &str, size: u64, uses: BufferUses) -> Result<Stream, Error> {
		stream::stream(&self.0, label, size, uses)
	}

	fn shader(&self, label: &str, wgsl: &str) -> Result<Shader, Error> {
		self.0.live()?;
		pipeline::shader(label, wgsl)
	}

	fn layout(&self, desc: &LayoutDesc<'_>) -> Result<Layout, Error> {
		self.0.live()?;
		pipeline::layout(desc)
	}

	fn prefetch_pipeline(&self, desc: &PipelineDesc<'_, Direct3D11>) {
		pipeline::prefetch(desc);
	}

	fn pipeline(&self, desc: &PipelineDesc<'_, Direct3D11>) -> Result<Pipeline, Error> {
		pipeline::pipeline(&self.0, desc)
	}

	fn bindings(
		&self,
		layout: &Layout,
		group: u32,
		binds: &[Bind<'_, Direct3D11>],
	) -> Result<Bindings, Error> {
		resources::bindings(&self.0, layout, group, binds)
	}

	fn write_texture(
		&self,
		texture: &Texture,
		to: &TextureWrite,
		texels: &[u8],
	) -> Result<(), Error> {
		self.0.live()?;
		let [width, height] = to.size;
		let row = u64::from(width) * u64::from(texture.0.texel);
		let needed = u64::from(height.saturating_sub(1)) * u64::from(to.stride) + row;
		if (texels.len() as u64) < needed || u64::from(to.stride) < row {
			return Err(Error::Gpu(stencil_i18n::tr!(
				"error.texture_write_bytes_for_x_texels",
				detail = texels.len().to_string(),
				width = width.to_string(),
				height = height.to_string()
			)));
		}
		let region = D3D11_BOX {
			left:   to.at[0],
			top:    to.at[1],
			front:  0,
			right:  to.at[0] + width,
			bottom: to.at[1] + height,
			back:   1,
		};
		let write = Write {
			target: Target::Texture(texture.clone()),
			subresource: texture.subresource(to.mip, to.layer),
			region,
			stride: to.stride,
		};
		self.defer(write, &texels[..needed as usize])
	}

	fn write_buffer(&self, buffer: &Buffer, offset: u64, bytes: &[u8]) -> Result<(), Error> {
		self.0.live()?;
		if offset
			.checked_add(bytes.len() as u64)
			.is_none_or(|end| end > buffer.0.size)
		{
			return Err(Error::Gpu(
				stencil_i18n::tr!("error.buffer_write_past_the_buffer").into_owned(),
			));
		}
		if bytes.is_empty() {
			return Ok(());
		}
		if let Some(max) = &buffer.0.max_index {
			max.fetch_max(resources::largest_index(bytes), Ordering::Relaxed);
		}
		let write = Write {
			target:      Target::Buffer(buffer.clone()),
			subresource: 0,
			region:      resources::buffer_region(offset as u32, offset as u32 + bytes.len() as u32),
			stride:      0,
		};
		self.defer(write, bytes)
	}

	fn commands(&self) -> Result<Commands, Error> {
		self.0.live()?;
		Ok(self.0.commands.recorder())
	}

	fn submit(
		&self,
		commands: impl IntoIterator<Item = Commands>,
		present: Option<Drawable>,
	) -> Result<(), Error> {
		self.run(commands, present)
	}

	fn read_texture(&self, texture: &Texture, rect: [u32; 4]) -> Result<Vec<u8>, Error> {
		self.0.live()?;
		let [x, y, width, height] = rect;
		let inner = &texture.0;
		let size = [width, height];
		let row = width as usize * inner.texel as usize;
		let bytes = row * height as usize;
		// Reuse at most one staging target on WARP. Oversized and
		// non-WARP reads allocate their target outside the context lock.
		let reuse = self.0.warp && bytes <= 16 * 1024 * 1024;
		let temporary = (!reuse)
			.then(|| Readback::new(&self.0, size, inner.format))
			.transpose()?;
		let region = D3D11_BOX {
			left:   x,
			top:    y,
			front:  0,
			right:  x + width,
			bottom: y + height,
			back:   1,
		};
		let mut texels = vec![0; bytes];
		// Record the GPU->staging copy under the context lock, then wait for
		// the GPU to finish it *without* holding `immediate`. Calling
		// `Map(D3D11_MAP_READ)` while holding `immediate` blocked the UI
		// thread's `Stream::write` and `Device::run` for the entire GPU frame
		// (hundreds of ms to seconds in F9/R61) whenever `gfx-sense` read a
		// backdrop row back.
		// Take ownership of the WARP cached staging texture (if reusing) for
		// the duration of the wait so another concurrent `read_texture` cannot
		// overwrite it while `immediate` is unlocked, then put it back once
		// unmapped.
		let staging = {
			// The writes queued so far land before the copy reads.
			let mut immediate = self.0.lock();
			self.0.live()?;
			let Immediate { context, readback, .. } = &mut *immediate;
			let staging = if let Some(temporary) = temporary {
				temporary
			} else {
				match readback.take() {
					Some(cached) if cached.size == size && cached.format == inner.format => cached,
					_ => Readback::new(&self.0, size, inner.format)?,
				}
			};
			// SAFETY: the region lies in mip 0 of the texture (the front
			// checks it); `staging.raw` has the exact extent and format.
			unsafe {
				context.CopySubresourceRegion(
					&staging.raw,
					0,
					0,
					0,
					0,
					&inner.raw,
					0,
					Some(&raw const region),
				);
			}
			staging
		};
		if !self.wait_idle() {
			return Err(Error::Gpu(
				stencil_i18n::tr!("error.the_direct3d_11_device_is_lost_3").into_owned(),
			));
		}
		let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
		let mapped_res = {
			let mut immediate = self.0.immediate.lock();
			self.0.live()?;
			// SAFETY: the copy above completed on the GPU before `wait_idle`
			// returned, so `Map(D3D11_MAP_READ)` reads the finished staging
			// texture without stalling the context lock.
			let result = unsafe {
				immediate
					.context
					.Map(&staging.raw, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
			};
			let result = result.map_err(|error| self.0.error("readback", &error));
			if result.is_ok() {
				for (line, out) in texels.chunks_exact_mut(row.max(1)).enumerate() {
					// SAFETY: the mapping holds `height` rows of at least `row`
					// bytes, `RowPitch` apart.
					let source = unsafe {
						std::slice::from_raw_parts(
							mapped
								.pData
								.cast::<u8>()
								.add(line * mapped.RowPitch as usize),
							row,
						)
					};
					out.copy_from_slice(source);
				}
				// SAFETY: the texture mapped above.
				unsafe { immediate.context.Unmap(&staging.raw, 0) };
			}
			if reuse {
				immediate.readback = Some(staging);
			}
			result
		};
		mapped_res?;
		Ok(texels)
	}

	fn stopwatch(&self, laps: u32) -> Option<Stopwatch> {
		Some(Stopwatch::new(laps))
	}

	fn wait(&self) {
		let _ = self.wait_idle();
	}

	fn lost(&self) -> bool {
		if self.0.gone() {
			return true;
		}
		self.0.check_later();
		false
	}

	fn lost_reason(&self) -> Option<String> {
		self.0.loss.lock().reason.clone()
	}

	fn allocated(&self) -> Option<u64> {
		let adapter = self.0.adapter.cast::<IDXGIAdapter3>().ok()?;
		let mut total = 0;
		for group in [DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL] {
			let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
			// SAFETY: node 0 of the adapter and a valid out struct.
			unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut info) }.ok()?;
			total += info.CurrentUsage;
		}
		Some(total)
	}

	unsafe fn surface(&self, target: SurfaceTarget) -> Result<Surface, Error> {
		let SurfaceTarget::Hwnd(hwnd) = target;
		self
			.0
			.live()
			.map_err(|error| Error::CreateSurface(error.to_string()))?;
		Ok(Surface::new(&self.0, HWND(hwnd.get() as *mut _)))
	}
}

#[cfg(feature = "testing")]
impl crate::Gpu {
	/// A fresh D3D11 device even when `STENCIL_GPU_API` selects another backend.
	#[must_use]
	pub fn d3d11_for_test() -> Self {
		use crate::gpu::{Adapter, Either, InstanceDesc};

		pollster::block_on(async {
			for adapter in Adapter::<Direct3D11>::list(InstanceDesc::default()).await {
				let native = Adapter::<crate::gpu::Native>(Either::A(adapter.0));
				if let Ok(device) = native.open().await {
					return Self {
						info: Arc::new(crate::GpuInfo::of(device.info())),
						device,
						split_frame_data: None,
						defer_pipelines: false,
						pipelines: Arc::default(),
					};
				}
			}
			panic!("no Direct3D 11 device");
		})
	}
}

#[cfg(feature = "testing")]
impl crate::gpu::Device {
	/// Feed a failed final Present to the device without resetting the driver.
	pub fn fail_d3d11_present(&self) {
		let device = self.0.raw.a().expect("a Direct3D 11 device");
		let removed = windows::core::Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED);
		device.0.error("present", &removed);
	}

	/// Run `during` while the courier would be asking for the removal reason.
	pub fn lose_d3d11_during(&self, during: impl FnOnce(), reason: &str) {
		let device = self.0.raw.a().expect("a Direct3D 11 device");
		assert!(!device.0.lost.swap(true, Ordering::AcqRel));
		during();
		device.0.report_loss(reason.to_owned());
	}
}

#[cfg(test)]
mod tests {
	use std::{
		sync::{
			Arc,
			atomic::{AtomicU32, Ordering},
		},
		time::{Duration, Instant},
	};

	use parking_lot::Mutex;
	use stencil_color::PremulRgba;
	use windows::core::HRESULT;

	use crate::gpu::{
		Adapter, Bind, BufferDesc, BufferUses, Cull, Device, Entry, EntryKind, Format, InstanceDesc,
		LayoutDesc, Load, PassDesc, PipelineDesc, Stages, TextureCopy, TextureDesc, TextureWrite,
		Topology, UNIFORM_ALIGN, Uses, d3d11::Direct3D11,
	};

	fn device() -> Device<Direct3D11> {
		pollster::block_on(async {
			for adapter in Adapter::<Direct3D11>::list(InstanceDesc::default()).await {
				if let Ok(device) = adapter.open().await {
					return device;
				}
			}
			panic!("no Direct3D 11 device");
		})
	}

	#[test]
	fn a_removed_device_wakes_each_live_window_once_without_another_frame() {
		let device = device();
		let shared = &device.0.raw.0;
		let (sent, wakes) = flume::unbounded();
		let window = |id| {
			let sent = sent.clone();
			let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || sent.send(id).unwrap());
			shared.on_loss(&wake);
			wake
		};
		let _first = window(1);
		let closed = window(2);
		let _other = window(3);
		drop(closed);
		// Feed the error a failed Present returns to this device only. No
		// driver reset, and no further GPU call to discover the removal.
		let removed = windows::core::Error::from_hresult(super::DXGI_ERROR_DEVICE_REMOVED);
		shared.error("present", &removed);
		shared.error("present", &removed);
		assert_eq!(wakes.drain().collect::<Vec<_>>(), [1, 3]);
		assert!(device.lost() && device.lost_reason().is_some());
		// Attaching can race the courier finishing its last present.
		let _late = window(4);
		assert_eq!(wakes.try_recv(), Ok(4));
	}

	/// The system answers `GetDeviceRemovedReason` only once the driver lets
	/// go, which takes seconds while it resets. The UI thread asks every frame
	/// whether the device is lost: it must not wait for that answer, and must
	/// hear of the removal when it comes.
	#[test]
	fn asking_for_a_lost_device_does_not_wait_for_a_stuck_driver() {
		/// How long the driver is stuck at most, so that waiting for it fails
		/// the test, not hangs it.
		const STUCK: Duration = Duration::from_secs(5);
		static ASKED: AtomicU32 = AtomicU32::new(0);
		static DRIVER: Mutex<()> = Mutex::new(());

		fn reason() -> HRESULT {
			ASKED.fetch_add(1, Ordering::Relaxed);
			drop(DRIVER.try_lock_for(STUCK));
			super::DXGI_ERROR_DEVICE_HUNG
		}

		let device = device();
		let shared = &device.0.raw.0;
		let (sent, wakes) = flume::unbounded();
		let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || sent.send(()).unwrap());
		shared.on_loss(&wake);
		shared.test_reason.set(reason).unwrap();
		let stuck = DRIVER.lock();
		let start = Instant::now();
		for _ in 0..3 {
			assert!(!device.lost(), "lost before the system said so");
		}
		let waited = start.elapsed();
		assert!(waited < STUCK, "asking waited for the driver: {waited:?}");
		drop(stuck);
		wakes
			.recv_timeout(STUCK)
			.expect("the removal wakes the window");
		assert!(device.lost());
		assert!(device.lost_reason().is_some());
		// One check, however many frames asked, then one for the reason.
		assert_eq!(ASKED.load(Ordering::Relaxed), 2);
	}

	#[test]
	fn tiny_patches_pin_an_array_once_but_each_copy_needs_room() {
		let device = device();
		let mut desc = TextureDesc::new("array", Format::R8, [4, 4], Uses::COPY_DST);
		desc.layers = Some(2);
		desc.mips = 2;
		let texture = device.texture(&desc).raw.unwrap();
		let patch = |layer| super::Write {
			target:      super::Target::Texture(texture.clone()),
			subresource: texture.subresource(0, layer),
			region:      super::D3D11_BOX { right: 1, bottom: 1, back: 1, ..Default::default() },
			stride:      1,
		};
		// Two layers of two mips, plus room for exactly one texel copy.
		let budget = 2 * (4 * 4 + 2 * 2) + 1;
		let mut pending = super::Pending::default();
		pending.push(patch(0), &[1], budget).unwrap();
		pending.push(patch(0), &[2], budget).unwrap();
		let other = pending.push(patch(1), &[3], budget).unwrap_err();
		pending.push(other, &[3], budget + 1).unwrap();
	}

	#[test]
	fn pressure_releases_unused_destinations_without_a_submission_and_keeps_live_patches() {
		let device = device();
		let mark = device.faults().mark();
		let texel = TextureWrite { at: [0; 2], size: [1, 1], layer: 0, mip: 0, stride: 1 };
		let (texture, buffer) = {
			let texture = device.texture(&TextureDesc::new("old", Format::R8, [1, 1], Uses::COPY_DST));
			let buffer =
				device.buffer(&BufferDesc { label: "old", size: 4, uses: BufferUses::STORAGE }, None);
			device.write_texture(&texture, &texel, &[42]);
			device.write_buffer(&buffer, 0, &42_u32.to_le_bytes());
			(
				Arc::downgrade(&texture.raw.as_ref().unwrap().0),
				Arc::downgrade(&buffer.raw.as_ref().unwrap().0),
			)
		};
		let width = super::MAX_WRITES as u32;
		let live = device.texture(&TextureDesc::new(
			"live patches",
			Format::R8,
			[width, 1],
			Uses::COPY_DST | Uses::COPY_SRC,
		));
		let expected: Vec<_> = (0..width).map(|x| (x % 251 + 1) as u8).collect();
		for (x, byte) in expected.iter().enumerate() {
			let patch = TextureWrite { at: [x as u32, 0], ..texel };
			device.write_texture(&live, &patch, std::slice::from_ref(byte));
		}
		// A pressure drain may still be applying the first batch. Join it
		// without draining the queue ourselves (as wait or readback would).
		drop(device.0.raw.0.immediate.lock());
		assert!(texture.upgrade().is_none());
		assert!(buffer.upgrade().is_none());
		assert_eq!(device.read_texture(&live, [0, 0, width, 1]), expected);
		assert_eq!(device.faults().take_since(mark), None);
	}

	/// Another thread can hold the immediate context for as long as the
	/// driver makes a replay, a fence signal or a present wait for the GPU.
	/// Stream, buffer and texture writes (the UI thread's, planning a frame)
	/// must not wait for it, and still reach the next submission.
	#[test]
	fn writes_finish_while_another_thread_holds_the_context_and_reach_the_next_submission() {
		let device = device();
		let mark = device.faults().mark();
		let shader = device.shader(
			"held writes",
			"
			@group(0) @binding(0) var<storage, read> red: array<u32>;
			@group(0) @binding(1) var<uniform> green: vec4u;
			@group(0) @binding(2) var<storage, read> blue: array<u32>;
			@group(0) @binding(3) var alpha: texture_2d<f32>;

			@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
				let p = array(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
				return vec4f(p[i], 0.0, 1.0);
			}
			@fragment fn ps() -> @location(0) vec4f {
				let rgb = vec3f(f32(red[0]), f32(green.x), f32(blue[0])) / 255.0;
				return vec4f(rgb, textureLoad(alpha, vec2i(0, 0), 0).r);
			}
		",
		);
		let entry = |binding, kind| Entry { binding, stages: Stages::Fragment, kind };
		let layout = device.layout(&LayoutDesc {
			label:  "held writes",
			groups: &[&[
				entry(0, EntryKind::Storage),
				entry(1, EntryKind::Uniform { size: 16, dynamic: false }),
				entry(2, EntryKind::Storage),
				entry(3, EntryKind::Texture { array: false, filterable: false }),
			]],
		});
		let pipe = device.pipeline(&PipelineDesc {
			label:             "held writes",
			layout:            &layout,
			shader:            &shader,
			vertex:            "vs",
			fragment:          "ps",
			constants:         &[],
			buffers:           &[],
			topology:          Topology::Triangles,
			cull:              Cull::None,
			format:            Format::Rgba8,
			blend:             None,
			depth:             None,
			samples:           1,
			alpha_to_coverage: false,
		});
		let mut red = device.stream("red", 16, BufferUses::STORAGE);
		let mut green = device.stream("green", UNIFORM_ALIGN, BufferUses::UNIFORM);
		let blue = device.buffer(
			&BufferDesc { label: "blue", size: 4, uses: BufferUses::STORAGE },
			Some(&30_u32.to_le_bytes()),
		);
		let alpha = device.texture(&TextureDesc::new(
			"alpha",
			Format::R8,
			[1, 1],
			Uses::SAMPLED | Uses::COPY_DST,
		));
		let texel = TextureWrite { at: [0; 2], size: [1, 1], layer: 0, mip: 0, stride: 1 };
		let word =
			|value: u32| move |bytes: &mut [u8]| bytes[..4].copy_from_slice(&value.to_le_bytes());
		assert!(red.write(4, word(10)));
		assert!(green.write(16, word(20)));
		device.write_texture(&alpha, &texel, &[40]);
		let bindings = device.bindings(&layout, 0, &[
			Bind::stream(&red, 0, 4),
			Bind::stream(&green, 0, 16),
			Bind::buffer(&blue, 0, 4),
			Bind::Texture(&alpha),
		]);
		let target = device.texture(&TextureDesc::new(
			"held writes",
			Format::Rgba8,
			[1, 1],
			Uses::TARGET | Uses::COPY_SRC,
		));
		let frames = device.texture(&TextureDesc::new(
			"held frames",
			Format::Rgba8,
			[3, 1],
			Uses::COPY_DST | Uses::COPY_SRC,
		));
		let draw = |frame: u32| {
			let mut commands = device.commands();
			{
				let mut pass = commands.pass(&PassDesc::new(
					"held writes",
					&target,
					Load::Clear(PremulRgba([0.0; 4])),
				));
				pass.pipeline(&pipe);
				pass.bind(0, &bindings, &[]);
				pass.draw(0..3, 0..1);
			}
			commands.copy(&TextureCopy {
				src:       &target,
				src_at:    [0; 2],
				dst:       &frames,
				dst_at:    [frame, 0],
				size:      [1, 1],
				layers:    1,
				dst_layer: 0,
			});
			device.submit([commands], None);
		};

		draw(0);
		// As a courier stuck in the driver would.
		let held = device.0.raw.0.immediate.lock();
		let (done, finished) = flume::bounded(1);
		std::thread::scope(|scope| {
			let writer = stencil_thread::Builder::new("d3d11-writer", stencil_thread::Qos::User)
				.spawn_scoped(scope, || {
					let staged = red.write(4, word(160)) && green.write(16, word(170));
					// Superseded writes, even interleaved, must not force the
					// writer to wait for the held context under queue pressure.
					for value in 0..super::MAX_WRITES as u32 {
						device.write_buffer(&blue, 0, &value.to_le_bytes());
						device.write_texture(&alpha, &texel, &[value as u8]);
					}
					device.write_buffer(&blue, 0, &180_u32.to_le_bytes());
					device.write_texture(&alpha, &texel, &[204]);
					let _ = done.send(staged);
				})
				.unwrap();
			let wrote = finished.recv_timeout(Duration::from_secs(10));
			drop(held);
			writer.join().unwrap();
			assert!(
				matches!(wrote, Ok(true)),
				"a write waited for the immediate context another thread held: {wrote:?}"
			);
		});
		// Only the bindings need these resources now, not their handles.
		drop((alpha, blue));
		draw(1);
		// Bound again without a write: what the last upload put there.
		draw(2);
		device.wait();
		assert_eq!(device.faults().take_since(mark), None);
		assert_eq!(device.read_texture(&frames, [0, 0, 3, 1]), [
			10, 20, 30, 40, 160, 170, 180, 204, 160, 170, 180, 204
		]);
	}
}
