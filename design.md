# Pithy Design

Nov 10, 2026 · @Toby · updated Nov 22, 2026 to match the compiler, with the phase 5 and phase 6 designs added; Dec 14, 2026, rules left to the guide and implementation moved to internals.md

## Summary

Every type is a value, heap data is reference-counted and copy-on-write, and references last only for the duration of a call. Shared mutable state is confined to one explicit type.

This document records what was decided and why, and what is proposed. What the language does, rule by rule, is in the guide, `docs/language.md`, which is right where the two differ. How the compiler does it, and what each optimization measured, is in `internals.md`.

Phases 1 to 4 and 6 of the plan are built, and phase 5 apart from its last step, calling Pithy from C. The examples use the compiler's syntax. Threads are begun: `spawn`, `join`, channels and parallel loops are built. For calling Pithy from C, and for the rest of threads, syntax and names are still placeholders.

1. **Values everywhere.** Assigning, storing or returning a value copies it. Only `Shared[T]` has identity.
2. **Heap types are values too.** `Vec`, `String`, `Map` and the boxes of recursive types own a reference-counted buffer and copy it on write when it is shared.
3. **Parameters borrow.** Borrows are immutable by default. `mut` on the declaration and at the call site gives an in-place mutable borrow.
4. **References are second-class.** They cannot be returned, stored, or captured by a closure that escapes. There is no reference type to write.
5. **Exclusivity.** While a place is mutably borrowed, nothing else may access it. The compiler checks this at each call site.
6. **Shared mutable state is opt-in.** `Shared[T]` is the only aliasable mutable box. It is checked at runtime and is the only type that can form cycles.
7. **One reference count, non-atomic.** Threads are isolated and exchange values by copy or transfer. Decided in outline (Dec 22, 2026), and not built: they also read shared data in parallel loops without touching its counts. Proposed: changing state in `Locked` boxes.
8. **An unsafe corner for C.** `extern` declarations are trusted promises about C, and raw pointers are used only inside `unsafe`. Lending a place to C is an ordinary borrow.

### Changes from the original plan

| Original plan | This design |
| --- | --- |
| Trap when a Vec resizes while an element is referenced | Static exclusivity check at call sites; no trap |
| Compiler check for this, maybe after v1 | In v1; second-class references make it a local check |
| Rc and Arc for heap ownership | One non-atomic count; recursive types are boxed by the compiler, copy-on-write; `Shared` for aliasable mutation |
| Vec with a copy-on-write backing buffer | Kept, and extended to `String`, `Map` and the boxes of recursive types |
| Second-class references | Kept; extended to closures and `for` loops |
| Borrow by default, optional mutable borrow | Kept |
| Move parameters, maybe later | Still later; purely an optimization in this design |

## Goals and non-goals

The design trades some peak performance for a small surface: one annotation (`mut`), no lifetimes, and no garbage collector.

**Goals**

- Type and memory safety outside `unsafe`: sound types, no use-after-free, no dangling references, no data races.
- A small surface. A user learns three ideas: values, `mut` borrows, and `Shared`, and the quick reference is enough for a model to write working code.
- Locality. What a line does can be seen from the line and the signatures it uses, with no implicit or clever behaviour and no action at a distance. The syntax is simple to parse, for people, models and the compiler.
- Predictable performance. The programmer controls memory layout, and well-laid-out data gives fast code: contiguous data, values on the stack and the heap only where it earns its cost, deterministic destruction, no garbage collector. The design target is around 80% of Rust's speed overall, with some code matching it and some slower.
- Direct C and GPU interop: plain structs and arrays with C layout, so libraries and GPU APIs are called without glue.
- A fast compiler, for quick iteration.

**Non-goals**

- Zero overhead everywhere. Reference counts and uniqueness checks are accepted costs.
- First-class references, lifetimes, or views stored in structs.
- Shared heap data between threads. Threads share data that a parallel loop only reads, and boxes that copy values at their edge (see Threads and reference counting).
- Non-copyable types in v1. A resource type is copyable too: its `drop` belongs to the `Shared` box that holds it.

## Values and copying

A copy is a `memcpy` of the value plus one count increment per heap handle inside it. It never walks heap data, so copying a struct that holds a million-element `Vec` costs a few instructions.

- **Inline storage.** Primitives, structs, enums and fixed-size arrays are stored inline: in locals, in other structs, and in `Vec` elements.
- **Copy.** Assignment, storing into a field or collection, and capturing in an escaping closure all copy.
- **Drop.** When a value goes out of scope or is overwritten, each handle inside it is released. Destruction is deterministic.
- **Equality is structural.** There is no identity comparison except on `Shared`.
- **`let` is deep.** A `let` binding cannot be mutated through any path. `var` bindings are mutable places.
- **Recursive types are boxed for you.** A field through which a type reaches itself is stored in a box that the program never sees.

### Last-use moves

When the source of a copy is never used again, the compiler transfers ownership instead of incrementing and decrementing. This is not observable in program results, but it matters for performance because it keeps buffers uniquely owned.

```
let a = [1, 2, 3]
var b = a          // a is used later: buffer shared, count = 2
b.push(4)          // b copies the buffer first; a is still [1, 2, 3]
print(a.len)

let c = make_list()
var d = c          // last use of c: moved, count stays 1
d.push(4)          // mutates in place
```

The language guarantees a move for the last use of a local, in the block that declares it, and for temporaries. Users can rely on this to avoid buffer copies.

The compiler also avoids counts and copies the language does not promise to avoid, such as reads out of a place that nothing can change while they are used; see `internals.md`.

## Heap types

Every heap type is a handle to a reference-counted buffer and behaves as a value. Mutation happens in place when the count is 1 and copies the buffer first otherwise.

| Type | Holds | When mutated while shared |
| --- | --- | --- |
| `Vec[T]` | Growable contiguous array of `T` | Copies the buffer, then mutates |
| `Map[K, V]` | Hash table | Copies the table, then mutates |
| `String` | UTF-8 bytes, in the same kind of buffer as a `Vec[u8]` | Copies the buffer, then mutates |
| Box of a recursive field | One boxed `T` | Copies the `T` into a new box, then mutates |
| `Slice[T]` | An owning window onto a `Vec` or `String` buffer, later if at all; parts are passed as views (see Views of part of a buffer) | Not mutable |

### Uniqueness checks

Each mutating primitive (`push`, index assignment, assignment through the box of a recursive field) checks that the count is 1.

The check is hoisted out of loops where nothing in the loop can share the buffer again; see `internals.md`.

### Bounds and overflow checks in loops

Every index is bounds-checked and every `+`, `-` and `*` on integers is overflow-checked, which are part of what makes the language safe. In a loop each check runs on every pass, and because each can trap, the C compiler can neither vectorize the loop nor keep values in registers across it: a matrix multiply ran 7.9 times slower than Rust's. Where one check before the loop covers every pass, the compiler makes it and runs a copy of the loop without them, falling back to the loop as written when the check fails, so no program behaves differently; see `internals.md`.

### Recursive types are boxed by the compiler

A type that contains itself needs a box somewhere, or it would have infinite size. The compiler puts it there: each field or payload through which a type reaches itself is stored in a reference-counted, copy-on-write box. The program never names the box, and the field behaves exactly like any other.

```
struct Node { value: i32, next: Option[Node] }   // `next` is boxed

var a = Node { value: 1, next: Option.Some(Node { value: 2, next: Option.None }) }
var b = a          // shares the box of `next`
match mut b.next {
  Option.Some(n) => { n.value = 20 }   // b gets its own box first; a is unchanged
  Option.None => {}
}
```

- **Which fields.** The fields are decided one declaration at a time, in order: a field is boxed if its type still reaches the declaring type without passing through a `Vec`, a `Map`, a handle or a box chosen earlier. For two types that reach each other, only the first gets a box.
- **Access is transparent.** Every use of the field, as a place or a value, goes through the box, and a write makes the box unique first.
- **No `Rc` type.** An earlier design had a user-visible `Rc[T]` for recursive types and cheap copies of large values. It needed its own rules (fields looked through it but calls did not, `r as T` copied the value out), and a value copy is already cheap: a `memcpy` plus one count increment per heap handle. It was removed on Nov 18, 2026.

The rules as a program sees them are in the guide under Recursive types.

Cycles cannot be built from copy-on-write types. Storing a handle to an object inside itself raises its count to 2, so the store copies the object first. No cycle collector or weak reference is needed for `Vec`, `Map` or the boxes of recursive types.

### Views of part of a buffer (decided and built Dec 8, 2026)

Until now a part of a `Vec` or `String` was always a copy: `v.slice(a, b)` made a new buffer, and there was nothing else to pass a part with. Porting a game showed what that costs. Saving a 1890 by 978 screenshot copied its 7.4 MB of pixels five times and made 1,957 allocations, where one copy would do, and the JSON and YAML readers allocated for each token they looked at (see `friction.md`). The plan had a `Slice[T]` for this, a value owning a share of the buffer. What was built is smaller: no new type, only a new way to borrow.

- **`v[a..b]` is a read-only borrow of the elements from `a` up to `b`,** on a `Vec`, a `String` or a fixed array; `v[a..]` goes to the end and `v[..b]` starts at 0. Both short forms were wanted (decided with the user). The bounds are checked when it is made, and for a `String` both ends must fall between characters, which looks at two bytes, so that a part of a `String` is always valid text.
- **It is used where a read-only borrow of a whole one is,** so every function that takes a `Vec` or `String` takes a part. Where that is, in full, is in the guide under Parts.
- **Storing one copies it,** as storing any borrowed parameter does: into a `let`, a `var`, a field, an element, a captured variable, or a return. It is explicit, because it is a store. Since Dec 29, 2026, the copy into a variable is left out when the variable is only read and what it is a part of does not change meanwhile, by the reasoning under Reading a place into a `let`; what the program does is the same. A part is never stored as a share of its buffer, so a small part cannot keep a large buffer alive.
- **`slice` is gone** (decided with the user): `let w = v[a..b]` is the copy it made, and two ways to write it would be one too many.
- **A read-only `Vec` or `String` parameter takes a part with no change to it.** There is no second version of each library function for parts, which a `Slice[T]` type would need or a trait over both would hide.

How it is built, and what it costs, is in `internals.md`. In short, a view is an ordinary `Vec` handle to a header in the caller's frame, so every function and C take one with no change. The proposal had read-only parameters take three words (pointer, length, buffer). That would have kept the buffer as it was, but made every function that takes a `Vec` work two ways, and touched every call. The header in the frame keeps one word and one code path.

What it leaves for later:

- A part as an operand of `+` copied it: `s[..i] + s[i + 1..]` made two copies and then the result. Fixed Dec 29, 2026.
- A function cannot return part of its input without copying it: `trim` still makes a new `String`. An owning `Slice[T]` could be added for that if the copies show up, and nothing here prevents it.
- `let part = v[a..b]` copied. A local borrow would have made it free, but would change what can be done with `v` while `part` lives. Since Dec 29, 2026, it is a view where nobody can tell, with no new rule.
- A `for mut` over a part, which would change part of a `Vec` in place; a loop over the indices does it now.

Alternatives considered:

- **`Slice[T]` as a type.** It can be stored and returned, but every function that reads a collection needs a version for it, and a stored slice keeps its whole buffer alive. It is the answer to returning a part, not to passing one.
- **Functions that take a range,** such as making `copy_range(mut v, at, from, start, end)` public (put off on Dec 7, 2026). They fix one function at a time, and each one's list of arguments grows.
- **A view type written in signatures,** as Rust's `&[T]`. Each function would choose between `Vec[T]` and a view, and code written the obvious way would not take parts. Making every read-only parameter accept one avoids the choice.

### String

A `String` is a `Vec[u8]` with its own type: the same buffer, the same copy-on-write. `s += t` appends in place while `s` is the only owner.

A string literal is a view of its static bytes, so reading one allocates nothing and storing one copies it, as for a part; see `internals.md`.

## Shared mutable state

`Shared[T]` is the one type where two handles see each other's mutations. It is the escape hatch for graphs, UI trees, observers, caches, and state captured by stored callbacks.

```
let state = shared(State { count: 0 })
let alias = state            // same object, count = 2
alias.value.count += 1
print(state.value.count)     // 1
```

- **Identity.** Copying a `Shared` copies the handle, not the object. Equality compares identity, and there is no `hash`, because an address is not stable from run to run.
- **Access is explicit.** `s.value` is the value and the only way to it, so every line that touches shared state shows it, and the whole value is a place. The box of a recursive field stays invisible because it behaves as a plain value; a `Shared` does not.
- **Reads are copies.** Reading `s.value` copies the value out at that moment, like reading a variable. No read lasts, so there is no reader count.
- **One flag per box.** A `mut` borrow into the box sets it for as long as the borrow lasts, and any other use while it is set traps. This is the exclusivity rule, checked when the program runs because two handles may name the same box. Looking a key up in a `Map` in the box sets the flag too, because the key's `hash` and `eq` are user code.
- **Cycles are possible.** `Weak[T]` breaks them. There is no cycle collector, so a cycle without a `Weak` leaks.
- **Resource types live here.** A type with a `drop` (a file, a GPU texture) has it called on the value of a `Shared` box when the last handle goes. `drop` belongs to the box, so a value of the type is only ever kept in one, and nothing can hold a copy that outlives it: a parameter and a `let` can have one, and each keeps the box alive meanwhile (see Reading a place into a `let`). Replacing the whole value in the box, or calling `drop` directly, is an error, as either would skip or repeat it. So there is still no non-copyable type, and a resource cannot be lost by copying it out of its box.
- **`drop` is found by name,** like a hand-written `eq`. Its type parameters cannot have bounds, because it must exist for every instance of the type.
- **A release can run user code.** What `drop` can reach is its own value, the globals and other boxes; the stack of the code that triggered it is out of reach. A box or global that is `mut`-borrowed at that moment is locked, so a `drop` that touches it traps instead of invalidating the borrow. How the compiler's own code stays safe around it is in `internals.md`.

The rules as a program sees them are in the guide under Shared.

### Mutable globals

Mutable globals use the same runtime borrow state, so the language has one dynamic mechanism.

```
var frames: i32 = 0
var log: Vec[String] = []

fn tick() {
  frames += 1
}
```

- **A global is a box that is never freed,** with the layout of a `Shared` box, so reads are copies, a `mut` borrow sets the flag, and a use while it is set traps. Nothing new was added to the checker's rules or to the runtime.
- **No static paths.** A callee can reach a global without it being an argument, so none of the compile-time overlap checks apply to one. `f(mut g.a, mut g.b)` traps, as it does for two fields of one `Shared`.
- **Constant first values.** No user code runs before `main`, so there is no initialization order to define. A `Map` starts empty, because filling one runs the `hash` of its keys. With no type written, a global has the type of its first value, worked out before any function is checked (decided Dec 3, 2026); a closure needs its type written, since its type would come from its body, which can use other globals.

The rules are in the guide under Globals.

Where a graph can be expressed as indices into a `Vec`, prefer that. It stays in the statically checked part of the language and is friendlier to caches.

## References and parameter conventions

References are created only by the compiler, in three places: call arguments, `for mut` loops, and the bindings of `match mut` arms and `if mut`. Users never write a reference type.

| Convention | Declaration | Call site | Callee may | Status |
| --- | --- | --- | --- | --- |
| Borrow | `x: T` | `f(a)` | Read | v1, default |
| Mutable borrow | `mut x: T` | `f(mut a)` | Read and write in place | v1 |
| Move | `x: T` | `f(a)` at last use | Store it with no copy | Found by the compiler |

```
fn scale(mut p: Point, k: f32) {
  p.x *= k
  p.y *= k
}

var pt = Point { x: 1, y: 2 }
scale(mut pt, 3)
scale(mut shapes[i].origin, 3)   // any place expression works
```

