use std::fmt::Write as _;

use serde_json::json;

use super::{edit, parse};
use crate::{EditError, New, NodeId, Op, Seg, Tree, Value, apply};

const WORKFLOW: &str = "# CI for the app
name: CI

on:
  push:
    branches: [main]
  pull_request:

env:
  RUST_LOG: info   # verbose
  CARGO_TERM_COLOR: always

jobs:
  build:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest]
    steps:
      - uses: actions/checkout@v4
      # cache deps
      - name: Cache
        uses: actions/cache@v4
        with:
          path: ~/.cargo
          key: ${{ runner.os }}-cargo
      - name: Test
        run: |
          cargo build
          cargo test --all
";

const COMPOSE: &str = "version: \"3.9\"
services:
  web:
    image: 'nginx:1.25'
    ports:
      - \"80:80\"
      - \"443:443\"
    environment:
      - KEY=value
    depends_on: [db, cache]
  db:
    image: postgres:16
    volumes:
    - db-data:/var/lib/postgresql/data
volumes:
  db-data: {}
";

const K8S: &str = "# app manifests
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: app
  labels: &labels
    app: web
    tier: frontend
data:
  config.yaml: |
    port: 8080
    debug: false
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
  labels: *labels
spec:
  replicas: 3
  template:
    metadata:
      labels:
        <<: *labels
        version: !!str 1.0
    spec:
      containers:
      - name: web
        image: nginx
        args: [\"--port\", \"8080\"]
...
";

const OPENAPI: &str = "openapi: 3.0.3
info:
  title: Pets
  description: >
    A sample API
    for pets.
  version: 1.0.0
paths:
  /pets:
    get:
      summary: List pets
      parameters:
        - name: limit
          in: query
          required: false
          schema:
            type: integer
            format: int32
      responses:
        '200':
          description: |-
            A paged array
            of pets
        default:
          description: unexpected error
";

/// The node at `path` (`a/b/0`, `~1` for a `/` in a key): numbers index
/// lists.
fn at(tree: &Tree, path: &str) -> NodeId {
	let segs: Vec<String> = path
		.split('/')
		.filter(|s| !s.is_empty())
		.map(|s| s.replace("~1", "/"))
		.collect();
	segs.iter().fold(NodeId::ROOT, |id, seg| {
		let found = match (&tree.node(id).value, seg.parse::<usize>()) {
			(Value::List, Ok(i)) => tree.node(id).children.get(i).copied(),
			_ => tree.child(id, seg),
		};
		found.unwrap_or_else(|| panic!("no node at {path}"))
	})
}

/// A JSON value to write (leaked: tests only).
fn j(v: serde_json::Value) -> New<'static> {
	New::Json(Box::leak(Box::new(v)))
}

fn clean(text: &str) -> Tree {
	let tree = parse(text);
	assert!(tree.errors.is_empty(), "{:?}", tree.errors);
	tree
}

/// `text` with `op` (made from the tree) applied; the result must parse
/// cleanly.
fn run(text: &str, op: impl FnOnce(&Tree) -> Op<'static>) -> String {
	let tree = clean(text);
	let splices = edit(&tree, text, &op(&tree)).expect("edit");
	let out = apply(text, &splices);
	let again = parse(&out);
	assert!(again.errors.is_empty(), "{out}\n{:?}", again.errors);
	out
}

fn set(text: &str, path: &str, value: New<'static>) -> String {
	run(text, |t| Op::Set { node: at(t, path), value })
}

/// Replaces the first `from` in `text` with `to` (an expected text).
fn swap(text: &str, from: &str, to: &str) -> String {
	assert!(text.contains(from), "{from:?} not in text");
	text.replacen(from, to, 1)
}

#[test]
fn workflow_shape() {
	let tree = clean(WORKFLOW);
	assert_eq!(
		tree.to_json(at(&tree, "on")),
		json!({"push": {"branches": ["main"]}, "pull_request": null})
	);
	assert_eq!(tree.to_json(at(&tree, "jobs/build/runs-on")), json!("${{ matrix.os }}"));
	assert_eq!(
		tree.to_json(at(&tree, "jobs/build/steps/2/run")),
		json!("cargo build\ncargo test --all\n")
	);
	assert_eq!(tree.to_json(at(&tree, "jobs/build/steps/1/with/path")), json!("~/.cargo"));
	let name = tree.node(at(&tree, "name"));
	assert_eq!(name.comments.before[0].text, "CI for the app");
	let log = tree.node(at(&tree, "env/RUST_LOG"));
	assert_eq!(log.comments.after.as_ref().map(|c| c.text.as_str()), Some("verbose"));
	assert_eq!(&WORKFLOW[log.entry.clone()], "RUST_LOG: info   # verbose");
	assert_eq!(&WORKFLOW[log.key.as_ref().unwrap().span.clone()], "RUST_LOG");
	let cache = tree.node(at(&tree, "jobs/build/steps/1"));
	assert_eq!(cache.comments.before[0].text, "cache deps");
	assert!(&WORKFLOW[cache.span.clone()].starts_with("name: Cache"));
	assert!(&WORKFLOW[cache.span.clone()].ends_with("-cargo"));
	let branches = tree.node(at(&tree, "on/push/branches"));
	assert!(branches.inline);
	assert_eq!(&WORKFLOW[branches.span.clone()], "[main]");
	let run = tree.node(at(&tree, "jobs/build/steps/2/run"));
	assert_eq!(&WORKFLOW[run.span.clone()], "|\n          cargo build\n          cargo test --all");
	assert_eq!(tree.at(WORKFLOW.find("checkout").unwrap()), at(&tree, "jobs/build/steps/0/uses"));
}

#[test]
fn compose_and_openapi_shapes() {
	let tree = clean(COMPOSE);
	assert_eq!(
		tree.to_json(NodeId::ROOT),
		json!({
			"version": "3.9",
			"services": {
				"web": {
					"image": "nginx:1.25",
					"ports": ["80:80", "443:443"],
					"environment": ["KEY=value"],
					"depends_on": ["db", "cache"],
				},
				"db": {"image": "postgres:16", "volumes": ["db-data:/var/lib/postgresql/data"]},
			},
			"volumes": {"db-data": {}},
		})
	);
	let tree = clean(OPENAPI);
	assert_eq!(tree.to_json(at(&tree, "info/description")), json!("A sample API for pets.\n"));
	assert_eq!(tree.to_json(at(&tree, "info/version")), json!("1.0.0"));
	assert_eq!(tree.to_json(at(&tree, "paths/~1pets/get/parameters/0/required")), json!(false));
	let ok = at(&tree, "paths/~1pets/get/responses/200");
	assert_eq!(&OPENAPI[tree.node(ok).key.as_ref().unwrap().span.clone()], "'200'");
	assert_eq!(
		tree.to_json(at(&tree, "paths/~1pets/get/responses/200/description")),
		json!("A paged array\nof pets")
	);
}

