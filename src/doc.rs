//! `pithy doc`: what a package offers, taken from its source. Declarations
//! are printed as written, without function bodies, together with the
//! comments in front of them.

use std::path::Path;

use crate::ast::{FuncDecl, Item, StructDecl};
use crate::diag::{Diag, SourceMap, Span};
use crate::{PRELUDE, STD, lexer, parser};

const LANGUAGE: &str = include_str!("../docs/language.md");
const QUICK: &str = include_str!("../docs/quick.md");
const TOUR: &str = include_str!("../examples/tour/main.pithy");

/// The documentation of one package.
struct Docs {
  /// The package's path, or what stands for it when it has none.
  path: String,
  /// The comment at the top of each file, which is about the package.
  headers: Vec<String>,
  entries: Vec<Entry>,
}

/// One declaration that other packages can use.
struct Entry {
  name: String,
  text: String,
  /// The comment right above it.
  comment: Option<String>,
  /// The comments further above it, each with an empty line after it.
  detached: Vec<String>,
  /// Nothing, not even an empty line, is between it and the entry before
  /// it, so a comment above that one is about both.
  joined: bool,
}

/// What `pithy doc` prints for `target`: `quick`, `language`, a package of the
/// standard library, a declaration in one, or the file or directory of a
/// package. With none, the list of what there is.
pub fn doc(target: Option<&str>) -> Result<String, String> {
  let Some(target) = target else {
    return Ok(index());
  };
  if target == "quick" {
    return Ok(quick());
  }
  if target == "language" {
    return Ok(format!(
      "{LANGUAGE}\n## A tour\n\n```\n{}```\n",
      TOUR.trim_start()
    ));
  }
  if let Some(docs) = std_package(target) {
    // `Vec` is also the type the prelude declares, whose fields come first.
    let decl = std_package("prelude")
      .filter(|_| target != docs.path)
      .and_then(|prelude| prelude.lookup(target));
    return Ok(match decl {
      Some(decl) => format!(
        "{decl}
{}",
        docs.render()
      ),
      None => docs.render(),
    });
  }
  if Path::new(target).exists() {
    return Ok(user_package(Path::new(target))?.render());
  }
  let (packages, name) = match target.split_once('.') {
    Some((pkg, name)) => match std_package(pkg) {
      Some(docs) => (vec![docs], name),
      None => (Vec::new(), target),
    },
    None => (std_packages(), target),
  };
  let found: Vec<String> = packages.iter().filter_map(|d| d.lookup(name)).collect();
  if found.is_empty() {
    let close = close_names(&packages, name);
    let close = match close.is_empty() {
      true => String::new(),
      false => format!("; close names: {}", close.join(", ")),
    };
    if let ([docs], Some((_, name))) = (packages.as_slice(), target.split_once('.')) {
      return Err(format!(
        "`{0}` has no `{name}`{close}; `pithy doc {0}` lists what it has",
        docs.path
      ));
    }
    return Err(format!(
      "nothing to describe for `{target}`: it is not a file, a directory, or a name in the standard library{close}\n\
       `pithy doc` lists the packages, and `pithy doc language` covers what is built into the compiler"
    ));
  }
  Ok(found.join("\n"))
}

/// The quick reference, ending with the packages of the standard library
/// and the names in each, taken from their source so that the list cannot
/// fall behind.
fn quick() -> String {
  let mut out = QUICK.to_string();
  out.push_str(
    "\n## The standard library\n\n\
     `pithy doc <package>` describes each function of a package, and `pithy doc <name>` every declaration whose name starts with `<name>`, in all of them. A method call on a `Vec`, `String` or `Map` needs no import; the other packages are imported by name, as `import \"os\"`.\n\n",
  );
  for docs in std_packages() {
    let mut names: Vec<&str> = Vec::new();
    for entry in &docs.entries {
      if !names.contains(&entry.name.as_str()) {
        names.push(&entry.name);
      }
    }
    let names: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    out.push_str(&format!(
      "- **{}**: {} {}\n",
      docs.path,
      docs.summary(),
      names.join(", ")
    ));
  }
  out
}

