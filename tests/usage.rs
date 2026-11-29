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
