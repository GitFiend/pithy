//! What `pithy check` finds, and that it compiles no C.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A new, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("pithy-check-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  dir
}

/// Runs `pithy check` with `args` in `dir`, with a C compiler that always
/// fails, and returns its exit code and standard error.
fn check(dir: &Path, args: &[&str]) -> (i32, String) {
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("check")
    .args(args)
    .current_dir(dir)
    .env("CC", "false")
    .output()
    .unwrap();
  assert!(
    out.stdout.is_empty(),
    "{}",
    String::from_utf8_lossy(&out.stdout)
  );
  (
    out.status.code().unwrap_or(-1),
    String::from_utf8(out.stderr).unwrap(),
  )
}

const GEOM_ERROR: &str = "\
geom/geom.pithy:2:10: error: `*` needs operands of the same type, found `i64` and `String`
      return n * \"2\"
             ^^^^^^^
";

const TEST_ERROR: &str = "\
geom/geom_test.pithy:2:17: error: expected `bool`, found `i64`
      let x: bool = 1
                    ^
";

/// A project of two programs, `shop` and `shop/tool`, that both import the
/// library `shop/geom`, which has an error and so does its test file.
/// `name` names the test's directory.
fn shop(name: &str) -> PathBuf {
  let root = scratch(name);
  fs::create_dir_all(root.join("geom")).unwrap();
  fs::create_dir_all(root.join("tool")).unwrap();
  let main = "import \"shop/geom\"\n\nfn main() {\n  print(geom.twice(2))\n}\n";
  fs::write(root.join("pithy.mod"), "module shop\n").unwrap();
  fs::write(root.join("main.pithy"), main).unwrap();
  fs::write(root.join("tool/main.pithy"), main).unwrap();
  fs::write(
    root.join("geom/geom.pithy"),
    "pub fn twice(n: i64): i64 {\n  return n * \"2\"\n}\n",
  )
  .unwrap();
  fs::write(
    root.join("geom/geom_test.pithy"),
    "@test fn twice_works() {\n  let x: bool = 1\n}\n",
  )
  .unwrap();
  root
}

#[test]
fn every_package_below_a_directory() {
  let root = shop("below");
  // The error in `geom` is shown once, though three packages have it.
  let expected = format!("{GEOM_ERROR}{TEST_ERROR}");
  assert_eq!(check(&root, &[]), (1, expected.clone()));
  assert_eq!(check(&root, &["."]), (1, expected));
}

#[test]
fn a_library_needs_no_main() {
  let root = shop("library");
  let expected = format!("{GEOM_ERROR}{TEST_ERROR}");
  assert_eq!(check(&root, &["geom"]), (1, expected));
  // A file alone, without the package's test files.
  assert_eq!(
    check(&root, &["geom/geom.pithy"]),
    (1, GEOM_ERROR.to_string())
  );
}

#[test]
fn a_program_without_errors() {
  let root = shop("clean");
  fs::write(
    root.join("geom/geom.pithy"),
    "pub fn twice(n: i64): i64 {\n  return n * 2\n}\n",
  )
  .unwrap();
  fs::write(
    root.join("geom/geom_test.pithy"),
    "@test fn twice_works() {\n  assert(twice(2) == 4)\n}\n",
  )
  .unwrap();
  assert_eq!(check(&root, &[]), (0, String::new()));
  // Nothing is built.
  assert!(!root.join("shop").exists());
}

#[test]
fn a_directory_without_pithy_files() {
  let root = scratch("none");
  let (code, stderr) = check(&root, &["."]);
  assert_eq!(code, 1);
  assert!(
    stderr.starts_with("there are no .pithy files in "),
    "{stderr}"
  );
}

#[test]
fn it_takes_no_build_options() {
  let root = shop("options");
  let (code, stderr) = check(&root, &["-o", "x"]);
  assert_eq!(code, 1);
  assert!(stderr.starts_with("only `build` takes `-o`"), "{stderr}");
  // `--release`, which only builds take, is in build_cmd.rs.
}

#[test]
fn a_function_nothing_calls_is_checked_to_the_end() {
  let root = scratch("uncalled");
  let grow = "fn grow[T](x: T, n: i64) {\n  if n > 0 { grow([x], n - 1) }\n}\n";
  let main = format!("{grow}fn uncalled() {{ grow(1, 2) }}\nfn main() {{}}\n");
  fs::write(root.join("main.pithy"), main).unwrap();
  let (code, stderr) = check(&root, &[]);
  assert_eq!(code, 1);
  assert!(stderr.contains("endless series"), "{stderr}");
}

#[test]
fn an_error_that_names_a_type_is_shown_and_logged_once() {
  let root = shop("types");
  // `geom`'s own check names the type `P`, and the programs' `geom.P`.
  fs::write(
    root.join("geom/geom.pithy"),
    "pub struct P { x: i64 }\n\npub fn twice(n: i64): i64 {\n  return [P { x: n }].nope()\n}\n",
  )
  .unwrap();
  fs::remove_file(root.join("geom/geom_test.pithy")).unwrap();
  let log = root.join("log");
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("check")
    .current_dir(&root)
    .env("PITHY_DIAG_LOG", &log)
    .output()
    .unwrap();
  let stderr = String::from_utf8(out.stderr).unwrap();
  assert_eq!(out.status.code(), Some(1));
  assert_eq!(
    stderr.matches("there is no function `nope`").count(),
    1,
    "{stderr}"
  );
  let line = fs::read_to_string(log.join("log.jsonl")).unwrap();
  assert_eq!(line.matches("\"msg\":").count(), 1, "{line}");
}
