//! Keeps a closure that never leaves its function in the frame.
//!
//! Sema makes a box on the heap for the captures of every closure that is
//! not written as the argument of a call, since it can be stored:
//! `let high = fn(k) { return m.vertices[k].z }`. When the function only
//! calls it, or lends it to calls, nothing can hold it after the variable is
//! gone, and it reaches its captures through an array of addresses in the
//! frame, as a closure lent to a call does.
//!
//! Runs after monomorphization and before the passes that look at what a
//! closure reaches. No program can tell the difference:
//!
//! - The closure keeps the values its variables had when it was made. A
//!   variable that something could change before the closure's last use is
//!   copied for it first; any other is used where it is. The copy takes a
//!   count only if the ownership pass finds that it must.
//! - It stays read-only: `Env::Frame` tells the other passes that a call to
//!   it changes nothing it reaches, as one to a `Lent` closure could.
//!
//! A closure can be used in another, `v.each(fn(x) { print(high(x)) })`,
//! when that one is itself in the frame and only calls it.

use std::collections::{HashMap, HashSet};

use crate::ir::*;
use crate::loops::Target;
use crate::own::{changes, find_closures, find_writers, silent};
use crate::types::{Ty, TypeTable};

pub fn keep_in_frame(program: &mut Program) {
  // Functions by how many places make a value of them. A closure's body is
  // compiled for the one place it is written in, which this relies on.
  let mut made = vec![0; program.funcs.len()];
  for f in &program.funcs {
    walk(&f.body, &mut |s| {
      if let StmtKind::Let(_, rv) | StmtKind::Eval(rv) = &s.kind
        && let Rvalue::Closure(id, ..) | Rvalue::CFn(id, _) = rv
      {
        made[*id] += 1;
      }
    });
  }
  // One that a boxed closure captures can go in the frame once that closure
  // has, so this goes round until nothing more does.
  let mut waiting: Vec<(FuncId, LocalId, FuncId)> = Vec::new();
  for (id, f) in program.funcs.iter().enumerate() {
    walk(&f.body, &mut |s| {
      if let StmtKind::Let(local, Rvalue::Closure(body, _, captures, Env::Boxed)) = &s.kind
        && !captures.is_empty()
        && !program.funcs[*body].spawned
        && made[*body] == 1
      {
        waiting.push((id, *local, *body));
      }
    });
  }
  loop {
    let before = waiting.len();
    waiting.retain(|&(id, local, body)| {
      let mut names = Vec::new();
      if !only_called(&program.funcs, id, local, &mut names) {
        return true;
      }
      // It owns nothing now, so no name for it is counted.
      for &(id, name) in &names {
        let l = &mut program.funcs[id].locals[name];
        if let Ty::Fn(f) = &l.ty {
          let mut lent = (**f).clone();
          lent.escaping = false;
          l.ty = Ty::Fn(lent.into());
        }
      }
      program.funcs[body].boxed = false;
      let here = (names.iter().filter(|(at, _)| *at == id))
        .map(|&(_, name)| name)
        .collect();
      let f = &mut program.funcs[id];
      one_name(f, local, here);
      let Func { body, locals, .. } = f;
      place(body, locals, local, &program.types);
      false
    });
    if waiting.len() == before {
      break;
    }
  }
}

/// Whether the function does nothing with the function value but call it and
/// lend it to calls. Adds every local that is a name for it to `names`, in
/// this function and in the closures that capture it.
fn only_called(
  funcs: &[Func],
  id: FuncId,
  value: LocalId,
  names: &mut Vec<(FuncId, LocalId)>,
) -> bool {
  let mut here = HashSet::from([value]);
  let mut inside = Vec::new();
  let mut ok = true;
  walk(&funcs[id].body, &mut |s| {
    let mut mentions = 0;
    s.kind
      .each_local(&mut |l| mentions += here.contains(&l) as usize);
    if mentions == 0 {
      return;
    }
    let is_it = |arg: &Arg| matches!(arg, Arg::Value(Operand::Local(l)) if here.contains(l));
    let allowed = match &s.kind {
      StmtKind::Let(name, rv) if renames(rv).is_some() => {
        here.insert(*name);
        1
      }
      StmtKind::Let(_, rv) | StmtKind::Eval(rv) => match rv {
        // An argument here would be for a parameter that can store it.
        Rvalue::CallValue(place, _) => {
          (place.proj.is_empty() && here.contains(&place.local)) as usize
        }
        Rvalue::Call(callee, _, args) => (args.iter().zip(&funcs[*callee].locals))
          .filter(|(arg, param)| is_it(arg) && matches!(&param.ty, Ty::Fn(f) if !f.escaping))
          .count(),
        Rvalue::Closure(body, _, captures, Env::Lent | Env::Frame) => {
          let slots = funcs[*body].captures.iter().flatten();
          let mut n = 0;
          for (_, inner) in captures.iter().zip(slots).filter(|(c, _)| here.contains(c)) {
            inside.push((*body, *inner));
            n += 1;
          }
          n
        }
        _ => 0,
      },
      _ => 0,
    };
    ok &= mentions == allowed;
  });
  names.extend(here.into_iter().map(|name| (id, name)));
  ok && (inside.into_iter()).all(|(body, inner)| only_called(funcs, body, inner, names))
}

