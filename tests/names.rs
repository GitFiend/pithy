//! What `analyse_names` says each name refers to.

use pithy::sema::{NameKind, NameUse};
use pithy::{Analysis, Options, Package, Source};

const SRC: &str = "\
struct Point { x: i64, y: i64 }

enum Shape {
  Dot(Point)
  Empty
}

const ORIGIN: i64 = 0
var count: i64 = 0

fn shift(p: Point, by: i64): Point {
  return Point { x: p.x + by, y: p.y }
}

fn main() {
  let p = Point { x: ORIGIN, y: 2 }
  let s = Shape.Dot(shift(p, 1))
  match s {
    Shape.Dot(q) => print(q.x)
    Shape.Empty => {}
  }
  let add = fn(n: i64): i64 { return n + p.y }
  count = add(1)
  let v: Vec[i64] = [1, 2]
  print(v.len)
  let held = shared(p)
  print(held.value.y)
}
";

fn analyse(src: &str) -> Analysis {
  let packages = [Package {
    path: String::new(),
    files: vec![Source {
      name: "main.pithy".to_string(),
      text: src.to_string(),
    }],
    c_files: Vec::new(),
    links: Vec::new(),
  }];
  pithy::analyse_names(&packages, Options::default())
}

/// The uses in `main.pithy` of the `n`th occurrence of `word` (from 0), as
/// what each refers to: the text at its declaration's line, its kind and
/// its type.
fn at(a: &Analysis, word: &str, n: usize) -> (String, NameKind, Option<String>) {
  at_in(a, SRC, word, n)
}

/// `at` in the source `src`. A word that is not a name, such as `+`, is
/// found wherever it is.
fn at_in(a: &Analysis, src: &str, word: &str, n: usize) -> (String, NameKind, Option<String>) {
  let offset = src
    .match_indices(word)
    .filter(|(i, _)| {
      let before = src[..*i].chars().last();
      let after = src[i + word.len()..].chars().next();
      let ident = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
      !word.starts_with(|c: char| c.is_alphanumeric()) || (!ident(before) && !ident(after))
    })
    .nth(n)
    .unwrap_or_else(|| panic!("no {word} number {n}"))
    .0 as u32;
  let found: Vec<&NameUse> = a
    .names
    .iter()
    .filter(|u| {
      let (file, _, start) = a.sm.locate(u.span.start);
      file == "main.pithy" && start <= offset && offset < start + (u.span.end - u.span.start)
    })
    .collect();
  let [u] = found[..] else {
    panic!("{} names at {word} number {n}: {found:?}", found.len());
  };
  let (_, text, def) = a.sm.locate(u.def.start);
  let line = text[..def as usize].lines().count().max(1);
  let line = text.lines().nth(line - 1).unwrap().trim().to_string();
  (line, u.kind, u.ty.clone())
}

fn s(x: &str) -> String {
  x.to_string()
}

