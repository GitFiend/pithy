//! What a program should do, worked out as simply as possible: every value
//! is copied whole each time it is read. The compiler shares, borrows, moves
//! and hoists instead, and none of that may show. Only the box of a `Shared`
//! is one for all who have its handle.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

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
  /// The number of a box.
  Shared(usize),
  /// A closure: which one in the program, and the variables it captured.
  Fn(usize, Vec<Held>),
  /// A closure of this type that only gives its simplest value.
  Plain(Ty),
}

/// What a variable is given when a closure or a call starts.
type Held = (Var, Captured);

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Captured {
  Copy(Value),
  /// In a closure that is lent, the variable itself.
  Itself(Ref),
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
  /// It runs too long, makes too much, or does what no program should: make
  /// a ring of boxes, which is never freed, or print a locked box, which
  /// traps at a line that is not the statement's.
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

/// A value, or a part of one: where it is, and the way to it.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Ref {
  root: Root,
  path: Vec<Part>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Root {
  /// The value of a variable.
  Slot(usize),
  Box(usize),
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Part {
  /// A field, an element, or what an enum or an `Option` holds.
  At(usize),
  Key(Value),
}

/// An argument, worked out.
enum Ready<'a> {
  Value(Value),
  Mut(Found<'a>),
}

/// What the brackets of a place hold, worked out.
enum Bracket {
  Index(i64),
  Key(Value),
  KeyOr(Value, Value),
}

/// A place whose brackets are worked out and whose handles are read. What a
/// statement does after that can change what is there, but not where it is.
struct Found<'a> {
  /// The box that holds it, if it is in one.
  inside: Option<usize>,
  var: Var,
  /// The steps from there.
  steps: &'a [Step],
  brackets: Vec<Bracket>,
}

struct Interp<'a> {
  program: &'a Program,
  /// The values of the variables of all the calls that are running, each
  /// with whose it is.
  slots: Vec<(Var, Value)>,
  /// What each variable stands for in the call that is running: a slot of
  /// its own, or for a `mut` one what it borrows.
  refs: Vec<Option<Ref>>,
  /// The values of the `Shared` boxes. None is ever freed.
  boxes: Vec<Value>,
  /// How many `mut` borrows each box has.
  locks: Vec<usize>,
  /// The boxes the statement may have changed.
  changed: Vec<usize>,
  /// The closures that have been made, and the names in them.
  closures: Vec<(&'a Expr, Rc<Names>)>,
  closure_ids: HashMap<*const Expr, usize>,
  /// The names in each function that has been called.
  names: HashMap<usize, Rc<Names>>,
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
    slots: Vec::new(),
    refs: vec![None; program.vars.len()],
    boxes: Vec::new(),
    locks: Vec::new(),
    changed: Vec::new(),
    closures: Vec::new(),
    closure_ids: HashMap::new(),
    names: HashMap::new(),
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
    Value::Shared(_) | Value::Plain(_) => 0,
    Value::Fn(_, captured) => (captured.iter())
      .map(|(_, c)| match c {
        Captured::Copy(v) => size(v),
        Captured::Itself(_) => 1,
      })
      .sum(),
  }
}

/// Adds the boxes that a value has handles to.
fn handles(v: &Value, out: &mut Vec<usize>) {
  match v {
    Value::Int(_) | Value::Bool(_) | Value::Str(_) | Value::Opt(None) | Value::Plain(_) => {}
    Value::Struct(items) | Value::Vec(items) | Value::Enum(_, items) => {
      items.iter().for_each(|v| handles(v, out));
    }
    Value::Opt(Some(v)) => handles(v, out),
    Value::Map(m) => m.values().for_each(|v| handles(v, out)),
    Value::Shared(b) => out.push(*b),
    Value::Fn(_, captured) => {
      for (_, c) in captured {
        if let Captured::Copy(v) = c {
          handles(v, out);
        }
      }
    }
  }
}

const OVERFLOW: Stop = Stop::Trap("integer overflow");
const MISSING: Stop = Stop::Trap("missing key");
const BOUNDS: Stop = Stop::Trap("index out of bounds");
const CONFLICT: Stop = Stop::Trap("borrow conflict");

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

impl<'a> Interp<'a> {
  fn spend(&mut self, n: usize) -> Res<()> {
    self.fuel = self.fuel.checked_sub(n).ok_or(Stop::Fuel)?;
    Ok(())
  }

