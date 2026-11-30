//! The diagnostics log, for improving the compiler and the language from
//! real use. With `PITHY_DIAG_LOG` set to a directory, each command appends
//! one JSON line to `log.jsonl` there: its arguments, how far it got, the
//! diagnostics it gave and the program's exit code. Each source file it read
//! is saved once under `blobs/`, named by a hash of its text, so the edits
//! between one command and the next can be rebuilt. `PITHY_SESSION`, when
//! set, is copied into each line to group the commands of one session.
//! For `pithy test`, a line also holds how each test that ran turned out.
//!
//! Logging never changes what a command does: when the log cannot be
//! written, the command goes on without it and says nothing.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::Failure;
use crate::Package;
use crate::diag::Record;

/// The version of the log's lines, raised when a field changes meaning.
const VERSION: u32 = 1;

/// The compiler's git commit, with `-dirty-<hash of the diff>` when it was
/// built from uncommitted changes. Set by `build.rs`.
const COMPILER: &str = env!("PITHY_GIT_REV");

struct Entry {
  dir: PathBuf,
  time: SystemTime,
  started: Instant,
  args: Vec<String>,
  stage: &'static str,
  /// Each source file's name and the hash its text is saved under.
  files: Vec<(String, String)>,
  diags: Vec<Record>,
  /// The rendered text of each `Failure`, so the same message coming back
  /// as an error string is not logged twice.
  failures: Vec<String>,
  errors: Vec<String>,
  tests: Vec<TestResult>,
}

/// How one test turned out, as the test runner wrote it.
struct TestResult {
  /// The directory of the test's package, as `pithy test` was given it.
  package: String,
  name: String,
  ok: bool,
  /// The signal that killed the test, or 0.
  signal: i32,
  /// What the test printed, its trap message included, when it failed.
  output: String,
}

/// The most of a failing test's output that is logged.
const OUTPUT_LIMIT: usize = 4000;

static ENTRY: Mutex<Option<Entry>> = Mutex::new(None);

fn with(f: impl FnOnce(&mut Entry)) {
  if let Ok(mut guard) = ENTRY.lock()
    && let Some(entry) = guard.as_mut()
  {
    f(entry);
  }
}

/// Starts logging this command, when `PITHY_DIAG_LOG` names a directory.
pub fn start(args: Vec<String>) {
  let Some(dir) = std::env::var_os("PITHY_DIAG_LOG").filter(|d| !d.is_empty()) else {
    return;
  };
  let dir = PathBuf::from(dir);
  if fs::create_dir_all(dir.join("blobs")).is_err() {
    return;
  }
  if let Ok(mut guard) = ENTRY.lock() {
    *guard = Some(Entry {
      dir,
      time: SystemTime::now(),
      started: Instant::now(),
      args,
      stage: "start",
      files: Vec::new(),
      diags: Vec::new(),
      failures: Vec::new(),
      errors: Vec::new(),
      tests: Vec::new(),
    });
  }
}

/// Whether this command is being logged.
pub fn active() -> bool {
  ENTRY.lock().is_ok_and(|guard| guard.is_some())
}

/// Notes the results the test runner wrote for the package in `package`,
/// in the form `TEST_RUNNER` in `cgen.rs` describes. A record cut short,
/// as by a runner that crashed, ends them.
pub fn tests(package: &str, results: &[u8]) {
  with(|e| {
    let mut rest = results;
    while let Some(end) = rest.iter().position(|&b| b == b'\n') {
      let header = String::from_utf8_lossy(&rest[..end]).into_owned();
      rest = &rest[end + 1..];
      let mut words = header.split(' ');
      let result = match (words.next(), words.next()) {
        (Some("ok"), Some(name)) => TestResult {
          package: package.to_string(),
          name: name.to_string(),
          ok: true,
          signal: 0,
          output: String::new(),
        },
        (Some("FAIL"), Some(name)) => {
          let signal = words.next().and_then(|w| w.parse().ok());
          let len = words.next().and_then(|w| w.parse::<usize>().ok());
          let (Some(signal), Some(len)) = (signal, len) else {
            return;
          };
          if len > rest.len() {
            return;
          }
          let output = &rest[..len];
          rest = &rest[len..];
          TestResult {
            package: package.to_string(),
            name: name.to_string(),
            ok: false,
            signal,
            output: String::from_utf8_lossy(&output[..len.min(OUTPUT_LIMIT)]).into_owned(),
          }
        }
        _ => return,
      };
      e.tests.push(result);
    }
  });
}

/// Notes how far the command got: `load`, `compile`, `cc`, `run`.
pub fn stage(stage: &'static str) {
  with(|e| e.stage = stage);
}

/// Saves the source files of a program's packages, `.c` files included.
pub fn packages(packages: &[Package]) {
  with(|e| {
    let pithy = packages
      .iter()
      .flat_map(|p| &p.files)
      .map(|f| (f.name.clone(), f.text.as_bytes().to_vec()));
    let c = packages.iter().flat_map(|p| &p.c_files).filter_map(|path| {
      let text = fs::read(path).ok()?;
      Some((path.to_string_lossy().into_owned(), text))
    });
    for (name, text) in pithy.chain(c) {
      if e.files.iter().any(|(n, _)| *n == name) {
        continue;
      }
      let hash = format!("{:016x}", fnv1a(&text));
      let blob = e.dir.join("blobs").join(&hash);
      if !blob.exists() {
        // A concurrent command may write the same blob; either copy will do.
        let tmp = e
          .dir
          .join("blobs")
          .join(format!(".{hash}.{}", std::process::id()));
        if fs::write(&tmp, &text).is_ok() && fs::rename(&tmp, &blob).is_err() {
          let _ = fs::remove_file(&tmp);
        }
      }
      e.files.push((name, hash));
    }
  });
}

