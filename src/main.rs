use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::{env, fs, thread};

use pithy::copies::Counts;
use pithy::target::Target;
use pithy::turns::Turns;
use pithy::{cc, log};

const USAGE: &str =
  "usage: pithy <command> [file.pithy | dir] [C inputs] [options] [-- program arguments]

A directory is one program: every .pithy file in it, compiled together.
With no file or directory, a command works on the current directory.
The .c files of the program's packages are compiled and linked with it,
and so are the C libraries their `link \"name\"` lines name.

commands:
  build     compile to an executable
  run       compile, then run the program
  install   build for release, and put the program in ~/.local/bin, or in
            $PITHY_INSTALL_DIR, to run by name from any directory
  uninstall remove a program `install` put there: `pithy uninstall <name>`
  test      run the tests of a package, or of every package in a directory
            and below it, several tests at once: the `@test` functions in its
            `*_test.pithy` files, or in the one file named
  check     find the errors in a package and its test files, without
            building it; in a directory, every package in it and below it
  dead      list the declarations that no program of the project uses, and
            those that only its tests use
  loc       count the lines of code, comments and blanks in a file, or in the
            Pithy and C files of every package in a directory and below it
  emit-c    print the generated C
  fmt       format a file, or every .pithy file in a directory and below it
  doc       print documentation: `pithy doc` says of what

C inputs, for `build`, `run`, `test` and `install`: C sources, objects and libraries
(.c, .o, .a, .so, .dylib) to compile and link with the program.

options:
  -o <path>     output path for `build` (default: the source name without its
                extension, or with `.exe` for Windows)
  -l<name>      link the C library `name`, as `-lm`
  -L<dir>       look for libraries in `dir`
  --by-file     for `loc`: count each file too, those with the most code first
  --check       for `fmt`: change nothing, and list the files that would change
  --filter <w>  for `test`: run only the tests whose names contain `w`
  --release     for `build`, `run` and `test`: optimise the program, leave out
                the code it does not use, and strip it. It takes longer to
                build. Without it a build is quick, and can be debugged
  --fast        for `build`, `run` and `test`: optimise a little. The program
                runs several times faster, and a change is still quick to
                build, but a debugger cannot show every variable
  --copies      for `run` and `test`: say afterwards which lines copied a
                shared buffer by writing to it, how often and how much
  --target <t>  for `build`, `check` and `emit-c`: the system the program is
                for, as in `windows-x86_64` (default: this one)
  --sanitize    build with AddressSanitizer and UndefinedBehaviorSanitizer
  -- <args>     for `run`: pass the rest of the arguments to the program
  --version     print the git commit the compiler was built from

The C compiler is taken from $CC. If that is unset, it is `clang` when that
is installed, or else `cc`. To build for Windows from another system
it is `zig cc`.";

fn main() -> ExitCode {
  log::start(env::args().skip(1).collect());
  let code = match run() {
    Ok(code) => code,
    Err(msg) => {
      log::error(&msg);
      eprint!("{msg}");
      if !msg.ends_with('\n') {
        eprintln!();
      }
      1
    }
  };
  log::finish(code);
  ExitCode::from(code)
}

const COMMANDS: &[&str] = &[
  "build",
  "run",
  "install",
  "uninstall",
  "test",
  "check",
  "dead",
  "loc",
  "emit-c",
  "fmt",
  "doc",
];

/// Each option, and the commands that take it. Any other command given it
/// is an error, rather than leaving it out unseen.
const TAKES: &[(&str, &[&str])] = &[
  ("`-o`", &["build"]),
  ("`--sanitize`", &["build", "run", "test"]),
  ("`--target`", &["build", "check", "emit-c"]),
  ("`--copies`", &["run", "test"]),
  ("`--fast`", &["build", "run", "test"]),
  ("`--release`", &["build", "run", "test", "install"]),
  ("`--by-file`", &["loc"]),
  ("`--check`", &["fmt"]),
  ("`--filter`", &["test"]),
  (
    "C inputs, `-l` and `-L`",
    &["build", "run", "test", "install"],
  ),
  ("program arguments", &["run"]),
];

