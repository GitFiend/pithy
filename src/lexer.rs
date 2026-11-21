//! Tokeniser.
//!
//! Statements end at a newline. The lexer emits a `Newline` token only where a
//! statement could end: after a token that can finish an expression, and not
//! while the innermost open bracket is `(` or `[`.
//!
//! One case needs the parser: the `>` that closes `x as Vec<u8>` can finish an
//! expression, while the `>` of a comparison cannot, and the lexer cannot tell
//! them apart. So a token that follows a dropped newline is marked, and the
//! parser ends the statement itself after a type's closing `>`.

use std::mem::take;

use crate::diag::{Diag, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(u64),
    Float(f64),
    Str(String),
    /// A character literal, `'a'`: one ASCII byte.
    Char(u8),

    Fn,
    Struct,
    Enum,
    Trait,
    Let,
    Var,
    Const,
    Mut,
    If,
    Else,
    While,
    For,
    Of,
    Match,
    Return,
    Break,
    Continue,
    True,
    False,
    As,
    Extern,
    Unsafe,
    Try,
    Pub,
    Import,

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Semi,
    /// `@`, which starts an attribute such as `@packed`.
    At,
    Dot,
    DotDot,
    FatArrow,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    AndAnd,
    OrOr,
    Amp,
    Pipe,
    Caret,
    /// `<<`. A `>>` is two `>` tokens, which the parser joins, because one
    /// can also close two type argument lists, as in `Vec<Vec<u8>>`.
    Shl,
    PlusPercent,
    MinusPercent,
    StarPercent,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    PlusPercentEq,
    MinusPercentEq,
    StarPercentEq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,

    Newline,
    Eof,
}

const KEYWORDS: &[(&str, Tok)] = &[
    ("fn", Tok::Fn),
    ("struct", Tok::Struct),
    ("enum", Tok::Enum),
    ("trait", Tok::Trait),
    ("let", Tok::Let),
    ("var", Tok::Var),
    ("const", Tok::Const),
    ("mut", Tok::Mut),
    ("if", Tok::If),
    ("else", Tok::Else),
    ("while", Tok::While),
    ("for", Tok::For),
    ("of", Tok::Of),
    ("match", Tok::Match),
    ("return", Tok::Return),
    ("break", Tok::Break),
    ("continue", Tok::Continue),
    ("true", Tok::True),
    ("false", Tok::False),
    ("as", Tok::As),
    ("extern", Tok::Extern),
    ("unsafe", Tok::Unsafe),
    ("try", Tok::Try),
    ("pub", Tok::Pub),
    ("import", Tok::Import),
];

/// Longest first, so `==` wins over `=`.
const PUNCT: &[(&str, Tok)] = &[
    ("<<=", Tok::ShlEq),
    ("+%=", Tok::PlusPercentEq),
    ("-%=", Tok::MinusPercentEq),
    ("*%=", Tok::StarPercentEq),
    ("<<", Tok::Shl),
    ("+%", Tok::PlusPercent),
    ("-%", Tok::MinusPercent),
    ("*%", Tok::StarPercent),
    ("&=", Tok::AmpEq),
    ("|=", Tok::PipeEq),
    ("^=", Tok::CaretEq),
    ("==", Tok::EqEq),
    ("!=", Tok::NotEq),
    ("<=", Tok::Le),
    (">=", Tok::Ge),
    ("&&", Tok::AndAnd),
    ("||", Tok::OrOr),
    ("=>", Tok::FatArrow),
    ("..", Tok::DotDot),
    ("+=", Tok::PlusEq),
    ("-=", Tok::MinusEq),
    ("*=", Tok::StarEq),
    ("/=", Tok::SlashEq),
    ("%=", Tok::PercentEq),
    ("(", Tok::LParen),
    (")", Tok::RParen),
    ("{", Tok::LBrace),
    ("}", Tok::RBrace),
    ("[", Tok::LBracket),
    ("]", Tok::RBracket),
    (",", Tok::Comma),
    (":", Tok::Colon),
    (";", Tok::Semi),
    ("@", Tok::At),
    (".", Tok::Dot),
    ("=", Tok::Eq),
    ("<", Tok::Lt),
    (">", Tok::Gt),
    ("+", Tok::Plus),
    ("-", Tok::Minus),
    ("*", Tok::Star),
    ("/", Tok::Slash),
    ("%", Tok::Percent),
    ("!", Tok::Bang),
    ("&", Tok::Amp),
    ("|", Tok::Pipe),
    ("^", Tok::Caret),
];

