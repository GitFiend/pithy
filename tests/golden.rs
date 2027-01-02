//! Runs every program in `tests/cases` and `examples`: each `.pithy` file,
//! and each directory, whose `.pithy` files are one program. Expectations are comments
//! in the source, read from a directory's files in name order:
//!
//! - `// expect: <text>` — one line of standard output, in order. Spaces
//!   after the first one are part of the line.
//! - `// trap: <text>` — the program must trap with a message containing the text.
//! - `// stderr: <text>` — one line of standard error after the trap's message, in order.
//! - `// error: <text>` — compilation must fail with a diagnostic containing the text.
//! - `// link: <inputs>` — C files, next to the case, and flags such as `-lz`
//!   to compile and link with it.
//! - `// args: <words>` — command-line arguments for the program.
//! - `// stdin: <text>` — one line of standard input, in order.
//! - `// status: <n>` — the exit status the program must end with (default 0).
//!
//! A program whose `link` lines name a C library that is not installed is
//! skipped, with a note.
//!
//! Generated C is built with warnings as errors and run under ASan and UBSan.
//! Where Zig and Wine are installed, `golden_windows` also builds every program
//! for Windows, without the sanitizers, and runs it in Wine. It leaves out
//! those that use `os` or `thread`, which do not work on Windows yet.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs, thread};

use pithy::cc::Compiler;
use pithy::target::{Target, WINDOWS};

fn expectations<'a>(src: &'a str, marker: &str) -> Vec<&'a str> {
  src
    .lines()
    .filter_map(|line| line.split_once(marker).map(|(_, text)| text.trim()))
    .collect()
}

/// Lines of output or input, which keep their leading spaces: only the one
/// space after the marker is dropped.
fn lines<'a>(src: &'a str, marker: &str) -> Vec<&'a str> {
  src
    .lines()
    .filter_map(|line| line.split_once(marker))
    .map(|(_, text)| text.strip_prefix(' ').unwrap_or(text).trim_end())
    .collect()
}

/// The packages of a case, with each file named as diagnostics show it: by
/// its path from `tests/cases`.
fn load(path: &Path, target: Target) -> Result<Vec<pithy::Package>, String> {
  let cases = path.parent().unwrap().canonicalize().unwrap();
  let mut packages = pithy::load(path, target)?;
  for f in packages.iter_mut().flat_map(|p| &mut p.files) {
    let full = Path::new(&f.name)
      .canonicalize()
      .map_err(|e| e.to_string())?;
    f.name = full
      .strip_prefix(&cases)
      .unwrap()
      .to_string_lossy()
      .into_owned();
  }
  Ok(packages)
}

/// How the cases are built and run.
struct Setup<'a> {
  compiler: Compiler,
  /// Where the C and the programs go.
  dir: &'a Path,
  /// Wine's directory of settings, for programs that run in it.
  wine: Option<&'a Path>,
  /// How many cases use a package that does not work on the target yet.
  left_out: AtomicUsize,
}

/// A command that runs a program for Windows in Wine, or Wine itself.
fn wine(prefix: &Path, program: &Path) -> Command {
  let mut command = Command::new("wine");
  command
    .arg(program)
    .env("WINEPREFIX", prefix)
    .env("WINEDEBUG", "-all")
    // So that it does not offer to install them, nor show a crash in a window.
    .env(
      "WINEDLLOVERRIDES",
      "mscoree,mshtml,winemenubuilder.exe,winedbg.exe=",
    );
  command
}

