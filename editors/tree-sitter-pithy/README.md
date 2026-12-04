# tree-sitter-pithy

A [Tree-sitter](https://tree-sitter.github.io) grammar for Pithy, for highlighting, folding and indenting in editors such as Zed and Neovim.

`grammar.js` follows `src/lexer.rs` and `src/parser.rs`. It is looser than the compiler where that does not change the highlighting: it accepts some programs the compiler rejects, but it should parse every program the compiler accepts.

## Newlines

A statement ends at a newline, and the compiler's lexer emits a newline token only where a statement could end. Here `\n` is a token wherever the grammar accepts one and whitespace everywhere else, which gives the same result: a line goes on after an operator, or inside `(` and `[`.

`name {` is a struct literal, or a block after the head of `if`, `while`, `for` or `match`. The compiler decides from the context; this grammar declares a conflict, tries both, and keeps the one whose contents parse.

## Working on it

`src/` is generated. Regenerate it after changing `grammar.js`, and commit it with the grammar, since editors build the parser from `src/parser.c`.

The CLI is pinned in `cli-version`, because another version generates a different parser: Homebrew's 0.24, for one, makes an older ABI. Build it with cargo into `.cli` here, which git ignores; it evaluates `grammar.js` with its own JavaScript engine, so it needs neither Node nor npm:

```sh
cargo install tree-sitter-cli --locked --version "$(cat cli-version)" --root .cli
.cli/bin/tree-sitter generate     # grammar.js -> src/
git checkout src/tree_sitter      # generate rewrites these headers
.cli/bin/tree-sitter test         # test/corpus/*.txt
.cli/bin/tree-sitter parse ../../examples/calc/main.pithy
.cli/bin/tree-sitter highlight --grammar-path . ../../examples/calc/main.pithy
```

To move to a new version, change `cli-version`, install again, and regenerate.

`cargo test --test grammar`, at the root, checks that `src/` is what `grammar.js` generates, that `tree-sitter test` passes, and that every Pithy file in the repo that the compiler parses parses here too. It runs the CLI in `.cli`, or the one `TREE_SITTER` names; without one, it passes and says it skipped them.

## Queries

`queries/` uses nvim-treesitter's capture names (`@keyword.function`, `@variable.member`, ...). `editors/zed/configure.sh` makes Zed's copy from them.
