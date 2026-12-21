//! Checks that nothing a thread runs uses a mutable global.
//!
//! A thread can be running while the thread that started it changes a
//! global, so it may use none. Each closure given to `thread.spawn`,
//! or to a parallel loop, is
//! followed through everything it could run: the functions it calls and
//! makes into values, those C can call back, the `hash` and `eq` of the
//! keys of its maps, and the `drop` of every box it could let go of. No
//! function value reaches a thread from outside, since one cannot be sent,
//! so this finds every use in Pithy code. What a C function does is not
//! seen.
//!
//! Runs after monomorphization, when each call names the function it runs.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::diag::Diag;
use crate::ir::*;
use crate::types::Ty;

/// The functions a function can run, and a global it uses.
struct Reach {
  calls: Vec<FuncId>,
  global: Option<GlobalId>,
}

pub fn check(p: &Program) -> Result<(), Diag> {
  for (id, f) in p.funcs.iter().enumerate() {
    if (f.spawned || f.parallel)
      && !p.globals.is_empty()
      && let Some((path, global)) = find_global(p, id)
    {
      let global = &p.globals[global].name;
      // Closures and the functions between have no better name than the
      // one they were declared with.
      let through: Vec<String> = (path.iter().filter(|&&id| p.funcs[id].captures.is_none()))
        .map(|&id| format!("`{}`", p.funcs[id].name))
        .collect();
      let through = match through.is_empty() {
        true => String::new(),
        false => format!(", through {}", through.join(" and then ")),
      };
      let (what, before) = match f.spawned {
        true => ("this thread", "`spawn`"),
        false => ("this parallel loop", "the loop"),
      };
      let msg = format!(
        "{what} uses the global `{global}`{through}, which other code could change while it runs; read what it needs before {before}, and use that in the closure"
      );
      return Err(Diag::new(f.span, msg));
    }
  }
  Ok(())
}

/// The first global that `start` reaches, nearest first, and the functions
/// on the way to it, without `start`.
fn find_global(p: &Program, start: FuncId) -> Option<(Vec<FuncId>, GlobalId)> {
  let mut from: HashMap<FuncId, FuncId> = HashMap::new();
  let mut work = VecDeque::from([start]);
  while let Some(id) = work.pop_front() {
    let reach = reach(p, id);
    if let Some(global) = reach.global {
      let mut path = Vec::new();
      let mut at = id;
      while at != start {
        path.push(at);
        at = from[&at];
      }
      path.reverse();
      return Some((path, global));
    }
    for next in reach.calls {
      if next != start && !from.contains_key(&next) {
        from.insert(next, id);
        work.push_back(next);
      }
    }
  }
  None
}

fn reach(p: &Program, id: FuncId) -> Reach {
  let f = &p.funcs[id];
  let mut calls = Vec::new();
  let mut global = None;
  walk(&f.body, &mut |stmt| {
    let (StmtKind::Let(_, rv) | StmtKind::Eval(rv)) = &stmt.kind else {
      return;
    };
    match rv {
      Rvalue::Call(fid, ..) | Rvalue::Closure(fid, ..) | Rvalue::CFn(fid, _) => calls.push(*fid),
      Rvalue::Global(g) => global = global.or(Some(*g)),
      _ => {}
    }
  });
  let mut seen = HashSet::new();
  for l in &f.locals {
    held(p, &l.ty, &mut seen, &mut calls);
  }
  Reach { calls, global }
}

/// Adds the functions the compiler calls for a value of the type and all it
/// holds: a map looks its keys up, and a box runs a `drop`.
fn held(p: &Program, ty: &Ty, seen: &mut HashSet<Ty>, calls: &mut Vec<FuncId>) {
  if !seen.insert(ty.clone()) {
    return;
  }
  match ty {
    Ty::Vec(t) | Ty::Rc(t) | Ty::Array(t, _) => held(p, t, seen, calls),
    Ty::Shared(t) | Ty::Weak(t) => {
      calls.extend(p.drops.get(&**t));
      held(p, t, seen, calls);
    }
    Ty::Map(key, value) => {
      if let Some(fns) = p.key_fns.get(&**key) {
        calls.extend([fns.hash, fns.eq]);
      }
      held(p, key, seen, calls);
      held(p, value, seen, calls);
    }
    Ty::Struct(..) | Ty::Enum(..) => {
      for member in p.types.members(ty) {
        held(p, &member, seen, calls);
      }
    }
    _ => {}
  }
}
