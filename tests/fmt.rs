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

/// Formats the body of a function, with 100 columns for the code.
#[track_caller]
fn check_body(src: &str, expected: &str) {
  let indented = |s: &str| s.lines().map(|l| format!("  {l}\n")).collect::<String>();
  check(
    &format!("fn f() {{\n{}}}\n", indented(src)),
    &format!("fn f() {{\n{}}}\n", indented(expected)),
  );
}

#[test]
fn a_line_that_just_fits() {
  // The indentation counts, and a comment does not.
  let fits = format!("fn f() {{\n  g(aa, {}) // why\n}}\n", "b".repeat(91));
  assert_eq!(fits.lines().nth(1).unwrap().find(" //"), Some(100));
  unchanged(&fits);
  let long = "b".repeat(92);
  check(
    &format!("fn f() {{\n  g(aa, {long}) // why\n}}\n"),
    &format!("fn f() {{\n  g(\n    aa,\n    {long},\n  ) // why\n}}\n"),
  );
}

#[test]
fn long_lists() {
  // An item on each line, broken in turn only if it is too long itself.
  check_body(
    "m.slab([vec2(at.x - 80, at.y - 76), vec2(at.x - 6, at.y - 42), vec2(at.x - 6, at.y + 42), vec2(at.x - 80, 7)], -52, dark())",
    "m.slab(
  [
    vec2(at.x - 80, at.y - 76),
    vec2(at.x - 6, at.y - 42),
    vec2(at.x - 6, at.y + 42),
    vec2(at.x - 80, 7),
  ],
  -52,
  dark(),
)",
  );
  // Names and numbers fill the lines.
  check_body(
    "for name in [\"Asteroid2\", \"Asteroid3\", \"Asteroid4\", \"Asteroid5\", r.first, r.second, -100000, -200000, -300000] {\n}",
    "for name in [
  \"Asteroid2\", \"Asteroid3\", \"Asteroid4\", \"Asteroid5\", r.first, r.second, -100000, -200000,
  -300000,
] {
}",
  );
  check(
    "import \"stargame/game/planets\" { cloud_height, cloud_zoom, depth, disc, flight, clearance, space_zoom, sun_direction }\n",
    "import \"stargame/game/planets\" {
  cloud_height, cloud_zoom, depth, disc, flight, clearance, space_zoom, sun_direction,
}
",
  );
  check(
    "pub extern fn request_device(adapter: ptr[Adapter], descriptor: ptr[DeviceDescriptor], callback_info: Callback): Future\n",
    "pub extern fn request_device(
  adapter: ptr[Adapter],
  descriptor: ptr[DeviceDescriptor],
  callback_info: Callback,
): Future
",
  );
}

#[test]
fn brackets_that_stay_together() {
  // Round an only argument, and a function that comes last.
  check_body(
    "return Option.Some(Paint { colour: colour(\"#484D54\"), rough: 0.5, metal: 0.25, detail: Detail.Panels, fine: 0.6 })",
    "return Option.Some(Paint {
  colour: colour(\"#484D54\"),
  rough: 0.5,
  metal: 0.25,
  detail: Detail.Panels,
  fine: 0.6,
})",
  );
  check_body(
    "let pieces = cells.fold(0, fn(sum, cell) { return sum + whole.piece(cell.outline, PIECE_DEPTH, inside).volume() })",
    "let pieces = cells.fold(0, fn(sum, cell) {
  return sum + whole.piece(cell.outline, PIECE_DEPTH, inside).volume()
})",
  );
  // What is around a function of several lines can still be broken.
  check_body(
    "run(the_first_argument_of_the_call, the_second_argument_of_the_call, the_third_argument, fn(first) {\n  g()\n})",
    "run(
  the_first_argument_of_the_call,
  the_second_argument_of_the_call,
  the_third_argument,
  fn(first) {
    g()
  },
)",
  );
}

#[test]
fn long_blocks() {
  check_body(
    "let question = if verb == \"merge\" { \"Merge \" + name + \" into \" + current } else { \"Rebase \" + current + \" onto \" + name }",
    "let question = if verb == \"merge\" {
  \"Merge \" + name + \" into \" + current
} else {
  \"Rebase \" + current + \" onto \" + name
}",
  );
  check_body(
    "match first_of_the_values { 1 => the_first_function(), 2 => the_second_function(), _ => the_last_function() }",
    "match first_of_the_values {
  1 => the_first_function(),
  2 => the_second_function(),
  _ => the_last_function()
}",
  );
}

#[test]
fn long_operators() {
  // The operator ends the line, since a statement would end without it. The
  // loosest ones go first, and arithmetic fills the lines.
  check_body(
    "let ahead = STANDOFF + size + max(speed, top * WORTH) * 0.1 + max(speed * speed, top * top * WORTH) / (2 * PLANNED)",
    "let ahead = STANDOFF + size + max(speed, top * WORTH) * 0.1 +
  max(speed * speed, top * top * WORTH) / (2 * PLANNED)",
  );
  // Further in than the block, and one to a line.
  check_body(
    "if o.solid && id != g.player && o.centre.distance(m.centre) < 2500 && widest_of_the_gaps(m, o).width <= 0 {\n  g()\n}",
    "if o.solid &&
    id != g.player &&
    o.centre.distance(m.centre) < 2500 &&
    widest_of_the_gaps(m, o).width <= 0 {
  g()
}",
  );
  check_body(
    "match w {\n  World.Earthlike | World.Desert | World.Shrouded | World.Molten | World.Hazy | World.Moon | World.Icy => true\n}",
    "match w {
  World.Earthlike | World.Desert | World.Shrouded | World.Molten | World.Hazy | World.Moon |
    World.Icy => true
}",
  );
}

#[test]
fn long_lines_that_stay() {
  // Lines are never joined, and a long string or comment is left alone.
  unchanged("fn f() {\n  g(\n    1,\n    2,\n  )\n}\n");
  let long = "a ".repeat(60);
  unchanged(&format!("// {}\n", long.trim()));
  check_body(&format!("print(\"{long}\")"), &format!("print(\"{long}\")"));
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
