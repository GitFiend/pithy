//! Makes random programs that the compiler should accept.
//!
//! The choices lean towards what the compiler optimises: copies that share a
//! buffer until one is changed, last uses that move, parts of a `Vec` read in
//! place, and loops that index with their counter.

use std::collections::HashSet;

use crate::ast::*;
use crate::interp::{self, Stop};
use crate::rng::Rng;

/// What the code being made may do with a variable.
#[derive(Clone, Copy, PartialEq)]
enum Access {
  Change,
  Read,
  /// A name that borrows it is in scope.
  Nothing,
}

#[derive(Clone)]
struct Local {
  var: Var,
  access: Access,
}

/// The kind of type a program has the most of. A program with some of
/// everything has too little of each for two parts of it to meet.
#[derive(Clone, Copy, PartialEq)]
enum Focus {
  Any,
  Vec,
  Map,
  Enum,
}

struct Gen {
  rng: Rng,
  focus: Focus,
  program: Program,
  scope: Vec<Local>,
  next_id: usize,
  /// Statements the function can still have.
  left: usize,
  /// In a loop, whether `continue` is allowed.
  in_loop: Option<bool>,
  /// The return type, where `return` is allowed.
  returns: Option<Option<Ty>>,
  /// In a loop over a `Map`, whose order may not show: no prints or calls.
  quiet: bool,
  /// A statement to follow the one just made.
  then: Option<Stmt>,
}

/// How many programs are made for each one that is used. Making one costs
/// far less than building it.
const TRIES: usize = 12;

/// The program of a seed: of a few, the one that runs the most of its
/// statements. It ends, and does not run for long.
pub fn program(seed: u64) -> Program {
  let mut rng = Rng::new(seed);
  // The same for each, as programs of one kind can run more than others.
  let focus = *rng.pick(&[Focus::Any, Focus::Vec, Focus::Map, Focus::Enum]);
  let mut best: Option<(usize, Program)> = None;
  for _ in 0..TRIES {
    if let Some((ran, program)) = one(rng.next(), focus)
      && best.as_ref().is_none_or(|(most, _)| ran > *most)
    {
      best = Some((ran, program));
    }
  }
  best.map_or_else(|| self::program(rng.next()), |(_, p)| p)
}

fn one(seed: u64, focus: Focus) -> Option<(usize, Program)> {
  let mut g = Gen {
    rng: Rng::new(seed),
    focus,
    program: Program::default(),
    scope: Vec::new(),
    next_id: 0,
    left: 0,
    in_loop: None,
    returns: None,
    quiet: false,
    then: None,
  };
  g.whole();
  let program = g.repair()?;
  let ran = interp::run(&program).ok()?.ran;
  Some((ran, program))
}

impl Gen {
  fn whole(&mut self) {
    for i in 0..1 + self.rng.below(3) {
      let fields = (0..1 + self.rng.below(4)).map(|_| self.ty(2, i)).collect();
      self.program.structs.push(fields);
    }
    let enums = match self.focus {
      Focus::Enum => 1 + self.rng.below(2),
      _ => self.rng.below(3),
    };
    for e in 0..enums {
      let mut variants = vec![vec![]];
      // While its variants are made, the enum is there to be contained.
      self.program.enums.push(variants.clone());
      for _ in 0..1 + self.rng.below(3) {
        let holds = (0..self.rng.below(3)).map(|_| match self.rng.below(10) {
          0..4 => Ty::Enum(e),
          4 => Ty::vec(Ty::Enum(e)),
          _ => self.ty(1, self.program.structs.len()),
        });
        variants.push(holds.collect());
      }
      self.program.enums[e] = variants;
    }
    for _ in 0..self.rng.below(5) {
      self.func();
    }
    self.left = 45;
    self.returns = None;
    let mut body = Vec::new();
    for _ in 0..3 {
      let ty = self.any_ty();
      let s = self.declare(ty, true);
      body.push(s);
    }
    self.stmts(&mut body, 3);
    // Leaving some out lets their last use be earlier.
    for local in self.scope.clone() {
      if self.rng.percent(60) {
        let e = self.read(Place::var(local.var));
        body.push(self.stmt(StmtKind::Print(e)));
      }
    }
    self.program.funcs.push(Func {
      params: vec![],
      ret: None,
      body,
    });
  }

  /// Takes out most of the statements that trap, which would leave the rest
  /// of the program unused. `None` for a program that runs too long.
  fn repair(mut self) -> Option<Program> {
    // Traps in loops are kept more often: a trap has to survive the passes
    // that take checks out of loops.
    let mut in_loops = HashSet::new();
    self.program.each_block(&mut |block| {
      for s in block {
        if let StmtKind::Range(.., body) | StmtKind::While { body, .. } = &s.kind {
          in_loops.extend(body.iter().map(|s| s.id));
        }
      }
    });
    // Which entry of a `Map` traps first shows its order.
    let mut unordered = HashSet::new();
    self.program.each_block(&mut |block| {
      for s in block {
        if matches!(s.kind, StmtKind::EachMap(..) | StmtKind::EachMapMut(..)) {
          ids(s, &mut unordered);
        }
      }
    });
    for _ in 0..300 {
      let at = match interp::run(&self.program) {
        Ok(outcome) => match outcome.trap {
          Some((_, at)) => {
            let keep = match in_loops.contains(&at) {
              _ if unordered.contains(&at) => 0,
              true => 40,
              false => 3,
            };
            if self.rng.percent(keep) {
              return Some(self.program);
            }
            at
          }
          None => return Some(self.program),
        },
        Err(failed) => match failed.stop {
          Stop::Fuel => failed.at,
          Stop::Trap(_) | Stop::Invalid => return None,
        },
      };
      defuse(&mut self.program, at);
    }
    None
  }

  fn stmt(&mut self, kind: StmtKind) -> Stmt {
    self.next_id += 1;
    Stmt {
      id: self.next_id,
      kind,
    }
  }

  fn new_var(&mut self, ty: Ty) -> Var {
    self.program.vars.push(ty);
    self.program.vars.len() - 1
  }

  fn show(&mut self, var: Var, access: Access) {
    self.scope.push(Local { var, access });
  }

  // ---- types ----

