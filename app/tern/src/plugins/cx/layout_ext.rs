//! Focus-neutral arrangement operations shared by plugins and Carly.

use mlua::{Lua, Table, UserData, UserDataMethods, Value};
use stencil_i18n::tr;
use stencil_math::Size;

use super::{LayoutCx, SessionCx, app_id, borrow, layout::dir, lua_id, resolve_spec};
/// Restores the session's visible focus and private focus-event bookkeeping.
pub use crate::session::Shown;
use crate::{
	layout::{Corner, Dir, Place},
	plugins::{
		SessionInput,
		ops::layout::{begin, corner_name, grouping, parse_color},
		window::session_table,
	},
	session::{Arrange, Arranged, Arrangement, Rest, Session, TabGroup, TabTree, file::Where},
	view::{Tern, read},
};

/// Whether an operation should reveal its result (the default).
pub(super) fn reveal(opts: Option<&Table>) -> mlua::Result<bool> {
	Ok(opts
		.map(|t| t.get::<Option<bool>>("focus"))
		.transpose()?
		.flatten()
		.unwrap_or(true))
}

/// Where a new block opens and how much of its split it takes: the
/// `target`, `dir` and `ratio` fields of a `cx.canvas:open` spec or
/// `cx:new_block` options, so a sidebar opens straight at its saved width.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Placement {
	/// The pane to split (default: the focused pane, when `dir` is given).
	target: Option<u64>,
	/// The side of `target` the block takes (default: right).
	side:   Option<Dir>,
	/// The block's share of the split it opens in.
	ratio:  Option<f32>,
}

/// A split share from Lua; one not strictly between 0 and 1 raises.
fn share(ratio: f64) -> mlua::Result<f32> {
	if ratio.is_nan() || ratio <= 0.0 || ratio >= 1.0 {
		return Err(mlua::Error::runtime(
			stencil_i18n::tr!("cli.plugins_cx_layout_ext.ratio_must_be_between_and").into_owned(),
		));
	}
	Ok(ratio as f32)
}

impl Placement {
	/// Reads `target`, `dir` and `ratio` from `opts`; an unknown side or a
	/// ratio not strictly between 0 and 1 raises.
	pub(super) fn parse(opts: Option<&Table>) -> mlua::Result<Self> {
		let Some(opts) = opts else {
			return Ok(Self::default());
		};
		let ratio = opts.get::<Option<f64>>("ratio")?.map(share).transpose()?;
		Ok(Self {
			target: opts.get::<Option<i64>>("target")?.map(app_id),
			side: opts
				.get::<Option<String>>("dir")?
				.as_deref()
				.map(dir)
				.transpose()?,
			ratio,
		})
	}

	/// Placement `how` (already resolved against the focused pane) as
	/// `target` and `dir` refine it: a split on that side of that pane, or
	/// `over` that pane. A target in no tab, or a split asked of `tab` or
	/// `below`, raises.
	pub(super) fn place(&self, session: &Session, how: Where) -> mlua::Result<Where> {
		if self.target.is_none() && self.side.is_none() {
			return Ok(how);
		}
		let target = match self.target {
			Some(target) => target,
			None => session.focus_id().ok_or_else(|| {
				mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_layout_ext.no_focused_pane_to_open_beside")
						.into_owned(),
				)
			})?,
		};
		if session.tab_of(target).is_none() {
			return Err(mlua::Error::runtime(stencil_i18n::tr!(
				"cli.plugins_cx_layout_ext.no_pane_in_any_tab",
				value_1 = stencil_i18n::Arg::display(&(lua_id(target))),
			)));
		}
		match how {
			Where::Over(_) if self.side.is_none() => Ok(Where::Over(target)),
			Where::Tab | Where::Below | Where::Pip | Where::Over(_) | Where::Glimpse => {
				Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_layout_ext.target_and_dir_open_a_split_beside")
						.into_owned(),
				))
			},
			Where::Default | Where::Preview | Where::Beside | Where::Replace(_) | Where::Split(..) => {
				Ok(Where::Split(target, self.side.unwrap_or(Dir::Right)))
			},
		}
	}

	/// Gives `pane`, just opened at `how`, its ratio of the split it opened
	/// in, as far as the panes' minimum size allows; nothing without a
	/// ratio, or when `how` made no split (a tab of its own, a float, over a
	/// pane).
	pub(super) fn size(&self, app: &mut Tern, pane: u64, how: Where) {
		let Some(ratio) = self.ratio else {
			return;
		};
		if matches!(how, Where::Tab | Where::Pip | Where::Over(_) | Where::Glimpse) {
			return;
		}
		let floor = crate::view::stage::floor(app);
		app.session.set_share(pane, ratio, floor);
	}
}

