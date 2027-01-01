//! Calls: finding the function, typing the arguments, checking bounds,
//! and the exclusivity rule across arguments.

use super::*;

/// An argument or element lowered before the ones in front of it, to give
/// a literal among them its type. Its code goes in its place, so the order
/// they run in is unchanged.
pub(super) struct EarlyArg {
  pub(super) index: usize,
  pub(super) op: Operand,
  pub(super) ty: Ty,
  pub(super) code: Vec<ir::Stmt>,
}

/// What choosing among functions that share a name and a first parameter
/// found, besides the one chosen: those the arguments ruled out, and those
/// they could not tell apart.
#[derive(Default)]
pub(super) struct Choice {
  pub(super) rejected: Vec<ir::FuncId>,
  pub(super) ambiguous: Vec<ir::FuncId>,
  /// The number of arguments, counting the first.
  count: usize,
}

/// An argument whose form says which parameters it can be passed for,
/// without lowering it, which could need the parameter's type.
enum Form {
  /// A closure with this many parameters.
  Closure(usize),
  /// A string literal, which C may take as text.
  Str,
  Bool,
  /// `[...]`, which may be a `Vec`, a fixed array, or empty, a `Map`.
  List {
    empty: bool,
  },
  Map,
}

impl Form {
  fn of(e: &Expr) -> Option<Form> {
    Some(match &e.kind {
      ExprKind::Closure { params, .. } => Form::Closure(params.len()),
      ExprKind::Str(_) => Form::Str,
      ExprKind::Bool(_) => Form::Bool,
      ExprKind::ArrayLit(elems) => Form::List {
        empty: elems.is_empty(),
      },
      ExprKind::ArrayRepeat(..) => Form::List { empty: false },
      ExprKind::MapLit(_) => Form::Map,
      _ => return None,
    })
  }

  fn fits(&self, param: &Ty) -> bool {
    if matches!(param, Ty::Param(..)) {
      return true;
    }
    match self {
      Form::Closure(n) => matches!(param, Ty::Fn(f) if f.params.len() == *n),
      Form::Str => matches!(param, Ty::Str | Ty::CStr | Ty::Ptr(_)),
      Form::Bool => *param == Ty::Bool,
      Form::List { empty } => {
        matches!(param, Ty::Vec(_) | Ty::Array(..) | Ty::Ptr(_))
          || *empty && matches!(param, Ty::Map(..))
      }
      Form::Map => matches!(param, Ty::Map(..)),
    }
  }
}

/// Whether a number literal can be passed for a parameter of type `param`.
fn literal_fits(param: &Ty, literal: Untyped) -> bool {
  match param {
    Ty::Float(_) => true,
    Ty::Int(_) => literal == Untyped::Int,
    _ => param.has_params(),
  }
}

/// The type a number literal has when nothing gives it another.
fn literal_default(literal: Untyped) -> Ty {
  match literal {
    Untyped::Int => Ty::Int(IntTy::I64),
    Untyped::Float => Ty::Float(FloatTy::F64),
  }
}

impl<'a> FnCx<'a> {
  /// Chooses among `ids`, functions that take a first argument of type
  /// `first`, by the whole of that type and the arguments after it,
  /// `later`: by their number, then by the type of each that tells the
  /// functions apart. A loop's body counts as
  /// a last argument when `looped`. An argument with a type of its own is
  /// lowered early for this, into `early`, and keeps its place in the
  /// order the arguments run; a literal or a closure is told by its form.
  /// When several fit, a number literal prefers its own default type, as
  /// `1` is an `i64` when nothing says otherwise.
  pub(super) fn choose(
    &mut self,
    ids: &[ir::FuncId],
    first: &Ty,
    later: &[(Option<bool>, &Expr)],
    looped: bool,
    early: &mut Vec<EarlyArg>,
    choice: &mut Choice,
  ) -> Option<ir::FuncId> {
    let g = self.g;
    let count = later.len() + 1;
    choice.count = count;
    let mut left: Vec<ir::FuncId> = ids
      .iter()
      .copied()
      .filter(|&id| {
        let params = &g.sigs[id].params;
        // One with no parameters has no head either, and is no answer.
        (params.first()).is_some_and(|p| fits(&p.ty, first, g.sigs[id].type_params.len()))
          && params.len() == count
          || looped
            && params.len() == count + 1
            && matches!(params.last(), Some(ParamSig { ty: Ty::Fn(f), is_mut: false }) if f.ret == Ty::Bool)
      })
      .collect();
    // The positions of literals that told functions apart, to prefer
    // their default types among those that are left.
    let mut literals: Vec<(usize, Untyped)> = Vec::new();
    for (k, (marker, arg)) in later.iter().enumerate() {
      if left.len() < 2 {
        break;
      }
      let i = k + 1;
      let param = |id: ir::FuncId| &g.sigs[id].params[i].ty;
      if left.iter().all(|&id| param(id) == param(left[0])) {
        continue;
      }
      let type_params = |id: ir::FuncId| g.sigs[id].type_params.len();
      let keep: Vec<ir::FuncId> = if let Some(literal) = untyped(arg) {
        literals.push((i, literal));
        left
          .iter()
          .copied()
          .filter(|&id| literal_fits(param(id), literal))
          .collect()
      } else if let Some(form) = Form::of(arg) {
        left
          .iter()
          .copied()
          .filter(|&id| form.fits(param(id)))
          .collect()
      } else if *marker != Some(true) && self.self_typed(arg) {
        let ty = match early.iter().find(|e| e.index == i) {
          Some(e) => e.ty.clone(),
          None => {
            let mut code = Vec::new();
            // Whether a lent function may go here is told as it is passed.
            let (op, ty) = self.expr_inner(arg, None, &mut code);
            early.push(EarlyArg {
              index: i,
              op,
              ty: ty.clone(),
              code,
            });
            ty
          }
        };
        (left.iter().copied())
          .filter(|&id| fits(param(id), &ty, type_params(id)))
          .collect()
      } else {
        continue;
      };
      if keep.is_empty() {
        choice.rejected.extend_from_slice(&left);
        return None;
      }
      left = keep;
    }
    if left.is_empty() {
      choice.rejected.extend_from_slice(ids);
      return None;
    }
    if left.len() > 1 {
      let defaults: Vec<ir::FuncId> = (left.iter().copied())
        .filter(|&id| {
          (literals.iter()).all(|&(i, lit)| g.sigs[id].params[i].ty == literal_default(lit))
        })
        .collect();
      if let [id] = defaults[..] {
        return Some(id);
      }
      choice.ambiguous = left.clone();
    }
    Some(left[0])
  }

  /// A function as an error message lists it: `name(A, mut B): R`.
  fn shown_sig(&self, name: &str, id: ir::FuncId) -> String {
    let sig = &self.g.sigs[id];
    let params: Vec<String> = sig
      .params
      .iter()
      .map(|p| format!("{}{}", if p.is_mut { "mut " } else { "" }, self.name(&p.ty)))
      .collect();
    let ret = match &sig.ret {
      Ty::Unit => String::new(),
      ret => format!(": {}", self.name(ret)),
    };
    format!("`{name}({}){ret}`", params.join(", "))
  }

