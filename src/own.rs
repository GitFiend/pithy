//! Ownership: adds the retains and drops that keep reference counts right.
//!
//! Runs after monomorphization, when it is known which types hold a heap
//! handle. Only locals of those types are affected.
//!
//! - A local declared by `Let` owns its value. Parameters are borrowed from
//!   the caller and are never dropped here.
//! - Storing a local somewhere (a variable, an aggregate, a place, a `Vec`,
//!   a `Map`, an `Rc`, a `Shared`, the return value) takes ownership of it. If that is the local's final
//!   use, in the block that declares it, the value is moved. Otherwise the
//!   local is retained first, so there are two owners.
//! - Passing a local as a call argument lends it and changes nothing. The
//!   same goes for the `String` appended to another, whose bytes are copied,
//!   and for a key that is looked up in a `Map`.
//! - A temporary that copies a value out of a place only to lend it to one
//!   call shares the place's count instead of taking one: nothing can
//!   change the place before the call returns. See `lent_temps`.
//! - A temporary is dropped after the last statement that uses it, and a
//!   variable when its block ends. Leaving early drops whatever is still owned.
//! - A view of part of a buffer, `v[a..b]` lent to a call, is borrowed as
//!   a parameter is: it is never dropped, and storing it copies it. It
//!   counts as a use of the local it views, as a pointer does. The copy
//!   replaces the view's handle, so a later use of the same local would
//!   read the copy that the store owns. Sema stores a view only as its
//!   last use, which a debug build checks.
//! - A pointer into a place counts as a use of the local the place starts
//!   from. That local can be a temporary holding a `Shared`, which is then
//!   kept, and its box stays locked, until the pointer's last use.

use std::collections::{HashMap, HashSet};
use std::mem::take;

use crate::ir::*;

pub fn insert(program: &mut Program) {
  let types = &program.types;
  for f in &mut program.funcs {
    let mut closures = HashMap::new();
    find_closures(&f.body, &mut closures);
    let mut cx = Cx {
      closures,
      managed: f
        .locals
        .iter()
        .map(|l| !l.by_ref && types.managed(&l.ty))
        .collect(),
      is_var: f.locals.iter().map(|l| l.name.is_some()).collect(),
      views: HashSet::new(),
      frames: Vec::new(),
    };
    f.body = cx.block(take(&mut f.body), false);
  }
}

/// One block being rewritten.
struct Frame {
  /// Locals declared in the block that still own a value, oldest first.
  owned: Vec<LocalId>,
  /// The block is a loop body, where `break` and `continue` stop unwinding.
  is_loop: bool,
  /// Locals declared in the block without a value, which the next
  /// statement gives one. They are owned once it is done; until then an
  /// early exit has nothing of theirs to drop.
  pending: Vec<LocalId>,
}

struct Cx {
  /// The locals each closure value reaches through its captures, and the
  /// local each pointer points into. A statement that uses the closure or
  /// the pointer may read or change them.
  closures: HashMap<LocalId, Vec<LocalId>>,
  /// Whether each local holds a heap handle directly (not through a pointer).
  managed: Vec<bool>,
  /// Whether each local is a source variable rather than a temporary.
  is_var: Vec<bool>,
  /// The views declared so far, to check that storing one is its last use.
  views: HashSet<LocalId>,
  frames: Vec<Frame>,
}

