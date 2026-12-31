# Pithy quick reference

Pithy is a small language that compiles to C. Every type is a value, parameters borrow, and changing a caller's value is marked `mut` at both ends. This page is the language in brief, for writing code straight away. `pithy doc language` is the full guide, and `pithy doc vec`, `pithy doc string`, `pithy doc os` and so on list each package's functions. The `pithy` blocks below are one program, which the compiler's tests build.

`pithy run [file | dir] [-- args]` compiles and runs, `pithy build` writes an executable, `pithy test [dir]` runs `@test` functions, `pithy check [file | dir]` reports every compile error, test files included, without building, and `pithy fmt [file | dir]` formats files in place. With no file or directory, each works on the current directory. A build is quick and can be debugged with `gdb` at the Pithy lines; `--release` optimises it instead, and `--fast` optimises a little and stays quick to build.

## Where Pithy differs from what you may expect

- **No methods inside types.** Functions are declared at the top level. `x.f(a)` means `f(x, a)`: both find `f` among the names the file can see and in the package that declares `x`'s type, so `v.push(x)`, `push(mut v, x)` and your own `v.total()` all work without an import. If both places have an `f` that takes `x`, the call is an error: rename yours, or write `geom.f(x)`. A `ptr[T]` belongs to `T`'s package, so a C object behind a `ptr[Device]` takes method calls, `device.release()`.
- **Type parameters use square brackets:** `Vec[T]`, `fn first[T](v: Vec[T]): Option[T]`. Type arguments are never written on a call or a struct literal: write `make(1)` and `Box { item: 1 }`. When the arguments do not settle them, give the type on the variable: `let b: Box[i64] = empty()`.
- **A variant always has its enum's name,** as `Option.Some(x)`, `Option.None` or `Result.Err(e)`, in patterns too.
- **A package is a directory, with no package clause.** Another package's names have its name in front: `geom.Point`, `geom.area(p)`, and `geom.Shape.Circle(r)` in patterns too. The exception is a name listed in the import, as in `import "game/geom" { Point }`.
- **`let` is read-only and `var` is mutable.** A parameter is a read-only borrow. To change the caller's value, write `mut` on the parameter and at the call, as in `fn grow(mut p: Point)` and `grow(mut p)`. Method syntax, `p.grow()`, needs no marker.
- **Assignment copies.** `Vec`, `String` and `Map` share their buffer until one copy changes. `Shared[T]` is the one type whose copies reach the same value; see [Shared, Weak and drop](#shared-weak-and-drop).
- **A function type on a parameter is lent for the call.** `f: fn(T)` can be called or passed on, not stored or returned. To keep it, declare the parameter `f: escaping fn(T)`; nothing is written at the call.
- **`_` discards.** `let _ = try check(x)` evaluates the value and releases it, and can be written any number of times; `_` is never a variable.
- **Functions give their value with `return`.** The last line of a function is not its value. The last line of a branch of an `if` or a `match` is.
- **Nothing needs to follow a line that always leaves.** `return`, `break`, `continue`, `assert(false)`, a call to a function that returns `never`, and a `while true` with no `break` all leave, so `else { assert(false) }` needs no `return` after it, and neither does a function that ends in `while true`.
- **No `null`, exceptions, `while let` or `?`.** Use `Option`, `Result`, `let Pattern = value else { ... }`, `if let Pattern = value { ... }` (`if mut` to change the value inside), `match` and `try e`. Their only helpers are `is_some` and `is_none`, `is_ok` and `is_err`, `unwrap_or(x)`, `unwrap()`, which traps at its line, and for an `Option` `or_else(fn() { return other() })`, which tries another when it is `None`; there is no `map` or `expect`.
- **`for i in 0..n`** leaves out `n`. There is no `..=`, and `3..0` is empty. Outside `for`, a range takes part of a `Vec`, a `String` or a fixed array: `v[a..b]`, `v[a..]` or `v[..b]`. As a value, `let r = a..b` is a `Range`, with `start` and `end`, both `i64`: `v[r]` is the part and `for i in r` counts. Keep a range where keeping a part would copy it.
- **A part `v[a..b]` costs nothing when it is only read** where it is written: passed to a parameter that is not `mut` (including as the receiver, `line[1..].trim()`), looped over, compared, used as a `Map` key (`counts[line[a..b] else 0] += 1`), appended or joined (`out += line[a..b]`), or read with `.len` or `[i]`. Stored (a field, a `push`, a `return`), it is a copy. `let rest = line[1..]` is a copy too, but a free one while `rest` is only read and `line` does not change. It is read-only, and a part of a `String` traps if either end falls inside a character. A fixed array works wherever a `Vec` is wanted: passed or compared the same way, without a `Vec` being made, and copied where it is stored. A `[...]` is passed the same way, and a string literal is read the same way, from static memory, so `s += "!"` allocates nothing new.
- **Operators** are the usual ones: `!`, `&&` and `||` on `bool`, `==` on any type with `eq` (including `Option`, `Result`, `String` and `Vec`), `<` on any type with `compare` (including `String` and `Vec`, but not `Option` or `Result`), `& | ^ << >>` on integers, and `+% -% *%`, which wrap around instead of trapping on overflow, for hashes and random numbers. `+ - * / %` and unary `-` on a struct or an enum call `op_add`, `op_sub`, `op_mul`, `op_div`, `op_rem` and `op_neg` from its type's package: `fn op_mul(v: Vec2, k: f32): Vec2` makes `v * 2.0` work, and `v *= 2.0` with it.
- **No conversion is implicit.** Write `n as f64`; `as` traps when the value does not fit an integer type, and rounds between `f32` and `f64`. Integer overflow traps. `/` and `%` round toward zero, so `-7 % 3` is `-1`.
- **A `String` is UTF-8 bytes.** `s[i]`, `s.len` and `for b in s` count bytes and give `u8`s, `'a'` is a `u8`, and there is no `char`; `s.chars()` counts characters. Build text with `+=`, or collect bytes in a `Vec[u8]` and convert it with `b.utf8()`; `s.bytes()` goes the other way. `as` converts only numbers and pointers. The escapes are `\n`, `\t`, `\r`, `\0`, `\\`, `\"` (`\'` in a character), `\x41` up to `\x7f`, and `\u{e9}` for any character.
- **`print` takes any type with a `fn str(x: T): String`.** The numbers, `bool`, `String`, and a `Vec`, `Map`, `Option` or `Result` of them have one; give your own types one.
- **Not in the language yet:** string interpolation, formatting a float to a fixed number of decimals, tuples (use a struct), and trait objects or lists of mixed types (use an `enum`, or a struct of closures).

## Declarations

```pithy
import "os"

const LIMIT = 10 // an i64; a constant is worked out when compiling
const NAME = "demo"
const COMMANDS = ["add", "list"] // a Vec[String], built once and shared

struct Point { x: f64, y: f64 }

struct Style { width: i64 = 1, name: String = "plain" } // a literal can leave these out: `Style { width: 2 }`

enum Shape {
  Circle(Point, f64)
  Rect(Point, Point)
  Empty
}

var calls = 0 // a global; `var calls: i32 = 0` gives it another type
```

Declarations can come in any order. A statement ends at the end of its line.

## Functions and borrowing

```pithy
fn grow(mut p: Point, by: f64) {
  p.x += by
  p.y += by
}

fn demo_borrowing() {
  var p = Point { x: 1.0, y: 2.0 }
  grow(mut p, 0.5) // `mut` at the call as well
  p.grow(0.5)      // method syntax: no marker
  var q = p        // a copy
  q.x = 0.0        // p is unchanged
  print(p.x)
  calls += 1
}
```

Two `mut` arguments of one call cannot overlap, so `swap(mut v[i], mut v[j])` is an error.

Functions can share a name when they differ in their number of parameters or in the type of any of them, so `op_mul(a: Vec2, k: f32)` and `op_mul(a: Vec2, b: Vec2)` can both exist. The return type does not count.

## Control flow and patterns

```pithy
fn area(s: Shape): f64 {
  return match s {
    Shape.Circle(_, r) => 3.14159 * r * r
    Shape.Rect(a, b) => (b.x - a.x) * (b.y - a.y)
    Shape.Empty => 0.0
  }
}

fn demo_control(n: i64) {
  if n < 0 {
    print("negative")
  } else if n == 0 {
    print("zero")
  }
  var i = 0
  while i < 3 {
    i += 1
  }
  for j in 0..n {
    if j == 2 { continue } // `break` and `continue` work in `for` and `while`
    if j == 5 { break }
  }
  var lines = 0
  while true { // a loop that ends only by `break` or `return`
    lines += 1
    if lines == 3 { break }
  }
  let parity = if n % 2 == 0 { "even" } else { "odd" }
  print(parity)
  match n {
    0 | 1 => print("small")
    LIMIT => print("the limit")
    _ if n > LIMIT => print("big")
    _ => {}
  }
  var s = Shape.Circle(Point { x: 0.0, y: 0.0 }, 1.0)
  match mut s {
    Shape.Circle(_, r) => r *= 2.0 // `match mut`: bindings are the values themselves
    _ => s = Shape.Empty
  }
  if let Shape.Circle(_, r) = s { // runs only when it matches; `r` is a copy bound here
    print(r)
  }
  if mut Shape.Circle(_, r) = s { // `if mut`: `r` is the value itself; there is no `if var`
    r += 1.0
  }
  let Shape.Circle(centre, r) = s else { return } // the else must leave; always `let`, never `var`
  print(centre.x + r)
}
```

- The arms of a `match` must cover every value. An arm is a block or one statement, and can have a guard, `if condition`.
- In a pattern, a name inside a variant's parentheses binds a value. A name alone is a constant, never a new variable: write `_` to match anything.
- `|` alternatives cannot bind names. A long list can go on to the next line, before or after a `|`.

## Vec, Map and String

```pithy
fn demo_collections() {
  var v = [3, 1, 2] // a Vec[i64]
  v.push(4)
  v.sort()
  let Option.Some(top) = v.pop() else { return }
  for x in v { print(x) }
  for mut x in v { x *= 2 }
  for i, x in v { print(i.str() + ": " + x.str()) } // the index, from 0
  print(v.len + top)          // `len` is a field, with no ()
  let cells: [u8; 4] = [0; 4] // a fixed array only when its type says so
  print(cells.len)

  var ages: Map[String, i64] = []
  ages["ann"] = 31       // adds or replaces
  ages["bo" else 0] += 1 // a missing key starts at 0
  print(ages["ann"])     // traps if the key is missing
  let Option.Some(bo) = ages.get("bo") else { return }
  for name, age in ages { print(name + ": " + age.str()) } // in no set order
  var names = ages.keys() // a Vec[String]; `values()` gives the values
  names.sort()
  print(ages.has("cy") || bo > 0 || ages["cy" else 0] > 0) // `else` also reads a missing key
  print(v[1..].contains(3))   // a part read in place: no copy
  let tail = v[1..]           // stored: a new Vec
  print(tail.len)
  let big = v.filter(fn(x) { return x > 2 }) // a new Vec
  v.retain(fn(x) { return x != 2 })          // removes in place
  print(v.any(fn(x) { return x < 0 }) || v.all(fn(x) { return x > 0 })) // stop once known
  let texts = v.map(fn(x) { return x.str() }) // a new Vec[String]
  print(texts.join(", "))
  print(big.len + v.len)
}

fn demo_strings() {
  var s = "  width = 40 "
  s += "!"
  let parts = s.split("=") // ["  width ", " 40 !"]
  for part in s.split_each("=") { print(part.trim()) } // the same parts, with no copies
  let at = s.split_ranges("=") // [0..8, 9..14], where they are: s[at[1]] is read in place
  let Option.Some(w) = parts[1].trim()[..2].parse_int() else { return }
  print("w is " + w.str())
  print(s.upper() + s.lower()) // Unicode's rules; `ascii_upper` changes only a-z
  var digits = 0
  for b in s {               // a String's elements are bytes, `u8`s
    if b >= '0' && b <= '9' { digits += 1 }
  }
  print(digits)
  let first = [s[2]].utf8()    // one byte as a String
  print(first + s[3..7])       // s[a..b] and s[i] trap when out of bounds
  print(s.contains("40") && s.trim().starts_with("w"))
  print("ann".pad_end(6) + 42.str().pad_start(4)) // "ann     42": widths in characters
  print(7.str().pad_start(2, "0")) // "07"
  // 5 characters and 6 bytes:
  print("héllo".chars() + "héllo".len)
  print("tab\there, quote \" and \x41")
}
```

The functions of each package are listed at the end of this page. What their names do not say:

- `join` is in `vec`, since it is called on a `Vec[String]`: `parts.join(", ")`.
- `s.find(sub)` and `v.find(x)` give an `Option[i64]`, the index of the first match, and `get` on a `Map` an `Option` of the value.
- `sort` and `sort_by` keep equal elements in order.
- `Option` and `Result` have no `<`: say where `None` goes with `sort_by`.

## Errors

```pithy
enum ParseError {
  Empty
  Bad(String)
}

fn parse(text: String): Result[i64, ParseError] {
  if text.len == 0 { return Result.Err(ParseError.Empty) }
  let Option.Some(n) = text.parse_int() else { return Result.Err(ParseError.Bad(text)) }
  return Result.Ok(n)
}

fn sum(a: String, b: String): Result[i64, ParseError] {
  let x = try parse(a) // gives back the Err; `from` converts it when the types differ
  let y = try parse(b)
  return Result.Ok(x + y)
}

enum AppError {
  Io(os.Error)
  Parse(ParseError)
}

// `try` converts an error with a `from` in the package of either type.
fn from(e: os.Error): AppError { return AppError.Io(e) }

fn from(e: ParseError): AppError { return AppError.Parse(e) }

fn load(path: String): Result[i64, AppError] {
  let text = try os.read_file(path) // an os.Error becomes an AppError
  return Result.Ok(try parse(text.trim()))
}

fn save(path: String, text: String): Result[(), os.Error] {
  try os.write_file(path, text) // `()` is "nothing to give back"
  return Result.Ok(())
}

fn fail(msg: String): never {
  os.eprint(msg)
  os.exit(1)
}

fn demo_errors() {
  match sum("1", "x") {
    Result.Ok(n) => print(n)
    Result.Err(ParseError.Bad(t)) => print("bad: " + t)
    Result.Err(ParseError.Empty) => print("empty")
  }
  let Result.Ok(n) = parse("7") else { fail("no number") }
  print(n)
  match load("/no/such/file") {
    Result.Err(AppError.Io(e)) => print("io error: " + e.message)
    _ => {}
  }
}
```

`try` on an `Option` gives back `None` from a function that returns an `Option`. On a `Result` whose error type differs from the function's, it calls `fn from(e: E): F`, found in the package of either type. It never converts an `Option` into a `Result`; use `let ... else` for that, whose `else` can end in a call that returns `never`, as `fail` does.

## Generics, traits and closures

```pithy
fn count_if[T](v: Vec[T], pred: fn(T): bool): i64 {
  var n = 0
  for x in v {
    if pred(x) { n += 1 }
  }
  return n
}

trait Area {
  fn area(s: Self): f64
}

fn total[T: Area](items: Vec[T]): f64 {
  var sum = 0.0
  for item in items { sum += item.area() }
  return sum
}

// `Shape` meets `Area` by having the function: there is nothing to declare.

// `T: Int` is any integer type, and `T: Signed` any signed one. The body is
// written as for one integer type; `@min_of(T)` and `@max_of(T)` are its range.
fn clamp_byte[T: Int](x: T): T {
  return if x > 127 { 127 } else { x }
}

fn str(p: Point): String {
  return "(" + p.x.str() + ", " + p.y.str() + ")"
}

struct Version { major: i64, minor: i64 }

// Order is `enum Order { Less Equal Greater }`.
fn compare(a: Version, b: Version): Order {
  return a.major.compare(b.major).then(a.minor.compare(b.minor))
}

struct Box[T] { item: T }

fn boxed[T](x: T): Box[T] {
  return Box { item: x } // no type arguments on the literal
}

struct Button { label: String, on_click: fn(i64): String } // a stored function

fn set_handler(mut b: Button, f: escaping fn(i64): String) {
  b.on_click = f // only an `escaping` parameter can be stored
}

struct Bag { items: Vec[i64] }

// `for x in bag.big()` calls `big(bag, body)` with the loop's body, which
// returns `false` once the loop stops, at a `break` or a `return`.
fn big(b: Bag, body: fn(i64): bool) {
  for x in b.items {
    if x > 4 && !body(x) { return }
  }
}

fn first_big(b: Bag): i64 {
  for x in b.big() {
    return x // returns from `first_big`, as in any loop
  }
  return -1
}

fn counter(): fn(): i64 {
  let n = shared(0)
  return fn() {
    n.value += 1
    return n.value
  }
}

fn demo_generics() {
  var seen = 0
  let big = count_if([1, 5, 9], fn(x) {
    seen += 1 // a closure passed to a call can change the variables around it
    return x > 4
  })
  print(big + seen)
  print(first_big(Bag { items: [1, 5, 9] }))
  print(total([Shape.Empty, Shape.Circle(Point { x: 0.0, y: 0.0 }, 1.0)]))
  print(Point { x: 1.0, y: 2.0 }) // uses `str`
  // `<` uses `compare`
  print(Version { major: 1, minor: 2 } < Version { major: 1, minor: 3 })
  let next = counter()
  next()
  print(next())
  let b: Box[String] = boxed("x") // a type, when one is needed, goes on the variable
  print(b.item)
  var button = Button { label: "ok", on_click: fn(n) { return "clicked" } }
  button.set_handler(fn(n) { return "clicked " + n.str() })
  print(button.on_click(2))
  var words = ["b", "a"]
  words.sort_by(fn(x, y) { return y.compare(x) })
}
```

- A closure passed to a plain `fn(...)` parameter is lent for the call, and can change the variables around it. One that is stored or returned, through a field, a variable, a return type or an `escaping` parameter, copies what it captures and cannot change it. For state that it can change, capture a `Shared`, as `counter` does.
- `for x in c.f(a)`, where `f` takes one more argument, a function that returns `bool`, calls `f(c, a, body)` with the loop's body, so a type of your own can be looped over. `break`, `continue` and `return` in the body work as in any loop. `for id, m in c.each_id()` takes a `fn(Id, M): bool`, and `for mut m in c.each_mut()` a `fn(mut M): bool`.
- A function's name is a value: `v.sort_by(rank)`, `let f = double`. A generic one, or a name several functions share, such as `str`, needs its type from the context: `let f: fn(i64): String = str`.
- A type can contain itself, as in `enum Expr { Num(i64) Add(Expr, Expr) }`: the compiler adds the boxes, and no `Shared` is needed.
- A struct or enum gets `==` and `hash` written by the compiler, and `<` only from a `compare` of its own. `eq`, `hash`, `compare`, `str`, `drop`, `from` and the operators' `op_add`, `op_sub`, `op_mul`, `op_div`, `op_rem` and `op_neg` for a type go in the type's package, without `pub`: every package finds them.

## Shared, Weak and drop

```pithy
struct Conn { id: i64, queries: i64 }

fn drop(mut c: Conn) {
  print("closing " + c.id.str())
}

struct Node { name: String, parent: Option[Weak[Node]], kids: Vec[Shared[Node]] }

fn demo_shared() {
  let c = shared(Conn { id: 1, queries: 0 }) // a type with `drop` lives only in a Shared
  let alias = c                              // the same box
  alias.value.queries += 1                   // `.value` is the way in
  print(c.value.queries)

  let root = shared(Node { name: "root", parent: Option.None, kids: [] })
  let kid = shared(Node { name: "kid", parent: Option.Some(weak(root)), kids: [] })
  root.value.kids.push(kid)
  let Option.Some(w) = kid.value.parent else { return }
  let Option.Some(parent) = upgrade(w) else { return } // None once the box is gone
  print(parent.value.name)
  {
    let temp = shared(Conn { id: 2, queries: 0 })
    print(temp.value.id)
  } // a block's variables end at its `}`, so this prints "closing 2"
} // the last handle to `c` goes here, so its `drop` prints "closing 1"
```

