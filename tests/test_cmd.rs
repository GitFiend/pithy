//! What `pithy test` does, run on the project in `tests/testing`.

use std::path::Path;
use std::process::Command;

/// Runs the compiler in `tests/testing` and returns its exit code, standard
/// output and standard error.
fn pithy(args: &[&str]) -> (i32, String, String) {
  let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testing");
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(args)
    .current_dir(dir)
    .output()
    .unwrap();
  (
    out.status.code().unwrap_or(-1),
    String::from_utf8(out.stdout).unwrap(),
    String::from_utf8(out.stderr).unwrap(),
  )
}

#[track_caller]
fn check(args: &[&str], code: i32, stdout: &str) {
  let (got_code, got, stderr) = pithy(args);
  assert!(
    got == stdout && got_code == code,
    "--- expected exit {code} and\n{stdout}--- got exit {got_code} and\n{got}--- stderr\n{stderr}"
  );
}

const CALC: &str = "\
ok    triples
ok    halves
FAIL  half_is_wrong
      shown
      trap: assertion failed: the values differ at calc/calc_test.pithy:16
        left:  4
        right: 5
FAIL  divides_by_zero
      trap: division by zero at calc/calc_test.pithy:21
ok    checks
3 passed, 2 failed
";

#[test]
fn every_package_below_a_directory() {
  let expected = format!(
    ".\nok    twice\n1 passed, 0 failed\n\ncalc\n{CALC}\ntext\nok    joins\n1 passed, 0 failed\n"
  );
  check(&["test", "."], 1, &expected);
  // With no path, the current directory.
  check(&["test"], 1, &expected);
}

#[test]
fn one_package() {
  check(&["test", "calc"], 1, CALC);
  check(&["test", "text"], 0, "ok    joins\n1 passed, 0 failed\n");
}

#[test]
fn a_filter() {
  check(
    &["test", "calc", "--filter", "tri"],
    0,
    "ok    triples\n1 passed, 0 failed, 4 left out by the filter\n",
  );
  // A word is a path, not a filter, so that a path can be left out.
  let (code, _, stderr) = pithy(&["test", "--filter", "joins"]);
  assert_eq!(code, 0, "{stderr}");
}

#[test]
fn only_test_takes_a_filter() {
  let (code, _, stderr) = pithy(&["run", "--filter", "tri"]);
  assert_eq!(code, 1);
  assert!(stderr.contains("only `test` takes `--filter`"), "{stderr}");
}

#[test]
fn one_file() {
  check(
    &["test", "text/text_test.pithy"],
    0,
    "ok    joins\n1 passed, 0 failed\n",
  );
}

