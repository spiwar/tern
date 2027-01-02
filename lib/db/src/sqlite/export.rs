//! Exporting tables and queries as CSV, JSON and SQL dumps.
//!
//! Every export takes a progress hook (`false` cancels with
//! [`Error::Interrupted`]); the `*_to_file` helpers write through a
//! temporary file so a failed or canceled export leaves nothing behind.

use std::path::PathBuf;
#[cfg(native)]
use std::{
	collections::BTreeMap,
	fmt::Write as _,
	fs,
	io::{self, BufWriter, Write},
	path::Path,
};

#[cfg(native)]
use rusqlite::types::ValueRef;
use serde::{Deserialize, Serialize};
#[cfg(native)]
use stencil_encoding::{
	base64::{Engine as _, STANDARD},
	hex,
};

use crate::{
	csv::CsvOptions,
	sqlite::{ObjectId, Result},
};
#[cfg(native)]
use crate::{
	csv::{self, Progress},
	sqlite::{
		Error, Value,
		conn::{Conn, Source},
		ident,
		schema::Create,
	},
};

#[cfg(native)]
/// How often (in rows) data exports report progress.
const PROGRESS_EVERY: u64 = 256;

#[cfg(native)]
/// Reports `done` and fails with [`Error::Interrupted`] when canceled.
fn report(progress: &mut dyn FnMut(Progress) -> bool, done: u64, total: Option<u64>) -> Result<()> {
	progress(Progress { done, total }).ok_or(Error::Interrupted)
}

#[cfg(native)]
/// Renders reals the way SQLite turns them into text (`CAST(x AS TEXT)`,
/// what `sqlite3_column_text` gives DB4S), asking SQLite itself so every
/// digit matches.
struct RealText<'c> {
	stmt: rusqlite::CachedStatement<'c>,
}

#[cfg(native)]
impl<'c> RealText<'c> {
	fn new(db: &'c rusqlite::Connection) -> Result<Self> {
		Ok(Self { stmt: db.prepare_cached("SELECT CAST(?1 AS TEXT)")? })
	}

	fn text(&mut self, value: f64) -> Result<String> {
		Ok(self.stmt.query_row([value], |row| row.get(0))?)
	}
}

#[cfg(native)]
/// A column's value as the bytes `sqlite3_column_blob` returns: numbers as
/// SQLite's text, `NULL` empty.
fn column_bytes<'a>(
	value: ValueRef<'a>,
	reals: &mut RealText<'_>,
) -> Result<std::borrow::Cow<'a, [u8]>> {
	use std::borrow::Cow;
	Ok(match value {
		ValueRef::Null => Cow::Borrowed(&[]),
		ValueRef::Integer(i) => Cow::Owned(i.to_string().into_bytes()),
		ValueRef::Real(f) => Cow::Owned(reals.text(f)?.into_bytes()),
		ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Cow::Borrowed(bytes),
	})
}

#[cfg(native)]
/// Writes the result of `sql` as CSV (DB4S `exportQueryCsv`): the column
/// names first when [`CsvOptions::header`], then one line per row. Returns
/// the rows written.
pub fn export_csv(
	conn: &Conn,
	sql: &str,
	out: &mut dyn Write,
	options: &CsvOptions,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	let _span = tracing::debug_span!("sqlite.export", kind = "csv").entered();
	conn.log().push(Source::App, sql);
	let db = conn.raw()?;
	let mut reals = RealText::new(db)?;
	let mut stmt = db.prepare(sql)?;
	let columns = stmt.column_count();
	let mut writer = csv::Writer::new(out, options);
	if options.header {
		writer.header(&stmt.column_names().collect::<Vec<_>>())?;
	}
	let mut rows = stmt.query([])?;
	let mut done: u64 = 0;
	while let Some(row) = rows.next()? {
		let mut cells = Vec::with_capacity(columns);
		for i in 0..columns {
			cells.push(column_bytes(row.get_ref(i)?, &mut reals)?);
		}
		writer.row(&cells)?;
		done += 1;
		if done.is_multiple_of(PROGRESS_EVERY) {
			report(progress, done, None)?;
		}
	}
	report(progress, done, None)?;
	tracing::debug!(rows = done, "export finished");
	Ok(done)
}

