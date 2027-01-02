//! Changes the programs in `tests/cases` a little and compiles them. Most
//! changes make an error, so this tests that the compiler reports each one,
//! rather than panicking, and that what it accepts is valid C. The programs
//! are never run, since a change to one that writes files could do anything.

use std::path::Path;
use std::process::Command;

use crate::check::{Bug, general, quietly};
use crate::rng::Rng;

pub struct Case {
  packages: Vec<pithy::Package>,
  tokens: Vec<String>,
}

/// The cases that are one file and need no C library.
pub fn cases(root: &Path) -> Vec<Case> {
  let Ok(dir) = std::fs::read_dir(root.join("tests/cases")) else {
    return vec![];
  };
  let mut paths: Vec<_> = (dir.flatten().map(|e| e.path()))
    .filter(|p| p.extension().is_some_and(|e| e == "pithy"))
    .collect();
  paths.sort();
  (paths.iter())
    .filter_map(|p| {
      let packages = pithy::load(p, pithy::target::Target::HOST).ok()?;
      let text = &packages[0].files[0].text;
      let tokens = tokens(text);
      let plain = packages[0].links.is_empty() && !text.contains("// link:");
      (plain && tokens.len() > 1).then_some(Case { packages, tokens })
    })
    .collect()
}

/// The words, strings, spaces and symbols of a program, without comments.
fn tokens(text: &str) -> Vec<String> {
  let chars: Vec<char> = text.chars().collect();
  let class = |c: char| match c {
    ' ' => 1,
    _ if c.is_alphanumeric() || c == '_' => 2,
    _ => 0,
  };
  let (mut out, mut i) = (Vec::new(), 0);
  while i < chars.len() {
    let start = i;
    if chars[i..].starts_with(&['/', '/']) {
      while i < chars.len() && chars[i] != '\n' {
        i += 1;
      }
      continue;
    }
    if chars[i] == '"' {
      i += 1;
      while i < chars.len() && chars[i] != '"' && chars[i] != '\n' {
        i += if chars[i] == '\\' { 2 } else { 1 };
      }
      i = (i + 1).min(chars.len());
    } else {
      i += 1;
      while i < chars.len() && class(chars[start]) != 0 && class(chars[i]) == class(chars[start]) {
        i += 1;
      }
    }
    out.push(chars[start..i].iter().collect());
  }
  out
}

fn mutant(cases: &[Case], case: usize, rng: &mut Rng) -> String {
  let mut t = cases[case].tokens.clone();
  for _ in 0..1 + rng.below(3) {
    let words: Vec<usize> = (0..t.len()).filter(|&i| !t[i].trim().is_empty()).collect();
    if words.is_empty() {
      break;
    }
    let (at, other) = (*rng.pick(&words), *rng.pick(&words));
    match rng.below(5) {
      0 => {
        t.remove(at);
      }
      1 => t[at] = t[other].clone(),
      2 => t.swap(at, other),
      3 => {
        let from = rng.pick(cases);
        t[at] = rng.pick(&from.tokens).clone();
      }
      _ => {
        // Writes a line again somewhere else.
        let ends: Vec<usize> = (0..t.len()).filter(|&i| t[i] == "\n").collect();
        if ends.len() > 1 {
          let n = rng.below(ends.len() - 1);
          let line = t[ends[n]..ends[n + 1]].to_vec();
          let to = *rng.pick(&ends);
          t.splice(to..to, line);
        }
      }
    }
  }
  t.concat()
}

/// Compiles the changed program of a seed, and gives its text with the bug
/// when there is one.
pub fn check(cases: &mut [Case], seed: u64, current: &Path) -> Option<(String, Bug)> {
  if cases.is_empty() {
    return None;
  }
  let mut rng = Rng::new(seed);
  let case = rng.below(cases.len());
  let text = mutant(cases, case, &mut rng);
  let _ = std::fs::write(current, &text);
  let packages = &mut cases[case].packages;
  packages[0].files[0].text = text.clone();
  let bug = compile(packages, &current.with_extension("c")).err()?;
  Some((text, bug))
}

fn compile(packages: &[pithy::Package], c_path: &Path) -> Result<(), Bug> {
  let options = pithy::Options::default();
  let compiled = quietly(|| pithy::compile("case", packages, options))?;
  let checked = quietly(|| pithy::check(packages, options))?;
  let c = match (compiled, checked) {
    (Ok(c), _) => c,
    (Err(_), Err(_)) => return Ok(()),
    (Err(failure), Ok(())) => {
      return Err(Bug {
        kind: "`pithy check` misses an error".to_string(),
        detail: failure.text(),
      });
    }
  };
  if std::fs::write(c_path, c.single()).is_err() {
    return Ok(());
  }
  let Ok(cc) = Command::new("cc")
    .args(["-std=c11", "-w", "-fsyntax-only"])
    .arg(c_path)
    .output()
  else {
    return Ok(());
  };
  if cc.status.success() {
    return Ok(());
  }
  let detail = String::from_utf8_lossy(&cc.stderr).into_owned();
  let first = detail.lines().find_map(|l| l.split_once("error: "));
  let first = first.map_or("no message", |(_, m)| m);
  Err(Bug {
    kind: format!("cc rejects the C: {}", general(first)),
    detail,
  })
}
