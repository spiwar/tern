//! The AI providers' usage limits as omp reports them (`omp usage --json`),
//! for the widget bar's `usage:<provider>` widgets ([`crate::widgets`]) and
//! their cards.
//!
//! omp pools each provider's accounts into `capacity` windows (how many
//! accounts' worth of a window is spent) and lists every account's limits in
//! `reports`. A [`Window`] is one pooled window, its reset taken from the
//! matching limits; a provider omp has no capacity for gets windows averaged
//! from its limits instead. Each [`Account`] keeps its own limit in every
//! window it has one in (a [`Cell`]), so a card can tell which account is
//! spent and when it comes back; accounts omp knows but has no usage for
//! (none reported, credentials it disabled) are [`Quiet`]. `Fetcher` runs
//! omp off the window's thread.

use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

#[cfg(desktop)]
pub use self::fetcher::{Fetcher, report};
use crate::daemon::omp::OmpFailure;

/// Every provider omp reports usage limits for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
	/// The providers with a window, by display name.
	pub providers: Vec<Provider>,
	/// When omp made it (`generatedAt`).
	pub generated: Option<Timestamp>,
	/// The providers omp knows accounts of without a window to tell
	/// (`accountsWithoutUsage`): [`Self::hold`] keeps their last reading.
	pub silent:    Vec<String>,
}

/// How long a reading holds over reports that tell none for its provider.
pub const HOLD: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// How old a reading may get, while nothing newer comes, before it counts
/// as held: a good part of the shortest window (5h) has passed by then.
pub const CURRENT: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);

impl Report {
	/// Provider `id`'s limits, when omp reports any.
	pub fn provider(&self, id: &str) -> Option<&Provider> {
		self.providers.iter().find(|p| p.id == id)
	}

	/// Keeps `last`'s reading of each provider omp went silent on (its
	/// broker out of reach, its cache just cleared) while the reading is
	/// within [`HOLD`] of `now`, marked [`Provider::held`]. A provider whose
	/// accounts are gone is not silent and leaves with them.
	pub fn hold(&mut self, last: &Self, now: Timestamp) {
		let held: Vec<Provider> = self
			.silent
			.iter()
			.filter_map(|id| {
				let old = last.provider(id)?;
				let read = old.held.or(last.generated)?;
				(now.duration_since(read) <= HOLD).then(|| Provider { held: Some(read), ..old.clone() })
			})
			.collect();
		if held.is_empty() {
			return;
		}
		self.providers.extend(held);
		self
			.providers
			.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
	}

	/// Ages the report while no newer one comes: once it is `after` old its
	/// providers are held ([`Provider::held`]), and past [`HOLD`] they leave.
	pub fn lapse(&mut self, now: Timestamp, after: jiff::SignedDuration) {
		let read = self.generated.filter(|at| now.duration_since(*at) >= after);
		for provider in &mut self.providers {
			provider.held = provider.held.or(read);
		}
		self
			.providers
			.retain(|p| p.held.is_none_or(|read| now.duration_since(read) <= HOLD));
	}
}

/// One provider's usage windows and the accounts behind them.
#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
	/// omp's id for it (`anthropic`), as in the widget id `usage:<id>`.
	pub id:       String,
	/// What the widget calls it (`Claude`).
	pub name:     String,
	/// Its windows: omp's capacity order, else shortest first.
	pub windows:  Vec<Window>,
	/// The accounts that report limits, in omp's order.
	pub accounts: Vec<Account>,
	/// The accounts omp knows without usage to tell.
	pub quiet:    Vec<Quiet>,
	/// When these numbers were read, once a later report told none
	/// ([`Report::hold`]) or none came for long ([`Report::lapse`]).
	pub held:     Option<Timestamp>,
}

impl Provider {
	/// Names the host it was read on.
	pub fn at_host(&mut self, host: &str) {
		self.name.push_str(" · ");
		self.name.push_str(host);
	}

	/// The windows a compact widget shows, as indices into `windows`: the
	/// recurring limits, shortest first (a meter after the plain window as
	/// long as it), else all of them. Calendar months have no fixed duration.
	pub fn columns(&self) -> Vec<usize> {
		let mut shown: Vec<usize> = (0..self.windows.len()).collect();
		let period = |i: usize| self.windows[i].period();
		if shown.iter().any(|&i| period(i).is_some()) {
			shown.retain(|&i| period(i).is_some());
			shown.sort_by_key(|&i| (period(i), self.windows[i].meter.is_some()));
		}
		shown
	}

	/// The windows a compact widget shows ([`Self::columns`]).
	pub fn headline(&self) -> Vec<&Window> {
		self
			.columns()
			.into_iter()
			.map(|i| &self.windows[i])
			.collect()
	}

	/// The fullest headline window's share (0 without one).
	pub fn peak(&self) -> f32 {
		self.headline().iter().map(|w| w.used).fold(0.0, f32::max)
	}

	/// What a widget or card calls window `w`: its model's name (`Flash
	/// Lite`; `short`: [`family`], `Lite`); else its meter's name (`Fable`;
	/// `short`: its first three letters, `Fab`, unless another meter begins
	/// with them too) when the provider has windows without that meter, and
	/// its label after it when the meter has several (`Gemini 5h`); else its
	/// label (`5h`).
	pub fn window_name(&self, w: &Window, short: bool) -> String {
		if let Some(model) = &w.model {
			return if short { family(model) } else { model.clone() };
		}
		let Some(meter) = &w.meter else {
			return w.label.clone();
		};
		let meters = || self.windows.iter().map(|o| o.meter.as_ref());
		if meters().all(|other| other == Some(meter)) {
			return w.label.clone();
		}
		let mut name = capitalized(meter);
		if short {
			let head: String = name.chars().take(3).collect();
			let alike = meters()
				.flatten()
				.any(|other| other != meter && capitalized(other).starts_with(&head));
			if !alike {
				name = head;
			}
		}
		if meters().filter(|other| *other == Some(meter)).count() > 1 {
			name.push(' ');
			name.push_str(&w.label);
		}
		name
	}
}

/// What omp's untimed calendar-month window (`Monthly`) is called.
const MONTH: &str = "30d";

/// One usage window of a provider, pooled over its accounts.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
	/// Its compact name: `5h`, `7d`, `30d`, `Epoch`.
	pub label:    String,
	/// How long it runs, when it is timed.
	pub duration: Option<Duration>,
	/// The model- or product-specific meter it counts (`fable`, `chat`,
	/// `gemini-4-neon`), if any.
	pub meter:    Option<String>,
	/// What omp calls the model (`Hydrogen`) when `meter` is a model's id:
	/// the window is that model's own allowance.
	pub model:    Option<String>,
	/// The share spent, 0–1, pooled over the accounts.
	pub used:     f32,
	/// The soonest future reset among the window's limits.
	pub resets:   Option<Timestamp>,
	/// How many accounts it pools.
	pub accounts: u32,
}

impl Window {
	/// How long it recurs: its duration, else 30 days for omp's untimed
	/// calendar month, so a monthly limit heads beside 5h and 7d.
	pub fn period(&self) -> Option<Duration> {
		self
			.duration
			.or_else(|| (self.label == MONTH).then(|| Duration::from_hours(30 * 24)))
	}
}

/// One account of a provider: who it is and its own limits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
	/// Who it is: its email, else its login.
	pub who:     Option<String>,
	/// Its plan: omp's display name as given (`Max 20x`, `omp pass Pro`),
	/// else its plan id in sentence case (`Max`, `Individual pro`).
	pub plan:    Option<String>,
	/// When omp last asked the provider about it.
	pub fetched: Option<Timestamp>,
	/// Its own limit in each of the provider's windows, by index into
	/// [`Provider::windows`]; `None` where it has none.
	pub cells:   Vec<Option<Cell>>,
}

impl Account {
	/// Which of windows `columns` stops it first: an exhausted one, else
	/// the fullest one it has used.
	pub fn binding(&self, columns: &[usize]) -> Option<usize> {
		columns
			.iter()
			.filter_map(|&i| Some((i, self.cells.get(i)?.as_ref()?)))
			.filter(|(_, c)| c.used > 0.0 || c.exhausted)
			.max_by(|(_, a), (_, b)| {
				a.exhausted
					.cmp(&b.exhausted)
					.then(a.used.total_cmp(&b.used))
			})
			.map(|(i, _)| i)
	}

	/// Whether any of windows `columns` is spent for it.
	pub fn exhausted(&self, columns: &[usize]) -> bool {
		columns.iter().any(|&i| {
			self
				.cells
				.get(i)
				.and_then(Option::as_ref)
				.is_some_and(|c| c.exhausted)
		})
	}
}

/// One account's limit in one window.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
	/// The share spent, 0–1 (its fullest limit's, when it has several).
	pub used:      f32,
	/// When it resets, if that is still to come.
	pub resets:    Option<Timestamp>,
	/// Whether it is spent: omp says so (`status: exhausted`), or it is
	/// full.
	pub exhausted: bool,
	/// What it counts, when that is not a percentage (dollars, requests).
	pub amount:    Option<Amount>,
	/// How its spending keeps up with the window, when that can be told.
	pub pace:      Option<Pace>,
}

