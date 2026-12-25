//! `cargo dev`: the jobs of working on this repository, in one place. On its
//! own it lists them and asks which; `cargo dev install lsp` does one. It
//! shows each command before running it, and stops at the first that fails.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

struct Job {
  name: &'static str,
  about: &'static str,
  /// Whether what follows the name goes to the job's last command.
  takes_args: bool,
  steps: fn(&Path) -> Result<Vec<Step>, String>,
}

const JOBS: &[Job] = &[
  Job {
    name: "install",
    about: "the compiler and the language server",
    takes_args: false,
    steps: |root| Ok(vec![install(root, "."), install(root, "lsp")]),
  },
  Job {
    name: "install cli",
    about: "only the compiler",
    takes_args: false,
    steps: |root| Ok(vec![install(root, ".")]),
  },
  Job {
    name: "install lsp",
    about: "only the language server",
    takes_args: false,
    steps: |root| Ok(vec![install(root, "lsp")]),
  },
  Job {
    name: "test",
    about: "every test, the language server's included",
    takes_args: true,
    steps: |root| Ok(vec![step(root, "cargo", &["test", "--workspace"])]),
  },
  Job {
    name: "check",
    about: "formatting and clippy",
    takes_args: false,
    steps: |root| {
      Ok(vec![
        step(root, "cargo", &["fmt", "--all", "--check"]),
        step(
          root,
          "cargo",
          &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
          ],
        ),
      ])
    },
  },
  Job {
    name: "fuzz",
    about: "look for compiler bugs with random programs; --help lists its options",
    takes_args: true,
    steps: |root| {
      Ok(vec![step(
        root,
        "cargo",
        &["run", "--profile", "fuzz", "--package", "pithy-fuzz", "--"],
      )])
    },
  },
  Job {
    name: "bench",
    about: "time the benchmarks against Rust, adding to bench/results.csv",
    takes_args: true,
    steps: |root| Ok(vec![step(root, "bench/run.py", &[])]),
  },
  Job {
    name: "grammar",
    about: "regenerate the tree-sitter parser from grammar.js, and test it",
    takes_args: false,
    steps: grammar,
  },
  Job {
    name: "zed",
    about: "point the Zed extension at the last commit",
    takes_args: false,
    steps: |root| Ok(vec![step(root, "editors/zed/configure.sh", &[])]),
  },
];

/// A command, and the directory it runs in.
struct Step {
  dir: PathBuf,
  program: String,
  args: Vec<String>,
}

fn step(dir: &Path, program: &str, args: &[&str]) -> Step {
  Step {
    dir: dir.to_path_buf(),
    program: program.to_string(),
    args: args.iter().map(|a| a.to_string()).collect(),
  }
}

fn install(root: &Path, path: &str) -> Step {
  step(root, "cargo", &["install", "--path", path])
}

/// As `editors/tree-sitter-pithy/README.md` says to. Another version of the
/// CLI generates a different parser, so the pinned one is installed first
/// when it is not there.
fn grammar(root: &Path) -> Result<Vec<Step>, String> {
  const CLI: &str = ".cli/bin/tree-sitter";
  let dir = root.join("editors/tree-sitter-pithy");
  let pin = dir.join("cli-version");
  let pin = std::fs::read_to_string(&pin).map_err(|e| format!("{}: {e}", pin.display()))?;
  let version = pin.trim();
  // It prints `tree-sitter 0.25.0`, and a commit when it knows one.
  let installed = Command::new(dir.join(CLI))
    .arg("--version")
    .output()
    .is_ok_and(|out| {
      String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .any(|word| word == version)
    });
  let mut steps = Vec::new();
  if !installed {
    let args = [
      "install",
      "tree-sitter-cli",
      "--locked",
      "--version",
      version,
      "--root",
      ".cli",
    ];
    steps.push(step(&dir, "cargo", &args));
  }
  steps.push(step(&dir, CLI, &["generate"]));
  // `generate` rewrites these headers.
  steps.push(step(&dir, "git", &["checkout", "src/tree_sitter"]));
  steps.push(step(&dir, CLI, &["test"]));
  Ok(steps)
}

