//! Drawing one widget ([`Face`]) into its `.wg` element, in place: a widget
//! whose face changed updates the parts it has (a count rolls, the last
//! command morphs), and remounts them only when it turns into another kind
//! of face or style.
//!
//! DOM: `.wg[data-widget][data-style]` holding, by face:
//! - a meter: `span.wg-ico` (its icon), the style's gauge (`.wg-bar >
//!   .wg-fill`, `svg.wg-ring`, `svg.wg-graph`) and `span.wg-v` (its text);
//!   `data-level` (`warn`, `bad`) as it fills, `data-tone` and `data-plugin`
//!   for a plugin's;
//! - the directory: `span.wg-v`;
//! - the branch: `span.tn-git` ([`super::super::place::GitPart`]);
//! - the last command: `span.wg-run > [.sdot, span.wg-say]`;
//! - plugin segments: `span.wg-seg[data-plugin][data-tone]`, `.on` and
//!   `role=button` where a click runs a command;
//! - a skin's own drawing ([`Tree`], `super::skins`): its elements, updated in
//!   place ([`super::tree`]);
//! - a blank (nothing to show yet, or a widget this build doesn't know):
//!   `span.wg-v` with what the editor calls it.

use stencil_i18n::tr;
use stencil_icons::{AnyIcon, IconHandle};
use stencil_kit::{DotState, StatusDot};
use stencil_math::{DSize, DVec2};
use stencil_ui::{
	Atom, Document, NodeId, RetainedComponent,
	css::{Length, Property, Value as CssValue},
	ui,
};
use tern_icons::Icon;

use super::{super::place::GitPart, pane::Run, tree::El};
use crate::{
	gitinfo::Summary,
	plugins::Segment,
	widgets::{Placed, Style},
};

/// Samples a graph spans: its newest on the right edge.
pub const SPAN: usize = 40;
/// A graph's box (px): what its viewBox spans.
const GRAPH: DSize = DSize::new(36.0, 12.0);

/// An icon a widget draws: Tern's own, or one named by a plugin or a
/// provider (`tern_surface::icons::resolve`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Glyph {
	/// Tern's icon.
	Icon(Icon),
	/// An icon by name (`provider:anthropic`, `timer`).
	Named(String),
}

impl Glyph {
	/// The icon it names, if any.
	pub(super) fn icon(&self) -> Option<AnyIcon> {
		match self {
			Self::Icon(icon) => Some(icon.any()),
			Self::Named(name) => tern_surface::icons::resolve(name),
		}
	}
}

/// Usage provider `id`'s logo, else (an agent of the user's own) the mark
/// agents without one have.
pub(super) fn logo(id: &str) -> Icon {
	tern_surface::icons::named(&format!("provider:{id}")).unwrap_or(Icon::Sparkle)
}

/// What a click on a meter (or a button of its card) does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
	/// Runs an action by name (a plugin widget's `command`).
	Command(String),
	/// Focuses agent pane `.0` (the Agents widget).
	Focus(u64),
	/// Fetches provider usage afresh (the usage cards' refresh button).
	Refresh,
}

/// A value with its text: what the meters, the clock and plugins' widgets
/// show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meter {
	/// Its icon.
	pub icon:   Option<Glyph>,
	/// How full (0–1), for a bar or a ring.
	pub value:  Option<f32>,
	/// Its recent values (0–1, oldest first, at most [`SPAN`]), for a graph.
	pub series: Vec<f32>,
	/// Its text.
	pub text:   String,
	/// Its tooltip.
	pub title:  String,
	/// `data-tone` (`accent`, `muted`, `ok`, `warn`, `bad`/`error`).
	pub tone:   Option<String>,
	/// `data-level`: `warn` or `bad` as the value fills (the gauge's color).
	pub level:  Option<&'static str>,
	/// What a click on it does.
	pub click:  Option<Act>,
	/// The plugin it comes from (`data-plugin`).
	pub plugin: Option<String>,
}

/// What a widget shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Face {
	/// Nothing yet, or a widget this build doesn't know: hidden outside
	/// the editor, which shows `.0` (its name) to remove it by.
	Blank(String),
	/// A flexible gap.
	Spacer,
	/// The directory: text and tooltip.
	Cwd(super::pane::Line),
	/// The branch.
	Git(Option<Summary>),
	/// The last command.
	Run(Run),
	/// Plugins' status segments.
	Segments(Vec<Segment>),
	/// A value, drawn in a style.
	Meter(Meter, Style),
	/// A skin's own drawing.
	Tree(Tree),
}

