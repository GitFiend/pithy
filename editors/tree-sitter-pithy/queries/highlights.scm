; Capture names follow nvim-treesitter's conventions. Later patterns take
; precedence over earlier ones.

; ---- identifiers ----

(identifier) @variable

; By convention, a capitalised name is a type, enum or variant.
((identifier) @type
  (#match? @type "^[A-Z]"))

; An all-caps name is a constant.
((identifier) @constant
  (#match? @constant "^[A-Z][A-Z0-9_]+$"))

((identifier) @variable.builtin
  (#eq? @variable.builtin "_"))

(type_identifier) @type

((type_identifier) @type.builtin
  (#match? @type.builtin "^(i8|i16|i32|i64|u8|u16|u32|u64|usize|f32|f64|bool|ptr|never|Self)$"))

(unit_type) @type.builtin

(field_identifier) @variable.member

(parameter
  name: (identifier) @variable.parameter)

(closure_parameter
  name: (identifier) @variable.parameter)

(scoped_identifier
  package: (identifier) @module)

(scoped_type_identifier
  package: (identifier) @module)

(import_declaration
  alias: (identifier) @module)

; ---- declarations ----

(function_declaration
  name: (identifier) @function)

(extern_function_declaration
  name: (identifier) @function)

(trait_function
  name: (identifier) @function)

(enum_variant
  name: (identifier) @constructor)

(const_declaration
  name: (identifier) @constant)

(attribute
  "@" @attribute
  name: (identifier) @attribute)

(layout_expression
  "@" @function.builtin
  name: (identifier) @function.builtin
  field: (identifier) @variable.member)

; ---- calls ----

(call_expression
  function: (identifier) @function.call)

(call_expression
  function: (field_expression
    field: (field_identifier) @function.method.call))

; `Enum.Variant(...)` and `Enum.Variant`. A package and a variable look the
; same here (`os.read_line()`, `line.trim()`), so neither is singled out.
(field_expression
  value: (identifier) @type
  field: (field_identifier) @constructor
  (#match? @type "^[A-Z]"))

; `math.PI`
((field_identifier) @constant
  (#match? @constant "^[A-Z][A-Z0-9_]*$"))

(variant_pattern
  type: (identifier) @type)

(variant_pattern
  name: (identifier) @constructor)

; ---- literals ----

(integer_literal) @number
(float_literal) @number.float
(boolean_literal) @boolean
(string_literal) @string
(char_literal) @character
(escape_sequence) @string.escape
(unit_expression) @constant.builtin

(comment) @comment @spell

; ---- keywords ----

[
  "struct"
  "enum"
  "trait"
  "extern"
  "type"
] @keyword.type

"fn" @keyword.function

[
  "let"
  "var"
  "const"
] @keyword

[
  (visibility_modifier)
  "unsafe"
  "escaping"
  (mutable_specifier)
] @keyword.modifier

[
  "import"
  "link"
] @keyword.import

(import_declaration
  "as" @keyword.import)

(import_name
  "as" @keyword.import)

[
  "if"
  "else"
  "match"
] @keyword.conditional

[
  "for"
  "of"
  "while"
  (break_statement)
  (continue_statement)
] @keyword.repeat

"return" @keyword.return

"try" @keyword.exception

(cast_expression
  "as" @keyword.operator)

; ---- operators and punctuation ----

[
  "=" "+=" "-=" "*=" "/=" "%=" "+%=" "-%=" "*%=" "&=" "|=" "^=" "<<=" ">>="
  "==" "!=" "<" "<=" ">" ">="
  "+" "-" "*" "/" "%" "+%" "-%" "*%"
  "&" "|" "^" "<<" ">>"
  "&&" "||" "!"
  ".."
  "=>"
] @operator

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

[
  ","
  "."
  ":"
  ";"
] @punctuation.delimiter
