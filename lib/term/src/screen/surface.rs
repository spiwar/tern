//! The Tern Surface Protocol on the screen: routing `tsp;` APC messages
//! (`q` queries, `o` open, `f` frames, `s` stylesheets, `x` close, `b`
//! blobs), the handshake, opening, closing and adopting surfaces,
//! anchor rows, crash-close, retention, events to the program and snapshots.
//!
//! An inline surface is a program's session and owns the pane while live; a
//! flow surface is a widget among a command's output that never does, and
//! the next prompt closes it and keeps it where a program's inline surfaces
//! are discarded. An `o` with `listen:false` opens a surface whose program
//! doesn't read its input: nothing is sent for it.
//!
//! The documents themselves live in [`crate::surface`]. Here is everything
//! that needs the grid: an inline or flow surface is anchored by one row
//! carrying its [`SurfaceId`] (`Line::surface`), and the surface lives exactly
//! as long as that row does. Rows in the scrollback are packed, so the
//! scrollback's anchors are indexed on the side (`surface_anchors`, absolute
//! line numbers oldest first) and kept in step by every path that moves lines
//! in or out of it; anchors in the grid are found by scanning its rows. A row
//! lost any other way (an erase, a region scroll) is noticed by
//! [`Screen::sweep_surface_anchors`] after each feed.
//!
//! Answers to what the program sent (`hello`, op errors, `gone`) go to the
//! replies like any query answer, so the session daemon's screen gives them
//! (or, behind a tmux server that answers the other queries, apart from them:
//! [`Screen::set_surface_answers_apart`]).
//! What the host originates (acks, pointer and view events) is program input
//! too, but it goes on its own buffer that a mirroring terminal still
//! forwards ([`Screen::take_surface_input`]).

#[cfg(native)]
use std::path::PathBuf;
use std::{
	borrow::Cow,
	sync::{Arc, atomic::Ordering},
	vec,
};

use memchr::memmem;
use serde_json::{Map, Value, json};
use stencil_encoding::base64::{Engine as _, STANDARD};

use super::Screen;
#[cfg(native)]
use super::lens::LensRead;
#[cfg(any(native, test))]
use crate::surface::{Document, doc::PreparedOp, wire::Message};
use crate::{
	cell::Line,
	events::Event,
	surface::{
		Buffer, DecodedChunk, FrozenSurfaceHeader, Hello, Kind, LiveQuery, MAX_BLOB, MAX_SHEETS,
		NamedMedia, Program, ProgramFeatures, ProgramSheet, RelayedBlob, Surface, SurfaceBlind,
		SurfaceEnv, SurfaceFont, SurfaceId, SurfaceMode, SurfaceState, Surfaces, blob_cache,
		doc::FrameNamed,
		drawn_blobs,
		wire::{self, APC_LIMIT, Joined, MessageRef},
	},
};

/// How a snapshot should replay the program's surfaces.
#[derive(Clone, Copy)]
pub(super) enum Snapshot {
	/// Preserve the running program exactly.
	Live,
	/// Stop auxiliary surfaces, preserving the optional archived session's
	/// anchor.
	Frozen(Option<SurfaceId>),
	/// Restore everything as closed scrollback.
	History,
}

/// The protocol version this terminal speaks.
const VERSION: u64 = 1;
/// Unacknowledged frames a sender may have in flight.
const CREDITS: u64 = 2;
/// Features the `hello` reply lists ([`Screen::surface_features`] leaves
/// `tray` out while [`SurfaceEnv::no_tray`], and what the views cannot draw
/// or report, [`Screen::set_surface_blind`]).
const FEATURES: [&str; 20] = [
	"blobs",
	"settle",
	"adopt",
	"dock",
	"reduce-motion",
	"aside",
	"scroll",
	"styles",
	"flow",
	"font",
	"pace",
	"tray",
	"annotate",
	"window",
	"jobs",
	"inline",
	"hold",
	"hibernate",
	"links",
	"picker-tap",
];
/// Chunk size of snapshot replay messages.
const SNAPSHOT_CHUNK: usize = 60_000;

/// What an `o` says of its surface besides its id and mode.
struct Opening {
	/// `title`.
	title:    Option<String>,
	/// `role`.
	role:     Option<String>,
	/// `listen:false`: the program doesn't read its input.
	quiet:    bool,
	/// `closable:true`: closing the pane loses nothing.
	closable: bool,
	/// `chat:true`: the surface is a chat session.
	chat:     bool,
	/// `inline:true`: a screen surface stands in for the inline one.
	inline:   bool,
	/// `font`.
	font:     SurfaceFont,
}

impl Opening {
	/// The options of `o` body `body`; anything absent or of the wrong type
	/// is its default.
	fn of(body: &Value) -> Self {
		let text = |key: &str| body.get(key).and_then(Value::as_str);
		let flag = |key: &str| body.get(key).and_then(Value::as_bool);
		Self {
			title:    text("title").map(str::to_owned),
			role:     text("role").map(str::to_owned),
			quiet:    flag("listen") == Some(false),
			closable: flag("closable") == Some(true),
			chat:     flag("chat") == Some(true),
			inline:   flag("inline") == Some(true),
			font:     SurfaceFont::parse(text("font")),
		}
	}
}

impl Screen {
	/// The surfaces of this screen (see [`crate::surface`]).
	#[must_use]
	pub const fn surfaces(&self) -> &Surfaces {
		&self.tsp.surfaces
	}

	/// The surfaces, for view-side changes.
	pub const fn surfaces_mut(&mut self) -> &mut Surfaces {
		&mut self.tsp.surfaces
	}

	/// Takes the blobs the screen took in since the last call, oldest first,
	/// for a host mirroring it elsewhere; always empty unless
	/// [`crate::Config::relay_blobs`] is on.
	pub fn take_relayed_blobs(&mut self) -> Vec<RelayedBlob> {
		std::mem::take(&mut self.tsp.relayed_blobs)
	}

	/// Takes the blob ids nodes named since the last call that
	/// neither the store nor [`crate::Config::blob_cache`] held, each once,
	/// so a mirror asks its host for them ([`crate::Link::want_blobs`]).
	pub fn take_missing_blobs(&mut self) -> Vec<String> {
		std::mem::take(&mut self.tsp.missing_blobs)
	}

	/// Blob `id` from the store, else from [`crate::Config::blob_cache`]
	/// (without storing it), for a host answering a mirror that lacks it.
	#[must_use]
	pub fn find_blob(&self, id: &str) -> Option<RelayedBlob> {
		if let Some(blob) = self.tsp.surfaces.blob(id) {
			return Some(RelayedBlob {
				id:    id.to_owned(),
				mime:  blob.mime().to_owned(),
				bytes: blob.shared(),
			});
		}
		let (mime, bytes) = blob_cache::load(self.config.blob_cache.as_deref()?, id)?;
		Some(RelayedBlob { id: id.to_owned(), mime, bytes })
	}

	/// The blobs this screen's surfaces name that the store or
	/// [`crate::Config::blob_cache`] holds, each once, in the order first
	/// named: what a replay of [`Screen::save`], which carries no blob
	/// bytes, needs beside it (as TSP `b` messages).
	#[must_use]
	pub fn surface_blobs(&self) -> Vec<RelayedBlob> {
		let mut seen = std::collections::HashSet::new();
		self
			.tsp
			.surfaces
			.referenced_blobs()
			.filter(|id| seen.insert(*id))
			.filter_map(|id| self.find_blob(id))
			.collect()
	}

	/// Looks up blobs `ids`, which nodes name, or notes them for
	/// [`Self::take_unread_blobs`] when that would read the disk on the
	/// thread of a mirror's owner ([`crate::Config::defer_blobs`]).
	fn seek_blobs(&mut self, ids: Vec<String>) {
		#[cfg(native)]
		let on_worker = self.tsp.defer_surface_work;
		#[cfg(wasm)]
		let on_worker = false;
		if self.config.defer_blobs && self.config.blob_cache.is_some() && !on_worker {
			self.tsp.unread_blobs.extend(ids);
		} else {
			self.resolve_blobs(BlobLookup::referenced(ids));
		}
	}

	/// Whether blobs wait for [`Self::take_unread_blobs`].
	pub(crate) const fn has_unread_blobs(&self) -> bool {
		!self.tsp.unread_blobs.is_empty()
	}

	/// Takes the ids of the blobs nodes named that are still to be looked up
	/// ([`crate::Config::defer_blobs`]), for [`Self::read_blobs`].
	pub(crate) fn take_unread_blobs(&mut self) -> Vec<String> {
		std::mem::take(&mut self.tsp.unread_blobs)
	}

	/// Looks up blobs `ids` that [`Self::take_unread_blobs`] gave. The owner
	/// may have drawn their nodes without them, so those found redraw.
	pub(crate) fn read_blobs(&mut self, ids: Vec<String>) {
		if self.outlined {
			return;
		}
		let stored = self.tsp.surfaces.blobs_in;
		self.resolve_blobs(BlobLookup::referenced(ids));
		if self.tsp.surfaces.blobs_in != stored {
			self.open_surfaces_changed();
		}
	}

	/// Resolves blobs in stream order. Only one cache read is in flight, so
	/// even a query naming many large blobs obeys the screen's blob budget.
	fn resolve_blobs(&mut self, mut lookup: BlobLookup) {
		while let Some(id) = lookup.ids.next() {
			match &mut lookup.purpose {
				BlobPurpose::Query { have, .. } if self.tsp.surfaces.touch_blob(&id) => {
					have.push(id);
					continue;
				},
				BlobPurpose::Referenced
					if self.tsp.surfaces.blobs.contains_key(&id)
						|| self.tsp.surfaces.sought.contains(&id) =>
				{
					continue;
				},
				_ => {},
			}
			if !blob_cache::is_id(&id) {
				continue;
			}
			#[cfg(native)]
			if self.tsp.defer_surface_work
				&& let Some(dir) = &self.config.blob_cache
			{
				self.tsp.deferred_surface =
					Some(DeferredSurface::Blob(BlobRead { dir: dir.clone(), id, lookup }));
				return;
			}
			let cached = self
				.config
				.blob_cache
				.as_deref()
				.and_then(|dir| blob_cache::load(dir, &id));
			self.resolve_blob(&mut lookup.purpose, id, cached);
		}
		if let BlobPurpose::Query { have, loaded } = lookup.purpose {
			if loaded {
				self.open_surfaces_changed();
			}
			self.surface_reply("r", &json!({"r": "blobs", "have": have}));
		}
	}

	/// Stores a cache hit as a relayed blob, except during snapshot replay.
	/// Only a missing document reference asks the mirror's host for the blob.
	fn resolve_blob(&mut self, purpose: &mut BlobPurpose, id: String, cached: Option<CachedBlob>) {
		if let BlobPurpose::Query { have, loaded } = purpose {
			if cached.is_some() {
				have.push(id.clone());
				*loaded = true;
			} else if self.tsp.surfaces.blobs.contains_key(&id) {
				// The owner could have supplied it while the cache was read.
				have.push(id);
				return;
			}
		}
		match cached {
			Some((mime, bytes))
				if matches!(purpose, BlobPurpose::Referenced) && self.tsp.surfaces_restoring =>
			{
				self.tsp.surfaces.store_blob(id, mime, bytes);
			},
			Some((mime, bytes)) => self.take_in_blob(id, mime, bytes),
			None
				if matches!(purpose, BlobPurpose::Referenced)
					&& !self.tsp.surfaces.blobs.contains_key(&id)
					&& self.tsp.surfaces.sought.insert(id.clone()) =>
			{
				self.tsp.missing_blobs.push(id);
			},
			None => {},
		}
	}

	/// Stores a blob a mirror's host relayed ([`crate::Inbox::push_blob`]),
	/// keeping it in the blob cache too (and for this screen's own mirrors,
	/// which its blobless output doesn't carry it to either).
	pub(crate) fn store_relayed_blob(&mut self, blob: RelayedBlob) {
		if self.outlined {
			return;
		}
		if let Some(dir) = &self.config.blob_cache {
			blob_cache::save(dir, &blob.id, Arc::clone(&blob.bytes));
		}
		self.take_in_blob(blob.id, blob.mime, blob.bytes);
		self.open_surfaces_changed();
	}

	/// Stores a blob the screen took in, keeping it for mirrors
	/// ([`crate::Config::relay_blobs`]) when it is new.
	fn take_in_blob(&mut self, id: String, mime: String, bytes: Arc<[u8]>) {
		let relay = self.config.relay_blobs.then(|| RelayedBlob {
			id:    id.clone(),
			mime:  mime.clone(),
			bytes: Arc::clone(&bytes),
		});
		if self.tsp.surfaces.store_blob(id, mime, bytes)
			&& let Some(relay) = relay
		{
			self.tsp.relayed_blobs.push(relay);
		}
	}

	/// What the `hello` reply tells programs.
	#[must_use]
	pub const fn surface_env(&self) -> SurfaceEnv {
		self.tsp.surfaces.env
	}

