//! [`Lazy`]: per-node state most nodes never write, boxed on first write.

/// A type whose vacant value (what a [`Lazy`] without state of its own reads
/// as) lives in a static.
pub trait Vacant: Default + 'static {
	/// The shared vacant value, equal to `Self::default()`.
	fn vacant() -> &'static Self;
}

/// State that reads as [`Vacant::vacant`] until its first mutable access
/// boxes a default of its own: a node that never writes it costs a pointer.
/// Loops over many nodes that only might write use [`Lazy::held_mut`], which
/// allocates nothing.
#[derive(Debug, Default)]
pub struct Lazy<T: Vacant>(Option<Box<T>>);

impl<T: Vacant + Clone> Clone for Lazy<T> {
	fn clone(&self) -> Self {
		Self(self.0.clone())
	}
}

impl<T: Vacant> Lazy<T> {
	/// Vacant state, for `const` values.
	pub const fn new() -> Self {
		Self(None)
	}

	/// The state, when the node holds its own.
	pub fn held_mut(&mut self) -> Option<&mut T> {
		self.0.as_deref_mut()
	}

	/// Takes the state out, leaving the default in the box the node holds, if
	/// any.
	pub fn take(&mut self) -> T {
		self.held_mut().map_or_default(std::mem::take)
	}
}

impl<E> Lazy<Vec<E>>
where
	Vec<E>: Vacant,
{
	/// Holds `list`, in the box the node has, if any: a node whose list was
	/// always empty gets none.
	pub fn put(&mut self, list: Vec<E>) {
		if self.0.is_some() || !list.is_empty() {
			**self = list;
		}
	}
}

impl<T: Vacant> std::ops::Deref for Lazy<T> {
	type Target = T;

	fn deref(&self) -> &T {
		match &self.0 {
			Some(state) => state,
			None => T::vacant(),
		}
	}
}

impl<T: Vacant> std::ops::DerefMut for Lazy<T> {
	fn deref_mut(&mut self) -> &mut T {
		self.0.get_or_insert_default()
	}
}

/// Implements [`Vacant`] for `$ty` from its `const` `$value`, which must
/// equal `<$ty>::default()` and hold no `Rc`, no live pointer and no interior
/// mutability, so the one static shares nothing thread-bound.
macro_rules! vacant {
	($ty:ty, $value:expr) => {
		impl $crate::lazy::Vacant for $ty {
			fn vacant() -> &'static Self {
				struct Shared($ty);
				// SAFETY: the one `Shared` is the immutable static below, built
				// from a value holding no `Rc`, pointer or interior mutability
				// (the macro's contract): sharing it between threads shares
				// nothing thread-bound.
				unsafe impl Sync for Shared {}
				static VACANT: Shared = Shared($value);
				&VACANT.0
			}
		}
	};
}
pub(crate) use vacant;

/// Implements [`Vacant`] for `$ty` from its `Default`, built on first use,
/// for types without a `const` vacant value. The same contract as
/// [`vacant!`]: the default holds no `Rc`, no live pointer and no interior
/// mutability.
macro_rules! vacant_default {
	($ty:ty) => {
		impl $crate::lazy::Vacant for $ty {
			fn vacant() -> &'static Self {
				struct Shared($ty);
				// SAFETY: the one `Shared` is the immutable static below, built
				// from a default holding no `Rc`, pointer or interior mutability
				// (the macro's contract): sharing or sending it between threads
				// shares nothing thread-bound.
				unsafe impl Sync for Shared {}
				#[allow(
					clippy::non_send_fields_in_send_ty,
					reason = "the default holds no thread-bound value, only empty fields"
				)]
				// SAFETY: as above.
				unsafe impl Send for Shared {}
				static VACANT: std::sync::LazyLock<Shared> =
					std::sync::LazyLock::new(|| Shared(<$ty>::default()));
				&VACANT.0
			}
		}
	};
}
pub(crate) use vacant_default;
