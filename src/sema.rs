//! Name resolution, type checking, the exclusivity check, and lowering to IR,
//! in one pass over each function body.
//!
//! Inference is deliberately small: a `let` takes the type of its initialiser,
//! and a numeric literal takes the type its context asks for (`hint`), falling
//! back to `i32` or `f64`. Nothing else is inferred.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::*;
use crate::diag::{Diag, SourceMap, Span};
use crate::ir::{self, LocalId, Operand, Place, Proj, Rvalue};
use crate::types::*;

struct ParamSig {
    ty: Ty,
    is_mut: bool,
}

struct Sig {
    params: Vec<ParamSig>,
    ret: Ty,
}

struct Globals<'a> {
    sm: &'a SourceMap<'a>,
    types: HashMap<String, Ty>,
    tt: TypeTable,
    funcs: HashMap<String, ir::FuncId>,
    sigs: Vec<Sig>,
}

pub fn check(module: &Module, sm: &SourceMap) -> Result<ir::Program, Vec<Diag>> {
    let mut diags = Vec::new();
    let mut g = Globals {
        sm,
        types: HashMap::new(),
        tt: TypeTable::default(),
        funcs: HashMap::new(),
        sigs: Vec::new(),
    };

    // Type names first, so declarations can refer to each other in any order.
    let mut declared: Vec<Option<Ty>> = Vec::new();
    for item in &module.items {
        let name = match item {
            Item::Struct(s) => &s.name,
            Item::Enum(e) => &e.name,
            Item::Func(_) => {
                declared.push(None);
                continue;
            }
        };
        if Ty::primitive(&name.name).is_some() || g.types.contains_key(&name.name) {
            diags.push(Diag::new(name.span, format!("type `{}` is already defined", name.name)));
            declared.push(None);
            continue;
        }
        let ty = match item {
            Item::Struct(_) => {
                g.tt.structs.push(StructDef { name: name.name.clone(), fields: Vec::new() });
                Ty::Struct(g.tt.structs.len() - 1)
            }
            _ => {
                g.tt.enums.push(EnumDef { name: name.name.clone(), variants: Vec::new() });
                Ty::Enum(g.tt.enums.len() - 1)
            }
        };
        g.types.insert(name.name.clone(), ty.clone());
        declared.push(Some(ty));
    }

    for (item, ty) in module.items.iter().zip(&declared) {
        match (item, ty) {
            (Item::Struct(s), Some(Ty::Struct(id))) => {
                let mut fields: Vec<(String, Ty)> = Vec::new();
                for (fname, fty) in &s.fields {
                    if fields.iter().any(|(n, _)| *n == fname.name) {
                        diags.push(Diag::new(fname.span, format!("duplicate field `{}`", fname.name)));
                        continue;
                    }
                    fields.push((fname.name.clone(), resolve_type(&g.types, fty, &mut diags)));
                }
                g.tt.structs[*id].fields = fields;
            }
            (Item::Enum(e), Some(Ty::Enum(id))) => {
                let mut variants: Vec<VariantDef> = Vec::new();
                for v in &e.variants {
                    if variants.iter().any(|d| d.name == v.name.name) {
                        diags.push(Diag::new(v.name.span, format!("duplicate variant `{}`", v.name.name)));
                        continue;
                    }
                    let payload = v.payload.iter().map(|t| resolve_type(&g.types, t, &mut diags)).collect();
                    variants.push(VariantDef { name: v.name.name.clone(), payload });
                }
                g.tt.enums[*id].variants = variants;
            }
            _ => {}
        }
    }

    // A type stored inline inside itself would have infinite size.
    let mut state = HashMap::new();
    for (item, ty) in module.items.iter().zip(&declared) {
        let (Some(ty), Item::Struct(StructDecl { name, .. }) | Item::Enum(EnumDecl { name, .. })) = (ty, item)
        else {
            continue;
        };
        if contains_itself(ty, &g.tt, &mut state) {
            diags.push(Diag::new(
                name.span,
                format!("type `{}` contains itself by value; recursive types are not supported yet", name.name),
            ));
        }
    }

    let mut func_decls: Vec<&FuncDecl> = Vec::new();
    for item in &module.items {
        let Item::Func(f) = item else { continue };
        if f.name.name == "print" || g.funcs.contains_key(&f.name.name) {
            diags.push(Diag::new(f.name.span, format!("function `{}` is already defined", f.name.name)));
            continue;
        }
        let params = f
            .params
            .iter()
            .map(|p| ParamSig { ty: resolve_type(&g.types, &p.ty, &mut diags), is_mut: p.is_mut })
            .collect();
        let ret = f.ret.as_ref().map_or(Ty::Unit, |t| resolve_type(&g.types, t, &mut diags));
        g.funcs.insert(f.name.name.clone(), g.sigs.len());
        g.sigs.push(Sig { params, ret });
        func_decls.push(f);
    }

    let mut funcs = Vec::new();
    for (id, f) in func_decls.iter().enumerate() {
        funcs.push(check_func(&g, f, id, &mut diags));
    }

    let main = match g.funcs.get("main") {
        Some(&id) => {
            if !g.sigs[id].params.is_empty() || g.sigs[id].ret != Ty::Unit {
                diags.push(Diag::new(
                    func_decls[id].name.span,
                    "`main` takes no parameters and returns no value",
                ));
            }
            id
        }
        None => {
            let end = sm.src.len() as u32;
            diags.push(Diag::new(Span { start: end, end }, "no `main` function"));
            0
        }
    };

    if diags.is_empty() {
        Ok(ir::Program { types: g.tt, funcs, main })
    } else {
        diags.sort_by_key(|d| d.span.start);
        Err(diags)
    }
}

