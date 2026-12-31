//! Name resolution, type checking, the exclusivity check, and lowering to IR,
//! in one pass over each function body.
//!
//! Inference only flows downwards and forwards. Every expression is checked
//! with an optional `hint`: the type its context requires. A numeric literal
//! takes the hint as its type (else `i32` or `f64`), and a generic call,
//! struct literal or enum constructor uses it to fill in type parameters that
//! its arguments do not determine. Nothing later in the function can change
//! the type of an earlier expression.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use crate::ast::*;
use crate::diag::{Diag, SourceMap, Span};
use crate::ir::{self, LocalId, Operand, PartOf, Place, Proj, Rvalue};
use crate::parser::{NO_MUT_NUMBER, ONE_VARIABLE};
use crate::types::*;

mod call;
mod closure;
mod consts;
mod decls;
mod expr;
mod fncx;
mod layout;
mod loops;
mod names;
mod operator;
use operator::OpAt;
mod pattern;
mod place;
mod stmt;
mod traits;

use consts::*;
use decls::*;
use fncx::*;
use names::*;
pub use names::{NameKind, NameUse};
use pattern::*;
use place::*;
use stmt::*;
use traits::*;

#[derive(Clone, PartialEq)]
struct ParamSig {
  ty: Ty,
  is_mut: bool,
}

struct Sig {
  type_params: Vec<String>,
  /// The traits that bound each type parameter.
  bounds: Vec<Vec<usize>>,
  params: Vec<ParamSig>,
  ret: Ty,
  /// For one of the functions a `T: Int` or `T: Signed` declaration is
  /// made into, the name `T` and the integer type it stands for here.
  fixed: Option<(String, Ty)>,
}

/// What a name written alone means where it is written. It is looked up
/// in this order, so that a name means the same wherever it is used.
#[derive(Debug)]
pub(super) enum Meaning {
  /// A variable or parameter, of this function or one around a closure.
  Local,
  Global,
  Const,
  /// A type, or a type parameter.
  Type,
  /// A package the file imports.
  Package,
  /// The functions a call of the name may reach.
  Fns(Vec<ir::FuncId>),
  Unknown,
}

/// A function that a trait requires. Its signature has one type parameter,
/// `Self`, which is also the type of its first parameter.
struct Requirement {
  name: String,
  param_names: Vec<String>,
  sig: Sig,
}

impl Requirement {
  /// The signature the requirement asks of `ty`: its own, with `ty` for
  /// `Self`.
  fn sig_for(&self, ty: &Ty) -> Sig {
    let self_arg = [ty.clone()];
    Sig {
      type_params: Vec::new(),
      bounds: Vec::new(),
      params: self
        .sig
        .params
        .iter()
        .map(|p| ParamSig {
          ty: p.ty.subst(&self_arg),
          is_mut: p.is_mut,
        })
        .collect(),
      ret: self.sig.ret.subst(&self_arg),
      fixed: None,
    }
  }

  /// The function a type needs in order to meet the requirement, as source.
  fn show(&self, tt: &TypeTable, ty: &Ty) -> String {
    let sig = self.sig_for(ty);
    let params: Vec<String> = self
      .param_names
      .iter()
      .zip(&sig.params)
      .map(|(name, p)| {
        format!(
          "{}{name}: {}",
          if p.is_mut { "mut " } else { "" },
          tt.name(&p.ty)
        )
      })
      .collect();
    let ret = match &sig.ret {
      Ty::Unit => String::new(),
      ret => format!(": {}", tt.name(ret)),
    };
    format!("fn {}({}){ret}", self.name, params.join(", "))
  }
}

/// Traits are structural: only the requirements matter, not the name.
struct TraitDef {
  name: String,
  reqs: Vec<Requirement>,
}

#[derive(Clone, Copy)]
enum TypeDef {
  Struct(usize),
  Enum(usize),
  /// An `extern type`, which only a `ptr` can name.
  Extern(usize),
}

/// What a call resolves to.
#[derive(Clone)]
enum Callee {
  User(ir::FuncId),
  /// A function required by a bound of the caller's type parameter. Which
  /// function that is depends on the type the caller is compiled for.
  Required,
  /// The function value at a place: a function-typed variable or field.
  Value(Place),
}

/// What a function name means for one type of first argument.
enum Found<'g> {
  Func(ir::FuncId),
  Required(&'g Requirement),
  /// The `eq` or `hash` of a struct, an enum, an array or a `Vec`, or the
  /// `eq` of a `Map`, for which the program defines none. The compiler
  /// writes it from the members, provided each member has one.
  Derived,
}

/// The packages of a program and what each source file can see.
pub struct Packages {
  /// The name of each package, as diagnostics show it. The prelude is
  /// package 0, and the program's main package is package 1.
  pub names: Vec<String>,
  /// The path each package is imported by: `os` for the standard
  /// library's, and empty for the prelude and a main package with none.
  pub paths: Vec<String>,
  /// The first of the standard library's packages, which come last.
  pub std_base: usize,
  /// The package of each source file and the packages it imports, by the
  /// file's index in the source map.
  pub files: Vec<FileScope>,
  /// Compiling for `pithy test`: the main package's `@test` functions are
  /// run, and it need not have a `main`.
  pub test_mode: bool,
  /// The one file whose tests run, by its index in `files`, or `None` for
  /// those of every file.
  pub test_file: Option<usize>,
}

pub struct FileScope {
  pub pkg: usize,
  /// The packages the file imports, by the name it uses for each.
  pub imports: HashMap<String, usize>,
  /// The names the file imports to use alone, by the name it uses for each.
  pub named: HashMap<String, NamedImport>,
}

/// A name listed in an import: `import "gui" { Window }`.
pub struct NamedImport {
  pub pkg: usize,
  /// The name the file gives the package.
  pub pkg_name: String,
  /// The name in the package.
  pub name: Ident,
  /// Where the file's name for it is written.
  pub local_span: Span,
}

/// The main package. Its names, like the prelude's, are shown without one.
const MAIN_PKG: usize = 1;

/// The functions the prelude declares that are not called but written in
/// place, since they do what a call cannot: `assert` traps at the line of
/// its call and leaves when given `false`, `assert_eq` makes its message only
/// when it fails, and `print` takes numbers as they are. A program cannot
/// declare another of the name, since it would never be called.
const IN_PLACE: [&str; 3] = ["print", "assert", "assert_eq"];

/// A `@builtin fn` of the standard library that a call does where it is
/// written, rather than calling a function: so that a trap in it reports the
/// line of the call, so that `bytes` and `utf8` share the buffer they
/// are given rather than copy it, and so that the text of a number can be
/// appended without making a `String` of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InPlace {
  Null,
  IsNull,
  Offset,
  CopyToVec,
  FromCStr,
  Bytes,
  Utf8,
  Unwrap,
  /// `str` on a number or a `bool`, so that `s += n.str()` can write the
  /// digits straight into `s`.
  ToStr,
  /// `send` on a `Chan`, so that a value at its last use is moved: a
  /// function would only borrow it.
  Send,
}

impl InPlace {
  fn named(name: &str) -> Option<InPlace> {
    Some(match name {
      "null" => InPlace::Null,
      "is_null" => InPlace::IsNull,
      "offset" => InPlace::Offset,
      "copy_to_vec" => InPlace::CopyToVec,
      "from_cstr" => InPlace::FromCStr,
      "bytes" => InPlace::Bytes,
      "utf8" => InPlace::Utf8,
      "unwrap" => InPlace::Unwrap,
      "str" => InPlace::ToStr,
      "send" => InPlace::Send,
      _ => return None,
    })
  }
}

/// The types the compiler supplies that the prelude declares, with
/// `@builtin struct`, so that they have a place in the source.
const BUILTIN_TYPES: [&str; 7] = ["Vec", "String", "Map", "Shared", "Weak", "ptr", "cstr"];