#[test]
fn stream_anchors_aliases_tags() {
	let tree = clean(K8S);
	assert!(tree.stream);
	assert_eq!(tree.root().children.len(), 2);
	let first = tree.root().children[0];
	assert_eq!(tree.node(first).comments.before[0].text, "app manifests");
	assert_eq!(
		tree.to_json(at(&tree, "0/metadata/labels")),
		json!({"app": "web", "tier": "frontend"})
	);
	assert_eq!(tree.to_json(at(&tree, "0/data/config.yaml")), json!("port: 8080\ndebug: false\n"));
	assert_eq!(tree.node(at(&tree, "1/metadata/labels")).value, Value::Other {
		tag:  "alias".into(),
		text: "labels".into(),
	});
	let merged = at(&tree, "1/spec/template/metadata/labels");
	assert_eq!(tree.node(tree.node(merged).children[0]).name(), Some("<<"));
	assert_eq!(
		tree
			.node(at(&tree, "1/spec/template/metadata/labels/version"))
			.value,
		Value::Str("1.0".into())
	);
	assert_eq!(
		tree.to_json(at(&tree, "1/spec/template/spec/containers/0/args")),
		json!(["--port", "8080"])
	);
	assert_eq!(tree.node(at(&tree, "1/spec/replicas")).value, Value::Int(3));
	assert_eq!(clean("--- a\n").root().value, Value::Str("a".into()));
	assert!(!clean("%YAML 1.2\n---\na: 1\n...\n").stream);
}

#[test]
fn scalars() {
	let tree = clean(
		"a: ~\nb:\nc: 0x1F\nd: -1.5e3\ne: .inf\nf: !Ref Bucket\ng: !!int \"7\"\nh: plain\n  \
		 folded\n\n  text\ni: \"esc\\t\\u00e9\\\n  joined\"\nj: 'it''s\n  two'\nk: |2+\n    \
		 kept\n\nl: >-\n  one\n  two\n\n   more\n  end\nm: 2001-12-14\nn: \"\"\n",
	);
	let json = tree.to_json(NodeId::ROOT);
	assert_eq!(json["a"], json!(null));
	assert_eq!(json["b"], json!(null));
	assert_eq!(json["c"], json!(31));
	assert_eq!(json["d"], json!(-1500.0));
	assert!(matches!(tree.node(at(&tree, "e")).value, Value::Float(f) if f.is_infinite()));
	assert_eq!(tree.node(at(&tree, "f")).value, Value::Other {
		tag:  "!Ref".into(),
		text: "Bucket".into(),
	});
	assert_eq!(json["g"], json!(7));
	assert_eq!(json["h"], json!("plain folded\ntext"));
	assert_eq!(json["i"], json!("esc\téjoined"));
	assert_eq!(json["j"], json!("it's two"));
	assert_eq!(json["k"], json!("  kept\n\n"));
	assert_eq!(json["l"], json!("one two\n\n more\nend"));
	assert_eq!(json["m"], json!("2001-12-14"));
	assert_eq!(json["n"], json!(""));
	let b = tree.node(at(&tree, "b"));
	assert!(b.span.is_empty());
}

#[test]
fn flow_collections() {
	let text =
		"x: {a: 1, 'b': [2, {c: d}], e, f: }\ny: [\n  one,  # first\n  two,\n]\nz: [k: v, w]\n";
	let tree = clean(text);
	assert_eq!(
		tree.to_json(NodeId::ROOT),
		json!({"x": {"a": 1, "b": [2, {"c": "d"}], "e": null, "f": null}, "y": ["one", "two"], "z": [{"k": "v"}, "w"]})
	);
	assert!(tree.node(at(&tree, "x/b/1")).inline);
}

#[test]
fn sequences_nesting_and_compact_forms() {
	let text = "a:\n- 1\n- - x\n  - y\n- k: v\n  l: w\nb: 2\n";
	let tree = clean(text);
	assert_eq!(
		tree.to_json(NodeId::ROOT),
		json!({"a": [1, ["x", "y"], {"k": "v", "l": "w"}], "b": 2})
	);
	let text = "- \n- &x\n  a: 1\n-   b\n";
	let tree = clean(text);
	assert_eq!(tree.to_json(NodeId::ROOT), json!([null, {"a": 1}, "b"]));
}

#[test]
fn crlf_and_explicit_keys() {
	let text = "a: 1\r\nb:\r\n  - x # c\r\n? q\r\n: 3\r\n";
	let tree = clean(text);
	assert_eq!(tree.to_json(NodeId::ROOT), json!({"a": 1, "b": ["x"], "q": 3}));
	assert_eq!(&text[tree.node(at(&tree, "b/0")).entry.clone()], "x # c");
}

fn errors(text: &str) -> Tree {
	let tree = parse(text);
	assert!(!tree.errors.is_empty(), "no errors in {text:?}");
	tree
}

#[test]
fn errors_recover() {
	let tree = errors("a:\n\tb: 2\nc: 3\n");
	assert!(tree.errors[0].message.contains("tab"));
	assert_eq!(tree.to_json(at(&tree, "a/b")), json!(2));
	assert_eq!(tree.to_json(at(&tree, "c")), json!(3));

	let tree = errors("a:\n    b: 1\n  c: 2\nd: 4\n");
	assert_eq!(tree.errors[0].message, "inconsistent indentation");
	assert_eq!(tree.to_json(at(&tree, "d")), json!(4));

	let tree = errors("a: [1, 2\nb: 3\n");
	assert!(tree.errors[0].message.contains("unclosed"));
	assert_eq!(tree.to_json(NodeId::ROOT), json!({"a": [1, 2], "b": 3}));

	let tree = errors("a: \"open\nb: 3\n");
	assert!(tree.errors[0].message.contains("unclosed"));
	assert_eq!(tree.to_json(at(&tree, "b")), json!(3));

	let tree = errors("a: 1\nb: 2\na: 3\n");
	assert_eq!(tree.errors[0].message, "duplicate key `a`");
	assert_eq!(tree.errors[0].span, 10..11);
	assert_eq!(tree.root().children.len(), 3);

	let tree = errors("a: {x: 1\nb: 2\n");
	assert_eq!(tree.to_json(at(&tree, "b")), json!(2));
	assert_eq!(edit(&tree, "", &Op::Remove { node: at(&tree, "b") }), Err(EditError::Broken));

	errors("a: b: c\n");
	errors("- a\nb: 1\n");
}

/// How many errors `tree` has for collections nesting past the limit, and
/// how deep its deepest node sits.
fn nesting(tree: &Tree) -> (usize, usize) {
	let too_deep = tree
		.errors
		.iter()
		.filter(|e| e.message == "collections nest too deep")
		.count();
	let deepest = tree.ids().map(|id| tree.depth(id)).max().unwrap_or(0);
	(too_deep, deepest)
}