fn resolve_type(types: &HashMap<String, Ty>, t: &TypeExpr, diags: &mut Vec<Diag>) -> Ty {
    match t {
        TypeExpr::Name(id) => {
            if let Some(ty) = Ty::primitive(&id.name).or_else(|| types.get(&id.name).cloned()) {
                ty
            } else {
                diags.push(Diag::new(id.span, format!("unknown type `{}`", id.name)));
                Ty::Error
            }
        }
        TypeExpr::Array(elem, len, span) => {
            let elem = resolve_type(types, elem, diags);
            if *len == 0 {
                diags.push(Diag::new(*span, "zero-length arrays are not supported yet"));
                return Ty::Error;
            }
            if elem == Ty::Error { Ty::Error } else { Ty::Array(Rc::new(elem), *len) }
        }
    }
}

/// Depth-first search over inline containment. `state` is 1 while a type is
/// being visited and 2 once it is known to be finite.
fn contains_itself(ty: &Ty, tt: &TypeTable, state: &mut HashMap<Ty, u8>) -> bool {
    match state.get(ty) {
        Some(1) => return true,
        Some(_) => return false,
        None => {}
    }
    state.insert(ty.clone(), 1);
    let members: Vec<&Ty> = match ty {
        Ty::Struct(id) => tt.structs[*id].fields.iter().map(|(_, t)| t).collect(),
        Ty::Enum(id) => tt.enums[*id].variants.iter().flat_map(|v| &v.payload).collect(),
        _ => Vec::new(),
    };
    let mut cyclic = false;
    for mut member in members {
        while let Ty::Array(elem, _) = member {
            member = elem;
        }
        if matches!(member, Ty::Struct(_) | Ty::Enum(_)) && contains_itself(member, tt, state) {
            cyclic = true;
            break;
        }
    }
    state.insert(ty.clone(), 2);
    cyclic
}

fn check_func(g: &Globals, f: &FuncDecl, id: ir::FuncId, diags: &mut Vec<Diag>) -> ir::Func {
    let sig = &g.sigs[id];
    let mut cx = FnCx {
        g,
        diags,
        locals: Vec::new(),
        vars: Vec::new(),
        scopes: vec![HashMap::new()],
        frozen: Vec::new(),
        loop_depth: 0,
        ret: sig.ret.clone(),
    };
    for (p, ps) in f.params.iter().zip(&sig.params) {
        let kind = if ps.is_mut { VarKind::MutParam } else { VarKind::Param };
        cx.declare(&p.name, ps.ty.clone(), kind);
    }
    let mut body = Vec::new();
    cx.block(&f.body, &mut body);
    if sig.ret != Ty::Unit && sig.ret != Ty::Error && !exits(&f.body, false) {
        let msg = format!(
            "function `{}` must return a value of type `{}` on every path",
            f.name.name,
            g.tt.name(&sig.ret)
        );
        cx.err(f.name.span, msg);
    }
    ir::Func {
        name: f.name.name.clone(),
        params: f.params.len(),
        ret: sig.ret.clone(),
        locals: cx.locals,
        body,
    }
}

/// Whether control never reaches the end of the block. With `loop_exits`,
/// `break` and `continue` count as leaving it.
fn exits(b: &Block, loop_exits: bool) -> bool {
    match b.stmts.last().map(|s| &s.kind) {
        Some(StmtKind::Return(_)) => true,
        Some(StmtKind::Break | StmtKind::Continue) => loop_exits,
        Some(StmtKind::If { then, els: Some(els), .. }) => exits(then, loop_exits) && exits(els, loop_exits),
        Some(StmtKind::Match { arms, .. }) => {
            !arms.is_empty() && arms.iter().all(|a| exits(&a.body, loop_exits))
        }
        _ => false,
    }
}

/// A numeric literal expression, which has no type of its own until its
/// context supplies one.
fn is_untyped(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary(UnOp::Neg, inner) => is_untyped(inner),
        ExprKind::Binary(op, l, r) => op.is_arithmetic() && is_untyped(l) && is_untyped(r),
        _ => false,
    }
}

/// Whether evaluating the expression can run user code, and so can change a
/// variable that an earlier operand has already read.
fn has_call(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { .. } | ExprKind::MethodCall { .. } => true,
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Name(_) => false,
        ExprKind::Field(base, _) | ExprKind::Unary(_, base) | ExprKind::Cast(base, _) => has_call(base),
        ExprKind::ArrayRepeat(value, _) => has_call(value),
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => has_call(a) || has_call(b),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, v)| has_call(v)),
        ExprKind::ArrayLit(elems) => elems.iter().any(has_call),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum VarKind {
    Let,
    Const,
    Param,
    MutParam,
    MatchBinding,
    LoopVar,
}

impl VarKind {
    fn writable(self) -> bool {
        matches!(self, VarKind::Let | VarKind::MutParam)
    }

    fn why_read_only(self, name: &str) -> String {
        match self {
            VarKind::Const => format!("`{name}` is declared with `const`"),
            VarKind::Param => format!("`{name}` is an immutable parameter; declare it `mut {name}` to change it"),
            VarKind::MatchBinding => format!("`{name}` is bound by a `match` pattern"),
            VarKind::LoopVar => format!("`{name}` is a loop variable"),
            VarKind::Let | VarKind::MutParam => unreachable!(),
        }
    }
}

#[derive(Clone, PartialEq)]
enum Step {
    Field(usize),
    /// Any index: two elements of one array are assumed to overlap.
    Index,
}

/// A root variable and the steps taken from it, as used by the exclusivity rule.
#[derive(Clone)]
struct Path {
    root: LocalId,
    steps: Vec<Step>,
}

/// Two paths overlap when one is a prefix of the other.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.root == b.root && a.steps.iter().zip(&b.steps).all(|(x, y)| x == y)
}

struct PlaceInfo {
    place: Place,
    ty: Ty,
    /// `None` when the root is a temporary rather than a variable.
    var: Option<(VarKind, String)>,
    path: Path,
}

