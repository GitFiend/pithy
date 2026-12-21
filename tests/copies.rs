//! What `--copies` reports: which writes copied a shared buffer, and the
//! line of the program each is counted for.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const HEADING: &str = "shared buffers copied by a write:";

struct Run {
  code: Option<i32>,
  stdout: String,
  stderr: String,
}

/// Runs `pithy <command> --copies` on a program of the given files.
fn pithy(name: &str, command: &[&str], files: &[(&str, &str)]) -> Run {
  let dir: PathBuf =
    std::env::temp_dir().join(format!("pithy-copies-test-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  for (file, text) in files {
    fs::write(dir.join(file), text).unwrap();
  }
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(command)
    .arg("--copies")
    .current_dir(&dir)
    .output()
    .unwrap();
  let _ = fs::remove_dir_all(&dir);
  Run {
    code: out.status.code(),
    stdout: String::from_utf8(out.stdout).unwrap(),
    stderr: String::from_utf8(out.stderr).unwrap(),
  }
}

/// Runs a program whose lines end in `// copies: <n> <type>` where the
/// report must have that, and nowhere else.
#[track_caller]
fn check(name: &str, program: &str) {
  let mut expected: Vec<String> = Vec::new();
  for (i, line) in program.lines().enumerate() {
    if let Some((_, want)) = line.split_once("// copies: ") {
      let (n, ty) = want.split_once(' ').unwrap();
      expected.push(format!("main.pithy:{} {n} {ty}", i + 1));
    }
  }
  for mode in [&["run"][..], &["run", "--release"], &["run", "--sanitize"]] {
    let run = pithy(name, mode, &[("main.pithy", program)]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let mut got: Vec<String> = run
      .stderr
      .lines()
      .filter(|l| l.starts_with("  "))
      .map(|l| {
        let mut words = l.split_whitespace();
        let n = words.next().unwrap();
        let at = l.find("main.pithy:").expect(l);
        let mut parts = l[at..].splitn(2, ' ');
        let at = parts.next().unwrap();
        let ty = parts.next().unwrap().trim_start();
        let ty = ty.split("  ").next().unwrap();
        format!("{at} {n} {ty}")
      })
      .collect();
    got.sort();
    let mut want = expected.clone();
    want.sort();
    assert_eq!(got, want, "{mode:?}\n{}", run.stderr);
  }
}

#[test]
fn each_kind_of_buffer() {
  check(
    "kinds",
    r#"
enum List { End Cons(i64, List) }

fn main() {
  let v = [1, 2, 3]
  var w = v
  w[0] = 9 // copies: 1 Vec[i64]
  w[1] = 9
  var m: Map[i64, i64] = []
  m[1] = 1
  let n = m
  m[2] = 2 // copies: 1 Map[i64, i64]
  let s = 7.str()
  var t = s
  t += "x" // copies: 1 String
  t += "y"
  let a = List.Cons(1, List.Cons(2, List.End))
  var b = a
  if mut List.Cons(_, rest) = b { // copies: 1 List
    if mut List.Cons(x, _) = rest { x = 5 }
  }
  print(v.len + w.len + m.len + n.len + s.len + t.len)
  match a { List.Cons(x, _) => print(x) _ => {} }
  match b { List.Cons(x, _) => print(x) _ => {} }
}
"#
    .replace("print(x) _ =>", "print(x)\n _ =>")
    .as_str(),
  );
}

#[test]
fn a_list_in_a_map_changed_through_a_local() {
  check(
    "map",
    "
fn main() {
  var m: Map[i64, Vec[i64]] = []
  for i in 0..100 {
    var list = m[i % 4 else []]
    list.push(i) // copies: 96 Vec[i64]
    m[i % 4] = list
    m[9 else []].push(i)
  }
  print(m.len)
}
",
  );
}

/// A copy in a library function is its caller's, also after the function
/// has called back into the program.
#[test]
fn a_copy_in_the_library_is_the_callers() {
  check(
    "library",
    "
fn keep(x: i64): bool {
  return x > 1
}

fn main() {
  let v = [3, 1, 2]
  var w = v
  w.sort() // copies: 1 Vec[i64]
  var u = v
  u.insert(0, 5) // copies: 1 Vec[i64]
  var r = v
  r.retain(fn(x) {
    return keep(x)
  })
  var o = v
  let n = keep(1)
  o.push(if n { 1 } else { 2 }) // copies: 1 Vec[i64]
  print(v.len + w.len + u.len + r.len + o.len)
}
"
    .replace("r.retain(fn(x) {", "r.retain(fn(x) { // copies: 1 Vec[i64]")
    .as_str(),
  );
}

/// Cutting a shared `Vec` short copies only what stays.
#[test]
fn truncate_copies_what_it_keeps() {
  let run = pithy(
    "truncate",
    &["run", "--sanitize"],
    &[(
      "main.pithy",
      r#"
fn main() {
  let v = ["a".upper(), "b".upper(), "c".upper()]
  var cleared = v
  cleared.clear()
  cleared.push("d")
  var cut = v
  cut.truncate(1)
  cut.push("e")
  print(v)
  print(cleared)
  print(cut)
}
"#,
    )],
  );
  assert_eq!(run.stdout, "[A, B, C]\n[d]\n[A, e]\n");
  assert_eq!(
    run.stderr,
    format!("{HEADING}\n  1 copy    8 B  main.pithy:8  Vec[String]  cut.truncate(1)\n")
  );
}

/// Making a new value is not a copy of a shared one.
#[test]
fn what_is_not_counted() {
  let run = pithy(
    "none",
    &["run"],
    &[(
      "main.pithy",
      r#"
fn main() {
  let a = 1.str()
  let b = a + "x" + 2.str()
  var part = b[1..]
  part += "z"
  var lit = "abc"
  lit += a
  var moved = b
  moved += "!"
  print(a + part + lit + moved)
}
"#,
    )],
  );
  assert_eq!(run.stdout, "1x2zabc11x2!\n");
  assert_eq!(run.stderr, "no shared buffer was copied\n");
}

#[test]
fn the_report() {
  let run = pithy(
    "report",
    &["run"],
    &[(
      "main.pithy",
      "fn main() {\n  let v = [1, 2, 3]\n  for i in 0..1000 {\n    var w = v\n    w.push(i)\n  }\n  print(v.len)\n}\n",
    )],
  );
  assert_eq!(run.stdout, "3\n");
  assert_eq!(
    run.stderr,
    format!("{HEADING}\n  1,000 copies  24.0 kB  main.pithy:5  Vec[i64]  w.push(i)\n")
  );
}

/// The counts are kept however the program ends.
#[test]
fn a_program_that_does_not_reach_its_end() {
  for (name, last, code) in [
    ("trap", "assert(false)", 101),
    ("exit", "os.exit(3)", 3),
    ("abort", "abort()", 1),
  ] {
    let program = format!(
      "import \"os\"\nextern fn abort()\nfn main() {{\n  let v = [1]\n  var w = v\n  w.push(2)\n  os.eprint((v.len + w.len).str())\n  if w.len == 2 {{ {last} }}\n}}\n"
    );
    let run = pithy(name, &["run"], &[("main.pithy", &program)]);
    assert_eq!(run.code, Some(code), "{}", run.stderr);
    assert!(run.stderr.contains("main.pithy:6"), "{}", run.stderr);
  }
}

/// Each test is a process of its own, and the report is of them all.
#[test]
fn tests_are_counted_together() {
  let run = pithy(
    "tests",
    &["test"],
    &[
      (
        "a.pithy",
        "fn grow(v: Vec[i64]): Vec[i64] {\n  var w = v\n  w.push(1)\n  return w\n}\n",
      ),
      (
        "a_test.pithy",
        "@test fn one() {\n  let v = [1]\n  assert_eq(grow(v).len + v.len, 3)\n}\n@test fn two() {\n  let v = [1]\n  assert_eq(grow(v).len + v.len, 4)\n}\n",
      ),
    ],
  );
  assert_eq!(run.code, Some(1));
  assert!(run.stdout.contains("1 passed, 1 failed"), "{}", run.stdout);
  assert!(
    run.stderr.contains("2 copies  16 B  ") && run.stderr.contains("a.pithy:3"),
    "{}",
    run.stderr
  );
}

/// The rest are summed up, not left out unsaid.
#[test]
fn many_places() {
  let mut program = "fn main() {\n  let v = [1]\n".to_string();
  for i in 0..23 {
    program += &format!("  var w{i} = v\n  w{i}.push(1)\n");
  }
  program += "  print(v.len)\n}\n";
  let run = pithy("many", &["run"], &[("main.pithy", &program)]);
  assert_eq!(run.stderr.lines().count(), 22, "{}", run.stderr);
  assert!(
    run
      .stderr
      .ends_with("  and 3 copies more, 24 B in all, at 3 other places\n"),
    "{}",
    run.stderr
  );
}
