//! In-process patch application (`git apply` semantics) for
//! [`GitRepo`](super::GitRepo): to the worktree or an index, forward or
//! reversed, with an optional 3-way fallback.

use std::{
	collections::BTreeMap,
	fs,
	io::BufWriter,
	path::{Component, Path, PathBuf},
	time::Duration,
};

use gix::{
	bstr::{BStr, ByteSlice},
	index::entry::{Flags, Mode, Stage, Stat},
	merge::tree::TreatAsUnresolved,
	objs::tree::EntryKind,
};
use stencil_i18n::tr;

use super::{GitRepo, filter::WorktreeFilter, open::load_index_or_head};
use crate::{
	error::{Error, Result},
	types::ApplyOptions,
};

/// How long a cached apply waits for another git process (a `git status`
/// refreshing stat data, an agent's `git add`) to release the index lock
/// before it fails.
const INDEX_LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileEntry {
	id:            gix::ObjectId,
	mode:          Mode,
	/// Index entry carries git's intent-to-add flag (`git add -N`): the path
	/// is promised but has no staged content yet.
	intent_to_add: bool,
}
impl FileEntry {
	const fn new(id: gix::ObjectId, mode: Mode) -> Self {
		Self { id, mode, intent_to_add: false }
	}
}

#[derive(Clone, Debug)]
struct FilePatch<'a> {
	old_path: Option<&'a str>,
	new_path: Option<&'a str>,
	old_mode: Option<Mode>,
	new_mode: Option<Mode>,
	old_oid:  Option<&'a str>,
	new_oid:  Option<&'a str>,
	hunks:    Vec<Hunk<'a>>,
	binary:   Vec<BinaryBlock<'a>>,
}

#[derive(Clone, Debug)]
struct Hunk<'a> {
	old_start: usize,
	old_count: usize,
	new_start: usize,
	new_count: usize,
	lines:     Vec<HunkLine<'a>>,
}

#[derive(Clone, Copy, Debug)]
struct HunkLine<'a> {
	kind:       u8,
	data:       &'a [u8],
	no_newline: bool,
}

#[derive(Clone, Debug)]
struct BinaryBlock<'a> {
	kind:    BinaryKind,
	size:    usize,
	encoded: Vec<&'a str>,
}

#[derive(Clone, Copy, Debug)]
enum BinaryKind {
	Literal,
	Delta,
}

#[derive(Debug)]
enum ApplyFailure {
	Context(String),
	Invalid(String),
}

impl ApplyFailure {
	fn invalid(key: &str) -> Self {
		Self::Invalid(tr!(key).into_owned())
	}

	fn into_error(self) -> Error {
		let message = match self {
			Self::Context(message) | Self::Invalid(message) => message,
		};
		Error::PatchFailed { message }
	}
}

impl GitRepo {
	/// Apply a git-format patch to the worktree or index.
	pub fn apply_patch(&self, patch_text: &str, options: &ApplyOptions) -> Result<()> {
		if patch_text.trim().is_empty() {
			return Ok(());
		}
		let _span = tracing::debug_span!(
			"apply_patch",
			bytes = patch_text.len(),
			cached = options.cached,
			reverse = options.reverse
		)
		.entered();
		let patches = parse_patch(patch_text).map_err(ApplyFailure::into_error)?;
		let repo = self.gix()?;
		if options.cached {
			// Locked before the read: a concurrent writer's entries are
			// neither lost to nor overwritten by this one.
			let lock = lock_index(&repo, options.index_path.as_deref())?;
			let previous = load_index_at(&repo, options.index_path.as_deref())?;
			let mut overlay = IndexOverlay::new(previous.as_ref());
			apply_patches(&repo, &mut overlay, &patches, options)?;
			return write_index_overlay_at(&repo, &overlay, lock);
		}
		let mut filter = apply_filter(&repo, &patches, options.reverse)?;
		let mut state = patch_worktree_map(self, &repo, &mut filter, &patches, options.reverse)?;
		apply_patches(&repo, &mut state, &patches, options)?;
		write_patch_worktree(self, &repo, &mut filter, &patches, options.reverse, &state)
	}
}

fn parse_patch(text: &str) -> std::result::Result<Vec<FilePatch<'_>>, ApplyFailure> {
	let starts: Vec<_> = text
		.match_indices("diff --git ")
		.filter(|(idx, _)| *idx == 0 || text.as_bytes()[idx - 1] == b'\n')
		.map(|(idx, _)| idx)
		.collect();
	if starts.is_empty() {
		return Err(ApplyFailure::invalid("patch.missing_diff_header"));
	}
	let mut files = Vec::with_capacity(starts.len());
	for (position, start) in starts.iter().copied().enumerate() {
		let end = starts.get(position + 1).copied().unwrap_or(text.len());
		files.push(parse_file_patch(&text[start..end])?);
	}
	Ok(files)
}

fn parse_file_patch<'a>(raw: &'a str) -> std::result::Result<FilePatch<'a>, ApplyFailure> {
	let lines: Vec<&'a str> = raw.split_inclusive('\n').collect();
	let first = lines
		.first()
		.map_or_default(|line| line.trim_end_matches('\n'));
	let paths = first
		.strip_prefix("diff --git ")
		.ok_or_else(|| ApplyFailure::invalid("patch.invalid_diff_header"))?;
	let (old_token, new_token) = split_diff_paths(paths)?;
	let mut patch = FilePatch {
		old_path: Some(strip_side_path(old_token, b'a')),
		new_path: Some(strip_side_path(new_token, b'b')),
		old_mode: None,
		new_mode: None,
		old_oid:  None,
		new_oid:  None,
		hunks:    Vec::new(),
		binary:   Vec::new(),
	};
	let mut index = 1;
	while index < lines.len() {
		let line = lines[index].trim_end_matches('\n');
		if let Some(value) = line.strip_prefix("old mode ") {
			patch.old_mode = parse_mode(value);
		} else if let Some(value) = line.strip_prefix("new mode ") {
			patch.new_mode = parse_mode(value);
		} else if let Some(value) = line.strip_prefix("new file mode ") {
			patch.old_path = None;
			patch.new_mode = parse_mode(value);
		} else if let Some(value) = line.strip_prefix("deleted file mode ") {
			patch.new_path = None;
			patch.old_mode = parse_mode(value);
		} else if let Some(value) = line.strip_prefix("rename from ") {
			patch.old_path = Some(unquote_path(value));
		} else if let Some(value) = line.strip_prefix("rename to ") {
			patch.new_path = Some(unquote_path(value));
		} else if let Some(value) = line.strip_prefix("index ") {
			let ids = value.split_whitespace().next().unwrap_or_default();
			if let Some((old, new)) = ids.split_once("..") {
				patch.old_oid = Some(old);
				patch.new_oid = Some(new);
			}
			if let Some(mode) = value.split_whitespace().nth(1).and_then(parse_mode) {
				patch.old_mode.get_or_insert(mode);
				patch.new_mode.get_or_insert(mode);
			}
		} else if let Some(value) = line.strip_prefix("--- ") {
			patch.old_path = parse_marker_path(value, b'a');
		} else if let Some(value) = line.strip_prefix("+++ ") {
			patch.new_path = parse_marker_path(value, b'b');
		} else if line.starts_with("@@") {
			let (hunk, next) = parse_hunk(&lines, index)?;
			patch.hunks.push(hunk);
			index = next;
			continue;
		} else if line == "GIT binary patch" {
			index += 1;
			while index < lines.len() {
				let header = lines[index].trim_end_matches('\n');
				let Some((kind, size)) = parse_binary_header(header) else {
					break;
				};
				index += 1;
				let mut encoded = Vec::new();
				while index < lines.len() {
					let data = lines[index].trim_end_matches('\n');
					if data.is_empty() {
						index += 1;
						break;
					}
					if parse_binary_header(data).is_some() {
						break;
					}
					encoded.push(data);
					index += 1;
				}
				patch.binary.push(BinaryBlock { kind, size, encoded });
			}
			continue;
		}
		index += 1;
	}
	if patch.hunks.is_empty()
		&& patch.binary.is_empty()
		&& patch.old_path == patch.new_path
		&& patch.old_mode == patch.new_mode
	{
		return Err(ApplyFailure::invalid("patch.no_change"));
	}
	Ok(patch)
}

fn split_diff_paths(paths: &str) -> std::result::Result<(&str, &str), ApplyFailure> {
	if paths.starts_with('"') {
		return Err(ApplyFailure::invalid("patch.quoted_diff_paths"));
	}
	paths
		.split_once(' ')
		.ok_or_else(|| ApplyFailure::invalid("patch.invalid_diff_paths"))
}