/// Finishes a pane edit, either explicitly revealing it or restoring shown
/// focus.
pub(super) fn finish(app: &mut Tern, shown: Shown, pane: Option<u64>) {
	if let Some(pane) = pane {
		app.session.focus(pane);
	} else {
		shown.restore(&mut app.session);
	}
}

struct Snapshot(Arrangement);
impl UserData for Snapshot {}

/// The app id of Lua tab id `tab`; an error naming the current session's
/// tabs when no tab has it, so a script (Carly's included) cannot take a
/// rename of a tab that has closed for done.
fn known_tab(session: &Session, tab: i64) -> mlua::Result<u64> {
	let id = app_id(tab);
	if session.tab_by_id(id).is_some() {
		Ok(id)
	} else {
		Err(mlua::Error::runtime(session.no_tab(&tab.to_string(), session.space)))
	}
}

/// Registers the extended tab and pane arrangement methods.
pub(super) fn methods<'a, M: UserDataMethods<LayoutCx<'a>>>(methods: &mut M) {
	methods.add_method("move_to_tab", |_, cx, (pane, tab, opts): (i64, i64, Option<Table>)| {
		let reveal = reveal(opts.as_ref())?;
		let mut app = borrow(&cx.app)?;
		let pane = app_id(pane);
		let index = app.session.tabs.iter().position(|t| t.id == app_id(tab));
		begin(&mut app, &cx.caller);
		let shown = Shown::capture(&app.session);

		let ok = index.is_some_and(|at| app.session.move_pane_to_tab(pane, at));
		finish(&mut app, shown, (ok && reveal).then_some(pane));
		Ok((ok, (!ok).then_some("unknown tab, block already there, or block on another host")))
	});
	methods.add_method(
		"move_to_new_tab",
		|_, cx, (pane, session, opts): (i64, Option<i64>, Option<Table>)| {
			let reveal = reveal(opts.as_ref())?;
			let mut app = borrow(&cx.app)?;
			let pane = app_id(pane);
			begin(&mut app, &cx.caller);
			let shown = Shown::capture(&app.session);

			let ok = match session {
				Some(space) => app.session.move_pane_to_space(pane, app_id(space)),
				None => app.session.move_pane_to_new_tab(pane),
			};
			let tab = ok
				.then(|| {
					app.session
						.tab_of(pane)
						.map(|at| lua_id(app.session.tabs[at].id))
				})
				.flatten();
			finish(&mut app, shown, (ok && reveal).then_some(pane));
			Ok((
				tab,
				(!ok).then(|| {
					stencil_i18n::tr!(
						"cli.plugins_cx_layout_ext.unknown_block_session_sole_block_already_there"
					)
					.into_owned()
				}),
			))
		},
	);
	methods.add_method(
		"float",
		|_, cx, (pane, over, corner, opts): (i64, Option<i64>, Option<String>, Option<Table>)| {
			let reveal = reveal(opts.as_ref())?;
			let size = float_size(opts.as_ref())?;
			let corner = corner.as_deref().map(parse_corner).transpose()?;
			let mut app = borrow(&cx.app)?;
			let pane = app_id(pane);
			begin(&mut app, &cx.caller);
			let shown = Shown::capture(&app.session);

			let ok = if let Some(over) = over {
				let corner = corner
					.or_else(|| app.session.pip(pane).map(|p| p.corner))
					.unwrap_or(Corner::BottomRight);
				app.session
					.move_pane(pane, app_id(over), Place::Float(corner))
			} else if let Some(pip) = app.session.pip(pane) {
				let (owner, old) = (pip.owner, pip.corner);
				app.session.place_pip(pane, owner, corner.unwrap_or(old))
			} else {
				app.session.float(pane, None, corner)
			};
			if !ok {
				finish(&mut app, shown, None);
				let why = tr!("blocks.pip.float_needs_tiled_block");
				return Ok((false, Some(why)));
			}
			// Its glance size; focusing still grows it.
			let px = size.map(|want| crate::view::pip::requested_size(&app, pane, want));
			let not_sized = match px {
				Some(Ok(px)) => {
					app.session.resize_pip(pane, px, false);
					None
				},
				Some(Err(why)) => Some(why),
				None => None,
			};
			let focus = app.session.pip(pane).map(|p| p.owner);
			finish(&mut app, shown, focus.filter(|_| reveal));
			Ok((true, not_sized))
		},
	);
	methods.add_method(
		"dock",
		|_, cx, (pane, target, side, opts): (i64, Option<i64>, Option<String>, Option<Table>)| {
			let reveal = reveal(opts.as_ref())?;
			let side = side.as_deref().map(dir).transpose()?;
			let mut app = borrow(&cx.app)?;
			let pane = app_id(pane);
			begin(&mut app, &cx.caller);
			let shown = Shown::capture(&app.session);

			let ok = app.session.dock_pip(pane, target.map(app_id), side, None);
			finish(&mut app, shown, (ok && reveal).then_some(pane));
			Ok((ok, (!ok).then(|| tr!("blocks.pip.dock_needs_floating_block_and_leaf"))))
		},
	);
	methods.add_method("park", |_, cx, pane: i64| {
		let mut app = borrow(&cx.app)?;
		let pane = app_id(pane);
		// Panes in a tab are never parked.
		let ok = app.session.tab_of(pane).is_some();
		if ok {
			begin(&mut app, &cx.caller);
			crate::view::park::park(&mut app, pane);
		}
		Ok((ok, (!ok).then_some("unknown block, or block already parked")))
	});
	methods.add_method("unpark", |_, cx, (pane, opts): (i64, Option<Table>)| {
		let reveal = reveal(opts.as_ref())?;
		let mut app = borrow(&cx.app)?;
		let pane = app_id(pane);
		begin(&mut app, &cx.caller);
		let shown = Shown::capture(&app.session);

		let ok = app.session.deal(pane);
		finish(&mut app, shown, (ok && reveal).then_some(pane));
		Ok((ok, (!ok).then_some("block is not parked")))
	});
	methods.add_method("even", |_, cx, tab: i64| {
		let mut app = borrow(&cx.app)?;

		let floor = crate::view::stage::floor(&app);
		begin(&mut app, &cx.caller);
		app.session.equalize(app_id(tab), floor);
		Ok(())
	});
	methods.add_method("set_ratio", |_, cx, (tab, split, ratio): (i64, i64, f64)| {
		let ratio = share(ratio)?;
		let mut app = borrow(&cx.app)?;

		let floor = crate::view::stage::floor(&app);
		begin(&mut app, &cx.caller);
		Ok(app
			.session
			.set_tab_ratio(app_id(tab), app_id(split), ratio, floor))
	});
	methods.add_method("name_tab", |_, cx, (tab, name): (i64, Option<String>)| {
		let mut app = borrow(&cx.app)?;
		let tab = known_tab(&app.session, tab)?;

		begin(&mut app, &cx.caller);
		app.session.name_tab(tab, name.as_deref());
		Ok(())
	});
	methods.add_method("color_tab", |_, cx, (tab, color): (i64, Option<String>)| {
		let color = color
			.as_deref()
			.map(parse_color)
			.transpose()
			.map_err(mlua::Error::runtime)?;
		let mut app = borrow(&cx.app)?;
		let tab = known_tab(&app.session, tab)?;

		begin(&mut app, &cx.caller);
		app.session.color_tab(tab, color);
		Ok(())
	});
	methods.add_method("order_tab", |_, cx, (tab, position): (i64, usize)| {
		let mut app = borrow(&cx.app)?;

		begin(&mut app, &cx.caller);
		app.session
			.move_tab_to(app_id(tab), position.saturating_sub(1));
		Ok(())
	});
	methods.add_method("rename_session", |_, cx, (session, name): (i64, String)| {
		let mut app = borrow(&cx.app)?;
		let session = app_id(session);
		if name.trim().is_empty() {
			return Ok((false, Some("session name is blank")));
		}
		if app.session.space_of(session).is_none() {
			return Ok((false, Some("unknown session")));
		}

		begin(&mut app, &cx.caller);
		app.session.rename_space(session, name);
		Ok((true, None))
	});
	methods.add_method("color_session", |_, cx, (session, color): (i64, Option<String>)| {
		let color = color
			.as_deref()
			.map(parse_color)
			.transpose()
			.map_err(mlua::Error::runtime)?;
		let mut app = borrow(&cx.app)?;
		let session = app_id(session);
		if app.session.space_of(session).is_none() {
			return Ok((false, Some("unknown session")));
		}

		begin(&mut app, &cx.caller);
		app.session.color_space(session, color);
		Ok((true, None))
	});
	methods.add_method("snapshot", |_, cx, ()| Ok(Snapshot(borrow(&cx.app)?.session.snapshot())));
	methods.add_method("restore", |_, cx, snap: mlua::AnyUserData| {
		let snap = snap.borrow::<Snapshot>()?;
		let mut app = borrow(&cx.app)?;

		begin(&mut app, &cx.caller);
		let shown = Shown::capture(&app.session);
		let result = app.session.restore(&snap.0);
		shown.restore(&mut app.session);
		Ok(match result {
			Ok(()) => (true, None),
			Err(why) => (false, Some(why.to_owned())),
		})
	});
	methods.add_method("arrange", |lua, cx, spec: Table| {
		let mut app = borrow(&cx.app)?;
		let spec = match arrange_spec(&app.session, &spec) {
			Ok(spec) => spec,
			Err(why) => return Ok((None, Some(why.to_string()))),
		};

		begin(&mut app, &cx.caller);
		let result = app.session.arrange(&spec);
		match result {
			Ok(arranged) => Ok((Some(arranged_table(lua, &arranged)?), None)),
			Err(why) => Ok((None, Some(why))),
		}
	});
}