  /// The error for a call whose arguments fit none of the functions that
  /// take its first one, or more than one.
  pub(super) fn choice_error(&mut self, span: Span, name: &str, choice: &Choice) {
    let listed = |ids: &[ir::FuncId]| {
      let mut shown: Vec<String> = Vec::new();
      for &id in ids {
        let s = self.shown_sig(name, id);
        if !shown.contains(&s) {
          shown.push(s);
        }
      }
      shown.join(", ")
    };
    let g = self.g;
    let msg = if !choice.ambiguous.is_empty() {
      format!(
        "these arguments fit more than one `{name}`: {}; say which by giving an argument its type, as `let v: Vec[i64] = []` does",
        listed(&choice.ambiguous)
      )
    } else if (choice.rejected.iter()).all(|&id| g.sigs[id].params.len() != choice.count) {
      format!(
        "no `{name}` takes {} argument(s), counting the first; there are {}",
        choice.count,
        listed(&choice.rejected)
      )
    } else {
      format!(
        "no `{name}` takes these arguments; there are {}",
        listed(&choice.rejected)
      )
    };
    self.err(span, msg);
  }

  /// For a call that finds no function for the type of its first
  /// argument: another package's public one that takes it, which the file
  /// can import by name or call by the package's name.
  fn elsewhere_hint(&self, span: Span, name: &str, ty: &Ty) -> Option<String> {
    let g = self.g;
    let takes =
      |_, id| g.pub_fns.contains(&id) && g.sigs[id].params.first().is_some_and(|q| q.ty == *ty);
    let p = g.pkgs_with_fn(name, takes).next()?;
    let pkg = &g.pkgs.names[p];
    let path = &g.pkgs.paths[p];
    let qualified = match g.alias_of(span, p) {
      Some(alias) => format!("write `{alias}.{name}(...)` with the value first"),
      None => format!("`import \"{path}\"` and write `{pkg}.{name}(...)` with the value first"),
    };
    Some(format!(
      "package `{pkg}` has one: import it by name, as `import \"{path}\" {{ {name} }}`, or {qualified}"
    ))
  }

  /// The error for a call that could mean `found`, which the file sees,
  /// or `other`, in the package of the type of its first argument.
  fn clash(&mut self, span: Span, name: &str, ty: &Ty, found: ir::FuncId, other: ir::FuncId) {
    let g = self.g;
    let here = g.pkg_at(span);
    let mine = g.fn_pkgs.get(&found).copied().unwrap_or(here);
    let theirs = g.fn_pkgs.get(&other).copied().unwrap_or(here);
    let (seen, rename) = if mine == here {
      (
        format!("this package's `{name}`"),
        "rename this package's".to_string(),
      )
    } else {
      (
        format!(
          "the `{name}` imported from package `{}`",
          g.pkgs.names[mine]
        ),
        "rename the import with `as`".to_string(),
      )
    };
    let pkg = &g.pkgs.names[theirs];
    let call = match g.alias_of(span, theirs) {
      Some(alias) => format!("`{alias}.{name}(...)`"),
      None => format!(
        "`{pkg}.{name}(...)` after `import \"{}\"`",
        g.pkgs.paths[theirs]
      ),
    };
    let msg = format!(
      "`{name}` could be {seen} or package `{pkg}`'s, as both take {} `{}` first; {rename}, or call the other as {call}",
      super::pattern::article(&self.name(ty)),
      self.name(ty),
    );
    self.err(span, msg);
  }

  /// For a call whose first argument has a type that no function of the
  /// name takes first, which is often a call with its arguments out of
  /// order: which parameter takes that type, or else what goes first.
  fn order_hint(&self, name: &str, ty: &Ty, reach: Reach) -> Option<String> {
    let g = self.g;
    let mut pkgs = match reach {
      Reach::Type => vec![g.tt.pkg_of(ty)],
      Reach::Call { here, named } => vec![g.tt.pkg_of(ty), named.unwrap_or(here)],
      Reach::In(p) => vec![p],
    };
    pkgs.dedup();
    let fns: Vec<usize> = pkgs
      .iter()
      .flat_map(|&p| g.overloads.named(&key(p, name)))
      .map(|&(_, id)| id)
      .collect();
    let shown = |id: usize| self.shown_sig(name, id);
    let later: Vec<(usize, usize)> = fns
      .iter()
      .filter_map(|&id| {
        let at = g.sigs[id].params.iter().skip(1).position(|p| p.ty == *ty)?;
        Some((id, at + 2))
      })
      .collect();
    if let Some(&(_, at)) = later.first() {
      let place = if later.iter().all(|&(_, a)| a == at) {
        format!("as its {} argument", ordinal(at))
      } else {
        "after its first argument".to_string()
      };
      let sigs: Vec<String> = later.iter().map(|&(id, _)| shown(id)).collect();
      return Some(format!(
        "`{name}` takes `{}` {place}: {}",
        self.name(ty),
        sigs.join(", ")
      ));
    }
    let mut firsts: Vec<String> = Vec::new();
    for &id in &fns {
      if let Some(p) = g.sigs[id].params.first() {
        let first = format!("`{}`", self.name(&p.ty));
        if !firsts.contains(&first) {
          firsts.push(first);
        }
      }
    }
    if firsts.is_empty() {
      return None;
    }
    Some(format!("`{name}` takes {} first", firsts.join(" or ")))
  }

  /// For a method such as `map` called on an `Option` or a `Result`, which
  /// have only a few: the Pithy way to do what it would.
  fn helper_hint(&self, ty: &Ty, name: &str) -> Option<String> {
    let Ty::Enum(eid, _) = ty else {
      return None;
    };
    let is =
      |enum_name: &str| matches!(self.g.types.get(enum_name), Some(TypeDef::Enum(id)) if id == eid);
    let expect = if name == "expect" {
      "; `unwrap` traps at the line of its call, so it needs no message"
    } else {
      ""
    };
    if is("Option") {
      return Some(format!(
        "`Option` has `is_some`, `is_none`, `unwrap`, `unwrap_or` and `or_else`{expect}; for the rest, take the value out with `let Option.Some(x) = v else {{ ... }}`, a `match`, or `try v`"
      ));
    }
    if is("Result") {
      return Some(format!(
        "`Result` has `is_ok`, `is_err`, `unwrap` and `unwrap_or`{expect}; for the rest, take it apart with `let Result.Ok(x) = r else {{ ... }}` or a `match`, or pass the error on with `try r`"
      ));
    }
    None
  }

  /// The type of a literal that is the first argument of a call, such as
  /// the `0.0` of `math.max(0.0, x)`, when functions of the name take
  /// different numbers first: that of the next argument with a type of its
  /// own, as the other side of `1 + x` gives the `1` its type, provided a
  /// function takes it first. That argument is lowered now, and returned
  /// with whether the literal takes its type.
  fn literal_first_arg(
    &mut self,
    all: &[(Option<bool>, &Expr)],
    fns: &[(Option<Head>, ir::FuncId)],
  ) -> Option<(EarlyArg, bool)> {
    let (_, first) = all.first()?;
    let numbers = fns
      .iter()
      .filter(|(h, _)| matches!(h, Some(Head::Int(_) | Head::Float(_))))
      .count();
    let literal = untyped(first)?;
    if numbers < 2 {
      return None;
    }
    let others = all
      .iter()
      .enumerate()
      .skip(1)
      .filter(|(_, (m, _))| *m != Some(true));
    let (early, fits) = self.typed_neighbour(literal, others.map(|(k, (_, e))| (k, *e)))?;
    let taken = fits && fns.iter().any(|(h, _)| *h == early.ty.head());
    Some((early, taken))
  }

