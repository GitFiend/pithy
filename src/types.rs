//! Semantic types and the table of user-defined types.

use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntTy {
  I8,
  I16,
  I32,
  I64,
  U8,
  U16,
  U32,
  U64,
  Usize,
}

impl IntTy {
  pub fn bits(self) -> u32 {
    match self {
      IntTy::I8 | IntTy::U8 => 8,
      IntTy::I16 | IntTy::U16 => 16,
      IntTy::I32 | IntTy::U32 => 32,
      IntTy::I64 | IntTy::U64 | IntTy::Usize => 64,
    }
  }

  pub fn signed(self) -> bool {
    matches!(self, IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64)
  }

  pub fn min(self) -> i128 {
    if self.signed() {
      -(1i128 << (self.bits() - 1))
    } else {
      0
    }
  }

  pub fn max(self) -> i128 {
    if self.signed() {
      (1i128 << (self.bits() - 1)) - 1
    } else {
      (1i128 << self.bits()) - 1
    }
  }

  pub fn name(self) -> &'static str {
    match self {
      IntTy::I8 => "i8",
      IntTy::I16 => "i16",
      IntTy::I32 => "i32",
      IntTy::I64 => "i64",
      IntTy::U8 => "u8",
      IntTy::U16 => "u16",
      IntTy::U32 => "u32",
      IntTy::U64 => "u64",
      IntTy::Usize => "usize",
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatTy {
  F32,
  F64,
}

impl FloatTy {
  pub fn name(self) -> &'static str {
    match self {
      FloatTy::F32 => "f32",
      FloatTy::F64 => "f64",
    }
  }
}

/// `Struct` and `Enum` hold an index into the [`TypeTable`] and one type
/// argument per type parameter of the declaration.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
  Int(IntTy),
  Float(FloatTy),
  Bool,
  /// The type of a call to a function with no return type.
  Unit,
  Struct(usize, Vec<Ty>),
  Enum(usize, Vec<Ty>),
  Array(Rc<Ty>, u64),
  /// A growable array: a handle to a reference-counted buffer.
  Vec(Rc<Ty>),
  /// UTF-8 text: a handle to the same kind of buffer as a `Vec[u8]`.
  Str,
  /// A hash table from keys to values: a handle to a reference-counted table.
  Map(Rc<Ty>, Rc<Ty>),
  /// One value stored out of line: a handle to a reference-counted,
  /// copy-on-write box. The compiler keeps a field or payload in one when
  /// its type reaches the type it is part of; programs cannot name it.
  Rc(Rc<Ty>),
  /// One value that every copy of the handle reaches: a handle to a
  /// reference-counted box that also records whether it is being changed.
  Shared(Rc<Ty>),
  /// A handle to the box of a `Shared` that does not keep its value alive.
  Weak(Rc<Ty>),
  /// A box of the runtime's that several threads can reach, with an atomic
  /// count: what is behind a `thread.Chan`. Only package `thread` can name
  /// it, as `handle`, and wraps it in a struct that says what is in it.
  Handle,
  /// A function passed as an argument: a pointer to its code and one to
  /// the variables it uses from where it was written.
  Fn(Rc<FnTy>),
  /// `ptr[T]`, a C pointer to `T`: a plain value. Going through it needs
  /// `unsafe`. As the type of an `extern fn` parameter, it also takes a
  /// place lent for the call.
  Ptr(Rc<Ty>),
  /// `extern fn(A): R`, a pointer to a function with C's calling
  /// convention: a plain value. A top-level function converts to one, by
  /// way of a wrapper the compiler writes. `escaping` is always false.
  CFn(Rc<FnTy>),
  /// `extern type Name`, a C type whose size and contents are unknown.
  /// It is only ever behind a `ptr`.
  Extern(usize),
  /// `cstr`, C's `const char *`: the type of an `extern fn` parameter that
  /// takes a `String` as NUL-terminated text.
  CStr,
  /// A type parameter of the enclosing declaration, by position, with its name.
  Param(usize, Rc<str>),
  /// The type of an expression that already produced a diagnostic. The type
  /// of an expression never contains it; a hint may, where it stands for a
  /// part that is not known yet.
  Error,
}

