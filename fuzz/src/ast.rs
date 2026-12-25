//! The programs the fuzzer makes, and how they are written as Pithy.
//!
//! Every variable has an id of its own in the whole program, and no function
//! calls itself, so an id names one value at a time.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum IntTy {
  I64,
  I32,
  U8,
}

impl IntTy {
  pub fn name(self) -> &'static str {
    match self {
      IntTy::I64 => "i64",
      IntTy::I32 => "i32",
      IntTy::U8 => "u8",
    }
  }

  pub fn bits(self) -> i128 {
    match self {
      IntTy::I64 => 64,
      IntTy::I32 => 32,
      IntTy::U8 => 8,
    }
  }

  /// The number with its low bits kept, as this type reads them.
  pub fn wrap(self, n: i128) -> i64 {
    match self {
      IntTy::I64 => n as i64,
      IntTy::I32 => n as i32 as i64,
      IntTy::U8 => n as u8 as i64,
    }
  }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Ty {
  Int(IntTy),
  Bool,
  Str,
  Struct(usize),
  Vec(Box<Ty>),
  Opt(Box<Ty>),
}

pub const I64: Ty = Ty::Int(IntTy::I64);

impl Ty {
  pub fn vec(elem: Ty) -> Ty {
    Ty::Vec(Box::new(elem))
  }

  pub fn opt(value: Ty) -> Ty {
    Ty::Opt(Box::new(value))
  }

  fn name(&self) -> String {
    match self {
      Ty::Int(t) => t.name().to_string(),
      Ty::Bool => "bool".to_string(),
      Ty::Str => "String".to_string(),
      Ty::Struct(s) => format!("S{s}"),
      Ty::Vec(t) => format!("Vec[{}]", t.name()),
      Ty::Opt(t) => format!("Option[{}]", t.name()),
    }
  }

  /// Whether `<` works on it.
  pub fn ordered(&self) -> bool {
    match self {
      Ty::Int(_) | Ty::Bool | Ty::Str => true,
      Ty::Vec(t) => t.ordered(),
      Ty::Struct(_) | Ty::Opt(_) => false,
    }
  }

  fn structs(&self, program: &Program, into: &mut BTreeSet<usize>) {
    match self {
      Ty::Struct(s) => {
        if into.insert(*s) {
          for f in &program.structs[*s] {
            f.structs(program, into);
          }
        }
      }
      Ty::Vec(t) | Ty::Opt(t) => t.structs(program, into),
      Ty::Int(_) | Ty::Bool | Ty::Str => {}
    }
  }
}

pub type Var = usize;
pub type Block = Vec<Stmt>;

#[derive(Clone, Default)]
pub struct Program {
  /// The types of each struct's fields.
  pub structs: Vec<Vec<Ty>>,
  /// The type of each variable.
  pub vars: Vec<Ty>,
  /// Each calls only those before it. The last is `main`.
  pub funcs: Vec<Func>,
}

#[derive(Clone)]
pub struct Func {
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
}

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
  /// `let var = place.remove(at)`, or `.pop()`.
  Take {
    var: Var,
    place: Place,
    at: Option<Expr>,
  },
  /// `let var = over.map(fn(param) { body })`, or `.filter`. The body ends
  /// in a `Yield`.
  Closure {
    var: Var,
    filter: bool,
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
  Block(Block),
  Break,
  Continue,
  Return(Option<Expr>),
  /// The `return` of a closure.
  Yield(Expr),
}

impl Place {
  pub fn var(var: Var) -> Place {
    Place {
      var,
      steps: Vec::new(),
    }
  }

  fn exprs(&mut self) -> impl Iterator<Item = &mut Expr> {
    self.steps.iter_mut().filter_map(|s| match s {
      Step::Index(e) => Some(e),
      Step::Field(_) => None,
    })
  }
}

impl Expr {
  pub fn new(ty: Ty, kind: ExprKind) -> Expr {
    Expr { ty, kind }
  }

  pub fn int(n: i64) -> Expr {
    Expr::new(I64, ExprKind::Int(n))
  }

