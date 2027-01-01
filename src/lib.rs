//! The Pithy compiler: source text in, C source out.

pub mod abi;
pub mod ast;
pub mod bounds;
pub mod cc;
mod cdecls;
pub mod cgen;
pub mod closures;
pub mod concat;
pub mod copies;
pub mod dead;
pub mod diag;
pub mod doc;
pub mod fmt;
pub mod headers;
pub mod install;
pub mod ir;
pub mod lexer;
pub mod link;
pub mod loc;
pub mod log;
pub mod loops;
pub mod mono;
pub mod own;
pub mod parser;
pub mod sema;
pub mod threads;
pub mod turns;
pub mod types;
pub mod unique;
pub mod views;

pub use cgen::CProgram;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Source that is compiled in front of every program.
const PRELUDE: &str = include_str!("std/prelude.pithy");

/// A package of the standard library, which is embedded in the compiler and
/// compiled with every program. A program sees its names only through an
/// import, and only the functions a program reaches are emitted.
struct StdPackage {
  path: &'static str,
  pithy: &'static str,
  /// The package's C side, included in the generated code when a program
  /// reaches an `extern fn` whose symbol starts `pithy_<path>_`.
  c: Option<&'static str>,
}

const STD: &[StdPackage] = &[
  StdPackage {
    path: "c",
    pithy: include_str!("std/c/c.pithy"),
    c: None,
  },
  StdPackage {
    path: "map",
    pithy: include_str!("std/map/map.pithy"),
    c: None,
  },
  StdPackage {
    path: "math",
    pithy: include_str!("std/math/math.pithy"),
    c: Some(include_str!("std/math/math.c")),
  },
  StdPackage {
    path: "os",
    pithy: include_str!("std/os/os.pithy"),
    c: Some(include_str!("std/os/os.c")),
  },
  StdPackage {
    path: "string",
    pithy: include_str!("std/string/string.pithy"),
    c: Some(concat!(
      include_str!("std/string/case.c"),
      include_str!("std/string/string.c")
    )),
  },
  StdPackage {
    path: "thread",
    pithy: include_str!("std/thread/thread.pithy"),
    c: Some(include_str!("std/thread/thread.c")),
  },
  StdPackage {
    path: "time",
    pithy: include_str!("std/time/time.pithy"),
    c: Some(include_str!("std/time/time.c")),
  },
  StdPackage {
    path: "vec",
    pithy: include_str!("std/vec/vec.pithy"),
    c: None,
  },
];

/// Whether an import path names a package of the standard library.
fn is_std(path: &str) -> bool {
  STD.iter().any(|p| p.path == path)
}

/// One source file of a program.
pub struct Source {
  /// The file's path, as diagnostics and traps show it.
  pub name: String,
  pub text: String,
}

/// One package: the source files of one directory.
pub struct Package {
  /// The path other packages import it by, such as `game/geom`. Empty for
  /// a main package that no path names, such as a single file.
  pub path: String,
  pub files: Vec<Source>,
  /// The `.c` files of the directory, which are compiled and linked with
  /// any program that has the package.
  pub c_files: Vec<PathBuf>,
  /// The C libraries its files name with `link "name"`, which are linked
  /// with any program that has the package.
  pub links: Vec<link::Library>,
}

impl Package {
  /// Reads the package in `dir`, with its test files when `tests` is set.
  fn read(path: String, dir: &Path, tests: bool) -> Result<Package, String> {
    let files = read_dir_or_file(dir, tests)?;
    // A path in a `link` line is relative to the package's directory.
    let pkg_dir = dir_of(dir);
    let links = (files.iter())
      .flat_map(|f| header_of(f).1)
      .map(|l| link::Library {
        dir: pkg_dir.clone(),
        ..l
      })
      .collect();
    Ok(Package {
      path,
      files,
      c_files: c_files_of(dir, tests)?,
      links,
    })
  }
}

/// Which `@test` functions a program runs instead of `main`, for `pithy
/// test`. They are those of `packages[0]`, which `load_tests` read with its
/// test files.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Tests {
  /// None: the program runs its `main`.
  #[default]
  No,
  All,
  /// Those in one file, by its index in the package's `files`.
  File(usize),
}

