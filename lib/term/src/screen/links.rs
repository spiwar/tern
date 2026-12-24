//! OSC 8 hyperlinks: the pool of ids cells refer to.
//!
//! A printed cell stores only a numeric id ([`crate::cell::Cell::link`], the
//! [`crate::Run::link`] the renderer sees); this module maps it back to the
//! URL. Ids are never reused while a cell may still reference them: the pool
//! only grows, and when it reaches kitty's ceiling the whole pool is compacted
//! and every surviving cell is renumbered.

use std::{collections::HashMap, sync::Arc};

use super::Screen;
use crate::cell::Line;

/// Longest identifier kept from `id=` in the OSC 8 parameters, in bytes.
const MAX_ID_LEN: usize = 256;

/// Longest pool key (`<id>:<url>`) kept, in bytes: 2048 including the
/// terminating NUL, so the key itself is at most 2046 bytes.
const MAX_KEY_LEN: usize = 2046;

/// The pool never holds more ids than fit in a `u16`.
const MAX_HYPERLINKS: usize = u16::MAX as usize;

/// Minimum growth between automatic compactions (kitty collects every 8192
/// additions when the screen has no large linked scrollback).
const ADDS_BEFORE_GC: usize = 8192;

/// Maximum newly allocated pool key+URL bytes between automatic compactions,
/// bounding unprinted OSC 8 churn even when historical scrollback links exist.
const MAX_BYTES_BEFORE_GC: usize = 16 << 20;

/// One pooled hyperlink: the deduplication key (`<id>:<url>`, truncated) and
/// the URL cells report.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
	/// `<id>:<url>`, both truncated to the limits above; shared with the
	/// lookup map so compactions neither clone nor reallocate keys.
	key:        Arc<[u8]>,
	/// Byte offset in `key` where the URL starts (right after the first `:`),
	/// or `usize::MAX` when `key[url_offset..]` is not valid UTF-8 and
	/// `url_lossy` holds the lossily decoded copy.
	url_offset: usize,
	/// Populated only for non-UTF-8 URLs (rare); empty for valid UTF-8 keys so
	/// inserting a link allocates once (`Arc<[u8]>`) instead of twice.
	url_lossy:  String,
}

impl Default for Entry {
	fn default() -> Self {
		Self { key: Arc::from(&[][..]), url_offset: 0, url_lossy: String::new() }
	}
}

impl Entry {
	fn from_key(key: Arc<[u8]>) -> (Self, usize) {
		let offset = memchr::memchr(b':', &key).map_or(0, |i| i + 1);
		let url_bytes = &key[offset..];
		if std::str::from_utf8(url_bytes).is_ok() {
			let bytes = key.len();
			(Self { key, url_offset: offset, url_lossy: String::new() }, bytes)
		} else {
			let decoded = String::from_utf8_lossy(url_bytes).into_owned();
			let bytes = key.len() + decoded.len();
			(Self { key, url_offset: usize::MAX, url_lossy: decoded }, bytes)
		}
	}

	fn url(&self) -> &str {
		if self.url_offset == usize::MAX {
			self.url_lossy.as_str()
		} else {
			// SAFETY: `Entry::from_key` verified `&self.key[self.url_offset..]`
			// is valid UTF-8 (and `Default` uses empty `key` with offset 0).
			unsafe { std::str::from_utf8_unchecked(&self.key[self.url_offset..]) }
		}
	}
}

/// The hyperlinks printed on a screen, indexed by id.
///
/// Id 0 means "no hyperlink" and is never allocated; the first real id is 1,
/// as in kitty.
#[derive(Clone, Debug)]
pub(crate) struct HyperlinkPool {
	/// Entries by id; index 0 is the "no hyperlink" placeholder.
	entries:        Vec<Entry>,
	/// Truncated key → id.
	map:            HashMap<Arc<[u8]>, u32>,
	/// New entries inserted since the last compaction.
	adds_since_gc:  usize,
	/// Key and URL payload bytes inserted since the last compaction.
	bytes_since_gc: usize,
	/// Entry-addition threshold before the next automatic compaction.
	gc_interval:    usize,
}

