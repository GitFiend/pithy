//! Monomorphization: one copy of each generic function per set of type
//! arguments it is called with.

use std::collections::HashMap;
use std::mem::take;

use crate::diag::Diag;
use crate::ir::*;
use crate::types::{Ty, instantiate};

/// A generic function that calls itself with an ever larger type would need
/// infinitely many instances; past this nesting depth it is reported instead.
const MAX_TYPE_DEPTH: usize = 32;

pub fn monomorphize(program: Program) -> Result<Program, Diag> {
    let mut instances: HashMap<(FuncId, Vec<Ty>), FuncId> = HashMap::new();
    let mut work: Vec<(FuncId, Vec<Ty>)> = Vec::new();
    let mut out: Vec<Option<Func>> = Vec::new();

    // Every non-generic function the program declares is emitted, called or not.
    for (id, f) in program.funcs.iter().enumerate() {
        if f.type_params == 0 && !f.builtin {
            instances.insert((id, Vec::new()), out.len());
            out.push(None);
            work.push((id, Vec::new()));
        }
    }
    let main = instances[&(program.main, Vec::new())];

    while let Some((src, args)) = work.pop() {
        let dst = instances[&(src, args.clone())];
        let mut f = program.funcs[src].clone();
        for local in &mut f.locals {
            local.ty = local.ty.subst(&args);
        }
        f.ret = f.ret.subst(&args);
        f.type_params = 0;
        let span = f.span;
        retarget_calls(&mut f.body, &mut |rv| {
            if let Rvalue::Required { name, params, ret, args: call_args } = rv {
                let params: Vec<Ty> = params.iter().map(|t| t.subst(&args)).collect();
                let (callee, type_args) = required(&program, name, &params, &ret.subst(&args));
                *rv = Rvalue::Call(callee, type_args, take(call_args));
            }
            let Rvalue::Call(callee, type_args, _) = rv else { return Ok(()) };
            let key: Vec<Ty> = type_args.iter().map(|t| t.subst(&args)).collect();
            if key.iter().any(|t| t.depth() > MAX_TYPE_DEPTH) {
                let msg = format!(
                    "calls from `{}` to `{}` need an endless series of ever larger types",
                    program.funcs[src].name, program.funcs[*callee].name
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

/// The function that a trait bound requires, now that the types are known,
/// and the type arguments to call it with. The checker has made sure that
/// one exists for every type a bounded parameter is given.
fn required(program: &Program, name: &str, params: &[Ty], ret: &Ty) -> (FuncId, Vec<Ty>) {
    let found = program.overloads.find(name, &params[0]).and_then(|id| {
        let f = &program.funcs[id];
        let own = f.locals[..f.params].iter().map(|l| &l.ty);
        instantiate(f.type_params, own, &f.ret, params, ret).map(|type_args| (id, type_args))
    });
    found.unwrap_or_else(|| panic!("no `{name}` for a type that passed its bound"))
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
