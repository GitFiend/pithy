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
    /// For a bound, `==` or a `Map` key: in the package of the type, so
    /// that every package finds the same one.
    Bound,
    /// For a call `f(x)` written in a package: there.
    Plain(usize),
    /// For a call `x.f()` written in a package: there, or in the package of
    /// the type of `x`.
    Method(usize),
    /// For a call `pkg.f(x)`: in that package only.
    In(usize),
    /// For a call `f(x)` with `f` imported by name from a package: there,
    /// or a bound's requirement.
    Named(usize),
}

/// The meaning of `name` in a call whose first argument has type `first`.
/// `bounds` are the bounds of the type parameters in scope. Besides the
/// packages `reach` gives, the prelude is searched, unless the call names a
/// package.
pub(super) fn find_fn<'g>(
    g: &'g Globals,
    bounds: &[Vec<usize>],
    name: &str,
    first: &Ty,
    reach: Reach,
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
    let pkgs = match reach {
        Reach::Bound => vec![of_type],
        Reach::Plain(here) => vec![here],
        Reach::Method(here) => vec![here, of_type],
        Reach::In(pkg) | Reach::Named(pkg) => vec![pkg],
    };
    for pkg in pkgs {
        if pkg != PRELUDE_PKG
            && let Some(fid) = g.overloads.find(&key(pkg, name), first)
        {
            return Some(Found::Func(fid));
        }
    }
    if matches!(reach, Reach::In(_) | Reach::Named(_)) {
        return None;
    }
    if let Some(fid) = g.overloads.find(name, first) {
        return Some(Found::Func(fid));
    }
    let derived = match first {
        // An array is ordered element by element. The order of a struct or
        // an enum is the program's to write: one that followed the fields
        // would change when they were reordered.
        Ty::Array(..) => name == "eq" || name == "hash" || name == "compare",
        Ty::Struct(..) | Ty::Enum(..) | Ty::Vec(_) | Ty::Rc(_) => name == "eq" || name == "hash",
        // The entries of a map have no order to hash them in. A `Shared` is
        // equal only to itself, and where its box lies is not a stable hash.
        Ty::Map(..) | Ty::Shared(_) | Ty::Ptr(_) => name == "eq",
        _ => false,
    };
    derived.then_some(Found::Derived)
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
        Ty::Shared(_) | Ty::Ptr(_) => Vec::new(),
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

/// Why the type does not satisfy the trait, if it does not.
pub(super) fn missing_requirement(
    g: &Globals,
    bounds: &[Vec<usize>],
    ty: &Ty,
    trait_id: usize,
    open: &mut Vec<(Ty, usize)>,
) -> Option<String> {
    let self_arg = [ty.clone()];
    for req in &g.traits[trait_id].reqs {
        let shown = req.show(&g.tt, ty);
        let fid = match find_fn(g, bounds, &req.name, ty, Reach::Bound) {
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
                let elsewhere = g
                    .fn_name_pkgs
                    .get(&req.name)
                    .into_iter()
                    .flatten()
                    .any(|&p| {
                        g.overloads
                            .named(&key(p, &req.name))
                            .iter()
                            .any(|(h, _)| h.is_some() && *h == head)
                    });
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
        let want: Vec<Ty> = req
            .sig
            .params
            .iter()
            .map(|p| p.ty.subst(&self_arg))
            .collect();
        let want_ret = req.sig.ret.subst(&self_arg);
        let same_marks = sig.params.iter().map(|p| p.is_mut).eq(req
            .sig
            .params
            .iter()
            .map(|p| p.is_mut));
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
