//! Running the C compiler on the generated C. Each of a program's C files is
//! compiled apart, in parallel, and the object file kept in a cache under a
//! hash of its text, the C compiler and the flags. The next build finds the
//! files that did not change there, and compiles only the others. A release
//! build compiles the program as one file instead, so that the C compiler
//! sees all of it at once.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime};
use std::{env, fs, thread};

use crate::CProgram;
use crate::link::Flags;
use crate::target::Target;

/// The C compiler for a target, and the arguments every use of it starts with.
pub struct Compiler {
  pub target: Target,
  program: String,
  args: &'static [&'static str],
}

impl Compiler {
  /// For the system this runs on: `$CC`, or `clang` when it is on `PATH`, or
  /// `cc`. Clang built pithygit for release in 3.4 s and GCC in 8.8 s, was
  /// quicker in the other modes too, and what it built ran faster in most of
  /// `bench/`.
  ///
  /// For Windows from another system: `$CC`, which must build for Windows, or
  /// `zig cc`, which comes with the headers and libraries that takes.
  pub fn new(target: Target) -> Result<Compiler, String> {
    let given = env::var("CC").ok();
    if target == Target::HOST {
      let found = || if on_path("clang") { "clang" } else { "cc" }.to_string();
      return Ok(Compiler::host(&given.unwrap_or_else(found)));
    }
    let Some(program) = given else {
      if !on_path("zig") {
        return Err(format!(
          "building for {target} needs Zig, whose C compiler builds for Windows; install it, or set CC to another that does, such as `x86_64-w64-mingw32-gcc`"
        ));
      }
      return Ok(Compiler {
        target,
        program: "zig".to_string(),
        // Zig turns on UndefinedBehaviorSanitizer unless told not to.
        args: &[
          "cc",
          "-target",
          "x86_64-windows-gnu",
          "-fno-sanitize=undefined",
        ],
      });
    };
    // Any other would quietly build a program for the wrong system.
    let machine = Command::new(&program)
      .arg("-dumpmachine")
      .output()
      .map_err(|e| format!("cannot run the C compiler `{program}`: {e}"))?
      .stdout;
    let machine = String::from_utf8_lossy(&machine);
    if !(machine.contains("mingw") || machine.contains("windows-gnu")) {
      return Err(format!(
        "CC is `{program}`, which builds for `{}`, not for {target}; set it to a compiler such as `x86_64-w64-mingw32-gcc`, or unset it to use Zig",
        machine.trim()
      ));
    }
    Ok(Compiler {
      target,
      program,
      args: &[],
    })
  }

  /// A compiler by its name, which builds for the system this runs on.
  pub fn host(program: &str) -> Compiler {
    Compiler {
      target: Target::HOST,
      program: program.to_string(),
      args: &[],
    }
  }

  pub fn command(&self) -> Command {
    let mut command = Command::new(&self.program);
    command.args(self.args);
    command
  }

  /// What a program for the target must be linked with, whatever the mode.
  pub fn link_flags(&self) -> &'static [&'static str] {
    match self.target.is_windows() {
      // A program for Windows says how large its stack is. This is the
      // usual size elsewhere; the linkers' own are smaller or vary.
      true => &["-Wl,--stack,8388608"],
      false => &[],
    }
  }
}

/// The flags that build with the sanitizers, for a compiler whose
/// `--version` prints `version`. Clang's check of the type a function is
/// called by is left out, and GCC has none: it stops a callback that takes a
/// `ptr[App]` where C passes its `void *`, as C callbacks do.
pub fn sanitizers(version: &[u8]) -> Vec<&'static str> {
  let mut flags = vec!["-g", "-fsanitize=address,undefined"];
  if String::from_utf8_lossy(version).contains("clang") {
    flags.push("-fno-sanitize=function");
  }
  flags
}

/// Whether a directory of `PATH` has a file called `name`.
fn on_path(name: &str) -> bool {
  env::var_os("PATH").is_some_and(|path| env::split_paths(&path).any(|d| d.join(name).is_file()))
}

/// Where pithy keeps what it compiled for the next time, if there is such
/// a place: `$XDG_CACHE_HOME/pithy`, or `~/.cache/pithy`.
pub fn cache_dir() -> Option<PathBuf> {
  let absolute = |var| {
    env::var_os(var)
      .map(PathBuf::from)
      .filter(|p| p.is_absolute())
  };
  let base = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?;
  Some(base.join("pithy"))
}

/// How long an object file stays in the cache after a build last used it.
const KEEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// A file name nothing else uses at the same time, since programs are built
/// and tested in parallel, in this process and in others.
pub fn unique(what: &str) -> String {
  static NEXT: AtomicU32 = AtomicU32::new(0);
  let n = NEXT.fetch_add(1, Ordering::Relaxed);
  format!("pithy-{}-{n}-{what}", std::process::id())
}

