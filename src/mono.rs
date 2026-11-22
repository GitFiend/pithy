//! Monomorphization: one copy of each generic function per set of type
//! arguments it is called with.

use std::collections::HashMap;
use std::mem::take;

use crate::ast::BinOp;
use crate::diag::{Diag, Span};
use crate::ir::*;
use crate::types::{IntTy, Overloads, Ty, TypeTable, instantiate};

/// A generic function that calls itself with an ever larger type would need
/// infinitely many instances; past this nesting depth it is reported instead.
const MAX_TYPE_DEPTH: usize = 32;

pub fn monomorphize(mut program: Program) -> Result<Program, Diag> {
    let mut m = Mono {
        types: &program.types,
        overloads: &program.overloads,
        sources: take(&mut program.funcs),
        derived: HashMap::new(),
        instances: HashMap::new(),
        work: Vec::new(),
        out: Vec::new(),
        key_fns: HashMap::new(),
        drops: HashMap::new(),
    };

    // Every non-generic function the program declares is emitted, called or not.
    for id in 0..m.sources.len() {
        if m.sources[id].type_params == 0 && !m.sources[id].builtin {
            m.instance(id, Vec::new());
        }
    }
    let main = m.instances[&(program.main, Vec::new())];
    let init = program.init.map(|id| m.instances[&(id, Vec::new())]);
    let args_fn = program.args_fn.map(|id| m.instance(id, Vec::new()));

    while let Some((src, args)) = m.work.pop() {
        let dst = m.instances[&(src, args.clone())];
        let mut f = m.sources[src].clone();
        for local in &mut f.locals {
            local.ty = local.ty.subst(&args);
        }
        f.ret = f.ret.subst(&args);
        f.type_params = 0;
        // Every box is made by `shared`, whose result is a local, so these
        // are all the types whose `drop` a box could need.
        for local in &f.locals {
            if let Ty::Shared(inner) = &local.ty {
                m.drop_of(inner);
            }
        }
        // A map that is searched needs the `hash` and `eq` of its key type.
        for key in take(&mut f.map_keys) {
            let key = key.subst(&args);
            if m.key_fns.contains_key(&key) {
                continue;
            }
            let (hash, hash_args) =
                m.required("hash", std::slice::from_ref(&key), &Ty::Int(IntTy::U64));
            let (eq, eq_args) = m.required("eq", &[key.clone(), key.clone()], &Ty::Bool);
            let fns = KeyFns {
                hash: m.instance(hash, hash_args),
                eq: m.instance(eq, eq_args),
            };
            m.key_fns.insert(key, fns);
        }
        let span = f.span;
        retarget_calls(&mut f.body, &mut |rv| {
            if let Rvalue::Required {
                name,
                params,
                ret,
                args: call_args,
            } = rv
            {
                let params: Vec<Ty> = params.iter().map(|t| t.subst(&args)).collect();
                let (callee, type_args) = m.required(name, &params, &ret.subst(&args));
                *rv = Rvalue::Call(callee, type_args, take(call_args));
            }
            // A closure's function is compiled for the same types as the
            // function it was written in.
            let (Rvalue::Call(callee, type_args, _) | Rvalue::Closure(callee, type_args, ..)) = rv
            else {
                return Ok(());
            };
            let key: Vec<Ty> = type_args.iter().map(|t| t.subst(&args)).collect();
            if key.iter().any(|t| t.depth() > MAX_TYPE_DEPTH) {
                let msg = format!(
                    "calls from `{}` to `{}` need an endless series of ever larger types",
                    m.sources[src].name, m.sources[*callee].name
                );
                return Err(Diag::new(span, msg));
            }
            *callee = m.instance(*callee, key);
            type_args.clear();
            Ok(())
        })?;
        f.type_args = args;
        m.out[dst] = Some(f);
    }

    let drops = m
        .drops
        .iter()
        .filter_map(|(ty, id)| id.map(|id| (ty.clone(), id)))
        .collect();
    let (funcs, key_fns) = (m.out.into_iter().flatten().collect(), m.key_fns);
    Ok(Program {
        types: program.types,
        funcs,
        main,
        args_fn,
        globals: program.globals,
        init,
        option: program.option,
        overloads: program.overloads,
        key_fns,
        drops,
    })
}