	/// Sets what the `hello` reply tells programs, and whether surfaces are
	/// modeled at all (when not, every TSP message is ignored). Sends
	/// nothing: the host reports `theme`/`motion`/`features` changes itself.
	pub const fn set_surface_env(&mut self, env: SurfaceEnv) {
		self.tsp.surfaces.env = env;
	}

	/// The features the `hello` reply lists now: every one this terminal
	/// has, but `tray` while [`SurfaceEnv::no_tray`] and what the views
	/// cannot draw or report ([`Self::set_surface_blind`]), plus `live-audio`
	/// for a program that asked for it while the host routes it
	/// ([`Self::set_live_audio`]). A host sends them in a `features` event
	/// when that changes.
	#[must_use]
	pub fn surface_features(&self) -> Vec<&'static str> {
		let no_tray = self.tsp.surfaces.env.no_tray;
		let blind = self.tsp.blind;
		let mut features: Vec<&'static str> = FEATURES
			.into_iter()
			.filter(|&feature| match feature {
				"tray" => !no_tray,
				"jobs" => !blind.jobs,
				"inline" => !blind.inline,
				"hold" => !blind.hold,
				"links" => !blind.links,
				"picker-tap" => !blind.picker_tap,
				_ => true,
			})
			.collect();
		if self.live_audio() {
			features.push("live-audio");
		}
		features
	}

	/// Routes the program's live audio (feature `live-audio`): the `hello`
	/// reply lists it for a program that asks for it, and its `live-*`
	/// queries wait in [`Self::take_live_queries`] for the host, which
	/// answers them ([`Self::live_reply`]) and tells the program what its
	/// viewers do ([`Self::live_event`]). Off until set: a mirror never
	/// routes, so only the screen its pseudoterminal feeds does.
	pub const fn set_live_audio(&mut self, on: bool) {
		self.tsp.live_audio = on;
	}

	/// Whether the program in front speaks live audio here: the host
	/// routes it ([`Self::set_live_audio`]), the program's `hello` listed
	/// `live-audio` and answers reach it.
	#[must_use]
	pub const fn live_audio(&self) -> bool {
		self.tsp.live_audio
			&& self.tsp.surfaces.program.answers()
			&& match self.tsp.surfaces.program.hello() {
				Some(hello) => hello.features.live_audio,
				None => false,
			}
	}

	/// Queues `query` for the host; a host that never takes them keeps
	/// only the first few.
	fn live_query(&mut self, query: LiveQuery) {
		/// More than a few queries waiting at once is already unusual.
		const MAX_PENDING: usize = 64;
		if self.tsp.live.len() < MAX_PENDING {
			self.tsp.live.push(query);
		}
	}

	/// Takes the program's live audio queries since the last call, oldest
	/// first ([`LiveQuery`]).
	pub fn take_live_queries(&mut self) -> Vec<LiveQuery> {
		std::mem::take(&mut self.tsp.live)
	}

	/// Queues the answer `r` to a live audio query (`{"r":"live-offer",…}`)
	/// while the program speaks live audio ([`Self::live_audio`]): a gone
	/// program's shell would take it as typed text.
	pub fn live_reply(&mut self, reply: &Value) {
		if self.live_audio() {
			self.surface_reply("r", reply);
		}
	}

	/// Queues a live audio event (`audio-endpoints`, `live-levels`,
	/// `live-ended`) while the program speaks live audio
	/// ([`Self::live_audio`]), whether or not a surface of its listens:
	/// with the answers, as the host, not a view, says it.
	pub fn live_event(&mut self, event: &Value) {
		if self.live_audio() {
			self.surface_reply("e", event);
		}
	}

	/// What the views showing this screen cannot draw or report
	/// ([`Self::set_surface_blind`]).
	#[must_use]
	pub const fn surface_blind(&self) -> SurfaceBlind {
		self.tsp.blind
	}

	/// Leaves out of the `hello` reply what the views showing this screen
	/// cannot draw or report ([`SurfaceBlind`]): a host sets it while such a
	/// view shows it, and programs then send none of it. Nothing until told.
	/// Sends nothing: the host reports the change in a `features` event.
	pub const fn set_surface_blind(&mut self, blind: SurfaceBlind) {
		self.tsp.blind = blind;
	}

	/// Models surfaces even when [`SurfaceEnv::enabled`] is false: for a
	/// screen showing one of the host's own blocks (a plugin block), which
	/// draws nothing but surfaces, so turning program surfaces off would
	/// leave it blank.
	pub const fn set_block_surfaces(&mut self, on: bool) {
		self.tsp.block_surfaces = on;
	}

	/// Advances the host clock (monotonic milliseconds) that times nodes'
	/// ages; chunk reassembly never looks at it, so every copy parsing the
	/// same bytes joins the same messages. The crate never reads wall time; call
	/// this before feeding output. Until the first call time stands still,
	/// and the first call makes whatever arrived before it (a restored
	/// snapshot included) arrive at `now_ms`.
	pub fn set_surface_clock(&mut self, now_ms: u64) {
		if !self.tsp.surfaces.clock_set {
			self.tsp.surfaces.clock_set = true;
			let delta = now_ms.saturating_sub(self.tsp.surfaces.clock);
			for surface in &mut self.tsp.surfaces.list {
				surface.doc.rebase_clock(delta);
			}
		}
		self.tsp.surfaces.clock = now_ms;
	}

	/// The host clock (monotonic milliseconds) last passed to
	/// [`Self::set_surface_clock`].
	#[must_use]
	pub const fn surface_clock(&self) -> u64 {
		self.tsp.surfaces.clock
	}

	/// Every anchor row of the active buffer whose surface exists, oldest
	/// first, as range rows: a grid row at offset 0, negative for the
	/// scrollback (`-1` is its newest line). Nothing while the alternate
	/// screen is active.
	#[must_use]
	pub fn anchors(&self) -> Vec<(i64, SurfaceId)> {
		if self.alt_screen() {
			return Vec::new();
		}
		// A screen surface standing in for the live inline one draws at its
		// anchor once it has something to draw ([`Surfaces::stand_in`]).
		let stand_in = self.tsp.surfaces.stand_in();
		let drawn = |key: SurfaceId| match stand_in {
			Some(s) if s.drawn && s.inline == key => s.screen,
			_ => key,
		};
		let mut out: Vec<(i64, SurfaceId)> = self
			.tsp
			.anchors
			.iter()
			.filter(|(_, key)| self.tsp.surfaces.get(*key).is_some())
			.map(|&(abs, key)| (abs.wrapping_sub(self.scroll.pushed).cast_signed(), drawn(key)))
			.collect();
		for (row, line) in self.grid.iter().enumerate() {
			if let Some(key) = line.surface
				&& self.tsp.surfaces.get(key).is_some()
			{
				out.push((i64::try_from(row).unwrap_or(i64::MAX), drawn(key)));
			}
		}
		out
	}

	/// The anchor of the live or hibernated inline surface while it owns the
	/// pane, as [`Screen::anchors`] reports it: a program in surface mode is
	/// shown like one on the alternate screen, with no shell rows or scrollback
	/// around its document. `None` while the surface is suspended (the grid
	/// is handed back), closed, covered by a screen surface, or absent, and
	/// for flow surfaces, which never own the pane. A screen surface standing
	/// in for it ([`Surfaces::stand_in`]) owns the pane at its anchor once
	/// drawn; until then the inline surface still does.
	#[must_use]
	pub fn owning_anchor(&self) -> Option<(i64, SurfaceId)> {
		let surfaces = &self.tsp.surfaces;
		let key = if let Some(stand_in) = surfaces.stand_in() {
			if stand_in.drawn {
				stand_in.screen
			} else {
				stand_in.inline
			}
		} else {
			let live = surfaces.live().or_else(|| surfaces.hibernated())?;
			if live.mode() != SurfaceMode::Inline
				|| !matches!(live.state(), SurfaceState::Live | SurfaceState::Hibernated)
			{
				return None;
			}
			live.key()
		};
		self.anchors().into_iter().find(|&(_, k)| k == key)
	}

	/// Rows of the active grid in use: up to the cursor, the last row with
	/// text and the last anchor row, whichever is lowest. A program moving
	/// the cursor up to redraw what is above keeps the rows it left in use
	/// until it erases below the cursor or a prompt starts, so a frame drawn
	/// halfway through the redraw ends where the redraw will.
	#[must_use]
	pub fn used_rows(&self) -> u16 {
		let cached = self.used_rows.load(Ordering::Relaxed);
		if cached != 0 {
			return cached;
		}
		// Nothing before `floor` can raise the count.
		let floor = (self.cursor.row + 1)
			.max(self.scroll.reached)
			.min(self.rows);
		let content = (floor..self.grid.len())
			.rev()
			.find(|&row| {
				let line = &self.grid[row];
				line.surface.is_some() || line.has_text()
			})
			.map_or(floor, |row| row + 1);
		let used = u16::try_from(content.min(self.rows)).unwrap_or(u16::MAX);
		self.used_rows.store(used, Ordering::Relaxed);
		used
	}

	/// Whether the main screen was erased whole (ED 2, `clear`) and hasn't
	/// scrolled since: a view keeps its top row at the top instead of
	/// showing the scrollback above a short screen. `false` while the
	/// alternate screen is shown.
	#[must_use]
	pub const fn cleared(&self) -> bool {
		self.scroll.cleared && !self.alt_screen()
	}

	/// Queues a terminal → program event (`ESC _ tsp;e;<json> ESC \`) as
	/// program input. It travels on its own buffer, which a terminal
	/// mirroring a remote program forwards too. Dropped unless a program
	/// listens ([`Surfaces::listening`]): an event naming a surface (`sf`)
	/// needs that surface open and listening ([`Surface::listens`]), any
	/// other some listening surface. `send` additionally
	/// requires the advertised capability, string text and a live editable
	/// target whose owner explicitly reports `sendable:true`.
	pub fn surface_event(&mut self, event: &Value) {
		if event.get("ev").and_then(Value::as_str) == Some("send") {
			let Some(surface) = event
				.get("sf")
				.and_then(Value::as_str)
				.and_then(|sf| self.tsp.surfaces.open_by_id(sf))
				.and_then(|key| self.tsp.surfaces.get(key))
			else {
				return;
			};
			if !self.tsp.surfaces.features().send
				|| surface.state() != SurfaceState::Live
				|| event.get("text").and_then(Value::as_str).is_none()
				|| event
					.get("id")
					.and_then(Value::as_str)
					.and_then(|id| surface.doc().get(id))
					.is_none_or(|node| {
						!matches!(node.kind(), Kind::Editor | Kind::Input)
							|| node.props().get("readonly").and_then(Value::as_bool) == Some(true)
							|| node.props().get("disabled").and_then(Value::as_bool) == Some(true)
							|| node.props().get("hidden").and_then(Value::as_bool) == Some(true)
							|| node.props().get("sendable").and_then(Value::as_bool) != Some(true)
					}) {
				return;
			}
		}
		if !self.surface_hears(event) {
			return;
		}
		self.tsp.input.extend_from_slice(&wire::encode("e", event));
	}

	/// Whether a program reads `event` ([`Screen::surface_event`]): one
	/// naming a surface (`sf`) needs that surface open and listening
	/// ([`Surface::listens`]), any other some listening surface.
	fn surface_hears(&self, event: &Value) -> bool {
		match event.get("sf").and_then(Value::as_str) {
			Some(sf) => self
				.tsp
				.surfaces
				.open_by_id(sf)
				.and_then(|key| self.tsp.surfaces.get(key))
				.is_some_and(Surface::listens),
			None => self.tsp.surfaces.listening(),
		}
	}

	/// `bytes` written to the program, less the host events
	/// (`ESC _ tsp;e;<json> ESC \`) it no longer reads
	/// ([`Screen::surface_hears`]). A window decides what to send on a
	/// mirror that runs behind this screen: the ack for a frame it drew can
	/// arrive after the program closed its surface and exited, and the
	/// shell would read it as typed text. Everything else is kept as it is,
	/// an unterminated or malformed message included.
	#[must_use]
	pub fn heard_surface_input<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
		const START: &[u8] = b"\x1b_tsp;";
		const END: &[u8] = b"\x1b\\";
		let mut kept: Option<Vec<u8>> = None;
		let mut copied = 0;
		let mut at = 0;
		while let Some(start) = memmem::find(&bytes[at..], START).map(|i| at + i) {
			let inner = start + START.len();
			let Some(len) = memmem::find(&bytes[inner..], END) else {
				break;
			};
			let end = inner + len + END.len();
			let unheard = wire::split_ref(&bytes[inner..inner + len]).is_some_and(|message| {
				message.verb == "e"
					&& message.params.is_empty()
					&& serde_json::from_slice::<Value>(message.body)
						.is_ok_and(|event| !self.surface_hears(&event))
			});
			if unheard {
				let out = kept.get_or_insert_with(|| Vec::with_capacity(bytes.len()));
				out.extend_from_slice(&bytes[copied..start]);
				copied = end;
			}
			at = end;
		}
		match kept {
			None => Cow::Borrowed(bytes),
			Some(mut out) => {
				out.extend_from_slice(&bytes[copied..]);
				Cow::Owned(out)
			},
		}
	}

	/// The host drew frame `seq` of `surface`: an `ack` is queued, coalesced
	/// with any not yet sent to the highest sequence number. Ignored for
	/// closed or non-listening surfaces and sequences already acknowledged.
	pub fn surface_rendered(&mut self, surface: SurfaceId, seq: u64) {
		let tsp = &mut self.tsp;
		if let Some(s) = tsp.surfaces.get(surface) {
			queue_ack(&mut tsp.acks, s, seq);
		}
	}

	/// The host stopped showing the screen ([`Screen::set_visibility`]):
	/// nothing will draw the frames it applied since its last draw, so each
	/// surface's newest one is acknowledged now.
	pub(super) fn acknowledge_applied(&mut self) {
		let tsp = &mut self.tsp;
		for s in &tsp.surfaces.list {
			queue_ack(&mut tsp.acks, s, s.seq);
		}
	}

	/// The pane's program is being stopped to save resources: its
	/// full-screen surfaces are discarded and an open flow surface closes
	/// (kept), while its open inline session surface hibernates
	/// ([`SurfaceState::Hibernated`]): `main` and `dock` stay, `layer` goes,
	/// and nothing is sent to the program any more. A restarted program
	/// takes it back with `o` `adopt:true`. False when there was no inline
	/// surface to hibernate.
	pub fn hibernate_live_surfaces(&mut self) -> bool {
		self.touch();
		let screens: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.is_open() && s.mode == SurfaceMode::Screen)
			.map(Surface::key)
			.collect();
		for key in screens {
			self.remove_surface(key);
		}
		if let Some(key) = self.tsp.surfaces.open_in(Buffer::Main, SurfaceMode::Flow) {
			self.close_surface(key, true);
		}
		let inline = self.tsp.surfaces.open_in(Buffer::Main, SurfaceMode::Inline);
		self.tsp.surfaces.forget_program();
		self.tsp.acks.clear();
		let Some(key) = inline else {
			return false;
		};
		let surface = self.tsp.surfaces.get_mut(key).expect("open surface");
		surface.doc.hibernate();
		surface.hibernated = true;
		surface.closed = false;
		surface.quiet = true;
		self.surface_changed(key);
		true
	}

	/// Shows a frozen transcript as a hibernated inline session surface
	/// ([`Surface::from_frozen_tail`]) anchored at the cursor's row of the
	/// main screen (the stashed one's last blank row while the alternate
	/// screen is shown), its clocked ages counting from the screen's clock.
	/// Reuses an existing frozen anchor; a different session closes, kept.
	pub fn load_hibernated_surface(
		&mut self,
		header: &FrozenSurfaceHeader,
		initial_chunks: &[DecodedChunk],
	) -> SurfaceId {
		self.touch();
		let existing = self
			.tsp
			.surfaces
			.hibernated()
			.filter(|surface| surface.id() == header.surface_id)
			.map(Surface::key);
		let key = existing.unwrap_or_else(|| {
			self.crash_close(Buffer::Main, SurfaceMode::Inline);
			self.tsp.surfaces.allocate()
		});
		if existing.is_none() || self.tsp.surfaces.awaiting.contains(&key) {
			self.anchor_hibernated(key);
		}
		let clock = self.tsp.surfaces.clock;
		let mut surface = Surface::from_frozen_tail_at(key, header, initial_chunks, clock);
		if !surface.sheets.is_empty() {
			self.tsp.surfaces.sheets += 1;
			surface.sheets_version = self.tsp.surfaces.sheets;
		}
		let mut named = FrameNamed::default();
		for node in initial_chunks.iter().flat_map(|chunk| &chunk.nodes) {
			collect_wire_named(node, &mut named);
		}
		let media = named_media(&surface, key, &named.media);
		let blobs: Vec<String> = surface
			.doc
			.nodes()
			.flat_map(|node| drawn_blobs(node.kind(), node.props()))
			.map(str::to_owned)
			.collect();
		if let Some(slot) = self.tsp.surfaces.get_mut(key) {
			*slot = surface;
		} else {
			self.tsp.surfaces.insert(surface);
		}
		self.seek_blobs(blobs);
		self.events.extend(media.into_iter().map(Event::MediaNamed));
		self.surface_changed(key);
		key
	}

	/// With no history in a tail, rebind its session on the main grid. If
	/// history arrives later, its old landmark no longer binds a second time.
	fn anchor_hibernated(&mut self, key: SurfaceId) {
		self.tsp.surfaces.awaiting.retain(|&id| id != key);
		if let Some(stash) = self.scroll.main_stash.as_mut() {
			let at = stash
				.iter()
				.rposition(holds_nothing)
				.unwrap_or_else(|| stash.len().saturating_sub(1));
			if let Some(line) = stash.get_mut(at) {
				line.surface = Some(key);
			}
		} else {
			self.anchor_inline(key);
		}
	}

	/// Attaches the paging index to an already restored tail, with `loaded` in
	/// document order.
	pub fn index_hibernated_surface(
		&mut self,
		header: &FrozenSurfaceHeader,
		loaded: &[u32],
	) -> Option<SurfaceId> {
		let key = self.tsp.surfaces.hibernated()?.key();
		self.tsp.surfaces.get_mut(key)?.index_tail(header, loaded)?;
		if self.tsp.surfaces.awaiting.contains(&key) {
			self.anchor_hibernated(key);
		}
		self.touch();
		self.surface_changed(key);
		Some(key)
	}

	/// Splices `chunk` into the `main` of paged surface `key`
	/// ([`Surface::splice_chunk`]), its clocked ages counting from the
	/// screen's clock, and looks up the blobs it names.
	pub fn splice_surface_chunk(&mut self, key: SurfaceId, chunk: DecodedChunk) -> bool {
		let mut named = FrameNamed::default();
		for node in &chunk.nodes {
			collect_wire_named(node, &mut named);
		}
		let clock = self.tsp.surfaces.clock;
		let Some(surface) = self.tsp.surfaces.get_mut(key) else {
			return false;
		};
		if !surface.splice_chunk_at(chunk, clock) {
			return false;
		}
		let media = named_media(surface, key, &named.media);
		self.touch();
		self.seek_blobs(named.blobs);
		self.events.extend(media.into_iter().map(Event::MediaNamed));
		self.surface_changed(key);
		true
	}

	/// Evicts chunk `index` from the `main` of paged surface `key`
	/// ([`Surface::evict_chunk`]).
	pub fn evict_surface_chunk(
		&mut self,
		key: SurfaceId,
		index: u32,
		measured_height_px: Option<f32>,
	) -> bool {
		let evicted = self
			.tsp
			.surfaces
			.get_mut(key)
			.is_some_and(|s| s.evict_chunk(index, measured_height_px));
		if evicted {
			self.touch();
			self.surface_changed(key);
		}
		evicted
	}

	/// Sets the text the user typed into a hibernated surface's composer
	/// field ([`Surface::set_local_draft`]).
	pub fn set_hibernated_draft(
		&mut self,
		key: SurfaceId,
		node_id: &str,
		text: String,
		cursor: usize,
		decor: Option<serde_json::Value>,
	) -> bool {
		let set = self
			.tsp
			.surfaces
			.get_mut(key)
			.is_some_and(|s| s.set_local_draft(node_id, text, cursor, decor));
		if set {
			self.touch();
			self.surface_changed(key);
		}
		set
	}

	/// Sets the text of field `node_id` of a surface a lost program left
	/// ([`Screen::program_lost`]) to the draft the user had typed there, its
	/// caret at `cursor` (UTF-16).
	pub fn keep_lost_draft(&mut self, key: SurfaceId, node_id: &str, text: &str, cursor: usize) {
		if !self.tsp.surfaces.lost() {
			return;
		}
		let Some(surface) = self.tsp.surfaces.get_mut(key) else {
			return;
		};
		let draft =
			serde_json::json!({"text": text, "cursor": cursor, "anchor": null, "decor": null});
		surface
			.doc
			.apply_frame(&[serde_json::json!(["set", node_id, draft])], 0);
		self.touch();
		self.surface_changed(key);
	}

	/// The pane's program exited: every open surface closes as if with
	/// `keep:true` (full-screen ones are discarded, inline and flow ones
	/// kept), so the dead pane still
	/// shows the transcript, and nothing answers the program any more until
	/// something asks or opens a surface. A hibernated surface is not open
	/// and stays hibernated.
	pub fn close_live_surfaces(&mut self) {
		self.touch();
		self.tsp.surfaces.forget_program();
		let open: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.is_open())
			.map(Surface::key)
			.collect();
		for key in open {
			self.close_surface(key, true);
		}
	}

	/// Closes every surface the program had up, hibernated ones too, keeping
	/// all it showed ([`Screen::program_lost`]), and stops their clocks
	/// ([`Surfaces::lost`]). Their paging ends: chunks not loaded can't come
	/// any more, and the loaded ones must stay. Returns the full-screen ones,
	/// now inline and without an anchor yet; an empty one is removed.
	pub(super) fn keep_surfaces(&mut self) -> Vec<SurfaceId> {
		self.tsp.surfaces.forget_program();
		self.tsp.surfaces.lost = true;
		self.tsp.acks.clear();
		let up: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| !s.closed)
			.map(Surface::key)
			.collect();
		let mut pages = Vec::new();
		for key in up {
			let Some(surface) = self.tsp.surfaces.get_mut(key) else {
				continue;
			};
			surface.doc.keep_lost();
			surface.hibernated = false;
			surface.closed = true;
			surface.paged = None;
			if surface.mode == SurfaceMode::Screen {
				if surface
					.doc
					.get("main")
					.is_none_or(|main| main.children().is_empty())
				{
					self.remove_surface(key);
					continue;
				}
				surface.mode = SurfaceMode::Inline;
				surface.buffer = Buffer::Main;
				surface.stands_in = false;
				pages.push(key);
			}
			self.surface_changed(key);
		}
		pages
	}

	/// Anchors `key` on a row of its own below the main screen's text.
	pub(super) fn anchor_below(&mut self, key: SurfaceId) {
		let used = self.end_text();
		(self.vt.top, self.vt.bottom) = (0, self.rows - 1);
		(self.cursor.row, self.cursor.col, self.cursor.wrap_pending) =
			(used.saturating_sub(1), 0, false);
		self.anchor_inline(key);
	}

	/// The shell printed a prompt (OSC 133;A), so the program is gone and the
	/// shell has the pane back: every program surface is discarded, the ones
	/// the program already closed with `keep:true` included, the way leaving
	/// the alternate screen takes the program's screen with it. Lens blocks
	/// and flow surfaces are command output and stay (an open flow surface
	/// closes, kept), as do seeded surfaces ([`Screen::seed_surfaces`]),
	/// which are no program's. Nothing answers the program any more until
	/// something asks or opens a surface (an `adopt` after `fg` hears `gone`
	/// and starts over). A hibernated surface is no running program's
	/// either: the shell taking the pane closes it, kept like one closed
	/// with `keep:true` (its `dock` goes), so its transcript stays and a
	/// program started from the shell can still adopt it.
	pub(super) fn discard_surfaces(&mut self) {
		self.tsp.surfaces.forget_program();
		let hibernated: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.hibernated)
			.map(Surface::key)
			.collect();
		if self
			.tsp
			.inline_undo
			.as_ref()
			.is_some_and(|(key, _)| hibernated.contains(key))
		{
			self.tsp.inline_undo = None;
		}
		for &key in &hibernated {
			self.close_hibernated(key);
		}
		self.release_inline_anchor();
		let all: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| {
				!matches!(s.mode, SurfaceMode::Block | SurfaceMode::Flow)
					&& !s.seeded
					&& !hibernated.contains(&s.key)
			})
			.map(Surface::key)
			.collect();
		for key in all {
			self.remove_surface(key);
		}
		let flows: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode == SurfaceMode::Flow && s.is_open())
			.map(Surface::key)
			.collect();
		for key in flows {
			self.close_surface(key, true);
		}
	}

	/// Takes the host-originated program input queued by
	/// [`Screen::surface_event`] and [`Screen::surface_rendered`]; nothing
	/// once no program listens any more.
	pub(crate) fn take_surface_input(&mut self) -> Vec<u8> {
		if !self.tsp.surfaces.listening() {
			self.tsp.acks.clear();
			self.tsp.input.clear();
			return Vec::new();
		}
		for (key, seq) in std::mem::take(&mut self.tsp.acks) {
			let Some(surface) = self.tsp.surfaces.get_mut(key) else {
				continue;
			};
			if !surface.listens() || seq <= surface.acked {
				continue;
			}
			surface.acked = seq;
			let ack = json!({"ev": "ack", "sf": surface.id, "s": seq});
			self.tsp.input.extend_from_slice(&wire::encode("e", &ack));
		}
		std::mem::take(&mut self.tsp.input)
	}

	/// Defers surface work that would stall a screen lease.
	#[cfg(native)]
	pub(crate) fn defer_surface_work<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
		self.tsp.defer_surface_work = true;
		let result = run(self);
		self.tsp.defer_surface_work = false;
		result
	}

	/// Whether parsing stopped for work that needs to run off the screen lock.
	#[cfg(native)]
	pub(crate) const fn has_deferred_surface(&self) -> bool {
		self.tsp.deferred_surface.is_some()
	}

	/// Transfers pending surface work to the parser worker.
	#[cfg(native)]
	pub(crate) const fn take_deferred_surface(&mut self) -> Option<DeferredSurface> {
		self.tsp.deferred_surface.take()
	}

	/// Generation used to discard deferred work after a reset or outline.
	#[cfg(native)]
	pub(crate) const fn surface_generation(&self) -> u64 {
		self.tsp.generation
	}

	/// Applies the off-lock result, then defers any follow-up cache read.
	/// Gives back what a reset or outline since `generation` made stale, to
	/// drop off the lock; a lens read is never stale, as it may hold the end
	/// of the command.
	#[cfg(native)]
	pub(crate) fn apply_prepared_surface(
		&mut self,
		prepared: PreparedSurface,
		generation: u64,
	) -> Option<PreparedSurface> {
		if generation != self.tsp.generation && !matches!(prepared, PreparedSurface::Lens(_)) {
			return Some(prepared);
		}
		self.defer_surface_work(|screen| match prepared {
			PreparedSurface::Frame(frame) => screen.apply_prepared_frame(frame),
			PreparedSurface::Blob(mut result) => {
				let redraw =
					result.cached.is_some() && matches!(result.lookup.purpose, BlobPurpose::Referenced);
				screen.resolve_blob(&mut result.lookup.purpose, result.id, result.cached);
				if redraw {
					// The owner may already have drawn the frame without its blob.
					screen.open_surfaces_changed();
				}
				screen.resolve_blobs(result.lookup);
			},
			PreparedSurface::Lens(read) => screen.apply_lens_read(read),
		});
		None
	}

	/// Applies a frame parsed and pre-built off the screen lock by
	/// [`PreparedSurfaceFrame::prepare`].
	#[cfg(any(native, test))]
	pub(crate) fn apply_prepared_frame(&mut self, prepared: PreparedSurfaceFrame) {
		let _span = tracing::trace_span!("surface_apply_prepared").entered();
		self.touch();
		match prepared {
			PreparedSurfaceFrame::Malformed { bytes, error } => {
				tracing::debug!(kind = "tsp", bytes, "malformed surface body");
				self.surface_error(None, None, format!("malformed f body: {error}"));
				return;
			},
			PreparedSurfaceFrame::NoSf => {
				self.surface_error(None, None, "frame without sf".to_owned());
			},
			PreparedSurfaceFrame::Frame { sf, seq, ops } => {
				self.apply_prepared_surface_ops(&sf, seq, ops);
			},
		}
		self.enforce_surface_budget();
		self.sweep_surface_anchors();
	}

	/// An `APC tsp;…` string: `inner` is what follows `tsp;`.
	pub(super) fn surface_apc(&mut self, inner: &[u8]) {
		let _span = tracing::trace_span!("surface_protocol", bytes = inner.len()).entered();
		if !self.tsp.surfaces.env.enabled && !self.tsp.block_surfaces && !self.tsp.surfaces_restoring
		{
			return;
		}
		let Some(message) = wire::split_ref(inner) else {
			tracing::debug!(kind = "tsp", bytes = inner.len(), "malformed surface message");
			return;
		};
		// An outline knows which surfaces are open, not what they hold: that is
		// passed over before it is joined, parsed or put off for a worker.
		if self.outlined && matches!(message.verb.as_ref(), "b" | "f" | "s") {
			self.tsp.surfaces.chunks.reset();
			return;
		}
		let (joined, dropped) = self.tsp.surfaces.chunks.feed(message);
		if let Some(msg) = dropped {
			self.surface_error(None, None, msg);
		}
		match joined {
			Some(Joined::Owned(message)) => {
				#[cfg(native)]
				if self.tsp.defer_surface_work
					&& message.verb == "f"
					&& message.body.len() >= DEFER_FRAME_BYTES
				{
					self.tsp.deferred_surface = Some(DeferredSurface::Frame(message));
					return;
				}
				self.surface_message(&message.as_ref());
			},
			Some(Joined::Borrowed(message)) => {
				#[cfg(native)]
				if self.tsp.defer_surface_work
					&& message.verb == "f"
					&& message.body.len() >= DEFER_FRAME_BYTES
				{
					self.tsp.deferred_surface = Some(DeferredSurface::Frame(message.to_owned()));
					return;
				}
				self.surface_message(&message);
			},
			Some(Joined::Partial) | None => {},
		}
	}

	/// One whole program → terminal message.
	fn surface_message(&mut self, message: &MessageRef<'_>) {
		let verb = message.verb.as_ref();
		if verb == "b" {
			self.surface_blob(message);
			return;
		}
		// Unknown verbs are ignored, `t` among them: the program palette
		// older programs still send.
		if !matches!(verb, "q" | "o" | "f" | "s" | "x") {
			return;
		}
		// A program that asks or opens a surface reads the answers: a new
		// one after the last is gone.
		if matches!(verb, "q" | "o") {
			self.tsp.surfaces.program.wake();
		}
		let body: Value = match serde_json::from_slice(message.body) {
			Ok(body) => body,
			Err(error) => {
				tracing::debug!(kind = "tsp", bytes = message.body.len(), "malformed surface body");
				self.surface_error(None, None, format!("malformed {verb} body: {error}"));
				return;
			},
		};
		// A program that doesn't listen gets no answers, not even to this `o`.
		if verb == "o" && body.get("listen").and_then(Value::as_bool) == Some(false) {
			self.tsp.surfaces.program.deafen();
		}
		match verb {
			"q" => self.surface_query(&body),
			"o" => self.surface_open(message, &body),
			"f" => self.surface_frame(body),
			"s" => self.surface_sheet(&body),
			_ => self.surface_close(&body),
		}
		self.enforce_surface_budget();
	}

	/// `q`: `hello` and `blobs`.
	fn surface_query(&mut self, body: &Value) {
		match body.get("q").and_then(Value::as_str) {
			Some("hello") => {
				let speaks = body
					.get("v")
					.and_then(Value::as_array)
					.is_some_and(|v| v.iter().any(|v| v.as_u64() == Some(VERSION)));
				if !speaks {
					return;
				}
				self.shell.command_hello = true;
				// The `q` woke the program, so it is live.
				self.tsp.surfaces.program = Program::Live(Hello {
					app:      body.get("app").and_then(Value::as_str).map(str::to_owned),
					features: ProgramFeatures::from_names(
						body
							.get("features")
							.and_then(Value::as_array)
							.into_iter()
							.flatten()
							.filter_map(Value::as_str),
					),
				});
				let (term, ver) = self.config.term_program.as_ref().map_or_else(
					|| ("stencil-term".to_owned(), env!("CARGO_PKG_VERSION").to_owned()),
					|p| (p.name.clone(), p.version.clone()),
				);
				let kinds: Vec<&str> = Kind::ALL.iter().map(|k| k.as_str()).collect();
				let live = self.live_audio();
				let reply = json!({
					"r": "hello",
					"v": VERSION,
					"term": term,
					"ver": ver,
					"kinds": kinds,
					"features": self.surface_features(),
					"apc": APC_LIMIT,
					"credits": CREDITS,
					"cols": self.cols,
					"cell": {"w": self.cell_px.width, "h": self.cell_px.height},
					"dark": self.tsp.surfaces.env.dark,
					"reduceMotion": self.tsp.surfaces.env.reduce_motion,
					"hour12": self.tsp.surfaces.env.hour12,
				});
				self.surface_reply("r", &reply);
				// A snapshot's replayed `hello` asks nothing of the host.
				if live && !self.tsp.surfaces_restoring {
					self.live_query(LiveQuery::Hello);
				}
			},
			Some(q @ ("live-offer" | "live-answer" | "live-mute" | "live-close")) => {
				if !self.live_audio() || self.tsp.surfaces_restoring {
					return;
				}
				let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_owned);
				let Some(call) = text("call").filter(|call| !call.is_empty()) else {
					self.surface_error(None, None, format!("{q} without call"));
					return;
				};
				let query = match q {
					"live-offer" => {
						LiveQuery::Offer { call, endpoint: text("endpoint").unwrap_or_default() }
					},
					"live-answer" => {
						let Some(sdp) = text("sdp") else {
							self.surface_error(None, None, format!("{q} without sdp"));
							return;
						};
						LiveQuery::Answer { call, sdp }
					},
					"live-mute" => {
						let Some(muted) = body.get("muted").and_then(Value::as_bool) else {
							self.surface_error(None, None, format!("{q} without muted"));
							return;
						};
						LiveQuery::Mute { call, muted }
					},
					_ => LiveQuery::Close { call },
				};
				self.live_query(query);
			},
			Some("blobs") => {
				let ids: Vec<_> = body
					.get("ids")
					.and_then(Value::as_array)
					.map_or_default(|ids| {
						ids.iter()
							.filter_map(Value::as_str)
							.map(str::to_owned)
							.collect()
					});
				self.resolve_blobs(BlobLookup {
					ids:     ids.into_iter(),
					purpose: BlobPurpose::Query { have: Vec::new(), loaded: false },
				});
			},
			_ => {},
		}
	}

	/// `o`: open, adopt, or (with the private `key=` parameter of a
	/// snapshot being replayed) restore a surface; lens blocks only come
	/// back this way. A program's `key=` and `buf=` are ignored.
	fn surface_open(&mut self, message: &MessageRef<'_>, body: &Value) {
		let Some(id) = body
			.get("id")
			.and_then(Value::as_str)
			.filter(|id| !id.is_empty())
		else {
			self.surface_error(None, None, "open without id".to_owned());
			return;
		};
		let mode = match body.get("mode").and_then(Value::as_str) {
			None | Some("inline") => SurfaceMode::Inline,
			Some("screen") => SurfaceMode::Screen,
			Some("flow") => SurfaceMode::Flow,
			Some("block") if self.tsp.surfaces_restoring => SurfaceMode::Block,
			Some(other) => {
				self.surface_error(Some(id), None, format!("unknown mode {other}"));
				return;
			},
		};
		let opening = Opening::of(body);
		if body.get("adopt").and_then(Value::as_bool) == Some(true) {
			self.surface_adopt(id, opening);
			return;
		}
		let restored = message
			.param("key")
			.filter(|_| self.tsp.surfaces_restoring)
			.and_then(|k| k.parse::<u32>().ok());
		let (key, buffer) = if let Some(n) = restored {
			let key = SurfaceId::new(n).filter(|key| self.tsp.surfaces.get(*key).is_none());
			let Some(key) = key else {
				self.surface_error(Some(id), None, format!("surface key {n} is in use"));
				return;
			};
			self.tsp.surfaces.next = self.tsp.surfaces.next.max(n.saturating_add(1));
			let buffer = if message.param("buf") == Some("a") {
				Buffer::Alt
			} else {
				Buffer::Main
			};
			(key, buffer)
		} else {
			let buffer = match mode {
				SurfaceMode::Inline | SurfaceMode::Flow if self.alt_screen() => {
					let what = if mode == SurfaceMode::Flow {
						"flow"
					} else {
						"inline"
					};
					self.surface_error(Some(id), None, format!("{what} surfaces need the main screen"));
					return;
				},
				SurfaceMode::Inline | SurfaceMode::Flow | SurfaceMode::Block => Buffer::Main,
				SurfaceMode::Screen => self.tsp.surfaces.active(),
			};
			(self.tsp.surfaces.allocate(), buffer)
		};
		if mode != SurfaceMode::Block {
			self.crash_close(buffer, mode);
		}
		if restored.is_none() {
			match mode {
				// Only a program's session gives the shell its cursor back: a
				// flow surface is output that stays.
				SurfaceMode::Inline => {
					let anchored = self.anchor_inline(key);
					self.tsp.inline_undo = Some((key, anchored));
				},
				SurfaceMode::Flow => {
					if !(self.behind_conpty() && self.anchor_above_cursor(key)) {
						self.anchor_inline(key);
					}
				},
				SurfaceMode::Screen | SurfaceMode::Block => {},
			}
		}
		let mut surface = Surface::new(key, id, mode, buffer);
		surface.closed = mode == SurfaceMode::Block;
		if mode == SurfaceMode::Block
			&& restored.is_some()
			&& let Some(span) = message
				.param("span")
				.and_then(|s| s.parse::<usize>().ok())
				.filter(|&n| n >= 1)
		{
			surface.covered_rows = span;
		}
		surface.title = opening.title;
		surface.role = opening.role;
		surface.font = opening.font;
		surface.quiet = opening.quiet;
		surface.closable = opening.closable;
		surface.chat = opening.chat;
		surface.stands_in = mode == SurfaceMode::Screen && opening.inline;
		surface.seeded = self.tsp.surfaces_restoring && message.param("seeded").is_some();
		self.tsp.surfaces.insert(surface);
		// A hibernated surface replays open, so its frames apply, and
		// hibernates once the replay is done (`restore_surfaces`).
		if restored.is_some() && mode == SurfaceMode::Inline && message.param("hibernated").is_some()
		{
			self.tsp.surfaces.hibernating.push(key);
		}
		self.surface_changed(key);
	}

	/// `o` with `adopt`: reopen the newest closed or hibernated inline
	/// surface with this id (`quiet` with `listen:false`, `closable`, `chat`
	/// and `font` as the open says), or tell the program it is gone unless
	/// it doesn't listen. A hibernated one gives up its `dock` and focus as
	/// [`Document::close`] does for a closed one (the program sends its
	/// live composer again; hosts read [`Surface::composer_draft`] before
	/// waking it), keeping `main`; its paging ends once every chunk is
	/// loaded. Its frames count afresh: a program that adopts over a new
	/// connection numbers them from 1 again, and an `ack` measured against
	/// the old count would never go out.
	fn surface_adopt(&mut self, id: &str, opening: Opening) {
		let Opening { title, role, quiet, closable, chat, inline: _, font } = opening;
		let open = self.tsp.surfaces.open_in(Buffer::Main, SurfaceMode::Inline);
		if let Some(key) = open
			&& self.tsp.surfaces.get(key).is_some_and(|s| s.id == id)
		{
			return;
		}
		let found = self
			.tsp
			.surfaces
			.list
			.iter()
			.rev()
			.find(|s| {
				(s.closed || s.hibernated) && !s.seeded && s.mode == SurfaceMode::Inline && s.id == id
			})
			.map(Surface::key);
		let Some(key) = found else {
			if !quiet {
				self.surface_reply("e", &json!({"ev": "gone", "ids": [id]}));
			}
			return;
		};
		// Closed first, so the crash-close of what it replaces leaves it.
		self.close_hibernated(key);
		self.crash_close(Buffer::Main, SurfaceMode::Inline);
		let surface = self.tsp.surfaces.get_mut(key).expect("found above");
		if surface
			.paged
			.as_ref()
			.is_some_and(|paged| paged.loaded.len() == paged.chunks.len())
		{
			surface.paged = None;
		}
		surface.closed = false;
		surface.seq = 0;
		surface.acked = 0;
		surface.quiet = quiet;
		surface.closable = closable;
		surface.chat = chat;
		surface.font = font;
		if title.is_some() {
			surface.title = title;
		}
		if role.is_some() {
			surface.role = role;
		}
		self.tsp.acks.retain(|(k, _)| *k != key);
		self.surface_changed(key);
	}

	/// `f`: applies an owned frame op by op without deep-cloning prop maps;
	/// rejected ops become `error` events.
	fn surface_frame(&mut self, body: Value) {
		let Value::Object(mut obj) = body else {
			self.surface_error(None, None, "frame without sf".to_owned());
			return;
		};
		let Some(Value::String(sf)) = obj.remove("sf") else {
			self.surface_error(None, None, "frame without sf".to_owned());
			return;
		};
		let seq = obj.get("s").and_then(Value::as_u64).unwrap_or(0);
		let mut ops = match obj.remove("ops") {
			Some(Value::Array(ops)) => Some(ops),
			_ => None,
		};
		self.apply_surface_ops_owned(&sf, seq, ops.as_deref_mut());
	}

	/// Applies a native frame without disturbing the byte parser. Returns
	/// false for a body that cannot be sent to a mirror (oversize/too deep).
	pub fn apply_surface_frame(&mut self, frame: &crate::surface::Frame) -> bool {
		let enabled = !self.outlined
			&& (self.tsp.surfaces.env.enabled
				|| self.tsp.block_surfaces
				|| self.tsp.surfaces_restoring);
		if enabled && let Some(msg) = self.tsp.surfaces.chunks.interrupt() {
			self.surface_error(None, None, msg);
		}
		if let Err(error) = frame.check_body(wire::MAX_FRAME) {
			if enabled {
				self.surface_error(None, None, error);
			}
			return false;
		}
		if enabled {
			self.touch();
			self.apply_surface_ops_borrowed(&frame.sf, frame.s, Some(&frame.ops));
			self.enforce_surface_budget();
			self.sweep_surface_anchors();
		}
		true
	}

	fn resolve_frame_surface(&self, sf: &str) -> Option<SurfaceId> {
		self.tsp.surfaces.open_by_id(sf).or_else(|| {
			self
				.tsp
				.surfaces
				.list
				.iter()
				.rfind(|s| s.mode == SurfaceMode::Block && s.id == sf)
				.map(Surface::key)
				.filter(|_| self.tsp.surfaces_restoring)
		})
	}

	fn apply_surface_ops_borrowed(&mut self, sf: &str, seq: u64, ops: Option<&[Value]>) {
		let Some(key) = self.resolve_frame_surface(sf) else {
			self.surface_error(Some(sf), Some(seq), format!("unknown surface {sf}"));
			return;
		};
		let Some(ops) = ops else {
			self.surface_error(Some(sf), Some(seq), "frame ops must be an array".to_owned());
			return;
		};
		let clock = self.tsp.surfaces.clock;
		let surface = self.tsp.surfaces.get_mut(key).expect("open surface");
		let (errors, named) = surface.doc.apply_frame_with_named(ops, clock);
		self.finish_surface_ops(key, sf, seq, errors, named);
	}

	fn apply_surface_ops_owned(&mut self, sf: &str, seq: u64, ops: Option<&mut [Value]>) {
		let Some(key) = self.resolve_frame_surface(sf) else {
			self.surface_error(Some(sf), Some(seq), format!("unknown surface {sf}"));
			return;
		};
		let Some(ops) = ops else {
			self.surface_error(Some(sf), Some(seq), "frame ops must be an array".to_owned());
			return;
		};
		let clock = self.tsp.surfaces.clock;
		let surface = self.tsp.surfaces.get_mut(key).expect("open surface");
		let (errors, named) = surface.doc.apply_frame_owned(ops, clock);
		self.finish_surface_ops(key, sf, seq, errors, named);
	}

	#[cfg(any(native, test))]
	fn apply_prepared_surface_ops(&mut self, sf: &str, seq: u64, ops: Option<Vec<PreparedOp>>) {
		let Some(key) = self.resolve_frame_surface(sf) else {
			if let Some(ops) = ops {
				discard_prepared_ops(ops);
			}
			self.surface_error(Some(sf), Some(seq), format!("unknown surface {sf}"));
			return;
		};
		let Some(ops) = ops else {
			self.surface_error(Some(sf), Some(seq), "frame ops must be an array".to_owned());
			return;
		};
		let clock = self.tsp.surfaces.clock;
		let surface = self.tsp.surfaces.get_mut(key).expect("open surface");
		let (errors, named) = surface.doc.apply_prepared_ops(ops, clock);
		self.finish_surface_ops(key, sf, seq, errors, named);
	}

	fn finish_surface_ops(
		&mut self,
		key: SurfaceId,
		sf: &str,
		seq: u64,
		errors: Vec<(usize, String)>,
		named: FrameNamed,
	) {
		let restoring = self.tsp.surfaces_restoring;
		let surface = self.tsp.surfaces.get_mut(key).expect("open surface");
		surface.seq = seq;
		let stands_in = surface.stands_in;
		let media: Vec<NamedMedia> = if restoring {
			Vec::new()
		} else {
			named_media(surface, key, &named.media)
		};
		self.seek_blobs(named.blobs);
		self.events.extend(media.into_iter().map(Event::MediaNamed));
		for (op, msg) in errors {
			self.surface_reply("e", &json!({"ev": "error", "sf": sf, "s": seq, "op": op, "msg": msg}));
		}
		self.surface_changed(key);
		// A hidden screen or a stand-in still receiving its first
		// presentation has no draw to return the sender's frame credits.
		if !restoring
			&& (!self.visibility()
				|| (stands_in
					&& self
						.tsp
						.surfaces
						.stand_in()
						.is_some_and(|s| s.screen == key && !s.drawn)))
		{
			self.surface_rendered(key, seq);
		}
	}

	/// `b`: one blob, base64, named by the sha256 of its bytes. An `id`
	/// parameter (older programs send one) is ignored.
	fn surface_blob(&mut self, message: &MessageRef<'_>) {
		if message.body.len() / 4 * 3 > MAX_BLOB + 3 {
			self.surface_error(None, None, format!("blob over {MAX_BLOB} bytes"));
			return;
		}
		let bytes = match STANDARD.decode(message.body) {
			Ok(bytes) if bytes.len() <= MAX_BLOB => bytes,
			Ok(_) => {
				self.surface_error(None, None, format!("blob over {MAX_BLOB} bytes"));
				return;
			},
			Err(error) => {
				self.surface_error(None, None, format!("malformed b body: {error}"));
				return;
			},
		};
		let id = crate::surface::sha256_hex(&bytes);
		let mime = message.param("mime").unwrap_or_default().to_owned();
		let bytes: Arc<[u8]> = bytes.into();
		if let Some(dir) = &self.config.blob_cache {
			blob_cache::save(dir, &id, Arc::clone(&bytes));
		}
		self.take_in_blob(id, mime, bytes);
		self.open_surfaces_changed();
	}

	/// `s`: one stylesheet of the open surface `sf` names (the active
	/// buffer's live surface when it names none): a non-empty `css` sets it
	/// (in place when the name exists, last otherwise), none removes it.
	/// Rejected whole when the name is malformed or the surface's sheets
	/// would exceed [`MAX_SHEETS`].
	fn surface_sheet(&mut self, body: &Value) {
		let sf = body.get("sf").and_then(Value::as_str);
		let target = match sf {
			Some(sf) => self.tsp.surfaces.open_by_id(sf),
			None => self.tsp.surfaces.live_id(),
		};
		let Some(key) = target else {
			let msg = sf.map_or_else(
				|| "stylesheet without an open surface".to_owned(),
				|sf| format!("unknown surface {sf}"),
			);
			self.surface_error(sf, None, msg);
			return;
		};
		let surface = self.tsp.surfaces.get(key).expect("open surface");
		let id = surface.id.clone();
		let Some(name) = body.get("name").and_then(Value::as_str).filter(|name| {
			(1..=64).contains(&name.len())
				&& name
					.bytes()
					.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
		}) else {
			self.surface_error(Some(&id), None, "bad sheet name".to_owned());
			return;
		};
		let css = match body.get("css") {
			None | Some(Value::Null) => "",
			Some(Value::String(css)) => css.as_str(),
			Some(_) => {
				self.surface_error(Some(&id), None, format!("sheet {name} css must be a string"));
				return;
			},
		};
		let at = surface.sheets.iter().position(|s| s.name == name);
		let others: usize = surface
			.sheets
			.iter()
			.filter(|s| s.name != name)
			.map(|s| s.css.len())
			.sum();
		if others + css.len() > MAX_SHEETS {
			self.surface_error(
				Some(&id),
				None,
				format!("stylesheets of {id} over {MAX_SHEETS} bytes"),
			);
			return;
		}
		self.tsp.surfaces.sheets += 1;
		let version = self.tsp.surfaces.sheets;
		let surface = self.tsp.surfaces.get_mut(key).expect("open surface");
		match (at, css.is_empty()) {
			(Some(at), true) => {
				surface.sheets.remove(at);
			},
			(Some(at), false) => css.clone_into(&mut surface.sheets[at].css),
			(None, false) => surface
				.sheets
				.push(ProgramSheet { name: name.to_owned(), css: css.to_owned() }),
			(None, true) => {},
		}
		surface.sheets_version = version;
		self.surface_changed(key);
	}

	/// `x`: closes an open surface, keeping `main` in scrollback or not.
	fn surface_close(&mut self, body: &Value) {
		let Some(id) = body.get("id").and_then(Value::as_str) else {
			self.surface_error(None, None, "close without id".to_owned());
			return;
		};
		let Some(key) = self.tsp.surfaces.open_by_id(id) else {
			self.surface_error(Some(id), None, format!("unknown surface {id}"));
			return;
		};
		let keep = body.get("keep").and_then(Value::as_bool).unwrap_or(true);
		self.close_surface(key, keep);
	}

	/// Closes `key`: kept surfaces (inline and flow) drop their live-only
	/// regions, full-screen or unkept ones are removed.
	fn close_surface(&mut self, key: SurfaceId, keep: bool) {
		let Some(surface) = self.tsp.surfaces.get_mut(key) else {
			return;
		};
		if keep && matches!(surface.mode, SurfaceMode::Inline | SurfaceMode::Flow) {
			surface.closed = true;
			surface.doc.close();
			self.surface_changed(key);
		} else {
			self.remove_surface(key);
		}
	}

	/// A hibernated surface closes, kept: it gives up its `dock` and focus
	/// ([`Document::close`]) and stays adoptable.
	fn close_hibernated(&mut self, key: SurfaceId) {
		let Some(surface) = self.tsp.surfaces.get_mut(key).filter(|s| s.hibernated) else {
			return;
		};
		surface.hibernated = false;
		surface.closed = true;
		surface.doc.close();
		self.surface_changed(key);
	}

	/// Crash-closes what a new surface of `mode` in `buffer` replaces. A
	/// screen surface replaces the buffer's screen surface and only covers
	/// its inline one, which stays live beneath. An inline surface (a
	/// program starting its session) replaces the inline surface, a
	/// hibernated one included (closed, kept), and discards any screen
	/// surface still covering it. A flow surface only replaces the flow
	/// surface, which the others leave alone.
	fn crash_close(&mut self, buffer: Buffer, mode: SurfaceMode) {
		if mode == SurfaceMode::Inline
			&& let Some(key) = self.tsp.surfaces.open_in(buffer, SurfaceMode::Screen)
		{
			self.close_surface(key, false);
		}
		if mode == SurfaceMode::Inline {
			let hibernated: Vec<SurfaceId> = self
				.tsp
				.surfaces
				.list
				.iter()
				.filter(|s| s.hibernated && s.buffer == buffer)
				.map(Surface::key)
				.collect();
			for key in hibernated {
				self.close_hibernated(key);
			}
		}
		if let Some(key) = self.tsp.surfaces.open_in(buffer, mode) {
			self.close_surface(key, true);
		}
	}

	/// Removes `key` and forgets its anchors; a block still capturing stops
	/// (its output goes to the grid from here on). The program's inline
	/// session surface gives its anchor row back first, as the shell's
	/// prompt would ([`Screen::release_inline_anchor`]).
	pub(super) fn remove_surface(&mut self, key: SurfaceId) {
		let Some(removed) = self.tsp.surfaces.remove(key) else {
			return;
		};
		#[cfg(native)]
		if removed.doc.len() > 64 {
			stencil_thread::pool(stencil_thread::Qos::Background).spawn(move || drop(removed));
		}
		#[cfg(not(native))]
		drop(removed);
		if self.shell.lens.as_ref().is_some_and(|c| c.key() == key) {
			self.shell.lens = None;
		}
		self.tsp.anchors.retain(|(_, k)| *k != key);
		if self
			.tsp
			.inline_undo
			.as_ref()
			.is_some_and(|(k, _)| *k == key)
		{
			self.release_inline_anchor();
		}
		for line in self
			.grid
			.iter_mut()
			.chain(self.scroll.main_stash.iter_mut().flatten())
		{
			if line.surface == Some(key) {
				line.surface = None;
			}
		}
		self.tsp.acks.retain(|(k, _)| *k != key);
		self.surface_changed(key);
	}

	/// Drops a surface whose anchor row is gone; an open one tells its
	/// program, if it listens.
	fn lose_surface(&mut self, key: SurfaceId) {
		let Some(surface) = self.tsp.surfaces.get(key) else {
			return;
		};
		// An outline keeps no scrollback, so a session's anchor leaving it
		// says nothing about the session, which the host's screen still has.
		if self.outlined && surface.mode == SurfaceMode::Inline {
			return;
		}
		if surface.listens() {
			let gone = json!({"ev": "gone", "sf": surface.id, "ids": [surface.id]});
			self.surface_reply("e", &gone);
		}
		self.remove_surface(key);
	}

	/// Turns the cursor row into the anchor row of `key` (after ending a row
	/// that holds text) and moves the cursor to the start of the next row.
	/// Returns what that replaced, so a lens block can take it back.
	pub(super) fn anchor_inline(&mut self, key: SurfaceId) -> Anchored {
		let cursor = (self.cursor.row, self.cursor.col, self.cursor.wrap_pending);
		let start = self.scroll.pushed;
		let started_blank = self.cursor_at_blank_row();
		if !started_blank {
			self.control(b'\r');
			self.index();
		}
		let before = self.scroll.pushed - start;
		let row = self.cursor.row;
		self.clear_selection_on_line(row);
		let mut line = self.default_line();
		line.surface = Some(key);
		let replaced = std::mem::replace(&mut self.grid[row], line);
		let above_wrapped = row
			.checked_sub(1)
			.map(|above| std::mem::replace(&mut self.grid[above].wrapped, false));
		self.control(b'\r');
		self.index();
		Anchored {
			row,
			replaced,
			above_wrapped,
			cursor,
			can_reclaim: started_blank && self.cursor.row > row,
			before,
			after: self.scroll.pushed - start - before,
			pushed: self.scroll.pushed,
			size: (self.cols, self.rows),
		}
	}

	/// Anchors flow surface `key` behind a `ConPTY` on the blank row above
	/// the cursor, moving nothing. A `ConPTY` keeps a screen of its own that
	/// never sees a row this screen adds and writes at that screen's rows
	/// (PowerShell's prompt after `?`, `Write-Progress` restoring what it
	/// covered), so its program leaves a blank row for the anchor (`tern ask`
	/// under Windows ends one before it opens its surface) and both screens
	/// keep the same rows. False, anchoring nothing, unless the cursor starts
	/// a blank row under another.
	fn anchor_above_cursor(&mut self, key: SurfaceId) -> bool {
		let Some(above) = self.cursor.row.checked_sub(1) else {
			return false;
		};
		if !self.cursor_at_blank_row() || !holds_nothing(&self.grid[above]) {
			return false;
		}
		self.clear_selection_on_line(above);
		let mut line = self.default_line();
		line.surface = Some(key);
		self.grid[above] = line;
		if let Some(row) = above.checked_sub(1) {
			self.grid[row].wrapped = false;
		}
		true
	}

	/// Whether the cursor starts a row that [`holds_nothing`], with no wrap
	/// pending onto it.
	pub(super) fn cursor_at_blank_row(&self) -> bool {
		self.cursor.col == 0
			&& !self.cursor.wrap_pending
			&& holds_nothing(&self.grid[self.cursor.row])
	}

	/// Whether the grid still holds `anchored` as [`Screen::anchor_inline`]
	/// left it, its anchor row at `at`: nothing scrolled into the scrollback
	/// since and the size is the same.
	pub(super) fn anchor_intact(&self, at: usize, anchored: &Anchored) -> bool {
		anchored.pushed == self.scroll.pushed
			&& anchored.size == (self.cols, self.rows)
			&& anchored
				.row
				.checked_sub(usize::try_from(anchored.after).unwrap_or(usize::MAX))
				== Some(at)
	}

	/// Undoes [`Screen::anchor_inline`]: the rows it scrolled come back, the
	/// anchor row is the line it replaced and the cursor is where it was.
	/// Only for an anchor that [`Screen::anchor_intact`] vouches for.
	pub(super) fn restore_anchor(&mut self, anchored: Anchored) {
		for _ in 0..anchored.after {
			self.pull_down_from_history();
		}
		if let Some(wrapped) = anchored.above_wrapped {
			self.grid[anchored.row - 1].wrapped = wrapped;
		}
		self.grid[anchored.row] = anchored.replaced;
		for _ in 0..anchored.before {
			self.pull_down_from_history();
		}
		(self.cursor.row, self.cursor.col, self.cursor.wrap_pending) = anchored.cursor;
	}

	/// The program's session ends (it removes its inline surface, as omp
	/// does when it quits, or the shell prints its prompt) with the cursor
	/// still where anchoring the surface left it, at the start of the row
	/// below: the program drew nothing in the grid, so the cursor goes back
	/// to where the program found it.
	///
	/// A terminal that knows no surfaces never moves the cursor for one.
	/// Under Windows the program's output passes through a `ConPTY`, which
	/// keeps a screen of its own and draws the shell's prompt and its echo
	/// from that: with the cursor a row apart the prompt lands on one row
	/// and what is typed after it on another.
	fn release_inline_anchor(&mut self) {
		let Some((key, anchored)) = self.tsp.inline_undo.take() else {
			return;
		};
		let Some(at) = self.grid.iter().position(|line| line.surface == Some(key)) else {
			return;
		};
		let cursor = (self.cursor.row, self.cursor.col, self.cursor.wrap_pending);
		if cursor != (at + 1, 0, false) {
			return;
		}
		if self.anchor_intact(at, &anchored) {
			self.clear_selection_on_line(at);
			self.restore_anchor(anchored);
		} else if self.behind_conpty()
			&& anchored.size != (self.cols, self.rows)
			&& anchored.can_reclaim
			&& has_no_text_or_bar(&self.grid[at])
			&& self.cursor_at_blank_row()
		{
			// Reflow invalidated the saved lines, but the anchor still marks
			// the blank row where the console left its cursor. Reclaim just
			// that position, without restoring pre-resize grid contents.
			self.cursor.row = at;
		}
	}

	/// After a feed: drops anchored surfaces (inline, flow and blocks) whose
	/// anchor row was erased or scrolled away inside the grid.
	pub(super) fn sweep_surface_anchors(&mut self) {
		if self.tsp.surfaces_restoring {
			return;
		}
		let inline = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode != SurfaceMode::Screen)
			.count();
		if inline == 0 {
			return;
		}
		let grid = self.scroll.main_stash.as_ref().unwrap_or(&self.grid);
		let in_grid: Vec<SurfaceId> = grid
			.iter()
			.filter_map(|line| line.surface)
			.filter(|key| self.tsp.surfaces.get(*key).is_some())
			.collect();
		if inline <= in_grid.len() + self.tsp.anchors.len() + self.tsp.surfaces.awaiting.len() {
			return;
		}
		let history: std::collections::HashSet<SurfaceId> =
			self.tsp.anchors.iter().map(|(_, key)| *key).collect();
		let lost: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode != SurfaceMode::Screen)
			.map(Surface::key)
			.filter(|key| {
				!in_grid.contains(key)
					&& !history.contains(key)
					&& !self.tsp.surfaces.awaiting.contains(key)
			})
			.collect();
		for key in lost {
			self.lose_surface(key);
		}
	}

	/// The scrollback's oldest line, the anchor of `key`, was dropped.
	pub(super) fn surface_evicted(&mut self, key: SurfaceId) {
		if let Some(at) = self.tsp.anchors.iter().position(|(_, k)| *k == key) {
			self.tsp.anchors.remove(at);
		}
		self.lose_surface(key);
	}

	/// The scrollback's newest line moved back into the grid.
	pub(super) fn surface_line_popped(&mut self, line: &Line) {
		if let Some(key) = line.surface
			&& let Some(at) = self.tsp.anchors.iter().rposition(|(_, k)| *k == key)
		{
			self.tsp.anchors.remove(at);
		}
	}

	/// The scrollback was cleared: its anchored surfaces go with it.
	pub(super) fn surface_history_cleared(&mut self) {
		for (_, key) in std::mem::take(&mut self.tsp.anchors) {
			self.lose_surface(key);
		}
	}

	/// The scrollback was rebuilt (a resize) with surfaces anchored at
	/// `anchors` (index among its lines, surface): re-index it.
	pub(super) fn surface_history_rebuilt(&mut self, anchors: Vec<(usize, SurfaceId)>) {
		let base = self.scroll.pushed - self.scroll.history.len() as u64;
		self.tsp.anchors = anchors
			.into_iter()
			.filter(|(_, key)| self.tsp.surfaces.get(*key).is_some())
			.map(|(i, key)| (base + i as u64, key))
			.collect();
	}

	/// The buffer switched (or the alternate screen was cleared): the
	/// alternate buffer's surfaces go with its contents.
	pub(super) fn surface_buffer_switched(&mut self) {
		self.tsp.surfaces.alt = self.alt_screen();
		let alt: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.buffer == Buffer::Alt)
			.map(Surface::key)
			.collect();
		for key in alt {
			self.lose_surface(key);
		}
	}

	/// RIS: every surface, blob and chunk is forgotten, a capture included;
	/// nothing is reported.
	pub(super) fn surfaces_reset(&mut self) {
		self.shell.lens = None;
		self.shell.finished_lens = None;
		#[cfg(native)]
		{
			self.tsp.generation = self.tsp.generation.wrapping_add(1);
			self.tsp.deferred_surface = None;
		}
		for key in self.tsp.surfaces.reset() {
			self.events.push(Event::SurfaceChanged(key));
		}
		self.tsp.anchors.clear();
		self.tsp.acks.clear();
		for line in self
			.grid
			.iter_mut()
			.chain(self.scroll.main_stash.iter_mut().flatten())
		{
			line.surface = None;
		}
	}

	/// Leaves of the surfaces what an outline keeps ([`Screen::outline`]):
	/// each program session and screen surface as it was opened, its document
	/// empty. Lens blocks and flow output are only their documents. A frame
	/// put off for a worker, or on it, is of the screen this was: the
	/// generation tells work for the old screen from work for the new one.
	pub(super) fn outline_surfaces(&mut self) {
		#[cfg(native)]
		{
			self.tsp.generation = self.tsp.generation.wrapping_add(1);
			self.tsp.deferred_surface = None;
		}
		self.tsp.surfaces.chunks.outline();
		let gone: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| matches!(s.mode, SurfaceMode::Block | SurfaceMode::Flow))
			.map(Surface::key)
			.collect();
		for key in gone {
			self.remove_surface(key);
		}
		self.tsp.surfaces.empty_documents();
		self.tsp.acks.clear();
		self.tsp.relayed_blobs = Vec::new();
		self.tsp.missing_blobs = Vec::new();
		self.tsp.unread_blobs = Vec::new();
	}

	/// Evicts under the retention budget: closed surfaces whole (lens blocks
	/// included, bar the one capturing), oldest first, then the oldest
	/// `main` children of open ones up to the first one not settled (which
	/// their programs hear about with `gone`, when they listen).
	pub(super) fn enforce_surface_budget(&mut self) {
		let budget = self.tsp.surfaces.budget;
		let capturing = self.shell.lens.as_ref().map(|c| c.key());
		while self.tsp.surfaces.weight() > budget {
			let closed = self
				.tsp
				.surfaces
				.list
				.iter()
				.find(|s| s.closed && Some(s.key) != capturing)
				.map(Surface::key);
			if let Some(key) = closed {
				self.remove_surface(key);
				continue;
			}
			let mut gone: Vec<(SurfaceId, Vec<String>)> = Vec::new();
			while self.tsp.surfaces.weight() > budget {
				let evicted = self
					.tsp
					.surfaces
					.list
					.iter_mut()
					.find_map(|s| Some((s.key, s.doc.evict_settled()?)));
				let Some((key, id)) = evicted else {
					break;
				};
				match gone.iter_mut().find(|(k, _)| *k == key) {
					Some((_, ids)) => ids.push(id.to_string()),
					None => gone.push((key, vec![id.to_string()])),
				}
			}
			if gone.is_empty() {
				return;
			}
			for (key, ids) in gone {
				if let Some(surface) = self.tsp.surfaces.get(key).filter(|s| s.listens()) {
					let gone = json!({"ev": "gone", "sf": surface.id, "ids": ids});
					self.surface_reply("e", &gone);
				}
				self.surface_changed(key);
			}
		}
	}

	/// Queues an answer to the program (`r` or `e`) with the other replies,
	/// or apart from them ([`Screen::set_surface_answers_apart`]).
	fn surface_reply(&mut self, verb: &str, value: &Value) {
		let answers = self.tsp.answers.as_mut().unwrap_or(&mut self.replies);
		answers.extend_from_slice(&wire::encode(verb, value));
	}

	/// Queues an `error` event, unless the program gets no answers
	/// (`Program::answers`): what a program on its way out still wrote (a late
	/// frame, the close of a surface a shell prompt already closed) gets no
	/// answer, which would reach the shell as typed text.
	fn surface_error(&mut self, sf: Option<&str>, seq: Option<u64>, msg: String) {
		if !self.tsp.surfaces.program.answers() {
			return;
		}
		let mut event = Map::new();
		event.insert("ev".into(), "error".into());
		if let Some(sf) = sf {
			event.insert("sf".into(), sf.into());
		}
		if let Some(seq) = seq {
			event.insert("s".into(), seq.into());
		}
		event.insert("msg".into(), msg.into());
		self.surface_reply("e", &Value::Object(event));
	}

	/// Tells the embedder `key` changed, once per run of changes.
	pub(super) fn surface_changed(&mut self, key: SurfaceId) {
		if self.events.last() != Some(&Event::SurfaceChanged(key)) {
			self.events.push(Event::SurfaceChanged(key));
		}
	}

	/// [`Screen::surface_changed`] for every open surface.
	fn open_surfaces_changed(&mut self) {
		let open: Vec<SurfaceId> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.is_open())
			.map(Surface::key)
			.collect();
		for key in open {
			self.surface_changed(key);
		}
	}

	/// Every surface as TSP messages that rebuild it through the parser: a
	/// synthetic `o` binding its anchor row (`key=`, and `hibernated=1` for
	/// a hibernated one), its stylesheets (`s`), one `f` adding the document
	/// with its settle hints, focus and suspension, and `x` for closed ones.
	/// Closed surfaces come first, then hibernated ones (which replay open,
	/// so an `o` after them would close them), so the open ones end up open.
	/// Clocked ages are advanced to the current clock (a stopped `elapsed`
	/// keeps the age it was sent, as it no longer counts). A listening
	/// program's `hello` goes first, so the restored screen knows its name
	/// and features ([`Surfaces::app`], [`Surfaces::features`]; the restore
	/// drops the reply).
	pub(super) fn surfaces_snapshot(&self, snapshot: Snapshot) -> Vec<u8> {
		let mut out = Vec::new();
		let said = self.tsp.surfaces.program.hello();
		let app = said.and_then(|said| said.app.as_deref());
		let features = said.map_or_default(|said| said.features).names();
		if matches!(snapshot, Snapshot::Live)
			&& self.tsp.surfaces.listening()
			&& (app.is_some() || !features.is_empty())
		{
			let mut hello = json!({"q": "hello", "v": [VERSION]});
			if let Some(app) = app {
				hello["app"] = json!(app);
			}
			if !features.is_empty() {
				hello["features"] = json!(features);
			}
			out.extend_from_slice(&wire::encode("q", &hello));
		}
		let order = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.closed)
			.chain(self.tsp.surfaces.list.iter().filter(|s| s.hibernated))
			.chain(
				self
					.tsp
					.surfaces
					.list
					.iter()
					.filter(|s| s.is_open() && s.buffer == Buffer::Main),
			)
			.chain(
				self
					.tsp
					.surfaces
					.list
					.iter()
					.filter(|s| s.is_open() && s.buffer == Buffer::Alt),
			);
		out.extend(self.surface_messages(order, snapshot));
		out
	}

	/// The main screen's inline and flow surfaces and lens blocks as
	/// [`Screen::seed_surfaces`] replays them (the next surface handle, then
	/// the TSP messages), every one closed and kept (a block still running
	/// is restored done): a screen whose program is gone (a pane restored after
	/// its daemon crashed) shows their last documents read-only in its
	/// scrollback, where their anchor rows went.
	#[must_use]
	pub fn history_surfaces(&self) -> (u32, Vec<u8>) {
		let order = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode != SurfaceMode::Screen && s.buffer == Buffer::Main);
		(self.tsp.surfaces.next, self.surface_messages(order, Snapshot::History))
	}

	/// Replays [`Screen::history_surfaces`] into this screen before the
	/// scrollback holding their anchor rows arrives
	/// ([`Screen::restore_history`]), which binds them there. They belong to
	/// no program here: the shell's prompts keep them (unlike the surfaces
	/// of a program that just exited), and snapshots carry that along.
	pub fn seed_surfaces(&mut self, next: u32, bytes: &[u8]) {
		self.touch();
		let before: Vec<SurfaceId> = self.tsp.surfaces.list.iter().map(Surface::key).collect();
		self.restore_surfaces(next, bytes, false);
		for surface in &mut self.tsp.surfaces.list {
			surface.seeded |= !before.contains(&surface.key);
		}
	}

	/// `order`'s surfaces as TSP messages ([`Screen::surfaces_snapshot`]);
	/// with `close`, each closes (kept on screen) after its document. Lens
	/// blocks are `o` with `mode:"block"` and their document, never closed
	/// by message (they are closed from the start).
	fn surface_messages<'a>(
		&self,
		order: impl Iterator<Item = &'a Surface>,
		snapshot: Snapshot,
	) -> Vec<u8> {
		let mut out = Vec::new();
		for (n, surface) in order.enumerate() {
			let frozen = matches!(snapshot, Snapshot::Frozen(_));
			if frozen && surface.mode == SurfaceMode::Screen {
				continue;
			}
			let close =
				matches!(snapshot, Snapshot::History) || (frozen && surface.mode == SurfaceMode::Flow);
			let mut open = Map::new();
			open.insert("id".into(), surface.id.clone().into());
			let mode = match surface.mode {
				SurfaceMode::Inline => "inline",
				SurfaceMode::Screen => "screen",
				SurfaceMode::Flow => "flow",
				SurfaceMode::Block => "block",
			};
			open.insert("mode".into(), mode.into());
			if surface.quiet {
				open.insert("listen".into(), false.into());
			}
			if surface.closable {
				open.insert("closable".into(), true.into());
			}
			if surface.chat {
				open.insert("chat".into(), true.into());
			}
			if surface.stands_in {
				open.insert("inline".into(), true.into());
			}
			if let Some(title) = &surface.title {
				open.insert("title".into(), title.clone().into());
			}
			if let Some(role) = &surface.role {
				open.insert("role".into(), role.clone().into());
			}
			if surface.font != SurfaceFont::Mono {
				open.insert("font".into(), surface.font.name().into());
			}
			let buf = if surface.buffer == Buffer::Alt {
				"a"
			} else {
				"m"
			};
			let seeded = if surface.seeded { ";seeded=1" } else { "" };
			let detached = matches!(snapshot, Snapshot::Frozen(Some(key)) if key == surface.key);
			let session = frozen && surface.mode == SurfaceMode::Inline && surface.is_open();
			let hibernated = if (surface.hibernated || session) && !close {
				";hibernated=1"
			} else {
				""
			};
			let span = if surface.mode == SurfaceMode::Block && surface.covered_rows > 1 {
				format!(";span={}", surface.covered_rows)
			} else {
				String::new()
			};
			let params = format!("key={};buf={buf}{seeded}{hibernated}{span}", surface.key.get());
			out.extend_from_slice(&wire::encode_with("o", &params, &Value::Object(open)));
			if detached {
				continue;
			}
			for (i, sheet) in surface.sheets.iter().enumerate() {
				let body = json!({"sf": surface.id, "name": sheet.name, "css": sheet.css});
				chunked(&mut out, "s", &format!("c=css{n}-{i}"), body.to_string().as_bytes());
			}
			// The frame's JSON is written as it goes, each region's blocks
			// copied from the surface's memo when unchanged since the last
			// snapshot (`Document::write_wire`).
			let doc = &surface.doc;
			let root = doc.root();
			let (sf, root_id) = (json!(surface.id), json!(root.id()));
			let mut frame = format!("{{\"sf\":{sf},\"s\":{},\"ops\":[", surface.seq).into_bytes();
			if !root.props().is_empty() {
				push_op(&mut frame, &json!(["set", root_id, root.props()]));
			}
			let mut memo = surface.wire.0.lock();
			for child in doc.children(root) {
				next_op(&mut frame);
				let head = format!("[\"add\",{},{root_id},null,", json!(child.id()));
				frame.extend_from_slice(head.as_bytes());
				doc.write_wire(child, self.tsp.surfaces.clock, &mut memo, &mut frame);
				frame.push(b']');
			}
			memo.finish();
			drop(memo);
			if frozen && surface.mode == SurfaceMode::Block && super::lens::block_running(doc) {
				push_op(&mut frame, &json!(["set", "b", {"state": "done", "age": null}]));
			}
			for id in doc.settled_ids() {
				push_op(&mut frame, &json!(["settle", &*id]));
			}
			if let Some(focus) = doc.focus() {
				push_op(&mut frame, &json!(["focus", focus]));
			}
			if doc.suspended() {
				push_op(&mut frame, &json!(["suspend"]));
			}
			frame.extend_from_slice(b"]}");
			chunked(&mut out, "f", &format!("c=snap{n}"), &frame);
			if (surface.closed || close) && surface.mode != SurfaceMode::Block {
				out.extend_from_slice(&wire::encode("x", &json!({"id": surface.id, "keep": true})));
			}
		}
		out
	}

	/// Replays [`Screen::surfaces_snapshot`] bytes into a freshly restored
	/// screen. Anchored surfaces whose anchor isn't in the grid wait for the
	/// scrollback ([`Screen::restore_history`]). With `resume`, a lens block
	/// that was still running captures again; without, it is done.
	pub(super) fn restore_surfaces(&mut self, next: u32, bytes: &[u8], resume: bool) {
		self.tsp.surfaces.alt = self.alt_screen();
		// Snapshots carry documents, not blobs: the replayed frames look
		// their images' blobs up in the blob cache (`Self::seek_blobs`).
		self.tsp.surfaces_restoring = true;
		self.feed(bytes);
		self.tsp.surfaces_restoring = false;
		let hibernating = std::mem::take(&mut self.tsp.surfaces.hibernating);
		for key in &hibernating {
			if let Some(surface) = self.tsp.surfaces.get_mut(*key).filter(|s| s.is_open()) {
				surface.doc.hibernate();
				surface.hibernated = true;
				surface.quiet = true;
			}
		}
		if !hibernating.is_empty() && !self.tsp.surfaces.listening() {
			self.tsp.surfaces.forget_program();
		}
		for surface in &mut self.tsp.surfaces.list {
			surface.doc.mark_restored();
		}
		self.tsp.surfaces.next = self.tsp.surfaces.next.max(next);
		self.replies.clear();
		if let Some(answers) = &mut self.tsp.answers {
			answers.clear();
		}
		self.tsp.input.clear();
		let grid = self.scroll.main_stash.as_ref().unwrap_or(&self.grid);
		let in_grid: Vec<SurfaceId> = grid.iter().filter_map(|line| line.surface).collect();
		self.tsp.surfaces.awaiting = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode != SurfaceMode::Screen && !in_grid.contains(&s.key))
			.map(Surface::key)
			.collect();
		let surfaces = &self.tsp.surfaces;
		for line in self
			.grid
			.iter_mut()
			.chain(self.scroll.main_stash.iter_mut().flatten())
		{
			if line.surface.is_some_and(|key| surfaces.get(key).is_none()) {
				line.surface = None;
			}
		}
		self.lens_restored(resume);
	}

	/// Absolute line number of `key`'s anchor row in the main grid or
	/// scrollback, if still anchored.
	pub(super) fn surface_anchor_abs(&self, key: SurfaceId) -> Option<u64> {
		let grid = self.scroll.main_stash.as_ref().unwrap_or(&self.grid);
		if let Some(row) = grid.iter().position(|line| line.surface == Some(key)) {
			return Some(self.scroll.pushed + row as u64);
		}
		self
			.tsp
			.anchors
			.iter()
			.rfind(|(_, k)| *k == key)
			.map(|&(abs, _)| abs)
	}

	/// Ascending non-overlapping `[start, end)` absolute line intervals of
	/// trailing grid/scrollback rows hidden behind multi-row lens blocks.
	pub(super) fn covered_block_ranges(&self) -> Vec<(u64, u64)> {
		if !self
			.tsp
			.surfaces
			.list
			.iter()
			.any(|s| s.mode == SurfaceMode::Block && s.covered_rows > 1)
		{
			return Vec::new();
		}
		let mut blocks: Vec<(u64, usize)> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode == SurfaceMode::Block)
			.filter_map(|s| {
				self
					.surface_anchor_abs(s.key)
					.map(|anchor| (anchor, s.covered_rows))
			})
			.collect();
		blocks.sort_unstable_by_key(|&(anchor, _)| anchor);
		let mut ranges = Vec::new();
		for (i, &(anchor, covered)) in blocks.iter().enumerate() {
			if covered <= 1 {
				continue;
			}
			let start = anchor.saturating_add(1);
			let mut end = anchor.saturating_add(covered as u64);
			if let Some(&(next_anchor, _)) = blocks.get(i + 1) {
				end = end.min(next_anchor);
			}
			if end > start {
				ranges.push((start, end));
			}
		}
		ranges
	}

	/// Ascending non-overlapping `[start, end)` range-row intervals of
	/// trailing rows hidden behind multi-row lens blocks on the main buffer.
	pub(super) fn covered_range_rows(&self) -> Vec<(i64, i64)> {
		if self.alt_screen() {
			return Vec::new();
		}
		let pushed = self.scroll.pushed;
		self
			.covered_block_ranges()
			.into_iter()
			.filter_map(|(start, end)| {
				let s = start.wrapping_sub(pushed).cast_signed();
				let e = end.wrapping_sub(pushed).cast_signed();
				(e > s).then_some((s, e))
			})
			.collect()
	}

	/// Shrinks any multi-row lens block anchored before grid row `from` so an
	/// erase starting at `from` does not leave erased rows hidden under it.
	pub(super) fn clip_covered_blocks_at(&mut self, from: usize) {
		if self.alt_screen()
			|| !self
				.tsp
				.surfaces
				.list
				.iter()
				.any(|s| s.mode == SurfaceMode::Block && s.covered_rows > 1)
		{
			return;
		}
		let limit = self.scroll.pushed + from as u64;
		let updates: Vec<(SurfaceId, usize)> = self
			.tsp
			.surfaces
			.list
			.iter()
			.filter(|s| s.mode == SurfaceMode::Block && s.covered_rows > 1)
			.filter_map(|s| {
				let anchor = self.surface_anchor_abs(s.key)?;
				let end = anchor.saturating_add(s.covered_rows as u64);
				(anchor < limit && end > limit)
					.then(|| (s.key, usize::try_from(limit - anchor).unwrap_or(1).max(1)))
			})
			.collect();
		for (key, rows) in updates {
			if let Some(surface) = self.tsp.surfaces.get_mut(key) {
				surface.covered_rows = rows;
			}
		}
	}
}