- **No returning or storing.** A function returns values. Storing a borrowed parameter into a struct or collection copies it.
- **`mut` arguments must be places.** A place is a `var` local, a field path, an index path, or a path through `Shared` or a boxed recursive field.
- **The marker is required at the call site.** A reader can see every mutation of a local without opening the callee. The one exception is the receiver of `x.f(a)`, which means `f(x, a)` and borrows `x` mutably when the declaration says so.
- **The ABI is the compiler's choice.** An immutable borrow of a small value is passed by copy, and of a large value by address. Exclusivity makes the two indistinguishable. What it does is in `internals.md`.
- **Returns are moves.** Returning a local transfers it to the caller with no copy.

**Moves are found, not declared** (decided Dec 22, 2026). The first plan had `own x: T`, put off because without it a callee that stores its argument pays only one increment, and the caller one decrement. Threads changed that: a value sent while its caller still owns it is copied in full, and so is one that is changed after it is stored. The compiler now finds the parameters that a function stores, and lets a call hand them over (how is in `internals.md`). It needs no syntax, since a program cannot tell a move from a borrow except by `--copies`. `own` would add only a promise, that a call which copies is an error; it can come later if a program needs one.

## The exclusivity rule

While a place is mutably borrowed, no other access is allowed to that place, to anything inside it, or to anything containing it. Any number of immutable borrows may overlap.

This one rule replaces the trap on resize. Pushing while an element is borrowed, popping or clearing, reassigning the variable, and changing an enum's variant while its payload is borrowed are all the same compile error.

### The static check

At each call site the compiler computes a path for every borrowed argument: a root variable followed by field names and indices. Two paths overlap when one is a prefix of the other.

| Call | Result | Why |
| --- | --- | --- |
| `f(mut p.x, mut p.y)` | Accepted | Distinct fields are disjoint |
| `f(mut p, mut p.x)` | Rejected | `p.x` is inside `p` |
| `f(mut v[i], mut v[j])` | Rejected in v1 | The indices may be equal |
| `push(mut v, v[0])` | Accepted | `v[0]` is copied to a temporary before the borrow starts |
| `update(mut v, fn() { print(v.len) })` | Rejected | The closure borrows `v` during the call |
| `update(mut p.x, fn() { print(p.y) })` | Accepted | The closure borrows only `p.y` |
| `f(mut m[1 else d].x, mut m[2 else d].y)` | Rejected | Adding a key moves the other values of the `Map` |

- Two `mut` arguments with overlapping paths are an error.
- An immutable argument that overlaps a `mut` argument is copied to a temporary first. Rejecting it would also be sound; copying keeps `v.push(v[0])` legal at the cost of one copy.
- A non-escaping closure passed in the same call counts as borrowing each place it uses, and a `mut` argument that overlaps one of them is rejected (decided Jan 1, 2027). The check was per variable at first, which rejected `ui.list(mut app.list, n, fn(mut ui, i) { ... app.lines[i] ... })`, though two `mut` arguments and the body of a `for mut` were already compared by path. What the closure passes to a function counts whole: `row(app, i)` uses all of `app`, since a signature does not say which fields a function reads. So does a closure inside it that can be stored, which copies each variable it captures. The places are taken from the closure's lowered body, so that no use can be missed.
- A place through `m[k else d]` overlaps every other place in `m` (decided Jan 1, 2027). Borrowing it can add the key, which moves the values, so a second borrow of another field was left pointing at freed memory. The path does not say whether the place is only read, so a read through `else` is rejected as well.
- An immutable argument that a closure in the same call captures is copied to a temporary first, like one that overlaps a `mut` argument. In `each(v, fn(x) { v.push(x) })` the callee iterates `v` as it was.
- Arguments that are not places, such as `v.len * 2`, are evaluated to temporaries before any borrow starts. Evaluation is left to right.
- An argument that changes a place an earlier argument has read is an error, whether the earlier one is the receiver or not (decided Dec 21, 2026). `g.marks.get(g.mark(id))` read `g.marks`, then changed it, and `get` worked on the old list: consistent with left to right, but nothing in the code said so, and the result was a trap inside `get` or silently wrong. Reading the receiver late, as a `mut` one is, would have made this one line work, but only for the first argument. Numbers and `bool`s are exempt, as `f(p.at, p.next())` means the old number, and so are handles, whose copies reach the same value. No code in pithygame or gitfiend-cli broke. Not covered: a change to a global or through a `Shared`, which the caller's code does not show, and operands outside a call's arguments, as in `[v, grow(mut v)]`, which are values put side by side.

### Scoped borrows

`for` and `match mut` hold a borrow for the length of their body, checked the same way. `for x in v` borrows `v`, so iterator invalidation is a compile error; `for mut x in v` and `match mut` lend the elements and payloads themselves, so changing the variant while a payload is borrowed is a compile error too. What each form borrows is in the guide under Control flow.

- `match` arm bindings are copies, so no arm holds a borrow, and `match g.place { Place.Approach(a) => g.approach(a) }` works (since Dec 21, 2026). An arm that bound a value used to hold one, to keep binding by reference open, but that rejected code that was safe, and `if let` with the same pattern allowed it. The compiler still skips the copy when nothing in the arm could change the value, so binding by reference would gain little.
- `let Pattern = value else { ... }` and `if let` copy the payload out and hold no borrow.

### What the static check cannot see

Two cases are checked at runtime instead, both with the borrow state described under Shared mutable state:

- Access through `Shared`, because two handles may name the same object.
- Mutable globals, because a callee can reach a global without it being an argument.

### Later extensions

- Local bindings that change a place, `mut list = m[k else []]`, with the rules of `if mut` until the block ends. It would save the copy in "Changing a `Map`'s value through a local" in `friction.md`. Against it: the place is locked for the rest of the block, and in a `Shared` any other use of the box would trap. Left out when reading was settled below.
- Two mutable borrows into one `Vec` with a runtime check that the indices differ.

### Reading a place into a `let` (decided and built Dec 15, 2026)

The plan had local reference bindings, which would freeze their root variable for a lexical scope, so that `let g = r.gpu.value` need not copy. No new form was added. `let` stays a copy in what it means, and two things make it enough:

- **The copy usually costs nothing.** While nothing changes the place before the variable's last use, the variable shares the place's count, as a `for` element does. When something does change it, the old value is what the program asked for, and that is the only case that copies a buffer. A place in a `Shared` or a global still takes a count.
- **`let g = s.value` can hold a value with a `drop`.** It was an error, though passing `s.value` to a parameter was not. Like the parameter, `g` is a read-only copy that keeps the box alive, until its block ends and not only until its last use, so that a raw handle read from it is good for the whole block. It cannot be a `var`, be stored or returned, or be captured by a closure that can be stored.

Freezing was turned down for reads because a `Shared` cannot be frozen at compile time, and doing it at run time needs the reader count that "Reads are copies" avoids. The cost is that `g` does not see later changes to the box, which is so of every other `let`.

A branch or block used as a value cannot give a value with a `drop`, as in `f(if c { a.value } else { b.value })`: the branch holds the handle, and would let go of it before the call.

## Closures

A closure captures by borrow when it cannot outlive the call it is passed to, and by copy otherwise.

|  | Non-escaping | Escaping |
| --- | --- | --- |
| Where it appears | A closure literal passed directly to a function-typed parameter | Bound to a variable, stored, returned, or passed to an `escaping` parameter |
| Captures | By borrow; may mutate captured `var` locals | By copy; captured values are read-only |
| Environment | On the caller's stack | Reference-counted heap box, or on the stack when the function only calls it or lends it (Dec 29, 2026) |
| Exclusivity | Its captures count as borrows at the call site | Nothing to check |

Function-typed parameters are non-escaping by default. The callee may call the closure or pass it on to another non-escaping parameter, but may not store or return it. Marking the parameter `escaping` lifts that restriction and switches callers to capture by copy.

```
var total = 0
items.each(fn(x) { total += x })              // borrows total for the call

let state = shared(State { count: 0 })
button.on_click(fn() { state.value.count += 1 })    // copies the Shared handle
```

A function type directly on a parameter is non-escaping unless it is written `escaping fn(...)`; a function type anywhere else (a field, a variable, a return type, a type argument) is escaping. A closure written as the argument for a non-escaping parameter captures by borrow, and any other closure captures by copy.

- **Escaping to non-escaping is free.** A stored function can be passed to a non-escaping parameter, which borrows it for the call. The reverse is an error, and an escaping closure cannot capture a non-escaping function.
- **A function type takes only escaping functions.** A non-escaping closure handed to another closure could run while a second closure of the same call is running. Ruling that out is what makes it safe for two closures of one call to capture the same variable.
- **No cycles.** An escaping closure holds copies, so a struct captured by a closure stored in that same struct is the struct as it was.

A closure's captures are checked against the borrows in force where it is written: inside `for x in v`, a closure cannot change `v`, and inside `for mut x in v` it cannot use `v` at all.

Assigning to a captured local inside an escaping closure is an error. This is the place users coming from TypeScript will hit first, so the diagnostic names the fix: keep the value in a `Shared`.

## Places and iteration

Built-in place expressions and a built-in `for` cover what returned references would otherwise be needed for.

### Place expressions

A place is a chain of these steps starting from a `var` local or a `mut` parameter:

- `.field` on a struct
- `[index]` on a `Vec` or fixed array, bounds-checked
- `[key]` on a `Map`; reading a missing key traps, and a plain assignment inserts
- `[key else fallback]` on a `Map`; a read gives the fallback for a missing key, and a write stores it first
- A step through the box of a recursive field, which is not written and makes the box unique first
- `.value` on a `Shared`, which is checked against the box's borrow flag when the program runs

A whole chain mutates in place. The compiler makes each copy-on-write buffer along the path unique, outermost first, then writes through a pointer.

```
world.entities[i].pos.x += 1
inventory["sword"].count -= 1
counts[word else 0] += 1
push(mut scene.layers[2].sprites, sprite)
```

### User-defined containers

A user type cannot hand out a reference to its interior in v1. It exposes an update function that takes a non-escaping closure with a `mut` parameter.

```
cache.update(key, fn(mut entry) { entry.hits += 1 })
```

If this proves too limiting, the later fix is a projection declaration: a function that lends a place to its caller for one expression.

### Iteration

`for` is built in for `Vec`, `Map`, `String`, fixed arrays, ranges and parts of one, `v[a..b]` (see Views of part of a buffer). A user type is looped over through a function of its own that takes the loop body as a closure, as `for m in movers.each() { ... }`; see "Loops over a program's own types" below.

### Returning a view

A function that wants to return part of a collection returns an index or a key, or a copy. A view, `v[a..b]`, can be passed but not returned; an owning `Slice[T]` that could be returned is left until the copies show up (see Views of part of a buffer).

## Threads and reference counting

Proposed Dec 12, 2026, and revised Dec 22, 2026. Sending, `spawn`, `join`, channels and parallel loops are built (Dec 22, 2026), and are in the guide under Threads; how they work is in `internals.md`. Of the rest, names and syntax are placeholders.

There is one reference count, and it is non-atomic outside the workers of a parallel loop. Threads are isolated: no ordinary heap buffer has its count changed by two threads, except by the workers of one loop. Threads share memory in two ways only: data that a parallel loop reads or splits between its workers, and a few runtime-owned boxes whose own counts are atomic. Rust gets the same safety from `Send`, `Sync` and lifetimes. Here most of it comes from the rules the language already has, since references cannot escape and only `Shared` aliases. The proposal has four layers, built in this order, each usable on its own.

### Sending values

Values cross from one thread to another by **sending**, which is a deep copy with transfer where it is free.

- **Deep copy.** Sending copies every heap buffer the value reaches that has another owner, so nothing on the new thread shares a count with the old one. Data in static memory is skipped, as retain and release skip it.
- **Transfer.** A buffer whose count is 1, in a value at its last use, is handed over instead of copied. Last-use moves make this the common case for a value that was built to be sent.
- **What a transfer costs.** Sending a `Vec` of plain data that has one owner is one check, whatever its length. When the elements hold handles, each has to be looked at, so sending a `Vec[String]` that has one owner copies nothing but takes time in proportion to its length.
- **What can be sent** is a structural check by the compiler. A type cannot be sent if it contains `Shared` or `Weak`, a function value or a raw pointer. A function type does not show what the function captured, so it cannot be checked. Whether a pointer can be sent inside `unsafe` is left open.
- **`Send` is a bound.** Generic code has to be able to ask for a type that can be sent, as in `struct Pool[J: Send]`. It is built in, and a type has it by its structure, as with a derived `eq`, so no program declares it.

### `spawn` and `join`

```
let h = thread.spawn(fn() { return simulate(world, steps) })
let result = h.join()
```

- **The closure is sent.** `spawn` takes a closure literal or the name of a function. Spawning sends the literal's captures. They are visible where it is written, so the check applies to each of them, and the rule against sending function values does not stop it.
- **The captures belong to the thread.** `spawn` runs its closure once, so unlike those of any other escaping closure, its captures are locals of the body, and the last use of one moves it. Otherwise the closure would stay an owner of each: `var w = world` and a write to `w` would copy a buffer that had been handed over for nothing (measured with `--copies` on a stored closure, 800 kB for a `Vec` of 100,000 `i64`s).
- **The result is sent back.** `join` waits for the thread and returns its result. The result's type must be sendable.
- **The handle stays home.** A `Thread[T]` cannot be sent, and its count is non-atomic like any other.
- **Releasing the last handle cancels the thread, then joins it** (decided Dec 22, 2026). No thread outlives its handles, and none outlives `main`. Cancelling asks the thread to stop: every `recv` in it that would block, or is blocking, returns `None`, and so does one with values still queued. `thread.cancelled()` lets a long computation look for itself. Nothing is interrupted, so a thread that never looks is waited for. C++'s `jthread` does the same.
- **`join` does not cancel.** It is how a program says that it wants the work finished. The cost of cancelling is that forgetting `join` drops queued work.
- **A `spawn` whose handle is discarded is an error,** as a statement or bound to `_`. The handle would be released at the end of the statement, which would cancel the thread at once.
- **No mutable globals** (decided Dec 22, 2026). It is an error for code that a thread runs to reach a mutable global, to read or to write. The first plan gave each thread its own copy, which would hold the global's first value and not what `main` had set, silently. After monomorphization the compiler has every function that is called, made into a closure or given to C, and no function value can come from another thread, so following these from the body finds every use in Pithy code. The error names the global and the path of calls to it. C code is not checked: that an `extern fn` can be called from a thread is part of its declaration's promise.
- **A function that returns nothing gives `()`,** so that `Thread[()]` can be written.
- **`join` hands the result over,** so a second one traps. Giving a copy each time would leave the handle an owner of the result, and the first change to it would copy it.
- **Stack size.** A thread has 8 MB. Not built: `spawn` could take a size, which also gives a deeply recursive program a way to ask for more stack (see friction.md).

### Channels

Built Dec 22, 2026, as `thread.Chan`. `Chan[T]` is a queue between threads, for `T` that can be sent.

```
let jobs: thread.Chan[Job] = thread.chan()
let worker = thread.spawn(fn() {
  while true {
    let Option.Some(job) = jobs.recv() else { return }
    run(job)
  }
})
jobs.send(make_job())
jobs.close()       // no more jobs; the worker finishes those queued
worker.join()
```