/// The parameter types of a function type, each with whether it is `mut`,
/// and the return type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FnTy {
  pub params: Vec<(Ty, bool)>,
  pub ret: Ty,
  /// The value owns copies of what it captured, so it can be stored and
  /// returned. Otherwise it points at variables of the function that made
  /// it and is valid only during the call it was passed to.
  pub escaping: bool,
}

impl FnTy {
  /// The function type with `f` applied to each type in it.
  pub fn map(&self, f: impl Fn(&Ty) -> Ty) -> Ty {
    Ty::Fn(Rc::new(FnTy {
      params: self.params.iter().map(|(t, m)| (f(t), *m)).collect(),
      ret: f(&self.ret),
      escaping: self.escaping,
    }))
  }

  /// The C function pointer type with `f` applied to each type in it.
  pub fn map_c(&self, f: impl Fn(&Ty) -> Ty) -> Ty {
    let Ty::Fn(mapped) = self.map(f) else {
      unreachable!()
    };
    Ty::CFn(mapped)
  }

  /// The parameter types and the return type.
  pub fn parts(&self) -> impl Iterator<Item = &Ty> {
    self.params.iter().map(|(t, _)| t).chain([&self.ret])
  }
}

/// What a pointer points to, as far as its head tells: a pointer is
/// conceptually the value it reaches, so `ptr[Device]` and `ptr[Buffer]`
/// are told apart, as C's `Device *` and `Buffer *` are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pointee {
  /// A type parameter: `ptr[T]` takes any pointer.
  Any,
  Int(IntTy),
  Float(FloatTy),
  Bool,
  Extern(usize),
  Struct(usize),
  Enum(usize),
  /// Anything else, such as a `Vec` or another pointer, which are not
  /// told apart.
  Other,
}

/// The outermost shape of a type, ignoring type arguments, except that a
/// pointer has the head of what it points to. Functions that share a name
/// are told apart by the head of their first parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Head {
  Int(IntTy),
  Float(FloatTy),
  Bool,
  Str,
  Vec,
  Map,
  Rc,
  Shared,
  Weak,
  Ptr(Pointee),
  CFn,
  CStr,
  Extern(usize),
  /// Arrays of one length; there is no way to be generic over the length.
  Array(u64),
  Struct(usize),
  Enum(usize),
}

impl Ty {
  /// Whether a program declares the type, as a struct, an enum or an
  /// `extern type`, rather than the compiler having it built in.
  pub fn is_declared(&self) -> bool {
    match self {
      Ty::Struct(..) | Ty::Enum(..) | Ty::Extern(_) => true,
      Ty::Rc(inner) => inner.is_declared(),
      _ => false,
    }
  }

  /// `None` for a type parameter, which has no shape of its own.
  pub fn head(&self) -> Option<Head> {
    Some(match self {
      Ty::Int(t) => Head::Int(*t),
      Ty::Float(t) => Head::Float(*t),
      Ty::Bool => Head::Bool,
      Ty::Str => Head::Str,
      Ty::Vec(_) => Head::Vec,
      Ty::Map(..) => Head::Map,
      Ty::Rc(_) => Head::Rc,
      Ty::Shared(_) => Head::Shared,
      Ty::Weak(_) => Head::Weak,
      Ty::Ptr(inner) => Head::Ptr(match &**inner {
        Ty::Param(..) => Pointee::Any,
        Ty::Int(t) => Pointee::Int(*t),
        Ty::Float(t) => Pointee::Float(*t),
        Ty::Bool => Pointee::Bool,
        Ty::Extern(id) => Pointee::Extern(*id),
        Ty::Struct(id, _) => Pointee::Struct(*id),
        Ty::Enum(id, _) => Pointee::Enum(*id),
        _ => Pointee::Other,
      }),
      Ty::CFn(_) => Head::CFn,
      Ty::CStr => Head::CStr,
      Ty::Extern(id) => Head::Extern(*id),
      Ty::Array(_, len) => Head::Array(*len),
      Ty::Struct(id, _) => Head::Struct(*id),
      Ty::Enum(id, _) => Head::Enum(*id),
      Ty::Unit | Ty::Handle | Ty::Fn(_) | Ty::Param(..) | Ty::Error => return None,
    })
  }