struct Mono<'a> {
    types: &'a TypeTable,
    overloads: &'a Overloads,
    /// The functions to make instances of. Derived functions are added as
    /// they are first needed.
    sources: Vec<Func>,
    /// The derived `eq`, `hash` or `compare` of a type, as a source.
    derived: HashMap<(String, Ty), FuncId>,
    /// The instance made of a source for each set of type arguments.
    instances: HashMap<(FuncId, Vec<Ty>), FuncId>,
    /// The instances still to be made.
    work: Vec<(FuncId, Vec<Ty>)>,
    out: Vec<Option<Func>>,
    key_fns: HashMap<Ty, KeyFns>,
    /// For every type that some `Shared` holds: its `drop`, if it has one.
    drops: HashMap<Ty, Option<FuncId>>,
}

impl Mono<'_> {
    /// The instance of a source for the type arguments. A new one is made later.
    fn instance(&mut self, source: FuncId, type_args: Vec<Ty>) -> FuncId {
        let next = self.out.len();
        let id = *self
            .instances
            .entry((source, type_args.clone()))
            .or_insert(next);
        if id == next {
            self.out.push(None);
            self.work.push((source, type_args));
        }
        id
    }

    /// Finds the program's `drop` for a type that a `Shared` holds, if it
    /// has one, and has it compiled.
    fn drop_of(&mut self, ty: &Ty) {
        if self.drops.contains_key(ty) {
            return;
        }
        let found = self
            .overloads
            .find_for(self.types, "drop", ty)
            .and_then(|id| {
                let f = &self.sources[id];
                let own = f.locals[..f.params].iter().map(|l| &l.ty);
                let args = instantiate(
                    f.type_params,
                    own,
                    &f.ret,
                    std::slice::from_ref(ty),
                    &Ty::Unit,
                )?;
                Some(self.instance(id, args))
            });
        self.drops.insert(ty.clone(), found);
    }

    /// The source of the function with this name that takes these parameter
    /// types, and the type arguments that give it them.
    fn required(&mut self, name: &str, params: &[Ty], ret: &Ty) -> (FuncId, Vec<Ty>) {
        if let Some(id) = self.overloads.find_for(self.types, name, &params[0]) {
            return (id, type_args_for(&self.sources[id], params, ret));
        }
        // The checker allowed the call, so the function is one to derive.
        let key = (name.to_string(), params[0].clone());
        let id = match self.derived.get(&key) {
            Some(id) => *id,
            None => {
                self.sources.push(match name {
                    "compare" => derive_compare(&params[0], ret),
                    _ => derive(self.types, name == "hash", &params[0]),
                });
                self.derived.insert(key, self.sources.len() - 1);
                self.sources.len() - 1
            }
        };
        (id, Vec::new())
    }
}

/// The type arguments with which a function has the parameter and return
/// types that a bound requires. The checker has made sure they exist.
fn type_args_for(f: &Func, params: &[Ty], ret: &Ty) -> Vec<Ty> {
    let own = f.locals[..f.params].iter().map(|l| &l.ty);
    instantiate(f.type_params, own, &f.ret, params, ret)
        .unwrap_or_else(|| panic!("`{}` does not fit a type that passed its bound", f.name))
}