impl Cx {
  fn block(&mut self, stmts: Vec<Stmt>, is_loop: bool) -> Vec<Stmt> {
    // How often each statement mentions each local, and the last
    // statement of this block to mention it.
    let counts: Vec<HashMap<LocalId, usize>> = stmts
      .iter()
      .map(|s| {
        let mut c = HashMap::new();
        count_stmt(s, &mut c);
        // A statement that mentions a closure or a pointer also uses
        // what it reaches, and never as a final use to move from.
        let captured: Vec<LocalId> = c
          .keys()
          .filter_map(|id| self.closures.get(id))
          .flatten()
          .copied()
          .collect();
        for id in captured {
          *c.entry(id).or_insert(0) += 2;
        }
        c
      })
      .collect();
    let mut last: HashMap<LocalId, usize> = HashMap::new();
    for (i, c) in counts.iter().enumerate() {
      for id in c.keys() {
        last.insert(*id, i);
      }
    }

    let lent = self.lent_temps(&stmts, &counts, &last);

    self.frames.push(Frame {
      owned: Vec::new(),
      is_loop,
      pending: Vec::new(),
    });
    let mut out = Vec::with_capacity(stmts.len());
    let mut line = 0;
    let mut ends_in_exit = false;
    for (i, mut stmt) in stmts.into_iter().enumerate() {
      line = stmt.line;
      let emit = |out: &mut Vec<Stmt>, kind: StmtKind| out.push(Stmt { kind, line });

      // Values the statement takes ownership of: moved on their final
      // use, copied otherwise.
      for id in consumed(&stmt.kind) {
        if !self.managed[id] {
          continue;
        }
        let final_use = last.get(&id) == Some(&i) && counts[i].get(&id) == Some(&1);
        debug_assert!(
          final_use || !self.views.contains(&id),
          "view {id} is stored before its last use, which would read the copy"
        );
        let frame = self.frames.last_mut().unwrap();
        match frame.owned.iter().position(|o| *o == id) {
          Some(pos) if final_use => {
            frame.owned.remove(pos);
          }
          _ => emit(&mut out, StmtKind::Retain(id)),
        }
      }

      match &mut stmt.kind {
        StmtKind::If(_, then, els) => {
          *then = self.block(take(then), false);
          *els = self.block(take(els), false);
        }
        StmtKind::Loop(body) | StmtKind::ForRange { body, .. } => {
          *body = self.block(take(body), true)
        }
        StmtKind::Block(body) => *body = self.block(take(body), false),
        StmtKind::Switch { arms, default, .. } => {
          for (_, body) in arms {
            *body = self.block(take(body), false);
          }
          if let Some(body) = default {
            *body = self.block(take(body), false);
          }
        }
        _ => {}
      }

      // Leaving early drops everything still owned in the scopes being left.
      match &stmt.kind {
        StmtKind::Return(value) => {
          let returned = match value {
            Some(Operand::Local(id)) if self.managed[*id] => Some(*id),
            _ => None,
          };
          // Returning a local this function owns hands it to the caller.
          let moved = returned.filter(|id| self.frames.iter().any(|f| f.owned.contains(id)));
          if let Some(id) = returned
            && moved.is_none()
          {
            emit(&mut out, StmtKind::Retain(id));
          }
          for frame in self.frames.iter().rev() {
            for id in frame.owned.iter().rev().filter(|id| Some(**id) != moved) {
              emit(&mut out, StmtKind::Drop(*id));
            }
          }
        }
        StmtKind::Break | StmtKind::Continue => {
          for frame in self.frames.iter().rev() {
            for id in frame.owned.iter().rev() {
              emit(&mut out, StmtKind::Drop(*id));
            }
            if frame.is_loop {
              break;
            }
          }
        }
        _ => {}
      }
      ends_in_exit = leaves(&stmt);

      let declared = match &stmt.kind {
        StmtKind::Let(id, _) if lent.contains(id) => None,
        // A view is borrowed, and owns nothing.
        StmtKind::Let(id, Rvalue::Part { view: true, .. }) => {
          self.views.insert(*id);
          None
        }
        StmtKind::Let(id, rv) if self.managed[*id] => {
          Some((*id, matches!(rv, Rvalue::Read(_) | Rvalue::Global(_))))
        }
        _ => None,
      };
      let frame = self.frames.last_mut().unwrap();
      if let StmtKind::Declare(id) = stmt.kind
        && self.managed[id]
      {
        frame.pending.push(id);
      }
      let given: Vec<LocalId> = frame
        .pending
        .iter()
        .copied()
        .filter(|id| gives(std::slice::from_ref(&stmt), *id))
        .collect();
      frame.pending.retain(|id| !given.contains(id));
      frame.owned.extend(given);
      out.push(stmt);
      if let Some((id, is_copy)) = declared {
        // Reading a place copies the value out of it, and a handle
        // to a global is one more owner of its box.
        if is_copy {
          emit(&mut out, StmtKind::Retain(id));
        }
        frame.owned.push(id);
      }

      // Nothing runs after an exit, which has already dropped everything.
      if ends_in_exit {
        continue;
      }
      let is_var = &self.is_var;
      frame.owned.retain(|id| {
        let dead = !is_var[*id] && last.get(id).is_none_or(|l| *l <= i);
        if dead {
          emit(&mut out, StmtKind::Drop(*id));
        }
        !dead
      });
    }

    let frame = self.frames.pop().unwrap();
    if !ends_in_exit {
      for id in frame.owned.iter().rev() {
        out.push(Stmt {
          kind: StmtKind::Drop(*id),
          line,
        });
      }
    }
    out
  }
}

