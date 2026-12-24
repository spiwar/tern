//! Full end-to-end stdio JSON-RPC integration test exercising `LspManager` and
//! `LspClient` against a real child process speaking LSP 3.17 over
//! stdin/stdout.
//!
//! When invoked with `--mock-server`, this binary acts as the mock LSP
//! server; otherwise it runs the integration test suite spawning itself as the
//! server.

use std::{
	borrow::Cow,
	io::BufWriter,
	path::Path,
	sync::Arc,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::{Value, json};
use stencil_lsp::{
	LspConfig, LspManager, ManagerEvent, ServerStatus,
	manager::{DocumentStatus, HostEnvironment},
	position::text_edits_to_changeset,
	rpc::{IncomingMessage, OutgoingNotification, OutgoingResponse, read_frame, write_frame},
	types::{CompletionContext, CompletionTriggerKind, FormattingOptions, Position, Range},
};
use stencil_textbuf::{ChangeSet, Rope};
use stencil_thread::{Builder, Qos};
use tracing::{
	Event, Level, Metadata, Subscriber,
	field::{Field, Visit},
	span,
};

// Pause exactly one executable search on demand so the test edits an open
// buffer during startup without timing sleeps or depending on machine load.
static SEARCH_GATE: Mutex<Option<(flume::Sender<()>, flume::Receiver<()>)>> = Mutex::new(None);

/// Level and error of each failed start logged since the last
/// [`failed_starts`].
static FAILED_STARTS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

struct StartLog;

impl Subscriber for StartLog {
	fn enabled(&self, metadata: &Metadata<'_>) -> bool {
		metadata.target() == "stencil_lsp::manager"
	}

	fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
		span::Id::from_u64(1)
	}

	fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

	fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

	fn event(&self, event: &Event<'_>) {
		struct ErrorField(Option<String>);
		impl Visit for ErrorField {
			fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
				if field.name() == "error" {
					self.0 = Some(format!("{value:?}"));
				}
			}
		}
		let mut error = ErrorField(None);
		event.record(&mut error);
		if let Some(error) = error.0 {
			FAILED_STARTS
				.lock()
				.push((*event.metadata().level(), error));
		}
	}

	fn enter(&self, _: &span::Id) {}

	fn exit(&self, _: &span::Id) {}
}

fn failed_starts() -> Vec<(Level, String)> {
	std::mem::take(&mut *FAILED_STARTS.lock())
}

fn test_env(_program: &str) -> HostEnvironment {
	let gate = SEARCH_GATE.lock().take();
	if let Some((entered, release)) = gate {
		entered.send(()).unwrap();
		release.recv_timeout(Duration::from_secs(5)).unwrap();
	}
	// Explicit environment without PATH or ambient Zed discovery dirs
	// (HOME/XDG_DATA_HOME/LOCALAPPDATA) so missing-server tests do not depend
	// on binaries installed on the host.
	#[cfg(windows)]
	let vars: Vec<(String, String)> = std::env::var("SYSTEMROOT")
		.ok()
		.map(|v| (String::from("SYSTEMROOT"), v))
		.into_iter()
		.collect();
	#[cfg(not(windows))]
	let vars: Vec<(String, String)> = Vec::new();
	HostEnvironment::Login(Cow::Owned(vars))
}

fn main() {
	// nextest discovers this custom harness twice, once for ignored tests.
	if std::env::args().any(|arg| arg == "--list") {
		if !std::env::args().any(|arg| arg == "--ignored") {
			println!("run_tests: test");
		}
		return;
	}
	if std::env::args().nth(1).as_deref() == Some("--mock-server") {
		run_mock_server();
		return;
	}
	run_tests();
}