  /// The first of `others` with a type of its own, lowered now to give a
  /// literal before it its type, with whether that type fits the literal:
  /// any number type for an integer literal, a float type for a float one.
  pub(super) fn typed_neighbour<'e>(
    &mut self,
    literal: Untyped,
    mut others: impl Iterator<Item = (usize, &'e Expr)>,
  ) -> Option<(EarlyArg, bool)> {
    let (index, e) = others.find(|(_, e)| self.self_typed(e))?;
    let mut code = Vec::new();
    let (op, ty) = self.expr_inner(e, None, &mut code);
    let fits = match &ty {
      Ty::Float(_) => true,
      Ty::Int(_) => literal == Untyped::Int,
      _ => false,
    };
    Some((
      EarlyArg {
        index,
        op,
        ty,
        code,
      },
      fits,
    ))
  }

  /// Whether an expression has a type of its own, which no context could
  /// change: a variable, its fields and elements, a method of one, an
  /// `as`, a call of a function whose return type is not generic, and
  /// arithmetic on these. Not `[]` or `Option.None`, say, which need one.
  fn self_typed(&self, e: &Expr) -> bool {
    self.typed(e, false)
  }

  /// The same, for an expression in a branch that has not been checked: a
  /// name that is not known yet is taken for a variable the branch or its
  /// pattern declares.
  pub(super) fn typed_there(&self, e: &Expr) -> bool {
    self.typed(e, true)
  }

  fn typed(&self, e: &Expr, unseen: bool) -> bool {
    match &e.kind {
      ExprKind::Name(n) => match self.meaning(n, e.span) {
        Meaning::Local | Meaning::Global | Meaning::Const => true,
        Meaning::Unknown => unseen,
        _ => false,
      },
      ExprKind::Field(base, _)
      | ExprKind::Index(base, ..)
      | ExprKind::Unary(_, base)
      | ExprKind::MethodCall { recv: base, .. } => self.typed(base, unseen),
      ExprKind::Binary(_, _, l, r) => self.typed(l, unseen) || self.typed(r, unseen),
      ExprKind::Cast(..) | ExprKind::Range(..) => true,
      ExprKind::Call { callee, .. } => {
        let fns = self.g.callee_fns(callee.span, &callee.name);
        !fns.is_empty() && fns.iter().all(|&f| !self.g.sigs[f].ret.has_params())
      }
      _ => false,
    }
  }

  /// Reports each type argument that does not satisfy a bound of its type parameter.
  pub(super) fn check_bounds(&mut self, sig: &Sig, type_args: &[Ty], span: Span) {
    for (arg, arg_bounds) in type_args.iter().zip(&sig.bounds) {
      for &bound in arg_bounds {
        if let Err(why) = satisfies(self.g, self.bounds, arg, bound, &mut Vec::new()) {
          self.err(span, why);
        }
      }
    }
  }

