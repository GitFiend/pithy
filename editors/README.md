# Editor support

- `tree-sitter-pithy/`: the Tree-sitter grammar and queries (highlighting, folds, indents). See its README.
- `zed/`: a Zed extension that uses the grammar and starts the language server.
- `nvim/`: a lazy.nvim spec for nvim-treesitter's main branch, which also starts the language server.
- `claude/`: a Claude Code plugin that starts the language server.
- `sublime/`: a Sublime syntax for highlighting, for Sublime Text and for tools built on syntect, such as `bat` and gitfiend.

The language server is `pithy-lsp`, which each editor finds on the `PATH`. Install it from the repo's root, and again after changing the compiler or the server:

```sh
cargo install --path lsp
```

An editor keeps running the server it started, so after installing a new one, restart the server in each editor: in Zed, `editor: restart language server` from the command palette with a Pithy file open; in Neovim 0.12, `:lsp restart`; in Claude Code, start a new session or run `/reload-plugins`.

What needs redoing after a change:

| Changed | Then |
| --- | --- |
| The compiler or the server: anything under `src/` or `lsp/` | `cargo install --path lsp`, and restart the server in each editor. No editor's extension or plugin needs rebuilding, since each finds `pithy-lsp` on the `PATH`. |
| The grammar or its queries, in `tree-sitter-pithy/` | For Zed, commit, run `zed/configure.sh` and rebuild the extension. For Neovim, see below. |
| The highlighting: `tree-sitter-pithy/queries/highlights.scm`, or a keyword in `src/lexer.rs` | Make the same change in `sublime/Pithy.sublime-syntax`; `cargo test --test sublime_syntax` checks its keywords against the lexer's. Then copy it to gitfiend's `crates/core/assets/syntaxes/`, which keeps its own copy. |
| The Zed extension itself: `zed/src/lib.rs`, or what `configure.sh` writes into `extension.toml` | Run `zed/configure.sh` and rebuild the extension. |

## Zed

Zed builds the grammar from a git commit, so the grammar must be committed first.

```sh
editors/zed/configure.sh
```

This writes `editors/zed/extension.toml`, pointing at this repo's `HEAD` through a `file://` URL and naming the language server, and generates `languages/pithy/highlights.scm` from the grammar's queries, renamed to Zed's capture names. Both files are ignored by git, since they depend on the checkout.

Then in Zed run `zed: install dev extension` and pick `editors/zed`. The extension has Rust code, `src/lib.rs`, which starts `pithy-lsp`, so Zed needs Rust installed through rustup to build it. `zed/rust-toolchain.toml` has it built with stable Rust and the `wasm32-wasip2` target, which rustup fetches if it is missing, rather than with the toolchain pinned at the repo's root. After changing the grammar or its queries, commit, run `configure.sh` again, and rebuild the extension from the Extensions page. Rebuilding the extension stops `pithy-lsp`, and Zed starts it again only when a Pithy file needs it, so restart the language server afterwards.

## Neovim

Copy `nvim/pithy.lua` to `~/.config/nvim/lua/plugins/`, set `pithy_path` in it to `editors/tree-sitter-pithy`, restart, and run `:TSInstall pithy`. It needs Neovim 0.11 or later, and starts `pithy-lsp` for `.pithy` files with `vim.lsp.config`, rooted at the nearest `pithy.mod`. The queries are linked rather than copied, so changes to them show up when a file is reopened. A change to `grammar.js` needs `tree-sitter generate` and `:TSInstall pithy` again.

## Claude Code

`claude/` is a plugin whose `.lsp.json` starts `pithy-lsp` for `.pithy` files, so that Claude sees the compiler's errors after each edit and can look up types, definitions and references. Load it for a session with:

```sh
claude --plugin-dir editors/claude
```

To keep it, install it once. `claude/` is also a marketplace of its own, whose `.claude-plugin/marketplace.json` lists the plugin:

```sh
claude plugin marketplace add "$PWD/editors/claude"
claude plugin install pithy@pithy --scope user
```

This enables `pithy@pithy` in `~/.claude/settings.json` for every project. Claude Code reads the plugin from this directory rather than a copy, so a change to `.lsp.json` needs only `/reload-plugins` or a new session.

## Sublime Text, bat and gitfiend

`sublime/Pithy.sublime-syntax` is a regular-expression grammar that follows the Tree-sitter queries. It can match them closely because nothing in Pithy spans lines: comments are `//` only, and a string or character ends on its line. Where the queries go by the parse tree, it goes by what is around a name instead: a name before `(` is a call, a name before `:` in the parameters of a `fn` is a parameter, and each name in an `enum`'s braces is a variant.

For Sublime Text, copy or link the file into your `Packages/User` folder. For `bat`, copy it into `$(bat --config-dir)/syntaxes` and run `bat cache --build`. gitfiend builds in its own copy, so it needs copying there after a change, as in the table above.
