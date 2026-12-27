//! Splits the text of a program over packages and files. What it does stays
//! the same, so what differs is a bug in how names are found, or in the code
//! for what is in another package.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::ast::{MATH, Program};
use crate::rng::Rng;

/// The file of a program that is not split.
pub const FILE: &str = "case.pithy";

/// Their paths, which end in their names. The first has `main`.
const PATHS: [&str; 3] = ["app", "app/ones", "app/twos"];

pub struct File {
  /// Its place in `PATHS`.
  package: usize,
  pub name: String,
  pub text: String,
}

/// A program as the compiler gets it.
pub struct Text {
  pub files: Vec<File>,
  /// The file and the line of each statement, by its id.
  pub lines: HashMap<usize, (usize, usize)>,
}

impl Text {
  /// A program in one file.
  pub fn one(text: String) -> Text {
    let file = File {
      package: 0,
      name: FILE.to_string(),
      text,
    };
    Text {
      files: vec![file],
      lines: HashMap::new(),
    }
  }

  pub fn packages(&self) -> Vec<pithy::Package> {
    let of = |package: usize| -> Vec<pithy::Source> {
      (self.files.iter().filter(|f| f.package == package))
        .map(|f| pithy::Source {
          name: f.name.clone(),
          text: f.text.clone(),
        })
        .collect()
    };
    (PATHS.iter().enumerate())
      .map(|(i, path)| pithy::Package {
        path: if self.is_split() { path } else { "" }.to_string(),
        files: of(i),
        c_files: vec![],
        links: vec![],
      })
      .filter(|p| !p.files.is_empty())
      .collect()
  }

  pub fn is_split(&self) -> bool {
    self.files.len() > 1
  }

  /// Every file, with a line before each that names it if there are more.
  pub fn whole(&self) -> String {
    let mut out = String::new();
    for f in &self.files {
      if self.is_split() {
        out += &format!("// ---- {}\n", f.name);
      }
      out += &f.text;
    }
    out
  }
}

/// A declaration at the top of the program's text.
struct Item<'a> {
  /// The word it starts with.
  word: &'a str,
  /// What the whole program calls it.
  name: &'a str,
  /// Its lines, and where the first is.
  lines: Vec<&'a str>,
  at: usize,
  package: usize,
  file: usize,
}

/// How a file writes a name from another package.
#[derive(Clone, Copy, PartialEq)]
enum Way {
  Qualified,
  Listed,
  Renamed,
  /// A call that finds the function in the package of its first argument.
  Bare,
}

/// A number that a program's layout gives a name, whatever else is in the
/// program, so that it stays as it is while the program is reduced.
fn number(layout: u64, name: &str) -> Rng {
  let mut hash = layout;
  for b in name.bytes() {
    hash = (hash ^ b as u64).wrapping_mul(0x100_0000_01B3);
  }
  Rng::new(hash)
}

fn is_word(c: char) -> bool {
  c.is_ascii_alphanumeric() || c == '_'
}

/// Gives `f` each word of a line that could name a declaration, with what
/// comes after it, and puts what it returns in the word's place.
fn each_word<'t>(line: &'t str, mut f: impl FnMut(&'t str, &'t str) -> Option<String>) -> String {
  let mut out = String::new();
  let mut rest = line;
  let mut quoted = false;
  while let Some(c) = rest.chars().next() {
    let mut len = c.len_utf8();
    if quoted && c == '\\' {
      len += rest[len..].chars().next().map_or(0, char::len_utf8);
    } else if c == '"' {
      quoted = !quoted;
    } else if !quoted && is_word(c) {
      len = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
      // After a dot it is a field or a variant, but not after the two of a
      // range.
      if (!out.ends_with('.') || out.ends_with(".."))
        && let Some(new) = f(&rest[..len], &rest[len..])
      {
        out += &new;
        rest = &rest[len..];
        continue;
      }
    }
    out += &rest[..len];
    rest = &rest[len..];
  }
  out
}

fn items(text: &str) -> Vec<Item<'_>> {
  let mut items: Vec<Item> = Vec::new();
  let mut open = false;
  for (i, line) in text.lines().enumerate() {
    if open {
      let item = items.last_mut().expect("one is open");
      item.lines.push(line);
      open = line != "}";
      continue;
    }
    let (word, rest) = line.split_once(' ').expect("it declares something");
    items.push(Item {
      word,
      name: &rest[..rest.find(|c| !is_word(c)).unwrap_or(rest.len())],
      lines: vec![line],
      at: i + 1,
      package: 0,
      file: 0,
    });
    open = line.ends_with('{');
  }
  items
}

