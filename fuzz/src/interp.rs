//! What a program should do, worked out as simply as possible: every value
//! is copied whole each time it is read. The compiler shares, borrows, moves
//! and hoists instead, and none of that may show. Only the box of a `Shared`
//! is one for all who have its handle. A global is in a box too, as the same
//! rules hold for it: a `mut` borrow locks it, and no closure copies it.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use crate::ast::*;

/// A float and its type. `==` is that of floats, so a `NaN` is not equal to
/// itself, nor is a value that has one inside.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Float(f64, FloatTy);

// Only for the types around it: nothing sorts floats, or has one as a key.
impl Eq for Float {}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Value {
  Int(i64),
  Float(Float),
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
  Weak(usize),
  /// A closure: which one in the program, the variables it captured, and what
  /// a `T: Int` was where it was made.
  Fn(usize, Vec<Held>, Option<(usize, IntTy)>),
  /// A closure of this type that only gives its simplest value, and the
  /// values it has for type parameters, by their variables.
  Plain(Ty, Vec<(Var, Value)>),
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
  /// Whether it trapped as a number did not fit a type other than `i64`.
  pub narrow: bool,
  /// Whether it looped over a `Map` that has an order.
  pub ordered: bool,
  /// How many of its statements ran, each counted once.
  pub ran: usize,
  pub drops: Vec<Dropped>,
}

/// A value with a `drop`. The compiler may let go of a variable at its last
/// use or at the end of its block, so what is known is a window for the
/// `drop`, counted in the lines printed before it by the rest.
#[derive(PartialEq)]
pub struct Dropped {
  /// What it prints.
  pub text: String,
  /// Since the last use of anything that keeps it.
  pub from: usize,
  /// Until everything that could keep it is gone. `None` when it never is,
  /// as the program trapped.
  pub to: Option<usize>,
}

/// A box with a value that has a `drop`.
struct Resource {
  in_box: usize,
  id: usize,
  of: usize,
  from: usize,
  to: Option<usize>,
}

