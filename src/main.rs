use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

const USAGE: &str =
  "usage: pithy <command> <file.pithy | dir> [C inputs] [options] [-- program arguments]

A directory is one program: every .pithy file in it, compiled together.
The .c files of the program's packages are compiled and linked with it,
and so are the C libraries their `link \"name\"` lines name.

commands:
  build     compile to an executable
  run       compile, then run the program
  emit-c    print the generated C
  doc       print documentation: `pithy doc` says of what

C inputs, for `build` and `run`: C sources, objects and libraries
(.c, .o, .a, .so, .dylib) to compile and link with the program.

options:
  -o <path>     output path for `build` (default: the source name without its extension)
  -l<name>      link the C library `name`, as `-lm`
  -L<dir>       look for libraries in `dir`
  --sanitize    build with AddressSanitizer and UndefinedBehaviorSanitizer
  -- <args>     for `run`: pass the rest of the arguments to the program

The C compiler is taken from $CC, or `cc` if unset.";

fn main() -> ExitCode {
  match run() {
    Ok(code) => code,
    Err(msg) => {
      eprint!("{msg}");
      if !msg.ends_with('\n') {
        eprintln!();
      }
      ExitCode::from(1)
    }
  }
}

fn run() -> Result<ExitCode, String> {
  let mut command = None;
  let mut input = None;
  let mut output = None;
  let mut sanitize = false;
  // Passed on to the C compiler after the generated C, in order.
  let mut link: Vec<String> = Vec::new();
  let mut program_args: Vec<String> = Vec::new();
  let mut args = env::args().skip(1);
  while let Some(arg) = args.next() {
    match arg.as_str() {
      "--" => {
        program_args.extend(args.by_ref());
        break;
      }
      "-o" => output = Some(PathBuf::from(args.next().ok_or("`-o` needs a path")?)),
      "--sanitize" => sanitize = true,
      "-l" | "-L" => {
        let value = args.next().ok_or(format!("`{arg}` needs a value"))?;
        link.push(format!("{arg}{value}"));
      }
      _ if arg.len() > 2 && (arg.starts_with("-l") || arg.starts_with("-L")) => link.push(arg),
      "-h" | "--help" => return Err(USAGE.to_string()),
      _ if arg.starts_with('-') => return Err(format!("unknown option `{arg}`\n\n{USAGE}")),
      _ if command.is_none() => command = Some(arg),
      _ if input.is_none() => input = Some(PathBuf::from(arg)),
      _ if is_c_input(&arg) => link.push(arg),
      _ => return Err(format!("unexpected argument `{arg}`\n\n{USAGE}")),
    }
  }
  if command.as_deref() == Some("doc") {
    if output.is_some() || sanitize || !link.is_empty() || !program_args.is_empty() {
      return Err(format!(
        "`doc` takes one thing to describe and no options\n\n{USAGE}"
      ));
    }
    let text = pithy::doc::doc(input.as_deref().and_then(Path::to_str))?;
    // A reader such as `head` may close the pipe early.
    let _ = std::io::stdout().write_all(text.as_bytes());
    return Ok(ExitCode::SUCCESS);
  }
  let (Some(command), Some(input)) = (command, input) else {
    return Err(USAGE.to_string());
  };

  let packages = pithy::load(&input)?;
  let c_source = pithy::compile(&input.to_string_lossy(), &packages)?;
  // The `.c` files of the program's packages come before the C inputs
  // given on the command line.
  let package_c = packages
    .iter()
    .flat_map(|p| &p.c_files)
    .map(|f| f.to_string_lossy().into_owned());
  link.splice(0..0, package_c);

  if !program_args.is_empty() && command != "run" {
    return Err(format!("only `run` takes program arguments\n\n{USAGE}"));
  }
  let compiler = env::var("CC").unwrap_or_else(|_| "cc".to_string());
  let libraries = || {
    let all: Vec<pithy::link::Library> = packages
      .iter()
      .flat_map(|p| p.links.iter().cloned())
      .collect();
    pithy::link::resolve(&all, &compiler)
  };
  match command.as_str() {
    "emit-c" => {
      print!("{c_source}");
      Ok(ExitCode::SUCCESS)
    }
    "build" => {
      // A directory builds into the current one, named after it.
      let exe = output.unwrap_or_else(|| match input.is_dir() {
        true => {
          // `.` and `..` name no directory until resolved.
          let full = input.canonicalize().unwrap_or_else(|_| input.clone());
          PathBuf::from(full.file_name().unwrap_or(input.as_os_str()))
        }
        false => input.with_extension(""),
      });
      if exe.is_dir() {
        return Err(format!(
          "cannot write the program to {}, which is a directory; choose a path with `-o`",
          exe.display()
        ));
      }
      cc(&c_source, &exe, sanitize, &link, &libraries()?)?;
      Ok(ExitCode::SUCCESS)
    }
    "run" => {
      let exe = env::temp_dir().join(format!("pithy-{}", std::process::id()));
      cc(&c_source, &exe, sanitize, &link, &libraries()?)?;
      let status = Command::new(&exe).args(&program_args).status();
      let _ = fs::remove_file(&exe);
      let status = status.map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
      // A program killed by a signal has no exit code.
      Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
    }
    other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
  }
}

fn is_c_input(arg: &str) -> bool {
  Path::new(arg)
    .extension()
    .is_some_and(|e| matches!(e.to_str(), Some("c" | "o" | "a" | "so" | "dylib")))
}

/// Compiles the generated C, then links it with the C inputs and the
/// libraries. The two steps are separate so that a failure is blamed on the
/// right one.
fn cc(
  c_source: &str,
  exe: &Path,
  sanitize: bool,
  link: &[String],
  libraries: &pithy::link::Flags,
) -> Result<(), String> {
  let base = env::temp_dir().join(format!("pithy-{}", std::process::id()));
  let c_path = base.with_extension("c");
  let o_path = base.with_extension("o");
  fs::write(&c_path, c_source).map_err(|e| format!("cannot write {}: {e}", c_path.display()))?;
  let compiler = env::var("CC").unwrap_or_else(|_| "cc".to_string());
  let sanitize_flags: &[&str] = if sanitize {
    &["-g", "-fsanitize=address,undefined"]
  } else {
    &[]
  };
  let status = Command::new(&compiler)
    .args(["-std=c11", "-O1", "-c", "-o"])
    .arg(&o_path)
    .arg(&c_path)
    .args(sanitize_flags)
    .status();
  let _ = fs::remove_file(&c_path);
  let result = match status {
    Ok(s) if s.success() => {
      let status = Command::new(&compiler)
        .args(["-O1", "-o"])
        .arg(exe)
        .arg(&o_path)
        // For the packages' `.c` files, which may include the
        // libraries' headers.
        .args(&libraries.cflags)
        .args(link)
        .args(&libraries.libs)
        // The C library's maths, which the `math` package uses, is
        // apart from the rest of it on Linux.
        .arg("-lm")
        .args(sanitize_flags)
        .status();
      match status {
                Ok(s) if s.success() => Ok(()),
                Ok(_) => Err(
                    "linking failed; if a C function the program declares is missing, add a `link \"name\"` line for the library that defines it"
                        .to_string(),
                ),
                Err(e) => Err(format!("cannot run the C compiler `{compiler}`: {e}")),
            }
    }
    Ok(_) => Err("the C compiler rejected the generated code; this is a bug in pithy".to_string()),
    Err(e) => Err(format!("cannot run the C compiler `{compiler}`: {e}")),
  };
  let _ = fs::remove_file(&o_path);
  result
}
