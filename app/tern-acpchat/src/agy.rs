//! Antigravity's ACP adapter only reports the launch. Observe the child in its
//! local store, requiring both a parent-owned row and the exact launch message.

use std::{
	fs::File,
	io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
	path::{Component, Path, PathBuf},
	time::Duration,
};

use flume::{Receiver, Sender};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use stencil_acp::{acp, registry};
use stencil_encoding::hex;
use stencil_hash::HashMap;
use stencil_thread::{Builder, Qos, Wake};

use crate::{config::select_of, model::ToolStatus};

pub mod history;
pub(crate) mod quota;
mod steps;
use steps::Progress;
pub use steps::Step;

/// How many bytes of text go into a prompt that passes earlier messages along.
/// Antigravity (1.5.32 to 1.6.4) cuts one after 190 KB, and what the user just
/// wrote stands at its end.
pub const REWOUND_PROMPT: usize = 128 * 1024;

const POLL: Duration = Duration::from_millis(500);
const DISCOVERY: u8 = 30;
const SETTLE: u8 = 10;

/// The CLI's saved selection can be an ACP id or a display name, including
/// a thinking level. Absence or a malformed file leaves the agent in charge.
pub(crate) fn default_model(home: &Path) -> Option<String> {
	#[derive(Deserialize)]
	struct Settings {
		model: String,
	}
	let bytes = std::fs::read(home.join(".gemini/antigravity-cli/settings.json")).ok()?;
	let settings: Settings = serde_json::from_slice(&bytes).ok()?;
	let model = settings.model.trim();
	(!model.is_empty()).then(|| model.to_owned())
}

/// `agy` can reopen a chat on its defaults. Remember only its model and
/// thinking level, never an approval mode or other agent configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Selection {
	pub(crate) model:  acp::SessionConfigValueId,
	pub(crate) effort: Option<acp::SessionConfigValueId>,
}

impl Selection {
	pub(crate) fn current(config: &[acp::SessionConfigOption]) -> Option<Self> {
		use acp::SessionConfigOptionCategory::{Model, ThoughtLevel};
		let value = |category| select_of(config, &category).map(|(_, s)| s.current_value.clone());
		Some(Self { model: value(Model)?, effort: value(ThoughtLevel) })
	}

	/// Encode the opaque session id so it stays one file even on Windows.
	fn path(state: &Path, id: &acp::SessionId) -> PathBuf {
		let name = hex::encode(id.0.as_bytes());
		state.join("agy").join(format!("{name}.json"))
	}

	pub(crate) fn load(state: &Path, id: &acp::SessionId) -> Option<Self> {
		let bytes = std::fs::read(Self::path(state, id)).ok()?;
		serde_json::from_slice(&bytes).ok()
	}

	pub(crate) fn save(&self, state: &Path, id: &acp::SessionId) {
		let path = Self::path(state, id);
		let bytes = serde_json::to_vec(self).expect("model and effort ids are strings");
		if let Err(error) = registry::write_atomic(&path, &bytes) {
			tracing::warn!(%error, "cannot save the Antigravity chat's model and thinking level");
		}
	}

	pub(crate) fn remove(state: &Path, id: &acp::SessionId) {
		if let Err(error) = std::fs::remove_file(Self::path(state, id))
			&& error.kind() != io::ErrorKind::NotFound
		{
			tracing::warn!(%error, "cannot remove the Antigravity chat's saved model");
		}
	}
}

/// One batch of new records and the child's current state (`Pending` if
/// unavailable).
pub struct Update {
	/// The original `invoke_subagent` tool call.
	pub call:    String,
	/// Verified child conversation id, empty if discovery failed.
	pub session: String,
	/// Child state, independent of the launcher's status.
	pub status:  ToolStatus,
	/// Complete records appended since the previous update.
	pub steps:   Vec<Step>,
}

/// A read-only tailer scoped to one Antigravity parent session.
pub struct Observer {
	requests: Sender<String>,
	updates:  Receiver<Update>,
}

