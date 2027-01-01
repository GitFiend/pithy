//! The state of the function being checked (`FnCx`): its variables and
//! scopes, temporaries, type matching and inference, and lending to C.

use super::loops::option;
use super::*;

/// The last line of a body, when it is an expression: what someone used to
/// Rust would expect to be its value.
pub(super) fn tail_expr(b: &Block) -> Option<&Expr> {
  match b.stmts.last().map(|s| &s.kind) {
    Some(StmtKind::Expr(e)) => Some(e),
    _ => None,
  }
}

/// What a number literal can be.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Untyped {
  /// An integer or a float, as the context wants: `1`, `'a'`, `-1 << 4`.
  Int,
  /// Only a float, as it holds a float literal: `0.5`, `1 + 0.5`.
  Float,
}

/// A number literal expression, which has no type of its own until its
/// context supplies one: what it can be, or `None` for any other.
pub(super) fn untyped(e: &Expr) -> Option<Untyped> {
  match &e.kind {
    ExprKind::Int(_) | ExprKind::Char(_) => Some(Untyped::Int),
    ExprKind::Float(_) => Some(Untyped::Float),
    ExprKind::Unary(UnOp::Neg, inner) => untyped(inner),
    ExprKind::Binary(op, _, l, r) if op.is_arithmetic() || op.is_bitwise() => {
      match (untyped(l)?, untyped(r)?) {
        (Untyped::Int, Untyped::Int) => Some(Untyped::Int),
        _ => Some(Untyped::Float),
      }
    }
    _ => None,
  }
}

/// Whether evaluating the expression can run user code, and so can change a
/// variable that an earlier operand has already read.
pub(super) fn has_call(e: &Expr) -> bool {
  match &e.kind {
    ExprKind::Call { .. } | ExprKind::MethodCall { .. } => true,
    ExprKind::Int(_)
    | ExprKind::Char(_)
    | ExprKind::Float(_)
    | ExprKind::Bool(_)
    | ExprKind::Str(_)
    | ExprKind::Name(_)
    | ExprKind::Layout(..) => false,
    ExprKind::Field(base, _)
    | ExprKind::Unary(_, base)
    | ExprKind::Try(base)
    | ExprKind::Cast(base, _) => has_call(base),
    ExprKind::ArrayRepeat(value, _) => has_call(value),
    ExprKind::Binary(_, _, a, b) | ExprKind::Range(a, b) => has_call(a) || has_call(b),
    ExprKind::Index(a, b, fallback) => {
      has_call(a) || has_call(b) || fallback.as_deref().is_some_and(has_call)
    }
    ExprKind::Part(a, start, end) => {
      has_call(a) || start.as_deref().is_some_and(has_call) || end.as_deref().is_some_and(has_call)
    }
    ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, v)| has_call(v)),
    ExprKind::ArrayLit(elems) => elems.iter().any(has_call),
    ExprKind::MapLit(entries) => entries.iter().any(|(k, v)| has_call(k) || has_call(v)),
    // Writing a closure runs nothing; the call it is passed to does.
    ExprKind::Closure { .. } => false,
    // A branch can hold any statement.
    ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Unsafe(_) => true,
  }
}

/// Every name the statements of a block use that could be a variable.
pub(super) fn block_names(b: &Block, out: &mut Vec<String>) {
  for s in &b.stmts {
    match &s.kind {
      StmtKind::Let { init, .. } => expr_names(init, out),
      StmtKind::LetElse {
        init, else_block, ..
      } => {
        expr_names(init, out);
        block_names(else_block, out);
      }
      StmtKind::Assign { target, value, .. } => {
        expr_names(target, out);
        expr_names(value, out);
      }
      StmtKind::Expr(e) => expr_names(e, out),
      StmtKind::If {
        cond, then, els, ..
      } => {
        expr_names(cond, out);
        block_names(then, out);
        if let Some(els) = els {
          block_names(els, out);
        }
      }
      StmtKind::While { cond, body } => {
        expr_names(cond, out);
        block_names(body, out);
      }
      StmtKind::For {
        start, end, body, ..
      } => {
        expr_names(start, out);
        expr_names(end, out);
        block_names(body, out);
      }
      StmtKind::ForEach { iter, body, .. } | StmtKind::ForMap { iter, body, .. } => {
        expr_names(iter, out);
        block_names(body, out);
      }
      StmtKind::Match {
        scrutinee, arms, ..
      } => {
        expr_names(scrutinee, out);
        arms_names(arms, out);
      }
      StmtKind::Return(value) => {
        if let Some(value) = value {
          expr_names(value, out);
        }
      }
      StmtKind::Break | StmtKind::Continue => {}
      StmtKind::Unsafe(body) | StmtKind::Block(body) => block_names(body, out),
    }
  }
}

