//! Single language server process client over stdio JSON-RPC 2.0.
//!
//! Spawns a language server child process, runs dedicated `stencil-thread`
//! reader/writer/stderr loops (QoS: `Utility`), handles the LSP 3.17
//! `initialize` / `initialized` / `shutdown` / `exit` lifecycle, tracks server
//! capabilities, correlates requests with `$/cancelRequest` support, and
//! delivers server notifications via a `flume` channel.

use std::{
	io::{BufReader, BufWriter},
	path::{Path, PathBuf},
	process::{Child, Command, Stdio},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicI64, Ordering},
	},
	time::Duration,
};

use flume::{Receiver, Sender};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use stencil_hash::HashMap;
use stencil_textbuf::{ChangeSet, Rope};
use stencil_thread::Qos;

use crate::{
	LspError,
	position::{byte_range_to_lsp, changeset_to_lsp_changes},
	registry::ResolvedServer,
	rpc::{IncomingMessage, OutgoingResponse, RequestId, RpcError, read_frame, write_frame},
	semantic::{
		SemanticProvider, SemanticTokens, SemanticTokensDelta, SemanticTokensResult, apply_edits,
		decode,
	},
	types::{
		CodeAction, CodeActionOrCommand, CompletionContext, CompletionItem, CompletionList,
		CompletionResponse, Diagnostic, DocumentHighlight, DocumentSymbolResponse, FormattingOptions,
		GotoDefinitionResponse, Hover, InlayHint, Location, Position, PrepareRenameResponse,
		PublishDiagnosticsParams, Range, ServerCapabilities, SignatureHelp, SymbolInformation,
		TextDocumentContentChangeEvent, TextEdit, WorkspaceEdit,
	},
	uri::path_to_uri,
};

/// Default timeout for interactive LSP requests.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for the `initialize` handshake (servers like rust-analyzer may index
/// briefly).
const INIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for graceful `shutdown` before terminating the child process.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Events pushed by a running [`LspClient`] to its owner.
#[derive(Clone, Debug)]
pub enum ServerEvent {
	/// Diagnostics published by this process.
	Diagnostics(PublishDiagnosticsParams),
	/// The process's transport closed unexpectedly.
	Exited(String),
}

/// Outgoing framed bytes sent to the writer thread.
enum WriteCmd {
	/// Pre-serialized JSON value to frame and write.
	Payload(Value),
	/// Stop the writer thread.
	Stop,
}

/// Pending request awaiting a JSON-RPC response.
type PendingSender = Sender<Result<Value, LspError>>;

/// `None` after EOF: no request can be inserted behind the reader's final
/// drain.
type PendingRequests = Arc<Mutex<Option<HashMap<i64, PendingSender>>>>;

#[derive(Default)]
struct SyncOptions {
	open_close: bool,
	change:     u64,
	save:       Option<bool>,
}

impl SyncOptions {
	fn from_raw(caps: &Value) -> Self {
		let sync = &caps["textDocumentSync"];
		if let Some(change) = sync.as_u64() {
			return Self { open_close: change != 0, change, save: None };
		}
		Self {
			open_close: sync["openClose"].as_bool().unwrap_or(false),
			change:     sync["change"].as_u64().unwrap_or(0),
			save:       match &sync["save"] {
				Value::Bool(true) => Some(false),
				Value::Object(options) => Some(
					options
						.get("includeText")
						.and_then(Value::as_bool)
						.unwrap_or(false),
				),
				_ => None,
			},
		}
	}
}

/// Handle to one running language server process.
pub struct LspClient {
	/// Writer thread channel.
	write_tx:      Sender<WriteCmd>,
	/// In-flight requests indexed by JSON-RPC request ID.
	pending:       PendingRequests,
	/// Monotonic request ID generator.
	next_id:       AtomicI64,
	/// Negotiated server capabilities (populated after `initialize`).
	capabilities:  Mutex<ServerCapabilities>,
	/// Document synchronization requested in `InitializeResult`.
	sync:          Mutex<SyncOptions>,
	/// Its `semanticTokensProvider` (populated after `initialize`).
	semantic:      Mutex<Option<SemanticProvider>>,
	/// Each open document's last `semanticTokens/full` result, which the
	/// next `full/delta` request edits.
	semantic_last: Mutex<HashMap<PathBuf, SemanticResult>>,
	/// Child process handle for graceful shutdown / kill.
	child:         Mutex<Option<Child>>,
	/// Set to true once explicit shutdown has begun.
	shutting_down: Arc<AtomicBool>,
}

