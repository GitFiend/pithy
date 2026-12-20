//! Arithmetic on a struct, an enum or a type parameter: `a + b` is
//! `op_add(a, b)`, and `-a` is `op_neg(a)`, found in the package of the
//! type of `a`.

use super::call::Choice;
use super::*;

/// Where an operator is written: `span` is the whole expression, which
/// messages point at, and `op` is the operator itself, where the editor
/// notes the function it calls. A call the compiler writes for something
/// that is not an operator, such as the `str` that `print` calls, has no
/// `op`.
#[derive(Clone, Copy)]
pub(super) struct OpAt {
  pub(super) span: Span,
  pub(super) op: Option<Span>,
}

impl OpAt {
  /// The call written for the expression at `span`, which has no operator.
  pub(super) fn whole(span: Span) -> OpAt {
    OpAt { span, op: None }
  }
}

/// Whether an operator on a value of this type calls a function of its
/// package rather than working on it directly.
pub(super) fn calls_fn(ty: &Ty) -> bool {
  matches!(ty, Ty::Struct(..) | Ty::Enum(..) | Ty::Param(..))
}

impl<'a> FnCx<'a> {
  /// The call that `l op rhs` means, or `op l` when `rhs` is `None`, with
  /// `l` already lowered. The operator is `symbol`, written at `at`. `name` is the function, `op_add` for `+`. The
  /// function's second parameter gives `rhs` its type, so `v * 2.0` passes
  /// an `f32` when `op_mul` takes one, and its return type is the result's.
  #[allow(clippy::too_many_arguments)]
  pub(super) fn operator_fn_call(
    &mut self,
    symbol: &str,
    name: &str,
    l: Operand,
    lty: &Ty,
    rhs: Option<&Expr>,
    hint: Option<&Ty>,
    at: OpAt,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let g = self.g;
    let span = at.span;
    let what = format!("`{symbol}`");
    if self.refuse_call_in_constant(&what, name, lty, span) {
      return bad();
    }
    let arity = if rhs.is_some() { 2 } else { 1 };
    let l = match rhs {
      Some(rhs) => self.pin(l, lty, has_call(rhs), span, out),
      None => l,
    };
    // Functions for the left operand's type are chosen between by the
    // right one, which may be lowered for that now.
    let later: Vec<(Option<bool>, &Expr)> = rhs.iter().map(|r| (Some(false), *r)).collect();
    let mut early = Vec::new();
    let mut choice = Choice::default();
    let bounds = self.bounds;
    let mut found = find_fn(g, bounds, name, lty, Reach::Type, &mut |ids| {
      self.choose(ids, lty, &later, false, &mut early, &mut choice)
    });
    if !choice.ambiguous.is_empty() {
      self.choice_error(span, name, &choice);
      return bad();
    }
    if found.is_none() && !choice.rejected.is_empty() {
      // One that takes the wrong number of operands is told below.
      let only = choice.rejected.iter().all(|&id| id == choice.rejected[0]);
      if only
        || choice
          .rejected
          .iter()
          .all(|&id| g.sigs[id].params.len() != arity)
      {
        found = Some(Found::Func(choice.rejected[0]));
      } else {
        self.choice_error(span, name, &choice);
        return bad();
      }
    }
    let mut early = early.pop();
    let mut rhs_expr =
      |this: &mut Self, rhs: &Expr, want: &Ty, out: &mut Vec<ir::Stmt>| match early.take() {
        Some(mut e) => {
          out.append(&mut e.code);
          (e.op, e.ty)
        }
        None => this.expr(rhs, Some(want), out),
      };
    let required: Sig;
    let (callee, sig) = match found {
      Some(Found::Func(fid)) => {
        if let Some(op) = at.op {
          g.note_func(op, fid);
        }
        (Some(fid), &g.sigs[fid])
      }
      Some(Found::Required(req)) => {
        required = req.sig_for(lty);
        (None, &required)
      }
      // The compiler writes only `eq`, `hash` and `compare`.
      Some(Found::Derived) | None => {
        let shown = self.name(lty);
        let wanted = if arity == 2 {
          format!("fn {name}(a: {shown}, b: {shown}): {shown}")
        } else {
          format!("fn {name}(x: {shown}): {shown}")
        };
        let fix = self.missing_fn_fix(name, lty, &wanted);
        self.err(
          span,
          format!("{what} cannot be applied to `{shown}`; {fix}"),
        );
        return bad();
      }
    };
    if sig.params.len() != arity || sig.params.iter().any(|p| p.is_mut) {
      let shown = self.name(lty);
      let operands = if arity == 2 {
        "two parameters, the operands"
      } else {
        "one parameter, the operand"
      };
      let msg = format!(
        "{what} calls the `{name}` of `{shown}`, which must take {operands}, none of them `mut`"
      );
      self.err(span, msg);
      return bad();
    }

    let mut args = vec![ir::Arg::Value(l)];
    let rv = match callee {
      // A generic function's type arguments come from the operands, as
      // for a call.
      Some(fid) => {
        let mut inf = Infer::new(sig.type_params.len(), &sig.ret, hint);
        self.unify(&mut inf, &sig.params[0].ty, lty, span);
        if let Some(rhs) = rhs {
          let want = inf.hint(&sig.params[1].ty);
          let (r, rty) = rhs_expr(self, rhs, &want, out);
          self.unify(&mut inf, &sig.params[1].ty, &rty, rhs.span);
          args.push(ir::Arg::Value(r));
        }
        let Some(type_args) = self.type_args(inf, &sig.type_params, name, span) else {
          return bad();
        };
        self.check_bounds(sig, &type_args, span);
        Rvalue::Call(fid, type_args, args)
      }
      // A bound's function has the types of this function already.
      None => {
        if let Some(rhs) = rhs {
          let want = &sig.params[1].ty;
          let (r, rty) = rhs_expr(self, rhs, want, out);
          self.expect(&rty, want, rhs.span);
          args.push(ir::Arg::Value(r));
        }
        Rvalue::Required {
          name: name.to_string(),
          params: sig.params.iter().map(|p| p.ty.clone()).collect(),
          ret: sig.ret.clone(),
          args,
        }
      }
    };
    let ret = match &rv {
      Rvalue::Call(_, type_args, _) => sig.ret.subst(type_args),
      _ => sig.ret.clone(),
    };
    if ret == Ty::Unit {
      let msg = format!("{what} needs a value, but the `{name}` it calls returns none");
      self.err(span, msg);
      return bad();
    }
    (self.temp(out, ret.clone(), rv, span), ret)
  }

