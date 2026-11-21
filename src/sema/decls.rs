//! Declarations: the compiler's own functions, the prelude and `extern
//! fn`s, type expressions resolved to types, and the checks on recursive
//! types.

use super::*;

/// The `eq` and `hash` that the compiler supplies for numbers, `bool` and
/// `String`. A float has no `hash`: `NaN` is not equal to itself, so a float
/// cannot be looked up by its hash.
pub(super) fn builtin_funcs(g: &mut Globals) -> Vec<ir::Func> {
    use IntTy::*;
    let mut tys: Vec<Ty> = [I8, I16, I32, I64, U8, U16, U32, U64, Usize]
        .map(Ty::Int)
        .to_vec();
    tys.extend([
        Ty::Bool,
        Ty::Str,
        Ty::Float(FloatTy::F32),
        Ty::Float(FloatTy::F64),
    ]);
    let mut funcs = Vec::new();
    for ty in &tys {
        for name in ["eq", "hash"] {
            let (arity, ret, rv) = if name == "eq" {
                (
                    2,
                    Ty::Bool,
                    Rvalue::Bin(BinOp::Eq, Operand::Local(0), Operand::Local(1), ty.clone()),
                )
            } else if matches!(ty, Ty::Float(_)) {
                continue;
            } else {
                (1, Ty::Int(U64), Rvalue::Hash(Operand::Local(0), ty.clone()))
            };
            let local = |ty: &Ty| ir::Local {
                name: None,
                ty: ty.clone(),
                by_ref: false,
                guard: false,
            };
            let mut locals = vec![local(ty); arity];
            locals.push(local(&ret));
            let stmt = |kind| ir::Stmt { kind, line: 0 };
            g.overloads.add(name, ty.head(), g.sigs.len());
            g.sigs.push(Sig {
                type_params: Vec::new(),
                bounds: Vec::new(),
                params: vec![
                    ParamSig {
                        ty: ty.clone(),
                        is_mut: false
                    };
                    arity
                ],
                ret: ret.clone(),
            });
            funcs.push(ir::Func {
                name: name.to_string(),
                span: Span { start: 0, end: 0 },
                overloaded: true,
                builtin: true,
                type_params: 0,
                type_args: Vec::new(),
                params: arity,
                ret,
                locals,
                body: vec![
                    stmt(ir::StmtKind::Let(arity, rv)),
                    stmt(ir::StmtKind::Return(Some(Operand::Local(arity)))),
                ],
                map_keys: Vec::new(),
                captures: None,
                boxed: false,
                extern_sym: None,
            });
        }
    }
    funcs
}

