//! `pithy install` and `pithy uninstall`, into a directory of each test's
//! own through `PITHY_INSTALL_DIR`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A new, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!("pithy-install-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  dir
}

/// Runs `pithy` in `cwd`, installing into `bin`, with `path` as `PATH`.
fn pithy(cwd: &Path, bin: &Path, path: &str, args: &[&str]) -> Output {
  Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(args)
    .current_dir(cwd)
    .env("PITHY_INSTALL_DIR", bin)
    .env("PATH", path)
    .env_remove("PITHY_DIAG_LOG")
    .output()
    .unwrap()
}

fn stderr(out: &Output) -> String {
  String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A project in `dir/shop-cli` whose module is `shop`, printing `says`.
fn project(dir: &Path, says: &str) -> PathBuf {
  let root = dir.join("shop-cli");
  fs::create_dir_all(&root).unwrap();
  fs::write(root.join("pithy.mod"), "module shop\n").unwrap();
  fs::write(
    root.join("main.pithy"),
    format!("fn main() {{\n  print(\"{says}\")\n}}\n"),
  )
  .unwrap();
  root
}

fn run(exe: &Path) -> String {
  let out = Command::new(exe).output().unwrap();
  assert!(out.status.success());
  String::from_utf8(out.stdout).unwrap()
}

#[test]
fn installs_by_the_build_name_and_reinstalls_over_itself() {
  let dir = scratch("project");
  let bin = dir.join("bin");
  let root = project(&dir, "one");
  let path = std::env::var("PATH").unwrap();

  let out = pithy(&root, &bin, &path, &["install"]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert_eq!(run(&bin.join("shop")), "one\n");
  // Only the program and the record: nothing half built is left.
  let mut names: Vec<String> = fs::read_dir(&bin)
    .unwrap()
    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
    .collect();
  names.sort();
  assert_eq!(names, [".pithy-installed", "shop"]);

  project(&dir, "two");
  let out = pithy(&dir, &bin, &path, &["install", "shop-cli"]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert_eq!(run(&bin.join("shop")), "two\n");

  let out = pithy(&dir, &bin, &path, &["uninstall", "shop"]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert!(!bin.join("shop").exists());
  let out = pithy(&dir, &bin, &path, &["uninstall", "shop"]);
  assert!(stderr(&out).contains("there is no program `shop`"));
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_is_installed_by_its_name_without_the_extension() {
  let dir = scratch("file");
  let bin = dir.join("bin");
  fs::write(dir.join("greet.pithy"), "fn main() {\n  print(\"hi\")\n}\n").unwrap();
  let path = std::env::var("PATH").unwrap();
  let out = pithy(&dir, &bin, &path, &["install", "greet.pithy"]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert_eq!(run(&bin.join("greet")), "hi\n");
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn leaves_alone_a_program_it_did_not_install() {
  let dir = scratch("other");
  let bin = dir.join("bin");
  fs::create_dir_all(&bin).unwrap();
  fs::write(bin.join("shop"), "someone else's").unwrap();
  let root = project(&dir, "one");
  let path = std::env::var("PATH").unwrap();

  let out = pithy(&root, &bin, &path, &["install"]);
  assert!(!out.status.success());
  assert!(stderr(&out).contains("pithy did not install it"));
  let out = pithy(&root, &bin, &path, &["uninstall", "shop"]);
  assert!(!out.status.success());
  assert!(stderr(&out).contains("pithy did not install"));
  assert_eq!(
    fs::read_to_string(bin.join("shop")).unwrap(),
    "someone else's"
  );
  // Not a path out of the directory.
  let out = pithy(&root, &bin, &path, &["uninstall", "../shop-cli/main.pithy"]);
  assert!(!out.status.success());
  assert!(root.join("main.pithy").exists());
  fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn says_how_to_put_the_directory_on_path() {
  let dir = scratch("path");
  let bin = dir.join("bin");
  let root = project(&dir, "one");
  let path = std::env::var("PATH").unwrap();

  let out = pithy(&root, &bin, &path, &["install"]);
  assert!(
    stderr(&out).contains("is not on your PATH"),
    "{}",
    stderr(&out)
  );
  assert!(stderr(&out).contains(&format!("export PATH=\"{}:$PATH\"", bin.display())));

  let with_bin = format!("{}:{path}", bin.display());
  let out = pithy(&root, &bin, &with_bin, &["install"]);
  assert!(out.status.success(), "{}", stderr(&out));
  assert!(!stderr(&out).contains("PATH"), "{}", stderr(&out));
  fs::remove_dir_all(&dir).unwrap();
}
