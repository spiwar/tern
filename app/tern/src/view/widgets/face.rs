//! What each widget shows now ([`face`]), from the session, the feeds and
//! the plugins: one [`Face`] per placed widget, compared with the last one
//! drawn so only a changed widget redraws. Tern's own widgets draw through
//! their skins (`super::skins`), which build on the generic faces here
//! ([`builtin`], [`usage`]).

use std::fmt::Write as _;

use jiff::Timestamp;
use stencil_i18n::tr;
use stencil_procs::Vitals;
use stencil_term::status::State;
use tern_icons::Icon;

use super::{
	Tern,
	draw::{Act, Face, Glyph, Meter, logo},
	feeds::Source,
	pane::Facts,
};
use crate::{
	plugins::{PaneInput, WidgetDecl},
	usage::Provider,
	view::procs::units,
	widgets::{Builtin, Placed, Style},
};

/// What computing faces reads, gathered once per sync.
pub struct Cx<'a> {
	/// The window.
	pub app:   &'a Tern,
	/// The pane widgets' facts (when a pane widget shows).
	pub facts: Option<&'a Facts>,
	/// The plugins' widgets (when a plugin widget shows).
	pub decls: &'a [WidgetDecl],
	/// The focused pane as plugins see it.
	pub pane:  Option<PaneInput>,
	/// The time.
	pub now:   Timestamp,
}

/// What `placed` shows.
pub fn face(cx: &Cx<'_>, placed: &Placed) -> Face {
	if let Some(face) = super::skins::face(cx, placed) {
		return face;
	}
	match placed.kind() {
		Some(crate::widgets::Kind::Plugin { plugin, widget }) => {
			plugin_widget(cx, placed, plugin, widget)
		},
		_ => Face::Blank(placed.id.clone()),
	}
}

/// `face`, or for one with nothing to show now ([`Face::empty`]) a blank
/// naming widget `placed`.
pub fn named(app: &Tern, face: Face, placed: &Placed) -> Face {
	if face.empty() {
		Face::Blank(super::name(app, placed))
	} else {
		face
	}
}

/// A builtin's generic face in `style`: its meter, or its pane face.
pub(super) fn builtin(cx: &Cx<'_>, b: Builtin, style: Style) -> Face {
	let facts = cx.facts;
	let meter = |m: Meter| Face::Meter(m, style);
	match b {
		Builtin::Spacer => Face::Spacer,
		Builtin::Cwd => Face::Cwd(facts.map_or_default(|f| f.cwd.clone())),
		Builtin::Git => Face::Git(facts.and_then(|f| f.git.clone())),
		Builtin::Lsp => {
			use crate::view::file::lsp::{Status, focused_server};

			let Some(server) = focused_server(cx.app) else {
				return Face::Blank(super::edit::builtin_name(b).into_owned());
			};
			let name = server.server.unwrap_or("LSP");
			let state = server.state.label();
			let tone = match server.state {
				Status::Ready => "ok",
				Status::Error => "bad",
				Status::Starting => "accent",
				Status::Off | Status::Waiting | Status::Stopped => "muted",
			};
			meter(Meter {
				icon: Some(Glyph::Icon(b.icon())),
				text: format!("{name} · {state}"),
				title: format!(
					"{} · {state}\n{}",
					server.language,
					server.error.or(server.workspace).unwrap_or(name)
				),
				tone: Some(tone.into()),
				..Meter::default()
			})
		},
		Builtin::Run => Face::Run(facts.map_or_default(|f| f.run.clone())),
		Builtin::Lines | Builtin::Size => {
			let line = facts
				.map(|f| {
					if b == Builtin::Lines {
						&f.lines
					} else {
						&f.size
					}
				})
				.cloned()
				.unwrap_or_default();
			meter(Meter { text: line.text, title: line.title, ..Meter::default() })
		},
		Builtin::Status => {
			let segments = match &cx.pane {
				Some(pane) if cx.app.plugins.formatters().status => cx.app.plugins.status(pane),
				_ => Vec::new(),
			};
			if segments.is_empty() {
				Face::Blank(b.name().to_owned())
			} else {
				Face::Segments(segments)
			}
		},
		Builtin::Cpu
		| Builtin::Memory
		| Builtin::Gpu
		| Builtin::Disk
		| Builtin::Network
		| Builtin::Load => match system(&cx.app.widgets.feeds.vitals, b) {
			Some(m) => meter(m),
			None => Face::Blank(b.name().to_owned()),
		},
		Builtin::Agents => meter(agents(cx.app)),
		Builtin::Clock => meter(clock(cx.now)),
		Builtin::Version => meter(version(cx.app, false)),
	}
}