/// The body of a function that the prelude declares without one. The
/// declaration gives the signature, and is checked and called like any other.
pub(super) fn prelude_func(g: &Globals, f: &FuncDecl, id: ir::FuncId) -> ir::Func {
    let sig = &g.sigs[id];
    let mut locals: Vec<ir::Local> = f
        .params
        .iter()
        .zip(&sig.params)
        .map(|(p, ps)| ir::Local {
            name: Some(p.name.name.clone()),
            ty: ps.ty.clone(),
            by_ref: ps.is_mut,
            guard: false,
        })
        .collect();
    let stmt = |kind| ir::Stmt { kind, line: 0 };
    let first = Place {
        local: 0,
        proj: Vec::new(),
    };
    let second = Operand::Local(1);
    let mut map_keys = Vec::new();
    let body = if f.name.name == "push" {
        vec![
            stmt(ir::StmtKind::Push(first, second)),
            stmt(ir::StmtKind::Return(None)),
        ]
    } else {
        let rv = match f.name.name.as_str() {
            "shared" => Rvalue::SharedNew(Operand::Local(0)),
            "weak" => Rvalue::WeakNew(Operand::Local(0)),
            "upgrade" => Rvalue::Upgrade(Operand::Local(0)),
            "pop" => Rvalue::Pop(first),
            "null" => Rvalue::PtrNull,
            "is_null" => Rvalue::PtrIsNull(Operand::Local(0)),
            "offset" => Rvalue::PtrOffset(Operand::Local(0), second),
            "copy_to_vec" => Rvalue::PtrToVec(Operand::Local(0), second),
            "from_cstr" => Rvalue::FromCStr(Operand::Local(0)),
            "str" => Rvalue::ToStr(Operand::Local(0), sig.params[0].ty.clone()),
            "parse_int" => Rvalue::ParseInt(Operand::Local(0)),
            "parse_float" => Rvalue::ParseFloat(Operand::Local(0)),
            "get" => Rvalue::MapGet(first, second),
            "has" => Rvalue::MapHas(first, second),
            "remove" => Rvalue::MapRemove(first, second),
            other => {
                panic!("the prelude declares `{other}`, which the compiler does not implement")
            }
        };
        // The three for a `Map` look a key up, of the type of their second parameter.
        if let (Some(Ty::Map(..)), Some(key)) =
            (sig.params.first().map(|p| &p.ty), sig.params.get(1))
        {
            map_keys.push(key.ty.clone());
        }
        let result = locals.len();
        locals.push(ir::Local {
            name: None,
            ty: sig.ret.clone(),
            by_ref: false,
            guard: false,
        });
        vec![
            stmt(ir::StmtKind::Let(result, rv)),
            stmt(ir::StmtKind::Return(Some(Operand::Local(result)))),
        ]
    };
    ir::Func {
        name: g.display(g.pkg_at(f.name.span), &f.name.name),
        span: f.name.span,
        overloaded: g.overloads.named(&g.decl_key(&f.name)).len() > 1,
        builtin: true,
        type_params: sig.type_params.len(),
        type_args: Vec::new(),
        params: f.params.len(),
        ret: sig.ret.clone(),
        locals,
        body,
        map_keys,
        captures: None,
        boxed: false,
        extern_sym: None,
    }
}

/// An `extern fn`: its parameters and no body. The C library supplies it.
pub(super) fn extern_func(g: &Globals, f: &FuncDecl, id: ir::FuncId) -> ir::Func {
    let sig = &g.sigs[id];
    let locals = f
        .params
        .iter()
        .zip(&sig.params)
        .map(|(p, ps)| ir::Local {
            name: Some(p.name.name.clone()),
            ty: ps.ty.clone(),
            // A `mut` pointer is the pointer, to more than one value.
            by_ref: ps.is_mut && !matches!(ps.ty, Ty::Ptr(_)),
            guard: false,
        })
        .collect();
    ir::Func {
        name: g.display(g.pkg_at(f.name.span), &f.name.name),
        span: f.name.span,
        overloaded: g.overloads.named(&g.decl_key(&f.name)).len() > 1,
        // Like the compiler's own functions, it is emitted only if called,
        // so a binding to a symbol the platform lacks is harmless unused.
        builtin: true,
        type_params: 0,
        type_args: Vec::new(),
        params: f.params.len(),
        ret: sig.ret.clone(),
        locals,
        body: Vec::new(),
        map_keys: Vec::new(),
        captures: None,
        boxed: false,
        extern_sym: f.extern_sym.clone(),
    }
}

/// Why a type cannot be a parameter or result of an `extern fn`, if it cannot.
/// Plain data is numbers, `bool`, and structs of plain data and fixed arrays
/// of it. A fixed array alone is not, because C passes arrays by pointer.
pub(super) fn not_plain(tt: &TypeTable, ty: &Ty, verb: &str) -> Option<String> {
    match ty {
        Ty::Unit | Ty::Error => None,
        Ty::Array(..) => Some(format!(
            "a fixed array cannot be {verb} C by value, because C passes arrays by pointer; put it in a struct"
        )),
        _ if is_plain(tt, ty) => None,
        _ => Some(format!(
            "a `{}` cannot be {verb} C: an `extern fn` takes and returns only numbers, `bool`, and structs of these",
            tt.name(ty)
        )),
    }
}