/// "`test` takes", or "`build`, `run` and `test` take".
fn takers_text(takers: &[&str]) -> String {
  let names: Vec<String> = takers.iter().map(|c| format!("`{c}`")).collect();
  match names.split_last() {
    Some((last, [])) => format!("{last} takes"),
    Some((last, rest)) => format!("{} and {last} take", rest.join(", ")),
    None => unreachable!("every option has a command that takes it"),
  }
}

/// Runs the command and returns its exit code.
fn run() -> Result<u8, String> {
  let mut command = None;
  let mut input = None;
  let mut output = None;
  let mut target = None;
  let mut sanitize = false;
  let mut copies = false;
  let mut fast = false;
  let mut release = false;
  let mut fmt_check = false;
  let mut by_file = false;
  // Passed on to the C compiler after the generated C, in order.
  let mut link: Vec<String> = Vec::new();
  let mut program_args: Vec<String> = Vec::new();
  let mut filter = None;
  let mut args = env::args().skip(1);
  while let Some(arg) = args.next() {
    match arg.as_str() {
      "--" => {
        program_args.extend(args.by_ref());
        break;
      }
      "-o" => output = Some(PathBuf::from(args.next().ok_or("`-o` needs a path")?)),
      "--target" => {
        let name = args.next().ok_or("`--target` needs a system")?;
        target = Some(Target::parse(&name)?);
      }
      "--sanitize" => sanitize = true,
      "--copies" => copies = true,
      "--fast" => fast = true,
      "--release" => release = true,
      "--check" => fmt_check = true,
      "--by-file" => by_file = true,
      "--filter" => filter = Some(args.next().ok_or("`--filter` needs a word")?),
      "-l" | "-L" => {
        let value = args.next().ok_or(format!("`{arg}` needs a value"))?;
        link.push(format!("{arg}{value}"));
      }
      _ if arg.len() > 2 && (arg.starts_with("-l") || arg.starts_with("-L")) => link.push(arg),
      // Asked for, so not an error: on standard output, with status 0.
      "-h" | "--help" => {
        println!("{USAGE}");
        return Ok(0);
      }
      "--version" => {
        println!("pithy {}", pithy::VERSION);
        return Ok(0);
      }
      _ if arg.starts_with('-') => return Err(format!("unknown option `{arg}`\n\n{USAGE}")),
      _ if command.is_none() => command = Some(arg),
      // Before the program, which is otherwise the first path: in `pithy
      // run glue.c`, the program is the current directory.
      // `loc` builds nothing, and counts a C file as any other.
      _ if is_c_input(&arg) && command.as_deref() != Some("loc") => link.push(arg),
      _ if input.is_none() => input = Some(PathBuf::from(arg)),
      _ => return Err(format!("unexpected argument `{arg}`\n\n{USAGE}")),
    }
  }
  let Some(command) = command else {
    return Err(USAGE.to_string());
  };
  if !COMMANDS.contains(&command.as_str()) {
    return Err(format!("unknown command `{command}`\n\n{USAGE}"));
  }
  let given = [
    (output.is_some(), "`-o`"),
    (target.is_some(), "`--target`"),
    (sanitize, "`--sanitize`"),
    (copies, "`--copies`"),
    (fast, "`--fast`"),
    (release, "`--release`"),
    (fmt_check, "`--check`"),
    (by_file, "`--by-file`"),
    (filter.is_some(), "`--filter`"),
    (!link.is_empty(), "C inputs, `-l` and `-L`"),
    (!program_args.is_empty(), "program arguments"),
  ];
  for (_, option) in given.iter().filter(|(given, _)| *given) {
    let (_, takers) = TAKES
      .iter()
      .find(|(o, _)| o == option)
      .expect("every option is in TAKES");
    if !takers.contains(&command.as_str()) {
      return Err(format!("only {} {option}\n\n{USAGE}", takers_text(takers)));
    }
  }
  if fast && release {
    return Err("`--fast` and `--release` are two ways to build; give one".to_string());
  }
  let target = target.unwrap_or(Target::HOST);
  let mode = if release || command == "install" {
    cc::Mode::Release
  } else if fast {
    cc::Mode::Fast
  } else {
    cc::Mode::Dev
  };
  if command == "doc" {
    let text = pithy::doc::doc(input.as_deref().and_then(Path::to_str))?;
    // A reader such as `head` may close the pipe early.
    let _ = std::io::stdout().write_all(text.as_bytes());
    return Ok(0);
  }
  if command == "uninstall" {
    let Some(name) = input.as_deref().map(Path::to_string_lossy) else {
      return Err(format!(
        "`uninstall` needs the name of a program\n\n{USAGE}"
      ));
    };
    let removed = pithy::install::uninstall(&pithy::install::bin_dir()?, &name)?;
    println!("removed {}", removed.display());
    return Ok(0);
  }
  let input = input.unwrap_or_else(|| PathBuf::from("."));
  if command == "fmt" {
    let report = pithy::fmt::fmt(&input, fmt_check)?;
    if fmt_check {
      for name in &report.changed {
        println!("{name}");
      }
    }
    for msg in &report.errors {
      eprintln!("{}", msg.trim_end());
    }
    let ok = report.errors.is_empty() && !(fmt_check && !report.changed.is_empty());
    return Ok(u8::from(!ok));
  }

  if command == "check" {
    return check(&input, target);
  }

  if command == "dead" {
    return dead(&input);
  }

  if command == "loc" {
    let table = pithy::loc::table(&pithy::loc::count(&input)?, by_file);
    // As for `doc`, the reader may close the pipe early.
    let _ = std::io::stdout().write_all(table.as_bytes());
    return Ok(0);
  }

  if command == "test" {
    // Counting copies is for one process at a time to do. Without turns, for
    // whatever reason, each package's tests run one at a time.
    let turns = match copies {
      true => None,
      false => Turns::start(cc::processors()).ok(),
    };
    let options = TestOptions {
      turns: turns.as_ref(),
      filter: filter.as_deref(),
      link: &link,
      mode,
      sanitize,
      copies,
    };
    return test(&input, &options);
  }

  let counts = copies.then(Counts::new).transpose()?;
  log::stage("load");
  let packages = pithy::load(&input, target)?;
  log::packages(&packages);
  log::stage("compile");
  let options = pithy::Options {
    tests: pithy::Tests::No,
    // `emit-c` shows the C as it is, without `#line`.
    debug: mode != cc::Mode::Release && command != "emit-c",
    copies: counts.is_some(),
  };
  let c_source =
    pithy::compile(&pithy::program_name(&input), &packages, options).inspect_err(log::failure)?;
  // The `.c` files of the program's packages come before the C inputs
  // given on the command line.
  let package_c = packages
    .iter()
    .flat_map(|p| &p.c_files)
    .map(|f| f.to_string_lossy().into_owned());
  link.splice(0..0, package_c);

  let libraries = |compiler: &cc::Compiler| {
    let all: Vec<pithy::link::Library> = packages
      .iter()
      .flat_map(|p| p.links.iter().cloned())
      .collect();
    pithy::link::resolve(&all, compiler)
  };
  match command.as_str() {
    "emit-c" => {
      print!("{}", c_source.single());
      Ok(0)
    }
    "build" => {
      // A directory builds into the current one, named after its package.
      let compiler = cc::Compiler::new(target)?;
      let windows = target.is_windows();
      let exe = output.unwrap_or_else(|| match input.is_dir() {
        true => PathBuf::from(pithy::program_name(&input) + if windows { ".exe" } else { "" }),
        false => input.with_extension(if windows { "exe" } else { "" }),
      });
      if exe.is_dir() {
        return Err(format!(
          "cannot write the program to {}, which is a directory; choose a path with `-o`",
          exe.display()
        ));
      }
      log::stage("cc");
      cc::build(
        &c_source,
        &exe,
        &compiler,
        mode,
        sanitize,
        &link,
        &libraries(&compiler)?,
      )?;
      Ok(0)
    }
    "install" => {
      let compiler = cc::Compiler::new(target)?;
      let dir = pithy::install::bin_dir()?;
      let name = pithy::install::program_name(&input);
      let part = pithy::install::prepare(&dir, &name)?;
      log::stage("cc");
      if let Err(e) = cc::build(
        &c_source,
        &part,
        &compiler,
        mode,
        sanitize,
        &link,
        &libraries(&compiler)?,
      ) {
        let _ = fs::remove_file(&part);
        return Err(e);
      }
      let target = pithy::install::finish(&dir, &name, &part, &input)?;
      println!("installed {}", target.display());
      if let Some(note) = pithy::install::path_note(&dir) {
        eprintln!("{note}");
      }
      Ok(0)
    }
    "run" => {
      let compiler = cc::Compiler::new(target)?;
      let exe = env::temp_dir().join(format!("pithy-{}", std::process::id()));
      log::stage("cc");
      cc::build(
        &c_source,
        &exe,
        &compiler,
        mode,
        sanitize,
        &link,
        &libraries(&compiler)?,
      )?;
      log::stage("run");
      let mut command = Command::new(&exe);
      command.args(&program_args);
      if let Some(counts) = &counts {
        command.env(pithy::copies::VAR, counts.path());
      }
      let status = command.status();
      let _ = fs::remove_file(&exe);
      let status = status.map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
      if let Some(counts) = &counts {
        eprint!("{}", counts.report(&c_source.sources, &packages)?);
      }
      // A program killed by a signal has no exit code.
      Ok(status.code().unwrap_or(1) as u8)
    }
    other => unreachable!("`{other}` is handled above"),
  }
}

