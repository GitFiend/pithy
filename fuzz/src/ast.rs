//! The programs the fuzzer makes, and how they are written as Pithy.
//!
//! Every variable has an id of its own in the whole program.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum IntTy {
  I64,
  I32,
  I8,
  U32,
  U8,
}

impl IntTy {
  pub fn name(self) -> &'static str {
    match self {
      IntTy::I64 => "i64",
      IntTy::I32 => "i32",
      IntTy::I8 => "i8",
      IntTy::U32 => "u32",
      IntTy::U8 => "u8",
    }
  }

  pub fn bits(self) -> i128 {
    match self {
      IntTy::I64 => 64,
      IntTy::I32 | IntTy::U32 => 32,
      IntTy::I8 | IntTy::U8 => 8,
    }
  }

  /// The number with its low bits kept, as this type reads them.
  pub fn wrap(self, n: i128) -> i64 {
    match self {
      IntTy::I64 => n as i64,
      IntTy::I32 => n as i32 as i64,
      IntTy::I8 => n as i8 as i64,
      IntTy::U32 => n as u32 as i64,
      IntTy::U8 => n as u8 as i64,
    }
  }

  pub const ALL: [IntTy; 5] = [IntTy::I64, IntTy::I32, IntTy::I8, IntTy::U32, IntTy::U8];

  pub fn least(self) -> i64 {
    match self {
      IntTy::U32 | IntTy::U8 => 0,
      signed => (-1i128 << (signed.bits() - 1)) as i64,
    }
  }

  pub fn most(self) -> i64 {
    match self {
      IntTy::U32 | IntTy::U8 => ((1i128 << self.bits()) - 1) as i64,
      signed => ((1i128 << (signed.bits() - 1)) - 1) as i64,
    }
  }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum FloatTy {
  F32,
  F64,
}

impl FloatTy {
  pub const ALL: [FloatTy; 2] = [FloatTy::F32, FloatTy::F64];

  fn name(self) -> &'static str {
    match self {
      FloatTy::F32 => "f32",
      FloatTy::F64 => "f64",
    }
  }

  /// The nearest value of the type.
  pub fn round(self, x: f64) -> f64 {
    match self {
      FloatTy::F32 => x as f32 as f64,
      FloatTy::F64 => x,
    }
  }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Ty {
  Float(FloatTy),
  Int(IntTy),
  Bool,
  Str,
  Struct(usize),
  Vec(Box<Ty>),
  Opt(Box<Ty>),
  Map(Box<Ty>, Box<Ty>),
  Enum(usize),
  Shared(Box<Ty>),
  Weak(Box<Ty>),
  /// The parameters, each with whether it is `mut`, and the return type.
  Fn(Vec<(Ty, bool)>, Option<Box<Ty>>),
  /// A type parameter. Each has a number of its own in the whole program.
  Param(usize),
}

pub const I64: Ty = Ty::Int(IntTy::I64);

impl Ty {
  pub fn vec(elem: Ty) -> Ty {
    Ty::Vec(Box::new(elem))
  }

  pub fn opt(value: Ty) -> Ty {
    Ty::Opt(Box::new(value))
  }

  fn name(&self, p: &Program) -> String {
    match self {
      Ty::Int(t) => t.name().to_string(),
      Ty::Float(t) => t.name().to_string(),
      Ty::Bool => "bool".to_string(),
      Ty::Str => "String".to_string(),
      Ty::Struct(s) => p.generic_name("S", *s, &p.struct_args),
      Ty::Vec(t) => format!("Vec[{}]", t.name(p)),
      Ty::Opt(t) => format!("Option[{}]", t.name(p)),
      Ty::Map(k, v) => format!("Map[{}, {}]", k.name(p), v.name(p)),
      Ty::Enum(e) => p.generic_name("E", *e, &p.enum_args),
      Ty::Param(t) => format!("T{t}"),
      Ty::Shared(t) => format!("Shared[{}]", t.name(p)),
      Ty::Weak(t) => format!("Weak[{}]", t.name(p)),
      Ty::Fn(params, ret) => {
        let params: Vec<String> = (params.iter())
          .map(|(t, is_mut)| format!("{}{}", if *is_mut { "mut " } else { "" }, t.of_param(p)))
          .collect();
        let ret = ret
          .as_ref()
          .map_or(String::new(), |t| format!(": {}", t.name(p)));
        format!("fn({}){ret}", params.join(", "))
      }
    }
  }

  /// As the type of a parameter that can store what it is given.
  fn of_param(&self, p: &Program) -> String {
    let word = if matches!(self, Ty::Fn(..)) {
      "escaping "
    } else {
      ""
    };
    word.to_string() + &self.name(p)
  }

  /// Whether `<` and `sort` work on it. Of these a float has only `<`.
  pub fn ordered(&self, p: &Program) -> bool {
    match self {
      Ty::Int(_) | Ty::Bool | Ty::Str => true,
      Ty::Vec(t) => t.ordered(p),
      Ty::Param(t) => p.generics[*t].bound == Bound::Int,
      Ty::Float(_)
      | Ty::Struct(_)
      | Ty::Opt(_)
      | Ty::Map(..)
      | Ty::Enum(_)
      | Ty::Shared(_)
      | Ty::Weak(_)
      | Ty::Fn(..) => false,
    }
  }

  /// Adds the structs and enums the type names, and those they name.
  fn declared(&self, program: &Program, into: &mut BTreeSet<Decl>) {
    match self {
      Ty::Struct(s) => {
        let (of, args) = program.struct_made(*s);
        args.iter().for_each(|t| t.declared(program, into));
        if into.insert(Decl::Struct(of)) {
          for f in &program.structs[of] {
            f.declared(program, into);
          }
        }
      }
      Ty::Enum(e) => {
        let (of, args) = program.enum_made(*e);
        args.iter().for_each(|t| t.declared(program, into));
        if into.insert(Decl::Enum(of)) {
          for t in program.enums[of].iter().flatten() {
            t.declared(program, into);
          }
        }
      }
      _ => self
        .inside()
        .into_iter()
        .for_each(|t| t.declared(program, into)),
    }
  }

  /// The types it is made of, but not those a struct or an enum has inside.
  fn inside(&self) -> Vec<&Ty> {
    match self {
      Ty::Vec(t) | Ty::Opt(t) | Ty::Shared(t) | Ty::Weak(t) => vec![t],
      Ty::Map(k, v) => vec![k, v],
      Ty::Fn(params, ret) => params
        .iter()
        .map(|(t, _)| t)
        .chain(ret.as_deref())
        .collect(),
      Ty::Int(_)
      | Ty::Float(_)
      | Ty::Bool
      | Ty::Str
      | Ty::Struct(_)
      | Ty::Enum(_)
      | Ty::Param(_) => vec![],
    }
  }

  /// Whether its text needs a function of the program's: the `str` of a `Map`
  /// shows its order, which the language leaves open, and a `Shared`, a `Weak`
  /// and a function have none. A struct or an enum has a `str` of its own, but
  /// not a generic one.
  pub fn needs_show(&self, p: &Program) -> bool {
    match self {
      Ty::Map(..) | Ty::Shared(_) | Ty::Weak(_) | Ty::Fn(..) => true,
      Ty::Vec(t) | Ty::Opt(t) => t.needs_show(p),
      Ty::Struct(s) => p.struct_args.contains_key(s),
      Ty::Enum(e) => p.enum_args.contains_key(e),
      Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str | Ty::Param(_) => false,
    }
  }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Decl {
  Struct(usize),
  Enum(usize),
}

pub type Var = usize;
pub type Block = Vec<Stmt>;

#[derive(Clone, Default)]
pub struct Program {
  /// The types of each struct's fields.
  pub structs: Vec<Vec<Ty>>,
  /// The types each variant of each enum holds. The first holds nothing, so
  /// that an enum can contain itself in the others.
  pub enums: Vec<Vec<Vec<Ty>>>,
  /// The type of each variable.
  pub vars: Vec<Ty>,
  /// Each calls those before it, and in a recursion itself and the next. The
  /// last is `main`.
  pub funcs: Vec<Func>,
  /// The parameters whose type is a plain `fn(...)`: what they are given is
  /// lent, and a closure written there uses the variables around it directly.
  pub lent: BTreeSet<Var>,
  /// The structs with a `drop`, which prints. A value of one is only ever in
  /// a `Shared`.
  pub drops: BTreeSet<usize>,
  /// Whether it can show when a box is freed, with a `drop` or a `Weak`.
  pub timed: bool,
  /// The structs that are generic, with their parameters, and those that are
  /// one of these with other types for them. Each has its fields in `structs`
  /// like any other, so only what writes the program has to know.
  pub struct_args: Made,
  pub enum_args: Made,
  /// The type parameters.
  pub generics: Vec<Generic>,
  /// The variables outside any function, with their first values.
  pub globals: BTreeMap<Var, Expr>,
  /// How it is split over packages, or 0 for a program in one file.
  pub layout: u64,
}

/// The generic struct or enum that each is made from, and its types.
pub type Made = BTreeMap<usize, (usize, Vec<Ty>)>;

#[derive(Clone)]
pub struct Generic {
  /// The function's parameter that has this type. There always is one, so
  /// that there is a value of it to use. Not for a struct's or an enum's.
  pub value: Option<Var>,
  pub bound: Bound,
}

/// What a type parameter's type can do.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bound {
  Nothing,
  /// `str` and `==`.
  Shown,
  /// These, and `hash`, so that it can be the key of a `Map`.
  Key,
  /// All that an integer can. The compiler has a copy of the function for
  /// each integer type, which its first argument picks.
  Int,
}

#[derive(Clone)]
pub struct Func {
  /// The type parameters.
  pub generics: Vec<usize>,
  /// Each with whether it is `mut`.
  pub params: Vec<(Var, bool)>,
  pub ret: Option<Ty>,
  pub body: Block,
}

