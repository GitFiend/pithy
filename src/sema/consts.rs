//! `const` declarations: which expressions are constant, and evaluating
//! them at compile time.

use super::*;

/// The value of a constant: a number or a `bool`, which is an operand, a
/// null pointer, or a `String`, a struct, an enum, a fixed array or a `Vec`
/// built from them.
/// Each use builds one without a `Vec` again from literals; one with a
/// `Vec` is built once by the program and shared.
#[derive(Clone)]
pub(super) enum ConstValue {
  Op(Operand),
  Str(String),
  Vec(Ty, Vec<ConstValue>),
  /// A struct, an enum's variant or an array, of the type given.
  Struct(Ty, Vec<ConstValue>),
  Variant(Ty, usize, Vec<ConstValue>),
  Array(Ty, Vec<ConstValue>),
  /// An array of copies of the value, as many as the number.
  Repeat(Ty, Box<ConstValue>, u64),
  /// `c.null()`, of a `ptr` or `extern fn` type.
  Null(Ty),
}

impl ConstValue {
  pub(super) fn ty(&self) -> Ty {
    match self {
      ConstValue::Op(op) => operand_type(op),
      ConstValue::Str(_) => Ty::Str,
      ConstValue::Struct(ty, _)
      | ConstValue::Vec(ty, _)
      | ConstValue::Variant(ty, ..)
      | ConstValue::Array(ty, _)
      | ConstValue::Repeat(ty, ..)
      | ConstValue::Null(ty) => ty.clone(),
    }
  }

  /// Whether a `Vec` is part of the value.
  pub(super) fn holds_vec(&self) -> bool {
    match self {
      ConstValue::Op(_) | ConstValue::Str(_) | ConstValue::Null(_) => false,
      ConstValue::Vec(..) => true,
      ConstValue::Struct(_, items)
      | ConstValue::Variant(_, _, items)
      | ConstValue::Array(_, items) => items.iter().any(ConstValue::holds_vec),
      ConstValue::Repeat(_, item, _) => item.holds_vec(),
    }
  }

  /// The value as `Program::statics` holds it.
  pub(super) fn to_static(&self) -> ir::Const {
    let all = |items: &[ConstValue]| items.iter().map(ConstValue::to_static).collect();
    match self {
      ConstValue::Op(op) => ir::Const::Op(op.clone()),
      ConstValue::Str(text) => ir::Const::Str(text.clone()),
      ConstValue::Vec(_, items) => ir::Const::Vec(all(items)),
      ConstValue::Struct(_, fields) => ir::Const::Struct(all(fields)),
      ConstValue::Variant(_, variant, payload) => ir::Const::Variant(*variant, all(payload)),
      ConstValue::Array(_, items) => ir::Const::Array(all(items)),
      ConstValue::Repeat(_, item, n) => ir::Const::Array(vec![item.to_static(); *n as usize]),
      ConstValue::Null(_) => ir::Const::Null,
    }
  }
}

/// The value of a constant, worked out the first time it is needed. `span`
/// is where it is needed.
pub(super) fn const_value(
  g: &Globals,
  id: usize,
  span: Span,
  diags: &mut Vec<Diag>,
) -> Option<ConstValue> {
  let d = g.const_decls[id];
  let state = g.consts.borrow()[id].clone();
  match state {
    ConstState::Done(value) => return value,
    ConstState::Busy => {
      let msg = format!("constant `{}` is defined in terms of itself", d.name.name);
      diags.push(Diag::new(span, msg));
      return None;
    }
    ConstState::Todo => {}
  }
  g.consts.borrow_mut()[id] = ConstState::Busy;
  let want = d.ty.as_ref().map(|t| resolve_type(g, &[], t, diags));
  let value = match &want {
    Some(Ty::Error) => None,
    _ => const_eval_value(g, &d.init, want.as_ref(), true, diags),
  };
  g.consts.borrow_mut()[id] = ConstState::Done(value.clone());
  value
}