fn is_c_input(arg: &str) -> bool {
  Path::new(arg)
    .extension()
    .is_some_and(|e| matches!(e.to_str(), Some("c" | "o" | "a" | "so" | "dylib")))
}

/// What `pithy test` was asked for, for every package it tests.
struct TestOptions<'a> {
  turns: Option<&'a Turns>,
  filter: Option<&'a str>,
  link: &'a [String],
  mode: cc::Mode,
  sanitize: bool,
  copies: bool,
}

/// What testing one package gave.
#[derive(Default)]
struct Tested {
  /// Whether every test passed, or why they did not run.
  passed: Option<Result<bool, String>>,
  /// What the tests' program wrote, unless it wrote straight to this
  /// program's output, and the report of `--copies`.
  stdout: Vec<u8>,
  stderr: Vec<u8>,
  /// For the log: how far it got, and what went wrong or how each test did.
  stage: &'static str,
  failure: Option<pithy::Failure>,
  results: Vec<u8>,
}

/// `pithy test`: builds and runs the tests of each package with test files,
/// as many packages at once as there are processors, and fails if any test
/// fails or any package does not build. What each gives is shown whole, in
/// the order of the packages.
fn test(input: &Path, options: &TestOptions) -> Result<u8, String> {
  let mut dirs = Vec::new();
  if input.is_dir() {
    pithy::package_dirs(input, &pithy::is_test_file, &mut dirs)?;
  } else {
    dirs.push(input.to_path_buf());
  }
  if let [dir] = &dirs[..] {
    let tested = test_package(dir, options, false);
    return Ok(u8::from(!show_tested(dir, &tested)));
  }
  if dirs.is_empty() {
    return Err(format!(
      "there are no test files, named `*{}`, in {} or below it",
      pithy::TEST_SUFFIX,
      pithy::shown(input)
    ));
  }
  let mut ok = true;
  let next = AtomicUsize::new(0);
  let (sender, receiver) = mpsc::channel();
  thread::scope(|s| {
    for _ in 0..cc::processors().min(dirs.len()) {
      let (sender, next, dirs) = (sender.clone(), &next, &dirs);
      let work = move || {
        loop {
          let i = next.fetch_add(1, Ordering::Relaxed);
          let Some(dir) = dirs.get(i) else { break };
          if sender.send((i, test_package(dir, options, true))).is_err() {
            break;
          }
        }
      };
      // The compiler recurses, and a thread has a smaller stack than the
      // main one unless told.
      thread::Builder::new()
        .stack_size(8 << 20)
        .spawn_scoped(s, work)
        .map_err(|e| format!("cannot start a thread: {e}"))?;
    }
    drop(sender);
    // Those that finished before one ahead of them.
    let mut waiting: Vec<Option<Tested>> = dirs.iter().map(|_| None).collect();
    let mut shown = 0;
    for (i, tested) in receiver {
      waiting[i] = Some(tested);
      while let Some(tested) = waiting.get_mut(shown).and_then(Option::take) {
        let dir = &dirs[shown];
        if shown > 0 {
          println!();
        }
        // `./calc` from `pithy test .` reads better as `calc`.
        let name = dir
          .strip_prefix(".")
          .ok()
          .filter(|d| !d.as_os_str().is_empty());
        println!("{}", name.unwrap_or(dir).display());
        ok &= show_tested(dir, &tested);
        shown += 1;
      }
    }
    Ok::<(), String>(())
  })?;
  Ok(u8::from(!ok))
}