impl HyperlinkPool {
	/// An empty pool (`id 0` is already taken).
	pub(super) fn new() -> Self {
		Self {
			entries:        vec![Entry::default()],
			map:            HashMap::default(),
			adds_since_gc:  0,
			bytes_since_gc: 0,
			gc_interval:    ADDS_BEFORE_GC,
		}
	}

	/// Every pooled key, in id order from id 1 (snapshots).
	pub(super) fn keys(&self) -> impl Iterator<Item = &[u8]> {
		self.entries.iter().skip(1).map(|e| &*e.key)
	}

	/// A pool holding `keys` as ids 1, 2, … (from [`HyperlinkPool::keys`]).
	pub(super) fn from_keys(keys: Vec<Vec<u8>>) -> Self {
		let mut pool = Self::new();
		pool.entries.reserve(keys.len());
		pool.map.reserve(keys.len());
		for key in keys {
			let id = u32::try_from(pool.entries.len()).unwrap_or(u32::MAX);
			let key: Arc<[u8]> = Arc::from(key);
			let (entry, _) = Entry::from_key(Arc::clone(&key));
			pool.map.insert(key, id);
			pool.entries.push(entry);
		}
		pool
	}

	/// Whether the pool holds no real hyperlink.
	const fn is_empty(&self) -> bool {
		self.entries.len() <= 1
	}

	/// The URL of `id`, if it is still known.
	fn url(&self, id: u32) -> Option<&str> {
		self.entries.get(id as usize).map(Entry::url)
	}

	/// Inserts `key` (already verified absent from `self.map`) into the pool,
	/// returning `None` when the pool is full.
	fn insert_new_key(&mut self, key: &[u8]) -> Option<u32> {
		if self.entries.len() >= MAX_HYPERLINKS {
			return None;
		}
		let new_id = self.entries.len() as u32;
		let shared: Arc<[u8]> = Arc::from(key);
		let (entry, added_bytes) = Entry::from_key(Arc::clone(&shared));
		self.entries.push(entry);
		self.map.insert(shared, new_id);
		self.adds_since_gc += 1;
		self.bytes_since_gc += added_bytes;
		Some(new_id)
	}

	/// The id for (`id`, `url`), adding it to the pool if new. `None` when
	/// the pool is full even after discarding scrollback hyperlinks.
	#[cfg(test)]
	fn id_for(&mut self, id: &[u8], url: &[u8]) -> Option<u32> {
		let mut buf = [0u8; MAX_KEY_LEN];
		let key = write_pool_key(id, url, &mut buf);
		if let Some(&found) = self.map.get(key) {
			return Some(found);
		}
		self.insert_new_key(key)
	}

	/// Whether automatic preserving compaction should run before inserting a
	/// new entry.
	const fn needs_collection(&self) -> bool {
		self.entries.len() >= MAX_HYPERLINKS
			|| self.adds_since_gc >= self.gc_interval
			|| self.bytes_since_gc >= MAX_BYTES_BEFORE_GC
	}

	/// Replaces the pool with the compacted one built by the caller and sets
	/// the next compaction interval.
	///
	/// When cold pages carry links, scales the next automatic collection
	/// interval to amortize full-scrollback remaps against surviving links
	/// (while [`MAX_BYTES_BEFORE_GC`] and [`MAX_HYPERLINKS`] still bound
	/// unprinted payload churn and pool capacity).
	fn replace(&mut self, entries: Vec<Entry>, map: HashMap<Arc<[u8]>, u32>, has_cold_links: bool) {
		let surviving = entries.len().saturating_sub(1);
		self.entries = entries;
		self.map = map;
		self.adds_since_gc = 0;
		self.bytes_since_gc = 0;
		self.gc_interval = if has_cold_links {
			surviving.saturating_mul(2).max(ADDS_BEFORE_GC)
		} else {
			ADDS_BEFORE_GC
		};
	}
}