/// Registers sessions, tab matching and split-tree inspection.
pub(super) fn session_methods<'a, M: UserDataMethods<SessionCx<'a>>>(methods: &mut M) {
	methods.add_method("sessions", |lua, cx, ()| {
		let app = borrow(&cx.app)?;
		let list = lua.create_table()?;
		for space in &app.session.spaces {
			list.push(session_table(lua, &SessionInput::of(&app.session, space))?)?;
		}
		Ok(list)
	});
	methods.add_method("layout", |lua, cx, tab: i64| {
		let app = borrow(&cx.app)?;
		let Some(layout) = app.session.tree(app_id(tab)) else {
			return Ok(None);
		};
		let t = lua.create_table()?;
		t.set("tab", lua_id(layout.tab))?;
		t.set("root", tree_table(lua, &app.session, &layout.root)?)?;
		t.set("focus", lua_id(layout.focus))?;
		t.set("zoomed", layout.zoomed)?;
		let floats = lua.create_table()?;
		for float in layout.floats {
			let f = lua.create_table()?;
			f.set("pane", lua_id(float.pane))?;
			f.set("kind", app.session.pane(float.pane).map(read::kind))?;
			f.set("over", lua_id(float.over))?;
			f.set("corner", corner_name(float.corner))?;
			floats.push(f)?;
		}
		t.set("floats", floats)?;
		Ok(Some(t))
	});
	methods.add_method("find_tab", |_, cx, (spec, space): (String, Option<i64>)| {
		let app = borrow(&cx.app)?;
		Ok(app
			.session
			.find_tab(&spec, space.map_or(app.session.space, app_id))
			.map(lua_id))
	});
	methods.add_method("find_session", |_, cx, spec: String| {
		Ok(borrow(&cx.app)?.session.find_space(&spec).map(lua_id))
	});
	methods.add_method("tab_of", |_, cx, pane: i64| {
		let app = borrow(&cx.app)?;
		Ok(app
			.session
			.tab_of(app_id(pane))
			.map(|at| lua_id(app.session.tabs[at].id)))
	});
}

