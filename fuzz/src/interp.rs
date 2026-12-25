//! What a program should do, worked out as simply as possible: every value
//! is copied whole each time it is read. The compiler shares, borrows, moves
//! and hoists instead, and none of that may show.

use crate::ast::*;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Value {
  Int(i64),
  Bool(bool),
  Str(Vec<u8>),
  Struct(Vec<Value>),
  Vec(Vec<Value>),
  Opt(Option<Box<Value>>),
}

/// How a program ends, after what it printed.
pub struct Outcome {
  pub out: String,
  /// The message, and the id of the statement that trapped.
  pub trap: Option<(&'static str, usize)>,
}

pub enum Stop {
  Trap(&'static str),
  /// It runs too long, or makes too much.
  Fuel,
  /// It uses a variable that has no value, or lacks a `return`. Only a
  /// reduction makes such a program.
  Invalid,
}

/// Why a program has no outcome, and the statement it was at.
pub struct Failed {
  pub stop: Stop,
  pub at: usize,
}

type Res<T> = Result<T, Stop>;

enum Flow {
  Next,
  Break,
  Continue,
  Return(Option<Value>),
}

/// A variable's value or a part of it: whose, and the way to it.
#[derive(Clone)]
struct Ref {
  slot: Var,
  path: Vec<usize>,
}

struct Interp<'a> {
  program: &'a Program,
  /// The value each variable holds itself.
  slots: Vec<Option<Value>>,
  /// What each variable stands for: itself, or for a `mut` one what it
  /// borrows.
  refs: Vec<Option<Ref>>,
  out: String,
  fuel: usize,
  at: usize,
}

const FUEL: usize = 300_000;
const LONGEST_OUTPUT: usize = 100_000;

pub fn run(program: &Program) -> Result<Outcome, Failed> {
  let mut i = Interp {
    program,
    slots: vec![None; program.vars.len()],
    refs: vec![None; program.vars.len()],
    out: String::new(),
    fuel: FUEL,
    at: 0,
  };
  let main = &program.funcs[program.funcs.len() - 1];
  match i.block(&main.body) {
    Ok(_) => Ok(Outcome {
      out: i.out,
      trap: None,
    }),
    Err(Stop::Trap(why)) => Ok(Outcome {
      out: i.out,
      trap: Some((why, i.at)),
    }),
    Err(stop) => Err(Failed { stop, at: i.at }),
  }
}

fn size(v: &Value) -> usize {
  1 + match v {
    Value::Int(_) | Value::Bool(_) | Value::Opt(None) => 0,
    Value::Str(s) => s.len() / 8,
    Value::Struct(items) | Value::Vec(items) => items.iter().map(size).sum(),
    Value::Opt(Some(v)) => size(v),
  }
}

fn text(v: &Value, out: &mut Vec<u8>) {
  let list = |items: &[Value], out: &mut Vec<u8>, sep: &[u8]| {
    for (i, v) in items.iter().enumerate() {
      if i > 0 {
        out.extend(sep);
      }
      text(v, out);
    }
  };
  match v {
    Value::Int(n) => out.extend(n.to_string().bytes()),
    Value::Bool(b) => out.extend(b.to_string().bytes()),
    Value::Str(s) => out.extend(s),
    Value::Struct(fields) => {
      out.push(b'{');
      list(fields, out, b",");
      out.push(b'}');
    }
    Value::Vec(items) => {
      out.push(b'[');
      list(items, out, b", ");
      out.push(b']');
    }
    Value::Opt(None) => out.extend(b"Option.None"),
    Value::Opt(Some(v)) => {
      out.extend(b"Option.Some(");
      text(v, out);
      out.push(b')');
    }
  }
}

const OVERFLOW: Stop = Stop::Trap("integer overflow");
const BOUNDS: Stop = Stop::Trap("index out of bounds");

fn arith(op: Op, t: IntTy, a: i64, b: i64) -> Res<i64> {
  let (x, y) = (a as i128, b as i128);
  let exact = match op {
    Op::Add => x + y,
    Op::Sub => x - y,
    Op::Mul => x * y,
    Op::Div | Op::Rem if b == 0 => return Err(Stop::Trap("division by zero")),
    Op::Div => x / y,
    Op::Rem => x % y,
    Op::WrapAdd => return Ok(t.wrap(x + y)),
    Op::WrapSub => return Ok(t.wrap(x - y)),
    Op::WrapMul => return Ok(t.wrap(x * y)),
    Op::And => x & y,
    Op::Or => x | y,
    Op::Xor => x ^ y,
    Op::Shl | Op::Shr if y < 0 || y >= t.bits() => {
      return Err(Stop::Trap("shift out of range"));
    }
    Op::Shl => return Ok(t.wrap(x << y)),
    Op::Shr => x >> y,
  };
  if t.wrap(exact) as i128 == exact {
    Ok(exact as i64)
  } else {
    Err(OVERFLOW)
  }
}

impl Interp<'_> {
  fn spend(&mut self, n: usize) -> Res<()> {
    self.fuel = self.fuel.checked_sub(n).ok_or(Stop::Fuel)?;
    Ok(())
  }

