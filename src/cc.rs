//! Running the C compiler on the generated C.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::{env, fs};

use crate::link::Flags;

/// The C compiler: `$CC`, or `cc`.
pub fn compiler() -> String {
  env::var("CC").unwrap_or_else(|_| "cc".to_string())
}

/// Compiles the generated C, then links it with the C inputs and the
/// libraries. The two steps are separate so that a failure is blamed on the
/// right one.
pub fn build(
  c_source: &str,
  exe: &Path,
  sanitize: bool,
  link: &[String],
  libraries: &Flags,
) -> Result<(), String> {
  // Each build has files of its own, since tests make them in parallel.
  static NEXT: AtomicU32 = AtomicU32::new(0);
  let n = NEXT.fetch_add(1, Ordering::Relaxed);
  let base = env::temp_dir().join(format!("pithy-{}-{n}", std::process::id()));
  let c_path = base.with_extension("c");
  let o_path = base.with_extension("o");
  fs::write(&c_path, c_source).map_err(|e| format!("cannot write {}: {e}", c_path.display()))?;
  let compiler = compiler();
  let sanitize_flags: &[&str] = if sanitize {
    &["-g", "-fsanitize=address,undefined"]
  } else {
    &[]
  };
  let status = Command::new(&compiler)
    .args(["-std=c11", "-O1", "-c", "-o"])
    .arg(&o_path)
    .arg(&c_path)
    .args(sanitize_flags)
    .status();
  let _ = fs::remove_file(&c_path);
  let result = match status {
    Ok(s) if s.success() => {
      let status = Command::new(&compiler)
        .args(["-O1", "-o"])
        .arg(exe)
        .arg(&o_path)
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
    }
    Ok(_) => Err("the C compiler rejected the generated code; this is a bug in pithy".to_string()),
    Err(e) => Err(format!("cannot run the C compiler `{compiler}`: {e}")),
  };
  let _ = fs::remove_file(&o_path);
  result
}