#[cfg(native)]
/// Writes the result of `sql` as JSON (DB4S `exportQueryJson`).
///
/// The output is an array of objects keyed by column name (keys sorted, a
/// repeated name keeps its last column, as DB4S's JSON library does); integers
/// and reals as numbers, text as strings, blobs as Base64, `NULL` as null.
/// Pretty printing indents by four. A result without rows is written `null`,
/// like DB4S. Returns the rows written.
pub fn export_json(
	conn: &Conn,
	sql: &str,
	out: &mut dyn Write,
	pretty: bool,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	let _span = tracing::debug_span!("sqlite.export", kind = "json").entered();
	conn.log().push(Source::App, sql);
	let db = conn.raw()?;
	let mut stmt = db.prepare(sql)?;
	let keys = json_keys(stmt.column_names());
	let mut rows = stmt.query([])?;
	let mut done: u64 = 0;
	let mut text = String::new();
	while let Some(row) = rows.next()? {
		json_object(&mut text, &keys, pretty, done, |i| Ok(row.get_ref(i)?))?;
		out.write_all(text.as_bytes())?;
		done += 1;
		if done.is_multiple_of(PROGRESS_EVERY) {
			report(progress, done, None)?;
		}
	}
	json_end(out, done, pretty)?;
	report(progress, done, None)?;
	tracing::debug!(rows = done, "export finished");
	Ok(done)
}

#[cfg(native)]
/// Writes fixed result rows (`columns` names them) as CSV, exactly as
/// [`export_csv`] writes a query's result: for rows that can't be fetched
/// again (Execute's `RETURNING` results). Returns the rows written.
pub fn export_rows_csv(
	conn: &Conn,
	columns: &[String],
	rows: &[Vec<Value>],
	out: &mut dyn Write,
	options: &CsvOptions,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	let _span = tracing::debug_span!("sqlite.export", kind = "csv", held = rows.len()).entered();
	let mut reals = RealText::new(conn.raw()?)?;
	let mut writer = csv::Writer::new(out, options);
	if options.header {
		let names: Vec<&str> = columns.iter().map(String::as_str).collect();
		writer.header(&names)?;
	}
	let mut done: u64 = 0;
	for row in rows {
		let mut cells = Vec::with_capacity(columns.len());
		for i in 0..columns.len() {
			cells.push(column_bytes(value_ref(row.get(i)), &mut reals)?);
		}
		writer.row(&cells)?;
		done += 1;
		if done.is_multiple_of(PROGRESS_EVERY) {
			report(progress, done, None)?;
		}
	}
	report(progress, done, None)?;
	tracing::debug!(rows = done, "export finished");
	Ok(done)
}

#[cfg(native)]
/// Writes fixed result rows as JSON, exactly as [`export_json`] writes a
/// query's result. Returns the rows written.
pub fn export_rows_json(
	columns: &[String],
	rows: &[Vec<Value>],
	out: &mut dyn Write,
	pretty: bool,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	let _span = tracing::debug_span!("sqlite.export", kind = "json", held = rows.len()).entered();
	let keys = json_keys(columns.iter().map(String::as_str));
	let mut done: u64 = 0;
	let mut text = String::new();
	for row in rows {
		json_object(&mut text, &keys, pretty, done, |i| Ok(value_ref(row.get(i))))?;
		out.write_all(text.as_bytes())?;
		done += 1;
		if done.is_multiple_of(PROGRESS_EVERY) {
			report(progress, done, None)?;
		}
	}
	json_end(out, done, pretty)?;
	report(progress, done, None)?;
	tracing::debug!(rows = done, "export finished");
	Ok(done)
}

#[cfg(native)]
/// A held value as SQLite would hand it over (a missing cell is `NULL`).
fn value_ref(value: Option<&Value>) -> ValueRef<'_> {
	match value {
		None | Some(Value::Null) => ValueRef::Null,
		Some(Value::Integer(i)) => ValueRef::Integer(*i),
		Some(Value::Real(f)) => ValueRef::Real(*f),
		Some(Value::Text(s)) => ValueRef::Text(s.as_bytes()),
		Some(Value::Blob(b)) => ValueRef::Blob(b),
	}
}

#[cfg(native)]
/// JSON's keys in order, each with the column it takes its value from (a
/// repeated name keeps its last column).
fn json_keys<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, usize)> {
	let mut keys: BTreeMap<String, usize> = BTreeMap::new();
	for (i, name) in names.enumerate() {
		keys.insert(name.to_owned(), i);
	}
	keys.into_iter().collect()
}

