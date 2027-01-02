//! Desktop text and Markdown operations shared by plugins and Carly.

use std::{
	io::Write,
	path::{Path, PathBuf},
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use mlua::{AnyUserData, Lua, Table, UserData, UserDataMethods};
use serde_json::{Value, json};
use stencil_textbuf::{ChangeSet, Rope};

use super::{Caller, Shared, borrow, lua_id};
use crate::view::{
	Tern,
	file::{self, FileRef, Open},
};

/// The scoped document context.
pub(super) struct DocsCx<'a> {
	/// The scoped window.
	pub(super) app:    Shared<'a>,
	/// Identity for layout undo grouping when opening documents.
	pub(super) caller: Rc<Caller>,
}

#[derive(Clone)]
enum Operation {
	Read { from: usize, lines: Option<usize> },
	Outline,
	Search(String),
	Edit(Edit),
	Save,
}

#[derive(Clone)]
enum Edit {
	Write(String),
	Append(String),
	Replace { find: String, replace: String, all: bool },
	Insert { line: usize, text: String },
	Section { heading: String, text: String },
}

impl UserData for DocsCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("open", |_, cx, (path, opts): (String, Option<Table>)| {
			let how = opts
				.as_ref()
				.map(|o| o.get::<Option<String>>("how"))
				.transpose()?
				.flatten();
			let line = opts
				.as_ref()
				.map(|o| o.get::<Option<u32>>("line"))
				.transpose()?
				.flatten();
			if line == Some(0) {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.line_is_one_based").into_owned(),
				));
			}
			let mut app = borrow(&cx.app)?;
			let how = super::super::how(how.as_deref().unwrap_or("default"), app.session.focus_id())
				.ok_or_else(|| {
				mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.unknown_document_placement").into_owned(),
				)
			})?;
			crate::plugins::ops::layout::begin(&mut app, &cx.caller);
			let line = line.map(Into::into);
			let id = file::open(&mut app, Open { file: FileRef::local(path), line, col: None, how })
				.ok_or_else(|| {
				mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.document_did_not_open").into_owned(),
				)
			})?;
			Ok(lua_id(id))
		});
		methods.add_method("new_note", |_, cx, (title, markdown): (String, String)| {
			if title.trim().is_empty() || title.contains(['\n', '\r']) {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.note_title_must_be_one_nonempty_line")
						.into_owned(),
				));
			}
			let mut app = borrow(&cx.app)?;
			crate::plugins::ops::layout::begin(&mut app, &cx.caller);
			let id =
				file::seeded_note(&mut app, format!("# {title}\n\n{markdown}")).map_err(|_| {
					mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_cx_docs.current_host_is_not_attached")
							.into_owned(),
					)
				})?;
			Ok(lua_id(id))
		});
		methods.add_method("read", |lua, cx, (path, opts): (String, Option<Table>)| {
			let from = opts
				.as_ref()
				.map(|o| o.get::<Option<usize>>("from"))
				.transpose()?
				.flatten()
				.unwrap_or(1);
			let lines = opts
				.as_ref()
				.map(|o| o.get::<Option<usize>>("lines"))
				.transpose()?
				.flatten();
			if from == 0 {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.from_is_one_based").into_owned(),
				));
			}
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Read { from, lines })
		});
		methods.add_method("outline", |lua, cx, path: String| {
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Outline)
		});
		methods.add_method("search", |lua, cx, (path, query): (String, String)| {
			if query.is_empty() {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.query_must_not_be_empty").into_owned(),
				));
			}
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Search(query))
		});
		methods.add_method("write", |lua, cx, (path, text): (String, String)| {
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Edit(Edit::Write(text)))
		});
		methods.add_method("append", |lua, cx, (path, text): (String, String)| {
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Edit(Edit::Append(text)))
		});
		methods.add_method("edit", |lua, cx, (path, spec): (String, Table)| {
			let find = spec.get::<Option<String>>("find")?;
			let line = spec.get::<Option<usize>>("line")?;
			let heading = spec.get::<Option<String>>("heading")?;
			if usize::from(find.is_some())
				+ usize::from(line.is_some())
				+ usize::from(heading.is_some())
				!= 1
			{
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_docs.choose_find_line_or_heading").into_owned(),
				));
			}
			let edit = if let Some(find) = find {
				if find.is_empty() {
					return Err(mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_cx_docs.find_must_not_be_empty").into_owned(),
					));
				}
				Edit::Replace {
					find,
					replace: spec.get("replace")?,
					all: spec.get::<Option<bool>>("all")?.unwrap_or(false),
				}
			} else if let Some(line) = line {
				if line == 0 {
					return Err(mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_cx_docs.line_is_one_based").into_owned(),
					));
				}
				Edit::Insert { line, text: spec.get("insert")? }
			} else {
				Edit::Section { heading: heading.unwrap_or_default(), text: spec.get("append")? }
			};
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Edit(edit))
		});
		methods.add_method("save", |lua, cx, path: String| {
			let mut app = borrow(&cx.app)?;
			start(lua, &mut app, &path, Operation::Save)
		});
	}
}