  /// A type that uses only the first `structs` structs.
  fn ty(&mut self, depth: usize, structs: usize) -> Ty {
    if depth > 0 && self.rng.percent(35) {
      match self.focus {
        Focus::Vec => return Ty::vec(self.ty(depth - 1, structs)),
        Focus::Map => return self.map_ty(depth, structs),
        Focus::Enum if !self.program.enums.is_empty() => {
          return Ty::Enum(self.rng.below(self.program.enums.len()));
        }
        Focus::Enum | Focus::Any => {}
      }
    }
    match self.rng.below(100) {
      0..30 => I64,
      30..36 => Ty::Int(IntTy::I32),
      36..42 => Ty::Int(IntTy::U8),
      42..48 => Ty::Bool,
      48..62 => Ty::Str,
      _ if depth == 0 => I64,
      62..74 if structs > 0 => Ty::Struct(self.rng.below(structs)),
      74..79 => Ty::opt(self.ty(depth - 1, structs)),
      79..84 if !self.program.enums.is_empty() => {
        Ty::Enum(self.rng.below(self.program.enums.len()))
      }
      84..91 => self.map_ty(depth, structs),
      _ => Ty::vec(self.ty(depth - 1, structs)),
    }
  }

  fn map_ty(&mut self, depth: usize, structs: usize) -> Ty {
    let key = match self.rng.below(10) {
      0..5 => Ty::Str,
      5..8 => I64,
      8 => Ty::Int(IntTy::U8),
      _ => Ty::vec(I64),
    };
    Ty::Map(Box::new(key), Box::new(self.ty(depth - 1, structs)))
  }

  fn any_ty(&mut self) -> Ty {
    // A `Vec` is what most of the optimisations are for.
    let ty = self.ty(2, self.program.structs.len());
    if matches!(self.focus, Focus::Any | Focus::Vec) && self.rng.percent(25) {
      Ty::vec(ty)
    } else {
      ty
    }
  }

  // ---- functions ----

  fn func(&mut self) {
    self.scope.clear();
    let mut params = Vec::new();
    for _ in 0..self.rng.below(4) {
      let ty = self.any_ty();
      let var = self.new_var(ty);
      let is_mut = self.rng.percent(45);
      let access = if is_mut { Access::Change } else { Access::Read };
      self.show(var, access);
      params.push((var, is_mut));
    }
    let ret = self.rng.percent(75).then(|| self.any_ty());
    self.returns = Some(ret.clone());
    self.left = 8;
    let mut body = Vec::new();
    self.stmts(&mut body, 2);
    if let Some(ty) = &ret {
      let e = self.expr(ty, 2);
      body.push(self.stmt(StmtKind::Return(Some(e))));
    }
    self.scope.clear();
    self.program.funcs.push(Func { params, ret, body });
  }

  // ---- places ----

  /// Every way to a value of a type inside one of another, with indexes to
  /// be filled in.
  fn ways(&self, from: &Ty, want: &Ty, depth: usize, way: &mut Vec<Step>, out: &mut Vec<Place>) {
    if from == want {
      out.push(Place {
        var: 0,
        steps: way.clone(),
      });
    }
    if depth == 0 {
      return;
    }
    match from {
      Ty::Struct(s) => {
        for (i, f) in self.program.structs[*s].iter().enumerate() {
          way.push(Step::Field(i));
          self.ways(f, want, depth - 1, way, out);
          way.pop();
        }
      }
      Ty::Vec(t) => {
        way.push(Step::Index(Expr::int(0)));
        self.ways(t, want, depth - 1, way, out);
        way.pop();
      }
      Ty::Map(_, t) => {
        way.push(Step::Key(Expr::int(0)));
        self.ways(t, want, depth - 1, way, out);
        way.pop();
      }
      _ => {}
    }
  }

  /// A place of a type that `ok` accepts, in a variable that can be used so.
  fn place(
    &mut self,
    access: Access,
    ok: impl Fn(&Ty) -> bool,
    not: &[Var],
  ) -> Option<(Place, Ty)> {
    let mut wanted: Vec<Ty> = Vec::new();
    let mut found: Vec<(Place, Ty)> = Vec::new();
    for local in &self.scope {
      let usable = match access {
        Access::Change => local.access == Access::Change,
        _ => local.access != Access::Nothing,
      };
      if !usable || not.contains(&local.var) {
        continue;
      }
      let ty = &self.program.vars[local.var];
      wanted.clear();
      self.parts(ty, 3, &mut wanted);
      for want in wanted.iter().filter(|t| ok(t)) {
        let mut out = Vec::new();
        self.ways(ty, want, 3, &mut Vec::new(), &mut out);
        for mut p in out {
          p.var = local.var;
          found.push((p, want.clone()));
        }
      }
    }
    if found.is_empty() {
      return None;
    }
    let (mut place, ty) = found.swap_remove(self.rng.below(found.len()));
    for i in 0..place.steps.len() {
      let of = Place {
        var: place.var,
        steps: place.steps[..i].to_vec(),
      };
      match place.steps[i] {
        Step::Index(_) => place.steps[i] = Step::Index(self.index(of)),
        Step::Key(_) => {
          let Ty::Map(key, value) = self.type_of(&of) else {
            unreachable!("the place has the steps of its type")
          };
          let key = self.key(&key, i == 0);
          place.steps[i] = match self.rng.percent(50) {
            true => Step::KeyOr(key, self.fallback(&value)),
            false => Step::Key(key),
          };
        }
        _ => {}
      }
    }
    Some((place, ty))
  }

  /// The types of a value and its parts, each once.
  fn parts(&self, ty: &Ty, depth: usize, out: &mut Vec<Ty>) {
    if !out.contains(ty) {
      out.push(ty.clone());
    }
    if depth > 0 {
      match ty {
        Ty::Struct(s) => {
          for f in &self.program.structs[*s] {
            self.parts(f, depth - 1, out);
          }
        }
        Ty::Vec(t) | Ty::Map(_, t) => self.parts(t, depth - 1, out),
        _ => {}
      }
    }
  }

  fn type_of(&self, p: &Place) -> Ty {
    self.program.type_of(p).clone()
  }

  /// A small value that uses no place, which could need another fallback.
  fn fallback(&mut self, ty: &Ty) -> Expr {
    match ty {
      Ty::Int(_) => Expr::new(ty.clone(), ExprKind::Int(self.rng.below(4) as i64)),
      Ty::Vec(t) => {
        let items = (0..self.rng.below(3)).map(|_| self.fallback(t)).collect();
        Expr::new(ty.clone(), ExprKind::Vec(items))
      }
      _ => self.program.simplest(ty),
    }
  }