/// `levels` block mappings nested by indentation, explicit `? k` keys and
/// anchored values taking turns, the deepest holding `v`; then a root
/// member `after: 1`.
fn block_maps(levels: usize) -> String {
	let mut text = String::new();
	for i in 0..levels {
		let pad = " ".repeat(i);
		if i % 2 == 0 {
			let _ = writeln!(text, "{pad}k: &a{i}");
		} else {
			let _ = write!(text, "{pad}? k\n{pad}:\n");
		}
	}
	let _ = write!(text, "{}v\nafter: 1\n", " ".repeat(levels));
	text
}

/// A stream whose first document nests `block` lines of `- kN:` (a sequence
/// and a mapping each), then an item holding `flow` levels of `[a: …]` (a
/// sequence and an implicit mapping each) around `x`; the second document
/// is `- after`. `x` sits `2 + 2 × (block + flow)` deep.
fn mixed(block: usize, flow: usize) -> String {
	let mut text = String::from("---\n");
	for i in 0..block {
		let _ = writeln!(text, "{}- k{i}:", " ".repeat(2 * i));
	}
	let _ = write!(
		text,
		"{}- {}x{}\n---\n- after\n",
		" ".repeat(2 * block),
		"[a: ".repeat(flow),
		"]".repeat(flow)
	);
	text
}

#[test]
fn deep_flow_sequences_stop_at_the_depth_limit() {
	let max = parse::MAX_DEPTH;
	let tree = parse(&"[".repeat(12_000));
	assert_eq!(nesting(&tree), (1, max));
	let deep = tree
		.errors
		.iter()
		.find(|e| e.message == "collections nest too deep")
		.unwrap();
	assert_eq!(deep.span, max..max + 1);
	assert_eq!(tree.len(), max + 1);

	let closed = format!("{}1{}", "[".repeat(12_000), "]".repeat(12_000));
	let tree = parse(&closed);
	assert_eq!(tree.errors.len(), 1, "{:?}", tree.errors.first());
	assert_eq!(nesting(&tree), (1, max));

	let tree = parse(&format!("a: {}\nb: 1\n", "[".repeat(12_000)));
	assert_eq!(nesting(&tree).0, 1);
	assert_eq!(tree.to_json(at(&tree, "b")), json!(1));
}

#[test]
fn deep_flow_mappings_stop_at_the_depth_limit() {
	let max = parse::MAX_DEPTH;
	let tree = parse(&"{a: ".repeat(6_000));
	assert_eq!(nesting(&tree), (1, max));
	let deep = tree
		.errors
		.iter()
		.find(|e| e.message == "collections nest too deep")
		.unwrap();
	assert_eq!(deep.span, 4 * max..4 * max + 1);

	let closed = format!("{}1{}\n", "{a: ".repeat(6_000), "}".repeat(6_000));
	let tree = parse(&closed);
	assert_eq!(tree.errors.len(), 1);
	assert_eq!(nesting(&tree), (1, max));
	let mut json = tree.to_json(NodeId::ROOT);
	for _ in 0..max - 1 {
		json = json["a"].take();
	}
	assert_eq!(json, json!({"a": null}));
}

#[test]
fn deep_compact_block_sequences_stop_at_the_depth_limit() {
	let max = parse::MAX_DEPTH;
	let tree = parse(&"- ".repeat(12_000));
	assert_eq!(nesting(&tree), (1, max));
	assert_eq!(tree.errors[0].span.start, 2 * max);

	let text = format!("{}x\n{}- deeper\n- after\n", "- ".repeat(12_000), " ".repeat(2 * max + 4));
	let tree = parse(&text);
	assert_eq!(tree.errors.len(), 1);
	assert_eq!(nesting(&tree), (1, max));
	let items = &tree.root().children;
	assert_eq!(items.len(), 2);
	assert_eq!(tree.node(items[1]).value, Value::Str("after".into()));
}

#[test]
fn deep_block_mappings_stop_at_the_depth_limit() {
	let max = parse::MAX_DEPTH;
	let tree = parse(&block_maps(2_000));
	assert_eq!(tree.errors.len(), 1, "{:?}", tree.errors);
	assert_eq!(nesting(&tree), (1, max));
	assert_eq!(tree.to_json(at(&tree, "after")), json!(1));

	// Sequences at their key's column: skipping the one past the limit
	// takes its later items too, which sit at that same column.
	let mut text = String::new();
	for i in 0..100 {
		let _ = writeln!(text, "{}- k{i}:", " ".repeat(2 * i));
	}
	let _ = write!(text, "{}- sibling\n- after\n", " ".repeat(2 * 64));
	let tree = parse(&text);
	assert_eq!(tree.errors.len(), 1, "{:?}", tree.errors);
	assert_eq!(tree.errors[0].span.start, text.find("- k64:").unwrap());
	assert_eq!(nesting(&tree), (1, max));
	assert_eq!(tree.to_json(tree.root().children[1]), json!("after"));
}

#[test]
fn deep_mixed_block_and_flow_stop_at_the_depth_limit() {
	let max = parse::MAX_DEPTH;
	let tree = parse(&mixed(40, 40));
	assert!(tree.stream);
	assert_eq!(tree.errors.len(), 1, "{:?}", tree.errors);
	assert_eq!(nesting(&tree), (1, max));
	let docs = &tree.root().children;
	assert_eq!(docs.len(), 2);
	assert_eq!(tree.to_json(docs[1]), json!(["after"]));

	let tree = parse(&mixed(2_000, 0));
	assert_eq!(nesting(&tree), (1, max));
	assert_eq!(tree.to_json(tree.root().children[1]), json!(["after"]));
}

#[test]
fn nesting_up_to_the_depth_limit_parses() {
	let max = parse::MAX_DEPTH;
	let seqs = |k: usize| format!("{}1{}", "[".repeat(k), "]".repeat(k));
	let maps = |k: usize| format!("{}1{}", "{a: ".repeat(k), "}".repeat(k));
	let items = |k: usize| format!("{}x\n", "- ".repeat(k));
	// Each pair nests `max` collections, then more.
	let cases = [
		(seqs(max), seqs(max + 1)),
		(maps(max), maps(max + 1)),
		(items(max), items(max + 1)),
		(block_maps(max), block_maps(max + 1)),
		(mixed(31, 32), mixed(31, 33)),
		(mixed(63, 0), mixed(64, 0)),
	];
	for (at_limit, past) in &cases {
		let tree = clean(at_limit);
		assert_eq!(nesting(&tree).1, max, "{at_limit}");
		let tree = parse(past);
		assert_eq!(tree.errors.len(), 1, "{past}");
		assert_eq!(nesting(&tree), (1, max), "{past}");
	}
}

/// The messages of `tree`'s errors.
fn messages(tree: &Tree) -> Vec<&str> {
	tree.errors.iter().map(|e| e.message.as_str()).collect()
}

