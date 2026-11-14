//! Monomorphization: one copy of each generic function per set of type
//! arguments it is called with.

use std::collections::HashMap;
use std::mem::take;

use crate::diag::{Diag, Span};
use crate::ir::*;
use crate::ast::BinOp;
use crate::types::{IntTy, Ty, TypeTable, instantiate};

/// A generic function that calls itself with an ever larger type would need
/// infinitely many instances; past this nesting depth it is reported instead.
const MAX_TYPE_DEPTH: usize = 32;

pub fn monomorphize(mut program: Program) -> Result<Program, Diag> {
    // The functions to make instances of. Derived functions are added as
    // they are first needed.
    let mut sources = take(&mut program.funcs);
    let mut derived: HashMap<(bool, Ty), FuncId> = HashMap::new();
    let mut instances: HashMap<(FuncId, Vec<Ty>), FuncId> = HashMap::new();
    let mut work: Vec<(FuncId, Vec<Ty>)> = Vec::new();
    let mut out: Vec<Option<Func>> = Vec::new();

    // Every non-generic function the program declares is emitted, called or not.
    for (id, f) in sources.iter().enumerate() {
        if f.type_params == 0 && !f.builtin {
            instances.insert((id, Vec::new()), out.len());
            out.push(None);
            work.push((id, Vec::new()));
        }
    }
    let main = instances[&(program.main, Vec::new())];

    while let Some((src, args)) = work.pop() {
        let dst = instances[&(src, args.clone())];
        let mut f = sources[src].clone();
        for local in &mut f.locals {
            local.ty = local.ty.subst(&args);
        }
        f.ret = f.ret.subst(&args);
        f.type_params = 0;
        let span = f.span;
        retarget_calls(&mut f.body, &mut |rv| {
            if let Rvalue::Required { name, params, ret, args: call_args } = rv {
                let params: Vec<Ty> = params.iter().map(|t| t.subst(&args)).collect();
                let ret = ret.subst(&args);
                let (callee, type_args) = match program.overloads.find(name, &params[0]) {
                    Some(id) => (id, type_args_for(&sources[id], &params, &ret)),
                    // The checker allowed the call, so the function is one to derive.
                    None => {
                        let is_hash = name == "hash";
                        let id = *derived.entry((is_hash, params[0].clone())).or_insert_with(|| {
                            sources.push(derive(&program.types, is_hash, &params[0]));
                            sources.len() - 1
                        });
                        (id, Vec::new())
                    }
                };
                *rv = Rvalue::Call(callee, type_args, take(call_args));
            }
            let Rvalue::Call(callee, type_args, _) = rv else { return Ok(()) };
            let key: Vec<Ty> = type_args.iter().map(|t| t.subst(&args)).collect();
            if key.iter().any(|t| t.depth() > MAX_TYPE_DEPTH) {
                let msg = format!(
                    "calls from `{}` to `{}` need an endless series of ever larger types",
                    sources[src].name, sources[*callee].name
                );
                return Err(Diag::new(span, msg));
            }
            let next = out.len();
            let id = *instances.entry((*callee, key.clone())).or_insert(next);
            if id == next {
                out.push(None);
                work.push((*callee, key));
            }
            *callee = id;
            type_args.clear();
            Ok(())
        })?;
        f.type_args = args;
        out[dst] = Some(f);
    }

    Ok(Program {
        types: program.types,
        funcs: out.into_iter().flatten().collect(),
        main,
        option: program.option,
        overloads: program.overloads,
    })
}

/// The type arguments with which a function has the parameter and return
/// types that a bound requires. The checker has made sure they exist.
fn type_args_for(f: &Func, params: &[Ty], ret: &Ty) -> Vec<Ty> {
    let own = f.locals[..f.params].iter().map(|l| &l.ty);
    instantiate(f.type_params, own, &f.ret, params, ret)
        .unwrap_or_else(|| panic!("`{}` does not fit a type that passed its bound", f.name))
}

