//! What `pithy loc` counts.

use std::fs;
use std::process::{Command, Output};

use pithy::loc::Lines;

/// Writes files to a new directory, and runs `pithy loc` there with `args`.
fn loc(name: &str, files: &[(&str, &str)], args: &[&str]) -> Output {
  let root = std::env::temp_dir().join(format!("pithy-loc-{name}-{}", std::process::id()));
  let _ = fs::remove_dir_all(&root);
  fs::create_dir_all(&root).unwrap();
  for (path, text) in files {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
  }
  let out = Command::new(env!("CARGO_BIN_EXE_pithy"))
    .arg("loc")
    .args(args)
    .current_dir(&root)
    .env_remove("PITHY_DIAG_LOG")
    .output()
    .unwrap();
  let _ = fs::remove_dir_all(&root);
  out
}

fn table(name: &str, files: &[(&str, &str)], args: &[&str]) -> String {
  let out = loc(name, files, args);
  let stderr = String::from_utf8_lossy(&out.stderr);
  assert!(out.status.success() && stderr.is_empty(), "{stderr}");
  String::from_utf8(out.stdout).unwrap()
}

const FILES: &[(&str, &str)] = &[
  (
    "main.pithy",
    "// Starts it.\n\nfn main() {\n  print(\"// text\") // a note\n  \t\n  // the end\n}\n",
  ),
  // Counted whatever is wrong with it, and with no newline at its end.
  ("geom/geom.pithy", "fn (\n\"open"),
  ("geom/geom_test.pithy", "@test fn works() {\n}\n"),
  ("geom/geom.c", "/* Areas,\n   in C. */ int a;\nint b;\n"),
  ("geom/geom.h", "int a;\n"),
  ("geom/geom_test.c", "int c;\n"),
  // Not in a package.
  ("build/out.c", "int d;\n"),
  // One of these is for another system wherever this runs.
  ("os_linux.pithy", "const A = 1\n"),
  ("os_macos.pithy", "const A = 2\n"),
  (".hidden/x.pithy", "const B = 1\n"),
  ("notes.txt", "not code\n"),
];

#[test]
fn a_directory_with_its_tests_apart() {
  let expected = "            | Files | Code | Comments | Blank | Total
------------|-------|------|----------|-------|------
Pithy       |     4 |    7 |        2 |     2 |    11
Pithy tests |     1 |    2 |        0 |     0 |     2
C           |     2 |    3 |        1 |     0 |     4
C tests     |     1 |    1 |        0 |     0 |     1
------------|-------|------|----------|-------|------
Total       |     8 |   13 |        3 |     2 |    18
";
  assert_eq!(table("dir", FILES, &[]), expected);
}

#[test]
fn by_file_lists_the_most_code_first() {
  let expected = "                 | Files | Code | Comments | Blank | Total
-----------------|-------|------|----------|-------|------
geom/geom.c      |       |    2 |        1 |     0 |     3
geom/geom.pithy  |       |    2 |        0 |     0 |     2
geom/geom.h      |       |    1 |        0 |     0 |     1
geom/geom_test.c |       |    1 |        0 |     0 |     1
-----------------|-------|------|----------|-------|------
Pithy            |     1 |    2 |        0 |     0 |     2
C                |     2 |    3 |        1 |     0 |     4
C tests          |     1 |    1 |        0 |     0 |     1
-----------------|-------|------|----------|-------|------
Total            |     4 |    6 |        1 |     0 |     7
";
  let files: Vec<_> = (FILES.iter().copied())
    .filter(|(name, _)| name.starts_with("geom/") && !name.ends_with("_test.pithy"))
    .collect();
  assert_eq!(table("files", &files, &["--by-file"]), expected);
}

#[test]
fn one_file() {
  for (file, row) in [
    (
      "main.pithy",
      "\nPithy |     1 |    3 |        2 |     2 |     7\n",
    ),
    (
      "geom/geom.c",
      "\nC     |     1 |    2 |        1 |     0 |     3\n",
    ),
    // Not in a package, but asked for.
    (
      "build/out.c",
      "\nC     |     1 |    1 |        0 |     0 |     1\n",
    ),
  ] {
    let out = table("file", FILES, &[file]);
    assert!(out.contains(row), "{out}");
  }
}

#[test]
fn comments_and_strings_in_c() {
  // Each line, and whether it is code, a comment or blank.
  let c = [
    ("/* one", '/'),
    ("", ' '),
    ("  \"two */", '/'),
    ("/* a */ int x; /* b", 'c'),
    ("*/ /* c */ // d", '/'),
    ("char *s = \"/* no\"; char q = '\"'; // \"", 'c'),
    ("char *t = \"\\\"/*\";", 'c'),
    ("char *u = \"a \\", 'c'),
    ("// still a string\";", 'c'),
    ("// a comment \\", '/'),
    ("that goes on", '/'),
    ("#error don't", 'c'),
    ("/**/", '/'),
    ("/*/ open", '/'),
    ("*/", '/'),
    ("int y = 4 / 2;", 'c'),
    ("\t", ' '),
  ];
  let mut text = String::new();
  let mut expected = Lines::default();
  for (line, kind) in c {
    text += line;
    text.push('\n');
    match kind {
      'c' => expected.code += 1,
      '/' => expected.comments += 1,
      _ => expected.blank += 1,
    }
    assert_eq!(Lines::of_c(&text), expected, "{line}");
  }
  assert_eq!(Lines::of_c(&text.replace('\n', "\r\n")), expected);
}

#[test]
fn nothing_to_count_is_an_error() {
  for (name, args, expected) in [
    (
      "empty",
      &[][..],
      "the current directory has no .pithy files\n",
    ),
    ("missing", &["gone.pithy"], "cannot read gone.pithy: "),
  ] {
    let out = loc(name, &[], args);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.starts_with(expected), "{stderr}");
  }
}