  /// Reports an operator, `what`, that would call the program's function
  /// `name` in a constant or a global's first value, which run none.
  pub(super) fn refuse_call_in_constant(
    &mut self,
    what: &str,
    name: &str,
    ty: &Ty,
    span: Span,
  ) -> bool {
    let Some(usage) = self.constant else {
      return false;
    };
    let shown = self.name(ty);
    let msg = match usage {
      ConstUse::Compiled => format!(
        "{what} on a `{shown}` calls its `{name}`, which only the running program can do, so a constant cannot use it"
      ),
      ConstUse::Global => format!(
        "{what} on a `{shown}` calls its `{name}`, and a global's first value runs none of the program's code; set it from a function"
      ),
    };
    self.err(span, msg);
    true
  }

  /// How to give a type the function `name` that an operator needs, which
  /// would have the signature `wanted`.
  pub(super) fn missing_fn_fix(&self, name: &str, ty: &Ty, wanted: &str) -> String {
    let shown = self.name(ty);
    if matches!(ty, Ty::Param(..)) {
      let bound = match name {
        "eq" => "Eq",
        "str" => "Str",
        "compare" => "Ord",
        _ => return format!("give `{shown}` a bound that requires `{wanted}`"),
      };
      format!("give `{shown}` a bound that requires `{name}`, such as `{shown}: {bound}`")
    } else if !ty.is_declared() || self.g.tt.pkg_of(ty) == PRELUDE_PKG {
      // A program cannot give a built-in type a function the compiler
      // calls.
      format!("it has no `{name}`")
    } else {
      format!("define `{wanted}` to allow it")
    }
  }
}