/// Formats the pool key into `out`: the identifier truncated to
/// [`MAX_ID_LEN`] bytes, a colon, the URL, truncated to [`MAX_KEY_LEN`] bytes.
fn write_pool_key<'a>(id: &[u8], url: &[u8], out: &'a mut [u8; MAX_KEY_LEN]) -> &'a [u8] {
	let id = &id[..id.len().min(MAX_ID_LEN)];
	let id_len = id.len();
	out[..id_len].copy_from_slice(id);
	out[id_len] = b':';
	let rest = MAX_KEY_LEN - id_len - 1;
	let url_len = url.len().min(rest);
	out[id_len + 1..id_len + 1 + url_len].copy_from_slice(&url[..url_len]);
	&out[..id_len + 1 + url_len]
}

impl Screen {
	/// The URL of hyperlink `id` (a [`crate::Run::link`]), if it is still
	/// known.
	#[must_use]
	pub fn hyperlink(&self, id: u32) -> Option<&str> {
		self.vt.links.url(id)
	}

	/// The hyperlink printed cells take (0 = none), for tests and the
	/// embedder's own bookkeeping.
	#[must_use]
	pub const fn active_hyperlink(&self) -> u32 {
		self.vt.active_link
	}

	/// OSC 8: makes (`id`, `url`) the hyperlink printed cells take. An empty
	/// `url`, or hyperlinks being disallowed by the config, clears it, as in
	/// kitty.
	pub(super) fn activate_hyperlink(&mut self, id: Option<&[u8]>, url: &[u8]) {
		if !self.config.allow_hyperlinks || url.is_empty() {
			self.vt.active_link = 0;
			return;
		}
		let id = id.unwrap_or_default();
		let mut buf = [0u8; MAX_KEY_LEN];
		let key = write_pool_key(id, url, &mut buf);
		if let Some(&found) = self.vt.links.map.get(key) {
			self.vt.active_link = found;
			return;
		}
		if self.vt.links.needs_collection() {
			// When the 16-bit pool is genuinely full, try preserving scrollback
			// first; if nothing was reclaimed (every slot is still live in
			// scrollback), fall through to the scrollback-clearing pass below.
			self.compact_hyperlinks(true, true);
		}
		self.vt.active_link = if let Some(new_id) = self.vt.links.insert_new_key(key) {
			new_id
		} else {
			// Still full: drop the scrollback's hyperlinks (kitty does the
			// same) and try once more.
			self.compact_hyperlinks(false, true);
			self.vt.links.insert_new_key(key).unwrap_or(0)
		};
	}

	/// Compacts the hyperlink pool, keeping the hyperlinks of the scrollback.
	///
	/// Ids are renumbered: read them from the cells again after calling this.
	pub fn garbage_collect_hyperlinks(&mut self) {
		self.touch();
		self.compact_hyperlinks(true, false);
	}