fn main() -> ExitCode {
  let mut words: Vec<String> = std::env::args().skip(1).collect();
  if matches!(words.first().map(String::as_str), Some("-h" | "--help")) {
    print!("{}", menu());
    return ExitCode::SUCCESS;
  }
  if words.is_empty() {
    print!("{}which? ", menu());
    let _ = io::stdout().flush();
    let mut line = String::new();
    if let Err(e) = io::stdin().read_line(&mut line) {
      eprintln!("cannot read the answer: {e}");
      return ExitCode::FAILURE;
    }
    words = line.split_whitespace().map(String::from).collect();
    if words.is_empty() {
      return ExitCode::SUCCESS;
    }
  }
  match pick(&words).and_then(|(job, args)| run(job, args)) {
    Ok(code) => ExitCode::from(code),
    Err(msg) => {
      eprintln!("{msg}");
      ExitCode::FAILURE
    }
  }
}

fn menu() -> String {
  let width = JOBS.iter().map(|j| j.name.len()).max().unwrap_or(0);
  let mut text = String::new();
  for (i, job) in JOBS.iter().enumerate() {
    text += &format!("  {}  {:width$}  {}\n", i + 1, job.name, job.about);
  }
  text
}

/// The job the words name, by its number or its name, and the words after it.
fn pick(words: &[String]) -> Result<(&'static Job, &[String]), String> {
  let by_number = words[0]
    .parse::<usize>()
    .ok()
    .and_then(|n| JOBS.get(n.checked_sub(1)?))
    .map(|job| (job, 1));
  let by_name = JOBS
    .iter()
    .map(|job| (job, job.name.split(' ').count()))
    .filter(|(job, n)| words.len() >= *n && job.name == words[..*n].join(" "))
    // `install lsp` rather than `install`.
    .max_by_key(|(_, n)| *n);
  let Some((job, used)) = by_number.or(by_name) else {
    return Err(format!("there is no job `{}`\n\n{}", words[0], menu()));
  };
  let rest = &words[used..];
  if !job.takes_args && !rest.is_empty() {
    return Err(format!(
      "`{}` takes nothing after it, found `{}`\n\n{}",
      job.name,
      rest.join(" "),
      menu()
    ));
  }
  Ok((job, rest))
}

/// Runs the job's commands, and gives the exit code of the one that failed.
fn run(job: &Job, args: &[String]) -> Result<u8, String> {
  let root = Path::new(env!("CARGO_MANIFEST_DIR"))
    .parent()
    .expect("`dev` is in the repository");
  let mut steps = (job.steps)(root)?;
  if let Some(last) = steps.last_mut() {
    last.args.extend(args.iter().cloned());
  }
  for step in steps {
    let place = match step.dir.strip_prefix(root) {
      Ok(dir) if !dir.as_os_str().is_empty() => format!("{} ", dir.display()),
      _ => String::new(),
    };
    let words: Vec<&str> = std::iter::once(&step.program)
      .chain(&step.args)
      .map(String::as_str)
      .collect();
    eprintln!("{place}$ {}", words.join(" "));
    // A path is from the step's directory; a bare name is on the `PATH`.
    let program = match step.program.contains('/') {
      true => step.dir.join(&step.program),
      false => PathBuf::from(&step.program),
    };
    let status = Command::new(program)
      .args(&step.args)
      .current_dir(&step.dir)
      .status()
      .map_err(|e| format!("cannot run {}: {e}", step.program))?;
    if !status.success() {
      return Ok(
        status
          .code()
          .and_then(|c| u8::try_from(c).ok())
          .unwrap_or(1),
      );
    }
  }
  Ok(0)
}

#[cfg(test)]
mod tests {
  use super::pick;

  fn picked(line: &str) -> Result<(&'static str, usize), String> {
    let words: Vec<String> = line.split_whitespace().map(String::from).collect();
    pick(&words).map(|(job, rest)| (job.name, rest.len()))
  }

  #[test]
  fn a_job_is_picked_by_name_or_number() {
    assert_eq!(picked("install"), Ok(("install", 0)));
    assert_eq!(picked("install lsp"), Ok(("install lsp", 0)));
    assert_eq!(picked("3"), Ok(("install lsp", 0)));
    assert_eq!(picked("bench nbody words"), Ok(("bench", 2)));
    for wrong in ["0", "99", "nope", "install nope", "check it"] {
      assert!(picked(wrong).is_err(), "{wrong}");
    }
  }
}
