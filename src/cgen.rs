//! Emits one C11 translation unit from the IR. Needs GCC or Clang for the
//! overflow builtins.
//!
//! Every user name is prefixed (`p_` functions, `P_` types, `f_` fields,
//! `v_` variants) or suffixed with its local id, so no source name can
//! collide with a C keyword, macro or library function. Each instance of a
//! generic type or function gets its own C name.
//!
//! A `Vec<T>` is a pointer to a buffer `{ count, len, cap, data[] }`, null
//! when empty. For every type that holds such a pointer the emitter writes a
//! `retain` and a `release` function, and for every `Vec` type its operations.
//! A `String` is a `Vec<u8>` in C: it has the same C type and shares those
//! functions, and adds a few of its own.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ast::BinOp;
use crate::ir::*;
use crate::types::*;

const RUNTIME: &str = include_str!("runtime.h");

pub fn emit(program: &Program, file: &str) -> String {
    let mut g = Gen {
        p: program,
        out: String::new(),
        type_names: HashMap::new(),
        type_order: Vec::new(),
        pending_vecs: Vec::new(),
        helpers: HashMap::new(),
        fn_names: Vec::new(),
        used: HashSet::new(),
    };
    let escaped = file.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(g.out, "#define PITHY_FILE \"{escaped}\"\n{RUNTIME}").unwrap();

    // Reserve the names of local variables, so no global name can equal one.
    for f in &program.funcs {
        for id in 0..f.locals.len() {
            if f.locals[id].name.is_some() {
                g.used.insert(local_name(f, id));
            }
        }
    }
    // Every type a function uses is the type of one of its locals.
    for f in &program.funcs {
        for l in &f.locals {
            g.define(&l.ty);
        }
    }
    g.finish_vecs();
    g.emit_helpers();

    for f in &program.funcs {
        let mut name = format!("p_{}", f.name);
        if f.overloaded {
            // Functions that share a name are told apart by their first parameter.
            write!(name, "_{}", g.mangle(&f.locals[0].ty)).unwrap();
        }
        if !f.type_args.is_empty() {
            let args: Vec<String> = f.type_args.iter().map(|t| g.mangle(t)).collect();
            write!(name, "__{}", args.join("_")).unwrap();
        }
        let name = g.unique(name);
        g.fn_names.push(name);
    }
    g.out.push('\n');
    for (id, f) in program.funcs.iter().enumerate() {
        let sig = g.signature(id, f);
        writeln!(g.out, "{sig};").unwrap();
    }
    for (id, f) in program.funcs.iter().enumerate() {
        let sig = g.signature(id, f);
        writeln!(g.out, "\n{sig} {{").unwrap();
        g.block(f, &f.body, 1);
        g.out.push_str("}\n");
    }
    let main = &g.fn_names[program.main];
    let main = format!("\nint main(void) {{\n    {main}();\n    return 0;\n}}\n");
    g.out.push_str(&main);
    g.out
}