/// Shows and logs what testing a package gave, and returns whether every
/// test passed.
fn show_tested(dir: &Path, tested: &Tested) -> bool {
  let mut stdout = std::io::stdout();
  let _ = stdout.write_all(&tested.stdout);
  let _ = stdout.flush();
  let _ = std::io::stderr().write_all(&tested.stderr);
  log::stage(tested.stage);
  if let Some(failure) = &tested.failure {
    log::failure(failure);
  }
  log::tests(&dir.to_string_lossy(), &tested.results);
  match &tested.passed {
    Some(Ok(passed)) => *passed,
    Some(Err(msg)) => {
      log::error(msg);
      eprint!("{msg}");
      if !msg.ends_with('\n') {
        eprintln!();
      }
      false
    }
    None => unreachable!("`test_package` sets it"),
  }
}

/// Builds the tests of one package, or of one of its test files, and runs
/// them. With `capture`, what they print is kept rather than shown.
fn test_package(input: &Path, options: &TestOptions, capture: bool) -> Tested {
  let mut tested = Tested::default();
  tested.passed = Some(run_tests(input, options, capture, &mut tested));
  tested
}

fn run_tests(
  input: &Path,
  options: &TestOptions,
  capture: bool,
  tested: &mut Tested,
) -> Result<bool, String> {
  let &TestOptions {
    turns,
    filter,
    link,
    mode,
    sanitize,
    copies,
  } = options;
  let counts = copies.then(Counts::new).transpose()?;
  tested.stage = "load";
  let packages = pithy::load_tests(input, Target::HOST)?;
  log::packages(&packages);
  tested.stage = "compile";
  let tests = match pithy::is_test_file(input) && input.is_file() {
    true => {
      let name = pithy::shown(input);
      let file = packages[0].files.iter().position(|f| f.name == name);
      pithy::Tests::File(file.ok_or_else(|| format!("{name} is for another operating system"))?)
    }
    false => pithy::Tests::All,
  };
  let options = pithy::Options {
    tests,
    debug: mode != cc::Mode::Release,
    copies: counts.is_some(),
  };
  let c_source = match pithy::compile(&input.to_string_lossy(), &packages, options) {
    Ok(c_source) => c_source,
    Err(failure) => {
      let msg = failure.text();
      tested.failure = Some(failure);
      return Err(msg);
    }
  };
  let mut inputs: Vec<String> = packages
    .iter()
    .flat_map(|p| &p.c_files)
    .map(|f| f.to_string_lossy().into_owned())
    .collect();
  inputs.extend(link.iter().cloned());
  let compiler = cc::Compiler::new(Target::HOST)?;
  let all: Vec<pithy::link::Library> = packages
    .iter()
    .flat_map(|p| p.links.iter().cloned())
    .collect();
  let libraries = pithy::link::resolve(&all, &compiler)?;
  let exe = env::temp_dir().join(cc::unique("test"));
  tested.stage = "cc";
  cc::build(
    &c_source, &exe, &compiler, mode, sanitize, &inputs, &libraries,
  )?;
  tested.stage = "run";
  let mut command = Command::new(&exe);
  command.args(filter);
  // For the log, the runner also writes how each test turned out.
  let results = log::active().then(|| exe.with_extension("results"));
  if let Some(results) = &results {
    command.env("PITHY_TEST_RESULTS", results);
  }
  if let Some(turns) = turns {
    command.env(pithy::turns::VAR, turns.path());
  }
  if let Some(counts) = &counts {
    command.env(pithy::copies::VAR, counts.path());
  }
  let status = match capture {
    true => command.stdin(Stdio::inherit()).output().map(|out| {
      tested.stdout = out.stdout;
      tested.stderr = out.stderr;
      out.status
    }),
    false => command.status(),
  };
  let _ = fs::remove_file(&exe);
  if let Some(results) = &results {
    tested.results = fs::read(results).unwrap_or_default();
    let _ = fs::remove_file(results);
  }
  let status = status.map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
  if let Some(counts) = &counts {
    let report = counts.report(&c_source.sources, &packages)?;
    tested.stderr.extend(report.into_bytes());
  }
  Ok(status.success())
}