impl LspClient {
	/// Spawns the language server described by `spec` and performs the LSP 3.17
	/// `initialize` / `initialized` handshake synchronously (call from a
	/// worker thread, never the UI thread).
	pub(crate) fn start(
		spec: &ResolvedServer,
		env: Option<&[(String, String)]>,
		events: Sender<ServerEvent>,
		stop: &Receiver<()>,
	) -> Result<Arc<Self>, LspError> {
		if stop.is_disconnected() {
			return Err(LspError::Canceled);
		}
		let mut cmd = Command::new(&spec.command);
		if let Some(vars) = env {
			cmd.env_clear()
				.envs(vars.iter().map(|(key, value)| (key, value)));
		}
		cmd.args(&spec.args)
			.env("PATH", &spec.path)
			.env_remove("OSC7577_TOKEN")
			.current_dir(&spec.workspace_root)
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.stderr(Stdio::piped());
		// The daemon has no console: without this, Windows opens one per server.
		stencil_os::console::windowless(&mut cmd);

		let mut child = cmd.spawn().map_err(|source| LspError::Spawn {
			command: spec.command.display().to_string(),
			source,
		})?;

		let stdin = child.stdin.take().ok_or(LspError::Closed)?;
		let stdout = child.stdout.take().ok_or(LspError::Closed)?;
		let stderr = child.stderr.take();

		let (write_tx, write_rx) = flume::unbounded::<WriteCmd>();
		let pending: PendingRequests = Arc::new(Mutex::new(Some(HashMap::default())));
		let stderr_tail = Arc::new(Mutex::new(String::new()));
		let shutting_down = Arc::new(AtomicBool::new(false));

		let client = Arc::new(Self {
			write_tx:      write_tx.clone(),
			pending:       Arc::clone(&pending),
			next_id:       AtomicI64::new(1),
			capabilities:  Mutex::new(ServerCapabilities::default()),
			sync:          Mutex::new(SyncOptions::default()),
			semantic:      Mutex::new(None),
			semantic_last: Mutex::new(HashMap::default()),
			child:         Mutex::new(Some(child)),
			shutting_down: Arc::clone(&shutting_down),
		});

		// Writer thread.
		let writer_name = format!("lsp-w-{}", spec.name);
		let writer_pending = Arc::clone(&pending);
		let writer_stopping = Arc::clone(&shutting_down);
		let writer_events = events.clone();
		stencil_thread::Builder::new(writer_name, Qos::Utility)
			.spawn(move || {
				let mut writer = BufWriter::new(stdin);
				while let Ok(cmd) = write_rx.recv() {
					match cmd {
						WriteCmd::Payload(val) => {
							if let Err(err) = write_frame(&mut writer, &val) {
								close_transport(
									&writer_pending,
									&writer_stopping,
									&writer_events,
									err.to_string(),
								);
								break;
							}
						},
						WriteCmd::Stop => break,
					}
				}
			})
			.map_err(LspError::Io)?;

		// Stderr drain thread (prevents pipe deadlocks).
		if let Some(stderr) = stderr {
			let srv_name = spec.name.clone();
			let tail = Arc::downgrade(&stderr_tail);
			let _ = stencil_thread::Builder::new(format!("lsp-e-{srv_name}"), Qos::Background).spawn(
				move || {
					use std::io::BufRead as _;
					let mut reader = BufReader::new(stderr);
					let mut line = String::new();
					loop {
						line.clear();
						match reader.read_line(&mut line) {
							Ok(0) | Err(_) => break,
							Ok(_) => {
								let msg = line.trim_end();
								if !msg.is_empty() {
									tracing::debug!(server = %srv_name, stderr = %msg, "LSP stderr");
									if let Some(tail) = tail.upgrade() {
										let mut tail = tail.lock();
										tail.clear();
										tail.extend(msg.chars().take(512));
									}
								}
							},
						}
					}
				},
			);
		}

		// Reader thread.
		{
			let pending = Arc::clone(&pending);
			let srv_name = spec.name.clone();
			let workspace = spec.workspace_root.clone();
			let shutting_down = Arc::clone(&shutting_down);
			stencil_thread::Builder::new(format!("lsp-r-{srv_name}"), Qos::Utility)
				.spawn(move || {
					let mut reader = BufReader::new(stdout);
					let exit_reason = loop {
						match read_frame(&mut reader) {
							Ok(Some(msg)) => {
								handle_incoming(&srv_name, &workspace, msg, &pending, &write_tx, &events);
							},
							Ok(None) => break "EOF".to_owned(),
							Err(err) => break err.to_string(),
						}
					};
					close_transport(&pending, &shutting_down, &events, exit_reason);
				})
				.map_err(LspError::Io)?;
		}

		// Perform LSP `initialize` handshake.
		if let Err(err) = client.initialize(spec, stop) {
			client.shutting_down.store(true, Ordering::Release);
			let _ = client.write_tx.send(WriteCmd::Stop);
			if let Some(mut child) = client.child.lock().take() {
				let _ = child.kill();
				let _ = child.wait();
			}
			let tail = stderr_tail.lock();
			let detail = if tail.is_empty() {
				err.to_string()
			} else {
				format!("{err}: {tail}")
			};
			return Err(LspError::Initialize { server: spec.name.clone(), detail });
		}
		Ok(client)
	}