/// A variable, or a part of one.
#[derive(Clone)]
pub struct Place {
  pub var: Var,
  pub steps: Vec<Step>,
}

#[derive(Clone)]
pub enum Step {
  Field(usize),
  Index(Expr),
  /// `m[key]`
  Key(Expr),
  /// `m[key else fallback]`
  KeyOr(Expr, Expr),
  /// The value of a `Shared`.
  Value,
}

#[derive(Clone)]
pub struct Expr {
  pub ty: Ty,
  pub kind: ExprKind,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
  Add,
  Sub,
  Mul,
  Div,
  Rem,
  WrapAdd,
  WrapSub,
  WrapMul,
  And,
  Or,
  Xor,
  Shl,
  Shr,
}

impl Op {
  fn text(self) -> &'static str {
    match self {
      Op::Add => "+",
      Op::Sub => "-",
      Op::Mul => "*",
      Op::Div => "/",
      Op::Rem => "%",
      Op::WrapAdd => "+%",
      Op::WrapSub => "-%",
      Op::WrapMul => "*%",
      Op::And => "&",
      Op::Or => "|",
      Op::Xor => "^",
      Op::Shl => "<<",
      Op::Shr => ">>",
    }
  }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmp {
  Eq,
  Ne,
  Lt,
  Le,
}

#[derive(Clone)]
pub enum ExprKind {
  Int(i64),
  /// A finite one, which its type has.
  Float(f64),
  Bool(bool),
  Str(String),
  Place(Place),
  /// On numbers, and `Add` on `String`s.
  Bin(Op, Box<Expr>, Box<Expr>),
  Cmp(Cmp, Box<Expr>, Box<Expr>),
  /// `&&`, or `||` when false.
  Logic(bool, Box<Expr>, Box<Expr>),
  Not(Box<Expr>),
  Cast(Box<Expr>),
  Struct(Vec<Expr>),
  Vec(Vec<Expr>),
  Repeat(Box<Expr>, Box<Expr>),
  Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
  /// The same with the two ends in a `Range`: `v[(a..b)]`.
  ByRange(Box<Expr>, Box<Expr>, Box<Expr>),
  /// An element of a value that is not a place.
  Index(Box<Expr>, Box<Expr>),
  Len(Box<Expr>),
  ToStr(Box<Expr>),
  Contains(Box<Expr>, Box<Expr>),
  Find(Box<Expr>, Box<Expr>),
  UnwrapOr(Box<Expr>, Box<Expr>),
  None,
  Some(Box<Expr>),
  If(Box<Expr>, Box<Expr>, Box<Expr>),
  Call(usize, Vec<Arg>),
  Map(Vec<(Expr, Expr)>),
  Get(Box<Expr>, Box<Expr>),
  Has(Box<Expr>, Box<Expr>),
  Enum(usize, Vec<Expr>),
  Shared(Box<Expr>),
  /// A struct with a `drop`, and a number that the `drop` prints.
  Resource(usize, Vec<Expr>),
  Weak(Box<Expr>),
  Upgrade(Box<Expr>),
  /// A closure. Its body is one statement on the same line, unless it is
  /// all that a `Let` or an `Assign` stores.
  Fn(Vec<(Var, bool)>, Block),
  /// A closure that only gives the simplest value of its return type, and
  /// the variables that uses, where the type has a type parameter.
  Plain(Vec<Expr>),
  /// The last expression, whose type only values of these type parameters
  /// give away, as an empty `Vec` of one.
  Of(Vec<Expr>, Box<Expr>),
  /// Calls the function in a variable or a field.
  CallFn(Place, Vec<Arg>),
  /// What `math` has by a name: `math.name(a, b)`, or `a.name(b)` when true.
  /// Without arguments it can be a constant.
  Math(&'static str, bool, Vec<Expr>),
}

/// The functions of `math` with arguments that a program calls. Others, such as `sin`, can
/// differ in the last digit from one C library to the next.
pub const MATH: [&str; 16] = [
  "sqrt",
  "floor",
  "ceil",
  "round",
  "trunc",
  "abs",
  "min",
  "max",
  "is_nan",
  "is_finite",
  "checked_add",
  "checked_sub",
  "checked_mul",
  "checked_div",
  "checked_rem",
  "checked_neg",
];

#[derive(Clone)]
pub enum Arg {
  Value(Expr),
  Mut(Place),
}

#[derive(Clone)]
pub struct Stmt {
  /// Its own in the whole program, to find its line by.
  pub id: usize,
  pub kind: StmtKind,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum VecOp {
  Push,
  Append,
  Insert,
  Overwrite,
  Truncate,
  Swap,
  Reverse,
  Sort,
  Clear,
}

#[derive(Clone)]
pub enum StmtKind {
  Let {
    var: Var,
    mutable: bool,
    typed: bool,
    init: Expr,
  },
  /// `let var = place.remove(at)`, from a `Vec` or a `Map`, or `.pop()`.
  Take {
    var: Var,
    place: Place,
    at: Option<Expr>,
  },
  /// `let var = over.map(fn(param) { body })`, or one of the others in
  /// `How`. The body ends in a `Yield`.
  Closure {
    var: Var,
    how: How,
    over: Expr,
    param: Var,
    body: Block,
  },
  Do(Expr),
  Print(Expr),
  Assign(Place, Option<Op>, Expr),
  Vec(VecOp, Place, Vec<Expr>),
  If(Expr, Block, Block),
  /// `if let Option.Some(var) = value`
  IfLet(Var, Expr, Block, Block),
  /// `if mut Option.Some(var) = place`
  IfMut(Var, Place, Block, Block),
  Range(Var, Expr, Expr, Block),
  Each(Option<Var>, Var, Expr, Block),
  EachMut(Option<Var>, Var, Place, Block),
  /// `while var < end { body; var += step }`, or `<=`.
  While {
    var: Var,
    inclusive: bool,
    end: Expr,
    step: i64,
    body: Block,
  },
  /// The keys of a `Map`, sorted, since their order is not specified.
  Keys(Var, Expr),
  /// `for key, value in map`, whose body does the same in any order.
  EachMap(Var, Var, Expr, Block),
  /// `for key, mut value in map`, likewise.
  EachMapMut(Var, Var, Place, Block),
  /// The block is for the variants with no arm, if there are any.
  Match(Expr, Vec<Arm>, Option<Block>),
  /// `match mut`
  MatchMut(Place, Vec<Arm>, Option<Block>),
  Block(Block),
  Break,
  Continue,
  Return(Option<Expr>),
  /// The `return` of a closure.
  Yield(Expr),
  /// `place.par_each(fn(index, mut var) { body })`
  ParEach(Var, Var, Place, Block),
  /// Starts a thread whose result the variable gets at the `Join`. The body
  /// ends in a `Yield`.
  Spawn(Var, Block),
  Join(Var),
  /// A thread that goes through `over` and sends what `make` ends with, and a
  /// loop that receives each as `var`. With `queued`, the thread ends before
  /// the loop starts.
  Pipe {
    queued: bool,
    over: Expr,
    param: Var,
    make: Block,
    var: Var,
    body: Block,
  },
  /// A line that does not compile: see `breaks.rs`.
  Wrong(String),
}

/// What a closure is given to.
#[derive(Clone, Copy, PartialEq)]
pub enum How {
  Map,
  Filter,
  ParMap,
}

#[derive(Clone)]
pub struct Arm {
  pub variant: usize,
  /// The names for what the variant holds, with `_` for `None`.
  pub vars: Vec<Option<Var>>,
  pub body: Block,
}

impl Place {
  pub fn var(var: Var) -> Place {
    Place {
      var,
      steps: Vec::new(),
    }
  }

  fn exprs(&mut self) -> impl Iterator<Item = &mut Expr> {
    self.steps.iter_mut().flat_map(|s| match s {
      Step::Index(e) | Step::Key(e) => vec![e],
      Step::KeyOr(k, e) => vec![k, e],
      Step::Field(_) | Step::Value => vec![],
    })
  }

  /// Whether it is inside a `Shared` box.
  fn boxed(&self) -> bool {
    self.steps.iter().any(|s| matches!(s, Step::Value))
  }
}

fn arg_exprs(args: &mut [Arg]) -> impl Iterator<Item = &mut Expr> {
  args.iter_mut().flat_map(|arg| match arg {
    Arg::Value(e) => vec![e],
    Arg::Mut(p) => p.exprs().collect(),
  })
}

impl Expr {
  pub fn new(ty: Ty, kind: ExprKind) -> Expr {
    Expr { ty, kind }
  }

  pub fn int(n: i64) -> Expr {
    Expr::new(I64, ExprKind::Int(n))
  }

  /// The expressions right inside it, without those in a closure's body.
  pub fn children(&mut self) -> Vec<&mut Expr> {
    use ExprKind::*;
    match &mut self.kind {
      Int(_) | Float(_) | Bool(_) | Str(_) | None | Fn(..) => vec![],
      Plain(values) => values.iter_mut().collect(),
      Of(values, a) => values.iter_mut().chain([&mut **a]).collect(),
      Place(p) => p.exprs().collect(),
      Not(a) | Cast(a) | Len(a) | ToStr(a) | Some(a) | Shared(a) | Weak(a) | Upgrade(a) => {
        vec![a]
      }
      Bin(_, a, b)
      | Cmp(_, a, b)
      | Logic(_, a, b)
      | Repeat(a, b)
      | Index(a, b)
      | Contains(a, b)
      | Find(a, b)
      | UnwrapOr(a, b)
      | Get(a, b)
      | Has(a, b) => vec![a, b],
      Map(entries) => entries.iter_mut().flat_map(|(k, v)| [k, v]).collect(),
      Slice(a, from, to) => std::iter::once(a)
        .chain(from)
        .chain(to)
        .map(|e| &mut **e)
        .collect(),
      If(a, b, c) | ByRange(a, b, c) => vec![a, b, c],
      Struct(items) | Vec(items) | Enum(_, items) | Resource(_, items) | Math(_, _, items) => {
        items.iter_mut().collect()
      }
      Call(_, args) => arg_exprs(args).collect(),
      CallFn(p, args) => p.exprs().chain(arg_exprs(args)).collect(),
    }
  }