struct Globals<'a> {
  sm: &'a SourceMap,
  pkgs: &'a Packages,
  /// The keys of the `pub` types, traits, globals and constants.
  pub_keys: HashSet<String>,
  /// The package of every function that is not the prelude's, and the
  /// `pub` ones.
  fn_pkgs: HashMap<ir::FuncId, usize>,
  pub_fns: HashSet<ir::FuncId>,
  /// The keys of the tests' names. Nothing calls a test, so its name is
  /// not one of the package's: `@test fn delete` can test `delete`.
  test_keys: HashMap<String, Span>,
  /// For each function name, the packages other than the prelude that
  /// declare one. `x.f()` may reach the one in the package of `x`'s type.
  fn_name_pkgs: HashMap<String, Vec<usize>>,
  /// Uses of a name another package does not make `pub`, found where no
  /// list of diagnostics is at hand.
  private_uses: RefCell<Vec<Diag>>,
  types: HashMap<String, TypeDef>,
  tt: TypeTable,
  overloads: Overloads,
  /// Signature of every function, by id.
  sigs: Vec<Sig>,
  traits: Vec<TraitDef>,
  trait_ids: HashMap<String, usize>,
  /// The prelude's `Eq` and `Hash` traits, which give the signatures of a
  /// derived `eq` and `hash`.
  eq_trait: usize,
  hash_trait: usize,
  /// The prelude's `Ord` trait, whose `compare` `<` calls for a type that
  /// is not a number, and its `Order` enum, which `compare` returns.
  ord_trait: usize,
  order: usize,
  /// The prelude's `Range`, which `a..b` makes.
  range: usize,
  /// The prelude's `Str` trait, which `assert_eq` checks before showing
  /// the values it compares.
  str_trait: usize,
  /// The prelude's `Int` and `Signed`, which a type parameter of a
  /// function can have as a bound to stand for each integer type in turn.
  int_trait: usize,
  signed_trait: usize,
  send_trait: usize,
  /// `spawn` of package `thread`, whose argument is checked as no other is.
  spawn_fn: Option<ir::FuncId>,
  /// `par_map` and `par_each` on a `Vec`, whose argument several threads run.
  par_fns: HashSet<ir::FuncId>,
  /// Names that some trait requires. A call to one is always chosen by the
  /// type of its first argument.
  required: HashSet<String>,
  /// The global variables, and the id of each by name.
  globals: Vec<ir::Global>,
  global_ids: HashMap<String, ir::GlobalId>,
  /// The constants, the id of each by name, and how far each has got.
  const_decls: Vec<&'a ConstDecl>,
  const_ids: HashMap<String, usize>,
  consts: RefCell<Vec<ConstState>>,
  /// The `= value` of each field of a struct that has any, by the struct's
  /// id, and how far each value has got, by the struct's id and the
  /// field's index.
  field_defaults: BTreeMap<usize, Vec<Option<&'a Expr>>>,
  default_values: RefCell<HashMap<(usize, usize), ConstState>>,
  /// The constants that hold a `Vec`, and the index there of each by the
  /// constant's id, added as they are first used.
  statics: RefCell<Vec<ir::Static>>,
  static_ids: RefCell<HashMap<usize, usize>>,
  /// The prelude's `shared`, `weak` and `upgrade`, which may take a type
  /// with a `drop`: they put it in a box or work on a handle to one.
  boxing_fns: HashSet<ir::FuncId>,
  /// The functions declared `unsafe fn`, which only `unsafe` code calls.
  unsafe_fns: HashSet<ir::FuncId>,
  /// Set while the fields of structs are resolved, when a struct declared
  /// later has none yet, so whether it is plain data is checked once all
  /// of them are known, by `check_plain_fields`.
  resolving_fields: bool,
  /// The functions whose return type is `never`: a call of one leaves.
  never_fns: HashSet<ir::FuncId>,
  /// The `@builtin fn`s that a call does in place.
  in_place_fns: HashMap<ir::FuncId, InPlace>,
  /// `get` on a `Map`, the one function of that name with no body. For hints.
  map_get: Option<ir::FuncId>,
  /// The `extern fn`s, whose `ptr` and `cstr` parameters take lends.
  extern_fns: HashSet<ir::FuncId>,
  /// Where declarations are, and the names that refer to them, for tools.
  defs: Defs,
}

