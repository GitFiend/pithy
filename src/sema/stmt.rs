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

/// What an expression says of its own type, from least to most.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Says {
  /// Not enough, whatever it holds: `Option.None`, `[]`, `Result.Ok(1)`.
  Nothing,
  /// It is a number literal, whose type the context picks.
  Number,
  /// It may take checking it to know.
  Something,
  /// It has a type that nothing around it could change.
  Fixed,
}

impl<'a> FnCx<'a> {
  pub(super) fn block(&mut self, b: &Block, out: &mut Vec<ir::Stmt>) {
    self.f.scopes.push(HashMap::new());
    self.stmts(&b.stmts, out);
    self.f.scopes.pop();
  }

  /// Checks statements in order. A line after one that always leaves is
  /// checked like any other, but emits nothing, since it cannot run.
  /// Finding such lines is left to a tool run once the code works, rather
  /// than failing a compile while it is being written.
  pub(super) fn stmts(&mut self, stmts: &[Stmt], out: &mut Vec<ir::Stmt>) {
    let mut dead = Vec::new();
    let mut left = false;
    for s in stmts {
      self.stmt(s, if left { &mut dead } else { &mut *out });
      let loops = !self.f.breaks.is_empty() || self.f.loop_body.is_some();
      left = left || self.stmt_exits(s, loops);
    }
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
      StmtKind::Block(b) => {
        let mut body = Vec::new();
        self.block(b, &mut body);
        self.push(out, s.span, ir::StmtKind::Block(body));
      }
      StmtKind::Let { name, ty, init, .. } if name.name == "_" => {
        // `let _ = value` evaluates the value and releases it at once,
        // binding nothing, so it can be written any number of times.
        let want = ty.as_ref().map(|t| self.resolve(t));
        let got = match want {
          Some(want) => {
            let (_, got) = self.expr_as(init, &want, out);
            self.expect(&got, &want, init.span);
            got
          }
          None => self.expr(init, None, out).1,
        };
        self.check_kept(&got, init.span);
      }
      StmtKind::Let {
        name,
        mutable,
        ty,
        init,
      } => {
        let want = ty.as_ref().map(|t| self.resolve(t));
        let typed = want.is_some();
        let (op, ty) = match want {
          Some(want) => {
            let (op, got) = self.expr_as(init, &want, out);
            self.expect(&got, &want, init.span);
            (op, want)
          }
          None => self.expr(init, None, out),
        };
        let ty = if ty == Ty::Unit {
          self.err(init.span, "this call returns no value");
          Ty::Error
        } else {
          ty
        };
        let kind = if *mutable { VarKind::Var } else { VarKind::Let };
        let literal = match &init.kind {
          ExprKind::Unary(UnOp::Neg, inner) => &inner.kind,
          other => other,
        };
        let from_literal = !typed && matches!(literal, ExprKind::Int(_) | ExprKind::Float(_));
        // A place is read straight into the variable, not through a
        // temporary that is then moved, so that `own` can see that the
        // variable shares the place's count.
        let rv = match (out.last().map(|s| &s.kind), &op) {
          (Some(ir::StmtKind::Let(t, Rvalue::Read(_))), Operand::Local(id))
            if t == id && self.f.vars[*t].is_none() =>
          {
            let Some(ir::Stmt {
              kind: ir::StmtKind::Let(_, rv),
              ..
            }) = out.pop()
            else {
              unreachable!()
            };
            rv
          }
          _ => Rvalue::Use(op),
        };
        // `let g = s.value` can hold a value with a `drop`: it is only read,
        // as by a parameter, and `own` keeps the box until the block ends.
        let from_box = matches!(&rv, Rvalue::Read(p)
          if matches!(p.proj[..], [Proj::Deref]) && matches!(self.f.locals[p.local].ty, Ty::Shared(_)));
        let id = if !*mutable && from_box && self.g.has_drop(&ty) {
          self.declare(name, ty, VarKind::LetInBox)
        } else {
          self.declare(name, ty, kind)
        };
        if from_literal {
          let word = if *mutable { "var" } else { "let" };
          self.f.from_literal.insert(name.name.clone(), word);
        }
        self.push(out, s.span, ir::StmtKind::Let(id, rv));
      }
      StmtKind::LetElse {
        pat,
        init,
        else_block,
      } => self.let_else(pat, init, else_block, s.span, out),
      StmtKind::Assign {
        target,
        op,
        op_span,
        value,
      } => self.assign(target, op.map(|op| (op, *op_span)), value, s.span, out),
      StmtKind::Expr(e) => {
        // `try f(x)` alone checks a call for failure and drops what
        // it gave back, such as the `()` of a `Result[(), E]`.
        let call = |e: &Expr| matches!(e.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. });
        let used = match &e.kind {
          ExprKind::Try(inner) => call(inner),
          _ => call(e),
        };
        let (_, ty) = self.expr(e, None, out);
        // An expression with an error has been reported already.
        if !used && !self.value_tails.contains(&e.span) && ty != Ty::Error {
          self.err(
            e.span,
            "this expression is not used; only calls can be statements",
          );
        }
        self.check_kept(&ty, e.span);
      }
      StmtKind::If {
        binds,
        cond,
        then,
        els,
      } => {
        let mut then_ir = Vec::new();
        self.f.scopes.push(HashMap::new());
        let (c, held) = self.if_head(binds.as_deref(), cond, s.span, out, &mut then_ir);
        self.block(then, &mut then_ir);
        self.release(held);
        self.f.scopes.pop();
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
        self.f.breaks.push(false);
        self.block(body, &mut body_ir);
        let broke = self.f.breaks.pop() == Some(true);
        self.push(out, s.span, ir::StmtKind::Loop(body_ir));
        // `while true` with no `break` only ends by leaving the function.
        if matches!(cond.kind, ExprKind::Bool(true)) && !broke {
          self.leaving.insert(s.span);
          self.push(out, s.span, ir::StmtKind::Unreachable);
        }
      }
      StmtKind::For {
        var,
        start,
        end,
        body,
      } => {
        let ((lo, lo_ty), (hi, hi_ty)) = self.pair(start, end, false, None, out);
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
        self.count(var, ty, [lo, hi], body, s.span, out);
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
        if self.in_never() {
          let msg = format!(
            "function `{}` returns `never`, so it cannot `return`",
            self.fn_name
          );
          self.err(s.span, msg);
        }
        let (ret, infer_ret) = self.ret();
        let op = match value {
          // The first `return` of a closure with no stated return
          // type decides it. `ret` holds what is known of it.
          Some(e) if infer_ret => {
            let (op, ty) = self.expr(e, if ret == Ty::Error { None } else { Some(&ret) }, out);
            if ty == Ty::Unit {
              // `return f()` with an `f` that returns nothing returns
              // nothing too, after the call.
              self.set_ret(Ty::Unit);
              None
            } else {
              self.set_ret(ty);
              Some(op)
            }
          }
          None if infer_ret => {
            self.set_ret(Ty::Unit);
            None
          }
          Some(e) if ret == Ty::Unit => {
            // A call that returns nothing can be returned, as in Rust and
            // Swift: it runs, and the function returns nothing.
            let (_, ty) = self.expr(e, None, out);
            if ty != Ty::Unit && ty != Ty::Error {
              self.err(
                e.span,
                "this function has no return type, so it cannot return a value",
              );
            }
            None
          }
          Some(e) => {
            let (op, ty) = self.expr_as(e, &ret, out);
            self.expect(&ty, &ret, e.span);
            Some(op)
          }
          None => {
            if ret != Ty::Unit && ret != Ty::Error {
              let msg = format!("`return` needs a value of type `{}`", self.name(&ret));
              self.err(s.span, msg);
            }
            None
          }
        };
        self.leave(op, s.span, out);
      }
      // In a loop's body and outside the loops in it, they return.
      StmtKind::Break if self.f.breaks.is_empty() && self.f.loop_body.is_some() => {
        self.stop(STOPPED, s.span, out);
      }
      StmtKind::Continue if self.f.breaks.is_empty() && self.f.loop_body.is_some() => {
        let more = Some(Operand::Bool(true));
        self.push(out, s.span, ir::StmtKind::Return(more));
      }
      StmtKind::Break | StmtKind::Continue => {
        let is_break = matches!(s.kind, StmtKind::Break);
        if self.f.breaks.is_empty() {
          let word = if is_break { "break" } else { "continue" };
          self.err(s.span, format!("`{word}` outside of a loop"));
        } else if is_break && let Some(b) = self.f.breaks.last_mut() {
          *b = true;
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

  /// Reports a `Thread` that nothing keeps, whose thread would be cancelled
  /// as soon as it had started.
  fn check_kept(&mut self, ty: &Ty, span: Span) {
    if self.g.is_thread(ty) {
      self.err(
        span,
        "nothing keeps this thread's handle, and a thread is cancelled when its last handle goes; put it in a variable, as in `let t = thread.spawn(...)`, and `t.join()` it",
      );
    }
  }

  /// `for x in c` copies each element into `x` and borrows `c` for the body,
  /// so the body cannot change it. `for mut x in c` makes `x` the element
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
    let pi = if is_call(iter) {
      self.for_call(&[(var, is_mut)], iter, body, out)
    } else {
      self.loop_place(iter, is_mut, out)
    };
    let Some(mut pi) = pi else {
      return;
    };
    unbox(&mut pi);
    if self.is_range(&pi.ty) {
      if is_mut {
        self.err(var.span, NO_MUT_NUMBER);
      }
      // Read before the loop, so the body cannot move them.
      let ends = self.range_ends(&pi.place, iter.span, out);
      self.count(var, Ty::Int(IntTy::I64), ends, body, span, out);
      return;
    }
    self.for_elements(None, var, is_mut, pi, iter, body, span, out);
  }

  /// The loop `for var in lo..hi`, over numbers of type `ty`.
  fn count(
    &mut self,
    var: &Ident,
    ty: Ty,
    [lo, hi]: [Operand; 2],
    body: &Block,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) {
    self.f.scopes.push(HashMap::new());
    let id = self.declare(var, ty, VarKind::LoopVar);
    let mut body_ir = Vec::new();
    self.f.breaks.push(false);
    self.block(body, &mut body_ir);
    self.f.breaks.pop();
    self.f.scopes.pop();
    let kind = ir::StmtKind::ForRange {
      var: id,
      start: lo,
      end: hi,
      body: body_ir,
    };
    self.push(out, span, kind);
  }

  /// The place of the collection a loop goes over. A `[...]` written there
  /// is only looped over, so it is a fixed array in this function's frame
  /// rather than a `Vec` on the heap.
  fn loop_place(
    &mut self,
    iter: &Expr,
    is_mut: bool,
    out: &mut Vec<ir::Stmt>,
  ) -> Option<PlaceInfo> {
    // A loop over `v[a..b]` views the elements, and `v` is borrowed by
    // the loop as it would be by a loop over `v`.
    if super::expr::is_part(iter) {
      if is_mut {
        self.err(
          iter.span,
          "`v[a..b]` is read-only; a `for mut` loop over part of a `Vec` changes it by index: `for i in a..b { v[i] = ... }`",
        );
        return None;
      }
      self.next.view = true;
      let (op, ty) = self.expr(iter, None, out);
      return self.temp_place(op, ty, iter.span, out);
    }
    if super::expr::literal_len(iter).is_none() {
      // The body can change a variable the index uses, and the loop stays with
      // the collection it started on.
      self.next.view = super::expr::may_be_part(iter);
      let pi = self.lower_place(iter, true, out);
      self.next = Next::default();
      return pi;
    }
    self.next.fixed = true;
    let (op, ty) = self.expr(iter, None, out);
    self.temp_place(op, ty, iter.span, out)
  }

  /// The loop over the elements of the collection at `pi`, which `iter`
  /// wrote. With `index`, `for i, x in c` also gives each element's index,
  /// counting from 0, as an `i64`; either name can be `_`.
  #[allow(clippy::too_many_arguments)]
  fn for_elements(
    &mut self,
    index: Option<&Ident>,
    var: &Ident,
    is_mut: bool,
    mut pi: PlaceInfo,
    iter: &Expr,
    body: &Block,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) {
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
          "a loop over a `Map` needs two variables: `for key, value in map`",
        );
        return;
      }
      other => {
        let wanted = if index.is_some() {
          "a loop with two variables needs a `Map`, a `Vec`, a `String` or an array"
        } else {
          "`for` needs a `Vec`, a `String`, an array or a range"
        };
        let msg = format!("{wanted}, found `{}`", self.name(other));
        self.err(iter.span, msg);
        return;
      }
    };
    if is_mut && pi.ty == Ty::Str {
      self.err(
                iter.span,
                "cannot change the bytes of a `String` in place; change its `.bytes()` and convert back with `.utf8()`",
            );
    } else if is_mut {
      self.check_writable(&pi, iter.span, "mutably borrow");
    }
    // A view's place is the one it views.
    let viewed = (pi.place.proj.is_empty())
      .then(|| self.f.view_roots.get(&pi.place.local).cloned())
      .flatten();
    let borrowed = pi.var.is_some() || viewed.is_some();
    let path = viewed.unwrap_or_else(|| pi.path.clone());
    if borrowed && is_mut {
      self.f.locked.push((path, ELEMENT_LOOP));
    } else if borrowed {
      self.f.frozen.push((path, "for"));
    }

    let counter = self.new_local(None, usize_ty.clone(), None);
    let mut elem_place = place;
    elem_place.proj.push(Proj::Index(Operand::Local(counter)));
    let mut body_ir = Vec::new();
    self.f.scopes.push(HashMap::new());
    if let Some(index) = index.filter(|i| i.name != "_") {
      let i64_ty = Ty::Int(IntTy::I64);
      let id = self.declare(index, i64_ty.clone(), VarKind::LoopVar);
      let cast = Rvalue::Cast {
        value: Operand::Local(counter),
        from: usize_ty,
        to: i64_ty,
      };
      self.push(&mut body_ir, index.span, ir::StmtKind::Let(id, cast));
    }
    if index.is_some() && var.name == "_" {
      // Only the index is wanted.
    } else if is_mut {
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
    self.f.breaks.push(false);
    self.block(body, &mut body_ir);
    self.f.breaks.pop();
    self.f.scopes.pop();

    if borrowed && is_mut {
      self.f.locked.pop();
    } else if borrowed {
      self.f.frozen.pop();
    }
    let start = Operand::Int(0, IntTy::Usize);
    self.push(
      out,
      span,
      ir::StmtKind::ForRange {
        var: counter,
        start,
        end: len,
        body: body_ir,
      },
    );
  }

  /// `for k, v in m` visits the entries of a `Map` in no particular order,
  /// with `k` and `v` read-only copies. `for k, mut v in m` makes `v` the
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
    let pi = if is_call(iter) {
      self.for_call(&[(key, false), (value, is_mut)], iter, body, out)
    } else {
      self.loop_place(iter, is_mut, out)
    };
    let Some(mut pi) = pi else {
      return;
    };
    unbox(&mut pi);
    if self.is_range(&pi.ty) {
      self.err(iter.span, ONE_VARIABLE);
      return;
    }
    let Ty::Map(key_ty, value_ty) = &pi.ty else {
      // `for i, x in v`: each element and its index.
      self.for_elements(Some(key), value, is_mut, pi, iter, body, span, out);
      return;
    };
    let (key_ty, value_ty) = ((**key_ty).clone(), (**value_ty).clone());
    if is_mut {
      self.check_writable(&pi, iter.span, "mutably borrow");
    }
    let borrowed = pi.var.is_some();
    if borrowed && is_mut {
      self.f.locked.push((pi.path.clone(), "`for mut` loop"));
    } else if borrowed {
      self.f.frozen.push((pi.path.clone(), "for"));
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
    self.f.scopes.push(HashMap::new());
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
    self.f.breaks.push(false);
    self.block(body, &mut body_ir);
    self.f.breaks.pop();
    self.f.scopes.pop();

    if borrowed && is_mut {
      self.f.locked.pop();
    } else if borrowed {
      self.f.frozen.pop();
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
    op: Option<(BinOp, Span)>,
    value: &Expr,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) {
    self.assigning = op.is_none();
    let lowered = self.lower_place(target, has_call(value), out);
    self.assigning = false;
    let Some(mut pi) = lowered else {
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
      // only owner. Reading `s` after `t` gives the same result unless `t`
      // can change `s`. A call can reach a local only through a `mut`
      // argument or a closure, both of which name it, but it can reach a
      // global or a `Shared` without naming it. Otherwise the general form
      // below reads `s` first, as the order requires, at the cost of a
      // copy of the buffer.
      Some((BinOp::Add, _))
        if pi.ty == Ty::Str && (!has_call(value) || self.cannot_change(&pi, value)) =>
      {
        // The place comes first, so if it is not there, or in a box that is
        // locked, that has to trap before the value does anything. Its
        // length is enough to tell, and unlike its value leaves the buffer
        // with one owner.
        let can_miss = |p: &Proj| matches!(p, Proj::Index(..) | Proj::Key(_));
        let inert = matches!(value.kind, ExprKind::Str(_) | ExprKind::Name(_));
        if !inert && (pi.shared || pi.place.proj.iter().any(can_miss)) {
          let usize_ty = Ty::Int(IntTy::Usize);
          self.temp(out, usize_ty, Rvalue::Len(pi.place.clone()), span);
        }
        let (v, vty) = self.expr(value, Some(&pi.ty), out);
        self.expect(&vty, &pi.ty, value.span);
        if vty == Ty::Str {
          self.append(out, span, pi.place, v);
        }
      }
      Some((op, op_span)) => {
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
        // And finding a place to write stores a missing key's fallback,
        // which a value that reads the map must not see.
        let stores = pi.place.proj.iter().any(|p| matches!(p, Proj::KeyOr(..)));
        let unseen = !stores || self.cannot_change(&pi, value);
        let place = if keyed && unseen && !has_call(value) && !pi.shared {
          self.borrow(pi.place, pi.ty.clone(), span, out)
        } else {
          pi.place
        };
        let current = self.temp(out, pi.ty.clone(), Rvalue::Read(place.clone()), span);
        let at = OpAt {
          span,
          op: Some(op_span),
        };
        let result = match op.operator_fn() {
          // `v *= k` is `v = mul(v, k)`, which must give back a `v`.
          Some(name) if operator::calls_fn(&pi.ty) => {
            let symbol = format!("{}=", op.symbol());
            let (result, rty) = self.operator_fn_call(
              &symbol,
              name,
              current,
              &pi.ty,
              Some(value),
              Some(&pi.ty),
              at,
              out,
            );
            if rty != Ty::Error && rty != pi.ty {
              let msg = format!(
                "`{symbol}` stores what `{name}` returns, a `{}`, in a `{}`",
                self.name(&rty),
                self.name(&pi.ty)
              );
              self.err(span, msg);
              return;
            }
            result
          }
          _ => {
            let (v, vty) = self.expr(value, Some(&pi.ty), out);
            self.bin_result(op, current, &pi.ty, v, &vty, at, out).0
          }
        };
        self.push(out, span, ir::StmtKind::Assign(place, result));
      }
    }
  }

  /// Whether evaluating `value` certainly leaves the place alone: it is
  /// rooted in a local variable that `value` never names.
  fn cannot_change(&self, pi: &PlaceInfo, value: &Expr) -> bool {
    let Some((_, name)) = &pi.var else {
      return false;
    };
    if pi.shared {
      return false;
    }
    let mut names = Vec::new();
    expr_names(value, &mut names);
    !names.contains(name)
  }

  /// `let Pattern = value else { ... }`: the bindings are copies, so they
  /// stay valid if the value is changed later.
  pub(super) fn let_else(
    &mut self,
    pat: &Pattern,
    init: &Expr,
    else_block: &Block,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) {
    let m = self.match_value(pat, init, span, out);
    let mut else_ir = Vec::new();
    self.block(else_block, &mut else_ir);
    if !self.exits(else_block, true) {
      self.err(
        else_block.span,
        "the `else` block of a pattern binding must leave: end it with `return`, `break`, `continue`, or a call of a `never` function",
      );
    }
    if let Some(hit) = m.hit {
      self.push(
        out,
        span,
        ir::StmtKind::If(Operand::Local(hit), Vec::new(), else_ir),
      );
    }
    self.pattern_bind(&m.pat, &m.place, &m.ty, VarKind::LetElseBinding, out);
  }

  /// What an `if` branches on: its `bool`, or for `if let`, whether the
  /// value matches the pattern. The pattern's names are then declared in
  /// the current scope, which the caller opens for the branch, at the start
  /// of `then`: as copies for `if let`, as `let ... else` makes them, and
  /// as the values themselves for `if mut`, as `match mut` makes them. The
  /// caller releases the borrow an `if mut` holds when the branch ends.
  fn if_head(
    &mut self,
    binds: Option<&IfLet>,
    cond: &Expr,
    span: Span,
    out: &mut Vec<ir::Stmt>,
    then: &mut Vec<ir::Stmt>,
  ) -> (Operand, bool) {
    let Some(binds) = binds else {
      let (c, ty) = self.expr(cond, Some(&Ty::Bool), out);
      self.expect(&ty, &Ty::Bool, cond.span);
      return (c, false);
    };
    if !binds.is_mut {
      let m = self.match_value(&binds.pat, cond, span, out);
      self.pattern_bind(&m.pat, &m.place, &m.ty, VarKind::IfLetBinding, then);
      return (m.hit.map_or(Operand::Bool(true), Operand::Local), false);
    }
    let Some((pi, place)) = self.scrutinee(cond, true, "if mut", out) else {
      let pat = self.check_pattern(&binds.pat, &Ty::Error);
      let none = Place {
        local: 0,
        proj: Vec::new(),
      };
      self.pattern_bind(&pat, &none, &Ty::Error, VarKind::MatchMut, then);
      return (Operand::Bool(false), false);
    };
    let pat = self.check_pattern(&binds.pat, &pi.ty);
    let hit = self.pattern_test(&pat, &place, &pi.ty, span, out);
    self.pattern_bind(&pat, &place, &pi.ty, VarKind::MatchMut, then);
    let held = self.hold(&pi, true, &pat, "`if mut` branch");
    (hit.map_or(Operand::Bool(true), Operand::Local), held)
  }

  /// The place a `match`, `if let` or `let ... else` works on, found once.
  /// With `is_mut`, for `match mut` or `if mut` (named by `what`), it must
  /// be an enum that can be written; anything else is reported, and is
  /// matched as by `match`.
  fn scrutinee(
    &mut self,
    scrutinee: &Expr,
    is_mut: bool,
    what: &str,
    out: &mut Vec<ir::Stmt>,
  ) -> Option<(PlaceInfo, Place)> {
    let mut pi = self.lower_place(scrutinee, false, out)?;
    if let Some(ir::StmtKind::Let(t, Rvalue::Call(fid, ..))) = out.last().map(|s| &s.kind)
      && *t == pi.place.local
      && self.g.map_get == Some(*fid)
    {
      self.f.from_get.insert(*t);
    }
    unbox(&mut pi);
    if is_mut && !matches!(pi.ty, Ty::Enum(..) | Ty::Error) {
      let msg = format!(
        "`{what}` needs an enum value, found `{}`",
        self.name(&pi.ty)
      );
      self.err(scrutinee.span, msg);
    }
    let is_mut = is_mut && matches!(pi.ty, Ty::Enum(..));
    if is_mut {
      self.check_writable(&pi, scrutinee.span, "mutably borrow");
    }
    let place = self.steady(&pi, is_mut, scrutinee.span, out);
    Some((pi, place))
  }

  /// Locks the scrutinee for a branch of `match mut` or `if mut` (`by` names
  /// which) whose pattern binds names, so that it cannot be used in any
  /// other way, and returns whether it did. The names of a `match` or an
  /// `if let` are copies, so those hold nothing.
  fn hold(&mut self, pi: &PlaceInfo, is_mut: bool, pat: &Pat, by: &'static str) -> bool {
    let locks = is_mut && matches!(pi.ty, Ty::Enum(..)) && pi.var.is_some() && pat.binds();
    if locks {
      self.f.locked.push((pi.path.clone(), by));
    }
    locks
  }

  fn release(&mut self, held: bool) {
    if held {
      self.f.locked.pop();
    }
  }

  /// Checks a value against the pattern of a `let ... else` or an
  /// `if let`, adding the tests. A place is tested where it is, as by
  /// `match`, and only the parts the pattern binds are copied; nothing runs
  /// between the tests and the bindings that could change it.
  fn match_value(
    &mut self,
    pat: &Pattern,
    value: &Expr,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> Matched {
    let Some((pi, place)) = self.scrutinee(value, false, "", out) else {
      return Matched {
        hit: None,
        pat: self.check_pattern(pat, &Ty::Error),
        place: Place {
          local: 0,
          proj: Vec::new(),
        },
        ty: Ty::Error,
      };
    };
    let pat = self.check_pattern(pat, &pi.ty);
    let hit = self.pattern_test(&pat, &place, &pi.ty, span, out);
    Matched {
      hit,
      pat,
      place,
      ty: pi.ty,
    }
  }

  /// `if c { a } else { b }` used as a value.
  #[allow(clippy::too_many_arguments)]
  pub(super) fn if_value(
    &mut self,
    binds: Option<&IfLet>,
    cond: &Expr,
    then: &Block,
    els: &Block,
    hint: Option<&Ty>,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let mut target = ValueTarget {
      hint: hint.cloned(),
      result: None,
    };
    // Only the order they are checked in: each has code of its own.
    let else_first = self.branch_order(&[then, els], hint)[0] == 1;
    let mut else_ir = Vec::new();
    if else_first {
      self.value_block(els, &mut target, &mut else_ir);
    }
    let mut then_ir = Vec::new();
    self.f.scopes.push(HashMap::new());
    let (c, held) = self.if_head(binds, cond, span, out, &mut then_ir);
    self.value_block(then, &mut target, &mut then_ir);
    self.release(held);
    self.f.scopes.pop();
    if !else_first {
      self.value_block(els, &mut target, &mut else_ir);
    }
    let line = self.g.sm.loc(span.start);
    let stmt = ir::Stmt {
      kind: ir::StmtKind::If(c, then_ir, else_ir),
      line,
    };
    self.finish_value(target, stmt, span, out)
  }

  /// The order to check the branches of an `if` or `match` used as a value
  /// in. The first gives the others its type, so with no type wanted, one
  /// that cannot say its own, as `Option.None` cannot, waits for one that
  /// may, and a number literal for one whose type nothing could change.
  /// Otherwise they are in the order they are written.
  fn branch_order(&self, branches: &[&Block], want: Option<&Ty>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..branches.len()).collect();
    if want.is_none_or(Ty::has_error) {
      let says: Vec<Says> = branches.iter().map(|b| self.block_says(b)).collect();
      let fixed = says.contains(&Says::Fixed);
      order.sort_by_key(|&i| match says[i] {
        Says::Nothing => 2,
        Says::Number if fixed => 1,
        _ => 0,
      });
    }
    order
  }

  /// What the value of a branch says of its type, before it is checked.
  fn block_says(&self, b: &Block) -> Says {
    match b.stmts.last().map(|s| &s.kind) {
      Some(StmtKind::Expr(e)) => self.says(e),
      Some(StmtKind::If {
        then,
        els: Some(els),
        ..
      }) => self.block_says(then).max(self.block_says(els)),
      Some(StmtKind::Match { arms, .. }) => self.arms_say(arms),
      Some(StmtKind::Unsafe(b)) => self.block_says(b),
      // It gives no value.
      Some(StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue) => Says::Nothing,
      _ => Says::Something,
    }
  }

  fn arms_say(&self, arms: &[Arm]) -> Says {
    let says = arms.iter().map(|a| self.block_says(&a.body));
    says.max().unwrap_or(Says::Something)
  }

  fn says(&self, e: &Expr) -> Says {
    if untyped(e).is_some() {
      return Says::Number;
    }
    // Whether each type parameter of what is made is in the type of
    // something it is made from.
    let settled =
      |params: usize, from: &[&Ty]| (0..params).all(|i| from.iter().any(|t| t.has_param(i)));
    match &e.kind {
      ExprKind::ArrayLit(elems) if elems.is_empty() => Says::Nothing,
      ExprKind::If { then, els, .. } => self.block_says(then).max(self.block_says(els)),
      ExprKind::Match { arms, .. } => self.arms_say(arms),
      ExprKind::Unsafe(b) => self.block_says(b),
      ExprKind::Field(base, name)
      | ExprKind::MethodCall {
        recv: base, name, ..
      } if let Some(eid) = self.enum_named(base) => {
        let def = &self.g.tt.enums[eid];
        if def.params.is_empty() {
          return Says::Fixed;
        }
        let args: &[Arg] = match &e.kind {
          ExprKind::MethodCall { args, .. } => args,
          _ => &[],
        };
        let Some(v) = def.variants.iter().find(|v| v.name == name.name) else {
          return Says::Something;
        };
        if !settled(def.params.len(), &v.payload.iter().collect::<Vec<_>>()) {
          return Says::Nothing;
        }
        // It says as much as the least that it is made from does.
        let least = args.iter().map(|a| self.says(&a.expr)).min();
        least.unwrap_or(Says::Fixed)
      }
      ExprKind::Call { callee, .. } => {
        let fns = self.g.callee_fns(callee.span, &callee.name);
        let open = |&f: &ir::FuncId| {
          let sig = &self.g.sigs[f];
          let from: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
          (0..sig.type_params.len())
            .any(|i| sig.ret.has_param(i) && !from.iter().any(|t| t.has_param(i)))
        };
        if !fns.is_empty() && fns.iter().all(open) {
          Says::Nothing
        } else if self.typed_there(e) {
          Says::Fixed
        } else {
          Says::Something
        }
      }
      _ if self.typed_there(e) => Says::Fixed,
      _ => Says::Something,
    }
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
    self.f.scopes.push(HashMap::new());
    let Some((last, rest)) = b.stmts.split_last() else {
      self.err(
        b.span,
        "this branch is empty; its last line must be the value it gives",
      );
      self.f.scopes.pop();
      return;
    };
    self.stmts(rest, out);
    let hint = target
      .result
      .as_ref()
      .map(|(_, ty)| ty.clone())
      .or_else(|| target.hint.clone());
    let given = match &last.kind {
      StmtKind::Expr(e) => {
        let given = self.expr(e, hint.as_ref(), out);
        // A call that never returns gives no value, and needs none.
        (!self.leaving.contains(&e.span)).then_some(given)
      }
      StmtKind::If {
        binds,
        cond,
        then,
        els: Some(els),
      } => Some(self.if_value(
        binds.as_deref(),
        cond,
        then,
        els,
        hint.as_ref(),
        last.span,
        out,
      )),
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
      StmtKind::Unsafe(b) => Some(self.unsafe_value(b, hint, last.span, out)),
      StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue => {
        self.stmt(last, out);
        None
      }
      _ => {
        self.stmt(last, out);
        self.err(
                    last.span,
                    "the last line of a branch that gives a value must be the value, or leave with `return`, `break`, `continue`, or a call of a `never` function",
                );
        None
      }
    };
    if let Some((op, ty)) = given {
      self.give(target, op, ty, last.span, out);
    }
    self.f.scopes.pop();
  }

  /// `unsafe { ... }` used as a value, as an expression or as the last
  /// line of a branch that gives one.
  pub(super) fn unsafe_value(
    &mut self,
    b: &Block,
    hint: Option<Ty>,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let mut target = ValueTarget { hint, result: None };
    self.unsafe_depth += 1;
    let mut body = Vec::new();
    self.value_block(b, &mut target, &mut body);
    self.unsafe_depth -= 1;
    let stmt = ir::Stmt {
      kind: ir::StmtKind::Block(body),
      line: self.g.sm.loc(span.start),
    };
    self.finish_value(target, stmt, span, out)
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
      // The branch holds the handle that keeps the value's box alive, and
      // lets go of it before the value is used.
      _ if let Some(found) = self.g.loose_drop(&ty) => {
        let name = self.name(&found);
        let msg = format!(
          "a branch or block cannot give a `{name}`, which has a `drop` that could run before the value is used; use the value inside the branch, or give its `Shared` and take `.value` of that"
        );
        self.err(span, msg);
      }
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

  /// `match` copies each value a pattern binds, so an arm can change the
  /// scrutinee, for example to assign another variant, or pass the struct it
  /// is a field of as `mut`. `match mut` makes each binding the value
  /// itself. An arm that binds one borrows the scrutinee mutably and cannot
  /// use it in any other way; one that binds nothing holds no borrow.
  ///
  /// When every arm is a variant whose values are bound to names or `_`,
  /// the `match` is a `switch` on the tag. Otherwise it is a chain: each
  /// arm's tests, then its guard, and the next arm if they fail.
  pub(super) fn match_stmt(
    &mut self,
    scrutinee: &Expr,
    is_mut: bool,
    arms: &[Arm],
    mut value: Option<&mut ValueTarget>,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) {
    let Some((pi, place)) = self.scrutinee(scrutinee, is_mut, "match mut", out) else {
      return;
    };
    let is_mut = is_mut && matches!(pi.ty, Ty::Enum(..));
    let pats: Vec<Pat> = arms
      .iter()
      .map(|a| self.check_pattern(&a.pat, &pi.ty))
      .collect();
    let coverage: Vec<(Pat, &Pattern, bool)> = arms
      .iter()
      .zip(&pats)
      .map(|(a, p)| (p.clone(), &a.pat, a.guard.is_some()))
      .collect();
    self.check_coverage(&coverage, &pi.ty, false, span);

    let kind = if is_mut {
      VarKind::MatchMut
    } else {
      VarKind::MatchBinding
    };
    let flat = matches!(pi.ty, Ty::Enum(..))
      && arms
        .iter()
        .zip(&pats)
        .all(|(a, p)| a.guard.is_none() && (matches!(p, Pat::Any(None)) || p.flat().is_some()));
    // Each arm: the code of its tests, the local that says whether they
    // passed, or `None` if the arm takes every value, and its body.
    let mut tested: Vec<(Vec<ir::Stmt>, Option<LocalId>, Vec<ir::Stmt>)> = Vec::new();
    let last = arms.len().saturating_sub(1);
    let order = match value.as_deref() {
      Some(target) => {
        let bodies: Vec<&Block> = arms.iter().map(|a| &a.body).collect();
        self.branch_order(&bodies, target.hint.as_ref())
      }
      None => (0..arms.len()).collect(),
    };
    for &i in &order {
      let (arm, pat) = (&arms[i], &pats[i]);
      let mut cond_ir = Vec::new();
      // An exhaustive `match` needs no test for its last arm, which
      // cannot have a guard: the arms before would cover every value.
      let mut cond = if flat || (i == last && arm.guard.is_none()) {
        None
      } else {
        self.pattern_test(pat, &place, &pi.ty, arm.pat.span, &mut cond_ir)
      };
      if let Some(guard) = &arm.guard {
        // The guard sees copies of the bindings, and cannot change
        // the scrutinee.
        let mut guard_ir = Vec::new();
        self.f.scopes.push(HashMap::new());
        self.pattern_bind(pat, &place, &pi.ty, VarKind::MatchBinding, &mut guard_ir);
        let freezes_guard = is_mut && pi.var.is_some();
        if freezes_guard {
          self.f.frozen.push((pi.path.clone(), "match"));
        }
        let (g, gty) = self.expr(guard, Some(&Ty::Bool), &mut guard_ir);
        self.expect(&gty, &Ty::Bool, guard.span);
        if freezes_guard {
          self.f.frozen.pop();
        }
        self.f.scopes.pop();
        let r = match cond {
          Some(r) => r,
          None => {
            let r = self.new_local(None, Ty::Bool, None);
            self.push(
              &mut cond_ir,
              guard.span,
              ir::StmtKind::Let(r, Rvalue::Use(Operand::Bool(true))),
            );
            r
          }
        };
        let target = Place {
          local: r,
          proj: Vec::new(),
        };
        self.push(&mut guard_ir, guard.span, ir::StmtKind::Assign(target, g));
        self.push(
          &mut cond_ir,
          guard.span,
          ir::StmtKind::If(Operand::Local(r), guard_ir, Vec::new()),
        );
        cond = Some(r);
      }
      let mut body = Vec::new();
      self.f.scopes.push(HashMap::new());
      self.pattern_bind(pat, &place, &pi.ty, kind, &mut body);
      let held = self.hold(&pi, is_mut, pat, "`match mut` arm");
      match value.as_deref_mut() {
        Some(target) => self.value_block(&arm.body, target, &mut body),
        None => self.block(&arm.body, &mut body),
      }
      self.release(held);
      self.f.scopes.pop();
      tested.push((cond_ir, cond, body));
    }
    let mut in_order: Vec<_> = order.into_iter().zip(tested).collect();
    in_order.sort_by_key(|&(i, _)| i);
    let tested: Vec<_> = in_order.into_iter().map(|(_, arm)| arm).collect();

    if flat {
      let tag = self.temp(out, Ty::Int(IntTy::U32), Rvalue::Tag(place.clone()), span);
      let mut arms_ir: Vec<(usize, Vec<ir::Stmt>)> = Vec::new();
      let mut default = None;
      for (pat, (_, _, body)) in pats.iter().zip(tested) {
        match pat.flat() {
          Some((idx, _)) if !arms_ir.iter().any(|(i, _)| *i == idx) => arms_ir.push((idx, body)),
          Some(_) => {}
          None => default = default.or(Some(body)),
        }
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
      return;
    }
    let mut chain = Vec::new();
    for (mut cond_ir, cond, body) in tested.into_iter().rev() {
      match cond {
        Some(hit) => self.push(
          &mut cond_ir,
          span,
          ir::StmtKind::If(Operand::Local(hit), body, chain),
        ),
        None => cond_ir.extend(body),
      }
      chain = cond_ir;
    }
    self.push(out, span, ir::StmtKind::Block(chain));
  }

  // ---- expressions ----
}

/// A value checked against a pattern: the local that holds whether it
/// matched, or `None` when it always does, and the checked pattern with
/// the place and type it binds from.
struct Matched {
  hit: Option<LocalId>,
  pat: Pat,
  place: Place,
  ty: Ty,
}

/// How a `let` or `var` pattern binds its names: as copies.
/// Whether a loop's collection is a call, which may be of a function that
/// takes the loop's body.
fn is_call(e: &Expr) -> bool {
  matches!(e.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. })
}