	/// Negotiated server capabilities.
	#[must_use]
	pub fn capabilities(&self) -> ServerCapabilities {
		self.capabilities.lock().clone()
	}

	/// Sends `initialize` and `initialized`.
	fn initialize(&self, spec: &ResolvedServer, stop: &Receiver<()>) -> Result<(), LspError> {
		let root_uri = path_to_uri(&spec.workspace_root);
		let workspace_name = spec
			.workspace_root
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("workspace");
		let mut params = json!({
			"processId": std::process::id(),
			"clientInfo": {
				"name": "stencil-lsp",
				"version": env!("CARGO_PKG_VERSION"),
			},
			"rootUri": root_uri,
			"workspaceFolders": [{
				"uri": root_uri,
				"name": workspace_name,
			}],
			"capabilities": client_capabilities_json(),
		});
		if let Some(opts) = &spec.initialization_options
			&& let Some(obj) = params.as_object_mut()
		{
			obj.insert("initializationOptions".to_owned(), opts.clone());
		}

		let result: Value =
			self.request_with_timeout("initialize", Some(params), INIT_TIMEOUT, Some(stop))?;
		let caps = result
			.get("capabilities")
			.filter(|caps| caps.is_object())
			.ok_or_else(|| {
				LspError::Io(std::io::Error::new(
					std::io::ErrorKind::InvalidData,
					"initialize returned no server capabilities",
				))
			})?;
		*self.capabilities.lock() = ServerCapabilities::from_raw(caps);
		*self.sync.lock() = SyncOptions::from_raw(caps);
		*self.semantic.lock() = SemanticProvider::from_raw(caps);
		self.notify("initialized", Some(json!({})))?;
		Ok(())
	}

	/// Cleanly shuts down the server (`shutdown` → `exit`), killing the child
	/// if it does not exit promptly.
	pub fn shutdown(&self) {
		if self.shutting_down.swap(true, Ordering::AcqRel) {
			return;
		}
		let _ = self.request_with_timeout::<Value>("shutdown", None, SHUTDOWN_TIMEOUT, None);
		let _ = self.notify("exit", None);
		let _ = self.write_tx.send(WriteCmd::Stop);
		let child = self.child.lock().take();
		if let Some(mut child) = child {
			// Give the process a short window to exit cleanly before killing.
			let deadline = std::time::Instant::now() + Duration::from_millis(250);
			loop {
				if matches!(child.try_wait(), Ok(Some(_))) {
					break;
				}
				if std::time::Instant::now() >= deadline {
					let _ = child.kill();
					let _ = child.wait();
					break;
				}
				std::thread::sleep(Duration::from_millis(10));
			}
		}
	}

	/// Sends a JSON-RPC notification (no response expected).
	pub fn notify(&self, method: &str, params: Option<Value>) -> Result<(), LspError> {
		let msg = rpc_message(method, params, None);
		self
			.write_tx
			.send(WriteCmd::Payload(msg))
			.map_err(|_| LspError::Closed)
	}

	/// Starts a JSON-RPC request and returns `(request_id, response_receiver)`
	/// so callers can wait or cancel via [`Self::cancel`].
	pub fn send_request(
		&self,
		method: &str,
		params: Option<Value>,
	) -> Result<(i64, Receiver<Result<Value, LspError>>), LspError> {
		let id = self.next_id.fetch_add(1, Ordering::Relaxed);
		let (tx, rx) = flume::bounded(1);
		let msg = rpc_message(method, params, Some(id));
		self
			.pending
			.lock()
			.as_mut()
			.ok_or(LspError::Closed)?
			.insert(id, tx);
		if self.write_tx.send(WriteCmd::Payload(msg)).is_err() {
			if let Some(pending) = self.pending.lock().as_mut() {
				pending.remove(&id);
			}
			return Err(LspError::Closed);
		}
		Ok((id, rx))
	}

	/// Cancels an in-flight request via `$/cancelRequest`.
	pub fn cancel(&self, id: i64) {
		let pending_tx = self
			.pending
			.lock()
			.as_mut()
			.and_then(|pending| pending.remove(&id));
		if let Some(tx) = pending_tx {
			let _ = tx.send(Err(LspError::Canceled));
			let _ = self.notify("$/cancelRequest", Some(json!({ "id": id })));
		}
	}