/// `float`'s `size = {w, h}` option: each a share of the owner's frame (up
/// to 1) or terminal cells (above 1).
fn float_size(opts: Option<&Table>) -> mlua::Result<Option<Size>> {
	let Some(size) = opts
		.map(|t| t.get::<Option<Table>>("size"))
		.transpose()?
		.flatten()
	else {
		return Ok(None);
	};
	let axis = |i: i64| -> mlua::Result<f32> {
		size
			.get::<Option<f32>>(i)?
			.filter(|v| v.is_finite() && *v > 0.0)
			.ok_or_else(|| {
				mlua::Error::runtime(
					"size must be {w, h}: shares of the frame (up to 1) or terminal cells",
				)
			})
	};
	Ok(Some(Size::new(axis(1)?, axis(2)?)))
}

fn parse_corner(name: &str) -> mlua::Result<Corner> {
	match name {
		"tl" => Ok(Corner::TopLeft),
		"tr" => Ok(Corner::TopRight),
		"bl" => Ok(Corner::BottomLeft),
		"br" => Ok(Corner::BottomRight),
		_ => Err(mlua::Error::runtime(stencil_i18n::tr!(
			"cli.plugins_cx_layout_ext.unknown_corner_tl_tr_bl_br",
			name = stencil_i18n::Arg::display(&name),
		))),
	}
}