  pub fn primitive(name: &str) -> Option<Ty> {
    Some(match name {
      "i8" => Ty::Int(IntTy::I8),
      "i16" => Ty::Int(IntTy::I16),
      "i32" => Ty::Int(IntTy::I32),
      "i64" => Ty::Int(IntTy::I64),
      "u8" => Ty::Int(IntTy::U8),
      "u16" => Ty::Int(IntTy::U16),
      "u32" => Ty::Int(IntTy::U32),
      "u64" => Ty::Int(IntTy::U64),
      "usize" => Ty::Int(IntTy::Usize),
      "f32" => Ty::Float(FloatTy::F32),
      "f64" => Ty::Float(FloatTy::F64),
      "bool" => Ty::Bool,
      _ => return None,
    })
  }

  /// Whether the type is, or contains, an unknown type. Only the hint passed
  /// down to an expression can contain one.
  pub fn has_error(&self) -> bool {
    self.contains(&|t| *t == Ty::Error)
  }

  /// Whether the type mentions any type parameter.
  pub fn has_params(&self) -> bool {
    self.contains(&|t| matches!(t, Ty::Param(..)))
  }

  /// Whether the type mentions type parameter `i`.
  pub fn has_param(&self, i: usize) -> bool {
    self.contains(&|t| matches!(t, Ty::Param(p, _) if *p == i))
  }

  /// Whether `test` holds for the type or for any type it is written with.
  fn contains(&self, test: &dyn Fn(&Ty) -> bool) -> bool {
    if test(self) {
      return true;
    }
    match self {
      Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().any(|t| t.contains(test)),
      Ty::Array(elem, _)
      | Ty::Vec(elem)
      | Ty::Rc(elem)
      | Ty::Shared(elem)
      | Ty::Weak(elem)
      | Ty::Ptr(elem) => elem.contains(test),
      Ty::Map(key, value) => key.contains(test) || value.contains(test),
      Ty::Fn(f) | Ty::CFn(f) => f.parts().any(|t| t.contains(test)),
      _ => false,
    }
  }

  /// `Vec[u8]`, the type a `String` converts to and from.
  pub fn bytes() -> Ty {
    Ty::Vec(Rc::new(Ty::Int(IntTy::U8)))
  }

  pub fn is_numeric(&self) -> bool {
    matches!(self, Ty::Int(_) | Ty::Float(_))
  }

  /// Replaces each type parameter with the argument at its position.
  pub fn subst(&self, args: &[Ty]) -> Ty {
    match self {
      Ty::Param(i, _) => args[*i].clone(),
      Ty::Struct(id, a) => Ty::Struct(*id, a.iter().map(|t| t.subst(args)).collect()),
      Ty::Enum(id, a) => Ty::Enum(*id, a.iter().map(|t| t.subst(args)).collect()),
      Ty::Array(elem, len) => Ty::Array(Rc::new(elem.subst(args)), *len),
      Ty::Vec(elem) => Ty::Vec(Rc::new(elem.subst(args))),
      Ty::Rc(inner) => Ty::Rc(Rc::new(inner.subst(args))),
      Ty::Shared(inner) => Ty::Shared(Rc::new(inner.subst(args))),
      Ty::Weak(inner) => Ty::Weak(Rc::new(inner.subst(args))),
      Ty::Ptr(inner) => Ty::Ptr(Rc::new(inner.subst(args))),
      Ty::Map(key, value) => Ty::Map(Rc::new(key.subst(args)), Rc::new(value.subst(args))),
      Ty::Fn(f) => f.map(|t| t.subst(args)),
      Ty::CFn(f) => f.map_c(|t| t.subst(args)),
      _ => self.clone(),
    }
  }

