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
//! - Innermost `for` loops over a range, whose bodies hold no loop, so
//!   that the copies stay small.
//! - An index of an array, or of a `Vec` or `String` that a local reaches
//!   through fields only, whose length the loop cannot change (`only`, as
//!   in `unique.rs`). An index of a `Vec` is left checked where the place
//!   is written and the buffer was not made unique before the loop, since
//!   the write must still check that.
//! - An index worked out with `+`, `-` and `*` on `i64`, from numbers,
//!   locals the loop does not change, and the loop's variable at most once
//!   and only added. The arithmetic on the way to such an index needs no
//!   overflow check in the copy either.
//!
//! Runs last, after `unique.rs` has made the steps it can `UniqueIndex`.

use std::collections::{HashMap, HashSet};

use crate::ast::BinOp;
use crate::ir::*;
use crate::types::{IntTy, Ty, TypeTable};
use crate::unique::{Relation, Target};

pub fn version(program: &mut Program) {
  let types = &program.types;
  for f in &mut program.funcs {
    version_block(&mut f.body, &mut f.locals, types);
  }
}

fn version_block(stmts: &mut Vec<Stmt>, locals: &mut Vec<Local>, types: &TypeTable) {
  let mut i = 0;
  while i < stmts.len() {
    if let StmtKind::ForRange { body, .. } = &stmts[i].kind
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
  let StmtKind::ForRange {
    var,
    start,
    end,
    body,
  } = &stmt.kind
  else {
    return None;
  };
  let mut cx = Cx {
    var: *var,
    locals,
    written: written(body),
    defs: defs(body),
    start: Sym::Int(0),
    last: Sym::Int(0),
    facts: Vec::new(),
    proven: HashSet::new(),
  };
  if cx.written.contains(var) {
    return None;
  }
  cx.start = cx.fixed(start)?;
  cx.last = Sym::Sub(Box::new(cx.fixed(end)?), Box::new(Sym::Int(1)));

  let mut fast = stmt.clone();
  let StmtKind::ForRange { body: fast_body, .. } = &mut fast.kind else {
    unreachable!()
  };
  let mut changed = false;
  let _ = try_walk_mut(fast_body, &mut |s| -> Result<(), ()> {
    if let StmtKind::Let(_, Rvalue::Read(place)) | StmtKind::Eval(Rvalue::Read(place)) =
      &mut s.kind
    {
      changed |= cx.place(place, true, body, types);
    } else {
      s.kind.each_place_mut(&mut |place| {
        changed |= cx.place(place, false, body, types);
      });
    }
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
  /// The value each local the body declares once with `let` gets.
  defs: HashMap<LocalId, Rvalue>,
  /// The loop variable's first and last values.
  start: Sym,
  last: Sym,
  facts: Vec<Fact>,
  /// The locals of the body whose arithmetic the facts show cannot overflow.
  proven: HashSet<LocalId>,
}

impl Cx<'_> {
  /// An end of the loop's range as a `Sym`: a number, or a local from
  /// before the loop that it does not change.
  fn fixed(&self, op: &Operand) -> Option<Sym> {
    match op {
      Operand::Int(n, IntTy::I64) => Some(Sym::Int(i64::try_from(*n).ok()?)),
      Operand::Local(id)
        if !self.written.contains(id) && self.locals[*id].ty == Ty::Int(IntTy::I64) =>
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
      Affine { base: Some(base), .. } => vec![base.clone()],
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
        (Proj::Field(i), Ty::Struct(sid, args)) => {
          if let Some(fields) = &mut fields {
            fields.push(*i);
          }
          types.structs[*sid].fields[*i].1.subst(args)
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
    target.only(body, |kind| keeps_len(&target, kind))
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

/// How many of the statement's mentions of the target's local are known
/// to leave the target's length as it is.
fn keeps_len(target: &Target, kind: &StmtKind) -> usize {
  let rel = |place: &Place| target.relation(place);
  // Anything but the target or what holds it.
  let part = |place: &Place| usize::from(matches!(rel(place), Relation::Element | Relation::Apart));
  // That, or the target itself.
  let whole = |place: &Place| {
    usize::from(matches!(
      rel(place),
      Relation::Element | Relation::Apart | Relation::Whole
    ))
  };
  let value = |op: &Operand| usize::from(matches!(op, Operand::Local(id) if *id == target.local));
  let args = |args: &[Arg]| -> usize {
    (args.iter())
      .map(|arg| match arg {
        Arg::Mut(place) => part(place),
        Arg::Value(op) => value(op),
      })
      .sum()
  };
  match kind {
    StmtKind::Let(_, rv) | StmtKind::Eval(rv) => match rv {
      Rvalue::Read(place) | Rvalue::Len(place) => whole(place),
      Rvalue::Tag(place)
      | Rvalue::Pop(place)
      | Rvalue::MapSlots(place)
      | Rvalue::MapGet(place, _)
      | Rvalue::MapHas(place, _)
      | Rvalue::MapRemove(place, _)
      | Rvalue::MapLive(place, _) => part(place),
      Rvalue::Use(op) => value(op),
      Rvalue::Call(_, _, a) | Rvalue::Required { args: a, .. } => args(a),
      Rvalue::CallValue(place, a) => part(place) + args(a),
      _ => 0,
    },
    StmtKind::Assign(place, _)
    | StmtKind::Append(place, _)
    | StmtKind::MapSet(place, ..)
    | StmtKind::VecCopy(place, ..)
    | StmtKind::Borrow(_, place)
    | StmtKind::Push(place, _)
    | StmtKind::Truncate(place, _) => part(place),
    StmtKind::Reserve(place, _) | StmtKind::MakeUnique(place) => whole(place),
    StmtKind::Retain(id) => usize::from(*id == target.local),
    _ => 0,
  }
}

/// The locals the body declares.
fn declared(body: &[Stmt]) -> HashSet<LocalId> {
  let mut found = HashSet::new();
  walk(body, &mut |stmt| match &stmt.kind {
    StmtKind::Let(id, _)
    | StmtKind::Borrow(id, _)
    | StmtKind::Declare(id)
    | StmtKind::Init(id, _)
    | StmtKind::ForRange { var: id, .. } => {
      found.insert(*id);
    }
    _ => {}
  });
  found
}

/// The locals the body declares, or whose value it could change: by
/// writing to them, lending them `mut`, borrowing them or capturing them.
fn written(body: &[Stmt]) -> HashSet<LocalId> {
  let mut found = declared(body);
  walk(body, &mut |stmt| match &stmt.kind {
    StmtKind::Let(_, rv) | StmtKind::Eval(rv) => match rv {
      Rvalue::Pop(place) | Rvalue::MapRemove(place, _) => {
        found.insert(place.local);
      }
      Rvalue::Call(_, _, args) | Rvalue::CallValue(_, args) | Rvalue::Required { args, .. } => {
        for arg in args {
          if let Arg::Mut(place) = arg {
            found.insert(place.local);
          }
        }
      }
      Rvalue::Closure(_, _, captures, _) => found.extend(captures),
      _ => {}
    },
    StmtKind::Assign(place, _)
    | StmtKind::Push(place, _)
    | StmtKind::Reserve(place, _)
    | StmtKind::Truncate(place, _)
    | StmtKind::Append(place, _)
    | StmtKind::MapSet(place, ..)
    | StmtKind::VecCopy(place, ..)
    | StmtKind::Borrow(_, place)
    | StmtKind::MakeUnique(place) => {
      found.insert(place.local);
    }
    StmtKind::Lock(id) | StmtKind::Drop(id) => {
      found.insert(*id);
    }
    _ => {}
  });
  found
}

/// The value of each local the body declares with a single `let`.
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
  found.into_iter().filter_map(|(id, rv)| Some((id, rv?))).collect()
}