/// `pithy check`: checks each package at and below `input`, with its test
/// files, as `build` and `test` would but without compiling C, and fails
/// if any has an error. An error in a package that several import is shown
/// once.
fn check(input: &Path, target: Target) -> Result<u8, String> {
  let mut dirs = Vec::new();
  if input.is_dir() {
    pithy::package_dirs(
      input,
      &|p| p.extension().is_some_and(|e| e == "pithy"),
      &mut dirs,
    )?;
  } else {
    dirs.push(input.to_path_buf());
  }
  if dirs.is_empty() {
    return Err(format!(
      "there are no .pithy files in {} or below it",
      pithy::shown(input)
    ));
  }
  let mut shown = HashSet::new();
  // The errors of the packages before this one, by where they are and what
  // kind they are. Their text can differ, as a type is named without its
  // package in the package's own check, `P`, and with it in others, `lib.P`.
  let mut reported = HashSet::new();
  let mut ok = true;
  for dir in &dirs {
    log::stage("load");
    let messages = match pithy::load_tests(dir, target) {
      Err(msg) => {
        log::error(&msg);
        vec![msg]
      }
      Ok(packages) => {
        log::packages(&packages);
        log::stage("check");
        // In test mode, so that a library package needs no `main`.
        let options = pithy::Options {
          tests: pithy::Tests::All,
          debug: false,
          copies: false,
        };
        match pithy::check(&packages, options) {
          Ok(()) => continue,
          Err(mut failure) => {
            ok = false;
            failure.retain(|r| !reported.contains(&place(r)));
            reported.extend(failure.records.iter().map(place));
            if failure.records.is_empty() {
              continue;
            }
            log::failure(&failure);
            failure.messages
          }
        }
      }
    };
    ok = false;
    for msg in messages {
      if shown.insert(msg.clone()) {
        eprint!("{msg}");
        if !msg.ends_with('\n') {
          eprintln!();
        }
      }
    }
  }
  Ok(u8::from(!ok))
}

