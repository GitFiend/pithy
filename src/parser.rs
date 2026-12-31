//! Recursive-descent parser with precedence climbing for binary operators.

use crate::ast::*;
use crate::diag::{Diag, Span};
use crate::lexer::{Tok, Token};

type PResult<T> = Result<T, Diag>;

const OPEN_RANGE: &str =
  "a range needs both ends, `a..b`; only an index can leave one out, as in `v[a..]` and `v[..b]`";
pub(crate) const ONE_VARIABLE: &str =
  "a range loop has one variable, the number: `for i in start..end`";
pub(crate) const NO_MUT_NUMBER: &str = "the variable of a range loop cannot be `mut`";

/// Parses a whole file. On a syntax error the parser skips to the next
/// top-level declaration, so one run can report an error per declaration.
pub fn parse(toks: Vec<Token>) -> (Module, Vec<Diag>) {
  parse_with(toks, false)
}

/// Parses the prelude or a package of the standard library, where
/// `@builtin` declares a function or a type that the compiler supplies.
pub fn parse_prelude(toks: Vec<Token>) -> (Module, Vec<Diag>) {
  parse_with(toks, true)
}

fn parse_with(toks: Vec<Token>, in_std: bool) -> (Module, Vec<Diag>) {
  let mut p = Parser {
    toks,
    pos: 0,
    no_struct_lit: false,
    in_std,
    imports: Vec::new(),
    shadowed: Vec::new(),
  };
  let mut items = Vec::new();
  let mut spans = Vec::new();
  let mut diags = Vec::new();
  // Imports come first, so that the names of the packages are known when
  // the rest is parsed. `link` lines go among them; `load` reads them, and
  // here they are only checked.
  let mut named: Vec<String> = Vec::new();
  loop {
    p.skip_terminators();
    if matches!(p.peek(), Tok::Ident(w) if w == "link") {
      if let Err(d) = p.link() {
        diags.push(d);
        while !matches!(p.peek(), Tok::Eof | Tok::Newline) {
          p.bump();
        }
      }
      continue;
    }
    if *p.peek() != Tok::Import {
      break;
    }
    let start = p.span();
    match p.import() {
      Ok(import) => {
        if p.imports.contains(&import.name.name) {
          diags.push(Diag::new(
            import.name.span,
            format!(
              "a package named `{}` is already imported; give one another name with `as`",
              import.name.name
            ),
          ));
        }
        p.imports.push(import.name.name.clone());
        for (_, local) in &import.names {
          if named.contains(&local.name) {
            diags.push(Diag::new(
              local.span,
              format!(
                "`{}` is already imported; give one another name with `as`",
                local.name
              ),
            ));
          }
          named.push(local.name.clone());
        }
        spans.push(p.span_from(start));
        items.push(Item::Import(import));
      }
      Err(d) => {
        diags.push(d);
        // Skip the rest of the import, whose list of names may go on
        // for several lines.
        let mut depth = 0;
        while !matches!(p.peek(), Tok::Eof) && !(depth == 0 && *p.peek() == Tok::Newline) {
          match p.bump().tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => depth -= 1,
            _ => {}
          }
        }
      }
    }
  }
  loop {
    p.skip_terminators();
    if *p.peek() == Tok::Eof {
      break;
    }
    let start = p.pos;
    let start_span = p.span();
    if *p.peek() == Tok::Import {
      diags.push(Diag::new(
        p.span(),
        "imports come before the other declarations of a file",
      ));
      p.bump();
      continue;
    }
    if p.at_link() {
      diags.push(Diag::new(
        p.span(),
        "`link` lines come before the other declarations of a file, with the imports",
      ));
      p.bump();
      p.bump();
      continue;
    }
    match p.item() {
      Ok(item) => {
        spans.push(p.span_from(start_span));
        items.push(item);
      }
      Err(d) => {
        diags.push(d);
        if p.pos == start {
          p.bump();
        }
        // Skip to the next declaration. A `fn` with no name after it
        // is a closure or a function type, not one.
        while !matches!(
          p.peek(),
          Tok::Struct
            | Tok::Pub
            | Tok::Enum
            | Tok::Trait
            | Tok::Extern
            | Tok::Unsafe
            | Tok::At
            | Tok::Eof
        ) && !(*p.peek() == Tok::Fn && matches!(p.peek2(), Tok::Ident(_)))
        {
          p.bump();
        }
      }
    }
  }
  (Module { items, spans }, diags)
}

struct Parser {
  toks: Vec<Token>,
  pos: usize,
  /// Set while parsing the head of `if`, `while`, `for` and `match`, where
  /// `name {` starts the body rather than a struct literal.
  no_struct_lit: bool,
  /// In the standard library, which may declare what the compiler supplies
  /// with `@builtin`.
  in_std: bool,
  /// The names this file gives the packages it imports. `name.x` with one
  /// of them is parsed as one name, `name.x`, which sema looks up in the
  /// package.
  imports: Vec<String>,
  /// The names of imported packages that a parameter or variable in scope
  /// also has. It hides the package: until the end of its scope, `name.x` in
  /// an expression is parsed as a field of the variable. Types, patterns and
  /// struct literals still name the package, as no variable can be there.
  shadowed: Vec<String>,
}

impl Parser {
  fn peek(&self) -> &Tok {
    &self.toks[self.pos].tok
  }

  fn peek2(&self) -> &Tok {
    &self.toks[(self.pos + 1).min(self.toks.len() - 1)].tok
  }

  fn span(&self) -> Span {
    self.toks[self.pos].span
  }

  fn prev_end(&self) -> u32 {
    self.toks[self.pos.saturating_sub(1)].span.end
  }

  fn span_from(&self, start: Span) -> Span {
    Span {
      start: start.start,
      end: self.prev_end().max(start.end),
    }
  }

  fn bump(&mut self) -> Token {
    let t = self.toks[self.pos].clone();
    if self.pos + 1 < self.toks.len() {
      self.pos += 1;
    }
    t
  }

  fn eat(&mut self, tok: &Tok) -> bool {
    if self.peek() == tok {
      self.bump();
      true
    } else {
      false
    }
  }

  #[track_caller]
  fn unexpected<T>(&self, wanted: &str) -> PResult<T> {
    let before = &self.toks[self.pos.max(1) - 1];
    if before.tok == Tok::DotDot && *self.peek() == Tok::Eq {
      let msg = "there is no `..=`: `a..b` leaves out `b`, so write `a..b + 1`";
      return Err(Diag::new(before.span.to(self.span()), msg));
    }
    if before.tok == Tok::DotDot || *self.peek() == Tok::DotDot {
      let at = match self.peek() {
        Tok::DotDot => self.span(),
        _ => before.span,
      };
      return Err(Diag::new(at, OPEN_RANGE));
    }
    Err(Diag::new(
      self.span(),
      format!("expected {wanted}, found {}", self.peek().describe()),
    ))
  }

  #[track_caller]
  fn expect(&mut self, tok: Tok) -> PResult<Span> {
    if *self.peek() == tok {
      Ok(self.bump().span)
    } else {
      self.unexpected(&tok.describe())
    }
  }

