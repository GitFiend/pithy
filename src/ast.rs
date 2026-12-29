//! Syntax tree produced by the parser.

use crate::diag::Span;

#[derive(Clone, Debug)]
pub struct Ident {
  pub name: String,
  pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TypeExpr {
  /// A named type with its type arguments: `i32`, `Option[i32]`.
  Name(Ident, Vec<TypeExpr>),
  /// `[T; len]`, where the length is a constant expression.
  Array(Box<TypeExpr>, Box<Expr>, Span),
  /// `fn(A, mut B): R`: the parameter types, each with whether it is `mut`,
  /// and the return type, and the word written before `fn`, if any.
  Fn(Vec<(TypeExpr, bool)>, Option<Box<TypeExpr>>, FnKind, Span),
}

/// What a function type was written with in front of `fn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnKind {
  /// Nothing: as a parameter, a function lent for the call.
  Lent,
  /// `escaping fn(...)`: one that can be stored.
  Escaping,
  /// `extern fn(...)`: a pointer to a C function.
  Extern,
}

impl TypeExpr {
  pub fn span(&self) -> Span {
    match self {
      TypeExpr::Name(id, _) => id.span,
      TypeExpr::Array(_, _, span) | TypeExpr::Fn(_, _, _, span) => *span,
    }
  }
}

#[derive(Debug, Default)]
pub struct Module {
  pub items: Vec<Item>,
  /// The source each item covers, attributes included, in the order of
  /// `items`.
  pub spans: Vec<Span>,
}

#[derive(Debug)]
pub enum Item {
  Struct(StructDecl),
  Enum(EnumDecl),
  Func(FuncDecl),
  Trait(TraitDecl),
  Global(GlobalDecl),
  Const(ConstDecl),
  /// `extern type Name`: a C type whose contents Pithy cannot see, used
  /// behind a pointer. The flag is `pub`.
  ExternType(Ident, bool),
  Import(ImportDecl),
}

impl Item {
  /// The name it declares: none, for an import.
  pub fn name(&self) -> Option<&Ident> {
    match self {
      Item::Struct(d) => Some(&d.name),
      Item::Enum(d) => Some(&d.name),
      Item::Func(d) => Some(&d.name),
      Item::Trait(d) => Some(&d.name),
      Item::Global(d) => Some(&d.name),
      Item::Const(d) => Some(&d.name),
      Item::ExternType(name, _) => Some(name),
      Item::Import(_) => None,
    }
  }

  pub fn is_pub(&self) -> bool {
    match self {
      Item::Struct(d) => d.is_pub,
      Item::Enum(d) => d.is_pub,
      Item::Func(d) => d.is_pub,
      Item::Trait(d) => d.is_pub,
      Item::Global(d) => d.is_pub,
      Item::Const(d) => d.is_pub,
      Item::ExternType(_, is_pub) => *is_pub,
      Item::Import(_) => false,
    }
  }
}

/// `import "game/geom"` or `import "game/geom" as g`, at the top of a file,
/// optionally followed by names to use alone: `{ Point, distance as dist }`.
#[derive(Debug)]
pub struct ImportDecl {
  pub path: String,
  /// The name the file uses for the package: the one after `as`, or the
  /// last part of the path.
  pub name: Ident,
  /// The names listed in braces: each name in the package, and the name
  /// the file uses for it.
  pub names: Vec<(Ident, Ident)>,
  pub span: Span,
}

/// `const NAME = init`: a value that is worked out when the program is
/// compiled.
#[derive(Debug)]
pub struct ConstDecl {
  pub is_pub: bool,
  pub name: Ident,
  pub ty: Option<TypeExpr>,
  pub init: Expr,
}

/// `var name: Type = init` outside any function: a variable that every
/// function can use. With no type, it has the type of `init`.
#[derive(Debug)]
pub struct GlobalDecl {
  pub is_pub: bool,
  pub name: Ident,
  pub ty: Option<TypeExpr>,
  pub init: Expr,
}

/// A type parameter of a function, with the traits it is bound by: `T: Eq + Hash`.
#[derive(Debug)]
pub struct TypeParam {
  pub name: Ident,
  pub bounds: Vec<Ident>,
}

/// `trait Name { fn f(x: Self): T ... }`: the functions a type must have.
#[derive(Debug)]
pub struct TraitDecl {
  pub is_pub: bool,
  pub name: Ident,
  pub funcs: Vec<TraitFunc>,
}

/// A function signature inside a trait, written in terms of `Self`.
#[derive(Debug)]
pub struct TraitFunc {
  pub name: Ident,
  pub params: Vec<Param>,
  pub ret: Option<TypeExpr>,
}

