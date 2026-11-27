//! Names the compiler's version for the diagnostics log (`src/log.rs`): the
//! git commit, plus `-dirty-<hash>` of the uncommitted diff, so a log line
//! says exactly which compiler gave it.

use std::process::Command;

fn git(args: &[&str]) -> Option<Vec<u8>> {
  let out = Command::new("git").args(args).output().ok()?;
  out.status.success().then_some(out.stdout)
}

fn main() {
  println!("cargo:rerun-if-changed=.git/HEAD");
  println!("cargo:rerun-if-changed=.git/index");
  println!("cargo:rerun-if-changed=.git/refs");
  println!("cargo:rerun-if-changed=src");
  let rev = git(&["rev-parse", "--short=12", "HEAD"])
    .map(|r| String::from_utf8_lossy(&r).trim().to_string())
    .unwrap_or_else(|| "unknown".to_string());
  let diff = git(&["diff", "HEAD", "--", "src"]).unwrap_or_default();
  let version = if diff.is_empty() {
    rev
  } else {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in &diff {
      h ^= b as u64;
      h = h.wrapping_mul(0x100000001b3);
    }
    format!("{rev}-dirty-{:08x}", h as u32)
  };
  println!("cargo:rustc-env=PITHY_GIT_REV={version}");
}
