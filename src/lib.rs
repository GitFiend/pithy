//! The Pithy compiler: source text in, C source out.

pub mod ast;
pub mod cgen;
pub mod diag;
pub mod ir;
pub mod lexer;
pub mod mono;
pub mod parser;
pub mod sema;
pub mod types;

/// Compiles one source file to C. On failure, returns the rendered diagnostics.
pub fn compile(file: &str, src: &str) -> Result<String, String> {
    let sm = diag::SourceMap::new(file, src);
    let render = |diags: Vec<diag::Diag>| diags.iter().map(|d| sm.render(d)).collect::<String>();

    let tokens = lexer::lex(src).map_err(|d| render(vec![d]))?;
    let (module, diags) = parser::parse(tokens);
    if !diags.is_empty() {
        return Err(render(diags));
    }
    let program = sema::check(&module, &sm).map_err(render)?;
    let program = mono::monomorphize(program).map_err(|d| render(vec![d]))?;
    Ok(cgen::emit(&program, file))
}
