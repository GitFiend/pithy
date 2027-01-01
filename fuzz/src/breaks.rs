//! Breaks one rule in a program that compiles, which the compiler then has
//! to reject. Most breaks are one wrong line, and the only errors are to be
//! on that line. The rest take something out that the program needs.

use std::collections::{BTreeSet, HashMap};

use crate::ast::*;
use crate::check::{Bug, general, quietly};
use crate::packages::{self, Text};
use crate::reduce;
use crate::rng::Rng;

/// How many ways to break each program.
const EACH: usize = 8;

/// The id of the wrong line, which no other statement has.
const WRONG: usize = usize::MAX;

/// A line that can go before the statement `at` of the block `block`.
struct Spot {
  block: usize,
  at: usize,
  rule: &'static str,
  line: String,
}

/// The first rule whose break the compiler does not report as it should, and
/// the program that shows it.
pub fn check(program: &Program, seed: u64) -> Option<(Text, Bug)> {
  let mut rng = Rng::new(seed ^ 0xB4EA_4B4E);
  let spots = spots(program);
  let mut rules: Vec<&str> = spots.iter().map(|s| s.rule).collect();
  rules.sort_unstable();
  rules.dedup();
  for _ in 0..EACH {
    // By the rule first, as some have far more places than others.
    let rule = *rng.pick(&rules);
    let of: Vec<&Spot> = spots.iter().filter(|s| s.rule == rule).collect();
    let spot = *rng.pick(&of);
    let mut broken = program.clone();
    insert(&mut broken, spot);
    let Some(bug) = wrong_line(&broken, rule) else {
      continue;
    };
    // Out of the block around it, a variable could be used after all.
    if rule != SCOPE {
      broken = reduce::reduce(broken, |p| {
        wrong_line(p, rule).is_some_and(|b| b.kind == bug.kind)
      });
    }
    let bug = wrong_line(&broken, rule).unwrap_or(bug);
    return Some((packages::split(&broken), bug));
  }
  let mut lacking: Vec<(&str, Text)> = Vec::new();
  let mut p = program.clone();
  if take_arm(&mut p, &mut rng) {
    lacking.push(("a `match` lacks an arm", packages::split(&p)));
  }
  let mut p = program.clone();
  if take_return(&mut p, &mut rng) {
    lacking.push(("a function lacks its `return`", packages::split(&p)));
  }
  let text = packages::split(program);
  lacking.extend(packages::lacking(&text, &mut rng));
  lacking.into_iter().find_map(|(rule, text)| {
    let bug = match quietly(|| errors(&text)) {
      Err(bug) => bug,
      Ok(None) => accepted(rule),
      Ok(Some(_)) => return None,
    };
    Some((text, bug))
  })
}

fn accepted(rule: &str) -> Bug {
  Bug {
    kind: format!("accepted, though {rule}"),
    detail: String::new(),
  }
}

/// The errors in a program, or `None` if it compiles.
fn errors(text: &Text) -> Option<pithy::Failure> {
  let options = pithy::Options {
    tests: pithy::Tests::No,
    debug: true,
    copies: false,
  };
  pithy::check(&text.packages(), options).err()
}

/// What is wrong with the errors for a program with a wrong line.
fn wrong_line(program: &Program, rule: &str) -> Option<Bug> {
  let text = packages::split(program);
  let &(file, line) = text.lines.get(&WRONG)?;
  let failure = match quietly(|| errors(&text)) {
    Err(bug) => return Some(bug),
    Ok(None) => return Some(accepted(rule)),
    Ok(Some(failure)) => failure,
  };
  let name = &text.files[file].name;
  let elsewhere = (failure.records.iter()).find(|r| r.file != *name || r.line as usize != line)?;
  Some(Bug {
    kind: format!(
      "an error on another line, when {rule}: {}",
      general(&elsewhere.msg)
    ),
    detail: failure.text(),
  })
}

/// Goes through the blocks of the functions that `main` reaches, but not
/// those of closures in expressions, which can be on one line. Gives `f` the
/// number of each, and the function when it is the body of one.
fn each_block(program: &mut Program, f: &mut impl FnMut(usize, Option<usize>, &mut Block)) {
  fn walk(
    block: &mut Block,
    of: Option<usize>,
    n: &mut usize,
    f: &mut impl FnMut(usize, Option<usize>, &mut Block),
  ) {
    let mine = *n;
    *n += 1;
    for s in block.iter_mut() {
      for b in s.blocks() {
        walk(b, None, n, f);
      }
    }
    f(mine, of, block);
  }
  let mut n = 0;
  for i in program.reached() {
    let mut body = std::mem::take(&mut program.funcs[i].body);
    walk(&mut body, Some(i), &mut n, f);
    program.funcs[i].body = body;
  }
}

/// How many blocks `each_block` finds in a statement.
fn count(s: &mut Stmt) -> usize {
  (s.blocks().into_iter())
    .map(|b| 1 + b.iter_mut().map(count).sum::<usize>())
    .sum()
}