  pub fn children(&mut self) -> Vec<&mut Expr> {
    use ExprKind::*;
    match &mut self.kind {
      Int(_) | Bool(_) | Str(_) | None => vec![],
      Place(p) => p.exprs().collect(),
      Not(a) | Cast(a) | Len(a) | ToStr(a) | Some(a) => vec![a],
      Bin(_, a, b)
      | Cmp(_, a, b)
      | Logic(_, a, b)
      | Repeat(a, b)
      | Index(a, b)
      | Contains(a, b)
      | Find(a, b)
      | UnwrapOr(a, b) => vec![a, b],
      Slice(a, from, to) => std::iter::once(a)
        .chain(from)
        .chain(to)
        .map(|e| &mut **e)
        .collect(),
      If(a, b, c) => vec![a, b, c],
      Struct(items) | Vec(items) => items.iter_mut().collect(),
      Call(_, args) => {
        let mut all = vec![];
        for arg in args {
          match arg {
            Arg::Value(e) => all.push(e),
            Arg::Mut(p) => all.extend(p.exprs()),
          }
        }
        all
      }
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
      | StmtKind::Yield(e) => vec![e],
      StmtKind::Take { place, at, .. } => place.exprs().chain(at).collect(),
      StmtKind::Assign(p, _, e) => p.exprs().chain([e]).collect(),
      StmtKind::Vec(_, p, args) => p.exprs().chain(args).collect(),
      StmtKind::IfMut(_, p, ..) | StmtKind::EachMut(_, _, p, _) => p.exprs().collect(),
      StmtKind::Range(_, a, b, _) => vec![a, b],
      StmtKind::Return(e) => e.iter_mut().collect(),
      StmtKind::Block(_) | StmtKind::Break | StmtKind::Continue => vec![],
    }
  }

  pub fn blocks(&mut self) -> Vec<&mut Block> {
    match &mut self.kind {
      StmtKind::Closure { body, .. }
      | StmtKind::Range(.., body)
      | StmtKind::Each(.., body)
      | StmtKind::EachMut(.., body)
      | StmtKind::While { body, .. }
      | StmtKind::Block(body) => vec![body],
      StmtKind::If(_, a, b) | StmtKind::IfLet(_, _, a, b) | StmtKind::IfMut(_, _, a, b) => {
        vec![a, b]
      }
      _ => vec![],
    }
  }
}

