//! Ownership: adds the retains and drops that keep reference counts right.
//!
//! Runs after monomorphization, when it is known which types hold a heap
//! handle. Only locals of those types are affected.
//!
//! - A local declared by `Let` owns its value. Parameters are borrowed from
//!   the caller and are never dropped here, apart from those the function
//!   owns.
//! - Storing a local somewhere (a variable, an aggregate, a place, a `Vec`,
//!   a `Map`, an `Rc`, a `Shared`, the return value) takes ownership of it. If that is the local's final
//!   use, in the block that declares it, the value is moved. Otherwise the
//!   local is retained first, so there are two owners.
//! - Passing a local as a call argument lends it and changes nothing, unless
//!   the function owns the parameter: then the call stores it, and it is
//!   moved or retained as for any other store. A function owns a parameter
//!   that it would itself store as its last use of it, so that a value can
//!   go through a call to where it is kept with one owner. See `owned`.
//! - Lending changes nothing for the `String` appended to another, whose bytes are copied,
//!   and for a key that is looked up in a `Map`.
//! - A chain of `+` reads its pieces, and takes the first when this is its
//!   last use, to append to it in place.
//! - A local that copies a value out of a place shares the place's count
//!   instead of taking one when nothing can change the place, or the local,
//!   while the local is used: `let x = v[i]`, a `for` element or a `match`
//!   binding that is only read. It is borrowed as a parameter is. See
//!   `borrowed`.
//! - A temporary is dropped after the last statement that uses it, and a
//!   variable when its block ends. Leaving early drops whatever is still owned.
//! - A temporary whose last use is in the branches of an `if` or a `match`
//!   is handed to them when one takes a value out of it, so that the branch
//!   that does can drop it first. In `if let Option.Some(x) = v.pop()`, `x`
//!   is then the only owner of the value. See `handed`.
//! - A view of part of a buffer, `v[a..b]` lent to a call, and a string
//!   literal, a view of static bytes, are borrowed as a parameter is: it is never dropped, and storing it copies it. It
//!   counts as a use of the local it views, as a pointer does. The copy
//!   replaces the view's handle, so a later use of the same local would
//!   read the copy that the store owns. Sema stores a view only as its
//!   last use, which a debug build checks.
//! - A parameter can be lent such a view by its caller, which this function
//!   cannot see. A `Vec` or `String` parameter stored where it is then used
//!   again, by a later statement or by the next pass of a loop, is retained
//!   once on entry and owned from then on, so that every store shares a
//!   buffer the function owns. One stored only as its last use is left
//!   borrowed: the copy replacing its handle is never read. See
//!   `stored_then_used`.
//! - A pointer into a place counts as a use of the local the place starts
//!   from. That local can be a temporary holding a `Shared`, which is then
//!   kept, and its box stays locked, until the pointer's last use.
//! - A value of a type with a `drop` that was read out of its box counts as
//!   a use of the handle it was read through, so the `drop` cannot run while
//!   the value is used. When a variable holds the value, the handle is kept
//!   until the variable's block ends. See `find_boxed`.

use std::collections::{HashMap, HashSet};
use std::mem::take;

use crate::ir::*;
use crate::loops::{Relation, Target};
use crate::types::{Ty, TypeTable};
use crate::views;

