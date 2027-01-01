//! Taking bounds and overflow checks out of loops.
//!
//! Each `v[i]` checks that `i` is in bounds, and each `+`, `-` and `*` on
//! integers that it does not overflow. In a loop over a range these checks
//! run on every pass, and since each can trap, the C compiler cannot
//! vectorize the loop or keep its values in registers across them.
//!
//! In a loop `for j in a..b` an index is often `j` plus something the loop
//! does not change, `i * n + j`. Such an index takes its smallest value
//! when `j` is `a` and its largest when `j` is `b - 1`, so checking those
//! two once shows it in bounds on every pass, and the sums on the way to it
//! free of overflow. This pass turns the loop into
//!
//! ```text
//! let ok = LoopFacts([...])     // the checks, once
//! if ok { the loop without them } else { the loop as it was }
//! ```
//!
//! so a program behaves exactly as it did: when a check would fail on some
//! pass, the loop as written runs, and traps where it always did, after
//! what it always did. The copy without checks runs only when none could.
//!
//! What it covers:
//! - Innermost loops, whose bodies hold no loop, so that the copies stay
//!   small: `for` over a range, and `while m <= n { ...; m += step }`,
//!   which counts as a range does (`induction`).
//! - An index of an array, or of a `Vec` or `String` that a local reaches
//!   through fields only, whose length the loop cannot change (`loops.rs`
//!   finds what the loop does with it). An index of a `Vec` is left checked where the place
//!   is written and the buffer was not made unique before the loop, since
//!   the write must still check that.
//! - A counter: a local the loop changes only by `x += c` or `x -= c`,
//!   with `c` a constant, at most once a pass. Checking its value after
//!   every pass covers its arithmetic.
//! - An index worked out with `+`, `-` and `*` on `i64`, from numbers,
//!   locals the loop does not change, and the loop's variable at most once
//!   and only added. The arithmetic on the way to such an index needs no
//!   overflow check in the copy either.
//!
//! Runs last, after `unique.rs` has made the steps it can `UniqueIndex`.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ast::BinOp;
use crate::ir::*;
use crate::loops::{Relation, Target, Use, declared};
use crate::types::{IntTy, Ty, TypeTable};

pub fn version(program: &mut Program) {
  let types = &program.types;
  for f in &mut program.funcs {
    version_block(&mut f.body, &mut f.locals, types);
  }
}

fn version_block(stmts: &mut Vec<Stmt>, locals: &mut Vec<Local>, types: &TypeTable) {
  let mut i = 0;
  while i < stmts.len() {
    if let StmtKind::ForRange { body, .. } | StmtKind::Loop(body) = &stmts[i].kind
      && !has_loop(body)
      && let Some((facts, fast)) = plan(&stmts[i], locals, types)
    {
      let line = stmts[i].line;
      locals.push(Local {
        name: None,
        ty: Ty::Bool,
        by_ref: false,
        guard: false,
        global: false,
        by_addr: false,
        place_arg: false,
        header: false,
      });
      let ok = locals.len() - 1;
      let slow = stmts[i].clone();
      stmts[i] = Stmt {
        kind: StmtKind::If(Operand::Local(ok), vec![fast], vec![slow]),
        line,
      };
      let check = StmtKind::Let(ok, Rvalue::LoopFacts(facts));
      stmts.insert(i, Stmt { kind: check, line });
      i += 2;
      continue;
    }
    for body in stmts[i].kind.blocks_mut() {
      version_block(body, locals, types);
    }
    i += 1;
  }
}

fn has_loop(body: &[Stmt]) -> bool {
  let mut found = false;
  walk(body, &mut |stmt| {
    found |= matches!(stmt.kind, StmtKind::Loop(_) | StmtKind::ForRange { .. });
  });
  found
}