#[test]
fn skipped_flow_collections_read_quoted_scalars() {
	let max = parse::MAX_DEPTH;
	// Properties before a quoted scalar holding the close.
	for props in ["&a", "!t", "&a !<tag:yaml.org,2002:str>"] {
		let text = format!("{}[{props} \"x]y\", 'z]']\n- after\n", "- ".repeat(max));
		let tree = parse(&text);
		assert_eq!(messages(&tree), ["collections nest too deep"], "{props}");
		assert_eq!(tree.to_json(tree.root().children[1]), json!("after"), "{props}");
	}

	// Flow maps nested to the limit around a skipped one holding a
	// multi-line quoted key with a close in it, then a shallow sibling.
	let maps =
		|key: &str| format!("{}{{{key}: 1}}, b: keep{}\n", "{a: ".repeat(max), "}".repeat(max));
	let keys = [
		"\"line1\n  line}2\"",
		"\"es\\\"caped}\n  \\\"]\\\n  , \"",
		"'line1\n\n  line}2'",
		"'it''s}\n  ''#]'",
		"&k\n  \"x}\"",
		"\"a\":\"b}\n  ]\", c",
	];
	for key in keys {
		let tree = parse(&maps(key));
		assert_eq!(messages(&tree), ["collections nest too deep"], "{key}");
		let mut json = tree.to_json(NodeId::ROOT);
		for _ in 0..max - 1 {
			json = json["a"].take();
		}
		assert_eq!(json, json!({"a": null, "b": "keep"}), "{key}");
	}

	// A pair in a flow sequence at the limit, skipped as one entry.
	for value in ["\"l1\n  ]l2\"", "'l1''\n  ]l2'"] {
		let text = format!("{}k: {value}, keep{}\n", "[".repeat(max), "]".repeat(max));
		let tree = parse(&text);
		assert_eq!(messages(&tree), ["collections nest too deep"], "{value}");
		let mut json = tree.to_json(NodeId::ROOT);
		for _ in 0..max - 1 {
			json = json[0].take();
		}
		assert_eq!(json, json!([null, "keep"]), "{value}");
	}

	// A quoted scalar that a later line cannot continue ends the skip there.
	let tree = parse(&format!("k: {}\"x]\nnext: 1\n", "[".repeat(max)));
	assert_eq!(nesting(&tree).0, 1);
	assert_eq!(tree.to_json(at(&tree, "next")), json!(1));
}

/// The texts of the comments leading the node at `path`.
fn leading(tree: &Tree, path: &str) -> Vec<String> {
	let comments = &tree.node(at(tree, path)).comments.before;
	comments.iter().map(|c| c.text.clone()).collect()
}

/// Parses `body`, lines holding one block collection with `{p}` marking its
/// indentation, both as the value of `k0:` and under `MAX_DEPTH` mappings
/// `kN:` nested by indentation (its collection the first past the limit),
/// each followed by a root member `after: 1`. The shallow text must parse
/// cleanly; the deep one gives just the too-deep error and reads the same
/// but for that collection, now null, including `after`'s leading
/// comments. Returns the deep tree.
fn skips_block_like_shallow(body: &str) -> Tree {
	let max = parse::MAX_DEPTH;
	let nl = if body.contains('\r') { "\r\n" } else { "\n" };
	let shallow = clean(&format!("k0:{nl}{}after: 1{nl}", body.replace("{p}", " ")));
	let mut text = String::new();
	for i in 0..max {
		let _ = write!(text, "{}k{i}:{nl}", " ".repeat(i));
	}
	let _ = write!(text, "{}after: 1{nl}", body.replace("{p}", &" ".repeat(max)));
	let tree = parse(&text);
	assert_eq!(messages(&tree), ["collections nest too deep"], "{body:?}");
	let mut skipped = serde_json::Value::Null;
	for i in (1..max).rev() {
		skipped = json!({ format!("k{i}"): skipped });
	}
	let mut expected = shallow.to_json(NodeId::ROOT);
	expected["k0"] = skipped;
	assert_eq!(tree.to_json(NodeId::ROOT), expected, "{body:?}");
	assert_eq!(leading(&tree, "after"), leading(&shallow, "after"), "{body:?}");
	tree
}

/// Parses `body`, the entries of a flow mapping whose first value is a
/// collection, both in `{a: …}` and in `MAX_DEPTH` such mappings nested
/// through `a` (that collection the first past the limit). The shallow
/// text must parse cleanly; the deep one gives just the too-deep error and
/// reads the same but for that collection, now null.
fn skips_flow_like_shallow(body: &str) {
	let max = parse::MAX_DEPTH;
	let mut expected = clean(&format!("{{a: {body}}}")).to_json(NodeId::ROOT);
	expected["a"] = serde_json::Value::Null;
	for _ in 1..max {
		expected = json!({ "a": expected });
	}
	let tree = parse(&format!("{}{body}{}", "{a: ".repeat(max), "}".repeat(max)));
	assert_eq!(messages(&tree), ["collections nest too deep"], "{body:?}");
	assert_eq!(tree.to_json(NodeId::ROOT), expected, "{body:?}");
}

#[test]
fn skipped_block_collections_run_through_comments_at_any_column() {
	for body in
		["{p}deep: 1\n# comment\n{p}deep2: 2\n", "{p}deep: 1\n  # it's ] \" {\n{p}deep2: 2\n"]
	{
		skips_block_like_shallow(body);
	}
	// A comment line after the block still leads the next member.
	let tree = skips_block_like_shallow("{p}deep: 1\n# comment\n{p}deep2: 2\n# lead\n");
	assert_eq!(leading(&tree, "after"), ["lead"]);
}

#[test]
fn skipped_block_collections_run_through_flow_continuations() {
	for body in [
		"{p}deep: [1,\n]\n",
		"{p}deep: {a: 1\n}\n",
		"{p}deep: [1\n, 2]\n",
		"{p}deep: {a: 1\n, b: 2}\n{p}deep2: 3\n",
		"{p}deep: [1, [2,\n], {a: 3\n}\n]\n",
	] {
		skips_block_like_shallow(body);
	}
}

#[test]
fn skipped_flow_collections_find_comments_where_the_parser_does() {
	for body in [
		// After `,`, `[`, `{`, a closing quote, `]`, `}` and a `:` value
		// indicator, each comment holding a close that must not count.
		"{k: [1,# comment ]\n  \"x}\"]\n}, b: keep",
		"{k: [# c ]\n  1]}, b: keep",
		"{# c }\n  k: 1}, b: keep",
		"{k: [\"x\"# ]\n  ]}, b: keep",
		"{k: [1]# }\n}, b: keep",
		"[{k: 1}# ]\n], b: keep",
		"{\"k\":# }\n  1}, b: keep",
		// `#` inside a plain scalar starts no comment.
		"[a#b], b: keep",
		"[a#], b: keep",
		"{a: 1, k:#c}, b: keep",
		"{k: v#}, b: keep",
	] {
		skips_flow_like_shallow(body);
	}
}