impl Observer {
	/// Start on demand, after the first launch in a local session.
	pub(crate) fn start(parent: &str, wake: Wake) -> Option<Self> {
		if !uuid(parent) {
			return None;
		}
		let home = std::env::home_dir()?;
		if !home.is_absolute() {
			return None;
		}
		let root = home.join(".gemini/antigravity-cli");
		let parent = parent.to_owned();
		let (requests, rx) = flume::unbounded();
		let (tx, updates) = flume::bounded(8);
		Builder::new("acp-agy", Qos::Utility)
			.spawn(move || {
				let mut store = Store::default();
				loop {
					let request = if store.calls.values().any(|watch| watch.remaining > 0) {
						rx.recv_timeout(POLL)
					} else {
						rx.recv().map_err(|_| flume::RecvTimeoutError::Disconnected)
					};
					match request {
						Ok(call) => {
							store.track(call);
							for call in rx.try_iter() {
								store.track(call);
							}
						},
						Err(flume::RecvTimeoutError::Disconnected) => break,
						Err(flume::RecvTimeoutError::Timeout) => {},
					}
					if store
						.poll(&root, &parent, |update| {
							tx.send(update).ok()?;
							wake.wake();
							Some(())
						})
						.is_none()
					{
						break;
					}
				}
			})
			.ok()?;
		Some(Self { requests, updates })
	}

	/// Begin or resume tracking a launch, even when its first turn has ended.
	pub(crate) fn track(&self, call: String) {
		let _ = self.requests.send(call);
	}

	/// Drain the batches ready for this frame without waiting on the worker.
	pub(crate) fn updates(&self) -> impl Iterator<Item = Update> + '_ {
		self.updates.try_iter()
	}
}

#[derive(Default)]
struct Store {
	calls:    HashMap<String, Watch>,
	/// Include launches found while looking for a different call, not message
	/// contents.
	launches: HashMap<String, String>,
}

#[derive(Default)]
struct Watch {
	session:   String,
	offset:    u64,
	progress:  Progress,
	reported:  Option<ToolStatus>,
	remaining: u8,
	misses:    u8,
}

impl Store {
	fn track(&mut self, call: String) {
		self.calls.entry(call).or_default().remaining = DISCOVERY;
	}

	fn poll(
		&mut self,
		root: &Path,
		parent: &str,
		mut emit: impl FnMut(Update) -> Option<()>,
	) -> Option<()> {
		let children = children(root, parent).unwrap_or_default();
		let mut missing = self
			.calls
			.values()
			.filter(|w| w.remaining > 0 && w.session.is_empty())
			.count();
		for session in children.keys() {
			if missing == 0 {
				break;
			}
			if !self.launches.contains_key(session) {
				let Some(call) = launch(root, parent, session) else {
					continue;
				};
				self.launches.insert(session.clone(), call);
			}
			if let Some(watch) = self.calls.get_mut(&self.launches[session])
				&& watch.remaining > 0
				&& watch.session.is_empty()
			{
				watch.session.clone_from(session);
				missing -= 1;
			}
		}
		for (call, watch) in &mut self.calls {
			if watch.remaining == 0 {
				continue;
			}
			watch.remaining -= 1;
			let mut steps = Vec::new();
			let status = if let Some(&state) = children.get(&watch.session)
				&& let Ok(more) = tail(root, &watch.session, &mut watch.offset, &mut steps)
			{
				watch.misses = 0;
				for step in &mut steps {
					watch.progress.see(step);
					if let Step::Generic { pictures, .. } = step {
						*pictures = std::mem::take(pictures)
							.iter()
							.filter_map(|logged| picture(root, &watch.session, logged))
							.collect();
					}
				}
				link_deliveries(root, parent, &watch.session, &mut steps);
				// Idle or killed only says that the child stopped; its log, once
				// read to the end, says whether it finished first. Settling on a
				// partly read log would end its still running tools.
				let state = match state {
					ToolStatus::Done | ToolStatus::Cancelled if more => ToolStatus::Running,
					ToolStatus::Done | ToolStatus::Cancelled if watch.progress == Progress::Finished => {
						ToolStatus::Done
					},
					ToolStatus::Done | ToolStatus::Cancelled => ToolStatus::Cancelled,
					state => state,
				};
				if more || state == ToolStatus::Running {
					watch.remaining = DISCOVERY;
				} else if watch.reported != Some(state) || !steps.is_empty() {
					watch.remaining = SETTLE;
				}
				state
			} else {
				// Allow the summary and log to arrive in either order. Clear a
				// stale running indication well before giving up discovery.
				watch.misses = watch.misses.saturating_add(1);
				if watch.remaining > 0
					&& (watch.reported.is_none() || watch.misses < 3)
					&& steps.is_empty()
				{
					continue;
				}
				ToolStatus::Pending
			};
			if watch.reported != Some(status) || !steps.is_empty() {
				watch.reported = Some(status);
				emit(Update { call: call.clone(), session: watch.session.clone(), status, steps })?;
			}
		}
		Some(())
	}
}

