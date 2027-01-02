# Pithy

Pithy is a small application language that compiles to C. It is meant for programs you would otherwise write in Rust for speed, without Rust's lifetimes and borrow checker. Every type is a value, data stays contiguous, heap types are copy-on-write with a plain reference count, and mutation through a parameter is marked with `mut` at both the declaration and the call.

```
struct Particle { x: f32, y: f32, vx: f32, vy: f32 }

fn step(mut ps: Vec[Particle], dt: f32) {
  for mut p in ps {
    p.x += p.vx * dt
    p.y += p.vy * dt
  }
}

fn main() {
  var ps: Vec[Particle] = []
  for i in 0..3 {
    ps.push(Particle { x: 0, y: 0, vx: i as f32, vy: 1 })
  }
  let before = ps           // a copy: `step` below does not change it
  step(mut ps, 0.5)
  print(ps[2].x)            // 1
  print(before[2].x)        // 0
}
```

The language is described in [the language guide](docs/language.md), and the reasons behind it in [the design document](design.md).

## Goals

In priority order:

1. **Small.** The whole language fits in a model's context window with room to spare: the quick reference is all a model needs to write working code, and one person can hold the language in their head. A feature that does not earn its size is left out.
2. **Safe.** Types are sound and memory is safe everywhere outside `unsafe`. Safe code has no undefined behaviour: overflow, out-of-range indexing and lossy conversions trap instead of continuing.
3. **Local and explicit.** A reader can tell what a line does without looking elsewhere: values copy, mutation is marked with `mut` at the call, and function signatures are always written. Implicit, clever behaviour and action at a distance are left out, and the syntax is simple to parse, for people, models and the compiler alike.
4. **Fast and predictable.** Memory layout is yours to control, and what you write is close to what runs: a struct's fields sit side by side, a `Vec` of structs is one contiguous block, values live on the stack, and the heap is used where it earns its cost. Lay data out well and the code is fast, unlike managed languages where layout is hidden and performance is hard to predict. Memory is freed deterministically with no garbage collector, and a copy costs only a reference count until something writes to it. As a guide, code should run at around 80% of the speed of the same code in Rust: some as fast, some slower. Peak performance gives way to the goals above when they conflict.
5. **Compatible with C.** The compiler emits C, and calling C libraries and GPU APIs, or being called from C, should take no glue code.
6. **Quick to compile.** The compiler is fast, so the loop from an edit to a running program stays short.

## Install

Pithy needs Rust 1.88 or later with Cargo, Clang or GCC on your `PATH` (it uses `clang` when that is installed, or else `cc`; set `CC` to use another), and a 64-bit target.

```sh
cargo install --path .        # puts `pithy` in ~/.cargo/bin
cargo install --path lsp      # the language server, for editors
```

Install both again after pulling changes, which `cargo dev install` does in one go. The language server has its own copy of the compiler, and warns in the editor when it was built from another commit than the `pithy` on its `PATH`, as `pithy --version` shows.

During development, `cargo run --` in place of `pithy` rebuilds the compiler first.

## Using it

A directory is one program: every `.pithy` file in it is compiled together, and a declaration in one file is visible in the others without an import. Every command works on the current directory, so from inside a program called `game`:

```sh
pithy run                   # compile and run
pithy build                 # write ./game
pithy run --fast            # optimised a little, and still quick to build
pithy build --release       # optimised and stripped, for running fast and giving to others
pithy install               # build for release into ~/.local/bin, to run as `game` anywhere
pithy uninstall game        # remove it again
pithy check                 # report every error in the project, without building
pithy dead                  # list the code that no program or test uses
pithy loc                   # count the lines of code; --by-file lists each file
pithy test                  # run the tests; --filter <word> runs only some
pithy fmt                   # format in place; --check changes nothing
pithy doc                   # documentation, from the compiler itself
pithy emit-c                # print the generated C
```

To work on another directory or a single file, name it after the command, as `pithy run tools/gen` or `pithy fmt main.pithy`.

