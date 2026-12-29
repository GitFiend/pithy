//! Joins a chain of `+` on `String`s into one `Rvalue::Concat`, so that
//! `"(" + name + ":" + n.str() + ")"` finds the length of the whole text
//! first and allocates once.
//!
//! Sema makes a `Concat` of two pieces for each `+`. Runs after
//! monomorphization and before the ownership pass. Where a piece is itself a
//! `Concat` made for this one use, its pieces take its place; where it is the
//! text of a number or a `bool`, the number does, and no `String` is made
//! for it. Either is then worked out later than it was written, so it stays
//! as it is when a statement in between could change what it reads.

use std::collections::HashMap;
use std::mem::take;

use crate::ir::*;
use crate::loops::Target;
use crate::own::{changes, find_writers};

pub fn join(program: &mut Program) {
  for f in &mut program.funcs {
    let mut mentions = vec![0; f.locals.len()];
    let mut any = false;
    walk(&f.body, &mut |s| {
      s.kind.each_local(&mut |id| mentions[id] += 1);
      any |= matches!(s.kind, StmtKind::Let(_, Rvalue::Concat { .. }));
    });
    if !any {
      continue;
    }
    let mut closures = HashMap::new();
    find_writers(&f.body, &mut closures);
    let once = (f.locals.iter().zip(&mentions))
      .map(|(l, n)| l.name.is_none() && *n == 1)
      .collect();
    let cx = Cx { closures, once };
    cx.block(&mut f.body);
  }
}

struct Cx {
  /// What each closure and pointer could change; see `find_writers`.
  closures: HashMap<LocalId, Vec<LocalId>>,
  /// Whether each local is a temporary with one use.
  once: Vec<bool>,
}

impl Cx {
  fn block(&self, stmts: &mut Vec<Stmt>) {
    // Where the block declares each text that could be a piece.
    let mut texts: HashMap<LocalId, usize> = HashMap::new();
    let mut gone = vec![false; stmts.len()];
    for i in 0..stmts.len() {
      for body in stmts[i].kind.blocks_mut() {
        self.block(body);
      }
      if let StmtKind::Let(_, Rvalue::Concat { pieces, .. }) = &mut stmts[i].kind {
        let mut joined = Vec::new();
        for piece in take(pieces) {
          let made = match &piece {
            Piece::Str(Operand::Local(id)) => texts.get(id).copied(),
            _ => None,
          };
          match made.and_then(|at| Some((at, self.pieces(&stmts[at..i])?))) {
            Some((at, inner)) => {
              gone[at] = true;
              joined.extend(inner);
            }
            None => joined.push(piece),
          }
        }
        let StmtKind::Let(_, Rvalue::Concat { pieces, .. }) = &mut stmts[i].kind else {
          unreachable!()
        };
        *pieces = joined;
      }
      if let StmtKind::Let(id, Rvalue::Concat { .. } | Rvalue::ToStr(..)) = &stmts[i].kind
        && self.once[*id]
      {
        texts.insert(*id, i);
      }
    }
    let mut gone = gone.into_iter();
    stmts.retain(|_| !gone.next().unwrap());
  }

  /// The pieces of the text that the first statement makes, if none of the
  /// others changes one of them.
  fn pieces(&self, stmts: &[Stmt]) -> Option<Vec<Piece>> {
    let (first, between) = stmts.split_first()?;
    let pieces = match &first.kind {
      StmtKind::Let(_, Rvalue::Concat { pieces, .. }) => pieces.clone(),
      StmtKind::Let(_, Rvalue::ToStr(value, ty)) => vec![Piece::Text(value.clone(), ty.clone())],
      _ => return None,
    };
    let mut read = Vec::new();
    for piece in &pieces {
      piece
        .op()
        .each_local(&mut |id| read.push(Target::whole(id)));
    }
    // A closure or a pointer could change what it reaches.
    let safe = !changes(between, &read, &self.closures);
    safe.then_some(pieces)
  }
}