/// Writes `eq(a: T, b: T): bool` or `hash(x: T): u64` for a struct, an enum,
/// an array, a `Vec` or an `Rc`, from the `eq` or `hash` of its members:
///
/// - Two values are equal when they are the same variant, have the same
///   length, and every member is equal.
/// - The hash combines the variant or length with every member's hash, in order.
///
/// A `Map` gets only `eq`: two are equal when they have the same number of
/// entries and each key of one has an equal value in the other. So does a
/// `Shared`, which is equal only to a handle for the same box.
fn derive(types: &TypeTable, is_hash: bool, ty: &Ty) -> Func {
    let (u64_ty, usize_ty, tag_ty) = (
        Ty::Int(IntTy::U64),
        Ty::Int(IntTy::Usize),
        Ty::Int(IntTy::U32),
    );
    let arity = if is_hash { 1 } else { 2 };
    let mut d = Derive {
        locals: Vec::new(),
        is_hash,
        arity,
        acc: 0,
    };
    for _ in 0..arity {
        d.local(ty);
    }
    let param = |local| Place {
        local,
        proj: Vec::new(),
    };
    let mut body = Vec::new();
    let mut map_keys = Vec::new();
    // Stops comparing when two tags or lengths differ, or starts the hash with one.
    let start = |d: &mut Derive, body: &mut Vec<Stmt>, parts: &[Operand], part_ty: &Ty| {
        if is_hash {
            d.acc = d.bind(
                body,
                &u64_ty,
                Rvalue::Hash(parts[0].clone(), part_ty.clone()),
            );
        } else {
            let rv = Rvalue::Bin(
                BinOp::Ne,
                parts[0].clone(),
                parts[1].clone(),
                part_ty.clone(),
            );
            let differ = d.bind(body, &Ty::Bool, rv);
            body.push(stmt(StmtKind::If(
                Operand::Local(differ),
                vec![return_false()],
                Vec::new(),
            )));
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
            let tags: Vec<Operand> = (0..arity)
                .map(|p| Operand::Local(d.bind(&mut body, &tag_ty, Rvalue::Tag(param(p)))))
                .collect();
            start(&mut d, &mut body, &tags, &tag_ty);
            let mut arms = Vec::new();
            for (variant, def) in types.enums[*id].variants.iter().enumerate() {
                let mut arm = Vec::new();
                for (field, payload) in def.payload.iter().enumerate() {
                    d.member(
                        &mut arm,
                        &payload.subst(args),
                        Proj::Payload { variant, field },
                    );
                }
                if !arm.is_empty() {
                    arms.push((variant, arm));
                }
            }
            if !arms.is_empty() {
                body.push(stmt(StmtKind::Switch {
                    tag: tags[0].clone(),
                    arms,
                    default: Some(Vec::new()),
                }));
            }
        }
        Ty::Array(elem, _) | Ty::Vec(elem) => {
            let lens: Vec<Operand> = match ty {
                Ty::Array(_, len) => vec![Operand::Int(*len as i128, IntTy::Usize); arity],
                _ => (0..arity)
                    .map(|p| Operand::Local(d.bind(&mut body, &usize_ty, Rvalue::Len(param(p)))))
                    .collect(),
            };
            // Arrays of one type always have the same length.
            if is_hash || matches!(ty, Ty::Vec(_)) {
                start(&mut d, &mut body, &lens, &usize_ty);
            }
            let index = d.local(&usize_ty);
            let mut each = Vec::new();
            d.member(&mut each, elem, Proj::Index(Operand::Local(index)));
            let start = Operand::Int(0, IntTy::Usize);
            body.push(stmt(StmtKind::ForRange {
                var: index,
                start,
                end: lens[0].clone(),
                body: each,
            }));
        }
        Ty::Rc(inner) => {
            if is_hash {
                d.acc = d.bind(&mut body, &u64_ty, Rvalue::Use(Operand::Int(0, IntTy::U64)));
            }
            d.member(&mut body, inner, Proj::Deref);
        }
        // Two handles are equal when they are for the same box.
        Ty::Shared(_) | Ty::Ptr(_) => {
            let handles = [Operand::Local(0), Operand::Local(1)];
            start(&mut d, &mut body, &handles, ty);
        }
        Ty::Map(key, value) if !is_hash => {
            let lens: Vec<Operand> = (0..2)
                .map(|p| Operand::Local(d.bind(&mut body, &usize_ty, Rvalue::Len(param(p)))))
                .collect();
            start(&mut d, &mut body, &lens, &usize_ty);
            let slots = d.bind(&mut body, &usize_ty, Rvalue::MapSlots(param(0)));
            let index = d.local(&usize_ty);
            let slot = Operand::Local(index);
            let mut each = Vec::new();
            let live = d.bind(
                &mut each,
                &Ty::Bool,
                Rvalue::MapLive(param(0), slot.clone()),
            );
            each.push(stmt(StmtKind::If(
                Operand::Local(live),
                Vec::new(),
                vec![stmt(StmtKind::Continue)],
            )));
            let entry_key = Place {
                local: 0,
                proj: vec![Proj::SlotKey(slot.clone())],
            };
            let entry_key = Operand::Local(d.bind(&mut each, key, Rvalue::Read(entry_key)));
            let has = d.bind(
                &mut each,
                &Ty::Bool,
                Rvalue::MapHas(param(1), entry_key.clone()),
            );
            each.push(stmt(StmtKind::If(
                Operand::Local(has),
                Vec::new(),
                vec![return_false()],
            )));
            let values = vec![
                Place {
                    local: 0,
                    proj: vec![Proj::SlotValue(slot)],
                },
                Place {
                    local: 1,
                    proj: vec![Proj::Key(entry_key)],
                },
            ];
            d.compare(&mut each, value, values);
            let start = Operand::Int(0, IntTy::Usize);
            body.push(stmt(StmtKind::ForRange {
                var: index,
                start,
                end: Operand::Local(slots),
                body: each,
            }));
            map_keys.push((**key).clone());
        }
        _ => unreachable!("this type has no derived `eq` or `hash`"),
    }
    let result = if is_hash {
        Operand::Local(d.acc)
    } else {
        Operand::Bool(true)
    };
    body.push(stmt(StmtKind::Return(Some(result))));
    // The `eq` and `hash` of a recursive type call themselves once per level.
    body.insert(0, stmt(StmtKind::StackCheck));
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
        map_keys,
        captures: None,
        boxed: false,
        extern_sym: None,
    }
}