  /// The bodies of the closures in it, but not those inside them.
  fn bodies<'a>(&'a mut self, out: &mut Vec<&'a mut Block>) {
    if matches!(self.kind, ExprKind::Fn(..)) {
      if let ExprKind::Fn(_, body) = &mut self.kind {
        out.push(body);
      }
    } else {
      for e in self.children() {
        e.bodies(out);
      }
    }
  }

  /// The places it names itself, not in an expression inside it.
  fn places(&self) -> Vec<&Place> {
    let muts = |args| {
      <[Arg]>::iter(args).filter_map(|a| match a {
        Arg::Mut(p) => Some(p),
        Arg::Value(_) => None,
      })
    };
    match &self.kind {
      ExprKind::Place(p) => vec![p],
      ExprKind::Call(_, args) => muts(args).collect(),
      ExprKind::CallFn(p, args) => [p].into_iter().chain(muts(args)).collect(),
      _ => vec![],
    }
  }
}

impl Stmt {
  /// The expressions of the statement itself, not those in its blocks.
  pub fn exprs(&mut self) -> Vec<&mut Expr> {
    match &mut self.kind {
      StmtKind::Let { init: e, .. }
      | StmtKind::Closure { over: e, .. }
      | StmtKind::Do(e)
      | StmtKind::Print(e)
      | StmtKind::If(e, ..)
      | StmtKind::IfLet(_, e, ..)
      | StmtKind::Each(_, _, e, _)
      | StmtKind::While { end: e, .. }
      | StmtKind::Keys(_, e)
      | StmtKind::EachMap(_, _, e, _)
      | StmtKind::Match(e, ..)
      | StmtKind::Pipe { over: e, .. }
      | StmtKind::Yield(e) => vec![e],
      StmtKind::Take { place, at, .. } => place.exprs().chain(at).collect(),
      StmtKind::Assign(p, _, e) => p.exprs().chain([e]).collect(),
      StmtKind::Vec(_, p, args) => p.exprs().chain(args).collect(),
      StmtKind::IfMut(_, p, ..)
      | StmtKind::EachMut(_, _, p, _)
      | StmtKind::EachMapMut(_, _, p, _)
      | StmtKind::ParEach(_, _, p, _)
      | StmtKind::MatchMut(p, ..) => p.exprs().collect(),
      StmtKind::Range(_, a, b, _) => vec![a, b],
      StmtKind::Return(e) => e.iter_mut().collect(),
      StmtKind::Block(_)
      | StmtKind::Spawn(..)
      | StmtKind::Join(_)
      | StmtKind::Wrong(_)
      | StmtKind::Break
      | StmtKind::Continue => vec![],
    }
  }

  pub fn blocks(&mut self) -> Vec<&mut Block> {
    match &mut self.kind {
      StmtKind::Closure { body, .. }
      | StmtKind::Range(.., body)
      | StmtKind::Each(.., body)
      | StmtKind::EachMut(.., body)
      | StmtKind::EachMap(.., body)
      | StmtKind::EachMapMut(.., body)
      | StmtKind::While { body, .. }
      | StmtKind::ParEach(.., body)
      | StmtKind::Spawn(_, body)
      | StmtKind::Block(body) => vec![body],
      StmtKind::Pipe { make, body, .. } => vec![make, body],
      StmtKind::If(_, a, b) | StmtKind::IfLet(_, _, a, b) | StmtKind::IfMut(_, _, a, b) => {
        vec![a, b]
      }
      StmtKind::Match(_, arms, other) | StmtKind::MatchMut(_, arms, other) => {
        arms.iter_mut().map(|a| &mut a.body).chain(other).collect()
      }
      _ => vec![],
    }
  }
}

impl Stmt {
  /// Whether it declares a variable for the statements after it.
  pub fn declares(&self) -> bool {
    use StmtKind::*;
    matches!(
      self.kind,
      Let { .. } | Take { .. } | Closure { .. } | Keys(..) | Spawn(..)
    )
  }

  /// The place it names itself, not in an expression or a block inside it.
  fn place(&self) -> Option<Place> {
    use StmtKind::*;
    match &self.kind {
      While { var, .. } => Some(Place::var(*var)),
      Take { place: p, .. }
      | IfMut(_, p, ..)
      | ParEach(_, _, p, _)
      | Assign(p, ..)
      | Vec(_, p, _)
      | EachMut(_, _, p, _)
      | EachMapMut(_, _, p, _)
      | MatchMut(p, ..) => Some(p.clone()),
      _ => None,
    }
  }

  /// The variables it declares.
  fn declared(&self) -> Vec<Var> {
    use StmtKind::*;
    match &self.kind {
      Let { var, .. }
      | IfLet(var, ..)
      | Range(var, ..)
      | Keys(var, _)
      | Take { var, .. }
      | IfMut(var, ..)
      | Spawn(var, _) => vec![*var],
      Closure { var, param, .. } | Pipe { var, param, .. } => vec![*var, *param],
      ParEach(i, var, ..) => vec![*i, *var],
      Each(i, var, ..) | EachMut(i, var, ..) => i.iter().chain([var]).copied().collect(),
      EachMap(k, v, ..) | EachMapMut(k, v, ..) => vec![*k, *v],
      Match(_, arms, _) | MatchMut(_, arms, _) => (arms.iter())
        .flat_map(|a| a.vars.iter().flatten())
        .copied()
        .collect(),
      While { .. }
      | Assign(..)
      | Vec(..)
      | Do(_)
      | Print(_)
      | If(..)
      | Block(_)
      | Break
      | Continue
      | Return(_)
      | Yield(_)
      | Join(_)
      | Wrong(_) => vec![],
    }
  }
}

/// The variables of a function or a closure.
pub struct Names {
  /// Declared in it, or in a closure inside it.
  pub own: BTreeSet<Var>,
  /// Those around it that it uses.
  pub outer: BTreeSet<Var>,
}

pub fn names(params: &[(Var, bool)], body: &Block) -> Names {
  let mut own: BTreeSet<Var> = params.iter().map(|(v, _)| *v).collect();
  let mut used = BTreeSet::new();
  let mut one = Program::of_body(body.clone());
  one.each_block(&mut |block| {
    for s in block {
      own.extend(s.declared());
      used.extend(s.place().map(|p| p.var));
    }
  });
  one.each_expr(&mut |e| {
    if let ExprKind::Fn(params, _) = &e.kind {
      own.extend(params.iter().map(|(v, _)| *v));
    }
    used.extend(e.places().iter().map(|p| p.var));
  });
  let outer = used.difference(&own).copied().collect();
  Names { own, outer }
}

impl Program {
  /// Only to go through a body.
  pub fn of_body(body: Block) -> Program {
    let func = Func {
      generics: vec![],
      params: vec![],
      ret: None,
      body,
    };
    Program {
      funcs: vec![func],
      ..Program::default()
    }
  }

  /// Whether a value of a type can go to another thread. What has a `drop`
  /// could, but then prints whenever the thread gets to it.
  pub fn can_send(&self, ty: &Ty) -> bool {
    self.can_send_in(ty, &mut Vec::new())
  }

  fn can_send_in(&self, ty: &Ty, seen: &mut Vec<Ty>) -> bool {
    if seen.contains(ty) {
      return true;
    }
    seen.push(ty.clone());
    match ty {
      Ty::Shared(_) | Ty::Weak(_) | Ty::Fn(..) | Ty::Param(_) => false,
      Ty::Struct(s) => {
        !self.drops.contains(s) && self.structs[*s].iter().all(|t| self.can_send_in(t, seen))
      }
      Ty::Enum(e) => {
        let mut held = self.enums[*e].iter().flatten();
        held.all(|t| self.can_send_in(t, seen))
      }
      _ => ty.inside().into_iter().all(|t| self.can_send_in(t, seen)),
    }
  }

  /// Whether what a thread does shows only in its result: it prints nothing,
  /// and uses no global. In a parallel `loops`, it does not wait either.
  pub fn is_apart(&self, body: &Block, loops: bool) -> bool {
    let (mut found, mut todo) = (BTreeSet::new(), vec![body]);
    let mut apart = true;
    while let Some(body) = todo.pop() {
      let names = names(&[], body);
      apart &= !names.outer.iter().any(|v| self.globals.contains_key(v));
      let mut one = Program::of_body(body.clone());
      one.each_block(&mut |block| {
        apart &= !block.iter().any(|s| match s.kind {
          StmtKind::Print(_) => true,
          StmtKind::Spawn(..) | StmtKind::Pipe { .. } => loops,
          _ => false,
        });
      });
      one.each_expr(&mut |e| match e.kind {
        ExprKind::Resource(..) => apart = false,
        ExprKind::Call(f, _) if found.insert(f) => todo.push(&self.funcs[f].body),
        _ => {}
      });
    }
    apart
  }

  /// Whether that is so of every thread in the program.
  pub fn threads_are_apart(&self) -> bool {
    let mut bodies: Vec<(Block, bool)> = Vec::new();
    self.clone().each_block(&mut |block| {
      for s in block {
        match &s.kind {
          StmtKind::ParEach(.., body)
          | StmtKind::Closure {
            how: How::ParMap,
            body,
            ..
          } => bodies.push((body.clone(), true)),
          StmtKind::Spawn(_, body) => bodies.push((body.clone(), false)),
          StmtKind::Pipe { over, make, .. } => {
            let mut body = make.clone();
            let kind = StmtKind::Do(over.clone());
            body.push(Stmt { id: s.id, kind });
            bodies.push((body, false));
          }
          _ => {}
        }
      }
    });
    bodies
      .iter()
      .all(|(body, loops)| self.is_apart(body, *loops))
  }