/// Whether the compiler finds it by the type it is for.
fn is_implicit(name: &str) -> bool {
  matches!(name, "str" | "drop")
}

/// The type of a function's first parameter, if the program declares it.
fn first_type<'a>(item: &Item<'a>, types: &BTreeSet<&str>) -> Option<&'a str> {
  let (_, params) = item.lines[0].split_once('(')?;
  let (param, ty) = params.split_once(": ")?;
  if param.contains(')') {
    return None;
  }
  let name = &ty[..ty.find(|c| !is_word(c))?];
  types.contains(name).then_some(name)
}

/// The imports of the standard library that a file needs: of `math` with the
/// names of the functions that are called on their first argument.
fn std_imports(text: &str) -> String {
  let called: Vec<&str> = (MATH.into_iter())
    .filter(|name| {
      let call = format!(".{name}(");
      (text.match_indices(&call)).any(|(i, _)| !text[..i].ends_with("math"))
    })
    .collect();
  let mut out = String::new();
  if !called.is_empty() {
    out += &format!("import \"math\" {{ {} }}\n", called.join(", "));
  } else if text.contains("math.") {
    out += "import \"math\"\n";
  }
  if text.contains("thread.") {
    out += "import \"thread\"\n";
  }
  out
}

pub fn split(program: &Program) -> Text {
  let (text, lines) = program.render();
  let layout = program.layout;
  if layout == 0 {
    let imports = std_imports(&text);
    let above = imports.lines().count();
    let lines = (lines.into_iter())
      .map(|(id, at)| (id, (0, at + above)))
      .collect();
    return Text {
      lines,
      ..Text::one(imports + &text)
    };
  }

  let mut items = items(&text);
  let types: BTreeSet<&str> = (items.iter())
    .filter(|i| matches!(i.word, "struct" | "enum"))
    .map(|i| i.name)
    .collect();
  let generic: BTreeSet<&str> = (items.iter())
    .filter(|i| types.contains(i.name) && i.lines[0].contains(&format!("{}[", i.name)))
    .map(|i| i.name)
    .collect();
  // The functions that a call finds by the type of its first argument.
  let mut by_type: BTreeSet<&str> = BTreeSet::new();
  for item in &mut items {
    let mut n = number(layout, item.name);
    item.package = match item.name {
      "main" => 0,
      _ => n.below(PATHS.len()),
    };
    item.file = n.below(2);
    if item.word == "fn"
      && let Some(ty) = first_type(item, &types)
      && (is_implicit(item.name) || item.name.starts_with("text") || n.percent(60))
    {
      item.package = number(layout, ty).below(PATHS.len());
      // A generic one may take its types from the function, which then has
      // to be known first.
      if !generic.contains(ty) {
        by_type.insert(item.name);
      }
    }
  }

  // Types and globals of two packages have the same names.
  let mut counts: BTreeMap<(usize, &str), usize> = BTreeMap::new();
  let mut named: BTreeMap<&str, (usize, &str, String)> = BTreeMap::new();
  for item in items.iter().filter(|i| !is_implicit(i.name)) {
    let own = match item.word {
      "struct" | "enum" | "var" => {
        let n = counts.entry((item.package, item.word)).or_default();
        *n += 1;
        let letter = match item.word {
          "struct" => "S",
          "enum" => "E",
          _ => "g",
        };
        format!("{letter}{}", *n - 1)
      }
      _ => item.name.to_string(),
    };
    named.insert(item.name, (item.package, item.word, own));
  }

  let mut files: Vec<File> = Vec::new();
  let mut moved: HashMap<usize, (usize, usize)> = HashMap::new();
  let mut bare: BTreeSet<(usize, &str)> = BTreeSet::new();
  for (package, path) in PATHS.iter().enumerate() {
    for file in 0..2 {
      let mine: Vec<&Item> = (items.iter())
        .filter(|i| i.package == package && i.file == file)
        .collect();
      if mine.is_empty() {
        continue;
      }
      let name = format!("{}{}.pithy", ["a", "b"][file], package);
      let name = match path.strip_prefix("app/") {
        Some(dir) => format!("{dir}/{name}"),
        None => name,
      };
      let called = |other: usize| {
        let last = PATHS[other].rsplit('/').next().expect("it has a part");
        match number(layout, &format!("{name} {last}")).percent(30) {
          true => format!("{last}z"),
          false => last.to_string(),
        }
      };
      // The packages it imports, and the names it lists from each.
      let mut imports: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
      let mut body: Vec<(usize, String)> = Vec::new();
      for item in &mine {
        for (i, line) in item.lines.iter().enumerate() {
          let mut new = each_word(line, |word, after| {
            let (home, kind, own) = named.get(word)?;
            if *home == package {
              return Some(own.clone());
            }
            let mut n = number(layout, &format!("{name} {word}"));
            let way = match (*kind, n.below(3)) {
              ("var", _) => Way::Qualified,
              ("fn", _) if by_type.contains(word) && after.starts_with('(') && n.percent(50) => {
                Way::Bare
              }
              (_, 0) => Way::Qualified,
              ("fn" | "trait", 1) => Way::Listed,
              _ => Way::Renamed,
            };
            if way == Way::Bare {
              bare.insert((package, word));
              return None;
            }
            let listed = imports.entry(*home).or_default();
            Some(match way {
              Way::Qualified => format!("{}.{own}", called(*home)),
              Way::Listed => {
                bare.insert((package, word));
                listed.insert(own.clone());
                own.clone()
              }
              _ => {
                listed.insert(format!("{own} as {word}x"));
                format!("{word}x")
              }
            })
          });
          if item.word == "struct" {
            new = public_fields(&new);
          }
          if i == 0 && !is_implicit(item.name) && item.name != "main" {
            new = format!("pub {new}");
          }
          body.push((item.at + i, new));
        }
      }
      let mut text = String::new();
      for (other, listed) in &imports {
        let last = PATHS[*other].rsplit('/').next().expect("it has a part");
        let called = called(*other);
        text += &format!("import \"{}\"", PATHS[*other]);
        if called != last {
          text += &format!(" as {called}");
        }
        if !listed.is_empty() {
          let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
          text += &format!(" {{ {} }}", listed.join(", "));
        }
        text.push('\n');
      }
      let lines: Vec<&str> = body.iter().map(|(_, line)| line.as_str()).collect();
      text += &std_imports(&lines.join("\n"));
      let above = text.lines().count();
      for (i, (at, line)) in body.into_iter().enumerate() {
        moved.insert(at, (files.len(), above + i + 1));
        text += &line;
        text.push('\n');
      }
      files.push(File {
        package,
        name,
        text,
      });
    }
  }
  // Functions that no other package can see, with the names of some that
  // these packages have from elsewhere.
  let mut last: BTreeMap<usize, usize> = BTreeMap::new();
  for (i, f) in files.iter().enumerate() {
    last.insert(f.package, i);
  }
  for (package, i) in last {
    for (name, (home, kind, _)) in &named {
      if *kind == "fn"
        && *home != package
        && *name != "main"
        && !bare.contains(&(package, *name))
        && number(layout, &format!("{package} {name}")).percent(30)
      {
        files[i].text += &format!("fn {name}(x: i64): i64 {{ return x }}\n");
      }
    }
  }
  Text {
    files,
    lines: (lines.into_iter())
      .map(|(id, at)| (id, moved[&at]))
      .collect(),
  }
}