impl Cx {
  /// The temporaries of the block that copy a value out of a place only to
  /// lend it to one call, which need no count of their own because the
  /// place keeps the value alive until the call returns. That holds when:
  ///
  /// - the place is a field, element, payload or entry of a local, and not
  ///   in a box, where a `Shared` could be changed through another handle,
  ///   nor reached through a pointer, nor a fallback for a missing key;
  /// - the temporary's one use is as an argument of a call, later in the
  ///   same block;
  /// - the call does not mention the local the place starts from, which a
  ///   `mut` argument or a closure that uses it would; a function can
  ///   reach a local in no other way;
  /// - the statements in between only read other values out of that local;
  /// - that local still holds its value when the call runs.
  fn lent_temps(
    &self,
    stmts: &[Stmt],
    counts: &[HashMap<LocalId, usize>],
    last: &HashMap<LocalId, usize>,
  ) -> HashSet<LocalId> {
    let mut lent = HashSet::new();
    for (i, stmt) in stmts.iter().enumerate() {
      let StmtKind::Let(id, Rvalue::Read(place)) = &stmt.kind else {
        continue;
      };
      let root = place.local;
      let plain = place
        .proj
        .iter()
        .all(|p| !matches!(p, Proj::Deref | Proj::KeyOr(..)));
      if !self.managed[*id]
        || self.is_var[*id]
        || root == *id
        || !plain
        || self.closures.contains_key(&root)
      {
        continue;
      }
      let Some(&j) = last.get(id) else { continue };
      if j <= i || counts[j].get(id) != Some(&1) || counts[j].contains_key(&root) {
        continue;
      }
      let args = match &stmts[j].kind {
        StmtKind::Let(_, Rvalue::Call(_, _, args) | Rvalue::CallValue(_, args))
        | StmtKind::Eval(Rvalue::Call(_, _, args) | Rvalue::CallValue(_, args)) => args,
        _ => continue,
      };
      if !args
        .iter()
        .any(|a| matches!(a, Arg::Value(Operand::Local(l)) if l == id))
      {
        continue;
      }
      // A temporary of this block is dropped after its last use, which
      // must not come before the call.
      let declared_here = stmts[..i]
        .iter()
        .any(|s| matches!(s.kind, StmtKind::Let(l, _) | StmtKind::Declare(l) if l == root));
      if declared_here && !self.is_var[root] && last.get(&root).is_none_or(|&l| l <= j) {
        continue;
      }
      let quiet = (i + 1..j).all(|k| {
        !counts[k].contains_key(id)
          && (!counts[k].contains_key(&root)
            || matches!(stmts[k].kind, StmtKind::Let(_, Rvalue::Read(_))))
      });
      if quiet {
        lent.insert(*id);
      }
    }
    lent
  }
}

/// Records the captures of every closure value made in the statements, and
/// the local behind every pointer.
fn find_closures(stmts: &[Stmt], out: &mut HashMap<LocalId, Vec<LocalId>>) {
  for stmt in stmts {
    match &stmt.kind {
      // One that owns copies of its captures reaches nothing.
      StmtKind::Let(id, Rvalue::Closure(_, _, captures, false)) => {
        let mut reached = captures.clone();
        for capture in captures {
          reached.extend(out.get(capture).into_iter().flatten());
        }
        out.insert(*id, reached);
      }
      // A pointer into a place uses the local the place starts from,
      // which must own its value for as long as the pointer is used.
      StmtKind::Borrow(id, place) => {
        let mut reached = vec![place.local];
        reached.extend(out.get(&place.local).into_iter().flatten());
        out.insert(*id, reached);
      }
      // So does a pointer lent to C, and a value made with one, until
      // the call that it is an argument of returns.
      StmtKind::Let(id, Rvalue::Lend(Operand::Local(lent), _)) => {
        let mut reached = vec![*lent];
        reached.extend(out.get(lent).into_iter().flatten());
        out.insert(*id, reached);
      }
      // A view of part of a buffer, until its last use.
      StmtKind::Let(
        id,
        Rvalue::Part {
          src, view: true, ..
        },
      ) => {
        let mut reached = vec![src.local];
        reached.extend(out.get(&src.local).into_iter().flatten());
        out.insert(*id, reached);
      }
      StmtKind::Let(id, Rvalue::Struct(ops) | Rvalue::Array(ops) | Rvalue::VecNew(ops)) => {
        let reached: Vec<LocalId> = (ops.iter())
          .filter_map(|op| match op {
            Operand::Local(l) => out.get(l),
            _ => None,
          })
          .flatten()
          .copied()
          .collect();
        if !reached.is_empty() {
          out.insert(*id, reached);
        }
      }
      StmtKind::If(_, then, els) => {
        find_closures(then, out);
        find_closures(els, out);
      }
      StmtKind::Loop(body) | StmtKind::ForRange { body, .. } | StmtKind::Block(body) => {
        find_closures(body, out)
      }
      StmtKind::Switch { arms, default, .. } => {
        for (_, body) in arms {
          find_closures(body, out);
        }
        if let Some(body) = default {
          find_closures(body, out);
        }
      }
      _ => {}
    }
  }
}

