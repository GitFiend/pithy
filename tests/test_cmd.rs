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
    ".\nok    twice_works\n1 passed, 0 failed\n\ncalc\n{CALC}\ntext\nok    joins\n1 passed, 0 failed\n"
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
