//! What a program should do, worked out as simply as possible: every value
//! is copied whole each time it is read. The compiler shares, borrows, moves
//! and hoists instead, and none of that may show.

use std::collections::{BTreeMap, HashSet};

use crate::ast::*;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Value {
  Int(i64),
  Bool(bool),
  Str(Vec<u8>),
  Struct(Vec<Value>),
  Vec(Vec<Value>),
  Opt(Option<Box<Value>>),
  Map(BTreeMap<Value, Value>),
  /// The variant, and what it holds.
  Enum(usize, Vec<Value>),
}

/// How a program ends, after what it printed.
pub struct Outcome {
  pub out: String,
  /// The message, and the id of the statement that trapped.
  pub trap: Option<(&'static str, usize)>,
  /// How many of its statements ran, each counted once.
  pub ran: usize,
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
  path: Vec<Part>,
}

#[derive(Clone)]
enum Part {
  /// A field, an element, or what an enum or an `Option` holds.
  At(usize),
  Key(Value),
}

/// What the brackets of a place hold, worked out.
enum Bracket {
  Index(i64),
  Key(Value),
  KeyOr(Value, Value),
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
  /// The statements that have run.
  ran: HashSet<usize>,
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
    ran: HashSet::new(),
    at: 0,
  };
  let main = &program.funcs[program.funcs.len() - 1];
  match i.block(&main.body) {
    Ok(_) => Ok(Outcome {
      out: i.out,
      trap: None,
      ran: i.ran.len(),
    }),
    Err(Stop::Trap(why)) => Ok(Outcome {
      out: i.out,
      trap: Some((why, i.at)),
      ran: i.ran.len(),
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
    Value::Map(m) => m.iter().map(|(k, v)| size(k) + size(v)).sum(),
    Value::Enum(_, items) => items.iter().map(size).sum(),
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
    Value::Map(entries) => {
      out.push(b'[');
      for (i, (k, v)) in entries.iter().enumerate() {
        if i > 0 {
          out.extend(b", ");
        }
        text(k, out);
        out.extend(b": ");
        text(v, out);
      }
      out.push(b']');
    }
    Value::Enum(variant, items) => {
      out.extend(format!("V{variant}").bytes());
      if !items.is_empty() {
        out.push(b'(');
        list(items, out, b",");
        out.push(b')');
      }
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
const MISSING: Stop = Stop::Trap("missing key");
const BOUNDS: Stop = Stop::Trap("index out of bounds");

fn element(i: i64, items: &[Value]) -> Res<usize> {
  let i = usize::try_from(i).map_err(|_| BOUNDS)?;
  if i < items.len() { Ok(i) } else { Err(BOUNDS) }
}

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

  /// What a place has in brackets, worked out before anything that follows
  /// it.
  fn brackets(&mut self, p: &Place) -> Res<Vec<Bracket>> {
    let mut found = Vec::new();
    for s in &p.steps {
      match s {
        Step::Field(_) => {}
        Step::Index(e) => found.push(Bracket::Index(self.int(e)?)),
        Step::Key(k) => found.push(Bracket::Key(self.expr(k)?)),
        Step::KeyOr(k, e) => found.push(Bracket::KeyOr(self.expr(k)?, self.expr(e)?)),
      }
    }
    Ok(found)
  }

  /// Finds a place that is about to change, checking its indexes, and adding
  /// the fallback of a missing key.
  fn locate(&mut self, p: &Place, brackets: Vec<Bracket>) -> Res<Ref> {
    let mut r = self.refs[p.var].clone().ok_or(Stop::Invalid)?;
    let mut brackets = brackets.into_iter();
    for s in &p.steps {
      if let Step::Field(i) = s {
        r.path.push(Part::At(*i));
        continue;
      }
      let part = match (brackets.next(), self.at(&r)?) {
        (Some(Bracket::Index(i)), Value::Vec(items)) => Part::At(element(i, items)?),
        (Some(Bracket::Key(k)), Value::Map(m)) if m.contains_key(&k) => Part::Key(k),
        (Some(Bracket::Key(_)), Value::Map(_)) => return Err(MISSING),
        (Some(Bracket::KeyOr(k, fallback)), Value::Map(m)) => {
          m.entry(k.clone()).or_insert(fallback);
          Part::Key(k)
        }
        _ => return Err(Stop::Invalid),
      };
      r.path.push(part);
    }
    Ok(r)
  }

  fn place(&mut self, p: &Place) -> Res<Ref> {
    let brackets = self.brackets(p)?;
    self.locate(p, brackets)
  }

  /// A copy of what is at a place, which changes nothing.
  fn read(&mut self, p: &Place, brackets: &[Bracket]) -> Res<Value> {
    let r = self.refs[p.var].clone().ok_or(Stop::Invalid)?;
    let mut v: &Value = self.at(&r)?;
    let mut brackets = brackets.iter();
    for s in &p.steps {
      if let (Step::Field(i), Value::Struct(fields)) = (s, v) {
        v = fields.get(*i).ok_or(Stop::Invalid)?;
        continue;
      }
      v = match (brackets.next(), v) {
        (Some(Bracket::Index(i)), Value::Vec(items)) => &items[element(*i, items)?],
        (Some(Bracket::Key(k)), Value::Map(m)) => m.get(k).ok_or(MISSING)?,
        (Some(Bracket::KeyOr(k, fallback)), Value::Map(m)) => m.get(k).unwrap_or(fallback),
        _ => return Err(Stop::Invalid),
      };
    }
    let v = v.clone();
    self.spend(size(&v))?;
    Ok(v)
  }

  fn at(&mut self, r: &Ref) -> Res<&mut Value> {
    let mut v = self.slots[r.slot].as_mut().ok_or(Stop::Invalid)?;
    for part in &r.path {
      v = match (part, v) {
        (Part::At(i), Value::Struct(items) | Value::Vec(items) | Value::Enum(_, items)) => {
          items.get_mut(*i).ok_or(Stop::Invalid)?
        }
        (Part::At(_), Value::Opt(Some(v))) => v,
        (Part::Key(k), Value::Map(m)) => m.get_mut(k).ok_or(Stop::Invalid)?,
        _ => return Err(Stop::Invalid),
      };
    }
    Ok(v)
  }

  fn map(&mut self, e: &Expr) -> Res<BTreeMap<Value, Value>> {
    match self.expr(e)? {
      Value::Map(m) => Ok(m),
      _ => Err(Stop::Invalid),
    }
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
        let brackets = self.brackets(p)?;
        self.read(p, &brackets)?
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
      ExprKind::Len(a) => Value::Int(match self.expr(a)? {
        Value::Vec(items) => items.len(),
        Value::Str(s) => s.len(),
        Value::Map(m) => m.len(),
        _ => return Err(Stop::Invalid),
      } as i64),
      ExprKind::Map(entries) => {
        let mut m = BTreeMap::new();
        for (k, v) in entries {
          let k = self.expr(k)?;
          m.insert(k, self.expr(v)?);
        }
        Value::Map(m)
      }
      ExprKind::Get(a, k) => {
        let (mut m, k) = (self.map(a)?, self.expr(k)?);
        Value::Opt(m.remove(&k).map(Box::new))
      }
      ExprKind::Has(a, k) => {
        let (m, k) = (self.map(a)?, self.expr(k)?);
        Value::Bool(m.contains_key(&k))
      }
      ExprKind::Enum(variant, items) => Value::Enum(*variant, self.all(items)?),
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
      Mut(Vec<Bracket>),
    }
    let mut ready = Vec::new();
    for a in args {
      ready.push(match a {
        Arg::Value(e) => Ready::Value(self.expr(e)?),
        Arg::Mut(p) => Ready::Mut(self.brackets(p)?),
      });
    }
    let func = &self.program.funcs[f];
    // A `mut` argument is found before any parameter is set.
    let mut refs = Vec::new();
    for ((arg, ready), (param, _)) in args.iter().zip(ready).zip(&func.params) {
      match (arg, ready) {
        (Arg::Mut(p), Ready::Mut(brackets)) => refs.push((*param, self.locate(p, brackets)?)),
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
    self.ran.insert(s.id);
    self.spend(1)?;
    match &s.kind {
      StmtKind::Let { var, init, .. } => {
        let v = self.expr(init)?;
        self.set(*var, v);
      }
      StmtKind::Take { var, place, at } => {
        let brackets = self.brackets(place)?;
        let at = at.as_ref().map(|e| self.expr(e)).transpose()?;
        let r = self.locate(place, brackets)?;
        let v = match (self.at(&r)?, at) {
          (Value::Map(m), Some(k)) => Value::Opt(m.remove(&k).map(Box::new)),
          (Value::Vec(items), None) => Value::Opt(items.pop().map(Box::new)),
          (Value::Vec(items), Some(Value::Int(i))) => items.remove(element(i, items)?),
          _ => return Err(Stop::Invalid),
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
        let mut brackets = self.brackets(p)?;
        let v = self.expr(e)?;
        // `m[key] = v` adds the key.
        if let Some(Step::Key(_)) = p.steps.last() {
          let Some(Bracket::Key(k)) = brackets.pop() else {
            return Err(Stop::Invalid);
          };
          let mut of = p.clone();
          of.steps.pop();
          let r = self.locate(&of, brackets)?;
          let Value::Map(m) = self.at(&r)? else {
            return Err(Stop::Invalid);
          };
          m.insert(k, v);
        } else {
          let r = self.locate(p, brackets)?;
          *self.at(&r)? = v;
        }
      }
      StmtKind::Assign(p, Some(op), e) => {
        // `p = p op e`: a missing key gets its fallback only at the end.
        let brackets = self.brackets(p)?;
        let old = self.read(p, &brackets)?;
        let v = self.expr(e)?;
        let new = self.binary(*op, &e.ty, old, v)?;
        let r = self.locate(p, brackets)?;
        *self.at(&r)? = new;
      }
      StmtKind::Vec(op, p, args) => {
        let brackets = self.brackets(p)?;
        let args = self.all(args)?;
        self.spend(args.iter().map(size).sum())?;
        let r = self.locate(p, brackets)?;
        match (op, self.at(&r)?) {
          (VecOp::Clear, Value::Map(m)) => m.clear(),
          _ => vec_op(*op, self.items(&r)?, args)?,
        }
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
        r.path.push(Part::At(0));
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
          item.path.push(Part::At(i));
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
      StmtKind::Keys(var, e) => {
        let keys = self.map(e)?.into_keys().collect();
        self.set(*var, Value::Vec(keys));
      }
      StmtKind::EachMap(key, value, e, body) => {
        for (k, v) in self.map(e)? {
          self.set(*key, k);
          self.set(*value, v);
          // The body does not leave the loop, which would show its order.
          self.pass(body)?;
        }
      }
      StmtKind::EachMapMut(key, value, p, body) => {
        let r = self.place(p)?;
        let Value::Map(m) = self.at(&r)? else {
          return Err(Stop::Invalid);
        };
        for k in m.keys().cloned().collect::<Vec<_>>() {
          let mut item = r.clone();
          item.path.push(Part::Key(k.clone()));
          self.refs[*value] = Some(item);
          self.set(*key, k);
          self.pass(body)?;
        }
      }
      StmtKind::Match(e, arms, other) => {
        let Value::Enum(variant, items) = self.expr(e)? else {
          return Err(Stop::Invalid);
        };
        let Some(arm) = arms.iter().find(|a| a.variant == variant) else {
          return self.block(other.as_ref().ok_or(Stop::Invalid)?);
        };
        for (var, v) in arm.vars.iter().zip(items) {
          if let Some(var) = var {
            self.set(*var, v);
          }
        }
        return self.block(&arm.body);
      }
      StmtKind::MatchMut(p, arms, other) => {
        let r = self.place(p)?;
        let Value::Enum(variant, _) = *self.at(&r)? else {
          return Err(Stop::Invalid);
        };
        let Some(arm) = arms.iter().find(|a| a.variant == variant) else {
          return self.block(other.as_ref().ok_or(Stop::Invalid)?);
        };
        for (i, var) in arm.vars.iter().enumerate() {
          if let Some(var) = var {
            let mut item = r.clone();
            item.path.push(Part::At(i));
            self.refs[*var] = Some(item);
          }
        }
        return self.block(&arm.body);
      }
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