/// Runs a real LSP 3.17 mock server over stdin/stdout.
fn run_mock_server() {
	let stdin = std::io::stdin();
	let stdout = std::io::stdout();
	let mut reader = stdin.lock();
	let mut writer = BufWriter::new(stdout.lock());
	let mut doc_text = String::new();
	let mut doc_uri = String::new();
	let mut canceled_hover = false;
	let mut held_hover = None;
	let mut initialization_options = Value::Null;

	while let Ok(Some(msg)) = read_frame(&mut reader) {
		match msg {
			IncomingMessage::Request { id, method, params } => {
				if method == "fixture/crash" {
					break;
				}
				if method == "textDocument/hover" && params["position"]["line"] == 999 {
					held_hover = Some(id);
					write_frame(&mut writer, &OutgoingNotification {
						jsonrpc: "2.0",
						method:  "textDocument/publishDiagnostics",
						params:  Some(json!({ "uri": doc_uri, "diagnostics": [] })),
					})
					.unwrap();
					continue;
				}
				if method == "initialize" && Path::new("fail-initialize").is_file() {
					write_frame(&mut writer, &OutgoingResponse {
						jsonrpc: "2.0",
						id,
						result: None,
						error: Some(stencil_lsp::rpc::RpcError {
							code:    -32002,
							message: "workspace unavailable".to_owned(),
							data:    None,
						}),
					})
					.unwrap();
					continue;
				}
				if method == "initialize" {
					initialization_options = params["initializationOptions"].clone();
				}
				let result: Value = match method.as_str() {
					"fixture/initializationOptions" => initialization_options.clone(),
					"initialize" => json!({
						"capabilities": {
							"textDocumentSync": 2,
							"completionProvider": {
								"resolveProvider": true,
								"triggerCharacters": [".", ":"],
							},
							"hoverProvider": true,
							"signatureHelpProvider": {
								"triggerCharacters": ["(", ","],
							},
							"definitionProvider": true,
							"declarationProvider": true,
							"typeDefinitionProvider": true,
							"implementationProvider": true,
							"referencesProvider": true,
							"documentHighlightProvider": true,
							"codeActionProvider": true,
							"renameProvider": { "prepareProvider": true },
							"documentSymbolProvider": true,
							"workspaceSymbolProvider": true,
							"documentFormattingProvider": true,
							"documentRangeFormattingProvider": true,
							"inlayHintProvider": true,
							"semanticTokensProvider": {
								"legend": {
									"tokenTypes": ["function", "variable"],
									"tokenModifiers": ["declaration"],
								},
								"full": { "delta": true },
							},
						}
					}),
					// `greet` declared on line 0 and called on line 1.
					"textDocument/semanticTokens/full" => json!({
						"resultId": "1",
						"data": [0, 3, 5, 0, 1, 1, 4, 5, 0, 0],
					}),
					// The call becomes a variable, against result 1 only.
					"textDocument/semanticTokens/full/delta" if params["previousResultId"] == "1" => {
						json!({
							"resultId": "2",
							"edits": [{ "start": 8, "deleteCount": 1, "data": [1] }],
						})
					},
					"shutdown" => Value::Null,
					"textDocument/completion" => json!({
						"isIncomplete": false,
						"items": [
							{
								"label": "println!",
								"kind": 3,
								"detail": "macro_rules! println",
								"insertText": "println!(\"$1\")",
								"insertTextFormat": 2,
								"data": { "id": 1 }
							},
							{
								"label": "parse",
								"kind": 2,
								"detail": "fn parse<F: FromStr>(&self) -> Result<F, F::Err>"
							}
						]
					}),
					"completionItem/resolve" => {
						let mut item = params;
						if let Some(obj) = item.as_object_mut() {
							obj.insert(
								"documentation".to_owned(),
								json!({ "kind": "markdown", "value": "Prints to stdout with a newline." }),
							);
						}
						item
					},
					"textDocument/hover" if params["position"]["line"] == 998 => json!({
						"contents": if canceled_hover { "canceled" } else { "still pending" },
					}),
					"textDocument/hover" => json!({
						"contents": {
							"kind": "markdown",
							"value": "```rust\nfn greet(name: &str) -> String\n```\nGreets a user."
						},
						"range": {
							"start": { "line": 0, "character": 3 },
							"end": { "line": 0, "character": 8 }
						}
					}),
					"textDocument/signatureHelp" => json!({
						"signatures": [{
							"label": "fn greet(name: &str, excited: bool) -> String",
							"parameters": [
								{ "label": "name: &str" },
								{ "label": "excited: bool" }
							]
						}],
						"activeSignature": 0,
						"activeParameter": 1
					}),
					"textDocument/definition" => json!([{
						"targetUri": doc_uri,
						"targetRange": {
							"start": { "line": 0, "character": 0 },
							"end": { "line": 2, "character": 1 }
						},
						"targetSelectionRange": {
							"start": { "line": 0, "character": 3 },
							"end": { "line": 0, "character": 8 }
						}
					}]),
					"textDocument/declaration"
					| "textDocument/typeDefinition"
					| "textDocument/implementation" => json!({
						"uri": doc_uri,
						"range": {
							"start": { "line": 0, "character": 3 },
							"end": { "line": 0, "character": 8 }
						}
					}),
					"textDocument/references" => json!([
						{
							"uri": doc_uri,
							"range": {
								"start": { "line": 0, "character": 3 },
								"end": { "line": 0, "character": 8 }
							}
						},
						{
							"uri": doc_uri,
							"range": {
								"start": { "line": 1, "character": 4 },
								"end": { "line": 1, "character": 9 }
							}
						}
					]),
					"textDocument/documentHighlight" => json!([{
						"range": {
							"start": { "line": 0, "character": 3 },
							"end": { "line": 0, "character": 8 }
						},
						"kind": 2
					}]),
					"textDocument/prepareRename" => json!({
						"range": {
							"start": { "line": 0, "character": 3 },
							"end": { "line": 0, "character": 8 }
						},
						"placeholder": "greet"
					}),
					"textDocument/rename" => {
						let new_name = params
							.get("newName")
							.and_then(Value::as_str)
							.unwrap_or("renamed");
						json!({
							"changes": {
								doc_uri.clone(): [
									{
										"range": {
											"start": { "line": 0, "character": 3 },
											"end": { "line": 0, "character": 8 }
										},
										"newText": new_name
									},
									{
										"range": {
											"start": { "line": 1, "character": 4 },
											"end": { "line": 1, "character": 9 }
										},
										"newText": new_name
									}
								]
							}
						})
					},
					"textDocument/codeAction" => json!([{
						"title": "Fix typo",
						"kind": "quickfix",
						"isPreferred": true,
						"edit": {
							"changes": {
								doc_uri.clone(): [{
									"range": {
										"start": { "line": 0, "character": 0 },
										"end": { "line": 0, "character": 2 }
									},
									"newText": "pub fn"
								}]
							}
						}
					}]),
					"textDocument/documentSymbol" => json!([{
						"name": "greet",
						"kind": 12,
						"range": {
							"start": { "line": 0, "character": 0 },
							"end": { "line": 2, "character": 1 }
						},
						"selectionRange": {
							"start": { "line": 0, "character": 3 },
							"end": { "line": 0, "character": 8 }
						}
					}]),
					"workspace/symbol" => json!([{
						"name": "greet",
						"kind": 12,
						"location": {
							"uri": doc_uri,
							"range": {
								"start": { "line": 0, "character": 3 },
								"end": { "line": 0, "character": 8 }
							}
						}
					}]),
					"textDocument/formatting" | "textDocument/rangeFormatting" => json!([{
						"range": {
							"start": { "line": 0, "character": 0 },
							"end": { "line": 0, "character": 0 }
						},
						"newText": "// formatted\n"
					}]),
					"textDocument/inlayHint" => json!([{
						"position": { "line": 0, "character": 12 },
						"label": ": &str",
						"kind": 1,
						"paddingLeft": false,
						"paddingRight": false
					}]),
					_ => Value::Null,
				};
				let _ = write_frame(&mut writer, &OutgoingResponse {
					jsonrpc: "2.0",
					id,
					result: Some(result),
					error: None,
				});
			},
			IncomingMessage::Notification { method, params } => match method.as_str() {
				"$/cancelRequest" => {
					if let Some(held) = held_hover.take() {
						canceled_hover = serde_json::to_value(held).unwrap() == params["id"];
					}
				},
				"textDocument/didOpen" => {
					params["textDocument"]["uri"]
						.as_str()
						.unwrap_or_default()
						.clone_into(&mut doc_uri);
					params["textDocument"]["text"]
						.as_str()
						.unwrap_or_default()
						.clone_into(&mut doc_text);
					publish_diag(&mut writer, &doc_uri, &doc_text);
				},
				"textDocument/didChange" => {
					if let Some(changes) = params["contentChanges"].as_array() {
						for ch in changes {
							if let Some(text) = ch["text"].as_str() {
								if ch.get("range").is_some() {
									doc_text.push_str(text);
								} else {
									text.clone_into(&mut doc_text);
								}
							}
						}
					}
					publish_diag(&mut writer, &doc_uri, &doc_text);
				},
				"exit" => break,
				_ => {},
			},
			IncomingMessage::Response { .. } => {},
		}
	}
}