	/// Sends a request and waits up to `timeout`, decoding the JSON result.
	fn request_with_timeout<T: DeserializeOwned>(
		&self,
		method: &str,
		params: Option<Value>,
		timeout: Duration,
		stop: Option<&Receiver<()>>,
	) -> Result<T, LspError> {
		if stop.is_some_and(Receiver::is_disconnected) {
			return Err(LspError::Canceled);
		}
		let (id, rx) = self.send_request(method, params)?;
		self.wait_response(id, rx, timeout, stop)
	}

	/// Waits for a request already queued by [`Self::send_request`], canceling
	/// it on timeout or when its owner drops the stop sender.
	pub fn wait_response<T: DeserializeOwned>(
		&self,
		id: i64,
		rx: Receiver<Result<Value, LspError>>,
		timeout: Duration,
		stop: Option<&Receiver<()>>,
	) -> Result<T, LspError> {
		let result = if let Some(stop) = stop {
			flume::Selector::new()
				// The selector can miss a reply sent as it looked, and see only
				// that its sender hung up after.
				.recv(&rx, |r| {
					r.ok()
						.or_else(|| rx.try_recv().ok())
						.unwrap_or(Err(LspError::Closed))
				})
				.recv(stop, |_| Err(LspError::Canceled))
				.wait_timeout(timeout)
				.unwrap_or(Err(LspError::Timeout))
		} else {
			match rx.recv_timeout(timeout) {
				Ok(result) => result,
				Err(flume::RecvTimeoutError::Timeout) => Err(LspError::Timeout),
				Err(flume::RecvTimeoutError::Disconnected) => Err(LspError::Closed),
			}
		};
		if matches!(result, Err(LspError::Timeout | LspError::Canceled)) {
			self.cancel(id);
		}
		Ok(serde_json::from_value(result?)?)
	}

	/// Queries on this client, optionally canceled when `stop` disconnects.
	#[must_use]
	pub const fn queries<'a>(&'a self, stop: Option<&'a Receiver<()>>) -> Queries<'a> {
		Queries { client: self, stop }
	}

	// ---- Document synchronization ----

	/// Sends `textDocument/didOpen`.
	pub fn did_open(
		&self,
		path: &Path,
		language_id: &str,
		version: i32,
		text: &Rope,
	) -> Result<(), LspError> {
		if !self.sync.lock().open_close {
			return Ok(());
		}
		let mut params = json!({
			"textDocument": { "uri": path_to_uri(path), "languageId": language_id, "version": version }
		});
		params["textDocument"]["text"] = Value::String(text.to_string());
		self.notify("textDocument/didOpen", Some(params))
	}

	/// Sends `textDocument/didChange`, using incremental UTF-16 edits when the
	/// server supports incremental sync or full text otherwise.
	pub fn did_change(
		&self,
		path: &Path,
		version: i32,
		before: &Rope,
		changes: &ChangeSet,
		after: &Rope,
	) -> Result<(), LspError> {
		let content_changes = match self.sync.lock().change {
			2 => changeset_to_lsp_changes(before, changes),
			1 => vec![TextDocumentContentChangeEvent { range: None, text: after.to_string() }],
			_ => return Ok(()),
		};
		if content_changes.is_empty() {
			return Ok(());
		}
		self.notify(
			"textDocument/didChange",
			Some(json!({
				"textDocument": {
					"uri": path_to_uri(path),
					"version": version,
				},
				"contentChanges": content_changes,
			})),
		)
	}

	/// Sends `textDocument/didSave`.
	pub fn did_save(&self, path: &Path, text: Option<&Rope>) -> Result<(), LspError> {
		let Some(include_text) = self.sync.lock().save else {
			return Ok(());
		};
		let mut params = json!({
			"textDocument": { "uri": path_to_uri(path) }
		});
		if include_text && let Some(t) = text {
			params["text"] = Value::String(t.to_string());
		}
		self.notify("textDocument/didSave", Some(params))
	}

	/// Sends `textDocument/didClose`.
	pub fn did_close(&self, path: &Path) -> Result<(), LspError> {
		self.semantic_last.lock().remove(path);
		if !self.sync.lock().open_close {
			return Ok(());
		}
		self.notify(
			"textDocument/didClose",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) }
			})),
		)
	}
}

/// Typed code intelligence requests on one initialized process. Dropping the
/// owner of `stop` sends `$/cancelRequest` for the *actual* server request.
pub struct Queries<'a> {
	client: &'a LspClient,
	stop:   Option<&'a Receiver<()>>,
}