  /// Calls `f` with each block, those inside others and the bodies of
  /// closures included.
  pub fn each_block(&mut self, f: &mut impl FnMut(&mut Block)) {
    fn walk(block: &mut Block, f: &mut impl FnMut(&mut Block)) {
      f(block);
      for s in block {
        let mut bodies = Vec::new();
        for e in s.exprs() {
          e.bodies(&mut bodies);
        }
        for b in bodies {
          walk(b, f);
        }
        for b in s.blocks() {
          walk(b, f);
        }
      }
    }
    for func in &mut self.funcs {
      walk(&mut func.body, f);
    }
  }

  /// Calls `f` with each expression, those inside others included.
  pub fn each_expr(&mut self, f: &mut impl FnMut(&mut Expr)) {
    fn walk(e: &mut Expr, f: &mut impl FnMut(&mut Expr)) {
      f(e);
      for c in e.children() {
        walk(c, f);
      }
    }
    self.each_block(&mut |block| {
      for e in block.iter_mut().flat_map(Stmt::exprs) {
        walk(e, f);
      }
    });
  }

  /// Whether a place can change without a variable of the function doing so,
  /// and is locked by a `mut` borrow: what is in a `Shared` box, or a global.
  pub fn boxed(&self, p: &Place) -> bool {
    p.boxed() || self.globals.contains_key(&p.var)
  }

  /// Whether two places can be one, or one inside the other, so that a call
  /// cannot borrow the first with `mut` and use the second. A box and a
  /// global are locked whole, and a fallback can move all of its `Map`.
  pub fn overlap(&self, a: &Place, b: &Place) -> bool {
    if a.var != b.var || self.globals.contains_key(&a.var) {
      return a.var == b.var;
    }
    for steps in a.steps.iter().zip(&b.steps) {
      match steps {
        (Step::Field(x), Step::Field(y)) if x != y => return false,
        (Step::KeyOr(..) | Step::Value, _) | (_, Step::KeyOr(..) | Step::Value) => return true,
        _ => {}
      }
    }
    true
  }

  /// The places that a closure lent to a call uses in the variables around
  /// it. One inside it that can be stored copies each variable whole.
  pub fn outer_places(&self, params: &[(Var, bool)], body: &Block) -> Vec<Place> {
    let outer = names(params, body).outer;
    let mut found = Vec::new();
    let mut one = Program::of_body(body.clone());
    one.each_block(&mut |block| {
      for s in block {
        found.extend(s.place());
        if let StmtKind::Spawn(_, body) = &s.kind {
          found.extend(names(&[], body).outer.into_iter().map(Place::var));
        }
      }
    });
    // The closures that are lent, which come after the call they are in.
    let mut lent: HashSet<*const Expr> = HashSet::new();
    one.each_expr(&mut |e| {
      found.extend(e.places().into_iter().cloned());
      match &e.kind {
        ExprKind::Call(f, args) => {
          for (a, (param, _)) in args.iter().zip(&self.funcs[*f].params) {
            if let Arg::Value(a) = a
              && self.lent.contains(param)
            {
              lent.insert(a);
            }
          }
        }
        ExprKind::Fn(params, body) if !lent.contains(&std::ptr::from_ref(e)) => {
          found.extend(names(params, body).outer.into_iter().map(Place::var));
        }
        _ => {}
      }
    });
    found.retain(|p| outer.contains(&p.var));
    found
  }

  /// How often a call borrows a part of a variable with `mut` beside a
  /// closure, or another `mut` argument, that uses another part of it.
  pub fn parts_apart(&self) -> usize {
    let mut n = 0;
    for f in self.reached() {
      Program::of_body(self.funcs[f].body.clone()).each_expr(&mut |e| {
        let ExprKind::Call(_, args) = &e.kind else {
          return;
        };
        let used: Vec<Vec<Place>> = (args.iter())
          .map(|a| match a {
            Arg::Mut(p) => vec![p.clone()],
            Arg::Value(e) => match &e.kind {
              ExprKind::Fn(params, body) => self.outer_places(params, body),
              _ => vec![],
            },
          })
          .collect();
        for (i, a) in args.iter().enumerate() {
          if let Arg::Mut(p) = a
            && !self.boxed(p)
          {
            let others = used.iter().enumerate().filter(|(j, _)| *j != i);
            let apart = |u: &Place| u.var == p.var && !self.overlap(u, p);
            n += others
              .filter(|(_, places)| places.iter().any(apart))
              .count();
          }
        }
      });
    }
    n
  }

  /// The type of a place.
  pub fn type_of(&self, p: &Place) -> &Ty {
    let mut ty = &self.vars[p.var];
    for s in &p.steps {
      ty = match (s, ty) {
        (Step::Field(i), Ty::Struct(s)) => &self.structs[*s][*i],
        (Step::Index(_), Ty::Vec(t)) => t,
        (Step::Key(_) | Step::KeyOr(..), Ty::Map(_, v)) => v,
        (Step::Value, Ty::Shared(t)) => t,
        _ => unreachable!("the place has the steps of its type"),
      };
    }
    ty
  }

  /// The simplest value of a type.
  pub fn simplest(&self, ty: &Ty) -> Expr {
    let kind = match ty {
      Ty::Int(_) => ExprKind::Int(0),
      Ty::Float(_) => ExprKind::Float(0.0),
      Ty::Bool => ExprKind::Bool(false),
      Ty::Str => ExprKind::Str(String::new()),
      Ty::Struct(s) => {
        let fields = self.structs[*s].iter().map(|f| self.simplest(f)).collect();
        match self.drops.contains(s) {
          true => ExprKind::Resource(0, fields),
          false => ExprKind::Struct(fields),
        }
      }
      Ty::Weak(t) => {
        let of = self.simplest(&Ty::Shared(t.clone()));
        ExprKind::Weak(Box::new(of))
      }
      Ty::Vec(_) => ExprKind::Vec(vec![]),
      Ty::Opt(_) => ExprKind::None,
      Ty::Map(..) => ExprKind::Map(vec![]),
      Ty::Enum(_) => ExprKind::Enum(0, vec![]),
      Ty::Shared(t) => ExprKind::Shared(Box::new(self.simplest(t))),
      Ty::Fn(..) => return self.plain(ty),
      Ty::Param(t) => {
        let value = self.generics[*t].value;
        ExprKind::Place(Place::var(value.expect("only a function makes values")))
      }
    };
    self.with_type(Expr::new(ty.clone(), kind))
  }

  /// A closure of a type that gives the simplest value.
  pub fn plain(&self, ty: &Ty) -> Expr {
    fn uses(e: &mut Expr, out: &mut Vec<Expr>) {
      if let ExprKind::Place(p) = &e.kind
        && !out
          .iter()
          .any(|o| matches!(o.places()[..], [q] if q.var == p.var))
      {
        out.push(e.clone());
      }
      e.children().into_iter().for_each(|c| uses(c, out));
    }
    let mut used = Vec::new();
    if let Ty::Fn(_, Some(t)) = ty {
      uses(&mut self.simplest(t), &mut used);
    }
    Expr::new(ty.clone(), ExprKind::Plain(used))
  }

  /// The expression with what gives its type, if it could need that: one
  /// that is empty in a generic function, or a variant that may not hold
  /// every type.
  pub fn with_type(&self, e: Expr) -> Expr {
    let bare = match &e.kind {
      ExprKind::Vec(items) => items.is_empty(),
      ExprKind::Map(entries) => entries.is_empty(),
      ExprKind::None | ExprKind::Enum(..) => true,
      _ => false,
    };
    let mut found = BTreeSet::new();
    self.params_in(&e.ty, &mut found);
    if !bare || found.is_empty() {
      return e;
    }
    let values = found.iter().map(|t| self.simplest(&Ty::Param(*t)));
    Expr::new(e.ty.clone(), ExprKind::Of(values.collect(), Box::new(e)))
  }

  /// Whether it is an integer type, or a parameter that is always one.
  pub fn is_int(&self, ty: &Ty) -> bool {
    match ty {
      Ty::Int(_) => true,
      Ty::Param(t) => self.generics[*t].bound == Bound::Int,
      _ => false,
    }
  }

  // ---- generic types ----

  /// The struct as it is declared, and the types it is given.
  fn struct_made(&self, s: usize) -> (usize, Vec<Ty>) {
    self.struct_args.get(&s).cloned().unwrap_or((s, vec![]))
  }

  fn enum_made(&self, e: usize) -> (usize, Vec<Ty>) {
    self.enum_args.get(&e).cloned().unwrap_or((e, vec![]))
  }

  fn generic_name(&self, letter: &str, i: usize, made: &Made) -> String {
    match made.get(&i) {
      Some((of, args)) => {
        let args: Vec<String> = args.iter().map(|t| t.name(self)).collect();
        format!("{letter}{of}[{}]", args.join(", "))
      }
      None => format!("{letter}{i}"),
    }
  }

  /// The type parameters a type names.
  pub fn params_in(&self, ty: &Ty, out: &mut BTreeSet<usize>) {
    match ty {
      Ty::Param(t) => {
        out.insert(*t);
      }
      Ty::Struct(s) => (self.struct_made(*s).1.iter()).for_each(|t| self.params_in(t, out)),
      Ty::Enum(e) => (self.enum_made(*e).1.iter()).for_each(|t| self.params_in(t, out)),
      _ => (ty.inside().into_iter()).for_each(|t| self.params_in(t, out)),
    }
  }

  pub fn has_params(&self, ty: &Ty) -> bool {
    let mut found = BTreeSet::new();
    self.params_in(ty, &mut found);
    !found.is_empty()
  }