/// The checks for the loop `stmt`, and its copy that relies on them, or
/// `None` when it has no check to take out.
fn plan(stmt: &Stmt, locals: &[Local], types: &TypeTable) -> Option<(Vec<Fact>, Stmt)> {
  let (StmtKind::ForRange { body, .. } | StmtKind::Loop(body)) = &stmt.kind else {
    return None;
  };
  let mut cx = Cx {
    var: 0,
    locals,
    written: written(body),
    defs: defs(body),
    steps: BTreeMap::new(),
    start: Sym::Int(0),
    last: Sym::Int(0),
    facts: Vec::new(),
    proven: HashSet::new(),
  };
  cx.steps = steps(body, locals, &cx.defs);
  let mut changed = false;
  match &stmt.kind {
    StmtKind::ForRange {
      var, start, end, ..
    } => {
      if cx.written.contains(var) {
        return None;
      }
      cx.var = *var;
      cx.start = cx.fixed(start)?;
      let end = cx.fixed(end)?;
      cx.last = Sym::Sub(Box::new(end.clone()), Box::new(Sym::Int(1)));
      // The number of passes, when the loop makes any.
      let passes = match &cx.start {
        Sym::Int(0) => end,
        start => Sym::Sub(Box::new(end), Box::new(start.clone())),
      };
      changed |= cx.counters(&passes);
    }
    _ => changed |= cx.induction(body)?,
  }

  let mut fast = stmt.clone();
  let (StmtKind::ForRange {
    body: fast_body, ..
  }
  | StmtKind::Loop(fast_body)) = &mut fast.kind
  else {
    unreachable!()
  };
  let _ = try_walk_mut(fast_body, &mut |s| -> Result<(), ()> {
    s.kind.each_access_mut(&mut |place, access| {
      changed |= cx.place(place, access == Access::Read, body, types);
    });
    Ok(())
  });
  if !changed {
    return None;
  }
  // The arithmetic on the way to each index now cannot overflow.
  let _ = try_walk_mut(fast_body, &mut |s| -> Result<(), ()> {
    if let StmtKind::Let(id, Rvalue::Bin(op, ..)) = &mut s.kind
      && cx.proven.contains(id)
    {
      *op = match op {
        BinOp::Add => BinOp::WrapAdd,
        BinOp::Sub => BinOp::WrapSub,
        _ => BinOp::WrapMul,
      };
    }
    Ok(())
  });
  Some((cx.facts, fast))
}

/// An `i64` that is `base` plus the loop's variable when `var` is set.
/// Without `var`, `base` is always there.
struct Affine {
  base: Option<Sym>,
  var: bool,
}

struct Cx<'a> {
  var: LocalId,
  locals: &'a [Local],
  /// The locals the loop body declares, writes or lends.
  written: HashSet<LocalId>,
  /// The value of each local the body declares once with `let` and never
  /// changes.
  defs: HashMap<LocalId, Rvalue>,
  /// The locals from before the loop that it changes only by a step.
  steps: BTreeMap<LocalId, Step>,
  /// The loop variable's first and last values.
  start: Sym,
  last: Sym,
  facts: Vec<Fact>,
  /// The locals of the body whose arithmetic the facts show cannot overflow.
  proven: HashSet<LocalId>,
}