/// Where an error is and what kind it is.
fn place(r: &pithy::diag::Record) -> (String, u32, u32, String) {
  (r.file.clone(), r.line, r.col, r.id.clone())
}

/// `pithy dead`: lists the declarations in `input` that nothing uses, and
/// those that only tests use, and fails if any are of the first kind. The
/// unused parts of a C binding are no failure, and are only counted unless
/// `input` is its file.
fn dead(input: &Path) -> Result<u8, String> {
  log::stage("load");
  let mut unused = Vec::new();
  let mut tests_only = Vec::new();
  for project in pithy::dead::projects(input)? {
    log::packages(&project.packages);
    log::stage("check");
    let report = pithy::dead::find(&project).map_err(|failure| {
      log::failure(&failure);
      failure.text()
    })?;
    unused.extend(report.unused);
    tests_only.extend(report.tests_only);
  }
  let (bindings, unused): (Vec<_>, Vec<_>) = unused.into_iter().partition(|d| d.in_binding);
  for (title, found) in [
    ("unused", &unused),
    ("used only by tests", &tests_only),
    ("unused C bindings", &bindings),
  ] {
    if !found.is_empty() {
      println!("{title}:");
      for line in pithy::dead::lines(found, input.is_dir()) {
        println!("  {line}");
      }
    }
  }
  Ok(u8::from(!unused.is_empty()))
}
