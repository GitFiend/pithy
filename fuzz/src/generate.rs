//! Makes random programs that the compiler should accept.
//!
//! The choices lean towards what the compiler optimises: copies that share a
//! buffer until one is changed, last uses that move, parts of a `Vec` read in
//! place, and loops that index with their counter.

use std::collections::{BTreeMap, BTreeSet, HashSet};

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
  Shared,
  Fn,
  /// When boxes are freed.
  Drop,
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
  /// Whether the program has threads.
  threads: bool,
  /// On another thread, whether that is in a parallel loop, which cannot wait.
  apart: Option<bool>,
  /// A statement to follow the one just made.
  then: Option<Stmt>,
  /// The types of function the program has: a few, so that a value of one
  /// fits where another is wanted.
  fn_types: Vec<Ty>,
  /// The next place has to be in a box.
  in_box: bool,
  /// The next place has to be in a global.
  in_global: bool,
  /// The next place is a part of a variable, if there is one to use.
  in_var: bool,
  /// A place in a box that is locked, for the next body to use.
  locked: Option<Place>,
  /// The type of box that a program about them has the most of, so that two
  /// of its variables can have one box.
  box_ty: Option<Ty>,
  /// The parts of variables that the calls being made borrow. A place that
  /// is picked overlaps none of them, and is often beside one.
  beside: Vec<Place>,
  /// Whether the program is to borrow two parts of a variable in one call.
  parts: bool,
  /// How many calls and closures the expression being made is inside.
  nested: usize,
  /// Whether the program has generic types and functions.
  generic: bool,
  /// How many structs are neither generic nor have a `drop`. They come
  /// first, and each uses only those before it.
  plain: usize,
  /// The enums that are not generic.
  enums: Vec<usize>,
  /// The structs with a `drop` that a box can hold.
  resources: Vec<usize>,
  /// The generic structs and enums, as they are declared.
  makers: Vec<Ty>,
  /// The type parameters of the function or the type being made.
  params: Vec<usize>,
  /// The parameters that say how deep a recursion can still go.
  depths: HashSet<Var>,
  /// The one of the function being made. It can call the functions from
  /// `open` on, which are being made as well, with less.
  depth: Option<Var>,
  open: usize,
}

fn vars_of(places: &[Place]) -> Vec<Var> {
  places.iter().map(|p| p.var).collect()
}

/// The variables that are borrowed whole.
fn whole(borrowed: &[Place]) -> Vec<Var> {
  let whole = borrowed.iter().filter(|p| p.steps.is_empty());
  whole.map(|p| p.var).collect()
}

/// The places that are only a part of a variable.
fn in_part(borrowed: &[Place]) -> Vec<Place> {
  let part = borrowed.iter().filter(|p| !p.steps.is_empty());
  part.cloned().collect()
}

/// What a function starts with, before it has a body.
struct Head {
  scope: Vec<Local>,
  /// A box and what is in it.
  both: Option<(Var, Var)>,
  depth: Option<Var>,
}

/// How many programs are made for each one that is used. Making one costs
/// far less than building it.
const TRIES: usize = 12;

/// How deep calls and closures go in one expression. Each has several
/// expressions of its own, so without an end they would not stop.
const DEEPEST: usize = 3;

/// The program of a seed: of a few, the one that runs the most of its
/// statements. It ends, and does not run for long.
pub fn program(seed: u64) -> Program {
  let mut rng = Rng::new(seed);
  // The same for each, as programs of one kind can run more than others.
  let focus = *rng.pick(&[
    Focus::Any,
    Focus::Vec,
    Focus::Map,
    Focus::Enum,
    Focus::Shared,
    Focus::Fn,
    Focus::Drop,
  ]);
  // A trap ends a program early, so one that uses a locked box would seldom
  // be the best.
  let conflict = focus == Focus::Shared && rng.percent(25);
  // Nor would one with a number too large for a small type.
  let narrow = !conflict && rng.percent(15);
  let generic = rng.percent(45);
  // Few programs borrow two parts of a variable in one call.
  let parts = rng.percent(30);
  let mut best: Option<((bool, usize), Program)> = None;
  for _ in 0..TRIES {
    if let Some((ran, program)) = one(rng.next(), focus, (conflict, narrow), (generic, parts)) {
      let score = (parts && program.parts_apart() > 0, ran);
      if best.as_ref().is_none_or(|(most, _)| score > *most) {
        best = Some((score, program));
      }
    }
  }
  let Some((_, mut program)) = best else {
    return self::program(rng.next());
  };
  if rng.percent(35) {
    program.layout = rng.next() | 1;
  }
  program
}

fn one(
  seed: u64,
  focus: Focus,
  (conflict, narrow): (bool, bool),
  (generic, parts): (bool, bool),
) -> Option<(usize, Program)> {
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
    threads: false,
    apart: None,
    then: None,
    fn_types: Vec::new(),
    in_box: false,
    in_global: false,
    in_var: false,
    locked: None,
    box_ty: None,
    beside: Vec::new(),
    parts,
    nested: 0,
    generic,
    plain: 0,
    enums: Vec::new(),
    resources: Vec::new(),
    makers: Vec::new(),
    params: Vec::new(),
    depths: HashSet::new(),
    depth: None,
    open: usize::MAX,
  };
  // A `drop` prints, and a thread may not.
  g.threads = focus != Focus::Drop && g.rng.percent(30);
  g.whole();
  if narrow {
    g.squeeze();
  }
  if g.rng.percent(50) {
    g.rare_floats();
  }
  if g.rng.percent(30) {
    g.rare_math();
  }
  let program = g.repair(narrow)?;
  if !program.threads_are_apart() {
    return None;
  }
  let outcome = interp::run(&program).ok()?;
  if interp::shows_order(&program, &outcome) {
    return None;
  }
  let wanted = conflict
    && outcome
      .trap
      .is_some_and(|(why, _)| why == "borrow conflict")
    || narrow && outcome.narrow;
  Some((outcome.ran + if wanted { 1000 } else { 0 }, program))
}

impl Gen {
  fn whole(&mut self) {
    for _ in 0..1 + self.rng.below(3) {
      let least = (self.focus == Focus::Fn) as usize;
      let params = (0..self.rng.below(3).max(least)).map(|_| (self.ty(1, 0), self.rng.percent(25)));
      let params = params.collect();
      let ret = self.rng.percent(75).then(|| Box::new(self.ty(1, 0)));
      self.fn_types.push(Ty::Fn(params, ret));
    }
    for i in 0..1 + self.rng.below(3) {
      let mut fields: Vec<Ty> = (0..1 + self.rng.below(4)).map(|_| self.ty(2, i)).collect();
      if self.focus == Focus::Fn && i == 0 {
        fields.push(self.fn_ty());
      }
      self.program.structs.push(fields);
      self.plain += 1;
    }
    // Last, so that no type is one but as what is in a box.
    if self.focus == Focus::Drop {
      let others = self.plain;
      for i in 0..1 + self.rng.below(2) {
        let mut fields: Vec<Ty> = (0..1 + self.rng.below(2))
          .map(|_| self.ty(1, others))
          .collect();
        if i > 0 && self.rng.percent(60) {
          let inner = Ty::Shared(Box::new(Ty::Struct(self.resources[0])));
          fields.push(match self.rng.below(3) {
            0 => inner,
            1 => Ty::opt(inner),
            _ => Ty::vec(inner),
          });
        }
        // One `drop` for all the types it is used with.
        let generic = self.generic && self.rng.percent(60);
        if generic {
          self.params = vec![self.param(Bound::Nothing)];
          let of = self.of_param(self.params[0]);
          fields.push(of);
        }
        self.program.structs.push(fields);
        let s = self.program.structs.len() - 1;
        self.program.drops.insert(s);
        if !generic {
          self.resources.push(s);
          continue;
        }
        let own = std::mem::take(&mut self.params);
        let own = own.into_iter().map(Ty::Param).collect();
        self.program.struct_args.insert(s, (s, own));
        for _ in 0..2 {
          let of = self.ty(1, others);
          if let Ty::Struct(s) = self.program.struct_of(s, vec![of])
            && !self.resources.contains(&s)
          {
            self.resources.push(s);
          }
        }
      }
      self.program.timed = true;
    }
    for _ in 0..if self.generic {
      1 + self.rng.below(2)
    } else {
      0
    } {
      self.params = self.new_params(1);
      let mut fields: Vec<Ty> = (0..self.rng.below(2))
        .map(|_| self.ty(1, self.plain))
        .collect();
      for t in self.params.clone() {
        fields.push(self.of_param(t));
      }
      self.program.structs.push(fields);
      let s = self.program.structs.len() - 1;
      let own = std::mem::take(&mut self.params);
      let own = own.into_iter().map(Ty::Param).collect();
      self.program.struct_args.insert(s, (s, own));
      self.makers.push(Ty::Struct(s));
    }
    let enums = match self.focus {
      Focus::Enum => 1 + self.rng.below(2),
      _ => self.rng.below(3),
    };
    for _ in 0..enums {
      let e = self.program.enums.len();
      let mut variants = vec![vec![]];
      // While its variants are made, the enum is there to be contained.
      self.program.enums.push(variants.clone());
      let generic = self.generic && self.rng.percent(60);
      if generic {
        self.params = self.new_params(1);
        let own = self.params.iter().map(|t| Ty::Param(*t)).collect();
        self.program.enum_args.insert(e, (e, own));
        for t in self.params.clone() {
          variants.push(vec![self.of_param(t)]);
        }
      } else {
        self.enums.push(e);
      }
      for _ in 0..1 + self.rng.below(3) {
        let holds = (0..self.rng.below(3)).map(|_| match self.rng.below(10) {
          0..4 => Ty::Enum(e),
          4 if self.focus == Focus::Shared => Ty::Shared(Box::new(Ty::Enum(e))),
          4 => Ty::vec(Ty::Enum(e)),
          _ => self.ty(1, self.plain),
        });
        variants.push(holds.collect());
      }
      self.program.enums[e] = variants;
      if generic {
        self.params.clear();
        self.makers.push(Ty::Enum(e));
      }
    }
    if self.rng.percent(45) {
      self.globals();
    }
    let least = (self.generic || matches!(self.focus, Focus::Shared | Focus::Fn)) as usize;
    for _ in 0..least + self.rng.below(5 - least) {
      self.func();
    }
    self.left = 45;
    self.returns = None;
    let mut body = Vec::new();
    self.scope.clear();
    self.show_globals(100);
    let globals = self.scope.clone();
    for local in &globals {
      // Its first value holds no box.
      if self.rng.percent(40) {
        let ty = self.program.vars[local.var].clone();
        let e = self.literal(&ty, 2);
        body.push(self.stmt(StmtKind::Assign(Place::var(local.var), None, e)));
      }
    }
    for i in 0..3 {
      let ty = match i {
        0 => self.first_ty(),
        _ => self.any_ty(),
      };
      let s = self.declare(ty, true);
      body.push(s);
      let first = self.scope[globals.len()].var;
      if i == 0 && matches!(self.focus, Focus::Shared | Focus::Drop) && self.rng.percent(70) {
        body.push(self.copy_of(Place::var(first)));
      }
      if i == 0
        && self.focus == Focus::Drop
        && let Ty::Shared(inner) = self.program.vars[first].clone()
      {
        let of = self.read(Place::var(first));
        let var = self.new_var(Ty::Weak(inner));
        self.show(var, Access::Change);
        let init = Expr::new(self.program.vars[var].clone(), ExprKind::Weak(Box::new(of)));
        body.push(self.stmt(StmtKind::Let {
          var,
          mutable: true,
          typed: false,
          init,
        }));
      }
    }
    self.stmts(&mut body, 3);
    // Leaving some out lets their last use be earlier.
    for local in self.scope.clone() {
      if self.rng.percent(60) {
        let e = self.read(Place::var(local.var));
        let s = self.print(e);
        body.push(s);
      }
    }
    self.program.funcs.push(Func {
      generics: vec![],
      params: vec![],
      ret: None,
      body,
    });
  }

  /// Adds a number at the edge of a small type to a block, and a step that
  /// may take it past that.
  fn squeeze(&mut self) {
    let t = *self.rng.pick(&IntTy::ALL[1..]);
    let ty = Ty::Int(t);
    let (edge, past) = match self.rng.percent(50) {
      true => (t.most(), 1),
      false => (t.least(), -1),
    };
    let by = self.rng.below(3) as i64;
    let int = |ty: &Ty, n| Expr::new(ty.clone(), ExprKind::Int(n));
    let cast = self.rng.percent(50);
    let (of, first) = match cast {
      true => (I64, edge + past * by),
      false => (ty.clone(), edge),
    };
    let var = self.new_var(of.clone());
    let mut added = vec![self.stmt(StmtKind::Let {
      var,
      mutable: true,
      typed: true,
      init: int(&of, first),
    })];
    let mut shown = self.read(Place::var(var));
    if cast {
      shown = Expr::new(ty, ExprKind::Cast(Box::new(shown)));
    } else if edge < 0 && self.rng.percent(40) {
      // It traps at the line of the call, not at its own.
      let kind = ExprKind::Math("abs", self.rng.percent(50), vec![shown]);
      shown = Expr::new(ty, kind);
    } else {
      let (op, n) = match (self.rng.percent(30), past > 0) {
        (true, _) => (Op::Mul, by),
        (_, true) => (Op::Add, by),
        (_, false) => (Op::Sub, by),
      };
      added.push(self.stmt(StmtKind::Assign(Place::var(var), Some(op), int(&of, n))));
    }
    added.push(self.stmt(StmtKind::Print(shown)));
    self.add_late(added);
  }