`check` covers test files too, and a library package needs no `main`. It prints nothing when there are no errors, and is the quickest way to know whether a change compiles. `fmt` keeps your line breaks, since they end statements, and sets the indentation (two spaces), the spacing and the columns of trailing comments; it leaves a file with a syntax error as it is.

`dead` lists the functions, types, constants and variables that nothing uses, then those that only tests use, and exits with code 1 if there are any of the first kind. It reads the whole project, the one with the `pithy.mod`, and code is in use when any `main` in it reaches it; in a project with no `main`, whatever is `pub` is in use. Given a directory or a file, it lists what is in there, still looking for uses everywhere. What nothing uses can all be deleted at once, with the imports that list it. Unused parts of a binding to a C library are listed last and do not affect the exit code, since a binding usually covers more than a program needs; they are only counted, unless you name the file.

`loc` counts the lines with code, those with only a comment and the blank ones, with Pithy, C and the tests of each (files named `_test`) apart. It counts the `.pithy`, `.c` and `.h` files of every package in the directory and below it, also those for other operating systems and those with errors. C files in a directory with no `.pithy` file are not part of a package, and are left out unless you name them.

| Option | Applies to | Effect |
| --- | --- | --- |
| `-o <path>` | `build` | Output path. The default for a file is its path without the extension. A directory builds into the current one: the root of a project is named by the module in its `pithy.mod`, another package by the last part of its import path, and a directory outside a project by its own name. |
| `--by-file` | `loc` | Counts each file too, those with the most code first. |
| `--check` | `fmt` | Changes nothing, lists the files that are not formatted, and exits with code 1 if there are any. |
| `--filter <word>` | `test` | Runs only the tests whose names contain the word. |
| `--fast` | `build`, `run`, `test` | Optimises the program a little, and is still quick to build after a change. Not together with `--release`. |
| `--release` | `build`, `run`, `test` | Optimises the program, leaves out the code it does not use, and strips it. |
| `--copies` | `run`, `test` | Says afterwards which lines [copied a shared buffer](#finding-copies) by writing to it. |
| `--sanitize` | `build`, `run`, `test` | Builds with AddressSanitizer and UndefinedBehaviorSanitizer. |
| `<file>.c`, `.o`, `.a`, `.so`, `.dylib` | `build`, `run`, `test`, `install` | Compiled and linked with the program, for [calling C](docs/language.md#calling-c). |
| `-l<name>`, `-L<dir>` | `build`, `run`, `test`, `install` | Links a C library, and adds a directory to search for libraries. A program usually names its libraries itself, with [`link`](docs/language.md#calling-c). |
| `-- <args>` | `run` | Passes the rest of the arguments to the program. |

A program exits with the status `main` returns, or 0. One that traps prints `trap: <reason> at <file>:<line>` to standard error and exits with code 101; in code the compiler wrote, such as a derived `eq`, the message is `trap: <reason> in <program>`. A compile error exits with code 1, as does `pithy check` when it finds one. `pithy run` exits with the program's status, and `pithy test` with 1 if any test fails or a package does not build.

### Installing a program

`pithy install` builds a program for release and puts it in `~/.local/bin`, or in `$PITHY_INSTALL_DIR` when that is set, so that it runs by name from any directory. It is named as `build` would name it, and installing again replaces it. If the directory is not on your `PATH`, it says so and gives the line to add to your shell's startup file. `pithy uninstall <name>` removes it.

Pithy keeps a record of what it installed in `.pithy-installed` in that directory, and will not overwrite or remove a program it did not put there.

Only the executable is installed. A program that opens files beside its source by a relative path, such as pictures or settings, looks for them in the directory it is run from. A shared library a package links from its own directory is found where it was when the program was built, so the program stops working if that checkout moves.

### Dev, fast and release builds

A dev build compiles each source file to its own C file, compiles those in parallel, and caches the results in `$XDG_CACHE_HOME/pithy` (or `~/.cache/pithy`), so the next build recompiles only the files whose code, or a constant, type or function it uses, changed. On Linux it links with `mold`, or else `lld`, when one is installed, as linking is most of the time of a build that changed little.

With `--fast`, a build works in the same way but at `-O1`, for a program that is too slow to work on in a dev build, such as a game. With Clang, a game of 30,000 lines took 1.9 s to build from nothing and 0.5 s after a change to one function, against 1.2 s and 0.4 s for a dev build and 15 s for a release build with GCC, and its heaviest work ran about ten times faster than in a dev build. A debugger still finds the Pithy lines, but cannot show every variable.

A release build compiles the program as one C file with `-O3` so the C compiler can optimise across all of it, and drops the functions nothing calls. Clang is the better choice here: it built a program in 3.4 s that took GCC 8.8 s, and what it builds is usually faster.

### Building for Windows

`pithy build --target windows-x86_64` builds a program for Windows from Linux or macOS. It uses `zig cc`, so install [Zig](https://ziglang.org), or set `CC` to another compiler that builds for Windows. `check` and `emit-c` take `--target` too.

This is a prototype, tested only in Wine. A program that uses `os`, `thread`, `par_map`, `par_each`, or a `main` that takes arguments does not build for Windows yet, and the compiler and `pithy test` do not run there.

### Debugging

A dev build can be debugged with `gdb` or `lldb` at the Pithy source:

```
$ gdb ./game
(gdb) break geom/geom.pithy:12
(gdb) run
(gdb) info locals
(gdb) print count_3
```

- A variable has its Pithy name followed by `_` and a number, as `count_3`. A name of `t` and a number is a value the compiler made.
- A function is `p_` and its name, with its package's in front outside the main package: `break p_area`, `break p_geom_area`.
- `break pithy_trap` stops at a trap before it prints its message, so `bt` shows how the program got there.
- Code the compiler wrote, such as `vec_at_Vec_i64`, which checks an index, is shown as C.

### Finding copies

A `Vec`, `String` or `Map` that is shared is copied when something writes to it, which nothing in the code shows. `--copies` counts those copies and lists the lines that made them, the most bytes first, on standard error after the program has ended:

```
$ pithy run --copies
shared buffers copied by a write:
  99,996 copies  10.0 GB  main.pithy:5  Vec[i64]  list.push(i)
```

Here `list` came from `var list = m[k else []]`, so each `push` copied the whole list; `m[k else []].push(i)` changes it in place. A copy is not a mistake in itself: `var next = grid` followed by a write to `next` asks for one. What to look for is a count or a size that is larger than the program needs.

- A copy made inside a library function, such as `sort`, is counted for the line that called it. The first write to a buffer in a loop may be counted for the line of the loop.
- The boxes of recursive types are counted too. Making a new value is not, as `a + b` and storing a part, `let w = v[a..b]`, do.
- `pithy test --copies` adds up the tests of each package. With `--release` the copies are the same, and a long run is quicker.
- The counts are kept when the program traps or exits early, but there is no report when `pithy` itself is stopped, as Ctrl-C does.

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

A package's declarations are printed as they are written, without function bodies and private fields, and with the comments in front of them. When a name matches nothing, close names are suggested.

### Writing Pithy with a model

Put this in the project's `CLAUDE.md` or `AGENTS.md`:

```
This project is written in Pithy. Run `pithy doc quick` before writing any,
`pithy doc language` for the full guide when something is not covered there,
and `pithy doc <package>` for the standard library, which `pithy doc` lists.
Do not guess function names; look them up there.
```

## Examples

[`examples/tour`](examples/tour/main.pithy) shows most of the language in one file. The others are small tools: [`wc`](examples/wc) counts words, [`calc`](examples/calc) parses and evaluates arithmetic, [`route`](examples/route) finds the cheapest path across a map with a priority queue in a package of its own, and [`drift`](examples/drift) is a small game over [raylib](https://www.raylib.com), whose bindings are a package that links the library.

## Editors

`pithy-lsp` shows the compiler's errors as you type, types and declarations on hover, definitions and references, an outline of each file, and formatting. [`editors/README.md`](editors/README.md) sets it up for Neovim, Zed and Claude Code, along with syntax highlighting.

## Working on Pithy

See [HACKING.md](HACKING.md) for how the compiler is laid out, how its tests work, and the diagnostics log.
