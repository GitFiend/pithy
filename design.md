# Pithy — Design

Status: early draft. Sections marked **OPEN** are undecided.

## 1. Goal

A small systems language with Swift's memory model and almost none of Swift's
feature surface. It should feel like Swift in how values and heap objects behave,
compile to (or through) C, and interoperate with C cleanly.

Target size: comparable to Hare, Odin or early Zig. One person should be able to
write the compiler, and the spec should fit in tens of pages.

Roughly: **C + ARC refs + CoW collections + payload enums + monomorphized
generics + inout/borrow rules + defer + modules.**

### Non-goals

- Source compatibility with Swift.
- Objective-C interop.
- A heavy optimizer. The language design must make code fast without one.

### Prior art

- **Hylo** (formerly Val): mutable value semantics, no methods needed, very small.
- **Roc / Koka (Perceus)**: reference counting plus in-place mutation for uniquely
  owned values, matching CoW performance with little optimizer work.
- **Swift**: the memory model being borrowed; also its recent `borrowing` /
  `consuming` direction.

## 2. Memory model

### 2.1 Value types

- `struct`: copied on assignment, laid out like a C struct.
- `enum` with payloads (tagged unions).
- Built-in collections (`Array`, `String`, `Dict`) are values backed by a
  refcounted buffer, copied on write only if the buffer is not uniquely referenced.

### 2.2 Reference types

- `ref`: a heap-allocated struct with identity, managed by ARC. No inheritance.
  Declared as `ref Node { ... }`.

### 2.3 Parameter passing

- Default convention: **borrowed**. Passed without a retain, read-only.
- `inout`: exclusive mutable access. Replaces most uses of pointers.
- Retain only when a value is stored or returned.

### 2.4 Exclusivity

`inout` is only sound if two `inout` arguments cannot alias, e.g.
`swap(&a[i], &a[j])`.

- Variable paths: checked statically.
- Aliasing through `ref` fields: checked at **runtime**, trapping on conflict.
  The check is emitted only where static checking cannot prove exclusivity.

### 2.5 Reference counting

- **Non-atomic by default.** A type opts into atomic refcounting to be shared
  across threads, using a declaration attribute: `atomic ref Node { ... }`.
  Every instance of that type uses atomic retain/release.
- Cycles: both `weak` (zeroing, reads as `Optional`, needs a side table or weak
  count) and `unowned` (cheap, unsafe, no zeroing).

### 2.6 Runtime

A small runtime is required: refcount header, CoW helpers, and a weak side table
(or weak count in the header).

## 3. Type system

- Primitives: `i8`–`i64`, `u8`–`u64`, `isize`, `usize`, `f32`, `f64`, `bool`.
  No implicit numeric conversions; every conversion is explicit. Integer
  overflow traps in debug builds.
- `struct`, `enum`, `ref`.
- `Optional` is an ordinary enum with syntax sugar.
- Generics with protocol constraints, **monomorphized** only (one specialized copy
  per type). No witness tables, no runtime generics.
- No existentials (`any P`) and no associated types. Dynamic dispatch is written
  by hand as a struct of function pointers.

### 3.1 Protocols

A protocol is a named set of required free functions, written with `Self` as a
placeholder for the conforming type:

```
protocol Hashable {
    func hash(self: Self) -> u64
    func eq(a: Self, b: Self) -> bool
}
```

- **Conformance is structural.** A type satisfies a protocol if every required
  function exists, found in the type's module or the protocol's module. There is
  no conformance declaration. Searching only those two modules keeps conformance
  coherent: an unrelated third module cannot make a type conform.
- **Protocols can take type parameters**, which replace associated types for
  the cases that matter, such as iteration:

  ```
  protocol Iterator<T> {
      func next(it: inout Self) -> T?
  }
  ```

  `for x in c` works on any `c` that conforms to `Iterator<T>` (or provides an
  iterator, **OPEN**: an `Iterable<T>` protocol vs. iterating the value
  directly).
- **Constraints are written inline only**: `func max<T: Comparable>(a: T, b: T) -> T`.
  Multiple constraints are written `T: Eq + Hash`. There are no `where` clauses.

### 3.2 Automatic equality and hashing

A struct or enum whose fields and payloads are all `Eq` / `Hash` automatically
gets field-wise `eq` / `hash`. A hand-written function for that type in its
module replaces the generated one.

**OPEN**: whether `Comparable` (lexicographic, field order) and a debug-print
protocol are generated the same way.

### 3.3 Type inference

Local, bidirectional inference. No overloading on return type. This keeps type
checking linear and avoids Swift's exponential cases.

## 4. Functions and name lookup