/// The share past which a meter's gauge warns, and past which it alarms.
const fn levels(b: Builtin) -> (f32, f32) {
	match b {
		Builtin::Memory | Builtin::Disk => (0.85, 0.95),
		_ => (0.8, 0.95),
	}
}

/// `data-level` for `share` against `(warn, bad)`.
fn level(share: f32, (warn, bad): (f32, f32)) -> Option<&'static str> {
	if share >= bad {
		Some("bad")
	} else if share >= warn {
		Some("warn")
	} else {
		None
	}
}

/// `share` (0–1) as a whole percent: `33%`.
fn percent(share: f32) -> String {
	format!("{:.0}%", (share * 100.0).clamp(0.0, 100.0))
}

/// `part` of `whole` (0 without a whole).
#[expect(clippy::cast_precision_loss, reason = "a meter's share")]
fn share(part: u64, whole: u64) -> f32 {
	if whole == 0 {
		0.0
	} else {
		part as f32 / whole as f32
	}
}

/// A system meter's face from the samples `history` (oldest first); `None`
/// before the first sample, or where the machine can't tell (no GPU
/// reading).
fn system(history: &std::collections::VecDeque<Vitals>, b: Builtin) -> Option<Meter> {
	let now = history.back()?;
	let of = |f: fn(&Vitals) -> f32| history.iter().map(f).collect::<Vec<_>>();
	let icon = Some(Glyph::Icon(b.icon()));
	let m = match b {
		Builtin::Cpu => {
			let v = now.cpu / 100.0;
			Meter {
				value: Some(v),
				series: of(|s| s.cpu / 100.0),
				text: percent(v),
				title: tr!(
					"widgets.face.cpu_across_cores",
					value1 = stencil_i18n::Arg::display(&(percent(v))),
					value2 = stencil_i18n::Arg::display(&now.cores),
				),
				level: level(v, levels(b)),
				..Meter::default()
			}
		},
		Builtin::Memory => {
			let v = share(now.memory_used, now.memory_total);
			Meter {
				value: Some(v),
				series: of(|s| share(s.memory_used, s.memory_total)),
				text: percent(v),
				title: tr!(
					"widgets.face.memory_in_use_of",
					value1 = stencil_i18n::Arg::display(&(units::size(now.memory_used))),
					value2 = stencil_i18n::Arg::display(&(units::size(now.memory_total))),
					value3 = stencil_i18n::Arg::display(&(percent(v))),
				),
				level: level(v, levels(b)),
				..Meter::default()
			}
		},
		Builtin::Gpu => {
			let v = now.gpu? / 100.0;
			Meter {
				value: Some(v),
				series: of(|s| s.gpu.unwrap_or(0.0) / 100.0),
				text: percent(v),
				title: tr!("widgets.face.gpu", value = stencil_i18n::Arg::display(&(percent(v)))),
				level: level(v, levels(b)),
				..Meter::default()
			}
		},
		Builtin::Disk => {
			let v = share(now.disk_used, now.disk_total);
			Meter {
				value: Some(v),
				text: percent(v),
				title: tr!(
					"widgets.face.home_volume_used_of_free",
					value1 = stencil_i18n::Arg::display(&(units::size(now.disk_used))),
					value2 = stencil_i18n::Arg::display(&(units::size(now.disk_total))),
					value3 = stencil_i18n::Arg::display(
						&(units::size(now.disk_total.saturating_sub(now.disk_used)))
					),
				),
				level: level(v, levels(b)),
				..Meter::default()
			}
		},
		Builtin::Network => {
			// The graph scales to its busiest sample, and never below
			// 64 KB/s, so an idle line stays low.
			let total = |s: &Vitals| s.net_rx + s.net_tx;
			let peak = history.iter().map(total).max().unwrap_or(0).max(64 << 10);
			let speed = |n: u64| {
				let rate = units::rate(n);
				if rate.is_empty() {
					tr!("widgets.face.label_0_b_s").into_owned()
				} else {
					rate
				}
			};
			Meter {
				series: history.iter().map(|s| share(total(s), peak)).collect(),
				text: format!("↓ {} ↑ {}", speed(now.net_rx), speed(now.net_tx)),
				title: tr!(
					"widgets.face.network_down_up",
					value1 = stencil_i18n::Arg::display(&(speed(now.net_rx))),
					value2 = stencil_i18n::Arg::display(&(speed(now.net_tx))),
				),
				..Meter::default()
			}
		},
		Builtin::Load => {
			let text = now
				.load
				.map_or_else(|| String::from("—"), |[a, b, c]| format!("{a:.2} {b:.2} {c:.2}"));
			Meter {
				text,
				title: tr!(
					"widgets.face.load_average_over_1_5_and_15_minutes_on_cores",
					value = stencil_i18n::Arg::display(&now.cores),
				),
				..Meter::default()
			}
		},
		_ => return None,
	};
	Some(Meter { icon, ..m })
}