#[test]
fn skipped_flow_entries_span_the_entry_alone() {
	let max = parse::MAX_DEPTH;
	for tail in ["\n, keep", " # note\n  , keep", "  \n\n, keep"] {
		let shallow = format!("[k: 1{tail}]");
		let tree = clean(&shallow);
		assert_eq!(&shallow[tree.node(at(&tree, "0")).span.clone()], "k: 1", "{tail:?}");

		let text = format!("{}k: 1{tail}{}", "[".repeat(max), "]".repeat(max));
		let tree = parse(&text);
		assert_eq!(messages(&tree), ["collections nest too deep"], "{tail:?}");
		let skipped = tree.node(at(&tree, &"0/".repeat(max)));
		assert_eq!(skipped.value, Value::Null, "{tail:?}");
		assert_eq!(&text[skipped.span.clone()], "k: 1", "{tail:?}");
	}
}

#[test]
fn skipped_collections_read_scalars_tags_and_empty_nodes() {
	for body in [
		// An escaped backslash just before the closing quote.
		"[\"x\\\\\"], b: keep",
		"{k: \"x\\\\\"}, b: keep",
		// CRLF line breaks in a quoted scalar and between entries.
		"{k: \"l1\r\n  ]l2\",\r\n  m: [1,\r\n  2]}, b: keep",
		"['l1\r\n\r\n  }l2'\r\n  , x], b: keep",
		// Quotes inside plain scalars.
		"[don't], b: keep",
		"[a\"b], b: keep",
		"{k: don't, m: a\"b}, b: keep",
		// Comments holding quotes and brackets.
		"[1, # it's ] \"\n  2], b: keep",
		"{k: 1 # \"}\n  , m: '#'}, b: keep",
		// Verbatim tags before flow collections.
		"[!<tag:yaml.org,2002:seq> [a, \"]\"]], b: keep",
		"{k: !<tag:yaml.org,2002:map> {x: '}'}}, b: keep",
		// Empty nodes.
		"{a: , b: }, b: keep",
		"[k: , keep], b: keep",
	] {
		skips_flow_like_shallow(body);
	}

	for body in [
		"{p}deep: [\"x\\\\\"]\n",
		"{p}deep: \"x\\\\\"\n{p}deep2: [1]\n",
		"{p}deep: \"l1\r\n{p}  ]l2\"\r\n{p}deep2: [1,\r\n]\r\n",
		"{p}deep: don't\n{p}deep2: a\"b\n",
		"{p}deep: [don't, a\"b]\n",
		"{p}deep: [1, # it's ] \"\n{p}  2]\n# it's \" [\n{p}deep2: 1\n",
		"{p}deep: !<tag:yaml.org,2002:seq> [a, \"]\"]\n",
		"{p}- \n{p}- x\n",
		"{p}key:\n{p}key2:\n",
		// Block scalar bodies are text, brackets, quotes and `#` alike.
		"{p}deep: |\n{p}  [x\n{p}  # not a comment\n{p}  \"y\n\n{p}deep2: 2\n",
		"{p}deep: >-2\n{p}    {x\n{p}  # not a comment ]\n{p}deep2: [1,\n]\n",
	] {
		skips_block_like_shallow(body);
	}
}

#[test]
fn skipped_block_keys_take_their_column_at_their_properties() {
	for body in [
		"{p}&a deep: [1,\n{p} 2,\n]\n",
		"{p}!t deep: [1,\n{p} 2,\n]\n",
		"{p}&a !t deep: [1,\n{p} 2,\n]\n",
		"{p}&a deep: |\n{p}  x\n{p}  # note\n",
		"{p}deep: 1\n{p}&a deep2: [1,\n{p} 2,\n]\n",
		// An item whose node starts the next line.
		"{p}- \n{p}  &a k: [1,\n{p}   2,\n]\n",
		"{p}- \n{p}  &a k: |\n{p}    x\n{p}    # note\n",
	] {
		skips_block_like_shallow(body);
	}
}

#[test]
fn skipped_compact_keys_take_their_column_past_their_properties() {
	// After `- ` on the line, the properties come before the key's column.
	skips_block_like_shallow("{p}- &a k: [1,\n{p}      2,\n]\n");
	let tree = skips_block_like_shallow("{p}- &a k: |2\n{p}       x\n{p}     # note\n");
	assert_eq!(leading(&tree, "after"), ["note"]);
}

#[test]
fn set_scalars_keep_style() {
	assert_eq!(
		set(WORKFLOW, "env/RUST_LOG", New::Str("debug")),
		swap(WORKFLOW, "info   #", "debug   #")
	);
	assert_eq!(
		set(WORKFLOW, "env/RUST_LOG", New::Str("a: b")),
		swap(WORKFLOW, "info   #", "\"a: b\"   #")
	);
	assert_eq!(set(COMPOSE, "version", New::Str("3.8")), swap(COMPOSE, "\"3.9\"", "\"3.8\""));
	assert_eq!(
		set(COMPOSE, "services/web/image", New::Str("it's")),
		swap(COMPOSE, "'nginx:1.25'", "'it''s'")
	);
	assert_eq!(set(COMPOSE, "services/db/image", New::Int(5)), swap(COMPOSE, "postgres:16", "5"));
	assert_eq!(
		set(COMPOSE, "services/web/depends_on/1", New::Str("a, b")),
		swap(COMPOSE, "cache]", "\"a, b\"]")
	);
	assert_eq!(set(OPENAPI, "info/version", New::Str("true")), swap(OPENAPI, "1.0.0", "\"true\""));
	assert_eq!(
		set(OPENAPI, "paths/~1pets/get/parameters/0/required", New::Bool(true)),
		swap(OPENAPI, "false", "true")
	);
	assert_eq!(
		set(K8S, "1/spec/replicas", New::Float(2.5)),
		swap(K8S, "replicas: 3", "replicas: 2.5")
	);
	assert_eq!(set(K8S, "1/spec/replicas", New::Null), swap(K8S, "replicas: 3", "replicas: null"));
	assert_eq!(
		set(K8S, "1/spec/template/metadata/labels/version", New::Str("2.0")),
		swap(K8S, "!!str 1.0", "\"2.0\"")
	);
	assert_eq!(set(K8S, "1/metadata/labels", New::Str("x")), swap(K8S, "*labels\nspec", "x\nspec"));
	assert_eq!(set("a: 1\n", "a", New::Literal(" 0x1F ")), "a: 0x1F\n");
	assert_eq!(set("a: [1]\n", "a/0", New::Literal("{b: 2}")), "a: [{b: 2}]\n");
	assert_eq!(set("a: &x 1\n", "a", New::Int(2)), "a: &x 2\n");
	assert_eq!(set("a: !Ref old\n", "a", New::Literal("!Sub new")), "a: !Sub new\n");
	assert_eq!(set("a: 1\r\nb: 2\r\n", "b", New::Str("x\ny\n")), "a: 1\r\nb: |\r\n  x\r\n  y\r\n");
}