/// How to compile a program.
#[derive(Clone, Copy, Default)]
pub struct Options {
  pub tests: Tests,
  /// The C names, with `#line`, the Pithy line each of its lines comes
  /// from, so that a debugger shows the Pithy source.
  pub debug: bool,
  /// For `--copies`: the program counts the shared buffers it copies, and
  /// where, for `copies::Counts` to read.
  pub copies: bool,
}

/// Why a program did not compile.
#[derive(Debug)]
pub struct Failure {
  /// Each diagnostic, rendered for a person to read.
  pub messages: Vec<String>,
  /// The same diagnostics, for the diagnostics log.
  pub records: Vec<diag::Record>,
}

impl Failure {
  fn new(sm: &diag::SourceMap, diags: &[diag::Diag]) -> Failure {
    Failure {
      messages: diags.iter().map(|d| sm.render(d)).collect(),
      records: diags.iter().map(|d| sm.record(d)).collect(),
    }
  }

  /// Leaves out the diagnostics that `keep` is false for.
  pub fn retain(&mut self, keep: impl Fn(&diag::Record) -> bool) {
    let kept: Vec<bool> = self.records.iter().map(keep).collect();
    let mut kept_messages = kept.iter();
    self.messages.retain(|_| *kept_messages.next().unwrap());
    let mut kept_records = kept.iter();
    self.records.retain(|_| *kept_records.next().unwrap());
  }

  /// All the diagnostics, rendered.
  pub fn text(&self) -> String {
    self.messages.concat()
  }
}

impl std::fmt::Display for Failure {
  fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
    f.write_str(&self.text())
  }
}

impl From<Failure> for String {
  fn from(failure: Failure) -> String {
    failure.text()
  }
}

/// Whether a file is a test file, which only `pithy test` compiles.
pub fn is_test_file(path: &Path) -> bool {
  path
    .file_name()
    .and_then(|n| n.to_str())
    .is_some_and(|n| n.ends_with(TEST_SUFFIX))
}

/// Whether a file of a package, Pithy or C, is only for its tests.
fn is_for_tests(path: &Path) -> bool {
  path
    .file_stem()
    .and_then(|n| n.to_str())
    .is_some_and(|n| n.ends_with("_test"))
}

/// The compiler's git commit, with `-dirty-<hash of the diff>` when it was
/// built from uncommitted changes to `src`. Set by `build.rs`. `pithy
/// --version` prints it, the diagnostics log records it, and `pithy-lsp`,
/// which has a copy of the compiler of its own, compares it with the
/// `pithy` on `PATH`.
pub const VERSION: &str = env!("PITHY_GIT_REV");

/// The end of the name of a test file.
pub const TEST_SUFFIX: &str = "_test.pithy";

/// The operating systems a file can be for, by the end of its name, as in
/// `window_macos.pithy` or `glue_linux.c`, and the one the compiler runs on.
pub const OSES: [&str; 3] = ["linux", "macos", "windows"];
pub const OS: &str = if cfg!(target_os = "macos") {
  "macos"
} else if cfg!(target_os = "windows") {
  "windows"
} else {
  "linux"
};

/// Whether a file of a package's directory is part of the package here: a
/// name that ends in `_` and an operating system, before the extension
/// and any `_test`, is for that system only.
pub fn for_this_os(path: &Path) -> bool {
  let Some(stem) = path.file_stem().and_then(|n| n.to_str()) else {
    return true;
  };
  let stem = stem.strip_suffix("_test").unwrap_or(stem);
  match OSES.iter().find(|os| stem.ends_with(&format!("_{os}"))) {
    Some(os) => *os == OS,
    None => true,
  }
}

