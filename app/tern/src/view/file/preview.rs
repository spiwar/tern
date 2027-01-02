//! The shared read policy for Quick Look and the Files block's embedded
//! preview.

use super::*;

pub(in crate::view) const TEXT_BYTES: u64 = 1 << 20;
const HEX_BYTES: u64 = 64 << 10;

/// Decode a text preview, dropping a partial last line in its *stored*
/// encoding.
pub(in crate::view) fn preview_text(
	kind: Kind,
	bytes: &[u8],
	cut: bool,
) -> Option<stencil_textbuf::encoding::Decoded> {
	use stencil_textbuf::encoding;
	if !kind.is_text() || kind == Kind::Markup && stencil_filetype::sniff_binary(bytes) {
		return None;
	}
	let end = if !cut {
		bytes.len()
	} else if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
		let little = bytes[0] == 0xff;
		bytes
			.chunks_exact(2)
			.rposition(|word| {
				let [a, b] = [word[0], word[1]];
				let code = if little {
					u16::from_le_bytes([a, b])
				} else {
					u16::from_be_bytes([a, b])
				};
				matches!(code, 10 | 13)
			})
			.map_or(bytes.len() & !1, |i| (i + 1) * 2)
	} else {
		bytes
			.iter()
			.rposition(|b| matches!(b, b'\n' | b'\r'))
			.map_or(bytes.len(), |i| i + 1)
	};
	Some(encoding::decode(&bytes[..end]))
}

pub(in crate::view) enum PreviewData {
	/// A native player reads the file itself, or a streamed local copy.
	Player(Option<LocalCopy>),
	/// The platform opens the file; another host's path is never passed to it.
	External,
	/// A file on this machine that only a metadata card or the hex view
	/// shows, read a page at a time whatever its size.
	Pages(Arc<dyn stencil_editor::ByteSource>),
	TooLarge,
	Bytes(Vec<u8>),
}

/// What [`preview_file`] found.
pub(in crate::view) struct Previewed {
	pub kind:     Kind,
	/// The whole file's size in bytes.
	pub size:     u64,
	/// When it last changed, for the kinds a metadata card can show.
	pub modified: Option<String>,
	pub data:     PreviewData,
}

/// Inspects the head before choosing a renderer or a read limit. `begin` can
/// decline a stale read or use a held text document. `finish` guards its own
/// late answers (the selected file may have changed during the body read).
pub(in crate::view) fn preview_file(
	app: &mut Tern,
	id: u64,
	target: &FileRef,
	begin: impl FnOnce(&mut Tern, Kind, u64) -> bool + 'static,
	finish: impl FnOnce(&mut Tern, Result<Previewed, Failure>) + 'static,
) {
	let file = target.clone();
	let owner = ReadOwner::Viewer(id);
	cancel_reads(app, owner);
	inspect(app, owner, target, move |app, read| {
		let (head, size) = match read {
			Ok(read) => read,
			Err(err) => return finish(app, Err(failure(&err))),
		};
		let kind = stencil_editor::sniff(&file.path, &head);
		let asked = file.clone();
		let read = move |app: &mut Tern, changed: Option<String>| {
			if !begin(app, kind, size) {
				return;
			}
			let source = ReadFrom::here(file.host, false, kind);
			if source == ReadFrom::Nowhere && kind == Kind::Audio {
				return finish(app, Err(browser_player_failure()));
			}
			let limit = if source == ReadFrom::Memory {
				WEB_VIDEO_MAX
			} else {
				stencil_code::limits::FULL
			};
			let done = move |app: &mut Tern, data: Result<PreviewData, wire::Error>| {
				let found = data.map(|data| Previewed { kind, size, modified: changed, data });
				finish(app, found.map_err(|e| failure(&e)));
			};
			if kind == Kind::External {
				done(app, Ok(PreviewData::External));
			} else if matches!(kind, Kind::Audio | Kind::Video) && source == ReadFrom::Disk {
				done(app, Ok(PreviewData::Player(None)));
			} else if kind == Kind::Unsupported && source == ReadFrom::Disk {
				let path = file.path;
				worker_io(
					app,
					owner,
					move || stencil_editor::DiskBytes::open(&path),
					move |app, opened| {
						done(
							app,
							opened
								.map(|pages| PreviewData::Pages(Arc::new(pages)))
								.map_err(|e| wire::Error::Io(e.to_string())),
						);
					},
				);
			} else if !kind.is_text() && kind != Kind::Hex && size > limit {
				done(app, Ok(PreviewData::TooLarge));
			} else if matches!(kind, Kind::Audio | Kind::Video) && source == ReadFrom::Copy {
				stream_copy(app, owner, &file, head, size, move |app, copy| {
					done(app, copy.map(|c| PreviewData::Player(Some(c))));
				});
			} else {
				let end = size.min(if kind == Kind::Hex {
					HEX_BYTES
				} else if kind.is_text() {
					TEXT_BYTES
				} else {
					size
				});
				if head.len() as u64 >= end {
					done(app, Ok(PreviewData::Bytes(head)));
				} else {
					read_through(app, owner, &file, head, end, move |app, read| {
						done(app, read.map(|(bytes, _)| PreviewData::Bytes(bytes)));
					});
				}
			}
		};
		// Only a metadata card names the time, so nothing else waits for it.
		if matches!(kind, Kind::External | Kind::Unsupported) {
			stat(app, &asked, move |app, found| {
				read(app, found.ok().map(|stat| modified(stat.mtime)));
			});
		} else {
			read(app, None);
		}
	});
}