struct Prepared {
	value:   Value,
	changes: Option<ChangeSet>,
	disk:    Option<(Rope, stencil_textbuf::encoding::Meta, Option<Vec<u8>>)>,
}

/// Reads, path lookups and atomic writes can all block on the filesystem.
fn disk_job<T: Send + 'static>(
	job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> flume::Receiver<Result<T, String>> {
	let (tx, rx) = flume::bounded(1);
	let reply = tx.clone();
	if let Err(error) = stencil_thread::blocking::run(stencil_thread::Qos::User, move || {
		let _ = reply.send(job());
	}) {
		let _ = tx.send(Err(error.to_string()));
	}
	rx
}

fn start(lua: &Lua, app: &mut Tern, path: &str, op: Operation) -> mlua::Result<AnyUserData> {
	if path.is_empty() {
		return Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_cx_docs.document_path_must_not_be_empty").into_owned(),
		));
	}
	let mut target = FileRef::local(path);
	let mut resolving = (!target.is_note()).then(|| {
		let resolve = file::resolve_job(app, &target);
		disk_job(move || Ok(resolve()))
	});
	let mut pane = None;
	let mut receiver: Option<flume::Receiver<Result<Prepared, String>>> = None;
	let mut version = None;
	let mut saving = false;
	crate::plugins::pending::hold(
		lua,
		app,
		"docs",
		Some(Instant::now() + Duration::from_secs(30)),
		move |app, _| {
			if let Some(rx) = &resolving {
				match rx.try_recv() {
					Err(flume::TryRecvError::Empty) => return None,
					Err(e) => return Some(Err(e.to_string())),
					Ok(Err(e)) => return Some(Err(e)),
					Ok(Ok(path)) => target.path = path,
				}
				resolving = None;
			}
			if saving {
				return match file::document_saved(app, pane.unwrap_or_default()) {
					Ok(false) => None,
					Ok(true) => Some(Ok(json!(true))),
					Err(e) => Some(Err(e)),
				};
			}
			if let Some(rx) = &receiver {
				match rx.try_recv() {
					Err(flume::TryRecvError::Empty) => return None,
					Err(e) => return Some(Err(e.to_string())),
					Ok(Err(e)) => return Some(Err(e)),
					Ok(Ok(mut prepared)) => {
						if let Some((text, meta, expected)) = prepared.disk.take() {
							// Recheck after disk preparation: a newly opened file
							// belongs to its buffer, not the disk worker.
							if let Some(id) = file::document_pane(app, &target) {
								pane = Some(id);
								receiver = None;
								return None;
							}
							let path = target.path.clone();
							receiver = Some(disk_job(move || {
								let _serial = DISK.lock();
								let current = match std::fs::read(&path) {
									Ok(bytes) => Some(bytes),
									Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
									Err(e) => return Err(e.to_string()),
								};
								if current != expected {
									return Err(
										stencil_i18n::tr!(
											"cli.plugins_cx_docs.document_changed_on_disk_retry_the_edit"
										)
										.into_owned(),
									);
								}
								atomic_write(&path, &text, &meta).map_err(|e| e.to_string())?;
								Ok(prepared)
							}));
							return None;
						}
						if let Some(changes) = prepared.changes {
							let result = file::document_edit(
								app,
								pane.unwrap_or_default(),
								version.unwrap_or_default(),
								changes,
							);
							if let Err(e) = result {
								return Some(Err(e));
							}
						}
						return Some(Ok(prepared.value));
					},
				}
			}
			// A document opened since this call must use its live buffer, never
			// disk.
			pane = pane.or_else(|| file::document_pane(app, &target));
			if let Some(id) = pane {
				if app.session.pane(id).is_none() {
					return Some(Err(
						stencil_i18n::tr!("cli.plugins_cx_docs.document_was_closed").into_owned(),
					));
				}
				let snapshot = match file::document_snapshot(app, id) {
					Ok(None) => return None,
					Err(e) => return Some(Err(e)),
					Ok(Some(snapshot)) => snapshot,
				};
				if matches!(op, Operation::Save) {
					file::save(app, id);
					saving = true;
					return None;
				}
				version = Some(snapshot.1);
				let operation = op.clone();
				let (tx, rx) = flume::bounded(1);
				receiver = Some(rx);
				stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
					let _ = tx.send(prepare(&snapshot.0, &operation));
				});
			} else {
				let path = target.path.clone();
				let operation = op.clone();
				receiver = Some(disk_job(move || on_disk(&path, &operation)));
			}
			None
		},
	)
}