/// Compiles a program to C. `packages[0]` is the main package, whose `main`
/// starts the program, and the others are the packages it imports, directly
/// or not. The files of a package see each other's declarations. `program`
/// names the program in a trap that has no line. On failure, returns the
/// rendered diagnostics.
pub fn compile(program: &str, packages: &[Package], options: Options) -> Result<CProgram, Failure> {
  let (mut program_ir, sm) = analyse(packages, options, mono::Keep::Reached)?;
  closures::keep_in_frame(&mut program_ir);
  concat::join(&mut program_ir);
  own::insert(&mut program_ir);
  unique::hoist(&mut program_ir);
  abi::choose(&mut program_ir);
  bounds::version(&mut program_ir);
  headers::read_once(&mut program_ir);
  let names: Vec<&str> = sm.names().collect();
  let std_c: Vec<(String, &str)> = STD
    .iter()
    .filter_map(|p| Some((format!("pithy_{}_", p.path), p.c?)))
    .collect();
  let fn_locs: Vec<u32> = program_ir
    .funcs
    .iter()
    .map(|f| sm.loc(f.span.start))
    .collect();
  // A debugger finds a file by the path `#line` gives, from wherever it is.
  let line_files: Option<Vec<String>> = options.debug.then(|| {
    names
      .iter()
      .map(|name| match fs::canonicalize(name) {
        Ok(path) if !name.starts_with('<') => path.to_string_lossy().into_owned(),
        _ => name.to_string(),
      })
      .collect()
  });
  let sources = cgen::Sources {
    names: &names,
    fn_locs: &fn_locs,
    line_files: line_files.as_deref(),
    copies: options.copies,
  };
  Ok(cgen::emit(&program_ir, program, &sources, &std_c))
}

/// Checks a program as `compile` does, without making C: it finds every
/// error `compile` would, sooner, and those in functions the program never
/// calls, which `compile` leaves out.
pub fn check(packages: &[Package], options: Options) -> Result<(), Failure> {
  analyse(packages, options, mono::Keep::Declared).map(|_| ())
}

/// What a tool, such as an editor's language server, is told of a program.
pub struct Analysis {
  /// The program's files, which the spans below are offsets into.
  pub sm: diag::SourceMap,
  /// Every error `check` would report.
  pub diags: Vec<diag::Diag>,
  /// What each name refers to. Empty when a file does not parse.
  pub names: Vec<sema::NameUse>,
}

/// Checks a program as `check` does, and also finds what each name written
/// in it refers to, for tools.
pub fn analyse_names(packages: &[Package], options: Options) -> Analysis {
  let parsed = parse(packages, options);
  let (result, mut names) = parsed.check(true, mono::Keep::Declared);
  // In a function written for several types, a name can refer to several
  // declarations. A tool is told of the first.
  let mut seen = HashSet::new();
  names.retain(|n| seen.insert((n.span.start, n.span.end)));
  Analysis {
    sm: parsed.sm,
    diags: result.err().unwrap_or_default(),
    names,
  }
}

/// The front of `compile`: parses and checks the program, and makes a copy
/// of each generic function for each set of types it is used with.
fn analyse(
  packages: &[Package],
  options: Options,
  keep: mono::Keep,
) -> Result<(ir::Program, diag::SourceMap), Failure> {
  let parsed = parse(packages, options);
  match parsed.check(false, keep).0 {
    Ok(program) => Ok((program, parsed.sm)),
    Err(diags) => Err(Failure::new(&parsed.sm, &diags)),
  }
}

/// A program that has been read, before it is checked.
struct Parsed {
  sm: diag::SourceMap,
  pkgs: sema::Packages,
  /// Every declaration of every file.
  module: ast::Module,
  /// What is wrong with how it is written. A program with any is not
  /// checked further.
  diags: Vec<diag::Diag>,
}

impl Parsed {
  /// Checks the program and makes the copies of its functions that `keep`
  /// asks for. With `names`, also finds what each name refers to.
  fn check(
    &self,
    names: bool,
    keep: mono::Keep,
  ) -> (Result<ir::Program, Vec<diag::Diag>>, Vec<sema::NameUse>) {
    if !self.diags.is_empty() {
      return (Err(self.diags.clone()), Vec::new());
    }
    let (result, uses) = match names {
      true => sema::check_names(&self.module, &self.sm, &self.pkgs),
      false => (sema::check(&self.module, &self.sm, &self.pkgs), Vec::new()),
    };
    let result = result.and_then(|p| {
      let p = mono::monomorphize(p, keep).map_err(|d| vec![d])?;
      threads::check(&p).map_err(|d| vec![d])?;
      Ok(p)
    });
    (result, uses)
  }
}

