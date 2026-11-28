//! The standard library's files, which are inside the compiler, written out
//! so that an editor can open them: read-only, under the cache directory,
//! in a directory of their own for each version of their text.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use pithy::Analysis;

/// The prefix the compiler names the standard library's files with.
const PREFIX: &str = "<std>/";

/// Where the files are, once they are written; `None` if they could not be.
static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Writes the files, unless they already are, from an analysis: every
/// analysis has the whole standard library.
pub fn write(a: &Analysis) {
  DIR.get_or_init(|| write_all(a));
}

/// Where the file the compiler names `name`, such as `<std>/prelude.pithy`,
/// is on disk.
pub fn path(a: &Analysis, name: &str) -> Option<PathBuf> {
  let rest = name.strip_prefix(PREFIX)?;
  write(a);
  Some(DIR.get()?.as_ref()?.join(rest))
}

/// The compiler's name for a file, if it is one of these.
pub fn name_of(path: &Path) -> Option<String> {
  let rest = path.strip_prefix(DIR.get()?.as_ref()?).ok()?;
  Some(format!("{PREFIX}{}", rest.to_str()?))
}

fn write_all(a: &Analysis) -> Option<PathBuf> {
  let files: Vec<(&str, &str)> = a
    .sm
    .names()
    .filter_map(|name| Some((name.strip_prefix(PREFIX)?, a.sm.by_name(name)?.1)))
    .collect();
  let mut hasher = DefaultHasher::new();
  files.hash(&mut hasher);
  let base = pithy::cc::cache_dir().unwrap_or_else(|| std::env::temp_dir().join("pithy"));
  let dir = base.join("std").join(format!("{:016x}", hasher.finish()));
  for (rest, text) in files {
    let path = dir.join(rest);
    if fs::read_to_string(&path).is_ok_and(|t| t == text) {
      continue;
    }
    fs::create_dir_all(path.parent()?).ok()?;
    // A read-only file is replaced rather than written over.
    let _ = fs::remove_file(&path);
    fs::write(&path, text).ok()?;
    let mut perms = fs::metadata(&path).ok()?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms).ok()?;
  }
  dir.canonicalize().ok()
}