	/// Compacts the hyperlink pool: renumbers the ids the live grid (and,
	/// when `preserve_history`, the scrollback) still references, drops the
	/// rest, and zeroes `active_link` when `clear_active` (the caller is about
	/// to set it, and a compaction cannot know it yet).
	fn compact_hyperlinks(&mut self, preserve_history: bool, clear_active: bool) {
		if self.vt.links.is_empty() {
			self.vt.links.adds_since_gc = 0;
			self.vt.links.bytes_since_gc = 0;
			self.vt.links.gc_interval = ADDS_BEFORE_GC;
			return;
		}
		if clear_active {
			self.vt.active_link = 0;
		}
		let mut old_entries = std::mem::take(&mut self.vt.links.entries);
		let mut remap = vec![u32::MAX; old_entries.len()];
		let mut entries = vec![Entry::default()];
		// A hyperlink set but not yet printed is not referenced by any cell,
		// so it would be dropped and `active_link` left dangling; keep it.
		if self.vt.active_link != 0 {
			let old = self.vt.active_link as usize;
			if let Some(slot) = old_entries.get_mut(old) {
				let entry = std::mem::take(slot);
				let new = entries.len() as u32;
				entries.push(entry);
				remap[old] = new;
				self.vt.active_link = new;
			} else {
				self.vt.active_link = 0;
			}
		}
		// Pages an interactive resize parked come back when it settles.
		let mut parked = self.scroll.deferred_history.as_mut();
		if preserve_history {
			let mut remap_id = |old| map_link_id(old, &mut old_entries, &mut remap, &mut entries);
			if let Some(parked) = &mut parked {
				parked.history.remap_links(&mut remap_id);
			}
			self.scroll.history.remap_links(&mut remap_id);
			// Folded and over-budget lines come back into the scrollback.
			self
				.shell
				.elided
				.for_each_mut(&mut |line| remap_line(line, &mut old_entries, &mut remap, &mut entries));
		} else {
			// Not preserving them would otherwise leave the scrollback's ids
			// pointing at unrelated hyperlinks of the new pool; kitty leaves
			// them dangling, we clear them.
			let mut clear = |line: &mut Line| {
				if !line.has_links() {
					return false;
				}
				let mut had = false;
				for cell in line.cells_mut() {
					if cell.link() != 0 {
						had = true;
						cell.set_link(0);
					}
				}
				line.set_has_links(false);
				had
			};
			if let Some(parked) = &mut parked {
				parked.history.clear_links();
			}
			self.scroll.history.clear_links();
			self.shell.elided.for_each_mut(&mut clear);
		}
		if let Some(main) = &mut self.scroll.main_stash {
			for line in main.iter_mut() {
				remap_line(line, &mut old_entries, &mut remap, &mut entries);
			}
		}
		for line in &mut self.grid {
			remap_line(line, &mut old_entries, &mut remap, &mut entries);
		}
		// Reuse the existing hash table allocation when clearing instead of
		// allocating and freeing a fresh map on every compaction.
		let mut keys = std::mem::take(&mut self.vt.links.map);
		keys.clear();
		keys.reserve(entries.len());
		for (id, entry) in entries.iter().enumerate().skip(1) {
			keys.insert(Arc::clone(&entry.key), id as u32);
		}
		let has_cold_links = preserve_history
			&& (self.scroll.history.has_linked_cold_pages()
				|| self
					.scroll
					.deferred_history
					.as_ref()
					.is_some_and(|parked| parked.history.has_linked_cold_pages()));
		self.vt.links.replace(entries, keys, has_cold_links);
		// A mirror reads the ids of scrollback pages it has yet to ask for with
		// the links it was given: once they mean others, it starts over.
		if remap
			.iter()
			.enumerate()
			.any(|(old, &new)| new != u32::MAX && new as usize != old)
		{
			self.renumber(0);
		}
	}
}

/// Maps one non-zero hyperlink id `old` into the compacted pool, assigning a
/// fresh sequential id on first sight.
#[inline]
fn map_link_id(
	old: u32,
	old_entries: &mut [Entry],
	remap: &mut [u32],
	entries: &mut Vec<Entry>,
) -> u32 {
	let idx = old as usize;
	let Some(&mapped) = remap.get(idx) else {
		return 0;
	};
	if mapped != u32::MAX {
		return mapped;
	}
	if entries.len() >= MAX_HYPERLINKS {
		remap[idx] = 0;
		return 0;
	}
	let entry = std::mem::take(&mut old_entries[idx]);
	let next = entries.len() as u32;
	entries.push(entry);
	remap[idx] = next;
	next
}

/// Renumbers the hyperlink of every cell of `line`, adding the old ids it
/// meets to the new pool as `1, 2, …` in visit order (as kitty does); true
/// when an id changed.
fn remap_line(
	line: &mut Line,
	old_entries: &mut [Entry],
	remap: &mut [u32],
	entries: &mut Vec<Entry>,
) -> bool {
	if !line.has_links() {
		return false;
	}
	let mut changed = false;
	let mut any_link = false;
	for cell in line.cells_mut() {
		let old = cell.link();
		if old == 0 {
			continue;
		}
		let new = map_link_id(old, old_entries, remap, entries);
		changed |= new != old;
		any_link |= new != 0;
		cell.set_link(new);
	}
	line.set_has_links(any_link);
	changed
}

#[cfg(test)]
mod tests {
	use super::Screen;
	use crate::config::Config;

	/// Sets the active hyperlink with an OSC 8 escape code (`id` may be
	/// absent, `url` empty to clear it).
	fn set_link(screen: &mut Screen, url: &str, id: Option<&str>) {
		let mut sequence = format!("\x1b]8;id={};{url}", id.unwrap_or(""));
		sequence.push('\u{7}');
		screen.feed(sequence.as_bytes());
	}