/// The line that declares a struct, with each field `pub`.
fn public_fields(line: &str) -> String {
  each_word(line, |word, after| {
    after.starts_with(": ").then(|| format!("pub {word}"))
  })
}

/// Whether a text has a word with something else around it.
fn has_word(text: &str, word: &str) -> bool {
  text
    .match_indices(word)
    .any(|(i, _)| !text[..i].ends_with(is_word) && !text[i + word.len()..].starts_with(is_word))
}

/// Whether a file does not compile without an import. It does if all that the
/// import gives is functions that a call finds without it, in the package of
/// its first argument.
fn is_needed(text: &Text, file: &File, import: &str) -> bool {
  let path = import.split('"').nth(1).expect("it has a path");
  let Some(package) = PATHS.iter().position(|p| *p == path) else {
    return true;
  };
  let last = path.rsplit('/').next().expect("it has a part");
  let qualified = (["", "z"].iter()).any(|z| {
    let name = format!("{last}{z}.");
    (file.text.match_indices(&name)).any(|(i, _)| !file.text[..i].ends_with(is_word))
  });
  let Some((_, listed)) = import.split_once("{ ") else {
    return true;
  };
  let lines = || {
    let files = text.files.iter().filter(|f| f.package == package);
    files.flat_map(|f| f.text.lines())
  };
  let is_type = |name: &str| {
    lines().any(|l| {
      let decl = l
        .strip_prefix("pub struct ")
        .or(l.strip_prefix("pub enum "));
      decl.is_some_and(|l| l.starts_with(name) && !l[name.len()..].starts_with(is_word))
    })
  };
  let is_found = |name: &str| {
    let start = format!("pub fn {name}");
    lines()
      .filter_map(|l| l.strip_prefix(&start))
      .filter(|l| !l.starts_with(is_word))
      .filter_map(|l| l.split_once('(')?.1.split_once(": "))
      .any(|(_, ty)| is_type(&ty[..ty.find(|c| !is_word(c)).unwrap_or(ty.len())]))
  };
  let mut listed = listed.trim_end_matches(" }").split(", ");
  qualified || listed.any(|name| name.contains(" as ") || !is_found(name))
}

