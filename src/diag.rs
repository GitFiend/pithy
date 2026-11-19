//! Source spans and diagnostics.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start,
            end: other.end,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub span: Span,
    pub msg: String,
}

impl Diag {
    pub fn new(span: Span, msg: impl Into<String>) -> Diag {
        Diag {
            span,
            msg: msg.into(),
        }
    }
}

pub struct SourceMap<'a> {
    pub file: &'a str,
    pub src: &'a str,
    line_starts: Vec<u32>,
}

impl<'a> SourceMap<'a> {
    pub fn new(file: &'a str, src: &'a str) -> SourceMap<'a> {
        let mut line_starts = vec![0];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i as u32 + 1);
            }
        }
        SourceMap {
            file,
            src,
            line_starts,
        }
    }

    /// 1-based line number of a byte offset, or 0 for code that is not in
    /// the program's source: the prelude's spans start past its end.
    pub fn line(&self, offset: u32) -> u32 {
        if offset as usize > self.src.len() {
            return 0;
        }
        self.line_starts.partition_point(|&s| s <= offset) as u32
    }

    pub fn render(&self, d: &Diag) -> String {
        let line = self.line(d.span.start);
        if line == 0 {
            return format!("{}: error in the prelude: {}\n", self.file, d.msg);
        }
        let line_start = self.line_starts[line as usize - 1] as usize;
        let text = self.src[line_start..].lines().next().unwrap_or("");
        let col = d.span.start as usize - line_start;
        let width = (d.span.end.saturating_sub(d.span.start) as usize)
            .min(text.len().saturating_sub(col))
            .max(1);
        // Keep tabs in the padding so the caret lines up under the source.
        let pad: String = text
            .bytes()
            .take(col)
            .map(|b| if b == b'\t' { '\t' } else { ' ' })
            .collect();
        format!(
            "{}:{}:{}: error: {}\n    {}\n    {}{}\n",
            self.file,
            line,
            col + 1,
            d.msg,
            text,
            pad,
            "^".repeat(width)
        )
    }
}
