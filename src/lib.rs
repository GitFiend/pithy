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
    let (mut prelude, prelude_diags) =
        parser::parse_prelude(lexer::lex(PRELUDE).expect("the prelude lexes"));
    assert!(prelude_diags.is_empty(), "the prelude parses");
    prelude.items.append(&mut module.items);

    let program = sema::check(&prelude, &sm).map_err(render)?;
    let mut program = mono::monomorphize(program).map_err(|d| render(vec![d]))?;
    own::insert(&mut program);
    Ok(cgen::emit(&program, file))
}