- `shared(value)` puts a value in a box, and every copy of the handle reaches that box. `s.value` reads and changes what is inside.
- A `Weak[T]`, from `weak(s)`, does not keep the box alive. `upgrade(w)` gives `Option.Some` of a `Shared`, or `Option.None` once the last `Shared` is gone. Boxes that point at each other in a ring are never freed, and no `drop` runs for anything in them, so make one direction `Weak`: in a graph of rooms, a child's link to its parent, or every link, with the boxes owned by one `Vec`.
- `drop(mut x: T)` runs by itself, once, when the last handle to a box holding a `T` goes: at the end of a block, or when a variable or field gets another handle. A `{ ... }` block on its own ends its variables early. A value of a type with a `drop` can only be made inside `shared(...)` and kept in the box; `let v = s.value` gives a read-only copy of it and keeps the box until the block ends. The program never calls `drop`.
- Using a box's value while a `mut` borrow of it is in progress traps with `borrow conflict`.

## Threads

```
import "thread"

fn total(v: Vec[i64]): i64 {
  var sum = 0
  for x in v { sum += x }
  return sum
}

fn demo_threads() {
  let numbers = [1, 2, 3]
  let t = thread.spawn(fn() { return total(numbers) }) // `numbers` is moved: this is its last use
  print(t.join()) // waits, and gives the result: 6
}
```