  /// How deeply type arguments and array elements are nested.
  pub fn depth(&self) -> usize {
    match self {
      Ty::Struct(_, args) | Ty::Enum(_, args) => 1 + args.iter().map(Ty::depth).max().unwrap_or(0),
      Ty::Array(elem, _)
      | Ty::Vec(elem)
      | Ty::Rc(elem)
      | Ty::Shared(elem)
      | Ty::Weak(elem)
      | Ty::Ptr(elem) => 1 + elem.depth(),
      Ty::Map(key, value) => 1 + key.depth().max(value.depth()),
      Ty::Fn(f) | Ty::CFn(f) => 1 + f.parts().map(Ty::depth).max().unwrap_or(0),
      _ => 0,
    }
  }
}

/// Matches a signature type against an actual type, binding the signature's
/// type parameters. Parameters inside `actual` belong to the caller and are
/// treated as ordinary types.
pub fn bind(pattern: &Ty, actual: &Ty, bindings: &mut [Option<Ty>]) -> bool {
  match (pattern, actual) {
    (Ty::Error, _) | (_, Ty::Error) => true,
    // A hint can be only partly known; such a type decides nothing.
    (Ty::Param(..), _) if actual.has_error() => true,
    // A type parameter stands for the type of a value, and a function that
    // returns nothing gives none.
    (Ty::Param(..), Ty::Unit) => false,
    (Ty::Param(i, _), _) => match &bindings[*i] {
      Some(bound) => bound == actual,
      None => {
        bindings[*i] = Some(actual.clone());
        true
      }
    },
    (Ty::Struct(p, pargs), Ty::Struct(a, aargs)) | (Ty::Enum(p, pargs), Ty::Enum(a, aargs)) => {
      p == a && pargs.iter().zip(aargs).all(|(x, y)| bind(x, y, bindings))
    }
    (Ty::Array(pelem, plen), Ty::Array(aelem, alen)) => {
      plen == alen && bind(pelem, aelem, bindings)
    }
    (Ty::Vec(pelem), Ty::Vec(aelem))
    | (Ty::Rc(pelem), Ty::Rc(aelem))
    | (Ty::Shared(pelem), Ty::Shared(aelem))
    | (Ty::Weak(pelem), Ty::Weak(aelem))
    | (Ty::Ptr(pelem), Ty::Ptr(aelem)) => bind(pelem, aelem, bindings),
    (Ty::Map(pkey, pvalue), Ty::Map(akey, avalue)) => {
      bind(pkey, akey, bindings) && bind(pvalue, avalue, bindings)
    }
    (Ty::Fn(p), Ty::Fn(a)) | (Ty::CFn(p), Ty::CFn(a)) => {
      p.escaping == a.escaping
        && p.params.len() == a.params.len()
        && p
          .params
          .iter()
          .zip(&a.params)
          .all(|((x, xm), (y, ym))| xm == ym && bind(x, y, bindings))
        && bind(&p.ret, &a.ret, bindings)
    }
    _ => pattern == actual,
  }
}

/// The type arguments with which a function of `type_params` type parameters
/// has exactly the wanted parameter and return types, if there are any.
pub fn instantiate<'a>(
  type_params: usize,
  params: impl ExactSizeIterator<Item = &'a Ty>,
  ret: &Ty,
  want_params: &[Ty],
  want_ret: &Ty,
) -> Option<Vec<Ty>> {
  if params.len() != want_params.len() {
    return None;
  }
  let mut bindings = vec![None; type_params];
  let fits = params
    .zip(want_params)
    .all(|(have, want)| bind(have, want, &mut bindings));
  if !fits || !bind(ret, want_ret, &mut bindings) {
    return None;
  }
  bindings.into_iter().collect()
}

