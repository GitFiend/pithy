; nvim-treesitter indent queries.

[
  (block)
  (field_declaration_list)
  (enum_variant_list)
  (trait_body)
  (match_block)
  (field_initializer_list)
  (import_declaration)
  (arguments)
  (parameters)
  (closure_parameters)
  (array_expression)
  (map_expression)
] @indent.begin

[
  "}"
  ")"
  "]"
] @indent.end @indent.branch

(comment) @indent.auto
