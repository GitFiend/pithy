//! `pithy install` and `pithy uninstall`: a program built for release and
//! put in a directory on the shell's `PATH`, so that it runs by name from
//! any directory, as `cargo install` does.
//!
//! The directory keeps a record of what Pithy put there, `.pithy-installed`,
//! so that `uninstall` removes only a program `install` wrote, and `install`
//! does not overwrite a program something else did.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// The record's name, in the directory it describes.
const RECORD: &str = ".pithy-installed";

/// Where programs are installed: `$PITHY_INSTALL_DIR`, or `~/.local/bin`,
/// the directory the XDG base directory specification gives for a user's
/// executables.
pub fn bin_dir() -> Result<PathBuf, String> {
  if let Some(dir) = env::var_os("PITHY_INSTALL_DIR") {
    let dir = PathBuf::from(dir);
    if !dir.is_absolute() {
      return Err(format!(
        "PITHY_INSTALL_DIR is {}, which is not an absolute path",
        dir.display()
      ));
    }
    return Ok(dir);
  }
  let home = env::var_os("HOME")
    .map(PathBuf::from)
    .filter(|h| h.is_absolute())
    .ok_or("cannot tell where to install: HOME is not set; set PITHY_INSTALL_DIR")?;
  Ok(home.join(".local").join("bin"))
}

/// One program in the record: its name in the directory, and what it was
/// built from.
struct Entry {
  name: String,
  source: String,
}

fn read_record(dir: &Path) -> Vec<Entry> {
  let Ok(text) = fs::read_to_string(dir.join(RECORD)) else {
    return Vec::new();
  };
  text
    .lines()
    .filter_map(|line| {
      let (name, source) = line.split_once('\t')?;
      Some(Entry {
        name: name.to_string(),
        source: source.to_string(),
      })
    })
    .collect()
}

/// Writes the record whole, then renames it into place, so that a reader
/// never sees half of it.
fn write_record(dir: &Path, entries: &[Entry]) -> Result<(), String> {
  let text: String = entries
    .iter()
    .map(|e| format!("{}\t{}\n", e.name, e.source))
    .collect();
  let path = dir.join(RECORD);
  let part = dir.join(format!("{RECORD}-{}", std::process::id()));
  fs::write(&part, text)
    .and_then(|()| fs::rename(&part, &path))
    .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The name a program is installed under: a directory's is the name
/// `build` gives it, and a file's is its name without the extension.
pub fn program_name(input: &Path) -> String {
  match input.is_dir() {
    true => crate::program_name(input),
    false => input
      .file_stem()
      .unwrap_or(input.as_os_str())
      .to_string_lossy()
      .into_owned(),
  }
}

/// Checks that `name` can be installed in `dir`, and creates `dir` if it is
/// not there. Returns the path to build the program at; `finish` moves it
/// into place.
pub fn prepare(dir: &Path, name: &str) -> Result<PathBuf, String> {
  let target = dir.join(name);
  if target.exists() && !read_record(dir).iter().any(|e| e.name == name) {
    return Err(format!(
      "{} is already there, and pithy did not install it, so it is left as it is",
      target.display()
    ));
  }
  fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
  // In the same directory, so that the rename in `finish` does not cross
  // file systems.
  Ok(dir.join(format!(".{name}.pithy-part-{}", std::process::id())))
}

/// Moves the program built at `part` into place as `name`, and records it.
/// A rename rather than a copy: a copy of the program that is running goes
/// on running, and macOS does not kill the new one for a code signature
/// that no longer matches its file.
pub fn finish(dir: &Path, name: &str, part: &Path, source: &Path) -> Result<PathBuf, String> {
  let target = dir.join(name);
  if let Err(e) = fs::rename(part, &target) {
    let _ = fs::remove_file(part);
    return Err(format!("cannot write {}: {e}", target.display()));
  }
  let source = source
    .canonicalize()
    .unwrap_or_else(|_| source.to_path_buf());
  let mut entries = read_record(dir);
  entries.retain(|e| e.name != name);
  entries.push(Entry {
    name: name.to_string(),
    source: source.to_string_lossy().into_owned(),
  });
  write_record(dir, &entries)?;
  Ok(target)
}

/// Removes a program `install` put in `dir`. Returns its path.
pub fn uninstall(dir: &Path, name: &str) -> Result<PathBuf, String> {
  if name.is_empty() || name.contains('/') || name.starts_with('.') {
    return Err(format!("`{name}` is not the name of an installed program"));
  }
  let target = dir.join(name);
  let mut entries = read_record(dir);
  if !entries.iter().any(|e| e.name == name) {
    return Err(match target.exists() {
      true => format!(
        "pithy did not install {}, so it is left as it is",
        target.display()
      ),
      false => format!("there is no program `{name}` in {}", dir.display()),
    });
  }
  match fs::remove_file(&target) {
    Ok(()) => {}
    // Removed some other way: only the record is left to change.
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
    Err(e) => return Err(format!("cannot remove {}: {e}", target.display())),
  }
  entries.retain(|e| e.name != name);
  write_record(dir, &entries)?;
  Ok(target)
}

/// What to tell the user when the shell will not find programs in `dir`,
/// or `None` when `PATH` has it.
pub fn path_note(dir: &Path) -> Option<String> {
  let same = |p: &Path| {
    p == dir || (p.canonicalize().ok()).is_some_and(|c| Some(c) == dir.canonicalize().ok())
  };
  let path = env::var_os("PATH").unwrap_or_default();
  if env::split_paths(&path).any(|p| same(&p)) {
    return None;
  }
  // `$HOME/.local/bin` rather than `/Users/name/.local/bin`, to paste.
  let shown = env::var_os("HOME")
    .and_then(|h| dir.strip_prefix(h).ok())
    .map_or_else(
      || dir.display().to_string(),
      |rest| format!("$HOME/{}", rest.display()),
    );
  Some(format!(
    "note: {} is not on your PATH, so the shell will not find programs there by name.\n\
     Add this line to your shell's startup file, such as ~/.zshrc or ~/.bashrc, and open a new shell:\n\
     \n    export PATH=\"{shown}:$PATH\"",
    dir.display()
  ))
}
