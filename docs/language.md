# The Pithy language

Pithy is a small application language that compiles to C. Every type is a value, data stays contiguous, parameters borrow, and mutation through a parameter is marked with `mut` at both the declaration and the call.

This is the guide to the language; `pithy doc quick` is a short reference to it. `pithy doc language` prints it, followed by a tour of the language in one program. The declarations of the standard library are printed by `pithy doc prelude`, `pithy doc vec` and so on; `pithy doc` lists them. Where they differ from this guide, they are right.

`pithy run <file | dir>` compiles and runs a program, `pithy build` writes an executable, `pithy test` runs [tests](#tests), `pithy check` reports the compile errors of every package in a directory and below it, test files included, without building, and `pithy fmt` formats source files in place, breaking lines of code longer than 100 columns. Given no file or directory, each works on the current directory. A build is quick to make and can be debugged at the Pithy source; `pithy build --release` makes one that runs fast, and `--fast` one in between, for working on a program that needs speed. `pithy --help` lists the options.

## Declarations

```
struct Point { x: f32, y: f32 }

enum Shape {
  Circle(Point, f32)
  Rect(Point, Point)
  Empty
}

fn area(s: Shape): f32 { ... }

const MAX_SHAPES = 64
var frames: i64 = 0
```

- A program is a file or a directory of files; see [Packages](#packages). Declarations can appear in any order, and execution starts at `fn main()`.
- Function parameters and return types are always written. A function with no return type returns nothing; its `return` takes no value, or a call that returns nothing, as in `return print("done")`.
- A function or closure gives its value with `return`. Its last line is not its value, as it is for a branch of an `if` or a `match`.
- A `const` is a [constant](#constants), and a `var` outside any function is a [global](#globals).
- Statements end at the end of the line; `;` also works.

## Types

| Type | Notes |
| --- | --- |
| `i8` `i16` `i32` `i64` `u8` `u16` `u32` `u64` `usize` | Arithmetic traps on overflow. `i64` is the everyday integer: an integer literal with no other type, and every `.len`, is one. |
| `f32` `f64` | |
| `bool` | |
| `()` | The unit type, whose one value is also written `()`. It is what a `Result[(), E]` holds when there is nothing to give back. |
| `[T; N]` | Fixed array, stored inline. `N` is a literal or a [constant](#constants) expression. A `[...]` literal is one only when its type says so, as in `let a: [u8; 4] = [1, 2, 3, 4]`. `xs.len` is its length; indexing takes any integer type and is bounds-checked. |
| `Vec[T]` | Growable array on the heap. See [Vec](#vec). |
| `String` | UTF-8 text on the heap. See [String](#string). |
| `Map[K, V]` | Hash table on the heap. See [Map](#map). |
| `Shared[T]` `Weak[T]` | One `T` that every copy of the handle reaches. See [Shared](#shared). |
| `fn(A, mut B): R` | A function value. See [Closures](#closures). |
| Structs and enums | Nominal. A type can contain itself; see [Recursive types](#recursive-types). |

Type parameters and arguments are written in square brackets: `fn first[T](v: Vec[T]): Option[T]`.

Conversions between numeric types are written with `as` and trap when the value does not fit: `300 as u8` traps, and so does a float that is out of an integer type's range or is `NaN`. A float becomes an integer by dropping its fraction, so `2.7 as i32` is `2`. Between `f32` and `f64`, `as` rounds to the nearest value and never traps, as float arithmetic does not: a value too large for an `f32` becomes infinite. `as` binds looser than a method call or an index, so the result of one is used in parentheses: `(n as u8).str()`. `as` converts only numbers and pointers (see [Calling C](#calling-c)); a `String` and its bytes convert with functions, `s.bytes()` and `b.utf8()`.

## Variables

- `let x = value` declares a read-only variable.
- `var x = value` declares one that can be assigned to and mutably borrowed.
- An optional annotation gives the type: `let x: i64 = 5`.
- `let _ = value` evaluates the value and releases it at once, binding nothing, as in `let _ = try check(x)`. It can be written any number of times in a scope, and `_` is never a variable.

Assignment copies. After `var b = a`, changing `b` leaves `a` as it was.

## Constants

```
const WIDTH = 16
const HEIGHT = WIDTH * 2
const CELLS = WIDTH * HEIGHT
const GRAVITY: f32 = 9.81
const DEBUG = false

struct Grid { cells: [u8; CELLS] }

let row = [0; WIDTH]

struct Color { r: u8, g: u8, b: u8 }

const WHITE = Color { r: 255, g: 255, b: 255 }
const DIM = Color { r: WHITE.r / 2, g: 0, b: 0 }
const SAVE_FILE = NAME + ".save"
const NAME = "drift"
const LEVELS: [i64; 3] = [1, 2, 4]
const KEYWORDS = ["fn", "let", "var"]
const FIRST_KEYWORD = KEYWORDS[0]
```

- A `const` is declared outside any function and is worked out when the program is compiled. Using one costs the same as writing its value.
- It is an integer, a float, a `bool` or a `String`, or a struct, an enum, a fixed array or a `Vec` made of these. Its type is that of its value, as for `let`, so `WIDTH` above is an `i64`; an annotation gives another.
- Its value can use numbers, `true` and `false`, strings, other constants and their fields, elements and `.len`, operators, `as`, and literals of structs, enum variants, fixed arrays and `Vec`s. It cannot call a function or use a variable, except `c.null()`, the null pointer, for a `ptr` or an `extern fn` (see [Calling C](#calling-c)). A type that holds a `Map`, a `Shared` or a function, or that contains itself, cannot be a constant's.
- A use of a constant that is not a number or a `bool` builds its value there, from literals, as writing it out would. A `String` constant is read from static memory as a string literal is, and copied only when it is stored or changed.
- A constant that holds a `Vec`, such as a table of ranges or a list of names, is built once, the first time the program uses it, and every use shares it, so a use allocates nothing. A copy can be changed like any other value; it gets its own buffer first, and the constant stays as it was.
- A `String` constant can be a pattern, as its text: `QUIT => return`.
- Constants can use each other in any order. One that is defined in terms of itself is an error.
- What would trap in a running program is a compile error in a constant: overflow, division by zero, an index out of bounds, and a conversion that does not fit. A float constant must be finite.
- A constant can be used wherever a value can, including the first value of a [global](#globals). It is also the one name that can appear in the length of a fixed array, in a type such as `[u8; CELLS]` and in a literal such as `let row: [u8; WIDTH] = [0; WIDTH]`. A length can be any integer type.
- A local variable of the same name hides a constant. A constant cannot have the name of a function or a global.

### Field defaults

```
struct Window {
  title: String = "untitled"
  width: i64 = 800
  height: i64 = 600
  scale: f32
}

let w = Window { scale: 2.0 }   // "untitled", 800 by 600
let tall = Window { height: 1200, scale: 1.0 }
```

- A field can have a default, written `= value` after its type. A literal that leaves the field out gives it that value; a field without one must be given.
- A default is a [constant](#constants) of the field's type, worked out when the program is compiled, in the package that declares the struct, so it can use that package's constants even if they are not `pub`. A literal builds it as a use of a constant does, so it runs no code that is not written there.
- A struct whose fields all have defaults is written `Window {}`. A field can be another struct whose fields have defaults, with that as its own: `label: Text = Text {}`.
- A field of a `@union` struct cannot have one, nor can a field whose type is or holds a type parameter.

## Functions and borrowing

```
fn swap(mut a: f32, mut b: f32) { ... }

swap(mut p.x, mut p.y)      // accepted: distinct fields
swap(mut v[i], mut v[j])    // rejected: the elements may be the same
```

- A parameter is a read-only borrow unless declared `mut`.
- A `mut` argument must be marked `mut` at the call and must be a variable, field or element reachable from a `var` or a `mut` parameter.
- Two `mut` arguments of one call may not overlap. Places in a `Map` overlap when one of them has a fallback, `m[k else d]`, since adding the key moves the other values.
- `x.f(a)` means `f(x, a)`, and both find the same `f`; see [Packages](#packages). If the first parameter of `f` is `mut`, `x` is borrowed mutably without a marker.
- Arguments are evaluated left to right. An argument cannot change what the call has already read for an earlier one, or for the value it is called on: in `g.marks.get(g.mark(id))`, where `mark` pushes onto `g.marks`, `get` would use the list from before the push, so it is an error, and the fix is `let at = g.mark(id)` first. A number or a `bool` read earlier is just that value, so `f(p.at, p.next())` is allowed, and so is a `Shared` or another handle, whose copy reaches the same thing. The compiler cannot see a change to a global, or through a `Shared`: there the call uses the value from before.

## Operators

| Operators | Work on | Notes |
| --- | --- | --- |
| `*` `/` `%` `+` `-` | Numbers; `+` also joins strings; any struct or enum with the function the operator calls | Integer overflow and division by zero trap. See [Arithmetic on your own types](#arithmetic-on-your-own-types). |
| `+%` `-%` `*%` | Integers | Wrap around instead of trapping: `250 as u8 +% 10` is `4`. |
| `&` `\|` `^` `<<` `>>` | Integers | `>>` keeps the sign of a signed integer. A shift by less than 0 or by the number of bits or more traps, or is a compile error when the amount is a constant. |
| `!` | `bool` and integers | Flips every bit of an integer. |
| `==` `!=` `<` `<=` `>` `>=` | | `==` and `!=` work on any type with `eq`, and `<` `<=` `>` `>=` on numbers and any type with `compare`; see [Equality and hashing](#equality-and-hashing) and [Ordering](#ordering). Comparisons do not chain. |
| `&&` `\|\|` | `bool` | The right side runs only if the left side does not decide. |

- Integer `/` and `%` round toward zero, as in C: `-7 / 2` is `-3` and `-7 % 3` is `-1`.
- Both operands have the same type, and so does the result, apart from a comparison's `bool`. Shifts are no exception: `x << n` needs `n` to have the type of `x`. Arithmetic on a struct or an enum is the exception, below.
- Precedence is as in Go, from tightest: `*` `/` `%` `*%` `&` `<<` `>>`, then `+` `-` `+%` `-%` `\|` `^`, then comparisons, then `&&`, then `\|\|`. So `flags & MASK == 0` needs no parentheses.
- Each has an assignment form, such as `+=`, `+%=`, `\|=` and `>>=`.
- Integers can be written in decimal, hexadecimal (`0xFF`) or binary (`0b1010`), with `_` between digits.
- A character literal such as `'a'` is one ASCII byte, written as an integer literal: it takes the integer type its context requires, and is a `u8` otherwise, so `b == ' '` works on the bytes of a `String`. The escapes are `\n`, `\t`, `\r`, `\0`, `\\`, `\'`, and `\x` with two hex digits up to `\x7f`, such as `'\x1b'` for ESC.

### Arithmetic on your own types

```
struct Vec2 { x: f32, y: f32 }

fn op_add(a: Vec2, b: Vec2): Vec2 { return Vec2 { x: a.x + b.x, y: a.y + b.y } }
fn op_mul(v: Vec2, k: f32): Vec2 { return Vec2 { x: v.x * k, y: v.y * k } }
fn op_neg(v: Vec2): Vec2 { return Vec2 { x: -v.x, y: -v.y } }

var p = Vec2 { x: 1, y: 2 }
p += -p * 2 + Vec2 { x: 0, y: 1 }   // op_add(p, op_add(op_mul(op_neg(p), 2), ...))
```

- On a struct, an enum or a type parameter, `a + b`, `a - b`, `a * b`, `a / b` and `a % b` mean `op_add(a, b)`, `op_sub(a, b)`, `op_mul(a, b)`, `op_div(a, b)` and `op_rem(a, b)`, and `-a` means `op_neg(a)`. The function is one the [compiler calls](#packages): it is found in the package of the type of `a`, from every package, and is not written `pub`. A function named `add` is an ordinary function.
- The function takes the operands, neither `mut`, and returns a value. Its second parameter gives the right side its type, and its return type is the result's, so `v * 2` passes an `f32` when `op_mul` takes one, and an `op_div` of two amounts can return a number. A type can have several, told apart by the right side, as `Vec2 * f32` and `Vec2 * Vec2`; see [Sharing a name](#sharing-a-name).
- The left side picks the function, so `2.0 * v` is an error: write `v * 2.0`.
- `a += b` is `a = op_add(a, b)`, and so on, and the function must return the type of `a`.
- A type parameter has the operator when one of its bounds requires the function, as in `trait Add { fn op_add(a: Self, b: Self): Self }`. The numbers have their arithmetic built in and no such functions, so they do not meet that bound.
- The operator runs the program's code, so a constant cannot use it, and neither can a global's first value.
- The wrapping and bitwise operators and `!` work on numbers only.

## Control flow

```
if n < 0 { ... } else if n == 0 { ... } else { ... }
while i < 10 { ... }
for i in 0..xs.len { ... }
for x in xs { ... }
for mut x in xs { ... }
for i, x in xs { ... }
for key, value in map { ... }
for m in movers.each() { ... }

match shape {
  Shape.Circle(_, r) => { ... }
  Shape.Rect(a, b) => { ... }
  _ => { ... }
}

match mut shape {
  Shape.Circle(_, r) => r *= 2
  _ => shape = Shape.Empty
}

match command {
  "quit" | "exit" => return
  "help" => print(usage())
  _ => { ... }
}

match token {
  Option.Some(Token.Op('+' | '-')) => { ... }
  Option.Some(Token.Num(n)) if n < 0 => { ... }
  Option.Some(_) => { ... }
  Option.None => { ... }
}

let Shape.Circle(centre, r) = shape else { return 0 }
```

- An arm of a `match` is a block, or one statement on the same line: an expression, an assignment, `return`, `break` or `continue`. A declaration needs braces.
- A pattern is one of these:
  - `_`, which matches anything.
  - A variant with a pattern for each value it holds, such as `Shape.Circle(_, r)` or `Option.Some(Token.Num(0))`. Inside its parentheses, a name binds the value there. A name that a constant has is an error there, so that a pattern never means two things; compare with a constant in a guard instead.
  - A literal, `42`, `-1`, `'a'`, `"quit"`, `true` or `false`, for an integer, a `bool` or a `String`. Floats cannot be matched, since `NaN` equals nothing.
  - A constant's name, alone at the top of an arm: `LIMIT => ...`. It is never a new variable, as it would be in Rust, so `other => ...` is an error that points to `_`.
  - Patterns with `|` between them, which match when any of them does: `'+' | '-'`, `Token.End | Token.Op(')')`. They cannot bind names; give each its own arm. A long list can go on to the next line, before or after a `|`.
- An arm can have a guard, `pattern if condition =>`, and is taken only if the condition holds. The guard sees the names the pattern binds, and cannot change the matched value.
- The arms are tried in order, and the first that matches is taken. Together they must cover every value, which the compiler checks, naming a value they miss, such as `` `Option.Some(false)` ``. An arm with a guard counts as covering nothing. An arm, or one side of a `|`, that can match nothing the arms before it do not is an error.
- The names a `match` binds are read-only copies, so an arm can change the matched value, or anything it is part of, and its names keep the values they were bound with: `match g.phase { Phase.Playing(level) => finish(mut g, level) ... }`.
- `match mut` makes each name the value itself, so assigning to it changes the matched value, which must be reachable from a `var` or a `mut` parameter. An arm that names a value cannot use the matched value in any other way. An arm that names none can, for example to assign a different variant.
- `let Pattern = value else { ... }` binds the names in the pattern when the value matches it, such as `let Option.Some(Token.Name(name)) = t else { return }`. Otherwise it runs the `else` block, which must [leave](#leaving). The names are read-only copies. There is no `var Pattern = value else`: to change the value itself, use `if mut`, and to change a copy, put it in a `var` of its own, `var q = p`.
- `if let Pattern = value { ... }` runs its block when the value matches the pattern, with the names it binds, and otherwise goes on, or runs the `else`. It is `let ... else` turned round, for when a value that does not match is not a reason to leave: `if let Option.Some(n) = s.parse_int() { total += n }`. The names are bound only in that block, as copies, as `let ... else` binds them, so the matched value can still change there. It chains like any `if`: `if let Shape.Circle(r) = s { ... } else if let Shape.Rect(w, h) = s { ... } else { ... }`, and with an `else` it can be used as a value. There is no `while let`: write `while true { let Pattern = value else { break } ... }`.
- `if mut Pattern = value { ... }` is to `if let` what `match mut` is to `match`: each name is the value itself, so `if mut Option.Some(p) = g.player { p.hp -= 1 }` changes `g`. The same rules apply: the value must be reachable from a `var` or a `mut` parameter, and while the names are in scope it cannot be used in any other way. There is no `if var`; to change a copy, write `var p = p` in the block.
- An `if` with an `else`, and a `match`, can be used as a value. The last line of the branch that runs is the value, and a branch can instead [leave](#leaving):

  ```
  let label = if n < 10 { "small" } else { "large" }
  return match shape {
      Shape.Circle(_, r) => 3.14 * r * r
      Shape.Rect(a, b) => {
          let w = b.x - a.x
          w * (b.y - a.y)
      }
  }
  ```
- `for i in a..b` counts from `a` up to `b`, leaving `b` out, and runs no times when `b <= a`. There is no `..=`. `for i in r` does the same with a range in a variable; see [Ranges](#ranges).
- `for x in xs` goes through a `Vec`, an array or the bytes of a `String`, with `x` a read-only copy of each element. The body cannot change `xs`. A `[...]` written there, as in `for corner in [a, b, c, d]`, is a fixed array, so the loop allocates nothing.
- `for mut x in xs` makes `x` the element itself, so assigning to `x` changes `xs`. The body cannot use `xs` in any other way. To read other elements while changing each one, loop over the indices, `for i in 0..xs.len`, and change `xs[i]`; copying `xs` before the loop would copy every element when the loop first changes one.
- `for i, x in xs` gives each element with its index, an `i64` counting from 0, so the body need not write `xs[i]`. `for i, mut x in xs` lends the element as `for mut` does; the index cannot be `mut`. Either name can be `_`. There is no form with two names for a range, which already gives the number.
- `for key, value in map` goes through a `Map`; see [Map](#map).
- `for x in c.f(a)` goes through a type of the program's own, by calling a function of it; see [Loops over your own types](#loops-over-your-own-types).
- `break` and `continue` work in `while` and `for`.
- A `{ ... }` block can stand alone as a statement. The variables declared in it end at its `}`, so a value is released there, and a `Shared` handle's `drop` can run there rather than at the end of the function.

### Loops over your own types

A type that holds elements gives a loop a function that calls the loop's body for each in them:

```
struct Slots[T] { slots: Vec[Option[T]] }

pub fn each[T](s: Slots[T], body: fn(T): bool) {
  for slot in s.slots {
    if let Option.Some(v) = slot {
      if !body(v) { return }
    }
  }
}

for m in movers.each() {
  if m.hp == 0 { break }
  print(m.name)
}
```

- `for x in c.f(a) { ... }` calls `f(c, a, body)`, when `f` takes one more argument than the loop gives it, a function that returns `bool`. `body` is the loop's body as a closure, which `f` calls for each element and which returns `false` once the loop has ended, so `f` should stop: it writes `if !body(x) { return }` where it gives an element. Otherwise `c.f(a)` is an ordinary call, and the loop goes through the collection it returns, as `for b in s.bytes()` does.
- `break` in the body returns `false`, and `continue` and the end of the body return `true`. `return` returns from the function the loop is written in, as in any other loop: the body keeps the value and returns `false`, and the function returns it after `f` does. `try` does the same.
- A function that calls the body again after it returned `false` traps.
- The loop's variables are the parameters of the body's type. `for id, m in movers.each_id()` takes a `fn(Id, Mover): bool`, either name can be `_`, and `for mut m in movers.each_mut()` takes a `fn(mut Mover): bool`, whose function lends each element, as `f(mut x)`, to be changed.
- The body cannot change the collection, as in a loop over a `Vec`, and with `for mut` it cannot use it in any other way. It can change the variables around it, as code in a built-in loop can.
- The loop names its function, so a type can have several: `each`, `each_id`, `each_mut`, or a tree's `within(view)`. The function can be any shape: a tree's goes through itself with recursion, passing the body down, and stops when a call returns `false`.
- The body is lent to `f` for the call, so `f`'s parameter for it cannot be `escaping`.

### Leaving

A line *leaves* when control never goes on to the line after it:

- `return`, and `break` or `continue` inside a loop;
- a call of a function whose return type is `never`, such as `os.exit`;
- `assert(false)`, which always traps;
- `while true` with no `break` in its body;
- an `if` with an `else`, or a `match`, whose every branch leaves;
- a `{ ... }` or `unsafe { ... }` block whose last line leaves.

A function that returns a value needs no `return` after a line that leaves, and a branch that leaves gives no value:

```
fn fail(msg: String): never {
  os.eprint(msg)
  os.exit(1)
}

fn first(v: Vec[i64]): i64 {
  let Option.Some(x) = at(v, 0) else { fail("empty") }
  return x
}

fn parity(n: i64): String {
  return match n % 2 {
    0 => "even"
    1 | -1 => "odd"
    _ => assert(false)
  }
}
```

- A line after one that leaves compiles, and never runs. It is not an error, so that code can be tried out while it is being written.
- `never` is written only as the return type of a named function. Such a function cannot `return`, and its body must leave before its end, by calling another `never` function or with a loop that has no way out. A closure in it may return. A value cannot have the type `never`, and neither can a function type, a parameter or a field.
- Only `assert(false)` itself leaves, written with the literal `false`: a condition that is false whenever it runs does not count.

## Vec

```
var v = [1, 2, 3]
v.push(4)
v[0] = 10
print(v.len)                // 4

var w = v                   // shares v's buffer
w.push(5)                   // w gets its own buffer first; v still has 4 elements

let last = w.pop()          // Option[i64]
```

- A `[...]` or `[x; n]` literal is a `Vec` unless the context requires a fixed array, such as an annotation, a field or a parameter of that type. An empty `[]` always needs a required type.
- In a `[x; n]` that is a `Vec`, `n` can be any integer worked out when the program runs, as in `[-1; cells.len]`. A negative one traps, as `n as usize` would. A fixed array's length is a [constant](#constants).
- A `Vec`'s functions are in the standard library's package `vec`, which `pithy doc vec` prints. A call finds them through the type, with no import: `v.push(x)`, or `push(mut v, x)`. With `import "vec"`, a file can also write `vec.push(mut v, x)`; see [Packages](#packages).
- `v.push(x)` appends, `v.append(w)` appends the elements of another `Vec`, `v.overwrite(at, w)` copies them over the elements from index `at` on, and `v.pop()` removes the last element and returns it as an `Option`. `append` and `overwrite` copy a `Vec` of plain data, such as the bytes of an image, as one block of memory; `v.overwrite(at, w[start..end])` copies part of one `Vec` into another, and `v.append(w[start..])` adds part of one to the end.
- `vec` also has `v.insert(i, x)`, `v.remove(i)`, which returns the element, `v.swap(i, j)`, which exchanges two elements, `v.reverse()`, and `v.sort()`, which needs [`compare`](#ordering) for the elements, and `v.sort_by(order)`, which takes a function such as `fn(a, b) { return b.compare(a) }`. Both keep equal elements in order. For an element type with `eq`, `v.find(x)` gives the first index as an `Option`, and `v.contains(x)` says whether there is one. `v.any(f)` says whether `f` returns `true` for at least one element, and `v.all(f)` whether it does for every one; both stop at the first element that decides it, and for an empty `Vec` are `false` and `true`. `v.map(f)` gives a new `Vec` of what `f` returns for each element, in order. `v.filter(keep)` gives a new `Vec` of the elements for which `keep` returns `true`, and `v.retain(keep)` removes the others from `v` in place; both keep the order. `v.truncate(n)` keeps the first `n` elements, changing nothing when there are no more, and `v.clear()` drops them all; both keep the room for later `push`es. `v.reserve(n)` makes room for `n` more elements in one allocation, so that as many `push`es allocate nothing, without changing `v`; `s.reserve(n)` does the same for the bytes of a `String`.
- `v[i]` reads or assigns an element and traps if `i` is out of bounds. `v.len` is the length.
- `v[a..b]` is the part of `v` from index `a` up to `b`, `v[a..]` the part from `a` to the end, and `v[..b]` the part before `b`. Either end traps if it is out of bounds or `a` is past `b`. It works on a `Vec`, a `String` and a fixed array, and gives a `Vec` or a `String`. See [Parts](#parts).
- A `Vec` is a value. Copying one copies a pointer and adds to a reference count. The elements are copied only when one of the copies is changed while they still share a buffer.
- The last use of a variable moves its value instead of copying it. After `var d = c`, if `c` is not used again, `d` owns the buffer alone and changes it in place.
- Memory is freed when the last owner goes away: at the end of a variable's block, or when it is assigned a new value.

## Parts

```
fn total(v: Vec[i64]): i64 { ... }

let v = [1, 2, 3, 4, 5]
print(total(v[1..3]))          // 5: the elements at 1 and 2, not copied
for x in v[3..] { print(x) }   // 4, 5
print(v[..2].len)              // 2
var w = v[1..]                 // to be changed: a new Vec [2, 3, 4, 5]
let line = "  key = value"
print(line[2..5])              // key
print(total([7, 8]))           // a [...] for a `Vec` parameter: no `Vec` made
```

- `v[a..b]` takes the elements of a `Vec`, a `String` or a fixed array from index `a` up to `b`, leaving out `b`. `v[a..]` goes to the end and `v[..b]` starts at 0. The ends can be any integer type. A part of a `String` is a `String`; of a `Vec` or a fixed array, a `Vec`.
- Making a part checks its ends: it traps when `a` is past `b` or `b` is past the end, and on a `String`, when either end falls inside a character, so a part of a `String` is always valid text.
- **A part read where it is written costs nothing.** As an argument for a parameter that is not `mut`, including the receiver of a method call (`line[1..].trim()`, `pixels.append(all[start..end])`), as the collection of a `for`, as a `Map` key (`counts[line[a..b] else 0] += 1`), which the map copies only if it adds the key, with `.len` and `[i]`, and compared with `==`, `!=`, `<` and the rest when neither side makes a call, the part is a view of the elements in their buffer. Every function that takes a `Vec` or `String` takes a part.
- **Appending a part, or joining it with `+`, reads it in place:** `out += line[a..b]`, `p.out += p.text[a..b]` and `s[..i] + s[i + 1..]` make no `String` for the parts. A part of what is appended to, as in `s += s[1..]`, is copied first.
- **A part of a `Shared` box or a global is copied** when it is appended, joined or put in a variable, since another handle could change the box.
- **Storing a part copies it,** into a field, an element, a `push`, a captured variable or a `return`, as storing a parameter would. A part never keeps the rest of its buffer alive. To keep one without a copy, keep its [range](#ranges).
- **A part in a variable is a copy in what it means,** so a later change to `v` does not show in `let w = v[a..b]`. It costs nothing when `w` is only read, and nothing changes `v` before the last use of `w`. Where `v` is a field, as in `let w = p.text[a..b]`, a change to another field, `p.out += w`, does not count; where it is an element, a change to any part of its collection does. One of a value that has no variable, as in `let w = f()[1..]`, is always copied.
- A part is read-only: it cannot be a `mut` argument or the collection of a `for mut`. Change the elements by index, `for i in a..b { v[i] = ... }`.
- A part of a variable that the same call borrows with `mut`, or that a later argument of the call could change, is copied first, so the callee sees the elements as they were, as for a whole `Vec`. A part of a `Shared` box or a global holds a count on the buffer for the call, so changes made to the box through another handle while it runs leave the part as it was.
- A loop over `v[a..b]` borrows `v` as a loop over `v` does: the body cannot change `v`.
- A fixed array works wherever a `Vec` of its elements is wanted, as `xs[0..]` does. Passed to a parameter of type `Vec`, compared with a `Vec`, or used with a function that only reads a `Vec`, as in `xs.contains(2)`, it is read where it is, so no `Vec` is made; nor is one for a `[...]` with elements passed to such a parameter. Stored as a `Vec`, in a variable, a field, an element or a return value, it is copied. A function that changes its `Vec`, such as `push` or `sort`, does not take one. In `if c { xs } else { v }` with nothing else to give a type, the first branch decides, so there the `Vec` goes first.
- In `unsafe`, `p[a..b]` on a `ptr[T]` is a part of the memory C owns, `b - a` elements from `p[a]`, which the `unsafe` block promises are there; `p[..b]` starts at `p`. It needs an end, as a `ptr` does not know its length. `pixels.append(unsafe { row[0..width] })` copies a row of an image from C with no `Vec` in between: an `unsafe` block that is only a part is a part where it is written.
- Lent to C, as an argument for a `ptr[T]` parameter, a part is a pointer to its first element.

## Ranges

```
let line = "ann,34,wellington"
let f = line.split_ranges(",")      // [0..3, 4..6, 7..17]
print(line[f[2]])                   // wellington, not copied
let Option.Some(age) = line[f[1]].parse_int() else { return }

let r = 2..5
print(r.end - r.start)              // 3
for i in r { print(i) }             // 2, 3, 4
print([10, 20, 30, 40, 50][r])      // [30, 40, 50]
```

- `a..b` is a value of the type `Range`, the prelude's `struct Range { start: i64, end: i64 }`. It is a struct like any other: it can be stored, passed, returned, compared with `==`, used as a `Map` key and printed, and a `var` one can have its ends changed.
- **`v[r]` is the part `v[r.start..r.end]`,** and is one in every way: it costs nothing where it is only read, storing it copies it, and it traps when the range does not fit; see [Parts](#parts).
- **A range is how to keep a part without copying it.** A part cannot be stored without a copy, and a range holds only two numbers, so a parser can keep the range of each token, or a function return where it found something. `s.split_ranges(sep)` gives the ranges of the parts that `s.split(sep)` would copy.
- **Nothing ties a range to what it was made for.** On another `String`, or on the same one after it changed, it takes whatever is there now, or traps when it is out of bounds or splits a character.
- `for i in r` counts from `r.start` up to `r.end`, which are read before the loop starts. A range whose end is not past its start counts nothing, but as a part it traps when its start is past its end.
- The ends are `i64`, so another integer type is converted first: `0..n as i64`. Written in the head of a `for` or in an index, `a..b` can have ends of any integer type, as no `Range` is made.
- A range needs both ends; only an index can leave one out, `v[a..]`.
- `..` binds tighter than comparisons and looser than arithmetic, so `r == a..b + 1` needs no parentheses.
- In an index, `a..b` always takes a part, so a range is looked up as a key of a `Map` with parentheses, `m[(a..b)]`, or from a variable.

## String

```
var s = "hello"
s += ", world"                  // appends in place while s is the only owner
let t = s + "!"                 // a new string; s is unchanged
print(t == "hello, world!")     // true
print(s.len)                    // 12, counted in bytes
print(s[0])                     // 104, a u8

var bytes = s.bytes()           // the same buffer, seen as bytes
bytes[0] = 72
let again = bytes.utf8()        // checked to be UTF-8

let line = "  width = 40 "
let parts = line.split("=")     // ["  width ", " 40 "]
let Option.Some(width) = parts[1].trim().parse_int() else { return }
print("width is " + width.str())    // width is 40
```

- A `String` is UTF-8 text held in the same kind of buffer as a `Vec[u8]`. It is a value, with the same sharing, copy-on-write and moves as a `Vec`.
- A literal is written in double quotes on one line. The escapes are `\n`, `\t`, `\r`, `\0`, `\\`, `\"`, `\x` with two hex digits up to `\x7f`, such as `"\x1b[0m"`, and `\u` with 1 to 6 hex digits in braces for any character, such as `"caf\u{e9}"` or `"\u{1F600}"`, which is written as its UTF-8 bytes. `\x` stops at `7f` so that a string stays UTF-8.
- `a + b` joins two strings into a new one, and a chain such as `"(" + name + ": " + n.str() + ")"` makes only the whole text, in one allocation; `s += t` appends to `s`, `==` and `!=` compare the bytes, and `<`, `<=`, `>` and `>=` order them byte by byte; see [Ordering](#ordering).
- `s.len`, `s[i]` and `for b in s` work in bytes, each a `u8`. A byte can be read but not assigned.
- `s.bytes()` and `b.utf8()` convert in both directions. The result shares the buffer, so nothing is copied unless one side is later changed. `utf8` traps if the bytes are not valid UTF-8; `b.try_utf8()` returns an `Option` instead, and `b.utf8_lossy()` puts `�` in place of each bad byte. A `[...]` literal before `.utf8()` is a `Vec[i64]`, so bytes written out are given their type first: `let b: Vec[u8] = [104, 105]`.
- `str(x)`, or `x.str()`, is the text of a number or a `bool`. A float gets the shortest text that reads back as the same value of its type, so `str(0.1)` is `"0.1"`, and a whole number below 1e17 is written out in full, so `str(1e16)` is `"10000000000000000"` and `str(1e17)` is `"1e+17"`; `print` writes floats the same way. A type can have a `str` of its own, which `print` uses; see [Built-ins](#built-ins).
- A `String`'s functions are in the standard library's package `string`, which `pithy doc string` prints. As for a `Vec`, `s.trim()` needs no import, and `import "string"` allows `string.trim(s)`.
- `s.parse_int()` and `s.parse_float()` read a number from a whole `String` and return it as an `Option`. `parse_int` takes an optional `-` and decimal digits; `parse_float` takes C's notation, such as `"2.5"` or `"-1e9"`. Neither skips spaces, and a whole number that does not fit an `i64` gives `None`.
- `string` has these functions on text, counting in bytes apart from `chars` and the width of `pad_start` and `pad_end`:

  | Function | Gives |
  | --- | --- |
  | `s.split(sep)` | The parts between each `sep`, as a `Vec[String]`. Two in a row give an empty part. |
  | `for part in s.split_each(sep)` | A loop over the same parts, each lent to the body without a copy and without making the `Vec`. Storing a part copies it. |
  | `s.split_ranges(sep)` | Where the same parts are, as a `Vec[Range]`: `s[r]` is the part, with no copy of it made. See [Ranges](#ranges). |
  | `s.words()` | The runs of text between spaces, tabs and line endings, with no empty ones. |
  | `s.trim()` | `s` without spaces, tabs and line endings at either end. |
  | `s.trim_start()`, `s.trim_end()` | The same at one end only. |
  | `s.find(sub)` | Where `sub` first starts, as an `Option[i64]`. |
  | `s.contains(sub)`, `s.starts_with(p)`, `s.ends_with(p)` | A `bool`. |
  | `s.replace(old, new)` | `s` with each `old` replaced. |
  | `s.repeat(n)` | `s` written `n` times in a row. |
  | `s.chars()` | The number of characters, as code points, where `s.len` counts bytes: `"héllo"` has 5 and 6. |
  | `s.pad_start(width)`, `s.pad_end(width)` | `s` with spaces in front or after, to make it `width` characters long, for lining text up on the right or the left: `"7".pad_start(3)` is `"  7"`. The width counts characters, not bytes. A longer `s` stays as it is. |
  | `s.pad_start(width, fill)`, `s.pad_end(width, fill)` | The same with `fill` in place of the spaces: `n.str().pad_start(2, "0")` is `"07"` for 7. A minus sign is a character like any other, so `"-7"` becomes `"0-7"` at a width of 3. |
  | `s.upper()`, `s.lower()` | `s` in upper or lower case by Unicode's rules, as Python and Rust do, and not by the locale. One character can become several, so the length can change: `"straße".upper()` is `"STRASSE"`. A `Σ` that ends a word lowers to `ς`. |
  | `s.ascii_upper()`, `s.ascii_lower()` | `s` with only `a` to `z`, or `A` to `Z`, changed, for text such as keywords and file extensions. The length stays the same. |
  | `parts.join(sep)` | The `String`s of a `Vec` with `sep` between them. This one takes a `Vec`, so it is `vec`'s. |
  | `bytes.try_utf8()` | The bytes as a `String`, or `None` when they are not UTF-8, where `utf8` traps. In `vec`, as `join` is. |
  | `bytes.utf8_lossy()` | The bytes as a `String`, with `�` (U+FFFD) for each byte that is not part of valid UTF-8, for text from outside such as another program's output. In `vec`. |

  A range out of bounds traps as indexing does.

## Map

```
var ages = ["ann": 31, "bo": 27]    // Map[String, i64]
ages["cy"] = 40                     // adds the key, or replaces its value
print(ages["ann"])                  // 31
ages["ann"] += 1                    // changes the value in place

let Option.Some(age) = ages.get("dee") else { return }
let gone = ages.remove("bo")        // Option[i64]
print(ages.has("cy"))               // true
print(ages.len)                     // 2

var counts: Map[String, i64] = []
for word in words {
  counts[word else 0] += 1        // a missing word starts at 0
}

for name, age in ages { ... }
for name, mut age in ages { age += 1 }
```

- A `Map[K, V]` is a hash table from keys to values. Looking a key up needs the key type to have `eq` and `hash`, which most types do; see [Equality and hashing](#equality-and-hashing).
- A `[key: value, ...]` literal is always a `Map`. The required type, or else the first entry, gives the types of the keys and values, and a later entry replaces an earlier one with an equal key. The empty map is `[]`, where the context gives its type.
- `m[key]` is the value under a key, and traps if the key is missing. `m[key] = value` adds the key or replaces its value, and is the only form that adds one: `m[key] += 1` and `m[key].field = x` change the value in place and trap on a missing key.
- `m[key else fallback]` uses the fallback for a missing key. Reading it leaves the map as it is, so it works on a read-only map. Changing it in place, as in `m[key else 0] += 1` or `m[key else []].push(x)`, stores the fallback under the key if it is missing. The right side of an `op=` is evaluated before that, so in `m[key else 0] += m[key else 3]` a missing key ends up as 3. The fallback is evaluated whether or not the key is there.
- A `Map`'s functions are in the standard library's package `map`: `m.get(key)` returns the value as an `Option`, `m.has(key)` says whether the key is there, `m.remove(key)` takes the entry out and returns its value as an `Option`, `m.clear()` drops every entry and keeps the room they took, and `m.keys()` and `m.values()` give a `Vec` of each, in the order a `for` loop visits them. As for a `Vec`, they need no import as methods, and `import "map"` allows `map.get(m, key)`. `m.len` is the number of entries.
- `for key, value in m` visits every entry once, with `key` and `value` read-only copies. The order is not specified and can change when the map does. With `mut value`, the value is the one in the map and can be changed; a key cannot. Either name can be `_`. The body cannot change `m`, as in a loop over a `Vec`.
- A `Map` is a value, with the same sharing, copy-on-write and moves as a `Vec`.

## Recursive types

```
enum Expr {
  Num(f64)
  Add(Expr, Expr)
  Neg(Expr)
}

struct Node { value: i64, next: Option[Node] }

let e = Expr.Add(Expr.Num(1.0), Expr.Neg(Expr.Num(2.0)))
```

- A struct or enum can contain itself, directly or through other types. The compiler keeps each field or payload through which a type reaches itself in a box of its own on the heap, which the program never sees: the field is used like any other.
- The box is copy-on-write, like the buffer of a `Vec`. Copying a value shares its boxes, and changing a copy gives it its own first. Two values never see each other's changes, so a value cannot end up inside itself: after `node.next = Option.Some(node)`, the inner node is the value as it was.
- Freeing a list of any length uses a fixed amount of stack. The `eq` and `hash` the compiler writes make one nested call per level, so comparing two very long lists traps with `stack overflow`.
- A type cannot contain itself with ever larger type arguments, as `struct Grow[T] { next: Vec[Grow[[T; 2]]] }` would: that needs an endless series of types.

## Shared

```
struct State { count: i64, names: Vec[String] }

let state = shared(State { count: 0, names: [] })
let alias = state               // the same box, not a copy
alias.value.count += 1
print(state.value.count)        // 1

let n = shared(0)
n.value += 1
state.value.names.push("ann")

let copy = state.value          // a `State` of its own
```

- A `Shared[T]` is a handle to one `T` in a box on the heap. Copying the handle does not copy the value: every copy reaches the same one. It is the only type like that. Use it for state that several owners change, such as what a stored closure counts, or a graph whose nodes point at each other.
- `shared(value)` puts a value in a new box.
- `s.value` is the value, and the only way to it. It is a place like a variable: it can be read, assigned, indexed, looped over, matched, and passed as a `mut` argument. Every use of shared state therefore has `.value` in it.
- The value can be changed through any handle, including one declared with `let` and one that a stored closure captured. Declaring the handle with `var` only allows pointing it at a different box.
- Reading `s.value`, or part of it, gives a copy, as reading a variable does. So `for x in s.value.items` and `match s.value.mode` work on the value as it was when they started, and their bodies can change it.
- A `mut` borrow locks the box until it ends: a `mut` argument for the length of the call, `for mut` for the loop, and `match mut` or `if mut` for the whole statement, if any of its patterns names a value. Any other use of that box's value while it is locked, through any handle, traps with `borrow conflict`. This is the exclusivity rule that is checked at compile time for variables. Two `mut` arguments into the same box trap as well, even for different fields.
- `==` on two handles says whether they are for the same box. A `Shared` has no `hash`.
- The value is freed with its last handle. Boxes that hold handles to each other in a ring are never freed, and no `drop` runs for anything in them; make one direction a `Weak`.

```
struct Node { name: String, parent: Option[Weak[Node]], kids: Vec[Shared[Node]] }

let root = shared(Node { name: "root", parent: Option.None, kids: [] })
let kid = shared(Node { name: "kid", parent: Option.Some(weak(root)), kids: [] })
root.value.kids.push(kid)

let Option.Some(w) = kid.value.parent else { return }
let Option.Some(parent) = upgrade(w) else { return }
print(parent.value.name)        // root
```

- A `Weak[T]` is a handle to the box of a `Shared[T]` that does not keep the value alive. `weak(s)` makes one.
- `upgrade(w)` gives `Option.Some` of a `Shared` for the box, or `Option.None` once the last `Shared` is gone. A `Weak` has no `.value`, no `==` and no `hash`.

A stored closure gets a copy of each variable it uses, and a copy of a handle reaches the same box. That is how a stored closure keeps state:

```
fn counter(): fn(): i64 {
  let n = shared(0)
  return fn() {
    n.value += 1
    return n.value
  }
}
```

A box that stores a closure which captured a handle to that same box is a ring, and is never freed.

A type can have a `drop` function, which releases what the value stands for: a file, a socket, a GPU texture.

```
struct File { fd: i64 }

fn drop(mut f: File) {
  close(f.fd)
}

let f = shared(File { fd: 3 })
let g = f                       // the same box
print(f.value.fd)               // fields are used as usual
let file = f.value              // a read-only copy, which keeps the box until the block ends
var other = f.value             // error: a `File` can only be kept in a `Shared`
```

- `drop` runs once on the value of a `Shared` box, when the last handle to the box goes: at the end of a scope, when a variable or a field is given another handle, when a collection lets go of it, and for a global when `main` returns. It runs before the value's own fields are released.
- It is a function named `drop` with a struct or an enum as its one `mut` parameter and no return value. Each type can have its own, like `eq` and `hash`. A generic one, `fn drop[T](mut p: Pair[T])`, cannot have bounds. The program cannot call it: it runs by itself.
- Only a box runs it, so a value of a type with a `drop` is kept only in a `Shared`. It is made as the argument of `shared(...)`, written out there as a struct literal or a variant, and nothing can store a copy of it outside a box: no `var`, field, element, global or return value, and no closure that can be stored. Assigning a whole new value to `f.value` is an error too, because the old one's `drop` would not run. A parameter can take one, because it only borrows, so `f.value` can be passed to a function, and its fields can be read and changed like any others. So can a `let`: after `let file = f.value`, `file` is a read-only copy, as any `let` is, and the box is kept until the end of the block, so `drop` does not run before then. An `if`, `match` or `unsafe` block used as a value cannot give one; have it give the `Shared`.
- While it runs, no handle to the box is left: an `upgrade` of a `Weak` for it gives `Option.None`.
- It can run in the middle of other code, wherever the last handle goes. If that is inside a `mut` borrow of a `Shared` or a global, such as a call that has it as a `mut` argument, then `drop` cannot use that value: doing so traps with `borrow conflict`, as it would for any other code.
- No `drop` runs when the program traps. Only C code registered with `pithy_on_trap` does; see [Calling C](#calling-c).

## Closures

```
fn each[T](v: Vec[T], f: fn(T)) {
  for x in v {
    f(x)
  }
}

fn map[T, U](v: Vec[T], f: fn(T): U): Vec[U] { ... }

fn update[T](mut v: Vec[T], i: i64, f: fn(mut T)) {
  f(mut v[i])
}

var total = 0
each(nums, fn(x) { total += x })            // changes `total` itself
let doubled = map(nums, fn(x) { return x * 2 })
update(mut points, 0, fn(mut p) { p.x += 1 })
```

- A parameter can have a function type: `fn(A, mut B): R`, with the return type left out when there is none. The function calls it like any other function, with `mut` on the arguments for its `mut` parameters.
- A closure is written `fn(a, b) { ... }`. The types of its parameters and its return type come from the type its context requires: the parameter it is passed to, a field, an annotation or a return type. Either can be written, as in `fn(x: i64): bool { ... }`, which is needed when the context does not settle them.
- When the return type is not known from the context, the first `return` in the closure decides it.
- `return` leaves the closure, not the function around it. `break` and `continue` cannot leave a closure. The body of a [loop over a function](#loops-over-your-own-types) is a closure that the compiler writes, and in it they work as in any loop.
- A closure passed to a function uses the variables around it directly. It can read any of them, and change those declared with `var` or borrowed as `mut`, just as code written in the same place could.
- A closure passed to a parameter of type `fn(...)` is lent for the call. The function can call it or pass it on as an argument, and nothing else: it cannot be stored in a variable, a struct or a collection, or returned.
- What such a closure uses cannot also be a `mut` argument of the same call. Another part of the same variable can: `rows(mut app.list, fn(i) { print(app.lines[i]) })` is fine, but not with `show(app, i)` in the closure, which uses all of `app`. Passed as an ordinary argument it is copied first, so in `each(v, fn(x) { v.push(x) })` the function goes through `v` as it was.

A closure can also be stored and returned:

```
struct Button { label: String, on_click: fn(i64): String }

fn adder(n: i64): fn(i64): i64 {
  return fn(x) { return x + n }
}

fn compose(f: escaping fn(i64): i64, g: escaping fn(i64): i64): fn(i64): i64 {
  return fn(x) { return g(f(x)) }
}

var base = 10
let add = fn(x: i64): i64 { return x + base }
base = 100
print(add(1))                               // 11: `add` has its own `base`

let button = Button { label: "ok", on_click: fn(n) { return "clicked" } }
print(button.on_click(1))
```

- A function type anywhere but directly on a parameter, such as in a field, a variable, a return type or a `Vec`, is a function that can be stored. A parameter takes one when its type is written `escaping fn(...)`.
- A closure written anywhere but as the argument for a plain `fn(...)` parameter is one that can be stored. It gets its own copy of each variable it uses, made when the closure is. It can read the copies and cannot change them, and later changes to the variables do not reach it. For state that it can change, or that it shares with the code outside, capture a [`Shared`](#shared).
- A closure written right after `let f =` that is then only called, or lent to a plain `fn(...)` parameter, allocates no memory for what it captured. Any other that can be stored makes one allocation.
- A function's name is a value too, as in `v.sort_by(rank)` or `let f = double`: a function that calls it, which has its signature's type and can be stored. A generic function, or a name several functions share, such as `str`, takes the type the context wants: `let f: fn(i64): String = str`. An `unsafe fn` is a value only inside `unsafe`, as its value is called without it, and a function with a `cstr` parameter, or an `extern fn` with a `mut` one, is not one, as only a direct call can fill those.
- A stored function is a value like any other: copying it is cheap, and it is freed with its last owner. It has no `eq` or `hash`.
- A stored function can be passed to a plain `fn(...)` parameter, which borrows it for the call. A function that was lent cannot be stored, so it cannot be passed to an `escaping` parameter or used inside a closure that is stored.
- `x.f(a)` calls the function in field `f` of `x` when there is no function `f` for `x`, as `f(x, a)` would find. Otherwise it means `f(x, a)` as usual. If both exist, `x.f(a)` is an error: write `f(x, a)`, or `let g = x.f` and then `g(a)`. A variable that holds a function is called by its name, `g(x, a)`, never as `x.g(a)`. A function that is an element or the result of a call is given a name first: `let f = table["inc"]`, then `f(1)`.
- A function type can take a function only if that one is `escaping`.

## Globals

```
struct Settings { volume: i64, muted: bool }

var frames: i64 = 0
var settings: Settings = Settings { volume: 7, muted: false }
var log: Vec[String] = []
var on_error: fn(String) = fn(msg) { print(msg) }

fn tick() {
  frames += 1
  if frames > 100 { log.push("late") }
}
```

- A `var` outside any function is a global: one variable that every function can read and change. With no type written, it has the type of its first value, as a `let` does: `var frames = 0` is an `i64`. An empty `[]`, an `Option.None` or a closure needs its type written.
- It starts as a constant: a literal, a [`const`](#constants), a closure or a function's name, or a struct, an enum, an array or a `Vec` made of these, with arithmetic and `as` between them. A table that never changes is better as a `const`, which says so. A `Map` starts empty. The value cannot call a function or use another global, so the order of the declarations never matters; set anything else at the start of `main`.
- A global is used by its name, like a local `var`, and a local of the same name hides it. A function cannot have the name of a global.
- A closure uses a global directly and does not capture it. So a stored closure can change one, and sees later changes to it.
- Reading a global, or part of it, gives a copy. So `for x in log` and `match settings.mode` work on the value as it was when they started, and their bodies can change it.
- A function can reach a global without being passed it, so the exclusivity rule is checked when the program runs, as it is for a [`Shared`](#shared). A `mut` borrow locks the global until it ends: a `mut` argument for the length of the call, `for mut` for the loop, and `match mut` or `if mut` for the whole statement, if any of its patterns names a value. Any other use of the global while it is locked traps with `borrow conflict`, and so do two `mut` arguments into the same global, even for different fields.
- Globals are released when `main` returns.

## Threads

```
import "thread"

let t = thread.spawn(fn() { return count(words) })  // runs at the same time as what follows
draw()
let counts = t.join()                                // waits for it, and gives its result
```

- `thread.spawn(body)` starts a thread that runs `body`: a closure written in the call, or the name of a function. It gives a `Thread[T]`, where `T` is what `body` returns, or `()` when it returns nothing.
- **Threads share no variables.** What the closure uses from around it is sent to the thread when it starts, and the result is sent back by `join`. A value that nothing else uses is moved, however large it is, so make the call its last use. Anything else is copied in full, with every `Vec`, `String` and `Map` in it, and `--copies` lists the line. Sending has to look at each part of a value, so a `Vec` of plain data takes no longer when it is large, and a `Vec[String]` does.
- What a closure uses belongs to the thread, and is read-only as a `let` is. `var mine = v` as its last use moves it into a variable that can be changed.
- **What can be sent:** numbers, `bool`s, `String`s, and any type made only of those, such as a `Vec` of structs. Not a `Shared`, a `Weak`, a function or a `ptr`, nor anything that holds one. Generic code that sends a `T` needs the bound `T: Send`, which a type meets by what it holds, never by declaring something.
- **A thread cannot use a mutable global,** in its closure or in any function it calls, since other code could change it meanwhile. Copy the global to a `let` before `spawn`, and use that. What a C function does is not checked: call one from a thread only if the library allows it.
- `t.join()` can be called once, as it hands the result over; a second time traps.
- **When the last handle to a thread goes without a `join`, the thread is cancelled and then waited for.** Nothing stops it: it runs until it returns. One that runs for long asks `thread.cancelled()` now and then, and returns early when it is `true`. A `Thread` that nothing keeps would be cancelled at once, so a `spawn` whose result is not used is an error.
- A trap in any thread ends the program. Lines printed by several threads come in no set order, but each `print` stays whole.
- A thread has 8 MB of stack.

### Channels

```
let jobs: thread.Chan[Job] = thread.chan()
let done: thread.Chan[Job] = thread.chan()
let worker = thread.spawn(fn() {
  while true {
    let Option.Some(job) = jobs.recv() else { return }  // waits; `None` when there are no more
    var mine = job
    mine.run()
    done.send(mine)
  }
})
jobs.send(first_job())
if let Option.Some(job) = done.try_recv() { show(job) } // does not wait
```

A `thread.Chan[T]` is a queue that any number of threads can send to and receive from. Every copy of one is the same queue, `==` says whether two are, and it can be sent to a thread or through another channel. `T` must be a type that can be sent.

| Function | Does |
| --- | --- |
| `thread.chan()` | A new channel. Its type comes from where it goes, such as `let c: thread.Chan[i64] = ...` |
| `c.send(x)` | Adds `x`, and never waits. Gives `false`, and drops `x`, if the channel is closed |
| `c.recv()` | Takes the oldest value out as an `Option`, and waits for one while there is none. Gives `None` once the channel is closed and empty, or the thread is cancelled, even with values left |
| `c.try_recv()` | The same without waiting, so `None` can also mean that there is none yet. Cancelling does not change it |
| `c.close()` | Says that no more will be sent. What is in it can still be received |
| `c.done()` | Whether the channel is closed and empty, which it then stays |

- `send` moves `x` if this is its last use, and copies it in full otherwise. What `recv` gives has one owner, so a value can go to a thread, be changed there and come back with no copy.
- For that, change the value whole: `var mine = job`, then `mine.data[0] = 1`. After `var data = job.data`, both `job` and `data` own the buffer, so the first change copies it.
- A function that sends one of its parameters takes it over from a caller that does not use it again, so a wrapper such as `submit(pool, job)` moves `job` too. A `Vec` or `String` parameter is taken over only if every path through the function stores it; and a value that holds a `Shared` or a function never is.
- A channel has no limit, so a sender that is always faster than the receivers fills memory.
- A `recv` that nothing will ever answer waits for ever: close a channel when its last value is sent.
- A channel that can reach itself, through a channel in one of its own values, is never freed.

### Parallel loops

```
let paths = units.par_map(fn(u) { return find_path(grid, u.at, u.goal) })
particles.par_each(fn(i, mut p) { p.pos += p.vel * dt + wind[i] })
```

`v.par_map(f)` gives what `v.map(f)` does, with the calls split between threads, one for each core. `v.par_each(f)` calls `f` with the index of each element and the element itself, to change it in place, split the same way. They need no import, and return when every element is done. Of both:

- `f` is a closure written in the call, or the name of a function. It reads what is around it with nothing sent or copied, but cannot change it: to add something up, get a part for each element with `par_map`, and put them together after the loop. Nor can the body of `par_each` use the `Vec` it works on, whose other elements are changing.
- What it uses, the elements and the results must be of types that can be sent. As for a thread, no function it runs can use a mutable global.
- The calls run in no set order. The results are in the order of the elements.
- It cannot wait: `join`, and `recv` on a channel, trap in the body. `send` and `try_recv` do not wait, so they are allowed.
- A parallel loop in the body of another runs on the thread that reached it.
- Waking the threads costs up to about 20 microseconds a loop, so it pays when the calls together take longer than that. A simple step of 10,000 particles takes about as long either way; one of 100,000 was 4 times as fast on 16 threads.
- Copying a `Vec`, `String` or `Map` that other threads are using too, as `let row = grid.rows[y]` can, takes them turns to count. Where the body does little else, read in place, as `grid.rows[y][x]`, which counts nothing.

## Generics

```
struct Pair[A, B] { first: A, second: B }

fn value_or[T](o: Option[T], fallback: T): T {
  let Option.Some(value) = o else { return fallback }
  return value
}

let found = Option.Some(5)                  // Option[i64]
let nothing: Option[i64] = Option.None      // the annotation supplies T
print(value_or(nothing, 7))
```

- Structs, enums and functions can take type parameters. Each use is compiled as its own copy.
- Type arguments are never written at a call or constructor. They come from the arguments, read left to right, or from the type the context requires. So a function's type parameter must be in the type of a parameter or in the return type.
- Without a bound, a function can only copy, pass and return a value of type `T`. A bound lets it call functions on one; see [Traits and bounds](#traits-and-bounds).
- `Option[T]`, with variants `Some(T)` and `None`, is declared for every program, with a few helpers; see [Errors and `try`](#errors-and-try).

## Errors and `try`

```
fn backup(path: String): Result[i64, os.Error] {
  let text = try os.read_file(path)       // returns the `Err` if there is one
  try os.write_file(path + ".bak", text)  // a `Result[(), os.Error]`
  return Result.Ok(text.len)
}

fn last_word(text: String): Option[String] {
  var words = text.words()
  let word = try words.pop()              // returns `None` if there is none
  return Option.Some(word)
}
```

- A function that can fail returns a `Result[T, E]`, the prelude's enum with variants `Ok(T)` and `Err(E)`. One with nothing to give back returns a `Result[(), E]`.
- `try e` takes apart a `Result`. For `Ok(x)` its value is `x`. For `Err(e)` it returns `Result.Err(e)` from the function, which must return a `Result`.
- When the function's error type is another one, `try` converts the error with a function `fn from(e: E): F`, from the error type `E` to the function's `F`. It goes in the package of `F` or of `E`, and is found there from every package, as a type's `eq` is; it is not written `pub`, and both having one is an error. It can be generic. The result type does not tell functions apart, so a package has at most one `from` for each type of error it converts.

  ```
  enum AppError {
    Io(os.Error)
    Parse(String)
  }

  fn from(e: os.Error): AppError { return AppError.Io(e) }

  fn load(path: String): Result[i64, AppError] {
    let text = try os.read_file(path)       // an `os.Error` becomes an `AppError`
    ...
  }
  ```
- On an `Option`, `try` gives the value of a `Some` and returns `Option.None` from a function that returns an `Option`.
- The operand takes its type from what the context requires of the `try` and from the function's return type. In a function that returns a `Result[(), E]`, `let n: i64 = try f()` requires a `Result[i64, E]` from `f`.
- `try f(x)` can stand alone as a statement, which checks the call and drops what it gave back.
- In a closure, `try` returns from the closure, whose return type must then be written.
- To handle an error rather than pass it on, use `match` or `let ... else`.
- The prelude has a few helpers. `o.is_some()` and `o.is_none()` test an `Option`, and `r.is_ok()` and `r.is_err()` a `Result`. `x.unwrap_or(fallback)` gives the value, or `fallback` for a `None` or an `Err`. `o.or_else(f)` gives `o` if it has a value, and otherwise the `Option` that `f` returns, which it calls only then, so `a(name).or_else(fn() { return b(name) })` tries one source after another. `x.unwrap()` gives the value, or traps at the line of the call, for a `Result` with the error under the message, by its `str` if it has one:

  ```
  trap: `unwrap` of a `Result.Err` at main.pithy:12
    error: no such file
  ```

  There is no `map`, `and_then` or `expect`: `try`, `let ... else` and `match` do what they would, and a trap already names its line.

## Traits and bounds

```
trait Shape {
  fn area(s: Self): f32
}

struct Circle { r: f32 }
struct Square { side: f32 }

// Nothing declares that these types are shapes. Having `area` is enough.
fn area(c: Circle): f32 { return 3.14159 * c.r * c.r }
fn area(s: Square): f32 { return s.side * s.side }

fn total[S: Shape](shapes: Vec[S]): f32 {
  var sum: f32 = 0
  for s in shapes {
    sum += s.area()
  }
  return sum
}
```

- A trait is a named list of function signatures written with `Self`. The first parameter of each must have the type `Self`.
- A type satisfies a trait when a function with each signature exists for it in the type's own [package](#packages). There is nothing to declare: a type that lacks one is reported where it is used with a bound. The function can be generic: `fn show[T: Show](b: Bag[T]): String` covers every `Bag` whose contents have `show`.
- A bound for a built-in type is met by the compiler's functions or the standard library's: those of `vec`, `string` and `map` for their types, and the prelude's for the others, such as the numbers and `Option`. A program's own function for one in them can be called but meets no bound.
- A bound is written on a function's type parameter, as `T: Shape` or `T: Eq + Hash`. Inside the function, a value of type `T` can be passed to the functions its bounds require. Each call is checked against the trait once, and each use of the function is checked against the type it is given.
- Only the signatures count, not the trait's name. A `T: Key` can be passed where `T: Eq` is wanted if `Key` requires the same `eq`.
- Structs and enums take no bounds on their type parameters. The functions that need one carry it.

### Sharing a name

Functions can share a name when a call can tell them apart: by the number of parameters, or by the type of any of them.

```
fn op_mul(a: Vec2, k: f32): Vec2 { ... }
fn op_mul(a: Vec2, b: Vec2): Vec2 { ... }
fn put(v: Vec2): String { ... }
fn put(v: Vec2, n: i64): String { ... }
fn put(v: Vec2, s: String): String { ... }
```

- Two functions clash when they have as many parameters and some argument fits both at every place. A type parameter fits any type, so `show[T](x: Option[T])` cannot be added beside `show(x: Option[i64])`, and a `ptr[T]` fits any pointer. The result type does not count.
- A call finds the functions by its first argument, as a method does, then keeps those with as many parameters as it has arguments, then those whose parameters fit each later argument. A loop's body counts as a last argument.
- A number literal fits any number type it can be. When it leaves more than one, it takes its own default, so `put(v, 1)` calls the `i64` one if there is one. A closure fits by how many parameters it has, and a string literal, `true`, `[...]` and `[k: v]` by what they are.
- A later argument with a type of its own, such as a variable or a call, is checked before the first so that it can choose. It still runs in its place, after the arguments before it.
- A call that fits none, or more than one, is an error that lists the functions. A `mut` argument does not choose, so functions that differ only in a `mut` parameter's type need another argument to tell them apart.
- When several functions share a name, or a trait requires the name, the first argument gets no type from its context: `hash(5)` hashes an `i64`, and a `[...]` literal there is a `Vec`.
- A function whose first parameter is a `T: Int` or `T: Signed` is one function for each integer type its bound allows, so it can share its name with functions for other types; see [Integer bounds](#integer-bounds).
- A number literal first takes the type of the next argument that has one of its own, such as a variable, a field, an `as` or a call of a function that is not generic, when one of the functions takes that type first, as the other side of `1 + x` gives the `1` its type. So `math.max(0.0, x)` with an `f32` `x` calls the `f32` `max`. Otherwise the literal is an `i64` or an `f64`.
- A function the compiler calls, such as `hash` or `op_mul`, is one only with the number of parameters it is called with. A `hash(x: i64, y: i64, seed: i64)` is an ordinary function, which needs no place in the package of `i64`.

### Integer bounds

```
fn digits[T: Int](n: T): i64 {
  var left = n
  var count = 1
  while left >= 10 {
    left /= 10
    count += 1
  }
  return count
}

fn mirror[T: Signed](x: T): T { return -x }

print(digits(12345))                    // 5
print(digits(@max_of(u64)))             // 20
print(@min_of(i8))                      // -128
```

- `T: Int` stands for each of the nine integer types, and `T: Signed` for `i8`, `i16`, `i32` and `i64`. Nothing else meets them, and a program cannot add a type to them.
- The compiler makes the function once for each of those types, each checked as if it had been written for that type, so the body uses `T` as it would any integer type: its operators and comparisons, compound assignment, literals, `as`, `print` and a `Map` keyed by it. Each traps on overflow as code for one type does.
- So a literal must fit every type the bound allows: `0` to `127` with `Int`, and `-128` to `127` with `Signed`. Write a larger one as `n as T`, which traps when a copy's type cannot hold it. `-x` needs `Signed`.
- A mistake in the body is reported once, for the first type it shows up with, and the message names that type.
- `T` must be the type of the first parameter, which picks the integer type at a call, and the function's only type parameter.
- Because the functions are one per type, they share a name as functions written once per type would: `math` has `min[T: Int]` beside `min` for `f64` and `f32`. Another function of that name for one of the integer types is an error.
- `@min_of(T)` and `@max_of(T)` give the least and greatest value of an integer type, or of a `T: Int`, as a constant of that type.

## Equality and hashing

```
struct Point { x: i64, y: i64 }
struct Word { text: String, uses: i64 }

// Replaces the `eq` the compiler would write, here to ignore `uses`.
fn eq(a: Word, b: Word): bool { return a.text == b.text }
fn hash(w: Word): u64 { return hash(w.text) }

print(Point { x: 1, y: 2 } == Point { x: 1, y: 2 })     // true
print(hash([1, 2]) == hash([2, 1]))                     // false
```

- `a == b` means `eq(a, b)`, and `a != b` means `!eq(a, b)`. `hash(x)` returns a `u64`.
- The prelude declares `eq` for the numeric types, `bool` and `String`, and `hash` for all in those except the floats, as `@builtin fn`s, which the compiler implements.
- A struct, an enum, an array or a `Vec` gets `eq` when each of its fields, payloads or elements has one, and `hash` in the same way. Two values are equal when they are the same variant, have the same length, and their members are equal in order.
- A `Map` gets `eq` when its keys can be looked up and its values have `eq`. Two maps are equal when they hold equal values under the same keys. A `Map` has no `hash`.
- A type with a float or a `Map` inside has `eq` but no `hash`, so it cannot be a key.
- A function the program defines replaces the one the compiler would write. It goes in the package of its type, like a `drop`, so that every package compares and hashes the type the same way, and a `Map` built in one works in another. A built-in type, `Option` included, has only the compiler's. If it defines `eq` for a type, it should define `hash` to match, so that equal values have equal hashes; the compiler does not check this. Wrapping arithmetic combines hashes without overflow: `return hash(w.text) *% 31 +% hash(w.uses)`.
- The traits `Eq` (requires `eq`) and `Hash` (requires `hash`) are declared for every program.

## Ordering

```
struct Version { major: i64, minor: i64 }

// A struct is ordered only by a `compare` of its own.
fn compare(a: Version, b: Version): Order {
  return a.major.compare(b.major).then(a.minor.compare(b.minor))
}

print("apple" < "banana")                       // true
print(Version { major: 1, minor: 4 } < Version { major: 2, minor: 0 })   // true

var names = ["cy", "al", "bo"]
names.sort()                                    // al bo cy
names.sort_by(fn(a, b) { return b.compare(a) }) // cy bo al
```

- On a type that is not a number, `a < b` means `compare(a, b) == Order.Less`, and `<=`, `>` and `>=` follow. `compare` returns the prelude's `enum Order { Less Equal Greater }`.
- `compare` exists for the integers and `bool` (`false` first); for `String`, byte by byte, which for UTF-8 is also the order of code points; and for a `Vec` or an array, element by element, with a shorter one before a longer one that starts with it, which needs `compare` for the elements.
- A float has no `compare`, since `NaN` has no place in an order, so `[1.5, 0.5].sort()` is an error; `<` on floats still works, and `a.total_compare(b)` gives an `Order` for sorting them, `v.sort_by(fn(a, b) { return a.total_compare(b) })`, which puts a `NaN` after every number. A `Map` has none. `Option`, `Result` and `()` have none either, so `a.find(x) < a.find(y)` is an error rather than putting `None` first; `v.sort_by(...)` says where a `None` or an `Err` goes.
- A struct or an enum is ordered only by a `compare` the program writes; the compiler does not write one, since an order taken from the fields would change when they were reordered. Like `eq`, it goes in the package of its type, and should agree with `eq`.
- `a.then(b)` is `a` unless that is `Equal`, and `b` then, for ordering by one thing and then another.
- The trait `Ord` requires `compare`. `T: Ord` allows `<` on a `T`, and `v.sort()` needs it of the elements.

## Packages

```
// game/pithy.mod
module game

// game/geom/geom.pithy
pub struct Point { pub x: f64, pub y: f64 }

pub fn length(p: Point): f64 { return sqrt(p.x * p.x + p.y * p.y) }

pub struct Handle { id: i64 }            // other packages see no `id`

// game/main.pithy
import "game/geom"

fn main() {
  let p = geom.Point { x: 3, y: 4 }
  print(p.length())                    // `length` is found through the type of `p`
  print(length(p))                     // the same call
  print(geom.length(p))
}
```

- **A package is a directory.** Every `.pithy` file in it is part of it, and a declaration in one file is visible in the others. The package's name is the last part of its directory's path.
- **`pithy.mod`** marks the root of a project with one line, `module game`. The package in the directory `geom` under it is imported as `"game/geom"`. `pithy run game` builds the package in `game` as the program, and its `main` starts it. A single file can still be run alone, and it can import packages when it is inside a project. The standard library's packages, `import "os"`, `"time"`, `"math"`, `"c"`, `"vec"`, `"string"` and `"map"`, need no project, and a module cannot take one of their names.
- **A package's `.c` files are part of it.** They are compiled and linked with any program that has the package, the main one included, so a package that wraps a C library carries its glue with it. One whose name ends in `_test.c` is for the package's tests, and only `pithy test` compiles it, as it does a `_test.pithy` file.
- **`import "game/geom"`** goes at the top of a file and lets that file, and no other, write `geom.Point`, `geom.length(p)`, `geom.Shape.Circle(r)` in an expression or a pattern, `geom.LIMIT` for a `const`, and `geom.count` for a `pub var`, which can also be assigned. `import "game/geom" as g` gives the package another name. A parameter or local variable can have the name of an imported package, and hides it until the end of its scope: after `let geom = 3`, `geom.length(p)` there is an error that says so. Types, patterns and struct literals, such as `geom.Point { x: 1, y: 2 }`, still name the package, since a variable cannot be there. Each file has its own imports, as in Go, so a file's dependencies are listed at its top, and it can be read, moved or deleted without editing another file.
- **An import can list names to use alone:** `import "game/geom" { Point, length as len }`. The list can span lines. The package's name is still bound, so `geom.other()` works too. A listed function name brings every `pub` function of that name. Variables are not listed: a `pub var` is always written `geom.count`. A listed name may not also be declared in the file's package or be a prelude name, and only a function may have the name of an imported package; `as` renames it. After `import "game/noise" { noise }`, `noise(p)` calls the function and `noise.other(p)` still names the package. A listed function is a method too: after `import "os" { exists }`, `path.exists()` works. The functions of a value's own type need no listing.
- **Packages may import each other,** in a cycle or not. No code runs before `main`, so there is no order to start them in.
- **`pub`** makes a declaration usable from other packages: `pub fn`, `pub struct`, `pub enum`, `pub trait`, `pub const`, `pub var`, `pub extern fn` and `pub extern type`. Each struct field is `pub` on its own, and a struct with a field that is not can only be written as a literal in its own package. The variants of a `pub enum` are all public.
- **`f(x)` and `x.f()` are the same call, and find `f` in two places:** the names the file can see (its package's functions, the ones it imports by name, and the prelude's), and the package that declares the type of `x`. So `p.length()` and `length(p)` need only `p`, with no import. `Vec`, `String` and `Map` belong to the packages `vec`, `string` and `map`, so `v.sort()` and `sort(mut v)` work anywhere, and the numbers, `bool`, `Option` and `Result` belong to the prelude. A `ptr[T]` belongs to the package of `T`. A call written `geom.f(x)` looks in `geom` alone.
- **If both places have an `f` that takes `x`, the call is an error,** however it is written. A package can declare `fn total(v: Vec[i64]): i64` or `fn area(s: geom.Square): f64` and call it either way, `total(v)` or `v.total()`, but where `geom` has a `pub fn area` for a `Square` as well, `area(s)` is an error that says to rename this package's `area`, or to call the other as `geom.area(s)`. A function the file cannot see, one that is not `pub`, is no rival. Neither place wins, so a call never changes meaning when another package adds a function: it fails to compile instead.
- **What the compiler calls is found in the type's package, from every package.** A bound is met there: `T: Measure` for a `Crate` is met by a `measure` in the package that declares `Crate`, `pub` or not, and nowhere else, so every package finds the same one. The functions the compiler calls by name are found the same way: `eq` for `==`, `hash` for a `Map`'s keys, `compare` for `<`, `str` for `print`, `drop`, `from` for `try`, and `op_add`, `op_sub`, `op_mul`, `op_div`, `op_rem` and `op_neg` for the arithmetic operators. Such a function is declared in the package of its type, and a `from` in the package of either of its types; anywhere else is an error. It is never written `pub`, since every package that has the type can use it, as `x.str()` or `compare(a, b)` too. It cannot be an `unsafe fn`, because the compiler's calls write no `unsafe`.
- **Generated C names carry the package,** as `p_geom_length`. Diagnostics and traps show a name from another package as `geom.Point`.

## The program and the operating system

```
import "os"

fn main(args: Vec[String]): i32 {
  if args.len < 2 {
    os.eprint("usage: count <file>")
    return 2
  }
  match os.read_file(args[1]) {
    Result.Ok(text) => print(text.len)
    Result.Err(e) => {
      os.eprint(args[1] + ": " + e.message)
      return 1
    }
  }
  return 0
}
```

`main` is `fn main()` or `fn main(args: Vec[String])`, and either may return an `i32`, which becomes the exit status. `args[0]` is the name the program was run by, and `main` gets them with no import. The rest of what a program needs from the operating system is in the standard library's packages, written in Pithy over the C library. They are embedded in the compiler and compiled with every program, but a file sees a package's names only when it imports it, and only the functions a program calls end up in it.

| `import "os"` | Does |
| --- | --- |
| `os.args(): Vec[String]` | The command-line arguments, as `main` gets them |
| `os.env(name): Option[String]` | An environment variable, or `None` when it is not set |
| `os.exit(status: i32): never` | Ends the program at once. Standard output is flushed, but no value is released and no `drop` runs |
| `os.read_file(path): Result[String, os.Error]` | A file's contents as text. Bytes that are not UTF-8 are an error |
| `os.read_bytes(path): Result[Vec[u8], os.Error]` | A file's contents as bytes |
| `os.write_file(path, text): Result[(), os.Error]` | Replaces a file's contents, creating it if needed |
| `os.write_bytes(path, data): Result[(), os.Error]` | The same, for a `Vec[u8]` |
| `os.append_file(path, text): Result[(), os.Error]` | Adds to the end of a file, creating it if needed |
| `os.remove(path): Result[(), os.Error]` | Deletes a file, or an empty directory |
| `os.remove_all(path): Result[(), os.Error]` | Deletes a file, or a directory and everything in it, without following symbolic links |
| `os.list_dir(path): Result[Vec[String], os.Error]` | The names in a directory, without `.` and `..`, sorted |
| `os.mkdir(path): Result[(), os.Error]` | Makes a directory, whose parent must exist |
| `os.rename(old_path, new_path): Result[(), os.Error]` | Moves a file or directory, replacing a file at `new_path` |
| `os.exists(path): bool` | Whether something is at the path |
| `os.read_line(): Option[String]` | The next line of standard input, without its line ending, `\n` or `\r\n`, or `None` at the end. A line that is not UTF-8 traps |
| `os.read_stdin(): Result[Vec[u8], os.Error]` | All that is left of standard input, after any lines `read_line` has given, as bytes; `bytes.try_utf8()` makes them text |
| `os.write_stdout(text)` | Writes to standard output with no newline |
| `os.write_stderr(text)`, `os.eprint(text)` | Writes to standard error, without and with a newline, after flushing standard output |
| `os.run(args, dir): Result[os.Output, os.Error]` | Runs a program and waits for it. `args[0]` names it, looked for on `PATH` unless it has a `/`; `dir` is where it runs, or here when empty. `os.Output` has `status: i32` and the bytes of `stdout` and `stderr` |
| `os.spawn(args, dir): Result[os.Process, os.Error]` | Starts a program as `run` does, without waiting. Its standard input is /dev/null, and `os.Process` has its `pid` and the file descriptors of pipes from its `stdout` and `stderr`, which do not block. A program that cannot be started is an error here |
| `os.run_attached(args, dir): Result[i32, os.Error]` | Runs a program as `run` does, but on this program's standard input, output and error, for one that needs the terminal, such as an editor, and gives its exit status. Until it ends, Ctrl+C reaches only that program |
| `os.wait(p): Result[i32, os.Error]` | Closes the process's pipes, waits for it to end, and gives its exit status, or 128 plus the signal that ended it |
| `os.kill(p)` | Asks a process to end, with SIGTERM. It still needs a `wait` |
| `os.read(fd, max): Result[Option[Vec[u8]], os.Error]` | Up to `max` bytes from a file descriptor: `None` at its end, and an empty `Vec` when nothing is waiting on one that does not block. On standard input, it misses what `read_line` has read ahead |
| `os.write(fd, data): Result[(), os.Error]` | Writes all of a `Vec[u8]` to a file descriptor |
| `os.close(fd)` | Closes a file descriptor |
| `os.poll(fds, timeout_ms): Vec[bool]` | Waits until one of the file descriptors can be read or has ended, or the time passes (for ever when negative), and says which are ready. A program that waits on several processes, or on input as well, does it with this |

| `import "math"` | Does |
| --- | --- |
| `math.PI`, `math.TAU`, `math.E` | `f64` constants. `math.PI as f32` gives an `f32`, in a `const` too |
| `math.inf()`, `math.nan()` | Infinity and a `NaN`, which no `const` can be |
| `math.sqrt`, `cbrt`, `exp`, `log`, `log2`, `log10` | Roots, powers of `E`, and logarithms |
| `math.sin`, `cos`, `tan`, `asin`, `acos`, `atan` | Trigonometry, in radians |
| `math.floor`, `ceil`, `round`, `trunc`, `abs` | `round` takes halves away from zero |
| `math.pow(x, y)`, `atan2(y, x)`, `hypot(x, y)`, `min(a, b)`, `max(a, b)` | `min` and `max` give the other value when one is `NaN` |
| `math.is_nan(x)`, `math.is_finite(x)` | A `bool` |
| `math.bits(x)`, `math.from_bits(n)` | The bits of an `f32` as a `u32` or of an `f64` as a `u64`, and the float with those bits |
| `math.min(a, b)`, `max(a, b)`, `abs(x)` on integers | For every integer type, and `abs` for every signed one. `abs` traps with `integer overflow` on the most negative value, as negating it does |

Each function in `math` takes and returns an `f64`, or an `f32` when its first argument is one, apart from the integer `min`, `max` and `abs`, `is_nan` and `is_finite`, and `bits` and `from_bits`. Like float arithmetic, none of them traps: a result out of range is infinite, and one with no answer, such as `math.sqrt(-1.0)`, is `NaN`. Programs are linked with C's maths library, `-lm`.

| `import "time"` | Does |
| --- | --- |
| `time.now_ns(): i64` | Nanoseconds since 1970 by the system clock, which can be set back |
| `time.monotonic_ns(): i64` | Nanoseconds on a clock that never goes back, for measuring time |
| `time.sleep_ms(ms: i64)` | Waits at least that many milliseconds |

- `Result[T, E]` is the prelude's: an enum with the variants `Ok(T)` and `Err(E)`. `os.Error` is a struct with C's `errno` value as `code: i32` and its description as `message: String`.
- An argument, an environment variable or a line of input that is not UTF-8 traps with `invalid UTF-8`, and so does a path or name containing a zero byte, with `zero byte in C string`. A program that needs raw bytes calls C itself.
- A program may declare these names for itself, since they are in their packages. The packages' C bindings are private to them.
- A package of the standard library that has a C side, `os.c`, `time.c`, `thread.c` or `math.c`, has it compiled with the program when the program reaches one of its functions.

## Tests

```
// game/geom/geom_test.pithy
@test fn length_of_a_3_4_triangle() {
  assert_eq(length(Point { x: 3, y: 4 }), 5.0)
}

@test fn origin_is_inside() {
  assert(contains(unit_box(), Point { x: 0, y: 0 }))
}
```

```
$ pithy test game/geom
ok    length_of_a_3_4_triangle
FAIL  origin_is_inside
      trap: assertion failed at geom/geom_test.pithy:7
1 passed, 1 failed
```

- **A test is a function marked `@test`** that takes nothing and returns nothing. It passes if it returns, and fails if it traps.
- **A test's name is not one of the package's names,** since nothing calls a test. `@test fn delete` can test the package's `delete`. Two tests of one package cannot share a name.
- **Tests go in files whose names end in `_test.pithy`.** Such a file is part of its directory's package, so its tests can call the package's private functions, but only `pithy test` compiles it: `build`, `run` and the packages that import it leave it out. `@test` anywhere else is an error.
- **`pithy test <dir>`** runs the tests of the package in the directory and of every package below it, leaving out hidden directories. A package's `main`, if it has one, does not run. Several tests run at once, of one package and of several, and are shown in order, so no two tests should use the same file on disk. `pithy test <file>` runs the tests of one test file, compiled with the rest of its package. `--filter`, as in `pithy test game --filter length`, runs only the tests whose names contain the word.
- **Each test runs in a process of its own,** so one that traps fails alone and leaves nothing behind for the next: each starts with every global at its first value. What a test prints is shown only if it fails.
- `pithy test` exits with 1 if any test fails or a package does not build.
- **`assert(cond)`** traps with `assertion failed` unless the condition holds. **`assert_eq(a, b)`** traps unless `a == b`, so the type needs `eq`; when the type has `str`, the trap is followed by both values, `String`s in quotes:

  ```
  trap: assertion failed: the values differ at geom/geom_test.pithy:3
    left:  4.999999
    right: 5
  ```

  The compiler writes both in place, so the trap names the line of the call; see [Built-ins](#built-ins). They work in any code, not only in tests.

## Calling C

```
struct Vec2 { x: f32, y: f32 }

extern fn sqrt(x: f64): f64
extern fn normalize(mut v: Vec2)

@name("SDL_GetTicks")
extern fn ticks(): u64

var v = Vec2 { x: 3, y: 4 }
normalize(mut v)
print(sqrt(2.0))
```

A C library is named in the source, at the top of a file with its imports:

```
import "math"
link "SDL2"
```

- **`link "name"`** links the library with any program that has the package, as the package's `.c` files are, so a package that binds a library carries it with it. A name in more than one `link` is linked once.
- **The name is found with `pkg-config`** when it knows it, which also gives the package's `.c` files the library's headers. Otherwise it is linked as `-lname`. A library that neither finds is an error before linking, at the `link` line. Set `PKG_CONFIG_PATH` or `LIBRARY_PATH` for one installed somewhere else.
- **A path** names a library file, when the text has a `/` in it: `link "../vendor/wgpu/{os}-{arch}/libwgpu_native.a"`. It is relative to the package's directory, and `{os}` and `{arch}` are the system and processor the program is built for, such as `linux` and `x86_64`, or `macos` and `aarch64`. A static library (`.a`) is linked into the program; a shared one (`.so`, `.dylib`) is also found from its directory when the program runs.
- **`link "framework:Metal"`** links a macOS framework, and is an error on any other system, so it goes in a file for macOS, as below.
- `link` is special only at the top of a file, so it can still be a name.

A file whose name ends in `_linux`, `_macos` or `_windows`, before `.pithy`, `.c` or `_test.pithy`, is part of its package only in a program for that system, as in Go. Other systems never read it, so it can hold the `link` lines, the C and the code that only one system has:

```
// wgpu/link.pithy
link "../vendor/wgpu-native/{os}-{arch}/libwgpu_native.a"

// wgpu/link_linux.pithy
link "dl"

// wgpu/link_macos.pithy
link "framework:Metal"
link "framework:QuartzCore"
```
- C files and libraries can also be given on the command line: `pithy build game.pithy glue.c -lSDL2`.

- An `extern fn` has no body. It calls the C function with its name, or with the one `@name("...")` gives. Its declaration is a promise the compiler cannot check: if the C function takes other types, the program's behaviour is undefined.
- It takes and returns only plain data: numbers, `bool`, `ptr`s, and structs whose fields are plain data or fixed arrays of it. A fixed array is not passed alone, because C passes arrays by pointer; put it in a struct.
- A parameter without `mut` is passed by value. A `mut` parameter is a pointer to one value, `T *` in C, and the argument is marked `mut` at the call like any other.
- No C header is needed. The compiler writes the declaration itself and binds it to the symbol. Macros, variadic functions such as `printf`, and variables such as `errno` have no such symbol; wrap them in a C file in the package.
- **Traps.** A trap ends the program at once, with no exit handlers. A package's C file can register a function to run first with `int pithy_on_trap(void (*hook)(void))`, declared in that file, which returns -1 once 16 are registered. The functions run the newest first, once each, before the trap's message is printed, so a package that takes over something outside the process, such as the terminal, can give it back and the message is seen.
- An `extern fn` that is never called is left out, so a binding to a function the platform lacks does no harm.
- Pithy's types map to C's by width: `i32` for `int`, `i64` for `long` on 64-bit Unix (on Windows, `long` is `i32`), `u8` for `unsigned char`, `bool` for `bool`, `f32` for `float`.

A `ptr[T]` parameter takes a pointer, and a `cstr` parameter takes C text:

```
extern fn upload(data: ptr[Vertex], count: usize)
extern fn readback(mut out: ptr[u8], size: usize)
extern fn puts(s: cstr): i32

upload(verts, verts.len as usize)       // the elements of a Vec[Vertex]
readback(mut pixels, pixels.len as usize)
puts("hello")
puts(name + "!")
```

- The argument is lent to C for the call, like any borrow. A `Vec` or `String` lends its elements, an array its elements, and anything else its own address. An empty `Vec` lends a valid pointer to no data, never `NULL`.
- A `ptr[T]` takes a `T`, a `Vec[T]` or a `[T; n]`. A `ptr[u8]` is also C's `void *`: it takes a `String`, or any plain data as its bytes.
- Without `mut`, C may only read. With `mut`, the parameter is `mut p: ptr[T]`, the argument is marked `mut`, and C may change the elements in place. A `Vec` gets a buffer of its own first, so its copies keep their value. A `String` cannot be lent with `mut`, because C could write bytes that are not UTF-8.
- The length is not passed for you, and C must stay within it.
- A `cstr` is C's `const char *`. A string literal is passed as it stands. Any other `String` gets a zero byte after its text: in its own buffer when there is room, which it usually has after it has grown, and otherwise in a copy for the call. Text that contains a zero byte traps, because C would see only the part before it.
- `cstr` is only a parameter type of an `extern fn`; elsewhere, text is a `String`.

C APIs often take a struct that points at other structs and arrays. In the arguments of an `extern fn` call, a `ptr[T]` field of a struct literal takes a value to lend as a `ptr[T]` parameter does, however deep the literals are nested:

```
struct Attribute { format: u32, offset: u64, location: u32 }
struct Layout { stride: u64, count: usize, attributes: ptr[Attribute] }
struct View { data: ptr[u8], length: usize }
struct Pipeline { label: View, count: usize, layouts: ptr[Layout] }

extern fn create_pipeline(p: ptr[Pipeline])

create_pipeline(Pipeline {
  label: View { data: name, length: name.len as usize },   // the bytes of a String
  count: 1,
  layouts: [Layout { stride: 24, count: attrs.len as usize, attributes: attrs }],
})
```

- Everything lent lives until the call returns, including values made in the call, such as `name + "!"` or a `[...]`.
- A `[...]` with elements, lent as an argument or in a field, is a fixed array in the caller's frame, so it costs no allocation, and its elements take the type the pointer points to: `[1, 2, 3]` lent to a `ptr[i32]` holds `i32`s. An empty `[]` is a `Vec`, which lends a pointer that is not null.
- Only the literals written in the call lend. A struct with a `ptr` field built anywhere else, or passed through a Pithy function first, holds a pointer: `c.null()`, one C gave, or one made in `unsafe`. To build a descriptor in pieces, write a function that makes the call itself.
- What C is given is only read: a lent field is never `mut`.
- An `Option` lends what it holds, and `None` is a null pointer, in a field and as an argument that is not `mut`. So a part that is there only sometimes needs no second call: `pair: if both { Option.Some(Pair { a: 1, b: 2 }) } else { Option.None }`. `Some` of an empty `Vec` is still not null. A literal inside the `Some` does not lend in its turn.

A `ptr[T]` is also a value: C can return one, and a program can keep it in a variable, a field, a `Vec` or a global, compare two with `==`, and pass it back. Going through one needs `unsafe`, because the compiler cannot check it. The functions for pointers are in the standard library's `c` package, as Go's are in `unsafe`, so a file that works with pointers says so:

```
import "c"

extern type FILE                        // a C type known only by name
extern fn fopen(path: cstr, mode: cstr): ptr[FILE]
extern fn fclose(f: ptr[FILE]): i32
extern fn table(): ptr[i32]

var log: ptr[FILE] = c.null()

let f = fopen("out.txt", "w")
if !c.is_null(f) { fclose(f) }

let t = table()
let third = unsafe { t[2] }
let rest = unsafe { c.copy_to_vec(c.offset(t, 1), 4) }
```

| Form | Does | Needs `unsafe` |
| --- | --- | --- |
| `c.null()` | The null pointer, of the type the context requires | No |
| `c.is_null(p)` | Whether it is null | No |
| `p as usize`, `p as u64` | Its address | No |
| `p.value`, `p[i]` | What it points at, as a place to read or write. `p[i]` is not bounds-checked, and `i` may be negative | Yes |
| `p[a..b]`, `p[..b]` | The `b - a` elements from `p[a]`, as a [part](#parts) | Yes |
| `c.offset(p, n)` | The pointer `n` elements on | Yes |
| `p as ptr[U]`, `n as ptr[T]` | Another pointer, or one made from an address | Yes |
| `c.copy_to_vec(p, n)` | A `Vec` holding copies of `n` elements | Yes |
| `c.from_cstr(p)` | A `String` holding the C text at a `ptr[u8]`; traps if it is not UTF-8 | Yes |

- `T` is plain data, another `ptr`, or an `extern type`. An `extern type` has no size Pithy knows, so it only appears as `ptr[Name]`: C makes it, uses it and frees it.
- A pointer is conceptually what it reaches, so it belongs to the package of the type it points to. A `ptr[Device]` has the functions of the package that declares `Device` as its methods, from any package: `device.create_buffer(desc)` for `@name("wgpuDeviceCreateBuffer") pub extern fn create_buffer(device: ptr[Device], desc: ptr[BufferDescriptor]): ptr[Buffer]`. A `ptr[u8]` belongs to the prelude.
- `unsafe { ... }` is a block, written as a statement or used as a value like `if`. Nothing else is relaxed inside it.
- `unsafe fn` declares a function whose calls must be inside `unsafe`; its body is unsafe code. `unsafe extern fn` marks a C function the same way. Since every call must be written inside `unsafe`, an `unsafe fn` cannot meet a trait's requirement, and neither can `main` or any of the functions the compiler calls by name, such as `drop`, `eq` and `op_add` (see [Packages](#packages)).
- An `extern fn` parameter of type `ptr[T]` takes a `ptr[T]` value as it is, and lends anything else, as above. To have C fill in a pointer, lend a pointer variable to a `mut out: ptr[ptr[T]]` parameter.
- A `ptr` is not tracked: what it points at can be freed while it is kept. Keep a C object that must be freed in a struct with a `drop`, inside a `Shared`, so that it is freed with the last handle.

C calls a Pithy function through a function pointer, whose type is written `extern fn(A, B): R`. A function declared at the top level is passed where one is wanted, by its name, and the compiler writes a wrapper with C's calling convention for it. State goes through C as a user-data pointer, as C APIs expect:

```
import "c"

struct App { clicks: i64 }
struct Handler { f: extern fn(ptr[u8], i32), user: ptr[u8] }

extern fn set_handler(h: Handler)
extern fn qsort(mut base: ptr[i64], n: usize, size: usize, cmp: extern fn(ptr[i64], ptr[i64]): i32)

fn on_click(user: ptr[u8], button: i32) {
  let app = unsafe { user as Shared[App] }
  app.value.clicks += 1
}

fn descending[T: Ord](a: ptr[T], b: ptr[T]): i32 {
  let x = unsafe { a.value }
  let y = unsafe { b.value }
  return if x > y { -1 } else if x < y { 1 } else { 0 }
}

let app = shared(App { clicks: 0 })
set_handler(Handler { f: on_click, user: unsafe { app as ptr[u8] } })
qsort(mut v, v.len as usize, 8, descending)     // descending[i64]
```

- The parameters and the result are plain data, as for an `extern fn`, and a `mut` parameter is `T *` in C.
- Only a function declared at the top level, named where the pointer is wanted, can be passed: a generic one is used with the types the pointer has. A closure or a function value cannot, since C would not pass back what it captured; that is what the user-data pointer is for.
- An `extern fn` value is plain data: it can be kept in a field, a variable or a `Vec`, compared with `==`, and made null with `c.null()` and tested with `c.is_null(f)`. There is one wrapper for each function, so two pointers to the same function are equal. Pithy code cannot call one; only C does.
- `unsafe { s as ptr[u8] }` gives C a `Shared` handle as a `void *`, without counting it, and `unsafe { p as Shared[T] }` makes a new handle from it. The program must keep a handle to the box while C holds the pointer, or C is left with a pointer to a freed box.
- A callback runs on the thread that called into C, while that call is running. It cannot reach the caller's variables, and a `Shared` or global lent with `mut` to that call is locked, so reaching it traps. A C library that calls back on another thread, or later from an event loop on another thread, must not be given one.

A struct is laid out in declaration order with C's padding, so it matches a C struct with the same fields. Two attributes change the layout:

```
@packed
struct Header {
  kind: u8
  size: u32
  magic: [u8; 4]
}

@align(64)
struct Block {
  @align(16) v: [f32; 4]
}
```

- `@packed` removes the padding between fields. A field can then sit at any address, so it can only be a number, a `bool` or a fixed array of `u8`, `i8` or `bool`, and it cannot be a `mut` argument. It can still be read and assigned.
- `@align(n)` on a struct or a field raises its alignment to `n` bytes, a power of two up to 4096. A smaller `n` than the type needs has no effect. The alignment holds everywhere a value lives, including in a `Vec`, a `Map` and a `Shared`.

`@union` makes a struct a C `union`: every field starts at offset 0 and they share its bytes, so it is as large as its largest field. Nothing records which field holds a value, so setting one is safe and reading one needs `unsafe`:

```
@union
struct Event {
  kind: u32
  key: KeyEvent
  wheel: WheelEvent
  pad: [u8; 128]
}

var e = Event { pad: [0; 128] }         // a literal sets one field; the other bytes are 0
while poll(mut e) {
  if unsafe { e.kind } == MOUSE_WHEEL {
    zoom(unsafe { e.wheel.y })
  }
}
e.kind = 0                              // setting a field is safe
```

- Its fields are plain data, and it has no type parameters. It cannot also be `@packed`.
- `+=` and the other assignments that read a field first need `unsafe`, as does a `mut` argument that lends one.
- It has no `==` and no `hash` of its own, since there is nothing to say which bytes to compare.

`@size_of`, `@align_of` and `@offset_of` give the layout C gives a type, in bytes, for the sizes and offsets C asks for, such as those of a vertex buffer:

```
struct Vertex { pos: [f32; 2], uv: [f32; 2] }

const STRIDE = @size_of(Vertex)       // 16, C's sizeof(Vertex)

upload(verts, verts.len * @size_of(Vertex))
attribute(1, 2, STRIDE, @offset_of(Vertex, uv))   // C's offsetof(Vertex, uv)
```

- `@size_of(T)` and `@align_of(T)` take a type, written as in a declaration, such as `ptr[u8]`, `Pair[u8, f64]` or `[f32; 4]`. `@offset_of(T, field)` takes a type and one of its fields, and a field of a field is written `bounds.max.y`.
- The type must be plain data: a number, `bool`, `ptr`, or a struct or fixed array of these. A type parameter has no layout until the function is used with a type, so it is not accepted.
- Each is worked out when the program is compiled, so it can be used in a `const` and as an array length. Like a literal, it has the integer type the context wants, such as an `i32` parameter of an `extern fn`, and is an `i64` otherwise, so it multiplies with `.len` without `as`.
- The size includes the padding at the end, so `n * @size_of(T)` is the size of `n` elements of a `Vec[T]` or a `[T; n]`.
- `@` in front of a name means the compiler does something itself, as it does in front of an attribute such as `@packed`. These three, and `@min_of` and `@max_of` (see [Integer bounds](#integer-bounds)), are the only ones used in expressions, and they need no import.

## Type inference

Inference flows from the context into an expression and never from later code:

- A `let` or `var` without an annotation takes the type of its initializer.
- A numeric literal takes the type its context requires, such as a parameter type, a field type or the other operand. Without one, an integer literal is `i64` and a float literal is `f64`. An integer literal converted with `as` that is too large for an `i64` is a `u64`, so `0xc004000000000000 as u64` works.
- A generic call or constructor uses the required type for any type parameter its arguments leave open.
- A closure takes its parameter types from the type its context requires, and its return type from there or from its first `return`.
- A `[...]` literal becomes a fixed array when the required type is one, and is a `Vec` otherwise. An empty `[]` becomes a `Map` when the required type is one.
- An `if` or `match` used as a value takes its type from the required type, or else from its first branch that can say one: not `Option.None`, `[]` or `Result.Ok(x)`, and not a number literal when another branch is, say, a variable. So `if c { Option.None } else { Option.Some(x) }` needs no type written. `if c { Result.Ok(1) } else { Result.Err("x") }` does, as each branch gives only half of it.
- A `[...]` literal takes its element type from the required type, or else from its first element. A number literal first takes the type of the first later element that has one of its own, as an argument does in a call: `[0, half]` with an `f32` `half` is a `Vec[f32]`.
- A `[key: value]` literal takes the types of its keys and values from the required type, or else from its first entry.

## Built-ins

- `print(x)` prints a number, a bool or a `String`, followed by a newline. Any other value is printed as its `str` gives it:

  ```
  fn str(p: Point): String {
      return "(" + p.x.str() + ", " + p.y.str() + ")"
  }

  print(Point { x: 1, y: 2 })     // (1, 2)
  ```

  The `str` is found as `==` finds `eq`: in the package of the type, or through a bound. The prelude's trait `Str` requires `fn str(x: Self): String`, which the numbers, `bool` and `String` meet, so `T: Str` allows `print` on a `T`. A `Vec`, a `Map`, an `Option` or a `Result` has one when what it holds does, and gives the text as a literal is written, each value by its own `str`: `[1, 2]`, `[a: 1]`, `Option.Some(3)`, `Result.Err(bad)`. A `String` inside one is not quoted. A fixed array prints as a `Vec` does, but does not meet `T: Str`. `Shared`, `Weak` and functions have none.
- `assert(cond)` and `assert_eq(a, b)` trap when the condition is false or the values differ; see [Tests](#tests).
- `print`, `assert` and `assert_eq` are declared in the prelude, as `@builtin fn print[T: Str](x: T)`, `@builtin fn assert(cond: bool)` and `@builtin fn assert_eq[T: Eq](a: T, b: T)`, and can be called as methods, as in `x.print()`. The compiler writes each call in place instead of calling a function: that is how `print` takes a number as it is, how a failed `assert` names the line of its call, and how `assert(false)` leaves like `return`. No program can declare another function with their names, and none of them can be used as a value.
- `str(x)` gives the text of a number or a `bool`, and of an `Option` or a `Result` as above; see [String](#string). It is in the prelude, with `shared`, `weak` and `upgrade`, and the helpers of `Option` and `Result`.
- `unwrap` is a `@builtin fn` that the compiler also writes in place, so that its trap names the line of the call.
- The functions of `Vec`, `String` and `Map` are in the packages `vec`, `string` and `map`; see [Vec](#vec), [String](#string) and [Map](#map). Most are written in Pithy. A `@builtin fn`, such as `push`, `pop`, `get`, `has`, `remove` and `parse_int`, is declared without a body, and the compiler implements it. A program can define functions with these names for its own types, and a trait can require them.
- `eq` and `hash` exist for most types, and `compare` for many; see [Equality and hashing](#equality-and-hashing) and [Ordering](#ordering).
- The prelude declares the types the compiler supplies, `Vec`, `String`, `Map`, `Shared`, `Weak`, `ptr` and `cstr`, with `@builtin struct`, so that each has a place in the source with what it is and the fields the compiler gives it: `len` of a `Vec`, a `String` and a `Map`, which cannot be assigned, and `value` of a `Shared` and a `ptr`. `pithy doc Vec` shows the declaration and then the package `vec`. The numbers, `bool`, `never` and fixed arrays are not declared. No program can declare a type with any of these names.
- `@builtin` is only for the standard library: `@builtin fn` declares a function the compiler implements, and `@builtin struct` a type it supplies. The compiler checks each declaration against what it supplies.

## Traps

| Trap | Cause |
| --- | --- |
| `integer overflow` | `+`, `-`, `*`, `/` or negation with a result outside the type's range |
| `division by zero` | Integer `/` or `%` by zero |
| `index out of bounds` | Indexing an array, `Vec` or `String` outside its length |
| `missing key` | `m[key]` on a `Map` that does not have the key |
| `conversion out of range` | `as` to an integer type, from a value it cannot hold or from `NaN` |
| `invalid UTF-8` | `b.utf8()` on bytes that are not UTF-8 |
| `shift out of range` | `<<` or `>>` by less than 0, or by at least the number of bits in the type |
| `this thread was joined already` | A second `join` of one thread |
| `the body of a parallel loop cannot wait for another thread` | `join`, or `recv` on a channel, in the function given to `par_map` or `par_each` |
| `the system cannot start another thread` | `thread.spawn` when the system is out of threads or memory for one |
| `borrow conflict` | Using the value of a `Shared`, or a global, while a `mut` borrow of it is in progress |
| `stack overflow` | Calls nested too deeply for the stack, as in a recursion that does not end. Reported at the function that could not start |
| `zero byte in C string` | A `String` that contains a zero byte, passed as a `cstr` |
| `out of memory` | An allocation failed |
| `the loop's function called its body again after the body ended the loop` | A function that a [`for` loop](#loops-over-your-own-types) calls went on calling its body after it returned `false` |
| `assertion failed` | An `assert` whose condition is false, or an `assert_eq` whose values differ |
| `` `unwrap` of `Option.None` `` | `unwrap` on a `None` |
| `` `unwrap` of a `Result.Err` `` | `unwrap` on an `Err`, which is shown under the message |

## Not implemented yet

- Values that several threads can change.
- A `const` that is a `Map`, a `const` inside a function, and a global whose first value is computed.
- For strings: interpolation such as `"{x}"`.
- A part that can be stored or returned without a copy of its elements.
- A trap inside a function of the standard library, such as `s.trim()[..n]`, names the library's line rather than the caller's.
- Calling a function value that has no name, as in `make()(1)`.
- Calling Pithy from C.
- Type parameters on a trait.