/// How an account's spending compares with an even spread over its window,
/// when omp last measured it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
	/// Which side of an even spread it is on.
	pub stage: Stage,
	/// When the limit runs out at the rate so far; only for [`Stage::Over`].
	pub empty: Option<Timestamp>,
}

/// Which side of an even spread an account's spending is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
	/// Slower.
	Under,
	/// Within [`Pace::TOLERANCE`] of it.
	On,
	/// Faster.
	Over,
}

impl Pace {
	/// Windows this long follow the calendar, and omp gives many of them a
	/// nominal 30 days: when they began is not known.
	const MONTH_MS: u64 = 28 * 24 * 3_600_000;
	/// The share of a window that must have passed before it has a pace: the
	/// first requests of a new window project wildly.
	const SETTLED: f64 = 0.05;
	/// How far from an even spread still counts as on pace.
	const TOLERANCE: f64 = 0.05;

	/// The pace of a window lasting `duration_ms` until `resets`, its share
	/// `used` spent at `measured`.
	pub fn new(used: f64, duration_ms: u64, resets: Timestamp, measured: Timestamp) -> Option<Self> {
		if used <= 0.0 || duration_ms >= Self::MONTH_MS {
			return None;
		}
		let total = duration_ms as f64;
		let ahead = resets.duration_since(measured).as_millis() as f64;
		let elapsed = total - ahead;
		let expected = elapsed / total;
		if !(Self::SETTLED..1.0).contains(&expected) {
			return None;
		}
		let delta = used - expected;
		let stage = if delta.abs() <= Self::TOLERANCE + 1e-9 {
			Stage::On
		} else if delta > 0.0 {
			Stage::Over
		} else {
			Stage::Under
		};
		let empty = (stage == Stage::Over)
			.then(|| {
				let lasts = (elapsed * (1.0 - used) / used).round();
				measured
					.checked_add(jiff::SignedDuration::from_millis(lasts as i64))
					.ok()
			})
			.flatten();
		Some(Self { stage, empty })
	}
}

/// A limit counted in a unit of its own: `used` of `limit` `unit`s.
#[derive(Clone, Debug, PartialEq)]
pub struct Amount {
	/// How much is spent.
	pub used:  f64,
	/// How much there is.
	pub limit: f64,
	/// What it counts (`usd`, `requests`, `tokens`), when omp knows.
	pub unit:  Option<String>,
}

/// An account omp knows but reports no usage for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quiet {
	/// Who it is (its email), when omp says.
	pub who:      Option<String>,
	/// Whether it signs in with an API key.
	pub key:      bool,
	/// Why omp stopped using its credentials, when it did: it is signed
	/// out until it logs in again.
	pub disabled: Option<String>,
}

/// Why `omp usage --json`'s output does not read as a [`Report`].
#[derive(Debug, thiserror::Error)]
pub enum UsageError {
	/// It is not JSON.
	#[error("{}", stencil_i18n::tr!("cli.usage.error_json", detail = stencil_i18n::Arg::display(_0)))]
	Json(#[from] serde_json::Error),
	/// It is JSON but not an object.
	#[error("{}", stencil_i18n::tr!("cli.usage.error_not_object"))]
	NotObject,
}

/// Reads `omp usage --json`'s output. Entries that don't read (a capacity
/// window without accounts, a limit that isn't an object) are left out one
/// by one, as are providers left without a window.
///
/// # Errors
/// When `json` is not JSON, or not an object.
pub fn parse(json: &[u8]) -> Result<Report, UsageError> {
	read(&serde_json::from_slice(json)?)
}

/// [`parse`], of a document already read as JSON.
///
/// # Errors
/// When `doc` is not an object.
pub fn read(doc: &Value) -> Result<Report, UsageError> {
	let doc = doc.as_object().ok_or(UsageError::NotObject)?;
	let now = doc.get("generatedAt").and_then(timestamp);
	let reports = doc
		.get("reports")
		.and_then(Value::as_array)
		.map_or(&[][..], Vec::as_slice);
	let limits = limits(reports, now);
	let capacity = doc.get("capacity").and_then(Value::as_object);

	let mut ids: Vec<&str> = capacity
		.into_iter()
		.flat_map(|c| c.keys().map(String::as_str))
		.chain(limits.iter().map(|l| l.provider))
		.filter(|id| !id.is_empty())
		.collect();
	ids.sort_unstable();
	ids.dedup();

	let mut providers: Vec<Provider> = ids
		.into_iter()
		.filter_map(|id| {
			let own: Vec<&Limit<'_>> = limits.iter().filter(|l| l.provider == id).collect();
			let windows = match capacity.and_then(|c| c.get(id)).and_then(Value::as_array) {
				Some(entries) => pooled(entries, &own, now),
				None => derived(&own, now),
			};
			if windows.is_empty() {
				return None;
			}
			let mut indices: Vec<usize> = reports
				.iter()
				.enumerate()
				.filter(|(_, r)| r.get("provider").and_then(Value::as_str) == Some(id))
				.map(|(i, _)| i)
				.chain(own.iter().map(|l| l.account))
				.collect();
			indices.sort_unstable();
			indices.dedup();
			let accounts: Vec<Account> = indices
				.into_iter()
				.map(|i| {
					let cells = windows
						.iter()
						.map(|(_, members)| cell(&own, members, i, now))
						.collect();
					account(reports[i].as_object(), cells)
				})
				.collect();
			let quiet = quiet(doc, id, &accounts);
			Some(Provider {
				id: id.to_owned(),
				name: display_name(id),
				windows: windows.into_iter().map(|(w, _)| w).collect(),
				accounts,
				quiet,
				held: None,
			})
		})
		.collect();
	providers.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
	let mut silent: Vec<String> = doc
		.get("accountsWithoutUsage")
		.and_then(Value::as_array)
		.map_or(&[][..], Vec::as_slice)
		.iter()
		.filter_map(|e| e.get("provider").and_then(Value::as_str))
		.filter(|id| !providers.iter().any(|p| p.id == *id))
		.map(str::to_owned)
		.collect();
	silent.sort_unstable();
	silent.dedup();
	Ok(Report { providers, generated: now, silent })
}

/// Time until `at` from `now`, as widgets and cards say it.
///
/// "4d3h", "19d", "2h05m", "2h", "12m", "<1m" (past: "now"). Units are
/// whole and rounded down; from a day on the minutes are dropped, and a
/// second unit that is zero goes too.
pub fn left(at: Timestamp, now: Timestamp) -> String {
	let secs = at.duration_since(now).as_secs();
	if secs <= 0 {
		return String::from("now");
	}
	let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
	if days > 0 && hours > 0 {
		format!("{days}d{hours}h")
	} else if days > 0 {
		format!("{days}d")
	} else if hours > 0 && minutes > 0 {
		format!("{hours}h{minutes:02}m")
	} else if hours > 0 {
		format!("{hours}h")
	} else if minutes > 0 {
		format!("{minutes}m")
	} else {
		String::from("<1m")
	}
}

/// What the widget calls provider `id`: a known product name, else the id
/// title-cased on `-` (`acme-cloud`: `Acme Cloud`).
fn display_name(id: &str) -> String {
	let known = match id {
		"anthropic" => "Claude",
		"openai-codex" => "Codex",
		"github-copilot" => "Copilot",
		"google-antigravity" => "Antigravity",
		"google-ai-ultra" => "Google AI Ultra",
		"xai-oauth" => "Grok",
		"zai" => "Z.ai",
		"cursor" => "Cursor",
		"devin" => "Devin",
		"ollama-cloud" => "Ollama Cloud",
		_ => {
			return id
				.split('-')
				.filter(|word| !word.is_empty())
				.map(capitalized)
				.collect::<Vec<_>>()
				.join(" ");
		},
	};
	String::from(known)
}

/// `word` with its first letter upper-cased (`fable`: `Fable`).
fn capitalized(word: &str) -> String {
	let mut chars = word.chars();
	chars
		.next()
		.map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

/// A model's short name: the last word of its name `model`, split at
/// spaces and hyphens, cut to three letters past four (`Neon`: `Neon`,
/// `Flash Lite`: `Lite`, `Hydrogen`: `Hyd`).
fn family(model: &str) -> String {
	let last = model
		.rsplit_once([' ', '-'])
		.map_or(model, |(_, last)| last);
	let word = capitalized(last);
	if word.chars().count() > 4 {
		word.chars().take(3).collect()
	} else {
		word
	}
}

/// A plan as omp names it, in sentence case (`individual_pro`:
/// `Individual pro`).
fn plan(name: &str) -> String {
	capitalized(&name.replace(['_', '-'], " "))
}

/// One account's limit from `reports`, as much of it as windows use.
struct Limit<'a> {
	provider: &'a str,
	/// The index of its report in `reports`: the account it is of.
	account:  usize,
	/// `scope.tier`: the meter it counts, if any.
	tier:     Option<&'a str>,
	/// `scope.modelId`: the model it is scoped to, if any.
	model:    Option<&'a str>,
	/// `label`: what omp calls it (`Neon`).
	name:     Option<&'a str>,
	/// `window.id`, else `scope.windowId`.
	id:       Option<&'a str>,
	/// `window.label`.
	label:    Option<&'a str>,
	/// `window.durationMs`.
	duration: Option<u64>,
	resets:   Option<Timestamp>,
	/// The share spent: `amount.usedFraction`, else `used / limit`.
	used:     Option<f32>,
	/// How the spending keeps up with the window.
	pace:     Option<Pace>,
	/// `status` (`ok`, `warning`, `exhausted`).
	status:   Option<&'a str>,
	/// `amount`, when it counts something other than percent.
	amount:   Option<Amount>,
}

impl Limit<'_> {
	/// Whether the limit counts capacity window `word` lasting `duration`:
	/// the same duration when both have one, else the same name.
	fn counts(&self, duration: Option<u64>, word: &str) -> bool {
		match (duration, self.duration) {
			(Some(a), Some(b)) => a == b,
			_ => [self.label, self.id]
				.into_iter()
				.flatten()
				.any(|name| name.eq_ignore_ascii_case(word)),
		}
	}

