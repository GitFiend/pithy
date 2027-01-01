//! Reading a `Vec`'s length and where its elements are once before a loop.
//!
//! A `Vec` is a pointer to a buffer that starts with its length and a pointer
//! to the elements, so each `v[i]` reads three values from memory: the
//! pointer, when `v` is a `mut` parameter or a field, and then those two. In a
//! loop that also writes, the C compiler seldom can tell that the writes leave
//! them alone, and reads them again on every pass. When nothing in the loop
//! can change them, this pass reads them into C variables before the loop, a
//! `StmtKind::Header`, and the loop's elements and lengths come from there.
//!
//! The local a `Header` declares stands for the `Vec` in the places that use
//! it (`Local::header`). Each index is still checked, against the length
//! read before.
//!
//! What could change them is anything that replaces the `Vec`, makes it
//! longer or shorter, lends it `mut`, or writes an element through a step that
//! may first copy a shared buffer. So every mention of the local in the loop
//! has to be one that does none of these. An element is written only through
//! a `UniqueIndex`, or the `InBounds` made of one, whose buffer `unique.rs`
//! has shown to stay the `Vec`'s own. Copying the `Vec` is harmless: it counts
//! one more owner of a buffer that stays where it is.
//!
//! The `Vec` is one a local reaches through fields only, as in `unique.rs`, so
//! reading it before the loop cannot trap or run code. A loop inside another
//! uses what was read before the outer one, where that one allows it.
//!
//! Runs last, after `bounds.rs`, whose two copies of a loop read their own.

use crate::ir::*;
use crate::loops::{Relation, Target, Use, declared};
use crate::types::{Ty, TypeTable};

pub fn read_once(program: &mut Program) {
  let types = &program.types;
  for f in &mut program.funcs {
    block(&mut f.body, &mut f.locals, types);
  }
}

fn block(stmts: &mut Vec<Stmt>, locals: &mut Vec<Local>, types: &TypeTable) {
  let mut i = 0;
  while i < stmts.len() {
    if matches!(stmts[i].kind, StmtKind::Loop(_) | StmtKind::ForRange { .. }) {
      let line = stmts[i].line;
      for (target, ty) in targets(&stmts[i], locals, types) {
        locals.push(Local {
          name: None,
          ty,
          by_ref: false,
          guard: false,
          global: false,
          by_addr: false,
          place_arg: false,
          header: true,
        });
        let header = locals.len() - 1;
        let body = stmts[i].kind.blocks_mut().pop().unwrap();
        use_header(body, &target, header);
        let kind = StmtKind::Header(header, target.place());
        stmts.insert(i, Stmt { kind, line });
        i += 1;
      }
    }
    for body in stmts[i].kind.blocks_mut() {
      block(body, locals, types);
    }
    i += 1;
  }
}

/// The `Vec`s and `String`s whose elements the loop uses, and whose headers
/// nothing in it can change, with their types.
fn targets(stmt: &Stmt, locals: &[Local], types: &TypeTable) -> Vec<(Target, Ty)> {
  let body = stmt.kind.blocks()[0];
  let declared = declared(body);
  let mut found: Vec<(Target, Ty)> = Vec::new();
  walk(body, &mut |stmt| {
    stmt.kind.each_access(&mut |place, _| {
      let local = &locals[place.local];
      if local.global || local.guard || local.header || declared.contains(&place.local) {
        return;
      }
      let mut ty = local.ty.clone();
      let mut fields = Vec::new();
      for step in &place.proj {
        match (step, &ty) {
          (Proj::Field(i), Ty::Struct(..)) => {
            ty = step.ty(&ty, types);
            fields.push(*i);
          }
          (Proj::Index(_) | Proj::UniqueIndex(_) | Proj::InBounds(_), Ty::Vec(_) | Ty::Str) => {
            let target = Target {
              local: place.local,
              fields,
            };
            if !found.iter().any(|(t, _)| *t == target) {
              found.push((target, ty));
            }
            return;
          }
          _ => return,
        }
      }
    });
  });
  found.retain(|(t, _)| t.only(body, keeps_header) && !may_copy(body, t));
  found
}

/// Whether a use of the target leaves its buffer where it is, and as long as
/// it is. `may_copy` looks at how an element is written.
fn keeps_header(used: Use) -> bool {
  match used {
    Use::Copy | Use::At(Relation::Element | Relation::Apart, _) => true,
    Use::At(_, access) => matches!(access, Access::Read | Access::Len),
  }
}

/// Whether the body writes an element of the target through a step that makes
/// the buffer its own first, which may replace it.
fn may_copy(body: &[Stmt], target: &Target) -> bool {
  let at = target.fields.len();
  let mut found = false;
  walk(body, &mut |stmt| {
    stmt.kind.each_access(&mut |place, access| {
      found |= target.relation(place) == Relation::Element
        && matches!(place.proj[at], Proj::Index(_))
        && !matches!(access, Access::Read | Access::Len);
    });
  });
  found
}

/// Turns the body's elements and lengths of the target into the header's.
fn use_header(body: &mut [Stmt], target: &Target, header: LocalId) {
  let at = target.fields.len();
  let _ = try_walk_mut(body, &mut |stmt| -> Result<(), ()> {
    stmt.kind.each_access_mut(&mut |place, access| {
      let used = match target.relation(place) {
        Relation::Element => true,
        Relation::Whole => access == Access::Len,
        _ => false,
      };
      if used {
        place.local = header;
        place.proj.drain(..at);
      }
    });
    Ok(())
  });
}