/// The name of the unit type, `()`, which the prelude declares as a struct
/// with no fields.
pub const UNIT: &str = "()";

#[derive(Debug)]
pub struct StructDecl {
  pub is_pub: bool,
  /// `@builtin`: a type the compiler supplies, such as `Vec`, declared in
  /// the prelude so that it has a place in the source. Its fields are the
  /// ones the compiler gives it.
  pub builtin: Option<Span>,
  pub name: Ident,
  pub type_params: Vec<Ident>,
  pub fields: Vec<(Ident, TypeExpr)>,
  /// Whether each field is `pub`, in the order of `fields`.
  pub field_pubs: Vec<bool>,
  /// The source each field covers, attributes included, in the order of
  /// `fields`.
  pub field_spans: Vec<Span>,
  /// The `@align(n)` of each field, in the order of `fields`.
  pub field_aligns: Vec<Option<Align>>,
  /// The `= value` of each field, which a literal that leaves the field
  /// out gives it, in the order of `fields`.
  pub field_defaults: Vec<Option<Expr>>,
  /// `@packed`: no padding between fields.
  pub packed: Option<Span>,
  /// `@union`: every field at offset 0, as a C `union`.
  pub union: Option<Span>,
  /// `@align(n)` on the struct.
  pub align: Option<Align>,
}

/// The `n` of `@align(n)`, as written.
#[derive(Clone, Copy, Debug)]
pub struct Align {
  pub value: u64,
  pub span: Span,
}

#[derive(Debug)]
pub struct EnumDecl {
  pub is_pub: bool,
  pub name: Ident,
  pub type_params: Vec<Ident>,
  pub variants: Vec<VariantDecl>,
}

#[derive(Debug)]
pub struct VariantDecl {
  pub name: Ident,
  pub payload: Vec<TypeExpr>,
}

#[derive(Debug)]
pub struct FuncDecl {
  pub is_pub: bool,
  pub name: Ident,
  pub type_params: Vec<TypeParam>,
  pub params: Vec<Param>,
  pub ret: Option<TypeExpr>,
  /// `None` for a `@builtin fn`, which the compiler implements, or for an
  /// `extern fn`.
  pub body: Option<Block>,
  /// For an `extern fn`: the C symbol it calls, which is its own name
  /// unless `@name("...")` gives another.
  pub extern_sym: Option<String>,
  /// `unsafe fn`: a call to it must be inside `unsafe`.
  pub is_unsafe: bool,
  /// Declared by the prelude or a package of the standard library, so it
  /// is compiled only when a program calls it.
  pub in_prelude: bool,
  /// `@caller_line`: a trap in it gives the line of the call.
  pub caller_line: bool,
  /// Where `@test` marks it as a test, which `pithy test` runs.
  pub test: Option<Span>,
}

#[derive(Debug)]
pub struct Param {
  pub name: Ident,
  pub ty: TypeExpr,
  pub is_mut: bool,
}

#[derive(Clone, Debug)]
pub struct Block {
  pub stmts: Vec<Stmt>,
  pub span: Span,
}

/// The `let Pattern =` of `if let Pattern = value`, or with `is_mut`, the
/// `mut Pattern =` of `if mut`, whose bindings are the values themselves.
#[derive(Clone, Debug)]
pub struct IfLet {
  pub pat: Pattern,
  pub is_mut: bool,
}

#[derive(Clone, Debug)]
pub struct Stmt {
  pub kind: StmtKind,
  pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
  /// `let name = init`, or `var name = init` when `mutable`.
  Let {
    name: Ident,
    mutable: bool,
    ty: Option<TypeExpr>,
    init: Expr,
  },
  /// `let Enum.Variant(a, b) = init else { ... }`.
  LetElse {
    pat: Pattern,
    init: Expr,
    else_block: Block,
  },
  /// `target = value`, or `target op= value` when `op` is set. `op_span`
  /// is where the `=` or `op=` is written.
  Assign {
    target: Expr,
    op: Option<BinOp>,
    op_span: Span,
    value: Expr,
  },
  Expr(Expr),
  /// `if cond { ... }`, or with `binds`, `if let Pattern = cond { ... }`
  /// or `if mut`, whose `cond` is the value matched rather than a `bool`.
  If {
    binds: Option<Box<IfLet>>,
    cond: Expr,
    then: Block,
    els: Option<Block>,
  },
  While {
    cond: Expr,
    body: Block,
  },
  /// `for var in start..end { ... }`
  For {
    var: Ident,
    start: Expr,
    end: Expr,
    body: Block,
  },
  /// `for var in collection { ... }`; with `mut` the variable is the element itself.
  ForEach {
    var: Ident,
    is_mut: bool,
    iter: Expr,
    body: Block,
  },
  /// `for key, value in map { ... }`; with `mut` the value is the entry's own.
  /// Either name can be `_`.
  ForMap {
    key: Ident,
    value: Ident,
    is_mut: bool,
    iter: Expr,
    body: Block,
  },
  /// With `is_mut`, the arm bindings are the payload values themselves.
  Match {
    scrutinee: Expr,
    is_mut: bool,
    arms: Vec<Arm>,
  },
  Return(Option<Expr>),
  Break,
  Continue,
  /// `unsafe { ... }`: a block whose code may use raw pointers.
  Unsafe(Block),
  /// `{ ... }`: a block of its own, whose variables end at its `}`.
  Block(Block),
}