impl Program {
  /// Calls `f` with each block, those inside others included.
  pub fn each_block(&mut self, f: &mut impl FnMut(&mut Block)) {
    fn walk(block: &mut Block, f: &mut impl FnMut(&mut Block)) {
      f(block);
      for b in block.iter_mut().flat_map(Stmt::blocks) {
        walk(b, f);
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

  /// The simplest value of a type.
  pub fn simplest(&self, ty: &Ty) -> Expr {
    let kind = match ty {
      Ty::Int(_) => ExprKind::Int(0),
      Ty::Bool => ExprKind::Bool(false),
      Ty::Str => ExprKind::Str(String::new()),
      Ty::Struct(s) => {
        ExprKind::Struct(self.structs[*s].iter().map(|f| self.simplest(f)).collect())
      }
      Ty::Vec(_) => ExprKind::Vec(vec![]),
      Ty::Opt(_) => ExprKind::None,
    };
    Expr::new(ty.clone(), kind)
  }

  /// The functions `main` reaches, in order.
  fn reached(&self) -> BTreeSet<usize> {
    let main = self.funcs.len() - 1;
    let (mut found, mut todo) = (BTreeSet::from([main]), vec![main]);
    while let Some(i) = todo.pop() {
      let mut one = Program {
        funcs: vec![self.funcs[i].clone()],
        ..Program::default()
      };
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
    };
    for i in self.reached() {
      w.func(i);
    }
    // An empty `[]` or `Option.None` where nothing gives its type.
    for (i, ty) in w.typed.clone().iter().enumerate() {
      w.ty(ty);
      let value = match ty {
        Ty::Vec(_) => "[]",
        _ => "Option.None",
      };
      w.put(&format!(
        "fn empty{i}(): {} {{ return {value} }}",
        ty.name()
      ));
    }
    for s in w.used.clone() {
      let fields = &self.structs[s];
      let decl: Vec<String> = (fields.iter().enumerate())
        .map(|(i, t)| format!("f{i}: {}", t.name()))
        .collect();
      w.put(&format!("struct S{s} {{ {} }}", decl.join(", ")));
      let text: Vec<String> = (0..fields.len()).map(|i| format!("x.f{i}.str()")).collect();
      let text = text.join(" + \",\" + ");
      w.put(&format!(
        "fn str(x: S{s}): String {{ return \"{{\" + {text} + \"}}\" }}"
      ));
    }
    (w.out, w.lines)
  }
}

struct Writer<'a> {
  program: &'a Program,
  out: String,
  line: usize,
  depth: usize,
  lines: HashMap<usize, usize>,
  /// The structs the program names.
  used: BTreeSet<usize>,
  /// The types whose empty value needs a function that gives its type.
  typed: Vec<Ty>,
}

impl Writer<'_> {
  fn put(&mut self, text: &str) {
    let _ = writeln!(self.out, "{:1$}{text}", "", self.depth * 2);
    self.line += 1;
  }

  fn ty(&mut self, ty: &Ty) -> String {
    ty.structs(self.program, &mut self.used);
    ty.name()
  }

  fn func(&mut self, i: usize) {
    let f = &self.program.funcs[i];
    let mut params = Vec::new();
    for (v, is_mut) in &f.params {
      let ty = self.ty(&self.program.vars[*v]);
      params.push(format!("{}x{v}: {ty}", if *is_mut { "mut " } else { "" }));
    }
    let ret = match &f.ret {
      Some(t) => format!(": {}", self.ty(t)),
      None => String::new(),
    };
    let name = match i + 1 == self.program.funcs.len() {
      true => "main".to_string(),
      false => format!("f{i}"),
    };
    self.put(&format!("fn {name}({}){ret} {{", params.join(", ")));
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
        let init = self.expr(init, *typed);
        let ty = match typed {
          true => format!(": {}", self.ty(&self.program.vars[*var])),
          false => String::new(),
        };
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
        filter,
        over,
        param,
        body,
      } => {
        let over = self.atom(over);
        let name = if *filter { "filter" } else { "map" };
        self.put(&format!("let x{var} = {over}.{name}(fn(x{param}) {{"));
        self.block(body);
        self.put("})");
      }
      StmtKind::Do(e) => {
        let e = self.expr(e, false);
        self.put(&e);
      }
      StmtKind::Print(e) => {
        let e = self.expr(e, false);
        self.put(&format!("print({e})"));
      }
      StmtKind::Assign(p, op, e) => {
        let place = self.place(p);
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
      StmtKind::Yield(e) => {
        let e = self.expr(e, false);
        self.put(&format!("return {e}"));
      }
    }
  }

  fn place(&mut self, p: &Place) -> String {
    let mut text = format!("x{}", p.var);
    for s in &p.steps {
      match s {
        Step::Field(i) => text += &format!(".f{i}"),
        Step::Index(e) => text += &format!("[{}]", self.expr(e, false)),
      }
    }
    text
  }

  /// An expression that something can follow, with parentheses if needed.
  fn atom(&mut self, e: &Expr) -> String {
    self.atom_in(e, false)
  }

  fn atom_in(&mut self, e: &Expr, known: bool) -> String {
    let text = self.expr(e, known);
    let whole = match &e.kind {
      ExprKind::Int(n) => *n >= 0 && !text.contains(' '),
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
        Ty::Int(t) if *t != IntTy::I64 && !known => format!("{n} as {}", t.name()),
        _ => n.to_string(),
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
      ExprKind::Cast(a) => format!("{} as {}", self.atom(a), e.ty.name()),
      ExprKind::Struct(fields) => {
        let ty = self.ty(&e.ty);
        let fields: Vec<String> = (fields.iter().enumerate())
          .map(|(i, f)| format!("f{i}: {}", self.expr(f, true)))
          .collect();
        format!("{ty} {{ {} }}", fields.join(", "))
      }
      ExprKind::Vec(items) if items.is_empty() && !known => self.empty(&e.ty),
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
      ExprKind::Index(a, i) => format!("{}[{}]", self.atom(a), self.expr(i, false)),
      ExprKind::Len(a) => format!("{}.len", self.atom(a)),
      ExprKind::ToStr(a) => format!("{}.str()", self.atom(a)),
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
        let args: Vec<String> = (args.iter())
          .map(|a| match a {
            Arg::Value(e) => self.expr(e, true),
            Arg::Mut(p) => format!("mut {}", self.place(p)),
          })
          .collect();
        format!("f{f}({})", args.join(", "))
      }
    }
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