  /// Gives a variable of the call that is running a value of its own.
  fn set(&mut self, var: Var, value: Value) {
    if let Some(Ref {
      root: Root::Slot(slot),
      path,
    }) = &self.refs[var]
      && path.is_empty()
      && self.slots[*slot].0 == var
    {
      self.slots[*slot].1 = value;
      return;
    }
    self.refs[var] = Some(Ref {
      root: Root::Slot(self.slots.len()),
      path: Vec::new(),
    });
    self.slots.push((var, value));
  }

  fn text(&mut self, v: &Value, out: &mut Vec<u8>) -> Res<()> {
    self.spend(1)?;
    match v {
      Value::Int(n) => out.extend(n.to_string().bytes()),
      Value::Bool(b) => out.extend(b.to_string().bytes()),
      Value::Str(s) => out.extend(s),
      Value::Struct(fields) => {
        out.push(b'{');
        self.texts(fields, b",", out)?;
        out.push(b'}');
      }
      Value::Vec(items) => {
        out.push(b'[');
        self.texts(items, b", ", out)?;
        out.push(b']');
      }
      Value::Map(entries) => {
        out.push(b'[');
        for (i, (k, v)) in entries.iter().enumerate() {
          if i > 0 {
            out.extend(b", ");
          }
          self.text(k, out)?;
          out.extend(b": ");
          self.text(v, out)?;
        }
        out.push(b']');
      }
      Value::Enum(variant, items) => {
        out.extend(format!("V{variant}").bytes());
        if !items.is_empty() {
          out.push(b'(');
          self.texts(items, b",", out)?;
          out.push(b')');
        }
      }
      Value::Opt(None) => out.extend(b"Option.None"),
      Value::Opt(Some(v)) => {
        out.extend(b"Option.Some(");
        self.text(v, out)?;
        out.push(b')');
      }
      Value::Shared(b) if self.locks[*b] > 0 => return Err(Stop::Fuel),
      Value::Shared(b) => {
        let v = self.boxes[*b].clone();
        self.text(&v, out)?;
      }
      Value::Fn(..) | Value::Plain(_) => out.extend(b"fn"),
    }
    Ok(())
  }

  fn texts(&mut self, items: &[Value], between: &[u8], out: &mut Vec<u8>) -> Res<()> {
    for (i, v) in items.iter().enumerate() {
      if i > 0 {
        out.extend(between);
      }
      self.text(v, out)?;
    }
    Ok(())
  }