#[cfg(native)]
/// Puts row number `done`'s JSON object, with its separator, in `text`;
/// `value(i)` is column `i`'s value.
fn json_object<'v>(
	text: &mut String,
	keys: &[(String, usize)],
	pretty: bool,
	done: u64,
	value: impl Fn(usize) -> Result<ValueRef<'v>>,
) -> Result<()> {
	text.clear();
	text.push_str(match (done, pretty) {
		(0, true) => "[\n    {",
		(0, false) => "[{",
		(_, true) => ",\n    {",
		(_, false) => ",{",
	});
	for (k, (key, column)) in keys.iter().enumerate() {
		if k > 0 {
			text.push(',');
		}
		if pretty {
			text.push_str("\n        ");
		}
		json_string(text, key);
		text.push_str(if pretty { ": " } else { ":" });
		match value(*column)? {
			ValueRef::Null => text.push_str("null"),
			ValueRef::Integer(i) => text.push_str(i.format_into(&mut std::fmt::NumBuffer::new())),
			ValueRef::Real(f) => text.push_str(&json_number(f)),
			ValueRef::Text(bytes) => json_string(text, &String::from_utf8_lossy(bytes)),
			ValueRef::Blob(bytes) => {
				json_string(text, &STANDARD.encode(bytes));
			},
		}
	}
	text.push_str(if pretty { "\n    }" } else { "}" });
	Ok(())
}

#[cfg(native)]
/// Closes the JSON array of `done` rows (`null` for none, like DB4S).
fn json_end(out: &mut dyn Write, done: u64, pretty: bool) -> Result<()> {
	let tail: &[u8] = match (done, pretty) {
		(0, _) => b"null",
		(_, true) => b"\n]",
		(_, false) => b"]",
	};
	out.write_all(tail)?;
	Ok(())
}

#[cfg(native)]
/// A JSON string literal as `nlohmann::json` writes it: `"`, `\` and
/// control characters escaped (`\u00xx` lowercase), everything else as is.
fn json_string(out: &mut String, text: &str) {
	out.push('"');
	for c in text.chars() {
		match c {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			'\u{8}' => out.push_str("\\b"),
			'\u{c}' => out.push_str("\\f"),
			'\n' => out.push_str("\\n"),
			'\r' => out.push_str("\\r"),
			'\t' => out.push_str("\\t"),
			c if u32::from(c) < 0x20 => {
				let _ = write!(out, "\\u{:04x}", u32::from(c));
			},
			c => out.push(c),
		}
	}
	out.push('"');
}

#[cfg(native)]
/// A double as `nlohmann::json` writes it: shortest round-trip digits,
/// plain notation for decimal exponents in (-4, 15] with a `.0` on whole
/// numbers, else `d.ddde+XX`; non-finite values are `null`.
fn json_number(value: f64) -> String {
	if !value.is_finite() {
		return String::from("null");
	}
	let sign = if value.is_sign_negative() { "-" } else { "" };
	if value == 0.0 {
		return format!("{sign}0.0");
	}
	// `{:e}` gives the shortest digits: `d.ddde<exp>`.
	let sci = format!("{:e}", value.abs());
	let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
	let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
	let exp: i64 = exp.parse().unwrap_or(0);
	let k = i64::try_from(digits.len()).unwrap_or(1);
	// The decimal point sits after `n` digits.
	let n = exp + 1;
	let body = if k <= n && n <= 15 {
		format!("{digits}{}.0", "0".repeat(usize::try_from(n - k).unwrap_or(0)))
	} else if 0 < n && n <= 15 {
		let at = usize::try_from(n).unwrap_or(0);
		format!("{}.{}", &digits[..at], &digits[at..])
	} else if -4 < n && n <= 0 {
		format!("0.{}{digits}", "0".repeat(usize::try_from(-n).unwrap_or(0)))
	} else {
		let e = n - 1;
		let mantissa = if digits.len() == 1 {
			digits
		} else {
			format!("{}.{}", &digits[..1], &digits[1..])
		};
		format!("{mantissa}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
	};
	format!("{sign}{body}")
}

/// What a SQL dump contains (DB4S Export SQL "Export").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DumpWhat {
	/// Schema and data.
	#[default]
	Everything,
	/// `CREATE` statements only.
	SchemaOnly,
	/// `INSERT` statements only.
	DataOnly,
}

/// Every option of Export SQL (defaults as DB4S's settings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DumpOptions {
	/// The tables of `main` to dump, by name. Views, indices and triggers
	/// come along: views always, indices and triggers when their table is
	/// listed.
	pub tables:                 Vec<String>,
	/// Schema, data or both.
	pub what:                   DumpWhat,
	/// `INSERT INTO "t" ("a","b") VALUES …` instead of `INSERT INTO "t"
	/// VALUES …`.
	pub column_names_in_insert: bool,
	/// One `INSERT` per table with every row as a `VALUES` tuple.
	pub multi_row_insert:       bool,
	/// Write the `CREATE` statements as SQLite stored them instead of
	/// regenerating them.
	pub keep_original_create:   bool,
	/// Keep existing objects when the dump runs (`CREATE … IF NOT EXISTS`)
	/// instead of dropping them first (DB4S's default).
	pub keep_old_schema:        bool,
}