/// The conversation of the subagent that made call `call`: agy sends a
/// subagent's calls that need approval on its parent's session, as
/// `<conversation id>:<call id>`.
pub fn caller(call: &str) -> Option<&str> {
	let (child, _) = call.split_once(':')?;
	uuid(child).then_some(child)
}

fn uuid(id: &str) -> bool {
	id.len() == 36
		&& id.bytes().enumerate().all(|(i, b)| match i {
			8 | 13 | 18 | 23 => b == b'-',
			_ => b.is_ascii_hexdigit(),
		})
}

// Only descend through real directories, including the agent's own store.
fn directory(mut path: PathBuf, parts: &[&str]) -> io::Result<PathBuf> {
	for part in parts {
		path.push(part);
		if !path.symlink_metadata()?.is_dir() {
			return Err(io::ErrorKind::NotADirectory.into());
		}
	}
	Ok(path)
}

/// agy's copy of a picture `session` looked at, `logged` in the child's own
/// folder (agy has moved them within it before). A log can't name any other
/// file, not even the one the child read, by now often changed or gone.
fn picture(root: &Path, session: &str, logged: &Path) -> Option<PathBuf> {
	let mut parts = logged.components();
	parts.find(|part| part.as_os_str() == session)?;
	let parts = parts
		.map(|part| match part {
			Component::Normal(part) => part.to_str(),
			_ => None,
		})
		.collect::<Option<Vec<_>>>()?;
	let (name, dirs) = parts.split_last()?;
	let own = directory(root.to_owned(), &["brain", session]).ok()?;
	let path = directory(own, dirs).ok()?.join(name);
	path.symlink_metadata().ok()?.is_file().then_some(path)
}

fn children(root: &Path, parent: &str) -> Option<HashMap<String, ToolStatus>> {
	if !root.parent()?.symlink_metadata().ok()?.is_dir() || !root.symlink_metadata().ok()?.is_dir() {
		return None;
	}
	let db = root.join("conversation_summaries.db");
	if !db.symlink_metadata().ok()?.is_file() {
		return None;
	}
	let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
	conn.busy_timeout(Duration::from_millis(50)).ok()?;
	let mut stmt = conn
		.prepare(
			"SELECT * FROM conversation_summaries WHERE parent_conversation_id COLLATE BINARY = ?1",
		)
		.ok()?;
	let active = stmt.column_index("not_fully_idle").ok();
	let killed = stmt.column_index("killed").ok();
	let mut rows = stmt.query([parent]).ok()?;
	let mut children = HashMap::default();
	while let Some(row) = rows.next().ok()? {
		let Ok(session) = row.get::<_, String>("conversation_id") else {
			continue;
		};
		if !uuid(&session) || session == parent {
			continue;
		}
		let flag =
			|index: Option<usize>| index.is_some_and(|i| row.get::<_, bool>(i).unwrap_or(false));
		let status = match row.get::<_, String>("status").as_deref() {
			_ if flag(killed) => ToolStatus::Cancelled,
			Ok("CASCADE_RUN_STATUS_RUNNING") => ToolStatus::Running,
			Ok("CASCADE_RUN_STATUS_IDLE") if flag(active) => ToolStatus::Running,
			Ok("CASCADE_RUN_STATUS_IDLE") => ToolStatus::Done,
			Ok("CASCADE_RUN_STATUS_ERROR") => ToolStatus::Error,
			_ => continue,
		};
		children.insert(session, status);
	}
	Some(children)
}