  /// A key: a variable or a literal, from few enough that they are often
  /// there. With `part`, it can be a part of a `String`.
  fn key(&mut self, ty: &Ty, part: bool) -> Expr {
    let vars: Vec<Var> = (self.scope.iter())
      .filter(|l| l.access != Access::Nothing && self.program.vars[l.var] == *ty)
      .map(|l| l.var)
      .collect();
    if !vars.is_empty() && self.rng.percent(50) {
      let var = *self.rng.pick(&vars);
      let e = self.read(Place::var(var));
      if part && *ty == Ty::Str && self.rng.percent(30) {
        let to = Expr::int(1);
        return Expr::new(
          Ty::Str,
          ExprKind::Slice(Box::new(e), None, Some(Box::new(to))),
        );
      }
      return e;
    }
    let kind = match ty {
      Ty::Str => ExprKind::Str(self.rng.pick(&["a", "b", "key"]).to_string()),
      Ty::Vec(_) => ExprKind::Vec((0..self.rng.below(3)).map(|_| Expr::int(0)).collect()),
      _ => ExprKind::Int(self.rng.below(4) as i64),
    };
    Expr::new(ty.clone(), kind)
  }

  fn read(&self, p: Place) -> Expr {
    Expr::new(self.type_of(&p), ExprKind::Place(p))
  }

  /// A variable that holds an `i64` itself.
  fn number(&mut self) -> Option<Expr> {
    let vars: Vec<Var> = (self.scope.iter())
      .filter(|l| l.access != Access::Nothing && self.program.vars[l.var] == I64)
      .map(|l| l.var)
      .collect();
    if vars.is_empty() {
      return None;
    }
    // The nearest is often a loop's counter.
    let var = match self.rng.percent(50) {
      true => vars[vars.len() - 1],
      false => *self.rng.pick(&vars),
    };
    Some(self.read(Place::var(var)))
  }

  fn small(&mut self) -> Expr {
    Expr::int(self.rng.below(4) as i64)
  }

  fn bin(&self, op: Op, a: Expr, b: Expr) -> Expr {
    Expr::new(a.ty.clone(), ExprKind::Bin(op, Box::new(a), Box::new(b)))
  }

  /// An index into `of`: simple, as the loop passes look for, and with no
  /// call, since the guide does not say what a call in one can see.
  fn index(&mut self, of: Place) -> Expr {
    let small = self.small();
    match (self.rng.below(100), self.number()) {
      (0..45, Some(n)) => n,
      (45..60, Some(n)) => {
        let op = *self.rng.pick(&[Op::Add, Op::Sub]);
        self.bin(op, n, small)
      }
      (60..68, Some(n)) => {
        let times = self.bin(Op::Mul, n, small);
        let more = self.number().unwrap_or(Expr::int(1));
        self.bin(Op::Add, times, more)
      }
      (68..78, _) => {
        let of = self.read(of);
        let len = Expr::new(I64, ExprKind::Len(Box::new(of)));
        self.bin(Op::Sub, len, Expr::int(1))
      }
      _ => small,
    }
  }

  // ---- expressions ----

  fn literal(&mut self, ty: &Ty, depth: usize) -> Expr {
    let kind = match ty {
      Ty::Int(t) => ExprKind::Int(match (self.rng.below(20), t) {
        (0, IntTy::I64) => i64::MAX,
        (1, IntTy::I64) => i64::MIN,
        (0, IntTy::I32) => i32::MAX as i64,
        (1, IntTy::I32) => i32::MIN as i64,
        (0..4, IntTy::U8) => 255,
        (2..5, IntTy::I64 | IntTy::I32) => -(self.rng.below(5) as i64),
        _ => self.rng.below(12) as i64,
      }),
      Ty::Bool => ExprKind::Bool(self.rng.percent(50)),
      Ty::Str => {
        let words = [
          "",
          "a",
          "b",
          "cd",
          "key",
          "é",
          "long text, past any short form",
        ];
        ExprKind::Str(self.rng.pick(&words).to_string())
      }
      Ty::Struct(s) => {
        let fields = self.program.structs[*s].clone();
        ExprKind::Struct(fields.iter().map(|f| self.sub(f, depth)).collect())
      }
      Ty::Vec(t) => ExprKind::Vec((0..self.rng.below(5)).map(|_| self.sub(t, depth)).collect()),
      Ty::Map(k, v) => {
        let entries = (0..self.rng.below(5)).map(|_| (self.key(k, false), self.sub(v, depth)));
        ExprKind::Map(entries.collect())
      }
      Ty::Enum(e) => {
        // One that contains itself has to end.
        let variants = self.program.enums[*e].clone();
        let variant = if depth == 0 {
          0
        } else {
          self.rng.below(variants.len())
        };
        let holds = variants[variant].iter().map(|t| self.sub(t, depth));
        ExprKind::Enum(variant, holds.collect())
      }
      Ty::Opt(_) if self.rng.percent(30) => ExprKind::None,
      Ty::Opt(t) => ExprKind::Some(Box::new(self.sub(t, depth))),
    };
    Expr::new(ty.clone(), kind)
  }

  fn sub(&mut self, ty: &Ty, depth: usize) -> Expr {
    self.expr(ty, depth.saturating_sub(1))
  }

  fn boxed(&mut self, ty: &Ty, depth: usize) -> Box<Expr> {
    Box::new(self.sub(ty, depth))
  }