/// The value a struct's field has when a literal leaves it out, worked out
/// the first time it is needed. `None` when it has none, or an error was
/// reported for it; `has_default` tells the two apart.
pub(super) fn field_default(
  g: &Globals,
  sid: usize,
  idx: usize,
  diags: &mut Vec<Diag>,
) -> Option<ConstValue> {
  let e = (*g.field_defaults.get(&sid)?.get(idx)?)?;
  let state = g.default_values.borrow().get(&(sid, idx)).cloned();
  match state {
    Some(ConstState::Done(value)) => return value,
    Some(ConstState::Busy) => {
      diags.push(Diag::new(e.span, "this default is worked out from itself"));
      return None;
    }
    Some(ConstState::Todo) | None => {}
  }
  g.default_values
    .borrow_mut()
    .insert((sid, idx), ConstState::Busy);
  let def = &g.tt.structs[sid];
  let ty = &def.fields[idx].1;
  let value = if def.union {
    diags.push(Diag::new(
      e.span,
      "a field of a `@union` struct cannot have a default, as a literal sets one field and the others' bytes are 0",
    ));
    None
  } else if ty.has_params() {
    diags.push(Diag::new(
      e.span,
      "a field whose type has a type parameter cannot have a default, as a default is a constant, of one type",
    ));
    None
  } else if *ty == Ty::Error {
    None
  } else {
    const_eval_value(g, e, Some(ty), true, diags)
  };
  g.default_values
    .borrow_mut()
    .insert((sid, idx), ConstState::Done(value.clone()));
  value
}

/// Whether a struct's field has a default, whether or not it has errors.
pub(super) fn has_default(g: &Globals, sid: usize, idx: usize) -> bool {
  g.field_defaults
    .get(&sid)
    .and_then(|d| d.get(idx))
    .is_some_and(Option::is_some)
}

/// The value of an array length.
pub(super) fn const_len(g: &Globals, e: &Expr, diags: &mut Vec<Diag>) -> Option<u64> {
  // Any integer type will do, so only a literal is steered to `usize`.
  let (op, ty) = const_eval(g, e, Some(&Ty::Int(IntTy::Usize)), false, diags)?;
  match op {
    Operand::Int(v, _) if v >= 0 => Some(v as u64),
    Operand::Int(..) => {
      diags.push(Diag::new(e.span, "an array length cannot be negative"));
      None
    }
    _ => {
      let msg = format!(
        "an array length must be an integer, found `{}`",
        g.tt.name(&ty)
      );
      diags.push(Diag::new(e.span, msg));
      None
    }
  }
}

/// Works a number or a `bool` out while the program is compiled, as
/// `const_eval_value` does.
pub(super) fn const_eval(
  g: &Globals,
  e: &Expr,
  hint: Option<&Ty>,
  exact: bool,
  diags: &mut Vec<Diag>,
) -> Option<(Operand, Ty)> {
  match const_eval_value(g, e, hint, exact, diags)? {
    ConstValue::Op(op) => {
      let ty = operand_type(&op);
      Some((op, ty))
    }
    other => {
      let msg = format!(
        "a number is needed here, found `{}`",
        g.tt.name(&other.ty())
      );
      diags.push(Diag::new(e.span, msg));
      None
    }
  }
}

/// Works an expression out while the program is compiled. It is checked
/// and lowered like any other, so it has the type and the value it would
/// have in a function, and then the few statements it lowers to are run
/// here. With `exact`, the hint is the type it must have.
pub(super) fn const_eval_value(
  g: &Globals,
  e: &Expr,
  hint: Option<&Ty>,
  exact: bool,
  diags: &mut Vec<Diag>,
) -> Option<ConstValue> {
  if let Err(span) = const_form(g, e, ConstUse::Compiled) {
    diags.push(Diag::new(
            span,
            "this must be known when the program is compiled: it can use numbers, `true` and `false`, strings, constants, operators, `as`, `c.null()`, and structs, enums, fixed arrays and `Vec`s of these",
        ));
    return None;
  }
  let errors = diags.len();
  let mut closures = Vec::new();
  let mut cx = FnCx::new(g, diags, "const", 0, &mut closures, &[], &[], Ty::Unit);
  cx.constant = Some(ConstUse::Compiled);
  let mut body = Vec::new();
  let (op, ty) = cx.expr(e, hint, &mut body);
  if exact && let Some(want) = hint {
    cx.expect(&ty, want, e.span);
  }
  if cx.diags.len() > errors || ty == Ty::Error {
    return None;
  }
  if let Some(why) = const_type_problem(g, &ty) {
    cx.err(e.span, format!("a constant cannot hold {why}"));
    return None;
  }
  let mut env = HashMap::new();
  let locals = &cx.f.locals;
  match const_run(&body, locals, &mut env).and_then(|()| const_get(&op, &env)) {
    Ok(value) => Some(value),
    Err(why) => {
      diags.push(Diag::new(e.span, format!("{why} in a constant")));
      None
    }
  }
}