	/// Whether the limit counts capacity meter `meter` (`None`: the plain
	/// window): its tier names it, else the model it is scoped to does.
	fn meters(&self, meter: Option<&str>) -> bool {
		self.tier == meter || (meter.is_some() && self.model == meter)
	}
}

/// Every account's limits from `reports`.
fn limits(reports: &[Value], now: Option<Timestamp>) -> Vec<Limit<'_>> {
	reports
		.iter()
		.enumerate()
		.filter_map(|(i, report)| Some((i, report.as_object()?)))
		.flat_map(|(account, report)| {
			let provider = report.get("provider").and_then(Value::as_str);
			let limits = report.get("limits").and_then(Value::as_array);
			let measured = report.get("fetchedAt").and_then(timestamp).or(now);
			limits
				.into_iter()
				.flatten()
				.filter_map(move |limit| self::limit(account, provider, limit.as_object()?, measured))
		})
		.collect()
}

/// `limit` of account `account`'s report of `provider`; `None` when it
/// names no provider.
fn limit<'a>(
	account: usize,
	provider: Option<&'a str>,
	limit: &'a Map<String, Value>,
	measured: Option<Timestamp>,
) -> Option<Limit<'a>> {
	let scope = limit.get("scope").and_then(Value::as_object);
	let field = |object: Option<&'a Map<String, Value>>, key: &str| {
		object.and_then(|o| o.get(key)).and_then(Value::as_str)
	};
	let window = limit.get("window").and_then(Value::as_object);
	let duration = window.and_then(|w| w.get("durationMs")).and_then(millis);
	let resets = window.and_then(|w| w.get("resetsAt")).and_then(timestamp);
	let amount = limit.get("amount").and_then(Value::as_object);
	let number = |key: &str| amount.and_then(|a| a.get(key)).and_then(Value::as_f64);
	let cap = number("limit").filter(|cap| cap.is_finite() && *cap > 0.0);
	let used = number("usedFraction").or_else(|| Some(number("used")? / cap?));
	let unit = field(amount, "unit").filter(|u| !u.is_empty());
	let counted = match (unit, cap, number("used").filter(|u| u.is_finite())) {
		(Some("percent"), ..) | (_, None, _) | (_, _, None) => None,
		(unit, Some(limit), Some(used)) => {
			Some(Amount { used, limit, unit: unit.filter(|u| *u != "unknown").map(str::to_owned) })
		},
	};
	Some(Limit {
		provider: provider.or_else(|| field(scope, "provider"))?,
		account,
		tier: field(scope, "tier").filter(|t| !t.is_empty()),
		model: field(scope, "modelId").filter(|m| !m.is_empty()),
		name: field(Some(limit), "label"),
		id: field(window, "id").or_else(|| field(scope, "windowId")),
		label: field(window, "label"),
		duration,
		resets,
		// A step that gives back part of the limit (`resetLabel`: `regen`,
		// `tick`) is no reset to spread it until.
		pace: used
			.filter(|_| field(window, "resetLabel").is_none_or(|label| label == "resets"))
			.and_then(|used| Pace::new(used, duration?, resets?, measured?)),
		used: used.filter(|u| u.is_finite()).map(|u| u as f32),
		status: field(Some(limit), "status"),
		amount: counted,
	})
}