/// A new project with these files, for one test, and what `pithy` with
/// `args` gives there: its exit code, standard output and standard error.
fn in_project(name: &str, files: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
  let root = std::env::temp_dir().join(format!("pithy-test-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&root);
  for (path, text) in files {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
  }
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(args)
    .current_dir(&root)
    .output()
    .unwrap();
  let _ = std::fs::remove_dir_all(&root);
  (
    out.status.code().unwrap_or(-1),
    String::from_utf8(out.stdout).unwrap(),
    String::from_utf8(out.stderr).unwrap(),
  )
}

/// One test file is tested as part of its package: it sees the package's
/// private names and what the other test files declare, but only its own
/// tests run.
#[test]
fn one_file_of_a_package() {
  let files = [
    ("pithy.mod", "module shop\n"),
    (
      "geom/geom.pithy",
      "fn twice(n: i64): i64 { return n * 2 }\n",
    ),
    (
      "geom/a_test.pithy",
      "import \"shop/geom/deep\"\n@test fn a() { assert_eq(helper(), 4 + deep.ZERO) }\n",
    ),
    (
      "geom/b_test.pithy",
      "fn helper(): i64 { return twice(2) }\n@test fn b() { assert(false) }\n",
    ),
    ("geom/deep/deep.pithy", "pub const ZERO: i64 = 0\n"),
    (
      "geom/deep/deep_test.pithy",
      "@test fn c() { assert(false) }\n",
    ),
  ];
  let passed = (
    0,
    "ok    a\n1 passed, 0 failed\n".to_string(),
    String::new(),
  );
  let args = ["test", "geom/a_test.pithy"];
  assert_eq!(in_project("one-file", &files, &args), passed);
  let args = ["check", "geom/a_test.pithy"];
  let checked = (0, String::new(), String::new());
  assert_eq!(in_project("one-file-check", &files, &args), checked);
}

#[test]
fn a_test_file_that_is_not_there() {
  let (code, _, stderr) = pithy(&["test", "calc/nothing_test.pithy"]);
  assert_eq!(code, 1);
  assert!(
    stderr.contains("cannot read calc/nothing_test.pithy"),
    "{stderr}"
  );
}

/// Packages are tested in parallel and shown in order, whichever finishes
/// first, and one that does not build does not stop the others.
#[test]
fn packages_are_shown_in_order() {
  let slow = "import \"time\"\n@test fn slow() { time.sleep_ms(300) }\n";
  let files = [
    ("a/a_test.pithy", slow),
    ("b/b_test.pithy", "@test fn b() { nothing() }\n"),
    ("c/c_test.pithy", "@test fn c() {}\n"),
  ];
  let (code, stdout, stderr) = in_project("order", &files, &["test"]);
  assert_eq!(
    stdout, "a\nok    slow\n1 passed, 0 failed\n\nb\n\nc\nok    c\n1 passed, 0 failed\n",
    "{stderr}"
  );
  assert!(stderr.contains("unknown function `nothing`"), "{stderr}");
  assert_eq!(code, 1);
}

/// The tests of one package run at once too, and are shown in order: the
/// first here ends only once the second has started.
#[test]
fn tests_of_a_package_overlap() {
  if pithy::cc::processors() < 2 {
    return;
  }
  let text = "import \"os\"
import \"time\"
@test fn waits() {
  for _ in 0..500 {
    if os.exists(\"started\") { return }
    time.sleep_ms(20)
  }
  assert(false)
}
@test fn starts() {
  print(\"shown\")
  os.write_file(\"started\", \"\").unwrap()
  assert(false)
}
@test fn last() {}
";
  let (code, stdout, stderr) = in_project("overlap", &[("a_test.pithy", text)], &["test"]);
  assert_eq!(
    stdout,
    "ok    waits\nFAIL  starts\n      shown\n      trap: assertion failed at a_test.pithy:13\nok    last\n2 passed, 1 failed\n",
    "{stderr}"
  );
  assert_eq!(code, 1);
}

#[test]
fn no_tests() {
  let (code, _, stderr) = pithy(&["test", "empty"]);
  assert_eq!(code, 1);
  assert!(
    stderr.contains("there are no test files, named `*_test.pithy`, in empty"),
    "{stderr}"
  );
}

/// The other commands leave test files out.
#[test]
fn run_leaves_tests_out() {
  check(&["run", "."], 0, "6\n");
  check(&["run"], 0, "6\n");
}

#[test]
fn no_pithy_files_in_the_current_directory() {
  let dir = std::env::temp_dir().join(format!("pithy-no-files-{}", std::process::id()));
  std::fs::create_dir_all(&dir).unwrap();
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("run")
    .current_dir(&dir)
    .output()
    .unwrap();
  let _ = std::fs::remove_dir(&dir);
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert!(
    stderr.contains("the current directory has no .pithy files"),
    "{stderr}"
  );
}

/// With the diagnostics log on, `pithy test` logs how each test turned out,
/// and shows the same as without it.
#[test]
fn the_log_holds_each_test() {
  let log = std::env::temp_dir().join(format!("pithy-test-log-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&log);
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(["test", "calc"])
    .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testing"))
    .env("PITHY_DIAG_LOG", &log)
    .output()
    .unwrap();
  let line = std::fs::read_to_string(log.join("log.jsonl")).unwrap_or_default();
  let _ = std::fs::remove_dir_all(&log);
  assert_eq!(String::from_utf8(out.stdout).unwrap(), CALC);
  let tests = &line[line.find(",\"tests\":").expect(&line)..];
  for expected in [
    r#"{"package":"calc","name":"triples","ok":true}"#,
    r#"{"package":"calc","name":"half_is_wrong","ok":false,"signal":0,"trap":"assertion failed: the values differ","loc":"calc/calc_test.pithy:16","output":"shown\ntrap: assertion failed: the values differ at calc/calc_test.pithy:16\n  left:  4\n  right: 5\n"}"#,
    r#"{"package":"calc","name":"divides_by_zero","ok":false,"signal":0,"trap":"division by zero","loc":"calc/calc_test.pithy:21","#,
    r#"{"package":"calc","name":"checks","ok":true}]}"#,
  ] {
    assert!(tests.contains(expected), "{expected}\nnot in\n{tests}");
  }
}
