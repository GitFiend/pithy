//! Places: the memory location an expression names, a root variable or
//! temporary plus field and index steps, and what may be done to it
//! (read, write, borrow, lock).

use super::*;

#[derive(Clone, PartialEq)]
pub(super) enum Step {
  Field(usize),
  /// Any index or key: two elements of one array or `Map` are assumed to be
  /// the same one.
  Index,
  /// A key with a fallback, `m[k else d]`. Changing the place can add the
  /// key, which moves every value of the `Map`.
  KeyOr,
}

/// A root variable and the steps taken from it, as used by the exclusivity rule.
#[derive(Clone, PartialEq)]
pub(super) struct Path {
  pub(super) root: LocalId,
  pub(super) steps: Vec<Step>,
}

/// What a `for mut` loop over the elements of a `Vec` or an array is called
/// in the error for a use of its collection inside it, which also says how
/// to read the collection there without a copy.
pub(super) const ELEMENT_LOOP: &str = "`for mut` loop over its elements";

/// How to do what changing the result of `get` on a `Map` was meant to.
const CHANGE_IN_MAP: &str =
  "to change the value itself, use `m[k]`, as in `if m.has(k) { m[k].x = 1 }`";

/// A use of a place in a variable: where, and whether to change it.
pub(super) struct PlaceUse {
  pub(super) span: Span,
  pub(super) path: Path,
  pub(super) ty: Ty,
  pub(super) name: String,
  pub(super) writes: bool,
}

/// Two paths overlap when one is a prefix of the other, or when one can add
/// a key to a `Map` that the other goes through.
pub(super) fn overlaps(a: &Path, b: &Path) -> bool {
  if a.root != b.root {
    return false;
  }
  for steps in a.steps.iter().zip(&b.steps) {
    match steps {
      (Step::KeyOr, _) | (_, Step::KeyOr) => return true,
      (x, y) if x != y => return false,
      _ => {}
    }
  }
  true
}

