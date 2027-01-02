# Friction

What got in the way while writing real programs in Pithy, so that it can be weighed against the rest of the work. Most of it comes from porting stargame to Pithy (`../pithygame`), which exercises the C interop hardest.

Each entry says where it was hit, what it cost, what was done instead, and where design.md already speaks to it. An entry is a report, not a decision: what to do about it is decided in design.md, and the entry then points there and is ticked.

The first section is the copies and allocations a program could not avoid, because there was no way to borrow what it needed. design.md promises that a copy is cheap (a `memcpy` and a count per handle) and that a buffer is copied only when a shared one is changed; these are the places where a program pays more than that anyway.

## Copies and allocations that borrowing would avoid

- [x] **A part of a `Vec` or `String` is a copy.** `v.slice(a, b)` makes a new buffer, and there is nothing else to pass a part with. So code that only needs to read a part, or to lend it, allocates and copies it first.
  - Seen in pithygame:
    - `sdl/sdl.pithy` `save_png` lends each row to `memcpy` as `image.pixels.slice(y * row, (y + 1) * row)`.
    - `render/gpu.pithy` `save` and `asset/atlas.pithy` `compose` copy rows with `pixels.overwrite(at, all.slice(start, end))`.
    - `json/json.pithy` compares `p.text.slice(p.at, p.at + w.len) != w`.
    - `yaml/yaml.pithy` trims `line.slice(1, line.len).trim_start()`, which is two new strings.
  - **Cost:** saving a 1890 by 978 screenshot copies its 7.4 MB of pixels five times and makes 1,957 allocations: one for the mapped buffer (`c.copy_to_vec`), then per row, a `slice` and an `overwrite` in `gpu.save`, and a `slice` and the `memcpy` in `save_png`. Straight from the mapped buffer into SDL's surface would be one copy. The parsers allocate for each token they look at.
  - **Fixed Dec 8, 2026:** `v[a..b]`, `v[a..]` and `v[..b]` are views when read where they are written, as an argument, a receiver, a `for` collection, or with `.len` and `[i]`, and a copy when stored; `unsafe { p[a..b] }` views C memory; `slice` is gone. design.md: Views of part of a buffer. Was: `v[a..b]` as a read-only borrow, with read-only collection parameters passed as views. design.md's earlier Slices section said a `Slice[T]` "can ship later". `std/vec` already has a private `copy_range(mut v, at, from, start, end)`, which `overwrite`, `slice` and `append` use; making it public was considered and put off on Dec 7, 2026, in favour of a general answer.
- [x] **Reading C memory into a `Vec` makes a temporary per piece.** `c.copy_to_vec(p, n)` only makes a new `Vec`, so filling one from several places in C memory is a new `Vec` and a second copy each time.
  - Seen in `sdl/sdl.pithy` `image_of`: `pixels.append(unsafe { c.copy_to_vec(at, row) })` for each row of an `SDL_Surface`, whose rows are `pitch` apart.
  - **Cost:** an allocation and an extra copy of every row of every image loaded or every glyph drawn.
  - **Possible direction:** an `unsafe` copy from a pointer into a `Vec` that is already there, such as `c.append_from(mut v, p, n)`, or a `Slice` over C memory.
  - **Fixed Dec 8, 2026:** `pixels.append(unsafe { p[a..b] })` views the C memory and copies it once. `image_of`, `gpu.save` (which no longer copies the whole mapped buffer first) and `wgpu.text` use it. With the other uses of parts, a 10-frame screenshot run of the game went from 82,547 allocations to 75,486, with the same pixels.
- [x] **A `[...]` lent to C for one call is put on the heap.** In the arguments of an extern call, a `Vec` literal in a `ptr[T]` field is allocated, filled, lent and released, though it never outlives the call and its length is known.
  - Seen throughout `render/renderer.pithy`: every `color_attachments: [...]`, `entries: [...]` and `attributes: [...]`. `pithy emit-c` shows `vec_alloc_Vec_Entry(2)` and a `release_Vec_Entry` around the call.
  - **Cost:** about 30 heap allocations a frame in the renderer, two for each pass and its bind group, for data a stack array would hold.
  - **Possible direction:** a literal that is only lent is a C array in the caller's frame.
  - **Decided Dec 8, 2026:** a `[...]` with elements that is only lent is a fixed array in the caller's frame. design.md: Lending pointers to C.
- [x] **Looping over a literal allocates.** `for c in [a, b, c, d]` makes a `Vec` each time the loop is reached. A loop over a fixed array does not, but the literal has to be given an array type first.
  - Seen in `render/overlay.pithy` `rounded` and `glyph`, which loop over the four corners of a quad, and also collect them in a `Vec` to push the two triangles.
  - **Cost:** two or three allocations for every glyph and shape of the UI, every frame.
  - **Possible direction:** a literal that is only looped over is a fixed array.
  - **Decided Dec 8, 2026:** a `[...]` written as the collection of a `for` is a fixed array. With the previous entry, about 150 allocations a frame fewer in the game. The corners `overlay` collected in a `Vec` for `quad` are a fixed array since parts were built, passed to `quad`'s `Vec` parameter as a view.
