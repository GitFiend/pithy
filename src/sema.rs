//! Name resolution, type checking, the exclusivity check, and lowering to IR,
//! in one pass over each function body.
//!
//! Inference only flows downwards and forwards. Every expression is checked
//! with an optional `hint`: the type its context requires. A numeric literal
//! takes the hint as its type (else `i32` or `f64`), and a generic call,
//! struct literal or enum constructor uses it to fill in type parameters that
//! its arguments do not determine. Nothing later in the function can change
//! the type of an earlier expression.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::*;
use crate::diag::{Diag, SourceMap, Span};
use crate::ir::{self, LocalId, Operand, Place, Proj, Rvalue};
use crate::types::*;

#[derive(Clone, PartialEq)]
struct ParamSig {
    ty: Ty,
    is_mut: bool,
}

struct Sig {
    type_params: Vec<String>,
    /// The traits that bound each type parameter.
    bounds: Vec<Vec<usize>>,
    params: Vec<ParamSig>,
    ret: Ty,
}

/// A function that a trait requires. Its signature has one type parameter,
/// `Self`, which is also the type of its first parameter.
struct Requirement {
    name: String,
    param_names: Vec<String>,
    sig: Sig,
}

impl Requirement {
    /// The function a type needs in order to meet the requirement, as source.
    fn show(&self, tt: &TypeTable, ty: &Ty) -> String {
        let self_arg = [ty.clone()];
        let params: Vec<String> = self
            .param_names
            .iter()
            .zip(&self.sig.params)
            .map(|(name, p)| {
                format!(
                    "{}{name}: {}",
                    if p.is_mut { "mut " } else { "" },
                    tt.name(&p.ty.subst(&self_arg))
                )
            })
            .collect();
        let ret = match &self.sig.ret {
            Ty::Unit => String::new(),
            ret => format!(": {}", tt.name(&ret.subst(&self_arg))),
        };
        format!("fn {}({}){ret}", self.name, params.join(", "))
    }
}

/// Traits are structural: only the requirements matter, not the name.
struct TraitDef {
    name: String,
    reqs: Vec<Requirement>,
}

#[derive(Clone, Copy)]
enum TypeDef {
    Struct(usize),
    Enum(usize),
    /// An `extern type`, which only a `ptr` can name.
    Extern(usize),
}

/// What a call resolves to.
#[derive(Clone)]
enum Callee {
    User(ir::FuncId),
    /// A function required by a bound of the caller's type parameter. Which
    /// function that is depends on the type the caller is compiled for.
    Required,
    /// The function value at a place: a function-typed variable or field.
    Value(Place),
}

/// What a function name means for one type of first argument.
enum Found<'g> {
    Func(ir::FuncId),
    Required(&'g Requirement),
    /// The `eq` or `hash` of a struct, an enum, an array or a `Vec`, or the
    /// `eq` of a `Map`, for which the program defines none. The compiler
    /// writes it from the members, provided each member has one.
    Derived,
}

/// The packages of a program and what each source file can see.
pub struct Packages {
    /// The name of each package, as diagnostics show it. The prelude is
    /// package 0, and the program's main package is package 1.
    pub names: Vec<String>,
    /// The path each package is imported by: `os` for the standard
    /// library's, and empty for the prelude and a main package with none.
    pub paths: Vec<String>,
    /// The first of the standard library's packages, which come last.
    pub std_base: usize,
    /// The package of each source file and the packages it imports, by the
    /// file's index in the source map.
    pub files: Vec<FileScope>,
}

pub struct FileScope {
    pub pkg: usize,
    /// The packages the file imports, by the name it uses for each.
    pub imports: HashMap<String, usize>,
    /// The names the file imports to use alone, by the name it uses for each.
    pub named: HashMap<String, NamedImport>,
}

/// A name listed in an import: `import "gui" { Window }`.
pub struct NamedImport {
    pub pkg: usize,
    /// The name the file gives the package.
    pub pkg_name: String,
    /// The name in the package.
    pub name: Ident,
    /// Where the file's name for it is written.
    pub local_span: Span,
}

/// The main package. Its names, like the prelude's, are shown without one.
const MAIN_PKG: usize = 1;

struct Globals<'a> {
    sm: &'a SourceMap,
    pkgs: &'a Packages,
    /// The keys of the `pub` types, traits, globals and constants.
    pub_keys: HashSet<String>,
    /// The package of every function that is not the prelude's, and the
    /// `pub` ones.
    fn_pkgs: HashMap<ir::FuncId, usize>,
    pub_fns: HashSet<ir::FuncId>,
    /// For each function name, the packages other than the prelude that
    /// declare one. `x.f()` may reach the one in the package of `x`'s type.
    fn_name_pkgs: HashMap<String, Vec<usize>>,
    /// Uses of a name another package does not make `pub`, found where no
    /// list of diagnostics is at hand.
    private_uses: RefCell<Vec<Diag>>,
    types: HashMap<String, TypeDef>,
    tt: TypeTable,
    overloads: Overloads,
    /// Signature of every function, by id.
    sigs: Vec<Sig>,
    traits: Vec<TraitDef>,
    trait_ids: HashMap<String, usize>,
    /// The prelude's `Eq` and `Hash` traits, which give the signatures of a
    /// derived `eq` and `hash`.
    eq_trait: usize,
    hash_trait: usize,
    /// Names that some trait requires. A call to one is always chosen by the
    /// type of its first argument.
    required: HashSet<String>,
    /// The global variables, and the id of each by name.
    globals: Vec<ir::Global>,
    global_ids: HashMap<String, ir::GlobalId>,
    /// The constants, the id of each by name, and how far each has got.
    const_decls: Vec<&'a ConstDecl>,
    const_ids: HashMap<String, usize>,
    consts: RefCell<Vec<ConstState>>,
    /// The prelude's `shared`, `weak` and `upgrade`, which may take a type
    /// with a `drop`: they put it in a box or work on a handle to one.
    boxing_fns: HashSet<ir::FuncId>,
    /// The functions declared `unsafe fn`, which only `unsafe` code calls.
    unsafe_fns: HashSet<ir::FuncId>,
    /// `offset` and `copy_to_vec`, which count in elements, so the size of
    /// the element must be known.
    sized_ptr_fns: HashSet<ir::FuncId>,
    /// The prelude's functions for pointers, which a call does in place, so
    /// that a trap in one reports the line of the call.
    ptr_builtins: HashSet<ir::FuncId>,
    /// The `extern fn`s, whose `ptr` and `cstr` parameters take lends.
    extern_fns: HashSet<ir::FuncId>,
}

impl Globals<'_> {
    /// The scope of the file a span is in.
    fn scope(&self, span: Span) -> &FileScope {
        &self.pkgs.files[self.sm.file_index(span.start)]
    }

    /// The package a span is in.
    fn pkg_at(&self, span: Span) -> usize {
        self.scope(span).pkg
    }

    /// The key a declaration's name is kept under.
    fn decl_key(&self, name: &Ident) -> String {
        key(self.pkg_at(name.span), &name.name)
    }

    /// A package's name for diagnostics and generated names: alone in the
    /// prelude and the main package, and after the package's name elsewhere.
    fn display(&self, pkg: usize, name: &str) -> String {
        if pkg <= MAIN_PKG {
            name.to_string()
        } else {
            format!("{}.{name}", self.pkgs.names[pkg])
        }
    }

    /// Whether a declaration's name is already taken in its package, or by
    /// the prelude, whose names every package sees.
    fn taken<T>(&self, map: &HashMap<String, T>, name: &Ident) -> bool {
        map.contains_key(&self.decl_key(name)) || map.contains_key(&name.name)
    }

    /// The keys a name written at a span may be kept under, in the order to
    /// try them, each with its package. `pkg.name` is the name in an
    /// imported package; a name alone is the file's package's, one the file
    /// imports by name, or the prelude's.
    fn keys(&self, span: Span, name: &str) -> Vec<(String, usize)> {
        let scope = self.scope(span);
        if let Some((alias, rest)) = name.split_once('.') {
            return match scope.imports.get(alias) {
                Some(&pkg) => vec![(key(pkg, rest), pkg)],
                None => Vec::new(),
            };
        }
        let mut keys = vec![(key(scope.pkg, name), scope.pkg)];
        if let Some(named) = scope.named.get(name) {
            keys.push((key(named.pkg, &named.name.name), named.pkg));
        }
        if scope.pkg != PRELUDE_PKG {
            keys.push((name.to_string(), PRELUDE_PKG));
        }
        keys
    }

    /// The name a file imports by name, when `name` is one.
    fn named(&self, span: Span, name: &str) -> Option<&NamedImport> {
        self.scope(span).named.get(name)
    }

    /// What a type, trait, global or constant name written at a span means.
    /// A name another package does not make `pub` is reported, and found
    /// anyway so that it causes no more errors. A name imported by name was
    /// checked at its import.
    fn find<T: Copy>(&self, map: &HashMap<String, T>, span: Span, name: &str) -> Option<T> {
        let here = self.pkg_at(span);
        let (key, pkg) = self
            .keys(span, name)
            .into_iter()
            .find(|(key, _)| map.contains_key(key))?;
        if pkg != here
            && pkg != PRELUDE_PKG
            && !self.pub_keys.contains(&key)
            && self.named(span, name).is_none()
        {
            self.private(span, name, pkg);
        }
        map.get(&key).copied()
    }

    fn private(&self, span: Span, name: &str, pkg: usize) {
        let short = name.rsplit('.').next().unwrap_or(name);
        let mut uses = self.private_uses.borrow_mut();
        // A name can be looked up more than once on its way to a value.
        if uses.iter().all(|d| d.span != span) {
            uses.push(Diag::new(
                span,
                format!(
                    "`{short}` is not `pub` in package `{}`",
                    self.pkgs.names[pkg]
                ),
            ));
        }
    }

    /// Reports a call from a span to a function another package does not
    /// make `pub`.
    fn check_fn_visible(&self, span: Span, name: &str, fid: ir::FuncId) {
        if let Some(&pkg) = self.fn_pkgs.get(&fid)
            && pkg != self.pkg_at(span)
            && !self.pub_fns.contains(&fid)
        {
            self.private(span, name, pkg);
        }
    }

    /// The package of the standard library with an import path.
    fn std_pkg(&self, path: &str) -> usize {
        let std = &self.pkgs.paths[self.pkgs.std_base..];
        let i = std
            .iter()
            .position(|p| p == path)
            .unwrap_or_else(|| panic!("the standard library has `{path}`"));
        self.pkgs.std_base + i
    }

    /// The functions a call written `name(...)` at a span may reach, as
    /// `call` finds them: `pkg.f` in the package, a name the file imports by
    /// name in its package, and otherwise what `fns_named` gives.
    fn callee_fns(&self, span: Span, name: &str) -> Vec<ir::FuncId> {
        let fns = match name.split_once('.') {
            Some((alias, rest)) => match self.scope(span).imports.get(alias) {
                Some(&pkg) => self.overloads.named(&key(pkg, rest)).to_vec(),
                None => Vec::new(),
            },
            None => match self.named(span, name) {
                Some(n) if self.fns_named(span, name).is_empty() => {
                    self.overloads.named(&key(n.pkg, &n.name.name)).to_vec()
                }
                _ => self.fns_named(span, name),
            },
        };
        fns.into_iter().map(|(_, f)| f).collect()
    }

    /// The functions of a name, declared in the package of a span or the
    /// prelude, that a plain call there may reach.
    fn fns_named(&self, span: Span, name: &str) -> Vec<(Option<Head>, usize)> {
        let here = self.pkg_at(span);
        self.keys(span, name)
            .iter()
            .filter(|(_, pkg)| *pkg == here || *pkg == PRELUDE_PKG)
            .flat_map(|(key, _)| self.overloads.named(key).iter().copied())
            .collect()
    }

    /// Whether the program gives values of the type a `drop` function.
    fn has_drop(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Struct(..) | Ty::Enum(..))
            && self
                .overloads
                .named(&key(self.tt.pkg_of(ty), "drop"))
                .iter()
                .any(|(h, _)| *h == ty.head())
    }

    /// A type with a `drop` that a value of `ty` would hold outside of a
    /// `Shared` box, where nothing would run the `drop`. The fields of a
    /// struct or enum are checked where it is declared, so only its type
    /// arguments are looked at here.
    fn loose_drop(&self, ty: &Ty) -> Option<Ty> {
        if self.has_drop(ty) {
            return Some(ty.clone());
        }
        self.loose_drop_inside(ty)
    }

    /// As `loose_drop`, for what the value holds rather than the value itself.
    fn loose_drop_inside(&self, ty: &Ty) -> Option<Ty> {
        match ty {
            Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().find_map(|a| self.loose_drop(a)),
            Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) => self.loose_drop(elem),
            Ty::Map(key, value) => self.loose_drop(key).or_else(|| self.loose_drop(value)),
            _ => None,
        }
    }

    /// The diagnostic for a value of a type with a `drop` kept outside of a
    /// `Shared`. `what` says what would hold it.
    fn loose_drop_msg(&self, what: &str, found: &Ty) -> String {
        let name = self.tt.name(found);
        format!(
            "{what} a `{name}` outside of a `Shared`; `{name}` has a `drop`, which runs only for a value in a `Shared` box, so keep it in one: `shared(...)`"
        )
    }
}

/// A constant is worked out the first time it is needed, so constants can
/// use each other in any order.
#[derive(Clone)]
enum ConstState {
    Todo,
    /// Being worked out: needing it again means it is defined by itself.
    Busy,
    /// Its value, or `None` if an error was reported for it.
    Done(Option<Operand>),
}