  /// The type with others for type parameters. It can make a struct or an
  /// enum that the program did not have.
  pub fn subst(&mut self, ty: &Ty, with: &BTreeMap<usize, Ty>) -> Ty {
    match ty {
      Ty::Param(t) => with.get(t).unwrap_or(ty).clone(),
      Ty::Struct(s) => match self.struct_args.get(s).cloned() {
        Some((of, args)) => {
          let args = args.iter().map(|t| self.subst(t, with)).collect();
          self.struct_of(of, args)
        }
        None => ty.clone(),
      },
      Ty::Enum(e) => match self.enum_args.get(e).cloned() {
        Some((of, args)) => {
          let args = args.iter().map(|t| self.subst(t, with)).collect();
          self.enum_of(of, args)
        }
        None => ty.clone(),
      },
      Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str => ty.clone(),
      Ty::Vec(t) => Ty::vec(self.subst(t, with)),
      Ty::Opt(t) => Ty::opt(self.subst(t, with)),
      Ty::Shared(t) => Ty::Shared(Box::new(self.subst(t, with))),
      Ty::Weak(t) => Ty::Weak(Box::new(self.subst(t, with))),
      Ty::Map(k, v) => Ty::Map(Box::new(self.subst(k, with)), Box::new(self.subst(v, with))),
      Ty::Fn(params, ret) => {
        let params = (params.iter())
          .map(|(t, m)| (self.subst(t, with), *m))
          .collect();
        let ret = ret.as_ref().map(|t| Box::new(self.subst(t, with)));
        Ty::Fn(params, ret)
      }
    }
  }

  /// What each parameter of a generic struct or enum is given.
  fn given(made: &Made, of: usize, args: &[Ty]) -> BTreeMap<usize, Ty> {
    let own = made[&of].1.iter().map(|t| match t {
      Ty::Param(t) => *t,
      _ => unreachable!("a declaration has its own parameters"),
    });
    own.zip(args.iter().cloned()).collect()
  }

  /// A generic struct with these types.
  pub fn struct_of(&mut self, of: usize, args: Vec<Ty>) -> Ty {
    let wanted = (of, args);
    if let Some((s, _)) = self.struct_args.iter().find(|(_, made)| **made == wanted) {
      return Ty::Struct(*s);
    }
    let with = Program::given(&self.struct_args, of, &wanted.1);
    let fields = self.structs[of].clone();
    let fields = fields.iter().map(|t| self.subst(t, &with)).collect();
    self.structs.push(fields);
    let s = self.structs.len() - 1;
    self.struct_args.insert(s, wanted);
    if self.drops.contains(&of) {
      self.drops.insert(s);
    }
    Ty::Struct(s)
  }

  /// A generic enum with these types.
  pub fn enum_of(&mut self, of: usize, args: Vec<Ty>) -> Ty {
    let wanted = (of, args);
    if let Some((e, _)) = self.enum_args.iter().find(|(_, made)| **made == wanted) {
      return Ty::Enum(*e);
    }
    let with = Program::given(&self.enum_args, of, &wanted.1);
    // There before its variants, which can hold it.
    let mut variants = self.enums[of].clone();
    self.enums.push(vec![]);
    let e = self.enums.len() - 1;
    self.enum_args.insert(e, wanted);
    for t in variants.iter_mut().flatten() {
      *t = self.subst(t, &with);
    }
    self.enums[e] = variants;
    Ty::Enum(e)
  }

  /// Whether a type is `like` another with some types for the parameters
  /// `of` it, which are added to `with`.
  pub fn fits(&self, like: &Ty, ty: &Ty, of: &[usize], with: &mut BTreeMap<usize, Ty>) -> bool {
    let mut all = |a: Vec<&Ty>, b: Vec<&Ty>| {
      a.len() == b.len() && a.into_iter().zip(b).all(|(a, b)| self.fits(a, b, of, with))
    };
    match (like, ty) {
      (Ty::Param(t), _) if of.contains(t) => with.entry(*t).or_insert_with(|| ty.clone()) == ty,
      (Ty::Struct(a), Ty::Struct(b)) => {
        let (a, b) = (self.struct_made(*a), self.struct_made(*b));
        a.0 == b.0 && all(a.1.iter().collect(), b.1.iter().collect())
      }
      (Ty::Enum(a), Ty::Enum(b)) => {
        let (a, b) = (self.enum_made(*a), self.enum_made(*b));
        a.0 == b.0 && all(a.1.iter().collect(), b.1.iter().collect())
      }
      (Ty::Fn(a, x), Ty::Fn(b, y)) => {
        let muts = |p: &[(Ty, bool)]| p.iter().map(|p| p.1).collect::<Vec<_>>();
        muts(a) == muts(b) && x.is_some() == y.is_some() && all(like.inside(), ty.inside())
      }
      _ if std::mem::discriminant(like) != std::mem::discriminant(ty) => false,
      _ if like.inside().is_empty() => like == ty,
      _ => all(like.inside(), ty.inside()),
    }
  }

  /// Only its types, to make values of them.
  pub fn shape(&self) -> Program {
    Program {
      structs: self.structs.clone(),
      drops: self.drops.clone(),
      struct_args: self.struct_args.clone(),
      enum_args: self.enum_args.clone(),
      generics: self.generics.clone(),
      ..Program::default()
    }
  }

  /// The field that the `drop` of a struct prints: the first that no handle
  /// can change.
  pub fn dropped_field(&self, s: usize) -> Option<usize> {
    fn plain(p: &Program, ty: &Ty) -> bool {
      match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str => true,
        Ty::Vec(t) | Ty::Opt(t) | Ty::Map(_, t) => plain(p, t),
        Ty::Struct(s) => p.structs[*s].iter().all(|t| plain(p, t)),
        Ty::Enum(_) | Ty::Shared(_) | Ty::Weak(_) | Ty::Fn(..) | Ty::Param(_) => false,
      }
    }
    // A generic one has one `drop` for all its types.
    self.structs[self.struct_made(s).0]
      .iter()
      .position(|t| plain(self, t))
  }

  /// The functions `main` reaches, in order.
  pub fn reached(&self) -> BTreeSet<usize> {
    let main = self.funcs.len() - 1;
    let (mut found, mut todo) = (BTreeSet::from([main]), vec![main]);
    while let Some(i) = todo.pop() {
      let mut one = Program::of_body(self.funcs[i].body.clone());
      one.each_expr(&mut |e| {
        if let ExprKind::Call(f, _) = e.kind
          && found.insert(f)
        {
          todo.push(f);
        }
      });
    }
    found
  }

  /// The program as Pithy, and the line of each statement by its id. What
  /// `main` does not reach is left out.
  pub fn render(&self) -> (String, HashMap<usize, usize>) {
    let mut w = Writer {
      program: self,
      out: String::new(),
      line: 1,
      depth: 0,
      lines: HashMap::new(),
      used: BTreeSet::new(),
      typed: Vec::new(),
      shown: Vec::new(),
      texts: BTreeSet::new(),
      ascribed: Vec::new(),
      bounds: false,
      globals: BTreeSet::new(),
      on_line: false,
      picks: false,
      sends: None,
    };
    for i in self.reached() {
      w.func(i);
    }
    for var in w.globals.clone() {
      let name = w.ty(&self.vars[var]);
      let first = w.expr(&self.globals[&var], true);
      w.put(&format!("var x{var}: {name} = {first}"));
    }
    // An empty `[]` or `Option.None` where nothing gives its type.
    for (i, ty) in w.typed.clone().iter().enumerate() {
      let name = w.ty(ty);
      let value = match ty {
        Ty::Vec(_) | Ty::Map(..) => "[]",
        _ => "Option.None",
      };
      w.put(&format!("fn empty{i}(): {name} {{ return {value} }}"));
    }
    for (i, ty) in w.ascribed.clone().iter().enumerate() {
      let name = w.ty(ty);
      let mut params = BTreeSet::new();
      self.params_in(ty, &mut params);
      let values: String = params.iter().map(|t| format!("w{t}: T{t}, ")).collect();
      let params = w.params(params.into_iter(), Bounds::Without);
      w.put(&format!(
        "fn is{i}{params}({values}x: {name}): {name} {{ return x }}"
      ));
    }
    for decl in w.used.clone() {
      w.declare(decl);
    }
    // Each can need others, which go on the end.
    let mut i = 0;
    while let Some(ty) = w.shown.get(i).cloned() {
      w.show_fn(i, &ty);
      i += 1;
    }
    for decl in w.texts.clone() {
      w.put(&match decl {
        Decl::Struct(s) => format!("fn texts{s}(x: S{s}): String {{ return x.str() }}"),
        Decl::Enum(e) => format!("fn texte{e}(x: E{e}): String {{ return x.str() }}"),
      });
    }
    if w.bounds {
      w.put("trait Shown { fn str(x: Self): String }");
      w.put("trait Same { fn eq(a: Self, b: Self): bool }");
      w.put("trait Hashed { fn hash(x: Self): u64 }");
    }
    (w.out, w.lines)
  }
}

/// How the line that a `drop` prints starts, as no other does.
pub const DROP: &str = "~drop ";

/// Which bounds to write for type parameters.
#[derive(Clone, Copy)]
enum Bounds {
  Without,
  /// Those that a function which gives the text of a value needs.
  ToShow,
  /// All that they have.
  Own,
}

struct Writer<'a> {
  program: &'a Program,
  out: String,
  line: usize,
  depth: usize,
  lines: HashMap<usize, usize>,
  /// The structs and enums the program names.
  used: BTreeSet<Decl>,
  /// The types whose empty value needs a function that gives its type.
  typed: Vec<Ty>,
  /// The types whose text a function of the program's makes.
  shown: Vec<Ty>,
  /// The structs and enums with a function for their text beside `str`.
  texts: BTreeSet<Decl>,
  /// The types that a function gives to what it is given.
  ascribed: Vec<Ty>,
  /// Whether a type parameter has bounds.
  bounds: bool,
  /// The globals the program uses.
  globals: BTreeSet<Var>,
  /// In a statement that is inside an expression, all on one line.
  on_line: bool,
  /// In the argument that picks the integer type of a `T: Int`. A number
  /// there would take the type of a later argument.
  picks: bool,
  /// The channel that the body being written sends its result to, and how
  /// deep the body is.
  sends: Option<(Var, usize)>,
}

