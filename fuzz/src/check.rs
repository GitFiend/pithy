//! Compiles a program, builds the C in several ways, runs each, and compares
//! what they do with what the interpreter says.

use std::cell::Cell;
use std::fs::{self, File};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::ast::DROP;
use crate::interp::{Dropped, Outcome};
use crate::packages::Text;

/// The name the compiler is given for a program's file.
const LONGEST_RUN: Duration = Duration::from_secs(10);

/// What is wrong with a program.
#[derive(Clone)]
pub struct Bug {
  /// Which failure it is, the same for programs that fail alike: with no
  /// names, numbers or addresses in it.
  pub kind: String,
  pub detail: String,
}

/// One way to build the C.
pub struct Build {
  name: &'static str,
  compiler: &'static str,
  flags: &'static [&'static str],
  /// With `#line`, as a dev build has it.
  debug: bool,
  /// Only for programs with threads.
  threads: bool,
}

const SANITIZERS: &[&str] = &[
  "-O0",
  "-g",
  "-fsanitize=address,undefined",
  "-fno-sanitize-recover=undefined",
];

/// ThreadSanitizer cannot be used with the others.
const RACES: &[&str] = &["-O1", "-g", "-fsanitize=thread"];

/// In the order to use them. Clang is the quicker at both, and the other is
/// left the optimised build, so that the C has to suit the two.
const BUILDS: &[Build] = &[
  Build {
    name: "clang with ThreadSanitizer",
    compiler: "clang",
    flags: RACES,
    debug: true,
    threads: true,
  },
  Build {
    name: "gcc with ThreadSanitizer",
    compiler: "gcc",
    flags: RACES,
    debug: true,
    threads: true,
  },
  Build {
    name: "clang -O0 with sanitizers",
    compiler: "clang",
    flags: SANITIZERS,
    debug: true,
    threads: false,
  },
  Build {
    name: "gcc -O0 with sanitizers",
    compiler: "gcc",
    flags: SANITIZERS,
    debug: true,
    threads: false,
  },
  Build {
    name: "gcc -O3",
    compiler: "gcc",
    flags: &["-O3"],
    debug: false,
    threads: false,
  },
  Build {
    name: "clang -O3",
    compiler: "clang",
    flags: &["-O3"],
    debug: false,
    threads: false,
  },
];

/// The first build of each kind whose compiler is installed: with sanitizers,
/// with the one for threads, and with optimisation.
pub fn builds() -> Vec<&'static Build> {
  let there = |b: &&Build| {
    Command::new(b.compiler)
      .arg("--version")
      .output()
      .is_ok_and(|o| o.status.success())
  };
  [(true, false), (true, true), (false, false)]
    .into_iter()
    .filter_map(|kind| {
      let mut of_kind = BUILDS.iter().filter(|b| (b.debug, b.threads) == kind);
      of_kind.find(there)
    })
    .collect()
}

/// The last panic's message, for each thread by its name.
static PANICS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn thread_name() -> String {
  std::thread::current().name().unwrap_or("").to_string()
}

