//! `pithy dead`: the declarations of a project that none of its programs use.
//!
//! A project can hold several programs, so all its packages are checked
//! together, and a declaration is live when any `main` reaches it. In a
//! project with no `main`, a library, whatever is `pub` is live too.
//!
//! One declaration reaches those it names, as the checker resolves the
//! names, whether or not the code that names them can run. So everything
//! reported can be deleted at once, along with the imports that list it,
//! and what is left still compiles. Two kinds of use are not written as a
//! name, and are guessed at from the declarations, in favour of keeping:
//!
//! - A function the compiler calls, such as `eq` or `drop`, and one that a
//!   type may need to meet a live trait, are live when the types in their
//!   signatures are.
//! - Files for another operating system are not checked here, so every name
//!   in them is taken for a use of whatever has that name.

use std::collections::HashSet;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::ast::{FuncDecl, Ident, Item, implicit_fn};
use crate::diag::{LINE_BITS, SourceMap, Span};
use crate::sema::{NameKind, NameUse};
use crate::target::Target;
use crate::{Failure, Options, Package, TEST_SUFFIX, Tests, lexer, mono};

/// The packages that can use each other's declarations: those of a module,
/// or one alone outside any.
pub struct Project {
  pub packages: Vec<Package>,
  /// The names in the files for other operating systems.
  other_os: HashSet<String>,
  /// The files to report on, as diagnostics name them.
  wanted: HashSet<String>,
}

pub struct Report {
  /// What neither a program nor a test uses.
  pub unused: Vec<Decl>,
  /// What tests use and no program does. Test files are left out.
  pub tests_only: Vec<Decl>,
}

/// A declaration, as a report shows it.
pub struct Decl {
  pub file: String,
  pub line: u32,
  /// The words it is declared with, such as `fn` or `extern type`.
  pub kind: &'static str,
  pub name: String,
  /// It is an `extern fn`, or a type or `const` in a file with one: part of
  /// a binding to a C library, which covers more of the library than a
  /// program needs.
  pub in_binding: bool,
  /// The part of the file it covers, attributes included.
  pub source: Range<usize>,
}

/// The projects with packages in `input`, a file or a directory, each read
/// whole, since a use can be anywhere in it.
pub fn projects(input: &Path) -> Result<Vec<Project>, String> {
  let pithy_file =
    |p: &Path| p.extension().is_some_and(|e| e == "pithy") && crate::for_target(p, Target::HOST);
  let packages_in = |dir: &Path| {
    let mut dirs = Vec::new();
    crate::package_dirs(dir, &pithy_file, &mut dirs).map(|()| dirs)
  };
  let inputs = match input.is_dir() {
    true => packages_in(input)?,
    false => vec![input.to_path_buf()],
  };
  if inputs.is_empty() {
    return Err(format!(
      "there are no .pithy files in {} or below it",
      crate::shown(input)
    ));
  }
  let mut projects: Vec<(Option<PathBuf>, Project)> = Vec::new();
  for input in &inputs {
    let module = crate::find_module(&crate::dir_of(input))?;
    let root = module.as_ref().map(|(root, _)| root.clone());
    let wanted: Vec<String> = (crate::read_dir_or_file(input, true, Target::HOST)?.into_iter())
      .map(|f| f.name)
      .collect();
    if root.is_some()
      && let Some((_, project)) = projects.iter_mut().find(|(r, _)| *r == root)
    {
      project.wanted.extend(wanted);
      continue;
    }
    let mut dirs = vec![input.clone()];
    if let Some(root) = &root {
      dirs = packages_in(root)?;
      // A module inside this one is another project.
      let inside = |dir: &PathBuf| match crate::find_module(dir) {
        Ok(found) => found.is_some_and(|(r, _)| r == *root),
        // Reading it as part of this one would hide what is wrong.
        Err(_) => false,
      };
      dirs.retain(inside);
    }
    let mut project = Project {
      packages: Vec::new(),
      other_os: HashSet::new(),
      wanted: wanted.into_iter().collect(),
    };
    for dir in &dirs {
      let path = crate::import_path(&module, dir);
      project
        .packages
        .push(Package::read(path, dir, true, Target::HOST)?);
      if dir.is_dir() {
        project.other_os.extend(other_os_names(dir)?);
      }
    }
    projects.push((root, project));
  }
  Ok(projects.into_iter().map(|(_, p)| p).collect())
}