/// Programs that each lack something that one package needs of another.
pub fn lacking(text: &Text, rng: &mut Rng) -> Vec<(&'static str, Text)> {
  let without = |file: usize, line: usize, new: String| {
    let mut files: Vec<File> = (text.files.iter())
      .map(|f| File {
        package: f.package,
        name: f.name.clone(),
        text: f.text.clone(),
      })
      .collect();
    let mut lines: Vec<&str> = text.files[file].text.lines().collect();
    let marked = format!("{new} // was: {}", lines[line]);
    lines[line] = marked.trim_start();
    files[file].text = lines.join("\n") + "\n";
    Text {
      files,
      lines: HashMap::new(),
    }
  };
  // How a file writes a name from a package, if it does.
  let written = |f: &File, package: usize, name: &str| -> Option<String> {
    let path = PATHS[package];
    let last = path.rsplit('/').next().expect("it has a part");
    let import = (f.text.lines()).find(|l| l.starts_with(&format!("import \"{path}\"")))?;
    if let Some((_, listed)) = import.split_once("{ ") {
      for item in listed.trim_end_matches(" }").split(", ") {
        let (of, new) = item.split_once(" as ").unwrap_or((item, item));
        if of == name {
          return Some(new.to_string());
        }
      }
    }
    (["", "z"].iter())
      .map(|z| format!("{last}{z}.{name}"))
      .find(|word| has_word(&f.text, word))
  };
  let (mut imports, mut names, mut fields) = (Vec::new(), Vec::new(), Vec::new());
  for (i, f) in text.files.iter().enumerate() {
    for (at, line) in f.text.lines().enumerate() {
      if line.starts_with("import ") && is_needed(text, f, line) {
        imports.push((i, at, String::new()));
      }
      let Some((word, rest)) = (line.strip_prefix("pub ")).and_then(|l| l.split_once(' ')) else {
        continue;
      };
      let name = &rest[..rest.find(|c| !is_word(c)).unwrap_or(rest.len())];
      let uses: Vec<(&File, String)> = (text.files.iter())
        .filter(|other| other.package != f.package)
        .filter_map(|other| Some((other, written(other, f.package, name)?)))
        .collect();
      if uses.is_empty() {
        continue;
      }
      names.push((i, at, line["pub ".len()..].to_string()));
      let built = |(f, name): &(&File, String)| {
        ["f0", "id"]
          .iter()
          .any(|field| f.text.contains(&format!("{name} {{ {field}: ")))
      };
      if word == "struct" && uses.iter().any(built) {
        fields.push((i, at, line.replacen("{ pub ", "{ ", 1)));
      }
    }
  }
  [
    ("an import is missing", imports),
    ("a name is not `pub`", names),
    ("a field is not `pub`", fields),
  ]
  .into_iter()
  .filter(|(_, places)| !places.is_empty())
  .map(|(rule, places)| {
    let (file, line, new) = rng.pick(&places).clone();
    (rule, without(file, line, new))
  })
  .collect()
}