/// Parses the packages, the prelude and the standard library, and finds
/// what each file imports.
fn parse(packages: &[Package], options: Options) -> Parsed {
  let mut sm = diag::SourceMap::new();
  // The prelude is package 0, the given packages follow it, and the
  // standard library's come last.
  let std_base = packages.len() + 1;
  let mut pkgs = sema::Packages {
    names: vec![String::new()],
    paths: vec![String::new()],
    std_base,
    files: Vec::new(),
    test_mode: options.tests != Tests::No,
    // The prelude and the standard library's files come before it.
    test_file: match options.tests {
      Tests::File(i) => Some(1 + STD.len() + i),
      Tests::No | Tests::All => None,
    },
  };
  for path in packages
    .iter()
    .map(|p| p.path.as_str())
    .chain(STD.iter().map(|p| p.path))
  {
    let name = path.rsplit('/').next().unwrap_or("");
    pkgs
      .names
      .push(if name.is_empty() { "main" } else { name }.to_string());
    pkgs.paths.push(path.to_string());
  }
  // The standard library's declarations come first, so a program that
  // redeclares one of the prelude's gets the error on its own declaration.
  let std_names: Vec<String> = STD
    .iter()
    .map(|p| format!("<std>/{}.pithy", p.path))
    .collect();
  let all = std::iter::once(("<std>/prelude.pithy", PRELUDE, types::PRELUDE_PKG))
    .chain(
      STD
        .iter()
        .zip(&std_names)
        .enumerate()
        .map(|(i, (p, name))| (name.as_str(), p.pithy, std_base + i)),
    )
    .chain(packages.iter().enumerate().flat_map(|(i, p)| {
      p.files
        .iter()
        .map(move |f| (f.name.as_str(), f.text.as_str(), i + 1))
    }));
  let mut program_module = ast::Module::default();
  let mut diags = Vec::new();
  for (name, text, pkg) in all {
    let base = sm.add(name, text);
    let mut scope = sema::FileScope {
      pkg,
      imports: HashMap::new(),
      named: HashMap::new(),
    };
    let shift = |span: &mut diag::Span| {
      span.start += base;
      span.end += base;
    };
    let mut tokens = match lexer::lex(text) {
      Ok(tokens) => tokens,
      Err(mut d) => {
        shift(&mut d.span);
        diags.push(d);
        pkgs.files.push(scope);
        continue;
      }
    };
    for t in &mut tokens {
      shift(&mut t.span);
    }
    let is_std = pkg == types::PRELUDE_PKG || pkg >= std_base;
    let (mut module, file_diags) = if is_std {
      parser::parse_prelude(tokens)
    } else {
      parser::parse(tokens)
    };
    assert!(!is_std || file_diags.is_empty(), "{name} parses");
    diags.extend(file_diags);
    // Tests are kept apart from the code they test, which is built without them.
    if !is_std && !name.ends_with(TEST_SUFFIX) {
      for item in &module.items {
        if let ast::Item::Func(f) = item
          && let Some(at) = f.test
        {
          diags.push(diag::Diag::new(
            at,
            format!("a `@test` function goes in a file whose name ends in `{TEST_SUFFIX}`, which only `pithy test` compiles"),
          ));
        }
      }
    }
    for item in &module.items {
      let ast::Item::Import(import) = item else {
        continue;
      };
      let found = match STD.iter().position(|p| p.path == import.path) {
        Some(i) => Some(std_base + i),
        None => packages
          .iter()
          .position(|p| p.path == import.path && !p.path.is_empty())
          .map(|i| i + 1),
      };
      match found {
        Some(found) if found == pkg => diags.push(diag::Diag::new(
          import.span,
          "a package cannot import itself",
        )),
        Some(found) => {
          scope.imports.insert(import.name.name.clone(), found);
          for (orig, local) in &import.names {
            let named = sema::NamedImport {
              pkg: found,
              pkg_name: import.name.name.clone(),
              name: orig.clone(),
              local_span: local.span,
            };
            scope.named.insert(local.name.clone(), named);
          }
        }
        None => diags.push(diag::Diag::new(
          import.span,
          format!("cannot find package `{}`", import.path),
        )),
      }
    }
    pkgs.files.push(scope);
    program_module.items.append(&mut module.items);
    program_module.spans.append(&mut module.spans);
  }
  Parsed {
    sm,
    pkgs,
    module: program_module,
    diags,
  }
}