/// What a widget's skin draws (`super::skins`): its elements, and what the
/// widget element itself carries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
	/// Its elements ([`super::tree`]).
	pub els:   Vec<El>,
	/// Its tooltip.
	pub title: String,
	/// `data-level`: `warn` or `bad` as what it measures fills.
	pub level: Option<&'static str>,
	/// `data-tone` (`accent`, `muted`, `ok`, `warn`, `bad`).
	pub tone:  Option<String>,
	/// What a click on it does (else a click shows its card).
	pub click: Option<Act>,
}

impl Face {
	/// Whether it draws nothing outside the editor.
	pub const fn blank(&self) -> bool {
		matches!(self, Self::Blank(_))
	}

	/// What a click on it does, if anything of its own.
	pub const fn click(&self) -> Option<&Act> {
		match self {
			Self::Meter(m, _) => m.click.as_ref(),
			Self::Tree(t) => t.click.as_ref(),
			_ => None,
		}
	}

	/// Whether it has nothing to show now (no command run yet, no
	/// checkout, a plugin's empty text): the editor names it instead, so it
	/// can still be moved or removed.
	pub const fn empty(&self) -> bool {
		match self {
			Self::Cwd(line) => line.text.is_empty(),
			Self::Git(summary) => summary.is_none(),
			Self::Run(run) => run.line.text.is_empty() && !run.live,
			Self::Meter(m, _) => {
				m.text.is_empty() && m.value.is_none() && m.series.is_empty() && m.icon.is_none()
			},
			Self::Tree(t) => t.els.is_empty(),
			Self::Blank(_) | Self::Spacer | Self::Segments(_) => false,
		}
	}
}

/// Blank and branch tooltips are translated by the renderer, not the skin.
struct FaceLocale(u64);

/// The displayed face is also the command/drag payload and, for custom
/// skins, the renderer input used to update an existing SVG/HTML tree.
impl RetainedComponent for Face {
	type Action = ();
	type Props<'a> = (&'a Placed, Option<Face>);
	type State = Option<Face>;

	fn mount(
		doc: &mut Document,
		parent: NodeId,
		(placed, face): Self::Props<'_>,
	) -> (NodeId, Self::State) {
		let root = doc.create(stencil_ui::Tag::Div);
		doc.append(parent, root);
		ui!(patch doc, root => <div class="wg" data-widget={placed.id.as_str()} data-style={super::style_of(placed)}/>);
		super::attach_skin(doc, root, placed);
		if let Some(face) = &face {
			paint(doc, root, None, face);
		}
		(root, face)
	}

	fn patch(
		doc: &mut Document,
		root: NodeId,
		state: &mut Self::State,
		(placed, face): Self::Props<'_>,
	) {
		doc.patch_attr(root, "data-style", super::style_of(placed));
		let Some(face) = face else { return };
		if state.as_ref() == Some(&face)
			&& (!matches!(face, Face::Blank(_) | Face::Git(_))
				|| doc
					.state::<FaceLocale>(root)
					.is_some_and(|l| l.0 == stencil_i18n::revision()))
		{
			return;
		}
		paint(doc, root, state.as_ref(), &face);
		*state = Some(face);
	}
}

