//! Lowered form between the checker and the C emitter.
//!
//! Every intermediate value lives in a local, so evaluation order is the
//! statement order. Control flow stays structured.
//!
//! The checker produces one `Func` per declaration, whose types may mention
//! type parameters. Monomorphization replaces them with one `Func` per
//! instance, with no type parameters left.

use crate::ast::BinOp;
use crate::diag::Span;
use std::collections::HashMap;

use crate::types::{FloatTy, IntTy, Overloads, Ty, TypeTable};

pub type LocalId = usize;
pub type FuncId = usize;
pub type GlobalId = usize;

pub struct Program {
  pub types: TypeTable,
  pub funcs: Vec<Func>,
  /// `main`, which a program for `pithy test` need not have.
  pub main: Option<FuncId>,
  /// For `pithy test`, the main package's `@test` functions by name. The
  /// program then runs them instead of `main`.
  pub tests: Option<Vec<(String, FuncId)>>,
  /// The library's `args`, when `main` takes the command-line arguments.
  pub args_fn: Option<FuncId>,
  pub globals: Vec<Global>,
  /// The constants that hold a `Vec`, which `Rvalue::Static` reads.
  pub statics: Vec<Static>,
  /// The function that gives every global its first value. It runs before
  /// `main`, and is absent when there are no globals.
  pub init: Option<FuncId>,
  /// The prelude's `Option` enum, which `pop` returns.
  pub option: usize,
  /// Every function by name, for finding the functions that trait bounds
  /// require. Not used after monomorphization.
  pub overloads: Overloads,
  /// The `hash` and `eq` functions of every type used as a `Map` key, filled
  /// in by monomorphization.
  pub key_fns: HashMap<Ty, KeyFns>,
  /// The `drop` function of every type that has one and is put in a
  /// `Shared`, filled in by monomorphization. It runs when the last
  /// handle to a box goes, before the value is released.
  pub drops: HashMap<Ty, FuncId>,
}

/// A global variable. It lives in a box like that of a `Shared`, which is
/// never freed, and is reached through a handle to that box.
pub struct Global {
  pub name: String,
  pub ty: Ty,
}

#[derive(Clone, Copy)]
pub struct KeyFns {
  pub hash: FuncId,
  pub eq: FuncId,
}

#[derive(Clone)]
pub struct Func {
  pub name: String,
  /// The name in the declaration, for diagnostics.
  pub span: Span,
  /// Another function has the same name and a different first parameter type.
  pub overloaded: bool,
  /// Supplied by the compiler, and emitted only if something calls it.
  pub builtin: bool,
  /// Number of type parameters; zero after monomorphization.
  pub type_params: usize,
  /// The type arguments this instance was made with.
  pub type_args: Vec<Ty>,
  /// The first `params` locals are the parameters, in order.
  pub params: usize,
  pub ret: Ty,
  pub locals: Vec<Local>,
  pub body: Vec<Stmt>,
  /// The key type of every `Map` the body looks a key up in. Each needs its
  /// `hash` and `eq`, which monomorphization finds.
  pub map_keys: Vec<Ty>,
  /// For a closure: the locals that stand for variables in the function it
  /// was written in. Each is `by_ref`, and the closure is handed their
  /// addresses when it is called.
  pub captures: Option<Vec<LocalId>>,
  /// For a closure that can be stored: the captures point into a box on
  /// the heap that holds a copy of each captured value.
  pub boxed: bool,
  /// For a closure given to `thread.spawn`, which runs once, on another
  /// thread. Its captures are sent when it is made, and are not `by_ref`: it
  /// takes them out of the box as it starts, and owns them.
  pub spawned: bool,
  /// For a closure given to a parallel loop: several threads run it at once,
  /// so it changes none of its captures.
  pub parallel: bool,
  /// A trap in it gives the line of the call, which each call passes it.
  pub caller_line: bool,
  /// For an `extern fn`: the C symbol it calls. Such a function has no
  /// body, and its parameters and result are plain data.
  pub extern_sym: Option<String>,
}

#[derive(Clone)]
pub struct Local {
  /// Source name; `None` for a compiler temporary.
  pub name: Option<String>,
  pub ty: Ty,
  /// A `mut` parameter, a `for mut` variable or a borrowed place: the local
  /// is a pointer to a `ty`.
  pub by_ref: bool,
  /// A `Shared` handle that a `Lock` statement locks. Places rooted in it
  /// need no check, and dropping it unlocks the box.
  pub guard: bool,
  /// A handle to a global's box, which is static and lives as long as the
  /// program: retaining and releasing it count nothing, and are left out.
  pub global: bool,
  /// A read-only parameter too large to copy into each call: the caller
  /// passes its address, and the function reads it through the pointer.
  /// Set by `abi.rs`.
  pub by_addr: bool,
  /// A temporary that reads a place only to pass it to a parameter taken
  /// by address, when nothing can change the place before the call: the
  /// call is given the place's address, and the temporary is never made.
  /// Set by `abi.rs`.
  pub place_arg: bool,
  /// Stands for a `Vec` or a `String` whose length and elements a `Header`
  /// statement found before a loop. Only a place whose first step is to an
  /// element, or a length, starts from it.
  pub header: bool,
}