	/// The hyperlink ids of one grid row.
	fn ids(screen: &Screen, row: usize) -> Vec<u32> {
		screen.grid[row]
			.cells()
			.iter()
			.map(|cell| cell.link())
			.collect()
	}

	#[test]
	fn printed_cells_carry_the_active_hyperlink() {
		let mut screen = Screen::new(5, 2);
		assert_eq!(ids(&screen, 0), [0, 0, 0, 0, 0]);
		// A wide character takes two cells, both linked.
		set_link(&mut screen, "wide-chars", Some("XX"));
		screen.feed("状".as_bytes());
		assert_eq!(ids(&screen, 0), [1, 1, 0, 0, 0]);
		assert_eq!(screen.hyperlink(1), Some("wide-chars"));
		// A different id and url is a different hyperlink; setting the same
		// pair again finds the same one, not a new id.
		set_link(&mut screen, "url-a", Some("a"));
		screen.feed(b"ab");
		set_link(&mut screen, "url-a", Some("a"));
		screen.feed(b"c");
		assert_eq!(screen.active_hyperlink(), 2);
		assert_eq!(screen.hyperlink(2), Some("url-a"));
		assert_eq!(ids(&screen, 0), [1, 1, 2, 2, 2]);
		// Clearing the link leaves the cells that already carry one alone.
		set_link(&mut screen, "", None);
		screen.feed(b"d");
		assert_eq!(ids(&screen, 0), [1, 1, 2, 2, 2]);
		assert_eq!(ids(&screen, 1), [0, 0, 0, 0, 0]);
		// The public runs carry the id, which is how a renderer finds the
		// link.
		let runs = screen.runs(0);
		assert!(runs.iter().any(|run| run.link == 1 && run.text == "状"), "{runs:?}");
		assert!(runs.iter().any(|run| run.link == 2 && run.text == "abc"), "{runs:?}");
	}

	#[test]
	fn malformed_osc8_is_ignored() {
		let mut screen = Screen::new(3, 2);
		// No `;` at all.
		screen.feed(b"\x1b]8moo\x07");
		assert_eq!(screen.active_hyperlink(), 0);
		screen.feed(b"\x1b]8;moo\x07");
		assert_eq!(screen.active_hyperlink(), 0);
		// The parameters are everything before the first `;` of the payload,
		// so the url may itself contain `;`; the first non-empty `id=` wins.
		screen.feed(b"\x1b]8;moo:x=z:id=xyz:id=abc;http://yay;.com\x07");
		screen.feed(b"a");
		// The same id and url is the same hyperlink.
		screen.feed(b"\x1b]8;id=xyz;http://yay;.com\x07");
		screen.feed(b"b");
		assert_eq!(ids(&screen, 0), [1, 1, 0]);
		assert_eq!(screen.hyperlink(1), Some("http://yay;.com"));
		// `id=` with an empty identifier counts as no id at all.
		screen.feed(b"\x1b[1;3H\x1b]8;id=;http://yay;.com\x07");
		screen.feed(b"c");
		assert_eq!(ids(&screen, 0), [1, 1, 2]);
	}

	#[test]
	fn identifiers_and_urls_are_truncated_like_kitty() {
		// The pool key is `<id truncated to 256 bytes>:<url>`, 2046 bytes
		// long at most.
		let mut screen = Screen::new(3, 2);
		let long = "u".repeat(2048);
		set_link(&mut screen, &long, None);
		screen.feed(b"a");
		assert_eq!(screen.hyperlink(1), Some("u".repeat(2045).as_str()));

		let mut screen = Screen::new(3, 2);
		set_link(&mut screen, &long, Some(&"i".repeat(300)));
		screen.feed(b"a");
		assert_eq!(screen.hyperlink(1), Some("u".repeat(2045 - 256).as_str()));
	}

	#[test]
	fn hyperlinks_can_be_disabled() {
		let config = Config { allow_hyperlinks: false, ..Config::default() };
		let mut screen = Screen::with_config(3, 2, config);
		set_link(&mut screen, "url", Some("id"));
		screen.feed(b"a");
		assert_eq!(screen.active_hyperlink(), 0);
		assert_eq!(ids(&screen, 0), [0, 0, 0]);
	}

