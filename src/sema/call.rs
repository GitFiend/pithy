//! Calls: finding the function, typing the arguments, checking bounds,
//! and the exclusivity rule across arguments.

use super::*;

impl<'a> FnCx<'a> {
    /// Reports each type argument that does not satisfy a bound of its type parameter.
    pub(super) fn check_bounds(&mut self, sig: &Sig, type_args: &[Ty], span: Span) {
        for (arg, arg_bounds) in type_args.iter().zip(&sig.bounds) {
            for &bound in arg_bounds {
                if let Err(why) = satisfies(self.g, self.bounds, arg, bound, &mut Vec::new()) {
                    self.err(span, why);
                }
            }
        }
    }

    /// Lowers a call and applies the exclusivity rule to its arguments.
    /// `recv` is the receiver of `recv.f(args)`, which becomes the first argument.
    pub(super) fn call(
        &mut self,
        callee: &Ident,
        recv: Option<&Expr>,
        args: &[Arg],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let name = callee.name.as_str();
        if name == "drop" {
            self.err(
                callee.span,
                "`drop` runs by itself when the last handle to a `Shared` box goes; calling it as well would run it twice",
            );
            return bad();
        }

        // `pkg.f` is in that package. `f` is in this one or the prelude, and
        // `x.f` may also be in the package of the type of `x`.
        let here = g.pkg_at(callee.span);
        let (reach, short) = match name.split_once('.') {
            Some((alias, rest)) => (Reach::In(g.scope(callee.span).imports[alias]), rest),
            None if recv.is_some() => (Reach::Method(here), name),
            // `f(x)`, with `f` imported by name: the package's `f`.
            None => match g.named(callee.span, name) {
                Some(named) if g.fns_named(callee.span, name).is_empty() => {
                    (Reach::Named(named.pkg), named.name.name.as_str())
                }
                _ => (Reach::Plain(here), name),
            },
        };
        let fns: Vec<(Option<Head>, usize)> = match reach {
            Reach::In(pkg) | Reach::Named(pkg) => g.overloads.named(&key(pkg, short)).to_vec(),
            _ => g.fns_named(callee.span, name),
        };
        let elsewhere = matches!(reach, Reach::Method(_))
            && g.fn_name_pkgs
                .get(name)
                .is_some_and(|pkgs| pkgs.iter().any(|&p| p != here));
        let by_first_arg = fns.len() > 1 || g.required.contains(short) || elsewhere;
        // A function-typed variable of this name is what the call reaches.
        // Failing that, and any function of the name, `x.f(a)` calls the
        // function stored in field `f` of `x`.
        let later_calls = args.iter().any(|a| has_call(&a.expr));
        let mut recv = recv;
        let mut value: Option<(Place, Rc<FnTy>)> = None;
        // The receiver, when looking for a field holding a function lowered it.
        let mut lowered_recv: Option<PlaceInfo> = None;
        // The function is stored in a `Shared`, where it can replace itself.
        let mut value_shared = false;
        if let Some(local) = self.lookup(name)
            && let Ty::Fn(f) = &self.locals[local].ty
        {
            value = Some((
                Place {
                    local,
                    proj: Vec::new(),
                },
                f.clone(),
            ));
        } else if !self.visible(name)
            && let Some(id) = g.find(&g.global_ids, callee.span, name)
            && let Ty::Fn(f) = &g.globals[id].ty
        {
            // A global can be given another function while this one runs.
            let Some(pi) = self.global_place(id, callee.span, out) else {
                return bad();
            };
            value_shared = true;
            value = Some((pi.place, f.clone()));
        } else if let Some(base) = recv
            && fns.is_empty()
            && (!by_first_arg || (elsewhere && !g.required.contains(short)))
        {
            let Some(mut pi) = self.lower_place(base, later_calls, out) else {
                return bad();
            };
            let mut ty = &pi.ty;
            while let Ty::Rc(inner) = ty {
                ty = inner;
            }
            let field = match ty {
                Ty::Struct(sid, type_args) => g.tt.structs[*sid]
                    .fields
                    .iter()
                    .position(|(n, _)| n == name)
                    .and_then(
                        |idx| match g.tt.structs[*sid].fields[idx].1.subst(type_args) {
                            Ty::Fn(f) => Some((*sid, idx, f)),
                            _ => None,
                        },
                    ),
                _ => None,
            };
            if let Some((sid, idx, f)) = field {
                unbox(&mut pi);
                let def = &g.tt.structs[sid];
                if def.pkg != here && def.pkg != PRELUDE_PKG && !def.field_pubs[idx] {
                    let msg = format!(
                        "field `{name}` of `{}` is not `pub`, so only package `{}` can use it",
                        def.name, g.pkgs.names[def.pkg]
                    );
                    self.err(callee.span, msg);
                }
                pi.place.proj.push(Proj::Field(idx));
                value_shared = pi.shared;
                value = Some((pi.place, f));
                recv = None;
            } else if elsewhere {
                // A function in the package of the receiver's type may fit.
                lowered_recv = Some(pi);
            } else {
                self.err(callee.span, format!("unknown function `{name}`"));
                return bad();
            }
        }

        // `None` marks the receiver, which borrows mutably without a marker.
        let mut all: Vec<(Option<bool>, &Expr)> = Vec::new();
        if let Some(recv) = recv {
            all.push((None, recv));
        }
        all.extend(args.iter().map(|a| (Some(a.is_mut), &a.expr)));

        // The first argument, when it had to be lowered to choose the function.
        let mut first: Option<PlaceInfo> = None;
        let derived_sig: Sig;
        let local_sig: Sig;
        let (target, sig) = if let Some((mut place, f)) = value {
            // A stored function is copied first if the arguments could
            // replace it, so that the call runs the one that was there.
            if f.escaping
                && (later_calls || value_shared || f.params.iter().any(|(_, is_mut)| *is_mut))
            {
                let ty = Ty::Fn(f.clone());
                let Operand::Local(local) = self.temp(out, ty, Rvalue::Read(place), span) else {
                    unreachable!()
                };
                place = Place {
                    local,
                    proj: Vec::new(),
                };
            }
            local_sig = Sig {
                type_params: Vec::new(),
                bounds: Vec::new(),
                params: f
                    .params
                    .iter()
                    .map(|(ty, is_mut)| ParamSig {
                        ty: ty.clone(),
                        is_mut: *is_mut,
                    })
                    .collect(),
                ret: f.ret.clone(),
            };
            (Callee::Value(place), &local_sig)
        } else if let ([(_, fid)], false) = (&fns[..], by_first_arg) {
            g.check_fn_visible(callee.span, name, *fid);
            (Callee::User(*fid), &g.sigs[*fid])
        } else if !by_first_arg {
            // A plain call does not look in other packages, but may have
            // meant a function of the first argument's type.
            let there = g.fn_name_pkgs.get(name).into_iter().flatten().find(|&&p| {
                p != here
                    && g.overloads
                        .named(&key(p, name))
                        .iter()
                        .any(|(_, id)| g.pub_fns.contains(id))
            });
            let msg = match there {
                Some(&p) if !name.contains('.') => format!(
                    "unknown function `{name}`; package `{}` has one, which `x.{name}(...)` reaches through the type of `x`",
                    g.pkgs.names[p],
                ),
                _ => format!("unknown function `{name}`"),
            };
            self.err(callee.span, msg);
            return bad();
        } else {
            // Several functions share the name, or a trait requires it. The
            // type of the first argument, found without a hint, picks one.
            let Some((_, arg)) = all.first() else {
                let msg = format!(
                    "`{name}` is chosen by the type of its first argument, so it needs one"
                );
                self.err(span, msg);
                return bad();
            };
            let later_calls = all[1..].iter().any(|(_, e)| has_call(e));
            let pi = match lowered_recv.take() {
                Some(pi) => pi,
                None => match self.lower_place(arg, later_calls, out) {
                    Some(pi) => pi,
                    None => return bad(),
                },
            };
            if let Ty::Fn(_) = pi.ty {
                let msg = format!(
                    "`{name}` is chosen by the type of its first argument, which cannot be a function"
                );
                self.err(arg.span, msg);
                return bad();
            }
            let found = find_fn(g, self.bounds, short, &pi.ty, reach);
            let Some(found) = found else {
                let msg = if matches!(pi.ty, Ty::Param(..)) {
                    format!(
                        "no bound of `{}` requires a function `{name}`",
                        self.name(&pi.ty)
                    )
                } else {
                    format!(
                        "there is no function `{name}` for a first argument of type `{}`",
                        self.name(&pi.ty)
                    )
                };
                self.err(callee.span, msg);
                return bad();
            };
            let target = match found {
                Found::Func(fid) => {
                    g.check_fn_visible(callee.span, name, fid);
                    (Callee::User(fid), &g.sigs[fid])
                }
                Found::Required(req) => (Callee::Required, &req.sig),
                Found::Derived => {
                    let (trait_id, req) = derived_req(g, name);
                    let mut open = vec![(pi.ty.clone(), trait_id)];
                    if let Err(why) = derivable(g, self.bounds, name, &pi.ty, &mut open) {
                        let msg = format!("`{}` has no `{name}`: {why}", self.name(&pi.ty));
                        self.err(callee.span, msg);
                        return bad();
                    }
                    // Mono writes the function, reached like one a bound requires.
                    let self_arg = [pi.ty.clone()];
                    derived_sig = Sig {
                        type_params: Vec::new(),
                        bounds: Vec::new(),
                        params: req
                            .sig
                            .params
                            .iter()
                            .map(|p| ParamSig {
                                ty: p.ty.subst(&self_arg),
                                is_mut: false,
                            })
                            .collect(),
                        ret: req.sig.ret.subst(&self_arg),
                    };
                    (Callee::Required, &derived_sig)
                }
            };
            first = Some(pi);
            target
        };

        if all.len() != sig.params.len() {
            let msg = format!(
                "`{}` takes {} argument(s), but {} were given{}",
                callee.name,
                sig.params.len(),
                all.len(),
                if recv.is_some() {
                    " (counting the receiver)"
                } else {
                    ""
                }
            );
            self.err(span, msg);
            return bad();
        }
        // The variables the call can change: those it borrows mutably, and
        // those a closure passed to it uses. The second list can hold more
        // than the closures capture, which only costs a copy.
        let mut mut_roots: Vec<LocalId> = Vec::new();
        let mut closure_names = Vec::new();
        for ((_, arg), param) in all.iter().zip(&sig.params) {
            if param.is_mut {
                mut_roots.extend(self.root_var(arg));
            } else if let ExprKind::Closure { body, .. } = &arg.kind
                && matches!(&param.ty, Ty::Fn(f) if !f.escaping)
            {
                block_names(body, &mut closure_names);
            }
        }
        for used in closure_names {
            mut_roots.extend(self.lookup(&used));
        }
        // The variables that closures in this call capture, and its `mut` arguments.
        let mut captured: Vec<LocalId> = Vec::new();
        let mut mut_args: Vec<(LocalId, Span)> = Vec::new();

        // The types of a function value are those of this function, with
        // nothing left to infer.
        let concrete = matches!(target, Callee::Value(_));
        // `shared(...)` makes a box, which is the one place for a value of a
        // type with a `drop`.
        let new_box =
            name == "shared" && matches!(&target, Callee::User(fid) if g.boxing_fns.contains(fid));
        // Only C takes a lend: a Pithy function with a `ptr` parameter
        // takes a pointer.
        let is_extern = matches!(target, Callee::User(fid) if g.extern_fns.contains(&fid));
        let mut inf = Infer::new(sig.type_params.len(), &sig.ret, hint);
        let mut ir_args = Vec::new();
        let mut mut_paths: Vec<Path> = Vec::new();
        // The handles of the `Shared` boxes that `mut` arguments point into.
        let mut locks: Vec<(LocalId, Span)> = Vec::new();
        for (i, ((marker, arg), param)) in all.iter().zip(&sig.params).enumerate() {
            let later_calls = all[i + 1..].iter().any(|(_, e)| has_call(e));
            let lowered = if i == 0 { first.take() } else { None };
            if !param.is_mut {
                if *marker == Some(true) {
                    let msg = format!(
                        "argument {} of `{}` is not a `mut` parameter",
                        i + 1,
                        callee.name
                    );
                    self.err(arg.span, msg);
                }
                let (op, ty) = match lowered {
                    Some(pi) => self.read(pi, arg.span, out),
                    None if matches!(param.ty, Ty::Fn(_)) => {
                        let want = if concrete {
                            param.ty.clone()
                        } else {
                            inf.hint(&param.ty)
                        };
                        let (op, ty) = self.fn_arg(arg, &want, &mut captured, out);
                        if concrete {
                            self.expect(&ty, &param.ty, arg.span);
                        } else {
                            self.unify(&mut inf, &param.ty, &ty, arg.span);
                        }
                        ir_args.push(ir::Arg::Value(op));
                        continue;
                    }
                    // A literal is C text as it stands.
                    None if is_extern
                        && param.ty == Ty::CStr
                        && let ExprKind::Str(text) = &arg.kind =>
                    {
                        if text.contains('\0') {
                            self.err(
                                arg.span,
                                "C text ends at a zero byte, so a `cstr` cannot contain one",
                            );
                        }
                        let op = self.temp(out, Ty::CStr, Rvalue::CLit(text.clone()), arg.span);
                        ir_args.push(ir::Arg::Value(op));
                        continue;
                    }
                    None => {
                        let want = match &param.ty {
                            Ty::Ptr(elem) if is_extern => (**elem).clone(),
                            Ty::CStr => Ty::Str,
                            _ if concrete => param.ty.clone(),
                            _ => inf.hint(&param.ty),
                        };
                        self.into_shared = new_box;
                        let r = self.expr(arg, Some(&want), out);
                        self.into_shared = false;
                        if new_box && self.g.has_drop(&r.1) && !self.is_literal(arg) {
                            let ty = self.name(&r.1);
                            let msg = format!(
                                "a `{ty}` has a `drop`, so the value put in a new box must be new as well, written out here; a copy of one in another box would have its `drop` run twice"
                            );
                            self.err(arg.span, msg);
                        }
                        r
                    }
                };
                let lends = is_extern && matches!(param.ty, Ty::Ptr(_) | Ty::CStr);
                if lends {
                    self.check_lend(&ty, &param.ty, false, arg.span);
                } else if concrete {
                    self.expect(&ty, &param.ty, arg.span);
                } else {
                    self.unify(&mut inf, &param.ty, &ty, arg.span);
                }
                if i == 0 && recv.is_some() {
                    self.check_field_call(&ty, callee);
                }
                // An immutable argument is lent to the callee without a copy.
                // A variable that this call also borrows mutably is copied
                // first, so `push(mut v, v)` passes the value `v` had before.
                let aliased = matches!(op, Operand::Local(id) if mut_roots.contains(&id));
                let mut op = self.pin(op, &ty, later_calls || aliased, arg.span, out);
                if lends {
                    op = self.lend_operand(op, &ty, &param.ty, arg.span, out);
                }
                ir_args.push(ir::Arg::Value(op));
                continue;
            }
            if *marker == Some(false) {
                let msg = format!(
                    "argument {} of `{}` is a `mut` parameter; mark the argument with `mut`",
                    i + 1,
                    callee.name
                );
                self.err(arg.span, msg);
            }
            let Some(pi) = lowered.or_else(|| self.lower_place(arg, later_calls, out)) else {
                inf.tainted = true;
                continue;
            };
            if is_extern && matches!(param.ty, Ty::Ptr(_)) && pi.ty == param.ty {
                // A pointer is passed as it is; `mut` says that C writes
                // through it.
                let (op, _) = self.read(pi, arg.span, out);
                ir_args.push(ir::Arg::Value(op));
                continue;
            }
            self.check_writable(&pi, arg.span, "mutably borrow");
            if pi.packed {
                self.err(
                    arg.span,
                    "a field of a `@packed` struct may be misaligned, so it cannot be a `mut` argument; copy it to a variable and assign it back",
                );
            }
            if i == 0 && recv.is_some() {
                self.check_field_call(&pi.ty, callee);
            }
            if is_extern && let Ty::Ptr(_) = param.ty {
                self.check_lend(&pi.ty, &param.ty, true, arg.span);
            } else if concrete {
                self.expect(&pi.ty, &param.ty, arg.span);
            } else {
                self.unify(&mut inf, &param.ty, &pi.ty, arg.span);
            }
            if pi.var.is_some() {
                if mut_paths.iter().any(|p| overlaps(p, &pi.path)) {
                    self.err(
                        arg.span,
                        "this `mut` argument overlaps another `mut` argument of the same call",
                    );
                }
                mut_args.push((pi.path.root, arg.span));
                mut_paths.push(pi.path.clone());
            }
            if pi.shared {
                locks.push((pi.place.local, arg.span));
            }
            ir_args.push(ir::Arg::Mut(pi.place));
        }
        // A closure borrows what it captures for the length of the call.
        for (root, arg_span) in mut_args {
            if captured.contains(&root) {
                let msg = format!(
                    "this `mut` argument is borrowed by the closure passed in the same call, which uses `{}`",
                    self.locals[root].name.as_deref().unwrap_or("it")
                );
                self.err(arg_span, msg);
            }
        }

        let Some(type_args) = self.type_args(inf, &sig.type_params, &callee.name, span) else {
            return bad();
        };
        let ret = if concrete {
            sig.ret.clone()
        } else {
            sig.ret.subst(&type_args)
        };
        // A borrow starts once every argument is evaluated. Two into one
        // box trap here, even if they name different fields.
        for (handle, arg_span) in locks {
            self.locals[handle].guard = true;
            self.push(out, arg_span, ir::StmtKind::Lock(handle));
        }
        let rv = match target {
            Callee::User(fid) => {
                if g.unsafe_fns.contains(&fid) {
                    let what = format!("calling the `unsafe fn` `{name}`");
                    self.require_unsafe(span, &what);
                }
                if g.sized_ptr_fns.contains(&fid)
                    && let Some(Ty::Extern(eid)) = type_args.first()
                {
                    let msg = format!(
                        "`{name}` counts in elements, and the size of the C type `{}` is not known",
                        g.tt.externs[*eid]
                    );
                    self.err(span, msg);
                }
                self.check_bounds(sig, &type_args, span);
                if !g.boxing_fns.contains(&fid)
                    && let Some(found) = type_args.iter().find_map(|t| g.loose_drop(t))
                {
                    let msg =
                        g.loose_drop_msg(&format!("this call would have `{name}` work on"), &found);
                    self.err(span, msg);
                }
                let value = |i: usize| match &ir_args[i] {
                    ir::Arg::Value(op) => op.clone(),
                    ir::Arg::Mut(_) => unreachable!("pointer builtins borrow"),
                };
                if g.ptr_builtins.contains(&fid) {
                    match short {
                        "null" => Rvalue::PtrNull,
                        "is_null" => Rvalue::PtrIsNull(value(0)),
                        "offset" => Rvalue::PtrOffset(value(0), value(1)),
                        "copy_to_vec" => Rvalue::PtrToVec(value(0), value(1)),
                        _ => Rvalue::FromCStr(value(0)),
                    }
                } else {
                    Rvalue::Call(fid, type_args, ir_args)
                }
            }
            Callee::Value(place) => Rvalue::CallValue(place, ir_args),
            Callee::Required => Rvalue::Required {
                name: name.to_string(),
                params: sig.params.iter().map(|p| p.ty.subst(&type_args)).collect(),
                ret: ret.clone(),
                args: ir_args,
            },
        };
        if ret == Ty::Unit {
            self.push(out, span, ir::StmtKind::Eval(rv));
            (Operand::Bool(false), Ty::Unit)
        } else {
            (self.temp(out, ret.clone(), rv, span), ret)
        }
    }

