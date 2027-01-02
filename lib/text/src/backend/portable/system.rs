//! Installed fonts of the portable backend: the platform's font directories
//! indexed by family from the files' headers (memory-mapped by fontdb, the
//! font bytes are read only for faces actually used), CSS matching within a
//! family, and cascade fallback by per-script family preference, then by
//! codepoint coverage, preferring faces of the cluster's presentation (color
//! for emoji, outlines for text). A window resolves installed fallback on a
//! worker ([`FontSystem::defer_fallback`]): both finding and loading a face
//! can require disk I/O.

use std::{
	env, io,
	path::{Path, PathBuf},
	sync::{
		Arc, LazyLock, Once, OnceLock, Weak,
		atomic::{AtomicU64, Ordering},
	},
};

use fontdb::{Database, FaceInfo, ID, Source, Style};
use parking_lot::Mutex;
use skrifa::{
	FontRef, MetadataProvider,
	raw::{TableProvider, collections::int_set::U32Set},
	string::{LocalizedString, StringId},
};
use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};
use stencil_thread::{Builder, Later, Qos, Wake};

use super::FaceHandle;
use crate::{
	backend::shared::SharedFaces,
	fonts::{
		Face, FaceData, FaceId, FaceStyle, FamilyInfo, FontSystem, Presentation, SYSTEM_MONO,
		SYSTEM_UI, cjk_shared, emoji_presentation, family_key, has_color_tables, match_face,
		pick_localized_name, symbolic, width_axis_range, width_percent,
	},
};

/// Whether the target has platform font directories to scan: Windows,
/// Linux, Android and the BSDs. Apple targets leave installed fonts to
/// CoreText (the `portable` feature there sees only
/// [`FontSystem::add_font_dir`] and [`register_font_folder`]); the web has
/// no file system.
const PLATFORM_FONTS: bool =
	cfg!(any(windows, all(unix, not(any(target_os = "macos", target_os = "ios")))));

/// Faces of the platform's font directories, scanned once per process (on a
/// background thread started by the first [`Installed::new`]).
static PLATFORM: LazyLock<Arc<Index>> = LazyLock::new(|| Arc::new(Index::scan(&platform_dirs())));

/// The folders [`register_font_folder`] added for the whole process (an
/// app's own fonts folder) and their faces, indexed together.
static REGISTERED: Mutex<Registered> = Mutex::new(Registered { dirs: Vec::new(), index: None });

/// Changes to [`REGISTERED`] ([`installed_generation`]).
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// See [`REGISTERED`].
struct Registered {
	/// The folders, in registration order.
	dirs:  Vec<PathBuf>,
	/// Their faces, once one is registered.
	index: Option<Arc<Index>>,
}

/// Indexes the font files under `dir` (recursively) for every
/// [`FontSystem`] of this process, after the directories
/// [`FontSystem::add_font_dir`] added and before the platform's, so family
/// lookups, the family list and fallback find them; it counts the change in
/// [`installed_generation`]. Registering a folder again reads it again,
/// picking up files added since. A missing folder indexes nothing; returns
/// how many faces the registered folders gained.
pub fn register_font_folder(dir: &Path) -> usize {
	let mut registered = REGISTERED.lock();
	if !registered.dirs.iter().any(|known| known == dir) {
		registered.dirs.push(dir.to_owned());
	}
	let before = registered
		.index
		.as_ref()
		.map_or(0, |index| index.scan.len());
	let index = Index::scan(&dedupe(registered.dirs.clone()));
	let gained = index.scan.len().saturating_sub(before);
	registered.index = Some(Arc::new(index));
	GENERATION.fetch_add(1, Ordering::Relaxed);
	gained
}

/// The registered folders' faces as they are now ([`register_font_folder`]).
fn registered() -> Option<Arc<Index>> {
	REGISTERED.lock().index.clone()
}

/// Exact coverage keeps a missing character from reopening every font
/// with an unrelated glyph in the same Unicode block.
#[derive(Default)]
struct Coverage {
	chars: U32Set,
	color: bool,
}

/// A fallback query is independent of the primary face.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Query {
	ch:           char,
	presentation: Presentation,
	weight:       u16,
}

/// A search can settle without finding a face.
type Answer = Option<Arc<PreparedFace>>;

/// The result slot is owned by the font system: a window or font directory
/// change can discard the slot without waiting for a worker.
struct Request {
	query: Query,
	extra: Option<Arc<Index>>,
	reply: Weak<OnceLock<Answer>>,
}

#[derive(Default)]
struct Work {
	queue:   Vec<Request>,
	running: bool,
	/// Kept between bursts; only the worker owns it while doing I/O.
	cascade: Cascade,
}

/// The fallback searches a [`FontSystem`] leaves to a worker.
#[derive(Default)]
struct Searches {
	work:    Mutex<Work>,
	/// Completed batches: their answers may change text laid out before.
	settled: AtomicU64,
	wake:    Later,
}

impl Searches {
	/// Queues a search, starting a worker unless one runs.
	///
	/// # Errors
	/// The OS refused the thread.
	fn ask(
		self: &Arc<Self>,
		query: Query,
		extra: Option<&Arc<Index>>,
	) -> io::Result<Arc<OnceLock<Answer>>> {
		let mut work = self.work.lock();
		if !work.running {
			let searches = Arc::clone(self);
			Builder::new("font fallback", Qos::User).spawn(move || searches.run())?;
			work.running = true;
		}
		let reply = Arc::new(OnceLock::new());
		work
			.queue
			.push(Request { query, extra: extra.cloned(), reply: Arc::downgrade(&reply) });
		Ok(reply)
	}

	/// Resolves each batch and wakes the owner with fully resident face bytes.
	fn run(&self) {
		let _span = tracing::debug_span!("font_fallback").entered();
		let mut cascade = std::mem::take(&mut self.work.lock().cascade);
		let mut batch = Vec::new();
		loop {
			{
				let mut work = self.work.lock();
				if work.queue.is_empty() {
					work.cascade = cascade;
					work.running = false;
					return;
				}
				std::mem::swap(&mut work.queue, &mut batch);
			}
			let mut changed = false;
			for request in batch.drain(..) {
				if let Some(reply) = request.reply.upgrade() {
					let _ = reply.set(cascade.search(request.extra.as_ref(), request.query));
					changed = true;
				}
			}
			if changed {
				self.settled.fetch_add(1, Ordering::Release);
				Wake::Later(self.wake.clone()).wake();
			}
		}
	}
}