- [x] **A part as an operand of `+` is a copy.** `digits[..point] + digits[point + 1..]` copies both parts and then makes the result, where reading them in place would do.
  - Seen in `json/json.pithy`, formatting numbers.
  - **Cost:** two allocations per number written; small.
  - **Fixed Dec 29, 2026:** the parts are read in place, and a chain of `+` allocates once. So is `out += s[a..b]`, and a part in a variable that is only read. internals.md: Views of part of a buffer.
- [ ] **Changing a `Map`'s value through a local copies it every time.** `var list = by_region[k else []]; list.push(c); by_region[k] = list` reads like the way to add to a list in a map, but `list` shares its buffer with the map's value, so each `push` copies the whole list.
  - Seen in `bench/orders`, Dec 9, 2026, writing it the obvious way first. `by_region[k else []].push(c)` changes it in place.
  - **Cost:** orders ran at 3.9 times Rust's time instead of 2.0; half the time was `vec_unique` and the release of the old copy. Nothing warns, and the slow form is the one a reader of other languages writes.
  - **Can be found since Dec 22, 2026:** `pithy run --copies` lists the line of each `push` with how many copies it made. The slow form still compiles without a word. design.md: Finding copies.
- [x] **Parts of a split that are indexed are copies.** `let parts = line.split(",")` and then `parts[3]` gives a `Vec[String]` of copies, where only reading the parts is needed; Rust collects views.
  - Seen in `bench/orders`: six allocations per line, most of the extra 4.5 million allocations against Rust.
  - **Partly fixed Dec 15, 2026:** `for part in text.split_each("\n")` lends each part to the loop body. `orders` uses it for its lines, and went from 1.47 times Rust's time to 1.37 and from 48 MB to 32.
  - **What is left:** the fields of a line, which are indexed. Read through `split_each` as well, `orders` runs at 1.14 times Rust's time with 1.9 million allocations instead of 4.9, but needs a loop that counts fields, or records where each starts, and is harder to read; so it keeps `split`.
  - **design.md:** Views of part of a buffer. Indexing the parts without copies needs a collection of views, and a view cannot be stored.
  - **Fixed Dec 29, 2026:** `line.split_ranges(",")` gives a `Vec[Range]`, and `line[f[3]]` reads a field in place. With it, `orders` makes 3.07 million allocations instead of 4.88 and runs 6% faster.
- [ ] **A container cannot hand out one element to change.** A component store looks an entity up through its table of slots, but no function can give the caller the element to change, as Rust's `get_mut(e)` does, since a function returns values, not references. So `damage` in `bench/ecs` reaches into the store's own table, `w.health.dense[w.health.slot[e]] -= 30`, and every system that writes a component by id would do the same.
  - Seen in `bench/ecs`, Dec 10, 2026, the first idiomatic version.
  - **Cost:** no time, since indexing is as fast; the cost is that the store's layout leaks into every caller. The alternatives are a function taking a closure, `w.health.update(e, fn(mut h) { h -= 30 })`, or one per operation, `w.health.add(e, -30)`.
  - **design.md:** Returning a view: "a function that wants to return part of a collection returns an index or a key". A `for mut h in w.health.at(e)` loop over at most one element, through the loop-body form of `for`, would give the borrow without a returned reference; it works today, but reads oddly for one element.
- [x] **`pithy fmt` treated `in` as a name.** Its keyword list still had `of`, so `for x in [1, 2]` became `for x in[1, 2]`, which looks like indexing a variable `in`. Fixed Dec 8, 2026, with a test; pithygame had six such loops. A test now also checks the formatter's list against the lexer's (`tests/fmt.rs`), as one already did for the Sublime syntax.
- [x] **No local borrow of a place.** `let g = r.gpu.value` copies the value. For most types that is cheap, but while the copy lives, changing the original copies its buffers. For a type with a `drop` it is an error, so `Gpu`, which holds the GPU's handles, can only be reached through the whole path.
  - Seen in `render/renderer.pithy` and `render/overlay.pithy`: `let gpu = r.gpu`, then `gpu.value.queue`, `gpu.value.device` and so on, about 30 times. It was 7 errors before the pattern was found.
  - **Cost:** mostly words, plus a count on the `Shared` for each; the hidden cost is the copy-on-write a copied local can cause.
  - **Decided Dec 15, 2026:** no borrow form. `let g = r.gpu.value` is allowed for a type with a `drop`, as a read-only copy that keeps the box alive until the block ends, and a `let` of a place takes no count, so causes no copy-on-write, unless the place changes while the variable is still used. design.md: Reading a place into a `let`. pithygame still has the long paths.
