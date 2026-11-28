//! Between the compiler's byte offsets and the editor's positions: a line
//! and a column, which the protocol counts in UTF-16 code units unless the
//! editor agrees to bytes.

use lsp_types::{Position, Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
  Utf8,
  Utf16,
}

/// The position of byte `offset` in `text`.
pub fn position(text: &str, offset: u32, enc: Encoding) -> Position {
  let mut offset = (offset as usize).min(text.len());
  while !text.is_char_boundary(offset) {
    offset -= 1;
  }
  let before = &text[..offset];
  let line_start = before.rfind('\n').map_or(0, |i| i + 1);
  let col = &before[line_start..];
  let character = match enc {
    Encoding::Utf8 => col.len(),
    Encoding::Utf16 => col.encode_utf16().count(),
  };
  Position {
    line: before.matches('\n').count() as u32,
    character: character as u32,
  }
}

/// The byte offset of `pos` in `text`. A position past the end of its line
/// is at the end of the line, and one past the last line at the end.
pub fn offset(text: &str, pos: Position, enc: Encoding) -> u32 {
  let mut line_start = 0;
  for _ in 0..pos.line {
    match text[line_start..].find('\n') {
      Some(i) => line_start += i + 1,
      None => return text.len() as u32,
    }
  }
  let line = text[line_start..].split('\n').next().unwrap_or("");
  let mut units = 0;
  for (i, c) in line.char_indices() {
    if units >= pos.character as usize {
      return (line_start + i) as u32;
    }
    units += match enc {
      Encoding::Utf8 => c.len_utf8(),
      Encoding::Utf16 => c.len_utf16(),
    };
  }
  (line_start + line.len()) as u32
}

pub fn range(text: &str, start: u32, end: u32, enc: Encoding) -> Range {
  Range {
    start: position(text, start, enc),
    end: position(text, end.max(start), enc),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const TEXT: &str = "let a = 1\nlet é = \"😀x\"\n";

  #[test]
  fn positions_count_utf16_units_or_bytes() {
    let x = TEXT.find('x').unwrap() as u32;
    assert_eq!(position(TEXT, x, Encoding::Utf16), Position::new(1, 11));
    assert_eq!(position(TEXT, x, Encoding::Utf8), Position::new(1, 14));
    assert_eq!(offset(TEXT, Position::new(1, 11), Encoding::Utf16), x);
    assert_eq!(offset(TEXT, Position::new(1, 14), Encoding::Utf8), x);
  }

  #[test]
  fn positions_past_the_end() {
    assert_eq!(offset(TEXT, Position::new(0, 99), Encoding::Utf16), 9);
    assert_eq!(
      offset(TEXT, Position::new(9, 0), Encoding::Utf16),
      TEXT.len() as u32
    );
    assert_eq!(position(TEXT, 999, Encoding::Utf8), Position::new(2, 0));
  }
}
