//! Starts `pithy-lsp`, the Pithy language server, for Pithy files.

use zed_extension_api::{self as zed, LanguageServerId, Result};

struct Pithy;

impl zed::Extension for Pithy {
  fn new() -> Self {
    Pithy
  }

  fn language_server_command(
    &mut self,
    _id: &LanguageServerId,
    worktree: &zed::Worktree,
  ) -> Result<zed::Command> {
    let command = worktree.which("pithy-lsp").ok_or(
      "pithy-lsp is not on the PATH; install it with `cargo install --path lsp` in the pithy repo",
    )?;
    Ok(zed::Command {
      command,
      args: Vec::new(),
      env: Vec::new(),
    })
  }
}

zed::register_extension!(Pithy);
