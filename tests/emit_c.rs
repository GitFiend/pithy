//! What the C that `pithy emit-c` writes allocates: places where a value
//! the program cannot keep is put in the function's frame, not on the heap.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// The C body of `main` for a program.
fn main_c(name: &str, program: &str) -> String {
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
  assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
  let c = String::from_utf8(out.stdout).unwrap();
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