/// Writes `eq(a: T, b: T): bool` or `hash(x: T): u64` for a struct, an enum,
/// an array or a `Vec`, from the `eq` or `hash` of its members:
///
/// - Two values are equal when they are the same variant, have the same
///   length, and every member is equal.
/// - The hash combines the variant or length with every member's hash, in order.
fn derive(types: &TypeTable, is_hash: bool, ty: &Ty) -> Func {
    let (u64_ty, usize_ty, tag_ty) = (Ty::Int(IntTy::U64), Ty::Int(IntTy::Usize), Ty::Int(IntTy::U32));
    let arity = if is_hash { 1 } else { 2 };
    let mut d = Derive { locals: Vec::new(), is_hash, arity, acc: 0 };
    for _ in 0..arity {
        d.local(ty);
    }
    let param = |local| Place { local, proj: Vec::new() };
    let mut body = Vec::new();
    // Stops comparing when two tags or lengths differ, or starts the hash with one.
    let start = |d: &mut Derive, body: &mut Vec<Stmt>, parts: &[Operand], part_ty: &Ty| {
        if is_hash {
            d.acc = d.bind(body, &u64_ty, Rvalue::Hash(parts[0].clone(), part_ty.clone()));
        } else {
            let rv = Rvalue::Bin(BinOp::Ne, parts[0].clone(), parts[1].clone(), part_ty.clone());
            let differ = d.bind(body, &Ty::Bool, rv);
            body.push(stmt(StmtKind::If(Operand::Local(differ), vec![return_false()], Vec::new())));
        }
    };
    match ty {
        Ty::Struct(..) => {
            if is_hash {
                d.acc = d.bind(&mut body, &u64_ty, Rvalue::Use(Operand::Int(0, IntTy::U64)));
            }
            for (i, field) in types.members(ty).iter().enumerate() {
                d.member(&mut body, field, Proj::Field(i));
            }
        }
        Ty::Enum(id, args) => {
            let tags: Vec<Operand> =
                (0..arity).map(|p| Operand::Local(d.bind(&mut body, &tag_ty, Rvalue::Tag(param(p))))).collect();
            start(&mut d, &mut body, &tags, &tag_ty);
            let mut arms = Vec::new();
            for (variant, def) in types.enums[*id].variants.iter().enumerate() {
                let mut arm = Vec::new();
                for (field, payload) in def.payload.iter().enumerate() {
                    d.member(&mut arm, &payload.subst(args), Proj::Payload { variant, field });
                }
                if !arm.is_empty() {
                    arms.push((variant, arm));
                }
            }
            if !arms.is_empty() {
                body.push(stmt(StmtKind::Switch { tag: tags[0].clone(), arms, default: Some(Vec::new()) }));
            }
        }
        Ty::Array(elem, _) | Ty::Vec(elem) => {
            let lens: Vec<Operand> = match ty {
                Ty::Array(_, len) => vec![Operand::Int(*len as i128, IntTy::Usize); arity],
                _ => (0..arity).map(|p| Operand::Local(d.bind(&mut body, &usize_ty, Rvalue::Len(param(p))))).collect(),
            };
            // Arrays of one type always have the same length.
            if is_hash || matches!(ty, Ty::Vec(_)) {
                start(&mut d, &mut body, &lens, &usize_ty);
            }
            let index = d.local(&usize_ty);
            let mut each = Vec::new();
            d.member(&mut each, elem, Proj::Index(Operand::Local(index)));
            let start = Operand::Int(0, IntTy::Usize);
            body.push(stmt(StmtKind::ForRange { var: index, start, end: lens[0].clone(), body: each }));
        }
        _ => unreachable!("only structs, enums, arrays and `Vec`s have a derived `eq` or `hash`"),
    }
    let result = if is_hash { Operand::Local(d.acc) } else { Operand::Bool(true) };
    body.push(stmt(StmtKind::Return(Some(result))));
    Func {
        name: if is_hash { "hash" } else { "eq" }.to_string(),
        span: Span { start: 0, end: 0 },
        overloaded: true,
        builtin: true,
        type_params: 0,
        type_args: Vec::new(),
        params: arity,
        ret: if is_hash { u64_ty } else { Ty::Bool },
        locals: d.locals,
        body,
    }
}