impl Local {
  /// Whether the local's C variable is a pointer to its value.
  pub fn is_pointer(&self) -> bool {
    self.by_ref || self.by_addr
  }
}

#[derive(Clone)]
pub struct Stmt {
  pub kind: StmtKind,
  /// Source file and line, reported by traps, packed as
  /// `diag::LINE_BITS` describes.
  pub line: u32,
}

#[derive(Clone)]
pub enum StmtKind {
  /// Declares the local and initialises it.
  Let(LocalId, Rvalue),
  Assign(Place, Operand),
  /// A call whose result is unused or absent.
  Eval(Rvalue),
  If(Operand, Vec<Stmt>, Vec<Stmt>),
  /// A nested block, whose locals end with it: the body of `unsafe`.
  Block(Vec<Stmt>),
  Loop(Vec<Stmt>),
  /// Counts `var` from `start` up to but not including `end`.
  ForRange {
    var: LocalId,
    start: Operand,
    end: Operand,
    body: Vec<Stmt>,
  },
  /// Dispatch on an enum tag. Without a default the arms are exhaustive.
  Switch {
    tag: Operand,
    arms: Vec<(usize, Vec<Stmt>)>,
    default: Option<Vec<Stmt>>,
  },
  Break,
  Continue,
  Return(Option<Operand>),
  Print(Operand, Ty),
  /// Traps with `assertion failed`: for `assert`, or for `assert_eq` when
  /// `differ` is set. Then `shown` has the two values as `String`s when
  /// their type has `str`, and whether to quote them, because they were
  /// `String`s already.
  AssertFail {
    differ: bool,
    shown: Option<(Operand, Operand, bool)>,
  },
  /// Traps with the message `what`, showing `error`, a `String`, under it
  /// when there is one: for `unwrap`.
  Trap {
    what: &'static str,
    error: Option<Operand>,
  },
  /// Appends the value to the `Vec` at the place.
  Push(Place, Operand),
  /// Makes room in the `Vec` at the place for the operand's number of
  /// further elements, without changing its length or elements.
  Reserve(Place, Operand),
  /// Keeps the first operand's number of elements of the `Vec` at the
  /// place, dropping the rest at once. A larger number changes nothing; a
  /// negative one traps.
  Truncate(Place, Operand),
  /// Drops every entry of the `Map` at the place, keeping its table's room.
  MapClear(Place),
  /// Copies the elements of the first `Vec` operand from the second operand
  /// up to the third over those of the `Vec` at the place from the first
  /// operand on, adding those that run past its end: `copy_range(mut v,
  /// at, from, start, end)`.
  VecCopy(Place, Operand, Operand, Operand, Operand),
  /// Puts the elements of the `Vec` at the place in a new order: element
  /// `i` becomes the one that was at index `order[i]`, where the operand
  /// `order` is a `Vec[i64]` holding each index once. Moving elements
  /// changes no count: `permute(mut v, order)`, which `sort_by` uses.
  VecPermute(Place, Operand),
  /// Calls the function with the index of each element of the `Vec` and the
  /// element, to change it, by several threads at once.
  VecParEach(Place, Operand),
  /// Swaps the elements of the `Vec` at the place at the two indexes,
  /// trapping if either is out of bounds. Moving elements changes no
  /// count: `swap(mut v, i, j)`.
  VecSwap(Place, Operand, Operand),
  /// Stores the value under the key in the `Map` at the place, replacing the
  /// value of an equal key.
  MapSet(Place, Operand, Operand),
  /// Appends the text of the number or `bool` operand, of the type, to the
  /// `String` at the place, as `s += n.str()` would without the `String`
  /// in between.
  AppendText(Place, Operand, Ty),
  /// Appends the bytes of the `String` operand to the `String` at the place.
  Append(Place, Operand),
  /// Traps unless the `Vec[u8]` operand holds valid UTF-8.
  CheckUtf8(Operand),
  /// Declares a `by_ref` local that points at the place.
  Borrow(LocalId, Place),
  /// Marks the box of the `Shared` in the local as being changed, and traps
  /// if it already is. The local is a `guard`; the mark lasts until it is
  /// dropped, and until then every other use of the box traps.
  Lock(LocalId),
  /// Declares the local without a value. It is the value of an `if` or a
  /// `match`, and the statement after this one gives it one on every path
  /// that does not leave, with `Init`.
  Declare(LocalId),
  /// Gives a local from `Declare` its value. Nothing is released: it had none.
  Init(LocalId, Operand),
  /// Traps if the stack is close to running out. Each function starts with
  /// one, so recursion that goes too deep traps instead of crashing.
  StackCheck,
  /// Control never gets here: it follows a call of a `never` function,
  /// `assert(false)`, or a loop with no way out.
  Unreachable,
  /// Gives a global its first value. Nothing is released: it had none.
  GlobalInit(GlobalId, Operand),
  /// Makes the buffer of the `Vec` at the place its own, copying it if
  /// another value shares it. Added before a loop whose element writes
  /// then need no check: see `unique.rs`.
  MakeUnique(Place),
  /// Declares a `header` local, with the length of the `Vec` or `String` at
  /// the place and where its elements are. Added before a loop that changes
  /// neither: see `headers.rs`.
  Header(LocalId, Place),
  /// Added by the ownership pass: one more owner of the local's heap data.
  Retain(LocalId),
  /// Added by the ownership pass: the local gives up its heap data.
  Drop(LocalId),
}

