//! What a loop body does with a `Vec` from before the loop: shared by the
//! passes that take checks out of loops, `unique.rs` and `bounds.rs`. What a
//! statement could change (`own::changes`) is told by the same `Target`s.
//!
//! Each pass asks whether every mention of the `Vec`'s local in the body
//! is one it accepts, given how the place stands to the `Vec` and what the
//! statement does with it (`ir::Access`). A mention it cannot classify,
//! such as a capture, is accepted by neither.
//!
//! A pointer to the `Vec`, or to what holds it, made before the loop is
//! not a mention, but the exclusivity rule keeps it from being used while
//! the loop uses the `Vec` directly.

use std::collections::HashSet;

use crate::ir::*;
use crate::types::{Ty, TypeTable};

/// A `Vec` a loop uses, or a value that must not change: a local and the
/// fields from it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
  pub(crate) local: LocalId,
  pub(crate) fields: Vec<usize>,
}

/// How a place stands to a target.
#[derive(Clone, Copy, PartialEq)]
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

/// One mention of a target's local.
#[derive(Clone, Copy)]
pub(crate) enum Use {
  /// A place from it, and what the statement does with the place.
  At(Relation, Access),
  /// The whole local as a value: an operand, or a `Retain`.
  Copy,
}

impl Target {
  /// All of a local.
  pub(crate) fn whole(local: LocalId) -> Target {
    Target {
      local,
      fields: Vec::new(),
    }
  }

  /// The field that holds the place, which starts at a local of type `ty`:
  /// as many fields as lead from the local before any other step. The fields
  /// of a `@union` share their bytes, so it ends at one.
  pub(crate) fn holding(place: &Place, ty: &Ty, types: &TypeTable) -> Target {
    let mut ty = ty.clone();
    let mut fields = Vec::new();
    for step in &place.proj {
      match (step, &ty) {
        (Proj::Field(i), Ty::Struct(id, ..)) if !types.structs[*id].union => fields.push(*i),
        _ => break,
      }
      ty = step.ty(&ty, types);
    }
    Target {
      local: place.local,
      fields,
    }
  }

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

  /// Whether `ok` accepts every mention of the target's local in the body.
  pub(crate) fn only(&self, body: &[Stmt], ok: impl Fn(Use) -> bool) -> bool {
    let mut all = true;
    walk(body, &mut |stmt| {
      let mut mentions = 0;
      stmt
        .kind
        .each_local(&mut |id| mentions += usize::from(id == self.local));
      if mentions == 0 {
        return;
      }
      let mut accepted = 0;
      stmt.kind.each_access(&mut |place, access| {
        if place.local == self.local && ok(Use::At(self.relation(place), access)) {
          accepted += 1;
        }
      });
      let mut copy = |op: &Operand| {
        if matches!(op, Operand::Local(id) if *id == self.local) && ok(Use::Copy) {
          accepted += 1;
        }
      };
      match &stmt.kind {
        StmtKind::Let(_, rv) | StmtKind::Eval(rv) => match rv {
          Rvalue::Use(op) => copy(op),
          Rvalue::Call(_, _, args) | Rvalue::CallValue(_, args) | Rvalue::Required { args, .. } => {
            for arg in args {
              if let Arg::Value(op) = arg {
                copy(op);
              }
            }
          }
          _ => {}
        },
        StmtKind::Retain(id) => copy(&Operand::Local(*id)),
        _ => {}
      }
      all &= mentions == accepted;
    });
    all
  }
}

/// The locals the body declares.
pub(crate) fn declared(body: &[Stmt]) -> HashSet<LocalId> {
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