fn paint(doc: &mut Document, root: NodeId, previous: Option<&Face>, face: &Face) {
	if matches!(face, Face::Blank(_) | Face::Git(_)) {
		doc.set_state(root, FaceLocale(stencil_i18n::revision()));
	}
	if let Some(Face::Tree(old)) = previous
		&& !matches!(face, Face::Tree(_))
	{
		super::tree::sync(doc, root, Some(&old.els), &[]);
	}
	let first_run = !matches!(previous, Some(Face::Run(_)));
	let (mut fill, mut arc, mut paths) = (None::<NodeId>, None::<NodeId>, None::<NodeId>);
	ui!(patch doc, root =>
		<div class:blank={face.blank()}>
			if let Face::Blank(name) = face { <span class="wg-v">{name.as_str()}</span> }
			if let Face::Cwd(line) = face { <span class="wg-v">{line.text.as_str()}</span> }
			if let Face::Git(summary) = face { <Branch props={summary.as_ref()}/> }
			if let Face::Run(r) = face {
				<span class="wg-run" class:snap={r.snap || first_run} class:idle={!r.live}
					class:ok={r.tone == Some("ok")} class:bad={r.tone == Some("bad")}>
					<StatusDot props={StatusDot::new(if r.live { DotState::Live } else { DotState::Idle }).title(&tr!("widgets.cards_run.running"))}
						aria-hidden={if r.live { "false" } else { "true" }}/>
					<span class="wg-say">{r.line.text.as_str()}</span>
				</span>
			}
			if let Face::Meter(m, style) = face {
				<span class="wg-ico" class:none={m.icon.is_none()} aria-hidden="true">
					if let Some(icon) = m.icon.as_ref().and_then(Glyph::icon) { <FittedIcon props={icon}/> }
				</span>
				if *style == Style::Bar {
					<span class="wg-bar" aria-hidden="true"><span ref={&mut fill} class="wg-fill"/></span>
				}
				if *style == Style::Ring {
					<svg class="wg-ring" viewBox="0 0 16 16" aria-hidden="true">
						<circle class="wg-track" cx="8" cy="8" r="6"/>
						<circle ref={&mut arc} class="wg-arc" cx="8" cy="8" r="6" pathLength="1" transform="rotate(-90 8 8)"/>
					</svg>
				}
				if *style == Style::Graph {
					<svg ref={&mut paths} class="wg-graph" viewBox="0 0 36 12" aria-hidden="true"/>
				}
				<span class="wg-v" class:none={m.text.is_empty()}>{m.text.as_str()}</span>
			}
		</div>
	);
	if let Face::Segments(segments) = face {
		segments_into(doc, root, segments);
	} else if matches!(previous, Some(Face::Segments(_))) {
		segments_into(doc, root, &[]);
	}
	match face {
		Face::Meter(m, _) => {
			let v = m.value.unwrap_or(0.0).clamp(0.0, 1.0);
			if let Some(fill) = fill {
				doc.style(fill).var("--v", v);
			}
			if let Some(arc) = arc {
				let dash = CssValue::Dashes([Length::Px(v), Length::Px(1.0)].into());
				doc.style(arc).set(Property::StrokeDasharray, dash);
				doc.toggle_class(arc, "empty", v <= 0.0);
			}
			if let Some(svg) = paths
				&& !matches!(previous, Some(Face::Meter(old, Style::Graph)) if old.series == m.series)
			{
				let (line, area) = graph(&m.series);
				ui!(patch doc, svg =>
					<svg>
						<path class="wg-area" d={area} fill="currentColor" fill-opacity="0.16" stroke="none"/>
						<path class="wg-line" d={line} fill="none" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/>
					</svg>
				);
			}
			root_into(
				doc,
				root,
				&m.title,
				m.level,
				m.tone.as_deref(),
				m.plugin.as_deref(),
				m.click.is_some(),
			);
		},
		Face::Tree(tree) => {
			let old = match previous {
				Some(Face::Tree(old)) => Some(old.els.as_slice()),
				_ => None,
			};
			if old != Some(tree.els.as_slice()) {
				super::tree::sync(doc, root, old, &tree.els);
			}
			root_into(
				doc,
				root,
				&tree.title,
				tree.level,
				tree.tone.as_deref(),
				None,
				tree.click.is_some(),
			);
		},
		_ => {
			if matches!(previous, Some(Face::Meter(..) | Face::Tree(_))) {
				root_into(doc, root, "", None, None, None, false);
			}
			match face {
				Face::Blank(name) => doc.set_attr(
					root,
					"title",
					tr!("widgets.draw.not_available", name = stencil_i18n::Arg::display(&name)),
				),
				Face::Cwd(line) => doc.patch_attr(root, "title", &line.title),
				Face::Run(r) => doc.patch_attr(root, "title", &r.line.title),
				_ => doc.remove_attr(root, "title"),
			}
		},
	}
}

/// The same live branch renderer that the pane header uses.
struct Branch;

impl RetainedComponent for Branch {
	type Action = ();
	type Props<'a> = Option<&'a Summary>;
	type State = GitPart;

	fn mount(doc: &mut Document, parent: NodeId, summary: Self::Props<'_>) -> (NodeId, GitPart) {
		let root = ui!(retain doc, parent => <span class="tn-git"/>);
		let part = GitPart::mount(doc, root);
		part.sync(doc, summary);
		(root, part)
	}

	fn patch(doc: &mut Document, _: NodeId, part: &mut GitPart, summary: Self::Props<'_>) {
		part.sync(doc, summary);
	}
}

/// Sets what widget element `root` itself carries: its tooltip `title`,
/// `data-level`, `data-tone`, `data-plugin`, and whether a click acts on it
/// (`on`).
fn root_into(
	doc: &mut Document,
	root: NodeId,
	title: &str,
	level: Option<&'static str>,
	tone: Option<&str>,
	plugin: Option<&str>,
	on: bool,
) {
	doc.patch_attr(root, "title", title);
	for (name, value) in [("data-level", level), ("data-tone", tone), ("data-plugin", plugin)] {
		doc.patch_attr(root, name, value);
	}
	// A widget a click acts on is a button (outside the editor, which
	// takes its clicks: `super::slot_click`), as is one a click shows the
	// card of (`.carded`).
	doc.toggle_class(root, "on", on);
	if on {
		doc.set_attr(root, "role", "button");
	} else if !super::editing_root(doc, root) && !doc.has_class(root, "carded") {
		doc.remove_attr(root, "role");
	}
}

