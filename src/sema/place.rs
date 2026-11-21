//! Places: the memory location an expression names, a root variable or
//! temporary plus field and index steps, and what may be done to it
//! (read, write, borrow, lock).

use super::*;

#[derive(Clone, PartialEq)]
pub(super) enum Step {
    Field(usize),
    /// Any index or key: two elements of one array or `Map` are assumed to overlap.
    Index,
}

/// A root variable and the steps taken from it, as used by the exclusivity rule.
#[derive(Clone)]
pub(super) struct Path {
    pub(super) root: LocalId,
    pub(super) steps: Vec<Step>,
}

/// Two paths overlap when one is a prefix of the other.
pub(super) fn overlaps(a: &Path, b: &Path) -> bool {
    a.root == b.root && a.steps.iter().zip(&b.steps).all(|(x, y)| x == y)
}

pub(super) struct PlaceInfo {
    pub(super) place: Place,
    pub(super) ty: Ty,
    /// `None` when the root is a temporary rather than a variable.
    pub(super) var: Option<(VarKind, String)>,
    pub(super) path: Path,
    /// The place is a byte of a `String`, which can be read but not written.
    pub(super) string_byte: bool,
    /// The place lies in the box of a `Shared`. It is then rooted in a
    /// temporary that holds the handle, and what the static rules say about
    /// a variable is checked when the program runs instead.
    pub(super) shared: bool,
    /// The place is a field of a `@packed` struct, or inside one, and may
    /// be misaligned. It can be read and assigned, but not borrowed.
    pub(super) packed: bool,
}

/// Steps through the box of a field that its type keeps in one, to the
/// value in the box. The program never sees the box itself.
/// The path stays the same: the box counts as part of the variable.
pub(super) fn unbox(pi: &mut PlaceInfo) {
    while let Ty::Rc(inner) = &pi.ty {
        let inner = (**inner).clone();
        pi.place.proj.push(Proj::Deref);
        pi.ty = inner;
    }
}

/// The type of a field or payload as the program sees it, and whether the
/// type keeps it in a box, because through it the type reaches itself.
pub(super) fn boxed_field(ty: &Ty) -> (&Ty, bool) {
    match ty {
        Ty::Rc(inner) => (inner, true),
        _ => (ty, false),
    }
}

impl<'a> FnCx<'a> {
    /// The start of a place reached through a pointer: a temporary holding
    /// the pointer, whose `Deref` or `Index` the caller adds. The place can
    /// be written whatever variable the pointer came from, like the value of
    /// a `Shared`, and nothing about it is checked.
    pub(super) fn through_ptr(
        &mut self,
        pi: PlaceInfo,
        inner: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        self.require_unsafe(span, "going through a pointer");
        if let Ty::Extern(eid) = inner {
            let msg = format!(
                "`{0}` is a C type whose contents Pithy cannot see; only C can go through a `ptr<{0}>`",
                self.g.tt.externs[*eid]
            );
            self.err(span, msg);
            return None;
        }
        if !self.check_unlocked(&pi, span) {
            return None;
        }
        let name = pi
            .var
            .as_ref()
            .map_or("pointer".to_string(), |(_, n)| n.clone());
        let handle = self.new_local(None, pi.ty.clone(), None);
        self.push(out, span, ir::StmtKind::Let(handle, Rvalue::Read(pi.place)));
        Some(PlaceInfo {
            place: Place {
                local: handle,
                proj: Vec::new(),
            },
            ty: pi.ty,
            var: Some((VarKind::Var, name)),
            path: Path {
                root: handle,
                steps: Vec::new(),
            },
            string_byte: false,
            shared: false,
            packed: false,
        })
    }

