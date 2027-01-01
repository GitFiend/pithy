//! `cargo dev fuzz`: looks for bugs in the compiler with random programs.
//! See HACKING.md.

mod ast;
mod breaks;
mod check;
mod generate;
mod interp;
mod mutate;
mod packages;
mod reduce;
mod rng;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ast::Program;
use check::{Bench, Bug, Build};
use interp::Outcome;
use packages::Text;

const USAGE: &str = "\
usage: cargo dev fuzz [options]
  --seconds <n>   how long to look for bugs (default 60)
  --seed <n>      the first program's seed; the others follow (default: the time)
  --jobs <n>      how many programs to check at once (default: two fewer than the cores)
  --mutate        change the programs in tests/cases instead, and only compile them
  --program <n>   print the program of one seed, and check only that
";

/// How many programs that fail alike are reduced, as they may be different
/// bugs. The rest are counted.
const EACH_KIND: usize = 2;

/// One program in this many is built with optimisation as well.
const OPTIMISED_EVERY: u64 = 4;

struct Args {
  seconds: u64,
  seed: u64,
  jobs: usize,
  mutate: bool,
  program: Option<u64>,
}

fn args() -> Result<Args, String> {
  let cores = std::thread::available_parallelism().map_or(4, usize::from);
  let mut args = Args {
    seconds: 60,
    seed: SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |d| d.as_secs() * 1_000_000),
    jobs: cores.saturating_sub(2).max(1),
    mutate: false,
    program: None,
  };
  let mut words = std::env::args().skip(1);
  while let Some(word) = words.next() {
    let mut number = || {
      let n = words.next().and_then(|w| w.parse::<u64>().ok());
      n.ok_or(format!("`{word}` needs a number"))
    };
    match word.as_str() {
      "--seconds" => args.seconds = number()?,
      "--seed" => args.seed = number()?,
      "--jobs" => args.jobs = number()?.max(1) as usize,
      "--program" => args.program = Some(number()?),
      "--mutate" => args.mutate = true,
      "-h" | "--help" => {
        print!("{USAGE}");
        std::process::exit(0);
      }
      _ => return Err(format!("unknown option `{word}`")),
    }
  }
  Ok(args)
}

/// Checks a generated program. `None` when the interpreter cannot run it,
/// which only a reduction causes.
fn verdict(program: &Program, bench: &Bench, builds: &[&Build]) -> Option<(Outcome, Option<Bug>)> {
  let outcome = interp::run(program).ok()?;
  let bug = bench.check(&packages::split(program), &outcome, builds);
  Some((outcome, bug))
}

/// The program with what it should do in comments, as a case in
/// `tests/cases` has it.
fn as_case(program: &Program, outcome: &Outcome) -> Text {
  let mut text = packages::split(program);
  if let Some((why, id)) = outcome.trap
    && let Some(&(file, at)) = text.lines.get(&id)
  {
    let file = &mut text.files[file].text;
    let mut lines: Vec<String> = file.lines().map(str::to_string).collect();
    lines[at - 1] += &format!(" // trap: {why} at");
    *file = lines.join("\n") + "\n";
  }
  text.files[0].text += &expected(outcome);
  text
}

fn expected(outcome: &Outcome) -> String {
  let mut out = String::new();
  for line in outcome.out.lines() {
    out += &format!("// expect: {line}\n");
  }
  const SHOWN: usize = 12;
  if outcome.drops.len() > SHOWN {
    out += &format!(
      "// {} drops, of which the first are:\n",
      outcome.drops.len()
    );
  }
  for d in outcome.drops.iter().take(SHOWN) {
    let by = d
      .to
      .map_or("the trap".to_string(), |to| format!("line {to}"));
    let from = d.from;
    out += &format!("// `{}` between line {from} of the rest and {by}\n", d.text);
  }
  out
}

#[derive(Default)]
struct Found {
  /// How many programs failed in each way.
  kinds: BTreeMap<String, usize>,
}

struct Search<'a> {
  args: &'a Args,
  /// Where the failing programs go.
  dir: &'a Path,
  builds: Vec<&'static Build>,
  next: AtomicU64,
  found: Mutex<Found>,
  started: Instant,
}

