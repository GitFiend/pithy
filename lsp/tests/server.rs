//! Runs `pithy-lsp` and talks to it as an editor would, over standard input
//! and output.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Server {
  child: Child,
  input: ChildStdin,
  output: BufReader<ChildStdout>,
  next_id: i64,
  /// Notifications that came while waiting for a response.
  notes: Vec<Value>,
}

impl Server {
  /// Starts the server in `dir` and initializes it. With `utf8`, the editor
  /// offers to count positions in bytes.
  fn start(dir: &Path, utf8: bool) -> Server {
    Server::start_with_path(dir, utf8, None)
  }

  /// As `start`, with `path` as the server's `PATH` when given.
  fn start_with_path(dir: &Path, utf8: bool, path: Option<&Path>) -> Server {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pithy-lsp"));
    if let Some(path) = path {
      command.env("PATH", path);
    }
    let mut child = command
      .current_dir(dir)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .spawn()
      .unwrap();
    let input = child.stdin.take().unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let mut s = Server {
      child,
      input,
      output,
      next_id: 1,
      notes: Vec::new(),
    };
    let encodings = if utf8 {
      json!(["utf-8", "utf-16"])
    } else {
      json!(["utf-16"])
    };
    let result = s.request(
      "initialize",
      json!({ "capabilities": { "general": { "positionEncodings": encodings } } }),
    );
    let want = if utf8 { "utf-8" } else { "utf-16" };
    assert_eq!(result["capabilities"]["positionEncoding"], want);
    s.notify("initialized", json!({}));
    s
  }