/// A value known when the program is compiled, for `Rvalue::VecConst`,
/// whose type is the `Vec`'s element type, or for a `Static`. Only a
/// `Static` holds a `Str` or a `Vec`.
#[derive(Clone)]
pub enum Const {
  /// A number or a `bool`, never a local.
  Op(Operand),
  /// Field values in declaration order.
  Struct(Vec<Const>),
  Variant(usize, Vec<Const>),
  Array(Vec<Const>),
  Str(String),
  Vec(Vec<Const>),
  /// A null pointer, from `c.null()`.
  Null,
}

/// A constant that holds a `Vec`. The program builds its value the first
/// time it is used and keeps it, so that each use shares that value's
/// buffers rather than allocating its own; writing to a copy copies them,
/// as for any shared buffer. It is never released.
pub struct Static {
  /// The constant's name, for the C function that gives its value.
  pub name: String,
  pub ty: Ty,
  pub value: Const,
}

/// An `i64` worked out from numbers and locals, for a `Fact`.
#[derive(Clone, Debug, PartialEq)]
pub enum Sym {
  Int(i64),
  Local(LocalId),
  Add(Box<Sym>, Box<Sym>),
  Sub(Box<Sym>, Box<Sym>),
  Mul(Box<Sym>, Box<Sym>),
}

impl Sym {
  fn each_local(&self, visit: &mut impl FnMut(LocalId)) {
    match self {
      Sym::Int(_) => {}
      Sym::Local(id) => visit(*id),
      Sym::Add(a, b) | Sym::Sub(a, b) | Sym::Mul(a, b) => {
        a.each_local(visit);
        b.each_local(visit);
      }
    }
  }
}

/// Something checked before a loop, in `Rvalue::LoopFacts`.
#[derive(Clone)]
pub enum Fact {
  /// Working the value out overflows at no step.
  Fits(Sym),
  /// The value fits, and is an index of the `Vec` or `String` at the
  /// place, which is a local and fields from it.
  InLen(Sym, Place),
  /// The value fits, and is at least 0 and less than the number.
  Below(Sym, u64),
}

#[derive(Clone)]
pub enum Operand {
  /// A local that is not `by_ref`.
  Local(LocalId),
  Int(i128, IntTy),
  Float(f64, FloatTy),
  Bool(bool),
}

#[derive(Clone)]
pub struct Place {
  pub local: LocalId,
  pub proj: Vec<Proj>,
}

#[derive(Clone)]
pub enum Proj {
  Field(usize),
  /// An element of an array or `Vec`, or a byte of a `String`, bounds-checked
  /// each time the place is used.
  Index(Operand),
  /// An element of a `Vec` whose buffer a `MakeUnique` made its own, and
  /// that nothing since can have shared. Bounds-checked like `Index`, but
  /// a write makes no copy and needs no check.
  UniqueIndex(Operand),
  /// An element of an array, `Vec` or `String` at an index a check before
  /// the loop showed to be in bounds: see `bounds.rs`. Used only where an
  /// `Index` step is read, or in place of a `UniqueIndex`.
  InBounds(Operand),
  Payload {
    variant: usize,
    field: usize,
  },
  /// The value in the box of an `Rc` or a `Shared`. Through a `Shared` it
  /// is the first step from a local, and using the place traps while the
  /// box is locked, unless the local is the `guard` that locked it.
  Deref,
  /// The value under a key of a `Map`. Using the place traps if the key is
  /// missing.
  Key(Operand),
  /// The value under a key of a `Map`, with a fallback for a missing key.
  /// Reading the place gives the fallback; writing to it or borrowing it
  /// first stores the fallback under the key.
  KeyOr(Operand, Operand),
  /// The key in a slot of a `Map`'s table. The slot must hold an entry.
  SlotKey(Operand),
  /// The value in a slot of a `Map`'s table. The slot must hold an entry.
  SlotValue(Operand),
}

