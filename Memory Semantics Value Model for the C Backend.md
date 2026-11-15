# Memory Semantics: Value Model for the C Backend

Nov 10, 2026 · @Toby

## Summary

Every type is a value, heap data is reference-counted and copy-on-write, and references last only for the duration of a call. Shared mutable state is confined to one explicit type. Syntax and type names in this doc are placeholders.

1. **Values everywhere.** Assigning, storing or returning a value copies it. Only `Shared<T>` has identity.
2. **Heap types are values too.** `Vec`, `String`, `Map` and `Rc` own a reference-counted buffer and copy it on write when it is shared.
3. **Parameters borrow.** Borrows are immutable by default. `mut` on the declaration and at the call site gives an in-place mutable borrow.
4. **References are second-class.** They cannot be returned, stored, or captured by a closure that escapes. There is no reference type to write.
5. **Exclusivity.** While a place is mutably borrowed, nothing else may access it. The compiler checks this at each call site.
6. **Shared mutable state is opt-in.** `Shared<T>` is the only aliasable mutable box. It is checked at runtime and is the only type that can form cycles.
7. **One reference count, non-atomic.** Threads are isolated and exchange values by copy or transfer.
8. **An unsafe corner for C.** Raw pointers and `extern` declarations live behind `unsafe`.

### Changes from the original plan

| Original plan | This design |
| --- | --- |
| Trap when a Vec resizes while an element is referenced | Static exclusivity check at call sites; no trap |
| Compiler check for this, maybe after v1 | In v1; second-class references make it a local check |
| Rc and Arc for heap ownership | One non-atomic count; `Rc` is copy-on-write; `Shared` for aliasable mutation |
| Vec with a copy-on-write backing buffer | Kept, and extended to `String`, `Map` and `Rc` |
| Second-class references | Kept; extended to closures and `for` loops |
| Borrow by default, optional mutable borrow | Kept |
| Move parameters, maybe later | Still later; purely an optimization in this design |

## Goals and non-goals

The design trades some peak performance for a small surface: one annotation (`mut`), no lifetimes, and no garbage collector.

**Goals**

- Memory safety outside `unsafe`: no use-after-free, no dangling references, no data races.
- A small surface. A user learns three ideas: values, `mut` borrows, and `Shared`.
- Predictable performance: contiguous data, deterministic destruction, no collector pauses.
- Direct C and GPU interop: plain structs and arrays with C layout.

**Non-goals**

- Zero overhead everywhere. Reference counts and uniqueness checks are accepted costs.
- First-class references, lifetimes, or views stored in structs.
- Shared-memory threading in v1.
- Non-copyable types in v1, apart from resource types held in `Shared`.

## Values and copying

A copy is a `memcpy` of the value plus one count increment per heap handle inside it. It never walks heap data, so copying a struct that holds a million-element `Vec` costs a few instructions.

- **Inline storage.** Primitives, structs, tuples, enums and fixed-size arrays are stored inline: in locals, in other structs, and in `Vec` elements.
- **Copy.** Assignment, storing into a field or collection, and capturing in an escaping closure all copy.
- **Drop.** When a value goes out of scope or is overwritten, each handle inside it is released. Destruction is deterministic.
- **Equality is structural.** There is no identity comparison except on `Shared`.
- **`const` is deep.** A `const` binding cannot be mutated through any path. `let` bindings are mutable places.
- **Recursive types need a box.** A struct that contains itself must do so through `Rc`.

### Last-use moves

When the source of a copy is never used again, the compiler transfers ownership instead of incrementing and decrementing. This is not observable in program results, but it matters for performance because it keeps buffers uniquely owned.

```ts
let a = [1, 2, 3]
let b = a          // a is used later: buffer shared, count = 2
b.push(4)          // b copies the buffer first; a is still [1, 2, 3]
print(a)

let c = makeList()
let d = c          // last use of c: moved, count stays 1
d.push(4)          // mutates in place
```

The language guarantees a move for the last use of a local and for temporaries. Users can rely on this to avoid buffer copies.

## Heap types

Every heap type is a handle to a reference-counted buffer and behaves as a value. Mutation happens in place when the count is 1 and copies the buffer first otherwise.