	#[test]
	fn garbage_collection_renumbers_live_hyperlinks() {
		let mut screen = Screen::new(5, 3);
		set_link(&mut screen, "1", None);
		screen.feed(b"1");
		set_link(&mut screen, "2", None);
		screen.feed(b"2");
		set_link(&mut screen, "3", None);
		screen.feed(b"3");
		assert_eq!(ids(&screen, 0), [1, 2, 3, 0, 0]);
		// Overwrite the second cell with an unlinked character.
		screen.feed(b"\x1b[1;2H");
		set_link(&mut screen, "", None);
		screen.feed(b"X");
		assert_eq!(ids(&screen, 0), [1, 0, 3, 0, 0]);
		screen.garbage_collect_hyperlinks();
		// The used ids are renumbered in visit order, the dropped one is
		// gone.
		assert_eq!(ids(&screen, 0), [1, 0, 2, 0, 0]);
		assert_eq!(screen.hyperlink(1), Some("1"));
		assert_eq!(screen.hyperlink(2), Some("3"));
		assert_eq!(screen.hyperlink(3), None);
	}

	/// A screen 40 columns wide that printed `links` lines, each its number
	/// linked to it, then `plain` empty ones.
	fn linked_lines(links: usize, plain: usize, scrollback_lines: usize) -> Screen {
		let config = Config { scrollback_lines, ..Config::default() };
		let mut screen = Screen::with_config(40, 10, config);
		for i in 0..links {
			set_link(&mut screen, &format!("url{i}"), None);
			screen.feed(format!("{i}\r\n").as_bytes());
		}
		set_link(&mut screen, "", None);
		screen.feed("\r\n".repeat(plain).as_bytes());
		screen
	}

	/// Each kept line that shows a number, with the URL its link opens.
	fn opened(screen: &Screen) -> Vec<(String, Option<String>)> {
		(0..screen.scroll.history.len())
			.filter_map(|i| {
				let line = screen.scroll.history.get(i)?;
				let text: String = line
					.cells()
					.iter()
					.map(|cell| cell.ch())
					.filter(char::is_ascii_digit)
					.collect();
				let link = line.cells().first()?.link();
				(!text.is_empty()).then(|| (text, screen.hyperlink(link).map(str::to_owned)))
			})
			.collect()
	}

	/// An interactive resize parks the older scrollback until it settles: a
	/// collection meanwhile must renumber its links too, or they open
	/// whatever took their numbers.
	#[test]
	fn a_collection_during_an_interactive_resize_keeps_the_parked_links() {
		let mut screen = linked_lines(2000, 600, 10_000);
		screen.resize_interactive(39, 10);
		assert!(screen.scroll.deferred_history.is_some(), "the older lines are parked");
		set_link(&mut screen, "new", None);
		screen.feed(b"x");
		screen.garbage_collect_hyperlinks();
		screen.settle_reflow();
		let opened = opened(&screen);
		assert_eq!(opened.len(), 2000);
		for (line, url) in opened {
			assert_eq!(url, Some(format!("url{line}")));
		}
	}

	/// A mirror resolves the ids of the scrollback pages it asks for later
	/// with the links of its first snapshot, so a collection that gives links
	/// other ids has to change the generation it asks with.
	#[test]
	fn a_collection_that_renumbers_links_ends_a_mirrors_paging() {
		// The oldest linked lines left the scrollback, so the ids move up.
		let mut screen = linked_lines(500, 100, 400);
		let (generation, end) = (screen.history_generation(), screen.lines_pushed());
		screen.garbage_collect_hyperlinks();
		assert!(!screen.history_numbered_below(generation, end));
		// Nothing moves the second time: the mirror's pages still tile.
		let generation = screen.history_generation();
		screen.garbage_collect_hyperlinks();
		assert!(screen.history_numbered_below(generation, end));
	}