fn insert(program: &mut Program, spot: &Spot) {
  each_block(program, &mut |n, _, block| {
    if n == spot.block {
      let kind = StmtKind::Wrong(spot.line.clone());
      block.insert(spot.at, Stmt { id: WRONG, kind });
    }
  });
}

const SCOPE: &str = "a variable is used after its block";

fn spots(program: &Program) -> Vec<Spot> {
  let mut out = Vec::new();
  let main = program.funcs.len() - 1;
  let calls: Vec<usize> = (program.reached().into_iter())
    .filter(|f| *f != main && !program.funcs[*f].params.is_empty())
    .collect();
  // What a loop goes through, by the number of its body, and whether it can
  // change the elements.
  let mut looped: HashMap<usize, (Var, bool)> = HashMap::new();
  let whole = |p: &Place| p.steps.is_empty() && !program.globals.contains_key(&p.var);
  // What a thread is sent, by the number of its body.
  let mut sent: HashMap<usize, Var> = HashMap::new();
  each_block(&mut program.clone(), &mut |n, _, block| {
    // The blocks of its statements come after it, each before those inside.
    let mut at = n + 1;
    for s in block {
      let over = match &s.kind {
        StmtKind::Each(_, _, e, _) | StmtKind::EachMap(_, _, e, _) => match &e.kind {
          ExprKind::Place(p) if whole(p) => Some((p.var, false)),
          _ => None,
        },
        StmtKind::EachMut(_, _, p, _) | StmtKind::EachMapMut(_, _, p, _) if whole(p) => {
          Some((p.var, true))
        }
        _ => None,
      };
      looped.extend(over.map(|over| (at, over)));
      let around = match &s.kind {
        StmtKind::Spawn(_, body) => names(&[], body).outer,
        StmtKind::ParEach(index, var, _, body) => {
          names(&[(*index, false), (*var, true)], body).outer
        }
        _ => BTreeSet::new(),
      };
      sent.extend(around.first().map(|var| (at, *var)));
      at += count(s);
    }
  });
  each_block(&mut program.clone(), &mut |n, of, block| {
    let mut add = |at: usize, rule: &'static str, line: String| {
      out.push(Spot {
        block: n,
        at,
        rule,
        line,
      });
    };
    add(0, "a variable is not declared", "print(nosuch)".to_string());
    add(0, "a function is not declared", "nosuch(1)".to_string());
    add(
      0,
      "a literal has another type",
      "let wrong: i64 = \"a\"".to_string(),
    );
    add(
      0,
      "a condition is not a `bool`",
      "let wrong = 1 && true".to_string(),
    );
    for f in &calls {
      add(0, "a call lacks arguments", format!("fun{f}()"));
    }
    if let Some((var, changes)) = looped.get(&n) {
      let (rule, line) = match changes {
        true => {
          let rule = "a loop that changes elements has its collection read";
          (rule, format!("print(x{var}.len)"))
        }
        false => {
          let rule = "a loop has its collection changed";
          (rule, format!("x{var}.clear()"))
        }
      };
      add(0, rule, line.clone());
      add(block.len(), rule, line);
    }
    if let Some(var) = sent.get(&n) {
      let rule = "a thread changes what is around it";
      add(0, rule, format!("x{var} = x{var}"));
    }
    if let Some(f) = of {
      let func = &program.funcs[f];
      add(0, "a `break` is not in a loop", "break".to_string());
      if f != main {
        let line = match &func.ret {
          Some(Ty::Bool) => "return \"a\"",
          Some(_) => "return true",
          None => "return 1",
        };
        add(0, "a `return` has another type", line.to_string());
      }
      for (var, is_mut) in &func.params {
        if !is_mut {
          let rule = "a parameter that is not `mut` is changed";
          add(0, rule, format!("x{var} = x{var}"));
        }
        if program.lent.contains(var) {
          add(
            0,
            "a lent function is stored",
            format!("let wrong = x{var}"),
          );
        }
        of_type(program, *var, 0, &mut add);
      }
    }
    for (i, s) in block.iter_mut().enumerate() {
      if let StmtKind::Let { var, mutable, .. } = &s.kind {
        if !mutable {
          add(i + 1, "a `let` is changed", format!("x{var} = x{var}"));
          if matches!(program.vars[*var], Ty::Vec(_) | Ty::Map(..)) {
            let rule = "a function changes a `let`";
            add(i + 1, rule, format!("x{var}.clear()"));
          }
        }
        of_type(program, *var, i + 1, &mut add);
      }
      if let StmtKind::Let { var, mutable, .. } = &s.kind
        && *mutable
      {
        if program.vars[*var] == I64 {
          let rule = "a stored closure changes its own copy";
          add(i + 1, rule, format!("let wrong = fn() {{ x{var} = 1 }}"));
        }
        if matches!(program.vars[*var], Ty::Vec(_)) {
          let rule = "an argument changes what the call has read";
          let line = format!("print(x{var}.contains(x{var}.remove(0)))");
          add(i + 1, rule, line);
        }
        let rule = "a closure uses what the call changes";
        let uses = |of: &str| format!("{of}.retain(fn(wrong) {{ return {of}.len > 0 }})");
        match &program.vars[*var] {
          Ty::Vec(_) => add(i + 1, rule, uses(&format!("x{var}"))),
          Ty::Struct(s) => {
            let is_vec = |t: &Ty| matches!(t, Ty::Vec(_));
            if let Some(field) = program.structs[*s].iter().position(is_vec) {
              add(i + 1, rule, uses(&format!("x{var}.f{field}")));
            }
          }
          _ => {}
        }
      }
      let inner: Vec<Var> = (s.blocks().into_iter())
        .flat_map(|b| b.iter())
        .filter_map(|s| match s.kind {
          StmtKind::Let { var, .. } => Some(var),
          _ => None,
        })
        .collect();
      for var in inner {
        add(i + 1, SCOPE, format!("let wrong = x{var}"));
      }
    }
  });
  out
}

