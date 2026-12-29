(preproc_include path: (_) @include_path) @import
(namespace_definition) @namespace
(class_specifier) @type_def
(struct_specifier) @type_def
(union_specifier) @type_def
(enum_specifier) @type_def
(type_definition declarator: (_) @type_name) @typedef_def
(alias_declaration name: (_) @type_name) @alias_def
(using_declaration) @using_decl
(function_definition declarator: (_) @fn_decl) @callable
(field_declaration declarator: (_) @field_decl) @field_decl_item
(declaration declarator: (_) @decl_name) @decl
(linkage_specification) @linkage
(template_declaration) @template_decl