/// What makes a type one no constant can have: a `Map`, whose keys' `hash`
/// is the program's code, a `Shared`, a function, or a part that is the
/// type itself. A `ptr` or an `extern fn` can only be `c.null()`.
/// `None` for a type a constant can have.
fn const_type_problem(g: &Globals, ty: &Ty) -> Option<String> {
  type_problem(g, ty, &mut Vec::new())
}

/// `const_type_problem`, for a type inside one of `seen`, which are not
/// looked at again: a type can reach itself through a `Vec`.
fn type_problem(g: &Globals, ty: &Ty, seen: &mut Vec<Ty>) -> Option<String> {
  match ty {
    Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str | Ty::Unit | Ty::Error => None,
    Ty::Ptr(_) | Ty::CFn(_) => None,
    Ty::Array(elem, _) | Ty::Vec(elem) => type_problem(g, elem, seen),
    Ty::Struct(..) | Ty::Enum(..) => {
      if seen.contains(ty) {
        return None;
      }
      seen.push(ty.clone());
      let members = g.tt.members(ty);
      // A field through which a type reaches itself is kept in a box.
      if members.iter().any(|t| matches!(t, Ty::Rc(_))) {
        return Some(format!("`{}`, which contains itself", g.tt.name(ty)));
      }
      members.iter().find_map(|t| type_problem(g, t, seen))
    }
    other => Some(format!("a `{}`", g.tt.name(other))),
  }
}

/// What a constant expression is for, which decides what it may hold.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ConstUse {
  /// A `const` or a length: worked out while the program is compiled.
  Compiled,
  /// The first value of a global, made before `main` runs. It runs none of
  /// the program's code, which could use a global that has no value yet.
  Global,
}

/// Checks that an expression is constant, for `usage`. On failure, gives
/// the part at fault.
pub(super) fn const_form(g: &Globals, e: &Expr, usage: ConstUse) -> Result<(), Span> {
  use ConstUse::*;
  let is_enum = |e: &Expr| matches!(&e.kind, ExprKind::Name(n) if matches!(g.find(&g.types, e.span, n), Some(TypeDef::Enum(_))));
  fn all<'e>(
    g: &Globals,
    items: impl IntoIterator<Item = &'e Expr>,
    usage: ConstUse,
  ) -> Result<(), Span> {
    items.into_iter().try_for_each(|e| const_form(g, e, usage))
  }
  match &e.kind {
    ExprKind::Int(_)
    | ExprKind::Char(_)
    | ExprKind::Float(_)
    | ExprKind::Bool(_)
    | ExprKind::Str(_) => Ok(()),
    ExprKind::Name(n) => match g.meaning(e.span, n) {
      Meaning::Const => Ok(()),
      // A function's name is a closure that calls it.
      Meaning::Fns(_) if usage == Global => Ok(()),
      _ => Err(e.span),
    },
    // A closure has nothing to capture outside a function, and making one
    // calls nothing. The compiler has no value for one.
    ExprKind::Closure { .. } if usage == Global => Ok(()),
    // `c.null()`, the only pointer builtin that takes no arguments, and the
    // one pointer the compiler has a value for.
    ExprKind::Call { callee, args }
      if args.is_empty()
        && (g.callee_fns(callee.span, &callee.name).iter())
          .any(|f| g.in_place_fns.get(f) == Some(&InPlace::Null)) =>
    {
      Ok(())
    }
    ExprKind::Layout(..) => Ok(()),
    ExprKind::Unary(_, a) | ExprKind::Cast(a, _) => const_form(g, a, usage),
    // A comparison can call the program's `eq` or `compare`, which only
    // the compiler's working out of a `const` keeps from running.
    ExprKind::Binary(op, _, a, b) if usage == Compiled || op.is_arithmetic() || op.is_bitwise() => {
      all(g, [&**a, &**b], usage)
    }
    ExprKind::ArrayRepeat(a, n) => all(g, [&**a, &**n], usage),
    ExprKind::ArrayLit(items) => all(g, items, usage),
    ExprKind::StructLit { fields, .. } => all(g, fields.iter().map(|(_, value)| value), usage),
    ExprKind::Field(base, _) if is_enum(base) => Ok(()),
    ExprKind::MethodCall { recv, args, .. } if is_enum(recv) => {
      all(g, args.iter().map(|arg| &arg.expr), usage)
    }
    // A part of another constant, such as `WHITE.r` or `LEVELS[2]`.
    ExprKind::Field(base, _) if usage == Compiled => const_form(g, base, usage),
    ExprKind::Index(base, index, None) if usage == Compiled => all(g, [&**base, &**index], usage),
    _ => Err(e.span),
  }
}