	#[test]
	fn garbage_collection_drops_links_that_left_the_screen() {
		let config = Config { scrollback_lines: 1, ..Config::default() };
		let mut screen = Screen::with_config(5, 3, config);
		set_link(&mut screen, "gone", None);
		screen.feed(b"a");
		set_link(&mut screen, "", None);
		// Scroll the line with the link out of the scrollback.
		for _ in 0..6 {
			screen.feed(b"\r\n");
		}
		screen.garbage_collect_hyperlinks();
		assert_eq!(screen.hyperlink(1), None);
		assert_eq!(screen.hyperlink(2), None);
		// A hyperlink still on the screen survives, renumbered, and the
		// active one is kept alive.
		set_link(&mut screen, "kept", None);
		screen.feed(b"b");
		screen.garbage_collect_hyperlinks();
		assert_eq!(screen.active_hyperlink(), 1);
		assert_eq!(screen.hyperlink(1), Some("kept"));
		assert_eq!(ids(&screen, 2), [1, 0, 0, 0, 0]);
	}

	#[test]
	fn garbage_collection_remaps_cold_scrollback_pages_preserving_urls() {
		let config = Config { scrollback_lines: 600, ..Config::default() };
		let mut screen = Screen::with_config(20, 4, config);
		// Push a dead link that scrolls out past `scrollback_lines`, then
		// several cold pages with links and link-free pages in between.
		set_link(&mut screen, "evicted", None);
		screen.feed(b"evict\r\n");
		set_link(&mut screen, "", None);
		for i in 0..700 {
			if i == 150 {
				set_link(&mut screen, "https://cold-one.example", None);
				screen.feed(b"one\r\n");
				set_link(&mut screen, "", None);
			} else if i == 450 {
				set_link(&mut screen, "https://cold-two.example", None);
				screen.feed("漢\r\n".as_bytes());
				set_link(&mut screen, "", None);
			} else {
				screen.feed(b"plain\r\n");
			}
		}
		set_link(&mut screen, "https://live.example", None);
		screen.feed(b"live");
		set_link(&mut screen, "", None);
		screen.garbage_collect_hyperlinks();
		// Evicted link is dropped; surviving cold and grid links are renumbered
		// 1..=3 in oldest-first visit order.
		assert_eq!(screen.hyperlink(1), Some("https://cold-one.example"));
		assert_eq!(screen.hyperlink(2), Some("https://cold-two.example"));
		assert_eq!(screen.hyperlink(3), Some("https://live.example"));
		assert_eq!(screen.hyperlink(4), None);
		let grid_link = screen.grid[3].cells()[0].link();
		assert_eq!(grid_link, 3);
		let mut cold_links = Vec::new();
		screen.scroll.history.visit(|line| {
			for cell in line.cells() {
				if cell.link() != 0 && cold_links.last() != Some(&cell.link()) {
					cold_links.push(cell.link());
				}
			}
		});
		assert_eq!(cold_links, vec![1, 2]);
	}

	/// Populates `screen` with `count` distinct live hyperlinks distributed
	/// across cold scrollback lines (100 cells per line) so high-occupancy pool
	/// tests run quickly without formatting 65k escape sequences.
	fn populate_scrollback_links(screen: &mut Screen, count: usize) {
		use crate::cell::{Cell, Line, Style};
		let mut next = 0usize;
		while next < count {
			let n = (count - next).min(100);
			let mut cells = Vec::with_capacity(n);
			for i in 0..n {
				let url = format!("https://h.example/{}", next + i);
				let id = screen
					.vt
					.links
					.id_for(b"", url.as_bytes())
					.expect("pool has room");
				cells.push(Cell::text('x', Style::DEFAULT, id));
			}
			screen.scroll.history.push_back(Line::from_cells(cells));
			next += n;
		}
		// Force cold paging beyond the hot tail.
		for _ in 0..300 {
			screen
				.scroll
				.history
				.push_back(Line::blank(10, crate::cell::Color::Default));
		}
	}