  /// Works out where a place is, up to the last box on the way.
  fn find(&mut self, p: &'a Place) -> Res<Found<'a>> {
    let mut found = Found {
      inside: None,
      var: p.var,
      steps: &[],
      brackets: Vec::new(),
    };
    let mut start = 0;
    for (i, s) in p.steps.iter().enumerate() {
      let bracket = match s {
        Step::Field(_) => continue,
        Step::Value => {
          found.steps = &p.steps[start..i];
          let Value::Shared(b) = self.read(&found)? else {
            return Err(Stop::Invalid);
          };
          found.inside = Some(b);
          found.brackets.clear();
          start = i + 1;
          continue;
        }
        Step::Index(e) => Bracket::Index(self.int(e)?),
        Step::Key(k) => Bracket::Key(self.expr(k)?),
        Step::KeyOr(k, e) => Bracket::KeyOr(self.expr(k)?, self.expr(e)?),
      };
      found.brackets.push(bracket);
    }
    found.steps = &p.steps[start..];
    Ok(found)
  }

  /// Where the steps of a found place start from.
  fn base(&self, f: &Found) -> Res<Ref> {
    match f.inside {
      Some(b) if self.locks[b] > 0 => Err(CONFLICT),
      Some(b) => Ok(Ref {
        root: Root::Box(b),
        path: Vec::new(),
      }),
      None => self.refs[f.var].clone().ok_or(Stop::Invalid),
    }
  }

  /// The place itself, which is about to change: checks its indexes, and
  /// adds the fallback of a missing key.
  fn locate(&mut self, f: Found) -> Res<Ref> {
    let mut r = self.base(&f)?;
    if let Root::Box(b) = r.root {
      self.changed.push(b);
    }
    let mut brackets = f.brackets.into_iter();
    for s in f.steps {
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

  /// Borrows a found place with `mut`: a box it is in stays locked until
  /// `unlock`.
  fn borrow(&mut self, f: Found) -> Res<(Ref, Option<usize>)> {
    let inside = f.inside;
    let r = self.locate(f)?;
    if let Some(b) = inside {
      self.locks[b] += 1;
    }
    Ok((r, inside))
  }

  fn unlock(&mut self, inside: Option<usize>) {
    if let Some(b) = inside {
      self.locks[b] -= 1;
    }
  }

  /// A copy of what is at a found place, which changes nothing.
  fn read(&mut self, f: &Found) -> Res<Value> {
    let r = self.base(f)?;
    let mut v: &Value = self.at(&r)?;
    let mut brackets = f.brackets.iter();
    for s in f.steps {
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
    let mut v = match r.root {
      Root::Slot(i) => &mut self.slots.get_mut(i).ok_or(Stop::Invalid)?.1,
      Root::Box(i) => &mut self.boxes[i],
    };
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

  /// Whether a box has a way back to itself.
  fn in_ring(&self, start: usize) -> bool {
    let (mut seen, mut todo) = (HashSet::new(), vec![start]);
    while let Some(b) = todo.pop() {
      let mut next = Vec::new();
      handles(&self.boxes[b], &mut next);
      if next.contains(&start) {
        return true;
      }
      todo.extend(next.into_iter().filter(|b| seen.insert(*b)));
    }
    false
  }

  fn map(&mut self, e: &'a Expr) -> Res<BTreeMap<Value, Value>> {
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

  fn int(&mut self, e: &'a Expr) -> Res<i64> {
    match self.expr(e)? {
      Value::Int(n) => Ok(n),
      _ => Err(Stop::Invalid),
    }
  }

  fn bool(&mut self, e: &'a Expr) -> Res<bool> {
    match self.expr(e)? {
      Value::Bool(b) => Ok(b),
      _ => Err(Stop::Invalid),
    }
  }

  fn list(&mut self, e: &'a Expr) -> Res<Vec<Value>> {
    match self.expr(e)? {
      Value::Vec(items) => Ok(items),
      Value::Str(s) => Ok(s.into_iter().map(|b| Value::Int(b as i64)).collect()),
      _ => Err(Stop::Invalid),
    }
  }

  fn expr(&mut self, e: &'a Expr) -> Res<Value> {
    self.spend(1)?;
    Ok(match &e.kind {
      ExprKind::Int(n) => Value::Int(*n),
      ExprKind::Bool(b) => Value::Bool(*b),
      ExprKind::Str(s) => Value::Str(s.clone().into_bytes()),
      ExprKind::Place(p) => {
        let found = self.find(p)?;
        self.read(&found)?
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
        self.text(&v, &mut s)?;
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
      ExprKind::Call(f, args) => self.call(*f, args)?,
      ExprKind::Shared(a) => {
        let v = self.expr(a)?;
        self.boxes.push(v);
        self.locks.push(0);
        Value::Shared(self.boxes.len() - 1)
      }
      ExprKind::Fn(..) => self.closure(e, false)?,
      ExprKind::Plain => Value::Plain(e.ty.clone()),
      ExprKind::CallFn(p, args) => {
        let found = self.find(p)?;
        match self.read(&found)? {
          Value::Fn(id, captured) => {
            let (made, names) = self.closures[id].clone();
            let (ExprKind::Fn(params, body), Ty::Fn(_, ret)) = (&made.kind, &made.ty) else {
              return Err(Stop::Invalid);
            };
            let ready = self.args(args, |_| false)?;
            self.enter(&names, params, ready, captured, body, ret.is_some())?
          }
          Value::Plain(Ty::Fn(params, ret)) => {
            // The arguments still have to be there.
            let ready = self.args(args, |_| false)?;
            let params: Vec<(Var, bool)> = params.iter().map(|(_, m)| (0, *m)).collect();
            let (refs, locked) = self.lend(&params, ready)?;
            drop(refs);
            locked.into_iter().for_each(|b| self.unlock(Some(b)));
            ret.map_or(Value::Bool(false), |t| self.simplest(&t))
          }
          _ => return Err(Stop::Invalid),
        }
      }
    })
  }

  /// As `Program::simplest`.
  fn simplest(&mut self, ty: &Ty) -> Value {
    match ty {
      Ty::Int(_) => Value::Int(0),
      Ty::Bool => Value::Bool(false),
      Ty::Str => Value::Str(vec![]),
      Ty::Struct(s) => {
        let program = self.program;
        Value::Struct(
          program.structs[*s]
            .iter()
            .map(|t| self.simplest(t))
            .collect(),
        )
      }
      Ty::Vec(_) => Value::Vec(vec![]),
      Ty::Opt(_) => Value::Opt(None),
      Ty::Map(..) => Value::Map(BTreeMap::new()),
      Ty::Enum(_) => Value::Enum(0, vec![]),
      Ty::Shared(t) => {
        let v = self.simplest(t);
        self.boxes.push(v);
        self.locks.push(0);
        Value::Shared(self.boxes.len() - 1)
      }
      Ty::Fn(..) => Value::Plain(ty.clone()),
    }
  }

  /// The value of a closure, which is `lent` where it is written as the
  /// argument for a plain `fn(...)` parameter.
  fn closure(&mut self, e: &'a Expr, lent: bool) -> Res<Value> {
    let ExprKind::Fn(params, body) = &e.kind else {
      return Err(Stop::Invalid);
    };
    let closures = &mut self.closures;
    let id = *self.closure_ids.entry(e).or_insert_with(|| {
      closures.push((e, Rc::new(names(params, body))));
      closures.len() - 1
    });
    let mut captured = Vec::new();
    for &var in &self.closures[id].1.clone().outer {
      let r = self.refs[var].clone().ok_or(Stop::Invalid)?;
      let held = match lent {
        true => Captured::Itself(r),
        false => Captured::Copy(self.at(&r)?.clone()),
      };
      captured.push((var, held));
    }
    let v = Value::Fn(id, captured);
    self.spend(size(&v))?;
    Ok(v)
  }

  fn all(&mut self, items: &'a [Expr]) -> Res<Vec<Value>> {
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

  /// Works out arguments, from left to right. `lent` says which parameters
  /// are lent a closure.
  fn args(&mut self, args: &'a [Arg], lent: impl Fn(usize) -> bool) -> Res<Vec<Ready<'a>>> {
    let mut ready = Vec::new();
    for (i, a) in args.iter().enumerate() {
      ready.push(match a {
        Arg::Value(e) if lent(i) && matches!(e.kind, ExprKind::Fn(..)) => {
          Ready::Value(self.closure(e, true)?)
        }
        Arg::Value(e) => Ready::Value(self.expr(e)?),
        Arg::Mut(p) => Ready::Mut(self.find(p)?),
      });
    }
    Ok(ready)
  }

  /// Borrows the `mut` arguments, and gives what each parameter is, with the
  /// boxes that are locked for the call.
  fn lend(&mut self, params: &[(Var, bool)], ready: Vec<Ready>) -> Res<(Vec<Held>, Vec<usize>)> {
    let (mut given, mut locked) = (Vec::new(), Vec::new());
    for (ready, (param, _)) in ready.into_iter().zip(params) {
      given.push((
        *param,
        match ready {
          Ready::Value(v) => Captured::Copy(v),
          Ready::Mut(found) => {
            let (r, inside) = self.borrow(found)?;
            locked.extend(inside);
            Captured::Itself(r)
          }
        },
      ));
    }
    Ok((given, locked))
  }

  fn call(&mut self, f: usize, args: &'a [Arg]) -> Res<Value> {
    let program = self.program;
    let func = &program.funcs[f];
    let ready = self.args(args, |i| program.lent.contains(&func.params[i].0))?;
    let names = self.names.entry(f);
    let names = names.or_insert_with(|| Rc::new(names_of(func))).clone();
    let returns = func.ret.is_some();
    self.enter(&names, &func.params, ready, vec![], &func.body, returns)
  }

  /// Runs a body with variables of its own. The same body can be running
  /// already, as what it calls can call it.
  fn enter(
    &mut self,
    names: &Names,
    params: &[(Var, bool)],
    ready: Vec<Ready>,
    captured: Vec<Held>,
    body: &'a Block,
    returns: bool,
  ) -> Res<Value> {
    let (given, locked) = self.lend(params, ready)?;
    let vars: Vec<Var> = names.own.iter().chain(&names.outer).copied().collect();
    let before: Vec<Option<Ref>> = vars.iter().map(|v| self.refs[*v].take()).collect();
    let (slots, at) = (self.slots.len(), self.at);
    for (var, held) in captured.into_iter().chain(given) {
      match held {
        Captured::Copy(v) => self.set(var, v),
        Captured::Itself(r) => self.refs[var] = Some(r),
      }
    }
    let flow = self.block(body)?;
    self.at = at;
    self.slots.truncate(slots);
    for (var, r) in vars.into_iter().zip(before) {
      self.refs[var] = r;
    }
    locked.into_iter().for_each(|b| self.unlock(Some(b)));
    match flow {
      Flow::Return(Some(v)) => Ok(v),
      _ if !returns => Ok(Value::Bool(false)),
      _ => Err(Stop::Invalid),
    }
  }

  fn block(&mut self, block: &'a [Stmt]) -> Res<Flow> {
    for s in block {
      match self.stmt(s)? {
        Flow::Next => {}
        flow => return Ok(flow),
      }
    }
    Ok(Flow::Next)
  }

  fn stmt(&mut self, s: &'a Stmt) -> Res<Flow> {
    let flow = self.run_stmt(s)?;
    // Before the program can go round it.
    for b in std::mem::take(&mut self.changed) {
      if self.in_ring(b) {
        self.at = s.id;
        return Err(Stop::Fuel);
      }
    }
    Ok(flow)
  }

  fn run_stmt(&mut self, s: &'a Stmt) -> Res<Flow> {
    self.at = s.id;
    self.ran.insert(s.id);
    self.spend(1)?;
    match &s.kind {
      StmtKind::Let { var, init, .. } => {
        let v = self.expr(init)?;
        self.set(*var, v);
      }
      StmtKind::Take { var, place, at } => {
        let found = self.find(place)?;
        let at = at.as_ref().map(|e| self.expr(e)).transpose()?;
        let r = self.locate(found)?;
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
        self.text(&v, &mut line)?;
        self.out += &String::from_utf8(line).map_err(|_| Stop::Invalid)?;
        self.out.push('\n');
        if self.out.len() > LONGEST_OUTPUT {
          return Err(Stop::Fuel);
        }
      }
      StmtKind::Assign(p, None, e) => {
        let mut found = self.find(p)?;
        let v = self.expr(e)?;
        // `m[key] = v` adds the key.
        if let Some(Step::Key(_)) = p.steps.last() {
          let Some(Bracket::Key(k)) = found.brackets.pop() else {
            return Err(Stop::Invalid);
          };
          found.steps = &found.steps[..found.steps.len() - 1];
          let r = self.locate(found)?;
          let Value::Map(m) = self.at(&r)? else {
            return Err(Stop::Invalid);
          };
          m.insert(k, v);
        } else {
          let r = self.locate(found)?;
          *self.at(&r)? = v;
        }
      }
      StmtKind::Assign(p, Some(op), e) => {
        // `p = p op e`: a missing key gets its fallback only at the end.
        let found = self.find(p)?;
        let old = self.read(&found)?;
        let v = self.expr(e)?;
        let new = self.binary(*op, &e.ty, old, v)?;
        let r = self.locate(found)?;
        *self.at(&r)? = new;
      }
      StmtKind::Vec(op, p, args) => {
        let found = self.find(p)?;
        let args = self.all(args)?;
        self.spend(args.iter().map(size).sum())?;
        let r = self.locate(found)?;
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
        let found = self.find(p)?;
        let (mut r, inside) = self.borrow(found)?;
        let flow = if let Value::Opt(None) = self.at(&r)? {
          self.block(b)?
        } else {
          r.path.push(Part::At(0));
          self.refs[*var] = Some(r);
          self.block(a)?
        };
        self.unlock(inside);
        return Ok(flow);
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
        let found = self.find(p)?;
        let (r, inside) = self.borrow(found)?;
        let mut left = Flow::Next;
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
            flow => {
              left = flow;
              break;
            }
          }
        }
        self.unlock(inside);
        return Ok(left);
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
        let found = self.find(p)?;
        let (r, inside) = self.borrow(found)?;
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
        self.unlock(inside);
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
        let found = self.find(p)?;
        let (r, mut inside) = self.borrow(found)?;
        // With no name for what is in the box, nothing holds it.
        if !arms.iter().any(|a| a.vars.iter().any(Option::is_some)) {
          self.unlock(inside.take());
        }
        let Value::Enum(variant, _) = *self.at(&r)? else {
          return Err(Stop::Invalid);
        };
        let Some(arm) = arms.iter().find(|a| a.variant == variant) else {
          let flow = self.block(other.as_ref().ok_or(Stop::Invalid)?)?;
          self.unlock(inside);
          return Ok(flow);
        };
        for (i, var) in arm.vars.iter().enumerate() {
          if let Some(var) = var {
            let mut item = r.clone();
            item.path.push(Part::At(i));
            self.refs[*var] = Some(item);
          }
        }
        let flow = self.block(&arm.body)?;
        self.unlock(inside);
        return Ok(flow);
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
  fn pass(&mut self, body: &'a [Stmt]) -> Res<Flow> {
    self.spend(1)?;
    self.block(body)
  }
}

fn names_of(func: &Func) -> Names {
  names(&func.params, &func.body)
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