/// `tree` as Lua tables: each leaf its `pane` and the `kind`
/// `cx.session:pane` reports for it.
fn tree_table(lua: &Lua, session: &Session, tree: &TabTree) -> mlua::Result<Table> {
	let t = lua.create_table()?;
	match tree {
		TabTree::Pane(id) => {
			t.set("pane", lua_id(*id))?;
			t.set("kind", session.pane(*id).map(read::kind))?;
		},
		TabTree::Split { id, axis, ratio, a, b } => {
			t.set("id", lua_id(*id))?;
			t.set(
				"split",
				if *axis == crate::layout::Axis::Row {
					"right"
				} else {
					"down"
				},
			)?;
			t.set("ratio", *ratio)?;
			t.set(1, tree_table(lua, session, a)?)?;
			t.set(2, tree_table(lua, session, b)?)?;
		},
	}
	Ok(t)
}

fn arranged_table(lua: &Lua, arranged: &Arranged) -> mlua::Result<Table> {
	let list = lua.create_table()?;
	for tab in &arranged.tabs {
		let t = lua.create_table()?;
		t.set("id", lua_id(tab.id))?;
		t.set("position", tab.position)?;
		t.set("name", tab.name.as_str())?;
		t.set("blocks", lua.create_sequence_from(tab.blocks.iter().copied().map(lua_id))?)?;
		list.push(t)?;
	}
	Ok(list)
}

fn arrange_spec(s: &Session, table: &Table) -> mlua::Result<Arrange> {
	let session = table
		.get::<Option<Value>>("session")?
		.map(|v| match v {
			Value::String(name) => s.find_space(&name.to_str()?).ok_or_else(|| {
				mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_layout_ext.unknown_session").into_owned(),
				)
			}),
			Value::Integer(id) => Ok(app_id(id)),
			Value::Number(id) => Ok(app_id(id as i64)),
			_ => Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_layout_ext.session_must_be_an_id_or_name")
					.into_owned(),
			)),
		})
		.transpose()?;
	let space = session.unwrap_or(s.space);
	let rest = match table.get::<Option<String>>("rest")?.as_deref() {
		None | Some("keep") => Rest::Keep,
		Some("last") => Rest::Last,
		_ => {
			return Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_layout_ext.rest_must_be_keep_or_last").into_owned(),
			));
		},
	};
	let mut tabs = Vec::new();
	for group in table.get::<Table>("tabs")?.sequence_values::<Table>() {
		let group = group?;
		let tab = group
			.get::<Option<Value>>("tab")?
			.map(|v| match v {
				Value::String(name) => {
					let name = name.to_str()?;
					s.find_tab(&name, space)
						.ok_or_else(|| mlua::Error::runtime(s.no_tab(&name, space)))
				},
				Value::Integer(id) => Ok(app_id(id)),
				Value::Number(id) => Ok(app_id(id as i64)),
				_ => Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_layout_ext.tab_must_be_an_id_or_tab").into_owned(),
				)),
			})
			.transpose()?;
		let mut blocks = Vec::new();
		for pane in group.get::<Table>("blocks")?.sequence_values::<Value>() {
			blocks.push(match pane? {
				Value::Integer(id) => app_id(id),
				Value::Number(id) => app_id(id as i64),
				Value::String(name) => {
					let name = name.to_str()?;
					resolve_spec(s, &name).ok_or_else(|| mlua::Error::runtime(s.no_block(&name)))?
				},
				_ => {
					return Err(mlua::Error::runtime(
						stencil_i18n::tr!(
							"cli.plugins_cx_layout_ext.blocks_must_contain_ids_or_block_specs"
						)
						.into_owned(),
					));
				},
			});
		}
		let split = group
			.get::<Option<String>>("split")?
			.map(|name| grouping(&name))
			.transpose()
			.map_err(mlua::Error::runtime)?;
		let color = group
			.get::<Option<String>>("color")?
			.map(|name| parse_color(&name))
			.transpose()
			.map_err(mlua::Error::runtime)?;
		tabs.push(TabGroup { tab, name: group.get("name")?, color, blocks, split });
	}
	Ok(Arrange { session, tabs, rest })
}

#[cfg(all(test, desktop))]
mod tests {
	use std::path::PathBuf;

	use tern_plugins::clock::Clock;

	use super::*;
	use crate::{
		plugins::{cx, ops::Caller},
		settings::{ConfirmClose, Settings},
	};

	fn app() -> Tern {
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		s.split(crate::layout::Axis::Row);
		s.new_tab();
		Tern::new(s)
	}

	const fn carly() -> Caller {
		Caller::Carly {
			origin: tern_carly::Origin::Task(tern_carly::schedule::TaskId(0)),
			turn:   17,
		}
	}

	fn run(app: &mut Tern, caller: &Caller, code: &str) -> mlua::Result<mlua::MultiValue> {
		let lua = Lua::new();
		cx::scoped(&lua, app, caller, |cx| {
			lua.globals().set("cx", cx)?;
			lua.load(code).eval()
		})
	}