  /// Lowers a call and applies the exclusivity rule to its arguments.
  /// `recv` is the receiver of `recv.f(args)`, which becomes the first argument.
  pub(super) fn call(
    &mut self,
    callee: &Ident,
    recv: Option<&Expr>,
    args: &[Arg],
    hint: Option<&Ty>,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let g = self.g;
    let name = callee.name.as_str();
    let used_from = self.f.uses.len();
    // A loop's body, for this call if it is the loop's, but never for a
    // call inside it.
    let for_body = self
      .for_call
      .take_if(|(at, _)| *at == span)
      .map(|(_, body)| body);
    // `pkg.f(x)` with `pkg` not imported here reads as a method call on a
    // value named `pkg`; say what it is instead.
    if let Some(Expr {
      kind: ExprKind::Name(n),
      span: recv_span,
      ..
    }) = recv
      && !matches!(
        self.meaning(n, *recv_span),
        Meaning::Local | Meaning::Global | Meaning::Const
      )
      && let Some(why) = g.not_imported(*recv_span, n, Some(&format!("{name}(...)")))
    {
      self.err(*recv_span, format!("unknown variable `{n}`; {why}"));
      return bad();
    }
    if name == "drop" {
      self.err(
                callee.span,
                "`drop` runs by itself when the last handle to a `Shared` box goes; calling it as well would run it twice",
            );
      return bad();
    }

    // `pkg.f` is in that package. `f(x)` and `x.f()` are the same call:
    // `f` is what the file can see, or is in the package of the type of
    // `x`, which only that type can tell.
    let here = g.pkg_at(callee.span);
    let (reach, short, fns) = g.fns_at(callee.span, name);
    let method = recv.is_some();
    // `c.null()` and `c.is_null(p)` work on a C function pointer as on a
    // `ptr`, which their signatures cannot say.
    if let &[(_, fid)] = &fns[..]
      && recv.is_none()
      && let Some(kind @ (InPlace::Null | InPlace::IsNull)) = g.in_place_fns.get(&fid).copied()
    {
      match (kind, hint, args) {
        (InPlace::Null, Some(ty @ Ty::CFn(_)), []) => {
          g.note_func(callee.span, fid);
          return (
            self.temp(out, ty.clone(), Rvalue::PtrNull, span),
            ty.clone(),
          );
        }
        (InPlace::IsNull, _, [arg]) if !arg.is_mut => {
          g.note_func(callee.span, fid);
          let (op, ty) = self.expr(&arg.expr, None, out);
          if !matches!(ty, Ty::Ptr(_) | Ty::CFn(_) | Ty::Error) {
            let ty = self.name(&ty);
            let msg = format!(
              "`is_null` takes a `ptr[T]` or an `extern fn`, not {} `{ty}`",
              super::pattern::article(&ty)
            );
            self.err(arg.expr.span, msg);
            return bad();
          }
          let bool_ty = Ty::Bool;
          return (
            self.temp(out, bool_ty.clone(), Rvalue::PtrIsNull(op), span),
            bool_ty,
          );
        }
        _ => {}
      }
    }
    // A plain call of a name another package uses as well may reach that
    // package through the type of its first argument. With one function
    // here, that function's first parameter gives the argument a type
    // when it has none of its own, as `[]` does.
    let mut first_hint: Option<Ty> = None;
    let by_type = !method && !fns.is_empty() && fns.len() < 2 && !args.is_empty() && {
      let param = fns.first().and_then(|&(_, id)| g.sigs[id].params.first());
      let plain =
        param.is_none_or(|p| !matches!(p.ty, Ty::Fn(_) | Ty::CFn(_) | Ty::Ptr(_) | Ty::CStr));
      if let Some(p) = param
        && !p.ty.has_params()
        && !args[0].is_mut
        && !self.self_typed(&args[0].expr)
      {
        first_hint = Some(p.ty.clone());
      }
      plain && g.elsewhere(reach, short)
    };
    let by_first_arg = fns.len() > 1
      || g.required.contains(short)
      || method
      || by_type
      || (fns.is_empty() && !args.is_empty() && g.elsewhere(reach, short));
    // A function-typed variable of this name is what `f(x)` reaches.
    // `x.f(a)` calls the function stored in field `f` of `x`, unless the
    // type of `x` has a function `f` too, which is an error.
    let later_calls = args.iter().any(|a| has_call(&a.expr));
    let mut recv = recv;
    let mut value: Option<(Place, Rc<FnTy>)> = None;
    // The receiver, when looking for a field holding a function lowered it.
    let mut lowered_recv: Option<PlaceInfo> = None;
    // The function is stored in a `Shared`, where it can replace itself.
    let mut value_shared = false;
    let meaning = (!method).then(|| self.meaning(name, callee.span));
    if let Some(Meaning::Local) = meaning
      && let Some(local) = self.lookup(name)
      && let Ty::CFn(_) = &self.f.locals[local].ty
    {
      let msg = format!(
        "`{name}` is a pointer to a C function, which Pithy code cannot call; only C calls it"
      );
      self.err(callee.span, msg);
      return bad();
    }
    if let Some(Meaning::Local) = meaning
      && let Some(local) = self.lookup(name)
      && let Ty::Fn(f) = &self.f.locals[local].ty
    {
      self.note_local(callee.span, local);
      value = Some((
        Place {
          local,
          proj: Vec::new(),
        },
        f.clone(),
      ));
    } else if let Some(Meaning::Global) = meaning
      && let Some(id) = g.find(&g.global_ids, callee.span, name)
      && let Ty::Fn(f) = &g.globals[id].ty
    {
      // A global can be given another function while this one runs.
      let Some(pi) = self.global_place(id, callee.span, out) else {
        return bad();
      };
      value_shared = true;
      value = Some((pi.place, f.clone()));
    } else if let Some(base) = recv
      && method
    {
      // A receiver `v[a..b]` is a view, as an argument is.
      self.next.view = super::expr::may_be_part(base);
      let pi = self.lower_place(base, later_calls, out);
      self.next = Next::default();
      let Some(mut pi) = pi else {
        return bad();
      };
      let mut ty = &pi.ty;
      while let Ty::Rc(inner) = ty {
        ty = inner;
      }
      let field = match ty {
        Ty::Struct(sid, type_args) => g.tt.structs[*sid]
          .fields
          .iter()
          .position(|(n, _)| n == name)
          .and_then(
            |idx| match g.tt.structs[*sid].fields[idx].1.subst(type_args) {
              Ty::Fn(f) => Some((*sid, idx, f)),
              _ => None,
            },
          ),
        _ => None,
      };
      if let Some((sid, idx, f)) = field {
        if let Some(Found::Func(_) | Found::Required(_)) =
          find_fn(g, self.bounds, short, &pi.ty, reach, &mut any_fn)
        {
          self.field_call_clash(&pi.ty, callee);
        }
        unbox(&mut pi);
        self.check_field_pub(sid, idx, callee.span);
        pi.place.proj.push(Proj::Field(idx));
        value_shared = pi.shared;
        value = Some((pi.place, f));
        recv = None;
      } else {
        // A function in the package of the receiver's type may fit.
        lowered_recv = Some(pi);
      }
    }

    // `None` marks the receiver, which borrows mutably without a marker.
    let mut all: Vec<(Option<bool>, &Expr)> = Vec::new();
    if let Some(recv) = recv {
      all.push((None, recv));
    }
    all.extend(args.iter().map(|a| (Some(a.is_mut), &a.expr)));

    // The first argument, when it had to be lowered to choose the function.
    let mut first: Option<PlaceInfo> = None;
    // Later arguments lowered before the first: to give a literal there
    // its type, or to choose among functions that take the first.
    let mut early: Vec<EarlyArg> = Vec::new();
    let derived_sig: Sig;
    let local_sig: Sig;
    let (target, sig) = if let Some((mut place, f)) = value {
      // A stored function is copied first if the arguments could
      // replace it, so that the call runs the one that was there.
      if f.escaping && (later_calls || value_shared || f.params.iter().any(|(_, is_mut)| *is_mut)) {
        let ty = Ty::Fn(f.clone());
        let Operand::Local(local) = self.temp(out, ty, Rvalue::Read(place), span) else {
          unreachable!()
        };
        place = Place {
          local,
          proj: Vec::new(),
        };
      }
      local_sig = Sig {
        type_params: Vec::new(),
        bounds: Vec::new(),
        params: f
          .params
          .iter()
          .map(|(ty, is_mut)| ParamSig {
            ty: ty.clone(),
            is_mut: *is_mut,
          })
          .collect(),
        ret: f.ret.clone(),
        fixed: None,
      };
      (Callee::Value(place), &local_sig)
    } else if let ([(_, fid)], false) = (&fns[..], by_first_arg) {
      g.check_fn_visible(callee.span, name, *fid);
      g.note_func(callee.span, *fid);
      (Callee::User(*fid), &g.sigs[*fid])
    } else if !by_first_arg {
      // A call with no arguments has no type to look in another package
      // by, but may have meant a function there.
      let there = g
        .pkgs_with_fn(name, |_, id| g.pub_fns.contains(&id))
        .find(|&p| p != here);
      let alias = there.and_then(|p| g.alias_of(callee.span, p));
      // A function with a parameter is reached through its type.
      let by_type = there.is_some_and(|p| {
        (g.overloads.named(&key(p, name)).iter())
          .any(|&(_, id)| g.pub_fns.contains(&id) && !g.sigs[id].params.is_empty())
      });
      let through = if by_type {
        format!(", or `{name}(x, ...)` when `x` is of one of its types")
      } else {
        String::new()
      };
      let msg = match (there, alias) {
        (Some(p), Some(alias)) if !name.contains('.') => format!(
          "unknown function `{name}`; package `{}` has one: write `{alias}.{name}(...)`{through}",
          g.pkgs.names[p],
        ),
        (Some(p), None) if !name.contains('.') && by_type => format!(
          "unknown function `{name}`; package `{}` has one, which `{name}(x, ...)` reaches through the type of `x`",
          g.pkgs.names[p],
        ),
        _ if g.test_keys.contains_key(&key(here, name)) => {
          format!("`{name}` is a test, which only `pithy test` calls")
        }
        _ => match g.named_elsewhere(callee.span, name) {
          Some(why) => format!("unknown function `{name}`; {why}"),
          None => format!("unknown function `{name}`"),
        },
      };
      self.err(callee.span, msg);
      return bad();
    } else if all.is_empty()
      && let Some(&(_, fid)) = fns.iter().find(|&&(_, id)| g.sigs[id].params.is_empty())
    {
      // Of the functions that share the name, the one with no parameters.
      g.check_fn_visible(callee.span, name, fid);
      g.note_func(callee.span, fid);
      (Callee::User(fid), &g.sigs[fid])
    } else {
      // Several functions share the name, or a trait requires it. The
      // type of the first argument, found without a hint, picks one.
      let Some((_, arg)) = all.first() else {
        let msg = format!("`{name}` is chosen by the type of its first argument, so it needs one");
        self.err(span, msg);
        return bad();
      };
      let later_calls = all[1..].iter().any(|(_, e)| has_call(e));
      let mut literal_ty = first_hint.take();
      if let Some((arg, taken)) = self.literal_first_arg(&all, &fns) {
        literal_ty = taken.then(|| arg.ty.clone());
        early.push(arg);
      }
      let pi = match (lowered_recv.take(), literal_ty) {
        (Some(pi), _) => pi,
        (None, Some(ty)) => {
          let (op, ty) = self.expr(arg, Some(&ty), out);
          match self.temp_place(op, ty, arg.span, out) {
            Some(pi) => pi,
            None => return bad(),
          }
        }
        (None, None) => {
          self.next.view = super::expr::may_be_part(arg);
          let pi = self.lower_place(arg, later_calls, out);
          self.next = Next::default();
          match pi {
            Some(pi) => pi,
            None => return bad(),
          }
        }
      };
      if let Ty::Fn(_) = pi.ty {
        let msg = format!(
          "`{name}` is chosen by the type of its first argument, which cannot be a function"
        );
        self.err(arg.span, msg);
        return bad();
      }
      let bounds = self.bounds;
      let looped = for_body.is_some();
      let first_ty = pi.ty.clone();
      let mut choice = Choice::default();
      let found = find_fn(g, bounds, short, &pi.ty, reach, &mut |ids| {
        self.choose(ids, &first_ty, &all[1..], looped, &mut early, &mut choice)
      });
      if let Some(Found::Func(fid)) = found {
        if !choice.ambiguous.is_empty() {
          self.choice_error(span, name, &choice);
          return bad();
        }
        let mut theirs = Choice::default();
        let other = rival(g, short, &pi.ty, reach, fid, &mut |ids| {
          self.choose(ids, &first_ty, &all[1..], looped, &mut early, &mut theirs)
        });
        if let Some(other) = other {
          self.clash(callee.span, name, &pi.ty, fid, other);
          return bad();
        }
      }
      // With only one function to choose, the call goes on with it, to
      // say which argument does not fit it.
      let only = choice
        .rejected
        .first()
        .filter(|&&id| choice.rejected.iter().all(|&r| r == id));
      let found = found.or(only.map(|&id| Found::Func(id)));
      // A fixed array with no function of its own has those of a `Vec`.
      let mut pi = pi;
      let mut found = found;
      if found.is_none()
        && let Ty::Array(elem, n) = pi.ty.clone()
      {
        let vec_ty = Ty::Vec(elem.clone());
        found = find_fn(g, bounds, short, &vec_ty, reach, &mut |ids| {
          self.choose(ids, &vec_ty, &all[1..], looped, &mut early, &mut choice)
        });
        if !choice.ambiguous.is_empty() {
          self.choice_error(span, name, &choice);
          return bad();
        }
        if let Some(Found::Func(fid)) = found {
          if g.sigs[fid].params[0].is_mut {
            let msg = format!(
              "`{name}` changes the `Vec` it is given, and this is a `{}`, whose length is fixed; make a `Vec` of it first, `var v = a[0..]`",
              self.name(&pi.ty)
            );
            self.err(arg.span, msg);
            return bad();
          }
          let (op, _) = self.read(pi, arg.span, out);
          let (op, ty) = self.array_as_vec(op, &elem, n, true, arg.span, out);
          pi = match self.temp_place(op, ty, arg.span, out) {
            Some(pi) => pi,
            None => return bad(),
          };
        }
      }
      let Some(found) = found else {
        if !choice.rejected.is_empty() {
          self.choice_error(span, name, &choice);
          return bad();
        }
        let msg = if !method && fns.is_empty() {
          let mut msg = format!("unknown function `{name}`");
          if let Some(hint) = self.elsewhere_hint(callee.span, name, &pi.ty) {
            msg = format!("{msg}; {hint}");
          }
          msg
        } else if matches!(pi.ty, Ty::Param(..)) {
          format!(
            "no bound of `{}` requires a function `{name}`",
            self.name(&pi.ty)
          )
        } else {
          let ty = &pi.ty;
          let mut msg = format!(
            "there is no function `{name}` for a first argument of type `{}`",
            self.name(ty)
          );
          if matches!(ty, Ty::Vec(_) | Ty::Str | Ty::Map(..) | Ty::Array(..)) && name == "len" {
            msg = "`len` is a field, not a function: write it without `()`".to_string();
          } else if matches!(
            self.meaning(name, callee.span),
            Meaning::Local | Meaning::Global
          ) {
            msg = format!(
              "{msg}; `{name}` is a variable that holds a function: call it as `{name}(x, ...)`"
            );
          } else if let Some(hint) = method
            .then(|| self.hidden_hint(arg, name))
            .flatten()
            .or_else(|| self.elsewhere_hint(callee.span, name, ty))
            .or_else(|| self.helper_hint(ty, name))
            .or_else(|| float_compare_hint(ty, name))
            .or_else(|| self.order_hint(short, ty, reach))
          {
            msg = format!("{msg}; {hint}");
          }
          msg
        };
        self.err(callee.span, msg);
        return bad();
      };
      let target = match found {
        Found::Func(fid) => {
          g.check_fn_visible(callee.span, name, fid);
          g.note_func(callee.span, fid);
          (Callee::User(fid), &g.sigs[fid])
        }
        Found::Required(req) => (Callee::Required, &req.sig),
        Found::Derived => {
          let (trait_id, req) = derived_req(g, name);
          let mut open = vec![(pi.ty.clone(), trait_id)];
          if let Err(why) = derivable(g, self.bounds, name, &pi.ty, &mut open) {
            let msg = format!("`{}` has no `{name}`: {why}", self.name(&pi.ty));
            self.err(callee.span, msg);
            return bad();
          }
          // Mono writes the function, reached like one a bound requires.
          derived_sig = req.sig_for(&pi.ty);
          (Callee::Required, &derived_sig)
        }
      };
      first = Some(pi);
      target
    };

    // A loop over a function: its last parameter takes the body.
    let body_param = match sig.params.last() {
      Some(ParamSig {
        ty: Ty::Fn(f),
        is_mut: false,
      }) if f.ret == Ty::Bool => Some(f.clone()),
      _ => None,
    };
    let looped = for_body.is_some() && body_param.is_some() && all.len() + 1 == sig.params.len();
    if looped && body_param.as_ref().is_some_and(|f| f.escaping) {
      let msg = format!(
        "`{name}` could keep the loop's body, as its parameter for it is `escaping`; a body is lent only for the call"
      );
      self.err(span, msg);
      return bad();
    }
    if looped && let Some(body) = &for_body {
      all.push((Some(false), body));
    }
    if all.len() != sig.params.len() {
      let mut msg = format!(
        "`{}` takes {} argument(s), but {} were given{}",
        callee.name,
        sig.params.len(),
        all.len(),
        if recv.is_some() {
          " (counting the receiver)"
        } else {
          ""
        }
      );
      if for_body.is_some() && all.len() + 1 == sig.params.len() {
        msg += "; to loop with `for`, its last parameter takes the body, a function such as `fn(T): bool` that returns `false` to stop";
      }
      self.err(span, msg);
      return bad();
    }
    // The variables the call can change: those it borrows mutably, and
    // those a closure passed to it uses. The second list can hold more
    // than the closures capture, which only costs a copy.
    let mut mut_roots: Vec<LocalId> = Vec::new();
    let mut closure_names = Vec::new();
    for ((_, arg), param) in all.iter().zip(&sig.params) {
      if param.is_mut {
        mut_roots.extend(self.root_var(arg));
      } else if let ExprKind::Closure { body, .. } = &arg.kind
        && matches!(&param.ty, Ty::Fn(f) if !f.escaping)
      {
        block_names(body, &mut closure_names);
      }
    }
    for used in closure_names {
      mut_roots.extend(self.lookup(&used));
    }
    let aliased = |this: &Self, op: &Operand| matches!(op, Operand::Local(id) if mut_roots.contains(&this.source(*id)));
    // What closures in this call use of the variables around them, and its
    // `mut` arguments.
    let mut captured: Vec<Path> = Vec::new();
    let mut mut_args: Vec<(Path, Span)> = Vec::new();

    // The types of a function value are those of this function, with
    // nothing left to infer.
    let concrete = matches!(target, Callee::Value(_));
    // `shared(...)` makes a box, which is the one place for a value of a
    // type with a `drop`.
    let new_box =
      name == "shared" && matches!(&target, Callee::User(fid) if g.boxing_fns.contains(fid));
    // Only C takes a lend: a Pithy function with a `ptr` parameter
    // takes a pointer.
    let is_extern = matches!(target, Callee::User(fid) if g.extern_fns.contains(&fid));
    let mut inf = Infer::new(sig.type_params.len(), &sig.ret, hint);
    let mut ir_args = Vec::new();
    // The handles of the `Shared` boxes that `mut` arguments point into.
    let mut locks: Vec<(LocalId, Span)> = Vec::new();
    // The collection of a loop over a function, which its body borrows,
    // and whether mutably.
    let mut held: Option<(Path, bool)> = None;
    for (i, ((marker, arg), param)) in all.iter().zip(&sig.params).enumerate() {
      let later_calls = all[i + 1..].iter().any(|(_, e)| has_call(e));
      let mut lowered = match early
        .iter()
        .position(|e| e.index == i)
        .map(|at| early.remove(at))
      {
        Some(mut e) => {
          out.append(&mut e.code);
          self.temp_place(e.op, e.ty, arg.span, out)
        }
        None if i == 0 => first.take(),
        None => None,
      };
      if looped && i == 0 && i + 1 < all.len() {
        if lowered.is_none() {
          lowered = self.lower_place(arg, later_calls, out);
          if lowered.is_none() {
            inf.tainted = true;
            continue;
          }
        }
        held = (lowered.as_ref())
          .filter(|pi| pi.var.is_some())
          .map(|pi| (pi.path.clone(), param.is_mut));
      }
      if looped && i + 1 == all.len() {
        let (ret, infer_ret) = self.ret();
        self.next_body = Some(LoopBody {
          ret,
          infer_ret,
          never: self.in_never(),
          held: held.clone(),
          state: None,
          slot: None,
          returns: false,
        });
      }
      if !param.is_mut {
        if *marker == Some(true) {
          let msg = format!(
            "argument {} of `{}` is not a `mut` parameter",
            i + 1,
            callee.name
          );
          self.err(arg.span, msg);
        }
        let mut spawns = false;
        let mut parallel = false;
        if matches!(param.ty, Ty::Fn(_)) {
          spawns = matches!(target, Callee::User(fid) if Some(fid) == g.spawn_fn);
          parallel = matches!(target, Callee::User(fid) if g.par_fns.contains(&fid));
          if spawns || parallel {
            // Only what is written here shows what the threads will use.
            let shown = match &arg.kind {
              ExprKind::Closure { .. } => true,
              ExprKind::Name(n) => matches!(self.meaning(n, arg.span), Meaning::Fns(_)),
              _ => false,
            };
            if !shown {
              let instead = match spawns {
                true => "; write `fn() { return f() }` with what `f` needs",
                false => "",
              };
              self.err(
                  arg.span,
                  format!("`{name}` takes a closure written here, or the name of a function, so that what its threads use can be checked{instead}"),
                );
              inf.tainted = true;
              continue;
            }
          }
        }
        let (op, ty) = match lowered {
          Some(pi) => {
            let (op, ty) = self.read(pi, arg.span, out);
            (op, self.passed_fn(ty, &param.ty, arg.span))
          }
          None if matches!(param.ty, Ty::Fn(_)) => {
            let want = if concrete {
              param.ty.clone()
            } else {
              inf.hint(&param.ty)
            };
            self.spawning = spawns;
            self.parallel = parallel;
            let (op, ty) = self.fn_arg(arg, &want, &mut captured, out);
            self.spawning = false;
            self.parallel = false;
            if concrete {
              self.expect(&ty, &param.ty, arg.span);
            } else {
              self.unify(&mut inf, &param.ty, &ty, arg.span);
            }
            // As below: one that this call can also replace is copied
            // first. Only a stored function can be replaced, and the copy
            // is one too, though it is lent.
            let needed = later_calls || aliased(self, &op);
            let stored = match ty {
              Ty::Fn(f) => stored_fn(&f),
              ty => ty,
            };
            let op = self.pin(op, &stored, needed, arg.span, out);
            ir_args.push(ir::Arg::Value(op));
            continue;
          }
          // A literal is C text as it stands.
          None
            if is_extern
              && param.ty == Ty::CStr
              && let ExprKind::Str(text) = &arg.kind =>
          {
            if text.contains('\0') {
              self.err(
                arg.span,
                "C text ends at a zero byte, so a `cstr` cannot contain one",
              );
            }
            let op = self.temp(out, Ty::CStr, Rvalue::CLit(text.clone()), arg.span);
            ir_args.push(ir::Arg::Value(op));
            continue;
          }
          None => {
            let want = match &param.ty {
              // A `try` may give the pointer itself, or a value to lend.
              Ty::Ptr(_) if is_extern && matches!(arg.kind, ExprKind::Try(_)) => Ty::Error,
              // So may a call, and a generic one, such as `c.null()`,
              // takes its type from the pointer.
              Ty::Ptr(_)
                if is_extern
                  && matches!(
                    arg.kind,
                    ExprKind::Call { .. } | ExprKind::MethodCall { .. }
                  ) =>
              {
                param.ty.clone()
              }
              // A `[...]` lent for the call is a fixed array in this
              // function's frame, not a `Vec` on the heap. One lent as
              // bytes takes its elements' own type, as a `Vec` would.
              Ty::Ptr(elem)
                if is_extern
                  && **elem != Ty::Int(IntTy::U8)
                  && let Some(n) = super::expr::literal_len(arg) =>
              {
                Ty::Array(elem.clone(), n)
              }
              Ty::Ptr(elem) if is_extern => (**elem).clone(),
              Ty::CStr => Ty::Str,
              _ if concrete => param.ty.clone(),
              _ => inf.hint(&param.ty),
            };
            let want = match &param.ty {
              Ty::Ptr(elem) if is_extern && let Some(option) = self.option_want(arg, elem) => {
                option
              }
              _ => Some(want),
            };
            self.into_shared = new_box;
            // A `[...]` for a `Vec` parameter is a fixed array in this
            // function's frame, passed as a view.
            let to_vec = !is_extern && !new_box && matches!(param.ty, Ty::Vec(_));
            self.next = Next {
              lending: is_extern,
              fixed: to_vec && super::expr::literal_len(arg).is_some(),
              view: true,
            };
            let mut r = match param.ty {
              Ty::Error => self.expr_as(arg, &Ty::Error, out),
              _ => self.expr(arg, want.as_ref(), out),
            };
            if to_vec && let Ty::Array(elem, n) = r.1.clone() {
              r = self.array_as_vec(r.0, &elem, n, true, arg.span, out);
            }
            self.into_shared = false;
            if new_box && self.g.has_drop(&r.1) && !self.is_literal(arg) {
              let ty = self.name(&r.1);
              let msg = format!(
                "a `{ty}` has a `drop`, so the value put in a new box must be new as well, written out here; a copy of one in another box would have its `drop` run twice"
              );
              self.err(arg.span, msg);
            }
            r
          }
        };
        let lends = is_extern && matches!(param.ty, Ty::Ptr(_) | Ty::CStr);
        if lends {
          self.check_lend(&ty, &param.ty, false, false, arg.span);
        } else if concrete {
          self.expect(&ty, &param.ty, arg.span);
        } else {
          self.unify(&mut inf, &param.ty, &ty, arg.span);
        }
        // An immutable argument is lent to the callee without a copy.
        // A variable that this call also borrows mutably, or a view of
        // one, is copied first, so `push(mut v, v)` passes the value `v`
        // had before.
        let needed = later_calls || aliased(self, &op);
        let mut op = self.pin(op, &ty, needed, arg.span, out);
        if lends {
          op = self.lend_operand(op, &ty, &param.ty, arg.span, out);
        }
        ir_args.push(ir::Arg::Value(op));
        continue;
      }
      if *marker == Some(false) {
        let msg = format!(
          "argument {} of `{}` is a `mut` parameter; mark the argument with `mut`",
          i + 1,
          callee.name
        );
        self.err(arg.span, msg);
      }
      let Some(pi) = lowered.or_else(|| self.lower_place(arg, later_calls, out)) else {
        inf.tainted = true;
        continue;
      };
      if is_extern && matches!(param.ty, Ty::Ptr(_)) && pi.ty == param.ty {
        // A pointer is passed as it is; `mut` says that C writes
        // through it.
        let (op, _) = self.read(pi, arg.span, out);
        ir_args.push(ir::Arg::Value(op));
        continue;
      }
      self.check_writable(&pi, arg.span, "mutably borrow");
      if pi.packed {
        self.err(
                    arg.span,
                    "a field of a `@packed` struct may be misaligned, so it cannot be a `mut` argument; copy it to a variable and assign it back",
                );
      }
      if is_extern && let Ty::Ptr(_) = param.ty {
        self.check_lend(&pi.ty, &param.ty, true, false, arg.span);
      } else if concrete {
        self.expect(&pi.ty, &param.ty, arg.span);
      } else {
        self.unify(&mut inf, &param.ty, &pi.ty, arg.span);
      }
      if pi.var.is_some() {
        if mut_args.iter().any(|(p, _)| overlaps(p, &pi.path)) {
          self.err(
            arg.span,
            "this `mut` argument overlaps another `mut` argument of the same call",
          );
        }
        mut_args.push((pi.path.clone(), arg.span));
      }
      if pi.shared {
        locks.push((pi.place.local, arg.span));
      }
      ir_args.push(ir::Arg::Mut(pi.place));
    }
    self.check_stale(name, method, &all, &sig.params, used_from);
    // A closure borrows what it uses for the length of the call. The body of
    // a loop is checked against a collection it changes as it is lowered.
    let skip = usize::from(matches!(held, Some((_, true))));
    for (path, arg_span) in mut_args.iter().skip(skip) {
      if let Some(used) = captured.iter().find(|used| overlaps(used, path)) {
        let all = match used.steps.len() < path.steps.len() {
          true => "all of ",
          false => "",
        };
        let msg = format!(
          "this `mut` argument is borrowed by the closure passed in the same call, which uses {all}`{}`",
          self.path_name(used)
        );
        self.err(*arg_span, msg);
      }
    }

    // The code after the call needs to know it was the loop's, even if
    // the body could not be checked.
    if looped && self.for_done.is_none() {
      self.for_done = Some(LoopBody {
        ret: Ty::Error,
        infer_ret: false,
        never: false,
        held: None,
        state: None,
        slot: None,
        returns: false,
      });
    }
    let Some(type_args) = self.type_args(inf, &sig.type_params, &callee.name, span) else {
      return bad();
    };
    let ret = if concrete {
      sig.ret.clone()
    } else {
      sig.ret.subst(&type_args)
    };
    // A borrow starts once every argument is evaluated. Two into one
    // box trap here, even if they name different fields.
    for (handle, arg_span) in locks {
      self.f.locals[handle].guard = true;
      self.push(out, arg_span, ir::StmtKind::Lock(handle));
    }
    let never = matches!(target, Callee::User(fid) if g.never_fns.contains(&fid));
    let rv = match target {
      Callee::User(fid) => {
        if g.unsafe_fns.contains(&fid) {
          let what = format!("calling the `unsafe fn` `{name}`");
          self.require_unsafe(span, &what);
        }
        let in_place = g.in_place_fns.get(&fid).copied();
        // These count in elements, so the size of the element must be known.
        if matches!(in_place, Some(InPlace::Offset | InPlace::CopyToVec))
          && let Some(Ty::Extern(eid)) = type_args.first()
        {
          let msg = format!(
            "`{name}` counts in elements, and the size of the C type `{}` is not known",
            g.tt.externs[*eid]
          );
          self.err(span, msg);
        }
        self.check_bounds(sig, &type_args, span);
        if !g.boxing_fns.contains(&fid)
          && let Some(found) = type_args.iter().find_map(|t| g.loose_drop(t))
        {
          let msg = g.loose_drop_msg(&format!("this call would have `{name}` work on"), &found);
          self.err(span, msg);
        }
        let value = |i: usize| match &ir_args[i] {
          ir::Arg::Value(op) => op.clone(),
          ir::Arg::Mut(_) => unreachable!("the builtins done in place borrow"),
        };
        match in_place {
          None => Rvalue::Call(fid, type_args, ir_args),
          Some(InPlace::Null) => Rvalue::PtrNull,
          Some(InPlace::IsNull) => Rvalue::PtrIsNull(value(0)),
          Some(InPlace::Offset) => Rvalue::PtrOffset(value(0), value(1)),
          Some(InPlace::CopyToVec) => Rvalue::PtrToVec(value(0), value(1)),
          Some(InPlace::FromCStr) => Rvalue::FromCStr(value(0)),
          // Both types share one representation, so the buffer is handed
          // over or shared, never copied.
          Some(InPlace::Bytes) => Rvalue::Use(value(0)),
          Some(InPlace::Utf8) => {
            self.push(out, span, ir::StmtKind::CheckUtf8(value(0)));
            Rvalue::Use(value(0))
          }
          Some(InPlace::Unwrap) => {
            let arg_ty = sig.params[0].ty.subst(&type_args);
            self.unwrap(value(0), arg_ty, span, out)
          }
          Some(InPlace::Send) => {
            let ty = sig.params[1].ty.subst(&type_args);
            let sent = self.new_local(None, ty, None);
            self.push(out, span, ir::StmtKind::Let(sent, Rvalue::Use(value(1))));
            Rvalue::ChanSend(value(0), sent)
          }
          Some(InPlace::ToStr) => Rvalue::ToStr(value(0), sig.params[0].ty.clone()),
        }
      }
      Callee::Value(place) => Rvalue::CallValue(place, ir_args),
      Callee::Required => Rvalue::Required {
        name: name.to_string(),
        params: sig.params.iter().map(|p| p.ty.subst(&type_args)).collect(),
        ret: ret.clone(),
        args: ir_args,
      },
    };
    if ret == Ty::Unit {
      self.push(out, span, ir::StmtKind::Eval(rv));
      if never {
        self.leaving.insert(span);
        self.push(out, span, ir::StmtKind::Unreachable);
      }
      (Operand::Bool(false), Ty::Unit)
    } else {
      (self.temp(out, ret.clone(), rv, span), ret)
    }
  }

