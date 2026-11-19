//! The Pithy compiler: source text in, C source out.

pub mod ast;
pub mod cgen;
pub mod diag;
pub mod ir;
pub mod lexer;
pub mod mono;
pub mod own;
pub mod parser;
pub mod sema;
pub mod types;

/// Source that is compiled in front of every program.
const PRELUDE: &str = include_str!("prelude.pithy");
/// The library over the C library for files, time and the environment. It
/// is compiled with the prelude, and only what a program calls is emitted.
const OS: &str = include_str!("os.pithy");
/// Where the prelude's spans start: past the end of any program, so that its
/// code has no line in the program's source.
const PRELUDE_BASE: u32 = 1 << 31;

/// Compiles one source file to C. On failure, returns the rendered diagnostics.
pub fn compile(file: &str, src: &str) -> Result<String, String> {
    let sm = diag::SourceMap::new(file, src);
    let render = |diags: Vec<diag::Diag>| diags.iter().map(|d| sm.render(d)).collect::<String>();

    let tokens = lexer::lex(src).map_err(|d| render(vec![d]))?;
    let (mut module, diags) = parser::parse(tokens);
    if !diags.is_empty() {
        return Err(render(diags));
    }
    // The prelude's declarations come first, so a program that redeclares one
    // gets the error on its own declaration.
    let mut prelude_tokens = lexer::lex(&format!("{PRELUDE}\n{OS}")).expect("the prelude lexes");
    for t in &mut prelude_tokens {
        t.span.start += PRELUDE_BASE;
        t.span.end += PRELUDE_BASE;
    }
    let (mut prelude, prelude_diags) = parser::parse_prelude(prelude_tokens);
    assert!(prelude_diags.is_empty(), "the prelude parses");
    prelude.items.append(&mut module.items);

    let program = sema::check(&prelude, &sm).map_err(render)?;
    let mut program = mono::monomorphize(program).map_err(|d| render(vec![d]))?;
    own::insert(&mut program);
    Ok(cgen::emit(&program, file))
}
