//! Semantic types and the table of user-defined types.

use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntTy {
    pub fn bits(self) -> u32 {
        match self {
            IntTy::I8 | IntTy::U8 => 8,
            IntTy::I16 | IntTy::U16 => 16,
            IntTy::I32 | IntTy::U32 => 32,
            IntTy::I64 | IntTy::U64 | IntTy::Usize => 64,
        }
    }

    pub fn signed(self) -> bool {
        matches!(self, IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64)
    }

    pub fn min(self) -> i128 {
        if self.signed() { -(1i128 << (self.bits() - 1)) } else { 0 }
    }

    pub fn max(self) -> i128 {
        if self.signed() { (1i128 << (self.bits() - 1)) - 1 } else { (1i128 << self.bits()) - 1 }
    }

    pub fn name(self) -> &'static str {
        match self {
            IntTy::I8 => "i8",
            IntTy::I16 => "i16",
            IntTy::I32 => "i32",
            IntTy::I64 => "i64",
            IntTy::U8 => "u8",
            IntTy::U16 => "u16",
            IntTy::U32 => "u32",
            IntTy::U64 => "u64",
            IntTy::Usize => "usize",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

impl FloatTy {
    pub fn name(self) -> &'static str {
        match self {
            FloatTy::F32 => "f32",
            FloatTy::F64 => "f64",
        }
    }
}

/// `Struct` and `Enum` hold an index into the [`TypeTable`] and one type
/// argument per type parameter of the declaration.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Int(IntTy),
    Float(FloatTy),
    Bool,
    /// The type of a call to a function with no return type.
    Unit,
    Struct(usize, Vec<Ty>),
    Enum(usize, Vec<Ty>),
    Array(Rc<Ty>, u64),
    /// A growable array: a handle to a reference-counted buffer.
    Vec(Rc<Ty>),
    /// UTF-8 text: a handle to the same kind of buffer as a `Vec<u8>`.
    Str,
    /// A type parameter of the enclosing declaration, by position, with its name.
    Param(usize, Rc<str>),
    /// The type of an expression that already produced a diagnostic. The type
    /// of an expression never contains it; a hint may, where it stands for a
    /// part that is not known yet.
    Error,
}

impl Ty {
    pub fn primitive(name: &str) -> Option<Ty> {
        Some(match name {
            "i8" => Ty::Int(IntTy::I8),
            "i16" => Ty::Int(IntTy::I16),
            "i32" => Ty::Int(IntTy::I32),
            "i64" => Ty::Int(IntTy::I64),
            "u8" => Ty::Int(IntTy::U8),
            "u16" => Ty::Int(IntTy::U16),
            "u32" => Ty::Int(IntTy::U32),
            "u64" => Ty::Int(IntTy::U64),
            "usize" => Ty::Int(IntTy::Usize),
            "f32" => Ty::Float(FloatTy::F32),
            "f64" => Ty::Float(FloatTy::F64),
            "bool" => Ty::Bool,
            _ => return None,
        })
    }

    /// Whether the type is, or contains, an unknown type. Only the hint passed
    /// down to an expression can contain one.
    pub fn has_error(&self) -> bool {
        match self {
            Ty::Error => true,
            Ty::Struct(_, args) | Ty::Enum(_, args) => args.iter().any(Ty::has_error),
            Ty::Array(elem, _) | Ty::Vec(elem) => elem.has_error(),
            _ => false,
        }
    }

    /// `Vec<u8>`, the type a `String` converts to and from.
    pub fn bytes() -> Ty {
        Ty::Vec(Rc::new(Ty::Int(IntTy::U8)))
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Ty::Int(_) | Ty::Float(_))
    }

    /// Replaces each type parameter with the argument at its position.
    pub fn subst(&self, args: &[Ty]) -> Ty {
        match self {
            Ty::Param(i, _) => args[*i].clone(),
            Ty::Struct(id, a) => Ty::Struct(*id, a.iter().map(|t| t.subst(args)).collect()),
            Ty::Enum(id, a) => Ty::Enum(*id, a.iter().map(|t| t.subst(args)).collect()),
            Ty::Array(elem, len) => Ty::Array(Rc::new(elem.subst(args)), *len),
            Ty::Vec(elem) => Ty::Vec(Rc::new(elem.subst(args))),
            _ => self.clone(),
        }
    }

    /// How deeply type arguments and array elements are nested.
    pub fn depth(&self) -> usize {
        match self {
            Ty::Struct(_, args) | Ty::Enum(_, args) => 1 + args.iter().map(Ty::depth).max().unwrap_or(0),
            Ty::Array(elem, _) | Ty::Vec(elem) => 1 + elem.depth(),
            _ => 0,
        }
    }
}

/// The parameters of a declaration as types, for use inside that declaration.
pub fn own_params(names: &[String]) -> Vec<Ty> {
    names.iter().enumerate().map(|(i, n)| Ty::Param(i, Rc::from(n.as_str()))).collect()
}

/// Field and payload types may mention the declaration's type parameters.
pub struct StructDef {
    pub name: String,
    pub params: Vec<String>,
    pub fields: Vec<(String, Ty)>,
}

pub struct VariantDef {
    pub name: String,
    pub payload: Vec<Ty>,
}

pub struct EnumDef {
    pub name: String,
    pub params: Vec<String>,
    pub variants: Vec<VariantDef>,
}

#[derive(Default)]
pub struct TypeTable {
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
}

impl TypeTable {
    /// The type as written in source, for diagnostics.
    pub fn name(&self, ty: &Ty) -> String {
        let generic = |name: &str, args: &[Ty]| {
            if args.is_empty() {
                name.to_string()
            } else {
                let args: Vec<String> = args.iter().map(|a| self.name(a)).collect();
                format!("{name}<{}>", args.join(", "))
            }
        };
        match ty {
            Ty::Int(t) => t.name().to_string(),
            Ty::Float(t) => t.name().to_string(),
            Ty::Bool => "bool".to_string(),
            Ty::Unit => "no value".to_string(),
            Ty::Struct(i, args) => generic(&self.structs[*i].name, args),
            Ty::Enum(i, args) => generic(&self.enums[*i].name, args),
            Ty::Array(elem, len) => format!("[{}; {}]", self.name(elem), len),
            Ty::Vec(elem) => format!("Vec<{}>", self.name(elem)),
            Ty::Str => "String".to_string(),
            Ty::Param(_, name) => name.to_string(),
            Ty::Error => "<error>".to_string(),
        }
    }

    /// Whether a value of the type holds a heap handle, so that copying it
    /// must retain and dropping it must release.
    pub fn managed(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Vec(_) | Ty::Str => true,
            Ty::Array(elem, _) => self.managed(elem),
            Ty::Struct(..) | Ty::Enum(..) => self.members(ty).iter().any(|m| self.managed(m)),
            _ => false,
        }
    }

    /// The types stored inline in a struct or enum type. A `Vec` or `String`
    /// stores its contents out of line, so it has none.
    pub fn members(&self, ty: &Ty) -> Vec<Ty> {
        match ty {
            Ty::Struct(id, args) => self.structs[*id].fields.iter().map(|(_, t)| t.subst(args)).collect(),
            Ty::Enum(id, args) => {
                self.enums[*id].variants.iter().flat_map(|v| &v.payload).map(|t| t.subst(args)).collect()
            }
            _ => Vec::new(),
        }
    }
}