  /// Reports each argument that changes a place an argument before it has
  /// read, as in `g.marks.get(g.mark(id))`: the call would get the place as
  /// it was before the change, which nothing in the code says. `from` is
  /// where the call's own uses start. A number or a `bool` is a value
  /// noted down, as in `f(p.at, p.next())`, and a copy of a handle reaches
  /// what the handle does, so neither counts.
  fn check_stale(
    &mut self,
    name: &str,
    method: bool,
    all: &[(Option<bool>, &Expr)],
    params: &[ParamSig],
    from: usize,
  ) {
    let within = |inner: Span, outer: Span| {
      inner != outer && outer.start <= inner.start && inner.end <= outer.end
    };
    let mut found = Vec::new();
    for (i, (_, later)) in all.iter().enumerate().skip(1) {
      let uses = &self.f.uses[from..];
      // A `mut` argument itself is the whole of `later`, and changes
      // nothing until the call, which copies what it overlaps first.
      let changes = || {
        uses
          .iter()
          .filter(|u| u.writes && within(u.span, later.span))
      };
      let stale = (all[..i].iter().zip(params).enumerate()).find_map(|(k, ((_, arg), param))| {
        // A part of a variable, `v[a..b]` or `v[r]`, reads the variable.
        let mut arg = *arg;
        let read = loop {
          let read = (uses.iter()).find(|u| !param.is_mut && !u.writes && u.span == arg.span);
          match &arg.kind {
            ExprKind::Part(base, ..) | ExprKind::Index(base, _, None) if read.is_none() => {
              arg = base
            }
            _ => break read,
          }
        }?;
        let parts = matches!(
          read.ty,
          Ty::Str
            | Ty::Vec(_)
            | Ty::Map(..)
            | Ty::Array(..)
            | Ty::Struct(..)
            | Ty::Enum(..)
            | Ty::Fn(_)
        );
        (parts && changes().any(|c| overlaps(&c.path, &read.path))).then(|| (k, read.name.clone()))
      });
      if let Some((k, root)) = stale {
        let read_as = if k == 0 && method {
          "the value it is called on".to_string()
        } else {
          format!("its {} argument", ordinal(k + 1))
        };
        found.push((
          later.span,
          format!(
            "this argument changes `{root}`, which the call has already read for {read_as}, so `{name}` would use the value from before the change; put this argument in a `let` before the call"
          ),
        ));
      }
    }
    for (span, msg) in found {
      self.err(span, msg);
    }
  }

