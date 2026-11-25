//! `pithy fmt`. The formatter is a Pithy program, `src/fmt/fmt.pithy`, which
//! is compiled the first time it is needed. Here are the files to format, and
//! the check that formatting one changes nothing but its white space.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs, process, thread};

use crate::diag::{Diag, SourceMap};
use crate::lexer::{self, Tok, Token};
use crate::{Package, Source, cc, link, parser, shown};

const FORMATTER: &str = include_str!("fmt/fmt.pithy");

/// What `fmt` did.
pub struct Report {
  /// The files that were not formatted, by name.
  pub changed: Vec<String>,
  /// Why files could not be formatted. The others still are.
  pub errors: Vec<String>,
}

/// Formats a file, or every `.pithy` file in a directory and below it. With
/// `check`, finds the files that would change, and leaves them as they are.
pub fn fmt(input: &Path, check: bool) -> Result<Report, String> {
  let mut paths = Vec::new();
  if input.is_dir() {
    find(input, &mut paths)?;
    if paths.is_empty() {
      return Err(format!("{} has no .pithy files", input.display()));
    }
  } else {
    paths.push(input.to_path_buf());
  }
  let formatter = Formatter::new(cache_dir().as_deref())?;
  let mut report = Report {
    changed: Vec::new(),
    errors: Vec::new(),
  };
  for path in paths {
    match fmt_file(&formatter, &path, check) {
      Ok(true) => report.changed.push(shown(&path)),
      Ok(false) => {}
      Err(msg) => report.errors.push(msg),
    }
  }
  Ok(report)
}

/// Whether the file was not formatted.
fn fmt_file(formatter: &Formatter, path: &Path, check: bool) -> Result<bool, String> {
  let text =
    fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
  let formatted = formatter.format(&shown(path), &text)?;
  if formatted == text {
    return Ok(false);
  }
  if !check {
    fs::write(path, formatted).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
  }
  Ok(true)
}

/// Adds the `.pithy` files in `dir` and below it, in name order. Hidden
/// directories and symbolic links are left out.
fn find(dir: &Path, paths: &mut Vec<PathBuf>) -> Result<(), String> {
  let fail = |e| format!("cannot read {}: {e}", dir.display());
  let mut entries = fs::read_dir(dir)
    .and_then(Iterator::collect::<Result<Vec<_>, _>>)
    .map_err(fail)?;
  entries.sort_by_key(fs::DirEntry::file_name);
  for entry in entries {
    let kind = entry.file_type().map_err(fail)?;
    let path = entry.path();
    if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
      find(&path, paths)?;
    } else if kind.is_file() && path.extension().is_some_and(|e| e == "pithy") {
      paths.push(path);
    }
  }
  Ok(())
}

/// Where compiled formatters are kept, if there is such a place.
fn cache_dir() -> Option<PathBuf> {
  let absolute = |var| {
    env::var_os(var)
      .map(PathBuf::from)
      .filter(|p| p.is_absolute())
  };
  let base = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?;
  Some(base.join("pithy"))
}

/// The formatter, compiled.
pub struct Formatter {
  exe: PathBuf,
  /// It is not in a cache, so it goes when this does.
  temporary: bool,
}

impl Formatter {
  /// Compiles the formatter, or finds it in the directory `cache`, where it
  /// is kept for the next time. Without one it is compiled each time.
  pub fn new(cache: Option<&Path>) -> Result<Formatter, String> {
    let package = Package {
      path: String::new(),
      files: vec![Source {
        name: "<fmt>/fmt.pithy".to_string(),
        text: FORMATTER.to_string(),
      }],
      c_files: Vec::new(),
      links: Vec::new(),
    };
    let c_source = crate::compile("fmt", &[package])
      .map_err(|e| format!("the formatter does not compile; this is a bug in pithy\n{e}"))?;
    let build = |exe: &Path| cc::build(&c_source, exe, false, &[], &link::Flags::default());

    if let Some(dir) = cache.filter(|dir| fs::create_dir_all(dir).is_ok()) {
      let mut hasher = DefaultHasher::new();
      (&c_source, env::consts::OS, env::consts::ARCH).hash(&mut hasher);
      let exe = dir.join(format!("fmt-{:016x}", hasher.finish()));
      if exe.is_file() {
        return Ok(Formatter {
          exe,
          temporary: false,
        });
      }
      // Renamed once it is whole, since another `pithy fmt` may be
      // looking for it. A directory that cannot be written is no cache.
      let part = dir.join(format!("fmt-part-{}", process::id()));
      if fs::write(&part, "")
        .and_then(|()| fs::remove_file(&part))
        .is_ok()
      {
        let built = build(&part).and_then(|()| {
          fs::rename(&part, &exe).map_err(|e| format!("cannot write {}: {e}", exe.display()))
        });
        if built.is_err() {
          let _ = fs::remove_file(&part);
        }
        return built.map(|()| Formatter {
          exe,
          temporary: false,
        });
      }
    }
    let exe = env::temp_dir().join(format!("pithy-fmt-{}", process::id()));
    build(&exe)?;
    Ok(Formatter {
      exe,
      temporary: true,
    })
  }