fn unquote_path(path: &str) -> &str {
	path.trim_matches('"')
}

fn strip_side_path(token: &str, side: u8) -> &str {
	let stripped = match token.as_bytes() {
		[first, b'/', ..] if *first == side => &token[2..],
		_ => token,
	};
	unquote_path(stripped)
}

fn parse_marker_path(value: &str, side: u8) -> Option<&str> {
	let path = value.split('\t').next().unwrap_or(value);
	if path == "/dev/null" {
		None
	} else {
		Some(strip_side_path(path, side))
	}
}

fn parse_mode(value: &str) -> Option<Mode> {
	let bits = u32::from_str_radix(value.trim(), 8).ok()?;
	Mode::from_bits(bits)
}

fn parse_hunk<'a>(
	lines: &[&'a str],
	start: usize,
) -> std::result::Result<(Hunk<'a>, usize), ApplyFailure> {
	let header = lines[start].trim_end_matches('\n');
	let (old_start, old_count, new_start, new_count) = parse_hunk_header(header)?;
	let remaining = lines.len().saturating_sub(start + 1);
	let mut body: Vec<HunkLine<'a>> = Vec::with_capacity(old_count.max(new_count).min(remaining));
	let mut index = start + 1;
	while index < lines.len() {
		let line = lines[index];
		let bare = line.trim_end_matches('\n');
		if bare.starts_with("@@") || bare.starts_with("diff --git ") || bare == "GIT binary patch" {
			break;
		}
		let Some(kind @ (b' ' | b'+' | b'-')) = bare.as_bytes().first().copied() else {
			if bare == "\\ No newline at end of file" {
				let Some(previous) = body.last_mut() else {
					return Err(ApplyFailure::invalid("patch.orphan_no_newline_marker"));
				};
				previous.no_newline = true;
				index += 1;
				continue;
			}
			break;
		};
		body.push(HunkLine { kind, data: &bare.as_bytes()[1..], no_newline: false });
		index += 1;
	}
	let actual_old = body.iter().filter(|line| line.kind != b'+').count();
	let actual_new = body.iter().filter(|line| line.kind != b'-').count();
	if actual_old != old_count || actual_new != new_count {
		return Err(ApplyFailure::Invalid(tr!("patch.hunk_count_mismatch", header = header)));
	}
	Ok((Hunk { old_start, old_count, new_start, new_count, lines: body }, index))
}

fn parse_hunk_header(
	header: &str,
) -> std::result::Result<(usize, usize, usize, usize), ApplyFailure> {
	let body = header
		.strip_prefix("@@ -")
		.and_then(|value| value.split_once(" @@").map(|pair| pair.0))
		.ok_or_else(|| ApplyFailure::Invalid(tr!("patch.invalid_hunk_header", header = header)))?;
	let (old, new) = body
		.split_once(" +")
		.ok_or_else(|| ApplyFailure::Invalid(tr!("patch.invalid_hunk_header", header = header)))?;
	let parse_range = |value: &str| -> Option<(usize, usize)> {
		let (start, count) = value.split_once(',').unwrap_or((value, "1"));
		Some((start.parse().ok()?, count.parse().ok()?))
	};
	let (old_start, old_count) = parse_range(old)
		.ok_or_else(|| ApplyFailure::Invalid(tr!("patch.invalid_hunk_range", header = header)))?;
	let (new_start, new_count) = parse_range(new)
		.ok_or_else(|| ApplyFailure::Invalid(tr!("patch.invalid_hunk_range", header = header)))?;
	Ok((old_start, old_count, new_start, new_count))
}

fn parse_binary_header(line: &str) -> Option<(BinaryKind, usize)> {
	let (kind, size) = line.split_once(' ')?;
	let kind = match kind {
		"literal" => BinaryKind::Literal,
		"delta" => BinaryKind::Delta,
		_ => return None,
	};
	Some((kind, size.parse().ok()?))
}

/// Path-to-entry store mutated while applying patches: either the full
/// worktree map or an [`IndexOverlay`] that only tracks touched paths.
trait EntryStore {
	fn get(&self, path: &str) -> Option<FileEntry>;
	fn insert(&mut self, path: String, entry: FileEntry);
	fn remove(&mut self, path: &str);
}

impl EntryStore for BTreeMap<String, FileEntry> {
	fn get(&self, path: &str) -> Option<FileEntry> {
		Self::get(self, path).cloned()
	}

	fn insert(&mut self, path: String, entry: FileEntry) {
		Self::insert(self, path, entry);
	}

	fn remove(&mut self, path: &str) {
		Self::remove(self, path);
	}
}

/// Overlay over a git index holding only paths modified by the patch, avoiding
/// materializing a `BTreeMap<String, FileEntry>` for untouched entries.
struct IndexOverlay<'a> {
	base:    Option<&'a gix::index::File>,
	changes: BTreeMap<String, Option<FileEntry>>,
}

impl<'a> IndexOverlay<'a> {
	const fn new(base: Option<&'a gix::index::File>) -> Self {
		Self { base, changes: BTreeMap::new() }
	}
}

impl EntryStore for IndexOverlay<'_> {
	fn get(&self, path: &str) -> Option<FileEntry> {
		if let Some(entry) = self.changes.get(path) {
			return entry.clone();
		}
		let index = self.base?;
		let entry = index.entry_by_path_and_stage(BStr::new(path), Stage::Unconflicted)?;
		Some(FileEntry {
			id:            entry.id,
			mode:          entry.mode,
			intent_to_add: entry.flags.contains(Flags::INTENT_TO_ADD),
		})
	}

	fn insert(&mut self, path: String, entry: FileEntry) {
		self.changes.insert(path, Some(entry));
	}

	fn remove(&mut self, path: &str) {
		if let Some(slot) = self.changes.get_mut(path) {
			*slot = None;
		} else {
			self.changes.insert(path.to_owned(), None);
		}
	}
}

fn apply_patches(
	repo: &gix::Repository,
	state: &mut impl EntryStore,
	patches: &[FilePatch<'_>],
	options: &ApplyOptions,
) -> Result<()> {
	for patch in patches {
		let (source_path, target_path, source_mode, target_mode) =
			patch_sides(patch, options.reverse);
		// A create patch may land on an intent-to-add entry: git treats the
		// promised path as absent and stages the real content over it.
		if source_path.is_none()
			&& target_path
				.and_then(|path| state.get(path))
				.is_some_and(|entry| !entry.intent_to_add)
		{
			return Err(Error::PatchFailed {
				message: tr!("patch.path_exists", path = target_path.unwrap_or_default()),
			});
		}
		let source = source_path.and_then(|path| state.get(path));
		if source_path.is_some() && source.is_none() {
			return Err(Error::PatchFailed {
				message: tr!("patch.path_not_found", path = source_path.unwrap_or_default()),
			});
		}
		if source_mode.is_some_and(|mode| source.as_ref().is_some_and(|entry| entry.mode != mode)) {
			return Err(Error::PatchFailed {
				message: tr!("patch.mode_mismatch", path = source_path.unwrap_or_default()),
			});
		}
		let source_bytes = match source.as_ref() {
			Some(entry) => blob_bytes(repo, entry.id)?,
			None => Vec::new(),
		};
		let direct = apply_file_bytes(patch, &source_bytes, options.reverse);
		let bytes = match direct {
			Ok(bytes) => bytes,
			Err(ApplyFailure::Context(_)) if options.three_way => {
				merge_patch_bytes(repo, patch, source.as_ref(), options.reverse)?
			},
			Err(err) => return Err(err.into_error()),
		};
		if let Some(path) = source_path
			&& target_path != Some(path)
		{
			state.remove(path);
		}
		if let Some(path) = target_path {
			validate_repo_path(path).map_err(ApplyFailure::into_error)?;
			let id = repo
				.write_blob(&bytes)
				.map_err(|err| Error::backend("git apply write blob", err))?
				.detach();
			let mode = target_mode
				.or_else(|| source.as_ref().map(|entry| entry.mode))
				.or(source_mode)
				.unwrap_or(Mode::FILE);
			state.insert(path.to_owned(), FileEntry::new(id, mode));
		}
	}
	Ok(())
}

const fn patch_sides<'a>(
	patch: &FilePatch<'a>,
	reverse: bool,
) -> (Option<&'a str>, Option<&'a str>, Option<Mode>, Option<Mode>) {
	if reverse {
		(patch.new_path, patch.old_path, patch.new_mode, patch.old_mode)
	} else {
		(patch.old_path, patch.new_path, patch.old_mode, patch.new_mode)
	}
}