  fn send(&mut self, msg: Value) {
    let body = msg.to_string();
    write!(self.input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    self.input.flush().unwrap();
  }

  fn receive(&mut self) -> Value {
    let mut len = 0;
    loop {
      let mut line = String::new();
      self.output.read_line(&mut line).unwrap();
      assert!(!line.is_empty(), "the server closed its output");
      let line = line.trim_end();
      if line.is_empty() {
        break;
      }
      if let Some(n) = line.strip_prefix("Content-Length: ") {
        len = n.parse().unwrap();
      }
    }
    let mut body = vec![0; len];
    self.output.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
  }

  fn request(&mut self, method: &str, params: Value) -> Value {
    let id = self.next_id;
    self.next_id += 1;
    self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    loop {
      let msg = self.receive();
      if msg["id"] == id {
        assert!(msg.get("error").is_none(), "{msg}");
        return msg["result"].clone();
      }
      self.notes.push(msg);
    }
  }

  fn notify(&mut self, method: &str, params: Value) {
    self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
  }

  /// The next diagnostics sent for `uri`.
  fn diagnostics(&mut self, uri: &str) -> Vec<Value> {
    loop {
      let i = self.notes.iter().position(|n| {
        n["method"] == "textDocument/publishDiagnostics" && n["params"]["uri"] == uri
      });
      if let Some(i) = i {
        let note = self.notes.remove(i);
        return note["params"]["diagnostics"].as_array().unwrap().clone();
      }
      let msg = self.receive();
      self.notes.push(msg);
    }
  }

  fn open(&mut self, uri: &str, text: &str) {
    let doc = json!({ "uri": uri, "languageId": "pithy", "version": 1, "text": text });
    self.notify("textDocument/didOpen", json!({ "textDocument": doc }));
  }

  fn change(&mut self, uri: &str, text: &str) {
    self.notify(
      "textDocument/didChange",
      json!({
        "textDocument": { "uri": uri, "version": 2 },
        "contentChanges": [{ "text": text }],
      }),
    );
  }

  /// A request about the position of the `n`th `word` (from 0) in `text`.
  fn at(&mut self, method: &str, uri: &str, text: &str, word: &str, n: usize) -> Value {
    let offset = text.match_indices(word).nth(n).unwrap().0;
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let character = before.len() - before.rfind('\n').map_or(0, |i| i + 1);
    let params = json!({
      "textDocument": { "uri": uri },
      "position": { "line": line, "character": character },
      "context": { "includeDeclaration": true },
    });
    self.request(method, params)
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

/// A new, empty directory for one test, with its links resolved, as the
/// server names files.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("pithy-lsp-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  dir.canonicalize().unwrap()
}

fn uri(path: &Path) -> String {
  format!("file://{}", path.display())
}

const GEOM: &str = "\
// A point on the map.
pub struct Point { pub x: i64, pub y: i64 }

// Moves a point right.
pub fn shift(p: Point, by: i64): Point {
  return Point { x: p.x + by, y: p.y }
}
";

const MAIN: &str = "\
import \"shop/geom\"

fn main() {
  let start = geom.Point { x: 1, y: 2 }
  let moved = geom.shift(start, 3)
  print(str(moved.x))
  let step: fn(geom.Point, i64): geom.Point = geom.shift
}
";

/// A project whose main package imports `shop/geom`.
fn shop(name: &str) -> PathBuf {
  let root = scratch(name);
  fs::create_dir_all(root.join("geom")).unwrap();
  fs::write(root.join("pithy.mod"), "module shop\n").unwrap();
  fs::write(root.join("main.pithy"), MAIN).unwrap();
  fs::write(root.join("geom/geom.pithy"), GEOM).unwrap();
  root
}

#[test]
fn diagnostics_follow_the_text_in_the_editor() {
  let root = shop("diagnostics");
  let mut s = Server::start(&root, false);
  let main = uri(&root.join("main.pithy"));
  let broken = MAIN.replace("shift(start, 3)", "shift(start, true)");
  s.open(&main, &broken);
  let diags = s.diagnostics(&main);
  assert_eq!(diags.len(), 1, "{diags:?}");
  assert_eq!(diags[0]["message"], "expected `i64`, found `bool`");
  assert_eq!(diags[0]["source"], "pithy");
  assert_eq!(
    diags[0]["range"],
    json!({ "start": { "line": 4, "character": 32 }, "end": { "line": 4, "character": 36 } })
  );
  // The imported package's file is checked too, and has nothing.
  assert_eq!(
    s.diagnostics(&uri(&root.join("geom/geom.pithy"))),
    Vec::<Value>::new()
  );

  s.change(&main, MAIN);
  assert_eq!(s.diagnostics(&main), Vec::<Value>::new());
}

#[test]
fn a_package_that_cannot_be_found() {
  let root = shop("missing");
  let missing = MAIN.replace("shop/geom", "shop/nowhere");
  // On disk, where the packages to load are read from.
  fs::write(root.join("main.pithy"), &missing).unwrap();
  let mut s = Server::start(&root, false);
  let main = uri(&root.join("main.pithy"));
  s.open(&main, &missing);
  let diags = s.diagnostics(&main);
  assert_eq!(diags.len(), 1, "{diags:?}");
  let msg = diags[0]["message"].as_str().unwrap();
  assert!(msg.contains("cannot find package `shop/nowhere`"), "{msg}");
  assert_eq!(
    diags[0]["range"]["start"],
    json!({ "line": 0, "character": 0 })
  );
}

#[test]
fn hover_shows_types_and_declarations() {
  let root = shop("hover");
  let mut s = Server::start(&root, true);
  let main = uri(&root.join("main.pithy"));
  s.open(&main, MAIN);
  s.diagnostics(&main);

  let hover = s.at("textDocument/hover", &main, MAIN, "moved", 1);
  assert_eq!(
    hover["contents"]["value"],
    "```pithy\nmoved: geom.Point\n```"
  );
  assert_eq!(
    hover["range"],
    json!({ "start": { "line": 5, "character": 12 }, "end": { "line": 5, "character": 17 } })
  );
  let hover = s.at("textDocument/hover", &main, MAIN, "shift", 0);
  assert_eq!(
    hover["contents"]["value"],
    "```pithy\npub fn shift(p: Point, by: i64): Point\n```\n\nMoves a point right."
  );
  // A function's name used as a value.
  let hover = s.at("textDocument/hover", &main, MAIN, "shift", 1);
  assert_eq!(
    hover["contents"]["value"],
    "```pithy\npub fn shift(p: Point, by: i64): Point\n```\n\nMoves a point right."
  );
  // Just after a name, where a cursor often is.
  let hover = s.at("textDocument/hover", &main, MAIN, ".x", 0);
  assert_eq!(
    hover["contents"]["value"],
    "```pithy\nmoved: geom.Point\n```"
  );
  let hover = s.at("textDocument/hover", &main, MAIN, "x)", 0);
  assert_eq!(hover["contents"]["value"], "```pithy\nx: i64\n```");
  // A name of the standard library, from inside the compiler: the `str`
  // for an `i64`.
  let hover = s.at("textDocument/hover", &main, MAIN, "str", 0);
  assert_eq!(
    hover["contents"]["value"],
    "```pithy\n@builtin fn str(x: i64): String\n```\n\nThe text of a number or a `bool`: `str(42)` is \"42\", and `str(0.1)` is\n\"0.1\", the shortest text that reads back as the same float."
  );
  // One the compiler writes in place, which has a declaration all the same.
  let hover = s.at("textDocument/hover", &main, MAIN, "print", 0);
  let value = hover["contents"]["value"].as_str().unwrap();
  assert!(
    value.starts_with("```pithy\n@builtin fn print[T: Str](x: T)\n```\n\nPrints a value"),
    "{value}"
  );
}

#[test]
fn definitions_and_references_across_packages() {
  let root = shop("refs");
  let mut s = Server::start(&root, false);
  let main = uri(&root.join("main.pithy"));
  let geom = uri(&root.join("geom/geom.pithy"));
  s.open(&main, MAIN);
  s.diagnostics(&main);

  let def = s.at("textDocument/definition", &main, MAIN, "shift", 0);
  assert_eq!(def["uri"], geom);
  assert_eq!(
    def["range"],
    json!({ "start": { "line": 4, "character": 7 }, "end": { "line": 4, "character": 12 } })
  );

  let refs = s.at("textDocument/references", &main, MAIN, "start", 0);
  let lines: Vec<(&str, u64)> = refs
    .as_array()
    .unwrap()
    .iter()
    .map(|r| {
      (
        r["uri"].as_str().unwrap(),
        r["range"]["start"]["line"].as_u64().unwrap(),
      )
    })
    .collect();
  assert_eq!(lines, [(main.as_str(), 3), (main.as_str(), 4)]);
  // The field `x`: its declaration, the literals that set it and the reads.
  let refs = s.at("textDocument/references", &main, MAIN, "x)", 0);
  assert_eq!(refs.as_array().unwrap().len(), 5, "{refs}");
}

#[test]
fn the_standard_library_is_written_out_to_go_to() {
  let root = shop("std");
  let mut s = Server::start(&root, false);
  let main = uri(&root.join("main.pithy"));
  s.open(&main, MAIN);
  s.diagnostics(&main);

  // `str` for an `i64`, in the prelude, which is inside the compiler.
  let def = s.at("textDocument/definition", &main, MAIN, "str", 0);
  let prelude = def["uri"].as_str().unwrap().to_string();
  assert!(prelude.ends_with("/prelude.pithy"), "{prelude}");
  assert!(prelude.contains("/pithy/std/"), "{prelude}");
  let path = PathBuf::from(prelude.strip_prefix("file://").unwrap());
  assert!(fs::metadata(&path).unwrap().permissions().readonly());
  let text = fs::read_to_string(&path).unwrap();
  let line = def["range"]["start"]["line"].as_u64().unwrap() as usize;
  assert_eq!(
    text.lines().nth(line).unwrap(),
    "@builtin fn str(x: i64): String"
  );

  // Opened, it is not checked as a package, and its names work.
  s.open(&prelude, &text);
  let hover = s.at("textDocument/hover", &prelude, &text, "Str]", 0);
  let value = hover["contents"]["value"].as_str().unwrap();
  assert!(value.starts_with("```pithy\ntrait Str"), "{value}");
  let def = s.at("textDocument/definition", &prelude, &text, "Str]", 0);
  assert_eq!(def["uri"], prelude.as_str());
  assert!(
    !s.notes
      .iter()
      .any(|n| n["params"]["uri"] == prelude.as_str())
  );
}

#[test]
fn names_outlast_a_file_that_does_not_parse() {
  let root = shop("typing");
  let mut s = Server::start(&root, false);
  let main = uri(&root.join("main.pithy"));
  s.open(&main, MAIN);
  s.diagnostics(&main);
  // Half way through typing a line at the end.
  let typing = format!("{MAIN}fn half(");
  s.change(&main, &typing);
  assert!(!s.diagnostics(&main).is_empty());
  let hover = s.at("textDocument/hover", &main, &typing, "moved", 1);
  assert_eq!(
    hover["contents"]["value"],
    "```pithy\nmoved: geom.Point\n```"
  );
}

#[test]
fn outline_of_a_file() {
  let root = shop("outline");
  let mut s = Server::start(&root, false);
  let geom = uri(&root.join("geom/geom.pithy"));
  let symbols = s.request(
    "textDocument/documentSymbol",
    json!({ "textDocument": { "uri": geom } }),
  );
  let names: Vec<String> = symbols
    .as_array()
    .unwrap()
    .iter()
    .map(|s| {
      let children: Vec<&str> = s["children"]
        .as_array()
        .map(|c| c.iter().map(|c| c["name"].as_str().unwrap()).collect())
        .unwrap_or_default();
      format!("{} {:?}", s["name"].as_str().unwrap(), children)
    })
    .collect();
  assert_eq!(names, [r#"Point ["x", "y"]"#, "shift []"]);
}

#[test]
fn formatting() {
  let root = shop("format");
  let mut s = Server::start(&root, false);
  let main = uri(&root.join("main.pithy"));
  let messy = MAIN.replace("  let start", "      let start");
  s.open(&main, &messy);
  let edits = s.request(
    "textDocument/formatting",
    json!({ "textDocument": { "uri": main }, "options": { "tabSize": 2, "insertSpaces": true } }),
  );
  let edits = edits.as_array().unwrap();
  assert_eq!(edits.len(), 1);
  assert_eq!(edits[0]["newText"], MAIN);
  // A formatted file needs no edits.
  s.change(&main, MAIN);
  let edits = s.request(
    "textDocument/formatting",
    json!({ "textDocument": { "uri": main }, "options": { "tabSize": 2, "insertSpaces": true } }),
  );
  assert_eq!(edits, json!([]));
}

/// A `PATH` of one directory, holding a `pithy` that is the shell script
/// `body`, or no `pithy` when `body` is `None`.
fn fake_pithy(root: &Path, body: Option<&str>) -> PathBuf {
  use std::os::unix::fs::PermissionsExt;
  let bin = root.join("fake-bin");
  fs::create_dir_all(&bin).unwrap();
  if let Some(body) = body {
    let script = bin.join("pithy");
    fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
  }
  bin
}

/// The warnings the server showed, with the `pithy` of `fake_pithy(body)`,
/// before the diagnostics of a file opened after it started.
fn warnings_with(body: Option<&str>, name: &str) -> Vec<String> {
  let root = shop(name);
  let bin = fake_pithy(&root, body);
  let mut s = Server::start_with_path(&root, false, Some(&bin));
  let main = uri(&root.join("main.pithy"));
  s.open(&main, MAIN);
  s.diagnostics(&main);
  s.notes
    .iter()
    .filter(|n| n["method"] == "window/showMessage")
    .map(|n| n["params"]["message"].as_str().unwrap().to_string())
    .collect()
}

#[test]
fn warns_when_pithy_was_built_from_another_commit() {
  let warnings = warnings_with(Some("echo 'pithy 0123456789ab'"), "version-other");
  assert_eq!(warnings.len(), 1, "{warnings:?}");
  assert!(
    warnings[0].contains("built from 0123456789ab"),
    "{}",
    warnings[0]
  );
  assert!(warnings[0].contains(pithy::VERSION), "{}", warnings[0]);
}

#[test]
fn says_nothing_when_pithy_matches_or_is_not_there() {
  let same = format!("echo 'pithy {}'", pithy::VERSION);
  assert!(warnings_with(Some(&same), "version-same").is_empty());
  assert!(warnings_with(None, "version-none").is_empty());
}

#[test]
fn a_pithy_without_version_is_older() {
  // As one from before `--version`, which rejected it.
  let warnings = warnings_with(
    Some("echo 'unknown option `--version`' >&2; exit 1"),
    "version-old",
  );
  assert_eq!(warnings.len(), 1, "{warnings:?}");
  assert!(warnings[0].contains("an older commit"), "{}", warnings[0]);
}