#[test]
fn set_empty_and_block_values() {
	assert_eq!(
		set(WORKFLOW, "on/pull_request", New::Str("x")),
		swap(WORKFLOW, "pull_request:\n", "pull_request: x\n")
	);
	assert_eq!(set("a: # note\nb: 1\n", "a", New::Int(1)), "a: 1 # note\nb: 1\n");
	assert_eq!(set("a:\n  b: 1 # c\nd: 2\n", "a", New::Int(5)), "a: 5\nd: 2\n");
	assert_eq!(set("a: &x\n  b: 1\n", "a", New::Map), "a: &x {}\n");
	assert_eq!(
		set("a:\n  b: 1\n", "a", j(json!({"c": [1, {"d": "e"}]}))),
		"a:\n  c:\n    - 1\n    - d: e\n"
	);
	assert_eq!(set("a: 1 # c\n", "a", j(json!({"b": 2}))), "a: # c\n  b: 2\n");
	assert_eq!(set("- 1\n- 2\n", "1", j(json!({"b": 2, "c": 3}))), "- 1\n- b: 2\n  c: 3\n");
	assert_eq!(set("a: {x: 1}\n", "a", j(json!({"b": [1, 2]}))), "a: {b: [1, 2]}\n");
	assert_eq!(set("a: 1\n", "", j(json!(["x"]))), "- x\n");
	assert_eq!(set("", "", New::Int(3)), "3\n");
	assert_eq!(set("# only\n", "", j(json!({"a": [1]}))), "# only\na:\n  - 1\n");
	assert_eq!(
		set(OPENAPI, "paths/~1pets/get/responses/200/description", New::Str("One\nline")),
		swap(
			OPENAPI,
			"|-\n            A paged array\n            of pets",
			"|-\n            One\n            line"
		)
	);
	assert_eq!(
		set(OPENAPI, "info/description", New::Str("Short.")),
		swap(OPENAPI, ">\n    A sample API\n    for pets.", ">-\n    Short.")
	);
	assert_eq!(
		set(WORKFLOW, "jobs/build/steps/0/uses", New::Str("a\nb\n")),
		swap(WORKFLOW, "uses: actions/checkout@v4", "uses: |\n          a\n          b")
	);
}

#[test]
fn set_to_own_value_round_trips() {
	let extra = "a: 0x1F\nb: 1.50\nc: !Ref x\nd: \"q\"\ne: |+\n  keep\n\nf: [1, {g: h}]\nh: \
	             2001-01-01\ni: .NaN\nj: ~\n";
	for text in [WORKFLOW, COMPOSE, K8S, OPENAPI, extra] {
		let tree = clean(text);
		for id in tree.ids().skip(1) {
			let node = tree.node(id);
			let json = tree.to_json(id);
			let literal = &text[node.span.clone()];
			let value = match &node.value {
				Value::Null => New::Null,
				Value::Bool(b) => New::Bool(*b),
				Value::Int(i) => New::Int(*i),
				Value::Float(f) => New::Float(*f),
				Value::Str(s) => New::Str(s),
				Value::Map | Value::List => New::Json(&json),
				_ => New::Literal(literal),
			};
			let splices = edit(&tree, text, &Op::Set { node: id, value }).expect("set");
			assert_eq!(apply(text, &splices), text, "{:?}", tree.path(id));
		}
	}
}

#[test]
fn rename_keys() {
	let rename =
		|text, path, key: &'static str| run(text, |t| Op::Rename { node: at(t, path), key });
	assert_eq!(rename(WORKFLOW, "env/RUST_LOG", "LOG"), swap(WORKFLOW, "RUST_LOG:", "LOG:"));
	assert_eq!(rename(WORKFLOW, "env/RUST_LOG", "a: b"), swap(WORKFLOW, "RUST_LOG:", "\"a: b\":"));
	assert_eq!(
		rename(OPENAPI, "paths/~1pets/get/responses/200", "201"),
		swap(OPENAPI, "'200'", "'201'")
	);
	assert_eq!(
		rename(COMPOSE, "services/web/depends_on", "after"),
		swap(COMPOSE, "depends_on", "after")
	);
	assert_eq!(rename("x: {a: 1}\n", "x/a", "[b]"), "x: {\"[b]\": 1}\n");
	let tree = clean(COMPOSE);
	let err = edit(&tree, COMPOSE, &Op::Rename { node: at(&tree, "services/web"), key: "db" });
	assert!(matches!(err, Err(EditError::Invalid(_))));
}

#[test]
fn insert_into_block_maps() {
	let insert = |text, path, index, key: &'static str, value| {
		run(text, |t| Op::Insert { parent: at(t, path), index, key: Some(key), value })
	};
	assert_eq!(
		insert(WORKFLOW, "env", 2, "CI", New::Bool(true)),
		swap(WORKFLOW, "COLOR: always\n", "COLOR: always\n  CI: true\n")
	);
	assert_eq!(
		insert(WORKFLOW, "jobs/build", 0, "timeout", New::Int(10)),
		swap(WORKFLOW, "    runs-on", "    timeout: 10\n    runs-on")
	);
	// after the previous sibling's whole nested block
	assert_eq!(
		insert(WORKFLOW, "on", 1, "workflow_dispatch", New::Null),
		swap(WORKFLOW, "[main]\n", "[main]\n  workflow_dispatch: null\n")
	);
	// above the next sibling's comments
	assert_eq!(
		insert("a: 1\n# about b\nb: 2\n", "", 1, "x", New::Str("y")),
		"a: 1\nx: y\n# about b\nb: 2\n"
	);
	// into a compact map, before its first key
	assert_eq!(
		insert(WORKFLOW, "jobs/build/steps/1", 0, "id", New::Str("c")),
		swap(WORKFLOW, "- name: Cache\n", "- id: c\n        name: Cache\n")
	);
	// an empty `key:` takes children one unit deeper (four here)
	assert_eq!(
		insert("a:\n    b: 1\nc:\n", "c", 0, "d", j(json!({"e": [1]}))),
		"a:\n    b: 1\nc:\n    d:\n        e:\n            - 1\n"
	);
	assert_eq!(insert("a: 1\r\n", "", 1, "b", New::Str("q'")), "a: 1\r\nb: q'\r\n");
	assert_eq!(insert("a: 1\n", "", 1, "b", New::Str("x\ny")), "a: 1\nb: |-\n  x\n  y\n");
	assert_eq!(insert("a:  1\nbb: 2\n", "", 2, "c", New::Int(3)), "a:  1\nbb: 2\nc:  3\n");
	assert_eq!(insert("'a': 1\n", "", 1, "b", New::Int(2)), "'a': 1\n'b': 2\n");
	assert_eq!(insert("", "", 0, "a", New::Int(1)), "a: 1\n");
	let tree = clean(COMPOSE);
	let op = Op::Insert {
		parent: at(&tree, "services"),
		index:  0,
		key:    Some("db"),
		value:  New::Null,
	};
	assert!(matches!(edit(&tree, COMPOSE, &op), Err(EditError::Invalid(_))));
}

