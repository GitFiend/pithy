//! Statements: blocks, `let`, assignment, loops, `if`/`match` and their
//! use as values.

use super::*;

/// Where the branches of an `if` or `match` used as a value put it.
pub(super) struct ValueTarget {
    /// The type the context requires.
    pub(super) hint: Option<Ty>,
    /// The local that holds the value, and its type, once a branch gave one.
    pub(super) result: Option<(LocalId, Ty)>,
}

impl<'a> FnCx<'a> {
    pub(super) fn block(&mut self, b: &Block, out: &mut Vec<ir::Stmt>) {
        self.scopes.push(HashMap::new());
        for s in &b.stmts {
            self.stmt(s, out);
        }
        self.scopes.pop();
    }

    pub(super) fn stmt(&mut self, s: &Stmt, out: &mut Vec<ir::Stmt>) {
        match &s.kind {
            StmtKind::Unsafe(b) => {
                self.unsafe_depth += 1;
                let mut body = Vec::new();
                self.block(b, &mut body);
                self.unsafe_depth -= 1;
                self.push(out, s.span, ir::StmtKind::Block(body));
            }
            StmtKind::Let {
                name,
                mutable,
                ty,
                init,
            } => {
                let want = ty.as_ref().map(|t| self.resolve(t));
                let (op, got) = self.expr(init, want.as_ref(), out);
                let ty = match want {
                    Some(want) => {
                        self.expect(&got, &want, init.span);
                        want
                    }
                    None => got,
                };
                let ty = if ty == Ty::Unit {
                    self.err(init.span, "this call returns no value");
                    Ty::Error
                } else {
                    ty
                };
                let kind = if *mutable { VarKind::Var } else { VarKind::Let };
                let id = self.declare(name, ty, kind);
                self.push(out, s.span, ir::StmtKind::Let(id, Rvalue::Use(op)));
            }
            StmtKind::LetElse {
                pat,
                mutable,
                init,
                else_block,
            } => self.let_else(pat, *mutable, init, else_block, s.span, out),
            StmtKind::Assign { target, op, value } => self.assign(target, *op, value, s.span, out),
            StmtKind::Expr(e) => {
                // `try f(x)` alone checks a call for failure and drops what
                // it gave back, such as the `()` of a `Result<(), E>`.
                let call = |e: &Expr| {
                    matches!(e.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
                };
                let used = match &e.kind {
                    ExprKind::Try(inner) => call(inner),
                    _ => call(e),
                };
                if !used {
                    self.err(
                        e.span,
                        "this expression is not used; only calls can be statements",
                    );
                }
                self.expr(e, None, out);
            }
            StmtKind::If { cond, then, els } => {
                let (c, ty) = self.expr(cond, Some(&Ty::Bool), out);
                self.expect(&ty, &Ty::Bool, cond.span);
                let mut then_ir = Vec::new();
                self.block(then, &mut then_ir);
                let mut else_ir = Vec::new();
                if let Some(els) = els {
                    self.block(els, &mut else_ir);
                }
                self.push(out, s.span, ir::StmtKind::If(c, then_ir, else_ir));
            }
            StmtKind::While { cond, body } => {
                // The condition is re-evaluated at the top of each iteration.
                let mut body_ir = Vec::new();
                let (c, ty) = self.expr(cond, Some(&Ty::Bool), &mut body_ir);
                self.expect(&ty, &Ty::Bool, cond.span);
                let stop = vec![ir::Stmt {
                    kind: ir::StmtKind::Break,
                    line: self.g.sm.loc(cond.span.start),
                }];
                self.push(
                    &mut body_ir,
                    cond.span,
                    ir::StmtKind::If(c, Vec::new(), stop),
                );
                self.loop_depth += 1;
                self.block(body, &mut body_ir);
                self.loop_depth -= 1;
                self.push(out, s.span, ir::StmtKind::Loop(body_ir));
            }
            StmtKind::For {
                var,
                start,
                end,
                body,
            } => {
                let ((lo, lo_ty), (hi, hi_ty)) = self.pair(start, end, None, out);
                let ty = if !matches!(lo_ty, Ty::Int(_) | Ty::Error) {
                    let msg = format!(
                        "range bounds must be integers, found `{}`",
                        self.name(&lo_ty)
                    );
                    self.err(start.span, msg);
                    Ty::Error
                } else {
                    self.expect(&hi_ty, &lo_ty, end.span);
                    lo_ty
                };
                // The end is evaluated once, so the body cannot move it.
                let hi = self.pin(hi, &hi_ty, true, end.span, out);
                self.scopes.push(HashMap::new());
                let id = self.declare(var, ty, VarKind::LoopVar);
                let mut body_ir = Vec::new();
                self.loop_depth += 1;
                self.block(body, &mut body_ir);
                self.loop_depth -= 1;
                self.scopes.pop();
                let kind = ir::StmtKind::ForRange {
                    var: id,
                    start: lo,
                    end: hi,
                    body: body_ir,
                };
                self.push(out, s.span, kind);
            }
            StmtKind::ForEach {
                var,
                is_mut,
                iter,
                body,
            } => self.for_each(var, *is_mut, iter, body, s.span, out),
            StmtKind::ForMap {
                key,
                value,
                is_mut,
                iter,
                body,
            } => self.for_map(key, value, *is_mut, iter, body, s.span, out),
            StmtKind::Match {
                scrutinee,
                is_mut,
                arms,
            } => self.match_stmt(scrutinee, *is_mut, arms, None, s.span, out),
            StmtKind::Return(value) => {
                let ret = self.ret.clone();
                let op = match value {
                    // The first `return` of a closure with no stated return
                    // type decides it. `ret` holds what is known of it.
                    Some(e) if self.infer_ret => {
                        let (op, ty) =
                            self.expr(e, if ret == Ty::Error { None } else { Some(&ret) }, out);
                        self.infer_ret = false;
                        if ty == Ty::Unit {
                            self.err(e.span, "this call returns no value");
                            self.ret = Ty::Error;
                            None
                        } else {
                            self.ret = ty;
                            Some(op)
                        }
                    }
                    None if self.infer_ret => {
                        self.infer_ret = false;
                        self.ret = Ty::Unit;
                        None
                    }
                    Some(e) if ret == Ty::Unit => {
                        self.err(
                            e.span,
                            "this function has no return type, so it cannot return a value",
                        );
                        self.expr(e, None, out);
                        None
                    }
                    Some(e) => {
                        let (op, ty) = self.expr(e, Some(&ret), out);
                        self.expect(&ty, &ret, e.span);
                        Some(op)
                    }
                    None => {
                        if ret != Ty::Unit && ret != Ty::Error {
                            let msg =
                                format!("`return` needs a value of type `{}`", self.name(&ret));
                            self.err(s.span, msg);
                        }
                        None
                    }
                };
                self.push(out, s.span, ir::StmtKind::Return(op));
            }
            StmtKind::Break | StmtKind::Continue => {
                let is_break = matches!(s.kind, StmtKind::Break);
                if self.loop_depth == 0 {
                    let word = if is_break { "break" } else { "continue" };
                    self.err(s.span, format!("`{word}` outside of a loop"));
                }
                let kind = if is_break {
                    ir::StmtKind::Break
                } else {
                    ir::StmtKind::Continue
                };
                self.push(out, s.span, kind);
            }
        }
    }

    /// `for x of c` copies each element into `x` and borrows `c` for the body,
    /// so the body cannot change it. `for mut x of c` makes `x` the element
    /// itself and borrows `c` mutably, so the body cannot use `c` at all.
    pub(super) fn for_each(
        &mut self,
        var: &Ident,
        is_mut: bool,
        iter: &Expr,
        body: &Block,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(iter, false, out) else {
            return;
        };
        unbox(&mut pi);
        let place = self.steady(&pi, is_mut, iter.span, out);
        let usize_ty = Ty::Int(IntTy::Usize);
        let (elem, len) = match &pi.ty {
            Ty::Array(elem, len) => ((**elem).clone(), Operand::Int(*len as i128, IntTy::Usize)),
            Ty::Vec(_) | Ty::Str => {
                let elem = match &pi.ty {
                    Ty::Vec(elem) => (**elem).clone(),
                    _ => Ty::Int(IntTy::U8),
                };
                let len = self.temp(out, usize_ty.clone(), Rvalue::Len(place.clone()), iter.span);
                (elem, len)
            }
            Ty::Map(..) => {
                self.err(
                    var.span,
                    "a loop over a `Map` needs two variables: `for key, value of map`",
                );
                return;
            }
            other => {
                let msg = format!(
                    "`for` needs a `Vec`, a `String`, an array or a range, found `{}`",
                    self.name(other)
                );
                self.err(iter.span, msg);
                return;
            }
        };
        if is_mut && pi.ty == Ty::Str {
            self.err(
                iter.span,
                "cannot change the bytes of a `String` in place; convert it with `as Vec<u8>`, change that, and convert back",
            );
        } else if is_mut {
            self.check_writable(&pi, iter.span, "mutably borrow");
        }
        let borrowed = pi.var.is_some();
        if borrowed && is_mut {
            self.locked.push((pi.path.clone(), "`for mut` loop"));
        } else if borrowed {
            self.frozen.push((pi.path.clone(), "for"));
        }

        let index = self.new_local(None, usize_ty, None);
        let mut elem_place = place;
        elem_place.proj.push(Proj::Index(Operand::Local(index)));
        let mut body_ir = Vec::new();
        self.scopes.push(HashMap::new());
        if is_mut {
            let id = self.declare(var, elem, VarKind::ForMut);
            self.push(&mut body_ir, var.span, ir::StmtKind::Borrow(id, elem_place));
        } else {
            let id = self.declare(var, elem, VarKind::LoopVar);
            self.push(
                &mut body_ir,
                var.span,
                ir::StmtKind::Let(id, Rvalue::Read(elem_place)),
            );
        }
        self.loop_depth += 1;
        self.block(body, &mut body_ir);
        self.loop_depth -= 1;
        self.scopes.pop();

        if borrowed && is_mut {
            self.locked.pop();
        } else if borrowed {
            self.frozen.pop();
        }
        let start = Operand::Int(0, IntTy::Usize);
        self.push(
            out,
            span,
            ir::StmtKind::ForRange {
                var: index,
                start,
                end: len,
                body: body_ir,
            },
        );
    }

    /// `for k, v of m` visits the entries of a `Map` in no particular order,
    /// with `k` and `v` read-only copies. `for k, mut v of m` makes `v` the
    /// value in the map. The map is borrowed as in `for_each`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn for_map(
        &mut self,
        key: &Ident,
        value: &Ident,
        is_mut: bool,
        iter: &Expr,
        body: &Block,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(iter, false, out) else {
            return;
        };
        unbox(&mut pi);
        let Ty::Map(key_ty, value_ty) = &pi.ty else {
            let msg = format!(
                "a loop with two variables needs a `Map`, found `{}`",
                self.name(&pi.ty)
            );
            self.err(iter.span, msg);
            return;
        };
        let (key_ty, value_ty) = ((**key_ty).clone(), (**value_ty).clone());
        if is_mut {
            self.check_writable(&pi, iter.span, "mutably borrow");
        }
        let borrowed = pi.var.is_some();
        if borrowed && is_mut {
            self.locked.push((pi.path.clone(), "`for mut` loop"));
        } else if borrowed {
            self.frozen.push((pi.path.clone(), "for"));
        }

        // The loop goes through the slots of the table and skips the empty ones.
        let map = self.steady(&pi, is_mut, iter.span, out);
        let usize_ty = Ty::Int(IntTy::Usize);
        let slots = self.temp(
            out,
            usize_ty.clone(),
            Rvalue::MapSlots(map.clone()),
            iter.span,
        );
        let index = self.new_local(None, usize_ty, None);
        let slot = |proj: Proj| {
            let mut place = map.clone();
            place.proj.push(proj);
            place
        };
        let mut body_ir = Vec::new();
        let live = Rvalue::MapLive(map.clone(), Operand::Local(index));
        let live = self.temp(&mut body_ir, Ty::Bool, live, span);
        let skip = vec![ir::Stmt {
            kind: ir::StmtKind::Continue,
            line: self.g.sm.loc(span.start),
        }];
        self.push(&mut body_ir, span, ir::StmtKind::If(live, Vec::new(), skip));
        self.scopes.push(HashMap::new());
        if key.name != "_" {
            let id = self.declare(key, key_ty, VarKind::LoopVar);
            let read = Rvalue::Read(slot(Proj::SlotKey(Operand::Local(index))));
            self.push(&mut body_ir, key.span, ir::StmtKind::Let(id, read));
        }
        let value_place = slot(Proj::SlotValue(Operand::Local(index)));
        if value.name != "_" && is_mut {
            let id = self.declare(value, value_ty, VarKind::ForMut);
            self.push(
                &mut body_ir,
                value.span,
                ir::StmtKind::Borrow(id, value_place),
            );
        } else if value.name != "_" {
            let id = self.declare(value, value_ty, VarKind::LoopVar);
            self.push(
                &mut body_ir,
                value.span,
                ir::StmtKind::Let(id, Rvalue::Read(value_place)),
            );
        }
        self.loop_depth += 1;
        self.block(body, &mut body_ir);
        self.loop_depth -= 1;
        self.scopes.pop();

        if borrowed && is_mut {
            self.locked.pop();
        } else if borrowed {
            self.frozen.pop();
        }
        let start = Operand::Int(0, IntTy::Usize);
        self.push(
            out,
            span,
            ir::StmtKind::ForRange {
                var: index,
                start,
                end: slots,
                body: body_ir,
            },
        );
    }

