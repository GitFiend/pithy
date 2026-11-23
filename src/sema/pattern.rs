//! Patterns: checking one against the type of the value it matches, the
//! tests that decide whether it matches, the variables it binds, and
//! whether the arms of a `match` cover every value and can each be reached.
//!
//! The coverage check is the usefulness algorithm of Maranget's "Warnings
//! for pattern matching": an arm can be reached if some value matches it and
//! no arm before it, and a `match` covers every value if a `_` after its last
//! arm could not be reached.

use super::*;

/// A pattern checked against its type.
#[derive(Clone)]
pub(super) enum Pat {
    /// `_`, or a name that binds the value.
    Any(Option<Ident>),
    /// A variant of the enum that is the type, with a pattern for each value
    /// it holds.
    Variant(usize, Vec<Pat>),
    Lit(Lit),
    Or(Vec<Pat>),
    /// A pattern with an error, already reported. It binds its names with
    /// the error type, so that the arm's body reports nothing more, and the
    /// coverage check leaves it out.
    Err(Vec<Ident>),
}

/// The value of a literal pattern.
#[derive(Clone, PartialEq)]
pub(super) enum Lit {
    Int(i128),
    Bool(bool),
    Str(String),
}

/// What the head of a pattern tests: a variant, or one literal value.
#[derive(Clone, PartialEq)]
enum Ctor {
    Variant(usize),
    Lit(Lit),
}

impl Pat {
    fn ctor(&self) -> Option<Ctor> {
        match self {
            Pat::Variant(idx, _) => Some(Ctor::Variant(*idx)),
            Pat::Lit(l) => Some(Ctor::Lit(l.clone())),
            _ => None,
        }
    }

    /// Whether it matches every value without a test.
    pub(super) fn irrefutable(&self) -> bool {
        match self {
            Pat::Any(_) => true,
            Pat::Or(alts) => alts.iter().any(Pat::irrefutable),
            _ => false,
        }
    }

    /// Whether it binds a name.
    pub(super) fn binds(&self) -> bool {
        match self {
            Pat::Any(name) => name.is_some(),
            Pat::Variant(_, args) => args.iter().any(Pat::binds),
            Pat::Err(names) => !names.is_empty(),
            Pat::Lit(_) | Pat::Or(_) => false,
        }
    }