- What the closure uses is sent to the thread, moved if this was its last use and otherwise copied in full. To change it there, `var mine = numbers` first, and return it.
- A `Shared`, a function or a `ptr` cannot be sent, and a thread cannot use a mutable global. Generic code needs `T: Send`.
- `let c: thread.Chan[Job] = thread.chan()` is a queue between threads, which can be captured or sent. `c.send(x)` moves `x` at its last use, `c.recv()` waits and gives an `Option`, `c.try_recv()` does not wait, and `c.close()` makes `recv` give `None` once it is empty. To change what came out without a copy, `var mine = job` and change `mine`.
- `v.par_map(fn(x) { return work(grid, x) })` is `map` on all cores, and `v.par_each(fn(i, mut x) { x.pos += wind[i] })` changes each element in place, with its index. The body reads what is around it without copying, but cannot change it, use a `Shared` or a mutable global, or wait for a thread.
- Keep the `Thread` and `join` it once. If its last handle goes without a `join`, the thread is cancelled, which it sees only by asking `thread.cancelled()`, and waited for.

## The program

```pithy
fn main(args: Vec[String]): i32 {
  if args.len > 1 && args[1] == "--help" {
    print("usage: " + args[0] + " [name]")
    return 0
  }
  demo_borrowing()
  demo_control(7)
  demo_collections()
  demo_strings()
  demo_errors()
  demo_generics()
  demo_shared()
  print(area(Shape.Rect(Point { x: 0.0, y: 0.0 }, Point { x: 2.0, y: 3.0 })))
  let Result.Ok(_) = save("/dev/null", NAME) else { return 1 }
  let Option.Some(home) = os.env("HOME") else { return 1 }
  print(home.len > 0)
  return 0
}
```

