//! Conformance fixtures (`tests/fixtures/tsp/*.json`, expectations generated
//! by omp's reference applier), property tests and screen-level behavior of
//! TSP surfaces.

use std::{collections::HashMap, path::Path};

use serde_json::{Value, json};

use crate::{
	Config, DecodedChunk, FrozenSurfaceArchive, FrozenSurfaceHeader, LiveQuery, ProgramFeatures,
	Screen, ScrollBy, StandIn, Surface, SurfaceBlind, SurfaceEnv, SurfaceId, SurfaceState,
	surface::{Document, EpochId, Kind, Node},
};

/// `ESC _ tsp;<verb>[;<params>];<body> ESC \`.
fn apc(verb: &str, params: &str, body: &[u8]) -> Vec<u8> {
	let mut out = b"\x1b_tsp;".to_vec();
	out.extend_from_slice(verb.as_bytes());
	if !params.is_empty() {
		out.push(b';');
		out.extend_from_slice(params.as_bytes());
	}
	out.push(b';');
	out.extend_from_slice(body);
	out.extend_from_slice(b"\x1b\\");
	out
}

/// A JSON message.
fn msg(verb: &str, body: &Value) -> Vec<u8> {
	apc(verb, "", body.to_string().as_bytes())
}

/// `body` as `verb` chunks of `size` bytes, chunk id `id`.
fn chunks(verb: &str, id: &str, body: &[u8], size: usize) -> Vec<u8> {
	let pieces: Vec<&[u8]> = body.chunks(size.max(1)).collect();
	let mut out = Vec::new();
	for (i, piece) in pieces.iter().enumerate() {
		let params = if i + 1 < pieces.len() {
			format!("c={id};m=1")
		} else {
			format!("c={id}")
		};
		out.extend(apc(verb, &params, piece));
	}
	out
}

/// The TSP messages in `bytes` as (verb, JSON body).
fn messages(bytes: &[u8]) -> Vec<(String, Value)> {
	let text = String::from_utf8_lossy(bytes);
	text
		.split("\x1b_tsp;")
		.skip(1)
		.filter_map(|m| {
			let m = m.split("\x1b\\").next()?;
			let (verb, body) = m.split_once(';')?;
			Some((verb.to_owned(), serde_json::from_str(body).ok()?))
		})
		.collect()
}

/// A screen with surfaces on.
fn screen(cols: u16, rows: u16, scrollback: usize, budget: usize) -> Screen {
	let config = Config {
		surfaces: true,
		scrollback_lines: scrollback,
		surface_budget: budget,
		..Config::default()
	};
	Screen::with_config(cols, rows, config)
}

/// The sorted settled ids of `doc`.
fn settled(doc: &Document) -> Vec<String> {
	let mut out: Vec<String> = doc.settled_ids().iter().map(|id| id.to_string()).collect();
	out.sort();
	out
}

/// Runs one fixture file, returning a description of every mismatch.
fn run_fixture(path: &Path) -> Vec<String> {
	let fixture: Value =
		serde_json::from_str(&std::fs::read_to_string(path).expect("readable")).expect("json");
	let config = &fixture["config"];
	let num = |key: &str, default: u64| config.get(key).and_then(Value::as_u64).unwrap_or(default);
	let cols = u16::try_from(num("cols", 40)).expect("cols");
	let rows = u16::try_from(num("rows", 5)).expect("rows");
	let scrollback = usize::try_from(num("scrollback", 100)).expect("scrollback");
	let budget = usize::try_from(num("budget", u64::try_from(crate::SURFACE_BUDGET).expect("fits")))
		.expect("budget");
	let mut s = screen(cols, rows, scrollback, budget);
	let mut problems = Vec::new();
	let mut replies = Vec::new();
	match fixture.get("open") {
		Some(Value::Bool(false)) => {},
		Some(open) => s.feed(&msg("o", open)),
		None => s.feed(&msg("o", &json!({"id": "s1", "mode": "inline"}))),
	}
	for (n, step) in fixture["steps"]
		.as_array()
		.expect("steps")
		.iter()
		.enumerate()
	{
		if let Some(frame) = step.get("frame") {
			let body = frame.to_string();
			match step.get("chunk").and_then(Value::as_u64) {
				Some(size) => s.feed(&chunks(
					"f",
					&format!("k{n}"),
					body.as_bytes(),
					usize::try_from(size).expect("size"),
				)),
				None => s.feed(&apc("f", "", body.as_bytes())),
			}
		} else if let Some(raw) = step.get("raw").and_then(Value::as_str) {
			s.feed(raw.as_bytes());
		} else if let Some(bytes) = step.get("bytes").and_then(Value::as_str) {
			s.feed(bytes.as_bytes());
		} else if let Some(open) = step.get("open") {
			s.feed(&msg("o", open));
		} else if let Some(close) = step.get("close") {
			s.feed(&msg("x", close));
		} else if let Some(id) = step.get("adopt") {
			s.feed(&msg("o", &json!({"id": id, "adopt": true})));
		} else if let Some(now) = step.get("tick").and_then(Value::as_u64) {
			s.set_surface_clock(now);
		} else if step.get("snapshot").is_some() {
			replies.extend(s.take_replies());
			let (screen_bytes, history) = (s.save(), s.save_history());
			let config = Config {
				surfaces: true,
				scrollback_lines: scrollback,
				surface_budget: budget,
				..Config::default()
			};
			let mut copy = Screen::restore(&screen_bytes, config).expect("restores");
			copy.restore_history(&history).expect("restores history");
			copy.set_surface_clock(s.surfaces().clock());
			if copy.save() != screen_bytes {
				problems.push("snapshot → replay → snapshot is not byte-equal".into());
			}
			s = copy;
		}
		replies.extend(s.take_replies());
	}
	let expect = &fixture["expect"];
	let surface = s.surfaces().iter().rev().find(|x| x.id() == "s1");
	let doc = surface.map_or(Value::Null, |x| x.doc().to_wire());
	if doc != expect["doc"] {
		problems.push(format!("doc:\n  got  {doc}\n  want {}", expect["doc"]));
	}
	let events: Vec<Value> = messages(&replies)
		.into_iter()
		.filter(|(v, _)| v == "e")
		.map(|(_, e)| e)
		.collect();
	let errors: Vec<Value> = events
		.iter()
		.filter(|e| e.get("op").is_some())
		.map(|e| json!({"s": e["s"], "op": e["op"], "msg": e["msg"]}))
		.collect();
	if Value::Array(errors.clone()) != expect["errors"] {
		problems.push(format!(
			"errors:\n  got  {}\n  want {}",
			Value::Array(errors),
			expect["errors"]
		));
	}
	let others: Vec<Value> = events
		.into_iter()
		.filter(|e| e.get("op").is_none())
		.collect();
	let want_events = expect.get("events").cloned().unwrap_or_else(|| json!([]));
	if Value::Array(others.clone()) != want_events {
		problems.push(format!("events:\n  got  {}\n  want {want_events}", Value::Array(others)));
	}
	if let Some(surface) = surface {
		let got = json!(settled(surface.doc()));
		if got != expect["settled"] {
			problems.push(format!("settled: got {got}, want {}", expect["settled"]));
		}
		if json!(surface.doc().focus()) != expect["focus"] {
			problems.push(format!("focus: got {:?}, want {}", surface.doc().focus(), expect["focus"]));
		}
		if json!(surface.doc().suspended()) != expect["suspended"] {
			problems.push(format!(
				"suspended: got {}, want {}",
				surface.doc().suspended(),
				expect["suspended"]
			));
		}
	}
	if let Some(want) = expect.get("state") {
		let got = surface.map_or(Value::Null, |x| {
			json!(match x.state() {
				SurfaceState::Live => "live",
				SurfaceState::Suspended => "suspended",
				SurfaceState::Closed => "closed",
				SurfaceState::Hibernated => "hibernated",
			})
		});
		if &got != want {
			problems.push(format!("state: got {got}, want {want}"));
		}
	}
	if let Some(want) = expect.get("anchor").and_then(Value::as_str) {
		let key = surface.map(crate::Surface::key);
		let row = s
			.anchors()
			.into_iter()
			.find(|(_, k)| Some(*k) == key)
			.map(|(row, _)| row);
		let got = match row {
			Some(row) if row < 0 => "history",
			Some(_) => "grid",
			None => "none",
		};
		if got != want {
			problems.push(format!("anchor: got {got}, want {want}"));
		}
	}
	if let Some(want) = expect.get("surfaces").and_then(Value::as_u64) {
		let got = u64::try_from(s.surfaces().len()).expect("fits");
		if got != want {
			problems.push(format!("surfaces: got {got}, want {want}"));
		}
	}
	problems
}

#[test]
fn conformance_fixtures_match_the_reference_applier() {
	let dir = Path::new("tests/fixtures/tsp");
	let mut paths: Vec<_> = std::fs::read_dir(dir)
		.expect("fixture dir")
		.map(|e| e.expect("entry").path())
		.filter(|p| p.extension().is_some_and(|e| e == "json"))
		.collect();
	paths.sort();
	assert!(paths.len() >= 20, "fixtures missing from {}", dir.display());
	let failures: Vec<String> = paths
		.iter()
		.filter_map(|path| {
			let problems = run_fixture(path);
			let name = path
				.file_name()
				.map_or_default(|n| n.to_string_lossy().into_owned());
			(!problems.is_empty()).then(|| format!("{name}:\n{}", problems.join("\n")))
		})
		.collect();
	assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// A small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
	fn next(&mut self) -> u64 {
		self.0 ^= self.0 >> 12;
		self.0 ^= self.0 << 25;
		self.0 ^= self.0 >> 27;
		self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
	}

	fn below(&mut self, n: usize) -> usize {
		usize::try_from(self.next() % u64::try_from(n).expect("fits")).expect("fits")
	}

	fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
		&items[self.below(items.len())]
	}
}

/// Ids random ops draw from.
const IDS: [&str; 9] = ["s1", "main", "dock", "a", "b", "c", "d", "e", "é😀"];

/// A random op, well-formed most of the time.
fn random_op(rng: &mut Rng) -> Value {
	let any_id = |rng: &mut Rng| -> Value {
		match rng.below(12) {
			0 => Value::Null,
			1 => json!(5),
			_ => json!(*rng.pick(&IDS)),
		}
	};
	let kinds = ["col", "text", "md", "editor", "card", "badge", "bogus"];
	match rng.below(13) {
		0..=2 => {
			let id = any_id(rng);
			let child = json!({"id": format!("{}x", id.as_str().unwrap_or("n")), "k": "text", "p": {"text": "c"}});
			let node = if rng.below(8) == 0 {
				json!({"id": any_id(rng), "k": *rng.pick(&kinds)})
			} else {
				json!({"id": id, "k": *rng.pick(&kinds), "p": {"text": "t", "age": 5, "n": null}, "c": [child]})
			};
			let before = if rng.below(3) == 0 {
				any_id(rng)
			} else {
				Value::Null
			};
			json!(["add", id, any_id(rng), before, node])
		},
		3 => json!(["set", any_id(rng), {"tone": "error", "text": null, "k": rng.below(5)}]),
		4 => json!(["text", any_id(rng), *rng.pick(&["append", "replace", "bad"]), "héllo 😀"]),
		5 => {
			let at = i64::try_from(rng.below(12)).expect("fits") - 2;
			let del = i64::try_from(rng.below(6)).expect("fits");
			json!(["splice", any_id(rng), at, del, "✓"])
		},
		6 => json!([
			"move",
			any_id(rng),
			any_id(rng),
			if rng.below(2) == 0 {
				Value::Null
			} else {
				any_id(rng)
			}
		]),
		7 => json!(["del", any_id(rng)]),
		8 => json!(["settle", any_id(rng)]),
		9 => json!(["focus", any_id(rng)]),
		10 => json!([
			*rng.pick(&["reveal", "scroll"]),
			any_id(rng),
			*rng.pick(&["end", "page-up", "sideways"])
		]),
		11 => json!([*rng.pick(&["suspend", "resume", "bogus"])]),
		_ => rng
			.pick(&[json!({}), json!("add"), json!([]), json!(7)])
			.clone(),
	}
}

/// A random frame for `s1` after the regions exist.
fn random_frame(rng: &mut Rng, seq: u64) -> Value {
	let count = 1 + rng.below(8);
	let ops: Vec<Value> = (0..count).map(|_| random_op(rng)).collect();
	json!({"sf": "s1", "s": seq, "ops": ops})
}

/// The regions frame every property run starts with.
fn regions() -> Value {
	json!({"sf": "s1", "s": 0, "ops": [
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col"}],
	]})
}

/// The document of `s1`'s newest surface.
fn doc_of(s: &Screen) -> &Document {
	s.surfaces()
		.iter()
		.rev()
		.find(|x| x.id() == "s1")
		.expect("s1")
		.doc()
}

#[test]
fn random_op_streams_never_panic_and_keep_the_tree_consistent() {
	for seed in 1..40_u64 {
		let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
		let mut s = screen(30, 6, 50, 1 << 16);
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&msg("f", &regions()));
		for seq in 1..60 {
			s.feed(&msg("f", &random_frame(&mut rng, seq)));
			if rng.below(10) == 0 {
				s.feed(b"output\r\n");
			}
			if let Some(surface) = s.surfaces().iter().rev().find(|x| x.id() == "s1") {
				surface.doc().check();
			}
		}
		drop(s.take_replies());
	}
}

#[test]
fn blocking_overlays_follow_roles_visibility_and_subtree_removal() {
	let mut doc = Document::new("s1");
	let apply = |doc: &mut Document, ops: Value, shown: bool| {
		assert!(doc.apply_frame(ops.as_array().expect("ops"), 0).is_empty());
		doc.check();
		assert_eq!(doc.has_blocking_overlay(), shown, "{ops}");
	};
	apply(
		&mut doc,
		json!([
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "turn", "k": "col", "p": {
					"hovercard": {"k": "text", "p": {"role": "omp.overlay.ask"}}
				}, "c": [{"id": "item", "k": "text", "p": {"role": "omp.overlay.spotlight"}}]}
			]}],
			["add", "layer", "s1", null, {"id": "layer", "k": "col", "p": {"hidden": true}}]
		]),
		false,
	);
	apply(&mut doc, json!([["set", "item", {"role": "omp.overlay.ask.question"}]]), true);
	apply(
		&mut doc,
		json!([
			["add", "stream", "main", null, {"id": "stream", "k": "text"}],
			["text", "stream", "append", "more"]
		]),
		true,
	);
	apply(&mut doc, json!([["move", "item", "layer", null]]), false);
	apply(&mut doc, json!([["set", "layer", {"hidden": "true"}]]), true);
	apply(&mut doc, json!([["set", "s1", {"hidden": true}]]), false);
	apply(&mut doc, json!([["set", "s1", {"hidden": null}]]), true);
	apply(&mut doc, json!([["set", "item", {"hidden": true}]]), false);
	apply(
		&mut doc,
		json!([["set", "item", {"hidden": false, "role": "omp.overlay.permission.pending"}]]),
		true,
	);
	apply(&mut doc, json!([["set", "item", {"role": null}]]), false);
	apply(&mut doc, json!([["set", "item", {"role": "omp.overlay.permission"}]]), true);
	doc.close();
	doc.check();
	assert!(!doc.has_blocking_overlay(), "closing drops the layer");

	let rejected = [json!(["add", "new", "turn", null, {
		"id": "new", "k": "text", "p": {"role": "omp.overlay.ask"},
		"c": [{"id": "turn", "k": "col"}]
	}])];
	assert_eq!(doc.apply_frame(&rejected, 0).len(), 1);
	doc.check();
	assert!(!doc.has_blocking_overlay(), "rejected subtrees never enter the index");
	apply(
		&mut doc,
		json!([
			["add", "item", "turn", null, {"id": "item", "k": "text", "p": {"role": "omp.overlay.ask"}}],
			["settle", "turn"]
		]),
		true,
	);
	assert_eq!(doc.evict_settled().as_deref(), Some("turn"));
	doc.check();
	assert!(!doc.has_blocking_overlay(), "retention drops descendants of the evicted turn");
}

/// The `agent` nodes of `doc`'s tree in document order, with what each holds.
fn agent_rows(doc: &Document) -> Vec<(String, EpochId)> {
	let mut out = Vec::new();
	doc.walk(doc.root(), &mut |n| {
		if n.kind() == Kind::Agent {
			out.push((n.id().to_owned(), doc.subtree_epoch(n)));
		}
	});
	out
}

/// The outermost `agent` nodes under `node`, by a walk of the whole tree.
fn outermost_agents<'a>(doc: &'a Document, node: &'a Node, out: &mut Vec<&'a str>) {
	if node.kind() == Kind::Agent {
		out.push(node.id());
		return;
	}
	for child in doc.children(node) {
		outermost_agents(doc, child, out);
	}
}

/// Whether `doc`'s agents epoch moved since `seen`, which then follows it.
fn agents_moved(doc: &Document, seen: &mut EpochId) -> bool {
	doc.check();
	let now = doc.agents_epoch();
	std::mem::replace(seen, now) != now
}

#[test]
fn the_agents_epoch_follows_agent_rows_and_not_the_text_around_them() {
	fn apply(doc: &mut Document, seen: &mut EpochId, ops: Value, moves: bool) {
		assert!(doc.apply_frame(ops.as_array().expect("ops"), 0).is_empty(), "{ops}");
		assert_eq!(agents_moved(doc, seen), moves, "{ops}");
	}
	let mut doc = Document::new("s1");
	let mut seen = doc.agents_epoch();
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "t1", "k": "col", "c": [
				{"id": "say", "k": "text", "p": {"text": "Looking"}},
				{"id": "task", "k": "tool", "c": [
					{"id": "a1", "k": "agent", "p": {"name": "Audit"}, "c": [
						{"id": "tail", "k": "col", "c": [{"id": "ev", "k": "text", "p": {"text": "Read"}}]}
					]}
				]}
			]}
		]}]]),
		true,
	);
	// The transcript streaming around the rows, its blocks and the dock.
	apply(
		&mut doc,
		&mut seen,
		json!([["text", "say", "append", " more"], ["splice", "say", 0, 1, "l"]]),
		false,
	);
	apply(
		&mut doc,
		&mut seen,
		json!([["set", "t1", {"tone": "dim"}], ["set", "task", {"status": "running"}]]),
		false,
	);
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "t2", "main", null, {"id": "t2", "k": "col", "c": [
			{"id": "t2.text", "k": "text", "p": {"text": "Done"}}
		]}]]),
		false,
	);
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
		{"id": "ed", "k": "editor", "p": {"text": ""}}
	]}], ["text", "ed", "append", "typing"]]),
		false,
	);
	apply(
		&mut doc,
		&mut seen,
		json!([["move", "t2", "main", "t1"], ["del", "t2.text"], ["settle", "t1"]]),
		false,
	);
	// A row's own state and anything below it.
	apply(&mut doc, &mut seen, json!([["text", "ev", "append", " lib.rs"]]), true);
	apply(&mut doc, &mut seen, json!([["set", "a1", {"status": "done"}]]), true);
	apply(&mut doc, &mut seen, json!([["set", "a1", {"hidden": true}]]), true);
	apply(&mut doc, &mut seen, json!([["set", "a1", {"hidden": null}]]), true);
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "ev2", "tail", null, {"id": "ev2", "k": "text"}]]),
		true,
	);
	apply(&mut doc, &mut seen, json!([["del", "ev2"]]), true);
	// Rows inserted, reordered, carried along with their block, removed.
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "a2", "task", null, {"id": "a2", "k": "agent", "p": {"name": "Lint"}}]]),
		true,
	);
	apply(&mut doc, &mut seen, json!([["move", "a2", "task", "a1"]]), true);
	apply(&mut doc, &mut seen, json!([["move", "task", "t2", null]]), true);
	apply(&mut doc, &mut seen, json!([["move", "t2", "main", null]]), true);
	apply(&mut doc, &mut seen, json!([["del", "a2"]]), true);
	apply(&mut doc, &mut seen, json!([["del", "t2"]]), true);
	assert!(agent_rows(&doc).is_empty());
	// History retention: a settled block without rows goes quietly, one
	// holding a row does not.
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "t3", "main", null, {"id": "t3", "k": "col", "c": [
		{"id": "a3", "k": "agent", "p": {"name": "Map"}}
	]}], ["settle", "t1"], ["settle", "t3"]]),
		true,
	);
	assert_eq!(doc.evict_settled().as_deref(), Some("t1"));
	assert!(!agents_moved(&doc, &mut seen), "t1 held no row");
	assert_eq!(doc.evict_settled().as_deref(), Some("t3"));
	assert!(agents_moved(&doc, &mut seen), "t3 held a row");
	// Live-only regions dropped with the rows they held.
	apply(
		&mut doc,
		&mut seen,
		json!([["add", "toast", "dock", null, {"id": "toast", "k": "toast", "c": [
			{"id": "a4", "k": "agent", "p": {"name": "Toast"}}
		]}]]),
		true,
	);
	doc.hibernate();
	assert!(agents_moved(&doc, &mut seen), "the toast held a row");
	doc.close();
	assert!(!agents_moved(&doc, &mut seen), "the dock held none");
}

#[test]
fn an_unmoved_agents_epoch_means_unchanged_agent_rows() {
	const IDS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
	let (mut quiet, mut moved) = (0, 0);
	for seed in 1..40_u64 {
		let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
		let mut doc = Document::new("s1");
		let main = json!(["add", "main", "s1", null, {"id": "main", "k": "col"}]);
		assert!(doc.apply_frame(&[main], 0).is_empty());
		let mut seen = doc.agents_epoch();
		let mut rows = agent_rows(&doc);
		for _ in 0..80 {
			let before = doc.epoch();
			for _ in 0..1 + rng.below(3) {
				let id = *rng.pick(&IDS);
				let child = format!("{id}x");
				let parent = *rng.pick(&["main", "main", "a", "b", "c", "d", "e", "f"]);
				let kind = *rng.pick(&["agent", "col", "text"]);
				let op = match rng.below(8) {
					0 | 1 => {
						let child = json!({"id": child, "k": *rng.pick(&["agent", "text"])});
						json!(["add", id, parent, null, {"id": id, "k": kind, "c": [child]}])
					},
					2 => json!(["set", id, {"n": rng.below(4)}]),
					3 => json!(["text", child, "append", "t"]),
					4 => json!(["move", id, parent, null]),
					5 => json!([
						"del",
						if rng.below(2) == 0 {
							id
						} else {
							child.as_str()
						}
					]),
					6 => json!(["settle", "main"]),
					_ => json!(["settle", id]),
				};
				drop(doc.apply_frame(&[op], 0));
			}
			if rng.below(6) == 0 {
				drop(doc.evict_settled());
			}
			let mut outermost = Vec::new();
			outermost_agents(&doc, doc.root(), &mut outermost);
			let indexed: Vec<&str> = doc
				.agents_in(doc.root())
				.into_iter()
				.map(Node::id)
				.collect();
			assert_eq!(indexed, outermost, "seed {seed}");
			let now = agent_rows(&doc);
			if agents_moved(&doc, &mut seen) {
				moved += 1;
			} else {
				assert_eq!(now, rows, "seed {seed}: the rows changed under an unmoved agents epoch");
				quiet += usize::from(doc.epoch() != before);
			}
			rows = now;
		}
	}
	assert!(quiet > 0 && moved > 0, "both kinds of change happen ({quiet} quiet, {moved} moved)");
}