/// The names in `packages` that look like `name`, for when none starts
/// with it: the same apart from case and `_`, one inside the other, or a
/// letter or two apart. Each is written with its package.
fn close_names(packages: &[Docs], name: &str) -> Vec<String> {
  let plain = |s: &str| s.replace('_', "").to_lowercase();
  let want = plain(name);
  let mut found: Vec<String> = Vec::new();
  for docs in packages {
    for entry in &docs.entries {
      let have = plain(&entry.name);
      let inside =
        (have.len() >= 3 && want.contains(&have)) || (want.len() >= 3 && have.contains(&want));
      if have == want || inside || (want.len() >= 4 && edit_distance(&have, &want) <= 2) {
        let shown = format!("`{}.{}`", docs.path, entry.name);
        if !found.contains(&shown) {
          found.push(shown);
        }
      }
    }
  }
  found.truncate(8);
  found
}

/// The number of letters to add, remove or change to turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
  let b: Vec<char> = b.chars().collect();
  let mut row: Vec<usize> = (0..=b.len()).collect();
  for (i, ca) in a.chars().enumerate() {
    let mut diag = row[0];
    row[0] = i + 1;
    for j in 0..b.len() {
      let up = row[j + 1];
      row[j + 1] = (up + 1).min(row[j] + 1).min(diag + usize::from(ca != b[j]));
      diag = up;
    }
  }
  row[b.len()]
}

fn index() -> String {
  let mut out = String::from("usage: pithy doc <what>\n\n");
  let mut row = |what: &str, about: &str| out.push_str(&format!("  {what:<18} {about}\n"));
  row(
    "quick",
    "A short reference: the language on one page, and where it differs from others. Start here.",
  );
  row(
    "language",
    "The guide to the language, with what is built into the compiler, and a tour.",
  );
  for docs in std_packages() {
    row(&docs.path, &docs.summary());
  }
  row(
    "<package>.<name>",
    "The declarations whose names start with this in one of these, as in `string.split`.",
  );
  row(
    "<name>",
    "The same in any of these, with close names when none matches.",
  );
  row(
    "<dir | file>",
    "The `pub` declarations of a package of your own, as in `./geom`.",
  );
  out
}

/// The prelude and the packages of the standard library.
fn std_packages() -> Vec<Docs> {
  let names = STD.iter().map(|p| p.path);
  std::iter::once("prelude")
    .chain(names)
    .filter_map(std_package)
    .collect()
}

/// A package of the standard library, or the prelude. Upper case is allowed,
/// so that `Vec` gives `vec`.
fn std_package(name: &str) -> Option<Docs> {
  let (path, text) = if name.eq_ignore_ascii_case("prelude") {
    ("prelude", PRELUDE)
  } else {
    let found = STD.iter().find(|p| p.path.eq_ignore_ascii_case(name))?;
    (found.path, found.pithy)
  };
  let mut docs = Docs::new(path.to_string());
  docs
    .add_file(text, path == "prelude", true)
    .expect("the standard library parses");
  Some(docs)
}

fn user_package(input: &Path) -> Result<Docs, String> {
  let package = crate::load_one(input)?;
  let path = match package.path.is_empty() {
    true => input.to_string_lossy().into_owned(),
    false => package.path,
  };
  let mut docs = Docs::new(path);
  for file in &package.files {
    docs
      .add_file(&file.text, false, false)
      .map_err(|diags| render_diags(&file.name, &file.text, diags))?;
  }
  if docs.entries.is_empty() {
    return Err(format!("`{}` has no `pub` declarations", docs.path));
  }
  Ok(docs)
}

fn render_diags(name: &str, text: &str, diags: Vec<Diag>) -> String {
  let mut sm = SourceMap::new();
  let base = sm.add(name, text);
  diags
    .into_iter()
    .map(|mut d| {
      d.span.start += base;
      d.span.end += base;
      sm.render(&d)
    })
    .collect()
}

impl Docs {
  fn new(path: String) -> Docs {
    Docs {
      path,
      headers: Vec::new(),
      entries: Vec::new(),
    }
  }