/// Font faces of a set of directories, indexed by family.
struct Index {
	/// Face headers (names, style, weight, file and collection index).
	db:       Database,
	/// [`family_key`] of every family and PostScript name → faces.
	names:    HashMap<String, SmallVec<[ID; 4]>>,
	/// Every face once, in coverage-scan order (normal width, upright,
	/// regular weight first), with its coverage once a fallback scan
	/// reached it: scans stop at the first face that covers, so most faces
	/// are never read.
	scan:     Vec<(ID, OnceLock<Coverage>)>,
	/// Width ranges read on first use, shared across family/name aliases.
	widths:   Mutex<HashMap<ID, (f32, f32)>>,
	/// Every family once with its localized names, as [`Index::families`] lists
	/// it on first use.
	families: OnceLock<Vec<IndexedFamily>>,
}

/// Family metadata indexed from font files before resolving a locale-specific
/// display name.
struct IndexedFamily {
	name:      String,
	localized: Vec<(String, String)>,
	mono:      bool,
	symbol:    bool,
}

/// The name `face`'s family is listed by: its English one, else its first.
fn canonical(face: &FaceInfo) -> Option<&str> {
	face
		.families
		.iter()
		.find(|(_, language)| language.primary_language() == "English")
		.or_else(|| face.families.first())
		.map(|(name, _)| name.as_str())
}

/// `font`'s family names with their BCP 47 tags: the typographic ones, else
/// the plain ones, as fontdb picks them. fontdb's own language list lacks
/// Persian, so the `name` table is read here.
fn localized_names(font: &FontRef) -> Vec<(String, String)> {
	/// Windows' language id for Hong Kong, which skrifa tags `zh-Hant`: a
	/// Taiwanese name must win over it in Traditional Chinese.
	const HONG_KONG: u16 = 0x0c04;
	let Ok(table) = font.name() else {
		return Vec::new();
	};
	let names = |id: StringId| -> Vec<(String, String)> {
		table
			.name_record()
			.iter()
			.filter(|record| record.name_id() == id && record.is_unicode())
			.filter_map(|record| {
				let name = LocalizedString::new(&table, record);
				let tag = if record.language_id() == HONG_KONG {
					"zh-HK"
				} else {
					name.language()?
				};
				Some((tag.to_owned(), name.to_string()))
			})
			.collect()
	};
	let typographic = names(StringId::TYPOGRAPHIC_FAMILY_NAME);
	if typographic.is_empty() {
		names(StringId::FAMILY_NAME)
	} else {
		typographic
	}
}

impl Index {
	/// Indexes the font files under `dirs` (recursively).
	fn scan(dirs: &[PathBuf]) -> Self {
		let _span = tracing::debug_span!("font_discovery", count = dirs.len()).entered();
		let start = web_time::Instant::now();
		let mut db = Database::new();
		for dir in dirs {
			db.load_fonts_dir(dir);
		}
		let listed: HashSet<String> = db.faces().filter_map(canonical).map(family_key).collect();
		let mut names: HashMap<String, SmallVec<[ID; 4]>> = HashMap::default();
		let mut seen = HashSet::default();
		let mut order = Vec::new();
		for face in db.faces() {
			// Overlapping directories and symlinked files list a face twice.
			if !seen.insert((file(face), face.index)) {
				continue;
			}
			// The name a family is listed by wins over another family's
			// localized one.
			let own = canonical(face).map(family_key);
			let keys = face
				.families
				.iter()
				.map(|(name, _)| family_key(name))
				.filter(|key| own.as_ref() == Some(key) || !listed.contains(key))
				.chain([family_key(&face.post_script_name)]);
			for key in keys {
				let ids = names.entry(key).or_default();
				if !ids.contains(&face.id) {
					ids.push(face.id);
				}
			}
			order.push(face);
		}
		order.sort_by_key(|face| {
			(width_distance(face), face.style != Style::Normal, face.weight.0.abs_diff(400))
		});
		let scan = order
			.iter()
			.map(|face| (face.id, OnceLock::new()))
			.collect();
		tracing::info!(count = order.len(), elapsed = ?start.elapsed(), "font database loaded");
		Self { db, names, scan, widths: Mutex::default(), families: OnceLock::new() }
	}

	/// Every family once (by [`family_key`] of its [`canonical`] name):
	/// fixed-pitch when a face of it is, symbolic and localized as its most
	/// regular face is.
	fn families(&self) -> &[IndexedFamily] {
		self.families.get_or_init(|| {
			let mut at: HashMap<String, usize> = HashMap::default();
			let mut families: Vec<IndexedFamily> = Vec::new();
			for &(id, _) in &self.scan {
				let Some(face) = self.db.face(id) else {
					continue;
				};
				let Some(name) = canonical(face) else {
					continue;
				};
				let key = family_key(name);
				if let Some(&i) = at.get(&key) {
					families[i].mono |= face.monospaced;
					continue;
				}
				let (symbol, localized) = self
					.db
					.with_face_data(id, |data, index| {
						let font = FontRef::from_index(data, index).ok()?;
						Some((symbolic(&font), localized_names(&font)))
					})
					.flatten()
					.unwrap_or_default();
				at.insert(key, families.len());
				families.push(IndexedFamily {
					name: name.to_owned(),
					localized,
					mono: face.monospaced,
					symbol,
				});
			}
			families
		})
	}

	/// The face CSS font matching picks from family `key` at `weight`/style,
	/// plus whether italic must be synthesized.
	fn family(&self, key: &str, weight: f32, italic: bool, width: f32) -> Option<(&FaceInfo, bool)> {
		let ids = self.names.get(key)?;
		let faces: SmallVec<[(&FaceInfo, FaceStyle); 8]> = ids
			.iter()
			.filter_map(|&id| {
				let face = self.db.face(id)?;
				let style = FaceStyle {
					weight: f32::from(face.weight.0),
					width:  self.width(face),
					italic: face.style != Style::Normal,
				};
				Some((face, style))
			})
			.collect();
		let ((face, _), synthetic) = match_face(&faces, |(_, style)| *style, weight, italic, width)?;
		Some((*face, synthetic))
	}

	/// Caches the width per face, without holding the index lock over I/O.
	fn width(&self, face: &FaceInfo) -> (f32, f32) {
		if let Some(&width) = self.widths.lock().get(&face.id) {
			return width;
		}
		let nominal = width_percent(face.stretch.to_number());
		let width = self
			.db
			.with_face_data(face.id, |data, index| {
				let font = FontRef::from_index(data, index).ok()?;
				width_axis_range(font.fvar().ok()?)
			})
			.flatten()
			.unwrap_or((nominal, nominal));
		*self.widths.lock().entry(face.id).or_insert(width)
	}

