//! `const` declarations: which expressions are constant, and evaluating
//! them at compile time.

use super::*;

/// Checks that the first value of a global runs none of the program's code,
/// which could use a global that has no value yet. A `Map` with entries
/// would run the `hash` of its keys. On failure, gives the part at fault.
pub(super) fn constant(g: &Globals, e: &Expr) -> Result<(), Span> {
    let is_enum = |e: &Expr| matches!(&e.kind, ExprKind::Name(n) if matches!(g.find(&g.types, e.span, n), Some(TypeDef::Enum(_))));
    match &e.kind {
        // A closure has nothing to capture here, and making one calls nothing.
        ExprKind::Int(_)
        | ExprKind::Char(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Closure { .. } => Ok(()),
        ExprKind::Name(n) if g.find(&g.const_ids, e.span, n).is_some() => Ok(()),
        ExprKind::Unary(_, a) | ExprKind::Cast(a, _) | ExprKind::ArrayRepeat(a, _) => {
            constant(g, a)
        }
        ExprKind::Binary(op, a, b) if op.is_arithmetic() || op.is_bitwise() => {
            constant(g, a)?;
            constant(g, b)
        }
        ExprKind::ArrayLit(items) => items.iter().try_for_each(|item| constant(g, item)),
        ExprKind::StructLit { fields, .. } => {
            fields.iter().try_for_each(|(_, value)| constant(g, value))
        }
        ExprKind::Field(base, _) if is_enum(base) => Ok(()),
        // `c.null()`, the only pointer builtin that takes no arguments.
        ExprKind::Call { callee, args }
            if args.is_empty()
                && g.callee_fns(callee.span, &callee.name)
                    .iter()
                    .any(|f| g.ptr_builtins.contains(f)) =>
        {
            Ok(())
        }
        ExprKind::MethodCall { recv, args, .. } if is_enum(recv) => {
            args.iter().try_for_each(|arg| constant(g, &arg.expr))
        }
        _ => Err(e.span),
    }
}

/// The value of a constant, worked out the first time it is needed. `span`
/// is where it is needed.
pub(super) fn const_value(
    g: &Globals,
    id: usize,
    span: Span,
    diags: &mut Vec<Diag>,
) -> Option<Operand> {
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
    let value = match (&want, &d.ty) {
        (Some(Ty::Error), _) => None,
        (Some(ty), Some(written)) if !ty.is_numeric() && *ty != Ty::Bool => {
            diags.push(Diag::new(
                written.span(),
                "a constant is a number or a `bool`",
            ));
            None
        }
        _ => const_eval(g, &d.init, want.as_ref(), true, diags).map(|(op, _)| op),
    };
    g.consts.borrow_mut()[id] = ConstState::Done(value.clone());
    value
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

/// Works an expression out while the program is compiled. It is checked
/// and lowered like any other, so it has the type and the value it would
/// have in a function, and then the few statements it lowers to are run
/// here. With `exact`, the hint is the type it must have.
pub(super) fn const_eval(
    g: &Globals,
    e: &Expr,
    hint: Option<&Ty>,
    exact: bool,
    diags: &mut Vec<Diag>,
) -> Option<(Operand, Ty)> {
    if let Err(span) = const_form(g, e) {
        diags.push(Diag::new(
            span,
            "this must be known when the program is compiled: it can use numbers, `true` and `false`, constants, operators and `as`",
        ));
        return None;
    }
    let errors = diags.len();
    let mut closures = Vec::new();
    let mut cx = FnCx::new(g, diags, "const", 0, &mut closures, &[], &[], Ty::Unit);
    let mut body = Vec::new();
    let (op, ty) = cx.expr(e, hint, &mut body);
    if exact && let Some(want) = hint {
        cx.expect(&ty, want, e.span);
    }
    if cx.diags.len() > errors || ty == Ty::Error {
        return None;
    }
    let mut env = HashMap::new();
    match const_run(&body, &mut env).and_then(|()| const_get(&op, &env)) {
        Ok(value) => Some((value, ty)),
        Err(why) => {
            diags.push(Diag::new(e.span, format!("{why} in a constant")));
            None
        }
    }
}

/// Whether an expression is one that can be worked out here. On failure,
/// gives the part that is not.
pub(super) fn const_form(g: &Globals, e: &Expr) -> Result<(), Span> {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Char(_) | ExprKind::Float(_) | ExprKind::Bool(_) => Ok(()),
        ExprKind::Name(n) if g.find(&g.const_ids, e.span, n).is_some() => Ok(()),
        ExprKind::Unary(_, a) | ExprKind::Cast(a, _) => const_form(g, a),
        ExprKind::Binary(_, a, b) => {
            const_form(g, a)?;
            const_form(g, b)
        }
        _ => Err(e.span),
    }
}

pub(super) fn operand_type(op: &Operand) -> Ty {
    match op {
        Operand::Int(_, t) => Ty::Int(*t),
        Operand::Float(_, t) => Ty::Float(*t),
        Operand::Bool(_) => Ty::Bool,
        Operand::Local(_) => unreachable!("a constant has a value"),
    }
}

pub(super) type ConstEnv = HashMap<LocalId, Operand>;

pub(super) const NOT_CONST: &str = "something that only a running program can do";

pub(super) fn const_get(op: &Operand, env: &ConstEnv) -> Result<Operand, &'static str> {
    match op {
        Operand::Local(id) => env.get(id).cloned().ok_or(NOT_CONST),
        other => Ok(other.clone()),
    }
}

/// Runs the statements of a constant expression. What would trap in a
/// running program is an error here, named as the trap is.
pub(super) fn const_run(stmts: &[ir::Stmt], env: &mut ConstEnv) -> Result<(), &'static str> {
    for stmt in stmts {
        match &stmt.kind {
            ir::StmtKind::Let(id, rv) => {
                let value = const_rvalue(rv, env)?;
                env.insert(*id, value);
            }
            ir::StmtKind::Assign(place, op) if place.proj.is_empty() => {
                let value = const_get(op, env)?;
                env.insert(place.local, value);
            }
            // `&&` and `||` lower to this.
            ir::StmtKind::If(cond, then, els) => match const_get(cond, env)? {
                Operand::Bool(true) => const_run(then, env)?,
                Operand::Bool(false) => const_run(els, env)?,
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

pub(super) fn const_rvalue(rv: &Rvalue, env: &ConstEnv) -> Result<Operand, &'static str> {
    let overflow = "integer overflow";
    let range = "conversion out of range";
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