struct Gen<'a> {
    p: &'a Program,
    out: String,
    /// C name of every struct, enum, array and `Vec` type defined so far.
    type_names: HashMap<Ty, String>,
    /// The same types in the order they were defined.
    type_order: Vec<Ty>,
    /// `Vec` types that are declared but whose buffer struct is not yet
    /// defined, because it needs the complete element type.
    pending_vecs: Vec<Ty>,
    /// C name of each generated helper function, by kind and type.
    helpers: HashMap<(&'static str, Ty), String>,
    /// C name of every function, by id.
    fn_names: Vec<String>,
    used: HashSet<String>,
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

/// A C string literal holding the bytes of the text.
fn c_string(text: &str) -> String {
    let mut s = String::from("\"");
    for b in text.bytes() {
        match b {
            // `?` is escaped so that no two of them form a trigraph.
            b'"' | b'\\' | b'?' => {
                s.push('\\');
                s.push(b as char);
            }
            0x20..=0x7e => s.push(b as char),
            // Three octal digits, so a digit that follows is not absorbed.
            _ => write!(s, "\\{b:03o}").unwrap(),
        }
    }
    s.push('"');
    s
}

const VEC_HELPERS: [&str; 9] =
    ["retain", "release", "vec_len", "vec_at", "vec_at_mut", "vec_alloc", "vec_unique", "vec_push", "vec_pop"];
const STRING_HELPERS: [&str; 6] = ["str_lit", "str_append", "str_eq", "str_hash", "str_print", "str_check"];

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
            Ty::Struct(..) | Ty::Enum(..) | Ty::Array(..) | Ty::Vec(_) | Ty::Str => self.type_names[ty].clone(),
            Ty::Param(..) => unreachable!("type parameter reached code generation"),
            Ty::Error => unreachable!("error type reached code generation"),
        }
    }

    /// A readable name for a type, used to build C identifiers. Two types can
    /// share one, so every identifier built from it goes through `unique`.
    fn mangle(&self, ty: &Ty) -> String {
        let generic = |name: &str, args: &[Ty]| {
            let mut s = name.to_string();
            for arg in args {
                write!(s, "_{}", self.mangle(arg)).unwrap();
            }
            s
        };
        match ty {
            Ty::Struct(i, args) => generic(&self.p.types.structs[*i].name, args),
            Ty::Enum(i, args) => generic(&self.p.types.enums[*i].name, args),
            Ty::Array(elem, len) => format!("Arr_{}_{len}", self.mangle(elem)),
            Ty::Vec(elem) => format!("Vec_{}", self.mangle(elem)),
            other => self.p.types.name(other),
        }
    }

    /// Reserves a C identifier, adding a numeric suffix if it is taken.
    fn unique(&mut self, base: String) -> String {
        let mut name = base.clone();
        let mut n = 1;
        while !self.used.insert(name.clone()) {
            n += 1;
            name = format!("{base}_{n}");
        }
        name
    }

    /// The name of a generated helper function for a type.
    fn helper(&self, kind: &'static str, ty: &Ty) -> &str {
        &self.helpers[&(kind, ty.clone())]
    }

    /// Emits the C definition of a type after the types it stores inline.
    fn define(&mut self, ty: &Ty) {
        if *ty == Ty::Str && !self.type_names.contains_key(ty) {
            let bytes = Ty::bytes();
            self.define(&bytes);
            self.type_names.insert(Ty::Str, self.type_names[&bytes].clone());
            return;
        }
        if !matches!(ty, Ty::Struct(..) | Ty::Enum(..) | Ty::Array(..) | Ty::Vec(_))
            || self.type_names.contains_key(ty)
        {
            return;
        }
        let p = self.p;
        for member in p.types.members(ty) {
            self.define(&member);
        }
        if let Ty::Array(elem, _) = ty {
            self.define(elem);
        }
        let prefix = if matches!(ty, Ty::Array(..) | Ty::Vec(_)) { "" } else { "P_" };
        let name = self.unique(format!("{prefix}{}", self.mangle(ty)));
        self.type_names.insert(ty.clone(), name.clone());
        self.type_order.push(ty.clone());
        match ty {
            Ty::Vec(_) => {
                // The element type may contain this `Vec`, so only the pointer
                // is declared here.
                writeln!(self.out, "typedef struct {name}_buf *{name};").unwrap();
                self.pending_vecs.push(ty.clone());
            }
            Ty::Struct(i, args) => {
                let def = &p.types.structs[*i];
                writeln!(self.out, "typedef struct {name} {{").unwrap();
                for (fname, fty) in &def.fields {
                    writeln!(self.out, "    {} f_{fname};", self.c_type(&fty.subst(args))).unwrap();
                }
                if def.fields.is_empty() {
                    self.out.push_str("    char empty;\n");
                }
                writeln!(self.out, "}} {name};").unwrap();
            }
            Ty::Enum(i, args) => {
                let def = &p.types.enums[*i];
                writeln!(self.out, "typedef struct {name} {{\n    uint32_t tag;").unwrap();
                if def.variants.iter().any(|v| !v.payload.is_empty()) {
                    self.out.push_str("    union {\n");
                    for v in def.variants.iter().filter(|v| !v.payload.is_empty()) {
                        self.out.push_str("        struct {");
                        for (i, fty) in v.payload.iter().enumerate() {
                            write!(self.out, " {} _{i};", self.c_type(&fty.subst(args))).unwrap();
                        }
                        writeln!(self.out, " }} v_{};", v.name).unwrap();
                    }
                    self.out.push_str("    } u;\n");
                }
                writeln!(self.out, "}} {name};").unwrap();
            }
            Ty::Array(elem, len) => {
                writeln!(self.out, "typedef struct {{ {} data[{len}]; }} {name};", self.c_type(elem)).unwrap();
            }
            _ => {}
        }
    }

    /// Defines the buffer struct of every `Vec` type, once its element type
    /// is complete. Defining an element type can reveal further `Vec` types.
    fn finish_vecs(&mut self) {
        let mut bodies = String::new();
        while let Some(vec) = self.pending_vecs.pop() {
            let Ty::Vec(elem) = &vec else { unreachable!() };
            self.define(elem);
            let name = &self.type_names[&vec];
            let elem = self.c_type(elem);
            writeln!(bodies, "struct {name}_buf {{ size_t count; size_t len; size_t cap; {elem} data[]; }};").unwrap();
        }
        self.out.push_str(&bodies);
    }

    /// Emits `retain` and `release` for every type that holds a heap handle,
    /// and the operations of every `Vec` type.
    fn emit_helpers(&mut self) {
        let p = self.p;
        let managed: Vec<Ty> = self.type_order.iter().filter(|t| p.types.managed(t)).cloned().collect();
        for ty in &managed {
            let kinds = if matches!(ty, Ty::Vec(_)) { &VEC_HELPERS[..] } else { &VEC_HELPERS[..2] };
            for kind in kinds {
                let name = self.unique(format!("{kind}_{}", self.type_names[ty]));
                self.helpers.insert((kind, ty.clone()), name);
            }
        }
        let strings = self.type_names.contains_key(&Ty::Str);
        if strings {
            for kind in VEC_HELPERS {
                let name = self.helpers[&(kind, Ty::bytes())].clone();
                self.helpers.insert((kind, Ty::Str), name);
            }
            for kind in STRING_HELPERS {
                let name = self.unique(kind.to_string());
                self.helpers.insert((kind, Ty::Str), name);
            }
        }
        self.out.push('\n');
        for ty in &managed {
            let name = &self.type_names[ty];
            let (retain, release) = (self.helper("retain", ty), self.helper("release", ty));
            let protos = format!("static void {retain}(const {name} *v);\nstatic void {release}({name} *v);\n");
            self.out.push_str(&protos);
        }
        for ty in &managed {
            let text = match ty {
                Ty::Vec(elem) => self.vec_helpers(ty, elem),
                _ => self.aggregate_helpers(ty),
            };
            self.out.push_str(&text);
        }
        if strings {
            let text = self.string_helpers();
            self.out.push_str(&text);
        }
    }

    /// `retain(&x);` or `release(&x);` for an lvalue of the type, or nothing
    /// if the type holds no heap handle.
    fn count_call(&self, kind: &'static str, ty: &Ty, lvalue: &str) -> String {
        if self.p.types.managed(ty) { format!("{}(&{lvalue});", self.helper(kind, ty)) } else { String::new() }
    }

    fn aggregate_helpers(&self, ty: &Ty) -> String {
        let name = &self.type_names[ty];
        let mut text = String::new();
        for kind in ["retain", "release"] {
            let qualifier = if kind == "retain" { "const " } else { "" };
            writeln!(text, "\nstatic void {}({qualifier}{name} *v) {{", self.helper(kind, ty)).unwrap();
            match ty {
                Ty::Struct(sid, args) => {
                    for (fname, fty) in &self.p.types.structs[*sid].fields {
                        let call = self.count_call(kind, &fty.subst(args), &format!("v->f_{fname}"));
                        if !call.is_empty() {
                            writeln!(text, "    {call}").unwrap();
                        }
                    }
                }
                Ty::Enum(eid, args) => {
                    text.push_str("    switch (v->tag) {\n");
                    for (tag, variant) in self.p.types.enums[*eid].variants.iter().enumerate() {
                        let calls: Vec<String> = variant
                            .payload
                            .iter()
                            .enumerate()
                            .map(|(i, fty)| {
                                self.count_call(kind, &fty.subst(args), &format!("v->u.v_{}._{i}", variant.name))
                            })
                            .filter(|call| !call.is_empty())
                            .collect();
                        if !calls.is_empty() {
                            writeln!(text, "        case {tag}: {} break;", calls.join(" ")).unwrap();
                        }
                    }
                    text.push_str("        default: break;\n    }\n");
                }
                Ty::Array(elem, len) => {
                    let call = self.count_call(kind, elem, "v->data[i]");
                    writeln!(text, "    for (size_t i = 0; i < {len}; i++) {call}").unwrap();
                }
                _ => unreachable!(),
            }
            text.push_str("}\n");
        }
        text
    }

    fn vec_helpers(&self, vec: &Ty, elem: &Ty) -> String {
        let n = &self.type_names[vec];
        let e = self.c_type(elem);
        let h = |kind| self.helper(kind, vec);
        let (len, at, at_mut, alloc, unique, push) =
            (h("vec_len"), h("vec_at"), h("vec_at_mut"), h("vec_alloc"), h("vec_unique"), h("vec_push"));
        let (retain, release) = (h("retain"), h("release"));
        let retain_copy = self.count_call("retain", elem, "v->data[i]");
        let release_elem = self.count_call("release", elem, "v->data[i]");
        let mut text = format!(
            r#"
static inline size_t {len}({n} v) {{
    return v ? v->len : 0;
}}

static inline {e} *{at}({n} v, uint64_t i, int line) {{
    if (!v || i >= v->len) pithy_trap("index out of bounds", line);
    return &v->data[i];
}}

static {n} {alloc}(size_t cap) {{
    {n} v = pithy_alloc(NULL, sizeof *v, cap, sizeof({e}));
    v->count = 1;
    v->len = 0;
    v->cap = cap;
    return v;
}}

// Gives the handle its own buffer before a write, if the buffer is shared.
static void {unique}({n} *h) {{
    {n} old = *h;
    if (!old || old->count == 1) return;
    {n} v = NULL;
    if (old->len > 0) {{
        v = {alloc}(old->len);
        for (size_t i = 0; i < old->len; i++) {{
            v->data[i] = old->data[i];
            {retain_copy}
        }}
        v->len = old->len;
    }}
    old->count--;
    *h = v;
}}

static inline {e} *{at_mut}({n} *h, uint64_t i, int line) {{
    {unique}(h);
    return {at}(*h, i, line);
}}

static void {push}({n} *h, {e} value) {{
    {unique}(h);
    {n} v = *h;
    if (!v) {{
        v = {alloc}(4);
    }} else if (v->len == v->cap) {{
        size_t cap = pithy_double(v->cap);
        v = pithy_alloc(v, sizeof *v, cap, sizeof({e}));
        v->cap = cap;
    }}
    v->data[v->len++] = value;
    *h = v;
}}

static void {retain}(const {n} *h) {{
    if (*h) (*h)->count++;
}}

static void {release}({n} *h) {{
    {n} v = *h;
    if (!v || --v->count > 0) return;
    for (size_t i = 0; i < v->len; i++) {{
        {release_elem}
    }}
    free(v);
}}
"#
        );
        // `pop` returns an `Option`, which exists only if the program uses it.
        let option = Ty::Enum(self.p.option, vec![elem.clone()]);
        if let Some(opt) = self.type_names.get(&option) {
            let variants = &self.p.types.enums[self.p.option].variants;
            let tag = |name: &str| variants.iter().position(|v| v.name == name).unwrap();
            let (pop, some, none) = (h("vec_pop"), tag("Some"), tag("None"));
            write!(
                text,
                r#"
static {opt} {pop}({n} *h) {{
    {unique}(h);
    {n} v = *h;
    if (!v || v->len == 0) return ({opt}){{ .tag = {none} }};
    v->len--;
    return ({opt}){{ .tag = {some}, .u = {{ .v_Some = {{ v->data[v->len] }} }} }};
}}
"#
            )
            .unwrap();
        }
        text
    }

    fn string_helpers(&self) -> String {
        let n = &self.type_names[&Ty::Str];
        let h = |kind| self.helper(kind, &Ty::Str);
        let (alloc, lit, append, eq, print, check) =
            (h("vec_alloc"), h("str_lit"), h("str_append"), h("str_eq"), h("str_print"), h("str_check"));
        let hash = h("str_hash");
        format!(
            r#"
static {n} {lit}(const char *text, size_t len) {{
    {n} v = {alloc}(len);
    memcpy(v->data, text, len);
    v->len = len;
    return v;
}}

// Appends the bytes of `tail`, which may be the buffer `*h` itself.
static void {append}({n} *h, {n} tail) {{
    size_t add = tail ? tail->len : 0;
    if (add == 0) return;
    {n} old = *h;
    size_t len = old ? old->len : 0;
    size_t total;
    if (__builtin_add_overflow(len, add, &total)) pithy_out_of_memory();
    {n} v = old;
    if (!old || old->count > 1) {{
        // Shared or empty: the result gets a buffer of its own.
        v = {alloc}(total);
        if (old) {{
            memcpy(v->data, old->data, len);
            old->count--;
        }}
    }} else if (total > old->cap) {{
        size_t cap = pithy_double(old->cap);
        if (cap < total) cap = total;
        v = pithy_alloc(old, sizeof *v, cap, 1);
        v->cap = cap;
        if (tail == old) tail = v;
    }}
    memcpy(v->data + len, tail->data, add);
    v->len = total;
    *h = v;
}}

static bool {eq}({n} a, {n} b) {{
    size_t len = a ? a->len : 0;
    if (len != (b ? b->len : 0)) return false;
    return len == 0 || memcmp(a->data, b->data, len) == 0;
}}

static uint64_t {hash}({n} s) {{
    return s ? pithy_hash_bytes(s->data, s->len) : pithy_hash_bytes(NULL, 0);
}}

static void {print}({n} s) {{
    if (s) fwrite(s->data, 1, s->len, stdout);
    putchar('\n');
}}

static void {check}({n} s, int line) {{
    if (s && !pithy_utf8(s->data, s->len)) pithy_trap("invalid UTF-8", line);
}}
"#
        )
    }

    fn signature(&self, id: FuncId, f: &Func) -> String {
        let params: Vec<String> = (0..f.params)
            .map(|id| {
                let l = &f.locals[id];
                let star = if l.by_ref { "*" } else { "" };
                format!("{} {star}{}", self.c_type(&l.ty), local_name(f, id))
            })
            .collect();
        let params = if params.is_empty() { "void".to_string() } else { params.join(", ") };
        format!("static {} {}({params})", self.c_type(&f.ret), self.fn_names[id])
    }

    fn line(&mut self, indent: usize, text: &str) {
        for _ in 0..indent {
            self.out.push_str("    ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// The C lvalue for a place and its type. With `write`, every shared
    /// `Vec` buffer on the way is made unique first, outermost first.
    fn place_typed(&self, f: &Func, place: &Place, line: u32, write: bool) -> (String, Ty) {
        let root = &f.locals[place.local];
        let name = local_name(f, place.local);
        let mut s = if root.by_ref { format!("(*{name})") } else { name };
        let mut ty = root.ty.clone();
        for proj in &place.proj {
            ty = match (proj, &ty) {
                (Proj::Field(i), Ty::Struct(sid, args)) => {
                    let (fname, fty) = &self.p.types.structs[*sid].fields[*i];
                    write!(s, ".f_{fname}").unwrap();
                    fty.subst(args)
                }
                (Proj::Index(index), Ty::Array(elem, len)) => {
                    let index = operand(f, index);
                    write!(s, ".data[pithy_idx((uint64_t){index}, {len}, {line})]").unwrap();
                    (**elem).clone()
                }
                (Proj::Index(index), Ty::Vec(_) | Ty::Str) => {
                    let elem = match &ty {
                        Ty::Vec(elem) => (**elem).clone(),
                        _ => Ty::Int(IntTy::U8),
                    };
                    let index = operand(f, index);
                    s = if write {
                        format!("(*{}(&{s}, (uint64_t){index}, {line}))", self.helper("vec_at_mut", &ty))
                    } else {
                        format!("(*{}({s}, (uint64_t){index}, {line}))", self.helper("vec_at", &ty))
                    };
                    elem
                }
                (Proj::Payload { variant, field }, Ty::Enum(eid, args)) => {
                    let v = &self.p.types.enums[*eid].variants[*variant];
                    write!(s, ".u.v_{}._{field}", v.name).unwrap();
                    v.payload[*field].subst(args)
                }
                _ => unreachable!("projection does not match the type"),
            };
        }
        (s, ty)
    }

    /// A place that is only read.
    fn place(&self, f: &Func, place: &Place, line: u32) -> String {
        self.place_typed(f, place, line, false).0
    }

    /// A place that is written, or lent to a `mut` parameter.
    fn place_mut(&self, f: &Func, place: &Place, line: u32) -> String {
        self.place_typed(f, place, line, true).0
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
                let (slot, ty) = self.place_typed(f, place, s.line, true);
                let value = operand(f, value);
                let text = if self.p.types.managed(&ty) {
                    // The slot takes over the new value and gives up the old one.
                    let c_ty = self.c_type(&ty);
                    let release = self.helper("release", &ty);
                    format!("{{ {c_ty} *slot = &{slot}; {c_ty} old = *slot; *slot = {value}; {release}(&old); }}")
                } else {
                    format!("{slot} = {value};")
                };
                self.line(indent, &text);
            }
            StmtKind::Push(place, value) => {
                let (vec, ty) = self.place_typed(f, place, s.line, true);
                let text = format!("{}(&{vec}, {});", self.helper("vec_push", &ty), operand(f, value));
                self.line(indent, &text);
            }
            StmtKind::Append(place, value) => {
                let (target, ty) = self.place_typed(f, place, s.line, true);
                let text = format!("{}(&{target}, {});", self.helper("str_append", &ty), operand(f, value));
                self.line(indent, &text);
            }
            StmtKind::CheckUtf8(value) => {
                let text = format!("{}({}, {});", self.helper("str_check", &Ty::Str), operand(f, value), s.line);
                self.line(indent, &text);
            }
            StmtKind::Borrow(id, place) => {
                let (target, ty) = self.place_typed(f, place, s.line, true);
                let text = format!("{} *{} = &{target};", self.c_type(&ty), local_name(f, *id));
                self.line(indent, &text);
            }
            StmtKind::Retain(id) | StmtKind::Drop(id) => {
                let kind = if matches!(s.kind, StmtKind::Retain(_)) { "retain" } else { "release" };
                let text = self.count_call(kind, &f.locals[*id].ty, &local_name(f, *id));
                self.line(indent, &text);
            }
            StmtKind::Eval(rv) => {
                let Rvalue::Call(fid, _, args) = rv else { unreachable!("only calls are evaluated for effect") };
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
                    Ty::Str => format!("{}({v});", self.helper("str_print", ty)),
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
                Arg::Mut(place) => format!("&{}", self.place_mut(f, place, line)),
            })
            .collect();
        format!("{}({})", self.fn_names[fid], args.join(", "))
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
            Rvalue::Bin(bin, a, b, Ty::Str) => {
                let not = if *bin == BinOp::Ne { "!" } else { "" };
                format!("{not}{}({}, {})", self.helper("str_eq", &Ty::Str), op(a), op(b))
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
            Rvalue::Call(fid, _, args) => self.call(f, *fid, args, line),
            Rvalue::Required { .. } => unreachable!("a required call reached code generation"),
            Rvalue::Hash(value, Ty::Str) => format!("{}({})", self.helper("str_hash", &Ty::Str), op(value)),
            Rvalue::Hash(value, _) => format!("pithy_hash((uint64_t){})", op(value)),
            Rvalue::HashMix(a, b) => format!("pithy_hash_mix({}, {})", op(a), op(b)),
            Rvalue::Struct(fields) => {
                let Ty::Struct(sid, _) = ty else { unreachable!() };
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
                let Ty::Enum(eid, _) = ty else { unreachable!() };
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
                let Ty::Array(elem, _) = ty else { unreachable!() };
                let slot = format!("{name}.data[i]");
                // Each element is one more owner of the value.
                let retain = self.count_call("retain", elem, &slot);
                self.line(indent, &format!("{c_ty} {name};"));
                self.line(
                    indent,
                    &format!("for (size_t i = 0; i < {len}; i++) {{ {slot} = {}; {retain} }}", op(value)),
                );
                return;
            }
            Rvalue::VecNew(elems) => {
                if elems.is_empty() {
                    "NULL".to_string()
                } else {
                    let len = elems.len();
                    self.line(indent, &format!("{c_ty} {name} = {}({len});", self.helper("vec_alloc", ty)));
                    for (i, elem) in elems.iter().enumerate() {
                        self.line(indent, &format!("{name}->data[{i}] = {};", op(elem)));
                    }
                    self.line(indent, &format!("{name}->len = {len};"));
                    return;
                }
            }
            Rvalue::VecRepeat(value, len) => {
                if *len == 0 {
                    "NULL".to_string()
                } else {
                    let Ty::Vec(elem) = ty else { unreachable!() };
                    let slot = format!("{name}->data[i]");
                    let retain = self.count_call("retain", elem, &slot);
                    self.line(indent, &format!("{c_ty} {name} = {}({len});", self.helper("vec_alloc", ty)));
                    self.line(
                        indent,
                        &format!("for (size_t i = 0; i < {len}; i++) {{ {slot} = {}; {retain} }}", op(value)),
                    );
                    self.line(indent, &format!("{name}->len = {len};"));
                    return;
                }
            }
            Rvalue::Str(text) if text.is_empty() => "NULL".to_string(),
            Rvalue::Str(text) => format!("{}({}, {})", self.helper("str_lit", ty), c_string(text), text.len()),
            Rvalue::Len(place) => {
                let (vec, vec_ty) = self.place_typed(f, place, line, false);
                format!("{}({vec})", self.helper("vec_len", &vec_ty))
            }
            Rvalue::Pop(place) => {
                let (vec, vec_ty) = self.place_typed(f, place, line, true);
                format!("{}(&{vec})", self.helper("vec_pop", &vec_ty))
            }
        };
        self.line(indent, &format!("{c_ty} {name} = {init};"));
    }
}
