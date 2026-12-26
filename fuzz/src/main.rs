//! `cargo dev fuzz`: looks for bugs in the compiler with random programs.
//! See HACKING.md.

mod ast;
mod check;
mod generate;
mod interp;
mod mutate;
mod reduce;
mod rng;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ast::Program;
use check::{Bench, Bug, Build};
use interp::Outcome;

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
  let (text, lines) = program.render();
  let trap_line = outcome.trap.and_then(|(_, id)| lines.get(&id).copied());
  let bug = bench.check(&text, &outcome, trap_line, builds);
  Some((outcome, bug))
}

/// The program with what it should do in comments, as a case in
/// `tests/cases` has it.
fn as_case(program: &Program, outcome: &Outcome) -> String {
  let (text, lines) = program.render();
  let trap = (outcome.trap).and_then(|(why, id)| Some((why, *lines.get(&id)?)));
  let mut out = String::new();
  for (i, line) in text.lines().enumerate() {
    out += line;
    if let Some((why, at)) = trap
      && at == i + 1
    {
      out += &format!(" // trap: {why} at");
    }
    out.push('\n');
  }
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

  fn report(&self, seed: u64, bug: &Bug, text: &str) {
    let path = self.dir.join(format!("{seed}.pithy"));
    let saved = match std::fs::write(&path, text) {
      Ok(()) => path.display().to_string(),
      Err(e) => format!("not saved: {e}"),
    };
    // One call, so that two workers' reports do not mix.
    println!(
      "BUG {}\nseed {seed}, {saved}\n{}\n{text}",
      bug.kind,
      bug.detail.lines().take(12).collect::<Vec<_>>().join("\n")
    );
  }

  fn generated(&self, seed: u64, bench: &Bench) {
    let program = generate::program(seed);
    // The optimised build is for what is wrong in the C, which is rarer than
    // what the first shows, and takes longer.
    let builds = match seed.is_multiple_of(OPTIMISED_EVERY) {
      true => &self.builds[..],
      false => &self.builds[..1],
    };
    let Some((_, Some(bug))) = verdict(&program, bench, builds) else {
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
      Err(_) => small.render().0,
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
          self.report(seed, &bug, &text);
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
    print!("{}", as_case(&program, &outcome));
    if let Some(bug) = &bug {
      println!("BUG {}\n{}", bug.kind, bug.detail);
    }
    return Ok(bug.is_none());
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
              let text = as_case(&program, &outcome);
              panic!("seed {seed}: {}\n{}\n{text}", bug.kind, bug.detail);
            }
          }
        });
      }
    });
  }

  #[test]
  fn a_seed_gives_one_program() {
    let text = |seed| generate::program(seed).render().0;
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