impl Cx<'_> {
  /// An end of the loop's range as a `Sym`: a number, or a local from
  /// before the loop that it does not change. Of any integer type, such as
  /// the `usize` that counts a `for` over a `Vec`: the check works each
  /// value out exactly, and fails when one does not fit an `i64`.
  fn fixed(&self, op: &Operand) -> Option<Sym> {
    match op {
      Operand::Int(n, _) => Some(Sym::Int(i64::try_from(*n).ok()?)),
      Operand::Local(id)
        if !self.written.contains(id) && matches!(self.locals[*id].ty, Ty::Int(_)) =>
      {
        Some(Sym::Local(*id))
      }
      _ => None,
    }
  }

  /// The operand as an `Affine`. Each local of the body on the way is
  /// added to `proven`, with the facts that show its arithmetic cannot
  /// overflow.
  fn operand(&mut self, op: &Operand) -> Option<Affine> {
    match op {
      Operand::Int(n, IntTy::I64) => Some(Affine {
        base: Some(Sym::Int(i64::try_from(*n).ok()?)),
        var: false,
      }),
      Operand::Local(id) if *id == self.var => Some(Affine {
        base: None,
        var: true,
      }),
      Operand::Local(id) => {
        let local = &self.locals[*id];
        if local.ty != Ty::Int(IntTy::I64) || local.global {
          return None;
        }
        if !self.written.contains(id) {
          return Some(Affine {
            base: Some(Sym::Local(*id)),
            var: false,
          });
        }
        match self.defs.get(id)?.clone() {
          Rvalue::Use(op) => self.operand(&op),
          Rvalue::Bin(bin @ (BinOp::Add | BinOp::Sub | BinOp::Mul), a, b, Ty::Int(IntTy::I64)) => {
            let (a, b) = (self.operand(&a)?, self.operand(&b)?);
            let value = combine(bin, a, b)?;
            self.fits(&value);
            self.proven.insert(*id);
            Some(value)
          }
          _ => None,
        }
      }
      _ => None,
    }
  }

  /// Makes the variable of a `while` loop the loop's variable, when the
  /// loop counts with it: `while m <= n { ...; m += step }`. The body must
  /// start with the test, against a bound and with a step that the loop
  /// does not change, and change `m` only with `m += step` in a statement
  /// of its own after which nothing in the pass mentions `m`. Every other
  /// use of `m` then sees a value from its first one up to the bound, as
  /// in a range, when the step is not negative, which a fact checks. The
  /// step itself cannot overflow when the bound plus the step fits.
  /// `None` when the loop does not count so; otherwise whether the step
  /// no longer needs its check, which it always does.
  fn induction(&mut self, body: &[Stmt]) -> Option<bool> {
    let [test, exit, rest @ ..] = body else {
      return None;
    };
    let StmtKind::Let(cond, Rvalue::Bin(cmp, a, b, Ty::Int(IntTy::I64))) = &test.kind else {
      return None;
    };
    let StmtKind::If(Operand::Local(c), then, els) = &exit.kind else {
      return None;
    };
    if c != cond
      || !then.is_empty()
      || !matches!(
        els[..],
        [Stmt {
          kind: StmtKind::Break,
          ..
        }]
      )
    {
      return None;
    }
    // `m < n` or `n > m`, and the same with `<=` and `>=`.
    let (m, bound, inclusive) = match (cmp, a, b) {
      (BinOp::Lt | BinOp::Le, Operand::Local(m), bound) => (*m, bound, *cmp == BinOp::Le),
      (BinOp::Gt | BinOp::Ge, bound, Operand::Local(m)) => (*m, bound, *cmp == BinOp::Ge),
      _ => return None,
    };
    let bound = self.fixed(bound)?;
    let step = self.steps.get(&m).filter(|step| step.add)?.clone();
    // The step must be a statement of the body itself, so that it runs
    // once a pass, and the last to mention `m`.
    let k = rest.iter().position(|stmt| {
      matches!(&stmt.kind, StmtKind::Assign(Place { local, proj }, _) if *local == m && proj.is_empty())
    })?;
    let mut later = false;
    walk(&rest[k + 1..], &mut |stmt| {
      stmt.kind.each_local(&mut |id| later |= id == m);
    });
    if later {
      return None;
    }
    let value = step.value;
    let step = self.fixed(&step.by)?;
    self.var = m;
    self.start = Sym::Local(m);
    self.last = if inclusive {
      bound
    } else {
      Sym::Sub(Box::new(bound), Box::new(Sym::Int(1)))
    };
    // The step is not negative, and the last value plus it fits.
    self.facts.push(Fact::Below(step.clone(), 1 << 63));
    self.facts.push(Fact::Fits(Sym::Add(
      Box::new(self.last.clone()),
      Box::new(step),
    )));
    self.proven.insert(value);
    Some(true)
  }

  /// Finds the counters of the body: locals from before the loop that it
  /// changes only by adding a constant to them, or taking one away, at
  /// most once a pass, `total += 1`. Such a local ends furthest from where
  /// it starts, at its first value plus the constant times the number of
  /// passes, so when that fits, its arithmetic needs no check. Whether it
  /// found one.
  fn counters(&mut self, passes: &Sym) -> bool {
    let mut found = false;
    let steps: Vec<(LocalId, Step)> = self
      .steps
      .iter()
      .map(|(x, step)| (*x, step.clone()))
      .collect();
    for (x, step) in steps {
      let c = match step.by {
        Operand::Int(n, IntTy::I64) if n >= 0 => i64::try_from(n).ok(),
        _ => None,
      };
      let Some(c) = c else { continue };
      let total = Box::new(match c {
        1 => passes.clone(),
        c => Sym::Mul(Box::new(Sym::Int(c)), Box::new(passes.clone())),
      });
      let start = Box::new(Sym::Local(x));
      self.facts.push(Fact::Fits(if step.add {
        Sym::Add(start, total)
      } else {
        Sym::Sub(start, total)
      }));
      self.proven.insert(step.value);
      found = true;
    }
    found
  }

  /// The facts that show the value fits on every pass: at both ends of the
  /// range when it changes with the loop's variable.
  fn fits(&mut self, value: &Affine) {
    for sym in self.ends(value) {
      self.facts.push(Fact::Fits(sym));
    }
  }

  /// The value's smallest and largest values, or its only one.
  fn ends(&self, value: &Affine) -> Vec<Sym> {
    let at = |end: &Sym| add(value.base.clone(), Some(end.clone())).unwrap_or(Sym::Int(0));
    match value {
      Affine { var: true, .. } => vec![at(&self.start), at(&self.last)],
      Affine {
        base: Some(base), ..
      } => vec![base.clone()],
      Affine { base: None, .. } => Vec::new(),
    }
  }

  /// Turns each step of the place whose index the facts can show to be in
  /// bounds into `InBounds`, adding the facts. `read` is whether the place
  /// is only read. Whether a step changed.
  fn place(&mut self, place: &mut Place, read: bool, body: &[Stmt], types: &TypeTable) -> bool {
    let mut changed = false;
    let mut ty = self.locals[place.local].ty.clone();
    // The fields from the local so far, while there are only fields.
    let mut fields = Some(Vec::new());
    for k in 0..place.proj.len() {
      let next = match (&place.proj[k], &ty) {
        (Proj::Field(i), Ty::Struct(..)) => {
          if let Some(fields) = &mut fields {
            fields.push(*i);
          }
          place.proj[k].ty(&ty, types)
        }
        (Proj::Index(index), Ty::Array(elem, n)) => {
          if self.in_bounds(index, |sym| Fact::Below(sym, *n)) {
            place.proj[k] = Proj::InBounds(index.clone());
            changed = true;
          }
          (**elem).clone()
        }
        (Proj::Index(index) | Proj::UniqueIndex(index), Ty::Vec(_) | Ty::Str) => {
          let elem = match &ty {
            Ty::Vec(elem) => (**elem).clone(),
            _ => Ty::Int(IntTy::U8),
          };
          let unique = matches!(place.proj[k], Proj::UniqueIndex(_));
          if (read || unique)
            && let Some(fields) = &fields
            && self.len_stays(place.local, fields, body)
          {
            let target = Place {
              local: place.local,
              proj: place.proj[..k].to_vec(),
            };
            let index = index.clone();
            if self.in_bounds(&index, |sym| Fact::InLen(sym, target.clone())) {
              place.proj[k] = Proj::InBounds(index);
              changed = true;
            }
          }
          elem
        }
        _ => return changed,
      };
      if !matches!(place.proj[k], Proj::Field(_)) {
        fields = None;
      }
      ty = next;
    }
    changed
  }

  /// Whether the index is one the facts can show in bounds, adding them,
  /// made by `fact` from each end of its range.
  fn in_bounds(&mut self, index: &Operand, fact: impl Fn(Sym) -> Fact) -> bool {
    // Facts and marks from an index that turns out not to be affine are
    // dropped.
    let (facts, proven) = (self.facts.len(), self.proven.clone());
    let Some(value) = self.operand(index) else {
      self.facts.truncate(facts);
      self.proven = proven;
      return false;
    };
    for sym in self.ends(&value) {
      self.facts.push(fact(sym));
    }
    true
  }

  /// Whether nothing in the loop body can change the length of the `Vec`
  /// a local reaches through the fields.
  fn len_stays(&self, local: LocalId, fields: &[usize], body: &[Stmt]) -> bool {
    let l = &self.locals[local];
    if l.global || l.guard || declared(body).contains(&local) {
      return false;
    }
    let target = Target {
      local,
      fields: fields.to_vec(),
    };
    target.only(body, keeps_len)
  }
}