impl Queries<'_> {
	fn request<T: DeserializeOwned>(
		&self,
		method: &str,
		params: Option<Value>,
	) -> Result<T, LspError> {
		self
			.client
			.request_with_timeout(method, params, REQUEST_TIMEOUT, self.stop)
	}

	/// `textDocument/completion`.
	pub fn completion(
		&self,
		path: &Path,
		position: Position,
		context: Option<CompletionContext>,
	) -> Result<CompletionList, LspError> {
		let mut params = json!({
			"textDocument": { "uri": path_to_uri(path) },
			"position": position,
		});
		if let Some(ctx) = context
			&& let Some(obj) = params.as_object_mut()
		{
			obj.insert("context".to_owned(), serde_json::to_value(ctx)?);
		}
		let resp: Option<CompletionResponse> =
			self.request("textDocument/completion", Some(params))?;
		Ok(resp.map_or_default(CompletionResponse::into_list))
	}

	/// `completionItem/resolve`.
	pub fn completion_resolve(&self, item: &CompletionItem) -> Result<CompletionItem, LspError> {
		if !self.client.capabilities.lock().completion_resolve {
			return Ok(item.clone());
		}
		self.request("completionItem/resolve", Some(serde_json::to_value(item)?))
	}

	/// `textDocument/hover`.
	pub fn hover(&self, path: &Path, position: Position) -> Result<Option<Hover>, LspError> {
		self.request(
			"textDocument/hover",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
			})),
		)
	}

	/// `textDocument/signatureHelp`.
	pub fn signature_help(
		&self,
		path: &Path,
		position: Position,
	) -> Result<Option<SignatureHelp>, LspError> {
		self.request(
			"textDocument/signatureHelp",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
			})),
		)
	}

	/// `textDocument/definition`.
	pub fn definition(&self, path: &Path, position: Position) -> Result<Vec<Location>, LspError> {
		self.goto_request("textDocument/definition", path, position)
	}

	/// `textDocument/declaration`.
	pub fn declaration(&self, path: &Path, position: Position) -> Result<Vec<Location>, LspError> {
		self.goto_request("textDocument/declaration", path, position)
	}

	/// `textDocument/typeDefinition`.
	pub fn type_definition(
		&self,
		path: &Path,
		position: Position,
	) -> Result<Vec<Location>, LspError> {
		self.goto_request("textDocument/typeDefinition", path, position)
	}

	/// `textDocument/implementation`.
	pub fn implementation(
		&self,
		path: &Path,
		position: Position,
	) -> Result<Vec<Location>, LspError> {
		self.goto_request("textDocument/implementation", path, position)
	}

	fn goto_request(
		&self,
		method: &str,
		path: &Path,
		position: Position,
	) -> Result<Vec<Location>, LspError> {
		let resp: Option<GotoDefinitionResponse> = self.request(
			method,
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
			})),
		)?;
		Ok(resp.map_or_default(GotoDefinitionResponse::into_locations))
	}

	/// `textDocument/references`.
	pub fn references(
		&self,
		path: &Path,
		position: Position,
		include_declaration: bool,
	) -> Result<Vec<Location>, LspError> {
		let resp: Option<Vec<Location>> = self.request(
			"textDocument/references",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
				"context": { "includeDeclaration": include_declaration },
			})),
		)?;
		Ok(resp.unwrap_or_default())
	}

	/// `textDocument/documentHighlight`.
	pub fn document_highlight(
		&self,
		path: &Path,
		position: Position,
	) -> Result<Vec<DocumentHighlight>, LspError> {
		let resp: Option<Vec<DocumentHighlight>> = self.request(
			"textDocument/documentHighlight",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
			})),
		)?;
		Ok(resp.unwrap_or_default())
	}

	/// `textDocument/codeAction`.
	pub fn code_action(
		&self,
		path: &Path,
		range: Range,
		diagnostics: &[Diagnostic],
	) -> Result<Vec<CodeActionOrCommand>, LspError> {
		let resp: Option<Vec<CodeActionOrCommand>> = self.request(
			"textDocument/codeAction",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"range": range,
				"context": { "diagnostics": diagnostics },
			})),
		)?;
		Ok(resp.unwrap_or_default())
	}

	/// `codeAction/resolve`.
	pub fn code_action_resolve(&self, action: &CodeAction) -> Result<CodeAction, LspError> {
		self.request("codeAction/resolve", Some(serde_json::to_value(action)?))
	}

	/// `textDocument/prepareRename`.
	pub fn prepare_rename(
		&self,
		path: &Path,
		position: Position,
	) -> Result<Option<PrepareRenameResponse>, LspError> {
		if !self.client.capabilities.lock().prepare_rename {
			return Ok(None);
		}
		self.request(
			"textDocument/prepareRename",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
			})),
		)
	}

	/// `textDocument/rename`.
	pub fn rename(
		&self,
		path: &Path,
		position: Position,
		new_name: &str,
	) -> Result<Option<WorkspaceEdit>, LspError> {
		self.request(
			"textDocument/rename",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"position": position,
				"newName": new_name,
			})),
		)
	}

	/// `textDocument/documentSymbol`.
	pub fn document_symbol(&self, path: &Path) -> Result<Option<DocumentSymbolResponse>, LspError> {
		self.request(
			"textDocument/documentSymbol",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
			})),
		)
	}

	/// `workspace/symbol`.
	pub fn workspace_symbol(&self, query: &str) -> Result<Vec<SymbolInformation>, LspError> {
		let resp: Option<Vec<SymbolInformation>> =
			self.request("workspace/symbol", Some(json!({ "query": query })))?;
		Ok(resp.unwrap_or_default())
	}

	/// `textDocument/formatting`.
	pub fn formatting(
		&self,
		path: &Path,
		options: &FormattingOptions,
	) -> Result<Vec<TextEdit>, LspError> {
		let resp: Option<Vec<TextEdit>> = self.request(
			"textDocument/formatting",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"options": options,
			})),
		)?;
		Ok(resp.unwrap_or_default())
	}

	/// `textDocument/rangeFormatting`.
	pub fn range_formatting(
		&self,
		path: &Path,
		range: Range,
		options: &FormattingOptions,
	) -> Result<Vec<TextEdit>, LspError> {
		let resp: Option<Vec<TextEdit>> = self.request(
			"textDocument/rangeFormatting",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"range": range,
				"options": options,
			})),
		)?;
		Ok(resp.unwrap_or_default())
	}

	/// `textDocument/inlayHint`.
	pub fn inlay_hint(&self, path: &Path, range: Range) -> Result<Vec<InlayHint>, LspError> {
		if !self.client.capabilities.lock().inlay_hint {
			return Ok(Vec::new());
		}
		let resp: Option<Vec<InlayHint>> = self.request(
			"textDocument/inlayHint",
			Some(json!({
				"textDocument": { "uri": path_to_uri(path) },
				"range": range,
			})),
		)?;
		Ok(resp.unwrap_or_default())
	}

	/// Convenience: `textDocument/inlayHint` over a byte range in `rope`.
	pub fn inlay_hint_bytes(
		&self,
		path: &Path,
		rope: &Rope,
		bytes: std::ops::Range<usize>,
	) -> Result<Vec<InlayHint>, LspError> {
		self.inlay_hint(path, byte_range_to_lsp(rope, bytes))
	}

	/// `textDocument/semanticTokens` on the lines holding `bytes` of `rope`
	/// (the text the server has). A server with `full` results answers for
	/// the whole document, kept per document and brought up to date with
	/// `full/delta` when it offers that; one with only `range` answers for
	/// those lines. Either way only the tokens on those lines are decoded.
	pub fn semantic_tokens(
		&self,
		path: &Path,
		rope: &Rope,
		bytes: std::ops::Range<usize>,
	) -> Result<SemanticTokens, LspError> {
		let Some(provider) = self.client.semantic.lock().clone() else {
			return Err(LspError::Unsupported("semantic tokens"));
		};
		let end = bytes.end.min(rope.len());
		let lines = rope.byte_to_line(bytes.start.min(end))..rope.byte_to_line(end) + 1;
		let data = if provider.full {
			self.semantic_full(path, provider.delta)?
		} else {
			let range = byte_range_to_lsp(
				rope,
				rope.line_to_byte(lines.start)..rope.line_range(lines.end - 1).end,
			);
			let resp: Option<SemanticTokensResult> = self.request(
				"textDocument/semanticTokens/range",
				Some(json!({
					"textDocument": { "uri": path_to_uri(path) },
					"range": range,
				})),
			)?;
			Arc::new(resp.map_or_default(|r| r.data))
		};
		Ok(SemanticTokens { types: provider.types, tokens: decode(&data, rope, lines) })
	}

	/// The document's whole result: the last one edited by a `full/delta`
	/// answer when `delta` and the server still knows it, else a new `full`
	/// one. Kept for the next delta when the server names it.
	fn semantic_full(&self, path: &Path, delta: bool) -> Result<Arc<Vec<u32>>, LspError> {
		let uri = path_to_uri(path);
		let last = if delta {
			self.client.semantic_last.lock().get(path).cloned()
		} else {
			None
		};
		let edited = match last {
			Some(last) => match self.request::<Option<SemanticTokensDelta>>(
				"textDocument/semanticTokens/full/delta",
				Some(json!({
					"textDocument": { "uri": uri },
					"previousResultId": last.id,
				})),
			) {
				Ok(Some(SemanticTokensDelta::Edits { result_id, mut edits })) => {
					let mut data = Vec::clone(&last.data);
					apply_edits(&mut data, &mut edits);
					Some(SemanticTokensResult { result_id, data })
				},
				Ok(Some(SemanticTokensDelta::Full(result))) => Some(result),
				// It no longer holds that result: ask for the whole one.
				Ok(None) | Err(LspError::Rpc { .. }) => None,
				Err(err) => return Err(err),
			},
			None => None,
		};
		let result = match edited {
			Some(result) => result,
			None => self
				.request::<Option<SemanticTokensResult>>(
					"textDocument/semanticTokens/full",
					Some(json!({ "textDocument": { "uri": uri } })),
				)?
				.unwrap_or_default(),
		};
		let data = Arc::new(result.data);
		let mut last = self.client.semantic_last.lock();
		match result.result_id.filter(|_| delta) {
			Some(id) => {
				last.insert(path.to_owned(), SemanticResult { id, data: Arc::clone(&data) });
			},
			None => {
				last.remove(path);
			},
		}
		Ok(data)
	}
}