impl Search<'_> {
  /// Counts a bug, and says whether to report it.
  fn is_new(&self, bug: &Bug) -> bool {
    let mut found = self.found.lock().unwrap_or_else(|e| e.into_inner());
    let n = found.kinds.entry(bug.kind.clone()).or_default();
    *n += 1;
    *n <= EACH_KIND
  }

  /// Saves a program as a file, or as a directory if it has packages.
  fn save(&self, seed: u64, text: &Text) -> std::io::Result<PathBuf> {
    if !text.is_split() {
      let path = self.dir.join(format!("{seed}.pithy"));
      std::fs::write(&path, text.whole())?;
      return Ok(path);
    }
    let path = self.dir.join(seed.to_string());
    if path.exists() {
      // Of an earlier run with the seed, whose files can have other names.
      std::fs::remove_dir_all(&path)?;
    }
    for f in &text.files {
      let to = path.join(&f.name);
      std::fs::create_dir_all(to.parent().unwrap_or(&path))?;
      std::fs::write(to, &f.text)?;
    }
    std::fs::write(path.join("pithy.mod"), "module app\n")?;
    Ok(path)
  }

  fn report(&self, seed: u64, bug: &Bug, text: &Text) {
    let saved = match self.save(seed, text) {
      Ok(path) => path.display().to_string(),
      Err(e) => format!("not saved: {e}"),
    };
    // One call, so that two workers' reports do not mix.
    println!(
      "BUG {}\nseed {seed}, {saved}\n{}\n{}",
      bug.kind,
      bug.detail.lines().take(12).collect::<Vec<_>>().join("\n"),
      text.whole()
    );
  }

  fn generated(&self, seed: u64, bench: &Bench) {
    let program = generate::program(seed);
    // The optimised build is for what is wrong in the C, which is rarer than
    // what the first shows, and takes longer.
    let builds = match seed.is_multiple_of(OPTIMISED_EVERY) {
      true => &self.builds[..],
      // Those with sanitizers.
      false => &self.builds[..self.builds.len().min(2)],
    };
    let Some((_, bug)) = verdict(&program, bench, builds) else {
      return;
    };
    let Some(bug) = bug else {
      if let Some((text, bug)) = breaks::check(&program, seed)
        && self.is_new(&bug)
      {
        self.report(seed, &bug, &text);
      }
      return;
    };
    if !self.is_new(&bug) {
      return;
    }
    let same = |p: &Program| {
      verdict(p, bench, builds).is_some_and(|(_, b)| b.is_some_and(|b| b.kind == bug.kind))
    };
    let small = reduce::reduce(program, same);
    let text = match interp::run(&small) {
      Ok(outcome) => as_case(&small, &outcome),
      Err(_) => packages::split(&small),
    };
    let bug = match verdict(&small, bench, builds) {
      Some((_, Some(bug))) => bug,
      _ => bug,
    };
    self.report(seed, &bug, &text);
  }

  fn work(&self, bench: &Bench, cases: &mut [mutate::Case]) {
    while self.started.elapsed() < Duration::from_secs(self.args.seconds) {
      let seed = self.next.fetch_add(1, Ordering::Relaxed);
      if self.args.mutate {
        if let Some((text, bug)) = mutate::check(cases, seed, &bench.current())
          && self.is_new(&bug)
        {
          self.report(seed, &bug, &Text::one(text));
        }
      } else {
        self.generated(seed, bench);
      }
    }
  }
}

fn run(args: &Args) -> Result<bool, String> {
  let root = Path::new(env!("CARGO_MANIFEST_DIR"))
    .parent()
    .ok_or("`fuzz` is in the repository")?;
  let dir = root.join("target/fuzz-cases");
  // Of this run's own, as another may be going. It stays when the compiler
  // takes the process down, with what each worker was compiling.
  let work = dir.join(format!("run{}", std::process::id()));
  let result = run_in(args, root, &dir, &work);
  let _ = std::fs::remove_dir_all(&work);
  result
}