impl Proj {
  /// The operands the step evaluates.
  pub fn operands(&self) -> Vec<&Operand> {
    match self {
      Proj::Field(_) | Proj::Payload { .. } | Proj::Deref => Vec::new(),
      Proj::Index(a)
      | Proj::UniqueIndex(a)
      | Proj::InBounds(a)
      | Proj::Key(a)
      | Proj::SlotKey(a)
      | Proj::SlotValue(a) => vec![a],
      Proj::KeyOr(a, b) => vec![a, b],
    }
  }

  /// The type of what the step reaches from a value of type `ty`.
  pub fn ty(&self, ty: &Ty, types: &TypeTable) -> Ty {
    match (self, ty) {
      (Proj::Field(i), Ty::Struct(sid, args)) => types.structs[*sid].fields[*i].1.subst(args),
      (Proj::Payload { variant, field }, Ty::Enum(eid, args)) => {
        types.enums[*eid].variants[*variant].payload[*field].subst(args)
      }
      (
        Proj::Index(_) | Proj::UniqueIndex(_) | Proj::InBounds(_),
        Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Ptr(elem),
      )
      | (Proj::Deref, Ty::Rc(elem) | Ty::Shared(elem) | Ty::Ptr(elem)) => (**elem).clone(),
      (Proj::Index(_) | Proj::UniqueIndex(_) | Proj::InBounds(_), Ty::Str) => Ty::Int(IntTy::U8),
      (Proj::Key(_) | Proj::KeyOr(..) | Proj::SlotValue(_), Ty::Map(_, value)) => (**value).clone(),
      (Proj::SlotKey(_), Ty::Map(key, _)) => (**key).clone(),
      _ => unreachable!("projection does not match the type"),
    }
  }
}

/// Where a closure keeps what it captured.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Env {
  /// It is lent to a call, and uses the variables themselves, which it can
  /// change.
  Lent,
  /// It only reads what it captured, through addresses in the frame, and
  /// nothing changes that while it is used. See `closures.rs`.
  Frame,
  /// It can be stored: each capture is copied into a reference-counted box,
  /// and the local must not be `by_ref`.
  Boxed,
}