fn publish_diag<W: std::io::Write>(writer: &mut W, uri: &str, text: &str) {
	let diags = if text.contains("ERR") {
		json!([{
			"range": {
				"start": { "line": 0, "character": 0 },
				"end": { "line": 0, "character": 3 }
			},
			"severity": 1,
			"source": "mock",
			"message": "found ERR marker"
		}])
	} else {
		json!([{
			"range": {
				"start": { "line": 0, "character": 3 },
				"end": { "line": 0, "character": 8 }
			},
			"severity": 2,
			"source": "mock",
			"message": if text.contains("// LIVE") { "edited during startup" } else { "unused function greet" }
		}])
	};
	let _ = write_frame(writer, &OutgoingNotification {
		jsonrpc: "2.0",
		method:  "textDocument/publishDiagnostics",
		params:  Some(json!({ "uri": uri, "diagnostics": diags })),
	});
}

fn run_tests() {
	tracing::subscriber::set_global_default(StartLog).unwrap();
	let exe = std::env::current_exe().expect("current_exe");
	let dir = std::env::temp_dir().join(format!("stencil-lsp-integ-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
	let file = dir.join("main.rs");
	let initial = "fn greet() {\n    greet();\n}\n";
	std::fs::write(&file, initial).unwrap();

	// 1. Default config MUST be disabled and spawn zero servers.
	let default_cfg = LspConfig::default();
	assert!(!default_cfg.enabled, "LSP must be default OFF");
	// An empty host search path makes installed-server discovery independent
	// of the developer's machine. The explicit test command is absolute.
	let mgr = LspManager::with_host_env(default_cfg, test_env);
	mgr.did_open(file.clone(), 1, Rope::from(initial));
	assert!(mgr.client_for(&file).is_none(), "no server may spawn when LSP is disabled");
	assert!(mgr.events().try_recv().is_err(), "no events emitted when disabled");

	// 2. Enable LSP with our mock server override: must immediately start &
	//    attach open doc!
	let mut enabled_cfg = LspConfig { enabled: true, ..LspConfig::default() };
	mgr.set_config(enabled_cfg.clone());
	let missing = await_status(&mgr, &file, |s| matches!(s, ServerStatus::Error(_)));
	assert!(matches!(&missing.status, ServerStatus::Error(msg) if msg.contains("rust-analyzer")));
	assert_eq!(missing.workspace, dir);
	let options = json!({"cargo": {"features": ["extra"], "allTargets": false}});
	enabled_cfg.servers.insert(
		"rust".to_owned(),
		serde_json::from_value(json!({
			"command": exe,
			"args": ["--mock-server"],
			"initialization_options": options,
		}))
		.unwrap(),
	);
	mgr.set_config(enabled_cfg.clone());

	// Wait for Ready status and initial published diagnostics.
	let mut saw_ready = false;
	let mut saw_diag = false;
	let deadline = std::time::Instant::now() + Duration::from_secs(10);
	while !(saw_ready && saw_diag) && std::time::Instant::now() < deadline {
		if let Ok(ev) = mgr.events().recv_timeout(Duration::from_millis(200)) {
			match ev {
				ManagerEvent::Status {
					path,
					info: DocumentStatus { status: ServerStatus::Ready, capabilities, .. },
				} => {
					assert_eq!(path, file);
					let caps = capabilities.expect("capabilities on Ready");
					assert!(caps.incremental_sync);
					assert!(caps.completion);
					assert!(caps.completion_resolve);
					assert!(caps.hover);
					assert!(caps.inlay_hint);
					saw_ready = true;
				},
				ManagerEvent::Diagnostics { path, diagnostics } => {
					assert_eq!(path, file);
					assert_eq!(diagnostics.len(), 1);
					assert_eq!(diagnostics[0].message, "unused function greet");
					saw_diag = true;
				},
				_ => {},
			}
		}
	}
	assert!(saw_ready, "expected server Ready event");
	assert!(saw_diag, "expected initial publishDiagnostics");

	let process = mgr.client_for(&file).expect("ready client");
	let (_, answer) = process
		.send_request("fixture/initializationOptions", None)
		.unwrap();
	assert_eq!(
		answer
			.recv_timeout(Duration::from_secs(5))
			.unwrap()
			.unwrap(),
		options
	);
	let client = process.queries(None);

	// 3. Completion + completionItem/resolve.
	let comp = client
		.completion(
			&file,
			Position::new(1, 4),
			Some(CompletionContext {
				trigger_kind:      CompletionTriggerKind::Invoked,
				trigger_character: None,
			}),
		)
		.expect("completion");
	assert_eq!(comp.items.len(), 2);
	let resolved = client.completion_resolve(&comp.items[0]).expect("resolve");
	assert!(resolved.documentation.is_some());

	// 4. Hover.
	let hover = client
		.hover(&file, Position::new(0, 4))
		.expect("hover")
		.expect("some hover");
	assert!(hover.contents.to_markdown().contains("fn greet"));

	// 5. Signature Help.
	let sig = client
		.signature_help(&file, Position::new(1, 10))
		.expect("sig")
		.expect("some sig");
	assert_eq!(sig.active_parameter, Some(1));

	// 6. Definition, References, DocumentHighlight.
	let defs = client.definition(&file, Position::new(1, 5)).expect("def");
	assert_eq!(defs[0].uri, stencil_lsp::uri::path_to_uri(&file));
	assert_eq!(defs[0].range, Range::new(Position::new(0, 3), Position::new(0, 8)));
	let refs = client
		.references(&file, Position::new(0, 4), true)
		.expect("refs");
	assert_eq!(refs.len(), 2);
	let hl = client
		.document_highlight(&file, Position::new(0, 4))
		.expect("hl");
	assert_eq!(hl.len(), 1);

	// 7. PrepareRename + Rename + WorkspaceEdit → ChangeSet roundtrip.
	let prep = client
		.prepare_rename(&file, Position::new(0, 4))
		.expect("prep");
	assert!(prep.is_some());
	let edit = client
		.rename(&file, Position::new(0, 4), "hello")
		.expect("rename")
		.expect("workspace edit");
	let by_uri = edit.file_edits();
	assert_eq!(by_uri.len(), 1);
	let rope = Rope::from(initial);
	let cs = text_edits_to_changeset(&rope, by_uri.values().next().unwrap());
	let mut renamed = rope;
	cs.apply(&mut renamed);
	assert_eq!(renamed.to_string(), "fn hello() {\n    hello();\n}\n");

	// 8. Code actions, document symbols, workspace symbols, formatting, inlay
	//    hints.
	let actions = client
		.code_action(&file, Range::new(Position::new(0, 0), Position::new(0, 5)), &[])
		.expect("code actions");
	assert_eq!(actions.len(), 1);
	let syms = client.document_symbol(&file).expect("doc symbols");
	assert!(syms.is_some());
	let wsyms = client.workspace_symbol("greet").expect("workspace symbols");
	assert_eq!(wsyms.len(), 1);
	let fmt = client
		.formatting(&file, &FormattingOptions {
			tab_size:                 4,
			insert_spaces:            false,
			trim_trailing_whitespace: Some(true),
			insert_final_newline:     Some(true),
		})
		.expect("format");
	assert_eq!(fmt.len(), 1);
	let hints = client
		.inlay_hint(&file, Range::new(Position::new(0, 0), Position::new(2, 1)))
		.expect("inlay hints");
	assert_eq!(hints.len(), 1);
	assert_eq!(hints[0].label.text(), ": &str");

	// 8b. Semantic tokens: a whole result, then a delta edit of it.
	let rope = Rope::from(initial);
	let caps = process.capabilities();
	assert!(caps.semantic_tokens);
	let named = |r: &stencil_lsp::semantic::SemanticTokens| -> Vec<(String, String)> {
		r.tokens
			.iter()
			.map(|t| (initial[t.bytes.clone()].to_owned(), r.types[t.ty as usize].clone()))
			.collect()
	};
	let full = client
		.semantic_tokens(&file, &rope, 0..rope.len())
		.expect("semantic tokens");
	assert_eq!(named(&full), [
		("greet".to_owned(), "function".to_owned()),
		("greet".to_owned(), "function".to_owned()),
	]);
	let delta = client
		.semantic_tokens(&file, &rope, 0..rope.len())
		.expect("semantic tokens delta");
	assert_eq!(named(&delta)[1], ("greet".to_owned(), "variable".to_owned()));
	// Only the asked lines are decoded.
	let line1 = rope.line_to_byte(1);
	let tail = client
		.semantic_tokens(&file, &rope, line1..line1 + 1)
		.expect("semantic tokens of line 1");
	assert_eq!(tail.tokens.len(), 1);
	assert_eq!(tail.tokens[0].bytes.start, line1 + 4);

	// 9. Incremental didChange updates diagnostics.
	let before = Rope::from(initial);
	let change = ChangeSet::from_edits(before.len(), vec![(0..0, Arc::from("// ERR\n"))]).unwrap();
	let mut after = before.clone();
	change.apply(&mut after);
	mgr.did_change(&file, 2, &before, &change, after);
	let mut saw_err_diag = false;
	let deadline = std::time::Instant::now() + Duration::from_secs(5);
	while !saw_err_diag && std::time::Instant::now() < deadline {
		if let Ok(ManagerEvent::Diagnostics { diagnostics, .. }) =
			mgr.events().recv_timeout(Duration::from_millis(200))
			&& diagnostics.iter().any(|d| d.message == "found ERR marker")
		{
			saw_err_diag = true;
		}
	}
	assert!(saw_err_diag, "expected updated diagnostics after didChange");

	// 10. Toggle OFF: shuts down servers and clears diagnostics!
	mgr.set_config(LspConfig { enabled: false, ..enabled_cfg.clone() });
	assert!(mgr.client_for(&file).is_none());
	let mut saw_cleared = false;
	let deadline = std::time::Instant::now() + Duration::from_secs(5);
	while !saw_cleared && std::time::Instant::now() < deadline {
		if let Ok(ManagerEvent::Diagnostics { diagnostics, .. }) =
			mgr.events().recv_timeout(Duration::from_millis(200))
			&& diagnostics.is_empty()
		{
			saw_cleared = true;
		}
	}
	assert!(saw_cleared, "toggling LSP off must clear diagnostics");

	// 11. Toggle back ON: re-spawns server and re-opens tracked file!
	let ts_override = enabled_cfg.servers["rust"].clone();
	enabled_cfg.servers.insert("vtsls".to_owned(), ts_override);
	let (entered, waiting) = flume::bounded(1);
	let (release, latch) = flume::bounded(1);
	*SEARCH_GATE.lock() = Some((entered, latch));
	mgr.set_config(enabled_cfg.clone());
	waiting.recv_timeout(Duration::from_secs(5)).unwrap();
	let before = Rope::from(format!("// ERR\n{initial}").as_str());
	let change = ChangeSet::from_edits(before.len(), vec![(3..6, Arc::from("LIVE"))]).unwrap();
	let mut after = before.clone();
	change.apply(&mut after);
	mgr.did_change(&file, 3, &before, &change, after);
	release.send(()).unwrap();
	await_status(&mgr, &file, |s| matches!(s, ServerStatus::Ready));
	let event = mgr.events().recv_timeout(Duration::from_secs(5)).unwrap();
	assert!(
		matches!(event, ManagerEvent::Diagnostics { path, diagnostics } if path == file && diagnostics[0].message == "edited during startup")
	);
	let rust = mgr.client_for(&file).unwrap();

	// A handshake failure in another workspace is retained, including the
	// server's error. Opening its second language must not launch again.
	let web = dir.join("web");
	let src = web.join("src");
	std::fs::create_dir_all(&src).unwrap();
	std::fs::write(web.join("package.json"), "{}").unwrap();
	std::fs::write(web.join("fail-initialize"), "").unwrap();
	let ts = src.join("main.ts");
	let js = src.join("util.js");
	mgr.did_open(ts.clone(), 1, Rope::from("const x = 1"));
	let failed = await_status(&mgr, &ts, |s| matches!(s, ServerStatus::Error(_)));
	assert!(
		matches!(&failed.status, ServerStatus::Error(msg) if msg.contains("workspace unavailable"))
	);
	assert_eq!(failed.workspace, web);
	std::fs::remove_file(web.join("fail-initialize")).unwrap();
	mgr.did_open(js.clone(), 1, Rope::from("const y = 2"));
	assert_eq!(mgr.status_for(&js).unwrap().status, failed.status);
	assert_eq!(mgr.status_for(&js).unwrap().language, "javascript");
	assert!(!mgr.restart(Some(&dir.join("not-open.rs"))));
	assert!(Arc::ptr_eq(&rust, &mgr.client_for(&file).unwrap()));

	// Retrying either document recovers both, without disturbing Rust.
	assert!(mgr.restart(Some(&js)));
	await_status(&mgr, &ts, |s| matches!(s, ServerStatus::Ready));
	assert!(Arc::ptr_eq(&mgr.client_for(&js).unwrap(), &mgr.client_for(&ts).unwrap()));
	assert!(Arc::ptr_eq(&rust, &mgr.client_for(&file).unwrap()));
	let info = mgr.status_for(&js).unwrap();
	assert_eq!(
		(info.server.as_str(), info.language.as_str(), info.workspace.as_path()),
		("vtsls", "javascript", web.as_path())
	);

	// Cancel after the process has received the request, not just before
	// it gets dispatched. The next hover sees the matching JSON-RPC cancel.
	std::thread::scope(|scope| {
		let (alive, stop) = flume::bounded(0);
		let server = &rust;
		let path = file.as_path();
		let slow = Builder::new("lsp-test-hover", Qos::User)
			.spawn_scoped(scope, move || {
				server
					.queries(Some(&stop))
					.hover(path, Position::new(999, 0))
			})
			.unwrap();
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			let event = mgr
				.events()
				.recv_timeout(deadline.saturating_duration_since(Instant::now()))
				.unwrap();
			if matches!(event, ManagerEvent::Diagnostics { path, diagnostics } if path == file && diagnostics.is_empty())
			{
				break;
			}
		}
		drop(alive);
		assert!(matches!(slow.join().unwrap(), Err(stencil_lsp::LspError::Canceled)));
		let ack = rust
			.queries(None)
			.hover(&file, Position::new(998, 0))
			.unwrap()
			.unwrap();
		assert_eq!(ack.contents.to_markdown(), "canceled");
	});

	// An initialized process that exits is replaced; the current text is
	// opened on the replacement before it becomes queryable.
	let (_, answer) = rust.send_request("fixture/crash", None).unwrap();
	assert!(matches!(
		answer.recv_timeout(Duration::from_secs(5)).unwrap(),
		Err(stencil_lsp::LspError::Closed)
	));
	await_status(&mgr, &file, |s| matches!(s, ServerStatus::Ready));
	assert!(!Arc::ptr_eq(&rust, &mgr.client_for(&file).unwrap()));
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		let event = mgr
			.events()
			.recv_timeout(deadline.saturating_duration_since(Instant::now()))
			.unwrap();
		if matches!(event, ManagerEvent::Diagnostics { path, diagnostics } if path == file && diagnostics.iter().any(|d| d.message == "edited during startup"))
		{
			break;
		}
	}
	mgr.shutdown_all();

	// Typst documents map to `typst`, resolve multi-file roots at `typst.toml`,
	// try built-in `tinymist`, and start when overridden for `typst`.
	let typst_root = dir.join("paper");
	let typst_chapter = typst_root.join("chapters/intro.typ");
	std::fs::create_dir_all(typst_chapter.parent().unwrap()).unwrap();
	std::fs::write(typst_root.join("typst.toml"), "[package]\nname = \"paper\"\n").unwrap();
	std::fs::write(&typst_chapter, "= Introduction\n").unwrap();
	let mut typst_cfg = LspConfig { enabled: true, ..LspConfig::default() };
	let typst_mgr = LspManager::with_host_env(typst_cfg.clone(), test_env);
	typst_mgr.did_open(typst_chapter.clone(), 1, Rope::from("= Introduction\n"));
	let missing = await_status(&typst_mgr, &typst_chapter, |s| matches!(s, ServerStatus::Error(_)));
	assert!(matches!(&missing.status, ServerStatus::Error(msg) if msg.contains("tinymist")));
	assert_eq!(
		(missing.language.as_str(), missing.workspace.as_path()),
		("typst", typst_root.as_path())
	);
	typst_cfg.servers.insert(
		"typst".to_owned(),
		serde_json::from_value(json!({
			"command": exe,
			"args": ["--mock-server"],
		}))
		.unwrap(),
	);
	typst_mgr.set_config(typst_cfg);
	let ready = await_status(&typst_mgr, &typst_chapter, |s| matches!(s, ServerStatus::Ready));
	assert_eq!(
		(ready.language.as_str(), ready.workspace.as_path()),
		("typst", typst_root.as_path())
	);
	assert!(typst_mgr.client_for(&typst_chapter).is_some());
	typst_mgr.shutdown_all();

	warm_servers(enabled_cfg.clone(), &file, &ts, initial);
	transient_queries(LspConfig { idle_timeout_secs: 0, ..enabled_cfg }, &file, initial);
	repeated_start_failures(&dir, &exe);
	let _ = std::fs::remove_dir_all(&dir);
}