| Type | Holds | When mutated while shared |
| --- | --- | --- |
| `Vec<T>` | Growable contiguous array of `T` | Copies the buffer, then mutates |
| `Map<K, V>` | Hash table | Copies the table, then mutates |
| `String` | Immutable UTF-8 bytes | Not mutable; operations return new strings |
| `Rc<T>` | One boxed `T` | Copies the `T` into a new box, then mutates |
| `Slice<T>` | Read-only window onto a `Vec` or `String` buffer | Not mutable |

### Uniqueness checks

Each mutating primitive (`push`, index assignment, field assignment through `Rc`) checks that the count is 1. The optimizer hoists the check out of loops and merges adjacent checks when no copy of the value can happen in between.

### Rc is a copy-on-write box

`Rc<T>` behaves exactly like `T` stored out of line. Use it for recursive types, for cheap copies of large structs, and for sharing immutable data.

```ts
type Node = { value: i32, next: Rc<Node> | null }

let a = Rc.new({ value: 1, next: null })
let b = a          // count = 2
b.value = 2        // b gets its own box; a.value is still 1
```

Cycles cannot be built from copy-on-write types. Storing a handle to an object inside itself raises its count to 2, so the store copies the object first. No cycle collector or weak reference is needed for `Vec`, `Map` or `Rc`.

### Slices

A `Slice<T>` is a value holding a share of the buffer plus an offset and length. Slicing is O(1), and a slice can be stored and returned because it owns its share. The cost is that a small slice keeps the whole buffer alive. Slices are not needed for v1 and can ship later. `String` substrings work the same way.

## Shared mutable state

`Shared<T>` is the one type where two handles see each other's mutations. It is the escape hatch for graphs, UI trees, observers, caches, and state captured by stored callbacks.

```ts
let state = Shared.new({ count: 0 })
let alias = state      // same object, count = 2
alias.count += 1
print(state.count)     // 1
```

- **Identity.** Copying a `Shared` copies the handle, not the object. Equality on `Shared` compares identity.
- **Runtime borrow state.** Each box carries a reader count and a writer flag. Reading takes a read access and writing takes a write access, for the duration of the expression or call. A conflicting access traps.
- **Kept alive while borrowed.** The compiler retains the box for the duration of any borrow into it, so it cannot be freed mid-call.
- **Cycles are possible.** `Weak<T>` breaks them; upgrading a `Weak` returns the `Shared` or `null`. There is no cycle collector, so a cycle without a `Weak` leaks.
- **Resource types live here.** A type with a `drop` function (a file, a GPU texture) must be held in `Shared`. Its `drop` runs once, when the count reaches zero.

Mutable globals use the same runtime borrow state, so the language has one dynamic mechanism.

Where a graph can be expressed as indices into a `Vec`, prefer that. It stays in the statically checked part of the language and is friendlier to caches.

## References and parameter conventions

References are created only by the compiler, in three places: call arguments, `for` loops, and `match` arms. Users never write a reference type.

| Convention | Declaration | Call site | Callee may | Status |
| --- | --- | --- | --- | --- |
| Borrow | `x: T` | `f(a)` | Read | v1, default |
| Mutable borrow | `mut x: T` | `f(mut a)` | Read and write in place | v1 |
| Move | `own x: T` | `f(a)` at last use | Consume without a count increment | Later |

```ts
function scale(mut p: Point, k: f32) {
  p.x *= k
  p.y *= k
}

let pt = { x: 1, y: 2 }
scale(mut pt, 3)
scale(mut shapes[i].origin, 3)   // any place expression works
```

- **No returning or storing.** A function returns values. Storing a borrowed parameter into a struct or collection copies it.
- **`mut` arguments must be places.** A place is a `let` local, a field path, an index path, or a path through `Rc` or `Shared`.
- **The marker is required at the call site.** A reader can see every mutation of a local without opening the callee.
- **The ABI is the compiler's choice.** An immutable borrow of a small value is passed by copy, and of a large value by pointer. Exclusivity makes the two indistinguishable.
- **Returns are moves.** Returning a local transfers it to the caller with no copy.