/// Plain data: laid out as in C, with no handle the compiler counts.
pub(super) fn is_plain(tt: &TypeTable, ty: &Ty) -> bool {
    match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Ptr(_) => true,
        Ty::Array(elem, _) => is_plain(tt, elem),
        // C has no struct without fields.
        Ty::Struct(id, args) => {
            let def = &tt.structs[*id];
            !def.fields.is_empty() && def.fields.iter().all(|(_, t)| is_plain(tt, &t.subst(args)))
        }
        _ => false,
    }
}

/// Whether a type can be a field of a `@packed` struct: a number or `bool`,
/// which is only ever copied in and out of the field, or an array of
/// one-byte elements, which a pointer can reach at any address.
pub(super) fn packable(ty: &Ty, top: bool) -> bool {
    match ty {
        Ty::Int(IntTy::U8 | IntTy::I8) | Ty::Bool => true,
        Ty::Int(_) | Ty::Float(_) | Ty::Ptr(_) => top,
        Ty::Array(elem, _) => packable(elem, false),
        _ => false,
    }
}

/// The `n` of an `@align(n)`, if it is a power of two no larger than a page.
pub(super) fn check_align(a: Align, diags: &mut Vec<Diag>) -> Option<u64> {
    if a.value.is_power_of_two() && a.value <= 4096 {
        Some(a.value)
    } else {
        diags.push(Diag::new(
            a.span,
            "an alignment is a power of two from 1 to 4096",
        ));
        None
    }
}

/// A head as it is named in a diagnostic.
pub(super) fn head_name(tt: &TypeTable, head: Head) -> String {
    match head {
        Head::Int(t) => t.name().to_string(),
        Head::Float(t) => t.name().to_string(),
        Head::Bool => "bool".to_string(),
        Head::Str => "String".to_string(),
        Head::Vec => "Vec".to_string(),
        Head::Map => "Map".to_string(),
        Head::Rc => "Rc".to_string(),
        Head::Shared => "Shared".to_string(),
        Head::Weak => "Weak".to_string(),
        Head::Ptr => "ptr".to_string(),
        Head::CStr => "cstr".to_string(),
        Head::Extern(id) => tt.externs[id].clone(),
        Head::Array(len) => format!("arrays of length {len}"),
        Head::Struct(id) => tt.structs[id].name.clone(),
        Head::Enum(id) => tt.enums[id].name.clone(),
    }
}

pub(super) fn type_param_names<'a>(
    params: impl Iterator<Item = &'a Ident>,
    diags: &mut Vec<Diag>,
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for p in params {
        if names.contains(&p.name) {
            diags.push(Diag::new(
                p.span,
                format!("duplicate type parameter `{}`", p.name),
            ));
        }
        names.push(p.name.clone());
    }
    names
}