fn apply_file_bytes(
	patch: &FilePatch<'_>,
	source: &[u8],
	reverse: bool,
) -> std::result::Result<Vec<u8>, ApplyFailure> {
	if !patch.binary.is_empty() {
		let block = if reverse {
			patch.binary.get(1).or_else(|| patch.binary.first())
		} else {
			patch.binary.first()
		}
		.ok_or_else(|| ApplyFailure::invalid("patch.missing_binary_data"))?;
		return decode_binary_block(block, source);
	}
	if patch.hunks.is_empty() {
		return Ok(source.to_vec());
	}
	let source_lines = split_lines(source);
	// The image each hunk applies to is always `head` (rewritten so far)
	// followed by the untouched `source_lines[tail..]`. Ascending hunks land in
	// the tail and copy forward; one reaching back into rewritten lines
	// (overlapping hunks) materializes the image and splices into it.
	let mut head: Vec<Line<'_>> = Vec::with_capacity(source_lines.len());
	let mut tail = 0;
	let mut offset: isize = 0;
	let mut expected_buf: Vec<Line<'_>> = Vec::new();
	let mut replacement_buf: Vec<Line<'_>> = Vec::new();
	for hunk in &patch.hunks {
		let (start, count) = fill_hunk_sides(hunk, reverse, &mut replacement_buf, &mut expected_buf);
		let position = if count == 0 {
			start as isize
		} else {
			start.saturating_sub(1) as isize
		} + offset;
		if position < 0 {
			return Err(ApplyFailure::Context(tr!("patch.hunk_before_file").into_owned()));
		}
		let position = position as usize;
		let applies = if position >= head.len() {
			let from = tail + (position - head.len());
			let end = from.saturating_add(expected_buf.len());
			let applies = source_lines.get(from..end) == Some(&expected_buf[..]);
			if applies {
				head.extend_from_slice(&source_lines[tail..from]);
				head.extend_from_slice(&replacement_buf);
				tail = end;
			}
			applies
		} else {
			head.extend_from_slice(&source_lines[tail..]);
			tail = source_lines.len();
			let range = position..position + expected_buf.len();
			let applies = head.get(range.clone()) == Some(&expected_buf[..]);
			if applies {
				head.splice(range, replacement_buf.iter().copied());
			}
			applies
		};
		if !applies {
			return Err(ApplyFailure::Context(tr!("patch.hunk_does_not_apply", line = start)));
		}
		offset += replacement_buf.len() as isize - expected_buf.len() as isize;
	}
	head.extend_from_slice(&source_lines[tail..]);
	let mut out = Vec::with_capacity(source.len());
	for line in head {
		out.extend_from_slice(line.data);
		if line.newline {
			out.push(b'\n');
		}
	}
	Ok(out)
}

/// One source or hunk line, borrowed: its bytes without the terminator and
/// whether a `\n` follows.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Line<'a> {
	data:    &'a [u8],
	newline: bool,
}

fn fill_hunk_sides<'a>(
	hunk: &Hunk<'a>,
	reverse: bool,
	replacement: &mut Vec<Line<'a>>,
	expected: &mut Vec<Line<'a>>,
) -> (usize, usize) {
	replacement.clear();
	expected.clear();
	let (old_dst, new_dst) = if reverse {
		(replacement, expected)
	} else {
		(expected, replacement)
	};
	for line in &hunk.lines {
		let content = Line { data: line.data, newline: !line.no_newline };
		if line.kind != b'+' {
			old_dst.push(content);
		}
		if line.kind != b'-' {
			new_dst.push(content);
		}
	}
	if reverse {
		(hunk.new_start, hunk.new_count)
	} else {
		(hunk.old_start, hunk.old_count)
	}
}

fn split_lines(bytes: &[u8]) -> Vec<Line<'_>> {
	let mut lines = Vec::new();
	let mut rest = bytes;
	while !rest.is_empty() {
		if let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
			lines.push(Line { data: &rest[..end], newline: true });
			rest = &rest[end + 1..];
		} else {
			lines.push(Line { data: rest, newline: false });
			break;
		}
	}
	lines
}

fn decode_binary_block(
	block: &BinaryBlock<'_>,
	base: &[u8],
) -> std::result::Result<Vec<u8>, ApplyFailure> {
	let mut compressed = Vec::with_capacity(block.encoded.len().saturating_mul(52));
	for line in &block.encoded {
		let bytes = line.as_bytes();
		let Some(prefix) = bytes.first().copied() else {
			return Err(ApplyFailure::invalid("patch.empty_binary_line"));
		};
		let decoded_len = match prefix {
			b'A'..=b'Z' => usize::from(prefix - b'A' + 1),
			b'a'..=b'z' => usize::from(prefix - b'a' + 27),
			_ => return Err(ApplyFailure::invalid("patch.invalid_binary_line_length")),
		};
		let base_len = compressed.len();
		for chunk in bytes[1..].chunks(5) {
			if chunk.len() != 5 {
				return Err(ApplyFailure::invalid("patch.truncated_base85_group"));
			}
			let mut value = 0_u32;
			for byte in chunk {
				let digit = u32::from(decode_base85(*byte)?);
				value = value
					.checked_mul(85)
					.and_then(|value| value.checked_add(digit))
					.ok_or_else(|| ApplyFailure::invalid("patch.base85_overflow"))?;
			}
			compressed.extend_from_slice(&value.to_be_bytes());
		}
		if decoded_len > compressed.len() - base_len {
			return Err(ApplyFailure::invalid("patch.binary_line_exceeds_payload"));
		}
		compressed.truncate(base_len + decoded_len);
	}
	let inflate_size = block.size;
	let mut inflated = vec![0; inflate_size];
	let mut decoder = gix::zlib::Inflate::default();
	let (status, consumed, written) = decoder
		.once(&compressed, &mut inflated)
		.map_err(|err| ApplyFailure::Invalid(tr!("patch.invalid_zlib", error = err.to_string())))?;
	if status != gix::zlib::Status::StreamEnd || consumed != compressed.len() {
		return Err(ApplyFailure::invalid("patch.incomplete_zlib"));
	}
	inflated.truncate(written);
	if inflated.len() != block.size {
		return Err(ApplyFailure::Invalid(tr!(
			"patch.binary_payload_size",
			actual = inflated.len(),
			expected = block.size,
		)));
	}
	match block.kind {
		BinaryKind::Literal => Ok(inflated),
		BinaryKind::Delta => apply_git_delta(base, &inflated),
	}
}

const BASE85_DECODE: [u8; 256] = {
	const ALPHABET: &[u8; 85] =
		b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
	let mut table = [0xff_u8; 256];
	let mut i = 0;
	while i < ALPHABET.len() {
		table[ALPHABET[i] as usize] = i as u8;
		i += 1;
	}
	table
};

fn decode_base85(byte: u8) -> std::result::Result<u8, ApplyFailure> {
	let digit = BASE85_DECODE[usize::from(byte)];
	if digit == 0xff {
		Err(ApplyFailure::Invalid(tr!("patch.invalid_base85_byte", byte = byte)))
	} else {
		Ok(digit)
	}
}

fn apply_git_delta(base: &[u8], delta: &[u8]) -> std::result::Result<Vec<u8>, ApplyFailure> {
	let mut cursor = 0;
	let base_size = read_delta_varint(delta, &mut cursor)?;
	let result_size = read_delta_varint(delta, &mut cursor)?;
	if base_size != base.len() {
		return Err(ApplyFailure::Context(tr!("patch.delta_base_size_mismatch").into_owned()));
	}
	let mut result = Vec::with_capacity(result_size);
	while cursor < delta.len() {
		let command = delta[cursor];
		cursor += 1;
		if command & 0x80 != 0 {
			let mut offset = 0_usize;
			let mut size = 0_usize;
			for bit in 0..4 {
				if command & (1 << bit) != 0 {
					offset |= usize::from(
						*delta
							.get(cursor)
							.ok_or_else(|| ApplyFailure::invalid("patch.truncated_delta_copy_offset"))?,
					) << (8 * bit);
					cursor += 1;
				}
			}
			for bit in 0..3 {
				if command & (1 << (4 + bit)) != 0 {
					size |= usize::from(
						*delta
							.get(cursor)
							.ok_or_else(|| ApplyFailure::invalid("patch.truncated_delta_copy_size"))?,
					) << (8 * bit);
					cursor += 1;
				}
			}
			if size == 0 {
				size = 0x1_0000;
			}
			let end = offset
				.checked_add(size)
				.ok_or_else(|| ApplyFailure::invalid("patch.delta_copy_overflow"))?;
			let slice = base
				.get(offset..end)
				.ok_or_else(|| ApplyFailure::invalid("patch.delta_copy_exceeds_base"))?;
			result.extend_from_slice(slice);
		} else if command != 0 {
			let count = usize::from(command);
			let end = cursor
				.checked_add(count)
				.ok_or_else(|| ApplyFailure::invalid("patch.delta_insert_overflow"))?;
			result.extend_from_slice(
				delta
					.get(cursor..end)
					.ok_or_else(|| ApplyFailure::invalid("patch.truncated_delta_insert"))?,
			);
			cursor = end;
		} else {
			return Err(ApplyFailure::invalid("patch.invalid_zero_delta_opcode"));
		}
	}
	if result.len() != result_size {
		return Err(ApplyFailure::invalid("patch.delta_result_length_mismatch"));
	}
	Ok(result)
}

