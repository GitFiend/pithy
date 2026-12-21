//! Traits: finding the function a call or a bound needs, derived
//! `eq`/`hash`, and whether a type satisfies a trait.

use super::*;

pub(super) fn trait_named(g: &Globals, name: &Ident, diags: &mut Vec<Diag>) -> Option<usize> {
  let id = g.find(&g.trait_ids, name.span, &name.name);
  if id.is_none() {
    diags.push(Diag::new(
      name.span,
      format!("unknown trait `{}`", name.name),
    ));
  }
  id
}

/// Where a function is looked for by name.
#[derive(Clone, Copy)]
pub(super) enum Reach {
  /// For a bound, an operator, `==` or a `Map` key: in the package of
  /// the type, so that every package finds the same one.
  Type,
  /// For a call `f(x)` or `x.f()` written in package `here`, where `f` is
  /// imported by name from package `named` if it is: in the names the file
  /// can see and in the package of the type of `x`. When both have an `f`
  /// that takes `x`, the call is an error.
  Call { here: usize, named: Option<usize> },
  /// For a call `pkg.f(x)`: in that package only.
  In(usize),
}

/// Chooses among functions that share a name and take the same first
/// argument, by the rest of their parameters; see `Overloads::find`.
pub(super) type Pick<'p> = &'p mut dyn FnMut(&[ir::FuncId]) -> Option<ir::FuncId>;

/// A pick for a lookup that only asks whether there is a function.
pub(super) fn any_fn(ids: &[ir::FuncId]) -> Option<ir::FuncId> {
  ids.first().copied()
}

/// Whether an argument of type `arg` can be passed for a parameter of type
/// `param` in a function with `type_params` type parameters, as far as
/// choosing a function goes: the call itself checks the rest.
pub(super) fn fits(param: &Ty, arg: &Ty, type_params: usize) -> bool {
  match (param, arg) {
    (_, Ty::Error) => true,
    _ if param.has_params() => bind(param, arg, &mut vec![None; type_params]),
    // A fixed array is passed to a `Vec` parameter as a view.
    (Ty::Vec(elem), Ty::Array(a, _)) => elem == a,
    // A function that can be stored can be lent.
    (Ty::Fn(p), Ty::Fn(a)) => p.params == a.params && p.ret == a.ret,
    // C takes a value to lend for a pointer, by rules of its own.
    (Ty::Ptr(_) | Ty::CStr, _) => true,
    _ => param == arg,
  }
}

/// Whether every call that could reach one of two functions of a name
/// could reach the other: when they have as many parameters, and some
/// argument fits both at each place.
pub(super) fn same_calls(a: &[ParamSig], b: &[ParamSig]) -> bool {
  a.len() == b.len() && a.iter().zip(b).all(|(x, y)| could_meet(&x.ty, &y.ty))
}

/// Whether some type is both of these, a type parameter standing for any.
fn could_meet(a: &Ty, b: &Ty) -> bool {
  let all =
    |xs: &[Ty], ys: &[Ty]| xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| could_meet(x, y));
  let fns = |p: &FnTy, q: &FnTy| {
    p.params.len() == q.params.len()
      && (p.params.iter().zip(&q.params)).all(|((x, xm), (y, ym))| xm == ym && could_meet(x, y))
      && could_meet(&p.ret, &q.ret)
  };
  match (a, b) {
    (Ty::Param(..), _) | (_, Ty::Param(..)) => true,
    (Ty::Vec(x), Ty::Vec(y))
    | (Ty::Rc(x), Ty::Rc(y))
    | (Ty::Shared(x), Ty::Shared(y))
    | (Ty::Weak(x), Ty::Weak(y))
    | (Ty::Ptr(x), Ty::Ptr(y)) => could_meet(x, y),
    (Ty::Array(x, n), Ty::Array(y, m)) => n == m && could_meet(x, y),
    (Ty::Map(k, v), Ty::Map(j, w)) => could_meet(k, j) && could_meet(v, w),
    (Ty::Struct(i, xs), Ty::Struct(j, ys)) | (Ty::Enum(i, xs), Ty::Enum(j, ys)) => {
      i == j && all(xs, ys)
    }
    (Ty::Fn(p), Ty::Fn(q)) | (Ty::CFn(p), Ty::CFn(q)) => fns(p, q),
    _ => a == b,
  }
}