impl Default for DumpOptions {
	fn default() -> Self {
		Self {
			tables:                 Vec::new(),
			what:                   DumpWhat::Everything,
			column_names_in_insert: false,
			multi_row_insert:       false,
			keep_original_create:   false,
			keep_old_schema:        true,
		}
	}
}

#[cfg(native)]
/// A value as a literal in a dump (DB4S `dump`): blobs `X'hex'`
/// (lowercase), text quoted when printable else as a blob, reals as
/// SQLite prints them (`'Inf'` quoted), integers bare, `NULL`.
fn dump_literal(value: ValueRef<'_>, reals: &mut RealText<'_>) -> Result<String> {
	Ok(match value {
		ValueRef::Null => String::from("NULL"),
		ValueRef::Integer(i) => i.to_string(),
		ValueRef::Real(f) => {
			let text = reals.text(f)?;
			if text.contains("Inf") {
				format!("'{text}'")
			} else {
				text
			}
		},
		ValueRef::Text(bytes) if csv::is_text_only(bytes) => {
			ident::string(&String::from_utf8_lossy(bytes))
		},
		ValueRef::Text(bytes) | ValueRef::Blob(bytes) => hex_literal(bytes),
	})
}

#[cfg(native)]
fn hex_literal(bytes: &[u8]) -> String {
	let mut out = String::with_capacity(bytes.len() * 2 + 3);
	out.push_str("X'");
	hex::encode_into(bytes, &mut out);
	out.push('\'');
	out
}

#[cfg(native)]
/// `statement` turned into `CREATE TABLE IF NOT EXISTS` / `CREATE VIRTUAL
/// TABLE IF NOT EXISTS` (DB4S's rewrite of original `CREATE` text).
fn if_not_exists(statement: &str) -> String {
	const VIRTUAL: &str = "CREATE VIRTUAL TABLE";
	const PLAIN: &str = "CREATE TABLE";
	let starts = |prefix: &str| {
		statement
			.get(..prefix.len())
			.is_some_and(|s| s.eq_ignore_ascii_case(prefix))
	};
	if starts(VIRTUAL) {
		format!("CREATE VIRTUAL TABLE IF NOT EXISTS{}", &statement[VIRTUAL.len()..])
	} else if starts(PLAIN) {
		format!("CREATE TABLE IF NOT EXISTS{}", &statement[PLAIN.len()..])
	} else {
		statement.to_owned()
	}
}

