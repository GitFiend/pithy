//! Makes a part `v[a..b]` that is only read a view, which borrows the
//! elements, where sema wrote a copy: `let rest = line[1..]`,
//! `out += s[a..b]` and the operands of `+`.
//!
//! Runs after monomorphization, right before the ownership pass, which
//! treats these views as it does those that sema makes: storing one copies
//! it, and what it views is kept until its last use. A part is made a view
//! when nobody can tell it from a copy:
//!
//! - it is a place that starts at a local, and is not in a `Shared` box, a
//!   global or C memory, which something else could change;
//! - it is never stored, changed, or reached by a closure or a pointer. One
//!   that is stored needs the copy, and is best made one at once;
//! - no statement from it to its last use changes the variable or the field
//!   it is a part of, nor one that this shares a buffer with. `s += s[1..]`
//!   is a copy, and `p.out += p.text[1..]` a view: only fields tell places
//!   apart, so in `v[i].out += v[j].text[1..]` it is a copy.
//!
//! A part of a temporary, `f()[1..]`, is a view only as part of a larger
//! expression: a variable that viewed it would keep the whole buffer.

use std::collections::{HashMap, HashSet};

use crate::ir::*;
use crate::loops::Target;
use crate::own::{Owns, changes, consumed, find_closures, reached_only_here, silent};
use crate::types::TypeTable;

pub fn borrow(program: &mut Program, owns: Owns) {
  let types = &program.types;
  for f in &mut program.funcs {
    let mut any = false;
    walk(&f.body, &mut |s| any |= is_copy(&s.kind));
    if !any {
      continue;
    }
    name_parts(&mut f.body, &f.locals);
    let mut closures = HashMap::new();
    find_closures(&f.body, &mut closures);
    let mut kept: HashSet<LocalId> = HashSet::new();
    walk(&f.body, &mut |s| {
      kept.extend(consumed(&s.kind, owns));
      match &s.kind {
        StmtKind::Return(Some(Operand::Local(id))) => {
          kept.insert(*id);
        }
        // A second name for the same handle, which could be stored.
        StmtKind::Let(_, Rvalue::Read(place)) if place.proj.is_empty() => {
          kept.insert(place.local);
        }
        _ => {}
      }
    });
    // A view that sema made reaches what it views, but only to read it.
    let mut behind = HashMap::new();
    walk(&f.body, &mut |s| {
      if let StmtKind::Let(id, Rvalue::Part { view: true, .. }) = &s.kind
        && let Some(viewed) = closures.remove(id)
      {
        behind.insert(*id, viewed.into_iter().map(Target::whole).collect());
      }
    });
    kept.extend(closures.values().flatten());
    // Nor does a closure in the frame change what it reaches.
    walk(&f.body, &mut |s| {
      if let StmtKind::Let(id, Rvalue::Closure(.., Env::Frame)) = &s.kind {
        closures.remove(id);
      }
    });
    let mut cx = Cx {
      locals: &f.locals,
      types,
      closures,
      kept,
      behind,
    };
    cx.block(&mut f.body);
  }
}

fn is_copy(kind: &StmtKind) -> bool {
  matches!(kind, StmtKind::Let(_, Rvalue::Part { view: false, .. }))
}

/// Gives a part right to the variable it is for. `let rest = line[1..]` is a
/// temporary with the part, moved to the variable by the next statement.
fn name_parts(stmts: &mut Vec<Stmt>, locals: &[Local]) {
  for stmt in stmts.iter_mut() {
    for body in stmt.kind.blocks_mut() {
      name_parts(body, locals);
    }
  }
  let mut i = 0;
  while i + 1 < stmts.len() {
    if is_copy(&stmts[i].kind)
      && let StmtKind::Let(variable, Rvalue::Use(Operand::Local(from))) = stmts[i + 1].kind
      && let StmtKind::Let(part, _) = &mut stmts[i].kind
      && *part == from
      && locals[from].name.is_none()
    {
      *part = variable;
      stmts.remove(i + 1);
    }
    i += 1;
  }
}

