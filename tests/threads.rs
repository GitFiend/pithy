//! Runs the programs that use threads under ThreadSanitizer, which reports
//! two threads that use the same memory with nothing to order them.

use std::fs::File;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// How long a program may take. Each takes a few seconds at most.
const LIMIT: Duration = Duration::from_secs(30);

/// How often to run a program that is broken on purpose. What its threads
/// do to each other can also leave it stuck, about once in 40 runs.
const TRIES: usize = 4;

/// What came of a program: whether it succeeded, and its standard error.
struct Ran {
  success: bool,
  stderr: String,
}

/// The C of a program in `tests/cases`.
fn c_of(case: &str) -> String {
  let path = Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("tests/cases")
    .join(case);
  let packages = pithy::load(&path, pithy::target::Target::HOST).unwrap();
  let options = pithy::Options::default();
  pithy::compile(case, &packages, options).unwrap().single()
}

/// Builds the C with ThreadSanitizer and runs it, or gives `None` where the
/// C compiler has no ThreadSanitizer. A program that is stuck is run again,
/// up to `tries` times in all, and then fails the test.
fn run(name: &str, c: &str, tries: usize) -> Option<Ran> {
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
  let ran = (0..tries).find_map(|_| run_once(&exe, &exe.with_extension("err")));
  Some(ran.unwrap_or_else(|| panic!("{name} was stuck {tries} time(s), for {LIMIT:?} each")))
}

/// Runs a program, or gives `None` if it takes longer than the limit.
fn run_once(exe: &Path, stderr: &Path) -> Option<Ran> {
  // To a file, as a pipe that nobody reads could fill up.
  let mut child = Command::new(exe)
    .stdout(File::create(exe.with_extension("out")).unwrap())
    .stderr(File::create(stderr).unwrap())
    .spawn()
    .unwrap();
  let started = Instant::now();
  let status = loop {
    if let Some(status) = child.try_wait().unwrap() {
      break status;
    }
    if started.elapsed() > LIMIT {
      child.kill().unwrap();
      child.wait().unwrap();
      return None;
    }
    std::thread::sleep(Duration::from_millis(10));
  };
  Some(Ran {
    success: status.success(),
    stderr: String::from_utf8_lossy(&std::fs::read(stderr).unwrap()).into_owned(),
  })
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
    let Some(out) = run(case, &c_of(&format!("{case}.pithy")), 1) else {
      return;
    };
    assert!(out.success, "{case}:\n{}", out.stderr);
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
  let Some(out) = run("unsent", &unsent, TRIES) else {
    return;
  };
  assert!(out.stderr.contains("data race"), "{}", out.stderr);
}

/// The same for a parallel loop, whose workers share buffers: without atomic
/// counts there is a race to find.
#[test]
fn plain_counts_in_a_loop_are_found() {
  let c = c_of("par_map_busy.pithy");
  let atomic = "__atomic_add_fetch(count, 1, __ATOMIC_RELAXED)";
  assert!(c.contains(atomic));
  let Some(out) = run("plain", &c.replace(atomic, "++*count"), TRIES) else {
    return;
  };
  assert!(out.stderr.contains("data race"), "{}", out.stderr);
}
