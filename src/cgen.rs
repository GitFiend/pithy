//! Emits C11 from the IR. Needs GCC or Clang for the overflow builtins.
//!
//! A program is several C files, compiled apart, in parallel, and linked:
//! one for the functions of each of the program's source files, a main one
//! with `main`, the standard library's functions and the state the files
//! share, and one for the C side of the standard library. Each but the last
//! starts with the runtime and the declarations its code needs, which
//! `cdecls.rs` picks: types, prototypes of functions, and helpers. Helpers
//! stay `static`, so each file has its own copy to inline. A change to a
//! function changes only its file's C, and one to a constant or a type only
//! the C of the files that reach it, so only those are compiled again.
//!
//! Every user name is prefixed (`p_` functions, `P_` types, `f_` fields,
//! `v_` variants) or suffixed with its local id, so no source name can
//! collide with a C keyword, macro or library function. Each instance of a
//! generic type or function gets its own C name.
//!
//! A `Vec[T]` is a pointer to a buffer `{ count, len, cap, data, items[] }`,
//! null when empty, whose `data` points at its own `items`. A view of part
//! of a buffer, `v[a..b]`, is a pointer to a header on the stack, whose
//! `data` points into the other buffer and whose `count` is
//! `PITHY_BORROWED`: `release` leaves it alone, and `retain`, which runs
//! where a value is stored, gives the handle a buffer of its own instead,
//! so a stored part is a copy. A string literal is a header of the same
//! kind whose `data` points at the literal's static bytes. For every type that holds such a pointer the emitter writes a
//! `retain` and a `release` function, and for every `Vec` type its operations.
//! A `String` is a `Vec[u8]` in C: it has the same C type and shares those
//! functions, and adds a few of its own.
//!
//! An `Rc[T]` is a pointer to a box `{ count, value }`, never null.
//!
//! A `Shared[T]` is a pointer to a box `{ count, weak, busy, value }`, never
//! null, and a `Weak[T]` is a pointer to the same box. `count` is the number
//! of `Shared` handles and `weak` the number of `Weak` ones, plus one while
//! any `Shared` is left. The value is released when `count` reaches zero and
//! the box is freed when `weak` does. `busy` is set while a `mut` borrow
//! points into the value, and every other use of the value then traps.
//!
//! A `Map[K, V]` is a pointer to one allocation, null when empty: a header
//! `{ count, len, cap }`, then one control byte per slot, then `cap` slots of
//! `{ key, value }`. `cap` is a power of two. A control byte is zero for an
//! empty slot and otherwise holds seven bits of the key's hash, so a lookup
//! reads the control bytes and compares a key only where those bits match.
//! An entry sits in the first free slot at or after the one its hash points
//! to, and removing an entry moves later ones back, so a lookup can stop at
//! the first empty slot.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::rc::Rc;

use crate::ast::{BinOp, UNIT};
use crate::cdecls::Decls;
use crate::ir::*;
use crate::types::*;

const RUNTIME: &str = include_str!("runtime.h");

/// What a program that counts its copies has after the runtime.
const COPIES: &str = include_str!("copies.h");

/// The C of a program, as the text of the files it is compiled from.
pub struct CProgram {
  /// The runtime, with the program's name and the names of its files.
  prelude: String,
  /// The C side of the standard library's packages the program uses. With
  /// the prelude, it is a file of its own, the one that defines the state
  /// of the runtime. It seldom changes, so it is seldom compiled.
  std_c: String,
  /// The types, the prototypes and the helpers, after the prelude. Every
  /// file but the first starts with those it needs, so each function they
  /// define is `static inline`: a C compiler leaves out one that a file does not use,
  /// where it compiles every plain `static` one, in every file.
  decls: String,
  /// The code of each of the other files, with a name for it: `main`
  /// first, then the functions of each source file that has any.
  parts: Vec<(String, String)>,
  /// The name of each source file, in the order a trap's place counts them.
  pub sources: Vec<String>,
}

impl CProgram {
  /// The text of each C file.
  pub fn files(&self) -> Vec<String> {
    let first = format!("#define PITHY_MAIN_PART\n{}{}", self.prelude, self.std_c);
    let decls = Decls::new(&self.decls);
    let rest = self
      .parts
      .iter()
      .map(|(_, code)| format!("{}{}{code}", self.prelude, decls.needed_by(code)));
    std::iter::once(first).chain(rest).collect()
  }

  /// The whole program as one C file, as `emit-c` prints it.
  pub fn single(&self) -> String {
    let mut text = format!(
      "#define PITHY_MAIN_PART\n{}{}{}",
      self.prelude, self.std_c, self.decls
    );
    for (name, code) in &self.parts {
      write!(text, "\n// {name}\n{code}").unwrap();
    }
    text
  }
}

/// The program's source files, as the C refers to them.
pub struct Sources<'a> {
  /// The name of each file, in the order the source map has them, which
  /// traps show.
  pub names: &'a [&'a str],
  /// Where each function is declared, packed as `Stmt::line` is.
  pub fn_locs: &'a [u32],
  /// For a debugger: the path of each file, which `#line` gives for every
  /// line of a function's C. `None` leaves `#line` out.
  pub line_files: Option<&'a [String]>,
  /// Whether the program counts the shared buffers it copies.
  pub copies: bool,
}

/// Whether a function takes and gives only numbers and `bool`s, by value.
fn passes_numbers(f: &Func) -> bool {
  let number = |ty: &Ty| matches!(ty, Ty::Int(_) | Ty::Float(_) | Ty::Bool);
  number(&f.ret) && (f.locals[..f.params].iter()).all(|l| number(&l.ty) && !l.is_pointer())
}

/// `program` names the program in traps with no line. `std_c` is the C
/// side of each package of the standard library that has one, with the
/// prefix of its symbols: it is included when the program reaches an
/// `extern fn` bound to one of them.
pub fn emit(
  program: &Program,
  program_name: &str,
  sources: &Sources,
  std_c: &[(String, &str)],
) -> CProgram {
  let files = sources.names;
  let mut g = Gen {
    p: program,
    out: String::new(),
    type_names: HashMap::new(),
    type_order: Vec::new(),
    pending: Vec::new(),
    helpers: HashMap::new(),
    fn_names: Vec::new(),
    global_names: Vec::new(),
    static_names: Vec::new(),
    used: HashSet::new(),
    boxes: HashMap::new(),
    c_fns: HashMap::new(),
    shared: String::new(),
    drain: String::new(),
    draining: String::new(),
    line_files: sources
      .line_files
      .map(|files| files.iter().map(|f| c_string(f)).collect()),
    loc: 0,
    next_loc: None,
    place_args: RefCell::new(HashMap::new()),
    copies: sources.copies,
    par: uses(program, is_loop),
    threads: uses(program, |s| {
      is_loop(s) || matches!(s, StmtKind::Let(_, Rvalue::ChanNew))
    }) || program.funcs.iter().any(|f| {
      let of_thread = |s: &String| s.starts_with(THREAD_C);
      f.spawned || f.extern_sym.as_ref().is_some_and(of_thread)
    }),
    chan_drops: HashMap::new(),
    par_runs: HashMap::new(),
    thread_runs: HashMap::new(),
    mark_lines: false,
  };
  let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
  let names: Vec<String> = files.iter().map(|f| quote(f)).collect();
  let prelude = format!(
    "#define PITHY_PROGRAM {}\n#define PITHY_LINE_BITS {}\nstatic const char *const pithy_files[] = {{{}}};\n{RUNTIME}\n",
    quote(program_name),
    crate::diag::LINE_BITS,
    names.join(", ")
  );
  let prelude = match g.threads {
    true => format!("#define PITHY_THREADS\n{prelude}"),
    false => prelude,
  };
  let prelude = match g.par {
    true => format!("#define PITHY_PAR\n{prelude}"),
    false => prelude,
  };
  let prelude = match sources.copies {
    true => format!(
      "{prelude}\n#define PITHY_COPY_SLOTS {}\n{COPIES}\n",
      crate::copies::SLOTS
    ),
    false => prelude,
  };
  let mut std_text = String::new();
  for (prefix, c) in std_c {
    let reached = program.funcs.iter().any(|f| {
      f.extern_sym
        .as_ref()
        .is_some_and(|s| s.starts_with(prefix.as_str()))
    });
    // What a thread or a channel needs is called by no `extern fn`.
    if reached || (g.threads && prefix == THREAD_C) {
      writeln!(std_text, "{c}").unwrap();
    }
  }

  // Reserve the names of local variables, so no global name can equal one.
  for f in &program.funcs {
    for id in 0..f.locals.len() {
      if f.locals[id].name.is_some() {
        g.used.insert(local_ident(f, id));
      }
    }
  }
  // Every type a function uses is the type of one of its locals.
  for f in &program.funcs {
    for l in &f.locals {
      g.define(&l.ty);
    }
  }
  for global in &program.globals {
    g.define(&Ty::Shared(Rc::new(global.ty.clone())));
  }
  g.finish_buffers();
  // The box of each global, which the main file defines. It starts with
  // the one owner that a `Shared` box has while its value exists, so no
  // handle to it ever frees it.
  let mut main_part = String::new();
  for global in &program.globals {
    let name = g.unique(format!("g_{}", global.name));
    let ty = &g.type_names[&Ty::Shared(Rc::new(global.ty.clone()))];
    writeln!(g.out, "extern struct {ty}_buf {name};").unwrap();
    writeln!(
      main_part,
      "struct {ty}_buf {name} = {{ .count = 1, .weak = 1 }};"
    )
    .unwrap();
    g.global_names.push(name);
  }

  for f in &program.funcs {
    // A function of the standard library's own C goes by its real name: Clang
    // on macOS takes the name an `asm` label gives for another function's, so
    // it would not inline the body. Only one that takes and gives numbers
    // does, as a pointer's C type can differ from the definition's.
    if let Some(sym) = &f.extern_sym
      && std_c.iter().any(|(prefix, _)| sym.starts_with(prefix))
      && passes_numbers(f)
      && g.used.insert(sym.clone())
    {
      g.fn_names.push(sym.clone());
      continue;
    }
    // A derived `eq` or `hash` is named after its type, which may be `()`.
    let mut name = format!("p_{}", f.name.replace(UNIT, "unit"));
    if f.overloaded {
      // Functions that share a name are told apart by their parameters.
      for local in &f.locals[..f.params] {
        write!(name, "_{}", g.mangle(&local.ty)).unwrap();
      }
    }
    if !f.type_args.is_empty() {
      let args: Vec<String> = f.type_args.iter().map(|t| g.mangle(t)).collect();
      write!(name, "__{}", args.join("_")).unwrap();
    }
    let name = g.unique(name);
    g.fn_names.push(name);
  }
  g.out.push('\n');
  for (id, f) in program.funcs.iter().enumerate() {
    let sig = g.signature(id, f);
    writeln!(g.out, "{sig};").unwrap();
  }
  // The helpers of a `Map` call the `hash` and `eq` of its key type, so
  // they come after the declarations above.
  g.emit_helpers();
  g.emit_statics();
  // The box of each closure that can be stored, and the function that
  // frees it. The box starts like a `struct pithy_env`.
  for (id, f) in program.funcs.iter().enumerate() {
    let Some(captures) = f.captures.as_ref().filter(|c| f.boxed && !c.is_empty()) else {
      continue;
    };
    let name = g.unique(format!("{}_env", g.fn_names[id]));
    let drop = g.unique(format!("{}_drop", g.fn_names[id]));
    let mut fields = String::new();
    let mut releases = String::new();
    for (slot, local) in captures.iter().enumerate() {
      let ty = &f.locals[*local].ty;
      write!(fields, " {} c{slot};", g.c_type(ty)).unwrap();
      // A thread has taken its captures out of the box.
      let release = match f.spawned {
        true => String::new(),
        false => g.count_call("release", ty, &format!("box->c{slot}")),
      };
      if !release.is_empty() {
        write!(releases, "\n    {release}").unwrap();
      }
    }
    let count = captures.len();
    write!(
            g.out,
            "\nstruct {name} {{ size_t count; void (*drop)(void *); void *slots[{count}];{fields} }};\n\nstatic inline void {drop}(void *p) {{\n    struct {name} *box = p;{releases}\n    free(box);\n}}\n"
        )
        .unwrap();
    g.boxes.insert(id, (name, drop));
  }
  let mut decls = std::mem::take(&mut g.out);
  // The code of each file, by the index of its source file. The standard
  // library's functions, and those of no file, go in the main file.
  let mut parts: Vec<(String, String)> = vec![("main".to_string(), String::new())];
  let mut part_of_file: HashMap<usize, usize> = HashMap::new();
  for (id, f) in program.funcs.iter().enumerate() {
    if f.extern_sym.is_some() {
      continue;
    }
    let loc = sources.fn_locs[id];
    let file = (loc >> crate::diag::LINE_BITS) as usize - 1;
    let is_std = files[file].starts_with("<std>/");
    let part = if is_std {
      0
    } else {
      *part_of_file.entry(file).or_insert_with(|| {
        parts.push((files[file].to_string(), String::new()));
        parts.len() - 1
      })
    };
    // The function's own line, until a statement gives another.
    g.loc = loc;
    g.next_loc = None;
    let sig = g.signature(id, f);
    g.out.push('\n');
    g.line(0, &format!("{sig} {{"));
    // Lines of the standard library are not marked, so that a copy made
    // there counts for the line of the program that called it.
    g.mark_lines = g.copies && !is_std;
    if g.mark_lines {
      g.line(1, "PITHY_KEEP_AT;");
    }
    // A closure reaches each variable it captured through its address.
    for (slot, local) in f.captures.iter().flatten().enumerate() {
      let (c_ty, name) = (g.c_type(&f.locals[*local].ty), local_ident(f, *local));
      let text = match f.spawned {
        true => format!("{c_ty} {name} = *({c_ty} *)((void **)env_)[{slot}];"),
        false => format!("{c_ty} *{name} = ((void **)env_)[{slot}];"),
      };
      g.line(1, &text);
    }
    if f.captures.as_ref().is_some_and(Vec::is_empty) {
      g.line(1, "(void)env_;");
    }
    g.block(f, &f.body, 1);
    g.out.push_str("}\n");
    g.loc = 0;
    let code = std::mem::take(&mut g.out);
    parts[part].1.push_str(&code);
  }
  let mut text = "\nint main(int argc, char **argv) {\n    pithy_argc = argc;\n    pithy_argv = argv;\n    pithy_stack_init();\n".to_string();
  if sources.copies {
    text.push_str("    pithy_copies_start();\n");
  }
  if let Some(init) = program.init {
    writeln!(text, "    {}();", g.fn_names[init]).unwrap();
  }
  let returns = match (&program.tests, program.main) {
    (Some(tests), _) => {
      // Each table ends in a NULL, so that neither is empty.
      g.out.push_str(TEST_RUNNER);
      g.out
        .push_str("\nstatic const char *const pithy_test_names[] = {");
      for (name, _) in tests {
        write!(g.out, "\"{name}\", ").unwrap();
      }
      g.out
        .push_str("NULL};\nstatic void (*const pithy_tests[])(void) = {");
      for (_, id) in tests {
        write!(g.out, "{}, ", g.fn_names[*id]).unwrap();
      }
      g.out.push_str("NULL};\n");
      writeln!(
        text,
        "    int32_t status = pithy_run_tests({}, pithy_test_names, pithy_tests, argc > 1 ? argv[1] : NULL);",
        tests.len()
      )
      .unwrap();
      true
    }
    (None, Some(main_id)) => {
      let main = &g.fn_names[main_id];
      let returns = program.funcs[main_id].ret != Ty::Unit;
      let status = if returns { "int32_t status = " } else { "" };
      match program.args_fn {
        Some(args_fn) => {
          let ty = &program.funcs[args_fn].ret;
          let c_ty = g.c_type(ty);
          let args = &g.fn_names[args_fn];
          writeln!(text, "    {c_ty} args = {args}();").unwrap();
          writeln!(text, "    {status}{main}(args);").unwrap();
          writeln!(text, "    {}", g.count_call("release", ty, "args")).unwrap();
        }
        None => writeln!(text, "    {status}{main}();").unwrap(),
      }
      returns
    }
    (None, None) => unreachable!("only a program for `pithy test` has no `main`"),
  };
  // Globals give up their values in the reverse of the order they got them.
  for (global, name) in program.globals.iter().zip(&g.global_names).rev() {
    let release = g.count_call("release", &global.ty, &format!("{name}.value"));
    if !release.is_empty() {
      writeln!(text, "    {release}").unwrap();
    }
  }
  text.push_str(if returns {
    "    return status;\n}\n"
  } else {
    "    return 0;\n}\n"
  });
  g.out.push_str(&text);
  // The wrappers C calls, which the files share as they share the
  // functions' declarations, `inline` as the helpers are.
  let mut wrappers: Vec<&(String, String)> = g.c_fns.values().collect();
  wrappers.sort();
  for (_, def) in wrappers {
    decls.push_str(def);
  }
  // `main` and the state come before the functions, whose every line is
  // given a Pithy line by `#line` when there are any.
  let functions = std::mem::take(&mut parts[0].1);
  let mut runs: Vec<&(String, String)> = g
    .thread_runs
    .values()
    .chain(g.chan_drops.values())
    .chain(g.par_runs.values())
    .collect();
  runs.sort();
  let runs: String = runs.iter().map(|(_, def)| def.as_str()).collect();
  parts[0].1 = format!("{main_part}{}{}{runs}{functions}", g.shared, g.out);
  CProgram {
    prelude,
    std_c: std_text,
    decls,
    parts,
    sources: files.iter().map(|f| f.to_string()).collect(),
  }
}

/// The C that runs the tests of a program built for `pithy test`. Each test
/// runs in a process of its own, so that a trap, an assertion that fails
/// included, ends only that test. Its output is shown only if it fails.
///
/// When `PITHY_TEST_RESULTS` names a file, which `pithy test` does for the
/// diagnostics log, each test that runs also writes a record there: `ok
/// <name>\n`, or `FAIL <name> <signal or 0> <length>\n` and then that many
/// bytes of the test's output. The variable is cleared before any test
/// runs, so the tests do not see it.
const TEST_RUNNER: &str = r#"
#include <errno.h>
#include <sys/wait.h>
#include <unistd.h>