/// A document's last whole semantic tokens result.
#[derive(Clone)]
struct SemanticResult {
	/// The id the server named it with.
	id:   String,
	/// Its data.
	data: Arc<Vec<u32>>,
}

impl Drop for LspClient {
	fn drop(&mut self) {
		self.shutdown();
	}
}

/// Either half of the transport can fail first. Wake every waiter and report
/// the exit only once, without waiting for the other pipe to close.
fn close_transport(
	pending: &PendingRequests,
	stopping: &AtomicBool,
	events: &Sender<ServerEvent>,
	reason: String,
) {
	let requests = pending.lock().take();
	if let Some(requests) = requests {
		for (_, tx) in requests {
			let _ = tx.send(Err(LspError::Closed));
		}
		if !stopping.load(Ordering::Acquire) {
			let _ = events.send(ServerEvent::Exited(reason));
		}
	}
}

/// Move the payload into its envelope instead of serializing it to a second
/// JSON value. `didOpen` and full-sync edits can hold an entire file here.
fn rpc_message(method: &str, params: Option<Value>, id: Option<i64>) -> Value {
	let mut msg = json!({ "jsonrpc": "2.0", "method": method });
	if let Some(id) = id {
		msg["id"] = id.into();
	}
	if let Some(params) = params {
		msg["params"] = params;
	}
	msg
}