#[derive(Deserialize)]
struct MessageSource {
	tool: MessageTool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageTool {
	conversation_id: String,
	tool_call:       MessageCall,
}

#[derive(Deserialize)]
struct MessageCall {
	name: String,
	id:   String,
}

fn messages<M: serde::de::DeserializeOwned>(
	root: &Path,
	session: &str,
) -> Option<impl Iterator<Item = M>> {
	let dir =
		directory(root.to_owned(), &["brain", session, ".system_generated", "messages"]).ok()?;
	Some(dir.read_dir().ok()?.flatten().filter_map(|entry| {
		let path = entry.path();
		if path.ends_with("read.json")
			|| path.extension().is_none_or(|ext| ext != "json")
			|| !entry.file_type().is_ok_and(|kind| kind.is_file())
		{
			return None;
		}
		let file = File::open(path).ok()?;
		serde_json::from_reader(BufReader::new(file.take(8 << 20))).ok()
	}))
}

fn launch(root: &Path, parent: &str, session: &str) -> Option<String> {
	#[derive(Deserialize)]
	#[serde(rename_all = "camelCase")]
	struct Launch {
		recipient:       String,
		source_metadata: MessageSource,
	}
	messages::<Launch>(root, session)?.find_map(|msg| {
		let tool = msg.source_metadata.tool;
		(msg.recipient == session
			&& tool.conversation_id == parent
			&& tool.tool_call.name == "invoke_subagent")
			.then_some(tool.tool_call.id)
	})
}

/// The log says where a message arrived; the receipt names the sending call.
/// Read receipts only when this batch contains a later message from the parent.
fn link_deliveries(root: &Path, parent: &str, session: &str, steps: &mut [Step]) {
	#[derive(Deserialize)]
	#[serde(rename_all = "camelCase")]
	struct Delivery {
		sender:          String,
		recipient:       String,
		#[serde(deserialize_with = "steps::timestamp")]
		timestamp:       u64,
		content:         String,
		source_metadata: MessageSource,
	}
	let mut receipts = None;
	for step in steps {
		let Some((second, text)) = step.parent_message(parent) else {
			continue;
		};
		let receipts = receipts.get_or_insert_with(|| {
			messages::<Delivery>(root, session)
				.into_iter()
				.flatten()
				.filter(|msg| {
					let tool = &msg.source_metadata.tool;
					msg.sender == parent
						&& msg.recipient == session
						&& tool.conversation_id == parent
						&& tool.tool_call.name == "send_message"
						&& !tool.tool_call.id.is_empty()
				})
				.collect::<Vec<_>>()
		});
		let mut matches = receipts
			.iter()
			.filter(|msg| msg.timestamp / 1000 == second && msg.content == text);
		// Ambiguous receipts (e.g. identical messages in the same second) do
		// not prove which call produced the delivery.
		if let Some(msg) = matches.next()
			&& matches.next().is_none()
			&& let Step::SystemMessage { call, .. } = step
		{
			*call = Some(msg.source_metadata.tool.tool_call.id.clone());
		}
	}
}

/// One bounded batch of the full log (`transcript.jsonl` beside it cuts long
/// arguments and results short). Keep the cursor before a partial final line
/// until agy appends its newline, including when a UTF-8 character is split
/// across writes. A line longer than a batch is skipped whole, so the steps
/// after it still arrive.
fn tail(root: &Path, session: &str, offset: &mut u64, steps: &mut Vec<Step>) -> io::Result<bool> {
	let path = directory(root.to_owned(), &["brain", session, ".system_generated", "logs"])?
		.join("transcript_full.jsonl");
	let meta = path.symlink_metadata()?;
	if !meta.is_file() || meta.len() < *offset || meta.len() == 0 {
		return Err(io::ErrorKind::InvalidData.into());
	}
	if meta.len() == *offset {
		return Ok(false);
	}
	let mut file = File::open(path)?;
	file.seek(SeekFrom::Start(*offset))?;
	let mut reader = BufReader::new(file);
	let mut line = Vec::new();
	let start = *offset;
	while steps.len() < 128 && *offset - start < 512 * 1024 {
		line.clear();
		let n = reader.by_ref().take(8 << 20).read_until(b'\n', &mut line)?;
		if n == 0 {
			return Ok(false);
		}
		if !line.ends_with(b"\n") {
			// A final line still being written keeps the cursor before it until
			// its newline arrives.
			let unfinished: io::Result<bool> = if *offset == start {
				Err(io::ErrorKind::UnexpectedEof.into())
			} else {
				Ok(true)
			};
			if n < 8 << 20 {
				return unfinished;
			}
			// Longer than a batch: skip it whole rather than wait on it forever.
			let mut skipped = n as u64;
			loop {
				line.clear();
				let m = reader.by_ref().take(8 << 20).read_until(b'\n', &mut line)?;
				if m == 0 {
					return unfinished;
				}
				skipped += m as u64;
				if line.ends_with(b"\n") {
					break;
				}
			}
			*offset += skipped;
			continue;
		}
		steps.push(serde_json::from_slice(&line)?);
		*offset += n as u64;
	}
	Ok(*offset < meta.len())
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::*;

	const PARENT: &str = "00000000-0000-0000-0000-000000000001";
	const CHILD: &str = "00000000-0000-0000-0000-000000000002";
	const OTHER: &str = "00000000-0000-0000-0000-000000000003";
	const LINE: &str = "{\"step_index\":1,\"created_at\":\"2026-01-02T03:04:05Z\",\"type\":\"\
	                    PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"report\"}\n";

	fn fixture(root: &Path) -> (Connection, PathBuf, PathBuf) {
		let db = Connection::open(root.join("conversation_summaries.db")).unwrap();
		db.execute_batch(
			"CREATE TABLE conversation_summaries(conversation_id TEXT, parent_conversation_id TEXT, \
			 status TEXT, not_fully_idle INTEGER, killed INTEGER)",
		)
		.unwrap();
		db.execute(
			"INSERT INTO conversation_summaries VALUES (?1, ?2, 'CASCADE_RUN_STATUS_RUNNING', 0, 0)",
			[CHILD, PARENT],
		)
		.unwrap();
		let dir = root.join("brain").join(CHILD).join(".system_generated");
		fs::create_dir_all(dir.join("messages")).unwrap();
		fs::create_dir_all(dir.join("logs")).unwrap();
		let log = dir.join("logs/transcript_full.jsonl");
		fs::write(&log, LINE).unwrap();
		let msg = dir.join("messages/launch.json");
		fs::write(
			&msg,
			serde_json::json!({"recipient": CHILD, "sourceMetadata": {"tool": {
				"conversationId": PARENT, "toolCall": {"name": "invoke_subagent", "id": "call"}
			}}})
			.to_string(),
		)
		.unwrap();
		(db, msg, log)
	}

	fn poll(store: &mut Store, root: &Path) -> Vec<Update> {
		let mut result = Vec::new();
		store
			.poll(root, PARENT, |u| {
				result.push(u);
				Some(())
			})
			.unwrap();
		result
	}

	#[test]
	fn requires_both_owners_and_the_exact_launch() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (db, msg, _) = fixture(root);
		let mut store = Store::default();
		store.track("call".into());
		db.execute("UPDATE conversation_summaries SET parent_conversation_id=?1", [OTHER])
			.unwrap();
		assert!(poll(&mut store, root).is_empty());
		db.execute("UPDATE conversation_summaries SET parent_conversation_id=?1", [PARENT])
			.unwrap();
		let launch = fs::read_to_string(&msg).unwrap();
		for wrong in [
			launch.replace(PARENT, OTHER),
			launch.replace(CHILD, OTHER),
			launch.replace("invoke_subagent", "send_message"),
		] {
			fs::write(&msg, wrong).unwrap();
			assert!(poll(&mut store, root).is_empty());
		}
		fs::write(msg.with_file_name("read.json"), &launch).unwrap();
		assert!(poll(&mut store, root).is_empty());
		fs::write(msg, launch.replace("call", "different")).unwrap();
		assert!(poll(&mut store, root).is_empty());
		store.track("different".into());
		let updates = poll(&mut store, root);
		assert_eq!(updates[0].session, CHILD);
		assert_eq!(updates[0].call, "different");
	}