/// An `upgrade` that gave a handle because variables kept the box. One of
/// them must be used again: if none is, the compiler can have let go of it.
struct Upgraded {
  at: usize,
  in_box: usize,
  keepers: Vec<usize>,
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
  /// Takes the keys of each `Map` from the last to the first.
  backwards: bool,
  ordered: bool,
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
  /// What the statements that are running have worked out, as far as it has
  /// handles: it can last until they end.
  temps: Vec<Value>,
  resources: Vec<Resource>,
  upgraded: Vec<Upgraded>,
  /// The boxes whose values are lent to the calls that are running. Such a
  /// value is not dropped before its call ends.
  viewed: Vec<usize>,
  /// The boxes whose values have a `let` in the blocks that are running. Each
  /// is kept until its block ends.
  held: Vec<usize>,
  /// The boxes of the globals, which last until `main` returns.
  globals: Vec<usize>,
  /// How many lines are printed.
  lines: usize,
  /// The boxes the statement may have changed.
  changed: Vec<usize>,
  /// The closures that have been made, and the names in them.
  closures: Vec<(&'a Expr, Rc<Names>)>,
  closure_ids: HashMap<*const Expr, usize>,
  /// The names in each function that has been called.
  names: HashMap<usize, Rc<Names>>,
  out: String,
  fuel: usize,
  /// How many values were gone through to find boxes, which is paid for with
  /// the next `spend`.
  owed: Cell<usize>,
  /// The `T: Int` of the function that is running, and what it is now.
  int: Option<(usize, IntTy)>,
  /// Whether a number did not fit a type other than `i64`.
  narrow: bool,
  /// How many calls are running.
  calls: usize,
  /// The statements that have run.
  ran: HashSet<usize>,
  at: usize,
}

const FUEL: usize = 300_000;
/// Far more than the generator means to nest. Without an end, a closure in a
/// global that calls itself would use up the fuzzer's own stack.
const DEEPEST: usize = 30;
const LONGEST_OUTPUT: usize = 100_000;
/// More values with a `drop` than this take long to follow, and show nothing
/// that these do not.
const MOST_RESOURCES: usize = 60;

pub fn run(program: &Program) -> Result<Outcome, Failed> {
  run_in(program, false)
}

/// Whether what a program does depends on the order of a `Map`, which is not
/// specified. `outcome` is that of `run`, which takes the keys in order.
pub fn shows_order(program: &Program, outcome: &Outcome) -> bool {
  outcome.ordered
    && !run_in(program, true).is_ok_and(|other| {
      other.out == outcome.out && other.trap == outcome.trap && other.drops == outcome.drops
    })
}

fn run_in(program: &Program, backwards: bool) -> Result<Outcome, Failed> {
  let mut i = Interp {
    program,
    backwards,
    ordered: false,
    slots: Vec::new(),
    refs: vec![None; program.vars.len()],
    boxes: Vec::new(),
    locks: Vec::new(),
    temps: Vec::new(),
    resources: Vec::new(),
    upgraded: Vec::new(),
    viewed: Vec::new(),
    held: Vec::new(),
    globals: Vec::new(),
    lines: 0,
    changed: Vec::new(),
    closures: Vec::new(),
    closure_ids: HashMap::new(),
    names: HashMap::new(),
    out: String::new(),
    fuel: FUEL,
    owed: Cell::new(0),
    int: None,
    narrow: false,
    calls: 0,
    ran: HashSet::new(),
    at: 0,
  };
  for (var, first) in &program.globals {
    let v = i.expr(first).map_err(|stop| Failed { stop, at: 0 })?;
    i.boxes.push(v);
    i.locks.push(0);
    i.refs[*var] = Some(Ref {
      root: Root::Box(i.boxes.len() - 1),
      path: Vec::new(),
    });
    i.globals.push(i.boxes.len() - 1);
  }
  i.temps.clear();
  let main = &program.funcs[program.funcs.len() - 1];
  let trap = match i.block(&main.body) {
    Ok(_) => None,
    Err(Stop::Trap(why)) => Some((why, i.at)),
    Err(stop) => return Err(Failed { stop, at: i.at }),
  };
  if let Some(unsure) = i.upgraded.first() {
    return Err(Failed {
      stop: Stop::Fuel,
      at: unsure.at,
    });
  }
  let end = trap.is_none().then_some(i.lines);
  let drops = i.dropped(end).map_err(|stop| Failed { stop, at: i.at })?;
  Ok(Outcome {
    out: i.out,
    trap,
    narrow: i.narrow,
    ordered: i.ordered,
    ran: i.ran.len(),
    drops,
  })
}

fn size(v: &Value) -> usize {
  1 + match v {
    Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Opt(None) => 0,
    Value::Str(s) => s.len() / 8,
    Value::Struct(items) | Value::Vec(items) => items.iter().map(size).sum(),
    Value::Opt(Some(v)) => size(v),
    Value::Map(m) => m.iter().map(|(k, v)| size(k) + size(v)).sum(),
    Value::Enum(_, items) => items.iter().map(size).sum(),
    Value::Shared(_) | Value::Weak(_) => 0,
    Value::Plain(_, held) => held.iter().map(|(_, v)| size(v)).sum(),
    Value::Fn(_, captured, _) => (captured.iter())
      .map(|(_, c)| match c {
        Captured::Copy(v) => size(v),
        Captured::Itself(_) => 1,
      })
      .sum(),
  }
}

/// Adds the boxes that a value has handles to, and gives how many values it
/// went through.
fn handles(v: &Value, out: &mut Vec<usize>) -> usize {
  1 + match v {
    Value::Int(_)
    | Value::Float(_)
    | Value::Bool(_)
    | Value::Str(_)
    | Value::Opt(None)
    | Value::Weak(_) => 0,
    Value::Plain(_, held) => held.iter().map(|(_, v)| handles(v, out)).sum(),
    Value::Struct(items) | Value::Vec(items) | Value::Enum(_, items) => {
      items.iter().map(|v| handles(v, out)).sum()
    }
    Value::Opt(Some(v)) => handles(v, out),
    Value::Map(m) => m.values().map(|v| handles(v, out)).sum(),
    Value::Shared(b) => {
      out.push(*b);
      0
    }
    Value::Fn(_, captured, _) => (captured.iter())
      .map(|(_, c)| match c {
        Captured::Copy(v) => handles(v, out),
        Captured::Itself(_) => 1,
      })
      .sum(),
  }
}

const OVERFLOW: Stop = Stop::Trap("integer overflow");
impl PartialOrd for Float {
  fn partial_cmp(&self, other: &Float) -> Option<std::cmp::Ordering> {
    Some(self.cmp(other))
  }
}

impl Ord for Float {
  fn cmp(&self, other: &Float) -> std::cmp::Ordering {
    self.0.total_cmp(&other.0)
  }
}

/// The shortest text that reads back as the same float of its type. One that
/// is not whole has an exponent if it is below 0.0001, and one that is whole
/// has it from 1e17.
fn float_text(x: f64, t: FloatTy) -> String {
  if x.is_nan() {
    return "nan".to_string();
  }
  if x.is_infinite() {
    return if x > 0.0 { "inf" } else { "-inf" }.to_string();
  }
  let same = |s: &String| match t {
    FloatTy::F32 => s.parse() == Ok(x.abs() as f32),
    FloatTy::F64 => s.parse() == Ok(x.abs()),
  };
  let text = (0..17).map(|p| format!("{:.p$e}", x.abs())).find(same);
  let text = text.expect("17 digits are enough for any float");
  let (digits, exponent) = text.split_once('e').expect("it has an exponent");
  let digits = digits.replace('.', "");
  let digits = match digits.trim_end_matches('0') {
    "" => "0",
    some => some,
  };
  let e: i32 = exponent.parse().expect("it is a number");
  let n = digits.len() as i32;
  let sign = if x.is_sign_negative() { "-" } else { "" };
  let text = if !(-4..17).contains(&e) {
    let (first, rest) = digits.split_at(1);
    let dot = if rest.is_empty() { "" } else { "." };
    let sign = if e < 0 { '-' } else { '+' };
    format!("{first}{dot}{rest}e{sign}{:02}", e.abs())
  } else if e < 0 {
    format!("0.{}{digits}", "0".repeat((-e - 1) as usize))
  } else if n <= e + 1 {
    digits.to_string() + &"0".repeat((e + 1 - n) as usize)
  } else {
    let (whole, rest) = digits.split_at(e as usize + 1);
    format!("{whole}.{rest}")
  };
  sign.to_string() + &text
}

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
    // It costs far less than running a statement.
    let owed = self.owed.take();
    self.owed.set(owed % 8);
    self.fuel = self.fuel.checked_sub(n + owed / 8).ok_or(Stop::Fuel)?;
    Ok(())
  }

  /// Gives a variable of the call that is running a value of its own.
  fn set(&mut self, var: Var, value: Value) {
    if let Some(Ref {
      root: Root::Slot(slot),
      path,
    }) = &self.refs[var]
      && path.is_empty()
      && self.slots.get(*slot).is_some_and(|s| s.0 == var)
    {
      self.slots[*slot].1 = value;
      let slot = *slot;
      self.forget(|s| s == slot);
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
      Value::Float(Float(x, t)) => out.extend(float_text(*x, *t).bytes()),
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
      Value::Weak(_) => out.extend(b"weak"),
      Value::Fn(..) | Value::Plain(..) => out.extend(b"fn"),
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

  // ---- when boxes are freed ----

  /// The boxes that values have handles to, and those that these have.
  fn kept_by<'v>(&self, values: impl Iterator<Item = &'v Value>) -> HashSet<usize> {
    let mut todo = Vec::new();
    let mut seen: usize = values.map(|v| handles(v, &mut todo)).sum();
    let mut found: HashSet<usize> = HashSet::new();
    while let Some(b) = todo.pop() {
      if found.insert(b) {
        seen += handles(&self.boxes[b], &mut todo);
      }
    }
    self.owed.set(self.owed.get() + seen);
    found
  }

  /// The boxes that what is running could keep, though no variable does. One
  /// that is locked is kept for the borrow.
  fn passing(&self) -> HashSet<usize> {
    let mut found = self.kept_by(self.temps.iter());
    for (b, _) in self.locks.iter().enumerate().filter(|(_, n)| **n > 0) {
      found.insert(b);
      found.extend(self.kept_by(std::iter::once(&self.boxes[b])));
    }
    found
  }

  /// A variable is used, so what it keeps is not freed yet.
  fn touch(&mut self, var: Var) {
    let Some(root) = self.refs[var].as_ref().map(|r| r.root) else {
      return;
    };
    if self.resources.is_empty() && self.upgraded.is_empty() {
      return;
    }
    let kept = match root {
      Root::Slot(i) => match self.slots.get(i) {
        Some((_, v)) => self.kept_by(std::iter::once(v)),
        None => return,
      },
      Root::Box(b) => self.kept_by(std::iter::once(&Value::Shared(b))),
    };
    for r in &mut self.resources {
      if r.to.is_none() && kept.contains(&r.in_box) {
        r.from = self.lines;
      }
    }
    if let Root::Slot(i) = root {
      (self.upgraded).retain(|u| !(u.keepers.contains(&i) && kept.contains(&u.in_box)));
    }
  }

  /// The values in these boxes were there until now.
  fn used(&mut self, boxes: &[usize]) {
    for r in (self.resources.iter_mut()).filter(|r| boxes.contains(&r.in_box)) {
      r.from = self.lines;
    }
  }

  /// The boxes that are kept for certain now: by a `let` of a value in one,
  /// or by a global.
  fn surely_kept(&self) -> HashSet<usize> {
    let boxes = self.held.iter().chain(&self.globals);
    let boxes: Vec<Value> = boxes.map(|b| Value::Shared(*b)).collect();
    self.kept_by(boxes.iter())
  }

  /// These variables have ended or have another value.
  fn forget(&mut self, gone: impl Fn(usize) -> bool) {
    for u in &mut self.upgraded {
      u.keepers.retain(|s| !gone(*s));
    }
  }

  /// Ends the variables made since there were `slots`.
  fn end_slots(&mut self, slots: usize) {
    self.slots.truncate(slots);
    self.forget(|s| s >= slots);
  }

  /// Finds the values with a `drop` that nothing can keep any more. `giving`
  /// is on its way out of a block.
  fn sweep(&mut self, giving: Option<&Value>) -> Res<()> {
    if self.resources.iter().all(|r| r.to.is_some()) {
      return Ok(());
    }
    self.spend(1 + (self.slots.len() + self.resources.len()) / 2)?;
    let mut kept = self.kept_by(self.slots.iter().map(|(_, v)| v).chain(giving));
    kept.extend(self.passing());
    let surely = self.surely_kept();
    for r in &mut self.resources {
      if surely.contains(&r.in_box) {
        r.from = self.lines;
      } else if r.to.is_none() && !kept.contains(&r.in_box) {
        r.to = Some(self.lines);
      }
    }
    Ok(())
  }

  fn upgrade(&mut self, b: usize) -> Res<Value> {
    if self.surely_kept().contains(&b) {
      return Ok(Value::Opt(Some(Box::new(Value::Shared(b)))));
    }
    let keepers: Vec<usize> = (0..self.slots.len())
      .filter(|&i| self.kept_by(std::iter::once(&self.slots[i].1)).contains(&b))
      .collect();
    if !keepers.is_empty() {
      self.upgraded.push(Upgraded {
        at: self.at,
        in_box: b,
        keepers,
      });
      return Ok(Value::Opt(Some(Box::new(Value::Shared(b)))));
    }
    match self.passing().contains(&b) {
      // The guide does not say when in a statement it goes.
      true => Err(Stop::Fuel),
      false => Ok(Value::Opt(None)),
    }
  }

  fn dropped(&mut self, end: Option<usize>) -> Res<Vec<Dropped>> {
    let mut found = Vec::new();
    for r in std::mem::take(&mut self.resources) {
      let mut text = format!("{DROP}{} ", r.id).into_bytes();
      let fields = self.boxes[r.in_box].clone();
      if let (Some(i), Value::Struct(fields)) = (self.program.dropped_field(r.of), fields) {
        self.text(&fields[i], &mut text)?;
      }
      found.push(Dropped {
        text: String::from_utf8(text).map_err(|_| Stop::Invalid)?,
        from: r.from,
        to: r.to.or(end),
      });
    }
    Ok(found)
  }

  /// A new box, for a value of a type.
  fn new_box(&mut self, v: Value, ty: &Ty, id: usize) -> Res<Value> {
    self.boxes.push(v);
    self.locks.push(0);
    let b = self.boxes.len() - 1;
    if let Ty::Struct(of) = ty
      && self.program.drops.contains(of)
    {
      self.resources.push(Resource {
        in_box: b,
        id,
        of: *of,
        from: self.lines,
        to: None,
      });
    }
    if self.resources.len() > MOST_RESOURCES {
      return Err(Stop::Fuel);
    }
    Ok(Value::Shared(b))
  }

  /// Works out where a place is, up to the last box on the way.
  fn find(&mut self, p: &'a Place) -> Res<Found<'a>> {
    self.touch(p.var);
    let global = self.program.globals.contains_key(&p.var);
    let mut found = Found {
      inside: match self.refs[p.var].as_ref().map(|r| r.root) {
        Some(Root::Box(b)) if global => Some(b),
        _ => None,
      },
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
    // Nothing has a handle to a global.
    if self.globals.contains(&start) {
      return false;
    }
    let (mut seen, mut todo) = (HashSet::new(), vec![start]);
    while let Some(b) = todo.pop() {
      let mut next = Vec::new();
      let went = handles(&self.boxes[b], &mut next);
      self.owed.set(self.owed.get() + went);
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

  /// What a loop over a `Map` goes through, in the order of this run.
  fn in_order<T>(&mut self, mut items: Vec<T>) -> Vec<T> {
    self.ordered |= items.len() > 1;
    if self.backwards {
      items.reverse();
    }
    items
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
    let v = self.eval(e)?;
    self.keep(&v);
    Ok(v)
  }

  /// Notes a value that the statement can keep until it ends.
  fn keep(&mut self, v: &Value) {
    if self.program.timed {
      let mut found = Vec::new();
      handles(v, &mut found);
      if !found.is_empty() {
        self.temps.push(v.clone());
      }
    }
  }

  fn eval(&mut self, e: &'a Expr) -> Res<Value> {
    self.spend(1)?;
    Ok(match &e.kind {
      ExprKind::Int(n) => Value::Int(*n),
      ExprKind::Float(n) => match e.ty {
        Ty::Float(t) => Value::Float(Float(*n, t)),
        _ => return Err(Stop::Invalid),
      },
      ExprKind::Bool(b) => Value::Bool(*b),
      ExprKind::Str(s) => Value::Str(s.clone().into_bytes()),
      ExprKind::Place(p) => {
        let found = self.find(p)?;
        if let (Ty::Struct(s), Some(b)) = (&e.ty, found.inside)
          && self.program.drops.contains(s)
        {
          self.temps.push(Value::Shared(b));
          self.viewed.push(b);
        }
        self.read(&found)?
      }
      ExprKind::Bin(op, a, b) => {
        let (a, b) = (self.expr(a)?, self.expr(b)?);
        self.spend(size(&a) + size(&b))?;
        self.binary(*op, &e.ty, a, b)?
      }
      ExprKind::Cmp(op, a, b) => {
        let (a, b) = (self.expr(a)?, self.expr(b)?);
        Value::Bool(match (op, &a, &b) {
          (Cmp::Eq, ..) => a == b,
          (Cmp::Ne, ..) => a != b,
          // The order of `Value`s has a place for a `NaN`.
          (Cmp::Lt, Value::Float(a), Value::Float(b)) => a.0 < b.0,
          (Cmp::Le, Value::Float(a), Value::Float(b)) => a.0 <= b.0,
          (Cmp::Lt, ..) => a < b,
          (Cmp::Le, ..) => a <= b,
        })
      }
      ExprKind::Logic(and, a, b) => {
        let a = self.bool(a)?;
        Value::Bool(if a == *and { self.bool(b)? } else { a })
      }
      ExprKind::Not(a) => Value::Bool(!self.bool(a)?),
      ExprKind::Math(name, _, args) => {
        let of = args.first().and_then(|a| self.int_of(&a.ty));
        let args = self.all(args)?;
        self.math(name, of, &args)?
      }
      ExprKind::Cast(a) => {
        let from = self.expr(a)?;
        let to = self.int_of(&e.ty);
        let whole = match (from, &e.ty) {
          (Value::Int(n), Ty::Float(t)) => {
            // Rounded once: an `f64` cannot hold every `i64`.
            let x = match t {
              FloatTy::F32 => n as f32 as f64,
              FloatTy::F64 => n as f64,
            };
            return Ok(Value::Float(Float(x, *t)));
          }
          (Value::Float(x), Ty::Float(t)) => return Ok(Value::Float(Float(t.round(x.0), *t))),
          (Value::Int(n), _) => Some(n as i128),
          // One out of the range of an `i128` becomes its nearest.
          (Value::Float(x), _) => (!x.0.is_nan()).then_some(x.0 as i128),
          _ => return Err(Stop::Invalid),
        };
        match (whole, to) {
          (Some(n), Some(t)) if t.wrap(n) as i128 == n => Value::Int(n as i64),
          _ => {
            self.narrow |= to != Some(IntTy::I64);
            return Err(Stop::Trap("conversion out of range"));
          }
        }
      }
      ExprKind::Struct(items) | ExprKind::Resource(_, items) => Value::Struct(self.all(items)?),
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
        let from = from.as_ref().map(|e| self.int(e)).transpose()?;
        let to = to.as_ref().map(|e| self.int(e)).transpose()?;
        part(whole, from, to)?
      }
      ExprKind::ByRange(a, from, to) => {
        let whole = self.expr(a)?;
        let (from, to) = (self.int(from)?, self.int(to)?);
        part(whole, Some(from), Some(to))?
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
      ExprKind::Call(f, args) => {
        let viewed = self.viewed.len();
        let v = self.call(*f, args)?;
        let viewed = self.viewed.split_off(viewed);
        self.used(&viewed);
        v
      }
      ExprKind::Shared(a) => {
        let v = self.expr(a)?;
        let id = match a.kind {
          ExprKind::Resource(id, _) => id,
          _ => 0,
        };
        self.new_box(v, &a.ty, id)?
      }
      ExprKind::Weak(a) => match self.expr(a)? {
        Value::Shared(b) => Value::Weak(b),
        _ => return Err(Stop::Invalid),
      },
      ExprKind::Upgrade(a) => match self.expr(a)? {
        Value::Weak(b) => self.upgrade(b)?,
        _ => return Err(Stop::Invalid),
      },
      ExprKind::Fn(..) => self.closure(e, false)?,
      ExprKind::Plain(values) => {
        let mut held = Vec::new();
        for v in values {
          let ExprKind::Place(p) = &v.kind else {
            return Err(Stop::Invalid);
          };
          held.push((p.var, self.expr(v)?));
        }
        Value::Plain(e.ty.clone(), held)
      }
      ExprKind::Of(values, a) => {
        self.all(values)?;
        self.expr(a)?
      }
      ExprKind::CallFn(p, args) => {
        let found = self.find(p)?;
        match self.read(&found)? {
          Value::Fn(id, captured, int) => {
            let (made, names) = self.closures[id].clone();
            let (ExprKind::Fn(params, body), Ty::Fn(_, ret)) = (&made.kind, &made.ty) else {
              return Err(Stop::Invalid);
            };
            let ready = self.args(args, |_| false)?;
            let outer = std::mem::replace(&mut self.int, int);
            let v = self.enter(&names, params, ready, captured, body, ret.is_some())?;
            self.int = outer;
            v
          }
          Value::Plain(Ty::Fn(params, ret), held) => {
            // The arguments still have to be there.
            let ready = self.args(args, |_| false)?;
            let params: Vec<(Var, bool)> = params.iter().map(|(_, m)| (0, *m)).collect();
            let (refs, locked) = self.lend(&params, ready)?;
            drop(refs);
            locked.into_iter().for_each(|b| self.unlock(Some(b)));
            match ret {
              Some(t) => self.simplest(&t, &held)?,
              None => Value::Bool(false),
            }
          }
          _ => return Err(Stop::Invalid),
        }
      }
    })
  }

  /// As `Program::simplest`, with the values for type parameters.
  fn simplest(&mut self, ty: &Ty, held: &[(Var, Value)]) -> Res<Value> {
    Ok(match ty {
      Ty::Int(_) => Value::Int(0),
      Ty::Float(t) => Value::Float(Float(0.0, *t)),
      Ty::Bool => Value::Bool(false),
      Ty::Str => Value::Str(vec![]),
      Ty::Struct(s) => {
        let program = self.program;
        let fields = program.structs[*s].iter().map(|t| self.simplest(t, held));
        Value::Struct(fields.collect::<Res<_>>()?)
      }
      Ty::Vec(_) => Value::Vec(vec![]),
      Ty::Opt(_) => Value::Opt(None),
      Ty::Map(..) => Value::Map(BTreeMap::new()),
      Ty::Enum(_) => Value::Enum(0, vec![]),
      Ty::Shared(t) => {
        let v = self.simplest(t, held)?;
        self.new_box(v, t, 0)?
      }
      Ty::Weak(t) => match self.simplest(&Ty::Shared(t.clone()), held)? {
        Value::Shared(b) => Value::Weak(b),
        _ => unreachable!("a box is a `Shared`"),
      },
      Ty::Fn(..) => Value::Plain(ty.clone(), held.to_vec()),
      Ty::Param(t) => {
        let var = self.program.generics[*t].value;
        let value = held.iter().find(|(v, _)| Some(*v) == var);
        value.ok_or(Stop::Invalid)?.1.clone()
      }
    })
  }

  /// The value of a closure, which is `lent` where it is written as the
  /// argument for a plain `fn(...)` parameter.
  fn closure(&mut self, e: &'a Expr, lent: bool) -> Res<Value> {
    let ExprKind::Fn(params, body) = &e.kind else {
      return Err(Stop::Invalid);
    };
    let (closures, program) = (&mut self.closures, self.program);
    let id = *self.closure_ids.entry(e).or_insert_with(|| {
      closures.push((e, Rc::new(own_names(program, params, body))));
      closures.len() - 1
    });
    let mut captured = Vec::new();
    for &var in &self.closures[id].1.clone().outer {
      self.touch(var);
      let r = self.refs[var].clone().ok_or(Stop::Invalid)?;
      let held = match lent {
        true => Captured::Itself(r),
        false => Captured::Copy(self.at(&r)?.clone()),
      };
      captured.push((var, held));
    }
    let v = Value::Fn(id, captured, self.int);
    self.spend(size(&v))?;
    Ok(v)
  }

  fn all(&mut self, items: &'a [Expr]) -> Res<Vec<Value>> {
    items.iter().map(|e| self.expr(e)).collect()
  }

  /// The integer type that a type is now, if it is one.
  fn int_of(&self, ty: &Ty) -> Option<IntTy> {
    match ty {
      Ty::Int(t) => Some(*t),
      Ty::Param(t) => self.int.filter(|(of, _)| of == t).map(|(_, now)| now),
      _ => None,
    }
  }

  /// What `math` gives, for integers of the type `of`.
  fn math(&mut self, name: &str, of: Option<IntTy>, args: &[Value]) -> Res<Value> {
    let f64 = |x: f64| Value::Float(Float(x, FloatTy::F64));
    Ok(match (name, args, of) {
      ("inf", [], _) => f64(f64::INFINITY),
      ("nan", [], _) => f64(f64::NAN),
      ("PI", [], _) => f64(std::f64::consts::PI),
      ("TAU", [], _) => f64(std::f64::consts::TAU),
      ("E", [], _) => f64(std::f64::consts::E),
      ("is_nan", [Value::Float(x)], _) => Value::Bool(x.0.is_nan()),
      ("is_finite", [Value::Float(x)], _) => Value::Bool(x.0.is_finite()),
      (_, &[Value::Float(Float(x, t))], _) => {
        let exact = match name {
          "sqrt" => x.sqrt(),
          "floor" => x.floor(),
          "ceil" => x.ceil(),
          "round" => x.round(),
          "trunc" => x.trunc(),
          "abs" => x.abs(),
          _ => return Err(Stop::Invalid),
        };
        Value::Float(Float(t.round(exact), t))
      }
      ("min" | "max", &[Value::Float(Float(a, t)), Value::Float(Float(b, _))], _) => {
        // C does not say which of 0 and -0 is the lesser.
        if a == b && a.is_sign_negative() != b.is_sign_negative() {
          return Err(Stop::Fuel);
        }
        let first = a < b;
        let x = match (a.is_nan(), b.is_nan()) {
          (true, _) => b,
          (_, true) => a,
          _ if first == (name == "min") => a,
          _ => b,
        };
        Value::Float(Float(x, t))
      }
      ("min", &[Value::Int(a), Value::Int(b)], _) => Value::Int(a.min(b)),
      ("max", &[Value::Int(a), Value::Int(b)], _) => Value::Int(a.max(b)),
      ("abs", &[Value::Int(a)], Some(t)) => {
        let ty = Ty::Int(t);
        match a < 0 {
          true => self.binary(Op::Sub, &ty, Value::Int(0), Value::Int(a))?,
          false => Value::Int(a),
        }
      }
      (_, &[Value::Int(a), ref rest @ ..], Some(t)) => {
        let (op, a, b) = match (name, rest) {
          ("checked_add", &[Value::Int(b)]) => (Op::Add, a, b),
          ("checked_sub", &[Value::Int(b)]) => (Op::Sub, a, b),
          ("checked_mul", &[Value::Int(b)]) => (Op::Mul, a, b),
          ("checked_div", &[Value::Int(b)]) => (Op::Div, a, b),
          // It is `None` where the quotient does not fit.
          ("checked_rem", &[Value::Int(b)]) if arith(Op::Div, t, a, b).is_err() => {
            return Ok(Value::Opt(None));
          }
          ("checked_rem", &[Value::Int(b)]) => (Op::Rem, a, b),
          ("checked_neg", []) => (Op::Sub, 0, a),
          _ => return Err(Stop::Invalid),
        };
        let n = arith(op, t, a, b).ok();
        Value::Opt(n.map(|n| Box::new(Value::Int(n))))
      }
      _ => return Err(Stop::Invalid),
    })
  }

  fn binary(&mut self, op: Op, ty: &Ty, a: Value, b: Value) -> Res<Value> {
    match (a, b, self.int_of(ty)) {
      (Value::Int(a), Value::Int(b), Some(t)) => {
        let n = arith(op, t, a, b);
        self.narrow |= t != IntTy::I64 && matches!(n, Err(Stop::Trap("integer overflow")));
        Ok(Value::Int(n?))
      }
      (Value::Float(Float(a, t)), Value::Float(Float(b, _)), _) => {
        // For an `f32`, rounding the `f64` result once more gives the same
        // as rounding the exact one.
        let exact = match op {
          Op::Add => a + b,
          Op::Sub => a - b,
          Op::Mul => a * b,
          Op::Div => a / b,
          _ => return Err(Stop::Invalid),
        };
        Ok(Value::Float(Float(t.round(exact), t)))
      }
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
    let names = names
      .or_insert_with(|| Rc::new(own_names(program, &func.params, &func.body)))
      .clone();
    let returns = func.ret.is_some();
    let int = match func.generics.first() {
      Some(&t) if program.generics[t].bound == Bound::Int => {
        let ty = match args.first() {
          Some(Arg::Value(e)) => self.int_of(&e.ty),
          Some(Arg::Mut(p)) => self.int_of(program.type_of(p)),
          None => None,
        };
        Some((t, ty.ok_or(Stop::Invalid)?))
      }
      _ => None,
    };
    let outer = std::mem::replace(&mut self.int, int);
    let v = self.enter(&names, &func.params, ready, vec![], &func.body, returns)?;
    self.int = outer;
    Ok(v)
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
    self.calls += 1;
    if self.calls > DEEPEST {
      return Err(Stop::Fuel);
    }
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
    self.calls -= 1;
    self.at = at;
    self.end_slots(slots);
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
    let held = self.held.len();
    let mut flow = Flow::Next;
    for s in block {
      flow = self.stmt(s)?;
      if !matches!(flow, Flow::Next) {
        break;
      }
    }
    let ended = self.held.split_off(held);
    self.used(&ended);
    Ok(flow)
  }

  fn stmt(&mut self, s: &'a Stmt) -> Res<Flow> {
    let (slots, temps) = (self.slots.len(), self.temps.len());
    let flow = self.run_stmt(s)?;
    self.temps.truncate(temps);
    if !s.declares() {
      self.end_slots(slots);
    }
    self.sweep(match &flow {
      Flow::Return(v) => v.as_ref(),
      _ => None,
    })?;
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
        if matches!(&init.ty, Ty::Struct(s) if self.program.drops.contains(s)) {
          let b = self.viewed.pop().ok_or(Stop::Invalid)?;
          self.held.push(b);
        }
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
        how,
        over,
        param,
        body,
      } => {
        let mut made = Vec::new();
        for item in self.list(over)? {
          self.set(*param, item.clone());
          let v = self.result(body);
          let v = if *how == How::ParMap { apart(v)? } else { v? };
          self.keep(&v);
          match (how, v) {
            (How::Map | How::ParMap, v) => made.push(v),
            (How::Filter, Value::Bool(true)) => made.push(item),
            (How::Filter, _) => {}
          }
        }
        // Its last item is not kept.
        self.set(*param, Value::Bool(false));
        self.set(*var, Value::Vec(made));
      }
      // It gets copies of what it uses, so when it runs does not show.
      StmtKind::Spawn(var, body) => {
        let v = self.result(body);
        self.set(*var, apart(v)?);
      }
      StmtKind::Join(var) => {
        if self.refs[*var].is_none() {
          return Err(Stop::Invalid);
        }
      }
      StmtKind::Pipe {
        queued: _,
        over,
        param,
        make,
        var,
        body,
      } => {
        let mut sent = Vec::new();
        let items = self.list(over);
        for item in apart(items)? {
          self.set(*param, item);
          let v = self.result(make);
          sent.push(apart(v)?);
        }
        for v in sent {
          self.set(*var, v);
          match self.pass(body)? {
            Flow::Next | Flow::Continue => {}
            Flow::Break => break,
            flow => return Ok(flow),
          }
        }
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
        self.lines += 1;
        if self.out.len() > LONGEST_OUTPUT {
          return Err(Stop::Fuel);
        }
      }
      StmtKind::Assign(p, None, e) => {
        let mut found = self.find(p)?;
        let v = self.expr(e)?;
        if p.steps.is_empty()
          && let Some(Root::Slot(slot)) = self.refs[p.var].as_ref().map(|r| r.root)
        {
          self.forget(|s| s == slot);
        }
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
        return self.each_mut(*index, *var, p, body);
      }
      StmtKind::ParEach(index, var, p, body) => {
        let flow = self.each_mut(Some(*index), *var, p, body);
        return apart(flow);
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
        let entries = self.map(e)?.into_iter().collect();
        for (k, v) in self.in_order(entries) {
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
        let keys = m.keys().cloned().collect();
        for k in self.in_order(keys) {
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
      StmtKind::Wrong(_) => return Err(Stop::Invalid),
      StmtKind::Yield(e) => return Ok(Flow::Return(Some(self.expr(e)?))),
    }
    Ok(Flow::Next)
  }

  /// One pass of a loop.
  /// What the body of a closure returns.
  fn result(&mut self, body: &'a [Stmt]) -> Res<Value> {
    match self.block(body)? {
      Flow::Return(Some(v)) => Ok(v),
      _ => Err(Stop::Invalid),
    }
  }

  fn each_mut(
    &mut self,
    index: Option<Var>,
    var: Var,
    p: &'a Place,
    body: &'a [Stmt],
  ) -> Res<Flow> {
    let found = self.find(p)?;
    let (r, inside) = self.borrow(found)?;
    let mut left = Flow::Next;
    for i in 0..self.items(&r)?.len() {
      let mut item = r.clone();
      item.path.push(Part::At(i));
      self.refs[var] = Some(item);
      if let Some(index) = index {
        self.set(index, Value::Int(i as i64));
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
    Ok(left)
  }

  fn pass(&mut self, body: &'a [Stmt]) -> Res<Flow> {
    self.spend(1)?;
    self.block(body)
  }
}

/// What came of work on another thread. When a trap there ends the program is
/// open, so there may be none.
fn apart<T>(result: Res<T>) -> Res<T> {
  result.map_err(|stop| match stop {
    Stop::Trap(_) => Stop::Fuel,
    stop => stop,
  })
}

/// The names in a function or a closure, without those of globals, which mean
/// the same everywhere.
fn own_names(program: &Program, params: &[(Var, bool)], body: &Block) -> Names {
  let mut names = names(params, body);
  names.outer.retain(|v| !program.globals.contains_key(v));
  names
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

/// The part of a `Vec` or a `String` between two indexes.
fn part(whole: Value, from: Option<i64>, to: Option<i64>) -> Result<Value, Stop> {
  let len = match &whole {
    Value::Vec(items) => items.len(),
    Value::Str(s) => s.len(),
    _ => return Err(Stop::Invalid),
  } as i64;
  let (from, to) = (from.unwrap_or(0), to.unwrap_or(len));
  if from < 0 || from > to || to > len {
    return Err(Stop::Trap("range out of bounds"));
  }
  let (from, to) = (from as usize, to as usize);
  Ok(match whole {
    Value::Vec(items) => Value::Vec(items[from..to].to_vec()),
    Value::Str(s) => {
      let text = std::str::from_utf8(&s).map_err(|_| Stop::Invalid)?;
      if !text.is_char_boundary(from) || !text.is_char_boundary(to) {
        return Err(Stop::Trap("range splits a character"));
      }
      Value::Str(s[from..to].to_vec())
    }
    _ => return Err(Stop::Invalid),
  })
}