/// Whether `line` holds nothing: no text, anchor or prompt bar.
pub(super) fn holds_nothing(line: &Line) -> bool {
	line.surface.is_none() && has_no_text_or_bar(line)
}

/// `ConPTY` can repaint a row without removing its surface anchor.
fn has_no_text_or_bar(line: &Line) -> bool {
	line.bar.is_none() && line.cells().iter().all(|c| c.is_blank())
}

/// What [`Screen::anchor_inline`] replaced, so a lens block that aborts or
/// unwraps can give the grid back exactly as it was.
pub(super) struct Anchored {
	/// The grid row the anchor was written to.
	pub(super) row:           usize,
	/// The line the anchor replaced.
	pub(super) replaced:      Line,
	/// The wrap flag of the row above the anchor, which anchoring cleared.
	pub(super) above_wrapped: Option<bool>,
	/// The cursor (row, column, wrap pending) before anchoring.
	pub(super) cursor:        (usize, usize, bool),
	/// Whether a blank opening row still accounts for one extra cursor
	/// row. Scrolling at the margin or spilling during resize consumes it.
	pub(super) can_reclaim:   bool,
	/// Lines pushed into the scrollback ending a partial row first.
	pub(super) before:        u64,
	/// Lines pushed into the scrollback moving below the anchor.
	pub(super) after:         u64,
	/// `pushed` once anchored: the grid only still matches while it holds.
	pub(super) pushed:        u64,
	/// The grid's (columns, rows) once anchored.
	pub(super) size:          (usize, usize),
}

