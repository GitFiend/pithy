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
use crate::types::{FloatTy, IntTy, Overloads, Ty, TypeTable};

pub type LocalId = usize;
pub type FuncId = usize;

pub struct Program {
    pub types: TypeTable,
    pub funcs: Vec<Func>,
    pub main: FuncId,
    /// The prelude's `Option` enum, which `pop` returns.
    pub option: usize,
    /// Every function by name, for finding the functions that trait bounds
    /// require. Not used after monomorphization.
    pub overloads: Overloads,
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
}

#[derive(Clone)]
pub struct Local {
    /// Source name; `None` for a compiler temporary.
    pub name: Option<String>,
    pub ty: Ty,
    /// A `mut` parameter or `for mut` variable: the local is a pointer to a `ty`.
    pub by_ref: bool,
}

#[derive(Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    /// Source line, reported by traps.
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
    Loop(Vec<Stmt>),
    /// Counts `var` from `start` up to but not including `end`.
    ForRange { var: LocalId, start: Operand, end: Operand, body: Vec<Stmt> },
    /// Dispatch on an enum tag. Without a default the arms are exhaustive.
    Switch { tag: Operand, arms: Vec<(usize, Vec<Stmt>)>, default: Option<Vec<Stmt>> },
    Break,
    Continue,
    Return(Option<Operand>),
    Print(Operand, Ty),
    /// Appends the value to the `Vec` at the place.
    Push(Place, Operand),
    /// Appends the bytes of the `String` operand to the `String` at the place.
    Append(Place, Operand),
    /// Traps unless the `Vec<u8>` operand holds valid UTF-8.
    CheckUtf8(Operand),
    /// Declares a `by_ref` local that points at the place.
    Borrow(LocalId, Place),
    /// Added by the ownership pass: one more owner of the local's heap data.
    Retain(LocalId),
    /// Added by the ownership pass: the local gives up its heap data.
    Drop(LocalId),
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
    Payload { variant: usize, field: usize },
}

#[derive(Clone)]
pub enum Rvalue {
    Use(Operand),
    Read(Place),
    /// The tag of an enum, as a `u32`.
    Tag(Place),
    /// The type is that of the operands.
    Bin(BinOp, Operand, Operand, Ty),
    Neg(Operand, Ty),
    Not(Operand),
    Cast { value: Operand, from: Ty, to: Ty },
    /// The callee, its type arguments, and the call arguments.
    Call(FuncId, Vec<Ty>, Vec<Arg>),
    /// A call to a function that a trait bound requires. The parameter and
    /// return types say which one, once the type parameters in them are
    /// known; monomorphization replaces this with a `Call`.
    Required { name: String, params: Vec<Ty>, ret: Ty, args: Vec<Arg> },
    /// The built-in hash of a number, a `bool` or a `String`, as a `u64`.
    Hash(Operand, Ty),
    /// One hash made from two, where the order matters.
    HashMix(Operand, Operand),
    /// Field values in declaration order.
    Struct(Vec<Operand>),
    Variant(usize, Vec<Operand>),
    Array(Vec<Operand>),
    /// An array of copies of the value.
    Repeat(Operand, u64),
    /// A new `Vec` holding the values.
    VecNew(Vec<Operand>),
    /// A new `Vec` of copies of the value.
    VecRepeat(Operand, u64),
    /// A new `String` holding the text of a literal.
    Str(String),
    /// The length of the `Vec` or `String` at the place.
    Len(Place),
    /// Removes the last element of the `Vec` at the place, as an `Option`.
    Pop(Place),
}

#[derive(Clone)]
pub enum Arg {
    Value(Operand),
    /// A `mut` borrow: the callee receives the address of the place.
    Mut(Place),
}
