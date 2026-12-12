(import_statement source: (_) @import_source) @import
(export_statement) @export
(class_declaration name: (_) @class_name) @class_def
(function_declaration name: (_) @fn_name) @callable
(generator_function_declaration name: (_) @fn_name) @callable
(method_definition name: (_) @method_name) @method
(lexical_declaration) @var_decl
(variable_declaration) @var_decl