impl Globals<'_> {
  /// The scope of the file a span is in.
  fn scope(&self, span: Span) -> &FileScope {
    &self.pkgs.files[self.sm.file_index(span.start)]
  }

  /// The package a span is in.
  fn pkg_at(&self, span: Span) -> usize {
    self.scope(span).pkg
  }

  /// The key a declaration's name is kept under.
  fn decl_key(&self, name: &Ident) -> String {
    key(self.pkg_at(name.span), &name.name)
  }

  /// A package's name for diagnostics and generated names: alone in the
  /// prelude and the main package, and after the package's name elsewhere.
  fn display(&self, pkg: usize, name: &str) -> String {
    if pkg <= MAIN_PKG {
      name.to_string()
    } else {
      format!("{}.{name}", self.pkgs.names[pkg])
    }
  }

  /// Whether a declaration's name is already taken in its package, or by
  /// the prelude, whose names every package sees.
  fn taken<T>(&self, map: &HashMap<String, T>, name: &Ident) -> bool {
    map.contains_key(&self.decl_key(name)) || map.contains_key(&name.name)
  }

  /// Where the declaration is that has already taken `name`, to end the
  /// error for a second one. Empty if it is the prelude's or the compiler's.
  fn first_at(&self, name: &Ident, kind: NameKind) -> String {
    match self.defs.keyed.get(&self.decl_key(name)) {
      Some(&(span, found)) if found == kind => self.other_at(span),
      _ => String::new(),
    }
  }

  fn other_at(&self, span: Span) -> String {
    format!("; the other is at {}", self.sm.file_line(span.start))
  }

  /// The keys a name written at a span may be kept under, in the order to
  /// try them, each with its package. `pkg.name` is the name in an
  /// imported package; a name alone is the file's package's, one the file
  /// imports by name, or the prelude's.
  fn keys(&self, span: Span, name: &str) -> Vec<(String, usize)> {
    let scope = self.scope(span);
    if let Some((alias, rest)) = name.split_once('.') {
      return match scope.imports.get(alias) {
        Some(&pkg) => vec![(key(pkg, rest), pkg)],
        None => Vec::new(),
      };
    }
    let mut keys = vec![(key(scope.pkg, name), scope.pkg)];
    if let Some(named) = scope.named.get(name) {
      keys.push((key(named.pkg, &named.name.name), named.pkg));
    }
    if scope.pkg != PRELUDE_PKG {
      keys.push((name.to_string(), PRELUDE_PKG));
    }
    keys
  }

  /// The ways to write a name alone that the file a span is in does not
  /// have, through the packages it imports: `geom.Point` for `Point`, when
  /// it imports `geom` and `geom` has a `pub` `Point` in `map`. For hints.
  fn imported<T>(&self, map: &HashMap<String, T>, span: Span, name: &str) -> Vec<String> {
    let mut found: Vec<String> = self
      .scope(span)
      .imports
      .iter()
      .filter(|&(_, &pkg)| {
        let key = key(pkg, name);
        map.contains_key(&key) && self.pub_keys.contains(&key)
      })
      .map(|(alias, _)| format!("`{alias}.{name}`"))
      .collect();
    found.sort();
    found
  }

  /// The name the file a span is in imports package `pkg` by, the first in
  /// order when it has several. For hints.
  fn alias_of(&self, span: Span, pkg: usize) -> Option<String> {
    self
      .scope(span)
      .imports
      .iter()
      .filter(|&(_, &p)| p == pkg)
      .map(|(alias, _)| alias.clone())
      .min()
  }

  /// The error for a type name that is not found: the ways the file could
  /// write it through its imports, or else `otherwise`, a reason of the
  /// caller's.
  fn unknown_type(&self, span: Span, name: &str, otherwise: Option<String>) -> String {
    let there = self.imported(&self.types, span, name);
    let otherwise = otherwise.or_else(|| self.named_elsewhere(span, name));
    match (&there[..], otherwise) {
      ([], Some(why)) => format!("unknown type `{name}`; {why}"),
      ([], None) => format!("unknown type `{name}`"),
      _ => format!("unknown type `{name}`; write {}", there.join(" or ")),
    }
  }

  /// Why `alias` is not a package in the file a span is in, when it names
  /// one the program has: the file's own package, whose names are written
  /// alone, or a package this file does not import, since each file has
  /// imports of its own. `rest` is the name after `alias.`, if any.
  fn not_imported(&self, span: Span, alias: &str, rest: Option<&str>) -> Option<String> {
    let scope = self.scope(span);
    if scope.imports.contains_key(alias) {
      return None;
    }
    let own = scope.pkg != PRELUDE_PKG && scope.pkg < self.pkgs.std_base;
    if own && self.pkgs.names[scope.pkg] == alias {
      let alone = rest.map_or(String::new(), |r| format!(": write `{r}`"));
      return Some(format!(
        "`{alias}` is this file's own package, whose names are written alone{alone}"
      ));
    }
    let i = (1..self.pkgs.names.len())
      .find(|&i| i != scope.pkg && self.pkgs.names[i] == alias && !self.pkgs.paths[i].is_empty())?;
    let path = &self.pkgs.paths[i];
    if i >= self.pkgs.std_base {
      return Some(format!(
        "to use the standard library's package, write `import \"{path}\"` at the top of the file"
      ));
    }
    Some(format!(
      "this file does not import package `{path}`; each file has its own imports, so write `import \"{path}\"` at the top of this one"
    ))
  }

  /// The import to add when another file of the package imports `name` by
  /// name and the file a span is in does not, since each file has imports
  /// of its own. For hints.
  fn named_elsewhere(&self, span: Span, name: &str) -> Option<String> {
    let here = self.sm.file_index(span.start);
    let pkg = self.pkgs.files[here].pkg;
    let (i, named) = self
      .pkgs
      .files
      .iter()
      .enumerate()
      .filter(|&(i, f)| i != here && f.pkg == pkg)
      .find_map(|(i, f)| Some((i, f.named.get(name)?)))?;
    let file = self.sm.names().nth(i)?;
    let file = file.rsplit('/').next().unwrap_or(file);
    let listed = if named.name.name == name {
      name.to_string()
    } else {
      format!("{} as {name}", named.name.name)
    };
    let path = &self.pkgs.paths[named.pkg];
    Some(format!(
      "`{file}` imports it by name, but each file has its own imports: write `import \"{path}\" {{ {listed} }}` at the top of this one"
    ))
  }

  /// The name a file imports by name, when `name` is one.
  fn named(&self, span: Span, name: &str) -> Option<&NamedImport> {
    self.scope(span).named.get(name)
  }

  /// What a type, trait, global or constant name written at a span means.
  /// A name another package does not make `pub` is reported, and found
  /// anyway so that it causes no more errors. A name imported by name was
  /// checked at its import.
  fn find<T: Copy>(&self, map: &HashMap<String, T>, span: Span, name: &str) -> Option<T> {
    let here = self.pkg_at(span);
    let (key, pkg) = self
      .keys(span, name)
      .into_iter()
      .find(|(key, _)| map.contains_key(key))?;
    if pkg != here
      && pkg != PRELUDE_PKG
      && !self.pub_keys.contains(&key)
      && self.named(span, name).is_none()
    {
      self.private(span, name, pkg);
    }
    self.note_key(span, &key);
    map.get(&key).copied()
  }

  fn private(&self, span: Span, name: &str, pkg: usize) {
    let short = name.rsplit('.').next().unwrap_or(name);
    let mut uses = self.private_uses.borrow_mut();
    // A name can be looked up more than once on its way to a value.
    if uses.iter().all(|d| d.span != span) {
      uses.push(Diag::new(
        span,
        format!(
          "`{short}` is not `pub` in package `{}`",
          self.pkgs.names[pkg]
        ),
      ));
    }
  }

  /// Reports a call from a span to a function another package does not
  /// make `pub`.
  fn check_fn_visible(&self, span: Span, name: &str, fid: ir::FuncId) {
    if let Some(&pkg) = self.fn_pkgs.get(&fid)
      && pkg != self.pkg_at(span)
      && !self.pub_fns.contains(&fid)
    {
      self.private(span, name, pkg);
    }
  }

  /// The prelude's `struct ()`.
  fn unit(&self) -> usize {
    match self.types.get(UNIT) {
      Some(&TypeDef::Struct(id)) => id,
      _ => panic!("the prelude declares `struct ()`"),
    }
  }

  /// Whether the type is package `thread`'s `Thread`.
  fn is_thread(&self, ty: &Ty) -> bool {
    let thread = self.types.get(&key(self.std_pkg("thread"), "Thread"));
    matches!((ty, thread), (Ty::Struct(id, _), Some(TypeDef::Struct(t))) if id == t)
  }

  /// The package of the standard library with an import path.
  fn std_pkg(&self, path: &str) -> usize {
    let std = &self.pkgs.paths[self.pkgs.std_base..];
    let i = std
      .iter()
      .position(|p| p == path)
      .unwrap_or_else(|| panic!("the standard library has `{path}`"));
    self.pkgs.std_base + i
  }

  /// What a name written alone at a span means, outside any function:
  /// the first of a global, a constant, a type, functions and a package
  /// that it names. A name inside a function goes through
  /// `FnCx::meaning`, which looks at its variables first. Nothing is noted
  /// or reported here.
  fn meaning(&self, span: Span, name: &str) -> Meaning {
    let keys = self.keys(span, name);
    let has = |found: &dyn Fn(&str) -> bool| keys.iter().any(|(k, _)| found(k));
    if has(&|k| self.global_ids.contains_key(k)) {
      Meaning::Global
    } else if has(&|k| self.const_ids.contains_key(k)) {
      Meaning::Const
    } else if has(&|k| self.types.contains_key(k)) || Ty::primitive(name).is_some() {
      Meaning::Type
    } else {
      // A function can have the name of a package the file imports, which
      // is written only with a `.` after it.
      match self.callee_fns(span, name) {
        fns if !fns.is_empty() => Meaning::Fns(fns),
        _ if self.scope(span).imports.contains_key(name) => Meaning::Package,
        _ => Meaning::Unknown,
      }
    }
  }

  /// The functions a call written `name(...)` at a span may reach, with
  /// where they are looked for and their name there: `pkg.f` in the
  /// package, and `f` in the span's package and the prelude, or else in
  /// the package the file imports it from by name. A call `f(x)` or
  /// `x.f()` looks in the package of the type of `x` as well.
  fn fns_at<'s>(
    &'s self,
    span: Span,
    name: &'s str,
  ) -> (Reach, &'s str, Vec<(Option<Head>, usize)>) {
    let here = self.pkg_at(span);
    let (reach, short) = match name.split_once('.') {
      Some((alias, rest)) => match self.scope(span).imports.get(alias) {
        Some(&pkg) => (Reach::In(pkg), rest),
        None => return (Reach::Call { here, named: None }, name, Vec::new()),
      },
      None => match self.named(span, name) {
        Some(named) if self.fns_named(span, name).is_empty() => {
          let named_pkg = Some(named.pkg);
          (
            Reach::Call {
              here,
              named: named_pkg,
            },
            named.name.name.as_str(),
          )
        }
        _ => (Reach::Call { here, named: None }, name),
      },
    };
    let fns = match reach {
      Reach::In(pkg)
      | Reach::Call {
        named: Some(pkg), ..
      } => self.overloads.named(&key(pkg, short)).to_vec(),
      _ => self.fns_named(span, name),
    };
    (reach, short, fns)
  }

  /// Whether a call of `name` with `reach` may find a function in the
  /// package of its first argument's type: whether a package besides the
  /// one the file sees it in and the prelude has a `pub` one that takes
  /// an argument.
  fn elsewhere(&self, reach: Reach, name: &str) -> bool {
    let Reach::Call { here, named } = reach else {
      return false;
    };
    let scope = named.unwrap_or(here);
    let takes_one = |_, id| self.pub_fns.contains(&id) && !self.sigs[id].params.is_empty();
    self.pkgs_with_fn(name, takes_one).any(|p| p != scope)
  }

  /// The packages, the prelude aside, with a function of this name for
  /// which `keep` holds, given its first parameter's head and its id, in
  /// the order of the packages.
  fn pkgs_with_fn(
    &self,
    name: &str,
    keep: impl Fn(Option<Head>, ir::FuncId) -> bool,
  ) -> impl Iterator<Item = usize> {
    let mut pkgs = self.fn_name_pkgs.get(name).cloned().unwrap_or_default();
    pkgs.sort();
    pkgs
      .retain(|&p| (self.overloads.named(&key(p, name)).iter()).any(|&(head, id)| keep(head, id)));
    pkgs.into_iter()
  }

  /// The ids of the functions `fns_at` finds.
  fn callee_fns(&self, span: Span, name: &str) -> Vec<ir::FuncId> {
    let (_, _, fns) = self.fns_at(span, name);
    fns.into_iter().map(|(_, f)| f).collect()
  }

  /// The functions of a name, declared in the package of a span or the
  /// prelude, that a plain call there may reach. A declaration that would
  /// clash with one looks here; a use of a name looks through `fns_at`.
  fn fns_named(&self, span: Span, name: &str) -> Vec<(Option<Head>, usize)> {
    let here = self.pkg_at(span);
    self
      .keys(span, name)
      .iter()
      .filter(|(_, pkg)| *pkg == here || *pkg == PRELUDE_PKG)
      .flat_map(|(key, _)| self.overloads.named(key).iter().copied())
      .collect()
  }

  /// Whether the program gives values of the type a `drop` function.
  fn has_drop(&self, ty: &Ty) -> bool {
    matches!(ty, Ty::Struct(..) | Ty::Enum(..))
      && self
        .overloads
        .named(&key(self.tt.pkg_of(ty), "drop"))
        .iter()
        .any(|(h, _)| *h == ty.head())
  }

  /// A type with a `drop` that a value of `ty` would hold outside of a
  /// `Shared` box, where nothing would run the `drop`. The fields of a
  /// struct or enum are checked where it is declared, so only its type
  /// arguments are looked at here.
  fn loose_drop(&self, ty: &Ty) -> Option<Ty> {
    if self.has_drop(ty) {
      return Some(ty.clone());
    }
    self.loose_drop_inside(ty)
  }

  /// As `loose_drop`, for what the value holds rather than the value itself.
  fn loose_drop_inside(&self, ty: &Ty) -> Option<Ty> {
    match ty {
      Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().find_map(|a| self.loose_drop(a)),
      Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) => self.loose_drop(elem),
      Ty::Map(key, value) => self.loose_drop(key).or_else(|| self.loose_drop(value)),
      _ => None,
    }
  }

  /// The diagnostic for a value of a type with a `drop` kept outside of a
  /// `Shared`. `what` says what would hold it.
  fn loose_drop_msg(&self, what: &str, found: &Ty) -> String {
    let name = self.tt.name(found);
    format!(
      "{what} a `{name}` outside of a `Shared`; `{name}` has a `drop`, which runs only for a value in a `Shared` box, so keep it in one: `shared(...)`"
    )
  }
}

/// A constant is worked out the first time it is needed, so constants can
/// use each other in any order.
#[derive(Clone)]
enum ConstState {
  Todo,
  /// Being worked out: needing it again means it is defined by itself.
  Busy,
  /// Its value, or `None` if an error was reported for it.
  Done(Option<ConstValue>),
}

pub fn check(module: &Module, sm: &SourceMap, pkgs: &Packages) -> Result<ir::Program, Vec<Diag>> {
  check_with(module, sm, pkgs, false).0
}