#[derive(Clone, Debug)]
pub struct Arm {
  pub pat: Pattern,
  /// `if cond` after the pattern: the arm is taken only when it holds.
  pub guard: Option<Expr>,
  pub body: Block,
}

#[derive(Clone, Debug)]
pub struct Pattern {
  pub kind: PatKind,
  pub span: Span,
}

#[derive(Clone, Debug)]
pub enum PatKind {
  /// `_`
  Wildcard,
  /// A name inside a variant's parentheses, which binds the value there.
  Bind(Ident),
  /// `Enum.Variant(p, q)`, with a pattern for each value the variant holds.
  Variant {
    enum_name: Ident,
    variant: Ident,
    args: Vec<Pattern>,
  },
  /// A literal or a constant, compared with `==`: an integer, a
  /// character, a string, `true` or `false`, a negated number, or a name.
  Literal(Expr),
  /// `p | q`: any of the alternatives.
  Or(Vec<Pattern>),
}

#[derive(Clone, Debug)]
pub struct Expr {
  pub kind: ExprKind,
  pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
  Int(u64),
  /// `'a'`: an integer literal whose type is `u8` when the context gives none.
  Char(u8),
  Float(f64),
  Bool(bool),
  Str(String),
  Name(String),
  Field(Box<Expr>, Ident),
  /// `base[index]`, or `base[key else fallback]` on a `Map`.
  Index(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
  /// `base[start..end]`, `base[start..]` or `base[..end]`: the elements of
  /// a `Vec`, a `String`, a fixed array or a `ptr` from `start` up to `end`.
  Part(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
  /// `a..b` as a value, a `Range`. In the head of a `for`, and written in an
  /// index, it is a `For` or a `Part` instead.
  Range(Box<Expr>, Box<Expr>),
  Call {
    callee: Ident,
    args: Vec<Arg>,
  },
  /// `recv.name(args)`: a UFCS call, or an enum constructor when `recv` names an enum.
  MethodCall {
    recv: Box<Expr>,
    name: Ident,
    args: Vec<Arg>,
  },
  StructLit {
    name: Ident,
    fields: Vec<(Ident, Expr)>,
  },
  ArrayLit(Vec<Expr>),
  /// `[key: value, ...]`, with at least one entry.
  MapLit(Vec<(Expr, Expr)>),
  /// `[value; count]`, where the count is a constant expression.
  ArrayRepeat(Box<Expr>, Box<Expr>),
  Unary(UnOp, Box<Expr>),
  /// `try e`: the value inside an `Ok` or `Some`, or else a return of the
  /// `Err` or `None` from the function.
  Try(Box<Expr>),
  /// The operator, where it is written, and the operands.
  Binary(BinOp, Span, Box<Expr>, Box<Expr>),
  Cast(Box<Expr>, TypeExpr),
  /// `if c { a } else { b }` used as a value: the last line of each branch
  /// is the value it gives. `binds` as in the statement.
  If {
    binds: Option<Box<IfLet>>,
    cond: Box<Expr>,
    then: Block,
    els: Block,
  },
  /// `match x { ... }` used as a value, likewise.
  Match {
    scrutinee: Box<Expr>,
    is_mut: bool,
    arms: Vec<Arm>,
  },
  /// `fn(a, mut b: T): R { ... }`: a closure. The types can be left out
  /// where the function it is passed to gives them.
  Closure {
    params: Vec<ClosureParam>,
    ret: Option<TypeExpr>,
    body: Block,
  },
  /// `unsafe { ... }` used as a value: its last line is the value.
  Unsafe(Block),
  /// `@size_of(T)`, `@align_of(T)` or `@offset_of(T, a.b)`: the layout C
  /// gives a type, which the compiler works out. The fields are the path
  /// of `@offset_of`, and empty for the others. Also `@min_of(T)` and
  /// `@max_of(T)`, the range of an integer type.
  Layout(LayoutOf, TypeExpr, Vec<Ident>),
}

/// What an `ExprKind::Layout` asks of a type: part of its layout, or the
/// least or greatest value of an integer type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutOf {
  Size,
  Align,
  Offset,
  Min,
  Max,
}

impl LayoutOf {
  pub const ALL: [(&str, LayoutOf); 5] = [
    ("size_of", LayoutOf::Size),
    ("align_of", LayoutOf::Align),
    ("offset_of", LayoutOf::Offset),
    ("min_of", LayoutOf::Min),
    ("max_of", LayoutOf::Max),
  ];