/// Closing a server's last document forgets its failure, so every open looks
/// for the program again. Only news about it is worth a warning.
fn repeated_start_failures(dir: &Path, exe: &Path) {
	let workspace = dir.join("late");
	std::fs::create_dir_all(&workspace).unwrap();
	std::fs::write(workspace.join("package.json"), "{}").unwrap();
	let refuse = workspace.join("fail-initialize");
	let file = workspace.join("main.ts");
	let program = dir.join(format!("late-server{}", std::env::consts::EXE_SUFFIX));
	let mut cfg = LspConfig { enabled: true, idle_timeout_secs: 0, ..LspConfig::default() };
	cfg.servers.insert(
		"vtsls".to_owned(),
		serde_json::from_value(json!({ "command": program, "args": ["--mock-server"] })).unwrap(),
	);
	let mgr = LspManager::with_host_env(cfg, test_env);
	// Opens and closes the file; its server must fail with `error` each time.
	let fail = |error: &str| {
		mgr.did_open(file.clone(), 1, Rope::from("const x = 1"));
		let failed = await_status(&mgr, &file, |s| !matches!(s, ServerStatus::Starting));
		assert!(
			matches!(&failed.status, ServerStatus::Error(msg) if msg.contains(error)),
			"{:?}",
			failed.status
		);
		mgr.did_close(&file);
		let logged = failed_starts();
		assert_eq!(logged.len(), 1, "{logged:?}");
		assert!(logged[0].1.contains(error), "{logged:?}");
		logged[0].0
	};
	failed_starts();
	assert_eq!([(); 3].map(|()| fail("not found")), [Level::WARN, Level::DEBUG, Level::DEBUG]);

	// The installed program is found on the next open; its own error is new.
	std::fs::write(&refuse, "").unwrap();
	std::fs::copy(exe, &program).unwrap();
	assert_eq!([(); 2].map(|()| fail("workspace unavailable")), [Level::WARN, Level::DEBUG]);

	// A successful run makes the same error news again.
	std::fs::remove_file(&refuse).unwrap();
	mgr.did_open(file.clone(), 1, Rope::from("const x = 1"));
	await_status(&mgr, &file, |s| matches!(s, ServerStatus::Ready));
	mgr.did_close(&file);
	std::fs::write(&refuse, "").unwrap();
	assert_eq!([(); 2].map(|()| fail("workspace unavailable")), [Level::WARN, Level::DEBUG]);
	mgr.shutdown_all();
}