pub(super) fn expr_names(e: &Expr, out: &mut Vec<String>) {
  match &e.kind {
    ExprKind::Int(_)
    | ExprKind::Char(_)
    | ExprKind::Float(_)
    | ExprKind::Bool(_)
    | ExprKind::Str(_)
    | ExprKind::Layout(..) => {}
    ExprKind::Name(n) => out.push(n.clone()),
    ExprKind::Field(base, _)
    | ExprKind::Unary(_, base)
    | ExprKind::Try(base)
    | ExprKind::Cast(base, _) => expr_names(base, out),
    ExprKind::ArrayRepeat(value, _) => expr_names(value, out),
    ExprKind::Binary(_, _, a, b) | ExprKind::Range(a, b) => {
      expr_names(a, out);
      expr_names(b, out);
    }
    ExprKind::Part(a, start, end) => {
      expr_names(a, out);
      for e in [start, end].into_iter().flatten() {
        expr_names(e, out);
      }
    }
    ExprKind::Index(a, b, fallback) => {
      expr_names(a, out);
      expr_names(b, out);
      if let Some(fallback) = fallback {
        expr_names(fallback, out);
      }
    }
    ExprKind::Call { callee, args } => {
      out.push(callee.name.clone());
      args.iter().for_each(|a| expr_names(&a.expr, out));
    }
    ExprKind::MethodCall { recv, name, args } => {
      out.push(name.name.clone());
      expr_names(recv, out);
      args.iter().for_each(|a| expr_names(&a.expr, out));
    }
    ExprKind::StructLit { fields, .. } => fields.iter().for_each(|(_, v)| expr_names(v, out)),
    ExprKind::ArrayLit(elems) => elems.iter().for_each(|v| expr_names(v, out)),
    ExprKind::MapLit(entries) => entries.iter().for_each(|(k, v)| {
      expr_names(k, out);
      expr_names(v, out);
    }),
    ExprKind::Closure { body, .. } | ExprKind::Unsafe(body) => block_names(body, out),
    ExprKind::If {
      cond, then, els, ..
    } => {
      expr_names(cond, out);
      block_names(then, out);
      block_names(els, out);
    }
    ExprKind::Match {
      scrutinee, arms, ..
    } => {
      expr_names(scrutinee, out);
      arms_names(arms, out);
    }
  }
}

fn arms_names(arms: &[Arm], out: &mut Vec<String>) {
  for arm in arms {
    if let Some(guard) = &arm.guard {
      expr_names(guard, out);
    }
    block_names(&arm.body, out);
  }
}

// ---- type parameter inference ----

/// The signature type with the known parameters filled in. An unknown
/// parameter stays as it is, or becomes `Ty::Error` when `blank_unknown`.
pub(super) fn fill(pattern: &Ty, bindings: &[Option<Ty>], blank_unknown: bool) -> Ty {
  let sub = |t: &Ty| fill(t, bindings, blank_unknown);
  match pattern {
    Ty::Param(i, _) => match &bindings[*i] {
      Some(bound) => bound.clone(),
      None if blank_unknown => Ty::Error,
      None => pattern.clone(),
    },
    Ty::Struct(id, args) => Ty::Struct(*id, args.iter().map(sub).collect()),
    Ty::Enum(id, args) => Ty::Enum(*id, args.iter().map(sub).collect()),
    Ty::Array(elem, len) => Ty::Array(Rc::new(sub(elem)), *len),
    Ty::Vec(elem) => Ty::Vec(Rc::new(sub(elem))),
    Ty::Rc(inner) => Ty::Rc(Rc::new(sub(inner))),
    Ty::Shared(inner) => Ty::Shared(Rc::new(sub(inner))),
    Ty::Weak(inner) => Ty::Weak(Rc::new(sub(inner))),
    Ty::Ptr(inner) => Ty::Ptr(Rc::new(sub(inner))),
    Ty::Map(key, value) => Ty::Map(Rc::new(sub(key)), Rc::new(sub(value))),
    Ty::Fn(f) => f.map(sub),
    _ => pattern.clone(),
  }
}

/// What `option_want` finds in a value.
#[derive(Default)]
struct OptionArms {
  /// A variant of `Option` is written in it.
  any: bool,
  /// What a `Some` written in it should hold.
  held: Option<Ty>,
  /// A part of it has a type of its own.
  other: bool,
}

/// The type arguments being worked out for one call, literal or constructor.
pub(super) struct Infer {
  pub(super) bindings: Vec<Option<Ty>>,
  /// An error was already reported, so a missing binding needs no second one.
  pub(super) tainted: bool,
}

impl Infer {
  /// Starts with whatever the required result type (`hint`) determines.
  pub(super) fn new(type_params: usize, result: &Ty, hint: Option<&Ty>) -> Infer {
    let mut bindings = vec![None; type_params];
    if type_params > 0
      && let Some(hint) = hint
    {
      let mut trial = bindings.clone();
      if bind(result, hint, &mut trial) {
        bindings = trial;
      }
    }
    Infer {
      bindings,
      tainted: false,
    }
  }

  /// The type an argument must have, as far as it is known at this point.
  /// Parts that depend on a still unknown type parameter are `Ty::Error`,
  /// so `Vec[T]` still tells a `[...]` literal to build a `Vec`.
  pub(super) fn hint(&self, pattern: &Ty) -> Ty {
    fill(pattern, &self.bindings, true)
  }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum VarKind {
  /// Declared with `let`: read-only.
  Let,
  /// Declared with `let` as the value of a `Shared`, whose type has a
  /// `drop`: a copy that keeps the box, and so the value, alive.
  LetInBox,
  /// Declared with `var`.
  Var,
  Param,
  MutParam,
  MatchBinding,
  /// Bound by a `let ... else` pattern: a copy, like a `match` binding.
  LetElseBinding,
  /// Bound by an `if let` pattern: a copy, like a `match` binding.
  IfLetBinding,
  LoopVar,
  /// The variable of a `for mut` loop: the element itself, not a copy.
  ForMut,
  /// Bound by a `match mut` pattern: the payload value itself.
  MatchMut,
  /// In a closure that can be stored: its own copy of a variable.
  Captured,
  /// In a closure given to `thread.spawn`: the thread's own copy.
  Sent,
  /// In a closure given to a parallel loop: read by several threads.
  Lent,
  /// A `const`, which has a value and no place.
  Const,
}

impl VarKind {
  pub(super) fn writable(self) -> bool {
    matches!(
      self,
      VarKind::Var | VarKind::MutParam | VarKind::ForMut | VarKind::MatchMut
    )
  }

