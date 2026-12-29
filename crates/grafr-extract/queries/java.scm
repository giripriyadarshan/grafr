(package_declaration) @package
(import_declaration) @import
(class_declaration name: (identifier) @class_name) @class_def
(interface_declaration name: (identifier) @class_name) @class_def
(record_declaration name: (identifier) @class_name) @class_def
(enum_declaration name: (identifier) @class_name) @class_def
(annotation_type_declaration name: (identifier) @class_name) @class_def
(method_declaration name: (identifier) @fn_name) @callable
(constructor_declaration name: (identifier) @fn_name) @callable
(compact_constructor_declaration name: (identifier) @fn_name) @callable
