//! Expressions: literals, operators, `==` as `eq`, `print`, enum
//! constructors and struct literals.

use super::*;

impl<'a> FnCx<'a> {
    /// Lowers an expression to a value. `hint` is the type the context requires.
    pub(super) fn expr(
        &mut self,
        e: &Expr,
        hint: Option<&Ty>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let (op, ty) = self.expr_inner(e, hint, out);
        // A function lent for a call points at variables of the function
        // that made it, so it must not outlive the call.
        if let Ty::Fn(f) = &ty
            && !f.escaping
        {
            self.err(
                e.span,
                "this function is lent for the call and can only be called or passed on; declare the parameter `escaping fn(...)` to store or return it",
            );
            return bad();
        }
        (op, ty)
    }

    pub(super) fn expr_inner(
        &mut self,
        e: &Expr,
        hint: Option<&Ty>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        match &e.kind {
            // A closure written anywhere but as an argument is one that can be stored.
            ExprKind::Closure { params, ret, body } => {
                let want = match hint {
                    Some(Ty::Fn(f)) => Some(f.clone()),
                    _ => None,
                };
                self.closure(
                    e,
                    params,
                    ret.as_ref(),
                    body,
                    want.as_deref(),
                    true,
                    &mut Vec::new(),
                    out,
                )
            }
            ExprKind::Int(v) => self.int_literal(*v as i128, hint, e.span),
            // A character is a byte: it takes an integer type from the
            // context, and is a `u8` otherwise, never a float.
            ExprKind::Char(v) => {
                let hint = match hint {
                    Some(t @ Ty::Int(_)) => t,
                    _ => &Ty::Int(IntTy::U8),
                };
                self.int_literal(*v as i128, Some(hint), e.span)
            }
            ExprKind::Float(v) => {
                let ft = match hint {
                    Some(Ty::Float(ft)) => *ft,
                    _ => FloatTy::F64,
                };
                (Operand::Float(*v, ft), Ty::Float(ft))
            }
            ExprKind::Bool(b) => (Operand::Bool(*b), Ty::Bool),
            ExprKind::Str(text) => (
                self.temp(out, Ty::Str, Rvalue::Str(text.clone()), e.span),
                Ty::Str,
            ),
            ExprKind::Field(base, variant) if self.enum_named(base).is_some() => {
                let eid = self.enum_named(base).unwrap();
                self.variant(eid, variant, &[], hint, e.span, out)
            }
            ExprKind::Name(n)
                if !self.visible(n) && self.g.find(&self.g.const_ids, e.span, n).is_some() =>
            {
                self.const_operand(n, e.span)
            }
            ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Index(..) => {
                let Some(pi) = self.lower_place(e, false, out) else {
                    return bad();
                };
                self.read(pi, e.span, out)
            }
            ExprKind::MapLit(entries) => self.map_literal(entries, hint, e.span, out),
            ExprKind::Unary(UnOp::Neg, inner) => {
                if let ExprKind::Int(v) = inner.kind {
                    return self.int_literal(-(v as i128), hint, e.span);
                }
                let (op, ty) = self.expr(inner, hint, out);
                match ty {
                    Ty::Int(t) if t.signed() => (
                        self.temp(out, ty.clone(), Rvalue::Neg(op, ty.clone()), e.span),
                        ty,
                    ),
                    Ty::Float(_) => (
                        self.temp(out, ty.clone(), Rvalue::Neg(op, ty.clone()), e.span),
                        ty,
                    ),
                    Ty::Error => bad(),
                    _ => {
                        let msg = format!("cannot negate a value of type `{}`", self.name(&ty));
                        self.err(e.span, msg);
                        bad()
                    }
                }
            }
            // `!` negates a `bool`, or flips the bits of an integer.
            ExprKind::Unary(UnOp::Not, inner) => {
                let hint = match hint {
                    Some(t @ Ty::Int(_)) => t,
                    _ => &Ty::Bool,
                };
                let (op, ty) = self.expr(inner, Some(hint), out);
                match ty {
                    Ty::Bool | Ty::Int(_) => {
                        (self.temp(out, ty.clone(), Rvalue::Not(op), e.span), ty)
                    }
                    Ty::Error => bad(),
                    _ => {
                        let msg = format!(
                            "`!` needs a `bool` or an integer, found `{}`",
                            self.name(&ty)
                        );
                        self.err(inner.span, msg);
                        bad()
                    }
                }
            }
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), lhs, rhs) => {
                // Short-circuit: the right side runs only when the left side does not decide.
                let (l, lty) = self.expr(lhs, Some(&Ty::Bool), out);
                self.expect(&lty, &Ty::Bool, lhs.span);
                let result = self.new_local(None, Ty::Bool, None);
                self.push(out, e.span, ir::StmtKind::Let(result, Rvalue::Use(l)));
                let mut rest = Vec::new();
                let (r, rty) = self.expr(rhs, Some(&Ty::Bool), &mut rest);
                self.expect(&rty, &Ty::Bool, rhs.span);
                let place = Place {
                    local: result,
                    proj: Vec::new(),
                };
                self.push(&mut rest, e.span, ir::StmtKind::Assign(place, r));
                let kind = if *op == BinOp::And {
                    ir::StmtKind::If(Operand::Local(result), rest, Vec::new())
                } else {
                    ir::StmtKind::If(Operand::Local(result), Vec::new(), rest)
                };
                self.push(out, e.span, kind);
                (Operand::Local(result), Ty::Bool)
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let hint = if op.is_arithmetic() || op.is_bitwise() {
                    hint
                } else {
                    None
                };
                let ((l, lty), (r, rty)) = self.pair(lhs, rhs, hint, out);
                self.bin_result(*op, l, &lty, r, &rty, e.span, out)
            }
            ExprKind::Cast(inner, ty) => {
                let to = self.resolve(ty);
                // Only bytes convert to a `String`, so a `[...]` literal is taken as bytes.
                let bytes = Ty::bytes();
                let usize_ty = Ty::Int(IntTy::Usize);
                let hint = match &to {
                    Ty::Str => Some(&bytes),
                    // An address is a `usize`.
                    Ty::Ptr(_) => Some(&usize_ty),
                    _ => None,
                };
                let (op, from) = self.expr(inner, hint, out);
                if from == Ty::Error || to == Ty::Error {
                    bad()
                } else if (from == Ty::Str && to == bytes) || (from == bytes && to == Ty::Str) {
                    // Both share one representation, so the buffer is handed
                    // over or shared, never copied.
                    if to == Ty::Str {
                        self.push(out, e.span, ir::StmtKind::CheckUtf8(op.clone()));
                    }
                    (self.temp(out, to.clone(), Rvalue::Use(op), e.span), to)
                } else if matches!(from, Ty::Ptr(_)) || matches!(to, Ty::Ptr(_)) {
                    let address = |t: &Ty| matches!(t, Ty::Int(IntTy::Usize | IntTy::U64));
                    let to_address = matches!(from, Ty::Ptr(_)) && address(&to);
                    let fits = to_address
                        || (matches!(from, Ty::Ptr(_)) && matches!(to, Ty::Ptr(_)))
                        || (address(&from) && matches!(to, Ty::Ptr(_)));
                    if !fits {
                        let msg = format!(
                            "a pointer converts only to another `ptr`, or to and from a `usize` or `u64`, not `{}` to `{}`",
                            self.name(&from),
                            self.name(&to)
                        );
                        self.err(e.span, msg);
                        return bad();
                    }
                    // Reading an address is safe; making a pointer is not.
                    if !to_address {
                        self.require_unsafe(e.span, "making a pointer from another value");
                    }
                    if from == to {
                        return (op, to);
                    }
                    let rv = Rvalue::Cast {
                        value: op,
                        from,
                        to: to.clone(),
                    };
                    (self.temp(out, to.clone(), rv, e.span), to)
                } else if !from.is_numeric() || !to.is_numeric() {
                    let msg = format!(
                        "cannot convert `{}` to `{}`",
                        self.name(&from),
                        self.name(&to)
                    );
                    self.err(e.span, msg);
                    bad()
                } else if from == to {
                    (op, to)
                } else {
                    let rv = Rvalue::Cast {
                        value: op,
                        from,
                        to: to.clone(),
                    };
                    (self.temp(out, to.clone(), rv, e.span), to)
                }
            }
            ExprKind::If { cond, then, els } => self.if_value(cond, then, els, hint, e.span, out),
            ExprKind::Try(inner) => self.try_expr(inner, e.span, out),
            ExprKind::Unsafe(b) => {
                let mut target = ValueTarget {
                    hint: hint.cloned(),
                    result: None,
                };
                self.unsafe_depth += 1;
                let mut body = Vec::new();
                self.value_block(b, &mut target, &mut body);
                self.unsafe_depth -= 1;
                let stmt = ir::Stmt {
                    kind: ir::StmtKind::Block(body),
                    line: self.g.sm.loc(e.span.start),
                };
                self.finish_value(target, stmt, e.span, out)
            }
            ExprKind::Match {
                scrutinee,
                is_mut,
                arms,
            } => {
                let mut target = ValueTarget {
                    hint: hint.cloned(),
                    result: None,
                };
                let before = out.len();
                self.match_stmt(scrutinee, *is_mut, arms, Some(&mut target), e.span, out);
                if out.len() == before {
                    return bad();
                }
                // The result is declared just before the `match` gives it a value.
                let switch = out.pop().unwrap();
                self.finish_value(target, switch, e.span, out)
            }
            ExprKind::Call { callee, args } => {
                if callee.name == "print" {
                    return self.print(args, e.span, out);
                }
                self.call(callee, None, args, hint, e.span, out)
            }
            ExprKind::MethodCall { recv, name, args } => {
                if let Some(eid) = self.enum_named(recv) {
                    return self.variant(eid, name, args, hint, e.span, out);
                }
                self.call(name, Some(recv), args, hint, e.span, out)
            }
            ExprKind::StructLit { name, fields } => {
                self.struct_literal(name, fields, hint, e.span, out)
            }
            ExprKind::ArrayLit(elems) => {
                // The required type decides between a fixed array and a `Vec`.
                let (elem_hint, as_vec) = match hint {
                    Some(Ty::Array(elem, _)) => (Some((**elem).clone()), false),
                    Some(Ty::Vec(elem)) => (Some((**elem).clone()), true),
                    _ => (None, true),
                };
                let Some((first, rest)) = elems.split_first() else {
                    if let Some(map @ Ty::Map(..)) = hint
                        && !map.has_error()
                    {
                        return (
                            self.temp(out, map.clone(), Rvalue::MapNew(Vec::new()), e.span),
                            map.clone(),
                        );
                    }
                    return match elem_hint {
                        Some(elem) if as_vec && !elem.has_error() => {
                            let ty = Ty::Vec(Rc::new(elem));
                            (
                                self.temp(out, ty.clone(), Rvalue::VecNew(Vec::new()), e.span),
                                ty,
                            )
                        }
                        _ => {
                            self.err(
                                e.span,
                                "cannot tell what type this empty `[]` is; give it one, for example `let v: Vec<i32> = []`",
                            );
                            bad()
                        }
                    };
                };
                let (op, elem_ty) = self.expr(first, elem_hint.as_ref(), out);
                let mut ops =
                    vec![self.pin(op, &elem_ty, rest.iter().any(has_call), first.span, out)];
                for (i, elem) in rest.iter().enumerate() {
                    let (op, ty) = self.expr(elem, Some(&elem_ty), out);
                    self.expect(&ty, &elem_ty, elem.span);
                    ops.push(self.pin(op, &ty, rest[i + 1..].iter().any(has_call), elem.span, out));
                }
                if as_vec {
                    self.array_value(elem_ty, None, Rvalue::VecNew(ops), e.span, out)
                } else {
                    self.array_value(
                        elem_ty,
                        Some(elems.len() as u64),
                        Rvalue::Array(ops),
                        e.span,
                        out,
                    )
                }
            }
            ExprKind::ArrayRepeat(value, len) => {
                let (elem_hint, as_vec) = match hint {
                    Some(Ty::Array(elem, _)) => (Some((**elem).clone()), false),
                    Some(Ty::Vec(elem)) => (Some((**elem).clone()), true),
                    _ => (None, true),
                };
                let Some(len) = const_len(self.g, len, self.diags) else {
                    return bad();
                };
                if len == 0 && !as_vec {
                    self.err(e.span, "zero-length arrays are not supported yet");
                    return bad();
                }
                let (op, elem_ty) = self.expr(value, elem_hint.as_ref(), out);
                if as_vec {
                    self.array_value(elem_ty, None, Rvalue::VecRepeat(op, len), e.span, out)
                } else {
                    self.array_value(elem_ty, Some(len), Rvalue::Repeat(op, len), e.span, out)
                }
            }
        }
    }

    /// `[k: v, ...]` is always a `Map`. The required type, or else the first
    /// entry, gives the types of the keys and values.
    pub(super) fn map_literal(
        &mut self,
        entries: &[(Expr, Expr)],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let mut hints = match hint {
            Some(Ty::Map(key, value)) => (Some((**key).clone()), Some((**value).clone())),
            _ => (None, None),
        };
        let mut types: Option<(Ty, Ty)> = None;
        let mut pairs = Vec::new();
        for (i, (key, value)) in entries.iter().enumerate() {
            let rest_calls = entries[i + 1..]
                .iter()
                .any(|(k, v)| has_call(k) || has_call(v));
            let (k, kty) = self.expr(key, hints.0.as_ref(), out);
            let k = self.pin(k, &kty, rest_calls || has_call(value), key.span, out);
            let (v, vty) = self.expr(value, hints.1.as_ref(), out);
            let v = self.pin(v, &vty, rest_calls, value.span, out);
            match &types {
                Some((first_key, first_value)) => {
                    self.expect(&kty, first_key, key.span);
                    self.expect(&vty, first_value, value.span);
                }
                None => {
                    hints = (Some(kty.clone()), Some(vty.clone()));
                    types = Some((kty, vty));
                }
            }
            pairs.push((k, v));
        }
        let (key_ty, value_ty) = types.expect("a map literal has an entry");
        if key_ty == Ty::Error || value_ty == Ty::Error {
            return bad();
        }
        if key_ty == Ty::Unit || value_ty == Ty::Unit {
            self.err(
                span,
                "map keys and values must be values, but this call returns no value",
            );
            return bad();
        }
        if !self.map_key(&key_ty, entries[0].0.span) {
            return bad();
        }
        let ty = Ty::Map(Rc::new(key_ty), Rc::new(value_ty));
        (self.temp(out, ty.clone(), Rvalue::MapNew(pairs), span), ty)
    }

    /// The value of an array literal: a fixed array of `len` elements, or a
    /// `Vec` when `len` is `None`.
    pub(super) fn array_value(
        &mut self,
        elem: Ty,
        len: Option<u64>,
        rv: Rvalue,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        match elem {
            Ty::Error => bad(),
            Ty::Unit => {
                self.err(
                    span,
                    "array elements must be values, but this call returns no value",
                );
                bad()
            }
            _ => {
                let ty = match len {
                    Some(len) => Ty::Array(Rc::new(elem), len),
                    None => Ty::Vec(Rc::new(elem)),
                };
                (self.temp(out, ty.clone(), rv, span), ty)
            }
        }
    }

    pub(super) fn int_literal(&mut self, v: i128, hint: Option<&Ty>, span: Span) -> (Operand, Ty) {
        let t = match hint {
            Some(Ty::Float(ft)) => return (Operand::Float(v as f64, *ft), Ty::Float(*ft)),
            Some(Ty::Int(t)) => *t,
            _ => IntTy::I64,
        };
        if v < t.min() || v > t.max() {
            self.err(
                span,
                format!("literal `{v}` does not fit in `{}`", t.name()),
            );
        }
        (Operand::Int(v, t), Ty::Int(t))
    }

    /// Lowers two operands that must have the same type. A literal on either
    /// side takes the type of the other side.
    pub(super) fn pair(
        &mut self,
        lhs: &Expr,
        rhs: &Expr,
        hint: Option<&Ty>,
        out: &mut Vec<ir::Stmt>,
    ) -> ((Operand, Ty), (Operand, Ty)) {
        let or_hint = |ty: &Ty| {
            if *ty == Ty::Error {
                hint.cloned()
            } else {
                Some(ty.clone())
            }
        };
        if is_untyped(lhs) && !is_untyped(rhs) {
            // Type the right side first, but keep its code after the left side's.
            let mut rhs_ir = Vec::new();
            let r = self.expr(rhs, hint, &mut rhs_ir);
            let l = self.expr(lhs, or_hint(&r.1).as_ref(), out);
            out.append(&mut rhs_ir);
            (l, r)
        } else {
            let (l, lty) = self.expr(lhs, hint, out);
            let l = self.pin(l, &lty, has_call(rhs), lhs.span, out);
            let r = self.expr(rhs, or_hint(&lty).as_ref(), out);
            ((l, lty), r)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn bin_result(
        &mut self,
        op: BinOp,
        l: Operand,
        lty: &Ty,
        r: Operand,
        rty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        if *lty == Ty::Error || *rty == Ty::Error {
            return bad();
        }
        if lty != rty {
            let msg = format!(
                "`{}` needs operands of the same type, found `{}` and `{}`",
                op.symbol(),
                self.name(lty),
                self.name(rty)
            );
            self.err(span, msg);
            return bad();
        }
        let compared_here = lty.is_numeric() || matches!(lty, Ty::Bool | Ty::Str);
        if matches!(op, BinOp::Eq | BinOp::Ne) && !compared_here {
            return self.eq_call(op, l, r, lty, span, out);
        }
        if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) && !lty.is_numeric() {
            return self.compare_call(op, l, r, lty, span, out);
        }
        let ok = match op {
            BinOp::Rem => matches!(lty, Ty::Int(_)),
            _ if op.is_bitwise() => matches!(lty, Ty::Int(_)),
            BinOp::Eq | BinOp::Ne => lty.is_numeric() || matches!(lty, Ty::Bool | Ty::Str),
            BinOp::Add => lty.is_numeric() || *lty == Ty::Str,
            _ => lty.is_numeric(),
        };
        if !ok {
            let msg = format!(
                "`{}` cannot be applied to `{}`",
                op.symbol(),
                self.name(lty)
            );
            self.err(span, msg);
            return bad();
        }
        // A shift by a constant that is out of range is caught here, where
        // it can be reported, rather than when the program runs.
        if let (BinOp::Shl | BinOp::Shr, Ty::Int(t), Operand::Int(n, _)) = (op, lty, &r)
            && (*n < 0 || *n >= i128::from(t.bits()))
        {
            let article = if t.signed() { "an" } else { "a" };
            let msg = format!(
                "a shift of {article} `{}` must be by 0 to {} bits",
                t.name(),
                t.bits() - 1
            );
            self.err(span, msg);
            return bad();
        }
        if op == BinOp::Add && *lty == Ty::Str {
            // A new string that starts as the left side. The append copies
            // the buffer, unless this was the left side's last use.
            let joined = self.temp(out, Ty::Str, Rvalue::Use(l), span);
            let Operand::Local(local) = joined else {
                unreachable!()
            };
            self.push(
                out,
                span,
                ir::StmtKind::Append(
                    Place {
                        local,
                        proj: Vec::new(),
                    },
                    r,
                ),
            );
            return (joined, Ty::Str);
        }
        let result = if op.is_comparison() {
            Ty::Bool
        } else {
            lty.clone()
        };
        (
            self.temp(
                out,
                result.clone(),
                Rvalue::Bin(op, l, r, lty.clone()),
                span,
            ),
            result,
        )
    }

    pub(super) fn print(
        &mut self,
        args: &[Arg],
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let [arg] = args else {
            self.err(span, "`print` takes one argument");
            return bad();
        };
        let (op, ty) = self.expr(&arg.expr, None, out);
        match ty {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str => {
                self.push(out, span, ir::StmtKind::Print(op, ty));
            }
            Ty::Error => {}
            _ => {
                let msg = format!(
                    "`print` takes a number, a bool or a `String`, found `{}`",
                    self.name(&ty)
                );
                self.err(arg.expr.span, msg);
            }
        }
        (Operand::Bool(false), Ty::Unit)
    }

    /// The variable an expression is a place inside, if it is one.
    pub(super) fn root_var(&mut self, e: &Expr) -> Option<LocalId> {
        match &e.kind {
            ExprKind::Name(n) => self.lookup(n),
            ExprKind::Field(base, _) | ExprKind::Index(base, ..) => self.root_var(base),
            _ => None,
        }
    }

    /// `a == b` means `eq(a, b)`, and `a != b` means `!eq(a, b)`. For a type
    /// the compiler does not compare itself, this is the call.
    pub(super) fn eq_call(
        &mut self,
        op: BinOp,
        l: Operand,
        r: Operand,
        ty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let Some(equal) = self.operator_call(op, "eq", Ty::Bool, l, r, ty, span, out) else {
            return bad();
        };
        if op == BinOp::Ne {
            (self.temp(out, Ty::Bool, Rvalue::Not(equal), span), Ty::Bool)
        } else {
            (equal, Ty::Bool)
        }
    }

    /// `a < b` means `compare(a, b) == Order.Less`, and `<=`, `>` and `>=`
    /// likewise, for a type that is not a number.
    pub(super) fn compare_call(
        &mut self,
        op: BinOp,
        l: Operand,
        r: Operand,
        ty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let order = Ty::Enum(self.g.order, Vec::new());
        let Some(result) = self.operator_call(op, "compare", order.clone(), l, r, ty, span, out)
        else {
            return bad();
        };
        let Operand::Local(local) = result else {
            unreachable!("a temporary is a local")
        };
        let place = Place {
            local,
            proj: Vec::new(),
        };
        let tag = self.temp(out, Ty::Int(IntTy::U32), Rvalue::Tag(place), span);
        // The variants are `Less`, `Equal` and `Greater`, in that order.
        let (test, variant) = match op {
            BinOp::Lt => (BinOp::Eq, 0),
            BinOp::Le => (BinOp::Ne, 2),
            BinOp::Gt => (BinOp::Eq, 2),
            _ => (BinOp::Ne, 0),
        };
        let rv = Rvalue::Bin(
            test,
            tag,
            Operand::Int(variant, IntTy::U32),
            Ty::Int(IntTy::U32),
        );
        (self.temp(out, Ty::Bool, rv, span), Ty::Bool)
    }

    /// The call to the function `name` that an operator on `ty` means:
    /// `eq` for `==` and `compare` for `<`. Reports why there is none.
    #[allow(clippy::too_many_arguments)]
    fn operator_call(
        &mut self,
        op: BinOp,
        name: &str,
        ret: Ty,
        l: Operand,
        r: Operand,
        ty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<Operand> {
        let g = self.g;
        let shown = self.name(ty);
        let shown_ret = self.name(&ret);
        let wanted = format!("fn {name}(a: {shown}, b: {shown}): {shown_ret}");
        let want = vec![ty.clone(), ty.clone()];
        let args = vec![ir::Arg::Value(l), ir::Arg::Value(r)];
        let required = |args| Rvalue::Required {
            name: name.to_string(),
            params: want.clone(),
            ret: ret.clone(),
            args,
        };
        let rv = match find_fn(g, self.bounds, name, ty, Reach::Bound) {
            Some(Found::Required(req)) => {
                let self_arg = [ty.clone()];
                let params = &req.sig.params;
                let fits = params.len() == 2
                    && params
                        .iter()
                        .all(|p| !p.is_mut && p.ty.subst(&self_arg) == *ty)
                    && req.sig.ret == ret;
                fits.then(|| required(args))
            }
            Some(Found::Func(fid)) => {
                let sig = &g.sigs[fid];
                let type_args = instantiate(
                    sig.type_params.len(),
                    sig.params.iter().map(|p| &p.ty),
                    &sig.ret,
                    &want,
                    &ret,
                )
                .filter(|_| sig.params.iter().all(|p| !p.is_mut));
                type_args.map(|type_args| {
                    self.check_bounds(sig, &type_args, span);
                    Rvalue::Call(fid, type_args, args)
                })
            }
            Some(Found::Derived) => {
                let (trait_id, _) = derived_req(g, name);
                let mut open = vec![(ty.clone(), trait_id)];
                if let Err(why) = derivable(g, self.bounds, name, ty, &mut open) {
                    self.err(
                        span,
                        format!("`{}` cannot be applied to `{shown}`: {why}", op.symbol()),
                    );
                    return None;
                }
                Some(required(args))
            }
            None => {
                let fix = if matches!(ty, Ty::Param(..)) {
                    let bound = if name == "eq" { "Eq" } else { "Ord" };
                    format!(
                        "give `{shown}` a bound that requires `{name}`, such as `{shown}: {bound}`"
                    )
                } else if !ty.is_declared() {
                    // A program cannot give a built-in type a function the
                    // compiler calls.
                    format!("it has no `{name}`")
                } else {
                    format!("define `{wanted}` to allow it")
                };
                self.err(
                    span,
                    format!("`{}` cannot be applied to `{shown}`; {fix}", op.symbol()),
                );
                return None;
            }
        };
        let Some(rv) = rv else {
            let msg = format!(
                "`{}` needs `{wanted}`, but the `{name}` for `{shown}` has a different signature",
                op.symbol()
            );
            self.err(span, msg);
            return None;
        };
        Some(self.temp(out, ret, rv, span))
    }

    /// The value for a field or payload: in a new box of its own if the
    /// type keeps that field in one.
    pub(super) fn box_field(
        &mut self,
        op: Operand,
        ty: &Ty,
        boxed: bool,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Operand {
        if !boxed || *ty == Ty::Error {
            return op;
        }
        let rc = Ty::Rc(Rc::new(ty.clone()));
        self.temp(out, rc, Rvalue::RcNew(op), span)
    }

    /// Whether the expression is a struct literal or an enum constructor.
    pub(super) fn is_literal(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::StructLit { .. } => true,
            ExprKind::MethodCall { recv, .. } => self.enum_named(recv).is_some(),
            _ => false,
        }
    }

    /// The diagnostic for a new value of a type with a `drop` made anywhere
    /// but as the argument of `shared(...)`. A value that only holds one is
    /// reported where it is kept.
    pub(super) fn check_new_value(&mut self, ty: &Ty, boxed: bool, span: Span) {
        if self.g.has_drop(ty) && !boxed {
            let name = self.name(ty);
            let msg = format!(
                "`{name}` has a `drop`, which runs only for a value in a `Shared` box, so a new one is made in one: `shared({name} {{ ... }})`"
            );
            self.err(span, msg);
        }
    }

    pub(super) fn variant(
        &mut self,
        eid: usize,
        name: &Ident,
        args: &[Arg],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let boxed = std::mem::take(&mut self.into_shared);
        let def = &g.tt.enums[eid];
        let Some(idx) = def.variants.iter().position(|v| v.name == name.name) else {
            self.err(
                name.span,
                format!("enum `{}` has no variant `{}`", def.name, name.name),
            );
            return bad();
        };
        let payload = &def.variants[idx].payload;
        if args.len() != payload.len() {
            let msg = format!(
                "`{}.{}` holds {} value(s), but {} were given",
                def.name,
                name.name,
                payload.len(),
                args.len()
            );
            self.err(span, msg);
            return bad();
        }
        let mut inf = Infer::new(
            def.params.len(),
            &Ty::Enum(eid, own_params(&def.params)),
            hint,
        );
        let mut ops = Vec::new();
        for (i, (arg, ty)) in args.iter().zip(payload).enumerate() {
            if arg.is_mut {
                self.err(
                    arg.expr.span,
                    "a variant stores a copy of its value; remove `mut`",
                );
            }
            let (ty, boxed) = boxed_field(ty);
            let (op, got) = self.expr(&arg.expr, Some(&inf.hint(ty)), out);
            self.unify(&mut inf, ty, &got, arg.expr.span);
            let later_calls = args[i + 1..].iter().any(|a| has_call(&a.expr));
            let op = self.pin(op, &got, later_calls, arg.expr.span, out);
            ops.push(self.box_field(op, &got, boxed, arg.expr.span, out));
        }
        let what = format!("{}.{}", def.name, name.name);
        let Some(type_args) = self.type_args(inf, &def.params, &what, span) else {
            return bad();
        };
        let ty = Ty::Enum(eid, type_args);
        self.check_new_value(&ty, boxed, span);
        (
            self.temp(out, ty.clone(), Rvalue::Variant(idx, ops), span),
            ty,
        )
    }

    /// `try e` on a `Result` or `Option`: the value of an `Ok` or `Some`, or
    /// else a return of the `Err`, or of `None`, from the function. The
    /// function returns the same kind of enum, and for a `Result` the same
    /// error type: there is no conversion.
    fn try_expr(&mut self, inner: &Expr, span: Span, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        let g = self.g;
        let (op, ty) = self.expr(inner, None, out);
        if ty == Ty::Error {
            return bad();
        }
        let enum_named = |name: &str| match g.types.get(name) {
            Some(TypeDef::Enum(id)) => *id,
            _ => panic!("the prelude must declare `{name}`"),
        };
        let (option, result) = (enum_named("Option"), enum_named("Result"));
        let (eid, args) = match &ty {
            Ty::Enum(eid, args) if *eid == option || *eid == result => (*eid, args.clone()),
            _ => {
                let msg = format!(
                    "`try` needs a `Result` or an `Option`, found `{}`",
                    self.name(&ty)
                );
                self.err(inner.span, msg);
                return bad();
            }
        };
        let is_result = eid == result;
        let variant = |name: &str| {
            g.tt.enums[eid]
                .variants
                .iter()
                .position(|v| v.name == name)
                .unwrap()
        };
        let (ok, fail) = if is_result {
            (variant("Ok"), variant("Err"))
        } else {
            (variant("Some"), variant("None"))
        };
        // What the function returns on failure: the same kind of enum, and
        // for a `Result`, the same error type.
        let ret = self.ret.clone();
        let fits = match &ret {
            _ if self.infer_ret => {
                self.err(
                    span,
                    "`try` returns from this closure, so write its return type: `fn(...): Result<T, E> { ... }`",
                );
                return bad();
            }
            Ty::Error => true,
            Ty::Enum(rid, rargs) if *rid == eid => !is_result || rargs[1] == args[1],
            _ => false,
        };
        if !fits {
            let want = if is_result {
                format!("Result<_, {}>", self.name(&args[1]))
            } else {
                "Option<_>".to_string()
            };
            let found = if ret == Ty::Unit {
                "returns nothing".to_string()
            } else {
                format!("returns `{}`", self.name(&ret))
            };
            let msg = format!(
                "`try` returns the {} from the function, which needs to return `{want}`, but it {found}",
                if is_result { "`Err`" } else { "`None`" },
            );
            self.err(span, msg);
            return bad();
        }
        let Some(mut pi) = self.temp_place(op, ty, inner.span, out) else {
            return bad();
        };
        unbox(&mut pi);
        let (place, ty) = (pi.place, pi.ty);
        let Ty::Enum(_, args) = &ty else {
            unreachable!()
        };
        // Reads the payload of a variant of the value, looking through a box.
        let payload = |this: &mut Self, variant: usize, out: &mut Vec<ir::Stmt>| {
            let mut src = place.clone();
            src.proj.push(Proj::Payload { variant, field: 0 });
            let ty = match g.tt.enums[eid].variants[variant].payload[0].subst(args) {
                Ty::Rc(inner) => {
                    src.proj.push(Proj::Deref);
                    (*inner).clone()
                }
                ty => ty,
            };
            let op = this.temp(out, ty.clone(), Rvalue::Read(src), span);
            (op, ty)
        };
        let tag_ty = Ty::Int(IntTy::U32);
        let tag = self.temp(out, tag_ty.clone(), Rvalue::Tag(place.clone()), span);
        let differs = self.temp(
            out,
            Ty::Bool,
            Rvalue::Bin(BinOp::Ne, tag, Operand::Int(ok as i128, IntTy::U32), tag_ty),
            span,
        );
        let mut leave = Vec::new();
        if ret != Ty::Error {
            let ops = if is_result {
                let (err, err_ty) = payload(self, fail, &mut leave);
                let Ty::Enum(_, rargs) = &ret else {
                    unreachable!()
                };
                let (_, boxed) =
                    boxed_field(&g.tt.enums[eid].variants[fail].payload[0].subst(rargs));
                vec![self.box_field(err, &err_ty, boxed, span, &mut leave)]
            } else {
                Vec::new()
            };
            let value = self.temp(&mut leave, ret.clone(), Rvalue::Variant(fail, ops), span);
            self.push(&mut leave, span, ir::StmtKind::Return(Some(value)));
        }
        self.push(out, span, ir::StmtKind::If(differs, leave, Vec::new()));
        payload(self, ok, out)
    }

    pub(super) fn struct_literal(
        &mut self,
        name: &Ident,
        fields: &[(Ident, Expr)],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let boxed = std::mem::take(&mut self.into_shared);
        let Some(TypeDef::Struct(sid)) = g.find(&g.types, name.span, &name.name) else {
            self.err(name.span, format!("unknown struct `{}`", name.name));
            return bad();
        };
        let def = &g.tt.structs[sid];
        // Only its own package can make a struct with fields others cannot see.
        if def.pkg != g.pkg_at(name.span)
            && def.pkg != PRELUDE_PKG
            && def.field_pubs.contains(&false)
        {
            self.err(
                name.span,
                format!(
                    "`{}` has fields that are not `pub`, so only package `{}` can write one as a literal",
                    def.name, g.pkgs.names[def.pkg]
                ),
            );
        }
        let mut inf = Infer::new(
            def.params.len(),
            &Ty::Struct(sid, own_params(&def.params)),
            hint,
        );
        let mut ops: Vec<Option<Operand>> = vec![None; def.fields.len()];
        for (i, (fname, value)) in fields.iter().enumerate() {
            let Some(idx) = def.fields.iter().position(|(n, _)| *n == fname.name) else {
                self.err(
                    fname.span,
                    format!("struct `{}` has no field `{}`", def.name, fname.name),
                );
                self.expr(value, None, out);
                inf.tainted = true;
                continue;
            };
            if ops[idx].is_some() {
                self.err(fname.span, format!("field `{}` is set twice", fname.name));
            }
            let (fty, boxed) = boxed_field(&def.fields[idx].1);
            let (op, got) = self.expr(value, Some(&inf.hint(fty)), out);
            self.unify(&mut inf, fty, &got, value.span);
            let later_calls = fields[i + 1..].iter().any(|(_, v)| has_call(v));
            let op = self.pin(op, &got, later_calls, value.span, out);
            ops[idx] = Some(self.box_field(op, &got, boxed, value.span, out));
        }
        let missing: Vec<String> = def
            .fields
            .iter()
            .zip(&ops)
            .filter(|(_, op)| op.is_none())
            .map(|((n, _), _)| format!("`{n}`"))
            .collect();
        if !missing.is_empty() {
            self.err(
                span,
                format!("`{}` literal is missing {}", def.name, missing.join(", ")),
            );
            return bad();
        }
        let Some(type_args) = self.type_args(inf, &def.params, &def.name, span) else {
            return bad();
        };
        let ty = Ty::Struct(sid, type_args);
        self.check_new_value(&ty, boxed, span);
        let ops = ops.into_iter().flatten().collect();
        (self.temp(out, ty.clone(), Rvalue::Struct(ops), span), ty)
    }
}