static int32_t pithy_run_tests(int n, const char *const *names, void (*const *tests)(void), const char *filter) {
    int passed = 0, failed = 0, skipped = 0;
    const char *results_path = getenv("PITHY_TEST_RESULTS");
    FILE *results = results_path && *results_path ? fopen(results_path, "wb") : NULL;
    unsetenv("PITHY_TEST_RESULTS");
    for (int i = 0; i < n; i++) {
        if (filter && !strstr(names[i], filter)) {
            skipped++;
            continue;
        }
        fflush(stdout);
        fflush(stderr);
        // Empty before the fork, so a test that exits through `exit` does
        // not write the buffer a second time.
        if (results) fflush(results);
        int fds[2];
        if (pipe(fds) != 0) {
            perror("pithy test: pipe");
            return 2;
        }
        pid_t pid = fork();
        if (pid < 0) {
            perror("pithy test: fork");
            return 2;
        }
        if (pid == 0) {
            close(fds[0]);
            dup2(fds[1], STDOUT_FILENO);
            dup2(fds[1], STDERR_FILENO);
            close(fds[1]);
            tests[i]();
            fflush(stdout);
            _Exit(0);
        }
        close(fds[1]);
        size_t len = 0, cap = 4096;
        char *buf = malloc(cap);
        if (!buf) pithy_out_of_memory();
        for (;;) {
            if (len == cap) {
                cap *= 2;
                char *bigger = realloc(buf, cap);
                if (!bigger) pithy_out_of_memory();
                buf = bigger;
            }
            ssize_t r = read(fds[0], buf + len, cap - len);
            if (r < 0 && errno == EINTR) continue;
            if (r <= 0) break;
            len += (size_t)r;
        }
        close(fds[0]);
        int status = 0;
        while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
        }
        if (WIFEXITED(status) && WEXITSTATUS(status) == 0) {
            passed++;
            printf("ok    %s\n", names[i]);
            if (results) fprintf(results, "ok %s\n", names[i]);
        } else {
            failed++;
            if (results) {
                fprintf(results, "FAIL %s %d %zu\n", names[i], WIFSIGNALED(status) ? WTERMSIG(status) : 0, len);
                fwrite(buf, 1, len, results);
            }
            printf("FAIL  %s\n", names[i]);
            // The output, indented, with a line break at its end.
            bool line_start = true;
            for (size_t k = 0; k < len; k++) {
                if (line_start) fputs("      ", stdout);
                putchar(buf[k]);
                line_start = buf[k] == '\n';
            }
            if (!line_start) putchar('\n');
            if (WIFSIGNALED(status)) printf("      killed by signal %d\n", WTERMSIG(status));
        }
        free(buf);
    }
    if (results) fclose(results);
    printf("%d passed, %d failed", passed, failed);
    if (skipped) printf(", %d left out by the filter", skipped);
    printf("\n");
    return failed ? 1 : 0;
}
"#;

struct Gen<'a> {
  p: &'a Program,
  /// The C place each `Local::place_arg` temporary stands for, given to
  /// the call in its place.
  place_args: RefCell<HashMap<LocalId, String>>,
  /// Whether the program counts the shared buffers it copies, and whether
  /// the function being written says which line is running, for that.
  copies: bool,
  mark_lines: bool,
  out: String,
  /// C name of every struct, enum, array and `Vec` type defined so far.
  type_names: HashMap<Ty, String>,
  /// The same types in the order they were defined.
  type_order: Vec<Ty>,
  /// `Vec` and `Map` types that are declared but whose buffer struct is not
  /// yet defined, because it needs the complete element types.
  pending: Vec<Ty>,
  /// C name of each generated helper function, by kind and type.
  helpers: HashMap<(&'static str, Ty), String>,
  /// C name of every function, by id.
  fn_names: Vec<String>,
  /// C name of the box of every global, by id.
  global_names: Vec<String>,
  /// The function that gives the value of each of `Program::statics`.
  static_names: Vec<String>,
  used: HashSet<String>,
  /// C names of the box of each closure that can be stored and of the
  /// function that frees it.
  boxes: HashMap<FuncId, (String, String)>,
  /// The wrapper with C's calling convention for each closure that a C
  /// function pointer calls: its name and its definition.
  c_fns: HashMap<FuncId, (String, String)>,
  /// Definitions of the state the helpers share, for the main file.
  shared: String,
  /// The path of each source file as a C string, when the C is to name
  /// the Pithy line of each of its lines with `#line`.
  line_files: Option<Vec<String>>,
  /// The Pithy line, packed as `Stmt::line` is, of the C being written,
  /// or 0 for none.
  loc: u32,
  /// The file and line the C compiler counts the next line as being on,
  /// when it is known, so that `#line` is written only where it is not
  /// the one wanted.
  next_loc: Option<(usize, u32)>,
  /// C names of the function that frees dead `Rc` boxes and of the flag
  /// that says it is running.
  drain: String,
  draining: String,
  /// The program has a parallel loop, so counts are atomic in its workers.
  par: bool,
  /// The program uses package `thread`, so what each has its own of is kept per
  /// thread, and `send` is written for each type.
  threads: bool,
  /// For each type of a thread's result, the C function that runs such a
  /// thread, by name, and its definition.
  thread_runs: HashMap<Ty, (String, String)>,
  /// The same for each type of a channel's values, of what releases one.
  chan_drops: HashMap<Ty, (String, String)>,
  /// The same for the function type of each parallel loop, of what calls the
  /// function for a run of the elements.
  par_runs: HashMap<Ty, (String, String)>,
}

fn int_c_name(t: IntTy) -> &'static str {
  match t {
    IntTy::I8 => "int8_t",
    IntTy::I16 => "int16_t",
    IntTy::I32 => "int32_t",
    IntTy::I64 => "int64_t",
    IntTy::U8 => "uint8_t",
    IntTy::U16 => "uint16_t",
    IntTy::U32 => "uint32_t",
    IntTy::U64 => "uint64_t",
    IntTy::Usize => "size_t",
  }
}

fn int_const(v: i128, t: IntTy) -> String {
  let c = int_c_name(t);
  if v == i64::MIN as i128 {
    format!("(({c})INT64_MIN)")
  } else if v > i64::MAX as i128 {
    format!("(({c}){v}ULL)")
  } else {
    format!("(({c}){v}LL)")
  }
}

/// A C string literal holding the bytes of the text.
fn c_string(text: &str) -> String {
  let mut s = String::from("\"");
  for b in text.bytes() {
    match b {
      // `?` is escaped so that no two of them form a trigraph.
      b'"' | b'\\' | b'?' => {
        s.push('\\');
        s.push(b as char);
      }
      0x20..=0x7e => s.push(b as char),
      // Three octal digits, so a digit that follows is not absorbed.
      _ => write!(s, "\\{b:03o}").unwrap(),
    }
  }
  s.push('"');
  s
}

/// Every managed type has these two; the lists below are the rest, by type.
/// Each list only reserves a C name per helper: the type's `*_helpers`
/// function writes those it can.
/// Whether the statement runs a parallel loop.
fn is_loop(s: &StmtKind) -> bool {
  matches!(
    s,
    StmtKind::Let(_, Rvalue::ParMap(..)) | StmtKind::VecParEach(..)
  )
}

/// Whether any function of the program has such a statement.
fn uses(program: &Program, is: impl Fn(&StmtKind) -> bool) -> bool {
  let mut found = false;
  for f in &program.funcs {
    walk(&f.body, &mut |s| {
      found |= is(&s.kind);
    });
  }
  found
}

/// What the C symbols of package `thread` start with.
const THREAD_C: &str = "pithy_thread_";
const COUNT_HELPERS: &[&str] = &["retain", "release", "send"];
const VEC_HELPERS: &[&str] = &[
  "vec_len",
  "vec_at",
  "vec_at_mut",
  "vec_alloc",
  "vec_own",
  "vec_unique",
  "vec_push",
  "vec_reserve",
  "vec_truncate",
  "vec_copy",
  "vec_permute",
  "vec_swap",
  "vec_pop",
  "vec_lend",
  "vec_from_ptr",
];
/// `map_helpers` writes those that look a key up only for a key type with a `hash`.
const MAP_HELPERS: &[&str] = &[
  "map_len",
  "map_cap",
  "map_live",
  "map_offset",
  "map_table",
  "map_table_mut",
  "map_alloc",
  "map_unique",
  "map_clear",
  "map_probe",
  "map_find",
  "map_at",
  "map_at_mut",
  "map_at_or",
  "map_at_or_insert",
  "map_claim",
  "map_entry",
  "map_set",
  "map_get_remove",
];
const RC_HELPERS: &[&str] = &["rc_new", "rc_mut", "rc_dead"];
const SHARED_HELPERS: &[&str] = &[
  "shared_new",
  "shared_at",
  "shared_lock",
  "shared_enter",
  "shared_dead",
];
const WEAK_HELPERS: &[&str] = &["weak_upgrade"];
const STRING_HELPERS: &[&str] = &[
  "str_of_int",
  "str_of_uint",
  "str_of_float",
  "str_of_bool",
  "str_parse_int",
  "str_parse_float",
  "str_lit",
  "str_cstr",
  "str_from_c",
  "str_append",
  "str_concat",
  "str_eq",
  "str_hash",
  "str_print",
  "str_check",
];

/// The C variable of a local.
fn local_ident(f: &Func, id: LocalId) -> String {
  match &f.locals[id].name {
    Some(name) => format!("{name}_{id}"),
    None => format!("t{id}"),
  }
}

/// The C lvalue of a local's value: its variable, or what the variable
/// points at when it is a pointer.
fn local_name(f: &Func, id: LocalId) -> String {
  let ident = local_ident(f, id);
  if f.locals[id].is_pointer() {
    format!("(*{ident})")
  } else {
    ident
  }
}

/// The C parameter that gives a `caller_line` function the line it is
/// called from.
const CALLER_LINE: &str = "caller_line";

/// The line a trap reports, as C: a number, or in a `caller_line` function
/// what its caller passed, whichever statement traps.
#[derive(Clone, Copy)]
enum TrapLine {
  At(u32),
  Caller,
}

impl TrapLine {
  fn of(f: &Func, line: u32) -> TrapLine {
    if f.caller_line {
      TrapLine::Caller
    } else {
      TrapLine::At(line)
    }
  }
}

impl std::fmt::Display for TrapLine {
  fn fmt(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
    match self {
      TrapLine::At(line) => write!(out, "{line}"),
      TrapLine::Caller => out.write_str(CALLER_LINE),
    }
  }
}

fn operand(f: &Func, op: &Operand) -> String {
  match op {
    Operand::Local(id) => local_name(f, *id),
    Operand::Int(v, t) => int_const(*v, *t),
    Operand::Float(v, FloatTy::F32) => format!("((float){v:?})"),
    Operand::Float(v, FloatTy::F64) => format!("{v:?}"),
    Operand::Bool(b) => b.to_string(),
  }
}