/// The local whose whole value this is, if it is a copy of one.
fn renames(rv: &Rvalue) -> Option<LocalId> {
  match rv {
    Rvalue::Use(Operand::Local(id)) => Some(*id),
    Rvalue::Read(place) if place.proj.is_empty() => Some(place.local),
    _ => None,
  }
}

/// Makes `value` the only name for the closure in its function, so that a
/// use of it is seen to be one of what it reaches. It takes the name of the
/// variable it was given to, for a debugger.
fn one_name(f: &mut Func, value: LocalId, names: HashSet<LocalId>) {
  let mut name = None;
  let fix = |l: &mut LocalId| {
    if names.contains(l) {
      *l = value;
    }
  };
  fn block(
    stmts: &mut Vec<Stmt>,
    dropped: &mut impl FnMut(&StmtKind) -> bool,
    fix: &impl Fn(&mut LocalId),
  ) {
    stmts.retain_mut(|s| {
      if dropped(&s.kind) {
        return false;
      }
      if let StmtKind::Let(_, rv) | StmtKind::Eval(rv) = &mut s.kind {
        match rv {
          Rvalue::CallValue(place, _) => fix(&mut place.local),
          Rvalue::Call(_, _, args) => {
            for arg in args {
              if let Arg::Value(Operand::Local(l)) = arg {
                fix(l);
              }
            }
          }
          Rvalue::Closure(_, _, captures, _) => captures.iter_mut().for_each(fix),
          _ => {}
        }
      }
      for body in s.kind.blocks_mut() {
        block(body, dropped, fix);
      }
      true
    });
  }
  let locals = &f.locals;
  block(
    &mut f.body,
    &mut |kind| match kind {
      StmtKind::Let(id, _) if *id != value && names.contains(id) => {
        name = name.take().or_else(|| locals[*id].name.clone());
        true
      }
      _ => false,
    },
    &fix,
  );
  if f.locals[value].name.is_none() {
    f.locals[value].name = name;
  }
}

/// Turns the boxed closure that `value` is given into one in the frame, with
/// a copy of each capture that could change while it is used.
fn place(body: &mut Vec<Stmt>, locals: &mut Vec<Local>, value: LocalId, types: &TypeTable) {
  let mut reach = HashMap::new();
  find_closures(body, &mut reach);
  let mut writers = HashMap::new();
  find_writers(body, &mut writers);
  place_in(body, locals, value, types, &reach, &writers);
}

fn place_in(
  stmts: &mut Vec<Stmt>,
  locals: &mut Vec<Local>,
  value: LocalId,
  types: &TypeTable,
  reach: &HashMap<LocalId, Vec<LocalId>>,
  writers: &HashMap<LocalId, Vec<LocalId>>,
) -> bool {
  let at = (stmts.iter()).position(|s| matches!(s.kind, StmtKind::Let(id, _) if id == value));
  let Some(at) = at else {
    return (stmts.iter_mut())
      .flat_map(|s| s.kind.blocks_mut())
      .any(|body| place_in(body, locals, value, types, reach, writers));
  };
  let uses = |s: &Stmt| {
    let mut found = false;
    walk(std::slice::from_ref(s), &mut |s| {
      s.kind.each_local(&mut |l| {
        found |= l == value || reach.get(&l).is_some_and(|r| r.contains(&value));
      })
    });
    found
  };
  let last = stmts.iter().rposition(uses).map_or(at, |i| i.max(at));
  let line = stmts[at].line;
  let StmtKind::Let(_, Rvalue::Closure(_, _, captures, env)) = &stmts[at].kind else {
    unreachable!("the local is given a closure")
  };
  debug_assert!(matches!(env, Env::Boxed));
  let mut captures = captures.clone();
  let mut copies = Vec::new();
  for capture in &mut captures {
    if !changes(&stmts[at + 1..=last], &[Target::whole(*capture)], writers) {
      continue;
    }
    let copy = locals.len();
    locals.push(Local {
      name: None,
      ..locals[*capture].clone()
    });
    let whole = Place {
      local: *capture,
      proj: Vec::new(),
    };
    copies.push(Stmt {
      kind: StmtKind::Let(copy, Rvalue::Read(whole)),
      line,
    });
    *capture = copy;
  }
  // A temporary goes at its last use, and a variable at the end of its
  // block, as the closure's own copy would.
  for &capture in &captures {
    let l = &mut locals[capture];
    if l.name.is_none() && !silent(types, &l.ty) {
      l.name = Some("captured".to_string());
    }
  }
  if let StmtKind::Let(_, Rvalue::Closure(_, _, held, env)) = &mut stmts[at].kind {
    *held = captures;
    *env = Env::Frame;
  }
  stmts.splice(at..at, copies);
  true
}