impl Tok {
    fn ends_statement(&self) -> bool {
        matches!(
            self,
            Tok::Ident(_)
                | Tok::Int(_)
                | Tok::Float(_)
                | Tok::Str(_)
                | Tok::Char(_)
                | Tok::True
                | Tok::False
                | Tok::Return
                | Tok::Break
                | Tok::Continue
                | Tok::RParen
                | Tok::RBracket
                | Tok::RBrace
        )
    }

    /// How the token is named in a diagnostic.
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(n) => format!("`{n}`"),
            Tok::Int(_) | Tok::Float(_) => "a number".into(),
            Tok::Str(_) => "a string".into(),
            Tok::Char(_) => "a character".into(),
            Tok::Newline => "end of line".into(),
            Tok::Eof => "end of file".into(),
            _ => {
                let text = KEYWORDS
                    .iter()
                    .chain(PUNCT)
                    .find(|(_, t)| t == self)
                    .map(|(s, _)| *s)
                    .unwrap_or("?");
                format!("`{text}`")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
    /// The token starts a line, and the newline before it was dropped because
    /// the token before that cannot end a statement.
    pub after_break: bool,
}

pub fn lex(src: &str) -> Result<Vec<Token>, Diag> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut toks: Vec<Token> = Vec::new();
    let mut delims: Vec<u8> = Vec::new();
    let mut dropped_newline = false;
    let span = |start: usize, end: usize| Span {
        start: start as u32,
        end: end as u32,
    };

    while i < b.len() {
        let c = b[i];
        let start = i;
        if c == b'\n' {
            let inside_parens = matches!(delims.last(), Some(b'(' | b'['));
            if !inside_parens && toks.last().is_some_and(|t| t.tok.ends_statement()) {
                toks.push(Token {
                    tok: Tok::Newline,
                    span: span(i, i + 1),
                    after_break: false,
                });
            } else if !inside_parens && toks.last().is_some_and(|t| t.tok != Tok::Newline) {
                dropped_newline = true;
            }
            i += 1;
        } else if c == b' ' || c == b'\t' || c == b'\r' {
            i += 1;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'"' {
            let tok = lex_string(src, &mut i)
                .map_err(|(at, len, msg)| Diag::new(span(at, at + len), msg))?;
            toks.push(Token {
                tok,
                span: span(start, i),
                after_break: take(&mut dropped_newline),
            });
        } else if c == b'\'' {
            let tok = lex_char(src, &mut i)
                .map_err(|(at, len, msg)| Diag::new(span(at, at + len), msg))?;
            toks.push(Token {
                tok,
                span: span(start, i),
                after_break: take(&mut dropped_newline),
            });
        } else if c.is_ascii_digit() {
            let tok = lex_number(src, &mut i)
                .map_err(|msg| Diag::new(span(start, i.max(start + 1)), msg))?;
            toks.push(Token {
                tok,
                span: span(start, i),
                after_break: take(&mut dropped_newline),
            });
        } else if c == b'_' || c.is_ascii_alphabetic() {
            while i < b.len() && (b[i] == b'_' || b[i].is_ascii_alphanumeric()) {
                i += 1;
            }
            let word = &src[start..i];
            let tok = KEYWORDS
                .iter()
                .find(|(k, _)| *k == word)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| Tok::Ident(word.to_string()));
            toks.push(Token {
                tok,
                span: span(start, i),
                after_break: take(&mut dropped_newline),
            });
        } else if let Some((text, tok)) = PUNCT.iter().find(|(p, _)| src[i..].starts_with(p)) {
            match c {
                b'(' | b'[' | b'{' => delims.push(c),
                b')' | b']' | b'}' => {
                    delims.pop();
                }
                _ => {}
            }
            i += text.len();
            toks.push(Token {
                tok: tok.clone(),
                span: span(start, i),
                after_break: take(&mut dropped_newline),
            });
        } else {
            let ch = src[i..].chars().next().unwrap();
            return Err(Diag::new(
                span(i, i + ch.len_utf8()),
                format!("unexpected character `{ch}`"),
            ));
        }
    }
    toks.push(Token {
        tok: Tok::Eof,
        span: span(b.len(), b.len()),
        after_break: dropped_newline,
    });
    Ok(toks)
}

