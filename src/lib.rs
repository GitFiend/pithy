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

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Source that is compiled in front of every program.
const PRELUDE: &str = include_str!("std/prelude.pithy");

/// A package of the standard library, which is embedded in the compiler and
/// compiled with every program. A program sees its names only through an
/// import, and only the functions a program reaches are emitted.
struct StdPackage {
    path: &'static str,
    pithy: &'static str,
    /// The package's C side, included in the generated code when a program
    /// reaches an `extern fn` whose symbol starts `pithy_<path>_`.
    c: Option<&'static str>,
}

const STD: &[StdPackage] = &[
    StdPackage {
        path: "c",
        pithy: include_str!("std/c/c.pithy"),
        c: None,
    },
    StdPackage {
        path: "map",
        pithy: include_str!("std/map/map.pithy"),
        c: None,
    },
    StdPackage {
        path: "math",
        pithy: include_str!("std/math/math.pithy"),
        c: Some(include_str!("std/math/math.c")),
    },
    StdPackage {
        path: "os",
        pithy: include_str!("std/os/os.pithy"),
        c: Some(include_str!("std/os/os.c")),
    },
    StdPackage {
        path: "string",
        pithy: include_str!("std/string/string.pithy"),
        c: None,
    },
    StdPackage {
        path: "time",
        pithy: include_str!("std/time/time.pithy"),
        c: Some(include_str!("std/time/time.c")),
    },
    StdPackage {
        path: "vec",
        pithy: include_str!("std/vec/vec.pithy"),
        c: None,
    },
];

/// Whether an import path names a package of the standard library.
fn is_std(path: &str) -> bool {
    STD.iter().any(|p| p.path == path)
}

/// One source file of a program.
pub struct Source {
    /// The file's path, as diagnostics and traps show it.
    pub name: String,
    pub text: String,
}

/// One package: the source files of one directory.
pub struct Package {
    /// The path other packages import it by, such as `game/geom`. Empty for
    /// a main package that no path names, such as a single file.
    pub path: String,
    pub files: Vec<Source>,
    /// The `.c` files of the directory, which are compiled and linked with
    /// any program that has the package.
    pub c_files: Vec<PathBuf>,
}

