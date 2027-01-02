//! A pane opened from the command palette in a headless window takes the
//! keyboard: typing and Close pane go to it, never to the pane the palette
//! opened over.

use stencil_harness::{Session, Viewport};
use tern::view::Tern;

/// Close pane as this host's keyboard reports it: ⌘W, or Ctrl+Shift+W on PCs,
/// whose Ctrl is the harness's `Meta`.
const CLOSE: &str = if stencil_termview::Keyboard::HOST.is_pc() {
	"key Meta+Shift+w"
} else {
	"key Meta+w"
};

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// A window on one shell holding the keyboard, and the shell's pane.
fn window(name: &str) -> (Session<Tern>, u64) {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1280.0, height: 800.0, scale: 1.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "ready");
	run(&mut session, "click \".tn-pane .tn-body\"");
	let shell = session.app().session.focus_id().expect("a shell");
	assert!(keys_in(&mut session, ".tn-pane"), "the shell holds the keys");
	(session, shell)
}

/// Whether the keyboard is in an element under `selector`.
fn keys_in(session: &mut Session<Tern>, selector: &str) -> bool {
	let ui = &session.app().ui;
	ui.focused()
		.is_some_and(|f| ui.closest(f, selector).is_some())
}

/// Chooses the palette's first row for `query`, as ↵ does, and returns the
/// pane that opened beside `shell`, once it holds the keyboard.
fn choose(session: &mut Session<Tern>, shell: u64, query: &str) -> u64 {
	run(session, &format!("palette {query:?}"));
	run(session, "key Enter");
	let opened = session
		.app()
		.session
		.panes
		.iter()
		.map(|p| p.id)
		.find(|&id| id != shell)
		.expect("a pane opened");
	// Before the block has loaded, too: keys typed now must not reach the shell.
	assert_eq!(session.app().session.focus_id(), Some(opened));
	run(session, "wait 600");
	assert_eq!(session.app().session.focus_id(), Some(opened));
	assert!(keys_in(session, ".tn-pane.file"), "the opened block holds the keys");
	opened
}

#[test]
fn a_note_made_from_the_palette_takes_what_is_typed() {
	let (mut session, shell) = window("palette-focus-note");
	choose(&mut session, shell, "new note");
	run(&mut session, "type \"groceries\"");
	run(&mut session, "wait 300");
	let ui = &session.app().ui;
	let note = ui.query_all(".tn-pane.file").expect("a selector")[0];
	assert!(ui.text_content(note).contains("groceries"));
}

#[test]
fn closing_a_file_opened_from_the_palette_keeps_the_shell() {
	let (mut session, shell) = window("palette-focus-file");
	let path = std::env::temp_dir().join(format!("palette-focus-{}.txt", std::process::id()));
	std::fs::write(&path, "what\n").expect("the file");
	choose(&mut session, shell, &path.to_string_lossy());
	run(&mut session, CLOSE);
	run(&mut session, "wait 600");
	std::fs::remove_file(&path).expect("the file");
	let panes: Vec<u64> = session.app().session.panes.iter().map(|p| p.id).collect();
	assert_eq!(panes, [shell]);
	assert_eq!(session.app().session.focus_id(), Some(shell));
	assert!(!keys_in(&mut session, ".tn-pane.file"));
	assert!(keys_in(&mut session, ".tn-pane"), "the shell has the keys back");
}