/// The Agents widget: how many agents work, wait on the user, and have
/// results unseen, across every tab; a click focuses the one that most
/// needs the user.
fn agents(app: &Tern) -> Meter {
	let (mut working, mut waiting, mut done) = (0, 0, 0);
	let mut title = String::new();
	let mut next: Option<(u8, u64)> = None;
	for p in app.session.panes.iter().filter(|p| p.is_agent()) {
		let (word, rank) = match p.state() {
			Some(State::Blocked) => {
				waiting += 1;
				(tr!("widgets.skins_agents.phrase_waiting"), 3)
			},
			Some(State::Done) => {
				done += 1;
				(tr!("widgets.skins_agents.phrase_done"), 2)
			},
			Some(State::Working) => {
				working += 1;
				(tr!("widgets.skins_agents.phrase_working"), 1)
			},
			_ => continue,
		};
		let _ = writeln!(title, "{}: {word}", p.label());
		if next.is_none_or(|(r, _)| rank > r) {
			next = Some((rank, p.id));
		}
	}
	let mut parts = Vec::new();
	for (n, key) in [
		(working, "widgets.skins_agents.working"),
		(waiting, "widgets.face.waiting"),
		(done, "widgets.skins_agents.done"),
	] {
		if n > 0 {
			parts.push(tr!(key, n = n));
		}
	}
	let idle = parts.is_empty();
	Meter {
		icon: Some(Glyph::Icon(Icon::Sparkle)),
		text: if idle {
			tr!("widgets.face.no_agents_at_work").into_owned()
		} else {
			parts.join(" · ")
		},
		title: if idle {
			tr!("widgets.face.no_agent_is_working_or_waiting").into_owned()
		} else {
			title.trim_end().to_owned()
		},
		tone: if waiting > 0 {
			Some(String::from("accent"))
		} else if idle {
			Some(String::from("muted"))
		} else {
			None
		},
		click: next.map(|(_, id)| Act::Focus(id)),
		..Meter::default()
	}
}

/// The clock: `14:05`, the date in its tooltip. A headless run (whose clock
/// the harness pinned) tells it in UTC, so its shots match everywhere.
fn clock(now: Timestamp) -> Meter {
	let tz = if stencil_time::clock::pinned().is_some() {
		jiff::tz::TimeZone::UTC
	} else {
		jiff::tz::TimeZone::system()
	};
	let at = now.to_zoned(tz);
	Meter {
		text: at.strftime("%H:%M").to_string(),
		title: stencil_time::date::weekday_date_year(at.date()),
		..Meter::default()
	}
}

/// The Version widget: Tern's version (`build`: with its commit, `0.9.18
/// (abc1234)`), this build in its tooltip. Once an update is ready it says
/// which version a restart brings, in the accent: `0.9.18 → 0.9.19`.
pub(super) fn version(app: &Tern, build: bool) -> Meter {
	let this = if build {
		crate::this_build()
	} else {
		crate::VERSION.to_owned()
	};
	#[cfg(desktop)]
	if let Some(release) = crate::view::update::pending(app) {
		return Meter {
			icon: Some(Glyph::Icon(Icon::Download)),
			text: format!("{this} → {}", release.version),
			title: tr!(
				"widgets.face.tern_is_ready_restart_to_update",
				value = stencil_i18n::Arg::display(&(release.label())),
			),
			tone: Some(String::from("accent")),
			..Meter::default()
		};
	}
	#[cfg(not(desktop))]
	let _ = app;
	Meter {
		icon: Some(Glyph::Icon(Icon::Tern)),
		text: this,
		title: tr!("widgets.face.tern", value = stencil_i18n::Arg::display(&(crate::this_build()))),
		..Meter::default()
	}
}