- **A shared handle.** A `Chan` handle can be sent, and its count is atomic. Every handle names the same queue. Equality compares identity, as for `Shared`.
- **`send` sends.** The value is deep-copied or transferred into the queue, and `recv` hands it to the receiving thread with no further copy, since only the queue held it. A buffer can go to a worker, be filled there and come back without being copied.
- **`recv` waits.** It blocks until a value arrives, and returns `None` once the channel is closed and empty, or its thread is cancelled.
- **`try_recv` does not wait.** It returns `None` when nothing is ready, for a loop that has other work, such as one that draws frames. `done()` says whether the channel is closed and empty. That never stops being so, so asking after a `None` tells the two reasons for it apart, with no race.
- **Closing.** `close` closes it, and so does releasing the last handle. A worker holds a handle to the channel it reads, so the last handle never goes while it waits. That is why releasing a `Thread` cancels it: without the two lines after `send` above, the worker would still end, leaving any jobs it had not started.
- **`send` on a closed channel gives `false`** and drops the value. A trap, as in Go, would end the program when a receiver closes the channel just as a worker sends a result, which no check beforehand can rule out.
- **`try_recv` ignores cancelling,** since it does not wait: a loop that polls already runs, and can ask `cancelled()`.
- **No limit.** A channel holds any number of values, so `send` never waits, and two threads that send to each other cannot lock up. A limit can be added as another way to make a channel.
- **`send` is done where it is called,** not by a function, which would borrow the value and leave its caller a second owner. A program's own wrapper, such as `pool.submit(job)`, moves the value too, since a function owns what it stores. Taking one field out of a value, `var data = job.data`, while `job` is alive still copies: the ownership pass would have to follow a value field by field.

Separate handles for sending and receiving, as in Rust, were considered instead of cancelling, so that the channel closes when the last sender goes. They depend on the order of release: variables are released newest first, so in `let jobs = ...` and then `let worker = ...`, the worker would be joined while `jobs` was still open, and wait forever. They also leave the queued jobs to be run first by a program that quits.

Channels could be built from `Locked` and a way to wait, but built in they are simpler to use and faster.

### Parallel loops

```
let paths = units.par_map(fn(u) { return find_path(grid, u.at, u.goal) })
particles.par_each(fn(i, mut p) { p.pos += p.vel * dt + wind[i] })
```

`v.par_map(f)` is `v.map(f)` with the calls split between a pool of worker threads, one per core, and gives the results in the order of the elements. `v.par_each(f)` changes each element in place, and gives the body its index as well. Both return when every element is done. This is the job system that rendering and simulation need. For `par_each` the exclusivity rule already proves the elements safe to split: `for mut` hands out disjoint elements, so chunks of them can go to different threads without any new reasoning about aliasing. For `par_map` each worker writes only the results of its own chunk.

- **The body is a literal or a named function,** as for `spawn`, and cannot reach a mutable global.
- **Captures are read-only.** The closure is non-escaping and captures by borrow, as usual, but no capture can be written, since several threads run the closure at once.
- **Captures and elements are of types that can be sent.** `Chan`, `Locked` and `Atomic` handles are among them, since their counts are atomic.
- **Results can hold anything that can be sent,** and can share buffers with the elements and with each other.
- **No waiting inside.** `recv` and `join` trap in the body, as they do under a lock, because they would hold up the pool. A parallel loop in the body runs on the worker that reached it.

**Workers count atomically, and nobody else does** (tried and built Dec 22, 2026, with `par_map`). The non-atomic count is what limits sharing: a worker that copied a `Vec` out of a captured `Map` would change its count while another did the same. The plan was to keep every count non-atomic: before the loop, walk every buffer that the captures and the elements reach, put a marker in place of its count, under which retaining copies the buffer, and restore the counts after. Instead, a thread that is running a loop's body counts atomically, and no other thread does.

- **Why it is sound.** The caller owns what it lends until the loop ends, so no worker ever finds itself the only owner of any of it: a write copies, and nothing lent is freed. Buffers that a worker makes are its own.
- **Why it is better.** There is no walk, which would have made the cost of a small loop grow with the size of the world it reads. What a worker keeps is shared, not copied, so results need no sending. `Map`s and recursive boxes need nothing new. Elements of `par_each` need not be plain. (Two elements can be the only owners of a buffer, so a write that copies it has to free it if it is the last to let go.)
- **What it costs.** Code outside loops checks a flag at each count, in a program that has a parallel loop: up to 3% in the benchmarks. And many workers that keep copying one handle hold each other up, where the marker would have made each a copy of its own: worse for a small buffer, better for a large one. Reading in place counts nothing, and is what most bodies do.
- **What it changes in the rule above.** An ordinary buffer's count can now be changed by two threads, but only by the workers of one loop.

- **Left open:** how small a chunk is worth a worker, and a way to give each worker a scratch value of its own, which a body that fills a buffer for each element now has to allocate each time.

### Shared mutable state between threads

`Locked[T]` is `Shared`'s counterpart across threads: a box that several threads can change.

```
let queue = locked(Queue { items: [] })

let maker = thread.spawn(fn() {
  queue.with(fn(mut q) { q.items.push(make_job()) })
})

let next = queue.with(fn(mut q) { q.items.pop() })
maker.join()
```

A plain lock is not enough. The value in the box can hold `String`s and `Vec`s with non-atomic counts, so if a thread could copy a `String` out while holding the lock, only its count would change, and after the lock is released two threads would share one buffer. So the value in a `Locked` is treated as an island of its own, and values cross its edge as they cross between threads.

- **Made by sending.** `locked(v)` sends `v` into the box. `T` must be sendable, and the handle can be sent, with an atomic count. Equality compares identity.
- **Access goes through a closure.** `with` takes the lock, lends the value to the closure as `mut` for the call, and releases the lock when the closure returns. References cannot be stored or returned, so nothing from inside the box outlives the lock. Rust needs lifetimes on its `MutexGuard` for the same guarantee.
- **Captures come in by sending.** The closure captures as an escaping closure does, by copy and read-only, and the copies are sent. A capture stored into the box therefore shares no buffer with the thread that made it. A capture used only to read pays for a deep copy it does not need. A later pass could skip it when the capture is plain or is never stored.
- **The result goes out by sending.** The closure's result is sent to the caller. A value popped from the box has one owner, so it is transferred with no copy.
- **Every use is visible.** Every line that takes a lock shows `with`, as every use of a `Shared` shows `.value`.

**No lock is taken while one is held.** Each thread has a flag that `with` sets. Calling `with` while it is set traps, even on a different box, and so do the calls that block: `join`, `recv`, and `send` on a full channel. A thread holding a lock therefore never waits, so locks cannot deadlock, and taking the same lock twice, which deadlocks in Rust, is a trap at the line. The cost is that one closure cannot hold two boxes at once. Two values that change together go in one `Locked`. Threads waiting on each other through channels or `join` can still wait forever; that is not ruled out.

**`Atomic[T]`** holds a number or a `bool` that threads share without a lock: counters, flags, progress. It is a handle with an atomic count, like `Locked`, and has `load`, `store`, `add` and `compare_exchange`, all sequentially consistent. Other memory orderings are left out.

**No read locks at first.** If several threads read inside one box at once, any read that copies a part out changes the part's count while the other threads may be changing it too. Lending (see Parallel loops) removes that problem for a loop's captures, and could do so for a box whose readers share the lock. For plain `T`, readers touch no counts, so a `read` needs no new rules at all. Either waits for a program that needs it.

### What the runtime needs

Built Dec 22, 2026, with `spawn`. These assumed one thread. They are made per thread only in a program that uses threads: every function reads the stack limit, and a thread-local costs more than a global on some systems, macOS among them.

- **The stack limit is per thread.** `pithy_stack_limit` in `runtime.h` was one value for the process.
- **The lists of dead boxes are per thread.** Each box type has one list, and the function that frees them has a flag, all declared once for the program (`src/cgen.rs`, where `rc_dead` and `shared_dead` are made).
- **Constants that hold a `Vec` are per thread.** Such a constant is built the first time it is used and each use adds a count (see Constants beyond numbers under Open questions), so each thread builds its own, and releases it when it ends. Making them static data, which any thread could read, would avoid that. String literals and the boxes of variants with no payload, such as a `Tree.Leaf` in a boxed field, are static already.
- **Mutable globals stay as they are,** since only the main thread can reach them.
- **The line `--copies` counts for is per thread,** and its table needs a lock (`pithy_at` in `copies.h`).
- **A trap ends the process.** The first thread to trap runs the trap hooks and exits, and a second trap waits for it. Traps keep their current meaning, and no thread is left running with half-updated state.
- **Starting a program needs a lock.** `os` makes its pipes and then marks them to be closed in other programs. A program that another thread starts in between would inherit them, and hold them open.
- **Callbacks stay on their thread.** A C callback still runs only on the thread that called into C (see Callbacks).

### What it costs

Ordinary values keep the non-atomic count, and a program that uses no threads runs as it does today. Only `Chan`, `Locked` and `Atomic` handles have atomic counts. This avoids splitting the count into local and atomic kinds, and the rules that a split would bring into the type system. The proposal does not need biased reference counting or atomic counts on ordinary buffers. Either stays possible if a program needs to share heap data more widely than this.

## C interop and GPU primitives

Value semantics already gives contiguous arrays of plain structs, which is most of what C and GPU APIs need. The rest is a short list of primitives. This section is the design for phase 5. Names marked as placeholders under Open questions can still change.

| Feature | Form | Notes |
| --- | --- | --- |
| Sized numerics | `i8` to `i64`, `u8` to `u64`, `f32`, `f64`, `usize`, `bool` | There is no `number` type, and conversions are written with `as` |
| Fixed arrays | `[f32; 16]` | Inline value with no header |
| Struct layout | C layout in declaration order, with `@align(n)` and `@packed` | A `Vec[Vertex]` buffer can be uploaded as is |
| Foreign declarations | `extern fn`, `extern type` | `extern type` names an opaque C struct, used through `ptr[T]` |
| Raw pointers | `ptr[T]` | A plain value. Dereference, arithmetic and most casts only inside `unsafe` |
| Function pointers | `extern fn(A): R`, filled by a top-level function | Closures cannot cross into C; state travels through a user-data pointer |
| C strings | `cstr`, as an `extern` parameter type | Literals pass for free; a `String` is copied into a NUL-terminated temporary |
| Exports | `@export fn` | A function C can call by its own name |
| Layout | `@size_of(T)`, `@align_of(T)`, `@offset_of(T, field)` | Constants worked out by the compiler, for the sizes and offsets C asks for |

### The trust boundary

An `extern` declaration is a promise about C that the compiler cannot check: the symbol exists, it has this signature, a pointer parameter without `mut` is only read, and the C side keeps no pointer after it returns unless the program says otherwise. A wrong declaration is undefined behaviour, just as a wrong `unsafe` block is.

So the declaration is the part to review, and calls are checked like any other call. Calling an `extern fn` needs no `unsafe`. What the program guarantees at a call is that every lent pointer is valid, correctly aligned, unaliased if `mut`, and alive until the call returns. What C guarantees is that it stays within the bounds it is told about. `grep extern` and `grep unsafe` find every place the language's guarantees rest on C.

### C-compatible types

Only plain data crosses the boundary by value or behind a pointer.

- **Plain types.** Numbers, `bool` (C `_Bool`), fixed arrays of plain types, `ptr[T]`, `extern fn` pointer types, and structs whose fields are all plain. A generic struct instance is plain when its fields are.
- **Not plain.** `Vec`, `String`, `Map`, `Shared`, `Weak`, closures, enums with payloads, and any struct holding one of these. Their layout and reference counts belong to the compiler. A `Vec` can still be lent, as below.
- **C enums** are integer `const`s of the width the C type uses. Pithy enums never cross.
- **Widths, not C names.** A binding writes `i32` for `int` and `i64` for `long` on LP64 targets, which Windows is not: there `long` is `i32`. `void *` is `ptr[u8]`.
- **Layout.** A struct is laid out in declaration order with C's padding rules, which the compiler does for every struct. `@align(n)` on a struct or field raises its alignment to `n`, a power of two up to 4096. Heap buffers honour it too: an allocation whose alignment is larger than `malloc`'s comes from `aligned_alloc` (on Windows `_aligned_malloc`, whose blocks have a `free` of their own, so generated code frees with `pithy_free`, which is told the alignment), and moves to a new block when it grows.
- **Unions** (decided Dec 6, 2026). `@union` on a struct makes it a C `union`, for SDL's events and the like: plain fields at offset 0, a literal that sets one field and zeroes the other bytes, and `unsafe` to read a field, since nothing records which one holds the value. Assigning a field with `=` is safe, as the bytes written are a valid value of that field; `+=` reads first. An attribute rather than a `union` keyword, as `@packed` is, because it is only a layout and changes nothing else about the struct. It has no derived `eq` or `hash`. A tagged union with a checked tag is what an `enum` already is.
- **Packed structs.** `@packed` on a struct removes padding, so a field may be misaligned. A field can only be a number, a `bool`, or a fixed array of one-byte elements: the compiler never makes a pointer to a number field, and a pointer to a one-byte element is aligned at any address. Such a field cannot be a `mut` argument; it is read and assigned by copy. A packed struct cannot be generic, because each field type must be checked.

### Declaring C functions and types

```
extern type FILE

extern fn fopen(path: cstr, mode: cstr): ptr[FILE]
extern fn fread(mut buf: ptr[u8], size: usize, n: usize, f: ptr[FILE]): usize
extern fn fclose(f: ptr[FILE]): i32
extern fn sqrt(x: f64): f64

@name("SDL_CreateWindow")
extern fn create_window(title: cstr, w: i32, h: i32, flags: u32): ptr[Window]
```

- **Symbols.** An `extern fn` calls the C symbol with its own name, or the one given by `@name("...")`. The parameters' Pithy names are documentation. An `extern fn` that is never called is not emitted, so a binding to a symbol one platform lacks is harmless there.
- **Parameters.** A parameter without `mut` is passed by value, as C does. `mut x: T` is a pointer to exactly one `T`, `T *` in C, lent like any `mut` argument. `ptr[T]` is for everything else: arrays, buffers, and pointers C keeps.
- **No headers.** The compiler writes its own prototype for each `extern fn`, so a binding needs no C header, and the generated C does not depend on the headers being installed.
- **What a declaration cannot reach.** Macros, inline functions in headers, variadic functions such as `printf`, and variables such as `errno` and `stdout` have no symbol with a fixed signature. They are reached through a small C file that wraps them, passed to the build.
- **Linking.** A package names the C libraries it needs with `link "raylib"` lines among its imports; see Open questions. `pithy build main.pithy shim.c -lm -L lib` also passes C sources, objects, archives, `-l` and `-L` through to the C compiler.

### Lending pointers to C

Passing a place to an `extern` parameter of type `ptr[T]` lends its address for the duration of the call. The argument is an ordinary borrow, so the exclusivity check, the copy-on-write rules and the runtime borrow state all apply unchanged, and no `unsafe` is needed.

```
extern fn upload(data: ptr[Vertex], count: usize)
extern fn readback(mut out: ptr[u8], size: usize)
extern fn get_size(win: ptr[Window], mut w: ptr[i32], mut h: ptr[i32])

upload(verts, verts.len as usize)
readback(mut pixels, pixels.len as usize)

var w: i32 = 0
var h: i32 = 0
get_size(win, mut w, mut h)
```

What each kind of argument lends is in the guide under Calling C.