/// A pick of the function with `n` parameters whose first takes `first`,
/// as the compiler's own calls need, such as `eq` for `==`.
pub(super) fn arity<'g>(
  g: &'g Globals<'_>,
  n: usize,
  first: &'g Ty,
) -> impl FnMut(&[ir::FuncId]) -> Option<ir::FuncId> + 'g {
  move |ids| {
    ids.iter().copied().find(|&id| {
      let sig = &g.sigs[id];
      sig.params.len() == n
        && (sig.params.first()).is_some_and(|p| fits(&p.ty, first, sig.type_params.len()))
    })
  }
}

/// The meaning of `name` in a call whose first argument has type `first`,
/// with `pick` choosing among the functions that take it. `bounds` are the
/// bounds of the type parameters in scope. Besides the packages `reach`
/// gives, the prelude is searched, unless the call names a package.
pub(super) fn find_fn<'g>(
  g: &'g Globals,
  bounds: &[Vec<usize>],
  name: &str,
  first: &Ty,
  reach: Reach,
  pick: Pick,
) -> Option<Found<'g>> {
  if !matches!(reach, Reach::In(_))
    && let Ty::Param(i, _) = first
    && let Some(req) = bounds[*i]
      .iter()
      .flat_map(|&t| &g.traits[t].reqs)
      .find(|r| r.name == name)
  {
    return Some(Found::Required(req));
  }
  let of_type = g.tt.pkg_of(first);
  let mut in_pkg = |pkg: usize| {
    (pkg != PRELUDE_PKG)
      .then(|| g.overloads.find(&key(pkg, name), first, pick))
      .flatten()
  };
  match reach {
    Reach::In(pkg) => return in_pkg(pkg).map(Found::Func),
    Reach::Type => {
      if let Some(fid) = in_pkg(of_type) {
        return Some(Found::Func(fid));
      }
    }
    Reach::Call { here, named } => {
      let scope = named.unwrap_or(here);
      if let Some(fid) = in_pkg(scope).or_else(|| in_pkg(of_type)) {
        return Some(Found::Func(fid));
      }
    }
  }
  if let Some(fid) = g.overloads.find(name, first, pick) {
    return Some(Found::Func(fid));
  }
  let derived = match first {
    // An array is ordered element by element. The order of a struct or
    // an enum is the program's to write: one that followed the fields
    // would change when they were reordered.
    Ty::Array(..) => name == "eq" || name == "hash" || name == "compare",
    // Which field of a union holds a value is not recorded, so there is
    // nothing to compare.
    Ty::Struct(sid, _) if g.tt.structs[*sid].union => false,
    Ty::Struct(..) | Ty::Enum(..) | Ty::Vec(_) | Ty::Rc(_) => name == "eq" || name == "hash",
    // The entries of a map have no order to hash them in. A `Shared` is
    // equal only to itself, and where its box lies is not a stable hash.
    Ty::Map(..) | Ty::Shared(_) | Ty::Handle | Ty::Ptr(_) | Ty::CFn(_) => name == "eq",
    _ => false,
  };
  derived.then_some(Found::Derived)
}

/// For a call `f(x)` or `x.f()` that reaches `found`, a function the file
/// can see: another `f` that takes `x`, in the package of the type of
/// `x`, which makes the call an error. One the file cannot see is no
/// rival.
pub(super) fn rival(
  g: &Globals,
  name: &str,
  first: &Ty,
  reach: Reach,
  found: ir::FuncId,
  pick: Pick,
) -> Option<ir::FuncId> {
  let Reach::Call { here, named } = reach else {
    return None;
  };
  let of_type = g.tt.pkg_of(first);
  if matches!(first, Ty::Param(..)) || of_type == named.unwrap_or(here) || of_type == PRELUDE_PKG {
    return None;
  }
  g.overloads
    .find(&key(of_type, name), first, pick)
    .filter(|&fid| fid != found && (of_type == here || g.pub_fns.contains(&fid)))
}

