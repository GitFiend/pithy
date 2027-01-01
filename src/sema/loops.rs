//! Loops over a program's own types: `for x in c.f(a) { ... }` calls
//! `f(c, a, body)`, where `body` is the loop's body made into a closure of
//! type `fn(T): bool`, which `f` calls for each element and which returns
//! `false` when the loop ends early.

use super::*;

/// The prelude's `Option`, and its `Some` and `None` variants.
pub(super) fn option(g: &Globals) -> (usize, usize, usize) {
  let Some(TypeDef::Enum(eid)) = g.types.get("Option").copied() else {
    panic!("the prelude must declare `Option`");
  };
  let variant = |name: &str| {
    (g.tt.enums[eid].variants.iter())
      .position(|v| v.name == name)
      .unwrap()
  };
  (eid, variant("Some"), variant("None"))
}

impl<'a> FnCx<'a> {
  /// Checks a loop whose collection is the call `iter`, with the loop's
  /// variables, each with whether it is `mut`. If the call's function takes
  /// one more argument, a function that returns `bool`, the loop is a call
  /// with the body as that argument, and `None` is returned. Otherwise the
  /// call gives the collection, whose place is returned for the loop to go
  /// through.
  pub(super) fn for_call(
    &mut self,
    vars: &[(&Ident, bool)],
    iter: &Expr,
    body: &Block,
    out: &mut Vec<ir::Stmt>,
  ) -> Option<PlaceInfo> {
    let span = Span {
      start: vars[0].0.span.start,
      end: vars[vars.len() - 1].0.span.end,
    };
    let params = vars
      .iter()
      .map(|(name, is_mut)| ClosureParam {
        name: (*name).clone(),
        is_mut: *is_mut,
        ty: None,
      })
      .collect();
    let closure = Expr {
      kind: ExprKind::Closure {
        params,
        ret: None,
        body: body.clone(),
      },
      span,
    };
    self.for_call = Some((iter.span, closure));
    let (op, ty) = self.expr(iter, None, out);
    // A call that is not the loop's leaves it here.
    self.for_call = None;
    let Some(done) = self.for_done.take() else {
      return self.temp_place(op, ty, iter.span, out);
    };
    if !done.returns {
      return None;
    }
    // The body returned: so does the function, with the value it kept.
    let (state, _) = done.state.expect("a `return` sets the state");
    let u8_ty = Ty::Int(IntTy::U8);
    let returned = Rvalue::Bin(
      BinOp::Eq,
      Operand::Local(state),
      Operand::Int(RETURNED, IntTy::U8),
      u8_ty,
    );
    let returned = self.temp(out, Ty::Bool, returned, iter.span);
    let mut leave = Vec::new();
    let value = done.slot.map(|(slot, _)| {
      let place = Place {
        local: slot,
        proj: Vec::new(),
      };
      let (option, some, _) = option(self.g);
      let (rv, ty) = self.payload(&place, option, std::slice::from_ref(&done.ret), some);
      self.temp(&mut leave, ty, rv, iter.span)
    });
    self.leave(value, iter.span, &mut leave);
    self.push(
      out,
      iter.span,
      ir::StmtKind::If(returned, leave, Vec::new()),
    );
    None
  }

  /// What the function being checked returns, as far as it is known, and
  /// whether its first `return` decides it: for a loop's body, the function
  /// the loop is in.
  pub(super) fn ret(&self) -> (Ty, bool) {
    match &self.f.loop_body {
      Some(lb) => (lb.ret.clone(), lb.infer_ret),
      None => (self.f.ret.clone(), self.f.infer_ret),
    }
  }

  /// Decides what the function being checked returns, for the first
  /// `return` of a closure that does not say.
  pub(super) fn set_ret(&mut self, ty: Ty) {
    let (ret, infer) = match &mut self.f.loop_body {
      Some(lb) => (&mut lb.ret, &mut lb.infer_ret),
      None => (&mut self.f.ret, &mut self.f.infer_ret),
    };
    *ret = ty;
    *infer = false;
  }

  /// Whether the code being checked is in a function that returns `never`
  /// rather than in a closure there.
  pub(super) fn in_never(&self) -> bool {
    match &self.f.loop_body {
      Some(lb) => lb.never,
      None => self.f.never && self.enclosing.is_empty(),
    }
  }

