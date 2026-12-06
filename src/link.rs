//! The C libraries a program names with `link "name"` lines, and the flags
//! that build and link it with them.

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
fn fill(path: &str) -> String {
  path
    .replace("{os}", crate::OS)
    .replace("{arch}", std::env::consts::ARCH)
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
pub fn resolve(libraries: &[Library], compiler: &str) -> Result<Flags, String> {
  let mut flags = Flags::default();
  let mut seen: Vec<&str> = vec!["m"];
  for lib in libraries {
    if seen.contains(&lib.name.as_str()) {
      continue;
    }
    seen.push(&lib.name);
    match kind(&lib.name) {
      Ok(Kind::Name(_)) => {}
      Ok(Kind::Framework(name)) => {
        if crate::OS != "macos" {
          return Err(format!(
            "{}: error: frameworks are macOS's; put this line in a file whose name ends in `_macos`, which only a build for macOS reads",
            lib.at
          ));
        }
        flags
          .libs
          .extend(["-framework".to_string(), name.to_string()]);
        continue;
      }
      Ok(Kind::Path(path)) => {
        let path = fill(path);
        let file = lib.dir.join(&path);
        let Ok(file) = file.canonicalize() else {
          return Err(format!(
            "{}: error: there is no library file `{}`",
            lib.at,
            file.display()
          ));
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
      Err(why) => return Err(format!("{}: error: {why}", lib.at)),
    }
    if let Some((cflags, libs)) = pkg_config(&lib.name) {
      flags.cflags.extend(cflags);
      flags.libs.extend(libs);
    } else if links(compiler, &lib.name) {
      flags.libs.push(format!("-l{}", lib.name));
    } else {
      return Err(format!(
        "{}: error: cannot find the C library `{}`: pkg-config does not know it, and the C compiler cannot find `-l{}`. Install it, or set PKG_CONFIG_PATH or LIBRARY_PATH to where it is",
        lib.at, lib.name, lib.name
      ));
    }
  }
  Ok(flags)
}

/// The compile and link flags `pkg-config` gives for a package, or `None`
/// when it does not know it or is not installed.
fn pkg_config(name: &str) -> Option<(Vec<String>, Vec<String>)> {
  let run = |what: &str| {
    let out = Command::new("pkg-config")
      .args([what, name])
      .stderr(Stdio::null())
      .output()
      .ok()?;
    if !out.status.success() {
      return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(
      text
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>(),
    )
  };
  Some((run("--cflags")?, run("--libs")?))
}

/// Whether the C compiler can link an empty program with `-l<name>`.
fn links(compiler: &str, name: &str) -> bool {
  // Each check has a file of its own, since tests make them in parallel.
  static NEXT: AtomicU32 = AtomicU32::new(0);
  let n = NEXT.fetch_add(1, Ordering::Relaxed);
  let exe = std::env::temp_dir().join(format!("pithy-link-{}-{n}", std::process::id()));
  let child = Command::new(compiler)
    .args(["-x", "c", "-", "-o"])
    .arg(&exe)
    .arg(format!("-l{name}"))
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
