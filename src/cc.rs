//! Running the C compiler on the generated C. Each of a program's C files is
//! compiled apart, in parallel, and the object file kept in a cache under a
//! hash of its text, the C compiler and the flags. The next build finds the
//! files that did not change there, and compiles only the others.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};
use std::{env, fs, thread};

use crate::CProgram;
use crate::link::Flags;

/// The C compiler: `$CC`, or `cc`.
pub fn compiler() -> String {
  env::var("CC").unwrap_or_else(|_| "cc".to_string())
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

/// A name no other build uses at the same time, since tests build in
/// parallel, in this process and in others.
fn unique(what: &str) -> String {
  static NEXT: AtomicU32 = AtomicU32::new(0);
  let n = NEXT.fetch_add(1, Ordering::Relaxed);
  format!("pithy-{}-{n}-{what}", std::process::id())
}

/// Compiles the program's C files, then links them with the C inputs and
/// the libraries. The two steps are separate so that a failure is blamed on
/// the right one.
pub fn build(
  program: &CProgram,
  exe: &Path,
  sanitize: bool,
  link: &[String],
  libraries: &Flags,
) -> Result<(), String> {
  let compiler = compiler();
  let sanitize_flags: &[&str] = if sanitize {
    &["-g", "-fsanitize=address,undefined"]
  } else {
    &[]
  };
  let mut flags = vec!["-std=c11", "-O1"];
  flags.extend(sanitize_flags);
  let version = Command::new(&compiler)
    .arg("--version")
    .output()
    .map_err(|e| format!("cannot run the C compiler `{compiler}`: {e}"))?
    .stdout;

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
      &compiler,
      &version,
      &flags,
      env::consts::OS,
      env::consts::ARCH,
    )
      .hash(&mut hasher);
    let object = dir.join(format!("{:016x}.o", hasher.finish()));
    if object.is_file() {
      // Used now, so the cache keeps it.
      let _ = fs::File::options()
        .write(true)
        .open(&object)
        .and_then(|f| f.set_modified(SystemTime::now()));
      return Ok(object);
    }
    let c_path = env::temp_dir().join(unique("c")).with_extension("c");
    // Renamed once it is whole, since another build may be looking for it.
    let part = dir.join(unique("part"));
    fs::write(&c_path, text).map_err(|e| format!("cannot write {}: {e}", c_path.display()))?;
    let status = Command::new(&compiler)
      .args(&flags)
      .arg("-c")
      .arg("-o")
      .arg(&part)
      .arg(&c_path)
      .status();
    let _ = fs::remove_file(&c_path);
    let result = match status {
      Ok(s) if s.success() => match fs::rename(&part, &object) {
        Ok(()) => Ok(object),
        Err(e) => Err(format!("cannot write {}: {e}", object.display())),
      },
      Ok(_) => {
        Err("the C compiler rejected the generated code; this is a bug in pithy".to_string())
      }
      Err(e) => Err(format!("cannot run the C compiler `{compiler}`: {e}")),
    };
    let _ = fs::remove_file(&part);
    result
  };

  // As many compilers at once as there are processors.
  let files = program.files();
  let next = AtomicUsize::new(0);
  let results: Mutex<Vec<Option<Result<PathBuf, String>>>> = Mutex::new(vec![None; files.len()]);
  let workers = thread::available_parallelism().map_or(4, |n| n.get());
  thread::scope(|s| {
    for _ in 0..workers.min(files.len()) {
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
    let status = Command::new(&compiler)
      .args(["-O1", "-o"])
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
      .args(sanitize_flags)
      .status();
    match status {
      Ok(s) if s.success() => Ok(()),
      Ok(_) => Err(
        "linking failed; if a C function the program declares is missing, add a `link \"name\"` line for the library that defines it"
          .to_string(),
      ),
      Err(e) => Err(format!("cannot run the C compiler `{compiler}`: {e}")),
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