Without `own`, a callee that stores its argument pays one increment, and the caller pays one decrement later. Deferring `own` costs only that.

## The exclusivity rule

While a place is mutably borrowed, no other access is allowed to that place, to anything inside it, or to anything containing it. Any number of immutable borrows may overlap.

This one rule replaces the trap on resize. Pushing while an element is borrowed, popping or clearing, reassigning the variable, and changing an enum's variant while its payload is borrowed are all the same compile error.

### The static check

At each call site the compiler computes a path for every borrowed argument: a root variable followed by field names and indices. Two paths overlap when one is a prefix of the other.

| Call | Result | Why |
| --- | --- | --- |
| `f(mut p.x, mut p.y)` | Accepted | Distinct fields are disjoint |
| `f(mut p, mut p.x)` | Rejected | `p.x` is inside `p` |
| `f(mut v[i], mut v[j])` | Rejected in v1 | The indices may be equal; use the built-in `swap` |
| `push(mut v, v[0])` | Accepted | `v[0]` is copied to a temporary before the borrow starts |
| `update(mut v, () => v.len)` | Rejected | The closure borrows `v` during the call |

- Two `mut` arguments with overlapping paths are an error.
- An immutable argument that overlaps a `mut` argument is copied to a temporary first. Rejecting it would also be sound; copying keeps `v.push(v[0])` legal at the cost of one copy.
- A non-escaping closure passed in the same call counts as borrowing everything it captures.
- Arguments that are not places, such as `v.len * 2`, are evaluated to temporaries before any borrow starts. Evaluation is left to right.

### Scoped borrows

`for` and `match` hold a borrow for the length of their body, checked the same way.

- `for x of v` borrows `v` immutably. The body cannot mutate `v`, so iterator invalidation is a compile error.
- `for mut x of v` borrows `v` mutably. The body changes elements through `x` and cannot touch `v` otherwise.
- `match` arm bindings borrow the scrutinee immutably. Assigning to the scrutinee inside the arm is rejected.

### What the static check cannot see

Two cases are checked at runtime instead, both with the borrow state described under Shared mutable state:

- Access through `Shared`, because two handles may name the same object.
- Mutable globals, because a callee can reach a global without it being an argument.

### Later extensions

- Local reference bindings that freeze their root variable for a lexical scope.
- Two mutable borrows into one `Vec` with a runtime check that the indices differ.
- `match mut` for in-place mutation of an enum payload.

## Closures

A closure captures by borrow when it cannot outlive the call it is passed to, and by copy otherwise.

|  | Non-escaping | Escaping |
| --- | --- | --- |
| Where it appears | A closure literal passed directly to a function-typed parameter | Bound to a variable, stored, returned, or passed to an `escaping` parameter |
| Captures | By borrow; may mutate captured `let` locals | By copy; captured values are read-only |
| Environment | On the caller's stack | Reference-counted heap box |
| Exclusivity | Its captures count as borrows at the call site | Nothing to check |

Function-typed parameters are non-escaping by default. The callee may call the closure or pass it on to another non-escaping parameter, but may not store or return it. Marking the parameter `escaping` lifts that restriction and switches callers to capture by copy.

```ts
let total = 0
items.forEach((x) => { total += x })          // borrows total for the call

let state = Shared.new({ count: 0 })
button.onClick(() => { state.count += 1 })    // copies the Shared handle
```

Assigning to a captured local inside an escaping closure is an error. This is the place users coming from TypeScript will hit first, so the diagnostic should name the fix: wrap the variable in `Shared`.

## Places and iteration

Built-in place expressions and a built-in `for` cover what returned references would otherwise be needed for.

### Place expressions

A place is a chain of these steps starting from a `let` local or a `mut` parameter:

- `.field` on a struct
- `[index]` on a `Vec` or fixed array, bounds-checked
- `[key]` on a `Map`; reading a missing key traps, and assignment inserts
- A step through `Rc`, which makes the box unique first
- A step through `Shared`, which takes a runtime access

A whole chain mutates in place. The compiler makes each copy-on-write buffer along the path unique, outermost first, then writes through a pointer.

```ts
world.entities[i].pos.x += 1
inventory["sword"].count -= 1
append(mut scene.layers[2].sprites, sprite)
```