/// `op` of two affine values, when the result is one.
fn combine(op: BinOp, a: Affine, b: Affine) -> Option<Affine> {
  match op {
    BinOp::Add if !(a.var && b.var) => Some(Affine {
      base: add(a.base, b.base),
      var: a.var || b.var,
    }),
    BinOp::Sub if !b.var => {
      let base = match (a.base, b.base) {
        (a, None) => a,
        (None, Some(b)) => Some(Sym::Sub(Box::new(Sym::Int(0)), Box::new(b))),
        (Some(a), Some(b)) => Some(Sym::Sub(Box::new(a), Box::new(b))),
      };
      Some(Affine { base, var: a.var })
    }
    BinOp::Mul if !a.var && !b.var => Some(Affine {
      base: Some(Sym::Mul(Box::new(a.base?), Box::new(b.base?))),
      var: false,
    }),
    _ => None,
  }
}

fn add(a: Option<Sym>, b: Option<Sym>) -> Option<Sym> {
  match (a, b) {
    (a, None | Some(Sym::Int(0))) => a,
    (None | Some(Sym::Int(0)), b) => b,
    (Some(a), Some(b)) => Some(Sym::Add(Box::new(a), Box::new(b))),
  }
}

/// Whether a use of the target leaves its length as it is: one that reads
/// or copies it or reserves room in it, or that changes only its elements
/// or another part of the local.
fn keeps_len(used: Use) -> bool {
  match used {
    Use::Copy => true,
    Use::At(_, Access::Read | Access::Len | Access::Reserve | Access::MakeUnique) => true,
    Use::At(relation, _) => matches!(relation, Relation::Element | Relation::Apart),
  }
}