impl Writer<'_> {
  fn put(&mut self, text: &str) {
    let _ = writeln!(self.out, "{:1$}{text}", "", self.depth * 2);
    self.line += 1;
  }

  fn ty(&mut self, ty: &Ty) -> String {
    ty.declared(self.program, &mut self.used);
    ty.name(self.program)
  }

  /// Type parameters as they are declared.
  fn params(&mut self, params: impl Iterator<Item = usize>, bounds: Bounds) -> String {
    let mut out = Vec::new();
    for t in params {
      let bound = match (bounds, self.program.generics[t].bound) {
        (Bounds::Without, _) | (_, Bound::Nothing) => "",
        (Bounds::Own, Bound::Int) => ": Int",
        (Bounds::Own, Bound::Key) => ": Shown + Same + Hashed",
        _ => ": Shown + Same",
      };
      self.bounds |= !bound.is_empty();
      out.push(format!("T{t}{bound}"));
    }
    match out.is_empty() {
      true => String::new(),
      false => format!("[{}]", out.join(", ")),
    }
  }

  fn declare(&mut self, decl: Decl) {
    let program = self.program;
    match decl {
      Decl::Struct(s) => {
        let of = Ty::Struct(s);
        let (fields, name) = (&program.structs[s], of.name(program));
        let types: Vec<String> = (fields.iter().enumerate())
          .map(|(i, t)| format!("f{i}: {}", t.name(program)))
          .collect();
        let drops = program.drops.contains(&s);
        let id = if drops { "id: i64, " } else { "" };
        self.put(&format!("struct {name} {{ {id}{} }}", types.join(", ")));
        if drops {
          let field = program.dropped_field(s);
          let text = field.map_or("\"\"".to_string(), |i| {
            self.text_of(&fields[i], &format!("x.f{i}"))
          });
          let mut params = BTreeSet::new();
          program.params_in(&of, &mut params);
          let params = self.params(params.into_iter(), Bounds::Without);
          self.put(&format!(
            "fn drop{params}(mut x: {name}) {{ print(\"{DROP}\" + x.id.str() + \" \" + {text}) }}"
          ));
        }
        if !of.needs_show(program) {
          let text = self.text_of_fields(fields);
          self.put(&format!("fn str(x: {name}): String {{ return {text} }}"));
        }
      }
      Decl::Enum(e) => {
        let of = Ty::Enum(e);
        self.put(&format!("enum {} {{", of.name(program)));
        for (i, types) in program.enums[e].iter().enumerate() {
          let types: Vec<String> = types.iter().map(|t| t.name(program)).collect();
          self.put(&match types.is_empty() {
            true => format!("  V{i}"),
            false => format!("  V{i}({})", types.join(", ")),
          });
        }
        self.put("}");
        if !of.needs_show(program) {
          self.put(&format!("fn str(x: E{e}): String {{"));
          self.show_enum(e);
          self.put("}");
        }
      }
    }
  }

  fn text_of_fields(&mut self, fields: &[Ty]) -> String {
    let text: Vec<String> = (fields.iter().enumerate())
      .map(|(i, t)| self.text_of(t, &format!("x.f{i}")))
      .collect();
    format!("\"{{\" + {} + \"}}\"", text.join(" + \",\" + "))
  }

  /// The body of a function that gives the text of an enum.
  fn show_enum(&mut self, e: usize) {
    let program = self.program;
    let of = program.enum_made(e).0;
    self.put("  return match x {");
    for (i, types) in program.enums[e].iter().enumerate() {
      if types.is_empty() {
        self.put(&format!("    E{of}.V{i} => \"V{i}\""));
        continue;
      }
      let names: Vec<String> = (0..types.len()).map(|n| format!("a{n}")).collect();
      let text: Vec<String> = (types.iter().zip(&names))
        .map(|(t, n)| self.text_of(t, n))
        .collect();
      self.put(&format!(
        "    E{of}.V{i}({}) => \"V{i}(\" + {} + \")\"",
        names.join(", "),
        text.join(" + \",\" + ")
      ));
    }
    self.put("  }");
  }

  /// The text of a value, given an expression that a `.` can follow.
  fn text_of(&mut self, ty: &Ty, value: &str) -> String {
    if !ty.needs_show(self.program) {
      // With packages, by a function that is found through the type.
      let (decl, name, method) = match ty {
        Ty::Struct(s) if self.program.layout != 0 => (Decl::Struct(*s), "texts", s % 2 == 0),
        Ty::Enum(e) if self.program.layout != 0 => (Decl::Enum(*e), "texte", e % 2 == 0),
        _ => return format!("{value}.str()"),
      };
      let (Decl::Struct(i) | Decl::Enum(i)) = decl;
      self.texts.insert(decl);
      return match method {
        true => format!("{value}.{name}{i}()"),
        false => format!("{name}{i}({value})"),
      };
    }
    let i = match self.shown.iter().position(|t| t == ty) {
      Some(i) => i,
      None => {
        self.shown.push(ty.clone());
        self.shown.len() - 1
      }
    };
    format!("show{i}({value})")
  }

  /// As the type's own `str`, but with the keys of each `Map` in order.
  fn show_fn(&mut self, i: usize, ty: &Ty) {
    let mut params = BTreeSet::new();
    self.program.params_in(ty, &mut params);
    let (params, name) = (self.params(params.into_iter(), Bounds::ToShow), self.ty(ty));
    self.put(&format!("fn show{i}{params}(x: {name}): String {{"));
    match ty {
      Ty::Struct(s) => {
        let text = self.text_of_fields(&self.program.structs[*s]);
        self.put(&format!("  return {text}"));
      }
      Ty::Enum(e) => self.show_enum(*e),
      Ty::Opt(t) => {
        let text = self.text_of(t, "v");
        self.put("  let Option.Some(v) = x else { return \"Option.None\" }");
        self.put(&format!("  return \"Option.Some(\" + {text} + \")\""));
      }
      Ty::Vec(t) => {
        let text = self.text_of(t, "v");
        self.put("  var parts: Vec[String] = []");
        self.put(&format!("  for v in x {{ parts.push({text}) }}"));
        self.put("  return \"[\" + parts.join(\", \") + \"]\"");
      }
      Ty::Map(k, v) => {
        let (key, value) = (self.text_of(k, "k"), self.text_of(v, "x[k]"));
        self.put("  var keys = x.keys()");
        self.put("  keys.sort()");
        self.put("  var parts: Vec[String] = []");
        self.put(&format!(
          "  for k in keys {{ parts.push({key} + \": \" + {value}) }}"
        ));
        self.put("  return \"[\" + parts.join(\", \") + \"]\"");
      }
      Ty::Shared(t) => {
        let text = self.text_of(t, "x.value");
        self.put(&format!("  return {text}"));
      }
      Ty::Fn(..) => self.put("  return \"fn\""),
      Ty::Weak(_) => self.put("  return \"weak\""),
      _ => unreachable!("only these need one"),
    }
    self.put("}");
  }

  fn arms(&mut self, header: &str, e: usize, arms: &[Arm], other: &Option<Block>) {
    let e = self.program.enum_made(e).0;
    self.put(&format!("{header} {{"));
    self.depth += 1;
    for arm in arms {
      let names: Vec<String> = (arm.vars.iter())
        .map(|v| v.map_or("_".to_string(), |v| format!("x{v}")))
        .collect();
      let names = match names.is_empty() {
        true => String::new(),
        false => format!("({})", names.join(", ")),
      };
      self.branches(&format!("E{e}.V{}{names} =>", arm.variant), &arm.body, &[]);
    }
    if let Some(other) = other {
      self.branches("_ =>", other, &[]);
    }
    self.depth -= 1;
    self.put("}");
  }

  fn func(&mut self, i: usize) {
    let f = &self.program.funcs[i];
    let mut params = Vec::new();
    for (v, is_mut) in &f.params {
      let of = &self.program.vars[*v];
      let name = self.ty(of);
      let ty = match self.program.lent.contains(v) {
        true => name,
        false => of.of_param(self.program),
      };
      params.push(format!("{}x{v}: {ty}", if *is_mut { "mut " } else { "" }));
    }
    let ret = match &f.ret {
      Some(t) => format!(": {}", self.ty(t)),
      None => String::new(),
    };
    let name = match i + 1 == self.program.funcs.len() {
      true => "main".to_string(),
      // Not as a field is named, as `x.f0(a)` could then mean either.
      false => format!("fun{i}"),
    };
    let generics = self.params(f.generics.iter().copied(), Bounds::Own);
    self.put(&format!(
      "fn {name}{generics}({}){ret} {{",
      params.join(", ")
    ));
    self.block(&f.body);
    self.put("}");
  }

  fn block(&mut self, block: &[Stmt]) {
    self.depth += 1;
    for s in block {
      self.stmt(s);
    }
    self.depth -= 1;
  }

  /// A header, its block, and the block of its `else` if it has one.
  fn branches(&mut self, header: &str, then: &[Stmt], other: &[Stmt]) {
    self.put(&format!("{header} {{"));
    self.block(then);
    if !other.is_empty() {
      self.put("} else {");
      self.block(other);
    }
    self.put("}");
  }

  fn stmt(&mut self, s: &Stmt) {
    self.lines.insert(s.id, self.line);
    match &s.kind {
      StmtKind::Let {
        var,
        mutable,
        typed,
        init,
      } => {
        let word = if *mutable { "var" } else { "let" };
        let ty = match typed {
          true => format!(": {}", self.ty(&self.program.vars[*var])),
          false => String::new(),
        };
        if let ExprKind::Fn(params, body) = &init.kind {
          let header = self.fn_header(&init.ty, params, *typed);
          self.branches(&format!("{word} x{var}{ty} = {header}"), body, &[]);
          return;
        }
        let init = self.expr(init, *typed);
        self.put(&format!("{word} x{var}{ty} = {init}"));
      }
      StmtKind::Take { var, place, at } => {
        let call = match at {
          Some(at) => format!("remove({})", self.expr(at, true)),
          None => "pop()".to_string(),
        };
        let place = self.place(place);
        self.put(&format!("let x{var} = {place}.{call}"));
      }
      StmtKind::Closure {
        var,
        how,
        over,
        param,
        body,
      } => {
        let over = self.atom(over);
        let name = match how {
          How::Map => "map",
          How::Filter => "filter",
          How::ParMap => "par_map",
        };
        self.put(&format!("let x{var} = {over}.{name}(fn(x{param}) {{"));
        self.block(body);
        self.put("})");
      }
      StmtKind::ParEach(index, var, place, body) => {
        let place = self.place(place);
        self.put(&format!("{place}.par_each(fn(x{index}, mut x{var}) {{"));
        self.block(body);
        self.put("})");
      }
      StmtKind::Spawn(var, body) => {
        self.put(&format!("let t{var} = thread.spawn(fn() {{"));
        self.block(body);
        self.put("})");
      }
      StmtKind::Join(var) => self.put(&format!("let x{var} = t{var}.join()")),
      StmtKind::Pipe {
        queued,
        over,
        param,
        make,
        var,
        body,
      } => {
        let ty = self.ty(&self.program.vars[*var]);
        self.put(&format!("let c{var}: thread.Chan[{ty}] = thread.chan()"));
        self.put(&format!("let t{var} = thread.spawn(fn() {{"));
        self.depth += 1;
        let over = self.expr(over, false);
        self.put(&format!("for x{param} in {over} {{"));
        let outer = self.sends.replace((*var, self.depth + 1));
        self.block(make);
        self.sends = outer;
        self.put("}");
        self.put(&format!("c{var}.close()"));
        self.depth -= 1;
        self.put("})");
        if *queued {
          self.put(&format!("t{var}.join()"));
        }
        self.put("while true {");
        self.depth += 1;
        self.put(&format!(
          "let Option.Some(x{var}) = c{var}.recv() else {{ break }}"
        ));
        self.depth -= 1;
        self.block(body);
        self.put("}");
        if !queued {
          self.put(&format!("t{var}.join()"));
        }
      }
      StmtKind::Do(e) => {
        let e = self.expr(e, false);
        self.put(&e);
      }
      StmtKind::Print(e) => {
        let generic = matches!(e.ty, Ty::Param(_));
        let text = if generic || e.ty.needs_show(self.program) {
          let value = self.atom(e);
          self.text_of(&e.ty, &value)
        } else {
          self.expr(e, false)
        };
        self.put(&format!("print({text})"));
      }
      StmtKind::Assign(p, op, e) => {
        let place = self.place(p);
        // Unlike one inside an expression, it can have several statements.
        if let ExprKind::Fn(params, body) = &e.kind
          && !self.on_line
        {
          let header = self.fn_header(&e.ty, params, true);
          self.branches(&format!("{place} = {header}"), body, &[]);
          return;
        }
        let e = self.expr(e, true);
        let op = op.map_or("", Op::text);
        self.put(&format!("{place} {op}= {e}"));
      }
      StmtKind::Vec(op, p, args) => {
        let args: Vec<String> = args.iter().map(|a| self.expr(a, true)).collect();
        let name = format!("{op:?}").to_lowercase();
        let place = self.place(p);
        self.put(&format!("{place}.{name}({})", args.join(", ")));
      }
      StmtKind::If(c, a, b) => {
        let c = self.atom(c);
        self.branches(&format!("if {c}"), a, b);
      }
      StmtKind::IfLet(v, e, a, b) => {
        let e = self.atom(e);
        self.branches(&format!("if let Option.Some(x{v}) = {e}"), a, b);
      }
      StmtKind::IfMut(v, p, a, b) => {
        let p = self.place(p);
        self.branches(&format!("if mut Option.Some(x{v}) = {p}"), a, b);
      }
      StmtKind::Range(v, a, b, body) => {
        let (a, b) = (self.atom(a), self.atom(b));
        self.branches(&format!("for x{v} in {a}..{b}"), body, &[]);
      }
      StmtKind::Each(i, v, e, body) => {
        let i = i.map_or(String::new(), |i| format!("x{i}, "));
        let e = self.atom(e);
        self.branches(&format!("for {i}x{v} in {e}"), body, &[]);
      }
      StmtKind::EachMut(i, v, p, body) => {
        let i = i.map_or(String::new(), |i| format!("x{i}, "));
        let p = self.place(p);
        self.branches(&format!("for {i}mut x{v} in {p}"), body, &[]);
      }
      StmtKind::While {
        var,
        inclusive,
        end,
        step,
        body,
      } => {
        let end = self.atom(end);
        let op = if *inclusive { "<=" } else { "<" };
        self.put(&format!("while x{var} {op} {end} {{"));
        self.block(body);
        self.put(&format!("  x{var} += {step}"));
        self.put("}");
      }
      StmtKind::Keys(v, e) => {
        let e = self.atom(e);
        self.put(&format!("var x{v} = {e}.keys()"));
        self.put(&format!("x{v}.sort()"));
      }
      StmtKind::EachMap(k, v, e, body) => {
        let e = self.atom(e);
        self.branches(&format!("for x{k}, x{v} in {e}"), body, &[]);
      }
      StmtKind::EachMapMut(k, v, p, body) => {
        let p = self.place(p);
        self.branches(&format!("for x{k}, mut x{v} in {p}"), body, &[]);
      }
      StmtKind::Match(e, arms, other) => {
        let Ty::Enum(id) = e.ty else {
          unreachable!("only an enum is matched")
        };
        let e = self.atom(e);
        self.arms(&format!("match {e}"), id, arms, other);
      }
      StmtKind::MatchMut(p, arms, other) => {
        let Ty::Enum(id) = *self.program.type_of(p) else {
          unreachable!("only an enum is matched")
        };
        let p = self.place(p);
        self.arms(&format!("match mut {p}"), id, arms, other);
      }
      StmtKind::Block(body) => {
        self.put("{");
        self.block(body);
        self.put("}");
      }
      StmtKind::Break => self.put("break"),
      StmtKind::Continue => self.put("continue"),
      StmtKind::Return(None) => self.put("return"),
      StmtKind::Return(Some(e)) => {
        let e = self.expr(e, true);
        self.put(&format!("return {e}"));
      }
      StmtKind::Wrong(line) => self.put(line),
      StmtKind::Yield(e) => {
        // One of a closure inside is not at the depth of the sender's.
        let sends = self.sends.filter(|(_, depth)| *depth == self.depth);
        let e = self.expr(e, false);
        match sends {
          Some((var, _)) => self.put(&format!("c{var}.send({e})")),
          None => self.put(&format!("return {e}")),
        }
      }
    }
  }

  fn place(&mut self, p: &Place) -> String {
    if self.program.globals.contains_key(&p.var) {
      self.globals.insert(p.var);
    }
    let mut text = format!("x{}", p.var);
    for s in &p.steps {
      match s {
        Step::Field(i) => text += &format!(".f{i}"),
        Step::Value => text += ".value",
        Step::Index(e) => text += &format!("[{}]", self.expr(e, false)),
        Step::Key(k) => text += &format!("[{}]", self.expr(k, true)),
        Step::KeyOr(k, e) => {
          text += &format!("[{} else {}]", self.expr(k, true), self.expr(e, true));
        }
      }
    }
    text
  }

  /// The start of a closure, up to its `{`. Where the context gives its type,
  /// half of them leave it out.
  fn fn_header(&mut self, ty: &Ty, params: &[(Var, bool)], known: bool) -> String {
    let Ty::Fn(types, ret) = ty else {
      unreachable!("a closure has a function's type")
    };
    self.ty(ty);
    let short = known && params.first().is_none_or(|(v, _)| v % 2 == 0);
    let params: Vec<String> = (params.iter().zip(types))
      .map(|((v, is_mut), (t, _))| {
        let word = if *is_mut { "mut " } else { "" };
        match short {
          true => format!("{word}x{v}"),
          false => format!("{word}x{v}: {}", t.of_param(self.program)),
        }
      })
      .collect();
    let ret = match ret {
      Some(t) if !short => format!(": {}", t.name(self.program)),
      _ => String::new(),
    };
    format!("fn({}){ret}", params.join(", "))
  }

  /// A statement that takes no line of its own.
  fn inline(&mut self, s: &Stmt) -> String {
    let out = std::mem::take(&mut self.out);
    let (line, depth) = (self.line, std::mem::take(&mut self.depth));
    let outer = std::mem::replace(&mut self.on_line, true);
    self.stmt(s);
    self.on_line = outer;
    (self.line, self.depth) = (line, depth);
    let text = std::mem::replace(&mut self.out, out);
    text.trim_end().to_string()
  }

  /// `known` is whether each gets its type from its parameter.
  fn args(&mut self, args: &[Arg], known: &[bool]) -> String {
    let args: Vec<String> = (args.iter().enumerate())
      .map(|(i, a)| match a {
        Arg::Value(e) => self.expr(e, known.get(i) != Some(&false)),
        Arg::Mut(p) => format!("mut {}", self.place(p)),
      })
      .collect();
    args.join(", ")
  }

  /// An expression that something can follow, with parentheses if needed.
  fn atom(&mut self, e: &Expr) -> String {
    self.atom_in(e, false)
  }

  fn atom_in(&mut self, e: &Expr, known: bool) -> String {
    let text = self.expr(e, known);
    let whole = match &e.kind {
      ExprKind::Int(_) | ExprKind::Float(_) => !text.starts_with('-') && !text.contains(' '),
      ExprKind::Bin(..)
      | ExprKind::Cmp(..)
      | ExprKind::Logic(..)
      | ExprKind::Not(_)
      | ExprKind::Cast(_)
      | ExprKind::Struct(_)
      | ExprKind::If(..) => false,
      _ => true,
    };
    if whole { text } else { format!("({text})") }
  }

  /// `known` is whether the context gives the expression's type.
  fn expr(&mut self, e: &Expr, known: bool) -> String {
    match &e.kind {
      ExprKind::Int(n) => match &e.ty {
        Ty::Int(IntTy::I64) if known || !self.picks => n.to_string(),
        ty if !known => format!("{n} as {}", ty.name(self.program)),
        _ => n.to_string(),
      },
      ExprKind::Float(n) => match e.ty {
        Ty::Float(FloatTy::F32) if known => format!("{:?}", *n as f32),
        Ty::Float(FloatTy::F32) => format!("{:?} as f32", *n as f32),
        _ => format!("{n:?}"),
      },
      ExprKind::Bool(b) => b.to_string(),
      ExprKind::Str(s) => format!("\"{s}\""),
      ExprKind::Place(p) => self.place(p),
      ExprKind::Bin(op, a, b) => {
        let (a, b) = (self.atom_in(a, known), self.atom_in(b, known));
        format!("{a} {} {b}", op.text())
      }
      ExprKind::Cmp(op, a, b) => {
        let op = match op {
          Cmp::Eq => "==",
          Cmp::Ne => "!=",
          Cmp::Lt => "<",
          Cmp::Le => "<=",
        };
        format!("{} {op} {}", self.atom(a), self.atom(b))
      }
      ExprKind::Logic(and, a, b) => {
        let op = if *and { "&&" } else { "||" };
        format!("{} {op} {}", self.atom(a), self.atom(b))
      }
      ExprKind::Not(a) => format!("!{}", self.atom(a)),
      ExprKind::Math(name, dotted, args) => {
        let Some((first, rest)) = args.split_first() else {
          return match name.starts_with(char::is_uppercase) {
            true => format!("math.{name}"),
            false => format!("math.{name}()"),
          };
        };
        // The first picks the function, and with it the type of the rest.
        let outer = std::mem::replace(&mut self.picks, true);
        let first = match dotted {
          true => self.atom(first),
          false => self.expr(first, false),
        };
        self.picks = outer;
        let rest: Vec<String> = rest.iter().map(|a| self.expr(a, true)).collect();
        match dotted {
          true => format!("{first}.{name}({})", rest.join(", ")),
          false => format!("math.{name}({})", [vec![first], rest].concat().join(", ")),
        }
      }
      ExprKind::Cast(a) => format!("{} as {}", self.atom(a), e.ty.name(self.program)),
      ExprKind::Struct(fields) | ExprKind::Resource(_, fields) => {
        self.ty(&e.ty);
        let Ty::Struct(s) = e.ty else {
          unreachable!("a struct has a struct's type")
        };
        let (s, args) = self.program.struct_made(s);
        // Else a generic one's fields give its types.
        let known = known || args.is_empty();
        let fields: Vec<String> = (fields.iter().enumerate())
          .map(|(i, f)| format!("f{i}: {}", self.expr(f, known)))
          .collect();
        let id = match e.kind {
          ExprKind::Resource(id, _) => format!("id: {id}, "),
          _ => String::new(),
        };
        format!("S{s} {{ {id}{} }}", fields.join(", "))
      }
      ExprKind::Vec(items) if items.is_empty() && !known => self.empty(&e.ty),
      ExprKind::Map(entries) if entries.is_empty() && !known => self.empty(&e.ty),
      ExprKind::None if !known => self.empty(&e.ty),
      ExprKind::Vec(items) => {
        let items: Vec<String> = items.iter().map(|i| self.expr(i, known)).collect();
        format!("[{}]", items.join(", "))
      }
      ExprKind::Repeat(x, n) => format!("[{}; {}]", self.expr(x, known), self.expr(n, false)),
      ExprKind::Slice(a, from, to) => {
        let a = self.atom(a);
        let from = from.as_ref().map_or(String::new(), |e| self.atom(e));
        let to = to.as_ref().map_or(String::new(), |e| self.atom(e));
        format!("{a}[{from}..{to}]")
      }
      ExprKind::ByRange(a, from, to) => {
        format!("{}[({}..{})]", self.atom(a), self.atom(from), self.atom(to))
      }
      ExprKind::Index(a, i) => format!("{}[{}]", self.atom(a), self.expr(i, false)),
      ExprKind::Len(a) => format!("{}.len", self.atom(a)),
      ExprKind::ToStr(a) => {
        let value = self.atom(a);
        self.text_of(&a.ty, &value)
      }
      ExprKind::Map(entries) => {
        let entries: Vec<String> = (entries.iter())
          .map(|(k, v)| format!("{}: {}", self.expr(k, known), self.expr(v, known)))
          .collect();
        format!("[{}]", entries.join(", "))
      }
      ExprKind::Get(a, k) => format!("{}.get({})", self.atom(a), self.expr(k, true)),
      ExprKind::Has(a, k) => format!("{}.has({})", self.atom(a), self.expr(k, true)),
      ExprKind::Enum(v, items) => {
        self.ty(&e.ty);
        let Ty::Enum(id) = e.ty else {
          unreachable!("a variant has an enum's type")
        };
        let (of, args) = self.program.enum_made(id);
        // What it holds gives the types of a generic one, if all are in it.
        let mut held = BTreeSet::new();
        for t in &self.program.enums[of][*v] {
          self.program.params_in(t, &mut held);
        }
        let apart = !known && held.len() < args.len();
        let known = known || apart || args.is_empty();
        let items: Vec<String> = items.iter().map(|i| self.expr(i, known)).collect();
        let text = match items.is_empty() {
          true => format!("E{of}.V{v}"),
          false => format!("E{of}.V{v}({})", items.join(", ")),
        };
        match apart {
          true => format!("is{}({text})", self.ascribe(&e.ty)),
          false => text,
        }
      }
      ExprKind::Contains(a, x) => format!("{}.contains({})", self.atom(a), self.expr(x, true)),
      ExprKind::Find(a, x) => format!("{}.find({})", self.atom(a), self.expr(x, true)),
      ExprKind::UnwrapOr(a, x) => format!("{}.unwrap_or({})", self.atom(a), self.expr(x, true)),
      ExprKind::None => "Option.None".to_string(),
      ExprKind::Some(a) => format!("Option.Some({})", self.expr(a, known)),
      ExprKind::If(c, a, b) => format!(
        "if {} {{ {} }} else {{ {} }}",
        self.atom(c),
        self.expr(a, known),
        self.expr(b, known)
      ),
      ExprKind::Call(f, args) => {
        let program = self.program;
        let known: Vec<bool> = (program.funcs[*f].params.iter())
          .map(|(v, _)| !program.has_params(&program.vars[*v]))
          .collect();
        let first = program.funcs[*f].generics.first();
        if !first.is_some_and(|t| program.generics[*t].bound == Bound::Int) {
          return format!("fun{f}({})", self.args(args, &known));
        }
        let outer = std::mem::replace(&mut self.picks, true);
        let first = self.args(&args[..1], &known);
        self.picks = outer;
        let rest = self.args(&args[1..], &known[1..]);
        let comma = if rest.is_empty() { "" } else { ", " };
        format!("fun{f}({first}{comma}{rest})")
      }
      ExprKind::CallFn(p, args) => format!("{}({})", self.place(p), self.args(args, &[])),
      ExprKind::Shared(a) => format!("shared({})", self.expr(a, known)),
      ExprKind::Weak(a) => format!("weak({})", self.expr(a, false)),
      ExprKind::Upgrade(a) => format!("upgrade({})", self.expr(a, false)),
      ExprKind::Fn(params, body) => {
        let header = self.fn_header(&e.ty, params, known);
        let body: Vec<String> = body.iter().map(|s| self.inline(s) + " ").collect();
        format!("{header} {{ {}}}", body.join("\n"))
      }
      // The program can show whether the values are used.
      ExprKind::Of(_, a) if known && !self.program.timed => self.expr(a, true),
      ExprKind::Of(values, a) => {
        let i = self.ascribe(&e.ty);
        let values: String = values.iter().map(|v| self.expr(v, false) + ", ").collect();
        format!("is{i}({values}{})", self.expr(a, true))
      }
      ExprKind::Plain(_) => {
        let Ty::Fn(params, ret) = &e.ty else {
          unreachable!("a closure has a function's type")
        };
        let params: Vec<String> = (params.iter().enumerate())
          .map(|(i, (t, is_mut))| {
            let word = if *is_mut { "mut " } else { "" };
            self.ty(t);
            format!("{word}p{i}: {}", t.of_param(self.program))
          })
          .collect();
        let params = params.join(", ");
        match ret {
          Some(t) => {
            let value = self.program.simplest(t);
            let value = self.expr(&value, true);
            format!("fn({params}): {} {{ return {value} }}", self.ty(t))
          }
          None => format!("fn({params}) {{ }}"),
        }
      }
    }
  }

  /// The function that gives a type to its argument.
  fn ascribe(&mut self, ty: &Ty) -> usize {
    let i = self.ascribed.iter().position(|t| t == ty);
    i.unwrap_or_else(|| {
      self.ascribed.push(ty.clone());
      self.ascribed.len() - 1
    })
  }

  fn empty(&mut self, ty: &Ty) -> String {
    let i = match self.typed.iter().position(|t| t == ty) {
      Some(i) => i,
      None => {
        self.typed.push(ty.clone());
        self.typed.len() - 1
      }
    };
    format!("empty{i}()")
  }
}