/// Processes one incoming message on the reader thread.
fn handle_incoming(
	server: &str,
	workspace: &Path,
	msg: IncomingMessage,
	pending: &PendingRequests,
	write_tx: &Sender<WriteCmd>,
	events: &Sender<ServerEvent>,
) {
	match msg {
		IncomingMessage::Response { id, result, error } => {
			let RequestId::Num(num) = id else {
				return;
			};
			let Some(tx) = pending
				.lock()
				.as_mut()
				.and_then(|requests| requests.remove(&num))
			else {
				return;
			};
			let outcome = if let Some(err) = error {
				Err(LspError::Rpc { code: err.code, message: err.message })
			} else {
				Ok(result.unwrap_or(Value::Null))
			};
			let _ = tx.send(outcome);
		},
		IncomingMessage::Notification { method, params } => {
			if method == "textDocument/publishDiagnostics" {
				match serde_json::from_value::<PublishDiagnosticsParams>(params) {
					Ok(params) => {
						let _ = events.send(ServerEvent::Diagnostics(params));
					},
					Err(error) => {
						tracing::debug!(server, %error, "failed to decode publishDiagnostics");
					},
				}
			} else if (method == "window/logMessage" || method == "window/showMessage")
				&& let Some(msg) = params.get("message").and_then(Value::as_str)
			{
				tracing::debug!(server, message = %msg, "LSP message");
			}
		},
		IncomingMessage::Request { id, method, params } => {
			// Respond cleanly to standard server-initiated requests so servers
			// never stall.
			let result = match method.as_str() {
				"workspace/configuration" => {
					let count = params
						.get("items")
						.and_then(Value::as_array)
						.map_or(0, Vec::len);
					Value::Array(vec![Value::Null; count])
				},
				"workspace/workspaceFolders" => json!([{
					"uri": path_to_uri(workspace),
					"name": workspace.file_name().and_then(|n| n.to_str()).unwrap_or("workspace"),
				}]),
				"workspace/applyEdit" => {
					json!({ "applied": false, "failureReason": "Server-initiated edits are not supported" })
				},
				"window/workDoneProgress/create" => Value::Null,
				_ => {
					if let Ok(val) = serde_json::to_value(OutgoingResponse {
						jsonrpc: "2.0",
						id,
						result: None,
						error: Some(RpcError {
							code:    -32601,
							message: format!("Unsupported method: {method}"),
							data:    None,
						}),
					}) {
						let _ = write_tx.send(WriteCmd::Payload(val));
					}
					return;
				},
			};
			if let Ok(val) = serde_json::to_value(OutgoingResponse {
				jsonrpc: "2.0",
				id,
				result: Some(result),
				error: None,
			}) {
				let _ = write_tx.send(WriteCmd::Payload(val));
			}
		},
	}
}