/// Account `account`'s cell in a window whose limits are `members`
/// (indices into the provider's limits `own`): its fullest limit there.
fn cell(
	own: &[&Limit<'_>],
	members: &[usize],
	account: usize,
	now: Option<Timestamp>,
) -> Option<Cell> {
	members
		.iter()
		.map(|&i| own[i])
		.filter(|l| l.account == account)
		.filter_map(|l| Some((l, l.used?)))
		.max_by(|(_, a), (_, b)| a.total_cmp(b))
		.map(|(l, used)| {
			let exhausted = l.status == Some("exhausted") || used >= 1.0;
			Cell {
				used: share(f64::from(used)),
				resets: l.resets.filter(|at| now.is_none_or(|now| *at > now)),
				exhausted,
				amount: l.amount.clone(),
				pace: l.pace.filter(|_| !exhausted),
			}
		})
}

/// The account of report `report`, its `cells` read.
fn account(report: Option<&Map<String, Value>>, cells: Vec<Option<Cell>>) -> Account {
	let meta = report
		.and_then(|r| r.get("metadata"))
		.and_then(Value::as_object);
	let text = |key: &str| {
		meta
			.and_then(|m| m.get(key))
			.and_then(Value::as_str)
			.map(str::trim)
			.filter(|s| !s.is_empty())
	};
	Account {
		who: ["email", "login", "username"]
			.into_iter()
			.find_map(text)
			.map(str::to_owned),
		plan: text("subscriptionPlan")
			.map(str::to_owned)
			.or_else(|| text("planType").or_else(|| text("plan")).map(plan)),
		fetched: report.and_then(|r| r.get("fetchedAt")).and_then(timestamp),
		cells,
	}
}

/// Provider `id`'s accounts omp knows without usage: `accountsWithoutUsage`,
/// then `disabledCredentials` (one entry per email), leaving out those
/// that report usage among `accounts` all the same.
fn quiet(doc: &Map<String, Value>, id: &str, accounts: &[Account]) -> Vec<Quiet> {
	let entries = |key: &str| {
		doc.get(key)
			.and_then(Value::as_array)
			.map_or(&[][..], Vec::as_slice)
			.iter()
			.filter_map(Value::as_object)
			.filter(|e| e.get("provider").and_then(Value::as_str) == Some(id))
			.collect::<Vec<_>>()
	};
	let text = |e: &Map<String, Value>, key: &str| {
		e.get(key)
			.and_then(Value::as_str)
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.map(str::to_owned)
	};
	let mut out: Vec<Quiet> = Vec::new();
	for e in entries("accountsWithoutUsage") {
		let who = text(e, "email");
		let key = text(e, "type").as_deref() == Some("api_key");
		out.push(Quiet { who, key, disabled: None });
	}
	for e in entries("disabledCredentials") {
		let who = text(e, "email");
		let why = text(e, "cause").unwrap_or_else(|| {
			stencil_i18n::tr!("cli.usage.omp_disabled_its_credentials").into_owned()
		});
		if let Some(known) = out.iter_mut().find(|q| q.who.is_some() && q.who == who) {
			known.disabled = Some(why);
		} else {
			let key = text(e, "type").as_deref() == Some("api_key");
			out.push(Quiet { who, key, disabled: Some(why) });
		}
	}
	out.retain(|q| q.who.is_none() || !accounts.iter().any(|a| a.who == q.who));
	out
}

/// The windows of a provider's `capacity` entries, their resets from its
/// limits `own`, each with the limits it counts (indices into `own`).
fn pooled(
	entries: &[Value],
	own: &[&Limit<'_>],
	now: Option<Timestamp>,
) -> Vec<(Window, Vec<usize>)> {
	entries
		.iter()
		.filter_map(Value::as_object)
		.filter_map(|entry| {
			let word = entry
				.get("window")
				.and_then(Value::as_str)
				.filter(|w| !w.is_empty())?;
			let accounts = entry
				.get("accounts")
				.and_then(Value::as_u64)
				.filter(|n| *n > 0)?;
			let spent = entry
				.get("usedAccounts")
				.and_then(Value::as_f64)
				.filter(|n| n.is_finite())?;
			let duration = entry.get("durationMs").and_then(millis);
			let meter = entry
				.get("meter")
				.and_then(Value::as_str)
				.filter(|m| !m.is_empty());
			let counted: Vec<usize> = (0..own.len())
				.filter(|&i| own[i].counts(duration, word))
				.collect();
			let metered = counted.iter().any(|&i| own[i].meters(meter));
			let members: Vec<usize> = counted
				.into_iter()
				.filter(|&i| !metered || own[i].meters(meter))
				.collect();
			// A model's id as the meter: the window is that model's allowance.
			let model = meter
				.and_then(|m| {
					members
						.iter()
						.map(|&i| own[i])
						.find(|l| l.tier.is_none() && l.model == Some(m))
				})
				.and_then(|l| l.name.or(l.model))
				.map(str::to_owned);
			let resets = soonest(members.iter().map(|&i| own[i]), now);
			let window = Window {
				label: compact(duration, word),
				duration: duration.map(Duration::from_millis),
				meter: meter.map(str::to_owned),
				model,
				used: share(spent / accounts as f64),
				resets,
				accounts: u32::try_from(accounts).unwrap_or(u32::MAX),
			};
			Some((window, members))
		})
		.collect()
}

/// A provider's windows from its limits `own` alone: those without a tier,
/// grouped by window (its duration, else its id), shortest first and the
/// untimed after, each with its limits (indices into `own`).
fn derived(own: &[&Limit<'_>], now: Option<Timestamp>) -> Vec<(Window, Vec<usize>)> {
	/// What sets a limit's window apart: its duration, else its id.
	#[derive(PartialEq)]
	enum Key<'a> {
		Timed(u64),
		Named(&'a str),
	}
	let mut groups: Vec<(Key<'_>, &str, Vec<usize>)> = Vec::new();
	for (i, limit) in own.iter().enumerate() {
		let key = match (limit.duration, limit.id) {
			(Some(ms), _) => Key::Timed(ms),
			(None, Some(id)) => Key::Named(id),
			(None, None) => continue,
		};
		if limit.tier.is_some() || limit.used.is_none() {
			continue;
		}
		match groups.iter_mut().find(|(k, ..)| *k == key) {
			Some((.., members)) => members.push(i),
			None => groups.push((key, limit.label.or(limit.id).unwrap_or_default(), vec![i])),
		}
	}
	groups.sort_by_key(|(key, ..)| match key {
		Key::Timed(ms) => (false, *ms),
		Key::Named(_) => (true, 0),
	});
	groups
		.into_iter()
		.map(|(key, name, members)| {
			let duration = match key {
				Key::Timed(ms) => Some(ms),
				Key::Named(_) => None,
			};
			let total: f64 = members
				.iter()
				.filter_map(|&i| own[i].used)
				.map(f64::from)
				.sum();
			let window = Window {
				label:    compact(duration, name),
				duration: duration.map(Duration::from_millis),
				meter:    None,
				model:    None,
				used:     share(total / members.len() as f64),
				resets:   soonest(members.iter().map(|&i| own[i]), now),
				accounts: u32::try_from(members.len()).unwrap_or(u32::MAX),
			};
			(window, members)
		})
		.collect()
}

/// The soonest reset of `limits` after `now`.
fn soonest<'a, 'b: 'a>(
	limits: impl Iterator<Item = &'a Limit<'b>>,
	now: Option<Timestamp>,
) -> Option<Timestamp> {
	limits
		.filter_map(|l| l.resets)
		.filter(|at| now.is_none_or(|now| *at > now))
		.min()
}

/// A window's compact name: its whole days or hours (`7d`, `5h`), `30d`
/// for omp's untimed calendar month (`Monthly`), else `word` as omp gives
/// it.
fn compact(duration_ms: Option<u64>, word: &str) -> String {
	const HOUR: u64 = 3_600_000;
	const DAY: u64 = 24 * HOUR;
	match duration_ms {
		Some(ms) if ms % DAY == 0 => format!("{}d", ms / DAY),
		Some(ms) if ms % HOUR == 0 => format!("{}h", ms / HOUR),
		None if word.eq_ignore_ascii_case("monthly") => MONTH.to_owned(),
		_ => word.to_owned(),
	}
}

/// `share` as a 0–1 fraction.
const fn share(share: f64) -> f32 {
	if share.is_finite() {
		share.clamp(0.0, 1.0) as f32
	} else {
		0.0
	}
}

/// A positive whole number of milliseconds.
fn millis(value: &Value) -> Option<u64> {
	value.as_u64().filter(|ms| *ms > 0)
}

/// A time omp gives as Unix milliseconds (or, leniently, an RFC 3339
/// string).
fn timestamp(value: &Value) -> Option<Timestamp> {
	match value {
		Value::Number(n) => {
			let ms = n.as_i64().or_else(|| {
				n.as_f64()
					.filter(|f| f.is_finite() && f.abs() < 9.0e15)
					.map(|f| f as i64)
			})?;
			Timestamp::from_millisecond(ms).ok()
		},
		Value::String(s) => s.parse().ok(),
		_ => None,
	}
}

/// The usage `widgets fixture` lays out, as omp would report it at `now`.
///
/// Made up and read by [`parse`]: six Claude accounts pooled over 5h, 7d
/// and the 7-day Fable meter (two of them spent on Fable, one on its week),
/// a seventh with only extra usage and one signed out; three Codex accounts
/// on its chat meter and one without usage; Copilot's and Grok's single
/// accounts; Stencil's omp pass account on its 5h and 7d windows; two
/// Google AI Ultra accounts metered per model (Neon spent on both, Carbon
/// on one).
pub fn fixture(now: Timestamp) -> Report {
	const HOUR: i64 = 3_600_000;
	const DAY: i64 = 24 * HOUR;
	let base = now.as_millisecond();
	let at = |minutes: i64| base + minutes * 60_000;
	// A percent limit: `window` lasting `ms`, `used`, resetting in `resets`
	// minutes (`None`: no reset known).
	let limit = |provider: &str,
	             window: &str,
	             ms: i64,
	             tier: Option<&str>,
	             used: f64,
	             resets: Option<i64>| {
		let mut scope = json!({"provider": provider, "windowId": window});
		if let Some(tier) = tier {
			scope["tier"] = json!(tier);
		}
		let mut span = json!({"id": window, "label": window, "durationMs": ms});
		if let Some(minutes) = resets {
			span["resetsAt"] = json!(at(minutes));
		}
		let status = if used >= 1.0 {
			"exhausted"
		} else if used >= 0.9 {
			"warning"
		} else {
			"ok"
		};
		json!({
			"scope": scope,
			"window": span,
			"amount": {"usedFraction": used, "unit": "percent"},
			"status": status,
		})
	};
	let report = |provider: &str, email: Option<&str>, plan: &str, limits: Vec<Value>| {
		json!({
			"provider": provider,
			"fetchedAt": at(-2),
			"metadata": {"email": email, "planType": plan},
			"limits": limits,
		})
	};
	// A Claude account: its 5h (if any), 7d and Fable shares and resets.
	let claude = |email: &str,
	              plan: &str,
	              five: Option<(f64, Option<i64>)>,
	              week: (f64, i64),
	              fable: (f64, i64)| {
		let mut limits: Vec<Value> = five
			.map(|(used, resets)| limit("anthropic", "5h", 5 * HOUR, None, used, resets))
			.into_iter()
			.collect();
		limits.push(limit("anthropic", "7d", 7 * DAY, None, week.0, Some(week.1)));
		limits.push(limit("anthropic", "7d", 7 * DAY, Some("fable"), fable.0, Some(fable.1)));
		report("anthropic", Some(email), plan, limits)
	};
	let codex = |email: &str, plan: &str, used: f64, resets: i64| {
		let week = limit("openai-codex", "7d", 7 * DAY, None, used, Some(resets));
		report("openai-codex", Some(email), plan, vec![week])
	};
	// A Google AI Ultra account: its share of each model's untimed allowance
	// (Flash-Lite, Carbon, Hydrogen, Neon), all reset in `resets` minutes.
	let ultra = |email: &str, used: [f64; 4], resets: i64| {
		let models = [
			("gemini-3.5-flash-lite", "Flash Lite"),
			("gemini-4-carbon", "Carbon"),
			("gemini-4-hydrogen", "Hydrogen"),
			("gemini-4-neon", "Neon"),
		];
		let limits = models
			.into_iter()
			.zip(used)
			.map(|((id, name), used)| {
				json!({
					"label": name,
					"scope": {"provider": "google-ai-ultra", "modelId": id, "windowId": "allowance"},
					"window": {"id": "allowance", "label": "Allowance", "resetsAt": at(resets)},
					"amount": {"usedFraction": used, "unit": "percent"},
					"status": if used >= 1.0 { "exhausted" } else { "ok" },
				})
			})
			.collect();
		report("google-ai-ultra", Some(email), "ultra", limits)
	};
	let doc = json!({
		"generatedAt": at(-2),
		"capacity": {
			"anthropic": [
				{"window": "5h", "durationMs": 5 * HOUR, "accounts": 4, "usedAccounts": 0.55},
				{"window": "7d", "durationMs": 7 * DAY, "accounts": 6, "usedAccounts": 4.84},
				{"window": "7d", "durationMs": 7 * DAY, "meter": "fable", "accounts": 6, "usedAccounts": 4.12},
				{"window": "extra", "accounts": 1, "usedAccounts": 0.100_945},
			],
			"openai-codex": [
				{"window": "7d", "durationMs": 7 * DAY, "meter": "chat", "accounts": 3, "usedAccounts": 1.33},
			],
			"github-copilot": [{"window": "Monthly", "accounts": 1, "usedAccounts": 0.2747}],
			"xai-oauth": [{"window": "7d", "durationMs": 7 * DAY, "accounts": 1, "usedAccounts": 0.03}],
			"stencil": [
				{"window": "5h", "durationMs": 5 * HOUR, "accounts": 1, "usedAccounts": 0.42},
				{"window": "7d", "durationMs": 7 * DAY, "accounts": 1, "usedAccounts": 0.61},
			],
			"google-ai-ultra": [
				{"window": "Allowance", "meter": "gemini-3.5-flash-lite", "accounts": 2, "usedAccounts": 0.0},
				{"window": "Allowance", "meter": "gemini-4-carbon", "accounts": 2, "usedAccounts": 1.0},
				{"window": "Allowance", "meter": "gemini-4-hydrogen", "accounts": 2, "usedAccounts": 0.25},
				{"window": "Allowance", "meter": "gemini-4-neon", "accounts": 2, "usedAccounts": 2.0},
			],
		},
		"reports": [
			claude("ada@example.com", "max", Some((0.13, Some(231))), (0.78, 2 * 1440 + 381), (0.51, 2 * 1440 + 381)),
			claude("grace@hopper.dev", "max", Some((0.0, Some(299))), (0.81, 81), (1.0, 81)),
			claude("alan@turing.io", "pro", None, (1.0, 981), (0.61, 981)),
			claude("linus@example.org", "max", None, (0.74, 4 * 1440 + 120), (1.0, 4 * 1440 + 120)),
			claude("edsger@example.com", "max", Some((0.42, Some(65))), (0.96, 3 * 1440 + 30), (0.88, 3 * 1440 + 30)),
			claude("barbara@example.net", "pro", Some((0.0, None)), (0.55, 6 * 1440), (0.12, 6 * 1440)),
			report("anthropic", Some("katherine@example.com"), "team", vec![json!({
				"scope": {"provider": "anthropic", "windowId": "extra"},
				"amount": {"used": 1009.45, "limit": 10000, "usedFraction": 0.100_945, "unit": "usd"},
				"status": "ok",
			})]),
			codex("ada@example.com", "plus", 0.12, 5 * 1440),
			codex("grace@hopper.dev", "pro", 0.81, 2 * 1440 + 300),
			codex("joan@example.org", "plus", 0.40, 3 * 1440),
			report("github-copilot", None, "individual_pro", vec![json!({
				"scope": {"provider": "github-copilot", "tier": "individual_pro", "windowId": "monthly"},
				"window": {"id": "monthly", "label": "Monthly", "resetsAt": at(19 * 1440)},
				"amount": {"used": 412, "limit": 1500, "usedFraction": 0.2747, "unit": "requests"},
				"status": "ok",
			})]),
			report("xai-oauth", Some("ada@example.com"), "supergrok", vec![
				limit("xai-oauth", "1w", 7 * DAY, None, 0.03, Some(3 * 1440 + 240)),
			]),
			json!({
				"provider": "stencil",
				"fetchedAt": at(-2),
				"metadata": {"email": "ada@example.com", "subscriptionPlan": "omp pass Pro"},
				"limits": [
					limit("stencil", "5h", 5 * HOUR, None, 0.42, Some(134)),
					limit("stencil", "7d", 7 * DAY, None, 0.61, Some(3 * 1440 + 300)),
				],
			}),
			ultra("ada@example.com", [0.0, 1.0, 0.25, 1.0], 14 * 60 + 59),
			ultra("grace@hopper.dev", [0.0, 0.0, 0.0, 1.0], 6 * 60 + 5),
		],
		"accountsWithoutUsage": [
			{"provider": "openai-codex", "type": "oauth", "email": "ken@example.com"},
		],
		"disabledCredentials": [
			{"provider": "anthropic", "type": "oauth", "email": "margaret@example.com",
			 "cause": "oauth refresh failed: invalid_grant"},
		],
	});
	parse(doc.to_string().as_bytes()).unwrap_or_default()
}

/// What the widget says of a run that brought no report, in this window's
/// language wherever omp ran.
pub fn why(failure: &OmpFailure) -> String {
	match failure {
		OmpFailure::Missing => stencil_i18n::tr!("cli.usage.omp_isn_t_installed").into_owned(),
		OmpFailure::Start(error) => {
			stencil_i18n::tr!("cli.usage.can_t_run_omp_2", error = stencil_i18n::Arg::display(error))
		},
		OmpFailure::Timeout { .. } => stencil_i18n::tr!("cli.usage.omp_didn_t_answer").into_owned(),
		other => other.to_string(),
	}
}

/// omp's usage report does not read, for `error`.
pub fn unread(error: &dyn std::error::Error) -> OmpFailure {
	tracing::warn!(%error, "omp's usage report does not read");
	OmpFailure::Unread
}

#[cfg(desktop)]
mod fetcher {
	use std::{
		io::{ErrorKind, Read},
		process::{Command, Stdio},
		thread::JoinHandle,
		time::{Duration, Instant},
	};

	use flume::{Receiver, TryRecvError};
	use stencil_thread::{Builder, Qos, Wake};

	use super::{OmpFailure, Report, Value};

	/// How long one omp run may take before it is killed.
	const LIMIT: Duration = Duration::from_secs(60);
	/// How often a run is checked for having ended.
	const POLL: Duration = Duration::from_millis(50);
	/// A run's outcome: the report, or why there is none ([`super::why`]
	/// words it).
	type Outcome = Result<Report, OmpFailure>;

	/// Runs `omp usage --json` off the window's thread, one run at a time.
	pub struct Fetcher {
		/// Wakes the window when a run ends.
		wake: Wake,
		/// The run started last, until its outcome is taken.
		run:  Option<Receiver<Outcome>>,
	}

	impl Fetcher {
		/// A fetcher that wakes `wake` when a run ends.
		pub const fn new(wake: Wake) -> Self {
			Self { wake, run: None }
		}

		/// Starts a run once the previous outcome has been taken; `fresh`
		/// drops omp's cached reports first (`omp usage invalidate`).
		pub fn fetch(&mut self, fresh: bool) {
			if self.busy() {
				return;
			}
			let (tx, rx) = flume::bounded(1);
			let failed = tx.clone();
			let wake = self.wake.clone();
			let started = Builder::new("tern-usage", Qos::Utility).spawn(move || {
				let _ = tx.send(run(fresh));
				wake.wake();
			});
			if let Err(error) = started {
				tracing::warn!(%error, "cannot start a thread for omp usage");
				let _ = failed.send(Err(OmpFailure::Start(error.to_string())));
				self.wake.wake();
			}
			self.run = Some(rx);
		}

		/// A render between the worker's send and its wake being handled
		/// must not replace the receiver holding the unread outcome.
		pub const fn busy(&self) -> bool {
			self.run.is_some()
		}

		/// The last finished run's outcome, once.
		pub fn take(&mut self) -> Option<Outcome> {
			let outcome = match self.run.as_ref()?.try_recv() {
				Ok(outcome) => outcome,
				Err(TryRecvError::Empty) => return None,
				Err(TryRecvError::Disconnected) => {
					let why = stencil_i18n::tr!("cli.usage.omp_usage_stopped").into_owned();
					Err(OmpFailure::Exited(why))
				},
			};
			self.run = None;
			Some(outcome)
		}
	}

	/// One run of this machine's omp, read.
	fn run(fresh: bool) -> Outcome {
		super::read(&report(crate::omp::command, fresh)?).map_err(|error| super::unread(&error))
	}

	/// What `omp usage --json` prints, `omp usage invalidate` run first when
	/// `fresh`; `omp` builds its command.
	///
	/// # Errors
	/// Why it printed none ([`super::why`] words it).
	pub fn report(omp: fn() -> Option<Command>, fresh: bool) -> Result<Value, OmpFailure> {
		if fresh {
			// A stale report still beats none.
			let _ = output(omp, &["usage", "invalidate"]);
		}
		serde_json::from_slice(&output(omp, &["usage", "--json"])?)
			.map_err(|error| super::unread(&error))
	}

	/// What omp run with `args` prints, within [`LIMIT`].
	fn output(omp: fn() -> Option<Command>, args: &[&str]) -> Result<Vec<u8>, OmpFailure> {
		let Some(mut command) = omp() else {
			tracing::warn!(?args, "omp isn't installed");
			return Err(OmpFailure::Missing);
		};
		command
			.args(args)
			.stdin(Stdio::null())
			.stdout(Stdio::piped())
			.stderr(Stdio::piped());
		let mut child = command.spawn().map_err(|error| {
			tracing::warn!(%error, ?args, "cannot start omp");
			if error.kind() == ErrorKind::NotFound {
				OmpFailure::Missing
			} else {
				OmpFailure::Start(error.to_string())
			}
		})?;
		// Read while it runs: a report outgrows the pipe's buffer.
		let stdout = drain(child.stdout.take());
		let stderr = drain(child.stderr.take());
		let deadline = Instant::now() + LIMIT;
		let status = loop {
			match child.try_wait() {
				Ok(Some(status)) => break status,
				Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
				ended => {
					let _ = child.kill();
					let _ = child.wait();
					return Err(if let Err(error) = ended {
						tracing::warn!(%error, ?args, "lost track of omp");
						OmpFailure::Start(error.to_string())
					} else {
						tracing::warn!(?args, "omp took over {LIMIT:?}; stopped it");
						OmpFailure::Timeout { ms: u64::try_from(LIMIT.as_millis()).unwrap_or(u64::MAX) }
					});
				},
			}
		};
		let joined =
			|pipe: Option<JoinHandle<Vec<u8>>>| pipe.and_then(|p| p.join().ok()).unwrap_or_default();
		let (out, err) = (joined(stdout), joined(stderr));
		if !status.success() {
			tracing::warn!(%status, ?args, "omp failed");
			let err = String::from_utf8_lossy(&err);
			let why = err.lines().map(str::trim).find(|line| !line.is_empty());
			return Err(why.map_or_else(
				|| OmpFailure::Failed { status: status.to_string() },
				|why| OmpFailure::Exited(why.to_owned()),
			));
		}
		Ok(out)
	}

	/// Reads `pipe` to its end on a thread of its own.
	fn drain(pipe: Option<impl Read + Send + 'static>) -> Option<JoinHandle<Vec<u8>>> {
		let mut pipe = pipe?;
		Builder::new("tern-usage-pipe", Qos::Utility)
			.spawn(move || {
				let mut read = Vec::new();
				let _ = pipe.read_to_end(&mut read);
				read
			})
			.ok()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const HOUR: i64 = 3_600_000;
	const NOW: i64 = 1_800_000_000_000;

	/// A trimmed `omp usage --json`: two Claude accounts, a Copilot and a
	/// Codex account, a provider omp has no capacity for, and accounts
	/// without usage.
	const SAMPLE: &str = r#"{
		"generatedAt": 1800000000000,
		"capacity": {
			"anthropic": [
				{"window": "5h", "durationMs": 18000000, "accounts": 2, "usedAccounts": 0.5},
				{"window": "7d", "durationMs": 604800000, "accounts": 2, "usedAccounts": 2.4},
				{"window": "7d", "durationMs": 604800000, "meter": "fable", "accounts": 2, "usedAccounts": 1},
				{"window": "extra", "accounts": 1, "usedAccounts": 0.1},
				"bogus",
				{"window": "1d", "durationMs": 86400000, "usedAccounts": 1}
			],
			"github-copilot": [{"window": "Monthly", "accounts": 1, "usedAccounts": 0.25}],
			"openai-codex": [
				{"window": "7d", "durationMs": 604800000, "meter": "chat", "accounts": 1, "usedAccounts": 0.4}
			]
		},
		"reports": [
			{"provider": "anthropic", "fetchedAt": 1799999880000,
			 "metadata": {"email": "ada@example.com", "planType": "max_20x"}, "limits": [
				{"id": "anthropic:5h", "scope": {"provider": "anthropic", "windowId": "5h"},
				 "window": {"id": "5h", "label": "5 Hour", "durationMs": 18000000, "resetsAt": 1800010800000},
				 "amount": {"usedFraction": 0.5}},
				{"id": "anthropic:7d", "scope": {"provider": "anthropic", "windowId": "7d"},
				 "window": {"id": "7d", "label": "7 Day", "durationMs": 604800000, "resetsAt": 1799996400000},
				 "amount": {"usedFraction": 0.97}, "status": "exhausted"},
				{"id": "anthropic:7d:fable", "scope": {"provider": "anthropic", "windowId": "7d", "tier": "fable"},
				 "window": {"id": "7d", "label": "7 Day", "durationMs": 604800000, "resetsAt": 1800007200000},
				 "amount": {"usedFraction": 0.6}},
				null
			]},
			{"provider": "anthropic", "limits": [
				{"id": "anthropic:5h", "scope": {"provider": "anthropic", "windowId": "5h"},
				 "window": {"id": "5h", "label": "5 Hour", "durationMs": 18000000, "resetsAt": 1800007200000},
				 "amount": {"usedFraction": 0}},
				{"id": "anthropic:7d", "scope": {"provider": "anthropic", "windowId": "7d"},
				 "window": {"id": "7d", "label": "7 Day", "durationMs": 604800000, "resetsAt": 1800036000000},
				 "amount": {"usedFraction": 1}},
				{"id": "anthropic:7d:fable", "scope": {"provider": "anthropic", "windowId": "7d", "tier": "fable"},
				 "window": {"id": "7d", "label": "7 Day", "durationMs": 604800000, "resetsAt": 1800018000000},
				 "amount": {"usedFraction": 0.4}},
				{"id": "anthropic:extra", "scope": {"provider": "anthropic", "windowId": "extra"},
				 "amount": {"used": 10, "limit": 100, "usedFraction": 0.1, "unit": "usd"}}
			]},
			{"provider": "github-copilot", "limits": [
				{"id": "copilot:premium", "scope": {"provider": "github-copilot", "tier": "individual"},
				 "window": {"id": "monthly", "label": "Monthly", "resetsAt": 1800360000000},
				 "amount": {"used": 5, "limit": 20}}
			]},
			{"provider": "openai-codex", "limits": [
				{"id": "openai-codex:primary", "scope": {"provider": "openai-codex", "windowId": "7d"},
				 "window": {"id": "7d", "label": "7 days", "durationMs": 604800000, "resetsAt": 1800028800000},
				 "amount": {"usedFraction": 0.4}}
			]},
			{"provider": "acme-cloud", "limits": [
				{"id": "acme:5h", "scope": {"provider": "acme-cloud"},
				 "window": {"id": "5h", "label": "5 Hours", "durationMs": 18000000, "resetsAt": 1800014400000},
				 "amount": {"usedFraction": 0.2}},
				{"id": "acme:month", "scope": {"provider": "acme-cloud"},
				 "window": {"id": "monthly", "label": "Monthly"},
				 "amount": {"used": 50, "limit": 200}},
				{"id": "acme:5h:pro", "scope": {"provider": "acme-cloud", "tier": "pro"},
				 "window": {"id": "5h", "label": "5 Hours", "durationMs": 18000000, "resetsAt": 1800003600000},
				 "amount": {"usedFraction": 0.9}},
				{"id": "acme:loose", "scope": {"provider": "acme-cloud"}, "amount": {"usedFraction": 0.9}}
			]},
			{"provider": "acme-cloud", "limits": [
				{"id": "acme:5h", "scope": {"provider": "acme-cloud"},
				 "window": {"id": "5h", "label": "5 Hours", "durationMs": 18000000, "resetsAt": 1800010800000},
				 "amount": {"usedFraction": 0.4}}
			]},
			{"provider": "ollama-cloud", "limits": []},
			42
		],
		"accountsWithoutUsage": [
			{"provider": "openai-codex", "type": "oauth", "email": "ken@example.com"},
			{"provider": "anthropic", "type": "api_key"}
		],
		"disabledCredentials": [
			{"provider": "openai-codex", "type": "oauth", "email": "ken@example.com", "cause": "token expired"},
			{"provider": "openai-codex", "type": "oauth", "email": "joan@example.org"},
			{"provider": "anthropic", "type": "oauth", "email": "ada@example.com", "cause": "stale"}
		]
	}"#;

	#[expect(clippy::unnecessary_wraps, reason = "compared with `Option` fields, beside `None`s")]
	fn at(hours: i64) -> Option<Timestamp> {
		Some(Timestamp::from_millisecond(NOW + hours * HOUR).expect("a valid time"))
	}

	fn report() -> Report {
		parse(SAMPLE.as_bytes()).expect("the sample reads")
	}

	fn labels(windows: &[&Window]) -> Vec<String> {
		windows.iter().map(|w| w.label.clone()).collect()
	}

	#[test]
	fn providers_without_windows_are_left_out_and_the_rest_sorted_by_name() {
		let report = report();
		let names: Vec<&str> = report.providers.iter().map(|p| p.name.as_str()).collect();
		assert_eq!(names, ["Acme Cloud", "Claude", "Codex", "Copilot"]);
	}

	/// What omp prints with its broker out of reach: the accounts, no usage.
	fn silent_report(hours: i64) -> Report {
		let doc = json!({
			"generatedAt": NOW + hours * HOUR,
			"reports": [],
			"accountsWithoutUsage": [
				{"provider": "anthropic", "type": "oauth", "email": "ada@example.com"},
				{"provider": "zai", "type": "api_key"},
			],
			"capacity": {},
		});
		parse(doc.to_string().as_bytes()).expect("the report reads")
	}

	#[test]
	fn a_provider_omp_goes_silent_on_keeps_its_last_reading() {
		let last = report();
		let mut next = silent_report(1);
		assert_eq!(next.providers, []);
		next.hold(&last, at(1).expect("a time"));
		// Claude's accounts are still there; Codex's are gone, and zai never
		// had a reading.
		let ids: Vec<&str> = next.providers.iter().map(|p| p.id.as_str()).collect();
		assert_eq!(ids, ["anthropic"]);
		let claude = next.provider("anthropic").expect("claude");
		assert_eq!(claude.held, last.generated);
		assert_eq!(claude.windows, last.provider("anthropic").expect("claude").windows);

		// The reading keeps its own age over further silent reports, and
		// goes once it is older than `HOLD`.
		let mut later = silent_report(23);
		later.hold(&next, at(23).expect("a time"));
		assert_eq!(later.provider("anthropic").expect("claude").held, last.generated);
		let mut stale = silent_report(25);
		stale.hold(&later, at(25).expect("a time"));
		assert_eq!(stale.providers, []);
	}

	#[test]
	fn a_provider_that_reports_again_drops_the_held_reading() {
		let mut held = silent_report(1);
		held.hold(&report(), at(1).expect("a time"));
		let mut fresh = report();
		fresh.hold(&held, at(2).expect("a time"));
		assert_eq!(fresh, report());
	}

	#[test]
	fn capacity_pools_accounts_and_skips_entries_that_dont_read() {
		let report = report();
		let claude = report.provider("anthropic").expect("claude");
		let pooled: Vec<(&str, Option<&str>, f32, u32)> = claude
			.windows
			.iter()
			.map(|w| (w.label.as_str(), w.meter.as_deref(), w.used, w.accounts))
			.collect();
		assert_eq!(pooled, [
			("5h", None, 0.25, 2),
			("7d", None, 1.0, 2),
			("7d", Some("fable"), 0.5, 2),
			("extra", None, 0.1, 1),
		]);
		assert_eq!(claude.windows[1].duration, Some(Duration::from_hours(7 * 24)));
		assert_eq!(claude.windows[3].duration, None);
	}

	#[test]
	fn resets_are_the_soonest_future_one_of_the_matching_tier() {
		let report = report();
		let claude = report.provider("anthropic").expect("claude");
		let resets: Vec<_> = claude.windows.iter().map(|w| w.resets).collect();
		// 5h: the sooner account; 7d: the past reset ignored, fable's sooner
		// one not counted; fable: its own; extra: no limit has its window.
		assert_eq!(resets, [at(2), at(10), at(2), None]);
		// By label when untimed; a meter no limit has counts all its limits.
		let copilot = report.provider("github-copilot").expect("copilot");
		assert_eq!(copilot.windows[0].resets, at(100));
		let codex = report.provider("openai-codex").expect("codex");
		assert_eq!(codex.windows[0].resets, at(8));
	}

	#[test]
	fn headlines_prefer_timed_windows_a_meter_after_its_plain_one() {
		let report = report();
		let claude = report.provider("anthropic").expect("claude");
		assert_eq!(claude.columns(), [0, 1, 2]);
		assert_eq!(labels(&claude.headline()), ["5h", "7d", "7d"]);
		assert!((claude.peak() - 1.0).abs() < f32::EPSILON);
		// A meter is named apart only beside plain windows.
		let names: Vec<String> = claude
			.windows
			.iter()
			.map(|w| claude.window_name(w, true))
			.collect();
		assert_eq!(names, ["5h", "7d", "Fab", "extra"]);
		assert_eq!(claude.window_name(&claude.windows[2], false), "Fable");
		let copilot = report.provider("github-copilot").expect("copilot");
		assert_eq!(labels(&copilot.headline()), ["30d"]);
		// Every window metered: they all head.
		let codex = report.provider("openai-codex").expect("codex");
		assert_eq!(labels(&codex.headline()), ["7d"]);
		assert_eq!(codex.window_name(&codex.windows[0], true), "7d");
		assert!((codex.peak() - 0.4).abs() < 1e-6);
	}

	#[test]
	fn windows_of_several_meters_keep_both_names() {
		let report = report();
		let mut provider = report.provider("anthropic").expect("claude").clone();
		let window = |meter: &str, label: &str| Window {
			label: label.to_owned(),
			meter: Some(meter.to_owned()),
			..provider.windows[0].clone()
		};
		let windows = |other: &str| {
			vec![
				window("Gemini Models", "5h"),
				window("Gemini Models", "7d"),
				window(other, "5h"),
				window(other, "7d"),
			]
		};
		let (apart, alike) = (windows("Claude Models"), windows("Gemma Models"));
		let names = |p: &Provider, short: bool| -> Vec<String> {
			p.windows.iter().map(|w| p.window_name(w, short)).collect()
		};
		provider.windows = apart;
		assert_eq!(names(&provider, false), [
			"Gemini Models 5h",
			"Gemini Models 7d",
			"Claude Models 5h",
			"Claude Models 7d"
		]);
		assert_eq!(names(&provider, true), ["Gem 5h", "Gem 7d", "Cla 5h", "Cla 7d"]);
		provider.windows = alike;
		assert_eq!(names(&provider, true), names(&provider, false), "`Gem` would name both");
	}

	#[test]
	fn accounts_keep_their_own_limit_in_each_window() {
		let report = report();
		let claude = report.provider("anthropic").expect("claude");
		assert_eq!(claude.accounts.len(), 2);
		let ada = &claude.accounts[0];
		assert_eq!(ada.who.as_deref(), Some("ada@example.com"));
		assert_eq!(ada.plan.as_deref(), Some("Max 20x"));
		assert_eq!(ada.fetched, Timestamp::from_millisecond(NOW - 120_000).ok());
		let cells: Vec<Option<(f32, Option<Timestamp>, bool)>> = ada
			.cells
			.iter()
			.map(|c| c.as_ref().map(|c| (c.used, c.resets, c.exhausted)))
			.collect();
		// 7d: omp's status says spent; its past reset is dropped. No extra.
		assert_eq!(cells, [
			Some((0.5, at(3), false)),
			Some((0.97, None, true)),
			Some((0.6, at(2), false)),
			None,
		]);
		assert_eq!(ada.binding(&claude.columns()), Some(1));
		assert!(ada.exhausted(&claude.columns()));
		let other = &claude.accounts[1];
		assert_eq!((other.who.as_deref(), other.plan.as_deref()), (None, None));
		assert!(other.cells[1].as_ref().is_some_and(|c| c.exhausted), "full is spent");
		let extra = other.cells[3].as_ref().expect("its extra usage, by scope");
		assert_eq!(
			extra.amount,
			Some(Amount { used: 10.0, limit: 100.0, unit: Some(String::from("usd")) })
		);
		// A limit counted in a unit of its own keeps it; percentages don't.
		let copilot = report.provider("github-copilot").expect("copilot");
		let premium = copilot.accounts[0].cells[0].as_ref().expect("premium");
		assert_eq!(premium.amount, Some(Amount { used: 5.0, limit: 20.0, unit: None }));
		assert_eq!(ada.cells[0].as_ref().and_then(|c| c.amount.clone()), None);
	}

	#[test]
	fn quiet_accounts_merge_by_email_and_skip_reporting_ones() {
		let report = report();
		let codex = report.provider("openai-codex").expect("codex");
		assert_eq!(codex.quiet, [
			Quiet {
				who:      Some(String::from("ken@example.com")),
				key:      false,
				disabled: Some(String::from("token expired")),
			},
			Quiet {
				who:      Some(String::from("joan@example.org")),
				key:      false,
				disabled: Some(String::from("omp disabled its credentials")),
			},
		]);
		// ada reports usage, signed out or not.
		let claude = report.provider("anthropic").expect("claude");
		assert_eq!(claude.quiet, [Quiet { who: None, key: true, disabled: None }]);
	}

	#[test]
	fn the_fixture_reads_whole() {
		let now = Timestamp::from_millisecond(NOW).expect("a valid time");
		let report = fixture(now);
		let names: Vec<&str> = report.providers.iter().map(|p| p.name.as_str()).collect();
		assert_eq!(names, ["Claude", "Codex", "Copilot", "Google AI Ultra", "Grok", "Stencil"]);
		let claude = report.provider("anthropic").expect("claude");
		assert_eq!((claude.windows.len(), claude.accounts.len(), claude.quiet.len()), (4, 7, 1));
		let spent = claude
			.accounts
			.iter()
			.filter(|a| a.exhausted(&claude.columns()))
			.count();
		assert_eq!(spent, 3);
		assert!(
			claude.accounts[6].cells[3]
				.as_ref()
				.is_some_and(|c| c.amount.is_some())
		);
	}

	#[test]
	fn stencil_reads_as_omp_writes_it() {
		// omp's Stencil Cloud (omp pass) report: one shared gauge per window,
		// the plan by its display name, the email stamped from the credential.
		let gauge = |id: &str, label: &str, ms: i64, used: f64| {
			json!({
				"id": format!("stencil:{id}"),
				"label": "omp pass",
				"scope": {"provider": "stencil", "windowId": id, "shared": true},
				"window": {"id": id, "label": label, "durationMs": ms, "resetsAt": NOW + HOUR},
				"amount": {"used": used * 100.0, "limit": 100, "usedFraction": used, "unit": "percent"},
				"status": "ok",
			})
		};
		let doc = json!({
			"generatedAt": NOW,
			"reports": [{
				"provider": "stencil",
				"metadata": {
					"email": "ada@example.com",
					"accountId": "wrk_1",
					"subscriptionPlan": "omp pass Pro",
					"planStatus": "active",
				},
				"limits": [gauge("5h", "5 Hour", 5 * HOUR, 0.42), gauge("7d", "Weekly", 7 * 24 * HOUR, 0.93)],
			}],
		});
		let report = parse(doc.to_string().as_bytes()).expect("it reads");
		let stencil = report.provider("stencil").expect("stencil");
		assert_eq!(stencil.name, "Stencil");
		assert_eq!(labels(&stencil.headline()), ["5h", "7d"]);
		assert!((stencil.peak() - 0.93).abs() < 1e-6);
		let account = &stencil.accounts[0];
		assert_eq!(account.who.as_deref(), Some("ada@example.com"));
		// A display name stays as omp gives it, not sentence-cased.
		assert_eq!(account.plan.as_deref(), Some("omp pass Pro"));
		// percent amounts are shares, not counted units.
		assert_eq!(account.cells[0].as_ref().and_then(|c| c.amount.clone()), None);
	}

	#[test]
	fn model_meters_split_one_window_by_model() {
		// Google AI Ultra: one untimed allowance per model, omp metering each
		// by the model's id.
		let limit = |model: &str, name: &str, used: f64| {
			json!({
				"label": name,
				"scope": {"provider": "google-ai-ultra", "modelId": model, "windowId": "allowance"},
				"window": {"id": "allowance", "label": "Allowance"},
				"amount": {"usedFraction": used, "unit": "percent"},
			})
		};
		let account = |lite: f64, hydrogen: f64| {
			json!({"provider": "google-ai-ultra", "limits": [
				limit("gemini-3.5-flash-lite", "Flash Lite", lite),
				limit("gemini-4-hydrogen", "Hydrogen", hydrogen),
			]})
		};
		let doc = json!({
			"capacity": {"google-ai-ultra": [
				{"window": "Allowance", "meter": "gemini-3.5-flash-lite", "accounts": 2, "usedAccounts": 0.0},
				{"window": "Allowance", "meter": "gemini-4-hydrogen", "accounts": 2, "usedAccounts": 1.0},
			]},
			"reports": [account(0.0, 1.0), account(0.0, 0.0)],
		});
		let report = parse(doc.to_string().as_bytes()).expect("it reads");
		let ultra = report.provider("google-ai-ultra").expect("ultra");
		let names: Vec<(String, String)> = ultra
			.windows
			.iter()
			.map(|w| (ultra.window_name(w, false), ultra.window_name(w, true)))
			.collect();
		assert_eq!(names, [
			(String::from("Flash Lite"), String::from("Lite")),
			(String::from("Hydrogen"), String::from("Hyd")),
		]);
		// Each account's cell is its share of that model, not of its fullest one.
		let cells: Vec<Vec<Option<f32>>> = ultra
			.accounts
			.iter()
			.map(|a| a.cells.iter().map(|c| c.as_ref().map(|c| c.used)).collect())
			.collect();
		assert_eq!(cells, [[Some(0.0), Some(1.0)], [Some(0.0), Some(0.0)]]);
	}

	#[test]
	fn without_capacity_windows_average_untiered_limits() {
		let report = report();
		let acme = report.provider("acme-cloud").expect("acme");
		let derived: Vec<(&str, f32, u32, Option<Timestamp>)> = acme
			.windows
			.iter()
			.map(|w| (w.label.as_str(), w.used, w.accounts, w.resets))
			.collect();
		assert_eq!(derived.len(), 2);
		assert_eq!((derived[0].0, derived[0].2, derived[0].3), ("5h", 2, at(3)));
		assert!((derived[0].1 - 0.3).abs() < 1e-6);
		assert_eq!(derived[1], ("30d", 0.25, 1, None));
		assert_eq!(labels(&acme.headline()), ["5h", "30d"]);
	}

	#[test]
	fn only_json_objects_read() {
		assert!(matches!(parse(b"[]"), Err(UsageError::NotObject)));
		assert!(matches!(parse(b"omp: command failed"), Err(UsageError::Json(_))));
		assert_eq!(parse(b"{}").expect("empty"), Report::default());
	}

	/// The pace read for one account's 10-hour window (`window` over it),
	/// `used` spent, measured four hours in.
	fn pace_with(used: f64, window: &Value, status: &str) -> Option<Pace> {
		let mut span = json!({
			"id": "10h", "label": "10 Hours", "durationMs": 10 * HOUR, "resetsAt": NOW + 6 * HOUR,
		});
		for (key, value) in window.as_object().expect("an object") {
			span[key] = value.clone();
		}
		let doc = json!({
			"generatedAt": NOW + HOUR,
			"reports": [{"provider": "acme-cloud", "fetchedAt": NOW, "limits": [{
				"scope": {"provider": "acme-cloud"},
				"window": span,
				"amount": {"usedFraction": used},
				"status": status,
			}]}],
		});
		let report = parse(doc.to_string().as_bytes()).expect("the report reads");
		report.providers[0].accounts[0].cells[0]
			.as_ref()
			.expect("a limit")
			.pace
	}

	fn pace(used: f64) -> Option<Pace> {
		pace_with(used, &json!({}), "ok")
	}

	#[test]
	fn pace_compares_spending_with_an_even_spread_when_it_was_measured() {
		let stage = |used| pace(used).expect("a pace").stage;
		assert_eq!(stage(0.34), Stage::Under);
		assert_eq!(stage(0.35), Stage::On);
		assert_eq!(stage(0.45), Stage::On);
		assert_eq!(stage(0.46), Stage::Over);
		// 80% in four hours: the rest lasts one more, from `fetchedAt`.
		assert_eq!(pace(0.8), Some(Pace { stage: Stage::Over, empty: at(1) }));
		// 46%: 16,904 seconds more. Up to 5 points ahead tells no such time.
		let runs_out = Timestamp::from_millisecond(NOW + 16_904_348).expect("a valid time");
		assert_eq!(pace(0.46), Some(Pace { stage: Stage::Over, empty: Some(runs_out) }));
		assert_eq!(pace(0.45), Some(Pace { stage: Stage::On, empty: None }));
		assert_eq!(pace(0.41), Some(Pace { stage: Stage::On, empty: None }));
		assert_eq!(pace(0.2), Some(Pace { stage: Stage::Under, empty: None }));
	}

	#[test]
	fn limits_that_tell_no_pace_have_none() {
		assert_eq!(pace(0.0), None, "unused");
		assert_eq!(pace(1.0), None, "full");
		assert_eq!(pace_with(0.8, &json!({}), "exhausted"), None, "spent, says omp");
		let odd = |window: Value| pace_with(0.8, &window, "ok");
		assert_eq!(odd(json!({"resetsAt": null})), None, "no reset");
		assert_eq!(odd(json!({"resetsAt": "soon"})), None, "a reset that doesn't read");
		assert_eq!(odd(json!({"durationMs": null})), None, "no duration");
		assert_eq!(odd(json!({"resetsAt": NOW - HOUR})), None, "already reset");
		assert_eq!(odd(json!({"resetsAt": NOW + 11 * HOUR})), None, "not begun");
		assert_eq!(odd(json!({"resetLabel": "tick"})), None, "a partial reset");
		let month = json!({"durationMs": 30 * 24 * HOUR, "resetsAt": NOW + 10 * 24 * HOUR});
		assert_eq!(odd(month), None, "a nominal month");
	}

	#[test]
	fn a_window_has_no_pace_until_a_twentieth_of_it_has_passed() {
		let after = |minutes: i64| {
			let resets = NOW + 10 * HOUR - minutes * 60_000;
			pace_with(0.2, &json!({"resetsAt": resets}), "ok")
		};
		assert_eq!(after(0), None);
		assert_eq!(after(29), None);
		// 20% in half an hour: the rest lasts two hours.
		assert_eq!(after(30), Some(Pace { stage: Stage::Over, empty: at(2) }));
	}

	#[test]
	fn time_left_rounds_down_and_drops_minutes_from_a_day() {
		let now = Timestamp::from_millisecond(NOW).expect("a valid time");
		let left = |secs: i64| left(now + jiff::SignedDuration::from_secs(secs), now);
		assert_eq!(left(-5), "now");
		assert_eq!(left(0), "now");
		assert_eq!(left(59), "<1m");
		assert_eq!(left(60), "1m");
		assert_eq!(left(3_599), "59m");
		assert_eq!(left(3_600), "1h");
		assert_eq!(left(2 * 3_600 + 59), "2h");
		assert_eq!(left(2 * 3_600 + 5 * 60 + 59), "2h05m");
		assert_eq!(left(86_399), "23h59m");
		assert_eq!(left(86_400), "1d");
		assert_eq!(left(19 * 86_400 + 59 * 60), "19d");
		assert_eq!(left(2 * 86_400 + 5 * 3_600), "2d5h");
		assert_eq!(left(4 * 86_400 + 3 * 3_600 + 59 * 60), "4d3h");
	}
}