fn run_case(path: &Path, setup: &Setup) -> Result<(), String> {
  let target = setup.compiler.target;
  let name = path.file_name().unwrap().to_string_lossy().into_owned();
  let packages = match load(path, target) {
    Ok(packages) => packages,
    // A package that cannot be found is reported before anything is
    // compiled, as one message. The case's own files give the errors.
    Err(msg) => {
      let src = if path.is_dir() {
        fs::read_dir(path)
          .map_err(|e| e.to_string())?
          .map(|e| e.unwrap().path())
          .filter(|p| p.extension().is_some_and(|e| e == "pithy"))
          .map(|p| fs::read_to_string(p).unwrap())
          .collect()
      } else {
        fs::read_to_string(path).map_err(|e| e.to_string())?
      };
      let errors = expectations(&src, "// error:");
      return match errors.iter().all(|e| msg.contains(e)) && !errors.is_empty() {
        true => Ok(()),
        false => Err(format!("cannot load: {msg}")),
      };
    }
  };
  let files: Vec<&pithy::Source> = packages.iter().flat_map(|p| &p.files).collect();
  let src: String = files
    .iter()
    .map(|f| f.text.as_str())
    .collect::<Vec<_>>()
    .join("\n");
  let errors = expectations(&src, "// error:");
  let traps = expectations(&src, "// trap:");
  let expected_out: String = lines(&src, "// expect:")
    .iter()
    .map(|l| format!("{l}\n"))
    .collect();

  // With `#line`, as a dev build has it, so that every case checks it.
  let options = pithy::Options {
    tests: pithy::Tests::No,
    debug: true,
    copies: false,
  };
  let c_source = match pithy::compile(&name, &packages, options) {
    Ok(_) if !errors.is_empty() => return Err("compiled, but errors were expected".to_string()),
    Ok(c) => c,
    Err(failure) => {
      let diags = failure.text();
      if errors.is_empty() {
        return Err(format!("unexpected compile errors:\n{diags}"));
      }
      // Only the message lines count: the source line echoed under each
      // one contains the expectation comment itself.
      let reported: Vec<&str> = diags.lines().filter(|l| l.starts_with(&name)).collect();
      let missing: Vec<&str> = errors
        .iter()
        .copied()
        .filter(|e| !reported.iter().any(|r| r.contains(e)))
        .collect();
      if !missing.is_empty() {
        return Err(format!("missing diagnostics {missing:?} in:\n{diags}"));
      }
      if reported.len() != errors.len() {
        return Err(format!(
          "expected {} diagnostics, got {}:\n{diags}",
          errors.len(),
          reported.len()
        ));
      }
      return Ok(());
    }
  };

  // As `os.c` and `thread.c` say.
  let unported = "does not work on Windows yet";
  if target.is_windows() && c_source.files().iter().any(|f| f.contains(unported)) {
    setup.left_out.fetch_add(1, Ordering::Relaxed);
    return Ok(());
  }

  let links: Vec<pithy::link::Library> = packages
    .iter()
    .flat_map(|p| p.links.iter().cloned())
    .collect();
  let libraries = match pithy::link::resolve(&links, &setup.compiler) {
    Ok(flags) => flags,
    Err(msg) => {
      eprintln!("SKIP {}: {msg}", path.display());
      return Ok(());
    }
  };

  // The program's C files, compiled and linked together as `pithy build`
  // does, so that what they share is checked too.
  let dir = setup.dir;
  let exe = dir.join(format!(
    "{name}.{}",
    if target.is_windows() { "exe" } else { "bin" }
  ));
  let mut c_paths = Vec::new();
  for (i, text) in c_source.files().iter().enumerate() {
    let c_path = dir.join(format!("{name}.{i}.c"));
    fs::write(&c_path, text).map_err(|e| e.to_string())?;
    c_paths.push(c_path);
  }
  let mut cc = setup.compiler.command();
  if !target.is_windows() {
    let version = (setup.compiler.command())
      .arg("--version")
      .output()
      .map_err(|e| format!("cannot run cc: {e}"))?
      .stdout;
    cc.args(pithy::cc::sanitizers(&version))
      .arg("-fno-sanitize-recover=undefined");
  }
  let cc = cc
    .arg("-std=c11")
    .args(setup.compiler.link_flags())
    .args(["-Wall", "-Wextra", "-Werror", "-Wno-unused"])
    // Clang's -Wunused group excludes -Wunused-parameter (GCC's includes it).
    .arg("-Wno-unused-parameter")
    .arg("-o")
    .arg(&exe)
    .args(&c_paths)
    .args(&libraries.cflags)
    .args(packages.iter().flat_map(|p| &p.c_files))
    .args(
      expectations(&src, "// link:")
        .iter()
        .flat_map(|l| l.split_whitespace())
        .map(|input| {
          if input.starts_with('-') {
            input.into()
          } else if path.is_dir() {
            path.join(input).into_os_string()
          } else {
            path.with_file_name(input).into_os_string()
          }
        }),
    )
    .args(&libraries.libs)
    // As `pithy build` does, for the `math` package.
    .arg("-lm")
    .arg("-pthread")
    .output()
    .map_err(|e| format!("cannot run cc: {e}"))?;
  if !cc.status.success() {
    return Err(format!(
      "cc failed on {}:\n{}",
      c_paths[0].display(),
      String::from_utf8_lossy(&cc.stderr)
    ));
  }

  let stdin: String = lines(&src, "// stdin:")
    .iter()
    .map(|l| format!("{l}\n"))
    .collect();
  let mut command = match setup.wine {
    Some(prefix) => wine(prefix, &exe),
    None => Command::new(&exe),
  };
  let mut child = command
    .args(
      expectations(&src, "// args:")
        .iter()
        .flat_map(|l| l.split_whitespace()),
    )
    // Where a case may write files.
    .env("PITHY_TEST_DIR", dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|e| e.to_string())?;
  // A program that ends without reading its input closes the pipe early.
  let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
  let run = child.wait_with_output().map_err(|e| e.to_string())?;
  let status: i32 = match expectations(&src, "// status:").as_slice() {
    [] => 0,
    [n] => n.parse().map_err(|_| format!("bad status `{n}`"))?,
    _ => return Err("a case can expect at most one status".to_string()),
  };
  let stdout = String::from_utf8_lossy(&run.stdout);
  let stderr = String::from_utf8_lossy(&run.stderr);
  if stdout != expected_out {
    return Err(format!(
      "stdout differs\n--- expected\n{expected_out}--- actual\n{stdout}--- stderr\n{stderr}"
    ));
  }
  match traps.as_slice() {
    [] if run.status.code() == Some(status) => Ok(()),
    [] => Err(format!(
      "exited with {}, not {status}\n{stderr}",
      run.status
    )),
    [trap] => {
      // The trap comment sits on the line that must be reported. Code
      // the compiler wrote has no line, and its traps end with `in`.
      let wanted = if trap.ends_with(" in") {
        format!("trap: {trap} {name}\n")
      } else {
        let (file, line) = files
          .iter()
          .find_map(|f| {
            let line = f.text.lines().position(|l| l.contains("// trap:"))?;
            Some((&f.name, line + 1))
          })
          .unwrap();
        format!("trap: {trap} {file}:{line}\n")
      };
      let wanted = lines(&src, "// stderr:")
        .iter()
        .fold(wanted, |text, line| text + line + "\n");
      if run.status.code() == Some(101) && stderr == wanted {
        Ok(())
      } else {
        Err(format!(
          "expected {wanted:?} and exit code 101, got {} with:\n{stderr}",
          run.status
        ))
      }
    }
    _ => Err("a case can expect at most one trap".to_string()),
  }
}

