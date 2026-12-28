//! The declarations a program's C files share, split so that each file has
//! only those it needs: the ones its code names, the ones those name, and so
//! on. A file whose text stays the same is not compiled again, so a change to
//! a constant, a type or a signature compiles only the files that reach it.
//!
//! The split reads the C text that `cgen` wrote rather than having every
//! place there that writes a name note it, since one that forgot would go
//! unseen until some program needed it. It knows only the forms that `cgen`
//! writes: a `typedef`, a `struct`, a variable, a prototype and a function.
//! It errs towards too much: a field or a local that has the name of a
//! declaration brings it in.

use std::collections::{HashMap, HashSet};

/// Declarations, in the order they have to stay in.
pub struct Decls<'a> {
  items: Vec<Item<'a>>,
  /// The items that declare each name. A prototype and the function it is
  /// of, or a `struct` that is declared and then defined, are two.
  by_name: HashMap<&'a str, Vec<usize>>,
}

struct Item<'a> {
  /// With the comment and the blank lines before it.
  text: &'a str,
  /// Every name in it, its own included.
  names: HashSet<&'a str>,
}

impl<'a> Decls<'a> {
  pub fn new(text: &'a str) -> Decls<'a> {
    let mut decls = Decls {
      items: Vec::new(),
      by_name: HashMap::new(),
    };
    let mut start = 0;
    let mut item: Vec<&str> = Vec::new();
    let mut depth = 0;
    let mut tokens = Tokens { text, at: 0 };
    while let Some(token) = tokens.next() {
      item.push(token);
      match token {
        "{" | "(" | "[" => depth += 1,
        "}" | ")" | "]" => depth -= 1,
        _ => {}
      }
      // A function ends with its body, and anything else with a `;`.
      let ends = depth == 0 && (token == ";" || token == "}" && is_function(&item));
      if ends {
        decls.add(&text[start..tokens.at], &item);
        start = tokens.at;
        item.clear();
      }
    }
    debug_assert!(item.is_empty(), "a declaration has no end: {item:?}");
    decls
  }

  fn add(&mut self, text: &'a str, tokens: &[&'a str]) {
    for name in declared(tokens) {
      self.by_name.entry(name).or_default().push(self.items.len());
    }
    let names = tokens.iter().copied().filter(|t| is_name(t)).collect();
    self.items.push(Item { text, names });
  }

  /// The text of the declarations that `code` needs.
  pub fn needed_by(&self, code: &str) -> String {
    let mut needed = vec![false; self.items.len()];
    let mut seen: HashSet<&str> = HashSet::new();
    let mut names: Vec<&str> = Tokens { text: code, at: 0 }
      .filter(|t| is_name(t))
      .collect();
    while let Some(name) = names.pop() {
      if !seen.insert(name) {
        continue;
      }
      for &i in self.by_name.get(name).into_iter().flatten() {
        if !needed[i] {
          needed[i] = true;
          names.extend(&self.items[i].names);
        }
      }
    }
    let items = self.items.iter().zip(needed);
    let mut text: String = items.filter(|(_, n)| *n).map(|(i, _)| i.text).collect();
    text.push('\n');
    text
  }
}

fn is_name(token: &str) -> bool {
  token.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

/// Whether a declaration that ends in `}` is a function: a `struct` has its
/// name before the `{`, and a function its parameters.
fn is_function(item: &[&str]) -> bool {
  let body = item.iter().position(|t| *t == "{");
  body.is_some_and(|i| i > 0 && item[i - 1] == ")")
}

/// The names a declaration declares.
fn declared<'a>(item: &[&'a str]) -> Vec<&'a str> {
  let body = item.iter().position(|t| *t == "{");
  let is_type = matches!(item[0], "typedef" | "struct" | "union");
  let mut names = Vec::new();
  if is_type && let Some(body) = body {
    // `struct tag {`; the `struct` of a `typedef` may have none.
    names.extend(Some(item[body - 1]).filter(|t| *t != "struct" && *t != "union"));
  }
  if item[0] == "typedef" {
    // `typedef struct tag *name;`, whose `tag` another item defines, or
    // `typedef type (*name)(parameters);`.
    let pointer = item.windows(2).position(|w| w == ["(", "*"]);
    names.push(match pointer {
      Some(i) if body.is_none() => item[i + 2],
      _ => item[item.len() - 2],
    });
  } else if !(is_type && body.is_some()) {
    // A function is named before its parameters, and a variable before the
    // `;`.
    let end = item.iter().position(|t| *t == "(");
    names.push(item[end.unwrap_or(item.len() - 1) - 1]);
  }
  names
}

