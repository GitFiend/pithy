# Working on Pithy

## Jobs

`cargo dev` lists the jobs of working on this repository, such as installing, testing and regenerating the grammar, and asks which to do. `cargo dev install lsp` does one directly, and what follows `test` or `bench` is passed on, as in `cargo dev bench nbody --no-record`. It prints each command it runs. The list is in `dev/src/main.rs`, and `cargo dev` is an alias in `.cargo/config.toml`; `cargo run` still runs the compiler.

## Layout

The compiler is a pipeline, one stage per file or directory under `src/`:

```
lexer → parser → sema → mono → own → cgen → cc
        (ast)   (types, ir)          (runtime.h)
```

- `sema/` resolves names, checks types and exclusivity, and lowers to the IR. `mono` makes one copy of each generic function per set of type arguments, `own` adds the reference-count retains and drops, `cgen` writes C, `cdecls` picks the declarations each C file needs, and `cc` runs the C compiler with its cache.
- `threads.rs` checks, after `mono`, that nothing a thread runs uses a mutable global.
- `std/` holds the prelude and the standard library's packages, embedded in the compiler. A package's `.c` file is its C side.
- `fmt/fmt.pithy` is the formatter, a Pithy program that `fmt.rs` compiles on first use. Its tokens must match `lexer.rs`.
- `dead.rs` is `pithy dead`, which follows the names the checker resolved from every `main` of a project. `loc.rs` is `pithy loc`, `doc.rs` is `pithy doc`, `copies.rs` and `copies.h` are `--copies`, `log.rs` the diagnostics log, `test_runner.h` runs the tests of a program and `turns.rs` limits how many run at once over every package, `link.rs` finds C libraries, `target.rs` is what `--target` names, and `lib.rs` finds a program's packages and drives the stages.
- `lsp/` is the language server, a crate of its own so that the compiler has no dependencies.
- `fuzz/` looks for compiler bugs with random programs; see [Fuzzing](#fuzzing).
- `docs/language.md` and `docs/quick.md` are embedded by `pithy doc`.
- `bench/` holds the same programs in Pithy and Rust, and `bench/run.py` times them against each other; see `bench/README.md`. Run it before and after a change meant to make programs faster.
- `internals.md` describes how the compiler implements the language: data layouts, the C it writes, and each optimization pass with what it measured. `design.md` keeps the decisions and their reasons.
- `friction.md` records what got in the way of programs written in Pithy, the copies and allocations they could not avoid first, for weighing against other work.

Each source file starts with a `//!` comment saying what it does.

### The language server

`pithy-lsp` checks the package of each file you change, with the package's test files and the text of your open files, as `pithy check` would. What it knows of names comes from the last version of the package in which every file parsed, so it keeps working while you type a line. The packages a file imports are read from its `import` lines on disk, so a new import counts once the file is saved. To go to a name in the standard library, it writes the library's files, read-only, to `~/.cache/pithy/std/`, in a directory for each version of their text.

## Tests

```sh
cargo test --workspace
```

`cargo test` alone tests the compiler; `--workspace` adds the language server in `lsp/`, which `lsp/tests/server.rs` runs as an editor would, and a few programs of the [fuzzer](#fuzzing).

The test runner compiles every program in `tests/cases` and `examples`, each a `.pithy` file or a directory of them, builds the generated C with warnings as errors under AddressSanitizer and UndefinedBehaviorSanitizer, and runs it. A leak, a double free or a use of freed memory in a test program fails the run. Expectations are comments in each program:

| Comment | Meaning |
| --- | --- |
| `// expect: <text>` | The next line of standard output. Spaces after the first one after the colon are part of the line. |
| `// trap: <text>` | The program traps on this line, in this file, with this message. A message that ends in `in`, as in `// trap: stack overflow in`, is a trap in code the compiler wrote, which has no line. |
| `// error: <text>` | Compilation fails with a diagnostic containing this text. |
| `// link: <inputs>` | C files next to the program, and flags such as `-lz`, to compile and link with it. |
| `// args: <words>` | Command-line arguments for the program. |
| `// stdin: <text>` | The next line of standard input, with its spaces kept as for `// expect:`. |
| `// status: <n>` | The exit status the program must end with, instead of 0. |

A program whose `link` lines name a library that is not installed is skipped, with a note on standard error, so that `drift` needs raylib only where it is there.

A directory case with a `pithy.mod` is a project, and its subdirectories are its packages. A directory's comments are read from its files in name order. A file with `// error:` comments must produce exactly those diagnostics and no others. A program may write files in the directory that the environment variable `PITHY_TEST_DIR` names.

Where Zig and Wine are installed, `golden_windows` builds the same programs for Windows and runs them in Wine, without the sanitizers, and is skipped with a note otherwise. It leaves out those that use `os`, which is not ported, and says how many. Wine's settings are in the test's own directory under `target/`, not in `~/.wine`. Wine is not Windows: a pass says little of the console, how a stack overflow ends, or speed.

The other files in `tests/` each cover one command or tool, as their names say: `doc.rs` (which also compiles the `pithy` blocks of `docs/quick.md` as one program), `fmt.rs`, `test_cmd.rs`, `check_cmd.rs`, `build_cmd.rs`, `copies.rs` (what `--copies` counts, and for which line), `threads.rs` (the programs that use threads, under ThreadSanitizer), `names.rs` (what each name refers to, for tools) and `usage.rs`.

## Fuzzing

```sh
cargo dev fuzz                    # a minute of random programs
cargo dev fuzz --seconds 600
cargo dev fuzz --mutate           # changed copies of tests/cases, only compiled
cargo dev fuzz --program 123      # the program of one seed, and what is wrong with it
```

`fuzz/` makes random programs that should compile, and knows what each should do: `interp.rs` runs a program's tree in the simplest way there is, copying every value whole each time it is read, all but the box of a `Shared`. The compiler shares, borrows, moves and hoists instead, and none of that may show. Each program is built with Clang at `-O0` under AddressSanitizer and UndefinedBehaviorSanitizer, and one in four with GCC at `-O3` as well (with one compiler installed, it does both). It must print the same lines, or trap with the same message at the same line after the same output, with no leak.

A failing program is made smaller for as long as it fails in the same way, printed, and saved as `target/fuzz-cases/<seed>.pithy` with `// expect:` and `// trap:` comments, ready to go in `tests/cases`. The failure can also be a mistake in the fuzzer, so check the program against the guide first. The exit code is 1 when something failed. If the compiler takes the whole process down, as a stack overflow does, `target/fuzz-cases/run<pid>/worker<n>/current.pithy` holds what each worker was compiling.

A program that passes is then broken in several ways (`breaks.rs`), each of which the compiler has to reject. Most are one wrong line, such as one that changes a `let` or uses a variable after its block, and every error must be on that line. The others take something out: an arm of a `match`, the last `return` of a function, an import, or the `pub` of a name or a field that another package uses. Those errors can be anywhere, so it is only checked that there is one, and such a program is saved whole, not made smaller. Whether an error's message is the right one is not checked. To add a rule, add its line in `spots` or `of_type`, for a place where it is wrong whatever the rest of the program does.

`--mutate` changes the programs in `tests/cases` a little instead. Few of them still compile, so it looks for panics, for errors that `pithy check` misses, and for C that does not compile. It never runs them, since a changed program that writes files could do anything.

The generator (`generate.rs`) covers integers, floats, `bool`, `String`, structs, enums, `Vec`, `Map`, `Option`, `mut` parameters, loops, parts, `Shared`, `Weak`, `drop`, closures, both stored and lent, generic structs, enums and functions, globals, functions that call themselves and each other, and threads. In three seeds of ten it aims for calls that borrow a part of a variable with `mut` beside a closure that uses another part, which would otherwise be rare (`Program::parts_apart` in `ast.rs` counts them, and a test checks that there are some). Of `math` it calls what has one right answer, as listed in `MATH` in `ast.rs`: roots, rounding, `abs`, `min`, `max` and the `checked_` functions. `sin`, `pow` and the like can differ in the last digit from one C library to the next, so they are left out. A `Map`'s order is left open, so no program shows it: `ast.rs` prints a `Map` by its sorted keys, and the body of a loop over one does only what comes to the same in any order. To be sure, `interp.rs` runs such a program a second time with the keys the other way round, and one that then does something else is thrown away. Most statements that trap are taken out, so that the rest runs; about one program in seven gets a number at the edge of a small integer type, and keeps its trap. A program that would make a ring of boxes is changed until it does not, as a ring is never freed and would look like a leak.

When a `drop` runs is partly open, since the last use of a variable can move its value: `let b = a` in an inner block can free the box there. So a `drop` prints a line of its own, and `interp.rs` gives a window for it: not before the last use of what keeps the box, nor after the end of everything that could, and once. An `upgrade` that depends on it, as when only a variable that is not used again keeps the box, is taken out of the program.

Threads share nothing, so the interpreter runs a thread's body where it is started, and the program still has one right answer. For that, a thread prints nothing, uses no global and does not trap: a statement that would is changed or taken out, and `threads_are_apart` has the last word. There are `par_map` and `par_each`, some over enough elements that a worker takes several at a time, `spawn` with a later `join`, where what the thread was sent is often changed in between, and a thread that sends to a channel the main one reads. Programs with threads are also built with ThreadSanitizer, which looks for threads that are never joined only where the program does not trap, as a trap ends the process without joining any. Not covered are threads that are never joined, `cancelled`, `try_recv`, channels with several senders or receivers, and traps on another thread.

A generic function is checked by running its one body for all the types it is called with, as the interpreter's values need no types. Type arguments are never written, so each has a parameter of every type parameter `T`: it is the value to use where the generator wants a `T`, and what gives the type of an empty `Vec[T]`. A `T` has no bounds, those for `==` and `str`, these and `hash`, so that it can be the key of a `Map`, or `T: Int`. For `T: Int` the interpreter does need a type, since it says when a number no longer fits: a call notes which integer type its first argument has, and a closure keeps that of the call that made it.

A global is a box of its own in `interp.rs`, as the rules for one are those for the value of a `Shared`. A `while` never counts with one, since the step that the fuzzer writes for it could then trap on a line of its own. A recursion has a parameter that says how deep it can still go, and no program goes so deep that the stack runs out.

`interp.rs` has its own code for the text of a float, written from the guide's rules and not from `runtime.h`. An `f32` is kept as an `f64` and rounded after each step, which gives the same as `f32` arithmetic. About half of the programs get a few lines with what random floats seldom reach: a `NaN` in a comparison, a fraction at the end of an integer type, or an integer halfway between two `f32`s.

About a third of the programs are split over up to three packages, of one or two files each. `packages.rs` does this to the text, so nothing else knows of it: it gives each declaration a package and a file, gives types and globals of different packages the same names, and writes each use as `ones.S0`, as a listed or renamed import, or as a call that is found through the type of its first argument. The reducer first tries whether the program fails in one file too. A failing program with packages is saved as a directory, `target/fuzz-cases/<seed>/`.

To add something: a node in `ast.rs` with how it is written, what it does in `interp.rs`, and a choice in `generate.rs`. Then break the compiler on purpose where the new code goes, and see that the fuzzer finds it: a generator can look busy and never reach what matters.

## Diagnostics log

To learn which errors cost people (or LLMs) the most effort, set `PITHY_DIAG_LOG` to a directory. Each `pithy` command then appends one JSON line to `log.jsonl` there, and saves each source file it read under `blobs/`, named by a hash of its text, so the edits between one compile and the next can be rebuilt. Set `PITHY_SESSION` to group the commands of one session. Logging never changes what a command does.

A line holds `time` (Unix milliseconds), `ms`, `session`, `compiler` (the git commit, plus `-dirty-<hash>` when built from uncommitted changes under `src`), `cwd`, `args`, `stage` (how far it got: `start`, `load`, `compile`, `cc` or `run`), `exit`, `files` (`name` and `hash`), `diags`, `errors` (failures that are not diagnostics, such as a C compile error) and `tests`. Each diagnostic has `file`, `line`, `col`, `msg` and an `id`: the compiler's source line that raised it, such as `sema/place.rs:305`, which stays the same however the message's text varies. An `id` is only stable within one `compiler` version.

`tests` holds one entry for each test that `pithy test` ran, with its `package` (the directory as given), `name` and `ok`. A failing test also has `signal` (the signal that killed it, or 0), `trap` (the trap's kind, such as `division by zero` or `assertion failed: the values differ`, or null), `loc` (`file:line`, or null) and `output` (what it printed, the trap's message included, cut to 4000 bytes). The test program writes these to the file that `PITHY_TEST_RESULTS` names, which `pithy test` sets only when it logs.

`python3 tools/diagsum.py <log dir> [session prefix] [--diffs]` summarizes a log: for each session, how many compiles failed and how it ended, then each kind of error, by its message without the names in it, by how often it came up, in how many sessions, and its longest run of consecutive failing compiles. It then covers tests that compiled but failed: the kinds of failure by how often they came up, and each episode of a test failing until it passed, with whether it failed on its first run in the session or broke after passing, and whether the fix changed the test (the test's idea of what the code does was wrong), the code, or both. `--diffs` also shows the edits between an episode's first failing run and the run where it passed.