fn run_in(args: &Args, root: &Path, dir: &Path, work: &Path) -> Result<bool, String> {
  let builds = check::builds();
  if builds.is_empty() && !args.mutate {
    return Err("neither gcc nor clang is installed".to_string());
  }
  let bench = |name: String| {
    let path = work.join(name);
    Bench::new(path.clone()).map_err(|e| format!("{}: {e}", path.display()))
  };

  if let Some(seed) = args.program {
    let program = generate::program(seed);
    let (outcome, bug) =
      verdict(&program, &bench("one".to_string())?, &builds).ok_or("the program does not run")?;
    print!("{}", as_case(&program, &outcome).whole());
    if let Some(bug) = &bug {
      println!("BUG {}\n{}", bug.kind, bug.detail);
      return Ok(false);
    }
    if let Some((text, bug)) = breaks::check(&program, seed) {
      println!("BUG {}\n{}\n{}", bug.kind, bug.detail, text.whole());
      return Ok(false);
    }
    return Ok(true);
  }

  let search = Search {
    args,
    dir,
    builds,
    next: AtomicU64::new(args.seed),
    found: Mutex::default(),
    started: Instant::now(),
  };
  println!("fuzzing for {} s from seed {}", args.seconds, args.seed);
  std::thread::scope(|scope| -> Result<(), String> {
    for i in 0..args.jobs {
      let bench = bench(format!("worker{i}"))?;
      let search = &search;
      std::thread::Builder::new()
        .name(format!("worker{i}"))
        // The compiler's own thread has 8 MB.
        .stack_size(8 << 20)
        .spawn_scoped(scope, move || {
          let mut cases = match search.args.mutate {
            true => mutate::cases(root),
            false => vec![],
          };
          search.work(&bench, &mut cases);
        })
        .map_err(|e| e.to_string())?;
    }
    Ok(())
  })?;
  let tried = search.next.load(Ordering::Relaxed) - args.seed;
  let found = search.found.into_inner().unwrap_or_else(|e| e.into_inner());
  println!("{tried} programs, {} kinds of failure", found.kinds.len());
  for (kind, n) in &found.kinds {
    println!("  {n:5}  {kind}");
  }
  Ok(found.kinds.is_empty())
}

fn main() -> ExitCode {
  let args = match args() {
    Ok(args) => args,
    Err(e) => {
      eprint!("{e}\n{USAGE}");
      return ExitCode::from(2);
    }
  };
  check::catch_panics();
  match run(&args) {
    Ok(true) => ExitCode::SUCCESS,
    Ok(false) => ExitCode::FAILURE,
    Err(e) => {
      eprintln!("{e}");
      ExitCode::from(2)
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::ast::StmtKind;

  /// The generator and the interpreter agree with the compiler, on a few
  /// programs: a change to the language can need a change to them.
  #[test]
  fn generated_programs_do_what_the_interpreter_says() {
    let work = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fuzz-cases/test");
    let builds = check::builds();
    std::thread::scope(|scope| {
      for worker in 0..4 {
        let (work, builds) = (&work, &builds);
        scope.spawn(move || {
          let bench = Bench::new(work.join(format!("{worker}"))).unwrap();
          for seed in (worker..24).step_by(4) {
            let program = generate::program(seed);
            let (outcome, bug) = verdict(&program, &bench, &builds[..1]).unwrap();
            if let Some(bug) = bug {
              let text = as_case(&program, &outcome).whole();
              panic!("seed {seed}: {}\n{}\n{text}", bug.kind, bug.detail);
            }
          }
        });
      }
    });
  }

  /// The compiler compares places for these, which a change to the generator
  /// could easily leave out.
  #[test]
  fn some_programs_borrow_two_parts_of_a_variable() {
    let apart = |seed| usize::from(generate::program(seed).parts_apart() > 0);
    let found: usize = std::thread::scope(|scope| {
      let workers: Vec<_> = (0..8)
        .map(|w| scope.spawn(move || (w..48).step_by(8).map(apart).sum::<usize>()))
        .collect();
      workers.into_iter().map(|w| w.join().unwrap()).sum()
    });
    assert!(found >= 3, "only {found} of 48 programs do");
  }

  #[test]
  fn a_seed_gives_one_program() {
    let text = |seed| packages::split(&generate::program(seed)).whole();
    assert_eq!(text(3), text(3));
    assert_ne!(text(3), text(4));
  }

  #[test]
  fn a_program_is_reduced_to_what_fails() {
    let prints = |p: &Program| {
      let main = &p.funcs[p.funcs.len() - 1].body;
      // Not only a function that it calls.
      main.iter().any(|s| matches!(s.kind, StmtKind::Print(_)))
        && interp::run(p).is_ok_and(|o| o.trap.is_none())
    };
    let programs = (1..100).map(generate::program).filter(prints).take(4);
    let small: Vec<String> = programs
      .map(|p| reduce::reduce(p, prints).render().0)
      .collect();
    assert_eq!(small.len(), 4);
    for text in small {
      // `main` with its `print`. After it comes what the value needs.
      let main = text.lines().take_while(|l| *l != "}").count();
      assert_eq!(main, 2, "{text}");
      assert!(!text.contains("fn fun"), "{text}");
    }
  }
}