/// The path of a place in lowered code, as far as the exclusivity rule tells
/// places apart: a payload counts as all of its enum.
pub(super) fn path_of(place: &Place) -> Path {
  let mut steps = Vec::new();
  for proj in &place.proj {
    steps.push(match proj {
      Proj::Field(i) => Step::Field(*i),
      // The box counts as part of what holds it, as in `unbox`.
      Proj::Deref => continue,
      Proj::KeyOr(..) => Step::KeyOr,
      Proj::Index(_)
      | Proj::UniqueIndex(_)
      | Proj::InBounds(_)
      | Proj::Key(_)
      | Proj::SlotKey(_)
      | Proj::SlotValue(_) => Step::Index,
      Proj::Payload { .. } => break,
    });
  }
  Path {
    root: place.local,
    steps,
  }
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
  /// Reports a use, at `span`, of a field that is not `pub` outside the
  /// package of its struct.
  pub(super) fn check_field_pub(&mut self, sid: usize, idx: usize, span: Span) {
    let g = self.g;
    let def = &g.tt.structs[sid];
    if def.pkg != g.pkg_at(span) && def.pkg != PRELUDE_PKG && !def.field_pubs[idx] {
      let msg = format!(
        "field `{}` of `{}` is not `pub`, so only package `{}` can use it",
        def.fields[idx].0, def.name, g.pkgs.names[def.pkg]
      );
      self.err(span, msg);
    }
  }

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
        "`{0}` is a C type whose contents Pithy cannot see; only C can go through a `ptr[{0}]`",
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

  /// Copies a variable operand, or a view of one, into a temporary when
  /// `needed`, so that code evaluated later cannot change the value that
  /// was read. A view's copy replaces it.
  pub(super) fn pin(
    &mut self,
    op: Operand,
    ty: &Ty,
    needed: bool,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> Operand {
    match op {
      Operand::Local(id)
        if needed && self.f.vars[self.source(id)].is_some_and(VarKind::writable) =>
      {
        self.temp(out, ty.clone(), Rvalue::Use(op), span)
      }
      _ => op,
    }
  }

  /// The variable a local reads: the one it views, for a view, else itself.
  pub(super) fn source(&self, local: LocalId) -> LocalId {
    self.f.view_roots.get(&local).map_or(local, |p| p.root)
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
    self.f.locals[local].by_ref = true;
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
      self.f.locals[pi.place.local].guard = true;
      self.push(out, span, ir::StmtKind::Lock(pi.place.local));
    }
  }

  /// The place to use for the length of a loop or a `match`. A place reached
  /// through a `Map` key would look the key up at every use, so it is found
  /// once: borrowed if the loop changes it, and copied otherwise.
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
    let Operand::Local(local) = self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place.clone()), span)
    else {
      unreachable!()
    };
    Place {
      local,
      proj: Vec::new(),
    }
  }

  /// Reports an error unless the place may be written: it must be rooted in
  /// a `var` variable or a `mut` borrow, and not borrowed by a `for` or by the guard of a `match mut`.
  pub(super) fn check_writable(&mut self, pi: &PlaceInfo, span: Span, action: &str) {
    if pi.string_byte {
      let msg = format!(
        "cannot {action} a byte of a `String`; change its `.bytes()` and convert back with `.utf8()`"
      );
      self.err(span, msg);
      return;
    }
    let from_get = self.f.from_get.contains(&pi.path.root);
    let Some((kind, name)) = &pi.var else {
      let why = if from_get {
        format!("`get` gives a copy of the value in the `Map`; {CHANGE_IN_MAP}")
      } else {
        "a variable, field or element is needed".to_string()
      };
      self.err(span, format!("cannot {action} a temporary value; {why}"));
      return;
    };
    if !kind.writable() {
      let why = if from_get {
        format!("`{name}` is a copy that `get` made of the value in the `Map`; {CHANGE_IN_MAP}")
      } else {
        kind.why_read_only(name)
      };
      self.err(span, format!("cannot {action} this place: {why}"));
    } else if let Some((_, by)) = self.f.frozen.iter().find(|(f, _)| overlaps(f, &pi.path)) {
      self.err(
        span,
        format!("cannot {action} this place: `{name}` is borrowed by the enclosing `{by}`"),
      );
    } else {
      self.note_use(pi, span, true);
    }
  }

  /// The value held in a place.
  pub(super) fn read(
    &mut self,
    pi: PlaceInfo,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    if pi.place.proj.is_empty() && !self.f.locals[pi.place.local].by_ref {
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
      self.note_use(&pi, e.span, false);
      Some(pi)
    } else {
      None
    }
  }

  /// A path as the program would write it, for a diagnostic: the variable
  /// and the fields from it, up to the first index or key.
  pub(super) fn path_name(&self, path: &Path) -> String {
    let local = &self.f.locals[path.root];
    let mut name = local.name.clone().unwrap_or("it".to_string());
    let mut ty = local.ty.clone();
    for step in &path.steps {
      while let Ty::Rc(inner) = ty {
        ty = (*inner).clone();
      }
      let (Step::Field(i), Ty::Struct(sid, args)) = (step, &ty) else {
        break;
      };
      let (field, field_ty) = &self.g.tt.structs[*sid].fields[*i];
      name = format!("{name}.{field}");
      ty = field_ty.subst(args);
    }
    name
  }

  /// Records a use of a place in a variable; see `check_stale`.
  fn note_use(&mut self, pi: &PlaceInfo, span: Span, writes: bool) {
    if let Some((kind, name)) = &pi.var
      && kind.writable()
      && !pi.shared
    {
      self.f.uses.push(PlaceUse {
        span,
        path: pi.path.clone(),
        ty: pi.ty.clone(),
        name: name.clone(),
        writes,
      });
    }
  }

  /// Reports an error if an enclosing `for mut` loop or `match mut` arm has the place borrowed.
  pub(super) fn check_unlocked(&mut self, pi: &PlaceInfo, span: Span) -> bool {
    if let Some((_, name)) = &pi.var
      && let Some((path, by)) = self.f.locked.iter().find(|(l, _)| overlaps(l, &pi.path))
    {
      let mut msg = format!("`{name}` cannot be used here: the enclosing {by} is changing it");
      // The easy way out, a copy made before the loop, copies every
      // element when the loop first changes one.
      if *by == ELEMENT_LOOP {
        let v = if path.steps.is_empty() {
          name.as_str()
        } else {
          "v"
        };
        msg += &format!(
          "; to read it while changing its elements, loop over the indices, `for i in 0..{v}.len`, and change `{v}[i]`, which copies nothing (a copy made before the loop would copy every element)"
        );
      }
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
        let local = match self.meaning(n, e.span) {
          Meaning::Local => self.lookup(n).expect("a variable in scope"),
          Meaning::Global => {
            let id = g.find(&g.global_ids, e.span, n).expect("a global");
            return self.global_place(id, e.span, out);
          }
          Meaning::Const => {
            let (op, ty) = self.const_operand(n, e.span, out);
            let mut pi = self.temp_place(op, ty, e.span, out)?;
            pi.var = Some((VarKind::Const, n.clone()));
            return Some(pi);
          }
          other => {
            let msg = not_a_variable(g, n, e.span, other);
            self.err(e.span, msg);
            return None;
          }
        };
        self.note_local(e.span, local);
        let ty = self.f.locals[local].ty.clone();
        if ty == Ty::Error {
          return None;
        }
        Some(PlaceInfo {
          place: Place {
            local,
            proj: Vec::new(),
          },
          ty,
          var: self.f.vars[local].map(|kind| (kind, n.clone())),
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
        // `v[a..b].len` reads the part at once, so it can be a view.
        self.next.view = super::expr::may_be_part(base);
        let mut pi = self.place_steps(base, pin_indices, out)?;
        self.next = Next::default();
        unbox(&mut pi);
        g.note_builtin_field(&pi.ty, field);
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
            let Some(idx) = def.fields.iter().position(|(n, _)| *n == field.name) else {
              let hint = self.field_hint(base, &pi.ty, &field.name);
              let msg = format!("struct `{}` has no field `{}`{hint}", def.name, field.name);
              self.err(field.span, msg);
              return None;
            };
            self.check_field_pub(*sid, idx, field.span);
            // Nothing records which field of a union holds a value, so
            // only setting one is safe.
            if def.union && !self.assigning {
              self.require_unsafe(field.span, "reading a field of a `@union` struct");
            }
            let field_ty = def.fields[idx].1.subst(args);
            g.note(
              field.span,
              g.defs.fields[*sid][idx],
              NameKind::Field,
              Some(&field_ty),
            );
            // The field's type is already reported.
            if field_ty == Ty::Error {
              return None;
            }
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
            let hint = self.field_hint(base, other, &field.name);
            let msg = format!(
              "type `{}` has no field `{}`{hint}",
              self.name(other),
              field.name
            );
            self.err(field.span, msg);
            None
          }
        }
      }
      ExprKind::Index(base, index, fallback) => {
        // Whether this can be a view, if the index is a `Range`.
        let view = std::mem::take(&mut self.next).view;
        // As does `v[a..b][i]`, unless working out `i` could change `v`.
        self.next.view = super::expr::may_be_part(base) && !has_call(index);
        let mut pi = self.place_steps(base, pin_indices, out)?;
        self.next = Next::default();
        unbox(&mut pi);
        if let Ty::Ptr(inner) = pi.ty.clone()
          && fallback.is_none()
        {
          let mut pi = self.through_ptr(pi, &inner, e.span, out)?;
          let (op, ity) = self.expr(index, None, out);
          if self.is_range(&ity) {
            pi.ty = Ty::Ptr(inner);
            return self.part_by(pi, op, base.span, e.span, view, out);
          }
          if !matches!(ity, Ty::Int(_) | Ty::Error) {
            let msg = format!("an index must be an integer, found `{}`", self.name(&ity));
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
          // A key is only looked up, and the map copies it if it adds it,
          // so a part, `m[s[a..b]]`, is read in place. `pin` below copies
          // it when code after it could change what it views.
          self.next.view = super::expr::may_be_part(index);
          let (key, got) = self.expr(index, Some(&key_ty), out);
          self.next = Next::default();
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
          pi.path.steps.push(match proj {
            Proj::KeyOr(..) => Step::KeyOr,
            _ => Step::Index,
          });
          pi.place.proj.push(proj);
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
        // Any integer type can index; a negative index is out of bounds.
        let (op, ity) = self.expr(index, None, out);
        if self.is_range(&ity) {
          return self.part_by(pi, op, base.span, e.span, view, out);
        }
        pi.string_byte = pi.ty == Ty::Str;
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

  /// The end of a message about `base.name` when it means nothing for the
  /// variable `base`, but would name something in an imported package that
  /// the variable hides.
  pub(super) fn hidden_hint(&self, base: &Expr, name: &str) -> Option<String> {
    let ExprKind::Name(var) = &base.kind else {
      return None;
    };
    let g = self.g;
    let &pkg = g.scope(base.span).imports.get(var)?;
    let k = key(pkg, name);
    let fns = g.overloads.named(&k);
    let has = g.pub_keys.contains(&k) || fns.iter().any(|(_, f)| g.pub_fns.contains(f));
    has.then(|| {
      format!(
        "`{var}` is a variable here, which hides the package `{var}`; to use the package's `{name}`, rename the variable, or the import with `as`"
      )
    })
  }

  /// The end of a message about a missing field, for when a function of
  /// that name could be called on the value instead, or the variable hides
  /// a package that has the name.
  fn field_hint(&self, base: &Expr, ty: &Ty, name: &str) -> String {
    if let Some(hint) = self.hidden_hint(base, name) {
      return format!("; {hint}");
    }
    match find_fn(self.g, self.bounds, name, ty, Reach::Type, &mut any_fn) {
      Some(Found::Func(_) | Found::Required(_)) => {
        format!("; `{name}` is a function, called as `x.{name}(...)`")
      }
      _ => String::new(),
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
    self.f.locals[handle].global = true;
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

/// The error for a name that is not a variable, global or constant, used
/// where one is wanted.
fn not_a_variable(g: &Globals, n: &str, span: Span, meaning: Meaning) -> String {
  match meaning {
    Meaning::Type => format!("`{n}` is a type, not a value"),
    Meaning::Package => {
      format!("`{n}` is a package, not a value; write `{n}.name` for one in its names")
    }
    // As in `f = x` or `f.x`.
    Meaning::Fns(fids) => {
      let args = if g.sigs[fids[0]].params.is_empty() {
        ""
      } else {
        "..."
      };
      format!("`{n}` is a function, not a variable; to call it, write `{n}({args})`")
    }
    _ => match g
      .not_imported(span, n, None)
      .or_else(|| g.named_elsewhere(span, n))
    {
      Some(why) => format!("unknown variable `{n}`; {why}"),
      None => format!("unknown variable `{n}`"),
    },
  }
}

impl FnCx<'_> {
  /// `base[start..end]`, `base[start..]` or `base[..end]`: the elements of a
  /// `Vec`, a `String`, a fixed array, or, in `unsafe`, those a `ptr` points
  /// at. With `view`, the value is only read until the statement is done,
  /// and is a view that borrows the elements; otherwise it is a copy.
  pub(super) fn part(
    &mut self,
    e: &Expr,
    base: &Expr,
    start: Option<&Expr>,
    end: Option<&Expr>,
    view: bool,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let Some(mut pi) = self.lower_place(base, false, out) else {
      return bad();
    };
    unbox(&mut pi);
    let Some((of, ty)) = self.part_type(&pi.ty, end.is_some(), base.span, e.span) else {
      return bad();
    };
    let bound = |cx: &mut Self, b: Option<&Expr>, out: &mut Vec<ir::Stmt>| {
      let b = b?;
      let (op, ity) = cx.expr(b, None, out);
      if !matches!(ity, Ty::Int(_) | Ty::Error) {
        let msg = format!(
          "the ends of a range must be integers, found `{}`",
          cx.name(&ity)
        );
        cx.err(b.span, msg);
      }
      Some(op)
    };
    let start = bound(self, start, out);
    let end = bound(self, end, out);
    self.make_part(pi, (of, ty), [start, end], view, base.span, e.span, out)
  }

  /// Whether a type is the prelude's `Range`.
  pub(super) fn is_range(&self, ty: &Ty) -> bool {
    matches!(ty, Ty::Struct(id, _) if *id == self.g.range)
  }

  /// The two ends of a `Range`, read out of it.
  pub(super) fn range_ends(
    &mut self,
    range: &Place,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> [Operand; 2] {
    [0, 1].map(|field| {
      let mut end = range.clone();
      end.proj.push(Proj::Field(field));
      self.temp(out, Ty::Int(IntTy::I64), Rvalue::Read(end), span)
    })
  }

  /// `base[r]` for a `Range`: the part of `pi`, the place of `base`.
  fn part_by(
    &mut self,
    pi: PlaceInfo,
    range: Operand,
    base: Span,
    span: Span,
    view: bool,
    out: &mut Vec<ir::Stmt>,
  ) -> Option<PlaceInfo> {
    if !self.check_unlocked(&pi, base) {
      return None;
    }
    self.note_use(&pi, base, false);
    let made = self.part_type(&pi.ty, true, base, span)?;
    let Operand::Local(local) = range else {
      unreachable!("a struct is in a local")
    };
    let range = Place {
      local,
      proj: Vec::new(),
    };
    let ends = self.range_ends(&range, span, out).map(Some);
    let (op, ty) = self.make_part(pi, made, ends, view, base, span, out);
    self.temp_place(op, ty, span, out)
  }

  /// What a part of a value of type `ty` is taken of, and its own type.
  fn part_type(&mut self, ty: &Ty, has_end: bool, base: Span, span: Span) -> Option<(PartOf, Ty)> {
    Some(match ty {
      Ty::Vec(elem) => (PartOf::Vec, Ty::Vec(elem.clone())),
      Ty::Str => (PartOf::Str, Ty::Str),
      Ty::Array(elem, n) => (PartOf::Array(*n), Ty::Vec(elem.clone())),
      Ty::Ptr(elem) => {
        self.require_unsafe(span, "taking the elements a `ptr` points at");
        if !has_end {
          self.err(
            span,
            "a `ptr` does not know how many elements it points at, so the range needs an end",
          );
        }
        if let Ty::Extern(id) = &**elem {
          let msg = format!(
            "`p[a..b]` counts in elements, and the size of the C type `{}` is not known",
            self.g.tt.externs[*id]
          );
          self.err(span, msg);
        }
        (PartOf::Ptr, Ty::Vec(elem.clone()))
      }
      Ty::Error => return None,
      other => {
        let hint = match other {
          Ty::Map(key, _) if self.is_range(key) => {
            "; to look up a range as a key, write `m[(a..b)]`"
          }
          _ => "",
        };
        let msg = format!(
          "`[a..b]` takes part of a `Vec`, a `String`, a fixed array or a `ptr`, not a `{}`{hint}",
          self.name(other)
        );
        self.err(base, msg);
        return None;
      }
    })
  }

  /// The part of `pi` between two ends that are already worked out.
  #[allow(clippy::too_many_arguments)]
  fn make_part(
    &mut self,
    pi: PlaceInfo,
    (of, ty): (PartOf, Ty),
    [start, end]: [Option<Operand>; 2],
    view: bool,
    base: Span,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    // A buffer in a box could be changed through another handle while the
    // view is used, so the view reads it out, which holds a count on it.
    let root = pi.place.local;
    let path = pi.path.clone();
    let src = if pi.shared || pi.place.proj.iter().any(|p| matches!(p, Proj::Deref)) {
      let (op, _) = self.read(pi, base, out);
      let Operand::Local(id) = op else {
        unreachable!("a read gives a local")
      };
      Place {
        local: id,
        proj: Vec::new(),
      }
    } else {
      pi.place
    };
    let src_root = src.local;
    let local = self.new_local(None, ty.clone(), None);
    let rv = Rvalue::Part {
      src,
      of,
      start,
      end,
      view,
    };
    self.push(out, span, ir::StmtKind::Let(local, rv));
    if view && src_root == root {
      // A view of another is one of what that one views.
      let path = self.f.view_roots.get(&root).cloned().unwrap_or(path);
      self.f.view_roots.insert(local, path);
    }
    (Operand::Local(local), ty)
  }

  /// A fixed array used as a `Vec`: a view of all of it, or a copy.
  pub(super) fn array_as_vec(
    &mut self,
    op: Operand,
    elem: &Rc<Ty>,
    n: u64,
    view: bool,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let ty = Ty::Vec(elem.clone());
    let Some(pi) = self.temp_place(op, Ty::Array(elem.clone(), n), span, out) else {
      return bad();
    };
    let root = pi.place.local;
    let local = self.new_local(None, ty.clone(), None);
    let rv = Rvalue::Part {
      src: pi.place,
      of: PartOf::Array(n),
      start: None,
      end: None,
      view,
    };
    self.push(out, span, ir::StmtKind::Let(local, rv));
    if view && self.f.vars[root].is_some() {
      let path = Path {
        root,
        steps: Vec::new(),
      };
      self.f.view_roots.insert(local, path);
    }
    (Operand::Local(local), ty)
  }
}