/// Every function by name. Functions may share a name when some call can
/// tell them apart: by the number of parameters, or by the type of one of
/// them. A function with no parameters, or whose first parameter is a type
/// parameter, has no head.
#[derive(Default)]
pub struct Overloads {
  by_name: HashMap<String, Vec<(Option<Head>, usize)>>,
}

impl Overloads {
  pub fn add(&mut self, name: &str, head: Option<Head>, id: usize) {
    self
      .by_name
      .entry(name.to_string())
      .or_default()
      .push((head, id));
  }

  pub fn named(&self, name: &str) -> &[(Option<Head>, usize)] {
    self.by_name.get(name).map_or(&[], Vec::as_slice)
  }

  /// The function of this name for a type in its own package, or else in
  /// the prelude: the one a bound reaches, and the `drop`, `eq` and `hash`
  /// that the compiler calls.
  pub fn find_for(
    &self,
    tt: &TypeTable,
    name: &str,
    first: &Ty,
    pick: &mut dyn FnMut(&[usize]) -> Option<usize>,
  ) -> Option<usize> {
    let pkg = tt.pkg_of(first);
    self.find(&key(pkg, name), first, pick).or_else(|| {
      (pkg != PRELUDE_PKG)
        .then(|| self.find(name, first, pick))
        .flatten()
    })
  }

  /// The function of this name that takes a first argument of type
  /// `first`, as `pick` chooses it from those that do, by the rest of
  /// their parameters. They come in tiers, each tried only if `pick` finds
  /// nothing in the ones before it: those for the type itself, then those
  /// for any pointer, if it is one, then those with a type parameter
  /// first.
  pub fn find(
    &self,
    name: &str,
    first: &Ty,
    pick: &mut dyn FnMut(&[usize]) -> Option<usize>,
  ) -> Option<usize> {
    let fns = self.named(name);
    let head = first.head();
    let tier = |keep: &dyn Fn(Option<Head>) -> bool| -> Vec<usize> {
      fns
        .iter()
        .filter(|(h, _)| keep(*h))
        .map(|(_, id)| *id)
        .collect()
    };
    let is_ptr = matches!(head, Some(Head::Ptr(_)));
    let tiers = [
      tier(&|h| h.is_some() && h == head),
      // A `ptr[T]` takes any pointer.
      tier(&|h| is_ptr && h == Some(Head::Ptr(Pointee::Any))),
      tier(&|h| h.is_none()),
    ];
    tiers.iter().filter(|t| !t.is_empty()).find_map(|t| pick(t))
  }
}

/// The parameters of a declaration as types, for use inside that declaration.
pub fn own_params(names: &[String]) -> Vec<Ty> {
  names
    .iter()
    .enumerate()
    .map(|(i, n)| Ty::Param(i, Rc::from(n.as_str())))
    .collect()
}

/// Field and payload types may mention the declaration's type parameters.
pub struct StructDef {
  /// The name as diagnostics show it: after its package's name, unless
  /// that is the prelude or the main package.
  pub name: String,
  /// The package that declares it, where its methods are.
  pub pkg: usize,
  pub params: Vec<String>,
  pub fields: Vec<(String, Ty)>,
  /// Whether each field is `pub`, in the order of `fields`.
  pub field_pubs: Vec<bool>,
  /// `@packed`: C lays the fields out with no padding.
  pub packed: bool,
  /// `@union`: a C `union`, whose fields all start at offset 0 and share
  /// its bytes. Only one holds a value, and nothing records which.
  pub union: bool,
  /// `@align(n)` on the struct, which raises its alignment to `n` bytes.
  pub align: Option<u64>,
  /// `@align(n)` on each field, in the order of `fields`.
  pub field_aligns: Vec<Option<u64>>,
}

pub struct VariantDef {
  pub name: String,
  pub payload: Vec<Ty>,
}

pub struct EnumDef {
  pub name: String,
  pub pkg: usize,
  pub params: Vec<String>,
  pub variants: Vec<VariantDef>,
}