/// Checks a program as `check` does, and also gives what each name written
/// in it refers to, whether or not it has errors.
pub fn check_names(
  module: &Module,
  sm: &SourceMap,
  pkgs: &Packages,
) -> (Result<ir::Program, Vec<Diag>>, Vec<NameUse>) {
  check_with(module, sm, pkgs, true)
}

fn check_with<'a>(
  module: &'a Module,
  sm: &'a SourceMap,
  pkgs: &'a Packages,
  names: bool,
) -> (Result<ir::Program, Vec<Diag>>, Vec<NameUse>) {
  let mut diags = Vec::new();
  let mut g = Globals {
    sm,
    pkgs,
    pub_keys: HashSet::new(),
    fn_pkgs: HashMap::new(),
    pub_fns: HashSet::new(),
    test_keys: HashMap::new(),
    fn_name_pkgs: HashMap::new(),
    private_uses: RefCell::new(Vec::new()),
    types: HashMap::new(),
    tt: TypeTable::default(),
    overloads: Overloads::default(),
    sigs: Vec::new(),
    traits: Vec::new(),
    trait_ids: HashMap::new(),
    eq_trait: 0,
    hash_trait: 0,
    ord_trait: 0,
    str_trait: 0,
    int_trait: 0,
    signed_trait: 0,
    send_trait: 0,
    spawn_fn: None,
    par_fns: HashSet::new(),
    order: 0,
    range: 0,
    required: HashSet::new(),
    globals: Vec::new(),
    global_ids: HashMap::new(),
    const_decls: Vec::new(),
    const_ids: HashMap::new(),
    consts: RefCell::new(Vec::new()),
    field_defaults: BTreeMap::new(),
    default_values: RefCell::new(HashMap::new()),
    statics: RefCell::new(Vec::new()),
    static_ids: RefCell::new(HashMap::new()),
    boxing_fns: HashSet::new(),
    unsafe_fns: HashSet::new(),
    resolving_fields: false,
    never_fns: HashSet::new(),
    in_place_fns: HashMap::new(),
    map_get: None,
    extern_fns: HashSet::new(),
    defs: Defs {
      uses: names.then(|| RefCell::new(Vec::new())),
      ..Defs::default()
    },
  };
  g.tt.vec_pkg = g.std_pkg("vec");
  g.tt.string_pkg = g.std_pkg("string");
  g.tt.map_pkg = g.std_pkg("map");

  // Constants first: a type can use one as an array length.
  for item in &module.items {
    let Item::Const(d) = item else { continue };
    if g.taken(&g.const_ids, &d.name) {
      diags.push(Diag::new(
        d.name.span,
        format!(
          "`{}` is already defined{}",
          d.name.name,
          g.first_at(&d.name, NameKind::Const)
        ),
      ));
      continue;
    }
    let key = g.decl_key(&d.name);
    if d.is_pub {
      g.pub_keys.insert(key.clone());
    }
    g.defs
      .keyed
      .insert(key.clone(), (d.name.span, NameKind::Const));
    g.note_def(&d.name, NameKind::Const, None);
    g.const_ids.insert(key, g.const_decls.len());
    g.const_decls.push(d);
    g.consts.borrow_mut().push(ConstState::Todo);
  }

  // Type names first, so declarations can refer to each other in any order.
  let mut declared: Vec<Option<TypeDef>> = Vec::new();
  for item in &module.items {
    let (name, type_params) = match item {
      // The compiler's own, checked below.
      Item::Struct(s) if s.builtin.is_some() => {
        declared.push(None);
        continue;
      }
      Item::Struct(s) => (&s.name, &s.type_params),
      Item::Enum(e) => (&e.name, &e.type_params),
      Item::ExternType(name, is_pub) => {
        if reserved_type(&name.name) || g.taken(&g.types, name) {
          diags.push(Diag::new(
            name.span,
            format!(
              "type `{}` is already defined{}",
              name.name,
              g.first_at(name, NameKind::Type)
            ),
          ));
        } else {
          let key = g.decl_key(name);
          if *is_pub {
            g.pub_keys.insert(key.clone());
          }
          g.defs
            .keyed
            .insert(key.clone(), (name.span, NameKind::Type));
          g.note_def(name, NameKind::Type, None);
          g.types.insert(key, TypeDef::Extern(g.tt.externs.len()));
          let pkg = g.pkg_at(name.span);
          g.tt.externs.push(g.display(pkg, &name.name));
          g.tt.extern_pkgs.push(pkg);
        }
        declared.push(None);
        continue;
      }
      _ => {
        declared.push(None);
        continue;
      }
    };
    if reserved_type(&name.name) || g.taken(&g.types, name) {
      diags.push(Diag::new(
        name.span,
        format!(
          "type `{}` is already defined{}",
          name.name,
          g.first_at(name, NameKind::Type)
        ),
      ));
      declared.push(None);
      continue;
    }
    let params = type_param_names(type_params.iter(), &mut diags);
    let pkg = g.pkg_at(name.span);
    let shown = g.display(pkg, &name.name);
    let (def, is_pub) = match item {
      Item::Struct(s) => {
        g.tt.structs.push(StructDef {
          name: shown,
          pkg,
          params,
          fields: Vec::new(),
          field_pubs: Vec::new(),
          packed: false,
          union: false,
          align: None,
          field_aligns: Vec::new(),
        });
        g.defs.fields.push(Vec::new());
        (TypeDef::Struct(g.tt.structs.len() - 1), s.is_pub)
      }
      Item::Enum(e) => {
        g.tt.enums.push(EnumDef {
          name: shown,
          pkg,
          params,
          variants: Vec::new(),
        });
        g.defs.variants.push(Vec::new());
        (TypeDef::Enum(g.tt.enums.len() - 1), e.is_pub)
      }
      _ => unreachable!(),
    };
    let key = g.decl_key(name);
    if is_pub {
      g.pub_keys.insert(key.clone());
    }
    g.defs
      .keyed
      .insert(key.clone(), (name.span, NameKind::Type));
    g.note_def(name, NameKind::Type, None);
    g.types.insert(key, def);
    declared.push(Some(def));
  }

  check_builtin_types(&mut g, module, &mut diags);
  g.resolving_fields = true;

  for (item, def) in module.items.iter().zip(&declared) {
    match (item, def) {
      (Item::Struct(s), Some(TypeDef::Struct(id))) => {
        let mut fields: Vec<(String, Ty)> = Vec::new();
        let mut field_aligns = Vec::new();
        let mut field_pubs = Vec::new();
        let mut defaults = Vec::new();
        for ((((fname, fty), align), is_pub), default) in s
          .fields
          .iter()
          .zip(&s.field_aligns)
          .zip(&s.field_pubs)
          .zip(&s.field_defaults)
        {
          if fields.iter().any(|(n, _)| *n == fname.name) {
            diags.push(Diag::new(
              fname.span,
              format!("duplicate field `{}`", fname.name),
            ));
            continue;
          }
          let ty = resolve_type(&g, &g.tt.structs[*id].params, fty, &mut diags);
          // A packed struct's fields can sit at any address, so
          // only those that no pointer is ever made to, or whose
          // pointers need no alignment, can go in one.
          // A generic one is reported once, below.
          if s.packed.is_some()
            && s.type_params.is_empty()
            && ty != Ty::Error
            && !packable(&ty, true)
          {
            diags.push(Diag::new(
                            fty.span(),
                            "a field of a `@packed` struct may be misaligned, so it can only be a number, a `bool`, a `ptr`, or a fixed array of `u8`, `i8` or `bool`",
                        ));
          }
          g.note_def(fname, NameKind::Field, Some(&ty));
          g.defs.fields[*id].push(fname.span);
          fields.push((fname.name.clone(), ty));
          field_pubs.push(*is_pub);
          defaults.push(default.as_ref());
          field_aligns.push(align.and_then(|a| check_align(a, &mut diags)));
        }
        if let Some(span) = s.union {
          let why = if !s.type_params.is_empty() {
            Some(
              "a `@union` struct cannot have type parameters, because each of its fields must be checked",
            )
          } else if s.packed.is_some() {
            Some(
              "a `@union` struct has no padding between fields to remove, so it cannot also be `@packed`",
            )
          } else if fields.is_empty() {
            Some("a `@union` struct needs at least one field")
          } else {
            None
          };
          if let Some(why) = why {
            diags.push(Diag::new(span, why));
          }
        }
        if let Some(span) = s.packed
          && !s.type_params.is_empty()
        {
          diags.push(Diag::new(
                        span,
                        "a `@packed` struct cannot have type parameters, because each of its fields must be checked",
                    ));
        }
        if defaults.iter().any(Option::is_some) {
          g.field_defaults.insert(*id, defaults);
        }
        let def = &mut g.tt.structs[*id];
        def.fields = fields;
        def.field_pubs = field_pubs;
        def.field_aligns = field_aligns;
        def.packed = s.packed.is_some();
        def.union = s.union.is_some();
        def.align = s.align.and_then(|a| check_align(a, &mut diags));
      }
      (Item::Enum(e), Some(TypeDef::Enum(id))) => {
        let mut variants: Vec<VariantDef> = Vec::new();
        for v in &e.variants {
          if variants.iter().any(|d| d.name == v.name.name) {
            diags.push(Diag::new(
              v.name.span,
              format!("duplicate variant `{}`", v.name.name),
            ));
            continue;
          }
          let payload = v
            .payload
            .iter()
            .map(|t| resolve_type(&g, &g.tt.enums[*id].params, t, &mut diags))
            .collect();
          g.note_def(&v.name, NameKind::Variant, None);
          g.defs.variants[*id].push(v.name.span);
          variants.push(VariantDef {
            name: v.name.name.clone(),
            payload,
          });
        }
        g.tt.enums[*id].variants = variants;
      }
      _ => {}
    }
  }

  g.resolving_fields = false;

  // A type stored inline inside itself would have infinite size, so a
  // field or payload through which a type reaches itself is kept in a box
  // of its own. Nothing about the type changes for the program: the box
  // is looked through wherever the field is used. Boxing one field can
  // break the cycle for other types, so the table is updated as it goes.
  for def in declared.iter().flatten() {
    let (kind, id) = match *def {
      TypeDef::Struct(id) => (true, id),
      TypeDef::Enum(id) => (false, id),
      TypeDef::Extern(_) => continue,
    };
    let count = if kind {
      g.tt.structs[id].fields.len()
    } else {
      g.tt.enums[id].variants.len()
    };
    for i in 0..count {
      let slots = if kind {
        1
      } else {
        g.tt.enums[id].variants[i].payload.len()
      };
      for j in 0..slots {
        let ty = if kind {
          g.tt.structs[id].fields[i].1.clone()
        } else {
          g.tt.enums[id].variants[i].payload[j].clone()
        };
        if !reaches(&ty, *def, &g.tt, 0) {
          continue;
        }
        let boxed = Ty::Rc(Rc::new(ty));
        if kind {
          g.tt.structs[id].fields[i].1 = boxed;
        } else {
          g.tt.enums[id].variants[i].payload[j] = boxed;
        }
      }
    }
  }
  // Once no type holds itself inline, as each then has a layout to look at.
  check_plain_fields(&g, module, &declared, &mut diags);

  // A type that holds itself with larger type arguments, such as
  // `Grow[T]` holding a `Vec[Grow[[T; 2]]]`, needs an endless series of
  // types, which cannot be compiled.
  for (item, def) in module.items.iter().zip(&declared) {
    let (Some(def), Item::Struct(StructDecl { name, .. }) | Item::Enum(EnumDecl { name, .. })) =
      (def, item)
    else {
      continue;
    };
    let ty = match def {
      TypeDef::Struct(id) => Ty::Struct(*id, own_params(&g.tt.structs[*id].params)),
      TypeDef::Enum(id) => Ty::Enum(*id, own_params(&g.tt.enums[*id].params)),
      TypeDef::Extern(_) => continue,
    };
    if grows(&ty, &g.tt, &mut HashSet::new()) {
      diags.push(Diag::new(
                name.span,
                format!(
                    "type `{}` holds itself with ever larger type arguments, which would need an endless series of types",
                    name.name
                ),
            ));
    }
  }

  let Some(TypeDef::Enum(option)) = g.types.get("Option").copied() else {
    panic!("the prelude must declare the `Option` enum");
  };
  // Traits. A trait cannot mention another, so one pass is enough.
  let self_param = ["Self".to_string()];
  for item in &module.items {
    let Item::Trait(t) = item else { continue };
    if g.taken(&g.trait_ids, &t.name) {
      diags.push(Diag::new(
        t.name.span,
        format!(
          "trait `{}` is already defined{}",
          t.name.name,
          g.first_at(&t.name, NameKind::Trait)
        ),
      ));
      continue;
    }
    let mut reqs: Vec<Requirement> = Vec::new();
    for f in &t.funcs {
      if reqs.iter().any(|r| r.name == f.name.name) {
        let msg = format!(
          "trait `{}` already requires a function `{}`",
          t.name.name, f.name.name
        );
        diags.push(Diag::new(f.name.span, msg));
        continue;
      }
      let params: Vec<ParamSig> = f
        .params
        .iter()
        .map(|p| ParamSig {
          ty: resolve_type(&g, &self_param, &p.ty, &mut diags),
          is_mut: p.is_mut,
        })
        .collect();
      let ret = f
        .ret
        .as_ref()
        .map_or(Ty::Unit, |t| resolve_type(&g, &self_param, t, &mut diags));
      match params.first().map(|p| &p.ty) {
        Some(Ty::Param(..)) => {}
        Some(Ty::Error) => continue,
        _ => {
          diags.push(Diag::new(
                        f.name.span,
                        "the first parameter of a trait function must have the type `Self`, which decides the function a call reaches",
                    ));
          continue;
        }
      }
      g.required.insert(f.name.name.clone());
      reqs.push(Requirement {
        name: f.name.name.clone(),
        param_names: f.params.iter().map(|p| p.name.name.clone()).collect(),
        sig: Sig {
          type_params: self_param.to_vec(),
          bounds: vec![Vec::new()],
          params,
          ret,
          fixed: None,
        },
      });
    }
    let key = g.decl_key(&t.name);
    if t.is_pub {
      g.pub_keys.insert(key.clone());
    }
    g.defs
      .keyed
      .insert(key.clone(), (t.name.span, NameKind::Trait));
    g.note_def(&t.name, NameKind::Trait, None);
    g.trait_ids.insert(key, g.traits.len());
    let pkg = g.pkg_at(t.name.span);
    g.traits.push(TraitDef {
      name: g.display(pkg, &t.name.name),
      reqs,
    });
  }

  let prelude_trait = |name: &str, func: &str| match g.trait_ids.get(name) {
    Some(&id) if matches!(&g.traits[id].reqs[..], [req] if req.name == func) => id,
    _ => panic!("the prelude must declare the `{name}` trait, which requires `{func}`"),
  };
  g.eq_trait = prelude_trait("Eq", "eq");
  g.hash_trait = prelude_trait("Hash", "hash");
  g.ord_trait = prelude_trait("Ord", "compare");
  g.str_trait = prelude_trait("Str", "str");
  let closed_trait = |name: &str| match g.trait_ids.get(name) {
    Some(&id) if g.traits[id].reqs.is_empty() => id,
    _ => panic!("the prelude must declare the `{name}` trait, which requires nothing"),
  };
  g.int_trait = closed_trait("Int");
  g.signed_trait = closed_trait("Signed");
  g.send_trait = closed_trait("Send");
  g.order = match g.types.get("Order") {
    Some(&TypeDef::Enum(id))
      if g.tt.enums[id]
        .variants
        .iter()
        .map(|v| v.name.as_str())
        .eq(["Less", "Equal", "Greater"]) =>
    {
      id
    }
    _ => panic!("the prelude must declare `enum Order {{ Less Equal Greater }}`"),
  };

  g.range = match g.types.get("Range") {
    Some(&TypeDef::Struct(id))
      if (g.tt.structs[id].fields.iter())
        .map(|(n, t)| (n.as_str(), t))
        .eq([
          ("start", &Ty::Int(IntTy::I64)),
          ("end", &Ty::Int(IntTy::I64)),
        ]) =>
    {
      id
    }
    _ => panic!("the prelude must declare `struct Range {{ start: i64, end: i64 }}`"),
  };

  let mut funcs = Vec::new();

  let mut func_decls: Vec<&FuncDecl> = Vec::new();
  for item in &module.items {
    let Item::Func(f) = item else { continue };
    let type_params = type_param_names(f.type_params.iter().map(|p| &p.name), &mut diags);
    let bounds: Vec<Vec<usize>> = f
      .type_params
      .iter()
      .map(|p| {
        p.bounds
          .iter()
          .filter_map(|b| trait_named(&g, b, &mut diags))
          .collect()
      })
      .collect();
    let params: Vec<ParamSig> = f
      .params
      .iter()
      .map(|p| ParamSig {
        ty: if f.extern_sym.is_some() {
          resolve_extern_param(&g, &p.ty, &mut diags)
        } else {
          resolve_param_type(&g, &type_params, &p.ty, &mut diags)
        },
        is_mut: p.is_mut,
      })
      .collect();
    // `never` is a return type only: the function does not return.
    let never =
      matches!(&f.ret, Some(TypeExpr::Name(id, args)) if id.name == "never" && args.is_empty());
    let ret = match &f.ret {
      _ if never => Ty::Unit,
      None => Ty::Unit,
      Some(t) => resolve_type(&g, &type_params, t, &mut diags),
    };

    // Type arguments are never written at a call, so each type parameter
    // must be in a type that the call has.
    let sig_types = || params.iter().map(|p| &p.ty).chain([&ret]);
    if !sig_types().any(Ty::has_error) {
      for (i, p) in f.type_params.iter().enumerate() {
        // A duplicate has been reported already.
        let first = type_params.iter().position(|n| *n == p.name.name) == Some(i);
        if first && !sig_types().any(|t| t.has_param(i)) {
          diags.push(Diag::new(
            p.name.span,
            format!(
              "no call of `{}` could say what the type parameter `{}` is; use it in the type of a parameter or in the return type",
              f.name.name, p.name.name
            ),
          ));
        }
      }
    }

    // A `T: Int` or `T: Signed` stands for each integer type in turn: the
    // declaration becomes one function for each, as if it had been written
    // once per type, and they share its name as written ones would.
    let copies: Vec<Option<(String, Ty)>> = match int_param(&g, f, &bounds, &params, &mut diags) {
      Ok(None) => vec![None],
      Ok(Some((i, tys))) => tys
        .into_iter()
        .map(|t| Some((type_params[i].clone(), Ty::Int(t))))
        .collect(),
      Err(()) => continue,
    };
    for fixed in copies {
      let (type_params, bounds, params, ret) = match &fixed {
        None => (
          type_params.clone(),
          bounds.clone(),
          params.clone(),
          ret.clone(),
        ),
        Some((_, ty)) => {
          let args = [ty.clone()];
          let params = params
            .iter()
            .map(|p| ParamSig {
              ty: p.ty.subst(&args),
              is_mut: p.is_mut,
            })
            .collect();
          (Vec::new(), Vec::new(), params, ret.subst(&args))
        }
      };

      // Functions may share a name when the first parameter tells them apart.
      let name = &f.name.name;
      // A `drop` is called by the compiler, for every value of its type.
      if name == "drop" {
        let fits = matches!(&params[..], [p] if p.is_mut && matches!(p.ty, Ty::Struct(..) | Ty::Enum(..) | Ty::Error))
          && ret == Ty::Unit;
        let why = if !fits {
          Some(
            "a `drop` function takes a struct or an enum as its one parameter and returns nothing: `fn drop(mut x: Type)`",
          )
        } else if bounds.iter().any(|b| !b.is_empty()) {
          Some(
            "a `drop` function runs for every value of its type, so its type parameters cannot have bounds",
          )
        } else {
          None
        };
        if let Some(why) = why {
          diags.push(Diag::new(f.name.span, why));
          continue;
        }
      }
      // The compiler calls these by itself, where no `unsafe` is written.
      let called_by = if name == "main" {
        Some("is called when the program starts")
      } else {
        crate::ast::implicit_fn(name, params.len())
      };
      if f.is_unsafe
        && let Some(by) = called_by
      {
        diags.push(Diag::new(
        f.name.span,
        format!(
          "`{name}` {by}, where no `unsafe` is written, so it cannot be an `unsafe fn`; put an `unsafe` block in its body"
        ),
      ));
      }
      let first = params.first().map(|p| &p.ty);
      let head = first.and_then(Ty::head);
      let others = g.fns_named(f.name.span, name);
      let is_test = f.test.is_some();
      let clash = if is_test {
        let first = *(g.test_keys.entry(g.decl_key(&f.name))).or_insert(f.name.span);
        (first != f.name.span).then(|| ("; another test has this name".to_string(), Some(first)))
      } else if IN_PLACE.contains(&name.as_str()) && !f.in_prelude {
        Some((String::new(), None))
      } else if params.iter().all(|p| p.ty != Ty::Error)
        && let Some(&(_, other)) =
          (others.iter()).find(|&&(_, id)| same_calls(&params, &g.sigs[id].params))
      {
        let theirs = &g.sigs[other].params;
        let same = params.iter().zip(theirs).all(|(a, b)| a.ty == b.ty);
        let detail = match first {
          None => String::new(),
          Some(ty) if same && params.len() == 1 => format!(" for `{}`", g.tt.name(ty)),
          Some(_) if same => {
            let shown: Vec<String> = params.iter().map(|p| g.tt.name(&p.ty)).collect();
            format!(" with the parameters `{}`", shown.join(", "))
          }
          // One for any type is just the function of that name.
          Some(_) if params.len() == 1 && matches!(theirs[0].ty, Ty::Param(..)) => String::new(),
          Some(_) if params.len() == 1 => format!(" for `{}`", g.tt.name(&theirs[0].ty)),
          Some(_) => {
            "; functions can share a name only when their parameters differ in number or in type"
              .to_string()
          }
        };
        Some((detail, g.defs.funcs.get(other).copied()))
      } else {
        None
      };
      if let Some((detail, first)) = clash {
        // The prelude's names are every package's.
        let by_prelude =
          !f.in_prelude && !is_test && others.iter().all(|(_, id)| !g.fn_pkgs.contains_key(id));
        let by = if by_prelude { " by the prelude" } else { "" };
        let at = match first {
          Some(span) if !by_prelude => g.other_at(span),
          _ => String::new(),
        };
        diags.push(Diag::new(
          f.name.span,
          if detail.starts_with(';') {
            format!("function `{name}` is already defined{by}{detail}{at}")
          } else {
            format!("function `{name}` is already defined{detail}{by}{at}")
          },
        ));
        continue;
      }
      // The compiler finds these in the package of their type, so that
      // every package releases, compares, hashes and prints a type the same
      // way. A `from` converts between two types, and goes with either.
      let pkg = g.pkg_at(f.name.span);
      let implicit = crate::ast::implicit_fn(name, params.len()).is_some();
      if implicit
        && pkg != PRELUDE_PKG
        && let Some(first) = params.first()
        && first.ty != Ty::Error
        && !matches!(first.ty, Ty::Param(..))
        && g.tt.pkg_of(&first.ty) != pkg
        && !(name == "from" && ret != Ty::Error && ret.is_declared() && g.tt.pkg_of(&ret) == pkg)
      {
        let of_type = g.tt.pkg_of(&first.ty);
        // A pointer goes with what it reaches.
        let builtin = !first.ty.is_declared() && !matches!(first.ty, Ty::Ptr(_));
        let msg = if name == "from" {
          format!(
            "`from` goes in the package of one of the types it converts between, `{}` or `{}`, and neither is this one's",
            g.tt.name(&first.ty),
            g.tt.name(&ret)
          )
        } else {
          let place = if builtin || of_type == PRELUDE_PKG {
            "a built-in type has only the language's own".to_string()
          } else {
            format!("it goes in package `{}`", g.pkgs.names[of_type])
          };
          format!(
            "`{name}` for `{}` is found in the package of its type, which is not this one; {place}",
            g.tt.name(&first.ty)
          )
        };
        diags.push(Diag::new(f.name.span, msg));
        continue;
      }
      // Every package that has the type finds these, so `pub` would say
      // nothing.
      if implicit && f.is_pub {
        diags.push(Diag::new(
        f.name.span,
        format!(
          "`{name}` is found from every package that has its type, so it is never `pub`; remove the `pub`"
        ),
      ));
      }
      if f.body.is_none() && matches!(name.as_str(), "shared" | "weak" | "upgrade") {
        g.boxing_fns.insert(g.sigs.len());
      }
      if f.body.is_none()
        && f.extern_sym.is_none()
        && let Some(kind) = InPlace::named(name)
      {
        g.in_place_fns.insert(g.sigs.len(), kind);
      }
      if f.body.is_none() && f.extern_sym.is_none() && name == "get" {
        g.map_get = Some(g.sigs.len());
      }
      if f.body.is_none()
        && f.extern_sym.is_none()
        && matches!(name.as_str(), "par_map" | "par_each")
      {
        g.par_fns.insert(g.sigs.len());
      }
      if name == "spawn" && pkg == g.std_pkg("thread") {
        g.spawn_fn = Some(g.sigs.len());
      }
      if f.is_unsafe {
        g.unsafe_fns.insert(g.sigs.len());
      }
      if never {
        g.never_fns.insert(g.sigs.len());
      }
      if f.extern_sym.is_some() {
        g.extern_fns.insert(g.sigs.len());
      }
      if !is_test {
        g.overloads.add(&key(pkg, name), head, g.sigs.len());
      }
      if pkg != PRELUDE_PKG {
        g.fn_pkgs.insert(g.sigs.len(), pkg);
      }
      if pkg != PRELUDE_PKG && !is_test {
        let pkgs = g.fn_name_pkgs.entry(name.clone()).or_default();
        if !pkgs.contains(&pkg) {
          pkgs.push(pkg);
        }
      }
      if f.is_pub || implicit {
        g.pub_fns.insert(g.sigs.len());
      }
      g.defs.funcs.push(f.name.span);
      g.note_def(&f.name, NameKind::Func, None);
      g.sigs.push(Sig {
        type_params,
        bounds,
        params,
        ret,
        fixed,
      });
      func_decls.push(f);
    }
  }

  // An `extern fn` takes and returns plain data, which has the same
  // layout in C and is passed the same way.
  for (i, f) in func_decls.iter().enumerate() {
    if f.extern_sym.is_none() {
      continue;
    }
    let sig = &g.sigs[i];
    if f.name.name == "main" {
      diags.push(Diag::new(f.name.span, "`main` cannot be an `extern fn`"));
    }
    for (p, ps) in f.params.iter().zip(&sig.params) {
      let why = match &ps.ty {
        Ty::Ptr(_) => None,
        Ty::CStr if p.is_mut => Some("C only reads a `cstr`, so it cannot be `mut`".to_string()),
        Ty::CStr => None,
        ty => not_plain(&g.tt, ty, "passed to"),
      };
      if let Some(why) = why {
        diags.push(Diag::new(p.ty.span(), why));
      }
    }
    if let Some(texpr) = &f.ret
      && !g.never_fns.contains(&(i))
      && let Some(why) = not_plain(&g.tt, &sig.ret, "returned from")
    {
      diags.push(Diag::new(texpr.span(), why));
    }
  }

  // Now that every `drop` is known: a value of a type with one can only
  // be kept in a `Shared`, which runs it.
  for (item, def) in module.items.iter().zip(&declared) {
    match (item, def) {
      (Item::Struct(s), Some(TypeDef::Struct(id))) => {
        for ((_, texpr), (_, ty)) in s.fields.iter().zip(&g.tt.structs[*id].fields) {
          if let Some(found) = g.loose_drop(ty) {
            diags.push(Diag::new(
              texpr.span(),
              g.loose_drop_msg("this field would hold", &found),
            ));
          }
        }
      }
      (Item::Enum(e), Some(TypeDef::Enum(id))) => {
        for (v, vd) in e.variants.iter().zip(&g.tt.enums[*id].variants) {
          for (texpr, ty) in v.payload.iter().zip(&vd.payload) {
            if let Some(found) = g.loose_drop(ty) {
              diags.push(Diag::new(
                texpr.span(),
                g.loose_drop_msg("this variant would hold", &found),
              ));
            }
          }
        }
      }
      _ => {}
    }
  }
  for (i, f) in func_decls.iter().enumerate() {
    if let Some(texpr) = &f.ret
      && let Some(found) = g.loose_drop(&g.sigs[i].ret)
    {
      diags.push(Diag::new(
        texpr.span(),
        g.loose_drop_msg("this function would return", &found),
      ));
    }
  }

  // Global variables. Their types are known before any function is
  // checked, so functions can use them in any order. A global with no type
  // written has the type of its first value, which is a constant, and so
  // is worked out here as a `let`'s would be.
  let mut global_decls: Vec<&GlobalDecl> = Vec::new();
  for item in &module.items {
    let Item::Global(d) = item else { continue };
    let name = &d.name.name;
    let ty = match &d.ty {
      Some(t) => resolve_type(&g, &[], t, &mut diags),
      None => global_type(&g, d, &mut diags),
    };
    let clash = if g.taken(&g.global_ids, &d.name) || g.taken(&g.const_ids, &d.name) {
      Some("defined")
    } else if !g.fns_named(d.name.span, name).is_empty() {
      Some("a function")
    } else {
      None
    };
    if let Some(what) = clash {
      let mut at = g.first_at(&d.name, NameKind::Global);
      if at.is_empty() {
        at = g.first_at(&d.name, NameKind::Const);
      }
      diags.push(Diag::new(
        d.name.span,
        format!("`{name}` is already {what}{at}"),
      ));
      continue;
    }
    if let Some(found) = g.loose_drop(&ty) {
      let span = d.ty.as_ref().map_or(d.init.span, |t| t.span());
      diags.push(Diag::new(
        span,
        g.loose_drop_msg("this global would hold", &found),
      ));
    }
    let key = g.decl_key(&d.name);
    if d.is_pub {
      g.pub_keys.insert(key.clone());
    }
    g.defs
      .keyed
      .insert(key.clone(), (d.name.span, NameKind::Global));
    g.note_def(&d.name, NameKind::Global, Some(&ty));
    g.global_ids.insert(key, g.globals.len());
    let pkg = g.pkg_at(d.name.span);
    g.globals.push(ir::Global {
      name: g.display(pkg, name),
      ty,
    });
    global_decls.push(d);
  }

  check_named_imports(&g, &mut diags);

  // Every constant is worked out, used or not.
  for (id, d) in g.const_decls.iter().enumerate() {
    if !g.fns_named(d.name.span, &d.name.name).is_empty() {
      diags.push(Diag::new(
        d.name.span,
        format!("`{}` is already a function", d.name.name),
      ));
    }
    const_value(&g, id, d.name.span, &mut diags);
  }
  // And every default of a field.
  for (sid, defaults) in &g.field_defaults {
    for idx in 0..defaults.len() {
      field_default(&g, *sid, idx, &mut diags);
    }
  }

  // The function each closure body becomes, numbered after the declared ones.
  let mut closures = Vec::new();
  let closure_base = func_decls.len();
  // The functions a `T: Int` declaration becomes are checked one by one, so
  // a mistake in its body would be reported once for each: it is reported
  // for the first type it comes up with, and says which type that was.
  let mut copied_at: Option<(Span, usize)> = None;
  for (i, f) in func_decls.iter().enumerate() {
    if let Some((name, ty)) = &g.sigs[i].fixed {
      let start = match copied_at {
        Some((span, start)) if span == f.name.span => start,
        _ => diags.len(),
      };
      copied_at = Some((f.name.span, start));
      let before = diags.len();
      let body = f.body.as_ref().expect("an `Int` function has a body");
      funcs.push(check_func(
        &g,
        f,
        body,
        i,
        closure_base,
        &mut closures,
        &mut diags,
      ));
      let new = diags.split_off(before);
      for mut d in new {
        if diags[start..].iter().all(|seen| seen.span != d.span) {
          d.msg += &format!(
            " (with `{name}` as `{}`, one of the types its bound stands for)",
            g.tt.name(ty)
          );
          diags.push(d);
        }
      }
      continue;
    }
    funcs.push(match &f.body {
      Some(body) => check_func(&g, f, body, i, closure_base, &mut closures, &mut diags),
      None if f.extern_sym.is_some() => extern_func(&g, f, i),
      None => prelude_func(&g, f, i),
    });
  }
  let init = if global_decls.is_empty() {
    None
  } else {
    Some(check_globals(
      &g,
      &global_decls,
      closure_base,
      &mut closures,
      &mut diags,
    ))
  };
  funcs.extend(closures);
  let init = init.map(|f| {
    funcs.push(f);
    funcs.len() - 1
  });

  // `main` may take the command-line arguments, which `os.args` makes, and
  // may return the exit status.
  let mut args_fn = None;
  let main = match g.overloads.named(&key(MAIN_PKG, "main")) {
    [(_, id), ..] => {
      let sig = &g.sigs[*id];
      let takes_args = match &sig.params[..] {
        [] => Some(false),
        [p] if !p.is_mut && p.ty == Ty::Vec(Rc::new(Ty::Str)) => Some(true),
        _ => None,
      };
      let ret_ok = matches!(sig.ret, Ty::Unit | Ty::Int(IntTy::I32));
      match takes_args {
                Some(takes) if ret_ok && sig.type_params.is_empty() => {
                    if takes {
                        let os = g.std_pkg("os");
                        args_fn = g.overloads.named(&key(os, "args")).iter().map(|&(_, f)| f).find(|&f| {
                            g.sigs[f].params.is_empty() && g.sigs[f].ret == sig.params[0].ty
                        });
                        assert!(args_fn.is_some(), "`os` declares `fn args(): Vec[String]`");
                    }
                }
                _ => diags.push(Diag::new(
                    func_decls[*id].name.span,
                    "`main` is `fn main()` or `fn main(args: Vec[String])`, and may return an `i32` exit status",
                )),
            }
      Some(*id)
    }
    [] if pkgs.test_mode => None,
    [] => {
      let start = sm.last_start();
      diags.push(Diag::new(
        Span { start, end: start },
        "no `main` function: a program starts at `fn main()`. A directory without one is a library package: test it with `pithy test`, or build the program that imports it",
      ));
      None
    }
  };

  // A test is run by `pithy test`, which calls it with nothing and expects
  // nothing back.
  let mut tests = Vec::new();
  for (i, f) in func_decls.iter().enumerate() {
    if f.test.is_none() {
      continue;
    }
    let sig = &g.sigs[i];
    if !sig.params.is_empty() || !sig.type_params.is_empty() || sig.ret != Ty::Unit {
      diags.push(Diag::new(
        f.name.span,
        "a `@test` function takes no parameters and returns nothing: `@test fn name() { ... }`",
      ));
    } else if f.is_unsafe {
      diags.push(Diag::new(
        f.name.span,
        "a test is called by `pithy test`, where no `unsafe` is written, so it cannot be an `unsafe fn`; put an `unsafe` block in its body",
      ));
    } else if f.name.name == "main" {
      diags.push(Diag::new(f.name.span, "`main` cannot be a test"));
    }
    let file = g.sm.file_index(f.name.span.start);
    if pkgs.test_file.is_none_or(|only| only == file) {
      tests.push((f.name.name.clone(), i));
    }
  }

  diags.append(&mut g.private_uses.borrow_mut());
  let names = take_names(std::mem::take(&mut g.defs));
  let result = if diags.is_empty() {
    Ok(ir::Program {
      types: g.tt,
      funcs,
      main,
      tests: pkgs.test_mode.then_some(tests),
      args_fn,
      globals: g.globals,
      statics: g.statics.into_inner(),
      init,
      option,
      overloads: g.overloads,
      key_fns: HashMap::new(),
      drops: HashMap::new(),
    })
  } else {
    diags.sort_by_key(|d| d.span.start);
    Err(diags)
  };
  (result, names)
}