fn prepare(text: &Rope, op: &Operation) -> Result<Prepared, String> {
	let mut changes = None;
	let value = match op {
		Operation::Read { from, lines } => {
			let first = from.saturating_sub(1).min(text.len_lines());
			let last =
				lines.map_or(text.len_lines(), |n| first.saturating_add(n).min(text.len_lines()));
			let start = text.line_to_byte(first);
			let end = text.line_to_byte(last);
			json!(text.text(start..end))
		},
		Operation::Outline => json!(
			headings(text)
				.into_iter()
				.map(|h| { json!({"title": h.title, "level": h.level, "line": h.line}) })
				.collect::<Vec<_>>()
		),
		Operation::Search(query) => {
			let source = text.text(0..text.len());
			json!(
				source
					.match_indices(query)
					.map(|(at, _)| {
						let (line, col) = stencil_editor::file::line_col(text, at);
						json!({"line": line + 1, "column": col + 1,
					"text": text.line(line as usize).trim_end_matches(['\r', '\n'])})
					})
					.collect::<Vec<_>>()
			)
		},
		Operation::Edit(edit) => {
			let set = edits(text, edit)?;
			let range = changed_range(text, &set);
			changes = Some(set);
			range
		},
		Operation::Save => json!(true),
	};
	Ok(Prepared { value, changes, disk: None })
}

struct Heading {
	title: String,
	level: u8,
	line:  usize,
}

fn headings(text: &Rope) -> Vec<Heading> {
	let source = text.text(0..text.len());
	let (_, map) = stencil_markdown::parse_mapped(&source, &Default::default(), &Default::default());
	map.blocks
		.iter()
		.filter_map(|block| {
			let stencil_markdown::BlockKind::Heading { level, .. } = block.kind else {
				return None;
			};
			let title: String = map.runs[block.runs.start as usize..block.runs.end as usize]
				.iter()
				.map(|run| run.visible(&source))
				.collect();
			let start = block.span.start as usize;
			Some(Heading { title, level, line: text.byte_to_line(start) + 1 })
		})
		.collect()
}