/// Resolves a written type. `params` are the type parameters in scope.
pub(super) fn resolve_type(
    g: &Globals,
    params: &[String],
    t: &TypeExpr,
    diags: &mut Vec<Diag>,
) -> Ty {
    match t {
        TypeExpr::Name(id, arg_exprs) if id.name == "ptr" => {
            let [arg] = &arg_exprs[..] else {
                let msg = format!(
                    "`ptr` takes 1 type argument(s), but {} were given",
                    arg_exprs.len()
                );
                diags.push(Diag::new(id.span, msg));
                return Ty::Error;
            };
            // A C type can be named only here, behind a pointer.
            if let TypeExpr::Name(name, args) = arg
                && args.is_empty()
                && let Some(TypeDef::Extern(eid)) = g.find(&g.types, name.span, &name.name)
            {
                return Ty::Ptr(Rc::new(Ty::Extern(eid)));
            }
            let elem = resolve_type(g, params, arg, diags);
            match elem {
                Ty::Error => Ty::Error,
                // A generic function can take any pointer; going through one
                // needs `unsafe`.
                Ty::Param(..) | Ty::Ptr(_) => Ty::Ptr(Rc::new(elem)),
                _ if is_plain(&g.tt, &elem) => Ty::Ptr(Rc::new(elem)),
                _ => {
                    let msg = format!(
                        "a `ptr` points at plain data or an `extern type`, not a `{}`",
                        g.tt.name(&elem)
                    );
                    diags.push(Diag::new(arg.span(), msg));
                    Ty::Error
                }
            }
        }
        TypeExpr::Name(id, arg_exprs) => {
            let args: Vec<Ty> = arg_exprs
                .iter()
                .map(|a| resolve_type(g, params, a, diags))
                .collect();
            let (wanted, ty) = if let Some(i) = params.iter().position(|p| *p == id.name) {
                (0, Ty::Param(i, Rc::from(id.name.as_str())))
            } else if let Some(ty) = Ty::primitive(&id.name) {
                (0, ty)
            } else if id.name == "String" {
                (0, Ty::Str)
            } else if id.name == "Vec" {
                (
                    1,
                    args.first()
                        .map_or(Ty::Error, |elem| Ty::Vec(Rc::new(elem.clone()))),
                )
            } else if id.name == "Shared" {
                (
                    1,
                    args.first()
                        .map_or(Ty::Error, |inner| Ty::Shared(Rc::new(inner.clone()))),
                )
            } else if id.name == "Weak" {
                (
                    1,
                    args.first()
                        .map_or(Ty::Error, |inner| Ty::Weak(Rc::new(inner.clone()))),
                )
            } else if id.name == "cstr" {
                diags.push(Diag::new(
                    id.span,
                    "`cstr` can only be the type of an `extern fn` parameter; elsewhere, text is a `String`",
                ));
                return Ty::Error;
            } else if id.name == "Map" {
                let ty = match &args[..] {
                    [key, value] => Ty::Map(Rc::new(key.clone()), Rc::new(value.clone())),
                    _ => Ty::Error,
                };
                (2, ty)
            } else {
                match g.find(&g.types, id.span, &id.name).as_ref() {
                    Some(TypeDef::Struct(sid)) => (
                        g.tt.structs[*sid].params.len(),
                        Ty::Struct(*sid, args.clone()),
                    ),
                    Some(TypeDef::Enum(eid)) => {
                        (g.tt.enums[*eid].params.len(), Ty::Enum(*eid, args.clone()))
                    }
                    Some(TypeDef::Extern(_)) => {
                        let msg = format!(
                            "`{0}` is a C type whose size Pithy does not know, so it can only be used behind a pointer: `ptr<{0}>`",
                            id.name
                        );
                        diags.push(Diag::new(id.span, msg));
                        return Ty::Error;
                    }
                    None => {
                        let msg = if !g
                            .keys(id.span, &id.name)
                            .iter()
                            .all(|(k, _)| !g.trait_ids.contains_key(k))
                        {
                            format!("`{}` is a trait, not a type", id.name)
                        } else if id.name == "Self" {
                            "`Self` can only be used inside a trait".to_string()
                        } else {
                            format!("unknown type `{}`", id.name)
                        };
                        diags.push(Diag::new(id.span, msg));
                        return Ty::Error;
                    }
                }
            };
            if args.len() != wanted {
                let msg = format!(
                    "`{}` takes {wanted} type argument(s), but {} were given",
                    id.name,
                    args.len()
                );
                diags.push(Diag::new(id.span, msg));
                return Ty::Error;
            }
            if args.contains(&Ty::Error) {
                Ty::Error
            } else {
                ty
            }
        }
        // Outside a parameter, a function value is always one that can be stored.
        TypeExpr::Fn(..) => resolve_fn_type(g, params, t, true, diags),
        TypeExpr::Array(elem, len, span) => {
            let elem = resolve_type(g, params, elem, diags);
            let Some(len) = const_len(g, len, diags) else {
                return Ty::Error;
            };
            if len == 0 {
                diags.push(Diag::new(*span, "zero-length arrays are not supported yet"));
                return Ty::Error;
            }
            if elem == Ty::Error {
                Ty::Error
            } else {
                Ty::Array(Rc::new(elem), len)
            }
        }
    }
}

