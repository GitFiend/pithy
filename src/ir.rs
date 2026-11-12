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
use crate::types::{FloatTy, IntTy, Ty, TypeTable};

pub type LocalId = usize;
pub type FuncId = usize;

pub struct Program {
    pub types: TypeTable,
    pub funcs: Vec<Func>,
    pub main: FuncId,
}

#[derive(Clone)]
pub struct Func {
    pub name: String,
    /// The name in the declaration, for diagnostics.
    pub span: Span,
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
    /// A `mut` parameter: the local is a pointer to a `ty`.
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
    /// Bounds-checked against the array length each time the place is used.
    Index(Operand, u64),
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
    /// Field values in declaration order.
    Struct(Vec<Operand>),
    Variant(usize, Vec<Operand>),
    Array(Vec<Operand>),
    Repeat(Operand, u64),
}

#[derive(Clone)]
pub enum Arg {
    Value(Operand),
    /// A `mut` borrow: the callee receives the address of the place.
    Mut(Place),
}