fn edits(text: &Rope, edit: &Edit) -> Result<ChangeSet, String> {
	let len = text.len();
	Ok(match edit {
		Edit::Write(value) => ChangeSet::replace(len, 0..len, value.clone()),
		Edit::Append(value) => ChangeSet::insert(len, len, value.clone()),
		Edit::Insert { line, text: value } => {
			if *line > text.len_lines() + 1 {
				return Err(
					stencil_i18n::tr!("cli.plugins_cx_docs.line_is_past_document_end").into_owned(),
				);
			}
			ChangeSet::insert(len, text.line_to_byte(line - 1), value.clone())
		},
		Edit::Replace { find, replace, all } => {
			let source = text.text(0..len);
			let mut matches = source.match_indices(find).peekable();
			if matches.peek().is_none() {
				return Err(
					stencil_i18n::tr!("cli.plugins_cx_docs.find_text_was_not_found").into_owned(),
				);
			}
			let replacement: Arc<str> = Arc::from(replace.as_str());
			let mut builder = ChangeSet::builder(len);
			for (at, _) in matches {
				builder.replace(at..at + find.len(), replacement.clone());
				if !all {
					break;
				}
			}
			builder.finish()
		},
		Edit::Section { heading, text: value } => {
			let outline = headings(text);
			let found: Vec<_> = outline
				.iter()
				.enumerate()
				.filter(|(_, h)| h.title == *heading)
				.collect();
			let [(index, selected)] = found.as_slice() else {
				return Err(if found.is_empty() {
					stencil_i18n::tr!("cli.plugins_cx_docs.heading_was_not_found").into_owned()
				} else {
					stencil_i18n::tr!("cli.plugins_cx_docs.heading_is_ambiguous").into_owned()
				});
			};
			let at = outline[index + 1..]
				.iter()
				.find(|h| h.level <= selected.level)
				.map_or(len, |h| text.line_to_byte(h.line - 1));
			let separator = if at > 0 && text.chars_before(at).next() != Some('\n') {
				"\n"
			} else {
				""
			};
			let ending = if at < len && !value.ends_with('\n') {
				"\n"
			} else {
				""
			};
			ChangeSet::insert(len, at, format!("{separator}{value}{ending}"))
		},
	})
}

fn changed_range(text: &Rope, changes: &ChangeSet) -> Value {
	let Some(first) = changes.edits().first() else {
		return json!({"from": 1, "to": 1});
	};
	let last = changes.edits().last().unwrap_or(first);
	let start = first.range.start;
	let end = changes.map(last.range.end, stencil_textbuf::Bias::After);
	let mut after = text.clone();
	changes.apply(&mut after);
	json!({"from": after.byte_to_line(start) + 1, "to": after.byte_to_line(end) + 1})
}

// Commit closed-document edits serially after checking their original disk
// bytes.
static DISK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
static NEXT: AtomicU64 = AtomicU64::new(1);

fn on_disk(path: &Path, op: &Operation) -> Result<Prepared, String> {
	let original = match std::fs::read(path) {
		Ok(bytes) => Some(bytes),
		Err(e)
			if e.kind() == std::io::ErrorKind::NotFound
				&& matches!(op, Operation::Edit(Edit::Write(_))) =>
		{
			None
		},
		Err(e) => return Err(format!("{}: {e}", path.display())),
	};
	let bytes = original.as_deref().unwrap_or_default();
	if stencil_filetype::sniff_binary(bytes) {
		return Err(
			stencil_i18n::tr!("cli.plugins_cx_docs.document_is_binary_not_text").into_owned(),
		);
	}
	let decoded = stencil_textbuf::encoding::decode(bytes);
	let mut prepared = prepare(&decoded.rope, op)?;
	if let Some(changes) = prepared.changes.take() {
		let mut text = decoded.rope;
		changes.apply(&mut text);
		prepared.disk = Some((text, decoded.meta, original));
	}
	Ok(prepared)
}

