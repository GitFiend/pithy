# Pithy

Pithy is a small systems language that compiles to C. Every type is a value, parameters borrow, and mutation through a parameter is marked with `mut` at both the declaration and the call. The memory model, and the design of the rest of the language, are described in [the design document](design.md).

The compiler is written in Rust. It covers the value core of that document, the copy-on-write heap types `Vec[T]`, `String` and `Map[K, V]`, recursive types, closures, `Shared[T]`, the one type whose copies see each other's changes, calls to C functions that take plain data and pointers, and a small library for the command line, files, standard input and output, and time.

```
fn scale(mut p: Point, k: f32) {
  p.x *= k
  p.y *= k
}

fn main() {
  var corner = Point { x: 2, y: 3 }
  scale(mut corner, 2)
  print(corner.x)
}
```

## Goals

In priority order:

1. **Small.** The whole language fits in a model's context window with room to spare, and one person can hold it in their head. A feature that does not earn its size is left out.
2. **Safe.** No undefined behaviour in safe code. Overflow, out-of-range indexing and lossy conversions trap instead of continuing.
3. **Easy to review.** A reader can tell what a line does without looking elsewhere: values copy, mutation is marked with `mut` at the call, and function signatures are always written.
4. **Compatible with C.** The compiler emits C, and calling C and being called from C should take no glue code. Calling C functions with plain data and pointers works; callbacks and being called from C are not implemented yet.
5. **Fast.** Performance should be good, but it gives way to the goals above whenever they conflict.

## Requirements

- Rust 1.88 or later, with Cargo.
- GCC or Clang, found as `cc` on your `PATH`. Set `CC` to use a different compiler.
- A 64-bit target.

## Running the compiler

Build the compiler:

```sh
cargo build --release
```

The binary is `target/release/pithy`. During development, `cargo run --` in place of `pithy` rebuilds it first.

Compile and run a program in one step:

```sh
pithy run examples/tour
```

Compile to an executable:

```sh
pithy build examples/tour
./tour
```

A directory is one program: every `.pithy` file in it is compiled together, and a declaration in one file is visible in the others without an import. `pithy build game` writes `./game`:

```sh
pithy run game
pithy build game -o bin/game
```

With no file or directory, every command works on the current directory, so inside `game` these are `pithy run` and `pithy build`.

Find the errors in a package, or in every package in a directory and below it, without building anything. It checks the packages' test files too, and a library package needs no `main`. It is the quickest way to know whether a change compiles:

```sh
pithy check game
pithy check              # the current directory: the whole project from its root
```

An error in a package that several others import is shown once. `check` exits with code 1 if it finds any errors and prints nothing if it finds none. It catches every error of the Pithy compiler; only C code a package brings with it, in its `.c` files, is not compiled.

Print the generated C without compiling it:

```sh
pithy emit-c examples/tour
```

### Dev and release builds

A build is quick and can be debugged unless it is given `--release`, which takes longer and makes a program to run fast and give to others:

```sh
pithy build             # quick, unoptimised, with what a debugger needs
pithy build --release   # optimised, without the code nothing uses, stripped
```

A dev build compiles the program to several C files, one for each source file and a few for the rest, which the C compiler compiles in parallel. Each compiled file is kept in `$XDG_CACHE_HOME/pithy/obj`, or `~/.cache/pithy/obj`, under a hash of its C, so the next build compiles only the files that changed, and the C is kept with it for the debugger. A release build compiles the program as one C file with `-O2`, so that the C compiler can optimise across all of it, and the linker leaves out the functions nothing calls; it is kept in the cache too. A file no build has used for 14 days is removed. `emit-c` prints the C as one file.

### Debugging

A dev build can be debugged with `gdb` or `lldb` at the Pithy source: its C says which Pithy line each of its lines comes from.

```
$ gdb ./game
(gdb) break geom/geom.pithy:12
(gdb) run
(gdb) next
(gdb) info locals
(gdb) print count_3
(gdb) bt
```

- A variable has its Pithy name followed by `_` and a number, as `count_3`. A name of `t` and a number is a value the compiler made.
- A function is `p_` and its name, with its package's in front outside the main package: `break p_area`, `break p_geom_area`.
- `break pithy_trap` stops at a trap before it prints its message, so `bt` shows how the program got there.
- Code the compiler wrote, such as `vec_at_Vec_i64`, which checks an index, is shown as C.

Format a file, or every `.pithy` file in a directory and below it:

