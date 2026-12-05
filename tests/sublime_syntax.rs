//! The Sublime syntax in `editors/sublime` against the compiler: its list of
//! reserved words is the lexer's.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[test]
fn the_reserved_words_are_the_lexers_keywords() {
  let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("editors/sublime/Pithy.sublime-syntax");
  let syntax = fs::read_to_string(&path).unwrap();
  let line = syntax
    .lines()
    .find_map(|l| l.trim().strip_prefix("reserved: "))
    .expect("a `reserved` variable");
  let listed: BTreeSet<&str> = line.trim_matches('\'').split('|').collect();
  let keywords: BTreeSet<&str> = pithy::lexer::keywords().collect();
  assert_eq!(
    listed,
    keywords,
    "`reserved` in {} should list exactly the keywords in src/lexer.rs",
    path.display()
  );
}