  /// `x.f(a)` where the type of `x` has a function `f` and `x` has a field
  /// `f` that holds a function: which one the call meant cannot be told.
  fn field_call_clash(&mut self, recv: &Ty, callee: &Ident) {
    let mut ty = recv;
    while let Ty::Rc(inner) = ty {
      ty = inner;
    }
    let Ty::Struct(sid, _) = ty else { return };
    let name = &callee.name;
    let msg = format!(
      "`.{name}(...)` could call the function `{name}` or the function in field `{name}` of `{}`; write `{name}(x, ...)` for the first, or `let f = x.{name}` and then `f(...)` for the second",
      self.g.tt.structs[*sid].name
    );
    self.err(callee.span, msg);
  }

  /// Lowers the argument for a function-typed parameter. `want` is the
  /// parameter's type as far as it is known. A parameter that lends takes
  /// a closure, a function-typed parameter passed on, or a stored function.
  pub(super) fn fn_arg(
    &mut self,
    arg: &Expr,
    want: &Ty,
    captured: &mut Vec<Path>,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let Ty::Fn(want_fn) = want else {
      return self.expr(arg, Some(want), out);
    };
    if let ExprKind::Closure { params, ret, body } = &arg.kind {
      return self.closure(
        arg,
        params,
        ret.as_ref(),
        body,
        Some(want_fn),
        want_fn.escaping,
        captured,
        out,
      );
    }
    if want_fn.escaping {
      return self.expr(arg, Some(want), out);
    }
    let stored = stored_fn(want_fn);
    let (op, ty) = self.expr_inner(arg, Some(&stored), out);
    (op, self.passed_fn(ty, want, arg.span))
  }