pub fn check<'a>(
    module: &'a Module,
    sm: &'a SourceMap,
    pkgs: &'a Packages,
) -> Result<ir::Program, Vec<Diag>> {
    let mut diags = Vec::new();
    let mut g = Globals {
        sm,
        pkgs,
        pub_keys: HashSet::new(),
        fn_pkgs: HashMap::new(),
        pub_fns: HashSet::new(),
        fn_name_pkgs: HashMap::new(),
        private_uses: RefCell::new(Vec::new()),
        types: HashMap::new(),
        tt: TypeTable::default(),
        overloads: Overloads::default(),
        sigs: Vec::new(),
        traits: Vec::new(),
        trait_ids: HashMap::new(),
        eq_trait: 0,
        hash_trait: 0,
        required: HashSet::new(),
        globals: Vec::new(),
        global_ids: HashMap::new(),
        const_decls: Vec::new(),
        const_ids: HashMap::new(),
        consts: RefCell::new(Vec::new()),
        boxing_fns: HashSet::new(),
        unsafe_fns: HashSet::new(),
        sized_ptr_fns: HashSet::new(),
        ptr_builtins: HashSet::new(),
        extern_fns: HashSet::new(),
    };

    // Constants first: a type can use one as an array length.
    for item in &module.items {
        let Item::Const(d) = item else { continue };
        if g.taken(&g.const_ids, &d.name) {
            diags.push(Diag::new(
                d.name.span,
                format!("`{}` is already defined", d.name.name),
            ));
            continue;
        }
        let key = g.decl_key(&d.name);
        if d.is_pub {
            g.pub_keys.insert(key.clone());
        }
        g.const_ids.insert(key, g.const_decls.len());
        g.const_decls.push(d);
        g.consts.borrow_mut().push(ConstState::Todo);
    }

    // Type names first, so declarations can refer to each other in any order.
    let mut declared: Vec<Option<TypeDef>> = Vec::new();
    for item in &module.items {
        let (name, type_params) = match item {
            Item::Struct(s) => (&s.name, &s.type_params),
            Item::Enum(e) => (&e.name, &e.type_params),
            Item::ExternType(name, is_pub) => {
                if Ty::primitive(&name.name).is_some() || g.taken(&g.types, name) {
                    diags.push(Diag::new(
                        name.span,
                        format!("type `{}` is already defined", name.name),
                    ));
                } else {
                    let key = g.decl_key(name);
                    if *is_pub {
                        g.pub_keys.insert(key.clone());
                    }
                    g.types.insert(key, TypeDef::Extern(g.tt.externs.len()));
                    let pkg = g.pkg_at(name.span);
                    g.tt.externs.push(g.display(pkg, &name.name));
                    g.tt.extern_pkgs.push(pkg);
                }
                declared.push(None);
                continue;
            }
            _ => {
                declared.push(None);
                continue;
            }
        };
        let built_in = Ty::primitive(&name.name).is_some()
            || matches!(
                name.name.as_str(),
                "Vec" | "String" | "Map" | "Shared" | "Weak" | "ptr" | "cstr"
            );
        if built_in || g.taken(&g.types, name) {
            diags.push(Diag::new(
                name.span,
                format!("type `{}` is already defined", name.name),
            ));
            declared.push(None);
            continue;
        }
        let params = type_param_names(type_params.iter(), &mut diags);
        let pkg = g.pkg_at(name.span);
        let shown = g.display(pkg, &name.name);
        let (def, is_pub) = match item {
            Item::Struct(s) => {
                g.tt.structs.push(StructDef {
                    name: shown,
                    pkg,
                    params,
                    fields: Vec::new(),
                    field_pubs: Vec::new(),
                    packed: false,
                    align: None,
                    field_aligns: Vec::new(),
                });
                (TypeDef::Struct(g.tt.structs.len() - 1), s.is_pub)
            }
            Item::Enum(e) => {
                g.tt.enums.push(EnumDef {
                    name: shown,
                    pkg,
                    params,
                    variants: Vec::new(),
                });
                (TypeDef::Enum(g.tt.enums.len() - 1), e.is_pub)
            }
            _ => unreachable!(),
        };
        let key = g.decl_key(name);
        if is_pub {
            g.pub_keys.insert(key.clone());
        }
        g.types.insert(key, def);
        declared.push(Some(def));
    }

    for (item, def) in module.items.iter().zip(&declared) {
        match (item, def) {
            (Item::Struct(s), Some(TypeDef::Struct(id))) => {
                let mut fields: Vec<(String, Ty)> = Vec::new();
                let mut field_aligns = Vec::new();
                let mut field_pubs = Vec::new();
                for (((fname, fty), align), is_pub) in
                    s.fields.iter().zip(&s.field_aligns).zip(&s.field_pubs)
                {
                    if fields.iter().any(|(n, _)| *n == fname.name) {
                        diags.push(Diag::new(
                            fname.span,
                            format!("duplicate field `{}`", fname.name),
                        ));
                        continue;
                    }
                    let ty = resolve_type(&g, &g.tt.structs[*id].params, fty, &mut diags);
                    // A packed struct's fields can sit at any address, so
                    // only those that no pointer is ever made to, or whose
                    // pointers need no alignment, can go in one.
                    // A generic one is reported once, below.
                    if s.packed.is_some()
                        && s.type_params.is_empty()
                        && ty != Ty::Error
                        && !packable(&ty, true)
                    {
                        diags.push(Diag::new(
                            fty.span(),
                            "a field of a `@packed` struct may be misaligned, so it can only be a number, a `bool`, a `ptr`, or a fixed array of `u8`, `i8` or `bool`",
                        ));
                    }
                    fields.push((fname.name.clone(), ty));
                    field_pubs.push(*is_pub);
                    field_aligns.push(align.and_then(|a| check_align(a, &mut diags)));
                }
                if let Some(span) = s.packed
                    && !s.type_params.is_empty()
                {
                    diags.push(Diag::new(
                        span,
                        "a `@packed` struct cannot have type parameters, because each of its fields must be checked",
                    ));
                }
                let def = &mut g.tt.structs[*id];
                def.fields = fields;
                def.field_pubs = field_pubs;
                def.field_aligns = field_aligns;
                def.packed = s.packed.is_some();
                def.align = s.align.and_then(|a| check_align(a, &mut diags));
            }
            (Item::Enum(e), Some(TypeDef::Enum(id))) => {
                let mut variants: Vec<VariantDef> = Vec::new();
                for v in &e.variants {
                    if variants.iter().any(|d| d.name == v.name.name) {
                        diags.push(Diag::new(
                            v.name.span,
                            format!("duplicate variant `{}`", v.name.name),
                        ));
                        continue;
                    }
                    let payload = v
                        .payload
                        .iter()
                        .map(|t| resolve_type(&g, &g.tt.enums[*id].params, t, &mut diags))
                        .collect();
                    variants.push(VariantDef {
                        name: v.name.name.clone(),
                        payload,
                    });
                }
                g.tt.enums[*id].variants = variants;
            }
            _ => {}
        }
    }

    // A type stored inline inside itself would have infinite size, so a
    // field or payload through which a type reaches itself is kept in a box
    // of its own. Nothing about the type changes for the program: the box
    // is looked through wherever the field is used. Boxing one field can
    // break the cycle for other types, so the table is updated as it goes.
    for def in declared.iter().flatten() {
        let (kind, id) = match *def {
            TypeDef::Struct(id) => (true, id),
            TypeDef::Enum(id) => (false, id),
            TypeDef::Extern(_) => continue,
        };
        let count = if kind {
            g.tt.structs[id].fields.len()
        } else {
            g.tt.enums[id].variants.len()
        };
        for i in 0..count {
            let slots = if kind {
                1
            } else {
                g.tt.enums[id].variants[i].payload.len()
            };
            for j in 0..slots {
                let ty = if kind {
                    g.tt.structs[id].fields[i].1.clone()
                } else {
                    g.tt.enums[id].variants[i].payload[j].clone()
                };
                if !reaches(&ty, *def, &g.tt, 0) {
                    continue;
                }
                let boxed = Ty::Rc(Rc::new(ty));
                if kind {
                    g.tt.structs[id].fields[i].1 = boxed;
                } else {
                    g.tt.enums[id].variants[i].payload[j] = boxed;
                }
            }
        }
    }

    // A type that holds itself with larger type arguments, such as
    // `Grow<T>` holding a `Vec<Grow<[T; 2]>>`, needs an endless series of
    // types, which cannot be compiled.
    for (item, def) in module.items.iter().zip(&declared) {
        let (Some(def), Item::Struct(StructDecl { name, .. }) | Item::Enum(EnumDecl { name, .. })) =
            (def, item)
        else {
            continue;
        };
        let ty = match def {
            TypeDef::Struct(id) => Ty::Struct(*id, own_params(&g.tt.structs[*id].params)),
            TypeDef::Enum(id) => Ty::Enum(*id, own_params(&g.tt.enums[*id].params)),
            TypeDef::Extern(_) => continue,
        };
        if grows(&ty, &g.tt, &mut HashSet::new()) {
            diags.push(Diag::new(
                name.span,
                format!(
                    "type `{}` holds itself with ever larger type arguments, which would need an endless series of types",
                    name.name
                ),
            ));
        }
    }

    let Some(TypeDef::Enum(option)) = g.types.get("Option").copied() else {
        panic!("the prelude must declare the `Option` enum");
    };
    // Traits. A trait cannot mention another, so one pass is enough.
    let self_param = ["Self".to_string()];
    for item in &module.items {
        let Item::Trait(t) = item else { continue };
        if g.taken(&g.trait_ids, &t.name) {
            diags.push(Diag::new(
                t.name.span,
                format!("trait `{}` is already defined", t.name.name),
            ));
            continue;
        }
        let mut reqs: Vec<Requirement> = Vec::new();
        for f in &t.funcs {
            if reqs.iter().any(|r| r.name == f.name.name) {
                let msg = format!(
                    "trait `{}` already requires a function `{}`",
                    t.name.name, f.name.name
                );
                diags.push(Diag::new(f.name.span, msg));
                continue;
            }
            let params: Vec<ParamSig> = f
                .params
                .iter()
                .map(|p| ParamSig {
                    ty: resolve_type(&g, &self_param, &p.ty, &mut diags),
                    is_mut: p.is_mut,
                })
                .collect();
            let ret = f
                .ret
                .as_ref()
                .map_or(Ty::Unit, |t| resolve_type(&g, &self_param, t, &mut diags));
            match params.first().map(|p| &p.ty) {
                Some(Ty::Param(..)) => {}
                Some(Ty::Error) => continue,
                _ => {
                    diags.push(Diag::new(
                        f.name.span,
                        "the first parameter of a trait function must have the type `Self`, which decides the function a call reaches",
                    ));
                    continue;
                }
            }
            g.required.insert(f.name.name.clone());
            reqs.push(Requirement {
                name: f.name.name.clone(),
                param_names: f.params.iter().map(|p| p.name.name.clone()).collect(),
                sig: Sig {
                    type_params: self_param.to_vec(),
                    bounds: vec![Vec::new()],
                    params,
                    ret,
                },
            });
        }
        let key = g.decl_key(&t.name);
        if t.is_pub {
            g.pub_keys.insert(key.clone());
        }
        g.trait_ids.insert(key, g.traits.len());
        let pkg = g.pkg_at(t.name.span);
        g.traits.push(TraitDef {
            name: g.display(pkg, &t.name.name),
            reqs,
        });
    }

    let prelude_trait = |name: &str, func: &str| match g.trait_ids.get(name) {
        Some(&id) if matches!(&g.traits[id].reqs[..], [req] if req.name == func) => id,
        _ => panic!("the prelude must declare the `{name}` trait, which requires `{func}`"),
    };
    g.eq_trait = prelude_trait("Eq", "eq");
    g.hash_trait = prelude_trait("Hash", "hash");

    // The compiler's own functions come first, so a program that redefines
    // one gets the error on its own declaration.
    let mut funcs = builtin_funcs(&mut g);
    let first_user = funcs.len();

    let mut func_decls: Vec<&FuncDecl> = Vec::new();
    for item in &module.items {
        let Item::Func(f) = item else { continue };
        let type_params = type_param_names(f.type_params.iter().map(|p| &p.name), &mut diags);
        let bounds: Vec<Vec<usize>> = f
            .type_params
            .iter()
            .map(|p| {
                p.bounds
                    .iter()
                    .filter_map(|b| trait_named(&g, b, &mut diags))
                    .collect()
            })
            .collect();
        let params: Vec<ParamSig> = f
            .params
            .iter()
            .map(|p| ParamSig {
                ty: if f.extern_sym.is_some() {
                    resolve_extern_param(&g, &p.ty, &mut diags)
                } else {
                    resolve_param_type(&g, &type_params, &p.ty, &mut diags)
                },
                is_mut: p.is_mut,
            })
            .collect();
        let ret = f
            .ret
            .as_ref()
            .map_or(Ty::Unit, |t| resolve_type(&g, &type_params, t, &mut diags));

        // Functions may share a name when the first parameter tells them apart.
        let name = &f.name.name;
        // A `drop` is called by the compiler, for every value of its type.
        if name == "drop" {
            let fits = matches!(&params[..], [p] if p.is_mut && matches!(p.ty, Ty::Struct(..) | Ty::Enum(..) | Ty::Error))
                && ret == Ty::Unit;
            let why = if !fits {
                Some(
                    "a `drop` function takes a struct or an enum as its one parameter and returns nothing: `fn drop(mut x: Type)`",
                )
            } else if bounds.iter().any(|b| !b.is_empty()) {
                Some(
                    "a `drop` function runs for every value of its type, so its type parameters cannot have bounds",
                )
            } else {
                None
            };
            if let Some(why) = why {
                diags.push(Diag::new(f.name.span, why));
                continue;
            }
        }
        // The compiler calls these by itself, where no `unsafe` is written.
        if f.is_unsafe && matches!(name.as_str(), "main" | "drop" | "eq" | "hash") {
            let why = match name.as_str() {
                "main" => "`main` is called when the program starts, so it cannot be an `unsafe fn`; put an `unsafe` block in its body".to_string(),
                "drop" => "`drop` runs by itself, where no `unsafe` is written, so it cannot be an `unsafe fn`; put an `unsafe` block in its body".to_string(),
                "eq" => "`eq` is called by `==`, where no `unsafe` is written, so it cannot be an `unsafe fn`; put an `unsafe` block in its body".to_string(),
                _ => "`hash` is called for `Map` keys, where no `unsafe` is written, so it cannot be an `unsafe fn`; put an `unsafe` block in its body".to_string(),
            };
            diags.push(Diag::new(f.name.span, why));
        }
        let first = params.first().map(|p| &p.ty);
        let head = first.and_then(Ty::head);
        let others = g.fns_named(f.name.span, name);
        let clash = if name == "print" {
            Some(String::new())
        } else if head.is_some() && others.iter().any(|(h, _)| *h == head) {
            Some(format!(" for `{}`", head_name(&g.tt, head.unwrap())))
        } else if !others.is_empty()
            && first != Some(&Ty::Error)
            && (head.is_none() || others.iter().any(|(h, _)| h.is_none()))
        {
            Some("; functions can share a name only when their first parameters have different types".to_string())
        } else {
            None
        };
        if let Some(detail) = clash {
            // The prelude's names are every package's.
            let by_prelude =
                !f.in_prelude && others.iter().all(|(_, id)| !g.fn_pkgs.contains_key(id));
            let by = if by_prelude { " by the prelude" } else { "" };
            diags.push(Diag::new(
                f.name.span,
                if detail.starts_with(';') {
                    format!("function `{name}` is already defined{by}{detail}")
                } else {
                    format!("function `{name}` is already defined{detail}{by}")
                },
            ));
            continue;
        }
        // The compiler finds these in the package of their type, so that
        // every package releases, compares and hashes a type the same way.
        let pkg = g.pkg_at(f.name.span);
        if matches!(name.as_str(), "drop" | "eq" | "hash")
            && pkg != PRELUDE_PKG
            && let Some(first) = params.first()
            && first.ty != Ty::Error
            && !matches!(first.ty, Ty::Param(..))
            && g.tt.pkg_of(&first.ty) != pkg
        {
            let of_type = g.tt.pkg_of(&first.ty);
            let place = if of_type == PRELUDE_PKG {
                "a built-in type has only the compiler's".to_string()
            } else {
                format!("it goes in package `{}`", g.pkgs.names[of_type])
            };
            diags.push(Diag::new(
                f.name.span,
                format!(
                    "`{name}` for `{}` is found in the package of its type, which is not this one; {place}",
                    g.tt.name(&first.ty)
                ),
            ));
            continue;
        }
        if f.body.is_none() && matches!(name.as_str(), "shared" | "weak" | "upgrade") {
            g.boxing_fns.insert(g.sigs.len());
        }
        if f.body.is_none() && f.extern_sym.is_none() {
            if matches!(name.as_str(), "offset" | "copy_to_vec") {
                g.sized_ptr_fns.insert(g.sigs.len());
            }
            if matches!(
                name.as_str(),
                "null" | "is_null" | "offset" | "copy_to_vec" | "from_cstr"
            ) {
                g.ptr_builtins.insert(g.sigs.len());
            }
        }
        if f.is_unsafe {
            g.unsafe_fns.insert(g.sigs.len());
        }
        if f.extern_sym.is_some() {
            g.extern_fns.insert(g.sigs.len());
        }
        let pkg = g.pkg_at(f.name.span);
        g.overloads.add(&key(pkg, name), head, g.sigs.len());
        if pkg != PRELUDE_PKG {
            g.fn_pkgs.insert(g.sigs.len(), pkg);
            let pkgs = g.fn_name_pkgs.entry(name.clone()).or_default();
            if !pkgs.contains(&pkg) {
                pkgs.push(pkg);
            }
        }
        if f.is_pub {
            g.pub_fns.insert(g.sigs.len());
        }
        g.sigs.push(Sig {
            type_params,
            bounds,
            params,
            ret,
        });
        func_decls.push(f);
    }

    // An `extern fn` takes and returns plain data, which has the same
    // layout in C and is passed the same way.
    for (i, f) in func_decls.iter().enumerate() {
        if f.extern_sym.is_none() {
            continue;
        }
        let sig = &g.sigs[first_user + i];
        if f.name.name == "main" {
            diags.push(Diag::new(f.name.span, "`main` cannot be an `extern fn`"));
        }
        for (p, ps) in f.params.iter().zip(&sig.params) {
            let why = match &ps.ty {
                Ty::Ptr(_) => None,
                Ty::CStr if p.is_mut => {
                    Some("C only reads a `cstr`, so it cannot be `mut`".to_string())
                }
                Ty::CStr => None,
                ty => not_plain(&g.tt, ty, "passed to"),
            };
            if let Some(why) = why {
                diags.push(Diag::new(p.ty.span(), why));
            }
        }
        if let Some(texpr) = &f.ret
            && let Some(why) = not_plain(&g.tt, &sig.ret, "returned from")
        {
            diags.push(Diag::new(texpr.span(), why));
        }
    }

    // Now that every `drop` is known: a value of a type with one can only
    // be kept in a `Shared`, which runs it.
    for (item, def) in module.items.iter().zip(&declared) {
        match (item, def) {
            (Item::Struct(s), Some(TypeDef::Struct(id))) => {
                for ((_, texpr), (_, ty)) in s.fields.iter().zip(&g.tt.structs[*id].fields) {
                    if let Some(found) = g.loose_drop(ty) {
                        diags.push(Diag::new(
                            texpr.span(),
                            g.loose_drop_msg("this field would hold", &found),
                        ));
                    }
                }
            }
            (Item::Enum(e), Some(TypeDef::Enum(id))) => {
                for (v, vd) in e.variants.iter().zip(&g.tt.enums[*id].variants) {
                    for (texpr, ty) in v.payload.iter().zip(&vd.payload) {
                        if let Some(found) = g.loose_drop(ty) {
                            diags.push(Diag::new(
                                texpr.span(),
                                g.loose_drop_msg("this variant would hold", &found),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for (i, f) in func_decls.iter().enumerate() {
        if let Some(texpr) = &f.ret
            && let Some(found) = g.loose_drop(&g.sigs[first_user + i].ret)
        {
            diags.push(Diag::new(
                texpr.span(),
                g.loose_drop_msg("this function would return", &found),
            ));
        }
    }

    for item in &module.items {
        let Item::Check(c) = item else { continue };
        let ty = resolve_type(&g, &[], &c.ty, &mut diags);
        for t in &c.traits {
            let Some(trait_id) = trait_named(&g, t, &mut diags) else {
                continue;
            };
            if ty == Ty::Error {
                continue;
            }
            if let Err(why) = satisfies(&g, &[], &ty, trait_id, &mut Vec::new()) {
                diags.push(Diag::new(c.ty.span(), why));
            }
        }
    }

    // Global variables. Each states its type, so functions can use them in
    // any order.
    let mut global_decls: Vec<&GlobalDecl> = Vec::new();
    for item in &module.items {
        let Item::Global(d) = item else { continue };
        let name = &d.name.name;
        let ty = resolve_type(&g, &[], &d.ty, &mut diags);
        let clash = if g.taken(&g.global_ids, &d.name) || g.taken(&g.const_ids, &d.name) {
            Some("defined")
        } else if !g.fns_named(d.name.span, name).is_empty() {
            Some("a function")
        } else {
            None
        };
        if let Some(what) = clash {
            diags.push(Diag::new(
                d.name.span,
                format!("`{name}` is already {what}"),
            ));
            continue;
        }
        if let Some(found) = g.loose_drop(&ty) {
            diags.push(Diag::new(
                d.ty.span(),
                g.loose_drop_msg("this global would hold", &found),
            ));
        }
        let key = g.decl_key(&d.name);
        if d.is_pub {
            g.pub_keys.insert(key.clone());
        }
        g.global_ids.insert(key, g.globals.len());
        let pkg = g.pkg_at(d.name.span);
        g.globals.push(ir::Global {
            name: g.display(pkg, name),
            ty,
        });
        global_decls.push(d);
    }

    check_named_imports(&g, &mut diags);

    // Every constant is worked out, used or not.
    for (id, d) in g.const_decls.iter().enumerate() {
        if !g.fns_named(d.name.span, &d.name.name).is_empty() {
            diags.push(Diag::new(
                d.name.span,
                format!("`{}` is already a function", d.name.name),
            ));
        }
        const_value(&g, id, d.name.span, &mut diags);
    }

    // The function each closure body becomes, numbered after the declared ones.
    let mut closures = Vec::new();
    let closure_base = first_user + func_decls.len();
    for (i, f) in func_decls.iter().enumerate() {
        funcs.push(match &f.body {
            Some(body) => check_func(
                &g,
                f,
                body,
                first_user + i,
                closure_base,
                &mut closures,
                &mut diags,
            ),
            None if f.extern_sym.is_some() => extern_func(&g, f, first_user + i),
            None => prelude_func(&g, f, first_user + i),
        });
    }
    let init = if global_decls.is_empty() {
        None
    } else {
        Some(check_globals(
            &g,
            &global_decls,
            closure_base,
            &mut closures,
            &mut diags,
        ))
    };
    funcs.extend(closures);
    let init = init.map(|f| {
        funcs.push(f);
        funcs.len() - 1
    });

    // `main` may take the command-line arguments, which `os.args` makes, and
    // may return the exit status.
    let mut args_fn = None;
    let main = match g.overloads.named(&key(MAIN_PKG, "main")) {
        [(_, id), ..] => {
            let sig = &g.sigs[*id];
            let takes_args = match &sig.params[..] {
                [] => Some(false),
                [p] if !p.is_mut && p.ty == Ty::Vec(Rc::new(Ty::Str)) => Some(true),
                _ => None,
            };
            let ret_ok = matches!(sig.ret, Ty::Unit | Ty::Int(IntTy::I32));
            match takes_args {
                Some(takes) if ret_ok && sig.type_params.is_empty() => {
                    if takes {
                        let os = g.std_pkg("os");
                        args_fn = g.overloads.named(&key(os, "args")).iter().map(|&(_, f)| f).find(|&f| {
                            g.sigs[f].params.is_empty() && g.sigs[f].ret == sig.params[0].ty
                        });
                        assert!(args_fn.is_some(), "`os` declares `fn args(): Vec<String>`");
                    }
                }
                _ => diags.push(Diag::new(
                    func_decls[*id - first_user].name.span,
                    "`main` is `fn main()` or `fn main(args: Vec<String>)`, and may return an `i32` exit status",
                )),
            }
            *id
        }
        [] => {
            let end = sm.end();
            diags.push(Diag::new(Span { start: end, end }, "no `main` function"));
            0
        }
    };

    diags.append(&mut g.private_uses.borrow_mut());
    if diags.is_empty() {
        Ok(ir::Program {
            types: g.tt,
            funcs,
            main,
            args_fn,
            globals: g.globals,
            init,
            option,
            overloads: g.overloads,
            key_fns: HashMap::new(),
            drops: HashMap::new(),
        })
    } else {
        diags.sort_by_key(|d| d.span.start);
        Err(diags)
    }
}

/// The `eq` and `hash` that the compiler supplies for numbers, `bool` and
/// `String`. A float has no `hash`: `NaN` is not equal to itself, so a float
/// cannot be looked up by its hash.
fn builtin_funcs(g: &mut Globals) -> Vec<ir::Func> {
    use IntTy::*;
    let mut tys: Vec<Ty> = [I8, I16, I32, I64, U8, U16, U32, U64, Usize]
        .map(Ty::Int)
        .to_vec();
    tys.extend([
        Ty::Bool,
        Ty::Str,
        Ty::Float(FloatTy::F32),
        Ty::Float(FloatTy::F64),
    ]);
    let mut funcs = Vec::new();
    for ty in &tys {
        for name in ["eq", "hash"] {
            let (arity, ret, rv) = if name == "eq" {
                (
                    2,
                    Ty::Bool,
                    Rvalue::Bin(BinOp::Eq, Operand::Local(0), Operand::Local(1), ty.clone()),
                )
            } else if matches!(ty, Ty::Float(_)) {
                continue;
            } else {
                (1, Ty::Int(U64), Rvalue::Hash(Operand::Local(0), ty.clone()))
            };
            let local = |ty: &Ty| ir::Local {
                name: None,
                ty: ty.clone(),
                by_ref: false,
                guard: false,
            };
            let mut locals = vec![local(ty); arity];
            locals.push(local(&ret));
            let stmt = |kind| ir::Stmt { kind, line: 0 };
            g.overloads.add(name, ty.head(), g.sigs.len());
            g.sigs.push(Sig {
                type_params: Vec::new(),
                bounds: Vec::new(),
                params: vec![
                    ParamSig {
                        ty: ty.clone(),
                        is_mut: false
                    };
                    arity
                ],
                ret: ret.clone(),
            });
            funcs.push(ir::Func {
                name: name.to_string(),
                span: Span { start: 0, end: 0 },
                overloaded: true,
                builtin: true,
                type_params: 0,
                type_args: Vec::new(),
                params: arity,
                ret,
                locals,
                body: vec![
                    stmt(ir::StmtKind::Let(arity, rv)),
                    stmt(ir::StmtKind::Return(Some(Operand::Local(arity)))),
                ],
                map_keys: Vec::new(),
                captures: None,
                boxed: false,
                extern_sym: None,
            });
        }
    }
    funcs
}

/// The body of a function that the prelude declares without one. The
/// declaration gives the signature, and is checked and called like any other.
fn prelude_func(g: &Globals, f: &FuncDecl, id: ir::FuncId) -> ir::Func {
    let sig = &g.sigs[id];
    let mut locals: Vec<ir::Local> = f
        .params
        .iter()
        .zip(&sig.params)
        .map(|(p, ps)| ir::Local {
            name: Some(p.name.name.clone()),
            ty: ps.ty.clone(),
            by_ref: ps.is_mut,
            guard: false,
        })
        .collect();
    let stmt = |kind| ir::Stmt { kind, line: 0 };
    let first = Place {
        local: 0,
        proj: Vec::new(),
    };
    let second = Operand::Local(1);
    let mut map_keys = Vec::new();
    let body = if f.name.name == "push" {
        vec![
            stmt(ir::StmtKind::Push(first, second)),
            stmt(ir::StmtKind::Return(None)),
        ]
    } else {
        let rv = match f.name.name.as_str() {
            "shared" => Rvalue::SharedNew(Operand::Local(0)),
            "weak" => Rvalue::WeakNew(Operand::Local(0)),
            "upgrade" => Rvalue::Upgrade(Operand::Local(0)),
            "pop" => Rvalue::Pop(first),
            "null" => Rvalue::PtrNull,
            "is_null" => Rvalue::PtrIsNull(Operand::Local(0)),
            "offset" => Rvalue::PtrOffset(Operand::Local(0), second),
            "copy_to_vec" => Rvalue::PtrToVec(Operand::Local(0), second),
            "from_cstr" => Rvalue::FromCStr(Operand::Local(0)),
            "get" => Rvalue::MapGet(first, second),
            "has" => Rvalue::MapHas(first, second),
            "remove" => Rvalue::MapRemove(first, second),
            other => {
                panic!("the prelude declares `{other}`, which the compiler does not implement")
            }
        };
        // The three for a `Map` look a key up, of the type of their second parameter.
        if let (Some(Ty::Map(..)), Some(key)) =
            (sig.params.first().map(|p| &p.ty), sig.params.get(1))
        {
            map_keys.push(key.ty.clone());
        }
        let result = locals.len();
        locals.push(ir::Local {
            name: None,
            ty: sig.ret.clone(),
            by_ref: false,
            guard: false,
        });
        vec![
            stmt(ir::StmtKind::Let(result, rv)),
            stmt(ir::StmtKind::Return(Some(Operand::Local(result)))),
        ]
    };
    ir::Func {
        name: g.display(g.pkg_at(f.name.span), &f.name.name),
        span: f.name.span,
        overloaded: g.overloads.named(&g.decl_key(&f.name)).len() > 1,
        builtin: true,
        type_params: sig.type_params.len(),
        type_args: Vec::new(),
        params: f.params.len(),
        ret: sig.ret.clone(),
        locals,
        body,
        map_keys,
        captures: None,
        boxed: false,
        extern_sym: None,
    }
}

/// An `extern fn`: its parameters and no body. The C library supplies it.
fn extern_func(g: &Globals, f: &FuncDecl, id: ir::FuncId) -> ir::Func {
    let sig = &g.sigs[id];
    let locals = f
        .params
        .iter()
        .zip(&sig.params)
        .map(|(p, ps)| ir::Local {
            name: Some(p.name.name.clone()),
            ty: ps.ty.clone(),
            // A `mut` pointer is the pointer, to more than one value.
            by_ref: ps.is_mut && !matches!(ps.ty, Ty::Ptr(_)),
            guard: false,
        })
        .collect();
    ir::Func {
        name: g.display(g.pkg_at(f.name.span), &f.name.name),
        span: f.name.span,
        overloaded: g.overloads.named(&g.decl_key(&f.name)).len() > 1,
        // Like the compiler's own functions, it is emitted only if called,
        // so a binding to a symbol the platform lacks is harmless unused.
        builtin: true,
        type_params: 0,
        type_args: Vec::new(),
        params: f.params.len(),
        ret: sig.ret.clone(),
        locals,
        body: Vec::new(),
        map_keys: Vec::new(),
        captures: None,
        boxed: false,
        extern_sym: f.extern_sym.clone(),
    }
}

/// Why a type cannot be a parameter or result of an `extern fn`, if it cannot.
/// Plain data is numbers, `bool`, and structs of plain data and fixed arrays
/// of it. A fixed array alone is not, because C passes arrays by pointer.
fn not_plain(tt: &TypeTable, ty: &Ty, verb: &str) -> Option<String> {
    match ty {
        Ty::Unit | Ty::Error => None,
        Ty::Array(..) => Some(format!(
            "a fixed array cannot be {verb} C by value, because C passes arrays by pointer; put it in a struct"
        )),
        _ if is_plain(tt, ty) => None,
        _ => Some(format!(
            "a `{}` cannot be {verb} C: an `extern fn` takes and returns only numbers, `bool`, and structs of these",
            tt.name(ty)
        )),
    }
}

/// Plain data: laid out as in C, with no handle the compiler counts.
fn is_plain(tt: &TypeTable, ty: &Ty) -> bool {
    match ty {
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Ptr(_) => true,
        Ty::Array(elem, _) => is_plain(tt, elem),
        // C has no struct without fields.
        Ty::Struct(id, args) => {
            let def = &tt.structs[*id];
            !def.fields.is_empty() && def.fields.iter().all(|(_, t)| is_plain(tt, &t.subst(args)))
        }
        _ => false,
    }
}

/// Whether a type can be a field of a `@packed` struct: a number or `bool`,
/// which is only ever copied in and out of the field, or an array of
/// one-byte elements, which a pointer can reach at any address.
fn packable(ty: &Ty, top: bool) -> bool {
    match ty {
        Ty::Int(IntTy::U8 | IntTy::I8) | Ty::Bool => true,
        Ty::Int(_) | Ty::Float(_) | Ty::Ptr(_) => top,
        Ty::Array(elem, _) => packable(elem, false),
        _ => false,
    }
}

/// The `n` of an `@align(n)`, if it is a power of two no larger than a page.
fn check_align(a: Align, diags: &mut Vec<Diag>) -> Option<u64> {
    if a.value.is_power_of_two() && a.value <= 4096 {
        Some(a.value)
    } else {
        diags.push(Diag::new(
            a.span,
            "an alignment is a power of two from 1 to 4096",
        ));
        None
    }
}

/// A head as it is named in a diagnostic.
fn head_name(tt: &TypeTable, head: Head) -> String {
    match head {
        Head::Int(t) => t.name().to_string(),
        Head::Float(t) => t.name().to_string(),
        Head::Bool => "bool".to_string(),
        Head::Str => "String".to_string(),
        Head::Vec => "Vec".to_string(),
        Head::Map => "Map".to_string(),
        Head::Rc => "Rc".to_string(),
        Head::Shared => "Shared".to_string(),
        Head::Weak => "Weak".to_string(),
        Head::Ptr => "ptr".to_string(),
        Head::CStr => "cstr".to_string(),
        Head::Extern(id) => tt.externs[id].clone(),
        Head::Array(len) => format!("arrays of length {len}"),
        Head::Struct(id) => tt.structs[id].name.clone(),
        Head::Enum(id) => tt.enums[id].name.clone(),
    }
}

fn trait_named(g: &Globals, name: &Ident, diags: &mut Vec<Diag>) -> Option<usize> {
    let id = g.find(&g.trait_ids, name.span, &name.name);
    if id.is_none() {
        diags.push(Diag::new(
            name.span,
            format!("unknown trait `{}`", name.name),
        ));
    }
    id
}

/// Checks the names each file imports by name: each must be a `pub` name of
/// the package other than a variable, and the name the file uses for it must
/// mean nothing else there.
fn check_named_imports(g: &Globals, diags: &mut Vec<Diag>) {
    let declares = |k: &str| {
        g.types.contains_key(k)
            || g.trait_ids.contains_key(k)
            || g.const_ids.contains_key(k)
            || g.global_ids.contains_key(k)
            || !g.overloads.named(k).is_empty()
    };
    for scope in &g.pkgs.files {
        let mut named: Vec<(&String, &NamedImport)> = scope.named.iter().collect();
        named.sort_by_key(|(_, n)| n.local_span.start);
        for (local, n) in named {
            let name = &n.name.name;
            let k = key(n.pkg, name);
            let fns = g.overloads.named(&k);
            let problem = if g.global_ids.contains_key(&k) {
                Some(format!(
                    "`{name}` is a variable, and variables are not imported by name, so that a change to one shows where it is made; write `{}.{name}`",
                    n.pkg_name
                ))
            } else if !declares(&k) {
                Some(format!("package `{}` has no `{name}`", n.pkg_name))
            } else if !g.pub_keys.contains(&k) && !fns.iter().any(|(_, f)| g.pub_fns.contains(f)) {
                Some(format!(
                    "`{name}` is not `pub` in package `{}`",
                    g.pkgs.names[n.pkg]
                ))
            } else {
                None
            };
            if let Some(msg) = problem {
                diags.push(Diag::new(n.name.span, msg));
            }
            let clash = if declares(&key(scope.pkg, local)) {
                Some("is declared in this package as well")
            } else if declares(local) || Ty::primitive(local).is_some() {
                Some("is a name in the prelude")
            } else if scope.imports.contains_key(local) {
                Some("is the name of an imported package")
            } else {
                None
            };
            if let Some(what) = clash {
                diags.push(Diag::new(
                    n.local_span,
                    format!("`{local}` {what}; import it under another name with `as`"),
                ));
            }
        }
    }
}

/// Where a function is looked for by name.
#[derive(Clone, Copy)]
enum Reach {
    /// For a bound, `==` or a `Map` key: in the package of the type, so
    /// that every package finds the same one.
    Bound,
    /// For a call `f(x)` written in a package: there.
    Plain(usize),
    /// For a call `x.f()` written in a package: there, or in the package of
    /// the type of `x`.
    Method(usize),
    /// For a call `pkg.f(x)`: in that package only.
    In(usize),
    /// For a call `f(x)` with `f` imported by name from a package: there,
    /// or a bound's requirement.
    Named(usize),
}

/// The meaning of `name` in a call whose first argument has type `first`.
/// `bounds` are the bounds of the type parameters in scope. Besides the
/// packages `reach` gives, the prelude is searched, unless the call names a
/// package.
fn find_fn<'g>(
    g: &'g Globals,
    bounds: &[Vec<usize>],
    name: &str,
    first: &Ty,
    reach: Reach,
) -> Option<Found<'g>> {
    if !matches!(reach, Reach::In(_))
        && let Ty::Param(i, _) = first
        && let Some(req) = bounds[*i]
            .iter()
            .flat_map(|&t| &g.traits[t].reqs)
            .find(|r| r.name == name)
    {
        return Some(Found::Required(req));
    }
    let of_type = g.tt.pkg_of(first);
    let pkgs = match reach {
        Reach::Bound => vec![of_type],
        Reach::Plain(here) => vec![here],
        Reach::Method(here) => vec![here, of_type],
        Reach::In(pkg) | Reach::Named(pkg) => vec![pkg],
    };
    for pkg in pkgs {
        if pkg != PRELUDE_PKG
            && let Some(fid) = g.overloads.find(&key(pkg, name), first)
        {
            return Some(Found::Func(fid));
        }
    }
    if matches!(reach, Reach::In(_) | Reach::Named(_)) {
        return None;
    }
    if let Some(fid) = g.overloads.find(name, first) {
        return Some(Found::Func(fid));
    }
    let derived = match first {
        Ty::Struct(..) | Ty::Enum(..) | Ty::Array(..) | Ty::Vec(_) | Ty::Rc(_) => {
            name == "eq" || name == "hash"
        }
        // The entries of a map have no order to hash them in. A `Shared` is
        // equal only to itself, and where its box lies is not a stable hash.
        Ty::Map(..) | Ty::Shared(_) | Ty::Ptr(_) => name == "eq",
        _ => false,
    };
    derived.then_some(Found::Derived)
}

/// The requirement whose signature a derived `eq` or `hash` has.
fn derived_req<'g>(g: &'g Globals, name: &str) -> (usize, &'g Requirement) {
    let trait_id = if name == "eq" {
        g.eq_trait
    } else {
        g.hash_trait
    };
    (trait_id, &g.traits[trait_id].reqs[0])
}

/// Checks that the compiler can write `eq` or `hash` for a type: each of its
/// fields, payloads or elements must have one.
fn derivable(
    g: &Globals,
    bounds: &[Vec<usize>],
    name: &str,
    ty: &Ty,
    open: &mut Vec<(Ty, usize)>,
) -> Result<(), String> {
    let (trait_id, _) = derived_req(g, name);
    if let Ty::Map(key, value) = ty {
        // Comparing two maps looks each key of one up in the other.
        satisfies(g, bounds, key, g.eq_trait, open)?;
        satisfies(g, bounds, key, g.hash_trait, open)?;
        return satisfies(g, bounds, value, trait_id, open);
    }
    let members = match ty {
        Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) => vec![(**elem).clone()],
        // Two handles are compared, not the values they reach.
        Ty::Shared(_) | Ty::Ptr(_) => Vec::new(),
        _ => g.tt.members(ty),
    };
    members
        .iter()
        .try_for_each(|member| satisfies(g, bounds, member, trait_id, open))
}

/// Checks that the type has every function the trait requires, and says why
/// if it does not. `bounds` are the bounds of the type parameters that the
/// type may mention. `open` holds the questions being answered further up;
/// meeting one again means the functions refer to each other, which is fine.
fn satisfies(
    g: &Globals,
    bounds: &[Vec<usize>],
    ty: &Ty,
    trait_id: usize,
    open: &mut Vec<(Ty, usize)>,
) -> Result<(), String> {
    let question = (ty.clone(), trait_id);
    if open.contains(&question) {
        return Ok(());
    }
    open.push(question);
    let result = missing_requirement(g, bounds, ty, trait_id, open);
    open.pop();
    match result {
        Some(why) => Err(format!(
            "`{}` does not satisfy `{}`: {why}",
            g.tt.name(ty),
            g.traits[trait_id].name
        )),
        None => Ok(()),
    }
}

/// Why the type does not satisfy the trait, if it does not.
fn missing_requirement(
    g: &Globals,
    bounds: &[Vec<usize>],
    ty: &Ty,
    trait_id: usize,
    open: &mut Vec<(Ty, usize)>,
) -> Option<String> {
    let self_arg = [ty.clone()];
    for req in &g.traits[trait_id].reqs {
        let shown = req.show(&g.tt, ty);
        let fid = match find_fn(g, bounds, &req.name, ty, Reach::Bound) {
            // A type parameter has what its own bounds require.
            Some(Found::Required(own)) => {
                if own.sig.params != req.sig.params || own.sig.ret != req.sig.ret {
                    return Some(format!(
                        "its bounds require a `{}` that is not `{shown}`",
                        req.name
                    ));
                }
                continue;
            }
            Some(Found::Derived) => {
                let wanted = &derived_req(g, &req.name).1.sig;
                if wanted.params != req.sig.params || wanted.ret != req.sig.ret {
                    return Some(format!(
                        "its `{}` does not have the signature `{shown}`",
                        req.name
                    ));
                }
                match derivable(g, bounds, &req.name, ty, open) {
                    Ok(()) => continue,
                    Err(why) => return Some(why),
                }
            }
            // A call through a bound does not write `unsafe`.
            Some(Found::Func(fid)) if g.unsafe_fns.contains(&fid) => {
                return Some(format!(
                    "its `{}` is an `unsafe fn`, which a bound cannot require",
                    req.name
                ));
            }
            Some(Found::Func(fid)) => fid,
            None if matches!(ty, Ty::Param(..)) => {
                return Some(format!("none of its bounds requires `{shown}`"));
            }
            None => {
                let of_type = g.tt.pkg_of(ty);
                let head = ty.head();
                let elsewhere = g
                    .fn_name_pkgs
                    .get(&req.name)
                    .into_iter()
                    .flatten()
                    .any(|&p| {
                        g.overloads
                            .named(&key(p, &req.name))
                            .iter()
                            .any(|(h, _)| h.is_some() && *h == head)
                    });
                if elsewhere && of_type == PRELUDE_PKG {
                    return Some(format!(
                        "a bound is met only by functions in the package of the type, and a built-in type's package is the prelude, so its `{}` here does not count",
                        req.name
                    ));
                } else if elsewhere {
                    return Some(format!(
                        "a bound is met only by functions in the package of the type, `{}`, so a `{}` in another package does not count",
                        g.pkgs.names[of_type], req.name
                    ));
                }
                return Some(format!("there is no `{shown}`"));
            }
        };
        let sig = &g.sigs[fid];
        let want: Vec<Ty> = req
            .sig
            .params
            .iter()
            .map(|p| p.ty.subst(&self_arg))
            .collect();
        let want_ret = req.sig.ret.subst(&self_arg);
        let same_marks = sig.params.iter().map(|p| p.is_mut).eq(req
            .sig
            .params
            .iter()
            .map(|p| p.is_mut));
        let type_args = instantiate(
            sig.type_params.len(),
            sig.params.iter().map(|p| &p.ty),
            &sig.ret,
            &want,
            &want_ret,
        );
        let Some(type_args) = type_args.filter(|_| same_marks) else {
            return Some(format!(
                "its `{}` does not have the signature `{shown}`",
                req.name
            ));
        };
        for (arg, arg_bounds) in type_args.iter().zip(&sig.bounds) {
            for &bound in arg_bounds {
                if let Err(why) = satisfies(g, bounds, arg, bound, open) {
                    return Some(why);
                }
            }
        }
    }
    None
}

fn type_param_names<'a>(
    params: impl Iterator<Item = &'a Ident>,
    diags: &mut Vec<Diag>,
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for p in params {
        if names.contains(&p.name) {
            diags.push(Diag::new(
                p.span,
                format!("duplicate type parameter `{}`", p.name),
            ));
        }
        names.push(p.name.clone());
    }
    names
}

/// Resolves a written type. `params` are the type parameters in scope.
fn resolve_type(g: &Globals, params: &[String], t: &TypeExpr, diags: &mut Vec<Diag>) -> Ty {
    match t {
        TypeExpr::Name(id, arg_exprs) if id.name == "ptr" => {
            let [arg] = &arg_exprs[..] else {
                let msg = format!(
                    "`ptr` takes 1 type argument(s), but {} were given",
                    arg_exprs.len()
                );
                diags.push(Diag::new(id.span, msg));
                return Ty::Error;
            };
            // A C type can be named only here, behind a pointer.
            if let TypeExpr::Name(name, args) = arg
                && args.is_empty()
                && let Some(TypeDef::Extern(eid)) = g.find(&g.types, name.span, &name.name)
            {
                return Ty::Ptr(Rc::new(Ty::Extern(eid)));
            }
            let elem = resolve_type(g, params, arg, diags);
            match elem {
                Ty::Error => Ty::Error,
                // A generic function can take any pointer; going through one
                // needs `unsafe`.
                Ty::Param(..) | Ty::Ptr(_) => Ty::Ptr(Rc::new(elem)),
                _ if is_plain(&g.tt, &elem) => Ty::Ptr(Rc::new(elem)),
                _ => {
                    let msg = format!(
                        "a `ptr` points at plain data or an `extern type`, not a `{}`",
                        g.tt.name(&elem)
                    );
                    diags.push(Diag::new(arg.span(), msg));
                    Ty::Error
                }
            }
        }
        TypeExpr::Name(id, arg_exprs) => {
            let args: Vec<Ty> = arg_exprs
                .iter()
                .map(|a| resolve_type(g, params, a, diags))
                .collect();
            let (wanted, ty) = if let Some(i) = params.iter().position(|p| *p == id.name) {
                (0, Ty::Param(i, Rc::from(id.name.as_str())))
            } else if let Some(ty) = Ty::primitive(&id.name) {
                (0, ty)
            } else if id.name == "String" {
                (0, Ty::Str)
            } else if id.name == "Vec" {
                (
                    1,
                    args.first()
                        .map_or(Ty::Error, |elem| Ty::Vec(Rc::new(elem.clone()))),
                )
            } else if id.name == "Shared" {
                (
                    1,
                    args.first()
                        .map_or(Ty::Error, |inner| Ty::Shared(Rc::new(inner.clone()))),
                )
            } else if id.name == "Weak" {
                (
                    1,
                    args.first()
                        .map_or(Ty::Error, |inner| Ty::Weak(Rc::new(inner.clone()))),
                )
            } else if id.name == "cstr" {
                diags.push(Diag::new(
                    id.span,
                    "`cstr` can only be the type of an `extern fn` parameter; elsewhere, text is a `String`",
                ));
                return Ty::Error;
            } else if id.name == "Map" {
                let ty = match &args[..] {
                    [key, value] => Ty::Map(Rc::new(key.clone()), Rc::new(value.clone())),
                    _ => Ty::Error,
                };
                (2, ty)
            } else {
                match g.find(&g.types, id.span, &id.name).as_ref() {
                    Some(TypeDef::Struct(sid)) => (
                        g.tt.structs[*sid].params.len(),
                        Ty::Struct(*sid, args.clone()),
                    ),
                    Some(TypeDef::Enum(eid)) => {
                        (g.tt.enums[*eid].params.len(), Ty::Enum(*eid, args.clone()))
                    }
                    Some(TypeDef::Extern(_)) => {
                        let msg = format!(
                            "`{0}` is a C type whose size Pithy does not know, so it can only be used behind a pointer: `ptr<{0}>`",
                            id.name
                        );
                        diags.push(Diag::new(id.span, msg));
                        return Ty::Error;
                    }
                    None => {
                        let msg = if !g
                            .keys(id.span, &id.name)
                            .iter()
                            .all(|(k, _)| !g.trait_ids.contains_key(k))
                        {
                            format!("`{}` is a trait, not a type", id.name)
                        } else if id.name == "Self" {
                            "`Self` can only be used inside a trait".to_string()
                        } else {
                            format!("unknown type `{}`", id.name)
                        };
                        diags.push(Diag::new(id.span, msg));
                        return Ty::Error;
                    }
                }
            };
            if args.len() != wanted {
                let msg = format!(
                    "`{}` takes {wanted} type argument(s), but {} were given",
                    id.name,
                    args.len()
                );
                diags.push(Diag::new(id.span, msg));
                return Ty::Error;
            }
            if args.contains(&Ty::Error) {
                Ty::Error
            } else {
                ty
            }
        }
        // Outside a parameter, a function value is always one that can be stored.
        TypeExpr::Fn(..) => resolve_fn_type(g, params, t, true, diags),
        TypeExpr::Array(elem, len, span) => {
            let elem = resolve_type(g, params, elem, diags);
            let Some(len) = const_len(g, len, diags) else {
                return Ty::Error;
            };
            if len == 0 {
                diags.push(Diag::new(*span, "zero-length arrays are not supported yet"));
                return Ty::Error;
            }
            if elem == Ty::Error {
                Ty::Error
            } else {
                Ty::Array(Rc::new(elem), len)
            }
        }
    }
}

/// Resolves the type of an `extern fn` parameter, which can also be a
/// `ptr<T>` or a `cstr`.
fn resolve_extern_param(g: &Globals, t: &TypeExpr, diags: &mut Vec<Diag>) -> Ty {
    match t {
        TypeExpr::Name(id, args) if id.name == "cstr" && args.is_empty() => Ty::CStr,
        _ => resolve_param_type(g, &[], t, diags),
    }
}

/// Resolves the type of a parameter. A function type there is a function
/// lent for the call, unless it is written `escaping fn(...)`.
fn resolve_param_type(g: &Globals, params: &[String], t: &TypeExpr, diags: &mut Vec<Diag>) -> Ty {
    match t {
        TypeExpr::Fn(_, _, escaping, _) => resolve_fn_type(g, params, t, *escaping, diags),
        _ => resolve_type(g, params, t, diags),
    }
}

fn resolve_fn_type(
    g: &Globals,
    params: &[String],
    t: &TypeExpr,
    escaping: bool,
    diags: &mut Vec<Diag>,
) -> Ty {
    let TypeExpr::Fn(fn_params, ret, _, _) = t else {
        unreachable!()
    };
    let fn_params: Vec<(Ty, bool)> = fn_params
        .iter()
        .map(|(p, is_mut)| {
            let ty = match p {
                // A closure lent to one closure could run inside another
                // closure of the same call, which may hold the same variables.
                TypeExpr::Fn(_, _, false, span) => {
                    diags.push(Diag::new(
                        *span,
                        "a function type can only take a function that is `escaping`; write `escaping fn(...)`",
                    ));
                    Ty::Error
                }
                _ => resolve_type(g, params, p, diags),
            };
            (ty, *is_mut)
        })
        .collect();
    let ret = ret
        .as_ref()
        .map_or(Ty::Unit, |t| resolve_type(g, params, t, diags));
    if ret == Ty::Error || fn_params.iter().any(|(p, _)| *p == Ty::Error) {
        return Ty::Error;
    }
    Ty::Fn(Rc::new(FnTy {
        params: fn_params,
        ret,
        escaping,
    }))
}

/// Whether the types a value of `ty` can hold, directly or through any
/// handle, keep getting larger.
fn grows(ty: &Ty, tt: &TypeTable, seen: &mut HashSet<Ty>) -> bool {
    if ty.depth() > 32 {
        return true;
    }
    if !seen.insert(ty.clone()) {
        return false;
    }
    let parts: Vec<Ty> = match ty {
        Ty::Struct(..) | Ty::Enum(..) => tt.members(ty),
        Ty::Array(elem, _) | Ty::Vec(elem) | Ty::Rc(elem) | Ty::Shared(elem) | Ty::Weak(elem) => {
            vec![(**elem).clone()]
        }
        Ty::Map(key, value) => vec![(**key).clone(), (**value).clone()],
        Ty::Fn(f) => f.parts().cloned().collect(),
        _ => Vec::new(),
    };
    parts.iter().any(|p| grows(p, tt, seen))
}

/// Whether a value of `ty` holds a value of the declared type `target`
/// inline: not through a `Vec`, a `Map`, a box or a handle. A chain of type
/// arguments that keeps producing new types counts once it is deep enough.
fn reaches(ty: &Ty, target: TypeDef, tt: &TypeTable, depth: usize) -> bool {
    if depth > 64 {
        return true;
    }
    match (ty, target) {
        (Ty::Struct(id, _), TypeDef::Struct(t)) | (Ty::Enum(id, _), TypeDef::Enum(t))
            if *id == t =>
        {
            true
        }
        (Ty::Struct(..) | Ty::Enum(..), _) => tt
            .members(ty)
            .iter()
            .any(|m| reaches(m, target, tt, depth + 1)),
        (Ty::Array(elem, _), _) => reaches(elem, target, tt, depth + 1),
        _ => false,
    }
}

fn check_func(
    g: &Globals,
    f: &FuncDecl,
    block: &Block,
    id: ir::FuncId,
    closure_base: usize,
    closures: &mut Vec<ir::Func>,
    diags: &mut Vec<Diag>,
) -> ir::Func {
    let sig = &g.sigs[id];
    let mut cx = FnCx::new(
        g,
        diags,
        &f.name.name,
        closure_base,
        closures,
        &sig.type_params,
        &sig.bounds,
        sig.ret.clone(),
    );
    // The body of an `unsafe fn` is unsafe code throughout.
    cx.unsafe_depth = u32::from(f.is_unsafe);
    for (p, ps) in f.params.iter().zip(&sig.params) {
        let kind = if ps.is_mut {
            VarKind::MutParam
        } else {
            VarKind::Param
        };
        cx.declare(&p.name, ps.ty.clone(), kind);
    }
    let mut body = Vec::new();
    cx.push(&mut body, f.name.span, ir::StmtKind::StackCheck);
    cx.block(block, &mut body);
    if sig.ret != Ty::Unit && sig.ret != Ty::Error && !exits(block, false) {
        let msg = format!(
            "function `{}` must return a value of type `{}` on every path",
            f.name.name,
            g.tt.name(&sig.ret)
        );
        cx.err(f.name.span, msg);
    }
    ir::Func {
        name: g.display(g.pkg_at(f.name.span), &f.name.name),
        span: f.name.span,
        overloaded: g.overloads.named(&g.decl_key(&f.name)).len() > 1,
        builtin: f.in_prelude,
        type_params: sig.type_params.len(),
        type_args: Vec::new(),
        params: f.params.len(),
        ret: sig.ret.clone(),
        locals: cx.locals,
        body,
        map_keys: cx.map_keys,
        captures: None,
        boxed: false,
        extern_sym: None,
    }
}

/// The function that gives every global its first value, in the order they
/// are declared. It runs before `main`.
fn check_globals(
    g: &Globals,
    decls: &[&GlobalDecl],
    closure_base: usize,
    closures: &mut Vec<ir::Func>,
    diags: &mut Vec<Diag>,
) -> ir::Func {
    let mut cx = FnCx::new(
        g,
        diags,
        "globals",
        closure_base,
        closures,
        &[],
        &[],
        Ty::Unit,
    );
    let mut body = Vec::new();
    for (id, d) in decls.iter().enumerate() {
        if let Err(span) = constant(g, &d.init) {
            cx.err(
                span,
                "a global starts as a constant: a literal, a `const`, a closure, `null()`, a struct, an enum, an array or a `Vec` of constants, or an empty `Map`; set anything else from a function",
            );
            continue;
        }
        let ty = &g.globals[id].ty;
        if *ty == Ty::Error {
            continue;
        }
        let (op, got) = cx.expr(&d.init, Some(ty), &mut body);
        cx.expect(&got, ty, d.init.span);
        cx.push(&mut body, d.init.span, ir::StmtKind::GlobalInit(id, op));
    }
    ir::Func {
        name: "globals".to_string(),
        span: Span { start: 0, end: 0 },
        overloaded: false,
        builtin: false,
        type_params: 0,
        type_args: Vec::new(),
        params: 0,
        ret: Ty::Unit,
        locals: cx.locals,
        body,
        map_keys: cx.map_keys,
        captures: None,
        boxed: false,
        extern_sym: None,
    }
}

/// Checks that the first value of a global runs none of the program's code,
/// which could use a global that has no value yet. A `Map` with entries
/// would run the `hash` of its keys. On failure, gives the part at fault.
fn constant(g: &Globals, e: &Expr) -> Result<(), Span> {
    let is_enum = |e: &Expr| matches!(&e.kind, ExprKind::Name(n) if matches!(g.find(&g.types, e.span, n), Some(TypeDef::Enum(_))));
    match &e.kind {
        // A closure has nothing to capture here, and making one calls nothing.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Closure { .. } => Ok(()),
        ExprKind::Name(n) if g.find(&g.const_ids, e.span, n).is_some() => Ok(()),
        ExprKind::Unary(_, a) | ExprKind::Cast(a, _) | ExprKind::ArrayRepeat(a, _) => {
            constant(g, a)
        }
        ExprKind::Binary(op, a, b) if op.is_arithmetic() || op.is_bitwise() => {
            constant(g, a)?;
            constant(g, b)
        }
        ExprKind::ArrayLit(items) => items.iter().try_for_each(|item| constant(g, item)),
        ExprKind::StructLit { fields, .. } => {
            fields.iter().try_for_each(|(_, value)| constant(g, value))
        }
        ExprKind::Field(base, _) if is_enum(base) => Ok(()),
        // `c.null()`, the only pointer builtin that takes no arguments.
        ExprKind::Call { callee, args }
            if args.is_empty()
                && g.callee_fns(callee.span, &callee.name)
                    .iter()
                    .any(|f| g.ptr_builtins.contains(f)) =>
        {
            Ok(())
        }
        ExprKind::MethodCall { recv, args, .. } if is_enum(recv) => {
            args.iter().try_for_each(|arg| constant(g, &arg.expr))
        }
        _ => Err(e.span),
    }
}

/// The value of a constant, worked out the first time it is needed. `span`
/// is where it is needed.
fn const_value(g: &Globals, id: usize, span: Span, diags: &mut Vec<Diag>) -> Option<Operand> {
    let d = g.const_decls[id];
    let state = g.consts.borrow()[id].clone();
    match state {
        ConstState::Done(value) => return value,
        ConstState::Busy => {
            let msg = format!("constant `{}` is defined in terms of itself", d.name.name);
            diags.push(Diag::new(span, msg));
            return None;
        }
        ConstState::Todo => {}
    }
    g.consts.borrow_mut()[id] = ConstState::Busy;
    let want = d.ty.as_ref().map(|t| resolve_type(g, &[], t, diags));
    let value = match (&want, &d.ty) {
        (Some(Ty::Error), _) => None,
        (Some(ty), Some(written)) if !ty.is_numeric() && *ty != Ty::Bool => {
            diags.push(Diag::new(
                written.span(),
                "a constant is a number or a `bool`",
            ));
            None
        }
        _ => const_eval(g, &d.init, want.as_ref(), true, diags).map(|(op, _)| op),
    };
    g.consts.borrow_mut()[id] = ConstState::Done(value.clone());
    value
}

/// The value of an array length.
fn const_len(g: &Globals, e: &Expr, diags: &mut Vec<Diag>) -> Option<u64> {
    // Any integer type will do, so only a literal is steered to `usize`.
    let (op, ty) = const_eval(g, e, Some(&Ty::Int(IntTy::Usize)), false, diags)?;
    match op {
        Operand::Int(v, _) if v >= 0 => Some(v as u64),
        Operand::Int(..) => {
            diags.push(Diag::new(e.span, "an array length cannot be negative"));
            None
        }
        _ => {
            let msg = format!(
                "an array length must be an integer, found `{}`",
                g.tt.name(&ty)
            );
            diags.push(Diag::new(e.span, msg));
            None
        }
    }
}

/// Works an expression out while the program is compiled. It is checked
/// and lowered like any other, so it has the type and the value it would
/// have in a function, and then the few statements it lowers to are run
/// here. With `exact`, the hint is the type it must have.
fn const_eval(
    g: &Globals,
    e: &Expr,
    hint: Option<&Ty>,
    exact: bool,
    diags: &mut Vec<Diag>,
) -> Option<(Operand, Ty)> {
    if let Err(span) = const_form(g, e) {
        diags.push(Diag::new(
            span,
            "this must be known when the program is compiled: it can use numbers, `true` and `false`, constants, operators and `as`",
        ));
        return None;
    }
    let errors = diags.len();
    let mut closures = Vec::new();
    let mut cx = FnCx::new(g, diags, "const", 0, &mut closures, &[], &[], Ty::Unit);
    let mut body = Vec::new();
    let (op, ty) = cx.expr(e, hint, &mut body);
    if exact && let Some(want) = hint {
        cx.expect(&ty, want, e.span);
    }
    if cx.diags.len() > errors || ty == Ty::Error {
        return None;
    }
    let mut env = HashMap::new();
    match const_run(&body, &mut env).and_then(|()| const_get(&op, &env)) {
        Ok(value) => Some((value, ty)),
        Err(why) => {
            diags.push(Diag::new(e.span, format!("{why} in a constant")));
            None
        }
    }
}

/// Whether an expression is one that can be worked out here. On failure,
/// gives the part that is not.
fn const_form(g: &Globals, e: &Expr) -> Result<(), Span> {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => Ok(()),
        ExprKind::Name(n) if g.find(&g.const_ids, e.span, n).is_some() => Ok(()),
        ExprKind::Unary(_, a) | ExprKind::Cast(a, _) => const_form(g, a),
        ExprKind::Binary(_, a, b) => {
            const_form(g, a)?;
            const_form(g, b)
        }
        _ => Err(e.span),
    }
}

fn operand_type(op: &Operand) -> Ty {
    match op {
        Operand::Int(_, t) => Ty::Int(*t),
        Operand::Float(_, t) => Ty::Float(*t),
        Operand::Bool(_) => Ty::Bool,
        Operand::Local(_) => unreachable!("a constant has a value"),
    }
}

type ConstEnv = HashMap<LocalId, Operand>;

const NOT_CONST: &str = "something that only a running program can do";

fn const_get(op: &Operand, env: &ConstEnv) -> Result<Operand, &'static str> {
    match op {
        Operand::Local(id) => env.get(id).cloned().ok_or(NOT_CONST),
        other => Ok(other.clone()),
    }
}

/// Runs the statements of a constant expression. What would trap in a
/// running program is an error here, named as the trap is.
fn const_run(stmts: &[ir::Stmt], env: &mut ConstEnv) -> Result<(), &'static str> {
    for stmt in stmts {
        match &stmt.kind {
            ir::StmtKind::Let(id, rv) => {
                let value = const_rvalue(rv, env)?;
                env.insert(*id, value);
            }
            ir::StmtKind::Assign(place, op) if place.proj.is_empty() => {
                let value = const_get(op, env)?;
                env.insert(place.local, value);
            }
            // `&&` and `||` lower to this.
            ir::StmtKind::If(cond, then, els) => match const_get(cond, env)? {
                Operand::Bool(true) => const_run(then, env)?,
                Operand::Bool(false) => const_run(els, env)?,
                _ => return Err(NOT_CONST),
            },
            _ => return Err(NOT_CONST),
        }
    }
    Ok(())
}