/// The values of a `Vec` literal's elements, when the program need not
/// work them out: each is constant, and their type holds no heap data, so
/// they can be copied from a static array. `stmts` are what the elements
/// lowered to, and `ops` their values. `None` leaves them to the program,
/// as for an element that would trap.
pub(super) fn vec_consts(
  g: &Globals,
  elem: &Ty,
  ops: &[Operand],
  stmts: &[ir::Stmt],
  locals: &[ir::Local],
) -> Option<Vec<ir::Const>> {
  if !plain(g, elem) {
    return None;
  }
  let mut env = HashMap::new();
  const_run(stmts, locals, &mut env).ok()?;
  ops
    .iter()
    .map(|op| ir_const(&const_get(op, &env).ok()?))
    .collect()
}

/// Whether a type is made only of numbers and `bool`s.
fn plain(g: &Globals, ty: &Ty) -> bool {
  match ty {
    Ty::Int(_) | Ty::Float(_) | Ty::Bool => true,
    Ty::Array(elem, _) => plain(g, elem),
    Ty::Struct(..) | Ty::Enum(..) => g.tt.members(ty).iter().all(|t| plain(g, t)),
    _ => false,
  }
}

/// A constant as the IR holds it. A long `[x; n]` is left to the program,
/// where it is a loop rather than `n` values.
fn ir_const(value: &ConstValue) -> Option<ir::Const> {
  let all = |values: &[ConstValue]| values.iter().map(ir_const).collect::<Option<Vec<_>>>();
  Some(match value {
    ConstValue::Op(op) => ir::Const::Op(op.clone()),
    ConstValue::Str(_) | ConstValue::Vec(..) => return None,
    ConstValue::Struct(_, fields) => ir::Const::Struct(all(fields)?),
    ConstValue::Variant(_, variant, payload) => ir::Const::Variant(*variant, all(payload)?),
    ConstValue::Array(_, items) => ir::Const::Array(all(items)?),
    ConstValue::Repeat(_, item, n) if *n <= 64 => {
      ir::Const::Array(vec![ir_const(item)?; *n as usize])
    }
    ConstValue::Repeat(..) => return None,
    ConstValue::Null(_) => ir::Const::Null,
  })
}

pub(super) fn operand_type(op: &Operand) -> Ty {
  match op {
    Operand::Int(_, t) => Ty::Int(*t),
    Operand::Float(_, t) => Ty::Float(*t),
    Operand::Bool(_) => Ty::Bool,
    Operand::Local(_) => unreachable!("a constant has a value"),
  }
}

