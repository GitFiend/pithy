/**
 * @file Tree-sitter grammar for Pithy, used for editor highlighting.
 *
 * It follows src/lexer.rs and src/parser.rs, but is looser where the
 * compiler's checks don't affect highlighting.
 *
 * Statements end at a newline. The compiler's lexer emits a newline token
 * only where a statement could end. Here `\n` is a token wherever the grammar
 * accepts one, and plain whitespace everywhere else, so a line continues after
 * an operator or inside `(` and `[` just as it does in the compiler.
 */

/// <reference types="tree-sitter-cli/dsl" />
// @ts-check

const PREC = {
  or: 1,
  and: 2,
  compare: 3,
  range: 4,
  add: 5,
  multiply: 6,
  cast: 7,
  unary: 8,
  postfix: 9,
};

/** `rule` repeated with `sep` between, allowing a trailing `sep`. */
function commaSep(rule) {
  return optional(seq(rule, repeat(seq(',', rule)), optional(',')));
}

/**
 * Entries separated by one or more of `sep`, with any number of `sep` before,
 * between and after them.
 */
function sepBy(sep, rule) {
  return seq(
    repeat(sep),
    optional(seq(rule, repeat(seq(repeat1(sep), rule)), repeat(sep))),
  );
}

module.exports = grammar({
  name: 'pithy',

  extras: $ => [/[ \t\r\f]/, $.comment, /\n/],

  word: $ => $.identifier,

  supertypes: $ => [$._expression, $._statement, $._type, $._pattern, $._item],

  conflicts: $ => [
    // `name {` starts a struct literal, or a block after the head of `if`,
    // `while`, `for` or `match`. The compiler knows which from the context;
    // here both are tried and the one whose contents parse is kept.
    [$._expression, $.struct_expression],
    [$.scoped_identifier, $._expression],
    // `else` may be on the line after the `}` of an `if`.
    [$.if_expression],
  ],

  rules: {
    source_file: $ => sepBy($._terminator, $._item),

    _terminator: _ => choice('\n', ';'),
    _list_separator: _ => choice('\n', ','),

    // ---- declarations ----

    _item: $ => choice(
      $.import_declaration,
      $.link_declaration,
      $.function_declaration,
      $.extern_function_declaration,
      $.extern_type_declaration,
      $.struct_declaration,
      $.enum_declaration,
      $.trait_declaration,
      $.global_declaration,
      $.const_declaration,
    ),

    import_declaration: $ => seq(
      'import',
      field('path', $.string_literal),
      optional(seq('as', field('alias', $.identifier))),
      optional(seq('{', sepBy($._list_separator, $.import_name), '}')),
    ),

    import_name: $ => seq(
      field('name', $.identifier),
      optional(seq('as', field('alias', $.identifier))),
    ),

    link_declaration: $ => seq('link', field('library', $.string_literal)),

    attribute: $ => seq(
      '@',
      field('name', $.identifier),
      optional(seq('(', field('argument', choice($.integer_literal, $.string_literal)), ')')),
    ),

    _attributes: $ => repeat1(seq($.attribute, repeat($._terminator))),

    visibility_modifier: _ => 'pub',

    function_declaration: $ => seq(
      optional($._attributes),
      optional($.visibility_modifier),
      optional('unsafe'),
      'fn',
      field('name', $.identifier),
      optional(field('type_parameters', $.type_parameters)),
      field('parameters', $.parameters),
      optional(seq(':', field('return_type', $._type))),
      // The prelude and standard library declare some functions with no body.
      optional(field('body', $.block)),
    ),

    extern_function_declaration: $ => seq(
      optional($._attributes),
      optional($.visibility_modifier),
      optional('unsafe'),
      'extern',
      'fn',
      field('name', $.identifier),
      field('parameters', $.parameters),
      optional(seq(':', field('return_type', $._type))),
    ),

    extern_type_declaration: $ => seq(
      optional($.visibility_modifier),
      'extern',
      'type',
      field('name', alias($.identifier, $.type_identifier)),
    ),

    type_parameters: $ => seq('[', commaSep($.type_parameter), ']'),

    type_parameter: $ => seq(
      field('name', alias($.identifier, $.type_identifier)),
      optional(seq(':', field('bounds', $.trait_bounds))),
    ),

    trait_bounds: $ => seq($._trait_name, repeat(seq('+', $._trait_name))),

    _trait_name: $ => choice(
      alias($.identifier, $.type_identifier),
      $.scoped_type_identifier,
    ),

    parameters: $ => seq('(', commaSep($.parameter), ')'),

    parameter: $ => seq(
      optional($.mutable_specifier),
      field('name', $.identifier),
      ':',
      field('type', $._type),
    ),

    mutable_specifier: _ => 'mut',

    struct_declaration: $ => seq(
      optional($._attributes),
      optional($.visibility_modifier),
      'struct',
      field('name', choice(alias($.identifier, $.type_identifier), $.unit_type)),
      optional(field('type_parameters', $.type_parameters)),
      field('body', $.field_declaration_list),
    ),

    field_declaration_list: $ => seq('{', repeat(choice($._list_separator, $.field_declaration)), '}'),

    field_declaration: $ => seq(
      repeat($.attribute),
      optional($.visibility_modifier),
      field('name', alias($.identifier, $.field_identifier)),
      ':',
      field('type', $._type),
      optional(seq('=', field('default', $._expression))),
    ),

    enum_declaration: $ => seq(
      optional($._attributes),
      optional($.visibility_modifier),
      'enum',
      field('name', alias($.identifier, $.type_identifier)),
      optional(field('type_parameters', $.type_parameters)),
      field('body', $.enum_variant_list),
    ),

    enum_variant_list: $ => seq('{', repeat(choice($._list_separator, $.enum_variant)), '}'),

    enum_variant: $ => seq(
      field('name', $.identifier),
      optional(seq('(', commaSep($._type), ')')),
    ),

    trait_declaration: $ => seq(
      optional($.visibility_modifier),
      'trait',
      field('name', alias($.identifier, $.type_identifier)),
      field('body', $.trait_body),
    ),

    trait_body: $ => seq('{', repeat(choice($._terminator, $.trait_function)), '}'),

    trait_function: $ => seq(
      'fn',
      field('name', $.identifier),
      field('parameters', $.parameters),
      optional(seq(':', field('return_type', $._type))),
    ),

    global_declaration: $ => seq(
      optional($.visibility_modifier),
      'var',
      field('name', $.identifier),
      optional(seq(':', field('type', $._type))),
      '=',
      field('value', $._expression),
    ),

    const_declaration: $ => seq(
      optional($.visibility_modifier),
      'const',
      field('name', $.identifier),
      optional(seq(':', field('type', $._type))),
      '=',
      field('value', $._expression),
    ),

    // ---- types ----

    _type: $ => choice(
      alias($.identifier, $.type_identifier),
      $.scoped_type_identifier,
      $.generic_type,
      $.array_type,
      $.function_type,
      $.unit_type,
    ),

    scoped_type_identifier: $ => prec(1, seq(
      field('package', $.identifier),
      '.',
      field('name', alias($.identifier, $.type_identifier)),
    )),

    // A type takes the `[` or `.` after its name, as in the compiler.
    generic_type: $ => prec(1, seq(
      field('type', choice(alias($.identifier, $.type_identifier), $.scoped_type_identifier)),
      field('type_arguments', $.type_arguments),
    )),

    type_arguments: $ => seq('[', commaSep($._type), ']'),

    array_type: $ => seq(
      '[',
      field('element', $._type),
      ';',
      field('length', $._expression),
      ']',
    ),

    function_type: $ => prec.right(seq(
      optional(choice('escaping', 'extern')),
      'fn',
      '(',
      commaSep(seq(optional($.mutable_specifier), $._type)),
      ')',
      optional(seq(':', field('return_type', $._type))),
    )),

    unit_type: _ => seq('(', ')'),

    // ---- statements ----

    block: $ => seq('{', sepBy($._terminator, $._statement), '}'),

    _statement: $ => choice(
      $.let_declaration,
      $.let_else_declaration,
      $.assignment,
      $.for_statement,
      $.while_statement,
      $.return_statement,
      $.break_statement,
      $.continue_statement,
      $.block,
      $.expression_statement,
    ),

    let_declaration: $ => seq(
      choice('let', 'var'),
      field('name', $.identifier),
      optional(seq(':', field('type', $._type))),
      '=',
      field('value', $._expression),
    ),

    let_else_declaration: $ => seq(
      choice('let', 'var'),
      field('pattern', $.variant_pattern),
      '=',
      field('value', $._expression),
      'else',
      field('alternative', $.block),
    ),

    assignment: $ => seq(
      field('left', $._expression),
      field('operator', choice(
        '=', '+=', '-=', '*=', '/=', '%=', '+%=', '-%=', '*%=',
        '&=', '|=', '^=', '<<=', '>>=',
      )),
      field('right', $._expression),
    ),

    for_statement: $ => seq(
      'for',
      optional($.mutable_specifier),
      field('pattern', $.identifier),
      optional(seq(',', optional($.mutable_specifier), field('value', $.identifier))),
      'in',
      field('iterable', $._expression),
      field('body', $.block),
    ),

    while_statement: $ => seq(
      'while',
      field('condition', $._expression),
      field('body', $.block),
    ),

    return_statement: $ => prec.right(seq('return', optional($._expression))),
    break_statement: _ => 'break',
    continue_statement: _ => 'continue',

    expression_statement: $ => $._expression,

    // ---- expressions ----

    _expression: $ => choice(
      $.identifier,
      $.integer_literal,
      $.float_literal,
      $.string_literal,
      $.char_literal,
      $.boolean_literal,
      $.unit_expression,
      $.parenthesized_expression,
      $.array_expression,
      $.map_expression,
      $.array_repeat_expression,
      $.struct_expression,
      $.field_expression,
      $.index_expression,
      $.part_expression,
      $.call_expression,
      $.unary_expression,
      $.try_expression,
      $.binary_expression,
      $.range_expression,
      $.cast_expression,
      $.if_expression,
      $.match_expression,
      $.unsafe_block,
      $.closure_expression,
      $.layout_expression,
    ),

    // `pkg.Name`, which only appears here as the name of a struct literal.
    scoped_identifier: $ => seq(
      field('package', $.identifier),
      '.',
      field('name', $.identifier),
    ),

    // `@size_of(T)`, `@align_of(T)`, `@offset_of(T, a.b)`, `@min_of(T)` and `@max_of(T)`.
    layout_expression: $ => seq(
      '@',
      field('name', $.identifier),
      '(',
      field('type', $._type),
      optional(seq(
        ',',
        field('field', $.identifier),
        repeat(seq('.', field('field', $.identifier))),
        optional(','),
      )),
      ')',
    ),

    unit_expression: _ => seq('(', ')'),

    parenthesized_expression: $ => seq('(', $._expression, ')'),

    array_expression: $ => seq('[', commaSep($._expression), ']'),

    map_expression: $ => seq('[', $.map_entry, repeat(seq(',', $.map_entry)), optional(','), ']'),

    map_entry: $ => seq(field('key', $._expression), ':', field('value', $._expression)),

    array_repeat_expression: $ => seq(
      '[',
      field('value', $._expression),
      ';',
      field('length', $._expression),
      ']',
    ),

    struct_expression: $ => seq(
      field('name', choice(alias($.identifier, $.type_identifier), $.scoped_identifier)),
      field('body', $.field_initializer_list),
    ),

    field_initializer_list: $ => seq(
      '{',
      repeat(choice($._list_separator, $.field_initializer)),
      '}',
    ),

    field_initializer: $ => seq(
      field('field', alias($.identifier, $.field_identifier)),
      ':',
      field('value', $._expression),
    ),

    field_expression: $ => prec(PREC.postfix, seq(
      field('value', $._expression),
      '.',
      field('field', alias($.identifier, $.field_identifier)),
    )),

    index_expression: $ => prec(PREC.postfix, seq(
      field('value', $._expression),
      '[',
      field('index', $._expression),
      optional(seq('else', field('fallback', $._expression))),
      ']',
    )),

    // `a..b`, in the head of a `for` or as a value.
    range_expression: $ => prec.left(PREC.range, seq(
      field('start', $._expression),
      '..',
      field('end', $._expression),
    )),

    // `v[a..b]`, `v[a..]` and `v[..b]`.
    part_expression: $ => prec(PREC.postfix, seq(
      field('value', $._expression),
      '[',
      optional(field('start', $._expression)),
      '..',
      optional(field('end', $._expression)),
      ']',
    )),

    call_expression: $ => prec(PREC.postfix, seq(
      field('function', $._expression),
      field('arguments', $.arguments),
    )),

    arguments: $ => seq('(', commaSep($.argument), ')'),

    argument: $ => seq(optional($.mutable_specifier), $._expression),

    unary_expression: $ => prec(PREC.unary, seq(
      field('operator', choice('-', '!')),
      field('operand', $._expression),
    )),

    try_expression: $ => prec(PREC.unary, seq('try', $._expression)),

    binary_expression: $ => {
      const table = [
        [PREC.or, '||'],
        [PREC.and, '&&'],
        [PREC.compare, choice('==', '!=', '<', '<=', '>', '>=')],
        [PREC.add, choice('+', '-', '+%', '-%', '|', '^')],
        [PREC.multiply, choice('*', '/', '%', '*%', '&', '<<', '>>')],
      ];
      return choice(...table.map(([precedence, operator]) => prec.left(precedence, seq(
        field('left', $._expression),
        // @ts-ignore
        field('operator', operator),
        field('right', $._expression),
      ))));
    },

    cast_expression: $ => prec.left(PREC.cast, seq(
      field('value', $._expression),
      'as',
      field('type', $._type),
    )),

    if_expression: $ => seq(
      'if',
      optional(seq(choice('let', 'mut'), field('pattern', $._pattern), '=')),
      field('condition', $._expression),
      field('consequence', $.block),
      optional(seq(repeat('\n'), field('alternative', $.else_clause))),
    ),

    else_clause: $ => seq('else', choice($.block, $.if_expression)),

    match_expression: $ => seq(
      'match',
      optional($.mutable_specifier),
      field('value', $._expression),
      field('body', $.match_block),
    ),

    match_block: $ => seq('{', sepBy($._list_separator, $.match_arm), '}'),

    match_arm: $ => seq(
      field('pattern', $._pattern),
      optional(seq('if', field('guard', $._expression))),
      '=>',
      field('value', choice(
        $.block,
        $.assignment,
        $.return_statement,
        $.break_statement,
        $.continue_statement,
        $._expression,
      )),
    ),

    unsafe_block: $ => seq('unsafe', $.block),

    closure_expression: $ => seq(
      'fn',
      field('parameters', $.closure_parameters),
      optional(seq(':', field('return_type', $._type))),
      field('body', $.block),
    ),

    closure_parameters: $ => seq('(', commaSep($.closure_parameter), ')'),

    closure_parameter: $ => seq(
      optional($.mutable_specifier),
      field('name', $.identifier),
      optional(seq(':', field('type', $._type))),
    ),

    // ---- patterns ----

    _pattern: $ => choice(
      $.identifier,
      $.variant_pattern,
      $.or_pattern,
      $.integer_literal,
      $.float_literal,
      $.char_literal,
      $.string_literal,
      $.boolean_literal,
      $.negative_literal,
    ),

    // `Enum.Variant(a, b)`, or `pkg.Enum.Variant(a, b)`; also a constant
    // from a package, `pkg.NAME`.
    variant_pattern: $ => seq(
      field('type', $.identifier),
      repeat1(seq('.', field('name', $.identifier))),
      optional(seq('(', commaSep($._pattern), ')')),
    ),

    or_pattern: $ => prec.left(seq($._pattern, '|', $._pattern)),

    negative_literal: $ => seq('-', choice($.integer_literal, $.float_literal)),

    // ---- literals ----

    integer_literal: _ => token(choice(
      /0[xX][0-9a-fA-F_]+/,
      /0[bB][01_]+/,
      /[0-9][0-9_]*/,
    )),

    float_literal: _ => token(choice(
      /[0-9][0-9_]*\.[0-9][0-9_]*([eE][+-]?[0-9]+)?/,
      /[0-9][0-9_]*[eE][+-]?[0-9]+/,
    )),

    string_literal: $ => seq(
      '"',
      repeat(choice($.string_content, $.escape_sequence)),
      token.immediate('"'),
    ),

    string_content: _ => token.immediate(prec(1, /[^"\\\n]+/)),

    escape_sequence: _ => token.immediate(seq(
      '\\',
      choice(
        /[ntr0\\"']/,
        /x[0-9a-fA-F]{2}/,
        /u\{[0-9a-fA-F]{1,6}\}/,
      ),
    )),

    char_literal: $ => seq(
      '\'',
      choice($.escape_sequence, token.immediate(/[^'\\\n]/)),
      token.immediate('\''),
    ),

    boolean_literal: _ => choice('true', 'false'),

    identifier: _ => /[A-Za-z_][A-Za-z0-9_]*/,

    comment: _ => token(seq('//', /[^\n]*/)),
  },
});