/// Standard LSP 3.17 client capabilities advertised during `initialize`.
fn client_capabilities_json() -> Value {
	json!({
		"general": {
			"positionEncodings": ["utf-16"],
		},
		"workspace": {
			"applyEdit": false,
			"workspaceEdit": {
				"documentChanges": true,
			},
			"workspaceFolders": true,
			"configuration": true,
			"symbol": { "dynamicRegistration": false },
		},
		"textDocument": {
			"synchronization": {
				"dynamicRegistration": false,
				"willSave": false,
				"willSaveWaitUntil": false,
				"didSave": true,
			},
			"completion": {
				"dynamicRegistration": false,
				"completionItem": {
					"snippetSupport": true,
					"documentationFormat": ["markdown", "plaintext"],
					"deprecatedSupport": true,
					"preselectSupport": true,
					"insertReplaceSupport": true,
					"resolveSupport": {
						"properties": ["documentation", "detail", "additionalTextEdits"]
					},
				},
				"contextSupport": true,
			},
			"hover": {
				"dynamicRegistration": false,
				"contentFormat": ["markdown", "plaintext"],
			},
			"signatureHelp": {
				"dynamicRegistration": false,
				"signatureInformation": {
					"documentationFormat": ["markdown", "plaintext"],
					"parameterInformation": { "labelOffsetSupport": true },
					"activeParameterSupport": true,
				},
				"contextSupport": true,
			},
			"declaration": { "linkSupport": true },
			"definition": { "linkSupport": true },
			"typeDefinition": { "linkSupport": true },
			"implementation": { "linkSupport": true },
			"references": { "dynamicRegistration": false },
			"documentHighlight": { "dynamicRegistration": false },
			"documentSymbol": {
				"dynamicRegistration": false,
				"hierarchicalDocumentSymbolSupport": true,
			},
			"codeAction": {
				"dynamicRegistration": false,
				"codeActionLiteralSupport": {
					"codeActionKind": {
						"valueSet": [
							"",
							"quickfix",
							"refactor",
							"refactor.extract",
							"refactor.inline",
							"refactor.rewrite",
							"source",
							"source.organizeImports",
							"source.fixAll",
						]
					}
				},
				"isPreferredSupport": true,
				"dataSupport": true,
				"resolveSupport": { "properties": ["edit"] },
			},
			"formatting": { "dynamicRegistration": false },
			"rangeFormatting": { "dynamicRegistration": false },
			"rename": {
				"dynamicRegistration": false,
				"prepareSupport": true,
			},
			"publishDiagnostics": {
				"relatedInformation": true,
				"versionSupport": true,
				"tagSupport": { "valueSet": [1, 2] },
			},
			"inlayHint": {
				"dynamicRegistration": false,
			},
			"semanticTokens": {
				"dynamicRegistration": false,
				"requests": { "range": true, "full": { "delta": true } },
				// The standard types and modifiers, and the extra types the
				// common servers use that the highlighter maps (servers like
				// gopls emit only the types listed here).
				"tokenTypes": [
					"namespace", "type", "class", "enum", "interface", "struct",
					"typeParameter", "parameter", "variable", "property", "enumMember",
					"event", "function", "method", "macro", "keyword", "modifier",
					"comment", "string", "number", "regexp", "operator", "decorator",
					"label", "selfKeyword", "selfTypeKeyword", "selfParameter",
					"clsParameter", "builtinType", "builtinConstant", "boolean",
					"typeAlias", "union", "trait", "attribute", "derive", "lifetime",
					"const", "static", "procMacro", "builtinAttribute", "deriveHelper",
				],
				"tokenModifiers": [
					"declaration", "definition", "readonly", "static", "deprecated",
					"abstract", "async", "modification", "documentation", "defaultLibrary",
				],
				"formats": ["relative"],
				"overlappingTokenSupport": false,
				"multilineTokenSupport": false,
				"serverCancelSupport": true,
				// Tern colors strings, comments and keywords itself.
				"augmentsSyntaxTokens": true,
			},
		},
	})
}
