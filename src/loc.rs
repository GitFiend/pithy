//! `pithy loc`: how many lines of code, comment and blank a project has, in
//! Pithy and in C, with those of its tests apart.
//!
//! Nothing is parsed, so a file with errors is counted like any other.

use std::fs;
use std::ops::AddAssign;
use std::path::Path;

use crate::copies::grouped;

/// The lines of one file, or of several.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lines {
  /// Those with any code, whether or not a comment follows it.
  pub code: u64,
  /// Those with only a comment.
  pub comments: u64,
  pub blank: u64,
}

impl Lines {
  /// Counts Pithy. A line can be told by itself, as no comment or string
  /// goes on past the end of its line.
  pub fn of_pithy(text: &str) -> Lines {
    let mut lines = Lines::default();
    for line in text.lines().map(str::trim) {
      if line.is_empty() {
        lines.blank += 1;
      } else if line.starts_with("//") {
        lines.comments += 1;
      } else {
        lines.code += 1;
      }
    }
    lines
  }

  /// Counts C, where a block comment can go on for several lines, and so
  /// can a string or a `//` comment whose line ends in a backslash.
  pub fn of_c(text: &str) -> Lines {
    #[derive(PartialEq)]
    enum In {
      Code,
      LineComment,
      BlockComment,
      /// A string or a character, by the quote that ends it.
      Quote(u8),
    }
    let mut lines = Lines::default();
    let mut state = In::Code;
    for line in text.lines() {
      let b = line.as_bytes();
      let mut code = false;
      let mut i = 0;
      while i < b.len() {
        let rest = &b[i..];
        let mut len = 1;
        match state {
          In::LineComment => break,
          In::BlockComment if rest.starts_with(b"*/") => {
            state = In::Code;
            len = 2;
          }
          In::BlockComment => {}
          In::Quote(quote) => {
            code = true;
            if b[i] == b'\\' {
              len = 2;
            } else if b[i] == quote {
              state = In::Code;
            }
          }
          In::Code if rest.starts_with(b"//") => state = In::LineComment,
          In::Code if rest.starts_with(b"/*") => {
            state = In::BlockComment;
            len = 2;
          }
          In::Code => {
            code |= !b[i].is_ascii_whitespace();
            if matches!(b[i], b'"' | b'\'') {
              state = In::Quote(b[i]);
            }
          }
        }
        i += len;
      }
      if code {
        lines.code += 1;
      } else if line.trim().is_empty() {
        lines.blank += 1;
      } else {
        lines.comments += 1;
      }
      if state != In::BlockComment && !line.ends_with('\\') {
        state = In::Code;
      }
    }
    lines
  }

  pub fn total(&self) -> u64 {
    self.code + self.comments + self.blank
  }
}

impl AddAssign for Lines {
  fn add_assign(&mut self, other: Lines) {
    self.code += other.code;
    self.comments += other.comments;
    self.blank += other.blank;
  }
}

pub struct File {
  /// The file's path, as messages show it.
  pub name: String,
  pub is_c: bool,
  pub is_test: bool,
  pub lines: Lines,
}

/// Counts a file, or the Pithy and C files of every package in a directory
/// and below it, those for other operating systems included.
pub fn count(input: &Path) -> Result<Vec<File>, String> {
  (crate::package_files(input, &["pithy", "c", "h"])?.iter())
    .map(|path| {
      let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
      // C is not always UTF-8, and which characters it has does not matter.
      let text = String::from_utf8_lossy(&bytes);
      let is_c = path.extension().is_some_and(|e| e == "c" || e == "h");
      Ok(File {
        name: crate::shown(path),
        is_c,
        is_test: crate::is_for_tests(path),
        lines: match is_c {
          true => Lines::of_c(&text),
          false => Lines::of_pithy(&text),
        },
      })
    })
    .collect()
}

/// The counts as a table, with a row for each kind of file there is. With
/// `by_file`, the files come first, those with the most code at the top.
pub fn table(files: &[File], by_file: bool) -> String {
  let sum = |name: &str, wanted: &dyn Fn(&File) -> bool| {
    let mut lines = Lines::default();
    let mut count = 0;
    for f in files.iter().filter(|f| wanted(f)) {
      lines += f.lines;
      count += 1;
    }
    (count > 0).then(|| row(name, Some(count), &lines))
  };
  // The parts of the table, with a rule between each and the next.
  let mut parts = vec![vec![
    ["", "Files", "Code", "Comments", "Blank", "Total"].map(String::from),
  ]];
  if by_file {
    let mut sorted: Vec<&File> = files.iter().collect();
    sorted.sort_by(|a, b| (b.lines.code, &a.name).cmp(&(a.lines.code, &b.name)));
    parts.push(
      (sorted.iter())
        .map(|f| row(&f.name, None, &f.lines))
        .collect(),
    );
  }
  let kinds = [
    ("Pithy", false, false),
    ("Pithy tests", false, true),
    ("C", true, false),
    ("C tests", true, true),
  ];
  parts.push(
    (kinds.iter())
      .filter_map(|&(name, c, test)| sum(name, &|f| (f.is_c, f.is_test) == (c, test)))
      .collect(),
  );
  parts.push(sum("Total", &|_| true).into_iter().collect());

  let mut widths = [0; 6];
  for row in parts.iter().flatten() {
    for (width, cell) in widths.iter_mut().zip(row) {
      *width = cell.chars().count().max(*width);
    }
  }
  let rule = widths.map(|w| "-".repeat(w)).join("-|-") + "\n";
  let part = |rows: &Vec<[String; 6]>| -> String {
    (rows.iter())
      .map(|[name, numbers @ ..]| {
        let mut line = format!("{name:<w$}", w = widths[0]);
        for (cell, w) in numbers.iter().zip(&widths[1..]) {
          line += &format!(" | {cell:>w$}");
        }
        line + "\n"
      })
      .collect()
  };
  parts.iter().map(part).collect::<Vec<_>>().join(&rule)
}

fn row(name: &str, files: Option<u64>, lines: &Lines) -> [String; 6] {
  [
    name.to_string(),
    files.map(grouped).unwrap_or_default(),
    grouped(lines.code),
    grouped(lines.comments),
    grouped(lines.blank),
    grouped(lines.total()),
  ]
}
