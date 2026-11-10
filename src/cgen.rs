//! Emits one C11 translation unit from the IR. Needs GCC or Clang for the
//! overflow builtins.
//!
//! Every user name is prefixed (`p_` functions, `P_` types, `f_` fields,
//! `v_` variants) or suffixed with its local id, so no source name can
//! collide with a C keyword, macro or library function.

use std::collections::HashSet;
use std::fmt::Write;

use crate::ast::BinOp;
use crate::ir::*;
use crate::types::*;

const RUNTIME: &str = include_str!("runtime.h");

pub fn emit(program: &Program, file: &str) -> String {
    let mut g = Gen { p: program, out: String::new(), defined: HashSet::new() };
    let escaped = file.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(g.out, "#define PITHY_FILE \"{escaped}\"\n{RUNTIME}").unwrap();

    for i in 0..program.types.structs.len() {
        g.define(&Ty::Struct(i));
    }
    for i in 0..program.types.enums.len() {
        g.define(&Ty::Enum(i));
    }
    for f in &program.funcs {
        for l in &f.locals {
            g.define(&l.ty);
        }
    }
    g.out.push('\n');
    for f in &program.funcs {
        let sig = g.signature(f);
        writeln!(g.out, "{sig};").unwrap();
    }
    for f in &program.funcs {
        let sig = g.signature(f);
        writeln!(g.out, "\n{sig} {{").unwrap();
        g.block(f, &f.body, 1);
        g.out.push_str("}\n");
    }
    let main = &program.funcs[program.main].name;
    writeln!(g.out, "\nint main(void) {{\n    p_{main}();\n    return 0;\n}}").unwrap();
    g.out
}

struct Gen<'a> {
    p: &'a Program,
    out: String,
    defined: HashSet<Ty>,
}

fn int_c_name(t: IntTy) -> &'static str {
    match t {
        IntTy::I8 => "int8_t",
        IntTy::I16 => "int16_t",
        IntTy::I32 => "int32_t",
        IntTy::I64 => "int64_t",
        IntTy::U8 => "uint8_t",
        IntTy::U16 => "uint16_t",
        IntTy::U32 => "uint32_t",
        IntTy::U64 => "uint64_t",
        IntTy::Usize => "size_t",
    }
}

fn int_const(v: i128, t: IntTy) -> String {
    let c = int_c_name(t);
    if v == i64::MIN as i128 {
        format!("(({c})INT64_MIN)")
    } else if v > i64::MAX as i128 {
        format!("(({c}){v}ULL)")
    } else {
        format!("(({c}){v}LL)")
    }
}

fn local_name(f: &Func, id: LocalId) -> String {
    match &f.locals[id].name {
        Some(name) => format!("{name}_{id}"),
        None => format!("t{id}"),
    }
}

fn operand(f: &Func, op: &Operand) -> String {
    match op {
        Operand::Local(id) => local_name(f, *id),
        Operand::Int(v, t) => int_const(*v, *t),
        Operand::Float(v, FloatTy::F32) => format!("((float){v:?})"),
        Operand::Float(v, FloatTy::F64) => format!("{v:?}"),
        Operand::Bool(b) => b.to_string(),
    }
}

