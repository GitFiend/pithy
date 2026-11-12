# Pithy

Pithy is a small systems language that compiles to C. Every type is a value, parameters borrow, and mutation through a parameter is marked with `mut` at both the declaration and the call. The memory model is described in [Memory Semantics: Value Model for the C Backend](Memory%20Semantics%20Value%20Model%20for%20the%20C%20Backend.md).

The compiler is written in Rust. It covers the value core of that document and the first heap type, `Vec<T>`.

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
pithy run examples/tour.pithy
```

Compile to an executable:

```sh
pithy build examples/tour.pithy -o tour
./tour
```

Print the generated C without compiling it:

```sh
pithy emit-c examples/tour.pithy
```

| Option | Applies to | Effect |
| --- | --- | --- |
| `-o <path>` | `build` | Output path. The default is the source path without its extension. |
| `--sanitize` | `build`, `run` | Builds with AddressSanitizer and UndefinedBehaviorSanitizer. |

A program that traps prints `trap: <reason> at <file>:<line>` to standard error and exits with code 101. A compile error exits with code 1.

## The language so far

[`examples/tour.pithy`](examples/tour.pithy) shows most of this in one file, and each program in [`tests/cases`](tests/cases) exercises one area.

### Declarations

```
struct Point { x: f32, y: f32 }

enum Shape {
    Circle(Point, f32)
    Rect(Point, Point)
    Empty
}

fn area(s: Shape): f32 { ... }
```

- A program is one file. Declarations can appear in any order, and execution starts at `fn main()`.
- Function parameters and return types are always written. A function with no return type returns nothing.
- Statements end at the end of the line; `;` also works.

### Types

| Type | Notes |
| --- | --- |
| `i8` `i16` `i32` `i64` `u8` `u16` `u32` `u64` `usize` | Arithmetic traps on overflow. |
| `f32` `f64` | |
| `bool` | |
| `[T; N]` | Fixed array, stored inline. `xs.len` is its length; indexing is bounds-checked. |
| `Vec<T>` | Growable array on the heap. See [Vec](#vec). |
| Structs and enums | Nominal. A type cannot contain itself, except through a `Vec`. |

Conversions between numeric types are written with `as` and trap when the value does not fit: `300 as u8` traps.

### Variables

- `let x = value` declares a read-only variable.
- `var x = value` declares one that can be assigned to and mutably borrowed.
- An optional annotation gives the type: `let x: i64 = 5`.

Assignment copies. After `var b = a`, changing `b` leaves `a` as it was.

### Functions and borrowing

```
fn swap(mut a: f32, mut b: f32) { ... }

swap(mut p.x, mut p.y)      // accepted: distinct fields
swap(mut v[i], mut v[j])    // rejected: the elements may be the same
```

- A parameter is a read-only borrow unless declared `mut`.
- A `mut` argument must be marked `mut` at the call and must be a variable, field or element reachable from a `var` or a `mut` parameter.
- Two `mut` arguments of one call may not overlap.
- `x.f(a)` means `f(x, a)`. If the first parameter of `f` is `mut`, `x` is borrowed mutably without a marker.
- Arguments are evaluated left to right.

### Control flow

```
if n < 0 { ... } else if n == 0 { ... } else { ... }
while i < 10 { ... }
for i of 0..xs.len { ... }
for x of xs { ... }
for mut x of xs { ... }

match shape {
    Shape.Circle(_, r) => { ... }
    Shape.Rect(a, b) => { ... }
    _ => { ... }
}

let Shape.Circle(centre, r) = shape else { return 0 }
```

- `match` works on enums and must cover every variant or have a `_` arm. The matched value cannot be changed inside the arms.
- `let Pattern = value else { ... }` binds the payload when the value is that variant. Otherwise it runs the `else` block, which must end with `return`, `break` or `continue`. With `var` the bindings are mutable.
- `for x of xs` goes through a `Vec` or an array, with `x` a read-only copy of each element. The body cannot change `xs`.
- `for mut x of xs` makes `x` the element itself, so assigning to `x` changes `xs`. The body cannot use `xs` in any other way.
- `break` and `continue` work in `while` and `for`.

### Vec

```
var v: Vec<i32> = [1, 2, 3]
v.push(4)
v[0] = 10
print(v.len)                // 4