- [x] **Reading a collection while changing one element copies the collection.** The exclusivity rule rejects reading `v` inside `for mut x in v`, so the obvious fix is a snapshot, `let all = v`, which then makes the first write copy the whole buffer.
  - Seen in `tools/wgpugen` `settle_defaults`, which fills each struct's defaults from the other structs.
  - **Cost:** a copy of the buffer, and a count for each handle in each element, every time it runs. Here, once over 92 structs; in a game loop over entities it would be every frame.
  - **Workaround:** loop over the indices and assign `v[i].field = ...`, which copies nothing. Nothing points a reader to it.
  - **Dec 8, 2026:** the error inside a `for mut` loop over elements now says to loop over the indices, and why a copy made first is not the answer.

## Other friction

- [x] **Method syntax does not reach a package's own functions on a `Vec` of its own type.** `out.quad(corners)` on a `Vec[UiVertex]` looks only in package `vec`, so a helper written in the same file has to be called as `quad(mut out, corners)`.
  - Hit 8 times in two sessions: twice in `tools/wgpugen` and 6 times in `render/overlay.pithy`. Every time it was written as a method first.
  - **design.md:** Methods and bounds. "A type's methods are in the type's package" was decided Dec 2, 2026, so that `x.f()` means one thing from every package. A change would have to keep that, for example by also searching the package of `T` for `Vec[T]`.
  - **Decided Dec 8, 2026:** `f(x)` and `x.f()` are the same call, looking among the file's names and in the package of the type of `x`; when both have an `f` for `x`, the call is an error. design.md: Methods and bounds.
- [ ] **A function cannot make a value that lends.** Only the literals written in the call lend, so a helper cannot turn a `String` into the `{data, length}` view C wants.
  - Seen in `render/renderer.pithy`: `wgpu.StringView { data: vs, length: vs.len as usize }` is written out 9 times, for entry points and labels.
  - Also a pointer field that is there only sometimes: a pass's `timestamp_writes` is lent when the GPU is timed, and null when not. Since only literals written in the call lend, pithygame's `render/renderer.pithy` `open_pass` writes the whole `begin_render_pass` call twice, once with `timestamp_writes: [...]` and once without (Dec 18, 2026).
  - **design.md:** "Lending pointers to C". A `from`-like conversion applied where a literal lends, or a way for a function's result to borrow its argument for the call, would cover it. The field that is there only sometimes is fixed: a `ptr[T]` is lent an `Option[T]` (Dec 31, 2026; "Lending an `Option`").
- [ ] **What a field default can be.** A default is a constant, and constants cannot hold a `Map` or NaN.
  - A `Map` field has to be given in every literal: `Font { faces: [] }` in `render/text.pithy`, and `Gen { zeros: [] }` in `tools/wgpugen`.
  - WebGPU's `depthClearValue` defaults to NaN, so its field has no default and every depth attachment must give it.
  - A struct whose private fields all have defaults still cannot be written in another package. design.md's "Field defaults" entry notes this as possible later.
  - An empty `Vec` default is refused if its element holds a `Shared`: `readbacks: Vec[Readback] = []`, in pithygame's `render/timing.pithy`, was "a constant cannot hold a `Shared[Mapping]`", though an empty `Vec` holds none. The field has no default, and the literal that turns the timer off gives `readbacks: []` (Dec 18, 2026).
  - An empty `Map` is refused whatever it holds: `m: Map[i64, String] = []` is "a constant cannot hold a `Map[i64, String]`". Hit in pithyui, along with the `Vec` of `Shared` again; its constructors give the empty values instead (Dec 31, 2026).
- [ ] **A `drop` runs only in a `Shared`.** A type that holds C handles and is kept as a field of another cannot give them back itself: it has to be boxed, or have a `release` its owner's `drop` calls.
  - Seen in pithygame's `render/timing.pithy`: `GpuTimer`'s query set and buffers are released by `Renderer`'s `drop` calling `r.timer.release()`, as `Target`s already are with `release_target`. A missed call leaks the handles rather than failing (Dec 18, 2026).
  - **design.md:** the decision that a `drop` belongs to a value in a `Shared` box.
- [x] **A trap in the standard library reports the library's line.** An out-of-bounds `overwrite` traps at `<std>/vec.pithy:N`, not at the call that went wrong.
  - So the program's own line has to be found from the stack, and the golden tests cannot check these traps, as they expect a line in the test file.
  - **Possible direction:** a std function that checks its arguments reports its caller's line, as Rust's `#[track_caller]` does.
  - **Fixed Dec 15, 2026:** `overwrite`, `insert`, `remove`, `swap` and `truncate` on a `Vec`, `math.abs`, and the `os` functions that trap on text that is not UTF-8 or a negative size report the line of the call. design.md: Modules, "A library trap caused by an argument".