#[derive(Clone)]
pub enum Rvalue {
  Use(Operand),
  /// A string literal as C text, of type `cstr`, for an `extern fn`.
  CLit(String),
  /// The null pointer, of the local's `ptr` type.
  PtrNull,
  PtrIsNull(Operand),
  /// The pointer moved by a number of elements, which may be negative.
  PtrOffset(Operand, Operand),
  /// A new `Vec` holding copies of the elements a pointer points at, and
  /// how many there are, as a `usize`.
  PtrToVec(Operand, Operand),
  /// A new `String` with the bytes before the first zero byte that a
  /// `ptr[u8]` points at. Traps if they are not UTF-8.
  FromCStr(Operand),
  /// The text of a number or a `bool` of the type given, as `str` makes it.
  ToStr(Operand, Ty),
  /// The `i64` a `String` spells, as an `Option[i64]`.
  ParseInt(Operand),
  /// The `f64` a `String` spells, as an `Option[f64]`.
  ParseFloat(Operand),
  /// A `String` whose bytes are followed by a zero byte, for lending as C
  /// text. It is the same buffer when that has room, and traps if the
  /// text holds a zero byte.
  ToCStr(Operand),
  Read(Place),
  /// The tag of an enum, as a `u32`.
  Tag(Place),
  /// The type is that of the operands.
  Bin(BinOp, Operand, Operand, Ty),
  /// Whether all of the facts hold, which a copy of a loop without some of
  /// its checks relies on: see `bounds.rs`. A `bool`.
  LoopFacts(Vec<Fact>),
  Neg(Operand, Ty),
  Not(Operand),
  Cast {
    value: Operand,
    from: Ty,
    to: Ty,
  },
  /// The callee, its type arguments, and the call arguments.
  Call(FuncId, Vec<Ty>, Vec<Arg>),
  /// A call to the function value at the place.
  CallValue(Place, Vec<Arg>),
  /// A function value for a closure: the function its body became, that
  /// function's type arguments, and the local each capture points at.
  Closure(FuncId, Vec<Ty>, Vec<LocalId>, Env),
  /// A pointer that lends the local, of the type, to C for the call whose
  /// arguments it is part of: the data of a `Vec` or `String`, the
  /// elements of an array, or the address of anything else.
  Lend(Operand, Ty),
  /// A C function pointer to a wrapper, with C's calling convention, that
  /// calls the function with these type arguments. There is one wrapper
  /// for each function, so two pointers to it are equal.
  CFn(FuncId, Vec<Ty>),
  /// A call to a function that a trait bound requires. The parameter and
  /// return types say which one, once the type parameters in them are
  /// known; monomorphization replaces this with a `Call`.
  Required {
    name: String,
    params: Vec<Ty>,
    ret: Ty,
    args: Vec<Arg>,
  },
  /// The built-in hash of a number, a `bool` or a `String`, as a `u64`.
  Hash(Operand, Ty),
  /// One hash made from two, where the order matters.
  HashMix(Operand, Operand),
  /// Field values in declaration order.
  Struct(Vec<Operand>),
  /// A `@union` struct holding one field, by index, its other bytes zero.
  Union(usize, Operand),
  Variant(usize, Vec<Operand>),
  Array(Vec<Operand>),
  /// An array of copies of the value.
  Repeat(Operand, u64),
  /// A new `Vec` holding the values.
  VecNew(Vec<Operand>),
  /// A new `Vec` holding values known when the program is compiled, of a
  /// type with no heap data. The C copies them from a static array, which
  /// the C compiler handles much faster than one statement per element.
  VecConst(Vec<Const>),
  /// The value of a constant that holds a `Vec`: one more owner of the
  /// value in `Program::statics`.
  Static(usize),
  /// A new `Vec` of copies of the value, as many as the `usize` operand.
  VecRepeat(Operand, Operand),
  /// A new `Rc` whose box holds the value.
  RcNew(Operand),
  /// An `Rc` whose box, in static memory, holds the enum variant with
  /// this index, which has no payload. Retaining and releasing the box
  /// leave it alone, and writing through the handle copies it, so it is
  /// shared by every use and never freed.
  RcConst(usize),
  /// A new `Shared` whose box holds the value.
  SharedNew(Operand),
  /// A handle to the box of a global, as a `Shared` of the global's type.
  Global(GlobalId),
  /// A `Weak` for the box of the `Shared`.
  WeakNew(Operand),
  /// The `Shared` of a `Weak` as an `Option`: `None` once the value is gone.
  Upgrade(Operand),
  /// Starts a thread that calls the function value, whose closure is
  /// `spawned`, and gives a pointer to what C knows of the thread.
  ThreadStart(Operand),
  /// A new `thread.Chan`, of the type of the result.
  ChanNew,
  /// Sends the local's value into the channel, which owns it from then on,
  /// and gives whether the channel was open.
  ChanSend(Operand, LocalId),
  /// The pointer by which C knows the channel.
  ChanRaw(Operand),
  /// A new `Vec` of what the function gives for each element of the `Vec`,
  /// called by several threads at once.
  ParMap(Operand, Operand),
  /// The result of the thread at the pointer, which has ended, or the value
  /// of the message there. It is owned by whoever takes it, so it can be
  /// taken once.
  ThreadTake(Operand),
  /// The `String` pieces of a `+` chain after each other. The first is the
  /// result, with the rest appended, when it is the only owner of its buffer
  /// and `take` says that this is its last use, which the ownership pass
  /// finds; otherwise the result is one new buffer.
  Concat {
    pieces: Vec<Piece>,
    take: bool,
  },
  /// A new `String` holding the text of a literal.
  Str(String),
  /// The elements from `start`, or 0, up to `end`, or the end, of what is at
  /// the place, as a `Vec` or `String`. As a view it borrows them, in a
  /// header in this function's frame that `release` leaves alone and that
  /// `retain` replaces with a copy; otherwise it is a copy. The bounds are
  /// checked, and for a `String` that both ends fall between characters.
  Part {
    src: Place,
    of: PartOf,
    start: Option<Operand>,
    end: Option<Operand>,
    view: bool,
  },
  /// The number of elements of the `Vec`, `String` or `Map` at the place.
  Len(Place),
  /// Removes the last element of the `Vec` at the place, as an `Option`.
  Pop(Place),
  /// A new `Map` holding the keys and values. A later entry replaces an
  /// earlier one with an equal key.
  MapNew(Vec<(Operand, Operand)>),
  /// The value under the key in the `Map` at the place, as an `Option`.
  MapGet(Place, Operand),
  /// Whether the `Map` at the place holds the key.
  MapHas(Place, Operand),
  /// Removes the key from the `Map` at the place and gives its value, as an `Option`.
  MapRemove(Place, Operand),
  /// The number of slots in the table of the `Map` at the place.
  MapSlots(Place),
  /// Whether a slot of the `Map` at the place holds an entry.
  MapLive(Place, Operand),
}