/// Brand marks have an intrinsic size. The widget sheet sets their display
/// size, even when an existing mark changes to another icon set.
pub(super) struct FittedIcon;

impl RetainedComponent for FittedIcon {
	type Action = ();
	type Props<'a> = AnyIcon;
	type State = ();

	fn mount(doc: &mut Document, parent: NodeId, icon: AnyIcon) -> (NodeId, ()) {
		let root = IconHandle::mount(icon, doc, parent).root;
		doc.style(root)
			.clear(Property::Width)
			.clear(Property::Height);
		(root, ())
	}

	fn patch(doc: &mut Document, root: NodeId, _: &mut (), icon: AnyIcon) {
		let handle = IconHandle { root };
		if handle.current(doc) != Some(icon) {
			handle.show(doc, icon);
			doc.style(root)
				.clear(Property::Width)
				.clear(Property::Height);
		}
	}
}

/// Mounts `glyph`'s icon into `host`, sized by the sheet.
pub fn glyph_into(doc: &mut Document, host: NodeId, glyph: &Glyph) {
	if let Some(icon) = glyph.icon() {
		doc.mount_component::<FittedIcon>(host, icon);
	}
}

/// A graph's line and area paths for `series` (0–1, oldest first), its
/// newest sample on the right edge, [`SPAN`] samples across.
fn graph(series: &[f32]) -> (String, String) {
	let DSize { w, h } = GRAPH;
	let n = series.len().min(SPAN);
	let points: Vec<_> = series[series.len() - n..]
		.iter()
		.enumerate()
		.map(|(i, &share)| {
			let x = stencil_kit::meter::at(SPAN - n + i, SPAN);
			let y = (1.0 + f64::from(share.clamp(0.0, 1.0)) * (h - 2.0)) / h;
			Some(DVec2::new(x, y))
		})
		.collect();
	stencil_kit::meter::paths(&points, w, h, h)
}

#[derive(Clone)]
struct SegmentCmd(String);

/// The bar widget, not a gallery preview, consumes plugin commands.
pub fn attach(doc: &mut Document, host: NodeId) {
	doc.on_action::<SegmentCmd>(host, |doc, act| {
		let cmd = act.0.clone();
		crate::view::defer(doc, move |app| {
			if !super::editing(app) {
				super::act(app, &Act::Command(cmd));
			}
		});
		true
	});
}

/// The same plugin may supply more than one segment; retain each of its
/// spans as other plugins appear and disappear.
pub fn segments_into(doc: &mut Document, host: NodeId, segments: &[Segment]) {
	let rows = segments.iter().enumerate().map(|(i, segment)| {
		let occurrence = segments[..i]
			.iter()
			.filter(|s| s.plugin == segment.plugin)
			.count();
		((Atom::new(&segment.plugin), occurrence), segment)
	});
	ui!(patch doc, host =>
		<div>
			for (key, segment) in rows, key = key {
				<span class="wg-seg" data-plugin={segment.plugin.as_str()} data-tone={segment.tone.as_deref()}
					class:on={segment.command.is_some()} role={segment.command.as_ref().map(|_| "button")}
					title={segment.command.as_deref()}
					on:click={move |doc, ev| {
						// A preview belongs to its gallery button; only the live
						// widget can take that button's click for a command.
						if doc.closest(host, "#widgetbar:not(.editing)").is_none() {
							return;
						}
						if let Some(command) = doc.attr(ev.current, "title").and_then(|v| v.text()) {
							ev.stop();
							doc.emit(host, SegmentCmd(command.into_owned()));
						}
					}}>
					if let Some(icon) = segment.icon.as_deref().and_then(tern_surface::icons::named) {
						<FittedIcon props={icon.any()}/>
					}
					{segment.text.as_str()}
				</span>
			}
		</div>
	);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_graph_keeps_its_newest_samples_at_the_right_edge() {
		let (line, _) = graph(&[0.5]);
		assert!(line.starts_with(&format!("M{:.1} ", GRAPH.w)), "{line}");
		let many: Vec<f32> = (0..SPAN * 2)
			.map(|i| if i < SPAN { 1.0 } else { 0.0 })
			.collect();
		let (line, _) = graph(&many);
		// Only the last SPAN (all 0) show: the line stays on the floor.
		let floor = format!("{:.1}", GRAPH.h - 1.0);
		assert!(
			line
				.split(['M', 'L'])
				.filter(|p| !p.is_empty())
				.all(|p| p.trim_end().ends_with(&floor)),
			"{line}"
		);
	}
}