type CachedBlob = (String, Arc<[u8]>);

enum BlobPurpose {
	Referenced,
	Query { have: Vec<String>, loaded: bool },
}

struct BlobLookup {
	purpose: BlobPurpose,
	ids:     vec::IntoIter<String>,
}

impl BlobLookup {
	fn referenced(ids: Vec<String>) -> Self {
		Self { purpose: BlobPurpose::Referenced, ids: ids.into_iter() }
	}
}

/// One cache read and the remaining references or query it belongs to.
#[cfg(native)]
pub(crate) struct BlobRead {
	dir:    PathBuf,
	id:     String,
	lookup: BlobLookup,
}

/// A cache read result ready to deliver under the screen lock.
#[cfg(native)]
pub(crate) struct ReadBlob {
	id:     String,
	cached: Option<CachedBlob>,
	lookup: BlobLookup,
}

/// Surface work that must not keep the screen locked.
#[cfg(native)]
pub(crate) enum DeferredSurface {
	/// Decode and pre-build a large TSP frame.
	Frame(Message),
	/// Read and validate a cached blob.
	Blob(BlobRead),
	/// Have a command lens read a long output.
	Lens(LensRead),
}

#[cfg(native)]
impl DeferredSurface {
	/// Completes the deferred operation without accessing the screen.
	pub(crate) fn prepare(self) -> PreparedSurface {
		match self {
			Self::Frame(frame) => PreparedSurface::Frame(PreparedSurfaceFrame::prepare(frame)),
			Self::Blob(BlobRead { dir, id, lookup }) => {
				let cached = blob_cache::load(&dir, &id);
				PreparedSurface::Blob(ReadBlob { id, cached, lookup })
			},
			Self::Lens(read) => PreparedSurface::Lens(read.prepare()),
		}
	}
}