/// Whether the statements give the local declared with `Declare` its value.
fn gives(stmts: &[Stmt], id: LocalId) -> bool {
  stmts.iter().any(|s| match &s.kind {
    StmtKind::Init(target, _) => *target == id,
    StmtKind::If(_, then, els) => gives(then, id) || gives(els, id),
    StmtKind::Block(body) => gives(body, id),
    StmtKind::Switch { arms, default, .. } => {
      arms.iter().any(|(_, body)| gives(body, id))
        || default.as_ref().is_some_and(|body| gives(body, id))
    }
    _ => false,
  })
}

/// Whether control never reaches the statement after this one. Every path
/// through it has then dropped what was owned.
fn leaves(stmt: &Stmt) -> bool {
  let block = |stmts: &Vec<Stmt>| stmts.last().is_some_and(leaves);
  match &stmt.kind {
    StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue | StmtKind::Unreachable => true,
    StmtKind::If(_, then, els) => block(then) && block(els),
    StmtKind::Block(body) => block(body),
    // Without a default the arms cover every variant.
    StmtKind::Switch { arms, default, .. } => {
      (default.is_some() || !arms.is_empty())
        && arms.iter().all(|(_, body)| block(body))
        && default.as_ref().is_none_or(block)
    }
    _ => false,
  }
}

/// The locals whose value the statement stores somewhere. `Return` is
/// handled separately, because it may move a local of any enclosing block.
fn consumed(kind: &StmtKind) -> Vec<LocalId> {
  // A closure that can be stored takes a copy of each capture.
  if let StmtKind::Let(_, Rvalue::Closure(_, _, captures, true)) = kind {
    return captures.clone();
  }
  let ops: Vec<&Operand> = match kind {
    StmtKind::Let(_, Rvalue::Use(op) | Rvalue::RcNew(op) | Rvalue::SharedNew(op))
    | StmtKind::Assign(_, op)
    | StmtKind::GlobalInit(_, op)
    | StmtKind::Init(_, op)
    | StmtKind::Push(_, op) => {
      vec![op]
    }
    StmtKind::MapSet(_, key, value) => vec![key, value],
    StmtKind::Let(_, Rvalue::MapNew(entries)) => entries.iter().flat_map(|(k, v)| [k, v]).collect(),
    StmtKind::Let(
      _,
      Rvalue::Struct(ops) | Rvalue::Variant(_, ops) | Rvalue::Array(ops) | Rvalue::VecNew(ops),
    ) => ops.iter().collect(),
    _ => Vec::new(),
  };
  ops
    .into_iter()
    .filter_map(|op| match op {
      Operand::Local(id) => Some(*id),
      _ => None,
    })
    .collect()
}

type Counts = HashMap<LocalId, usize>;

fn count_operand(op: &Operand, c: &mut Counts) {
  if let Operand::Local(id) = op {
    *c.entry(*id).or_insert(0) += 1;
  }
}

fn count_place(place: &Place, c: &mut Counts) {
  *c.entry(place.local).or_insert(0) += 1;
  for op in place.proj.iter().flat_map(Proj::operands) {
    count_operand(op, c);
  }
}

