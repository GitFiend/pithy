//! Monomorphization: one copy of each generic function per set of type
//! arguments it is called with.

use std::collections::HashMap;

use crate::diag::Diag;
use crate::ir::*;
use crate::types::Ty;

/// A generic function that calls itself with an ever larger type would need
/// infinitely many instances; past this nesting depth it is reported instead.
const MAX_TYPE_DEPTH: usize = 32;

pub fn monomorphize(program: Program) -> Result<Program, Diag> {
    let mut instances: HashMap<(FuncId, Vec<Ty>), FuncId> = HashMap::new();
    let mut work: Vec<(FuncId, Vec<Ty>)> = Vec::new();
    let mut out: Vec<Option<Func>> = Vec::new();

    // Every non-generic function is emitted, called or not.
    for (id, f) in program.funcs.iter().enumerate() {
        if f.type_params == 0 {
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
        retarget_calls(&mut f.body, &mut |callee, type_args| {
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
    })
}

/// Applies `visit` to the callee and type arguments of every call.
fn retarget_calls(
    stmts: &mut [Stmt],
    visit: &mut impl FnMut(&mut FuncId, &mut Vec<Ty>) -> Result<(), Diag>,
) -> Result<(), Diag> {
    for stmt in stmts {
        match &mut stmt.kind {
            StmtKind::Let(_, Rvalue::Call(callee, type_args, _))
            | StmtKind::Eval(Rvalue::Call(callee, type_args, _)) => visit(callee, type_args)?,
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