/// Checks the names each file imports by name: each must be a `pub` name of
/// the package other than a variable, and the name the file uses for it must
/// mean nothing else there.
fn check_named_imports(g: &Globals, diags: &mut Vec<Diag>) {
  let declares = |k: &str| {
    g.types.contains_key(k)
      || g.trait_ids.contains_key(k)
      || g.const_ids.contains_key(k)
      || g.global_ids.contains_key(k)
      || !g.overloads.named(k).is_empty()
  };
  for scope in &g.pkgs.files {
    let mut named: Vec<(&String, &NamedImport)> = scope.named.iter().collect();
    named.sort_by_key(|(_, n)| n.local_span.start);
    for (local, n) in named {
      let name = &n.name.name;
      let k = key(n.pkg, name);
      let fns = g.overloads.named(&k);
      // `noise(p)` calls the function and `noise.f(p)` names the package,
      // but `noise.x` could also be a variant or a field.
      let only_fns = !fns.is_empty()
        && !g.types.contains_key(&k)
        && !g.trait_ids.contains_key(&k)
        && !g.const_ids.contains_key(&k);
      let problem = if g.global_ids.contains_key(&k) {
        Some(format!(
          "`{name}` is a variable, and variables are not imported by name, so that a change to one shows where it is made; write `{}.{name}`",
          n.pkg_name
        ))
      } else if !declares(&k) {
        Some(format!("package `{}` has no `{name}`", n.pkg_name))
      } else if !g.pub_keys.contains(&k) && !fns.iter().any(|(_, f)| g.pub_fns.contains(f)) {
        Some(format!(
          "`{name}` is not `pub` in package `{}`",
          g.pkgs.names[n.pkg]
        ))
      } else {
        None
      };
      if let Some(msg) = problem {
        diags.push(Diag::new(n.name.span, msg));
      }
      let clash = if declares(&key(scope.pkg, local)) {
        Some("is declared in this package as well")
      } else if declares(local) || Ty::primitive(local).is_some() {
        Some("is a name in the prelude")
      } else if scope.imports.contains_key(local) && !only_fns {
        Some("is the name of an imported package")
      } else {
        None
      };
      if let Some(what) = clash {
        diags.push(Diag::new(
          n.local_span,
          format!("`{local}` {what}; import it under another name with `as`"),
        ));
      }
    }
  }
}