/// Notes a program that did not compile.
pub fn failure(failure: &Failure) {
  with(|e| {
    e.diags.extend(failure.records.iter().cloned());
    e.failures.push(failure.text());
  });
}

/// Notes an error that is not a diagnostic, such as a missing package or a
/// failed C compile.
pub fn error(msg: &str) {
  with(|e| {
    if !e.failures.iter().any(|f| f == msg) {
      e.errors.push(msg.to_string());
    }
  });
}

/// Writes the command's line to the log. `exit` is its exit code.
pub fn finish(exit: u8) {
  let Some(e) = ENTRY.lock().ok().and_then(|mut guard| guard.take()) else {
    return;
  };
  let time = e
    .time
    .duration_since(UNIX_EPOCH)
    .map_or(0, |d| d.as_millis());
  let session = std::env::var("PITHY_SESSION").ok();
  let cwd = std::env::current_dir()
    .map(|d| d.to_string_lossy().into_owned())
    .unwrap_or_default();

  let mut line = String::new();
  line += &format!("{{\"v\":{VERSION},\"time\":{time}");
  line += &format!(",\"ms\":{}", e.started.elapsed().as_millis());
  line += &format!(
    ",\"session\":{}",
    session.as_deref().map_or("null".into(), json)
  );
  line += &format!(",\"compiler\":{}", json(COMPILER));
  line += &format!(",\"cwd\":{}", json(&cwd));
  line += &format!(",\"args\":{}", list(e.args.iter(), |a| json(a)));
  line += &format!(",\"stage\":{},\"exit\":{exit}", json(e.stage));
  line += &format!(
    ",\"files\":{}",
    list(e.files.iter(), |(name, hash)| format!(
      "{{\"name\":{},\"hash\":{}}}",
      json(name),
      json(hash)
    ))
  );
  line += &format!(
    ",\"diags\":{}",
    list(e.diags.iter(), |d| format!(
      "{{\"id\":{},\"file\":{},\"line\":{},\"col\":{},\"msg\":{}}}",
      json(&d.id),
      json(&d.file),
      d.line,
      d.col,
      json(&d.msg)
    ))
  );
  line += &format!(",\"errors\":{}", list(e.errors.iter(), |m| json(m)));
  line += &format!(
    ",\"tests\":{}}}\n",
    list(e.tests.iter(), |t| {
      let mut s = format!(
        "{{\"package\":{},\"name\":{},\"ok\":{}",
        json(&t.package),
        json(&t.name),
        t.ok
      );
      if !t.ok {
        let (trap, loc) = trap(&t.output);
        s += &format!(",\"signal\":{}", t.signal);
        s += &format!(",\"trap\":{}", trap.map_or("null".into(), json));
        s += &format!(",\"loc\":{}", loc.map_or("null".into(), json));
        s += &format!(",\"output\":{}", json(&t.output));
      }
      s + "}"
    })
  );

  // One write per line, so lines from concurrent commands do not mix.
  if let Ok(mut file) = fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(e.dir.join("log.jsonl"))
  {
    let _ = file.write_all(line.as_bytes());
  }
}

/// The kind of a test's trap and where it happened, from the line the
/// runtime's `pithy_trap_print` wrote: `trap: <kind> at <file>:<line>`, or
/// `trap: <kind> in <program>` for code with no line of its own.
fn trap(output: &str) -> (Option<&str>, Option<&str>) {
  let Some(line) = output.lines().rev().find_map(|l| l.strip_prefix("trap: ")) else {
    return (None, None);
  };
  if let Some((kind, loc)) = line.rsplit_once(" at ") {
    (Some(kind), Some(loc))
  } else if let Some((kind, _)) = line.rsplit_once(" in ") {
    (Some(kind), None)
  } else {
    (Some(line), None)
  }
}

fn list<T>(items: impl Iterator<Item = T>, f: impl Fn(T) -> String) -> String {
  format!("[{}]", items.map(f).collect::<Vec<_>>().join(","))
}

fn json(s: &str) -> String {
  let mut out = String::with_capacity(s.len() + 2);
  out.push('"');
  for c in s.chars() {
    match c {
      '"' => out += "\\\"",
      '\\' => out += "\\\\",
      '\n' => out += "\\n",
      '\r' => out += "\\r",
      '\t' => out += "\\t",
      c if (c as u32) < 0x20 => out += &format!("\\u{:04x}", c as u32),
      c => out.push(c),
    }
  }
  out.push('"');
  out
}

/// 64-bit FNV-1a, which is stable across Rust versions, unlike std's hasher.
fn fnv1a(bytes: &[u8]) -> u64 {
  let mut h: u64 = 0xcbf29ce484222325;
  for &b in bytes {
    h ^= b as u64;
    h = h.wrapping_mul(0x100000001b3);
  }
  h
}