- Free functions only. No methods.
- Functions are referred to by module-qualified names (`array.append(&list, x)`).
- **Uniform Function Call Syntax**: `x.f(a, b)` is sugar for `f(x, a, b)`.
  - `f` is looked up first in the module that defines the type of `x`, then in
    local scope and imports.
  - If the first parameter is `inout`, `x.f(...)` implicitly passes `&x`. This is
    allowed only when `x` is a `var`.
  - Within one module, functions may be overloaded on the **first parameter's
    type only** (so one module can define `append` for both `Array` and `Dict`).
    No other overloading.
  - If `x.f` could name both a field and a UFCS function, it is a **compile
    error**. Ambiguity is never resolved silently.
  - In generic code, `x.f()` on a constrained `T` resolves through the protocol
    constraint; monomorphization picks the concrete function.
- **No argument labels.** Arguments are positional, as in C.
- Closures: **non-escaping only in v1**. They can be passed as borrowed
  parameters (e.g. `map`, sort comparators) but never stored or returned, so
  they need no heap allocation or capture-lifetime rules. Escaping closures may
  come later.

## 5. Control flow

- `if`, `while`, `for x in collection` / `for i in 0..<n` (via a small
  iterator protocol), exhaustive `switch` with pattern matching
  on enums.
- `defer`.
- Error handling: functions return `Result<T, E>` (an ordinary enum). `try expr`
  unwraps a success or returns the error from the enclosing function early.
  **OPEN**: whether this merges with or extends into a Swift-style `guard`
  (`guard let x = expr else { ... }`) for early exit on `Optional`/`Result`.

## 6. Modules and visibility

- Modules as the unit of namespacing and compilation.
- Visibility: `pub` or private. Nothing else.

## 7. C interop

Types fall into two groups:

- **Trivial types**: primitives, raw pointers, and structs containing only those.
  They map 1:1 to C and can be memcpy'd.
- **Managed types**: anything containing a `ref`, `Array` or `String`. C sees
  these as opaque, or through generated retain/release/copy helpers.

Also:

- `UnsafePtr<T>` as an explicit raw pointer type.
- A scoped way to borrow a raw pointer into an `Array`'s buffer for a C call.
- C functions are declared manually with `extern`, e.g.
  `extern func puts(s: UnsafePtr<u8>) -> i32`. A binding generator may come
  later; the compiler does not parse C headers.
- **OPEN**: whether and how Pithy functions are exported to C.

## 8. Strings

`String` is a UTF-8 byte buffer. No grapheme-cluster semantics in the core type.

## 9. Concurrency

No async/await, actors or `Sendable`. Use C threads. Interaction with refcount
atomicity: see 2.5.

## 10. Compilation

The compiler emits **C source**, which is then compiled with a system C compiler.

## 11. Explicitly cut from Swift

- Methods, extensions, protocol extensions, default implementations.
- Inheritance, `override`, `final`, `super`.
- The initializer system (two-phase, designated/convenience/required/failable).
  Replaced by struct literals and plain functions returning values.
- Computed properties, property observers, property wrappers, result builders,
  subscripts, key paths.
- Existentials and associated types.
- Custom operators.
- async/await, actors, `Sendable`.
- Grapheme-cluster strings.
- Fine-grained access control.

## 12. Decision log

| # | Decision | Choice | Notes |
|---|----------|--------|-------|
| 1 | Default parameter convention | Borrowed | `inout` for mutation; retain only on store/return |
| 2 | Refcount atomicity | Non-atomic, opt-in atomic | |
| 3 | Cycle breaking | `weak` and `unowned` | |
| 4 | Backend | Emit C | |
| 5 | Name lookup | Module-qualified + UFCS | First-param overloading within a module only |
| 6 | UFCS with `inout` receiver | Implicit `&`, `var` receivers only | |
| 7 | Error handling | `Result` + `try` | May merge with `guard`; see §5 |
| 8 | Closures in v1 | Non-escaping only | |
| 9 | Heap type keyword | `ref` | |
| 10 | Field/UFCS name collision | Compile error | |
| 11 | Argument labels | None | |
| 12 | C import | Manual `extern` declarations | |
| 13 | Exclusivity through `ref` fields | Runtime trap | Only where static check can't prove it |
| 14 | Atomic RC opt-in | `atomic ref` declaration attribute | |
| 15 | Numeric conversions | Explicit only | Overflow traps in debug |
| 16 | Loops | `for`-`in` + `while` | |
| 17 | Protocol conformance | Structural | Functions looked up in the type's module or the protocol's module |
| 18 | Element types for iteration | Generic protocols (`Iterator<T>`) | Replaces associated types |
| 19 | Eq/Hash for structs and enums | Generated automatically | Hand-written version replaces it |
| 20 | Constraint syntax | Inline only, `T: A + B` | No `where` |
