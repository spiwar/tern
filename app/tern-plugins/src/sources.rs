//! A package's files read ahead of the VM that runs them.
//!
//! A window half's VM lives on the UI thread, where one file call the disk
//! holds up freezes the window. [`Sources::read`] makes the calls loading the
//! half needs, on a thread that may wait: its entry, the modules it may
//! `require`, its translation catalogs and its data directory. A
//! [`Vm`](crate::vm::Vm) whose [`Owner::sources`](crate::vm::Owner::sources)
//! has them loads from memory. [`Sources::compile`] spares that thread the
//! compiler too.

use std::{
	collections::{BTreeMap, VecDeque},
	fs, mem,
	path::{self, Component, Path, PathBuf},
};

use mlua::chunk::Compiler;
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::{CatalogEntries, Locale, tr};

use crate::{
	i18n::disk,
	manifest::{Package, Paths},
	watch::{MAX_DEPTH, MAX_ENTRIES, in_vcs},
};

/// Most bytes of modules read ahead for one package.
const MODULES_MAX: u64 = 8 << 20;

/// What a package's VM loads, by normalized absolute path.
#[derive(Debug)]
pub struct Sources {
	/// The entry the package names.
	entry:   PathBuf,
	/// Its translation catalogs.
	locales: BTreeMap<Locale, CatalogEntries>,
	/// The entry's and the modules' source, or the bytecode it compiled to
	/// ([`Self::compile`]).
	files:   HashMap<PathBuf, Vec<u8>>,
	/// The directories modules were looked for in.
	dirs:    HashSet<PathBuf>,
}

impl Sources {
	/// Module file extensions, in lookup order.
	pub(crate) const EXTENSIONS: [&str; 2] = ["luau", "lua"];

	/// Reads what running `package`'s entry `entry` needs, and creates its
	/// data directory.
	///
	/// Modules are read breadth-first up to the bounds the package's watch
	/// has and [`MODULES_MAX`]; `require` looks for one left out on the disk.
	///
	/// # Errors
	/// When the entry cannot be read.
	pub fn read(package: &Package, entry: &str, paths: &Paths) -> Result<Self, String> {
		let dir = path::absolute(&package.dir).map_err(|e| e.to_string())?;
		let dir = normalize(&dir);
		let entry = normalize(&dir.join(entry));
		let source = fs::read(&entry).map_err(|e| {
			tr!("vm.read_entry", path = entry.to_string_lossy(), error = e.to_string())
		})?;
		create_data(package.id(), &package.data_dir(paths));
		let mut sources = Self {
			locales: disk::catalogs(package.id(), &dir, package.locales_dir.as_deref()),
			files: HashMap::default(),
			dirs: HashSet::default(),
			entry,
		};
		if let Ok(root) = dir.canonicalize() {
			sources.modules(dir, &root);
		}
		sources.files.insert(sources.entry.clone(), source);
		Ok(sources)
	}

	/// Compiles every file to bytecode, so the VM's thread only loads it.
	///
	/// One that does not compile stays source: the VM reports the error when
	/// it loads that file.
	pub fn compile(&mut self) {
		let compiler = Compiler::new();
		for source in self.files.values_mut() {
			if let Ok(bytecode) = compiler.compile(&*source) {
				*source = bytecode;
			}
		}
	}

	/// The absolute path of the entry they were read for.
	#[must_use]
	pub fn entry(&self) -> &Path {
		&self.entry
	}

	/// Takes the translation catalogs.
	pub(crate) fn take_locales(&mut self) -> BTreeMap<Locale, CatalogEntries> {
		mem::take(&mut self.locales)
	}

	/// The source or bytecode of the file at normalized path `file`.
	pub(crate) fn file(&self, file: &Path) -> Option<&[u8]> {
		self.files.get(file).map(Vec::as_slice)
	}

	/// Whether `dir`, a normalized path, was looked in.
	pub(crate) fn dir(&self, dir: &Path) -> bool {
		self.dirs.contains(dir)
	}

	/// Reads the modules under `dir`, leaving out links that lead out of
	/// `root` (`dir`, canonical) and files that cannot be read.
	fn modules(&mut self, dir: PathBuf, root: &Path) {
		let (mut seen, mut left) = (0, MODULES_MAX);
		let mut dirs = VecDeque::from([(dir, 0)]);
		while let Some((dir, depth)) = dirs.pop_front() {
			let Ok(read) = fs::read_dir(&dir) else {
				continue;
			};
			for entry in read.filter_map(Result::ok) {
				seen += 1;
				if seen > MAX_ENTRIES {
					return;
				}
				let path = entry.path();
				let Ok(kind) = entry.file_type() else {
					continue;
				};
				if in_vcs(Path::new(&entry.file_name()))
					|| kind.is_symlink() && !path.canonicalize().is_ok_and(|to| to.starts_with(root))
				{
					continue;
				}
				let module = path
					.extension()
					.and_then(|ext| ext.to_str())
					.is_some_and(|ext| Self::EXTENSIONS.contains(&ext));
				if !module && kind.is_file() {
					continue;
				}
				let Ok(meta) = fs::metadata(&path) else {
					continue;
				};
				if meta.is_dir() && depth < MAX_DEPTH {
					dirs.push_back((path, depth + 1));
				} else if module
					&& meta.is_file()
					&& meta.len() <= left
					&& let Ok(source) = fs::read(&path)
				{
					left = left.saturating_sub(source.len() as u64);
					self.files.insert(path, source);
				}
			}
			self.dirs.insert(dir);
		}
	}
}

/// Creates plugin `id`'s data directory `data`; a failure is logged, and
/// shows when the plugin writes there.
pub(crate) fn create_data(id: &str, data: &Path) {
	if let Err(error) = fs::create_dir_all(data) {
		tracing::warn!(plugin = id, %error, "cannot create the VM data directory");
	}
}

/// `path` with `.` and `..` resolved lexically.
pub(crate) fn normalize(path: &Path) -> PathBuf {
	let mut out = PathBuf::new();
	for component in path.components() {
		match component {
			Component::CurDir => {},
			Component::ParentDir => {
				out.pop();
			},
			other => out.push(other),
		}
	}
	out
}
