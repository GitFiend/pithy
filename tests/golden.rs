//! Runs every program in `tests/cases`. Expectations are comments in the source:
//!
//! - `// expect: <text>` — one line of standard output, in order.
//! - `// trap: <text>` — the program must trap with a message containing the text.
//! - `// error: <text>` — compilation must fail with a diagnostic containing the text.
//! - `// link: <inputs>` — C files, next to the case, and flags such as `-lm`
//!   to compile and link with it.
//!
//! Generated C is built with warnings as errors and run under ASan and UBSan.

use std::path::Path;
use std::process::Command;
use std::{fs, thread};

fn expectations<'a>(src: &'a str, marker: &str) -> Vec<&'a str> {
    src.lines()
        .filter_map(|line| line.split_once(marker).map(|(_, text)| text.trim()))
        .collect()
}

fn run_case(path: &Path) -> Result<(), String> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let src = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let errors = expectations(&src, "// error:");
    let traps = expectations(&src, "// trap:");
    let expected_out: String = expectations(&src, "// expect:")
        .iter()
        .map(|l| format!("{l}\n"))
        .collect();

    let c_source = match pithy::compile(&name, &src) {
        Ok(_) if !errors.is_empty() => return Err("compiled, but errors were expected".to_string()),
        Ok(c) => c,
        Err(diags) => {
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

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let c_path = dir.join(format!("{name}.c"));
    let exe = dir.join(format!("{name}.bin"));
    fs::write(&c_path, &c_source).map_err(|e| e.to_string())?;
    let cc = Command::new("cc")
        .args([
            "-std=c11",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
        ])
        .args(["-Wall", "-Wextra", "-Werror", "-Wno-unused"])
        // Clang's -Wunused group excludes -Wunused-parameter (GCC's includes it).
        .arg("-Wno-unused-parameter")
        .arg("-o")
        .arg(&exe)
        .arg(&c_path)
        .args(
            expectations(&src, "// link:")
                .iter()
                .flat_map(|l| l.split_whitespace())
                .map(|input| {
                    if input.starts_with('-') {
                        input.into()
                    } else {
                        path.with_file_name(input).into_os_string()
                    }
                }),
        )
        .output()
        .map_err(|e| format!("cannot run cc: {e}"))?;
    if !cc.status.success() {
        return Err(format!(
            "cc failed on {}:\n{}",
            c_path.display(),
            String::from_utf8_lossy(&cc.stderr)
        ));
    }

    let run = Command::new(&exe).output().map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    if stdout != expected_out {
        return Err(format!(
            "stdout differs\n--- expected\n{expected_out}--- actual\n{stdout}--- stderr\n{stderr}"
        ));
    }
    match traps.as_slice() {
        [] if run.status.success() => Ok(()),
        [] => Err(format!("exited with {}\n{stderr}", run.status)),
        [trap] => {
            // The trap comment sits on the line that must be reported. Code
            // the compiler wrote has no line, and its traps end with `in`.
            let line = src.lines().position(|l| l.contains("// trap:")).unwrap() + 1;
            let wanted = if trap.ends_with(" in") {
                format!("trap: {trap} {name}\n")
            } else {
                format!("trap: {trap} {name}:{line}\n")
            };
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
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
    let mut cases: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "pithy"))
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no test cases in {}", dir.display());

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