/// Where C puts values of a type: its size and alignment in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
  pub size: u64,
  pub align: u64,
}

#[derive(Default)]
pub struct TypeTable {
  pub structs: Vec<StructDef>,
  pub enums: Vec<EnumDef>,
  /// The name of each `extern type`, and the package of each.
  pub externs: Vec<String>,
  pub extern_pkgs: Vec<usize>,
  /// The standard library's packages `vec`, `string` and `map`, which hold
  /// the functions of `Vec`, `String` and `Map`.
  pub vec_pkg: usize,
  pub string_pkg: usize,
  pub map_pkg: usize,
}

/// The package of the prelude, whose names every package sees.
pub const PRELUDE_PKG: usize = 0;

/// The key a package's declaration of `name` is kept under. The prelude's
/// names are kept as they are.
pub fn key(pkg: usize, name: &str) -> String {
  if pkg == PRELUDE_PKG {
    name.to_string()
  } else {
    format!("{pkg}:{name}")
  }
}

impl TypeTable {
  /// The package that declares a type, where its methods, and the
  /// functions that meet a bound for it, are. `Vec`, `String` and `Map`
  /// have a package of the standard library each, and the other built-in
  /// types are the prelude's.
  pub fn pkg_of(&self, ty: &Ty) -> usize {
    match ty {
      Ty::Struct(id, _) => self.structs[*id].pkg,
      Ty::Enum(id, _) => self.enums[*id].pkg,
      Ty::Extern(id) => self.extern_pkgs[*id],
      // A pointer is conceptually what it reaches, so `ptr[Device]` has
      // the functions of package `wgpu`, and `ptr[u8]` the prelude's.
      Ty::Rc(inner) | Ty::Ptr(inner) => self.pkg_of(inner),
      Ty::Vec(_) => self.vec_pkg,
      Ty::Str => self.string_pkg,
      Ty::Map(..) => self.map_pkg,
      _ => PRELUDE_PKG,
    }
  }
}

impl TypeTable {
  /// The type as written in source, for diagnostics.
  pub fn name(&self, ty: &Ty) -> String {
    let generic = |name: &str, args: &[Ty]| {
      if args.is_empty() {
        name.to_string()
      } else {
        let args: Vec<String> = args.iter().map(|a| self.name(a)).collect();
        format!("{name}[{}]", args.join(", "))
      }
    };
    match ty {
      Ty::Int(t) => t.name().to_string(),
      Ty::Float(t) => t.name().to_string(),
      Ty::Bool => "bool".to_string(),
      Ty::Unit => "no value".to_string(),
      Ty::Struct(i, args) => generic(&self.structs[*i].name, args),
      Ty::Enum(i, args) => generic(&self.enums[*i].name, args),
      Ty::Array(elem, len) => format!("[{}; {}]", self.name(elem), len),
      Ty::Vec(elem) => format!("Vec[{}]", self.name(elem)),
      // The box of a field through which a type reaches itself,
      // which the program never sees.
      Ty::Rc(inner) => self.name(inner),
      Ty::Shared(inner) => format!("Shared[{}]", self.name(inner)),
      Ty::Weak(inner) => format!("Weak[{}]", self.name(inner)),
      Ty::Ptr(inner) => format!("ptr[{}]", self.name(inner)),
      Ty::CStr => "cstr".to_string(),
      Ty::Handle => "handle".to_string(),
      Ty::Extern(id) => self.externs[*id].clone(),
      Ty::Map(key, value) => format!("Map[{}, {}]", self.name(key), self.name(value)),
      Ty::Str => "String".to_string(),
      Ty::Fn(f) => {
        let params: Vec<String> = f
          .params
          .iter()
          .map(|(t, m)| format!("{}{}", if *m { "mut " } else { "" }, self.name(t)))
          .collect();
        let ret = if f.ret == Ty::Unit {
          String::new()
        } else {
          format!(": {}", self.name(&f.ret))
        };
        format!(
          "{}fn({}){ret}",
          if f.escaping { "escaping " } else { "" },
          params.join(", ")
        )
      }
      Ty::CFn(f) => format!("extern {}", self.name(&f.map(|t| t.clone()))),
      Ty::Param(_, name) => name.to_string(),
      Ty::Error => "<error>".to_string(),
    }
  }

