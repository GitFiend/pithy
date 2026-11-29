//! Hover, go to definition and find references, answered from what the
//! compiler says each name refers to.

use lsp_types::{Location, Position, Range, Url};
use pithy::Analysis;
use pithy::diag::Span;
use pithy::sema::{NameKind, NameUse};

use crate::convert::{self, Encoding};
use crate::state::full;
use crate::std_files;

/// The name at a position in the file the analysis names `file`.
pub fn name_at<'a>(
  a: &'a Analysis,
  file: &str,
  pos: Position,
  enc: Encoding,
) -> Option<&'a NameUse> {
  let (base, text) = a.sm.by_name(file)?;
  let at = base + convert::offset(text, pos, enc);
  // The cursor can also be just after the name.
  let covers = |u: &&NameUse, end_too: bool| {
    u.span.start <= at && (at < u.span.end || (end_too && at == u.span.end))
  };
  let narrowest = |end_too| {
    a.names
      .iter()
      .filter(|u| covers(u, end_too))
      .min_by_key(|u| u.span.end - u.span.start)
  };
  narrowest(false).or_else(|| narrowest(true))
}

/// What to show for a name: its type, or its declaration with the comment
/// above it.
pub fn hover(a: &Analysis, u: &NameUse) -> String {
  let (_, text, def) = a.sm.locate(u.def.start);
  let name = a.sm.text(u.def);
  let shown = match (u.kind, &u.ty) {
    (NameKind::Local, Some(ty)) => format!("{name}: {ty}"),
    (NameKind::Field, Some(ty)) => format!("{name}: {ty}"),
    _ => declaration(text, def as usize),
  };
  let mut out = format!("```pithy\n{shown}\n```");
  // A variable's comment is about the line it is declared on.
  if u.kind != NameKind::Local
    && let Some(comment) = comment_above(text, def as usize)
  {
    out.push_str("\n\n");
    out.push_str(&comment);
  }
  out
}

/// Where the name's declaration is.
pub fn definition(a: &Analysis, u: &NameUse, enc: Encoding) -> Option<Location> {
  location(a, u.def, enc)
}

/// Every name in the analysis that refers to the same declaration as `u`.
pub fn references(a: &Analysis, u: &NameUse, with_decl: bool, enc: Encoding) -> Vec<Location> {
  let mut found: Vec<&NameUse> = a
    .names
    .iter()
    .filter(|r| r.def == u.def && (with_decl || r.span != r.def))
    .collect();
  found.sort_by_key(|r| r.span.start);
  found
    .into_iter()
    .filter_map(|r| location(a, r.span, enc))
    .collect()
}

/// Where a span is. A file of the standard library is opened from where
/// `std_files` writes it.
fn location(a: &Analysis, span: Span, enc: Encoding) -> Option<Location> {
  let (name, text, start) = a.sm.locate(span.start);
  let path = match name.starts_with('<') {
    true => std_files::path(a, name)?,
    false => full(name),
  };
  let end = start + (span.end - span.start);
  Some(Location {
    uri: Url::from_file_path(path).ok()?,
    range: convert::range(text, start, end, enc),
  })
}

/// The declaration a name at byte `at` of `text` is in: its first line, and
/// the lines after it while brackets are open, without the `{` of a body.
fn declaration(text: &str, at: usize) -> String {
  let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
  let mut out = Vec::new();
  let mut depth = 0i32;
  for line in text[start..].lines() {
    let line = line.trim();
    for c in line.chars() {
      match c {
        '(' | '[' => depth += 1,
        ')' | ']' => depth -= 1,
        _ => {}
      }
    }
    out.push(line);
    if depth <= 0 {
      break;
    }
  }
  let joined = out.join("\n");
  joined
    .strip_suffix('{')
    .unwrap_or(&joined)
    .trim_end()
    .to_string()
}

/// The `//` comment on the lines right above the line at byte `at`, when
/// the declaration there starts the line: a field written on its struct's
/// line has no comment of its own.
fn comment_above(text: &str, at: usize) -> Option<String> {
  let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
  if text[start..at].contains(['{', '(', ',']) {
    return None;
  }
  let mut lines: Vec<&str> = text[..start]
    .lines()
    .rev()
    .map(str::trim)
    // An attribute on a line of its own, such as `@test`, sits between a
    // comment and its declaration. So do the other signatures of a group
    // of functions without bodies, which share the comment above them.
    .skip_while(|l| {
      let attr = l.starts_with('@') && l.split_whitespace().count() == 1;
      let signature = l.contains("fn ") && !l.starts_with("//") && !l.ends_with(['{', '}']);
      attr || signature
    })
    .map_while(|l| l.strip_prefix("//"))
    .map(|l| l.strip_prefix(' ').unwrap_or(l))
    .collect();
  lines.reverse();
  (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The range a name covers in its file, for the editor.
pub fn range_of(a: &Analysis, span: Span, enc: Encoding) -> Range {
  let (_, text, start) = a.sm.locate(span.start);
  convert::range(text, start, start + (span.end - span.start), enc)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn declarations_and_their_comments() {
    let text =
      "// Adds.\n// Twice.\n@inline\nfn add(a: i64,\n  b: i64): i64 {\n  return a + b\n}\n";
    let at = text.find("add").unwrap();
    assert_eq!(declaration(text, at), "fn add(a: i64,\nb: i64): i64");
    assert_eq!(comment_above(text, at).unwrap(), "Adds.\nTwice.");
    assert_eq!(comment_above(text, 0), None);
    let text = "// A point.\nstruct Point { x: i64 }\n";
    assert_eq!(comment_above(text, text.find('x').unwrap()), None);
    // A group of signatures shares the comment above it, but not the
    // comment of a function before it that has a body.
    let text = "// Text.\n@builtin fn str(x: i8): String\n@builtin fn str(x: i16): String\n";
    assert_eq!(
      comment_above(text, text.rfind("str").unwrap()).unwrap(),
      "Text."
    );
    let text = "// One.\nfn one() {\n}\nfn two() {}\n";
    assert_eq!(comment_above(text, text.find("two").unwrap()), None);
  }
}