thread_local! {
  /// Whether the thread is in `quietly`.
  static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// Keeps panics in the compiler for `quietly` to report. One in the fuzzer
/// is printed.
pub fn catch_panics() {
  panic::set_hook(Box::new(|info| {
    if !QUIET.get() {
      eprintln!("the fuzzer {info}");
      return;
    }
    let mut panics = PANICS.lock().unwrap_or_else(|e| e.into_inner());
    panics.push((thread_name(), info.to_string().replace('\n', " ")));
  }));
}

/// Runs a part of the compiler, with a panic as a bug.
pub fn quietly<T>(f: impl FnOnce() -> T) -> Result<T, Bug> {
  let outer = QUIET.replace(true);
  let result = panic::catch_unwind(AssertUnwindSafe(f));
  QUIET.set(outer);
  result.map_err(|_| {
    let mut panics = PANICS.lock().unwrap_or_else(|e| e.into_inner());
    let me = thread_name();
    let at = panics.iter().position(|(name, _)| *name == me);
    let detail = at.map_or(String::new(), |i| panics.swap_remove(i).1);
    Bug {
      kind: format!("the compiler panics: {}", general(&detail)),
      detail,
    }
  })
}

/// A message without what differs between programs that fail alike: what is
/// in quotes, and numbers.
pub fn general(message: &str) -> String {
  let mut out = String::new();
  let mut quote = None;
  for c in message.chars() {
    match quote {
      Some(end) if c == end => {
        quote = None;
        out.push_str("..`");
      }
      Some(_) => {}
      None if c == '`' => {
        quote = Some('`');
        out.push('`');
      }
      None if c == '‘' => {
        quote = Some('’');
        out.push('`');
      }
      None if c.is_ascii_digit() => {
        if !out.ends_with('#') {
          out.push('#');
        }
      }
      None => out.push(c),
    }
  }
  out
}

/// A directory of a worker's own, for its C files and programs.
pub struct Bench {
  dir: PathBuf,
}

impl Bench {
  pub fn new(dir: PathBuf) -> std::io::Result<Bench> {
    fs::create_dir_all(&dir)?;
    Ok(Bench { dir })
  }

  /// The file that holds what the worker is compiling, which is still there
  /// when the compiler takes the whole process down.
  pub fn current(&self) -> PathBuf {
    self.dir.join("current.pithy")
  }

  /// Builds and runs a program in each way, up to the first bug.
  pub fn check(&self, text: &Text, expected: &Outcome, builds: &[&Build]) -> Option<Bug> {
    // The disk is not what is being tested: without it, a crash is only
    // harder to find.
    let _ = fs::write(self.current(), text.whole());
    let words = ["thread.", ".par_map(", ".par_each("];
    let threads = (text.files.iter()).any(|f| words.iter().any(|w| f.text.contains(w)));
    (builds.iter())
      .filter(|b| threads || !b.threads)
      .find_map(|b| self.check_one(text, expected, b).err())
  }

  fn check_one(&self, text: &Text, expected: &Outcome, build: &Build) -> Result<(), Bug> {
    let options = pithy::Options {
      tests: pithy::Tests::No,
      debug: build.debug,
      copies: false,
    };
    let packages = text.packages();
    let c = quietly(|| pithy::compile("case", &packages, options))?.map_err(|failure| {
      let message = failure.records.first().map_or("", |r| &r.msg);
      Bug {
        kind: format!("rejected: {}", general(message)),
        detail: failure.text(),
      }
    })?;
    let (c_path, exe) = (self.dir.join("case.c"), self.dir.join("case"));
    self.write(&c_path, &c.single())?;
    let cc = Command::new(build.compiler)
      .args(["-std=c11", "-w"])
      .args(build.flags)
      .arg("-o")
      .args([&exe, &c_path])
      .args(["-lm", "-pthread"])
      .output()
      .map_err(|e| trouble(&e))?;
    if !cc.status.success() {
      let detail = String::from_utf8_lossy(&cc.stderr).into_owned();
      let first = detail.lines().find_map(|l| l.split_once("error: "));
      let first = first.map_or("no message", |(_, m)| m);
      return Err(Bug {
        kind: format!("{} rejects the C: {}", build.compiler, general(first)),
        detail,
      });
    }
    let ran = self
      .run(&exe, expected.trap.is_some())
      .map_err(|e| trouble(&e))?;
    let bug = |kind: String, detail: String| {
      Err(Bug {
        kind: format!("{kind} ({})", build.name),
        detail,
      })
    };
    let Some(status) = ran.status else {
      return bug("it does not end".to_string(), String::new());
    };
    if let Some(report) = sanitizer(&ran.err) {
      return bug(report, ran.err);
    }
    let trap = (expected.trap).and_then(|(why, id)| Some((why, *text.lines.get(&id)?)));
    let (want_status, want_err) = match trap {
      Some((why, (file, line))) => {
        let file = &text.files[file].name;
        (101, format!("trap: {why} at {file}:{line}\n"))
      }
      None => (0, String::new()),
    };
    if status != want_status || ran.err != want_err {
      let end = |status: i32, err: &str| format!("status {status}, {:?}", err);
      return bug(
        "it ends differently".to_string(),
        format!(
          "expected {}\n   found {}",
          end(want_status, &want_err),
          end(status, &ran.err)
        ),
      );
    }
    let (out, drops) = split(&ran.out);
    if let Some((kind, detail)) = wrong_drop(&drops, expected) {
      return bug(kind.to_string(), detail);
    }
    if out != expected.out {
      let line = (expected.out.lines())
        .zip(out.lines())
        .position(|(a, b)| a != b)
        .unwrap_or(expected.out.lines().count().min(out.lines().count()));
      let nth = |s: &str| s.lines().nth(line).unwrap_or("nothing").to_string();
      return bug(
        "wrong output".to_string(),
        format!(
          "line {} of the output\nexpected {}\n   found {}",
          line + 1,
          nth(&expected.out),
          nth(&out)
        ),
      );
    }
    Ok(())
  }

  fn write(&self, path: &Path, text: &str) -> Result<(), Bug> {
    fs::write(path, text).map_err(|e| trouble(&e))
  }

  fn run(&self, exe: &Path, traps: bool) -> std::io::Result<Ran> {
    let (out, err) = (self.dir.join("out"), self.dir.join("err"));
    // The limit on file sizes is for a wrong program that prints for ever.
    let mut command = Command::new("sh");
    if traps {
      // A trap ends the process at once, with no thread joined, which
      // ThreadSanitizer would call a leak. It still reports races.
      command.env("TSAN_OPTIONS", "report_thread_leaks=0");
    }
    let mut child = command
      .args(["-c", "ulimit -f 20000; exec \"$0\""])
      .arg(exe)
      .stdin(Stdio::null())
      .stdout(File::create(&out)?)
      .stderr(File::create(&err)?)
      .spawn()?;
    let started = Instant::now();
    let status = loop {
      if let Some(status) = child.try_wait()? {
        // -1 for a signal.
        break Some(status.code().unwrap_or(-1));
      }
      if started.elapsed() > LONGEST_RUN {
        child.kill()?;
        child.wait()?;
        break None;
      }
      std::thread::sleep(Duration::from_millis(2));
    };
    let read = |p| Ok::<_, std::io::Error>(String::from_utf8_lossy(&fs::read(p)?).into_owned());
    Ok(Ran {
      status,
      out: read(out)?,
      err: read(err)?,
    })
  }
}

/// What a program printed, apart from its `drop`s, and what these printed,
/// each with how many lines were before it.
fn split(printed: &str) -> (String, Vec<(usize, &str)>) {
  let (mut out, mut drops, mut lines) = (String::new(), Vec::new(), 0);
  for line in printed.lines() {
    if line.starts_with(DROP) {
      drops.push((lines, line));
    } else {
      out += line;
      out.push('\n');
      lines += 1;
    }
  }
  (out, drops)
}

/// Finds a window for each `drop` that ran, of those that print the same.
fn wrong_drop(drops: &[(usize, &str)], expected: &Outcome) -> Option<(&'static str, String)> {
  let mut left: Vec<&Dropped> = expected.drops.iter().collect();
  // Of the windows that are open, the first to close.
  left.sort_by_key(|d| d.to.unwrap_or(usize::MAX));
  let within = |d: &Dropped, at| d.from <= at && d.to.is_none_or(|to| at <= to);
  for (at, text) in drops {
    if let Some(i) = left.iter().position(|d| d.text == *text && within(d, *at)) {
      left.remove(i);
      continue;
    }
    let detail = format!("`{text}` after line {at}");
    return Some(match left.iter().find(|d| d.text == *text) {
      Some(d) if d.from > *at => (
        "a drop runs too early",
        format!("{detail}, but it is used after line {}", d.from),
      ),
      Some(d) => (
        "a drop runs too late",
        format!("{detail}, but nothing keeps it after line {:?}", d.to),
      ),
      None => ("a drop runs that should not", detail),
    });
  }
  let missing = left.iter().find(|d| d.to.is_some())?;
  Some(("a drop does not run", missing.text.clone()))
}

struct Ran {
  /// `None` when it was stopped for running too long.
  status: Option<i32>,
  out: String,
  err: String,
}

/// Something in the way of the fuzzer itself, such as a full disk.
fn trouble(e: &std::io::Error) -> Bug {
  Bug {
    kind: format!("the fuzzer cannot work: {e}"),
    detail: String::new(),
  }
}

/// What a sanitizer says, if it says something.
fn sanitizer(err: &str) -> Option<String> {
  if let Some((_, what)) = err.lines().find_map(|l| l.split_once("runtime error: ")) {
    return Some(format!("undefined behaviour: {}", general(what)));
  }
  if let Some((_, what)) = (err.lines()).find_map(|l| l.split_once("WARNING: ThreadSanitizer: ")) {
    let what = what.split(" (").next().unwrap_or(what);
    return Some(format!("threads: {}", general(what)));
  }
  let (_, what) = err.lines().find_map(|l| l.split_once("ERROR: "))?;
  let what = what.split_once(": ").map_or(what, |(_, w)| w);
  let what = what.split(" on ").next().unwrap_or(what);
  Some(format!("memory error: {}", general(what)))
}