impl Gen<'_> {
    fn c_type(&self, ty: &Ty) -> String {
        match ty {
            Ty::Int(t) => int_c_name(*t).to_string(),
            Ty::Float(FloatTy::F32) => "float".to_string(),
            Ty::Float(FloatTy::F64) => "double".to_string(),
            Ty::Bool => "bool".to_string(),
            Ty::Unit => "void".to_string(),
            Ty::Struct(i) => format!("P_{}", self.p.types.structs[*i].name),
            Ty::Enum(i) => format!("P_{}", self.p.types.enums[*i].name),
            Ty::Array(elem, len) => {
                let elem = match &**elem {
                    Ty::Int(_) | Ty::Float(_) | Ty::Bool => self.p.types.name(elem),
                    other => self.c_type(other),
                };
                format!("Arr_{elem}_{len}")
            }
            Ty::Error => unreachable!("error type reached code generation"),
        }
    }

    /// Emits the C definition of a type after the types it stores inline.
    fn define(&mut self, ty: &Ty) {
        if !matches!(ty, Ty::Struct(_) | Ty::Enum(_) | Ty::Array(..)) || !self.defined.insert(ty.clone()) {
            return;
        }
        let p = self.p;
        let name = self.c_type(ty);
        match ty {
            Ty::Struct(i) => {
                let def = &p.types.structs[*i];
                for (_, fty) in &def.fields {
                    self.define(fty);
                }
                writeln!(self.out, "typedef struct {name} {{").unwrap();
                for (fname, fty) in &def.fields {
                    writeln!(self.out, "    {} f_{fname};", self.c_type(fty)).unwrap();
                }
                if def.fields.is_empty() {
                    self.out.push_str("    char empty;\n");
                }
                writeln!(self.out, "}} {name};").unwrap();
            }
            Ty::Enum(i) => {
                let def = &p.types.enums[*i];
                for fty in def.variants.iter().flat_map(|v| &v.payload) {
                    self.define(fty);
                }
                writeln!(self.out, "typedef struct {name} {{\n    uint32_t tag;").unwrap();
                if def.variants.iter().any(|v| !v.payload.is_empty()) {
                    self.out.push_str("    union {\n");
                    for v in def.variants.iter().filter(|v| !v.payload.is_empty()) {
                        self.out.push_str("        struct {");
                        for (i, fty) in v.payload.iter().enumerate() {
                            write!(self.out, " {} _{i};", self.c_type(fty)).unwrap();
                        }
                        writeln!(self.out, " }} v_{};", v.name).unwrap();
                    }
                    self.out.push_str("    } u;\n");
                }
                writeln!(self.out, "}} {name};").unwrap();
            }
            Ty::Array(elem, len) => {
                self.define(elem);
                writeln!(self.out, "typedef struct {{ {} data[{len}]; }} {name};", self.c_type(elem)).unwrap();
            }
            _ => {}
        }
    }

    fn signature(&self, f: &Func) -> String {
        let params: Vec<String> = (0..f.params)
            .map(|id| {
                let l = &f.locals[id];
                let star = if l.by_ref { "*" } else { "" };
                format!("{} {star}{}", self.c_type(&l.ty), local_name(f, id))
            })
            .collect();
        let params = if params.is_empty() { "void".to_string() } else { params.join(", ") };
        format!("static {} p_{}({params})", self.c_type(&f.ret), f.name)
    }

    fn line(&mut self, indent: usize, text: &str) {
        for _ in 0..indent {
            self.out.push_str("    ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn place(&self, f: &Func, place: &Place, line: u32) -> String {
        let root = &f.locals[place.local];
        let name = local_name(f, place.local);
        let mut s = if root.by_ref { format!("(*{name})") } else { name };
        let mut ty = root.ty.clone();
        for proj in &place.proj {
            ty = match (proj, &ty) {
                (Proj::Field(i), Ty::Struct(sid)) => {
                    let (fname, fty) = &self.p.types.structs[*sid].fields[*i];
                    write!(s, ".f_{fname}").unwrap();
                    fty.clone()
                }
                (Proj::Index(index, len), Ty::Array(elem, _)) => {
                    let index = operand(f, index);
                    write!(s, ".data[pithy_idx((uint64_t){index}, {len}, {line})]").unwrap();
                    (**elem).clone()
                }
                (Proj::Payload { variant, field }, Ty::Enum(eid)) => {
                    let v = &self.p.types.enums[*eid].variants[*variant];
                    write!(s, ".u.v_{}._{field}", v.name).unwrap();
                    v.payload[*field].clone()
                }
                _ => unreachable!("projection does not match the type"),
            };
        }
        s
    }

    fn block(&mut self, f: &Func, stmts: &[Stmt], indent: usize) {
        for s in stmts {
            self.stmt(f, s, indent);
        }
    }

    fn stmt(&mut self, f: &Func, s: &Stmt, indent: usize) {
        match &s.kind {
            StmtKind::Let(id, rv) => self.let_stmt(f, *id, rv, s.line, indent),
            StmtKind::Assign(place, value) => {
                let text = format!("{} = {};", self.place(f, place, s.line), operand(f, value));
                self.line(indent, &text);
            }
            StmtKind::Eval(rv) => {
                let Rvalue::Call(fid, args) = rv else { unreachable!("only calls are evaluated for effect") };
                let text = format!("{};", self.call(f, *fid, args, s.line));
                self.line(indent, &text);
            }
            StmtKind::If(cond, then, els) => {
                let cond = operand(f, cond);
                if then.is_empty() {
                    self.line(indent, &format!("if (!{cond}) {{"));
                    self.block(f, els, indent + 1);
                } else {
                    self.line(indent, &format!("if ({cond}) {{"));
                    self.block(f, then, indent + 1);
                    if !els.is_empty() {
                        self.line(indent, "} else {");
                        self.block(f, els, indent + 1);
                    }
                }
                self.line(indent, "}");
            }
            StmtKind::Loop(body) => {
                self.line(indent, "for (;;) {");
                self.block(f, body, indent + 1);
                self.line(indent, "}");
            }
            StmtKind::ForRange { var, start, end, body } => {
                let name = local_name(f, *var);
                let text = format!(
                    "for ({} {name} = {}; {name} < {}; {name}++) {{",
                    self.c_type(&f.locals[*var].ty),
                    operand(f, start),
                    operand(f, end)
                );
                self.line(indent, &text);
                self.block(f, body, indent + 1);
                self.line(indent, "}");
            }
            StmtKind::Switch { tag, arms, default } => {
                // An if-chain rather than a C `switch`, so that `break` inside an
                // arm still leaves the enclosing loop.
                let tag = operand(f, tag);
                let mut first = true;
                for (i, (variant, body)) in arms.iter().enumerate() {
                    let lead = if first { "" } else { "} else " };
                    // With no default the arms are exhaustive, so the last one needs no test.
                    if default.is_none() && i + 1 == arms.len() {
                        self.line(indent, &format!("{lead}{{"));
                    } else {
                        self.line(indent, &format!("{lead}if ({tag} == {variant}) {{"));
                    }
                    self.block(f, body, indent + 1);
                    first = false;
                }
                if let Some(body) = default {
                    self.line(indent, if first { "{" } else { "} else {" });
                    self.block(f, body, indent + 1);
                    first = false;
                }
                if !first {
                    self.line(indent, "}");
                }
            }
            StmtKind::Break => self.line(indent, "break;"),
            StmtKind::Continue => self.line(indent, "continue;"),
            StmtKind::Return(None) => self.line(indent, "return;"),
            StmtKind::Return(Some(value)) => {
                let text = format!("return {};", operand(f, value));
                self.line(indent, &text);
            }
            StmtKind::Print(value, ty) => {
                let v = operand(f, value);
                let text = match ty {
                    Ty::Int(t) if t.signed() => format!("printf(\"%lld\\n\", (long long){v});"),
                    Ty::Int(_) => format!("printf(\"%llu\\n\", (unsigned long long){v});"),
                    Ty::Float(_) => format!("printf(\"%g\\n\", (double){v});"),
                    _ => format!("puts({v} ? \"true\" : \"false\");"),
                };
                self.line(indent, &text);
            }
        }
    }

    fn call(&self, f: &Func, fid: FuncId, args: &[Arg], line: u32) -> String {
        let args: Vec<String> = args
            .iter()
            .map(|a| match a {
                Arg::Value(op) => operand(f, op),
                Arg::Mut(place) => format!("&{}", self.place(f, place, line)),
            })
            .collect();
        format!("p_{}({})", self.p.funcs[fid].name, args.join(", "))
    }

    fn let_stmt(&mut self, f: &Func, id: LocalId, rv: &Rvalue, line: u32, indent: usize) {
        let name = local_name(f, id);
        let ty = &f.locals[id].ty;
        let c_ty = self.c_type(ty);
        let op = |o: &Operand| operand(f, o);
        let init = match rv {
            Rvalue::Use(value) => op(value),
            Rvalue::Read(place) => self.place(f, place, line),
            Rvalue::Tag(place) => format!("{}.tag", self.place(f, place, line)),
            Rvalue::Bin(bin, a, b, Ty::Int(t)) if bin.is_arithmetic() => {
                let (a, b) = (op(a), op(b));
                match bin {
                    BinOp::Add | BinOp::Sub | BinOp::Mul => {
                        let builtin = match bin {
                            BinOp::Add => "add",
                            BinOp::Sub => "sub",
                            _ => "mul",
                        };
                        self.line(indent, &format!("{c_ty} {name};"));
                        self.line(
                            indent,
                            &format!(
                                "if (__builtin_{builtin}_overflow({a}, {b}, &{name})) pithy_trap(\"integer overflow\", {line});"
                            ),
                        );
                        return;
                    }
                    _ => {
                        self.line(indent, &format!("if ({b} == 0) pithy_trap(\"division by zero\", {line});"));
                        if !t.signed() {
                            format!("{a} {} {b}", bin.symbol())
                        } else if *bin == BinOp::Div {
                            let min = int_const(t.min(), *t);
                            self.line(
                                indent,
                                &format!("if ({a} == {min} && {b} == -1) pithy_trap(\"integer overflow\", {line});"),
                            );
                            format!("{a} / {b}")
                        } else {
                            // `MIN % -1` is 0, but C leaves it undefined.
                            format!("{b} == -1 ? 0 : {a} % {b}")
                        }
                    }
                }
            }
            Rvalue::Bin(bin, a, b, _) => format!("{} {} {}", op(a), bin.symbol(), op(b)),
            Rvalue::Neg(value, Ty::Int(t)) => {
                let zero = int_const(0, *t);
                self.line(indent, &format!("{c_ty} {name};"));
                self.line(
                    indent,
                    &format!(
                        "if (__builtin_sub_overflow({zero}, {}, &{name})) pithy_trap(\"integer overflow\", {line});",
                        op(value)
                    ),
                );
                return;
            }
            Rvalue::Neg(value, _) => format!("-{}", op(value)),
            Rvalue::Not(value) => format!("!{}", op(value)),
            Rvalue::Cast { value, from, to } => {
                let v = op(value);
                match (from, to) {
                    (Ty::Int(_), Ty::Int(_)) => {
                        // Adding zero in the target type reports whether the value fits.
                        self.line(indent, &format!("{c_ty} {name};"));
                        self.line(
                            indent,
                            &format!(
                                "if (__builtin_add_overflow({v}, 0, &{name})) pithy_trap(\"conversion out of range\", {line});"
                            ),
                        );
                        return;
                    }
                    (Ty::Float(_), Ty::Int(t)) => {
                        // Truncation is defined only when the result fits; NaN fails both tests.
                        let high = 2f64.powi(t.bits() as i32 - i32::from(t.signed()));
                        let low = if !t.signed() {
                            "> -1.0".to_string()
                        } else if t.bits() == 64 {
                            format!(">= {:.1}", -high)
                        } else {
                            format!("> {:.1}", -high - 1.0)
                        };
                        self.line(
                            indent,
                            &format!(
                                "if (!((double){v} {low} && (double){v} < {high:.1})) pithy_trap(\"conversion out of range\", {line});"
                            ),
                        );
                        format!("({c_ty}){v}")
                    }
                    _ => format!("({c_ty}){v}"),
                }
            }
            Rvalue::Call(fid, args) => self.call(f, *fid, args, line),
            Rvalue::Struct(fields) => {
                let Ty::Struct(sid) = ty else { unreachable!() };
                let def = &self.p.types.structs[*sid];
                let inits: Vec<String> = def
                    .fields
                    .iter()
                    .zip(fields)
                    .map(|((fname, _), value)| format!(".f_{fname} = {}", op(value)))
                    .collect();
                if inits.is_empty() { "{ 0 }".to_string() } else { format!("{{ {} }}", inits.join(", ")) }
            }
            Rvalue::Variant(variant, payload) => {
                let Ty::Enum(eid) = ty else { unreachable!() };
                let vname = &self.p.types.enums[*eid].variants[*variant].name;
                if payload.is_empty() {
                    format!("{{ .tag = {variant} }}")
                } else {
                    let values: Vec<String> = payload.iter().map(op).collect();
                    format!("{{ .tag = {variant}, .u = {{ .v_{vname} = {{ {} }} }} }}", values.join(", "))
                }
            }
            Rvalue::Array(elems) => {
                let values: Vec<String> = elems.iter().map(op).collect();
                format!("{{ {{ {} }} }}", values.join(", "))
            }
            Rvalue::Repeat(value, len) => {
                self.line(indent, &format!("{c_ty} {name};"));
                self.line(
                    indent,
                    &format!("for (size_t i = 0; i < {len}; i++) {name}.data[i] = {};", op(value)),
                );
                return;
            }
        };
        self.line(indent, &format!("{c_ty} {name} = {init};"));
    }
}