  /// An expression that changes no variable.
  fn expr(&mut self, ty: &Ty, depth: usize) -> Expr {
    if self.rng.percent(if depth == 0 { 80 } else { 45 })
      && let Some((p, _)) = self.place(Access::Read, |t| t == ty, &[])
    {
      return self.read(p);
    }
    if depth == 0 || self.rng.percent(25) {
      return self.literal(ty, depth);
    }
    if self.rng.percent(20)
      && let Some(call) = self.call(ty, false)
    {
      return call;
    }
    if self.rng.percent(12) {
      let cond = self.boxed(&Ty::Bool, depth);
      let (a, b) = (self.boxed(ty, depth), self.boxed(ty, depth));
      return Expr::new(ty.clone(), ExprKind::If(cond, a, b));
    }
    if self.rng.percent(6) {
      let from = self.boxed(&Ty::opt(ty.clone()), depth);
      let other = self.boxed(ty, depth);
      return Expr::new(ty.clone(), ExprKind::UnwrapOr(from, other));
    }
    let kind = match ty {
      Ty::Int(t) => self.int(*t, depth),
      Ty::Bool => self.bool(depth),
      Ty::Str => match self.rng.below(3) {
        0 => {
          let of = self.small_ty();
          ExprKind::ToStr(self.boxed(&of, depth))
        }
        1 => self.slice(ty, depth),
        _ => ExprKind::Bin(Op::Add, self.boxed(ty, depth), self.boxed(ty, depth)),
      },
      Ty::Vec(t) => match self.rng.below(5) {
        0 => {
          let n = self.small();
          ExprKind::Repeat(self.boxed(t, depth), Box::new(n))
        }
        1..4 => self.slice(ty, depth),
        _ => return self.literal(ty, depth),
      },
      Ty::Opt(t) if **t == I64 && self.rng.percent(50) => {
        let of = self.small_ty();
        let v = self.boxed(&Ty::vec(of.clone()), depth);
        ExprKind::Find(v, self.boxed(&of, depth))
      }
      Ty::Opt(t) if self.rng.percent(50) => {
        let (k, of) = self.map_of(t, depth);
        ExprKind::Get(of, k)
      }
      Ty::Struct(_) | Ty::Opt(_) | Ty::Map(..) | Ty::Enum(_) => return self.literal(ty, depth),
    };
    Expr::new(ty.clone(), kind)
  }

  /// A `Map` with values of a type, and a key for it.
  fn map_of(&mut self, value: &Ty, depth: usize) -> (Box<Expr>, Box<Expr>) {
    let key = self.rng.pick(&[Ty::Str, I64]).clone();
    let k = Box::new(self.key(&key, true));
    let of = Ty::Map(Box::new(key), Box::new(value.clone()));
    (k, self.boxed(&of, depth))
  }

  fn small_ty(&mut self) -> Ty {
    self.ty(1, self.program.structs.len())
  }

  fn int(&mut self, t: IntTy, depth: usize) -> ExprKind {
    let ty = Ty::Int(t);
    match self.rng.below(10) {
      0..2 if t == IntTy::I64 => {
        let of = match self.rng.below(10) {
          0..2 => Ty::Str,
          2..4 => Ty::Map(Box::new(Ty::Str), Box::new(self.small_ty())),
          _ => Ty::vec(self.small_ty()),
        };
        ExprKind::Len(self.boxed(&of, depth))
      }
      2 => {
        let of = if t == IntTy::U8 { Ty::Str } else { Ty::vec(ty) };
        // A place with an index is a `Place`; this indexes any value.
        let (of, i) = (self.slice(&of, depth), self.small());
        let of = Expr::new(
          if t == IntTy::U8 {
            Ty::Str
          } else {
            Ty::vec(Ty::Int(t))
          },
          of,
        );
        ExprKind::Index(Box::new(of), Box::new(i))
      }
      3 => {
        let from = *self.rng.pick(&[IntTy::I64, IntTy::I32, IntTy::U8]);
        ExprKind::Cast(self.boxed(&Ty::Int(from), depth))
      }
      4 => {
        let op = *self.rng.pick(&[Op::Shl, Op::Shr]);
        let by = Expr::new(ty.clone(), ExprKind::Int(self.rng.below(8) as i64));
        ExprKind::Bin(op, self.boxed(&ty, depth), Box::new(by))
      }
      n => {
        let ops: &[Op] = match n {
          5..8 => &[Op::Add, Op::Sub, Op::Mul],
          8 => &[Op::WrapAdd, Op::WrapSub, Op::WrapMul],
          _ => &[Op::Div, Op::Rem, Op::And, Op::Or, Op::Xor],
        };
        let op = *self.rng.pick(ops);
        ExprKind::Bin(op, self.boxed(&ty, depth), self.boxed(&ty, depth))
      }
    }
  }

  fn bool(&mut self, depth: usize) -> ExprKind {
    match self.rng.below(10) {
      0 => ExprKind::Not(self.boxed(&Ty::Bool, depth)),
      1..3 => {
        let and = self.rng.percent(50);
        let (a, b) = (self.boxed(&Ty::Bool, depth), self.boxed(&Ty::Bool, depth));
        ExprKind::Logic(and, a, b)
      }
      4 => {
        let value = self.small_ty();
        let (k, of) = self.map_of(&value, depth);
        ExprKind::Has(of, k)
      }
      3 => {
        let of = self.small_ty();
        let v = self.boxed(&Ty::vec(of.clone()), depth);
        ExprKind::Contains(v, self.boxed(&of, depth))
      }
      _ => {
        let of = self.any_ty();
        let ops: &[Cmp] = match of.ordered() {
          true => &[Cmp::Eq, Cmp::Ne, Cmp::Lt, Cmp::Le],
          false => &[Cmp::Eq, Cmp::Ne],
        };
        let op = *self.rng.pick(ops);
        ExprKind::Cmp(op, self.boxed(&of, depth), self.boxed(&of, depth))
      }
    }
  }

  /// A part of a `Vec` or a `String`.
  fn slice(&mut self, ty: &Ty, depth: usize) -> ExprKind {
    let of = self.boxed(ty, depth);
    let from = self.rng.percent(60).then(|| {
      let n = self.rng.below(3) as i64;
      Box::new(Expr::int(n))
    });
    let to = self.rng.percent(40).then(|| {
      let n = self.number();
      Box::new(match n {
        Some(n) if self.rng.percent(40) => n,
        _ => Expr::int(1 + self.rng.below(4) as i64),
      })
    });
    ExprKind::Slice(of, from, to)
  }

  /// A call of a function that gives `ty`. With `changes`, of one that has a
  /// `mut` parameter, and otherwise of one that has none.
  fn call(&mut self, ty: &Ty, changes: bool) -> Option<Expr> {
    let fits: Vec<usize> = (0..self.program.funcs.len())
      .filter(|&f| self.program.funcs[f].ret.as_ref() == Some(ty))
      .filter(|&f| self.changes(f) == changes)
      .collect();
    if fits.is_empty() {
      return None;
    }
    let f = *self.rng.pick(&fits);
    self.call_of(f)
  }