/// The file that marks the root of a project and names its module.
pub const MOD_FILE: &str = "pithy.mod";

/// Reads a program from disk: `input` is a file, or a directory whose
/// `.pithy` files are the main package. The packages it imports are found
/// from the `pithy.mod` in its directory or one above, whose `module game`
/// line makes `game/geom` the directory `geom` next to it. Packages may
/// import each other in a cycle.
pub fn load(input: &Path) -> Result<Vec<Package>, String> {
  load_with(input, false)
}

/// Reads a program as `load` does, for `pithy test`: the package `input`
/// names also gets its test files. The packages it imports do not. A test
/// file is part of its directory's package, so naming one reads that.
pub fn load_tests(input: &Path) -> Result<Vec<Package>, String> {
  if is_test_file(input) && input.is_file() {
    return load_with(&dir_of(input), true);
  }
  load_with(input, true)
}

fn load_with(input: &Path, tests: bool) -> Result<Vec<Package>, String> {
  let dir = dir_of(input);
  let root = find_module(&dir)?;
  if let Some((_, module)) = &root
    && is_std(module.split('/').next().unwrap_or(""))
  {
    return Err(format!(
      "the module `{module}` has the name of a package of the standard library; choose another in {MOD_FILE}"
    ));
  }
  let mut packages = vec![Package::read(import_path(&root, input), input, tests)?];
  let mut next = 0;
  while next < packages.len() {
    let imports: Vec<(String, String)> = packages[next]
      .files
      .iter()
      .flat_map(|f| {
        header_of(f)
          .0
          .into_iter()
          .map(|path| (f.name.clone(), path))
      })
      .collect();
    for (file, path) in imports {
      // The standard library is compiled with every program.
      if is_std(&path) || packages.iter().any(|p| p.path == path) {
        continue;
      }
      let Some((root_dir, module)) = &root else {
        return Err(format!(
          "{file}: cannot find package `{path}`: there is no {MOD_FILE} in {} or above it to say where packages are",
          dir.display()
        ));
      };
      let rel = if path == *module {
        Some("")
      } else {
        path.strip_prefix(&format!("{module}/"))
      };
      let Some(rel) = rel else {
        return Err(format!(
          "{file}: cannot find package `{path}`: the paths of this project's packages start with `{module}/`"
        ));
      };
      let pkg_dir = root_dir.join(rel);
      if !pkg_dir.is_dir() {
        return Err(format!(
          "{file}: cannot find package `{path}`: there is no directory {}",
          pkg_dir.display()
        ));
      }
      packages.push(Package::read(path.clone(), &pkg_dir, false)?);
    }
    next += 1;
  }
  Ok(packages)
}

/// Calls `visit` with `dir` and each directory below it, and what is in it,
/// in name order. Hidden directories and symbolic links to directories are
/// left out.
fn walk(dir: &Path, visit: &mut dyn FnMut(&Path, &[fs::DirEntry])) -> Result<(), String> {
  let fail = |e| format!("cannot read {}: {e}", dir.display());
  let mut entries = fs::read_dir(dir)
    .and_then(Iterator::collect::<Result<Vec<_>, _>>)
    .map_err(fail)?;
  entries.sort_by_key(fs::DirEntry::file_name);
  visit(dir, &entries);
  for entry in entries {
    // Of the entry itself, so a link is not a directory.
    let is_dir = entry.file_type().map_err(fail)?.is_dir();
    if is_dir && !entry.file_name().to_string_lossy().starts_with('.') {
      walk(&entry.path(), visit)?;
    }
  }
  Ok(())
}

