//! Closures: checking a closure body as a function of its own, and
//! capturing variables from the functions around it.

use super::*;

/// The state of a function whose body is set aside while a closure written
/// in it is checked.
pub(super) struct Enclosing {
    pub(super) locals: Vec<ir::Local>,
    pub(super) vars: Vec<Option<VarKind>>,
    pub(super) scopes: Vec<HashMap<String, LocalId>>,
    pub(super) frozen: Vec<(Path, &'static str)>,
    pub(super) locked: Vec<(Path, &'static str)>,
    pub(super) loop_depth: u32,
    pub(super) ret: Ty,
    pub(super) map_keys: Vec<Ty>,
    pub(super) captures: Vec<(LocalId, LocalId)>,
    pub(super) infer_ret: bool,
    pub(super) boxed: bool,
}

impl<'a> FnCx<'a> {
    /// Exchanges the function being checked with one set aside in `enclosing`.
    pub(super) fn swap_state(&mut self, level: usize) {
        use std::mem::swap;
        let f = &mut self.enclosing[level];
        swap(&mut self.locals, &mut f.locals);
        swap(&mut self.vars, &mut f.vars);
        swap(&mut self.scopes, &mut f.scopes);
        swap(&mut self.frozen, &mut f.frozen);
        swap(&mut self.locked, &mut f.locked);
        swap(&mut self.loop_depth, &mut f.loop_depth);
        swap(&mut self.ret, &mut f.ret);
        swap(&mut self.map_keys, &mut f.map_keys);
        swap(&mut self.captures, &mut f.captures);
        swap(&mut self.infer_ret, &mut f.infer_ret);
        swap(&mut self.boxed, &mut f.boxed);
    }

    /// The local of the current function that stands for local `outer` of the
    /// function at `parent`. In a closure that is lent to a call it points at
    /// the variable: it can be written if the variable can, and the borrows
    /// that `for` and `match` hold on the variable apply to it.
    pub(super) fn capture(&mut self, parent: usize, outer: LocalId, name: &str) -> LocalId {
        if let Some((_, id)) = self.captures.iter().find(|(o, _)| *o == outer) {
            return *id;
        }
        let p = &self.enclosing[parent];
        let (ty, kind) = (p.locals[outer].ty.clone(), p.vars[outer]);
        let held = |paths: &[(Path, &'static str)]| -> Vec<(Path, &'static str)> {
            paths
                .iter()
                .filter(|(path, _)| path.root == outer)
                .cloned()
                .collect()
        };
        let (mut frozen, mut locked) = (held(&p.frozen), held(&p.locked));
        // A closure that can be stored has a copy, which it cannot change
        // and which no borrow of the variable concerns.
        let kind = if self.boxed {
            kind.map(|_| VarKind::Captured)
        } else {
            kind
        };
        if self.boxed {
            frozen.clear();
            locked.clear();
        }
        let id = self.new_local(Some(name), ty, kind);
        self.locals[id].by_ref = true;
        self.captures.push((outer, id));
        for (path, _) in frozen.iter_mut().chain(&mut locked) {
            path.root = id;
        }
        // At the front, so that the borrows of this function's own loops
        // are still the last ones.
        self.frozen.splice(0..0, frozen);
        self.locked.splice(0..0, locked);
        id
    }

    /// Lowers a closure. Its body becomes a function of its own, which
    /// reaches the variables it uses from the functions around it through
    /// their addresses. `want` is the function type the context requires, as
    /// far as it is known.
    ///
    /// A closure that is not `boxed` cannot outlive the call it is passed
    /// to, so the addresses are those of the variables themselves, which are
    /// added to `captured`. A `boxed` one can be stored, and gets a copy of
    /// each variable as it is now.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn closure(
        &mut self,
        e: &Expr,
        params: &[ClosureParam],
        ret: Option<&TypeExpr>,
        body: &Block,
        want: Option<&FnTy>,
        boxed: bool,
        captured: &mut Vec<LocalId>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        use std::mem::{replace, take};
        let mut ok = true;
        if let Some(want) = want
            && params.len() != want.params.len()
        {
            let msg = format!(
                "this closure takes {} parameter(s), but it is called with {}",
                params.len(),
                want.params.len()
            );
            self.err(e.span, msg);
            ok = false;
        }
        let mut sig: Vec<(Ty, bool)> = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let wanted = want.and_then(|w| w.params.get(i));
            let ty = match (&p.ty, wanted) {
                (Some(t), _) => self.resolve(t),
                (None, Some((t, _))) if !t.has_error() => t.clone(),
                (None, Some(_)) => {
                    let msg = format!(
                        "cannot tell the type of `{0}` from the arguments before the closure; write it, as in `{0}: i32`",
                        p.name.name
                    );
                    self.err(p.name.span, msg);
                    Ty::Error
                }
                (None, None) => {
                    if want.is_none() {
                        let msg = format!(
                            "nothing here says what type `{0}` is; write it, as in `{0}: i32`",
                            p.name.name
                        );
                        self.err(p.name.span, msg);
                    }
                    Ty::Error
                }
            };
            if let Some((_, is_mut)) = wanted
                && *is_mut != p.is_mut
            {
                let msg = if *is_mut {
                    format!(
                        "this parameter is `mut` where the closure is called; write `mut {}`",
                        p.name.name
                    )
                } else {
                    "this parameter is not `mut` where the closure is called; remove `mut`"
                        .to_string()
                };
                self.err(p.name.span, msg);
                ok = false;
            }
            ok &= ty != Ty::Error;
            sig.push((ty, p.is_mut));
        }
        let wanted_ret = want.map_or(Ty::Error, |w| w.ret.clone());
        let known = match ret {
            Some(t) => Some(self.resolve(t)),
            None if !wanted_ret.has_error() => Some(wanted_ret.clone()),
            None => None,
        };

        // Set the function around the closure aside and check the body as a
        // function of its own.
        let ret = known.clone().unwrap_or(wanted_ret);
        let outer = Enclosing {
            locals: take(&mut self.locals),
            vars: take(&mut self.vars),
            scopes: replace(&mut self.scopes, vec![HashMap::new()]),
            frozen: take(&mut self.frozen),
            locked: take(&mut self.locked),
            loop_depth: replace(&mut self.loop_depth, 0),
            ret: replace(&mut self.ret, ret),
            map_keys: take(&mut self.map_keys),
            captures: take(&mut self.captures),
            infer_ret: replace(&mut self.infer_ret, known.is_none()),
            boxed: replace(&mut self.boxed, boxed),
        };
        self.enclosing.push(outer);
        for (p, (ty, is_mut)) in params.iter().zip(&sig) {
            let kind = if *is_mut {
                VarKind::MutParam
            } else {
                VarKind::Param
            };
            self.declare(&p.name, ty.clone(), kind);
        }
        let mut body_ir = Vec::new();
        self.push(&mut body_ir, e.span, ir::StmtKind::StackCheck);
        // A last line that is an expression is meant as the value, unless
        // it is a call in a closure that may give none.
        let tail = tail_expr(body).filter(|t| {
            if self.infer_ret {
                !matches!(
                    t.kind,
                    ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try(_)
                )
            } else {
                self.ret != Ty::Unit && self.ret != Ty::Error
            }
        });
        if let Some(t) = tail {
            self.value_tails.push(t.span);
        }
        self.block(body, &mut body_ir);
        if self.infer_ret {
            // The body has no `return`.
            self.ret = Ty::Unit;
            if let Some(t) = tail {
                self.err(
                    t.span,
                    "a closure's last line is not its value; write `return` in front of it",
                );
            }
        }
        if self.ret != Ty::Unit && self.ret != Ty::Error && !exits(body, false) {
            let msg = format!(
                "this closure must return a value of type `{}` on every path",
                self.name(&self.ret)
            );
            match tail {
                Some(t) => self.err(
                    t.span,
                    format!(
                        "{msg}; its last line is not its value, so write `return` in front of it"
                    ),
                ),
                None => self.err(e.span, msg),
            }
        }
        let last = self.enclosing.len() - 1;
        self.swap_state(last);
        let done = self.enclosing.pop().unwrap();

        // What the closure captured, as locals of this function.
        let mut outer_ids: Vec<LocalId> = done.captures.iter().map(|(outer, _)| *outer).collect();
        if boxed {
            for outer in &mut outer_ids {
                let (ty, name) = (
                    self.locals[*outer].ty.clone(),
                    self.locals[*outer].name.clone().unwrap_or_default(),
                );
                if let Ty::Fn(f) = &ty
                    && !f.escaping
                {
                    let msg = format!(
                        "this closure can be stored, so it cannot use `{name}`, a function that is lent only for this call; declare that parameter `escaping fn(...)`"
                    );
                    self.err(e.span, msg);
                    ok = false;
                    continue;
                }
                if let Some(found) = self.g.loose_drop(&ty) {
                    let msg = self.g.loose_drop_msg(
                        &format!(
                            "this closure can be stored, so its own copy of `{name}` would be"
                        ),
                        &found,
                    );
                    self.err(e.span, msg);
                    ok = false;
                    continue;
                }
                // The closure gets the value the variable has now.
                let pi = PlaceInfo {
                    place: Place {
                        local: *outer,
                        proj: Vec::new(),
                    },
                    ty,
                    var: self.vars[*outer].map(|kind| (kind, name)),
                    path: Path {
                        root: *outer,
                        steps: Vec::new(),
                    },
                    string_byte: false,
                    shared: false,
                    packed: false,
                };
                if !self.check_unlocked(&pi, e.span) {
                    ok = false;
                    continue;
                }
                let (Operand::Local(copy), _) = self.read(pi, e.span, out) else {
                    unreachable!()
                };
                *outer = copy;
            }
        } else {
            captured.extend(&outer_ids);
        }
        if let Some(found) = self.g.loose_drop(&done.ret) {
            let msg = self.g.loose_drop_msg("this closure would return", &found);
            self.err(e.span, msg);
            ok = false;
        }
        if !ok || done.ret == Ty::Error {
            return bad();
        }
        let ty = Ty::Fn(Rc::new(FnTy {
            params: sig,
            ret: done.ret.clone(),
            escaping: boxed,
        }));
        let func = self.closure_base + self.closures.len();
        self.closures.push(ir::Func {
            name: format!("{}_fn", self.fn_name),
            span: e.span,
            overloaded: false,
            builtin: true,
            type_params: self.type_params.len(),
            type_args: Vec::new(),
            params: params.len(),
            ret: done.ret,
            locals: done.locals,
            body: body_ir,
            map_keys: done.map_keys,
            captures: Some(done.captures.iter().map(|(_, inner)| *inner).collect()),
            boxed,
            extern_sym: None,
        });
        let rv = Rvalue::Closure(func, own_params(self.type_params), outer_ids, boxed);
        (self.temp(out, ty.clone(), rv, e.span), ty)
    }
}
