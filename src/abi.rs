//! How each parameter is passed in C.
//!
//! A read-only parameter is a borrow. The exclusivity rule makes a borrow
//! passed by copy and one passed by address indistinguishable, so the
//! choice is the compiler's. A small value goes by copy, in registers. A
//! large one goes by address (`Local::by_addr`): C would otherwise pass a
//! pointer anyway, to a copy the caller makes for every call.
//!
//! Only functions the program calls directly change: not closures, called
//! through a function type whose C signature is fixed; not `extern`
//! functions, which have C's convention; and not the `hash` and `eq` of a
//! `Map`'s key type, which the C map helpers call with values.
//!
//! An argument passed by address that is a place read only for the call,
//! `f(w.pos)`, is passed as the place's own address rather than a copy's,
//! when nothing can change the place before the callee returns: see
//! `place_args`.

use std::collections::HashMap;

use crate::ir::*;
use crate::types::{FloatTy, Ty, TypeTable};

/// The size above which a read-only parameter is passed by address: what
/// the 64-bit C conventions the compiler targets pass in two registers.
const LARGEST_BY_COPY: u64 = 16;

pub fn choose(program: &mut Program) {
  let mut by_value: Vec<FuncId> = Vec::new();
  for fns in program.key_fns.values() {
    by_value.extend([fns.hash, fns.eq]);
  }
  let types = &program.types;
  for (id, f) in program.funcs.iter_mut().enumerate() {
    if f.captures.is_some() || f.extern_sym.is_some() || by_value.contains(&id) {
      continue;
    }
    for param in &mut f.locals[..f.params] {
      param.by_addr = !param.by_ref && size(types, &param.ty) > LARGEST_BY_COPY;
    }
  }
  let by_addr: Vec<Vec<bool>> = (program.funcs.iter())
    .map(|f| f.locals[..f.params].iter().map(|l| l.by_addr).collect())
    .collect();
  for f in &mut program.funcs {
    let mut mentions = HashMap::new();
    walk(&f.body, &mut |s| {
      s.kind
        .each_local(&mut |id| *mentions.entry(id).or_insert(0) += 1)
    });
    let mut found = Vec::new();
    walk(&f.body, &mut |s| {
      for body in s.kind.blocks() {
        place_args(body, &f.locals, types, &by_addr, &mentions, &mut found);
      }
    });
    place_args(&f.body, &f.locals, types, &by_addr, &mentions, &mut found);
    for id in found {
      f.locals[id].place_arg = true;
    }
  }
}

/// The temporaries of the block that read a place only to pass it to a
/// parameter taken by address, where the place can be passed instead. That
/// holds when:
///
/// - the temporary is mentioned nowhere else, so it is neither counted nor
///   dropped, and the call is its one use, later in the same block;
/// - the statements in between only work values out, with no call, so the
///   place reads the same at the call, and a trap in reading it comes no
///   later than it would have;
/// - the call lends the local the place starts from to no `mut` parameter
///   and gives it no closure, which could change it while the callee reads
///   the place, and does not pass that local whole, which the callee could
///   then own and drop; a function can reach a caller's local in no other way;
/// - the place is in no `Shared` box or global, which another handle could
///   change, nor in C memory, nor a fallback for a missing key.
fn place_args(
  stmts: &[Stmt],
  locals: &[Local],
  types: &TypeTable,
  by_addr: &[Vec<bool>],
  mentions: &HashMap<LocalId, usize>,
  found: &mut Vec<LocalId>,
) {
  for (i, stmt) in stmts.iter().enumerate() {
    let StmtKind::Let(t, Rvalue::Read(place)) = &stmt.kind else {
      continue;
    };
    if locals[*t].name.is_some() || mentions.get(t) != Some(&1) {
      continue;
    }
    let mut ty = locals[place.local].ty.clone();
    let mut plain = true;
    for step in &place.proj {
      plain &= match step {
        Proj::Deref => matches!(ty, Ty::Rc(_)),
        Proj::KeyOr(..) => false,
        _ => true,
      };
      ty = step.ty(&ty, types);
    }
    if !plain {
      continue;
    }
    let root = place.local;
    for later in &stmts[i + 1..] {
      let (StmtKind::Let(_, Rvalue::Call(fid, _, args))
      | StmtKind::Eval(Rvalue::Call(fid, _, args))) = &later.kind
      else {
        // Only values worked out with no call may come between.
        let pure = match &later.kind {
          StmtKind::Let(_, rv) => !matches!(
            rv,
            Rvalue::Call(..)
              | Rvalue::CallValue(..)
              | Rvalue::Required { .. }
              | Rvalue::Pop(_)
              | Rvalue::MapRemove(..)
          ),
          _ => false,
        };
        if pure {
          continue;
        }
        break;
      };
      let at = args
        .iter()
        .position(|a| matches!(a, Arg::Value(Operand::Local(l)) if l == t));
      let Some(at) = at else { break };
      let safe = args.iter().all(|a| match a {
        Arg::Mut(p) => p.local != root,
        // The callee may own it, and free a box that the place is in.
        Arg::Value(Operand::Local(l)) if *l == root => !types.managed(&locals[root].ty),
        Arg::Value(Operand::Local(l)) => !matches!(locals[*l].ty, Ty::Fn(_)),
        Arg::Value(_) => true,
      });
      if by_addr[*fid].get(at) == Some(&true) && safe {
        found.push(*t);
      }
      break;
    }
  }
}

/// About how many bytes C gives a value of the type. Exact for plain data;
/// for the rest it errs small, so a value near the limit is copied.
fn size(types: &TypeTable, ty: &Ty) -> u64 {
  if let Some(layout) = types.layout(ty) {
    return layout.size;
  }
  match ty {
    Ty::Int(t) => u64::from(t.bits() / 8),
    Ty::Float(FloatTy::F32) => 4,
    Ty::Float(FloatTy::F64) => 8,
    Ty::Bool => 1,
    // A function value is a function pointer and a pointer to its captures.
    Ty::Fn(_) => 16,
    Ty::Array(elem, n) => size(types, elem) * n,
    // The fields, without the padding between them.
    Ty::Struct(..) => types.members(ty).iter().map(|m| size(types, m)).sum(),
    // A tag and the largest variant.
    Ty::Enum(id, args) => {
      let payload = (types.enums[*id].variants.iter())
        .map(|v| {
          v.payload
            .iter()
            .map(|t| size(types, &t.subst(args)))
            .sum::<u64>()
        })
        .max()
        .unwrap_or(0);
      4 + payload
    }
    // A handle: one pointer.
    _ => 8,
  }
}