  /// Whether a value of the type holds a heap handle, so that copying it
  /// must retain and dropping it must release.
  pub fn managed(&self, ty: &Ty) -> bool {
    match ty {
      Ty::Vec(_) | Ty::Str | Ty::Map(..) | Ty::Rc(_) | Ty::Shared(_) | Ty::Weak(_) | Ty::Handle => {
        true
      }
      Ty::Fn(f) => f.escaping,
      Ty::Array(elem, _) => self.managed(elem),
      Ty::Struct(..) | Ty::Enum(..) => self.members(ty).iter().any(|m| self.managed(m)),
      _ => false,
    }
  }

  /// The size and alignment in bytes of plain data, as C lays it out on the
  /// 64-bit targets the compiler supports, with what `@packed` and
  /// `@align(n)` ask of the C compiler. `None` for a type C cannot see,
  /// whose layout belongs to the compiler.
  pub fn layout(&self, ty: &Ty) -> Option<Layout> {
    let scalar = |n: u64| Some(Layout { size: n, align: n });
    match ty {
      Ty::Int(t) => scalar(u64::from(t.bits() / 8)),
      Ty::Float(FloatTy::F32) => scalar(4),
      Ty::Float(FloatTy::F64) => scalar(8),
      Ty::Bool => scalar(1),
      Ty::Ptr(_) | Ty::CFn(_) => scalar(8),
      Ty::Array(elem, n) => {
        let e = self.layout(elem)?;
        Some(Layout {
          size: e.size * n,
          align: e.align,
        })
      }
      Ty::Struct(..) => self.struct_layout(ty).map(|(_, layout)| layout),
      _ => None,
    }
  }

  /// The offset of each field of a struct of plain data, and its layout.
  /// A field is aligned to its type's alignment, or to 1 in a `@packed`
  /// struct, raised to its `@align(n)`; the struct to the largest of these
  /// and its own `@align(n)`, with its size rounded up to that, as GCC and
  /// Clang do.
  pub fn struct_layout(&self, ty: &Ty) -> Option<(Vec<u64>, Layout)> {
    let Ty::Struct(id, args) = ty else {
      return None;
    };
    let def = &self.structs[*id];
    // C has no struct without fields.
    if def.fields.is_empty() {
      return None;
    }
    let mut offsets = Vec::new();
    let mut end: u64 = 0;
    let mut align = def.align.unwrap_or(1);
    for ((_, fty), field_align) in def.fields.iter().zip(&def.field_aligns) {
      let f = self.layout(&fty.subst(args))?;
      let base = if def.packed { 1 } else { f.align };
      let a = base.max(field_align.unwrap_or(1));
      if def.union {
        offsets.push(0);
        end = end.max(f.size);
      } else {
        let offset = end.next_multiple_of(a);
        offsets.push(offset);
        end = offset + f.size;
      }
      align = align.max(a);
    }
    Some((
      offsets,
      Layout {
        size: end.next_multiple_of(align),
        align,
      },
    ))
  }

  /// The types stored inline in a struct or enum type. A `Vec`, a `String`,
  /// a `Map`, an `Rc` or a `Shared` stores its contents out of line, so it has none.
  pub fn members(&self, ty: &Ty) -> Vec<Ty> {
    match ty {
      Ty::Struct(id, args) => self.structs[*id]
        .fields
        .iter()
        .map(|(_, t)| t.subst(args))
        .collect(),
      Ty::Enum(id, args) => self.enums[*id]
        .variants
        .iter()
        .flat_map(|v| &v.payload)
        .map(|t| t.subst(args))
        .collect(),
      _ => Vec::new(),
    }
  }
}