#[cfg(native)]
/// Dumps tables of `main` as SQL (DB4S `DBBrowserDB::dump`).
///
/// Writes `BEGIN
/// TRANSACTION;`, every selected table's `CREATE` (after a `DROP TABLE IF
/// EXISTS` unless the old schema is kept), their rows as `INSERT`s
/// (generated columns left out), then views, indices and triggers, and
/// `COMMIT;`. Internal `sqlite_*` tables are never dumped. `progress`
/// counts rows out of all selected tables' rows.
pub fn dump(
	conn: &Conn,
	options: &DumpOptions,
	out: &mut dyn Write,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<()> {
	let _span =
		tracing::debug_span!("sqlite.export", kind = "sql", tables = options.tables.len()).entered();
	let db = conn.raw()?;
	let empty = crate::sqlite::schema::Objects::default();
	let objects = conn.schema().objects("main").unwrap_or(&empty);
	let selected = |name: &str| options.tables.iter().any(|t| t == name);
	let tables: Vec<&crate::sqlite::schema::Table> = objects
		.tables
		.values()
		.filter(|t| {
			let internal = t
				.name
				.get(..7)
				.is_some_and(|p| p.eq_ignore_ascii_case("sqlite_"));
			!internal && selected(&t.name)
		})
		.collect();

	let mut total = 0;
	for table in &tables {
		let sql = format!("SELECT COUNT(*) FROM {};", ObjectId::main(table.name.clone()).qualified());
		conn.log().push(Source::App, sql.as_str());
		let count = db.query_row(&sql, [], |row| row.get::<_, i64>(0))?;
		total += u64::try_from(count).unwrap_or(0);
	}
	let total = Some(total);
	report(progress, 0, total)?;

	let schema = matches!(options.what, DumpWhat::Everything | DumpWhat::SchemaOnly);
	let data = matches!(options.what, DumpWhat::Everything | DumpWhat::DataOnly);
	let create = if options.keep_old_schema {
		Create::IfNotExists
	} else {
		Create::Plain
	};

	out.write_all(b"BEGIN TRANSACTION;\n")?;

	if schema {
		for table in &tables {
			if !options.keep_old_schema {
				writeln!(out, "DROP TABLE IF EXISTS {};", ident::quote(&table.name))?;
			}
			if table.fully_parsed && !options.keep_original_create {
				writeln!(out, "{}", table.sql("main", create))?;
			} else if options.keep_old_schema {
				writeln!(out, "{};", if_not_exists(&table.original_sql))?;
			} else {
				writeln!(out, "{};", table.original_sql)?;
			}
		}
	}

	if data {
		let mut reals = RealText::new(db)?;
		let mut done: u64 = 0;
		for table in &tables {
			let generated = table.fields.iter().any(|f| f.generated.is_some());
			let columns: Vec<&str> = table
				.fields
				.iter()
				.filter(|f| !generated || f.generated.is_none())
				.map(|f| f.name.as_str())
				.collect();
			let quoted_columns = columns
				.iter()
				.map(|c| ident::quote(c))
				.collect::<Vec<_>>()
				.join(",");
			let name = ident::quote(&table.name);
			let sql = if generated {
				format!("SELECT {quoted_columns} FROM {name}")
			} else {
				format!("SELECT * FROM {name}")
			};
			conn.log().push(Source::App, sql.as_str());
			let mut stmt = db.prepare(&sql)?;
			let count = stmt.column_count();
			let mut rows = stmt.query([])?;
			let line_end = if options.multi_row_insert {
				"),\n"
			} else {
				");\n"
			};
			let mut written = 0;
			while let Some(row) = rows.next()? {
				if written > 0 {
					out.write_all(line_end.as_bytes())?;
				}
				if !options.multi_row_insert || written == 0 {
					write!(out, "INSERT INTO {name}")?;
					if options.column_names_in_insert {
						write!(out, " ({quoted_columns})")?;
					}
					out.write_all(b" VALUES (")?;
				} else {
					out.write_all(b" (")?;
				}
				for i in 0..count {
					if i > 0 {
						out.write_all(b",")?;
					}
					out.write_all(dump_literal(row.get_ref(i)?, &mut reals)?.as_bytes())?;
				}
				written += 1;
				done += 1;
				if done.is_multiple_of(PROGRESS_EVERY) {
					report(progress, done, total)?;
				}
			}
			if written > 0 {
				out.write_all(b");\n")?;
			}
		}
		report(progress, done, total)?;
	}

	if schema {
		let based_ok = |table: &str| table.is_empty() || selected(table);
		for view in objects
			.views
			.values()
			.filter(|v| !v.original_sql.is_empty())
		{
			if !options.keep_old_schema {
				writeln!(out, "DROP VIEW IF EXISTS {};", ident::quote(&view.name))?;
			}
			writeln!(out, "{};", view.sql())?;
		}
		for index in objects
			.indices
			.values()
			.filter(|i| !i.original_sql.is_empty() && based_ok(&i.table))
		{
			if !options.keep_old_schema {
				writeln!(out, "DROP INDEX IF EXISTS {};", ident::quote(&index.name))?;
			}
			if index.fully_parsed && !options.keep_original_create {
				writeln!(out, "{}", index.sql("main", create))?;
			} else {
				writeln!(out, "{};", index.original_sql)?;
			}
		}
		for trigger in objects
			.triggers
			.values()
			.filter(|t| !t.original_sql.is_empty() && based_ok(&t.table))
		{
			if !options.keep_old_schema {
				writeln!(out, "DROP TRIGGER IF EXISTS {};", ident::quote(&trigger.name))?;
			}
			writeln!(out, "{};", trigger.sql())?;
		}
	}

	out.write_all(b"COMMIT;\n")?;
	tracing::debug!(tables = tables.len(), "dump finished");
	Ok(())
}

#[cfg(native)]
/// Writes `path` through a temporary sibling renamed into place on
/// success and removed on failure (DB4S `QSaveFile`; a canceled dump
/// leaves no file).
pub fn write_file<T>(path: &Path, write: impl FnOnce(&mut dyn Write) -> Result<T>) -> Result<T> {
	let name = path
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	let partial = path.with_file_name(format!(".{name}.partial"));
	let result = (|| {
		let mut out = BufWriter::new(fs::File::create(&partial)?);
		let value = write(&mut out)?;
		let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
		stencil_os::fs::sync(&file)?;
		fs::rename(&partial, path)?;
		Ok(value)
	})();
	if result.is_err() {
		let _ = fs::remove_file(&partial);
	}
	result
}

#[cfg(native)]
/// [`dump`] into the file at `path`.
pub fn dump_to_file(
	conn: &Conn,
	options: &DumpOptions,
	path: &Path,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<()> {
	write_file(path, |out| dump(conn, options, out, progress))
}

/// A data export format with its options.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataFormat {
	/// CSV.
	Csv(CsvOptions),
	/// JSON, pretty-printed or compact.
	Json {
		/// Indent by four (DB4S's default).
		pretty: bool,
	},
}

impl DataFormat {
	/// The default file extension, with its dot.
	pub const fn extension(&self) -> &'static str {
		match self {
			Self::Csv(_) => ".csv",
			Self::Json { .. } => ".json",
		}
	}
}