  fn set(&mut self, var: Var, value: Value) {
    self.slots[var] = Some(value);
    self.refs[var] = Some(Ref {
      slot: var,
      path: Vec::new(),
    });
  }

  /// The indexes in a place, worked out before anything that follows it.
  fn indexes(&mut self, p: &Place) -> Res<Vec<i64>> {
    let mut found = Vec::new();
    for s in &p.steps {
      if let Step::Index(e) = s {
        found.push(self.int(e)?);
      }
    }
    Ok(found)
  }

  /// Finds a place, checking its indexes.
  fn locate(&mut self, p: &Place, indexes: Vec<i64>) -> Res<Ref> {
    let mut r = self.refs[p.var].clone().ok_or(Stop::Invalid)?;
    let mut indexes = indexes.into_iter();
    for s in &p.steps {
      match s {
        Step::Field(i) => r.path.push(*i),
        Step::Index(_) => {
          let i = indexes.next().ok_or(Stop::Invalid)?;
          let Value::Vec(items) = self.at(&r)? else {
            return Err(Stop::Invalid);
          };
          if i < 0 || i as usize >= items.len() {
            return Err(BOUNDS);
          }
          r.path.push(i as usize);
        }
      }
    }
    Ok(r)
  }

  fn place(&mut self, p: &Place) -> Res<Ref> {
    let indexes = self.indexes(p)?;
    self.locate(p, indexes)
  }

  fn at(&mut self, r: &Ref) -> Res<&mut Value> {
    let mut v = self.slots[r.slot].as_mut().ok_or(Stop::Invalid)?;
    for &i in &r.path {
      v = match v {
        Value::Struct(items) | Value::Vec(items) => items.get_mut(i).ok_or(Stop::Invalid)?,
        Value::Opt(Some(v)) => v,
        _ => return Err(Stop::Invalid),
      };
    }
    Ok(v)
  }

  fn items(&mut self, r: &Ref) -> Res<&mut Vec<Value>> {
    match self.at(r)? {
      Value::Vec(items) => Ok(items),
      _ => Err(Stop::Invalid),
    }
  }

  fn int(&mut self, e: &Expr) -> Res<i64> {
    match self.expr(e)? {
      Value::Int(n) => Ok(n),
      _ => Err(Stop::Invalid),
    }
  }

  fn bool(&mut self, e: &Expr) -> Res<bool> {
    match self.expr(e)? {
      Value::Bool(b) => Ok(b),
      _ => Err(Stop::Invalid),
    }
  }

  fn list(&mut self, e: &Expr) -> Res<Vec<Value>> {
    match self.expr(e)? {
      Value::Vec(items) => Ok(items),
      Value::Str(s) => Ok(s.into_iter().map(|b| Value::Int(b as i64)).collect()),
      _ => Err(Stop::Invalid),
    }
  }

