//! What `pithy doc` prints.

use std::fs;
use std::path::{Path, PathBuf};

fn doc(target: &str) -> String {
  pithy::doc::doc(Some(target)).unwrap()
}

fn doc_err(target: &str) -> String {
  pithy::doc::doc(Some(target)).unwrap_err()
}

/// Writes the files of a project, and returns its directory.
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
  let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
    .join("doc")
    .join(name);
  let _ = fs::remove_dir_all(&dir);
  for (path, text) in files {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
  }
  dir
}

#[test]
fn index_lists_every_package() {
  let index = pithy::doc::doc(None).unwrap();
  let std = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/std");
  let packages: Vec<String> = fs::read_dir(std)
    .unwrap()
    .map(|e| e.unwrap().path())
    .filter(|p| p.is_dir())
    .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
    .collect();
  assert!(!packages.is_empty());
  for name in packages.iter().map(String::as_str).chain(["prelude"]) {
    let row = index
      .lines()
      .find(|l| l.split_whitespace().next() == Some(name))
      .unwrap_or_else(|| panic!("no `{name}` in:\n{index}"));
    assert!(row.split_whitespace().count() > 1, "no summary in {row:?}");
    assert!(doc(name).contains("fn "), "{name}");
  }
}

/// The `pithy` blocks of the quick reference are one program, which must
/// compile, so that the reference cannot drift from the language.
#[test]
fn quick_reference_compiles() {
  let text = doc("quick");
  assert!(text.starts_with("# Pithy quick reference\n"));
  let mut program = String::new();
  for block in text.split("```pithy\n").skip(1) {
    program.push_str(block.split("```").next().unwrap());
  }
  assert!(program.contains("fn main("));
  let package = pithy::Package {
    path: String::new(),
    files: vec![pithy::Source {
      name: "quick.pithy".to_string(),
      text: program,
    }],
    c_files: Vec::new(),
    links: Vec::new(),
  };
  if let Err(e) = pithy::compile("quick", &[package], pithy::Options::default()) {
    panic!("the quick reference does not compile:\n{e}");
  }
}

/// The quick reference ends with every package of the standard library and
/// the names in it, made from their source.
#[test]
fn quick_reference_lists_the_packages() {
  let text = doc("quick");
  let (_, list) = text
    .split_once("\n## The standard library\n")
    .expect("a list of the packages");
  for (package, name) in [
    ("prelude", "`shared`"),
    ("vec", "`retain`"),
    ("string", "`trim_end`"),
    ("map", "`keys`"),
    ("os", "`list_dir`"),
    ("math", "`hypot`"),
    ("time", "`now_ns`"),
  ] {
    let row = list
      .lines()
      .find(|l| l.starts_with(&format!("- **{package}**: ")))
      .unwrap_or_else(|| panic!("no row for `{package}` in:\n{list}"));
    assert!(row.contains(name), "no {name} in {row:?}");
  }
  // A name with overloads is listed once.
  let math = list.lines().find(|l| l.starts_with("- **math**")).unwrap();
  assert_eq!(math.matches("`abs`").count(), 1, "{math}");
}

#[test]
fn language_is_the_guide_and_the_tour() {
  let text = doc("language");
  assert!(text.starts_with("# The Pithy language\n"));
  assert!(text.contains("\n## Closures\n"));
  assert!(text.contains("\n## A tour\n"));
  assert!(text.ends_with("}\n```\n"));
}

#[test]
fn std_package_shows_only_what_is_public() {
  let os = doc("os");
  assert!(os.contains("\n// ---- files ----\n"));
  assert!(os.contains(
    "\n// The contents of a file, as bytes.\npub fn read_bytes(path: String): Result[Vec[u8], Error]\n"
  ));
  // Neither the bindings, their heading nor any body.
  for hidden in ["os_getenv", "the C side ----", "@name", "import", "return"] {
    assert!(!os.contains(hidden), "{hidden} in:\n{os}");
  }
  // A C symbol is left out, and overloads stay together.
  assert!(doc("math").contains(
    "\n// The cube root.\npub extern fn cbrt(x: f64): f64\npub extern fn cbrt(x: f32): f32\n\n"
  ));
}

