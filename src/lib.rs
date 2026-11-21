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

/// One source file of a program.
pub struct Source {
    /// The file's path, as diagnostics and traps show it.
    pub name: String,
    pub text: String,
}

/// Compiles the files of one program to C. Together they are one package:
/// a declaration in any of them is visible in all. `program` names the
/// program in a trap that has no line. On failure, returns the rendered
/// diagnostics.
pub fn compile(program: &str, files: &[Source]) -> Result<String, String> {
    let mut sm = diag::SourceMap::new();
    let render = |sm: &diag::SourceMap, diags: Vec<diag::Diag>| {
        diags.iter().map(|d| sm.render(d)).collect::<String>()
    };
    // The prelude's declarations come first, so a program that redeclares one
    // gets the error on its own declaration.
    let std = [("<std>/prelude.pithy", PRELUDE), ("<std>/os.pithy", OS)];
    let all = std.iter().map(|&(name, text)| (name, text, true)).chain(
        files
            .iter()
            .map(|f| (f.name.as_str(), f.text.as_str(), false)),
    );
    let mut items = Vec::new();
    let mut diags = Vec::new();
    for (name, text, is_std) in all {
        let base = sm.add(name, text);
        let shift = |span: &mut diag::Span| {
            span.start += base;
            span.end += base;
        };
        let mut tokens = match lexer::lex(text) {
            Ok(tokens) => tokens,
            Err(mut d) => {
                shift(&mut d.span);
                diags.push(d);
                continue;
            }
        };
        for t in &mut tokens {
            shift(&mut t.span);
        }
        let (mut module, file_diags) = if is_std {
            parser::parse_prelude(tokens)
        } else {
            parser::parse(tokens)
        };
        assert!(!is_std || file_diags.is_empty(), "{name} parses");
        diags.extend(file_diags);
        items.append(&mut module.items);
    }
    if !diags.is_empty() {
        return Err(render(&sm, diags));
    }
    let module = ast::Module { items };

    let program_ir = sema::check(&module, &sm).map_err(|d| render(&sm, d))?;
    let mut program_ir = mono::monomorphize(program_ir).map_err(|d| render(&sm, vec![d]))?;
    own::insert(&mut program_ir);
    let names: Vec<&str> = sm.names().collect();
    Ok(cgen::emit(&program_ir, program, &names))
}
