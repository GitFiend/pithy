//! Lowered form between the checker and the C emitter.
//!
//! Every intermediate value lives in a local, so evaluation order is the
//! statement order. Control flow stays structured.

use crate::ast::BinOp;
use crate::types::{FloatTy, IntTy, Ty, TypeTable};

pub type LocalId = usize;
pub type FuncId = usize;

pub struct Program {
    pub types: TypeTable,
    pub funcs: Vec<Func>,
    pub main: FuncId,
}

pub struct Func {
    pub name: String,
    /// The first `params` locals are the parameters, in order.
    pub params: usize,
    pub ret: Ty,
    pub locals: Vec<Local>,
    pub body: Vec<Stmt>,
}

pub struct Local {
    /// Source name; `None` for a compiler temporary.
    pub name: Option<String>,
    pub ty: Ty,
    /// A `mut` parameter: the local is a pointer to a `ty`.
    pub by_ref: bool,
}

pub struct Stmt {
    pub kind: StmtKind,
    /// Source line, reported by traps.
    pub line: u32,
}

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
    Call(FuncId, Vec<Arg>),
    /// Field values in declaration order.
    Struct(Vec<Operand>),
    Variant(usize, Vec<Operand>),
    Array(Vec<Operand>),
    Repeat(Operand, u64),
}

pub enum Arg {
    Value(Operand),
    /// A `mut` borrow: the callee receives the address of the place.
    Mut(Place),
}