- [x] **Shadowing a package's name through a pattern.** The parser no longer treats `name.f` as package `name` after `let`, `var`, a parameter, a `for` variable or a closure's parameter named `name` binds it. It did not do so for names bound by `match` and `if let` patterns.
  - **Fixed Dec 27, 2026**, when a variable came to hide an imported package of its name: one bound by `match` or `if let` does too.
- [x] **The language server has its own copy of the compiler.** `pithy-lsp` links the compiler as a library, so `cargo install --path .` updates `pithy` but not the language server, which goes on reporting the old compiler's errors until `cargo install --path lsp` too. From Dec 7 to Dec 8, 2026, an editor showed every `= value` on a field as a parse error, because `pithy-lsp` was built on Dec 6, before field defaults.
  - **Possible direction:** one command that installs both, or a language server that says which compiler commit it was built from when it differs from `pithy --version`'s.
  - **Fixed Dec 11, 2026:** `pithy --version` prints the commit, and `pithy-lsp` shows a warning in the editor when it starts if the `pithy` on its `PATH` was built from another. An install command was left out: `pithy` cannot install itself from a fresh clone, so it would only wrap the two `cargo install` lines.
- [x] **Floats have no `compare`, so sorting by one means writing the order out.** `sort_by` over points by `x` then `y` could not use `a.x.compare(b.x)`; it became five lines of `<`, `==` and `Order.*`.
  - Seen in `designs/asteroid3/main.pithy`, `hull`, Dec 9, 2026.
  - Presumably left out for NaN. A `total_compare` (IEEE totalOrder, as Rust's `f32::total_cmp`) would give a sort key without saying NaN is ordered for `<`.
  - **Fixed Dec 21, 2026:** `a.total_compare(b)` in the prelude, with a `NaN` last. design.md: Ordering.
- [x] **A prelude function's name cannot be reused for a function with other parameters.** `fn hash(x: i64, y: i64, seed: i64): f32` in a program was an error, "already defined for `i64` by the prelude", and every call after it was reported as having too many arguments. Renamed to `scramble`.
  - Seen in `designs/asteroid3/noise.pithy`, Dec 9, 2026. The second error, on each call, was noise after the first.
  - **Fixed Dec 21, 2026:** functions share a name when their parameters differ in number or in the type of any of them, and a compiler-called name such as `hash` is one only with its own number of parameters. design.md: Overloading on every parameter.
- [x] **A fixed array and a `Vec` of the same bytes do not meet.** `const FLAT: [u8; 4]` could be appended to a `Vec[u8]`, but not compared with a part of one (`v[0..4] == FLAT`) or given where an `if` arm is a `Vec[u8]`. Declaring it `Vec[u8]` was the fix.
  - Seen in `asset/atlas.pithy` and its test, Dec 9, 2026. The quick reference says a fixed array is passed to a `Vec` parameter without a copy, which suggested `==` would accept one too.
  - **Fixed Dec 21, 2026:** a fixed array is taken wherever a `Vec` of its elements is wanted. design.md: A fixed array is taken where a `Vec` is wanted.
- [x] **A receiver inside a value that an argument changes is read before the change, without a word.** In `g.marks.get(g.mark(id, kind))`, where `mark` pushes onto `g.marks` and gives the new id, `get` saw `marks` as it was before the push, and trapped with `index out of bounds`.
  - Seen in `game/mark_test.pithy` in pithygame, Dec 17, 2026. `print(w.bag.at(w.add(7)))`, with a `World` holding a `Bag` holding a `Vec`, shows it alone. The fix was a `let` for the id.
  - It follows from evaluating left to right, but reads as one step after another, and the trap points into `get`, not at the call. Where the stale value does not trap, the result would just be wrong.
  - **Possible direction:** an error or a warning when an argument takes `mut` of the place that an earlier argument or the receiver borrows, as two overlapping `mut` arguments already are.
  - **Fixed Dec 21, 2026:** an error at the argument that makes the change, unless what was read is a number, a `bool` or a handle. design.md: The static check.
- [x] **A list of float literals looped over is `f64`, whatever the loop body multiplies it by.** `for side in [-1.0, 1.0] { ... side * HEADLIGHT_APART ... }`, with an `f32` constant, was "`*` needs operands of the same type, found `f64` and `f32`". The fix was `let sides: [f32; 2] = [-1, 1]` before the loop, as a `for` has no place for a type.
  - Seen in `game/game.pithy` in pithygame, `add_headlights`, Dec 18, 2026. A literal on its own takes its type from where it is used; a literal in a list in a `for` does not.
  - Again in `designs/station/main.pithy`, Dec 18, 2026, with a typed element in the list: `for y in [0, half]`, where `half` is an `f32`, made a `Vec[i64]` from the first element and reported "expected `i64`, found `f32`" at `half`, then four more errors where `x` and `y` were used. The list's other element said what it was, so the literal `0` could have taken `f32` from it, as a call's literal first argument takes the type of the next argument that has one (stargame gap 12). Fixed with `let starts: Vec[f32] = [0, half]`.
  - **Fixed Dec 19, 2026, for the second case:** a literal first in a list takes the type of a later element with one, so `[0, half]` is a `Vec[f32]`. The first case stays: a list of literals only takes no type from how the loop body uses it, which would be a later line deciding this one. design.md: A literal first in a list.
- [ ] **A one-line closure that gives a value needs `return`.** `g.sparks.retain(fn(s) { s.age < s.life })` was "this closure must return a value of type `bool` on every path; its last line is not its value". The error says how to fix it, but predicates passed to `retain`, `filter` and `sort_by` are the common case, and each costs a round with the compiler. Seen in stargame (Dec 18, 2026).
- [ ] **A field default cannot call a function, even a pure one on constants.** `flicker: Rand = rand(17)` in a struct was "this must be known when the program is compiled"; the fix was `Rand { state: 17 }`, which works only because the field is visible in the same package, and skips what `rand` does to the seed. Seen in stargame (Dec 18, 2026).

- [x] **`Map` has no `clear`, though `Vec` does.** Forgetting a cache in pithygame's `game/lamps.pithy` (`update`, Dec 19, 2026) was `ch.kept.clear()`, which reported "there is no function `clear` for `Map[...]`; `clear` takes `game.Chosen` first", pointing at an unrelated function of the package. `ch.kept = []` works, but drops the table's room, which a `clear` that keeps it would not; a cache that is cleared now and then and refilled to about the same size pays to grow it again each time.
  - `pithy doc map` lists `get`, `has`, `remove`, `keys` and `values` only.
  - **Fixed Dec 19, 2026:** `m.clear()` drops every entry and keeps the table's room. design.md: `clear` on a `Map`.
- [x] **A package cannot list a function that has the package's own name.** Moving pithygame's asteroid noise into a package `noise`, `import "stargame/noise" { noise, fbm }` was "`noise` is the name of an imported package; import it under another name with `as`". The function was renamed to `noise2`, and its four calls with it. Without the list it would have been `noise.noise(p, seed)`.
  - Seen in pithygame's `noise/noise.pithy` and `designs/asteroids/main.pithy`, Dec 19, 2026. The error is clear; the cost is that a package named for what it does cannot have its main function share that name and still be imported by name, which is the usual way to name both.
  - **Possible direction:** let a listed name shadow the package's own name in that file, as a local variable already does, since `noise.` is then never written.
  - **Fixed Dec 21, 2026:** a listed function can have an imported package's name, and hides nothing: `noise(p)` is the function and `noise.f(p)` the package. (A local variable does not shadow a package, as said above; it is an error.) design.md: Named imports.

- [x] **A `match` on a field borrows the whole value for its arms, even when they bind copies.** `match g.place { Place.Approach(a) => g.approach(a) }` is "cannot mutably borrow this place: `g` is borrowed by the enclosing `match`", though `a` is a copy and nothing in the arm reads `g.place` through the match.
  - Seen in pithygame's `game/dive.pithy`, `fly` and `back_to_space` (Dec 20, 2026). The fix was to copy it first, `let place = g.place` and `match place`. That costs a copy of a struct that holds the parked world's `Cmp`s (shared buffers, so cheap here), and a line that reads as noise.
  - A `match` whose arms bind by value could end the borrow once the arm's bindings are copied.
  - **Fixed Dec 21, 2026:** a `match` arm holds no borrow, as its names are copies; `match mut` still does. design.md: Scoped borrows.

## Learning Pithy from its docs

From agents that wrote small programs (an assembler and stack VM, a JSON parser and query tool, a ledger with nested transactions, a CSV summary, a calculator) with only `docs/quick.md` and `pithy doc`, against the same programs written in Rust, Dec 11, 2026. Every program passed its hidden tests in both languages; Pithy took 33–66% more tokens and 10–82% more time, about twice the tool calls, and only 2 of about 27 compiles failed. The extra went on finding out what the standard library does, by reading docs and writing probe programs, more than on the language.

- [x] **No checked arithmetic.** Overflow traps, and there is no `checked_add` or similar to get an `Option` instead, so a program that must report overflow detects it by hand with `+% -% *%` and sign or division tests. There is also no constant for the least `i64`; agents wrote `-9223372036854775807 - 1`.
  - Seen in both VM runs, which must report `overflow` as a runtime error. `pithy doc checked` finds nothing.
  - **Cost:** the largest single cost in the VM task, which took Pithy 88s against Rust's 62s; Rust's `checked_add`, `checked_div` and `checked_rem` cover every case, including the least value divided by -1.
  - **Fixed Dec 11, 2026:** `math.checked_add`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem` and `checked_neg`, for every integer type. design.md: Checked arithmetic. Each type's least and greatest value is `@min_of(T)` and `@max_of(T)` since the same day; design.md: Integer bounds.
- [x] **`print` and `os.write(1, ...)` come out of order.** `print` and `os.write_stdout` go through C's `stdout` buffer, and `os.write` does not, so `print("one")`, `os.write(1, "two\n".bytes())`, `print("three")` piped gives `two`, `one`, `three`. Nothing in `pithy doc os` says so.
  - Agents suspected it and sent all output through one path. One that had not would have passed its own tests at a terminal and failed in a pipe.
  - **Possible direction:** `os.write` to fd 1 or 2 flushes `stdout` first, as `write_stderr` already does.
  - **Fixed Dec 11, 2026:** `os.write` to fd 1 or 2 flushes `stdout` and `stderr` first; `tests/cases/os_stdio.pithy` checks the order through a pipe.
- [x] **No way to read all of standard input.** `read_line` is the only reader the quick reference shows, and it traps on a line that is not UTF-8. Every agent that needed bytes or the whole input found `os.read(0, n)` in `pithy doc os` and wrote the loop over its `Result[Option[Vec[u8]]]`; whether that mixes safely with `read_line`'s buffer is not said.
  - Seen in the VM, JSON and calculator runs.
  - **Possible direction:** `os.read_stdin(): Result[Vec[u8], Error]`, as `read_bytes` is for files.
  - **Fixed Dec 15, 2026:** `os.read_stdin()` gives what is left of the input as bytes, and can follow `read_line`. The guide says that `os.read(0, n)` misses what `read_line` has read ahead.
- [x] **What `read_line` does with `\r\n` is not said.** "Without its line ending" reads as possibly only `\n`. It removes the `\r` too, but all 4 agents that used it stripped it again to be safe.
  - **Fixed Dec 15, 2026:** the guide, the quick reference and `pithy doc` say that it removes `\r\n` too.
- [x] **What `parse_int` does on overflow is not said.** It gives `None`, but two agents wrote their own digit parser rather than rely on it, and one wrote a probe program to find out.
  - **Fixed Dec 15, 2026:** the guide, the quick reference and `pithy doc` say that it gives `None`.
- [ ] **`words` and `trim` take line endings too, and there is no form that takes the characters.** A format that splits on spaces and tabs only needs its own splitter and trim; every agent whose spec said so wrote one.
- [x] **Zero-padding a number is by hand.** `pad_start` pads only with spaces, so cents as `D.CC` is `if c < 10 { "0" + ... }`. Seen in the CSV summary and the ledger.
  - **Fixed Dec 21, 2026:** `s.pad_start(width, "0")`, and any other fill, for `pad_end` too. design.md: Padding text.
- [ ] **Deep recursion overflows sooner than expected, and the docs do not say.** A recursive JSON printer in a plain build uses about 2 KB of stack a level; both JSON programs handle 5,000 levels and trap at 20,000 with `trap: stack overflow` at the line, which is a good report. One agent split large `match` arms into functions to get further; the Rust agents ran on a thread with a 1 GiB stack, which Pithy has no way to ask for.
- [x] **`const` inside a function says `expected an expression, found const`.** It does not say that constants are top-level only.
  - **Fixed Dec 15, 2026:** the error says to declare it at the top level, or to use `let`.
- [x] **Whether `Shared` is needed for a recursive enum is not in the quick reference.** The compiler adds the boxes, but an agent writing a calculator avoided an expression tree, and evaluated in postfix instead, because it could not tell.
  - **Fixed Dec 15, 2026:** the quick reference says that the compiler adds the boxes.
- [x] **Updating a struct in a `Map` is not shown.** `m[k].field += x` works and `if mut Option.Some(r) = m.get(k)` is "cannot mutably borrow a temporary value"; an agent tried the second first.
  - **Fixed Dec 15, 2026:** the errors for changing what `get` gave, in an `if mut` or through a name bound by `let ... else`, `if let` or `match`, say that it is a copy and to use `m[k]`. Before, the one for `let ... else` said to use `var`, which changes only the copy. Changing a value only if it is there still looks the key up twice, with `m.has(k)` and `m[k]`.

## Splitting a package

From splitting pithygame's `game` into a package for each feature, Dec 27, 2026.

- [x] **Test helpers cannot be shared between packages.** What a `_test.pithy` file declares is seen only in its own package, so splitting a package splits its tests from the helpers they share.
  - Seen in pithygame: 16 helpers (`alone`, `ship`, `play` and so on) used by the tests of what are now five packages.
  - **Cost:** a package of ordinary `pub` functions, `game/testkit`, that only tests import, though nothing says so or keeps the program from importing it.
  - **Decided Dec 27, 2026:** left as it is. A package of `pub` helpers is the way to share them. A build leaves out what the program does not reach, and `pithy dead` lists the helpers as used only by tests. If it comes up again, a directory whose name ends in `_test` could be a package that only test files and other such packages can import, as `_test.pithy` and `_test.c` files are only for tests.
- [x] **`pithy test` cannot run one package that has others below it.** `pithy test game` also tests every package under `game/`, and `pithy test game/play_test.pithy` does not see the rest of the package, so it fails with `unknown type`.
  - **Cost:** to run packages' tests side by side without running any twice, the script copied the project and deleted the nested tests from the copy.
  - **Fixed Dec 27, 2026:** `pithy test` tests packages in parallel, so nothing needs to run them side by side: pithygame's 304 tests take 16 s where they took 54 s. A test file named alone is compiled with the rest of its package, by `pithy check` as well, and only its own tests run. There is still no way to run a package without those below it, except a file at a time.
- [x] **A package's name is taken from every local in the files that import it.** `planets`, `asteroids` and `gpu` are natural names for both. A listed import, `import "stargame/game/planets" { Maps }`, takes the name too.
  - **Cost:** locals renamed in three files, and the GPU's package named `graphics` rather than rename `gpu` throughout its users.
  - **Fixed Dec 27, 2026:** a parameter or variable can have the name of an imported package, and hides it until the end of its scope. A use of the package there is an error that says so.

## Descriptors with an optional part

From giving pithygame's scene a depth buffer, Dec 29, 2026.

- [x] **A `ptr` field cannot be lent something in one case and be null in another.** A field takes a value to lend, or a `ptr` such as `c.null()`, and an `if` between the two has no one type. An empty `Vec` does not do either, as it lends a pointer that is not null.
  - Seen in pithygame, `game/render/renderer.pithy`: `object_pipeline` and `height_pipeline` are the same 30-line descriptor, but for `depth_stencil`, the targets and the samples; and `open_pass`, `open_scene` and `post_pipeline` each write their descriptor twice, for `timestamp_writes` or `blend`.
  - **Workaround:** the whole call written out once for each case.
  - **Fixed Dec 31, 2026:** a `ptr[T]` is lent an `Option[T]`, `None` being null. design.md: Lending an `Option`.

## Asking about the elements of a `Vec`

From cutting pithygame's rocks into pieces, Dec 29, 2026.

- [x] **There is no `any` or `all` for a `Vec`.** I guessed both while asking whether every corner of a triangle is on one side of a line.
  - Seen in pithygame, `engine/mesh/mesh.pithy`, `piece`.
  - **Workaround:** a loop. It was needed there in the end anyway, as lists made for each of 180,000 triangles cost about 0.04 s.
  - **Fixed Dec 31, 2026:** `v.any(f)` and `v.all(f)`, in `vec`. design.md: Asking about a `Vec`'s elements.
- [x] **Trying one `Option` after another nests a `match` for each.** `game/models.pithy` asks three packages in turn for a shape, and hands on each `Some` by hand.
  - **Perhaps:** an `or_else(fn)` for `Option`, if it is not there under another name.
  - The same for `map`: `game/render/renderer.pithy` has a function, `sorted`, only to apply another to what an `Option[Mesh]` holds.
  - **Fixed Dec 31, 2026:** `a(name).or_else(fn() { return b(name) })`. `map` stays out, as `if let` does it in a line. design.md: Helpers on `Option` and `Result`.
- [x] **gcc warns of `free` on a borrowed `Vec`'s header, in a program that is right.** `-Wfree-nonheap-object`, in `release_Vec_u8` inlined into `vec_copy_Vec_u8`, where a part of a `Vec` is appended (`engine/graphics`, saving a picture). It came when the program first used `par_map` for its shapes.
  - **Cost:** twenty lines of C at every release build, which look like a fault in the program. I have only read the generated code's guard for `PITHY_BORROWED`, not proved it.
  - **Fixed Dec 31, 2026:** the warning was wrong, but the code it named was not needed. For a `Vec` copied into itself, `vec_copy` gave the source a count and released it after, which gcc could not tell from a release of the view: with `par_map` in the program counts are atomic, so it no longer sees that the view's is `PITHY_BORROWED`. The source of such a copy always has an owner of its own, so both are gone.

## A UI library

From building a spike of a UI library, `../pithyui`, Dec 31, 2026.

- [x] **A closure borrows all of a variable, though it uses one field.** `ui.list(mut app.list, n, fn(mut ui, i, r) { ... app.lines[i] ... })` is "this `mut` argument is borrowed by the closure passed in the same call, which uses `app`". An immediate-mode UI keeps its state in one struct and passes a part of it to change beside a closure that reads the rest, so this comes up at every list.
  - Seen in pithyui: `show` in `app.pithy`, and the list tests in `ui/ui_test.pithy`.
  - **Workaround:** `var list = app.list`, the call with `mut list`, then `app.list = list`. It costs little to run, but the closure sees the old `app.list`, and a forgotten last line loses the change without a word.
  - **Done** (Jan 1, 2027): a closure borrows the places it uses; see "The static check" in design.md. `app.pithy` as written is still refused, since its closure calls `ui.diff_row(app, i, r)`, which takes all of `app` while `app.list` is changed. Either that function takes the parts it reads, or `ui` keeps the state of a list itself, by an id, and gives back what was clicked.
- [ ] **A test cannot use the GPU on macOS once its frameworks need another process.** pithyui's tests of a hidden window failed each time under `pithy test`, with "Connection init failed at lookup" for `MTLCompilerService` and then "Parent device is lost". The same code passes as a program.
  - **Likely cause, not proved:** `pithy_start_test` in `src/test_runner.h` forks for each test and runs it without an `exec`, and Apple's frameworks do not support that.
  - **Workaround:** `checks/voiceover` is a program, run with `pithy run checks/voiceover`. So `pithy test` does not run it, and it has to be remembered.
  - **Perhaps:** the child starts the test program again, with the name of the one test to run.
- [ ] **A project cannot import another project's packages.** An import is a path from the project's own `pithy.mod`, or the standard library's.
  - Seen in pithyui, which needs the `sdl` and `wgpu` bindings and the GPU setup that pithygame has in `engine/`.
  - **Cost:** they were copied, about 3,100 lines without the tests, most of them the generated `webgpu.pithy`. A fix to one has to be made in both, and a rewrite of gitfiend3 over pithyui would need a third copy, or to live in the same project.
- [ ] **Giving a function a second form stops its calls with a literal.** With only `mk(s: f32)`, `mk(2)` works. Add `mk(s: f32, n: i64)` and it is "there is no function `mk` for a first argument of type `i64`", though both take an `f32` first. `2.0` fails too, as an `f64`.
  - Seen in pithyui, `text/text.pithy`: `new_fonts(scale)` and a form for tests that takes the atlas's size as well.
  - **Workaround:** the second function has another name, `fonts_with`.
  - **design.md:** "A literal as a first argument" gives the literal the type of the next argument, which does not help here. **Perhaps:** when every function of that name and number of parameters takes the same number type first, the literal takes it.

## Landing and walking in pithygame

From adding a skinned person to pithygame, Jan 2, 2027.

- [x] **Bytes cannot be read as a float without a `@union`.** A `.glb` file is a `Vec[u8]` of little-endian floats, and nothing in the standard library gives an `f32` from a `u32`'s bits or from four bytes.
  - Seen in pithygame, `engine/skin/gltf.pithy`: `word`, `Bits` and `float_of`, which needs `unsafe` for something that cannot go wrong.
  - **Fixed Jan 2, 2027:** `math.from_bits` gives an `f32` from a `u32` and an `f64` from a `u64`, and `math.bits` is its opposite. design.md: Maths.
- [x] **A method on a `Vec` of a package's own type needs an import, and one on the type does not.** `pose.carries()` works for a `skin.Skinned`, but `pose.blend(other, t)` for a `Vec[skin.Placement]` needs `import "stargame/engine/skin" { blend }`, as the type is `vec`'s.
  - **Cost:** small: the error names the import to add.
  - **Decided Jan 2, 2027:** left as it is. A `Vec[T]` belongs to `vec` whatever `T` is; design.md: Methods and bounds. A type with several such functions can be a struct that holds the `Vec`, whose functions then need no import.
- [x] **A literal too large for an `i64` cannot be written with `as u64`.** `0xc004000000000000 as u64` is "literal `13836183955189006336` does not fit in `i64`", as the literal is an `i64` before the `as` is looked at.
  - Seen in `tests/cases/math.pithy`, testing `math.from_bits`.
  - **Workaround:** `let word: u64 = 0xc004000000000000`.
  - **Fixed Jan 2, 2027:** such a literal is a `u64` before `as`. design.md: Default integer type.
- [ ] **A constant in a test file clashes with one in the package.** Adding `const THINGS` to `stations/rooms.pithy` broke `station_mesh_test.pithy`, which had its own `THINGS`, with a cascade of errors in the test file about the wrong type.
  - The one error that says it is a clash was easy to miss among them. Leaving out those that follow from it would help.
- [ ] **`let mut Option.Some(r) = … else` is not allowed, though `if mut Option.Some(r) = …` is.** To change what an optional field holds, the rest of the function has to go inside the `if`.
