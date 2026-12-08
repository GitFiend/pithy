//! What `pithy fmt` does to a file, and to files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

fn cache() -> PathBuf {
  Path::new(env!("CARGO_TARGET_TMPDIR")).join("fmt-cache/pithy")
}

fn formatter() -> &'static pithy::fmt::Formatter {
  static FORMATTER: OnceLock<pithy::fmt::Formatter> = OnceLock::new();
  FORMATTER.get_or_init(|| pithy::fmt::Formatter::new(Some(&cache())).unwrap())
}

/// Formats `src`, and checks that formatting the result changes nothing.
fn format(src: &str) -> String {
  let once = formatter().format("a.pithy", src).unwrap();
  assert_eq!(formatter().format("a.pithy", &once).unwrap(), once);
  once
}

#[track_caller]
fn check(src: &str, expected: &str) {
  let got = format(src);
  assert!(got == expected, "--- expected\n{expected}--- got\n{got}---");
}

#[track_caller]
fn unchanged(src: &str) {
  check(src, src);
}

fn repo_files(dir: &Path, files: &mut Vec<PathBuf>) {
  for entry in fs::read_dir(dir).unwrap() {
    let path = entry.unwrap().path();
    if path.is_dir() {
      repo_files(&path, files);
    } else if path.extension().is_some_and(|e| e == "pithy") {
      files.push(path);
    }
  }
}

/// Every Pithy file here that parses can be formatted, which includes the
/// check that only its white space changes, and formatting is stable.
#[test]
fn every_file_in_the_repository() {
  let root = Path::new(env!("CARGO_MANIFEST_DIR"));
  let mut files = Vec::new();
  for dir in ["src", "examples", "tests/cases"] {
    repo_files(&root.join(dir), &mut files);
  }
  let mut formatted = 0;
  for path in &files {
    let src = fs::read_to_string(path).unwrap();
    let parses =
      pithy::lexer::lex(&src).is_ok_and(|tokens| pithy::parser::parse_prelude(tokens).1.is_empty());
    if parses {
      format(&src);
      formatted += 1;
    } else {
      assert!(formatter().format("a.pithy", &src).is_err());
    }
  }
  assert!(formatted > 100, "only {formatted} files parse");
}

#[test]
fn the_formatter_is_formatted() {
  unchanged(include_str!("../src/fmt/fmt.pithy"));
}

#[test]
fn spaces() {
  check(
    "fn  f [ T :Eq+Ord ]( a:Vec [T],mut b : [ i32;4 ] ) :fn( T )  :bool{return a [ 0 ]==- b . x*( 2+-1 )}\n",
    "fn f[T: Eq + Ord](a: Vec[T], mut b: [i32; 4]): fn(T): bool { return a[0] == -b.x * (2 + -1) }\n",
  );
  check(
    "fn f() {\nfor i in 0 .. -n {g( mut x,! y,Point{x:1,y:2})}\nlet m=[ \"a\" :1,\"b\":- 2 ]\nlet c=fn( x ) { }\nlet d=try( e() )as[u8;2]\nlet u=( )\nx<<=1;y=m[k else[ ]]\n}\n",
    "fn f() {\n  for i in 0..-n { g(mut x, !y, Point { x: 1, y: 2 }) }\n  let m = [\"a\": 1, \"b\": -2]\n  let c = fn(x) {}\n  let d = try (e()) as [u8; 2]\n  let u = ()\n  x <<= 1; y = m[k else []]\n}\n",
  );
  // `in` is a keyword, so a `[` after it starts a literal; a part's `..`
  // has no spaces.
  check(
    "fn f() {\nfor x in[1, 2] {print(v[ 1 .. n ]+v[ ..2 ]+v[a .. ])}\n}\n",
    "fn f() {\n  for x in [1, 2] { print(v[1..n] + v[..2] + v[a..]) }\n}\n",
  );
  check(
    "@ name( \"x\" )pub extern fn f( )\n",
    "@name(\"x\") pub extern fn f()\n",
  );
  // What is inside a literal stays.
  check(
    "const A=\"a  \\\"  // b\"\nconst B='\\''\nconst C=0xE-1\nconst D=1e-5-2.5\n",
    "const A = \"a  \\\"  // b\"\nconst B = '\\''\nconst C = 0xE - 1\nconst D = 1e-5 - 2.5\n",
  );
}