  /// Adds the declarations of a file. In the prelude, where nothing is
  /// marked `pub`, that is all of them.
  fn add_file(&mut self, text: &str, is_prelude: bool, is_std: bool) -> Result<(), Vec<Diag>> {
    let tokens = lexer::lex(text).map_err(|d| vec![d])?;
    let (module, diags) = match is_std {
      true => parser::parse_prelude(tokens),
      false => parser::parse(tokens),
    };
    if !diags.is_empty() {
      return Err(diags);
    }
    let mut pos = 0;
    // Whether the item before is an entry, and whether a comment after it,
    // on its last line, is about what is shown of it.
    let mut after_entry = false;
    let mut keeps_trailing = false;
    for (i, (item, span)) in module.items.iter().zip(&module.spans).enumerate() {
      let mut gap = Gap::read(&text[pos..span.start as usize], i == 0);
      if keeps_trailing && let Some(comment) = &gap.trailing {
        self.append_trailing(comment);
      }
      let is_import = matches!(item, Item::Import(_));
      if i == 0 {
        if is_import {
          gap.detached.extend(gap.attached.take());
        }
        if !gap.detached.is_empty() {
          self.headers.push(gap.detached.remove(0));
        }
      }
      pos = span.end as usize;
      let public = match item {
        Item::Import(_) => false,
        _ => is_prelude || is_pub(item),
      };
      if public {
        self.entries.push(Entry {
          name: name_of(item).to_string(),
          text: declaration(text, item, *span, is_prelude),
          comment: gap.attached,
          detached: gap.detached,
          joined: after_entry && gap.adjacent,
        });
      }
      after_entry = public;
      keeps_trailing = public && !matches!(item, Item::Func(FuncDecl { body: Some(_), .. }));
    }
    let end = Gap::read(&text[pos..], module.items.is_empty());
    if keeps_trailing && let Some(comment) = &end.trailing {
      self.append_trailing(comment);
    }
    Ok(())
  }

  fn append_trailing(&mut self, comment: &str) {
    let entry = self.entries.last_mut().expect("there is an entry before");
    entry.text.push_str(&format!(" {comment}"));
  }

  fn title(&self) -> String {
    match self.path.as_str() {
      "prelude" => "// prelude, without function bodies\n".to_string(),
      path => format!("// package {path}, without function bodies\n"),
    }
  }

  /// The first sentence of the package's comment.
  fn summary(&self) -> String {
    let Some(header) = self.headers.first() else {
      return String::new();
    };
    let words: Vec<&str> = header
      .lines()
      .map(|l| l.trim_start_matches('/').trim())
      .collect();
    let text = words.join(" ");
    match text.split_once(". ") {
      Some((first, _)) => format!("{first}."),
      None => text,
    }
  }

  fn render(&self) -> String {
    let mut out = self.title();
    for header in &self.headers {
      out.push_str(&format!("\n{header}\n"));
    }
    for entry in &self.entries {
      for comment in &entry.detached {
        out.push_str(&format!("\n{comment}\n"));
      }
      if !entry.joined {
        out.push('\n');
      }
      if let Some(comment) = &entry.comment {
        out.push_str(&format!("{comment}\n"));
      }
      out.push_str(&format!("{}\n", entry.text));
    }
    out
  }

  /// The declarations whose names start with `name`, each with the
  /// comment about it, so that `trim` also finds `trim_start`.
  fn lookup(&self, name: &str) -> Option<String> {
    let mut out = self.title();
    let mut last_group = None;
    for (i, entry) in self.entries.iter().enumerate() {
      if !entry.name.starts_with(name) {
        continue;
      }
      // The comment above a run of joined entries is about all of them.
      let mut group = i;
      while self.entries[group].joined && self.entries[group].comment.is_none() {
        group -= 1;
      }
      if last_group != Some(group) {
        out.push('\n');
        let head = &self.entries[group];
        let detached = head.detached.last().filter(|c| !c.starts_with("// ----"));
        if let Some(comment) = head.comment.as_ref().or(detached) {
          out.push_str(&format!("{comment}\n"));
        }
        last_group = Some(group);
      }
      out.push_str(&format!("{}\n", entry.text));
    }
    last_group.map(|_| out)
  }
}

/// The comments between two declarations, or two fields.
struct Gap {
  /// On the last line of what is before.
  trailing: Option<String>,
  detached: Vec<String>,
  /// Ends on the line above what is after.
  attached: Option<String>,
  /// What is after starts on the next line.
  adjacent: bool,
}