  fn changes(&self, f: usize) -> bool {
    self.program.funcs[f].params.iter().any(|(_, m)| *m)
  }

  fn call_of(&mut self, f: usize) -> Option<Expr> {
    if self.quiet {
      return None;
    }
    let func = &self.program.funcs[f];
    let ty = func.ret.clone().unwrap_or(Ty::Bool);
    let mut args = Vec::new();
    // Two `mut` arguments may not overlap.
    let mut borrowed = Vec::new();
    for (param, is_mut) in func.params.clone() {
      let want = self.program.vars[param].clone();
      args.push(if is_mut {
        let (p, _) = self.place(Access::Change, |t| *t == want, &borrowed)?;
        borrowed.push(p.var);
        Arg::Mut(p)
      } else {
        Arg::Value(self.expr(&want, 1))
      });
    }
    Some(Expr::new(ty, ExprKind::Call(f, args)))
  }

  // ---- statements ----

  /// Declares a variable, or prints one.
  fn declare(&mut self, ty: Ty, mutable: bool) -> Stmt {
    let init = match self.call(&ty, true) {
      Some(call) if self.rng.percent(40) => call,
      _ => self.expr(&ty, 2),
    };
    let var = self.new_var(ty);
    let access = if mutable {
      Access::Change
    } else {
      Access::Read
    };
    self.show(var, access);
    let typed = self.rng.percent(40);
    self.stmt(StmtKind::Let {
      var,
      mutable,
      typed,
      init,
    })
  }

  /// A block whose variables end with it, in which `vars` are declared.
  fn body(&mut self, depth: usize, vars: &[(Var, Access)]) -> Block {
    let scope = self.scope.len();
    for (var, access) in vars {
      self.show(*var, *access);
    }
    let mut out = Vec::new();
    self.stmts(&mut out, depth);
    if self.scope.len() > scope && !self.quiet && self.rng.percent(25) {
      let var = self.scope[self.scope.len() - 1].var;
      // Not after a statement that leaves, where nothing can follow.
      if !matches!(
        out.last().map(|s| &s.kind),
        Some(StmtKind::Break | StmtKind::Continue | StmtKind::Return(_))
      ) {
        let e = self.read(Place::var(var));
        out.push(self.stmt(StmtKind::Print(e)));
      }
    }
    self.scope.truncate(scope);
    out
  }

  fn loop_body(&mut self, depth: usize, vars: &[(Var, Access)], skips: bool) -> Block {
    let outer = self.in_loop.replace(skips);
    let body = self.body(depth, vars);
    self.in_loop = outer;
    body
  }

  /// Runs `f` while a variable can be used only as `access` says.
  fn limit<T>(&mut self, vars: &[Var], access: Access, f: impl FnOnce(&mut Gen) -> T) -> T {
    let before = self.scope.clone();
    for l in &mut self.scope {
      if vars.contains(&l.var) && l.access != Access::Nothing {
        l.access = access;
      }
    }
    let result = f(self);
    self.scope = before;
    result
  }

  fn stmts(&mut self, out: &mut Block, depth: usize) {
    let most = if depth >= 3 {
      self.left
    } else {
      1 + self.rng.below(4)
    };
    for _ in 0..most {
      if self.left == 0 {
        return;
      }
      self.left -= 1;
      let Some(s) = self.one(depth) else { continue };
      let leaves = matches!(
        s.kind,
        StmtKind::Break | StmtKind::Continue | StmtKind::Return(_)
      );
      out.push(s);
      out.extend(self.then.take());
      if leaves {
        return;
      }
    }
  }

  fn one(&mut self, depth: usize) -> Option<Stmt> {
    if depth > 0 && self.rng.percent(20) {
      let kind = match self.focus {
        Focus::Enum => self.a_match(depth - 1, &[], false),
        Focus::Map if self.rng.percent(50) => self.map_loop(depth - 1),
        Focus::Map => self.fill(),
        Focus::Any | Focus::Vec => None,
      };
      if let Some(kind) = kind {
        return Some(self.stmt(kind));
      }
    }
    let kind = match self.rng.below(100) {
      0..18 => {
        let ty = self.any_ty();
        let mutable = self.rng.percent(65);
        return Some(self.declare(ty, mutable));
      }
      18..30 => {
        // Often a whole variable, whose copy then shares its buffer.
        let (p, ty) = self.place(Access::Read, |t| !matches!(t, Ty::Int(_) | Ty::Bool), &[])?;
        let from = p.var;
        let init = self.read(p);
        let var = self.new_var(ty);
        self.show(var, Access::Change);
        // What a copy shares shows once either side changes.
        let side = if self.rng.percent(60) { var } else { from };
        self.then = self.change(side);
        StmtKind::Let {
          var,
          mutable: true,
          typed: false,
          init,
        }
      }
      30..42 => return self.assign(&[], false),
      42..58 => return self.vec_stmt(&[]),
      58..62 => {
        let list = |t: &Ty| matches!(t, Ty::Vec(_) | Ty::Map(..));
        let (place, ty) = self.place(Access::Change, list, &[])?;
        if let Ty::Map(key, value) = ty {
          let at = Some(self.key(&key, false));
          let var = self.new_var(Ty::Opt(value));
          self.show(var, Access::Read);
          return Some(self.stmt(StmtKind::Take { var, place, at }));
        }
        let Ty::Vec(elem) = ty else { return None };
        let at = self.rng.percent(50).then(|| self.index(place.clone()));
        let var = self.new_var(match at {
          Some(_) => *elem,
          None => Ty::Opt(elem),
        });
        self.show(var, Access::Read);
        StmtKind::Take { var, place, at }
      }
      62..68 => {
        let calls: Vec<usize> = (0..self.program.funcs.len())
          .filter(|&f| self.changes(f))
          .collect();
        if calls.is_empty() {
          return None;
        }
        let f = *self.rng.pick(&calls);
        StmtKind::Do(self.call_of(f)?)
      }
      68..72 if !self.quiet => {
        let ty = self.any_ty();
        StmtKind::Print(self.expr(&ty, 2))
      }
      72..74 => match (self.in_loop, &self.returns) {
        (Some(true), _) if self.rng.percent(40) => StmtKind::Continue,
        (Some(_), _) => StmtKind::Break,
        (None, Some(ret)) if depth < 2 => {
          let ret = ret.clone();
          StmtKind::Return(ret.map(|t| self.expr(&t, 1)))
        }
        _ => return None,
      },
      _ if depth == 0 => return None,
      74..79 => self.closure(depth - 1)?,
      79 => StmtKind::Block(self.body(depth - 1, &[])),
      80..84 => {
        let c = self.expr(&Ty::Bool, 2);
        let a = self.body(depth - 1, &[]);
        let b = match self.rng.percent(40) {
          true => self.body(depth - 1, &[]),
          false => vec![],
        };
        StmtKind::If(c, a, b)
      }
      84..87 => self.if_some(depth - 1)?,
      87..91 => self.a_match(depth - 1, &[], false)?,
      91..93 => self.map_loop(depth - 1)?,
      93 => self.fill()?,
      _ => self.a_loop(depth - 1)?,
    };
    Some(self.stmt(kind))
  }

