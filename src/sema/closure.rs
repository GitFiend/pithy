//! Closures: checking a closure body as a function of its own, and
//! capturing variables from the functions around it.

use super::*;

impl<'a> FnCx<'a> {
  /// Exchanges the function being checked with one set aside in `enclosing`.
  pub(super) fn swap_state(&mut self, level: usize) {
    std::mem::swap(&mut self.f, &mut self.enclosing[level]);
  }

  /// The local of the current function that stands for local `outer` of the
  /// function at `parent`. In a closure that is lent to a call it points at
  /// the variable: it can be written if the variable can, and the borrows
  /// that `for` and `match` hold on the variable apply to it.
  pub(super) fn capture(&mut self, parent: usize, outer: LocalId, name: &str) -> LocalId {
    if let Some((_, id)) = self.f.captures.iter().find(|(o, _)| *o == outer) {
      return *id;
    }
    let p = &self.enclosing[parent];
    let (ty, kind, def) = (
      p.locals[outer].ty.clone(),
      p.vars[outer],
      p.local_spans[outer],
    );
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
    let kind = if self.f.boxed {
      let own = match self.f.spawned {
        true => VarKind::Sent,
        false => VarKind::Captured,
      };
      kind.map(|_| own)
    } else if self.f.parallel {
      kind.map(|_| VarKind::Lent)
    } else {
      kind
    };
    if self.f.boxed {
      frozen.clear();
      locked.clear();
    }
    let id = self.new_local(Some(name), ty, kind);
    self.f.local_spans[id] = def;
    self.f.locals[id].by_ref = !self.f.spawned;
    self.f.captures.push((outer, id));
    for (path, _) in frozen.iter_mut().chain(&mut locked) {
      path.root = id;
    }
    // At the front, so that the borrows of this function's own loops
    // are still the last ones.
    self.f.frozen.splice(0..0, frozen);
    self.f.locked.splice(0..0, locked);
    id
  }