/// Resolves the type of an `extern fn` parameter, which can also be a
/// `ptr<T>` or a `cstr`.
pub(super) fn resolve_extern_param(g: &Globals, t: &TypeExpr, diags: &mut Vec<Diag>) -> Ty {
    match t {
        TypeExpr::Name(id, args) if id.name == "cstr" && args.is_empty() => Ty::CStr,
        _ => resolve_param_type(g, &[], t, diags),
    }
}

/// Resolves the type of a parameter. A function type there is a function
/// lent for the call, unless it is written `escaping fn(...)`.
pub(super) fn resolve_param_type(
    g: &Globals,
    params: &[String],
    t: &TypeExpr,
    diags: &mut Vec<Diag>,
) -> Ty {
    match t {
        TypeExpr::Fn(_, _, escaping, _) => resolve_fn_type(g, params, t, *escaping, diags),
        _ => resolve_type(g, params, t, diags),
    }
}

pub(super) fn resolve_fn_type(
    g: &Globals,
    params: &[String],
    t: &TypeExpr,
    escaping: bool,
    diags: &mut Vec<Diag>,
) -> Ty {
    let TypeExpr::Fn(fn_params, ret, _, _) = t else {
        unreachable!()
    };
    let fn_params: Vec<(Ty, bool)> = fn_params
        .iter()
        .map(|(p, is_mut)| {
            let ty = match p {
                // A closure lent to one closure could run inside another
                // closure of the same call, which may hold the same variables.
                TypeExpr::Fn(_, _, false, span) => {
                    diags.push(Diag::new(
                        *span,
                        "a function type can only take a function that is `escaping`; write `escaping fn(...)`",
                    ));
                    Ty::Error
                }
                _ => resolve_type(g, params, p, diags),
            };
            (ty, *is_mut)
        })
        .collect();
    let ret = ret
        .as_ref()
        .map_or(Ty::Unit, |t| resolve_type(g, params, t, diags));
    if ret == Ty::Error || fn_params.iter().any(|(p, _)| *p == Ty::Error) {
        return Ty::Error;
    }
    Ty::Fn(Rc::new(FnTy {
        params: fn_params,
        ret,
        escaping,
    }))
}

/// Whether the types a value of `ty` can hold, directly or through any
/// handle, keep getting larger.
pub(super) fn grows(ty: &Ty, tt: &TypeTable, seen: &mut HashSet<Ty>) -> bool {
    if ty.depth() > 32 {
        return true;
    }
    if !seen.insert(ty.clone()) {
        return false;
    }
    let parts: Vec<Ty> = match ty {
        Ty::Struct(..) | Ty::Enum(..) => tt.members(ty),
        Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) | Ty::Shared(elem) | Ty::Weak(elem) => {
            vec![(**elem).clone()]
        }
        Ty::Map(key, value) => vec![(**key).clone(), (**value).clone()],
        Ty::Fn(f) => f.parts().cloned().collect(),
        _ => Vec::new(),
    };
    parts.iter().any(|p| grows(p, tt, seen))
}

/// Whether a value of `ty` holds a value of the declared type `target`
/// inline: not through a `Vec`, a `Map`, a box or a handle. A chain of type
/// arguments that keeps producing new types counts once it is deep enough.
pub(super) fn reaches(ty: &Ty, target: TypeDef, tt: &TypeTable, depth: usize) -> bool {
    if depth > 64 {
        return true;
    }
    match (ty, target) {
        (Ty::Struct(id, _), TypeDef::Struct(t)) | (Ty::Enum(id, _), TypeDef::Enum(t))
            if *id == t =>
        {
            true
        }
        (Ty::Struct(..) | Ty::Enum(..), _) => tt
            .members(ty)
            .iter()
            .any(|m| reaches(m, target, tt, depth + 1)),
        (Ty::Array(elem, _), _) => reaches(elem, target, tt, depth + 1),
        _ => false,
    }
}