/// Provider `id`'s usage widget in `style`: its logo, the fullest window's
/// gauge, each headline window's share and time to reset (`7% 28m · 33%
/// 4d3h · Fab 69%`), every window in the tooltip. Its card
/// (`cards::usage`) tells each account's and refreshes.
pub(super) fn usage(cx: &Cx<'_>, id: &str, style: Style) -> Face {
	let feeds = &cx.app.widgets.feeds;
	let icon = Some(Glyph::Icon(logo(id)));
	let Some((p, source)) = feeds.provider(id) else {
		let (text, title) = match feeds.failure(None) {
			Some(why) => (String::from("—"), why),
			None if feeds.reported() => {
				return Face::Blank(tr!("widgets.face.usage", id = stencil_i18n::Arg::display(&id)));
			},
			None => (String::from("…"), tr!("widgets.face.reading_usage_from_omp").into_owned()),
		};
		let tone = Some(String::from("muted"));
		return Face::Meter(Meter { icon, text, title, tone, ..Meter::default() }, style);
	};
	let peak = p.peak();
	let meter = Meter {
		icon,
		value: Some(peak),
		text: usage_text(p, cx.now),
		title: usage_title(p, cx.now, feeds.failure(Some(source)).as_deref(), source),
		level: level(peak, (0.75, 1.0)),
		tone: p.held.map(|_| String::from("muted")),
		..Meter::default()
	};
	Face::Meter(meter, style)
}

/// A provider's headline windows: each one's share, then its time to reset
/// (else its name): `7% 28m · 33% 4d3h`. A meter beside the plain windows
/// goes by its name and leaves out a reset its plain window of the same
/// length already tells (`… · 80% 1h21m · Fab 69%`).
pub fn usage_text(p: &Provider, now: Timestamp) -> String {
	let headline = p.headline();
	headline
		.iter()
		.map(|w| {
			let pct = percent(w.used);
			let when = w.resets.map(|at| crate::usage::left(at, now));
			let name = p.window_name(w, true);
			if w.meter.is_none() || name == w.label {
				return format!("{pct} {}", when.unwrap_or_else(|| w.label.clone()));
			}
			let told = headline
				.iter()
				.any(|o| o.meter.is_none() && o.duration == w.duration && o.resets == w.resets);
			match when {
				Some(when) if !told => format!("{name} {pct} {when}"),
				_ => format!("{name} {pct}"),
			}
		})
		.collect::<Vec<_>>()
		.join(" · ")
}

/// A usage widget's tooltip: the provider, then every window (meters too)
/// with its share, accounts and reset; `failed`: why the last refresh
/// brought nothing new.
fn usage_title(p: &Provider, now: Timestamp, failed: Option<&str>, source: Source<'_>) -> String {
	let mut out = if matches!(source, Source::Chat) {
		tr!("widgets.mod.usage", value = stencil_i18n::Arg::display(&p.name))
	} else {
		tr!("widgets.face.usage_as_omp_reports_it", value = stencil_i18n::Arg::display(&p.name))
	};
	for w in &p.windows {
		let mut name = p.window_name(w, false);
		if w.meter.is_some() && w.model.is_none() && !name.ends_with(&w.label) {
			name = format!("{} ({name})", w.label);
		}
		out.push_str(&tr!(
			"widgets.face.window_usage",
			name = name.as_str(),
			usage = percent(w.used)
		));
		if w.accounts > 1 {
			out.push_str(&tr!("widgets.face.across_accounts", count = w.accounts));
		}
		if let Some(at) = w.resets {
			out.push_str(&tr!("widgets.face.resets_in", time = crate::usage::left(at, now)));
		}
	}
	if let Some(read) = p.held {
		let _ = write!(out, "\nRead {} ago", crate::usage::left(now, read));
		if matches!(source, Source::Here) && failed.is_none() {
			out.push_str("; omp reports no usage for it now");
		}
	}
	if let Some(why) = failed {
		out.push_str(&tr!("widgets.face.last_refresh", why = why));
	}
	out
}