  /// The `in` of a `for` loop. `of`, which Pithy had before, and which
  /// JavaScript loops with, gets a pointer to `in`.
  fn loop_in(&mut self) -> PResult<Span> {
    if matches!(self.peek(), Tok::Ident(w) if w == "of") {
      return Err(Diag::new(
        self.span(),
        "a `for` loop uses `in`: `for x in xs`",
      ));
    }
    self.expect(Tok::In)
  }

  /// `import "path"` or `import "path" as name`, then `{ a, b as c }`.
  /// Whether the next tokens are `link "name"`. `link` is a word only
  /// here, so a program can still use it as a name.
  fn at_link(&self) -> bool {
    matches!(self.peek(), Tok::Ident(w) if w == "link") && matches!(self.peek2(), Tok::Str(_))
  }

  /// `link "raylib"`: a C library that every program with this package is
  /// linked with. The line ends after the name.
  fn link(&mut self) -> PResult<()> {
    self.bump();
    let Tok::Str(name) = self.peek().clone() else {
      return self.unexpected("the library's name in quotes");
    };
    let span = self.bump().span;
    if let Err(why) = crate::link::kind(&name) {
      return Err(Diag::new(span, why));
    }
    if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
      return self.unexpected("the end of the line");
    }
    Ok(())
  }

  fn import(&mut self) -> PResult<ImportDecl> {
    let start = self.bump().span;
    let Tok::Str(path) = self.peek().clone() else {
      return self.unexpected("the package's path in quotes");
    };
    let path_span = self.bump().span;
    let name = if self.eat(&Tok::As) {
      self.ident("a name for the package")?
    } else {
      let last = path.rsplit('/').next().unwrap_or("");
      let is_name = last
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && last.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
      if !is_name {
        return Err(Diag::new(
          path_span,
          format!("`{last}` is not a name; give the package one with `as`"),
        ));
      }
      Ident {
        name: last.to_string(),
        span: path_span,
      }
    };
    let mut names = Vec::new();
    if self.eat(&Tok::LBrace) {
      loop {
        self.skip_separators();
        if self.eat(&Tok::RBrace) {
          break;
        }
        let orig = self.ident("a name in the package")?;
        let local = if self.eat(&Tok::As) {
          self.ident("the name to use for it")?
        } else {
          orig.clone()
        };
        names.push((orig, local));
        if !matches!(self.peek(), Tok::Newline | Tok::Comma | Tok::RBrace) {
          return self.unexpected("`,` or `}`");
        }
      }
      if names.is_empty() {
        return Err(Diag::new(
          self.span_from(start),
          "the braces of an import list the names to use; leave them out to list none",
        ));
      }
    }
    if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
      return self.unexpected("the end of the line");
    }
    Ok(ImportDecl {
      path,
      name,
      names,
      span: self.span_from(start),
    })
  }

  /// Notes a parameter or variable that comes into scope, for `shadowed`.
  fn bind(&mut self, name: &Ident) {
    if self.imports.contains(&name.name) {
      self.shadowed.push(name.name.clone());
    }
  }

  /// Notes the names a pattern binds, as `bind` does.
  fn bind_pattern(&mut self, pat: &Pattern) {
    match &pat.kind {
      PatKind::Bind(name) => self.bind(name),
      PatKind::Variant { args: pats, .. } | PatKind::Or(pats) => {
        for p in pats {
          self.bind_pattern(p);
        }
      }
      PatKind::Wildcard | PatKind::Literal(_) => {}
    }
  }

  /// Whether `.Name {` comes next where a struct literal can be. Only a
  /// package has a type to name there, so a variable of the package's name
  /// does not hide it.
  fn at_qualified_literal(&self) -> bool {
    !self.no_struct_lit
      && matches!(
        self.toks[self.pos..],
        [
          Token { tok: Tok::Dot, .. },
          Token {
            tok: Tok::Ident(_),
            ..
          },
          Token {
            tok: Tok::LBrace,
            ..
          },
          ..
        ]
      )
  }

  /// `pkg.name` when `pkg` is a package this file imports, as one name.
  fn qualified(&mut self, first: Ident) -> Ident {
    if self.imports.contains(&first.name)
      && *self.peek() == Tok::Dot
      && let Tok::Ident(name) = self.peek2().clone()
    {
      self.bump();
      let end = self.bump().span;
      Ident {
        name: format!("{}.{name}", first.name),
        span: first.span.to(end),
      }
    } else {
      first
    }
  }

  fn ident(&mut self, what: &str) -> PResult<Ident> {
    if let Tok::Ident(name) = self.peek() {
      let name = name.clone();
      let span = self.bump().span;
      Ok(Ident { name, span })
    } else {
      self.unexpected(what)
    }
  }

  fn skip_terminators(&mut self) {
    while matches!(self.peek(), Tok::Newline | Tok::Semi) {
      self.bump();
    }
  }

  /// Skips the newlines and commas that separate list entries inside braces.
  fn skip_separators(&mut self) {
    while matches!(self.peek(), Tok::Newline | Tok::Comma) {
      self.bump();
    }
  }

  // ---- declarations ----

  /// The `@name` or `@name(argument)` attributes in front of a
  /// declaration or field, each on its own line or not.
  fn attrs(&mut self) -> PResult<Vec<Attr>> {
    let mut attrs = Vec::new();
    while *self.peek() == Tok::At {
      let start = self.bump().span;
      let name = self.ident("an attribute name")?;
      let arg = if self.eat(&Tok::LParen) {
        let arg = match self.peek().clone() {
          Tok::Int(v) => AttrArg::Int(v),
          Tok::Str(text) => AttrArg::Str(text),
          _ => return self.unexpected("a number or a string"),
        };
        let span = self.bump().span;
        self.expect(Tok::RParen)?;
        Some((arg, span))
      } else {
        None
      };
      attrs.push(Attr {
        name,
        arg,
        span: self.span_from(start),
      });
      self.skip_terminators();
    }
    Ok(attrs)
  }

  /// Takes `@builtin` from the attributes, which only the standard library
  /// may give.
  fn builtin(&self, attrs: &mut Vec<Attr>) -> PResult<Option<Span>> {
    self.std_flag(attrs, "builtin", "to declare what the compiler supplies")
  }

  /// Takes an attribute that only the standard library may give, for the
  /// purpose `what`.
  fn std_flag(&self, attrs: &mut Vec<Attr>, name: &str, what: &str) -> PResult<Option<Span>> {
    let flag = take_flag(attrs, name)?;
    match flag {
      Some(at) if !self.in_std => {
        let msg = format!("`@{name}` is only for the standard library, {what}");
        Err(Diag::new(at, msg))
      }
      _ => Ok(flag),
    }
  }

  fn item(&mut self) -> PResult<Item> {
    let mut attrs = self.attrs()?;
    let is_pub = self.eat(&Tok::Pub);
    let is_unsafe = self.eat(&Tok::Unsafe);
    if is_unsafe
      && !(*self.peek() == Tok::Fn || (*self.peek() == Tok::Extern && *self.peek2() == Tok::Fn))
    {
      return self.unexpected("`fn` or `extern fn` after `unsafe`");
    }
    let item = match self.peek() {
      Tok::Struct => {
        self.bump();
        // The prelude declares the unit type, whose name is `()`.
        let name = if self.in_std && *self.peek() == Tok::LParen {
          let start = self.bump().span;
          self.expect(Tok::RParen)?;
          Ident {
            name: UNIT.to_string(),
            span: self.span_from(start),
          }
        } else {
          self.ident("a struct name")?
        };
        let type_params = self.plain_type_params()?;
        let builtin = self.builtin(&mut attrs)?;
        let packed = take_flag(&mut attrs, "packed")?;
        let union = take_flag(&mut attrs, "union")?;
        let align = take_align(&mut attrs)?;
        self.expect(Tok::LBrace)?;
        let mut fields = Vec::new();
        let mut field_aligns = Vec::new();
        let mut field_pubs = Vec::new();
        let mut field_spans = Vec::new();
        let mut field_defaults = Vec::new();
        loop {
          self.skip_separators();
          if self.eat(&Tok::RBrace) {
            break;
          }
          let field_start = self.span();
          let mut field_attrs = self.attrs()?;
          field_pubs.push(self.eat(&Tok::Pub));
          let field = self.ident("a field name")?;
          self.expect(Tok::Colon)?;
          fields.push((field, self.type_expr()?));
          field_defaults.push(if self.eat(&Tok::Eq) {
            Some(self.expr()?)
          } else {
            None
          });
          field_spans.push(self.span_from(field_start));
          field_aligns.push(take_align(&mut field_attrs)?);
          no_attrs(&field_attrs, "a field")?;
        }
        Ok(Item::Struct(StructDecl {
          is_pub,
          builtin,
          name,
          type_params,
          fields,
          field_pubs,
          field_spans,
          field_aligns,
          field_defaults,
          packed,
          union,
          align,
        }))
      }
      Tok::Extern => {
        self.bump();
        // `type` is a word only here.
        if matches!(self.peek(), Tok::Ident(word) if word == "type") {
          self.bump();
          let name = self.ident("a type name")?;
          if *self.peek() == Tok::LBracket {
            return Err(Diag::new(
              self.span(),
              "an `extern type` cannot have type parameters",
            ));
          }
          if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
            return self.unexpected("the end of the line");
          }
          return no_attrs(&attrs, "this declaration").map(|()| Item::ExternType(name, is_pub));
        }
        if *self.peek() != Tok::Fn {
          return self.unexpected("`fn` or `type`");
        }
        self.bump();
        let name = self.ident("a function name")?;
        if *self.peek() == Tok::LBracket {
          return Err(Diag::new(
            self.span(),
            "an `extern fn` cannot have type parameters: C has one function per symbol",
          ));
        }
        let (params, ret) = self.params_and_return()?;
        if *self.peek() == Tok::LBrace {
          return Err(Diag::new(
            self.span(),
            "an `extern fn` has no body: the C library supplies it",
          ));
        }
        let sym = match take_arg(&mut attrs, "name")? {
          Some((AttrArg::Str(sym), span)) => {
            if !is_c_ident(&sym) {
              return Err(Diag::new(span, "a C symbol is a C identifier"));
            }
            sym
          }
          Some((_, span)) => {
            return Err(Diag::new(span, "`@name` takes the C symbol as a string"));
          }
          None => name.name.clone(),
        };
        Ok(Item::Func(FuncDecl {
          is_pub,
          name,
          type_params: Vec::new(),
          params,
          ret,
          body: None,
          extern_sym: Some(sym),
          is_unsafe,
          in_prelude: self.in_std,
          caller_line: false,
          test: None,
        }))
      }
      Tok::Enum => {
        self.bump();
        let name = self.ident("an enum name")?;
        let type_params = self.plain_type_params()?;
        self.expect(Tok::LBrace)?;
        let mut variants = Vec::new();
        loop {
          self.skip_separators();
          if self.eat(&Tok::RBrace) {
            break;
          }
          let variant = self.ident("a variant name")?;
          let mut payload = Vec::new();
          if self.eat(&Tok::LParen) {
            while !self.eat(&Tok::RParen) {
              payload.push(self.type_expr()?);
              if *self.peek() != Tok::RParen {
                self.expect(Tok::Comma)?;
              }
            }
          }
          variants.push(VariantDecl {
            name: variant,
            payload,
          });
        }
        Ok(Item::Enum(EnumDecl {
          is_pub,
          name,
          type_params,
          variants,
        }))
      }
      Tok::Fn => {
        self.bump();
        let test = take_flag(&mut attrs, "test")?;
        let builtin = self.builtin(&mut attrs)?;
        let caller_line = self
          .std_flag(
            &mut attrs,
            "caller_line",
            "whose traps it makes give the line of the call",
          )?
          .is_some();
        let name = self.ident("a function name")?;
        let type_params = self.type_params()?;
        let (params, ret) = self.params_and_return()?;
        self.shadowed.clear();
        for p in &params {
          self.bind(&p.name);
        }
        let body = match builtin {
          Some(_) if *self.peek() == Tok::LBrace => {
            return Err(Diag::new(
              self.span(),
              "a `@builtin fn` has no body: the compiler supplies it",
            ));
          }
          Some(_) => None,
          None => Some(self.block()?),
        };
        self.shadowed.clear();
        Ok(Item::Func(FuncDecl {
          is_pub,
          name,
          type_params,
          params,
          ret,
          body,
          extern_sym: None,
          is_unsafe,
          in_prelude: self.in_std,
          caller_line,
          test,
        }))
      }
      Tok::Trait => {
        self.bump();
        let name = self.ident("a trait name")?;
        self.expect(Tok::LBrace)?;
        let mut funcs = Vec::new();
        loop {
          self.skip_terminators();
          if self.eat(&Tok::RBrace) {
            break;
          }
          self.expect(Tok::Fn)?;
          let fname = self.ident("a function name")?;
          let (params, ret) = self.params_and_return()?;
          if *self.peek() == Tok::LBrace {
            return Err(Diag::new(self.span(), "a function in a trait has no body"));
          }
          funcs.push(TraitFunc {
            name: fname,
            params,
            ret,
          });
        }
        Ok(Item::Trait(TraitDecl {
          is_pub,
          name,
          funcs,
        }))
      }
      Tok::Var => {
        self.bump();
        let name = self.ident("a variable name")?;
        let ty = if self.eat(&Tok::Colon) {
          Some(self.type_expr()?)
        } else {
          None
        };
        self.expect(Tok::Eq)?;
        let init = self.expr()?;
        if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
          return self.unexpected("the end of the line");
        }
        Ok(Item::Global(GlobalDecl {
          is_pub,
          name,
          ty,
          init,
        }))
      }
      Tok::Const => {
        self.bump();
        let name = self.ident("a constant name")?;
        let ty = if self.eat(&Tok::Colon) {
          Some(self.type_expr()?)
        } else {
          None
        };
        self.expect(Tok::Eq)?;
        let init = self.expr()?;
        if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
          return self.unexpected("the end of the line");
        }
        Ok(Item::Const(ConstDecl {
          is_pub,
          name,
          ty,
          init,
        }))
      }
      // `type` is a word only here, as a hint for an alias.
      Tok::Ident(w) if w == "type" && matches!(self.peek2(), Tok::Ident(_)) => Err(Diag::new(
        self.span(),
        "Pithy has no type aliases: write the type out where it is used, or wrap it in a struct of its own",
      )),
      _ => self.unexpected("`fn`, `extern fn`, `struct`, `enum`, `trait`, `var` or `const`"),
    };
    if item.is_ok() {
      no_attrs(&attrs, "this declaration")?;
    }
    item
  }

  /// The `(a: A, mut b: B): R` of a function, from the opening parenthesis.
  fn params_and_return(&mut self) -> PResult<(Vec<Param>, Option<TypeExpr>)> {
    self.expect(Tok::LParen)?;
    let mut params = Vec::new();
    while !self.eat(&Tok::RParen) {
      let is_mut = self.eat(&Tok::Mut);
      let name = self.ident("a parameter name")?;
      self.expect(Tok::Colon)?;
      if *self.peek() == Tok::Mut {
        return Err(Diag::new(
          self.span(),
          format!(
            "`mut` goes before a parameter's name, not its type: write `mut {}: ` and then the type",
            name.name
          ),
        ));
      }
      let ty = self.type_expr()?;
      params.push(Param { name, ty, is_mut });
      if *self.peek() != Tok::RParen {
        self.expect(Tok::Comma)?;
      }
    }
    let ret = if self.eat(&Tok::Colon) {
      Some(self.type_expr()?)
    } else {
      None
    };
    Ok((params, ret))
  }

  /// The `[A, B: Eq + Hash]` after a declared name, if present.
  fn type_params(&mut self) -> PResult<Vec<TypeParam>> {
    let mut params = Vec::new();
    if self.eat(&Tok::LBracket) {
      while !self.eat(&Tok::RBracket) {
        let name = self.ident("a type parameter name")?;
        let bounds = if self.eat(&Tok::Colon) {
          self.bounds()?
        } else {
          Vec::new()
        };
        params.push(TypeParam { name, bounds });
        if *self.peek() != Tok::RBracket {
          self.expect(Tok::Comma)?;
        }
      }
    }
    Ok(params)
  }

  /// The type parameters of a struct or enum, which take no bounds.
  fn plain_type_params(&mut self) -> PResult<Vec<Ident>> {
    let mut names = Vec::new();
    for param in self.type_params()? {
      if let Some(bound) = param.bounds.first() {
        return Err(Diag::new(
          bound.span,
          "a type's parameters take no bounds; put the bound on the functions that need it",
        ));
      }
      names.push(param.name);
    }
    Ok(names)
  }

  /// One or more trait names joined by `+`.
  fn bounds(&mut self) -> PResult<Vec<Ident>> {
    let first = self.ident("a trait name")?;
    let mut traits = vec![self.qualified(first)];
    while self.eat(&Tok::Plus) {
      let next = self.ident("a trait name")?;
      traits.push(self.qualified(next));
    }
    Ok(traits)
  }

  fn type_expr(&mut self) -> PResult<TypeExpr> {
    if *self.peek() == Tok::LBracket {
      let start = self.bump().span;
      let elem = self.type_expr()?;
      self.expect(Tok::Semi)?;
      let len = self.array_len()?;
      self.expect(Tok::RBracket)?;
      Ok(TypeExpr::Array(Box::new(elem), len, self.span_from(start)))
    } else if *self.peek() == Tok::Fn
      || (matches!(self.peek(), Tok::Ident(word) if word == "escaping") && *self.peek2() == Tok::Fn)
      || (*self.peek() == Tok::Extern && *self.peek2() == Tok::Fn)
    {
      let start = self.span();
      // `escaping` is a word only here, in front of `fn`.
      let kind = match self.peek() {
        Tok::Fn => FnKind::Lent,
        Tok::Extern => FnKind::Extern,
        _ => FnKind::Escaping,
      };
      if kind != FnKind::Lent {
        self.bump();
      }
      self.bump();
      self.expect(Tok::LParen)?;
      let mut params = Vec::new();
      while !self.eat(&Tok::RParen) {
        let is_mut = self.eat(&Tok::Mut);
        params.push((self.type_expr()?, is_mut));
        if *self.peek() != Tok::RParen {
          self.expect(Tok::Comma)?;
        }
      }
      let ret = if self.eat(&Tok::Colon) {
        Some(Box::new(self.type_expr()?))
      } else {
        None
      };
      Ok(TypeExpr::Fn(params, ret, kind, self.span_from(start)))
    } else if *self.peek() == Tok::LParen && *self.peek2() == Tok::RParen {
      let start = self.bump().span;
      self.bump();
      Ok(TypeExpr::Name(
        Ident {
          name: UNIT.to_string(),
          span: self.span_from(start),
        },
        Vec::new(),
      ))
    } else {
      let name = self.ident("a type")?;
      // Nothing else follows a type with `.`, so `pkg.Name` is joined here
      // even when the file does not import `pkg`, for the checker to say so.
      let name = match (self.peek(), self.peek2().clone()) {
        (Tok::Dot, Tok::Ident(rest)) => {
          self.bump();
          let end = self.bump().span;
          Ident {
            name: format!("{}.{rest}", name.name),
            span: name.span.to(end),
          }
        }
        _ => name,
      };
      let mut args = Vec::new();
      if self.eat(&Tok::LBracket) {
        while !self.eat(&Tok::RBracket) {
          args.push(self.type_expr()?);
          if *self.peek() != Tok::RBracket {
            self.expect(Tok::Comma)?;
          }
        }
      }
      Ok(TypeExpr::Name(name, args))
    }
  }

  /// The length of an array: an expression the checker works out.
  fn array_len(&mut self) -> PResult<Box<Expr>> {
    if *self.peek() == Tok::RBracket {
      return self.unexpected("an array length");
    }
    Ok(Box::new(self.nested_expr()?))
  }

  // ---- statements ----

  /// The error for type arguments written on a struct literal or a call, as
  /// `Heap[T] { ... }` or `make[i64]()`, which parse as an index with `{` or
  /// `(` after it where the statement should end.
  fn type_args_written(&self, stmt: Option<&Stmt>) -> Option<Diag> {
    let expr = match &stmt?.kind {
      StmtKind::Let { init, .. } => init,
      StmtKind::Assign { value, .. } => value,
      StmtKind::Expr(e) | StmtKind::Return(Some(e)) => e,
      _ => return None,
    };
    let ExprKind::Index(base, _, None) = &expr.kind else {
      return None;
    };
    fn path(e: &Expr) -> Option<String> {
      match &e.kind {
        ExprKind::Name(n) => Some(n.clone()),
        ExprKind::Field(base, field) => Some(format!("{}.{}", path(base)?, field.name)),
        _ => None,
      }
    }
    let name = path(base)?;
    let msg = match self.peek() {
      Tok::LBrace => format!(
        "expected the end of the statement, found `{{`; a struct literal takes no type arguments: write `{name} {{ ... }}`. They come from the fields, or from the type the value must have, such as a variable's annotation"
      ),
      Tok::LParen => format!(
        "expected the end of the statement, found `(`; type arguments are not written at a call: write `{name}(...)`. They come from the arguments, or from the type the result must have, such as a variable's annotation"
      ),
      _ => return None,
    };
    Some(Diag::new(self.span(), msg))
  }

  fn block(&mut self) -> PResult<Block> {
    let start = self.expect(Tok::LBrace)?;
    let in_scope = self.shadowed.len();
    let saved = std::mem::replace(&mut self.no_struct_lit, false);
    let mut stmts = Vec::new();
    loop {
      self.skip_terminators();
      if self.eat(&Tok::RBrace) {
        break;
      }
      stmts.push(self.stmt()?);
      if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::RBrace) {
        if let Some(d) = self.type_args_written(stmts.last()) {
          return Err(d);
        }
        return self.unexpected("the end of the statement");
      }
    }
    self.no_struct_lit = saved;
    self.shadowed.truncate(in_scope);
    Ok(Block {
      stmts,
      span: self.span_from(start),
    })
  }

  fn stmt(&mut self) -> PResult<Stmt> {
    let start = self.span();
    let kind = match self.peek() {
      Tok::Let | Tok::Var => self.let_stmt()?,
      Tok::If => self.if_stmt()?,
      Tok::Unsafe if *self.peek2() == Tok::LBrace => {
        self.bump();
        StmtKind::Unsafe(self.block()?)
      }
      Tok::LBrace => StmtKind::Block(self.block()?),
      Tok::While => {
        self.bump();
        if *self.peek() == Tok::Let {
          return Err(Diag::new(
            self.span(),
            "there is no `while let`; write `while true { let Pattern = value else { break } ... }`",
          ));
        }
        let cond = self.head_expr()?;
        let body = self.block()?;
        StmtKind::While { cond, body }
      }
      Tok::For => {
        self.bump();
        let mut_span = self.span();
        let is_mut = self.eat(&Tok::Mut);
        let var = self.ident("a loop variable")?;
        if self.eat(&Tok::Comma) {
          if is_mut {
            return Err(Diag::new(
              mut_span,
              "the key or index cannot be changed; mark the value instead: `for key, mut value in map` or `for i, mut x in list`",
            ));
          }
          let is_mut = self.eat(&Tok::Mut);
          let value = self.ident("a loop variable for the value")?;
          self.loop_in()?;
          let iter = self.head_expr()?;
          if matches!(iter.kind, ExprKind::Range(..)) {
            return Err(Diag::new(iter.span, ONE_VARIABLE));
          }
          let in_scope = self.shadowed.len();
          self.bind(&var);
          self.bind(&value);
          let body = self.block();
          self.shadowed.truncate(in_scope);
          let body = body?;
          let kind = StmtKind::ForMap {
            key: var,
            value,
            is_mut,
            iter,
            body,
          };
          return Ok(Stmt {
            kind,
            span: self.span_from(start),
          });
        }
        self.loop_in()?;
        let iter = self.head_expr()?;
        if let ExprKind::Range(start, end) = iter.kind {
          if is_mut {
            return Err(Diag::new(mut_span, NO_MUT_NUMBER));
          }
          let in_scope = self.shadowed.len();
          self.bind(&var);
          let body = self.block();
          self.shadowed.truncate(in_scope);
          let body = body?;
          StmtKind::For {
            var,
            start: *start,
            end: *end,
            body,
          }
        } else {
          let in_scope = self.shadowed.len();
          self.bind(&var);
          let body = self.block();
          self.shadowed.truncate(in_scope);
          let body = body?;
          StmtKind::ForEach {
            var,
            is_mut,
            iter,
            body,
          }
        }
      }
      Tok::Match => {
        let (scrutinee, is_mut, arms) = self.match_parts()?;
        StmtKind::Match {
          scrutinee,
          is_mut,
          arms,
        }
      }
      Tok::Return => {
        self.bump();
        if matches!(
          self.peek(),
          Tok::Newline | Tok::Semi | Tok::RBrace | Tok::Comma | Tok::Eof
        ) {
          StmtKind::Return(None)
        } else {
          StmtKind::Return(Some(self.expr()?))
        }
      }
      Tok::Const => {
        return Err(Diag::new(
          self.span(),
          "a `const` cannot be inside a function: declare it at the top level of the file, or use `let` for a value that does not change",
        ));
      }
      Tok::Break => {
        self.bump();
        StmtKind::Break
      }
      Tok::Continue => {
        self.bump();
        StmtKind::Continue
      }
      _ => {
        let target = self.expr()?;
        let op = match self.peek() {
          Tok::Eq => Some(None),
          Tok::PlusEq => Some(Some(BinOp::Add)),
          Tok::MinusEq => Some(Some(BinOp::Sub)),
          Tok::StarEq => Some(Some(BinOp::Mul)),
          Tok::SlashEq => Some(Some(BinOp::Div)),
          Tok::PercentEq => Some(Some(BinOp::Rem)),
          Tok::PlusPercentEq => Some(Some(BinOp::WrapAdd)),
          Tok::MinusPercentEq => Some(Some(BinOp::WrapSub)),
          Tok::StarPercentEq => Some(Some(BinOp::WrapMul)),
          Tok::AmpEq => Some(Some(BinOp::BitAnd)),
          Tok::PipeEq => Some(Some(BinOp::BitOr)),
          Tok::CaretEq => Some(Some(BinOp::BitXor)),
          Tok::ShlEq => Some(Some(BinOp::Shl)),
          Tok::ShrEq => Some(Some(BinOp::Shr)),
          _ => None,
        };
        match op {
          Some(op) => {
            let op_span = self.bump().span;
            let value = self.expr()?;
            StmtKind::Assign {
              target,
              op,
              op_span,
              value,
            }
          }
          None => StmtKind::Expr(target),
        }
      }
    };
    Ok(Stmt {
      kind,
      span: self.span_from(start),
    })
  }

  fn let_stmt(&mut self) -> PResult<StmtKind> {
    let start = self.span();
    let mutable = self.bump().tok == Tok::Var;
    // A dotted name here is an enum pattern: `let Shape.Circle(r) = s else { ... }`.
    if matches!(self.peek(), Tok::Ident(_)) && *self.peek2() == Tok::Dot {
      if mutable {
        return Err(Diag::new(
          start,
          "a pattern cannot follow `var`; write `if mut Pattern = value { ... }` to change the value itself, or bind with `let Pattern = value else { ... }` and copy the name into a `var`",
        ));
      }
      let pat = self.pattern()?;
      self.expect(Tok::Eq)?;
      let init = self.expr()?;
      if *self.peek() != Tok::Else {
        return self.unexpected("`else` (a pattern in `let` or `var` needs an `else` block)");
      }
      self.bump();
      let else_block = self.block()?;
      self.bind_pattern(&pat);
      return Ok(StmtKind::LetElse {
        pat,
        init,
        else_block,
      });
    }
    let name = self.ident("a variable name")?;
    let ty = if self.eat(&Tok::Colon) {
      Some(self.type_expr()?)
    } else {
      None
    };
    self.expect(Tok::Eq)?;
    let init = self.expr()?;
    self.bind(&name);
    Ok(StmtKind::Let {
      name,
      mutable,
      ty,
      init,
    })
  }

  fn if_stmt(&mut self) -> PResult<StmtKind> {
    self.expect(Tok::If)?;
    let binds = if matches!(self.peek(), Tok::Let | Tok::Mut) {
      let is_mut = self.bump().tok == Tok::Mut;
      let pat = self.pattern()?;
      self.expect(Tok::Eq)?;
      Some(Box::new(IfLet { pat, is_mut }))
    } else {
      None
    };
    let cond = self.head_expr()?;
    let in_scope = self.shadowed.len();
    if let Some(b) = &binds {
      self.bind_pattern(&b.pat);
    }
    let then = self.block();
    self.shadowed.truncate(in_scope);
    let then = then?;
    // Allow `else` on the line after the closing brace.
    let mut ahead = self.pos;
    while self.toks[ahead].tok == Tok::Newline {
      ahead += 1;
    }
    let els = if self.toks[ahead].tok == Tok::Else {
      self.pos = ahead + 1;
      if *self.peek() == Tok::If {
        let start = self.span();
        let kind = self.if_stmt()?;
        let span = self.span_from(start);
        Some(Block {
          stmts: vec![Stmt { kind, span }],
          span,
        })
      } else {
        Some(self.block()?)
      }
    } else {
      None
    };
    Ok(StmtKind::If {
      binds,
      cond,
      then,
      els,
    })
  }

  /// `match mut? scrutinee { pattern => body ... }`. An arm's body is a
  /// block, or one statement, as in `Shape.Circle(r) => r * r` or
  /// `'+' => total += 1`.
  fn match_parts(&mut self) -> PResult<(Expr, bool, Vec<Arm>)> {
    self.expect(Tok::Match)?;
    let is_mut = self.eat(&Tok::Mut);
    let scrutinee = self.head_expr()?;
    self.expect(Tok::LBrace)?;
    let saved = std::mem::replace(&mut self.no_struct_lit, false);
    let mut arms = Vec::new();
    loop {
      self.skip_separators();
      if self.eat(&Tok::RBrace) {
        break;
      }
      let pat = self.pattern()?;
      let in_scope = self.shadowed.len();
      self.bind_pattern(&pat);
      let guard = if self.eat(&Tok::If) {
        Some(self.expr()?)
      } else {
        None
      };
      self.expect(Tok::FatArrow)?;
      // A block, or one statement on the line: an expression, an
      // assignment, `return`, `break` or `continue`.
      let body = if *self.peek() == Tok::LBrace {
        self.block()?
      } else {
        if matches!(self.peek(), Tok::Let | Tok::Var) {
          return Err(Diag::new(
            self.span(),
            "a declaration after `=>` needs braces around the arm: `=> { ... }`",
          ));
        }
        let stmt = self.stmt()?;
        let span = stmt.span;
        Block {
          stmts: vec![stmt],
          span,
        }
      };
      self.shadowed.truncate(in_scope);
      arms.push(Arm { pat, guard, body });
      if !matches!(self.peek(), Tok::Newline | Tok::Comma | Tok::RBrace) {
        return self.unexpected("the end of the arm");
      }
    }
    self.no_struct_lit = saved;
    Ok((scrutinee, is_mut, arms))
  }

  /// `if c { a } else { b }` as a value, which needs the `else`.
  fn if_expr(&mut self) -> PResult<ExprKind> {
    let start = self.span();
    let StmtKind::If {
      binds,
      cond,
      then,
      els,
    } = self.if_stmt()?
    else {
      unreachable!()
    };
    let Some(els) = els else {
      let when = match binds {
        Some(_) => "the value does not match the pattern",
        None => "the condition is false",
      };
      return Err(Diag::new(
        self.span_from(start),
        format!("an `if` that gives a value needs an `else`, for the value when {when}"),
      ));
    };
    Ok(ExprKind::If {
      binds,
      cond: Box::new(cond),
      then,
      els,
    })
  }

  /// A pattern, with `|` between alternatives.
  fn pattern(&mut self) -> PResult<Pattern> {
    self.pattern_in(false)
  }

  /// `nested` is set inside a variant's parentheses, where a name alone
  /// binds the value. At the top of an arm it names a constant.
  fn pattern_in(&mut self, nested: bool) -> PResult<Pattern> {
    let start = self.span();
    let first = self.single_pattern(nested)?;
    if !self.at_pipe() {
      return Ok(first);
    }
    let mut alts = vec![first];
    while self.at_pipe() {
      // Alternatives can go on to the next line, before or after the `|`,
      // since nothing else in a pattern's place starts or ends with one.
      self.skip_newlines();
      self.bump();
      self.skip_newlines();
      alts.push(self.single_pattern(nested)?);
    }
    Ok(Pattern {
      kind: PatKind::Or(alts),
      span: self.span_from(start),
    })
  }

  /// Whether a `|` comes next, maybe on a later line.
  fn at_pipe(&self) -> bool {
    let mut i = self.pos;
    while self.toks[i].tok == Tok::Newline && i + 1 < self.toks.len() {
      i += 1;
    }
    self.toks[i].tok == Tok::Pipe
  }

  fn skip_newlines(&mut self) {
    while *self.peek() == Tok::Newline {
      self.bump();
    }
  }

  fn single_pattern(&mut self, nested: bool) -> PResult<Pattern> {
    let start = self.span();
    if !matches!(self.peek(), Tok::Ident(_)) {
      if !matches!(
        self.peek(),
        Tok::Int(_)
          | Tok::Char(_)
          | Tok::Float(_)
          | Tok::Str(_)
          | Tok::True
          | Tok::False
          | Tok::Minus
      ) {
        return self.unexpected("a pattern");
      }
      let e = self.unary()?;
      return Ok(Pattern {
        kind: PatKind::Literal(e),
        span: self.span_from(start),
      });
    }
    let first = self.ident("a pattern")?;
    let first = self.qualified(first);
    if first.name == "_" {
      return Ok(Pattern {
        kind: PatKind::Wildcard,
        span: first.span,
      });
    }
    if *self.peek() != Tok::Dot {
      let span = first.span;
      let kind = if nested && !first.name.contains('.') {
        PatKind::Bind(first)
      } else {
        PatKind::Literal(Expr {
          kind: ExprKind::Name(first.name),
          span,
        })
      };
      return Ok(Pattern { kind, span });
    }
    self.expect(Tok::Dot)?;
    let variant = self.ident("a variant name")?;
    let mut args = Vec::new();
    if self.eat(&Tok::LParen) {
      while !self.eat(&Tok::RParen) {
        args.push(self.pattern_in(true)?);
        if *self.peek() != Tok::RParen {
          self.expect(Tok::Comma)?;
        }
      }
    }
    Ok(Pattern {
      kind: PatKind::Variant {
        enum_name: first,
        variant,
        args,
      },
      span: self.span_from(start),
    })
  }

  // ---- expressions ----

  /// An expression in the head of `if`, `while`, `for` or `match`.
  fn head_expr(&mut self) -> PResult<Expr> {
    let saved = std::mem::replace(&mut self.no_struct_lit, true);
    let e = self.expr();
    self.no_struct_lit = saved;
    e
  }

  /// An expression inside brackets, where struct literals are unambiguous again.
  fn nested_expr(&mut self) -> PResult<Expr> {
    let saved = std::mem::replace(&mut self.no_struct_lit, false);
    let e = self.expr();
    self.no_struct_lit = saved;
    e
  }

  fn expr(&mut self) -> PResult<Expr> {
    self.binary(1)
  }

  /// Operators bind as in Go: the bitwise ones that act like `*` with the
  /// multiplications, those that act like `+` with the additions, and all
  /// of them tighter than comparisons, so `a & mask == 0` needs no parentheses.
  /// `..` goes between the two, as in Swift: `r == a..b + 1`. One with no end
  /// before a `]` is left for the index it is in, `v[a..]`.
  fn binary(&mut self, min_prec: u8) -> PResult<Expr> {
    let mut lhs = self.cast()?;
    loop {
      if min_prec <= 4 && *self.peek() == Tok::DotDot && *self.peek2() != Tok::RBracket {
        self.bump();
        let end = self.binary(5)?;
        let span = lhs.span.to(end.span);
        lhs = Expr {
          kind: ExprKind::Range(Box::new(lhs), Box::new(end)),
          span,
        };
        continue;
      }
      let (op, prec) = match self.peek() {
        Tok::OrOr => (BinOp::Or, 1),
        Tok::AndAnd => (BinOp::And, 2),
        Tok::EqEq => (BinOp::Eq, 3),
        Tok::NotEq => (BinOp::Ne, 3),
        Tok::Lt => (BinOp::Lt, 3),
        Tok::Le => (BinOp::Le, 3),
        Tok::Gt => (BinOp::Gt, 3),
        Tok::Ge => (BinOp::Ge, 3),
        Tok::Plus => (BinOp::Add, 5),
        Tok::Minus => (BinOp::Sub, 5),
        Tok::PlusPercent => (BinOp::WrapAdd, 5),
        Tok::MinusPercent => (BinOp::WrapSub, 5),
        Tok::Pipe => (BinOp::BitOr, 5),
        Tok::Caret => (BinOp::BitXor, 5),
        Tok::Star => (BinOp::Mul, 6),
        Tok::Slash => (BinOp::Div, 6),
        Tok::Percent => (BinOp::Rem, 6),
        Tok::StarPercent => (BinOp::WrapMul, 6),
        Tok::Amp => (BinOp::BitAnd, 6),
        Tok::Shl => (BinOp::Shl, 6),
        Tok::Shr => (BinOp::Shr, 6),
        _ => break,
      };
      if prec < min_prec {
        break;
      }
      let op_span = self.bump().span;
      let rhs = self.binary(prec + 1)?;
      let span = lhs.span.to(rhs.span);
      lhs = Expr {
        kind: ExprKind::Binary(op, op_span, Box::new(lhs), Box::new(rhs)),
        span,
      };
      if op.is_comparison()
        && matches!(
          self.peek(),
          Tok::EqEq | Tok::NotEq | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge
        )
      {
        return Err(Diag::new(
          op_span.to(self.span()),
          "comparison operators cannot be chained; use `&&`",
        ));
      }
    }
    Ok(lhs)
  }

  /// `as` binds tighter than any binary operator and looser than unary ones,
  /// so `-128 as i8` casts `-128`.
  fn cast(&mut self) -> PResult<Expr> {
    let mut e = self.unary()?;
    while self.eat(&Tok::As) {
      let ty = self.type_expr()?;
      let span = self.span_from(e.span);
      e = Expr {
        kind: ExprKind::Cast(Box::new(e), ty),
        span,
      };
    }
    Ok(e)
  }

  fn unary(&mut self) -> PResult<Expr> {
    let op = match self.peek() {
      Tok::Minus => UnOp::Neg,
      Tok::Bang => UnOp::Not,
      Tok::Try => {
        let start = self.bump().span;
        let operand = self.unary()?;
        let span = start.to(operand.span);
        return Ok(Expr {
          kind: ExprKind::Try(Box::new(operand)),
          span,
        });
      }
      _ => return self.postfix(),
    };
    let start = self.bump().span;
    let operand = self.unary()?;
    let span = start.to(operand.span);
    Ok(Expr {
      kind: ExprKind::Unary(op, Box::new(operand)),
      span,
    })
  }

  fn postfix(&mut self) -> PResult<Expr> {
    let mut e = self.primary()?;
    loop {
      if self.eat(&Tok::Dot) {
        let start = e.span;
        let name = self.ident("a field or function name")?;
        let kind = if *self.peek() == Tok::LParen {
          let args = self.args()?;
          ExprKind::MethodCall {
            recv: Box::new(e),
            name,
            args,
          }
        } else {
          ExprKind::Field(Box::new(e), name)
        };
        let span = self.span_from(start);
        e = Expr { kind, span };
        continue;
      }
      if *self.peek() == Tok::LBracket {
        self.bump();
        // `v[a..b]`, `v[a..]` and `v[..b]`.
        let from = if *self.peek() == Tok::DotDot {
          None
        } else {
          Some(self.nested_expr()?)
        };
        let (from, to) = match from {
          // Not `v[(a..b)]`, whose index is a `Range`.
          Some(Expr {
            kind: ExprKind::Range(from, to),
            span,
          }) if span.start == from.span.start => (Some(from), Some(to)),
          from if self.eat(&Tok::DotDot) => {
            let to = if *self.peek() == Tok::RBracket {
              None
            } else {
              Some(Box::new(self.nested_expr()?))
            };
            (from.map(Box::new), to)
          }
          // Without a start, the `..` was there.
          index => {
            e = self.index(e, index.expect("an index"))?;
            continue;
          }
        };
        self.expect(Tok::RBracket)?;
        let span = self.span_from(e.span);
        e = Expr {
          kind: ExprKind::Part(Box::new(e), from, to),
          span,
        };
        continue;
      }
      return Ok(e);
    }
  }

  /// The rest of `base[index]` after its index.
  fn index(&mut self, base: Expr, index: Expr) -> PResult<Expr> {
    // `map[key else fallback]`
    let fallback = if self.eat(&Tok::Else) {
      Some(Box::new(self.nested_expr()?))
    } else {
      None
    };
    self.expect(Tok::RBracket)?;
    let span = self.span_from(base.span);
    Ok(Expr {
      kind: ExprKind::Index(Box::new(base), Box::new(index), fallback),
      span,
    })
  }

  fn args(&mut self) -> PResult<Vec<Arg>> {
    self.expect(Tok::LParen)?;
    let mut args = Vec::new();
    while !self.eat(&Tok::RParen) {
      let is_mut = self.eat(&Tok::Mut);
      let expr = self.nested_expr()?;
      args.push(Arg { is_mut, expr });
      if *self.peek() != Tok::RParen {
        self.expect(Tok::Comma)?;
      }
    }
    Ok(args)
  }

  /// `@size_of(T)`, `@align_of(T)`, `@offset_of(T, field.field)`,
  /// `@min_of(T)` or `@max_of(T)`.
  fn layout(&mut self) -> PResult<ExprKind> {
    self.bump();
    let name = self.ident("`size_of`, `align_of`, `offset_of`, `min_of` or `max_of` after `@`")?;
    let Some(&(_, which)) = LayoutOf::ALL.iter().find(|(n, _)| *n == name.name) else {
      return Err(Diag::new(
        name.span,
        format!(
          "unknown builtin `@{}`; in an expression, `@` is followed by `size_of`, `align_of`, `offset_of`, `min_of` or `max_of`",
          name.name
        ),
      ));
    };
    self.expect(Tok::LParen)?;
    let ty = self.type_expr()?;
    let mut fields = Vec::new();
    if which == LayoutOf::Offset {
      self.expect(Tok::Comma)?;
      fields.push(self.ident("a field name")?);
      while self.eat(&Tok::Dot) {
        fields.push(self.ident("a field name")?);
      }
      self.eat(&Tok::Comma);
    }
    self.expect(Tok::RParen)?;
    Ok(ExprKind::Layout(which, ty, fields))
  }

  fn primary(&mut self) -> PResult<Expr> {
    let start = self.span();
    let kind = match self.peek().clone() {
      Tok::At => self.layout()?,
      Tok::Int(v) => {
        self.bump();
        ExprKind::Int(v)
      }
      Tok::Char(v) => {
        self.bump();
        ExprKind::Char(v)
      }
      Tok::Float(v) => {
        self.bump();
        ExprKind::Float(v)
      }
      Tok::Str(text) => {
        self.bump();
        ExprKind::Str(text)
      }
      Tok::True => {
        self.bump();
        ExprKind::Bool(true)
      }
      Tok::False => {
        self.bump();
        ExprKind::Bool(false)
      }
      Tok::Ident(name) => {
        let span = self.bump().span;
        let Ident { name, span } = if self.shadowed.contains(&name) && !self.at_qualified_literal()
        {
          Ident { name, span }
        } else {
          self.qualified(Ident { name, span })
        };
        if *self.peek() == Tok::LParen {
          let args = self.args()?;
          ExprKind::Call {
            callee: Ident { name, span },
            args,
          }
        } else if *self.peek() == Tok::LBrace && !self.no_struct_lit {
          self.bump();
          let saved = std::mem::replace(&mut self.no_struct_lit, false);
          let mut fields = Vec::new();
          loop {
            self.skip_separators();
            if self.eat(&Tok::RBrace) {
              break;
            }
            let field = self.ident("a field name")?;
            self.expect(Tok::Colon)?;
            fields.push((field, self.expr()?));
          }
          self.no_struct_lit = saved;
          ExprKind::StructLit {
            name: Ident { name, span },
            fields,
          }
        } else {
          ExprKind::Name(name)
        }
      }
      Tok::If => self.if_expr()?,
      Tok::Unsafe => {
        self.bump();
        ExprKind::Unsafe(self.block()?)
      }
      Tok::Match => {
        let (scrutinee, is_mut, arms) = self.match_parts()?;
        ExprKind::Match {
          scrutinee: Box::new(scrutinee),
          is_mut,
          arms,
        }
      }
      Tok::Fn => {
        self.bump();
        self.expect(Tok::LParen)?;
        let mut params = Vec::new();
        while !self.eat(&Tok::RParen) {
          let is_mut = self.eat(&Tok::Mut);
          let name = self.ident("a parameter name")?;
          let ty = if self.eat(&Tok::Colon) {
            Some(self.type_expr()?)
          } else {
            None
          };
          params.push(ClosureParam { name, is_mut, ty });
          if *self.peek() != Tok::RParen {
            self.expect(Tok::Comma)?;
          }
        }
        let ret = if self.eat(&Tok::Colon) {
          Some(self.type_expr()?)
        } else {
          None
        };
        let saved = std::mem::replace(&mut self.no_struct_lit, false);
        let in_scope = self.shadowed.len();
        for p in &params {
          self.bind(&p.name);
        }
        let body = self.block();
        self.shadowed.truncate(in_scope);
        self.no_struct_lit = saved;
        ExprKind::Closure {
          params,
          ret,
          body: body?,
        }
      }
      Tok::LParen => {
        let open = self.bump().span;
        // `()` is the one value of the unit type.
        if *self.peek() == Tok::RParen {
          self.bump();
          let span = self.span_from(open);
          return Ok(Expr {
            kind: ExprKind::StructLit {
              name: Ident {
                name: UNIT.to_string(),
                span,
              },
              fields: Vec::new(),
            },
            span,
          });
        }
        let inner = self.nested_expr()?;
        self.expect(Tok::RParen)?;
        return Ok(Expr {
          kind: inner.kind,
          span: self.span_from(start),
        });
      }
      Tok::LBracket => {
        self.bump();
        if self.eat(&Tok::RBracket) {
          ExprKind::ArrayLit(Vec::new())
        } else if *self.peek() == Tok::Colon {
          return Err(Diag::new(
            self.span(),
            "an empty `Map` is written `[]`, where the context gives its type",
          ));
        } else {
          let first = self.nested_expr()?;
          if self.eat(&Tok::Semi) {
            let len = self.array_len()?;
            self.expect(Tok::RBracket)?;
            ExprKind::ArrayRepeat(Box::new(first), len)
          } else if self.eat(&Tok::Colon) {
            let mut entries = vec![(first, self.nested_expr()?)];
            while !self.eat(&Tok::RBracket) {
              self.expect(Tok::Comma)?;
              if self.eat(&Tok::RBracket) {
                break;
              }
              let key = self.nested_expr()?;
              self.expect(Tok::Colon)?;
              entries.push((key, self.nested_expr()?));
            }
            ExprKind::MapLit(entries)
          } else {
            let mut elems = vec![first];
            while !self.eat(&Tok::RBracket) {
              self.expect(Tok::Comma)?;
              if self.eat(&Tok::RBracket) {
                break;
              }
              elems.push(self.nested_expr()?);
            }
            ExprKind::ArrayLit(elems)
          }
        }
      }
      _ => return self.unexpected("an expression"),
    };
    Ok(Expr {
      kind,
      span: self.span_from(start),
    })
  }
}