/// As many at once as there are processors.
pub fn processors() -> usize {
  thread::available_parallelism().map_or(4, |n| n.get())
}

/// Runs a C compiler once fewer than `processors()` of them are running, for
/// all the builds of this process together: `pithy test` builds packages in
/// parallel, and each build compiles its files in parallel.
fn in_turn<T>(run: impl FnOnce() -> T) -> T {
  static RUNNING: Mutex<usize> = Mutex::new(0);
  static DONE: Condvar = Condvar::new();
  let running = RUNNING.lock().unwrap();
  *DONE.wait_while(running, |n| *n >= processors()).unwrap() += 1;
  let result = run();
  *RUNNING.lock().unwrap() -= 1;
  DONE.notify_one();
  result
}

/// How to build a program.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
  /// Quickly, to try a change: each C file apart, so that a change
  /// recompiles only the files it changed, with what a debugger needs.
  Dev,
  /// To run fast enough while working on the program: as `Dev`, but
  /// optimised a little, so that a debugger cannot show every variable.
  Fast,
  /// To run fast and be given to others: one C file, optimised, with the
  /// code nothing uses left out and the symbols stripped.
  Release,
}

/// Compiles the program's C files, then links them with the C inputs and
/// the libraries. The two steps are separate so that a failure is blamed on
/// the right one. The C should have `#line` in it, except for
/// `Mode::Release`.
pub fn build(
  program: &CProgram,
  exe: &Path,
  compiler: &Compiler,
  mode: Mode,
  sanitize: bool,
  link: &[String],
  libraries: &Flags,
) -> Result<(), String> {
  let name = &compiler.program;
  let target = compiler.target;
  if sanitize && target.is_windows() {
    return Err("`--sanitize` does not work for Windows yet".to_string());
  }
  let version = compiler
    .command()
    .arg("--version")
    .output()
    .map_err(|e| format!("cannot run the C compiler `{name}`: {e}"))?
    .stdout;
  let sanitize_flags = match sanitize {
    true => sanitizers(&version),
    false => Vec::new(),
  };
  // A dev build is not optimised, so that a debugger can show every
  // variable; `-Og` already loses some. Functions each in a section of
  // their own let the linker leave out the ones nothing calls.
  let optimise: &[&str] = match mode {
    Mode::Dev => &["-O0", "-g"],
    Mode::Fast => &["-O1", "-g"],
    Mode::Release => &["-O3", "-ffunction-sections", "-fdata-sections"],
  };
  let mut link_flags: Vec<&str> = optimise.to_vec();
  if mode == Mode::Release {
    link_flags.push(if target.is_macos() {
      "-Wl,-dead_strip"
    } else {
      "-Wl,--gc-sections"
    });
    // A sanitizer's reports need the symbols.
    if !sanitize && !target.is_macos() {
      link_flags.push("-s");
    }
  }
  link_flags.extend(&sanitize_flags);
  link_flags.extend(compiler.link_flags());
  let mut flags = vec!["-std=c11"];
  flags.extend(optimise);
  flags.extend(sanitize_flags);

  // Without a cache, the objects go in a directory of this build's own. A
  // directory that cannot be written is no cache.
  let cache = cache_dir().map(|d| d.join("obj")).filter(|d| {
    let probe = d.join(unique("probe"));
    fs::create_dir_all(d).is_ok()
      && fs::write(&probe, "")
        .and_then(|()| fs::remove_file(&probe))
        .is_ok()
  });
  let dir = match &cache {
    Some(dir) => dir.clone(),
    None => {
      let dir = env::temp_dir().join(unique("obj"));
      fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
      dir
    }
  };
  let compile = |text: &String| -> Result<PathBuf, String> {
    let mut hasher = DefaultHasher::new();
    (
      text,
      name,
      compiler.args,
      &version,
      &flags,
      target.os,
      target.arch,
    )
      .hash(&mut hasher);
    let key = format!("{:016x}", hasher.finish());
    let object = dir.join(format!("{key}.o"));
    // The C of a build with `#line` is kept by its object, where a debugger
    // stepping through code with no Pithy line, such as a helper, finds it.
    let keep_c = mode != Mode::Release && cache.is_some();
    let c_path = match keep_c {
      true => dir.join(format!("{key}.c")),
      false => env::temp_dir().join(unique("c")).with_extension("c"),
    };
    if object.is_file() && (!keep_c || c_path.is_file()) {
      // Used now, so the cache keeps them.
      for path in [&object, &c_path] {
        let _ = fs::File::options()
          .write(true)
          .open(path)
          .and_then(|f| f.set_modified(SystemTime::now()));
      }
      return Ok(object);
    }
    // Each is renamed once it is whole, since another build may be looking
    // for it.
    let part = dir.join(unique("part"));
    let c_part = c_path.with_file_name(unique("c-part"));
    fs::write(&c_part, text)
      .and_then(|()| fs::rename(&c_part, &c_path))
      .map_err(|e| format!("cannot write {}: {e}", c_path.display()))?;
    let status = in_turn(|| {
      compiler
        .command()
        .args(&flags)
        .arg("-c")
        .arg("-o")
        .arg(&part)
        .arg(&c_path)
        .status()
    });
    if !keep_c {
      let _ = fs::remove_file(&c_path);
    }
    let result = match status {
      Ok(s) if s.success() => match fs::rename(&part, &object) {
        Ok(()) => Ok(object),
        Err(e) => Err(format!("cannot write {}: {e}", object.display())),
      },
      Ok(_) => {
        Err("the C compiler rejected the generated code; this is a bug in pithy".to_string())
      }
      Err(e) => Err(format!("cannot run the C compiler `{name}`: {e}")),
    };
    let _ = fs::remove_file(&part);
    result
  };

  let files = match mode {
    Mode::Dev | Mode::Fast => program.files(),
    Mode::Release => vec![program.single()],
  };
  let next = AtomicUsize::new(0);
  let results: Mutex<Vec<Option<Result<PathBuf, String>>>> = Mutex::new(vec![None; files.len()]);
  thread::scope(|s| {
    for _ in 0..processors().min(files.len()) {
      s.spawn(|| {
        loop {
          let i = next.fetch_add(1, Ordering::Relaxed);
          let Some(text) = files.get(i) else { break };
          let result = compile(text);
          results.lock().unwrap()[i] = Some(result);
        }
      });
    }
  });
  let objects: Result<Vec<PathBuf>, String> = results
    .into_inner()
    .unwrap()
    .into_iter()
    .map(|r| r.expect("every file is compiled"))
    .collect();

  let result = objects.and_then(|objects| {
    let command = |linker: Option<&str>| {
      let mut c = compiler.command();
      if let Some(linker) = linker {
        c.arg(format!("-fuse-ld={linker}"));
      }
      c.args(&link_flags)
        .arg("-o")
        .arg(exe)
        .args(&objects)
        // For the packages' `.c` files, which may include the
        // libraries' headers.
        .args(&libraries.cflags)
        .args(link)
        .args(&libraries.libs)
        // The C library's maths, which the `math` package uses, is
        // apart from the rest of it on Linux.
        .arg("-lm")
        // For the `thread` package, on systems where it is apart.
        .arg("-pthread");
      c
    };
    // A faster linker is tried quietly. When it fails, for whatever
    // reason, the usual one links, and reports what is wrong as before.
    if mode != Mode::Release
      && let Some(linker) = fast_linker(target)
      && in_turn(|| command(Some(linker)).output())
        .is_ok_and(|o| o.status.success())
    {
      return Ok(());
    }
    let status = in_turn(|| command(None).status());
    match status {
      Ok(s) if s.success() => Ok(()),
      Ok(_) => Err(
        "linking failed; if a C function the program declares is missing, add a `link \"name\"` line for the library that defines it"
          .to_string(),
      ),
      Err(e) => Err(format!("cannot run the C compiler `{name}`: {e}")),
    }
  });
  match cache {
    Some(dir) => prune(&dir),
    None => {
      let _ = fs::remove_dir_all(&dir);
    }
  }
  result
}

/// A linker faster than the system's, for a dev or fast build, which is
/// linked each time it is built: `mold`, else `lld`, when the C compiler can find
/// it on `PATH`. Linking pithygame, with wgpu-native's static library, took
/// 0.54 s with GNU ld and 0.03 s with mold. Not on macOS, whose own linker
/// is already fast, nor for another system, which these may not link for.
fn fast_linker(target: Target) -> Option<&'static str> {
  if target.is_macos() || target != Target::HOST {
    return None;
  }
  ["mold", "lld"]
    .into_iter()
    .find(|name| on_path(&format!("ld.{name}")))
}

/// Removes the object files no build has used for a while, and what builds
/// that stopped half way left.
fn prune(dir: &Path) {
  let Ok(entries) = fs::read_dir(dir) else {
    return;
  };
  let now = SystemTime::now();
  for entry in entries.flatten() {
    let old = entry
      .metadata()
      .and_then(|m| m.modified())
      .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > KEEP);
    if old {
      let _ = fs::remove_file(entry.path());
    }
  }
}