/// Lexes a string literal starting at its opening quote. An error gives the
/// offset and length of the text at fault.
fn lex_string(src: &str, i: &mut usize) -> Result<Tok, (usize, usize, String)> {
    let start = *i;
    let mut text = String::new();
    let mut chars = src[start + 1..].char_indices();
    while let Some((at, c)) = chars.next() {
        let at = start + 1 + at;
        match c {
            '"' => {
                *i = at + 1;
                return Ok(Tok::Str(text));
            }
            '\n' => break,
            '\\' => {
                let escaped = match chars.next() {
                    Some((_, 'n')) => '\n',
                    Some((_, 't')) => '\t',
                    Some((_, 'r')) => '\r',
                    Some((_, '0')) => '\0',
                    Some((_, '\\')) => '\\',
                    Some((_, '"')) => '"',
                    Some((_, '\n')) | None => break,
                    Some((_, other)) => {
                        let msg = format!("unknown escape `\\{other}` in a string");
                        return Err((at, 1 + other.len_utf8(), msg));
                    }
                };
                text.push(escaped);
            }
            _ => text.push(c),
        }
    }
    Err((start, 1, "this string has no closing `\"`".to_string()))
}

/// Lexes a character literal starting at its opening quote: one ASCII
/// character or escape. An error gives the offset and length of the text at
/// fault.
fn lex_char(src: &str, i: &mut usize) -> Result<Tok, (usize, usize, String)> {
    let start = *i;
    let rest = &src[start + 1..];
    let mut chars = rest.chars();
    let (value, len) = match chars.next() {
        Some('\\') => {
            let escaped = match chars.next() {
                Some('n') => b'\n',
                Some('t') => b'\t',
                Some('r') => b'\r',
                Some('0') => b'\0',
                Some('\\') => b'\\',
                Some('\'') => b'\'',
                Some(other) if other != '\n' => {
                    let msg = format!("unknown escape `\\{other}` in a character");
                    return Err((start + 1, 1 + other.len_utf8(), msg));
                }
                _ => return Err((start, 1, "this character has no closing `'`".to_string())),
            };
            (escaped, 2)
        }
        Some('\'') => {
            return Err((
                start,
                2,
                "a character literal needs a character".to_string(),
            ));
        }
        Some(c) if c.is_ascii() && c != '\n' => (c as u8, 1),
        Some(c) if c != '\n' => {
            let msg = format!(
                "`{c}` is not ASCII; a character literal is one byte, so write the text as a string"
            );
            return Err((start + 1, c.len_utf8(), msg));
        }
        _ => return Err((start, 1, "this character has no closing `'`".to_string())),
    };
    if rest[len..].starts_with('\'') {
        *i = start + 1 + len + 1;
        Ok(Tok::Char(value))
    } else {
        Err((
            start,
            1,
            "this character has no closing `'`, or holds more than one character".to_string(),
        ))
    }
}

fn lex_number(src: &str, i: &mut usize) -> Result<Tok, String> {
    let b = src.as_bytes();
    let start = *i;
    let digit_at = |k: usize| b.get(k).is_some_and(|c| c.is_ascii_digit());

    if b[*i] == b'0' && matches!(b.get(*i + 1), Some(b'x' | b'X' | b'b' | b'B')) {
        let (radix, what) = if matches!(b[*i + 1], b'x' | b'X') {
            (16, "hexadecimal")
        } else {
            (2, "binary")
        };
        *i += 2;
        let digits_start = *i;
        while *i < b.len() && (b[*i].is_ascii_alphanumeric() || b[*i] == b'_') {
            *i += 1;
        }
        let digits = src[digits_start..*i].replace('_', "");
        return u64::from_str_radix(&digits, radix)
            .map(Tok::Int)
            .map_err(|_| format!("invalid {what} literal"));
    }

    let mut is_float = false;
    while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'_') {
        *i += 1;
    }
    // `0..n` is a range, so a dot only starts a fraction when a digit follows.
    if b.get(*i) == Some(&b'.') && digit_at(*i + 1) {
        is_float = true;
        *i += 1;
        while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'_') {
            *i += 1;
        }
    }
    if matches!(b.get(*i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(*i + 1), Some(b'+' | b'-')));
        if digit_at(*i + 1 + sign) {
            is_float = true;
            *i += 1 + sign;
            while digit_at(*i) {
                *i += 1;
            }
        }
    }
    if b.get(*i)
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
    {
        while *i < b.len() && (b[*i].is_ascii_alphanumeric() || b[*i] == b'_') {
            *i += 1;
        }
        return Err("invalid number literal".to_string());
    }

    let text = src[start..*i].replace('_', "");
    if is_float {
        match text.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(Tok::Float(v)),
            _ => Err("float literal is out of range".to_string()),
        }
    } else {
        text.parse::<u64>()
            .map(Tok::Int)
            .map_err(|_| "integer literal is too large".to_string())
    }
}