	/// The first face in scan order whose cmap maps `ch`, with color glyphs
	/// or without when `color` asks; its family's face at CSS `weight`
	/// instead when that maps `ch` too. Verify only hits against the current
	/// file: an installed face can disappear after discovery.
	fn covering(&self, ch: char, color: Option<bool>, weight: u16) -> Option<Pick> {
		for &(id, ref cached) in &self.scan {
			let coverage = cached.get_or_init(|| self.coverage(id));
			if color.is_some_and(|want| want != coverage.color) || !coverage.chars.contains(ch as u32)
			{
				continue;
			}
			if !self.maps(id, ch, color) {
				continue;
			}
			let Some(found) = self.db.face(id) else {
				continue;
			};
			let weighted = if found.weight.0 == weight {
				None
			} else {
				canonical(found)
					.and_then(|name| {
						self.family(
							&family_key(name),
							f32::from(weight),
							found.style != Style::Normal,
							width_percent(found.stretch.to_number()),
						)
					})
					.map(|(face, _)| face)
					.filter(|face| self.maps(face.id, ch, color))
			};
			return Some(Pick::new(weighted.unwrap_or(found)));
		}
		None
	}

	/// Whether face `id`'s file maps `ch` now, with color glyphs or without
	/// when `color` asks.
	fn maps(&self, id: ID, ch: char, color: Option<bool>) -> bool {
		self
			.db
			.with_face_data(id, |data, index| {
				FontRef::from_index(data, index).is_ok_and(|font| {
					font.charmap().map(ch).is_some()
						&& color.is_none_or(|color| has_color_tables(&font) == color)
				})
			})
			.unwrap_or(false)
	}

	fn coverage(&self, id: ID) -> Coverage {
		self
			.db
			.with_face_data(id, |data, index| {
				let Ok(font) = FontRef::from_index(data, index) else {
					return Coverage::default();
				};
				let cmap = font.charmap();
				let mut chars: U32Set = cmap.mappings().map(|(cp, _)| cp).collect();
				// Symbol cmaps alias U+F000..F0FF to the low byte in `map`
				// but enumerate only the original codepoints in `mappings`.
				if cmap.is_symbol() {
					chars.extend((0..=255u32).filter(|&cp| cmap.map(cp).is_some()));
				}
				Coverage { chars, color: has_color_tables(&font) }
			})
			.unwrap_or_default()
	}
}

/// The font sources in cascade order: window-local, registered, then platform.
fn indexes<'a>(
	extra: Option<&'a Arc<Index>>,
	registered: Option<&'a Arc<Index>>,
) -> impl Iterator<Item = &'a Arc<Index>> + Clone {
	extra.into_iter().chain(registered).chain([&*PLATFORM])
}
/// CSS matching in the first index with the requested family.
fn pick_family<'a>(
	indexes: impl IntoIterator<Item = &'a Arc<Index>>,
	name: &str,
	weight: f32,
	italic: bool,
	width: f32,
) -> Option<(Pick, bool)> {
	let key = family_key(name);
	indexes.into_iter().find_map(|index| {
		let (face, synthetic) = index.family(&key, weight, italic, width)?;
		Some((Pick::new(face), synthetic))
	})
}

/// File of a face (fontdb indexes files only, never in-memory data here).
fn file(face: &FaceInfo) -> &Path {
	match &face.source {
		Source::File(path) | Source::SharedFile(path, _) => path,
		Source::Binary(_) => Path::new(""),
	}
}

/// Distance of a face's width from normal (CSS `font-stretch: normal`).
fn width_distance(face: &FaceInfo) -> u16 {
	face
		.stretch
		.to_number()
		.abs_diff(fontdb::Stretch::Normal.to_number())
}

/// A face picked from an [`Index`], to be loaded into the [`FontSystem`].
struct Pick {
	/// Font file and face index inside it.
	key:    (Arc<Path>, u32),
	/// Whether the face is italic or oblique.
	italic: bool,
}

impl Pick {
	/// The file, collection index and style of `face`.
	fn new(face: &FaceInfo) -> Self {
		Self { key: (Arc::from(file(face)), face.index), italic: face.style != Style::Normal }
	}
}

/// Installed fonts of one [`FontSystem`]: the platform's font directories
/// plus the ones added with [`FontSystem::add_font_dir`] and the process's
/// [`register_font_folder`], the faces loaded from them and the fallback
/// caches over them.
pub struct Installed {
	/// Directories added with [`FontSystem::add_font_dir`].
	dirs:     Vec<PathBuf>,
	/// The [`installed_generation`] `chars` and `waiting` were filled at.
	epoch:    u64,
	/// Faces of `dirs`, searched before the platform's.
	extra:    Option<Arc<Index>>,
	/// (file, collection index) → loaded face.
	loaded:   HashMap<(Arc<Path>, u32), FaceId>,
	/// Installed picks, including misses, for the current indexes.
	chars:    HashMap<Query, Option<FaceId>>,
	/// Fallback for callers that wait for fonts, including the last-resort
	/// primary face.
	cascade:  Cascade,
	/// Where a window sends fallback searches ([`FontSystem::defer_fallback`]).
	searches: Option<Arc<Searches>>,
	/// Results still to be collected from the worker.
	waiting:  HashMap<Query, Arc<OnceLock<Answer>>>,
}

impl Installed {
	/// No faces loaded yet; starts indexing the platform's font directories
	/// on a background thread (once per process), so the first lookup rarely
	/// waits for the scan. Coverage is read by the fallback scans that reach
	/// a face, not ahead: that is every face's cmap, most never needed.
	pub fn new() -> Self {
		static PREWARM: Once = Once::new();
		if PLATFORM_FONTS {
			PREWARM.call_once(|| {
				// Without a thread the first lookup scans instead. It waits
				// for this one otherwise: the user class.
				if let Err(error) = Builder::new("font index", Qos::User).spawn(|| {
					LazyLock::force(&PLATFORM);
				}) {
					tracing::warn!(error = %error, "cannot start font indexing worker");
				}
			});
		}
		Self {
			dirs:     Vec::new(),
			epoch:    installed_generation(),
			extra:    None,
			loaded:   HashMap::default(),
			chars:    HashMap::default(),
			cascade:  Cascade::default(),
			searches: None,
			waiting:  HashMap::default(),
		}
	}

	/// Leaves installed fallback to a worker, which wakes `wake`
	/// ([`FontSystem::defer_fallback`]).
	pub fn defer(&mut self, wake: Wake) {
		self
			.searches
			.get_or_insert_with(|| {
				let cascade = std::mem::take(&mut self.cascade);
				Arc::new(Searches {
					work: Mutex::new(Work { cascade, ..Work::default() }),
					..Searches::default()
				})
			})
			.wake
			.set(wake);
	}

