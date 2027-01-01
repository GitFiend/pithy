//! What the C that `pithy emit-c` writes allocates and checks: places where a
//! value the program cannot keep is put in the function's frame, not on the
//! heap, and checks that move out of loops.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// The C for a program.
fn whole_c(name: &str, program: &str) -> String {
  let dir = std::env::temp_dir().join(format!("pithy-emit-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).unwrap();
  let file: PathBuf = dir.join("main.pithy");
  fs::write(&file, program).unwrap();
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("emit-c")
    .arg(&file)
    .output()
    .unwrap();
  assert!(
    out.status.success(),
    "{}",
    String::from_utf8_lossy(&out.stderr)
  );
  String::from_utf8(out.stdout).unwrap()
}

/// The C body of `main` for a program.
fn main_c(name: &str, program: &str) -> String {
  let c = whole_c(name, program);
  let start = c.find("void p_main(void) {").expect("a `main`");
  let end = start + c[start..].find("\n}\n").unwrap();
  c[start..end].to_string()
}

#[test]
fn a_literal_lent_to_c_is_not_on_the_heap() {
  let body = main_c(
    "lent",
    r#"
struct Entry { binding: u32, size: u64 }
struct Desc { count: usize, entries: ptr[Entry] }

extern fn take(d: ptr[Desc]): i64
extern fn sum(xs: ptr[i32], n: usize): i64

fn main() {
  print(take(Desc { count: 2, entries: [Entry { binding: 1, size: 4 }, Entry { binding: 2, size: 8 }] }))
  print(sum([1, 2, 3], 3))
}
"#,
  );
  assert!(!body.contains("vec_alloc"), "{body}");
  assert!(body.contains("Arr_Entry_2"), "{body}");
  assert!(body.contains("Arr_i32_3"), "{body}");
}

#[test]
fn a_literal_looped_over_is_not_on_the_heap() {
  let body = main_c(
    "looped",
    r#"
fn main() {
  var total = 0
  for x in [1, 2, 3, 4] {
    total += x
  }
  for i, s in ["a", "b"] {
    print(s + i.str())
  }
  print(total)
}
"#,
  );
  assert!(!body.contains("vec_alloc"), "{body}");
}

#[test]
fn a_part_read_in_its_statement_is_a_view() {
  let body = main_c(
    "views",
    r#"
extern fn data(): ptr[i64]

fn total(v: Vec[i64]): i64 {
  var t = 0
  for x in v {
    t += x
  }
  return t
}

fn main() {
  var v: Vec[i64] = []
  let p = data()
  v.append(unsafe { p[0..4] })
  for i in 0..10 {
    v.push(i)
  }
  print(total(v[2..5]))
  print(v[1..].contains(3))
  for x in v[..4] {
    print(x)
  }
  print(v[3..].len)
  print(v[1..3] == v[2..4])
  let fixed: [i64; 2] = [1, 2]
  print(total(fixed))
  print(total([3, 4, 5]))
}
"#,
  );
  assert!(!body.contains("vec_alloc"), "{body}");
  assert!(!body.contains("retain"), "{body}");
  assert!(body.contains("PITHY_BORROWED"), "{body}");
}

#[test]
fn a_stored_part_is_a_copy() {
  let body = main_c(
    "stored",
    r#"
fn main() {
  let v = [1, 2, 3]
  var w = v[1..]
  w.push(4)
  print(w)
}
"#,
  );
  assert!(body.contains("retain_Vec_i64(&"), "{body}");
}

#[test]
fn a_loop_writing_elements_makes_the_buffer_unique_once() {
  let body = main_c(
    "unique_once",
    r#"
fn main() {
  var v = [1, 2, 3]
  for i in 0..v.len { v[i] = v[i] * 2 }
  print(v[0])
}
"#,
  );
  let unique = body.find("vec_unique_Vec_i64(&v").expect(&body);
  assert!(unique < body.find("for (").unwrap(), "{body}");
  assert!(!body.contains("vec_at_mut"), "{body}");
}

#[test]
fn a_loop_that_could_share_the_buffer_checks_each_write() {
  let body = main_c(
    "unique_each",
    r#"
var kept: Vec[Vec[i64]] = []

fn keep(v: Vec[i64]) {
  kept.push(v)
}

fn main() {
  var v = [1, 2, 3]
  for i in 0..v.len {
    keep(v)
    v[i] = 0
  }
  print(kept.len)
}
"#,
  );
  assert!(!body.contains("vec_unique"), "{body}");
  assert!(body.contains("vec_at_mut_Vec_i64(&v"), "{body}");
}

#[test]
fn only_what_the_program_reaches_is_in_the_c() {
  let c = whole_c(
    "reached",
    r#"
struct Key { n: i64 }
struct Held { n: i64 }
extern fn each(f: extern fn(i32))

fn hash(k: Key): u64 { return 1 }
fn eq(a: Key, b: Key): bool { return a.n == b.n }
fn drop(mut h: Held) { on_drop() }
fn on_drop() { print("dropped") }
fn from_c(n: i32) { print(n) }
fn from_closure() { print("closure") }
fn from_global() { print("global") }
var act: escaping fn() = from_global
fn unused() { unused_too() }
fn unused_too() { unused() }

fn main() {
  let m = [Key { n: 1 }: 2]
  print(m.has(Key { n: 1 }))
  let h = shared(Held { n: 1 })
  print(h.value.n)
  each(from_c)
  let f = fn() { from_closure() }
  f()
  act()
}
"#,
  );
  for name in [
    "p_hash",
    "p_eq",
    "p_drop",
    "p_on_drop",
    "p_from_c",
    "p_from_closure",
    "p_from_global",
  ] {
    assert!(c.contains(name), "{name} is missing from\n{c}");
  }
  assert!(!c.contains("p_unused"), "{c}");
}

#[test]
fn the_librarys_c_is_called_by_its_own_name() {
  let c = whole_c(
    "std-names",
    r#"
import "math"
import "os"

extern fn labs(x: i64): i64

fn main() {
  print(math.floor(2.5))
  print(math.floor(2.5 as f32))
  print(labs(-3))
  print(os.exists("/"))
}
"#,
  );
  // Clang on macOS does not inline a function called through a label.
  assert!(!c.contains("PITHY_SYM(\"pithy_math_"), "{c}");
  assert!(c.contains("= pithy_math_floor("), "{c}");
  assert!(c.contains("= pithy_math_floorf("), "{c}");
  // Pointers may have other types in the definition, and a program's own
  // `extern fn` may clash with a header.
  assert!(c.contains("PITHY_SYM(\"pithy_os_exists\")"), "{c}");
  assert!(c.contains("PITHY_SYM(\"labs\")"), "{c}");
}

/// The C of a function that gives an `i64`, from its name to its end.
fn fn_c(c: &str, name: &str) -> String {
  // The last mention: a prototype comes first.
  let start = (c.rfind(&format!("\nint64_t p_{name}("))).expect(name);
  let start = start + c[start..].find("{\n").expect("a body");
  let end = start + c[start..].find("\n}\n").unwrap();
  c[start..end].to_string()
}

#[test]
fn a_part_that_is_only_read_is_a_view_in_a_variable_too() {
  let c = whole_c(
    "part-variable",
    r#"
fn size(s: String): i64 { return s.len }

fn read(line: String): i64 {
  let rest = line[1..]
  return size(rest) + size(rest[1..])
}

fn append(line: String): i64 {
  var out = line.len.str()
  out += line[1..]
  return out.len
}

fn changed(line: String): i64 {
  var text = line
  let rest = text[1..]
  text += "x"
  return size(rest) + text.len
}

fn itself(line: String): i64 {
  var text = line
  text += text[1..]
  return text.len
}

fn main() {
  print(read("hello") + append("hello") + changed("hello") + itself("hello"))
}
"#,
  );
  for name in ["read", "append"] {
    let body = fn_c(&c, name);
    assert!(!body.contains("retain"), "{name}: {body}");
  }
  // These need the part as it was.
  for (name, part) in [("changed", "&rest_"), ("itself", "&t")] {
    let body = fn_c(&c, name);
    assert!(
      body.contains(&format!("retain_Vec_u8({part}")),
      "{name}: {body}"
    );
  }
}

#[test]
fn a_part_of_a_field_is_a_view_while_other_fields_change() {
  let c = whole_c(
    "part-field",
    r#"
struct Parser { text: String, out: String, seen: Vec[String] }

fn copy_out(mut p: Parser, a: i64, b: i64): i64 {
  p.out += p.text[a..b]
  return p.out.len
}

fn held(mut p: Parser): i64 {
  let part = p.text[1..]
  p.out += part
  p.seen.reserve(4)
  return part.len
}

fn itself(mut p: Parser): i64 {
  p.out += p.out[1..]
  return p.out.len
}

fn replaced(mut p: Parser): i64 {
  let part = p.text[1..]
  p = Parser { text: "", out: "", seen: [] }
  return part.len
}

fn main() {
  var p = Parser { text: "hello", out: "", seen: [] }
  print(copy_out(mut p, 1, 3) + itself(mut p))
  print(held(mut p) + replaced(mut p))
}
"#,
  );
  for (name, copies) in [
    ("copy_out", false),
    ("held", false),
    ("itself", true),
    ("replaced", true),
  ] {
    let body = fn_c(&c, name);
    assert_eq!(body.contains("retain_Vec_u8("), copies, "{name}: {body}");
  }
}

#[test]
fn a_range_in_an_index_makes_a_view() {
  let c = whole_c(
    "range-index",
    r#"
struct Note { text: String, word: Range }

fn size(s: String): i64 { return s.len }

fn read(line: String, f: Vec[Range]): i64 {
  var out = line.len.str()
  out += line[f[0]]
  for b in line[f[1]] { out += (b as i64).str() }
  let kept = line[f[1]]
  return size(line[f[0]]) + line[f[1]].len + kept.len + out.len
}

fn boxed(n: Shared[Note]): i64 {
  return size(n.value.text[n.value.word])
}

fn main() {
  let n = shared(Note { text: "a b", word: 0..1 })
  print(read("a b", "a b".split_ranges(" ")) + boxed(n))
}
"#,
  );
  let read = fn_c(&c, "read");
  assert!(!read.contains("retain_Vec_u8(&"), "{read}");
  // It holds a count on the text in the box, and still copies no part.
  let boxed = fn_c(&c, "boxed");
  let holds = boxed.matches("retain_Vec_u8(&").count();
  assert_eq!(
    (holds, boxed.matches("PITHY_BORROWED").count()),
    (1, 1),
    "{boxed}"
  );
}

#[test]
fn a_chain_of_plus_is_joined_at_once() {
  let c = whole_c(
    "chain",
    r#"
fn size(s: String): i64 { return s.len }

fn chain(name: String, n: i64): i64 {
  return size("(" + name[1..] + ":" + n.str() + ("," + name) + ")")
}

fn main() {
  print(chain("name", 12))
}
"#,
  );
  let body = fn_c(&c, "chain");
  assert_eq!(body.matches("str_concat(").count(), 1, "{body}");
  for made in ["retain", "str_append", "str_of_int"] {
    assert!(!body.contains(made), "{body}");
  }
}

#[test]
fn a_closure_that_never_leaves_is_not_on_the_heap() {
  let c = whole_c(
    "frame",
    r#"
fn each(v: Vec[i64], f: fn(i64)) { for x in v { f(x) } }

fn called(v: Vec[i64]): i64 {
  let at = fn(k: i64): i64 { return v[k] }
  let both = fn(k: i64): i64 { return at(k) + at(at(k)) }
  var t = 0
  each(v, fn(x) { t += both(x) })
  return t
}

fn before(n: i64): i64 {
  var m = n
  let old = fn(): i64 { return m }
  m += 1
  return old() + m
}

fn kept(n: i64): i64 {
  let add = fn(x: i64): i64 { return x + n }
  let all = [add]
  let f = all[0]
  return f(2)
}

fn main() {
  print(called([0, 1]))
  print(before(1))
  print(kept(1))
}
"#,
  );
  let boxed = |name| fn_c(&c, name).contains("pithy_alloc");
  assert!(!boxed("called"), "{c}");
  assert!(!boxed("before"), "{c}");
  assert!(boxed("kept"), "{c}");
}

#[test]
fn a_field_of_an_element_lent_as_its_last_use_takes_no_count() {
  let c = whole_c(
    "last-field",
    r#"struct Entry { key: String, words: Vec[String] }

fn size(words: Vec[String], mut total: i64) {
  for w in words { total += w.len }
}

fn sum(entries: Vec[Entry]): i64 {
  var total = 0
  for e in entries { size(e.words, mut total) }
  return total
}

fn main() {
  print(sum([Entry { key: "a", words: ["b", "cd"] }]))
}
"#,
  );
  let start = c.find("int64_t p_sum(Vec_Entry entries_0) {").unwrap();
  let body = &c[start..start + c[start..].find("\n}\n").unwrap()];
  assert!(!body.contains("retain"), "{body}");
}

#[test]
fn a_loop_reads_the_length_of_a_vec_once_when_nothing_changes_it() {
  let program = |change: &str| {
    let text = r#"fn work(mut v: Vec[i64], n: i64) {
  var i = n
  while i > 0 {
    v[i] = v[i / 2] + 1
    CHANGE
    i = i / 2
  }
}

fn main() {
  var v = [1, 2, 3]
  work(mut v, 2)
  print(v)
}
"#;
    let c = whole_c("header", &text.replace("CHANGE", change));
    let start = c.find("void p_work(Vec_i64 *v_0, int64_t n_1) {").unwrap();
    let body = &c[start..start + c[start..].find("\n}\n").unwrap()];
    body[body.find("for (;;)").unwrap()..].to_string()
  };
  let quiet = program("");
  assert!(!quiet.contains("v_0"), "{quiet}");
  for change in ["v.push(1)", "v.pop()", "v = [i]", "v.swap(0, 1)"] {
    let looped = program(change);
    assert!(!looped.contains("_data["), "{change}: {looped}");
  }
}
