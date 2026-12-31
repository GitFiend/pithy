//! Source spans and diagnostics.

use std::panic::Location;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
  pub start: u32,
  pub end: u32,
}

impl Span {
  pub fn to(self, other: Span) -> Span {
    Span {
      start: self.start,
      end: other.end,
    }
  }
}

#[derive(Clone, Debug)]
pub struct Diag {
  pub span: Span,
  pub msg: String,
  /// Where in the compiler the error was raised, which names the kind of
  /// error for the diagnostics log. Helpers that build a `Diag` for their
  /// caller are `#[track_caller]`, so this is the caller's line.
  pub origin: &'static Location<'static>,
}

impl Diag {
  #[track_caller]
  pub fn new(span: Span, msg: impl Into<String>) -> Diag {
    Diag {
      span,
      msg: msg.into(),
      origin: Location::caller(),
    }
  }

  /// The kind of error, as the diagnostics log names it: the compiler's
  /// source file and line that raised it, such as `sema/expr.rs:120`.
  pub fn id(&self) -> String {
    let file = self.origin.file();
    let file = file.strip_prefix("src/").unwrap_or(file);
    format!("{file}:{}", self.origin.line())
  }
}

/// A diagnostic placed in its file, for the diagnostics log.
#[derive(Clone, Debug)]
pub struct Record {
  pub id: String,
  pub file: String,
  /// 1-based.
  pub line: u32,
  /// 1-based, in bytes.
  pub col: u32,
  pub msg: String,
}

/// One source file, at its own range of offsets.
struct SourceFile {
  name: String,
  src: String,
  base: u32,
  line_starts: Vec<u32>,
}

/// Every file of a program, the prelude's first. Each file's spans start at
/// its own base, past the end of the file before it, so a span alone says
/// which file it is in.
pub struct SourceMap {
  files: Vec<SourceFile>,
}

/// A source location packed into one number for the generated C: the file's
/// index plus one in the bits above `LINE_BITS`, and the line below them.
/// Zero is code with no line, such as a derived `eq`.
pub const LINE_BITS: u32 = 20;
const MAX_FILES: usize = (1 << (31 - LINE_BITS)) - 1;

impl SourceMap {
  pub fn new() -> SourceMap {
    SourceMap { files: Vec::new() }
  }

  /// Adds a file and returns the offset its spans start at.
  pub fn add(&mut self, name: &str, src: &str) -> u32 {
    assert!(self.files.len() < MAX_FILES, "too many source files");
    let base = self.end() + 1;
    let mut line_starts = vec![0];
    for (i, b) in src.bytes().enumerate() {
      if b == b'\n' {
        line_starts.push(i as u32 + 1);
      }
    }
    self.files.push(SourceFile {
      name: name.to_string(),
      src: src.to_string(),
      base,
      line_starts,
    });
    base
  }

  /// The offset just past the last file.
  /// The source text a span covers.
  pub fn text(&self, span: Span) -> &str {
    let (_, f) = self.file(span.start);
    let start = (span.start - f.base) as usize;
    let end = ((span.end - f.base) as usize).min(f.src.len());
    &f.src[start..end.max(start)]
  }

  /// The name and text of the file an offset is in, and the offset within
  /// that text.
  pub fn locate(&self, offset: u32) -> (&str, &str, u32) {
    let (_, f) = self.file(offset);
    (&f.name, &f.src, offset.saturating_sub(f.base))
  }

  /// Where the file named `name` starts, and its text.
  pub fn by_name(&self, name: &str) -> Option<(u32, &str)> {
    let f = self.files.iter().find(|f| f.name == name)?;
    Some((f.base, &f.src))
  }

  /// Where the last file starts.
  pub fn last_start(&self) -> u32 {
    self.files.last().map_or(0, |f| f.base)
  }

  pub fn end(&self) -> u32 {
    self.files.last().map_or(0, |f| f.base + f.src.len() as u32)
  }

  pub fn names(&self) -> impl Iterator<Item = &str> {
    self.files.iter().map(|f| f.name.as_str())
  }

  fn file(&self, offset: u32) -> (usize, &SourceFile) {
    let i = self.file_index(offset);
    (i, &self.files[i])
  }

  /// The index of the file an offset is in.
  pub fn file_index(&self, offset: u32) -> usize {
    self
      .files
      .partition_point(|f| f.base <= offset)
      .saturating_sub(1)
  }

  /// The file and 1-based line of an offset, packed as `LINE_BITS` says.
  pub fn loc(&self, offset: u32) -> u32 {
    let (i, f) = self.file(offset);
    // An offset before the first file, as of a function the compiler made,
    // is on its first line.
    let line = f
      .line_starts
      .partition_point(|&s| s <= offset.saturating_sub(f.base)) as u32;
    ((i as u32 + 1) << LINE_BITS) | line.min((1 << LINE_BITS) - 1)
  }

  /// The file and 1-based line of an offset, as `file:line`.
  pub fn file_line(&self, offset: u32) -> String {
    let line = self.loc(offset) & ((1 << LINE_BITS) - 1);
    format!("{}:{line}", self.file(offset).1.name)
  }

  pub fn record(&self, d: &Diag) -> Record {
    let (_, f) = self.file(d.span.start);
    let start = (d.span.start - f.base) as usize;
    let line = f.line_starts.partition_point(|&s| s as usize <= start);
    let line_start = f.line_starts[line - 1] as usize;
    Record {
      id: d.id(),
      file: f.name.clone(),
      line: line as u32,
      col: (start - line_start + 1) as u32,
      msg: d.msg.clone(),
    }
  }

  pub fn render(&self, d: &Diag) -> String {
    let (_, f) = self.file(d.span.start);
    let start = (d.span.start - f.base) as usize;
    let line = f.line_starts.partition_point(|&s| s as usize <= start);
    let line_start = f.line_starts[line - 1] as usize;
    let text = f.src[line_start..].lines().next().unwrap_or("");
    let col = start - line_start;
    let width = (d.span.end.saturating_sub(d.span.start) as usize)
      .min(text.len().saturating_sub(col))
      .max(1);
    // Keep tabs in the padding so the caret lines up under the source.
    let pad: String = text
      .bytes()
      .take(col)
      .map(|b| if b == b'\t' { '\t' } else { ' ' })
      .collect();
    format!(
      "{}:{}:{}: error: {}\n    {}\n    {}{}\n",
      f.name,
      line,
      col + 1,
      d.msg,
      text,
      pad,
      "^".repeat(width)
    )
  }
}

impl Default for SourceMap {
  fn default() -> Self {
    SourceMap::new()
  }
}
