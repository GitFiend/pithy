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

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::{fs, thread};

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
fn load(path: &Path) -> Result<Vec<pithy::Package>, String> {
  let cases = path.parent().unwrap().canonicalize().unwrap();
  let mut packages = pithy::load(path)?;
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

fn run_case(path: &Path) -> Result<(), String> {
  let name = path.file_name().unwrap().to_string_lossy().into_owned();
  let packages = match load(path) {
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

  let links: Vec<pithy::link::Library> = packages
    .iter()
    .flat_map(|p| p.links.iter().cloned())
    .collect();
  let libraries = match pithy::link::resolve(&links, "cc") {
    Ok(flags) => flags,
    Err(msg) => {
      eprintln!("SKIP {}: {msg}", path.display());
      return Ok(());
    }
  };

  // The program's C files, compiled and linked together as `pithy build`
  // does, so that what they share is checked too.
  let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
  let exe = dir.join(format!("{name}.bin"));
  let mut c_paths = Vec::new();
  for (i, text) in c_source.files().iter().enumerate() {
    let c_path = dir.join(format!("{name}.{i}.c"));
    fs::write(&c_path, text).map_err(|e| e.to_string())?;
    c_paths.push(c_path);
  }
  let version = Command::new("cc")
    .arg("--version")
    .output()
    .map_err(|e| format!("cannot run cc: {e}"))?
    .stdout;
  let cc = Command::new("cc")
    .arg("-std=c11")
    .args(pithy::cc::sanitizers(&version))
    .arg("-fno-sanitize-recover=undefined")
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
  let mut child = Command::new(&exe)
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

#[test]
fn golden() {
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

  let results: Vec<_> = thread::scope(|scope| {
    let handles: Vec<_> = cases
      .iter()
      .map(|case| scope.spawn(move || run_case(case)))
      .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
  });

  let mut failures = 0;
  for (case, result) in cases.iter().zip(results) {
    if let Err(msg) = result {
      failures += 1;
      eprintln!("FAIL {}\n{msg}\n", case.display());
    }
  }
  assert!(failures == 0, "{failures} of {} cases failed", cases.len());
}