/// Every name in the files of a package that are for another system. One
/// that does not lex has none.
fn other_os_names(dir: &Path) -> Result<Vec<String>, String> {
  let cannot = |e| format!("cannot read {}: {e}", dir.display());
  let mut names = Vec::new();
  for entry in fs::read_dir(dir).map_err(cannot)? {
    let path = entry.map_err(cannot)?.path();
    if path.extension().is_none_or(|e| e != "pithy") || crate::for_target(&path, Target::HOST) {
      continue;
    }
    let text = fs::read_to_string(&path).map_err(cannot)?;
    let tokens = lexer::lex(&text).unwrap_or_default();
    names.extend(tokens.into_iter().filter_map(|t| match t.tok {
      lexer::Tok::Ident(name) => Some(name),
      _ => None,
    }));
  }
  Ok(names)
}

/// Finds what is unused in a project, which must have no errors.
pub fn find(project: &Project) -> Result<Report, Failure> {
  let options = Options {
    // No package needs a `main`.
    tests: Tests::All,
    debug: false,
    copies: false,
  };
  let parsed = crate::parse(&project.packages, options);
  let (result, uses) = parsed.check(true, mono::Keep::Declared);
  if let Err(diags) = result {
    return Err(Failure::new(&parsed.sm, &diags));
  }
  let (items, spans, sm) = (&parsed.module.items, &parsed.module.spans, &parsed.sm);

  let own: Vec<bool> = (spans.iter())
    .map(|s| !sm.locate(s.start).0.starts_with('<'))
    .collect();
  let graph = Graph::new(items, spans, &uses, &own);
  let in_test: Vec<bool> = (spans.iter())
    .map(|s| sm.locate(s.start).0.ends_with(TEST_SUFFIX))
    .collect();
  let is_main =
    |i: usize| own[i] && !in_test[i] && matches!(&items[i], Item::Func(f) if f.name.name == "main");
  let library = !(0..items.len()).any(is_main);
  let root = |i: usize| {
    let public = library && own[i] && !in_test[i] && items[i].is_pub();
    let named = |n: &Ident| project.other_os.contains(&n.name);
    is_main(i) || public || items[i].name().is_some_and(named)
  };
  let by_programs = graph.live((0..items.len()).filter(|&i| root(i)).collect());
  let is_test = |i: usize| matches!(&items[i], Item::Func(f) if f.test.is_some());
  let by_any = graph.live(
    (0..items.len())
      .filter(|&i| by_programs[i] || is_test(i))
      .collect(),
  );

  let binding_files: HashSet<&str> = (items.iter().zip(spans))
    .filter(|(item, _)| matches!(item, Item::Func(f) if f.extern_sym.is_some()))
    .map(|(_, s)| sm.locate(s.start).0)
    .collect();
  let mut report = Report {
    unused: Vec::new(),
    tests_only: Vec::new(),
  };
  for i in (0..items.len()).filter(|&i| own[i]) {
    let Some(mut decl) = decl(&items[i], spans[i], sm) else {
      continue;
    };
    if !project.wanted.contains(&decl.file) {
      continue;
    }
    decl.in_binding = matches!(decl.kind, "extern fn" | "extern type" | "struct" | "const")
      && binding_files.contains(decl.file.as_str());
    if !by_any[i] {
      report.unused.push(decl);
    } else if !by_programs[i] && !in_test[i] {
      report.tests_only.push(decl);
    }
  }
  Ok(report)
}