struct Cx<'a> {
  locals: &'a [Local],
  types: &'a TypeTable,
  /// What each closure and pointer reaches, apart from those that only read.
  closures: HashMap<LocalId, Vec<LocalId>>,
  /// The locals that are stored or returned somewhere, or that a closure or
  /// a pointer reaches.
  kept: HashSet<LocalId>,
  /// What holds the buffers that each view borrows.
  behind: HashMap<LocalId, Vec<Target>>,
}

impl Cx<'_> {
  fn block(&mut self, stmts: &mut [Stmt]) {
    // A use of a view is one of what it views. Those made here do not count
    // yet, but each watches all that is behind it for as long as it is used.
    let mut last: HashMap<LocalId, usize> = HashMap::new();
    let mut made: HashMap<LocalId, usize> = HashMap::new();
    for (i, stmt) in stmts.iter().enumerate() {
      walk(std::slice::from_ref(stmt), &mut |s| {
        s.kind.each_local(&mut |id| {
          last.insert(id, i);
          for viewed in self.behind.get(&id).into_iter().flatten() {
            last.insert(viewed.local, i);
          }
        })
      });
      if let StmtKind::Let(id, _) | StmtKind::Borrow(id, _) = &stmt.kind {
        made.insert(*id, i);
      }
    }
    for i in 0..stmts.len() {
      if let Some((id, behind)) = self.viewed(stmts, i, &made) {
        let end = last.get(&id).copied().unwrap_or(i);
        let mut watched = behind.clone();
        watched.push(Target::whole(id));
        if !changes(&stmts[i + 1..=end], &watched, &self.closures) {
          self.behind.insert(id, behind);
          if let StmtKind::Let(_, Rvalue::Part { view, .. }) = &mut stmts[i].kind {
            *view = true;
          }
        }
      }
      for body in stmts[i].kind.blocks_mut() {
        self.block(body);
      }
    }
  }

  /// The local of a part that could be a view, if statement `i` makes one,
  /// and what must not change while it is used.
  fn viewed(
    &self,
    stmts: &[Stmt],
    i: usize,
    made: &HashMap<LocalId, usize>,
  ) -> Option<(LocalId, Vec<Target>)> {
    let StmtKind::Let(
      id,
      Rvalue::Part {
        src,
        of,
        view: false,
        ..
      },
    ) = &stmts[i].kind
    else {
      return None;
    };
    let root = src.local;
    if *of == PartOf::Ptr
      || self.kept.contains(id)
      || self.closures.contains_key(&root)
      || !self.plain(src)
    {
      return None;
    }
    let mut behind = vec![self.held(src)];
    behind.extend(self.behind.get(&root).into_iter().flatten().cloned());
    if self.locals[root].name.is_none() {
      match made.get(&root).map(|&at| &stmts[at].kind) {
        // A field or an element, read out to take a part of it.
        Some(StmtKind::Let(_, Rvalue::Read(place))) => {
          if self.closures.contains_key(&place.local) || !self.plain(place) {
            return None;
          }
          behind.push(self.held(place));
          behind.extend(self.behind.get(&place.local).into_iter().flatten().cloned());
        }
        Some(StmtKind::Let(..))
          if self.locals[*id].name.is_none() && silent(self.types, &self.locals[root].ty) => {}
        _ => return None,
      }
    }
    Some((*id, behind))
  }

  /// The variable or the field that holds the place.
  fn held(&self, place: &Place) -> Target {
    Target::holding(place, &self.locals[place.local].ty, self.types)
  }

  /// Whether nothing but the local that the place starts at leads to it.
  fn plain(&self, place: &Place) -> bool {
    reached_only_here(place, &self.locals[place.local].ty, self.types)
  }
}