  fn expr(&mut self, e: &Expr) -> Res<Value> {
    self.spend(1)?;
    Ok(match &e.kind {
      ExprKind::Int(n) => Value::Int(*n),
      ExprKind::Bool(b) => Value::Bool(*b),
      ExprKind::Str(s) => Value::Str(s.clone().into_bytes()),
      ExprKind::Place(p) => {
        let r = self.place(p)?;
        let v = self.at(&r)?.clone();
        self.spend(size(&v))?;
        v
      }
      ExprKind::Bin(op, a, b) => {
        let (a, b) = (self.expr(a)?, self.expr(b)?);
        self.spend(size(&a) + size(&b))?;
        self.binary(*op, &e.ty, a, b)?
      }
      ExprKind::Cmp(op, a, b) => {
        let (a, b) = (self.expr(a)?, self.expr(b)?);
        Value::Bool(match op {
          Cmp::Eq => a == b,
          Cmp::Ne => a != b,
          Cmp::Lt => a < b,
          Cmp::Le => a <= b,
        })
      }
      ExprKind::Logic(and, a, b) => {
        let a = self.bool(a)?;
        Value::Bool(if a == *and { self.bool(b)? } else { a })
      }
      ExprKind::Not(a) => Value::Bool(!self.bool(a)?),
      ExprKind::Cast(a) => {
        let n = self.int(a)?;
        match e.ty {
          Ty::Int(t) if t.wrap(n as i128) == n => Value::Int(n),
          _ => return Err(Stop::Trap("conversion out of range")),
        }
      }
      ExprKind::Struct(items) => Value::Struct(self.all(items)?),
      ExprKind::Vec(items) => Value::Vec(self.all(items)?),
      ExprKind::Repeat(x, n) => {
        let (x, n) = (self.expr(x)?, self.int(n)?);
        if n < 0 {
          return Err(Stop::Trap("conversion out of range"));
        }
        self.spend((n as usize).saturating_mul(size(&x)))?;
        Value::Vec(vec![x; n as usize])
      }
      ExprKind::Slice(a, from, to) => {
        let whole = self.expr(a)?;
        let len = match &whole {
          Value::Vec(items) => items.len(),
          Value::Str(s) => s.len(),
          _ => return Err(Stop::Invalid),
        } as i64;
        let from = from.as_ref().map_or(Ok(0), |e| self.int(e))?;
        let to = to.as_ref().map_or(Ok(len), |e| self.int(e))?;
        if from < 0 || from > to || to > len {
          return Err(Stop::Trap("range out of bounds"));
        }
        let (from, to) = (from as usize, to as usize);
        match whole {
          Value::Vec(items) => Value::Vec(items[from..to].to_vec()),
          Value::Str(s) => {
            let text = std::str::from_utf8(&s).map_err(|_| Stop::Invalid)?;
            if !text.is_char_boundary(from) || !text.is_char_boundary(to) {
              return Err(Stop::Trap("range splits a character"));
            }
            Value::Str(s[from..to].to_vec())
          }
          _ => return Err(Stop::Invalid),
        }
      }
      ExprKind::Index(a, i) => {
        let (items, i) = (self.list(a)?, self.int(i)?);
        let i = usize::try_from(i).map_err(|_| BOUNDS)?;
        items.get(i).cloned().ok_or(BOUNDS)?
      }
      ExprKind::Len(a) => Value::Int(self.list(a)?.len() as i64),
      ExprKind::ToStr(a) => {
        let v = self.expr(a)?;
        let mut s = Vec::new();
        text(&v, &mut s);
        self.spend(s.len())?;
        Value::Str(s)
      }
      ExprKind::Contains(a, x) => {
        let (items, x) = (self.list(a)?, self.expr(x)?);
        Value::Bool(items.contains(&x))
      }
      ExprKind::Find(a, x) => {
        let (items, x) = (self.list(a)?, self.expr(x)?);
        let i = items.iter().position(|v| *v == x);
        Value::Opt(i.map(|i| Box::new(Value::Int(i as i64))))
      }
      ExprKind::UnwrapOr(a, x) => {
        let (a, x) = (self.expr(a)?, self.expr(x)?);
        match a {
          Value::Opt(Some(v)) => *v,
          _ => x,
        }
      }
      ExprKind::None => Value::Opt(None),
      ExprKind::Some(a) => Value::Opt(Some(Box::new(self.expr(a)?))),
      ExprKind::If(c, a, b) => {
        let c = self.bool(c)?;
        self.expr(if c { a } else { b })?
      }
      ExprKind::Call(f, args) => self.call(*f, args)?.unwrap_or(Value::Bool(false)),
    })
  }

  fn all(&mut self, items: &[Expr]) -> Res<Vec<Value>> {
    items.iter().map(|e| self.expr(e)).collect()
  }

  fn binary(&mut self, op: Op, ty: &Ty, a: Value, b: Value) -> Res<Value> {
    match (a, b, ty) {
      (Value::Int(a), Value::Int(b), Ty::Int(t)) => Ok(Value::Int(arith(op, *t, a, b)?)),
      (Value::Str(mut a), Value::Str(b), _) => {
        a.extend(b);
        Ok(Value::Str(a))
      }
      _ => Err(Stop::Invalid),
    }
  }

