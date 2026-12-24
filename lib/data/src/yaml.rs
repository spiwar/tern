//! YAML 1.2, read losslessly and edited by splices.
//!
//! The reader keeps every byte's place: block and flow collections, the
//! five scalar styles, comments, anchors (the value is read in place),
//! aliases ([`crate::Value::Other`] with tag `alias`), tags (core tags type
//! the value, others make [`crate::Value::Other`]) and several documents (a
//! stream). Collections nest at most 128 deep: a deeper one is skipped with
//! an error in [`crate::Tree::errors`]. The editor writes what it changes in
//! the style around it.

mod edit;
mod parse;
mod scalar;
#[cfg(test)]
mod tests;

use crate::{EditError, Op, Splice, Tree};

/// Parses `text` as YAML (several documents make a stream).
pub fn parse(text: &str) -> Tree {
	parse::parse(text).tree
}

/// The splices that carry out `op` (see [`crate::edit`]).
///
/// # Errors
///
/// As [`crate::edit`].
pub fn edit(tree: &Tree, text: &str, op: &Op<'_>) -> Result<Vec<Splice>, EditError> {
	edit::edit(tree, text, op)
}