#[test]
fn scroll_requests_count_up_and_reject_unknown_amounts() {
	let mut s = screen(30, 6, 50, 1 << 16);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("f", &regions()));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "log", "main", null, {"id": "log", "k": "ansi", "p": {"text": "a\nb"}}],
			["scroll", "log", "page-up"],
			["scroll", "log", "end"],
		]}),
	));
	let req = doc_of(&s).scroll().expect("scroll request").clone();
	assert_eq!((req.serial, req.id.as_str(), req.by, req.steps), (2, "log", ScrollBy::End, 1));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [
			["scroll", "log", "end"],
			["scroll", "log", "end"],
		]}),
	));
	let req = doc_of(&s).scroll().expect("scroll request");
	assert_eq!((req.serial, req.steps), (4, 3));
	drop(s.take_replies());
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 3, "ops": [
			["scroll", "log", "sideways"],
			["scroll", "nope", "end"],
		]}),
	));
	let errors: Vec<_> = messages(&s.take_replies())
		.into_iter()
		.filter(|(_, body)| body["ev"] == "error")
		.map(|(_, body)| body["op"].clone())
		.collect();
	assert_eq!(errors, [json!(0), json!(1)]);
	assert_eq!(doc_of(&s).scroll().map(|r| r.serial), Some(4));
}

#[test]
fn chunking_at_any_boundary_gives_the_same_document() {
	for seed in 1..25_u64 {
		let mut rng = Rng(seed.wrapping_mul(0xd1b5_4a32_d192_ed03));
		let frames: Vec<Value> = std::iter::once(regions())
			.chain((1..30).map(|seq| random_frame(&mut rng, seq)))
			.collect();
		let mut whole = screen(30, 6, 50, crate::SURFACE_BUDGET);
		let mut split = screen(30, 6, 50, crate::SURFACE_BUDGET);
		let open = msg("o", &json!({"id": "s1"}));
		whole.feed(&open);
		let mut stream = open.clone();
		for (n, frame) in frames.iter().enumerate() {
			let body = frame.to_string();
			whole.feed(body.as_bytes().pipe(|b| apc("f", "", b)).as_slice());
			let size = 1 + rng.below(body.len() + 8);
			stream.extend(chunks("f", &format!("c{n}"), body.as_bytes(), size));
		}
		// The byte stream itself arrives in random slices too.
		let mut at = 0;
		while at < stream.len() {
			let end = (at + 1 + rng.below(97)).min(stream.len());
			split.feed(&stream[at..end]);
			at = end;
		}
		assert_eq!(doc_of(&whole).to_wire(), doc_of(&split).to_wire(), "seed {seed}");
		assert_eq!(settled(doc_of(&whole)), settled(doc_of(&split)), "seed {seed}");
		assert_eq!(doc_of(&whole).focus(), doc_of(&split).focus(), "seed {seed}");
	}
}

#[test]
fn a_frame_larger_than_any_blob_applies_and_its_snapshot_replays() {
	// A resumed transcript: one frame past what any other message may join,
	// building a document well inside the retention budget.
	let mut s = screen(40, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("f", &regions()));
	let text = "x".repeat(1 << 20);
	let ops: Vec<Value> = (0..30)
		.map(|i| {
			let id = format!("b{i}");
			json!(["add", id, "main", null, {"id": id, "k": "md", "p": {"text": text}}])
		})
		.collect();
	let body = json!({"sf": "s1", "s": 1, "ops": ops}).to_string();
	assert!(body.len() > super::wire::MAX_MESSAGE);
	s.feed(&chunks("f", "k", body.as_bytes(), super::wire::APC_LIMIT));
	assert_eq!(messages(&s.take_replies()), vec![]);
	assert_eq!(doc_of(&s).node_text("b29").map(str::len), Some(1 << 20));
	// The snapshot a window attaches with carries the document as one frame
	// of the same size.
	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert_eq!(doc_of(&copy).to_wire(), doc_of(&s).to_wire());
}

#[test]
fn a_chunked_frame_applies_however_long_the_host_stalls_between_chunks() {
	// A window mirroring the daemon's stream may stall for seconds between
	// two chunks; joining depends on the bytes alone.
	let mut s = screen(40, 8, 100, crate::SURFACE_BUDGET);
	s.set_surface_clock(1_000);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("f", &regions()));
	let body = json!({"sf": "s1", "s": 1, "ops": [
		["add", "b", "main", null, {"id": "b", "k": "md", "p": {"text": "thinking…"}}],
	]})
	.to_string();
	let stream = chunks("f", "k", body.as_bytes(), body.len() / 2 + 1);
	let second = stream
		.windows(2)
		.rposition(|w| w == b"\x1b_")
		.expect("two chunks");
	s.feed(&stream[..second]);
	s.set_surface_clock(9_000);
	s.set_surface_clock(60_000);
	s.feed(&stream[second..]);
	let errors: Vec<_> = messages(&s.take_replies())
		.into_iter()
		.filter(|(_, body)| body["ev"] == "error")
		.collect();
	assert_eq!(errors, vec![]);
	assert_eq!(doc_of(&s).node_text("b"), Some("thinking…"));
}

#[test]
fn a_program_going_away_drops_its_unfinished_chunk_sequence_silently() {
	type End = (&'static str, fn(&mut Screen));
	let ends: [End; 2] = [
		("shell prompt", |s| s.feed(b"\x1b]133;A\x07$ ")),
		("process exit", Screen::close_live_surfaces),
	];
	for (end, close) in ends {
		let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&apc("f", "c=k;m=1", br#"{"sf":"s1","s":1,"ops":["#));
		close(&mut s);
		// Nothing is left that the next program's first message would
		// interrupt.
		let next = super::wire::split_ref(br#"o;{"id":"s2"}"#).expect("a message");
		assert_eq!(s.surfaces().chunks.clone().feed(next).1, None, "{end}");
		s.feed(&msg("o", &json!({"id": "s2"})));
		let errors: Vec<_> = messages(&s.take_replies())
			.into_iter()
			.filter(|(_, body)| body["ev"] == "error")
			.collect();
		assert_eq!(errors, vec![], "{end}");
	}
}

#[test]
fn snapshot_replay_reproduces_documents_byte_for_byte() {
	for seed in 1..20_u64 {
		let mut rng = Rng(seed.wrapping_mul(0x94d0_49bb_1331_11eb));
		let mut s = screen(24, 5, 200, crate::SURFACE_BUDGET);
		s.feed(&msg("o", &json!({"id": "s1", "title": "t"})));
		s.feed(&msg("f", &regions()));
		for seq in 1..40 {
			s.feed(&msg("f", &random_frame(&mut rng, seq)));
			if rng.below(6) == 0 {
				s.feed(b"some grid output\r\n");
			}
		}
		let saved = s.save();
		let mut copy = Screen::restore(&saved, Config::default()).expect("restores");
		copy
			.restore_history(&s.save_history())
			.expect("restores history");
		assert_eq!(copy.save(), saved, "seed {seed}");
		let (a, b) = (s.surfaces().iter().last(), copy.surfaces().iter().last());
		assert_eq!(a.map(|x| x.doc().to_wire()), b.map(|x| x.doc().to_wire()), "seed {seed}");
		assert_eq!(a.map(|x| settled(x.doc())), b.map(|x| settled(x.doc())), "seed {seed}");
		assert_eq!(s.anchors(), copy.anchors(), "seed {seed}");
	}
}

/// `pipe` for readable byte building in tests.
trait Pipe: Sized {
	fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
		f(self)
	}
}

impl<T> Pipe for T {}

/// Tern holds typing for a starting agent until it draws: one that prints
/// before asking for a surface (`hermes` without its Tern frontend) draws in
/// the cells, one that asks first (omp) is still awaited.
#[test]
fn printing_before_a_hello_draws_in_the_cells() {
	let mut plain = screen(80, 24, 100, 1 << 20);
	plain.feed(b"\x1b]133;C\x07banner");
	assert!(plain.command_drew());
	let mut tsp = screen(80, 24, 100, 1 << 20);
	tsp.feed(b"\x1b]133;C\x07");
	tsp.feed(&msg("q", &json!({"q": "hello", "v": [1], "app": "omp"})));
	tsp.feed(b"startup paint");
	assert!(!tsp.command_drew());
	tsp.feed(b"\x1b]133;D\x07\x1b]133;C\x07plain");
	assert!(tsp.command_drew(), "the next command starts over");
}

#[test]
fn send_requires_capability_and_a_live_editable_ready_target() {
	let mut s = screen(80, 24, 100, 1 << 20);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "ed", "s1", null, {"id": "ed", "k": "editor", "p": {"text": "", "sendable": true}}],
			["add", "label", "s1", null, {"id": "label", "k": "text", "p": {"text": "label"}}]
		]}),
	));
	let send = json!({"ev": "send", "sf": "s1", "id": "ed", "text": "first\nsecond"});
	s.surface_event(&send);
	assert!(s.take_surface_input().is_empty(), "unsupported program");
	s.feed(&msg("q", &json!({"q": "hello", "v": [1], "features": ["send"]})));
	s.take_replies();
	for invalid in [
		json!({"ev": "send", "sf": "s1", "id": "ed"}),
		json!({"ev": "send", "sf": "s1", "id": "ed", "text": 1}),
		json!({"ev": "send", "id": "ed", "text": "no surface"}),
		json!({"ev": "send", "sf": "missing", "id": "ed", "text": "missing"}),
		json!({"ev": "send", "sf": "s1", "id": "label", "text": "not editable"}),
		json!({"ev": "send", "sf": "s1", "id": "missing", "text": "not found"}),
	] {
		s.surface_event(&invalid);
		assert!(s.take_surface_input().is_empty(), "{invalid}");
	}
	s.surface_event(&send);
	assert_eq!(messages(&s.take_surface_input()), vec![(String::from("e"), send.clone())]);
	s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": [["set", "ed", {"readonly": true}]]})));
	s.surface_event(&send);
	assert!(s.take_surface_input().is_empty(), "readonly");
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 3, "ops": [["set", "ed", {"readonly": false}], ["suspend"]]}),
	));
	s.surface_event(&send);
	assert!(s.take_surface_input().is_empty(), "suspended");
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	s.surface_event(&send);
	assert!(s.take_surface_input().is_empty(), "closed");
}

#[test]
fn send_requires_explicit_per_input_readiness_even_when_editable_and_focused() {
	for kind in ["editor", "input"] {
		let mut s = screen(80, 24, 100, 1 << 20);
		s.feed(&msg("q", &json!({"q": "hello", "v": [1], "features": ["send"]})));
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&msg(
			"f",
			&json!({"sf": "s1", "s": 1, "ops": [
				["add", "ed", "s1", null, {"id": "ed", "k": kind,
					"p": {"text": "", "sendable": false}}],
				["add", "other", "s1", null, {"id": "other", "k": kind,
					"p": {"text": "", "sendable": true}}],
				["focus", "ed"]
			]}),
		));
		s.take_replies();
		let send = json!({"ev": "send", "sf": "s1", "id": "ed", "text": "  first\nsecond  "});
		s.surface_event(&send);
		assert!(s.take_surface_input().is_empty(), "{kind}: unready despite a ready sibling");
		assert!(s.take_replies().is_empty(), "bootstrap is not an error");
		s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": [["set", "ed", {"sendable": true}]]})));
		assert_eq!(doc_of(&s).focus(), Some("ed"));
		s.surface_event(&send);
		assert_eq!(messages(&s.take_surface_input()), vec![(String::from("e"), send.clone())]);
		for (i, unready) in [Value::Null, json!(false), json!(1), json!("true")]
			.into_iter()
			.enumerate()
		{
			s.feed(&msg(
				"f",
				&json!({"sf": "s1", "s": i + 3, "ops": [["set", "ed", {"sendable": unready}]]}),
			));
			s.surface_event(&send);
			assert!(s.take_surface_input().is_empty(), "{kind}: requires boolean true");
			assert!(s.take_replies().is_empty(), "unready send is silently dropped");
		}
	}
}

#[test]
fn each_focus_op_onto_no_field_ends_typing_even_when_the_focus_stays_empty() {
	let mut s = screen(80, 24, 100, 1 << 20);
	s.feed(&msg("q", &json!({"q": "hello", "v": [1]})));
	s.feed(&msg("o", &json!({"id": "s1"})));
	let mut seq = 0;
	let mut frame = |s: &mut Screen, ops: Value| {
		seq += 1;
		s.feed(&msg("f", &json!({"sf": "s1", "s": seq, "ops": ops})));
		doc_of(s).unfocused()
	};
	let start = frame(
		&mut s,
		json!([
			["add", "ed", "s1", null, {"id": "ed", "k": "editor", "p": {"text": ""}}],
			["add", "q", "s1", null, {"id": "q", "k": "input", "p": {"text": ""}}],
			["add", "code", "s1", null, {"id": "code", "k": "otp"}],
			["add", "t", "s1", null, {"id": "t", "k": "text", "p": {"text": "hi"}}],
			["focus", "ed"]
		]),
	);
	assert_eq!(frame(&mut s, json!([["focus", "q"]])), start, "a field keeps typing");
	assert_eq!(frame(&mut s, json!([["focus", "code"]])), start, "a code keeps typing");
	assert_eq!(frame(&mut s, json!([["focus", null]])), start + 1);
	assert_eq!(doc_of(&s).focus(), None);
	assert_eq!(frame(&mut s, json!([["focus", null]])), start + 2, "already empty: ends it again");
	assert_eq!(frame(&mut s, json!([["focus", "t"]])), start + 3, "not a field");
	assert_eq!(frame(&mut s, json!([["focus", "ed"]])), start + 3);
}

#[test]
fn the_hello_names_the_program_and_its_features_while_it_listens_and_across_a_snapshot() {
	let mut s = screen(80, 24, 100, 1 << 20);
	s.feed(&msg(
		"q",
		&json!({"q": "hello", "v": [1], "app": "omp", "features": ["edit", "later", "undo", "send"]}),
	));
	s.take_replies();
	assert_eq!(s.surfaces().app(), None, "no surface open yet");
	assert_eq!(s.surfaces().features(), ProgramFeatures::default());
	s.feed(&msg("o", &json!({"id": "s1"})));
	assert_eq!(s.surfaces().app(), Some("omp"));
	let both = ProgramFeatures {
		edit:       true,
		undo:       true,
		send:       true,
		live_audio: false,
		hibernate:  false,
	};
	assert_eq!(s.surfaces().features(), both, "unknown features are ignored");
	// A window attaching later restores the name and features without
	// answering them.
	let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert_eq!(copy.surfaces().app(), Some("omp"));
	assert_eq!(copy.surfaces().features(), both);
	assert!(copy.take_replies().is_empty());
	// The shell's prompt: the program is gone, and so are its name and
	// features.
	s.feed(b"\x1b]133;A\x07$ ");
	assert_eq!(s.surfaces().app(), None);
	s.feed(&msg("o", &json!({"id": "s2"})));
	assert_eq!(s.surfaces().app(), None, "a program that never said hello is nameless");
	assert_eq!(s.surfaces().features(), ProgramFeatures::default(), "nor does it apply edits");
}

#[test]
fn live_audio_is_offered_to_programs_asking_where_the_host_routes_it_and_its_queries_go_there() {
	let hello = |features: &[&str]| msg("q", &json!({"q": "hello", "v": [1], "features": features}));
	let lists = |s: &mut Screen| {
		let replies = messages(&s.take_replies());
		let [(verb, reply)] = replies.as_slice() else {
			panic!("one reply: {replies:?}");
		};
		assert_eq!(verb, "r");
		reply["features"]
			.as_array()
			.expect("features")
			.iter()
			.any(|f| f == "live-audio")
	};
	let offer = msg("q", &json!({"q": "live-offer", "call": "c1", "endpoint": "7"}));
	// A mirror (no host routing) neither lists it nor queues its queries.
	let mut mirror = screen(80, 24, 100, 1 << 20);
	mirror.feed(&hello(&["live-audio"]));
	assert!(!lists(&mut mirror));
	mirror.feed(&offer);
	assert!(mirror.take_live_queries().is_empty());
	assert!(mirror.take_replies().is_empty(), "nothing answers it");
	// Where the host routes it, a program that does not ask gets nothing.
	let mut s = screen(80, 24, 100, 1 << 20);
	s.set_live_audio(true);
	s.feed(&hello(&["edit"]));
	assert!(!lists(&mut s));
	assert!(s.take_live_queries().is_empty());
	s.feed(&offer);
	assert!(s.take_live_queries().is_empty());
	// One that asks gets it, and the host hears of the hello and each
	// query, which it answers later.
	s.feed(&hello(&["live-audio"]));
	assert!(lists(&mut s));
	s.feed(&offer);
	s.feed(&msg("q", &json!({"q": "live-mute", "call": "c1", "muted": true})));
	s.feed(&msg("q", &json!({"q": "live-close", "call": "c1"})));
	assert_eq!(s.take_live_queries(), [
		LiveQuery::Hello,
		LiveQuery::Offer { call: String::from("c1"), endpoint: String::from("7") },
		LiveQuery::Mute { call: String::from("c1"), muted: true },
		LiveQuery::Close { call: String::from("c1") },
	]);
	assert!(s.take_replies().is_empty(), "no answer before the host's");
	// A query without its call is an error, not a query.
	s.feed(&msg("q", &json!({"q": "live-answer", "sdp": "v=0"})));
	assert!(s.take_live_queries().is_empty());
	assert_eq!(messages(&s.take_replies())[0].1["ev"], "error");
	s.live_reply(&json!({"r": "live-close", "call": "c1"}));
	s.live_event(&json!({"ev": "live-ended", "call": "c1"}));
	let told = messages(&s.take_replies());
	assert_eq!(
		(told[0].1["r"].as_str(), told[1].1["ev"].as_str()),
		(Some("live-close"), Some("live-ended"))
	);
	// Gone, the program hears nothing more: its shell would read it.
	s.feed(b"\x1b]133;A\x07$ ");
	s.take_replies();
	s.live_event(&json!({"ev": "live-ended", "call": "c1"}));
	assert!(s.take_replies().is_empty());
}

#[test]
fn hello_is_answered_only_when_enabled_and_for_version_one() {
	let hello = msg("q", &json!({"q": "hello", "v": [1], "app": "omp", "ver": "14.2.0"}));
	let mut off = Screen::new(80, 24);
	off.feed(&hello);
	assert!(off.take_replies().is_empty(), "surfaces are off by default");
	let config = Config {
		surfaces: true,
		term_program: Some(crate::TermProgram { name: "tern".into(), version: "0.1.0".into() }),
		..Config::default()
	};
	let mut s = Screen::with_config(120, 40, config);
	s.set_cell_size(crate::CellSize { width: 8, height: 17 });
	let env = SurfaceEnv { enabled: true, dark: true, hour12: true, ..SurfaceEnv::default() };
	s.set_surface_env(env);
	s.feed(&msg("q", &json!({"q": "hello", "v": [2], "app": "omp"})));
	assert!(s.take_replies().is_empty(), "no common version");
	s.feed(&hello);
	let replies = messages(&s.take_replies());
	let (verb, reply) = &replies[0];
	assert_eq!(verb, "r");
	assert_eq!(reply["term"], "tern");
	assert_eq!(reply["ver"], "0.1.0");
	assert_eq!(reply["v"], 1);
	assert_eq!(reply["cols"], 120);
	assert_eq!(reply["cell"], json!({"w": 8, "h": 17}));
	assert_eq!(reply["dark"], true);
	assert_eq!(reply["reduceMotion"], false);
	assert_eq!(reply["hour12"], true);
	assert_eq!(reply["apc"], 65_536);
	assert_eq!(reply["credits"], 2);
	assert_eq!(
		reply["features"],
		json!([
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
			"picker-tap"
		])
	);
	let kinds = reply["kinds"].as_array().expect("the kinds");
	assert_eq!(kinds.len(), 77);
	assert!(kinds.contains(&json!("web")), "programs gate inline web pages on it");
	assert!(kinds.contains(&json!("doc")), "programs gate editable documents on it");
	// With the host's tray off, programs are told to show their running work
	// themselves.
	s.set_surface_env(SurfaceEnv { no_tray: true, ..env });
	s.feed(&hello);
	let replies = messages(&s.take_replies());
	let features = replies[0].1["features"].as_array().expect("the features");
	assert!(!features.contains(&json!("tray")), "{features:?}");
	assert!(features.contains(&json!("pace")), "only the tray goes");
	// While a view that cannot draw job lines shows the screen, programs
	// are told to send none.
	s.set_surface_env(env);
	s.set_surface_blind(SurfaceBlind { jobs: true, ..SurfaceBlind::default() });
	s.feed(&hello);
	let replies = messages(&s.take_replies());
	let features = replies[0].1["features"].as_array().expect("the features");
	assert!(!features.contains(&json!("jobs")), "{features:?}");
	assert!(features.contains(&json!("tray")), "only the job lines go");
	assert!(features.contains(&json!("inline")), "only the job lines go");
	// Nor a screen surface in place of the inline one while a view that
	// would draw it as a page shows the screen.
	s.set_surface_blind(SurfaceBlind { inline: true, ..SurfaceBlind::default() });
	s.feed(&hello);
	let replies = messages(&s.take_replies());
	let features = replies[0].1["features"].as_array().expect("the features");
	assert!(!features.contains(&json!("inline")), "{features:?}");
	assert!(features.contains(&json!("jobs")), "only the stand-in goes");
	// Nor claimed links while a view that would draw them as their text
	// shows the screen.
	s.set_surface_blind(SurfaceBlind { links: true, ..SurfaceBlind::default() });
	s.feed(&hello);
	let replies = messages(&s.take_replies());
	let features = replies[0].1["features"].as_array().expect("the features");
	assert!(!features.contains(&json!("links")), "{features:?}");
	assert!(features.contains(&json!("inline")), "only the claimed links go");
}

#[test]
fn blobs_are_named_by_their_sha256_and_queryable() {
	use stencil_encoding::base64::{Engine as _, STANDARD};
	let b64 = |bytes: &[u8]| STANDARD.encode(bytes);
	let mut s = screen(20, 4, 10, crate::SURFACE_BUDGET);
	let bytes = b"\x89PNG not really";
	let id = super::sha256_hex(bytes);
	s.feed(&chunks("b", "q", b64(bytes).as_bytes(), 5).pipe(|mut c| {
		// Every chunk carries the blob's parameters.
		let text = String::from_utf8(std::mem::take(&mut c)).expect("ascii");
		text.replace("tsp;b;", "tsp;b;mime=image/png;").into_bytes()
	}));
	assert!(s.take_replies().is_empty());
	let blob = s.surfaces().blob(&id).expect("stored");
	assert_eq!((blob.mime(), blob.bytes()), ("image/png", &bytes[..]));
	// An `id` an older program still sends names nothing: the bytes do.
	let other = b"other bytes";
	let stale = "0".repeat(64);
	s.feed(&apc("b", &format!("id={stale}"), b64(other).as_bytes()));
	assert!(s.take_replies().is_empty());
	assert!(s.surfaces().blob(&super::sha256_hex(other)).is_some());
	s.feed(&apc("b", "", b"not base64!"));
	let errors = messages(&s.take_replies());
	assert!(
		errors[0].1["msg"]
			.as_str()
			.is_some_and(|m| m.starts_with("malformed b body")),
		"{errors:?}"
	);
	s.feed(&msg("q", &json!({"q": "blobs", "ids": [id, stale]})));
	assert_eq!(messages(&s.take_replies())[0].1, json!({"r": "blobs", "have": [id]}));
}