struct FnCx<'a> {
    g: &'a Globals<'a>,
    diags: &'a mut Vec<Diag>,
    locals: Vec<ir::Local>,
    /// Kind of each local that is a source variable, parallel to `locals`.
    vars: Vec<Option<VarKind>>,
    scopes: Vec<HashMap<String, LocalId>>,
    /// Places borrowed by an enclosing `match`; writes to them are rejected.
    frozen: Vec<Path>,
    loop_depth: u32,
    ret: Ty,
}

fn bad() -> (Operand, Ty) {
    (Operand::Bool(false), Ty::Error)
}

impl<'a> FnCx<'a> {
    fn err(&mut self, span: Span, msg: impl Into<String>) {
        self.diags.push(Diag::new(span, msg));
    }

    fn name(&self, ty: &Ty) -> String {
        self.g.tt.name(ty)
    }

    fn push(&self, out: &mut Vec<ir::Stmt>, span: Span, kind: ir::StmtKind) {
        out.push(ir::Stmt { kind, line: self.g.sm.line(span.start) });
    }

    fn new_local(&mut self, name: Option<&str>, ty: Ty, var: Option<VarKind>) -> LocalId {
        self.locals.push(ir::Local {
            name: name.map(str::to_string),
            ty,
            by_ref: var == Some(VarKind::MutParam),
        });
        self.vars.push(var);
        self.locals.len() - 1
    }

    fn declare(&mut self, name: &Ident, ty: Ty, kind: VarKind) -> LocalId {
        if self.scopes.last().unwrap().contains_key(&name.name) {
            self.err(name.span, format!("`{}` is already declared in this scope", name.name));
        }
        let id = self.new_local(Some(&name.name), ty, Some(kind));
        self.scopes.last_mut().unwrap().insert(name.name.clone(), id);
        id
    }

    fn lookup(&self, name: &str) -> Option<LocalId> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    /// Stores an rvalue in a fresh temporary.
    fn temp(&mut self, out: &mut Vec<ir::Stmt>, ty: Ty, rv: Rvalue, span: Span) -> Operand {
        let id = self.new_local(None, ty, None);
        self.push(out, span, ir::StmtKind::Let(id, rv));
        Operand::Local(id)
    }

    /// Copies a variable operand into a temporary when `needed`, so that code
    /// evaluated later cannot change the value that was read.
    fn pin(&mut self, op: Operand, ty: &Ty, needed: bool, span: Span, out: &mut Vec<ir::Stmt>) -> Operand {
        match op {
            Operand::Local(id) if needed && self.vars[id].is_some_and(VarKind::writable) => {
                self.temp(out, ty.clone(), Rvalue::Use(op), span)
            }
            _ => op,
        }
    }

    fn expect(&mut self, got: &Ty, want: &Ty, span: Span) {
        if got != want && *got != Ty::Error && *want != Ty::Error {
            let msg = if *got == Ty::Unit {
                format!("expected `{}`, but this call returns no value", self.name(want))
            } else {
                format!("expected `{}`, found `{}`", self.name(want), self.name(got))
            };
            self.err(span, msg);
        }
    }

    fn resolve(&mut self, t: &TypeExpr) -> Ty {
        resolve_type(&self.g.types, t, self.diags)
    }

    /// An enum named by a bare identifier that no variable shadows.
    fn enum_named(&self, e: &Expr) -> Option<usize> {
        let ExprKind::Name(n) = &e.kind else { return None };
        if self.lookup(n).is_some() {
            return None;
        }
        match self.g.types.get(n) {
            Some(Ty::Enum(id)) => Some(*id),
            _ => None,
        }
    }

    // ---- statements ----

    fn block(&mut self, b: &Block, out: &mut Vec<ir::Stmt>) {
        self.scopes.push(HashMap::new());
        for s in &b.stmts {
            self.stmt(s, out);
        }
        self.scopes.pop();
    }