/// Compiles a program to C. `packages[0]` is the main package, whose `main`
/// starts the program, and the others are the packages it imports, directly
/// or not. The files of a package see each other's declarations. `program`
/// names the program in a trap that has no line. On failure, returns the
/// rendered diagnostics.
pub fn compile(program: &str, packages: &[Package]) -> Result<String, String> {
    let mut sm = diag::SourceMap::new();
    let render = |sm: &diag::SourceMap, diags: Vec<diag::Diag>| {
        diags.iter().map(|d| sm.render(d)).collect::<String>()
    };
    // The prelude is package 0, the given packages follow it, and the
    // standard library's come last.
    let std_base = packages.len() + 1;
    let mut pkgs = sema::Packages {
        names: vec![String::new()],
        paths: vec![String::new()],
        std_base,
        files: Vec::new(),
    };
    for path in packages
        .iter()
        .map(|p| p.path.as_str())
        .chain(STD.iter().map(|p| p.path))
    {
        let name = path.rsplit('/').next().unwrap_or("");
        pkgs.names
            .push(if name.is_empty() { "main" } else { name }.to_string());
        pkgs.paths.push(path.to_string());
    }
    // The standard library's declarations come first, so a program that
    // redeclares one of the prelude's gets the error on its own declaration.
    let std_names: Vec<String> = STD
        .iter()
        .map(|p| format!("<std>/{}.pithy", p.path))
        .collect();
    let all = std::iter::once(("<std>/prelude.pithy", PRELUDE, types::PRELUDE_PKG))
        .chain(
            STD.iter()
                .zip(&std_names)
                .enumerate()
                .map(|(i, (p, name))| (name.as_str(), p.pithy, std_base + i)),
        )
        .chain(packages.iter().enumerate().flat_map(|(i, p)| {
            p.files
                .iter()
                .map(move |f| (f.name.as_str(), f.text.as_str(), i + 1))
        }));
    let mut items = Vec::new();
    let mut diags = Vec::new();
    for (name, text, pkg) in all {
        let base = sm.add(name, text);
        let mut scope = sema::FileScope {
            pkg,
            imports: HashMap::new(),
            named: HashMap::new(),
        };
        let shift = |span: &mut diag::Span| {
            span.start += base;
            span.end += base;
        };
        let mut tokens = match lexer::lex(text) {
            Ok(tokens) => tokens,
            Err(mut d) => {
                shift(&mut d.span);
                diags.push(d);
                pkgs.files.push(scope);
                continue;
            }
        };
        for t in &mut tokens {
            shift(&mut t.span);
        }
        let is_std = pkg == types::PRELUDE_PKG || pkg >= std_base;
        let (mut module, file_diags) = if is_std {
            parser::parse_prelude(tokens)
        } else {
            parser::parse(tokens)
        };
        assert!(!is_std || file_diags.is_empty(), "{name} parses");
        diags.extend(file_diags);
        for item in &module.items {
            let ast::Item::Import(import) = item else {
                continue;
            };
            let found = match STD.iter().position(|p| p.path == import.path) {
                Some(i) => Some(std_base + i),
                None => packages
                    .iter()
                    .position(|p| p.path == import.path && !p.path.is_empty())
                    .map(|i| i + 1),
            };
            match found {
                Some(found) if found == pkg => diags.push(diag::Diag::new(
                    import.span,
                    "a package cannot import itself",
                )),
                Some(found) => {
                    scope.imports.insert(import.name.name.clone(), found);
                    for (orig, local) in &import.names {
                        let named = sema::NamedImport {
                            pkg: found,
                            pkg_name: import.name.name.clone(),
                            name: orig.clone(),
                            local_span: local.span,
                        };
                        scope.named.insert(local.name.clone(), named);
                    }
                }
                None => diags.push(diag::Diag::new(
                    import.span,
                    format!("cannot find package `{}`", import.path),
                )),
            }
        }
        pkgs.files.push(scope);
        items.append(&mut module.items);
    }
    if !diags.is_empty() {
        return Err(render(&sm, diags));
    }
    let module = ast::Module { items };

    let program_ir = sema::check(&module, &sm, &pkgs).map_err(|d| render(&sm, d))?;
    let mut program_ir = mono::monomorphize(program_ir).map_err(|d| render(&sm, vec![d]))?;
    own::insert(&mut program_ir);
    let names: Vec<&str> = sm.names().collect();
    let std_c: Vec<(String, &str)> = STD
        .iter()
        .filter_map(|p| Some((format!("pithy_{}_", p.path), p.c?)))
        .collect();
    Ok(cgen::emit(&program_ir, program, &names, &std_c))
}

/// The file that marks the root of a project and names its module.
pub const MOD_FILE: &str = "pithy.mod";

/// Reads a program from disk: `input` is a file, or a directory whose
/// `.pithy` files are the main package. The packages it imports are found
/// from the `pithy.mod` in its directory or one above, whose `module game`
/// line makes `game/geom` the directory `geom` next to it. Packages may
/// import each other in a cycle.
pub fn load(input: &Path) -> Result<Vec<Package>, String> {
    let dir = if input.is_dir() {
        input.to_path_buf()
    } else {
        input
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    };
    let root = find_module(&dir)?;
    let main_path = match (&root, input.is_dir()) {
        (Some((root_dir, module)), true) => package_path(root_dir, module, input),
        _ => String::new(),
    };
    if let Some((_, module)) = &root
        && is_std(module.split('/').next().unwrap_or(""))
    {
        return Err(format!(
            "the module `{module}` has the name of a package of the standard library; choose another in {MOD_FILE}"
        ));
    }
    let mut packages = vec![Package {
        path: main_path,
        files: read_dir_or_file(input)?,
        c_files: c_files_of(input)?,
    }];
    let mut next = 0;
    while next < packages.len() {
        let imports: Vec<(String, String)> = packages[next]
            .files
            .iter()
            .flat_map(|f| {
                imports_of(&f.text)
                    .into_iter()
                    .map(|path| (f.name.clone(), path))
            })
            .collect();
        for (file, path) in imports {
            // The standard library is compiled with every program.
            if is_std(&path) || packages.iter().any(|p| p.path == path) {
                continue;
            }
            let Some((root_dir, module)) = &root else {
                return Err(format!(
                    "{file}: cannot find package `{path}`: there is no {MOD_FILE} in {} or above it to say where packages are",
                    dir.display()
                ));
            };
            let rel = if path == *module {
                Some("")
            } else {
                path.strip_prefix(&format!("{module}/"))
            };
            let Some(rel) = rel else {
                return Err(format!(
                    "{file}: cannot find package `{path}`: the paths of this project's packages start with `{module}/`"
                ));
            };
            let pkg_dir = root_dir.join(rel);
            if !pkg_dir.is_dir() {
                return Err(format!(
                    "{file}: cannot find package `{path}`: there is no directory {}",
                    pkg_dir.display()
                ));
            }
            packages.push(Package {
                path: path.clone(),
                files: read_dir_or_file(&pkg_dir)?,
                c_files: c_files_of(&pkg_dir)?,
            });
        }
        next += 1;
    }
    Ok(packages)
}