/// A float as its type holds it. One that is not finite cannot be written
/// in the C that is emitted.
fn const_float(v: f64, t: FloatTy) -> Result<Operand, &'static str> {
    let v = match t {
        FloatTy::F32 => v as f32 as f64,
        FloatTy::F64 => v,
    };
    if v.is_finite() {
        Ok(Operand::Float(v, t))
    } else {
        Err("a result that is not a finite number")
    }
}

fn const_int(v: Option<i128>, t: IntTy, why: &'static str) -> Result<Operand, &'static str> {
    match v {
        Some(v) if v >= t.min() && v <= t.max() => Ok(Operand::Int(v, t)),
        _ => Err(why),
    }
}

/// The value of the type that has the same low bits as `v`: what the C
/// program gets when a result wraps around.
fn wrap_int(v: i128, t: IntTy) -> i128 {
    let bits = t.bits();
    let low = v & ((1i128 << bits) - 1);
    if t.signed() && low >= 1i128 << (bits - 1) {
        low - (1i128 << bits)
    } else {
        low
    }
}

fn const_rvalue(rv: &Rvalue, env: &ConstEnv) -> Result<Operand, &'static str> {
    let overflow = "integer overflow";
    let range = "conversion out of range";
    Ok(match rv {
        Rvalue::Use(op) => const_get(op, env)?,
        Rvalue::Not(op) => match const_get(op, env)? {
            Operand::Bool(b) => Operand::Bool(!b),
            Operand::Int(v, t) => Operand::Int(wrap_int(!v, t), t),
            _ => return Err(NOT_CONST),
        },
        Rvalue::Neg(op, _) => match const_get(op, env)? {
            Operand::Int(v, t) => const_int(v.checked_neg(), t, overflow)?,
            Operand::Float(v, t) => const_float(-v, t)?,
            _ => return Err(NOT_CONST),
        },
        Rvalue::Cast { value, to, .. } => match (const_get(value, env)?, to) {
            (Operand::Int(v, _), Ty::Int(t)) => const_int(Some(v), *t, range)?,
            (Operand::Int(v, _), Ty::Float(t)) => const_float(v as f64, *t)?,
            (Operand::Float(v, _), Ty::Float(t)) => const_float(v, *t)?,
            // Truncation, as in the emitted C. `NaN` fails the tests.
            (Operand::Float(v, _), Ty::Int(t)) => {
                let high = 2f64.powi(t.bits() as i32 - i32::from(t.signed()));
                let fits = v < high
                    && if !t.signed() {
                        v > -1.0
                    } else if t.bits() == 64 {
                        v >= -high
                    } else {
                        v > -high - 1.0
                    };
                if !fits {
                    return Err(range);
                }
                Operand::Int(v.trunc() as i128, *t)
            }
            _ => return Err(NOT_CONST),
        },
        Rvalue::Bin(op, a, b, _) => match (const_get(a, env)?, const_get(b, env)?) {
            (Operand::Int(a, t), Operand::Int(b, _)) => {
                if matches!(op, BinOp::Div | BinOp::Rem) && b == 0 {
                    return Err("division by zero");
                }
                let shift_ok = (0..i128::from(t.bits())).contains(&b);
                if matches!(op, BinOp::Shl | BinOp::Shr) && !shift_ok {
                    return Err("shift out of range");
                }
                let v = match op {
                    BinOp::Add => a.checked_add(b),
                    BinOp::Sub => a.checked_sub(b),
                    BinOp::Mul => a.checked_mul(b),
                    // Both are in range, and so is the result.
                    BinOp::BitAnd => Some(a & b),
                    BinOp::BitOr => Some(a | b),
                    BinOp::BitXor => Some(a ^ b),
                    BinOp::Shr => Some(a >> b),
                    BinOp::Shl => Some(wrap_int(a << b, t)),
                    BinOp::WrapAdd => Some(wrap_int(a.wrapping_add(b), t)),
                    BinOp::WrapSub => Some(wrap_int(a.wrapping_sub(b), t)),
                    BinOp::WrapMul => Some(wrap_int(a.wrapping_mul(b), t)),
                    // Both round towards zero, as C does.
                    BinOp::Div => a.checked_div(b),
                    BinOp::Rem => a.checked_rem(b),
                    BinOp::Eq => return Ok(Operand::Bool(a == b)),
                    BinOp::Ne => return Ok(Operand::Bool(a != b)),
                    BinOp::Lt => return Ok(Operand::Bool(a < b)),
                    BinOp::Le => return Ok(Operand::Bool(a <= b)),
                    BinOp::Gt => return Ok(Operand::Bool(a > b)),
                    BinOp::Ge => return Ok(Operand::Bool(a >= b)),
                    BinOp::And | BinOp::Or => return Err(NOT_CONST),
                };
                const_int(v, t, overflow)?
            }
            (Operand::Float(a, t), Operand::Float(b, _)) => {
                // An `f32` is worked out as one, to get what the program would.
                let (x, y) = match t {
                    FloatTy::F32 => (a as f32 as f64, b as f32 as f64),
                    FloatTy::F64 => (a, b),
                };
                let v = match op {
                    BinOp::Add => x + y,
                    BinOp::Sub => x - y,
                    BinOp::Mul => x * y,
                    BinOp::Div => x / y,
                    BinOp::Eq => return Ok(Operand::Bool(x == y)),
                    BinOp::Ne => return Ok(Operand::Bool(x != y)),
                    BinOp::Lt => return Ok(Operand::Bool(x < y)),
                    BinOp::Le => return Ok(Operand::Bool(x <= y)),
                    BinOp::Gt => return Ok(Operand::Bool(x > y)),
                    BinOp::Ge => return Ok(Operand::Bool(x >= y)),
                    _ => return Err(NOT_CONST),
                };
                const_float(v, t)?
            }
            (Operand::Bool(a), Operand::Bool(b)) => match op {
                BinOp::Eq => Operand::Bool(a == b),
                BinOp::Ne => Operand::Bool(a != b),
                _ => return Err(NOT_CONST),
            },
            _ => return Err(NOT_CONST),
        },
        _ => return Err(NOT_CONST),
    })
}