    pub(super) fn assign(
        &mut self,
        target: &Expr,
        op: Option<BinOp>,
        value: &Expr,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(target, has_call(value), out) else {
            self.expr(value, None, out);
            return;
        };
        self.check_writable(&pi, target.span, "assign to");
        match op {
            None => {
                if let Some(found) = self.g.loose_drop(&pi.ty) {
                    let name = self.name(&found);
                    let msg = format!(
                        "this would replace a `{name}` without running its `drop`; change its fields, or put a new `Shared` where the handle is"
                    );
                    self.err(target.span, msg);
                    // That covers a new value on the right as well.
                    self.into_shared = true;
                }
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                self.into_shared = false;
                self.expect(&vty, &pi.ty, value.span);
                // `t.kids[0] = t` stores the value `t` had before the write began.
                let same_root = matches!(v, Operand::Local(id) if id == pi.path.root);
                let v = self.pin(v, &vty, same_root, value.span, out);
                match pi.place.proj.pop() {
                    // `m[k] = v` adds the key if the map does not have it.
                    // Storing runs the key's `hash` and `eq`, which must
                    // not reach the map through another handle.
                    Some(Proj::Key(key)) => {
                        self.lock(&pi, span, out);
                        self.push(out, span, ir::StmtKind::MapSet(pi.place, key, v))
                    }
                    Some(Proj::KeyOr(..)) => self.err(
                        target.span,
                        "the value after `else` is never used, because the assignment replaces it; remove it",
                    ),
                    last => {
                        pi.place.proj.extend(last);
                        self.push(out, span, ir::StmtKind::Assign(pi.place, v));
                    }
                }
            }
            // `s += t` on a `String` grows the buffer in place when `s` is its
            // only owner. If `t` calls a function, the general form below is
            // used, which reads `s` before the call as the order requires.
            Some(BinOp::Add) if pi.ty == Ty::Str && !has_call(value) => {
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                self.expect(&vty, &pi.ty, value.span);
                if vty == Ty::Str {
                    self.push(out, span, ir::StmtKind::Append(pi.place, v));
                }
            }
            Some(op) => {
                // A key is looked up once for both the read and the write.
                // If the value calls a function, the map may change before
                // the write, so the key is looked up again then.
                let keyed = pi
                    .place
                    .proj
                    .iter()
                    .any(|p| matches!(p, Proj::Key(_) | Proj::KeyOr(..)));
                // In a `Shared`, an `==` or a key in the value can run code
                // that changes the map, so there too it is looked up again.
                let place = if keyed && !has_call(value) && !pi.shared {
                    self.borrow(pi.place, pi.ty.clone(), span, out)
                } else {
                    pi.place
                };
                let current = self.temp(out, pi.ty.clone(), Rvalue::Read(place.clone()), span);
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                let (result, _) = self.bin_result(op, current, &pi.ty, v, &vty, span, out);
                self.push(out, span, ir::StmtKind::Assign(place, result));
            }
        }
    }