  /// Lowers a closure. Its body becomes a function of its own, which
  /// reaches the variables it uses from the functions around it through
  /// their addresses. `want` is the function type the context requires, as
  /// far as it is known.
  ///
  /// A closure that is not `boxed` cannot outlive the call it is passed
  /// to, so the addresses are those of the variables themselves, and the
  /// places in them that it uses are added to `captured`. A `boxed` one can
  /// be stored, and gets a copy of each variable as it is now.
  #[allow(clippy::too_many_arguments)]
  pub(super) fn closure(
    &mut self,
    e: &Expr,
    params: &[ClosureParam],
    ret: Option<&TypeExpr>,
    body: &Block,
    want: Option<&FnTy>,
    boxed: bool,
    captured: &mut Vec<Path>,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    // A loop's body, which the call checking it has set aside.
    let lb = self.next_body.take();
    let spawned = std::mem::take(&mut self.spawning);
    let parallel = std::mem::take(&mut self.parallel);
    let unit = Ty::Struct(self.g.unit(), Vec::new());
    let mut ok = true;
    if let Some(want) = want
      && params.len() != want.params.len()
    {
      let msg = if lb.is_some() {
        format!(
          "this loop has {} variable(s), but its function gives {} for each element",
          params.len(),
          want.params.len()
        )
      } else {
        format!(
          "this closure takes {} parameter(s), but it is called with {}",
          params.len(),
          want.params.len()
        )
      };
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
          if want.is_none() && !self.want_failed {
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
        let msg = match (*is_mut, lb.is_some()) {
          (true, false) => format!(
            "this parameter is `mut` where the closure is called; write `mut {}`",
            p.name.name
          ),
          (false, false) => {
            "this parameter is not `mut` where the closure is called; remove `mut`".to_string()
          }
          (true, true) => format!(
            "the loop's function lends each element to be changed; write `mut {}`",
            p.name.name
          ),
          (false, true) => {
            "the loop's function gives each element as a copy, which `mut` cannot change; remove `mut`, or loop over a function that takes `fn(mut T): bool`".to_string()
          }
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

    // A thread that gives nothing gives `()`, so that there is a type for
    // what `join` returns. Its body is checked as one that returns nothing.
    let known = match known {
      Some(ty) if spawned && ty == unit => Some(Ty::Unit),
      known => known,
    };

    // Set the function around the closure aside and check the body as a
    // function of its own.
    let ret = known.clone().unwrap_or(wanted_ret);
    // A loop's body returns whether the loop goes on, which its own code
    // never does.
    let (ret, infer_ret) = match &lb {
      Some(_) => (Ty::Bool, false),
      None => (ret, known.is_none()),
    };
    let inferring = lb.as_ref().is_some_and(|lb| lb.infer_ret);
    let held = lb.as_ref().and_then(|lb| lb.held.clone());
    let state = FnState {
      ret,
      infer_ret,
      boxed,
      spawned,
      parallel,
      loop_body: lb.clone(),
      ..FnState::new(Ty::Unit)
    };
    let outer = std::mem::replace(&mut self.f, state);
    self.enclosing.push(outer);
    // The loop's collection is borrowed for its body, as with a built-in
    // loop.
    if let Some((path, is_mut)) = &held {
      let outer = self.enclosing.last_mut().unwrap();
      if *is_mut {
        outer.locked.push((path.clone(), "`for mut` loop"));
      } else {
        outer.frozen.push((path.clone(), "for"));
      }
    }
    for (p, (ty, is_mut)) in params.iter().zip(&sig) {
      let kind = match (*is_mut, lb.is_some()) {
        (true, false) => VarKind::MutParam,
        (false, false) => VarKind::Param,
        (true, true) => VarKind::ForMut,
        (false, true) => VarKind::LoopVar,
      };
      if lb.is_some() && p.name.name == "_" {
        self.new_local(None, ty.clone(), Some(kind));
      } else {
        self.declare(&p.name, ty.clone(), kind);
      }
    }
    let mut body_ir = Vec::new();
    self.push(&mut body_ir, e.span, ir::StmtKind::StackCheck);
    // A last line that is an expression is meant as the value, unless
    // it is a call in a closure that may give none.
    let tail = tail_expr(body).filter(|t| {
      if lb.is_some() {
        return false;
      }
      if self.f.infer_ret {
        !matches!(
          t.kind,
          ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Try(_)
        )
      } else {
        self.f.ret != Ty::Unit && self.f.ret != Ty::Error
      }
    });
    if let Some(t) = tail {
      self.value_tails.push(t.span);
    }
    self.block(body, &mut body_ir);
    let lb = self.f.loop_body.take();
    if let Some(lb) = &lb {
      // Its end goes on to the next element.
      if !self.exits(body, true) {
        let more = Some(Operand::Bool(true));
        self.push(&mut body_ir, body.span, ir::StmtKind::Return(more));
      }
      self.loop_start(lb, e.span, &mut body_ir, out);
      if held.is_some() {
        let outer = self.enclosing.last_mut().unwrap();
        match held {
          Some((_, true)) => outer.locked.pop(),
          _ => outer.frozen.pop(),
        };
      }
    }
    if self.f.infer_ret {
      // The body has no `return`.
      self.f.ret = Ty::Unit;
      if let Some(t) = tail {
        self.err(
          t.span,
          "a closure's last line is not its value; write `return` in front of it",
        );
      }
    }
    if lb.is_none() && self.f.ret != Ty::Unit && self.f.ret != Ty::Error && !self.exits(body, false)
    {
      let msg = format!(
        "this closure must return a value of type `{}` on every path",
        self.name(&self.f.ret)
      );
      match tail {
        Some(t) => self.err(
          t.span,
          format!("{msg}; its last line is not its value, so write `return` in front of it"),
        ),
        None => self.err(e.span, msg),
      }
    }
    let outer = self
      .enclosing
      .pop()
      .expect("the function around the closure");
    let mut done = std::mem::replace(&mut self.f, outer);
    if spawned && done.ret == Ty::Unit {
      done.ret = unit.clone();
      give_unit(
        &mut body_ir,
        &unit,
        &mut done.locals,
        self.g.sm.loc(body.span.end),
      );
    }
    if let Some(lb) = lb {
      // The body's first `return` decided what the function returns.
      if inferring && !lb.infer_ret {
        self.set_ret(lb.ret.clone());
      }
      self.for_done = Some(lb);
    }

    // What the closure captured, as locals of this function.
    let mut outer_ids: Vec<LocalId> = done.captures.iter().map(|(outer, _)| *outer).collect();
    if parallel {
      for outer in &outer_ids {
        let local = &self.f.locals[*outer];
        let (ty, name) = (local.ty.clone(), local.name.clone().unwrap_or_default());
        if let Err(why) = satisfies(self.g, self.bounds, &ty, self.g.send_trait, &mut Vec::new()) {
          self.err(
            e.span,
            format!("the threads of a parallel loop cannot share `{name}`: {why}"),
          );
          ok = false;
        }
      }
    }
    if boxed {
      for outer in &mut outer_ids {
        let (ty, name) = (
          self.f.locals[*outer].ty.clone(),
          self.f.locals[*outer].name.clone().unwrap_or_default(),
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
            &format!("this closure can be stored, so its own copy of `{name}` would be"),
            &found,
          );
          self.err(e.span, msg);
          ok = false;
          continue;
        }
        if spawned
          && let Err(why) = satisfies(self.g, self.bounds, &ty, self.g.send_trait, &mut Vec::new())
        {
          self.err(e.span, format!("a thread cannot be sent `{name}`: {why}"));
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
          var: self.f.vars[*outer].map(|kind| (kind, name)),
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
      spawned,
      parallel,
      caller_line: false,
      extern_sym: None,
    });
    if !boxed {
      self.lent_uses(func, &outer_ids, captured);
    }
    let env = if boxed { ir::Env::Boxed } else { ir::Env::Lent };
    let rv = Rvalue::Closure(func, own_params(self.type_params), outer_ids, env);
    (self.temp(out, ty.clone(), rv, e.span), ty)
  }

  /// Adds to `uses` each place that the lowered closure `func`, which is lent
  /// to a call, uses in the variables it captured. They are `outer` in the
  /// function around it, in the order of its captures. What a closure lent
  /// inside it uses counts as well.
  fn lent_uses(&self, func: ir::FuncId, outer: &[LocalId], uses: &mut Vec<Path>) {
    let f = &self.closures[func - self.closure_base];
    let captures = f.captures.as_deref().unwrap_or_default();
    let mut add = |mut path: Path| {
      if let Some(i) = captures.iter().position(|id| *id == path.root) {
        path.root = outer[i];
        if !uses.contains(&path) {
          uses.push(path);
        }
      }
    };
    ir::walk(&f.body, &mut |s| {
      s.kind.each_access(&mut |place, _| add(path_of(place)));
      if let ir::StmtKind::Let(_, Rvalue::Closure(inner, _, ids, ir::Env::Lent)) = &s.kind {
        let mut nested = Vec::new();
        self.lent_uses(*inner, ids, &mut nested);
        nested.into_iter().for_each(&mut add);
      }
    });
  }
}

/// Makes a body that returns nothing return a `()`, wherever it ends.
fn give_unit(body: &mut Vec<ir::Stmt>, unit: &Ty, locals: &mut Vec<ir::Local>, line: u32) {
  fn returns(stmts: &mut Vec<ir::Stmt>, value: &mut impl FnMut(u32) -> [ir::Stmt; 2]) {
    let mut i = 0;
    while i < stmts.len() {
      for block in stmts[i].kind.blocks_mut() {
        returns(block, value);
      }
      if matches!(stmts[i].kind, ir::StmtKind::Return(None)) {
        let line = stmts[i].line;
        stmts.splice(i..=i, value(line));
        i += 1;
      }
      i += 1;
    }
  }
  let mut value = |line: u32| {
    let id = locals.len();
    locals.push(ir::Local {
      name: None,
      ty: unit.clone(),
      by_ref: false,
      guard: false,
      global: false,
      by_addr: false,
      place_arg: false,
      header: false,
    });
    [
      ir::StmtKind::Let(id, Rvalue::Struct(Vec::new())),
      ir::StmtKind::Return(Some(Operand::Local(id))),
    ]
    .map(|kind| ir::Stmt { kind, line })
  };
  returns(body, &mut value);
  let ends = matches!(
    body.last().map(|s| &s.kind),
    Some(ir::StmtKind::Return(_) | ir::StmtKind::Unreachable)
  );
  if !ends {
    body.extend(value(line));
  }
}

impl<'a> FnCx<'a> {
  /// A function's name used as a value, which becomes a closure that calls
  /// the function. It has the function's type, or for a generic function,
  /// or a name several functions share, the one the context wants.
  pub(super) fn fn_value(
    &mut self,
    e: &Expr,
    name: &str,
    fids: &[ir::FuncId],
    hint: Option<&Ty>,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let g = self.g;
    // A value is wanted, so the call is likely what was meant.
    if let Some(t) = hint
      && !matches!(t, Ty::Fn(_) | Ty::CFn(_) | Ty::Param(..))
      && !t.has_error()
    {
      let takes = fids.iter().any(|&f| !g.sigs[f].params.is_empty());
      let msg = format!(
        "`{name}` is a function, and a value of type `{}` is wanted here; to call it, write `{name}({})`",
        self.name(t),
        if takes { "..." } else { "" }
      );
      self.err(e.span, msg);
      return bad();
    }
    // A `cstr` parameter, or a `mut` one of an `extern fn`, takes what a
    // direct call writes in its place, which no value of a function type can.
    let lends = |f: usize| {
      (g.sigs[f].params.iter()).any(|p| p.ty == Ty::CStr || (p.is_mut && g.extern_fns.contains(&f)))
    };
    if fids.iter().any(|&f| lends(f)) {
      let cstr = (fids.iter()).any(|&f| g.sigs[f].params.iter().any(|p| p.ty == Ty::CStr));
      let what = if cstr {
        "a `cstr` parameter"
      } else {
        "a `mut` parameter of an `extern fn`"
      };
      let instead = if matches!(hint, Some(Ty::CFn(_))) {
        "a function of your own"
      } else {
        "a closure"
      };
      let msg = format!(
        "`{name}` has {what}, which only a direct call can fill; pass {instead} that calls it"
      );
      self.err(e.span, msg);
      return bad();
    }
    // Its value is called without `unsafe`.
    if fids.iter().any(|f| g.unsafe_fns.contains(f)) && self.unsafe_depth == 0 {
      let what = format!("using the `unsafe fn` `{name}` as a value");
      self.require_unsafe(e.span, &what);
      return bad();
    }
    let wanted = match hint {
      Some(Ty::Fn(w) | Ty::CFn(w)) if w.params.iter().all(|(t, _)| !t.has_error()) => Some(w),
      _ => None,
    };
    let c_fn = match hint {
      Some(Ty::CFn(w)) => Some(w.clone()),
      _ => None,
    };
    let want = match (fids, wanted) {
      (&[fid], _) if g.sigs[fid].type_params.is_empty() => {
        let sig = &g.sigs[fid];
        FnTy {
          params: sig
            .params
            .iter()
            .map(|p| (p.ty.clone(), p.is_mut))
            .collect(),
          ret: sig.ret.clone(),
          escaping: true,
        }
      }
      (&[fid], Some(w)) => {
        // The types are the context's, and whether each is `mut` is the
        // function's, so a difference shows as one of type.
        let sig = &g.sigs[fid];
        if sig.params.len() != w.params.len() {
          let msg = format!(
            "`{name}` takes {} argument(s), but a function that takes {} is wanted here",
            sig.params.len(),
            w.params.len()
          );
          self.err(e.span, msg);
          return bad();
        }
        FnTy {
          params: w
            .params
            .iter()
            .zip(&sig.params)
            .map(|((t, _), p)| (t.clone(), p.is_mut))
            .collect(),
          ret: if sig.ret == Ty::Unit {
            Ty::Unit
          } else {
            w.ret.clone()
          },
          escaping: true,
        }
      }
      (_, Some(w)) => FnTy {
        escaping: true,
        ret: if fids.iter().all(|&f| g.sigs[f].ret == Ty::Unit) {
          Ty::Unit
        } else {
          w.ret.clone()
        },
        ..(**w).clone()
      },
      (_, None) if self.want_failed => return bad(),
      (&[_], None) => {
        let msg = format!(
          "`{name}` is generic, and nothing here says which types it is used with; give the variable a type, as in `let f: fn(i64): i64 = {name}`"
        );
        self.err(e.span, msg);
        return bad();
      }
      (_, None) => {
        let msg = format!(
          "several functions are named `{name}`, and nothing here says which is meant; give the variable a type, as in `let f: fn(i64): String = {name}`"
        );
        self.err(e.span, msg);
        return bad();
      }
    };

    // `fn(name0, mut name1) { return name(name0, mut name1) }`, whose
    // parameters cannot have the function's name.
    let span = e.span;
    let short = name.rsplit('.').next().unwrap_or(name);
    let id = |i: usize| Ident {
      name: format!("{short}{i}"),
      span,
    };
    let params: Vec<ClosureParam> = (want.params.iter().enumerate())
      .map(|(i, (_, is_mut))| ClosureParam {
        name: id(i),
        is_mut: *is_mut,
        ty: None,
      })
      .collect();
    let args: Vec<Arg> = (want.params.iter().enumerate())
      .map(|(i, (_, is_mut))| Arg {
        is_mut: *is_mut,
        expr: Expr {
          kind: ExprKind::Name(id(i).name),
          span,
        },
      })
      .collect();
    let call = Expr {
      kind: ExprKind::Call {
        callee: Ident {
          name: name.to_string(),
          span,
        },
        args,
      },
      span,
    };
    let stmt = if want.ret == Ty::Unit {
      StmtKind::Expr(call)
    } else {
      StmtKind::Return(Some(call))
    };
    let body = Block {
      stmts: vec![Stmt { kind: stmt, span }],
      span,
    };
    // The parameters are not names the program wrote, so tools are not
    // told of them; the call is, as a use of the function.
    let noted = g.defs.uses.as_ref().map(|u| u.borrow().len());
    let errors = self.diags.len();
    let lowered = self.closure(
      e,
      &params,
      None,
      &body,
      Some(&want),
      true,
      &mut Vec::new(),
      out,
    );
    if let (Some(uses), Some(from)) = (&g.defs.uses, noted) {
      let mut uses = uses.borrow_mut();
      let added = uses.split_off(from);
      uses.extend(added.into_iter().filter(|u| u.kind != NameKind::Local));
    }
    let Some(c_fn) = c_fn else {
      return lowered;
    };
    // For C, a wrapper calls the function the closure calls, which the
    // closure found among those of the name, with its type arguments. The
    // closure itself is not needed.
    let (_, Ty::Fn(got)) = &lowered else {
      return bad();
    };
    if self.diags.len() > errors {
      return bad();
    }
    if got.params != c_fn.params || got.ret != c_fn.ret {
      let want_ty = Ty::CFn(c_fn.clone());
      let got_ty = Ty::CFn(Rc::new(FnTy {
        escaping: false,
        ..(**got).clone()
      }));
      self.mismatch(&want_ty, &got_ty, e.span);
      return bad();
    }
    let Some(ir::Stmt {
      kind: ir::StmtKind::Let(_, Rvalue::Closure(func, ..)),
      ..
    }) = out.pop()
    else {
      unreachable!("a function's name becomes a closure")
    };
    let closure = self.closures.pop().expect("the closure was just made");
    debug_assert_eq!(func, self.closure_base + self.closures.len());
    let called = closure.body.iter().find_map(|s| match &s.kind {
      ir::StmtKind::Let(_, Rvalue::Call(fid, type_args, _))
      | ir::StmtKind::Eval(Rvalue::Call(fid, type_args, _)) => Some((*fid, type_args.clone())),
      _ => None,
    });
    let Some((fid, type_args)) = called else {
      let msg = format!(
        "`{name}` is built into the compiler, so C cannot call it; pass a function that calls it"
      );
      self.err(e.span, msg);
      return bad();
    };
    let ty = Ty::CFn(c_fn);
    (
      self.temp(out, ty.clone(), Rvalue::CFn(fid, type_args), e.span),
      ty,
    )
  }
}