pub fn insert(program: &mut Program) {
  let owns = &owned(program);
  views::borrow(program, owns);
  let types = &program.types;
  for (fid, f) in program.funcs.iter_mut().enumerate() {
    let types_of = f.locals.iter().map(|l| l.ty.clone()).collect();
    let mut closures = HashMap::new();
    find_closures(&f.body, &mut closures);
    let boxed = find_boxed(&f.body, &f.locals, &program.drops, owns);
    let mut kept = vec![false; f.locals.len()];
    for (id, l) in f.locals.iter().enumerate() {
      if l.name.is_some() && program.drops.contains_key(&l.ty) {
        for &handle in boxed.get(&id).into_iter().flatten() {
          kept[handle] = true;
        }
      }
    }
    // A thread's captures were sent to it, and it owns them from the start.
    let sent: Vec<LocalId> = (f.captures.iter().filter(|_| f.spawned).flatten().copied())
      .filter(|&id| types.managed(&f.locals[id].ty))
      .collect();
    let given = (0..f.params).filter(|&p| owns[fid][p]);
    let entry: Vec<LocalId> = (0..f.params)
      .filter(|&p| {
        let l = &f.locals[p];
        !owns[fid][p]
          && !l.by_ref
          && matches!(l.ty, Ty::Vec(_) | Ty::Str)
          && stored_then_used(&f.body, p, &closures, owns, false, false)
      })
      .collect();
    let mut writers = HashMap::new();
    find_writers(&f.body, &mut writers);
    let mut cx = Cx {
      closures,
      writers,
      boxed,
      managed: f
        .locals
        .iter()
        .map(|l| !l.by_ref && types.managed(&l.ty))
        .collect(),
      is_var: f.locals.iter().map(|l| l.name.is_some()).collect(),
      guard: f.locals.iter().map(|l| l.guard).collect(),
      kept,
      types_of,
      types,
      silent: f.locals.iter().map(|l| silent(types, &l.ty)).collect(),
      views: HashSet::new(),
      frames: Vec::new(),
      entry: (entry.iter().chain(&sent).copied()).chain(given).collect(),
      owns,
    };
    let mut body: Vec<Stmt> = entry
      .iter()
      .map(|&p| Stmt {
        kind: StmtKind::Retain(p),
        line: f.body.first().map_or(0, |s| s.line),
      })
      .collect();
    body.append(&mut f.body);
    f.body = cx.block(body, false);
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

struct Cx<'a> {
  /// The locals each closure value reaches through its captures, and the
  /// local each pointer points into. A statement that uses the closure or
  /// the pointer may read or change them.
  closures: HashMap<LocalId, Vec<LocalId>>,
  /// `closures` without those that only read what they reach.
  writers: HashMap<LocalId, Vec<LocalId>>,
  /// The handles that each value with a `drop` was read through. A
  /// statement that uses the value needs them alive, but does not read or
  /// change them.
  boxed: HashMap<LocalId, Vec<LocalId>>,
  /// Whether each local holds a heap handle directly (not through a pointer).
  managed: Vec<bool>,
  /// Whether each local is a source variable rather than a temporary.
  is_var: Vec<bool>,
  /// Whether each local is a guard, whose drop unlocks a box.
  guard: Vec<bool>,
  /// Whether each local is the handle to a box whose value, of a type with
  /// a `drop`, is in a variable. It owns a count of its own, dropped when
  /// its block ends, as a variable is.
  kept: Vec<bool>,
  /// Whether nothing shows when each local is dropped.
  silent: Vec<bool>,
  owns: Owns<'a>,
  /// The type of each local.
  types_of: Vec<Ty>,
  types: &'a TypeTable,
  /// The views declared so far, to check that storing one is its last use.
  views: HashSet<LocalId>,
  frames: Vec<Frame>,
  /// What the next block owns from its start: for the function's own, the
  /// parameters it owns and a thread's captures, and for a branch,
  /// what is handed to it.
  entry: Vec<LocalId>,
}

impl Cx<'_> {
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
        // So does one that mentions a value whose box has a `drop`, or
        // reaches such a value.
        let behind = |map: &HashMap<LocalId, Vec<LocalId>>, c: &HashMap<LocalId, usize>| {
          (c.keys().filter_map(|id| map.get(id)).flatten().copied()).collect::<Vec<LocalId>>()
        };
        for map in [&self.closures, &self.boxed] {
          for id in behind(map, &c) {
            *c.entry(id).or_insert(0) += 2;
          }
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

    let entry = take(&mut self.entry);
    for &id in entry.iter().filter(|&&id| !self.is_var[id]) {
      if !self.takes(&stmts, id) && !moves(&stmts, id, &self.closures, self.owns) {
        // Nothing here gains from dropping it before the end.
        last.insert(id, usize::MAX);
      }
    }

    let lent = self.borrowed(&stmts, &counts, &last, &entry);
    let lenders: HashSet<LocalId> = (stmts.iter())
      .filter_map(|s| match &s.kind {
        StmtKind::Let(id, Rvalue::Read(place)) if lent.contains(id) => Some(place.local),
        _ => None,
      })
      .collect();

    self.frames.push(Frame {
      owned: entry,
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
      for id in consumed(&stmt.kind, self.owns) {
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

      // A chain of `+` appends to its first text at that one's last use.
      if let Some(first) = first_piece(&stmt.kind)
        && last.get(&first) == Some(&i)
        && counts[i].get(&first) == Some(&1)
      {
        let owned = &mut self.frames.last_mut().unwrap().owned;
        if let Some(pos) = owned.iter().position(|o| *o == first) {
          owned.remove(pos);
          if let StmtKind::Let(_, Rvalue::Concat { take, .. }) = &mut stmt.kind {
            *take = true;
          }
        }
      }

      let is_loop = matches!(stmt.kind, StmtKind::Loop(_) | StmtKind::ForRange { .. });
      let handed = match is_loop {
        true => Vec::new(),
        false => self.handed(&stmt, |id| {
          last.get(&id) == Some(&i) && !lenders.contains(&id)
        }),
      };
      for body in stmt.kind.blocks_mut() {
        self.entry = handed.clone();
        *body = self.block(take(body), is_loop);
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
        // A view is borrowed, and owns nothing. So is a string literal,
        // whose bytes are static: storing either copies it.
        StmtKind::Let(id, Rvalue::Part { view: true, .. } | Rvalue::Str(_)) => {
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
      let (is_var, kept) = (&self.is_var, &self.kept);
      frame.owned.retain(|id| {
        let dead = !is_var[*id] && !kept[*id] && last.get(id).is_none_or(|l| *l <= i);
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

impl Cx<'_> {
  /// Takes from the current block the locals that the branches of the
  /// statement are to own instead: those that `ends` says are not used after
  /// it, when a branch stores a value read out of a temporary, or stores a
  /// variable whose drop does not show. Every branch then
  /// drops them. Left with this block, each would be a second owner of what
  /// the branch stores, and the first change to that would copy it.
  fn handed(&mut self, stmt: &Stmt, ends: impl Fn(LocalId) -> bool) -> Vec<LocalId> {
    let branches = stmt.kind.blocks();
    if branches.is_empty() {
      return Vec::new();
    }
    let owned = &self.frames.last().unwrap().owned;
    let handed: Vec<LocalId> = (owned.iter().copied())
      .filter(|&id| {
        (!self.is_var[id] || self.silent[id])
          && !self.kept[id]
          && !self.guard[id]
          // The box of a `Shared` keeps its value, whoever reads it.
          && !matches!(self.types_of[id], Ty::Shared(_))
          && ends(id)
          && branches.iter().any(|b| match self.is_var[id] {
            true => moves(b, id, &self.closures, self.owns),
            false => self.takes(b, id),
          })
      })
      .collect();
    for &id in &handed {
      // Dropped after its last use from here on, as a temporary is.
      self.is_var[id] = false;
    }
    let owned = &mut self.frames.last_mut().unwrap().owned;
    owned.retain(|id| !handed.contains(id));
    handed
  }

  /// Whether the block, or a branch in it, reads a value out of `from` and
  /// then stores or returns it.
  fn takes(&self, stmts: &[Stmt], from: LocalId) -> bool {
    stmts.iter().enumerate().any(|(i, stmt)| match &stmt.kind {
      StmtKind::Let(id, Rvalue::Read(place)) if place.local == from && self.managed[*id] => {
        let mut stored = false;
        walk(&stmts[i + 1..], &mut |s| {
          stored |= consumed(&s.kind, self.owns).contains(id)
            || matches!(&s.kind, StmtKind::Return(Some(Operand::Local(r))) if r == id);
        });
        stored
      }
      StmtKind::Loop(_) | StmtKind::ForRange { .. } => false,
      kind => kind.blocks().into_iter().any(|b| self.takes(b, from)),
    })
  }

  /// The locals of the block that copy a value out of a place and can share
  /// the place's count instead of taking one of their own, because the
  /// place keeps the value alive, unchanged, for as long as the local is
  /// used. This covers `let x = v[i]`, a `for` loop's element and a
  /// `match` arm's binding, and the temporaries that read a field to lend
  /// it. Such a local is never dropped, and storing it retains it, as for
  /// a parameter. That holds when:
  ///
  /// - the place is a field, element, payload or entry of a local `root`,
  ///   possibly in a box the compiler made for a recursive field, but not in
  ///   a `Shared` box or a global, which another handle could change, nor
  ///   in C memory, nor a fallback for a missing key;
  /// - from the local's `let` to its last use in the block, no statement
  ///   writes `root` or the local, moves `root` away, or uses a closure or
  ///   pointer that reaches either; a function can reach a local in no
  ///   other way, and a global or a `Shared` lent for a call is read as a
  ///   copy or locked;
  /// - `root` holds its value until the local's last use: it is a
  ///   parameter, a variable, a local of an enclosing block, or a
  ///   temporary of this block used at least as long. When `root` itself
  ///   shares a count, it holds nothing of its own, so all this must be so
  ///   of what it borrows from, and of what that does, for as long.
  fn borrowed(
    &self,
    stmts: &[Stmt],
    counts: &[HashMap<LocalId, usize>],
    last: &HashMap<LocalId, usize>,
    entry: &[LocalId],
  ) -> HashSet<LocalId> {
    // The local each one borrows from.
    let mut lender: HashMap<LocalId, LocalId> = HashMap::new();
    // What the block was handed ends in it, as what it declares does.
    let mut declared: HashSet<LocalId> = entry.iter().copied().collect();
    for (i, stmt) in stmts.iter().enumerate() {
      if let StmtKind::Let(id, _) | StmtKind::Declare(id) = &stmt.kind {
        declared.insert(*id);
      }
      let StmtKind::Let(id, Rvalue::Read(place)) = &stmt.kind else {
        continue;
      };
      let (id, root) = (*id, place.local);
      if !self.managed[id]
        || self.guard[id]
        || self.kept[id]
        || root == id
        || !reached_only_here(place, &self.types_of[root], self.types)
        || self.closures.contains_key(&root)
        || self.closures.contains_key(&id)
      {
        continue;
      }
      let j = last.get(&id).copied().unwrap_or(i);
      let outlives = |l: LocalId| last.get(&l).is_some_and(|&r| r >= j);
      // `root`, what it borrows from, and so on to the one that owns.
      let roots: Vec<LocalId> =
        std::iter::successors(Some(root), |r| lender.get(r).copied()).collect();
      let owner = roots[roots.len() - 1];
      if declared.contains(&owner) && !self.is_var[owner] && !outlives(owner) {
        continue;
      }
      let quiet = (i + 1..=j).all(|k| {
        roots.iter().all(|&root| {
          let counted = counts[k].contains_key(&id) || counts[k].contains_key(&root);
          !counted || !self.disturbs(&stmts[k], id, root)
        })
      });
      if quiet {
        lender.insert(id, root);
      }
    }
    lender.into_keys().collect()
  }

  /// Whether the statement, or one nested in it, could change `id` or
  /// `root`, or move `root` away.
  fn disturbs(&self, stmt: &Stmt, id: LocalId, root: LocalId) -> bool {
    let stmt = std::slice::from_ref(stmt);
    let mut moved = false;
    walk(stmt, &mut |s| {
      moved |= consumed(&s.kind, self.owns).contains(&root) || first_piece(&s.kind) == Some(root);
    });
    moved
      || changes(
        stmt,
        &[Target::whole(id), Target::whole(root)],
        &self.writers,
      )
  }
}

/// For each function, whether it owns each of its parameters.
pub(crate) type Owns<'a> = &'a [Vec<bool>];

/// Finds the parameters that functions own: those a function would store,
/// or pass to one that owns it, as its last use. A borrowed one would leave
/// the caller a second owner, so that the first change to what was stored,
/// or sending it to a thread, would copy it.
///
/// - Whether a value is borrowed or owned decides when it is dropped, so
///   only types whose drop does not show are owned.
/// - A `Vec` or `String` argument can be a view, which is copied when it is
///   stored, so one that the function only stores on some paths is
///   borrowed: a caller that lends a literal would copy it for nothing.
/// - A function that is called in another way than by its name lends its
///   parameters, as every function type does.
fn owned(program: &Program) -> Vec<Vec<bool>> {
  let mut by_name = vec![true; program.funcs.len()];
  for fns in program.key_fns.values() {
    by_name[fns.hash] = false;
    by_name[fns.eq] = false;
  }
  for &id in program.drops.values() {
    by_name[id] = false;
  }
  for f in &program.funcs {
    walk(&f.body, &mut |s| {
      if let StmtKind::Let(_, Rvalue::Closure(id, ..) | Rvalue::CFn(id, _)) = &s.kind {
        by_name[*id] = false;
      }
    });
  }
  let mut owns: Vec<Vec<bool>> = (program.funcs.iter())
    .map(|f| vec![false; f.params])
    .collect();
  // What could be owned, and the closures of its function.
  let mut left: Vec<(FuncId, LocalId)> = Vec::new();
  let mut closures = HashMap::new();
  for (id, f) in program.funcs.iter().enumerate() {
    if !by_name[id] || f.captures.is_some() || f.extern_sym.is_some() {
      continue;
    }
    let before = left.len();
    left.extend((0..f.params).map(|p| (id, p)).filter(|&(_, p)| {
      let l = &f.locals[p];
      !l.by_ref && program.types.managed(&l.ty) && silent(&program.types, &l.ty)
    }));
    if left.len() > before {
      let mut found = HashMap::new();
      find_closures(&f.body, &mut found);
      closures.insert(id, found);
    }
  }
  // Owning one can make a caller's own parameter one that it passes on.
  loop {
    let before = left.len();
    left.retain(|&(id, p)| {
      let f = &program.funcs[id];
      let found = moves(&f.body, p, &closures[&id], &owns)
        && (!matches!(f.locals[p].ty, Ty::Vec(_) | Ty::Str)
          || always_moves(&f.body, p, &closures[&id], &owns));
      owns[id][p] = found;
      !found
    });
    if left.len() == before {
      return owns;
    }
  }
}

/// Whether nothing a program does can tell when a value of the type is
/// dropped: it holds no `Shared`, whose box may have a `drop` or a `Weak`,
/// and no function, which may hold one.
pub(crate) fn silent(types: &TypeTable, ty: &Ty) -> bool {
  fn look(types: &TypeTable, ty: &Ty, seen: &mut HashSet<Ty>) -> bool {
    if !seen.insert(ty.clone()) {
      return true;
    }
    match ty {
      Ty::Shared(_) | Ty::Fn(_) => false,
      Ty::Vec(t) | Ty::Rc(t) | Ty::Array(t, _) => look(types, t, seen),
      Ty::Map(k, v) => look(types, k, seen) && look(types, v, seen),
      Ty::Struct(..) | Ty::Enum(..) => (types.members(ty).iter()).all(|t| look(types, t, seen)),
      _ => true,
    }
  }
  look(types, ty, &mut HashSet::new())
}

/// Where the block last mentions `id`, itself or through a closure or a
/// pointer, and how often it does there.
fn last_mention(
  stmts: &[Stmt],
  id: LocalId,
  closures: &HashMap<LocalId, Vec<LocalId>>,
) -> Option<(usize, usize)> {
  stmts.iter().enumerate().rev().find_map(|(i, s)| {
    let mut n = 0;
    walk(std::slice::from_ref(s), &mut |s| {
      s.kind.each_local(&mut |l| {
        n += usize::from(l == id);
        // As in `Cx::block`: never a final use to move from.
        n += 2 * usize::from(closures.get(&l).is_some_and(|r| r.contains(&id)));
      })
    });
    (n > 0).then_some((i, n))
  })
}

/// Whether the statement returns `id`, or stores it as its one mention.
fn hands_over(stmt: &Stmt, id: LocalId, mentions: usize, owns: Owns) -> bool {
  matches!(&stmt.kind, StmtKind::Return(Some(Operand::Local(l))) if *l == id)
    || (mentions == 1 && consumed(&stmt.kind, owns).contains(&id))
}

/// Whether some path through the block moves `id`, which it owns.
fn moves(
  stmts: &[Stmt],
  id: LocalId,
  closures: &HashMap<LocalId, Vec<LocalId>>,
  owns: Owns,
) -> bool {
  let mut returned = false;
  walk(stmts, &mut |s| {
    returned |= matches!(&s.kind, StmtKind::Return(Some(Operand::Local(l))) if *l == id);
  });
  returned
    || last_mention(stmts, id, closures).is_some_and(|(i, n)| {
      let kind = &stmts[i].kind;
      hands_over(&stmts[i], id, n, owns)
        || (!matches!(kind, StmtKind::Loop(_) | StmtKind::ForRange { .. })
          && (kind.blocks().into_iter()).any(|b| moves(b, id, closures, owns)))
    })
}

/// Whether every path through the block that does not trap moves `id`.
fn always_moves(
  stmts: &[Stmt],
  id: LocalId,
  closures: &HashMap<LocalId, Vec<LocalId>>,
  owns: Owns,
) -> bool {
  let Some((i, n)) = last_mention(stmts, id, closures) else {
    return matches!(stmts.last().map(|s| &s.kind), Some(StmtKind::Unreachable));
  };
  let mut left = false;
  walk(&stmts[..i], &mut |s| {
    left |=
      matches!(&s.kind, StmtKind::Return(op) if !matches!(op, Some(Operand::Local(l)) if *l == id));
  });
  let kind = &stmts[i].kind;
  let branches = kind.blocks();
  !left
    && (hands_over(&stmts[i], id, n, owns)
      || (!branches.is_empty()
        && !matches!(kind, StmtKind::Loop(_) | StmtKind::ForRange { .. })
        && (branches.into_iter()).all(|b| always_moves(b, id, closures, owns))))
}

/// The handles behind every value of a type with a `drop` read out of its
/// box, and behind every value made with one: the value is a copy, and the
/// `drop` must not run while the copy is used.
fn find_boxed(
  stmts: &[Stmt],
  locals: &[Local],
  drops: &HashMap<Ty, FuncId>,
  owns: Owns,
) -> HashMap<LocalId, Vec<LocalId>> {
  let mut out: HashMap<LocalId, Vec<LocalId>> = HashMap::new();
  if drops.is_empty() {
    return out;
  }
  walk(stmts, &mut |stmt| {
    let StmtKind::Let(id, rv) = &stmt.kind else {
      return;
    };
    let mut handles = Vec::new();
    match rv {
      Rvalue::Read(place) if drops.contains_key(&locals[*id].ty) => {
        handles.push(place.local);
        handles.extend(out.get(&place.local).into_iter().flatten());
      }
      _ => {
        for made_with in consumed(&stmt.kind, owns) {
          handles.extend(out.get(&made_with).into_iter().flatten());
        }
      }
    }
    if !handles.is_empty() {
      out.insert(*id, handles);
    }
  });
  out
}

/// Records the captures of every closure value made in the statements, and
/// the local behind every pointer.
pub(crate) fn find_closures(stmts: &[Stmt], out: &mut HashMap<LocalId, Vec<LocalId>>) {
  walk(stmts, &mut |stmt| {
    match &stmt.kind {
      // One that owns copies of its captures reaches nothing.
      StmtKind::Let(id, Rvalue::Closure(_, _, captures, Env::Lent | Env::Frame)) => {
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
        // It can be of a fallback, when the `Map` lacks the key.
        let mut viewed = vec![src.local];
        viewed.extend(src.proj.iter().filter_map(|p| match p {
          Proj::KeyOr(_, Operand::Local(fallback)) => Some(*fallback),
          _ => None,
        }));
        let behind = viewed.iter().filter_map(|l| out.get(l)).flatten();
        let reached = behind.chain(&viewed).copied().collect();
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
      _ => {}
    }
  });
}

/// `find_closures` without what reaches a local only to read it: a view, and
/// a closure in the frame.
pub(crate) fn find_writers(stmts: &[Stmt], out: &mut HashMap<LocalId, Vec<LocalId>>) {
  find_closures(stmts, out);
  walk(stmts, &mut |s| {
    if let StmtKind::Let(id, Rvalue::Part { view: true, .. } | Rvalue::Closure(.., Env::Frame)) =
      &s.kind
    {
      out.remove(id);
    }
  });
}

/// Whether a statement in `stmts` stores `p` where `p` is then used again:
/// by a later statement of the block or, when `used_after` says so, of an
/// enclosing one, or by the next pass of an enclosing loop. A use through a
/// closure or pointer that reaches `p` counts.
fn stored_then_used(
  stmts: &[Stmt],
  p: LocalId,
  closures: &HashMap<LocalId, Vec<LocalId>>,
  owns: Owns,
  in_loop: bool,
  used_after: bool,
) -> bool {
  let mentions = |s: &Stmt| {
    let mut found = false;
    walk(std::slice::from_ref(s), &mut |s| {
      s.kind.each_local(&mut |l| {
        found |= l == p || closures.get(&l).is_some_and(|r| r.contains(&p));
      })
    });
    found
  };
  // From the last statement back, so that whether a later one uses `p` is
  // known without looking at them again.
  let mut later = used_after;
  for stmt in stmts.iter().rev() {
    let kind = &stmt.kind;
    let is_loop = matches!(kind, StmtKind::Loop(_) | StmtKind::ForRange { .. });
    if (consumed(kind, owns).contains(&p) && (in_loop || later))
      || (kind.blocks().into_iter())
        .any(|body| stored_then_used(body, p, closures, owns, in_loop || is_loop, later))
    {
      return true;
    }
    later = later || mentions(stmt);
  }
  false
}

/// Whether the statements give the local declared with `Declare` its value.
fn gives(stmts: &[Stmt], id: LocalId) -> bool {
  stmts.iter().any(|s| match &s.kind {
    StmtKind::Init(target, _) => *target == id,
    StmtKind::Loop(_) | StmtKind::ForRange { .. } => false,
    kind => kind.blocks().into_iter().any(|body| gives(body, id)),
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
pub(crate) fn consumed(kind: &StmtKind, owns: Owns) -> Vec<LocalId> {
  // A closure that can be stored takes a copy of each capture.
  if let StmtKind::Let(_, Rvalue::Closure(_, _, captures, Env::Boxed)) = kind {
    return captures.clone();
  }
  let ops: Vec<&Operand> = match kind {
    StmtKind::Let(_, Rvalue::Call(fid, _, args)) | StmtKind::Eval(Rvalue::Call(fid, _, args)) => {
      (args.iter().zip(&owns[*fid]))
        .filter_map(|(arg, owned)| match arg {
          Arg::Value(op) if *owned => Some(op),
          _ => None,
        })
        .collect()
    }
    StmtKind::Let(_, Rvalue::Use(op) | Rvalue::RcNew(op) | Rvalue::SharedNew(op))
    | StmtKind::Assign(_, op)
    | StmtKind::GlobalInit(_, op)
    | StmtKind::Init(_, op)
    | StmtKind::Push(_, op) => {
      vec![op]
    }
    StmtKind::Let(_, Rvalue::ChanSend(_, value)) => return vec![*value],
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

/// The local that a chain of `+` starts with.
fn first_piece(kind: &StmtKind) -> Option<LocalId> {
  match kind {
    StmtKind::Let(_, Rvalue::Concat { pieces, .. }) => match pieces.first() {
      Some(Piece::Str(Operand::Local(id))) => Some(*id),
      _ => None,
    },
    _ => None,
  }
}

/// Whether a statement, or one nested in one, could change what is in
/// `watched`: writes to it or to what holds it, gives its local a value, or
/// uses a closure or a pointer that reaches its local. A write to another
/// field of the local changes nothing watched.
pub(crate) fn changes(
  stmts: &[Stmt],
  watched: &[Target],
  closures: &HashMap<LocalId, Vec<LocalId>>,
) -> bool {
  let mut found = false;
  walk(stmts, &mut |s| {
    s.kind.each_access(&mut |place, access| {
      found |= !matches!(access, Access::Read | Access::Len)
        && (watched.iter())
          .any(|w| !matches!(w.relation(place), Relation::Unrelated | Relation::Apart));
    });
    found |=
      matches!(s.kind, StmtKind::Init(target, _) if watched.iter().any(|w| w.local == target));
    s.kind.each_local(&mut |l| {
      found |= closures
        .get(&l)
        .is_some_and(|r| watched.iter().any(|w| r.contains(&w.local)));
    });
  });
  found
}

/// Whether the place is reached only through the local it starts at, of type
/// `ty`: a compiler box can be changed only through the place, but a
/// `Shared` box or a global through another handle, and C memory by
/// anything. The fallback for a missing key does not count either.
pub(crate) fn reached_only_here(place: &Place, ty: &Ty, types: &TypeTable) -> bool {
  let mut ty = ty.clone();
  place.proj.iter().all(|step| {
    let only = match step {
      Proj::Deref => matches!(ty, Ty::Rc(_)),
      Proj::KeyOr(..) => false,
      _ => true,
    };
    ty = step.ty(&ty, types);
    only
  })
}

/// Counts every mention of a local in a statement, including nested blocks.
fn count_stmt(stmt: &Stmt, c: &mut HashMap<LocalId, usize>) {
  walk(std::slice::from_ref(stmt), &mut |s| {
    s.kind.each_local(&mut |id| *c.entry(id).or_insert(0) += 1)
  });
}