- `main` takes nothing or `args: Vec[String]`, and returns nothing or an `i32` exit status.
- `os.read_line()` gives an `Option[String]` without its `\n` or `\r\n`, `None` at the end of input, so a loop over input is `while true { let Option.Some(line) = os.read_line() else { break } ... }`. `os.read_stdin()` gives all the input that is left, as a `Result[Vec[u8], os.Error]`.
- `s.parse_int()` gives `None` for a number too large for an `i64`, as for text that is not a number.
- A function of `os` that can fail gives a `Result[_, os.Error]`, as `os.read_file(path)` gives a `Result[String, os.Error]`; `e.message` describes the error.
- `print` adds a newline and `os.write_stdout(text)` does not. `os.eprint(text)` writes a line to standard error.
- The integer `min`, `max` and `abs` are `math.min(a, b)` and so on, with `import "math"`.
- To find out whether arithmetic overflows rather than trap, `math.checked_add(a, b)`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem` and `checked_neg` give an `Option`, `None` where the operator would trap; `math.checked_div(x, 0)` is `None` too.

## Packages and tests

```text
shop/pithy.mod                     module shop
shop/main.pithy                    import "shop/inventory"
                                   let inv = inventory.new_inventory()
                                   match err { inventory.StockError.Empty => ... }