#[test]
fn restored_screens_reload_blobs_from_the_blob_cache() {
	use stencil_encoding::base64::{Engine as _, STANDARD};
	let dir = std::env::temp_dir().join(format!("tern-blob-cache-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	let config = Config { surfaces: true, blob_cache: Some(dir.clone()), ..Config::default() };
	let png = b"\x89PNG\r\n\x1a\n not really";
	let svg = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#;
	let (png_id, svg_id) = (super::sha256_hex(png), super::sha256_hex(svg));
	let corrupt_id = super::sha256_hex(b"what the program sent");
	let upload = |mime: &str, bytes: &[u8]| {
		let b64 = STANDARD.encode(bytes);
		apc("b", &format!("mime={mime}"), b64.as_bytes())
	};
	let image = |id: &str, blob: &str| json!(["add", id, "main", null, {"id": id, "k": "image", "p": {"blob": blob}}]);
	let mut s = Screen::with_config(20, 4, config.clone());
	s.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&upload("image/png", png));
	s.feed(&upload("image/svg+xml", svg));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
			image("png", &png_id),
			image("svg", &svg_id),
			image("corrupt", &corrupt_id),
		]}),
	));
	// The writes run in the background (10 s: a loaded run can be slow).
	let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
	while !(dir.join(&png_id).exists() && dir.join(&svg_id).exists()) {
		assert!(std::time::Instant::now() < deadline, "the blob cache writes never landed");
		std::thread::sleep(std::time::Duration::from_millis(5));
	}
	std::fs::write(dir.join(&corrupt_id), b"damaged on disk").expect("writes");

	// Snapshots carry no blobs: a copy with the cache reads them back, one
	// without has none.
	let copy = Screen::restore(&s.save(), config).expect("restores");
	let blob = copy.surfaces().blob(&png_id).expect("png from the cache");
	assert_eq!((blob.mime(), blob.bytes()), ("image/png", &png[..]));
	let blob = copy.surfaces().blob(&svg_id).expect("svg from the cache");
	assert_eq!((blob.mime(), blob.bytes()), ("image/svg+xml", &svg[..]));
	assert!(copy.surfaces().blob(&corrupt_id).is_none(), "a file that isn't its name is ignored");
	let bare = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert!(bare.surfaces().blob(&png_id).is_none());

	// Pruning drops the least recently used first: the restore's reads made
	// the blobs written before the damaged file newer than it.
	let len = |id: &str| std::fs::metadata(dir.join(id)).expect("kept").len();
	crate::prune_blob_cache(&dir, len(&png_id) + len(&svg_id)).expect("prunes");
	assert!(dir.join(&png_id).exists() && dir.join(&svg_id).exists());
	assert!(!dir.join(&corrupt_id).exists());
	std::fs::remove_dir_all(&dir).expect("cleans up");
}

#[test]
fn blobs_queries_find_blobs_in_the_blob_cache() {
	let dir = std::env::temp_dir().join(format!("tern-blob-query-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).expect("creates");
	// What a program on this machine writes (`TERN_BLOB_DIR`), and a file
	// whose bytes don't hash to its name.
	let png = b"\x89PNG\r\n\x1a\n written by the program";
	let png_id = super::sha256_hex(png);
	std::fs::write(dir.join(&png_id), png).expect("writes");
	let forged_id = super::sha256_hex(b"what the name promises");
	std::fs::write(dir.join(&forged_id), b"something else").expect("writes");
	let missing_id = super::sha256_hex(b"never written");
	let config = Config {
		surfaces: true,
		blob_cache: Some(dir.clone()),
		relay_blobs: true,
		..Config::default()
	};
	let mut s = Screen::with_config(20, 4, config);
	s.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	let query = msg("q", &json!({"q": "blobs", "ids": [png_id, forged_id, missing_id]}));
	s.feed(&query);
	assert_eq!(messages(&s.take_replies())[0].1, json!({"r": "blobs", "have": [png_id]}));
	let blob = s.surfaces().blob(&png_id).expect("held");
	assert_eq!((blob.mime(), blob.bytes()), ("image/png", &png[..]));
	assert!(s.surfaces().blob(&forged_id).is_none());
	// Loaded once, so relayed to mirrors once; asked again, it is in memory.
	let relayed = s.take_relayed_blobs();
	assert_eq!(relayed.len(), 1);
	assert_eq!((relayed[0].id.as_str(), &relayed[0].bytes[..]), (png_id.as_str(), &png[..]));
	s.feed(&query);
	assert_eq!(messages(&s.take_replies())[0].1, json!({"r": "blobs", "have": [png_id]}));
	assert!(s.take_relayed_blobs().is_empty());
	// An image naming it draws it without the program sending it.
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
			["add", "img", "main", null, {"id": "img", "k": "image", "p": {"blob": png_id}}],
		]}),
	));
	let surface = s.surfaces().iter().next().expect("open");
	let named = surface
		.doc()
		.get("img")
		.and_then(|n| n.prop("blob")?.as_str());
	assert_eq!(named, Some(png_id.as_str()));
	assert!(s.surfaces().blob(&png_id).is_some());
	std::fs::remove_dir_all(&dir).expect("cleans up");
}

#[test]
fn images_naming_unheld_blobs_read_the_blob_cache_or_report_them_once() {
	let dir = std::env::temp_dir().join(format!("tern-blob-seek-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).expect("creates");
	// Blobs another screen of the machine received (another pane, a block
	// that published it for a sibling, the screen before a restart).
	let cached = |bytes: &[u8]| {
		let id = super::sha256_hex(bytes);
		std::fs::write(dir.join(&id), bytes).expect("writes");
		id
	};
	let first = cached(b"\x89PNG\r\n\x1a\n sent to another pane");
	let second = cached(b"\x89PNG\r\n\x1a\n published while hidden");
	let not_an_image = cached(b"\x89PNG\r\n\x1a\n named by a column");
	let missing = super::sha256_hex(b"sent nowhere yet");
	let config = Config {
		surfaces: true,
		blob_cache: Some(dir.clone()),
		relay_blobs: true,
		..Config::default()
	};
	let image = |id: &str, blob: &str| json!({"id": id, "k": "image", "p": {"blob": blob}});
	let mut s = Screen::with_config(20, 4, config.clone());
	s.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [image("a", &first)]}],
			["add", "b", "main", null, image("b", &missing)],
			["add", "junk", "main", null, image("junk", "not a sha256")],
		]}),
	));
	// Taken in as from a `b` message: mirrors get it before the frame.
	assert!(s.surfaces().blob(&first).is_some());
	let ids = |blobs: Vec<crate::RelayedBlob>| blobs.into_iter().map(|b| b.id).collect::<Vec<_>>();
	assert_eq!(ids(s.take_relayed_blobs()), std::slice::from_ref(&first));
	assert_eq!(s.take_missing_blobs(), std::slice::from_ref(&missing));
	// `set` pointing an image elsewhere looks too; other nodes' props and
	// an id reported before don't.
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [
			["set", "junk", {"blob": second}],
			["set", "main", {"blob": not_an_image}],
			["add", "c", "main", null, image("c", &missing)],
		]}),
	));
	assert_eq!(ids(s.take_relayed_blobs()), std::slice::from_ref(&second));
	assert!(s.surfaces().blob(&not_an_image).is_none());
	assert!(s.take_missing_blobs().is_empty(), "reported once");

	// A restored copy reads its images' blobs back without relaying them,
	// and reports the missing one for its own host.
	let mut copy = Screen::restore(&s.save(), config).expect("restores");
	assert!(copy.surfaces().blob(&first).is_some() && copy.surfaces().blob(&second).is_some());
	assert!(copy.take_relayed_blobs().is_empty());
	assert_eq!(copy.take_missing_blobs(), [missing]);
	std::fs::remove_dir_all(&dir).expect("cleans up");
}

/// With [`Config::defer_blobs`], neither a restore nor a spliced chunk reads
/// the cache: the terminal does once pumped, on either parser, says that there
/// is something to draw and asks its far end for the rest.
#[cfg(native)]
#[test]
fn a_mirror_deferring_blobs_looks_them_up_once_pumped() {
	use std::time::{Duration, Instant};

	use crate::{Inbox, Link, Terminal};

	struct Wants(flume::Sender<Vec<String>>);
	impl Link for Wants {
		fn write(&mut self, _: &[u8]) {}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}

		fn want_blobs(&mut self, ids: Vec<String>) {
			self.0.send(ids).expect("the test listens");
		}
	}

	let dir = std::env::temp_dir().join(format!("tern-blob-defer-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).expect("creates");
	let cached = |bytes: &[u8]| {
		let id = super::sha256_hex(bytes);
		std::fs::write(dir.join(&id), bytes).expect("writes");
		id
	};
	let above = cached(b"\x89PNG\r\n\x1a\n above the last prompt");
	let below = cached(b"\x89PNG\r\n\x1a\n below the last prompt");
	let missing = super::sha256_hex(b"never cached");
	let mut s = Screen::with_config(20, 4, Config { surfaces: true, ..Config::default() });
	s.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "above", "k": "image", "p": {"blob": above}},
				{"id": "prompt", "k": "text", "p": {"chatPart": "prompt", "text": "Look"}},
				{"id": "missing", "k": "image", "p": {"blob": missing}},
				{"id": "below", "k": "image", "p": {"blob": below}},
			]}],
		]}),
	));
	let archive =
		FrozenSurfaceArchive::from_surface(surface_s1(&s), &HashMap::<String, f32>::new(), 1)
			.expect("freezes");
	let chunk = |index| archive.decode_chunk(index).expect("decodes");
	let config = Config {
		surfaces: true,
		blob_cache: Some(dir.clone()),
		defer_blobs: true,
		..Config::default()
	};
	let holds = |term: &Terminal, id: &str| term.screen().surfaces().blob(id).is_some();
	// Pumps until blob `id` is there; whether that pump had the UI draw.
	let found = |term: &mut Terminal, id: &str| {
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			assert!(Instant::now() < deadline, "blob never read");
			term.release();
			let draw = term.pump();
			if holds(term, id) {
				return draw;
			}
			std::thread::yield_now();
		}
	};

	for background in [false, true] {
		let (sender, wanted) = flume::unbounded();
		let term = |screen: Screen| {
			let mut term = Terminal::remote(screen, Wants(sender.clone()), &Inbox::new());
			assert!(term.backlogged(), "its owner pumps it for the blobs");
			if background {
				term.parse_in_background(stencil_thread::Wake::Noop);
			}
			term
		};

		let restored = Screen::restore(&s.save(), config.clone()).expect("restores");
		assert!(restored.surfaces().blob(&above).is_none(), "restoring read the cache");
		let mut mirror = term(restored);
		assert!(found(&mut mirror, &below), "background: {background}");
		assert!(holds(&mirror, &above));
		mirror.pump();
		assert_eq!(wanted.drain().collect::<Vec<_>>(), [[missing.clone()]]);

		let mut paged = Screen::with_config(20, 4, config.clone());
		let key = paged.load_hibernated_surface(&archive.header, &[chunk(1)]);
		let mut paged = term(paged);
		assert!(found(&mut paged, &below), "background: {background}");
		assert!(paged.screen_mut().splice_surface_chunk(key, chunk(0)));
		assert!(!holds(&paged, &above), "splicing read the cache");
		assert!(found(&mut paged, &above), "background: {background}");
		assert_eq!(wanted.drain().collect::<Vec<_>>(), [[missing.clone()]]);
	}
	std::fs::remove_dir_all(&dir).expect("cleans up");
}

#[test]
fn every_kind_that_draws_blobs_has_them_sought_and_kept() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	let bytes = |n: u8| [&b"\x89PNG\r\n\x1a\n "[..], &[n]].concat();
	let id = |n: u8| super::sha256_hex(&bytes(n));
	let sorted = |mut ids: Vec<String>| {
		ids.sort_unstable();
		ids
	};
	let config = Config { surfaces: true, ..Config::default() };
	let mut s = Screen::with_config(20, 4, config.clone());
	s.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "avatar", "k": "avatar", "p": {"blob": id(1)}},
				{"id": "prompt", "k": "text", "p": {"chatPart": "prompt", "text": "Look"}},
				{"id": "stack", "k": "avatars", "p": {"items": [{"blob": id(2)}, {"text": "bo"}]}},
				{"id": "file", "k": "attachment", "p": {"name": "a.png", "blob": id(3)}},
			]}],
		]}),
	));
	assert_eq!(s.take_missing_blobs(), [id(1), id(2), id(3)]);
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [
			["set", "avatar", {"blob": id(4)}],
			["set", "stack", {"items": [{"text": "al"}, {"blob": id(5)}]}],
			["set", "file", {"blob": id(6)}],
		]}),
	));
	assert_eq!(s.take_missing_blobs(), [id(4), id(5), id(6)]);

	// A window attaching now replays the screen, and lacks the same ones.
	let mut late = Screen::restore(&s.save(), config.clone()).expect("restores");
	assert_eq!(late.take_missing_blobs(), [id(4), id(5), id(6)]);
	// So does one paging a frozen transcript in, from its last prompt up.
	let archive =
		FrozenSurfaceArchive::from_surface(surface_s1(&s), &HashMap::<String, f32>::new(), 1)
			.expect("freezes");
	let chunk = |index| archive.decode_chunk(index).expect("decodes");
	let mut paged = Screen::with_config(20, 4, config);
	let key = paged.load_hibernated_surface(&archive.header, &[chunk(1)]);
	assert_eq!(sorted(paged.take_missing_blobs()), sorted(vec![id(5), id(6)]));
	assert!(paged.splice_surface_chunk(key, chunk(0)));
	assert_eq!(paged.take_missing_blobs(), [id(4)]);

	// Held, they count as drawn: replays carry them and eviction spares them.
	for n in 4..=6 {
		s.feed(&apc("b", "mime=image/png", STANDARD.encode(bytes(n)).as_bytes()));
	}
	let held = s.surface_blobs().into_iter().map(|blob| blob.id).collect();
	assert_eq!(sorted(held), sorted(vec![id(4), id(5), id(6)]));
}

#[test]
fn frames_report_the_files_media_nodes_name_and_restores_none() {
	let config = Config { surfaces: true, ..Config::default() };
	let mut s = Screen::with_config(20, 4, config.clone());
	s.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	s.feed(&msg("o", &json!({"id": "s1"})));
	let media = |id: &str, p: Value| json!({"id": id, "k": "media", "p": p});
	let named = |s: &mut Screen| {
		s.take_events()
			.into_iter()
			.filter_map(|e| match e {
				crate::Event::MediaNamed(m) => Some((m.node, m.path, m.rev)),
				_ => None,
			})
			.collect::<Vec<_>>()
	};
	let n = |node: &str, path: &str, rev: Option<&str>| {
		(node.to_owned(), path.to_owned(), rev.map(str::to_owned))
	};
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				media("a", json!({"path": "a.png"})),
			]}],
			["add", "b", "main", null, media("b", json!({"path": "b.png", "rev": "HEAD"}))],
			["add", "c", "main", null, media("c", json!({"path": ""}))],
		]}),
	));
	assert_eq!(named(&mut s), [n("a", "a.png", None), n("b", "b.png", Some("HEAD"))]);
	// Pointing a node at another file names it again; other props, and
	// `path` on another kind, don't.
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [
			["set", "a", {"path": "shot.png"}],
			["set", "b", {"link": "pair"}],
			["set", "main", {"path": "not media"}],
		]}),
	));
	assert_eq!(named(&mut s), [n("a", "shot.png", None)]);
	let mut copy = Screen::restore(&s.save(), config).expect("restores");
	assert!(named(&mut copy).is_empty(), "a restore names nothing");
}

#[test]
fn mirrors_ask_their_host_for_blobs_they_lack_and_store_what_comes() {
	use std::sync::Arc;

	use parking_lot::Mutex;

	use crate::{Inbox, Link, RelayedBlob, Terminal};

	/// A host noting the blobs its mirror asks for.
	struct Asked(Arc<Mutex<Vec<String>>>);

	impl Link for Asked {
		fn write(&mut self, _: &[u8]) {}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}

		fn want_blobs(&mut self, ids: Vec<String>) {
			self.0.lock().extend(ids);
		}
	}

	// A window on another machine: no blob cache of the pane's.
	let png = b"\x89PNG\r\n\x1a\n sent while the window was away";
	let id = super::sha256_hex(png);
	let mut screen = Screen::with_config(20, 4, Config { surfaces: true, ..Config::default() });
	screen.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	let asked = Arc::new(Mutex::new(Vec::new()));
	let inbox = Inbox::new();
	let mut mirror = Terminal::remote(screen, Asked(Arc::clone(&asked)), &inbox);
	let image = |node: &str| {
		let wire = json!({"id": node, "k": "image", "p": {"blob": id}});
		msg("f", &json!({"sf": "s1", "s": 1, "ops": [["add", node, "main", null, wire]]}))
	};
	inbox.push(&msg("o", &json!({"id": "s1"})));
	inbox.push(&msg(
		"f",
		&json!({"sf": "s1", "s": 0, "ops": [["add", "main", "s1", null, {"id": "main", "k": "col"}]]}),
	));
	inbox.push(&image("a"));
	mirror.pump();
	assert_eq!(*asked.lock(), std::slice::from_ref(&id));
	inbox.push(&image("b"));
	mirror.pump();
	assert_eq!(asked.lock().len(), 1, "asked once");
	// The host's answer lands: the views waiting on it draw it.
	let version = mirror.screen().surfaces().blob_version();
	let bytes: Arc<[u8]> = Arc::from(&png[..]);
	inbox.push_blob(RelayedBlob { id: id.clone(), mime: String::from("image/png"), bytes });
	assert!(mirror.pump(), "a stored blob is a change");
	assert!(mirror.screen().surfaces().blob(&id).is_some());
	assert!(mirror.screen().surfaces().blob_version() > version);
}

#[test]
fn mirrors_fed_blobless_output_and_relayed_blobs_match_the_screen() {
	use stencil_encoding::base64::{Engine as _, STANDARD};

	use crate::{Inbox, Terminal, pty::Silent};

	/// What a screen shows that the output decides: blobs, surfaces, text.
	fn state(s: &Screen) -> Value {
		let mut blobs: Vec<[String; 3]> = s
			.surfaces()
			.blobs
			.iter()
			.map(|(id, blob)| [id.clone(), blob.mime().to_owned(), super::sha256_hex(blob.bytes())])
			.collect();
		blobs.sort();
		let surfaces: Vec<Value> = s
			.surfaces()
			.iter()
			.map(|x| {
				json!([
					x.id(),
					format!("{:?}", x.mode()),
					format!("{:?}", x.state()),
					x.seq(),
					x.doc().to_wire()
				])
			})
			.collect();
		let text: Vec<String> = (0..s.rows())
			.map(|row| s.runs(row).into_iter().map(|run| run.text).collect())
			.collect();
		json!({"blobs": blobs, "surfaces": surfaces, "text": text, "title": s.title()})
	}

	let b64 = |bytes: &[u8]| STANDARD.encode(bytes);
	let config = Config { surfaces: true, scrollback_lines: 20, ..Config::default() };
	let env = SurfaceEnv { enabled: true, ..SurfaceEnv::default() };
	for seed in 1..=60_u64 {
		let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
		let blobs: Vec<Vec<u8>> = (0..4)
			.map(|n| (0..20 + n * 150).map(|_| rng.next() as u8).collect())
			.collect();
		let ids: Vec<String> = blobs.iter().map(|b| super::sha256_hex(b)).collect();
		// The program's output, and what the mirror should get of it.
		let (mut raw, mut expected) = (Vec::new(), Vec::new());
		let mut sent = std::collections::BTreeSet::new();
		let mut out = |bytes: &[u8], blob: bool| {
			raw.extend_from_slice(bytes);
			if !blob {
				expected.extend_from_slice(bytes);
			}
		};
		out(&msg("o", &json!({"id": "s1"})), false);
		out(
			&msg(
				"f",
				&json!({"sf": "s1", "s": 1, "ops": [["add", "main", "s1", null, {"id": "main", "k": "col"}]]}),
			),
			false,
		);
		let mut seq = 1;
		for _ in 0..30 {
			let k = rng.below(blobs.len());
			match rng.below(11) {
				0 => out("text é中 \x1b[1mbold\x1b[0m\r\n".as_bytes(), false),
				1 => out(b"\x1b[2;3H\x1b[31mred\x1b[K\x1b[m", false),
				// A title that only looks like a blob message.
				2 => out(b"\x1b]2;tsp;b;mime=x;AAAA\x07", false),
				3 => out(b"\x1b]0;title\x1b\\", false),
				// kitty graphics, and an unknown APC with an ESC inside.
				4 => out(b"\x1b_Gi=7,a=q;AAAA\x1b\\", false),
				5 => out(b"\x1b_x\x1by\x1b\\", false),
				6 => {
					let end: &[u8] = if rng.below(2) == 0 {
						b"\x07"
					} else {
						b"\x1b\\"
					};
					let mut m = b"\x1b_tsp;b;mime=image/png;".to_vec();
					m.extend_from_slice(b64(&blobs[k]).as_bytes());
					m.extend_from_slice(end);
					out(&m, true);
					sent.insert(ids[k].clone());
				},
				7 => {
					let body = b64(&blobs[k]);
					let size = 7 + rng.below(60);
					let text = String::from_utf8(chunks("b", &format!("c{k}"), body.as_bytes(), size))
						.expect("ascii")
						.replace("tsp;b;", "tsp;b;mime=image/png;");
					out(text.as_bytes(), true);
					sent.insert(ids[k].clone());
				},
				8 => {
					seq += 1;
					let node = json!({"id": format!("n{seq}"), "k": "image", "p": {"blob": ids[k]}});
					let ops = json!([["add", format!("n{seq}"), "main", null, node]]);
					out(&msg("f", &json!({"sf": "s1", "s": seq, "ops": ops})), false);
				},
				9 => out(&msg("q", &json!({"q": "blobs", "ids": [ids[k]]})), false),
				_ => out(b"\x1bP$qm\x1b\\\x1b(B", false),
			}
		}

		// The daemon's screen parses the output in reads of any size; the
		// mirror gets blobs and blobless output, pumping now and then.
		let mut daemon = Screen::with_config(30, 6, Config { relay_blobs: true, ..config.clone() });
		daemon.set_surface_env(env);
		let mut screen = Screen::with_config(30, 6, config.clone());
		screen.set_surface_env(env);
		let inbox = Inbox::new();
		let mut mirror = Terminal::remote(screen, Silent, &inbox);
		let max = *rng.pick(&[1, 2, 3, 7, 40, 600, 5000]);
		let (mut blobless, mut relayed) = (Vec::new(), Vec::new());
		let mut at = 0;
		while at < raw.len() {
			let end = raw.len().min(at + 1 + rng.below(max));
			let mut part = Vec::new();
			daemon.feed_tee(&raw[at..end], Some(&mut part), None);
			drop(daemon.take_replies());
			for blob in daemon.take_relayed_blobs() {
				relayed.push(blob.id.clone());
				inbox.push_blob(blob);
			}
			inbox.push(&part);
			blobless.extend_from_slice(&part);
			if rng.below(3) == 0 {
				mirror.pump();
			}
			at = end;
		}
		mirror.pump();
		while mirror.backlogged() {
			mirror.pump();
		}

		assert_eq!(
			String::from_utf8_lossy(&blobless),
			String::from_utf8_lossy(&expected),
			"seed {seed}, reads up to {max}"
		);
		assert!(!blobless.windows(9).any(|w| w == b"\x1b_tsp;b;"), "seed {seed}");
		// Every blob relayed once, when it was new.
		let mut once = relayed.clone();
		once.sort();
		once.dedup();
		assert_eq!(once.len(), relayed.len(), "seed {seed}: {relayed:?}");
		assert_eq!(daemon.surfaces().blobs.len(), sent.len(), "seed {seed}");
		assert_eq!(once, sent.into_iter().collect::<Vec<_>>(), "seed {seed}");
		assert_eq!(state(mirror.screen()), state(&daemon), "seed {seed}, reads up to {max}");
	}
}