  /// A statement that uses the element at a loop's counter, which is what
  /// the passes that take checks out of loops look for.
  fn element(&mut self, counter: Var) -> Option<Stmt> {
    let numbers = |t: &Ty| matches!(t, Ty::Vec(t) if matches!(**t, Ty::Int(_)));
    let n = self.read(Place::var(counter));
    let at = match self.rng.below(5) {
      0 => {
        let by = self.small();
        self.bin(Op::Add, n, by)
      }
      1 => {
        let by = self.small();
        self.bin(Op::Sub, n, by)
      }
      2 => {
        let row = self.number()?;
        let row = self.bin(Op::Mul, row, Expr::int(2));
        self.bin(Op::Add, row, n)
      }
      _ => n,
    };
    let changes = self.rng.percent(60);
    let access = if changes {
      Access::Change
    } else {
      Access::Read
    };
    let (mut p, _) = self.place(access, numbers, &[])?;
    p.steps.push(Step::Index(at));
    let ty = self.type_of(&p);
    let op = *self.rng.pick(&[Op::Add, Op::Sub, Op::WrapMul]);
    let kind = if changes {
      let e = self.expr(&ty, 1);
      StmtKind::Assign(p, self.rng.percent(60).then_some(op), e)
    } else {
      let (total, _) = self.place(Access::Change, |t| *t == ty, &[])?;
      StmtKind::Assign(total, Some(op), self.read(p))
    };
    Some(self.stmt(kind))
  }

  /// Changes a variable, or a part of it, but does not replace it.
  fn change(&mut self, var: Var) -> Option<Stmt> {
    let others: Vec<Var> = (self.scope.iter())
      .map(|l| l.var)
      .filter(|v| *v != var)
      .collect();
    for _ in 0..6 {
      let made = match self.rng.below(3) {
        0 => self.assign(&others, true),
        1 => self.vec_stmt(&others),
        _ => {
          let kind = self.a_match(0, &others, true);
          kind.map(|k| self.stmt(k))
        }
      };
      if made.is_some() {
        return made;
      }
    }
    None
  }

  /// Stores a value in a place, not in the variables `not`. With `part`,
  /// only in a part of a variable.
  fn assign(&mut self, not: &[Var], part: bool) -> Option<Stmt> {
    let (mut p, ty) = self.place(Access::Change, |_| true, not)?;
    if part && p.steps.is_empty() {
      return None;
    }
    let e = self.expr(&ty, 2);
    let op = match ty {
      Ty::Int(_) if self.rng.percent(60) => {
        let ops = [Op::Add, Op::Sub, Op::Mul, Op::WrapAdd, Op::Xor];
        Some(*self.rng.pick(&ops))
      }
      Ty::Str if self.rng.percent(60) => Some(Op::Add),
      _ => None,
    };
    // Storing a value needs no fallback, and has no way to write one.
    if op.is_none()
      && let Some(Step::KeyOr(k, _)) = p.steps.last().cloned()
    {
      p.steps.pop();
      p.steps.push(Step::Key(k));
    }
    Some(self.stmt(StmtKind::Assign(p, op, e)))
  }

  fn vec_stmt(&mut self, not: &[Var]) -> Option<Stmt> {
    let (p, ty) = self.place(Access::Change, |t| matches!(t, Ty::Vec(_)), not)?;
    let Ty::Vec(elem) = &ty else { return None };
    let (op, args) = match self.rng.below(20) {
      0..9 => (VecOp::Push, vec![self.expr(elem, 2)]),
      9..11 => (VecOp::Append, vec![self.expr(&ty, 2)]),
      11..13 => {
        let i = self.index(p.clone());
        (VecOp::Insert, vec![i, self.expr(elem, 1)])
      }
      13 => {
        let i = self.small();
        (VecOp::Overwrite, vec![i, self.expr(&ty, 1)])
      }
      14 => (VecOp::Truncate, vec![self.small()]),
      15..17 => {
        let i = self.index(p.clone());
        (VecOp::Swap, vec![i, self.index(p.clone())])
      }
      17 => (VecOp::Reverse, vec![]),
      18 if elem.ordered() => (VecOp::Sort, vec![]),
      _ => (VecOp::Clear, vec![]),
    };
    Some(self.stmt(StmtKind::Vec(op, p, args)))
  }

  fn closure(&mut self, depth: usize) -> Option<StmtKind> {
    let (p, ty) = self.place(Access::Read, |t| matches!(t, Ty::Vec(_)), &[])?;
    let Ty::Vec(elem) = &ty else { return None };
    let over = match self.rng.percent(60) {
      true => self.read(p),
      false => self.expr(&ty, 1),
    };
    let param = self.new_var((**elem).clone());
    let filter = self.rng.percent(40);
    let gives = if filter { Ty::Bool } else { self.small_ty() };
    // In a closure, `return` and `break` are its own.
    let (in_loop, returns) = (self.in_loop.take(), self.returns.take());
    let scope = self.scope.len();
    self.show(param, Access::Read);
    let mut body = Vec::new();
    if self.rng.percent(50) {
      self.stmts(&mut body, depth);
    }
    let e = self.expr(&gives, 2);
    body.push(self.stmt(StmtKind::Yield(e)));
    self.scope.truncate(scope);
    (self.in_loop, self.returns) = (in_loop, returns);
    let var = self.new_var(if filter { ty } else { Ty::vec(gives) });
    self.show(var, Access::Read);
    Some(StmtKind::Closure {
      var,
      filter,
      over,
      param,
      body,
    })
  }