impl Gap {
  /// `at_start` says nothing is before it, so its first line is a whole one.
  fn read(text: &str, at_start: bool) -> Gap {
    let mut lines: Vec<&str> = text.split('\n').map(str::trim).collect();
    // What is after the last newline is the indentation of what follows.
    let at_end = lines.pop().unwrap_or("");
    let trailing = match at_start {
      true => None,
      false if lines.is_empty() => comment_in(at_end),
      false => comment_in(lines.remove(0)),
    };
    let adjacent = lines.is_empty();
    let mut blocks: Vec<String> = Vec::new();
    let mut open = false;
    for line in lines {
      // A line that is not a comment is empty, or a `link`.
      let is_comment = line.starts_with("//");
      match blocks.last_mut().filter(|_| open && is_comment) {
        Some(block) => block.push_str(&format!("\n{line}")),
        None if is_comment => blocks.push(line.to_string()),
        None => {}
      }
      open = is_comment;
    }
    let attached = match open {
      true => blocks.pop(),
      false => None,
    };
    Gap {
      trailing,
      detached: blocks,
      attached,
      adjacent,
    }
  }
}

fn comment_in(line: &str) -> Option<String> {
  line.find("//").map(|at| line[at..].to_string())
}

fn is_pub(item: &Item) -> bool {
  match item {
    Item::Struct(d) => d.is_pub,
    Item::Enum(d) => d.is_pub,
    Item::Func(d) => d.is_pub || crate::ast::implicit_fn(&d.name.name, d.params.len()).is_some(),
    Item::Trait(d) => d.is_pub,
    Item::Global(d) => d.is_pub,
    Item::Const(d) => d.is_pub,
    Item::ExternType(_, is_pub) => *is_pub,
    Item::Import(_) => false,
  }
}

fn name_of(item: &Item) -> &str {
  match item {
    Item::Struct(d) => &d.name.name,
    Item::Enum(d) => &d.name.name,
    Item::Func(d) => &d.name.name,
    Item::Trait(d) => &d.name.name,
    Item::Global(d) => &d.name.name,
    Item::Const(d) => &d.name.name,
    Item::ExternType(name, _) => &name.name,
    Item::Import(_) => "",
  }
}

/// The source of a declaration, without what other packages cannot see: a
/// function's body and C symbol, and a struct's private fields.
fn declaration(text: &str, item: &Item, span: Span, is_prelude: bool) -> String {
  let whole = &text[span.start as usize..span.end as usize];
  match item {
    Item::Func(f) => {
      let end = f.body.as_ref().map_or(span.end, |b| b.span.start);
      // How a trap in it reports its line is not for callers either.
      let decl =
        text[span.start as usize..end as usize]
          .trim_end()
          .replacen("@caller_line ", "", 1);
      // The C symbol of an `extern fn` is not for other packages. A
      // `@builtin` stays, since it says the compiler supplies the function.
      match decl.strip_prefix("@name(").and_then(|d| d.split_once(')')) {
        Some((_, rest)) => rest.trim_start().to_string(),
        None => decl,
      }
    }
    Item::Struct(s) if !is_prelude && s.field_pubs.contains(&false) => public_fields(text, s, span),
    _ => whole.to_string(),
  }
}

/// A struct that has private fields, without them.
fn public_fields(text: &str, s: &StructDecl, span: Span) -> String {
  let first = s.field_spans[0].start as usize;
  let after_name = s.name.span.end as usize;
  let open = text[after_name..first]
    .find('{')
    .expect("a struct has a `{`")
    + after_name;
  let mut out = format!("{}\n", &text[span.start as usize..=open]);
  let mut pos = open + 1;
  let mut shown = false;
  for (i, (field, is_pub)) in s.field_spans.iter().zip(&s.field_pubs).enumerate() {
    let gap = Gap::read(&text[pos..field.start as usize], i == 0);
    if let Some(comment) = gap.trailing.filter(|_| shown) {
      out.truncate(out.trim_end().len());
      out.push_str(&format!(" {comment}\n"));
    }
    pos = field.end as usize;
    shown = *is_pub;
    if !is_pub {
      continue;
    }
    if let Some(comment) = gap.attached {
      for line in comment.lines() {
        out.push_str(&format!("    {line}\n"));
      }
    }
    let field = &text[field.start as usize..field.end as usize];
    out.push_str(&format!("    {field}\n"));
  }
  let end = Gap::read(&text[pos..span.end as usize - 1], false);
  if let Some(comment) = end.trailing.filter(|_| shown) {
    out.truncate(out.trim_end().len());
    out.push_str(&format!(" {comment}\n"));
  }
  out.push_str("    // and private fields\n}");
  out
}