  /// Whether the variable is a pointer to a value that lives elsewhere.
  pub(super) fn by_ref(self) -> bool {
    matches!(
      self,
      VarKind::MutParam | VarKind::ForMut | VarKind::MatchMut
    )
  }

  pub(super) fn why_read_only(self, name: &str) -> String {
    match self {
      VarKind::LetInBox => format!(
        "`{name}` is a copy of the value in a `Shared`; to change the value, change it through the handle, as in `s.value`"
      ),
      VarKind::Let => {
        format!("`{name}` is declared with `let`; declare it with `var` to change it")
      }
      VarKind::Param => {
        format!("`{name}` is an immutable parameter; declare it `mut {name}` to change it")
      }
      VarKind::MatchBinding => pattern_copy(name, "a `match`", "match mut"),
      VarKind::LetElseBinding => pattern_copy(name, "a `let ... else`", "if mut"),
      VarKind::IfLetBinding => pattern_copy(name, "an `if let`", "if mut"),
      VarKind::Captured => format!(
        "`{name}` is the closure's own copy, made when the closure was; a change would not reach the variable outside. Keep the value in a `Shared` to change it from both"
      ),
      VarKind::Sent => format!(
        "`{name}` is the thread's own, and a change would not reach the variable outside; copy it into a `var` to change it here, and `return` what the other thread needs"
      ),
      VarKind::Lent => format!(
        "several threads run a parallel loop's body at once, so it cannot change `{name}`; get a result for each element with `par_map`, and put them together after the loop"
      ),
      VarKind::LoopVar => format!("`{name}` is a loop variable"),
      VarKind::Const => format!("`{name}` is a constant"),
      VarKind::Var | VarKind::MutParam | VarKind::ForMut | VarKind::MatchMut => {
        unreachable!()
      }
    }
  }
}

/// Why a name bound by a pattern of `form` cannot be changed, and that
/// `in_place` is the form whose names are the values themselves.
fn pattern_copy(name: &str, form: &str, in_place: &str) -> String {
  format!(
    "`{name}` is a copy bound by {form} pattern; use `{in_place}` to change the value itself, or copy `{name}` into a `var` to change the copy"
  )
}

/// The body of a loop over a function, `for x in c.f(a) { ... }`, which is
/// checked as a closure of type `fn(T): bool` that `f` calls for each
/// element. `continue` and its end return `true`, and `break` returns
/// `false`. A `return` keeps its value and returns `false`, and the code
/// after the call returns it from the function the loop is in.
#[derive(Clone)]
pub(super) struct LoopBody {
  /// What the function the loop is written in returns, which a `return`
  /// in the body gives, as far as it is known; with `infer_ret`, the first
  /// `return` decides it. Through loops inside loops, it is the outermost.
  pub(super) ret: Ty,
  pub(super) infer_ret: bool,
  /// That function returns `never`, so the body cannot `return`.
  pub(super) never: bool,
  /// The receiver, which the body cannot change while the function goes
  /// through it, or with `true`, cannot use, as it lends its elements.
  pub(super) held: Option<(Path, bool)>,
  /// Where the loop ended, `STOPPED` or `RETURNED`, or `RUNNING`: a local
  /// of the function around the closure, and the one that stands for it
  /// in the closure. Made by the first `break` or `return`.
  pub(super) state: Option<(LocalId, LocalId)>,
  /// The value of a `return`, as an `Option`, likewise.
  pub(super) slot: Option<(LocalId, LocalId)>,
  /// The body has a `return`.
  pub(super) returns: bool,
}

/// The values of `LoopBody::state`, a `u8`.
pub(super) const RUNNING: i128 = 0;
pub(super) const STOPPED: i128 = 1;
pub(super) const RETURNED: i128 = 2;

/// What is known about one function while it is checked: a declared
/// function, or a closure, whose body is checked as a function of its own.
pub(super) struct FnState {
  pub(super) locals: Vec<ir::Local>,
  /// Kind of each local that is a source variable, parallel to `locals`.
  pub(super) vars: Vec<Option<VarKind>>,
  /// Where each variable is declared, parallel to `locals`, for tools.
  pub(super) local_spans: Vec<Span>,
  pub(super) scopes: Vec<HashMap<String, LocalId>>,
  /// Places borrowed immutably by an enclosing `match` or `for`, with the
  /// keyword to name in a diagnostic. Writes to them are rejected.
  pub(super) frozen: Vec<(Path, &'static str)>,
  /// Places borrowed mutably by an enclosing `for mut` loop or `match mut`
  /// arm, with what to call it in a diagnostic. Any use is rejected.
  pub(super) locked: Vec<(Path, &'static str)>,
  /// Each use so far of a place in a variable, for `check_stale`.
  pub(super) uses: Vec<PlaceUse>,
  /// For each loop around the code being checked, whether a `break` has
  /// been seen in it. A closure starts with none: `break` cannot leave it.
  pub(super) breaks: Vec<bool>,
  pub(super) ret: Ty,
  /// The key type of every `Map` the function looks a key up in.
  pub(super) map_keys: Vec<Ty>,
  /// In a closure: each captured variable, as its local in the function
  /// around the closure and the `by_ref` local that stands for it here.
  pub(super) captures: Vec<(LocalId, LocalId)>,
  /// In a closure with no stated return type: the first `return` decides it.
  pub(super) infer_ret: bool,
  /// In a closure that can be stored: it holds copies of its captures.
  pub(super) boxed: bool,
  /// In a closure given to `thread.spawn`: it owns its captures.
  pub(super) spawned: bool,
  /// In a closure given to a parallel loop.
  pub(super) parallel: bool,
  /// Each view, `v[a..b]` read only until its statement is done, and the
  /// place it views.
  pub(super) view_roots: HashMap<LocalId, Path>,
  /// Whether the function returns `never`. A closure inside it may return.
  pub(super) never: bool,
  /// In the closure that is a loop's body: what the loop needs.
  pub(super) loop_body: Option<LoopBody>,
  /// The variables whose number type came from the literal they were
  /// declared with, as `var status = 1` is an `i64`, by name, with the
  /// word that declared them. For hints.
  pub(super) from_literal: HashMap<String, &'static str>,
  /// The results of `get` on a `Map` that a pattern is matched with, and
  /// the copies the pattern binds. Trying to change one gets a hint.
  pub(super) from_get: HashSet<LocalId>,
}

impl FnState {
  pub(super) fn new(ret: Ty) -> FnState {
    FnState {
      locals: Vec::new(),
      vars: Vec::new(),
      local_spans: Vec::new(),
      scopes: vec![HashMap::new()],
      frozen: Vec::new(),
      locked: Vec::new(),
      uses: Vec::new(),
      breaks: Vec::new(),
      ret,
      map_keys: Vec::new(),
      captures: Vec::new(),
      infer_ret: false,
      boxed: false,
      spawned: false,
      parallel: false,
      view_roots: HashMap::new(),
      never: false,
      loop_body: None,
      from_literal: HashMap::new(),
      from_get: HashSet::new(),
    }
  }
}

/// What the context allows of the expression about to be lowered, set
/// just before it and taken by `expr_inner` as it starts. A site that
/// lowers a place without `expr` clears it after.
#[derive(Clone, Copy, Default)]
pub(super) struct Next {
  /// It is an argument of an `extern fn` call, or a part of one written as
  /// a literal, so a `ptr` field of a struct literal in it can be given a
  /// value to lend for the call. It reaches no further than literals do.
  pub(super) lending: bool,
  /// It is a `[...]` that is only looped over or passed for a `Vec`
  /// parameter, which is then a fixed array, whatever its context.
  pub(super) fixed: bool,
  /// It is read only until the statement it is part of is done, as an
  /// argument to a non-`mut` parameter is, so a `v[a..b]` can be a view
  /// that borrows the elements rather than a copy.
  pub(super) view: bool,
}

/// Checks the body of a function and lowers it. Its own state is in `f`;
/// what it keeps beside that is shared by the closures written in it,
/// which are checked with the same `FnCx`.
pub(super) struct FnCx<'a> {
  pub(super) g: &'a Globals<'a>,
  pub(super) diags: &'a mut Vec<Diag>,
  /// The name of the declared function, which its closures are named after.
  pub(super) fn_name: &'a str,
  /// The id of the first function in `closures`.
  pub(super) closure_base: usize,
  /// The function each closure body became, for the whole program.
  pub(super) closures: &'a mut Vec<ir::Func>,
  pub(super) type_params: &'a [String],
  /// The traits that bound each type parameter.
  pub(super) bounds: &'a [Vec<usize>],
  /// In one of the functions a `T: Int` declaration becomes, `T` and the
  /// integer type it is in this one.
  pub(super) fixed: Option<(&'a str, Ty)>,
  /// The function being checked: the declared one, or a closure in it.
  pub(super) f: FnState,
  /// While a closure body is checked: the functions around it, outermost
  /// first.
  pub(super) enclosing: Vec<FnState>,
  /// Set while the argument of `shared(...)` is checked: a struct literal
  /// or variant there may be of a type with a `drop`. The literal takes it
  /// at once, so a closure inside never sees it.
  pub(super) into_shared: bool,
  /// What the context allows of the next expression. Every expression
  /// takes it as it starts, so it reaches that one alone.
  pub(super) next: Next,
  /// The place being lowered is the target of `=`, which can set a field
  /// of a `@union` struct without `unsafe`.
  pub(super) assigning: bool,
  /// How many `unsafe` blocks enclose the code being checked, counting
  /// the body of an `unsafe fn` as one. A closure written inside `unsafe`
  /// is inside it too.
  pub(super) unsafe_depth: u32,
  /// The last line of each function or closure body that must give a
  /// value, when it is an expression. A missing `return` is reported
  /// there, instead of the expression as unused.
  pub(super) value_tails: Vec<Span>,
  /// The statements, and expressions that are statements, that leave
  /// although they are not `return`, `break` or `continue`: calls of
  /// `never` functions, `assert(false)`, and loops with no way out.
  pub(super) leaving: HashSet<Span>,
  /// Set while a value is checked whose type is written with an error, as
  /// in `let x: Vec[Typo] = ...`. That is already reported, and so says why
  /// a type in the value cannot be inferred.
  pub(super) want_failed: bool,
  /// Set while a constant or a global's first value is checked, which
  /// runs none of the program's functions.
  pub(super) constant: Option<ConstUse>,
  /// Set while the call of a loop over a function is checked: where the
  /// call is, and the body as a closure, which the call takes as its last
  /// argument if its function has a parameter for it.
  pub(super) for_call: Option<(Span, Expr)>,
  /// Set by that call for the closure it is checking as a loop body.
  pub(super) next_body: Option<LoopBody>,
  /// Set by a call of `thread.spawn` for the closure that is its argument.
  pub(super) spawning: bool,
  /// The same, by a call of a parallel loop.
  pub(super) parallel: bool,
  /// Set once the body has been checked: what the code after the call
  /// needs.
  pub(super) for_done: Option<LoopBody>,
}

pub(super) fn bad() -> (Operand, Ty) {
  (Operand::Bool(false), Ty::Error)
}

impl<'a> FnCx<'a> {
  #[allow(clippy::too_many_arguments)]
  pub(super) fn new(
    g: &'a Globals<'a>,
    diags: &'a mut Vec<Diag>,
    fn_name: &'a str,
    closure_base: usize,
    closures: &'a mut Vec<ir::Func>,
    type_params: &'a [String],
    bounds: &'a [Vec<usize>],
    ret: Ty,
  ) -> FnCx<'a> {
    FnCx {
      g,
      diags,
      fn_name,
      closure_base,
      closures,
      type_params,
      bounds,
      fixed: None,
      f: FnState::new(ret),
      enclosing: Vec::new(),
      into_shared: false,
      want_failed: false,
      next: Next::default(),
      assigning: false,
      unsafe_depth: 0,
      value_tails: Vec::new(),
      leaving: HashSet::new(),
      constant: None,
      for_call: None,
      next_body: None,
      spawning: false,
      parallel: false,
      for_done: None,
    }
  }

  /// Whether control never reaches the end of the block. With `loop_exits`,
  /// `break` and `continue` count as leaving it. The block has been checked.
  /// Any line that leaves counts, not just the last, so lines after it need
  /// no `return` of their own.
  pub(super) fn exits(&self, b: &Block, loop_exits: bool) -> bool {
    b.stmts.iter().any(|s| self.stmt_exits(s, loop_exits))
  }

  /// Whether control never reaches the statement after this checked one.
  pub(super) fn stmt_exits(&self, s: &Stmt, loop_exits: bool) -> bool {
    match &s.kind {
      StmtKind::Return(_) => true,
      StmtKind::Break | StmtKind::Continue => loop_exits,
      StmtKind::If {
        then,
        els: Some(els),
        ..
      } => self.exits(then, loop_exits) && self.exits(els, loop_exits),
      StmtKind::Match { arms, .. } => {
        !arms.is_empty() && arms.iter().all(|a| self.exits(&a.body, loop_exits))
      }
      StmtKind::Unsafe(body) | StmtKind::Block(body) => self.exits(body, loop_exits),
      StmtKind::Expr(e) => self.leaving.contains(&e.span),
      StmtKind::While { .. } => self.leaving.contains(&s.span),
      _ => false,
    }
  }

  /// The value of a constant, used at `span`, or `None` if it has an error.
  pub(super) fn const_value_of(&mut self, name: &str, span: Span) -> Option<ConstValue> {
    let id = self
      .g
      .find(&self.g.const_ids, span, name)
      .expect("a constant");
    const_value(self.g, id, span, self.diags)
  }

  /// The value and type of a constant, used at `span`. One that is not a
  /// number or a `bool` is built here from literals, as if its value were
  /// written out, unless it holds a `Vec`: that one the program builds once
  /// and shares, so that a use allocates nothing.
  pub(super) fn const_operand(
    &mut self,
    name: &str,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> (Operand, Ty) {
    let Some(value) = self.const_value_of(name, span) else {
      return bad();
    };
    let ty = value.ty();
    if !value.holds_vec() || self.constant == Some(ConstUse::Compiled) {
      return (self.const_build(&value, span, out), ty);
    }
    let g = self.g;
    let id = g.find(&g.const_ids, span, name).expect("a constant");
    let index = *g.static_ids.borrow_mut().entry(id).or_insert_with(|| {
      let mut statics = g.statics.borrow_mut();
      statics.push(ir::Static {
        name: g.display(g.pkg_at(g.const_decls[id].name.span), name),
        ty: ty.clone(),
        value: value.to_static(),
      });
      statics.len() - 1
    });
    (self.temp(out, ty.clone(), Rvalue::Static(index), span), ty)
  }

  pub(super) fn const_build(
    &mut self,
    value: &ConstValue,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> Operand {
    let all = |cx: &mut Self, values: &[ConstValue], out: &mut Vec<ir::Stmt>| {
      values
        .iter()
        .map(|v| cx.const_build(v, span, out))
        .collect::<Vec<_>>()
    };
    let rv = match value {
      ConstValue::Op(op) => return op.clone(),
      ConstValue::Str(text) => Rvalue::Str(text.clone()),
      ConstValue::Struct(_, values) => Rvalue::Struct(all(self, values, out)),
      ConstValue::Variant(_, idx, values) => Rvalue::Variant(*idx, all(self, values, out)),
      ConstValue::Array(_, values) => Rvalue::Array(all(self, values, out)),
      ConstValue::Vec(_, values) => Rvalue::VecNew(all(self, values, out)),
      ConstValue::Null(_) => Rvalue::PtrNull,
      ConstValue::Repeat(_, value, n) => Rvalue::Repeat(self.const_build(value, span, out), *n),
    };
    self.temp(out, value.ty(), rv, span)
  }

  #[track_caller]
  pub(super) fn err(&mut self, span: Span, msg: impl Into<String>) {
    self.diags.push(Diag::new(span, msg));
  }

  pub(super) fn name(&self, ty: &Ty) -> String {
    self.g.tt.name(ty)
  }

  /// When `v` is the text of a number or a `bool`, just made by the last
  /// statement for one use, takes that statement back and gives the value
  /// and its type, so that the text can be appended with no `String` made.
  pub(super) fn take_text(&self, out: &mut Vec<ir::Stmt>, v: &Operand) -> Option<(Operand, Ty)> {
    let Some(ir::Stmt {
      kind: ir::StmtKind::Let(t, Rvalue::ToStr(value, ty)),
      ..
    }) = out.last()
    else {
      return None;
    };
    if !matches!(v, Operand::Local(l) if l == t) || self.f.locals[*t].name.is_some() {
      return None;
    }
    let taken = (value.clone(), ty.clone());
    out.pop();
    Some(taken)
  }

  /// Appends `v`, a `String`, to the one at the place.
  pub(super) fn append(&self, out: &mut Vec<ir::Stmt>, span: Span, place: Place, v: Operand) {
    let kind = match self.take_text(out, &v) {
      Some((value, ty)) => ir::StmtKind::AppendText(place, value, ty),
      None => ir::StmtKind::Append(place, v),
    };
    self.push(out, span, kind);
  }

  pub(super) fn push(&self, out: &mut Vec<ir::Stmt>, span: Span, kind: ir::StmtKind) {
    out.push(ir::Stmt {
      kind,
      line: self.g.sm.loc(span.start),
    });
  }

  pub(super) fn new_local(&mut self, name: Option<&str>, ty: Ty, var: Option<VarKind>) -> LocalId {
    self.f.locals.push(ir::Local {
      name: name.map(str::to_string),
      ty,
      by_ref: var.is_some_and(VarKind::by_ref),
      guard: false,
      global: false,
      by_addr: false,
      place_arg: false,
      header: false,
    });
    self.f.vars.push(var);
    self.f.local_spans.push(Span { start: 0, end: 0 });
    self.f.locals.len() - 1
  }

  pub(super) fn declare(&mut self, name: &Ident, ty: Ty, kind: VarKind) -> LocalId {
    self.f.from_literal.remove(&name.name);
    if self.f.scopes.last().unwrap().contains_key(&name.name) {
      self.err(
        name.span,
        format!("`{}` is already declared in this scope", name.name),
      );
    }
    if matches!(
      kind,
      VarKind::Let
        | VarKind::Var
        | VarKind::MatchBinding
        | VarKind::LetElseBinding
        | VarKind::IfLetBinding
        | VarKind::LoopVar
    ) && let Some(found) = self.g.loose_drop(&ty)
    {
      let msg = self
        .g
        .loose_drop_msg(&format!("`{}` would hold", name.name), &found);
      self.err(name.span, msg);
    }
    self.g.note_def(name, NameKind::Local, Some(&ty));
    let id = self.new_local(Some(&name.name), ty, Some(kind));
    self.f.local_spans[id] = name.span;
    self
      .f
      .scopes
      .last_mut()
      .unwrap()
      .insert(name.name.clone(), id);
    id
  }

  /// What a name written alone here means: a variable first, and then
  /// what `Globals::meaning` finds, with this function's type parameters
  /// as types. Nothing is captured, noted or reported.
  pub(super) fn meaning(&self, name: &str, span: Span) -> Meaning {
    if self.visible(name) {
      return Meaning::Local;
    }
    match self.g.meaning(span, name) {
      m @ (Meaning::Global | Meaning::Const | Meaning::Type) => m,
      _ if self.type_params.iter().any(|t| t == name) => Meaning::Type,
      _ if self.fixed.as_ref().is_some_and(|(t, _)| *t == name) => Meaning::Type,
      m => m,
    }
  }

  /// Whether the name is a variable here or in a function around a closure.
  pub(super) fn visible(&self, name: &str) -> bool {
    let has = |scopes: &[HashMap<String, LocalId>]| scopes.iter().any(|s| s.contains_key(name));
    has(&self.f.scopes) || self.enclosing.iter().any(|f| has(&f.scopes))
  }

  /// The local for a variable name. In a closure, a variable of a function
  /// around it is captured: it gets a local here that points at it.
  pub(super) fn lookup(&mut self, name: &str) -> Option<LocalId> {
    let find =
      |scopes: &[HashMap<String, LocalId>]| scopes.iter().rev().find_map(|s| s.get(name).copied());
    if let Some(id) = find(&self.f.scopes) {
      return Some(id);
    }
    let (owner, mut id) = self
      .enclosing
      .iter()
      .enumerate()
      .rev()
      .find_map(|(i, f)| find(&f.scopes).map(|id| (i, id)))?;
    // Each function between the variable's own and this one captures it
    // from the function around it.
    for level in owner + 1..=self.enclosing.len() {
      let current = level == self.enclosing.len();
      if !current {
        self.swap_state(level);
      }
      id = self.capture(level - 1, id, name);
      if !current {
        self.swap_state(level);
      }
    }
    Some(id)
  }

  /// Notes that the name at `span` is the variable `id`.
  pub(super) fn note_local(&self, span: Span, id: LocalId) {
    let ty = &self.f.locals[id].ty;
    self
      .g
      .note(span, self.f.local_spans[id], NameKind::Local, Some(ty));
  }

  /// Stores an rvalue in a fresh temporary.
  pub(super) fn temp(
    &mut self,
    out: &mut Vec<ir::Stmt>,
    ty: Ty,
    rv: Rvalue,
    span: Span,
  ) -> Operand {
    let id = self.new_local(None, ty, None);
    self.push(out, span, ir::StmtKind::Let(id, rv));
    Operand::Local(id)
  }

  /// Reports an error unless the code is inside `unsafe`.
  pub(super) fn require_unsafe(&mut self, span: Span, what: &str) {
    if self.unsafe_depth == 0 {
      let msg = format!(
        "{what} needs `unsafe`, because the compiler cannot check it; write it inside `unsafe {{ ... }}`"
      );
      self.err(span, msg);
    }
  }

  /// Reports an error unless a value of type `ty` can be lent to an
  /// `extern fn` parameter of type `param`, a `ptr[T]` or a `cstr`.
  pub(super) fn check_lend(&mut self, ty: &Ty, param: &Ty, is_mut: bool, field: bool, span: Span) {
    if *ty == Ty::Error {
      return;
    }
    let tt = &self.g.tt;
    let a = |t: &str| format!("{} `{t}`", super::pattern::article(t));
    let what = if field { "field" } else { "parameter" };
    let msg = match param {
      // A pointer is passed as it is.
      Ty::Ptr(_) if ty == param => return,
      Ty::CStr if *ty == Ty::Str => return,
      Ty::CStr => format!(
        "a `cstr` parameter takes a `String`, not {}",
        a(&self.name(ty))
      ),
      Ty::Ptr(_) if *ty == Ty::Str && is_mut => {
        "a `String` cannot be lent with `mut`, because C could write bytes that are not UTF-8"
          .to_string()
      }
      Ty::Ptr(_) if is_mut && self.option_held(ty).is_some() => {
        "an `Option` cannot be lent with `mut`, because C would write through a null pointer when it is `None`"
          .to_string()
      }
      Ty::Ptr(_) if self.option_held(ty) == Some(param) => format!(
        "an `Option[{0}]` holds a pointer already, so it is not lent; `unwrap_or(c.null())` gives the `{0}`, null for a `None`",
        self.name(param)
      ),
      Ty::Ptr(elem) => {
        // An `Option` lends what it holds, and a `None` is null.
        let whole = ty;
        let ty = self.option_held(ty).unwrap_or(ty);
        let fits = match ty {
          Ty::Vec(e) | Ty::Array(e, _) => e == elem,
          Ty::Str => **elem == Ty::Int(IntTy::U8),
          _ => ty == &**elem,
        };
        // `ptr[u8]` is also C's `void *`, which points at any data.
        let bytes = **elem == Ty::Int(IntTy::U8)
          && match ty {
            Ty::Vec(e) => is_plain(tt, e),
            _ => is_plain(tt, ty),
          };
        if fits || bytes {
          return;
        }
        let elem = self.name(elem);
        let also = if elem == "u8" {
          " or any other plain data"
        } else {
          ""
        };
        let or_option = if std::ptr::eq(ty, whole) {
          ""
        } else {
          ", or an `Option` of one"
        };
        format!(
          "a `ptr[{elem}]` {what} takes {}, a `Vec[{elem}]` or a `[{elem}; n]`{also}{or_option}, not {}",
          a(&elem),
          a(&self.name(whole))
        )
      }
      _ => unreachable!("only a `ptr` or a `cstr` is lent"),
    };
    self.err(span, msg);
  }

  /// What an `Option` of this type holds, or `None` for any other type.
  fn option_held<'t>(&self, ty: &'t Ty) -> Option<&'t Ty> {
    match ty {
      Ty::Enum(eid, args) if *eid == option(self.g).0 => args.first(),
      _ => None,
    }
  }

  /// For a value lent to a `ptr[elem]` that is written there as an
  /// `Option.Some(...)` or an `Option.None`, or is an `if` or a `match`
  /// with one in an arm: the type to check it with, if it needs one. The
  /// outer `None` is for any other value.
  pub(super) fn option_want(&self, value: &Expr, elem: &Ty) -> Option<Option<Ty>> {
    let mut found = OptionArms::default();
    self.option_arms(value, elem, false, &mut found);
    let held = match (found.held, found.other) {
      (Some(ty), _) => Some(ty),
      // Another arm says what it is.
      (None, true) => None,
      (None, false) => Some(elem.clone()),
    };
    found
      .any
      .then(|| held.map(|ty| Ty::Enum(option(self.g).0, vec![ty])))
  }

  fn option_arms(&self, value: &Expr, elem: &Ty, in_arm: bool, found: &mut OptionArms) {
    let is_option = |e: &Expr| self.enum_named(e) == Some(option(self.g).0);
    let mut arm = |b: &Block| {
      if let Some(last) = tail_expr(b) {
        self.option_arms(last, elem, true, found);
      }
    };
    match &value.kind {
      ExprKind::If { then, els, .. } => {
        arm(then);
        arm(els);
      }
      ExprKind::Match { arms, .. } => arms.iter().for_each(|a| arm(&a.body)),
      ExprKind::Field(base, _) if is_option(base) => found.any = true,
      ExprKind::MethodCall { recv, args, .. } if is_option(recv) => {
        found.any = true;
        let bytes = *elem == Ty::Int(IntTy::U8);
        // A payload with a type of its own keeps it. Bytes are C's
        // `void *`, so only a number is one of them.
        let held = args.first().and_then(|a| match &a.expr.kind {
          _ if untyped(&a.expr).is_some() => Some(elem.clone()),
          _ if bytes => None,
          ExprKind::StructLit { .. } => Some(elem.clone()),
          ExprKind::ArrayLit(_) | ExprKind::ArrayRepeat(..) => Some(
            match super::expr::literal_len(&a.expr).filter(|_| !in_arm) {
              Some(n) => Ty::Array(Rc::new(elem.clone()), n),
              // Arms can have different lengths.
              None => Ty::Vec(Rc::new(elem.clone())),
            },
          ),
          _ => None,
        });
        found.other |= held.is_none();
        found.held = found.held.take().or(held);
      }
      _ => found.other = true,
    }
  }

  /// The local an immutable lend points at: a `String` with a zero byte
  /// after its text for a `cstr`, and otherwise the value itself, which
  /// must be in a local to have an address.
  pub(super) fn lend_operand(
    &mut self,
    op: Operand,
    ty: &Ty,
    param: &Ty,
    span: Span,
    out: &mut Vec<ir::Stmt>,
  ) -> Operand {
    match (param, op) {
      (Ty::CStr, op) => self.temp(out, Ty::Str, Rvalue::ToCStr(op), span),
      (_, Operand::Local(id)) => Operand::Local(id),
      (_, op) => self.temp(out, ty.clone(), Rvalue::Use(op), span),
    }
  }

  /// Checks that a type can be the key of a `Map` that is searched: it
  /// needs `eq` and `hash`. Notes the type, so that both get compiled.
  pub(super) fn map_key(&mut self, key: &Ty, span: Span) -> bool {
    let g = self.g;
    for trait_id in [g.eq_trait, g.hash_trait] {
      if let Err(why) = satisfies(g, self.bounds, key, trait_id, &mut Vec::new()) {
        self.err(
          span,
          format!("a `Map` key needs `eq` and `hash`, but {why}"),
        );
        return false;
      }
    }
    if !self.f.map_keys.contains(key) {
      self.f.map_keys.push(key.clone());
    }
    true
  }

  pub(super) fn mismatch(&mut self, want: &Ty, got: &Ty, span: Span) {
    let msg = if *got == Ty::Unit {
      format!(
        "expected `{}`, but this call returns no value",
        self.name(want)
      )
    } else if let (Ty::CFn(_), Ty::Fn(_)) = (want, got) {
      format!(
        "expected `{}`, found `{}`; C can call only a function declared at the top level, named here, so a closure or a function value cannot be passed; state goes through a user-data pointer",
        self.name(want),
        self.name(got)
      )
    } else if let (Ty::Fn(w), Ty::Fn(f)) = (want, got)
      && f.ret == Ty::Unit
      && w.ret != Ty::Unit
    {
      format!(
        "expected `{}`, found `{}`, which returns no value; a function gives its value with `return`",
        self.name(want),
        self.name(got)
      )
    } else if let (Ty::Array(..), Ty::Vec(_)) = (want, got) {
      // Most often a `[...]` literal that got no type from its context.
      format!(
        "expected `{w}`, found `{}`; a `[...]` is a `Vec` unless its type says otherwise, as in `let a: {w} = [...]`",
        self.name(got),
        w = self.name(want),
      )
    } else {
      let mut msg = format!("expected `{}`, found `{}`", self.name(want), self.name(got));
      // A variable that took its type from a literal can be given one. It
      // may be one a closure uses from a function around it.
      let text = self.g.sm.text(span);
      let declared_in = std::iter::once(&self.f)
        .chain(self.enclosing.iter().rev())
        .find(|f| f.scopes.iter().any(|s| s.contains_key(text)));
      if want.is_numeric()
        && got.is_numeric()
        && let Some(word) = declared_in.and_then(|f| f.from_literal.get(text))
      {
        msg += &format!(
          "; `{text}` is {} `{}` because it was declared from a literal: write its type, as in `{word} {text}: {} = ...`",
          super::pattern::article(&self.name(got)),
          self.name(got),
          self.name(want)
        );
      }
      msg
    };
    self.err(span, msg);
  }

  pub(super) fn expect(&mut self, got: &Ty, want: &Ty, span: Span) {
    if got != want && *got != Ty::Error && *want != Ty::Error {
      self.mismatch(want, got, span);
    }
  }

  /// Checks an argument type against a signature type, binding any type
  /// parameters the signature mentions.
  pub(super) fn unify(&mut self, inf: &mut Infer, pattern: &Ty, got: &Ty, span: Span) {
    if *got == Ty::Error || *pattern == Ty::Error {
      inf.tainted = true;
      return;
    }
    let mut trial = inf.bindings.clone();
    if *got != Ty::Unit && bind(pattern, got, &mut trial) {
      inf.bindings = trial;
    } else {
      inf.tainted = true;
      let want = fill(pattern, &inf.bindings, false);
      self.mismatch(&want, got, span);
    }
  }

  /// Checks a value that is wanted as a `want`, which is a type the program
  /// states, and not one still being inferred.
  pub(super) fn expr_as(&mut self, e: &Expr, want: &Ty, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
    let outer = self.want_failed;
    self.want_failed |= *want == Ty::Error;
    let done = self.expr(e, Some(want), out);
    self.want_failed = outer;
    done
  }

  /// The inferred type arguments, or an error naming the first unknown one.
  pub(super) fn type_args(
    &mut self,
    inf: Infer,
    params: &[String],
    what: &str,
    span: Span,
  ) -> Option<Vec<Ty>> {
    if let Some(i) = inf.bindings.iter().position(Option::is_none) {
      if !inf.tainted && !self.want_failed {
        let msg = format!(
          "cannot infer the type parameter `{}` of `{what}`; nothing here says what it is, so give the result a type, for example with `let x: ... =`",
          params[i]
        );
        self.err(span, msg);
      }
      return None;
    }
    Some(inf.bindings.into_iter().flatten().collect())
  }

  pub(super) fn resolve(&mut self, t: &TypeExpr) -> Ty {
    match &self.fixed {
      Some((name, ty)) => {
        let names = [name.to_string()];
        resolve_type(self.g, &names, t, self.diags).subst(std::slice::from_ref(ty))
      }
      None => resolve_type(self.g, self.type_params, t, self.diags),
    }
  }

  /// An enum named by a bare identifier that no variable shadows.
  pub(super) fn enum_named(&self, e: &Expr) -> Option<usize> {
    let ExprKind::Name(n) = &e.kind else {
      return None;
    };
    if !matches!(self.meaning(n, e.span), Meaning::Type) {
      return None;
    }
    match self.g.find(&self.g.types, e.span, n) {
      Some(TypeDef::Enum(id)) => Some(id),
      _ => None,
    }
  }

  // ---- statements ----
}
