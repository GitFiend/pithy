# Pithy internals

How the compiler implements the language: the layout of its data, the C it writes, and the passes that make that C fast. What the language is, and why, is in `design.md`; its rules are in the guide, `docs/language.md`. `HACKING.md` covers the layout of the source and the tests.

Measurements are as recorded when each pass was built, against the Rust programs in `bench/`, and later work has moved some of them.

## Values and ownership

### Reads that share the place's count

A value read out of a place, by `let x = v[i]` (which until Dec 15, 2026 went through a temporary that hid it from the pass, and was counted), a `for` element, a `match` or `let ... else` binding, or a temporary that reads a field to lend it, takes no count of its own when nothing can change the place while it is used (built Dec 9, 2026). The ownership pass treats it as it treats a parameter: borrowed, never dropped, and retained only where it is stored. That holds when, from the read to the binding's last use, no statement writes, moves or reaches through a closure or pointer the local the place starts from, nor writes the binding, and that local keeps its value for as long. A place in a box the compiler made for a recursive field is included, since only the place reaches that box (Dec 10, 2026). A place in a `Shared` box or a global is excluded, since another handle can change it, and so is C memory; a read there is a copy, as before. A function can reach a caller's local only through its arguments, so the check needs nothing beyond the statements in between. In `bench/json`, a tree walk then counts nothing per node, and the benchmark went from 2.63 times Rust's time to 1.95; through boxes, `bench/binarytrees`'s `check` counts nothing either, and went from 0.80 times Rust's time to 0.69. Rust gets the same from `&` borrows of elements.

A value read out of one that itself shares a count, such as `f.value` for an element `f`, depends on what holds them both. So the pass follows the chain to the local that owns it all, and checks that nothing changes any of them while the value is used (Jan 1, 2027). Before, it asked that `f` be used for as long instead, so a field read as the last use of `f`, as in `write(f.value, mut out)`, was counted. `tests/cases/borrowed_chain.pithy` has the cases that still need the count.

### Sorting moves elements

`sort_by` sorts the indexes of the elements, which are plain numbers, and then moves each element once, as bytes, with the private builtin `permute` (built Dec 10, 2026). Rearranging elements leaves each with its one owner, so no count changes. The earlier merge sort pushed every element into a new `Vec` on each pass, a count up and then down per element per pass, and allocated a buffer per pass. `bench/json`, which sorts 15,000 records by a closure, went from 1.94 times Rust's time to 1.86. `permute` traps unless its order holds each index once, since a repeated index would give one value two owners. `swap` is a builtin for the same reason (Dec 10, 2026): it exchanges the bytes of two elements, where the version written in Pithy counted both twice.

It sorts each half to the end before the other, and eight elements or fewer in place by insertion, with nothing allocated (Jan 1, 2027). The merge sort before it went over all the elements on each of its passes, so that in `bench/json` the 15,000 records it was sorting fell out of the processor's cache each time: 1.64 million misses a round against 0.61. The same benchmark sorts the six fields of each record, which took three allocations.

### Passing arguments

- **By address above 16 bytes.** Built Dec 9, 2026 (`src/abi.rs`): a read-only parameter larger than 16 bytes, what C passes in two registers, is passed by address, except in closures, `extern` functions, and the `hash` and `eq` that the map helpers call by value. Before, C copied a 280-byte struct into every call, which made a benchmark that passes one per particle 3.8 times slower than Rust's `&Params`; it is now level with it.
- **A place passed by address is not copied first** (built Dec 10, 2026). An argument read out of a place, as `is_alive(w, e)` with `w` a `mut` parameter or `get(w.pos, e)`, is given as the place's own address when nothing can change the place before the callee returns: no `Shared` box, global or C memory is on the way to it, the call lends its variable to no `mut` parameter and passes no closure, and nothing but plain values is worked out between the read and the call. Before, the caller copied the value into its frame and passed the copy's address; in `bench/ecs` that was the whole `World`, for each attacker of each frame.
- **Lending to C.** A borrowed value that the ABI passes by copy is stored to a temporary first when it is lent to a `ptr[T]` parameter, so that C has an address.

- **A parameter that is stored is owned** (built Dec 22, 2026). A function owns a parameter when its last use of it stores, returns or sends it, or passes it to a function that owns it. The call is then a store: the caller moves its value in at its last use, and retains it otherwise. Before, the caller stayed an owner until the call returned, so a function that sent its parameter to a thread, or changed a copy of it, copied the buffer in full. Nothing is written in the program, and `owned` in `src/own.rs` finds the parameters.
    - **Release order must not show.** An owned value can be released sooner than its variable's block ends, so a type that holds a `Shared` or a function, whose release could run a `drop` or empty a `Weak`, stays borrowed.
    - **A `Vec` or `String` must be stored on every path.** A literal or a part is lent as a view, and is copied when it is stored; a function that stores its parameter only sometimes would have it copied every time.
    - **Only calls by name.** A closure, a function given as a value, and the `hash` and `eq` that the map helpers call borrow as before.
    - **Speed.** The benchmarks moved by 2% or less, in both directions, which is their noise.