impl Gen<'_> {
  fn c_type(&self, ty: &Ty) -> String {
    match ty {
      Ty::Int(t) => int_c_name(*t).to_string(),
      Ty::Float(FloatTy::F32) => "float".to_string(),
      Ty::Float(FloatTy::F64) => "double".to_string(),
      Ty::Bool => "bool".to_string(),
      Ty::Unit => "void".to_string(),
      Ty::Ptr(inner) => format!("{} *", self.c_type(inner)),
      Ty::CStr => "const char *".to_string(),
      Ty::Handle => "struct pithy_handle *".to_string(),
      Ty::Extern(_) => self.type_names[ty].clone(),
      Ty::Struct(..)
      | Ty::Enum(..)
      | Ty::Array(..)
      | Ty::Vec(_)
      | Ty::Str
      | Ty::Map(..)
      | Ty::Rc(_)
      | Ty::Shared(_)
      | Ty::Weak(_)
      | Ty::Fn(_)
      | Ty::CFn(_) => self.type_names[ty].clone(),
      Ty::Param(..) => unreachable!("type parameter reached code generation"),
      Ty::Error => unreachable!("error type reached code generation"),
    }
  }

  /// A readable name for a type, used to build C identifiers. Two types can
  /// share one, so every identifier built from it goes through `unique`.
  fn mangle(&self, ty: &Ty) -> String {
    let generic = |name: &str, args: &[Ty]| {
      let mut s = name.to_string();
      for arg in args {
        write!(s, "_{}", self.mangle(arg)).unwrap();
      }
      s
    };
    match ty {
      Ty::Struct(i, args) => {
        let name = &self.p.types.structs[*i].name;
        generic(if name == UNIT { "unit" } else { name }, args)
      }
      Ty::Enum(i, args) => generic(&self.p.types.enums[*i].name, args),
      Ty::Array(elem, len) => format!("Arr_{}_{len}", self.mangle(elem)),
      Ty::Vec(elem) => format!("Vec_{}", self.mangle(elem)),
      Ty::Map(key, value) => format!("Map_{}_{}", self.mangle(key), self.mangle(value)),
      Ty::Rc(inner) => format!("Rc_{}", self.mangle(inner)),
      Ty::Shared(inner) => format!("Shared_{}", self.mangle(inner)),
      Ty::Weak(inner) => format!("Weak_{}", self.mangle(inner)),
      Ty::Ptr(inner) => format!("Ptr_{}", self.mangle(inner)),
      Ty::CStr => "cstr".to_string(),
      Ty::Extern(id) => self.p.types.externs[*id].clone(),
      Ty::Fn(f) => {
        let mut s = "Fn".to_string();
        for (param, is_mut) in &f.params {
          write!(
            s,
            "_{}{}",
            if *is_mut { "mut_" } else { "" },
            self.mangle(param)
          )
          .unwrap();
        }
        if f.ret != Ty::Unit {
          write!(s, "_to_{}", self.mangle(&f.ret)).unwrap();
        }
        s
      }
      Ty::CFn(f) => format!("C{}", self.mangle(&f.map(Ty::clone))),
      other => self.p.types.name(other),
    }
  }

  /// Reserves a C identifier, adding a numeric suffix if it is taken.
  fn unique(&mut self, base: String) -> String {
    // A name from another package, such as `geom.Point`, carries its
    // package.
    let base = base.replace('.', "_");
    let mut name = base.clone();
    let mut n = 1;
    while !self.used.insert(name.clone()) {
      n += 1;
      name = format!("{base}_{n}");
    }
    name
  }

  /// The name of a generated helper function for a type.
  /// A C initializer for a constant of type `ty`, written as the struct,
  /// variant and array values of `emit_let` are.
  fn const_init(&self, f: &Func, ty: &Ty, c: &Const) -> String {
    let members = |items: &[Const], tys: Vec<Ty>| -> Vec<String> {
      items
        .iter()
        .zip(&tys)
        .map(|(c, t)| self.const_init(f, t, c))
        .collect()
    };
    match (c, ty) {
      (Const::Op(op), _) => operand(f, op),
      (Const::Null, _) => "NULL".to_string(),
      (Const::Struct(fields), Ty::Struct(sid, args)) => {
        let def = &self.p.types.structs[*sid];
        let tys = def.fields.iter().map(|(_, t)| t.subst(args)).collect();
        let values = members(fields, tys);
        if values.is_empty() {
          return "{ 0 }".to_string();
        }
        let inits: Vec<String> = def
          .fields
          .iter()
          .zip(values)
          .map(|((fname, _), value)| format!(".f_{fname} = {value}"))
          .collect();
        format!("{{ {} }}", inits.join(", "))
      }
      (Const::Variant(variant, payload), Ty::Enum(eid, args)) => {
        let v = &self.p.types.enums[*eid].variants[*variant];
        if payload.is_empty() {
          return format!("{{ .tag = {variant} }}");
        }
        let tys = v.payload.iter().map(|t| t.subst(args)).collect();
        format!(
          "{{ .tag = {variant}, .u = {{ .v_{} = {{ {} }} }} }}",
          v.name,
          members(payload, tys).join(", ")
        )
      }
      (Const::Array(items), Ty::Array(elem, _)) => {
        let values: Vec<String> = items.iter().map(|c| self.const_init(f, elem, c)).collect();
        format!("{{ {{ {} }} }}", values.join(", "))
      }
      _ => unreachable!("a constant has the shape of its type"),
    }
  }

  /// The function that gives the value of each constant that holds a
  /// `Vec`. It builds the value the first time, keeps it, and gives one
  /// more owner of it each time.
  fn emit_statics(&mut self) {
    let p = self.p;
    // Only the constants that a function the program keeps uses.
    let mut used = HashSet::new();
    for f in &p.funcs {
      walk(&f.body, &mut |stmt| {
        if let StmtKind::Let(_, Rvalue::Static(id)) = &stmt.kind {
          used.insert(*id);
        }
      });
    }
    for (id, s) in p.statics.iter().enumerate() {
      if !used.contains(&id) {
        self.static_names.push(String::new());
        continue;
      }
      let name = self.unique(format!("k_{}", s.name.replace('.', "_")));
      let c_ty = self.c_type(&s.ty);
      if self.threads {
        // Each thread builds its own, so that it alone counts its owners,
        // and releases it when it ends. A worker of parallel loops does at
        // the end of each loop, and builds it again when it next needs it.
        let (kind, drop) = (
          self.unique(format!("{name}_own")),
          self.unique(format!("{name}_drop")),
        );
        let release = self.count_call("release", &s.ty, "k->cell");
        let mut build = String::new();
        self.static_build("k.cell", &s.ty, &s.value, &mut build);
        let retain = self.count_call("retain", &s.ty, "k.cell");
        write!(
          self.out,
          "\nstruct {kind} {{ {c_ty} cell; bool built; struct pithy_kept kept; }};\n\nstatic inline void {drop}(void *p) {{\n    struct {kind} *k = p;\n    k->built = false;\n    {release}\n}}\n\nstatic inline {c_ty} {name}(void) {{\n    static PITHY_TLS struct {kind} k;\n    if (!k.built) {{\n{build}        pithy_keep(&k.kept, &k, {drop});\n        k.built = true;\n    }}\n    {retain}\n    return k.cell;\n}}\n"
        )
        .unwrap();
        self.static_names.push(name);
        continue;
      }
      let mut build = String::new();
      self.static_build("cell", &s.ty, &s.value, &mut build);
      let retain = self.count_call("retain", &s.ty, "cell");
      write!(
        self.out,
        "\nstatic inline {c_ty} {name}(void) {{\n    static {c_ty} cell;\n    static bool built;\n    if (!built) {{\n{build}        built = true;\n    }}\n    {retain}\n    return cell;\n}}\n"
      )
      .unwrap();
      self.static_names.push(name);
    }
  }

  /// C statements that store the constant `c`, of type `ty`, in `lvalue`,
  /// which may be the uninitialised element of a new buffer.
  fn static_build(&self, lvalue: &str, ty: &Ty, c: &Const, out: &mut String) {
    let mut line = |text: String| writeln!(out, "        {text}").unwrap();
    match (c, ty) {
      (Const::Op(op), _) => {
        let value = match op {
          Operand::Int(v, t) => int_const(*v, *t),
          Operand::Float(v, FloatTy::F32) => format!("((float){v:?})"),
          Operand::Float(v, FloatTy::F64) => format!("{v:?}"),
          Operand::Bool(b) => b.to_string(),
          Operand::Local(_) => unreachable!("a constant has a value"),
        };
        line(format!("{lvalue} = {value};"));
      }
      (Const::Str(text), _) if text.is_empty() => line(format!("{lvalue} = NULL;")),
      (Const::Null, _) => line(format!("{lvalue} = NULL;")),
      (Const::Str(text), _) => line(format!(
        "{lvalue} = {}({}, {});",
        self.helper("str_lit", &Ty::Str),
        c_string(text),
        text.len()
      )),
      (Const::Vec(items), _) if items.is_empty() => line(format!("{lvalue} = NULL;")),
      (Const::Vec(items), Ty::Vec(elem)) => {
        line(format!(
          "{lvalue} = {}({});",
          self.helper("vec_alloc", ty),
          items.len()
        ));
        for (i, item) in items.iter().enumerate() {
          self.static_build(&format!("{lvalue}->data[{i}]"), elem, item, out);
        }
        writeln!(out, "        {lvalue}->len = {};", items.len()).unwrap();
      }
      (Const::Struct(fields), Ty::Struct(sid, args)) => {
        let def = &self.p.types.structs[*sid];
        for ((fname, fty), field) in def.fields.iter().zip(fields) {
          self.static_build(&format!("{lvalue}.f_{fname}"), &fty.subst(args), field, out);
        }
      }
      (Const::Variant(variant, payload), Ty::Enum(eid, args)) => {
        let v = &self.p.types.enums[*eid].variants[*variant];
        line(format!("{lvalue}.tag = {variant};"));
        for (i, (pty, item)) in v.payload.iter().zip(payload).enumerate() {
          let place = format!("{lvalue}.u.v_{}._{i}", v.name);
          self.static_build(&place, &pty.subst(args), item, out);
        }
      }
      (Const::Array(items), Ty::Array(elem, _)) => {
        for (i, item) in items.iter().enumerate() {
          self.static_build(&format!("{lvalue}.data[{i}]"), elem, item, out);
        }
      }
      _ => unreachable!("a constant has the shape of its type"),
    }
  }

  fn helper(&self, kind: &'static str, ty: &Ty) -> &str {
    &self.helpers[&(kind, ty.clone())]
  }

  /// Emits the C definition of a type after the types it stores inline.
  fn define(&mut self, ty: &Ty) {
    if let Ty::Ptr(inner) = ty {
      self.define(inner);
      return;
    }
    // A C type is declared and never defined: only its pointers are used.
    if let Ty::Extern(_) = ty {
      if !self.type_names.contains_key(ty) {
        let name = self.unique(format!("X_{}", self.mangle(ty)));
        writeln!(self.out, "typedef struct {name} {name};").unwrap();
        self.type_names.insert(ty.clone(), name);
      }
      return;
    }
    if *ty == Ty::Str && !self.type_names.contains_key(ty) {
      let bytes = Ty::bytes();
      self.define(&bytes);
      self
        .type_names
        .insert(Ty::Str, self.type_names[&bytes].clone());
      return;
    }
    if let Ty::CFn(f) = ty {
      if self.type_names.contains_key(ty) {
        return;
      }
      // A C function pointer: the parameters as C passes them, with a
      // `mut` one by pointer.
      for part in f.parts() {
        self.define(part);
      }
      let name = self.unique(self.mangle(ty));
      let params: Vec<String> = (f.params.iter())
        .map(|(param, is_mut)| format!("{}{}", self.c_type(param), if *is_mut { " *" } else { "" }))
        .collect();
      let params = if params.is_empty() {
        "void".to_string()
      } else {
        params.join(", ")
      };
      let ret = self.c_type(&f.ret);
      writeln!(self.out, "typedef {ret} (*{name})({params});").unwrap();
      self.type_names.insert(ty.clone(), name);
      return;
    }
    if let Ty::Fn(f) = ty {
      if self.type_names.contains_key(ty) {
        return;
      }
      // A function value is the same in C whether or not it can be
      // stored, so one that can is lent to a call as it is.
      let other = Ty::Fn(Rc::new(FnTy {
        escaping: !f.escaping,
        ..(**f).clone()
      }));
      if let Some(name) = self.type_names.get(&other).cloned() {
        self.type_names.insert(ty.clone(), name);
        return;
      }
      // A function value: the code, and the addresses of the variables
      // it captured, which the code takes as its first argument.
      for part in f.parts() {
        self.define(part);
      }
      let name = self.unique(self.mangle(ty));
      let mut params = "void *".to_string();
      for (param, is_mut) in &f.params {
        write!(
          params,
          ", {}{}",
          self.c_type(param),
          if *is_mut { " *" } else { "" }
        )
        .unwrap();
      }
      let ret = self.c_type(&f.ret);
      writeln!(
        self.out,
        "typedef struct {{ {ret} (*fn)({params}); void *env; }} {name};"
      )
      .unwrap();
      self.type_names.insert(ty.clone(), name);
      return;
    }
    if !matches!(
      ty,
      Ty::Struct(..)
        | Ty::Enum(..)
        | Ty::Array(..)
        | Ty::Vec(_)
        | Ty::Map(..)
        | Ty::Rc(_)
        | Ty::Shared(_)
        | Ty::Weak(_)
    ) || self.type_names.contains_key(ty)
    {
      return;
    }
    let p = self.p;
    for member in p.types.members(ty) {
      self.define(&member);
    }
    if let Ty::Array(elem, _) = ty {
      self.define(elem);
    }
    let prefix = if matches!(ty, Ty::Struct(..) | Ty::Enum(..)) {
      "P_"
    } else {
      ""
    };
    if let Ty::Weak(inner) = ty {
      self.define(&Ty::Shared(inner.clone()));
    }
    let name = self.unique(format!("{prefix}{}", self.mangle(ty)));
    self.type_names.insert(ty.clone(), name.clone());
    self.type_order.push(ty.clone());
    match ty {
      Ty::Vec(_) | Ty::Map(..) | Ty::Rc(_) | Ty::Shared(_) => {
        // The element types may contain this type, so only the pointer
        // is declared here.
        writeln!(self.out, "typedef struct {name}_buf *{name};").unwrap();
        self.pending.push(ty.clone());
      }
      Ty::Weak(inner) => {
        // A pointer to the box of the `Shared`.
        let shared = &self.type_names[&Ty::Shared(inner.clone())];
        writeln!(self.out, "typedef struct {shared}_buf *{name};").unwrap();
      }
      Ty::Struct(i, args) => {
        let def = &p.types.structs[*i];
        let mut attrs = Vec::new();
        if def.packed {
          attrs.push("packed".to_string());
        }
        if let Some(n) = def.align {
          attrs.push(format!("aligned({n})"));
        }
        let attrs = if attrs.is_empty() {
          String::new()
        } else {
          format!("__attribute__(({})) ", attrs.join(", "))
        };
        let kind = if def.union { "union" } else { "struct" };
        writeln!(self.out, "typedef {kind} {attrs}{name} {{").unwrap();
        for ((fname, fty), align) in def.fields.iter().zip(&def.field_aligns) {
          let align = align.map_or(String::new(), |n| format!(" __attribute__((aligned({n})))"));
          writeln!(
            self.out,
            "    {} f_{fname}{align};",
            self.c_type(&fty.subst(args))
          )
          .unwrap();
        }
        if def.fields.is_empty() {
          self.out.push_str("    char empty;\n");
        }
        writeln!(self.out, "}} {name};").unwrap();
      }
      Ty::Enum(i, args) => {
        let def = &p.types.enums[*i];
        writeln!(self.out, "typedef struct {name} {{\n    uint32_t tag;").unwrap();
        if def.variants.iter().any(|v| !v.payload.is_empty()) {
          self.out.push_str("    union {\n");
          for v in def.variants.iter().filter(|v| !v.payload.is_empty()) {
            self.out.push_str("        struct {");
            for (i, fty) in v.payload.iter().enumerate() {
              write!(self.out, " {} _{i};", self.c_type(&fty.subst(args))).unwrap();
            }
            writeln!(self.out, " }} v_{};", v.name).unwrap();
          }
          self.out.push_str("    } u;\n");
        }
        writeln!(self.out, "}} {name};").unwrap();
      }
      Ty::Array(elem, len) => {
        writeln!(
          self.out,
          "typedef struct {{ {} data[{len}]; }} {name};",
          self.c_type(elem)
        )
        .unwrap();
      }
      _ => {}
    }
  }

  /// Defines the buffer struct of every `Vec` and `Map` type, once its
  /// element types are complete. Defining an element type can reveal
  /// further such types.
  fn finish_buffers(&mut self) {
    let mut bodies = String::new();
    while let Some(ty) = self.pending.pop() {
      let header = "size_t count; size_t len; size_t cap;";
      match &ty {
        Ty::Vec(elem) => {
          self.define(elem);
          let name = &self.type_names[&ty];
          let elem = self.c_type(elem);
          writeln!(
            bodies,
            "struct {name}_buf {{ {header} {elem} *data; {elem} items[]; }};"
          )
          .unwrap();
        }
        Ty::Map(key, value) => {
          self.define(key);
          self.define(value);
          let name = &self.type_names[&ty];
          let (key, value) = (self.c_type(key), self.c_type(value));
          writeln!(
            bodies,
            "struct {name}_slot {{ {key} key; {value} value; }};"
          )
          .unwrap();
          writeln!(bodies, "struct {name}_buf {{ {header} uint8_t ctrl[]; }};").unwrap();
        }
        Ty::Rc(inner) => {
          self.define(inner);
          let name = &self.type_names[&ty];
          let inner = self.c_type(inner);
          writeln!(
            bodies,
            "struct {name}_buf {{ size_t count; {inner} value; }};"
          )
          .unwrap();
        }
        Ty::Shared(inner) => {
          self.define(inner);
          let name = &self.type_names[&ty];
          let inner = self.c_type(inner);
          writeln!(
            bodies,
            "struct {name}_buf {{ size_t count; size_t weak; size_t busy; {inner} value; }};"
          )
          .unwrap();
        }
        _ => unreachable!(),
      }
    }
    self.out.push_str(&bodies);
  }

  /// Emits `retain` and `release` for every type that holds a heap handle,
  /// and the operations of every `Vec` and `Map` type.
  fn emit_helpers(&mut self) {
    let p = self.p;
    let managed: Vec<Ty> = self
      .type_order
      .iter()
      .filter(|t| p.types.managed(t))
      .cloned()
      .collect();
    for ty in &managed {
      let kinds = match ty {
        Ty::Vec(_) => VEC_HELPERS,
        Ty::Map(..) => MAP_HELPERS,
        Ty::Rc(_) => RC_HELPERS,
        Ty::Shared(_) => SHARED_HELPERS,
        Ty::Weak(_) => WEAK_HELPERS,
        _ => &[],
      };
      for kind in COUNT_HELPERS.iter().chain(kinds) {
        let name = self.unique(format!("{kind}_{}", self.type_names[ty]));
        self.helpers.insert((kind, ty.clone()), name);
      }
    }
    let strings = self.type_names.contains_key(&Ty::Str);
    if strings {
      for &kind in COUNT_HELPERS.iter().chain(VEC_HELPERS) {
        let name = self.helpers[&(kind, Ty::bytes())].clone();
        self.helpers.insert((kind, Ty::Str), name);
      }
      for kind in STRING_HELPERS {
        let name = self.unique(kind.to_string());
        self.helpers.insert((kind, Ty::Str), name);
      }
    }
    // Boxes whose last owner has gone wait in a list per `Rc` or `Shared`
    // type, and one function frees them all; see `rc_helpers`.
    let boxes: Vec<Ty> = managed
      .iter()
      .filter(|t| matches!(t, Ty::Rc(inner) | Ty::Shared(inner) if p.types.managed(inner)))
      .cloned()
      .collect();
    if !boxes.is_empty() {
      self.drain = self.unique("pithy_drain".to_string());
      self.draining = self.unique("pithy_draining".to_string());
      let text = format!(
        "\nextern PITHY_TLS bool {};\nstatic inline void {}(void);\n",
        self.draining, self.drain
      );
      self.out.push_str(&text);
      writeln!(self.shared, "PITHY_TLS bool {};", self.draining).unwrap();
    }
    self.out.push('\n');
    for ty in &managed {
      let name = &self.type_names[ty];
      let (retain, release) = (self.helper("retain", ty), self.helper("release", ty));
      let protos = format!(
        "static inline void {retain}(const {name} *v);\nstatic inline void {release}({name} *v);\n"
      );
      self.out.push_str(&protos);
      if self.threads {
        let text = format!(
          "static inline void {}({name} *h);\n",
          self.helper("send", ty)
        );
        self.out.push_str(&text);
      }
    }
    for ty in &managed {
      let text = match ty {
        Ty::Vec(elem) => self.vec_helpers(ty, elem),
        Ty::Map(key, value) => self.map_helpers(ty, key, value),
        Ty::Rc(inner) => self.rc_helpers(ty, inner),
        Ty::Shared(inner) => self.shared_helpers(ty, inner),
        Ty::Weak(inner) => self.weak_helpers(ty, inner),
        _ => self.aggregate_helpers(ty),
      };
      self.out.push_str(&text);
      if self.threads {
        let text = self.send_helper(ty);
        self.out.push_str(&text);
      }
      // The list of dead boxes, which every file's helpers add to.
      let dead = match ty {
        Ty::Rc(_) => Some(self.helper("rc_dead", ty)),
        Ty::Shared(_) => Some(self.helper("shared_dead", ty)),
        _ => None,
      };
      if let Some(dead) = dead {
        let def = format!("PITHY_TLS {} {dead};\n", self.type_names[ty]);
        self.shared.push_str(&def);
      }
    }
    if !boxes.is_empty() {
      let mut text = format!(
        "\n// Frees every box that waits in a list. Freeing one can add more.\nstatic inline void {}(void) {{\n    for (bool more = true; more;) {{\n        more = false;\n",
        self.drain
      );
      for ty in &boxes {
        // A dead `Shared` box stays while a `Weak` points at it.
        let (inner, kind, link, free) = match ty {
          Ty::Rc(inner) => (inner, "rc_dead", "count", "free(b);"),
          Ty::Shared(inner) => (inner, "shared_dead", "busy", "if (--b->weak == 0) free(b);"),
          _ => unreachable!(),
        };
        let (n, dead) = (&self.type_names[ty], self.helper(kind, ty));
        let release = self.count_call("release", inner, "b->value");
        // The program's `drop` sees the value whole, before any of
        // it is released.
        let release = match ty {
          Ty::Shared(_) => format!("{}{release}", self.drop_call(inner)),
          _ => release,
        };
        writeln!(
                    text,
                    "        while ({dead}) {{\n            {n} b = {dead};\n            {dead} = ({n})(uintptr_t)b->{link};\n            {release}\n            {free}\n            more = true;\n        }}"
                )
                .unwrap();
      }
      text.push_str("    }\n}\n");
      self.out.push_str(&text);
    }
    if strings {
      let text = self.string_helpers();
      self.out.push_str(&text);
    }
  }

  /// `retain(&x);` or `release(&x);` for an lvalue of the type, or nothing
  /// if the type holds no heap handle.
  fn count_call(&self, kind: &'static str, ty: &Ty, lvalue: &str) -> String {
    if let Ty::Fn(f) = ty {
      // Every function type keeps its captures in the same kind of box.
      if f.escaping && kind != "send" {
        format!("pithy_fn_{kind}({lvalue}.env);")
      } else {
        String::new()
      }
    } else if *ty == Ty::Handle {
      // Its count is atomic, so it is sent as it is.
      match kind {
        "send" => String::new(),
        _ => format!("pithy_handle_{kind}({lvalue});"),
      }
    } else if self.p.types.managed(ty) {
      format!("{}(&{lvalue});", self.helper(kind, ty))
    } else {
      String::new()
    }
  }

  /// `send`, which makes the value at `h` the only owner of everything it
  /// reaches, so that it can be handed to another thread: what has one owner
  /// stays where it is, and what is shared is copied. Every part has to be
  /// looked at, but a `Vec` of plain data is one part.
  fn send_helper(&self, ty: &Ty) -> String {
    let name = &self.type_names[ty];
    let h = |kind| self.helper(kind, ty);
    let body = match ty {
      Ty::Vec(elem) => {
        let each = self.count_call("send", elem, "(*h)->data[i]");
        let each = match each.is_empty() {
          true => each,
          false => format!("\n    for (size_t i = 0; *h && i < (*h)->len; i++) {each}"),
        };
        format!("    {}(h);{each}\n", h("vec_unique"))
      }
      Ty::Map(key, value) => {
        let each = [
          self.count_call("send", key, "slots[i].key"),
          self.count_call("send", value, "slots[i].value"),
        ]
        .concat();
        let each = match each.is_empty() {
          true => each,
          false => format!(
            "\n    struct {name}_slot *slots = *h ? {}(*h) : NULL;\n    for (size_t i = 0; slots && i < (*h)->cap; i++) {{\n        if ((*h)->ctrl[i]) {{ {each} }}\n    }}",
            h("map_table")
          ),
        };
        format!("    {}(h);{each}\n", h("map_unique"))
      }
      // A chain of boxes is followed by recursion, as `eq` and `hash` do.
      Ty::Rc(inner) => format!(
        "    PITHY_STACK_CHECK(0);\n    if (PITHY_COUNT(*h) == PITHY_BORROWED) return;\n    {}(h);\n    {}\n",
        h("rc_mut"),
        self.count_call("send", inner, "(*h)->value")
      ),
      // No value that is sent holds one.
      Ty::Shared(_) | Ty::Weak(_) => "    (void)h;\n".to_string(),
      _ => return self.member_helper("send", ty),
    };
    format!(
      "\nstatic inline void {}({name} *h) {{\n{body}}}\n",
      h("send")
    )
  }

  /// The C function that runs a thread whose result has the type: it calls
  /// the function, and sends what it returns.
  fn thread_run(&mut self, ret: &Ty) -> String {
    if let Some((name, _)) = self.thread_runs.get(ret) {
      return name.clone();
    }
    let name = self.unique(format!("pithy_run_{}", self.mangle(ret)));
    let c_ty = self.c_type(ret);
    let send = self.count_call("send", ret, "*result");
    let def = format!(
      "\nstatic void {name}(struct pithy_thread *t) {{\n    {c_ty} *result = t->result;\n    *result = (({c_ty} (*)(void *))t->fn)(t->env);\n    {send}\n}}\n"
    );
    self.thread_runs.insert(ret.clone(), (name.clone(), def));
    name
  }

  /// The C function that a parallel loop's workers call for the elements from
  /// one index up to another, which stores the results in place, and the
  /// struct `<name>_of` with what it works on.
  /// With no `out`, the function changes the elements, and is given the index
  /// of each.
  fn par_run(&mut self, body: &Ty, out: Option<&Ty>) -> String {
    if let Some((name, _)) = self.par_runs.get(body) {
      return name.clone();
    }
    let Ty::Fn(f) = body else {
      unreachable!("a parallel loop calls a function")
    };
    let vec = Ty::Vec(Rc::new(f.params.last().unwrap().0.clone()));
    let from = self.c_type(&vec);
    let name = self.unique(format!("pithy_par_{}", self.mangle(out.unwrap_or(&vec))));
    let body_c = self.c_type(body);
    let (out, each) = match out {
      Some(out) => (
        format!(" {} out;", self.c_type(out)),
        "of->out->data[i] = of->body.fn(of->body.env, of->from->data[i])",
      ),
      None => (
        String::new(),
        "of->body.fn(of->body.env, (int64_t)i, &of->from->data[i])",
      ),
    };
    let def = format!(
      "\nstruct {name}_of {{ {from} from; {body_c} body;{out} }};\n\nstatic void {name}(void *p, size_t i, size_t end) {{\n    struct {name}_of *of = p;\n    for (; i < end; i++) {each};\n}}\n"
    );
    self.par_runs.insert(body.clone(), (name.clone(), def));
    name
  }

  /// The C function that releases a value left in a channel, or `NULL` when
  /// the type holds no heap handle.
  fn chan_drop(&mut self, elem: &Ty) -> String {
    let release = self.count_call("release", elem, "*v");
    if release.is_empty() {
      return "NULL".to_string();
    }
    if let Some((name, _)) = self.chan_drops.get(elem) {
      return name.clone();
    }
    let name = self.unique(format!("pithy_drop_{}", self.mangle(elem)));
    let c_ty = self.c_type(elem);
    let def = format!("\nstatic void {name}(void *p) {{\n    {c_ty} *v = p;\n    {release}\n}}\n");
    self.chan_drops.insert(elem.clone(), (name.clone(), def));
    name
  }

  fn aggregate_helpers(&self, ty: &Ty) -> String {
    ["retain", "release"]
      .map(|kind| self.member_helper(kind, ty))
      .concat()
  }

  /// A helper that does the same to each member of a struct, an enum or an
  /// array.
  fn member_helper(&self, kind: &'static str, ty: &Ty) -> String {
    let name = &self.type_names[ty];
    let mut text = String::new();
    let qualifier = if kind == "retain" { "const " } else { "" };
    writeln!(
      text,
      "\nstatic inline void {}({qualifier}{name} *v) {{",
      self.helper(kind, ty)
    )
    .unwrap();
    match ty {
      Ty::Struct(sid, args) => {
        for (fname, fty) in &self.p.types.structs[*sid].fields {
          let call = self.count_call(kind, &fty.subst(args), &format!("v->f_{fname}"));
          if !call.is_empty() {
            writeln!(text, "    {call}").unwrap();
          }
        }
      }
      Ty::Enum(eid, args) => {
        text.push_str("    switch (v->tag) {\n");
        for (tag, variant) in self.p.types.enums[*eid].variants.iter().enumerate() {
          let calls: Vec<String> = variant
            .payload
            .iter()
            .enumerate()
            .map(|(i, fty)| {
              self.count_call(
                kind,
                &fty.subst(args),
                &format!("v->u.v_{}._{i}", variant.name),
              )
            })
            .filter(|call| !call.is_empty())
            .collect();
          if !calls.is_empty() {
            writeln!(text, "        case {tag}: {} break;", calls.join(" ")).unwrap();
          }
        }
        text.push_str("        default: break;\n    }\n");
      }
      Ty::Array(elem, len) => {
        let call = self.count_call(kind, elem, "v->data[i]");
        if !call.is_empty() {
          writeln!(text, "    for (size_t i = 0; i < {len}; i++) {call}").unwrap();
        }
      }
      _ => unreachable!(),
    }
    text.push_str("}\n");
    text
  }

  /// An `Rc[T]` is a pointer to a box `{ count, value }`, never null.
  ///
  /// Releasing the last owner of a box must release the value in it, which
  /// can hold the last owner of another box, and so on down a list of any
  /// length. To keep that from being one C call per box, a dead box is put
  /// in a list instead, linked through its `count`, and the outermost
  /// `release` frees the boxes of the list until none are left.
  fn rc_helpers(&self, rc: &Ty, inner: &Ty) -> String {
    let n = &self.type_names[rc];
    let t = self.c_type(inner);
    let h = |kind| self.helper(kind, rc);
    let (retain, release, new, as_mut, dead) = (
      h("retain"),
      h("release"),
      h("rc_new"),
      h("rc_mut"),
      h("rc_dead"),
    );
    let retain_copy = self.count_call("retain", inner, "b->value");
    let counted = self.count_copy(&self.p.types.name(rc), "sizeof old->value");
    let (drain, draining) = (&self.drain, &self.draining);
    let free_box = if self.p.types.managed(inner) {
      format!(
        "b->count = (size_t)(uintptr_t){dead};
    {dead} = b;
    if ({draining}) return;
    {draining} = true;
    {drain}();
    {draining} = false;"
      )
    } else {
      "free(b);".to_string()
    };
    format!(
      r#"
extern PITHY_TLS {n} {dead};

static inline {n} {new}({t} value) {{
    {n} b = pithy_alloc(NULL, 0, sizeof *b, 0, 0, __alignof__(*b));
    b->count = 1;
    b->value = value;
    return b;
}}

// The value, for a write. A shared box is copied first. A static box,
// counted `PITHY_BORROWED`, is shared by every use and never counted.
static inline {t} *{as_mut}({n} *h) {{
    {n} old = *h;
    if (PITHY_COUNT(old) > 1) {{{counted}
        {n} b = {new}(old->value);
        {retain_copy}
        {release}(&old);
        *h = b;
    }}
    return &(*h)->value;
}}

static inline void {retain}(const {n} *h) {{
    if (PITHY_COUNT(*h) != PITHY_BORROWED) PITHY_MORE(*h);
}}

static inline void {release}({n} *h) {{
    {n} b = *h;
    if (PITHY_COUNT(b) == PITHY_BORROWED || PITHY_LESS(b) > 0) return;
    {free_box}
}}
"#
    )
  }

  /// A `Shared[T]` is a pointer to a box `{ count, weak, busy, value }`,
  /// never null. A dead box waits in a list like that of an `Rc`, linked
  /// through `busy`, because `count` must stay zero for any `Weak` left.
  fn shared_helpers(&self, shared: &Ty, inner: &Ty) -> String {
    let n = &self.type_names[shared];
    let t = self.c_type(inner);
    let h = |kind| self.helper(kind, shared);
    let (retain, release, new, at, lock, enter, dead) = (
      h("retain"),
      h("release"),
      h("shared_new"),
      h("shared_at"),
      h("shared_lock"),
      h("shared_enter"),
      h("shared_dead"),
    );
    let (drain, draining) = (&self.drain, &self.draining);
    let free_box = if self.p.types.managed(inner) {
      format!(
        "b->busy = (size_t)(uintptr_t){dead};
    {dead} = b;
    if ({draining}) return;
    {draining} = true;
    {drain}();
    {draining} = false;"
      )
    } else {
      format!("{}if (--b->weak == 0) free(b);", self.drop_call(inner))
    };
    format!(
      r#"
extern PITHY_TLS {n} {dead};

static inline {n} {new}({t} value) {{
    {n} b = pithy_alloc(NULL, 0, sizeof *b, 0, 0, __alignof__(*b));
    b->count = 1;
    b->weak = 1;
    b->busy = 0;
    b->value = value;
    return b;
}}

// The value, for one read or write. Traps while a borrow has the box locked.
static inline {t} *{at}({n} b, int line) {{
    if (b->busy) pithy_trap("borrow conflict", line);
    return &b->value;
}}

// Locks the box for a borrow. Clearing `busy` unlocks it.
static inline void {lock}({n} b, int line) {{
    if (b->busy) pithy_trap("borrow conflict", line);
    b->busy = 1;
}}

// The value, locked until `pithy_leave`.
static inline {t} *{enter}({n} b, int line) {{
    {lock}(b, line);
    return &b->value;
}}

static inline void {retain}(const {n} *h) {{
    (*h)->count++;
}}

static inline void {release}({n} *h) {{
    {n} b = *h;
    if (--b->count > 0) return;
    {free_box}
}}
"#
    )
  }

  /// The call that runs the program's `drop` on the value of a dead box
  /// `b`, or nothing if the type has none. No handle is left by then, so
  /// nothing else can reach the value while it runs, and an `upgrade` of
  /// a `Weak` for the box already gives `None`.
  fn drop_call(&self, inner: &Ty) -> String {
    match self.p.drops.get(inner) {
      Some(id) => format!("{}(&b->value); ", self.fn_names[*id]),
      None => String::new(),
    }
  }

  /// A `Weak[T]` is a pointer to the box of a `Shared[T]`.
  fn weak_helpers(&self, weak: &Ty, inner: &Ty) -> String {
    let n = &self.type_names[weak];
    let h = |kind| self.helper(kind, weak);
    let (retain, release, upgrade) = (h("retain"), h("release"), h("weak_upgrade"));
    let mut text = format!(
      r#"
static inline void {retain}(const {n} *h) {{
    (*h)->weak++;
}}

static inline void {release}({n} *h) {{
    {n} b = *h;
    if (--b->weak == 0) free(b);
}}
"#
    );
    // `upgrade` returns an `Option`, which exists only if the program uses it.
    let option = Ty::Enum(self.p.option, vec![Ty::Shared(Rc::new(inner.clone()))]);
    if let Some(opt) = self.type_names.get(&option) {
      let variants = &self.p.types.enums[self.p.option].variants;
      let tag = |name: &str| variants.iter().position(|v| v.name == name).unwrap();
      let (some, none) = (tag("Some"), tag("None"));
      write!(
        text,
        r#"
// The `Shared` of the box, while its value exists.
static inline {opt} {upgrade}({n} b) {{
    if (b->count == 0) return ({opt}){{ .tag = {none} }};
    b->count++;
    return ({opt}){{ .tag = {some}, .u = {{ .v_Some = {{ b }} }} }};
}}
"#
      )
      .unwrap();
    }
    text
  }

  fn vec_helpers(&self, vec: &Ty, elem: &Ty) -> String {
    let n = &self.type_names[vec];
    let e = self.c_type(elem);
    let h = |kind| self.helper(kind, vec);
    let (len, at, at_mut, alloc, unique, push) = (
      h("vec_len"),
      h("vec_at"),
      h("vec_at_mut"),
      h("vec_alloc"),
      h("vec_unique"),
      h("vec_push"),
    );
    // A `String` has the helpers of a `Vec[u8]`.
    let shown = match *vec == Ty::bytes() && self.type_names.contains_key(&Ty::Str) {
      true => "String or Vec[u8]".to_string(),
      false => self.p.types.name(vec),
    };
    let counted = self.count_copy(&shown, "keep * sizeof *old->data");
    let own = h("vec_own");
    let reserve = h("vec_reserve");
    let truncate = h("vec_truncate");
    let copy = h("vec_copy");
    let permute = h("vec_permute");
    let swap = h("vec_swap");
    let (retain, release) = (h("retain"), h("release"));
    // Elements with no counts are copied as bytes; others one by one, the
    // new taking a count and the old giving one up.
    let retain_from = self.count_call("retain", elem, "value");
    let release_old = self.count_call("release", elem, "v->data[at + i]");
    let copy_elems = if retain_from.is_empty() && release_old.is_empty() {
      format!("memmove(&v->data[at], &src->data[start], count * sizeof({e}));")
    } else {
      format!(
        "for (size_t i = 0; i < count; i++) {{\n        {e} value = src->data[start + i];\n        {retain_from}\n        if (at + i < len) {{ {release_old} }}\n        v->data[at + i] = value;\n    }}"
      )
    };
    let lend = h("vec_lend");
    let from_ptr = h("vec_from_ptr");
    let retain_copy = self.count_call("retain", elem, "v->data[i]");
    let retain_copy_c = self.count_call("retain", elem, "c->data[i]");
    let release_elem = self.count_call("release", elem, "v->data[i]");
    let mut text = format!(
      r#"
static inline size_t {len}({n} v) {{
    return v ? v->len : 0;
}}

static inline {e} *{at}({n} v, uint64_t i, int line) {{
    if (!v || i >= v->len) pithy_trap("index out of bounds", line);
    return &v->data[i];
}}

static inline {n} {alloc}(size_t cap) {{
    {n} v = pithy_alloc(NULL, 0, sizeof *v, cap, sizeof({e}), __alignof__(*v));
    v->count = 1;
    v->len = 0;
    v->cap = cap;
    v->data = v->items;
    return v;
}}

// Gives the handle, whose buffer is shared, one of its own with the first
// `keep` elements and room for them all. The old one is released, not just
// counted down: in a parallel loop, its other owner may do the same at the
// same time, and the last of them must free it. So in all that copy.
static inline void {own}({n} *h, size_t keep) {{
    {n} old = *h;
    {n} v = old->len > 0 ? {alloc}(old->len) : NULL;
    if (keep > 0) {{{counted}
        for (size_t i = 0; i < keep; i++) {{
            v->data[i] = old->data[i];
            {retain_copy}
        }}
        v->len = keep;
    }}
    {release}(&old);
    *h = v;
}}

// Gives the handle its own buffer before a write, if the buffer is shared.
static inline void {unique}({n} *h) {{
    if (*h && PITHY_COUNT(*h) != 1) {own}(h, (*h)->len);
}}

static inline {e} *{at_mut}({n} *h, uint64_t i, int line) {{
    {unique}(h);
    return {at}(*h, i, line);
}}

// The elements, for C to change in place.
static inline void *{lend}({n} *h) {{
    {unique}(h);
    return *h ? (void *)(*h)->data : (void *)pithy_empty;
}}

// A copy of `count` elements that C keeps at `p`.
static inline {n} {from_ptr}({e} const *p, size_t count) {{
    if (count == 0) return NULL;
    {n} v = {alloc}(count);
    for (size_t i = 0; i < count; i++) {{
        v->data[i] = p[i];
        {retain_copy}
    }}
    v->len = count;
    return v;
}}

static inline void {push}({n} *h, {e} value) {{
    {unique}(h);
    {n} v = *h;
    if (!v) {{
        v = {alloc}(4);
    }} else if (v->len == v->cap) {{
        size_t cap = pithy_double(v->cap);
        v = pithy_alloc(v, sizeof *v + v->cap * sizeof({e}), sizeof *v, cap, sizeof({e}), __alignof__(*v));
        v->cap = cap;
        v->data = v->items;
    }}
    v->data[v->len++] = value;
    *h = v;
}}

// Makes room for `extra` more elements in one allocation, so that as many
// `push`es grow nothing. A count of 0 or less does nothing.
static inline void {reserve}({n} *h, int64_t extra) {{
    if (extra <= 0) return;
    {unique}(h);
    {n} v = *h;
    size_t len = v ? v->len : 0;
    size_t need;
    if (__builtin_add_overflow(len, (uint64_t)extra, &need)) pithy_out_of_memory();
    if (!v) {{
        *h = {alloc}(need);
    }} else if (v->cap < need) {{
        v = pithy_alloc(v, sizeof *v + v->cap * sizeof({e}), sizeof *v, need, sizeof({e}), __alignof__(*v));
        v->cap = need;
        v->data = v->items;
        *h = v;
    }}
}}

// Keeps the first `n` elements, releasing the rest.
static inline void {truncate}({n} *h, int64_t n, int line) {{
    if (n < 0) pithy_trap("index out of bounds", line);
    if ((uint64_t)n >= {len}(*h)) return;
    {n} v = *h;
    if (PITHY_COUNT(v) != 1) {{
        // Only what stays is copied.
        {own}(h, (size_t)n);
        return;
    }}
    for (size_t i = (size_t)n; i < v->len; i++) {{
        {release_elem}
    }}
    v->len = (size_t)n;
}}

// Copies the elements of `src` from `start` up to `end` over those of `*h`
// from `at` on, adding those that run past its end.
static inline void {copy}({n} *h, int64_t at, {n} src, int64_t start, int64_t end) {{
    size_t len = {len}(*h);
    if (at < 0 || (uint64_t)at > len || start < 0 || start > end || (uint64_t)end > {len}(src)) {{
        pithy_trap("index out of bounds", 0);
    }}
    size_t count = (size_t)(end - start);
    if (count == 0) return;
    // When `src` is the buffer being written, a count of its own makes
    // `unique` give `*h` a copy, so `src` stays as it was.
    int same = src == *h;
    if (same) PITHY_MORE(src);
    size_t need = (size_t)at + count;
    if (need > len) {{
        {reserve}(h, (int64_t)(need - len));
    }} else {{
        {unique}(h);
    }}
    {n} v = *h;
    {copy_elems}
    if (need > len) v->len = need;
    if (same) {release}(&src);
}}

// Swaps two elements. Each keeps its one owner, so no count changes.
static inline void {swap}({n} *h, int64_t i, int64_t j, int line) {{
    size_t len = {len}(*h);
    if ((uint64_t)i >= len || (uint64_t)j >= len) pithy_trap("index out of bounds", line);
    if (i == j) return;
    {unique}(h);
    {n} v = *h;
    {e} x = v->data[i];
    v->data[i] = v->data[j];
    v->data[j] = x;
}}

// Moves element `order[i]` to `i`, for each `i`. Each element still has
// the one owner, so no count changes. `order` must hold each index once,
// or two elements would own one value.
static inline void {permute}({n} *h, const int64_t *order, size_t n) {{
    size_t len = {len}(*h);
    if (n != len) pithy_trap("index out of bounds", 0);
    if (len < 2) return;
    {unique}(h);
    {n} v = *h;
    {e} *old = pithy_alloc(NULL, 0, 0, len, sizeof({e}), __alignof__({e}));
    unsigned char *seen = pithy_alloc(NULL, 0, 0, len, 1, 1);
    memset(seen, 0, len);
    memcpy(old, v->data, len * sizeof({e}));
    for (size_t i = 0; i < len; i++) {{
        uint64_t from = (uint64_t)order[i];
        if (from >= len || seen[from]) pithy_trap("not a permutation", 0);
        seen[from] = 1;
        v->data[i] = old[from];
    }}
    free(old);
    free(seen);
}}

// A view of part of another buffer is copied, as it is being stored.
static inline void {retain}(const {n} *h) {{
    {n} v = *h;
    if (!v) return;
    if (PITHY_COUNT(v) != PITHY_BORROWED) {{
        PITHY_MORE(v);
        return;
    }}
    {n} c = {alloc}(v->len);
    for (size_t i = 0; i < v->len; i++) {{
        c->data[i] = v->data[i];
        {retain_copy_c}
    }}
    c->len = v->len;
    *({n} *)h = c;
}}

static inline void {release}({n} *h) {{
    {n} v = *h;
    if (!v || PITHY_COUNT(v) == PITHY_BORROWED || PITHY_LESS(v) > 0) return;
    for (size_t i = 0; i < v->len; i++) {{
        {release_elem}
    }}
    free(v);
}}
"#
    );
    // `pop` returns an `Option`, which exists only if the program uses it.
    let option = Ty::Enum(self.p.option, vec![elem.clone()]);
    if let Some(opt) = self.type_names.get(&option) {
      let variants = &self.p.types.enums[self.p.option].variants;
      let tag = |name: &str| variants.iter().position(|v| v.name == name).unwrap();
      let (pop, some, none) = (h("vec_pop"), tag("Some"), tag("None"));
      write!(
        text,
        r#"
static inline {opt} {pop}({n} *h) {{
    {unique}(h);
    {n} v = *h;
    if (!v || v->len == 0) return ({opt}){{ .tag = {none} }};
    v->len--;
    return ({opt}){{ .tag = {some}, .u = {{ .v_Some = {{ v->data[v->len] }} }} }};
}}
"#
      )
      .unwrap();
    }
    text
  }

  fn map_helpers(&self, map: &Ty, key: &Ty, value: &Ty) -> String {
    let n = &self.type_names[map];
    let s = format!("struct {n}_slot");
    let (k, v) = (self.c_type(key), self.c_type(value));
    let h = |kind| self.helper(kind, map);
    let (len, cap, live, offset, table, table_mut, alloc, unique) = (
      h("map_len"),
      h("map_cap"),
      h("map_live"),
      h("map_offset"),
      h("map_table"),
      h("map_table_mut"),
      h("map_alloc"),
      h("map_unique"),
    );
    let counted = self.count_copy(&self.p.types.name(map), &format!("old->cap * sizeof({s})"));
    let clear = h("map_clear");
    let (retain, release) = (h("retain"), h("release"));
    let count_entry = |kind, slot: &str| {
      let calls = [
        self.count_call(kind, key, &format!("{slot}.key")),
        self.count_call(kind, value, &format!("{slot}.value")),
      ];
      calls.join(" ").trim().to_string()
    };
    let retain_copy = count_entry("retain", "to[i]");
    let release_entry = count_entry("release", "slots[i]");
    let release_entries = if release_entry.is_empty() {
      String::new()
    } else {
      format!(
        "
    {s} *slots = {table}(m);
    for (size_t i = 0; i < m->cap; i++) {{
        if (m->ctrl[i]) {{ {release_entry} }}
    }}"
      )
    };
    let mut text = format!(
      r#"
static inline size_t {len}({n} m) {{
    return m ? m->len : 0;
}}

static inline size_t {cap}({n} m) {{
    return m ? m->cap : 0;
}}

static inline bool {live}({n} m, size_t i) {{
    return m && i < m->cap && m->ctrl[i];
}}

// Where the slots start: after the control bytes, at the next address a slot can have.
static inline size_t {offset}(size_t cap) {{
    return (sizeof(struct {n}_buf) + cap + _Alignof({s}) - 1) & ~(_Alignof({s}) - 1);
}}

static inline {s} *{table}({n} m) {{
    return ({s} *)((char *)m + {offset}(m->cap));
}}

static inline {n} {alloc}(size_t cap) {{
    {n} m = pithy_alloc(NULL, 0, {offset}(cap), cap, sizeof({s}), PITHY_MAX(_Alignof({s}), _Alignof(struct {n}_buf)));
    m->count = 1;
    m->len = 0;
    m->cap = cap;
    memset(m->ctrl, 0, cap);
    return m;
}}

// Gives the handle its own table before a write, if the table is shared.
// Every entry keeps its slot.
static inline void {unique}({n} *h) {{
    {n} old = *h;
    if (!old || PITHY_COUNT(old) == 1) return;{counted}
    {n} m = NULL;
    if (old->len > 0) {{
        m = {alloc}(old->cap);
        m->len = old->len;
        memcpy(m->ctrl, old->ctrl, old->cap);
        {s} *from = {table}(old), *to = {table}(m);
        for (size_t i = 0; i < old->cap; i++) {{
            if (!old->ctrl[i]) continue;
            to[i] = from[i];
            {retain_copy}
        }}
    }}
    {release}(&old);
    *h = m;
}}

// Drops every entry, keeping the room they took. A shared table is left to
// the handles that share it, and this one gets an empty table as large.
static inline void {clear}({n} *h) {{
    {n} m = *h;
    if (!m || m->len == 0) return;
    if (PITHY_COUNT(m) > 1) {{
        size_t cap = m->cap;
        {release}(&m);
        *h = {alloc}(cap);
        return;
    }}{release_entries}
    memset(m->ctrl, 0, m->cap);
    m->len = 0;
}}

static inline {s} *{table_mut}({n} *h) {{
    {unique}(h);
    return {table}(*h);
}}

static inline void {retain}(const {n} *h) {{
    if (*h) PITHY_MORE(*h);
}}

static inline void {release}({n} *h) {{
    {n} m = *h;
    if (!m || PITHY_LESS(m) > 0) return;{release_entries}
    free(m);
}}
"#
    );
    // The rest look a key up, which takes the `hash` and `eq` of the key
    // type. A map that is never searched may have a key type without them.
    let Some(fns) = self.p.key_fns.get(key) else {
      return text;
    };
    let (hash_fn, eq_fn) = (&self.fn_names[fns.hash], &self.fn_names[fns.eq]);
    let (probe, find, at, at_mut, at_or, at_or_insert, claim, entry, set) = (
      h("map_probe"),
      h("map_find"),
      h("map_at"),
      h("map_at_mut"),
      h("map_at_or"),
      h("map_at_or_insert"),
      h("map_claim"),
      h("map_entry"),
      h("map_set"),
    );
    let retain_new = count_entry("retain", "(*slot)");
    let release_key = self.count_call("release", key, "key");
    let release_old = self.count_call("release", value, "old");
    write!(
      text,
      r#"
// The slot that holds the key, or NULL. Stops at the first empty slot, and
// the table always has one.
static inline {s} *{probe}({n} m, {k} key, uint64_t hash) {{
    uint8_t tag = pithy_map_tag(hash);
    size_t mask = m->cap - 1;
    {s} *slots = {table}(m);
    for (size_t i = (size_t)hash & mask;; i = (i + 1) & mask) {{
        uint8_t c = m->ctrl[i];
        if (c == tag && {eq_fn}(slots[i].key, key)) return &slots[i];
        if (c == 0) return NULL;
    }}
}}

static inline {s} *{find}({n} m, {k} key) {{
    return m ? {probe}(m, key, pithy_map_hash({hash_fn}(key))) : NULL;
}}

static inline {v} *{at}({n} m, {k} key, int line) {{
    {s} *slot = {find}(m, key);
    if (!slot) pithy_trap("missing key", line);
    return &slot->value;
}}

static inline {v} *{at_mut}({n} *h, {k} key, int line) {{
    {unique}(h);
    return {at}(*h, key, line);
}}

static inline {v} *{at_or}({n} m, {k} key, {v} *fallback) {{
    {s} *slot = {find}(m, key);
    return slot ? &slot->value : fallback;
}}

// Takes the first free slot at or after the one the hash points to, for a
// key that the table does not hold.
static inline {s} *{claim}({n} m, uint64_t hash) {{
    size_t mask = m->cap - 1;
    size_t i = (size_t)hash & mask;
    while (m->ctrl[i]) i = (i + 1) & mask;
    m->ctrl[i] = pithy_map_tag(hash);
    m->len++;
    return &{table}(m)[i];
}}

// The slot of the key, in a table that the handle owns alone. If the key is
// new it gets a slot, `*added` is set, and the caller fills in the slot.
static inline {s} *{entry}({n} *h, {k} key, bool *added) {{
    {unique}(h);
    {n} m = *h;
    uint64_t hash = pithy_map_hash({hash_fn}(key));
    {s} *slot = m ? {probe}(m, key, hash) : NULL;
    *added = !slot;
    if (slot) return slot;
    // At most three quarters of the slots are used, which keeps the runs of
    // entries short.
    if (!m || m->len >= m->cap - m->cap / 4) {{
        {n} grown = {alloc}(m ? pithy_double(m->cap) : 8);
        if (m) {{
            {s} *from = {table}(m);
            for (size_t i = 0; i < m->cap; i++) {{
                if (m->ctrl[i]) *{claim}(grown, pithy_map_hash({hash_fn}(from[i].key))) = from[i];
            }}
            free(m);
        }}
        *h = m = grown;
    }}
    return {claim}(m, hash);
}}

// Stores the value under the key. The map takes over both.
static inline void {set}({n} *h, {k} key, {v} value) {{
    bool added;
    {s} *slot = {entry}(h, key, &added);
    if (added) {{
        slot->key = key;
        slot->value = value;
        return;
    }}
    // The map keeps the key it already has.
    {v} old = slot->value;
    slot->value = value;
    {release_key} {release_old}
}}

// The value under the key, which is first stored as a copy of `fallback` if
// the key is new.
static inline {v} *{at_or_insert}({n} *h, {k} key, {v} fallback) {{
    bool added;
    {s} *slot = {entry}(h, key, &added);
    if (added) {{
        slot->key = key;
        slot->value = fallback;
        {retain_new}
    }}
    return &slot->value;
}}
"#
    )
    .unwrap();
    // `get` and `remove` return an `Option`, which exists only if the
    // program uses it.
    let option = Ty::Enum(self.p.option, vec![value.clone()]);
    if let Some(opt) = self.type_names.get(&option) {
      let variants = &self.p.types.enums[self.p.option].variants;
      let tag = |name: &str| variants.iter().position(|v| v.name == name).unwrap();
      let (some, none) = (tag("Some"), tag("None"));
      let get_remove = h("map_get_remove");
      let retain_value = self.count_call("retain", value, "slot->value");
      let release_removed = self.count_call("release", key, "removed");
      write!(
        text,
        r#"
// The value under the key, as an `Option`. With `remove`, the entry is taken
// out of the map and its value handed over.
static inline {opt} {get_remove}({n} *h, {k} key, bool remove) {{
    {s} *slot = {find}(*h, key);
    if (!slot) return ({opt}){{ .tag = {none} }};
    if (!remove) {{
        {retain_value}
        return ({opt}){{ .tag = {some}, .u = {{ .v_Some = {{ slot->value }} }} }};
    }}
    // A copy made of a shared table has every entry in the same slot.
    size_t gap = (size_t)(slot - {table}(*h));
    {unique}(h);
    {n} m = *h;
    {s} *slots = {table}(m);
    {opt} found = {{ .tag = {some}, .u = {{ .v_Some = {{ slots[gap].value }} }} }};
    {k} removed = slots[gap].key;
    // Close the gap, so that a lookup can still stop at the first empty
    // slot: each later entry of the run moves back into the gap, unless
    // that would put it before the slot its hash points to.
    size_t mask = m->cap - 1;
    for (size_t i = (gap + 1) & mask; m->ctrl[i]; i = (i + 1) & mask) {{
        size_t home = (size_t)pithy_map_hash({hash_fn}(slots[i].key)) & mask;
        if (((i - home) & mask) < ((i - gap) & mask)) continue;
        slots[gap] = slots[i];
        m->ctrl[gap] = m->ctrl[i];
        gap = i;
    }}
    m->ctrl[gap] = 0;
    m->len--;
    // Last, because releasing a key can run a `drop`, which can do anything.
    {release_removed}
    return found;
}}
"#
      )
      .unwrap();
    }
    text
  }

  fn string_helpers(&self) -> String {
    let n = &self.type_names[&Ty::Str];
    let h = |kind| self.helper(kind, &Ty::Str);
    let cstr = h("str_cstr");
    let from_c = h("str_from_c");
    let release = self.helper("release", &Ty::Str);
    let retain = self.helper("retain", &Ty::Str);
    let (alloc, lit, append, concat, eq, print, check) = (
      h("vec_alloc"),
      h("str_lit"),
      h("str_append"),
      h("str_concat"),
      h("str_eq"),
      h("str_print"),
      h("str_check"),
    );
    let counted = self.count_copy("String", "len");
    let hash = h("str_hash");
    let (of_int, of_uint, of_float, of_bool) = (
      h("str_of_int"),
      h("str_of_uint"),
      h("str_of_float"),
      h("str_of_bool"),
    );
    // A parse returns an `Option`, which exists only if the program uses it.
    let mut parses = String::new();
    let variants = &self.p.types.enums[self.p.option].variants;
    let tag = |name: &str| variants.iter().position(|v| v.name == name).unwrap();
    let (some, none) = (tag("Some"), tag("None"));
    for (kind, c_ty, parse, ty) in [
      (
        "str_parse_int",
        "int64_t",
        "pithy_parse_int",
        Ty::Int(IntTy::I64),
      ),
      (
        "str_parse_float",
        "double",
        "pithy_parse_float",
        Ty::Float(FloatTy::F64),
      ),
    ] {
      let option = Ty::Enum(self.p.option, vec![ty]);
      let Some(opt) = self.type_names.get(&option) else {
        continue;
      };
      let name = h(kind);
      write!(
        parses,
        r#"
static inline {opt} {name}({n} s) {{
    {c_ty} v;
    if (!s || !{parse}(s->data, s->len, &v)) return ({opt}){{ .tag = {none} }};
    return ({opt}){{ .tag = {some}, .u = {{ .v_Some = {{ v }} }} }};
}}
"#
      )
      .unwrap();
    }
    let numbers = format!(
      r#"
static inline {n} {of_int}(long long v) {{
    char buf[24];
    size_t len = pithy_int_text(buf, v);
    return {lit}(buf + sizeof buf - len, len);
}}

static inline {n} {of_uint}(unsigned long long v) {{
    char buf[24];
    size_t len = pithy_uint_text(buf, v);
    return {lit}(buf + sizeof buf - len, len);
}}

static inline {n} {of_float}(double v, bool single) {{
    char buf[32];
    return {lit}(buf, (size_t)pithy_float_text(buf, v, single));
}}

static inline {n} {of_bool}(bool v) {{
    return v ? {lit}("true", 4) : {lit}("false", 5);
}}
{parses}"#
    );
    format!(
      r#"
static inline {n} {lit}(const char *text, size_t len) {{
    {n} v = {alloc}(len);
    memcpy(v->data, text, len);
    v->len = len;
    return v;
}}

// Appends the bytes of `tail`, which may be the buffer `*h` itself.
static inline void {append}({n} *h, {n} tail) {{
    size_t add = tail ? tail->len : 0;
    if (add == 0) return;
    {n} old = *h;
    size_t len = old ? old->len : 0;
    size_t total;
    if (__builtin_add_overflow(len, add, &total)) pithy_out_of_memory();
    {n} v = old;
    if (!old || PITHY_COUNT(old) > 1) {{
        // Shared or empty: the result gets a buffer of its own.
        v = {alloc}(total);
        if (old) {{{counted}
            memcpy(v->data, old->data, len);
            {release}(&old);
        }}
    }} else if (total > old->cap) {{
        size_t cap = pithy_double(old->cap);
        if (cap < total) cap = total;
        v = pithy_alloc(old, sizeof *v + old->cap, sizeof *v, cap, 1, __alignof__(*v));
        v->cap = cap;
        v->data = v->items;
        if (tail == old) tail = v;
    }}
    memcpy(v->data + len, tail->data, add);
    v->len = total;
    *h = v;
}}

// `first` and then the bytes of the `n` texts in `rest`, for a chain of `+`.
// With `take`, `first` is given away, and the result is its buffer when that
// has no other owner. Its room then doubles, as for an append.
static inline {n} {concat}({n} first, const {n} *rest, size_t n, bool take) {{
    size_t len = first ? first->len : 0, total = len;
    for (size_t i = 0; i < n; i++) {{
        if (rest[i] && __builtin_add_overflow(total, rest[i]->len, &total)) pithy_out_of_memory();
    }}
    if (total == len) {{
        if (!take) {retain}(&first);
        return first;
    }}
    {n} v = first;
    if (!take || !first || PITHY_COUNT(first) != 1) {{
        v = {alloc}(total);
        if (first) memcpy(v->data, first->data, len);
        if (take) {release}(&first);
    }} else if (total > v->cap) {{
        size_t cap = pithy_double(v->cap);
        if (cap < total) cap = total;
        v = pithy_alloc(v, sizeof *v + v->cap, sizeof *v, cap, 1, __alignof__(*v));
        v->cap = cap;
        v->data = v->items;
    }}
    v->len = total;
    uint8_t *at = v->data + len;
    for (size_t i = 0; i < n; i++) {{
        if (!rest[i]) continue;
        memcpy(at, rest[i]->data, rest[i]->len);
        at += rest[i]->len;
    }}
    return v;
}}

static inline bool {eq}({n} a, {n} b) {{
    size_t len = a ? a->len : 0;
    if (len != (b ? b->len : 0)) return false;
    return len == 0 || memcmp(a->data, b->data, len) == 0;
}}

static inline uint64_t {hash}({n} s) {{
    return s ? pithy_hash_bytes(s->data, s->len) : pithy_hash_bytes(NULL, 0);
}}

static inline void {print}({n} s) {{
    PITHY_PRINT_START();
    if (s) fwrite(s->data, 1, s->len, stdout);
    putchar('\n');
    PITHY_PRINT_END();
}}

static inline void {check}({n} s, int line) {{
    if (s && !pithy_utf8(s->data, s->len)) pithy_trap("invalid UTF-8", line);
}}

// The text C keeps at `p`, up to its zero byte.
static inline {n} {from_c}(const uint8_t *p, int line) {{
    size_t len = strlen((const char *)p);
    if (len == 0) return NULL;
    {n} v = {lit}((const char *)p, len);
    {check}(v, line);
    return v;
}}

// The text followed by a zero byte, to lend to C. The zero goes after the
// end, where no `String` reads, so a buffer with room is used as it is, but not
// one that other workers of a parallel loop could be lending too.
static inline {n} {cstr}({n} s, int line) {{
    size_t len = s ? s->len : 0;
    if (len > 0 && memchr(s->data, 0, len)) pithy_trap("zero byte in C string", line);
    if (s && s->cap > len && !PITHY_IN_PAR && s->count != PITHY_BORROWED) {{
        s->count++;
        s->data[len] = 0;
        return s;
    }}
    {n} v = {alloc}(len + 1);
    if (len > 0) memcpy(v->data, s->data, len);
    v->data[len] = 0;
    v->len = len;
    return v;
}}
{numbers}"#
    )
  }

  fn signature(&self, id: FuncId, f: &Func) -> String {
    let env = f.captures.as_ref().map(|_| "void *env_".to_string());
    let params: Vec<String> = (0..f.params)
      .map(|id| {
        let l = &f.locals[id];
        let star = if l.is_pointer() { "*" } else { "" };
        format!("{} {star}{}", self.c_type(&l.ty), local_ident(f, id))
      })
      .collect();
    let line = f.caller_line.then(|| format!("int {CALLER_LINE}"));
    let params: Vec<String> = env.into_iter().chain(params).chain(line).collect();
    let params = if params.is_empty() {
      "void".to_string()
    } else {
      params.join(", ")
    };
    let ret = self.c_type(&f.ret);
    let name = &self.fn_names[id];
    match &f.extern_sym {
      Some(sym) if sym == name => format!("extern {ret} {name}({params})"),
      Some(sym) => format!("extern {ret} {name}({params}) PITHY_SYM(\"{sym}\")"),
      // Not `static`: another of the program's C files may call it.
      None => format!("{ret} {name}({params})"),
    }
  }

  fn line(&mut self, indent: usize, text: &str) {
    if let Some(files) = &self.line_files
      && self.loc != 0
    {
      let file = (self.loc >> crate::diag::LINE_BITS) as usize - 1;
      let line = self.loc & ((1 << crate::diag::LINE_BITS) - 1);
      if self.next_loc != Some((file, line)) {
        writeln!(self.out, "#line {line} {}", files[file]).unwrap();
      }
      self.next_loc = Some((file, line + 1 + text.matches('\n').count() as u32));
    }
    for _ in 0..indent {
      self.out.push_str("    ");
    }
    self.out.push_str(text);
    self.out.push('\n');
  }

  /// The C lvalue for a place and its type. With `write`, every shared
  /// `Vec` buffer and `Map` table on the way is made unique first,
  /// outermost first, and a `Map` key with a fallback is added if missing.
  fn place_typed(&self, f: &Func, place: &Place, line: TrapLine, write: bool) -> (String, Ty) {
    let root = &f.locals[place.local];
    let mut s = local_name(f, place.local);
    let mut ty = root.ty.clone();
    // The handle of a `Shared` box that the place locks while it is found.
    let mut entered = None;
    for proj in &place.proj {
      ty = match (proj, &ty) {
        (Proj::Deref, Ty::Shared(inner)) => {
          // Looking a `Map` key up runs the key's `hash` and `eq`,
          // which could reach the box through another handle.
          let keyed = place
            .proj
            .iter()
            .any(|p| matches!(p, Proj::Key(_) | Proj::KeyOr(..)));
          s = if root.guard {
            format!("{s}->value")
          } else if keyed {
            entered = Some(s.clone());
            format!("(*{}({s}, {line}))", self.helper("shared_enter", &ty))
          } else {
            format!("(*{}({s}, {line}))", self.helper("shared_at", &ty))
          };
          (**inner).clone()
        }
        (Proj::Field(i), Ty::Struct(sid, args)) => {
          let (fname, fty) = &self.p.types.structs[*sid].fields[*i];
          write!(s, ".f_{fname}").unwrap();
          fty.subst(args)
        }
        (Proj::Index(index), Ty::Array(elem, len)) => {
          let index = operand(f, index);
          write!(s, ".data[pithy_idx((uint64_t){index}, {len}, {line})]").unwrap();
          (**elem).clone()
        }
        (Proj::Index(index), Ty::Vec(_) | Ty::Str) => {
          let elem = match &ty {
            Ty::Vec(elem) => (**elem).clone(),
            _ => Ty::Int(IntTy::U8),
          };
          let index = operand(f, index);
          s = if write {
            format!(
              "(*{}(&{s}, (uint64_t){index}, {line}))",
              self.helper("vec_at_mut", &ty)
            )
          } else {
            format!(
              "(*{}({s}, (uint64_t){index}, {line}))",
              self.helper("vec_at", &ty)
            )
          };
          elem
        }
        (Proj::InBounds(index), Ty::Array(elem, _)) => {
          write!(s, ".data[(uint64_t){}]", operand(f, index)).unwrap();
          (**elem).clone()
        }
        // Only read, or made unique before the loop: no check either way.
        (Proj::InBounds(index), Ty::Vec(_) | Ty::Str) => {
          let elem = match &ty {
            Ty::Vec(elem) => (**elem).clone(),
            _ => Ty::Int(IntTy::U8),
          };
          s = format!("{s}->data[(uint64_t){}]", operand(f, index));
          elem
        }
        (Proj::UniqueIndex(index), Ty::Vec(elem)) => {
          let index = operand(f, index);
          s = format!(
            "(*{}({s}, (uint64_t){index}, {line}))",
            self.helper("vec_at", &ty)
          );
          (**elem).clone()
        }
        (Proj::Key(key), Ty::Map(_, value)) => {
          let key = operand(f, key);
          s = if write {
            format!("(*{}(&{s}, {key}, {line}))", self.helper("map_at_mut", &ty))
          } else {
            format!("(*{}({s}, {key}, {line}))", self.helper("map_at", &ty))
          };
          (**value).clone()
        }
        (Proj::KeyOr(key, fallback), Ty::Map(_, value)) => {
          let key = operand(f, key);
          s = if write {
            let fallback = operand(f, fallback);
            format!(
              "(*{}(&{s}, {key}, {fallback}))",
              self.helper("map_at_or_insert", &ty)
            )
          } else {
            // A read needs somewhere for the fallback to be.
            let fallback = match fallback {
              Operand::Local(id) => format!("&{}", local_name(f, *id)),
              constant => {
                format!("&({}){{ {} }}", self.c_type(value), operand(f, constant))
              }
            };
            format!(
              "(*{}({s}, {key}, {fallback}))",
              self.helper("map_at_or", &ty)
            )
          };
          (**value).clone()
        }
        (Proj::SlotKey(slot), Ty::Map(key, _)) => {
          s = format!(
            "{}({s})[{}].key",
            self.helper("map_table", &ty),
            operand(f, slot)
          );
          (**key).clone()
        }
        (Proj::SlotValue(slot), Ty::Map(_, value)) => {
          let slot = operand(f, slot);
          s = if write {
            format!("{}(&{s})[{slot}].value", self.helper("map_table_mut", &ty))
          } else {
            format!("{}({s})[{slot}].value", self.helper("map_table", &ty))
          };
          (**value).clone()
        }
        (Proj::Deref, Ty::Ptr(inner)) => {
          s = format!("(*{s})");
          (**inner).clone()
        }
        (Proj::Index(index), Ty::Ptr(inner)) => {
          write!(s, "[{}]", operand(f, index)).unwrap();
          (**inner).clone()
        }
        (Proj::Deref, Ty::Rc(inner)) => {
          s = if write {
            format!("(*{}(&{s}))", self.helper("rc_mut", &ty))
          } else {
            format!("{s}->value")
          };
          (**inner).clone()
        }
        (Proj::Payload { variant, field }, Ty::Enum(eid, args)) => {
          let v = &self.p.types.enums[*eid].variants[*variant];
          write!(s, ".u.v_{}._{field}", v.name).unwrap();
          v.payload[*field].subst(args)
        }
        _ => unreachable!("projection does not match the type"),
      };
    }
    if let Some(handle) = entered {
      s = format!(
        "(*({} *)pithy_leave(&{handle}->busy, &{s}))",
        self.c_type(&ty)
      );
    }
    (s, ty)
  }

  /// A place that is only read.
  fn place(&self, f: &Func, place: &Place, line: TrapLine) -> String {
    self.place_typed(f, place, line, false).0
  }

  /// A place that is written, or lent to a `mut` parameter.
  fn place_mut(&self, f: &Func, place: &Place, line: TrapLine) -> String {
    self.place_typed(f, place, line, true).0
  }

  fn block(&mut self, f: &Func, stmts: &[Stmt], indent: usize) {
    for s in stmts {
      self.stmt(f, s, indent);
    }
  }

  /// Writes the text of a number or a `bool` into a buffer `name` in this
  /// frame, and declares `{name}_h`, a header that views it, as a literal's
  /// does.
  fn number_text(&mut self, f: &Func, value: &Operand, ty: &Ty, name: &str, indent: usize) {
    let v = operand(f, value);
    let (fill, start) = match ty {
      Ty::Int(t) if t.signed() => (
        format!("pithy_int_text({name}, (long long){v})"),
        format!("{name} + 24 - {name}_n"),
      ),
      Ty::Int(_) => (
        format!("pithy_uint_text({name}, (unsigned long long){v})"),
        format!("{name} + 24 - {name}_n"),
      ),
      Ty::Float(t) => (
        format!("pithy_float_text({name}, {v}, {})", *t == FloatTy::F32),
        name.to_string(),
      ),
      _ => (
        format!("({v} ? (memcpy({name}, \"true\", 4), 4) : (memcpy({name}, \"false\", 5), 5))"),
        name.to_string(),
      ),
    };
    let n = self.type_names[&Ty::Str].clone();
    self.line(indent, &format!("char {name}[32];"));
    self.line(indent, &format!("size_t {name}_n = (size_t){fill};"));
    self.line(
      indent,
      &format!(
        "struct {n}_buf {name}_h = {{ .count = PITHY_BORROWED, .len = {name}_n, .cap = {name}_n, .data = (uint8_t *)({start}) }};"
      ),
    );
  }

  /// The C that counts a copy of the shared buffer `old`, of a type and a
  /// size in bytes, or nothing. A buffer counted `PITHY_BORROWED` is a view
  /// or static, not shared.
  fn count_copy(&self, ty: &str, bytes: &str) -> String {
    if !self.copies {
      return String::new();
    }
    let ty = c_string(ty);
    format!("\n    if (PITHY_COUNT(old) != PITHY_BORROWED) pithy_copied({ty}, {bytes});")
  }

  fn stmt(&mut self, f: &Func, s: &Stmt, indent: usize) {
    if s.line != 0 {
      self.loc = s.line;
      if self.mark_lines {
        self.line(indent, &format!("pithy_at = {};", s.line));
      }
    }
    let line = TrapLine::of(f, s.line);
    match &s.kind {
      StmtKind::Let(id, Rvalue::Read(place)) if f.locals[*id].place_arg => {
        let place = self.place(f, place, line);
        self.place_args.borrow_mut().insert(*id, place);
      }
      StmtKind::Let(id, rv) => self.let_stmt(f, *id, rv, line, indent),
      StmtKind::Assign(place, value) => {
        let (slot, ty) = self.place_typed(f, place, line, true);
        let value = operand(f, value);
        let text = if self.p.types.managed(&ty) {
          // The slot takes over the new value and gives up the old one.
          let c_ty = self.c_type(&ty);
          let release = self.count_call("release", &ty, "old");
          format!("{{ {c_ty} *slot = &{slot}; {c_ty} old = *slot; *slot = {value}; {release} }}")
        } else {
          format!("{slot} = {value};")
        };
        self.line(indent, &text);
      }
      StmtKind::Push(place, value) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let text = format!(
          "{}(&{vec}, {});",
          self.helper("vec_push", &ty),
          operand(f, value)
        );
        self.line(indent, &text);
      }
      StmtKind::Reserve(place, extra) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let text = format!(
          "{}(&{vec}, {});",
          self.helper("vec_reserve", &ty),
          operand(f, extra)
        );
        self.line(indent, &text);
      }
      StmtKind::Truncate(place, n) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let text = format!(
          "{}(&{vec}, {}, {line});",
          self.helper("vec_truncate", &ty),
          operand(f, n)
        );
        self.line(indent, &text);
      }
      StmtKind::MapClear(place) => {
        let (map, ty) = self.place_typed(f, place, line, true);
        let text = format!("{}(&{map});", self.helper("map_clear", &ty));
        self.line(indent, &text);
      }
      StmtKind::VecSwap(place, i, j) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let text = format!(
          "{}(&{vec}, {}, {}, {});",
          self.helper("vec_swap", &ty),
          operand(f, i),
          operand(f, j),
          line
        );
        self.line(indent, &text);
      }
      StmtKind::VecParEach(place, body) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let Operand::Local(id) = body else {
          unreachable!("a function value is in a local")
        };
        let run = self.par_run(&f.locals[*id].ty, None);
        // The buffer is made the `Vec`'s own first, and each element's by
        // the worker that changes it.
        let text = format!(
          "{}(&{vec}); if ({vec} && {vec}->len > 0) {{ struct {run}_of of_ = {{ {vec}, {} }}; pithy_par_run({vec}->len, {run}, &of_); }}",
          self.helper("vec_unique", &ty),
          operand(f, body)
        );
        self.line(indent, &text);
      }
      StmtKind::VecPermute(place, order) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let order = operand(f, order);
        let text = format!(
          "{}(&{vec}, {order} ? {order}->data : NULL, {order} ? {order}->len : 0);",
          self.helper("vec_permute", &ty),
        );
        self.line(indent, &text);
      }
      StmtKind::VecCopy(place, at, from, start, end) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let text = format!(
          "{}(&{vec}, {}, {}, {}, {});",
          self.helper("vec_copy", &ty),
          operand(f, at),
          operand(f, from),
          operand(f, start),
          operand(f, end)
        );
        self.line(indent, &text);
      }
      StmtKind::MapSet(place, key, value) => {
        let (map, ty) = self.place_typed(f, place, line, true);
        let (key, value) = (operand(f, key), operand(f, value));
        let text = format!("{}(&{map}, {key}, {value});", self.helper("map_set", &ty));
        self.line(indent, &text);
      }
      // The text is written into a buffer in this frame, and appended
      // through a header that views it, as a literal's is.
      StmtKind::AppendText(place, value, ty) => {
        let target = self.place_mut(f, place, line);
        let append = self.helper("str_append", &Ty::Str).to_string();
        self.line(indent, "{");
        self.number_text(f, value, ty, "b", indent + 1);
        self.line(indent + 1, &format!("{append}(&{target}, &b_h);"));
        self.line(indent, "}");
      }
      StmtKind::Append(place, value) => {
        let (target, ty) = self.place_typed(f, place, line, true);
        let text = format!(
          "{}(&{target}, {});",
          self.helper("str_append", &ty),
          operand(f, value)
        );
        self.line(indent, &text);
      }
      StmtKind::CheckUtf8(value) => {
        let text = format!(
          "{}({}, {});",
          self.helper("str_check", &Ty::Str),
          operand(f, value),
          line
        );
        self.line(indent, &text);
      }
      StmtKind::MakeUnique(place) => {
        let (vec, ty) = self.place_typed(f, place, line, true);
        let text = format!("{}(&{vec});", self.helper("vec_unique", &ty));
        self.line(indent, &text);
      }
      StmtKind::Borrow(id, place) => {
        let (target, ty) = self.place_typed(f, place, line, true);
        let text = format!("{} *{} = &{target};", self.c_type(&ty), local_ident(f, *id));
        self.line(indent, &text);
      }
      StmtKind::Declare(id) => {
        // Zeroed, so the C compiler sees a value on every path.
        let name = local_ident(f, *id);
        let text = format!(
          "{} {name}; memset(&{name}, 0, sizeof {name});",
          self.c_type(&f.locals[*id].ty)
        );
        self.line(indent, &text);
      }
      StmtKind::Init(id, value) => {
        let text = format!("{} = {};", local_name(f, *id), operand(f, value));
        self.line(indent, &text);
      }
      StmtKind::StackCheck => {
        self.line(indent, &format!("PITHY_STACK_CHECK({});", line));
      }
      StmtKind::Unreachable => self.line(indent, "__builtin_unreachable();"),
      StmtKind::GlobalInit(id, value) => {
        let text = format!("{}.value = {};", self.global_names[*id], operand(f, value));
        self.line(indent, &text);
      }
      StmtKind::Lock(id) => {
        let (name, ty) = (local_name(f, *id), &f.locals[*id].ty);
        let text = format!("{}({name}, {});", self.helper("shared_lock", ty), line);
        self.line(indent, &text);
      }
      StmtKind::Retain(id) | StmtKind::Drop(id) => {
        let kind = if matches!(s.kind, StmtKind::Retain(_)) {
          "retain"
        } else {
          // The borrow that locked the box ends here.
          if f.locals[*id].guard {
            self.line(indent, &format!("{}->busy = 0;", local_name(f, *id)));
          }
          "release"
        };
        if !f.locals[*id].global {
          let text = self.count_call(kind, &f.locals[*id].ty, &local_name(f, *id));
          self.line(indent, &text);
        }
      }
      StmtKind::Eval(rv) => {
        let text = match rv {
          Rvalue::Call(fid, _, args) => self.call(f, *fid, args, line),
          Rvalue::CallValue(place, args) => self.call_value(f, place, args, line),
          _ => unreachable!("only calls are evaluated for effect"),
        };
        self.line(indent, &format!("{text};"));
      }
      StmtKind::If(cond, then, els) => {
        let cond = operand(f, cond);
        if then.is_empty() {
          self.line(indent, &format!("if (!{cond}) {{"));
          self.block(f, els, indent + 1);
        } else {
          self.line(indent, &format!("if ({cond}) {{"));
          self.block(f, then, indent + 1);
          if !els.is_empty() {
            self.line(indent, "} else {");
            self.block(f, els, indent + 1);
          }
        }
        self.line(indent, "}");
      }
      StmtKind::Block(body) => {
        self.line(indent, "{");
        self.block(f, body, indent + 1);
        self.line(indent, "}");
      }
      StmtKind::Loop(body) => {
        self.line(indent, "for (;;) {");
        self.block(f, body, indent + 1);
        self.line(indent, "}");
      }
      StmtKind::ForRange {
        var,
        start,
        end,
        body,
      } => {
        let name = local_ident(f, *var);
        let text = format!(
          "for ({} {name} = {}; {name} < {}; {name}++) {{",
          self.c_type(&f.locals[*var].ty),
          operand(f, start),
          operand(f, end)
        );
        self.line(indent, &text);
        self.block(f, body, indent + 1);
        self.line(indent, "}");
      }
      StmtKind::Switch { tag, arms, default } => {
        // An if-chain rather than a C `switch`, so that `break` inside an
        // arm still leaves the enclosing loop.
        let tag = operand(f, tag);
        let mut first = true;
        for (i, (variant, body)) in arms.iter().enumerate() {
          let lead = if first { "" } else { "} else " };
          // With no default the arms are exhaustive, so the last one needs no test.
          if default.is_none() && i + 1 == arms.len() {
            self.line(indent, &format!("{lead}{{"));
          } else {
            self.line(indent, &format!("{lead}if ({tag} == {variant}) {{"));
          }
          self.block(f, body, indent + 1);
          first = false;
        }
        if let Some(body) = default {
          self.line(indent, if first { "{" } else { "} else {" });
          self.block(f, body, indent + 1);
          first = false;
        }
        if !first {
          self.line(indent, "}");
        }
      }
      StmtKind::Break => self.line(indent, "break;"),
      StmtKind::Continue => self.line(indent, "continue;"),
      StmtKind::Return(None) => self.line(indent, "return;"),
      StmtKind::Return(Some(value)) => {
        let text = format!("return {};", operand(f, value));
        self.line(indent, &text);
      }
      StmtKind::Trap { what, error: None } => {
        self.line(indent, &format!("pithy_trap(\"{what}\", {});", line));
      }
      StmtKind::Trap {
        what,
        error: Some(e),
      } => {
        let e = operand(f, e);
        let text = format!(
          "pithy_trap_error(\"{what}\", {e} ? {e}->data : NULL, {e} ? {e}->len : 0, {});",
          line
        );
        self.line(indent, &text);
      }
      StmtKind::AssertFail {
        differ,
        shown: None,
      } => {
        let what = if *differ {
          "assertion failed: the values differ"
        } else {
          "assertion failed"
        };
        self.line(indent, &format!("pithy_trap(\"{what}\", {});", line));
      }
      StmtKind::AssertFail {
        shown: Some((l, r, quote)),
        ..
      } => {
        let (l, r) = (operand(f, l), operand(f, r));
        let text = format!(
          "pithy_assert_eq_fail({l} ? {l}->data : NULL, {l} ? {l}->len : 0, {r} ? {r}->data : NULL, {r} ? {r}->len : 0, {quote}, {});",
          line
        );
        self.line(indent, &text);
      }
      StmtKind::Print(value, ty) => {
        let v = operand(f, value);
        let text = match ty {
          Ty::Int(t) if t.signed() => format!("printf(\"%lld\\n\", (long long){v});"),
          Ty::Int(_) => format!("printf(\"%llu\\n\", (unsigned long long){v});"),
          Ty::Float(t) => format!(
            "{{ char b_[32]; int n_ = pithy_float_text(b_, {v}, {}); b_[n_++] = '\\n'; fwrite(b_, 1, n_, stdout); }}",
            *t == FloatTy::F32
          ),
          Ty::Str => format!("{}({v});", self.helper("str_print", ty)),
          _ => format!("puts({v} ? \"true\" : \"false\");"),
        };
        self.line(indent, &text);
      }
    }
  }

  /// The arguments of a call, to `callee` when it is a function called
  /// directly, whose parameters may be passed by address.
  fn args(&self, f: &Func, callee: Option<&Func>, args: &[Arg], line: TrapLine) -> Vec<String> {
    args
      .iter()
      .enumerate()
      .map(|(i, a)| match a {
        Arg::Value(op) if callee.is_some_and(|c| c.locals[i].by_addr) => match op {
          Operand::Local(id) if f.locals[*id].place_arg => {
            format!("&{}", self.place_args.borrow()[id])
          }
          _ => format!("&{}", operand(f, op)),
        },
        Arg::Value(op) => operand(f, op),
        Arg::Mut(place) => format!("&{}", self.place_mut(f, place, line)),
      })
      .collect()
  }

  fn call(&self, f: &Func, fid: FuncId, args: &[Arg], line: TrapLine) -> String {
    let callee = &self.p.funcs[fid];
    if callee.extern_sym.is_none() {
      let mut args = self.args(f, Some(callee), args, line);
      if callee.caller_line {
        args.push(line.to_string());
      }
      let args = args.join(", ");
      return format!("{}({args})", self.fn_names[fid]);
    }
    // A `ptr` or `cstr` parameter of an `extern fn` gets the address of
    // what is lent to it.
    let args: Vec<String> = args
      .iter()
      .enumerate()
      .map(|(i, arg)| match (&callee.locals[i].ty, arg) {
        (param, Arg::Value(Operand::Local(id))) if matches!(param, Ty::Ptr(_) | Ty::CStr) => {
          let local = &f.locals[*id];
          let value = local_name(f, *id);
          // A pointer is passed as it is.
          if local.ty == *param {
            value
          } else {
            self.lend(&value, &local.ty, false)
          }
        }
        (Ty::Ptr(_), Arg::Mut(place)) => {
          let (value, ty) = self.place_typed(f, place, line, true);
          self.lend(&value, &ty, true)
        }
        (Ty::Ptr(_) | Ty::CStr, _) => unreachable!("a lend is of a local or a place"),
        _ => self
          .args(f, None, std::slice::from_ref(arg), line)
          .remove(0),
      })
      .collect();
    format!("{}({})", self.fn_names[fid], args.join(", "))
  }

  /// The pointer that lends `value`, an lvalue of type `ty`, to C: the
  /// data of a `Vec` or `String`, the elements of an array, or else the
  /// address of the value. A `mut` lend makes a shared buffer unique first.
  fn lend(&self, value: &str, ty: &Ty, is_mut: bool) -> String {
    match ty {
      Ty::CStr => value.to_string(),
      Ty::Vec(_) | Ty::Str if is_mut => {
        format!("{}(&{value})", self.helper("vec_lend", ty))
      }
      // An empty one has no buffer, and lends a valid pointer to no data.
      Ty::Vec(_) | Ty::Str => {
        format!("({value} ? (void *){value}->data : (void *)pithy_empty)")
      }
      Ty::Array(..) => format!("(void *){value}.data"),
      _ => format!("(void *)&{value}"),
    }
  }

  /// The wrapper with C's calling convention that calls the function
  /// `fid`, made when first asked for.
  fn c_fn(&mut self, fid: FuncId, c_fn: &FnTy) -> String {
    if let Some((name, _)) = self.c_fns.get(&fid) {
      return name.clone();
    }
    let callee = &self.p.funcs[fid];
    let name = self.unique(format!("{}_c", self.fn_names[fid]));
    let mut params = Vec::new();
    let mut args = Vec::new();
    for (i, (ty, is_mut)) in c_fn.params.iter().enumerate() {
      let star = if *is_mut { " *" } else { "" };
      params.push(format!("{}{star} a{i}", self.c_type(ty)));
      // A `mut` parameter is a pointer in both; another that Pithy
      // passes by address is in the wrapper's frame.
      let by_ref = callee.locals[i].is_pointer() && !is_mut;
      args.push(format!("{}a{i}", if by_ref { "&" } else { "" }));
    }
    // C's call has no Pithy line.
    if callee.caller_line {
      args.push("0".to_string());
    }
    let params = if params.is_empty() {
      "void".to_string()
    } else {
      params.join(", ")
    };
    let call = format!("{}({})", self.fn_names[fid], args.join(", "));
    let ret = self.c_type(&c_fn.ret);
    let body = if c_fn.ret == Ty::Unit {
      format!("{call};")
    } else {
      format!("return {call};")
    };
    let def = format!("\nstatic inline {ret} {name}({params}) {{\n    {body}\n}}\n");
    self.c_fns.insert(fid, (name.clone(), def));
    name
  }

  /// The C value of a `Sym` of `LoopFacts`, worked out in variables
  /// named after `flag`, which each overflow clears. `known` holds those
  /// worked out already.
  fn sym(
    &mut self,
    f: &Func,
    sym: &Sym,
    flag: &str,
    known: &mut HashMap<String, String>,
    indent: usize,
  ) -> String {
    let (builtin, a, b) = match sym {
      Sym::Int(n) => return int_const(i128::from(*n), IntTy::I64),
      Sym::Local(id) => return local_name(f, *id),
      Sym::Add(a, b) => ("add", a, b),
      Sym::Sub(a, b) => ("sub", a, b),
      Sym::Mul(a, b) => ("mul", a, b),
    };
    let key = format!("{sym:?}");
    if let Some(value) = known.get(&key) {
      return value.clone();
    }
    let (a, b) = (
      self.sym(f, a, flag, known, indent),
      self.sym(f, b, flag, known, indent),
    );
    let value = format!("{flag}_{}", known.len());
    self.line(
      indent,
      &format!("int64_t {value}; {flag} &= !__builtin_{builtin}_overflow({a}, {b}, &{value});"),
    );
    known.insert(key, value.clone());
    value
  }

  /// A call to a function value, which gets its captures first.
  fn call_value(&self, f: &Func, place: &Place, args: &[Arg], line: TrapLine) -> String {
    let value = self.place(f, place, line);
    let mut all = vec![format!("{value}.env")];
    all.extend(self.args(f, None, args, line));
    format!("{value}.fn({})", all.join(", "))
  }

  fn let_stmt(&mut self, f: &Func, id: LocalId, rv: &Rvalue, line: TrapLine, indent: usize) {
    let name = local_name(f, id);
    let ty = &f.locals[id].ty;
    let c_ty = self.c_type(ty);
    let op = |o: &Operand| operand(f, o);
    let init = match rv {
      Rvalue::Use(value) => op(value),
      Rvalue::Read(place) => self.place(f, place, line),
      Rvalue::Tag(place) => format!("{}.tag", self.place(f, place, line)),
      Rvalue::Bin(bin, a, b, Ty::Int(t)) if bin.is_arithmetic() => {
        // A constant divisor shows which checks can fail.
        let divisor = match b {
          Operand::Int(n, _) => Some(*n),
          _ => None,
        };
        let (a, b) = (op(a), op(b));
        match bin {
          BinOp::Add | BinOp::Sub | BinOp::Mul => {
            let builtin = match bin {
              BinOp::Add => "add",
              BinOp::Sub => "sub",
              _ => "mul",
            };
            self.line(indent, &format!("{c_ty} {name};"));
            self.line(
                            indent,
                            &format!(
                                "if (__builtin_{builtin}_overflow({a}, {b}, &{name})) pithy_trap(\"integer overflow\", {line});"
                            ),
                        );
            return;
          }
          _ => {
            if divisor.is_none_or(|n| n == 0) {
              self.line(
                indent,
                &format!("if ({b} == 0) pithy_trap(\"division by zero\", {line});"),
              );
            }
            if !t.signed() || divisor.is_some_and(|n| n != -1) {
              format!("{a} {} {b}", bin.symbol())
            } else if *bin == BinOp::Div {
              let min = int_const(t.min(), *t);
              self.line(
                indent,
                &format!(
                  "if ({a} == {min} && {b} == -1) pithy_trap(\"integer overflow\", {line});"
                ),
              );
              format!("{a} / {b}")
            } else {
              // `MIN % -1` is 0, but C leaves it undefined.
              format!("{b} == -1 ? 0 : {a} % {b}")
            }
          }
        }
      }
      // Each is worked out on 64 unsigned bits, where nothing is
      // undefined, and cut back to the type: the low bits are the same.
      Rvalue::Bin(bin, a, b, Ty::Int(t)) if bin.is_bitwise() => {
        let (a, b) = (op(a), op(b));
        let wide = |x: &str| format!("(uint64_t){x}");
        match bin {
          BinOp::Shl | BinOp::Shr => {
            self.line(
              indent,
              &format!(
                "if ((uint64_t){b} >= {}) pithy_trap(\"shift out of range\", {line});",
                t.bits()
              ),
            );
            if *bin == BinOp::Shl {
              format!("({c_ty})({} << {b})", wide(&a))
            } else {
              // Arithmetic for a signed type: the sign is kept.
              format!("({c_ty})({a} >> {b})")
            }
          }
          BinOp::WrapAdd => format!("({c_ty})({} + {})", wide(&a), wide(&b)),
          BinOp::WrapSub => format!("({c_ty})({} - {})", wide(&a), wide(&b)),
          BinOp::WrapMul => format!("({c_ty})({} * {})", wide(&a), wide(&b)),
          _ => format!("({c_ty})({a} {} {b})", bin.symbol()),
        }
      }
      Rvalue::Bin(bin, a, b, Ty::Str) => {
        let not = if *bin == BinOp::Ne { "!" } else { "" };
        format!(
          "{not}{}({}, {})",
          self.helper("str_eq", &Ty::Str),
          op(a),
          op(b)
        )
      }
      Rvalue::Bin(bin, a, b, _) => format!("{} {} {}", op(a), bin.symbol(), op(b)),
      Rvalue::Neg(value, Ty::Int(t)) => {
        let zero = int_const(0, *t);
        self.line(indent, &format!("{c_ty} {name};"));
        self.line(
                    indent,
                    &format!(
                        "if (__builtin_sub_overflow({zero}, {}, &{name})) pithy_trap(\"integer overflow\", {line});",
                        op(value)
                    ),
                );
        return;
      }
      Rvalue::Neg(value, _) => format!("-{}", op(value)),
      Rvalue::Not(value) if matches!(ty, Ty::Int(_)) => format!("({c_ty})~{}", op(value)),
      Rvalue::Not(value) => format!("!{}", op(value)),
      Rvalue::Cast { value, from, to } => {
        let v = op(value);
        match (from, to) {
          (Ty::Int(_), Ty::Int(_)) => {
            // Adding zero in the target type reports whether the value fits.
            self.line(indent, &format!("{c_ty} {name};"));
            self.line(
                            indent,
                            &format!(
                                "if (__builtin_add_overflow({v}, 0, &{name})) pithy_trap(\"conversion out of range\", {line});"
                            ),
                        );
            return;
          }
          (Ty::Float(_), Ty::Int(t)) => {
            // Truncation is defined only when the result fits; NaN fails both tests.
            let high = 2f64.powi(t.bits() as i32 - i32::from(t.signed()));
            let low = if !t.signed() {
              "> -1.0".to_string()
            } else if t.bits() == 64 {
              format!(">= {:.1}", -high)
            } else {
              format!("> {:.1}", -high - 1.0)
            };
            self.line(
                            indent,
                            &format!(
                                "if (!((double){v} {low} && (double){v} < {high:.1})) pithy_trap(\"conversion out of range\", {line});"
                            ),
                        );
            format!("({c_ty}){v}")
          }
          // A new handle to the box the pointer points at.
          (Ty::Ptr(_), Ty::Shared(_)) => {
            self.line(indent, &format!("{c_ty} {name} = ({c_ty}){v};"));
            let retain = self.count_call("retain", to, &name);
            self.line(indent, &retain);
            return;
          }
          _ => format!("({c_ty}){v}"),
        }
      }
      Rvalue::LoopFacts(facts) => {
        self.line(indent, &format!("{c_ty} {name} = true;"));
        let mut known = HashMap::new();
        let mut checked = HashSet::new();
        for fact in facts {
          let (sym, bound) = match fact {
            Fact::Fits(sym) => (sym, None),
            Fact::InLen(sym, place) => {
              let (vec, vec_ty) = self.place_typed(f, place, line, false);
              (
                sym,
                Some(format!("{}({vec})", self.helper("vec_len", &vec_ty))),
              )
            }
            Fact::Below(sym, n) => (sym, Some(format!("{n}ull"))),
          };
          let value = self.sym(f, sym, &name, &mut known, indent);
          if let Some(bound) = bound {
            // A negative value is a large one as a `uint64_t`.
            let text = format!("{name} &= (uint64_t){value} < (uint64_t){bound};");
            if checked.insert(text.clone()) {
              self.line(indent, &text);
            }
          }
        }
        return;
      }
      Rvalue::Call(fid, _, args) => self.call(f, *fid, args, line),
      Rvalue::CallValue(place, args) => self.call_value(f, place, args, line),
      Rvalue::Lend(Operand::Local(id), lent) => {
        let value = local_name(f, *id);
        format!("({c_ty}){}", self.lend(&value, lent, false))
      }
      Rvalue::Lend(..) => unreachable!("a lend is of a local"),
      Rvalue::CFn(fid, _) => {
        let Ty::CFn(c_fn) = ty else {
          unreachable!("a C function pointer has its type")
        };
        self.c_fn(*fid, c_fn)
      }
      Rvalue::Closure(fid, _, captures, Env::Boxed) if !captures.is_empty() => {
        // A box that holds a copy of each captured value.
        let (env, drop) = self.boxes[fid].clone();
        let b = format!("{name}_env");
        self.line(
          indent,
          &format!(
            "struct {env} *{b} = pithy_alloc(NULL, 0, sizeof *{b}, 0, 0, __alignof__(*{b}));"
          ),
        );
        self.line(indent, &format!("{b}->count = 1;"));
        self.line(indent, &format!("{b}->drop = {drop};"));
        for (slot, id) in captures.iter().enumerate() {
          let value = local_name(f, *id);
          self.line(indent, &format!("{b}->c{slot} = {value};"));
          self.line(indent, &format!("{b}->slots[{slot}] = &{b}->c{slot};"));
        }
        if self.p.funcs[*fid].spawned {
          for (slot, id) in captures.iter().enumerate() {
            let send = self.count_call("send", &f.locals[*id].ty, &format!("{b}->c{slot}"));
            if !send.is_empty() {
              self.line(indent, &send);
            }
          }
        }
        format!("{{ .fn = {}, .env = {b}->slots }}", self.fn_names[*fid])
      }
      Rvalue::Closure(fid, _, captures, _) => {
        // The addresses of the captured variables, in an array that
        // lives as long as the call the closure is passed to, or as
        // the variable it is in.
        let env = if captures.is_empty() {
          "NULL".to_string()
        } else {
          let addrs: Vec<String> = captures
            .iter()
            .map(|id| {
              if f.locals[*id].is_pointer() {
                local_ident(f, *id)
              } else {
                format!("&{}", local_ident(f, *id))
              }
            })
            .collect();
          self.line(
            indent,
            &format!("void *{name}_env[] = {{ {} }};", addrs.join(", ")),
          );
          format!("{name}_env")
        };
        format!("{{ .fn = {}, .env = {env} }}", self.fn_names[*fid])
      }
      Rvalue::Required { .. } => unreachable!("a required call reached code generation"),
      Rvalue::Hash(value, Ty::Str) => {
        format!("{}({})", self.helper("str_hash", &Ty::Str), op(value))
      }
      Rvalue::Hash(value, _) => format!("pithy_hash((uint64_t){})", op(value)),
      Rvalue::HashMix(a, b) => format!("pithy_hash_mix({}, {})", op(a), op(b)),
      Rvalue::Union(field, value) => {
        let Ty::Struct(sid, _) = ty else {
          unreachable!()
        };
        // C leaves the bytes after the member it sets unspecified.
        let fname = &self.p.types.structs[*sid].fields[*field].0;
        let value = op(value);
        self.line(indent, &format!("{c_ty} {name};"));
        self.line(indent, &format!("memset(&{name}, 0, sizeof {name});"));
        self.line(indent, &format!("{name}.f_{fname} = {value};"));
        return;
      }
      Rvalue::Struct(fields) => {
        let Ty::Struct(sid, _) = ty else {
          unreachable!()
        };
        let def = &self.p.types.structs[*sid];
        let inits: Vec<String> = def
          .fields
          .iter()
          .zip(fields)
          .map(|((fname, _), value)| format!(".f_{fname} = {}", op(value)))
          .collect();
        if inits.is_empty() {
          "{ 0 }".to_string()
        } else {
          format!("{{ {} }}", inits.join(", "))
        }
      }
      Rvalue::Variant(variant, payload) => {
        let Ty::Enum(eid, _) = ty else { unreachable!() };
        let vname = &self.p.types.enums[*eid].variants[*variant].name;
        if payload.is_empty() {
          format!("{{ .tag = {variant} }}")
        } else {
          let values: Vec<String> = payload.iter().map(op).collect();
          format!(
            "{{ .tag = {variant}, .u = {{ .v_{vname} = {{ {} }} }} }}",
            values.join(", ")
          )
        }
      }
      Rvalue::Array(elems) => {
        let values: Vec<String> = elems.iter().map(op).collect();
        format!("{{ {{ {} }} }}", values.join(", "))
      }
      Rvalue::Repeat(value, len) => {
        let Ty::Array(elem, _) = ty else {
          unreachable!()
        };
        let slot = format!("{name}.data[i]");
        // Each element is one more owner of the value.
        let retain = self.count_call("retain", elem, &slot);
        self.line(indent, &format!("{c_ty} {name};"));
        self.line(
          indent,
          &format!(
            "for (size_t i = 0; i < {len}; i++) {{ {slot} = {}; {retain} }}",
            op(value)
          ),
        );
        return;
      }
      Rvalue::VecNew(elems) => {
        if elems.is_empty() {
          "NULL".to_string()
        } else {
          let len = elems.len();
          self.line(
            indent,
            &format!("{c_ty} {name} = {}({len});", self.helper("vec_alloc", ty)),
          );
          for (i, elem) in elems.iter().enumerate() {
            self.line(indent, &format!("{name}->data[{i}] = {};", op(elem)));
          }
          self.line(indent, &format!("{name}->len = {len};"));
          return;
        }
      }
      Rvalue::VecConst(elems) => {
        let Ty::Vec(elem) = ty else { unreachable!() };
        let len = elems.len();
        let inits: Vec<String> = elems.iter().map(|c| self.const_init(f, elem, c)).collect();
        let data = format!("{name}_data");
        self.line(
          indent,
          &format!(
            "static const {} {data}[{len}] = {{ {} }};",
            self.c_type(elem),
            inits.join(", ")
          ),
        );
        self.line(
          indent,
          &format!("{c_ty} {name} = {}({len});", self.helper("vec_alloc", ty)),
        );
        self.line(
          indent,
          &format!("memcpy({name}->data, {data}, sizeof {data});"),
        );
        self.line(indent, &format!("{name}->len = {len};"));
        return;
      }
      Rvalue::VecRepeat(_, Operand::Int(0, _)) => "NULL".to_string(),
      Rvalue::VecRepeat(value, len) => {
        let Ty::Vec(elem) = ty else { unreachable!() };
        let slot = format!("{name}->data[i]");
        let retain = self.count_call("retain", elem, &slot);
        let alloc = self.helper("vec_alloc", ty);
        // An empty `Vec` is `NULL`, whatever made it.
        let (n, guard) = match len {
          Operand::Int(n, _) => (n.to_string(), String::new()),
          _ => (op(len), format!("{} == 0 ? NULL : ", op(len))),
        };
        self.line(indent, &format!("{c_ty} {name} = {guard}{alloc}({n});"));
        self.line(
          indent,
          &format!(
            "for (size_t i = 0; i < {n}; i++) {{ {slot} = {}; {retain} }}",
            op(value)
          ),
        );
        self.line(indent, &format!("if ({name}) {name}->len = {n};"));
        return;
      }
      Rvalue::RcNew(value) => format!("{}({})", self.helper("rc_new", ty), op(value)),
      Rvalue::RcConst(variant) => {
        let text = format!(
          "static struct {c_ty}_buf {name}_box = {{ .count = PITHY_BORROWED, .value = {{ .tag = {variant} }} }};"
        );
        self.line(indent, &text);
        format!("&{name}_box")
      }
      Rvalue::SharedNew(value) => {
        format!("{}({})", self.helper("shared_new", ty), op(value))
      }
      Rvalue::Global(id) => format!("&{}", self.global_names[*id]),
      Rvalue::Static(id) => format!("{}()", self.static_names[*id]),
      Rvalue::WeakNew(value) => format!("({0}->weak++, {0})", op(value)),
      Rvalue::Upgrade(value) => {
        let Operand::Local(weak) = value else {
          unreachable!("a `Weak` is always in a local")
        };
        let upgrade = self.helper("weak_upgrade", &f.locals[*weak].ty);
        format!("{upgrade}({})", op(value))
      }
      Rvalue::ThreadStart(body) => {
        let Operand::Local(id) = body else {
          unreachable!("a function value is in a local")
        };
        let Ty::Fn(fn_ty) = &f.locals[*id].ty else {
          unreachable!("a thread runs a function")
        };
        let ret = fn_ty.ret.clone();
        let (run, ret, v) = (self.thread_run(&ret), self.c_type(&ret), op(body));
        format!(
          "({c_ty})pithy_thread_start({run}, (void (*)(void)){v}.fn, {v}.env, pithy_alloc(NULL, 0, 0, 1, PITHY_MAX(sizeof({ret}), 1), __alignof__({ret})))"
        )
      }
      Rvalue::ParMap(v, body) => {
        let Operand::Local(id) = body else {
          unreachable!("a function value is in a local")
        };
        let (from, body_ty) = (op(v), f.locals[*id].ty.clone());
        let run = self.par_run(&body_ty, Some(ty));
        let alloc = self.helper("vec_alloc", ty).to_string();
        self.line(indent, &format!("{c_ty} {name} = NULL;"));
        self.line(
          indent,
          &format!(
            "if ({from} && {from}->len > 0) {{ {name} = {alloc}({from}->len); struct {run}_of of_ = {{ {from}, {}, {name} }}; pithy_par_run({from}->len, {run}, &of_); {name}->len = {from}->len; }}",
            op(body)
          ),
        );
        return;
      }
      Rvalue::ThreadTake(raw) => {
        format!("*({c_ty} *)*(void **){}", op(raw))
      }
      Rvalue::ChanNew => {
        let Ty::Struct(_, args) = ty else {
          unreachable!("a channel is a struct")
        };
        let (drop, elem) = (self.chan_drop(&args[0]), self.c_type(&args[0]));
        format!("{{ .f_queue = pithy_chan_new(sizeof({elem}), __alignof__({elem}), {drop}) }}")
      }
      Rvalue::ChanSend(chan, value) => {
        let sent = local_name(f, *value);
        let send = self.count_call("send", &f.locals[*value].ty, &sent);
        if !send.is_empty() {
          self.line(indent, &send);
        }
        format!("pithy_chan_put({}.f_queue, &{sent})", op(chan))
      }
      Rvalue::ChanRaw(chan) => format!("({c_ty}){}.f_queue", op(chan)),
      Rvalue::CLit(text) => c_string(text),
      Rvalue::PtrNull => "NULL".to_string(),
      Rvalue::PtrIsNull(p) => format!("{} == NULL", op(p)),
      Rvalue::PtrOffset(p, n) => format!("{} + {}", op(p), op(n)),
      Rvalue::PtrToVec(p, n) => {
        format!("{}({}, {})", self.helper("vec_from_ptr", ty), op(p), op(n))
      }
      Rvalue::FromCStr(p) => {
        format!("{}({}, {line})", self.helper("str_from_c", ty), op(p))
      }
      Rvalue::ToStr(value, from) => {
        let v = op(value);
        let h = |kind| self.helper(kind, &Ty::Str);
        match from {
          Ty::Int(t) if t.signed() => format!("{}((long long){v})", h("str_of_int")),
          Ty::Int(_) => format!("{}((unsigned long long){v})", h("str_of_uint")),
          Ty::Float(t) => format!("{}({v}, {})", h("str_of_float"), *t == FloatTy::F32),
          _ => format!("{}({v})", h("str_of_bool")),
        }
      }
      Rvalue::ParseInt(s) => format!("{}({})", self.helper("str_parse_int", &Ty::Str), op(s)),
      Rvalue::ParseFloat(s) => {
        format!("{}({})", self.helper("str_parse_float", &Ty::Str), op(s))
      }
      Rvalue::ToCStr(value) => {
        format!(
          "{}({}, {line})",
          self.helper("str_cstr", &Ty::Str),
          op(value)
        )
      }
      Rvalue::Concat { pieces, take } => {
        self.line(indent, &format!("{c_ty} {name};"));
        self.line(indent, "{");
        let mut texts = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
          texts.push(match piece {
            Piece::Str(op) => operand(f, op),
            Piece::Text(op, ty) => {
              let b = format!("b{i}");
              self.number_text(f, op, ty, &b, indent + 1);
              format!("&{b}_h")
            }
          });
        }
        let (n, rest) = (texts.len() - 1, texts[1..].join(", "));
        let concat = self.helper("str_concat", ty).to_string();
        self.line(indent + 1, &format!("{c_ty} rest[{n}] = {{ {rest} }};"));
        self.line(
          indent + 1,
          &format!("{name} = {concat}({}, rest, {n}, {take});", texts[0]),
        );
        self.line(indent, "}");
        return;
      }
      Rvalue::Str(text) if text.is_empty() => "NULL".to_string(),
      // A view of the literal's static bytes, in a header in this frame,
      // as for a part: reading it allocates nothing, and storing it or
      // changing it copies it.
      Rvalue::Str(text) => {
        self.line(
          indent,
          &format!(
            "struct {c_ty}_buf {name}_h = {{ .count = PITHY_BORROWED, .len = {len}, .cap = {len}, .data = (uint8_t *){} }};",
            c_string(text),
            len = text.len()
          ),
        );
        self.line(indent, &format!("{c_ty} {name} = &{name}_h;"));
        return;
      }
      Rvalue::Part {
        src,
        of,
        start,
        end,
        view,
      } => {
        let (base, _) = self.place_typed(f, src, line, false);
        let (data, len) = match of {
          PartOf::Vec | PartOf::Str => (
            format!("({base} ? {base}->data : NULL)"),
            format!("({base} ? {base}->len : 0)"),
          ),
          PartOf::Array(n) => (format!("{base}.data"), format!("{n}")),
          PartOf::Ptr => (base.clone(), "UINT64_MAX".to_string()),
        };
        let s = start.as_ref().map_or("0".to_string(), |o| operand(f, o));
        let e = match end {
          Some(o) => operand(f, o),
          None => len.clone(),
        };
        self.line(
          indent,
          &format!("uint64_t {name}_s = (uint64_t){s}, {name}_e = (uint64_t){e};"),
        );
        self.line(
          indent,
          &format!("pithy_range({name}_s, {name}_e, {len}, {line});"),
        );
        if *of == PartOf::Str {
          self.line(
            indent,
            &format!("pithy_text_range({data}, {name}_s, {name}_e, {len}, {line});"),
          );
        }
        // The header lives in this frame; see the top of this file.
        self.line(
          indent,
          &format!(
            "struct {c_ty}_buf {name}_h = {{ .count = PITHY_BORROWED, .len = {name}_e - {name}_s, .cap = {name}_e - {name}_s, .data = {name}_e > {name}_s ? {data} + {name}_s : NULL }};"
          ),
        );
        self.line(
          indent,
          &format!("{c_ty} {name} = {name}_e > {name}_s ? &{name}_h : NULL;"),
        );
        if !view {
          // A copy: `retain` gives a view a buffer of its own.
          self.line(indent, &format!("{}(&{name});", self.helper("retain", ty)));
        }
        return;
      }
      Rvalue::Len(place) => {
        let (vec, vec_ty) = self.place_typed(f, place, line, false);
        let kind = if matches!(vec_ty, Ty::Map(..)) {
          "map_len"
        } else {
          "vec_len"
        };
        format!("{}({vec})", self.helper(kind, &vec_ty))
      }
      Rvalue::MapNew(entries) => {
        if entries.is_empty() {
          "NULL".to_string()
        } else {
          // Room for every entry, so the table is not grown while it is filled.
          let mut cap = 8;
          while entries.len() > cap - cap / 4 {
            cap *= 2;
          }
          self.line(
            indent,
            &format!("{c_ty} {name} = {}({cap});", self.helper("map_alloc", ty)),
          );
          for (key, value) in entries {
            let text = format!(
              "{}(&{name}, {}, {});",
              self.helper("map_set", ty),
              op(key),
              op(value)
            );
            self.line(indent, &text);
          }
          return;
        }
      }
      Rvalue::MapGet(place, key) | Rvalue::MapRemove(place, key) => {
        let remove = matches!(rv, Rvalue::MapRemove(..));
        let (map, map_ty) = self.place_typed(f, place, line, remove);
        format!(
          "{}(&{map}, {}, {remove})",
          self.helper("map_get_remove", &map_ty),
          op(key)
        )
      }
      Rvalue::MapHas(place, key) => {
        let (map, map_ty) = self.place_typed(f, place, line, false);
        format!(
          "{}({map}, {}) != NULL",
          self.helper("map_find", &map_ty),
          op(key)
        )
      }
      Rvalue::MapSlots(place) => {
        let (map, map_ty) = self.place_typed(f, place, line, false);
        format!("{}({map})", self.helper("map_cap", &map_ty))
      }
      Rvalue::MapLive(place, slot) => {
        let (map, map_ty) = self.place_typed(f, place, line, false);
        format!("{}({map}, {})", self.helper("map_live", &map_ty), op(slot))
      }
      Rvalue::Pop(place) => {
        let (vec, vec_ty) = self.place_typed(f, place, line, true);
        format!("{}(&{vec})", self.helper("vec_pop", &vec_ty))
      }
    };
    self.line(indent, &format!("{c_ty} {name} = {init};"));
  }
}