/// A line for each declaration. With `count_bindings`, those of a binding
/// to a C library get one line for each file.
pub fn lines(decls: &[Decl], count_bindings: bool) -> Vec<String> {
  let mut counted = HashSet::new();
  let mut out = Vec::new();
  for d in decls {
    if !(count_bindings && d.in_binding) {
      out.push(format!("{}:{}: {} {}", d.file, d.line, d.kind, d.name));
    } else if counted.insert(&d.file) {
      let count = (decls.iter())
        .filter(|o| o.in_binding && o.file == d.file)
        .count();
      out.push(format!(
        "{}: {count} C bindings, listed by `pithy dead {}`",
        d.file, d.file
      ));
    }
  }
  out
}

/// The words an item is declared with.
fn kind(item: &Item) -> &'static str {
  match item {
    Item::Struct(_) => "struct",
    Item::Enum(_) => "enum",
    Item::Func(d) if d.extern_sym.is_some() => "extern fn",
    Item::Func(_) => "fn",
    Item::Trait(_) => "trait",
    Item::Global(_) => "var",
    Item::Const(_) => "const",
    Item::ExternType(..) => "extern type",
    Item::Import(_) => "import",
  }
}

/// How a report shows an item: not at all, for an import.
fn decl(item: &Item, span: Span, sm: &SourceMap) -> Option<Decl> {
  let name = item.name()?;
  let (file, _, start) = sm.locate(span.start);
  let len = (span.end - span.start) as usize;
  Some(Decl {
    file: file.to_string(),
    line: sm.loc(name.span.start) & ((1 << LINE_BITS) - 1),
    kind: kind(item),
    name: name.name.clone(),
    in_binding: false,
    source: start as usize..start as usize + len,
  })
}

/// Which items use which, by their index.
struct Graph<'a> {
  items: &'a [Item],
  /// The items each one names.
  names: Vec<HashSet<usize>>,
  /// The functions that can be called without being named, each with the
  /// project's types that its signature names.
  unnamed: Vec<(usize, &'a FuncDecl, HashSet<usize>)>,
}

impl<'a> Graph<'a> {
  /// `own` is whether each item is the project's, not the library's.
  fn new(items: &'a [Item], spans: &[Span], uses: &[NameUse], own: &[bool]) -> Graph<'a> {
    // The items are in the order of their spans.
    let item_at = |offset: u32| {
      let i = spans
        .partition_point(|s| s.start <= offset)
        .checked_sub(1)?;
      (offset < spans[i].end).then_some(i)
    };
    let mut names = vec![HashSet::new(); items.len()];
    let mut signature = vec![HashSet::new(); items.len()];
    for u in uses {
      let (Some(from), Some(to)) = (item_at(u.span.start), item_at(u.def.start)) else {
        continue;
      };
      if from == to {
        continue;
      }
      names[from].insert(to);
      if let Item::Func(f) = &items[from]
        && u.kind == NameKind::Type
        && own[to]
        && f.body.as_ref().is_none_or(|b| u.span.start < b.span.start)
      {
        signature[from].insert(to);
      }
    }
    let unnamed = (items.iter().zip(signature).enumerate())
      .filter_map(|(i, (item, types))| match item {
        Item::Func(f) if f.test.is_none() && !types.is_empty() => Some((i, f, types)),
        _ => None,
      })
      .collect();
    Graph {
      items,
      names,
      unnamed,
    }
  }

  /// Whether each item is one of `roots` or used by one, directly or not.
  fn live(&self, roots: Vec<usize>) -> Vec<bool> {
    let mut live = vec![false; self.items.len()];
    let mut work = roots;
    loop {
      while let Some(i) = work.pop() {
        if !live[i] {
          live[i] = true;
          work.extend(&self.names[i]);
        }
      }
      let required: HashSet<&str> = (self.items.iter().zip(&live))
        .filter_map(|(item, live)| match item {
          Item::Trait(t) if *live => Some(t),
          _ => None,
        })
        .flat_map(|t| t.funcs.iter().map(|f| f.name.name.as_str()))
        .collect();
      for (i, f, types) in &self.unnamed {
        let name = f.name.name.as_str();
        if !live[*i]
          && (implicit_fn(name, f.params.len()).is_some() || required.contains(name))
          && types.iter().all(|t| live[*t])
        {
          work.push(*i);
        }
      }
      if work.is_empty() {
        return live;
      }
    }
  }
}