	#[test]
	fn only_parent_deliveries_with_an_exact_receipt_identify_the_sending_call() {
		use std::io::Write as _;

		use serde_json::json;

		let tmp = tempfile::tempdir().unwrap();
		let (_db, launch, log) = fixture(tmp.path());
		let record = |index, sender, text| {
			json!({"type":"SYSTEM_MESSAGE", "step_index":index, "content":format!(
				"<SYSTEM_MESSAGE>\n[Message] timestamp=2026-01-02T03:04:05Z sender={sender} \
				 priority=LOW content={text}\n</SYSTEM_MESSAGE>"
			)})
		};
		let rows = [
			record(0, PARENT, "Check punctuation."),
			record(2, OTHER, "Check punctuation."),
			record(3, PARENT, "Check punctuation."),
			record(4, PARENT, "Check dates."),
			record(5, PARENT, "Check names."),
			record(6, PARENT, "Check colors."),
			record(7, PARENT, "Check numbers."),
			record(8, PARENT, "Check spelling."),
			record(9, PARENT, "Check dimensions."),
		];
		let mut log = File::create(log).unwrap();
		for row in rows {
			writeln!(log, "{row}").unwrap();
		}
		drop(log);
		for (id, sender, recipient, source, second, text) in [
			("send", PARENT, CHILD, PARENT, "05", "Check punctuation."),
			("wrong-sender", OTHER, CHILD, PARENT, "05", "Check dates."),
			("wrong-recipient", PARENT, OTHER, PARENT, "05", "Check names."),
			("wrong-source", PARENT, CHILD, OTHER, "05", "Check colors."),
			("wrong-time", PARENT, CHILD, PARENT, "06", "Check numbers."),
			("wrong-text", PARENT, CHILD, PARENT, "05", "Check spelling!"),
			("ambiguous-1", PARENT, CHILD, PARENT, "05", "Check dimensions."),
			("ambiguous-2", PARENT, CHILD, PARENT, "05", "Check dimensions."),
		] {
			let receipt = json!({"sender":sender, "recipient":recipient, "content":text,
				"timestamp":format!("2026-01-02T03:04:{second}.500Z"),
				"sourceMetadata":{"tool":{"conversationId":source,
					"toolCall":{"name":"send_message", "id":id}}}});
			fs::write(launch.with_file_name(format!("{id}.json")), receipt.to_string()).unwrap();
		}
		let mut store = Store::default();
		store.track("call".into());
		let updates = poll(&mut store, tmp.path());
		let delivered = updates[0]
			.steps
			.iter()
			.filter_map(|step| step.delivered(PARENT))
			.collect::<Vec<_>>();
		assert_eq!(delivered, [(3, "send", "Check punctuation.")]);
	}

