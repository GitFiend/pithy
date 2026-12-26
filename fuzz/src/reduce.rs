//! Makes a failing program smaller, as long as it fails in the same way.

use std::time::{Duration, Instant};

use crate::ast::*;

const LONGEST: Duration = Duration::from_secs(60);

/// The smallest program found from `program` that `fails`.
pub fn reduce(mut program: Program, fails: impl Fn(&Program) -> bool) -> Program {
  let started = Instant::now();
  loop {
    let mut changed = false;
    for pass in [
      in_one_file,
      remove_stmts,
      unwrap_stmts,
      simplify_exprs,
      simplify_globals,
      inline_lets,
    ] {
      changed |= pass(&mut program, &|p: &Program| {
        started.elapsed() < LONGEST && fails(p)
      });
    }
    if !changed || started.elapsed() >= LONGEST {
      return program;
    }
  }
}

type Fails<'a> = &'a dyn Fn(&Program) -> bool;

/// Keeps a change to the program if it still fails.
fn attempt(program: &mut Program, fails: Fails, change: impl FnOnce(&mut Program) -> bool) -> bool {
  let mut smaller = program.clone();
  let keep = change(&mut smaller) && fails(&smaller);
  if keep {
    *program = smaller;
  }
  keep
}

/// Changes the block numbered `n`, and says whether that did something.
fn in_block(program: &mut Program, n: usize, f: impl FnOnce(&mut Block) -> bool) -> bool {
  let (mut i, mut f, mut done) = (0, Some(f), false);
  program.each_block(&mut |block| {
    if i == n
      && let Some(f) = f.take()
    {
      done = f(block);
    }
    i += 1;
  });
  done
}

fn in_one_file(program: &mut Program, fails: Fails) -> bool {
  attempt(program, fails, |p| std::mem::take(&mut p.layout) != 0)
}

fn block_sizes(program: &mut Program) -> Vec<usize> {
  let mut sizes = Vec::new();
  program.each_block(&mut |b| sizes.push(b.len()));
  sizes
}

/// Takes out runs of statements, long ones first, from the end of each
/// block, since a declaration is needed as long as something uses it.
fn remove_stmts(program: &mut Program, fails: Fails) -> bool {
  let mut changed = false;
  // From the last block, so that `main` comes first and lets go of whole
  // functions.
  let mut n = block_sizes(program).len();
  while n > 0 {
    n -= 1;
    let mut run = block_sizes(program).get(n).copied().unwrap_or(0);
    while run > 0 {
      let mut end = block_sizes(program).get(n).copied().unwrap_or(0);
      while end > 0 {
        let start = end.saturating_sub(run);
        changed |= attempt(program, fails, |p| {
          in_block(p, n, |b| {
            b.drain(start..end);
            true
          })
        });
        end = start;
      }
      run /= 2;
    }
  }
  changed
}

/// Puts what is in a statement's block in place of the statement.
fn unwrap_stmts(program: &mut Program, fails: Fails) -> bool {
  let mut changed = false;
  let mut n = 0;
  while let Some(&len) = block_sizes(program).get(n) {
    for i in (0..len).rev() {
      for part in 0..4 {
        changed |= attempt(program, fails, |p| {
          in_block(p, n, |b| {
            let Some(s) = b.get_mut(i) else { return false };
            let mut blocks = s.blocks();
            if part >= blocks.len() {
              return false;
            }
            let body = std::mem::take(blocks.swap_remove(part));
            b.splice(i..=i, body);
            true
          })
        });
      }
    }
    n += 1;
  }
  changed
}

/// Puts a simpler expression in place of each: the simplest of its type, or
/// a part of it that has its type.
fn simplify_exprs(program: &mut Program, fails: Fails) -> bool {
  let mut changed = false;
  let mut n = 0;
  loop {
    let mut options = None;
    let shape = program.shape();
    in_expr(program, n, |e| {
      let mut simpler = Vec::new();
      let simplest = shape.simplest(&e.ty);
      let variable = matches!(e.kind, ExprKind::Place(_)) && weight(&simplest) == 1;
      if variable
        || weight(&simplest) < weight(e)
        || matches!(e.kind, ExprKind::Fn(..))
        || matches!(e.kind, ExprKind::Int(n) if !(0..=1).contains(&n))
        || matches!(e.kind, ExprKind::Float(n) if n != 0.0)
      {
        simpler.push(simplest);
      }
      if let ExprKind::Vec(items) = &e.kind {
        for i in 0..items.len() {
          let mut fewer = items.clone();
          fewer.remove(i);
          simpler.push(Expr::new(e.ty.clone(), ExprKind::Vec(fewer)));
        }
      }
      let ty = e.ty.clone();
      if let ExprKind::Map(entries) = &e.kind {
        for i in 0..entries.len() {
          let mut fewer = entries.clone();
          fewer.remove(i);
          simpler.push(Expr::new(e.ty.clone(), ExprKind::Map(fewer)));
        }
      }
      simpler.extend(
        e.children()
          .into_iter()
          .filter(|c| c.ty == ty)
          .map(|c| c.clone()),
      );
      options = Some(simpler);
    });
    let Some(options) = options else {
      return changed;
    };
    for simpler in options {
      let kept = attempt(program, fails, |p| {
        in_expr(p, n, |e| *e = simpler);
        true
      });
      if kept {
        changed = true;
        break;
      }
    }
    n += 1;
  }
}

/// Puts the first value of a variable in place of its only use.
fn inline_lets(program: &mut Program, fails: Fails) -> bool {
  let mut changed = false;
  for (n, len) in block_sizes(program).into_iter().enumerate() {
    for i in (0..len).rev() {
      changed |= attempt(program, fails, |p| {
        let mut taken = None;
        in_block(p, n, |b| {
          if let Some(StmtKind::Let { var, init, .. }) = b.get(i).map(|s| &s.kind) {
            taken = Some((*var, init.clone()));
            b.remove(i);
          }
          true
        });
        let Some((var, init)) = taken else {
          return false;
        };
        let mut uses = 0;
        p.each_expr(&mut |e| {
          if matches!(&e.kind, ExprKind::Place(p) if p.var == var && p.steps.is_empty()) {
            uses += 1;
            if uses == 1 {
              *e = init.clone();
            }
          }
        });
        uses == 1
      });
    }
  }
  changed
}

/// Gives each global the simplest first value.
fn simplify_globals(program: &mut Program, fails: Fails) -> bool {
  let mut changed = false;
  let shape = program.shape();
  for (var, first) in program.globals.clone() {
    let simplest = shape.simplest(&first.ty);
    if weight(&simplest) < weight(&first) {
      changed |= attempt(program, fails, |p| {
        p.globals.insert(var, simplest);
        true
      });
    }
  }
  changed
}

fn in_expr(program: &mut Program, n: usize, f: impl FnOnce(&mut Expr)) {
  let (mut i, mut f) = (0, Some(f));
  program.each_expr(&mut |e| {
    if i == n
      && let Some(f) = f.take()
    {
      f(e);
    }
    i += 1;
  });
}

fn weight(e: &Expr) -> usize {
  let mut e = e.clone();
  1 + e.children().into_iter().map(|c| weight(c)).sum::<usize>()
}
