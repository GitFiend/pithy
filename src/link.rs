//! The C libraries a program names with `link "name"` lines, and the flags
//! that build and link it with them.

use crate::cc::Compiler;
use crate::target::Target;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// One `link "name"` line of a package.
#[derive(Clone, Debug)]
pub struct Library {
  pub name: String,
  /// Where the line is, as `file:line`, for messages.
  pub at: String,
  /// The package's directory, which a path in the line is relative to.
  pub dir: PathBuf,
}

/// What a `link` line names.
#[derive(Debug, PartialEq)]
pub enum Kind<'a> {
  /// A library's name, for `pkg-config` or `-l`.
  Name(&'a str),
  /// `framework:Metal`, a macOS framework.
  Framework(&'a str),
  /// A library file, given by a path that contains a `/`, relative to
  /// the package, in which `{os}` and `{arch}` stand for the system and
  /// processor the program is built for.
  Path(&'a str),
}

/// What a `link` line names, or why it cannot name anything.
pub fn kind(name: &str) -> Result<Kind<'_>, &'static str> {
  if let Some(framework) = name.strip_prefix("framework:") {
    return if is_library_name(framework) {
      Ok(Kind::Framework(framework))
    } else {
      Err(
        "a framework's name is letters, digits, `_`, `-`, `+` and `.`, as in `link \"framework:Metal\"`",
      )
    };
  }
  if name.contains('/') {
    return Ok(Kind::Path(name));
  }
  if is_library_name(name) {
    Ok(Kind::Name(name))
  } else {
    Err(
      "a `link` line names a library, as in `link \"raylib\"` for `-lraylib`, a library file by a path with a `/` in it, or a macOS framework, as in `link \"framework:Metal\"`",
    )
  }
}

/// A path in a `link` line with `{os}` and `{arch}` filled in, as in
/// `linux-x86_64` or `macos-aarch64`.
fn fill(path: &str, target: Target) -> String {
  path
    .replace("{os}", target.os)
    .replace("{arch}", target.arch)
}

/// What the C compiler needs for a program's libraries.
#[derive(Default, Debug)]
pub struct Flags {
  /// For compiling the packages' `.c` files, such as `-I` for the
  /// libraries' headers.
  pub cflags: Vec<String>,
  /// For linking, such as `-L` and `-l`.
  pub libs: Vec<String>,
}

/// Whether `name` can be a library's name: what goes after `-l`, or the
/// name `pkg-config` knows it by. It cannot start with `-`, so it is never
/// taken for an option.
pub fn is_library_name(name: &str) -> bool {
  !name.is_empty()
    && !name.starts_with('-')
    && name
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
}

/// The flags for each library, in order, each library once. A library that
/// `pkg-config` knows takes its flags from there, which is how one installed
/// outside the C compiler's usual directories is found. Any other is linked
/// as `-l<name>`, after checking that the C compiler can find it. `m`, C's
/// maths library, is left out, since every program is linked with it.
///
/// Every library that cannot be found is reported, one per line, so that a
/// program missing several says so the first time.
pub fn resolve(libraries: &[Library], compiler: &Compiler) -> Result<Flags, String> {
  let target = compiler.target;
  let pkg_config_name = pkg_config_name(target);
  let mut flags = Flags::default();
  let mut errors = Vec::new();
  let mut seen: Vec<&str> = vec!["m"];
  for lib in libraries {
    if seen.contains(&lib.name.as_str()) {
      continue;
    }
    seen.push(&lib.name);
    match kind(&lib.name) {
      Ok(Kind::Name(_)) => {}
      Ok(Kind::Framework(name)) => {
        if !target.is_macos() {
          errors.push(format!(
            "{}: error: frameworks are macOS's; put this line in a file whose name ends in `_macos`, which only a build for macOS reads",
            lib.at
          ));
          continue;
        }
        flags
          .libs
          .extend(["-framework".to_string(), name.to_string()]);
        continue;
      }
      Ok(Kind::Path(path)) => {
        let path = fill(path, target);
        let file = lib.dir.join(&path);
        let Ok(file) = file.canonicalize() else {
          errors.push(format!(
            "{}: error: there is no library file `{}`",
            lib.at,
            file.display()
          ));
          continue;
        };
        // A shared library is also found when the program runs.
        let shared = (file.extension())
          .is_some_and(|e| e == "so" || e == "dylib")
          .then(|| file.parent().map(|d| format!("-Wl,-rpath,{}", d.display())))
          .flatten();
        flags.libs.push(file.display().to_string());
        flags.libs.extend(shared);
        continue;
      }
      Err(why) => {
        errors.push(format!("{}: error: {why}", lib.at));
        continue;
      }
    }
    match pkg_config(pkg_config_name, &lib.name) {
      PkgConfig::Found(cflags, libs) => {
        flags.cflags.extend(cflags);
        flags.libs.extend(libs);
      }
      _ if links(compiler, &lib.name) => flags.libs.push(format!("-l{}", lib.name)),
      PkgConfig::Unknown => errors.push(format!(
        "{}: error: cannot find the C library `{}`: {pkg_config_name} does not know it, and the C compiler cannot find `-l{}`. Install it, or set PKG_CONFIG_PATH or LIBRARY_PATH to where it is",
        lib.at, lib.name, lib.name
      )),
      PkgConfig::Missing => errors.push(format!(
        "{}: error: cannot find the C library `{}`: the C compiler cannot find `-l{}`, and {pkg_config_name}, which finds libraries installed elsewhere, is not installed. Install the library and {pkg_config_name}, or set LIBRARY_PATH to where the library is",
        lib.at, lib.name, lib.name
      )),
    }
  }
  if !errors.is_empty() {
    return Err(errors.join("\n"));
  }
  flags.cflags = once(flags.cflags);
  flags.libs = once(flags.libs);
  Ok(flags)
}

/// The flags with the repeats left out that pkg-config gives when two
/// libraries share a directory or a dependency, as SDL3_ttf repeats SDL3's,
/// which the macOS linker warns of. A directory (`-I`, `-L`, `-rpath`)
/// stays where it is first given; a library (`-l`) where it is last, after
/// every library that needs it, as a static library must be. Any other flag
/// is kept as it is, since some come in pairs, as `-framework Metal`.
fn once(flags: Vec<String>) -> Vec<String> {
  let is_dir = |f: &str| f.starts_with("-I") || f.starts_with("-L") || f.starts_with("-Wl,-rpath,");
  let is_lib = |f: &str| f.starts_with("-l");
  (flags.iter().enumerate())
    .filter(|(i, f)| {
      if is_dir(f) {
        !flags[..*i].contains(f)
      } else if is_lib(f) {
        !flags[i + 1..].contains(f)
      } else {
        true
      }
    })
    .map(|(_, f)| f.clone())
    .collect()
}

/// What `pkg-config` says of a package.
enum PkgConfig {
  /// Its compile and link flags.
  Found(Vec<String>, Vec<String>),
  /// It does not know the package.
  Unknown,
  /// pkg-config is not installed.
  Missing,
}

/// The `pkg-config` that knows the libraries for `target`. The plain one knows
/// those of the system it runs on; those for Windows are known to one with the
/// name that MinGW's packages give it.
fn pkg_config_name(target: Target) -> &'static str {
  match target.is_windows() && target != Target::HOST {
    true => "x86_64-w64-mingw32-pkg-config",
    false => "pkg-config",
  }
}

fn pkg_config(program: &str, name: &str) -> PkgConfig {
  let run = |what: &str| {
    let out = Command::new(program)
      .args([what, name])
      .stderr(Stdio::null())
      .output()
      .map_err(|_| PkgConfig::Missing)?;
    let text = (out.status.success())
      .then(|| String::from_utf8(out.stdout).ok())
      .flatten()
      .ok_or(PkgConfig::Unknown)?;
    Ok(
      text
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>(),
    )
  };
  match (run("--cflags"), run("--libs")) {
    (Ok(cflags), Ok(libs)) => PkgConfig::Found(cflags, libs),
    (Err(e), _) | (_, Err(e)) => e,
  }
}

/// Whether the C compiler can link an empty program with `-l<name>`.
fn links(compiler: &Compiler, name: &str) -> bool {
  // Each check has a file of its own, since tests make them in parallel.
  static NEXT: AtomicU32 = AtomicU32::new(0);
  let n = NEXT.fetch_add(1, Ordering::Relaxed);
  let exe = std::env::temp_dir().join(format!("pithy-link-{}-{n}", std::process::id()));
  let child = compiler
    .command()
    .args(["-x", "c", "-", "-o"])
    .arg(&exe)
    .arg(format!("-l{name}"))
    // Zig writes a `.pdb` beside a program for Windows that is not stripped.
    .args(compiler.target.is_windows().then_some("-s"))
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn();
  let Ok(mut child) = child else {
    return false;
  };
  let wrote = child
    .stdin
    .take()
    .is_some_and(|mut s| s.write_all(b"int main(void) { return 0; }\n").is_ok());
  let ok = child.wait().is_ok_and(|s| s.success()) && wrote;
  let _ = std::fs::remove_file(&exe);
  ok
}

#[cfg(test)]
mod tests {
  use super::*;

  fn strings(flags: &[&str]) -> Vec<String> {
    flags.iter().map(|f| f.to_string()).collect()
  }

  #[test]
  fn every_missing_library_is_reported() {
    let lib = |name: &str, line: u32| Library {
      name: name.to_string(),
      at: format!("a.pithy:{line}"),
      dir: std::env::temp_dir(),
    };
    let libraries = [
      lib("pithy-no-such-library", 1),
      lib("m", 2),
      lib("no/such/libfile.a", 3),
    ];
    let err = resolve(&libraries, &Compiler::new(Target::HOST).unwrap()).unwrap_err();
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 2, "{err}");
    assert!(
      lines[0].starts_with("a.pithy:1: error: cannot find the C library `pithy-no-such-library`")
    );
    assert!(lines[1].starts_with("a.pithy:3: error: there is no library file"));
  }

  #[test]
  fn repeated_flags_are_given_once() {
    let flags = strings(&[
      "-L/brew/lib",
      "-Wl,-rpath,/brew/lib",
      "-lSDL3",
      "-L/brew/ttf/lib",
      "-lSDL3_ttf",
      "-L/brew/lib",
      "-Wl,-rpath,/brew/lib",
      "-lSDL3",
      "-framework",
      "Metal",
      "-framework",
      "QuartzCore",
    ]);
    assert_eq!(
      once(flags),
      strings(&[
        "-L/brew/lib",
        "-Wl,-rpath,/brew/lib",
        "-L/brew/ttf/lib",
        "-lSDL3_ttf",
        "-lSDL3",
        "-framework",
        "Metal",
        "-framework",
        "QuartzCore",
      ])
    );
  }
}