#[test]
fn names_refer_to_their_declarations() {
  let a = analyse(SRC);
  assert!(a.diags.is_empty(), "{:?}", a.diags);
  let point = s("struct Point { x: i64, y: i64 }");
  let local = |line: &str, ty: &str| (s(line), NameKind::Local, Some(s(ty)));

  // Declarations refer to themselves.
  assert_eq!(at(&a, "Point", 0), (point.clone(), NameKind::Type, None));
  assert_eq!(
    at(&a, "shift", 0),
    (
      s("fn shift(p: Point, by: i64): Point {"),
      NameKind::Func,
      None
    )
  );
  // Types in a signature and a struct literal.
  assert_eq!(at(&a, "Point", 2).1, NameKind::Type);
  assert_eq!(at(&a, "Point", 4).0, point);
  // Fields, in a literal and read.
  assert_eq!(
    at(&a, "x", 1),
    (point.clone(), NameKind::Field, Some(s("i64")))
  );
  assert_eq!(at(&a, "x", 2).1, NameKind::Field);
  // Parameters and variables, with their types.
  let main_p = "let p = Point { x: ORIGIN, y: 2 }";
  assert_eq!(
    at(&a, "p", 1),
    local("fn shift(p: Point, by: i64): Point {", "Point")
  );
  assert_eq!(at(&a, "p", 3), local(main_p, "Point"));
  assert_eq!(at(&a, "p", 4), local(main_p, "Point"));
  // A constant, a global, a call, and a variant, constructed and matched.
  assert_eq!(at(&a, "ORIGIN", 1).1, NameKind::Const);
  assert_eq!(at(&a, "count", 1).1, NameKind::Global);
  assert_eq!(
    at(&a, "shift", 1).0,
    s("fn shift(p: Point, by: i64): Point {")
  );
  assert_eq!(at(&a, "Dot", 1), (s("Dot(Point)"), NameKind::Variant, None));
  assert_eq!(at(&a, "Dot", 2).0, s("Dot(Point)"));
  assert_eq!(at(&a, "Shape", 1).1, NameKind::Type);
  // A match binding, and a variable a closure captures.
  assert_eq!(at(&a, "q", 1), local("Shape.Dot(q) => print(q.x)", "Point"));
  assert_eq!(at(&a, "p", 5), local(main_p, "Point"));
  // A function of the prelude that each call is written in place of.
  assert_eq!(
    at(&a, "print", 0),
    (s("@builtin fn print[T: Str](x: T)"), NameKind::Func, None)
  );
  // The types the compiler supplies, and their fields.
  let vec = s("@builtin struct Vec[T] {");
  assert_eq!(at(&a, "Vec", 0), (vec, NameKind::Type, None));
  assert_eq!(
    at(&a, "len", 0),
    (s("len: i64"), NameKind::Field, Some(s("i64")))
  );
  assert_eq!(
    at(&a, "value", 0),
    (s("value: T"), NameKind::Field, Some(s("Point")))
  );
  // A variable holding a function, called.
  assert_eq!(
    at(&a, "add", 1),
    local(
      "let add = fn(n: i64): i64 { return n + p.y }",
      "escaping fn(i64): i64"
    )
  );
}

#[test]
fn names_are_found_in_a_program_with_errors() {
  let src = SRC.replace("count = add(1)", "count = add(true)");
  let a = analyse(&src);
  assert!(!a.diags.is_empty());
  assert!(a.names.iter().any(|u| u.kind == NameKind::Func));
}

#[test]
fn no_names_when_a_file_does_not_parse() {
  let a = analyse("fn main( {");
  assert!(!a.diags.is_empty());
  assert!(a.names.is_empty());
}

#[test]
fn operators_refer_to_the_functions_they_call() {
  let src = "\
struct V { x: i64 }

fn op_add(a: V, b: V): V { return V { x: a.x + b.x } }
fn op_neg(a: V): V { return V { x: -a.x } }
fn eq(a: V, b: V): bool { return a.x == b.x }

fn main() {
  var v = V { x: 1 }
  v = v + -v
  v += v
  print(v == v)
}
";
  let a = analyse(src);
  assert!(a.diags.is_empty(), "{:?}", a.diags);
  let func = |line: &str| (s(line), NameKind::Func, None);
  let add = "fn op_add(a: V, b: V): V { return V { x: a.x + b.x } }";
  // The `+` of `i64`s calls nothing; the second `+` is of `V`s.
  assert_eq!(at_in(&a, src, "+", 1), func(add));
  assert_eq!(
    at_in(&a, src, "-", 1),
    func("fn op_neg(a: V): V { return V { x: -a.x } }")
  );
  assert_eq!(at_in(&a, src, "+=", 0), func(add));
  assert_eq!(
    at_in(&a, src, "==", 1),
    func("fn eq(a: V, b: V): bool { return a.x == b.x }")
  );
}
