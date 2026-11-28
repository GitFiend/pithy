(function_declaration
  body: (block "{" (_)* @function.inside "}")) @function.around

(closure_expression
  body: (block "{" (_)* @function.inside "}")) @function.around

(struct_declaration
  body: (field_declaration_list "{" (_)* @class.inside "}")) @class.around

(enum_declaration
  body: (enum_variant_list "{" (_)* @class.inside "}")) @class.around

(trait_declaration
  body: (trait_body "{" (_)* @class.inside "}")) @class.around

(comment)+ @comment.around