    /// Copies a variable operand into a temporary when `needed`, so that code
    /// evaluated later cannot change the value that was read.
    pub(super) fn pin(
        &mut self,
        op: Operand,
        ty: &Ty,
        needed: bool,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Operand {
        match op {
            Operand::Local(id) if needed && self.vars[id].is_some_and(VarKind::writable) => {
                self.temp(out, ty.clone(), Rvalue::Use(op), span)
            }
            _ => op,
        }
    }

    /// A temporary that points at a place, so that the place is found once
    /// and then both read and written.
    pub(super) fn borrow(
        &mut self,
        place: Place,
        ty: Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Place {
        let local = self.new_local(None, ty, None);
        self.locals[local].by_ref = true;
        self.push(out, span, ir::StmtKind::Borrow(local, place));
        Place {
            local,
            proj: Vec::new(),
        }
    }

    /// Locks the box that a place lies in, if it lies in one, from here until
    /// the last use of the place: no other handle can read or change the
    /// value meanwhile. Needed wherever a pointer into the box is kept while
    /// other code runs.
    pub(super) fn lock(&mut self, pi: &PlaceInfo, span: Span, out: &mut Vec<ir::Stmt>) {
        if pi.shared {
            self.locals[pi.place.local].guard = true;
            self.push(out, span, ir::StmtKind::Lock(pi.place.local));
        }
    }

    /// The place to use for the length of a loop or a `match`. A place reached
    /// through a `Map` key would look the key up at every use, so it is found
    /// once: borrowed if the loop changes it, and copied otherwise, which is
    /// the same value because nothing can change the place meanwhile.
    pub(super) fn steady(
        &mut self,
        pi: &PlaceInfo,
        is_mut: bool,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Place {
        if is_mut {
            self.lock(pi, span, out);
        }
        let keyed = pi
            .place
            .proj
            .iter()
            .any(|p| matches!(p, Proj::Key(_) | Proj::KeyOr(..)));
        // In a `Shared`, the body can change the place through another
        // handle, so it too works on a copy unless the box is locked.
        if !keyed && (is_mut || !pi.shared) {
            return pi.place.clone();
        }
        if is_mut {
            return self.borrow(pi.place.clone(), pi.ty.clone(), span, out);
        }
        let Operand::Local(local) =
            self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place.clone()), span)
        else {
            unreachable!()
        };
        Place {
            local,
            proj: Vec::new(),
        }
    }

    /// Reports an error unless the place may be written: it must be rooted in
    /// a `var` variable or a `mut` borrow, and not borrowed by a `match` or `for`.
    pub(super) fn check_writable(&mut self, pi: &PlaceInfo, span: Span, action: &str) {
        if pi.string_byte {
            let msg = format!(
                "cannot {action} a byte of a `String`; convert it with `as Vec<u8>`, change that, and convert back"
            );
            self.err(span, msg);
            return;
        }
        let Some((kind, name)) = &pi.var else {
            self.err(
                span,
                format!(
                    "cannot {action} a temporary value; a variable, field or element is needed"
                ),
            );
            return;
        };
        if !kind.writable() {
            let why = kind.why_read_only(name);
            self.err(span, format!("cannot {action} this place: {why}"));
        } else if let Some((_, by)) = self.frozen.iter().find(|(f, _)| overlaps(f, &pi.path)) {
            self.err(
                span,
                format!("cannot {action} this place: `{name}` is borrowed by the enclosing `{by}`"),
            );
        }
    }

    /// The value held in a place.
    pub(super) fn read(
        &mut self,
        pi: PlaceInfo,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        if pi.place.proj.is_empty() && !self.locals[pi.place.local].by_ref {
            (Operand::Local(pi.place.local), pi.ty)
        } else {
            (
                self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place), span),
                pi.ty,
            )
        }
    }

    /// Lowers an expression to a place without reading it. A name, field or
    /// element of a variable gives a real place; anything else is evaluated
    /// into a temporary. With `pin_indices`, index values are copied so that
    /// code evaluated before the place is used cannot change them.
    pub(super) fn lower_place(
        &mut self,
        e: &Expr,
        pin_indices: bool,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        let pi = self.place_steps(e, pin_indices, out)?;
        if self.check_unlocked(&pi, e.span) {
            Some(pi)
        } else {
            None
        }
    }

    /// Reports an error if an enclosing `for mut` loop or `match mut` arm has the place borrowed.
    pub(super) fn check_unlocked(&mut self, pi: &PlaceInfo, span: Span) -> bool {
        if let Some((_, name)) = &pi.var
            && let Some((_, by)) = self.locked.iter().find(|(l, _)| overlaps(l, &pi.path))
        {
            let msg = format!("`{name}` cannot be used here: the enclosing {by} is changing it");
            self.err(span, msg);
            return false;
        }
        true
    }

    pub(super) fn place_steps(
        &mut self,
        e: &Expr,
        pin_indices: bool,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        let g = self.g;
        match &e.kind {
            ExprKind::Name(n) => {
                let Some(local) = self.lookup(n) else {
                    if let Some(id) = g.find(&g.global_ids, e.span, n) {
                        return self.global_place(id, e.span, out);
                    }
                    if g.find(&g.const_ids, e.span, n).is_some() {
                        let (op, ty) = self.const_operand(n, e.span);
                        let mut pi = self.temp_place(op, ty, e.span, out)?;
                        pi.var = Some((VarKind::Const, n.clone()));
                        return Some(pi);
                    }
                    let is_type = g
                        .keys(e.span, n)
                        .iter()
                        .any(|(k, _)| g.types.contains_key(k))
                        || Ty::primitive(n).is_some()
                        || self.type_params.contains(n);
                    let msg = if is_type {
                        format!("`{n}` is a type, not a value")
                    } else if g.scope(e.span).imports.contains_key(n.as_str()) {
                        format!(
                            "`{n}` is a package, not a value; write `{n}.name` for one of its names"
                        )
                    } else if g.pkgs.paths[g.pkgs.std_base..].contains(n) {
                        format!(
                            "unknown variable `{n}`; to use the standard library's package, write `import \"{n}\"` at the top of the file"
                        )
                    } else {
                        format!("unknown variable `{n}`")
                    };
                    self.err(e.span, msg);
                    return None;
                };
                let ty = self.locals[local].ty.clone();
                if ty == Ty::Error {
                    return None;
                }
                Some(PlaceInfo {
                    place: Place {
                        local,
                        proj: Vec::new(),
                    },
                    ty,
                    var: self.vars[local].map(|kind| (kind, n.clone())),
                    path: Path {
                        root: local,
                        steps: Vec::new(),
                    },
                    string_byte: false,
                    shared: false,
                    packed: false,
                })
            }
            ExprKind::Field(base, field) => {
                if let Some(eid) = self.enum_named(base) {
                    let (op, ty) = self.variant(eid, field, &[], None, e.span, out);
                    return self.temp_place(op, ty, e.span, out);
                }
                let mut pi = self.place_steps(base, pin_indices, out)?;
                unbox(&mut pi);
                if let Ty::Ptr(inner) = pi.ty.clone() {
                    if field.name != "value" {
                        let msg = format!(
                            "a `ptr` has no field `{0}`; the value it points at is `.value`, as in `p.value.{0}`",
                            field.name
                        );
                        self.err(field.span, msg);
                        return None;
                    }
                    let mut pi = self.through_ptr(pi, &inner, e.span, out)?;
                    pi.place.proj.push(Proj::Deref);
                    pi.ty = (*inner).clone();
                    return Some(pi);
                }
                match &pi.ty {
                    Ty::Shared(inner) if field.name == "value" => {
                        // The handle is copied here, which keeps the box
                        // alive for as long as the place is in use, whatever
                        // happens to the variable. The place starts again
                        // from the copy: it can be written whatever the
                        // variable is, and no static borrow reaches it.
                        if !self.check_unlocked(&pi, e.span) {
                            return None;
                        }
                        let inner = (**inner).clone();
                        let name = pi.var.map_or("value".to_string(), |(_, name)| name);
                        let handle = self.new_local(None, pi.ty, None);
                        let read = Rvalue::Read(pi.place);
                        self.push(out, e.span, ir::StmtKind::Let(handle, read));
                        Some(PlaceInfo {
                            place: Place {
                                local: handle,
                                proj: vec![Proj::Deref],
                            },
                            ty: inner,
                            var: Some((VarKind::Var, name)),
                            path: Path {
                                root: handle,
                                steps: Vec::new(),
                            },
                            string_byte: false,
                            shared: true,
                            packed: false,
                        })
                    }
                    Ty::Shared(_) | Ty::Weak(_) => {
                        let msg = if matches!(pi.ty, Ty::Shared(_)) {
                            format!(
                                "a `Shared` has no field `{0}`; its value is `.value`, as in `s.value.{0}`",
                                field.name
                            )
                        } else {
                            format!(
                                "a `Weak` has no field `{}`; `upgrade` gives its `Shared`, if the value still exists",
                                field.name
                            )
                        };
                        self.err(field.span, msg);
                        None
                    }
                    Ty::Struct(sid, args) => {
                        let def = &g.tt.structs[*sid];
                        let Some(idx) = def.fields.iter().position(|(n, _)| *n == field.name)
                        else {
                            let msg =
                                format!("struct `{}` has no field `{}`", def.name, field.name);
                            self.err(field.span, msg);
                            return None;
                        };
                        if def.pkg != g.pkg_at(field.span)
                            && def.pkg != PRELUDE_PKG
                            && !def.field_pubs[idx]
                        {
                            let msg = format!(
                                "field `{}` of `{}` is not `pub`, so only package `{}` can use it",
                                field.name, def.name, g.pkgs.names[def.pkg]
                            );
                            self.err(field.span, msg);
                        }
                        let field_ty = def.fields[idx].1.subst(args);
                        pi.packed |= def.packed;
                        pi.place.proj.push(Proj::Field(idx));
                        pi.path.steps.push(Step::Field(idx));
                        pi.ty = field_ty;
                        unbox(&mut pi);
                        Some(pi)
                    }
                    // A length is an `i64`, like an integer literal with no
                    // other type, so the two mix without conversions.
                    Ty::Array(_, len) if field.name == "len" => {
                        let len = Operand::Int(*len as i128, IntTy::I64);
                        self.temp_place(len, Ty::Int(IntTy::I64), e.span, out)
                    }
                    Ty::Vec(_) | Ty::Str | Ty::Map(..) if field.name == "len" => {
                        // The length is read here, so the borrow check cannot
                        // be left to the caller, which only sees the result.
                        if !self.check_unlocked(&pi, e.span) {
                            return None;
                        }
                        let len_ty = Ty::Int(IntTy::I64);
                        let len = self.temp(out, len_ty.clone(), Rvalue::Len(pi.place), e.span);
                        self.temp_place(len, len_ty, e.span, out)
                    }
                    other => {
                        let msg =
                            format!("type `{}` has no field `{}`", self.name(other), field.name);
                        self.err(field.span, msg);
                        None
                    }
                }
            }
            ExprKind::Index(base, index, fallback) => {
                let mut pi = self.place_steps(base, pin_indices, out)?;
                unbox(&mut pi);
                if let Ty::Ptr(inner) = pi.ty.clone()
                    && fallback.is_none()
                {
                    let mut pi = self.through_ptr(pi, &inner, e.span, out)?;
                    let (op, ity) = self.expr(index, None, out);
                    if !matches!(ity, Ty::Int(_) | Ty::Error) {
                        let msg =
                            format!("an index must be an integer, found `{}`", self.name(&ity));
                        self.err(index.span, msg);
                        return None;
                    }
                    let op = self.pin(op, &ity, pin_indices, index.span, out);
                    pi.place.proj.push(Proj::Index(op));
                    pi.ty = (*inner).clone();
                    return Some(pi);
                }
                if let Ty::Map(key_ty, value_ty) = &pi.ty {
                    let (key_ty, value_ty) = ((**key_ty).clone(), (**value_ty).clone());
                    let (key, got) = self.expr(index, Some(&key_ty), out);
                    self.expect(&got, &key_ty, index.span);
                    let ok = got == key_ty && self.map_key(&key_ty, index.span);
                    // The fallback is evaluated whether or not the key is there.
                    let proj = match fallback {
                        Some(fallback) => {
                            let key = self.pin(
                                key,
                                &key_ty,
                                pin_indices || has_call(fallback),
                                index.span,
                                out,
                            );
                            let (value, got) = self.expr(fallback, Some(&value_ty), out);
                            self.expect(&got, &value_ty, fallback.span);
                            if got != value_ty {
                                return None;
                            }
                            Proj::KeyOr(
                                key,
                                self.pin(value, &value_ty, pin_indices, fallback.span, out),
                            )
                        }
                        None => Proj::Key(self.pin(key, &key_ty, pin_indices, index.span, out)),
                    };
                    if !ok {
                        return None;
                    }
                    pi.place.proj.push(proj);
                    pi.path.steps.push(Step::Index);
                    pi.ty = value_ty;
                    return Some(pi);
                }
                if let Some(fallback) = fallback {
                    let msg = format!(
                        "`else` in an index gives the value for a missing `Map` key, but this is a `{}`",
                        self.name(&pi.ty)
                    );
                    self.err(fallback.span, msg);
                    return None;
                }
                let elem = match &pi.ty {
                    Ty::Array(elem, _) | Ty::Vec(elem) => (**elem).clone(),
                    Ty::Str => Ty::Int(IntTy::U8),
                    other => {
                        let msg = format!("cannot index a value of type `{}`", self.name(other));
                        self.err(base.span, msg);
                        return None;
                    }
                };
                pi.string_byte = pi.ty == Ty::Str;
                // Any integer type can index; a negative index is out of bounds.
                let (op, ity) = self.expr(index, None, out);
                if !matches!(ity, Ty::Int(_) | Ty::Error) {
                    let msg = format!(
                        "an array index must be an integer, found `{}`",
                        self.name(&ity)
                    );
                    self.err(index.span, msg);
                    return None;
                }
                let op = self.pin(op, &ity, pin_indices, index.span, out);
                pi.place.proj.push(Proj::Index(op));
                pi.path.steps.push(Step::Index);
                pi.ty = elem;
                Some(pi)
            }
            _ => {
                let (op, ty) = self.expr(e, None, out);
                self.temp_place(op, ty, e.span, out)
            }
        }
    }

    /// The place of a global. Like the value of a `Shared`, it is rooted in
    /// a temporary that holds a handle to its box, and what the static rules
    /// say about a variable is checked when the program runs instead: a
    /// function can reach a global without being passed it.
    pub(super) fn global_place(
        &mut self,
        id: ir::GlobalId,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        let def = &self.g.globals[id];
        if def.ty == Ty::Error {
            return None;
        }
        let handle = self.new_local(None, Ty::Shared(Rc::new(def.ty.clone())), None);
        self.push(out, span, ir::StmtKind::Let(handle, Rvalue::Global(id)));
        Some(PlaceInfo {
            place: Place {
                local: handle,
                proj: vec![Proj::Deref],
            },
            ty: def.ty.clone(),
            var: Some((VarKind::Var, def.name.clone())),
            path: Path {
                root: handle,
                steps: Vec::new(),
            },
            string_byte: false,
            shared: true,
            packed: false,
        })
    }

    /// Wraps a value as a place rooted in a temporary.
    pub(super) fn temp_place(
        &mut self,
        op: Operand,
        ty: Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        if ty == Ty::Error {
            return None;
        }
        let local = match op {
            Operand::Local(id) => id,
            _ => {
                let Operand::Local(id) = self.temp(out, ty.clone(), Rvalue::Use(op), span) else {
                    unreachable!()
                };
                id
            }
        };
        Some(PlaceInfo {
            place: Place {
                local,
                proj: Vec::new(),
            },
            ty,
            var: None,
            path: Path {
                root: local,
                steps: Vec::new(),
            },
            string_byte: false,
            shared: false,
            packed: false,
        })
    }
}
