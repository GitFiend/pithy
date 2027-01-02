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

/// Runs `pithy` with `args` in `dir` and no `$CC`, and returns whether it
/// succeeded and what it printed to standard error.
fn pithy(dir: &Path, args: &[&str]) -> (bool, String) {
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(args)
    .env_remove("CC")
    .current_dir(dir)
    .output()
    .unwrap();
  let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
  (out.status.success(), stderr)
}

#[test]
fn a_target_chooses_the_files_for_its_system() {
  let dir = scratch("target-files");
  fs::write(dir.join("main.pithy"), "fn main() {\n  print(here())\n}\n").unwrap();
  let here = "fn here(): String {\n  return \"Windows\"\n}\n";
  fs::write(dir.join("here_windows.pithy"), here).unwrap();
  let (ok, err) = pithy(&dir, &["check", "--target", "windows-x86_64"]);
  assert!(ok, "{err}");
  if !cfg!(windows) {
    assert!(!pithy(&dir, &["check"]).0);
  }
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_target_has_to_be_one_it_builds_for() {
  let dir = scratch("target-unknown");
  let (ok, err) = pithy(&dir, &["build", "--target", "windows"]);
  assert!(!ok);
  assert!(err.starts_with("unknown target `windows`"), "{err}");
  assert!(err.contains("`windows-x86_64`"), "{err}");
  // It could not run the program.
  let (ok, err) = pithy(&dir, &["run", "--target", "windows-x86_64"]);
  assert!(!ok);
  assert!(err.contains("take `--target`"), "{err}");
  fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_compiler_for_this_system_is_not_used_for_windows() {
  let dir = scratch("target-cc");
  fs::write(dir.join("main.pithy"), MAIN).unwrap();
  let env = [("CC", Some("cc")), ("PITHY_UNUSED", None)];
  let err = failed_build(&dir, &["--target", "windows-x86_64"], env);
  assert!(err.contains("not for windows-x86_64"), "{err}");
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_program_for_windows_is_an_exe() {
  let dir = scratch("target-exe");
  let prog = dir.join("hello");
  fs::create_dir_all(&prog).unwrap();
  fs::write(prog.join("main.pithy"), MAIN).unwrap();
  let (ok, err) = pithy(&prog, &["build", "--release", "--target", "windows-x86_64"]);
  if !ok && err.contains("needs Zig") {
    eprintln!("SKIP a_program_for_windows_is_an_exe: {err}");
    return;
  }
  assert!(ok, "{err}");
  assert!(fs::read(prog.join("hello.exe")).unwrap().starts_with(b"MZ"));
  fs::remove_dir_all(&dir).unwrap();
}

/// What `pithy build` prints to standard error in `dir`, where it fails.
fn failed_build(dir: &Path, mode: &[&str], env: [(&str, Option<&str>); 2]) -> String {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_pithy"));
  cmd.arg("build").args(mode).current_dir(dir);
  for (name, value) in env {
    match value {
      Some(value) => cmd.env(name, value),
      None => cmd.env_remove(name),
    };
  }
  let out = cmd.output().unwrap();
  assert!(!out.status.success());
  String::from_utf8(out.stderr).unwrap()
}

/// The modes of a build, as its arguments.
const MODES: [&[&str]; 3] = [&[], &["--fast"], &["--release"]];

#[test]
fn every_build_uses_the_compiler_in_cc() {
  let dir = scratch("cc-variable");
  fs::write(dir.join("main.pithy"), MAIN).unwrap();
  let path = std::env::var("PATH").unwrap();
  for mode in MODES {
    let env = [("CC", Some("no-such-compiler")), ("PATH", Some(&*path))];
    let stderr = failed_build(&dir, mode, env);
    assert!(
      stderr.contains("cannot run the C compiler `no-such-compiler`"),
      "{stderr}"
    );
  }
  fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_build_uses_clang_when_it_is_there_and_cc_otherwise() {
  use std::os::unix::fs::PermissionsExt;
  let dir = scratch("cc-choice");
  fs::write(dir.join("main.pithy"), MAIN).unwrap();
  // Compilers that only say which they are. Both, and then `cc` alone.
  let bin = dir.join("bin");
  fs::create_dir(&bin).unwrap();
  for name in ["clang", "cc"] {
    let file = bin.join(name);
    fs::write(&file, format!("#!/bin/sh\necho {name} ran >&2\nexit 1\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
  }
  for expected in ["clang ran", "cc ran"] {
    for mode in MODES {
      let stderr = failed_build(&dir, mode, [("CC", None), ("PATH", bin.to_str())]);
      assert!(stderr.contains(expected), "{mode:?}: {stderr}");
    }
    let _ = fs::remove_file(bin.join("clang"));
  }
  fs::remove_dir_all(&dir).unwrap();
}

/// Clang's sanitizer would stop C that calls a Pithy function with a
/// `void *` for its `ptr[App]`.
#[test]
fn a_sanitized_program_can_be_called_from_c() {
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(["run", "--sanitize"])
    .args(["extern_callback.pithy", "extern_callback.c"])
    .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/cases"))
    .output()
    .unwrap();
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(out.status.success(), "{stderr}");
  assert!(!stderr.contains("runtime error"), "{stderr}");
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