#[test]
fn a_former_program_palette_is_ignored_without_an_error() {
	let mut s = screen(20, 4, 100, crate::SURFACE_BUDGET);
	let palette = json!({"sf": "s1", "dark": {"accent": "#7aa2f7"}, "name": {"dark": "titanium"}});
	// Neither before its surface opens nor after.
	s.feed(&msg("t", &palette));
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("t", &palette));
	assert!(
		messages(&s.take_replies())
			.iter()
			.all(|(_, m)| m.get("ev") != Some(&json!("error")))
	);
	assert!(
		s.surfaces()
			.get(key_of(&s))
			.is_some_and(crate::Surface::is_open)
	);
}

/// The key of `s1`.
fn key_of(s: &Screen) -> SurfaceId {
	s.surfaces()
		.iter()
		.rev()
		.find(|x| x.id() == "s1")
		.expect("s1")
		.key()
}

#[test]
fn an_inline_open_anchors_a_row_that_survives_reflow_whole() {
	let mut s = screen(10, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ run a long command line");
	s.feed(&msg("o", &json!({"id": "s1"})));
	let key = key_of(&s);
	// The text row ended, the anchor took the next row, the cursor the one
	// after.
	assert_eq!(s.anchors(), vec![(3, key)]);
	assert_eq!(s.cursor(), Some((4, 0)));
	s.feed(b"stray output that wraps");
	let row_text = |s: &Screen, row: u16| {
		s.runs(row)
			.into_iter()
			.map(|run| run.text)
			.collect::<String>()
	};
	for (cols, rows) in [(5, 6), (23, 6), (4, 8), (40, 10)] {
		s.resize(cols, rows);
		let anchors = s.anchors();
		assert_eq!(anchors.len(), 1, "{cols}x{rows}: {anchors:?}");
		// The anchor row stays empty and the text after it starts afresh on
		// the next row instead of joining the wrapped line above.
		let row = u16::try_from(anchors[0].0).expect("in the grid");
		assert_eq!(row_text(&s, row), "", "{cols}x{rows}");
		assert!(row_text(&s, row + 1).starts_with("str"), "{cols}x{rows}");
		assert!(row == 0 || !row_text(&s, row - 1).is_empty(), "{cols}x{rows}");
	}
	// Scrolled into history, the anchor keeps its surface and loses its cells.
	s.feed(&b"\r\n".repeat(20));
	let (row, anchored) = s.anchors()[0];
	assert!(row < 0);
	assert_eq!(anchored, key);
	assert_eq!(s.used_rows(), s.rows());
}

#[test]
fn a_live_inline_surface_owns_the_pane_until_it_suspends_or_closes() {
	let mut s = screen(10, 6, 100, crate::SURFACE_BUDGET);
	assert_eq!(s.owning_anchor(), None, "no surface");
	s.feed(b"$ omp");
	s.feed(&msg("o", &json!({"id": "s1"})));
	let key = key_of(&s);
	assert_eq!(s.owning_anchor(), Some((1, key)));
	s.feed(&msg("f", &json!({"sf": "s1", "s": 1, "ops": [["suspend"]]})));
	assert_eq!(s.owning_anchor(), None, "a suspended surface hands the grid back");
	s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": [["resume"]]})));
	assert_eq!(s.owning_anchor(), Some((1, key)));
	s.feed(&msg("o", &json!({"id": "s2", "mode": "screen"})));
	assert_eq!(s.owning_anchor(), None, "a screen surface covers the pane instead");
	s.feed(&msg("x", &json!({"id": "s2"})));
	assert_eq!(s.owning_anchor(), Some((1, key)));
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	assert_eq!(s.owning_anchor(), None, "a closed surface is plain scrollback");
}

#[test]
fn a_screen_surface_opened_inline_stands_in_for_the_live_inline_surface() {
	let mut s = screen(10, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ omp");
	s.feed(&msg("o", &json!({"id": "s1"})));
	let inline = key_of(&s);
	s.feed(&msg("o", &json!({"id": "s2", "mode": "screen", "inline": true})));
	let over = s.surfaces().live_id().expect("live");
	assert_eq!(s.surfaces().stand_in(), Some(StandIn { screen: over, inline, drawn: false }));
	assert_eq!(s.anchors(), vec![(1, inline)], "nothing to draw yet: the inline surface shows");
	assert_eq!(s.owning_anchor(), Some((1, inline)));
	assert!(s.surfaces().page().is_none(), "not a page while its first frame is on its way");
	s.feed(&msg(
		"f",
		&json!({"sf": "s2", "s": 1, "ops": [["add", "dock", "s2", null, {"id": "dock", "k": "col"}]]}),
	));
	assert_eq!(s.surfaces().stand_in(), Some(StandIn { screen: over, inline, drawn: true }));
	assert_eq!(s.anchors(), vec![(1, over)], "it draws at the inline surface's anchor");
	assert_eq!(s.owning_anchor(), Some((1, over)));
	assert!(s.surfaces().page().is_none());
	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert_eq!(copy.anchors(), s.anchors(), "a window attaching later draws it there too");
	s.feed(&msg("x", &json!({"id": "s2"})));
	assert_eq!(s.anchors(), vec![(1, inline)], "closed, the inline surface shows again");
	assert_eq!(s.owning_anchor(), Some((1, inline)));
	// With no live inline surface beneath it, it covers the pane as a page.
	s.feed(&msg("f", &json!({"sf": "s1", "s": 1, "ops": [["suspend"]]})));
	s.feed(&msg("o", &json!({"id": "s3", "mode": "screen", "inline": true})));
	assert_eq!(s.surfaces().stand_in(), None);
	assert_eq!(s.surfaces().page().map(|p| p.id()), Some("s3"));
}

#[test]
fn an_agents_partial_history_keeps_main_in_place_and_returns_frame_credits() {
	let mut s = screen(80, 24, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "session"})));
	let main = s.owning_anchor().unwrap();
	s.feed(&msg(
		"o",
		&json!({
			"id": "agent", "mode": "screen", "inline": true, "role": "omp.session",
		}),
	));
	let agent = s.surfaces().live_id().unwrap();
	let frame = |seq, ops: Value| msg("f", &json!({"sf": "agent", "s": seq, "ops": ops}));
	s.feed(&frame(
		1,
		json!([
			["add", "main", "agent", null, {"id": "main", "k": "col"}],
			["add", "dock", "agent", null, {"id": "dock", "k": "col"}],
			["add", "reply", "main", null, {"id": "reply", "k": "text", "p": {"text": "Latest"}}],
		]),
	));
	assert_eq!(s.owning_anchor(), Some(main));
	assert_eq!(messages(&s.take_surface_input()), [(
		"e".into(),
		json!({"ev": "ack", "sf": "agent", "s": 1})
	),]);
	s.feed(&frame(2, json!([["add", "draft", "dock", null, {"id": "draft", "k": "editor"}]])));
	assert_eq!(s.owning_anchor(), Some((main.0, agent)));
	assert!(s.take_surface_input().is_empty(), "the visible frame waits for the renderer");
	s.feed(&frame(3, json!([["del", "draft"]])));
	assert_eq!(s.owning_anchor(), Some((main.0, agent)), "clearing the dock doesn't switch chats");
}

#[test]
fn the_shell_prompt_clears_what_the_program_left_behind() {
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ omp");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "t", "k": "text", "p": {"text": "transcript"}},
			]}],
		]}),
	));
	// omp quits: it closes its surface keeping the transcript (as it does
	// for a suspend it comes back from), then the shell takes the pane back.
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	assert_eq!(s.anchors().len(), 1, "closed, still in the pane");
	s.feed(b"bye\r\n\x1b]133;A\x07$ ");
	assert!(s.surfaces().is_empty(), "the prompt discards the closed surface");
	assert!(s.anchors().is_empty());
	s.select((0, 0), (2, 19));
	assert_eq!(s.selection_text().as_deref(), Some("$ omp\n\nbye"));
	// The program resumed by `fg` finds nothing to adopt and starts over.
	s.feed(&msg("o", &json!({"id": "s1", "adopt": true})));
	assert_eq!(messages(&s.take_replies()), vec![(
		"e".into(),
		json!({"ev": "gone", "ids": ["s1"]})
	)]);
}

/// The text of every row of `s`, trailing blanks trimmed.
fn rows_of(s: &Screen) -> Vec<String> {
	(0..s.rows())
		.map(|row| {
			let text: String = s.runs(row).into_iter().map(|run| run.text).collect();
			text.trim_end().to_owned()
		})
		.collect()
}

#[test]
fn the_prompt_after_a_program_that_drew_nothing_starts_where_the_program_did() {
	// Under Windows a `ConPTY` between the program and the terminal keeps its
	// own screen and never sees the cursor move for the surface's anchor;
	// the shell's prompt and its echo come from that screen, so the prompt
	// has to start on the row the program found the cursor on.
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ omp\r\n");
	assert_eq!(s.cursor_cell(), Some((1, 0)));
	s.feed(&msg("o", &json!({"id": "s1"})));
	assert_eq!(s.anchors().len(), 1);
	assert_eq!(s.cursor_cell(), Some((2, 0)), "the cursor moves below the anchor");
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	s.feed(b"\x1b]133;A\x07$ ");
	assert!(s.surfaces().is_empty());
	assert!(s.anchors().is_empty());
	assert_eq!(s.cursor_cell(), Some((1, 2)));
	assert_eq!(rows_of(&s), ["$ omp", "$", "", "", "", ""]);
}

#[test]
fn a_session_closed_without_keep_gives_the_cursor_back_at_once() {
	// omp quits with `keep:false` and may write on (its resume hint) before
	// the shell's prompt: both start on the row omp found the cursor on,
	// the one a Windows `ConPTY` still has it on.
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ omp\r\n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("x", &json!({"id": "s1", "keep": false})));
	assert!(s.anchors().is_empty());
	assert_eq!(s.cursor_cell(), Some((1, 0)));
	s.feed(b"\rbye\r\n\x1b]133;A\x07$ ");
	assert_eq!(rows_of(&s), ["$ omp", "bye", "$", "", "", ""]);
	assert_eq!(s.cursor_cell(), Some((2, 2)));
}

#[test]
fn conpty_echo_lands_on_the_prompt_after_resizing_an_inline_session() {
	let mut s = screen(24, 8, 100, crate::SURFACE_BUDGET);
	s.feed(b"\x1b[?9001h$ omp\r\n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.resize(20, 6);
	s.feed(&msg("x", &json!({"id": "s1", "keep": false})));
	// The resume hint and prompt use relative motion. PSReadLine echoes
	// at the absolute position known to the console, which saw no anchor.
	s.feed(b"\r\nResume with\r\nomp --resume id\r\n\x1b]133;A\x07PS> ");
	s.feed(b"\x1b[5;5Habc\x1b[D");
	assert_eq!(rows_of(&s), ["$ omp", "", "Resume with", "omp --resume id", "PS> abc", ""]);
	assert_eq!(s.cursor_cell(), Some((4, 6)));
}

#[test]
fn resizing_an_inline_session_keeps_output_on_the_anchor() {
	let mut s = screen(24, 8, 100, crate::SURFACE_BUDGET);
	s.feed(b"\x1b[?9001h$ omp\r\n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.resize(20, 6);
	s.feed(b"\x1b[2;1Houtput\x1b[3;1H");
	s.feed(&msg("x", &json!({"id": "s1", "keep": false})));
	s.feed(b"PS> ");
	assert_eq!(rows_of(&s), ["$ omp", "output", "PS>", "", "", ""]);
}

#[test]
fn resizing_an_inline_session_opened_on_an_occupied_bottom_row_keeps_the_cursor_there() {
	let mut s = screen(24, 4, 100, crate::SURFACE_BUDGET);
	s.feed(b"\x1b[?9001h\x1b[4;1Houtput\r");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.resize(20, 4);
	s.feed(&msg("x", &json!({"id": "s1", "keep": false})));
	assert_eq!(s.cursor_cell(), Some((3, 0)));
}

#[test]
fn conpty_echo_stays_on_the_last_row_when_the_anchor_scrolled_the_grid() {
	// The blank fourth row is already last when opened, or becomes last
	// when a height-only resize or a full reflow makes the pane shorter.
	for (cols, rows) in [(24, 4), (20, 6), (24, 6)] {
		let mut s = screen(cols, rows, 100, crate::SURFACE_BUDGET);
		s.feed(b"\x1b[?9001ha\r\nb\r\n$ omp\r\n");
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.resize(20, 4);
		s.feed(&msg("x", &json!({"id": "s1", "keep": false})));
		s.feed(b"\x1b]133;A\x07PS> \x1b[4;5Habc");
		assert_eq!(rows_of(&s)[3], "PS> abc");
	}
}

#[test]
fn resizing_an_inline_session_keeps_output_below_the_anchor() {
	let mut s = screen(24, 8, 100, crate::SURFACE_BUDGET);
	s.feed(b"\x1b[?9001h$ omp\r\n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.resize(20, 6);
	s.feed(b"output\r");
	s.feed(&msg("x", &json!({"id": "s1", "keep": false})));
	assert_eq!(s.cursor_cell(), Some((2, 0)));
	assert_eq!(rows_of(&s)[2], "output");
}

#[test]
fn the_anchor_scrolled_in_at_the_bottom_scrolls_back_out_with_the_prompt() {
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(b"a\r\nb\r\nc\r\n$ omp\r\n");
	assert_eq!(s.history_len(), 1);
	assert_eq!(s.cursor_cell(), Some((3, 0)));
	s.feed(&msg("o", &json!({"id": "s1"})));
	assert_eq!(s.history_len(), 2, "anchoring on the last row scrolls");
	s.feed(b"\x1b]133;A\x07$ ");
	assert_eq!(s.history_len(), 1);
	assert_eq!(s.cursor_cell(), Some((3, 2)));
	assert_eq!(rows_of(&s), ["b", "c", "$ omp", "$"]);
}

#[test]
fn a_program_that_wrote_below_its_surface_keeps_its_cursor_for_the_prompt() {
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ omp\r\n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(b"bye");
	s.feed(b"\x1b]133;A\x07$ ");
	assert_eq!(rows_of(&s), ["$ omp", "", "bye$", "", "", ""]);
	assert_eq!(s.cursor_cell(), Some((2, 5)));
}

#[test]
fn anchors_and_selections_survive_resizes_that_grow_the_scrollback() {
	// Nothing ever scrolled off: narrowing rewraps the rows into a
	// scrollback longer than the lines ever pushed into it.
	let mut s = screen(20, 4, 100, crate::SURFACE_BUDGET);
	s.feed(format!("{}\r\n{}\r\n", "a".repeat(20), "b".repeat(20)).as_bytes());
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "t", "k": "text", "p": {"text": "doc"}},
			]}],
		]}),
	));
	s.feed("c".repeat(20).as_bytes());
	let key = key_of(&s);
	let sizes = [(5, 4), (3, 3), (20, 4), (1, 9), (7, 2), (2, 6), (40, 3), (1, 2), (20, 4)];
	for (cols, rows) in sizes {
		s.resize(cols, rows);
		let anchors = s.anchors();
		assert_eq!(anchors.len(), 1, "{cols}x{rows}: {anchors:?}");
		let (row, anchored) = anchors[0];
		assert_eq!(anchored, key, "{cols}x{rows}");
		// The row `anchors` names is the one holding the surface.
		s.scroll_display(i32::MIN);
		s.scroll_display(i32::try_from(-row.min(0)).expect("small"));
		let visible = u16::try_from(row.max(0)).expect("in the grid");
		s.select((visible, 0), (visible, cols - 1));
		assert_eq!(s.selection_text().as_deref(), Some("doc"), "{cols}x{rows}");
		// Output pushing lines into the scrollback keeps the selection on
		// its text.
		s.feed(b"\r\nd");
		assert_eq!(s.selection_text().as_deref(), Some("doc"), "{cols}x{rows} after output");
		// The oldest line is still addressable.
		s.scroll_display(i32::MAX);
		s.select_line(0);
		assert_eq!(s.selection_text(), Some("a".repeat(20)), "{cols}x{rows}");
	}
}

#[test]
fn a_screen_surface_covers_the_inline_one_without_closing_it() {
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	let live = |s: &Screen| s.surfaces().live().map(|x| x.id().to_owned());
	// omp's session: a transcript and a focused editor in the dock.
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [{"id": "t", "k": "text", "p": {"text": "hi"}}]}],
			["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [{"id": "ed", "k": "editor", "p": {"text": "/settings"}}]}],
			["focus", "ed"],
		]}),
	));
	let inline = key_of(&s);
	let before = s
		.surfaces()
		.get(inline)
		.expect("s1")
		.doc()
		.subtree_wire("s1");
	// The settings overlay: a screen surface over the session.
	s.feed(&msg("o", &json!({"id": "s2", "mode": "screen"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s2", "s": 1, "ops": [
			["add", "main", "s2", null, {"id": "main", "k": "col"}],
		]}),
	));
	assert_eq!(live(&s).as_deref(), Some("s2"), "the cover is on top");
	let s1 = s.surfaces().get(inline).expect("s1 is kept");
	assert_eq!(s1.state(), SurfaceState::Live, "covered, not closed");
	s.feed(&msg("x", &json!({"id": "s2", "keep": true})));
	assert_eq!(s.surfaces().len(), 1, "a screen surface is never kept");
	// Back to the session exactly as it was: document, dock, focus, sequence.
	assert_eq!(live(&s).as_deref(), Some("s1"));
	let s1 = s.surfaces().get(inline).expect("s1");
	assert_eq!(s1.doc().subtree_wire("s1"), before);
	assert_eq!(s1.doc().focus(), Some("ed"));
	assert_eq!(s1.seq(), 1);
	s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": [["text", "ed", "replace", ""]]})));
	let replies = messages(&s.take_replies());
	assert!(replies.is_empty(), "s1 still takes frames: {replies:?}");
	// Another screen surface replaces the open one and leaves s1 alone.
	s.feed(&msg("o", &json!({"id": "s2", "mode": "screen"})));
	s.feed(&msg("o", &json!({"id": "s3", "mode": "screen"})));
	assert_eq!(s.surfaces().len(), 2, "s2 discarded");
	assert_eq!(live(&s).as_deref(), Some("s3"));
	// A new inline surface (a program starting over) replaces s1 and
	// discards the cover.
	s.feed(&msg("o", &json!({"id": "s4"})));
	assert_eq!(s.surfaces().get(inline).map(crate::Surface::state), Some(SurfaceState::Closed));
	assert!(s.surfaces().iter().all(|x| x.id() != "s3"), "cover discarded");
	assert_eq!(live(&s).as_deref(), Some("s4"));
}

#[test]
fn nothing_reaches_the_pty_once_the_program_is_gone() {
	let host_events = |s: &mut Screen, key: SurfaceId| {
		s.surface_rendered(key, 1);
		s.surface_event(&json!({"ev": "theme", "dark": false}));
		s.surface_event(&json!({"ev": "visible", "sf": "s1", "visible": false}));
		s.take_surface_input()
	};
	// What a program on its way out still writes: a frame and the close of
	// a surface the terminal already closed.
	let late = |s: &mut Screen| {
		s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": []})));
		s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
		s.take_replies()
	};
	let unknown = |sf: &str, seq: u64| {
		(
			String::from("e"),
			json!({"ev": "error", "sf": sf, "s": seq, "msg": format!("unknown surface {sf}")}),
		)
	};
	type End = (&'static str, fn(&mut Screen));
	let ends: [End; 5] = [
		("shell prompt", |s| s.feed(b"\x1b]133;A\x07")),
		("process exit", Screen::close_live_surfaces),
		("RIS", |s| s.feed(b"\x1bc")),
		("a covered session's exit", |s| {
			s.feed(&msg("o", &json!({"id": "s2", "mode": "screen"})));
			s.close_live_surfaces();
		}),
		// The program closed its surface itself: it may still be reading
		// (draining its input before it exits), so it hears about mistakes.
		("program close", |s| s.feed(&msg("x", &json!({"id": "s1", "keep": true})))),
	];
	for (end, close) in ends {
		let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&msg("f", &json!({"sf": "s1", "s": 1, "ops": []})));
		let key = key_of(&s);
		// While s1 is open every event reaches its program.
		assert_eq!(messages(&host_events(&mut s, key)).len(), 3, "{end}: live");
		s.feed(&msg("f", &json!({"sf": "s9", "s": 1, "ops": []})));
		assert_eq!(messages(&s.take_replies()), vec![unknown("s9", 1)], "{end}: live");
		close(&mut s);
		assert!(s.take_replies().is_empty(), "{end}: closing says nothing");
		// No surface is open: the host has nothing to tell anyone.
		assert!(host_events(&mut s, key).is_empty(), "{end}: host events");
		let answers = messages(&late(&mut s));
		if end == "program close" {
			let close_error = json!({"ev": "error", "sf": "s1", "msg": "unknown surface s1"});
			assert_eq!(answers, vec![unknown("s1", 2), (String::from("e"), close_error)]);
			continue;
		}
		assert!(answers.is_empty(), "{end}: answers to a program that is gone: {answers:?}");
		// A new program asks and hears answers again, errors included.
		s.feed(&msg("q", &json!({"q": "hello", "v": [1]})));
		assert_eq!(messages(&s.take_replies())[0].1["r"], "hello", "{end}");
		s.feed(&msg("f", &json!({"sf": "s1", "s": 3, "ops": []})));
		assert_eq!(messages(&s.take_replies()), vec![unknown("s1", 3)], "{end}: after hello");
	}
}

#[test]
fn erasing_the_anchor_row_drops_the_surface_and_reports_gone() {
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(b"\x1b[2J");
	assert!(s.surfaces().is_empty());
	assert_eq!(messages(&s.take_replies()), vec![(
		"e".into(),
		json!({"ev": "gone", "sf": "s1", "ids": ["s1"]})
	)]);
}

#[test]
fn acks_coalesce_to_the_highest_rendered_frame_and_reach_mirrors() {
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	for seq in 1..=3 {
		s.feed(&msg("f", &json!({"sf": "s1", "s": seq, "ops": []})));
	}
	let key = key_of(&s);
	s.surface_rendered(key, 2);
	s.surface_rendered(key, 3);
	s.surface_rendered(key, 9);
	s.surface_event(&json!({"ev": "theme", "dark": false}));
	let input = messages(&s.take_surface_input());
	assert_eq!(input, vec![
		("e".into(), json!({"ev": "theme", "dark": false})),
		("e".into(), json!({"ev": "ack", "sf": "s1", "s": 3})),
	]);
	s.surface_rendered(key, 3);
	assert!(s.take_surface_input().is_empty(), "already acknowledged");
	s.close_live_surfaces();
	assert_eq!(s.surfaces().get(key).map(crate::Surface::state), Some(SurfaceState::Closed));
}