### User-defined containers

A user type cannot hand out a reference to its interior in v1. It exposes an update function that takes a non-escaping closure with a `mut` parameter.

```ts
cache.update(key, (mut entry) => { entry.hits += 1 })
```

If this proves too limiting, the later fix is a projection declaration: a function that lends a place to its caller for one expression.

### Iteration

`for` is built in for `Vec`, `Map`, `String`, `Slice`, fixed arrays and ranges. User types iterate either by taking a closure (`each`) or by exposing a length and an index function that returns copies.

### Returning a view

A function that wants to return part of a collection returns a `Slice`, which owns a share of the buffer, or returns an index or key.

## Threads and reference counting

There is one reference count and it is non-atomic. Threads are isolated: no heap object is reachable from two threads at once.

- **Sending copies.** A value sent to another thread is deep-copied. A uniquely owned `Vec` of plain data is transferred without copying.
- **`Shared` stays home.** A type that contains `Shared` or `Weak` cannot be sent. This is a structural check by the compiler, with no user-visible trait.
- **Globals are per-thread.** Each thread has its own copy of every mutable global.
- **Static constants are immortal.** String literals and constant data live in static memory. Retain and release skip them, so any thread can read them.

This avoids two things: a split between `Rc` and `Arc`, and the sendability rules that split would drag into the type system. If shared-memory parallelism is needed later, the options are atomic counts for a sendable subset of types, or biased reference counting.

## C interop and GPU primitives

Value semantics already gives contiguous arrays of plain structs, which is most of what C and GPU APIs need. The rest is a short list of primitives.

| Feature | Form | Notes |
| --- | --- | --- |
| Sized numerics | `i8` to `i64`, `u8` to `u64`, `f32`, `f64`, `usize`, `bool` | `number` goes away or becomes an alias for `f64` |
| Fixed arrays | `[f32; 16]` | Inline value with no header |
| Struct layout | C layout in declaration order, with `@align(n)` and `@packed` | A `Vec<Vertex>` buffer can be uploaded as is |
| Foreign declarations | `extern function`, `extern type` | Opaque handle types for C objects |
| Raw pointers | `ptr<T>` | Dereference, arithmetic and casts only inside `unsafe` |
| Function pointers | Non-capturing functions | Closures cannot cross into C; state travels through a user-data pointer |
| C strings | Literals convert for free; other strings copy into a NUL-terminated temporary | `String` carries its length and has no terminator |

### Lending pointers to C

Passing a place to an `extern` pointer parameter lends its address for the duration of the call. A `Vec` lends its data pointer. Because the argument is borrowed, it cannot be resized or freed during the call, and no `unsafe` is needed.

```ts
extern function upload(data: ptr<Vertex>, count: usize)
extern function readback(mut out: ptr<u8>, size: usize)

upload(verts, verts.len)
readback(mut pixels, pixels.len)
```

### Pointers that outlive the call

Mapped GPU buffers, registered callbacks and asynchronous readbacks keep a pointer after the call returns. These need `unsafe`, and the program must keep the owner alive itself. The recommended pattern is a resource type in `Shared` that owns the buffer and whose `drop` unregisters it on the C side.

## Lowering to C

Each construct maps to plain C with no runtime beyond an allocator, a trap handler and the generated retain and release functions.

| Language construct | C output |
| --- | --- |
| Struct, enum, fixed array | `struct`, tagged `union`, array wrapped in a `struct` |
| Immutable borrow | By value when small, otherwise `const T *` |
| `mut` borrow | `T *restrict` |
| `Vec<T>` | One pointer to `{ count, len, cap, data[] }`; `NULL` when empty |
| `Rc<T>` | One pointer to `{ count, value }` |
| `Shared<T>` | One pointer to `{ count, weak_count, borrow_state, value }` |
| Copy | `memcpy` plus a generated `T_retain`; plain data skips the retain |
| Drop | A generated `T_release`; plain data skips it |
| Mutation of a copy-on-write type | `T_make_unique(&handle)`, then the write |
| Non-escaping closure | Function pointer plus a pointer to a stack struct of captured addresses |
| Escaping closure | Function pointer plus a reference-counted environment |
| Trap | Call to a `noreturn` handler with file and line |

