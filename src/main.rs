use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

const USAGE: &str = "usage: pithy <command> <file.pithy> [options]

commands:
  build     compile to an executable
  run       compile, then run the program
  emit-c    print the generated C

options:
  -o <path>     output path for `build` (default: the source name without its extension)
  --sanitize    build with AddressSanitizer and UndefinedBehaviorSanitizer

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
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" => output = Some(PathBuf::from(args.next().ok_or("`-o` needs a path")?)),
            "--sanitize" => sanitize = true,
            "-h" | "--help" => return Err(USAGE.to_string()),
            _ if arg.starts_with('-') => return Err(format!("unknown option `{arg}`\n\n{USAGE}")),
            _ if command.is_none() => command = Some(arg),
            _ if input.is_none() => input = Some(PathBuf::from(arg)),
            _ => return Err(format!("unexpected argument `{arg}`\n\n{USAGE}")),
        }
    }
    let (Some(command), Some(input)) = (command, input) else {
        return Err(USAGE.to_string());
    };

    let src =
        fs::read_to_string(&input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let c_source = pithy::compile(&input.to_string_lossy(), &src)?;

    match command.as_str() {
        "emit-c" => {
            print!("{c_source}");
            Ok(ExitCode::SUCCESS)
        }
        "build" => {
            let exe = output.unwrap_or_else(|| input.with_extension(""));
            cc(&c_source, &exe, sanitize)?;
            Ok(ExitCode::SUCCESS)
        }
        "run" => {
            let exe = env::temp_dir().join(format!("pithy-{}", std::process::id()));
            cc(&c_source, &exe, sanitize)?;
            let status = Command::new(&exe).status();
            let _ = fs::remove_file(&exe);
            let status = status.map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
            // A program killed by a signal has no exit code.
            Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
        }
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    }
}

fn cc(c_source: &str, exe: &Path, sanitize: bool) -> Result<(), String> {
    let c_path = env::temp_dir().join(format!("pithy-{}.c", std::process::id()));
    fs::write(&c_path, c_source).map_err(|e| format!("cannot write {}: {e}", c_path.display()))?;
    let compiler = env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut cmd = Command::new(&compiler);
    cmd.args(["-std=c11", "-O1", "-o"]).arg(exe).arg(&c_path);
    if sanitize {
        cmd.args(["-g", "-fsanitize=address,undefined"]);
    }
    let status = cmd.status();
    let _ = fs::remove_file(&c_path);
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => {
            Err("the C compiler rejected the generated code; this is a bug in pithy".to_string())
        }
        Err(e) => Err(format!("cannot run the C compiler `{compiler}`: {e}")),
    }
}
