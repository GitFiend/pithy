//! The system and processor a program is built for, which need not be those
//! the compiler runs on.

/// The operating systems a file can be for, by the end of its name, as in
/// `window_macos.pithy` or `glue_linux.c`.
pub const OSES: [&str; 3] = ["linux", "macos", "windows"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
  /// One of `OSES`.
  pub os: &'static str,
  /// As Rust names it, such as `x86_64` or `aarch64`.
  pub arch: &'static str,
}

/// The one target that can be built for from another system.
pub const WINDOWS: Target = Target {
  os: "windows",
  arch: "x86_64",
};

impl Target {
  /// What the compiler itself runs on.
  pub const HOST: Target = Target {
    os: if cfg!(target_os = "macos") {
      "macos"
    } else if cfg!(target_os = "windows") {
      "windows"
    } else {
      "linux"
    },
    arch: std::env::consts::ARCH,
  };

  /// The target `--target` names, such as `windows-x86_64`.
  pub fn parse(name: &str) -> Result<Target, String> {
    [Target::HOST, WINDOWS]
      .into_iter()
      .find(|t| t.to_string() == name)
      .ok_or_else(|| {
        let mut known = Target::HOST.to_string();
        if Target::HOST != WINDOWS {
          known += &format!("` and `{WINDOWS}");
        }
        format!("unknown target `{name}`; this compiler builds for `{known}`")
      })
  }

  pub fn is_windows(self) -> bool {
    self.os == "windows"
  }

  pub fn is_macos(self) -> bool {
    self.os == "macos"
  }
}

impl std::fmt::Display for Target {
  fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
    write!(f, "{}-{}", self.os, self.arch)
  }
}