/// A deferred operation ready to apply to the screen.
#[cfg(native)]
pub(crate) enum PreparedSurface {
	/// Decoded frame with pre-built subtrees.
	Frame(PreparedSurfaceFrame),
	/// Cache hit or miss.
	Blob(ReadBlob),
	/// Capture whose lens read its output.
	Lens(LensRead),
}

/// Minimum JSON body size (bytes) of a TSP `f` message that the background
/// parser defers for off-lock JSON decode and subtree pre-building.
#[cfg(native)]
const DEFER_FRAME_BYTES: usize = 4096;

/// A TSP `f` (frame) message parsed from JSON and pre-built off-lock.
#[cfg(any(native, test))]
pub(crate) enum PreparedSurfaceFrame {
	/// JSON decoding failed (`malformed f body: …`).
	Malformed { bytes: usize, error: String },
	/// Missing string `sf` field (`frame without sf`).
	NoSf,
	/// Valid header; `ops` is `None` when the `ops` field was not an array.
	Frame { sf: String, seq: u64, ops: Option<Vec<PreparedOp>> },
}

#[cfg(any(native, test))]
impl PreparedSurfaceFrame {
	/// Parses JSON and pre-builds `add` subtrees without touching `Screen`.
	pub(crate) fn prepare(message: Message) -> Self {
		let _span = tracing::trace_span!("surface_prepare", bytes = message.body.len()).entered();
		let body: Value = match serde_json::from_slice(&message.body) {
			Ok(body) => body,
			Err(error) => {
				return Self::Malformed { bytes: message.body.len(), error: error.to_string() };
			},
		};
		drop(message);
		let Value::Object(mut obj) = body else {
			return Self::NoSf;
		};
		let Some(Value::String(sf)) = obj.remove("sf") else {
			return Self::NoSf;
		};
		let seq = obj.get("s").and_then(Value::as_u64).unwrap_or(0);
		let ops = match obj.remove("ops") {
			Some(Value::Array(ops)) => Some(Document::prepare_ops(ops)),
			_ => None,
		};
		Self::Frame { sf, seq, ops }
	}
}