/// A program that adopts its surface over a new connection counts its frames
/// from 1 again: they are acknowledged although the last connection's went
/// further, and an ack that connection was still owed doesn't go out late.
#[test]
fn an_adopted_surfaces_frames_are_acknowledged_from_one_again() {
	let frame = |seq: u64| msg("f", &json!({"sf": "s1", "s": seq, "ops": []}));
	let ack = |seq: u64| (String::from("e"), json!({"ev": "ack", "sf": "s1", "s": seq}));
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	let key = key_of(&s);
	for seq in 1..=5 {
		s.feed(&frame(seq));
	}
	s.surface_rendered(key, 4);
	assert_eq!(messages(&s.take_surface_input()), vec![ack(4)]);
	s.surface_rendered(key, 5);
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	s.feed(&msg("o", &json!({"id": "s1", "adopt": true})));
	assert_eq!(key_of(&s), key, "the same surface");
	assert!(s.take_surface_input().is_empty(), "frame 5 was the last connection's");
	assert!(!s.surfaces().get(key).expect("s1").unacked(), "no frame yet");

	s.feed(&frame(1));
	assert!(s.surfaces().get(key).expect("s1").unacked());
	s.surface_rendered(key, 1);
	assert_eq!(messages(&s.take_surface_input()), vec![ack(1)], "drawn");
	assert!(!s.surfaces().get(key).expect("s1").unacked());
	s.feed(&frame(2));
	s.set_visibility(false);
	assert_eq!(messages(&s.take_surface_input()), vec![ack(2)], "hidden");
}

/// The stall of a window out of sight: no host draws its frames, which are
/// acknowledged as they apply instead, so the program never runs out of
/// credits.
#[test]
fn a_hidden_screen_acknowledges_frames_as_they_apply() {
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	let frame = |seq: u64| msg("f", &json!({"sf": "s1", "s": seq, "ops": []}));
	let ack = |seq: u64| (String::from("e"), json!({"ev": "ack", "sf": "s1", "s": seq}));
	s.feed(&frame(1));
	s.feed(&frame(2));
	assert!(s.take_surface_input().is_empty(), "shown: acknowledged once drawn");
	// Hidden before drawing them: no draw ever will.
	s.set_visibility(false);
	assert_eq!(messages(&s.take_surface_input()), vec![ack(2)]);
	for seq in 3..=5 {
		s.feed(&frame(seq));
		assert_eq!(messages(&s.take_surface_input()), vec![ack(seq)], "hidden frame {seq}");
	}
	s.set_visibility(false);
	assert!(s.take_surface_input().is_empty(), "still hidden: nothing new");
	// Shown again, frames wait for the draw.
	s.set_visibility(true);
	s.feed(&frame(6));
	assert!(s.take_surface_input().is_empty(), "shown again");
	s.surface_rendered(key_of(&s), 6);
	assert_eq!(messages(&s.take_surface_input()), vec![ack(6)]);
}

#[test]
fn repeated_visibility_is_idempotent_while_hiding_still_acks_applied_frames() {
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(b"\x1b[?2033h");
	assert_eq!(s.take_replies(), b"\x1b[?999;1n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	let frame = |seq: u64| msg("f", &json!({"sf": "s1", "s": seq, "ops": []}));
	let ack = |seq: u64| (String::from("e"), json!({"ev": "ack", "sf": "s1", "s": seq}));
	s.set_visibility(true);
	assert_eq!(s.take_replies(), b"\x1b[?999;1n", "unknown -> visible reports once");
	s.set_visibility(true);
	assert!(s.take_replies().is_empty(), "repeated visible sends nothing");
	s.feed(&frame(1));
	assert!(s.take_surface_input().is_empty(), "visible frame waits for draw");
	s.set_visibility(false);
	assert_eq!(s.take_replies(), b"\x1b[?999;2n");
	assert_eq!(messages(&s.take_surface_input()), vec![ack(1)]);
	s.set_visibility(false);
	assert!(s.take_replies().is_empty(), "repeated hidden sends nothing");
	assert!(s.take_surface_input().is_empty());
	s.feed(&frame(2));
	assert_eq!(messages(&s.take_surface_input()), vec![ack(2)]);
	s.set_visibility(true);
	assert_eq!(s.take_replies(), b"\x1b[?999;1n");
	s.feed(&frame(3));
	assert!(s.take_surface_input().is_empty(), "back in sight: waits for draw");
}

#[test]
fn selection_text_includes_the_surface_text() {
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	s.feed(b"before\r\n");
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "m", "k": "md", "p": {"text": "# Title"}},
				{"id": "t", "k": "text", "p": {"spans": [{"t": "a "}, {"t": "b"}]}},
			]}],
		]}),
	));
	s.feed(b"after");
	s.select((0, 0), (3, 19));
	assert_eq!(s.selection_text().as_deref(), Some("before\n# Title\na b\nafter"));
}

#[test]
fn ris_and_disabling_forget_surfaces() {
	let mut s = screen(10, 4, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(b"\x1bc");
	assert!(s.surfaces().is_empty());
	assert!(s.anchors().is_empty());
	s.set_surface_env(SurfaceEnv { enabled: false, ..s.surface_env() });
	s.feed(&msg("o", &json!({"id": "s1"})));
	assert!(s.surfaces().is_empty(), "ignored while disabled");
}

#[test]
fn a_block_screen_keeps_its_surfaces_with_program_surfaces_off() {
	let mut s = screen(20, 6, 100, crate::SURFACE_BUDGET);
	s.set_surface_env(SurfaceEnv { enabled: false, ..s.surface_env() });
	s.set_block_surfaces(true);
	s.feed(&msg("o", &json!({"id": "p", "role": "plugin.demo.dash"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "p", "s": 1, "ops": [
			["add", "main", "p", null, {"id": "main", "k": "col", "c": [
				{"id": "t", "k": "text", "p": {"spans": [{"t": "Refresh"}]}},
			]}],
		]}),
	));
	let surface = s
		.surfaces()
		.iter()
		.find(|x| x.role() == Some("plugin.demo.dash"))
		.expect("the block's surface is modeled");
	assert!(surface.doc().get("t").is_some(), "its frame applied");
}

/// The state of the newest surface with program id `id`.
fn state_of(s: &Screen, id: &str) -> Option<SurfaceState> {
	s.surfaces()
		.iter()
		.rev()
		.find(|x| x.id() == id)
		.map(crate::Surface::state)
}

#[test]
fn a_flow_surface_never_owns_the_pane_and_outlives_the_prompt() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(b"$ tool\r\n");
	s.feed(&msg("o", &json!({"id": "s1", "mode": "flow"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "t", "k": "text", "p": {"text": "widget"}},
			]}],
		]}),
	));
	let key = key_of(&s);
	assert_eq!(s.surfaces().get(key).map(crate::Surface::mode), Some(crate::SurfaceMode::Flow));
	assert_eq!(s.anchors(), vec![(1, key)]);
	assert_eq!(s.cursor_cell(), Some((2, 0)));
	assert_eq!(s.owning_anchor(), None, "the shell rows around it stay visible");
	s.feed(b"done\r\n");
	assert_eq!(rows_of(&s)[..3], ["$ tool", "", "done"]);
	// Back at the prompt the open surface is closed and kept, its anchor
	// and the cursor where the output left them.
	s.feed(b"\x1b]133;A\x07$ ");
	assert_eq!(s.surfaces().get(key).map(crate::Surface::state), Some(SurfaceState::Closed));
	assert_eq!(s.anchors(), vec![(1, key)]);
	assert_eq!(rows_of(&s)[..4], ["$ tool", "", "done", "$"]);
	s.select((0, 0), (3, 19));
	assert_eq!(s.selection_text().as_deref(), Some("$ tool\nwidget\ndone\n$ "));
	// A closed one stays through the next prompt too.
	s.feed(b"\r\n\x1b]133;A\x07$ ");
	assert_eq!(s.surfaces().get(key).map(crate::Surface::state), Some(SurfaceState::Closed));
	assert_eq!(s.anchors(), vec![(1, key)]);
}

#[test]
fn behind_a_conpty_a_flow_surface_takes_the_blank_row_left_for_it() {
	// The `ConPTY` keeps a screen of its own that never sees a row this
	// screen adds and writes at that screen's rows: the program leaves a
	// blank row (`tern ask` under Windows), which the anchor takes, moving
	// nothing, so PowerShell's prompt after `?` lands under the surface.
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(b"\x1b[?9001htop\r\n$ ? why\r\n\r\n");
	s.feed(&msg("o", &json!({"id": "s1", "mode": "flow"})));
	let key = key_of(&s);
	assert_eq!(s.cursor_cell(), Some((3, 0)), "the cursor stays");
	assert_eq!(s.anchors(), vec![(2, key)]);
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	// It repaints a row above and puts the prompt on its cursor's row.
	s.feed(b"\x1b[1;1Htop\x1b[4;1H\x1b]133;A\x07PS> ");
	assert_eq!(rows_of(&s)[..4], ["top", "$ ? why", "", "PS>"]);
	assert_eq!(s.anchors(), vec![(2, key)]);
	// With no blank row left for it the cursor moves below the anchor.
	s.feed(b"\r\n$ x\r\n");
	s.feed(&msg("o", &json!({"id": "s2", "mode": "flow"})));
	assert_eq!(s.cursor_cell(), Some((6, 0)));
}

#[test]
fn flow_surfaces_replace_only_each_other_and_need_the_main_screen() {
	let mut s = screen(20, 12, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	let session = key_of(&s);
	s.feed(&msg("o", &json!({"id": "f1", "mode": "flow"})));
	assert_eq!(state_of(&s, "s1"), Some(SurfaceState::Live), "an inline session stays open");
	assert_eq!(s.surfaces().live_id(), Some(session), "and on top");
	assert_eq!(s.owning_anchor().map(|(_, key)| key), Some(session));
	s.feed(&msg("o", &json!({"id": "f2", "mode": "flow"})));
	assert_eq!(state_of(&s, "f1"), Some(SurfaceState::Closed), "the previous flow is kept");
	assert_eq!(state_of(&s, "f2"), Some(SurfaceState::Live));
	assert_eq!(state_of(&s, "s1"), Some(SurfaceState::Live));
	// Inline and screen opens leave the flow surface alone.
	s.feed(&msg("o", &json!({"id": "s2"})));
	assert_eq!(state_of(&s, "s1"), Some(SurfaceState::Closed));
	s.feed(&msg("o", &json!({"id": "s3", "mode": "screen"})));
	s.feed(&msg("x", &json!({"id": "s3"})));
	assert_eq!(state_of(&s, "f2"), Some(SurfaceState::Live));
	s.feed(&msg("x", &json!({"id": "f2", "keep": false})));
	assert_eq!(state_of(&s, "f2"), None, "keep:false removes it");
	s.feed(&msg("o", &json!({"id": "f3", "mode": "flow"})));
	s.feed(&msg("x", &json!({"id": "f3", "keep": true})));
	assert_eq!(state_of(&s, "f3"), Some(SurfaceState::Closed));
	assert!(s.take_replies().is_empty());
	s.feed(b"\x1b[?1049h");
	s.feed(&msg("o", &json!({"id": "f4", "mode": "flow"})));
	assert_eq!(messages(&s.take_replies()), vec![(
		"e".into(),
		json!({"ev": "error", "sf": "f4", "msg": "flow surfaces need the main screen"})
	)]);
	assert_eq!(state_of(&s, "f4"), None);
}

#[test]
fn a_surface_that_does_not_listen_is_sent_nothing() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("q", &json!({"q": "hello", "v": [1]})));
	s.take_replies();
	s.feed(&msg("o", &json!({"id": "s1", "mode": "flow", "listen": false})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
		]}),
	));
	let key = key_of(&s);
	let quiet = s.surfaces().get(key).expect("s1");
	assert!(quiet.is_open() && !quiet.listens());
	assert!(!s.surfaces().listening());
	s.surface_rendered(key, 1);
	s.surface_event(&json!({"ev": "action", "sf": "s1", "id": "main"}));
	s.surface_event(&json!({"ev": "theme", "dark": false}));
	assert!(s.take_surface_input().is_empty(), "no acks or events");
	let unknown = |sf: &str| {
		(
			String::from("e"),
			json!({"ev": "error", "sf": sf, "s": 1, "msg": format!("unknown surface {sf}")}),
		)
	};
	s.feed(&msg("f", &json!({"sf": "s9", "s": 1, "ops": []})));
	assert!(s.take_replies().is_empty(), "no answers to its frames");
	// Something asking reads the answers again; the surface stays quiet.
	s.feed(&msg("q", &json!({"q": "hello", "v": [1]})));
	assert_eq!(messages(&s.take_replies())[0].1["r"], "hello");
	s.feed(&msg("f", &json!({"sf": "s9", "s": 1, "ops": []})));
	assert_eq!(messages(&s.take_replies()), vec![unknown("s9")]);
	s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": []})));
	s.surface_rendered(key, 2);
	assert!(s.take_surface_input().is_empty(), "still no acks");
	// A listening surface next to it hears only its own events.
	s.feed(&msg("o", &json!({"id": "s2"})));
	s.surface_event(&json!({"ev": "action", "sf": "s1", "id": "main"}));
	s.surface_event(&json!({"ev": "action", "sf": "s2", "id": "main"}));
	let input = messages(&s.take_surface_input());
	assert_eq!(input, vec![("e".into(), json!({"ev": "action", "sf": "s2", "id": "main"}))]);
	// Snapshots keep it quiet.
	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	let copied = copy.surfaces().get(key).expect("s1");
	assert!(copied.is_open() && !copied.listens());
	assert_eq!(copied.mode(), crate::SurfaceMode::Flow);
}

#[test]
fn errors_read_the_same_in_every_locale() {
	// Programs act on them (omp reopens its surface on `unknown surface <sf>`),
	// so the pane's language must not change them.
	let de = stencil_i18n::Locale::parse("de").expect("a locale");
	stencil_i18n::with_locale(de, || {
		let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
		s.feed(&msg("f", &json!({"sf": "s9", "s": 4, "ops": []})));
		let error = json!({"ev": "error", "sf": "s9", "s": 4, "msg": "unknown surface s9"});
		assert_eq!(messages(&s.take_replies()), vec![("e".into(), error)]);
	});
}

#[test]
fn stylesheets_are_set_replaced_and_removed_by_name_under_a_cap() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	let sheet = |name: &str, css: Value| msg("s", &json!({"sf": "s1", "name": name, "css": css}));
	let error = |msg: String| (String::from("e"), json!({"ev": "error", "sf": "s1", "msg": msg}));
	s.feed(&sheet("main", json!(".a{}")));
	assert_eq!(messages(&s.take_replies()), vec![error("unknown surface s1".into())]);
	s.feed(&msg("o", &json!({"id": "s1", "mode": "flow"})));
	let key = key_of(&s);
	let sheets = |s: &Screen| -> Vec<(String, String)> {
		s.surfaces()
			.get(key)
			.expect("s1")
			.sheets()
			.iter()
			.map(|x| (x.name.clone(), x.css.clone()))
			.collect()
	};
	let version = |s: &Screen| {
		s.surfaces()
			.get(key)
			.map_or_default(crate::Surface::sheets_version)
	};
	assert_eq!(version(&s), 0, "never had any");
	let mut last = 0;
	let mut accepted = |s: &mut Screen, bytes: &[u8]| {
		s.take_events();
		s.feed(bytes);
		assert!(s.take_replies().is_empty());
		assert!(s.take_events().contains(&crate::Event::SurfaceChanged(key)));
		assert!(version(s) > last, "every accepted sheet changes the version");
		last = version(s);
	};
	accepted(&mut s, &sheet("main", json!(".a{color:red}")));
	accepted(&mut s, &sheet("extra", json!(".b{}")));
	accepted(&mut s, &sheet("main", json!(".a{color:blue}")));
	// Without `sf`: the live surface.
	accepted(&mut s, &msg("s", &json!({"name": "third_3-x", "css": ".c{}"})));
	let want = |list: &[(&str, &str)]| -> Vec<(String, String)> {
		list
			.iter()
			.map(|&(n, c)| (n.to_owned(), c.to_owned()))
			.collect()
	};
	assert_eq!(
		sheets(&s),
		want(&[("main", ".a{color:blue}"), ("extra", ".b{}"), ("third_3-x", ".c{}")]),
		"a replaced sheet keeps its place"
	);
	let over = format!("stylesheets of s1 over {} bytes", super::MAX_SHEETS);
	let big = |name: &str, len: usize| {
		let body = json!({"sf": "s1", "name": name, "css": "x".repeat(len)});
		chunks("s", name, body.to_string().as_bytes(), 60_000)
	};
	let rejected = [
		(sheet("bad name", json!("x")), "bad sheet name".to_owned()),
		(sheet("", json!("x")), "bad sheet name".to_owned()),
		(sheet(&"a".repeat(65), json!("x")), "bad sheet name".to_owned()),
		(msg("s", &json!({"sf": "s1", "css": "x"})), "bad sheet name".to_owned()),
		(big("huge", super::MAX_SHEETS), over.clone()),
	];
	for (bytes, msg) in rejected {
		let before = (sheets(&s), version(&s));
		s.feed(&bytes);
		assert_eq!(messages(&s.take_replies()), vec![error(msg.clone())], "{msg}");
		assert_eq!((sheets(&s), version(&s)), before, "{msg}: nothing changes");
	}
	// `css` null, absent or empty removes.
	accepted(&mut s, &sheet("third_3-x", Value::Null));
	accepted(&mut s, &msg("s", &json!({"sf": "s1", "name": "extra"})));
	accepted(&mut s, &sheet("main", json!("")));
	assert!(sheets(&s).is_empty());
	// The cap counts every sheet but the one being replaced.
	accepted(&mut s, &big("whole", super::MAX_SHEETS));
	accepted(&mut s, &big("whole", super::MAX_SHEETS));
	s.feed(&sheet("one", json!("y")));
	assert_eq!(messages(&s.take_replies()), vec![error(over)]);
	assert_eq!(sheets(&s).len(), 1);
}

#[test]
fn stylesheets_survive_close_snapshots_and_history_seeding() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1", "mode": "flow"})));
	s.feed(&msg("t", &json!({"sf": "s1", "dark": {"accent": "#7aa2f7"}})));
	s.feed(&msg("s", &json!({"sf": "s1", "name": "main", "css": ".a{color:red}"})));
	s.feed(&msg("s", &json!({"sf": "s1", "name": "more", "css": ".b{}"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
		]}),
	));
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	let key = key_of(&s);
	let original = s.surfaces().get(key).expect("kept").sheets().to_vec();
	assert_eq!(original.len(), 2, "closing keeps the sheets");
	let saved = s.save();
	let copy = Screen::restore(&saved, Config::default()).expect("restores");
	let copied = copy.surfaces().get(key).expect("s1");
	assert_eq!(copied.mode(), crate::SurfaceMode::Flow);
	assert_eq!(copied.state(), SurfaceState::Closed);
	assert_eq!(copied.sheets(), original.as_slice());
	assert!(copied.sheets_version() > 0);
	assert_eq!(copy.save(), saved);
	let (next, bytes) = s.history_surfaces();
	let mut seeded = screen(20, 8, 100, crate::SURFACE_BUDGET);
	seeded.seed_surfaces(next, &bytes);
	let seed = seeded.surfaces().get(key).expect("seeded");
	assert_eq!(seed.mode(), crate::SurfaceMode::Flow);
	assert_eq!(seed.sheets(), original.as_slice());
}

#[test]
fn the_open_font_is_sans_only_when_asked_and_survives_snapshots() {
	use crate::SurfaceFont;
	let font_of = |font: Option<&str>| {
		let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
		let mut open = json!({"id": "s1", "mode": "flow"});
		if let Some(font) = font {
			open["font"] = font.into();
		}
		s.feed(&msg("o", &open));
		let key = key_of(&s);
		(s, key)
	};
	for (font, want) in [
		(None, SurfaceFont::Mono),
		(Some("mono"), SurfaceFont::Mono),
		(Some("serif"), SurfaceFont::Mono),
		(Some("Sans"), SurfaceFont::Mono),
		(Some("sans"), SurfaceFont::Sans),
	] {
		let (s, key) = font_of(font);
		assert_eq!(s.surfaces().get(key).expect("open").font(), want, "{font:?}");
	}
	let (mut s, key) = font_of(Some("sans"));
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert_eq!(copy.surfaces().get(key).expect("s1").font(), SurfaceFont::Sans);
	let (next, bytes) = s.history_surfaces();
	let mut seeded = screen(20, 8, 100, crate::SURFACE_BUDGET);
	seeded.seed_surfaces(next, &bytes);
	assert_eq!(seeded.surfaces().get(key).expect("seeded").font(), SurfaceFont::Sans);
}

#[test]
fn el_nodes_carry_primary_text() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1", "mode": "flow"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "e", "k": "el", "p": {"tag": "button", "text": "Run"}},
			]}],
			["text", "e", "append", " now"],
		]}),
	));
	assert!(s.take_replies().is_empty());
	assert_eq!(doc_of(&s).node_text("e"), Some("Run now"));
	assert_eq!(doc_of(&s).text(), "Run now\n");
}

#[test]
fn snapshots_carry_every_clocked_age_and_countdowns_stay_countdowns() {
	let mut s = screen(40, 8, 100, crate::SURFACE_BUDGET);
	s.set_surface_clock(1000);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "up", "k": "elapsed", "p": {"age": 2000}},
				{"id": "down", "k": "elapsed", "p": {"age": -10_000}},
				{"id": "over", "k": "elapsed", "p": {"age": -1000}},
				{"id": "t", "k": "tool", "p": {"name": "bash", "status": "running", "age": 500}},
				{"id": "a", "k": "agent", "p": {"status": "running",
					"stats": {"age": 5000, "tools": 1},
					"tool": {"name": "bash", "age": 1000},
					"retry": {"delay": 30_000, "age": 2000}}},
			]}],
		]}),
	));
	// The program updates `tools`, resending `stats` with the same age, and
	// starts a new tool step (a changed `tool.age`).
	s.set_surface_clock(3000);
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [
			["set", "a", {"stats": {"age": 5000, "tools": 2}, "tool": {"name": "read", "age": 100}}],
			["set", "down", {"format": "clock"}],
		]}),
	));
	assert!(s.take_replies().is_empty());
	s.set_surface_clock(4000);
	let mut copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	copy.set_surface_clock(4000);
	let doc = doc_of(&copy);
	let props = |id: &str| doc.get(id).expect("restored").props().clone();
	assert_eq!(props("up")["age"], 5000);
	assert_eq!(props("down")["age"], -7000, "a countdown 3 s in has 7 s left");
	assert_eq!(props("over")["age"], -1, "an ended countdown replays as one, not a count-up");
	assert_eq!(props("t")["age"], 3500, "a running tool's age advances");
	let agent = props("a");
	assert_eq!(
		agent["stats"],
		json!({"age": 8000, "tools": 2}),
		"an unchanged nested age keeps running"
	);
	assert_eq!(agent["tool"], json!({"name": "read", "age": 1100}), "a changed one restarts");
	assert_eq!(agent["retry"]["age"], 5000);
	// The restored ages keep counting from the replay.
	copy.set_surface_clock(6000);
	let doc = doc_of(&copy);
	let age = |id: &str| doc.get(id).and_then(|n| n.age_at(6000));
	assert_eq!(age("down"), Some(-5000));
	assert_eq!(age("over"), Some(1999), "past its end: the renderer shows zero");
	assert_eq!(doc.get("a").and_then(|n| n.nested_age_at("stats", 6000)), Some(10_000));
}