fn stmt(kind: StmtKind) -> Stmt {
    Stmt { kind, line: 0 }
}

fn return_false() -> Stmt {
    stmt(StmtKind::Return(Some(Operand::Bool(false))))
}

/// A derived function being written. Its parameters are the first locals.
struct Derive {
    locals: Vec<Local>,
    is_hash: bool,
    arity: usize,
    /// The local that holds the hash so far.
    acc: LocalId,
}

impl Derive {
    fn local(&mut self, ty: &Ty) -> LocalId {
        self.locals.push(Local { name: None, ty: ty.clone(), by_ref: false });
        self.locals.len() - 1
    }

    fn bind(&mut self, out: &mut Vec<Stmt>, ty: &Ty, rv: Rvalue) -> LocalId {
        let id = self.local(ty);
        out.push(stmt(StmtKind::Let(id, rv)));
        id
    }

    /// Compares the member at `proj` of both parameters and returns `false`
    /// if they differ, or adds the member's hash to the hash so far.
    fn member(&mut self, out: &mut Vec<Stmt>, ty: &Ty, proj: Proj) {
        let values: Vec<Operand> = (0..self.arity)
            .map(|local| Operand::Local(self.bind(out, ty, Rvalue::Read(Place { local, proj: vec![proj.clone()] }))))
            .collect();
        // The compiler's own `eq` and `hash` are used directly; any other is
        // found like a function that a bound requires.
        let name = if self.is_hash { "hash" } else { "eq" };
        let ret = if self.is_hash { Ty::Int(IntTy::U64) } else { Ty::Bool };
        let rv = match ty {
            Ty::Int(_) | Ty::Bool | Ty::Str if self.is_hash => Rvalue::Hash(values[0].clone(), ty.clone()),
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str if !self.is_hash => {
                Rvalue::Bin(BinOp::Eq, values[0].clone(), values[1].clone(), ty.clone())
            }
            _ => Rvalue::Required {
                name: name.to_string(),
                params: vec![ty.clone(); self.arity],
                ret: ret.clone(),
                args: values.into_iter().map(Arg::Value).collect(),
            },
        };
        let result = Operand::Local(self.bind(out, &ret, rv));
        if self.is_hash {
            let mixed = self.bind(out, &ret, Rvalue::HashMix(Operand::Local(self.acc), result));
            let acc = Place { local: self.acc, proj: Vec::new() };
            out.push(stmt(StmtKind::Assign(acc, Operand::Local(mixed))));
        } else {
            out.push(stmt(StmtKind::If(result, Vec::new(), vec![return_false()])));
        }
    }
}

/// Applies `visit` to every call.
fn retarget_calls(
    stmts: &mut [Stmt],
    visit: &mut impl FnMut(&mut Rvalue) -> Result<(), Diag>,
) -> Result<(), Diag> {
    for stmt in stmts {
        match &mut stmt.kind {
            StmtKind::Let(_, rv) | StmtKind::Eval(rv) => visit(rv)?,
            StmtKind::If(_, then, els) => {
                retarget_calls(then, visit)?;
                retarget_calls(els, visit)?;
            }
            StmtKind::Loop(body) | StmtKind::ForRange { body, .. } => retarget_calls(body, visit)?,
            StmtKind::Switch { arms, default, .. } => {
                for (_, body) in arms {
                    retarget_calls(body, visit)?;
                }
                if let Some(body) = default {
                    retarget_calls(body, visit)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}