/// The directories at and below `dir` that hold a file `wanted` picks, as
/// `walk` finds them.
pub fn package_dirs(
  dir: &Path,
  wanted: &dyn Fn(&Path) -> bool,
  out: &mut Vec<PathBuf>,
) -> Result<(), String> {
  walk(dir, &mut |dir, entries| {
    // A link to a file is read as part of a package, so it counts here.
    let picks = |p: PathBuf| p.is_file() && wanted(&p);
    if entries.iter().any(|e| picks(e.path())) {
      out.push(dir.to_path_buf());
    }
  })
}

/// The file `input`, or the files with one of `extensions` in each package
/// at and below the directory `input`, whichever operating system they are
/// for. Symbolic links are left out, so that no file comes twice.
fn package_files(input: &Path, extensions: &[&str]) -> Result<Vec<PathBuf>, String> {
  if !input.is_dir() {
    return Ok(vec![input.to_path_buf()]);
  }
  let mut paths = Vec::new();
  walk(input, &mut |_, entries| {
    let files: Vec<PathBuf> = (entries.iter())
      .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
      .map(fs::DirEntry::path)
      .collect();
    let has = |p: &Path, ext: &str| p.extension().is_some_and(|e| e == ext);
    if files.iter().any(|p| has(p, "pithy")) {
      let wanted = |p: &PathBuf| extensions.iter().any(|ext| has(p, ext));
      paths.extend(files.into_iter().filter(wanted));
    }
  })?;
  if paths.is_empty() {
    return Err(format!("{} has no .pithy files", shown(input)));
  }
  Ok(paths)
}

/// Reads the package that `input`, a file or a directory, is, and none of
/// the packages it imports.
fn load_one(input: &Path) -> Result<Package, String> {
  let root = find_module(&dir_of(input))?;
  Package::read(import_path(&root, input), input, false)
}

/// The name of the program in `input`, which `build` names the executable
/// and traps with no line give. A directory in a project is named by the
/// last part of its package's import path, so the project's root is named
/// by `pithy.mod`'s module; another directory by its own name. A file is
/// named as it was given.
pub fn program_name(input: &Path) -> String {
  if !input.is_dir() {
    return input.to_string_lossy().into_owned();
  }
  // A `pithy.mod` that cannot be read failed `load` before this.
  let root = find_module(input).ok().flatten();
  let path = import_path(&root, input);
  if let Some(last) = path.rsplit('/').next().filter(|l| !l.is_empty()) {
    return last.to_string();
  }
  // `.` and `..` name no directory until resolved.
  let full = input.canonicalize().unwrap_or_else(|_| input.to_path_buf());
  full
    .file_name()
    .unwrap_or(input.as_os_str())
    .to_string_lossy()
    .into_owned()
}

