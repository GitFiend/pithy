//! `--copies`: where a program copied a buffer because it was shared when
//! something wrote to it. The program counts them, in `copies.h`, in a file
//! that this makes and then reads.

use std::path::{Path, PathBuf};
use std::{env, fmt::Write, fs};

use crate::Package;
use crate::diag::LINE_BITS;

/// The environment variable that gives the program the file's path.
pub const VAR: &str = "PITHY_COPIES";

/// How many places a program can copy at before the rest are counted as one.
pub const SLOTS: usize = 16384;

/// The size of a `struct pithy_copy`.
const SLOT: usize = 128;

/// How many places a report lists.
const SHOWN: usize = 20;

/// The file a program counts its copies in, removed when this is dropped.
pub struct Counts {
  path: PathBuf,
}

struct Copy {
  copies: u64,
  bytes: u64,
  /// The place as the program's traps have it, or 0 for none.
  loc: u32,
  ty: String,
}

impl Counts {
  /// Makes the file, with every count 0.
  pub fn new() -> Result<Counts, String> {
    let path = env::temp_dir().join(crate::cc::unique("copies"));
    fs::File::create(&path)
      .and_then(|f| f.set_len((SLOTS * SLOT) as u64))
      .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(Counts { path })
  }

  pub fn path(&self) -> &Path {
    &self.path
  }

  /// What the program counted, the most bytes first, as text. `files` names
  /// the program's files, as `CProgram::sources` does, and `packages` has
  /// their text.
  pub fn report(&self, files: &[String], packages: &[Package]) -> Result<String, String> {
    let bytes =
      fs::read(&self.path).map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
    let mut copies: Vec<Copy> = bytes.as_chunks().0.iter().filter_map(slot).collect();
    if copies.is_empty() {
      return Ok("no shared buffer was copied\n".to_string());
    }
    copies
      .sort_by(|a, b| (b.bytes, b.copies, a.loc, &a.ty).cmp(&(a.bytes, a.copies, b.loc, &b.ty)));
    let place = |loc: u32| -> (String, &str) {
      let line = (loc & ((1 << LINE_BITS) - 1)) as usize;
      let file = ((loc >> LINE_BITS) as usize).checked_sub(1);
      let Some(name) = file.and_then(|i| files.get(i)) else {
        return ("(no line)".to_string(), "");
      };
      let text = packages
        .iter()
        .flat_map(|p| &p.files)
        .find(|f| f.name == *name)
        .and_then(|f| f.text.lines().nth(line.checked_sub(1)?))
        .unwrap_or("");
      (format!("{name}:{line}"), text.trim())
    };
    let rows: Vec<[String; 5]> = copies
      .iter()
      .take(SHOWN)
      .map(|c| {
        let (at, text) = place(c.loc);
        [
          // Lined up with "copies".
          count(c.copies) + if c.copies == 1 { "  " } else { "" },
          size(c.bytes),
          c.ty.clone(),
          at,
          text.to_string(),
        ]
      })
      .collect();
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let widths = [width(0), width(1), width(2), width(3)];
    let mut text = "shared buffers copied by a write:\n".to_string();
    for [n, bytes, ty, at, line] in &rows {
      let row = format!(
        "  {n:>0$}  {bytes:>1$}  {at:<3$}  {ty:<2$}  {line}",
        widths[0], widths[1], widths[2], widths[3]
      );
      writeln!(text, "{}", row.trim_end()).unwrap();
    }
    if copies.len() > SHOWN {
      let rest = &copies[SHOWN..];
      writeln!(
        text,
        "  and {} more, {} in all, at {} other places",
        count(rest.iter().map(|c| c.copies).sum()),
        size(rest.iter().map(|c| c.bytes).sum()),
        rest.len()
      )
      .unwrap();
    }
    Ok(text)
  }
}

impl Drop for Counts {
  fn drop(&mut self) {
    let _ = fs::remove_file(&self.path);
  }
}

/// Reads a `struct pithy_copy`, if it is in use.
fn slot(b: &[u8; SLOT]) -> Option<Copy> {
  let u64_at = |i: usize| u64::from_ne_bytes(b[i..i + 8].try_into().unwrap());
  let copies = u64_at(0);
  let ty = b[20..].split(|&b| b == 0).next().unwrap_or(&[]);
  (copies > 0).then(|| Copy {
    copies,
    bytes: u64_at(8),
    loc: u32::from_ne_bytes(b[16..20].try_into().unwrap()),
    ty: String::from_utf8_lossy(ty).into_owned(),
  })
}

/// "1 copy", or "99,996 copies".
fn count(n: u64) -> String {
  grouped(n) + if n == 1 { " copy" } else { " copies" }
}

/// "1,234": a number with its thousands apart.
pub(crate) fn grouped(n: u64) -> String {
  let digits = n.to_string();
  let mut text = String::new();
  for (i, d) in digits.chars().enumerate() {
    if i > 0 && (digits.len() - i).is_multiple_of(3) {
      text.push(',');
    }
    text.push(d);
  }
  text
}

/// "80 B", or "9.3 GB", in powers of 1000.
fn size(bytes: u64) -> String {
  let mut n = bytes as f64;
  let mut unit = "B";
  for next in ["kB", "MB", "GB", "TB", "PB"] {
    if n < 999.95 {
      break;
    }
    n /= 1000.0;
    unit = next;
  }
  match unit {
    "B" => format!("{bytes} B"),
    _ => format!("{n:.1} {unit}"),
  }
}

#[cfg(test)]
mod tests {
  use super::{count, size};

  #[test]
  fn numbers_as_a_report_shows_them() {
    assert_eq!(count(1), "1 copy");
    assert_eq!(count(999), "999 copies");
    assert_eq!(count(1_234_567), "1,234,567 copies");
    assert_eq!(size(999), "999 B");
    assert_eq!(size(1000), "1.0 kB");
    assert_eq!(size(999_999), "1.0 MB");
    assert_eq!(size(9_998_800_000), "10.0 GB");
  }
}