  /// Returns the value from the function being checked. In a loop's
  /// body, the value is kept for the code after the loop's call to
  /// return, and the body returns `false` to end the loop.
  pub(super) fn leave(&mut self, value: Option<Operand>, span: Span, out: &mut Vec<ir::Stmt>) {
    if self.f.loop_body.is_none() {
      self.push(out, span, ir::StmtKind::Return(value));
      return;
    }
    if let Some(value) = value {
      let ret = self.ret().0;
      let slot = self.loop_local(true);
      let (eid, some, _) = option(self.g);
      let payload = &self.g.tt.enums[eid].variants[some].payload[0];
      let (_, boxed) = boxed_field(&payload.subst(std::slice::from_ref(&ret)));
      let value = self.box_field(value, &ret, boxed, span, out);
      let ty = Ty::Enum(eid, vec![ret]);
      let some = self.temp(out, ty, Rvalue::Variant(some, vec![value]), span);
      self.push(out, span, ir::StmtKind::Assign(slot, some));
    }
    self.f.loop_body.as_mut().unwrap().returns = true;
    self.stop(RETURNED, span, out);
  }

  /// `break` in a loop's body: it returns `false`, so the function calling
  /// it stops.
  pub(super) fn stop(&mut self, why: i128, span: Span, out: &mut Vec<ir::Stmt>) {
    let state = self.loop_local(false);
    let why = Operand::Int(why, IntTy::U8);
    self.push(out, span, ir::StmtKind::Assign(state, why));
    let stop = Some(Operand::Bool(false));
    self.push(out, span, ir::StmtKind::Return(stop));
  }

  /// The place in a loop's body of its state, or with `slot`, of the value
  /// it returns. The variable is made the first time, in the function
  /// around the closure, which gives it its first value before the call.
  fn loop_local(&mut self, slot: bool) -> Place {
    let lb = self.f.loop_body.as_ref().unwrap();
    let made = if slot { lb.slot } else { lb.state };
    let local = match made {
      Some((_, inner)) => inner,
      None => {
        let (name, ty) = if slot {
          (
            "loop_value",
            Ty::Enum(option(self.g).0, vec![lb.ret.clone()]),
          )
        } else {
          ("loop_state", Ty::Int(IntTy::U8))
        };
        let level = self.enclosing.len() - 1;
        self.swap_state(level);
        let outer = self.new_local(None, ty, None);
        self.swap_state(level);
        let inner = self.capture(level, outer, name);
        let lb = self.f.loop_body.as_mut().unwrap();
        let pair = Some((outer, inner));
        if slot {
          lb.slot = pair;
        } else {
          lb.state = pair;
        }
        inner
      }
    };
    Place {
      local,
      proj: Vec::new(),
    }
  }

  /// The statements, in the function around a loop's body, that give its
  /// state and value their first values, before the call; and at the start
  /// of the body, the check that the function did not call it again after
  /// it ended the loop.
  pub(super) fn loop_start(
    &mut self,
    lb: &LoopBody,
    span: Span,
    body: &mut Vec<ir::Stmt>,
    out: &mut Vec<ir::Stmt>,
  ) {
    let Some((state, inner)) = lb.state else {
      return;
    };
    let mut check = Vec::new();
    let read = Rvalue::Read(Place {
      local: inner,
      proj: Vec::new(),
    });
    let u8_ty = Ty::Int(IntTy::U8);
    let now = self.temp(&mut check, u8_ty.clone(), read, span);
    let running = Operand::Int(RUNNING, IntTy::U8);
    let ended = self.temp(
      &mut check,
      Ty::Bool,
      Rvalue::Bin(BinOp::Ne, now, running.clone(), u8_ty),
      span,
    );
    let trap = ir::StmtKind::Trap {
      what: "the loop's function called its body again after the body ended the loop",
      error: None,
    };
    let mut then = Vec::new();
    self.push(&mut then, span, trap);
    self.push(&mut check, span, ir::StmtKind::If(ended, then, Vec::new()));
    // After the stack check.
    body.splice(1..1, check);

    self.push(out, span, ir::StmtKind::Let(state, Rvalue::Use(running)));
    if let Some((slot, _)) = lb.slot {
      let none = option(self.g).2;
      self.push(
        out,
        span,
        ir::StmtKind::Let(slot, Rvalue::Variant(none, Vec::new())),
      );
    }
  }
}
