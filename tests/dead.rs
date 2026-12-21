//! What `pithy dead` reports.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use pithy::dead::{self, Project};

/// Writes a project's files to a new directory, runs `pithy dead` there
/// with `args`, and returns its exit code and standard output.
fn dead(name: &str, files: &[(&str, &str)], args: &[&str]) -> (i32, String) {
  let root = std::env::temp_dir().join(format!("pithy-dead-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&root);
  for (path, text) in files {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
  }
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("dead")
    .args(args)
    .current_dir(&root)
    .output()
    .unwrap();
  let _ = fs::remove_dir_all(&root);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(stderr.is_empty(), "{stderr}");
  (
    out.status.code().unwrap_or(-1),
    String::from_utf8(out.stdout).unwrap(),
  )
}

const MOD: (&str, &str) = ("pithy.mod", "module shop\n");

const GEOM: (&str, &str) = (
  "geom/geom.pithy",
  "\
pub struct Point { pub x: i64 }
pub struct Lost { x: i64 }
pub const LIMIT = 3
const SPARE = 4
var count = 0

pub fn for_main(p: Point): i64 { return p.x + LIMIT }
pub fn for_tool(): i64 { return helper() }
fn helper(): i64 { return 1 }
pub fn for_tests(): i64 { return only_tests_need() }
fn only_tests_need(): i64 { return 2 }
fn ping(n: i64): i64 { return if n == 0 { 0 } else { pong(n - 1) } }
fn pong(n: i64): i64 { return ping(n) }
fn str(p: Point): String { return describe() }
fn describe(): String { return \"point\" }
fn str(l: Lost): String { return \"lost\" }
",
);

const MAIN: (&str, &str) = (
  "main.pithy",
  "import \"shop/geom\"\n\nfn main() {\n  print(geom.for_main(geom.Point { x: 1 }))\n}\n",
);

const TOOL: (&str, &str) = (
  "tool/main.pithy",
  "import \"shop/geom\"\n\nfn main() {\n  print(geom.for_tool())\n}\n",
);

const TEST: (&str, &str) = (
  "geom/geom_test.pithy",
  "@test fn works() {\n  assert(for_tests() == 2)\n}\n\nfn left_over() {}\n",
);

const UNUSED: &str = "\
unused:
  geom/geom.pithy:2: struct Lost
  geom/geom.pithy:4: const SPARE
  geom/geom.pithy:5: var count
  geom/geom.pithy:12: fn ping
  geom/geom.pithy:13: fn pong
  geom/geom.pithy:16: fn str
  geom/geom_test.pithy:5: fn left_over
used only by tests:
  geom/geom.pithy:10: fn for_tests
  geom/geom.pithy:11: fn only_tests_need
";

#[test]
fn any_main_keeps_what_it_reaches() {
  let files = [MOD, GEOM, MAIN, TOOL, TEST];
  assert_eq!(dead("mains", &files, &[]), (1, UNUSED.to_string()));
  // The rest of the project still counts when one package is asked about.
  assert_eq!(dead("package", &files, &["geom"]), (1, UNUSED.to_string()));
  assert_eq!(dead("clean", &files, &["tool"]), (0, String::new()));
}

#[test]
fn a_library_keeps_what_is_pub() {
  let (code, out) = dead("library", &[MOD, GEOM], &[]);
  assert_eq!(code, 1);
  let expected = "\
unused:
  geom/geom.pithy:4: const SPARE
  geom/geom.pithy:5: var count
  geom/geom.pithy:12: fn ping
  geom/geom.pithy:13: fn pong
";
  assert_eq!(out, expected);
}

#[test]
fn code_only_tests_use_is_no_failure() {
  let main = "fn main() {}\nfn half(n: i64): i64 { return n / 2 }\n";
  let test = "@test fn halves() {\n  assert(half(4) == 2)\n}\n";
  let files = [("main.pithy", main), ("main_test.pithy", test)];
  let expected = "used only by tests:\n  main.pithy:2: fn half\n";
  assert_eq!(dead("tests", &files, &[]), (0, expected.to_string()));
}

#[test]
fn generic_functions_and_traits() {
  let main = "\
trait Area {
  fn area(x: Self): i64
}
trait Other {
  fn other(x: Self): i64
}
struct Square { side: i64 }
fn area(s: Square): i64 { return squared(s.side) }
fn other(s: Square): i64 { return 0 }
fn squared(n: i64): i64 { return n * n }
fn show[T: Area](x: T): i64 { return x.area() }
fn never[T: Other](x: T): i64 { return x.other() }
fn double[T: Int](n: T): T { return wide(n) }
{wides}fn main() {
  print(show(Square { side: 2 }))
  print(double(2))
}
";
  // `double` calls a different `wide` for each integer type.
  let wides: String = [
    "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize",
  ]
  .iter()
  .map(|t| format!("fn wide(n: {t}): {t} {{ return n }}\n"))
  .collect();
  let main = &main.replace("{wides}", &wides);
  let (code, out) = dead("generic", &[("main.pithy", main)], &[]);
  assert_eq!(code, 1);
  assert!(out.contains("trait Other"), "{out}");
  assert!(out.contains("fn never"), "{out}");
  assert!(out.contains("fn other"), "{out}");
  assert!(!out.contains("area"), "{out}");
  assert!(!out.contains("wide"), "{out}");
  assert!(!out.contains("fn squared"), "{out}");
}

#[test]
fn names_in_a_file_for_another_system_are_uses() {
  let other = if cfg!(target_os = "macos") {
    "host_linux.pithy"
  } else {
    "host_macos.pithy"
  };
  let files = [
    (
      "main.pithy",
      "fn main() {}\nfn there() {}\nfn nowhere() {}\n",
    ),
    (other, "fn start() { there() }\n"),
  ];
  let expected = "unused:\n  main.pithy:3: fn nowhere\n";
  assert_eq!(dead("systems", &files, &[]), (1, expected.to_string()));
}

#[test]
fn c_bindings_are_counted_unless_their_file_is_named() {
  let glue = "extern fn one(): i32\nextern fn two(): i32\nconst FLAG = 1\nfn helper() {}\n";
  let files = [("main.pithy", "fn main() {}\n"), ("glue.pithy", glue)];
  let expected = "\
unused:
  glue.pithy:4: fn helper
unused C bindings:
  glue.pithy: 3 C bindings, listed by `pithy dead glue.pithy`
";
  assert_eq!(dead("bindings", &files, &[]), (1, expected.to_string()));
  // They are no failure on their own.
  let only = [files[0], ("glue.pithy", "extern fn one(): i32\n")];
  let expected = "\
unused C bindings:
  glue.pithy: 1 C bindings, listed by `pithy dead glue.pithy`
";
  assert_eq!(dead("only_bindings", &only, &[]), (0, expected.to_string()));
  let files = [MOD, files[0], files[1]];
  let expected = "\
unused:
  glue.pithy:4: fn helper
unused C bindings:
  glue.pithy:1: extern fn one
  glue.pithy:2: extern fn two
  glue.pithy:3: const FLAG
";
  let got = dead("binding_file", &files, &["glue.pithy"]);
  assert_eq!(got, (1, expected.to_string()));
}

/// Deletes from the project's source what is reported, and the names from
/// the imports that list them. Returns how many declarations it deleted, or
/// `None` for a project with errors.
fn delete_unused(project: &mut Project) -> Option<usize> {
  let unused = dead::find(project).ok()?.unused;
  let mut kept = String::new();
  for f in project.packages.iter_mut().flat_map(|p| &mut p.files) {
    let mut found: Vec<_> = unused.iter().filter(|d| d.file == f.name).collect();
    found.sort_by_key(|d| std::cmp::Reverse(d.source.start));
    for d in found {
      f.text.replace_range(d.source.clone(), "");
    }
    kept += &f.text;
  }
  // Another function may still have the name.
  let mut names: HashSet<&str> = unused.iter().map(|d| d.name.as_str()).collect();
  for word in ["fn ", "type "] {
    for (at, _) in kept.match_indices(word) {
      let rest = &kept[at + word.len()..];
      let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_');
      names.remove(&rest[..end.unwrap_or(rest.len())]);
    }
  }
  for f in project.packages.iter_mut().flat_map(|p| &mut p.files) {
    f.text = without(&f.text, &names);
  }
  Some(unused.len())
}

/// A file's text, without these names in the lists of its imports, which
/// can go on for several lines.
fn without(text: &str, names: &HashSet<&str>) -> String {
  let mut out = String::new();
  let mut rest = text;
  while let Some(line) = rest.split_inclusive('\n').next() {
    let list = (line.starts_with("import"))
      .then(|| line.find('{').zip(rest.find('}')))
      .flatten();
    let Some((open, close)) = list else {
      out += line;
      rest = &rest[line.len()..];
      continue;
    };
    let kept: Vec<&str> = (rest[open + 1..close].split(','))
      .map(str::trim)
      .filter(|n| !n.is_empty() && !names.contains(n.split(' ').next().unwrap()))
      .collect();
    out += &rest[..open];
    if !kept.is_empty() {
      out += &format!("{{ {} }}", kept.join(", "));
    }
    rest = &rest[close + 1..];
  }
  out
}

/// Cuts the second half of the statements from every `main`, so that much
/// of what the project declares becomes unused.
fn halve_mains(project: &mut Project) {
  for f in project.packages.iter_mut().flat_map(|p| &mut p.files) {
    let Some(main) = f.text.find("fn main(") else {
      continue;
    };
    let Some(end) = f.text[main..].find("\n}").map(|at| main + at) else {
      continue;
    };
    // A statement of the body itself starts two spaces in.
    let starts: Vec<usize> = (f.text[main..end].match_indices("\n  "))
      .map(|(at, _)| main + at)
      .filter(|at| f.text[at + 3..].starts_with(|c: char| c.is_alphabetic()))
      .collect();
    if let Some(&cut) = starts.get(starts.len() / 2) {
      f.text.replace_range(cut..end, "");
    }
  }
}

/// Deletes what is unused in one input's projects, as they are and with
/// half of each `main`, and checks what is left. One with errors, as a
/// `main` that no longer returns has, is passed over.
/// Returns how many projects and declarations there were, and what failed.
fn delete_and_check(input: &Path) -> (usize, usize, String) {
  let (mut checked, mut deleted, mut failed) = (0, 0, String::new());
  let whole = dead::projects(input).unwrap_or_default();
  let mut halved = dead::projects(input).unwrap_or_default();
  halved.iter_mut().for_each(halve_mains);
  for mut project in whole.into_iter().chain(halved) {
    let Some(count) = delete_unused(&mut project) else {
      continue;
    };
    checked += 1;
    deleted += count;
    match dead::find(&project) {
      Ok(report) => {
        for d in report.unused {
          failed += &format!("{}: `{}` is unused only after deleting\n", d.file, d.name);
        }
      }
      Err(failure) => failed += &format!("{}\n{failure}\n", input.display()),
    }
  }
  (checked, deleted, failed)
}

/// What is reported can all be deleted, in every test case and example.
#[test]
fn what_is_unused_can_be_deleted() {
  let root = Path::new(env!("CARGO_MANIFEST_DIR"));
  let mut inputs: Vec<PathBuf> = Vec::new();
  for dir in ["tests/cases", "examples", "bench"] {
    for entry in fs::read_dir(root.join(dir)).unwrap() {
      let path = entry.unwrap().path();
      if path.is_dir() || path.extension().is_some_and(|e| e == "pithy") {
        inputs.push(path);
      }
    }
  }
  inputs.sort();
  let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
  let next = AtomicUsize::new(0);
  let results: Vec<_> = std::thread::scope(|scope| {
    let work = || {
      std::iter::from_fn(|| inputs.get(next.fetch_add(1, Ordering::Relaxed)))
        .map(|input| delete_and_check(input))
        .collect::<Vec<_>>()
    };
    let running: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
    (running.into_iter())
      .flat_map(|t| t.join().unwrap())
      .collect()
  });
  let checked: usize = results.iter().map(|r| r.0).sum();
  let deleted: usize = results.iter().map(|r| r.1).sum();
  let failed: String = results.into_iter().map(|r| r.2).collect();
  println!("deleted {deleted} from {checked} projects");
  assert!(failed.is_empty(), "{failed}");
  assert!(checked > 300 && deleted > 300, "{checked} {deleted}");
}