- **`mut` lends make the buffer unique.** `readback(mut pixels, ...)` runs `make_unique` on `pixels` first, so C writes into a buffer no other value sees. An immutable lend can point into a shared buffer, which is why the declaration promises that C only reads it.
- **An empty `Vec` lends a valid pointer.** Its handle is `NULL`, but it lends a pointer to a static, suitably aligned area of zero length, because many C functions, `memcpy` among them, may not be given a null pointer even with a length of zero.
- **Places in a box.** Lending a place inside a `Shared` or a global goes through the box's borrow flag like any other borrow. A `mut` lend sets the flag for the call, so a callback that reaches the same box traps. An immutable lend reads the value first, as a read of `s.value` always does, and lends the copy. Copying a `Vec` copies its handle, so the buffer is not copied.
- **Lending through literals** (decided Dec 6, 2026). In the arguments of an `extern fn` call, a `ptr[T]` field of a struct literal takes a value to lend, as a `ptr[T]` parameter does, through any depth of struct and array literals. WebGPU's descriptors point at descriptors that point at arrays, and without this each level would need a pointer made in `unsafe` from a variable that the program had to keep alive. A literal is the one place the compiler sees both the pointer and the call that uses it, so the lend is checked like any other. The flag that allows it is taken by every expression as it starts, so a call or a closure in the literal does not pass it on. Lends are read-only; nothing bound so far needs C to write through a field.
- **A `[...]` that is only lent is a fixed array in the caller's frame** (decided Dec 8, 2026). As an argument for a `ptr[T]` parameter or in a `ptr[T]` field of a lending literal, a `[...]` with elements is a `[T; n]`, not a `Vec`, since it cannot outlive the call and its length is known; its elements take `T` as their type, so `[1, 2, 3]` lent to a `ptr[i32]` holds `i32`s. The renderer of a game made two heap allocations for each pass and bind group, every frame, for data a stack array holds. An empty one stays a `Vec`, which lends a pointer that is not null, and so does a `[x; n]`. One lent to a `ptr[u8]`, which is C's `void *`, keeps its elements' own type, as before. For the same reason, a `[...]` written as the collection of a `for` is a fixed array: `for c in [a, b, c, d]` made a `Vec` every time it was reached, two or three times for each glyph of a game's UI, every frame. Together these took about 150 allocations a frame out of the game.
- **The length is the program's to get right.** The language guarantees the pointer; it does not know how far C will read or write. A length annotation that lets the compiler check a size argument against the lent `Vec` is listed as a later extension.

### Lending an `Option` (decided and built Dec 31, 2026)

Many C structs have a pointer that is null when a part is left out. A `ptr[T]` field takes a value to lend or a pointer such as `c.null()`, and nothing that is one or the other, so a program that decides at run time had to write the whole call twice. In a game's renderer, `open_pass`, `open_scene` and `post_pipeline` each did, for one field.

**The rule.** Where a value can be lent to a `ptr[T]`, an `Option` of that value can be too. `Some(x)` lends `x` as `x` alone would be lent, and `None` is the null pointer.

```
let writes = if let Option.Some(s) = stamp {
  Option.Some(wgpu.PassTimestampWrites { query_set: set, beginning_of_pass_write_index: s.begin, end_of_pass_write_index: s.end })
} else { Option.None }

return encoder.begin_render_pass(wgpu.RenderPassDescriptor {
  color_attachment_count: 1,
  color_attachments: [target],
  timestamp_writes: writes,          // null when nothing is timed
})
```

- **Fields and parameters alike,** as the two take the same values today. `mut` parameters are left out: C would write through a pointer that may be null, and nothing bound so far wants that.
- **What it can hold.** Anything the `ptr[T]` takes: a `T`, a `Vec[T]`, a `[T; n]`, a `String` for a `ptr[u8]`, and any plain data for a `ptr[u8]`. `Some` of an empty `Vec` still lends a pointer that is not null, so a program can say which of the two it means. An `Option[ptr[T]]` for a `ptr[T]` is not lent, as it holds the pointer already: `p.unwrap_or(c.null())` works today.
- **Nothing becomes ambiguous.** An enum with a payload is not plain, so there is no `ptr[Option[T]]` that the same argument could mean. Every program this accepts was an error before.
- **No new promise about C.** `c.null()` is already taken anywhere a `ptr` is, without `unsafe`, so whether a function allows null is still for the declaration's author to know.
- **It lives as long as any other lend.** The `Option` is copied into the caller's frame, and C is given the address of its payload, or its buffer for a `Vec`, until the call returns. The `Option` itself is never on the heap.

**In the compiler.** `check_lend` looks at the payload's type when it is given an `Option`, and the C for a lend becomes a test of the tag, with the address on one side and `NULL` on the other. An `Option.Some(...)` or `Option.None` written in the field needs a type to aim for, or `None` is "cannot infer the type parameter `T`": it is `Option` of what the field would want of the payload. So does one that is an arm of an `if` or a `match` there, where a `[...]` in a `Some` is a `Vec`, as arms can have different lengths.

**What it does not do.** A literal inside `Some` does not lend in its turn, nor does one in a variable or an arm of an `if`, as today: only the literals written directly in the call do. So a part that itself points at other data, such as a pipeline's `fragment` with its `targets`, still takes two calls when it is optional. `BlendState`, `DepthStencilState` and `PassTimestampWrites`, the parts that need this now, point at nothing the program lends.

**Instead of this:**

- **An `if` in the field whose arms are a value and `c.null()`.** It needs no `Option`, and lends could pass into the arms and so cover `fragment`. But the arms have different types, which no other `if` allows, and what an arm makes would have to outlive its block. The choice also could not be handed on, as `post_pipeline` would like to take an optional `BlendState` as a parameter.
- **An empty `Vec` as null.** That undoes the decision above that it lends a valid pointer, which `memcpy` and others need.
- **A type for a nullable pointer, apart from `ptr[T]`.** It would say which functions allow null, but every binding would have to be written again to say it, and lending to it would need this rule as well.

**Open:** whether a `cstr` parameter should take an `Option[String]` in the same way. C often allows null there, and `c.null()` cannot be given for one today, so such a function has to be bound with a `ptr[u8]`. No program has needed it yet, so it is left out.

### C strings

`cstr` is a parameter type for `extern fn` only, and is `const char *` in C. A literal is passed as it stands. Any other `String` gets a zero byte after its text, in its own spare capacity when there is room: no `String` reads past its length, so this is safe even when the buffer is shared. The rules are in the guide under Calling C.

### Raw pointers and `unsafe`

`ptr[T]` is a plain value with the layout of `T *`: it is copied, stored in fields, `Vec`s and globals, passed to and returned from any function, and compared with `==`. Like a `Shared`, it has no `hash`. `T` must be plain, another `ptr`, or an `extern type`; a generic function can also take a `ptr[T]` of its own type parameter. Holding a pointer is safe; using it is not.

The operations on pointers, and which need `unsafe`, are tabled in the guide under Calling C.

- **`unsafe { ... }`** is a block, used as a statement or as a value like `if`. Inside it, the operations on pointers that the guide marks as unsafe are allowed and nothing else changes: the exclusivity check, overflow checks and bounds checks on `Vec`s still apply. A closure written inside it is unsafe code too.
- **`unsafe fn`** declares a function whose callers must be in `unsafe`, for wrappers whose safety depends on their arguments. Its body is unsafe code. `unsafe extern fn` does the same for a C function, such as `memcpy`, that is only safe with the right arguments. Every call to an `unsafe fn` is written inside `unsafe`, so none can be hidden. An `unsafe fn` does not meet a trait's requirement, since a call through a bound writes no `unsafe`. `main`, `drop`, `eq` and `hash` cannot be `unsafe fn`s, because the compiler calls them itself, from program start, release, `==` and `Map` keys. Using one's name as a value needs `unsafe` too, so no function value can hide one either.
- **`extern type Name`** names a C type whose size and contents Pithy does not know. It appears only as `ptr[Name]`, which C creates, uses and frees; Pithy cannot go through one or count along one.
- **Places through a pointer** can be written whatever variable holds the pointer, as with `.value` on a `Shared`, and are not part of the exclusivity check. `p[i]` takes any integer, including a negative one.
- **A `ptr` as a lend or a value.** An `extern fn` parameter `p: ptr[T]` takes a `ptr[T]` value as it is, and lends anything else. `mut p: ptr[T]` takes a `ptr[T]` value marked `mut` at the call, to show that C writes through it, and `mut out: ptr[ptr[T]]` lends a pointer variable for C to fill in.
- **`p.value` reuses the word from `Shared`.** In both, `.value` is the step from a handle to the value it names. On a pointer it is not checked.
- **`p as Shared[T]` makes a new handle,** and increments the count; `s as ptr[u8]` does not. Together they carry Pithy state through a C user-data pointer, as below.

### Callbacks

A C function pointer type is written `extern fn(A, B): R`, with plain parameter and return types. A top-level Pithy function, or an instance of a generic one fixed by the context, can be passed where one is expected. The compiler emits a wrapper with the C calling convention. A closure, a stored function or a variable of function type cannot, because each carries an environment that C would not pass back.

```
struct App { clicks: i64 }

fn on_click(user: ptr[u8], button: i32) {
  let app = unsafe { user as Shared[App] }
  app.value.clicks += 1
}

extern fn set_click_handler(win: ptr[Window], f: extern fn(ptr[u8], i32), user: ptr[u8])

let app = shared(App { clicks: 0 })
set_click_handler(win, on_click, unsafe { app as ptr[u8] })
```

- **Reentrancy is already covered.** A callback that C calls during an `extern` call runs ordinary Pithy code. It cannot reach the caller's locals, and a global or `Shared` lent with `mut` for that call is locked, so touching it traps. This is the same argument that makes `drop` safe.
- **Same thread only.** The stack limit and the non-atomic counts belong to the thread that runs Pithy. A C library that calls back on another thread breaks the declaration's promise, and the binding must route the call back through a queue on the C side.
- **Traps do not unwind.** A trap inside a callback ends the process, as it does anywhere else. A C library that `longjmp`s across Pithy frames is undefined behaviour.

How callbacks were built, for binding WebGPU, is in `internals.md`. Pithy code cannot call an `extern fn` value: nothing bound so far needed it, and calling a pointer C hands out, such as one from `dlsym`, is `unsafe` territory that wants its own design.

### Pointers that outlive the call

Mapped GPU buffers, registered callbacks and asynchronous readbacks keep a pointer after the call returns. The pointer is outside what the language checks, and the program must keep the owner alive itself. The recommended pattern is a resource type in `Shared` that owns the C object and whose `drop` releases or unregisters it, so that the C side's lifetime ends with the last handle.

```
struct File { handle: ptr[FILE] }

fn drop(mut f: File) {
  if !c.is_null(f.handle) { fclose(f.handle) }
}

fn open(path: String): Option[Shared[File]] {
  let h = fopen(path, "rb")
  if c.is_null(h) { return Option.None }
  return Option.Some(shared(File { handle: h }))
}
```

For a registered callback, the box holds both the registration and the state passed as user data, and `drop` unregisters before the state is released. While C holds `app as ptr[u8]`, the program keeps a `Shared` to it, or C would be left with a pointer to a freed box.

### Calling Pithy from C

`@export fn` gives a function an unmangled C symbol with plain parameter and return types. A parameter without `mut` is passed by value, and a `mut` parameter becomes `T *`. `pithy emit-h` writes a header declaring the exports and the plain structs they use, and `pithy build --lib` produces an object file with no `main`.

```
@export fn blend(a: Color, b: Color, t: f32): Color { ... }
@export fn normalize(mut v: Vec3) { ... }
```

```c
Color blend(Color a, Color b, float t);
void normalize(Vec3 *v);
```

- **Setup.** The stack limit is worked out on the first exported call. Globals still need their first values stored before use, and a library has no `main` to do it, so `--lib` adds `pithy_init()` and `pithy_shutdown()` for the host to call. Making constant globals static data, which also needs no setup, would remove `pithy_init`.
- **Traps end the host.** A trap in an exported function ends the whole process, as an `abort` in a C library would.

### `main` and the process

`fn main(args: Vec[String])` receives the command-line arguments, and `fn main(): i32` returns the exit status. Both are optional and can be combined. An argument that is not UTF-8 traps; a program that needs raw bytes uses a C wrapper. Everything else a program needs from the operating system, such as files, time and the environment, is a library of `extern` declarations over libc, written in Pithy with a small C file for the macros.

How the library over libc was first built, in step 4, is in `internals.md`.

### What phase 5 does not decide

Lending passes a data pointer, never a `Vec` handle, and no non-plain type crosses the boundary. The buffer header and the reference count therefore stay private to the compiler after phase 5, and the choice between atomic counts and biased reference counting for threads stays open until phase 8. The threads proposal keeps the counts non-atomic.

## Modules

Without modules, every name a program or the library declares lands in one namespace, and the C bindings of the library are visible to every program. This section is the design for phase 6. It follows Go's packages, with three changes: `pub` instead of capital letters, named imports, and import cycles allowed.

### Packages

- **A package is a directory.** Every `.pithy` file in it shares one namespace, and its name is the last element of its path. There is no `package` line to write.
- **A project root holds `pithy.mod`,** with one line naming the module: `module game`. A package of the project is imported by its path from there, `import "game/render"`. The standard library's packages have paths with no module name: `import "os"`.
- **`pithy build dir` builds the package in `dir` as the program,** and its `main` is the program's start. `pithy run file.pithy` still works: the file alone is the package, and it can import the standard library. Every test written so far is such a file.
- **Imports are per file,** as in Go. Declarations are per package: a function in one file of a package is visible in its other files without an import.

### `pub`

A declaration is private to its package unless it is marked `pub`: `pub fn`, `pub struct`, `pub enum`, `pub trait`, `pub const`, `pub var`, `pub extern fn` and `pub extern type`.

```
// game/geom/geom.pithy
pub struct Point { pub x: f64, pub y: f64 }

pub fn distance(a: Point, b: Point): f64 { ... }

pub struct Handle { p: ptr[Ctx] }      // outside geom: no literal, no `.p`
fn drop(mut h: Handle) { ... }
```

- **Struct fields are `pub` one at a time.** Outside the package, a field without `pub` cannot be read or assigned, and a struct with one cannot be written as a literal. This is what makes a resource type safe to export: a `Handle` around a `ptr` can only be made, and freed, by its own package.
- **The variants of a `pub enum` are all public,** as are their payloads. An enum whose variants must stay private goes in a struct with a private field.
- Capital letters already mean a type, so Go's rule would make an exported function look like one. `pub` also shows at the declaration what other packages depend on.

### Using another package

```
import "game/geom"
import "os"

fn main(args: Vec[String]): i32 {
  let a = geom.Point { x: 0, y: 0 }
  let d = a.distance(geom.Point { x: 3, y: 4 })
  match os.read_file(args[1]) {
    Result.Ok(text) => print(text.len)
    Result.Err(e) => os.eprint(e.message)
  }
  return 0
}
```

- **A package's names are written with its name in front:** `geom.Point` as a type, in a literal and in a pattern; `geom.Shape.Circle(r)` for a variant; `geom.distance(a, b)` for a call; `geom.ORIGIN` for a `const`; `geom.count` for a `pub var`, read or assigned.
- **`import "game/render" as r`** gives the package another name, for two packages with the same last element or a long one.
- **Each file has its own imports,** as in Go. A file's dependencies are listed at its top, and a file can be read, moved or deleted without editing another one.
- **A local variable may have the name of an imported package, and hides it until the end of its scope** (since Dec 27, 2026), as in Go. It was an error before, so that `geom.f()` always meant the same thing in a file. That cost more once packages were named for features: `planets` and `asteroids` are the natural names of variables too, and splitting pithygame's `game` meant renaming locals in three files. What the ban guarded against is mostly caught anyway, as `planets.f` on the variable rarely compiles when the package was meant, and that error says that the variable hides the package. The parser knows which names are bound, so it reads `geom.x` as the variable's in an expression. A type, a pattern or a struct literal still names the package, since no variable can be there.

### Named imports

A GUI or a game engine is used through dozens of names, and writing the package before each one buries the code that matters. An import can name what it brings in:

```
import "gui" { Window, Widget, button, column, label }
import "game/geom" { Point as P, distance }

fn settings(): Window {
  let body = column([label("Volume"), button("Save"), button("Cancel")])
  return Window { title: "Settings", body: body }
}
```