/// The requirement whose signature a derived `eq`, `hash` or `compare` has.
pub(super) fn derived_req<'g>(g: &'g Globals, name: &str) -> (usize, &'g Requirement) {
  let trait_id = match name {
    "eq" => g.eq_trait,
    "compare" => g.ord_trait,
    _ => g.hash_trait,
  };
  (trait_id, &g.traits[trait_id].reqs[0])
}

/// Checks that the compiler can write `eq`, `hash` or `compare` for a type:
/// each of its fields, payloads or elements must have one.
pub(super) fn derivable(
  g: &Globals,
  bounds: &[Vec<usize>],
  name: &str,
  ty: &Ty,
  open: &mut Vec<(Ty, usize)>,
) -> Result<(), String> {
  let (trait_id, _) = derived_req(g, name);
  if let Ty::Map(key, value) = ty {
    // Comparing two maps looks each key of one up in the other.
    satisfies(g, bounds, key, g.eq_trait, open)?;
    satisfies(g, bounds, key, g.hash_trait, open)?;
    return satisfies(g, bounds, value, trait_id, open);
  }
  let members = match ty {
    Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) => vec![(**elem).clone()],
    // Two handles are compared, not the values they reach.
    Ty::Shared(_) | Ty::Handle | Ty::Ptr(_) | Ty::CFn(_) => Vec::new(),
    _ => g.tt.members(ty),
  };
  members
    .iter()
    .try_for_each(|member| satisfies(g, bounds, member, trait_id, open))
}

/// Checks that the type has every function the trait requires, and says why
/// if it does not. `bounds` are the bounds of the type parameters that the
/// type may mention. `open` holds the questions being answered further up;
/// meeting one again means the functions refer to each other, which is fine.
pub(super) fn satisfies(
  g: &Globals,
  bounds: &[Vec<usize>],
  ty: &Ty,
  trait_id: usize,
  open: &mut Vec<(Ty, usize)>,
) -> Result<(), String> {
  let question = (ty.clone(), trait_id);
  if open.contains(&question) {
    return Ok(());
  }
  open.push(question);
  let result = missing_requirement(g, bounds, ty, trait_id, open);
  open.pop();
  match result {
    Some(why) => Err(format!(
      "`{}` does not satisfy `{}`: {why}",
      g.tt.name(ty),
      g.traits[trait_id].name
    )),
    None => Ok(()),
  }
}

/// Why a value of the type cannot be sent to another thread, if it cannot:
/// what it holds that would still reach something of this one.
fn unsendable(
  g: &Globals,
  bounds: &[Vec<usize>],
  ty: &Ty,
  seen: &mut HashSet<Ty>,
) -> Option<String> {
  if !seen.insert(ty.clone()) {
    return None;
  }
  let holds = |why: &str| Some(format!("`{}` {why}", g.tt.name(ty)));
  let mut each = |parts: Vec<Ty>| parts.iter().find_map(|t| unsendable(g, bounds, t, seen));
  match ty {
    // Its bounds are all that is known of it.
    Ty::Param(i, name) => (!bounds[*i].contains(&g.send_trait)).then(|| {
      format!("`{name}` can be any type; give it the bound `Send`, as in `[{name}: Send]`")
    }),
    Ty::Shared(_) | Ty::Weak(_) => {
      holds("is a handle to a box that only one thread can use; send the value in it")
    }
    Ty::Fn(_) | Ty::CFn(_) => {
      holds("is a function, whose type does not say what the function uses")
    }
    Ty::Ptr(_) | Ty::CStr | Ty::Extern(_) => {
      holds("points at memory that this thread could still use")
    }
    Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) => each(vec![(**elem).clone()]),
    Ty::Map(key, value) => each(vec![(**key).clone(), (**value).clone()]),
    Ty::Struct(..) | Ty::Enum(..) => each(g.tt.members(ty)),
    // Made to be reached by several.
    Ty::Handle => None,
    Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str | Ty::Unit | Ty::Error => None,
  }
}

