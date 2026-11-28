# tree-sitter-pithy

A [Tree-sitter](https://tree-sitter.github.io) grammar for Pithy, for highlighting, folding and indenting in editors such as Zed and Neovim.

`grammar.js` follows `src/lexer.rs` and `src/parser.rs`. It is looser than the compiler where that does not change the highlighting: it accepts some programs the compiler rejects, but it should parse every program the compiler accepts.

## Newlines

A statement ends at a newline, and the compiler's lexer emits a newline token only where a statement could end. Here `\n` is a token wherever the grammar accepts one and whitespace everywhere else, which gives the same result: a line goes on after an operator, or inside `(` and `[`.

`name {` is a struct literal, or a block after the head of `if`, `while`, `for` or `match`. The compiler decides from the context; this grammar declares a conflict, tries both, and keeps the one whose contents parse.

## Working on it

`src/` is generated. Regenerate it after changing `grammar.js`, and commit it with the grammar, since editors build the parser from `src/parser.c`.

```sh
tree-sitter generate   # grammar.js -> src/
tree-sitter test       # test/corpus/*.txt
tree-sitter parse ../../examples/calc.pithy
tree-sitter highlight --grammar-path . ../../examples/calc.pithy
```

To check that every Pithy file in the repo parses:

```sh
find ../.. -name '*.pithy' -not -path '*/target/*' -not -path '*/err_*' \
  | xargs tree-sitter parse --quiet --stat
```

## Queries

`queries/` uses nvim-treesitter's capture names (`@keyword.function`, `@variable.member`, ...). Editors with other conventions, such as Zed, need their own copy.