- **Each name is listed.** There is no wildcard, so every unqualified name in a file is declared in the package or listed in one of the file's imports. The one exception is a call: `f(x)` also finds `f` in the package of the type of `x`, as below.
- **The package's name is still bound,** so `gui.rarely_used()` works without listing it.
- **A function name brings every `pub` function of that name,** since functions of one name differ by their parameters.
- **A named name may not clash** with a name the package declares, with another name the file imports, or with the prelude. `as` renames it. The name of an imported package is allowed for a function (since Dec 21, 2026), so that `import "game/noise" { noise }` works for a package named for its main function: `noise(p)` can only be the call and `noise.f(p)` only the package, so neither hides the other. A type or a constant cannot have it, since `noise.x` could then be a variant or a field.
- **Variables are not imported by name.** A `pub var` is always written `render.frame`, so a change to another package's state is visible where it happens.
- **A type's own functions need no import.** `p.distance(q)` and `distance(p, q)` find `distance` through the type of `p`, as below, whatever the file imports. A function listed in an import is a method as well: after `import "os" { exists }`, `path.exists()` works.

### Methods and bounds

Method syntax and structural traits are what make modules more than namespaces in Pithy. `x.f(a)` means `f(x, a)`, and a bound such as `K: Hash` is met by a function named `hash` whose first parameter is `K`. With packages, there must be one answer to which `hash`, the same from every package. Otherwise a `Map` built in one package and searched in another could hash its keys two ways. A call written by hand needs no such guarantee, only that its reader can tell what it calls.

The rules (decided Dec 8, 2026):

- **`f(x, a)` and `x.f(a)` are the same call, and find `f` in two places:** the names the file can see, which are its package's functions, those it imports by name and the prelude's, and the package that declares the type of `x`. So `p.distance(q)` and `distance(p, q)` reach `geom.distance` from any package, with no import, when it is `pub`, and a package's own function for another package's type, a `Vec` included, can be called either way.
- **If both places have an `f` that takes `x`, the call is an error,** however it is written. The message says to rename the file's `f`, or `as` on its import, or to write `geom.f(x)`, which looks in `geom` alone. A function the file cannot see, one that is not `pub`, is no rival.
- **What the compiler calls is found only in the type's package, `pub` or not** (decided Dec 8, 2026). That covers a bound on `T`, met only by functions in `T`'s package or by a derived `eq`, `hash` or `compare`, and the twelve functions the compiler calls by name: `eq`, `hash`, `compare`, `str`, `drop`, `from`, and `op_add`, `op_sub`, `op_mul`, `op_div`, `op_rem` and `op_neg` behind the arithmetic operators. So every package sees the same `eq` for a type, and a `Map` works across packages. A package cannot give another package's type a method or make it meet a trait; it wraps the type in a struct of its own instead.
- **The twelve go in the package of their type, are never `pub`, and are never `unsafe`** (decided Dec 8, 2026). Declaring one in another package is an error, and so is writing `pub` on one: it is visible from every package that has the type, including to an explicit call such as `x.str()`. A `from` converts between two types, so it goes in the package of either, and `try` finding one in both is an error.
- **`Vec`, `String` and `Map` belong to the standard library's packages `vec`, `string` and `map`,** which hold their functions, so `v.sort()` reaches `vec.sort` from any package with no import. The type names need no import either, since literals make these types anyway. The other built-in types, such as the numbers, are the prelude's. A function in another package whose first parameter is a built-in type is not a method. It is called by name: `words(s)` in its own package, `text.words(s)` elsewhere.
- **Operators are found as bounds are,** in the type's package only, so `a + b` means the same in every package and in generic code; see Arithmetic on declared types.
- **So there are two rules.** A call written out, `f(x)` or `x.f()`, looks in the file's names and the type's package. Anything the compiler calls for the program looks in the type's package alone, and `pub` plays no part in it.
- **Within a package, functions can share a name when a call can tell them apart,** by their number of parameters or the type of any of them (since Dec 21, 2026; see Overloading on every parameter). Packages do not clash with each other: `geom.length` and `audio.length` are different names. A function whose first parameter is a `T: Int` or `T: Signed` is one function for each type the bound allows, so `min[T: Int](a: T, b: T)` shares the name with `min(a: f64, b: f64)` and clashes only with a `min` for an integer type (Dec 11, 2026; see Integer bounds).
- **A pointer is conceptually what it reaches** (decided Dec 8, 2026). A `ptr[T]` belongs to the package of `T`, and functions sharing a name are told apart by what a pointer points to, so `ptr[Device]` and `ptr[Buffer]` can each have a `release`, as C's `Device *` and `Buffer *` are different types. A C library's objects are pointers to `extern type`s, and with every pointer in the prelude and one `ptr` head, their functions could not be methods: the WebGPU bindings had to name each `device_create_buffer(device, ...)`, 193 functions and 111 calls in pithygame. Now they are `device.create_buffer(...)` from any package. A generic `ptr[T]` takes any pointer, after one for the exact pointee, and it cannot share a name with one for a pointer to a type within a package, as a generic `f[T](x: T)` cannot. Only the pointee's own head counts: a pointer to a `Vec`, a `String` or another pointer is not told apart further, since nothing has needed it. `Vec[T]` is not refined the same way: its functions are `vec`'s whatever `T` is, so looking inside would only let one package overload on the element type, and nesting would raise questions of which is more specific that pointers do not.

Why an error, and why the call:

- **The rule had to be one sentence.** Before Dec 8, `x.f()` looked only in the type's package and `f(x)` only in the file's names, so the same function could be reachable one way and not the other. A package's own helper for a `Vec` of its own type had to be called by name; porting a game hit that 8 times, and each error read as a bug in the program. Making the two spellings one call removes the difference.
- **Neither place wins.** If the file's `f` won, as with a local variable shadowing an outer one, `p.distance(q)` would mean different things in different packages, which Dec 2 had removed, and the reader could not tell which from the call. If the type's `f` won, a package adding `pub fn distance(p: Point)` would silently take over every existing call of the file's own `distance` for a `Point`. An error means a new function elsewhere can break a build but never change what a program does. The fix is always in the caller's hands: the function that must be renamed is its own, or an import it can rename with `as`.
- **It is found at the call, not the declaration.** A generic `fn show[T](x: T)` could clash with any type's `show`, and only a call says which type. Declaring a function that shares a name with the type's package was an error until Dec 2, 2026; it was dropped then because a method call no longer looked in the calling package, and it is not brought back, since a function that is only ever called with other types is no problem.
- **Bounds and operators keep the narrow rule.** A `Map` needs one `hash` for its key type from every package, and generic code meets `a + b` through a bound. Letting a package's own `op_add` for another package's type work in its concrete code would make `a + b` mean something different there from in a generic function.
- **Why no `pub` on what the compiler calls.** Until Dec 8, `eq`, `hash` and `drop` were found `pub` or not, while bounds, operators and `from` had to be `pub` across packages, so whether `pub` mattered depended on which function it was. These functions are how a type behaves, the same from every package, so `pub` on them could only ever say yes. Making it an error leaves one way to write them.
- **Why `op_add` and not `add`.** The arithmetic functions are found by name, so their names are reserved for that use in the type's package. `add`, `sub` and `div` are ordinary verbs: gitfiend-cli had a `pub fn add(mut out: Vec[u8], s: String)` and pithygame an `add` that adds an entity to the world, both of which would have become errors. The prefix keeps the reserved names out of the way of ordinary code and says, where the function is declared, that an operator calls it.
- **It is argument-dependent lookup, but only for the first argument and only one package,** so the candidates are at most two places, both visible from the call: the file's names and the package of the first argument's type. C++ searches the namespaces of every argument and its base classes, which is what makes its rule hard to predict.
- **It costs:** a function taking a value of another package's type can no longer share a name with one of that package's own for that type, if it is to be called unqualified. Porting a game hit this once, in a code generator whose `lower(s: String)` lower-cased a name and escaped keywords. `name.lower()` would have reached `string.lower` and silently dropped the escaping, so the error found a real trap; the function became `ident`. The compiler's own tests had two, a generic `swap` beside `vec.swap`, and a helper named `find` beside `vec.find`.
- **What it does not cover:** a call whose only function has a `ptr`, `cstr` or function-typed first parameter is not checked against the type's package, since its argument is lent to C or is a closure, which have no package of their own. A variable holding a function is reached only as `g(x)`, never as `x.g()`, as before.

### Import cycles are allowed

Go forbids them for three reasons, and none of them holds here:

1. **Start-up order.** Go runs package initialisers before `main`, in import order. Pithy runs no user code before `main`: a global starts as a constant. There is no order to define.
2. **Separate compilation.** Pithy compiles the whole program to one C file, and generics need the whole program anyway.
3. **Checking in order.** The checker collects every declaration before it checks any body. With packages, it collects every package's declarations first.

A type in one package can hold a type of another that holds the first. Boxing is decided over the whole program, as now. What a cycle gives up is the layering Go forces. If packages are ever compiled separately, the unit is a set of packages that import each other rather than one package.

### The standard library

| Now | After |
| --- | --- |
| The prelude: `Option`, `Eq`, `Hash`, `Ord`, `Str`, `push`, `pop`, `get`, `has`, `remove`, `shared`, `weak`, `upgrade` | Stays in the prelude, which needs no import |
| `Result`, from the library | Moves to the prelude |
| `args`, `env`, `exit`, the file functions, `read_line`, `write_stdout`, `write_stderr`, `eprint`, `OsError` | `os`: `os.args()`, `os.read_file(path)`, `os.exists(path)`, `os.Error` |
| `unix_time_ns`, `monotonic_ns`, `sleep_ms` | `time`: `time.now_ns()`, `time.monotonic_ns()`, `time.sleep_ms(ms)` |
| The library's `os_` C bindings | Private to `os` |
| `null`, `is_null`, `offset`, `copy_to_vec`, `from_cstr` | `c`, like Go's `unsafe`: `c.null()`, `c.offset(p, 1)`. `ptr` and `cstr` stay built-in type names |

- **A package's `.c` files are part of it.** They are compiled and linked with any program that imports the package, as `os.c` is now. A Pithy package that wraps a C library carries its glue with it, instead of each program passing it to the build.
- **The standard library stays embedded in the compiler,** so the compiler is still one file.
- **Every file has its own positions.** Spans index a table of files, so diagnostics and traps name the right file and line, including in the standard library, whose files are named `<std>/os.pithy` and so on.
- **A library trap caused by an argument gives the caller's line** (decided and built Dec 15, 2026). `v.overwrite(9, w)` trapped at a line of `vec.pithy`, and `v.truncate(-1)` at none. A library function marked `@caller_line` is passed the line of each call and reports it for every trap in it, as Rust's `#[track_caller]` does. It is marked by hand, on the functions that trap for what they are given, and not given to every library function, so that a trap from a mistake in the library itself still says where that is. Only the standard library can use it, as `@builtin`.

How each step of modules was built is in `internals.md`.

## Lowering to C

Each construct maps to plain C with no runtime beyond an allocator, a trap handler and the generated retain and release functions.

How each construct is lowered, and the C hazards that had to be pinned down, are in `internals.md`.

## Runtime traps

Safe code can trap, and the guide lists every trap under Traps. Apart from running out of memory or stack, none of them depends on buffer capacity or allocation timing, so a program that traps does so on the same input every time.

There is no null, so there is no null unwrap: an `Option` is taken apart with `match`, `let ... else` or `unwrap`, which traps at its line.

Three things are deliberately not traps:

- A `Vec` resizing while an element is borrowed. This is a compile error.
- Use after free. It cannot be expressed outside `unsafe`.
- A leaked `Shared` cycle. It is a leak, documented, and fixed with `Weak`.

## Implementation phases

Each phase leaves a working, memory-safe compiler. The exclusivity check lands in phase 1, before any heap type exists, so every later feature is built on it.

1. **Value core (done).** Primitives, structs, enums and fixed arrays emitted as C. Borrow and `mut` parameters with the call-site overlap check. No heap.
2. **Copy-on-write heap types (done).** `Vec`, `String`, `Map` and boxed recursive types, with generated retain and release, uniqueness checks, place-expression lowering, and `for` with scoped borrows.
3. **Closures (done).** Non-escaping closures that capture by borrow, then escaping closures that capture by copy.
4. **Shared state (done).** `Shared`, `Weak`, the runtime borrow state, mutable globals, and resource types with `drop`.
5. **Interop.** Designed under C interop and GPU primitives, and built in this order, each step usable on its own:
    1. `extern fn` with plain types, `@name`, the layout guarantee with `@align` and `@packed`, and passing C files and libraries to the build (done).
    2. Lending places and `Vec`s to `ptr[T]` parameters, and `cstr` (done; `ptr[T]` is so far only a parameter type).
    3. `extern type`, `ptr[T]` operations, `unsafe` blocks and `unsafe fn` (done; `Shared` handles as pointers move to step 5).
    4. `main` with arguments and an exit status, and a libc-backed library for files, time and the environment (done).
    5. Callbacks through `extern fn` types, and `Shared` handles as user-data pointers (done).
    6. `@export`, `emit-h` and `--lib` (after phase 6).
6. **Modules.** Designed under Modules, and built in this order:
    1. A table of source files: diagnostics and traps name the file, and the golden tests take a directory as a case (done).
    2. Packages: `pithy.mod`, the package loader with cycles allowed, `import` and `as`, names written with their package, `pub` on declarations and fields, the rules for methods and bounds, and C names that carry the package (done).
    3. Named imports (done).
    4. The standard library split into `os`, `time` and `c`, `Result` moved to the prelude, and a package's `.c` files built with it (done).
    5. The functions of `Vec`, `String` and `Map` moved out of the prelude into the packages `vec`, `string` and `map` (done).
7. **Performance pass.** Guaranteed last-use moves (done, with phase 2), hoisted uniqueness checks (done for loops over a `Vec` reached through fields), passing large borrows by address and small ones by copy (done), and `restrict`. Measured Dec 9, 2026: `restrict` on `mut` parameters changed no benchmark beyond noise, since it covers the handle and not the buffer behind it, and it was left out. What `bench/matmul` needs instead is the bounds and overflow checks out of its inner loop: with both removed by hand from the generated C it runs as fast as Rust (0.16 s against 1.19 s), with either one left it is still four times slower, and `restrict` or `-O3` add little. That means checking an index's range once before a loop when the index is the loop variable plus something the loop does not change: built the same day, see "Bounds and overflow checks in loops", and matmul now runs at 1.03 times Rust's time.
8. **Threads.** Designed under Threads and reference counting, and built in this order:
    1. The runtime made per thread, the `Send` bound, sending, `spawn` and `join`, tested under ThreadSanitizer (done).
    2. `Chan`, with `try_recv` and cancelling (done).
    3. `par_map`, then `par_each` (done).
    4. `Locked` and `Atomic`, and read locks, when a program needs them.
9. **Later.** `Slice`, local reference bindings, projections, and disjoint-index borrows.

Phase 7 changes no program's meaning, so it can move earlier if benchmarks demand it.

Generics, structural traits and derived `eq`/`hash` were built alongside phase 2, because `Map` needs them. `match mut` was built right after phase 2 as well: a recursive type always goes through an enum, and without it a value inside a variant could only be changed by copying it out and storing a new variant.

## Open questions