/// The type parameter of `f` that `Int` or `Signed` bounds, if one does,
/// with the integer types it stands for. `Err` once a use that cannot be
/// made into one function per type is reported.
fn int_param(
  g: &Globals,
  f: &FuncDecl,
  bounds: &[Vec<usize>],
  params: &[ParamSig],
  diags: &mut Vec<Diag>,
) -> Result<Option<(usize, Vec<IntTy>)>, ()> {
  let closed = |b: &Vec<usize>| b.contains(&g.int_trait) || b.contains(&g.signed_trait);
  let Some(i) = bounds.iter().position(closed) else {
    return Ok(None);
  };
  let signed = bounds[i].contains(&g.signed_trait);
  let bound = if signed { "Signed" } else { "Int" };
  let name = &f.type_params[i].name;
  let why = if f.type_params.len() > 1 {
    Some(format!(
      "a function with a `{}: {bound}` type parameter can have no other type parameters",
      name.name
    ))
  } else if f.body.is_none() {
    Some(format!(
      "`{bound}` makes a function for each integer type from its body, and this one has none"
    ))
  } else if !matches!(params.first().map(|p| &p.ty), Some(Ty::Param(j, _)) if *j == i) {
    Some(format!(
      "`{}: {bound}` must be the type of the first parameter, which picks the integer type at a call",
      name.name
    ))
  } else {
    None
  };
  if let Some(why) = why {
    diags.push(Diag::new(name.span, why));
    return Err(());
  }
  use IntTy::*;
  let tys = if signed {
    vec![I8, I16, I32, I64]
  } else {
    vec![I8, I16, I32, I64, U8, U16, U32, U64, Usize]
  };
  Ok(Some((i, tys)))
}

