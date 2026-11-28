# Editor support

- `tree-sitter-pithy/`: the Tree-sitter grammar and queries (highlighting, folds, indents). See its README.
- `zed/`: a Zed extension that uses the grammar.
- `nvim/`: a lazy.nvim spec for nvim-treesitter's main branch.

## Zed

Zed builds the grammar from a git commit, so the grammar must be committed first.

```sh
editors/zed/configure.sh
```

This writes `editors/zed/extension.toml`, pointing at this repo's `HEAD` through a `file://` URL, and generates `languages/pithy/highlights.scm` from the grammar's queries, renamed to Zed's capture names. Both files are ignored by git, since they depend on the checkout.

Then in Zed run `zed: install dev extension` and pick `editors/zed`. After changing the grammar or its queries, commit, run `configure.sh` again, and rebuild the extension from the Extensions page.

## Neovim

Copy `nvim/pithy.lua` to `~/.config/nvim/lua/plugins/`, set `pithy_path` in it to `editors/tree-sitter-pithy`, restart, and run `:TSInstall pithy`. The queries are linked rather than copied, so changes to them show up when a file is reopened. A change to `grammar.js` needs `tree-sitter generate` and `:TSInstall pithy` again.