### Values taken out in a branch

In `if let Option.Some(x) = v.pop()`, the `Option` is in a temporary that the whole `if` uses, so it was dropped after it, and was a second owner of `x` all through the branch: the first change to `x` copied it. Since Dec 22, 2026, a temporary whose last use is in the branches of an `if` or a `match`, one of which stores a value read out of it, is handed to the branches, and the one that takes the value drops the temporary at once. A variable that a branch stores whole is handed to the branches too, if its release cannot show. A binding that is only read still shares the temporary's count, as before.

### Counting copies

`--copies` (built Dec 22, 2026) adds `src/copies.h` and a call where a write copies a shared buffer: in `vec_own`, `map_unique`, `rc_mut` and `str_append_slow`. Without the option the C is the same as before.

- **The line** is in a variable, `pithy_at`, that each statement of the program sets first and each function of the program gives back when it returns. The standard library's functions leave it alone, so a copy in one is its caller's, also after it has called a closure. Passing the line as `@caller_line` does would have meant marking every library function that writes, and functions that call others.
- **`a + b` is not counted.** A new `String` is what it asks for.
- **The counts** are in a file that `pithy` makes and the program maps into memory, shared. A program can end by a trap, `os.exit` or a signal, and each test is a process of its own; a table printed at the end would have needed code for each of these, in more than one place.

## Loops

### Uniqueness checks

**Hoisted out of loops** (built Dec 9, 2026). When a loop writes elements of a `Vec` that a local reaches through fields only, and nothing in the loop can share its buffer again, the check runs once before the loop and the writes skip it. Sharing again needs the `Vec` used as a whole value: copied, stored, passed to a call, captured or replaced. So the pass (`src/unique.rs`) hoists only when every mention of the local in the loop is an element, a part apart from the `Vec`, or an operation such as `len` that keeps the buffer its own. A loop that sets every element of a million `i64`s 500 times went from 0.37 s to 0.21 s at `-O2`, as the C compiler can vectorize a loop with no check in it. The cost is a copy of a shared buffer before a loop that then writes nothing, which the check in the loop would not have made; programs see no difference. Not yet covered: a call such as `v.push(x)`, which takes `v` as `mut` and so could replace it, keeps the loop's checks until the compiler knows what a function does with its parameters; and a row reached through an index, `rows[r][c]` in a loop over `c`. Merging adjacent checks is not built.

**`push` keeps its slow path apart** (built Jan 1, 2027). A `push` tests that the buffer exists, has one owner and has room, and stores the element; `vec_room`, never inlined, does the rest when one of those fails. `bench/paths`, which pushes each cell it reaches, took 6% less time on one core.

### Where the elements are, read once

**Read before the loop** (built Jan 1, 2027, `src/headers.rs`). Each `v[i]` reads the length of the buffer and the pointer to its elements from memory, and the pointer to the buffer too when `v` is a `mut` parameter. In a loop that also writes, the C compiler seldom can tell that these stay the same, and reads them again each time. So the last pass reads them into C variables before a loop in which nothing can change them: no mention of the local there may replace the `Vec`, change its length, lend it `mut`, or write an element through a step that could copy a shared buffer first. Each index is still checked, against that length. An inner loop uses what was read before the outer one where the outer one allows it.

With Clang, `bench/dijkstra` took 12% less time, `bench/life` 10%, `bench/ecs` 6% and `bench/paths` 4%. With GCC, `dijkstra` took 22% less: it then picks the smaller child in the heap without a branch. `swap` counts as a change, though it keeps the buffer when that is the `Vec`'s own, so a loop that calls it gains nothing. `tests/cases/loop_header.pithy` has loops that change a `Vec` in each way.

### Bounds and overflow checks in loops

Every index is bounds-checked and every `+`, `-` and `*` on integers is overflow-checked, which are part of what makes the language safe. In a loop each check runs on every pass, and because each can trap, the C compiler can neither vectorize the loop nor keep values in registers across it: a matrix multiply ran 7.9 times slower than Rust's.

