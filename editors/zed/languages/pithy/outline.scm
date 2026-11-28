(function_declaration
  (visibility_modifier)? @context
  "fn" @context
  name: (_) @name) @item

(extern_function_declaration
  (visibility_modifier)? @context
  "extern" @context
  "fn" @context
  name: (_) @name) @item

(extern_type_declaration
  (visibility_modifier)? @context
  "extern" @context
  "type" @context
  name: (_) @name) @item

(struct_declaration
  (visibility_modifier)? @context
  "struct" @context
  name: (_) @name) @item

(field_declaration
  name: (_) @name) @item

(enum_declaration
  (visibility_modifier)? @context
  "enum" @context
  name: (_) @name) @item

(enum_variant
  name: (_) @name) @item

(trait_declaration
  (visibility_modifier)? @context
  "trait" @context
  name: (_) @name) @item

(trait_function
  "fn" @context
  name: (_) @name) @item

(const_declaration
  (visibility_modifier)? @context
  "const" @context
  name: (_) @name) @item

(global_declaration
  (visibility_modifier)? @context
  "var" @context
  name: (_) @name) @item

(check_declaration
  "check" @context
  type: (_) @name) @item
