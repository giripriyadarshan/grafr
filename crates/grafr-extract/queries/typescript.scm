(import_statement source: (_) @import_source) @import
(export_statement) @export
(interface_declaration name: (_) @type_name) @type_def
(type_alias_declaration name: (_) @type_name) @type_def
(enum_declaration name: (_) @type_name) @type_def
(class_declaration name: (_) @class_name) @class_def
(function_declaration name: (_) @fn_name) @callable
(function_signature name: (_) @fn_name) @callable_sig
(generator_function_declaration name: (_) @fn_name) @callable
(method_definition name: (_) @method_name) @method
(method_signature name: (_) @method_name) @method_sig
(abstract_method_signature name: (_) @method_name) @method_sig
(lexical_declaration) @var_decl
(variable_declaration) @var_decl