fn check_func(
  g: &Globals,
  f: &FuncDecl,
  block: &Block,
  id: ir::FuncId,
  closure_base: usize,
  closures: &mut Vec<ir::Func>,
  diags: &mut Vec<Diag>,
) -> ir::Func {
  let sig = &g.sigs[id];
  let mut cx = FnCx::new(
    g,
    diags,
    &f.name.name,
    closure_base,
    closures,
    &sig.type_params,
    &sig.bounds,
    sig.ret.clone(),
  );
  cx.fixed = sig
    .fixed
    .as_ref()
    .map(|(name, ty)| (name.as_str(), ty.clone()));
  // The body of an `unsafe fn` is unsafe code throughout.
  cx.unsafe_depth = u32::from(f.is_unsafe);
  for (p, ps) in f.params.iter().zip(&sig.params) {
    let kind = if ps.is_mut {
      VarKind::MutParam
    } else {
      VarKind::Param
    };
    cx.declare(&p.name, ps.ty.clone(), kind);
  }
  let mut body = Vec::new();
  cx.push(&mut body, f.name.span, ir::StmtKind::StackCheck);
  let gives = sig.ret != Ty::Unit && sig.ret != Ty::Error;
  let tail = tail_expr(block).filter(|_| gives);
  if let Some(t) = tail {
    cx.value_tails.push(t.span);
  }
  cx.f.never = g.never_fns.contains(&id);
  cx.block(block, &mut body);
  if cx.f.never && !cx.exits(block, false) {
    let msg = format!(
      "function `{}` returns `never`, so it must not reach the end of its body; end it with a call of another `never` function, such as `os.exit`, or a loop with no way out",
      f.name.name
    );
    cx.err(f.name.span, msg);
  }
  if gives && !cx.exits(block, false) {
    let msg = format!(
      "function `{}` must return a value of type `{}` on every path",
      f.name.name,
      g.tt.name(&sig.ret)
    );
    match tail {
      Some(t) => cx.err(
        t.span,
        format!("{msg}; its last line is not its value, so write `return` in front of it"),
      ),
      None => cx.err(f.name.span, msg),
    }
  }
  ir::Func {
    name: g.display(g.pkg_at(f.name.span), &f.name.name),
    span: f.name.span,
    overloaded: g.overloads.named(&g.decl_key(&f.name)).len() > 1,
    builtin: f.in_prelude,
    type_params: sig.type_params.len(),
    type_args: Vec::new(),
    params: f.params.len(),
    ret: sig.ret.clone(),
    locals: cx.f.locals,
    body,
    map_keys: cx.f.map_keys,
    captures: None,
    boxed: false,
    spawned: false,
    parallel: false,
    caller_line: f.caller_line,
    extern_sym: None,
  }
}