  /// `text` formatted. An error is a syntax error in it, or a fault of the
  /// formatter.
  pub fn format(&self, name: &str, text: &str) -> Result<String, String> {
    let mut sm = SourceMap::new();
    let base = sm.add(name, text);
    let render = |mut d: Diag| {
      d.span.start += base;
      d.span.end += base;
      sm.render(&d)
    };
    let tokens = lexer::lex(text).map_err(render)?;
    // As the prelude, so that the standard library can be formatted too.
    let (_, diags) = parser::parse_prelude(tokens.clone());
    if !diags.is_empty() {
      return Err(diags.into_iter().map(render).collect());
    }

    let formatted = self
      .run(text)
      .map_err(|e| format!("{name}: error: the formatter failed; this is a bug in pithy: {e}"))?;
    if !lexer::lex(&formatted)
      .is_ok_and(|after| pieces(text, &tokens) == pieces(&formatted, &after))
    {
      return Err(format!(
        "{name}: error: formatting would change more than white space, so the file is left as it is; this is a bug in pithy"
      ));
    }
    Ok(formatted)
  }

  /// What the formatter makes of `text`, unchecked.
  fn run(&self, text: &str) -> Result<String, String> {
    let mut child = Command::new(&self.exe)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()
      .map_err(|e| format!("cannot run {}: {e}", self.exe.display()))?;
    let mut stdin = child.stdin.take().unwrap();
    let out = thread::scope(|s| {
      // One that ends early closes the pipe, and its status says why.
      s.spawn(move || {
        let _ = stdin.write_all(text.as_bytes());
      });
      child.wait_with_output()
    })
    .map_err(|e| e.to_string())?;
    if !out.status.success() {
      let stderr = String::from_utf8_lossy(&out.stderr);
      return Err(format!("{}\n{}", out.status, stderr.trim_end()));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
  }
}

impl Drop for Formatter {
  fn drop(&mut self) {
    if self.temporary {
      let _ = fs::remove_file(&self.exe);
    }
  }
}

/// A piece of a file that formatting keeps.
#[derive(Debug, PartialEq)]
enum Piece<'a> {
  /// A token, as it is written.
  Token(&'a str),
  /// The end of a line that ends a statement.
  Newline,
  /// A comment, and whether it has a line to itself.
  Comment(&'a str, bool),
}

/// Everything in a file but its white space.
fn pieces<'a>(text: &'a str, tokens: &[Token]) -> Vec<Piece<'a>> {
  let mut pieces = Vec::new();
  let mut end = 0;
  for t in tokens {
    let (start, next) = (t.span.start as usize, t.span.end as usize);
    // Between tokens there are only white space and comments.
    for (i, line) in text[end..start].split('\n').enumerate() {
      let comment = line.trim();
      if !comment.is_empty() {
        pieces.push(Piece::Comment(comment, i > 0 || pieces.is_empty()));
      }
    }
    match t.tok {
      Tok::Newline => {
        pieces.push(Piece::Newline);
        // The line break itself, so that a comment after it counts as one
        // with a line to itself.
        end = start;
      }
      _ => {
        pieces.push(Piece::Token(&text[start..next]));
        end = next;
      }
    }
  }
  // A file may have no line break at its end.
  while let Some(Piece::Newline | Piece::Token("")) = pieces.last() {
    pieces.pop();
  }
  pieces
}

#[cfg(test)]
mod tests {
  use super::*;

  fn same(a: &str, b: &str) -> bool {
    let (x, y) = (lexer::lex(a).unwrap(), lexer::lex(b).unwrap());
    pieces(a, &x) == pieces(b, &y)
  }

  #[test]
  fn white_space_may_change() {
    assert!(same("x // a\n\n\n  // b\ny", "\nx   // a\n// b\n y\n\n"));
    assert!(same("f(a,\nb)", "f(a, b)\n"));
    assert!(same("x // a", "x // a\n"));
  }

  #[test]
  fn nothing_else_may() {
    assert!(!same("x\ny", "x y"));
    assert!(!same("x y", "xy"));
    assert!(!same("255", "0xFF"));
    assert!(!same("\"a\"", "\"a \""));
    assert!(!same("x // a", "x"));
    assert!(!same("x // a", "x // a b"));
    assert!(!same("x // a\ny", "x\n// a\ny"));
    assert!(!same("x // a\n// b", "x // a"));
    assert!(!same("x, // a\ny", "x,\n// a\ny"));
  }

  #[test]
  fn a_formatter_that_loses_text() {
    let formatter = Formatter {
      exe: PathBuf::from("true"),
      temporary: false,
    };
    let err = formatter.format("a", "fn f() {}").unwrap_err();
    assert!(err.contains("more than white space"), "{err}");
  }
}