  fn if_some(&mut self, depth: usize) -> Option<StmtKind> {
    let is_opt = |t: &Ty| matches!(t, Ty::Opt(_));
    if self.rng.percent(60)
      && let Some((p, Ty::Opt(t))) = self.place(Access::Change, is_opt, &[])
    {
      let var = self.new_var(*t);
      let root = [p.var];
      let a = self.limit(&root, Access::Nothing, |g| {
        g.body(depth, &[(var, Access::Change)])
      });
      let b = self.limit(&root, Access::Nothing, |g| g.body(depth, &[]));
      return Some(StmtKind::IfMut(var, p, a, b));
    }
    let (p, ty) = self.place(Access::Read, is_opt, &[])?;
    let Ty::Opt(t) = ty else { return None };
    let e = self.read(p);
    let var = self.new_var(*t);
    let a = self.body(depth, &[(var, Access::Read)]);
    let b = self.body(depth, &[]);
    Some(StmtKind::IfLet(var, e, a, b))
  }

  /// A `match` on an enum, not in the variables `not`, which can be a
  /// `match mut`, and is one with `changes`.
  fn a_match(&mut self, depth: usize, not: &[Var], changes: bool) -> Option<StmtKind> {
    let is_enum = |t: &Ty| matches!(t, Ty::Enum(_));
    let changes = changes || self.rng.percent(60);
    let access = if changes {
      Access::Change
    } else {
      Access::Read
    };
    let (p, ty) = self.place(access, is_enum, not)?;
    let Ty::Enum(e) = ty else { return None };
    let variants = self.program.enums[e].clone();
    let e = self.read(p.clone());
    let mut arms = Vec::new();
    for (variant, holds) in variants.iter().enumerate() {
      if self.rng.percent(20) {
        continue;
      }
      let mut vars = Vec::new();
      for t in holds {
        vars.push(self.rng.percent(80).then(|| self.new_var(t.clone())));
      }
      let named: Vec<_> = (vars.iter().flatten()).map(|v| (*v, access)).collect();
      // An arm that names nothing can use the matched value.
      let lent = if changes && !named.is_empty() {
        vec![p.var]
      } else {
        vec![]
      };
      let body = self.limit(&lent, Access::Nothing, |g| {
        // Changes what an arm names, as the arm is there to do.
        let first = match changes && !named.is_empty() && g.rng.percent(60) {
          true => {
            let var = g.rng.pick(&named).0;
            let ty = g.program.vars[var].clone();
            let e = g.expr(&ty, 2);
            Some(g.stmt(StmtKind::Assign(Place::var(var), None, e)))
          }
          false => None,
        };
        let mut body = g.body(depth, &named);
        body.splice(0..0, first);
        body
      });
      arms.push(Arm {
        variant,
        vars,
        body,
      });
    }
    let other = (arms.len() < variants.len()).then(|| self.body(depth, &[]));
    Some(match changes {
      true => StmtKind::MatchMut(p, arms, other),
      false => StmtKind::Match(e, arms, other),
    })
  }

  /// A loop that adds many keys to a `Map`, or takes them out: enough for
  /// its table to grow, and for keys to be moved out of each other's way.
  fn fill(&mut self) -> Option<StmtKind> {
    let is_map = |t: &Ty| matches!(t, Ty::Map(k, _) if !matches!(**k, Ty::Vec(_)));
    let (mut p, ty) = self.place(Access::Change, is_map, &[])?;
    let Ty::Map(key, value) = ty else { return None };
    let counter = self.new_var(I64);
    let mut n = self.read(Place::var(counter));
    if self.rng.percent(40) {
      let by = Expr::int(2 + self.rng.below(7) as i64);
      n = self.bin(Op::Mul, n, by);
    }
    let kind = match *key {
      Ty::Str => ExprKind::ToStr(Box::new(n)),
      Ty::Int(IntTy::I64) => n.kind,
      _ => ExprKind::Cast(Box::new(n)),
    };
    let key = Expr::new(*key, kind);
    let kind = if self.rng.percent(65) {
      p.steps.push(Step::Key(key));
      StmtKind::Assign(p, None, self.expr(&value, 1))
    } else {
      StmtKind::Take {
        var: self.new_var(Ty::Opt(value)),
        place: p,
        at: Some(key),
      }
    };
    let body = vec![self.stmt(kind)];
    let (from, to) = (self.rng.below(4) as i64, 5 + self.rng.below(25) as i64);
    Some(StmtKind::Range(
      counter,
      Expr::int(from),
      Expr::int(to),
      body,
    ))
  }

  /// A loop over a `Map`. Its body changes only its own variables and the
  /// value of the entry, and then at most adds to one variable outside, in a
  /// way that comes to the same in any order.
  fn map_loop(&mut self, depth: usize) -> Option<StmtKind> {
    let is_map = |t: &Ty| matches!(t, Ty::Map(..));
    let changes = self.rng.percent(50);
    let access = if changes {
      Access::Change
    } else {
      Access::Read
    };
    let (p, ty) = self.place(access, is_map, &[])?;
    let Ty::Map(key, value) = &ty else {
      return None;
    };
    if self.rng.percent(20) {
      let var = self.new_var(Ty::Vec(key.clone()));
      let e = self.read(p);
      self.show(var, Access::Change);
      return Some(StmtKind::Keys(var, e));
    }
    let sums: Vec<Var> = (self.scope.iter())
      .filter(|l| l.access == Access::Change && l.var != p.var)
      .filter(|l| self.program.vars[l.var] == I64 || self.program.vars[l.var] == ty)
      .map(|l| l.var)
      .collect();
    let sum = (!sums.is_empty() && self.rng.percent(70)).then(|| *self.rng.pick(&sums));
    let all: Vec<Var> = self.scope.iter().map(|l| l.var).collect();
    let (k, v) = (
      self.new_var((**key).clone()),
      self.new_var((**value).clone()),
    );
    let mut hidden: Vec<Var> = sum.into_iter().collect();
    if changes {
      hidden.push(p.var);
    }
    let (in_loop, returns) = (self.in_loop.take(), self.returns.take());
    let quiet = std::mem::replace(&mut self.quiet, true);
    let body = self.limit(&all, Access::Read, |g| {
      g.limit(&hidden, Access::Nothing, |g| {
        let scope = g.scope.len();
        g.show(k, Access::Read);
        g.show(v, access);
        let mut body = Vec::new();
        g.stmts(&mut body, depth);
        if let Some(sum) = sum {
          let mut to = Place::var(sum);
          let kind = if g.program.vars[sum] == I64 {
            StmtKind::Assign(to, Some(Op::WrapAdd), g.expr(&I64, 1))
          } else {
            to.steps.push(Step::Key(g.read(Place::var(k))));
            StmtKind::Assign(to, None, g.expr(value, 1))
          };
          let last = g.stmt(kind);
          body.push(last);
        }
        g.scope.truncate(scope);
        body
      })
    });
    self.quiet = quiet;
    (self.in_loop, self.returns) = (in_loop, returns);
    Some(match changes {
      true => StmtKind::EachMapMut(k, v, p, body),
      false => StmtKind::EachMap(k, v, self.read(p), body),
    })
  }