fn read_delta_varint(data: &[u8], cursor: &mut usize) -> std::result::Result<usize, ApplyFailure> {
	let mut value = 0_usize;
	let mut shift = 0;
	loop {
		let byte = *data
			.get(*cursor)
			.ok_or_else(|| ApplyFailure::invalid("patch.truncated_delta_header"))?;
		*cursor += 1;
		value |= usize::from(byte & 0x7f)
			.checked_shl(shift)
			.ok_or_else(|| ApplyFailure::invalid("patch.delta_varint_overflow"))?;
		if byte & 0x80 == 0 {
			return Ok(value);
		}
		shift += 7;
		if shift >= usize::BITS {
			return Err(ApplyFailure::invalid("patch.delta_varint_overflow"));
		}
	}
}

fn merge_patch_bytes(
	repo: &gix::Repository,
	patch: &FilePatch<'_>,
	current: Option<&FileEntry>,
	reverse: bool,
) -> Result<Vec<u8>> {
	let old_oid = if reverse {
		patch.new_oid
	} else {
		patch.old_oid
	}
	.ok_or_else(|| Error::PatchFailed { message: tr!("patch.missing_index_base").into_owned() })?;
	let base_id = resolve_object(repo, old_oid)?;
	let base = blob_bytes(repo, base_id)?;
	let theirs = apply_file_bytes(patch, &base, reverse).map_err(ApplyFailure::into_error)?;
	let ours = current.map_or_else(|| Ok(Vec::new()), |entry| blob_bytes(repo, entry.id))?;
	if ours == base {
		return Ok(theirs);
	}
	if theirs == base || ours == theirs {
		return Ok(ours);
	}
	let mode = current.map_or(Mode::FILE, |entry| entry.mode);
	let base_blob = repo
		.write_blob(&base)
		.map_err(|err| Error::backend("git apply 3-way base", err))?
		.detach();
	let ours_blob = repo
		.write_blob(&ours)
		.map_err(|err| Error::backend("git apply 3-way ours", err))?
		.detach();
	let theirs_blob = repo
		.write_blob(&theirs)
		.map_err(|err| Error::backend("git apply 3-way theirs", err))?
		.detach();
	let path = patch.new_path.or(patch.old_path).unwrap_or("file");
	let base_tree =
		write_tree_map(repo, &BTreeMap::from([(path.to_owned(), FileEntry::new(base_blob, mode))]))?;
	let ours_tree =
		write_tree_map(repo, &BTreeMap::from([(path.to_owned(), FileEntry::new(ours_blob, mode))]))?;
	let theirs_tree = write_tree_map(
		repo,
		&BTreeMap::from([(path.to_owned(), FileEntry::new(theirs_blob, mode))]),
	)?;
	let Some(merged) = merge_tree_maps(repo, base_tree, ours_tree, theirs_tree)? else {
		return Err(Error::Conflict { paths: vec![path.to_owned()] });
	};
	let entry = merged
		.get(path)
		.ok_or_else(|| Error::Conflict { paths: vec![path.to_owned()] })?;
	blob_bytes(repo, entry.id)
}

fn resolve_object(repo: &gix::Repository, spec: &str) -> Result<gix::ObjectId> {
	repo
		.rev_parse_single(spec)
		.map(|id| id.detach())
		.map_err(|err| Error::backend("git apply resolve base", err))
}

fn merge_tree_maps(
	repo: &gix::Repository,
	base: gix::ObjectId,
	ours: gix::ObjectId,
	theirs: gix::ObjectId,
) -> Result<Option<BTreeMap<String, FileEntry>>> {
	let options = repo
		.tree_merge_options()
		.map_err(|err| Error::backend("git merge options", err))?;
	let labels = gix::merge::blob::builtin_driver::text::Labels {
		ancestor: Some("base".into()),
		current:  Some("current".into()),
		other:    Some("patch".into()),
	};
	let mut outcome = repo
		.merge_trees(base, ours, theirs, labels, options)
		.map_err(|err| Error::backend("git tree merge", err))?;
	if outcome.has_unresolved_conflicts(TreatAsUnresolved::default()) {
		return Ok(None);
	}
	let tree = outcome
		.tree
		.write()
		.map_err(|err| Error::backend("git merge write tree", err))?
		.detach();
	Ok(Some(tree_map(repo, tree)?))
}

fn blob_bytes(repo: &gix::Repository, id: gix::ObjectId) -> Result<Vec<u8>> {
	repo
		.find_blob(id)
		.map(|blob| blob.detach().data)
		.map_err(|err| Error::backend("git read blob", err))
}

/// The index at `index_path`, or the repository's when `None`; `None` when an
/// alternate index does not exist yet.
fn load_index_at(
	repo: &gix::Repository,
	index_path: Option<&Path>,
) -> Result<Option<gix::index::File>> {
	let Some(path) = index_path else {
		return load_index_or_head(repo, "git read index").map(Some);
	};
	match fs::metadata(path) {
		Ok(_) => gix::index::File::at(
			path,
			repo.object_hash(),
			false,
			gix::index::decode::Options::default(),
		)
		.map(Some)
		.map_err(|err| Error::backend("git read alternate index", err)),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
		Err(err) => Err(err.into()),
	}
}

fn tree_map(repo: &gix::Repository, tree: gix::ObjectId) -> Result<BTreeMap<String, FileEntry>> {
	let index = repo
		.index_from_tree(&tree)
		.map_err(|err| Error::backend("git read tree", err))?;
	let mut map = BTreeMap::new();
	for entry in index.entries() {
		let path = entry.path(&index);
		map.insert(path.to_str_lossy().into_owned(), FileEntry::new(entry.id, entry.mode));
	}
	Ok(map)
}

/// The worktree content, in blob form, of the paths `patches` read: each
/// patch's source, or its target when it creates one. Applying needs nothing
/// else, so the rest of the worktree is never read or hashed. Tracked paths
/// take their index mode (there is no executable bit on Windows), others the
/// mode the patch records.
fn patch_worktree_map(
	repo: &GitRepo,
	gix_repo: &gix::Repository,
	filter: &mut WorktreeFilter<'_>,
	patches: &[FilePatch<'_>],
	reverse: bool,
) -> Result<BTreeMap<String, FileEntry>> {
	let index = load_index_or_head(gix_repo, "git read index")?;
	let mut state = BTreeMap::new();
	for patch in patches {
		let (source, target, source_mode, target_mode) = patch_sides(patch, reverse);
		let Some(path) = source.or(target) else {
			continue;
		};
		if state.contains_key(path) {
			continue;
		}
		let mode = index
			.entry_by_path_and_stage(BStr::new(path), Stage::Unconflicted)
			.map(|entry| entry.mode)
			.or(source_mode)
			.or(target_mode)
			.unwrap_or(Mode::FILE);
		if let Some((bytes, mode)) = read_worktree_entry(repo, filter, path, mode)? {
			let id = gix_repo
				.write_blob(bytes)
				.map_err(|err| Error::backend("git hash patch source", err))?
				.detach();
			state.insert(path.to_owned(), FileEntry::new(id, mode));
		}
	}
	Ok(state)
}

/// `git apply` reads worktree files renormalized, except paths whose patch
/// preimage itself carries CRLF line endings: those are read verbatim
/// (`CONV_EOL_KEEP_CRLF`) so the CRLF context still matches.
fn apply_filter<'repo>(
	repo: &'repo gix::Repository,
	patches: &[FilePatch<'_>],
	reverse: bool,
) -> Result<WorktreeFilter<'repo>> {
	let mut filter = WorktreeFilter::renormalizing(repo, "git apply")?;
	filter.keep_verbatim(
		patches
			.iter()
			.filter(|patch| crlf_in_preimage(patch, reverse))
			.filter_map(|patch| patch_sides(patch, reverse).0.map(str::to_owned))
			.collect(),
	);
	Ok(filter)
}

