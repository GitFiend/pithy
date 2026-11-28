-- Pithy for Neovim 0.11 or later, with nvim-treesitter (main branch) and
-- lazy.nvim.
--
-- Copy to ~/.config/nvim/lua/plugins/pithy.lua and set `pithy_path` to this
-- repo's editors/tree-sitter-pithy. Then run :TSInstall pithy, and again
-- after changing the grammar.

local pithy_path = vim.fn.fnamemodify(vim.fn.expand("~/Repos/pithy/editors/tree-sitter-pithy"), ":p")

vim.filetype.add({ extension = { pithy = "pithy" } })

-- The language server: `cargo install --path lsp` in this repo puts
-- pithy-lsp on the PATH.
vim.lsp.config("pithy", {
  cmd = { "pithy-lsp" },
  filetypes = { "pithy" },
  root_markers = { "pithy.mod", ".git" },
})
vim.lsp.enable("pithy")

-- nvim-treesitter reloads its parser list before installing (User TSUpdate),
-- so the parser is registered again there.
local function register_pithy_parser()
  require("nvim-treesitter.parsers").pithy = {
    install_info = {
      path = pithy_path,
      queries = "queries",
    },
  }
end

return {
  {
    "nvim-treesitter/nvim-treesitter",
    init = function()
      vim.api.nvim_create_autocmd("User", {
        pattern = "TSUpdate",
        callback = register_pithy_parser,
      })
    end,
    opts = function(_, opts)
      register_pithy_parser()
      opts.ensure_installed = opts.ensure_installed or {}
      vim.list_extend(opts.ensure_installed, { "pithy" })
    end,
  },
}
