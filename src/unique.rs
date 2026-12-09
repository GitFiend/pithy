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
//! The analysis of what the loop does with the `Vec` is in `loops.rs`.
//! Runs after the ownership pass, so that its retains count as mentions.
//!
//! What it changes is never seen by a program, only when a copy is made:
//! before the loop rather than at its first write. A loop that writes
//! nothing to a shared buffer, because it runs no times or its writes are
//! in a branch not taken, now copies it anyway.

use crate::ir::*;
use crate::loops::{Relation, Target, Use, declared};
use crate::types::{Ty, TypeTable};

pub fn hoist(program: &mut Program) {
  let types = &program.types;
  for f in &mut program.funcs {
    hoist_block(&mut f.body, &f.locals, types);
  }
}

/// Whether a use of the target leaves its buffer its own: a use of an
/// element or of another part of the local, or an operation on the `Vec`
/// itself that keeps its buffer, such as `len` or `push`. Copying the `Vec`
/// or what holds it, or replacing it, could share the buffer.
fn keeps_unique(used: Use) -> bool {
  match used {
    Use::At(Relation::Element | Relation::Apart, _) => true,
    Use::At(Relation::Whole, access) => matches!(
      access,
      Access::Len | Access::Pop | Access::Push | Access::Reserve | Access::Truncate
    ),
    _ => false,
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
        .filter(|t| t.only(body, keeps_unique))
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

/// The `Vec`s whose elements the loop body changes, reached from a local
/// declared outside it through fields only.
fn targets(body: &[Stmt], locals: &[Local], types: &TypeTable) -> Vec<Target> {
  let declared = declared(body);
  let mut found: Vec<Target> = Vec::new();
  walk(body, &mut |stmt| {
    stmt.kind.each_access(&mut |place, access| {
      let local = &locals[place.local];
      if matches!(access, Access::Read | Access::Len)
        || local.global
        || local.guard
        || declared.contains(&place.local)
      {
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
    });
  });
  found
}

/// Turns the body's steps to the target's elements into `UniqueIndex`.
fn mark(body: &mut [Stmt], target: &Target) {
  let at = target.fields.len();
  let _ = try_walk_mut(body, &mut |stmt| -> Result<(), ()> {
    stmt.kind.each_access_mut(&mut |place, _| {
      if target.relation(place) == Relation::Element
        && let Proj::Index(index) = &place.proj[at]
      {
        place.proj[at] = Proj::UniqueIndex(index.clone());
      }
    });
    Ok(())
  });
}
