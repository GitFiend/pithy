//! Hoisting uniqueness checks out of loops.
//!
//! A write to an element of a `Vec`, `v[i] = x`, first makes the buffer the
//! `Vec`'s own, copying it if another value shares it. In a loop that is a
//! check on every pass, which also keeps the C compiler from vectorizing
//! the loop. When nothing in the loop can share the buffer again, this pass
//! makes it unique once, with a `MakeUnique` before the loop, and turns the
//! loop's steps to its elements into `UniqueIndex`, which skip the check.
//!
//! The `Vec` is one a local reaches through fields only, `v` or `s.a.v`,
//! so that finding it again before the loop cannot trap or run code, and
//! the local is declared outside the loop. Something in the loop could
//! share the buffer only by using the `Vec` as a whole value: copying it,
//! storing it, passing it to a call (which could keep it), capturing it,
//! or replacing it. So the pass hoists only when each mention of the local
//! in the loop is one it knows to be harmless: an element of the `Vec`,
//! part of the local apart from the `Vec`, or the `Vec` itself in an
//! operation that keeps its buffer its own, such as `len` or `push`.
//!
//! A pointer to the `Vec`, or to what holds it, made before the loop is
//! not a mention, but the exclusivity rule keeps it from being used while
//! the loop uses the `Vec` directly. Runs after the ownership pass, so that
//! its retains count as mentions.
//!
//! What it changes is never seen by a program, only when a copy is made:
//! before the loop rather than at its first write. A loop that writes
//! nothing to a shared buffer, because it runs no times or its writes are
//! in a branch not taken, now copies it anyway.

use std::collections::HashSet;

use crate::ir::*;
use crate::types::{Ty, TypeTable};

pub fn hoist(program: &mut Program) {
  let types = &program.types;
  for f in &mut program.funcs {
    hoist_block(&mut f.body, &f.locals, types);
  }
}

/// A `Vec` a loop uses elements of: a local and the fields from it.
#[derive(Clone, PartialEq)]
pub(crate) struct Target {
  pub(crate) local: LocalId,
  pub(crate) fields: Vec<usize>,
}

/// How a place stands to a target.
#[derive(PartialEq)]
pub(crate) enum Relation {
  /// It starts from another local.
  Unrelated,
  /// An element of the target, or something inside one.
  Element,
  /// The target itself.
  Whole,
  /// Part of the same local that does not overlap the target.
  Apart,
  /// The local, or a field the target is in, or anything else.
  Overlaps,
}

impl Target {
  pub(crate) fn place(&self) -> Place {
    Place {
      local: self.local,
      proj: self.fields.iter().map(|&i| Proj::Field(i)).collect(),
    }
  }

  pub(crate) fn relation(&self, place: &Place) -> Relation {
    if place.local != self.local {
      return Relation::Unrelated;
    }
    for (k, &field) in self.fields.iter().enumerate() {
      match place.proj.get(k) {
        Some(Proj::Field(i)) if *i == field => {}
        Some(Proj::Field(_)) => return Relation::Apart,
        _ => return Relation::Overlaps,
      }
    }
    match place.proj.get(self.fields.len()) {
      None => Relation::Whole,
      Some(Proj::Index(_) | Proj::UniqueIndex(_) | Proj::InBounds(_)) => Relation::Element,
      Some(_) => Relation::Overlaps,
    }
  }

  /// How many of the statement's mentions of the local, not counting its
  /// nested blocks, are known to leave the target's buffer its own.
  fn harmless(&self, kind: &StmtKind) -> usize {
    // A place that is read, written or lent `mut`.
    let part = |place: &Place| match self.relation(place) {
      Relation::Element | Relation::Apart => 1,
      _ => 0,
    };
    // A place given to an operation that keeps a buffer its own.
    let keeps = |place: &Place| match self.relation(place) {
      Relation::Element | Relation::Apart | Relation::Whole => 1,
      _ => 0,
    };
    let args = |args: &[Arg]| -> usize {
      (args.iter())
        .map(|arg| match arg {
          Arg::Mut(place) => part(place),
          Arg::Value(_) => 0,
        })
        .sum()
    };
    match kind {
      StmtKind::Let(_, rv) | StmtKind::Eval(rv) => match rv {
        Rvalue::Read(place)
        | Rvalue::Tag(place)
        | Rvalue::MapSlots(place)
        | Rvalue::MapGet(place, _)
        | Rvalue::MapHas(place, _)
        | Rvalue::MapRemove(place, _)
        | Rvalue::MapLive(place, _) => part(place),
        Rvalue::Len(place) | Rvalue::Pop(place) => keeps(place),
        Rvalue::Call(_, _, a) | Rvalue::Required { args: a, .. } => args(a),
        Rvalue::CallValue(place, a) => part(place) + args(a),
        _ => 0,
      },
      StmtKind::Assign(place, _)
      | StmtKind::Append(place, _)
      | StmtKind::MapSet(place, ..)
      | StmtKind::VecCopy(place, ..)
      | StmtKind::Borrow(_, place) => part(place),
      StmtKind::Push(place, _) | StmtKind::Reserve(place, _) | StmtKind::Truncate(place, _) => {
        keeps(place)
      }
      _ => 0,
    }
  }