/// What cannot be done with a variable, because of its type.
fn of_type(
  program: &Program,
  var: Var,
  at: usize,
  add: &mut impl FnMut(usize, &'static str, String),
) {
  let ty = &program.vars[var];
  let other = match ty {
    Ty::Bool => "String",
    _ => "bool",
  };
  let lent = program.lent.contains(&var);
  if !lent {
    let rule = "a value has another type";
    add(at, rule, format!("let wrong: {other} = x{var}"));
  }
  if *ty == I64 {
    let rule = "an integer has another size";
    add(at, rule, format!("let wrong: i32 = x{var}"));
  }
  let rule = "`+` has two types";
  add(at, rule, format!("print(x{var} + [true])"));
  let rule = "a type has no such function";
  add(at, rule, format!("x{var}.nosuch()"));
  match ty {
    Ty::Struct(_) => {
      let rule = "a struct has no such field";
      add(at, rule, format!("print(x{var}.nosuch)"));
    }
    Ty::Vec(t) if **t != Ty::Bool => {
      let rule = "an element has another type";
      add(at, rule, format!("print(x{var}.contains(true))"));
    }
    Ty::Fn(..) | Ty::Weak(_) => {
      let rule = "a type has no `==`";
      add(at, rule, format!("print(x{var} == x{var})"));
    }
    Ty::Param(t) => match program.generics[*t].bound {
      Bound::Nothing => {
        let rule = "a type parameter lacks a bound";
        add(at, rule, format!("print(x{var} == x{var})"));
        add(at, rule, format!("print(x{var}.str())"));
      }
      Bound::Shown | Bound::Key => {
        let rule = "a type parameter lacks a bound";
        add(at, rule, format!("print((x{var} < x{var}).str())"));
      }
      Bound::Int => {
        let rule = "a `T` is given another integer type";
        add(at, rule, format!("let wrong: i64 = x{var}"));
      }
    },
    Ty::Shared(t) if matches!(**t, Ty::Struct(s) if program.drops.contains(&s)) => {
      let rule = "a value with a `drop` is copied to another box";
      add(at, rule, format!("let wrong = shared(x{var}.value)"));
    }
    _ => {}
  }
}

/// Takes an arm out of a `match` that has one for each variant.
fn take_arm(program: &mut Program, rng: &mut Rng) -> bool {
  let mut left = Vec::new();
  each_block(program, &mut |n, _, block| {
    for (i, s) in block.iter().enumerate() {
      if let StmtKind::Match(_, arms, None) | StmtKind::MatchMut(_, arms, None) = &s.kind {
        left.extend((0..arms.len()).map(|arm| (n, i, arm)));
      }
    }
  });
  if left.is_empty() {
    return false;
  }
  let (at, i, arm) = *rng.pick(&left);
  each_block(program, &mut |n, _, block| {
    if n == at
      && let StmtKind::Match(_, arms, _) | StmtKind::MatchMut(_, arms, _) = &mut block[i].kind
    {
      arms.remove(arm);
    }
  });
  true
}

/// Takes out the `return` at the end of a function that has no other way to
/// end.
fn take_return(program: &mut Program, rng: &mut Rng) -> bool {
  let ends = |f: usize| {
    let func = &program.funcs[f];
    let plain = |s: &Stmt| {
      matches!(
        s.kind,
        StmtKind::Let { .. } | StmtKind::Assign(..) | StmtKind::Print(_) | StmtKind::Vec(..)
      )
    };
    func.ret.is_some()
      && (func.body.split_last()).is_some_and(|(last, rest)| {
        matches!(last.kind, StmtKind::Return(_)) && rest.iter().all(plain)
      })
  };
  let can: Vec<usize> = program.reached().into_iter().filter(|f| ends(*f)).collect();
  if can.is_empty() {
    return false;
  }
  let f = *rng.pick(&can);
  program.funcs[f].body.pop();
  true
}
