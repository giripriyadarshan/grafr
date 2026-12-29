(namespace_definition name: (_) @ns_name) @namespace
(namespace_use_declaration) @import
(class_declaration name: (_) @type_name) @type_def
(interface_declaration name: (_) @type_name) @type_def
(trait_declaration name: (_) @type_name) @type_def
(enum_declaration name: (_) @type_name) @type_def
(function_definition name: (_) @fn_name) @callable
(method_declaration name: (_) @fn_name) @method