pub(super) type ConstEnv = HashMap<LocalId, ConstValue>;

pub(super) const NOT_CONST: &str = "something that only a running program can do";

pub(super) fn const_get(op: &Operand, env: &ConstEnv) -> Result<ConstValue, &'static str> {
  match op {
    Operand::Local(id) => env.get(id).cloned().ok_or(NOT_CONST),
    other => Ok(ConstValue::Op(other.clone())),
  }
}

/// The value of an operand that must be a number or a `bool`.
fn const_scalar(op: &Operand, env: &ConstEnv) -> Result<Operand, &'static str> {
  match const_get(op, env)? {
    ConstValue::Op(op) => Ok(op),
    _ => Err(NOT_CONST),
  }
}

/// Runs the statements of a constant expression, whose locals are
/// `locals`. What would trap in a running program is an error here, named
/// as the trap is.
pub(super) fn const_run(
  stmts: &[ir::Stmt],
  locals: &[ir::Local],
  env: &mut ConstEnv,
) -> Result<(), &'static str> {
  for stmt in stmts {
    match &stmt.kind {
      ir::StmtKind::Let(id, rv) => {
        let value = const_rvalue(rv, &locals[*id].ty, env)?;
        env.insert(*id, value);
      }
      ir::StmtKind::Assign(place, op) if place.proj.is_empty() => {
        let value = const_get(op, env)?;
        env.insert(place.local, value);
      }
      // `+` on strings lowers to this.
      ir::StmtKind::Append(place, op) if place.proj.is_empty() => {
        let (Some(ConstValue::Str(left)), ConstValue::Str(right)) =
          (env.get(&place.local), const_get(op, env)?)
        else {
          return Err(NOT_CONST);
        };
        let joined = ConstValue::Str(format!("{left}{right}"));
        env.insert(place.local, joined);
      }
      // `&&` and `||` lower to this.
      ir::StmtKind::If(cond, then, els) => match const_scalar(cond, env)? {
        Operand::Bool(true) => const_run(then, locals, env)?,
        Operand::Bool(false) => const_run(els, locals, env)?,
        _ => return Err(NOT_CONST),
      },
      _ => return Err(NOT_CONST),
    }
  }
  Ok(())
}

/// A float as its type holds it. One that is not finite cannot be written
/// in the C that is emitted.
pub(super) fn const_float(v: f64, t: FloatTy) -> Result<Operand, &'static str> {
  let v = match t {
    FloatTy::F32 => v as f32 as f64,
    FloatTy::F64 => v,
  };
  if v.is_finite() {
    Ok(Operand::Float(v, t))
  } else {
    Err("a result that is not a finite number")
  }
}

pub(super) fn const_int(
  v: Option<i128>,
  t: IntTy,
  why: &'static str,
) -> Result<Operand, &'static str> {
  match v {
    Some(v) if v >= t.min() && v <= t.max() => Ok(Operand::Int(v, t)),
    _ => Err(why),
  }
}

/// The value of the type that has the same low bits as `v`: what the C
/// program gets when a result wraps around.
pub(super) fn wrap_int(v: i128, t: IntTy) -> i128 {
  let bits = t.bits();
  let low = v & ((1i128 << bits) - 1);
  if t.signed() && low >= 1i128 << (bits - 1) {
    low - (1i128 << bits)
  } else {
    low
  }
}