```sh
pithy fmt examples/tour
pithy fmt game
pithy fmt --check game    # change nothing, and list the files that would change
```

Run the tests of a package, or of every package in a directory and below it. `--filter` runs only the tests whose names contain a word; see [Tests](docs/language.md#tests):

```sh
pithy test game
pithy test game/geom --filter length
```

| Option | Applies to | Effect |
| --- | --- | --- |
| `-o <path>` | `build` | Output path. The default for a file is its path without the extension. A directory builds into the current one: the root of a project is named by the module in its `pithy.mod`, another package by the last part of its import path, and a directory outside a project by its own name. |
| `--check` | `fmt` | Changes nothing, lists the files that are not formatted, and exits with code 1 if there are any. |
| `--filter <word>` | `test` | Runs only the tests whose names contain the word. |
| `--release` | `build`, `run`, `test` | Optimises the program, leaves out the code it does not use, and strips it; see [Dev and release builds](#dev-and-release-builds). |
| `--sanitize` | `build`, `run`, `test` | Builds with AddressSanitizer and UndefinedBehaviorSanitizer. |
| `<file>.c`, `.o`, `.a`, `.so`, `.dylib` | `build`, `run`, `test` | Compiled and linked with the program, for [calling C](docs/language.md#calling-c). |
| `-l<name>`, `-L<dir>` | `build`, `run`, `test` | Links a C library, and adds a directory to search for libraries. A program usually names its libraries itself, with [`link`](docs/language.md#calling-c). |
| `-- <args>` | `run` | Passes the rest of the arguments to the program. |

A program exits with the status `main` returns, or 0. One that traps prints `trap: <reason> at <file>:<line>` to standard error and exits with code 101. The file is the one the trap happens in, which for the standard library is a file such as `<std>/os.pithy`. In code the compiler wrote, such as a derived `eq`, there is no line, and the message is `trap: <reason> in <program>`. A compile error exits with code 1, as does `pithy check` when it finds one. `pithy run` exits with the program's status, and `pithy test` with 1 if any test fails or a package does not build.

## The language

The language is described in [the language guide](docs/language.md), which `pithy doc language` also prints.

[`examples/tour`](examples/tour/main.pithy) shows most of this in one file. The other programs in [`examples`](examples) are small tools: [`wc`](examples/wc) counts words, [`calc`](examples/calc) parses and evaluates arithmetic, [`route`](examples/route) finds the cheapest path across a map, with a priority queue in a package of its own, and [`drift`](examples/drift) is a small game over [raylib](https://www.raylib.com), whose bindings are a package that links the library. Each program in [`tests/cases`](tests/cases) exercises one area.

## Formatting

`pithy fmt` keeps your line breaks, since they end statements, and sets the rest:

- Two spaces for each level of indentation, and one more level for a line that carries on from the one above.
- The spaces within a line.
- At most one empty line in a row, and none at the start or end of a block.
- One column for the comments that end consecutive lines at the same indentation. Comments that already share a column, on lines whose code starts in one column, stay as far from the start of the code as they were, so only a change of indentation moves them. Otherwise, or where the code would reach them, they go one space after the longest line. A comment on a line of its own below one, further in than the code, stays in the column.

Files in hidden directories and symbolic links are left out of a directory. A file with a syntax error is reported and left as it is.

The formatter is a Pithy program, [`src/fmt/fmt.pithy`](src/fmt/fmt.pithy). It is compiled the first time it is needed and kept in `$XDG_CACHE_HOME/pithy`, or `~/.cache/pithy`. Before a file is written, the compiler checks that its tokens and comments are still the same.

## Editors

`pithy-lsp` is a language server: editors run it to show the compiler's errors as you type, the type of a variable or field and the declaration of anything else on hover, where a name is declared and everywhere it is used, an outline of each file, and formatting. Install it with:

```sh
cargo install --path lsp
```

It checks the package of each file you change, with the package's test files and the text of your open files, as `pithy check` would. What it knows of names comes from the last version of the package in which every file parsed, so it keeps working while you type a line. The packages a file imports are read from its `import` lines on disk, so a new import counts once the file is saved. The standard library's files are inside the compiler, so to go to a name declared there, the server writes them, read-only, to `~/.cache/pithy/std/`, in a directory for each version of their text.

[`editors/README.md`](editors/README.md) sets it up for Neovim, Zed and Claude Code, along with syntax highlighting.

## Documentation

`pithy doc` prints documentation from the compiler itself, so it needs no copy of this repository and always matches the compiler that is installed:

```sh
pithy doc                 # what there is
pithy doc quick           # a short reference, ending with every package's names
pithy doc language        # the language guide and a tour
pithy doc prelude         # what every program starts with
pithy doc math            # a package of the standard library
pithy doc string.split    # one name in it, with every overload
pithy doc trim            # names starting with `trim` in any of them
pithy doc ./geom          # the `pub` declarations of a package of your own
```

A package's declarations are printed as they are written, without function bodies and private fields, and with the comments in front of them. A comment with an empty line after it is about what follows in general, and the first one in a file is about the package. A name that is both a package and a directory is the package; write `./math` for the directory. A name finds every declaration that starts with it, so `trim` also gives `trim_start`; when there is none, close names are suggested, such as `starts_with` for `startswith`.

### Using Pithy in another project

Install the compiler, which puts `pithy` in `~/.cargo/bin`:

```sh
cargo install --path .
```

For a model to write Pithy there, put this in the project's `CLAUDE.md` or `AGENTS.md`:

```
This project is written in Pithy. Run `pithy doc quick` before writing any,
`pithy doc language` for the full guide when something is not covered there,
and `pithy doc <package>` for the standard library, which `pithy doc` lists.
Do not guess function names; look them up there.
```

## Tests

```sh
cargo test --workspace
```

`cargo test` alone tests the compiler; `--workspace` adds the language server in `lsp/`.

The test runner compiles every program in `tests/cases` and `examples`, each a `.pithy` file or a directory of them, builds the generated C with warnings as errors under AddressSanitizer and UndefinedBehaviorSanitizer, and runs it. A leak, a double free or a use of freed memory in a test program fails the run. Expectations are comments in each program:

| Comment | Meaning |
| --- | --- |
| `// expect: <text>` | The next line of standard output. Spaces after the first one after the colon are part of the line. |
| `// trap: <text>` | The program traps on this line, in this file, with this message. A message that ends in `in`, as in `// trap: stack overflow in`, is a trap in code the compiler wrote, which has no line. |
| `// error: <text>` | Compilation fails with a diagnostic containing this text. |
| `// link: <inputs>` | C files next to the program, and flags such as `-lz`, to compile and link with it. |

A program whose `link` lines name a library that is not installed is skipped, with a note on standard error, so that `drift` needs raylib only where it is there.
| `// args: <words>` | Command-line arguments for the program. |
| `// stdin: <text>` | The next line of standard input, with its spaces kept as for `// expect:`. |
| `// status: <n>` | The exit status the program must end with, instead of 0. |

A directory case with a `pithy.mod` is a project, and its subdirectories are its packages.

A directory's comments are read from its files in name order. A file with `// error:` comments must produce exactly those diagnostics and no others. A program may write files in the directory that the environment variable `PITHY_TEST_DIR` names.

`tests/doc.rs` covers `pithy doc`, `tests/fmt.rs` covers `pithy fmt`, `tests/test_cmd.rs` covers `pithy test`, `tests/check_cmd.rs` covers `pithy check`, `tests/names.rs` covers what each name refers to, for tools, `tests/build_cmd.rs` covers what `pithy build` makes in each mode and what it names it, and `tests/usage.rs` covers the usage message, asked for with `--help` or shown after a mistake.

## Diagnostics log

To learn which errors cost people (or LLMs) the most effort, set `PITHY_DIAG_LOG` to a directory. Each `pithy` command then appends one JSON line to `log.jsonl` there, and saves each source file it read under `blobs/`, named by a hash of its text, so the edits between one compile and the next can be rebuilt. Set `PITHY_SESSION` to group the commands of one session. Logging never changes what a command does.

A line holds `time` (Unix milliseconds), `ms`, `session`, `compiler` (the git commit, plus `-dirty-<hash>` when built from uncommitted changes under `src`), `cwd`, `args`, `stage` (how far it got: `start`, `load`, `compile`, `cc` or `run`), `exit`, `files` (`name` and `hash`), `diags`, `errors` (failures that are not diagnostics, such as a C compile error) and `tests`. Each diagnostic has `file`, `line`, `col`, `msg` and an `id`: the compiler's source line that raised it, such as `sema/place.rs:305`, which stays the same however the message's text varies. An `id` is only stable within one `compiler` version.

`tests` holds one entry for each test that `pithy test` ran, with its `package` (the directory as given), `name` and `ok`. A failing test also has `signal` (the signal that killed it, or 0), `trap` (the trap's kind, such as `division by zero` or `assertion failed: the values differ`, or null), `loc` (`file:line`, or null) and `output` (what it printed, the trap's message included, cut to 4000 bytes). The test program writes these to the file that `PITHY_TEST_RESULTS` names, which `pithy test` sets only when it logs.

`python3 tools/diagsum.py <log dir> [session prefix] [--diffs]` summarizes a log: for each session, how many compiles failed and how it ended, then each error `id` by how often it came up, in how many sessions, and its longest run of consecutive failing compiles. It then covers tests that compiled but failed: the kinds of failure by how often they came up, and each episode of a test failing until it passed, with whether it failed on its first run in the session or broke after passing, and whether the fix changed the test (the test's idea of what the code does was wrong), the code, or both. `--diffs` also shows the edits between an episode's first failing run and the run where it passed.

## Source layout

| File | Role |
| --- | --- |
| `src/lexer.rs` | Source text to tokens, including where statements end. |
| `src/parser.rs` | Tokens to the syntax tree in `src/ast.rs`. |
| `src/sema/` | Name resolution, type checking, trait bounds, the exclusivity check, and lowering to the IR in `src/ir.rs`. `mod.rs` collects the declarations and runs the passes; `decls.rs`, `traits.rs` and `consts.rs` handle types, traits and constants; `fncx.rs` holds the state of the function being checked, and `stmt.rs`, `expr.rs`, `call.rs`, `closure.rs` and `place.rs` check and lower its body. `layout.rs` works out `@size_of`, `@align_of` and `@offset_of`. `operator.rs` turns arithmetic on a struct or an enum into a call of its type's `add`, `mul` and the rest. `pattern.rs` checks patterns, lowers their tests and bindings, and checks that the arms of a `match` cover every value. `names.rs` notes what each name refers to, when a tool such as the language server asks; the compiler itself does not use it. |
| `src/mono.rs` | One copy of each generic function per set of type arguments, with each call that a bound allows pointed at the function for that type. Writes the derived `eq` and `hash`. |
| `src/own.rs` | Adds the reference-count retains and drops, and turns final uses into moves. |
| `src/cgen.rs` | IR to C: a C file for each source file, sharing one set of declarations. The runtime support is `src/runtime.h`. |
| `src/std/prelude.pithy` | Declarations compiled in front of every program, including the `@builtin` declarations of the types and functions the compiler supplies, which `sema/decls.rs` checks against what it supplies. |
| `src/std/os`, `src/std/time`, `src/std/math`, `src/std/c` | The standard library's packages: the command line, files, and standard input and output; clocks; floating-point functions; and the functions for pointers. Each `.c` file is its package's C side. |
| `src/std/vec`, `src/std/string`, `src/std/map` | The functions of `Vec`, `String` and `Map`, which method calls find through the type. |
| `src/diag.rs` | The table of source files, positions, and error rendering. |
| `src/log.rs` | The diagnostics log that `PITHY_DIAG_LOG` turns on. `build.rs` gives it the compiler's version. |
| `src/lib.rs` | Finding a program's packages from `pithy.mod`, and the steps from source to C. |
| `src/link.rs` | Finding the C libraries that `link` lines name, with `pkg-config` or the C compiler. |
| `src/cc.rs` | Running the C compiler on the generated C files in parallel, and the cache of compiled ones. |
| `src/fmt.rs` | `pithy fmt`: finding the files, compiling and running the formatter, and checking its output. |
| `src/fmt/fmt.pithy` | The formatter. Its tokens must match those of `src/lexer.rs`. |
| `lsp/` | `pithy-lsp`, the language server, a crate of its own so that the compiler has no dependencies: `main.rs` talks to the editor, `state.rs` keeps the open files and checks packages, `hover.rs` answers hover, definition and references from the compiler's `analyse_names`, `std_files.rs` writes out the standard library's files to go to, `symbols.rs` outlines a file, and `convert.rs` turns offsets into the editor's positions. `lsp/tests/server.rs` runs it as an editor would. |
| `editors/` | Syntax highlighting, and the language server set up for Neovim, Zed and Claude Code. |
| `tools/` | Scripts for working on Pithy: `diagsum.py` summarizes a diagnostics log. |
| `src/doc.rs` | `pithy doc`: declarations and their comments, from a package's source. |
| `docs/language.md`, `docs/quick.md` | The language guide and the short reference, which `pithy doc` embeds. The `pithy` blocks of the reference are one program that `tests/doc.rs` compiles. |
| `src/main.rs` | The command line. |