/// Mirrors git's `check_old_for_crlf`: a complete preimage line (context, or
/// removed — added when reversed) ending in CRLF.
fn crlf_in_preimage(patch: &FilePatch<'_>, reverse: bool) -> bool {
	let removed = if reverse { b'+' } else { b'-' };
	patch.hunks.iter().flat_map(|hunk| &hunk.lines).any(|line| {
		(line.kind == b' ' || line.kind == removed) && !line.no_newline && line.data.ends_with(b"\r")
	})
}

/// Read the worktree entry at repo-relative `rela_path` in its blob form:
/// symlink targets as-is, regular files through the clean filters.
fn read_worktree_entry(
	repo: &GitRepo,
	filter: &mut WorktreeFilter<'_>,
	rela_path: &str,
	index_mode: Mode,
) -> Result<Option<(Vec<u8>, Mode)>> {
	let path = &repo.root().join(rela_path);
	let metadata = match fs::symlink_metadata(path) {
		Ok(metadata) => metadata,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(err.into()),
	};
	if metadata.file_type().is_symlink() {
		let target = fs::read_link(path)?;
		#[cfg(unix)]
		let bytes = {
			use std::os::unix::ffi::OsStrExt;
			target.as_os_str().as_bytes().to_vec()
		};
		#[cfg(not(unix))]
		let bytes = target.to_string_lossy().as_bytes().to_vec();
		return Ok(Some((bytes, Mode::SYMLINK)));
	}
	if !metadata.is_file() {
		return Ok(None);
	}
	let mode = worktree_file_mode(&metadata, index_mode);
	Ok(Some((filter.worktree_to_git(rela_path, fs::read(path)?)?, mode)))
}

#[cfg(unix)]
fn worktree_file_mode(metadata: &fs::Metadata, _index_mode: Mode) -> Mode {
	use std::os::unix::fs::PermissionsExt;
	if metadata.permissions().mode() & 0o111 != 0 {
		Mode::FILE_EXECUTABLE
	} else {
		Mode::FILE
	}
}

#[cfg(not(unix))]
#[allow(clippy::missing_const_for_fn, reason = "matches non-const unix signature")]
fn worktree_file_mode(_metadata: &fs::Metadata, index_mode: Mode) -> Mode {
	index_mode
}

/// The lock of the index at `index_path` (the repository's when `None`),
/// waiting up to [`INDEX_LOCK_WAIT`] while another process holds it.
fn lock_index(repo: &gix::Repository, index_path: Option<&Path>) -> Result<gix::lock::File> {
	gix::lock::File::acquire_to_update_resource(
		index_path.map_or_else(|| repo.index_path(), Path::to_owned),
		gix::lock::acquire::Fail::AfterDurationWithBackoff(INDEX_LOCK_WAIT),
		None,
		0,
	)
	.map_err(|err| Error::backend("git lock index", err))
}

/// Writes `overlay` applied onto `overlay.base` through its held `lock`,
/// copying untouched index entries directly without building an intermediate
/// `BTreeMap` of every tracked path.
fn write_index_overlay_at(
	repo: &gix::Repository,
	overlay: &IndexOverlay<'_>,
	lock: gix::lock::File,
) -> Result<()> {
	// Entries the overlay leaves as they were keep their stat data and flags:
	// zeroed stats make every later status re-hash each tracked file, and
	// sparse checkouts would lose their skip-worktree bits.
	let mut state = gix::index::State::new(repo.object_hash());
	if let Some(previous) = overlay.base {
		for entry in previous.entries() {
			if entry.stage() != Stage::Unconflicted {
				continue;
			}
			let rela_path = entry.path(previous);
			let overridden = std::str::from_utf8(rela_path)
				.is_ok_and(|path_str| overlay.changes.contains_key(path_str));
			if overridden {
				continue;
			}
			// A stat as new as the old index is racy: only that index's
			// timestamp makes git re-check the file's content, and the index
			// written here is newer, so the stat is dropped to keep the check
			// (git smudges such entries when it writes an index).
			let stat = if entry.stat.is_racy(previous.timestamp(), Default::default()) {
				Stat::default()
			} else {
				entry.stat
			};
			state.dangerously_push_entry(stat, entry.id, entry.flags, entry.mode, rela_path);
		}
	}
	for (path, entry) in &overlay.changes {
		let Some(entry) = entry else {
			continue;
		};
		validate_repo_path(path).map_err(ApplyFailure::into_error)?;
		let rela_path = BStr::new(path.as_bytes());
		let unchanged = overlay.base.and_then(|index| {
			let old = index
				.entry_by_path_and_stage(rela_path, Stage::Unconflicted)
				.filter(|old| {
					old.id == entry.id
						&& old.mode == entry.mode
						&& old.flags.contains(Flags::INTENT_TO_ADD) == entry.intent_to_add
				})?;
			let stat = if old.stat.is_racy(index.timestamp(), Default::default()) {
				Stat::default()
			} else {
				old.stat
			};
			Some((stat, old.flags))
		});
		let (stat, flags) = match unchanged {
			Some(kept) => kept,
			// INTENT_TO_ADD lives in the extended flag word; losing it here
			// would silently stage promised paths as empty files.
			None if entry.intent_to_add => (Stat::default(), Flags::EXTENDED | Flags::INTENT_TO_ADD),
			None => (Stat::default(), Flags::empty()),
		};
		state.dangerously_push_entry(stat, entry.id, flags, entry.mode, rela_path);
	}
	state.sort_entries();
	let mut index = gix::index::File::from_state(state, lock.resource_path());
	index.remove_tree();
	let mut out = BufWriter::with_capacity(64 * 1024, lock);
	index
		.write_to(&mut out, gix::index::write::Options::default())
		.map_err(|err| Error::backend("git write index", err))?;
	out.into_inner()
		.map_err(|err| Error::backend("git write index", err))?
		.commit()
		.map_err(|err| Error::backend("git write index", err))?;
	Ok(())
}

fn write_tree_map(
	repo: &gix::Repository,
	map: &BTreeMap<String, FileEntry>,
) -> Result<gix::ObjectId> {
	let empty = repo.empty_tree();
	let mut editor = empty
		.edit()
		.map_err(|err| Error::backend("git edit tree", err))?;
	for (path, entry) in map {
		validate_repo_path(path).map_err(ApplyFailure::into_error)?;
		editor
			.upsert(path.as_str(), entry_kind(entry.mode), entry.id)
			.map_err(|err| Error::backend("git edit tree", err))?;
	}
	editor
		.write()
		.map(|id| id.detach())
		.map_err(|err| Error::backend("git write tree", err))
}

fn entry_kind(mode: Mode) -> EntryKind {
	if mode == Mode::FILE_EXECUTABLE {
		EntryKind::BlobExecutable
	} else if mode == Mode::SYMLINK {
		EntryKind::Link
	} else if mode == Mode::COMMIT {
		EntryKind::Commit
	} else {
		EntryKind::Blob
	}
}

fn write_patch_worktree(
	repo: &GitRepo,
	gix_repo: &gix::Repository,
	filter: &mut WorktreeFilter<'_>,
	patches: &[FilePatch<'_>],
	reverse: bool,
	state: &BTreeMap<String, FileEntry>,
) -> Result<()> {
	for patch in patches {
		let (source, target, ..) = patch_sides(patch, reverse);
		if let Some(source) = source
			&& target != Some(source)
		{
			remove_worktree_path(repo, source)?;
		}
		if let Some(target) = target {
			let entry = state.get(target).ok_or_else(|| Error::PatchFailed {
				message: tr!("patch.missing_applied_path", path = target),
			})?;
			write_worktree_entry(repo, gix_repo, filter, target, entry)?;
		}
	}
	Ok(())
}

/// Materialize `entry` at repo-relative `path`, regular files through the
/// smudge filters as a checkout would.
fn write_worktree_entry(
	repo: &GitRepo,
	gix_repo: &gix::Repository,
	filter: &mut WorktreeFilter<'_>,
	path: &str,
	entry: &FileEntry,
) -> Result<()> {
	validate_repo_path(path).map_err(ApplyFailure::into_error)?;
	let absolute = repo.root().join(path);
	if let Some(parent) = absolute.parent() {
		fs::create_dir_all(parent)?;
	}
	let bytes = blob_bytes(gix_repo, entry.id)?;
	if entry.mode == Mode::SYMLINK {
		let _ = fs::remove_file(&absolute);
		#[cfg(unix)]
		{
			use std::os::unix::{ffi::OsStrExt, fs::symlink};
			symlink(std::ffi::OsStr::from_bytes(&bytes), &absolute)?;
		}
		#[cfg(not(unix))]
		fs::write(&absolute, bytes)?;
		return Ok(());
	}
	fs::write(&absolute, filter.git_to_worktree(path, bytes)?)?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		let permissions = fs::Permissions::from_mode(if entry.mode == Mode::FILE_EXECUTABLE {
			0o755
		} else {
			0o644
		});
		fs::set_permissions(&absolute, permissions)?;
	}
	Ok(())
}