#[test]
fn every_snapshot_carries_the_changes_since_the_one_before() {
	// Each snapshot copies the blocks an earlier one wrote while their
	// stamps hold still: none may come back as it was before a change.
	for seed in 1..20_u64 {
		let mut rng = Rng(seed.wrapping_mul(0x2f8b_3c4d_a1e5_9077));
		let mut s = screen(24, 5, 200, crate::SURFACE_BUDGET);
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&msg("f", &regions()));
		for seq in 1..40 {
			s.feed(&msg("f", &random_frame(&mut rng, seq)));
			let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
			assert_eq!(doc_of(&copy).to_wire(), doc_of(&s).to_wire(), "seed {seed}, frame {seq}");
			assert_eq!(settled(doc_of(&copy)), settled(doc_of(&s)), "seed {seed}, frame {seq}");
			assert_eq!(doc_of(&copy).focus(), doc_of(&s).focus(), "seed {seed}, frame {seq}");
		}
	}
}

#[test]
fn a_snapshot_advances_the_ages_in_blocks_an_earlier_one_wrote() {
	let mut s = screen(40, 8, 100, crate::SURFACE_BUDGET);
	s.set_surface_clock(1000);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "turn", "k": "card", "c": [
					{"id": "up", "k": "elapsed", "p": {"age": 2000, "format": "short"}},
					{"id": "a", "k": "agent", "p": {"status": "running",
						"stats": {"age": 5000, "tools": 1}}},
				]},
				{"id": "t", "k": "tool", "p": {"name": "bash", "status": "running", "age": 500}},
			]}],
		]}),
	));
	s.set_surface_clock(2000);
	let early = s.save();
	// Nothing changes but the clock.
	s.set_surface_clock(4000);
	let late = s.save();
	assert_ne!(early, late);
	let copy = Screen::restore(&late, Config::default()).expect("restores");
	let doc = doc_of(&copy);
	let props = |id: &str| doc.get(id).expect("restored").props().clone();
	assert_eq!(props("up")["age"], 5000);
	assert_eq!(props("a")["stats"], json!({"age": 8000, "tools": 1}));
	assert_eq!(props("t")["age"], 3500);
}

#[test]
fn a_stopped_timer_leaves_later_snapshots_unchanged() {
	let mut s = screen(40, 8, 100, crate::SURFACE_BUDGET);
	s.set_surface_clock(1000);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "run", "k": "elapsed", "p": {"age": 1479, "format": "short", "stopped": 1479}},
			]}],
		]}),
	));
	s.set_surface_clock(2000);
	let early = s.save();
	s.set_surface_clock(60_000);
	assert_eq!(s.save(), early, "only the clock moved");
	let copy = Screen::restore(&early, Config::default()).expect("restores");
	let props = doc_of(&copy).get("run").expect("restored").props().clone();
	assert_eq!(props["age"], 1479);
	assert_eq!(props["stopped"], 1479);
	// Started again, it counts from when its age arrived.
	s.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": [["set", "run", {"stopped": null}]]})));
	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert_eq!(doc_of(&copy).get("run").expect("restored").props()["age"], 60_479);
}

/// The bodies of the `f` messages in `bytes`, in order.
fn frame_pieces(bytes: &[u8]) -> Vec<Vec<u8>> {
	let text = std::str::from_utf8(bytes).expect("utf-8");
	text
		.split("\x1b_tsp;")
		.skip(1)
		.filter_map(|m| m.split("\x1b\\").next())
		.filter(|m| m.starts_with("f;"))
		.map(|m| super::wire::split(m.as_bytes()).expect("a message").body)
		.collect()
}

#[test]
fn snapshot_replay_never_cuts_a_chunk_before_a_parameter_shaped_segment() {
	let marker = "abc=def;ghi";
	let build = |pad: usize| {
		let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
		s.feed(&msg("o", &json!({"id": "s1", "mode": "flow"})));
		let text = format!("{}{marker}", ".".repeat(pad));
		s.feed(&msg(
			"f",
			&json!({"sf": "s1", "s": 1, "ops": [
				["add", "t", "s1", null, {"id": "t", "k": "text", "p": {"text": text}}],
			]}),
		));
		s
	};
	// Pad the text so the replay's chunk size falls right on the marker.
	let pieces = frame_pieces(&build(70_000).history_surfaces().1);
	let size = pieces[0].len();
	let at = pieces
		.concat()
		.windows(marker.len())
		.position(|w| w == marker.as_bytes())
		.expect("the marker");
	let s = build(70_000 - (at - size));
	assert!(
		frame_pieces(&s.history_surfaces().1).concat()[size..].starts_with(marker.as_bytes()),
		"a fixed-size cut would start a chunk with the marker"
	);
	let saved = s.save();
	let copy = Screen::restore(&saved, Config::default()).expect("restores");
	assert_eq!(doc_of(&copy).to_wire(), doc_of(&s).to_wire());
	assert_eq!(copy.save(), saved);
}

#[test]
fn a_program_cannot_pick_surface_keys() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&apc("o", "key=40;buf=a", br#"{"id":"s1","mode":"flow"}"#));
	let key = key_of(&s);
	assert_ne!(key.get(), 40, "key= is the snapshot's, not the program's");
	s.feed(&apc("o", &format!("key={}", key.get()), br#"{"id":"s2","mode":"flow"}"#));
	let errors: Vec<Value> = messages(&s.take_replies())
		.into_iter()
		.map(|(_, body)| body)
		.filter(|body| body["ev"] == "error")
		.collect();
	assert!(errors.is_empty(), "{errors:?}");
	assert!(s.surfaces().iter().any(|x| x.id() == "s2"));
}

#[test]
fn a_hovercard_prop_becomes_a_card_kept_out_of_the_tree_and_diffed_on_replace() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("f", &regions()));
	let card = |pct: u32| {
		json!({"k": "col", "p": {"role": "omp.jobs.hovercard"}, "c": [
			{"k": "text", "id": "ignored", "p": {"text": "bench"}},
			{"k": "nope"},
			{"k": "meter", "p": {"value": pct, "max": 100}},
		]})
	};
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "pill", "dock", null, {"id": "pill", "k": "text",
				"p": {"text": "2 jobs", "hovercard": card(40)}}],
		]}),
	));
	assert!(s.take_replies().is_empty());
	let doc = doc_of(&s);
	doc.check();
	let pill = doc.get("pill").expect("pill");
	assert!(pill.children().is_empty(), "the card is no child");
	let root = doc.get(pill.card().expect("a card")).expect("its root");
	assert_eq!(root.id(), "pill::hovercard");
	assert_eq!(root.parent(), Some("pill"));
	// Ids follow the tree; what is no node is left out, keeping its index.
	let kids: Vec<&str> = doc.children(root).map(|n| n.id()).collect();
	assert_eq!(kids, ["pill::hovercard/0", "pill::hovercard/2"]);
	assert_eq!(doc.node_text("pill::hovercard/0"), Some("bench"));
	let version = |id: &str| doc.get(id).expect("card node").version();
	let (text_v, meter_v) = (version("pill::hovercard/0"), version("pill::hovercard/2"));
	// The prop stays as sent: a snapshot carries it unchanged.
	assert_eq!(doc.subtree_wire("pill").expect("pill")["p"]["hovercard"], card(40));

	// Ops never reach card nodes.
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [["set", "pill::hovercard/0", {"text": "x"}]]}),
	));
	let errors: Vec<Value> = messages(&s.take_replies())
		.into_iter()
		.filter(|(_, body)| body["ev"] == "error")
		.map(|(_, body)| body["msg"].clone())
		.collect();
	assert_eq!(errors, [json!("unknown id pill::hovercard/0")]);
	assert_eq!(doc_of(&s).node_text("pill::hovercard/0"), Some("bench"));

	// Replacing it keeps the unchanged nodes' stamps and stamps the rest.
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 3, "ops": [["set", "pill", {"hovercard": card(55)}]]}),
	));
	let doc = doc_of(&s);
	doc.check();
	assert_eq!(doc.get("pill::hovercard/0").expect("text").version(), text_v, "unchanged");
	let meter = doc.get("pill::hovercard/2").expect("meter");
	assert!(meter.version() > meter_v, "changed");
	assert_eq!(meter.prop("value"), Some(&json!(55)));
	assert!(doc.get("pill").expect("pill").subtree() >= meter.subtree());

	// A child of another kind under an unchanged parent is counted as such.
	let mut other = card(55);
	other["c"][0] = json!({"k": "image", "p": {"alt": "bench"}});
	s.feed(&msg("f", &json!({"sf": "s1", "s": 4, "ops": [["set", "pill", {"hovercard": other}]]})));
	doc_of(&s).check();

	// A snapshot rebuilds it.
	let saved = s.save();
	let copy = Screen::restore(&saved, Config::default()).expect("restores");
	let restored = copy.surfaces().iter().last().expect("s1").doc();
	restored.check();
	assert_eq!(
		restored
			.get("pill::hovercard/2")
			.expect("meter")
			.prop("value"),
		Some(&json!(55))
	);

	// `null` takes it away, and so does deleting its host.
	s.feed(&msg("f", &json!({"sf": "s1", "s": 5, "ops": [["set", "pill", {"hovercard": null}]]})));
	let doc = doc_of(&s);
	doc.check();
	assert_eq!(doc.get("pill").expect("pill").card(), None);
	assert!(doc.get("pill::hovercard").is_none());
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 6, "ops": [["set", "pill", {"hovercard": card(1)}]]}),
	));
	s.feed(&msg("f", &json!({"sf": "s1", "s": 7, "ops": [["del", "pill"]]})));
	let doc = doc_of(&s);
	doc.check();
	assert!(doc.get("pill::hovercard/2").is_none());
}

#[test]
fn a_code_folds_hovercards_become_part_cards_diffed_on_replace() {
	let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
	s.feed(&msg("o", &json!({"id": "s1"})));
	s.feed(&msg("f", &regions()));
	let hi = |text: &str| json!({"k": "text", "p": {"text": text}});
	let folds =
		|first: Value| json!([{"from": 1, "to": 3, "hovercard": first}, {"from": 5, "to": 6}]);
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			["add", "src", "main", null, {"id": "src", "k": "code",
				"p": {"text": "a\nb\nc\nd\ne\nf", "folds": folds(hi("hi"))}}],
		]}),
	));
	assert!(s.take_replies().is_empty());
	let doc = doc_of(&s);
	doc.check();
	let src = doc.get("src").expect("src");
	assert_eq!(src.card(), None, "no card of its own");
	assert_eq!(src.part_card("folds.0"), Some("src::folds.0::hovercard"));
	assert_eq!(src.part_card("folds.1"), None, "a fold without a card");
	assert!(src.children().is_empty(), "the card is no child");
	let root = doc.get("src::folds.0::hovercard").expect("its root");
	assert!(root.is_card());
	assert_eq!(root.parent(), Some("src"));
	assert_eq!(doc.node_text("src::folds.0::hovercard"), Some("hi"));
	let version = root.version();

	// An equal tree keeps its stamps, a changed one is stamped again.
	let set = |s: &mut Screen, seq: u32, props: Value| {
		s.feed(&msg("f", &json!({"sf": "s1", "s": seq, "ops": [["set", "src", props]]})));
		assert!(s.take_replies().is_empty());
	};
	set(&mut s, 2, json!({"folds": folds(hi("hi"))}));
	let doc = doc_of(&s);
	doc.check();
	assert_eq!(doc.get("src::folds.0::hovercard").expect("root").version(), version, "unchanged");
	set(&mut s, 3, json!({"folds": folds(hi("there"))}));
	let doc = doc_of(&s);
	doc.check();
	let root = doc.get("src::folds.0::hovercard").expect("root");
	assert!(root.version() > version, "changed");
	assert_eq!(root.text(), "there");
	assert!(doc.get("src").expect("src").subtree() >= root.subtree());

	// A card moving to another fold follows it; one dropped goes.
	set(
		&mut s,
		4,
		json!({"folds": [{"from": 1, "to": 3}, {"from": 5, "to": 6, "hovercard": hi("x")}]}),
	);
	let doc = doc_of(&s);
	doc.check();
	let src = doc.get("src").expect("src");
	assert_eq!(src.part_card("folds.0"), None);
	assert!(doc.get("src::folds.0::hovercard").is_none());
	assert_eq!(src.part_card("folds.1"), Some("src::folds.1::hovercard"));
	set(&mut s, 5, json!({"folds": null}));
	let doc = doc_of(&s);
	doc.check();
	assert_eq!(doc.get("src").expect("src").part_card("folds.1"), None);
	assert!(doc.get("src::folds.1::hovercard").is_none());

	// Deleting the host drops its part cards.
	set(&mut s, 6, json!({"folds": folds(hi("hi"))}));
	s.feed(&msg("f", &json!({"sf": "s1", "s": 7, "ops": [["del", "src"]]})));
	let doc = doc_of(&s);
	doc.check();
	assert!(doc.get("src::folds.0::hovercard").is_none());
}

#[test]
fn a_surface_is_a_chat_by_its_open_or_by_omps_role_and_stays_one_across_a_snapshot() {
	let open = |body: Value| {
		let mut s = screen(80, 24, 100, 1 << 20);
		s.feed(&msg("o", &body));
		s
	};
	let flags = |s: &Screen| {
		let surface = s.surfaces().live().expect("live");
		(surface.chat(), surface.chat_styled())
	};
	assert_eq!(flags(&open(json!({"id": "s1"}))), (false, false));
	assert_eq!(flags(&open(json!({"id": "s1", "role": "mine.session"}))), (false, false));
	assert_eq!(flags(&open(json!({"id": "s1", "chat": "yes"}))), (false, false), "not a boolean");
	assert_eq!(flags(&open(json!({"id": "s1", "role": "omp.session"}))), (true, true));
	// omp's other pages wear the chat style without being the session.
	assert_eq!(flags(&open(json!({"id": "s1", "role": "omp.rewind"}))), (false, true));
	let s = open(json!({"id": "s1", "mode": "screen", "role": "mine.session", "chat": true}));
	assert_eq!(flags(&s), (true, true));
	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	assert_eq!(flags(&copy), (true, true), "a window attaching later sees a chat too");
}

#[test]
fn an_adopted_surface_is_a_chat_as_its_new_open_says() {
	let mut s = screen(80, 24, 100, 1 << 20);
	s.feed(&msg("o", &json!({"id": "s1", "chat": true})));
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	s.feed(&msg("o", &json!({"id": "s1", "adopt": true})));
	assert!(!s.surfaces().live().expect("adopted").chat());
	s.feed(&msg("x", &json!({"id": "s1", "keep": true})));
	s.feed(&msg("o", &json!({"id": "s1", "adopt": true, "chat": true})));
	assert!(s.surfaces().live().expect("adopted").chat());
}

#[test]
fn a_part_prop_decides_alone_and_omps_roles_stand_in_without_one() {
	use crate::surface::part::{self, Chat};

	let mut s = screen(80, 24, 100, 1 << 20);
	s.feed(&msg("o", &json!({"id": "s1"})));
	let node =
		|id: &str, k: &str, p: Value| json!(["add", id, "s1", null, {"id": id, "k": k, "p": p}]);
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 1, "ops": [
			node("plain", "col", json!({})),
			node("mine", "card", json!({"role": "mine.turn", "chatPart": "prompt"})),
			node("user", "card", json!({"role": "omp.user"})),
			node("synthetic", "card", json!({"role": "omp.user.synthetic"})),
			node("unknown", "card", json!({"role": "omp.user", "chatPart": "elsewhere"})),
			node("reply", "col", json!({"role": "omp.assistant"})),
			node("rewound", "col", json!({"role": "omp.assistant.rewound"})),
			node("not-reply", "col", json!({"role": "omp.assistant", "chatPart": "notice"})),
			node("thought", "section", json!({"role": "omp.thinking"})),
			node("streaming", "section", json!({"role": "omp.thinking.live"})),
			node("done", "section", json!({"role": "omp.thinking.live", "live": false})),
			node("thinking", "section", json!({"chatPart": "thought", "live": true})),
			node("warning", "text", json!({"role": "omp.notice.warning"})),
			node("bare-notice", "text", json!({"role": "omp.notice"})),
			node("editor", "col", json!({"role": "omp.editor"})),
			node("ask", "col", json!({"role": "omp.editor.ask"})),
			node("crumb", "text", json!({"role": "omp.composer.crumb"})),
			node("own-bar", "row", json!({"role": "omp.composer.model", "composerPart": "bar"})),
			node("own-ask", "col", json!({"composerPart": "composer", "ask": true})),
			node("chip", "text", json!({"role": "omp.status.model"})),
		]}),
	));
	let doc = doc_of(&s);
	let get = |id: &str| doc.get(id).expect("added");
	let chat = |id: &str| part::chat(get(id));

	assert_eq!(chat("plain"), None);
	assert_eq!(chat("mine"), Some(Chat::Prompt));
	assert_eq!(chat("user"), Some(Chat::Prompt));
	assert_eq!(chat("synthetic"), None, "only omp's own prompt role");
	assert_eq!(chat("unknown"), None, "a prop naming no part beats the role");
	assert_eq!(chat("reply"), Some(Chat::Reply));
	assert_eq!(chat("rewound"), None, "a rewound reply is no turn");
	assert!(part::reply_shaped(get("rewound")) && part::reply_shaped(get("reply")));
	assert!(!part::reply_shaped(get("not-reply")) && chat("not-reply") == Some(Chat::Notice));
	assert_eq!(chat("warning"), Some(Chat::Notice));
	assert_eq!(chat("bare-notice"), None);

	for id in ["thought", "streaming", "done", "thinking"] {
		assert_eq!(chat(id), Some(Chat::Thought), "{id}");
	}
	let live: Vec<bool> = ["thought", "streaming", "done", "thinking"]
		.into_iter()
		.map(|id| part::live(get(id)))
		.collect();
	assert_eq!(live, [false, true, false, true]);

	assert_eq!(part::composer(get("editor")), Some("composer"));
	assert_eq!(part::composer(get("ask")), Some("composer"));
	assert_eq!(part::composer(get("crumb")), Some("crumb"));
	assert_eq!(part::composer(get("own-bar")), Some("bar"));
	assert_eq!(part::composer(get("plain")), None);
	assert!(part::asks(get("ask")) && part::asks(get("own-ask")) && !part::asks(get("editor")));
	let prompts: Vec<bool> = ["editor", "ask", "crumb", "own-bar", "own-ask", "plain"]
		.into_iter()
		.map(|id| part::takes_prompts(get(id)))
		.collect();
	assert_eq!(prompts, [true, false, true, true, false, false]);
	assert!(part::model(get("chip")) && !part::model(get("own-bar")));
}

#[test]
fn a_document_read_anew_at_the_same_sequence_is_a_revision_no_reader_has_seen() {
	let open = |text: &str| {
		let mut s = screen(20, 8, 100, crate::SURFACE_BUDGET);
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&msg("f", &regions()));
		s.feed(&msg(
			"f",
			&json!({"sf": "s1", "s": 1, "ops": [
				["add", "a", "main", null, {"id": "a", "k": "text", "p": {"text": text}}],
			]}),
		));
		s
	};
	let (mut first, second) = (open("one"), open("two"));
	let (a, b) = (doc_of(&first), doc_of(&second));
	let (na, nb) = (a.get("a").expect("a"), b.get("a").expect("a"));
	assert_eq!(na.version(), nb.version(), "the same ops stamp the same sequence");
	let (ea, eb) = (a.node_epoch(na), b.node_epoch(nb));
	assert_ne!(ea, eb, "the instance tells them apart");
	assert!(eb.newer_than(Some(ea)) && ea.newer_than(Some(eb)), "neither reader saw the other");
	assert_eq!(eb.baseline(Some(ea)), None, "no incremental read across instances");
	assert_ne!(ea.stamp(), eb.stamp(), "a u64 cache keyed by the stamp draws again");
	assert_eq!(ea.stamp(), a.node_epoch(na).stamp(), "equal revisions stamp alike");
	assert!(eb.newer_than(None));

	// Within an instance, sequences order revisions.
	let one = first.save();
	first.feed(&msg("f", &json!({"sf": "s1", "s": 2, "ops": [["set", "a", {"text": "uno"}]]})));
	let doc = doc_of(&first);
	let later = doc.node_epoch(doc.get("a").expect("a"));
	assert!(later.newer_than(Some(ea)) && !ea.newer_than(Some(later)));
	assert!(!later.newer_than(Some(later)));
	assert_eq!(later.baseline(Some(ea)), Some(ea));
	assert_eq!(ea.next().map(|e| e.instance()), Some(ea.instance()));

	// A snapshot restored is another instance, whatever its sequence.
	let copy = Screen::restore(&first.save(), Config::default()).expect("restores");
	let restored = copy.surfaces().iter().last().expect("s1").doc();
	let back = restored.node_epoch(restored.get("a").expect("a"));
	assert!(back.newer_than(Some(later)));
	assert_eq!(back.baseline(Some(later)), None);
	assert_ne!(back.stamp(), later.stamp());
	// Replays of two snapshots of other contents stamp identical sequences:
	// only the instance keeps a view from taking one for the other.
	let earlier = Screen::restore(&one, Config::default()).expect("restores");
	let replayed = earlier.surfaces().iter().last().expect("s1").doc();
	let node = replayed.get("a").expect("a");
	assert_eq!(node.version(), restored.get("a").expect("a").version());
	assert_ne!(replayed.node_epoch(node), back);
	assert_ne!(node.prop("text"), restored.get("a").expect("a").prop("text"));
}

/// A chat surface `s1` holding `turns` turns in `main` (a prompt `p{n}` and
/// work blocks `w{n}.0` to `w{n}.2`, each with a text child), a composer
/// in `dock` (editor `ed`, focused) and a toast in `layer`.
fn hibernation_screen(turns: usize) -> Screen {
	let mut s = screen(80, 24, 100, 1 << 24);
	s.feed(&msg("o", &json!({"id": "s1", "chat": true})));
	let mut ops = vec![
		json!(["add", "main", "s1", null, {"id": "main", "k": "col"}]),
		json!(["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "draft"}},
			]},
		]}]),
		json!(["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
			{"id": "toast", "k": "toast", "p": {"text": "saved"}},
		]}]),
	];
	for turn in 0..turns {
		let prompt = format!("p{turn}");
		ops.push(json!(["add", prompt, "main", null, {
			"id": prompt, "k": "text", "p": {"chatPart": "prompt", "text": format!("Question {turn}")},
		}]));
		for work in 0..3 {
			let id = format!("w{turn}.{work}");
			ops.push(json!(["add", id, "main", null, {"id": id, "k": "col", "c": [
				{"id": format!("{id}.t"), "k": "text", "p": {"text": format!("Answer {turn} part {work} Needle")}},
			]}]));
		}
	}
	ops.push(json!(["focus", "ed"]));
	s.feed(&msg("f", &json!({"sf": "s1", "s": 1, "ops": ops})));
	s
}

/// The newest surface `s1`.
fn surface_s1(s: &Screen) -> &Surface {
	s.surfaces()
		.iter()
		.rev()
		.find(|x| x.id() == "s1")
		.expect("s1")
}

/// The ids of `main`'s blocks, in order.
fn main_ids(doc: &Document) -> Vec<String> {
	doc.get("main")
		.expect("main")
		.children()
		.iter()
		.map(|id| id.to_string())
		.collect()
}