/// The type of a global with none written: that of its first value. A
/// closure's type would depend on its body, which can use the other
/// globals, so a closure needs its type written. A first value that is not
/// a constant gets `Ty::Error` here, and `check_globals` reports it.
fn global_type(g: &Globals, d: &GlobalDecl, diags: &mut Vec<Diag>) -> Ty {
  if let ExprKind::Closure { .. } = &d.init.kind {
    diags.push(Diag::new(
      d.name.span,
      format!(
        "a global that holds a closure states its type: `var {}: fn(...) = ...`",
        d.name.name
      ),
    ));
    return Ty::Error;
  }
  if const_form(g, &d.init, ConstUse::Global).is_err() {
    return Ty::Error;
  }
  let mut closures = Vec::new();
  let mut cx = FnCx::new(g, diags, "globals", 0, &mut closures, &[], &[], Ty::Unit);
  cx.constant = Some(ConstUse::Global);
  let mut body = Vec::new();
  let (_, ty) = cx.expr(&d.init, None, &mut body);
  ty
}

/// The function that gives every global its first value, in the order they
/// are declared. It runs before `main`.
fn check_globals(
  g: &Globals,
  decls: &[&GlobalDecl],
  closure_base: usize,
  closures: &mut Vec<ir::Func>,
  diags: &mut Vec<Diag>,
) -> ir::Func {
  let mut cx = FnCx::new(
    g,
    diags,
    "globals",
    closure_base,
    closures,
    &[],
    &[],
    Ty::Unit,
  );
  cx.constant = Some(ConstUse::Global);
  let mut body = Vec::new();
  for (id, d) in decls.iter().enumerate() {
    if let Err(span) = const_form(g, &d.init, ConstUse::Global) {
      cx.err(
                span,
                "a global starts as a constant: a literal, a `const`, a closure or a function's name, `null()`, a struct, an enum, an array or a `Vec` of constants, or an empty `Map`; set anything else from a function",
            );
      continue;
    }
    let ty = &g.globals[id].ty;
    if *ty == Ty::Error {
      continue;
    }
    let (op, got) = cx.expr(&d.init, Some(ty), &mut body);
    cx.expect(&got, ty, d.init.span);
    cx.push(&mut body, d.init.span, ir::StmtKind::GlobalInit(id, op));
  }
  ir::Func {
    name: "globals".to_string(),
    span: Span { start: 0, end: 0 },
    overloaded: false,
    builtin: false,
    type_params: 0,
    type_args: Vec::new(),
    params: 0,
    ret: Ty::Unit,
    locals: cx.f.locals,
    body,
    map_keys: cx.f.map_keys,
    captures: None,
    boxed: false,
    spawned: false,
    parallel: false,
    caller_line: false,
    extern_sym: None,
  }
}