/// The locals the body declares, or whose value it could change.
fn written(body: &[Stmt]) -> HashSet<LocalId> {
  let mut found = declared(body);
  found.extend(changed(body));
  found
}

/// The locals whose value the body could change after they have one: by
/// anything but reading them, or by capturing them.
fn changed(body: &[Stmt]) -> HashSet<LocalId> {
  let mut found = HashSet::new();
  walk(body, &mut |stmt| {
    stmt.kind.each_access(&mut |place, access| {
      if !matches!(access, Access::Read | Access::Len) {
        found.insert(place.local);
      }
    });
    match &stmt.kind {
      StmtKind::Let(_, Rvalue::Closure(_, _, captures, _))
      | StmtKind::Eval(Rvalue::Closure(_, _, captures, _)) => found.extend(captures),
      StmtKind::Lock(id) | StmtKind::Drop(id) => {
        found.insert(*id);
      }
      _ => {}
    }
  });
  found
}

/// How a loop body changes a local from before it, when the only change
/// is one statement `x = x + by` or `x = x - by`, as `x += by` makes.
#[derive(Clone)]
struct Step {
  /// The local the statement stores, worked out from `x` by a `Bin`.
  value: LocalId,
  /// Whether the step adds.
  add: bool,
  by: Operand,
}

/// The `i64` locals the body changes only by a step.
fn steps(
  body: &[Stmt],
  locals: &[Local],
  defs: &HashMap<LocalId, Rvalue>,
) -> BTreeMap<LocalId, Step> {
  // The locals the body changes in any other way, and the values it
  // stores in all of each local.
  let mut other = declared(body);
  let mut assigns: BTreeMap<LocalId, Vec<LocalId>> = BTreeMap::new();
  walk(body, &mut |stmt| {
    match &stmt.kind {
      StmtKind::Assign(Place { local, proj }, Operand::Local(value)) if proj.is_empty() => {
        assigns.entry(*local).or_default().push(*value);
        return;
      }
      StmtKind::Let(_, Rvalue::Closure(_, _, captures, _))
      | StmtKind::Eval(Rvalue::Closure(_, _, captures, _)) => other.extend(captures),
      StmtKind::Lock(id) | StmtKind::Drop(id) => {
        other.insert(*id);
      }
      _ => {}
    }
    stmt.kind.each_access(&mut |place, access| {
      if !matches!(access, Access::Read | Access::Len) {
        other.insert(place.local);
      }
    });
  });
  // In the locals' order, so the C is the same on every run.
  let mut found = BTreeMap::new();
  for (x, values) in assigns {
    let local = &locals[x];
    let [value] = values[..] else { continue };
    if other.contains(&x) || local.global || local.ty != Ty::Int(IntTy::I64) {
      continue;
    }
    let Some(Rvalue::Bin(op @ (BinOp::Add | BinOp::Sub), a, b, Ty::Int(IntTy::I64))) =
      defs.get(&value)
    else {
      continue;
    };
    // A read of `x` as it is before the step.
    let reads_x = |op: &Operand| match op {
      Operand::Local(r) => match defs.get(r) {
        Some(Rvalue::Use(Operand::Local(id))) => *id == x,
        Some(Rvalue::Read(Place { local, proj })) => *local == x && proj.is_empty(),
        _ => false,
      },
      _ => false,
    };
    let by = if reads_x(a) {
      b
    } else if *op == BinOp::Add && reads_x(b) {
      a
    } else {
      continue;
    };
    let add = *op == BinOp::Add;
    found.insert(
      x,
      Step {
        value,
        add,
        by: by.clone(),
      },
    );
  }
  found
}

/// The value of each local the body declares with a single `let` and never
/// changes, so that it has that value wherever it is used. Without the
/// second part, `var nr = r` and then `nr += 1` would pass for `r`.
fn defs(body: &[Stmt]) -> HashMap<LocalId, Rvalue> {
  let mut found: HashMap<LocalId, Option<Rvalue>> = HashMap::new();
  walk(body, &mut |stmt| {
    if let StmtKind::Let(id, rv) = &stmt.kind {
      found
        .entry(*id)
        .and_modify(|v| *v = None)
        .or_insert(Some(rv.clone()));
    }
  });
  let changed = changed(body);
  found
    .into_iter()
    .filter(|(id, _)| !changed.contains(id))
    .filter_map(|(id, rv)| Some((id, rv?)))
    .collect()
}