/// The value of an rvalue of type `ty`.
pub(super) fn const_rvalue(
  rv: &Rvalue,
  ty: &Ty,
  env: &ConstEnv,
) -> Result<ConstValue, &'static str> {
  let all = |ops: &[Operand]| -> Result<Vec<ConstValue>, &'static str> {
    ops.iter().map(|op| const_get(op, env)).collect()
  };
  Ok(match rv {
    Rvalue::Use(op) => const_get(op, env)?,
    Rvalue::Str(text) => ConstValue::Str(text.clone()),
    Rvalue::Struct(ops) => ConstValue::Struct(ty.clone(), all(ops)?),
    Rvalue::Variant(idx, ops) => ConstValue::Variant(ty.clone(), *idx, all(ops)?),
    Rvalue::Array(ops) => ConstValue::Array(ty.clone(), all(ops)?),
    Rvalue::VecNew(ops) => ConstValue::Vec(ty.clone(), all(ops)?),
    Rvalue::Len(place) => {
      let len = match const_place(place, env)? {
        ConstValue::Vec(_, items) => items.len(),
        ConstValue::Str(text) => text.len(),
        _ => return Err(NOT_CONST),
      };
      ConstValue::Op(Operand::Int(len as i128, IntTy::I64))
    }
    Rvalue::Repeat(op, n) => ConstValue::Repeat(ty.clone(), Box::new(const_get(op, env)?), *n),
    // A whole fixed array where a `Vec` is wanted; see `array_as_vec`.
    Rvalue::Part {
      src,
      of: PartOf::Array(_),
      start: None,
      end: None,
      ..
    } => match const_place(src, env)? {
      ConstValue::Array(_, items) => ConstValue::Vec(ty.clone(), items.clone()),
      ConstValue::Repeat(_, item, n) => {
        ConstValue::Vec(ty.clone(), vec![(**item).clone(); *n as usize])
      }
      _ => return Err(NOT_CONST),
    },
    Rvalue::PtrNull => ConstValue::Null(ty.clone()),
    Rvalue::Read(place) => const_place(place, env)?.clone(),
    Rvalue::Bin(op @ (BinOp::Eq | BinOp::Ne), a, b, Ty::Str) => {
      match (const_get(a, env)?, const_get(b, env)?) {
        (ConstValue::Str(a), ConstValue::Str(b)) => {
          ConstValue::Op(Operand::Bool((a == b) == (*op == BinOp::Eq)))
        }
        _ => return Err(NOT_CONST),
      }
    }
    _ => ConstValue::Op(const_scalar_rvalue(rv, env)?),
  })
}

/// The part of a constant that a place names.
fn const_place<'e>(place: &Place, env: &'e ConstEnv) -> Result<&'e ConstValue, &'static str> {
  let mut value = env.get(&place.local).ok_or(NOT_CONST)?;
  for step in &place.proj {
    value = match (step, value) {
      (Proj::Field(i), ConstValue::Struct(_, fields)) => &fields[*i],
      (Proj::Index(i), ConstValue::Array(_, items) | ConstValue::Vec(_, items)) => {
        let i = const_index(i, items.len() as u64, env)?;
        &items[i as usize]
      }
      (Proj::Index(i), ConstValue::Repeat(_, item, n)) => {
        const_index(i, *n, env)?;
        item
      }
      _ => return Err(NOT_CONST),
    };
  }
  Ok(value)
}

/// An index into an array of `len` elements.
fn const_index(i: &Operand, len: u64, env: &ConstEnv) -> Result<u64, &'static str> {
  match const_scalar(i, env)? {
    Operand::Int(i, _) if (0..len as i128).contains(&i) => Ok(i as u64),
    Operand::Int(..) => Err("index out of bounds"),
    _ => Err(NOT_CONST),
  }
}