shop/inventory/inventory.pithy     pub struct Inventory { items: Map[String, Item] }
                                   pub fn new_inventory(): Inventory { ... }
shop/inventory/inventory_test.pithy
                                   @test fn adds() { assert_eq(add(1, 2), 3) }
```

- A package is a directory, and its name is the directory's. Imports come before the other declarations of a file.
- `pithy.mod` at the project's root is one line, `module shop`. The package in `shop/inventory` is imported as `import "shop/inventory"` and used as `inventory.Name`.
- **Each file has its own imports,** as in Go, so a file's dependencies are listed at its top, and it can be read, moved or deleted without editing another file. A package imported in `main.pithy` must be imported again in any other file that uses it. Inside a package, its own names are written alone: `Inventory`, not `inventory.Inventory`.
- `pub` makes a declaration visible to other packages. A struct's fields are each `pub` on their own: `pub struct Sale { pub units: i64, price: i64 }` shows `units` and hides `price`.
- A `*_test.pithy` file is part of its directory's package, so it needs no import of it and can call private functions.
- `pithy run shop` runs the program. `pithy build` inside `shop` writes the executable `./shop`, named by the module in `pithy.mod`, whatever the directory is called; a package below the root is named by the last part of its import path, and a directory outside a project by its own name. `-o path` names it, and is needed when a subdirectory already has that name. A directory with no `main` is a library package: it is built only as part of a program that imports it.
- A test's name is not one of the package's, so `@test fn add()` can test `add`.
- `pithy test shop` runs the tests in the `*_test.pithy` files of every package in `shop` and below it, several tests at once, `pithy test shop/inventory/inventory_test.pithy` those of one file, and `--filter word` only those whose names contain `word`. Each test runs in its own process, so no two should write the same file. `assert(cond)` and `assert_eq(a, b)` fail a test.
- `pithy dead shop` lists the declarations that no `main` and no test in the project uses, and those that only tests use.
- `pithy run --copies shop` lists, after the program ends, the lines that copied a shared `Vec`, `String`, `Map` or box by writing to it, with how often and how many bytes; `pithy test` takes `--copies` too. Use it when a program is slower than expected: `var list = m[k]`, `list.push(x)`, `m[k] = list` copies the list each time, and `m[k].push(x)` does not.
- `pithy check shop` reports the compile errors of every package in `shop` and below it, with their test files, and builds nothing. A library package needs no `main` for it.
- `pithy fmt shop` formats every `.pithy` file below `shop`, so give sample inputs for a program you write another extension.
- The standard packages are imported by name: `import "os"`, `"math"`, `"thread"`, `"time"`. `Vec`, `String` and `Map` functions need no import.