```c
// function scale(mut p: Point, k: f32) { p.x *= k; p.y *= k }
static void scale(Point *restrict p, float k) {
    p->x *= k;
    p->y *= k;
}

// world.entities[i].pos.x += 1
Vec_Entity_make_unique(&world.entities);
bounds_check(i, world.entities->len, __FILE__, __LINE__);
world.entities->data[i].pos.x += 1;
```

### C hazards to pin down early

- **Evaluation order.** C leaves argument order unspecified. Emit explicit temporaries to get left-to-right evaluation.
- **Signed overflow.** It is undefined in C. Emit unsigned arithmetic or checked arithmetic, depending on the overflow policy.
- **Aliasing.** Emit `restrict` only on `mut` borrows, where exclusivity proves it. Compile with `-fno-strict-aliasing` if `unsafe` allows pointer casts.
- **Deep release.** Releasing a long `Rc` chain recurses once per node. Use an explicit worklist in the generated release function.
- **Sanitizers.** Run the compiler's test suite under ASan and UBSan from the first phase.

## Runtime traps

Safe code can trap in six ways. Apart from running out of memory, none of them depends on buffer capacity or allocation timing, so a program that traps does so on the same input every time.

| Trap | Cause |
| --- | --- |
| Index out of bounds | `v[i]` with `i` outside the length |
| Missing key | Reading `map[key]` for an absent key |
| Null unwrap | Asserting a `null` value is present |
| Borrow conflict | A write that overlaps any other access to a `Shared` or a mutable global |
| Division by zero | Integer division or remainder |
| Out of memory | Allocation failure |

Three things are deliberately not traps:

- A `Vec` resizing while an element is borrowed. This is a compile error.
- Use after free. It cannot be expressed outside `unsafe`.
- A leaked `Shared` cycle. It is a leak, documented, and fixed with `Weak`.

## Implementation phases

Each phase leaves a working, memory-safe compiler. The exclusivity check lands in phase 1, before any heap type exists, so every later feature is built on it.

1. **Value core.** Primitives, structs, enums and fixed arrays emitted as C. Borrow and `mut` parameters with the call-site overlap check. No heap.
2. **Copy-on-write heap types.** `Vec`, `String`, `Map` and `Rc`, with generated retain and release, uniqueness checks, place-expression lowering, and `for` with scoped borrows.
3. **Closures.** Non-escaping closures that capture by borrow, then escaping closures that capture by copy.
4. **Shared state.** `Shared`, `Weak`, the runtime borrow state, mutable globals, and resource types with `drop`.
5. **Interop.** `extern`, `ptr<T>`, `unsafe`, layout attributes, and lending pointers to C.
6. **Performance pass.** Guaranteed last-use moves, hoisted uniqueness checks, by-copy passing of small borrows, and `restrict`.
7. **Threads.** Isolated threads with send by copy or transfer.
8. **Later.** `own` parameters, `Slice`, local reference bindings, projections, `match mut`, and disjoint-index borrows.

Phase 6 changes no program's meaning, so it can move earlier if benchmarks demand it.

## Open questions

- [ ] **Shared-memory threads.** Does a job system for rendering or simulation need to share data across threads? If so, atomic counts for a sendable subset should be designed before phase 2 fixes the buffer header.
- [ ] **`Shared` access syntax.** Transparent field access (`state.count`) or an explicit step (`state.value.count`)? Transparent reads better; explicit shows where runtime checks happen.
- [ ] **Integer overflow.** Wrap or trap? Trapping adds a seventh trap and a branch per operation.
- [ ] **String mutability.** Strictly immutable with a builder type, or copy-on-write like `Vec`?
- [x] **Map iteration order.** Unspecified (decided Nov 15, 2026). The table is laid out for lookups, and insertion order would cost memory per entry.
- [ ] **Method syntax.** If `v.push(x)` exists, does the receiver need a `mut` marker, or is mutability taken from the declaration?
- [ ] **Names.** `Rc`, `Shared`, `Weak`, `own` and `escaping` are placeholders.
