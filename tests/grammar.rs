//! The tree-sitter grammar in `editors/tree-sitter-pithy` against the
//! compiler: its generated parser is up to date, its own tests pass, and it
//! parses every Pithy file in the repository that the compiler parses.
//!
//! These need the tree-sitter CLI that `package.json` there pins: run
//! `npm install` in that directory, or set `TREE_SITTER` to one of the same
//! version. Without one they pass, saying so.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

/// The CLI builds the grammar into a cache it shares between runs, so the
/// tests take turns.
static CLI: Mutex<()> = Mutex::new(());

fn grammar_dir() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("editors/tree-sitter-pithy")
}

/// The version `package.json` pins.
fn pinned() -> String {
  let json = fs::read_to_string(grammar_dir().join("package.json")).unwrap();
  let at = json
    .find("\"tree-sitter-cli\":")
    .expect("package.json pins tree-sitter-cli");
  json[at..].split('"').nth(3).unwrap().to_string()
}

/// The pinned CLI, or `None` when it is not installed.
fn cli() -> Option<PathBuf> {
  let path = match std::env::var_os("TREE_SITTER") {
    Some(p) => PathBuf::from(p),
    None => grammar_dir().join("node_modules/.bin/tree-sitter"),
  };
  if !path.exists() {
    eprintln!(
      "skipped: no tree-sitter CLI at {}; run `npm install` in editors/tree-sitter-pithy",
      path.display()
    );
    return None;
  }
  let out = Command::new(&path).arg("--version").output().unwrap();
  let version = String::from_utf8_lossy(&out.stdout);
  let want = pinned();
  assert!(
    version.split_whitespace().nth(1) == Some(want.as_str()),
    "{} is {}, but package.json pins {want}: another version generates a different parser",
    path.display(),
    version.trim()
  );
  Some(path)
}

fn run(cli: &Path, args: &[&str]) -> Output {
  Command::new(cli)
    .args(args)
    .current_dir(grammar_dir())
    .output()
    .unwrap()
}

fn text(out: &Output) -> String {
  format!(
    "{}{}",
    String::from_utf8_lossy(&out.stdout),
    String::from_utf8_lossy(&out.stderr)
  )
}

/// A new, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("pithy-grammar-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  dir
}

/// `src/` is what `grammar.js` generates, so a change to the grammar was
/// not committed without it.
#[test]
fn the_generated_parser_is_up_to_date() {
  let Some(cli) = cli() else { return };
  let _turn = CLI.lock().unwrap_or_else(|e| e.into_inner());
  let out_dir = scratch("generate");
  let out = run(&cli, &["generate", "-o", out_dir.to_str().unwrap()]);
  assert!(out.status.success(), "{}", text(&out));
  for file in ["parser.c", "grammar.json", "node-types.json"] {
    let committed = fs::read(grammar_dir().join("src").join(file)).unwrap();
    let generated = fs::read(out_dir.join(file)).unwrap();
    assert!(
      committed == generated,
      "src/{file} is not what grammar.js generates; run `npx tree-sitter generate` in editors/tree-sitter-pithy, then `git checkout src/tree_sitter`"
    );
  }
}

/// The grammar's own tests, in `test/corpus`.
#[test]
fn the_corpus_parses_as_expected() {
  let Some(cli) = cli() else { return };
  let _turn = CLI.lock().unwrap_or_else(|e| e.into_inner());
  let out = run(&cli, &["test"]);
  assert!(out.status.success(), "{}", text(&out));
}

fn pithy_files(dir: &Path, files: &mut Vec<PathBuf>) {
  for entry in fs::read_dir(dir).unwrap() {
    let path = entry.unwrap().path();
    if path.is_dir() {
      pithy_files(&path, files);
    } else if path.extension().is_some_and(|e| e == "pithy") {
      files.push(path);
    }
  }
}

/// The grammar may accept more than the compiler, but every program the
/// compiler parses must parse here too.
#[test]
fn every_file_the_compiler_parses_parses() {
  let Some(cli) = cli() else { return };
  let root = Path::new(env!("CARGO_MANIFEST_DIR"));
  let mut files = Vec::new();
  for dir in ["src", "examples", "tests/cases"] {
    pithy_files(&root.join(dir), &mut files);
  }
  files.retain(|path| {
    let src = fs::read_to_string(path).unwrap();
    pithy::lexer::lex(&src).is_ok_and(|tokens| pithy::parser::parse_prelude(tokens).1.is_empty())
  });
  assert!(files.len() > 100, "only {} files parse", files.len());
  let list = scratch("parse").join("files.txt");
  let paths: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
  fs::write(&list, paths.join("\n")).unwrap();

  let _turn = CLI.lock().unwrap_or_else(|e| e.into_inner());
  let out = run(
    &cli,
    &["parse", "--quiet", "--paths", list.to_str().unwrap()],
  );
  assert!(
    out.status.success(),
    "tree-sitter cannot parse these files, which the compiler parses:\n{}",
    text(&out)
  );
}