  /// Adds statements to a function, mostly late, so that the rest runs first.
  fn add_late(&mut self, added: Block) {
    let main = self.program.funcs.len() - 1;
    // Not in a function that is never called.
    let others: Vec<usize> = (self.program.reached().into_iter())
      .filter(|f| *f != main)
      .collect();
    let f = match others.is_empty() || self.rng.percent(50) {
      true => main,
      false => *self.rng.pick(&others),
    };
    let len = self.program.funcs[f].body.len();
    let at = len - self.rng.below(len / 2 + 1);
    self.program.funcs[f].body.splice(at..at, added);
  }

  /// Adds what few floats show: a comparison with a `NaN`, a fraction at the
  /// end of an integer type, or an integer that an `f32` has to round.
  fn rare_floats(&mut self) {
    let t = *self.rng.pick(&FloatTy::ALL);
    let ty = Ty::Float(t);
    let float = |x: f64| Expr::new(ty.clone(), ExprKind::Float(t.round(x)));
    let (of, first) = match self.rng.below(3) {
      0 => (ty.clone(), float(0.0)),
      1 => {
        let to = *self.rng.pick(&IntTy::ALL);
        // Half past the end still fits, as the fraction is dropped.
        let past = *self.rng.pick(&[0.0, 0.5, 0.5, 0.5, 1.0]);
        let x = match self.rng.percent(50) {
          true => to.most() as f64 + past,
          false => to.least() as f64 - past,
        };
        let var = self.new_var(ty.clone());
        let x = float(x);
        let shown = ExprKind::Cast(Box::new(self.read(Place::var(var))));
        let shown = Expr::new(Ty::Int(to), shown);
        return self.add_shown(var, x, vec![shown]);
      }
      _ => {
        // Next to the middle of two `f32`s, by less than an `f64` can tell.
        let near = (1 << 23) + self.rng.below(1 << 23) as i64;
        let middle = (near << 38) + (1 << 37);
        let n = middle + self.rng.below(3) as i64 - 1;
        (I64, Expr::new(I64, ExprKind::Int(n)))
      }
    };
    let var = self.new_var(of.clone());
    let x = self.read(Place::var(var));
    if of == I64 {
      let cast = Expr::new(ty, ExprKind::Cast(Box::new(x)));
      return self.add_shown(var, first, vec![cast]);
    }
    let nan = ExprKind::Bin(Op::Div, Box::new(x.clone()), Box::new(x.clone()));
    let nan = Expr::new(ty.clone(), nan);
    let other = match self.rng.percent(70) {
      true => x,
      false => nan.clone(),
    };
    let list = |e: &Expr| Expr::new(Ty::vec(ty.clone()), ExprKind::Vec(vec![e.clone()]));
    let mut shown = Vec::new();
    for op in [Cmp::Eq, Cmp::Ne, Cmp::Lt, Cmp::Le] {
      let (a, b) = match self.rng.percent(50) {
        true => (nan.clone(), other.clone()),
        false => (other.clone(), nan.clone()),
      };
      let cmp = Expr::new(Ty::Bool, ExprKind::Cmp(op, Box::new(a), Box::new(b)));
      shown.push(match self.rng.percent(30) {
        true => Expr::new(Ty::Bool, ExprKind::Not(Box::new(cmp))),
        false => cmp,
      });
    }
    let same = ExprKind::Cmp(Cmp::Eq, Box::new(list(&nan)), Box::new(list(&nan)));
    shown.push(Expr::new(Ty::Bool, same));
    let has = ExprKind::Contains(Box::new(list(&nan)), Box::new(nan.clone()));
    shown.push(Expr::new(Ty::Bool, has));
    self.add_shown(var, first, shown);
  }

  /// Adds what `math` does at the ends of a type: with the least and the most
  /// of an integer, or a float between two whole numbers.
  fn rare_math(&mut self) {
    if self.rng.percent(40) {
      let t = *self.rng.pick(&FloatTy::ALL);
      let ty = Ty::Float(t);
      let halves = [
        0.5,
        1.5,
        2.5,
        0.49999999999999994,
        8388607.5,
        4503599627370495.5,
      ];
      let x = *self.rng.pick(&halves);
      let x = if self.rng.percent(50) { -x } else { x };
      let var = self.new_var(ty.clone());
      let of = self.read(Place::var(var));
      let square = ExprKind::Bin(Op::Mul, Box::new(of.clone()), Box::new(of.clone()));
      let square = Expr::new(ty.clone(), square);
      let mut shown: Vec<Expr> = (["sqrt", "floor", "ceil", "round", "trunc", "abs"].iter())
        .map(|name| Expr::new(ty.clone(), ExprKind::Math(name, false, vec![of.clone()])))
        .collect();
      let root = |x: Expr| ExprKind::Math("sqrt", true, vec![x]);
      // A `NaN`, for most of them.
      let below = ExprKind::Bin(Op::Sub, Box::new(of.clone()), Box::new(square));
      let below = Expr::new(ty.clone(), root(Expr::new(ty.clone(), below)));
      for name in ["min", "max"] {
        for args in [[of.clone(), below.clone()], [below.clone(), of.clone()]] {
          shown.push(Expr::new(
            ty.clone(),
            ExprKind::Math(name, false, args.to_vec()),
          ));
        }
      }
      let first = Expr::new(ty.clone(), ExprKind::Float(t.round(x)));
      return self.add_shown(var, first, shown);
    }
    let t = *self.rng.pick(&IntTy::ALL);
    let ty = Ty::Int(t);
    let var = self.new_var(ty.clone());
    let of = self.read(Place::var(var));
    let least = self.rng.percent(60);
    let mut shown = Vec::new();
    for name in &MATH[MATH.len() - 6..] {
      let args = match *name {
        "checked_neg" if t.least() == 0 => continue,
        "checked_neg" => vec![of.clone()],
        _ => {
          let by = *self
            .rng
            .pick(&[0, 1, 2, t.least().max(-1), t.least(), t.most()]);
          let by = Expr::new(ty.clone(), ExprKind::Int(by));
          vec![of.clone(), by]
        }
      };
      let kind = ExprKind::Math(name, self.rng.percent(50), args);
      shown.push(Expr::new(Ty::opt(ty.clone()), kind));
    }
    if t.least() < 0 && self.rng.percent(30) {
      let kind = ExprKind::Math("abs", self.rng.percent(50), vec![of]);
      shown.push(Expr::new(ty.clone(), kind));
    }
    let first = ExprKind::Int(if least { t.least() } else { t.most() });
    self.add_shown(var, Expr::new(ty, first), shown);
  }

  /// Adds a variable and the printing of what is made of it.
  fn add_shown(&mut self, var: Var, init: Expr, shown: Vec<Expr>) {
    let mut added = vec![self.stmt(StmtKind::Let {
      var,
      mutable: true,
      typed: true,
      init,
    })];
    for e in shown {
      added.push(self.stmt(StmtKind::Print(e)));
    }
    self.add_late(added);
  }