- [ ] **Shared-memory threads.** Does a job system for rendering or simulation need to share data across threads? If so, atomic counts for a sendable subset should be designed before phase 2 fixes the buffer header. Yes, without atomic counts on ordinary buffers (proposed Dec 12, 2026, revised Dec 22). The workers of `par_map` and `par_each` read shared data whose counts are set aside for the loop, and changing state lives in `Locked` boxes that send values in and out, so the buffer header is unchanged. To be closed when `par_map` is built (see Threads and reference counting).
- [x] **`Shared` access syntax.** An explicit step, `state.value.count` (decided Nov 15, 2026). It shows where aliasing and runtime checks happen, and transparent access would leave no way to name the whole value.
- [x] **Integer overflow.** Traps, for safety (decided Nov 10, 2026). This adds a seventh trap and a branch per operation. May be revisited.
- [x] **String mutability.** Copy-on-write like `Vec` (decided Nov 13, 2026). A `String` is a `Vec[u8]` with its own type.
- [x] **Map iteration order.** Unspecified (decided Nov 15, 2026). The table is laid out for lookups, and insertion order would cost memory per entry.
- [x] **Recursive types.** Boxed by the compiler, with no `Rc` type (decided Nov 18, 2026). See "Recursive types are boxed by the compiler".
- [x] **Resource values.** A type with a `drop` lives only in a `Shared` (decided Nov 18, 2026). Before, a copy outside a box was allowed and silently never dropped.
- [x] **Default integer type.** `i64`, for integer literals with no other type and for every `.len` (decided Nov 18, 2026). Before, literals were `i32` and lengths `usize`, which could not be mixed without `as`. A literal before `as` that is too large for an `i64` is a `u64`, the one type that holds it, and is then converted as any value is (decided Jan 2, 2027): `0xc004000000000000 as u64` was an error, though it says the type it wants. Taking the type after `as` instead was considered, but it would do nothing for `as f64`, and in a generic function `as T` would not compile, where a smaller literal traps only in a copy that cannot hold it.
- [x] **Bitwise and wrapping operators.** `&`, `|`, `^`, `<<`, `>>`, and `+%`, `-%`, `*%` that wrap instead of trapping, with Go's precedence (decided Nov 18, 2026). A shift out of range traps.
- [x] **Checked arithmetic.** `math.checked_add`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem` and `checked_neg` give an `Option`, `None` where the operator would trap, for every integer type (decided Dec 11, 2026). A program that must report overflow, such as an interpreter, otherwise detected it by hand from the wrapping operators and sign tests; agents writing a stack machine both did, and it was the largest cost of that task. Functions in `math`, beside the integer `min`, `max` and `abs`, rather than operators: they are rare, and a result that is an `Option` reads better as a call. As Rust's, the most negative value divided by -1 is `None` from `checked_rem` as well as `checked_div`, since `%` traps on it too. `checked_neg` is for the signed types only. Add, subtract and multiply are C's `__builtin_*_overflow`; the rest are written on them. Each is written once, for `T: Int`, since Integer bounds.
- [x] **Integer bounds.** The prelude's bounds `Int`, met by the nine integer types, and `Signed`, met by `i8` to `i64`, let one function stand for a function written once per integer type (decided and built Dec 11, 2026). Numbers meet no bound, since their arithmetic is not a function, so the standard library wrote `min`, `max` and `abs` once per type and `math.checked_add` and its five siblings nine times each, 233 lines that differed only in the type; a program that wanted, say, a parser generic over `u8` and `i64` could not write it at all. Go met the same need with `constraints.Integer` after its first generics release had none.
  - **One function per type.** A declaration with a `T: Int` becomes one function for each type the bound allows, each checked as if it had been written for that type, with `T` resolved to it (`Sig::fixed`, `int_param` in `sema/mod.rs`). So the body can do everything code for a single integer type can, with the same traps, and nothing after checking, neither monomorphization nor the C, knows the functions were written once. Checking an abstract `T` once instead, as other generic functions are, would have meant teaching each of the 90 or so places in the checker that test for an integer type to accept a bounded parameter, and a literal operand whose type is known only per copy.
  - **Where `T` goes.** It must be the type of the first parameter, which picks the integer type at a call, and the function's only type parameter. Both keep the copies as functions told apart by their first parameter, as hand-written ones are; a `parse[T: Int](s: String): T`, picked by its result, is not covered yet.
  - **Literals:** each copy checks a literal against its own type, so a literal must fit every type the bound allows, `0` to `127` for `Int` and `-128` to `127` for `Signed`, and `n as T` writes a larger one, trapping in a copy that cannot hold it. `-x` needs `Signed` for the same reason.
  - **One report per mistake.** A mistake in the body would come up once per copy, so it is reported for the first type it comes up with, at most once per place, and the message names that type: "cannot negate a value of type `u8` (with `T` as `u8`, ...)".
  - **`@min_of(T)` and `@max_of(T)`** give the least and greatest value of an integer type, as constants of that type, beside `@size_of(T)`. In a copy, `T` is a type like any other, so they work there too, and they answer the want for an `i64` minimum, which agents wrote as `-9223372036854775807 - 1`.
  - **Sharing a name:** the copies are typed functions, so the rule under Methods and bounds follows from what is already there. A generic `min[T: Ord]` in the prelude was tried on Nov 24, 2026, and took the name `min` from `math` and every program, because a generic first parameter covers every type. A closed bound covers only its own types, so `math` keeps a `min` for floats beside the one for integers.
  - **Closed:** the two bounds list their types, which no program can add to, and a program cannot declare such a bound. That is what makes one copy per type possible at all.
  - **Still one per type:** `math`'s overflow helpers stay an `extern fn` for each type and operation, 27 declarations of C's `__builtin_*_overflow`, since an `extern` has one C name. A `@builtin` that the compiler lowers to the C builtin for the copy's type would remove them.
  - **Weighed:** having the prelude declare `op_add` and the rest for each number type, the way Arithmetic on declared types left open, would let numbers meet programs' own traits, but a body still could not write `0` as a `T`, and nothing would say "integers only". A generator or template for the library's copies would leave programs where they are, and a macro system would be a second language for what bounds almost do already.
  - **Not covered:** floats, whose `math` functions are different C functions per type (`sqrt` and `sqrtf`); an `Unsigned` bound, until something needs one; and the per-type `eq`, `hash` and `str` that the prelude declares as `@builtin`s, which cost nothing at a call.
- [x] **Method syntax.** `x.f(a)` means `f(x, a)`, and the receiver takes its mutability from the declaration with no marker (decided Nov 10, 2026). When `x` also has a field `f` holding a function, the call is an error rather than picking one (decided Nov 18, 2026). Only the package of the type of `x` was searched from Dec 2, 2026. Since Dec 8, 2026, `x.f(a)` and `f(x, a)` are the same call: both look among the names the file can see and in the package of the type of `x`, and a call that finds an `f` for `x` in both is an error, and a `ptr[T]` belongs to the package of `T` and is told apart by `T`; see Methods and bounds.
- [ ] **Library setup.** Whether constant globals become static data, which would remove `pithy_init()` for `--lib` builds and make the start of `main` cheaper.
- [x] **Modules.** Go's packages, with `pub` instead of capital letters, named imports with no wildcard, and import cycles allowed (decided Nov 21, 2026). See Modules.
- [x] **Error propagation.** `try e` on a `Result` returns the `Err` from a function with the same error type, with no conversion, and on an `Option` returns `None` (decided Nov 22, 2026). A unit type `()` lets an action with nothing to give back return `Result[(), E]`; it is a struct with no fields that the prelude declares. Since Nov 27, 2026, `try` converts an error whose type differs from the function's with `fn from(e: E): F`, as Rust's `?` uses `From`. It goes in the package of `F` or of `E`, and is found there from every package like a type's `eq`, without `pub` (since Dec 8, 2026; before, `F`'s package was searched first, and `pub` was needed from another package); it can be generic, and cannot be `unsafe`. Because functions share a name only when their first parameters differ, a package can convert each error type to only one other; that was accepted for a rule users already know. An LLM porting a program wrote one wrapper function per error type before this.
- [x] **Blocks on their own.** A `{ ... }` statement is a scope, whose variables end at its `}` (decided Nov 27, 2026). It is how a value, or a `Shared` handle and so its `drop`, is released before the end of a function, which an LLM writing a resource pool reached for. A statement could not start with `{` before, so nothing changes meaning.
- [x] **Padding text.** `s.pad_start(width)` and `s.pad_end(width)` in `string`, with spaces, named as in JavaScript since "left" and "right" do not say which side is filled (decided Nov 27, 2026). The width counts characters, as Python's `ljust` and Rust's `{:<10}` do, the one exception to `string` counting bytes, because padding lines text up. Two LLMs porting programs wrote these by hand. `s.chars()`, the number of characters, was made public with them (Nov 27, 2026), after an LLM sizing table columns wrote its own. `s.pad_start(width, fill)` and `s.pad_end(width, fill)` take what to fill with, as JavaScript's do (added Dec 21, 2026), since cents and clock times were padded with zeros by hand. A `pad_start` with `"0"` does not move a minus sign, unlike Python's `zfill`: it pads text.
- [x] **Filtering a `Vec`.** `v.filter(keep)` gives a new `Vec` and `v.retain(keep)` removes elements in place, both keeping the order, in `vec` (decided Nov 27, 2026), with Rust's names. LLMs wrote the loop by hand in three rounds of testing. `map` was left out, since the name is also a package's.
- [x] **Mapping a `Vec`.** `v.map(f)` gives a new `Vec` of what `f` returns for each element, in `vec` (decided and built Dec 22, 2026). The package's name turned out not to clash: a method is found through the type, and `map.keys(m)` through the import. The loop it replaces, a `for` whose body is one `push`, came up dozens of times in a port of a game. The cost is that a program with a `map` of its own that takes a `Vec` first has to rename it, as for any function added to `vec`. It also fixes the form of `par_map` (see Threads and reference counting).
- [x] **Asking about a `Vec`'s elements.** `v.any(f)` and `v.all(f)` say whether `f` is true for some element, or for every one, in `vec` (decided and built Dec 31, 2026), with Rust's names. They stop at the first element that decides it. Agents porting a game guessed `any` in two sessions and `all` in one, and wrote the loop instead. As for `map`, a program with an `any` or `all` of its own that takes a `Vec` first has to rename it.
- [x] **Discarding with `_`.** `let _ = value` evaluates the value and releases it at once, binding nothing, and can be repeated in a scope (decided Nov 27, 2026), as in Rust, Go and Swift. An LLM wrote `let _ = try check(x)` twice and got "`_` is already declared". It releases at once rather than at the end of the block, so a `Shared` whose `drop` matters runs it there, as Rust's `let _ =` does.
- [x] **Text and numbers.** `str(x)` gives the text of a number or `bool`, with floats as the shortest text that reads back as the same value of their type (an `f32` as an `f32`; a whole number below 1e17 is written out in full, so 30 is `30`, fixed Dec 5, 2026, when an `f32` kept digits that did not matter), and `parse_int`/`parse_float` read one; a character literal `'a'` is one ASCII byte, a `u8` by default (decided Nov 22, 2026). Helpers for `String` and `Vec` are written in Pithy. They were first in the prelude, and are now in the packages `vec` and `string` (decided Nov 22, 2026), which method syntax reaches through the type, from every package.
- [x] **Ordering.** `a < b` on a type that is not a number means `compare(a, b) == Order.Less`, as `==` means `eq` (decided Nov 23, 2026). `compare` returns `enum Order { Less Equal Greater }` and is required by the trait `Ord`. It exists for the integers, `bool`, `String`, `Vec` and arrays, but not floats, because of `NaN`. It existed for `()`, `Option` (`None` first) and `Result` (`Ok` first) until Dec 2, 2026, when an LLM in testing wrote `text.find(a) < text.find(b)`, which compiled and quietly put a missing match first; where `None` goes is a choice for each program, made with `sort_by`. The compiler writes none for a struct or an enum, since an order that followed the fields would change when they were reordered. `v.sort()` needs `Ord`; `v.sort_by(order)` takes a function that returns an `Order`. Floats have `total_compare` in the prelude instead (added Dec 21, 2026), for `sort_by` and `then`: the order of `<`, with a `NaN` last. It is a separate name so that `<` and `sort` keep treating `NaN` as having no order. `-0.0` equals `0.0`, as for `==`, where IEEE's totalOrder and Rust's `total_cmp` tell them apart.
- [x] **Patterns.** A pattern is `_`, a variant with a pattern for each value it holds, a literal for an integer, a `bool` or a `String`, a constant's name, or alternatives with `|` (decided Nov 23, 2026). An arm can have a guard, `if condition`. The line between this and mainstream languages is drawn so that what a Rust or Swift user writes either works the same way or is an error that shows the Pithy way, and never means something else:
  - **Names.** Inside a variant's parentheses a name binds the value. Alone at the top of an arm it is a constant, and never binds, so a misspelt constant is an error rather than an arm that matches everything; `other =>` is an error that points to `_`. A binding with the name of a constant is an error too, so that a name in a pattern never means two things.
  - **`|` binds nothing.** Alternatives that bound names would each have to bind the same ones, from different places. Each gets an arm of its own instead.
  - **Left out:** ranges (a guard does it, without `..=`), struct, tuple, slice and `@` patterns, `while let` (`while true` with `let ... else { break }` does it; the parser recognises it and says so), and floats, since `NaN` equals nothing.
  - **`if let`** (decided Dec 5, 2026, after first being left out). `if let Pattern = value { ... }` runs its block when the value matches, with the names bound there. It was left out as something `let ... else` and `match` already did, but they do only half of it: `let ... else` must leave when the value does not match, and `match` needs a `_ => {}` arm to carry on. Porting stargame found the workarounds cost more than the form: a `match` with an empty arm for "do this if it is there", and a search turned into `s.find(".").unwrap_or(-1)` with a sentinel, or a `split` that builds a `Vec` to avoid one. It is `let ... else` turned round, with the same pattern and the same bindings, copies of the parts of the value, so the value can change in the block; only where the names are in scope differs. It is an `if`, so it chains with `else if` and gives a value with an `else`. A pattern that always matches is allowed, as in `let ... else`. Not added with it: `while let`, whose main use, pulling from an iterator, Pithy leaves out, and conditions joined with `&&`, as Rust's let chains are; a nested `if` does it.
  - **`if mut`, not `if var`** (decided Dec 5, 2026, the same day). `if mut Pattern = place { ... }` binds the values themselves, with the rules of `match mut`: the place must be reachable from a `var` or a `mut` parameter, and while the names are in scope it cannot be used in any other way. `if let` first came with `if var`, whose bindings were mutable copies, as `var ... else` then made them. That read as "change what is in the option" but changed only the copy: `if var Option.Some(p) = g.player { p.hp -= 1 }` compiled, left `g` as it was, and copied `p`'s buffers to change them. In Pithy `mut` means in place (`f(mut x)`, `for mut`, `match mut`) and `var` means a new variable, so the in-place form takes `mut`, and the copy, rarely wanted, is `var n = n` in the block. This removes the `match mut` with an empty arm that was the last use of that shape, for changing a value only if it is there.
  - **No `var Pattern = value else`** (decided Dec 15, 2026). It was kept when `if var` went, since its names live to the end of the block, where a borrow would lock the value for too long. That is a reason to have no `mut ... else`, not to keep a form that changes a copy: `var Option.Some(p) = g.player else { return }` and then `p.hp -= 1` compiled and left `g` as it was, and the error for the same code with `let` said to use `var`. Nothing in the standard library, the examples, the benchmarks, pithygame or gitfiend-cli used it. So every pattern's names are read-only copies, or with `if mut` and `match mut` the values themselves, and a copy to change is a `var` of its own. The parser recognises the old form and says what to write.
  - **Arms.** An arm is a block, or one statement on its line: an expression, an assignment, `return`, `break` or `continue`.
  - **Coverage.** The arms must cover every value, checked with the usefulness algorithm of Maranget's "Warnings for pattern matching", which also finds arms, and sides of a `|`, that nothing can reach. Both are errors. A missing case is named as a pattern that can be pasted in as an arm, such as `` `Option.Some(false)` ``. A guarded arm covers nothing.
- [x] **Functions give values with `return`.** The last line of a branch of an `if` or a `match` is its value, but the last line of a function or closure is not (decided Nov 23, 2026). Every way out of a function then shows `return`. A last line that is a bare expression is reported as a missing `return`, with the fix, rather than as an unused value.
- [x] **Maths.** The standard library's `math` package binds C's <math.h> for `f64` and `f32`, picked by the first argument, with `PI`, `TAU` and `E` as constants (decided Nov 23, 2026). Every program links `-lm`, which Linux needs for it. None of the functions traps, as float arithmetic does not. Since Nov 24, 2026, `min`, `max` and `abs` also exist for the integer types, written in Pithy. A generic `min[T: Ord]` in the prelude was tried first: a prelude name is seen by every package, and a generic first parameter covers every type, so it took the name `min` from `math` and from every program. `bits` and `from_bits` turn a float into the integer with its bits and back, `f32` with `u32` and `f64` with `u64` (decided Jan 2, 2027): a `.glb` file is bytes that hold floats, and without them reading one needed a `@union` and `unsafe`, for something that cannot go wrong, as every pattern of bits is a float. Reading an integer from several bytes stays with the program, since it is one safe line.
- [x] **Constants beyond numbers.** A `const` can be a `String`, or a struct, an enum or a fixed array made of numbers, `bool`s and strings (decided Nov 24, 2026). It is worked out when the program is compiled, as a number is, into a tree of values, and each use builds that tree from literals, so its cost is that of writing the value out. Fields and elements of other constants, `+` and `==` on strings, and enum variants work in one. A recursive type cannot be one, since its boxes are allocated. Since Dec 2, 2026, a `Vec` can be part of one: the program builds the value the first time it is used and keeps it, and each use is one more owner of it, so a use costs a count increment and no allocation, and a write to a copy copies the buffer as for any shared `Vec`. It is never released. The value was rejected before because building it at each use would allocate and look free; LLMs in testing reached for a constant list of strings, and gitfiend-cli held its Unicode width tables in globals only because a constant could not hold them. A `Map` still cannot, since filling one runs the `hash` of its keys. Making the values static data, with no allocation for a `String`, is left for when static constants are immortal (see Threads and reference counting).
- [x] **`as` is for numbers and pointers.** A `String` and its bytes convert with `s.bytes()` in `string` and `b.utf8()` in `vec`, not with `as String` and `as Vec[u8]` (decided Dec 1, 2026). `as` reinterprets a value the compiler knows the layout of; the bytes of a `String` are a library conversion with a trapping and an `Option` form, `utf8` and `try_utf8`, and as functions they sit together, chain without parentheses and can be written for a user's own types too. Number conversions stay `as`: they work in a `const`, and as functions they would be a grid of a dozen types each way. Pointer casts stay `as`, since a call cannot be given the type it converts to. Both functions are done in place, so the buffer is still shared and a trap reports the line of the call.
- [x] **Bytes to text are `vec`'s.** `b.try_utf8()` and `b.utf8_lossy()` replace `string.from_utf8` and `string.from_utf8_lossy` (decided Dec 1, 2026). They take a `Vec[u8]`, so in `string` they could only be called with the package's name, and were the one case in the standard library where a function's first parameter was another package's type.
- [x] **Containers have a `str`.** `Vec`, `Map`, `Option` and `Result` have one when what they hold does, written as their literals are: `[1, 2]`, `[k: v]`, `Option.Some(3)` (decided Dec 1, 2026). So `print` takes any type with a `str`, with no exceptions to list, and `assert_eq` shows both sides of a failed comparison of them. A `String` inside one is not quoted, as in Go's `fmt.Println`: quoting would need the `str` of a `Vec[String]` to differ from that of a `Vec[T]`. A program's own `str` for a `Vec[Point]` can be called as `str(v)`, but `print` and `v.str()` reach only the one in `vec`, the package of `Vec`; a program gives `Point` a `str` instead.
- [ ] **Unused imports.** Whether an import, or a name it lists, that the file does not use is an error, as in Go. It keeps imports honest, at the cost of edits while code is being written.
- [ ] **Marking C use.** Whether a file that declares an `extern fn` or uses `unsafe` must `import "c"`, as Go requires `import "C"` for cgo, so that every file that touches C can be found from its imports.
- [x] **Linking from source.** A package names the C libraries it needs with `link "name"` at the top of a file, among its imports, and any program with the package is linked with them (decided Nov 24, 2026). It belongs to the package, as its `.c` files do, so a binding package carries its library. The name is looked up with `pkg-config`, which gives the link flags and, for the package's `.c` files, the header paths, and is otherwise `-lname`, checked by linking an empty program so that a missing library is reported at its `link` line. `link` is a word only there. An attribute such as `@link("SDL2")` was the other form considered, but attributes belong to a declaration, and this belongs to the package. Settled Dec 6, 2026, for wgpu-native, which is vendored as a static library and needs `dl` on Linux and four frameworks on macOS: a `link` text with a `/` is a library file, relative to the package, with `{os}` and `{arch}` filled in so that one line serves each vendored build; `framework:Name` is a macOS framework; and a file whose name ends in `_linux`, `_macos` or `_windows` is part of its package only on that system, as Go does it, which covers the libraries one system needs and any code only one system has. A condition on each `link` line was the other form considered, but it would cover only `link` lines, and a C file for one system would still need its own rule. Still open: `pkg-config --static`, and processor suffixes on file names.
- [x] **Square brackets for type arguments.** `Vec[T]` and `fn f[T](x: T)`, in place of angle brackets (decided Nov 25, 2026). Type arguments appear only where a type does and after a declared name, where no index or array literal can start, so `[` is never ambiguous and `<`, `>` and `>>` are always operators. `as` and array syntax are unchanged. Explicit type arguments on a call, `f[T](x)`, would look like a call of an indexed function value, `handlers[i](x)`; if the language gains both, the checker tells them apart by what the name is.
- [ ] **Variants without their enum's name.** Whether a variant can be written with a leading dot, as `.None`, `.Some(x)` or `.NotEnough(n)`, when the type it must have names the enum: in a pattern, from the value matched; in an expression, from the type inference already passes down, such as a parameter's type, a `return`, a `let` with a type, a field of a literal, or the other side of `==`. Without a type to go on it would be an error, not a guess. It would remove most writing of a long or imported enum's name, such as `inventory.StockError.NotEnough(n)` in a `match`; an LLM writing Pithy for the first time wrote `StockError.NotEnough(n)` there, without the package (seen with the diagnostics log, Nov 27, 2026). Swift does this. Still to settle: whether the full form stays the only one in some places, and how it reads in a long `match`.
- [x] **No trait objects for now.** A list of values of different types is an `enum` with a variant per type, or a struct whose fields are closures (decided Nov 28, 2026). LLMs asked for trait objects twice in testing, and both programs worked with these. A `dyn` type would add a second kind of call, a vtable and boxing, which monomorphization has avoided so far; it can be revisited if the workarounds keep coming up.
- [x] **No tuples for now.** A struct with named fields does what a tuple would (decided Nov 28, 2026). Tuples would bring tuple patterns, a field syntax such as `.0`, and a second way to return several values. To revisit if returning pairs keeps coming up.
- [ ] **Formatting floats to fixed decimals.** Wanted, as `f64` has only the shortest text that reads back, so `3.14` cannot be shown as `3.140` or `0.1 + 0.2` as `0.30`. It should fit a later string interpolation, whose placeholders would likely take the same options, as Rust's `{:.2}` and Python's `f"{x:.2f}"` share one spec language. Choices include a function such as `x.fixed(2)` now, to be kept as what a placeholder calls, or waiting to settle a format spec for both together.
- [x] **Map keys and values, directories.** `m.keys()` and `m.values()` give a `Vec`, in the order of `for key, value in m`, written in Pithy in `map`; `os.mkdir(path)` and `os.rename(old_path, new_path)` bind C's `mkdir` and `rename` (decided Nov 28, 2026). LLMs wrote the loop for keys and asked for both `os` functions in testing. `mkdir` makes one level, as Go's `os.Mkdir` and Rust's `create_dir` do.
- [x] **Reserving room.** `v.reserve(n)` on a `Vec` and `s.reserve(n)` on a `String` make room for `n` more elements in one allocation, without changing the value, as Rust's `reserve` does (decided Nov 28, 2026). A count of 0 or less does nothing rather than trapping, since it only asks for room. Growth otherwise doubles, so this saves reallocations and never changes what a program does; the standard library uses it where the size is known, in `keys`, `values`, `join` and `os.args`. A capacity on the literal has nowhere to go in `[]`, and a `with_capacity` constructor would be a second way to write the same thing.
- [x] **Upper and lower case.** `s.upper()` and `s.lower()` follow Unicode's full case mappings, with the final sigma rule, and `s.ascii_upper()` and `s.ascii_lower()` change only ASCII letters (decided Nov 28, 2026). The Unicode pair gives what Python's `upper` and Rust's `to_uppercase` give, so `"straße".upper()` is `"STRASSE"` and the length can change; C's `toupper` was not used, since it depends on the locale and knows only one byte at a time. The tables are generated into `std/string/case.c` by `case.py` from the Unicode data of the Python that runs it, about 1,100 lines of source and 12 KB of data, compiled into a program only when it reaches one of `string`'s C functions. The ASCII pair is for text whose other characters must stay as they are, such as keywords, and keeps the length. The names are Python's, shorter than Rust's. An example program and LLMs in testing wrote the ASCII loop by hand.
- [x] **Round five of LLM testing.** Added from what five programs reached for (decided Nov 28, 2026): `trim_start` and `trim_end`; `truncate` and `clear` on a `Vec`, which keep the room; `os.list_dir`, sorted so that output does not depend on the file system, and `os.remove_all`, which does not follow symbolic links and, like `remove`, reports a missing path, where Go's `RemoveAll` does not. `|` alternatives can go on to the next line, before or after the `|`, as in Rust; a line cannot otherwise start or end with one in a pattern. A `return` after `assert(false)` or a `while true` with no `break` stays an error, though LLMs have written it in every round since the second: the message gives the fix, which takes one compile, and the quick reference now states the rule. (Reversed Dec 2, 2026; see below.)
- [x] **Round six of LLM testing.** Decided Nov 28, 2026: `\u{...}` writes any character in a string, with Rust's and Swift's braces, so that `\u0041` is an error rather than a second form; a character literal stays one ASCII byte and has none. `return f()` is allowed in a function with no return type when `f` returns nothing, as in Rust and Swift: an LLM wrote `return print(...)` seventeen times in one program. Handles to globals are no longer counted, since a global's box is static: the count could never reach zero, and gcc warned about freeing a static object when the release was inlined into a `drop`. Hints were added for `Option` and `Result` helpers such as `unwrap`, for a variable whose number type came from a literal, for `type` aliases, and for a `try` between two error types the program did not declare, where the old hint told an LLM to write a `from` in package `os`.
- [x] **Code after a line that leaves.** It compiles, is checked like any other code, and emits nothing (decided Dec 2, 2026). Before, it was an error, which LLMs hit in every round of testing, nearly always as a harmless `return` after `assert(false)` or `while true`. With no warnings in the language, the error failed compiles while code was being tried out; finding dead code is left to a tool run once a piece of work is done.
- [x] **Finding dead code.** `pithy dead` lists the declarations that nothing in a project uses, and those that only its tests use (decided Dec 21, 2026). It is a command and not an error, for the reason above: code being written is often unused for a while. A project may hold several programs, and a declaration is in use when any `main` reaches it. Allowing only one `main` for each module was considered, so that there would be one place to start from; but the union of several is as exact, and moving pithygame's asset designs and tools to modules of their own would have made about 180 functions they share with the game look unused, or else made everything `pub` count as used. Use goes by the names written, not by what can run, so all that is reported can be deleted at once and the rest compiles; a test does that to every test case. What the compiler calls, and what a type may need for a trait, is kept while the types in its signature are in use. Unused parts of a C binding are reported apart and are no failure, since a binding normally covers more of a library than a program uses. `package` for a directory and `module` for a project stay as Go has them: in Rust, Python and JavaScript a module is usually one file, and here files share their directory's names, as in Go.
- [x] **Finding copies.** `--copies`, for `run` and `test`, lists the lines that copied a shared buffer by writing to it, with how often and how many bytes (built Dec 22, 2026). Copy-on-write is the one large cost that a line does not show: adding to a list in a `Map` through a local copied the list at each `push`, 1.08 s against 0.8 ms for 100,000 of them. It is a report and not a warning, as `pithy dead` is, since a copy is often what the program asks for, and only its count and size say whether it matters. In pithygame most of what it listed was of that kind. A local that borrows a place, `mut list = m[k else []]`, would remove the case above and is still open, under Later extensions.
- [x] **No `check` declaration.** `check Type: Trait` at the top level, which reported an error unless the type met the traits, was removed with the prelude's `Drop` trait, whose only use it was (decided Dec 2, 2026). A type that does not meet a bound is already reported where it is used with one, and no program written in testing used `check`.
- [x] **Globals without a type.** `var frames = 0` has the type of its first value, as `let frames = 0` does (decided Dec 3, 2026). The type was always written before, and no technical reason was found: a first value is a constant, so its type is known before any function is checked, as a `const`'s is. An empty `[]`, an `Option.None` and a closure still need one, the first two as for a `let`, and a closure because its type would come from its body, which can use the other globals.
- [x] **Functions as values.** A function's name is a value, as in `v.sort_by(rank)` (decided Dec 3, 2026). It is a closure that calls the function, so it needs nothing new from the code generator, and it has the type of the function's signature, `escaping` because it captures nothing. A generic function, or a name several functions share, takes the type the context wants, and is an error where nothing gives one. An `unsafe fn` is one only inside `unsafe`, because its value is called without it, as a closure written there that calls it is. A `cstr` parameter and an `extern fn`'s `mut` one take what a direct call writes in their place, which no function value can, so those functions are not values. A global can start as a function's name, as making one calls nothing.
- [x] **Layout of plain data.** `@size_of(T)`, `@align_of(T)` and `@offset_of(T, field)` give the layout C gives a plain type, in bytes (decided Dec 4, 2026). Porting a wgpu game to raylib needed a vertex buffer's size, stride and attribute offsets, which would otherwise be numbers counted by hand that go wrong silently when the struct changes; a test can also check a binding's struct against C's. Each takes a type, which a function cannot, so it is a form of the language marked with `@`, as Zig's `@sizeOf(T)` is: the parser reads the argument as a type, and `@` already means that the compiler does something itself, in `@packed`, `@align(n)` and `@name`. `@offset_of` takes the type, then a field or a path of them, as C's `offsetof(T, a.b)` and Rust's `offset_of!(T, a.b)` do. Three other forms were tried or weighed. Functions of package `c` that took a type in place of a value, `c.size_of(Vertex)`, were built first and dropped the same day: the parser read the argument as an expression, which had to be turned back into a type, could not write `Pair[u8, f64]`, and could be confused with a value, and the declarations in `c` could not say what a call looked like. Explicit type arguments on a call, `c.size_of[T]()`, would reverse "type arguments are never written at a call" for this one use, give a second way to say a type, and still leave `offset_of` needing a form of its own. Go's `unsafe.Sizeof(v)` needs a value at hand and leaves its argument unevaluated, so `size_of(v[0])` would not trap on an empty `Vec`. The compiler works the layout out from C's rules for the 64-bit targets it supports, with `@packed` and `@align`, so the result is a constant usable in a `const` and an array length; `tests/cases/layout` checks it against the C compiler's. Like a literal, it takes the integer type the context wants, and is an `i64` otherwise, to multiply with `.len`; a C parameter of type `int` then takes it without `as`. Only plain data is accepted, since the layout of a `Vec` or a `String` belongs to the compiler, and not a type parameter, whose layout is known only once the function is used with a type; a generic helper over GPU buffers may want that later.
- [x] **Converting between float types.** `as` rounds between `f32` and `f64` and never traps, so a value too large for an `f32` becomes infinite (decided Dec 4, 2026). It was already what the compiler did, but the guide said `as` traps whenever a value does not fit. Float arithmetic and `math` never trap, and a float read from text, such as a JSON number, rarely has an exact `f32`, so trapping on inexactness would be useless and trapping on overflow alone inconsistent with arithmetic. A float converted to an integer type still traps when it is out of range or `NaN`.
- [x] **Arithmetic on declared types.** On a struct, an enum or a type parameter, `a + b`, `-`, `*`, `/` and `%` mean `op_add(a, b)`, `op_sub`, `op_mul`, `op_div` and `op_rem`, and `-a` means `op_neg(a)`, found in the package of the type of `a`, as a bound is (decided Dec 4, 2026, as `add` and the rest; renamed Dec 8, 2026, when they joined the functions the compiler calls, which are never `pub`; see Methods and bounds). Porting a 2D game, whose vector maths is most of its movement, collision response, camera and lighting, would otherwise write `a.plus(b.times(k))`, as the `drift` example does; that reads inside out, and porting from `glam` turns each formula into a puzzle. It extends what `==` and `<` already do, through `eq` and `compare`, so it adds no new kind of rule. The left side picks the function and its second parameter gives the right side its type, so `Vec2 * f32` and an amount divided by an amount giving a number both work, while `2.0 * v` is an error that says to swap the sides: a number's operators are built in and have no functions a program could add to. Since functions share a name only when their first parameters differ, a type has one `op_mul`, so it cannot multiply by both a scalar and a vector; a game picks the scalar, and writes `dot` and component-wise products by name. Until Dec 8 the function had to be `pub` to be used from another package; it is now found as `eq` is, and is never `pub`. It cannot be an `unsafe fn`, because an operator writes no `unsafe`, and its parameters cannot be `mut`. A constant and a global's first value cannot use it, since they run none of the program's code; before this, a global's first value had no way to run any, and `==` on a struct in a `const` gave only "something that only a running program can do". A bound such as `trait Add { fn op_add(a: Self, b: Self): Self }` lets generic code use `+`, but the numbers do not meet it, since their arithmetic is not a function; generic numeric code would need the prelude to declare `op_add` for each number type, which was left until something needs it. The wrapping and bitwise operators stay on integers: wrapping is for hashes and random numbers, and bit sets are integers. As with `eq`, a call hidden in an operator is not counted by the check that decides evaluation order, which is safe because such a function cannot change the caller's locals, and a global or a `Shared` it reaches is read as a copy.
- [x] **Helpers on `Option` and `Result`.** The prelude has `is_some`, `is_none` and `unwrap_or` for `Option`, `is_ok`, `is_err` and `unwrap_or` for `Result`, and `unwrap` for both (decided Dec 5, 2026). Porting a game, testing an `Option` for `None` took a `match` each time, since `!=` needs an `eq` for what it holds, and a JSON reader was next. `unwrap` traps on a `None` or an `Err` with the line of its call, so it is a `@builtin fn` the compiler writes in place, as `assert` is; a trap inside a prelude function would name the prelude's line. For a `Result` it shows the error under the message, by its `str` if it has one. There is no `expect`, because the trap already names the line, and no `map`, `and_then` or `ok_or`: `try`, `let ... else` and `match` do those, and chains of closures read worse in a language where a closure cannot `break` or `return` for its caller. `or_else` for `Option` is the exception (decided and built Dec 31, 2026): trying several sources in turn, each giving an `Option`, took a `match` nested in the last for each and a `Some` taken apart and made again, which none of the three shortens. Its closure only calls the next source, so it has no need to leave its caller. Since functions share a name only when their first parameters differ, a program can no longer declare its own `unwrap_or` for `Option`; two tests, the guide's example of generics and the tour did, and were changed.
- [x] **A literal as a first argument.** When functions sharing a name are chosen by the first argument and that is a number literal, it takes the type of the next argument with a type of its own, if one of the functions takes that type first (decided Dec 5, 2026). `math.max(0.0, x)` with an `f32` `x` called the `f64` `max` and then rejected `x`; the `f32` had to go first, which read oddly in clamping code. This is what `1 + x` already does for its left side. Only an argument whose type no context could change counts: a variable, its fields, elements and methods, an `as`, a call of a function whose return type is not generic, as in `math.max(0, math.min(x, 1.0))`, and arithmetic on these. That argument is typed first and its code is kept in its place, so the order arguments run in is unchanged. A call of a generic function does not count, since its type parameters could come from the context, nor do `[]` and `Option.None`, which need the type of the parameter. With none, the literal is an `i64` or an `f64`, as before.
- [x] **A literal first in a list.** In a `[...]` with no required element type, a number literal first takes the type of the first later element with a type of its own, by the same test as a literal first argument (decided Dec 19, 2026). `for y in [0, half]`, with an `f32` `half`, was a `Vec[i64]` that rejected `half`, and needed `let starts: Vec[f32] = [0, half]` before the loop. That element is typed first and its code kept in its place. A list of literals only, as `[-1.0, 1.0]`, is still an `f64` list wherever the loop body uses it, since the body comes later than the line.
- [x] **Any branch can say the type.** An `if` or `match` used as a value took its type from the first branch, so `if c { Option.None } else { Option.Some(x) }` was an error and the same with the arms swapped was not (decided and built Dec 31, 2026). With no type wanted, a branch that cannot say its own type, such as `Option.None`, `[]`, `Result.Ok(x)` or a call whose type parameter only the context gives, like `c.null()`, is now checked after the others, and a number literal after one whose type nothing could change, so `match o { Option.None => 0, Option.Some(y) => y }` works with an `f32`. Only the order they are checked in changes, since each branch has code of its own and only one runs. Everything else keeps the order it is written in, so the first branch still decides between a fixed array and a `Vec`. Left out: types put together from two branches, as `Result.Ok(1)` and `Result.Err("x")` would need, and an `Option.None` first in a `[...]`, whose elements all run, in order.
- [x] **`clear` on a `Map`.** `m.clear()` drops every entry and keeps the table's room, as `v.clear()` keeps a `Vec`'s (decided Dec 19, 2026). `m = []` already emptied a map, but a cache cleared and refilled to about the same size then grew its table again each time. It is a builtin, as `remove` is: emptying a table in place takes its control bytes. A table shared with a copy is left to the copy, and the cleared map gets an empty one as large.
- [x] **A fixed array is taken where a `Vec` is wanted.** Anywhere an expression has to be a `Vec[T]`, a `[T; n]` is used as `a[0..]` would be: read in place where it is only read, and copied where it is stored (decided Dec 21, 2026). Only an argument for a `Vec` parameter did this before, so the same array could be passed but not compared, returned, put in a field or given by a branch, and `a.contains(x)` found nothing. `a[0..]` worked in all of them, so this makes no new copies possible, only shorter to write; one that is stored allocates, as storing any part does. A function that takes its `Vec` as `mut` is refused with a reason, since an array cannot grow and a changed copy would be lost.
  - **It goes one way, and only for the whole value.** A `Vec` is never taken for an array, whose length is part of its type. `Vec[[T; n]]` is not a `Vec[Vec[T]]`. The type wanted has to be known first, so in `if c { a } else { v }` the first branch decides on the array and the second is an error.
- [x] **Overloading on every parameter.** Functions share a name when a call can tell them apart: by the number of parameters, or by the whole type of any of them (decided Dec 21, 2026). Before, only the first parameter's kind told them apart, so `op_mul` could take `Vec2 * f32` or `Vec2 * Vec2` but not both, a program could not add `hash(x, y, seed)` beside the prelude's `hash(x: i64)`, and `f(v: Vec[i64])` clashed with `f(v: Vec[String])`. That was a rule a user had to learn from an error, and the error was "already defined" followed by a wrong argument count at every call.
  - **How a call chooses:** the first argument finds the functions, in the packages it did before, so methods and the package of the type work as they did. Then the number of arguments, then each later argument that tells the rest apart: one with a type of its own is lowered early, its code kept in its place so that arguments still run in order; a number literal, a closure, a string literal, `true`, `[...]` and `[k: v]` are told by their form. A number literal that leaves several prefers its default type. This is the look-ahead the literal-first-argument rule already did, made general.
  - **What it does not do:** a `mut` argument does not choose, as lowering a place early would borrow it before the arguments in front. The result type does not choose. Neither does an argument with no type of its own, such as `[]` or `Option.None`; when that leaves several, the call is an error listing them.
  - **The compiler's own calls** (`eq`, `hash`, `compare`, `str`, `drop`, `from`, the operators) are those names only with the number of parameters the compiler passes, so a `hash` with three is an ordinary function. They pick by the whole signature.
  - **Costs:** a clash check that compares every parameter structurally, a choice step in calls and operators, and C names for overloaded functions built from every parameter type.
- [x] **Test names are not the package's.** A `@test` function's name is kept apart from the package's functions, so `@test fn delete` can test `delete` (decided Dec 5, 2026). Porting a slot map, its tests' natural names clashed with the functions they tested. Nothing calls a test, so the name has no other use; a call to one says it is a test, and two tests of one package still cannot share a name. Naming tests with strings, as Zig does with `test "frees the slot" {}`, was considered and left: it is new syntax for the same result.
- [x] **`for x in xs`, not `of`.** The loop's keyword is `in`, as in Python, Rust and Swift, and as a reader expects (decided and built Dec 6, 2026). It was `of`, from JavaScript's `for...of`, recorded here as a mistake not yet fixed. `in` was not a name in any program, so it became a keyword with nothing to rename, and `of` is a name again. The parser answers `for x of xs` with a pointer to `in`, for code and models that learned the old form.
- [x] **The index in a loop.** `for i, x in v` goes through a `Vec`, an array or a `String`'s bytes with each element's index, an `i64` from 0 (decided and built Dec 5, 2026). In the stargame port, 9 of 11 loops written `for i in 0..v.len` read `v[i]` on their first line or took the index for a comma, a hover or a parallel list. The index comes first, as the key does in `for key, value in map`, of which a `Vec`'s index is the key, and as in Go; the two-name form already existed and gave an error for a `Vec`, so this fills a gap and adds no syntax. It is built in, as the other loops over built-in types are, rather than a library `v.indexed()` through loops over a program's own types, which would add a name to learn and a call per element. The index is an `i64`, not the `usize` the loop counts in, to match `0..v.len`. A range gets no two-name form, as its variable is already the number.
- [x] **Loops over a program's own types.** `for x in c.f(a) { ... }` calls `f(c, a, body)`, where `body` is the loop body made into a closure of type `fn(T): bool`, which the function calls for each element and which returns `false` when the loop ends early (decided and built Dec 5, 2026). This is Go 1.23's range-over-func. Porting a slot map, its values could only be visited with a closure, which cannot `break` or `return` for its caller. A function writes `if !body(x) { return }` where a generator would `yield`, so iteration is written as an ordinary loop, and a tree needs no state machine. `for id, m in movers.each_id()` takes a `fn(Cid[T], T): bool`, the loop's names matching its parameters, and `for mut m in movers.each_mut()` a `fn(mut T): bool`, which lends each element; so `for mut` works without returning a place, which the length-and-index protocol considered before could not do, nor `Cmp`'s empty slots or a hash table. The compiler rewrites the body: `continue` and its end return `true`, `break` returns `false`, and `return v`, `try` included, keeps `v`, returns `false`, and returns `v` from the function after the call. A function that calls `body` again after `false` traps, as Go panics. Nothing new is needed for safety: the body is a lent closure, so it cannot outlive the loop, and it changes the variables around it as code in the loop would. As with built-in loops, the body cannot change the variable it loops over, rather than the copy-first rule for a closure passed to a call. The loop names its function, so a type can have several (`each`, `each_id`, a tree's `within(view)`); a default that `for x in c` would call was left out, as a type could have only one. The call is the loop's when its function takes one more argument than the call gives, a non-`mut` `fn(...): bool`; otherwise it is an ordinary call and the loop goes through what it returns, as `for b in s.bytes()` always has, so the choice is made by the signature, as Go makes it by the type, with no new syntax. A parameter for the body that is `escaping` is an error, since the body is lent. Decided with it: `bool` rather than an enum for the body's result, as `if !body(x)` is the whole protocol; no pull iteration, so no zip, until something needs it; and `for` over `Vec`, `Map`, `String` and arrays stays built in for now, as it is faster and already works. Writing those in the library this way would show the design carries weight, and may be revisited, the aim being a small language that balances what is built in against what is library. Pull iterators (`next(mut it): Option[T]`) were set aside because without references an iterator holds a copy of what it goes through and cannot lend elements, and generators with `yield` because they need a coroutine transform.
- [x] **Field defaults.** A struct's field can have a default, `pub count: u32 = 1`, and a literal that leaves the field out gives it that value; a field without one must still be given (decided Dec 7, 2026). WebGPU's descriptors made this pressing: in pithygame's hello triangle, 65 of 136 field lines were a null pointer, 0 or an empty label, and the renderer has a few dozen such descriptors. A default is a constant, worked out once while compiling, in the declaring package (so it can use that package's private constants), and built at each literal as a named constant is; so a literal runs no code that is not written at it, and the default is the same everywhere. Kotlin and Swift evaluate any expression at each literal, which would allow `next_id()` but hides a call in a literal. A literal does not mark that it leaves fields out (Rust's `..Default::default()`): the struct's declaration says which fields have defaults, and a field without one still gives the missing-field error. For WebGPU's defaults, a constant can now hold a null pointer, from `c.null()`, of a `ptr` or `extern fn` type, which is the one pointer the compiler has a value for. A field of a `@union` struct cannot have one, as a literal sets one field, nor can a field whose type has a type parameter, as a constant has one type. A struct whose fields are not all `pub` still cannot be written as a literal in another package, even if its private fields have defaults; that could be allowed later.
- [x] **Ranges.** Taking part of a collection, `v[a..b]`, `v[a..]` and `v[..b]`, is built as a view (Dec 8, 2026); see Views of part of a buffer. A range is also a value (built Dec 29, 2026): `a..b` makes the prelude's `struct Range { start: i64, end: i64 }`, `v[r]` is the part `v[a..b]`, `for i in r` counts, and `s.split_ranges(sep)` says where the parts of a `split` are.
  - **Why:** a part cannot be stored without a copy, and a range can. It is the rule that a function returns an index rather than a reference, for a part. `bench/orders`, with its fields read through `split_ranges`, went from 4.88 million allocations to 3.07, fewer than Rust's 3.41, and ran 6% faster.
  - **What it costs:** nothing ties a range to its text, as nothing ties an index to its `Vec`. A wrong one traps or gives the wrong text, never freed memory.
  - **One type, of `i64`:** a `Range[T]` for each integer type would be a second thing to choose, for ranges that are nearly always of lengths and indexes, which are `i64`. `a..b` in a `for` or an index makes no `Range`, so its ends can still be any integer type.
  - **Precedence:** between comparisons and arithmetic, as in Swift, since an end is never a `bool`. Rust's is looser than both, and needs `r == (a..b)`.
  - **The name:** a program cannot declare a `Range` of its own, as for any name in the prelude.
  - **Left out:** `..=`, since `a..b + 1` says it; ranges with one end as values, which would be more types or an `Option` in each; and `r.len`, until something needs it.
- [ ] **Checked lengths for C.** A parameter annotation tying a size argument to a lent `Vec`, such as `mut out: ptr[u8] @len(size)`, so that the compiler can check the size against `len`, or pass it.
- [ ] **Names.** For phase 5, `ptr`, `cstr`, `null`, `is_null`, `offset`, `copy_to_vec`, `from_cstr`, `@size_of`, `@align_of`, `@offset_of`, `@name`, `@export` and the `extern fn(...)` type are placeholders. `Shared`, `Weak`, `shared(value)`, `weak(s)`, `upgrade(w)` and `.value` are in use and can still change. `escaping` is in use, as a word that is special only in front of `fn`. The standard library's names, such as `os.Error`, `os.read_file`, `os.eprint`, `time.now_ns` and `math.hypot`, and `pithy.mod`, are placeholders.