/// Drops unused pre-built ops off the screen lock when their target surface
/// vanished before apply.
#[cfg(any(native, test))]
fn discard_prepared_ops(ops: Vec<PreparedOp>) {
	#[cfg(native)]
	if !ops.is_empty() {
		stencil_thread::pool(stencil_thread::Qos::Background).spawn(move || drop(ops));
		return;
	}
	drop(ops);
}

/// Queues an `ack` of frame `seq` of `s` in `acks`
/// ([`Screen::surface_rendered`]).
fn queue_ack(acks: &mut Vec<(SurfaceId, u64)>, s: &Surface, seq: u64) {
	let seq = seq.min(s.seq);
	if !s.listens() || seq <= s.acked {
		return;
	}
	match acks.iter_mut().find(|(key, _)| *key == s.key) {
		Some(entry) => entry.1 = entry.1.max(seq),
		None => acks.push((s.key, seq)),
	}
}

/// Collects blobs and media node ids from a wire subtree (used when loading
/// or splicing frozen/paged transcript chunks outside `apply_frame`).
fn collect_wire_named(node: &Value, out: &mut FrameNamed) {
	let kind = node.get("k").and_then(Value::as_str).and_then(Kind::parse);
	if let Some(kind) = kind
		&& let Some(props) = node.get("p").and_then(Value::as_object)
	{
		out.blobs
			.extend(drawn_blobs(kind, props).map(str::to_owned));
	}
	if kind == Some(Kind::Media)
		&& let Some(id) = node.get("id").and_then(Value::as_str)
	{
		out.media.push(Arc::from(id));
	}
	for child in node
		.get("c")
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
	{
		collect_wire_named(child, out);
	}
}

