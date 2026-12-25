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

struct Gen {
  rng: Rng,
  program: Program,
  scope: Vec<Local>,
  next_id: usize,
  /// Statements the function can still have.
  left: usize,
  /// In a loop, whether `continue` is allowed.
  in_loop: Option<bool>,
  /// The return type, where `return` is allowed.
  returns: Option<Option<Ty>>,
}

/// The program of a seed. It ends, and does not run for long.
pub fn program(seed: u64) -> Program {
  let mut rng = Rng::new(seed);
  loop {
    let mut g = Gen {
      rng: Rng::new(rng.next()),
      program: Program::default(),
      scope: Vec::new(),
      next_id: 0,
      left: 0,
      in_loop: None,
      returns: None,
    };
    g.whole();
    if let Some(program) = g.repair() {
      return program;
    }
  }
}

impl Gen {
  fn whole(&mut self) {
    for i in 0..1 + self.rng.below(3) {
      let fields = (0..1 + self.rng.below(4)).map(|_| self.ty(2, i)).collect();
      self.program.structs.push(fields);
    }
    for _ in 0..self.rng.below(5) {
      self.func();
    }
    self.left = 25;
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
    for _ in 0..300 {
      let at = match interp::run(&self.program) {
        Ok(outcome) => match outcome.trap {
          Some((_, at)) => {
            let keep = if in_loops.contains(&at) { 40 } else { 3 };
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
    match self.rng.below(100) {
      0..30 => I64,
      30..36 => Ty::Int(IntTy::I32),
      36..42 => Ty::Int(IntTy::U8),
      42..48 => Ty::Bool,
      48..62 => Ty::Str,
      _ if depth == 0 => I64,
      62..74 if structs > 0 => Ty::Struct(self.rng.below(structs)),
      74..80 => Ty::opt(self.ty(depth - 1, structs)),
      _ => Ty::vec(self.ty(depth - 1, structs)),
    }
  }

  fn any_ty(&mut self) -> Ty {
    // A `Vec` is what most of the optimisations are for.
    let ty = self.ty(2, self.program.structs.len());
    if self.rng.percent(25) {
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
      if let Step::Index(_) = place.steps[i] {
        let of = Place {
          var: place.var,
          steps: place.steps[..i].to_vec(),
        };
        place.steps[i] = Step::Index(self.index(of));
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
        Ty::Vec(t) => self.parts(t, depth - 1, out),
        _ => {}
      }
    }
  }

  /// The type of a place.
  fn type_of(&self, p: &Place) -> Ty {
    let mut ty = &self.program.vars[p.var];
    for s in &p.steps {
      ty = match (s, ty) {
        (Step::Field(i), Ty::Struct(s)) => &self.program.structs[*s][*i],
        (Step::Index(_), Ty::Vec(t)) => t,
        _ => unreachable!("the place has the steps of its type"),
      };
    }
    ty.clone()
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
      Ty::Struct(_) | Ty::Opt(_) => return self.literal(ty, depth),
    };
    Expr::new(ty.clone(), kind)
  }

  fn small_ty(&mut self) -> Ty {
    self.ty(1, self.program.structs.len())
  }

  fn int(&mut self, t: IntTy, depth: usize) -> ExprKind {
    let ty = Ty::Int(t);
    match self.rng.below(10) {
      0..2 if t == IntTy::I64 => {
        let of = if self.rng.percent(20) {
          Ty::Str
        } else {
          Ty::vec(self.small_ty())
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
    if self.scope.len() > scope && self.rng.percent(25) {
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
      if leaves {
        return;
      }
    }
  }

  fn one(&mut self, depth: usize) -> Option<Stmt> {
    let kind = match self.rng.below(100) {
      0..18 => {
        let ty = self.any_ty();
        let mutable = self.rng.percent(65);
        return Some(self.declare(ty, mutable));
      }
      18..28 => {
        // Often a whole variable, whose copy then shares its buffer.
        let (p, ty) = self.place(
          Access::Read,
          |t| matches!(t, Ty::Vec(_) | Ty::Struct(_)),
          &[],
        )?;
        let init = self.read(p);
        let var = self.new_var(ty);
        self.show(var, Access::Change);
        StmtKind::Let {
          var,
          mutable: true,
          typed: false,
          init,
        }
      }
      28..42 => {
        let (p, ty) = self.place(Access::Change, |_| true, &[])?;
        let e = self.expr(&ty, 2);
        let op = match ty {
          Ty::Int(_) if self.rng.percent(60) => {
            Some(
              *self
                .rng
                .pick(&[Op::Add, Op::Sub, Op::Mul, Op::WrapAdd, Op::Xor]),
            )
          }
          Ty::Str if self.rng.percent(60) => Some(Op::Add),
          _ => None,
        };
        StmtKind::Assign(p, op, e)
      }
      42..58 => return self.vec_stmt(),
      58..62 => {
        let is_vec = |t: &Ty| matches!(t, Ty::Vec(_));
        let (place, ty) = self.place(Access::Change, is_vec, &[])?;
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
      68..72 => {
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
      84..88 => self.if_some(depth - 1)?,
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

  fn vec_stmt(&mut self) -> Option<Stmt> {
    let (p, ty) = self.place(Access::Change, |t| matches!(t, Ty::Vec(_)), &[])?;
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
    structs: program.structs.clone(),
    vars: program.vars.clone(),
    funcs: vec![],
  };
  program.each_block(&mut |block| {
    let Some(i) = block.iter().position(|s| s.id == id) else {
      return;
    };
    let kind = &mut block[i].kind;
    match kind {
      StmtKind::Let { var, .. } | StmtKind::Take { var, .. } | StmtKind::Closure { var, .. } => {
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