/// Writes `compare(a: T, b: T): Order` for an array, from the `compare` of
/// its elements: the first pair that is not `Equal` decides, and two arrays
/// whose elements are all equal are `Equal`.
fn derive_compare(ty: &Ty, order: &Ty) -> Func {
    let Ty::Array(elem, len) = ty else {
        unreachable!("only an array has a derived `compare`")
    };
    let (usize_ty, tag_ty) = (Ty::Int(IntTy::Usize), Ty::Int(IntTy::U32));
    let mut d = Derive {
        locals: Vec::new(),
        is_hash: false,
        arity: 2,
        acc: 0,
    };
    d.local(ty);
    d.local(ty);
    let index = d.local(&usize_ty);
    let mut each = Vec::new();
    let values: Vec<Operand> = (0..2)
        .map(|local| {
            let place = Place {
                local,
                proj: vec![Proj::Index(Operand::Local(index))],
            };
            Operand::Local(d.bind(&mut each, elem, Rvalue::Read(place)))
        })
        .collect();
    let result = d.bind(
        &mut each,
        order,
        Rvalue::Required {
            name: "compare".to_string(),
            params: vec![(**elem).clone(); 2],
            ret: order.clone(),
            args: values.into_iter().map(Arg::Value).collect(),
        },
    );
    let whole = Place {
        local: result,
        proj: Vec::new(),
    };
    let tag = d.bind(&mut each, &tag_ty, Rvalue::Tag(whole));
    // The variants are `Less`, `Equal` and `Greater`, in that order.
    let decided = d.bind(
        &mut each,
        &Ty::Bool,
        Rvalue::Bin(
            BinOp::Ne,
            Operand::Local(tag),
            Operand::Int(1, IntTy::U32),
            tag_ty,
        ),
    );
    each.push(stmt(StmtKind::If(
        Operand::Local(decided),
        vec![stmt(StmtKind::Return(Some(Operand::Local(result))))],
        Vec::new(),
    )));
    let mut body = vec![stmt(StmtKind::ForRange {
        var: index,
        start: Operand::Int(0, IntTy::Usize),
        end: Operand::Int(*len as i128, IntTy::Usize),
        body: each,
    })];
    let equal = d.bind(&mut body, order, Rvalue::Variant(1, Vec::new()));
    body.push(stmt(StmtKind::Return(Some(Operand::Local(equal)))));
    Func {
        name: "compare".to_string(),
        span: Span { start: 0, end: 0 },
        overloaded: true,
        builtin: true,
        type_params: 0,
        type_args: Vec::new(),
        params: 2,
        ret: order.clone(),
        locals: d.locals,
        body,
        map_keys: Vec::new(),
        captures: None,
        boxed: false,
        extern_sym: None,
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
        self.locals.push(Local {
            name: None,
            ty: ty.clone(),
            by_ref: false,
            guard: false,
        });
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
        let places = (0..self.arity)
            .map(|local| Place {
                local,
                proj: vec![proj.clone()],
            })
            .collect();
        self.compare(out, ty, places);
    }

    /// The same for a member that is found at one place in each parameter.
    fn compare(&mut self, out: &mut Vec<Stmt>, ty: &Ty, places: Vec<Place>) {
        let values: Vec<Operand> = places
            .into_iter()
            .map(|place| Operand::Local(self.bind(out, ty, Rvalue::Read(place))))
            .collect();
        // The compiler's own `eq` and `hash` are used directly; any other is
        // found like a function that a bound requires.
        let name = if self.is_hash { "hash" } else { "eq" };
        let ret = if self.is_hash {
            Ty::Int(IntTy::U64)
        } else {
            Ty::Bool
        };
        let rv = match ty {
            Ty::Int(_) | Ty::Bool | Ty::Str if self.is_hash => {
                Rvalue::Hash(values[0].clone(), ty.clone())
            }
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
            let acc = Place {
                local: self.acc,
                proj: Vec::new(),
            };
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
            StmtKind::Loop(body) | StmtKind::ForRange { body, .. } | StmtKind::Block(body) => {
                retarget_calls(body, visit)?
            }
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
