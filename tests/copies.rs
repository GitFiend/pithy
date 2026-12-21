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

#[test]
fn a_value_taken_out_in_a_branch_is_moved() {
  check(
    "branch",
    r#"
struct Job { name: String, data: Vec[i64] }

fn job(n: i64): Job {
  var data: Vec[i64] = []
  for i in 0..n { data.push(i) }
  return Job { name: "job" + n.str(), data: data }
}

fn find(n: i64): Option[Job] {
  if n < 0 { return Option.None }
  return Option.Some(job(n))
}

fn first(n: i64): Vec[i64] {
  if let Option.Some(j) = find(n) { return j.data }
  return []
}

fn tried(n: i64): Result[Job, String] {
  if n == 0 { return Result.Err("none" + "!") }
  return Result.Ok(job(n))
}

fn main() {
  var jobs = [job(1), job(2), job(3)]
  if let Option.Some(j) = jobs.pop() {
    var mine = j
    mine.data[0] = 9
    print(mine.data.len)
  }
  match jobs.pop() {
    Option.Some(j) => {
      var mine = j
      mine.data[0] = 9
      print(mine.data.len)
    }
    Option.None => {}
  }
  var kept: Vec[Job] = []
  for n in 1..4 {
    match find(n) {
      Option.Some(j) if j.data.len == 2 => print(j.name)
      Option.Some(j) => kept.push(j)
      Option.None => {}
    }
  }
  for mut j in kept { j.data[0] = 9 }
  var f = first(4)
  f[0] = 9
  let text = match tried(2) {
    Result.Ok(j) => j.name
    Result.Err(e) => e
  }
  print(text + f.len.str())
  // Used again, so it does have two owners.
  if let Option.Some(j) = find(3) {
    var mine = j
    mine.data[0] = 9 // copies: 1 Vec[i64]
    print(j.data[0] + mine.data[0])
  }
  // Read out of a variable, which keeps its own.
  let found = find(2)
  if let Option.Some(j) = found {
    var mine = j
    mine.data[0] = 9 // copies: 1 Vec[i64]
  }
  print(found.unwrap().data[0])
}
"#,
  );
}

#[test]
fn a_value_goes_through_a_channel_without_a_copy() {
  check(
    "channel",
    r#"
import "thread"

struct Picture { id: i64, name: String, pixels: Vec[i64] }

fn blank(id: i64): Picture {
  var pixels: Vec[i64] = []
  for _ in 0..100 { pixels.push(0) }
  return Picture { id: id, name: "p" + id.str(), pixels: pixels }
}

fn main() {
  let todo: thread.Chan[Picture] = thread.chan()
  let done: thread.Chan[Picture] = thread.chan()
  let painter = thread.spawn(fn() {
    while true {
      let Option.Some(p) = todo.recv() else { return }
      var mine = p
      for mut x in mine.pixels { x = mine.id }
      mine.name += "!"
      done.send(mine)
    }
  })
  for i in 0..5 { todo.send(blank(i)) }
  let p = blank(5)
  todo.send(p)
  todo.close()
  painter.join()
  done.close()
  var total = 0
  while !done.done() {
    if let Option.Some(p) = done.try_recv() {
      var mine = p
      mine.pixels[0] += 1
      total += mine.pixels[0] + mine.name.len
    }
  }
  print(total)
  let again: thread.Chan[Vec[i64]] = thread.chan()
  let pixels = [1, 2]
  again.send(pixels) // copies: 1 Vec[i64]
  print(pixels.len)
}
"#,
  );
}

#[test]
fn a_function_owns_what_it_stores() {
  check(
    "owned",
    r#"
import "thread"

struct Job { id: i64, data: Vec[i64] }

struct Pool { jobs: thread.Chan[Job], closed: bool, sent: i64 }

fn job(n: i64): Job {
  var data: Vec[i64] = []
  for i in 0..n { data.push(i) }
  return Job { id: n, data: data }
}

fn submit(mut p: Pool, j: Job) {
  if p.closed { return }
  if j.id > 0 {
    p.sent += 1
    p.jobs.send(j) // copies: 1 Vec[i64]
  }
}

// Passes on what it was given.
fn submit_all(mut p: Pool, first: Job, second: Job) {
  submit(mut p, first)
  p.submit(second)
}

fn relay[T: Send](c: thread.Chan[T], x: T) { c.send(x) }

// Changes what it was given, and gives it back.
fn with(j: Job, x: i64): Job {
  var mine = j
  mine.data.push(x) // copies: 1 Vec[i64]
  return mine
}

fn pick(a: Vec[i64], b: Vec[i64], first: bool): Vec[i64] {
  if first { return a }
  return b
}

struct Named { name: String, parts: Vec[String] }

fn named(name: String, parts: Vec[String]): Named {
  return Named { name: name, parts: parts }
}

fn total(j: Job): i64 {
  var sum = 0
  for x in j.data { sum += x }
  return sum
}

fn main() {
  var pool = Pool { jobs: thread.chan(), closed: false, sent: 0 }
  pool.submit(job(1))
  let held = job(2)
  pool.submit(held)
  submit_all(mut pool, job(3), job(4))
  relay(pool.jobs, job(5))
  for i in 6..9 {
    let j = job(i)
    if i != 7 { pool.submit(j) }
  }
  var sum = 0
  while true {
    let Option.Some(j) = pool.jobs.try_recv() else { break }
    var mine = j
    mine.data[0] = 1
    sum += total(mine)
  }
  print(sum)

  let grown = job(3).with(1).with(2)
  print(total(grown) + with(grown, 4).data.len) // the call was the last use
  var kept = job(2) // used after the call, so `with` copies it
  let more = with(kept, 5)
  kept.data[0] = 7
  print(total(kept) + total(more))

  var n = named("a", ["b", "c"])
  n.name += "!"
  n.parts[0] += "!"
  var p = pick([1], [2], false)
  p[0] = 3
  print(n.name + n.parts[0] + p[0].str())

  // Used after the call too, so `submit` copies it.
  let again = job(2)
  pool.submit(again)
  print(again.data.len)
}
"#,
  );
}