  fn call(&mut self, f: usize, args: &[Arg]) -> Res<Option<Value>> {
    enum Ready {
      Value(Value),
      Mut(Vec<i64>),
    }
    let mut ready = Vec::new();
    for a in args {
      ready.push(match a {
        Arg::Value(e) => Ready::Value(self.expr(e)?),
        Arg::Mut(p) => Ready::Mut(self.indexes(p)?),
      });
    }
    let func = &self.program.funcs[f];
    // A `mut` argument is found before any parameter is set.
    let mut refs = Vec::new();
    for ((arg, ready), (param, _)) in args.iter().zip(ready).zip(&func.params) {
      match (arg, ready) {
        (Arg::Mut(p), Ready::Mut(indexes)) => refs.push((*param, self.locate(p, indexes)?)),
        (_, Ready::Value(v)) => self.set(*param, v),
        _ => return Err(Stop::Invalid),
      }
    }
    for (param, r) in refs {
      self.refs[param] = Some(r);
    }
    let at = self.at;
    let flow = self.block(&func.body)?;
    self.at = at;
    match flow {
      Flow::Return(v) => Ok(v),
      _ if func.ret.is_none() => Ok(None),
      _ => Err(Stop::Invalid),
    }
  }

  fn block(&mut self, block: &[Stmt]) -> Res<Flow> {
    for s in block {
      match self.stmt(s)? {
        Flow::Next => {}
        flow => return Ok(flow),
      }
    }
    Ok(Flow::Next)
  }

  fn stmt(&mut self, s: &Stmt) -> Res<Flow> {
    self.at = s.id;
    self.spend(1)?;
    match &s.kind {
      StmtKind::Let { var, init, .. } => {
        let v = self.expr(init)?;
        self.set(*var, v);
      }
      StmtKind::Take { var, place, at } => {
        let indexes = self.indexes(place)?;
        let at = at.as_ref().map(|e| self.int(e)).transpose()?;
        let r = self.locate(place, indexes)?;
        let items = self.items(&r)?;
        let v = match at {
          None => Value::Opt(items.pop().map(Box::new)),
          Some(i) if i < 0 || i as usize >= items.len() => return Err(BOUNDS),
          Some(i) => items.remove(i as usize),
        };
        self.set(*var, v);
      }
      StmtKind::Closure {
        var,
        filter,
        over,
        param,
        body,
      } => {
        let mut made = Vec::new();
        for item in self.list(over)? {
          self.set(*param, item.clone());
          let Flow::Return(Some(v)) = self.block(body)? else {
            return Err(Stop::Invalid);
          };
          match (filter, v) {
            (false, v) => made.push(v),
            (true, Value::Bool(true)) => made.push(item),
            (true, _) => {}
          }
        }
        self.set(*var, Value::Vec(made));
      }
      StmtKind::Do(e) => {
        self.expr(e)?;
      }
      StmtKind::Print(e) => {
        let v = self.expr(e)?;
        let mut line = Vec::new();
        text(&v, &mut line);
        self.out += &String::from_utf8(line).map_err(|_| Stop::Invalid)?;
        self.out.push('\n');
        if self.out.len() > LONGEST_OUTPUT {
          return Err(Stop::Fuel);
        }
      }
      StmtKind::Assign(p, None, e) => {
        let indexes = self.indexes(p)?;
        let v = self.expr(e)?;
        let r = self.locate(p, indexes)?;
        *self.at(&r)? = v;
      }
      StmtKind::Assign(p, Some(op), e) => {
        let r = self.place(p)?;
        let old = self.at(&r)?.clone();
        let v = self.expr(e)?;
        self.spend(size(&old))?;
        let new = self.binary(*op, &e.ty, old, v)?;
        *self.at(&r)? = new;
      }
      StmtKind::Vec(op, p, args) => {
        let indexes = self.indexes(p)?;
        let args = self.all(args)?;
        self.spend(args.iter().map(size).sum())?;
        let r = self.locate(p, indexes)?;
        vec_op(*op, self.items(&r)?, args)?;
      }
      StmtKind::If(c, a, b) => {
        let c = self.bool(c)?;
        return self.block(if c { a } else { b });
      }
      StmtKind::IfLet(var, e, a, b) => {
        return match self.expr(e)? {
          Value::Opt(Some(v)) => {
            self.set(*var, *v);
            self.block(a)
          }
          _ => self.block(b),
        };
      }
      StmtKind::IfMut(var, p, a, b) => {
        let mut r = self.place(p)?;
        if let Value::Opt(None) = self.at(&r)? {
          return self.block(b);
        }
        r.path.push(0);
        self.refs[*var] = Some(r);
        return self.block(a);
      }
      StmtKind::Range(var, a, b, body) => {
        let (a, b) = (self.int(a)?, self.int(b)?);
        for n in a..b {
          self.set(*var, Value::Int(n));
          match self.pass(body)? {
            Flow::Next | Flow::Continue => {}
            Flow::Break => break,
            flow => return Ok(flow),
          }
        }
      }
      StmtKind::Each(index, var, e, body) => {
        for (i, item) in self.list(e)?.into_iter().enumerate() {
          self.set(*var, item);
          if let Some(index) = index {
            self.set(*index, Value::Int(i as i64));
          }
          match self.pass(body)? {
            Flow::Next | Flow::Continue => {}
            Flow::Break => break,
            flow => return Ok(flow),
          }
        }
      }
      StmtKind::EachMut(index, var, p, body) => {
        let r = self.place(p)?;
        for i in 0..self.items(&r)?.len() {
          let mut item = r.clone();
          item.path.push(i);
          self.refs[*var] = Some(item);
          if let Some(index) = index {
            self.set(*index, Value::Int(i as i64));
          }
          match self.pass(body)? {
            Flow::Next | Flow::Continue => {}
            Flow::Break => break,
            flow => return Ok(flow),
          }
        }
      }
      StmtKind::While {
        var,
        inclusive,
        end,
        step,
        body,
      } => loop {
        self.at = s.id;
        let r = self.refs[*var].clone().ok_or(Stop::Invalid)?;
        let Value::Int(n) = *self.at(&r)? else {
          return Err(Stop::Invalid);
        };
        let end = self.int(end)?;
        if n > end || (n == end && !inclusive) {
          break;
        }
        match self.pass(body)? {
          // A `continue` would skip the step, so the generator makes none.
          Flow::Next => {}
          Flow::Continue => return Err(Stop::Invalid),
          Flow::Break => break,
          flow => return Ok(flow),
        }
        let Value::Int(n) = self.at(&r)? else {
          return Err(Stop::Invalid);
        };
        *n = n.checked_add(*step).ok_or(Stop::Fuel)?;
      },
      StmtKind::Block(body) => return self.block(body),
      StmtKind::Break => return Ok(Flow::Break),
      StmtKind::Continue => return Ok(Flow::Continue),
      StmtKind::Return(e) => {
        let v = e.as_ref().map(|e| self.expr(e)).transpose()?;
        return Ok(Flow::Return(v));
      }
      StmtKind::Yield(e) => return Ok(Flow::Return(Some(self.expr(e)?))),
    }
    Ok(Flow::Next)
  }