#[test]
fn insert_into_sequences_and_flow() {
	let insert = |text, path, index, key: Option<&'static str>, value| {
		run(text, |t| Op::Insert { parent: at(t, path), index, key, value })
	};
	// GitHub Actions steps: `- name: x` items
	assert_eq!(
		insert(
			WORKFLOW,
			"jobs/build/steps",
			3,
			None,
			j(json!({"name": "Lint", "run": "cargo clippy"}))
		),
		swap(
			WORKFLOW,
			"cargo test --all\n",
			"cargo test --all\n      - name: Lint\n        run: cargo clippy\n"
		)
	);
	assert_eq!(
		insert(WORKFLOW, "jobs/build/steps", 1, None, New::Str("x")),
		swap(WORKFLOW, "      # cache deps", "      - x\n      # cache deps")
	);
	// a sequence at its key's column
	assert_eq!(
		insert(COMPOSE, "services/db/volumes", 1, None, New::Str("logs:/var/log")),
		swap(COMPOSE, "/data\n", "/data\n    - logs:/var/log\n")
	);
	assert_eq!(
		insert(COMPOSE, "services/web/ports", 0, None, New::Str("8080:80")),
		swap(COMPOSE, "      - \"80:80\"", "      - \"8080:80\"\n      - \"80:80\"")
	);
	assert_eq!(
		insert(COMPOSE, "services/web/depends_on", 2, None, New::Str("queue")),
		swap(COMPOSE, "cache]", "cache, queue]")
	);
	assert_eq!(
		insert(COMPOSE, "services/web/depends_on", 0, None, New::Int(1)),
		swap(COMPOSE, "[db", "[1, db")
	);
	assert_eq!(
		insert(COMPOSE, "volumes/db-data", 0, Some("driver"), New::Str("local")),
		swap(COMPOSE, "{}", "{driver: local}")
	);
	assert_eq!(
		insert("a: [\n  1,\n  2,\n]\n", "a", 2, None, New::Int(3)),
		"a: [\n  1,\n  2,\n  3,\n]\n"
	);
	assert_eq!(insert("a: [ ]\n", "a", 0, None, j(json!({"k": [1]}))), "a: [ {k: [1]} ]\n");
	assert_eq!(insert("a:\n", "a", 0, None, New::Int(1)), "a:\n  - 1\n");
	assert_eq!(insert("-\n", "0", 0, Some("k"), New::Int(1)), "- k: 1\n");
	assert_eq!(
		insert(K8S, "", 2, None, j(json!({"kind": "Service"}))),
		swap(K8S, "\"8080\"]\n", "\"8080\"]\n---\nkind: Service\n")
	);
}

#[test]
fn remove_entries() {
	let remove = |text, path| run(text, |t| Op::Remove { node: at(t, path) });
	// whole entry lines with the nested block and leading comments
	assert_eq!(
		remove(WORKFLOW, "jobs/build/steps/1"),
		swap(
			WORKFLOW,
			"      # cache deps\n      - name: Cache\n        uses: actions/cache@v4\n        \
			 with:\n          path: ~/.cargo\n          key: ${{ runner.os }}-cargo\n",
			""
		)
	);
	assert_eq!(
		remove(WORKFLOW, "env/RUST_LOG"),
		swap(WORKFLOW, "  RUST_LOG: info   # verbose\n", "")
	);
	assert_eq!(remove(WORKFLOW, "name"), swap(WORKFLOW, "# CI for the app\nname: CI\n", ""));
	assert_eq!(remove(COMPOSE, "services/web/depends_on/0"), swap(COMPOSE, "[db, ", "["));
	assert_eq!(remove(COMPOSE, "services/web/depends_on/1"), swap(COMPOSE, ", cache]", "]"));
	assert_eq!(
		remove(COMPOSE, "services/web/environment/0"),
		swap(COMPOSE, "environment:\n      - KEY=value", "environment: []")
	);
	assert_eq!(
		remove(WORKFLOW, "jobs/build/steps/2/name"),
		swap(WORKFLOW, "- name: Test\n        run", "- run")
	);
	assert_eq!(remove("a:\n  - k: 1\n", "a/0/k"), "a:\n  - {}\n");
	assert_eq!(remove("a: 1\nb: 2", "b"), "a: 1");
	assert_eq!(remove("a: [x]\n", "a/0"), "a: []\n");
	assert_eq!(remove("a: 1\r\nb: 2\r\nc: 3\r\n", "b"), "a: 1\r\nc: 3\r\n");
	assert_eq!(remove(K8S, "1"), K8S[..K8S.find("---\napiVersion: apps").unwrap()].to_owned());
	assert_eq!(remove("a\n---\nb\n...\n# c\n---\nd\n", "1"), "a\n# c\n---\nd\n");
}

#[test]
fn move_entries() {
	let mv = |text, path, index| run(text, |t| Op::Move { node: at(t, path), index });
	assert_eq!(
		mv(WORKFLOW, "env/CARGO_TERM_COLOR", 0),
		swap(
			WORKFLOW,
			"  RUST_LOG: info   # verbose\n  CARGO_TERM_COLOR: always\n",
			"  CARGO_TERM_COLOR: always\n  RUST_LOG: info   # verbose\n"
		)
	);
	// comments travel; the blank line stays put
	assert_eq!(mv("a: 1\n\n# b\nb: 2\nc: 3\n", "a", 3), "# b\nb: 2\n\nc: 3\na: 1\n");
	assert_eq!(
		mv(WORKFLOW, "jobs/build/steps/2", 0),
		swap(
			WORKFLOW,
			"      - uses: actions/checkout@v4\n      # cache deps\n      - name: Cache\n        uses: actions/cache@v4\n        with:\n          path: ~/.cargo\n          key: ${{ runner.os }}-cargo\n      - name: Test\n        run: |\n          cargo build\n          cargo test --all\n",
			"      - name: Test\n        run: |\n          cargo build\n          cargo test --all\n      - uses: actions/checkout@v4\n      # cache deps\n      - name: Cache\n        uses: actions/cache@v4\n        with:\n          path: ~/.cargo\n          key: ${{ runner.os }}-cargo\n"
		)
	);
	// a compact map's first key
	assert_eq!(mv("- a: 1\n  b: 2\n", "0/a", 2), "- b: 2\n  a: 1\n");
	assert_eq!(
		mv(COMPOSE, "services/web/depends_on/1", 0),
		swap(COMPOSE, "[db, cache]", "[cache, db]")
	);
	let tree = clean(COMPOSE);
	let node = at(&tree, "services/web/ports/0");
	assert_eq!(edit(&tree, COMPOSE, &Op::Move { node, index: 1 }), Ok(Vec::new()));
	assert_eq!(edit(&tree, COMPOSE, &Op::Move { node, index: 0 }), Ok(Vec::new()));
}