/// An attribute as written: `@packed`, `@align(16)`, `@name("SDL_Init")`.
struct Attr {
  name: Ident,
  arg: Option<(AttrArg, Span)>,
  span: Span,
}

enum AttrArg {
  Int(u64),
  Str(String),
}

/// Removes the attribute with this name, if present, and returns its argument.
fn take_arg(attrs: &mut Vec<Attr>, name: &str) -> PResult<Option<(AttrArg, Span)>> {
  let Some(i) = attrs.iter().position(|a| a.name.name == name) else {
    return Ok(None);
  };
  let attr = attrs.remove(i);
  if let Some(dup) = attrs.iter().find(|a| a.name.name == name) {
    return Err(Diag::new(dup.span, format!("`@{name}` is given twice")));
  }
  match attr.arg {
    Some(arg) => Ok(Some(arg)),
    None => Err(Diag::new(
      attr.span,
      format!("`@{name}` takes an argument in parentheses"),
    )),
  }
}

/// Removes an attribute that takes no argument, and returns where it was.
fn take_flag(attrs: &mut Vec<Attr>, name: &str) -> PResult<Option<Span>> {
  let Some(i) = attrs.iter().position(|a| a.name.name == name) else {
    return Ok(None);
  };
  let attr = attrs.remove(i);
  if let Some(dup) = attrs.iter().find(|a| a.name.name == name) {
    return Err(Diag::new(dup.span, format!("`@{name}` is given twice")));
  }
  if let Some((_, span)) = attr.arg {
    return Err(Diag::new(span, format!("`@{name}` takes no argument")));
  }
  Ok(Some(attr.span))
}

fn take_align(attrs: &mut Vec<Attr>) -> PResult<Option<Align>> {
  match take_arg(attrs, "align")? {
    None => Ok(None),
    Some((AttrArg::Int(value), span)) => Ok(Some(Align { value, span })),
    Some((AttrArg::Str(_), span)) => Err(Diag::new(span, "`@align` takes a number of bytes")),
  }
}

/// Reports the first attribute left over, which does not apply to `what`.
fn no_attrs(attrs: &[Attr], what: &str) -> PResult<()> {
  match attrs.first() {
    None => Ok(()),
    Some(a) => Err(Diag::new(
      a.span,
      format!("`@{}` does not apply to {what}", a.name.name),
    )),
  }
}

fn is_c_ident(s: &str) -> bool {
  let mut chars = s.chars();
  chars
    .next()
    .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
    && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}