/// One of the texts that a `Concat` joins.
#[derive(Clone)]
pub enum Piece {
  /// A `String`, which is only read.
  Str(Operand),
  /// The text of a number or a `bool`, of the type.
  Text(Operand, Ty),
}

impl Piece {
  pub fn op(&self) -> &Operand {
    match self {
      Piece::Str(op) | Piece::Text(op, _) => op,
    }
  }
}

/// What a `Part` is taken of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PartOf {
  Vec,
  Str,
  /// A fixed array of this length.
  Array(u64),
  /// A `ptr`, which needs an end.
  Ptr,
}

#[derive(Clone)]
pub enum Arg {
  Value(Operand),
  /// A `mut` borrow: the callee receives the address of the place.
  Mut(Place),
}

// Walking the IR. A pass that looks at every statement, or at every local a
// statement mentions, goes through these rather than matching each kind
// itself, so that a new kind of statement or value is added here once.

/// Calls `visit` on each statement and on every statement nested in it,
/// each before the ones nested in it, in order.
pub fn walk(stmts: &[Stmt], visit: &mut impl FnMut(&Stmt)) {
  for stmt in stmts {
    visit(stmt);
    for block in stmt.kind.blocks() {
      walk(block, visit);
    }
  }
}

/// `walk` for changing the statements, stopping at the first error.
/// `visit` sees a statement before the ones nested in it, and may replace
/// those.
pub fn try_walk_mut<E>(
  stmts: &mut [Stmt],
  visit: &mut impl FnMut(&mut Stmt) -> Result<(), E>,
) -> Result<(), E> {
  for stmt in stmts {
    visit(stmt)?;
    for block in stmt.kind.blocks_mut() {
      try_walk_mut(block, visit)?;
    }
  }
  Ok(())
}

impl StmtKind {
  /// The blocks nested directly in the statement, in order.
  pub fn blocks(&self) -> Vec<&Vec<Stmt>> {
    match self {
      StmtKind::If(_, then, els) => vec![then, els],
      StmtKind::Loop(body) | StmtKind::Block(body) | StmtKind::ForRange { body, .. } => vec![body],
      StmtKind::Switch { arms, default, .. } => {
        arms.iter().map(|(_, body)| body).chain(default).collect()
      }
      _ => Vec::new(),
    }
  }

  /// `blocks`, to change.
  pub fn blocks_mut(&mut self) -> Vec<&mut Vec<Stmt>> {
    match self {
      StmtKind::If(_, then, els) => vec![then, els],
      StmtKind::Loop(body) | StmtKind::Block(body) | StmtKind::ForRange { body, .. } => vec![body],
      StmtKind::Switch { arms, default, .. } => arms
        .iter_mut()
        .map(|(_, body)| body)
        .chain(default)
        .collect(),
      _ => Vec::new(),
    }
  }

  /// Calls `visit` with each mention of a local in the statement, not
  /// counting its nested blocks: once for each operand, place, capture and
  /// target. The local that a `Let`, a `Borrow` or a `ForRange` declares
  /// is not a mention; that of a `Declare` or an `Init` is.
  pub fn each_local(&self, visit: &mut impl FnMut(LocalId)) {
    let ops = |ops: &[&Operand], visit: &mut dyn FnMut(LocalId)| {
      for op in ops {
        op.each_local(visit);
      }
    };
    match self {
      StmtKind::Let(_, rv) | StmtKind::Eval(rv) => rv.each_local(visit),
      StmtKind::Assign(place, op)
      | StmtKind::Push(place, op)
      | StmtKind::Reserve(place, op)
      | StmtKind::Truncate(place, op)
      | StmtKind::VecPermute(place, op)
      | StmtKind::VecParEach(place, op)
      | StmtKind::AppendText(place, op, _)
      | StmtKind::Append(place, op) => {
        place.each_local(visit);
        op.each_local(visit);
      }
      StmtKind::MapSet(place, key, value) => {
        place.each_local(visit);
        ops(&[key, value], visit);
      }
      StmtKind::VecCopy(place, at, from, start, end) => {
        place.each_local(visit);
        ops(&[at, from, start, end], visit);
      }
      StmtKind::VecSwap(place, i, j) => {
        place.each_local(visit);
        ops(&[i, j], visit);
      }
      StmtKind::Borrow(_, place)
      | StmtKind::MakeUnique(place)
      | StmtKind::Header(_, place)
      | StmtKind::MapClear(place) => place.each_local(visit),
      StmtKind::If(op, ..)
      | StmtKind::Switch { tag: op, .. }
      | StmtKind::Return(Some(op))
      | StmtKind::Print(op, _)
      | StmtKind::CheckUtf8(op)
      | StmtKind::Trap {
        error: Some(op), ..
      }
      | StmtKind::GlobalInit(_, op) => op.each_local(visit),
      StmtKind::ForRange { start, end, .. } => ops(&[start, end], visit),
      StmtKind::AssertFail {
        shown: Some((l, r, _)),
        ..
      } => ops(&[l, r], visit),
      StmtKind::Retain(id) | StmtKind::Drop(id) | StmtKind::Lock(id) | StmtKind::Declare(id) => {
        visit(*id)
      }
      StmtKind::Init(id, op) => {
        visit(*id);
        op.each_local(visit);
      }
      StmtKind::Loop(_)
      | StmtKind::Block(_)
      | StmtKind::AssertFail { shown: None, .. }
      | StmtKind::Trap { error: None, .. }
      | StmtKind::Return(None)
      | StmtKind::Break
      | StmtKind::Continue
      | StmtKind::StackCheck
      | StmtKind::Unreachable => {}
    }
  }
}