/// Plugin `plugin`'s widget `widget`, as its `render` gives it for the
/// focused pane.
fn plugin_widget(cx: &Cx<'_>, placed: &Placed, plugin: &str, widget: &str) -> Face {
	let Some(decl) = cx
		.decls
		.iter()
		.find(|d| d.plugin == plugin && d.id == widget)
	else {
		return Face::Blank(placed.id.clone());
	};
	let Some(view) = crate::plugins::widget(cx.app, plugin, widget, cx.pane.as_ref()) else {
		return Face::Blank(decl.name.clone());
	};
	let meter = Meter {
		// A render-time icon names Tern's icons only; the declared one may be the
		// package's.
		icon: view.icon.map_or_else(
			|| decl.icon.clone().map(Glyph::Named),
			|name| tern_surface::icons::named(&name).map(Glyph::Icon),
		),
		value: view.value,
		series: view.series,
		text: view.text,
		title: view.title.unwrap_or_else(|| decl.name.clone()),
		tone: view.tone,
		click: view.command.map(Act::Command),
		plugin: Some(plugin.to_owned()),
		..Meter::default()
	};
	let offered: Vec<_> = decl.styles.iter().map(|s| s.def()).collect();
	let style = super::skins::generic_style(placed.style_in(&offered).word);
	Face::Meter(meter, style)
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;
	use crate::usage::Window;

	fn window(label: &str, used: f32, resets: Option<Timestamp>) -> Window {
		Window {
			label: label.to_owned(),
			duration: Some(Duration::from_hours(5)),
			meter: None,
			model: None,
			used,
			resets,
			accounts: 1,
		}
	}

	#[test]
	fn usage_says_each_window_by_its_reset_else_its_name() {
		let now = Timestamp::UNIX_EPOCH;
		let soon = now.checked_add(jiff::SignedDuration::from_mins(28)).ok();
		let mut p = Provider {
			id:       String::from("anthropic"),
			name:     String::from("Claude"),
			windows:  vec![window("5h", 0.0, None), window("7d", 0.334, soon)],
			accounts: Vec::new(),
			quiet:    Vec::new(),
			held:     None,
		};
		assert_eq!(usage_text(&p, now), "0% 5h · 33% 28m");
		// A meter beside them by name, its reset only when its own.
		let fable =
			|resets| Window { meter: Some(String::from("fable")), ..window("7d", 0.69, resets) };
		p.windows.push(fable(soon));
		assert_eq!(usage_text(&p, now), "0% 5h · 33% 28m · Fab 69%");
		p.windows[2] = fable(None);
		assert_eq!(usage_text(&p, now), "0% 5h · 33% 28m · Fab 69%");
		let later = now.checked_add(jiff::SignedDuration::from_hours(26)).ok();
		p.windows[2] = fable(later);
		assert_eq!(usage_text(&p, now), "0% 5h · 33% 28m · Fab 69% 1d2h");
	}

	#[test]
	fn a_held_reading_tells_its_age() {
		let read = Timestamp::UNIX_EPOCH;
		let now = read
			.checked_add(jiff::SignedDuration::from_mins(95))
			.expect("a time");
		let p = Provider {
			id:       String::from("anthropic"),
			name:     String::from("Claude"),
			windows:  vec![window("7d", 0.47, None)],
			accounts: Vec::new(),
			quiet:    Vec::new(),
			held:     Some(read),
		};
		let title = usage_title(&p, now, None, Source::Here);
		assert!(title.ends_with("\nRead 1h35m ago; omp reports no usage for it now"), "{title}");
	}

	#[test]
	fn gauges_warn_then_alarm_at_their_thresholds() {
		let cpu = levels(Builtin::Cpu);
		assert_eq!(level(0.79, cpu), None);
		assert_eq!(level(0.8, cpu), Some("warn"));
		assert_eq!(level(0.95, cpu), Some("bad"));
		assert_eq!(share(1, 0), 0.0, "an unknown total is empty, not NaN");
	}
}