#[test]
fn comments() {
	let comment = |text, path, c: Option<&'static str>| {
		run(text, |t| Op::Comment { node: at(t, path), text: c })
	};
	assert_eq!(
		comment(WORKFLOW, "env/CARGO_TERM_COLOR", Some("colors")),
		swap(WORKFLOW, "  CARGO_TERM", "  # colors\n  CARGO_TERM")
	);
	assert_eq!(
		comment(WORKFLOW, "jobs/build/steps/1", Some("two\n\nlines")),
		swap(WORKFLOW, "# cache deps", "# two\n      #\n      # lines")
	);
	assert_eq!(
		comment(WORKFLOW, "jobs/build/steps/1", None),
		swap(WORKFLOW, "      # cache deps\n", "")
	);
	assert_eq!(comment(K8S, "0", Some("config")), swap(K8S, "# app manifests", "# config"));
	assert_eq!(comment("- a: 1\n  b: 2\n", "0/a", Some("first")), "-\n  # first\n  a: 1\n  b: 2\n");
	assert_eq!(comment("a: [\n  1,\n]\n", "a/0", Some("one")), "a: [\n  # one\n  1,\n]\n");
	assert_eq!(comment("a: 1\r\n", "a", Some("x")), "# x\r\na: 1\r\n");
	let tree = clean("a: 1\n");
	let comments = tree.node(at(&tree, "a")).comments.clone();
	assert!(comments.before.is_empty());
	let out = comment("a: 1\n", "a", Some("note"));
	assert_eq!(clean(&out).node(at(&clean(&out), "a")).comments.before[0].text, "note");
}

const EDGES: &str = "top: &t\r\n  - - x\r\n    - y\r\n  - k: v  # c\r\n    l: [1, {m: n}]\r\n  \
                     -\r\n  - |-\r\n    lit\r\nref: *t\r\nempty:\r\nflow: {a: 1, b: [2, \
                     3]}\r\nkey with space: 'q'\r\n";

/// `json` with the value at `path` taken out.
fn without(json: &mut serde_json::Value, path: &[Seg]) {
	let (last, init) = path.split_last().expect("not the root");
	let parent = init.iter().fold(json, |v, seg| match seg {
		Seg::Key(k) => &mut v[k.as_str()],
		Seg::Index(i) => &mut v[*i],
	});
	match last {
		Seg::Key(k) => {
			parent
				.as_object_mut()
				.expect("map")
				.shift_remove(k.as_str());
		},
		Seg::Index(i) => {
			parent.as_array_mut().expect("list").remove(*i);
		},
	}
}

/// Every op on every node of the fixtures leaves text that parses cleanly
/// to the intended tree.
#[test]
fn every_op_on_every_node() {
	for text in [WORKFLOW, COMPOSE, K8S, OPENAPI, EDGES] {
		let tree = clean(text);
		let json = tree.to_json(NodeId::ROOT);
		let apply_op = |op: &Op<'_>| -> Option<Tree> {
			let splices = match edit(&tree, text, op) {
				Ok(s) => s,
				Err(EditError::Unsupported(_)) => return None,
				Err(e) => panic!("{op:?}: {e}"),
			};
			let out = apply(text, &splices);
			let again = parse(&out);
			assert!(again.errors.is_empty(), "{op:?}\n{out}\n{:?}", again.errors);
			Some(again)
		};
		for id in tree.ids().skip(1) {
			let path = tree.path(id);
			let node = tree.node(id);
			let parent = node.parent.expect("not the root");
			let index = tree
				.node(parent)
				.children
				.iter()
				.position(|&c| c == id)
				.expect("a child");
			let docs = tree.stream && parent == NodeId::ROOT;
			if let Some(after) = apply_op(&Op::Remove { node: id })
				&& !docs
			{
				let mut want = json.clone();
				without(&mut want, &path);
				assert_eq!(after.to_json(NodeId::ROOT), want, "remove {path:?}");
			}
			let siblings = tree.node(parent).children.len();
			for to in 0..=siblings {
				let Some(after) = apply_op(&Op::Move { node: id, index: to }) else {
					continue;
				};
				let mut order: Vec<usize> = (0..siblings).filter(|&k| k != index).collect();
				order.insert(if to > index { to - 1 } else { to }, index);
				let want: Vec<_> = order
					.iter()
					.map(|&k| tree.to_json(tree.node(parent).children[k]))
					.collect();
				let moved = after.find(&tree.path(parent)).expect("parent");
				let got: Vec<_> = after
					.node(moved)
					.children
					.iter()
					.map(|&c| after.to_json(c))
					.collect();
				assert_eq!(got, want, "move {path:?} to {to}");
			}
			for value in [
				New::Str("hello world"),
				New::Int(1),
				j(json!({"k": [1, {"z": "a b"}]})),
				New::Str("multi\nline\n"),
				New::List,
			] {
				let Some(after) = apply_op(&Op::Set { node: id, value }) else {
					continue;
				};
				let want = match value {
					New::Str(s) => json!(s),
					New::Int(i) => json!(i),
					New::Json(v) => v.clone(),
					_ => json!([]),
				};
				let mut whole = json.clone();
				without(&mut whole, &path);
				let set = after.find(&path).expect("set node");
				assert_eq!(after.to_json(set), want, "set {path:?}");
				let mut rest = after.to_json(NodeId::ROOT);
				without(&mut rest, &path);
				assert_eq!(rest, whole, "set {path:?} touched others");
			}
			if node.key.is_some() {
				let after = apply_op(&Op::Rename { node: id, key: "new key: x" }).expect("rename");
				let mut renamed = path.clone();
				*renamed.last_mut().expect("a step") = Seg::key("new key: x");
				assert_eq!(after.find(&renamed).map(|n| after.to_json(n)), Some(tree.to_json(id)));
			}
			if let Some(after) = apply_op(&Op::Comment { node: id, text: Some("note") }) {
				let c = after.find(&path).expect("commented");
				assert_eq!(
					after
						.node(c)
						.comments
						.before
						.last()
						.map(|c| c.text.as_str()),
					Some("note"),
					"{path:?}"
				);
				assert_eq!(after.to_json(NodeId::ROOT), json);
			}
			if node.value.is_container() || node.value == Value::Null {
				let n = node.children.len();
				for at in 0..=n {
					let key = (node.value != Value::List).then_some("added");
					let op = Op::Insert { parent: id, index: at, key, value: j(json!({"x": [1]})) };
					let Some(after) = apply_op(&op) else { continue };
					let p = after.find(&path).expect("parent");
					let added = after.node(p).children[at];
					assert_eq!(after.to_json(added), json!({"x": [1]}), "insert into {path:?} at {at}");
					assert_eq!(after.node(p).children.len(), n + 1);
				}
			}
		}
	}
}