  /// One pass of a loop.
  fn pass(&mut self, body: &[Stmt]) -> Res<Flow> {
    self.spend(1)?;
    self.block(body)
  }
}

fn vec_op(op: VecOp, items: &mut Vec<Value>, args: Vec<Value>) -> Res<()> {
  let mut args = args.into_iter();
  let mut next = || args.next().ok_or(Stop::Invalid);
  let int = |v: Value| match v {
    Value::Int(n) => Ok(n),
    _ => Err(Stop::Invalid),
  };
  // An index that can be up to `last`.
  let within = |i: i64, last: usize| match usize::try_from(i) {
    Ok(i) if i <= last => Ok(i),
    _ => Err(BOUNDS),
  };
  match op {
    VecOp::Push => items.push(next()?),
    VecOp::Append => {
      let Value::Vec(more) = next()? else {
        return Err(Stop::Invalid);
      };
      items.extend(more);
    }
    VecOp::Insert => {
      let i = within(int(next()?)?, items.len())?;
      items.insert(i, next()?);
    }
    VecOp::Overwrite => {
      let i = int(next()?)?;
      let Value::Vec(with) = next()? else {
        return Err(Stop::Invalid);
      };
      if with.len() > items.len() {
        return Err(BOUNDS);
      }
      let i = within(i, items.len() - with.len())?;
      for (to, v) in items[i..].iter_mut().zip(with) {
        *to = v;
      }
    }
    VecOp::Truncate => {
      let n = int(next()?)?;
      items.truncate(usize::try_from(n).map_err(|_| BOUNDS)?);
    }
    VecOp::Swap => {
      let (i, j) = (int(next()?)?, int(next()?)?);
      if items.is_empty() {
        return Err(BOUNDS);
      }
      let last = items.len() - 1;
      items.swap(within(i, last)?, within(j, last)?);
    }
    VecOp::Reverse => items.reverse(),
    VecOp::Sort => items.sort(),
    VecOp::Clear => items.clear(),
  }
  Ok(())
}