	#[test]
	fn ids_past_2_44_round_trip_through_cx_as_numbers_and_strings() {
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		// A daemon past its 4096th id block, as after many `tern ls`.
		s.continue_ids_at((0x10d2 << 32) | 2);
		s.new_tab();
		let mut app = Tern::new(s);
		let pane = app.session.focus_id().expect("a focused pane");
		assert!(pane >= 1 << 44, "{pane:#x}");
		let plugin = Caller::Plugin(String::from("test"));
		let got = run(
			&mut app,
			&plugin,
			"
			local f = cx.session:focused()
			local text = string.format('%d', f)
			assert(cx.session:pane(f), 'pane by number')
			assert(cx.session:pane(text), 'pane by string')
			assert(cx.session:resolve(text) == f, 'resolve')
			local tab = cx.session:tab_of(f)
			assert(tab, 'tab_of')
			local layout = cx.session:layout(tab)
			assert(layout and layout.tab == tab and layout.focus == f, 'layout')
			assert(cx.layout:split(f, 'right'), 'split by id')
			cx.layout:focus(f)
			return f
		",
		)
		.expect("full-width ids");
		let n = match got.into_iter().next() {
			Some(mlua::Value::Number(n)) => n as i64,
			Some(mlua::Value::Integer(n)) => n,
			other => panic!("no id: {other:?}"),
		};
		assert_eq!(app_id(n), pane);
		assert_eq!(lua_id(pane), n, "Lua sees the id `tern ls` shows");
		assert_eq!(app.session.focus_id(), Some(pane));
	}