	#[test]
	fn a_picture_comes_only_from_the_childs_own_folder() {
		use serde_json::{Value, json};

		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (_db, _, log) = fixture(root);
		let brain = root.join("brain");
		// Where agy keeps them, and where it did before 2026-12-19.
		let new = format!("{CHILD}/.tempmediaStorage/media_b3ce2c17.png");
		let old = format!("{CHILD}/.system_generated/logs/media/step_2_media_0.jpg");
		let other = old.replace(CHILD, OTHER);
		let video = new.replace("png", "mp4");
		let secret = "secret.png";
		for file in [new.as_str(), &old, &other, &video, secret] {
			let file = brain.join(file);
			fs::create_dir_all(file.parent().unwrap()).unwrap();
			fs::write(file, "x").unwrap();
		}
		let link = format!("{CHILD}/link");
		let out = format!("{CHILD}/out");
		#[cfg(unix)]
		for (target, link) in [(secret, link.as_str()), (OTHER, &out)] {
			std::os::unix::fs::symlink(brain.join(target), brain.join(link)).unwrap();
		}
		let media = |mime: &str, file: &str| json!([{"mime_type": mime, "uri": brain.join(file).display().to_string()}]);
		let cases = [
			(media("image/png", &new), Some(&new)),
			(
				json!([{"mime_type": "image/jpeg", "uri": format!("file://{}", brain.join(&old).display())}]),
				Some(&old),
			),
			(media("video/mp4", &video), None),
			// Another conversation's, though the child has one of that name.
			(media("image/jpeg", &other), None),
			(media("image/png", &link), None),
			(media("image/jpeg", &old.replace(CHILD, &out)), None),
			(media("image/png", &format!("{CHILD}/../{secret}")), None),
			(media("image/png", &format!("{CHILD}/gone.png")), None),
			// Whatever else is there doesn't cost the rest of the log.
			(Value::Null, None),
			(json!({"uri": 1}), None),
			(json!([{"mime_type": "image/png"}, new]), None),
		];
		let lines: Vec<_> = cases
			.iter()
			.enumerate()
			.map(|(step, (media, _))| {
				json!({"step_index": step, "type": "GENERIC", "status": "DONE",
					"content": "Showing binary file of type image/png (MediaResolution=high)",
					"media": media})
				.to_string()
			})
			.collect();
		fs::write(log, lines.join("\n") + "\n").unwrap();
		let mut store = Store::default();
		store.track("call".into());
		let steps = poll(&mut store, root).remove(0).steps;
		assert_eq!(steps.len(), cases.len());
		for (step, (media, file)) in steps.iter().zip(&cases) {
			let Step::Generic { pictures, .. } = step else {
				panic!("{step:?}")
			};
			let want: Vec<PathBuf> = file.iter().map(|file| brain.join(file)).collect();
			assert_eq!(pictures, &want, "{media}");
		}
	}