#[test]
fn a_minus_at_the_start_of_a_line() {
  // A new statement or pattern inside braces, the same expression inside
  // parentheses.
  check(
    "fn f() {\nmatch x {\n1 => {}\n- 1 => {}\n}\nlet y = (a\n-b)\n}\n",
    "fn f() {\n  match x {\n    1 => {}\n    -1 => {}\n  }\n  let y = (a\n    - b)\n}\n",
  );
}

#[test]
fn indentation() {
  check(
    "fn f(\na: i64,\n): i64 {\n  if a {\n\tg(fn(x) {\nh(x)\n})\n}\nelse {\nlet v = [\n[\n1,\n],\n]\n}\n}\n",
    "fn f(
  a: i64,
): i64 {
  if a {
    g(fn(x) {
      h(x)
    })
  }
  else {
    let v = [
      [
        1,
      ],
    ]
  }
}
",
  );
}

#[test]
fn lines_that_go_on() {
  check(
    "fn f() {\nlet x = a +\nb +\n// why\nc\nlet y =\nmatch x {\n1 => 2\n_ => 3\n}\nif a &&\nb.any(fn(x) {\nreturn x\n}) {\ng()\n}\nmatch x {\n1 |\n2 => {\ng()\n}\n}\n}\n",
    "fn f() {
  let x = a +
    b +
    // why
    c
  let y =
    match x {
      1 => 2
      _ => 3
    }
  if a &&
    b.any(fn(x) {
      return x
    }) {
    g()
  }
  match x {
    1 |
      2 => {
      g()
    }
  }
}
",
  );
}

#[test]
fn empty_lines() {
  check(
    "\n\nimport \"os\"\n\n\n\nfn f() {\n\n    g()\n\n\n    g()\n\n}\n\n\n",
    "import \"os\"\n\nfn f() {\n  g()\n\n  g()\n}\n",
  );
  check("", "");
  check(" \n\n", "");
  check("// only this", "// only this\n");
  check("fn f() {}", "fn f() {}\n");
  check(
    "fn f() {\r\n    g() // a\r\n}\r\n",
    "fn f() {\n  g() // a\n}\n",
  );
}

#[test]
fn comments() {
  check(
    "fn f() {\n  // above  \n  g()// one\n  let long = 1     // two\n           // three\n  h()\n\n  g()  // four\n  // below\n  if a { // five\n      // inside\n    b() // six\n  }\n}\n",
    "fn f() {
  // above
  g()          // one
  let long = 1 // two
               // three
  h()

  g()  // four
  // below
  if a { // five
    // inside
    b() // six
  }
}
",
  );
  // Columns are of characters, not bytes.
  check(
    "const A = \"é\" // a\nconst B = \"ee\" // b\n",
    "const A = \"é\"  // a\nconst B = \"ee\" // b\n",
  );
  // The comment does not line up with the one above, which opens a block.
  check(
    "fn f() {\n  unsafe { // a\n           // b\n  } // c\n}\n",
    "fn f() {\n  unsafe { // a\n    // b\n  } // c\n}\n",
  );
}

#[test]
fn comments_that_are_lined_up() {
  // They stay as far from the start of the code as they were, and a
  // comment below them stays with them.
  check(
    "fn f() {
    a()           // a
    let b = 1     // b
                  // more

    g()     // c
}
",
    "fn f() {
  a()           // a
  let b = 1     // b
                // more

  g()     // c
}
",
  );
  // Not lined up, or not with room for the code, or not with the code in
  // one column: one space after the longest line.
  check(
    "fn f() {\n  a()   // a\n  b()    // b\n}\n",
    "fn f() {\n  a() // a\n  b() // b\n}\n",
  );
  check(
    "fn f() {\n  a() // a\n  long() // b\n}\n",
    "fn f() {\n  a()    // a\n  long() // b\n}\n",
  );
  check(
    "fn f() {\n  a()      // a\n   b()     // b\n}\n",
    "fn f() {\n  a() // a\n  b() // b\n}\n",
  );
}