	/// Counts the times deferred searches settled: what fallback answered
	/// before may differ now.
	pub fn settled(&self) -> u64 {
		self
			.searches
			.as_ref()
			.map_or(0, |searches| searches.settled.load(Ordering::Acquire))
	}

	/// Whether a worker still searches for a face for `ch` in `presentation`
	/// at CSS `weight`: a miss is not final.
	pub fn waits_for(&self, ch: char, presentation: Presentation, weight: u16) -> bool {
		self
			.waiting
			.contains_key(&Query { ch, presentation, weight })
	}

	/// Takes a finished answer, starts a search, or waits for one already
	/// queued. The outer `None` is pending, not a miss.
	fn pick(&mut self, query: Query) -> Option<Answer> {
		let Some(searches) = &self.searches else {
			return Some(self.cascade.search(self.extra.as_ref(), query));
		};
		if let Some(reply) = self.waiting.get(&query) {
			let answer = reply.get()?.clone();
			self.waiting.remove(&query);
			return Some(answer);
		}
		match searches.ask(query, self.extra.as_ref()) {
			Ok(reply) => {
				self.waiting.insert(query, reply);
				None
			},
			Err(error) => {
				tracing::warn!(%error, "cannot start font fallback worker");
				Some(self.cascade.search(self.extra.as_ref(), query))
			},
		}
	}

	/// Indexes the font files under `dir` on top of the platform's; earlier
	/// misses are searched again.
	pub fn add_dir(&mut self, dir: &Path) {
		self.dirs.push(dir.to_owned());
		self.extra = Some(Arc::new(Index::scan(&dedupe(self.dirs.clone()))));
		self.chars.clear();
		self.waiting.clear();
	}

	/// Forgets the fallback picks made before [`register_font_folder`] last
	/// changed the registered folders: a miss may be found now.
	fn sync(&mut self) {
		let generation = installed_generation();
		if self.epoch != generation {
			self.epoch = generation;
			self.chars.clear();
			self.waiting.clear();
		}
	}
}

/// The installed families (the added directories' first), each once, with a
/// localized display name for the active locale when available, and whether
/// each is fixed-pitch.
pub fn installed_families(fonts: &FontSystem) -> Arc<[FamilyInfo]> {
	let locale = stencil_i18n::active_locale();
	let mut seen = HashSet::default();
	let registered = registered();
	indexes(fonts.installed.extra.as_ref(), registered.as_ref())
		.flat_map(|index| index.families())
		.filter(|family| seen.insert(family_key(&family.name)))
		.map(|family| FamilyInfo {
			name:         family.name.clone(),
			display_name: pick_localized_name(
				family
					.localized
					.iter()
					.map(|(tag, name)| (tag.as_str(), name.as_str())),
				&family.name,
				&locale,
			),
			mono:         family.mono,
			symbol:       family.symbol,
			registered:   false,
		})
		.collect()
}

/// Installed font files' bytes by path, shared by every [`FontSystem`] and
/// by the faces of one collection.
static FILES: SharedFaces<PathBuf> = SharedFaces::new();

/// The bytes of the installed font file at `path`, read once for every
/// [`FontSystem`].
fn file_bytes(path: &Path) -> Option<FaceData> {
	if let Some(data) = FILES.get(path) {
		return Some(data);
	}
	let data = std::fs::read(path)
		.map_err(|error| {
			tracing::warn!(path = %path.display(), error = %error, "cannot read installed font");
		})
		.ok()?;
	Some(FILES.share(path.to_owned(), data.into()))
}

/// Installs `pick` once per file and collection index, getting its bytes
/// from the caller only if the registry needs them.
fn load(
	fonts: &mut FontSystem,
	pick: &Pick,
	data: impl FnOnce() -> Option<FaceData>,
) -> Option<FaceId> {
	let key = &pick.key;
	if let Some(&id) = fonts.installed.loaded.get(key) {
		return Some(id);
	}
	let _span = tracing::debug_span!("font_load", path = %key.0.display(), index = key.1).entered();
	let data = data()?;
	let face = Face::new(data, key.1, None, pick.italic, false, None, FaceHandle::default())
		.map_err(|error| {
			tracing::warn!(path = %key.0.display(), error = %error, "cannot parse installed font");
		})
		.ok()?;
	let id = fonts.push_face(face);
	tracing::debug!(id, path = %key.0.display(), "fallback font loaded");
	fonts.installed.loaded.insert(key.clone(), id);
	Some(id)
}

/// A counter of changes to the installed fonts, for retrying family lookups
/// that missed: the platform's directories are scanned once per process
/// ([`FontSystem::add_font_dir`] forgets the misses itself), so it counts
/// [`register_font_folder`]'s.
pub fn installed_generation() -> u64 {
	GENERATION.load(Ordering::Relaxed)
}

/// Installed family `name` at CSS `weight` and style, plus whether italic
/// must be synthesized. The system UI and monospace keys have no installed
/// counterpart here: they resolve through [`FontSystem::alias`].
pub fn system(
	fonts: &mut FontSystem,
	name: &str,
	weight: f32,
	italic: bool,
	width: f32,
) -> Option<(FaceId, bool)> {
	if name == SYSTEM_UI || name == SYSTEM_MONO {
		return None;
	}
	let registered = registered();
	let indexes = indexes(fonts.installed.extra.as_ref(), registered.as_ref());
	let (pick, synthetic) = pick_family(indexes, name, weight, italic, width)?;
	load(fonts, &pick, || file_bytes(&pick.key.0)).map(|face| (face, synthetic))
}

/// The CSS weight of regular text.
const REGULAR: u16 = 400;

/// An installed face drawing Latin text (the preferred families for `a`,
/// else the first installed face mapping it): what text draws with when
/// nothing registered or aliased resolves, as fontconfig's default font
/// does for Chrome on Linux. Never deferred: text needs a primary font.
pub fn latin(fonts: &mut FontSystem) -> Option<FaceId> {
	let query = Query { ch: 'a', presentation: Presentation::Text, weight: REGULAR };
	fonts
		.installed
		.cascade
		.search(fonts.installed.extra.as_ref(), query)?
		.install(fonts)
}