    /// `x.f(a)` reached a function `f`, or a variable `f` that holds one.
    /// If `x` also has a field `f` that holds a function, which one the call
    /// reaches would change when a function is added or removed elsewhere.
    pub(super) fn check_field_call(&mut self, recv: &Ty, callee: &Ident) {
        let mut ty = recv;
        while let Ty::Rc(inner) = ty {
            ty = inner;
        }
        let Ty::Struct(sid, _) = ty else { return };
        let def = &self.g.tt.structs[*sid];
        if def
            .fields
            .iter()
            .any(|(n, t)| *n == callee.name && matches!(t, Ty::Fn(_)))
        {
            let name = &callee.name;
            let msg = format!(
                "`.{name}(...)` could call the function `{name}` or the function in field `{name}` of `{}`; write `{name}(x, ...)` for the first, or `let f = x.{name}` and then `f(...)` for the second",
                def.name
            );
            self.err(callee.span, msg);
        }
    }

    /// Lowers the argument for a function-typed parameter. `want` is the
    /// parameter's type as far as it is known. A parameter that lends takes
    /// a closure, a function-typed parameter passed on, or a stored function.
    pub(super) fn fn_arg(
        &mut self,
        arg: &Expr,
        want: &Ty,
        captured: &mut Vec<LocalId>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let Ty::Fn(want_fn) = want else {
            return self.expr(arg, Some(want), out);
        };
        if let ExprKind::Closure { params, ret, body } = &arg.kind {
            return self.closure(
                arg,
                params,
                ret.as_ref(),
                body,
                Some(want_fn),
                want_fn.escaping,
                captured,
                out,
            );
        }
        if want_fn.escaping {
            return self.expr(arg, Some(want), out);
        }
        let stored = Ty::Fn(Rc::new(FnTy {
            escaping: true,
            ..(**want_fn).clone()
        }));
        let (op, ty) = self.expr_inner(arg, Some(&stored), out);
        match ty {
            // A stored function is lent like any other argument.
            Ty::Fn(f) if f.escaping => (
                op,
                Ty::Fn(Rc::new(FnTy {
                    escaping: false,
                    ..(*f).clone()
                })),
            ),
            ty => (op, ty),
        }
    }
}