/// The directory of a program given as a file or a directory.
fn dir_of(input: &Path) -> PathBuf {
  if input.is_dir() {
    return input.to_path_buf();
  }
  // The parent of a bare `main.pithy` is an empty path.
  (input.parent())
    .filter(|p| !p.as_os_str().is_empty())
    .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The path other packages import `input` by, given what `find_module` says
/// of it. Empty when there is none, as for a single file.
fn import_path(root: &Option<(PathBuf, String)>, input: &Path) -> String {
  match (root, input.is_dir()) {
    (Some((root_dir, module)), true) => package_path(root_dir, module, input),
    _ => String::new(),
  }
}

/// The directory holding `pithy.mod` in `dir` or above, and the module name
/// it gives.
fn find_module(dir: &Path) -> Result<Option<(PathBuf, String)>, String> {
  let start = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
  for d in start.ancestors() {
    let file = d.join(MOD_FILE);
    if !file.is_file() {
      continue;
    }
    let text =
      fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let module = text
      .lines()
      .map(str::trim)
      .find_map(|l| l.strip_prefix("module "))
      .map(str::trim)
      .filter(|m| !m.is_empty());
    let Some(module) = module else {
      return Err(format!("{} has no `module <name>` line", file.display()));
    };
    return Ok(Some((d.to_path_buf(), module.to_string())));
  }
  Ok(None)
}

/// A path as messages show it: from the current directory when it is
/// inside it, and in full otherwise. The current directory itself, which
/// the commands take when given no path, is named in words.
pub fn shown(path: &Path) -> String {
  let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
  let cwd = std::env::current_dir().and_then(|d| d.canonicalize());
  match cwd.as_ref().map(|cwd| full.strip_prefix(cwd)) {
    Ok(Ok(rel)) if rel.as_os_str().is_empty() => "the current directory".to_string(),
    Ok(Ok(rel)) => rel.to_string_lossy().into_owned(),
    _ => full.to_string_lossy().into_owned(),
  }
}

/// The import path of the package in `dir`, under the module root.
fn package_path(root: &Path, module: &str, dir: &Path) -> String {
  let full = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
  let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
  match full.strip_prefix(&root) {
    Ok(rel) if rel.as_os_str().is_empty() => module.to_string(),
    Ok(rel) => format!("{module}/{}", rel.to_string_lossy().replace('\\', "/")),
    Err(_) => String::new(),
  }
}

/// The paths a file imports and the libraries it links, from the `import`
/// and `link` lines at its top. A file that does not lex has none here;
/// compiling it reports why.
fn header_of(file: &Source) -> (Vec<String>, Vec<link::Library>) {
  let Ok(tokens) = lexer::lex(&file.text) else {
    return (Vec::new(), Vec::new());
  };
  let mut paths = Vec::new();
  let mut links = Vec::new();
  let mut toks = tokens.iter().peekable();
  while let Some(t) = toks.next() {
    match &t.tok {
      lexer::Tok::Newline | lexer::Tok::Semi => {}
      lexer::Tok::Ident(w) if w == "link" => {
        let Some(lexer::Token {
          tok: lexer::Tok::Str(name),
          ..
        }) = toks.next()
        else {
          break;
        };
        let line = file.text[..t.span.start as usize].matches('\n').count() + 1;
        links.push(link::Library {
          name: name.clone(),
          at: format!("{}:{line}", file.name),
          dir: PathBuf::new(),
        });
      }
      lexer::Tok::Import => {
        if let Some(lexer::Tok::Str(path)) = toks.peek().map(|t| &t.tok) {
          paths.push(path.clone());
        }
        // The list of names may go on for several lines.
        let mut depth = 0;
        while let Some(t) = toks.next_if(|t| depth > 0 || t.tok != lexer::Tok::Newline) {
          match t.tok {
            lexer::Tok::LBrace => depth += 1,
            lexer::Tok::RBrace => depth -= 1,
            _ => {}
          }
        }
      }
      _ => break,
    }
  }
  (paths, links)
}

/// The `.c` files of a package's directory for this system, in name order,
/// leaving out those whose names end in `_test.c` unless `tests` is set, as
/// `read_dir_or_file` leaves out test files. A single file has none.
fn c_files_of(input: &Path, tests: bool) -> Result<Vec<PathBuf>, String> {
  if !input.is_dir() {
    return Ok(Vec::new());
  }
  let entries = fs::read_dir(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
  let mut paths: Vec<PathBuf> = entries
    .filter_map(|e| e.ok().map(|e| e.path()))
    .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "c"))
    .filter(|p| for_this_os(p))
    .filter(|p| tests || !is_for_tests(p))
    .collect();
  paths.sort();
  Ok(paths)
}

/// One file, or every `.pithy` file of a directory in name order, leaving
/// out its test files unless `tests` is set. A file named alone is read
/// whatever its name.
fn read_dir_or_file(input: &Path, tests: bool) -> Result<Vec<Source>, String> {
  let read = |path: &Path| {
    fs::read_to_string(path)
      .map(|text| Source {
        name: shown(path),
        text,
      })
      .map_err(|e| format!("cannot read {}: {e}", path.display()))
  };
  if !input.is_dir() {
    return Ok(vec![read(input)?]);
  }
  let entries = fs::read_dir(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
  let mut paths: Vec<PathBuf> = entries
    .filter_map(|e| e.ok().map(|e| e.path()))
    .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "pithy"))
    .filter(|p| tests || !is_test_file(p))
    .filter(|p| for_this_os(p))
    .collect();
  if paths.is_empty() {
    return Err(format!("{} has no .pithy files", shown(input)));
  }
  paths.sort();
  paths.iter().map(|p| read(p)).collect()
}