/// The tokens of C: names and numbers whole, and any other character by
/// itself. Comments, strings and characters are left out.
struct Tokens<'a> {
  text: &'a str,
  at: usize,
}

impl<'a> Iterator for Tokens<'a> {
  type Item = &'a str;

  fn next(&mut self) -> Option<&'a str> {
    let bytes = self.text.as_bytes();
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    loop {
      let start = self.at;
      let rest = &bytes[start..];
      let first = *rest.first()?;
      let past = |end: Option<usize>, len: usize| end.map_or(bytes.len(), |i| start + i + len);
      if rest.starts_with(b"//") {
        self.at = past(rest.iter().position(|b| *b == b'\n'), 1);
      } else if rest.starts_with(b"/*") {
        self.at = past(self.text[start..].find("*/"), 2);
      } else if first == b'"' || first == b'\'' {
        let mut end = start + 1;
        while end < bytes.len() && bytes[end] != first {
          end += if bytes[end] == b'\\' { 2 } else { 1 };
        }
        self.at = (end + 1).min(bytes.len());
      } else if word(&first) {
        let len = rest.iter().position(|b| !word(b)).unwrap_or(rest.len());
        self.at = start + len;
        return Some(&self.text[start..self.at]);
      } else {
        // A character of several bytes is only in a comment or a string.
        self.at = start + 1;
        if first.is_ascii() && !first.is_ascii_whitespace() {
          return Some(&self.text[start..self.at]);
        }
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const DECLS: &str = r#"typedef struct Vec_P_buf *Vec_P;
typedef struct __attribute__((packed)) P {
    Num f_x;
} P;
typedef struct { Num data[3]; } Arr;
typedef struct { void (*fn)(void *, P); void *env; } Fn;
typedef void (*CFn)(P);
typedef struct Num Num;
struct Vec_P_buf { size_t count; P items[]; };
extern struct Vec_P_buf g_all;
extern _Thread_local bool busy;

extern Num p_get(P x) PITHY_SYM("get");
static inline void put(P *v);

// Not `p_get`; it's "odd.
static inline void put(P *v) {
    if (v) { print("}; p_get \" {", '"'); }
}
"#;

  fn needed(code: &str) -> Vec<String> {
    let all = Decls::new(DECLS);
    let text = all.needed_by(code);
    let kept = Decls::new(&text);
    let lines = |i: &Item| i.text.trim().lines().last().unwrap().to_string();
    kept.items.iter().map(lines).collect()
  }

  #[test]
  fn every_declaration_is_one_item() {
    let all = Decls::new(DECLS);
    assert_eq!(all.items.len(), 12);
    let text: String = all.items.iter().map(|i| i.text).collect();
    assert_eq!(text.trim(), DECLS.trim());
    let mut names: Vec<&str> = all.by_name.keys().copied().collect();
    names.sort_unstable();
    assert_eq!(
      names,
      [
        "Arr",
        "CFn",
        "Fn",
        "Num",
        "P",
        "Vec_P",
        "Vec_P_buf",
        "busy",
        "g_all",
        "p_get",
        "put"
      ]
    );
  }

  #[test]
  fn what_is_named_brings_what_it_names() {
    assert_eq!(needed("Num x;"), ["typedef struct Num Num;"]);
    assert_eq!(
      needed("Arr x;"),
      [
        "typedef struct { Num data[3]; } Arr;",
        "typedef struct Num Num;"
      ]
    );
    // The prototype and the function, and not what only a string names.
    assert_eq!(
      needed("put(0);"),
      [
        "} P;",
        "typedef struct Num Num;",
        "static inline void put(P *v);",
        "}"
      ]
    );
  }

  #[test]
  fn a_comment_or_a_string_names_nothing() {
    assert!(needed("// Num\n/* P */ \"Arr\" 'P'").is_empty());
  }
}