  /// Takes out most of the statements that trap, which would leave the rest
  /// of the program unused. `None` for a program that runs too long.
  /// Keeps most of the traps that are for a small type, if `narrow`.
  fn repair(mut self, narrow: bool) -> Option<Program> {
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
          Some((why, at)) => {
            let keep = match in_loops.contains(&at) {
              _ if unordered.contains(&at) => 0,
              // Rare enough as it is.
              _ if narrow && outcome.narrow => 60,
              _ if why == "borrow conflict" => 30,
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
      if !defuse(&mut self.program, at) {
        return None;
      }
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

  /// Prints a value, or if its type has a parameter that nothing can be done
  /// with, gives it to a variable.
  fn print(&mut self, e: Expr) -> Stmt {
    if self.shows(&e.ty) {
      return self.stmt(StmtKind::Print(e));
    }
    let var = self.new_var(e.ty.clone());
    self.stmt(StmtKind::Let {
      var,
      mutable: false,
      typed: false,
      init: e,
    })
  }

  // ---- globals ----

  fn globals(&mut self) {
    for _ in 0..1 + self.rng.below(3) {
      for _ in 0..6 {
        let ty = match (self.focus, self.rng.percent(60)) {
          // One starts as a constant, so it holds a box only later.
          (Focus::Shared | Focus::Drop, true) => match self.box_type() {
            of if self.rng.percent(50) => Ty::opt(of),
            of => Ty::vec(of),
          },
          (Focus::Fn, true) => self.fn_ty(),
          _ => self.any_ty(),
        };
        if let Some(first) = self.constant(&ty) {
          let var = self.new_var(ty);
          self.program.globals.insert(var, first);
          break;
        }
      }
    }
  }

  /// Puts each global in scope, or some of them.
  fn show_globals(&mut self, percent: usize) {
    for var in self.program.globals.keys().copied().collect::<Vec<_>>() {
      if self.rng.percent(percent) {
        self.show(var, Access::Change);
      }
    }
  }

  /// A value that a global can start with, if the type has one.
  fn constant(&mut self, ty: &Ty) -> Option<Expr> {
    let all = |g: &mut Gen, types: &[Ty]| -> Option<Vec<Expr>> {
      types.iter().map(|t| g.constant(t)).collect()
    };
    let kind = match ty {
      Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str => return Some(self.literal(ty, 0)),
      Ty::Struct(s) => ExprKind::Struct(all(self, &self.program.structs[*s].clone())?),
      Ty::Vec(t) => {
        let types = vec![(**t).clone(); self.rng.below(4)];
        ExprKind::Vec(all(self, &types).unwrap_or_default())
      }
      Ty::Opt(t) => match self.constant(t) {
        Some(e) if self.rng.percent(70) => ExprKind::Some(Box::new(e)),
        _ => ExprKind::None,
      },
      Ty::Enum(e) => {
        let mut first = self.program.enums[*e]
          .clone()
          .into_iter()
          .enumerate()
          .skip(1);
        // Not one that contains the enum, which would have to end.
        let own = |t: &Ty| matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str);
        let found = first.rfind(|(_, types)| types.iter().all(own));
        match found {
          Some((variant, types)) => ExprKind::Enum(variant, all(self, &types)?),
          None => ExprKind::Enum(0, vec![]),
        }
      }
      Ty::Map(..) | Ty::Fn(..) => return Some(self.program.simplest(ty)),
      Ty::Shared(_) | Ty::Weak(_) | Ty::Param(_) => return None,
    };
    Some(Expr::new(ty.clone(), kind))
  }

  // ---- generics ----

  fn param(&mut self, bound: Bound) -> usize {
    self.program.generics.push(Generic { value: None, bound });
    self.program.generics.len() - 1
  }

  fn new_params(&mut self, least: usize) -> Vec<usize> {
    let n = least + self.rng.percent(35) as usize;
    (0..n)
      .map(|_| {
        let bound = match self.rng.below(100) {
          0..40 => Bound::Nothing,
          40..75 => Bound::Shown,
          _ => Bound::Key,
        };
        self.param(bound)
      })
      .collect()
  }

  /// A type for a field or a payload that has a parameter in it.
  fn of_param(&mut self, t: usize) -> Ty {
    let of = Ty::Param(t);
    if self.program.generics[t].bound == Bound::Key && self.rng.percent(60) {
      let value = self.ty(0, 0);
      return Ty::Map(Box::new(of), Box::new(value));
    }
    match self.rng.below(10) {
      0..5 => of,
      5 | 6 => Ty::vec(of),
      7 => Ty::opt(of),
      8 => Ty::Map(Box::new(Ty::Str), Box::new(of)),
      _ => Ty::Shared(Box::new(of)),
    }
  }

  /// A generic struct or enum with some types.
  fn made(&mut self, depth: usize, structs: usize) -> Ty {
    let maker = self.rng.pick(&self.makers).clone();
    let own = match &maker {
      Ty::Struct(s) => self.program.struct_args[s].1.clone(),
      Ty::Enum(e) => self.program.enum_args[e].1.clone(),
      _ => unreachable!("only these are generic"),
    };
    let args = (own.iter())
      .map(|t| match t {
        Ty::Param(t) if self.program.generics[*t].bound == Bound::Key => self.key_ty(),
        _ => self.ty(depth.saturating_sub(1), structs),
      })
      .collect();
    match maker {
      Ty::Struct(s) => self.program.struct_of(s, args),
      Ty::Enum(e) => self.program.enum_of(e, args),
      _ => unreachable!("only these are generic"),
    }
  }

  /// Whether a value of a type has a text here. That of a `Map` needs its
  /// keys sorted, which nothing says that a type parameter can be.
  fn shows(&self, ty: &Ty) -> bool {
    let bounds = |ty: &Ty| -> Vec<Bound> {
      let mut params = BTreeSet::new();
      self.program.params_in(ty, &mut params);
      params
        .iter()
        .map(|t| self.program.generics[*t].bound)
        .collect()
    };
    let keys = |b: &Bound| matches!(b, Bound::Key | Bound::Int);
    match ty {
      Ty::Map(k, v) => bounds(k).is_empty() && self.shows(v),
      // It can have such a `Map` inside.
      Ty::Struct(_) | Ty::Enum(_) => bounds(ty).iter().all(|b| *b == Bound::Shown),
      Ty::Vec(t) | Ty::Opt(t) | Ty::Shared(t) => self.shows(t),
      _ => bounds(ty).iter().all(|b| *b == Bound::Shown || keys(b)),
    }
  }

  /// The type parameters here that are integers.
  fn ints(&self) -> Vec<Ty> {
    let own = self.params.iter().map(|t| Ty::Param(*t));
    own.filter(|t| self.program.is_int(t)).collect()
  }

  /// Whether a type can be the key of a `Map`.
  fn is_key(&self, ty: &Ty) -> bool {
    match ty {
      Ty::Int(_) | Ty::Bool | Ty::Str => true,
      Ty::Vec(t) => self.is_key(t),
      Ty::Param(t) => matches!(self.program.generics[*t].bound, Bound::Key | Bound::Int),
      _ => false,
    }
  }

  /// Whether a type can be given for a type parameter.
  fn suits(&self, t: usize, ty: &Ty) -> bool {
    // A value with a `drop` is only ever in a box.
    if matches!(ty, Ty::Struct(s) if self.program.drops.contains(s)) {
      return false;
    }
    match self.program.generics[t].bound {
      Bound::Nothing => true,
      Bound::Shown => self.comparable(ty) && self.shows(ty) && !ty.needs_show(&self.program),
      Bound::Key => self.is_key(ty),
      Bound::Int => self.program.is_int(ty),
    }
  }

  /// A type to give for a type parameter: mostly that of a variable, as a
  /// `mut` argument has to be one.
  fn arg_ty(&mut self, t: usize) -> Ty {
    let near: Vec<Ty> = (self.scope.iter())
      .filter(|l| l.access != Access::Nothing && !self.program.lent.contains(&l.var))
      .map(|l| self.program.vars[l.var].clone())
      .filter(|ty| self.suits(t, ty))
      .collect();
    if !near.is_empty() && self.rng.percent(60) {
      return self.rng.pick(&near).clone();
    }
    match self.program.generics[t].bound {
      Bound::Int => return Ty::Int(*self.rng.pick(&IntTy::ALL)),
      Bound::Key => return self.key_ty(),
      Bound::Nothing | Bound::Shown => {}
    }
    for _ in 0..4 {
      let ty = match self.focus == Focus::Drop && self.rng.percent(50) {
        true => self.resource(),
        false => self.any_ty(),
      };
      if self.suits(t, &ty) {
        return ty;
      }
    }
    I64
  }

  // ---- types ----

  /// A type that uses only the first `structs` structs.
  fn ty(&mut self, depth: usize, structs: usize) -> Ty {
    if !self.params.is_empty() && self.rng.percent(35) {
      return Ty::Param(*self.rng.pick(&self.params));
    }
    if depth > 0 && !self.makers.is_empty() && self.rng.percent(25) {
      return self.made(depth, structs);
    }
    if depth > 0 && self.rng.percent(35) {
      match self.focus {
        Focus::Vec => return Ty::vec(self.ty(depth - 1, structs)),
        Focus::Map => return self.map_ty(depth, structs),
        Focus::Enum if !self.enums.is_empty() => {
          return Ty::Enum(*self.rng.pick(&self.enums));
        }
        Focus::Shared => return Ty::Shared(Box::new(self.ty(depth - 1, structs))),
        Focus::Drop if !self.resources.is_empty() => {
          let of = self.resource();
          let Ty::Shared(inner) = of.clone() else {
            return of;
          };
          return match self.rng.below(10) {
            0..5 => of,
            5..7 => Ty::Weak(inner),
            7 => Ty::opt(of),
            _ => Ty::vec(of),
          };
        }
        Focus::Fn if !self.fn_types.is_empty() => return self.fn_ty(),
        Focus::Enum | Focus::Fn | Focus::Drop | Focus::Any => {}
      }
    }
    match self.rng.below(100) {
      0..20 => I64,
      20..30 => Ty::Float(*self.rng.pick(&FloatTy::ALL)),
      30..42 => Ty::Int(*self.rng.pick(&IntTy::ALL)),
      42..48 => Ty::Bool,
      48..62 => Ty::Str,
      _ if depth == 0 => I64,
      62..74 if structs > 0 => Ty::Struct(self.rng.below(structs)),
      74..79 => Ty::opt(self.ty(depth - 1, structs)),
      79..84 if !self.enums.is_empty() => Ty::Enum(*self.rng.pick(&self.enums)),
      84..89 => self.map_ty(depth, structs),
      89..92 => Ty::Shared(Box::new(self.ty(depth - 1, structs))),
      92..94 if !self.fn_types.is_empty() => self.fn_ty(),
      _ => Ty::vec(self.ty(depth - 1, structs)),
    }
  }

  /// A box of a value with a `drop`.
  fn resource(&mut self) -> Ty {
    Ty::Shared(Box::new(Ty::Struct(*self.rng.pick(&self.resources))))
  }

  /// Mostly a box, in a program that is about them, or about closures, whose
  /// state is in one.
  fn first_ty(&mut self) -> Ty {
    if matches!(self.focus, Focus::Shared | Focus::Fn | Focus::Drop) && self.rng.percent(70) {
      return self.box_type();
    }
    self.any_ty()
  }

  fn box_type(&mut self) -> Ty {
    if let Some(ty) = &self.box_ty {
      return ty.clone();
    }
    if self.focus == Focus::Drop {
      let ty = self.resource();
      self.box_ty = Some(ty.clone());
      return ty;
    }
    // The whole program's, so not with this function's parameters.
    let params = std::mem::take(&mut self.params);
    let mut inner = match self.focus == Focus::Fn && self.rng.percent(50) {
      // Which has a function.
      true => Ty::Struct(0),
      false => I64,
    };
    for _ in 0..4 {
      if !matches!(inner, Ty::Int(_) | Ty::Float(_) | Ty::Bool) {
        break;
      }
      inner = self.ty(1, self.plain);
    }
    self.params = params;
    let ty = Ty::Shared(Box::new(inner));
    self.box_ty = Some(ty.clone());
    ty
  }

  fn fn_ty(&mut self) -> Ty {
    if !self.params.is_empty() && self.rng.percent(60) {
      let t = Ty::Param(*self.rng.pick(&self.params));
      // The same few each time, so that a value of one fits another.
      return match self.rng.below(3) {
        0 => Ty::Fn(vec![(t.clone(), false)], Some(Box::new(t))),
        1 => Ty::Fn(vec![(t, true)], None),
        _ => Ty::Fn(vec![], Some(Box::new(t))),
      };
    }
    self.rng.pick(&self.fn_types).clone()
  }

  /// Whether `==` works on it: not where it holds a function or a `Weak`,
  /// which a handle to one does not.
  fn comparable(&self, ty: &Ty) -> bool {
    fn holds_fn(p: &Program, ty: &Ty, seen: &mut HashSet<usize>) -> bool {
      match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str | Ty::Shared(_) => false,
        Ty::Fn(..) | Ty::Weak(_) => true,
        Ty::Param(t) => p.generics[*t].bound == Bound::Nothing,
        Ty::Vec(t) | Ty::Opt(t) | Ty::Map(_, t) => holds_fn(p, t, seen),
        Ty::Struct(s) => p.structs[*s].iter().any(|t| holds_fn(p, t, seen)),
        Ty::Enum(e) => {
          seen.insert(*e) && (p.enums[*e].iter().flatten()).any(|t| holds_fn(p, t, seen))
        }
      }
    }
    !holds_fn(&self.program, ty, &mut HashSet::new())
  }

  fn key_ty(&mut self) -> Ty {
    let own: Vec<Ty> = (self.params.iter().map(|t| Ty::Param(*t)))
      .filter(|t| self.is_key(t))
      .collect();
    if !own.is_empty() && self.rng.percent(60) {
      return self.rng.pick(&own).clone();
    }
    match self.rng.below(10) {
      0..5 => Ty::Str,
      5..8 => I64,
      8 => Ty::Int(*self.rng.pick(&IntTy::ALL)),
      _ => Ty::vec(I64),
    }
  }

  fn map_ty(&mut self, depth: usize, structs: usize) -> Ty {
    let key = self.key_ty();
    Ty::Map(Box::new(key), Box::new(self.ty(depth - 1, structs)))
  }

  fn any_ty(&mut self) -> Ty {
    // A `Vec` is what most of the optimisations are for.
    let ty = self.ty(2, self.plain);
    if matches!(self.focus, Focus::Any | Focus::Vec) && self.rng.percent(25) {
      Ty::vec(ty)
    } else {
      ty
    }
  }

  // ---- functions ----

  /// A function, or some that call themselves and each other.
  fn func(&mut self) {
    let deep = self.rng.percent(35);
    let n = 1 + (deep && self.rng.percent(35)) as usize;
    self.open = self.program.funcs.len();
    let heads: Vec<Head> = (0..n).map(|_| self.head(deep)).collect();
    for (i, head) in heads.into_iter().enumerate() {
      self.finish(self.open + i, head);
    }
    self.open = usize::MAX;
  }

  /// A statement that holds a global while its body can use it, or one that
  /// changes it.
  fn about_global(&mut self, depth: usize) -> Option<Stmt> {
    self.in_global = true;
    let made = match self.rng.below(8) {
      0 => self.if_some(depth),
      1 => self.a_match(depth, &[], false),
      2 => self.each_mut(depth),
      3 | 4 => self.each(depth),
      5 if !self.quiet => {
        self.in_global = false;
        return self.replace_running();
      }
      _ => {
        let s = match self.rng.percent(50) {
          true => self.assign(&[], false),
          false => self.vec_stmt(&[]),
        };
        self.in_global = false;
        return s;
      }
    };
    self.in_global = false;
    made.map(|kind| self.stmt(kind))
  }

  /// Gives a global a function that gives it another one, and goes on to use
  /// what it captured. Then calls it.
  fn replace_running(&mut self) -> Option<Stmt> {
    let globals: Vec<Var> = (self.scope.iter())
      .filter(|l| l.access == Access::Change && self.program.globals.contains_key(&l.var))
      .filter(|l| matches!(self.program.vars[l.var], Ty::Fn(..)))
      .map(|l| l.var)
      .collect();
    if globals.is_empty() {
      return None;
    }
    let var = *self.rng.pick(&globals);
    let ty = self.program.vars[var].clone();
    let on_heap = |t: &Ty| matches!(t, Ty::Str | Ty::Vec(_) | Ty::Map(..) | Ty::Shared(_));
    let mut not = self.never_stored();
    not.extend(&globals);
    let captured = self.place(Access::Read, on_heap, &not)?.0;
    let mut made = self.a_closure(&ty, None, false);
    if let ExprKind::Fn(_, body) = &mut made.kind {
      let other = self.program.plain(&ty);
      let replace = self.stmt(StmtKind::Assign(Place::var(var), None, other));
      let e = self.read(captured);
      body.splice(0..0, [replace, self.print(e)]);
    }
    self.then = self.use_fn(var);
    Some(self.stmt(StmtKind::Assign(Place::var(var), None, made)))
  }

  /// Does with a type parameter what its bound is for: counts with one, or
  /// has it as the key of a `Map`.
  fn use_param(&mut self, t: usize, body: &mut Block) {
    let ty = Ty::Param(t);
    let given = self.program.simplest(&ty);
    if self.program.is_int(&ty) {
      let var = self.new_var(ty.clone());
      self.show(var, Access::Change);
      body.push(self.stmt(StmtKind::Let {
        var,
        mutable: true,
        typed: false,
        init: given.clone(),
      }));
      for _ in 0..1 + self.rng.below(2) {
        let ops = [Op::Add, Op::Sub, Op::Mul, Op::WrapAdd, Op::WrapMul, Op::Xor];
        let op = *self.rng.pick(&ops);
        let by = match self.rng.percent(50) {
          true => self.literal(&ty, 0),
          false => self.expr(&ty, 2),
        };
        body.push(self.stmt(StmtKind::Assign(Place::var(var), Some(op), by)));
      }
      let e = self.read(Place::var(var));
      let s = self.print(e);
      body.push(s);
    }
    if self.is_key(&ty) && self.rng.percent(60) {
      let value = self.small_ty();
      let map = Ty::Map(Box::new(ty.clone()), Box::new(value.clone()));
      body.push(self.declare(map, true));
      let mut p = Place::var(self.scope[self.scope.len() - 1].var);
      for _ in 0..1 + self.rng.below(2) {
        let key = match self.rng.percent(50) {
          true => given.clone(),
          false => self.key(&ty, false),
        };
        p.steps = vec![Step::Key(key)];
        let e = self.expr(&value, 1);
        body.push(self.stmt(StmtKind::Assign(p.clone(), None, e)));
      }
      p.steps.clear();
      let len = Expr::new(I64, ExprKind::Len(Box::new(self.read(p))));
      body.push(self.stmt(StmtKind::Print(len)));
    }
  }

  /// Whether the code being made can call a function.
  fn can_call(&self, f: usize) -> bool {
    let body = |f: usize| &self.program.funcs[f].body;
    let fits = |loops| self.program.is_apart(body(f), loops);
    (f < self.open || self.depth.is_some()) && self.apart.is_none_or(fits)
  }

  fn head(&mut self, deep: bool) -> Head {
    self.scope.clear();
    self.show_globals(85);
    let mut params = Vec::new();
    let depth = deep.then(|| {
      let var = self.new_var(I64);
      self.depths.insert(var);
      self.show(var, Access::Read);
      var
    });
    if self.generic && self.rng.percent(75) {
      // One with `T: Int` has no other, and takes a `T` first.
      self.params = match self.rng.percent(30) {
        true => vec![self.param(Bound::Int)],
        false => self.new_params(1),
      };
      for t in self.params.clone() {
        let var = self.new_var(Ty::Param(t));
        self.program.generics[t].value = Some(var);
        self.show(var, Access::Read);
        params.push((var, false));
      }
    }
    let values = params.len();
    for i in 0..self.rng.below(4) {
      let ty = match i == 0 && self.focus == Focus::Fn && self.rng.percent(60) {
        true => self.fn_ty(),
        false => self.any_ty(),
      };
      let var = self.new_var(ty);
      let is_mut = self.rng.percent(45);
      let access = if is_mut { Access::Change } else { Access::Read };
      if !is_mut && matches!(self.program.vars[var], Ty::Fn(..)) && self.rng.percent(65) {
        self.program.lent.insert(var);
      }
      self.show(var, access);
      params.push((var, is_mut));
    }
    // What a call can give a part of a variable, and a closure that uses
    // another part.
    if self.rng.percent(if self.parts { 60 } else { 10 }) {
      let parts: Vec<Ty> = (self.program.structs[..self.plain].iter())
        .filter(|fields| fields.len() > 1)
        .flatten()
        .filter(|t| !matches!(t, Ty::Fn(..)))
        .cloned()
        .collect();
      if !parts.is_empty() {
        let ty = self.rng.pick(&parts).clone();
        let part = self.new_var(ty);
        self.show(part, Access::Change);
        params.push((part, true));
        // One that gives nothing is there to change something.
        let acts = |t: &&Ty| matches!(t, Ty::Fn(_, None));
        let acts: Vec<Ty> = self.fn_types.iter().filter(acts).cloned().collect();
        let ty = match acts.is_empty() {
          true => Ty::Fn(vec![], None),
          false => self.rng.pick(&acts).clone(),
        };
        let lent = self.new_var(ty);
        self.program.lent.insert(lent);
        self.show(lent, Access::Read);
        params.push((lent, false));
      }
    }
    // A box and what is in it, which a call can give the same of.
    let about = matches!(self.focus, Focus::Shared | Focus::Fn | Focus::Drop);
    let both = (about && self.rng.percent(60)).then(|| {
      let ty = self.box_type();
      let Ty::Shared(inner) = ty.clone() else {
        unreachable!("it is a box")
      };
      let (whole, part) = (self.new_var(ty), self.new_var(*inner));
      // The value in the box can change, or with a `drop` the box itself.
      let (box_mut, is_mut) = match self.focus {
        Focus::Drop => (self.rng.percent(60), false),
        _ => (false, self.rng.percent(40)),
      };
      let access = |is_mut| if is_mut { Access::Change } else { Access::Read };
      self.show(whole, access(box_mut));
      self.show(part, access(is_mut));
      params.push((whole, box_mut));
      params.push((part, is_mut));
      (whole, part)
    });
    let mut ret = self.rng.percent(75).then(|| self.any_ty());
    // What an argument for a function value can be.
    if both.is_some()
      && self.rng.percent(40)
      && let Ty::Fn(params, _) = self.fn_ty()
      && let Some((ty, _)) = params.first()
    {
      ret = Some(ty.clone());
    }
    // The types of a call's come from the first argument that has them.
    let first = !self.ints().is_empty() as usize;
    if first == 0 && self.rng.percent(50) {
      params.rotate_left(values);
    }
    let at = first + self.rng.below(params.len() + 1 - first);
    params.splice(at..at, depth.map(|v| (v, false)));
    self.program.funcs.push(Func {
      generics: std::mem::take(&mut self.params),
      params,
      ret,
      body: vec![],
    });
    Head {
      scope: std::mem::take(&mut self.scope),
      both,
      depth,
    }
  }

  /// Makes the body of a function.
  fn finish(&mut self, f: usize, head: Head) {
    let func = self.program.funcs[f].clone();
    let (params, ret, both) = (func.params, func.ret, head.both);
    self.scope = head.scope;
    self.params = func.generics;
    self.returns = Some(ret.clone());
    self.left = 8;
    let mut body = Vec::new();
    let outer = self.scope.len();
    if let Some(var) = head.depth {
      // With nothing left it goes no deeper.
      let n = Box::new(self.read(Place::var(var)));
      let done = ExprKind::Cmp(Cmp::Le, n, Box::new(Expr::int(0)));
      let e = ret.as_ref().map(|t| self.expr(t, 1));
      let leave = vec![self.stmt(StmtKind::Return(e))];
      let done = Expr::new(Ty::Bool, done);
      body.push(self.stmt(StmtKind::If(done, leave, vec![])));
      self.depth = head.depth;
    }
    for t in self.params.clone() {
      if self.rng.percent(75) {
        self.use_param(t, &mut body);
      }
    }
    if self.focus == Focus::Fn && self.rng.percent(50) {
      let ty = self.first_ty();
      body.push(self.declare(ty, true));
    }
    if let Some((whole, part)) = both
      && self.rng.percent(60)
    {
      let part = if self.focus == Focus::Drop {
        if params.contains(&(whole, true)) {
          let ty = self.box_type();
          let other = self.literal(&ty, 1);
          body.push(self.stmt(StmtKind::Assign(Place::var(whole), None, other)));
        }
        Place {
          var: part,
          steps: vec![Step::Field(0)],
        }
      } else {
        body.extend(self.change_at(value_of(whole)));
        Place::var(part)
      };
      let e = self.read(part);
      let s = self.print(e);
      body.push(s);
    }
    self.stmts(&mut body, 2);
    if !leaves(&body) {
      for (var, _) in &params {
        if self.program.lent.contains(var) && self.rng.percent(80) {
          body.extend(self.use_fn(*var));
        }
      }
    }
    if head.depth.is_some() && !leaves(&body) && self.rng.percent(80) {
      let next = self.open + self.rng.below(self.program.funcs.len() - self.open);
      if let Some(call) = self.call_of(next, true) {
        let s = match self.program.funcs[next].ret.is_some() {
          true => self.print(call),
          false => self.stmt(StmtKind::Do(call)),
        };
        body.push(s);
        // The calls inside it have variables of their own.
        let own: Vec<Var> = self.scope[outer..].iter().map(|l| l.var).collect();
        if !own.is_empty() {
          let var = *self.rng.pick(&own);
          let e = self.read(Place::var(var));
          let s = self.print(e);
          body.push(s);
        }
      }
    }
    if let Some(ty) = &ret {
      let e = self.expr(ty, 2);
      body.push(self.stmt(StmtKind::Return(Some(e))));
    }
    self.scope.clear();
    self.params.clear();
    self.depth = None;
    self.program.funcs[f].body = body;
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
      Ty::Shared(t) => {
        way.push(Step::Value);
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
    let in_box = std::mem::take(&mut self.in_box);
    let in_global = std::mem::take(&mut self.in_global);
    let in_var = std::mem::take(&mut self.in_var);
    let mut wanted: Vec<Ty> = Vec::new();
    let mut found: Vec<(Place, Ty)> = Vec::new();
    for local in &self.scope {
      if local.access == Access::Nothing
        || not.contains(&local.var)
        || self.program.lent.contains(&local.var)
      {
        continue;
      }
      let ty = &self.program.vars[local.var];
      wanted.clear();
      self.parts(ty, 4, &mut wanted);
      // One with a `drop` cannot be copied out of its box or replaced.
      let drops = |t: &Ty| matches!(t, Ty::Struct(s) if self.program.drops.contains(s));
      for want in wanted.iter().filter(|t| ok(t) && !drops(t)) {
        let mut out = Vec::new();
        self.ways(ty, want, 4, &mut Vec::new(), &mut out);
        for mut p in out {
          p.var = local.var;
          // What is in a box can change through any handle, which would
          // show the order of a loop over a `Map`.
          let can_change = match self.program.boxed(&p) {
            true => !self.quiet,
            false => local.access == Access::Change,
          };
          if access == Access::Change && !can_change {
            continue;
          }
          found.push((p, want.clone()));
        }
      }
    }
    if in_global {
      found.retain(|(p, _)| self.program.globals.contains_key(&p.var));
    }
    // Boxes matter most where two parts of the program use one.
    let lean =
      matches!(self.focus, Focus::Shared | Focus::Fn | Focus::Drop) && self.rng.percent(40);
    if in_box || (lean && found.iter().any(|(p, _)| self.program.boxed(p))) {
      found.retain(|(p, _)| self.program.boxed(p));
    }
    let inside = |p: &Place| !p.steps.is_empty() && !self.program.boxed(p);
    if in_var && found.iter().any(|(p, _)| inside(p)) {
      found.retain(|(p, _)| inside(p));
    }
    if !self.beside.is_empty() {
      found.retain(|(p, _)| !self.beside.iter().any(|b| self.program.overlap(b, p)));
      let near = |p: &Place| self.beside.iter().any(|b| b.var == p.var);
      if found.iter().any(|(p, _)| near(p)) && self.rng.percent(80) {
        found.retain(|(p, _)| near(p));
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
        Ty::Vec(t) | Ty::Map(_, t) | Ty::Shared(t) => self.parts(t, depth - 1, out),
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
        self
          .program
          .with_type(Expr::new(ty.clone(), ExprKind::Vec(items)))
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
      Ty::Bool => ExprKind::Bool(self.rng.percent(50)),
      Ty::Vec(t) if **t == I64 => {
        ExprKind::Vec((0..self.rng.below(3)).map(|_| Expr::int(0)).collect())
      }
      Ty::Vec(t) => ExprKind::Vec((0..self.rng.below(3)).map(|_| self.key(t, false)).collect()),
      _ if self.program.is_int(ty) => ExprKind::Int(self.rng.below(4) as i64),
      _ => return self.program.simplest(ty),
    };
    self.program.with_type(Expr::new(ty.clone(), kind))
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
    // What is in a box can change before the index is used.
    if self.rng.percent(20)
      && let Some(var) = self.any_var(&Ty::Shared(Box::new(I64)))
    {
      return self.read(value_of(var));
    }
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
      Ty::Int(t) => ExprKind::Int(match self.rng.below(20) {
        0 => t.most(),
        1 => t.least(),
        2..5 => -(self.rng.below(5) as i64).min(-t.least().max(-9)),
        _ => self.rng.below(12) as i64,
      }),
      // It has to fit every integer type.
      Ty::Param(_) if self.program.is_int(ty) && self.rng.percent(60) => {
        ExprKind::Int(*self.rng.pick(&[0, 1, 2, 3, 7, 11, 100, 127]))
      }
      Ty::Float(t) => ExprKind::Float(self.float_literal(*t)),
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
        let fields = fields.iter().map(|f| self.sub(f, depth)).collect();
        if self.program.drops.contains(s) {
          self.next_id += 1;
          ExprKind::Resource(self.next_id, fields)
        } else {
          ExprKind::Struct(fields)
        }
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
      Ty::Shared(t) if matches!(**t, Ty::Struct(_)) => {
        // One with a `drop` can only be written out here.
        ExprKind::Shared(Box::new(self.literal(t, depth)))
      }
      Ty::Shared(t) => ExprKind::Shared(self.boxed(t, depth)),
      Ty::Weak(t) => {
        let of = Ty::Shared(t.clone());
        let of = match self.place(Access::Read, |t| *t == of, &[]) {
          Some((p, _)) => self.read(p),
          None => self.literal(&of, 0),
        };
        ExprKind::Weak(Box::new(of))
      }
      Ty::Fn(..) if depth == 0 || self.nested >= DEEPEST => return self.program.plain(ty),
      Ty::Param(_) => return self.program.simplest(ty),
      Ty::Fn(..) => return self.a_closure(ty, None, true),
      Ty::Opt(_) if self.rng.percent(30) => ExprKind::None,
      Ty::Opt(t) => ExprKind::Some(Box::new(self.sub(t, depth))),
    };
    self.program.with_type(Expr::new(ty.clone(), kind))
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
    if self
      .rng
      .percent(if self.focus == Focus::Fn { 40 } else { 15 })
      && let Some(call) = self.call_value(Some(ty), false)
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
      Ty::Int(_) => self.int(ty, depth),
      Ty::Param(_) if self.program.is_int(ty) => self.int(ty, depth),
      Ty::Float(_) => self.float(ty, depth),
      Ty::Bool => self.bool(depth),
      Ty::Str => match self.rng.below(3) {
        0 => {
          let of = Some(self.small_ty()).filter(|t| self.shows(t));
          let of = of.unwrap_or(I64);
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
      Ty::Opt(t)
        if (matches!(**t, Ty::Int(_)) || self.program.is_int(t)) && self.rng.percent(35) =>
      {
        self.checked(t, depth)
      }
      Ty::Opt(t) if **t == I64 && self.rng.percent(50) => {
        let of = self.small_comparable();
        let v = self.boxed(&Ty::vec(of.clone()), depth);
        ExprKind::Find(v, self.boxed(&of, depth))
      }
      Ty::Opt(t) if matches!(**t, Ty::Shared(_)) && self.program.timed => {
        let Ty::Shared(inner) = (**t).clone() else {
          unreachable!("it is a box")
        };
        match self.place(Access::Read, |t| *t == Ty::Weak(inner.clone()), &[]) {
          Some((p, _)) => ExprKind::Upgrade(Box::new(self.read(p))),
          None => return self.literal(ty, depth),
        }
      }
      Ty::Opt(t) if self.rng.percent(50) => {
        let (k, of) = self.map_of(t, depth);
        ExprKind::Get(of, k)
      }
      Ty::Struct(_)
      | Ty::Opt(_)
      | Ty::Map(..)
      | Ty::Enum(_)
      | Ty::Shared(_)
      | Ty::Weak(_)
      | Ty::Param(_)
      | Ty::Fn(..) => {
        return self.literal(ty, depth);
      }
    };
    Expr::new(ty.clone(), kind)
  }

  /// A `Map` with values of a type, and a key for it.
  fn map_of(&mut self, value: &Ty, depth: usize) -> (Box<Expr>, Box<Expr>) {
    let key = match self.params.is_empty() {
      true => self.rng.pick(&[Ty::Str, I64]).clone(),
      false => self.key_ty(),
    };
    let k = Box::new(self.key(&key, true));
    let of = Ty::Map(Box::new(key), Box::new(value.clone()));
    (k, self.boxed(&of, depth))
  }

  /// One that `==` works on.
  fn small_comparable(&mut self) -> Ty {
    let ty = self.small_ty();
    if self.comparable(&ty) { ty } else { I64 }
  }

  fn small_ty(&mut self) -> Ty {
    self.ty(1, self.plain)
  }

  fn float_literal(&mut self, t: FloatTy) -> f64 {
    let x = match self.rng.below(10) {
      // Of these an `f32` rounds some.
      0..4 => self.rng.below(2000) as f64 / 10.0,
      4..6 => self.rng.below(20) as f64,
      6 => {
        let near = [0.0001, 0.00001, 1e16, 1e17, 16777217.0, 123456789.0, 0.3];
        *self.rng.pick(&near)
      }
      // At the ends of integer types.
      7 => {
        let ends = [128.0, 255.5, 256.0, 2147483648.0, 4294967296.0];
        let most = 9223372036854775808.0;
        match self.rng.percent(30) {
          true => most,
          false => *self.rng.pick(&ends),
        }
      }
      8 => match t {
        FloatTy::F32 => *self
          .rng
          .pick(&[f32::MAX, f32::MIN_POSITIVE, f32::EPSILON, 1e-45]) as f64,
        FloatTy::F64 => *self
          .rng
          .pick(&[f64::MAX, f64::MIN_POSITIVE, f64::EPSILON, 5e-324]),
      },
      _ => 0.0,
    };
    let x = if self.rng.percent(25) { -x } else { x };
    t.round(x)
  }

  /// A call of a function in `math` whose arguments are all of the type `of`.
  fn math(&mut self, name: &'static str, of: &Ty, count: usize, depth: usize) -> ExprKind {
    let args = (0..count).map(|_| self.sub(of, depth)).collect();
    ExprKind::Math(name, self.rng.percent(40), args)
  }

  fn is_signed(&self, ty: &Ty) -> bool {
    matches!(ty, Ty::Int(t) if t.least() < 0)
  }

  /// A `checked_` function, which gives an `Option` of the integer type `of`.
  fn checked(&mut self, of: &Ty, depth: usize) -> ExprKind {
    if self.is_signed(of) && self.rng.percent(15) {
      return self.math("checked_neg", of, 1, depth);
    }
    let names = [
      "checked_add",
      "checked_sub",
      "checked_mul",
      "checked_div",
      "checked_rem",
    ];
    let name = *self.rng.pick(&names);
    self.math(name, of, 2, depth)
  }

  fn float(&mut self, ty: &Ty, depth: usize) -> ExprKind {
    if self.rng.percent(25) {
      return match self.rng.below(10) {
        0..2 if *ty == Ty::Float(FloatTy::F64) => {
          let name = *self.rng.pick(&["inf", "nan", "PI", "TAU", "E"]);
          ExprKind::Math(name, false, vec![])
        }
        0..5 => {
          let name = *self.rng.pick(&["min", "max"]);
          self.math(name, ty, 2, depth)
        }
        _ => {
          let names = ["sqrt", "floor", "ceil", "round", "trunc", "abs"];
          let name = *self.rng.pick(&names);
          self.math(name, ty, 1, depth)
        }
      };
    }
    if self.rng.percent(25) {
      let from = match self.rng.percent(50) {
        true => Ty::Float(*self.rng.pick(&FloatTy::ALL)),
        false => Ty::Int(*self.rng.pick(&IntTy::ALL)),
      };
      return ExprKind::Cast(self.boxed(&from, depth));
    }
    let op = *self.rng.pick(&[Op::Add, Op::Sub, Op::Mul, Op::Div]);
    ExprKind::Bin(op, self.boxed(ty, depth), self.boxed(ty, depth))
  }

  fn int(&mut self, ty: &Ty, depth: usize) -> ExprKind {
    const U8: Ty = Ty::Int(IntTy::U8);
    if self.rng.percent(10) {
      if self.is_signed(ty) && self.rng.percent(35) {
        return self.math("abs", ty, 1, depth);
      }
      let name = *self.rng.pick(&["min", "max"]);
      return self.math(name, ty, 2, depth);
    }
    match self.rng.below(10) {
      0..2 if *ty == I64 => {
        let of = match self.rng.below(10) {
          0..2 => Ty::Str,
          2..4 => Ty::Map(Box::new(Ty::Str), Box::new(self.small_ty())),
          _ => Ty::vec(self.small_ty()),
        };
        ExprKind::Len(self.boxed(&of, depth))
      }
      2 => {
        let whole = if *ty == U8 {
          Ty::Str
        } else {
          Ty::vec(ty.clone())
        };
        // A place with an index is a `Place`; this indexes any value.
        let (of, i) = (self.slice(&whole, depth), self.small());
        let of = Expr::new(whole, of);
        ExprKind::Index(Box::new(of), Box::new(i))
      }
      3 => {
        let ints = self.ints();
        let from = match !ints.is_empty() && self.rng.percent(50) {
          true => self.rng.pick(&ints).clone(),
          false if self.rng.percent(35) => Ty::Float(*self.rng.pick(&FloatTy::ALL)),
          false => Ty::Int(*self.rng.pick(&IntTy::ALL)),
        };
        ExprKind::Cast(self.boxed(&from, depth))
      }
      4 => {
        let op = *self.rng.pick(&[Op::Shl, Op::Shr]);
        let by = Expr::new(ty.clone(), ExprKind::Int(self.rng.below(8) as i64));
        ExprKind::Bin(op, self.boxed(ty, depth), Box::new(by))
      }
      n => {
        let ops: &[Op] = match n {
          5..8 => &[Op::Add, Op::Sub, Op::Mul],
          8 => &[Op::WrapAdd, Op::WrapSub, Op::WrapMul],
          _ => &[Op::Div, Op::Rem, Op::And, Op::Or, Op::Xor],
        };
        let op = *self.rng.pick(ops);
        ExprKind::Bin(op, self.boxed(ty, depth), self.boxed(ty, depth))
      }
    }
  }

  fn bool(&mut self, depth: usize) -> ExprKind {
    if self.rng.percent(4) {
      let of = Ty::Float(*self.rng.pick(&FloatTy::ALL));
      let name = *self.rng.pick(&["is_nan", "is_finite"]);
      return self.math(name, &of, 1, depth);
    }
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
        let of = self.small_comparable();
        let v = self.boxed(&Ty::vec(of.clone()), depth);
        ExprKind::Contains(v, self.boxed(&of, depth))
      }
      _ => {
        let of = Some(self.any_ty()).filter(|t| self.comparable(t));
        let of = of.unwrap_or(I64);
        let ops: &[Cmp] = match of.ordered(&self.program) || matches!(of, Ty::Float(_)) {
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
    match (from, to) {
      (Some(from), Some(to)) if self.rng.percent(50) => ExprKind::ByRange(of, from, to),
      (from, to) => ExprKind::Slice(of, from, to),
    }
  }

  /// A call of a function that gives `ty`. With `changes`, of one that has a
  /// `mut` parameter, and otherwise of one that has none.
  fn call(&mut self, ty: &Ty, changes: bool) -> Option<Expr> {
    let fits: Vec<usize> = (0..self.program.funcs.len())
      .filter(|&f| self.can_call(f) && self.gives(f, ty).is_some())
      .filter(|&f| self.changes(f) == changes || (changes && self.lends(f)))
      .collect();
    if fits.is_empty() {
      return None;
    }
    let f = *self.rng.pick(&fits);
    self.nest(|g| g.make_call(f, changes, Some(ty)))
  }

  /// The types for a function's parameters with which it gives `ty`, as far
  /// as that decides them.
  fn gives(&self, f: usize, ty: &Ty) -> Option<BTreeMap<usize, Ty>> {
    let func = &self.program.funcs[f];
    let mut with = BTreeMap::new();
    let ret = func.ret.as_ref()?;
    let fits = self.program.fits(ret, ty, &func.generics, &mut with)
      && with.iter().all(|(t, ty)| self.suits(*t, ty));
    fits.then_some(with)
  }

  fn changes(&self, f: usize) -> bool {
    self.program.funcs[f].params.iter().any(|(_, m)| *m)
  }

  /// Whether it is lent a closure, which can change the variables around it.
  fn lends(&self, f: usize) -> bool {
    let params = &self.program.funcs[f].params;
    params.iter().any(|(v, _)| self.program.lent.contains(v))
  }

  /// A call of a function, which can change variables of the caller if
  /// `changes`.
  fn call_of(&mut self, f: usize, changes: bool) -> Option<Expr> {
    self.nest(|g| g.make_call(f, changes, None))
  }

  /// Makes something that has expressions of its own, if that is not too
  /// deep.
  fn nest(&mut self, make: impl FnOnce(&mut Gen) -> Option<Expr>) -> Option<Expr> {
    if self.quiet || self.nested >= DEEPEST {
      return None;
    }
    self.nested += 1;
    let e = make(self);
    self.nested -= 1;
    e
  }

  fn make_call(&mut self, f: usize, changes: bool, gives: Option<&Ty>) -> Option<Expr> {
    let mut with = match gives {
      Some(ty) => self.gives(f, ty)?,
      None => BTreeMap::new(),
    };
    for t in self.program.funcs[f].generics.clone() {
      let given = with.remove(&t).unwrap_or_else(|| self.arg_ty(t));
      // Ever larger types in a recursion would have no end.
      if f >= self.open && !matches!(given, Ty::Param(_)) && self.program.has_params(&given) {
        return None;
      }
      with.insert(t, given);
    }
    let func = self.program.funcs[f].clone();
    let ty = self.program.subst(&func.ret.unwrap_or(Ty::Bool), &with);
    let mut args = Vec::new();
    // Two `mut` arguments may not overlap.
    let mut borrowed = Vec::new();
    let lends = self.lends(f);
    let params = func.params;
    // The same box for the two parameters that `func` makes for one.
    let shared = self.box_ty.clone().and_then(|ty| self.any_var(&ty));
    // Nothing else gives a value with a `drop`.
    let drops = |t: &Ty| matches!(t, Ty::Struct(s) if self.program.drops.contains(s));
    let needed = params.iter().any(|(v, _)| drops(&self.program.vars[*v]));
    let changed = params
      .iter()
      .any(|(v, m)| *m && Some(&self.program.vars[*v]) == self.box_ty.as_ref());
    let shared = match (needed, changed) {
      (true, true) => {
        let ty = self.box_ty.clone()?;
        Some(self.var_with(&ty, Access::Change)?)
      }
      (true, false) => Some(shared?),
      _ => shared.filter(|_| self.rng.percent(75)),
    };
    for (param, is_mut) in params {
      if self.depths.contains(&param) {
        args.push(Arg::Value(match self.depth {
          Some(var) if f >= self.open => {
            let n = self.read(Place::var(var));
            self.bin(Op::Sub, n, Expr::int(1))
          }
          _ => Expr::int(1 + self.rng.below(4) as i64),
        }));
        continue;
      }
      let want = self.program.vars[param].clone();
      let want = self.program.subst(&want, &with);
      if let (Some(var), Some(Ty::Shared(inner))) = (shared, &self.box_ty)
        && (needed || !vars_of(&borrowed).contains(&var))
        && (!is_mut || **inner == want || self.can_change(var))
      {
        if is_mut && self.box_ty.as_ref() == Some(&want) {
          if vars_of(&borrowed).contains(&var) {
            return None;
          }
          borrowed.push(Place::var(var));
        }
        if self.box_ty.as_ref() == Some(&want) {
          args.push(match is_mut {
            true => Arg::Mut(Place::var(var)),
            false => Arg::Value(self.read(Place::var(var))),
          });
          continue;
        }
        if **inner == want {
          args.push(match is_mut {
            true => Arg::Mut(value_of(var)),
            false => {
              // Often a part of it, which is read in place.
              let mut e = self.read(value_of(var));
              if matches!(want, Ty::Vec(_) | Ty::Str) && self.rng.percent(50) {
                let from = Some(Box::new(Expr::int(self.rng.below(2) as i64)));
                e = Expr::new(want, ExprKind::Slice(Box::new(e), from, None));
              }
              Arg::Value(e)
            }
          });
          continue;
        }
      }
      if self.program.lent.contains(&param) {
        let (e, uses) = self.lent_fn(&want, changes, &borrowed);
        borrowed.extend(uses);
        args.push(Arg::Value(e));
        continue;
      }
      args.push(if is_mut {
        // A closure of the same call can then use another part.
        self.in_var = lends && self.rng.percent(70);
        let p = self.mut_arg(&want, &borrowed)?;
        borrowed.push(p.clone());
        Arg::Mut(p)
      } else {
        Arg::Value(self.expr(&want, 1))
      });
    }
    Some(Expr::new(ty, ExprKind::Call(f, args)))
  }

  /// A `mut` argument that overlaps nothing the call borrows already. It can
  /// be another part of the same variable.
  fn mut_arg(&mut self, want: &Ty, borrowed: &[Place]) -> Option<Place> {
    let before = self.beside.len();
    self.beside.extend(in_part(borrowed));
    let near = self.place(Access::Change, |t| t == want, &whole(borrowed));
    self.beside.truncate(before);
    match near {
      Some((p, _)) if !borrowed.iter().any(|b| self.program.overlap(b, &p)) => Some(p),
      _ => Some(
        self
          .place(Access::Change, |t| t == want, &vars_of(borrowed))?
          .0,
      ),
    }
  }

  /// What a function lent to a call uses, if it is a closure written there.
  fn uses(&self, e: &Expr) -> Vec<Place> {
    match &e.kind {
      ExprKind::Fn(params, body) => self.program.outer_places(params, body),
      _ => vec![],
    }
  }

  /// What to give a parameter that is lent a function, and the places that
  /// a `mut` argument then cannot overlap.
  fn lent_fn(&mut self, ty: &Ty, changes: bool, borrowed: &[Place]) -> (Expr, Vec<Place>) {
    let own: Vec<Var> = (self.scope.iter())
      .filter(|l| self.program.lent.contains(&l.var) && self.program.vars[l.var] == *ty)
      .filter(|l| l.access != Access::Nothing)
      .map(|l| l.var)
      .collect();
    // Beside a part of a variable, a closure written here has most to show.
    let parts = in_part(borrowed);
    let other = parts.is_empty() || self.rng.percent(20);
    if other && !own.is_empty() && self.rng.percent(40) {
      let var = *self.rng.pick(&own);
      return (self.read(Place::var(var)), vec![]);
    }
    if other
      && self.rng.percent(25)
      && let Some((p, _)) = self.place(Access::Read, |t| t == ty, &vars_of(borrowed))
    {
      return (self.read(p), vec![]);
    }
    // Whether it uses only other parts of what the call borrows shows once
    // it is made.
    if !parts.is_empty() {
      for _ in 0..3 {
        let before = self.beside.len();
        self.beside.extend(parts.iter().cloned());
        let e = self.a_closure(ty, Some((changes, &whole(borrowed))), true);
        self.beside.truncate(before);
        let used = self.uses(&e);
        let overlaps = |p| borrowed.iter().any(|b| self.program.overlap(b, p));
        if !used.iter().any(overlaps) {
          return (e, used);
        }
      }
    }
    let e = self.a_closure(ty, Some((changes, &vars_of(borrowed))), true);
    let used = self.uses(&e);
    (e, used)
  }

  /// The variables that a closure that can be stored cannot use, as it would
  /// copy them: a function that is lent, and a value with a `drop`.
  fn never_stored(&self) -> Vec<Var> {
    let drops = |t: &Ty| matches!(t, Ty::Struct(s) if self.program.drops.contains(s));
    (self.scope.iter().map(|l| l.var))
      .filter(|v| self.program.lent.contains(v) || drops(&self.program.vars[*v]))
      .collect()
  }

  /// A closure of a type. One that is `lent` uses the variables around it
  /// directly, except those that the call borrows, and can change them if it
  /// says so. Any other gets a copy of each. An `inline` one is on one line.
  fn a_closure(&mut self, ty: &Ty, lent: Option<(bool, &[Var])>, inline: bool) -> Expr {
    let Ty::Fn(types, ret) = ty else {
      unreachable!("a closure has a function's type")
    };
    let before = self.scope.clone();
    let hidden = match lent {
      Some((_, borrowed)) => borrowed.to_vec(),
      None => self.never_stored(),
    };
    for l in &mut self.scope {
      if hidden.contains(&l.var) {
        l.access = Access::Nothing;
      } else if l.access == Access::Change && !lent.is_some_and(|(changes, _)| changes) {
        l.access = Access::Read;
      }
    }
    let ret = ret.as_deref().cloned();
    // In a closure, `return` and `break` are its own.
    let in_loop = self.in_loop.take();
    let returns = self.returns.replace(ret.clone());
    let mut params = Vec::new();
    for (t, is_mut) in types {
      let var = self.new_var(t.clone());
      let access = if *is_mut {
        Access::Change
      } else {
        Access::Read
      };
      self.show(var, access);
      params.push((var, *is_mut));
    }
    self.nested += 1;
    let mut body = Vec::new();
    if !inline {
      self.stmts(&mut body, 1);
    } else if ret.is_none() {
      body.extend(self.boxed_change().or_else(|| self.assign(&[], false)));
    }
    // What a stored closure can keep between calls is in a box.
    if !inline && !leaves(&body) && self.rng.percent(60) {
      body.extend(self.boxed_change());
    }
    if let Some(t) = &ret
      && !leaves(&body)
    {
      let e = self.expr(t, 1);
      body.push(self.stmt(StmtKind::Return(Some(e))));
    }
    self.nested -= 1;
    (self.in_loop, self.returns, self.scope) = (in_loop, returns, before);
    Expr::new(ty.clone(), ExprKind::Fn(params, body))
  }

  /// Changes something in a box.
  fn boxed_change(&mut self) -> Option<Stmt> {
    if matches!(self.focus, Focus::Shared | Focus::Drop)
      && self.rng.percent(40)
      && let Some(var) = self.box_ty.clone().and_then(|ty| self.any_var(&ty))
    {
      return self.change_at(value_of(var));
    }
    self.in_box = true;
    let s = match self.rng.percent(65) {
      true => self.assign(&[], false),
      false => self.vec_stmt(&[]),
    };
    self.in_box = false;
    s
  }

  fn can_change(&self, var: Var) -> bool {
    let change = |l: &Local| l.var == var && l.access == Access::Change;
    self.scope.iter().any(change)
  }

  /// A variable of a type that can be read.
  fn any_var(&mut self, ty: &Ty) -> Option<Var> {
    self.var_with(ty, Access::Read)
  }

  fn var_with(&mut self, ty: &Ty, access: Access) -> Option<Var> {
    let vars: Vec<Var> = (self.scope.iter())
      .filter(|l| l.access == access || (access == Access::Read && l.access == Access::Change))
      .filter(|l| self.program.vars[l.var] == *ty)
      .map(|l| l.var)
      .collect();
    (!vars.is_empty()).then(|| *self.rng.pick(&vars))
  }

  /// Declares a copy of what is at a place.
  fn copy_of(&mut self, p: Place) -> Stmt {
    let init = self.read(p);
    let var = self.new_var(init.ty.clone());
    self.show(var, Access::Change);
    self.stmt(StmtKind::Let {
      var,
      mutable: true,
      typed: false,
      init,
    })
  }

  /// Changes what is at a place in a box, at times through another handle.
  fn change_at(&mut self, mut p: Place) -> Option<Stmt> {
    if self.quiet {
      return None;
    }
    let root = self.program.vars[p.var].clone();
    if matches!(root, Ty::Shared(_)) && self.rng.percent(50) {
      p.var = self.any_var(&root).unwrap_or(p.var);
    }
    if let Ty::Struct(s) = self.type_of(&p)
      && self.program.drops.contains(&s)
    {
      p.steps
        .push(Step::Field(self.rng.below(self.program.structs[s].len())));
    }
    let ty = self.type_of(&p);
    let kind = match &ty {
      Ty::Vec(elem) if self.rng.percent(65) => match self.rng.percent(65) {
        true => StmtKind::Vec(VecOp::Push, p, vec![self.expr(elem, 1)]),
        false => StmtKind::Vec(VecOp::Clear, p, vec![]),
      },
      _ => {
        if let Some(Step::KeyOr(k, _)) = p.steps.last().cloned() {
          p.steps.pop();
          p.steps.push(Step::Key(k));
        }
        let op = (ty == Ty::Str && self.rng.percent(60)).then_some(Op::Add);
        StmtKind::Assign(p, op, self.literal(&ty, 1))
      }
    };
    Some(self.stmt(kind))
  }

  /// A statement that calls the function in a variable, and shows what it
  /// gives.
  fn use_fn(&mut self, var: Var) -> Option<Stmt> {
    let ty = self.program.vars[var].clone();
    let gives = matches!(ty, Ty::Fn(_, Some(_)));
    let call = self.call_place(Place::var(var), ty, true)?;
    Some(match gives && self.rng.percent(80) {
      true => self.print(call),
      false => self.stmt(StmtKind::Do(call)),
    })
  }

  /// A call of a function in a variable or a field, which gives `ty` if there
  /// is one, and with `changes` can have `mut` arguments.
  fn call_value(&mut self, ty: Option<&Ty>, changes: bool) -> Option<Expr> {
    let fits = |t: &Ty| match t {
      Ty::Fn(params, ret) => {
        ty.is_none_or(|ty| ret.as_deref() == Some(ty)) && (changes || !params.iter().any(|p| p.1))
      }
      _ => false,
    };
    let lent: Vec<Var> = (self.scope.iter())
      .filter(|l| l.access != Access::Nothing && self.program.lent.contains(&l.var))
      .filter(|l| fits(&self.program.vars[l.var]))
      .map(|l| l.var)
      .collect();
    let (p, of) = if !lent.is_empty() && self.rng.percent(60) {
      let var = *self.rng.pick(&lent);
      (Place::var(var), self.program.vars[var].clone())
    } else {
      self.place(Access::Read, fits, &[])?
    };
    self.call_place(p, of, changes)
  }

  fn call_place(&mut self, p: Place, of: Ty, changes: bool) -> Option<Expr> {
    self.nest(|g| g.make_value_call(p, of, changes))
  }

  fn make_value_call(&mut self, p: Place, of: Ty, changes: bool) -> Option<Expr> {
    // Any other needs a name first.
    if !matches!(p.steps.last(), None | Some(Step::Field(_))) {
      return None;
    }
    let Ty::Fn(params, ret) = of else { return None };
    if !changes && params.iter().any(|p| p.1) {
      return None;
    }
    let mut borrowed = vec![Place::var(p.var)];
    let root = self.program.vars[p.var].clone();
    let mut args = Vec::new();
    for (want, is_mut) in params {
      args.push(if is_mut {
        let p = self.mut_arg(&want, &borrowed)?;
        borrowed.push(p.clone());
        Arg::Mut(p)
      } else {
        // At times a call that can replace the function.
        let call = match self.rng.percent(50) {
          true => self.call_with(&root, &want),
          false => None,
        };
        Arg::Value(call.unwrap_or_else(|| self.expr(&want, 1)))
      });
    }
    let ty = ret.map_or(Ty::Bool, |t| *t);
    Some(Expr::new(ty, ExprKind::CallFn(p, args)))
  }

  /// A call that gives `ty`, of a function that takes a box of type `of`.
  fn call_with(&mut self, of: &Ty, ty: &Ty) -> Option<Expr> {
    let takes = |f: &Func| f.params.iter().any(|(v, _)| self.program.vars[*v] == *of);
    let fits: Vec<usize> = (0..self.program.funcs.len())
      .filter(|&f| self.can_call(f) && matches!(of, Ty::Shared(_)) && takes(&self.program.funcs[f]))
      .filter(|&f| self.program.funcs[f].ret.as_ref() == Some(ty) && !self.changes(f))
      .collect();
    if fits.is_empty() {
      return None;
    }
    let f = *self.rng.pick(&fits);
    self.call_of(f, false)
  }

  /// What a loop or a `match` that borrows a place keeps from its body. What
  /// is in a box is checked when the program runs instead, so it is left in
  /// reach at times.
  fn kept(&mut self, p: &Place) -> Vec<Var> {
    if self.program.boxed(p) && self.rng.percent(50) {
      self.locked = self.rng.percent(40).then(|| p.clone());
      return vec![];
    }
    vec![p.var]
  }

  /// A chain of `+` with a call in it that changes what the chain reads
  /// before and after: `s + "a" + f(mut s) + s`.
  fn chain(&mut self) -> Option<Expr> {
    let calls: Vec<usize> = (0..self.program.funcs.len())
      .filter(|&f| self.can_call(f) && self.changes(f) && self.program.funcs[f].ret.is_some())
      .collect();
    if calls.is_empty() {
      return None;
    }
    // One that is given a `String` or a number to change, if there is one:
    // these are read when the chain is joined, and not before.
    let plain: Vec<usize> = (calls.iter().copied())
      .filter(|&f| {
        let params = &self.program.funcs[f].params;
        (params.iter()).any(|(v, m)| *m && matches!(self.program.vars[*v], Ty::Str | Ty::Int(_)))
      })
      .collect();
    let f = *self
      .rng
      .pick(if plain.is_empty() { &calls } else { &plain });
    let call = self.call_of(f, true)?;
    let ExprKind::Call(_, args) = &call.kind else {
      return None;
    };
    let mut read: Vec<Expr> = (args.iter())
      .filter_map(|arg| match arg {
        Arg::Mut(p) => Some(self.read(p.clone())),
        _ => None,
      })
      .collect();
    read.push(call);
    let mut read: Vec<Expr> = (read.into_iter())
      .filter(|e| self.shows(&e.ty))
      .map(|e| match e.ty {
        Ty::Str => e,
        _ => Expr::new(Ty::Str, ExprKind::ToStr(Box::new(e))),
      })
      .collect();
    let first = read.first()?.clone();
    read.insert(1, self.literal(&Ty::Str, 0));
    read.push(first);
    read.into_iter().reduce(|a, b| self.bin(Op::Add, a, b))
  }

  // ---- statements ----

  /// Declares a variable, or prints one.
  fn declare(&mut self, ty: Ty, mutable: bool) -> Stmt {
    let init = if matches!(ty, Ty::Fn(..)) && self.rng.percent(70) {
      self.a_closure(&ty, None, false)
    } else {
      let call = match self.rng.percent(30) {
        true => self.call_value(Some(&ty), true),
        false if ty == Ty::Str && self.rng.percent(50) => self.chain(),
        false => self.call(&ty, true),
      };
      match call {
        Some(call) if self.rng.percent(40) => call,
        _ => self.expr(&ty, 2),
      }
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
    let locked = self.locked.take();
    self.stmts(&mut out, depth);
    if let Some(p) = locked
      && !self.quiet
    {
      // Somewhere in the body, so that what is before it has run.
      let e = self.read(p);
      let s = self.print(e);
      let at = self.rng.below(out.len().max(1));
      out.insert(at, s);
    }
    if self.scope.len() > scope && !self.quiet && self.rng.percent(25) {
      let var = self.scope[self.scope.len() - 1].var;
      if !leaves(&out) {
        let e = self.read(Place::var(var));
        let s = self.print(e);
        out.push(s);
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
    // What is to follow the statement around these is not for one of them.
    let outer = self.then.take();
    self.some_stmts(out, depth);
    self.then = outer;
  }

  fn some_stmts(&mut self, out: &mut Block, depth: usize) {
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
      if self.threads && depth > 0 && !self.quiet && self.rng.percent(20) {
        self.thread(out, depth - 1);
        if leaves(out) {
          return;
        }
        continue;
      }
      let Some(s) = self.one(depth) else { continue };
      out.push(s);
      let then = self.then.take();
      if leaves(out) {
        return;
      }
      out.extend(then);
    }
  }

  fn one(&mut self, depth: usize) -> Option<Stmt> {
    if depth > 0 && !self.program.globals.is_empty() && self.rng.percent(15) {
      return self.about_global(depth - 1);
    }
    if depth > 0 && self.rng.percent(20) {
      let kind = match self.focus {
        Focus::Enum => self.a_match(depth - 1, &[], false),
        Focus::Map if self.rng.percent(50) => self.map_loop(depth - 1),
        Focus::Map => self.fill(),
        Focus::Fn if self.rng.percent(50) => {
          let ty = self.fn_ty();
          let s = self.declare(ty, true);
          let var = self.scope[self.scope.len() - 1].var;
          self.then = self.use_fn(var);
          return Some(s);
        }
        Focus::Shared if self.rng.percent(40) => return self.boxed_change(),
        Focus::Shared => {
          self.in_box = true;
          let kind = match self.rng.below(3) {
            0 => self.if_some(depth - 1),
            1 => self.a_match(depth - 1, &[], true),
            _ => self.each_mut(depth - 1),
          };
          self.in_box = false;
          kind
        }
        Focus::Fn => {
          self.in_box = self.rng.percent(50);
          let call = self.call_value(None, true);
          self.in_box = false;
          call.map(|c| match c.ty {
            Ty::Bool => StmtKind::Do(c),
            _ => self.print(c).kind,
          })
        }
        Focus::Drop => match self.rng.below(8) {
          7 => return self.view(),
          0 | 1 => self.if_upgrade(depth - 1, None),
          2 => {
            let s = self.replace_box();
            self.then = self.mark();
            return s;
          }
          5 | 6 => {
            let s = self.lost(depth - 1)?;
            return Some(s);
          }
          3 => {
            // Variables that end with the block, when others can go on.
            let ty = self.box_type();
            let first = self.rng.percent(60).then(|| self.any_var(&ty)).flatten();
            let scope = self.scope.len();
            let copy = first.map(|v| self.copy_of(Place::var(v)));
            let mut body = self.body(depth - 1, &[]);
            self.scope.truncate(scope);
            body.splice(0..0, copy);
            self.then = self.mark();
            Some(StmtKind::Block(body))
          }
          _ => return self.boxed_change(),
        },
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
        let is_fn = matches!(ty, Ty::Fn(..));
        let s = self.declare(ty, mutable);
        if is_fn && self.rng.percent(50) {
          let var = self.scope[self.scope.len() - 1].var;
          self.then = self.use_fn(var);
        }
        return Some(s);
      }
      18..30 => {
        // Often a whole variable, whose copy then shares its buffer.
        let (p, ty) = self.place(
          Access::Read,
          |t| !matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Bool),
          &[],
        )?;
        let from = p.var;
        if self.program.boxed(&p) {
          let s = self.copy_of(p.clone());
          self.then = self.change_at(p);
          return Some(s);
        }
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
      42..45 => self.part_of_field()?,
      45..58 => return self.vec_stmt(&[]),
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
          .filter(|&f| self.can_call(f) && (self.changes(f) || self.lends(f)))
          .collect();
        if calls.is_empty() || self.rng.percent(30) {
          StmtKind::Do(self.call_value(None, true)?)
        } else {
          let both = |f: &usize| self.lends(*f) && self.changes(*f);
          let both: Vec<usize> = calls.iter().copied().filter(both).collect();
          let f = match !both.is_empty() && self.rng.percent(50) {
            true => *self.rng.pick(&both),
            false => *self.rng.pick(&calls),
          };
          StmtKind::Do(self.call_of(f, true)?)
        }
      }
      68..72 if !self.quiet => {
        if self.rng.percent(60)
          && let Some(e) = self.chain()
        {
          return Some(self.print(e));
        }
        let ty = self.any_ty();
        let e = self.expr(&ty, 2);
        return Some(self.print(e));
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
    let ints = self.ints();
    let numbers = |t: &Ty| matches!(t, Ty::Vec(t) if matches!(**t, Ty::Int(_)) || ints.contains(t));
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

  /// A block that holds a part of a field in a variable while the struct
  /// changes: `let r = s.a[1..]`, a change to `s`, and a use of `r`. The
  /// part is read in place when the change is to another field.
  fn part_of_field(&mut self) -> Option<StmtKind> {
    if self.quiet {
      return None;
    }
    let has_parts = |t: &Ty| matches!(t, Ty::Str | Ty::Vec(_));
    let mut found = None;
    for _ in 0..6 {
      let (p, ty) = self.place(Access::Change, has_parts, &[])?;
      if matches!(p.steps.first(), Some(Step::Field(_))) && !self.program.boxed(&p) {
        found = Some((p, ty));
        break;
      }
    }
    let (p, ty) = found?;
    let of = p.var;
    let from = Box::new(Expr::int(self.rng.percent(40) as i64));
    let part = ExprKind::Slice(Box::new(self.read(p)), Some(from), None);
    let scope = self.scope.len();
    let var = self.new_var(ty.clone());
    self.show(var, Access::Read);
    let init = Expr::new(ty.clone(), part);
    let mut body = vec![self.stmt(StmtKind::Let {
      var,
      mutable: false,
      typed: false,
      init,
    })];
    let others: Vec<Var> = (self.scope.iter())
      .map(|l| l.var)
      .filter(|v| *v != of)
      .collect();
    if self.rng.percent(60)
      && let Some((to, _)) = self.place(Access::Change, |t| *t == ty, &others)
    {
      let part = self.read(Place::var(var));
      body.push(self.stmt(match ty {
        Ty::Str => StmtKind::Assign(to, Some(Op::Add), part),
        _ => StmtKind::Vec(VecOp::Append, to, vec![part]),
      }));
    }
    if self.rng.percent(70) {
      body.extend(self.change(of));
    }
    let part = self.read(Place::var(var));
    if self.shows(&ty) {
      body.push(self.print(part));
    }
    self.scope.truncate(scope);
    Some(StmtKind::Block(body))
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
      _ if self.program.is_int(&ty) && self.rng.percent(60) => {
        let ops = [Op::Add, Op::Sub, Op::Mul, Op::WrapAdd, Op::Xor];
        Some(*self.rng.pick(&ops))
      }
      Ty::Float(_) if self.rng.percent(60) => {
        Some(*self.rng.pick(&[Op::Add, Op::Sub, Op::Mul, Op::Div]))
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
      18 if elem.ordered(&self.program) => (VecOp::Sort, vec![]),
      _ => (VecOp::Clear, vec![]),
    };
    Some(self.stmt(StmtKind::Vec(op, p, args)))
  }

  fn closure(&mut self, depth: usize) -> Option<StmtKind> {
    let (p, ty) = self.place(Access::Read, |t| matches!(t, Ty::Vec(_)), &[])?;
    let Ty::Vec(elem) = &ty else { return None };
    let (over, inside) = self.over(p, &ty);
    let param = self.new_var((**elem).clone());
    let (how, gives) = match self.rng.percent(40) {
      true => (How::Filter, Ty::Bool),
      false => (How::Map, self.small_ty()),
    };
    // In a closure, `return` and `break` are its own.
    let (in_loop, returns) = (self.in_loop.take(), self.returns.take());
    let scope = self.scope.len();
    self.show(param, Access::Read);
    let mut body = Vec::new();
    if self.rng.percent(60) {
      body.extend(inside.and_then(|p| self.change_at(p)));
    }
    if self.rng.percent(50) {
      self.stmts(&mut body, depth);
    }
    let e = self.expr(&gives, 2);
    body.push(self.stmt(StmtKind::Yield(e)));
    self.scope.truncate(scope);
    (self.in_loop, self.returns) = (in_loop, returns);
    let var = self.new_var(match how {
      How::Filter => ty,
      _ => Ty::vec(gives),
    });
    self.show(var, Access::Read);
    Some(StmtKind::Closure {
      var,
      how,
      over,
      param,
      body,
    })
  }

  /// Runs `f` to make what another thread runs, or several in a parallel loop.
  /// It can read the variables around it that can be sent, but not `hidden`.
  fn on_thread<T>(&mut self, loops: bool, hidden: &[Var], f: impl FnOnce(&mut Gen) -> T) -> T {
    let before = self.scope.clone();
    for l in &mut self.scope {
      let ty = &self.program.vars[l.var];
      if hidden.contains(&l.var)
        || self.program.globals.contains_key(&l.var)
        || !self.program.can_send(ty)
      {
        l.access = Access::Nothing;
      } else if l.access == Access::Change {
        l.access = Access::Read;
      }
    }
    let (in_loop, returns) = (self.in_loop.take(), self.returns.take());
    let (locked, depth) = (self.locked.take(), self.depth.take());
    let params = std::mem::take(&mut self.params);
    let apart = self.apart;
    self.apart = Some(loops || apart == Some(true));
    let made = f(self);
    self.apart = apart;
    self.params = params;
    (self.locked, self.depth) = (locked, depth);
    (self.in_loop, self.returns) = (in_loop, returns);
    self.scope = before;
    made
  }

  /// The body of a thread, which ends with a value of the type `gives`, if
  /// any, and prints nothing.
  fn thread_body(&mut self, depth: usize, vars: &[(Var, Access)], gives: Option<&Ty>) -> Block {
    for (var, access) in vars {
      self.show(*var, *access);
    }
    let mut body = Vec::new();
    if gives.is_none() || self.rng.percent(65) {
      self.stmts(&mut body, depth);
    }
    if let Some(ty) = gives {
      // The element itself shows where its result ends up.
      let mut own = vars.iter().map(|(var, _)| *var);
      let own = own.rfind(|var| self.program.vars[*var] == *ty);
      let e = match own {
        Some(var) if self.rng.percent(80) => self.read(Place::var(var)),
        _ => self.expr(ty, 2),
      };
      body.push(self.stmt(StmtKind::Yield(e)));
    }
    let program = &mut self.program;
    each_inside(&mut body, &mut |s| {
      if let StmtKind::Print(e) = &s.kind {
        program.vars.push(e.ty.clone());
        s.kind = StmtKind::Let {
          var: program.vars.len() - 1,
          mutable: false,
          typed: false,
          init: e.clone(),
        };
      }
    });
    body
  }

  /// A type that can be sent.
  fn sent_ty(&mut self) -> Ty {
    for _ in 0..4 {
      let ty = self.any_ty();
      if self.program.can_send(&ty) {
        return ty;
      }
    }
    Ty::vec(Ty::Str)
  }

  /// A `Vec` whose elements can be sent.
  fn sent_vec(&mut self, access: Access) -> Option<(Place, Ty)> {
    let program = Program {
      structs: self.program.structs.clone(),
      enums: self.program.enums.clone(),
      drops: self.program.drops.clone(),
      ..Program::default()
    };
    let is_sent = |t: &Ty| matches!(t, Ty::Vec(e) if program.can_send(e));
    self.place(access, is_sent, &[])
  }

  /// Adds a parallel loop over so many elements that a worker takes several
  /// at a time, and prints them all.
  fn long_loop(&mut self, out: &mut Block) {
    let n = 100 + self.rng.below(500) as i64;
    let list = self.new_var(Ty::vec(I64));
    out.push(self.stmt(StmtKind::Let {
      var: list,
      mutable: true,
      typed: true,
      init: Expr::new(Ty::vec(I64), ExprKind::Vec(vec![])),
    }));
    let i = self.new_var(I64);
    let item = self.read(Place::var(i));
    let push = self.stmt(StmtKind::Vec(VecOp::Push, Place::var(list), vec![item]));
    let fill = StmtKind::Range(i, Expr::int(0), Expr::int(n), vec![push]);
    out.push(self.stmt(fill));
    let (index, var) = (self.new_var(I64), self.new_var(I64));
    let vars = [(index, Access::Read), (var, Access::Change)];
    let mut body = self.on_thread(true, &[], |g| g.thread_body(0, &vars, None));
    let index_value = self.read(Place::var(index));
    let add = StmtKind::Assign(Place::var(var), Some(Op::WrapAdd), index_value);
    body.push(self.stmt(add));
    out.push(self.stmt(StmtKind::ParEach(index, var, Place::var(list), body)));
    self.show(list, Access::Change);
    let e = self.read(Place::var(list));
    let s = self.print(e);
    out.push(s);
  }

  /// Adds something that other threads do.
  fn thread(&mut self, out: &mut Block, depth: usize) {
    // What is in a parallel loop cannot wait for a thread.
    let waits = self.apart != Some(true);
    if self.apart.is_none() && self.in_loop.is_none() && self.rng.percent(12) {
      return self.long_loop(out);
    }
    match self.rng.below(10) {
      0..3 => {
        let Some((p, ty)) = self.sent_vec(Access::Read) else {
          return;
        };
        let Ty::Vec(elem) = &ty else { return };
        let (over, _) = self.over(p, &ty);
        let param = self.new_var((**elem).clone());
        let gives = match self.rng.percent(50) {
          true => (**elem).clone(),
          false => self.sent_ty(),
        };
        let body = self.on_thread(true, &[], |g| {
          g.thread_body(depth, &[(param, Access::Read)], Some(&gives))
        });
        let var = self.new_var(Ty::vec(gives));
        self.show(var, Access::Read);
        out.push(self.stmt(StmtKind::Closure {
          var,
          how: How::ParMap,
          over,
          param,
          body,
        }));
      }
      3..5 => {
        let Some((p, Ty::Vec(elem))) = self.sent_vec(Access::Change) else {
          return;
        };
        let (index, var) = (self.new_var(I64), self.new_var(*elem));
        let kept = self.kept(&p);
        // The body cannot use the box, and nothing after it is to.
        self.locked = None;
        let vars = [(index, Access::Read), (var, Access::Change)];
        let body = self.on_thread(true, &kept, |g| g.thread_body(depth, &vars, None));
        out.push(self.stmt(StmtKind::ParEach(index, var, p, body)));
      }
      5..8 if waits => {
        let gives = self.sent_ty();
        let body = self.on_thread(false, &[], |g| g.thread_body(depth, &[], Some(&gives)));
        let sent: Vec<Var> = (names(&[], &body).outer.into_iter())
          .filter(|v| self.can_change(*v))
          .collect();
        let var = self.new_var(gives);
        out.push(self.stmt(StmtKind::Spawn(var, body)));
        // The thread has a copy, which this does not reach.
        if !sent.is_empty() && self.rng.percent(70) {
          let changed = *self.rng.pick(&sent);
          out.extend(self.change(changed));
        }
        if self.rng.percent(50) {
          self.stmts(out, depth);
        }
        if !leaves(out) {
          out.push(self.stmt(StmtKind::Join(var)));
          self.show(var, Access::Read);
        }
      }
      8.. if waits => {
        let made = self.on_thread(false, &[], |g| {
          let (p, ty) = g.sent_vec(Access::Read)?;
          let Ty::Vec(elem) = &ty else { return None };
          let (over, _) = g.over(p, &ty);
          let param = g.new_var((**elem).clone());
          let gives = match g.rng.percent(50) {
            true => (**elem).clone(),
            false => g.sent_ty(),
          };
          let make = g.thread_body(depth, &[(param, Access::Read)], Some(&gives));
          Some((over, param, make, gives))
        });
        let Some((over, param, make, gives)) = made else {
          return;
        };
        let var = self.new_var(gives);
        let mut body = self.loop_body(depth, &[(var, Access::Read)], true);
        if self.apart.is_none() && self.rng.percent(75) {
          // Shows the order they come in.
          let e = self.read(Place::var(var));
          body.insert(0, self.print(e));
        }
        let queued = self.rng.percent(50);
        out.push(self.stmt(StmtKind::Pipe {
          queued,
          over,
          param,
          make,
          var,
          body,
        }));
      }
      _ => {}
    }
  }

  fn if_some(&mut self, depth: usize) -> Option<StmtKind> {
    let is_opt = |t: &Ty| matches!(t, Ty::Opt(_));
    if self.rng.percent(60)
      && let Some((p, Ty::Opt(t))) = self.place(Access::Change, is_opt, &[])
    {
      let var = self.new_var(*t);
      let root = self.kept(&p);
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

  /// Uses what a `Weak` reaches, if it is still there.
  fn if_upgrade(&mut self, depth: usize, of: Option<Var>) -> Option<StmtKind> {
    let (p, ty) = match of {
      Some(var) => (Place::var(var), self.program.vars[var].clone()),
      None => self.place(Access::Read, |t| matches!(t, Ty::Weak(_)), &[])?,
    };
    let Ty::Weak(inner) = ty else { return None };
    let ty = Ty::Shared(inner);
    let e = ExprKind::Upgrade(Box::new(self.read(p)));
    let e = Expr::new(Ty::opt(ty.clone()), e);
    let var = self.new_var(ty);
    let shown = self.read(Place::var(var));
    let mut a = self.body(depth, &[(var, Access::Read)]);
    let first = self.print(shown);
    a.insert(0, first);
    let mut b = self.body(depth, &[]);
    let gone = Expr::new(Ty::Str, ExprKind::Str("gone".to_string()));
    let gone = self.stmt(StmtKind::Print(gone));
    b.insert(0, gone);
    Some(StmtKind::IfLet(var, e, a, b))
  }

  /// A `let` of a value with a `drop`, which keeps its box until the block
  /// ends, and at times takes the handle it came by away.
  fn view(&mut self) -> Option<Stmt> {
    let boxes: Vec<Ty> = (self.resources.iter())
      .map(|s| Ty::Shared(Box::new(Ty::Struct(*s))))
      .collect();
    let (mut p, ty) = self.place(Access::Read, |t| boxes.contains(t), &[])?;
    let change = self.can_change(p.var) && p.steps.is_empty() && self.rng.percent(50);
    if change {
      let other = self.literal(&ty, 1);
      self.then = Some(self.stmt(StmtKind::Assign(p.clone(), None, other)));
    }
    p.steps.push(Step::Value);
    let init = self.read(p);
    let var = self.new_var(init.ty.clone());
    self.show(var, Access::Read);
    let typed = self.rng.percent(30);
    Some(self.stmt(StmtKind::Let {
      var,
      mutable: false,
      typed,
      init,
    }))
  }

  /// Prints something, which shows when a `drop` near it ran.
  fn mark(&mut self) -> Option<Stmt> {
    if self.quiet {
      return None;
    }
    let n = Expr::int(self.next_id as i64);
    Some(self.stmt(StmtKind::Print(n)))
  }

  /// A block with a box that only a `Weak` outside it may still reach after
  /// it, and then a look at whether it does.
  fn lost(&mut self, depth: usize) -> Option<Stmt> {
    let ty = self.box_type();
    let Ty::Shared(inner) = ty.clone() else {
      return None;
    };
    let weak = self.var_with(&Ty::Weak(inner), Access::Change)?;
    let scope = self.scope.len();
    let first = self.declare(ty, true);
    let var = self.scope[self.scope.len() - 1].var;
    let of = self.read(Place::var(var));
    let to = Expr::new(
      self.program.vars[weak].clone(),
      ExprKind::Weak(Box::new(of)),
    );
    let mut body = vec![first];
    body.push(self.stmt(StmtKind::Assign(Place::var(weak), None, to)));
    body.extend(self.body(depth, &[]));
    self.scope.truncate(scope);
    let after = self.if_upgrade(0, Some(weak))?;
    let block = self.stmt(StmtKind::Block(body));
    self.then = Some(self.stmt(after));
    Some(block)
  }

  /// Gives a variable or a part of one another box, or empties what holds
  /// some.
  fn replace_box(&mut self) -> Option<Stmt> {
    let holds = |t: &Ty| match t {
      Ty::Shared(_) => true,
      Ty::Vec(t) | Ty::Opt(t) => matches!(**t, Ty::Shared(_)),
      _ => false,
    };
    let (mut p, ty) = self.place(Access::Change, holds, &[])?;
    if let Some(Step::KeyOr(k, _)) = p.steps.last().cloned() {
      p.steps.pop();
      p.steps.push(Step::Key(k));
    }
    let e = match self.rng.percent(60) {
      true => self.literal(&ty, 1),
      false => self.expr(&ty, 1),
    };
    Some(self.stmt(StmtKind::Assign(p, None, e)))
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
        self.kept(&p)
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
    let ints = self.ints();
    let is_map = |t: &Ty| matches!(t, Ty::Map(k, _) if matches!(**k, Ty::Str | Ty::Int(_)) || ints.contains(k));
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
    if key.ordered(&self.program) && self.rng.percent(20) {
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
      4..6 => self.each(depth),
      6..8 => self.each_mut(depth),
      _ => {
        let vars: Vec<Var> = (self.scope.iter())
          .filter(|l| l.access == Access::Change && self.program.vars[l.var] == I64)
          // Its step is on a line of its own, where a locked one would trap.
          .filter(|l| !self.program.globals.contains_key(&l.var))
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

  fn each(&mut self, depth: usize) -> Option<StmtKind> {
    let is_vec = |t: &Ty| matches!(t, Ty::Vec(_));
    let (p, ty) = self.place(Access::Read, is_vec, &[])?;
    let (e, inside) = self.over(p, &ty);
    let Ty::Vec(elem) = ty else { return None };
    let var = self.new_var(*elem);
    let mut vars = vec![(var, Access::Read)];
    let index = self.rng.percent(40).then(|| self.new_var(I64));
    vars.extend(index.map(|i| (i, Access::Read)));
    let mut lent = Vec::new();
    roots(&self.program, &e, &mut lent);
    let body = self.limit(&lent, Access::Read, |g| {
      let first = inside.filter(|_| g.rng.percent(60));
      let first = first.and_then(|p| g.change_at(p));
      let mut body = g.loop_body(depth, &vars, true);
      body.splice(0..0, first);
      body
    });
    Some(StmtKind::Each(index, var, e, body))
  }

  /// What a loop goes over: mostly a place or a part of it, and which one if
  /// it is in a box, where the loop can change it.
  fn over(&mut self, p: Place, ty: &Ty) -> (Expr, Option<Place>) {
    let inside = self.program.boxed(&p).then(|| p.clone());
    match self.rng.below(100) {
      0..60 => (self.read(p), inside),
      60..80 if inside.is_some() => {
        let from = Box::new(Expr::int(self.rng.below(2) as i64));
        let part = ExprKind::Slice(Box::new(self.read(p)), Some(from), None);
        (Expr::new(ty.clone(), part), inside)
      }
      _ => (self.expr(ty, 1), None),
    }
  }

  fn each_mut(&mut self, depth: usize) -> Option<StmtKind> {
    let is_vec = |t: &Ty| matches!(t, Ty::Vec(_));
    let (p, ty) = self.place(Access::Change, is_vec, &[])?;
    let Ty::Vec(elem) = ty else { return None };
    let var = self.new_var(*elem);
    let mut vars = Vec::new();
    let index = self.rng.percent(40).then(|| self.new_var(I64));
    vars.extend(index.map(|i| (i, Access::Read)));
    vars.push((var, Access::Change));
    let kept = self.kept(&p);
    let body = self.limit(&kept, Access::Nothing, |g| g.loop_body(depth, &vars, true));
    Some(StmtKind::EachMut(index, var, p, body))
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

/// What is in the box of a variable.
fn value_of(var: Var) -> Place {
  Place {
    var,
    steps: vec![Step::Value],
  }
}

/// Whether nothing can follow a block, as it ends by leaving.
fn leaves(block: &Block) -> bool {
  matches!(
    block.last().map(|s| &s.kind),
    Some(StmtKind::Break | StmtKind::Continue | StmtKind::Return(_))
  )
}

/// The variables that a `for` over `e` reads in place.
fn roots(program: &Program, e: &Expr, out: &mut Vec<Var>) {
  match &e.kind {
    // One in a box is copied, so the body can change it.
    ExprKind::Place(p) if !program.boxed(p) => out.push(p.var),
    ExprKind::Slice(a, ..) | ExprKind::ByRange(a, ..) => roots(program, a, out),
    ExprKind::If(_, a, b) => {
      roots(program, a, out);
      roots(program, b, out);
    }
    _ => {}
  }
}

/// Makes the statement with an id do nothing, but still declare what it did.
/// Gives whether it could.
fn defuse(program: &mut Program, id: usize) -> bool {
  let mut gone = None;
  let vars = program.vars.clone();
  let shape = program.shape();
  program.each_block(&mut |block| {
    let Some(i) = block.iter().position(|s| s.id == id) else {
      return;
    };
    let kind = &mut block[i].kind;
    match kind {
      // Nothing simpler gives one.
      StmtKind::Let { var, init, .. } if matches!(&init.ty, Ty::Struct(s) if shape.drops.contains(s)) => {
        gone = Some(*var);
        block.remove(i);
      }
      StmtKind::Let { var, .. }
      | StmtKind::Take { var, .. }
      | StmtKind::Closure { var, .. }
      | StmtKind::Keys(var, _) => {
        let init = shape.simplest(&vars[*var]);
        *kind = StmtKind::Let {
          var: *var,
          mutable: true,
          typed: true,
          init,
        };
      }
      StmtKind::Return(Some(e)) | StmtKind::Yield(e) => *e = shape.simplest(&e.ty),
      StmtKind::Spawn(var, body) => {
        let e = shape.simplest(&vars[*var]);
        body.splice(..body.len().saturating_sub(1), []);
        if let Some(last) = body.last_mut() {
          last.kind = StmtKind::Yield(e);
        }
      }
      _ => {
        block.remove(i);
      }
    }
  });
  // Code that does not run can still use it.
  let uses = |f: &Func, var| names(&f.params, &f.body).outer.contains(&var);
  !gone.is_some_and(|var| program.funcs.iter().any(|f| uses(f, var)))
}

/// Calls `f` with each statement in a block, those in closures included.
fn each_inside(block: &mut Block, f: &mut impl FnMut(&mut Stmt)) {
  let mut one = Program::of_body(std::mem::take(block));
  one.each_block(&mut |block| block.iter_mut().for_each(&mut *f));
  *block = one.funcs.remove(0).body;
}

/// The ids of a statement and those in its blocks.
fn ids(s: &mut Stmt, out: &mut HashSet<usize>) {
  out.insert(s.id);
  for s in s.blocks().into_iter().flatten() {
    ids(s, out);
  }
}