/// The `media` nodes among `ids` in `surface` (handle `key`) that name a
/// file, as [`Event::MediaNamed`] reports them.
fn named_media(surface: &Surface, key: SurfaceId, ids: &[Arc<str>]) -> Vec<NamedMedia> {
	ids.iter()
		.filter_map(|id| {
			let node = surface
				.doc
				.get(id)
				.filter(|n| matches!(n.kind(), Kind::Media))?;
			let text = |prop| node.prop(prop).and_then(Value::as_str);
			Some(NamedMedia {
				surface: key,
				node:    id.to_string(),
				path:    text("path").filter(|p| !p.is_empty())?.to_owned(),
				rev:     text("rev").map(str::to_owned),
			})
		})
		.collect()
}

/// Starts the next op of the snapshot frame `frame` (`…"ops":[…` so far).
fn next_op(frame: &mut Vec<u8>) {
	if frame.last() != Some(&b'[') {
		frame.push(b',');
	}
}

/// Appends `op` to the snapshot frame `frame` (`…"ops":[…` so far).
fn push_op(frame: &mut Vec<u8>, op: &Value) {
	next_op(frame);
	frame.extend_from_slice(op.to_string().as_bytes());
}

/// Appends `body` as `verb` messages of about [`SNAPSHOT_CHUNK`] bytes
/// each, chunked with `c=` (`chunk`) when it doesn't fit one, cut only where
/// the parser reads every piece back whole ([`wire::tsp_chunks`]).
fn chunked(out: &mut Vec<u8>, verb: &str, chunk: &str, body: &[u8]) {
	wire::chunked(out, verb, chunk, body, SNAPSHOT_CHUNK);
}