	#[cfg(unix)]
	#[test]
	fn never_reads_a_redirected_child_log() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (_db, _, log) = fixture(root);
		let outside = tempfile::tempdir().unwrap();
		fs::rename(&log, outside.path().join("transcript_full.jsonl")).unwrap();
		let logs = log.parent().unwrap();
		fs::remove_dir(logs).unwrap();
		std::os::unix::fs::symlink(outside.path(), logs).unwrap();
		let mut store = Store::default();
		store.track("call".into());
		let updates: Vec<_> = (0..DISCOVERY)
			.flat_map(|_| poll(&mut store, root))
			.collect();
		assert_eq!(updates.len(), 1);
		assert_eq!(updates[0].status, ToolStatus::Pending);
		assert!(updates[0].steps.is_empty());
	}

	#[test]
	fn long_arguments_arrive_whole() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (_db, _, log) = fixture(root);
		let command = format!("python3 - <<'PY'\n{}PY", "print('checking')\n".repeat(200));
		// The full log, and the short one agy writes beside it.
		let encoded = serde_json::to_string(&command).unwrap();
		let cut = format!("{}\n<truncated 1580 bytes>", &encoded[..2048]);
		for (path, command) in [(&log, encoded), (&log.with_file_name("transcript.jsonl"), cut)] {
			let record = serde_json::json!({"step_index": 1, "type": "PLANNER_RESPONSE",
				"status": "DONE", "created_at": "2026-12-23T22:23:08Z",
				"tool_calls": [{"name": "run_command", "args": {"CommandLine": command}}]});
			fs::write(path, format!("{record}\n")).unwrap();
		}
		let mut store = Store::default();
		store.track("call".into());
		let update = poll(&mut store, root).remove(0);
		let mut transcript = crate::transcript::Transcript::new();
		for step in update.steps {
			transcript.apply_step(step, PARENT, CHILD, None);
		}
		let input = transcript.tool("agy:2").unwrap().raw_input.clone();
		assert_eq!(input, Some(serde_json::json!({"CommandLine": command})));
	}

	#[test]
	fn a_line_longer_than_one_batch_is_skipped_and_the_next_step_still_parses() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (_db, _, log) = fixture(root);
		let long = format!("{{\"content\":\"{}\"}}\n", "x".repeat(9 << 20));
		fs::write(&log, format!("{long}{LINE}")).unwrap();
		let mut offset = 0;
		let mut steps = Vec::new();
		tail(root, CHILD, &mut offset, &mut steps).expect("skipping the long line");
		assert!(steps.is_empty(), "the overlong line is not a step");
		assert_eq!(offset, long.len() as u64);
		tail(root, CHILD, &mut offset, &mut steps).expect("the step after it");
		assert_eq!(steps.len(), 1);
		assert_eq!(offset, fs::metadata(&log).unwrap().len());
	}

	#[test]
	fn invalid_tail_stops_counting_and_a_repaired_log_can_resume() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (db, _, log) = fixture(root);
		let mut store = Store::default();
		store.track("call".into());
		assert_eq!(poll(&mut store, root)[0].status, ToolStatus::Running);
		fs::write(&log, format!("{LINE}invalid\n")).unwrap();
		let updates: Vec<_> = (0..DISCOVERY)
			.flat_map(|_| poll(&mut store, root))
			.collect();
		assert_eq!(updates.len(), 1);
		assert_eq!(updates[0].status, ToolStatus::Pending);
		fs::write(log, LINE.repeat(2)).unwrap();
		db.execute_batch("UPDATE conversation_summaries SET killed=1")
			.unwrap();
		store.track("call".into());
		let resumed = poll(&mut store, root);
		assert_eq!(resumed[0].status, ToolStatus::Done);
		assert_eq!(resumed[0].steps.len(), 1);
	}

	#[test]
	fn a_child_closed_once_it_reported_is_done_and_one_stopped_short_is_cancelled() {
		let reply = |index: u64, status: &str, calls: usize| {
			let call = serde_json::json!({"name": "send_message", "args": {
				"Recipient": format!("\"{PARENT}\""), "Message": "\"sub-ok\""}});
			serde_json::json!({"step_index": index, "type": "PLANNER_RESPONSE", "status": status,
				"created_at": "2026-12-21T02:40:06Z", "content": "", "tool_calls": vec![call; calls]})
		};
		let result = |index: u64, status: &str| {
			serde_json::json!({"step_index": index, "type": "GENERIC", "status": status,
				"content": "Message sent."})
		};
		let system = serde_json::json!({"step_index": 0, "type": "SYSTEM_MESSAGE",
			"status": "DONE", "content": "<SYSTEM_MESSAGE>"});
		// The summary's status and killed flag.
		let killed = ("CASCADE_RUN_STATUS_IDLE", 1);
		let idle = ("CASCADE_RUN_STATUS_IDLE", 0);
		let cases = [
			// The main agent closes a child once it has the child's report.
			(vec![system.clone(), reply(1, "DONE", 1), result(2, "DONE")], killed, ToolStatus::Done),
			(
				vec![system.clone(), reply(1, "DONE", 1), result(2, "DONE"), reply(3, "DONE", 0)],
				killed,
				ToolStatus::Done,
			),
			(vec![system.clone(), reply(1, "DONE", 0)], idle, ToolStatus::Done),
			// A cancelled turn leaves its children idle, before their first
			// reply, mid-reply or owing results.
			(vec![system.clone()], idle, ToolStatus::Cancelled),
			(vec![system.clone(), reply(1, "CANCELED", 0)], idle, ToolStatus::Cancelled),
			(
				vec![system.clone(), reply(1, "DONE", 2), result(2, "DONE")],
				killed,
				ToolStatus::Cancelled,
			),
			(
				vec![system.clone(), reply(1, "DONE", 1), result(2, "CANCELED")],
				killed,
				ToolStatus::Cancelled,
			),
			// A refused command stops the child without a reply, even with
			// another result after it.
			(
				vec![system.clone(), reply(1, "DONE", 1), result(2, "ERROR")],
				idle,
				ToolStatus::Cancelled,
			),
			(
				vec![system.clone(), reply(1, "DONE", 2), result(2, "ERROR"), result(3, "DONE")],
				idle,
				ToolStatus::Cancelled,
			),
			// The main agent's follow-up starts another turn, which a stop can
			// cut short too.
			(vec![system.clone(), reply(1, "DONE", 0), system.clone()], killed, ToolStatus::Cancelled),
			(
				vec![system.clone(), reply(1, "DONE", 0), system.clone(), reply(3, "DONE", 0)],
				killed,
				ToolStatus::Done,
			),
			// A log longer than one read batch settles once it is all read.
			(
				std::iter::once(system)
					.chain(
						(0..100).flat_map(|turn| {
							[reply(2 * turn + 1, "DONE", 1), result(2 * turn + 2, "DONE")]
						}),
					)
					.chain([reply(201, "DONE", 0)])
					.collect(),
				killed,
				ToolStatus::Done,
			),
		];
		let mut wrong = Vec::new();
		for (case, (records, (status, killed), want)) in cases.into_iter().enumerate() {
			let tmp = tempfile::tempdir().unwrap();
			let root = tmp.path();
			let (db, _, log) = fixture(root);
			let lines: Vec<_> = records.iter().map(ToString::to_string).collect();
			fs::write(&log, lines.join("\n") + "\n").unwrap();
			db.execute("UPDATE conversation_summaries SET status=?1, killed=?2", rusqlite::params![
				status, killed
			])
			.unwrap();
			let mut store = Store::default();
			store.track("call".into());
			// Every batch until the log is read, then the outcome.
			let mut seen = Vec::new();
			for _ in 0..8 {
				seen.extend(poll(&mut store, root).into_iter().map(|u| u.status));
			}
			let (settled, reading) = seen.split_last().expect("an update");
			if *settled != want || reading.iter().any(|&s| s != ToolStatus::Running) {
				wrong.push(format!("case {case}: want {want:?}, got {seen:?}"));
			}
		}
		assert!(wrong.is_empty(), "{wrong:#?}");
	}

	#[test]
	fn resumes_after_idle_without_replaying_and_expires_on_loss_of_ownership() {
		let tmp = tempfile::tempdir().unwrap();
		let root = tmp.path();
		let (db, _, log) = fixture(root);
		let mut store = Store::default();
		store.track("call".into());
		let first = poll(&mut store, root);
		assert_eq!(first[0].status, ToolStatus::Running);
		assert_eq!(first[0].steps.len(), 1);
		db.execute_batch(
			"UPDATE conversation_summaries SET status='CASCADE_RUN_STATUS_IDLE', not_fully_idle=1",
		)
		.unwrap();
		fs::write(&log, format!("{LINE}{}", LINE.trim_end())).unwrap();
		assert!(poll(&mut store, root).is_empty());
		fs::write(&log, LINE.repeat(2)).unwrap();
		assert_eq!(poll(&mut store, root)[0].steps.len(), 1);
		db.execute_batch("UPDATE conversation_summaries SET not_fully_idle=0")
			.unwrap();
		assert_eq!(poll(&mut store, root)[0].status, ToolStatus::Done);
		for _ in 0..SETTLE {
			assert!(poll(&mut store, root).is_empty());
		}
		store.track("call".into());
		db.execute_batch("UPDATE conversation_summaries SET not_fully_idle=1")
			.unwrap();
		let resumed = poll(&mut store, root);
		assert_eq!(resumed[0].status, ToolStatus::Running);
		assert!(resumed[0].steps.is_empty());
		db.execute("UPDATE conversation_summaries SET parent_conversation_id=?1", [OTHER])
			.unwrap();
		fs::write(log, LINE.repeat(3)).unwrap();
		let lost: Vec<_> = (0..DISCOVERY)
			.flat_map(|_| poll(&mut store, root))
			.collect();
		assert_eq!(lost.len(), 1);
		assert_eq!(lost[0].status, ToolStatus::Pending);
		assert!(lost[0].steps.is_empty());
	}
}
