//! Turns to run a test. `pithy test` runs the test programs of several
//! packages at once, and each runs several of its tests at once, so what
//! limits how many run is here, where it covers all of them.
//!
//! A test program asks for a turn by connecting to a socket. It has the turn
//! from when a byte arrives until its connection closes, which the system
//! does for a program that is killed, so that no turn is ever lost.
//! `test_runner.h` is the other side.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{env, fs, io, thread};

/// The environment variable that gives a test program the socket's path.
pub const VAR: &str = "PITHY_TEST_TURNS";

/// Gives turns until the process ends. Its socket is removed when this is
/// dropped.
pub struct Turns {
  path: PathBuf,
}

impl Turns {
  /// Lets at most `limit` tests run at once.
  pub fn start(limit: usize) -> io::Result<Turns> {
    let path = env::temp_dir().join(crate::cc::unique("turns"));
    // One that a process with the same id left.
    let _ = fs::remove_file(&path);
    let listener = Arc::new(UnixListener::bind(&path)?);
    let turns = Turns { path };
    for _ in 0..limit {
      let listener = Arc::clone(&listener);
      thread::Builder::new().spawn(move || {
        // If accepting fails in every thread, the socket closes, and the
        // test programs go on without turns.
        while let Ok((mut test, _)) = listener.accept() {
          if test.write_all(b"1").is_ok() {
            // The test program sends nothing: this waits for the close.
            let _ = test.read(&mut [0]);
          }
        }
      })?;
    }
    Ok(turns)
  }

  pub fn path(&self) -> &Path {
    &self.path
  }
}

impl Drop for Turns {
  fn drop(&mut self) {
    let _ = fs::remove_file(&self.path);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::os::unix::net::UnixStream;
  use std::time::Duration;

  #[test]
  fn a_turn_is_given_when_another_ends() {
    let turns = Turns::start(1).unwrap();
    let ask = || UnixStream::connect(turns.path()).unwrap();
    let mut first = ask();
    first.read_exact(&mut [0]).unwrap();
    let mut second = ask();
    second
      .set_read_timeout(Some(Duration::from_millis(50)))
      .unwrap();
    assert!(second.read_exact(&mut [0]).is_err());
    drop(first);
    second
      .set_read_timeout(Some(Duration::from_secs(10)))
      .unwrap();
    second.read_exact(&mut [0]).unwrap();
  }
}