  /// The type an argument of type `ty` has as it is passed for a parameter
  /// of type `param`. A stored function is lent like any other argument, and
  /// one that is lent already can only be lent on.
  fn passed_fn(&mut self, ty: Ty, param: &Ty, span: Span) -> Ty {
    match (ty, param) {
      (Ty::Fn(f), Ty::Fn(p)) if !p.escaping => Ty::Fn(Rc::new(FnTy {
        escaping: false,
        ..(*f).clone()
      })),
      (ty, _) => self.kept(ty, span),
    }
  }
}

/// The type of a function that can be stored, with the parameters and the
/// return type of `f`.
fn stored_fn(f: &FnTy) -> Ty {
  Ty::Fn(Rc::new(FnTy {
    escaping: true,
    ..f.clone()
  }))
}

/// "second" for 2, as in "its second argument".
fn ordinal(n: usize) -> String {
  const WORDS: [&str; 9] = [
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
  ];
  match WORDS.get(n.wrapping_sub(1)) {
    Some(w) => w.to_string(),
    None => format!("{n}th"),
  }
}

/// For `compare` called on a float, which has none.
fn float_compare_hint(ty: &Ty, name: &str) -> Option<String> {
  (name == "compare" && matches!(ty, Ty::Float(_))).then(|| {
    "a float has none, as `NaN` has no place in an order; `a.total_compare(b)` gives one for sorting"
      .to_string()
  })
}