fn remove_worktree_path(repo: &GitRepo, path: &str) -> Result<()> {
	validate_repo_path(path).map_err(ApplyFailure::into_error)?;
	let absolute = repo.root().join(path);
	match fs::remove_file(&absolute) {
		Ok(()) => {},
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
		Err(err) => return Err(err.into()),
	}
	let mut directory = absolute.parent();
	while let Some(current) = directory {
		if current == repo.root() {
			break;
		}
		match fs::remove_dir(current) {
			Ok(()) => directory = current.parent(),
			Err(_) => break,
		}
	}
	Ok(())
}

fn validate_repo_path(path: &str) -> std::result::Result<(), ApplyFailure> {
	let candidate = PathBuf::from(path);
	if candidate.is_absolute()
		|| candidate.components().any(|component| {
			matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_))
		})
		|| path.is_empty()
	{
		return Err(ApplyFailure::Invalid(tr!("patch.unsafe_path", path = path)));
	}
	Ok(())
}
#[cfg(test)]
mod tests {
	use std::process::Command;

	use tempfile::TempDir;

	use super::*;
	use crate::types::DiffOptions;

	// Diff oracles pass `--no-ext-diff`: a developer's `diff.external` (e.g.
	// difftastic) would otherwise replace git's patch with its own output.
	fn git(cwd: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.current_dir(cwd)
			.args(args)
			.output()
			.expect("run git");
		assert!(
			output.status.success(),
			"git {} failed: {}",
			args.join(" "),
			String::from_utf8_lossy(&output.stderr)
		);
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}
	fn git_with_index(cwd: &Path, index: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.current_dir(cwd)
			.env("GIT_INDEX_FILE", index)
			.args(args)
			.output()
			.expect("run git with alternate index");
		assert!(
			output.status.success(),
			"git {} failed: {}",
			args.join(" "),
			String::from_utf8_lossy(&output.stderr)
		);
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}

	/// `git diff --no-index --binary /dev/null <path>`: the creation patch of an
	/// untracked file (exit code 1 means "differences found").
	fn git_no_index(cwd: &Path, path: &str) -> String {
		let output = Command::new("git")
			.current_dir(cwd)
			.args(["diff", "--no-index", "--binary", "/dev/null", path])
			.output()
			.expect("run git diff --no-index");
		assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}

	fn init(files: &[(&str, &[u8])]) -> TempDir {
		let temp = tempfile::tempdir().expect("tempdir");
		git(temp.path(), &["init", "-q"]);
		git(temp.path(), &["config", "user.name", "Patch Test"]);
		git(temp.path(), &["config", "user.email", "patch@example.com"]);
		// Assertions compare exact worktree bytes and stat-sensitive status;
		// Git for Windows' system `core.autocrlf=true` would rewrite them as
		// CRLF. `patch_apply_under_autocrlf_matches_git` covers conversion.
		git(temp.path(), &["config", "core.autocrlf", "false"]);
		for (path, bytes) in files {
			let absolute = temp.path().join(path);
			if let Some(parent) = absolute.parent() {
				fs::create_dir_all(parent).expect("create parent");
			}
			fs::write(absolute, bytes).expect("write fixture");
		}
		git(temp.path(), &["add", "-A"]);
		git(temp.path(), &["commit", "-qm", "base"]);
		temp
	}

	fn repo(path: &Path) -> GitRepo {
		GitRepo::require(path).expect("discover repo")
	}

	fn reset(path: &Path) {
		git(path, &["reset", "--hard", "-q", "HEAD"]);
		git(path, &["clean", "-fdq"]);
	}

	/// The index stat entry for `path`, as git last recorded it.
	fn index_stat(path: &Path, rela: &str) -> Stat {
		let index = gix::open(path).expect("open").open_index().expect("index");
		index
			.entry_by_path(rela.into())
			.unwrap_or_else(|| panic!("{rela} is in the index"))
			.stat
	}

	/// Back-date `path`'s modification time to `when`.
	fn set_mtime(path: &Path, when: std::time::SystemTime) {
		fs::OpenOptions::new()
			.write(true)
			.open(path)
			.and_then(|file| file.set_modified(when))
			.expect("set mtime");
	}

	/// Stages `edited.txt` going from `one` to `two` through a cached apply.
	fn stage_edit(path: &Path) {
		let patch = "diff --git a/edited.txt b/edited.txt\n--- a/edited.txt\n+++ b/edited.txt\n@@ \
		             -1 +1 @@\n-one\n+two\n";
		repo(path)
			.apply_patch(patch, &ApplyOptions { cached: true, ..ApplyOptions::default() })
			.expect("apply cached");
	}

