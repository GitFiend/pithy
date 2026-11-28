//! What each name written in a program refers to, for tools such as an
//! editor's language server: where the thing it names is declared, and the
//! type of a variable or field. The compiler itself does not use it, and
//! keeps it only when `check_names` asks.

use super::*;

/// What kind of thing a name refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameKind {
  /// A variable or parameter of a function.
  Local,
  Func,
  /// A struct, enum or `extern type`.
  Type,
  Trait,
  Field,
  Variant,
  Global,
  Const,
}

/// One name written in the program. A declaration is also one, whose span
/// is its own `def`.
#[derive(Clone, Debug)]
pub struct NameUse {
  pub span: Span,
  /// The name in the declaration it refers to.
  pub def: Span,
  pub kind: NameKind,
  /// The type of a variable, field or variant, as diagnostics show it.
  pub ty: Option<String>,
}

/// Where the declarations that names refer to are, while a program is
/// checked.
#[derive(Default)]
pub(super) struct Defs {
  /// The names written so far, or `None` when no one asked for them.
  pub(super) uses: Option<RefCell<Vec<NameUse>>>,
  /// The types, traits, globals and constants, by key.
  pub(super) keyed: HashMap<String, (Span, NameKind)>,
  /// Every function, by id. The compiler's own have an empty span.
  pub(super) funcs: Vec<Span>,
  /// The fields of each struct and the variants of each enum, by id.
  pub(super) fields: Vec<Vec<Span>>,
  pub(super) variants: Vec<Vec<Span>>,
}

impl Globals<'_> {
  /// Notes that the name at `span` refers to the declaration at `def`.
  pub(super) fn note(&self, span: Span, def: Span, kind: NameKind, ty: Option<&Ty>) {
    let Some(uses) = &self.defs.uses else { return };
    if def.end == 0 {
      return;
    }
    let ty = ty.filter(|t| !t.has_error()).map(|t| self.tt.name(t));
    uses.borrow_mut().push(NameUse {
      span,
      def,
      kind,
      ty,
    });
  }

  /// Notes a declaration: a name that refers to itself.
  pub(super) fn note_def(&self, name: &Ident, kind: NameKind, ty: Option<&Ty>) {
    self.note(name.span, name.span, kind, ty);
  }

  /// Notes the name at `span` as the type, trait, global or constant kept
  /// under `key`.
  pub(super) fn note_key(&self, span: Span, key: &str) {
    if self.defs.uses.is_some()
      && let Some(&(def, kind)) = self.defs.keyed.get(key)
    {
      self.note(span, def, kind, None);
    }
  }

  pub(super) fn note_func(&self, span: Span, id: ir::FuncId) {
    if let Some(&def) = self.defs.funcs.get(id) {
      self.note(span, def, NameKind::Func, None);
    }
  }
}

/// The names that were noted, each once: a name can be looked up more than
/// once on its way to a meaning, and the first is kept.
pub(super) fn take_names(defs: Defs) -> Vec<NameUse> {
  let mut uses = defs.uses.map(RefCell::into_inner).unwrap_or_default();
  let mut seen = HashSet::new();
  uses.retain(|u| seen.insert((u.span.start, u.span.end)));
  uses
}
