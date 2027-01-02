//! What the server knows: the text of the files open in the editor, and the
//! last analysis of each package, which requests are answered from.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lsp_types::{Diagnostic, DiagnosticSeverity, Url};
use pithy::fmt::Formatter;
use pithy::{Analysis, Options};

use crate::convert::{self, Encoding};
use crate::std_files;

pub struct State {
  pub enc: Encoding,
  /// The text of each file open in the editor, which may not be saved, by
  /// its full path.
  pub docs: HashMap<PathBuf, String>,
  /// What is known of each package, by its directory.
  packages: HashMap<PathBuf, Checked>,
  /// The packages whose files changed since they were last checked.
  pub dirty: HashSet<PathBuf>,
  formatter: Option<Formatter>,
}

#[derive(Default)]
struct Checked {
  /// The last analysis in which every file parsed, so that a file being
  /// typed in still has its names.
  names: Option<Analysis>,
  /// The files diagnostics were last sent for, so that they can be cleared.
  files: HashSet<PathBuf>,
}

/// The diagnostics to send for each file.
pub type Published = Vec<(Url, Vec<Diagnostic>)>;

impl State {
  pub fn new(enc: Encoding) -> State {
    State {
      enc,
      docs: HashMap::new(),
      packages: HashMap::new(),
      dirty: HashSet::new(),
      formatter: None,
    }
  }

  /// The text of a file: as the editor has it, or else as it is on disk.
  pub fn text(&self, path: &Path) -> Option<String> {
    match self.docs.get(path) {
      Some(text) => Some(text.clone()),
      None => std::fs::read_to_string(path).ok(),
    }
  }

  /// Checks the packages that changed.
  pub fn check_dirty(&mut self) -> Published {
    let dirs: Vec<PathBuf> = self.dirty.drain().collect();
    dirs.iter().flat_map(|dir| self.check(dir)).collect()
  }

  /// Checks the package in `dir`, with its test files and the open files'
  /// text, and gives the diagnostics of each of its files and of the
  /// packages it imports.
  fn check(&mut self, dir: &Path) -> Published {
    let mut found: HashMap<PathBuf, Vec<Diagnostic>> = HashMap::new();
    match pithy::load_tests(dir, pithy::target::Target::HOST) {
      // Such as a package that cannot be found: shown at the top of each
      // open file of the package.
      Err(msg) => {
        for path in self.docs.keys().filter(|p| p.parent() == Some(dir)) {
          found.insert(
            path.clone(),
            vec![diagnostic(Default::default(), msg.clone())],
          );
        }
      }
      Ok(mut packages) => {
        for f in packages.iter_mut().flat_map(|p| &mut p.files) {
          if let Some(text) = self.docs.get(&full(&f.name)) {
            f.text = text.clone();
          }
        }
        let options = Options {
          tests: pithy::Tests::All,
          debug: false,
          copies: false,
        };
        let analysis = pithy::analyse_names(&packages, options);
        std_files::write(&analysis);
        for name in analysis.sm.names().filter(|n| !n.starts_with('<')) {
          found.insert(full(name), Vec::new());
        }
        for d in &analysis.diags {
          let (name, text, start) = analysis.sm.locate(d.span.start);
          let end = start + d.span.end.saturating_sub(d.span.start);
          let range = convert::range(text, start, end, self.enc);
          if let Some(list) = found.get_mut(&full(name)) {
            list.push(diagnostic(range, d.msg.clone()));
          }
        }
        if !analysis.names.is_empty() {
          self.packages.entry(dir.to_path_buf()).or_default().names = Some(analysis);
        }
      }
    }
    let checked = self.packages.entry(dir.to_path_buf()).or_default();
    let now: HashSet<PathBuf> = found.keys().cloned().collect();
    for gone in checked.files.difference(&now) {
      found.insert(gone.clone(), Vec::new());
    }
    checked.files = now;
    found
      .into_iter()
      .filter_map(|(path, list)| Some((Url::from_file_path(&path).ok()?, list)))
      .collect()
  }

  /// The last analysis with names that has the file, and the file's name
  /// in it.
  pub fn analysis(&self, path: &Path) -> Option<(&Analysis, &str)> {
    // A file of the standard library is in every analysis.
    if let Some(std_name) = std_files::name_of(path) {
      let analysis = self.packages.values().find_map(|c| c.names.as_ref())?;
      let name = analysis.sm.names().find(|n| *n == std_name)?;
      return Some((analysis, name));
    }
    let analysis = self.packages.get(path.parent()?)?.names.as_ref()?;
    let name = analysis.sm.names().find(|n| full(n) == path)?;
    Some((analysis, name))
  }

  /// The formatter, compiled the first time it is needed.
  pub fn formatter(&mut self) -> Result<&Formatter, String> {
    if self.formatter.is_none() {
      self.formatter = Some(Formatter::new(pithy::cc::cache_dir().as_deref())?);
    }
    Ok(self.formatter.as_ref().unwrap())
  }
}

fn diagnostic(range: lsp_types::Range, message: String) -> Diagnostic {
  Diagnostic {
    range,
    severity: Some(DiagnosticSeverity::ERROR),
    source: Some("pithy".to_string()),
    message,
    ..Diagnostic::default()
  }
}

/// The full path of a file the compiler names: it names one inside the
/// current directory from there.
pub fn full(name: &str) -> PathBuf {
  let path = Path::new(name);
  match std::env::current_dir().and_then(|d| d.canonicalize()) {
    Ok(cwd) if path.is_relative() => cwd.join(path),
    _ => path.to_path_buf(),
  }
}

/// A file's full path, with its directory's links resolved, as `full`
/// gives it.
pub fn path_of(uri: &Url) -> Option<PathBuf> {
  let path = uri.to_file_path().ok()?;
  let dir = path.parent()?.canonicalize().ok()?;
  Some(dir.join(path.file_name()?))
}