/// Whether control never reaches the end of the block. With `loop_exits`,
/// `break` and `continue` count as leaving it.
fn exits(b: &Block, loop_exits: bool) -> bool {
    match b.stmts.last().map(|s| &s.kind) {
        Some(StmtKind::Return(_)) => true,
        Some(StmtKind::Break | StmtKind::Continue) => loop_exits,
        Some(StmtKind::If {
            then,
            els: Some(els),
            ..
        }) => exits(then, loop_exits) && exits(els, loop_exits),
        Some(StmtKind::Match { arms, .. }) => {
            !arms.is_empty() && arms.iter().all(|a| exits(&a.body, loop_exits))
        }
        Some(StmtKind::Unsafe(body)) => exits(body, loop_exits),
        _ => false,
    }
}

/// A numeric literal expression, which has no type of its own until its
/// context supplies one.
fn is_untyped(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary(UnOp::Neg, inner) => is_untyped(inner),
        ExprKind::Binary(op, l, r) => {
            (op.is_arithmetic() || op.is_bitwise()) && is_untyped(l) && is_untyped(r)
        }
        _ => false,
    }
}

/// Whether evaluating the expression can run user code, and so can change a
/// variable that an earlier operand has already read.
fn has_call(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { .. } | ExprKind::MethodCall { .. } => true,
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Name(_) => false,
        ExprKind::Field(base, _) | ExprKind::Unary(_, base) | ExprKind::Cast(base, _) => {
            has_call(base)
        }
        ExprKind::ArrayRepeat(value, _) => has_call(value),
        ExprKind::Binary(_, a, b) => has_call(a) || has_call(b),
        ExprKind::Index(a, b, fallback) => {
            has_call(a) || has_call(b) || fallback.as_deref().is_some_and(has_call)
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, v)| has_call(v)),
        ExprKind::ArrayLit(elems) => elems.iter().any(has_call),
        ExprKind::MapLit(entries) => entries.iter().any(|(k, v)| has_call(k) || has_call(v)),
        // Writing a closure runs nothing; the call it is passed to does.
        ExprKind::Closure { .. } => false,
        // A branch can hold any statement.
        ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Unsafe(_) => true,
    }
}

/// Every name the statements of a block use that could be a variable.
fn block_names(b: &Block, out: &mut Vec<String>) {
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Let { init, .. } => expr_names(init, out),
            StmtKind::LetElse {
                init, else_block, ..
            } => {
                expr_names(init, out);
                block_names(else_block, out);
            }
            StmtKind::Assign { target, value, .. } => {
                expr_names(target, out);
                expr_names(value, out);
            }
            StmtKind::Expr(e) => expr_names(e, out),
            StmtKind::If { cond, then, els } => {
                expr_names(cond, out);
                block_names(then, out);
                if let Some(els) = els {
                    block_names(els, out);
                }
            }
            StmtKind::While { cond, body } => {
                expr_names(cond, out);
                block_names(body, out);
            }
            StmtKind::For {
                start, end, body, ..
            } => {
                expr_names(start, out);
                expr_names(end, out);
                block_names(body, out);
            }
            StmtKind::ForEach { iter, body, .. } | StmtKind::ForMap { iter, body, .. } => {
                expr_names(iter, out);
                block_names(body, out);
            }
            StmtKind::Match {
                scrutinee, arms, ..
            } => {
                expr_names(scrutinee, out);
                for arm in arms {
                    block_names(&arm.body, out);
                }
            }
            StmtKind::Return(value) => {
                if let Some(value) = value {
                    expr_names(value, out);
                }
            }
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Unsafe(body) => block_names(body, out),
        }
    }
}

fn expr_names(e: &Expr, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_) => {}
        ExprKind::Name(n) => out.push(n.clone()),
        ExprKind::Field(base, _) | ExprKind::Unary(_, base) | ExprKind::Cast(base, _) => {
            expr_names(base, out)
        }
        ExprKind::ArrayRepeat(value, _) => expr_names(value, out),
        ExprKind::Binary(_, a, b) => {
            expr_names(a, out);
            expr_names(b, out);
        }
        ExprKind::Index(a, b, fallback) => {
            expr_names(a, out);
            expr_names(b, out);
            if let Some(fallback) = fallback {
                expr_names(fallback, out);
            }
        }
        ExprKind::Call { callee, args } => {
            out.push(callee.name.clone());
            args.iter().for_each(|a| expr_names(&a.expr, out));
        }
        ExprKind::MethodCall { recv, name, args } => {
            out.push(name.name.clone());
            expr_names(recv, out);
            args.iter().for_each(|a| expr_names(&a.expr, out));
        }
        ExprKind::StructLit { fields, .. } => fields.iter().for_each(|(_, v)| expr_names(v, out)),
        ExprKind::ArrayLit(elems) => elems.iter().for_each(|v| expr_names(v, out)),
        ExprKind::MapLit(entries) => entries.iter().for_each(|(k, v)| {
            expr_names(k, out);
            expr_names(v, out);
        }),
        ExprKind::Closure { body, .. } | ExprKind::Unsafe(body) => block_names(body, out),
        ExprKind::If { cond, then, els } => {
            expr_names(cond, out);
            block_names(then, out);
            block_names(els, out);
        }
        ExprKind::Match {
            scrutinee, arms, ..
        } => {
            expr_names(scrutinee, out);
            for arm in arms {
                block_names(&arm.body, out);
            }
        }
    }
}

// ---- type parameter inference ----

/// The signature type with the known parameters filled in. An unknown
/// parameter stays as it is, or becomes `Ty::Error` when `blank_unknown`.
fn fill(pattern: &Ty, bindings: &[Option<Ty>], blank_unknown: bool) -> Ty {
    let sub = |t: &Ty| fill(t, bindings, blank_unknown);
    match pattern {
        Ty::Param(i, _) => match &bindings[*i] {
            Some(bound) => bound.clone(),
            None if blank_unknown => Ty::Error,
            None => pattern.clone(),
        },
        Ty::Struct(id, args) => Ty::Struct(*id, args.iter().map(sub).collect()),
        Ty::Enum(id, args) => Ty::Enum(*id, args.iter().map(sub).collect()),
        Ty::Array(elem, len) => Ty::Array(Rc::new(sub(elem)), *len),
        Ty::Vec(elem) => Ty::Vec(Rc::new(sub(elem))),
        Ty::Rc(inner) => Ty::Rc(Rc::new(sub(inner))),
        Ty::Shared(inner) => Ty::Shared(Rc::new(sub(inner))),
        Ty::Weak(inner) => Ty::Weak(Rc::new(sub(inner))),
        Ty::Ptr(inner) => Ty::Ptr(Rc::new(sub(inner))),
        Ty::Map(key, value) => Ty::Map(Rc::new(sub(key)), Rc::new(sub(value))),
        Ty::Fn(f) => f.map(sub),
        _ => pattern.clone(),
    }
}

/// The type arguments being worked out for one call, literal or constructor.
struct Infer {
    bindings: Vec<Option<Ty>>,
    /// An error was already reported, so a missing binding needs no second one.
    tainted: bool,
}

impl Infer {
    /// Starts with whatever the required result type (`hint`) determines.
    fn new(type_params: usize, result: &Ty, hint: Option<&Ty>) -> Infer {
        let mut bindings = vec![None; type_params];
        if type_params > 0
            && let Some(hint) = hint
        {
            let mut trial = bindings.clone();
            if bind(result, hint, &mut trial) {
                bindings = trial;
            }
        }
        Infer {
            bindings,
            tainted: false,
        }
    }

    /// The type an argument must have, as far as it is known at this point.
    /// Parts that depend on a still unknown type parameter are `Ty::Error`,
    /// so `Vec<T>` still tells a `[...]` literal to build a `Vec`.
    fn hint(&self, pattern: &Ty) -> Ty {
        fill(pattern, &self.bindings, true)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum VarKind {
    /// Declared with `let`: read-only.
    Let,
    /// Declared with `var`.
    Var,
    Param,
    MutParam,
    MatchBinding,
    LoopVar,
    /// The variable of a `for mut` loop: the element itself, not a copy.
    ForMut,
    /// Bound by a `match mut` pattern: the payload value itself.
    MatchMut,
    /// In a closure that can be stored: its own copy of a variable.
    Captured,
    /// A `const`, which has a value and no place.
    Const,
}

impl VarKind {
    fn writable(self) -> bool {
        matches!(
            self,
            VarKind::Var | VarKind::MutParam | VarKind::ForMut | VarKind::MatchMut
        )
    }

    /// Whether the variable is a pointer to a value that lives elsewhere.
    fn by_ref(self) -> bool {
        matches!(
            self,
            VarKind::MutParam | VarKind::ForMut | VarKind::MatchMut
        )
    }

    fn why_read_only(self, name: &str) -> String {
        match self {
            VarKind::Let => {
                format!("`{name}` is declared with `let`; declare it with `var` to change it")
            }
            VarKind::Param => {
                format!("`{name}` is an immutable parameter; declare it `mut {name}` to change it")
            }
            VarKind::MatchBinding => {
                format!(
                    "`{name}` is a copy bound by a `match` pattern; use `match mut` to change the value itself"
                )
            }
            VarKind::Captured => format!(
                "`{name}` is the closure's own copy, made when the closure was; a change would not reach the variable outside. Keep the value in a `Shared` to change it from both"
            ),
            VarKind::LoopVar => format!("`{name}` is a loop variable"),
            VarKind::Const => format!("`{name}` is a constant"),
            VarKind::Var | VarKind::MutParam | VarKind::ForMut | VarKind::MatchMut => {
                unreachable!()
            }
        }
    }
}

#[derive(Clone, PartialEq)]
enum Step {
    Field(usize),
    /// Any index or key: two elements of one array or `Map` are assumed to overlap.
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
    /// The place is a byte of a `String`, which can be read but not written.
    string_byte: bool,
    /// The place lies in the box of a `Shared`. It is then rooted in a
    /// temporary that holds the handle, and what the static rules say about
    /// a variable is checked when the program runs instead.
    shared: bool,
    /// The place is a field of a `@packed` struct, or inside one, and may
    /// be misaligned. It can be read and assigned, but not borrowed.
    packed: bool,
}

/// The state of a function whose body is set aside while a closure written
/// in it is checked.
struct Enclosing {
    locals: Vec<ir::Local>,
    vars: Vec<Option<VarKind>>,
    scopes: Vec<HashMap<String, LocalId>>,
    frozen: Vec<(Path, &'static str)>,
    locked: Vec<(Path, &'static str)>,
    loop_depth: u32,
    ret: Ty,
    map_keys: Vec<Ty>,
    captures: Vec<(LocalId, LocalId)>,
    infer_ret: bool,
    boxed: bool,
}

struct FnCx<'a> {
    g: &'a Globals<'a>,
    diags: &'a mut Vec<Diag>,
    /// The name of the declared function, which its closures are named after.
    fn_name: &'a str,
    /// The id of the first function in `closures`.
    closure_base: usize,
    /// The function each closure body became, for the whole program.
    closures: &'a mut Vec<ir::Func>,
    /// While a closure body is checked: the functions around it, outermost
    /// first. The fields below then describe the closure.
    enclosing: Vec<Enclosing>,
    /// In a closure: each captured variable, as its local in the function
    /// around the closure and the `by_ref` local that stands for it here.
    captures: Vec<(LocalId, LocalId)>,
    /// In a closure with no stated return type: the first `return` decides it.
    infer_ret: bool,
    /// In a closure that can be stored: it holds copies of its captures.
    boxed: bool,
    type_params: &'a [String],
    /// The traits that bound each type parameter.
    bounds: &'a [Vec<usize>],
    locals: Vec<ir::Local>,
    /// Kind of each local that is a source variable, parallel to `locals`.
    vars: Vec<Option<VarKind>>,
    scopes: Vec<HashMap<String, LocalId>>,
    /// Places borrowed immutably by an enclosing `match` or `for`, with the
    /// keyword to name in a diagnostic. Writes to them are rejected.
    frozen: Vec<(Path, &'static str)>,
    /// Places borrowed mutably by an enclosing `for mut` loop or `match mut`
    /// arm, with what to call it in a diagnostic. Any use is rejected.
    locked: Vec<(Path, &'static str)>,
    loop_depth: u32,
    ret: Ty,
    /// The key type of every `Map` the function looks a key up in.
    map_keys: Vec<Ty>,
    /// Set while the argument of `shared(...)` is checked: a struct literal
    /// or variant there may be of a type with a `drop`.
    into_shared: bool,
    /// How many `unsafe` blocks enclose the code being checked, counting
    /// the body of an `unsafe fn` as one.
    unsafe_depth: u32,
}

/// Steps through the box of a field that its type keeps in one, to the
/// value in the box. The program never sees the box itself.
/// The path stays the same: the box counts as part of the variable.
fn unbox(pi: &mut PlaceInfo) {
    while let Ty::Rc(inner) = &pi.ty {
        let inner = (**inner).clone();
        pi.place.proj.push(Proj::Deref);
        pi.ty = inner;
    }
}

/// The type of a field or payload as the program sees it, and whether the
/// type keeps it in a box, because through it the type reaches itself.
fn boxed_field(ty: &Ty) -> (&Ty, bool) {
    match ty {
        Ty::Rc(inner) => (inner, true),
        _ => (ty, false),
    }
}

/// Where the branches of an `if` or `match` used as a value put it.
struct ValueTarget {
    /// The type the context requires.
    hint: Option<Ty>,
    /// The local that holds the value, and its type, once a branch gave one.
    result: Option<(LocalId, Ty)>,
}

fn bad() -> (Operand, Ty) {
    (Operand::Bool(false), Ty::Error)
}

impl<'a> FnCx<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        g: &'a Globals<'a>,
        diags: &'a mut Vec<Diag>,
        fn_name: &'a str,
        closure_base: usize,
        closures: &'a mut Vec<ir::Func>,
        type_params: &'a [String],
        bounds: &'a [Vec<usize>],
        ret: Ty,
    ) -> FnCx<'a> {
        FnCx {
            g,
            diags,
            fn_name,
            closure_base,
            closures,
            enclosing: Vec::new(),
            captures: Vec::new(),
            infer_ret: false,
            boxed: false,
            type_params,
            bounds,
            locals: Vec::new(),
            vars: Vec::new(),
            scopes: vec![HashMap::new()],
            frozen: Vec::new(),
            locked: Vec::new(),
            loop_depth: 0,
            ret,
            map_keys: Vec::new(),
            into_shared: false,
            unsafe_depth: 0,
        }
    }

    /// The value and type of a constant, used at `span`.
    fn const_operand(&mut self, name: &str, span: Span) -> (Operand, Ty) {
        let id = self
            .g
            .find(&self.g.const_ids, span, name)
            .expect("a constant");
        match const_value(self.g, id, span, self.diags) {
            Some(op) => {
                let ty = operand_type(&op);
                (op, ty)
            }
            None => bad(),
        }
    }

    fn err(&mut self, span: Span, msg: impl Into<String>) {
        self.diags.push(Diag::new(span, msg));
    }

    fn name(&self, ty: &Ty) -> String {
        self.g.tt.name(ty)
    }

    fn push(&self, out: &mut Vec<ir::Stmt>, span: Span, kind: ir::StmtKind) {
        out.push(ir::Stmt {
            kind,
            line: self.g.sm.loc(span.start),
        });
    }

    fn new_local(&mut self, name: Option<&str>, ty: Ty, var: Option<VarKind>) -> LocalId {
        self.locals.push(ir::Local {
            name: name.map(str::to_string),
            ty,
            by_ref: var.is_some_and(VarKind::by_ref),
            guard: false,
        });
        self.vars.push(var);
        self.locals.len() - 1
    }

    fn declare(&mut self, name: &Ident, ty: Ty, kind: VarKind) -> LocalId {
        // `pkg.x` would mean the package's `x`, never this variable's field.
        if self.g.scope(name.span).imports.contains_key(&name.name) {
            self.err(
                name.span,
                format!("`{}` is the name of an imported package", name.name),
            );
        }
        if self.scopes.last().unwrap().contains_key(&name.name) {
            self.err(
                name.span,
                format!("`{}` is already declared in this scope", name.name),
            );
        }
        if matches!(
            kind,
            VarKind::Let | VarKind::Var | VarKind::MatchBinding | VarKind::LoopVar
        ) && let Some(found) = self.g.loose_drop(&ty)
        {
            let msg = self
                .g
                .loose_drop_msg(&format!("`{}` would hold", name.name), &found);
            self.err(name.span, msg);
        }
        let id = self.new_local(Some(&name.name), ty, Some(kind));
        self.scopes
            .last_mut()
            .unwrap()
            .insert(name.name.clone(), id);
        id
    }

    /// Whether the name is a variable here or in a function around a closure.
    fn visible(&self, name: &str) -> bool {
        let has = |scopes: &[HashMap<String, LocalId>]| scopes.iter().any(|s| s.contains_key(name));
        has(&self.scopes) || self.enclosing.iter().any(|f| has(&f.scopes))
    }

    /// The local for a variable name. In a closure, a variable of a function
    /// around it is captured: it gets a local here that points at it.
    fn lookup(&mut self, name: &str) -> Option<LocalId> {
        let find = |scopes: &[HashMap<String, LocalId>]| {
            scopes.iter().rev().find_map(|s| s.get(name).copied())
        };
        if let Some(id) = find(&self.scopes) {
            return Some(id);
        }
        let (owner, mut id) = self
            .enclosing
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, f)| find(&f.scopes).map(|id| (i, id)))?;
        // Each function between the variable's own and this one captures it
        // from the function around it.
        for level in owner + 1..=self.enclosing.len() {
            let current = level == self.enclosing.len();
            if !current {
                self.swap_state(level);
            }
            id = self.capture(level - 1, id, name);
            if !current {
                self.swap_state(level);
            }
        }
        Some(id)
    }