/// Cascade fallback for `ch` in `presentation` after `primary`: the first
/// cascade-only face ([`FontSystem::add_fallback_data`], in registration
/// order) that maps it, then installed faces: the preferred families of its
/// script (the emoji families for emoji presentation), faces earlier scans
/// picked, then a coverage scan of every installed face. Like Chrome's
/// cascade it never walks the `@font-face` families, which draw only runs
/// that name them, nor the private-use fallback
/// ([`FontSystem::add_private_use_fallback`]), which answers private-use
/// characters ahead of this cascade. Faces of the presentation (color for
/// emoji) win; a face of the other one is the last resort. An installed
/// family draws with its face at CSS `weight`; the installed pick is cached
/// per codepoint, presentation and weight, once a deferred search
/// ([`FontSystem::defer_fallback`]) settles.
pub fn fallback(
	fonts: &mut FontSystem,
	primary: FaceId,
	ch: char,
	presentation: Presentation,
	weight: u16,
) -> Option<FaceId> {
	let color = presentation == Presentation::Emoji;
	let mut other = None;
	for &id in &fonts.cascade_faces {
		if id != primary && fonts.faces[id as usize].glyph(ch) != 0 {
			if fonts.faces[id as usize].color == color {
				return Some(id);
			}
			other.get_or_insert(id);
		}
	}
	let query = Query { ch, presentation, weight };
	fonts.installed.sync();
	let found = if let Some(&found) = fonts.installed.chars.get(&query) {
		found
	} else if let Some(answer) = fonts.installed.pick(query) {
		let found = answer.and_then(|face| face.install(fonts));
		fonts.installed.chars.insert(query, found);
		found
	} else {
		None
	};
	match found.filter(|&id| id != primary) {
		Some(id) if fonts.faces[id as usize].color == color => Some(id),
		found => other.or(found),
	}
}

/// A selected installed face with all the bytes needed to install it.
struct PreparedFace {
	pick:  Pick,
	data:  FaceData,
	color: bool,
}

impl PreparedFace {
	fn read(pick: Pick) -> Answer {
		let (path, index) = &pick.key;
		let data = file_bytes(path)?;
		let font = FontRef::from_index(&data, *index)
			.inspect_err(|error| {
				tracing::warn!(path = %path.display(), %error, "cannot parse installed font");
			})
			.ok()?;
		let color = has_color_tables(&font);
		Some(Arc::new(Self { pick, data, color }))
	}

	fn install(&self, fonts: &mut FontSystem) -> Option<FaceId> {
		load(fonts, &self.pick, || Some(self.data.clone()))
	}

	/// The presentation of this face, if it maps `ch`.
	fn presentation(&self, ch: char) -> Option<bool> {
		let font = FontRef::from_index(&self.data, self.pick.key.1).ok()?;
		font.charmap().map(ch)?;
		Some(self.color)
	}
}

/// The reusable, I/O-capable part of installed fallback, independent of the
/// font system's face IDs.
#[derive(Default)]
struct Cascade {
	indexes:   SmallVec<[Arc<Index>; 3]>,
	preferred: HashMap<(&'static str, u16), Answer>,
	scanned:   Vec<(u16, Arc<PreparedFace>)>,
}

impl Cascade {
	/// Finds the first candidate of the requested presentation, else the
	/// first of the other. A preferred family is tried at the requested
	/// weight, then in its regular face, which may map characters its others
	/// lack.
	fn search(&mut self, extra: Option<&Arc<Index>>, query: Query) -> Answer {
		let registered = registered();
		let indexes = indexes(extra, registered.as_ref());
		if !self
			.indexes
			.iter()
			.map(Arc::as_ptr)
			.eq(indexes.clone().map(Arc::as_ptr))
		{
			self.indexes = indexes.cloned().collect();
			self.preferred.clear();
			self.scanned.clear();
		}
		let Query { ch, presentation, weight } = query;
		let color = presentation == Presentation::Emoji;
		let mut other = None;
		for &family in preferred(ch, presentation).iter().copied().flatten() {
			for weight in std::iter::once(weight).chain((weight != REGULAR).then_some(REGULAR)) {
				let face = self.preferred.entry((family, weight)).or_insert_with(|| {
					let (pick, _) = pick_family(&self.indexes, family, f32::from(weight), false, 100.0)?;
					PreparedFace::read(pick)
				});
				if let Some(face) = face
					&& let Some(found) = face.presentation(ch)
				{
					if found == color {
						return Some(Arc::clone(face));
					}
					other.get_or_insert_with(|| Arc::clone(face));
				}
			}
		}
		for (scanned, face) in &self.scanned {
			if *scanned == weight
				&& let Some(found) = face.presentation(ch)
			{
				if found == color {
					return Some(Arc::clone(face));
				}
				other.get_or_insert_with(|| Arc::clone(face));
			}
		}
		self
			.scan(ch, Some(color), weight)
			.or(other)
			.or_else(|| self.scan(ch, None, weight))
	}