    /// A variant whose values are all bound to names or `_`, as a `switch`
    /// on the tag can match: its index and the names.
    pub(super) fn flat(&self) -> Option<(usize, Vec<Option<Ident>>)> {
        let Pat::Variant(idx, args) = self else {
            return None;
        };
        let names = args
            .iter()
            .map(|a| match a {
                Pat::Any(name) => Some(name.clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        Some((*idx, names))
    }
}

/// The names a pattern binds, read from its syntax: for a pattern with an
/// error, whose names are bound with the error type. At the top of an arm, a
/// name that is not a constant was meant to bind, as it would in Rust.
fn names_in(p: &Pattern, out: &mut Vec<Ident>) {
    match &p.kind {
        PatKind::Bind(name) if !out.iter().any(|n| n.name == name.name) => out.push(name.clone()),
        PatKind::Bind(_) => {}
        PatKind::Variant { args, .. } => args.iter().for_each(|a| names_in(a, out)),
        PatKind::Or(alts) => alts.iter().for_each(|a| names_in(a, out)),
        PatKind::Literal(Expr {
            kind: ExprKind::Name(n),
            span,
        }) if !n.contains('.') => out.push(Ident {
            name: n.clone(),
            span: *span,
        }),
        _ => {}
    }
}

/// The type of a value a variant holds, as the program sees it, and the
/// place of the value given the place of the enum.
fn payload(g: &Globals, place: &Place, ty: &Ty, idx: usize, field: usize) -> (Place, Ty) {
    let Ty::Enum(eid, args) = ty else {
        unreachable!("a variant pattern on a value that is not an enum")
    };
    let mut place = place.clone();
    place.proj.push(Proj::Payload {
        variant: idx,
        field,
    });
    let ty = match g.tt.enums[*eid].variants[idx].payload[field].subst(args) {
        Ty::Rc(inner) => {
            place.proj.push(Proj::Deref);
            (*inner).clone()
        }
        ty => ty,
    };
    (place, ty)
}

impl<'a> FnCx<'a> {
    /// Checks a pattern against the type of the value it matches. A name it
    /// binds is added to `names`, which a name may not be in twice.
    pub(super) fn check_pattern(&mut self, p: &Pattern, ty: &Ty) -> Pat {
        let before = self.diags.len();
        let mut names = Vec::new();
        let pat = self.check_pat(p, ty, &mut names);
        if self.diags.len() > before || *ty == Ty::Error {
            let mut names = Vec::new();
            names_in(p, &mut names);
            return Pat::Err(names);
        }
        pat
    }

    fn check_pat(&mut self, p: &Pattern, ty: &Ty, names: &mut Vec<Ident>) -> Pat {
        match &p.kind {
            PatKind::Wildcard => Pat::Any(None),
            PatKind::Bind(name) => {
                if !self.visible(&name.name)
                    && self
                        .g
                        .find(&self.g.const_ids, name.span, &name.name)
                        .is_some()
                {
                    let msg = format!(
                        "`{n}` is a constant, but inside a variant's parentheses a name binds a new variable. To compare with the constant, use a guard: `if x == {n}`",
                        n = name.name
                    );
                    self.err(name.span, msg);
                } else if names.iter().any(|n| n.name == name.name) {
                    let msg = format!("`{}` is bound twice in this pattern", name.name);
                    self.err(name.span, msg);
                }
                names.push(name.clone());
                Pat::Any(Some(name.clone()))
            }
            PatKind::Variant {
                enum_name,
                variant,
                args,
            } => {
                let eid = match ty {
                    Ty::Enum(eid, _) => *eid,
                    Ty::Error => return Pat::Any(None),
                    other => {
                        let name = self.name(other);
                        let msg = format!(
                            "this pattern is for an enum, but the value is {} `{name}`",
                            article(&name)
                        );
                        self.err(p.span, msg);
                        return Pat::Any(None);
                    }
                };
                let g = self.g;
                let def = &g.tt.enums[eid];
                let named = g.find(&g.types, enum_name.span, &enum_name.name);
                if !matches!(named, Some(TypeDef::Enum(id)) if id == eid) {
                    let msg = format!(
                        "this pattern is for `{}`, but the value is {} `{}`",
                        enum_name.name,
                        article(&def.name),
                        def.name
                    );
                    self.err(enum_name.span, msg);
                    return Pat::Any(None);
                }
                let Some(idx) = def.variants.iter().position(|v| v.name == variant.name) else {
                    self.err(
                        variant.span,
                        format!("enum `{}` has no variant `{}`", def.name, variant.name),
                    );
                    return Pat::Any(None);
                };
                let arity = def.variants[idx].payload.len();
                if args.len() != arity {
                    let msg = format!(
                        "`{}.{}` holds {} value(s), but the pattern has {}",
                        def.name,
                        variant.name,
                        arity,
                        args.len()
                    );
                    self.err(p.span, msg);
                    return Pat::Any(None);
                }
                let place = Place {
                    local: 0,
                    proj: Vec::new(),
                };
                let args = args
                    .iter()
                    .enumerate()
                    .map(|(field, a)| {
                        let (_, sub) = payload(g, &place, ty, idx, field);
                        self.check_pat(a, &sub, names)
                    })
                    .collect();
                Pat::Variant(idx, args)
            }
            PatKind::Literal(e) => match self.literal_pattern(e, ty) {
                Some(lit) => Pat::Lit(lit),
                None => Pat::Any(None),
            },
            PatKind::Or(alts) => {
                let mut pats = Vec::new();
                let mut bound = false;
                for alt in alts {
                    let mut alt_names = Vec::new();
                    pats.push(self.check_pat(alt, ty, &mut alt_names));
                    bound |= !alt_names.is_empty();
                }
                if bound {
                    self.err(
                        p.span,
                        "a pattern with `|` cannot bind names; give each alternative an arm of its own",
                    );
                }
                Pat::Or(pats)
            }
        }
    }

    /// A literal or a constant, checked against the type of the value.
    fn literal_pattern(&mut self, e: &Expr, ty: &Ty) -> Option<Lit> {
        let shape_ok = match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Name(_) => true,
            ExprKind::Unary(UnOp::Neg, inner) => {
                matches!(inner.kind, ExprKind::Int(_) | ExprKind::Float(_))
            }
            _ => false,
        };
        if !shape_ok {
            self.err(
                e.span,
                "a pattern is a literal, a constant, `_` or an enum variant",
            );
            return None;
        }
        // A name alone is a constant. It never binds, as it would in Rust,
        // where a misspelt constant becomes an arm that matches everything.
        if let ExprKind::Name(n) = &e.kind
            && (self.visible(n) || self.g.find(&self.g.const_ids, e.span, n).is_none())
        {
            let what = if self.visible(n) {
                "a variable"
            } else {
                "not a constant"
            };
            self.err(
                e.span,
                format!(
                    "`{n}` is {what}; a name alone in a pattern is a `const` to compare with, and does not bind a new variable. To match any other value, write `_` and use the value being matched"
                ),
            );
            return None;
        }
        match ty {
            Ty::Int(_) | Ty::Bool | Ty::Str => {}
            Ty::Error => return None,
            Ty::Float(_) => {
                self.err(
                    e.span,
                    "a float cannot be matched against a literal, since `NaN` equals nothing; compare it with `<` and `==`",
                );
                return None;
            }
            other => {
                let msg = format!(
                    "a literal pattern needs an integer, a `bool` or a `String`, found `{}`",
                    self.name(other)
                );
                self.err(e.span, msg);
                return None;
            }
        }
        if let ExprKind::Str(text) = &e.kind {
            if *ty != Ty::Str {
                self.expect(&Ty::Str, ty, e.span);
                return None;
            }
            return Some(Lit::Str(text.clone()));
        }
        // Numbers, `true`, `false` and constants are values with no code.
        let mut none = Vec::new();
        let (op, got) = self.expr(e, Some(ty), &mut none);
        if got != *ty {
            self.expect(&got, ty, e.span);
            return None;
        }
        match op {
            Operand::Int(v, _) => Some(Lit::Int(v)),
            Operand::Bool(b) => Some(Lit::Bool(b)),
            _ => None,
        }
    }

    /// Adds the tests of a pattern on the value at `place`, and gives the
    /// local that holds whether it matched, or `None` if it always does. A
    /// variant's values are tested only once its tag has matched.
    pub(super) fn pattern_test(
        &mut self,
        p: &Pat,
        place: &Place,
        ty: &Ty,
        span: Span,
        out: &mut Vec<ir::Stmt>,
    ) -> Option<LocalId> {
        match p {
            Pat::Any(_) | Pat::Err(_) => None,
            Pat::Lit(lit) => {
                let value = self.temp(out, ty.clone(), Rvalue::Read(place.clone()), span);
                let want = match (lit, ty) {
                    (Lit::Int(v), Ty::Int(t)) => Operand::Int(*v, *t),
                    (Lit::Bool(b), _) => Operand::Bool(*b),
                    (Lit::Str(text), _) => self.temp(out, Ty::Str, Rvalue::Str(text.clone()), span),
                    (Lit::Int(_), _) => {
                        unreachable!("an integer pattern on a value that is not one")
                    }
                };
                let (hit, _) = self.bin_result(BinOp::Eq, value, ty, want, ty, span, out);
                let r = self.new_local(None, Ty::Bool, None);
                self.push(out, span, ir::StmtKind::Let(r, Rvalue::Use(hit)));
                Some(r)
            }
            Pat::Variant(idx, args) => {
                let tag_ty = Ty::Int(IntTy::U32);
                let tag = self.temp(out, tag_ty.clone(), Rvalue::Tag(place.clone()), span);
                let want = Operand::Int(*idx as i128, IntTy::U32);
                let same = self.temp(
                    out,
                    Ty::Bool,
                    Rvalue::Bin(BinOp::Eq, tag, want, tag_ty),
                    span,
                );
                let r = self.new_local(None, Ty::Bool, None);
                self.push(out, span, ir::StmtKind::Let(r, Rvalue::Use(same)));
                for (field, arg) in args.iter().enumerate() {
                    let (sub, sub_ty) = payload(self.g, place, ty, *idx, field);
                    let mut inner = Vec::new();
                    if let Some(hit) = self.pattern_test(arg, &sub, &sub_ty, span, &mut inner) {
                        let target = Place {
                            local: r,
                            proj: Vec::new(),
                        };
                        self.push(
                            &mut inner,
                            span,
                            ir::StmtKind::Assign(target, Operand::Local(hit)),
                        );
                        self.push(
                            out,
                            span,
                            ir::StmtKind::If(Operand::Local(r), inner, Vec::new()),
                        );
                    }
                }
                Some(r)
            }
            Pat::Or(alts) => {
                if p.irrefutable() {
                    return None;
                }
                let mut result: Option<LocalId> = None;
                for alt in alts {
                    match result {
                        None => result = self.pattern_test(alt, place, ty, span, out),
                        Some(r) => {
                            // Tried only if no alternative before it matched.
                            let mut inner = Vec::new();
                            let hit = self.pattern_test(alt, place, ty, span, &mut inner)?;
                            let target = Place {
                                local: r,
                                proj: Vec::new(),
                            };
                            self.push(
                                &mut inner,
                                span,
                                ir::StmtKind::Assign(target, Operand::Local(hit)),
                            );
                            self.push(
                                out,
                                span,
                                ir::StmtKind::If(Operand::Local(r), Vec::new(), inner),
                            );
                        }
                    }
                }
                result
            }
        }
    }

    /// Declares the names a pattern binds, in the current scope, as copies
    /// of the values at their places, or as the values themselves when
    /// `kind` is by reference.
    pub(super) fn pattern_bind(
        &mut self,
        p: &Pat,
        place: &Place,
        ty: &Ty,
        kind: VarKind,
        out: &mut Vec<ir::Stmt>,
    ) {
        match p {
            Pat::Any(Some(name)) => {
                let id = self.declare(name, ty.clone(), kind);
                let stmt = if kind.by_ref() {
                    ir::StmtKind::Borrow(id, place.clone())
                } else {
                    ir::StmtKind::Let(id, Rvalue::Read(place.clone()))
                };
                self.push(out, name.span, stmt);
            }
            Pat::Variant(idx, args) => {
                for (field, arg) in args.iter().enumerate() {
                    let (sub, sub_ty) = payload(self.g, place, ty, *idx, field);
                    self.pattern_bind(arg, &sub, &sub_ty, kind, out);
                }
            }
            Pat::Err(names) => {
                for name in names {
                    self.declare(name, Ty::Error, kind);
                }
            }
            Pat::Any(None) | Pat::Lit(_) | Pat::Or(_) => {}
        }
    }

    /// Reports each arm that no value can reach, and, unless `partial`, a
    /// `match` that some value matches no arm of. `arms` holds each arm's
    /// pattern, its syntax, and whether it has a guard.
    pub(super) fn check_coverage(
        &mut self,
        arms: &[(Pat, &Pattern, bool)],
        ty: &Ty,
        partial: bool,
        span: Span,
    ) {
        if *ty == Ty::Error {
            return;
        }
        let tys = [ty.clone()];
        // The rows of the arms before, without guards or errors.
        let mut rows: Vec<Vec<Pat>> = Vec::new();
        let mut after_wildcard = false;
        let mut has_err = false;
        for (pat, syntax, guarded) in arms {
            if let Pat::Err(_) = pat {
                has_err = true;
                continue;
            }
            if !self.useful(&rows, std::slice::from_ref(pat), &tys) {
                let msg = if after_wildcard {
                    "this arm is unreachable: it follows a `_` arm"
                } else {
                    "this arm is unreachable: the arms before it match every value it does"
                };
                self.err(syntax.span, msg);
            } else {
                // Each alternative of each `|`, at any depth, must match
                // something that the arms before, and the alternatives before
                // it, do not.
                let mut ors = Vec::new();
                or_spans(syntax, &mut ors);
                for (j, spans) in ors.iter().enumerate() {
                    for (k, span) in spans.iter().enumerate() {
                        let mut seen = rows.clone();
                        if k > 0 {
                            seen.push(vec![replace_or(pat, &mut 0, j, &|alts| {
                                Pat::Or(alts[..k].to_vec())
                            })]);
                        }
                        let alone = replace_or(pat, &mut 0, j, &|alts| alts[k].clone());
                        if !self.useful(&seen, &[alone], &tys) {
                            self.err(
                                *span,
                                "this pattern is unreachable: the value is already matched",
                            );
                        }
                    }
                }
            }
            if !guarded {
                after_wildcard |= matches!(pat, Pat::Any(_));
                rows.push(vec![pat.clone()]);
            }
        }
        if partial || has_err {
            return;
        }
        let missing = self.missing(&rows, &tys);
        if missing.is_empty() {
            return;
        }
        let msg = match (&missing[..], ty) {
            ([only], Ty::Int(_) | Ty::Str) if only[0] == "_" => {
                let name = self.name(ty);
                format!(
                    "`match` on {} `{name}` needs a `_` arm for the values no pattern names",
                    article(&name)
                )
            }
            _ => {
                let list: Vec<String> = missing.iter().map(|w| format!("`{}`", w[0])).collect();
                format!("`match` does not cover {}", list.join(", "))
            }
        };
        self.err(span, msg);
    }

    /// Every constructor of a type, when it has a known number of them.
    fn all_ctors(&self, ty: &Ty) -> Option<Vec<Ctor>> {
        match ty {
            Ty::Enum(eid, _) => Some(
                (0..self.g.tt.enums[*eid].variants.len())
                    .map(Ctor::Variant)
                    .collect(),
            ),
            Ty::Bool => Some(vec![
                Ctor::Lit(Lit::Bool(false)),
                Ctor::Lit(Lit::Bool(true)),
            ]),
            _ => None,
        }
    }

    /// The types of the values a constructor holds.
    fn ctor_tys(&self, ty: &Ty, c: &Ctor) -> Vec<Ty> {
        match c {
            Ctor::Variant(idx) => {
                let place = Place {
                    local: 0,
                    proj: Vec::new(),
                };
                let Ty::Enum(eid, _) = ty else {
                    return Vec::new();
                };
                let n = self.g.tt.enums[*eid].variants[*idx].payload.len();
                (0..n)
                    .map(|f| payload(self.g, &place, ty, *idx, f).1)
                    .collect()
            }
            Ctor::Lit(_) => Vec::new(),
        }
    }

    /// Whether a row of patterns matches some values that none of `rows`
    /// does. Each row has a pattern for each of `tys`.
    fn useful(&self, rows: &[Vec<Pat>], row: &[Pat], tys: &[Ty]) -> bool {
        let Some((head, rest)) = row.split_first() else {
            return rows.is_empty();
        };
        let rows = expand(rows);
        match head {
            Pat::Or(alts) => alts.iter().any(|alt| {
                let mut r = vec![alt.clone()];
                r.extend_from_slice(rest);
                self.useful(&rows, &r, tys)
            }),
            Pat::Any(_) | Pat::Err(_) => {
                let used = heads(&rows);
                match self.all_ctors(&tys[0]) {
                    Some(all) if all.iter().all(|c| used.contains(c)) => all.iter().any(|c| {
                        let subs = self.ctor_tys(&tys[0], c);
                        let mut r = vec![Pat::Any(None); subs.len()];
                        r.extend_from_slice(rest);
                        let mut t = subs.clone();
                        t.extend_from_slice(&tys[1..]);
                        self.useful(&specialize(&rows, c, subs.len()), &r, &t)
                    }),
                    _ => self.useful(&default_rows(&rows), rest, &tys[1..]),
                }
            }
            _ => {
                let c = head.ctor().unwrap();
                let subs = self.ctor_tys(&tys[0], &c);
                let mut r = match head {
                    Pat::Variant(_, args) => args.clone(),
                    _ => Vec::new(),
                };
                r.extend_from_slice(rest);
                let mut t = subs.clone();
                t.extend_from_slice(&tys[1..]);
                self.useful(&specialize(&rows, &c, subs.len()), &r, &t)
            }
        }
    }

    /// Up to three rows of values, written as patterns, that no row of
    /// `rows` matches.
    fn missing(&self, rows: &[Vec<Pat>], tys: &[Ty]) -> Vec<Vec<String>> {
        const MAX: usize = 3;
        let Some((ty, rest_tys)) = tys.split_first() else {
            return if rows.is_empty() {
                vec![Vec::new()]
            } else {
                Vec::new()
            };
        };
        let rows = expand(rows);
        let used = heads(&rows);
        let mut out = Vec::new();
        match self.all_ctors(ty) {
            Some(all) if all.iter().all(|c| used.contains(c)) => {
                for c in &all {
                    let subs = self.ctor_tys(ty, c);
                    let n = subs.len();
                    let mut t = subs;
                    t.extend_from_slice(rest_tys);
                    for w in self.missing(&specialize(&rows, c, n), &t) {
                        let mut row = vec![self.show_ctor(ty, c, &w[..n])];
                        row.extend_from_slice(&w[n..]);
                        out.push(row);
                        if out.len() == MAX {
                            return out;
                        }
                    }
                }
            }
            all => {
                let rest = self.missing(&default_rows(&rows), rest_tys);
                if rest.is_empty() {
                    return out;
                }
                // The constructors no row names, or `_` for all of them.
                let heads: Vec<String> = match all {
                    Some(all) if !used.is_empty() => all
                        .iter()
                        .filter(|c| !used.contains(c))
                        .map(|c| {
                            let n = self.ctor_tys(ty, c).len();
                            self.show_ctor(ty, c, &vec!["_".to_string(); n])
                        })
                        .collect(),
                    _ => vec!["_".to_string()],
                };
                for head in heads {
                    for w in &rest {
                        let mut row = vec![head.clone()];
                        row.extend_from_slice(w);
                        out.push(row);
                        if out.len() == MAX {
                            return out;
                        }
                    }
                }
            }
        }
        out
    }

    /// A constructor with patterns for its values, as the program writes it,
    /// so that it can be pasted in as an arm.
    fn show_ctor(&self, ty: &Ty, c: &Ctor, args: &[String]) -> String {
        match c {
            Ctor::Variant(idx) => {
                let Ty::Enum(eid, _) = ty else {
                    return "_".to_string();
                };
                let def = &self.g.tt.enums[*eid];
                let name = format!("{}.{}", def.name, def.variants[*idx].name);
                if args.is_empty() {
                    name
                } else {
                    format!("{name}({})", args.join(", "))
                }
            }
            Ctor::Lit(Lit::Int(v)) => v.to_string(),
            Ctor::Lit(Lit::Bool(b)) => b.to_string(),
            Ctor::Lit(Lit::Str(s)) => format!("{s:?}"),
        }
    }
}

/// The spans of the alternatives of each `|` in a pattern, in the order a
/// walk from the left meets them.
fn or_spans(p: &Pattern, out: &mut Vec<Vec<Span>>) {
    match &p.kind {
        PatKind::Or(alts) => {
            out.push(alts.iter().map(|a| a.span).collect());
            alts.iter().for_each(|a| or_spans(a, out));
        }
        PatKind::Variant { args, .. } => args.iter().for_each(|a| or_spans(a, out)),
        _ => {}
    }
}

/// The pattern with its `j`th `|`, counting as `or_spans` does, replaced by
/// what `with` makes of its alternatives.
fn replace_or(p: &Pat, n: &mut usize, j: usize, with: &dyn Fn(&[Pat]) -> Pat) -> Pat {
    match p {
        Pat::Or(alts) => {
            let here = *n;
            *n += 1;
            if here == j {
                // Count the `|`s inside, which are not replaced.
                let mut skip = 0;
                for a in alts {
                    replace_or(a, &mut skip, usize::MAX, with);
                }
                *n += skip;
                return with(alts);
            }
            Pat::Or(alts.iter().map(|a| replace_or(a, n, j, with)).collect())
        }
        Pat::Variant(idx, args) => Pat::Variant(
            *idx,
            args.iter().map(|a| replace_or(a, n, j, with)).collect(),
        ),
        other => other.clone(),
    }
}

/// The rows, with each that starts with `|` made one row per alternative.
fn expand(rows: &[Vec<Pat>]) -> Vec<Vec<Pat>> {
    let mut out = Vec::new();
    for row in rows {
        match row.first() {
            Some(Pat::Or(alts)) => {
                let split: Vec<Vec<Pat>> = alts
                    .iter()
                    .map(|alt| {
                        let mut r = vec![alt.clone()];
                        r.extend_from_slice(&row[1..]);
                        r
                    })
                    .collect();
                out.extend(expand(&split));
            }
            _ => out.push(row.clone()),
        }
    }
    out
}

/// The constructors at the heads of the rows.
fn heads(rows: &[Vec<Pat>]) -> Vec<Ctor> {
    let mut out = Vec::new();
    for c in rows.iter().filter_map(|r| r.first().and_then(Pat::ctor)) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The rows that match a value made with `c`, with the head replaced by the
/// patterns for its `arity` values.
fn specialize(rows: &[Vec<Pat>], c: &Ctor, arity: usize) -> Vec<Vec<Pat>> {
    let mut out = Vec::new();
    for row in rows {
        let (head, rest) = row.split_first().unwrap();
        let mut r = match head {
            Pat::Any(_) | Pat::Err(_) => vec![Pat::Any(None); arity],
            _ if head.ctor().as_ref() == Some(c) => match head {
                Pat::Variant(_, args) => args.clone(),
                _ => Vec::new(),
            },
            _ => continue,
        };
        r.extend_from_slice(rest);
        out.push(r);
    }
    out
}

/// The rows that match any value whose constructor no row names.
fn default_rows(rows: &[Vec<Pat>]) -> Vec<Vec<Pat>> {
    rows.iter()
        .filter(|r| matches!(r[0], Pat::Any(_) | Pat::Err(_)))
        .map(|r| r[1..].to_vec())
        .collect()
}

/// "a" or "an", for a type's name as it is read aloud: an `i64`, an `f32`,
/// a `u8`, a `String`.
pub(super) fn article(name: &str) -> &'static str {
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some('a' | 'e' | 'i' | 'o' | 'A' | 'E' | 'I' | 'O'), _) => "an",
        (Some('f'), Some('0'..='9')) => "an",
        _ => "a",
    }
}