	#[test]
	fn layout_leaves_and_floats_name_the_kind_pane_reports() {
		let mut app = app();
		run(
			&mut app,
			&carly(),
			"
			local terminal = cx.session:focused()
			local block = assert(cx.canvas:open({title = 'T', md = 'x', focus = false,
				target = terminal, dir = 'right'}))
			local kinds = {}
			local function walk(node)
				if node.pane then
					assert(node.kind == cx.session:pane(node.pane).kind, node.pane)
					kinds[node.pane] = node.kind
				else
					walk(node[1])
					walk(node[2])
				end
			end
			walk(cx.session:layout(cx.session:tab_of(terminal)).root)
			assert(kinds[terminal] == 'terminal', kinds[terminal])
			assert(kinds[block] == 'plugin', kinds[block])
			assert(cx.layout:float(block))
			local floats = cx.session:layout(cx.session:tab_of(terminal)).floats
			assert(#floats == 1 and floats[1].pane == block, #floats)
			assert(floats[1].kind == 'plugin', floats[1].kind)
		",
		)
		.expect("leaf kinds");
	}

	#[test]
	fn carly_edits_creates_and_focuses_with_normal_plugin_behavior() {
		let mut app = app();
		run(
			&mut app,
			&carly(),
			"
			local tabs = cx.session:tabs()
			local p = cx.layout:split(tabs[1].pane, 'down', nil, {focus=true})
			cx.layout:name_tab(tabs[1].id, 'Build')
			cx.layout:color_tab(tabs[1].id, 'teal')
			local sessions = cx.session:sessions()
			local ok = cx.layout:color_session(sessions[1].id, 'orange')
			assert(ok and cx.session:sessions()[1].color == 'orange')
			cx.layout:color_session(sessions[1].id, nil)
			assert(cx.session:sessions()[1].color == nil)
			cx.layout:order_tab(tabs[1].id, 2)
			assert(p and cx.session:focused() == p)
			cx.layout:focus(tabs[2].pane)
			assert(cx.session:focused() == tabs[2].pane)
			local pane = cx.layout:new_tab()
			assert(pane and cx.session:focused() == pane)
		",
		)
		.expect("Carly edits");
		assert_eq!(app.carly.arrangement.as_ref().map(|(turn, ..)| *turn), Some(17));
	}

	#[test]
	fn set_ratio_moves_a_split_read_from_layout_in_any_tab() {
		let mut app = app();
		let plugin = Caller::Plugin(String::from("test"));
		let got = run(
			&mut app,
			&plugin,
			"
			local tabs = cx.session:tabs()
			-- The first tab, not the active one: `A | (B / C)`.
			local tab = tabs[1].id
			assert(cx.layout:split(cx.session:layout(tab).root[2].pane, 'down', nil, {focus=false}))
			local root = cx.session:layout(tab).root
			assert(root.id and root[2].id and root.id ~= root[2].id, 'split ids')
			assert(root[1].id == nil, 'panes carry no split id')
			assert(cx.layout:set_ratio(tab, root.id, 0.3), 'outer split')
			assert(cx.layout:set_ratio(tab, root[2].id, 0.7), 'inner split')
			local after = cx.session:layout(tab).root
			assert(math.abs(after.ratio - 0.3) < 1e-4, after.ratio)
			assert(math.abs(after[2].ratio - 0.7) < 1e-4, after[2].ratio)
			assert(after.id == root.id, 'ids stay put')
			assert(cx.layout:set_ratio(tab, 999999, 0.5) == false, 'unknown split')
			assert(cx.layout:set_ratio(999999, root.id, 0.5) == false, 'unknown tab')
			assert(cx.layout:set_ratio(tabs[2].id, root.id, 0.5) == false, 'split of another tab')
			assert(cx.layout:set_ratio(tab, root.id, 0.01), 'below the floor')
			return cx.session:layout(tab).root.ratio
		",
		)
		.expect("set_ratio");
		let Some(mlua::Value::Number(clamped)) = got.into_iter().next() else {
			panic!("no ratio");
		};
		let floor = crate::view::stage::floor(&app);
		let least = crate::layout::MIN_RATIO.max(floor.w);
		assert!(clamped as f32 >= least - 1e-6 && clamped < 0.3, "{clamped} keeps {least}");
		for bad in ["0", "1", "-0.5", "1.5", "0/0", "math.huge"] {
			let code = format!("cx.layout:set_ratio(cx.session:tabs()[1].id, 1, {bad})");
			let why = run(&mut app, &plugin, &code).expect_err(&code).to_string();
			assert!(why.contains("ratio must be between 0 and 1"), "{why}");
		}
	}

	#[test]
	fn naming_or_coloring_an_unknown_tab_raises() {
		let mut app = app();
		for code in ["cx.layout:name_tab(999999, 'Gone')", "cx.layout:color_tab(999999, 'teal')"] {
			let why = run(&mut app, &carly(), code).expect_err(code).to_string();
			assert!(why.contains("unknown tab 999999"), "{why}");
		}
	}

	#[test]
	fn carly_creation_reveals_an_initially_empty_window() {
		let mut app = app();
		while let Some(id) = app.session.panes.first().map(|p| p.id) {
			app.session.close_pane(id);
		}
		run(&mut app, &carly(), "assert(cx.layout:new_tab())").expect("create");
		assert_eq!(app.session.tabs.len(), 1);
		assert!(app.session.tab().is_some());
		assert!(app.session.focus_id().is_some());
	}

	#[test]
	fn callers_share_revealing_moves_and_raw_closes() {
		for caller in [Caller::Plugin(String::from("test")), carly()] {
			let mut app = app();
			let moved = app.session.tabs[0].root.leaves()[0];
			let target = app.session.tabs[1].focus;
			run(
				&mut app,
				&caller,
				&format!(
					"assert(select('#', cx.layout:move({}, {}, 'down')) == 1)",
					lua_id(moved),
					lua_id(target)
				),
			)
			.expect("move");
			assert_eq!(app.session.focus_id(), Some(moved));
			app.session.set_locked(app.session.space, true);
			app.session.settings.confirm_close = ConfirmClose::Always;
			run(
				&mut app,
				&caller,
				&format!("assert(select('#', cx.layout:close({})) == 0)", lua_id(moved)),
			)
			.expect("raw close");
			assert!(app.session.pane(moved).is_none());
		}
	}

	#[test]
	fn carly_can_opt_out_of_reveal_and_arrange_errors_remain_values() {
		let mut app = app();
		let focus = app.session.focus_id();
		run(
			&mut app,
			&carly(),
			"
			assert(cx.layout:new_tab(nil, {focus=false}))
			local tabs, err = cx.layout:arrange({tabs={{blocks={'missing block'}}}})
			assert(tabs == nil and string.find(err, 'unknown block'))
		",
		)
		.expect("focus option and error");
		assert_eq!(app.session.focus_id(), focus);
	}

	#[test]
	fn park_and_unpark_move_a_block_through_the_deck_and_refuse_as_values() {
		let mut app = app();
		let parked = app.session.tabs[0].root.leaves()[1];
		let focus = app.session.focus_id();
		run(
			&mut app,
			&carly(),
			&format!(
				"
				local p = {}
				assert(cx.layout:park(p))
				local ok, err = cx.layout:park(p)
				assert(not ok and err)
				local info = cx.session:pane(p)
				assert(info.parked and info.tab == nil)
				assert(cx.layout:unpark(p, {{focus=false}}))
				ok, err = cx.layout:unpark(p)
				assert(not ok and err)
			",
				lua_id(parked)
			),
		)
		.expect("park and unpark");
		assert_eq!(app.session.focus_id(), focus, "focus=false keeps the shown block");
		assert!(app.session.tab().is_some_and(|t| t.holds(parked)), "dealt into the shown tab");
	}

	#[test]
	fn carly_browser_mutations_reach_the_normal_executor() {
		use tern_plugins::vm::{Context, Owner, Profile, Setup, Vm};

		struct Dir(PathBuf);
		impl Drop for Dir {
			fn drop(&mut self) {
				let _ = std::fs::remove_dir_all(&self.0);
			}
		}
		let unique = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.expect("clock")
			.as_nanos();
		let dir =
			Dir(std::env::temp_dir().join(format!("tern-cx-browser-{}-{unique}", std::process::id())));
		std::fs::create_dir_all(&dir.0).expect("VM directory");
		let vm = Vm::new(Setup {
			context: Context::Window,
			owner:   Owner {
				id: String::from("test"),
				name: String::from("Test"),
				dir: dir.0.clone(),
				..Owner::default()
			},
			data:    dir.0.join("data"),
			wake:    stencil_thread::Wake::Noop,
			clock:   Clock::default(),
			profile: Profile::Plugin,
		})
		.expect("VM");
		let mut app = app();
		cx::scoped(vm.lua(), &mut app, &carly(), |cx| {
			vm.lua().globals().set("cx", cx)?;
			vm.lua()
				.load(
					"
				assert(cx.browser:call({op='input', block=cx.session:focused(), text='hello'}))
			",
				)
				.exec()
		})
		.expect("browser awaitable");
	}

	#[test]
	fn i18n_float_and_dock_report_localized_errors_to_lua() {
		use stencil_i18n::{Locale, with_locale};

		let mut app = app();
		let pane = lua_id(app.session.focus_id().expect("a pane in its own tab"));
		let caller = carly();
		for (locale, errors) in [
			(Locale::EN, [
				"picture in picture needs another tiled block on the same host",
				"block is not floating, or target is not a leaf of its tab",
			]),
			(Locale::parse("ja").unwrap(), [
				"ピクチャーインピクチャーには、同じホスト上に別のタイル表示のブロックが必要です",
				"ブロックがフローティング表示されていないか、\
				 移動先が同じタブの末端ブロックではありません",
			]),
		] {
			with_locale(locale, || {
				for (method, expected) in [("float", errors[0]), ("dock", errors[1])] {
					let code = format!(
						"local ok, why = cx.layout:{method}({pane})
						assert(ok == false and why == {expected:?}, tostring(why))"
					);
					run(&mut app, &caller, &code).expect(method);
				}
			});
		}
	}

	/// A window of one tab split in two, laid out: its left and right leaves.
	fn laid_out() -> (Tern, u64, u64) {
		use crate::view::commands::Command;

		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		Command::SplitRight.run(&mut app);
		app.render();
		app.ui.update(1000.0);
		let leaves = app.session.tab().expect("a tab").root.leaves();
		let [left, right] = leaves[..] else {
			panic!("two leaves: {leaves:?}");
		};
		(app, left, right)
	}

	#[test]
	fn float_sizes_a_float_by_its_frame_share_or_in_cells() {
		let (mut app, left, right) = laid_out();
		let plugin = Caller::Plugin(String::from("test"));
		let float = |app: &mut Tern, corner: &str, size: &str| {
			run(
				app,
				&plugin,
				&format!(
					"local ok, why = cx.layout:float({}, nil, {corner}, {{size = {size}}})
					assert(ok and why == nil, why)",
					lua_id(right)
				),
			)
		};
		float(&mut app, "'tl'", "{0.4, 0.3}").expect("a share of the frame");
		// The owner is the tab's only leaf now: its frame is the stage's width.
		let sw = app.ui.box_size(app.stage.root()).w;
		let pip = app.session.pip(right).expect("it floats").clone();
		assert_eq!((pip.owner, pip.corner), (left, Corner::TopLeft));
		assert_eq!(pip.size.w, (0.4 * sw).round());

		// Moving it again: the size alone changes, its corner stays. (Sizes
		// in terminal cells: `pip::tests`, since this window measures no grid.)
		float(&mut app, "nil", "{0.3, 0.3}").expect("a new share");
		let pip = app.session.pip(right).expect("still floats");
		assert_eq!(pip.corner, Corner::TopLeft);
		assert_eq!(pip.size.w, (0.3 * sw).round());

		for bad in ["{0, 1}", "{0.5}", "{-2, 10}"] {
			float(&mut app, "nil", bad).expect_err(bad);
		}
	}
}