    /// Exchanges the function being checked with one set aside in `enclosing`.
    fn swap_state(&mut self, level: usize) {
        use std::mem::swap;
        let f = &mut self.enclosing[level];
        swap(&mut self.locals, &mut f.locals);
        swap(&mut self.vars, &mut f.vars);
        swap(&mut self.scopes, &mut f.scopes);
        swap(&mut self.frozen, &mut f.frozen);
        swap(&mut self.locked, &mut f.locked);
        swap(&mut self.loop_depth, &mut f.loop_depth);
        swap(&mut self.ret, &mut f.ret);
        swap(&mut self.map_keys, &mut f.map_keys);
        swap(&mut self.captures, &mut f.captures);
        swap(&mut self.infer_ret, &mut f.infer_ret);
        swap(&mut self.boxed, &mut f.boxed);
    }

    /// The local of the current function that stands for local `outer` of the
    /// function at `parent`. In a closure that is lent to a call it points at
    /// the variable: it can be written if the variable can, and the borrows
    /// that `for` and `match` hold on the variable apply to it.
    fn capture(&mut self, parent: usize, outer: LocalId, name: &str) -> LocalId {
        if let Some((_, id)) = self.captures.iter().find(|(o, _)| *o == outer) {
            return *id;
        }
        let p = &self.enclosing[parent];
        let (ty, kind) = (p.locals[outer].ty.clone(), p.vars[outer]);
        let held = |paths: &[(Path, &'static str)]| -> Vec<(Path, &'static str)> {
            paths
                .iter()
                .filter(|(path, _)| path.root == outer)
                .cloned()
                .collect()
        };
        let (mut frozen, mut locked) = (held(&p.frozen), held(&p.locked));
        // A closure that can be stored has a copy, which it cannot change
        // and which no borrow of the variable concerns.
        let kind = if self.boxed {
            kind.map(|_| VarKind::Captured)
        } else {
            kind
        };
        if self.boxed {
            frozen.clear();
            locked.clear();
        }
        let id = self.new_local(Some(name), ty, kind);
        self.locals[id].by_ref = true;
        self.captures.push((outer, id));
        for (path, _) in frozen.iter_mut().chain(&mut locked) {
            path.root = id;
        }
        // At the front, so that the borrows of this function's own loops
        // are still the last ones.
        self.frozen.splice(0..0, frozen);
        self.locked.splice(0..0, locked);
        id
    }

    /// Stores an rvalue in a fresh temporary.
    fn temp(&mut self, out: &mut Vec<ir::Stmt>, ty: Ty, rv: Rvalue, span: Span) -> Operand {
        let id = self.new_local(None, ty, None);
        self.push(out, span, ir::StmtKind::Let(id, rv));
        Operand::Local(id)
    }

    /// Copies a variable operand into a temporary when `needed`, so that code
    /// evaluated later cannot change the value that was read.
    /// The start of a place reached through a pointer: a temporary holding
    /// the pointer, whose `Deref` or `Index` the caller adds. The place can
    /// be written whatever variable the pointer came from, like the value of
    /// a `Shared`, and nothing about it is checked.
    fn through_ptr(
        &mut self,
        pi: PlaceInfo,
        inner: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        self.require_unsafe(span, "going through a pointer");
        if let Ty::Extern(eid) = inner {
            let msg = format!(
                "`{0}` is a C type whose contents Pithy cannot see; only C can go through a `ptr<{0}>`",
                self.g.tt.externs[*eid]
            );
            self.err(span, msg);
            return None;
        }
        if !self.check_unlocked(&pi, span) {
            return None;
        }
        let name = pi
            .var
            .as_ref()
            .map_or("pointer".to_string(), |(_, n)| n.clone());
        let handle = self.new_local(None, pi.ty.clone(), None);
        self.push(out, span, ir::StmtKind::Let(handle, Rvalue::Read(pi.place)));
        Some(PlaceInfo {
            place: Place {
                local: handle,
                proj: Vec::new(),
            },
            ty: pi.ty,
            var: Some((VarKind::Var, name)),
            path: Path {
                root: handle,
                steps: Vec::new(),
            },
            string_byte: false,
            shared: false,
            packed: false,
        })
    }

    /// Reports an error unless the code is inside `unsafe`.
    fn require_unsafe(&mut self, span: Span, what: &str) {
        if self.unsafe_depth == 0 {
            let msg = format!(
                "{what} needs `unsafe`, because the compiler cannot check it; write it inside `unsafe {{ ... }}`"
            );
            self.err(span, msg);
        }
    }

    /// Reports an error unless a value of type `ty` can be lent to an
    /// `extern fn` parameter of type `param`, a `ptr<T>` or a `cstr`.
    fn check_lend(&mut self, ty: &Ty, param: &Ty, is_mut: bool, span: Span) {
        if *ty == Ty::Error {
            return;
        }
        let tt = &self.g.tt;
        let msg = match param {
            // A pointer is passed as it is.
            Ty::Ptr(_) if ty == param => return,
            Ty::CStr if *ty == Ty::Str => return,
            Ty::CStr => format!("a `cstr` parameter takes a `String`, not a `{}`", self.name(ty)),
            Ty::Ptr(_) if *ty == Ty::Str && is_mut => {
                "a `String` cannot be lent with `mut`, because C could write bytes that are not UTF-8"
                    .to_string()
            }
            Ty::Ptr(elem) => {
                let fits = match ty {
                    Ty::Vec(e) | Ty::Array(e, _) => e == elem,
                    Ty::Str => **elem == Ty::Int(IntTy::U8),
                    _ => ty == &**elem,
                };
                // `ptr<u8>` is also C's `void *`, which points at any data.
                let bytes = **elem == Ty::Int(IntTy::U8)
                    && match ty {
                        Ty::Vec(e) => is_plain(tt, e),
                        _ => is_plain(tt, ty),
                    };
                if fits || bytes {
                    return;
                }
                let elem = self.name(elem);
                let also = if elem == "u8" {
                    " or any other plain data"
                } else {
                    ""
                };
                format!(
                    "a `ptr<{elem}>` parameter takes a `{elem}`, a `Vec<{elem}>` or a `[{elem}; n]`{also}, not a `{}`",
                    self.name(ty)
                )
            }
            _ => unreachable!("only a `ptr` or a `cstr` is lent"),
        };
        self.err(span, msg);
    }

    /// The local an immutable lend points at: a `String` with a zero byte
    /// after its text for a `cstr`, and otherwise the value itself, which
    /// must be in a local to have an address.
    fn lend_operand(
        &mut self,
        op: Operand,
        ty: &Ty,
        param: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Operand {
        match (param, op) {
            (Ty::CStr, op) => self.temp(out, Ty::Str, Rvalue::ToCStr(op), span),
            (_, Operand::Local(id)) => Operand::Local(id),
            (_, op) => self.temp(out, ty.clone(), Rvalue::Use(op), span),
        }
    }

    fn pin(
        &mut self,
        op: Operand,
        ty: &Ty,
        needed: bool,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Operand {
        match op {
            Operand::Local(id) if needed && self.vars[id].is_some_and(VarKind::writable) => {
                self.temp(out, ty.clone(), Rvalue::Use(op), span)
            }
            _ => op,
        }
    }

    /// A temporary that points at a place, so that the place is found once
    /// and then both read and written.
    fn borrow(&mut self, place: Place, ty: Ty, span: Span, out: &mut Vec<ir::Stmt>) -> Place {
        let local = self.new_local(None, ty, None);
        self.locals[local].by_ref = true;
        self.push(out, span, ir::StmtKind::Borrow(local, place));
        Place {
            local,
            proj: Vec::new(),
        }
    }

    /// Locks the box that a place lies in, if it lies in one, from here until
    /// the last use of the place: no other handle can read or change the
    /// value meanwhile. Needed wherever a pointer into the box is kept while
    /// other code runs.
    fn lock(&mut self, pi: &PlaceInfo, span: Span, out: &mut Vec<ir::Stmt>) {
        if pi.shared {
            self.locals[pi.place.local].guard = true;
            self.push(out, span, ir::StmtKind::Lock(pi.place.local));
        }
    }

    /// The place to use for the length of a loop or a `match`. A place reached
    /// through a `Map` key would look the key up at every use, so it is found
    /// once: borrowed if the loop changes it, and copied otherwise, which is
    /// the same value because nothing can change the place meanwhile.
    fn steady(
        &mut self,
        pi: &PlaceInfo,
        is_mut: bool,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Place {
        if is_mut {
            self.lock(pi, span, out);
        }
        let keyed = pi
            .place
            .proj
            .iter()
            .any(|p| matches!(p, Proj::Key(_) | Proj::KeyOr(..)));
        // In a `Shared`, the body can change the place through another
        // handle, so it too works on a copy unless the box is locked.
        if !keyed && (is_mut || !pi.shared) {
            return pi.place.clone();
        }
        if is_mut {
            return self.borrow(pi.place.clone(), pi.ty.clone(), span, out);
        }
        let Operand::Local(local) =
            self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place.clone()), span)
        else {
            unreachable!()
        };
        Place {
            local,
            proj: Vec::new(),
        }
    }

    /// Checks that a type can be the key of a `Map` that is searched: it
    /// needs `eq` and `hash`. Notes the type, so that both get compiled.
    fn map_key(&mut self, key: &Ty, span: Span) -> bool {
        let g = self.g;
        for trait_id in [g.eq_trait, g.hash_trait] {
            if let Err(why) = satisfies(g, self.bounds, key, trait_id, &mut Vec::new()) {
                self.err(
                    span,
                    format!("a `Map` key needs `eq` and `hash`, but {why}"),
                );
                return false;
            }
        }
        if !self.map_keys.contains(key) {
            self.map_keys.push(key.clone());
        }
        true
    }

    fn mismatch(&mut self, want: &Ty, got: &Ty, span: Span) {
        let msg = if *got == Ty::Unit {
            format!(
                "expected `{}`, but this call returns no value",
                self.name(want)
            )
        } else {
            format!("expected `{}`, found `{}`", self.name(want), self.name(got))
        };
        self.err(span, msg);
    }

    fn expect(&mut self, got: &Ty, want: &Ty, span: Span) {
        if got != want && *got != Ty::Error && *want != Ty::Error {
            self.mismatch(want, got, span);
        }
    }

    /// Checks an argument type against a signature type, binding any type
    /// parameters the signature mentions.
    fn unify(&mut self, inf: &mut Infer, pattern: &Ty, got: &Ty, span: Span) {
        if *got == Ty::Error || *pattern == Ty::Error {
            inf.tainted = true;
            return;
        }
        let mut trial = inf.bindings.clone();
        if *got != Ty::Unit && bind(pattern, got, &mut trial) {
            inf.bindings = trial;
        } else {
            inf.tainted = true;
            let want = fill(pattern, &inf.bindings, false);
            self.mismatch(&want, got, span);
        }
    }

    /// The inferred type arguments, or an error naming the first unknown one.
    fn type_args(
        &mut self,
        inf: Infer,
        params: &[String],
        what: &str,
        span: Span,
    ) -> Option<Vec<Ty>> {
        if let Some(i) = inf.bindings.iter().position(Option::is_none) {
            if !inf.tainted {
                let msg = format!(
                    "cannot infer the type parameter `{}` of `{what}`; nothing here says what it is, so give the result a type, for example with `let x: ... =`",
                    params[i]
                );
                self.err(span, msg);
            }
            return None;
        }
        Some(inf.bindings.into_iter().flatten().collect())
    }

    fn resolve(&mut self, t: &TypeExpr) -> Ty {
        resolve_type(self.g, self.type_params, t, self.diags)
    }

    /// An enum named by a bare identifier that no variable shadows.
    fn enum_named(&self, e: &Expr) -> Option<usize> {
        let ExprKind::Name(n) = &e.kind else {
            return None;
        };
        if self.visible(n) {
            return None;
        }
        match self.g.find(&self.g.types, e.span, n) {
            Some(TypeDef::Enum(id)) => Some(id),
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
            StmtKind::Unsafe(b) => {
                self.unsafe_depth += 1;
                let mut body = Vec::new();
                self.block(b, &mut body);
                self.unsafe_depth -= 1;
                self.push(out, s.span, ir::StmtKind::Block(body));
            }
            StmtKind::Let {
                name,
                mutable,
                ty,
                init,
            } => {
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
                let kind = if *mutable { VarKind::Var } else { VarKind::Let };
                let id = self.declare(name, ty, kind);
                self.push(out, s.span, ir::StmtKind::Let(id, Rvalue::Use(op)));
            }
            StmtKind::LetElse {
                pat,
                mutable,
                init,
                else_block,
            } => self.let_else(pat, *mutable, init, else_block, s.span, out),
            StmtKind::Assign { target, op, value } => self.assign(target, *op, value, s.span, out),
            StmtKind::Expr(e) => {
                if !matches!(e.kind, ExprKind::Call { .. } | ExprKind::MethodCall { .. }) {
                    self.err(
                        e.span,
                        "this expression is not used; only calls can be statements",
                    );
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
                let stop = vec![ir::Stmt {
                    kind: ir::StmtKind::Break,
                    line: self.g.sm.loc(cond.span.start),
                }];
                self.push(
                    &mut body_ir,
                    cond.span,
                    ir::StmtKind::If(c, Vec::new(), stop),
                );
                self.loop_depth += 1;
                self.block(body, &mut body_ir);
                self.loop_depth -= 1;
                self.push(out, s.span, ir::StmtKind::Loop(body_ir));
            }
            StmtKind::For {
                var,
                start,
                end,
                body,
            } => {
                let ((lo, lo_ty), (hi, hi_ty)) = self.pair(start, end, None, out);
                let ty = if !matches!(lo_ty, Ty::Int(_) | Ty::Error) {
                    let msg = format!(
                        "range bounds must be integers, found `{}`",
                        self.name(&lo_ty)
                    );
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
                let kind = ir::StmtKind::ForRange {
                    var: id,
                    start: lo,
                    end: hi,
                    body: body_ir,
                };
                self.push(out, s.span, kind);
            }
            StmtKind::ForEach {
                var,
                is_mut,
                iter,
                body,
            } => self.for_each(var, *is_mut, iter, body, s.span, out),
            StmtKind::ForMap {
                key,
                value,
                is_mut,
                iter,
                body,
            } => self.for_map(key, value, *is_mut, iter, body, s.span, out),
            StmtKind::Match {
                scrutinee,
                is_mut,
                arms,
            } => self.match_stmt(scrutinee, *is_mut, arms, None, s.span, out),
            StmtKind::Return(value) => {
                let ret = self.ret.clone();
                let op = match value {
                    // The first `return` of a closure with no stated return
                    // type decides it. `ret` holds what is known of it.
                    Some(e) if self.infer_ret => {
                        let (op, ty) =
                            self.expr(e, if ret == Ty::Error { None } else { Some(&ret) }, out);
                        self.infer_ret = false;
                        if ty == Ty::Unit {
                            self.err(e.span, "this call returns no value");
                            self.ret = Ty::Error;
                            None
                        } else {
                            self.ret = ty;
                            Some(op)
                        }
                    }
                    None if self.infer_ret => {
                        self.infer_ret = false;
                        self.ret = Ty::Unit;
                        None
                    }
                    Some(e) if ret == Ty::Unit => {
                        self.err(
                            e.span,
                            "this function has no return type, so it cannot return a value",
                        );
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
                            let msg =
                                format!("`return` needs a value of type `{}`", self.name(&ret));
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
                let kind = if is_break {
                    ir::StmtKind::Break
                } else {
                    ir::StmtKind::Continue
                };
                self.push(out, s.span, kind);
            }
        }
    }

    /// `for x of c` copies each element into `x` and borrows `c` for the body,
    /// so the body cannot change it. `for mut x of c` makes `x` the element
    /// itself and borrows `c` mutably, so the body cannot use `c` at all.
    fn for_each(
        &mut self,
        var: &Ident,
        is_mut: bool,
        iter: &Expr,
        body: &Block,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(iter, false, out) else {
            return;
        };
        unbox(&mut pi);
        let place = self.steady(&pi, is_mut, iter.span, out);
        let usize_ty = Ty::Int(IntTy::Usize);
        let (elem, len) = match &pi.ty {
            Ty::Array(elem, len) => ((**elem).clone(), Operand::Int(*len as i128, IntTy::Usize)),
            Ty::Vec(_) | Ty::Str => {
                let elem = match &pi.ty {
                    Ty::Vec(elem) => (**elem).clone(),
                    _ => Ty::Int(IntTy::U8),
                };
                let len = self.temp(out, usize_ty.clone(), Rvalue::Len(place.clone()), iter.span);
                (elem, len)
            }
            Ty::Map(..) => {
                self.err(
                    var.span,
                    "a loop over a `Map` needs two variables: `for key, value of map`",
                );
                return;
            }
            other => {
                let msg = format!(
                    "`for` needs a `Vec`, a `String`, an array or a range, found `{}`",
                    self.name(other)
                );
                self.err(iter.span, msg);
                return;
            }
        };
        if is_mut && pi.ty == Ty::Str {
            self.err(
                iter.span,
                "cannot change the bytes of a `String` in place; convert it with `as Vec<u8>`, change that, and convert back",
            );
        } else if is_mut {
            self.check_writable(&pi, iter.span, "mutably borrow");
        }
        let borrowed = pi.var.is_some();
        if borrowed && is_mut {
            self.locked.push((pi.path.clone(), "`for mut` loop"));
        } else if borrowed {
            self.frozen.push((pi.path.clone(), "for"));
        }

        let index = self.new_local(None, usize_ty, None);
        let mut elem_place = place;
        elem_place.proj.push(Proj::Index(Operand::Local(index)));
        let mut body_ir = Vec::new();
        self.scopes.push(HashMap::new());
        if is_mut {
            let id = self.declare(var, elem, VarKind::ForMut);
            self.push(&mut body_ir, var.span, ir::StmtKind::Borrow(id, elem_place));
        } else {
            let id = self.declare(var, elem, VarKind::LoopVar);
            self.push(
                &mut body_ir,
                var.span,
                ir::StmtKind::Let(id, Rvalue::Read(elem_place)),
            );
        }
        self.loop_depth += 1;
        self.block(body, &mut body_ir);
        self.loop_depth -= 1;
        self.scopes.pop();

        if borrowed && is_mut {
            self.locked.pop();
        } else if borrowed {
            self.frozen.pop();
        }
        let start = Operand::Int(0, IntTy::Usize);
        self.push(
            out,
            span,
            ir::StmtKind::ForRange {
                var: index,
                start,
                end: len,
                body: body_ir,
            },
        );
    }

    /// `for k, v of m` visits the entries of a `Map` in no particular order,
    /// with `k` and `v` read-only copies. `for k, mut v of m` makes `v` the
    /// value in the map. The map is borrowed as in `for_each`.
    #[allow(clippy::too_many_arguments)]
    fn for_map(
        &mut self,
        key: &Ident,
        value: &Ident,
        is_mut: bool,
        iter: &Expr,
        body: &Block,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(iter, false, out) else {
            return;
        };
        unbox(&mut pi);
        let Ty::Map(key_ty, value_ty) = &pi.ty else {
            let msg = format!(
                "a loop with two variables needs a `Map`, found `{}`",
                self.name(&pi.ty)
            );
            self.err(iter.span, msg);
            return;
        };
        let (key_ty, value_ty) = ((**key_ty).clone(), (**value_ty).clone());
        if is_mut {
            self.check_writable(&pi, iter.span, "mutably borrow");
        }
        let borrowed = pi.var.is_some();
        if borrowed && is_mut {
            self.locked.push((pi.path.clone(), "`for mut` loop"));
        } else if borrowed {
            self.frozen.push((pi.path.clone(), "for"));
        }

        // The loop goes through the slots of the table and skips the empty ones.
        let map = self.steady(&pi, is_mut, iter.span, out);
        let usize_ty = Ty::Int(IntTy::Usize);
        let slots = self.temp(
            out,
            usize_ty.clone(),
            Rvalue::MapSlots(map.clone()),
            iter.span,
        );
        let index = self.new_local(None, usize_ty, None);
        let slot = |proj: Proj| {
            let mut place = map.clone();
            place.proj.push(proj);
            place
        };
        let mut body_ir = Vec::new();
        let live = Rvalue::MapLive(map.clone(), Operand::Local(index));
        let live = self.temp(&mut body_ir, Ty::Bool, live, span);
        let skip = vec![ir::Stmt {
            kind: ir::StmtKind::Continue,
            line: self.g.sm.loc(span.start),
        }];
        self.push(&mut body_ir, span, ir::StmtKind::If(live, Vec::new(), skip));
        self.scopes.push(HashMap::new());
        if key.name != "_" {
            let id = self.declare(key, key_ty, VarKind::LoopVar);
            let read = Rvalue::Read(slot(Proj::SlotKey(Operand::Local(index))));
            self.push(&mut body_ir, key.span, ir::StmtKind::Let(id, read));
        }
        let value_place = slot(Proj::SlotValue(Operand::Local(index)));
        if value.name != "_" && is_mut {
            let id = self.declare(value, value_ty, VarKind::ForMut);
            self.push(
                &mut body_ir,
                value.span,
                ir::StmtKind::Borrow(id, value_place),
            );
        } else if value.name != "_" {
            let id = self.declare(value, value_ty, VarKind::LoopVar);
            self.push(
                &mut body_ir,
                value.span,
                ir::StmtKind::Let(id, Rvalue::Read(value_place)),
            );
        }
        self.loop_depth += 1;
        self.block(body, &mut body_ir);
        self.loop_depth -= 1;
        self.scopes.pop();

        if borrowed && is_mut {
            self.locked.pop();
        } else if borrowed {
            self.frozen.pop();
        }
        let start = Operand::Int(0, IntTy::Usize);
        self.push(
            out,
            span,
            ir::StmtKind::ForRange {
                var: index,
                start,
                end: slots,
                body: body_ir,
            },
        );
    }

    fn assign(
        &mut self,
        target: &Expr,
        op: Option<BinOp>,
        value: &Expr,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(target, has_call(value), out) else {
            self.expr(value, None, out);
            return;
        };
        self.check_writable(&pi, target.span, "assign to");
        match op {
            None => {
                if let Some(found) = self.g.loose_drop(&pi.ty) {
                    let name = self.name(&found);
                    let msg = format!(
                        "this would replace a `{name}` without running its `drop`; change its fields, or put a new `Shared` where the handle is"
                    );
                    self.err(target.span, msg);
                    // That covers a new value on the right as well.
                    self.into_shared = true;
                }
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                self.into_shared = false;
                self.expect(&vty, &pi.ty, value.span);
                // `t.kids[0] = t` stores the value `t` had before the write began.
                let same_root = matches!(v, Operand::Local(id) if id == pi.path.root);
                let v = self.pin(v, &vty, same_root, value.span, out);
                match pi.place.proj.pop() {
                    // `m[k] = v` adds the key if the map does not have it.
                    // Storing runs the key's `hash` and `eq`, which must
                    // not reach the map through another handle.
                    Some(Proj::Key(key)) => {
                        self.lock(&pi, span, out);
                        self.push(out, span, ir::StmtKind::MapSet(pi.place, key, v))
                    }
                    Some(Proj::KeyOr(..)) => self.err(
                        target.span,
                        "the value after `else` is never used, because the assignment replaces it; remove it",
                    ),
                    last => {
                        pi.place.proj.extend(last);
                        self.push(out, span, ir::StmtKind::Assign(pi.place, v));
                    }
                }
            }
            // `s += t` on a `String` grows the buffer in place when `s` is its
            // only owner. If `t` calls a function, the general form below is
            // used, which reads `s` before the call as the order requires.
            Some(BinOp::Add) if pi.ty == Ty::Str && !has_call(value) => {
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                self.expect(&vty, &pi.ty, value.span);
                if vty == Ty::Str {
                    self.push(out, span, ir::StmtKind::Append(pi.place, v));
                }
            }
            Some(op) => {
                // A key is looked up once for both the read and the write.
                // If the value calls a function, the map may change before
                // the write, so the key is looked up again then.
                let keyed = pi
                    .place
                    .proj
                    .iter()
                    .any(|p| matches!(p, Proj::Key(_) | Proj::KeyOr(..)));
                // In a `Shared`, an `==` or a key in the value can run code
                // that changes the map, so there too it is looked up again.
                let place = if keyed && !has_call(value) && !pi.shared {
                    self.borrow(pi.place, pi.ty.clone(), span, out)
                } else {
                    pi.place
                };
                let current = self.temp(out, pi.ty.clone(), Rvalue::Read(place.clone()), span);
                let (v, vty) = self.expr(value, Some(&pi.ty), out);
                let (result, _) = self.bin_result(op, current, &pi.ty, v, &vty, span, out);
                self.push(out, span, ir::StmtKind::Assign(place, result));
            }
        }
    }

    /// Reports an error unless the place may be written: it must be rooted in
    /// a `var` variable or a `mut` borrow, and not borrowed by a `match` or `for`.
    fn check_writable(&mut self, pi: &PlaceInfo, span: Span, action: &str) {
        if pi.string_byte {
            let msg = format!(
                "cannot {action} a byte of a `String`; convert it with `as Vec<u8>`, change that, and convert back"
            );
            self.err(span, msg);
            return;
        }
        let Some((kind, name)) = &pi.var else {
            self.err(
                span,
                format!(
                    "cannot {action} a temporary value; a variable, field or element is needed"
                ),
            );
            return;
        };
        if !kind.writable() {
            let why = kind.why_read_only(name);
            self.err(span, format!("cannot {action} this place: {why}"));
        } else if let Some((_, by)) = self.frozen.iter().find(|(f, _)| overlaps(f, &pi.path)) {
            self.err(
                span,
                format!("cannot {action} this place: `{name}` is borrowed by the enclosing `{by}`"),
            );
        }
    }

    /// Checks a variant pattern against an enum and returns the variant index
    /// and its bindings.
    fn variant_pattern<'p>(
        &mut self,
        pat: &'p Pattern,
        eid: usize,
    ) -> Option<(usize, &'p [Option<Ident>])> {
        let PatKind::Variant {
            enum_name,
            variant,
            bindings,
        } = &pat.kind
        else {
            return None;
        };
        let def = &self.g.tt.enums[eid];
        let named = self.g.find(&self.g.types, enum_name.span, &enum_name.name);
        if !matches!(named, Some(TypeDef::Enum(id)) if id == eid) {
            let msg = format!(
                "this pattern is for `{}`, but the value is a `{}`",
                enum_name.name, def.name
            );
            self.err(enum_name.span, msg);
            return None;
        }
        let Some(idx) = def.variants.iter().position(|v| v.name == variant.name) else {
            self.err(
                variant.span,
                format!("enum `{}` has no variant `{}`", def.name, variant.name),
            );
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

    /// Copies the payload fields of `place` into new variables in the current
    /// scope, or makes the variables the fields themselves if `kind` is
    /// `MatchMut`. `enum_ty` is the type of the place.
    fn bind_payload(
        &mut self,
        place: &Place,
        enum_ty: &Ty,
        variant: usize,
        bindings: &[Option<Ident>],
        kind: VarKind,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Ty::Enum(eid, args) = enum_ty else { return };
        let g = self.g;
        for (field, binding) in bindings.iter().enumerate() {
            let Some(binding) = binding else { continue };
            let ty = g.tt.enums[*eid].variants[variant].payload[field].subst(args);
            let mut src = place.clone();
            src.proj.push(Proj::Payload { variant, field });
            let ty = match ty {
                Ty::Rc(inner) => {
                    src.proj.push(Proj::Deref);
                    (*inner).clone()
                }
                ty => ty,
            };
            let id = self.declare(binding, ty, kind);
            let stmt = if kind.by_ref() {
                ir::StmtKind::Borrow(id, src)
            } else {
                ir::StmtKind::Let(id, Rvalue::Read(src))
            };
            self.push(out, binding.span, stmt);
        }
    }

    fn let_else(
        &mut self,
        pat: &Pattern,
        mutable: bool,
        init: &Expr,
        else_block: &Block,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let (op, ty) = self.expr(init, None, out);
        let mut else_ir = Vec::new();
        self.block(else_block, &mut else_ir);
        if !exits(else_block, true) {
            self.err(
                else_block.span,
                "the `else` block of a pattern binding must end with `return`, `break` or `continue`",
            );
        }
        let Some(mut pi) = self.temp_place(op, ty, init.span, out) else {
            return;
        };
        unbox(&mut pi);
        let (place, ty) = (pi.place, pi.ty);
        let Ty::Enum(eid, _) = &ty else {
            let msg = format!(
                "a pattern binding needs an enum value, found `{}`",
                self.name(&ty)
            );
            self.err(init.span, msg);
            return;
        };
        let Some((variant, bindings)) = self.variant_pattern(pat, *eid) else {
            return;
        };
        let tag_ty = Ty::Int(IntTy::U32);
        let tag = self.temp(out, tag_ty.clone(), Rvalue::Tag(place.clone()), span);
        let wanted = Operand::Int(variant as i128, IntTy::U32);
        let differs = self.temp(
            out,
            Ty::Bool,
            Rvalue::Bin(BinOp::Ne, tag, wanted, tag_ty),
            span,
        );
        self.push(out, span, ir::StmtKind::If(differs, else_ir, Vec::new()));
        // The bindings are copies, so they stay valid if `init` is changed later.
        let kind = if mutable { VarKind::Var } else { VarKind::Let };
        self.bind_payload(&place, &ty, variant, bindings, kind, out);
    }

    /// `if c { a } else { b }` used as a value.
    fn if_value(
        &mut self,
        cond: &Expr,
        then: &Block,
        els: &Block,
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let (c, ty) = self.expr(cond, Some(&Ty::Bool), out);
        self.expect(&ty, &Ty::Bool, cond.span);
        let mut target = ValueTarget {
            hint: hint.cloned(),
            result: None,
        };
        let mut then_ir = Vec::new();
        self.value_block(then, &mut target, &mut then_ir);
        let mut else_ir = Vec::new();
        self.value_block(els, &mut target, &mut else_ir);
        let line = self.g.sm.loc(span.start);
        let stmt = ir::Stmt {
            kind: ir::StmtKind::If(c, then_ir, else_ir),
            line,
        };
        self.finish_value(target, stmt, span, out)
    }

    /// Declares the result of an `if` or `match` used as a value, then adds
    /// the statement that gives it one.
    fn finish_value(
        &mut self,
        target: ValueTarget,
        stmt: ir::Stmt,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let Some((id, ty)) = target.result else {
            // Every branch leaves, or had an error.
            out.push(stmt);
            if !self.diags.is_empty() {
                return bad();
            }
            self.err(span, "every branch of this leaves, so it gives no value");
            return bad();
        };
        self.push(out, span, ir::StmtKind::Declare(id));
        out.push(stmt);
        (Operand::Local(id), ty)
    }

    /// A branch of an `if` or `match` used as a value. Its last line is the
    /// value, unless it leaves with `return`, `break` or `continue`.
    fn value_block(&mut self, b: &Block, target: &mut ValueTarget, out: &mut Vec<ir::Stmt>) {
        self.scopes.push(HashMap::new());
        let Some((last, rest)) = b.stmts.split_last() else {
            self.err(
                b.span,
                "this branch is empty; its last line must be the value it gives",
            );
            self.scopes.pop();
            return;
        };
        for s in rest {
            self.stmt(s, out);
        }
        let hint = target
            .result
            .as_ref()
            .map(|(_, ty)| ty.clone())
            .or_else(|| target.hint.clone());
        let given = match &last.kind {
            StmtKind::Expr(e) => Some(self.expr(e, hint.as_ref(), out)),
            StmtKind::If {
                cond,
                then,
                els: Some(els),
            } => Some(self.if_value(cond, then, els, hint.as_ref(), last.span, out)),
            StmtKind::Match {
                scrutinee,
                is_mut,
                arms,
            } => {
                let mut inner = ValueTarget { hint, result: None };
                let before = out.len();
                self.match_stmt(scrutinee, *is_mut, arms, Some(&mut inner), last.span, out);
                if out.len() == before {
                    None
                } else {
                    let switch = out.pop().unwrap();
                    Some(self.finish_value(inner, switch, last.span, out))
                }
            }
            StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue => {
                self.stmt(last, out);
                None
            }
            _ => {
                self.stmt(last, out);
                self.err(
                    last.span,
                    "the last line of a branch that gives a value must be the value, or leave with `return`, `break` or `continue`",
                );
                None
            }
        };
        if let Some((op, ty)) = given {
            self.give(target, op, ty, last.span, out);
        }
        self.scopes.pop();
    }

    /// Stores the value of one branch in the result.
    fn give(
        &mut self,
        target: &mut ValueTarget,
        op: Operand,
        ty: Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        match (&target.result, &ty) {
            (_, Ty::Error) => {}
            (_, Ty::Unit) => self.err(span, "this call returns no value"),
            (None, _) => {
                let id = self.new_local(None, ty.clone(), None);
                target.result = Some((id, ty));
                self.push(out, span, ir::StmtKind::Init(id, op));
            }
            (Some((id, want)), _) => {
                let (id, want) = (*id, want.clone());
                self.expect(&ty, &want, span);
                if ty == want {
                    self.push(out, span, ir::StmtKind::Init(id, op));
                }
            }
        }
    }

    /// `match` copies each payload value into its binding and borrows the
    /// scrutinee for the arms, so they cannot change it. `match mut` makes
    /// each binding the payload value itself. An arm that binds one borrows
    /// the scrutinee mutably and cannot use it in any other way; an arm that
    /// binds nothing can, for example to assign another variant.
    fn match_stmt(
        &mut self,
        scrutinee: &Expr,
        is_mut: bool,
        arms: &[Arm],
        mut value: Option<&mut ValueTarget>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) {
        let Some(mut pi) = self.lower_place(scrutinee, false, out) else {
            return;
        };
        unbox(&mut pi);
        let eid = match &pi.ty {
            Ty::Enum(eid, _) => *eid,
            other => {
                let msg = format!("`match` needs an enum value, found `{}`", self.name(other));
                self.err(scrutinee.span, msg);
                return;
            }
        };
        // Arm bindings borrow the scrutinee, so it may not change inside the arms.
        if is_mut {
            self.check_writable(&pi, scrutinee.span, "mutably borrow");
        }
        let freezes = pi.var.is_some() && !is_mut;
        if freezes {
            self.frozen.push((pi.path.clone(), "match"));
        }
        let place = self.steady(&pi, is_mut, scrutinee.span, out);
        let binding_kind = if is_mut {
            VarKind::MatchMut
        } else {
            VarKind::MatchBinding
        };
        let tag = self.temp(out, Ty::Int(IntTy::U32), Rvalue::Tag(place.clone()), span);
        let g = self.g;
        let def = &g.tt.enums[eid];
        let mut seen = vec![false; def.variants.len()];
        let mut arms_ir = Vec::new();
        let mut default = None;
        for arm in arms {
            if default.is_some() {
                self.err(
                    arm.pat.span,
                    "this arm is unreachable: it follows a `_` arm",
                );
            }
            let mut body = Vec::new();
            self.scopes.push(HashMap::new());
            let mut variant = None;
            let mut locks = false;
            if let PatKind::Variant { .. } = arm.pat.kind
                && let Some((idx, bindings)) = self.variant_pattern(&arm.pat, eid)
            {
                if seen[idx] {
                    self.err(
                        arm.pat.span,
                        "this arm is unreachable: the variant is already matched",
                    );
                }
                seen[idx] = true;
                self.bind_payload(&place, &pi.ty, idx, bindings, binding_kind, &mut body);
                variant = Some(idx);
                locks = is_mut && pi.var.is_some() && bindings.iter().any(Option::is_some);
            }
            if locks {
                self.locked.push((pi.path.clone(), "`match mut` arm"));
            }
            match value.as_deref_mut() {
                Some(target) => self.value_block(&arm.body, target, &mut body),
                None => self.block(&arm.body, &mut body),
            }
            if locks {
                self.locked.pop();
            }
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
            self.err(
                span,
                format!("`match` does not cover {}", missing.join(", ")),
            );
        }
        self.push(
            out,
            span,
            ir::StmtKind::Switch {
                tag,
                arms: arms_ir,
                default,
            },
        );
    }

    // ---- expressions ----

    /// Lowers an expression to a value. `hint` is the type the context requires.
    fn expr(&mut self, e: &Expr, hint: Option<&Ty>, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        let (op, ty) = self.expr_inner(e, hint, out);
        // A function lent for a call points at variables of the function
        // that made it, so it must not outlive the call.
        if let Ty::Fn(f) = &ty
            && !f.escaping
        {
            self.err(
                e.span,
                "this function is lent for the call and can only be called or passed on; declare the parameter `escaping fn(...)` to store or return it",
            );
            return bad();
        }
        (op, ty)
    }

    fn expr_inner(
        &mut self,
        e: &Expr,
        hint: Option<&Ty>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        match &e.kind {
            // A closure written anywhere but as an argument is one that can be stored.
            ExprKind::Closure { params, ret, body } => {
                let want = match hint {
                    Some(Ty::Fn(f)) => Some(f.clone()),
                    _ => None,
                };
                self.closure(
                    e,
                    params,
                    ret.as_ref(),
                    body,
                    want.as_deref(),
                    true,
                    &mut Vec::new(),
                    out,
                )
            }
            ExprKind::Int(v) => self.int_literal(*v as i128, hint, e.span),
            ExprKind::Float(v) => {
                let ft = match hint {
                    Some(Ty::Float(ft)) => *ft,
                    _ => FloatTy::F64,
                };
                (Operand::Float(*v, ft), Ty::Float(ft))
            }
            ExprKind::Bool(b) => (Operand::Bool(*b), Ty::Bool),
            ExprKind::Str(text) => (
                self.temp(out, Ty::Str, Rvalue::Str(text.clone()), e.span),
                Ty::Str,
            ),
            ExprKind::Field(base, variant) if self.enum_named(base).is_some() => {
                let eid = self.enum_named(base).unwrap();
                self.variant(eid, variant, &[], hint, e.span, out)
            }
            ExprKind::Name(n)
                if !self.visible(n) && self.g.find(&self.g.const_ids, e.span, n).is_some() =>
            {
                self.const_operand(n, e.span)
            }
            ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Index(..) => {
                let Some(pi) = self.lower_place(e, false, out) else {
                    return bad();
                };
                self.read(pi, e.span, out)
            }
            ExprKind::MapLit(entries) => self.map_literal(entries, hint, e.span, out),
            ExprKind::Unary(UnOp::Neg, inner) => {
                if let ExprKind::Int(v) = inner.kind {
                    return self.int_literal(-(v as i128), hint, e.span);
                }
                let (op, ty) = self.expr(inner, hint, out);
                match ty {
                    Ty::Int(t) if t.signed() => (
                        self.temp(out, ty.clone(), Rvalue::Neg(op, ty.clone()), e.span),
                        ty,
                    ),
                    Ty::Float(_) => (
                        self.temp(out, ty.clone(), Rvalue::Neg(op, ty.clone()), e.span),
                        ty,
                    ),
                    Ty::Error => bad(),
                    _ => {
                        let msg = format!("cannot negate a value of type `{}`", self.name(&ty));
                        self.err(e.span, msg);
                        bad()
                    }
                }
            }
            // `!` negates a `bool`, or flips the bits of an integer.
            ExprKind::Unary(UnOp::Not, inner) => {
                let hint = match hint {
                    Some(t @ Ty::Int(_)) => t,
                    _ => &Ty::Bool,
                };
                let (op, ty) = self.expr(inner, Some(hint), out);
                match ty {
                    Ty::Bool | Ty::Int(_) => {
                        (self.temp(out, ty.clone(), Rvalue::Not(op), e.span), ty)
                    }
                    Ty::Error => bad(),
                    _ => {
                        let msg = format!(
                            "`!` needs a `bool` or an integer, found `{}`",
                            self.name(&ty)
                        );
                        self.err(inner.span, msg);
                        bad()
                    }
                }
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
                let place = Place {
                    local: result,
                    proj: Vec::new(),
                };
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
                let hint = if op.is_arithmetic() || op.is_bitwise() {
                    hint
                } else {
                    None
                };
                let ((l, lty), (r, rty)) = self.pair(lhs, rhs, hint, out);
                self.bin_result(*op, l, &lty, r, &rty, e.span, out)
            }
            ExprKind::Cast(inner, ty) => {
                let to = self.resolve(ty);
                // Only bytes convert to a `String`, so a `[...]` literal is taken as bytes.
                let bytes = Ty::bytes();
                let usize_ty = Ty::Int(IntTy::Usize);
                let hint = match &to {
                    Ty::Str => Some(&bytes),
                    // An address is a `usize`.
                    Ty::Ptr(_) => Some(&usize_ty),
                    _ => None,
                };
                let (op, from) = self.expr(inner, hint, out);
                if from == Ty::Error || to == Ty::Error {
                    bad()
                } else if (from == Ty::Str && to == bytes) || (from == bytes && to == Ty::Str) {
                    // Both share one representation, so the buffer is handed
                    // over or shared, never copied.
                    if to == Ty::Str {
                        self.push(out, e.span, ir::StmtKind::CheckUtf8(op.clone()));
                    }
                    (self.temp(out, to.clone(), Rvalue::Use(op), e.span), to)
                } else if matches!(from, Ty::Ptr(_)) || matches!(to, Ty::Ptr(_)) {
                    let address = |t: &Ty| matches!(t, Ty::Int(IntTy::Usize | IntTy::U64));
                    let to_address = matches!(from, Ty::Ptr(_)) && address(&to);
                    let fits = to_address
                        || (matches!(from, Ty::Ptr(_)) && matches!(to, Ty::Ptr(_)))
                        || (address(&from) && matches!(to, Ty::Ptr(_)));
                    if !fits {
                        let msg = format!(
                            "a pointer converts only to another `ptr`, or to and from a `usize` or `u64`, not `{}` to `{}`",
                            self.name(&from),
                            self.name(&to)
                        );
                        self.err(e.span, msg);
                        return bad();
                    }
                    // Reading an address is safe; making a pointer is not.
                    if !to_address {
                        self.require_unsafe(e.span, "making a pointer from another value");
                    }
                    if from == to {
                        return (op, to);
                    }
                    let rv = Rvalue::Cast {
                        value: op,
                        from,
                        to: to.clone(),
                    };
                    (self.temp(out, to.clone(), rv, e.span), to)
                } else if !from.is_numeric() || !to.is_numeric() {
                    let msg = format!(
                        "cannot convert `{}` to `{}`",
                        self.name(&from),
                        self.name(&to)
                    );
                    self.err(e.span, msg);
                    bad()
                } else if from == to {
                    (op, to)
                } else {
                    let rv = Rvalue::Cast {
                        value: op,
                        from,
                        to: to.clone(),
                    };
                    (self.temp(out, to.clone(), rv, e.span), to)
                }
            }
            ExprKind::If { cond, then, els } => self.if_value(cond, then, els, hint, e.span, out),
            ExprKind::Unsafe(b) => {
                let mut target = ValueTarget {
                    hint: hint.cloned(),
                    result: None,
                };
                self.unsafe_depth += 1;
                let mut body = Vec::new();
                self.value_block(b, &mut target, &mut body);
                self.unsafe_depth -= 1;
                let stmt = ir::Stmt {
                    kind: ir::StmtKind::Block(body),
                    line: self.g.sm.loc(e.span.start),
                };
                self.finish_value(target, stmt, e.span, out)
            }
            ExprKind::Match {
                scrutinee,
                is_mut,
                arms,
            } => {
                let mut target = ValueTarget {
                    hint: hint.cloned(),
                    result: None,
                };
                let before = out.len();
                self.match_stmt(scrutinee, *is_mut, arms, Some(&mut target), e.span, out);
                if out.len() == before {
                    return bad();
                }
                // The result is declared just before the `match` gives it a value.
                let switch = out.pop().unwrap();
                self.finish_value(target, switch, e.span, out)
            }
            ExprKind::Call { callee, args } => {
                if callee.name == "print" {
                    return self.print(args, e.span, out);
                }
                self.call(callee, None, args, hint, e.span, out)
            }
            ExprKind::MethodCall { recv, name, args } => {
                if let Some(eid) = self.enum_named(recv) {
                    return self.variant(eid, name, args, hint, e.span, out);
                }
                self.call(name, Some(recv), args, hint, e.span, out)
            }
            ExprKind::StructLit { name, fields } => {
                self.struct_literal(name, fields, hint, e.span, out)
            }
            ExprKind::ArrayLit(elems) => {
                // The required type decides between a fixed array and a `Vec`.
                let (elem_hint, as_vec) = match hint {
                    Some(Ty::Array(elem, _)) => (Some((**elem).clone()), false),
                    Some(Ty::Vec(elem)) => (Some((**elem).clone()), true),
                    _ => (None, false),
                };
                let Some((first, rest)) = elems.split_first() else {
                    if let Some(map @ Ty::Map(..)) = hint
                        && !map.has_error()
                    {
                        return (
                            self.temp(out, map.clone(), Rvalue::MapNew(Vec::new()), e.span),
                            map.clone(),
                        );
                    }
                    return match elem_hint {
                        Some(elem) if as_vec && !elem.has_error() => {
                            let ty = Ty::Vec(Rc::new(elem));
                            (
                                self.temp(out, ty.clone(), Rvalue::VecNew(Vec::new()), e.span),
                                ty,
                            )
                        }
                        _ => {
                            self.err(
                                e.span,
                                "cannot tell what type this empty `[]` is; give it one, for example `let v: Vec<i32> = []`",
                            );
                            bad()
                        }
                    };
                };
                let (op, elem_ty) = self.expr(first, elem_hint.as_ref(), out);
                let mut ops =
                    vec![self.pin(op, &elem_ty, rest.iter().any(has_call), first.span, out)];
                for (i, elem) in rest.iter().enumerate() {
                    let (op, ty) = self.expr(elem, Some(&elem_ty), out);
                    self.expect(&ty, &elem_ty, elem.span);
                    ops.push(self.pin(op, &ty, rest[i + 1..].iter().any(has_call), elem.span, out));
                }
                if as_vec {
                    self.array_value(elem_ty, None, Rvalue::VecNew(ops), e.span, out)
                } else {
                    self.array_value(
                        elem_ty,
                        Some(elems.len() as u64),
                        Rvalue::Array(ops),
                        e.span,
                        out,
                    )
                }
            }
            ExprKind::ArrayRepeat(value, len) => {
                let (elem_hint, as_vec) = match hint {
                    Some(Ty::Array(elem, _)) => (Some((**elem).clone()), false),
                    Some(Ty::Vec(elem)) => (Some((**elem).clone()), true),
                    _ => (None, false),
                };
                let Some(len) = const_len(self.g, len, self.diags) else {
                    return bad();
                };
                if len == 0 && !as_vec {
                    self.err(e.span, "zero-length arrays are not supported yet");
                    return bad();
                }
                let (op, elem_ty) = self.expr(value, elem_hint.as_ref(), out);
                if as_vec {
                    self.array_value(elem_ty, None, Rvalue::VecRepeat(op, len), e.span, out)
                } else {
                    self.array_value(elem_ty, Some(len), Rvalue::Repeat(op, len), e.span, out)
                }
            }
        }
    }

    /// `[k: v, ...]` is always a `Map`. The required type, or else the first
    /// entry, gives the types of the keys and values.
    fn map_literal(
        &mut self,
        entries: &[(Expr, Expr)],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let mut hints = match hint {
            Some(Ty::Map(key, value)) => (Some((**key).clone()), Some((**value).clone())),
            _ => (None, None),
        };
        let mut types: Option<(Ty, Ty)> = None;
        let mut pairs = Vec::new();
        for (i, (key, value)) in entries.iter().enumerate() {
            let rest_calls = entries[i + 1..]
                .iter()
                .any(|(k, v)| has_call(k) || has_call(v));
            let (k, kty) = self.expr(key, hints.0.as_ref(), out);
            let k = self.pin(k, &kty, rest_calls || has_call(value), key.span, out);
            let (v, vty) = self.expr(value, hints.1.as_ref(), out);
            let v = self.pin(v, &vty, rest_calls, value.span, out);
            match &types {
                Some((first_key, first_value)) => {
                    self.expect(&kty, first_key, key.span);
                    self.expect(&vty, first_value, value.span);
                }
                None => {
                    hints = (Some(kty.clone()), Some(vty.clone()));
                    types = Some((kty, vty));
                }
            }
            pairs.push((k, v));
        }
        let (key_ty, value_ty) = types.expect("a map literal has an entry");
        if key_ty == Ty::Error || value_ty == Ty::Error {
            return bad();
        }
        if key_ty == Ty::Unit || value_ty == Ty::Unit {
            self.err(
                span,
                "map keys and values must be values, but this call returns no value",
            );
            return bad();
        }
        if !self.map_key(&key_ty, entries[0].0.span) {
            return bad();
        }
        let ty = Ty::Map(Rc::new(key_ty), Rc::new(value_ty));
        (self.temp(out, ty.clone(), Rvalue::MapNew(pairs), span), ty)
    }

    /// The value of an array literal: a fixed array of `len` elements, or a
    /// `Vec` when `len` is `None`.
    fn array_value(
        &mut self,
        elem: Ty,
        len: Option<u64>,
        rv: Rvalue,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        match elem {
            Ty::Error => bad(),
            Ty::Unit => {
                self.err(
                    span,
                    "array elements must be values, but this call returns no value",
                );
                bad()
            }
            _ => {
                let ty = match len {
                    Some(len) => Ty::Array(Rc::new(elem), len),
                    None => Ty::Vec(Rc::new(elem)),
                };
                (self.temp(out, ty.clone(), rv, span), ty)
            }
        }
    }

    fn int_literal(&mut self, v: i128, hint: Option<&Ty>, span: Span) -> (Operand, Ty) {
        let t = match hint {
            Some(Ty::Float(ft)) => return (Operand::Float(v as f64, *ft), Ty::Float(*ft)),
            Some(Ty::Int(t)) => *t,
            _ => IntTy::I64,
        };
        if v < t.min() || v > t.max() {
            self.err(
                span,
                format!("literal `{v}` does not fit in `{}`", t.name()),
            );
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
        let or_hint = |ty: &Ty| {
            if *ty == Ty::Error {
                hint.cloned()
            } else {
                Some(ty.clone())
            }
        };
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
        let compared_here = lty.is_numeric() || matches!(lty, Ty::Bool | Ty::Str);
        if matches!(op, BinOp::Eq | BinOp::Ne) && !compared_here {
            return self.eq_call(op, l, r, lty, span, out);
        }
        let ok = match op {
            BinOp::Rem => matches!(lty, Ty::Int(_)),
            _ if op.is_bitwise() => matches!(lty, Ty::Int(_)),
            BinOp::Eq | BinOp::Ne => lty.is_numeric() || matches!(lty, Ty::Bool | Ty::Str),
            BinOp::Add => lty.is_numeric() || *lty == Ty::Str,
            _ => lty.is_numeric(),
        };
        if !ok {
            let msg = format!(
                "`{}` cannot be applied to `{}`",
                op.symbol(),
                self.name(lty)
            );
            self.err(span, msg);
            return bad();
        }
        // A shift by a constant that is out of range is caught here, where
        // it can be reported, rather than when the program runs.
        if let (BinOp::Shl | BinOp::Shr, Ty::Int(t), Operand::Int(n, _)) = (op, lty, &r)
            && (*n < 0 || *n >= i128::from(t.bits()))
        {
            let article = if t.signed() { "an" } else { "a" };
            let msg = format!(
                "a shift of {article} `{}` must be by 0 to {} bits",
                t.name(),
                t.bits() - 1
            );
            self.err(span, msg);
            return bad();
        }
        if op == BinOp::Add && *lty == Ty::Str {
            // A new string that starts as the left side. The append copies
            // the buffer, unless this was the left side's last use.
            let joined = self.temp(out, Ty::Str, Rvalue::Use(l), span);
            let Operand::Local(local) = joined else {
                unreachable!()
            };
            self.push(
                out,
                span,
                ir::StmtKind::Append(
                    Place {
                        local,
                        proj: Vec::new(),
                    },
                    r,
                ),
            );
            return (joined, Ty::Str);
        }
        let result = if op.is_comparison() {
            Ty::Bool
        } else {
            lty.clone()
        };
        (
            self.temp(
                out,
                result.clone(),
                Rvalue::Bin(op, l, r, lty.clone()),
                span,
            ),
            result,
        )
    }

    fn print(&mut self, args: &[Arg], span: Span, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        let [arg] = args else {
            self.err(span, "`print` takes one argument");
            return bad();
        };
        let (op, ty) = self.expr(&arg.expr, None, out);
        match ty {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Str => {
                self.push(out, span, ir::StmtKind::Print(op, ty));
            }
            Ty::Error => {}
            _ => {
                let msg = format!(
                    "`print` takes a number, a bool or a `String`, found `{}`",
                    self.name(&ty)
                );
                self.err(arg.expr.span, msg);
            }
        }
        (Operand::Bool(false), Ty::Unit)
    }

    /// The variable an expression is a place inside, if it is one.
    fn root_var(&mut self, e: &Expr) -> Option<LocalId> {
        match &e.kind {
            ExprKind::Name(n) => self.lookup(n),
            ExprKind::Field(base, _) | ExprKind::Index(base, ..) => self.root_var(base),
            _ => None,
        }
    }

    /// `a == b` means `eq(a, b)`, and `a != b` means `!eq(a, b)`. For a type
    /// the compiler does not compare itself, this is the call.
    fn eq_call(
        &mut self,
        op: BinOp,
        l: Operand,
        r: Operand,
        ty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let name = self.name(ty);
        let wanted = format!("fn eq(a: {name}, b: {name}): bool");
        let want = vec![ty.clone(), ty.clone()];
        let args = vec![ir::Arg::Value(l), ir::Arg::Value(r)];
        let rv = match find_fn(g, self.bounds, "eq", ty, Reach::Bound) {
            Some(Found::Required(req)) => {
                let self_arg = [ty.clone()];
                let params = &req.sig.params;
                let fits = params.len() == 2
                    && params
                        .iter()
                        .all(|p| !p.is_mut && p.ty.subst(&self_arg) == *ty)
                    && req.sig.ret == Ty::Bool;
                fits.then(|| Rvalue::Required {
                    name: "eq".to_string(),
                    params: want,
                    ret: Ty::Bool,
                    args,
                })
            }
            Some(Found::Func(fid)) => {
                let sig = &g.sigs[fid];
                let type_args = instantiate(
                    sig.type_params.len(),
                    sig.params.iter().map(|p| &p.ty),
                    &sig.ret,
                    &want,
                    &Ty::Bool,
                )
                .filter(|_| sig.params.iter().all(|p| !p.is_mut));
                type_args.map(|type_args| {
                    self.check_bounds(sig, &type_args, span);
                    Rvalue::Call(fid, type_args, args)
                })
            }
            Some(Found::Derived) => {
                let mut open = vec![(ty.clone(), g.eq_trait)];
                if let Err(why) = derivable(g, self.bounds, "eq", ty, &mut open) {
                    self.err(
                        span,
                        format!("`{}` cannot be applied to `{name}`: {why}", op.symbol()),
                    );
                    return bad();
                }
                Some(Rvalue::Required {
                    name: "eq".to_string(),
                    params: want,
                    ret: Ty::Bool,
                    args,
                })
            }
            None => {
                let fix = if matches!(ty, Ty::Param(..)) {
                    format!("give `{name}` a bound that requires `eq`, such as `{name}: Eq`")
                } else {
                    format!("define `{wanted}` to allow it")
                };
                self.err(
                    span,
                    format!("`{}` cannot be applied to `{name}`; {fix}", op.symbol()),
                );
                return bad();
            }
        };
        let Some(rv) = rv else {
            let msg = format!(
                "`{}` needs `{wanted}`, but the `eq` for `{name}` has a different signature",
                op.symbol()
            );
            self.err(span, msg);
            return bad();
        };
        let equal = self.temp(out, Ty::Bool, rv, span);
        if op == BinOp::Ne {
            (self.temp(out, Ty::Bool, Rvalue::Not(equal), span), Ty::Bool)
        } else {
            (equal, Ty::Bool)
        }
    }

    /// Reports each type argument that does not satisfy a bound of its type parameter.
    fn check_bounds(&mut self, sig: &Sig, type_args: &[Ty], span: Span) {
        for (arg, arg_bounds) in type_args.iter().zip(&sig.bounds) {
            for &bound in arg_bounds {
                if let Err(why) = satisfies(self.g, self.bounds, arg, bound, &mut Vec::new()) {
                    self.err(span, why);
                }
            }
        }
    }

    /// The value held in a place.
    fn read(&mut self, pi: PlaceInfo, span: Span, out: &mut Vec<ir::Stmt>) -> (Operand, Ty) {
        if pi.place.proj.is_empty() && !self.locals[pi.place.local].by_ref {
            (Operand::Local(pi.place.local), pi.ty)
        } else {
            (
                self.temp(out, pi.ty.clone(), Rvalue::Read(pi.place), span),
                pi.ty,
            )
        }
    }

    /// Lowers a call and applies the exclusivity rule to its arguments.
    /// `recv` is the receiver of `recv.f(args)`, which becomes the first argument.
    fn call(
        &mut self,
        callee: &Ident,
        recv: Option<&Expr>,
        args: &[Arg],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let name = callee.name.as_str();
        if name == "drop" {
            self.err(
                callee.span,
                "`drop` runs by itself when the last handle to a `Shared` box goes; calling it as well would run it twice",
            );
            return bad();
        }

        // `pkg.f` is in that package. `f` is in this one or the prelude, and
        // `x.f` may also be in the package of the type of `x`.
        let here = g.pkg_at(callee.span);
        let (reach, short) = match name.split_once('.') {
            Some((alias, rest)) => (Reach::In(g.scope(callee.span).imports[alias]), rest),
            None if recv.is_some() => (Reach::Method(here), name),
            // `f(x)`, with `f` imported by name: the package's `f`.
            None => match g.named(callee.span, name) {
                Some(named) if g.fns_named(callee.span, name).is_empty() => {
                    (Reach::Named(named.pkg), named.name.name.as_str())
                }
                _ => (Reach::Plain(here), name),
            },
        };
        let fns: Vec<(Option<Head>, usize)> = match reach {
            Reach::In(pkg) | Reach::Named(pkg) => g.overloads.named(&key(pkg, short)).to_vec(),
            _ => g.fns_named(callee.span, name),
        };
        let elsewhere = matches!(reach, Reach::Method(_))
            && g.fn_name_pkgs
                .get(name)
                .is_some_and(|pkgs| pkgs.iter().any(|&p| p != here));
        let by_first_arg = fns.len() > 1 || g.required.contains(short) || elsewhere;
        // A function-typed variable of this name is what the call reaches.
        // Failing that, and any function of the name, `x.f(a)` calls the
        // function stored in field `f` of `x`.
        let later_calls = args.iter().any(|a| has_call(&a.expr));
        let mut recv = recv;
        let mut value: Option<(Place, Rc<FnTy>)> = None;
        // The receiver, when looking for a field holding a function lowered it.
        let mut lowered_recv: Option<PlaceInfo> = None;
        // The function is stored in a `Shared`, where it can replace itself.
        let mut value_shared = false;
        if let Some(local) = self.lookup(name)
            && let Ty::Fn(f) = &self.locals[local].ty
        {
            value = Some((
                Place {
                    local,
                    proj: Vec::new(),
                },
                f.clone(),
            ));
        } else if !self.visible(name)
            && let Some(id) = g.find(&g.global_ids, callee.span, name)
            && let Ty::Fn(f) = &g.globals[id].ty
        {
            // A global can be given another function while this one runs.
            let Some(pi) = self.global_place(id, callee.span, out) else {
                return bad();
            };
            value_shared = true;
            value = Some((pi.place, f.clone()));
        } else if let Some(base) = recv
            && fns.is_empty()
            && (!by_first_arg || (elsewhere && !g.required.contains(short)))
        {
            let Some(mut pi) = self.lower_place(base, later_calls, out) else {
                return bad();
            };
            let mut ty = &pi.ty;
            while let Ty::Rc(inner) = ty {
                ty = inner;
            }
            let field = match ty {
                Ty::Struct(sid, type_args) => g.tt.structs[*sid]
                    .fields
                    .iter()
                    .position(|(n, _)| n == name)
                    .and_then(
                        |idx| match g.tt.structs[*sid].fields[idx].1.subst(type_args) {
                            Ty::Fn(f) => Some((*sid, idx, f)),
                            _ => None,
                        },
                    ),
                _ => None,
            };
            if let Some((sid, idx, f)) = field {
                unbox(&mut pi);
                let def = &g.tt.structs[sid];
                if def.pkg != here && def.pkg != PRELUDE_PKG && !def.field_pubs[idx] {
                    let msg = format!(
                        "field `{name}` of `{}` is not `pub`, so only package `{}` can use it",
                        def.name, g.pkgs.names[def.pkg]
                    );
                    self.err(callee.span, msg);
                }
                pi.place.proj.push(Proj::Field(idx));
                value_shared = pi.shared;
                value = Some((pi.place, f));
                recv = None;
            } else if elsewhere {
                // A function in the package of the receiver's type may fit.
                lowered_recv = Some(pi);
            } else {
                self.err(callee.span, format!("unknown function `{name}`"));
                return bad();
            }
        }

        // `None` marks the receiver, which borrows mutably without a marker.
        let mut all: Vec<(Option<bool>, &Expr)> = Vec::new();
        if let Some(recv) = recv {
            all.push((None, recv));
        }
        all.extend(args.iter().map(|a| (Some(a.is_mut), &a.expr)));

        // The first argument, when it had to be lowered to choose the function.
        let mut first: Option<PlaceInfo> = None;
        let derived_sig: Sig;
        let local_sig: Sig;
        let (target, sig) = if let Some((mut place, f)) = value {
            // A stored function is copied first if the arguments could
            // replace it, so that the call runs the one that was there.
            if f.escaping
                && (later_calls || value_shared || f.params.iter().any(|(_, is_mut)| *is_mut))
            {
                let ty = Ty::Fn(f.clone());
                let Operand::Local(local) = self.temp(out, ty, Rvalue::Read(place), span) else {
                    unreachable!()
                };
                place = Place {
                    local,
                    proj: Vec::new(),
                };
            }
            local_sig = Sig {
                type_params: Vec::new(),
                bounds: Vec::new(),
                params: f
                    .params
                    .iter()
                    .map(|(ty, is_mut)| ParamSig {
                        ty: ty.clone(),
                        is_mut: *is_mut,
                    })
                    .collect(),
                ret: f.ret.clone(),
            };
            (Callee::Value(place), &local_sig)
        } else if let ([(_, fid)], false) = (&fns[..], by_first_arg) {
            g.check_fn_visible(callee.span, name, *fid);
            (Callee::User(*fid), &g.sigs[*fid])
        } else if !by_first_arg {
            self.err(callee.span, format!("unknown function `{name}`"));
            return bad();
        } else {
            // Several functions share the name, or a trait requires it. The
            // type of the first argument, found without a hint, picks one.
            let Some((_, arg)) = all.first() else {
                let msg = format!(
                    "`{name}` is chosen by the type of its first argument, so it needs one"
                );
                self.err(span, msg);
                return bad();
            };
            let later_calls = all[1..].iter().any(|(_, e)| has_call(e));
            let pi = match lowered_recv.take() {
                Some(pi) => pi,
                None => match self.lower_place(arg, later_calls, out) {
                    Some(pi) => pi,
                    None => return bad(),
                },
            };
            if let Ty::Fn(_) = pi.ty {
                let msg = format!(
                    "`{name}` is chosen by the type of its first argument, which cannot be a function"
                );
                self.err(arg.span, msg);
                return bad();
            }
            let found = find_fn(g, self.bounds, short, &pi.ty, reach);
            let Some(found) = found else {
                let msg = if matches!(pi.ty, Ty::Param(..)) {
                    format!(
                        "no bound of `{}` requires a function `{name}`",
                        self.name(&pi.ty)
                    )
                } else {
                    format!(
                        "there is no function `{name}` for a first argument of type `{}`",
                        self.name(&pi.ty)
                    )
                };
                self.err(callee.span, msg);
                return bad();
            };
            let target = match found {
                Found::Func(fid) => {
                    g.check_fn_visible(callee.span, name, fid);
                    (Callee::User(fid), &g.sigs[fid])
                }
                Found::Required(req) => (Callee::Required, &req.sig),
                Found::Derived => {
                    let (trait_id, req) = derived_req(g, name);
                    let mut open = vec![(pi.ty.clone(), trait_id)];
                    if let Err(why) = derivable(g, self.bounds, name, &pi.ty, &mut open) {
                        let msg = format!("`{}` has no `{name}`: {why}", self.name(&pi.ty));
                        self.err(callee.span, msg);
                        return bad();
                    }
                    // Mono writes the function, reached like one a bound requires.
                    let self_arg = [pi.ty.clone()];
                    derived_sig = Sig {
                        type_params: Vec::new(),
                        bounds: Vec::new(),
                        params: req
                            .sig
                            .params
                            .iter()
                            .map(|p| ParamSig {
                                ty: p.ty.subst(&self_arg),
                                is_mut: false,
                            })
                            .collect(),
                        ret: req.sig.ret.subst(&self_arg),
                    };
                    (Callee::Required, &derived_sig)
                }
            };
            first = Some(pi);
            target
        };

        if all.len() != sig.params.len() {
            let msg = format!(
                "`{}` takes {} argument(s), but {} were given{}",
                callee.name,
                sig.params.len(),
                all.len(),
                if recv.is_some() {
                    " (counting the receiver)"
                } else {
                    ""
                }
            );
            self.err(span, msg);
            return bad();
        }
        // The variables the call can change: those it borrows mutably, and
        // those a closure passed to it uses. The second list can hold more
        // than the closures capture, which only costs a copy.
        let mut mut_roots: Vec<LocalId> = Vec::new();
        let mut closure_names = Vec::new();
        for ((_, arg), param) in all.iter().zip(&sig.params) {
            if param.is_mut {
                mut_roots.extend(self.root_var(arg));
            } else if let ExprKind::Closure { body, .. } = &arg.kind
                && matches!(&param.ty, Ty::Fn(f) if !f.escaping)
            {
                block_names(body, &mut closure_names);
            }
        }
        for used in closure_names {
            mut_roots.extend(self.lookup(&used));
        }
        // The variables that closures in this call capture, and its `mut` arguments.
        let mut captured: Vec<LocalId> = Vec::new();
        let mut mut_args: Vec<(LocalId, Span)> = Vec::new();

        // The types of a function value are those of this function, with
        // nothing left to infer.
        let concrete = matches!(target, Callee::Value(_));
        // `shared(...)` makes a box, which is the one place for a value of a
        // type with a `drop`.
        let new_box =
            name == "shared" && matches!(&target, Callee::User(fid) if g.boxing_fns.contains(fid));
        // Only C takes a lend: a Pithy function with a `ptr` parameter
        // takes a pointer.
        let is_extern = matches!(target, Callee::User(fid) if g.extern_fns.contains(&fid));
        let mut inf = Infer::new(sig.type_params.len(), &sig.ret, hint);
        let mut ir_args = Vec::new();
        let mut mut_paths: Vec<Path> = Vec::new();
        // The handles of the `Shared` boxes that `mut` arguments point into.
        let mut locks: Vec<(LocalId, Span)> = Vec::new();
        for (i, ((marker, arg), param)) in all.iter().zip(&sig.params).enumerate() {
            let later_calls = all[i + 1..].iter().any(|(_, e)| has_call(e));
            let lowered = if i == 0 { first.take() } else { None };
            if !param.is_mut {
                if *marker == Some(true) {
                    let msg = format!(
                        "argument {} of `{}` is not a `mut` parameter",
                        i + 1,
                        callee.name
                    );
                    self.err(arg.span, msg);
                }
                let (op, ty) = match lowered {
                    Some(pi) => self.read(pi, arg.span, out),
                    None if matches!(param.ty, Ty::Fn(_)) => {
                        let want = if concrete {
                            param.ty.clone()
                        } else {
                            inf.hint(&param.ty)
                        };
                        let (op, ty) = self.fn_arg(arg, &want, &mut captured, out);
                        if concrete {
                            self.expect(&ty, &param.ty, arg.span);
                        } else {
                            self.unify(&mut inf, &param.ty, &ty, arg.span);
                        }
                        ir_args.push(ir::Arg::Value(op));
                        continue;
                    }
                    // A literal is C text as it stands.
                    None if is_extern
                        && param.ty == Ty::CStr
                        && let ExprKind::Str(text) = &arg.kind =>
                    {
                        if text.contains('\0') {
                            self.err(
                                arg.span,
                                "C text ends at a zero byte, so a `cstr` cannot contain one",
                            );
                        }
                        let op = self.temp(out, Ty::CStr, Rvalue::CLit(text.clone()), arg.span);
                        ir_args.push(ir::Arg::Value(op));
                        continue;
                    }
                    None => {
                        let want = match &param.ty {
                            Ty::Ptr(elem) if is_extern => (**elem).clone(),
                            Ty::CStr => Ty::Str,
                            _ if concrete => param.ty.clone(),
                            _ => inf.hint(&param.ty),
                        };
                        self.into_shared = new_box;
                        let r = self.expr(arg, Some(&want), out);
                        self.into_shared = false;
                        if new_box && self.g.has_drop(&r.1) && !self.is_literal(arg) {
                            let ty = self.name(&r.1);
                            let msg = format!(
                                "a `{ty}` has a `drop`, so the value put in a new box must be new as well, written out here; a copy of one in another box would have its `drop` run twice"
                            );
                            self.err(arg.span, msg);
                        }
                        r
                    }
                };
                let lends = is_extern && matches!(param.ty, Ty::Ptr(_) | Ty::CStr);
                if lends {
                    self.check_lend(&ty, &param.ty, false, arg.span);
                } else if concrete {
                    self.expect(&ty, &param.ty, arg.span);
                } else {
                    self.unify(&mut inf, &param.ty, &ty, arg.span);
                }
                if i == 0 && recv.is_some() {
                    self.check_field_call(&ty, callee);
                }
                // An immutable argument is lent to the callee without a copy.
                // A variable that this call also borrows mutably is copied
                // first, so `push(mut v, v)` passes the value `v` had before.
                let aliased = matches!(op, Operand::Local(id) if mut_roots.contains(&id));
                let mut op = self.pin(op, &ty, later_calls || aliased, arg.span, out);
                if lends {
                    op = self.lend_operand(op, &ty, &param.ty, arg.span, out);
                }
                ir_args.push(ir::Arg::Value(op));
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
            let Some(pi) = lowered.or_else(|| self.lower_place(arg, later_calls, out)) else {
                inf.tainted = true;
                continue;
            };
            if is_extern && matches!(param.ty, Ty::Ptr(_)) && pi.ty == param.ty {
                // A pointer is passed as it is; `mut` says that C writes
                // through it.
                let (op, _) = self.read(pi, arg.span, out);
                ir_args.push(ir::Arg::Value(op));
                continue;
            }
            self.check_writable(&pi, arg.span, "mutably borrow");
            if pi.packed {
                self.err(
                    arg.span,
                    "a field of a `@packed` struct may be misaligned, so it cannot be a `mut` argument; copy it to a variable and assign it back",
                );
            }
            if i == 0 && recv.is_some() {
                self.check_field_call(&pi.ty, callee);
            }
            if is_extern && let Ty::Ptr(_) = param.ty {
                self.check_lend(&pi.ty, &param.ty, true, arg.span);
            } else if concrete {
                self.expect(&pi.ty, &param.ty, arg.span);
            } else {
                self.unify(&mut inf, &param.ty, &pi.ty, arg.span);
            }
            if pi.var.is_some() {
                if mut_paths.iter().any(|p| overlaps(p, &pi.path)) {
                    self.err(
                        arg.span,
                        "this `mut` argument overlaps another `mut` argument of the same call",
                    );
                }
                mut_args.push((pi.path.root, arg.span));
                mut_paths.push(pi.path.clone());
            }
            if pi.shared {
                locks.push((pi.place.local, arg.span));
            }
            ir_args.push(ir::Arg::Mut(pi.place));
        }
        // A closure borrows what it captures for the length of the call.
        for (root, arg_span) in mut_args {
            if captured.contains(&root) {
                let msg = format!(
                    "this `mut` argument is borrowed by the closure passed in the same call, which uses `{}`",
                    self.locals[root].name.as_deref().unwrap_or("it")
                );
                self.err(arg_span, msg);
            }
        }

        let Some(type_args) = self.type_args(inf, &sig.type_params, &callee.name, span) else {
            return bad();
        };
        let ret = if concrete {
            sig.ret.clone()
        } else {
            sig.ret.subst(&type_args)
        };
        // A borrow starts once every argument is evaluated. Two into one
        // box trap here, even if they name different fields.
        for (handle, arg_span) in locks {
            self.locals[handle].guard = true;
            self.push(out, arg_span, ir::StmtKind::Lock(handle));
        }
        let rv = match target {
            Callee::User(fid) => {
                if g.unsafe_fns.contains(&fid) {
                    let what = format!("calling the `unsafe fn` `{name}`");
                    self.require_unsafe(span, &what);
                }
                if g.sized_ptr_fns.contains(&fid)
                    && let Some(Ty::Extern(eid)) = type_args.first()
                {
                    let msg = format!(
                        "`{name}` counts in elements, and the size of the C type `{}` is not known",
                        g.tt.externs[*eid]
                    );
                    self.err(span, msg);
                }
                self.check_bounds(sig, &type_args, span);
                if !g.boxing_fns.contains(&fid)
                    && let Some(found) = type_args.iter().find_map(|t| g.loose_drop(t))
                {
                    let msg =
                        g.loose_drop_msg(&format!("this call would have `{name}` work on"), &found);
                    self.err(span, msg);
                }
                let value = |i: usize| match &ir_args[i] {
                    ir::Arg::Value(op) => op.clone(),
                    ir::Arg::Mut(_) => unreachable!("pointer builtins borrow"),
                };
                if g.ptr_builtins.contains(&fid) {
                    match short {
                        "null" => Rvalue::PtrNull,
                        "is_null" => Rvalue::PtrIsNull(value(0)),
                        "offset" => Rvalue::PtrOffset(value(0), value(1)),
                        "copy_to_vec" => Rvalue::PtrToVec(value(0), value(1)),
                        _ => Rvalue::FromCStr(value(0)),
                    }
                } else {
                    Rvalue::Call(fid, type_args, ir_args)
                }
            }
            Callee::Value(place) => Rvalue::CallValue(place, ir_args),
            Callee::Required => Rvalue::Required {
                name: name.to_string(),
                params: sig.params.iter().map(|p| p.ty.subst(&type_args)).collect(),
                ret: ret.clone(),
                args: ir_args,
            },
        };
        if ret == Ty::Unit {
            self.push(out, span, ir::StmtKind::Eval(rv));
            (Operand::Bool(false), Ty::Unit)
        } else {
            (self.temp(out, ret.clone(), rv, span), ret)
        }
    }

    /// The value for a field or payload: in a new box of its own if the
    /// type keeps that field in one.
    fn box_field(
        &mut self,
        op: Operand,
        ty: &Ty,
        boxed: bool,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Operand {
        if !boxed || *ty == Ty::Error {
            return op;
        }
        let rc = Ty::Rc(Rc::new(ty.clone()));
        self.temp(out, rc, Rvalue::RcNew(op), span)
    }

    /// Whether the expression is a struct literal or an enum constructor.
    fn is_literal(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::StructLit { .. } => true,
            ExprKind::MethodCall { recv, .. } => self.enum_named(recv).is_some(),
            _ => false,
        }
    }

    /// The diagnostic for a new value of a type with a `drop` made anywhere
    /// but as the argument of `shared(...)`. A value that only holds one is
    /// reported where it is kept.
    fn check_new_value(&mut self, ty: &Ty, boxed: bool, span: Span) {
        if self.g.has_drop(ty) && !boxed {
            let name = self.name(ty);
            let msg = format!(
                "`{name}` has a `drop`, which runs only for a value in a `Shared` box, so a new one is made in one: `shared({name} {{ ... }})`"
            );
            self.err(span, msg);
        }
    }

    /// `x.f(a)` reached a function `f`, or a variable `f` that holds one.
    /// If `x` also has a field `f` that holds a function, which one the call
    /// reaches would change when a function is added or removed elsewhere.
    fn check_field_call(&mut self, recv: &Ty, callee: &Ident) {
        let mut ty = recv;
        while let Ty::Rc(inner) = ty {
            ty = inner;
        }
        let Ty::Struct(sid, _) = ty else { return };
        let def = &self.g.tt.structs[*sid];
        if def
            .fields
            .iter()
            .any(|(n, t)| *n == callee.name && matches!(t, Ty::Fn(_)))
        {
            let name = &callee.name;
            let msg = format!(
                "`.{name}(...)` could call the function `{name}` or the function in field `{name}` of `{}`; write `{name}(x, ...)` for the first, or `let f = x.{name}` and then `f(...)` for the second",
                def.name
            );
            self.err(callee.span, msg);
        }
    }

    /// Lowers the argument for a function-typed parameter. `want` is the
    /// parameter's type as far as it is known. A parameter that lends takes
    /// a closure, a function-typed parameter passed on, or a stored function.
    fn fn_arg(
        &mut self,
        arg: &Expr,
        want: &Ty,
        captured: &mut Vec<LocalId>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let Ty::Fn(want_fn) = want else {
            return self.expr(arg, Some(want), out);
        };
        if let ExprKind::Closure { params, ret, body } = &arg.kind {
            return self.closure(
                arg,
                params,
                ret.as_ref(),
                body,
                Some(want_fn),
                want_fn.escaping,
                captured,
                out,
            );
        }
        if want_fn.escaping {
            return self.expr(arg, Some(want), out);
        }
        let stored = Ty::Fn(Rc::new(FnTy {
            escaping: true,
            ..(**want_fn).clone()
        }));
        let (op, ty) = self.expr_inner(arg, Some(&stored), out);
        match ty {
            // A stored function is lent like any other argument.
            Ty::Fn(f) if f.escaping => (
                op,
                Ty::Fn(Rc::new(FnTy {
                    escaping: false,
                    ..(*f).clone()
                })),
            ),
            ty => (op, ty),
        }
    }

    /// Lowers a closure. Its body becomes a function of its own, which
    /// reaches the variables it uses from the functions around it through
    /// their addresses. `want` is the function type the context requires, as
    /// far as it is known.
    ///
    /// A closure that is not `boxed` cannot outlive the call it is passed
    /// to, so the addresses are those of the variables themselves, which are
    /// added to `captured`. A `boxed` one can be stored, and gets a copy of
    /// each variable as it is now.
    #[allow(clippy::too_many_arguments)]
    fn closure(
        &mut self,
        e: &Expr,
        params: &[ClosureParam],
        ret: Option<&TypeExpr>,
        body: &Block,
        want: Option<&FnTy>,
        boxed: bool,
        captured: &mut Vec<LocalId>,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        use std::mem::{replace, take};
        let mut ok = true;
        if let Some(want) = want
            && params.len() != want.params.len()
        {
            let msg = format!(
                "this closure takes {} parameter(s), but it is called with {}",
                params.len(),
                want.params.len()
            );
            self.err(e.span, msg);
            ok = false;
        }
        let mut sig: Vec<(Ty, bool)> = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let wanted = want.and_then(|w| w.params.get(i));
            let ty = match (&p.ty, wanted) {
                (Some(t), _) => self.resolve(t),
                (None, Some((t, _))) if !t.has_error() => t.clone(),
                (None, Some(_)) => {
                    let msg = format!(
                        "cannot tell the type of `{0}` from the arguments before the closure; write it, as in `{0}: i32`",
                        p.name.name
                    );
                    self.err(p.name.span, msg);
                    Ty::Error
                }
                (None, None) => {
                    if want.is_none() {
                        let msg = format!(
                            "nothing here says what type `{0}` is; write it, as in `{0}: i32`",
                            p.name.name
                        );
                        self.err(p.name.span, msg);
                    }
                    Ty::Error
                }
            };
            if let Some((_, is_mut)) = wanted
                && *is_mut != p.is_mut
            {
                let msg = if *is_mut {
                    format!(
                        "this parameter is `mut` where the closure is called; write `mut {}`",
                        p.name.name
                    )
                } else {
                    "this parameter is not `mut` where the closure is called; remove `mut`"
                        .to_string()
                };
                self.err(p.name.span, msg);
                ok = false;
            }
            ok &= ty != Ty::Error;
            sig.push((ty, p.is_mut));
        }
        let wanted_ret = want.map_or(Ty::Error, |w| w.ret.clone());
        let known = match ret {
            Some(t) => Some(self.resolve(t)),
            None if !wanted_ret.has_error() => Some(wanted_ret.clone()),
            None => None,
        };

        // Set the function around the closure aside and check the body as a
        // function of its own.
        let ret = known.clone().unwrap_or(wanted_ret);
        let outer = Enclosing {
            locals: take(&mut self.locals),
            vars: take(&mut self.vars),
            scopes: replace(&mut self.scopes, vec![HashMap::new()]),
            frozen: take(&mut self.frozen),
            locked: take(&mut self.locked),
            loop_depth: replace(&mut self.loop_depth, 0),
            ret: replace(&mut self.ret, ret),
            map_keys: take(&mut self.map_keys),
            captures: take(&mut self.captures),
            infer_ret: replace(&mut self.infer_ret, known.is_none()),
            boxed: replace(&mut self.boxed, boxed),
        };
        self.enclosing.push(outer);
        for (p, (ty, is_mut)) in params.iter().zip(&sig) {
            let kind = if *is_mut {
                VarKind::MutParam
            } else {
                VarKind::Param
            };
            self.declare(&p.name, ty.clone(), kind);
        }
        let mut body_ir = Vec::new();
        self.push(&mut body_ir, e.span, ir::StmtKind::StackCheck);
        self.block(body, &mut body_ir);
        if self.infer_ret {
            // The body has no `return`.
            self.ret = Ty::Unit;
        }
        if self.ret != Ty::Unit && self.ret != Ty::Error && !exits(body, false) {
            let msg = format!(
                "this closure must return a value of type `{}` on every path",
                self.name(&self.ret)
            );
            self.err(e.span, msg);
        }
        let last = self.enclosing.len() - 1;
        self.swap_state(last);
        let done = self.enclosing.pop().unwrap();

        // What the closure captured, as locals of this function.
        let mut outer_ids: Vec<LocalId> = done.captures.iter().map(|(outer, _)| *outer).collect();
        if boxed {
            for outer in &mut outer_ids {
                let (ty, name) = (
                    self.locals[*outer].ty.clone(),
                    self.locals[*outer].name.clone().unwrap_or_default(),
                );
                if let Ty::Fn(f) = &ty
                    && !f.escaping
                {
                    let msg = format!(
                        "this closure can be stored, so it cannot use `{name}`, a function that is lent only for this call; declare that parameter `escaping fn(...)`"
                    );
                    self.err(e.span, msg);
                    ok = false;
                    continue;
                }
                if let Some(found) = self.g.loose_drop(&ty) {
                    let msg = self.g.loose_drop_msg(
                        &format!(
                            "this closure can be stored, so its own copy of `{name}` would be"
                        ),
                        &found,
                    );
                    self.err(e.span, msg);
                    ok = false;
                    continue;
                }
                // The closure gets the value the variable has now.
                let pi = PlaceInfo {
                    place: Place {
                        local: *outer,
                        proj: Vec::new(),
                    },
                    ty,
                    var: self.vars[*outer].map(|kind| (kind, name)),
                    path: Path {
                        root: *outer,
                        steps: Vec::new(),
                    },
                    string_byte: false,
                    shared: false,
                    packed: false,
                };
                if !self.check_unlocked(&pi, e.span) {
                    ok = false;
                    continue;
                }
                let (Operand::Local(copy), _) = self.read(pi, e.span, out) else {
                    unreachable!()
                };
                *outer = copy;
            }
        } else {
            captured.extend(&outer_ids);
        }
        if let Some(found) = self.g.loose_drop(&done.ret) {
            let msg = self.g.loose_drop_msg("this closure would return", &found);
            self.err(e.span, msg);
            ok = false;
        }
        if !ok || done.ret == Ty::Error {
            return bad();
        }
        let ty = Ty::Fn(Rc::new(FnTy {
            params: sig,
            ret: done.ret.clone(),
            escaping: boxed,
        }));
        let func = self.closure_base + self.closures.len();
        self.closures.push(ir::Func {
            name: format!("{}_fn", self.fn_name),
            span: e.span,
            overloaded: false,
            builtin: true,
            type_params: self.type_params.len(),
            type_args: Vec::new(),
            params: params.len(),
            ret: done.ret,
            locals: done.locals,
            body: body_ir,
            map_keys: done.map_keys,
            captures: Some(done.captures.iter().map(|(_, inner)| *inner).collect()),
            boxed,
            extern_sym: None,
        });
        let rv = Rvalue::Closure(func, own_params(self.type_params), outer_ids, boxed);
        (self.temp(out, ty.clone(), rv, e.span), ty)
    }

    fn variant(
        &mut self,
        eid: usize,
        name: &Ident,
        args: &[Arg],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let boxed = std::mem::take(&mut self.into_shared);
        let def = &g.tt.enums[eid];
        let Some(idx) = def.variants.iter().position(|v| v.name == name.name) else {
            self.err(
                name.span,
                format!("enum `{}` has no variant `{}`", def.name, name.name),
            );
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
        let mut inf = Infer::new(
            def.params.len(),
            &Ty::Enum(eid, own_params(&def.params)),
            hint,
        );
        let mut ops = Vec::new();
        for (i, (arg, ty)) in args.iter().zip(payload).enumerate() {
            if arg.is_mut {
                self.err(
                    arg.expr.span,
                    "a variant stores a copy of its value; remove `mut`",
                );
            }
            let (ty, boxed) = boxed_field(ty);
            let (op, got) = self.expr(&arg.expr, Some(&inf.hint(ty)), out);
            self.unify(&mut inf, ty, &got, arg.expr.span);
            let later_calls = args[i + 1..].iter().any(|a| has_call(&a.expr));
            let op = self.pin(op, &got, later_calls, arg.expr.span, out);
            ops.push(self.box_field(op, &got, boxed, arg.expr.span, out));
        }
        let what = format!("{}.{}", def.name, name.name);
        let Some(type_args) = self.type_args(inf, &def.params, &what, span) else {
            return bad();
        };
        let ty = Ty::Enum(eid, type_args);
        self.check_new_value(&ty, boxed, span);
        (
            self.temp(out, ty.clone(), Rvalue::Variant(idx, ops), span),
            ty,
        )
    }

    fn struct_literal(
        &mut self,
        name: &Ident,
        fields: &[(Ident, Expr)],
        hint: Option<&Ty>,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> (Operand, Ty) {
        let g = self.g;
        let boxed = std::mem::take(&mut self.into_shared);
        let Some(TypeDef::Struct(sid)) = g.find(&g.types, name.span, &name.name) else {
            self.err(name.span, format!("unknown struct `{}`", name.name));
            return bad();
        };
        let def = &g.tt.structs[sid];
        // Only its own package can make a struct with fields others cannot see.
        if def.pkg != g.pkg_at(name.span)
            && def.pkg != PRELUDE_PKG
            && def.field_pubs.contains(&false)
        {
            self.err(
                name.span,
                format!(
                    "`{}` has fields that are not `pub`, so only package `{}` can write one as a literal",
                    def.name, g.pkgs.names[def.pkg]
                ),
            );
        }
        let mut inf = Infer::new(
            def.params.len(),
            &Ty::Struct(sid, own_params(&def.params)),
            hint,
        );
        let mut ops: Vec<Option<Operand>> = vec![None; def.fields.len()];
        for (i, (fname, value)) in fields.iter().enumerate() {
            let Some(idx) = def.fields.iter().position(|(n, _)| *n == fname.name) else {
                self.err(
                    fname.span,
                    format!("struct `{}` has no field `{}`", def.name, fname.name),
                );
                self.expr(value, None, out);
                inf.tainted = true;
                continue;
            };
            if ops[idx].is_some() {
                self.err(fname.span, format!("field `{}` is set twice", fname.name));
            }
            let (fty, boxed) = boxed_field(&def.fields[idx].1);
            let (op, got) = self.expr(value, Some(&inf.hint(fty)), out);
            self.unify(&mut inf, fty, &got, value.span);
            let later_calls = fields[i + 1..].iter().any(|(_, v)| has_call(v));
            let op = self.pin(op, &got, later_calls, value.span, out);
            ops[idx] = Some(self.box_field(op, &got, boxed, value.span, out));
        }
        let missing: Vec<String> = def
            .fields
            .iter()
            .zip(&ops)
            .filter(|(_, op)| op.is_none())
            .map(|((n, _), _)| format!("`{n}`"))
            .collect();
        if !missing.is_empty() {
            self.err(
                span,
                format!("`{}` literal is missing {}", def.name, missing.join(", ")),
            );
            return bad();
        }
        let Some(type_args) = self.type_args(inf, &def.params, &def.name, span) else {
            return bad();
        };
        let ty = Ty::Struct(sid, type_args);
        self.check_new_value(&ty, boxed, span);
        let ops = ops.into_iter().flatten().collect();
        (self.temp(out, ty.clone(), Rvalue::Struct(ops), span), ty)
    }

    /// Lowers an expression to a place without reading it. A name, field or
    /// element of a variable gives a real place; anything else is evaluated
    /// into a temporary. With `pin_indices`, index values are copied so that
    /// code evaluated before the place is used cannot change them.
    fn lower_place(
        &mut self,
        e: &Expr,
        pin_indices: bool,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        let pi = self.place_steps(e, pin_indices, out)?;
        if self.check_unlocked(&pi, e.span) {
            Some(pi)
        } else {
            None
        }
    }

    /// Reports an error if an enclosing `for mut` loop or `match mut` arm has the place borrowed.
    fn check_unlocked(&mut self, pi: &PlaceInfo, span: Span) -> bool {
        if let Some((_, name)) = &pi.var
            && let Some((_, by)) = self.locked.iter().find(|(l, _)| overlaps(l, &pi.path))
        {
            let msg = format!("`{name}` cannot be used here: the enclosing {by} is changing it");
            self.err(span, msg);
            return false;
        }
        true
    }

    fn place_steps(
        &mut self,
        e: &Expr,
        pin_indices: bool,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        let g = self.g;
        match &e.kind {
            ExprKind::Name(n) => {
                let Some(local) = self.lookup(n) else {
                    if let Some(id) = g.find(&g.global_ids, e.span, n) {
                        return self.global_place(id, e.span, out);
                    }
                    if g.find(&g.const_ids, e.span, n).is_some() {
                        let (op, ty) = self.const_operand(n, e.span);
                        let mut pi = self.temp_place(op, ty, e.span, out)?;
                        pi.var = Some((VarKind::Const, n.clone()));
                        return Some(pi);
                    }
                    let is_type = g
                        .keys(e.span, n)
                        .iter()
                        .any(|(k, _)| g.types.contains_key(k))
                        || Ty::primitive(n).is_some()
                        || self.type_params.contains(n);
                    let msg = if is_type {
                        format!("`{n}` is a type, not a value")
                    } else if g.scope(e.span).imports.contains_key(n.as_str()) {
                        format!(
                            "`{n}` is a package, not a value; write `{n}.name` for one of its names"
                        )
                    } else if g.pkgs.paths[g.pkgs.std_base..].contains(n) {
                        format!(
                            "unknown variable `{n}`; to use the standard library's package, write `import \"{n}\"` at the top of the file"
                        )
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
                    place: Place {
                        local,
                        proj: Vec::new(),
                    },
                    ty,
                    var: self.vars[local].map(|kind| (kind, n.clone())),
                    path: Path {
                        root: local,
                        steps: Vec::new(),
                    },
                    string_byte: false,
                    shared: false,
                    packed: false,
                })
            }
            ExprKind::Field(base, field) => {
                if let Some(eid) = self.enum_named(base) {
                    let (op, ty) = self.variant(eid, field, &[], None, e.span, out);
                    return self.temp_place(op, ty, e.span, out);
                }
                let mut pi = self.place_steps(base, pin_indices, out)?;
                unbox(&mut pi);
                if let Ty::Ptr(inner) = pi.ty.clone() {
                    if field.name != "value" {
                        let msg = format!(
                            "a `ptr` has no field `{0}`; the value it points at is `.value`, as in `p.value.{0}`",
                            field.name
                        );
                        self.err(field.span, msg);
                        return None;
                    }
                    let mut pi = self.through_ptr(pi, &inner, e.span, out)?;
                    pi.place.proj.push(Proj::Deref);
                    pi.ty = (*inner).clone();
                    return Some(pi);
                }
                match &pi.ty {
                    Ty::Shared(inner) if field.name == "value" => {
                        // The handle is copied here, which keeps the box
                        // alive for as long as the place is in use, whatever
                        // happens to the variable. The place starts again
                        // from the copy: it can be written whatever the
                        // variable is, and no static borrow reaches it.
                        if !self.check_unlocked(&pi, e.span) {
                            return None;
                        }
                        let inner = (**inner).clone();
                        let name = pi.var.map_or("value".to_string(), |(_, name)| name);
                        let handle = self.new_local(None, pi.ty, None);
                        let read = Rvalue::Read(pi.place);
                        self.push(out, e.span, ir::StmtKind::Let(handle, read));
                        Some(PlaceInfo {
                            place: Place {
                                local: handle,
                                proj: vec![Proj::Deref],
                            },
                            ty: inner,
                            var: Some((VarKind::Var, name)),
                            path: Path {
                                root: handle,
                                steps: Vec::new(),
                            },
                            string_byte: false,
                            shared: true,
                            packed: false,
                        })
                    }
                    Ty::Shared(_) | Ty::Weak(_) => {
                        let msg = if matches!(pi.ty, Ty::Shared(_)) {
                            format!(
                                "a `Shared` has no field `{0}`; its value is `.value`, as in `s.value.{0}`",
                                field.name
                            )
                        } else {
                            format!(
                                "a `Weak` has no field `{}`; `upgrade` gives its `Shared`, if the value still exists",
                                field.name
                            )
                        };
                        self.err(field.span, msg);
                        None
                    }
                    Ty::Struct(sid, args) => {
                        let def = &g.tt.structs[*sid];
                        let Some(idx) = def.fields.iter().position(|(n, _)| *n == field.name)
                        else {
                            let msg =
                                format!("struct `{}` has no field `{}`", def.name, field.name);
                            self.err(field.span, msg);
                            return None;
                        };
                        if def.pkg != g.pkg_at(field.span)
                            && def.pkg != PRELUDE_PKG
                            && !def.field_pubs[idx]
                        {
                            let msg = format!(
                                "field `{}` of `{}` is not `pub`, so only package `{}` can use it",
                                field.name, def.name, g.pkgs.names[def.pkg]
                            );
                            self.err(field.span, msg);
                        }
                        let field_ty = def.fields[idx].1.subst(args);
                        pi.packed |= def.packed;
                        pi.place.proj.push(Proj::Field(idx));
                        pi.path.steps.push(Step::Field(idx));
                        pi.ty = field_ty;
                        unbox(&mut pi);
                        Some(pi)
                    }
                    // A length is an `i64`, like an integer literal with no
                    // other type, so the two mix without conversions.
                    Ty::Array(_, len) if field.name == "len" => {
                        let len = Operand::Int(*len as i128, IntTy::I64);
                        self.temp_place(len, Ty::Int(IntTy::I64), e.span, out)
                    }
                    Ty::Vec(_) | Ty::Str | Ty::Map(..) if field.name == "len" => {
                        // The length is read here, so the borrow check cannot
                        // be left to the caller, which only sees the result.
                        if !self.check_unlocked(&pi, e.span) {
                            return None;
                        }
                        let len_ty = Ty::Int(IntTy::I64);
                        let len = self.temp(out, len_ty.clone(), Rvalue::Len(pi.place), e.span);
                        self.temp_place(len, len_ty, e.span, out)
                    }
                    other => {
                        let msg =
                            format!("type `{}` has no field `{}`", self.name(other), field.name);
                        self.err(field.span, msg);
                        None
                    }
                }
            }
            ExprKind::Index(base, index, fallback) => {
                let mut pi = self.place_steps(base, pin_indices, out)?;
                unbox(&mut pi);
                if let Ty::Ptr(inner) = pi.ty.clone()
                    && fallback.is_none()
                {
                    let mut pi = self.through_ptr(pi, &inner, e.span, out)?;
                    let (op, ity) = self.expr(index, None, out);
                    if !matches!(ity, Ty::Int(_) | Ty::Error) {
                        let msg =
                            format!("an index must be an integer, found `{}`", self.name(&ity));
                        self.err(index.span, msg);
                        return None;
                    }
                    let op = self.pin(op, &ity, pin_indices, index.span, out);
                    pi.place.proj.push(Proj::Index(op));
                    pi.ty = (*inner).clone();
                    return Some(pi);
                }
                if let Ty::Map(key_ty, value_ty) = &pi.ty {
                    let (key_ty, value_ty) = ((**key_ty).clone(), (**value_ty).clone());
                    let (key, got) = self.expr(index, Some(&key_ty), out);
                    self.expect(&got, &key_ty, index.span);
                    let ok = got == key_ty && self.map_key(&key_ty, index.span);
                    // The fallback is evaluated whether or not the key is there.
                    let proj = match fallback {
                        Some(fallback) => {
                            let key = self.pin(
                                key,
                                &key_ty,
                                pin_indices || has_call(fallback),
                                index.span,
                                out,
                            );
                            let (value, got) = self.expr(fallback, Some(&value_ty), out);
                            self.expect(&got, &value_ty, fallback.span);
                            if got != value_ty {
                                return None;
                            }
                            Proj::KeyOr(
                                key,
                                self.pin(value, &value_ty, pin_indices, fallback.span, out),
                            )
                        }
                        None => Proj::Key(self.pin(key, &key_ty, pin_indices, index.span, out)),
                    };
                    if !ok {
                        return None;
                    }
                    pi.place.proj.push(proj);
                    pi.path.steps.push(Step::Index);
                    pi.ty = value_ty;
                    return Some(pi);
                }
                if let Some(fallback) = fallback {
                    let msg = format!(
                        "`else` in an index gives the value for a missing `Map` key, but this is a `{}`",
                        self.name(&pi.ty)
                    );
                    self.err(fallback.span, msg);
                    return None;
                }
                let elem = match &pi.ty {
                    Ty::Array(elem, _) | Ty::Vec(elem) => (**elem).clone(),
                    Ty::Str => Ty::Int(IntTy::U8),
                    other => {
                        let msg = format!("cannot index a value of type `{}`", self.name(other));
                        self.err(base.span, msg);
                        return None;
                    }
                };
                pi.string_byte = pi.ty == Ty::Str;
                // Any integer type can index; a negative index is out of bounds.
                let (op, ity) = self.expr(index, None, out);
                if !matches!(ity, Ty::Int(_) | Ty::Error) {
                    let msg = format!(
                        "an array index must be an integer, found `{}`",
                        self.name(&ity)
                    );
                    self.err(index.span, msg);
                    return None;
                }
                let op = self.pin(op, &ity, pin_indices, index.span, out);
                pi.place.proj.push(Proj::Index(op));
                pi.path.steps.push(Step::Index);
                pi.ty = elem;
                Some(pi)
            }
            _ => {
                let (op, ty) = self.expr(e, None, out);
                self.temp_place(op, ty, e.span, out)
            }
        }
    }

    /// The place of a global. Like the value of a `Shared`, it is rooted in
    /// a temporary that holds a handle to its box, and what the static rules
    /// say about a variable is checked when the program runs instead: a
    /// function can reach a global without being passed it.
    fn global_place(
        &mut self,
        id: ir::GlobalId,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
        let def = &self.g.globals[id];
        if def.ty == Ty::Error {
            return None;
        }
        let handle = self.new_local(None, Ty::Shared(Rc::new(def.ty.clone())), None);
        self.push(out, span, ir::StmtKind::Let(handle, Rvalue::Global(id)));
        Some(PlaceInfo {
            place: Place {
                local: handle,
                proj: vec![Proj::Deref],
            },
            ty: def.ty.clone(),
            var: Some((VarKind::Var, def.name.clone())),
            path: Path {
                root: handle,
                steps: Vec::new(),
            },
            string_byte: false,
            shared: true,
            packed: false,
        })
    }

    /// Wraps a value as a place rooted in a temporary.
    fn temp_place(
        &mut self,
        op: Operand,
        ty: Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<PlaceInfo> {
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
            place: Place {
                local,
                proj: Vec::new(),
            },
            ty,
            var: None,
            path: Path {
                root: local,
                steps: Vec::new(),
            },
            string_byte: false,
            shared: false,
            packed: false,
        })
    }
}