/// Why the type does not satisfy the trait, if it does not.
pub(super) fn missing_requirement(
  g: &Globals,
  bounds: &[Vec<usize>],
  ty: &Ty,
  trait_id: usize,
  open: &mut Vec<(Ty, usize)>,
) -> Option<String> {
  if trait_id == g.send_trait {
    return unsendable(g, bounds, ty, &mut HashSet::new());
  }
  for req in &g.traits[trait_id].reqs {
    let shown = req.show(&g.tt, ty);
    let pick = &mut arity(g, req.sig.params.len(), ty);
    let fid = match find_fn(g, bounds, &req.name, ty, Reach::Type, pick) {
      // A type parameter has what its own bounds require.
      Some(Found::Required(own)) => {
        if own.sig.params != req.sig.params || own.sig.ret != req.sig.ret {
          return Some(format!(
            "its bounds require a `{}` that is not `{shown}`",
            req.name
          ));
        }
        continue;
      }
      Some(Found::Derived) => {
        let wanted = &derived_req(g, &req.name).1.sig;
        if wanted.params != req.sig.params || wanted.ret != req.sig.ret {
          return Some(format!(
            "its `{}` does not have the signature `{shown}`",
            req.name
          ));
        }
        match derivable(g, bounds, &req.name, ty, open) {
          Ok(()) => continue,
          Err(why) => return Some(why),
        }
      }
      // A call through a bound does not write `unsafe`.
      Some(Found::Func(fid)) if g.unsafe_fns.contains(&fid) => {
        return Some(format!(
          "its `{}` is an `unsafe fn`, which a bound cannot require",
          req.name
        ));
      }
      Some(Found::Func(fid)) => fid,
      None if matches!(ty, Ty::Param(..)) => {
        return Some(format!("none of its bounds requires `{shown}`"));
      }
      None => {
        let of_type = g.tt.pkg_of(ty);
        let head = ty.head();
        let for_type = |h: Option<Head>, _| h.is_some() && h == head;
        let elsewhere = g.pkgs_with_fn(&req.name, for_type).next().is_some();
        if elsewhere && of_type == PRELUDE_PKG {
          return Some(format!(
            "a bound is met only by functions in the package of the type, and a built-in type's package is the prelude, so its `{}` here does not count",
            req.name
          ));
        } else if elsewhere {
          return Some(format!(
            "a bound is met only by functions in the package of the type, `{}`, so a `{}` in another package does not count",
            g.pkgs.names[of_type], req.name
          ));
        }
        return Some(format!("there is no `{shown}`"));
      }
    };
    let sig = &g.sigs[fid];
    let wanted = req.sig_for(ty);
    let want: Vec<Ty> = wanted.params.iter().map(|p| p.ty.clone()).collect();
    let want_ret = wanted.ret;
    let same_marks = sig
      .params
      .iter()
      .map(|p| p.is_mut)
      .eq(req.sig.params.iter().map(|p| p.is_mut));
    let type_args = instantiate(
      sig.type_params.len(),
      sig.params.iter().map(|p| &p.ty),
      &sig.ret,
      &want,
      &want_ret,
    );
    let Some(type_args) = type_args.filter(|_| same_marks) else {
      return Some(format!(
        "its `{}` does not have the signature `{shown}`",
        req.name
      ));
    };
    for (arg, arg_bounds) in type_args.iter().zip(&sig.bounds) {
      for &bound in arg_bounds {
        if let Err(why) = satisfies(g, bounds, arg, bound, open) {
          return Some(why);
        }
      }
    }
  }
  None
}