    fn stmt(&mut self, s: &Stmt, out: &mut Vec<ir::Stmt>) {
        match &s.kind {
            StmtKind::Let { name, is_const, ty, init } => {
                let want = ty.as_ref().map(|t| self.resolve(t));
                let (op, got) = self.expr(init, want.as_ref(), out);
                let ty = match want {
                    Some(want) => {
                        self.expect(&got, &want, init.span);
                        want
                    }
                    None => got,
                };
                let ty = if ty == Ty::Unit {
                    self.err(init.span, "this call returns no value");
                    Ty::Error
                } else {
                    ty
                };
                let kind = if *is_const { VarKind::Const } else { VarKind::Let };
                let id = self.declare(name, ty, kind);
                self.push(out, s.span, ir::StmtKind::Let(id, Rvalue::Use(op)));
            }
            StmtKind::LetElse { pat, init, else_block } => self.let_else(pat, init, else_block, s.span, out),
            StmtKind::Assign { target, op, value } => self.assign(target, *op, value, s.span, out),
            StmtKind::Expr(e) => {
                if !matches!(e.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) {
                    self.err(e.span, "this expression is not used; only calls can be statements");
                }
                self.expr(e, None, out);
            }
            StmtKind::If { cond, then, els } => {
                let (c, ty) = self.expr(cond, Some(&Ty::Bool), out);
                self.expect(&ty, &Ty::Bool, cond.span);
                let mut then_ir = Vec::new();
                self.block(then, &mut then_ir);
                let mut else_ir = Vec::new();
                if let Some(els) = els {
                    self.block(els, &mut else_ir);
                }
                self.push(out, s.span, ir::StmtKind::If(c, then_ir, else_ir));
            }
            StmtKind::While { cond, body } => {
                // The condition is re-evaluated at the top of each iteration.
                let mut body_ir = Vec::new();
                let (c, ty) = self.expr(cond, Some(&Ty::Bool), &mut body_ir);
                self.expect(&ty, &Ty::Bool, cond.span);
                let stop = vec![ir::Stmt { kind: ir::StmtKind::Break, line: self.g.sm.line(cond.span.start) }];
                self.push(&mut body_ir, cond.span, ir::StmtKind::If(c, Vec::new(), stop));
                self.loop_depth += 1;
                self.block(body, &mut body_ir);
                self.loop_depth -= 1;
                self.push(out, s.span, ir::StmtKind::Loop(body_ir));
            }
            StmtKind::For { var, start, end, body } => {
                let ((lo, lo_ty), (hi, hi_ty)) = self.pair(start, end, None, out);
                let ty = if !matches!(lo_ty, Ty::Int(_) | Ty::Error) {
                    let msg = format!("range bounds must be integers, found `{}`", self.name(&lo_ty));
                    self.err(start.span, msg);
                    Ty::Error
                } else {
                    self.expect(&hi_ty, &lo_ty, end.span);
                    lo_ty
                };
                // The end is evaluated once, so the body cannot move it.
                let hi = self.pin(hi, &hi_ty, true, end.span, out);
                self.scopes.push(HashMap::new());
                let id = self.declare(var, ty, VarKind::LoopVar);
                let mut body_ir = Vec::new();
                self.loop_depth += 1;
                self.block(body, &mut body_ir);
                self.loop_depth -= 1;
                self.scopes.pop();
                let kind = ir::StmtKind::ForRange { var: id, start: lo, end: hi, body: body_ir };
                self.push(out, s.span, kind);
            }
            StmtKind::Match { scrutinee, arms } => self.match_stmt(scrutinee, arms, s.span, out),
            StmtKind::Return(value) => {
                let ret = self.ret.clone();
                let op = match value {
                    Some(e) if ret == Ty::Unit => {
                        self.err(e.span, "this function has no return type, so it cannot return a value");
                        self.expr(e, None, out);
                        None
                    }
                    Some(e) => {
                        let (op, ty) = self.expr(e, Some(&ret), out);
                        self.expect(&ty, &ret, e.span);
                        Some(op)
                    }
                    None => {
                        if ret != Ty::Unit && ret != Ty::Error {
                            let msg = format!("`return` needs a value of type `{}`", self.name(&ret));
                            self.err(s.span, msg);
                        }
                        None
                    }
                };
                self.push(out, s.span, ir::StmtKind::Return(op));
            }
            StmtKind::Break | StmtKind::Continue => {
                let is_break = matches!(s.kind, StmtKind::Break);
                if self.loop_depth == 0 {
                    let word = if is_break { "break" } else { "continue" };
                    self.err(s.span, format!("`{word}` outside of a loop"));
                }
                let kind = if is_break { ir::StmtKind::Break } else { ir::StmtKind::Continue };
                self.push(out, s.span, kind);
            }
        }
    }