var w = v                   // shares v's buffer
w.push(5)                   // w gets its own buffer first; v still has 4 elements

let last = w.pop()          // Option<i32>
```

- A `[...]` literal is a fixed array unless the context requires a `Vec`, such as an annotation or a `Vec` parameter. An empty `[]` always needs a required type.
- `push(mut v, value)` appends, and `pop(mut v)` removes the last element and returns it as an `Option`. Both are usually written `v.push(x)` and `v.pop()`.
- `v[i]` reads or assigns an element and traps if `i` is out of bounds. `v.len` is the length.
- A `Vec` is a value. Copying one copies a pointer and adds to a reference count. The elements are copied only when one of the copies is changed while they still share a buffer.
- The last use of a variable moves its value instead of copying it. After `var d = c`, if `c` is not used again, `d` owns the buffer alone and changes it in place.
- Memory is freed when the last owner goes away: at the end of a variable's block, or when it is assigned a new value.

### Generics

```
struct Pair<A, B> { first: A, second: B }

fn unwrap_or<T>(o: Option<T>, fallback: T): T {
    let Option.Some(value) = o else { return fallback }
    return value
}

let found = Option.Some(5)                  // Option<i32>
let nothing: Option<i32> = Option.None      // the annotation supplies T
print(unwrap_or(nothing, 7))
```

- Structs, enums and functions can take type parameters. Each use is compiled as its own copy.
- Type arguments are never written at a call or constructor. They come from the arguments, read left to right, or from the type the context requires.
- There are no constraints yet, so a function can only copy, pass and return a value of type `T`.
- `Option<T>`, with variants `Some(T)` and `None`, is declared for every program.

### Type inference

Inference flows from the context into an expression and never from later code:

- A `let` or `var` without an annotation takes the type of its initializer.
- A numeric literal takes the type its context requires, such as a parameter type, a field type or the other operand. Without one, an integer literal is `i32` and a float literal is `f64`.
- A generic call or constructor uses the required type for any type parameter its arguments leave open.
- A `[...]` literal becomes a `Vec` when the required type is one.

### Built-ins

- `print(x)` prints a number or a bool followed by a newline.
- `push` and `pop` work on a `Vec`. A program cannot define functions with these names.

### Traps

| Trap | Cause |
| --- | --- |
| `integer overflow` | `+`, `-`, `*`, `/` or negation with a result outside the type's range |
| `division by zero` | Integer `/` or `%` by zero |
| `index out of bounds` | Indexing an array or `Vec` outside its length |
| `conversion out of range` | `as` on a value the target type cannot hold |
| `out of memory` | An allocation failed |

### Not implemented yet

- The other heap types: `String`, `Map`, `Rc`, `Shared`.
- Closures, modules, constraints on type parameters, `extern` and `unsafe`.
- `==` on structs, enums, arrays and `Vec`.
- Changing an enum's payload in place (`match mut`), `if` and `match` as expressions, bitwise operators.

## Tests

```sh
cargo test
```

The test runner compiles every program in `tests/cases`, builds the generated C with warnings as errors under AddressSanitizer and UndefinedBehaviorSanitizer, and runs it. A leak, a double free or a use of freed memory in a test program fails the run. Expectations are comments in each program:

| Comment | Meaning |
| --- | --- |
| `// expect: <text>` | The next line of standard output. |
| `// trap: <text>` | The program traps on this line with this message. |
| `// error: <text>` | Compilation fails with a diagnostic containing this text. |

A file with `// error:` comments must produce exactly those diagnostics and no others.

## Source layout

| File | Role |
| --- | --- |
| `src/lexer.rs` | Source text to tokens, including where statements end. |
| `src/parser.rs` | Tokens to the syntax tree in `src/ast.rs`. |
| `src/sema.rs` | Name resolution, type checking, the exclusivity check, and lowering to the IR in `src/ir.rs`. |
| `src/mono.rs` | One copy of each generic function per set of type arguments. |
| `src/own.rs` | Adds the reference-count retains and drops, and turns final uses into moves. |
| `src/cgen.rs` | IR to C. The runtime support is `src/runtime.h`. |
| `src/prelude.pithy` | Declarations compiled in front of every program. |
| `src/diag.rs` | Source positions and error rendering. |
| `src/main.rs` | The command line. |