/// The directory holding `pithy.mod` in `dir` or above, and the module name
/// it gives.
fn find_module(dir: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let start = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    for d in start.ancestors() {
        let file = d.join(MOD_FILE);
        if !file.is_file() {
            continue;
        }
        let text = fs::read_to_string(&file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let module = text
            .lines()
            .map(str::trim)
            .find_map(|l| l.strip_prefix("module "))
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let Some(module) = module else {
            return Err(format!("{} has no `module <name>` line", file.display()));
        };
        return Ok(Some((d.to_path_buf(), module.to_string())));
    }
    Ok(None)
}

/// A path as messages show it: from the current directory when it is
/// inside it, and in full otherwise.
fn shown(path: &Path) -> String {
    let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let cwd = std::env::current_dir().and_then(|d| d.canonicalize());
    match cwd.as_ref().map(|cwd| full.strip_prefix(cwd)) {
        Ok(Ok(rel)) => rel.to_string_lossy().into_owned(),
        _ => full.to_string_lossy().into_owned(),
    }
}

/// The import path of the package in `dir`, under the module root.
fn package_path(root: &Path, module: &str, dir: &Path) -> String {
    let full = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    match full.strip_prefix(&root) {
        Ok(rel) if rel.as_os_str().is_empty() => module.to_string(),
        Ok(rel) => format!("{module}/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => String::new(),
    }
}

/// The paths a file imports, from the `import` lines at its top. A file
/// that does not lex has none here; compiling it reports why.
fn imports_of(text: &str) -> Vec<String> {
    let Ok(tokens) = lexer::lex(text) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let mut toks = tokens.iter().map(|t| &t.tok).peekable();
    while let Some(tok) = toks.next() {
        match tok {
            lexer::Tok::Newline | lexer::Tok::Semi => {}
            lexer::Tok::Import => {
                if let Some(lexer::Tok::Str(path)) = toks.peek() {
                    paths.push(path.clone());
                }
                // The list of names may go on for several lines.
                let mut depth = 0;
                while let Some(t) = toks.next_if(|t| depth > 0 || **t != lexer::Tok::Newline) {
                    match t {
                        lexer::Tok::LBrace => depth += 1,
                        lexer::Tok::RBrace => depth -= 1,
                        _ => {}
                    }
                }
            }
            _ => break,
        }
    }
    paths
}

/// The `.c` files of a package's directory, in name order. A single file
/// has none.
fn c_files_of(input: &Path) -> Result<Vec<PathBuf>, String> {
    if !input.is_dir() {
        return Ok(Vec::new());
    }
    let entries =
        fs::read_dir(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "c"))
        .collect();
    paths.sort();
    Ok(paths)
}

/// One file, or every `.pithy` file of a directory in name order.
fn read_dir_or_file(input: &Path) -> Result<Vec<Source>, String> {
    let read = |path: &Path| {
        fs::read_to_string(path)
            .map(|text| Source {
                name: shown(path),
                text,
            })
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    if !input.is_dir() {
        return Ok(vec![read(input)?]);
    }
    let entries =
        fs::read_dir(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "pithy"))
        .collect();
    if paths.is_empty() {
        return Err(format!("{} has no .pithy files", input.display()));
    }
    paths.sort();
    paths.iter().map(|p| read(p)).collect()
}