    fn assign(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, span: Span, out: &mut Vec<ir::Stmt>) {
        let Some(pi) = self.lower_place(target, has_call(value), out) else {
            self.expr(value, None, out);
            return;
        };
        self.check_writable(&pi, target.span, "assign to");
        match op {
            None => {
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                self.expect(&vty, &pi.ty, value.span);
                self.push(out, span, ir::StmtKind::Assign(pi.place, v));
            }
            Some(op) => {
                let current = self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place.clone()), span);
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                let (result, _) = self.bin_result(op, current, &pi.ty, v, &vty, span, out);
                self.push(out, span, ir::StmtKind::Assign(pi.place, result));
            }
        }
    }

    /// Reports an error unless the place may be written: it must be rooted in
    /// a `let` variable or `mut` parameter, and not borrowed by a `match`.
    fn check_writable(&mut self, pi: &PlaceInfo, span: Span, action: &str) {
        let Some((kind, name)) = &pi.var else {
            self.err(span, format!("cannot {action} a temporary value; a variable, field or element is needed"));
            return;
        };
        if !kind.writable() {
            let why = kind.why_read_only(name);
            self.err(span, format!("cannot {action} this place: {why}"));
        } else if self.frozen.iter().any(|f| overlaps(f, &pi.path)) {
            self.err(
                span,
                format!("cannot {action} this place: `{name}` is borrowed by the enclosing `match`"),
            );
        }
    }

    /// Checks a variant pattern against an enum type and returns the variant
    /// index and its bindings.
    fn variant_pattern<'p>(&mut self, pat: &'p Pattern, eid: usize) -> Option<(usize, &'p [Option<Ident>])> {
        let PatKind::Variant { enum_name, variant, bindings } = &pat.kind else {
            return None;
        };
        let def = &self.g.tt.enums[eid];
        if enum_name.name != def.name {
            let msg = format!("this pattern is for `{}`, but the value is a `{}`", enum_name.name, def.name);
            self.err(enum_name.span, msg);
            return None;
        }
        let Some(idx) = def.variants.iter().position(|v| v.name == variant.name) else {
            self.err(variant.span, format!("enum `{}` has no variant `{}`", def.name, variant.name));
            return None;
        };
        let arity = def.variants[idx].payload.len();
        if bindings.len() != arity {
            let msg = format!(
                "`{}.{}` holds {} value(s), but the pattern binds {}",
                def.name,
                variant.name,
                arity,
                bindings.len()
            );
            self.err(pat.span, msg);
            return None;
        }
        Some((idx, bindings))
    }

    /// Copies the payload fields of `place` into new variables in the current scope.
    fn bind_payload(
        &mut self,
        place: &Place,
        eid: usize,
        variant: usize,
        bindings: &[Option<Ident>],
        kind: VarKind,
        out: &mut Vec<ir::Stmt>,
    ) {
        let g = self.g;
        for (field, binding) in bindings.iter().enumerate() {
            let Some(binding) = binding else { continue };
            let ty = g.tt.enums[eid].variants[variant].payload[field].clone();
            let id = self.declare(binding, ty, kind);
            let mut src = place.clone();
            src.proj.push(Proj::Payload { variant, field });
            self.push(out, binding.span, ir::StmtKind::Let(id, Rvalue::Read(src)));
        }
    }

    fn let_else(&mut self, pat: &Pattern, init: &Expr, else_block: &Block, span: Span, out: &mut Vec<ir::Stmt>) {
        let (op, ty) = self.expr(init, None, out);
        let mut else_ir = Vec::new();
        self.block(else_block, &mut else_ir);
        if !exits(else_block, true) {
            self.err(
                else_block.span,
                "the `else` block of a `let` pattern must end with `return`, `break` or `continue`",
            );
        }
        let (eid, local) = match (&ty, &op) {
            (Ty::Enum(eid), Operand::Local(local)) => (*eid, *local),
            (Ty::Error, _) => return,
            _ => {
                let msg = format!("a `let` pattern needs an enum value, found `{}`", self.name(&ty));
                self.err(init.span, msg);
                return;
            }
        };
        let Some((variant, bindings)) = self.variant_pattern(pat, eid) else { return };
        let place = Place { local, proj: Vec::new() };
        let tag_ty = Ty::Int(IntTy::U32);
        let tag = self.temp(out, tag_ty.clone(), Rvalue::Tag(place.clone()), span);
        let wanted = Operand::Int(variant as i128, IntTy::U32);
        let differs = self.temp(out, Ty::Bool, Rvalue::Bin(BinOp::Ne, tag, wanted, tag_ty), span);
        self.push(out, span, ir::StmtKind::If(differs, else_ir, Vec::new()));
        // The bindings are copies, so they stay valid if `init` is changed later.
        self.bind_payload(&place, eid, variant, bindings, VarKind::Let, out);
    }

    fn match_stmt(&mut self, scrutinee: &Expr, arms: &[Arm], span: Span, out: &mut Vec<ir::Stmt>) {
        let Some(pi) = self.lower_place(scrutinee, false, out) else { return };
        let eid = match &pi.ty {
            Ty::Enum(eid) => *eid,
            other => {
                let msg = format!("`match` needs an enum value, found `{}`", self.name(other));
                self.err(scrutinee.span, msg);
                return;
            }
        };
        // Arm bindings borrow the scrutinee, so it may not change inside the arms.
        let freezes = pi.var.is_some();
        if freezes {
            self.frozen.push(pi.path.clone());
        }
        let tag = self.temp(out, Ty::Int(IntTy::U32), Rvalue::Tag(pi.place.clone()), span);
        let g = self.g;
        let def = &g.tt.enums[eid];
        let mut seen = vec![false; def.variants.len()];
        let mut arms_ir = Vec::new();
        let mut default = None;
        for arm in arms {
            if default.is_some() {
                self.err(arm.pat.span, "this arm is unreachable: it follows a `_` arm");
            }
            let mut body = Vec::new();
            self.scopes.push(HashMap::new());
            let mut variant = None;
            if let PatKind::Variant { .. } = arm.pat.kind
                && let Some((idx, bindings)) = self.variant_pattern(&arm.pat, eid)
            {
                if seen[idx] {
                    self.err(arm.pat.span, "this arm is unreachable: the variant is already matched");
                }
                seen[idx] = true;
                self.bind_payload(&pi.place, eid, idx, bindings, VarKind::MatchBinding, &mut body);
                variant = Some(idx);
            }
            self.block(&arm.body, &mut body);
            self.scopes.pop();
            match (&arm.pat.kind, variant) {
                (PatKind::Wildcard, _) => default = default.or(Some(body)),
                (_, Some(idx)) => arms_ir.push((idx, body)),
                _ => {}
            }
        }
        if freezes {
            self.frozen.pop();
        }
        if default.is_none() && seen.contains(&false) {
            let missing: Vec<String> = def
                .variants
                .iter()
                .zip(&seen)
                .filter(|(_, seen)| !**seen)
                .map(|(v, _)| format!("`{}.{}`", def.name, v.name))
                .collect();
            self.err(span, format!("`match` does not cover {}", missing.join(", ")));
        }
        self.push(out, span, ir::StmtKind::Switch { tag, arms: arms_ir, default });
    }

    // ---- expressions ----

    /// Lowers an expression to a value. `hint` is the type the context wants;
    /// only numeric literals use it.
    fn expr(&mut self, e: &Expr, hint: Option<&Ty>, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        match &e.kind {
            ExprKind::Int(v) => self.int_literal(*v as i128, hint, e.span),
            ExprKind::Float(v) => {
                let ft = match hint {
                    Some(Ty::Float(ft)) => *ft,
                    _ => FloatTy::F64,
                };
                (Operand::Float(*v, ft), Ty::Float(ft))
            }
            ExprKind::Bool(b) => (Operand::Bool(*b), Ty::Bool),
            ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Index(..) => {
                let Some(pi) = self.lower_place(e, false, out) else { return bad() };
                if pi.place.proj.is_empty() && !self.locals[pi.place.local].by_ref {
                    (Operand::Local(pi.place.local), pi.ty)
                } else {
                    (self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place), e.span), pi.ty)
                }
            }
            ExprKind::Unary(UnOp::Neg, inner) => {
                if let ExprKind::Int(v) = inner.kind {
                    return self.int_literal(-(v as i128), hint, e.span);
                }
                let (op, ty) = self.expr(inner, hint, out);
                match ty {
                    Ty::Int(t) if t.signed() => (self.temp(out, ty.clone(), Rvalue::Neg(op, ty.clone()), e.span), ty),
                    Ty::Float(_) => (self.temp(out, ty.clone(), Rvalue::Neg(op, ty.clone()), e.span), ty),
                    Ty::Error => bad(),
                    _ => {
                        let msg = format!("cannot negate a value of type `{}`", self.name(&ty));
                        self.err(e.span, msg);
                        bad()
                    }
                }
            }
            ExprKind::Unary(UnOp::Not, inner) => {
                let (op, ty) = self.expr(inner, Some(&Ty::Bool), out);
                self.expect(&ty, &Ty::Bool, inner.span);
                (self.temp(out, Ty::Bool, Rvalue::Not(op), e.span), Ty::Bool)
            }
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), lhs, rhs) => {
                // Short-circuit: the right side runs only when the left side does not decide.
                let (l, lty) = self.expr(lhs, Some(&Ty::Bool), out);
                self.expect(&lty, &Ty::Bool, lhs.span);
                let result = self.new_local(None, Ty::Bool, None);
                self.push(out, e.span, ir::StmtKind::Let(result, Rvalue::Use(l)));
                let mut rest = Vec::new();
                let (r, rty) = self.expr(rhs, Some(&Ty::Bool), &mut rest);
                self.expect(&rty, &Ty::Bool, rhs.span);
                let place = Place { local: result, proj: Vec::new() };
                self.push(&mut rest, e.span, ir::StmtKind::Assign(place, r));
                let kind = if *op == BinOp::And {
                    ir::StmtKind::If(Operand::Local(result), rest, Vec::new())
                } else {
                    ir::StmtKind::If(Operand::Local(result), Vec::new(), rest)
                };
                self.push(out, e.span, kind);
                (Operand::Local(result), Ty::Bool)
            }
            ExprKind::Binary(op, lhs, rhs) => {
                let hint = if op.is_arithmetic() { hint } else { None };
                let ((l, lty), (r, rty)) = self.pair(lhs, rhs, hint, out);
                self.bin_result(*op, l, &lty, r, &rty, e.span, out)
            }
            ExprKind::Cast(inner, ty) => {
                let (op, from) = self.expr(inner, None, out);
                let to = self.resolve(ty);
                if from == Ty::Error || to == Ty::Error {
                    bad()
                } else if !from.is_numeric() || !to.is_numeric() {
                    let msg = format!("cannot convert `{}` to `{}`", self.name(&from), self.name(&to));
                    self.err(e.span, msg);
                    bad()
                } else if from == to {
                    (op, to)
                } else {
                    let rv = Rvalue::Cast { value: op, from, to: to.clone() };
                    (self.temp(out, to.clone(), rv, e.span), to)
                }
            }
            ExprKind::Call { callee, args } => {
                if callee.name == "print" {
                    return self.print(args, e.span, out);
                }
                self.call(callee, None, args, e.span, out)
            }
            ExprKind::MethodCall { recv, name, args } => {
                if let Some(eid) = self.enum_named(recv) {
                    return self.variant(eid, name, args, e.span, out);
                }
                self.call(name, Some(recv), args, e.span, out)
            }
            ExprKind::StructLit { name, fields } => self.struct_literal(name, fields, e.span, out),
            ExprKind::ArrayLit(elems) => {
                let Some((first, rest)) = elems.split_first() else {
                    self.err(e.span, "an empty array literal is not supported yet");
                    return bad();
                };
                let elem_hint = match hint {
                    Some(Ty::Array(elem, _)) => Some((**elem).clone()),
                    _ => None,
                };
                let (op, elem_ty) = self.expr(first, elem_hint.as_ref(), out);
                let mut ops = vec![self.pin(op, &elem_ty, rest.iter().any(has_call), first.span, out)];
                for (i, elem) in rest.iter().enumerate() {
                    let (op, ty) = self.expr(elem, Some(&elem_ty), out);
                    self.expect(&ty, &elem_ty, elem.span);
                    ops.push(self.pin(op, &ty, rest[i + 1..].iter().any(has_call), elem.span, out));
                }
                self.array_value(elem_ty, elems.len() as u64, Rvalue::Array(ops), e.span, out)
            }
            ExprKind::ArrayRepeat(value, len) => {
                if *len == 0 {
                    self.err(e.span, "zero-length arrays are not supported yet");
                    return bad();
                }
                let elem_hint = match hint {
                    Some(Ty::Array(elem, _)) => Some((**elem).clone()),
                    _ => None,
                };
                let (op, elem_ty) = self.expr(value, elem_hint.as_ref(), out);
                self.array_value(elem_ty, *len, Rvalue::Repeat(op, *len), e.span, out)
            }
        }
    }

    fn array_value(&mut self, elem: Ty, len: u64, rv: Rvalue, span: Span, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        match elem {
            Ty::Error => bad(),
            Ty::Unit => {
                self.err(span, "array elements must be values, but this call returns no value");
                bad()
            }
            _ => {
                let ty = Ty::Array(Rc::new(elem), len);
                (self.temp(out, ty.clone(), rv, span), ty)
            }
        }
    }

    fn int_literal(&mut self, v: i128, hint: Option<&Ty>, span: Span) -> (Operand, Ty) {
        let t = match hint {
            Some(Ty::Float(ft)) => return (Operand::Float(v as f64, *ft), Ty::Float(*ft)),
            Some(Ty::Int(t)) => *t,
            _ => IntTy::I32,
        };
        if v < t.min() || v > t.max() {
            self.err(span, format!("literal `{v}` does not fit in `{}`", t.name()));
        }
        (Operand::Int(v, t), Ty::Int(t))
    }

    /// Lowers two operands that must have the same type. A literal on either
    /// side takes the type of the other side.
    fn pair(
        &mut self,
        lhs: &Expr,
        rhs: &Expr,
        hint: Option<&Ty>,
        out: &mut Vec<ir::Stmt>,
    ) -> ((Operand, Ty), (Operand, Ty)) {
        let or_hint = |ty: &Ty| if *ty == Ty::Error { hint.cloned() } else { Some(ty.clone()) };
        if is_untyped(lhs) && !is_untyped(rhs) {
            // Type the right side first, but keep its code after the left side's.
            let mut rhs_ir = Vec::new();
            let r = self.expr(rhs, hint, &mut rhs_ir);
            let l = self.expr(lhs, or_hint(&r.1).as_ref(), out);
            out.append(&mut rhs_ir);
            (l, r)
        } else {
            let (l, lty) = self.expr(lhs, hint, out);
            let l = self.pin(l, &lty, has_call(rhs), lhs.span, out);
            let r = self.expr(rhs, or_hint(&lty).as_ref(), out);
            ((l, lty), r)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn bin_result(
        &mut self,
        op: BinOp,
        l: Operand,
        lty: &Ty,
        r: Operand,
        rty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        if *lty == Ty::Error || *rty == Ty::Error {
            return bad();
        }
        if lty != rty {
            let msg = format!(
                "`{}` needs operands of the same type, found `{}` and `{}`",
                op.symbol(),
                self.name(lty),
                self.name(rty)
            );
            self.err(span, msg);
            return bad();
        }
        let ok = match op {
            BinOp::Rem => matches!(lty, Ty::Int(_)),
            BinOp::Eq | BinOp::Ne => lty.is_numeric() || *lty == Ty::Bool,
            _ => lty.is_numeric(),
        };
        if !ok {
            let msg = format!("`{}` cannot be applied to `{}`", op.symbol(), self.name(lty));
            self.err(span, msg);
            return bad();
        }
        let result = if op.is_comparison() { Ty::Bool } else { lty.clone() };
        (self.temp(out, result.clone(), Rvalue::Bin(op, l, r, lty.clone()), span), result)
    }

    fn print(&mut self, args: &[Arg], span: Span, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        let [arg] = args else {
            self.err(span, "`print` takes one argument");
            return bad();
        };
        let (op, ty) = self.expr(&arg.expr, None, out);
        match ty {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool => {
                self.push(out, span, ir::StmtKind::Print(op, ty));
            }
            Ty::Error => {}
            _ => {
                let msg = format!("`print` takes a number or a bool, found `{}`", self.name(&ty));
                self.err(arg.expr.span, msg);
            }
        }
        (Operand::Bool(false), Ty::Unit)
    }

    /// Lowers a call and applies the exclusivity rule to its arguments.
    /// `recv` is the receiver of `recv.f(args)`, which becomes the first argument.
    fn call(
        &mut self,
        callee: &Ident,
        recv: Option<&Expr>,
        args: &[Arg],
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let Some(&fid) = g.funcs.get(&callee.name) else {
            self.err(callee.span, format!("unknown function `{}`", callee.name));
            return bad();
        };
        let sig = &g.sigs[fid];

        // `None` marks the receiver, which borrows mutably without a marker.
        let mut all: Vec<(Option<bool>, &Expr)> = Vec::new();
        if let Some(recv) = recv {
            all.push((None, recv));
        }
        all.extend(args.iter().map(|a| (Some(a.is_mut), &a.expr)));
        if all.len() != sig.params.len() {
            let msg = format!(
                "`{}` takes {} argument(s), but {} were given{}",
                callee.name,
                sig.params.len(),
                all.len(),
                if recv.is_some() { " (counting the receiver)" } else { "" }
            );
            self.err(span, msg);
            return bad();
        }

        let mut ir_args = Vec::new();
        let mut mut_paths: Vec<Path> = Vec::new();
        for (i, ((marker, arg), param)) in all.iter().zip(&sig.params).enumerate() {
            let later_calls = all[i + 1..].iter().any(|(_, e)| has_call(e));
            if !param.is_mut {
                if *marker == Some(true) {
                    let msg = format!("argument {} of `{}` is not a `mut` parameter", i + 1, callee.name);
                    self.err(arg.span, msg);
                }
                // An immutable borrow is passed as a copy made before the call, so
                // it may overlap a `mut` argument, as in `push(mut v, v[0])`.
                let (op, ty) = self.expr(arg, Some(&param.ty), out);
                self.expect(&ty, &param.ty, arg.span);
                ir_args.push(ir::Arg::Value(self.pin(op, &ty, later_calls, arg.span, out)));
                continue;
            }
            if *marker == Some(false) {
                let msg = format!(
                    "argument {} of `{}` is a `mut` parameter; mark the argument with `mut`",
                    i + 1,
                    callee.name
                );
                self.err(arg.span, msg);
            }
            let Some(pi) = self.lower_place(arg, later_calls, out) else { continue };
            self.check_writable(&pi, arg.span, "mutably borrow");
            self.expect(&pi.ty, &param.ty, arg.span);
            if pi.var.is_some() {
                if mut_paths.iter().any(|p| overlaps(p, &pi.path)) {
                    self.err(
                        arg.span,
                        "this `mut` argument overlaps another `mut` argument of the same call",
                    );
                }
                mut_paths.push(pi.path);
            }
            ir_args.push(ir::Arg::Mut(pi.place));
        }

        let rv = Rvalue::Call(fid, ir_args);
        if sig.ret == Ty::Unit {
            self.push(out, span, ir::StmtKind::Eval(rv));
            (Operand::Bool(false), Ty::Unit)
        } else {
            (self.temp(out, sig.ret.clone(), rv, span), sig.ret.clone())
        }
    }

    fn variant(
        &mut self,
        eid: usize,
        name: &Ident,
        args: &[Arg],
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let def = &g.tt.enums[eid];
        let Some(idx) = def.variants.iter().position(|v| v.name == name.name) else {
            self.err(name.span, format!("enum `{}` has no variant `{}`", def.name, name.name));
            return bad();
        };
        let payload = &def.variants[idx].payload;
        if args.len() != payload.len() {
            let msg = format!(
                "`{}.{}` holds {} value(s), but {} were given",
                def.name,
                name.name,
                payload.len(),
                args.len()
            );
            self.err(span, msg);
            return bad();
        }
        let mut ops = Vec::new();
        for (i, (arg, ty)) in args.iter().zip(payload).enumerate() {
            if arg.is_mut {
                self.err(arg.expr.span, "a variant stores a copy of its value; remove `mut`");
            }
            let (op, got) = self.expr(&arg.expr, Some(ty), out);
            self.expect(&got, ty, arg.expr.span);
            let later_calls = args[i + 1..].iter().any(|a| has_call(&a.expr));
            ops.push(self.pin(op, &got, later_calls, arg.expr.span, out));
        }
        let ty = Ty::Enum(eid);
        (self.temp(out, ty.clone(), Rvalue::Variant(idx, ops), span), ty)
    }

    fn struct_literal(
        &mut self,
        name: &Ident,
        fields: &[(Ident, Expr)],
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let Some(Ty::Struct(sid)) = g.types.get(&name.name) else {
            self.err(name.span, format!("unknown struct `{}`", name.name));
            return bad();
        };
        let def = &g.tt.structs[*sid];
        let mut ops: Vec<Option<Operand>> = vec![None; def.fields.len()];
        for (i, (fname, value)) in fields.iter().enumerate() {
            let Some(idx) = def.fields.iter().position(|(n, _)| *n == fname.name) else {
                self.err(fname.span, format!("struct `{}` has no field `{}`", def.name, fname.name));
                self.expr(value, None, out);
                continue;
            };
            if ops[idx].is_some() {
                self.err(fname.span, format!("field `{}` is set twice", fname.name));
            }
            let fty = &def.fields[idx].1;
            let (op, got) = self.expr(value, Some(fty), out);
            self.expect(&got, fty, value.span);
            let later_calls = fields[i + 1..].iter().any(|(_, v)| has_call(v));
            ops[idx] = Some(self.pin(op, &got, later_calls, value.span, out));
        }
        let missing: Vec<String> = def
            .fields
            .iter()
            .zip(&ops)
            .filter(|(_, op)| op.is_none())
            .map(|((n, _), _)| format!("`{n}`"))
            .collect();
        if !missing.is_empty() {
            self.err(span, format!("`{}` literal is missing {}", def.name, missing.join(", ")));
            return (Operand::Bool(false), Ty::Struct(*sid));
        }
        let ty = Ty::Struct(*sid);
        let ops = ops.into_iter().flatten().collect();
        (self.temp(out, ty.clone(), Rvalue::Struct(ops), span), ty)
    }

    /// Lowers an expression to a place without reading it. A name, field or
    /// element of a variable gives a real place; anything else is evaluated
    /// into a temporary. With `pin_indices`, index values are copied so that
    /// code evaluated before the place is used cannot change them.
    fn lower_place(&mut self, e: &Expr, pin_indices: bool, out: &mut Vec<ir::Stmt>) -> Option<PlaceInfo> {
        let g = self.g;
        match &e.kind {
            ExprKind::Name(n) => {
                let Some(local) = self.lookup(n) else {
                    let msg = if g.types.contains_key(n) || Ty::primitive(n).is_some() {
                        format!("`{n}` is a type, not a value")
                    } else {
                        format!("unknown variable `{n}`")
                    };
                    self.err(e.span, msg);
                    return None;
                };
                let ty = self.locals[local].ty.clone();
                if ty == Ty::Error {
                    return None;
                }
                Some(PlaceInfo {
                    place: Place { local, proj: Vec::new() },
                    ty,
                    var: self.vars[local].map(|kind| (kind, n.clone())),
                    path: Path { root: local, steps: Vec::new() },
                })
            }
            ExprKind::Field(base, field) => {
                if let Some(eid) = self.enum_named(base) {
                    let (op, ty) = self.variant(eid, field, &[], e.span, out);
                    return self.temp_place(op, ty, e.span, out);
                }
                let mut pi = self.lower_place(base, pin_indices, out)?;
                match &pi.ty {
                    Ty::Struct(sid) => {
                        let def = &g.tt.structs[*sid];
                        let Some(idx) = def.fields.iter().position(|(n, _)| *n == field.name) else {
                            let msg = format!("struct `{}` has no field `{}`", def.name, field.name);
                            self.err(field.span, msg);
                            return None;
                        };
                        pi.place.proj.push(Proj::Field(idx));
                        pi.path.steps.push(Step::Field(idx));
                        pi.ty = def.fields[idx].1.clone();
                        Some(pi)
                    }
                    Ty::Array(_, len) if field.name == "len" => {
                        let len = Operand::Int(*len as i128, IntTy::Usize);
                        self.temp_place(len, Ty::Int(IntTy::Usize), e.span, out)
                    }
                    other => {
                        let msg = format!("type `{}` has no field `{}`", self.name(other), field.name);
                        self.err(field.span, msg);
                        None
                    }
                }
            }
            ExprKind::Index(base, index) => {
                let mut pi = self.lower_place(base, pin_indices, out)?;
                let Ty::Array(elem, len) = pi.ty.clone() else {
                    let msg = format!("cannot index a value of type `{}`", self.name(&pi.ty));
                    self.err(base.span, msg);
                    return None;
                };
                let (op, ity) = self.expr(index, Some(&Ty::Int(IntTy::Usize)), out);
                if !matches!(ity, Ty::Int(_) | Ty::Error) {
                    let msg = format!("an array index must be an integer, found `{}`", self.name(&ity));
                    self.err(index.span, msg);
                    return None;
                }
                let op = self.pin(op, &ity, pin_indices, index.span, out);
                pi.place.proj.push(Proj::Index(op, len));
                pi.path.steps.push(Step::Index);
                pi.ty = (*elem).clone();
                Some(pi)
            }
            _ => {
                let (op, ty) = self.expr(e, None, out);
                self.temp_place(op, ty, e.span, out)
            }
        }
    }

    /// Wraps a value as a place rooted in a temporary.
    fn temp_place(&mut self, op: Operand, ty: Ty, span: Span, out: &mut Vec<ir::Stmt>) -> Option<PlaceInfo> {
        if ty == Ty::Error {
            return None;
        }
        let local = match op {
            Operand::Local(id) => id,
            _ => {
                let Operand::Local(id) = self.temp(out, ty.clone(), Rvalue::Use(op), span) else {
                    unreachable!()
                };
                id
            }
        };
        Some(PlaceInfo {
            place: Place { local, proj: Vec::new() },
            ty,
            var: None,
            path: Path { root: local, steps: Vec::new() },
        })
    }
}