  pub fn name(self) -> &'static str {
    LayoutOf::ALL.iter().find(|(_, l)| *l == self).unwrap().0
  }
}

#[derive(Clone, Debug)]
pub struct ClosureParam {
  pub name: Ident,
  pub is_mut: bool,
  pub ty: Option<TypeExpr>,
}

#[derive(Clone, Debug)]
pub struct Arg {
  pub is_mut: bool,
  pub expr: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
  Neg,
  Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
  Add,
  Sub,
  Mul,
  Div,
  Rem,
  Eq,
  Ne,
  Lt,
  Le,
  Gt,
  Ge,
  And,
  Or,
  BitAnd,
  BitOr,
  BitXor,
  Shl,
  Shr,
  /// `+%`, `-%` and `*%`: arithmetic that wraps around instead of trapping.
  WrapAdd,
  WrapSub,
  WrapMul,
}

impl BinOp {
  pub fn symbol(self) -> &'static str {
    match self {
      BinOp::Add => "+",
      BinOp::Sub => "-",
      BinOp::Mul => "*",
      BinOp::Div => "/",
      BinOp::Rem => "%",
      BinOp::Eq => "==",
      BinOp::Ne => "!=",
      BinOp::Lt => "<",
      BinOp::Le => "<=",
      BinOp::Gt => ">",
      BinOp::Ge => ">=",
      BinOp::And => "&&",
      BinOp::Or => "||",
      BinOp::BitAnd => "&",
      BinOp::BitOr => "|",
      BinOp::BitXor => "^",
      BinOp::Shl => "<<",
      BinOp::Shr => ">>",
      BinOp::WrapAdd => "+%",
      BinOp::WrapSub => "-%",
      BinOp::WrapMul => "*%",
    }
  }

  /// The operators that work on the bits of integers, and the arithmetic
  /// that wraps around. None of them can overflow.
  pub fn is_bitwise(self) -> bool {
    matches!(
      self,
      BinOp::BitAnd
        | BinOp::BitOr
        | BinOp::BitXor
        | BinOp::Shl
        | BinOp::Shr
        | BinOp::WrapAdd
        | BinOp::WrapSub
        | BinOp::WrapMul
    )
  }

  /// The function that the operator calls on a struct, an enum or a type
  /// parameter: `a + b` is `op_add(a, b)`.
  pub fn operator_fn(self) -> Option<&'static str> {
    Some(match self {
      BinOp::Add => "op_add",
      BinOp::Sub => "op_sub",
      BinOp::Mul => "op_mul",
      BinOp::Div => "op_div",
      BinOp::Rem => "op_rem",
      _ => return None,
    })
  }

  pub fn is_arithmetic(self) -> bool {
    matches!(
      self,
      BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
    )
  }

  pub fn is_comparison(self) -> bool {
    matches!(
      self,
      BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
    )
  }
}

/// The functions the compiler calls for the program, each with what calls
/// it, worded to follow the function's name, and how many parameters it
/// is called with. Each is found in the package of its type, from every
/// package, so it is never written `pub`, cannot be declared anywhere
/// else, and cannot be an `unsafe fn`. A `from` has two types, and goes in
/// the package of either. A function of one of these names with another
/// number of parameters is an ordinary one.
pub const IMPLICIT_FNS: &[(&str, &str, usize)] = &[
  ("eq", "is called by `==`", 2),
  ("hash", "is called for `Map` keys", 1),
  ("compare", "is called by `<`", 2),
  ("str", "is called by `print`", 1),
  ("drop", "runs by itself", 1),
  ("from", "is called by `try`", 1),
  ("op_add", "is called by `+`", 2),
  ("op_sub", "is called by `-`", 2),
  ("op_mul", "is called by `*`", 2),
  ("op_div", "is called by `/`", 2),
  ("op_rem", "is called by `%`", 2),
  ("op_neg", "is called by `-`", 1),
];

/// What calls a function `name` with `params` parameters, if the compiler
/// calls it; see `IMPLICIT_FNS`.
pub fn implicit_fn(name: &str, params: usize) -> Option<&'static str> {
  IMPLICIT_FNS
    .iter()
    .find(|(n, _, count)| *n == name && *count == params)
    .map(|(_, by, _)| *by)
}