/// What a statement does with a place, as `each_access` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
  /// Reads it, or something about it, and changes nothing.
  Read,
  /// Reads its length.
  Len,
  /// Writes to it, or lends it `mut` or borrows it, which may write.
  Write,
  Push,
  Pop,
  Reserve,
  Truncate,
  /// Makes the buffer of the `Vec` its own.
  MakeUnique,
}

/// Defines `each_access` and `each_access_mut` from one body, so the two
/// cannot disagree about which places a statement has.
macro_rules! each_access {
  ($name:ident $(, $m:tt)?) => {
    impl StmtKind {
      /// Calls `visit` with each place in the statement, not counting its
      /// nested blocks, and what the statement does with it.
      pub fn $name(& $($m)? self, visit: &mut impl FnMut(& $($m)? Place, Access)) {
        match self {
          StmtKind::Let(_, rv) | StmtKind::Eval(rv) => rv.$name(visit),
          StmtKind::Assign(place, _)
          | StmtKind::Append(place, _)
          | StmtKind::MapSet(place, ..)
          | StmtKind::VecCopy(place, ..)
          | StmtKind::VecPermute(place, _)
          | StmtKind::VecParEach(place, _)
          | StmtKind::VecSwap(place, ..)
          | StmtKind::AppendText(place, ..)
          | StmtKind::Borrow(_, place) => visit(place, Access::Write),
          StmtKind::Push(place, _) => visit(place, Access::Push),
          StmtKind::Reserve(place, _) => visit(place, Access::Reserve),
          StmtKind::Truncate(place, _) => visit(place, Access::Truncate),
          StmtKind::MakeUnique(place) => visit(place, Access::MakeUnique),
          StmtKind::Header(_, place) => visit(place, Access::Read),
          StmtKind::MapClear(place) => visit(place, Access::Write),
          _ => {}
        }
      }
    }

    impl Rvalue {
      /// Calls `visit` with each place in the value, and what working the
      /// value out does with it.
      pub fn $name(& $($m)? self, visit: &mut impl FnMut(& $($m)? Place, Access)) {
        match self {
          Rvalue::Read(place)
          | Rvalue::Tag(place)
          | Rvalue::MapSlots(place)
          | Rvalue::MapGet(place, _)
          | Rvalue::MapHas(place, _)
          | Rvalue::MapLive(place, _)
          | Rvalue::Part { src: place, .. } => visit(place, Access::Read),
          Rvalue::Len(place) => visit(place, Access::Len),
          Rvalue::Pop(place) => visit(place, Access::Pop),
          Rvalue::MapRemove(place, _) => visit(place, Access::Write),
          Rvalue::LoopFacts(facts) => {
            for fact in facts {
              if let Fact::InLen(_, place) = fact {
                visit(place, Access::Len);
              }
            }
          }
          Rvalue::Call(_, _, args) | Rvalue::Required { args, .. } => {
            for arg in args {
              if let Arg::Mut(place) = arg {
                visit(place, Access::Write);
              }
            }
          }
          Rvalue::CallValue(place, args) => {
            visit(place, Access::Read);
            for arg in args {
              if let Arg::Mut(place) = arg {
                visit(place, Access::Write);
              }
            }
          }
          _ => {}
        }
      }
    }
  };
}

each_access!(each_access);
each_access!(each_access_mut, mut);