#[test]
fn a_file_that_does_not_parse() {
  let err = formatter()
    .format("a.pithy", "fn f() {\n  let x =\n}\n")
    .unwrap_err();
  assert!(err.starts_with("a.pithy:3:1: error: "), "{err}");
  let err = formatter()
    .format("a.pithy", "const A = \"b\n")
    .unwrap_err();
  assert!(err.starts_with("a.pithy:1:11: error: "), "{err}");
}

/// Writes files, and returns their directory.
fn files(name: &str, files: &[(&str, &str)]) -> PathBuf {
  let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
    .join("fmt")
    .join(name);
  let _ = fs::remove_dir_all(&dir);
  for (path, text) in files {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
  }
  dir
}

fn pithy(dir: &Path, args: &[&str]) -> Output {
  // The formatter is compiled first, so that commands at once do not each
  // compile it.
  formatter();
  Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(args)
    .current_dir(dir)
    .env("XDG_CACHE_HOME", cache().parent().unwrap())
    .output()
    .unwrap()
}

#[test]
fn the_command() {
  let bad = "fn f() {\n}\nfn g( ) {}\n";
  let good = "fn f() {\n}\nfn g() {}\n";
  let dir = files(
    "command",
    &[
      ("a.pithy", bad),
      ("b.pithy", "fn f( {\n"),
      ("c/d.pithy", bad),
      ("c/good.pithy", good),
      (".hidden/e.pithy", bad),
      ("c/f.txt", bad),
    ],
  );
  let read = |path: &str| fs::read_to_string(dir.join(path)).unwrap();

  let out = pithy(&dir, &["fmt", "--check", "c"]);
  assert_eq!(out.status.code(), Some(1));
  assert_eq!(String::from_utf8_lossy(&out.stdout), "c/d.pithy\n");
  assert_eq!(read("c/d.pithy"), bad);

  // A file that does not parse is reported, and the others are formatted.
  let out = pithy(&dir, &["fmt", "."]);
  assert_eq!(out.status.code(), Some(1));
  assert_eq!(String::from_utf8_lossy(&out.stdout), "");
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(stderr.starts_with("b.pithy:1:"), "{stderr}");
  assert_eq!(read("a.pithy"), good);
  assert_eq!(read("b.pithy"), "fn f( {\n");
  assert_eq!(read("c/d.pithy"), good);
  assert_eq!(read(".hidden/e.pithy"), bad);
  assert_eq!(read("c/f.txt"), bad);

  for args in [&["fmt", "--check", "c"][..], &["fmt", "a.pithy"]] {
    let out = pithy(&dir, args);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
  }

  let out = pithy(&dir, &["run", "--check", "a.pithy"]);
  assert_eq!(out.status.code(), Some(1));
}

#[test]
fn a_cache_that_cannot_be_used() {
  let dir = files("no_cache", &[("file", "")]);
  // Not a directory, and no cache at all.
  for cache in [Some(dir.join("file/cache")), None] {
    let formatter = pithy::fmt::Formatter::new(cache.as_deref()).unwrap();
    assert_eq!(formatter.format("a", "fn f( ) {}").unwrap(), "fn f() {}\n");
  }
}

/// The formatter, written in Pithy, keeps its own list of keywords, which
/// must be the lexer's: a word missing there is formatted as a name. The
/// exceptions are `true` and `false`, which it formats as values.
#[test]
fn the_formatters_keywords_are_the_lexers() {
  use std::collections::BTreeSet;
  let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fmt/fmt.pithy");
  let src = fs::read_to_string(&path).unwrap();
  let line = src
    .lines()
    .find_map(|l| l.strip_prefix("const KEYWORDS = "))
    .expect("a `KEYWORDS` constant");
  let listed: BTreeSet<&str> = line.trim_matches('"').split_whitespace().collect();
  let keywords: BTreeSet<&str> = pithy::lexer::keywords()
    .filter(|k| !matches!(*k, "true" | "false"))
    .collect();
  assert_eq!(
    listed,
    keywords,
    "`KEYWORDS` in {} should list exactly the keywords in src/lexer.rs",
    path.display()
  );
}
