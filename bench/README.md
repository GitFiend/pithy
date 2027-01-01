# Benchmarks

Each directory is one program written twice, `main.pithy` and `main.rs`,
with the same algorithm and the same output. `bench/run.py` builds and runs
them all, checks that the outputs agree, and prints a table:

```sh
bench/run.py                 # every benchmark, 5 timed runs each
bench/run.py nbody words     # only these
bench/run.py --no-record     # do not add the results to results.csv
```

Each program is built three ways: Pithy with `pithy build --release` (C at
`-O3`), Rust with `rustc -C opt-level=3` as Cargo's release profile does, and
Rust with overflow checks on, since Pithy always traps on overflow. The
table gives the median and fastest of the timed runs, the median against
plain Rust's, peak memory, the number of heap allocations, counted by
`alloc_count.c`, which the runner loads into each program, and the median CPU
time of all threads together (recorded since Jan 1, 2027). Each run adds its
rows to `results.csv` with the date, the commit and the machine, so a change
to the compiler shows up against the runs before it. The machine is the
system, the architecture and the CPU model; times are comparable only
between rows from the same one, while `vs_rust` carries across machines
better, since each run times Rust on the same machine. Rows before Dec 19,
2026 give only the system and the architecture. The `cc` column is the C
compiler Pithy used: `$CC`, or else `clang` when it is installed, or else `cc`.
Rows without it used `cc`, which is GCC on Linux, at `-O2`.

| Benchmark | What it stresses |
| --- | --- |
| `nbody` | A `Vec` of plain structs, `f64` arithmetic, element writes, `for mut` |
| `matmul` | Index-heavy inner loops over flat `Vec[f64]`s: bounds checks, aliasing, vectorization |
| `sieve` | Element writes in tight loops, checked arithmetic, a large `Vec[bool]` |
| `life` | Rows of rows, `Vec[Vec[u8]]`, written through an index; two grids swapped |
| `dijkstra` | A binary heap in a `Vec`: `push`, `pop` and swaps through `mut` library calls |
| `bigstruct` | A 280-byte struct passed read-only to a function called millions of times |
| `binarytrees` | A recursive enum whose boxes the compiler adds: allocation and release |
| `words` | `String` building, views of a `String` as `Map` keys, hashing |
| `json` | Parse text into a recursive enum, walk it, transform and sort it with closures, write it back: `Result` and `try`, element and payload bindings, string building |
| `orders` | Comma-separated lines with malformed ones: `split_ranges` (`split` until Dec 29, 2026), `parse_int`, `Result` errors, `Map`s with `String` keys, `Shared` records reached from two indexes, `sort_by`, padded report |
| `ecs` | An entity-component system written as a game would first write it: stores of components found through ids with generations, swap-removal, `Option` lookups, `String` components, a store written while others are read |
| `paths` | Threads: `par_map` over breadth-first searches of one grid, with scratch `Vec`s and results allocated by the workers and calls of uneven length, then a short `par_each`. Uses every core, so times also depend on how many there are |

The Rust is idiomatic safe Rust: checked indexing, `&` and `&mut` borrows,
`Box` for trees, the standard `HashMap`, `Rc<RefCell<_>>` where Pithy has `Shared`, scoped threads taking chunks of the
same size where Pithy has parallel loops. The heap in `dijkstra` is written by
hand in both, so that both run the same code. Floating-point results are
printed as integers, so that both languages print them alike.