	#[test]
	fn high_occupancy_pool_preserves_scrollback_links_until_genuinely_full() {
		let config = Config { scrollback_lines: 2_000, ..Config::default() };
		let mut screen = Screen::with_config(20, 4, config);
		populate_scrollback_links(&mut screen, 63_000);
		assert_eq!(screen.vt.links.entries.len(), 63_001);

		// Re-activating an existing link succeeds without clearing scrollback.
		set_link(&mut screen, "https://h.example/0", None);
		assert_eq!(screen.active_hyperlink(), 1);
		assert_eq!(screen.hyperlink(63_000), Some("https://h.example/62999"));

		// Activating a new link while slots remain preserves every scrollback
		// link even when automatic collection runs.
		screen.vt.links.adds_since_gc = super::ADDS_BEFORE_GC;
		set_link(&mut screen, "https://fresh.example/new", None);
		let new_id = screen.active_hyperlink();
		assert_ne!(new_id, 0);
		assert_eq!(screen.hyperlink(new_id), Some("https://fresh.example/new"));
		assert_eq!(screen.hyperlink(1), Some("https://h.example/0"));
		assert_eq!(screen.hyperlink(63_000), Some("https://h.example/62999"));
	}

	#[test]
	fn full_pool_drops_scrollback_links_only_when_no_slot_remains() {
		let config = Config { scrollback_lines: 2_000, ..Config::default() };
		let mut screen = Screen::with_config(20, 4, config);
		// Reserve 1 slot for a live grid link and fill all remaining slots
		// (`MAX_HYPERLINKS - 2`, since id 0 is the placeholder) in scrollback.
		let scroll_links = super::MAX_HYPERLINKS - 2;
		populate_scrollback_links(&mut screen, scroll_links);
		set_link(&mut screen, "https://grid.example/keep", None);
		screen.feed(b"g");
		assert_eq!(screen.vt.links.entries.len(), super::MAX_HYPERLINKS);

		// Looking up an existing link at full capacity must still preserve all
		// scrollback links.
		set_link(&mut screen, "https://h.example/42", None);
		assert_eq!(screen.hyperlink(screen.active_hyperlink()), Some("https://h.example/42"));
		assert_eq!(screen.vt.links.entries.len(), super::MAX_HYPERLINKS);

		// Inserting one genuinely new link now exhausts the 16-bit pool,
		// dropping scrollback links while preserving the grid link.
		set_link(&mut screen, "https://overflow.example/new", None);
		let new_id = screen.active_hyperlink();
		assert_ne!(new_id, 0);
		assert_eq!(screen.hyperlink(new_id), Some("https://overflow.example/new"));
		let grid_link = screen.grid[0].cells()[0].link();
		assert_ne!(grid_link, 0);
		assert_eq!(screen.hyperlink(grid_link), Some("https://grid.example/keep"));
		assert_eq!(screen.vt.links.entries.len(), 3);

		// Snapshot save + restore and direct scrollback reads must both observe
		// every cleared cold-page cell with link id 0 (no dangling link ids).
		let snap = screen.scroll.history.save();
		let restored = crate::screen::scrollback::Scrollback::restore(snap).expect("valid snapshot");
		restored.visit(|line| {
			assert!(line.cells().iter().all(|c| c.link() == 0));
		});
		screen.scroll.history.visit(|line| {
			assert!(line.cells().iter().all(|c| c.link() == 0));
		});
	}

	#[test]
	fn one_linked_cold_page_does_not_allow_unbounded_churn() {
		let config = Config { scrollback_lines: 1_000, ..Config::default() };
		let mut screen = Screen::with_config(20, 4, config);
		set_link(&mut screen, "https://historical.example/only", None);
		screen.feed(b"kept\r\n");
		set_link(&mut screen, "", None);
		for _ in 0..400 {
			screen.feed(b"plain\r\n");
		}
		assert!(screen.scroll.history.has_linked_cold_pages());

		// Churn 12,000 large unprinted hyperlinks (~3 KiB each = ~36 MiB if
		// uncollected); automatic GC must keep the pool small while preserving
		// the historical cold link.
		let pad = "a".repeat(1_500);
		for i in 0..12_000 {
			let url = format!("https://churn.example/{i}/{pad}");
			set_link(&mut screen, &url, None);
		}
		assert!(
			screen.vt.links.entries.len() < super::ADDS_BEFORE_GC,
			"expected churn to be collected, got {} entries",
			screen.vt.links.entries.len()
		);
		assert_eq!(screen.hyperlink(1), Some("https://historical.example/only"));
	}
}