/// The archive of [`hibernation_screen`]'s ten turns in chunks of at least
/// six blocks: two turns (eight blocks) each.
fn ten_turn_archive() -> (Vec<String>, FrozenSurfaceArchive) {
	let s = hibernation_screen(10);
	let surface = surface_s1(&s);
	let archive = FrozenSurfaceArchive::from_surface(surface, &HashMap::<String, f32>::new(), 6)
		.expect("a main region");
	(main_ids(surface.doc()), archive)
}

#[test]
fn chunks_end_only_before_a_prompt_so_no_turn_is_split() {
	let (ids, archive) = ten_turn_archive();
	let header = &archive.header;
	assert_eq!(header.total_blocks, 40);
	assert_eq!(header.chunks.len(), 5, "{:?}", header.chunks);
	let mut start = 0;
	for (at, meta) in header.chunks.iter().enumerate() {
		let chunk = archive.decode_chunk(meta.index).expect("decodes");
		assert_eq!(meta.index as usize, at);
		assert_eq!(meta.start_block, start);
		assert_eq!(meta.block_count as usize, chunk.top_ids.len());
		assert_eq!(meta.prompt_count, 2);
		assert!(chunk.top_ids[0].starts_with('p'), "a chunk starts a turn: {:?}", chunk.top_ids);
		assert_eq!(chunk.top_ids.len() % 4, 0, "whole turns only");
		assert_eq!(meta.first_block_id, chunk.top_ids[0]);
		assert_eq!(&meta.last_block_id, chunk.top_ids.last().expect("blocks"));
		assert!(meta.estimated_height_px >= 40.0 * 8.0);
		let start_at = start as usize;
		assert_eq!(chunk.top_ids, ids[start_at..start_at + chunk.top_ids.len()]);
		start += meta.block_count;
	}
	// A target over the whole transcript keeps it in one chunk.
	let s = hibernation_screen(3);
	let one = FrozenSurfaceArchive::from_surface(surface_s1(&s), &HashMap::<String, f32>::new(), 64)
		.expect("a main region");
	assert_eq!(one.header.chunks.len(), 1);
	// Measured heights win over the estimate.
	let heights: HashMap<String, f32> = main_ids(surface_s1(&s).doc())
		.into_iter()
		.map(|id| (id, 10.0))
		.collect();
	let measured =
		FrozenSurfaceArchive::from_surface(surface_s1(&s), &heights, 64).expect("a main region");
	assert!((measured.header.chunks[0].estimated_height_px - 120.0).abs() < f32::EPSILON);
}

#[test]
fn an_archive_round_trips_and_is_searched_without_building_it() {
	let (_, archive) = ten_turn_archive();
	let bytes = archive.encode();
	assert_eq!(FrozenSurfaceArchive::decode(&bytes).as_ref(), Some(&archive));
	assert!(FrozenSurfaceArchive::decode(&bytes[..bytes.len() - 1]).is_none(), "truncated");
	let mut old = bytes;
	old[..8].copy_from_slice(b"TSFA0001");
	assert!(FrozenSurfaceArchive::decode(&old).is_none(), "another format");
	let header = FrozenSurfaceHeader::decode(&archive.encode_header()).expect("header");
	assert_eq!(header, archive.header);
	assert_eq!(header.focus.as_deref(), Some("ed"));
	let raw = archive.raw_chunk(1).expect("chunk 1");
	let chunk = DecodedChunk::decode(1, raw).expect("decodes");
	assert_eq!(chunk.index, 1);
	assert_eq!(chunk.top_ids[0], "p2");
	assert_eq!(chunk.nodes[1]["c"][0]["p"]["text"], "Answer 2 part 0 Needle");
	assert_eq!(archive.decode_chunk(1), Some(chunk));
	assert!(archive.raw_chunk(5).is_none());
	assert!(DecodedChunk::decode(0, b"junk").is_none());

	let sensitive = archive.search_text("Needle", true, &[]);
	assert_eq!(sensitive.len(), 30);
	assert!(
		sensitive
			.iter()
			.all(|hit| hit.count == 1 && hit.block_id.starts_with('w'))
	);
	assert!(archive.search_text("needle", true, &[]).is_empty());
	assert_eq!(archive.search_text("needle", false, &[]), sensitive);
	let hits = archive.search_text("question 7", false, &[]);
	assert_eq!(hits.len(), 1);
	assert_eq!((hits[0].chunk, hits[0].block_id.as_str()), (3, "p7"));
	assert!(archive.search_text("", false, &[]).is_empty());
	assert!(archive.search_text("question 7", false, &[3]).is_empty());
}

#[test]
fn a_paged_surface_splices_chunks_in_order_and_evicts_them_whole() {
	let (ids, archive) = ten_turn_archive();
	let key = SurfaceId::new(99).expect("nonzero");
	let tail = [archive.decode_chunk(4).expect("chunk 4")];
	let mut surface = Surface::from_frozen_tail(key, &archive.header, &tail);
	assert_eq!(surface.state(), SurfaceState::Hibernated);
	assert!(surface.has_dock() && !surface.is_open() && !surface.listens());
	assert!(surface.chat());
	assert_eq!(main_ids(surface.doc()), ids[32..]);
	assert_eq!(surface.doc().focus(), Some("ed"));
	assert!(surface.doc().get("layer").is_none(), "layer is never frozen");
	assert_eq!(surface.loaded_chunk_ids(4), Some(&ids[32..]));

	for index in [1, 3, 2, 0] {
		let chunk = archive.decode_chunk(index).expect("chunk");
		assert!(surface.splice_chunk(chunk), "chunk {index}");
	}
	assert!(!surface.splice_chunk(archive.decode_chunk(2).expect("chunk")), "already loaded");
	let mut out_of_range = archive.decode_chunk(2).expect("chunk");
	out_of_range.index = 9;
	assert!(!surface.splice_chunk(out_of_range));
	assert_eq!(main_ids(surface.doc()), ids, "the transcript's own order");
	surface.doc().check();

	let epoch = surface.doc().epoch();
	assert!(surface.evict_chunk(2, Some(512.0)));
	assert!(surface.doc().epoch().newer_than(Some(epoch)));
	assert!(surface.doc().get("w4.0").is_none());
	assert!(surface.doc().get("w4.0.t").is_none(), "descendants go too");
	assert_eq!(main_ids(surface.doc()).len(), 32);
	let paged = surface.paged().expect("paged");
	assert!((paged.chunks[2].estimated_height_px - 512.0).abs() < f32::EPSILON);
	assert!(!paged.is_loaded(2));
	assert_eq!(paged.chunk_of_block("w6.1"), Some(3));
	assert_eq!(paged.chunk_of_block("w4.1"), None);
	assert!(!surface.evict_chunk(2, Some(1.0)), "idempotent");
	let paged = surface.paged().expect("paged");
	assert!((paged.chunks[2].estimated_height_px - 512.0).abs() < f32::EPSILON);
	assert_eq!(surface.loaded_chunk_ids(2), None);
	surface.doc().check();

	assert!(surface.splice_chunk(archive.decode_chunk(2).expect("chunk")));
	assert_eq!(main_ids(surface.doc()), ids);
	surface.doc().check();
}

#[test]
fn a_page_read_uses_archive_relative_offsets_and_respects_section_bounds() {
	use std::io::Cursor;

	let (_, archive) = ten_turn_archive();
	let encoded = archive.encode();
	let mut file = Cursor::new([b"earlier sections".as_slice(), &encoded, b"following"].concat());
	let start = b"earlier sections".len() as u64;
	let len = encoded.len() as u64;
	file.set_position(start);
	let bytes = FrozenSurfaceArchive::read_chunk(&mut file, len, 2)
		.unwrap()
		.unwrap();
	assert_eq!(bytes, archive.raw_chunk(2).unwrap());
	let end = file.position() - start;
	assert!(end < len, "reading a middle page stops before the next one");
	file.set_position(start);
	assert!(FrozenSurfaceArchive::read_chunk(&mut file, end - 1, 2).is_err());
	file.set_position(start);
	assert!(
		FrozenSurfaceArchive::read_chunk(&mut file, len, 5)
			.unwrap()
			.is_none()
	);
}

#[test]
fn frozen_find_matches_styled_runs_data_and_unicode_without_decoding_pages() {
	let mut s = hibernation_screen(1);
	s.feed(&msg(
		"f",
		&json!({"sf":"s1", "s":2, "ops":[
			["set", "p0", {
				"spans":[{"t":"spa"},{"t":"ns Σ"}], "head":[{"t":"Σ"}], "label":[{"t":"Σ"}],
				"detail":[{"t":"Σ"}], "value":[{"t":"Σ"}], "title":"Σ", "lines":["Σ"],
				"hunks":[{"lines":[{"text":"Σ"}]}]
			}],
			["add", "data", "main", null, {"id":"data","k":"table","p":{
				"cols":[{"id":"first","head":"Heading"}],
				"rows":[{"id":"row","cells":{"first":{"badge":{"text":"Σ"}}}}]
			}}]
		]}),
	));
	let live = surface_s1(&s);
	let mut archive =
		FrozenSurfaceArchive::from_surface(live, &HashMap::<String, f32>::new(), 10).unwrap();
	let meta = &archive.header.chunks[0];
	archive.chunk_data[..meta.byte_len as usize].fill(0);
	assert!(archive.decode_chunk(0).is_none(), "search must not depend on the page payload");
	let hot = crate::searchable_text(live.doc().get("p0").unwrap());
	assert!(hot.contains("spans Σ"));
	assert_eq!(hot.matches('Σ').count(), 8);
	let hits = archive.search_text("ς", false, &[]);
	assert_eq!(
		hits
			.iter()
			.map(|h| (h.block_id.as_str(), h.count))
			.collect::<Vec<_>>(),
		[("p0", 8), ("data", 1)]
	);
	assert_eq!(archive.search_text("spans", true, &[])[0].block_id, "p0");
	assert!(archive.search_text("ς", true, &[]).is_empty());
}

#[test]
fn frozen_auxiliary_surfaces_close_without_losing_flow_history() {
	let mut s = hibernation_screen(1);
	let key = surface_s1(&s).key();
	s.feed(&msg("o", &json!({"id":"flow","mode":"flow"})));
	s.feed(&msg(
		"f",
		&json!({"sf":"flow","s":1,"ops":[
			["add","main","flow",null,{"id":"main","k":"text","p":{"text":"earlier output"}}]
		]}),
	));
	s.feed(&msg("o", &json!({"id":"cover","mode":"screen"})));
	for archived in [None, Some(key)] {
		let copy = Screen::restore(&s.save_hibernated(archived), Config::default()).unwrap();
		assert!(copy.surfaces().live().is_none());
		assert!(!copy.surfaces().listening());
		assert_eq!(copy.owning_anchor().map(|(_, id)| id), Some(key));
		assert_eq!(state_of(&copy, "cover"), None);
		assert_eq!(state_of(&copy, "flow"), Some(SurfaceState::Closed));
		let flow = copy.surfaces().iter().find(|s| s.id() == "flow").unwrap();
		assert_eq!(flow.doc().node_text("main"), Some("earlier output"));
	}
	assert_eq!(state_of(&s, "cover"), Some(SurfaceState::Live));
}

#[test]
fn a_frozen_anchor_in_history_rebinds_once_without_its_scrollback() {
	let mut s = hibernation_screen(1);
	let key = surface_s1(&s).key();
	let archive =
		FrozenSurfaceArchive::from_surface(surface_s1(&s), &HashMap::<String, f32>::new(), 4)
			.unwrap();
	s.feed(&[b'\n'; 30]);
	let original = s.owning_anchor().unwrap();
	assert!(original.0 < 0);
	let saved = s.save_hibernated(Some(key));
	let history = s.save_history();
	let chunks = [archive.decode_chunk(0).unwrap()];
	for early in [false, true] {
		let mut tail = Screen::restore(&saved, Config::default()).unwrap();
		if early {
			tail.restore_history(&history).unwrap();
		}
		assert_eq!(tail.load_hibernated_surface(&archive.header, &chunks), key);
		let owner = tail.owning_anchor().unwrap();
		assert_eq!(owner.1, key);
		if early {
			assert_eq!(owner, original);
		} else {
			assert!(owner.0 >= 0);
			let mirror = Screen::restore(&tail.save(), Config::default()).unwrap();
			assert_eq!(mirror.owning_anchor(), Some(owner));
			tail.restore_history(&history).unwrap();
		}
		assert_eq!(tail.anchors(), [owner]);
		assert_eq!(surface_s1(&tail).doc().node_text("p0"), Some("Question 0"));
	}
}

#[test]
fn an_archived_session_reuses_its_anchor_and_keeps_earlier_surfaces() {
	let mut s = hibernation_screen(1);
	let first = surface_s1(&s).key();
	s.feed(&msg("x", &json!({"id":"s1","keep":true})));
	s.feed(b"\r\n$ ");
	s.feed(&msg("o", &json!({"id":"next"})));
	s.feed(&msg(
		"f",
		&json!({"sf":"next","s":1,"ops":[
			["add","main","next",null,{"id":"main","k":"col","c":[
				{"id":"last","k":"text","p":{"text":"last message"}}
			]}]
		]}),
	));
	let active = s.surfaces().active_inline().unwrap();
	let key = active.key();
	let archive =
		FrozenSurfaceArchive::from_surface(active, &HashMap::<String, f32>::new(), 10).unwrap();
	let anchors = s.anchors();
	let owner = s.owning_anchor();
	assert_eq!(owner.map(|(_, id)| id), Some(key));
	let mut tail = Screen::restore(&s.save_hibernated(Some(key)), Config::default()).unwrap();
	assert!(
		tail
			.surfaces()
			.get(key)
			.unwrap()
			.doc()
			.get("last")
			.is_none()
	);
	let chunks = [archive.decode_chunk(0).unwrap()];
	assert_eq!(tail.load_hibernated_surface(&archive.header, &chunks), key);
	let mut client = Screen::restore(&tail.save(), Config::default()).unwrap();
	assert_eq!(client.index_hibernated_surface(&archive.header, &[0]), Some(key));
	assert_eq!(
		client
			.surfaces()
			.get(key)
			.unwrap()
			.loaded_chunk_ids(0)
			.unwrap(),
		["last"]
	);
	assert_eq!(client.load_hibernated_surface(&archive.header, &chunks), key);
	assert_eq!(client.anchors(), anchors);
	assert_eq!(client.owning_anchor(), owner);
	assert_eq!(client.surfaces().len(), 2);
	assert_eq!(client.surfaces().get(first).unwrap().doc().node_text("p0"), Some("Question 0"));
	assert_eq!(client.surfaces().get(key).unwrap().doc().node_text("last"), Some("last message"));
}

#[test]
fn settled_blocks_can_still_be_trimmed_after_paging_and_adoption() {
	let mut s = hibernation_screen(2);
	s.feed(&msg(
		"f",
		&json!({"sf":"s1", "s":2, "ops":[
			["settle","p0"], ["settle","w0.0.t"], ["settle","w0.0"]
		]}),
	));
	let archive =
		FrozenSurfaceArchive::from_surface(surface_s1(&s), &HashMap::<String, f32>::new(), 4)
			.unwrap();
	assert!(s.hibernate_live_surfaces());
	let key = s.load_hibernated_surface(&archive.header, &[archive.decode_chunk(1).unwrap()]);
	assert!(s.splice_surface_chunk(key, archive.decode_chunk(0).unwrap()));
	s.feed(&msg("o", &json!({"id":"s1", "adopt":true})));
	let live = s.surfaces().live().unwrap();
	assert_eq!(settled(live.doc()), ["p0", "w0.0", "w0.0.t"]);
	let mut doc = live.doc().clone();
	assert_eq!(doc.evict_settled().as_deref(), Some("p0"));
	assert_eq!(doc.evict_settled().as_deref(), Some("w0.0"));
	assert!(doc.evict_settled().is_none(), "the first unsettled block stays");
}

#[test]
fn a_hibernated_surface_keeps_main_and_dock_across_a_snapshot_and_is_adopted() {
	let mut s = hibernation_screen(2);
	assert!(s.hibernate_live_surfaces());
	let surface = s.surfaces().hibernated().expect("hibernated");
	let key = surface.key();
	assert_eq!(surface.state(), SurfaceState::Hibernated);
	assert_eq!(main_ids(surface.doc()).len(), 8);
	assert!(surface.doc().get("ed").is_some(), "the dock stays");
	assert!(surface.doc().get("layer").is_none() && surface.doc().get("toast").is_none());
	assert_eq!(surface.doc().focus(), Some("ed"));
	assert!(s.surfaces().live().is_none());
	assert_eq!(s.surfaces().active_inline_id(), Some(key));
	assert!(!s.surfaces().listening());
	s.surface_event(&json!({"ev": "click", "sf": "s1", "id": "ed"}));
	assert!(s.take_surface_input().is_empty(), "no program listens");
	assert!(!s.hibernate_live_surfaces(), "nothing left to hibernate");

	let copy = Screen::restore(&s.save(), Config::default()).expect("restores");
	let restored = copy.surfaces().hibernated().expect("stays hibernated");
	assert_eq!(restored.key(), key);
	assert_eq!(main_ids(restored.doc()), main_ids(surface_s1(&s).doc()));
	assert_eq!(restored.doc().node_text("ed"), Some("draft"));
	assert_eq!(restored.doc().focus(), Some("ed"));

	s.feed(&msg("o", &json!({"id": "s1", "adopt": true, "chat": true})));
	let live = s.surfaces().live().expect("adopted");
	assert_eq!((live.key(), live.state()), (key, SurfaceState::Live));
	assert_eq!(main_ids(live.doc()).len(), 8, "main stays");
	assert!(live.doc().get("dock").is_none(), "the program sends its dock again");
	assert!(s.surfaces().hibernated().is_none());

	// The shell taking the pane closes a hibernated surface, kept.
	let mut s = hibernation_screen(1);
	s.hibernate_live_surfaces();
	s.feed(b"\x1b]133;A\x07$ ");
	let closed = surface_s1(&s);
	assert_eq!(closed.state(), SurfaceState::Closed);
	assert_eq!(main_ids(closed.doc()).len(), 4);
	assert!(closed.doc().get("dock").is_none());
}

#[test]
fn a_hibernated_composer_keeps_its_draft_edited_locally() {
	let mut s = hibernation_screen(1);
	let key = surface_s1(&s).key();
	assert!(!s.set_hibernated_draft(key, "ed", "early".into(), 5, None), "only once hibernated");
	let draft = surface_s1(&s).composer_draft().expect("a composer");
	assert_eq!((draft.node_id.as_str(), draft.text.as_str()), ("ed", "draft"));
	assert!(draft.focused);
	assert!(!draft.has_attachments);
	s.feed(&msg(
		"f",
		&json!({"sf": "s1", "s": 2, "ops": [
			["set", "ed", {"cursor": 0, "anchor": 2}],
			["add", "att", "composer", null, {"id": "att", "k": "attachment", "p": {"name": "a.png"}}],
		]}),
	));
	assert!(s.hibernate_live_surfaces());
	let epoch = surface_s1(&s).doc().epoch();
	let decor = json!([{"from": 0, "to": 2, "kind": "mention"}]);
	assert!(s.set_hibernated_draft(key, "ed", "ȟ𝄞 words".into(), "ȟ𝄞".len(), Some(decor.clone())));
	assert!(surface_s1(&s).doc().epoch().newer_than(Some(epoch)));
	let node = surface_s1(&s).doc().get("ed").unwrap();
	assert_eq!(node.prop("cursor"), Some(&json!(3)));
	assert!(node.prop("anchor").is_none());
	assert_eq!(node.prop("decor"), Some(&decor));
	assert!(s.set_hibernated_draft(key, "ed", "cleared".into(), 7, Some(Value::Null)));
	assert!(
		surface_s1(&s)
			.doc()
			.get("ed")
			.unwrap()
			.prop("decor")
			.is_none()
	);
	assert!(!s.set_hibernated_draft(key, "p0", "x".into(), 1, None), "not a dock field");
	let draft = surface_s1(&s).composer_draft().expect("a composer");
	assert_eq!(draft.text, "cleared");
	assert!(draft.has_attachments);
}

#[test]
fn composer_draft_respects_blocking_overlay_and_writable_prompt_rules() {
	let mut s = hibernation_screen(1);
	assert!(surface_s1(&s).composer_draft().unwrap().focused);

	// A blocking overlay clears `focused` even while the editor holds doc focus.
	s.feed(&msg(
		"f",
		&json!({"sf":"s1", "s":2, "ops":[
			["add", "ov", "s1", null, {"id":"ov", "k":"col", "p":{"role":"omp.overlay.permission"}}]
		]}),
	));
	assert!(!surface_s1(&s).composer_draft().unwrap().focused);

	// Removing the overlay restores `focused`.
	s.feed(&msg("f", &json!({"sf":"s1", "s":3, "ops":[["del", "ov"]]})));
	assert!(surface_s1(&s).composer_draft().unwrap().focused);

	// Readonly editor is not a writable prompt composer.
	s.feed(&msg("f", &json!({"sf":"s1", "s":4, "ops":[["set", "ed", {"readonly": true}]]})));
	assert!(surface_s1(&s).composer_draft().is_none());
}

#[test]
fn from_surface_at_freezes_clocked_ages() {
	let mut s = hibernation_screen(1);
	s.set_surface_clock(1000);
	s.feed(&msg(
		"f",
		&json!({"sf":"s1", "s":2, "ops":[
			["add", "tm", "p0", null, {"id":"tm", "k":"elapsed", "p":{"age": 500}}],
			["add", "cd", "p0", null, {"id":"cd", "k":"elapsed", "p":{"age": -1000}}]
		]}),
	));
	s.set_surface_clock(4000);
	assert_eq!(s.surface_clock(), 4000);
	let archive = FrozenSurfaceArchive::from_surface_at(
		surface_s1(&s),
		&HashMap::<String, f32>::new(),
		4,
		s.surface_clock(),
	)
	.unwrap();
	let chunk = archive.decode_chunk(0).unwrap();
	let p0 = chunk.nodes.iter().find(|n| n["id"] == "p0").unwrap();
	let tm = p0["c"]
		.as_array()
		.unwrap()
		.iter()
		.find(|n| n["id"] == "tm")
		.unwrap();
	let cd = p0["c"]
		.as_array()
		.unwrap()
		.iter()
		.find(|n| n["id"] == "cd")
		.unwrap();
	assert_eq!(tm["p"]["age"], json!(3500));
	assert_eq!(cd["p"]["age"], json!(-1));
}

#[test]
fn local_navigation_suppresses_mouse_and_host_reports() {
	let mut s = Screen::new(80, 24);
	// Enable mouse tracking (?1000), focus events (?1004), visibility (?2033),
	// in-band resize (?2048).
	s.feed(b"\x1b[?1000h\x1b[?1004h\x1b[?2033h\x1b[?2048h");
	assert!(s.mouse_reporting());
	assert!(s.focus_events());
	assert!(s.visibility_reports());
	assert!(s.inband_resize());

	s.set_local_navigation(true);
	assert!(s.local_navigation());
	assert!(!s.mouse_reporting());
	assert!(!s.focus_events());
	assert!(!s.visibility_reports());
	assert!(!s.inband_resize());

	s.set_local_navigation(false);
	assert!(!s.local_navigation());
	assert!(s.mouse_reporting());
}