  /// Whether every mention of the target's local in the loop body is one
  /// that `harmless` counts.
  pub(crate) fn only(&self, body: &[Stmt], harmless: impl Fn(&StmtKind) -> usize) -> bool {
    let mut ok = true;
    walk(body, &mut |stmt| {
      let mut mentions = 0;
      stmt
        .kind
        .each_local(&mut |id| mentions += usize::from(id == self.local));
      ok &= mentions == harmless(&stmt.kind);
    });
    ok
  }
}

fn hoist_block(stmts: &mut Vec<Stmt>, locals: &[Local], types: &TypeTable) {
  let mut i = 0;
  while i < stmts.len() {
    if matches!(stmts[i].kind, StmtKind::Loop(_) | StmtKind::ForRange { .. }) {
      let line = stmts[i].line;
      let body = stmts[i].kind.blocks_mut().pop().unwrap();
      let hoisted: Vec<Target> = targets(body, locals, types)
        .into_iter()
        .filter(|t| t.only(body, |kind| t.harmless(kind)))
        .collect();
      for target in &hoisted {
        mark(body, target);
      }
      for target in hoisted {
        let kind = StmtKind::MakeUnique(target.place());
        stmts.insert(i, Stmt { kind, line });
        i += 1;
      }
    }
    for body in stmts[i].kind.blocks_mut() {
      hoist_block(body, locals, types);
    }
    i += 1;
  }
}

/// The `Vec`s whose elements the loop body writes or lends `mut`, reached
/// from a local declared outside it through fields only.
fn targets(body: &[Stmt], locals: &[Local], types: &TypeTable) -> Vec<Target> {
  let mut declared = HashSet::new();
  walk(body, &mut |stmt| match &stmt.kind {
    StmtKind::Let(id, _)
    | StmtKind::Borrow(id, _)
    | StmtKind::Declare(id)
    | StmtKind::ForRange { var: id, .. } => {
      declared.insert(*id);
    }
    _ => {}
  });
  let mut found: Vec<Target> = Vec::new();
  let mut consider = |place: &Place| {
    let local = &locals[place.local];
    if local.global || local.guard || declared.contains(&place.local) {
      return;
    }
    let mut ty = local.ty.clone();
    let mut fields = Vec::new();
    for step in &place.proj {
      match (step, &ty) {
        (Proj::Field(i), Ty::Struct(sid, args)) => {
          ty = types.structs[*sid].fields[*i].1.subst(args);
          fields.push(*i);
        }
        (Proj::Index(_), Ty::Vec(_)) => {
          let target = Target {
            local: place.local,
            fields,
          };
          if !found.contains(&target) {
            found.push(target);
          }
          return;
        }
        _ => return,
      }
    }
  };
  walk(body, &mut |stmt| match &stmt.kind {
    StmtKind::Assign(place, _) | StmtKind::Borrow(_, place) => consider(place),
    StmtKind::Let(_, rv) | StmtKind::Eval(rv) => {
      if let Rvalue::Call(_, _, args) | Rvalue::CallValue(_, args) | Rvalue::Required { args, .. } =
        rv
      {
        for arg in args {
          if let Arg::Mut(place) = arg {
            consider(place);
          }
        }
      }
    }
    _ => {}
  });
  found
}

/// Turns the body's steps to the target's elements into `UniqueIndex`.
fn mark(body: &mut [Stmt], target: &Target) {
  let at = target.fields.len();
  let _ = try_walk_mut(body, &mut |stmt| -> Result<(), ()> {
    stmt.kind.each_place_mut(&mut |place| {
      if target.relation(place) == Relation::Element
        && let Proj::Index(index) = &place.proj[at]
      {
        place.proj[at] = Proj::UniqueIndex(index.clone());
      }
    });
    Ok(())
  });
}