fn warm_servers(cfg: LspConfig, file: &Path, other: &Path, initial: &str) {
	let mgr = LspManager::with_host_env(cfg, test_env);
	let lease = mgr
		.transient_open(file.to_owned(), Rope::from(initial))
		.unwrap();
	await_status(&mgr, file, |s| matches!(s, ServerStatus::Ready));
	let rust = mgr.client_for(file).unwrap();
	mgr.did_open(other.to_owned(), 1, Rope::from("const x = 1"));
	await_status(&mgr, other, |s| matches!(s, ServerStatus::Ready));
	let web = mgr.client_for(other).unwrap();

	// An unanswered request observes transport closure even after the last
	// document (and its status) is gone.
	let held = Some(json!({ "position": { "line": 999 } }));
	let (_, web_closed) = web
		.send_request("textDocument/hover", held.clone())
		.unwrap();
	drop(lease);
	// Each timer holds a weak reference. Leaving the web server idle keeps
	// the same timer alive across the Rust open/close cycles.
	let workers = Arc::weak_count(&mgr);
	mgr.did_close(other);
	mgr.did_open(file.to_owned(), 1, Rope::from(initial));
	assert!(Arc::ptr_eq(&rust, &mgr.client_for(file).unwrap()));
	for version in 2..34 {
		mgr.did_close(file);
		mgr.did_open(file.to_owned(), version, Rope::from(initial));
		assert!(Arc::ptr_eq(&rust, &mgr.client_for(file).unwrap()));
		assert_eq!(Arc::weak_count(&mgr), workers);
	}
	mgr.did_open(other.to_owned(), 2, Rope::from("const x = 2"));
	assert!(Arc::ptr_eq(&web, &mgr.client_for(other).unwrap()));
	let start = Instant::now();
	mgr.did_close(other);
	mgr.set_config(LspConfig { idle_timeout_secs: 1, ..mgr.config() });
	assert!(matches!(
		web_closed.recv_timeout(Duration::from_secs(10)).unwrap(),
		Err(stencil_lsp::LspError::Closed)
	));
	assert!(start.elapsed() >= Duration::from_secs(1));
	assert!(Arc::ptr_eq(&rust, &mgr.client_for(file).unwrap()));

	let (_, rust_closed) = rust.send_request("textDocument/hover", held).unwrap();
	let start = Instant::now();
	mgr.did_close(file);
	assert!(matches!(
		rust_closed.recv_timeout(Duration::from_secs(10)).unwrap(),
		Err(stencil_lsp::LspError::Closed)
	));
	assert!(start.elapsed() >= Duration::from_secs(1));
}