	/// Finds a face by coverage and remembers it for searches at the same
	/// weight.
	fn scan(&mut self, ch: char, color: Option<bool>, weight: u16) -> Answer {
		let pick = self
			.indexes
			.iter()
			.find_map(|index| index.covering(ch, color, weight))?;
		let face = PreparedFace::read(pick)?;
		if !self
			.scanned
			.iter()
			.any(|(w, known)| *w == weight && known.pick.key == face.pick.key)
		{
			self.scanned.push((weight, Arc::clone(&face)));
		}
		Some(face)
	}
}

/// Simplified Chinese families (Windows, Linux, macOS).
const SC: &[&str] = &[
	"Microsoft YaHei",
	"Microsoft YaHei UI",
	"DengXian",
	"SimSun",
	"Noto Sans CJK SC",
	"Noto Sans SC",
	"Source Han Sans SC",
	"Source Han Sans CN",
	"WenQuanYi Micro Hei",
	"WenQuanYi Zen Hei",
	"Droid Sans Fallback",
	"AR PL UMing CN",
	"PingFang SC",
	"Hiragino Sans GB",
];
/// Traditional Chinese families.
const TC: &[&str] = &[
	"Microsoft JhengHei",
	"Microsoft JhengHei UI",
	"PMingLiU",
	"MingLiU",
	"Noto Sans CJK TC",
	"Noto Sans CJK HK",
	"Noto Sans TC",
	"Source Han Sans TC",
	"Source Han Sans TW",
	"AR PL UMing TW",
	"PingFang TC",
];
/// Japanese families.
const JA: &[&str] = &[
	"Yu Gothic UI",
	"Yu Gothic",
	"Meiryo",
	"MS Gothic",
	"Noto Sans CJK JP",
	"Noto Sans JP",
	"Source Han Sans JP",
	"IPAexGothic",
	"IPAGothic",
	"TakaoGothic",
	"VL Gothic",
	"Hiragino Sans",
];
/// Korean families.
const KO: &[&str] = &[
	"Malgun Gothic",
	"Noto Sans CJK KR",
	"Noto Sans KR",
	"Source Han Sans KR",
	"NanumGothic",
	"UnDotum",
	"Apple SD Gothic Neo",
];
/// Emoji families, color first.
const EMOJI: &[&str] = &[
	"Segoe UI Emoji",
	"Noto Color Emoji",
	"Apple Color Emoji",
	"Twemoji",
	"Twitter Color Emoji",
	"JoyPixels",
	"OpenMoji",
	"Segoe UI Symbol",
	"Noto Emoji",
	"Symbola",
];
/// Every other script and symbols: Windows' UI and script families, then
/// the common Linux pan-Unicode families and Android's UI family.
const OTHER: &[&str] = &[
	"Segoe UI",
	"Segoe UI Symbol",
	"Segoe UI Historic",
	"Nirmala UI",
	"Leelawadee UI",
	"Ebrima",
	"Gadugi",
	"Myanmar Text",
	"Mongolian Baiti",
	"Microsoft Himalaya",
	"Cambria Math",
	"Noto Sans",
	"DejaVu Sans",
	"Noto Sans Symbols",
	"Noto Sans Symbols 2",
	"Noto Sans Math",
	"Liberation Sans",
	"FreeSans",
	"FreeSerif",
	"Symbola",
	"Roboto",
];

/// Han preference by the user's locale (`LC_ALL`, `LC_CTYPE`, `LANG`):
/// Japanese, Korean or Traditional Chinese glyph forms first where the
/// locale asks for them, Simplified Chinese otherwise.
static HAN: LazyLock<[&[&str]; 4]> = LazyLock::new(|| {
	let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
		.iter()
		.filter_map(|key| env::var(key).ok())
		.find(|value| !value.is_empty())
		.unwrap_or_default()
		.to_ascii_lowercase();
	if locale.starts_with("ja") {
		[JA, SC, TC, KO]
	} else if locale.starts_with("ko") {
		[KO, SC, TC, JA]
	} else if ["zh_tw", "zh_hk", "zh_mo", "zh-tw", "zh-hk", "zh-mo"]
		.iter()
		.any(|prefix| locale.starts_with(prefix))
	{
		[TC, SC, JA, KO]
	} else {
		[SC, TC, JA, KO]
	}
});

/// Preferred fallback family lists for `ch` in `presentation`, in order: the
/// emoji families for emoji presentation, else those of `ch`'s script (the
/// symbol families before the emoji ones for emoji-default characters and
/// the pictographic plane, whose text-default emoji often have no text
/// glyph installed).
fn preferred(ch: char, presentation: Presentation) -> &'static [&'static [&'static str]] {
	if presentation == Presentation::Emoji {
		return &[EMOJI];
	}
	match ch as u32 {
		0x1100..=0x11ff | 0x3130..=0x318f | 0xa960..=0xa97f | 0xac00..=0xd7ff => &[KO, SC, TC, JA],
		0x3040..=0x30ff | 0x31f0..=0x31ff | 0xff66..=0xff9f => &[JA, SC, TC, KO],
		_ if cjk_shared(ch) => &*HAN,
		0x1_f000..=0x1_faff => &[OTHER, EMOJI],
		_ if emoji_presentation(ch) => &[OTHER, EMOJI],
		_ => &[OTHER],
	}
}

/// The platform's font directories, user directories first: on Linux and the
/// BSDs the XDG data directories' `fonts` (NixOS profiles included) and the
/// directories fontconfig's `fonts.conf` lists; on Windows the system and
/// per-user font folders; on Android the system's fonts and the ones the
/// device maker adds; none elsewhere (see [`PLATFORM_FONTS`]).
fn platform_dirs() -> Vec<PathBuf> {
	#[allow(unused_mut, reason = "empty on targets without platform font directories")]
	let mut dirs = Vec::new();
	#[cfg(windows)]
	{
		let windows = env::var_os("WINDIR")
			.or_else(|| env::var_os("SystemRoot"))
			.map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
		dirs.push(windows.join("Fonts"));
		if let Some(local) = env::var_os("LOCALAPPDATA") {
			dirs.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
		}
	}
	#[cfg(target_os = "android")]
	dirs.extend(["/system/fonts", "/product/fonts", "/system_ext/fonts"].map(PathBuf::from));
	#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
	{
		let home = env::var_os("HOME")
			.filter(|home| !home.is_empty())
			.map(PathBuf::from);
		let data_home = env::var_os("XDG_DATA_HOME")
			.filter(|dir| !dir.is_empty())
			.map(PathBuf::from)
			.or_else(|| home.as_ref().map(|home| home.join(".local/share")));
		dirs.extend(data_home.map(|dir| dir.join("fonts")));
		dirs.extend(home.as_ref().map(|home| home.join(".fonts")));
		dirs.extend(fontconfig_dirs(home.as_deref()));
		let data_dirs = env::var_os("XDG_DATA_DIRS")
			.filter(|dirs| !dirs.is_empty())
			.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
		for dir in env::split_paths(&data_dirs) {
			dirs.push(dir.join("fonts"));
			// NixOS links `fonts.packages` here (`fonts.fontDir.enable`).
			dirs.push(dir.join("X11/fonts"));
		}
		dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
	}
	dedupe(dirs)
}

/// The `<dir>`s of fontconfig's configuration (`$FONTCONFIG_FILE` or
/// `/etc/fonts/fonts.conf` with its includes, the user's `fonts.conf`
/// among them), `~` expanded against `home`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn fontconfig_dirs(home: Option<&Path>) -> Vec<PathBuf> {
	let mut config = fontconfig_parser::FontConfig::default();
	let file = env::var_os("FONTCONFIG_FILE")
		.filter(|file| !file.is_empty())
		.map_or_else(|| PathBuf::from("/etc/fonts/fonts.conf"), PathBuf::from);
	// A missing or broken configuration leaves the well-known directories.
	if let Err(error) = config.merge_config(&file) {
		tracing::debug!(path = %file.display(), error = %error, "fontconfig directories unavailable");
	}
	config
		.dirs
		.into_iter()
		.filter_map(|dir| match dir.path.strip_prefix("~") {
			Ok(rest) => home.map(|home| home.join(rest)),
			Err(_) => Some(dir.path),
		})
		.collect()
}

/// Existing directories of `dirs`, canonical, in order, without ones nested
/// in another (the scan is recursive).
fn dedupe(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
	let mut out: Vec<PathBuf> = Vec::new();
	for dir in dirs {
		let Ok(dir) = dir.canonicalize() else {
			continue;
		};
		if !dir.is_dir() || out.iter().any(|kept| dir.starts_with(kept)) {
			continue;
		}
		out.retain(|kept| !kept.starts_with(&dir));
		out.push(dir);
	}
	out
}

#[cfg(test)]
mod tests {
	use std::{env, fs, process, time::Duration};

	use stencil_i18n::Locale;

	use super::*;
	use crate::TextStyle;