#[test]
fn names() {
  let abs = "// package math, without function bodies

// `x` without its sign.
pub extern fn abs(x: f64): f64
pub extern fn abs(x: f32): f32

// The lesser and the greater of two integers, and the size of a signed one.
// `abs` traps on the most negative value, whose size its type cannot hold,
// as negating it does.
pub fn abs(x: i8): i8
pub fn abs(x: i16): i16
pub fn abs(x: i32): i32
pub fn abs(x: i64): i64
";
  assert_eq!(doc("math.abs"), abs);
  assert_eq!(doc("abs"), abs);
  assert_eq!(doc("Vec.push"), doc("vec.push"));
  // A comment set apart from its declaration is found, but not a heading.
  assert!(doc("prelude.Eq").contains("means `eq(a, b)`"));
  assert!(!doc("os.read_file").contains("----"));
  let remove = doc("remove");
  for package in ["map", "os", "vec"] {
    assert!(
      remove.contains(&format!("// package {package},")),
      "{remove}"
    );
  }
}

/// A name finds every declaration that starts with it.
#[test]
fn names_by_prefix() {
  let trim = doc("trim");
  for name in ["fn trim(", "fn trim_start(", "fn trim_end("] {
    assert!(trim.contains(name), "no {name} in:\n{trim}");
  }
  let pad = doc("string.pad");
  assert!(
    pad.contains("fn pad_start(") && pad.contains("fn pad_end("),
    "{pad}"
  );
}

#[test]
fn functions_the_compiler_writes_in_place() {
  let text = doc("print");
  assert!(text.contains("fn print[T: Str](x: T)"), "{text}");
  assert!(doc("assert_eq").contains("fn assert_eq[T: Eq](a: T, b: T)"));
  assert!(doc("hash").contains("fn hash(x: String): u64"));
}

#[test]
fn unknown_names() {
  assert!(doc_err("startswith").contains("close names: `string.starts_with`"));
  assert!(doc_err("to_upper").contains("`string.upper`"));
  assert!(doc_err("string.lstrip").contains("`string` has no `lstrip`"));
  assert!(doc_err("math.nope").contains("`math` has no `nope`"));
  // A type built into the language has no declaration.
  assert!(doc_err("never").contains("pithy doc language"));
  assert!(doc_err("no/such/dir").contains("not a file, a directory"));
}

#[test]
fn user_package() {
  let dir = project(
    "user",
    &[
      ("pithy.mod", "module game\n"),
      (
        "geom/a.pithy",
        r#"// Shapes. And more.
link "m"
import "math" {
    sqrt
}
// Not shown.
const SECRET = 1 // nor this

// A point.
@packed
pub struct Point {
    pub x: u8, // across
    pub y: u8
}

// A handle: { not the body }.
pub struct Handle[T] {
    // Private.
    id: i64, // private too

    // Which one.
    pub name: String, // its name
    count: i64
    @align(16) pub value: T
}

pub struct Opaque { id: i64 }

pub const LIMIT = 4 // at most
pub var count: i64 = 0
pub enum Kind { A, B(i64) }

// Far
// apart.

pub fn far(
    a: i64, // first
    b: [u8; LIMIT],
): i64 { // not shown
    return a
} // not shown

// For the one below.
fn hidden() {}
pub fn after_hidden() {}

check Point: Eq
pub trait Size { fn size(x: Self): i64 }
pub extern type File
@name("puts") pub unsafe extern fn put(s: cstr): i32"#,
      ),
      ("geom/b.pithy", "pub fn second() {}\n"),
    ],
  );
  let wanted = "// package game/geom, without function bodies

// Shapes. And more.

// A point.
@packed
pub struct Point {
    pub x: u8, // across
    pub y: u8
}

// A handle: { not the body }.
pub struct Handle[T] {
    // Which one.
    pub name: String // its name
    @align(16) pub value: T
    // and private fields
}

pub struct Opaque {
    // and private fields
}

pub const LIMIT = 4 // at most
pub var count: i64 = 0
pub enum Kind { A, B(i64) }

// Far
// apart.

pub fn far(
    a: i64, // first
    b: [u8; LIMIT],
): i64

pub fn after_hidden()

pub trait Size { fn size(x: Self): i64 }
pub extern type File
pub unsafe extern fn put(s: cstr): i32

pub fn second()
";
  let shown = doc(dir.join("geom").to_str().unwrap());
  assert_eq!(shown, wanted, "got:\n{shown}");
}

#[test]
fn user_package_errors() {
  let dir = project(
    "errors",
    &[
      ("empty/a.pithy", "fn main() {}\n"),
      ("bad/a.pithy", "\npub fn (\n"),
      ("lex/a.pithy", "pub fn f() {}\n#\n"),
    ],
  );
  let err = |name: &str| doc_err(dir.join(name).to_str().unwrap());
  assert!(err("empty").contains("has no `pub` declarations"));
  assert!(err("bad").contains("a.pithy:2:8: error: expected a function name"));
  assert!(err("lex").contains("a.pithy:2:1: error: unexpected character"));
}
