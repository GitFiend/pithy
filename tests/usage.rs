//! What `pithy` says about how to use it: asked for, or after a mistake.

use std::process::{Command, Output};

fn pithy(args: &[&str]) -> Output {
  Command::new(env!("CARGO_BIN_EXE_pithy"))
    .args(args)
    .env_remove("PITHY_DIAG_LOG")
    .output()
    .unwrap()
}

#[test]
fn help_goes_to_standard_output_and_succeeds() {
  for args in [
    &["--help"][..],
    &["-h"],
    &["fmt", "--help"],
    &["build", ".", "-h"],
  ] {
    let out = pithy(args);
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.starts_with("usage: pithy"), "{args:?}: {stdout}");
    assert!(out.stderr.is_empty(), "{args:?}");
  }
}

#[test]
fn a_mistake_shows_the_usage_as_an_error() {
  for args in [&[][..], &["--nope"], &["fmt", "a", "b"]] {
    let out = pithy(args);
    assert_eq!(out.status.code(), Some(1), "{args:?}");
    assert!(out.stdout.is_empty(), "{args:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("usage: pithy"), "{args:?}: {stderr}");
  }
}

#[test]
fn an_unknown_command_is_reported_before_anything_is_built() {
  let out = pithy(&["frobnicate", "/nonexistent"]);
  assert!(!out.status.success());
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.starts_with("unknown command `frobnicate`"),
    "{stderr}"
  );
}

#[test]
fn a_command_given_an_option_it_does_not_take_says_which_do() {
  let out = pithy(&["emit-c", "-o", "x"]);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(stderr.starts_with("only `build` takes `-o`"), "{stderr}");
  let out = pithy(&["install", "--sanitize"]);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.starts_with("only `build`, `run` and `test` take `--sanitize`"),
    "{stderr}"
  );
  let out = pithy(&["uninstall"]);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(
    stderr.starts_with("`uninstall` needs the name of a program"),
    "{stderr}"
  );
}