	/// A font file with nothing but a `name` table: the PostScript name and
	/// `families` by Windows language id, in ascending order.
	fn named_font(postscript: &str, families: &[(u16, &str)]) -> Vec<u8> {
		let records: Vec<(u16, u16, &str)> = families
			.iter()
			.map(|&(language, name)| (language, 1, name))
			.chain([(0x0409, 6, postscript)])
			.collect();
		let storage = 6 + 12 * records.len();
		let mut strings: Vec<u8> = Vec::new();
		let mut name: Vec<u8> = [0, records.len() as u16, storage as u16]
			.into_iter()
			.flat_map(u16::to_be_bytes)
			.collect();
		for (language, id, text) in records {
			let start = strings.len();
			strings.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
			let length = strings.len() - start;
			name.extend(
				[3, 1, language, id, length as u16, start as u16]
					.into_iter()
					.flat_map(u16::to_be_bytes),
			);
		}
		name.extend(strings);
		let mut font = vec![0, 1, 0, 0, 0, 1, 0, 16, 0, 0, 0, 0];
		font.extend(b"name");
		for word in [0, 28, name.len() as u32] {
			font.extend(word.to_be_bytes());
		}
		font.extend(name);
		font
	}

	#[test]
	fn every_shipped_language_finds_its_localized_family_name() {
		const NAMES: &[(u16, &str)] = &[
			(0x0401, "ar"),
			(0x0402, "bg"),
			(0x0404, "zh-Hant"),
			(0x0405, "cs"),
			(0x0406, "da"),
			(0x0407, "de"),
			(0x0408, "el"),
			(0x0409, "Canonical"),
			(0x040a, "es"),
			(0x040b, "fi"),
			(0x040c, "fr"),
			(0x040d, "he"),
			(0x040e, "hu"),
			(0x0410, "it"),
			(0x0411, "ja"),
			(0x0412, "ko"),
			(0x0413, "nl"),
			(0x0414, "nb"),
			(0x0415, "pl"),
			(0x0416, "pt-BR"),
			(0x0418, "ro"),
			(0x0419, "ru"),
			(0x041a, "hr"),
			(0x041b, "sk"),
			(0x041d, "sv"),
			(0x041e, "th"),
			(0x041f, "tr"),
			(0x0420, "ur"),
			(0x0421, "id"),
			(0x0422, "uk"),
			(0x0425, "et"),
			(0x0427, "lt"),
			(0x0429, "fa"),
			(0x042a, "vi"),
			(0x0439, "hi"),
			(0x043e, "ms"),
			(0x043f, "kk"),
			(0x045b, "si"),
			(0x0464, "fil"),
			(0x0804, "zh-Hans"),
			(0x0816, "pt-PT"),
			(0x081a, "Serbian in Latin"),
			(0x0845, "bn"),
			(0x0c04, "Hong Kong"),
			(0x0c1a, "sr"),
		];
		let data = named_font("Canonical", NAMES);
		let names = localized_names(&FontRef::new(&data).unwrap());
		for locale in crate::i18n::CATALOG.locales() {
			if locale == Locale::EN {
				continue;
			}
			let entries = names
				.iter()
				.map(|(tag, name)| (tag.as_str(), name.as_str()));
			assert_eq!(
				pick_localized_name(entries, "Canonical", &locale).as_deref(),
				Some(locale.tag())
			);
		}
	}

	/// A font file whose cmap maps `chars` to glyph 1, one format 12 group
	/// each, beside the `name` table fontdb lists it by.
	fn mapped_font(name: &str, chars: impl IntoIterator<Item = char>) -> Vec<u8> {
		let named = named_font(name, &[(0x0409, name)]);
		let groups: Vec<u8> = chars
			.into_iter()
			.flat_map(|ch| [u32::from(ch), u32::from(ch), 1])
			.flat_map(u32::to_be_bytes)
			.collect();
		let mut cmap: Vec<u8> = [0u16, 1, 3, 10, 0, 12, 12, 0]
			.into_iter()
			.flat_map(u16::to_be_bytes)
			.collect();
		for word in [16 + groups.len() as u32, 0, groups.len() as u32 / 12] {
			cmap.extend(word.to_be_bytes());
		}
		cmap.extend(groups);
		let mut font = vec![0, 1, 0, 0, 0, 2, 0, 32, 0, 1, 0, 0];
		for (tag, offset, len) in
			[(b"cmap", 44, cmap.len()), (b"name", 44 + cmap.len(), named.len() - 28)]
		{
			font.extend(tag);
			for word in [0, offset as u32, len as u32] {
				font.extend(word.to_be_bytes());
			}
		}
		font.extend(cmap);
		font.extend(&named[28..]);
		font
	}

	/// A window's fallback never reads installed fonts on the calling thread:
	/// a worker does and wakes it, then the character draws. One no font maps
	/// settles as a miss, told once, and asks for no further layout.
	#[test]
	fn deferred_fallback_reads_installed_fonts_on_a_worker() {
		// Unassigned characters: no font of the machine running this maps them.
		const MAPPED: char = '\u{378}';
		const UNMAPPED: char = '\u{379}';
		const PREFERRED: char = '\u{380}';
		let dir = env::temp_dir().join(format!("stencil-text-deferred-{}", process::id()));
		fs::create_dir_all(&dir).unwrap();
		fs::write(dir.join("a.ttf"), mapped_font("Other", ['\u{4e00}'])).unwrap();
		fs::write(dir.join("b.ttf"), mapped_font("Mapped", [MAPPED])).unwrap();
		fs::write(dir.join("preferred.ttf"), mapped_font("Segoe UI", [PREFERRED])).unwrap();
		let style = TextStyle::default();
		let system = |index| {
			let mut fonts = FontSystem::new();
			let geist = include_bytes!("../../../tests/fixtures/GeistVariable.ttf");
			fonts
				.add_face_data("Geist", geist.as_slice(), (100.0, 900.0), false)
				.unwrap();
			if let Some(index) = index {
				fonts.installed.extra = Some(index);
			} else {
				fonts.add_font_dir(&dir);
			}
			fonts
		};
		let drawn = |fonts: &mut FontSystem, ch| fonts.face_for_char(&style, ch).is_some();
		let mut warm = system(None);
		assert!(drawn(&mut warm, MAPPED), "without a wake the lookup reads the fonts itself");
		let warm_index = warm.installed.extra.take().unwrap();
		drop(warm);

		// Another window can inherit cached cmaps, but no resident font bytes.
		for (ch, mapped, index) in [
			(MAPPED, true, None),
			(UNMAPPED, false, None),
			(PREFERRED, true, None),
			(MAPPED, true, Some(warm_index)),
		] {
			let warmed = index.is_some();
			let mut fonts = system(index);
			let (told, missing) = flume::unbounded();
			fonts.on_missing(move |ch| told.send(ch).unwrap());
			let (tx, woken) = flume::unbounded();
			fonts.defer_fallback(Wake::Channel(tx));
			let before = fonts.cascade_generation();
			assert!(!drawn(&mut fonts, ch), "{ch:?}: no font is read yet");
			assert!(missing.is_empty(), "{ch:?}: a search under way is no miss");
			woken
				.recv_timeout(Duration::from_secs(60))
				.expect("the worker wakes the window");
			if warmed {
				// Consuming the result must not reopen the file.
				fs::remove_file(dir.join("b.ttf")).unwrap();
			}
			let settled = fonts.cascade_generation();
			assert_ne!(settled, before, "{ch:?}: laid-out text shapes again");
			for _ in 0..2 {
				assert_eq!(drawn(&mut fonts, ch), mapped, "{ch:?}");
			}
			assert_eq!(missing.drain().count(), usize::from(!mapped), "{ch:?}");
			assert_eq!(fonts.cascade_generation(), settled, "{ch:?}: nothing lays out again");
		}
		fs::remove_dir_all(&dir).unwrap();
	}