/// A composer drafts Markdown unless it asks or holds code; its own props
/// come before what its omp role says.
#[test]
fn a_composers_props_decide_whether_it_drafts_markdown_before_its_role() {
	use crate::surface::part;

	for (props, markdown) in [
		(json!({"role": "omp.editor"}), true),
		(json!({"role": "omp.editor.bash"}), false),
		(json!({"role": "omp.editor.python"}), false),
		(json!({"role": "omp.editor.ask"}), false),
		(json!({"role": "omp.editor.bash", "markdown": true}), true),
		(json!({"role": "omp.editor.bash", "composerPart": "composer"}), true),
		(json!({"composerPart": "composer"}), true),
		(json!({"composerPart": "composer", "markdown": false}), false),
		(json!({"composerPart": "composer", "ask": true}), false),
		(json!({}), false),
	] {
		let mut s = screen(30, 6, 50, 1 << 16);
		s.feed(&msg("o", &json!({"id": "s1"})));
		s.feed(&msg("f", &regions()));
		s.feed(&msg(
			"f",
			&json!({"sf": "s1", "s": 1, "ops": [
				["add", "box", "dock", null, {"id": "box", "k": "col", "p": props, "c": [
					{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
						{"id": "ed", "k": "editor", "p": {"text": ""}},
					]},
				]}],
			]}),
		));
		let doc = doc_of(&s);
		let field = doc.get("ed").expect("the field");
		assert_eq!(part::in_markdown_composer(doc, field), markdown, "{props}");
	}
}

#[test]
fn node_prop_flags_subtree_counts_and_tools_epoch_stay_exact_across_all_ops() {
	let mut doc = Document::new("s1");
	let mut seen_tools = doc.tools_epoch();
	let tools_moved = |doc: &Document, seen: &mut EpochId| {
		doc.check();
		let now = doc.tools_epoch();
		std::mem::replace(seen, now) != now
	};

	// Build a tree with plain tool, omp tool card, image, agent, content
	// variants, hidden/meta flags, and a hovercard shadow tree (which must stay
	// out of program subtree counts).
	let errs = doc.apply_frame(
		&[json!(["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "b1", "k": "col", "p": {"meta": {"k": 1}, "hidden": true}, "c": [
				{"id": "plain_tool", "k": "tool", "p": {"title": "ls"}},
				{"id": "omp_card", "k": "card", "p": {"role": "omp.tool.read", "hovercard": {
					"k": "col", "c": [
						{"k": "tool"},
						{"k": "image", "p": {"blob": "aa"}},
						{"k": "agent"},
						{"k": "text", "p": {"text": "shadow"}}
					]
				}}, "c": [
					{"id": "omp_body", "k": "text", "p": {"text": "reading"}}
				]},
				{"id": "img1", "k": "image", "p": {"blob": "bb"}},
				{"id": "ag1", "k": "agent", "p": {"name": "Explore"}},
				{"id": "code1", "k": "code", "p": {"lines": ["a"], "hunks": [{"a": 1}]}}
			]},
			{"id": "b2", "k": "col", "c": [
				{"id": "empty_txt", "k": "text"}
			]}
		]}])],
		10,
	);
	assert!(errs.is_empty(), "{errs:?}");
	assert!(tools_moved(&doc, &mut seen_tools), "adding an omp tool advances tools_epoch");

	// PropFlags checks.
	let b1 = doc.get("b1").unwrap();
	assert!(b1.has_meta() && b1.is_hidden() && !b1.has_text() && !b1.has_lines() && !b1.has_hunks());
	let omp_body = doc.get("omp_body").unwrap();
	assert!(omp_body.has_text() && !omp_body.is_hidden());
	let code1 = doc.get("code1").unwrap();
	assert!(code1.has_lines() && code1.has_hunks() && !code1.has_text());
	let empty_txt = doc.get("empty_txt").unwrap();
	assert!(!empty_txt.has_text());

	// Card shadow subtree has its own counts, never added into program
	// host/ancestors.
	let card_root = doc
		.get(doc.get("omp_card").unwrap().card().unwrap())
		.unwrap();
	assert_eq!(card_root.subtree_tools(), 1);
	assert_eq!(card_root.subtree_images(), 1);
	assert_eq!(card_root.subtree_agents(), 1);
	assert_eq!(card_root.subtree_content(), 1);

	// Program subtree counts exclude shadow nodes.
	assert_eq!(b1.subtree_tools(), 2, "plain_tool + omp_card");
	assert_eq!(b1.subtree_omp_tools(), 1, "only omp_card");
	assert_eq!(b1.subtree_images(), 1);
	assert_eq!(b1.subtree_agents(), 1);
	assert_eq!(b1.subtree_content(), 2, "omp_body(text) + code1(lines+hunks)");
	assert_eq!(doc.root().subtree_tools(), 2);
	assert_eq!(doc.root().subtree_omp_tools(), 1);
	assert_eq!(doc.root().subtree_content(), 2);

	// Editing unrelated node (plain tool, text/splice on b2) must NOT move
	// tools_epoch.
	assert!(
		doc.apply_frame(
			&[
				json!(["set", "plain_tool", {"title": "pwd"}]),
				json!(["text", "empty_txt", "append", "hello"]),
				json!(["splice", "empty_txt", 0, 1, "H"]),
			],
			20,
		)
		.is_empty()
	);
	assert!(!tools_moved(&doc, &mut seen_tools));
	assert!(doc.get("empty_txt").unwrap().has_text());
	assert_eq!(doc.get("b2").unwrap().subtree_content(), 1);
	assert_eq!(doc.root().subtree_content(), 3);

	// Removing only `lines` from `code1` keeps `content` count because `hunks`
	// remains.
	assert!(
		doc.apply_frame(
			&[
				json!(["set", "code1", {"lines": null}]),
				json!(["set", "b1", {"hidden": false, "meta": null}]),
			],
			30,
		)
		.is_empty()
	);
	assert!(!doc.get("code1").unwrap().has_lines() && doc.get("code1").unwrap().has_hunks());
	assert!(!doc.get("b1").unwrap().is_hidden() && !doc.get("b1").unwrap().has_meta());
	assert_eq!(doc.get("b1").unwrap().subtree_content(), 2);
	assert!(!tools_moved(&doc, &mut seen_tools));

	// Removing `hunks` too drops `code1`'s content contribution.
	assert!(
		doc.apply_frame(&[json!(["set", "code1", {"hunks": null}])], 35)
			.is_empty()
	);
	assert_eq!(doc.get("b1").unwrap().subtree_content(), 1);
	assert_eq!(doc.root().subtree_content(), 2);

	// Touching a descendant of an omp tool advances tools_epoch.
	assert!(
		doc.apply_frame(&[json!(["text", "omp_body", "append", "!"])], 40)
			.is_empty()
	);
	assert!(tools_moved(&doc, &mut seen_tools));

	// Moving an ancestor holding an omp tool advances tools_epoch and transfers
	// counts.
	assert!(
		doc.apply_frame(&[json!(["move", "omp_card", "b2", null])], 50)
			.is_empty()
	);
	assert!(tools_moved(&doc, &mut seen_tools));
	assert_eq!(doc.get("b1").unwrap().subtree_tools(), 1);
	assert_eq!(doc.get("b1").unwrap().subtree_omp_tools(), 0);
	assert_eq!(doc.get("b1").unwrap().subtree_content(), 0);
	assert_eq!(doc.get("b2").unwrap().subtree_tools(), 1);
	assert_eq!(doc.get("b2").unwrap().subtree_omp_tools(), 1);
	assert_eq!(doc.get("b2").unwrap().subtree_content(), 2);

	// Flipping `omp_tool` off via `set` advances tools_epoch and updates counts.
	assert!(
		doc.apply_frame(&[json!(["set", "omp_card", {"role": null}])], 60)
			.is_empty()
	);
	assert!(tools_moved(&doc, &mut seen_tools));
	assert_eq!(doc.get("b2").unwrap().subtree_tools(), 0);
	assert_eq!(doc.get("b2").unwrap().subtree_omp_tools(), 0);

	// Flipping `omp_tool` on a `Kind::Tool` updates `subtree_omp_tools` without
	// double-counting `subtree_tools`.
	assert!(
		doc.apply_frame(&[json!(["set", "plain_tool", {"role": "omp.tool.bash"}])], 70)
			.is_empty()
	);
	assert!(tools_moved(&doc, &mut seen_tools));
	assert_eq!(doc.get("b1").unwrap().subtree_tools(), 1);
	assert_eq!(doc.get("b1").unwrap().subtree_omp_tools(), 1);

	// Deleting a subtree holding an omp tool advances tools_epoch and clears
	// counts.
	assert!(doc.apply_frame(&[json!(["del", "b1"])], 80).is_empty());
	assert!(tools_moved(&doc, &mut seen_tools));
	assert_eq!(doc.root().subtree_tools(), 0);
	assert_eq!(doc.root().subtree_omp_tools(), 0);
	assert_eq!(doc.root().subtree_images(), 0);
	assert_eq!(doc.root().subtree_agents(), 0);
	assert_eq!(doc.root().subtree_content(), 2);
}

#[test]
fn settle_does_not_bump_node_or_subtree_epochs_and_preserves_eviction() {
	let mut doc = Document::new("s1");
	assert!(
		doc.apply_frame(
			&[json!(["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
				{"id": "turn1", "k": "col", "c": [
					{"id": "tool1", "k": "card", "p": {"role": "omp.tool.grep"}},
					{"id": "ag1", "k": "agent", "p": {"name": "Search"}}
				]}
			]}])],
			1,
		)
		.is_empty()
	);
	let doc_before = doc.epoch();
	let main_node = doc.node_epoch(doc.get("main").unwrap());
	let main_sub = doc.subtree_epoch(doc.get("main").unwrap());
	let turn_node = doc.node_epoch(doc.get("turn1").unwrap());
	let turn_sub = doc.subtree_epoch(doc.get("turn1").unwrap());
	let agents_before = doc.agents_epoch();
	let tools_before = doc.tools_epoch();

	// Settling `turn1` flips settled false -> true, bumps doc.epoch(), but
	// leaves node_epoch, subtree_epoch, agents_epoch, and tools_epoch untouched.
	assert!(doc.apply_frame(&[json!(["settle", "turn1"])], 2).is_empty());
	assert!(doc.get("turn1").unwrap().settled());
	assert_eq!(settled(&doc), vec!["turn1"]);
	assert!(doc.epoch().newer_than(Some(doc_before)));
	assert_eq!(doc.node_epoch(doc.get("main").unwrap()), main_node);
	assert_eq!(doc.subtree_epoch(doc.get("main").unwrap()), main_sub);
	assert_eq!(doc.node_epoch(doc.get("turn1").unwrap()), turn_node);
	assert_eq!(doc.subtree_epoch(doc.get("turn1").unwrap()), turn_sub);
	assert_eq!(doc.agents_epoch(), agents_before);
	assert_eq!(doc.tools_epoch(), tools_before);

	// Re-settling an already-settled node is a complete no-op (even
	// doc.epoch()).
	let after_first = doc.epoch();
	assert!(doc.apply_frame(&[json!(["settle", "turn1"])], 3).is_empty());
	assert_eq!(doc.epoch(), after_first);

	// Snapshot provenance (`from_snapshot`) and `evict_settled` still work.
	doc.mark_restored();
	assert!(doc.from_snapshot(doc.get("turn1").unwrap()));
	assert_eq!(doc.evict_settled().as_deref(), Some("turn1"));
	assert!(doc.settled_ids().is_empty());
	doc.check();
}

#[test]
fn wire_split_ref_handles_json_semicolons_param_edge_cases_and_chunked_reassembly() {
	use super::wire::{Joined, Reassembler, split_ref};

	// JSON payloads starting with `{`, `[`, `"` stop parameter parsing on byte 0
	// even when containing `;` and `=`.
	for body in [
		br#"{"sf":"s1","ops":[["text","a","replace","k=v;x=y;"]]}"#.as_slice(),
		br#"["k=v;"]"#.as_slice(),
		br#""a=b;c=d""#.as_slice(),
		br#"{"no_semicolon":true}"#.as_slice(),
	] {
		let mut raw = b"f;".to_vec();
		raw.extend_from_slice(body);
		let parsed = split_ref(&raw).expect("valid message");
		assert_eq!(parsed.verb, "f");
		assert!(parsed.params.is_empty());
		assert_eq!(parsed.body, body);
	}

	// Parameter edge cases: empty value, `=` in value, invalid space stops
	// params, and spilling past 4 inline parameters.
	let edge = split_ref(b"o;a=;b=x=y;c=1;d=2;e=3;bad key=1;{\"ok\":true}").expect("edge");
	assert_eq!(edge.verb, "o");
	assert_eq!(edge.param("a"), Some(""));
	assert_eq!(edge.param("b"), Some("x=y"));
	assert_eq!(edge.param("e"), Some("3"));
	assert_eq!(edge.param("bad key"), None);
	assert_eq!(edge.body, b"bad key=1;{\"ok\":true}");

	// Reassembler returns Borrowed for unchunked and Owned for chunked.
	let mut r = Reassembler::default();
	let single = split_ref(br#"f;{"sf":"s1","s":1,"ops":[]}"#).unwrap();
	assert!(matches!(r.feed(single), (Some(Joined::Borrowed(m)), None) if m.verb == "f"));

	let payload = br#"{"sf":"s1","s":2,"ops":[["text","t","replace","k=v;hello;world"]]}"#;
	let pieces: Vec<&[u8]> = super::wire::tsp_chunks(payload, 13).collect();
	assert!(pieces.len() > 2);
	let mut out = None;
	for (i, piece) in pieces.iter().enumerate() {
		let more = i + 1 < pieces.len();
		let head: &[u8] = if more {
			b"f;c=chunk1;m=1;"
		} else {
			b"f;c=chunk1;"
		};
		let raw = [head, piece].concat();
		let msg_ref = split_ref(&raw).unwrap();
		let (joined, dropped) = r.feed(msg_ref);
		assert!(dropped.is_none());
		if more {
			assert_eq!(joined, Some(Joined::Partial));
		} else {
			out = joined.map(|j| match j {
				Joined::Owned(m) => m,
				other => panic!("expected Owned, got {other:?}"),
			});
		}
	}
	assert_eq!(out.unwrap().body, payload);
}

#[test]
fn off_lock_prepared_frame_matches_synchronous_surface_message() {
	use crate::screen::PreparedSurfaceFrame;

	let blob_a = "a".repeat(64);
	let blob_b = "b".repeat(64);
	let blob_c = "c".repeat(64);

	let make_screen = || {
		let mut s = screen(40, 10, 100, crate::SURFACE_BUDGET);
		s.set_surface_clock(1234);
		s.feed(&msg("o", &json!({"id": "s1", "mode": "inline"})));
		s.take_replies();
		s.take_events();
		s
	};

	let mut sync_s = make_screen();
	let mut prep_s = make_screen();

	let frames: Vec<Vec<u8>> = vec![
		// Frame 1: rich subtree with images, editor decor, media, omp tool,
		// agent, hovercard, plus a second op referencing a parent added in the
		// same frame, plus error cases (unknown parent, duplicate id, bad kind
		// after live dup, invalid `c`, bad id mismatch).
		serde_json::to_vec(&json!({
			"sf": "s1",
			"s": 1,
			"ops": [
				["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
					{"id": "img1", "k": "image", "p": {"blob": blob_a, "x": null}},
					{"id": "ed1", "k": "editor", "p": {"text": "draft", "decor": [{"blob": blob_b}]}},
					{"id": "med1", "k": "media", "p": {"path": "foo.png", "rev": "HEAD"}},
					{"id": "t1", "k": "card", "p": {"role": "omp.tool.read", "age": 500}}
				]}],
				["add", "child_later", "main", "ed1", {"id": "child_later", "k": "text", "p": {"chatPart": "reply", "text": "mid"}}],
				// Error precedence: live duplicate ("img1") beats later unknown kind.
				["add", "bad1", "main", null, {"id": "bad1", "k": "col", "c": [
					{"id": "img1", "k": "text"},
					{"id": "bad_kind", "k": "not_a_kind"}
				]}],
				// Error precedence: unknown parent beats unknown kind.
				["add", "bad2", "no_such_parent", null, {"id": "bad2", "k": "not_a_kind"}],
				// Error: invalid `c` after valid node.
				["add", "bad3", "main", null, {"id": "bad3", "k": "col", "c": 42}],
				// Error: mismatched id.
				["add", "x", "main", null, {"id": "y", "k": "col"}],
				// Valid `set` naming a new blob and clearing media rev.
				["set", "img1", {"blob": blob_c}],
				["set", "med1", {"rev": null}],
				["settle", "main"]
			]
		}))
		.unwrap(),
		// Frame 2: malformed JSON.
		b"{not valid json".to_vec(),
		// Frame 3: missing `sf`.
		br#"{"s": 3, "ops": []}"#.to_vec(),
		// Frame 4: unknown surface.
		br#"{"sf": "ghost", "s": 4, "ops": []}"#.to_vec(),
		// Frame 5: non-array ops.
		br#"{"sf": "s1", "s": 5, "ops": "nope"}"#.to_vec(),
	];

	for body in frames {
		sync_s.feed(&apc("f", "", &body));
		let message = super::wire::Message { verb: "f".into(), params: Vec::new(), body };
		let prepared = PreparedSurfaceFrame::prepare(message);
		prep_s.apply_prepared_frame(prepared);
	}

	let sync_doc = sync_s.surfaces().live().unwrap().doc();
	let prep_doc = prep_s.surfaces().live().unwrap().doc();
	sync_doc.check();
	prep_doc.check();
	assert_eq!(sync_doc.to_wire(), prep_doc.to_wire());
	assert_eq!(settled(sync_doc), settled(prep_doc));
	assert_eq!(sync_doc.root().subtree_tools(), prep_doc.root().subtree_tools());
	assert_eq!(sync_doc.root().subtree_omp_tools(), prep_doc.root().subtree_omp_tools());
	assert_eq!(sync_doc.root().subtree_images(), prep_doc.root().subtree_images());
	assert_eq!(sync_doc.root().subtree_content(), prep_doc.root().subtree_content());
	assert_eq!(sync_doc.chat_last_reply().map(Node::id), Some("child_later"));
	assert_eq!(prep_doc.chat_last_reply().map(Node::id), Some("child_later"));
	assert_eq!(sync_s.take_missing_blobs(), prep_s.take_missing_blobs());
	assert_eq!(sync_s.take_replies(), prep_s.take_replies());
	let media_events = |s: &mut Screen| {
		s.take_events()
			.into_iter()
			.filter_map(|e| match e {
				crate::Event::MediaNamed(m) => Some(m),
				_ => None,
			})
			.collect::<Vec<_>>()
	};
	assert_eq!(media_events(&mut sync_s), media_events(&mut prep_s));
}

/// Opens surface `id` in `mode` with a line in each region.
fn three_regions(id: &str, mode: &str) -> String {
	let open = json!({"id": id, "mode": mode});
	let ops = json!([
		["add", "main", id, null, {"id": "main", "k": "col", "c": [
			{"id": "m", "k": "text", "p": {"text": format!("{mode} main")}}]}],
		["add", "dock", id, null, {"id": "dock", "k": "col", "c": [
			{"id": "d", "k": "text", "p": {"text": format!("{mode} dock")}},
			{"id": "pw", "k": "input", "p": {"text": "hunter2", "secret": true}}]}],
		["add", "layer", id, null, {"id": "layer", "k": "col", "c": [
			{"id": "o", "k": "overlay", "p": {"head": "Sure?"}, "c": [
				{"id": "ot", "k": "text", "p": {"text": format!("{mode} dialog")}}]},
			{"id": "pk", "k": "picker", "p": {"title": "Models"}, "c": [
				{"id": "pt", "k": "text", "p": {"text": "preview"}}]},
			{"id": "pf", "k": "prefs", "p": {"title": "Settings"}},
			{"id": "t", "k": "toast", "p": {"text": "saved"}}]}],
	]);
	let frame = json!({"sf": id, "s": 1, "ops": ops});
	format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\")
}

/// A lost program's surfaces keep all they showed, in every mode and buffer,
/// below the text that was there, and at smaller sizes.
#[test]
fn a_lost_programs_surfaces_keep_their_text() {
	for (mode, alt) in [("inline", false), ("flow", false), ("screen", false), ("screen", true)] {
		let mut s = screen(30, 4, 100, usize::MAX);
		s.feed(b"one\r\ntwo\r\nthree\r\n$ app");
		if alt {
			s.feed(b"\x1b[?1049h");
		}
		s.feed(three_regions("a", mode).as_bytes());
		s.program_lost();
		for kept in s.surfaces().iter() {
			kept.doc().check();
			for covers in ["pk", "pf"] {
				assert!(kept.doc().get(covers).is_none(), "{covers} would lie over the text");
			}
		}
		for (cols, rows) in [(30, 4), (12, 2), (30, 6)] {
			s.resize(cols, rows);
			assert!(s.select_all());
			let text = s.selection_text().expect("text");
			let want = format!("{mode} main\n{mode} dock\n{mode} dialog");
			assert!(text.starts_with("one\ntwo\nthree\n$ app\n"), "{mode} alt={alt}: {text}");
			assert!(text.contains(&want), "{mode} alt={alt} at {cols}x{rows}: {text}");
			assert!(!text.contains("hunter2") && !text.contains("saved"), "{text}");
		}
		assert!(!s.surfaces().listening() && s.surfaces().live().is_none());
		assert!(!s.alt_screen());
	}
}

/// A full row that scrolled off before its continuation was erased still
/// counts as wrapped: the text of a lost program's page starts a line of its
/// own below it.
#[test]
fn a_lost_programs_page_never_continues_the_shells_line() {
	let mut s = screen(10, 1, 100, usize::MAX);
	s.feed(b"1234567890 \r\x1b[K");
	s.feed(three_regions("page", "screen").as_bytes());
	s.program_lost();
	assert!(s.select_all());
	let text = s.selection_text().expect("text");
	assert!(text.starts_with("1234567890\nscreen main\n"), "{text}");
}

/// A sleeping program's surface closes with the text it holds like a running
/// one's: all of it is selected, and scrolling away drops none of it, for
/// nothing would send it again.
#[test]
fn a_lost_programs_sleeping_surface_closes_with_its_text() {
	let (_, archive) = ten_turn_archive();
	let mut s = screen(80, 24, 100, 1 << 24);
	s.feed(b"$ omp\r\n");
	let key = s.load_hibernated_surface(
		&archive.header,
		&[3, 4].map(|at| archive.decode_chunk(at).unwrap()),
	);
	s.program_lost();
	let kept = s.surfaces().get(key).expect("it stays");
	assert_eq!(kept.state(), SurfaceState::Closed);
	kept.doc().check();
	assert!(!s.evict_surface_chunk(key, 3, Some(100.0)), "its text stays");
	assert!(s.select_all());
	let text = s.selection_text().expect("text");
	assert!(text.starts_with("$ omp\nQuestion 6\n"), "{text}");
	assert!(text.contains("Answer 9 part 2 Needle\ndraft"), "{text}");
}

/// A full-screen surface over a session's: both stay, the covering one last.
#[test]
fn a_lost_programs_page_goes_below_the_session_it_covered() {
	let mut s = screen(30, 6, 100, usize::MAX);
	s.feed(three_regions("chat", "inline").as_bytes());
	s.feed(three_regions("page", "screen").as_bytes());
	s.program_lost();
	assert!(s.select_all());
	let text = s.selection_text().expect("text");
	let at = |t: &str| text.find(t).unwrap_or_else(|| panic!("{t} in {text}"));
	assert!(at("inline dialog") < at("screen main"));
	assert!(s.surfaces().page().is_none(), "nothing covers the pane");
}