/// The programs in `tests/cases` and `examples`.
fn cases() -> Vec<PathBuf> {
  let root = Path::new(env!("CARGO_MANIFEST_DIR"));
  let mut cases = Vec::new();
  for dir in ["tests/cases", "examples"] {
    let dir = root.join(dir);
    let mut found: Vec<_> = fs::read_dir(&dir)
      .unwrap()
      .map(|entry| entry.unwrap().path())
      .filter(|p| p.is_dir() || p.extension().is_some_and(|e| e == "pithy"))
      .collect();
    found.sort();
    assert!(!found.is_empty(), "no programs in {}", dir.display());
    cases.append(&mut found);
  }
  cases
}

/// Runs the cases, as many at once as there are processors.
fn run_all(cases: &[PathBuf], setup: &Setup) {
  let next = AtomicUsize::new(0);
  let failures = Mutex::new(Vec::new());
  thread::scope(|scope| {
    for _ in 0..pithy::cc::processors() {
      // The compiler recurses; see `test` in `main.rs`.
      let work = || {
        while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
          if let Err(msg) = run_case(case, setup) {
            failures.lock().unwrap().push((case, msg));
          }
        }
      };
      thread::Builder::new()
        .stack_size(8 << 20)
        .spawn_scoped(scope, work)
        .unwrap();
    }
  });
  let mut failures = failures.into_inner().unwrap();
  failures.sort();
  for (case, msg) in &failures {
    eprintln!("FAIL {}\n{msg}\n", case.display());
  }
  let failed = failures.len();
  assert!(failed == 0, "{failed} of {} cases failed", cases.len());
}

#[test]
fn golden() {
  let setup = Setup {
    // Not Clang, which `pithy build` prefers, so that both are used.
    compiler: Compiler::host("cc"),
    dir: Path::new(env!("CARGO_TARGET_TMPDIR")),
    wine: None,
    left_out: AtomicUsize::new(0),
  };
  run_all(&cases(), &setup);
}

#[test]
fn golden_windows() {
  let found = |name: &str| {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path).any(|d| d.join(name).is_file())
  };
  if Target::HOST == WINDOWS || !found("zig") || !found("wine") {
    eprintln!("SKIP golden_windows: it needs Zig and Wine");
    return;
  }
  let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("windows");
  let prefix = dir.join("wine");
  fs::create_dir_all(&prefix).unwrap();
  // Made once, before many programs at the same time would each try to.
  let made = wine(&prefix, Path::new("wineboot")).arg("-u").output();
  assert!(made.unwrap().status.success(), "wineboot failed");
  let setup = Setup {
    compiler: Compiler::new(WINDOWS).unwrap(),
    dir: &dir,
    wine: Some(&prefix),
    left_out: AtomicUsize::new(0),
  };
  // `link_os` has a file for Windows that does not compile, which shows that
  // other systems never read it.
  let mut cases = cases();
  cases.retain(|c| !c.ends_with("link_os"));
  run_all(&cases, &setup);
  let left_out = setup.left_out.into_inner();
  eprintln!("left out, as they use `os` or `thread`: {left_out}");
}
