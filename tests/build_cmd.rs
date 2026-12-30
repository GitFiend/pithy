//! What `pithy build` names the executable when given no `-o`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A new, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("pithy-build-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  dir
}

const MAIN: &str = "fn main() {\n  print(\"hi\")\n}\n";

/// Runs `pithy build` with `args` in `dir`, and returns the names of the
/// files in `dir` after it, in order.
fn build(dir: &Path, args: &[&str]) -> Vec<String> {
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("build")
    .args(args)
    .current_dir(dir)
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "{}",
    String::from_utf8_lossy(&out.stderr)
  );
  let mut names: Vec<String> = fs::read_dir(dir)
    .unwrap()
    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
    .collect();
  names.sort();
  names
}

#[test]
fn a_project_is_named_by_its_module() {
  let dir = scratch("module");
  let root = dir.join("shop-cli");
  fs::create_dir_all(root.join("tool")).unwrap();
  fs::write(root.join("pithy.mod"), "module shop\n").unwrap();
  fs::write(root.join("main.pithy"), MAIN).unwrap();
  fs::write(root.join("tool/main.pithy"), MAIN).unwrap();

  assert!(build(&root, &[]).contains(&"shop".to_string()));
  // A package below the root by the last part of its import path,
  // `shop/tool`.
  assert!(build(&root.join("tool"), &[]).contains(&"tool".to_string()));
  // Built from elsewhere, into the current directory.
  assert!(build(&dir, &["shop-cli"]).contains(&"shop".to_string()));
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_directory_outside_a_project_is_named_by_itself() {
  let dir = scratch("plain");
  let prog = dir.join("hello");
  fs::create_dir_all(&prog).unwrap();
  fs::write(prog.join("main.pithy"), MAIN).unwrap();
  assert_eq!(build(&prog, &[]), ["hello", "main.pithy"]);
  fs::remove_dir_all(&dir).unwrap();
}

/// Runs the program at `exe` and returns its standard output.
fn output_of(exe: &Path) -> String {
  let out = Command::new(exe).output().unwrap();
  assert!(out.status.success());
  String::from_utf8(out.stdout).unwrap()
}

#[test]
fn every_kind_of_build_runs_the_same() {
  let dir = scratch("modes");
  let prog = dir.join("hello");
  fs::create_dir_all(&prog).unwrap();
  fs::write(prog.join("main.pithy"), MAIN).unwrap();
  fs::write(
    prog.join("util.pithy"),
    "fn unused(): i64 {\n  return 1\n}\n",
  )
  .unwrap();
  build(&prog, &["-o", "dev"]);
  build(&prog, &["--fast", "-o", "fast"]);
  build(&prog, &["--release", "-o", "release"]);
  assert_eq!(output_of(&prog.join("dev")), "hi\n");
  assert_eq!(output_of(&prog.join("fast")), "hi\n");
  assert_eq!(output_of(&prog.join("release")), "hi\n");
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_builds_take_release() {
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(["fmt", "--release"])
    .output()
    .unwrap();
  assert!(!out.status.success());
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.contains("only `build`, `run`, `test` and `install` take `--release`"),
    "{stderr}"
  );
}

#[test]
fn a_build_is_fast_or_for_release_but_not_both() {
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(["build", "--fast", "--release"])
    .output()
    .unwrap();
  assert!(!out.status.success());
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.starts_with("`--fast` and `--release` are two ways to build"),
    "{stderr}"
  );
}

#[test]
fn a_fast_build_uses_the_compiler_in_cc() {
  let dir = scratch("fast-cc");
  fs::write(dir.join("main.pithy"), MAIN).unwrap();
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(["build", "--fast"])
    .current_dir(&dir)
    .env("CC", "no-such-compiler")
    .output()
    .unwrap();
  assert!(!out.status.success());
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.contains("cannot run the C compiler `no-such-compiler`"),
    "{stderr}"
  );
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_change_to_a_constant_changes_only_the_c_of_files_that_use_it() {
  let files = |table: &str| -> Vec<String> {
    let source = |name: &str, text: String| pithy::Source {
      name: name.to_string(),
      text,
    };
    let package = pithy::Package {
      path: String::new(),
      files: vec![
        source(
          "main.pithy",
          "fn main() {\n  print(total() + other())\n}\n".to_string(),
        ),
        source(
          "table.pithy",
          format!(
            "const TABLE: Vec[i64] = {table}\n\nfn total(): i64 {{\n  return TABLE[0] + TABLE[1]\n}}\n"
          ),
        ),
        source(
          "other.pithy",
          "fn other(): i64 {\n  return 1\n}\n".to_string(),
        ),
      ],
      c_files: Vec::new(),
      links: Vec::new(),
    };
    pithy::compile("t", &[package], pithy::Options::default())
      .unwrap_or_else(|e| panic!("{e}"))
      .files()
  };
  let (before, after) = (files("[1, 2]"), files("[1, 3]"));
  let changed: Vec<&String> = (before.iter().zip(&after))
    .filter(|(a, b)| a != b)
    .map(|(_, b)| b)
    .collect();
  assert_eq!(changed.len(), 1, "{changed:?}");
  assert!(changed[0].contains("p_total(void) {"), "{}", changed[0]);
}

/// Another way to write a program's path finds what the first compiled,
/// all but the one C file that names the program.
#[test]
fn the_path_given_does_not_change_the_cache() {
  let dir = scratch("spelling");
  fs::create_dir_all(dir.join("hello")).unwrap();
  let main = "fn main() {\n  print(twice(2))\n}\n";
  fs::write(dir.join("hello/main.pithy"), main).unwrap();
  let twice = "fn twice(n: i64): i64 {\n  return n * 2\n}\n";
  fs::write(dir.join("hello/twice.pithy"), twice).unwrap();
  let test = "@test fn doubles() {\n  assert_eq(twice(2), 4)\n}\n";
  fs::write(dir.join("hello/twice_test.pithy"), test).unwrap();
  let objects = |path: &str| {
    let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
      .args(["test", path])
      .env("XDG_CACHE_HOME", dir.join("cache"))
      .current_dir(&dir)
      .output()
      .unwrap();
    assert!(out.status.success());
    fs::read_dir(dir.join("cache/pithy/obj"))
      .unwrap()
      .filter(|e| e.as_ref().unwrap().path().extension().unwrap() == "o")
      .count()
  };
  let first = objects("hello");
  assert!(first >= 3, "{first}");
  assert_eq!(objects("./hello"), first + 1);
  fs::remove_dir_all(&dir).unwrap();
}
