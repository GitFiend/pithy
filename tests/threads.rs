//! Runs the programs that use threads under ThreadSanitizer, which reports
//! two threads that use the same memory with nothing to order them.

use std::path::Path;
use std::process::{Command, Output};

/// The C of a program in `tests/cases`.
fn c_of(case: &str) -> String {
  let path = Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("tests/cases")
    .join(case);
  let packages = pithy::load(&path).unwrap();
  let options = pithy::Options::default();
  pithy::compile(case, &packages, options).unwrap().single()
}

/// Builds the C with ThreadSanitizer and runs it, or gives `None` where the
/// C compiler has no ThreadSanitizer.
fn run(name: &str, c: &str) -> Option<Output> {
  let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
  let (source, exe) = (
    dir.join(format!("tsan_{name}.c")),
    dir.join(format!("tsan_{name}")),
  );
  let build = |text: &str| {
    std::fs::write(&source, text).unwrap();
    Command::new("cc")
      .args(["-std=c11", "-g", "-O1", "-w", "-fsanitize=thread", "-o"])
      .args([&exe, &source])
      .args(["-lm", "-pthread"])
      .output()
      .unwrap()
  };
  if !build("int main(void) { return 0; }").status.success() {
    eprintln!("SKIP {name}: the C compiler has no ThreadSanitizer");
    return None;
  }
  let built = build(c);
  assert!(
    built.status.success(),
    "{}",
    String::from_utf8_lossy(&built.stderr)
  );
  Some(Command::new(&exe).output().unwrap())
}

#[test]
fn threads_share_no_memory() {
  for case in [
    "threads",
    "threads_busy",
    "threads_programs",
    "channels",
    "channels_busy",
    "par_map",
    "par_map_busy",
    "par_each",
  ] {
    let Some(out) = run(case, &c_of(&format!("{case}.pithy"))) else {
      return;
    };
    assert!(
      out.status.success(),
      "{case}:\n{}",
      String::from_utf8_lossy(&out.stderr)
    );
  }
}

/// Without sending, the threads count the owners of the same buffers, so
/// this shows that the test above would find it.
#[test]
fn unsent_values_are_found() {
  let c = c_of("threads_busy.pithy");
  // Every `send` is left with nothing to do.
  let mut unsent = String::new();
  for line in c.lines() {
    unsent.push_str(line);
    unsent.push('\n');
    if line.starts_with("static inline void send_") && line.ends_with('{') {
      unsent.push_str("    return;\n");
    }
  }
  assert!(unsent.len() > c.len() + 1);
  let Some(out) = run("unsent", &unsent) else {
    return;
  };
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(stderr.contains("data race"), "{stderr}");
}

/// The same for a parallel loop, whose workers share buffers: without atomic
/// counts there is a race to find.
#[test]
fn plain_counts_in_a_loop_are_found() {
  let c = c_of("par_map_busy.pithy");
  let atomic = "__atomic_add_fetch(count, 1, __ATOMIC_RELAXED)";
  assert!(c.contains(atomic));
  let Some(out) = run("plain", &c.replace(atomic, "++*count")) else {
    return;
  };
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(stderr.contains("data race"), "{stderr}");
}