fn atomic_write(
	path: &Path,
	text: &Rope,
	meta: &stencil_textbuf::encoding::Meta,
) -> std::io::Result<()> {
	let parent = path.parent().unwrap_or_else(|| Path::new("."));
	let temporary: PathBuf = parent.join(format!(
		".tern-docs-{}-{}",
		std::process::id(),
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	let result = (|| {
		let mut output = std::fs::File::create_new(&temporary)?;
		if let Ok(metadata) = std::fs::metadata(path) {
			let permissions = metadata.permissions();
			if permissions.readonly() {
				return Err(std::io::Error::new(
					std::io::ErrorKind::PermissionDenied,
					stencil_i18n::tr!("cli.plugins_cx_docs.document_is_read_only").into_owned(),
				));
			}
			output.set_permissions(permissions)?;
		}
		for bytes in stencil_textbuf::encoding::encode(text, meta) {
			output.write_all(&bytes)?;
		}
		stencil_os::fs::sync(&output)?;
		std::fs::rename(&temporary, path)
	})();
	if result.is_err() {
		let _ = std::fs::remove_file(&temporary);
	}
	result
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn docs_outline_uses_markdown_not_heading_like_code() {
		let text = Rope::from("# **One**\n\n```md\n# Fake\n```\n\nTwo\n---\n> ### Three\n");
		let result = headings(&text);
		assert_eq!(
			result
				.iter()
				.map(|h| (h.title.as_str(), h.level, h.line))
				.collect::<Vec<_>>(),
			vec![("One", 1, 1), ("Two", 2, 7), ("Three", 3, 9)]
		);
	}

	#[test]
	fn docs_section_append_preserves_subsections_and_next_heading() {
		let mut text = Rope::from("# A\nbody\n## Child\nchild\n# B\nother\n");
		let changes = edits(&text, &Edit::Section {
			heading: String::from("A"),
			text:    String::from("added"),
		})
		.unwrap();
		assert_eq!(changed_range(&text, &changes), json!({"from": 5, "to": 6}));
		changes.apply(&mut text);
		assert_eq!(text.text(0..text.len()), "# A\nbody\n## Child\nchild\nadded\n# B\nother\n");
	}

	#[test]
	fn docs_read_slice_and_search_unicode_columns() {
		let text = Rope::from("é one\r\n🙂 two\r\n");
		let read = prepare(&text, &Operation::Read { from: 2, lines: Some(1) }).unwrap();
		assert_eq!(read.value, json!("🙂 two\r\n"));
		let found = prepare(&text, &Operation::Search(String::from("two"))).unwrap();
		assert_eq!(found.value, json!([{"line": 2, "column": 3, "text": "🙂 two"}]));
	}

	#[test]
	fn docs_atomic_write_preserves_encoding_and_permissions() {
		let directory = std::env::temp_dir().join(format!(
			"tern-docs-test-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir(&directory).unwrap();
		let path = directory.join("document.txt");
		let original = [0xff, 0xfe, b'A', 0, b'\r', 0, b'\n', 0];
		std::fs::write(&path, original).unwrap();
		let permissions = std::fs::metadata(&path).unwrap().permissions();
		let prepared = on_disk(&path, &Operation::Edit(Edit::Append(String::from("B")))).unwrap();
		let (text, meta, expected) = prepared.disk.unwrap();
		assert_eq!(expected.unwrap(), original);
		atomic_write(&path, &text, &meta).unwrap();
		assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe, b'A', 0, b'\r', 0, b'\n', 0, b'B', 0]);
		assert_eq!(std::fs::metadata(&path).unwrap().permissions(), permissions);
		let mut read_only = permissions.clone();
		read_only.set_readonly(true);
		std::fs::set_permissions(&path, read_only).unwrap();
		assert!(atomic_write(&path, &text, &meta).is_err());
		assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
		std::fs::set_permissions(&path, permissions).unwrap();
		std::fs::remove_dir_all(directory).unwrap();
	}

	#[test]
	fn docs_edit_unicode_all_and_errors() {
		let mut text = Rope::from("é\né\n");
		let changes = edits(&text, &Edit::Replace {
			find:    String::from("é"),
			replace: String::from("🙂"),
			all:     true,
		})
		.unwrap();
		changes.apply(&mut text);
		assert_eq!(text.text(0..text.len()), "🙂\n🙂\n");
		assert!(edits(&text, &Edit::Insert { line: 5, text: String::new() }).is_err());
		assert!(
			edits(&text, &Edit::Section { heading: String::from("Absent"), text: String::new() })
				.is_err()
		);
		let duplicate = Rope::from("# Same\n# Same\n");
		assert!(
			edits(&duplicate, &Edit::Section {
				heading: String::from("Same"),
				text:    String::new(),
			})
			.is_err()
		);
	}
}
