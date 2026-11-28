//! The outline of a file: its declarations and their members, from the
//! file's syntax alone, so it works while the program has errors.

use lsp_types::{DocumentSymbol, SymbolKind};
use pithy::ast::Item;
use pithy::diag::Span;
use pithy::{lexer, parser};

use crate::convert::{self, Encoding};

pub fn symbols(text: &str, enc: Encoding) -> Vec<DocumentSymbol> {
  // A file that does not lex has no outline; one that does not parse has
  // the declarations the parser got through.
  let Ok(tokens) = lexer::lex(text) else {
    return Vec::new();
  };
  let (module, _) = parser::parse(tokens);
  let sym = |name: &str, kind, whole: Span, at: Span, children: Vec<DocumentSymbol>| {
    #[allow(deprecated)]
    DocumentSymbol {
      name: name.to_string(),
      detail: None,
      kind,
      tags: None,
      deprecated: None,
      range: convert::range(text, whole.start, whole.end.max(at.end), enc),
      selection_range: convert::range(text, at.start, at.end, enc),
      children: (!children.is_empty()).then_some(children),
    }
  };
  let mut out = Vec::new();
  for (item, &whole) in module.items.iter().zip(&module.spans) {
    let s = match item {
      Item::Struct(s) => {
        let fields = s
          .fields
          .iter()
          .zip(&s.field_spans)
          .map(|((name, _), &span)| sym(&name.name, SymbolKind::FIELD, span, name.span, vec![]))
          .collect();
        sym(&s.name.name, SymbolKind::STRUCT, whole, s.name.span, fields)
      }
      Item::Enum(e) => {
        let variants = e
          .variants
          .iter()
          .map(|v| {
            let span = v
              .payload
              .last()
              .map_or(v.name.span, |t| v.name.span.to(t.span()));
            sym(
              &v.name.name,
              SymbolKind::ENUM_MEMBER,
              span,
              v.name.span,
              vec![],
            )
          })
          .collect();
        sym(&e.name.name, SymbolKind::ENUM, whole, e.name.span, variants)
      }
      Item::Func(f) => sym(
        &f.name.name,
        SymbolKind::FUNCTION,
        whole,
        f.name.span,
        vec![],
      ),
      Item::Trait(t) => {
        let funcs = t
          .funcs
          .iter()
          .map(|f| {
            sym(
              &f.name.name,
              SymbolKind::METHOD,
              f.name.span,
              f.name.span,
              vec![],
            )
          })
          .collect();
        sym(
          &t.name.name,
          SymbolKind::INTERFACE,
          whole,
          t.name.span,
          funcs,
        )
      }
      Item::Global(g) => sym(
        &g.name.name,
        SymbolKind::VARIABLE,
        whole,
        g.name.span,
        vec![],
      ),
      Item::Const(c) => sym(
        &c.name.name,
        SymbolKind::CONSTANT,
        whole,
        c.name.span,
        vec![],
      ),
      Item::ExternType(name, _) => sym(&name.name, SymbolKind::STRUCT, whole, name.span, vec![]),
      Item::Check(_) | Item::Import(_) => continue,
    };
    out.push(s);
  }
  out
}
