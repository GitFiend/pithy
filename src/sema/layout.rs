//! `@size_of(T)`, `@align_of(T)` and `@offset_of(T, field)`: the layout of
//! plain data as C sees it, worked out where it is written. Also
//! `@min_of(T)` and `@max_of(T)`, the range of an integer type.

use super::*;

impl<'a> FnCx<'a> {
  /// The size, alignment or field offset of a type, in bytes: a number
  /// known now. Like a literal, it has the integer type the context wants,
  /// and `i64` without one.
  pub(super) fn layout(
    &mut self,
    which: LayoutOf,
    texpr: &TypeExpr,
    fields: &[Ident],
    hint: Option<&Ty>,
    span: Span,
  ) -> (Operand, Ty) {
    let what = format!("`@{}`", which.name());
    if let LayoutOf::Min | LayoutOf::Max = which {
      return self.int_range(which, texpr, &what);
    }
    let Some((ty, layout)) = self.layout_type(texpr, &what) else {
      return bad();
    };
    let value = match which {
      LayoutOf::Size => layout.size,
      LayoutOf::Align => layout.align,
      LayoutOf::Offset => match self.field_offset(ty, fields) {
        Some(offset) => offset,
        None => return bad(),
      },
      LayoutOf::Min | LayoutOf::Max => unreachable!("an integer's range is not layout"),
    };
    let t = match hint {
      Some(Ty::Int(t)) => *t,
      _ => IntTy::I64,
    };
    if i128::from(value) > t.max() {
      self.err(
        span,
        format!(
          "{what} is {value} here, which does not fit in `{}`",
          t.name()
        ),
      );
    }
    (Operand::Int(i128::from(value), t), Ty::Int(t))
  }

  /// The least or greatest value of an integer type, of that type.
  fn int_range(&mut self, which: LayoutOf, texpr: &TypeExpr, what: &str) -> (Operand, Ty) {
    let ty = self.resolve(texpr);
    let Ty::Int(t) = ty else {
      if !ty.has_error() {
        let msg = format!(
          "{what} takes an integer type, and `{}` is not one",
          self.g.tt.name(&ty)
        );
        self.err(texpr.span(), msg);
      }
      return bad();
    };
    let value = if which == LayoutOf::Min {
      t.min()
    } else {
      t.max()
    };
    (Operand::Int(value, t), ty)
  }

  /// The type a layout is asked of, with its layout. `None` once an error
  /// is reported.
  fn layout_type(&mut self, texpr: &TypeExpr, what: &str) -> Option<(Ty, Layout)> {
    let g = self.g;
    if let TypeExpr::Name(id, args) = texpr
      && args.is_empty()
      && matches!(
        self.meaning(&id.name, id.span),
        Meaning::Local | Meaning::Global | Meaning::Const
      )
    {
      let msg = format!(
        "{what} takes a type, and `{}` is a value; write its type instead",
        id.name
      );
      self.err(id.span, msg);
      return None;
    }
    let ty = self.resolve(texpr);
    if ty.has_error() {
      return None;
    }
    if let Some(param) = find_param(&ty) {
      self.err(
        texpr.span(),
        format!(
          "{what} needs a type whose layout is known here, but `{param}` is a type parameter"
        ),
      );
      return None;
    }
    let Some(layout) = g.tt.layout(&ty) else {
      self.err(
        texpr.span(),
        format!(
          "{what} takes plain data, which C can see: a number, `bool`, `ptr`, or a struct or fixed array of these; the layout of a `{}` belongs to the compiler",
          g.tt.name(&ty)
        ),
      );
      return None;
    };
    Some((ty, layout))
  }

  /// The offset of a field of a type, or of a field of a field, from the
  /// start of the type. `None` once an error is reported.
  fn field_offset(&mut self, mut ty: Ty, path: &[Ident]) -> Option<u64> {
    let g = self.g;
    let mut offset = 0;
    for field in path {
      let (Ty::Struct(sid, args), Some((offsets, _))) = (&ty, g.tt.struct_layout(&ty)) else {
        let msg = format!(
          "`{}` is not a struct, so it has no field `{}`",
          g.tt.name(&ty),
          field.name
        );
        self.err(field.span, msg);
        return None;
      };
      let def = &g.tt.structs[*sid];
      let Some(idx) = def.fields.iter().position(|(n, _)| *n == field.name) else {
        let msg = format!("struct `{}` has no field `{}`", def.name, field.name);
        self.err(field.span, msg);
        return None;
      };
      self.check_field_pub(*sid, idx, field.span);
      let field_ty = def.fields[idx].1.subst(args);
      g.note(
        field.span,
        g.defs.fields[*sid][idx],
        NameKind::Field,
        Some(&field_ty),
      );
      offset += offsets[idx];
      ty = field_ty;
    }
    Some(offset)
  }
}

/// The name of a type parameter the type holds, if it holds one.
fn find_param(ty: &Ty) -> Option<Rc<str>> {
  match ty {
    Ty::Param(_, name) => Some(name.clone()),
    Ty::Array(elem, _) | Ty::Ptr(elem) => find_param(elem),
    Ty::Struct(_, args) => args.iter().find_map(find_param),
    _ => None,
  }
}
