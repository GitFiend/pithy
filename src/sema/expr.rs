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
    let view = self.next.view;
    let (op, ty) = self.expr_inner(e, hint, out);
    // A fixed array where a `Vec` is wanted is one of its elements, as
    // `a[0..]` is: borrowed if it is only read, and otherwise a copy.
    if let (Some(Ty::Vec(want)), Ty::Array(elem, n)) = (hint, &ty)
      && want == elem
    {
      return self.array_as_vec(op, elem, *n, view, e.span, out);
    }
    let ty = self.kept(ty, e.span);
    (op, ty)
  }

  /// The type of a value that may be kept, which is an error for a lent
  /// function: it points at variables of the function that made it, so it
  /// must not outlive the call.
  pub(super) fn kept(&mut self, ty: Ty, span: Span) -> Ty {
    if let Ty::Fn(f) = &ty
      && !f.escaping
    {
      self.err(
        span,
        "this function is lent for the call and can only be called or passed on; declare the parameter `escaping fn(...)` to store or return it",
      );
      return Ty::Error;
    }
    ty
  }

  /// `a..b` as a value: the prelude's `Range`.
  fn range(
    &mut self,
    start: &Expr,
    end: &Expr,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let want = Ty::Int(IntTy::I64);
    let mut ok = true;
    let mut ends = Vec::new();
    for (e, pinned) in [(start, has_call(end)), (end, false)] {
      let (op, ty) = self.expr(e, Some(&want), out);
      ends.push(self.pin(op, &ty, pinned, e.span, out));
      if ty != want && ty != Ty::Error {
        let hint = match ty {
          Ty::Int(_) => "; convert it with `as i64`",
          _ => "",
        };
        let msg = format!(
          "the ends of a `Range` are `i64`, found `{}`{hint}",
          self.name(&ty)
        );
        self.err(e.span, msg);
      }
      ok &= ty == want;
    }
    if !ok {
      return bad();
    }
    let ty = Ty::Struct(self.g.range, Vec::new());
    (self.temp(out, ty.clone(), Rvalue::Struct(ends), span), ty)
  }

  /// Reads the value of a variable, a field or an element.
  fn read_place(&mut self, e: &Expr, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
    let Some(pi) = self.lower_place(e, false, out) else {
      return bad();
    };
    self.read(pi, e.span, out)
  }

  pub(super) fn expr_inner(
    &mut self,
    e: &Expr,
    hint: Option<&Ty>,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let Next {
      lending,
      fixed,
      view,
    } = std::mem::take(&mut self.next);
    match &e.kind {
      ExprKind::Part(base, start, end) => {
        self.part(e, base, start.as_deref(), end.as_deref(), view, out)
      }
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
      ExprKind::Layout(which, ty, fields) => self.layout(*which, ty, fields, hint, e.span),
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
      ExprKind::Name(n) => match self.meaning(n, e.span) {
        Meaning::Const => self.const_operand(n, e.span, out),
        Meaning::Fns(fids) => self.fn_value(e, n, &fids, hint, out),
        _ => self.read_place(e, out),
      },
      ExprKind::Field(..) => self.read_place(e, out),
      ExprKind::Index(..) => {
        self.next.view = view;
        self.read_place(e, out)
      }
      ExprKind::Range(start, end) => self.range(start, end, e.span, out),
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
          _ if operator::calls_fn(&ty) => {
            // The `-` is the first character.
            let op_span = Span {
              start: e.span.start,
              end: e.span.start + 1,
            };
            let at = OpAt {
              span: e.span,
              op: Some(op_span),
            };
            self.operator_fn_call("-", "op_neg", op, &ty, None, hint, at, out)
          }
          _ => {
            let msg = format!("cannot negate a value of type `{}`", self.name(&ty));
            self.err(e.span, msg);
            bad()
          }
        }
      }
      // `!` negates a `bool`, or flips the bits of an integer.
      ExprKind::Unary(UnOp::Not, inner) => {
        let hint = hint.filter(|t| matches!(t, Ty::Bool | Ty::Int(_)));
        let (op, ty) = self.expr(inner, hint, out);
        match ty {
          Ty::Bool | Ty::Int(_) => (self.temp(out, ty.clone(), Rvalue::Not(op), e.span), ty),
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
      ExprKind::Binary(op @ (BinOp::And | BinOp::Or), _, lhs, rhs) => {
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
      ExprKind::Binary(op, op_span, lhs, rhs) => {
        let hint = if op.is_arithmetic() || op.is_bitwise() {
          hint
        } else {
          None
        };
        // On a struct, an enum or a type parameter, arithmetic calls a
        // function of its package, which gives the right side its type.
        let at = OpAt {
          span: e.span,
          op: Some(*op_span),
        };
        if let Some(name) = op.operator_fn()
          && untyped(lhs).is_none()
        {
          let (l, lty) = self.expr(lhs, hint, out);
          if operator::calls_fn(&lty) {
            return self.operator_fn_call(op.symbol(), name, l, &lty, Some(rhs), hint, at, out);
          }
          let ((l, lty), (r, rty)) = self.pair_right(l, lty, lhs.span, rhs, hint, out);
          return self.bin_result(*op, l, &lty, r, &rty, at, out);
        }
        // `v[a..b] == w` compares in place when nothing can change `v`
        // before the comparison is done.
        let views = op.is_comparison() && !has_call(lhs) && !has_call(rhs);
        let ((l, lty), (r, rty)) = self.pair(lhs, rhs, views, hint, out);
        self.bin_result(*op, l, &lty, r, &rty, at, out)
      }
      ExprKind::Cast(inner, ty) => {
        let to = self.resolve(ty);
        let usize_ty = Ty::Int(IntTy::Usize);
        let u64_ty = Ty::Int(IntTy::U64);
        let hint = match (&to, &inner.kind) {
          // An address is a `usize`. A `try` may give a pointer instead.
          (Ty::Ptr(_), kind) if !matches!(kind, ExprKind::Try(_)) => Some(&usize_ty),
          // Too large for an `i64`, a literal's own type.
          (_, ExprKind::Int(v)) if i64::try_from(*v).is_err() => Some(&u64_ty),
          _ => None,
        };
        let (op, from) = self.expr(inner, hint, out);
        let bytes = Ty::bytes();
        if from == Ty::Error || to == Ty::Error {
          bad()
        } else if (from == Ty::Str && to == bytes) || (from == bytes && to == Ty::Str) {
          let call = if to == Ty::Str { "utf8" } else { "bytes" };
          let msg = format!(
            "`as` converts only numbers and pointers; a `{}` converts to a `{}` with `.{call}()`",
            self.name(&from),
            self.name(&to)
          );
          self.err(e.span, msg);
          bad()
        } else if matches!(from, Ty::Ptr(_)) || matches!(to, Ty::Ptr(_)) {
          let address = |t: &Ty| matches!(t, Ty::Int(IntTy::Usize | IntTy::U64));
          let to_address = matches!(from, Ty::Ptr(_)) && address(&to);
          // A `Shared` handle travels through C as a user-data pointer,
          // C's `void *`, and comes back as a new handle.
          let void = Ty::Ptr(Rc::new(Ty::Int(IntTy::U8)));
          let handle = (matches!(from, Ty::Shared(_)) && to == void)
            || (from == void && matches!(to, Ty::Shared(_)));
          let fits = to_address
            || handle
            || (matches!(from, Ty::Ptr(_)) && matches!(to, Ty::Ptr(_)))
            || (address(&from) && matches!(to, Ty::Ptr(_)));
          if !fits {
            let msg = format!(
              "a pointer converts only to another `ptr`, to and from a `usize` or `u64`, and between `ptr[u8]` and a `Shared`, not `{}` to `{}`",
              self.name(&from),
              self.name(&to)
            );
            self.err(e.span, msg);
            return bad();
          }
          // Reading an address is safe; making a pointer, or a handle
          // from one, is not.
          if !to_address {
            let what = if matches!(to, Ty::Shared(_)) {
              "making a `Shared` handle from a pointer"
            } else {
              "making a pointer from another value"
            };
            self.require_unsafe(e.span, what);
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
      ExprKind::If {
        binds,
        cond,
        then,
        els,
      } => self.if_value(binds.as_deref(), cond, then, els, hint, e.span, out),
      ExprKind::Try(inner) => self.try_expr(inner, hint, e.span, out),
      // `unsafe { p[a..b] }` or `unsafe { p[r] }` alone is lowered in
      // place, so that it can still be a view.
      ExprKind::Unsafe(b) if let Some(inner) = unsafe_index(b) => {
        self.unsafe_depth += 1;
        self.next.view = view;
        let r = self.expr(inner, hint, out);
        self.unsafe_depth -= 1;
        r
      }
      ExprKind::Unsafe(b) => self.unsafe_value(b, hint.cloned(), e.span, out),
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
        if let Some(done) = self.in_place(callee, None, args, e.span, out) {
          return done;
        }
        self.call(callee, None, args, hint, e.span, out)
      }
      ExprKind::MethodCall { recv, name, args } => {
        if let Some(eid) = self.enum_named(recv) {
          return self.variant(eid, name, args, hint, e.span, out);
        }
        if let Some(done) = self.in_place(name, Some(recv), args, e.span, out) {
          return done;
        }
        self.call(name, Some(recv), args, hint, e.span, out)
      }
      ExprKind::StructLit { name, fields } => {
        self.struct_literal(name, fields, hint, lending, e.span, out)
      }
      ExprKind::ArrayLit(elems) => {
        // The required type decides between a fixed array and a `Vec`.
        let (elem_hint, as_vec) = match hint {
          Some(Ty::Array(elem, _)) => (Some((**elem).clone()), false),
          Some(Ty::Vec(elem)) => (Some((**elem).clone()), !fixed),
          _ => (None, !fixed),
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
            // The type it was given is already reported.
            _ if hint.is_some_and(Ty::has_error) => bad(),
            _ => {
              self.err(
                                e.span,
                                "cannot tell what type this empty `[]` is; give it one, for example `let v: Vec[i32] = []`",
                            );
              bad()
            }
          };
        };
        let start = out.len();
        // A literal first, as in `[0, half]`, takes the type of the first
        // element with one of its own, as the other side of `1 + x` gives
        // the `1` its type.
        let mut early = None;
        let mut elem_hint = elem_hint;
        if elem_hint.is_none()
          && let Some(literal) = untyped(first)
        {
          self.next.lending = lending;
          if let Some((elem, fits)) = self.typed_neighbour(literal, rest.iter().enumerate()) {
            elem_hint = fits.then(|| elem.ty.clone());
            early = Some(elem);
          }
        }
        self.next.lending = lending;
        let (op, elem_ty) = self.expr(first, elem_hint.as_ref(), out);
        let mut ops = vec![self.pin(op, &elem_ty, rest.iter().any(has_call), first.span, out)];
        for (i, elem) in rest.iter().enumerate() {
          self.next.lending = lending;
          let (op, ty) = match early.take_if(|e| e.index == i) {
            Some(mut e) => {
              out.append(&mut e.code);
              (e.op, e.ty)
            }
            None => self.expr(elem, Some(&elem_ty), out),
          };
          self.expect(&ty, &elem_ty, elem.span);
          ops.push(self.pin(op, &ty, rest[i + 1..].iter().any(has_call), elem.span, out));
        }
        if as_vec {
          // A constant's own `Vec` is worked out from its elements.
          let static_data = self.constant != Some(ConstUse::Compiled);
          let rv = match vec_consts(self.g, &elem_ty, &ops, &out[start..], &self.f.locals)
            .filter(|_| static_data)
          {
            Some(values) => {
              out.truncate(start);
              Rvalue::VecConst(values)
            }
            None => Rvalue::VecNew(ops),
          };
          self.array_value(elem_ty, None, rv, e.span, out)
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
          Some(Ty::Vec(elem)) => (Some((**elem).clone()), !fixed),
          _ => (None, true),
        };
        // A `Vec`'s length can be worked out when the program runs. A
        // constant one is still checked when it is compiled.
        if as_vec && const_form(self.g, len, ConstUse::Compiled).is_err() {
          let (op, elem_ty) = self.expr(value, elem_hint.as_ref(), out);
          let op = self.pin(op, &elem_ty, has_call(len), value.span, out);
          let (n, n_ty) = self.expr(len, Some(&Ty::Int(IntTy::I64)), out);
          let usize_ty = Ty::Int(IntTy::Usize);
          let n = match n_ty {
            Ty::Error => return bad(),
            Ty::Int(IntTy::Usize) => n,
            // A negative length traps, as `n as usize` does.
            Ty::Int(_) => {
              let rv = Rvalue::Cast {
                value: n,
                from: n_ty,
                to: usize_ty.clone(),
              };
              self.temp(out, usize_ty, rv, len.span)
            }
            _ => {
              let msg = format!("a length must be an integer, found `{}`", self.name(&n_ty));
              self.err(len.span, msg);
              return bad();
            }
          };
          return self.array_value(elem_ty, None, Rvalue::VecRepeat(op, n), e.span, out);
        }
        let Some(n) = const_len(self.g, len, self.diags) else {
          return bad();
        };
        if n == 0 && !as_vec {
          self.err(e.span, "zero-length arrays are not supported yet");
          return bad();
        }
        let (op, elem_ty) = self.expr(value, elem_hint.as_ref(), out);
        if as_vec {
          let n = Operand::Int(n as i128, IntTy::Usize);
          self.array_value(elem_ty, None, Rvalue::VecRepeat(op, n), e.span, out)
        } else {
          self.array_value(elem_ty, Some(n), Rvalue::Repeat(op, n), e.span, out)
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
  /// side takes the type of the other side. With `views`, both are only
  /// read until the pair is used and neither makes a call, so either can
  /// be a view.
  pub(super) fn pair(
    &mut self,
    lhs: &Expr,
    rhs: &Expr,
    views: bool,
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
    if untyped(lhs).is_some() && untyped(rhs).is_none() {
      // Type the right side first, but keep its code after the left side's.
      let mut rhs_ir = Vec::new();
      self.next.view = views;
      let r = self.expr(rhs, hint, &mut rhs_ir);
      self.next.view = views;
      let l = self.expr(lhs, or_hint(&r.1).as_ref(), out);
      out.append(&mut rhs_ir);
      (l, r)
    } else {
      self.next.view = views;
      let (l, lty) = self.expr(lhs, hint, out);
      self.next.view = views;
      self.pair_right(l, lty, lhs.span, rhs, hint, out)
    }
  }

  /// The rest of `pair` once the left side is lowered: the right side
  /// takes its type.
  pub(super) fn pair_right(
    &mut self,
    l: Operand,
    lty: Ty,
    lhs_span: Span,
    rhs: &Expr,
    hint: Option<&Ty>,
    out: &mut Vec<ir::Stmt>,
  ) -> ((Operand, Ty), (Operand, Ty)) {
    let l = self.pin(l, &lty, has_call(rhs), lhs_span, out);
    let want = if lty == Ty::Error {
      hint.cloned()
    } else {
      Some(lty.clone())
    };
    let r = self.expr(rhs, want.as_ref(), out);
    ((l, lty), r)
  }

  #[allow(clippy::too_many_arguments)]
  pub(super) fn bin_result(
    &mut self,
    op: BinOp,
    l: Operand,
    lty: &Ty,
    r: Operand,
    rty: &Ty,
    at: OpAt,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let span = at.span;
    if *lty == Ty::Error || *rty == Ty::Error {
      return bad();
    }
    // The right side of `v == a` became a `Vec` to match the left.
    if let (Ty::Array(elem, n), Ty::Vec(other)) = (lty, rty)
      && op.is_comparison()
      && elem == other
    {
      let (l, lty) = self.array_as_vec(l, elem, *n, true, span, out);
      return self.bin_result(op, l, &lty, r, rty, at, out);
    }
    if lty != rty {
      let mut msg = format!(
        "`{}` needs operands of the same type, found `{}` and `{}`",
        op.symbol(),
        self.name(lty),
        self.name(rty)
      );
      // `2.0 * v` would need a `mul` for the number.
      if let Some(name) = op.operator_fn()
        && operator::calls_fn(rty)
        && !operator::calls_fn(lty)
      {
        msg = format!(
          "{msg}; `{}` calls the `{name}` of its left side's type, so put the `{}` on the left",
          op.symbol(),
          self.name(rty)
        );
      }
      self.err(span, msg);
      return bad();
    }
    let compared_here = lty.is_numeric() || matches!(lty, Ty::Bool | Ty::Str);
    if matches!(op, BinOp::Eq | BinOp::Ne) && !compared_here {
      return self.eq_call(op, l, r, lty, at, out);
    }
    if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) && !lty.is_numeric() {
      return self.compare_call(op, l, r, lty, at, out);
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
      let pieces = vec![ir::Piece::Str(l), ir::Piece::Str(r)];
      let rv = Rvalue::Concat {
        pieces,
        take: false,
      };
      let joined = self.temp(out, Ty::Str, rv, span);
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

  /// A call of one of the functions in `IN_PLACE`, written where it is.
  /// `recv` is the receiver of `recv.f(args)`, which is the first argument.
  fn in_place(
    &mut self,
    name: &Ident,
    recv: Option<&Expr>,
    args: &[Arg],
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> Option<(Operand, Ty)> {
    if !IN_PLACE.contains(&name.name.as_str()) {
      return None;
    }
    if let Some(&(_, id)) = self.g.overloads.named(&name.name).first() {
      self.g.note_func(name.span, id);
    }
    let args: Vec<(&Expr, bool)> = recv
      .map(|r| (r, false))
      .into_iter()
      .chain(args.iter().map(|a| (&a.expr, a.is_mut)))
      .collect();
    Some(match name.name.as_str() {
      "print" => self.print(&args, span, out),
      "assert" => self.assert(&args, span, out),
      _ => self.assert_eq(&args, span, out),
    })
  }

  /// Each argument is an expression, and whether it was written `mut`.
  fn print(
    &mut self,
    args: &[(&Expr, bool)],
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let [(arg, _)] = args else {
      self.err(span, "`print` takes one argument");
      return bad();
    };
    let (op, ty) = self.expr(arg, None, out);
    match ty {
      Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str => {
        self.push(out, span, ir::StmtKind::Print(op, ty));
      }
      Ty::Error => {}
      Ty::Unit => self.err(
        arg.span,
        "`print` needs a value, but this call returns none",
      ),
      // Anything else is printed as its `str` gives it, found as `==`
      // finds `eq`. A fixed array has that of a `Vec`.
      _ => {
        let (op, ty) = match &ty {
          Ty::Array(elem, n) => self.array_as_vec(op, elem, *n, true, arg.span, out),
          _ => (op, ty),
        };
        if let Some(text) = self.operator_call(
          "`print`",
          "str",
          Ty::Str,
          vec![op],
          &ty,
          OpAt::whole(arg.span),
          out,
        ) {
          self.push(out, span, ir::StmtKind::Print(text, Ty::Str));
        }
      }
    }
    (Operand::Bool(false), Ty::Unit)
  }

  /// `assert(cond)` traps with `assertion failed` unless the condition holds.
  fn assert(
    &mut self,
    args: &[(&Expr, bool)],
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let &[(arg, is_mut)] = args else {
      self.err(span, "`assert` takes one argument, a `bool`");
      return bad();
    };
    if is_mut {
      self.err(
        arg.span,
        "`assert` only reads its argument, so it takes no `mut`",
      );
    }
    let (op, ty) = self.expr(arg, Some(&Ty::Bool), out);
    self.expect(&ty, &Ty::Bool, arg.span);
    self.fail_unless(op, Vec::new(), false, None, span, out);
    // `assert(false)` always traps, so it leaves like `return`.
    if matches!(arg.kind, ExprKind::Bool(false)) {
      self.leaving.insert(span);
      self.push(out, span, ir::StmtKind::Unreachable);
    }
    (Operand::Bool(false), Ty::Unit)
  }

  /// `assert_eq(a, b)` traps unless `a == b`, and the trap shows both values
  /// when their type has `str`.
  fn assert_eq(
    &mut self,
    args: &[(&Expr, bool)],
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let &[(a, _), (b, _)] = args else {
      self.err(span, "`assert_eq` takes two arguments, which must be equal");
      return bad();
    };
    for &(arg, is_mut) in args {
      if is_mut {
        self.err(
          arg.span,
          "`assert_eq` only reads its arguments, so it takes no `mut`",
        );
      }
    }
    let ((l, lty), (r, rty)) = self.pair(a, b, false, None, out);
    let (equal, ty) = self.bin_result(
      BinOp::Eq,
      l.clone(),
      &lty,
      r.clone(),
      &rty,
      OpAt::whole(span),
      out,
    );
    if ty == Ty::Error {
      return (Operand::Bool(false), Ty::Unit);
    }
    // The values as text, made only when the assertion fails.
    let mut fail = Vec::new();
    let shown = match &lty {
      Ty::Str => Some((l, r, true)),
      // A `Vec[T]` has a `str` only when `T` does, so the whole trait is
      // checked, not just that a function is there.
      _ if satisfies(self.g, self.bounds, &lty, self.g.str_trait, &mut Vec::new()).is_ok() => {
        let lt = self.operator_call(
          "`assert_eq`",
          "str",
          Ty::Str,
          vec![l],
          &lty,
          OpAt::whole(span),
          &mut fail,
        );
        let rt = self.operator_call(
          "`assert_eq`",
          "str",
          Ty::Str,
          vec![r],
          &lty,
          OpAt::whole(span),
          &mut fail,
        );
        lt.zip(rt).map(|(lt, rt)| (lt, rt, false))
      }
      _ => None,
    };
    self.fail_unless(equal, fail, true, shown, span, out);
    (Operand::Bool(false), Ty::Unit)
  }

  /// Runs `fail` and then traps unless `cond` holds.
  fn fail_unless(
    &mut self,
    cond: Operand,
    mut fail: Vec<ir::Stmt>,
    differ: bool,
    shown: Option<(Operand, Operand, bool)>,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) {
    self.push(&mut fail, span, ir::StmtKind::AssertFail { differ, shown });
    let failed = self.temp(out, Ty::Bool, Rvalue::Not(cond), span);
    self.push(out, span, ir::StmtKind::If(failed, fail, Vec::new()));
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
    at: OpAt,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let span = at.span;
    let what = format!("`{}`", op.symbol());
    let Some(equal) = self.operator_call(&what, "eq", Ty::Bool, vec![l, r], ty, at, out) else {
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
    at: OpAt,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let span = at.span;
    let order = Ty::Enum(self.g.order, Vec::new());
    let what = format!("`{}`", op.symbol());
    let Some(result) = self.operator_call(&what, "compare", order.clone(), vec![l, r], ty, at, out)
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
  /// `eq` for `==`, `compare` for `<` and `str` for `print`. Each of the
  /// arguments has the type `ty`. Reports why there is none, naming the
  /// operator as `what`.
  #[allow(clippy::too_many_arguments)]
  fn operator_call(
    &mut self,
    what: &str,
    name: &str,
    ret: Ty,
    args: Vec<Operand>,
    ty: &Ty,
    at: OpAt,
    out: &mut Vec<ir::Stmt>,
  ) -> Option<Operand> {
    let g = self.g;
    let span = at.span;
    if self.refuse_call_in_constant(what, name, ty, span) {
      return None;
    }
    let shown = self.name(ty);
    let shown_ret = self.name(&ret);
    let arity = args.len();
    let names: &[&str] = if arity == 1 { &["x"] } else { &["a", "b"] };
    let params = names
      .iter()
      .map(|p| format!("{p}: {shown}"))
      .collect::<Vec<_>>()
      .join(", ");
    let wanted = format!("fn {name}({params}): {shown_ret}");
    let want = vec![ty.clone(); arity];
    let args: Vec<_> = args.into_iter().map(ir::Arg::Value).collect();
    let required = |args| Rvalue::Required {
      name: name.to_string(),
      params: want.clone(),
      ret: ret.clone(),
      args,
    };
    let rv = match find_fn(
      g,
      self.bounds,
      name,
      ty,
      Reach::Type,
      &mut traits::arity(g, arity, ty),
    ) {
      Some(Found::Required(req)) => {
        let sig = req.sig_for(ty);
        let fits = sig.params.len() == arity
          && sig.params.iter().all(|p| !p.is_mut && p.ty == *ty)
          && sig.ret == ret;
        fits.then(|| required(args))
      }
      Some(Found::Func(fid)) => {
        if let Some(op) = at.op {
          g.note_func(op, fid);
        }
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
            format!("{what} cannot be applied to `{shown}`: {why}"),
          );
          return None;
        }
        Some(required(args))
      }
      None => {
        let fix = self.missing_fn_fix(name, ty, &wanted);
        self.err(
          span,
          format!("{what} cannot be applied to `{shown}`; {fix}"),
        );
        return None;
      }
    };
    let Some(rv) = rv else {
      let msg = format!(
        "{what} needs `{wanted}`, but the `{name}` for `{shown}` has a different signature"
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
    // A variant with no payload, `Tree.Leaf`, is in a static box that
    // every use shares, rather than a box of its own.
    if let (
      Operand::Local(id),
      Some(ir::Stmt {
        kind: ir::StmtKind::Let(made, Rvalue::Variant(idx, payload)),
        ..
      }),
    ) = (&op, out.last())
      && made == id
      && payload.is_empty()
    {
      let idx = *idx;
      out.pop();
      return self.temp(out, rc, Rvalue::RcConst(idx), span);
    }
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
    g.note(
      name.span,
      g.defs.variants[eid][idx],
      NameKind::Variant,
      None,
    );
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

  /// The `fn from(e: E): F` that `try` calls to turn an error of type `E`
  /// into the function's error type `F`, with its type arguments. It is in
  /// the package of `F` or of `E`, as a type's `eq` is in the type's
  /// package, `pub` or not, and can be generic. Both having one is an
  /// error, as for a call that could mean two functions.
  fn find_from(&mut self, from: &Ty, to: &Ty, span: Span) -> Option<(usize, Vec<Ty>)> {
    let g = self.g;
    let mut pkgs = vec![g.tt.pkg_of(to), g.tt.pkg_of(from)];
    pkgs.dedup();
    let found: Vec<(usize, usize, Vec<Ty>)> = pkgs
      .into_iter()
      .filter_map(|pkg| {
        g.overloads
          .named(&key(pkg, "from"))
          .iter()
          .find_map(|&(_, fid)| {
            let sig = &g.sigs[fid];
            if sig.params.iter().any(|p| p.is_mut) {
              return None;
            }
            let params = sig.params.iter().map(|p| &p.ty);
            let want = [from.clone()];
            let type_args = instantiate(sig.type_params.len(), params, &sig.ret, &want, to)?;
            Some((pkg, fid, type_args))
          })
      })
      .collect();
    if let [(a, _, _), (b, _, _)] = &found[..] {
      let msg = format!(
        "`try` could convert `{}` to `{}` with the `from` of package `{}` or of package `{}`; remove one",
        self.name(from),
        self.name(to),
        g.pkgs.names[*a],
        g.pkgs.names[*b]
      );
      self.err(span, msg);
    }
    let (_, fid, type_args) = found.into_iter().next()?;
    self.check_bounds(&g.sigs[fid], &type_args, span);
    Some((fid, type_args))
  }

  /// `try e` on a `Result` or `Option`: the value of an `Ok` or `Some`, or
  /// else a return of the `Err`, or of `None`, from the function. The
  /// function returns the same kind of enum. For a `Result` with another
  /// error type, a `from` converts the error; see `find_from`.
  fn try_expr(
    &mut self,
    inner: &Expr,
    hint: Option<&Ty>,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let g = self.g;
    let enum_named = |name: &str| match g.types.get(name) {
      Some(TypeDef::Enum(id)) => *id,
      _ => panic!("the prelude must declare `{name}`"),
    };
    let (option, result) = (enum_named("Option"), enum_named("Result"));
    // The operand has the type the function returns, but holding the value
    // wanted here, which is unknown without a hint.
    let (ret, infer_ret) = self.ret();
    let want = match &ret {
      Ty::Enum(id, rargs) if !infer_ret && (*id == option || *id == result) => {
        let mut wargs = rargs.clone();
        wargs[0] = hint.cloned().unwrap_or(Ty::Error);
        Some(Ty::Enum(*id, wargs))
      }
      _ => None,
    };
    if let ExprKind::Name(n) = &inner.kind
      && let Meaning::Fns(fids) = self.meaning(n, inner.span)
    {
      let takes = fids.iter().any(|&f| !g.sigs[f].params.is_empty());
      let args = if takes { "..." } else { "" };
      let msg = format!("`{n}` is a function; to call it, write `{n}({args})`");
      self.err(inner.span, msg);
      return bad();
    }
    let (op, ty) = self.expr(inner, want.as_ref(), out);
    if ty == Ty::Error {
      return bad();
    }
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
    let mut convert = None;
    let fits = match &ret {
      _ if infer_ret => {
        self.err(
                    span,
                    "`try` returns from this closure, so write its return type: `fn(...): Result[T, E] { ... }`",
                );
        return bad();
      }
      Ty::Error => true,
      Ty::Enum(rid, rargs) if *rid == eid => {
        if !is_result || rargs[1] == args[1] || rargs[1] == Ty::Error {
          true
        } else {
          convert = self.find_from(&args[1], &rargs[1], span);
          convert.is_some()
        }
      }
      _ => false,
    };
    if !fits {
      let want = if is_result {
        format!("Result[_, {}]", self.name(&args[1]))
      } else {
        "Option[_]".to_string()
      };
      let found = if ret == Ty::Unit {
        "returns nothing".to_string()
      } else {
        format!("returns `{}`", self.name(&ret))
      };
      let mut msg = format!(
        "`try` returns the {} from the function, which needs to return `{want}`, but it {found}",
        if is_result { "`Err`" } else { "`None`" },
      );
      if let Ty::Enum(rid, rargs) = &ret
        && *rid == eid
        && is_result
      {
        // A `from` can go only where one of the two types is declared,
        // and the program can add one only to its own packages.
        let mut homes: Vec<String> = [&rargs[1], &args[1]]
          .iter()
          .filter(|t| t.is_declared())
          .map(|t| g.tt.pkg_of(t))
          .filter(|&p| p != PRELUDE_PKG && p < g.pkgs.std_base)
          .map(|p| format!("`{}`", g.pkgs.names[p]))
          .collect();
        homes.dedup();
        let (from, to) = (self.name(&args[1]), self.name(&rargs[1]));
        if homes.is_empty() {
          msg += &format!(
            "; neither `{from}` nor `{to}` is declared in this program, so no `from` can convert one to the other: take the error apart with a `match`, or give the function an error type of your own, with a `fn from(e: {from})`"
          );
        } else {
          msg += &format!(
            "; to convert the error, define `fn from(e: {from}): {to}` in package {}",
            homes.join(" or ")
          );
        }
      }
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
    let payload = |this: &mut Self, variant: usize, out: &mut Vec<ir::Stmt>| {
      let (rv, ty) = this.payload(&place, eid, args, variant);
      (this.temp(out, ty.clone(), rv, span), ty)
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
        let (mut err, mut err_ty) = payload(self, fail, &mut leave);
        let Ty::Enum(_, rargs) = &ret else {
          unreachable!()
        };
        if let Some((fid, type_args)) = convert {
          let to = rargs[1].clone();
          let call = Rvalue::Call(fid, type_args, vec![ir::Arg::Value(err)]);
          err = self.temp(&mut leave, to.clone(), call, span);
          err_ty = to;
        }
        let (_, boxed) = boxed_field(&g.tt.enums[eid].variants[fail].payload[0].subst(rargs));
        vec![self.box_field(err, &err_ty, boxed, span, &mut leave)]
      } else {
        Vec::new()
      };
      let value = self.temp(&mut leave, ret.clone(), Rvalue::Variant(fail, ops), span);
      self.leave(Some(value), span, &mut leave);
    }
    self.push(out, span, ir::StmtKind::If(differs, leave, Vec::new()));
    payload(self, ok, out)
  }

  /// Reads the payload of a variant of the enum at `place`, looking
  /// through its box.
  pub(super) fn payload(
    &self,
    place: &Place,
    eid: usize,
    args: &[Ty],
    variant: usize,
  ) -> (Rvalue, Ty) {
    let mut src = place.clone();
    src.proj.push(Proj::Payload { variant, field: 0 });
    let ty = match self.g.tt.enums[eid].variants[variant].payload[0].subst(args) {
      Ty::Rc(inner) => {
        src.proj.push(Proj::Deref);
        (*inner).clone()
      }
      ty => ty,
    };
    (Rvalue::Read(src), ty)
  }

  /// `o.unwrap()` on an `Option` or a `Result`: the value, read in place,
  /// after a check that traps at the call, showing a `Result`'s error.
  pub(super) fn unwrap(
    &mut self,
    op: Operand,
    ty: Ty,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> Rvalue {
    let g = self.g;
    let mut pi = self
      .temp_place(op, ty, span, out)
      .expect("the argument has a type");
    unbox(&mut pi);
    let place = pi.place;
    let Ty::Enum(eid, args) = &pi.ty else {
      unreachable!("`unwrap` takes an `Option` or a `Result`")
    };
    let variant = |name: &str| {
      let variants = &g.tt.enums[*eid].variants;
      variants.iter().position(|v| v.name == name).unwrap()
    };
    let is_result = g.tt.enums[*eid].name == "Result";
    let ok = variant(if is_result { "Ok" } else { "Some" });
    let mut fail = Vec::new();
    let (what, error) = if is_result {
      let (rv, err_ty) = self.payload(&place, *eid, args, variant("Err"));
      let err = self.temp(&mut fail, err_ty.clone(), rv, span);
      let text = match &err_ty {
        Ty::Str => Some(err),
        _ if satisfies(g, self.bounds, &err_ty, g.str_trait, &mut Vec::new()).is_ok() => self
          .operator_call(
            "`unwrap`",
            "str",
            Ty::Str,
            vec![err],
            &err_ty,
            OpAt::whole(span),
            &mut fail,
          ),
        _ => None,
      };
      ("`unwrap` of a `Result.Err`", text)
    } else {
      ("`unwrap` of `Option.None`", None)
    };
    self.push(&mut fail, span, ir::StmtKind::Trap { what, error });
    let tag_ty = Ty::Int(IntTy::U32);
    let tag = self.temp(out, tag_ty.clone(), Rvalue::Tag(place.clone()), span);
    let differs = self.temp(
      out,
      Ty::Bool,
      Rvalue::Bin(BinOp::Ne, tag, Operand::Int(ok as i128, IntTy::U32), tag_ty),
      span,
    );
    self.push(out, span, ir::StmtKind::If(differs, fail, Vec::new()));
    self.payload(&place, *eid, args, ok).0
  }

  pub(super) fn struct_literal(
    &mut self,
    name: &Ident,
    fields: &[(Ident, Expr)],
    hint: Option<&Ty>,
    lending: bool,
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
    if def.pkg != g.pkg_at(name.span) && def.pkg != PRELUDE_PKG && def.field_pubs.contains(&false) {
      self.err(
        name.span,
        format!(
          "`{}` has fields that are not `pub`, so only package `{}` can write one as a literal",
          def.name, g.pkgs.names[def.pkg]
        ),
      );
    }
    if def.union {
      return self.union_literal(sid, fields, lending, span, out);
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
      let fdef = g.defs.fields[sid][idx];
      g.note(fname.span, fdef, NameKind::Field, Some(&def.fields[idx].1));
      let (fty, boxed) = boxed_field(&def.fields[idx].1);
      if let Ty::Ptr(elem) = fty
        && !fty.has_params()
      {
        let (op, got) = self.ptr_field(value, fty, elem, lending, out);
        ops[idx] = Some(op);
        self.expect(&got, fty, value.span);
        continue;
      }
      self.next.lending = lending;
      let (op, got) = match fty {
        Ty::Error => self.expr_as(value, fty, out),
        _ => self.expr(value, Some(&inf.hint(fty)), out),
      };
      self.unify(&mut inf, fty, &got, value.span);
      let later_calls = fields[i + 1..].iter().any(|(_, v)| has_call(v));
      let op = self.pin(op, &got, later_calls, value.span, out);
      ops[idx] = Some(self.box_field(op, &got, boxed, value.span, out));
    }
    // A field left out takes its default, built here as a constant is.
    let mut defaults_failed = false;
    for (idx, op) in ops.iter_mut().enumerate() {
      if op.is_none() && has_default(g, sid, idx) {
        match field_default(g, sid, idx, self.diags) {
          Some(value) => *op = Some(self.const_build(&value, span, out)),
          None => defaults_failed = true,
        }
      }
    }
    // A default with an error has been reported where it is written.
    let missing: Vec<String> = def
      .fields
      .iter()
      .zip(&ops)
      .enumerate()
      .filter(|(idx, (_, op))| op.is_none() && !has_default(g, sid, *idx))
      .map(|(_, ((n, _), _))| format!("`{n}`"))
      .collect();
    if !missing.is_empty() {
      self.err(
        span,
        format!("`{}` literal is missing {}", def.name, missing.join(", ")),
      );
      return bad();
    }
    if defaults_failed {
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

  /// A literal of a `@union` struct, which sets one of its fields.
  fn union_literal(
    &mut self,
    sid: usize,
    fields: &[(Ident, Expr)],
    lending: bool,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let g = self.g;
    let def = &g.tt.structs[sid];
    let [(fname, value)] = fields else {
      let msg = format!(
        "a `{}` literal sets one field, since the fields of a `@union` struct share their bytes",
        def.name
      );
      self.err(span, msg);
      for (_, value) in fields {
        self.expr(value, None, out);
      }
      return bad();
    };
    let Some(idx) = def.fields.iter().position(|(n, _)| *n == fname.name) else {
      self.err(
        fname.span,
        format!("struct `{}` has no field `{}`", def.name, fname.name),
      );
      self.expr(value, None, out);
      return bad();
    };
    g.note(
      fname.span,
      g.defs.fields[sid][idx],
      NameKind::Field,
      Some(&def.fields[idx].1),
    );
    let fty = def.fields[idx].1.clone();
    let (op, got) = match &fty {
      Ty::Ptr(elem) => self.ptr_field(value, &fty, &elem.clone(), lending, out),
      _ => {
        self.next.lending = lending;
        self.expr(value, Some(&fty), out)
      }
    };
    self.expect(&got, &fty, value.span);
    let ty = Ty::Struct(sid, Vec::new());
    (self.temp(out, ty.clone(), Rvalue::Union(idx, op), span), ty)
  }

  /// The value of a `ptr[elem]` field of a struct literal: a pointer, or,
  /// in the arguments of an `extern fn` call, a value lent to C for the
  /// call as an argument would be. What it lends lives until the call
  /// returns, which the ownership pass sees through the `Lend`.
  fn ptr_field(
    &mut self,
    value: &Expr,
    fty: &Ty,
    elem: &Rc<Ty>,
    lending: bool,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    // As for a `ptr` parameter: a call, such as `c.null()`, gives the
    // pointer, and a `[...]` is a fixed array to lend, in the caller's
    // frame, or a `Vec` when its length is not known.
    let want = match &value.kind {
      ExprKind::Try(_) => Ty::Error,
      ExprKind::Call { .. } | ExprKind::MethodCall { .. } => fty.clone(),
      _ if lending && let Some(n) = literal_len(value) => Ty::Array(elem.clone(), n),
      ExprKind::ArrayLit(_) | ExprKind::ArrayRepeat(..) => Ty::Vec(elem.clone()),
      _ if lending => (**elem).clone(),
      _ => fty.clone(),
    };
    let want = match self.option_want(value, elem) {
      Some(option) if lending => option,
      _ => Some(want),
    };
    self.next.lending = lending;
    let (op, got) = self.expr(value, want.as_ref(), out);
    if got == *fty || got == Ty::Error {
      return (op, got);
    }
    if !lending {
      let msg = format!(
        "expected `{}`, found `{}`; a value is lent to a `ptr` field only in the arguments of an `extern fn` call, where it lives until the call returns; one inside an `Option.Some`, an `if` or a `match` there does not lend",
        self.name(fty),
        self.name(&got)
      );
      self.err(value.span, msg);
      return bad();
    }
    self.check_lend(&got, fty, false, true, value.span);
    // A copy, so that nothing else in the call changes what C reads.
    let op = self.pin(op, &got, true, value.span, out);
    let op = self.lend_operand(op, &got, fty, value.span, out);
    (
      self.temp(out, fty.clone(), Rvalue::Lend(op, got), value.span),
      fty.clone(),
    )
  }
}

/// Whether the expression is `v[a..b]`, or `unsafe { p[a..b] }`, which can
/// be a view where it is written.
pub(super) fn is_part(e: &Expr) -> bool {
  match &e.kind {
    ExprKind::Part(..) => true,
    ExprKind::Unsafe(b) => unsafe_index(b).is_some_and(is_part),
    _ => false,
  }
}

/// Whether the expression is a part, or would be if its index were a
/// `Range`: `v[r]`. Only its index's type tells, once that is known.
pub(super) fn may_be_part(e: &Expr) -> bool {
  match &e.kind {
    ExprKind::Part(..) | ExprKind::Index(_, _, None) => true,
    ExprKind::Unsafe(b) => unsafe_index(b).is_some(),
    _ => false,
  }
}

/// The part or the element that is all an `unsafe` block holds.
fn unsafe_index(b: &Block) -> Option<&Expr> {
  match &b.stmts[..] {
    [
      crate::ast::Stmt {
        kind: StmtKind::Expr(inner),
        ..
      },
    ] if matches!(inner.kind, ExprKind::Part(..) | ExprKind::Index(_, _, None)) => Some(inner),
    _ => None,
  }
}

/// The length of a `[...]` that is only lent to C for a call or looped
/// over, which can then be a fixed array in the function's frame rather
/// than a `Vec`: one with elements. An empty one stays a `Vec`, which lends
/// a pointer that is not null.
pub(super) fn literal_len(e: &Expr) -> Option<u64> {
  match &e.kind {
    ExprKind::ArrayLit(elems) if !elems.is_empty() => Some(elems.len() as u64),
    _ => None,
  }
}