/// The query DB4S exports a table or view with: `SELECT * FROM
/// "schema"."name";`.
pub fn table_query(table: &ObjectId) -> String {
	format!("SELECT * FROM {};", table.qualified())
}

/// The file name DB4S proposes for exporting `table`: its display name
/// (`t`, `aux.t`) and the format's extension. Several tables go into one
/// directory under these names.
pub fn file_name(table: &ObjectId, format: &DataFormat) -> String {
	format!("{table}{}", format.extension())
}

#[cfg(native)]
/// Exports the result of `sql` into `path` in `format`; returns the rows
/// written.
pub fn export_to_file(
	conn: &Conn,
	sql: &str,
	path: &Path,
	format: &DataFormat,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	write_file(path, |out| match format {
		DataFormat::Csv(options) => export_csv(conn, sql, out, options, progress),
		DataFormat::Json { pretty } => export_json(conn, sql, out, *pretty, progress),
	})
}

#[cfg(native)]
/// Exports fixed result rows (`columns` names them) into `path` in
/// `format`, as [`export_to_file`] exports a query's; returns the rows
/// written.
pub fn export_rows_to_file(
	conn: &Conn,
	columns: &[String],
	rows: &[Vec<Value>],
	path: &Path,
	format: &DataFormat,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<u64> {
	write_file(path, |out| match format {
		DataFormat::Csv(options) => export_rows_csv(conn, columns, rows, out, options, progress),
		DataFormat::Json { pretty } => export_rows_json(columns, rows, out, *pretty, progress),
	})
}

/// One table's export result.
#[derive(Debug)]
pub struct TableExport {
	/// The table.
	pub table:  ObjectId,
	/// Where it went.
	pub path:   PathBuf,
	/// Rows written, or why it failed.
	pub result: Result<u64>,
}

#[cfg(native)]
/// Exports each table to its own file (DB4S's multi-table Export CSV / JSON).
///
/// `files` pairs each table with its path ([`file_name`] in the
/// chosen directory). Failures don't stop the others ("Export finished
/// with errors."); a cancel does, and the remaining tables are left out.
pub fn export_tables(
	conn: &Conn,
	files: &[(ObjectId, PathBuf)],
	format: &DataFormat,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Vec<TableExport> {
	let mut results = Vec::with_capacity(files.len());
	for (table, path) in files {
		let result = export_to_file(conn, &table_query(table), path, format, progress);
		let canceled = matches!(result, Err(Error::Interrupted));
		results.push(TableExport { table: table.clone(), path: path.clone(), result });
		if canceled {
			break;
		}
	}
	results
}

#[cfg(test)]
mod tests {
	use super::{
		DataFormat, DumpOptions, DumpWhat, dump, dump_to_file, export_csv, export_json,
		export_rows_csv, export_rows_json, export_tables, file_name, json_number,
	};
	use crate::{
		csv::CsvOptions,
		sqlite::{
			ObjectId,
			conn::{Conn, OpenOptions, Source, Target},
		},
	};

	fn fixture() -> Conn {
		let mut conn = Conn::new();
		conn.open(Target::Memory, &OpenOptions::default()).unwrap();
		conn
			.execute_clean(
				"CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT, score REAL, data BLOB);
			INSERT INTO t VALUES(1, 'ann', 1.5, NULL);
			INSERT INTO t VALUES(2, 'b,\"o\"b', 2.0, X'00FF');
			INSERT INTO t VALUES(3, 'line
break', 1e300 * 1e300, 'text blob');
			CREATE TABLE g(a INTEGER, b INTEGER GENERATED ALWAYS AS (a * 2) VIRTUAL);
			INSERT INTO g(a) VALUES(4);
			CREATE INDEX t_name ON t(name);
			CREATE VIEW v AS SELECT name FROM t;
			CREATE TRIGGER tr AFTER INSERT ON g BEGIN SELECT 1; END;",
				Source::App,
			)
			.unwrap();
		conn.reload_schema().unwrap();
		conn
	}

	fn csv(conn: &Conn, sql: &str, options: &CsvOptions) -> String {
		let mut out = Vec::new();
		export_csv(conn, sql, &mut out, options, &mut |_| true).unwrap();
		String::from_utf8(out).unwrap()
	}

	fn json(conn: &Conn, sql: &str, pretty: bool) -> String {
		let mut out = Vec::new();
		export_json(conn, sql, &mut out, pretty, &mut |_| true).unwrap();
		String::from_utf8(out).unwrap()
	}

	fn dumped(conn: &Conn, options: &DumpOptions) -> String {
		let mut out = Vec::new();
		dump(conn, options, &mut out, &mut |_| true).unwrap();
		String::from_utf8(out).unwrap()
	}

	#[test]
	fn csv_golden() {
		let conn = fixture();
		let options = CsvOptions { newline: "\r\n".into(), ..CsvOptions::default() };
		assert_eq!(
			csv(&conn, "SELECT * FROM t", &options),
			"id,name,score,data\r\n1,ann,1.5,\r\n2,\"b,\"\"o\"\"b\",2.0,AP8=\r\n3,\"line\nbreak\",\
			 Inf,text blob\r\n"
		);
		let options = CsvOptions {
			header:    false,
			separator: Some('\t'),
			quote:     None,
			newline:   "\n".into(),
		};
		assert_eq!(
			csv(&conn, "SELECT id, name FROM t", &options),
			"1\tann\n2\tb,\"o\"b\n3\t\"line\nbreak\"\n"
		);
	}

	#[test]
	fn json_golden() {
		let conn = fixture();
		assert_eq!(
			json(&conn, "SELECT id, name AS a, score, data FROM t WHERE id < 3", false),
			r#"[{"a":"ann","data":null,"id":1,"score":1.5},{"a":"b,\"o\"b","data":"AP8=","id":2,"score":2.0}]"#
		);
		assert_eq!(
			json(&conn, "SELECT 1 AS x, 'é\n' AS y", true),
			"[\n    {\n        \"x\": 1,\n        \"y\": \"é\\n\"\n    }\n]"
		);
		assert_eq!(json(&conn, "SELECT * FROM t WHERE 0", true), "null");
	}

	/// Held rows export byte-identically to the query they came from.
	#[test]
	fn held_rows_export_like_their_query() {
		let conn = fixture();
		let sql = "SELECT id, name AS id, score, data FROM t";
		let db = conn.raw().unwrap();
		let mut stmt = db.prepare(sql).unwrap();
		let columns: Vec<String> = stmt.column_names().map(String::from).collect();
		let rows: Vec<Vec<crate::sqlite::Value>> = stmt
			.query_map([], |row| {
				(0..4)
					.map(|i| {
						row.get_ref(i)
							.map(|v| crate::sqlite::Value::from_ref(v, None))
					})
					.collect()
			})
			.unwrap()
			.map(Result::unwrap)
			.collect();
		for options in [CsvOptions::default(), CsvOptions {
			header: false,
			separator: Some(';'),
			..CsvOptions::default()
		}] {
			let mut out = Vec::new();
			export_rows_csv(&conn, &columns, &rows, &mut out, &options, &mut |_| true).unwrap();
			assert_eq!(String::from_utf8(out).unwrap(), csv(&conn, sql, &options));
		}
		for pretty in [false, true] {
			let mut out = Vec::new();
			export_rows_json(&columns, &rows, &mut out, pretty, &mut |_| true).unwrap();
			assert_eq!(String::from_utf8(out).unwrap(), json(&conn, sql, pretty));
		}
		let mut out = Vec::new();
		export_rows_json(&columns, &[], &mut out, false, &mut |_| true).unwrap();
		assert_eq!(out, b"null");
	}

	#[test]
	fn json_numbers_like_nlohmann() {
		assert_eq!(json_number(1.0), "1.0");
		assert_eq!(json_number(-0.5), "-0.5");
		assert_eq!(json_number(0.1 + 0.2), "0.30000000000000004");
		assert_eq!(json_number(1e14), "100000000000000.0");
		assert_eq!(json_number(1e15), "1e+15");
		assert_eq!(json_number(1.5e-7), "1.5e-07");
		assert_eq!(json_number(0.001), "0.001");
		assert_eq!(json_number(123.456), "123.456");
		assert_eq!(json_number(f64::INFINITY), "null");
		assert_eq!(json_number(1.5e300), "1.5e+300");
	}

	#[test]
	fn dump_everything_golden() {
		let conn = fixture();
		let options = DumpOptions {
			tables: vec!["t".into(), "g".into()],
			keep_old_schema: false,
			keep_original_create: true,
			..DumpOptions::default()
		};
		assert_eq!(
			dumped(&conn, &options),
			"BEGIN TRANSACTION;
DROP TABLE IF EXISTS \"g\";
CREATE TABLE g(a INTEGER, b INTEGER GENERATED ALWAYS AS (a * 2) VIRTUAL);
DROP TABLE IF EXISTS \"t\";
CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT, score REAL, data BLOB);
INSERT INTO \"g\" VALUES (4);
INSERT INTO \"t\" VALUES (1,'ann',1.5,NULL);
INSERT INTO \"t\" VALUES (2,'b,\"o\"b',2.0,X'00ff');
INSERT INTO \"t\" VALUES (3,'line
break','Inf','text blob');
DROP VIEW IF EXISTS \"v\";
CREATE VIEW v AS SELECT name FROM t;
DROP INDEX IF EXISTS \"t_name\";
CREATE INDEX t_name ON t(name);
DROP TRIGGER IF EXISTS \"tr\";
CREATE TRIGGER tr AFTER INSERT ON g BEGIN SELECT 1; END;
COMMIT;
"
		);
	}

	#[test]
	fn dump_data_multi_row_with_names_and_old_schema_kept() {
		let conn = fixture();
		let options = DumpOptions {
			tables: vec!["t".into()],
			what: DumpWhat::DataOnly,
			column_names_in_insert: true,
			multi_row_insert: true,
			..DumpOptions::default()
		};
		assert_eq!(
			dumped(&conn, &options),
			"BEGIN TRANSACTION;
INSERT INTO \"t\" (\"id\",\"name\",\"score\",\"data\") VALUES (1,'ann',1.5,NULL),
 (2,'b,\"o\"b',2.0,X'00ff'),
 (3,'line
break','Inf','text blob');
COMMIT;
"
		);
		let schema = DumpOptions {
			tables: vec!["t".into()],
			what: DumpWhat::SchemaOnly,
			keep_original_create: true,
			..DumpOptions::default()
		};
		let out = dumped(&conn, &schema);
		assert!(out.contains("\nCREATE TABLE IF NOT EXISTS t(id INTEGER PRIMARY KEY"), "{out}");
		assert!(!out.contains("DROP"), "{out}");
		assert!(!out.contains("TRIGGER"), "g's trigger is left out with g: {out}");
	}

	#[test]
	fn generated_columns_are_left_out_of_inserts() {
		let conn = fixture();
		let options = DumpOptions {
			tables: vec!["g".into()],
			what: DumpWhat::DataOnly,
			column_names_in_insert: true,
			..DumpOptions::default()
		};
		assert_eq!(
			dumped(&conn, &options),
			"BEGIN TRANSACTION;\nINSERT INTO \"g\" (\"a\") VALUES (4);\nCOMMIT;\n"
		);
	}

	#[test]
	fn canceled_dump_leaves_no_file_and_tables_export_one_file_each() {
		let conn = fixture();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("out.sql");
		let options = DumpOptions { tables: vec!["t".into()], ..DumpOptions::default() };
		let err = dump_to_file(&conn, &options, &path, &mut |_| false).unwrap_err();
		assert!(matches!(err, crate::sqlite::Error::Interrupted));
		assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

		let format = DataFormat::Json { pretty: false };
		let files: Vec<(ObjectId, std::path::PathBuf)> = ["g", "missing"]
			.iter()
			.map(|t| {
				let id = ObjectId::main(*t);
				let path = dir.path().join(file_name(&id, &format));
				(id, path)
			})
			.collect();
		let results = export_tables(&conn, &files, &format, &mut |_| true);
		assert_eq!(results.len(), 2);
		assert_eq!(*results[0].result.as_ref().unwrap(), 1);
		assert!(results[1].result.is_err());
		assert_eq!(std::fs::read_to_string(dir.path().join("g.json")).unwrap(), r#"[{"a":4,"b":8}]"#);
		assert!(!dir.path().join("missing.json").exists());
	}
}
