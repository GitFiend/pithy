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