  fn a_loop(&mut self, depth: usize) -> Option<StmtKind> {
    let is_vec = |t: &Ty| matches!(t, Ty::Vec(_));
    match self.rng.below(10) {
      0..4 => {
        let from = match self.rng.percent(70) {
          true => Expr::int(0),
          false => self.small(),
        };
        let to = self.end();
        let var = self.new_var(I64);
        let outer = self.scope.len();
        self.show(var, Access::Read);
        let first = self.rng.percent(60).then(|| self.element(var)).flatten();
        self.scope.truncate(outer);
        // Often alone: the passes take only innermost loops.
        let mut body = match first.is_some() && self.rng.percent(40) {
          true => vec![],
          false => self.loop_body(depth, &[(var, Access::Read)], true),
        };
        body.splice(0..0, first);
        Some(StmtKind::Range(var, from, to, body))
      }
      4..6 => {
        let (p, ty) = self.place(Access::Read, is_vec, &[])?;
        let e = match self.rng.percent(60) {
          true => self.read(p),
          false => self.expr(&ty, 1),
        };
        let Ty::Vec(elem) = ty else { return None };
        let var = self.new_var(*elem);
        let mut vars = vec![(var, Access::Read)];
        let index = self.rng.percent(40).then(|| self.new_var(I64));
        vars.extend(index.map(|i| (i, Access::Read)));
        let mut lent = Vec::new();
        roots(&e, &mut lent);
        let body = self.limit(&lent, Access::Read, |g| g.loop_body(depth, &vars, true));
        Some(StmtKind::Each(index, var, e, body))
      }
      6..8 => {
        let (p, ty) = self.place(Access::Change, is_vec, &[])?;
        let Ty::Vec(elem) = ty else { return None };
        let var = self.new_var(*elem);
        let mut vars = Vec::new();
        let index = self.rng.percent(40).then(|| self.new_var(I64));
        vars.extend(index.map(|i| (i, Access::Read)));
        vars.push((var, Access::Change));
        let body = self.limit(&[p.var], Access::Nothing, |g| {
          g.loop_body(depth, &vars, true)
        });
        Some(StmtKind::EachMut(index, var, p, body))
      }
      _ => {
        let vars: Vec<Var> = (self.scope.iter())
          .filter(|l| l.access == Access::Change && self.program.vars[l.var] == I64)
          .map(|l| l.var)
          .collect();
        if vars.is_empty() {
          return None;
        }
        let var = *self.rng.pick(&vars);
        let end = self.end();
        // Mostly a loop that counts, whose body leaves the counter alone.
        let access = match self.rng.percent(80) {
          true => Access::Read,
          false => Access::Change,
        };
        let body = self.limit(&[var], access, |g| {
          let first = g.rng.percent(60).then(|| g.element(var)).flatten();
          let mut body = g.loop_body(depth, &[], false);
          body.splice(0..0, first);
          body
        });
        Some(StmtKind::While {
          var,
          inclusive: self.rng.percent(30),
          end,
          step: 1 + self.rng.below(3) as i64,
          body,
        })
      }
    }
  }

  /// Where a loop over numbers ends.
  fn end(&mut self) -> Expr {
    let is_vec = |t: &Ty| matches!(t, Ty::Vec(_));
    if self.rng.percent(65)
      && let Some((p, _)) = self.place(Access::Read, is_vec, &[])
    {
      let len = Expr::new(I64, ExprKind::Len(Box::new(self.read(p))));
      return match self.rng.percent(25) {
        true => self.bin(Op::Sub, len, Expr::int(1)),
        false => len,
      };
    }
    Expr::int(1 + self.rng.below(6) as i64)
  }
}

/// The variables that a `for` over `e` reads in place.
fn roots(e: &Expr, out: &mut Vec<Var>) {
  match &e.kind {
    ExprKind::Place(p) => out.push(p.var),
    ExprKind::Slice(a, ..) => roots(a, out),
    ExprKind::If(_, a, b) => {
      roots(a, out);
      roots(b, out);
    }
    _ => {}
  }
}

/// Makes the statement with an id do nothing, but still declare what it did.
fn defuse(program: &mut Program, id: usize) {
  let shape = Program {
    vars: program.vars.clone(),
    structs: program.structs.clone(),
    ..Program::default()
  };
  program.each_block(&mut |block| {
    let Some(i) = block.iter().position(|s| s.id == id) else {
      return;
    };
    let kind = &mut block[i].kind;
    match kind {
      StmtKind::Let { var, .. }
      | StmtKind::Take { var, .. }
      | StmtKind::Closure { var, .. }
      | StmtKind::Keys(var, _) => {
        let init = shape.simplest(&shape.vars[*var]);
        *kind = StmtKind::Let {
          var: *var,
          mutable: true,
          typed: true,
          init,
        };
      }
      StmtKind::Return(Some(e)) | StmtKind::Yield(e) => *e = shape.simplest(&e.ty),
      _ => {
        block.remove(i);
      }
    }
  });
}

/// The ids of a statement and those in its blocks.
fn ids(s: &mut Stmt, out: &mut HashSet<usize>) {
  out.insert(s.id);
  for s in s.blocks().into_iter().flatten() {
    ids(s, out);
  }
}