**Checked once before the loop** (built Dec 9, 2026, `src/bounds.rs`). In `for j in a..b`, an index that is `j` plus something the loop does not change, such as `i * n + j`, is smallest at `j = a` and largest at `j = b - 1`. One check of both ends before the loop shows every pass in bounds and the arithmetic leading to it free of overflow. The pass emits that check and two copies of the loop: one without those checks, run when it passes, and the loop as written, run otherwise. So no program behaves differently: when some pass would trap, the checked loop runs and traps at the same place after the same output. The matrix multiply went to 1.03 times Rust's time, `bench/life` from 1.26 to 1.13 and `bench/dijkstra` from 1.46 to 1.37.

It covers innermost `for` loops over a range; indexes of arrays, and of a `Vec` or `String` that a local reaches through fields, when nothing in the loop can change its length (the same reasoning as the uniqueness pass, with `push`, `pop` and `truncate` ruled out); and `i64` indexes built with `+`, `-` and `*` from numbers, locals the loop does not change, and the loop variable, added once. A local of the body counts as the value its `let` gives it only if nothing in the pass changes it (fixed Jan 1, 2027: before, `var nr = r` and then `nr += 1` was checked as `r` alone, so an index made from `nr` could read or write out of bounds). A `Vec` index that is written stays checked unless the uniqueness pass has made the buffer unique before the loop, since the write must still check for sharing. A counter, a local from before the loop that the loop changes only by adding or taking away a constant once a pass at most (`total += 1`), ends furthest from where it started, so one check that its first value plus the constant times the number of passes fits covers its arithmetic too (built Dec 9, 2026; `bench/sieve` from 1.24 to 1.11 times Rust's time). A `while` loop that counts, `while m <= n { ...; m += step }`, is treated as a range from `m`'s first value to `n` when it starts with the test, against a bound and with a step it does not change, and changes `m` only with the step, in a statement after which nothing in the pass mentions `m`; a further fact checks that the step is not negative (built Dec 9, 2026; `bench/sieve` to 1.01 times Rust's time). A `for` over a `Vec` or `String`, which counts with a `usize`, is covered too (Dec 9, 2026): `bench/bigstruct` went from 1.02 to 0.92 times Rust's time. It made `bench/nbody` slower, from 1.41 to 1.57: its `for mut b in bs` over five bodies is now vectorized by clang, which loses over five passes a call; `-fno-vectorize` recovers it. Rust's own nbody gap is not Pithy's: a hand-written C version compiled by clang is as slow as Pithy's was. Not covered: other `while` loops, an index reached through another index (`rows[r][c]`), and an index multiplied by the loop variable. The copies grew the C of the benchmarks by 4% and did not change build time measurably.

## Heap data

### Boxes of recursive fields

- **A variant with no payload shares a static box** (built Dec 9, 2026). A boxed field holding `Tree.Leaf` or `Option.None` points at a box in static memory, one per place in the code that makes it, counted `PITHY_BORROWED`: retaining and releasing it leave it alone, and a write through it copies it first, as for any shared box. Every other box is still the value's own. In a tree, half the boxes are leaves, so `bench/binarytrees` went from 60 million allocations to 30 million, from 1.19 times Rust's time to 0.80, and from 1.9 times its peak memory to the same. Rust allocates every `Box` it is given, leaves included.

### Views of part of a buffer

A buffer is `{ count, len, cap, data, items[] }`: `data` points at the buffer's own `items`. A view is a header in the caller's frame, `{ count: PITHY_BORROWED, len, data }`, whose `data` points into the other buffer, and the `Vec` handle is a pointer to that header, so a view is an ordinary `Vec` to every function and to C. `release` leaves a borrowed header alone. `retain`, which runs wherever a value is stored, gives the handle a buffer of its own instead of counting, and that is the copy on store; `unique`, which runs before a change, already copies a buffer whose count is not 1. The ownership pass treats a view as a parameter, borrowed and never dropped, and keeps what it views alive until the view's last use, as it does for a pointer into a place.

What it costs:

- One more load to reach the elements, through `data`. A loop that sums a `Vec` of a million `i64`s and changes each element, 200 times, took the same time before and after at `-O2` (about 395 ms either way; the C compiler keeps `data` in a register), and 6% longer at `-O0`.
- One more word in each buffer.
- Every place that allocates or grows a buffer sets `data`, which is in the C emitter's `vec_alloc`, `vec_room`, `vec_reserve` and `String`'s append.

**Parts that become views** (built Dec 29, 2026, `src/views.rs`). Sema makes a view where a part is read in its own statement, and a copy elsewhere. Before the ownership pass, a copy becomes a view when nobody can tell: it is never stored, changed, or reached by a closure or a pointer, and no statement up to its last use changes the variable or the field it is a part of. So `let rest = line[1..]`, `out += s[a..b]`, `p.out += p.text[a..b]` and the operands of `+` copy nothing, and `s += s[1..]` still does. Left as copies:

- A part of a `Shared` or a global, which another handle can change. A view would hold a count on the whole buffer, so that a write to the box would copy all of it to save a copy of the part.
- A variable with a part of a temporary, `let w = f()[1..]`, which would keep the whole buffer alive.
- A part of one element while another changes, `v[i].out += v[j].text[1..]`: only fields tell places apart, and those of a `@union`, which share their bytes, do not.

**A `Range` in an index** (built Dec 29, 2026). The parser makes a part of `v[a..b]`, but only its index's type tells that `v[r]` is one, so sema finds out in `place_steps`, once it has worked out the index, and reads the two ends out of the struct. Whoever may read a part in place says so before that for any index (`may_be_part`), and an element ignores it.

### Closures in the frame

A closure that is not written as the argument of a call can be stored, so sema gives it a box on the heap for its captures. `src/closures.rs` (built Dec 29, 2026) finds those that never are: when the function only calls the closure or lends it to calls, itself or in another closure that stays in the frame, it reaches its captures through an array of addresses, as a closure lent to a call does. In `let high = fn(k) { return m.vertices[k].z }` inside a loop, the box was an allocation on every pass, while the same closure written in the call made none. pithygame went from 33 boxed closures to 2, and from 959,000 allocations by its first frame to 595,000.

- **It keeps the values from when it was made.** A captured variable that a statement up to the closure's last use could change is copied to a local first. Any other is used where it is.
- **It only reads.** `Env::Frame` marks it apart from a closure lent to a call (`Env::Lent`), which can change what it captures, so a call to it does not stop a part being a view or a read from sharing a count (`own::find_writers`).
- **What it keeps alive goes when it did before.** A copy of a `Shared`, whose `drop` can be seen to run, is held to the end of the closure's block.
- **Left in a box:** a closure given by a branch, `let f = if b { fn... } else { fn... }`, and one passed to `thread.spawn`.

### Strings

A string literal is a view of its static bytes (built Dec 9, 2026): a header in the frame, as for a part, whose `data` points at the literal. So reading one, as in `s += " "` or `f("name")`, allocates nothing, and storing one copies it, as storing a part does. Before, each use allocated a `String` and freed it; a word count that appended a space after each word made 8 million allocations for it. Its bytes can be read but not assigned, and `b.utf8()` on a `Vec[u8]` checks that the bytes are UTF-8, so a `String` is always valid text.

A view lent to a parameter is copied once on entry when the function stores the parameter and then uses it again (fixed Dec 10, 2026). Storing a view puts the copy in the view's own handle, which is safe only when nothing reads the view after; that holds for a view the function makes, but not for one its caller lent. `asset.load_atlas("pictures", ...)` in the game built `dir + "/" + name` in a loop, and the second pass read the buffer the first had grown and freed. Such a parameter is now retained on entry and owned by the function, so each store shares it, and a parameter stored only as its last use is left as it was, so a function that stores its argument only on an error path does not copy a literal on every call.

**A chain of `+` is one `Concat`** (built Dec 29, 2026, `src/concat.rs`). Sema makes one of two pieces for each `+`, and the pass joins a chain, so that `";" + r.str() + ";" + g.str()` adds up the lengths, allocates once and copies each piece once. Before, the first piece was copied to a buffer of its size, which then grew. The pieces are read when the chain is joined, so one stays apart when a statement in between, such as `f(mut s)` in `s + "a" + f(mut s)`, could change it. A first piece that is at its last use and is the only owner of its buffer is appended to in place. A short session of gitfiend-cli went from 18,878 allocations to 11,224 with this and the views above, `bench/ecs` from 176,110 to 64,395, and `bench/json` from 4.65 million to 3.68, 3.5% faster.

**An append is inlined where there is room** (built Jan 1, 2027). `str_append` tests that the buffer exists, has one owner and has room, and copies the bytes; `str_append_slow`, never inlined, does the rest. The C compiler then knows the length of a literal and stores it, where `out += ","` was a call and then a call of `memcpy`. With this, the sort above and the fewer counts, `bench/json` took 12% less time, `bench/words` 16% and `bench/orders` 6%.

The text of a number or a `bool` appended to a `String`, `s += n.str()` or `s + n.str()`, is written into a buffer in the frame and appended from there, with no `String` made for it (built Dec 10, 2026). Integers are written two digits at a time rather than with `snprintf`. `bench/orders` writes 1.4 million numbers into its input and went from 2.00 times Rust's time to 1.46, and `bench/json` from 1.86 to 1.68; Rust's `write!` formats into the buffer it is given in the same way.

## Shared boxes and globals

- **Kept alive while borrowed.** Every use of `s.value` first copies the handle to a temporary, which holds a count until the use ends, so the box cannot be freed mid-call whatever happens to the variable. A read takes a copy, and for most types the handle can go once it is made. For a type with a `drop` the ownership pass counts each use of the copy as a use of the handle, so the `drop` waits for the call to return, and when a `let` holds the copy, for its block to end (fixed Dec 15, 2026; before, `f(o.res.value, mut o)` ran the `drop` inside `f` when `f` replaced `o.res`).
- **Nothing is used after a release.** A release can run a `drop`, so the compiler's own code never uses a pointer into a value after releasing something: an assignment stores the new value before it releases the old one, and a `Map` releases a removed key last.
- **Dead boxes still queue.** A box with a `drop` goes on the same list as any other dead box, and `drop` runs as the list is worked through, so a long chain needs no C stack. A `drop` that kills more boxes while the list is being worked through adds them to it.
- **Set up and torn down around `main`.** A generated function stores the first values before `main` runs, and the values are released after it returns, last declared first.
- **Handles to globals are not counted.** A use of a global takes its static box's address and locks it for a `mut` borrow, with no retain or release, since the box cannot die (Nov 28, 2026; before, each use counted, and gcc warned about freeing a static object when a release was inlined into a `drop`).

## Threads

Built Dec 22, 2026: `spawn`, `join` and cancelling, in package `thread`. A `Thread[T]` is a struct with a `Shared` in it, whose `drop` cancels and joins, so the compiler has no type for it. The rest is two builtins, `start` and `take`, and the checks.

- **Sending** is `send_T(T *h)`, written for each type as `retain` and `release` are: it makes the value the only owner of all it reaches, copying a buffer only when its count is not 1. It runs on the thread that gives the value away, once the other owners of a buffer are all its own. A chain of boxes is followed by recursion, with a stack check.
- **The captures** are sent as the closure's box is filled. The body, a function marked `spawned`, takes each out of the box as it starts, and the ownership pass treats it as a local the function owns, so its last use moves it. The box is freed by the thread that made it, after the join, so its count is never touched by two.
- **The result** is sent by the thread, into room allocated for it, and `join` takes it out.
- **Channels** (Dec 22, 2026). A `Chan[T]` is a struct with one field of type `handle`, a box of the runtime's with an atomic count, which only package `thread` can name. The queue is a list of messages under a mutex in `thread.c`, and knows its values by their size and a function that releases one. `send` is done in place at its call, since a function would borrow the value and its caller would stay an owner. A thread notes the channel it waits on before it looks at whether it is cancelled, and cancelling sets the flag before it looks for that channel, so one of them always sees the other.
- **Parallel loops** (Dec 22, 2026). `par_map` allocates the result and gives the pool in `thread.c` a function that fills a range of it. The workers, one per core but the caller's, start with the first loop and take chunks, an eighth of an even share each; the caller works too. A thread running a loop's body has `pithy_in_par` set, and counts atomically while it is. The caller owns everything it lends until the loop ends, so a worker that takes a handle to it is always a second owner: a write copies, as ever, and nothing lent is freed. Results can share buffers with the elements, since all counts are right when the workers have left. A worker releases its own constants at the end of each loop, for the same reason. `PITHY_PAR` is defined only for a program with a parallel loop.
    - **Elements that `par_each` changes** are the workers' to give up, unlike what is lent. Two of them can be the only owners of one buffer, and both workers copy it at once: each sees the other's count, and the last to finish must free it. So every copy on write releases the old buffer, where before it only counted down.
    - **What it costs.** On 16 hardware threads, a loop of heavy calls ran about 15 times as fast as `map`, and a loop of 16 empty calls took 5 µs. `par_each` over particles of four `f64`s, against `for mut`: 1,000 took 18 µs against 1, 10,000 took 21 against 16, 100,000 took 39 against 166, and 1,000,000 took 239 against 1,660. In a program with a parallel loop, code outside it checks the flag at each count: six of the benchmarks built that way took from 2% less to 3% more time. All workers counting one buffer at once wait for each other, at about 50 ns a copy: 800,000 `get`s of one `Vec` took 40 ms, where `map` took 2.4 ms.
- **Mutable globals** are looked for in `threads.rs`, after monomorphization, by following every function a thread's closure could run.
- **State of each thread's own** is marked `PITHY_TLS`: the stack limit, the lists of dead boxes, the line `--copies` counts for, and each constant that holds a `Vec`, which a thread releases as it ends. It is `_Thread_local` only when `PITHY_THREADS` is defined, for a program that uses the package, so any other program is compiled as before.
- **Tested** under AddressSanitizer with the other cases, and under ThreadSanitizer by `tests/threads.rs`, which also checks that it reports a race when `send` does nothing. On Linux only so far.

## C interop as built

- **Prototypes with `asm` labels.** The compiler writes its own prototype for each `extern fn`, bound to the symbol with an `asm` label so that it cannot clash with a declaration in a system header the runtime includes. A binding therefore needs no C header, and the generated C does not depend on the headers being installed.
- **The builtins are done at the call,** so that `c.from_cstr`, which traps on text that is not UTF-8, reports the line of the call.

### Callbacks

As built (Dec 6, 2026), for binding WebGPU, whose every asynchronous call takes a struct holding a callback and two user-data pointers:

- **One wrapper per function.** The wrapper calls the named function, or the instance the context fixes, and there is one for each, so two pointers to a function are equal. C APIs that unregister a callback by its pointer depend on this. The name is resolved as a function value is, by lowering a closure that calls it and taking the function that closure calls; the closure itself is dropped.
- **A plain value.** An `extern fn` type is plain data, eight bytes, so it can be a field of a struct passed to C, and has `==`. `c.null()` and `c.is_null(f)` take it as they take a `ptr`, which their generic signatures cannot say, so the compiler treats those two calls specially. Its parameters and result must be plain.
- **`Shared` handles as `ptr[u8]` only.** `s as ptr[u8]` and `p as Shared[T]` convert only to and from C's `void *`, since that is the type user data has; any other pointer converts to `ptr[u8]` first.

### The library over libc, step 4

As built in step 4, before modules. Step 4 of phase 6 has since moved the library into the `os` and `time` packages, moved `Result` to the prelude, renamed `OsError` to `os.Error`, `remove_file` and `file_exists` to `os.remove` and `os.exists`, and `unix_time_ns` to `time.now_ns`, and made each package's C side its own. Since Nov 22, 2026, an action with no result returns `Result[(), os.Error]`, using the unit type `()`, so that `try` applies to it:

- **The library is part of the prelude, until modules.** With no modules yet, `os.pithy` is compiled after `prelude.pithy`, and its names are every program's. Its functions are compiled only when called, like the C functions they bind, so a program that uses none of it carries none of it. A clash with one of its names says "by the prelude".
- **The C side goes into the generated C.** `os.c` is emitted after `runtime.h` when a program calls a function bound to a `pithy_os_` symbol, so `emit-c` stays one self-contained file and no second object is built. Its functions are not `static`, which matters only once `--lib` links two Pithy objects together; step 6 of this phase should make them `static` or weak.
- **`args()` is also a function.** `main(args)` gets its arguments from the library's `args()`, which the generated C `main` calls, so code far from `main` can read them too. `args[0]` is the program name, as in C.
- **Errors are values.** The library adds `enum Result[T, E]` and `struct OsError { code: i32, message: String }`. An action with no result returns `Option[OsError]`, because there is no unit type to write `Result[(), OsError]`.
- **What is in it:** `args`, `env`, `exit`, `read_file`, `read_bytes`, `write_file`, `write_bytes`, `append_file`, `remove_file`, `file_exists`, `read_line`, `write_stdout`, `write_stderr`, `eprint`, `unix_time_ns`, `monotonic_ns` and `sleep_ms`. Directories, file handles for streaming, processes and number formatting are left for when a program needs them.
- **POSIX on `-std=c11`.** `runtime.h` defines `_POSIX_C_SOURCE` everywhere but macOS, where it would hide more than it shows, so that `clock_gettime` and `getline` are declared.

## Modules as built

As built in step 1:

- **A directory is already one package.** `pithy build dir` compiles every `.pithy` file in it together, in name order, with no imports yet. `build` writes the program to the current directory, named after the package, as Go does, and refuses to overwrite a directory.
- **One span space.** Each file gets a base offset past the end of the file before it, so a `Span` stays two numbers and needs no file field. The prelude and the library are the first two files.
- **Traps carry a packed location.** The `line` of an IR statement holds the file's index above the low 20 bits and the line in them, so no part of the IR or the C helpers changed shape. The generated C has a table of file names that `pithy_trap` reads. A file past a million lines reports its last line.
- **A trap with no line names the program,** the file or directory the compiler was given.

As built in step 2:

- **The parser resolves package names.** Imports come first in a file, so the parser knows the names they give, and turns `geom.Point`, `geom.f` and `geom.Shape.Circle` into one dotted name, in expressions, types, patterns and bounds. It keeps track of the parameters and variables in scope that have a package's name (`shadowed`), whose `geom.x` in an expression stays a field. A new way to bind a name must call `bind` or `bind_pattern`, or `geom.x` would mean the package there.
- **Declarations are kept under a key per package.** Each map of names in the checker is keyed by `<package>:<name>`, and the prelude's names by the name alone. One lookup finds a name written in a file: a dotted name in its package, and a plain name in the file's package and then the prelude. The file comes from the name's span, so nothing threads a scope through the checker.
- **Declaring a name the prelude has is still an error,** as before modules, rather than shadowing it.
- **Built-in types meet bounds only with the prelude's functions.** Before, the program could give `i64` a function that met its own trait, or replace the derived `eq` of `Option` and `Vec`. Both would now mean different things in different packages, so the first is called but meets no bound, and the second is an error, as is an `eq`, `hash` or `drop` declared outside its type's package. Two tests changed for this.
- **The loader reads imports from tokens.** `pithy::load` finds `pithy.mod`, lexes the `import` lines at the top of each file and reads each imported directory once, so a cycle ends when it reaches a package already read. A path it cannot find is reported before anything is compiled.
- **Not yet:** a bound checked in another package should be met only by `pub` functions, and is met by any. (The library's struct fields counted as `pub` until step 4 made it `os`.)
- **C names carry the package:** `p_<package>_<name>`. Two packages may bind the same C symbol. An `extern type` declared in two packages is two types, as in Go's cgo.

As built in step 3:

- **A listed name is one more key to try.** A name alone is looked up in the file's package, then among the names the file lists, then in the prelude. The order does not matter, since a listed name may not be declared in the package or the prelude.
- **A listed function is called as `pkg.f` is,** in its package only, except that on a type parameter the bound's requirement is still found first. So listing `size` does not hide what `T: Draw` requires.
- **What a list may hold is checked at the import,** once: that the name exists, is `pub`, and is no variable, and that the file's name for it clashes with nothing. Uses of a listed name are not checked again. A listed function name with both `pub` and private functions brings the `pub` ones; a call that picks a private one is an error at the call.
- **The list may span lines,** and the loader skips to its closing brace when it reads a file's imports. A name listed twice in a file is a parse error, as is an empty list.

As built in step 4:

- **The standard library is compiled with every program,** as the prelude is, and its packages come after the program's. A file sees one only through `import "os"`, but `fn main(args: Vec[String])` always has `os.args` to call, with no import. The loader does not look for these paths on disk, so a single file may import them with no `pithy.mod`, and a module may not take one of their names.
- **The sources are in `src/std`,** one directory per package, and the compiler embeds them. Their functions are emitted only when reached, as the prelude's are, and since Dec 21, 2026 as the program's own are: `mono` starts from `main` or the tests. `examples/triangle` in pithygame, a small program that imports large packages, went from 1.67 MB of C to 0.20 MB. `pithy check` still starts from every function, to find a series of ever larger types in one that nothing calls.
- **A standard package's C is included in the generated file,** as `os.c` was, when the program reaches an `extern fn` whose symbol starts `pithy_<package>_`. `time` has its own `time.c`, and `c` has none.
- **A program's own packages give `cc` their `.c` files** as separate inputs, ahead of those on the command line, the main package's included. Compiled apart from the generated C, each keeps its own `#include`s and warnings.
- **Two renames, beyond the table:** `file_exists` and `remove_file` became `os.exists` and `os.remove`. `os.remove` shares a name with the prelude's `remove` for a `Map`, which its `String` first parameter tells apart.
- **The pointer builtins are known by their declared names,** so `c.null()` and a `null` listed in an import both work, in a global's first value too.
- **A name that would be a standard package's,** used without its import, says which import to write.

## Lowering to C

Each construct maps to plain C with no runtime beyond an allocator, a trap handler and the generated retain and release functions.

| Language construct | C output |
| --- | --- |
| Struct, enum, fixed array | `struct`, tagged `union`, array wrapped in a `struct` |
| Immutable borrow | By value up to 16 bytes, by address above that |
| `mut` borrow | `T *`. `restrict` was measured and left out (see phase 7 in `design.md`) |
| `Vec[T]` | One pointer to `{ count, len, cap, data, items[] }`, where `data` points at `items`, or into another buffer for a view; `NULL` when empty |
| `String` | The same buffer as a `Vec[u8]` |
| `Map[K, V]` | One pointer to `{ count, len, cap, control bytes, slots[] }`; `NULL` when empty |
| Box of a recursive field | One pointer to `{ count, value }`; never `NULL` |
| `Shared[T]` | One pointer to `{ count, weak, busy, value }`; never `NULL`. `weak` counts the `Weak` handles, plus one while any `Shared` is left, and the box is freed when it reaches zero |
| `Weak[T]` | One pointer to the same box |
| Copy | `memcpy` plus a generated `T_retain`; plain data skips the retain |
| Drop | A generated `T_release`; plain data skips it |
| Mutation of a copy-on-write type | `T_make_unique(&handle)`, then the write |
| Non-escaping closure | Function pointer plus a pointer to a stack array of captured addresses; the body is a C function that takes the array first |
| Escaping closure | The same pair, unless it [never leaves the function](#closures-in-the-frame), with the pointer into a reference-counted box that holds a copy of each captured value and a function to free it; `NULL` when nothing is captured |
| `ptr[T]` | `T *` |
| `extern type T` | An incomplete `struct`, used only behind a pointer |
| `extern fn` | A prototype bound to the C symbol with an `asm` label; one of the standard library's own C that passes only numbers, a prototype with its real name |
| Lend to a `ptr[T]` parameter | `&place`, or `Vec_T_data(v)` after `make_unique` for `mut`; a static zero-length area for an empty `Vec` |
| `extern fn(A): R` | A C function pointer to a generated wrapper with the C calling convention |
| `@export fn` | An unmangled C function; `mut` parameters as `T *` |
| Trap | Call to a `noreturn` handler with file and line |

```c
// fn scale(mut p: Point, k: f32) { p.x *= k; p.y *= k }
static void scale(Point *p, float k) {
    p->x *= k;
    p->y *= k;
}

// world.entities[i].pos.x += 1
Vec_Entity_make_unique(&world.entities);
bounds_check(i, world.entities->len, __FILE__, __LINE__);
world.entities->data[i].pos.x += 1;
```

### The standard library's C is inlined

The C side of `math` is in the same file as the program in a release build, so that `math.floor` is one instruction. An `asm` label hid it on macOS (fixed Dec 27, 2026): Clang took the labelled prototype for another function than the one defined, and each `floor`, `min` or `sqrt` was a call. A function that takes and gives only numbers is now declared and called by its real name. Making a tile of pithygame's ground, which is mostly noise, took about 5% less time. A signature with a pointer keeps the label, as its C type can differ from the definition's (`const char *`, for one).

### Each C file has only the declarations it needs

A dev or fast build compiles a C file for each source file, and all of them used to start with every type, prototype, helper and constant of the program: 42,000 lines in pithygame. So a change to one number in a constant compiled 69 of its 70 files again. Since Dec 28, 2026, `src/cdecls.rs` splits that text into declarations and gives each file those its code names, and those they name in turn. In pithygame, built with `--fast`, that change went from 2.3 s to 0.45 s, as only one file uses the constant, a change to one function from 0.54 s to 0.45 s, and a build from nothing from 2.3 s to 1.9 s.

The split reads the C rather than having `cgen` note each name it writes, so a new form of declaration in `cgen` has to be one that `cdecls.rs` knows. A name it misses is an error from the C compiler, which `tests/golden.rs` finds, since it compiles every case this way with warnings as errors.

### C hazards

- **Evaluation order.** C leaves argument order unspecified. Emit explicit temporaries to get left-to-right evaluation.
- **Signed overflow.** It is undefined in C. Overflow traps, so emit checked arithmetic.
- **Aliasing.** `restrict` on `mut` borrows, which exclusivity would prove, changed no benchmark and is not emitted. Whether `-fno-strict-aliasing` is needed once `unsafe` pointer casts are common is still open; it is not passed today.
- **Deep release.** Releasing a long chain of boxes or `Shared`s would recurse once per node. A box whose count reaches zero goes on a list, linked through its count field (through the borrow flag for a `Shared`, whose count must stay zero for any `Weak` left), and the outermost release frees the list in a loop. This needs no memory and a fixed amount of stack. The derived `eq` and `hash` still recurse once per box; on a very long chain they trap with a stack overflow.
- **Stack overflow.** C gives no defined behaviour when the stack runs out. Each function compares its frame address against a limit worked out in `main` from the stack size, and traps before the stack is exhausted.
- **Sanitizers.** Run the compiler's test suite under ASan and UBSan from the first phase.

### Patterns

A `match` whose arms are all variants with names or `_` for their values is a `switch` on the tag. Any other is a chain: each arm's tests, a variant's values tested only once its tag has matched, then its guard. An exhaustive chain does not test its last arm. A guard sees copies of the bindings, which the arm binds again for its body, by reference for `match mut`. `if mut` tests and binds the same way, with the `if` as the branch.