fn count_rvalue(rv: &Rvalue, c: &mut Counts) {
  match rv {
    Rvalue::Use(op)
    | Rvalue::Neg(op, _)
    | Rvalue::Not(op)
    | Rvalue::Repeat(op, _)
    | Rvalue::RcNew(op)
    | Rvalue::SharedNew(op)
    | Rvalue::WeakNew(op)
    | Rvalue::Upgrade(op)
    | Rvalue::ToCStr(op)
    | Rvalue::PtrIsNull(op)
    | Rvalue::FromCStr(op)
    | Rvalue::ToStr(op, _)
    | Rvalue::ParseInt(op)
    | Rvalue::ParseFloat(op) => count_operand(op, c),
    Rvalue::PtrOffset(a, b) | Rvalue::PtrToVec(a, b) | Rvalue::VecRepeat(a, b) => {
      count_operand(a, c);
      count_operand(b, c);
    }
    Rvalue::Cast { value, .. }
    | Rvalue::Hash(value, _)
    | Rvalue::Lend(value, _)
    | Rvalue::Union(_, value) => count_operand(value, c),
    Rvalue::Read(place)
    | Rvalue::Tag(place)
    | Rvalue::Len(place)
    | Rvalue::Pop(place)
    | Rvalue::MapSlots(place) => count_place(place, c),
    Rvalue::MapGet(place, op)
    | Rvalue::MapHas(place, op)
    | Rvalue::MapRemove(place, op)
    | Rvalue::MapLive(place, op) => {
      count_place(place, c);
      count_operand(op, c);
    }
    Rvalue::Part {
      src, start, end, ..
    } => {
      count_place(src, c);
      for op in [start, end].into_iter().flatten() {
        count_operand(op, c);
      }
    }
    Rvalue::MapNew(entries) => {
      for (key, value) in entries {
        count_operand(key, c);
        count_operand(value, c);
      }
    }
    Rvalue::Bin(_, a, b, _) | Rvalue::HashMix(a, b) => {
      count_operand(a, c);
      count_operand(b, c);
    }
    Rvalue::Str(_)
    | Rvalue::CLit(_)
    | Rvalue::CFn(..)
    | Rvalue::PtrNull
    | Rvalue::Global(_)
    | Rvalue::VecConst(_)
    | Rvalue::Static(_) => {}
    Rvalue::Closure(_, _, captures, _) => {
      for id in captures {
        *c.entry(*id).or_insert(0) += 1;
      }
    }
    Rvalue::CallValue(_, args) | Rvalue::Call(_, _, args) | Rvalue::Required { args, .. } => {
      if let Rvalue::CallValue(place, _) = rv {
        count_place(place, c);
      }
      for arg in args {
        match arg {
          Arg::Value(op) => count_operand(op, c),
          Arg::Mut(place) => count_place(place, c),
        }
      }
    }
    Rvalue::Struct(ops) | Rvalue::Variant(_, ops) | Rvalue::Array(ops) | Rvalue::VecNew(ops) => {
      for op in ops {
        count_operand(op, c);
      }
    }
  }
}

/// Counts every mention of a local in a statement, including nested blocks.
fn count_stmt(stmt: &Stmt, c: &mut Counts) {
  let count_block = |stmts: &[Stmt], c: &mut Counts| {
    for s in stmts {
      count_stmt(s, c);
    }
  };
  match &stmt.kind {
    StmtKind::Let(_, rv) | StmtKind::Eval(rv) => count_rvalue(rv, c),
    StmtKind::Assign(place, op)
    | StmtKind::Push(place, op)
    | StmtKind::Reserve(place, op)
    | StmtKind::Truncate(place, op)
    | StmtKind::Append(place, op) => {
      count_place(place, c);
      count_operand(op, c);
    }
    StmtKind::MapSet(place, key, value) => {
      count_place(place, c);
      count_operand(key, c);
      count_operand(value, c);
    }
    StmtKind::VecCopy(place, at, from, start, end) => {
      count_place(place, c);
      for op in [at, from, start, end] {
        count_operand(op, c);
      }
    }
    StmtKind::If(cond, then, els) => {
      count_operand(cond, c);
      count_block(then, c);
      count_block(els, c);
    }
    StmtKind::Loop(body) | StmtKind::Block(body) => count_block(body, c),
    StmtKind::ForRange {
      start, end, body, ..
    } => {
      count_operand(start, c);
      count_operand(end, c);
      count_block(body, c);
    }
    StmtKind::Switch { tag, arms, default } => {
      count_operand(tag, c);
      for (_, body) in arms {
        count_block(body, c);
      }
      if let Some(body) = default {
        count_block(body, c);
      }
    }
    StmtKind::AssertFail {
      shown: Some((l, r, _)),
      ..
    } => {
      count_operand(l, c);
      count_operand(r, c);
    }
    StmtKind::AssertFail { shown: None, .. } | StmtKind::Trap { error: None, .. } => {}
    StmtKind::Return(Some(op))
    | StmtKind::Print(op, _)
    | StmtKind::CheckUtf8(op)
    | StmtKind::Trap {
      error: Some(op), ..
    }
    | StmtKind::GlobalInit(_, op) => count_operand(op, c),
    StmtKind::Borrow(_, place) => count_place(place, c),
    StmtKind::Retain(id) | StmtKind::Drop(id) | StmtKind::Lock(id) | StmtKind::Declare(id) => {
      *c.entry(*id).or_insert(0) += 1
    }
    StmtKind::Init(id, op) => {
      *c.entry(*id).or_insert(0) += 1;
      count_operand(op, c);
    }
    StmtKind::Return(None)
    | StmtKind::Break
    | StmtKind::Continue
    | StmtKind::StackCheck
    | StmtKind::Unreachable => {}
  }
}