    /// Checks a variant pattern against an enum and returns the variant index
    /// and its bindings.
    pub(super) fn variant_pattern<'p>(
        &mut self,
        pat: &'p Pattern,
        eid: usize,
    ) -> Option<(usize, &'p [Option<Ident>])> {
        let PatKind::Variant {
            enum_name,
            variant,
            bindings,
        } = &pat.kind
        else {
            return None;
        };
        let def = &self.g.tt.enums[eid];
        let named = self.g.find(&self.g.types, enum_name.span, &enum_name.name);
        if !matches!(named, Some(TypeDef::Enum(id)) if id == eid) {
            let msg = format!(
                "this pattern is for `{}`, but the value is a `{}`",
                enum_name.name, def.name
            );
            self.err(enum_name.span, msg);
            return None;
        }
        let Some(idx) = def.variants.iter().position(|v| v.name == variant.name) else {
            self.err(
                variant.span,
                format!("enum `{}` has no variant `{}`", def.name, variant.name),
            );
            return None;
        };
        let arity = def.variants[idx].payload.len();
        if bindings.len() != arity {
            let msg = format!(
                "`{}.{}` holds {} value(s), but the pattern binds {}",
                def.name,
                variant.name,
                arity,
                bindings.len()
            );
            self.err(pat.span, msg);
            return None;
        }
        Some((idx, bindings))
    }

    /// Copies the payload fields of `place` into new variables in the current
    /// scope, or makes the variables the fields themselves if `kind` is
    /// `MatchMut`. `enum_ty` is the type of the place.
    pub(super) fn bind_payload(
        &mut self,
        place: &Place,
        enum_ty: &Ty,
        variant: usize,
        bindings: &[Option<Ident>],
        kind: VarKind,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Ty::Enum(eid, args) = enum_ty else { return };
        let g = self.g;
        for (field, binding) in bindings.iter().enumerate() {
            let Some(binding) = binding else { continue };
            let ty = g.tt.enums[*eid].variants[variant].payload[field].subst(args);
            let mut src = place.clone();
            src.proj.push(Proj::Payload { variant, field });
            let ty = match ty {
                Ty::Rc(inner) => {
                    src.proj.push(Proj::Deref);
                    (*inner).clone()
                }
                ty => ty,
            };
            let id = self.declare(binding, ty, kind);
            let stmt = if kind.by_ref() {
                ir::StmtKind::Borrow(id, src)
            } else {
                ir::StmtKind::Let(id, Rvalue::Read(src))
            };
            self.push(out, binding.span, stmt);
        }
    }

    pub(super) fn let_else(
        &mut self,
        pat: &Pattern,
        mutable: bool,
        init: &Expr,
        else_block: &Block,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let (op, ty) = self.expr(init, None, out);
        let mut else_ir = Vec::new();
        self.block(else_block, &mut else_ir);
        if !exits(else_block, true) {
            self.err(
                else_block.span,
                "the `else` block of a pattern binding must end with `return`, `break` or `continue`",
            );
        }
        let Some(mut pi) = self.temp_place(op, ty, init.span, out) else {
            return;
        };
        unbox(&mut pi);
        let (place, ty) = (pi.place, pi.ty);
        let Ty::Enum(eid, _) = &ty else {
            let msg = format!(
                "a pattern binding needs an enum value, found `{}`",
                self.name(&ty)
            );
            self.err(init.span, msg);
            return;
        };
        let Some((variant, bindings)) = self.variant_pattern(pat, *eid) else {
            return;
        };
        let tag_ty = Ty::Int(IntTy::U32);
        let tag = self.temp(out, tag_ty.clone(), Rvalue::Tag(place.clone()), span);
        let wanted = Operand::Int(variant as i128, IntTy::U32);
        let differs = self.temp(
            out,
            Ty::Bool,
            Rvalue::Bin(BinOp::Ne, tag, wanted, tag_ty),
            span,
        );
        self.push(out, span, ir::StmtKind::If(differs, else_ir, Vec::new()));
        // The bindings are copies, so they stay valid if `init` is changed later.
        let kind = if mutable { VarKind::Var } else { VarKind::Let };
        self.bind_payload(&place, &ty, variant, bindings, kind, out);
    }

    /// `if c { a } else { b }` used as a value.
    pub(super) fn if_value(
        &mut self,
        cond: &Expr,
        then: &Block,
        els: &Block,
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let (c, ty) = self.expr(cond, Some(&Ty::Bool), out);
        self.expect(&ty, &Ty::Bool, cond.span);
        let mut target = ValueTarget {
            hint: hint.cloned(),
            result: None,
        };
        let mut then_ir = Vec::new();
        self.value_block(then, &mut target, &mut then_ir);
        let mut else_ir = Vec::new();
        self.value_block(els, &mut target, &mut else_ir);
        let line = self.g.sm.loc(span.start);
        let stmt = ir::Stmt {
            kind: ir::StmtKind::If(c, then_ir, else_ir),
            line,
        };
        self.finish_value(target, stmt, span, out)
    }

    /// Declares the result of an `if` or `match` used as a value, then adds
    /// the statement that gives it one.
    pub(super) fn finish_value(
        &mut self,
        target: ValueTarget,
        stmt: ir::Stmt,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let Some((id, ty)) = target.result else {
            // Every branch leaves, or had an error.
            out.push(stmt);
            if !self.diags.is_empty() {
                return bad();
            }
            self.err(span, "every branch of this leaves, so it gives no value");
            return bad();
        };
        self.push(out, span, ir::StmtKind::Declare(id));
        out.push(stmt);
        (Operand::Local(id), ty)
    }

    /// A branch of an `if` or `match` used as a value. Its last line is the
    /// value, unless it leaves with `return`, `break` or `continue`.
    pub(super) fn value_block(
        &mut self,
        b: &Block,
        target: &mut ValueTarget,
        out: &mut Vec<ir::Stmt>,
    ) {
        self.scopes.push(HashMap::new());
        let Some((last, rest)) = b.stmts.split_last() else {
            self.err(
                b.span,
                "this branch is empty; its last line must be the value it gives",
            );
            self.scopes.pop();
            return;
        };
        for s in rest {
            self.stmt(s, out);
        }
        let hint = target
            .result
            .as_ref()
            .map(|(_, ty)| ty.clone())
            .or_else(|| target.hint.clone());
        let given = match &last.kind {
            StmtKind::Expr(e) => Some(self.expr(e, hint.as_ref(), out)),
            StmtKind::If {
                cond,
                then,
                els: Some(els),
            } => Some(self.if_value(cond, then, els, hint.as_ref(), last.span, out)),
            StmtKind::Match {
                scrutinee,
                is_mut,
                arms,
            } => {
                let mut inner = ValueTarget { hint, result: None };
                let before = out.len();
                self.match_stmt(scrutinee, *is_mut, arms, Some(&mut inner), last.span, out);
                if out.len() == before {
                    None
                } else {
                    let switch = out.pop().unwrap();
                    Some(self.finish_value(inner, switch, last.span, out))
                }
            }
            StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue => {
                self.stmt(last, out);
                None
            }
            _ => {
                self.stmt(last, out);
                self.err(
                    last.span,
                    "the last line of a branch that gives a value must be the value, or leave with `return`, `break` or `continue`",
                );
                None
            }
        };
        if let Some((op, ty)) = given {
            self.give(target, op, ty, last.span, out);
        }
        self.scopes.pop();
    }

    /// Stores the value of one branch in the result.
    pub(super) fn give(
        &mut self,
        target: &mut ValueTarget,
        op: Operand,
        ty: Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        match (&target.result, &ty) {
            (_, Ty::Error) => {}
            (_, Ty::Unit) => self.err(span, "this call returns no value"),
            (None, _) => {
                let id = self.new_local(None, ty.clone(), None);
                target.result = Some((id, ty));
                self.push(out, span, ir::StmtKind::Init(id, op));
            }
            (Some((id, want)), _) => {
                let (id, want) = (*id, want.clone());
                self.expect(&ty, &want, span);
                if ty == want {
                    self.push(out, span, ir::StmtKind::Init(id, op));
                }
            }
        }
    }

    /// `match` copies each payload value into its binding and borrows the
    /// scrutinee for the arms, so they cannot change it. `match mut` makes
    /// each binding the payload value itself. An arm that binds one borrows
    /// the scrutinee mutably and cannot use it in any other way; an arm that
    /// binds nothing can, for example to assign another variant.
    pub(super) fn match_stmt(
        &mut self,
        scrutinee: &Expr,
        is_mut: bool,
        arms: &[Arm],
        mut value: Option<&mut ValueTarget>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        if arms
            .iter()
            .any(|a| matches!(a.pat.kind, PatKind::Literal(_)))
        {
            return self.match_literals(scrutinee, is_mut, arms, value, span, out);
        }
        let Some(mut pi) = self.lower_place(scrutinee, false, out) else {
            return;
        };
        unbox(&mut pi);
        let eid = match &pi.ty {
            Ty::Enum(eid, _) => *eid,
            other => {
                let msg = format!("`match` needs an enum value, found `{}`", self.name(other));
                self.err(scrutinee.span, msg);
                return;
            }
        };
        // Arm bindings borrow the scrutinee, so it may not change inside the arms.
        if is_mut {
            self.check_writable(&pi, scrutinee.span, "mutably borrow");
        }
        let freezes = pi.var.is_some() && !is_mut;
        if freezes {
            self.frozen.push((pi.path.clone(), "match"));
        }
        let place = self.steady(&pi, is_mut, scrutinee.span, out);
        let binding_kind = if is_mut {
            VarKind::MatchMut
        } else {
            VarKind::MatchBinding
        };
        let tag = self.temp(out, Ty::Int(IntTy::U32), Rvalue::Tag(place.clone()), span);
        let g = self.g;
        let def = &g.tt.enums[eid];
        let mut seen = vec![false; def.variants.len()];
        let mut arms_ir = Vec::new();
        let mut default = None;
        for arm in arms {
            if default.is_some() {
                self.err(
                    arm.pat.span,
                    "this arm is unreachable: it follows a `_` arm",
                );
            }
            let mut body = Vec::new();
            self.scopes.push(HashMap::new());
            let mut variant = None;
            let mut locks = false;
            if let PatKind::Variant { .. } = arm.pat.kind
                && let Some((idx, bindings)) = self.variant_pattern(&arm.pat, eid)
            {
                if seen[idx] {
                    self.err(
                        arm.pat.span,
                        "this arm is unreachable: the variant is already matched",
                    );
                }
                seen[idx] = true;
                self.bind_payload(&place, &pi.ty, idx, bindings, binding_kind, &mut body);
                variant = Some(idx);
                locks = is_mut && pi.var.is_some() && bindings.iter().any(Option::is_some);
            }
            if locks {
                self.locked.push((pi.path.clone(), "`match mut` arm"));
            }
            match value.as_deref_mut() {
                Some(target) => self.value_block(&arm.body, target, &mut body),
                None => self.block(&arm.body, &mut body),
            }
            if locks {
                self.locked.pop();
            }
            self.scopes.pop();
            match (&arm.pat.kind, variant) {
                (PatKind::Wildcard, _) => default = default.or(Some(body)),
                (_, Some(idx)) => arms_ir.push((idx, body)),
                _ => {}
            }
        }
        if freezes {
            self.frozen.pop();
        }
        if default.is_none() && seen.contains(&false) {
            let missing: Vec<String> = def
                .variants
                .iter()
                .zip(&seen)
                .filter(|(_, seen)| !**seen)
                .map(|(v, _)| format!("`{}.{}`", def.name, v.name))
                .collect();
            self.err(
                span,
                format!("`match` does not cover {}", missing.join(", ")),
            );
        }
        self.push(
            out,
            span,
            ir::StmtKind::Switch {
                tag,
                arms: arms_ir,
                default,
            },
        );
    }

    /// A `match` whose patterns are literals and constants, on an integer, a
    /// `bool` or a `String`. It is a chain of `==` tests, one arm after
    /// another, ending in the `_` arm.
    fn match_literals(
        &mut self,
        scrutinee: &Expr,
        is_mut: bool,
        arms: &[Arm],
        mut value: Option<&mut ValueTarget>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        if is_mut {
            self.err(
                scrutinee.span,
                "`match mut` needs an enum value; a literal pattern binds nothing to change",
            );
        }
        let (op, ty) = self.expr(scrutinee, None, out);
        let valid = match &ty {
            Ty::Int(_) | Ty::Bool | Ty::Str | Ty::Error => true,
            Ty::Float(_) => {
                self.err(
                    scrutinee.span,
                    "a float cannot be matched against literals, since `NaN` equals nothing; compare it with `<` and `==`",
                );
                false
            }
            other => {
                let msg = format!(
                    "a literal pattern needs an integer, a `bool` or a `String`, found `{}`",
                    self.name(other)
                );
                self.err(scrutinee.span, msg);
                false
            }
        };
        // The value is tested once per pattern, so it is kept in a local.
        let subject = match op {
            Operand::Local(_) => op,
            other => self.temp(out, ty.clone(), Rvalue::Use(other), span),
        };
        let mut seen: Vec<LiteralKey> = Vec::new();
        let mut tests: Vec<(Vec<ir::Stmt>, Operand, Vec<ir::Stmt>)> = Vec::new();
        let mut default = None;
        for arm in arms {
            if default.is_some() {
                self.err(
                    arm.pat.span,
                    "this arm is unreachable: it follows a `_` arm",
                );
            }
            let mut cond_ir = Vec::new();
            let mut cond = None;
            match &arm.pat.kind {
                PatKind::Wildcard => {}
                PatKind::Variant { .. } => {
                    if valid && ty != Ty::Error {
                        let msg = format!(
                            "this pattern is for an enum, but the value is a `{}`",
                            self.name(&ty)
                        );
                        self.err(arm.pat.span, msg);
                    }
                }
                PatKind::Literal(alts) if valid && ty != Ty::Error => {
                    for alt in alts {
                        // After the first, a pattern is tested only if none
                        // before it matched.
                        let mut alt_ir = Vec::new();
                        let Some((lit, key)) = self.pattern_literal(alt, &ty, &mut alt_ir) else {
                            continue;
                        };
                        if seen.contains(&key) {
                            self.err(
                                alt.span,
                                "this pattern is unreachable: the value is already matched",
                            );
                        }
                        seen.push(key);
                        let (hit, _) = self.bin_result(
                            BinOp::Eq,
                            subject.clone(),
                            &ty,
                            lit,
                            &ty,
                            alt.span,
                            &mut alt_ir,
                        );
                        match cond {
                            None => {
                                cond_ir.append(&mut alt_ir);
                                let id = self.new_local(None, Ty::Bool, None);
                                self.push(
                                    &mut cond_ir,
                                    alt.span,
                                    ir::StmtKind::Let(id, Rvalue::Use(hit)),
                                );
                                cond = Some(id);
                            }
                            Some(id) => {
                                let place = Place {
                                    local: id,
                                    proj: Vec::new(),
                                };
                                self.push(&mut alt_ir, alt.span, ir::StmtKind::Assign(place, hit));
                                self.push(
                                    &mut cond_ir,
                                    alt.span,
                                    ir::StmtKind::If(Operand::Local(id), Vec::new(), alt_ir),
                                );
                            }
                        }
                    }
                }
                PatKind::Literal(_) => {}
            }
            let mut body = Vec::new();
            match value.as_deref_mut() {
                Some(target) => self.value_block(&arm.body, target, &mut body),
                None => self.block(&arm.body, &mut body),
            }
            match (&arm.pat.kind, cond) {
                (PatKind::Wildcard, _) => default = default.or(Some(body)),
                (_, Some(id)) => tests.push((cond_ir, Operand::Local(id), body)),
                _ => {}
            }
        }
        // `true` and `false` together need no `_`: the last arm is the `else`.
        let complete = ty == Ty::Bool
            && seen.contains(&LiteralKey::Bool(true))
            && seen.contains(&LiteralKey::Bool(false));
        if default.is_none() && complete {
            default = tests.pop().map(|(_, _, body)| body);
        }
        if default.is_none() && valid && ty != Ty::Error {
            let msg = format!(
                "`match` on a `{}` needs a `_` arm for the values no pattern names",
                self.name(&ty)
            );
            self.err(span, msg);
        }
        let mut chain = default.unwrap_or_default();
        for (mut cond_ir, cond, body) in tests.into_iter().rev() {
            self.push(&mut cond_ir, span, ir::StmtKind::If(cond, body, chain));
            chain = cond_ir;
        }
        self.push(out, span, ir::StmtKind::Block(chain));
    }

    /// One alternative of a literal pattern, lowered against the type of the
    /// value, with what tells it apart from the others.
    fn pattern_literal(
        &mut self,
        alt: &Expr,
        ty: &Ty,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<(Operand, LiteralKey)> {
        let shape_ok = match &alt.kind {
            ExprKind::Int(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Name(_) => true,
            ExprKind::Unary(UnOp::Neg, inner) => {
                matches!(inner.kind, ExprKind::Int(_) | ExprKind::Float(_))
            }
            _ => false,
        };
        if !shape_ok {
            self.err(
                alt.span,
                "a pattern is a literal, a constant, `_` or an enum variant",
            );
            return None;
        }
        let (op, got) = self.expr(alt, Some(ty), out);
        if got == Ty::Error {
            return None;
        }
        if got != *ty {
            self.expect(&got, ty, alt.span);
            return None;
        }
        let key = match (&alt.kind, &op) {
            (ExprKind::Str(text), _) => LiteralKey::Str(text.clone()),
            (_, Operand::Int(v, _)) => LiteralKey::Int(*v),
            (_, Operand::Bool(b)) => LiteralKey::Bool(*b),
            _ => {
                let name = match &alt.kind {
                    ExprKind::Name(n) => format!("`{n}`"),
                    _ => "this".to_string(),
                };
                self.err(
                    alt.span,
                    format!(
                        "{name} is a variable, not a constant; a pattern can only name a `const`"
                    ),
                );
                return None;
            }
        };
        Some((op, key))
    }

    // ---- expressions ----
}

/// What a literal pattern matches, to find one that repeats another.
#[derive(PartialEq)]
pub(super) enum LiteralKey {
    Int(i128),
    Bool(bool),
    Str(String),
}