	/// Fixture `file` of family `from` as a face of `family` (no longer than
	/// `from`; spaces, which [`family_key`] drops, pad it) of `weight`.
	fn installed_as(file: &str, from: &str, family: &str, weight: u16) -> Vec<u8> {
		let mut data = fs::read(Path::new("tests/fixtures").join(file)).unwrap();
		let wide =
			|name: &str| -> Vec<u8> { name.encode_utf16().flat_map(u16::to_be_bytes).collect() };
		let family = format!("{family:<width$}", width = from.len());
		for (from, to) in [(wide(from), wide(&family)), (from.into(), family.clone().into_bytes())] {
			while let Some(at) = data.windows(from.len()).position(|bytes| bytes == from) {
				data[at..at + to.len()].copy_from_slice(&to);
			}
		}
		let os2 = data
			.windows(4)
			.position(|tag| tag == b"OS/2")
			.map(|record| u32::from_be_bytes(*data[record + 8..].first_chunk().unwrap()) as usize)
			.unwrap();
		data[os2 + 4..os2 + 6].copy_from_slice(&weight.to_be_bytes());
		data
	}

	/// Fallback text takes the fallback family's face of its own weight,
	/// though a variable primary face serves every weight itself, and the
	/// family's regular face for a character the bold one lacks.
	#[test]
	fn fallback_faces_follow_the_weight_of_the_text() {
		use crate::Family;
		// The first preferred family of `█`, which Geist and Excalifont lack.
		const FAMILY: &str = "Segoe UI";
		let ioskeley = |weight, file| installed_as(file, "Ioskeley Mono Term", FAMILY, weight);
		let regular = ioskeley(400, "IoskeleyMonoTerm-Regular.ttf");
		let bold = ioskeley(700, "IoskeleyMonoTerm-Medium.ttf");
		let lacking = installed_as("Excalifont-Regular.ttf", "Excalifont", FAMILY, 700);
		let drawn = |heavy: &[u8], weights: &[f32]| -> Vec<Vec<u8>> {
			let dir = env::temp_dir().join(format!("stencil-text-weights-{}", process::id()));
			fs::create_dir_all(&dir).unwrap();
			fs::write(dir.join("regular.ttf"), &regular).unwrap();
			fs::write(dir.join("bold.ttf"), heavy).unwrap();
			let mut fonts = FontSystem::new();
			let geist = Path::new("tests/fixtures/GeistVariable.ttf");
			fonts
				.add_face("Geist", geist, (100.0, 900.0), false)
				.unwrap();
			fonts.add_font_dir(&dir);
			let faces = weights
				.iter()
				.map(|&weight| {
					let families = vec![Family::Named("Geist".to_owned())];
					let style = TextStyle { weight, ..TextStyle::with_families(families) };
					fonts.face_for_char(&style, '█').unwrap().1.data.to_vec()
				})
				.collect();
			fs::remove_dir_all(&dir).unwrap();
			faces
		};
		let faces = drawn(&bold, &[400.0, 700.0, 400.0]);
		assert!(faces[0] == regular && faces[2] == regular, "regular text draws regular");
		assert!(faces[1] == bold, "bold text draws bold");
		assert!(drawn(&lacking, &[700.0]) == [regular.clone()], "the bold face lacks it");
	}

	/// A family only a coverage scan finds draws with its face at the text's
	/// weight too, unless that face lacks the character.
	#[test]
	fn coverage_scans_follow_the_weight_of_the_text() {
		let dir = env::temp_dir().join(format!("stencil-text-scan-weights-{}", process::id()));
		fs::create_dir_all(&dir).unwrap();
		for (name, file, from, weight) in [
			("regular.ttf", "IoskeleyMonoTerm-Regular.ttf", "Ioskeley Mono Term", 400),
			("bold.ttf", "IoskeleyMonoTerm-Medium.ttf", "Ioskeley Mono Term", 700),
			("light.ttf", "Excalifont-Regular.ttf", "Excalifont", 300),
		] {
			fs::write(dir.join(name), installed_as(file, from, "Scanned", weight)).unwrap();
		}
		let index = Index::scan(std::slice::from_ref(&dir));
		let picks = [300, 400, 700].map(|weight| {
			let pick = index.covering('█', Some(false), weight).unwrap();
			pick.key.0.file_name().unwrap().to_owned()
		});
		fs::remove_dir_all(&dir).unwrap();
		assert_eq!(picks, ["regular.ttf", "regular.ttf", "bold.ttf"]);
	}

	#[test]
	fn a_family_wins_over_another_one_localized_to_its_name() {
		let dir = env::temp_dir().join(format!("stencil-text-canonical-{}", process::id()));
		fs::create_dir_all(&dir).unwrap();
		fs::write(dir.join("a.ttf"), named_font("A", &[(0x0409, "Old Song"), (0x0411, "Song")]))
			.unwrap();
		fs::write(dir.join("b.ttf"), named_font("B", &[(0x0409, "Song"), (0x0411, "Uta")])).unwrap();
		let index = Index::scan(std::slice::from_ref(&dir));
		let files = |name: &str| -> Vec<&std::ffi::OsStr> {
			index.names[&family_key(name)]
				.iter()
				.map(|&id| file(index.db.face(id).unwrap()).file_name().unwrap())
				.collect()
		};
		let (song, old, localized) = (files("Song"), files("Old Song"), files("Uta"));
		fs::remove_dir_all(&dir).unwrap();
		assert_eq!(song, ["b.ttf"]);
		assert_eq!(old, ["a.ttf"]);
		assert_eq!(localized, ["b.ttf"]);
	}
}