impl Rvalue {
  /// Calls `visit` with each mention of a local in the value: once for
  /// each operand, place and capture.
  pub fn each_local(&self, visit: &mut impl FnMut(LocalId)) {
    let ops = |ops: &mut dyn Iterator<Item = &Operand>, visit: &mut dyn FnMut(LocalId)| {
      for op in ops {
        op.each_local(visit);
      }
    };
    match self {
      Rvalue::Use(op)
      | Rvalue::Neg(op, _)
      | Rvalue::Not(op)
      | Rvalue::Repeat(op, _)
      | Rvalue::RcNew(op)
      | Rvalue::SharedNew(op)
      | Rvalue::WeakNew(op)
      | Rvalue::Upgrade(op)
      | Rvalue::ThreadStart(op)
      | Rvalue::ThreadTake(op)
      | Rvalue::ChanRaw(op)
      | Rvalue::ToCStr(op)
      | Rvalue::PtrIsNull(op)
      | Rvalue::FromCStr(op)
      | Rvalue::ToStr(op, _)
      | Rvalue::ParseInt(op)
      | Rvalue::ParseFloat(op)
      | Rvalue::Cast { value: op, .. }
      | Rvalue::Hash(op, _)
      | Rvalue::Lend(op, _)
      | Rvalue::Union(_, op) => op.each_local(visit),
      Rvalue::ChanSend(op, value) => {
        op.each_local(visit);
        visit(*value);
      }
      Rvalue::ParMap(a, b)
      | Rvalue::PtrOffset(a, b)
      | Rvalue::PtrToVec(a, b)
      | Rvalue::VecRepeat(a, b)
      | Rvalue::Bin(_, a, b, _)
      | Rvalue::HashMix(a, b) => ops(&mut [a, b].into_iter(), visit),
      Rvalue::Read(place)
      | Rvalue::Tag(place)
      | Rvalue::Len(place)
      | Rvalue::Pop(place)
      | Rvalue::MapSlots(place) => place.each_local(visit),
      Rvalue::MapGet(place, op)
      | Rvalue::MapHas(place, op)
      | Rvalue::MapRemove(place, op)
      | Rvalue::MapLive(place, op) => {
        place.each_local(visit);
        op.each_local(visit);
      }
      Rvalue::Part {
        src, start, end, ..
      } => {
        src.each_local(visit);
        ops(&mut [start, end].into_iter().flatten(), visit);
      }
      Rvalue::Concat { pieces, .. } => ops(&mut pieces.iter().map(Piece::op), visit),
      Rvalue::MapNew(entries) => ops(&mut entries.iter().flat_map(|(k, v)| [k, v]), visit),
      Rvalue::Struct(items)
      | Rvalue::Variant(_, items)
      | Rvalue::Array(items)
      | Rvalue::VecNew(items) => ops(&mut items.iter(), visit),
      Rvalue::Closure(_, _, captures, _) => captures.iter().for_each(|id| visit(*id)),
      Rvalue::LoopFacts(facts) => {
        for fact in facts {
          match fact {
            Fact::Fits(sym) | Fact::Below(sym, _) => sym.each_local(visit),
            Fact::InLen(sym, place) => {
              sym.each_local(visit);
              place.each_local(visit);
            }
          }
        }
      }
      Rvalue::Call(_, _, args) | Rvalue::Required { args, .. } => {
        args.iter().for_each(|arg| arg.each_local(visit))
      }
      Rvalue::CallValue(place, args) => {
        place.each_local(visit);
        args.iter().for_each(|arg| arg.each_local(visit));
      }
      Rvalue::Str(_)
      | Rvalue::CLit(_)
      | Rvalue::CFn(..)
      | Rvalue::ChanNew
      | Rvalue::PtrNull
      | Rvalue::Global(_)
      | Rvalue::VecConst(_)
      | Rvalue::Static(_)
      | Rvalue::RcConst(_) => {}
    }
  }
}

impl Place {
  /// Calls `visit` with the local the place starts from, then with each
  /// local its steps evaluate.
  pub fn each_local(&self, visit: &mut (impl FnMut(LocalId) + ?Sized)) {
    visit(self.local);
    for op in self.proj.iter().flat_map(Proj::operands) {
      op.each_local(visit);
    }
  }
}

impl Arg {
  /// Calls `visit` with each local the argument mentions.
  pub fn each_local(&self, visit: &mut (impl FnMut(LocalId) + ?Sized)) {
    match self {
      Arg::Value(op) => op.each_local(visit),
      Arg::Mut(place) => place.each_local(visit),
    }
  }
}

impl Operand {
  /// Calls `visit` with the local, if the operand is one.
  pub fn each_local(&self, visit: &mut (impl FnMut(LocalId) + ?Sized)) {
    if let Operand::Local(id) = self {
      visit(*id);
    }
  }
}
