(using_directive) @import
(namespace_declaration name: (_) @ns_name) @namespace
(file_scoped_namespace_declaration name: (_) @ns_name) @file_namespace
(class_declaration name: (_) @type_name) @type_def
(record_declaration name: (_) @type_name) @type_def
(struct_declaration name: (_) @type_name) @type_def
(interface_declaration name: (_) @type_name) @type_def
(enum_declaration name: (_) @type_name) @type_def
(method_declaration name: (_) @fn_name) @callable
(constructor_declaration name: (_) @fn_name) @constructor
(property_declaration name: (_) @prop_name) @property