	/// A cached apply rewrites the index; entries the patch does not touch must
	/// keep their stat cache, or every later `git status` re-hashes them, and
	/// their flags, or a sparse checkout's skipped files read as deleted.
	#[test]
	fn cached_apply_keeps_stat_cache_and_flags_of_untouched_entries() {
		let temp = init(&[
			("edited.txt", b"one\n"),
			("untouched.txt", b"same\n"),
			("sparse.txt", b"elsewhere\n"),
		]);
		// A stat from the second the index was written is racy and is not
		// kept; give `untouched.txt` an older one, as settled files have.
		let then = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
		set_mtime(&temp.path().join("untouched.txt"), then);
		git(temp.path(), &["update-index", "--refresh"]);
		git(temp.path(), &["update-index", "--skip-worktree", "sparse.txt"]);
		fs::remove_file(temp.path().join("sparse.txt")).expect("drop skipped file");
		let before = index_stat(temp.path(), "untouched.txt");
		assert_ne!(before, Stat::default(), "git records a stat cache");
		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		stage_edit(temp.path());
		assert_eq!(index_stat(temp.path(), "untouched.txt"), before);
		assert_eq!(git(temp.path(), &["ls-files", "-v", "sparse.txt"]), "S sparse.txt\n");
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "M  edited.txt\n");
	}

	/// Another git process (an agent's `git status`) holding `index.lock` for
	/// a moment delays a cached apply instead of failing it.
	#[test]
	fn cached_apply_waits_for_a_held_index_lock() {
		let temp = init(&[("edited.txt", b"one\n")]);
		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		let held = temp.path().join(".git/index.lock");
		fs::write(&held, b"").expect("hold the lock");
		let release = stencil_thread::Builder::new("index-lock-holder", stencil_thread::Qos::User)
			.spawn(move || {
				std::thread::sleep(Duration::from_millis(300));
				fs::remove_file(held).expect("release the lock");
			})
			.expect("spawn the lock holder");
		stage_edit(temp.path());
		release.join().expect("released");
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "M  edited.txt\n");
	}

	/// An entry whose stat is as new as the index is racy: git compares its
	/// content, because a same-second, same-size edit leaves the stat alone.
	/// A newer index written later must keep that check, or the edit vanishes
	/// from `git status`.
	#[test]
	fn cached_apply_keeps_racy_entries_checked_by_content() {
		let temp = init(&[("edited.txt", b"one\n"), ("racy.txt", b"base\n")]);
		git(temp.path(), &["config", "core.trustctime", "false"]);
		let then = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
		// Stage a change, then change the file again within what the index
		// sees as the second it was written, keeping the size.
		fs::write(temp.path().join("racy.txt"), b"one!\n").expect("write");
		set_mtime(&temp.path().join("racy.txt"), then);
		git(temp.path(), &["add", "racy.txt"]);
		fs::write(temp.path().join("racy.txt"), b"two!\n").expect("rewrite");
		set_mtime(&temp.path().join("racy.txt"), then);
		set_mtime(&temp.path().join(".git/index"), then);
		let status = || git(temp.path(), &["--no-optional-locks", "status", "--porcelain"]);
		assert_eq!(status(), "MM racy.txt\n", "git sees the racy edit");

		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		stage_edit(temp.path());
		assert_eq!(status(), "M  edited.txt\nMM racy.txt\n");
	}

	/// Applying to the worktree reads only the files the patch touches: an
	/// unreadable unrelated file must not fail it.
	#[cfg(unix)]
	#[test]
	fn worktree_apply_reads_only_patched_paths() {
		use std::os::unix::fs::PermissionsExt;

		let temp = init(&[("edited.txt", b"one\n"), ("locked.txt", b"secret\n")]);
		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		let patch = git(temp.path(), &["diff", "--no-ext-diff", "--full-index"]);
		reset(temp.path());
		let locked = temp.path().join("locked.txt");
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock");
		let applied = repo(temp.path()).apply_patch(&patch, &ApplyOptions::default());
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).expect("unlock");
		applied.expect("apply ignores unrelated files");
		assert_eq!(fs::read(temp.path().join("edited.txt")).expect("read"), b"two\n");
	}

	#[test]
	fn patch_apply_second_hunk_rewrites_lines_of_the_first() {
		// The second hunk targets `ONE`, a line only the first hunk produced, so
		// it lands behind the forward cursor and takes the materialize-and-splice
		// path instead of the ascending copy-forward one.
		let temp = init(&[("a.txt", b"one\ntwo\nthree\nfour\n")]);
		let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 \
		             @@\n-one\n+ONE\n two\n@@ -1 +1 @@\n-ONE\n+uno\n";
		repo(temp.path())
			.apply_patch(patch, &ApplyOptions::default())
			.expect("apply overlapping patch");
		assert_eq!(
			fs::read(temp.path().join("a.txt")).expect("read patched"),
			b"uno\ntwo\nthree\nfour\n"
		);
	}

	#[test]
	fn patch_apply_matches_git_for_text_binary_mode_rename_and_no_eof() {
		let binary: Vec<u8> = (0_u8..=255).cycle().take(4096).collect();
		let files: Vec<(&str, &[u8])> = vec![
			("text.txt", b"alpha\nbeta\ngamma\n"),
			("old.txt", b"rename body\nsecond\n"),
			("noeof.txt", b"before"),
			("script.sh", b"#!/bin/sh\necho hi\n"),
			("data.bin", &binary),
			("deleted.txt", b"delete this unique file\n"),
		];
		let ours = init(&files);
		let oracle = init(&files);
		fs::write(ours.path().join("text.txt"), b"alpha\nBETA\ngamma\n").expect("edit text");
		fs::rename(ours.path().join("old.txt"), ours.path().join("new.txt")).expect("rename");
		fs::write(ours.path().join("new.txt"), b"rename body\nchanged\n").expect("edit rename");
		git(ours.path(), &["add", "-N", "new.txt"]);
		fs::remove_file(ours.path().join("deleted.txt")).expect("delete file");
		fs::write(ours.path().join("created.txt"), b"new unique file\n").expect("create file");
		git(ours.path(), &["add", "-N", "created.txt"]);
		fs::write(ours.path().join("noeof.txt"), b"after").expect("edit no-eof");
		let mut changed_binary = binary;
		changed_binary[7] ^= 0xff;
		changed_binary.extend_from_slice(b"\0tail");
		fs::write(ours.path().join("data.bin"), &changed_binary).expect("edit binary");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			fs::set_permissions(ours.path().join("script.sh"), fs::Permissions::from_mode(0o755))
				.expect("chmod");
		}
		let patch = git(ours.path(), &["diff", "--no-ext-diff", "--binary", "--find-renames"]);
		reset(ours.path());
		repo(ours.path())
			.apply_patch(&patch, &ApplyOptions::default())
			.expect("apply worktree");
		let patch_file = oracle.path().join("change.patch");
		fs::write(&patch_file, &patch).expect("write patch");
		git(oracle.path(), &["apply", "--binary", "change.patch"]);
		fs::remove_file(patch_file).expect("remove patch");
		assert_eq!(
			git(ours.path(), &["status", "--porcelain"]),
			git(oracle.path(), &["status", "--porcelain"])
		);
		for path in ["text.txt", "new.txt", "noeof.txt", "script.sh", "data.bin", "created.txt"] {
			assert_eq!(
				fs::read(ours.path().join(path))
					.unwrap_or_else(|err| panic!("read ours {path}: {err}")),
				fs::read(oracle.path().join(path)).expect("read oracle"),
				"{path}"
			);
		}
		assert!(!ours.path().join("deleted.txt").exists());
		assert!(!oracle.path().join("deleted.txt").exists());
		repo(ours.path())
			.apply_patch(&patch, &ApplyOptions {
				cached:     false,
				index_path: None,
				reverse:    true,
				three_way:  false,
			})
			.expect("reverse worktree patch");
		let patch_file = oracle.path().join("change.patch");
		fs::write(&patch_file, &patch).expect("write reverse patch");
		git(oracle.path(), &["apply", "--reverse", "--binary", "change.patch"]);
		fs::remove_file(patch_file).expect("remove reverse patch");
		assert_eq!(
			git(ours.path(), &["status", "--porcelain"]),
			git(oracle.path(), &["status", "--porcelain"])
		);

		reset(ours.path());
		reset(oracle.path());
		repo(ours.path())
			.apply_patch(&patch, &ApplyOptions {
				cached:     true,
				index_path: None,
				reverse:    false,
				three_way:  false,
			})
			.expect("apply cached");
		let patch_file = oracle.path().join("change.patch");
		fs::write(&patch_file, &patch).expect("write patch");
		git(oracle.path(), &["apply", "--cached", "--binary", "change.patch"]);
		fs::remove_file(patch_file).expect("remove patch");
		assert_eq!(git(ours.path(), &["write-tree"]), git(oracle.path(), &["write-tree"]));
		assert_eq!(
			git(ours.path(), &["status", "--porcelain"]),
			git(oracle.path(), &["status", "--porcelain"])
		);
	}

	/// Repo whose blobs are committed verbatim, then checked out again under
	/// `core.autocrlf=true` so LF blobs land as CRLF worktree files.
	fn init_autocrlf(files: &[(&str, &[u8])]) -> TempDir {
		let temp = init(files);
		git(temp.path(), &["config", "core.autocrlf", "true"]);
		for (path, _) in files {
			fs::remove_file(temp.path().join(path)).expect("remove fixture");
		}
		git(temp.path(), &["checkout", "--", "."]);
		temp
	}

	#[test]
	fn patch_apply_under_autocrlf_matches_git() {
		// Regression: worktree files were patched as raw bytes, so an LF patch
		// never matched a CRLF checkout under `core.autocrlf=true` (the Git for
		// Windows default). `crlf.txt` keeps CRLF in its blob, so its patch
		// carries CRLF context that git matches against the unconverted file.
		let files: Vec<(&str, &[u8])> =
			vec![("text.txt", b"alpha\nbeta\ngamma\n"), ("crlf.txt", b"one\r\ntwo\r\n")];
		let ours = init_autocrlf(&files);
		let oracle = init_autocrlf(&files);
		assert_eq!(
			fs::read(ours.path().join("text.txt")).expect("read checkout"),
			b"alpha\r\nbeta\r\ngamma\r\n"
		);

		fs::write(ours.path().join("text.txt"), b"alpha\r\nBETA\r\ngamma\r\n").expect("edit text");
		fs::write(ours.path().join("crlf.txt"), b"one\r\nTWO\r\n").expect("edit crlf");
		let patch = git(ours.path(), &["diff", "--no-ext-diff"]);
		assert!(patch.contains("+BETA\n"), "{patch}");
		assert!(patch.contains("+TWO\r\n"), "{patch}");
		reset(ours.path());

		for reverse in [false, true] {
			repo(ours.path())
				.apply_patch(&patch, &ApplyOptions { reverse, ..ApplyOptions::default() })
				.expect("apply worktree");
			let patch_file = oracle.path().join("change.patch");
			fs::write(&patch_file, &patch).expect("write patch");
			let args: &[&str] = if reverse {
				&["apply", "--reverse", "change.patch"]
			} else {
				&["apply", "change.patch"]
			};
			git(oracle.path(), args);
			fs::remove_file(patch_file).expect("remove patch");
			for (path, _) in &files {
				assert_eq!(
					fs::read(ours.path().join(path)).expect("read ours"),
					fs::read(oracle.path().join(path)).expect("read oracle"),
					"{path} reverse={reverse}"
				);
			}
			assert_eq!(
				git(ours.path(), &["status", "--porcelain"]),
				git(oracle.path(), &["status", "--porcelain"])
			);
		}
	}

	#[test]
	fn patch_cached_mixed_creation_uses_dev_null_with_alternate_index() {
		let temp = init(&[("tracked.txt", b"base\n")]);
		fs::create_dir_all(temp.path().join("src")).expect("create src");
		fs::write(temp.path().join("src/new.py"), b"WIP header\nunchanged\n")
			.expect("write WIP file");
		let repository = repo(temp.path());
		let created = git_no_index(temp.path(), "src/new.py");
		assert!(created.contains("--- /dev/null"));

		git(temp.path(), &["add", "src/new.py"]);
		fs::write(temp.path().join("tracked.txt"), b"changed\n").expect("edit tracked");
		fs::write(temp.path().join("src/new.py"), b"WIP header\nagent-edit\n")
			.expect("edit WIP file");
		let modified = repository
			.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
			.expect("mixed tracked patch");
		assert!(modified.contains("--- a/src/new.py"));

		let ours_index = temp.path().join("ours-mixed.index");
		let oracle_index = temp.path().join("oracle-mixed.index");
		git_with_index(temp.path(), &ours_index, &["read-tree", "HEAD"]);
		git_with_index(temp.path(), &oracle_index, &["read-tree", "HEAD"]);
		let options = ApplyOptions {
			cached:     true,
			index_path: Some(ours_index.clone()),
			reverse:    false,
			three_way:  false,
		};
		repository
			.apply_patch(&created, &options)
			.expect("apply creation patch");
		repository
			.apply_patch(&modified, &options)
			.expect("apply following modification patch");

		let creation_file = temp.path().join("creation.patch");
		let modified_file = temp.path().join("modified.patch");
		fs::write(&creation_file, &created).expect("write creation patch");
		fs::write(&modified_file, &modified).expect("write modified patch");
		git_with_index(temp.path(), &oracle_index, &[
			"apply",
			"--cached",
			"--binary",
			"creation.patch",
		]);
		git_with_index(temp.path(), &oracle_index, &[
			"apply",
			"--cached",
			"--binary",
			"modified.patch",
		]);
		assert_eq!(
			git_with_index(temp.path(), &ours_index, &["write-tree"]),
			git_with_index(temp.path(), &oracle_index, &["write-tree"])
		);
	}

	#[test]
	fn patch_cached_alternate_index_matches_git_and_preserves_real_index() {
		let temp = init(&[("file.txt", b"base\n")]);
		fs::write(temp.path().join("file.txt"), b"patched\n").expect("edit");
		let patch = git(temp.path(), &["diff", "--no-ext-diff", "--full-index"]);
		reset(temp.path());
		let repository = repo(temp.path());
		let ours_index = temp.path().join("ours.index");
		let oracle_index = temp.path().join("oracle.index");
		git_with_index(temp.path(), &ours_index, &["read-tree", "HEAD"]);
		git_with_index(temp.path(), &oracle_index, &["read-tree", "HEAD"]);
		let real_index_before = fs::read(temp.path().join(".git/index")).expect("real index");
		let options = ApplyOptions {
			cached:     true,
			index_path: Some(ours_index.clone()),
			reverse:    false,
			three_way:  false,
		};
		repository
			.apply_patch(&patch, &options)
			.expect("apply alternate index");
		let patch_file = temp.path().join("alternate.patch");
		fs::write(&patch_file, &patch).expect("write patch");
		git_with_index(temp.path(), &oracle_index, &[
			"apply",
			"--cached",
			"--binary",
			"alternate.patch",
		]);
		fs::remove_file(patch_file).expect("remove patch");
		assert_eq!(
			git_with_index(temp.path(), &ours_index, &["write-tree"]),
			git_with_index(temp.path(), &oracle_index, &["write-tree"])
		);
		assert_eq!(
			fs::read(temp.path().join(".git/index")).expect("real index after"),
			real_index_before
		);
	}

	#[test]
	fn patch_three_way_merges_drift_and_rejects_conflict() {
		// The drift sits a line away from the patch's edit: git's merge (and
		// gix's) conflicts on edits to adjacent lines, as `git merge-file` does.
		let temp = init(&[("file.txt", b"one\ntwo\nthree\nfour\nfive\n")]);
		fs::write(temp.path().join("file.txt"), b"one\ntwo\nTHREE\nfour\nfive\n")
			.expect("patch edit");
		let patch = git(temp.path(), &["diff", "--no-ext-diff", "--full-index"]);
		reset(temp.path());
		fs::write(temp.path().join("file.txt"), b"ONE\ntwo\nthree\nfour\nfive\n").expect("drift");
		let repository = repo(temp.path());
		assert!(
			repository
				.apply_patch(&patch, &ApplyOptions::default())
				.is_err(),
			"drifted context must not apply directly"
		);
		assert_eq!(
			fs::read(temp.path().join("file.txt")).expect("untouched file"),
			b"ONE\ntwo\nthree\nfour\nfive\n"
		);
		let three_way =
			ApplyOptions { cached: false, index_path: None, reverse: false, three_way: true };
		repository
			.apply_patch(&patch, &three_way)
			.expect("three-way apply");
		assert_eq!(
			fs::read(temp.path().join("file.txt")).expect("merged file"),
			b"ONE\ntwo\nTHREE\nfour\nfive\n"
		);

		reset(temp.path());
		fs::write(temp.path().join("file.txt"), b"one\ntwo\nOTHER\nfour\nfive\n").expect("conflict");
		assert!(
			matches!(repository.apply_patch(&patch, &three_way), Err(Error::Conflict { .. })),
			"overlapping edits must conflict"
		);
		assert_eq!(
			fs::read(temp.path().join("file.txt")).expect("untouched file"),
			b"one\ntwo\nOTHER\nfour\nfive\n"
		);
	}

	#[test]
	fn patch_rejects_inflated_hunk_count_without_panicking() {
		let temp = init(&[("file.txt", b"base\n")]);
		let repository = repo(temp.path());
		let huge = usize::MAX;
		let patches = [
			format!(
				"diff --git a/file.txt b/file.txt\n--- a/file.txt\n+++ b/file.txt\n@@ -1,{huge} +1,1 \
				 @@\n-base\n+next\n"
			),
			"diff --git a/file.txt b/file.txt\n--- a/file.txt\n+++ b/file.txt\n@@ -1,1000000000 \
			 +1,1000000000 @@\n-base\n+next\n"
				.to_owned(),
		];
		for patch in &patches {
			let err = repository
				.apply_patch(patch, &ApplyOptions::default())
				.expect_err("malformed hunk count must fail");
			assert!(matches!(err, Error::PatchFailed { .. }), "unexpected error: {err:?}");
		}
		assert_eq!(fs::read(temp.path().join("file.txt")).expect("untouched file"), b"base\n");
	}

	#[test]
	fn patch_cached_create_utf8_replacement_preserves_raw_byte_index_entry() {
		let temp = init(&[("base.txt", b"base\n")]);
		let repository = repo(temp.path());
		let gix_repo = gix::open(temp.path()).expect("open gix repo");
		let raw_blob = gix_repo
			.write_blob(b"raw bytes\n")
			.expect("write raw blob")
			.detach();
		let index_path = temp.path().join("raw-byte.index");
		let mut state = gix::index::State::new(gix_repo.object_hash());
		let raw_path: &[u8] = b"bad-\xff.txt";
		state.dangerously_push_entry(
			Stat::default(),
			raw_blob,
			Flags::empty(),
			Mode::FILE,
			BStr::new(raw_path),
		);
		state.sort_entries();
		let mut index_file = gix::index::File::from_state(state, index_path.clone());
		index_file
			.write(gix::index::write::Options::default())
			.expect("write seed index");

		let replacement_path = "bad-\u{FFFD}.txt";
		let patch = format!(
			"diff --git a/{replacement_path} b/{replacement_path}\nnew file mode 100644\n--- \
			 /dev/null\n+++ b/{replacement_path}\n@@ -0,0 +1 @@\n+utf8 replacement\n"
		);
		let options = ApplyOptions {
			cached:     true,
			index_path: Some(index_path.clone()),
			reverse:    false,
			three_way:  false,
		};
		repository
			.apply_patch(&patch, &options)
			.expect("stage UTF-8 U+FFFD path alongside raw-byte entry");

		let updated = gix::index::File::at(
			&index_path,
			gix_repo.object_hash(),
			false,
			gix::index::decode::Options::default(),
		)
		.expect("reload updated index");
		let raw_entry = updated
			.entry_by_path_and_stage(BStr::new(raw_path), Stage::Unconflicted)
			.expect("raw-byte index entry must be preserved");
		assert_eq!(raw_entry.id, raw_blob);
		let utf8_entry = updated
			.entry_by_path_and_stage(BStr::new(replacement_path.as_bytes()), Stage::Unconflicted)
			.expect("new UTF-8 U+FFFD entry must be staged");
		let staged_blob = gix_repo
			.find_object(utf8_entry.id)
			.expect("read staged blob")
			.data
			.clone();
		assert_eq!(staged_blob, b"utf8 replacement\n");
	}
}
