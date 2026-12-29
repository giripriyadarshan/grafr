(preproc_include path: (_) @include_path) @import
(struct_specifier) @type_def
(union_specifier) @type_def
(enum_specifier) @type_def
(type_definition declarator: (_) @type_name) @typedef_def
(function_definition declarator: (_) @fn_decl) @callable
(declaration declarator: (_) @decl_name) @decl
(linkage_specification) @linkage