fn const_scalar_rvalue(rv: &Rvalue, env: &ConstEnv) -> Result<Operand, &'static str> {
  let overflow = "integer overflow";
  let range = "conversion out of range";
  let const_get = const_scalar;
  Ok(match rv {
    Rvalue::Use(op) => const_get(op, env)?,
    Rvalue::Not(op) => match const_get(op, env)? {
      Operand::Bool(b) => Operand::Bool(!b),
      Operand::Int(v, t) => Operand::Int(wrap_int(!v, t), t),
      _ => return Err(NOT_CONST),
    },
    Rvalue::Neg(op, _) => match const_get(op, env)? {
      Operand::Int(v, t) => const_int(v.checked_neg(), t, overflow)?,
      Operand::Float(v, t) => const_float(-v, t)?,
      _ => return Err(NOT_CONST),
    },
    Rvalue::Cast { value, to, .. } => match (const_get(value, env)?, to) {
      (Operand::Int(v, _), Ty::Int(t)) => const_int(Some(v), *t, range)?,
      (Operand::Int(v, _), Ty::Float(t)) => const_float(v as f64, *t)?,
      (Operand::Float(v, _), Ty::Float(t)) => const_float(v, *t)?,
      // Truncation, as in the emitted C. `NaN` fails the tests.
      (Operand::Float(v, _), Ty::Int(t)) => {
        let high = 2f64.powi(t.bits() as i32 - i32::from(t.signed()));
        let fits = v < high
          && if !t.signed() {
            v > -1.0
          } else if t.bits() == 64 {
            v >= -high
          } else {
            v > -high - 1.0
          };
        if !fits {
          return Err(range);
        }
        Operand::Int(v.trunc() as i128, *t)
      }
      _ => return Err(NOT_CONST),
    },
    Rvalue::Bin(op, a, b, _) => match (const_get(a, env)?, const_get(b, env)?) {
      (Operand::Int(a, t), Operand::Int(b, _)) => {
        if matches!(op, BinOp::Div | BinOp::Rem) && b == 0 {
          return Err("division by zero");
        }
        let shift_ok = (0..i128::from(t.bits())).contains(&b);
        if matches!(op, BinOp::Shl | BinOp::Shr) && !shift_ok {
          return Err("shift out of range");
        }
        let v = match op {
          BinOp::Add => a.checked_add(b),
          BinOp::Sub => a.checked_sub(b),
          BinOp::Mul => a.checked_mul(b),
          // Both are in range, and so is the result.
          BinOp::BitAnd => Some(a & b),
          BinOp::BitOr => Some(a | b),
          BinOp::BitXor => Some(a ^ b),
          BinOp::Shr => Some(a >> b),
          BinOp::Shl => Some(wrap_int(a << b, t)),
          BinOp::WrapAdd => Some(wrap_int(a.wrapping_add(b), t)),
          BinOp::WrapSub => Some(wrap_int(a.wrapping_sub(b), t)),
          BinOp::WrapMul => Some(wrap_int(a.wrapping_mul(b), t)),
          // Both round towards zero, as C does.
          BinOp::Div => a.checked_div(b),
          BinOp::Rem => a.checked_rem(b),
          BinOp::Eq => return Ok(Operand::Bool(a == b)),
          BinOp::Ne => return Ok(Operand::Bool(a != b)),
          BinOp::Lt => return Ok(Operand::Bool(a < b)),
          BinOp::Le => return Ok(Operand::Bool(a <= b)),
          BinOp::Gt => return Ok(Operand::Bool(a > b)),
          BinOp::Ge => return Ok(Operand::Bool(a >= b)),
          BinOp::And | BinOp::Or => return Err(NOT_CONST),
        };
        const_int(v, t, overflow)?
      }
      (Operand::Float(a, t), Operand::Float(b, _)) => {
        // An `f32` is worked out as one, to get what the program would.
        let (x, y) = match t {
          FloatTy::F32 => (a as f32 as f64, b as f32 as f64),
          FloatTy::F64 => (a, b),
        };
        let v = match op {
          BinOp::Add => x + y,
          BinOp::Sub => x - y,
          BinOp::Mul => x * y,
          BinOp::Div => x / y,
          BinOp::Eq => return Ok(Operand::Bool(x == y)),
          BinOp::Ne => return Ok(Operand::Bool(x != y)),
          BinOp::Lt => return Ok(Operand::Bool(x < y)),
          BinOp::Le => return Ok(Operand::Bool(x <= y)),
          BinOp::Gt => return Ok(Operand::Bool(x > y)),
          BinOp::Ge => return Ok(Operand::Bool(x >= y)),
          _ => return Err(NOT_CONST),
        };
        const_float(v, t)?
      }
      (Operand::Bool(a), Operand::Bool(b)) => match op {
        BinOp::Eq => Operand::Bool(a == b),
        BinOp::Ne => Operand::Bool(a != b),
        _ => return Err(NOT_CONST),
      },
      _ => return Err(NOT_CONST),
    },
    _ => return Err(NOT_CONST),
  })
}