fn transient_queries(cfg: LspConfig, file: &Path, initial: &str) {
	let mgr = LspManager::with_host_env(cfg, test_env);
	let (entered, waiting) = flume::bounded(1);
	let (release, latch) = flume::bounded(1);
	*SEARCH_GATE.lock() = Some((entered, latch));
	let (_alive, stop) = flume::bounded(0);
	let lease = mgr
		.transient_open(file.to_owned(), Rope::from(initial))
		.unwrap();
	waiting.recv_timeout(Duration::from_secs(5)).unwrap();
	let (cancel, canceled) = flume::bounded(1);
	cancel.send(()).unwrap();
	let deadline = Instant::now() + Duration::from_secs(5);
	assert!(matches!(
		mgr.wait_client(file, deadline, &canceled, |_, _| ()),
		Err(stencil_lsp::LspError::Canceled)
	));
	assert!(matches!(
		mgr.wait_client(file, Instant::now(), &stop, |_, _| ()),
		Err(stencil_lsp::LspError::Timeout)
	));
	mgr.did_open(file.to_owned(), 1, Rope::from("fn live() {}"));
	release.send(()).unwrap();
	let client = mgr
		.wait_client(file, deadline, &stop, |client, text| {
			assert_eq!(text.to_string(), "fn live() {}");
			Arc::clone(client)
		})
		.unwrap();
	let defs = client
		.queries(Some(&stop))
		.definition(file, Position::new(0, 4))
		.unwrap();
	assert_eq!(defs[0].range, Range::new(Position::new(0, 3), Position::new(0, 8)));
	let second = mgr
		.transient_open(file.to_owned(), Rope::from(initial))
		.unwrap();
	mgr.did_close(file);
	drop(second);
	assert_eq!(mgr.doc_text(file).unwrap().to_string(), "fn live() {}");
	assert!(Arc::ptr_eq(&client, &mgr.client_for(file).unwrap()));
	drop(lease);
	assert!(mgr.doc_text(file).is_none());
	mgr.did_open(file.to_owned(), 2, Rope::from(initial));
	let next = mgr
		.wait_client(file, Instant::now() + Duration::from_secs(5), &stop, |c, _| Arc::clone(c))
		.unwrap();
	assert!(!Arc::ptr_eq(&client, &next));
	mgr.shutdown_all();
}

fn await_status(
	mgr: &LspManager,
	path: &Path,
	accept: impl Fn(&ServerStatus) -> bool,
) -> DocumentStatus {
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		let event = mgr
			.events()
			.recv_timeout(deadline.saturating_duration_since(Instant::now()))
			.expect("expected a document status transition");
		if let ManagerEvent::Status { path: p, info } = event
			&& p == path
			&& accept(&info.status)
		{
			return info;
		}
	}
}
